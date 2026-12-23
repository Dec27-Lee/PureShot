//! 预览解码的 GPU 输出：Media Foundation 在 GPU 上完成 YUV→RGB32 与缩放，
//! 这里只把结果纹理读回系统内存。
//!
//! 背景（第 45 轮实测）：CPU 视频处理器把 4K 转 RGB32 + 缩放只能做到 23 fps，
//! 而带 D3D 设备管理器时同一配置可达 167 fps；GPU 读回 3312×1800 每帧约 3–5 ms。
//!
//! 只封装预览需要的最小面：创建设备/管理器、给 SourceReader 挂管理器、读回纹理。
//! 任何一步失败都返回 `None`，调用方回退到 CPU 路径。

use windows::core::Interface;
use windows::Win32::Foundation::HMODULE;
use windows::Win32::Graphics::Direct3D::D3D_DRIVER_TYPE_HARDWARE;
use windows::Win32::Graphics::Direct3D11::{
    D3D11CreateDevice, ID3D11Device, ID3D11DeviceContext, ID3D11Texture2D, D3D11_CPU_ACCESS_READ,
    D3D11_CREATE_DEVICE_BGRA_SUPPORT, D3D11_CREATE_DEVICE_VIDEO_SUPPORT, D3D11_MAPPED_SUBRESOURCE,
    D3D11_MAP_READ, D3D11_SDK_VERSION, D3D11_TEXTURE2D_DESC, D3D11_USAGE_STAGING,
};
use windows::Win32::Graphics::Dxgi::Common::{
    DXGI_FORMAT, DXGI_FORMAT_B8G8R8A8_UNORM, DXGI_FORMAT_B8G8R8X8_UNORM, DXGI_SAMPLE_DESC,
};
use windows::Win32::Media::MediaFoundation::{
    IMFDXGIBuffer, IMFDXGIDeviceManager, IMFMediaBuffer, IMFSample, MFCreateDXGIDeviceManager,
    MF_SOURCE_READER_D3D_MANAGER,
};

/// D3D11 设备 + MF 设备管理器；在解码线程里创建与使用（单线程访问）。
pub(crate) struct D3dReader {
    device: ID3D11Device,
    context: ID3D11DeviceContext,
    manager: IMFDXGIDeviceManager,
    staging: Option<StagingTexture>,
}

struct StagingTexture {
    texture: ID3D11Texture2D,
    width: u32,
    height: u32,
    format: DXGI_FORMAT,
}

impl D3dReader {
    /// 创建硬件设备与 MF 设备管理器；硬件不可用时返回 `None` 由调用方回退。
    pub(crate) fn create() -> Option<Self> {
        unsafe {
            let mut device: Option<ID3D11Device> = None;
            D3D11CreateDevice(
                None,
                D3D_DRIVER_TYPE_HARDWARE,
                HMODULE::default(),
                // VIDEO_SUPPORT：MF 设备管理器要求的能力，同时自动启用多线程保护。
                D3D11_CREATE_DEVICE_BGRA_SUPPORT | D3D11_CREATE_DEVICE_VIDEO_SUPPORT,
                None,
                D3D11_SDK_VERSION,
                Some(&mut device),
                None,
                None,
            )
            .ok()?;
            let device = device?;
            // MF 的 D3D 设备管理器要求应用显式开启多线程保护：
            // 解码器在 MF 内部线程提交 GPU 命令，读回在本线程 Map，两者必须串行化，
            // 否则 release 构建下 Map 会与解码并发而崩溃（实测 access violation）。
            if let Ok(multithread) =
                device.cast::<windows::Win32::Graphics::Direct3D10::ID3D10Multithread>()
            {
                let _ = multithread.SetMultithreadProtected(windows::Win32::Foundation::BOOL(1));
            }
            let context = device.GetImmediateContext().ok()?;

            let mut token = 0u32;
            let mut manager: Option<IMFDXGIDeviceManager> = None;
            MFCreateDXGIDeviceManager(&mut token, &mut manager).ok()?;
            let manager = manager?;
            manager.ResetDevice(&device, token).ok()?;

            Some(Self {
                device,
                context,
                manager,
                staging: None,
            })
        }
    }

    /// 给 SourceReader 的属性挂上设备管理器（失败则调用方回退 CPU 路径）。
    pub(crate) fn attach(
        &self,
        attributes: &windows::Win32::Media::MediaFoundation::IMFAttributes,
    ) -> bool {
        unsafe {
            attributes
                .SetUnknown(&MF_SOURCE_READER_D3D_MANAGER, &self.manager)
                .is_ok()
        }
    }

    /// 把当前样本从 GPU 纹理解码结果读回成 BGRA（顶向下、行紧密排列）。
    pub(crate) fn read_bgra(&mut self, sample: &IMFSample) -> Option<(u32, u32, Vec<u8>)> {
        unsafe {
            let buffer: IMFMediaBuffer = sample.GetBufferByIndex(0).ok()?;
            let dxgi: IMFDXGIBuffer = buffer.cast().ok()?;
            let subresource = dxgi.GetSubresourceIndex().ok()?;
            let mut raw: *mut core::ffi::c_void = std::ptr::null_mut();
            dxgi.GetResource(&ID3D11Texture2D::IID, &mut raw).ok()?;
            if raw.is_null() {
                return None;
            }
            // 借用语义：纹理归解码器帧池所有，`sample` 存活期间有效。
            // 不能 from_raw 后在帧末 Release——那会干扰帧池的引用计数。
            let texture = std::mem::ManuallyDrop::new(ID3D11Texture2D::from_raw(raw));

            let mut desc = D3D11_TEXTURE2D_DESC::default();
            texture.GetDesc(&mut desc);
            let (width, height, format) = (desc.Width, desc.Height, desc.Format);
            if width == 0 || height == 0 {
                return None;
            }
            // 只接受 4 字节 BGRA/RGB 纹理：其他格式（如驱动忽略 RGB32 请求给出 NV12）
            // 映射区更小，按 width*4 拷贝会越界；返回 None 让调用方回退 CPU 路径。
            if format != DXGI_FORMAT_B8G8R8A8_UNORM && format != DXGI_FORMAT_B8G8R8X8_UNORM {
                return None;
            }
            let need_new = self.staging.as_ref().is_none_or(|staging| {
                staging.width != width || staging.height != height || staging.format != format
            });
            if need_new {
                let staging_desc = D3D11_TEXTURE2D_DESC {
                    Width: width,
                    Height: height,
                    MipLevels: 1,
                    ArraySize: 1,
                    Format: format,
                    SampleDesc: DXGI_SAMPLE_DESC {
                        Count: 1,
                        Quality: 0,
                    },
                    Usage: D3D11_USAGE_STAGING,
                    BindFlags: 0,
                    CPUAccessFlags: D3D11_CPU_ACCESS_READ.0 as u32,
                    MiscFlags: 0,
                };
                let mut created: Option<ID3D11Texture2D> = None;
                self.device
                    .CreateTexture2D(&staging_desc, None, Some(&mut created))
                    .ok()?;
                self.staging = Some(StagingTexture {
                    texture: created?,
                    width,
                    height,
                    format,
                });
            }
            let staging = self.staging.as_ref()?;
            self.context.CopySubresourceRegion(
                &staging.texture,
                0,
                0,
                0,
                0,
                &*texture,
                subresource,
                None,
            );

            // Flush：先把拷贝命令提交给 GPU，避免 Map 与解码器对同一设备上下文的
            // 并发提交在部分驱动上竞态。
            self.context.Flush();
            let mut mapped = D3D11_MAPPED_SUBRESOURCE::default();
            self.context
                .Map(&staging.texture, 0, D3D11_MAP_READ, 0, Some(&mut mapped))
                .ok()?;
            if mapped.pData.is_null() {
                self.context.Unmap(&staging.texture, 0);
                return None;
            }
            let row_bytes = width as usize * 4;
            if (mapped.RowPitch as usize) < row_bytes {
                self.context.Unmap(&staging.texture, 0);
                return None;
            }
            let mut bgra = vec![0u8; row_bytes * height as usize];
            for row in 0..height as usize {
                let src = (mapped.pData as *const u8).add(row * mapped.RowPitch as usize);
                std::ptr::copy_nonoverlapping(
                    src,
                    bgra.as_mut_ptr().add(row * row_bytes),
                    row_bytes,
                );
            }
            self.context.Unmap(&staging.texture, 0);
            Some((width, height, bgra))
        }
    }
}
