use crate::color::Rgba;
use crate::error::CoreError;
use crate::geometry::{PhysicalPoint, PhysicalRect};

/// PNG 压缩级别（对应设置页「快速 / 标准 / 高压缩」）。
#[derive(Debug, Clone, Copy, PartialEq, Eq, Default)]
pub enum PngCompressionLevel {
    /// 快速：编码最快，体积最大。
    Fast,
    /// 标准：速度与体积均衡（默认）。
    #[default]
    Balanced,
    /// 高压缩：编码较慢，体积最小。
    Best,
}

impl PngCompressionLevel {
    pub fn from_key(key: &str) -> Self {
        match key.trim().to_ascii_lowercase().as_str() {
            "fast" => Self::Fast,
            "best" => Self::Best,
            _ => Self::Balanced,
        }
    }

    pub const fn as_key(self) -> &'static str {
        match self {
            Self::Fast => "fast",
            Self::Balanced => "balanced",
            Self::Best => "best",
        }
    }

    const fn to_png(self) -> png::Compression {
        match self {
            Self::Fast => png::Compression::Fast,
            Self::Balanced => png::Compression::Balanced,
            Self::Best => png::Compression::High,
        }
    }
}

/// 截屏帧缓冲，采用自顶向下的 32 位 BGRA 布局，直接对齐 DXGI 与 Win32 DIB 避免绘制时通道重排。
#[derive(Debug, Clone)]
pub struct CapturedFrame {
    pub bounds: PhysicalRect,
    pub bgra: Vec<u8>,
}

impl CapturedFrame {
    pub fn new(bounds: PhysicalRect, bgra: Vec<u8>) -> Result<Self, CoreError> {
        let expected = (bounds.width as usize)
            .saturating_mul(bounds.height as usize)
            .saturating_mul(4);
        if bounds.is_empty() || bgra.len() != expected {
            return Err(CoreError::InvalidDimensions {
                width: bounds.width,
                height: bounds.height,
                buffer_len: bgra.len(),
            });
        }
        Ok(Self { bounds, bgra })
    }

    pub const fn width(&self) -> u32 {
        self.bounds.width
    }

    pub const fn height(&self) -> u32 {
        self.bounds.height
    }

    pub fn row_bytes(&self, local_y: u32) -> Option<&[u8]> {
        if local_y >= self.bounds.height {
            return None;
        }
        let stride = self.bounds.width as usize * 4;
        let start = local_y as usize * stride;
        Some(&self.bgra[start..start + stride])
    }

    pub fn pixel_at_local(&self, x: u32, y: u32) -> Option<Rgba> {
        if x >= self.bounds.width || y >= self.bounds.height {
            return None;
        }
        let offset = ((y as usize) * (self.bounds.width as usize) + (x as usize)) * 4;
        let p = &self.bgra[offset..offset + 4];
        Some(Rgba::from_bgra([p[0], p[1], p[2], p[3]]))
    }

    pub fn pixel_at_global(&self, pt: PhysicalPoint) -> Option<Rgba> {
        if !self.bounds.contains(pt) {
            return None;
        }
        self.pixel_at_local((pt.x - self.bounds.x) as u32, (pt.y - self.bounds.y) as u32)
    }

    pub fn crop_global(&self, rect: PhysicalRect) -> Option<Self> {
        let clipped = self.bounds.intersect(&rect)?;
        let src_x = (clipped.x - self.bounds.x) as usize;
        let src_y = (clipped.y - self.bounds.y) as usize;
        let dst_w = clipped.width as usize;
        let dst_h = clipped.height as usize;
        let src_stride = self.bounds.width as usize * 4;
        let dst_stride = dst_w * 4;

        let mut out = vec![0u8; dst_stride * dst_h];
        for row in 0..dst_h {
            let src_start = (src_y + row) * src_stride + src_x * 4;
            let dst_start = row * dst_stride;
            out[dst_start..dst_start + dst_stride]
                .copy_from_slice(&self.bgra[src_start..src_start + dst_stride]);
        }

        Some(Self {
            bounds: clipped,
            bgra: out,
        })
    }

    /// 以标准压缩级别编码 PNG，保留每像素 alpha 通道（成品圆角/阴影透明边缘依赖 alpha）。
    pub fn encode_png(&self) -> Result<Vec<u8>, CoreError> {
        self.encode_png_with_level(PngCompressionLevel::Balanced)
    }

    /// 按指定压缩级别编码 PNG；各压缩级别只改变文件体积与耗时，解码后的 RGBA 像素必须完全一致。
    pub fn encode_png_with_level(&self, level: PngCompressionLevel) -> Result<Vec<u8>, CoreError> {
        let mut rgba = Vec::with_capacity(self.bgra.len());
        for &[b, g, r, a] in self.bgra.as_chunks::<4>().0 {
            rgba.extend_from_slice(&[r, g, b, a]);
        }

        let mut out = Vec::new();
        {
            let mut encoder = png::Encoder::new(&mut out, self.width(), self.height());
            encoder.set_color(png::ColorType::Rgba);
            encoder.set_depth(png::BitDepth::Eight);
            encoder.set_compression(level.to_png());
            let mut writer = encoder.write_header()?;
            writer.write_image_data(&rgba)?;
        }
        Ok(out)
    }

    /// 编码为 24 位真彩色 BMP（自底向上、每行 4 字节对齐，忽略 alpha 通道）。
    pub fn encode_bmp(&self) -> Vec<u8> {
        const FILE_HEADER_LEN: usize = 14;
        const INFO_HEADER_LEN: usize = 40;
        let width = self.width() as usize;
        let height = self.height() as usize;
        let row_raw = width * 3;
        let row_stride = (row_raw + 3) & !3;
        let pixel_bytes = row_stride * height;
        let file_size = FILE_HEADER_LEN + INFO_HEADER_LEN + pixel_bytes;

        let mut out = Vec::with_capacity(file_size);
        // BITMAPFILEHEADER
        out.extend_from_slice(b"BM");
        out.extend_from_slice(&(file_size as u32).to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&((FILE_HEADER_LEN + INFO_HEADER_LEN) as u32).to_le_bytes());
        // BITMAPINFOHEADER
        out.extend_from_slice(&(INFO_HEADER_LEN as u32).to_le_bytes());
        out.extend_from_slice(&(width as i32).to_le_bytes());
        out.extend_from_slice(&(height as i32).to_le_bytes());
        out.extend_from_slice(&1u16.to_le_bytes());
        out.extend_from_slice(&24u16.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&(pixel_bytes as u32).to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes());
        out.extend_from_slice(&2835i32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());
        out.extend_from_slice(&0u32.to_le_bytes());

        let padding = [0u8; 3];
        for y in (0..height).rev() {
            let row_start = y * width * 4;
            let row = &self.bgra[row_start..row_start + width * 4];
            for &[b, g, r, _] in row.as_chunks::<4>().0 {
                out.extend_from_slice(&[b, g, r]);
            }
            out.extend_from_slice(&padding[..row_stride - row_raw]);
        }
        out
    }

    /// 从内存中的 PNG 字节流解码还原为自顶向下 32 位 BGRA 帧（供历史记录与贴图压缩归档复用）。
    pub fn decode_png(origin: PhysicalPoint, png_bytes: &[u8]) -> Option<Self> {
        let decoder = png::Decoder::new(std::io::Cursor::new(png_bytes));
        let mut reader = decoder.read_info().ok()?;
        let mut buf = vec![0u8; reader.output_buffer_size()?];
        let info = reader.next_frame(&mut buf).ok()?;
        let bytes = &buf[..info.buffer_size()];
        let w = info.width;
        let h = info.height;
        let mut bgra = vec![0u8; (w as usize).checked_mul(h as usize)?.checked_mul(4)?];

        match info.color_type {
            png::ColorType::Rgba => {
                for (src, dst) in bytes
                    .as_chunks::<4>()
                    .0
                    .iter()
                    .zip(bgra.as_chunks_mut::<4>().0.iter_mut())
                {
                    *dst = [src[2], src[1], src[0], src[3]];
                }
            }
            png::ColorType::Rgb => {
                for (src, dst) in bytes
                    .as_chunks::<3>()
                    .0
                    .iter()
                    .zip(bgra.as_chunks_mut::<4>().0.iter_mut())
                {
                    *dst = [src[2], src[1], src[0], 255];
                }
            }
            _ => return None,
        }

        Self::new(PhysicalRect::new(origin.x, origin.y, w, h), bgra).ok()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::geometry::PhysicalPoint;

    fn decode_png_rgba(bytes: &[u8]) -> (u32, u32, png::ColorType, Vec<u8>) {
        let decoder = png::Decoder::new(std::io::Cursor::new(bytes));
        let mut reader = decoder.read_info().unwrap();
        let mut buf = vec![0u8; reader.output_buffer_size().unwrap()];
        let info = reader.next_frame(&mut buf).unwrap();
        buf.truncate(info.buffer_size());
        (info.width, info.height, info.color_type, buf)
    }

    fn sample_frame() -> CapturedFrame {
        let width = 96u32;
        let height = 64u32;
        let mut bgra = Vec::with_capacity((width * height * 4) as usize);
        for y in 0..height {
            for x in 0..width {
                let block = (x / 8 + y / 8) % 2 == 0;
                let b = if block { (x * 4) as u8 } else { (y * 5) as u8 };
                let g = ((x * 7 + y * 3) % 256) as u8;
                let r = ((x * 11 + y * 13) % 256) as u8;
                let a = [0u8, 64, 128, 200, 255][((x + y) % 5) as usize];
                bgra.extend_from_slice(&[b, g, r, a]);
            }
        }
        CapturedFrame::new(PhysicalRect::new(0, 0, width, height), bgra).unwrap()
    }

    fn le_u16(bytes: &[u8], offset: usize) -> u16 {
        u16::from_le_bytes(bytes[offset..offset + 2].try_into().unwrap())
    }

    fn le_u32(bytes: &[u8], offset: usize) -> u32 {
        u32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    fn le_i32(bytes: &[u8], offset: usize) -> i32 {
        i32::from_le_bytes(bytes[offset..offset + 4].try_into().unwrap())
    }

    #[test]
    fn png_compression_level_keys_map_to_and_from_strings() {
        assert_eq!(
            PngCompressionLevel::from_key("fast"),
            PngCompressionLevel::Fast
        );
        assert_eq!(
            PngCompressionLevel::from_key(" Best "),
            PngCompressionLevel::Best
        );
        assert_eq!(
            PngCompressionLevel::from_key("unknown"),
            PngCompressionLevel::Balanced
        );
        assert_eq!(
            PngCompressionLevel::default(),
            PngCompressionLevel::Balanced
        );
        assert_eq!(PngCompressionLevel::Fast.as_key(), "fast");
        assert_eq!(PngCompressionLevel::Balanced.as_key(), "balanced");
        assert_eq!(PngCompressionLevel::Best.as_key(), "best");
    }

    #[test]
    fn png_compression_levels_preserve_pixels_and_best_is_not_larger_than_fast() {
        let frame = sample_frame();
        let fast = frame
            .encode_png_with_level(PngCompressionLevel::Fast)
            .unwrap();
        let balanced = frame
            .encode_png_with_level(PngCompressionLevel::Balanced)
            .unwrap();
        let best = frame
            .encode_png_with_level(PngCompressionLevel::Best)
            .unwrap();
        assert!(
            best.len() <= fast.len(),
            "best={} fast={} balanced={}",
            best.len(),
            fast.len(),
            balanced.len()
        );

        let expected_rgba: Vec<u8> = frame
            .bgra
            .as_chunks::<4>()
            .0
            .iter()
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], pixel[3]])
            .collect();
        for bytes in [&fast, &balanced, &best] {
            let (width, height, color_type, rgba) = decode_png_rgba(bytes);
            assert_eq!((width, height), (frame.width(), frame.height()));
            assert_eq!(color_type, png::ColorType::Rgba);
            assert_eq!(rgba, expected_rgba);

            let decoded = CapturedFrame::decode_png(PhysicalPoint::new(3, 4), bytes).unwrap();
            assert_eq!(
                decoded.bounds,
                PhysicalRect::new(3, 4, frame.width(), frame.height())
            );
            assert_eq!(decoded.bgra, frame.bgra);
        }
    }

    #[test]
    fn png_roundtrip_preserves_alpha() {
        let bounds = PhysicalRect::new(1, 2, 4, 1);
        let pixels: [[u8; 4]; 4] = [
            [0x10, 0x20, 0x30, 0x00], // 全透明
            [0x11, 0x22, 0x33, 0x01],
            [0x44, 0x55, 0x66, 0x80],
            [0x77, 0x88, 0x99, 0xFF],
        ];
        let bgra: Vec<u8> = pixels.iter().flatten().copied().collect();
        let frame = CapturedFrame::new(bounds, bgra).unwrap();

        let png_bytes = frame.encode_png().unwrap();
        let (width, height, color_type, rgba) = decode_png_rgba(&png_bytes);
        assert_eq!((width, height), (4, 1));
        assert_eq!(color_type, png::ColorType::Rgba);
        let expected_rgba: Vec<u8> = pixels
            .iter()
            .flat_map(|pixel| [pixel[2], pixel[1], pixel[0], pixel[3]])
            .collect();
        assert_eq!(rgba, expected_rgba);

        let decoded = CapturedFrame::decode_png(PhysicalPoint::new(1, 2), &png_bytes).unwrap();
        assert_eq!(decoded.bounds, bounds);
        assert_eq!(decoded.bgra, frame.bgra);
    }

    #[test]
    fn bmp_header_alignment_and_pixel_roundtrip() {
        // 宽度 3：每行原始 9 字节 + 3 字节填充，共 12 字节；高度 2。
        let frame = CapturedFrame::new(
            PhysicalRect::new(7, 9, 3, 2),
            vec![
                // 顶行：B,G,R,A
                1, 2, 3, 0, 4, 5, 6, 128, 7, 8, 9, 255, //
                // 底行
                10, 11, 12, 0, 13, 14, 15, 64, 16, 17, 18, 255,
            ],
        )
        .unwrap();
        let bmp = frame.encode_bmp();
        let row_stride = 12usize;
        let pixel_bytes = row_stride * 2;

        assert_eq!(&bmp[0..2], b"BM");
        assert_eq!(le_u32(&bmp, 2) as usize, bmp.len());
        assert_eq!(le_u32(&bmp, 2) as usize, 54 + pixel_bytes);
        assert_eq!(le_u16(&bmp, 6), 0);
        assert_eq!(le_u16(&bmp, 8), 0);
        assert_eq!(le_u32(&bmp, 10), 54);
        // BITMAPINFOHEADER：宽、正高度（自底向上）、1 平面、24 位、BI_RGB。
        assert_eq!(le_u32(&bmp, 14), 40);
        assert_eq!(le_i32(&bmp, 18), 3);
        assert_eq!(le_i32(&bmp, 22), 2);
        assert_eq!(le_u16(&bmp, 26), 1);
        assert_eq!(le_u16(&bmp, 28), 24);
        assert_eq!(le_u32(&bmp, 30), 0);
        assert_eq!(le_u32(&bmp, 34) as usize, pixel_bytes);
        assert_eq!(bmp.len(), 54 + pixel_bytes);

        // 自底向上：首行像素来自源帧最后一行；BGR 顺序并忽略 alpha。
        let data = &bmp[54..];
        assert_eq!(&data[0..9], &[10, 11, 12, 13, 14, 15, 16, 17, 18]);
        assert_eq!(&data[9..12], &[0, 0, 0]);
        assert_eq!(&data[12..21], &[1, 2, 3, 4, 5, 6, 7, 8, 9]);
        assert_eq!(&data[21..24], &[0, 0, 0]);

        // 不同宽度下行 4 字节对齐与像素字节逐一核对。
        for width in 1u32..=6 {
            let w = width as usize;
            let pixels: Vec<u8> = (0..(w * 2 * 4)).map(|i| (i % 251) as u8).collect();
            let frame = CapturedFrame::new(PhysicalRect::new(0, 0, width, 2), pixels).unwrap();
            let bmp = frame.encode_bmp();
            let stride = (w * 3 + 3) & !3;
            assert_eq!(le_i32(&bmp, 18), width as i32);
            assert_eq!(le_i32(&bmp, 22), 2);
            assert_eq!(le_u16(&bmp, 28), 24);
            assert_eq!(le_u32(&bmp, 34) as usize, stride * 2);
            assert_eq!(le_u32(&bmp, 2) as usize, bmp.len());
            assert_eq!(bmp.len(), 54 + stride * 2);

            let data = &bmp[54..];
            for row in 0..2usize {
                let src_y = 1 - row;
                for x in 0..w {
                    let src = (src_y * w + x) * 4;
                    let dst = row * stride + x * 3;
                    assert_eq!(
                        &data[dst..dst + 3],
                        &[frame.bgra[src], frame.bgra[src + 1], frame.bgra[src + 2]]
                    );
                }
                assert!(data[row * stride + w * 3..(row + 1) * stride]
                    .iter()
                    .all(|&pad| pad == 0));
            }
        }
    }
}
