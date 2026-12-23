//! 音频端点枚举：扬声器与麦克风设备列表。
//!
//! 枚举使用 WASAPI 的 `IMMDeviceEnumerator`，读取活动端点 ID 与
//! `PKEY_Device_FriendlyName` 友好名；默认设备排在最前，其余按名称忽略大小写排序。
//! 单个设备读取失败只跳过该设备，不影响其余结果。

use tracing::debug;
use windows::core::{BSTR, PROPVARIANT, PWSTR};
use windows::Win32::Devices::FunctionDiscovery::PKEY_Device_FriendlyName;
use windows::Win32::Foundation::RPC_E_CHANGED_MODE;
use windows::Win32::Media::Audio::{
    eCapture, eConsole, eRender, EDataFlow, IMMDevice, IMMDeviceEnumerator, MMDeviceEnumerator,
    DEVICE_STATE_ACTIVE,
};
use windows::Win32::System::Com::{
    CoCreateInstance, CoInitializeEx, CoTaskMemFree, CoUninitialize, CLSCTX_ALL,
    COINIT_APARTMENTTHREADED, STGM_READ,
};

/// 设备友好名为空时的占位文案。
const PLACEHOLDER_DEVICE_NAME: &str = "未命名设备";
/// `PROPVARIANT` 的字符串变体（`VARENUM` 数值，windows-core 未导出这两个常量）。
const VT_BSTR: u16 = 8;
const VT_LPWSTR: u16 = 31;

/// 一个可选的音频端点。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AudioDevice {
    /// WASAPI 设备 ID，持久化到配置。
    pub id: String,
    /// 面向用户的设备友好名。
    pub name: String,
    /// 是否为当前系统默认设备。
    pub is_default: bool,
}

/// 当前活动设备集合。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct AudioDevices {
    pub speakers: Vec<AudioDevice>,
    pub microphones: Vec<AudioDevice>,
}

impl AudioDevices {
    pub fn is_empty(&self) -> bool {
        self.speakers.is_empty() && self.microphones.is_empty()
    }
}

/// 枚举当前活动的扬声器与麦克风；失败时返回空集合，调用方回落到系统默认设备。
pub fn list_audio_devices() -> AudioDevices {
    let Some(_com) = ComGuard::acquire() else {
        debug!("audio device enumeration skipped: COM initialization failed");
        return AudioDevices::default();
    };
    let enumerator: IMMDeviceEnumerator =
        match unsafe { CoCreateInstance(&MMDeviceEnumerator, None, CLSCTX_ALL) } {
            Ok(enumerator) => enumerator,
            Err(err) => {
                debug!(%err, "audio device enumerator unavailable");
                return AudioDevices::default();
            }
        };
    AudioDevices {
        speakers: enumerate_flow(&enumerator, eRender),
        microphones: enumerate_flow(&enumerator, eCapture),
    }
}

/// 本次枚举是否成功初始化 COM；仅在本次初始化时配对调用 `CoUninitialize`。
struct ComGuard {
    uninitialize: bool,
}

impl ComGuard {
    fn acquire() -> Option<Self> {
        let hr = unsafe { CoInitializeEx(None, COINIT_APARTMENTTHREADED) };
        if hr.is_ok() {
            Some(Self { uninitialize: true })
        } else if hr == RPC_E_CHANGED_MODE {
            // 线程已用其他套间模型初始化（如 MTA），可直接使用现有 COM。
            Some(Self {
                uninitialize: false,
            })
        } else {
            None
        }
    }
}

impl Drop for ComGuard {
    fn drop(&mut self) {
        if self.uninitialize {
            unsafe {
                CoUninitialize();
            }
        }
    }
}

fn enumerate_flow(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Vec<AudioDevice> {
    let default_id = default_endpoint_id(enumerator, flow);
    let collection = match unsafe { enumerator.EnumAudioEndpoints(flow, DEVICE_STATE_ACTIVE) } {
        Ok(collection) => collection,
        Err(err) => {
            debug!(flow = flow.0, %err, "audio endpoint enumeration failed");
            return Vec::new();
        }
    };
    let count = unsafe { collection.GetCount() }.unwrap_or(0);
    let mut devices = Vec::with_capacity(count as usize);
    for index in 0..count {
        let Ok(device) = (unsafe { collection.Item(index) }) else {
            continue;
        };
        let Some(id) = (unsafe { device_id(&device) }) else {
            continue;
        };
        let name = unsafe { device_friendly_name(&device) }
            .map(|raw| normalize_device_name(&raw))
            .unwrap_or_else(|| normalize_device_name(""));
        push_unique(
            &mut devices,
            AudioDevice {
                is_default: default_id.as_deref() == Some(id.as_str()),
                id,
                name,
            },
        );
    }
    sort_devices(&mut devices);
    devices
}

fn default_endpoint_id(enumerator: &IMMDeviceEnumerator, flow: EDataFlow) -> Option<String> {
    let device = unsafe { enumerator.GetDefaultAudioEndpoint(flow, eConsole) }.ok()?;
    unsafe { device_id(&device) }
}

/// 读取设备 ID 并释放 COM 分配的内存；空 ID 视为无效设备。
unsafe fn device_id(device: &IMMDevice) -> Option<String> {
    let raw: PWSTR = device.GetId().ok()?;
    let text = raw.to_string().ok();
    CoTaskMemFree(Some(raw.0 as *const core::ffi::c_void));
    let text = text?.trim().to_string();
    (!text.is_empty()).then_some(text)
}

unsafe fn device_friendly_name(device: &IMMDevice) -> Option<String> {
    let store = device.OpenPropertyStore(STGM_READ).ok()?;
    let value = store.GetValue(&PKEY_Device_FriendlyName).ok()?;
    propvariant_to_string(&value)
}

/// 从 `PROPVARIANT` 提取字符串：显式处理 `VT_LPWSTR` 与 `VT_BSTR`，其余字符串化变体走
/// `PropVariantToBSTR` 兜底。
fn propvariant_to_string(value: &PROPVARIANT) -> Option<String> {
    let raw = unsafe { value.as_raw().Anonymous.Anonymous };
    let text = match raw.vt {
        VT_LPWSTR => unsafe {
            let ptr = raw.Anonymous.pwszVal;
            if ptr.is_null() {
                None
            } else {
                let mut len = 0usize;
                while *ptr.add(len) != 0 {
                    len += 1;
                }
                Some(String::from_utf16_lossy(std::slice::from_raw_parts(
                    ptr, len,
                )))
            }
        },
        VT_BSTR => BSTR::try_from(value).ok().map(|bstr| bstr.to_string()),
        _ => BSTR::try_from(value).ok().map(|bstr| bstr.to_string()),
    }?;
    let trimmed = text.trim();
    (!trimmed.is_empty()).then(|| trimmed.to_string())
}

/// 友好名为空白时回退占位文案，避免界面出现空行。
fn normalize_device_name(name: &str) -> String {
    let trimmed = name.trim();
    if trimmed.is_empty() {
        PLACEHOLDER_DEVICE_NAME.to_string()
    } else {
        trimmed.to_string()
    }
}

/// 按设备 ID 去重，保留首次出现的条目。
fn push_unique(devices: &mut Vec<AudioDevice>, device: AudioDevice) {
    if device.id.is_empty() {
        return;
    }
    if devices.iter().any(|existing| existing.id == device.id) {
        return;
    }
    devices.push(device);
}

/// 默认设备在前，其余按名称忽略大小写排序；同名时按 ID 稳定排序。
fn sort_devices(devices: &mut [AudioDevice]) {
    devices.sort_by_cached_key(|d| (!d.is_default, d.name.to_lowercase(), d.id.clone()));
}

#[cfg(test)]
mod tests {
    use super::*;

    fn device(id: &str, name: &str, is_default: bool) -> AudioDevice {
        AudioDevice {
            id: id.to_string(),
            name: name.to_string(),
            is_default,
        }
    }

    #[test]
    fn sorts_default_first_then_names_case_insensitively() {
        let mut devices = vec![
            device("3", "gamma", false),
            device("1", "Zeta", true),
            device("2", "Alpha", false),
            device("4", "beta", false),
        ];
        sort_devices(&mut devices);
        let ids: Vec<&str> = devices.iter().map(|d| d.id.as_str()).collect();
        assert_eq!(ids, ["1", "2", "4", "3"]);
    }

    #[test]
    fn dedupes_by_id_keeping_first_occurrence() {
        let mut devices = Vec::new();
        push_unique(&mut devices, device("a", "First", false));
        push_unique(&mut devices, device("b", "Second", false));
        push_unique(&mut devices, device("a", "Duplicate", true));
        push_unique(&mut devices, device("", "Empty id", false));
        assert_eq!(devices.len(), 2);
        assert_eq!(devices[0].name, "First");
        assert!(!devices[0].is_default, "重复设备不得提升为默认");
    }

    #[test]
    fn empty_names_fall_back_to_placeholder() {
        assert_eq!(normalize_device_name(""), PLACEHOLDER_DEVICE_NAME);
        assert_eq!(normalize_device_name("   "), PLACEHOLDER_DEVICE_NAME);
        assert_eq!(normalize_device_name(" 扬声器 "), "扬声器");
    }

    #[test]
    fn list_audio_devices_is_deduped_sorted_and_never_panics() {
        let devices = list_audio_devices();
        for list in [&devices.speakers, &devices.microphones] {
            let mut seen = std::collections::HashSet::new();
            let mut passed_default = false;
            for device in list {
                assert!(!device.id.is_empty());
                assert!(!device.name.trim().is_empty());
                assert!(seen.insert(device.id.clone()), "设备 ID 必须唯一");
                if passed_default {
                    assert!(!device.is_default, "默认设备必须排在列表最前");
                }
                if !device.is_default {
                    passed_default = true;
                }
            }
            for pair in list.windows(2) {
                if pair[0].is_default == pair[1].is_default {
                    assert!(
                        pair[0].name.to_lowercase() <= pair[1].name.to_lowercase(),
                        "名称必须忽略大小写有序"
                    );
                }
            }
        }
    }
}
