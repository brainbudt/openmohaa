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
    request(ImageFormat::Tga, "tga")
}
extern "C" fn jpeg() {
    request(ImageFormat::Jpeg, "jpg")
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
                .map(|i| CString::new(format!("screenshots/shot{i:04}.{ext}")).unwrap())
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
