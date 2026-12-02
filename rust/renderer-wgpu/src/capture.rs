//! A console request captures the next presented frame, including its ordered UI passes.
use crate::{IMPORTS, abi::RefImport, assets, log, with};
use image::{DynamicImage, ImageFormat, RgbaImage};
use std::{ffi::CString, io::Cursor};
use std::{
    fs,
    io::{BufWriter, Write},
    path::Path,
    sync::atomic::{AtomicU64, Ordering},
};
use wgpu as w;

pub struct Request {
    path: CString,
    format: ImageFormat,
    size: Option<[u32; 2]>,
    silent: bool,
}

thread_local! {static REGISTERED: std::cell::Cell<bool> = const { std::cell::Cell::new(false) };}
pub fn register(ri: &RefImport) {
    if let Some(add) = ri.Cmd_AddCommand
        && !REGISTERED.replace(true)
    {
        unsafe {
            add(c"screenshot".as_ptr(), Some(tga));
            add(c"screenshotJPEG".as_ptr(), Some(jpeg));
        }
    }
}
pub fn unregister(ri: &RefImport) {
    if REGISTERED.replace(false)
        && let Some(remove) = ri.Cmd_RemoveCommand
    {
        unsafe {
            remove(c"screenshot".as_ptr());
            remove(c"screenshotJPEG".as_ptr());
        }
    }
}
extern "C" fn tga() {
    let _ = std::panic::catch_unwind(|| request(ImageFormat::Tga, "tga"));
}
extern "C" fn jpeg() {
    let _ = std::panic::catch_unwind(|| request(ImageFormat::Jpeg, "jpg"));
}
fn request(format: ImageFormat, ext: &str) {
    let ri = IMPORTS.get();
    let Some(argv) = ri.Cmd_Argv else { return };
    let arg = |i| assets::name(unsafe { argv(i) });
    let name = arg(1);
    let silent = name == "silent";
    let size = arg(2)
        .parse()
        .ok()
        .zip(arg(3).parse().ok())
        .and_then(|(w, h)| {
            (w > 0
                && h > 0
                && w <= 16384
                && h <= 16384
                && u64::from(w) * u64::from(h) <= 64 * 1024 * 1024)
                .then_some([w, h])
        });
    with(|r| {
        let path = if silent || name.is_empty() {
            (0..10000)
                .filter_map(|i| CString::new(format!("screenshots/shot{i:04}.{ext}")).ok())
                .find(|p| {
                    !r.ui.captures.iter().any(|req| &req.path == p)
                        && ri
                            .FS_FileExists
                            .is_some_and(|f| unsafe { f(p.as_ptr()) == 0 })
                })
        } else if name.contains('/') {
            CString::new(name).ok()
        } else {
            CString::new(format!("screenshots/{name}.{ext}")).ok()
        };
        if let Some(path) = path {
            r.ui.request_capture(
                Request {
                    path,
                    format,
                    size,
                    silent,
                },
                size.is_some(),
            )
        } else {
            log("wgpu: unable to select screenshot filename\n")
        }
    });
}

pub fn read(
    device: &w::Device,
    queue: &w::Queue,
    texture: &w::Texture,
) -> Result<RgbaImage, String> {
    let (width, height) = (texture.width(), texture.height());
    let stride = (width * 4).next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
    let size = u64::from(height) * u64::from(stride);
    if size > device.limits().max_buffer_size {
        return Err("frame exceeds staging buffer limit".into());
    }
    let buffer = device.create_buffer(&w::BufferDescriptor {
        label: Some("screenshot pixels"),
        size,
        usage: w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST,
        mapped_at_creation: false,
    });
    let mut encoder = device.create_command_encoder(&Default::default());
    encoder.copy_texture_to_buffer(
        texture.as_image_copy(),
        w::TexelCopyBufferInfo {
            buffer: &buffer,
            layout: w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(stride),
                rows_per_image: None,
            },
        },
        texture.size(),
    );
    queue.submit([encoder.finish()]);
    let slice = buffer.slice(..);
    let (tx, rx) = std::sync::mpsc::channel();
    slice.map_async(w::MapMode::Read, move |res| {
        let _ = tx.send(res);
    });
    device.poll(w::Maintain::Wait);
    rx.recv()
        .map_err(|e| e.to_string())?
        .map_err(|e| e.to_string())?;
    let bgra = matches!(
        texture.format(),
        w::TextureFormat::Bgra8Unorm | w::TextureFormat::Bgra8UnormSrgb
    );
    let mut img = RgbaImage::new(width, height);
    for (src, dst) in slice
        .get_mapped_range()
        .chunks_exact(stride as usize)
        .zip(img.chunks_exact_mut(width as usize * 4))
    {
        dst.copy_from_slice(&src[..dst.len()]);
        for p in dst.as_chunks_mut::<4>().0 {
            if bgra {
                p.swap(0, 2)
            }
            p[3] = 255;
        }
    }
    buffer.unmap();
    Ok(img)
}
pub fn write(img: RgbaImage, requests: Vec<Request>) {
    let img = DynamicImage::ImageRgba8(img);
    if let Some(write) = IMPORTS.get().FS_WriteFile {
        for req in requests {
            let resized;
            let src = if let Some([w, h]) = req.size {
                resized = img.resize_exact(w, h, image::imageops::FilterType::Triangle);
                &resized
            } else {
                &img
            };
            let mut out = Cursor::new(Vec::new());
            let rgb = DynamicImage::ImageRgb8(src.to_rgb8());
            let encoded = if req.format == ImageFormat::Tga {
                rgb.write_with_encoder(image::codecs::tga::TgaEncoder::new(&mut out).disable_rle())
            } else {
                rgb.write_to(&mut out, req.format)
            };
            if let Err(e) = encoded {
                log(&format!("wgpu screenshot: {e}\n"));
                continue;
            }
            let bytes = out.into_inner();
            if let Ok(len) = i32::try_from(bytes.len()) {
                unsafe { write(req.path.as_ptr(), bytes.as_ptr().cast(), len) }
            }
            if !req.silent {
                log(&format!("Wrote {}\n", req.path.to_string_lossy()))
            }
        }
    }
    if let Some(path) = std::env::var_os("MOHAA_WGPU_DUMP_PNG")
        && let Err(e) = dump_png(&img, Path::new(&path))
    {
        log(&format!("wgpu PNG: {e}\n"));
    }
}
// The comparison harness watches this path while the frame is being encoded.
fn dump_png(img: &DynamicImage, path: &Path) -> image::ImageResult<()> {
    static SEQUENCE: AtomicU64 = AtomicU64::new(0);
    let mut name = path.as_os_str().to_owned();
    name.push(format!(
        ".{}.{}.tmp",
        std::process::id(),
        SEQUENCE.fetch_add(1, Ordering::Relaxed)
    ));
    let tmp = Path::new(&name);
    let file = fs::File::create_new(tmp)?;
    let result = (|| {
        let mut writer = BufWriter::new(file);
        img.write_to(&mut writer, ImageFormat::Png)?;
        writer.flush()?;
        drop(writer);
        fs::rename(tmp, path)?;
        Ok(())
    })();
    if result.is_err() {
        let _ = fs::remove_file(tmp);
    }
    result
}

#[allow(dead_code)]
pub const AVI_LINE_PADDING: usize = 4;
#[allow(dead_code)]
pub const AVI_MJPEG_QUALITY: u8 = 90;

/// Encode a top-down RGBA frame into `encode_buf` in the format expected by
/// `CL_WriteAVIVideoFrame` (matching `code/renderergl1/tr_init.c::RB_TakeVideoFrameCmd`).
///
/// - When `motion_jpeg` is `true`, writes a top-down baseline JPEG (quality `90`),
///   reusing `capture_buf` as temporary RGB scratch when large enough.
/// - When `motion_jpeg` is `false`, writes bottom-up 24-bit BGR (`BI_RGB`) with each
///   scanline zero-padded to `AVI_LINE_PADDING` (4) bytes.
///
/// Returns the encoded byte count written into `encode_buf`, or `None` if dimensions
/// are invalid, `encode_buf` is too small, or JPEG encoding fails.
#[allow(dead_code)]
pub fn encode_video_frame(
    img: &RgbaImage,
    width: i32,
    height: i32,
    capture_buf: &mut [u8],
    encode_buf: &mut [u8],
    motion_jpeg: bool,
) -> Option<usize> {
    encode_video_frame_with_quality(
        img,
        width,
        height,
        capture_buf,
        encode_buf,
        motion_jpeg,
        AVI_MJPEG_QUALITY,
    )
}

/// Like [`encode_video_frame`], with an explicit Motion-JPEG quality (`1..=100`).
#[allow(dead_code)]
pub fn encode_video_frame_with_quality(
    img: &RgbaImage,
    width: i32,
    height: i32,
    capture_buf: &mut [u8],
    encode_buf: &mut [u8],
    motion_jpeg: bool,
    quality: u8,
) -> Option<usize> {
    let w = u32::try_from(width).ok().filter(|&v| v > 0)?;
    let h = u32::try_from(height).ok().filter(|&v| v > 0)?;
    if img.width() == 0 || img.height() == 0 {
        return None;
    }
    let w_usize = usize::try_from(w).ok()?;
    let h_usize = usize::try_from(h).ok()?;
    let line_len = w_usize.checked_mul(3)?;

    let resized;
    let src = if img.width() == w && img.height() == h {
        img
    } else {
        resized = image::imageops::resize(img, w, h, image::imageops::FilterType::Triangle);
        &resized
    };

    if motion_jpeg {
        let rgb_len = line_len.checked_mul(h_usize)?;
        let mut fallback = Vec::new();
        let rgb = if capture_buf.len() >= rgb_len {
            &mut capture_buf[..rgb_len]
        } else {
            fallback.resize(rgb_len, 0);
            &mut fallback[..]
        };
        for (rgba, dst) in src
            .as_raw()
            .as_chunks::<4>()
            .0
            .iter()
            .zip(rgb.as_chunks_mut::<3>().0)
        {
            dst[0] = rgba[0];
            dst[1] = rgba[1];
            dst[2] = rgba[2];
        }
        let mut out = Cursor::new(&mut *encode_buf);
        let mut encoder =
            image::codecs::jpeg::JpegEncoder::new_with_quality(&mut out, quality.clamp(1, 100));
        encoder
            .encode(rgb, w, h, image::ExtendedColorType::Rgb8)
            .ok()?;
        usize::try_from(out.position()).ok()
    } else {
        let avi_pad_width = line_len.checked_next_multiple_of(AVI_LINE_PADDING)?;
        let pad_len = avi_pad_width - line_len;
        let total = avi_pad_width.checked_mul(h_usize)?;
        if encode_buf.len() < total {
            return None;
        }
        let src_stride = w_usize.checked_mul(4)?;
        let raw = src.as_raw();
        let mut dst_off = 0usize;
        // AVI BI_RGB with positive biHeight expects bottom-up BGR rows padded to 4 bytes.
        for y in (0..h_usize).rev() {
            let row = &raw[y * src_stride..(y + 1) * src_stride];
            for px in row.as_chunks::<4>().0 {
                encode_buf[dst_off] = px[2];
                encode_buf[dst_off + 1] = px[1];
                encode_buf[dst_off + 2] = px[0];
                dst_off += 3;
            }
            if pad_len != 0 {
                encode_buf[dst_off..dst_off + pad_len].fill(0);
                dst_off += pad_len;
            }
        }
        Some(total)
    }
}

/// Read back `texture` from the GPU and encode it into `encode_buf` for AVI output.
#[allow(dead_code, clippy::too_many_arguments)]
pub fn read_video_frame(
    device: &w::Device,
    queue: &w::Queue,
    texture: &w::Texture,
    width: i32,
    height: i32,
    capture_buf: &mut [u8],
    encode_buf: &mut [u8],
    motion_jpeg: bool,
) -> Result<usize, String> {
    let img = read(device, queue, texture)?;
    encode_video_frame(&img, width, height, capture_buf, encode_buf, motion_jpeg)
        .ok_or_else(|| "failed to encode AVI video frame".into())
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn uncompressed_avi_is_bottom_up_bgr_with_4_byte_row_padding() {
        // 3x2 image: line_len = 9, avipadwidth = 12, pad = 3, total = 24 bytes.
        // Top row (y=0): red, green, blue. Bottom row (y=1): yellow, cyan, white.
        let img = RgbaImage::from_raw(
            3,
            2,
            vec![
                255, 0, 0, 255, 0, 255, 0, 255, 0, 0, 255, 255, // y = 0 (top)
                255, 255, 0, 255, 0, 255, 255, 255, 255, 255, 255, 128, // y = 1 (bottom)
            ],
        )
        .unwrap();
        let mut capture_buf = vec![0xAA; 3 * 2 * 4];
        let mut encode_buf = vec![0xFF; 3 * 2 * 4];
        let written =
            encode_video_frame(&img, 3, 2, &mut capture_buf, &mut encode_buf, false).unwrap();
        assert_eq!(written, 24);
        assert_eq!(
            &encode_buf[..24],
            &[
                // Bottom row first (y=1) in BGR + 3 zero padding bytes:
                0, 255, 255, 255, 255, 0, 255, 255, 255, 0, 0, 0,
                // Top row second (y=0) in BGR + 3 zero padding bytes:
                0, 0, 255, 0, 255, 0, 255, 0, 0, 0, 0, 0,
            ]
        );
    }

    #[test]
    fn motion_jpeg_preserves_top_down_orientation_and_dimensions() {
        let img = RgbaImage::from_fn(16, 16, |_, y| {
            if y < 8 {
                image::Rgba([240, 20, 20, 255])
            } else {
                image::Rgba([20, 20, 240, 255])
            }
        });
        let mut capture_buf = vec![0u8; 16 * 16 * 4];
        let mut encode_buf = vec![0u8; 4096];
        let len =
            encode_video_frame(&img, 16, 16, &mut capture_buf, &mut encode_buf, true).unwrap();
        assert!(len > 4);
        assert_eq!(&encode_buf[..2], &[0xFF, 0xD8]);
        assert_eq!(&encode_buf[len - 2..len], &[0xFF, 0xD9]);

        let decoded = image::load_from_memory_with_format(&encode_buf[..len], ImageFormat::Jpeg)
            .unwrap()
            .to_rgb8();
        assert_eq!(decoded.dimensions(), (16, 16));
        let top = decoded.get_pixel(8, 2).0;
        let bottom = decoded.get_pixel(8, 13).0;
        assert!(
            top[0] > 180 && top[2] < 80,
            "top pixel should be red: {top:?}"
        );
        assert!(
            bottom[2] > 180 && bottom[0] < 80,
            "bottom pixel should be blue: {bottom:?}"
        );

        // Also works when capture_buf is empty (fallback scratch) and when resizing.
        let mut small_encode = vec![0u8; 4096];
        let small_len = encode_video_frame(&img, 8, 8, &mut [], &mut small_encode, true).unwrap();
        let decoded_small =
            image::load_from_memory_with_format(&small_encode[..small_len], ImageFormat::Jpeg)
                .unwrap()
                .to_rgb8();
        assert_eq!(decoded_small.dimensions(), (8, 8));
        // An undersized encode buffer fails gracefully instead of panicking.
        let mut tiny_encode = vec![0u8; 128];
        assert!(encode_video_frame(&img, 8, 8, &mut [], &mut tiny_encode, true).is_none());
    }

    #[test]
    fn encode_video_frame_rejects_invalid_dimensions_and_short_buffers() {
        let img = RgbaImage::from_pixel(4, 4, image::Rgba([10, 20, 30, 255]));
        let mut cap = vec![0u8; 64];
        let mut enc = vec![0u8; 64];
        assert!(encode_video_frame(&img, 0, 4, &mut cap, &mut enc, false).is_none());
        assert!(encode_video_frame(&img, 4, -1, &mut cap, &mut enc, false).is_none());
        assert!(encode_video_frame(&img, 4, 4, &mut cap, &mut enc[..47], false).is_none());
        assert!(encode_video_frame(&img, 4, 4, &mut cap, &mut enc[..4], true).is_none());
        assert!(
            encode_video_frame(&RgbaImage::new(0, 0), 4, 4, &mut cap, &mut enc, false).is_none()
        );
    }
}
