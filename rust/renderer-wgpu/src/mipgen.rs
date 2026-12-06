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
    #[allow(dead_code)]
    pub fn new(device: &w::Device) -> Self {
        Self::new_with_cache(device, None)
    }

    pub fn new_with_cache(device: &w::Device, cache: Option<&w::PipelineCache>) -> Self {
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
        // SAFETY: mipgen.wgsl is a static, trusted internal shader whose textureLoad
        // coordinates are strictly bounded by textureDimensions(src_tex, 0).
        let shader = unsafe {
            device.create_shader_module_trusted(
                w::include_wgsl!("mipgen.wgsl"),
                w::ShaderRuntimeChecks::unchecked(),
            )
        };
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
                cache,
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
pub fn has_transparency(rgba: &[u8]) -> bool {
    rgba.as_chunks::<4>().0.iter().any(|p| p[3] < 255)
}

/// Full precomputed RGBA8 mipmap chain for a 2D texture, stored contiguously for
/// direct `queue.write_texture` upload and zero-copy `.mcache` / `.tcache` storage.
#[derive(Clone, Debug)]
pub struct CpuMipChain {
    pub width: u32,
    pub height: u32,
    pub mip_count: u32,
    /// Relative byte offsets into `data` (`len == mip_count + 1`, last == `data.len()`).
    pub mip_offsets: Vec<u32>,
    /// Contiguous RGBA8 pixels for mip levels `0..mip_count`.
    pub data: Vec<u8>,
    pub has_transparency: bool,
}

impl CpuMipChain {
    /// Returns the level-0 RGBA8 bytes.
    #[cfg(test)]
    pub fn level0(&self) -> &[u8] {
        let end = self.mip_offsets.get(1).copied().unwrap_or(0) as usize;
        &self.data[..end.min(self.data.len())]
    }
}

/// Exact integer box / alpha-weighted mip downsample matching `mipgen.wgsl` and `ref_downsample`.
#[allow(clippy::too_many_arguments)]
pub fn downsample_rgba_into(
    src: &[u8],
    sw: u32,
    sh: u32,
    dst: &mut [u8],
    dw: u32,
    dh: u32,
    alpha_weighted: bool,
) {
    debug_assert_eq!(src.len(), (sw as usize) * (sh as usize) * 4);
    debug_assert_eq!(dst.len(), (dw as usize) * (dh as usize) * 4);

    if sw == dw.saturating_mul(2) && sh == dh.saturating_mul(2) {
        let src_stride = (sw as usize) * 4;
        let dst_stride = (dw as usize) * 4;
        let dw_usize = dw as usize;
        if !alpha_weighted {
            for y in 0..dh as usize {
                let r0 = &src[2 * y * src_stride..(2 * y + 1) * src_stride];
                let r1 = &src[(2 * y + 1) * src_stride..(2 * y + 2) * src_stride];
                let out = &mut dst[y * dst_stride..(y + 1) * dst_stride];
                for x in 0..dw_usize {
                    let i0 = x * 8;
                    let i1 = i0 + 4;
                    let o = x * 4;
                    out[o] = ((u32::from(r0[i0])
                        + u32::from(r0[i1])
                        + u32::from(r1[i0])
                        + u32::from(r1[i1])
                        + 2)
                        >> 2) as u8;
                    out[o + 1] = ((u32::from(r0[i0 + 1])
                        + u32::from(r0[i1 + 1])
                        + u32::from(r1[i0 + 1])
                        + u32::from(r1[i1 + 1])
                        + 2)
                        >> 2) as u8;
                    out[o + 2] = ((u32::from(r0[i0 + 2])
                        + u32::from(r0[i1 + 2])
                        + u32::from(r1[i0 + 2])
                        + u32::from(r1[i1 + 2])
                        + 2)
                        >> 2) as u8;
                    out[o + 3] = ((u32::from(r0[i0 + 3])
                        + u32::from(r0[i1 + 3])
                        + u32::from(r1[i0 + 3])
                        + u32::from(r1[i1 + 3])
                        + 2)
                        >> 2) as u8;
                }
            }
        } else {
            for y in 0..dh as usize {
                let r0 = &src[2 * y * src_stride..(2 * y + 1) * src_stride];
                let r1 = &src[(2 * y + 1) * src_stride..(2 * y + 2) * src_stride];
                let out = &mut dst[y * dst_stride..(y + 1) * dst_stride];
                for x in 0..dw_usize {
                    let i0 = x * 8;
                    let i1 = i0 + 4;
                    let o = x * 4;
                    let a0 = u32::from(r0[i0 + 3]);
                    let a1 = u32::from(r0[i1 + 3]);
                    let a2 = u32::from(r1[i0 + 3]);
                    let a3 = u32::from(r1[i1 + 3]);
                    let a_sum = a0 + a1 + a2 + a3;
                    if a_sum != 0 {
                        let half = a_sum >> 1;
                        for c in 0..3 {
                            let w = u32::from(r0[i0 + c]) * a0
                                + u32::from(r0[i1 + c]) * a1
                                + u32::from(r1[i0 + c]) * a2
                                + u32::from(r1[i1 + c]) * a3;
                            out[o + c] = ((w + half) / a_sum) as u8;
                        }
                    } else {
                        for c in 0..3 {
                            let s = u32::from(r0[i0 + c])
                                + u32::from(r0[i1 + c])
                                + u32::from(r1[i0 + c])
                                + u32::from(r1[i1 + c]);
                            out[o + c] = ((s + 2) >> 2) as u8;
                        }
                    }
                    out[o + 3] = ((a_sum + 2) >> 2) as u8;
                }
            }
        }
        return;
    }

    let sw_u64 = u64::from(sw);
    let sh_u64 = u64::from(sh);
    let dw_u64 = u64::from(dw);
    let dh_u64 = u64::from(dh);
    let area = sw_u64 * sh_u64;
    let half_area = area / 2;
    let sw_usize = sw as usize;
    let dw_usize = dw as usize;
    for y in 0..dh_u64 {
        let top = y * sh_u64;
        let bottom = (y + 1) * sh_u64;
        let sy_start = top / dh_u64;
        let sy_end = bottom.div_ceil(dh_u64);
        let out_row = &mut dst[y as usize * dw_usize * 4..(y as usize + 1) * dw_usize * 4];
        for x in 0..dw_u64 {
            let left = x * sw_u64;
            let right = (x + 1) * sw_u64;
            let sx_start = left / dw_u64;
            let sx_end = right.div_ceil(dw_u64);
            let mut weighted = [0u64; 3];
            let mut plain = [0u64; 3];
            let mut alpha = 0u64;
            for sy in sy_start..sy_end {
                let dy = bottom.min((sy + 1) * dh_u64) - top.max(sy * dh_u64);
                let row_off = sy as usize * sw_usize * 4;
                for sx in sx_start..sx_end {
                    let dx = right.min((sx + 1) * dw_u64) - left.max(sx * dw_u64);
                    let coverage = dx * dy;
                    let p = row_off + sx as usize * 4;
                    let r = u64::from(src[p]);
                    let g = u64::from(src[p + 1]);
                    let b = u64::from(src[p + 2]);
                    let a = u64::from(src[p + 3]);
                    let opacity = coverage * a;
                    alpha += opacity;
                    if alpha_weighted {
                        weighted[0] += opacity * r;
                        weighted[1] += opacity * g;
                        weighted[2] += opacity * b;
                    }
                    plain[0] += coverage * r;
                    plain[1] += coverage * g;
                    plain[2] += coverage * b;
                }
            }
            let (rgb, divisor) = if alpha_weighted && alpha != 0 {
                (weighted, alpha)
            } else {
                (plain, area)
            };
            let half = divisor / 2;
            let o = x as usize * 4;
            out_row[o] = ((rgb[0] + half) / divisor) as u8;
            out_row[o + 1] = ((rgb[1] + half) / divisor) as u8;
            out_row[o + 2] = ((rgb[2] + half) / divisor) as u8;
            out_row[o + 3] = ((alpha + half_area) / area) as u8;
        }
    }
}

/// Generate a contiguous CPU mipmap chain (or single level if `mipmaps == false`).
///
/// When `mipmaps == false`, skips the transparency pixel scan.
pub fn generate_cpu_chain(
    rgba: &[u8],
    width: u32,
    height: u32,
    mipmaps: bool,
) -> Option<CpuMipChain> {
    if width == 0 || height == 0 {
        return None;
    }
    let level0_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() != level0_len {
        return None;
    }
    let has_transparency = mipmaps && has_transparency(rgba);
    if !mipmaps {
        let level0_u32 = u32::try_from(level0_len).ok()?;
        return Some(CpuMipChain {
            width,
            height,
            mip_count: 1,
            mip_offsets: vec![0, level0_u32],
            data: rgba.to_vec(),
            has_transparency,
        });
    }
    let (mip_count, mip_offsets, total) = compute_mip_layout(width, height)?;
    let mut data = Vec::with_capacity(total);
    data.extend_from_slice(rgba);
    data.resize(total, 0);
    fill_mip_levels(&mut data, width, height, &mip_offsets, has_transparency);

    Some(CpuMipChain {
        width,
        height,
        mip_count,
        mip_offsets,
        data,
        has_transparency,
    })
}

/// Zero-copy owned variant of [`generate_cpu_chain`].
///
/// When `mipmaps == false`, moves `rgba` directly into [`CpuMipChain::data`] with
/// zero extra copies or heap allocations.
#[allow(dead_code)]
pub fn generate_cpu_chain_owned(
    mut rgba: Vec<u8>,
    width: u32,
    height: u32,
    mipmaps: bool,
) -> Option<CpuMipChain> {
    if width == 0 || height == 0 {
        return None;
    }
    let level0_len = (width as usize)
        .checked_mul(height as usize)?
        .checked_mul(4)?;
    if rgba.len() != level0_len {
        return None;
    }
    let has_transparency = mipmaps && has_transparency(&rgba);
    if !mipmaps {
        let level0_u32 = u32::try_from(level0_len).ok()?;
        return Some(CpuMipChain {
            width,
            height,
            mip_count: 1,
            mip_offsets: vec![0, level0_u32],
            data: rgba,
            has_transparency,
        });
    }
    let (mip_count, mip_offsets, total) = compute_mip_layout(width, height)?;
    rgba.reserve_exact(total - level0_len);
    rgba.resize(total, 0);
    fill_mip_levels(&mut rgba, width, height, &mip_offsets, has_transparency);

    Some(CpuMipChain {
        width,
        height,
        mip_count,
        mip_offsets,
        data: rgba,
        has_transparency,
    })
}

fn compute_mip_layout(width: u32, height: u32) -> Option<(u32, Vec<u32>, usize)> {
    let mip_count = width.max(height).ilog2() + 1;
    let mut mip_offsets = Vec::with_capacity(mip_count as usize + 1);
    let mut total = 0usize;
    let mut w = width;
    let mut h = height;
    for _ in 0..mip_count {
        mip_offsets.push(u32::try_from(total).ok()?);
        let bytes = (w as usize).checked_mul(h as usize)?.checked_mul(4)?;
        total = total.checked_add(bytes)?;
        w = (w / 2).max(1);
        h = (h / 2).max(1);
    }
    mip_offsets.push(u32::try_from(total).ok()?);
    Some((mip_count, mip_offsets, total))
}

fn fill_mip_levels(
    data: &mut [u8],
    width: u32,
    height: u32,
    mip_offsets: &[u32],
    has_transparency: bool,
) {
    let mip_count = mip_offsets.len().saturating_sub(1);
    let mut prev_w = width;
    let mut prev_h = height;
    for level in 1..mip_count {
        let cur_w = (prev_w / 2).max(1);
        let cur_h = (prev_h / 2).max(1);
        let src_start = mip_offsets[level - 1] as usize;
        let dst_start = mip_offsets[level] as usize;
        let dst_end = mip_offsets[level + 1] as usize;
        let (head, tail) = data.split_at_mut(dst_start);
        let src_slice = &head[src_start..dst_start];
        let dst_slice = &mut tail[..dst_end - dst_start];
        downsample_rgba_into(
            src_slice,
            prev_w,
            prev_h,
            dst_slice,
            cur_w,
            cur_h,
            has_transparency,
        );
        prev_w = cur_w;
        prev_h = cur_h;
    }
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

    #[test]
    fn parallel_cpu_mipgen_matches_reference_exact_and_gpu_within_1_lsb() {
        use rayon::prelude::*;

        let cases: Vec<(u32, u32, bool)> = [
            (16, 16),
            (15, 15),
            (7, 5),
            (13, 1),
            (1, 9),
            (1, 1),
            (33, 18),
            (64, 32),
        ]
        .into_iter()
        .flat_map(|(w, h)| [(w, h, false), (w, h, true)])
        .collect();

        // Generate all source images deterministically and build CPU mip chains in parallel.
        let inputs: Vec<(u32, u32, bool, RgbaImage)> = cases
            .into_iter()
            .enumerate()
            .map(|(idx, (w, h, transparent))| {
                let mut seed = 0x51a7_c319u32.wrapping_add((idx as u32).wrapping_mul(0x9e37_79b9));
                let mut next_u8 = || {
                    seed = seed.wrapping_mul(1664525).wrapping_add(1013904223);
                    (seed >> 24) as u8
                };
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
                (w, h, transparent, src)
            })
            .collect();

        let chains: Vec<CpuMipChain> = inputs
            .par_iter()
            .map(|(w, h, _, src)| generate_cpu_chain(src.as_raw(), *w, *h, true).unwrap())
            .collect();

        let gpu_ctx = test_device().map(|(device, queue)| {
            let mipgen = MipGenerator::new(&device);
            (device, queue, mipgen)
        });

        for ((w, h, transparent, src), chain) in inputs.iter().zip(&chains) {
            assert_eq!(chain.width, *w);
            assert_eq!(chain.height, *h);
            assert_eq!(chain.level0(), src.as_raw().as_slice());

            // Exact 0 LSB parity vs reference CPU implementation at every mip level.
            let mut prev = src.clone();
            for level in 1..chain.mip_count as usize {
                let lw = (*w >> level).max(1);
                let lh = (*h >> level).max(1);
                let expected = ref_downsample(&prev, lw, lh, chain.has_transparency);
                let start = chain.mip_offsets[level] as usize;
                let end = chain.mip_offsets[level + 1] as usize;
                assert_eq!(
                    &chain.data[start..end],
                    expected.as_raw().as_slice(),
                    "exact mismatch at {w}x{h} transparent={transparent} level={level}"
                );
                prev = expected;
            }

            // <= 1 LSB parity vs GPU mipgen.wgsl across every mip level.
            if let Some((device, queue, mipgen)) = &gpu_ctx {
                let gpu_mips = run_gpu_mips(device, queue, mipgen, src, chain.has_transparency);
                assert_eq!(gpu_mips.len(), chain.mip_count as usize);
                for (level, gpu_img) in gpu_mips.iter().enumerate() {
                    let start = chain.mip_offsets[level] as usize;
                    let end = chain.mip_offsets[level + 1] as usize;
                    let cpu_slice = &chain.data[start..end];
                    assert_eq!(cpu_slice.len(), gpu_img.as_raw().len());
                    for (px, (c, g)) in cpu_slice.iter().zip(gpu_img.as_raw()).enumerate() {
                        assert!(
                            c.abs_diff(*g) <= 1,
                            "cpu vs gpu mip mismatch at {w}x{h} transparent={transparent} level={level} byte={px}: cpu={c} gpu={g}"
                        );
                    }
                }
            }
        }
    }

    #[test]
    fn single_mip_chain_skips_transparency_scan_and_owned_moves_buffer() {
        let px = vec![255, 0, 0, 128, 255, 0, 0, 128];
        let skipped = generate_cpu_chain(&px, 2, 1, false).unwrap();
        assert_eq!(skipped.mip_count, 1);
        assert_eq!(skipped.mip_offsets, vec![0, 8]);
        assert_eq!(skipped.data, px);
        assert!(!skipped.has_transparency);

        let with_mips = generate_cpu_chain(&px, 2, 1, true).unwrap();
        assert_eq!(with_mips.mip_count, 2);
        assert!(with_mips.has_transparency);

        let ptr_before = px.as_ptr();
        let owned = generate_cpu_chain_owned(px, 2, 1, false).unwrap();
        assert_eq!(owned.data.as_ptr(), ptr_before);
        assert_eq!(owned.mip_count, 1);
        assert!(!owned.has_transparency);
    }
}
