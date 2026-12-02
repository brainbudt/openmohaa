//! GPU mipmap chain generator for Rgba8Unorm textures using fragment passes.
//!
//! Works across Metal, Vulkan, and DX12 without storage-texture format
//! requirements: target textures only need `TEXTURE_BINDING | COPY_DST | RENDER_ATTACHMENT`.
use wgpu as w;

pub const FORMAT: w::TextureFormat = w::TextureFormat::Rgba8Unorm;

pub struct MipGenerator {
    layout: w::BindGroupLayout,
    opaque: w::RenderPipeline,
    alpha_weighted: w::RenderPipeline,
}

impl MipGenerator {
    pub fn new(device: &w::Device) -> Self {
        let layout = device.create_bind_group_layout(&w::BindGroupLayoutDescriptor {
            label: Some("mipgen input"),
            entries: &[w::BindGroupLayoutEntry {
                binding: 0,
                visibility: w::ShaderStages::FRAGMENT,
                ty: w::BindingType::Texture {
                    sample_type: w::TextureSampleType::Float { filterable: false },
                    view_dimension: w::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            }],
        });
        let pipeline_layout = device.create_pipeline_layout(&w::PipelineLayoutDescriptor {
            label: Some("mipgen layout"),
            bind_group_layouts: &[&layout],
            push_constant_ranges: &[],
        });
        let shader = device.create_shader_module(w::include_wgsl!("mipgen.wgsl"));
        let pipeline = |label, entry| {
            device.create_render_pipeline(&w::RenderPipelineDescriptor {
                label: Some(label),
                layout: Some(&pipeline_layout),
                vertex: w::VertexState {
                    module: &shader,
                    entry_point: Some("triangle"),
                    buffers: &[],
                    compilation_options: Default::default(),
                },
                primitive: Default::default(),
                depth_stencil: None,
                multisample: Default::default(),
                fragment: Some(w::FragmentState {
                    module: &shader,
                    entry_point: Some(entry),
                    compilation_options: Default::default(),
                    targets: &[Some(FORMAT.into())],
                }),
                multiview: None,
                cache: None,
            })
        };
        Self {
            layout,
            opaque: pipeline("mipgen opaque", "opaque"),
            alpha_weighted: pipeline("mipgen alpha-weighted", "alpha_weighted"),
        }
    }

    /// Encode mip levels `1..texture.mip_level_count()` from level `0`.
    ///
    /// Expects `texture` to have format `Rgba8Unorm` and usages including
    /// `TEXTURE_BINDING | RENDER_ATTACHMENT`.
    pub fn generate(
        &self,
        device: &w::Device,
        encoder: &mut w::CommandEncoder,
        texture: &w::Texture,
        transparent: bool,
    ) {
        let levels = texture.mip_level_count();
        debug_assert_eq!(
            texture.format(),
            FORMAT,
            "MipGenerator only supports Rgba8Unorm textures"
        );
        if levels <= 1 || texture.format() != FORMAT {
            return;
        }
        let pipeline = if transparent {
            &self.alpha_weighted
        } else {
            &self.opaque
        };
        let level_view = |mip: u32| {
            texture.create_view(&w::TextureViewDescriptor {
                label: Some("mipgen level"),
                base_mip_level: mip,
                mip_level_count: Some(1),
                base_array_layer: 0,
                array_layer_count: Some(1),
                ..Default::default()
            })
        };
        let mut src = level_view(0);
        for level in 1..levels {
            let dst = level_view(level);
            let group = device.create_bind_group(&w::BindGroupDescriptor {
                label: Some("mipgen source"),
                layout: &self.layout,
                entries: &[w::BindGroupEntry {
                    binding: 0,
                    resource: w::BindingResource::TextureView(&src),
                }],
            });
            let mut pass = encoder.begin_render_pass(&w::RenderPassDescriptor {
                label: Some("mipgen"),
                color_attachments: &[Some(w::RenderPassColorAttachment {
                    view: &dst,
                    resolve_target: None,
                    ops: w::Operations {
                        load: w::LoadOp::Clear(w::Color::TRANSPARENT),
                        store: w::StoreOp::Store,
                    },
                })],
                ..Default::default()
            });
            pass.set_pipeline(pipeline);
            pass.set_bind_group(0, &group, &[]);
            pass.draw(0..3, 0..1);
            drop(pass);
            src = dst;
        }
    }
}

/// Returns `true` if any RGBA8 pixel has alpha `< 255`.
#[allow(dead_code)]
pub fn has_transparency(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|p| p[3] < 255)
}

#[cfg(test)]
mod tests {
    use super::*;
    use image::RgbaImage;

    // Reference CPU implementation matching metal.rs::alpha_mip.
    fn ref_downsample(src: &RgbaImage, width: u32, height: u32, alpha_weighted: bool) -> RgbaImage {
        let (sw, sh) = src.dimensions();
        RgbaImage::from_fn(width, height, |x, y| {
            let (left, right) = (x * sw, (x + 1) * sw);
            let (top, bottom) = (y * sh, (y + 1) * sh);
            let mut weighted = [0u64; 3];
            let mut plain = [0u64; 3];
            let mut alpha = 0u64;
            let area = u64::from(sw) * u64::from(sh);
            for sy in top / height..bottom.div_ceil(height) {
                let dy = bottom.min((sy + 1) * height) - top.max(sy * height);
                for sx in left / width..right.div_ceil(width) {
                    let dx = right.min((sx + 1) * width) - left.max(sx * width);
                    let coverage = u64::from(dx) * u64::from(dy);
                    let pixel = src.get_pixel(sx, sy);
                    let opacity = coverage * u64::from(pixel[3]);
                    alpha += opacity;
                    for c in 0..3 {
                        weighted[c] += opacity * u64::from(pixel[c]);
                        plain[c] += coverage * u64::from(pixel[c]);
                    }
                }
            }
            let (rgb, divisor) = if alpha_weighted && alpha != 0 {
                (weighted, alpha)
            } else {
                (plain, area)
            };
            let [r, g, b] = rgb.map(|sum| ((sum + divisor / 2) / divisor) as u8);
            image::Rgba([r, g, b, ((alpha + area / 2) / area) as u8])
        })
    }

    fn test_device() -> Option<(w::Device, w::Queue)> {
        let instance = w::Instance::new(&w::InstanceDescriptor {
            backends: w::Backends::PRIMARY,
            ..Default::default()
        });
        let Some(adapter) = pollster::block_on(instance.request_adapter(&Default::default()))
        else {
            assert_ne!(
                std::env::var("MOHAA_TEST_METAL").as_deref(),
                Ok("1"),
                "Metal adapter required"
            );
            return None;
        };
        Some(pollster::block_on(adapter.request_device(&Default::default(), None)).unwrap())
    }

    fn read_mip(device: &w::Device, queue: &w::Queue, tex: &w::Texture, level: u32) -> RgbaImage {
        let w = (tex.width() >> level).max(1);
        let h = (tex.height() >> level).max(1);
        let stride = (w * 4).next_multiple_of(w::COPY_BYTES_PER_ROW_ALIGNMENT);
        let buf = device.create_buffer(&w::BufferDescriptor {
            label: Some("mipgen readback"),
            size: u64::from(h) * u64::from(stride),
            usage: w::BufferUsages::MAP_READ | w::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let mut encoder = device.create_command_encoder(&Default::default());
        encoder.copy_texture_to_buffer(
            w::TexelCopyTextureInfo {
                mip_level: level,
                ..tex.as_image_copy()
            },
            w::TexelCopyBufferInfo {
                buffer: &buf,
                layout: w::TexelCopyBufferLayout {
                    offset: 0,
                    bytes_per_row: Some(stride),
                    rows_per_image: None,
                },
            },
            w::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        queue.submit([encoder.finish()]);
        let slice = buf.slice(..);
        let (tx, rx) = std::sync::mpsc::channel();
        slice.map_async(w::MapMode::Read, move |res| {
            let _ = tx.send(res);
        });
        device.poll(w::Maintain::Wait);
        rx.recv().unwrap().unwrap();
        let mut img = RgbaImage::new(w, h);
        for (src, dst) in slice
            .get_mapped_range()
            .chunks_exact(stride as usize)
            .zip(img.chunks_exact_mut(w as usize * 4))
        {
            dst.copy_from_slice(&src[..dst.len()]);
        }
        buf.unmap();
        img
    }

    fn run_gpu_mips(
        device: &w::Device,
        queue: &w::Queue,
        mipgen: &MipGenerator,
        src: &RgbaImage,
        transparent: bool,
    ) -> Vec<RgbaImage> {
        let (w, h) = src.dimensions();
        let levels = w.max(h).ilog2() + 1;
        let tex = device.create_texture(&w::TextureDescriptor {
            label: Some("mipgen test"),
            size: w::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: levels,
            sample_count: 1,
            dimension: w::TextureDimension::D2,
            format: FORMAT,
            usage: w::TextureUsages::TEXTURE_BINDING
                | w::TextureUsages::COPY_DST
                | w::TextureUsages::RENDER_ATTACHMENT
                | w::TextureUsages::COPY_SRC,
            view_formats: &[],
        });
        queue.write_texture(
            tex.as_image_copy(),
            src,
            w::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: None,
            },
            tex.size(),
        );
        let mut encoder = device.create_command_encoder(&Default::default());
        mipgen.generate(device, &mut encoder, &tex, transparent);
        queue.submit([encoder.finish()]);
        (0..levels)
            .map(|level| read_mip(device, queue, &tex, level))
            .collect()
    }

    #[test]
    fn transparency_helper_checks_alpha_channel() {
        assert!(!has_transparency(&[10, 20, 30, 255, 0, 0, 0, 255]));
        assert!(has_transparency(&[10, 20, 30, 255, 0, 0, 0, 254]));
        assert!(!has_transparency(&[]));
    }

    #[test]
    fn gpu_alpha_weighted_matches_metal_edge_cases() {
        let Some((device, queue)) = test_device() else {
            return;
        };
        let mipgen = MipGenerator::new(&device);

        // Transparent black next to opaque white must keep white color (no dark halo).
        let edge = RgbaImage::from_raw(2, 1, vec![0, 0, 0, 0, 255, 255, 255, 255]).unwrap();
        let mips = run_gpu_mips(&device, &queue, &mipgen, &edge, true);
        assert_eq!(mips.len(), 2);
        assert_eq!(mips[1].get_pixel(0, 0).0, [255, 255, 255, 128]);

        // Fully transparent odd-width strip falls back to plain area average.
        let zero_alpha =
            RgbaImage::from_raw(3, 1, vec![0, 0, 0, 0, 0, 0, 0, 0, 0, 255, 0, 0]).unwrap();
        let mips = run_gpu_mips(&device, &queue, &mipgen, &zero_alpha, true);
        assert_eq!(mips.len(), 2);
        assert_eq!(mips[1].get_pixel(0, 0).0, [0, 85, 0, 0]);
    }

    #[test]
    fn gpu_mips_match_reference_for_even_and_odd_sizes() {
        let Some((device, queue)) = test_device() else {
            return;
        };
        let mipgen = MipGenerator::new(&device);

        let mut seed = 0x51a7_c319u32;
        let mut next_u8 = || {
            seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
            (seed >> 24) as u8
        };

        for (w, h) in [
            (16, 16),
            (15, 15),
            (7, 5),
            (13, 1),
            (1, 9),
            (1, 1),
            (33, 18),
        ] {
            for transparent in [false, true] {
                let src = RgbaImage::from_fn(w, h, |x, y| {
                    let a = if !transparent {
                        255
                    } else if (x + y) % 3 == 0 {
                        0
                    } else if (x * 5 + y) % 4 == 0 {
                        255
                    } else {
                        next_u8()
                    };
                    image::Rgba([next_u8(), next_u8(), next_u8(), a])
                });
                let gpu_mips = run_gpu_mips(&device, &queue, &mipgen, &src, transparent);
                assert_eq!(gpu_mips[0].as_raw(), src.as_raw());
                for level in 1..gpu_mips.len() {
                    let prev_gpu = &gpu_mips[level - 1];
                    let (dw, dh) = gpu_mips[level].dimensions();
                    let expected = ref_downsample(prev_gpu, dw, dh, transparent);
                    for (px, (g, e)) in gpu_mips[level]
                        .as_raw()
                        .iter()
                        .zip(expected.as_raw())
                        .enumerate()
                    {
                        assert!(
                            g.abs_diff(*e) <= 1,
                            "size {w}x{h} transparent={transparent} level={level} byte={px}: gpu={g} ref={e}"
                        );
                    }
                }
            }
        }
    }
}
