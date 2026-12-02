// Copyright 2026 Tsukumoe Contributors
// SPDX-License-Identifier: Apache-2.0 OR MIT

use tsukumoe_core::draw::{DrawList, Drawable};
use tsukumoe_core::rig::BlendMode;
use wgpu::util::DeviceExt;

use crate::Error;

/// The only target format: results are compared as integers across machines.
pub const OUTPUT_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba8Unorm;
const MASK_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R8Unorm;

/// RGBA8 pixels with straight alpha, rows top to bottom.
pub struct Texture {
    pub width: u32,
    pub height: u32,
    pub rgba: Vec<u8>,
}

impl Texture {
    pub fn from_png(bytes: &[u8]) -> Result<Self, Error> {
        let (width, height, rgba) = crate::decode_png(bytes)?;
        Ok(Self {
            width,
            height,
            rgba,
        })
    }
}

#[repr(C)]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
struct Params {
    view: [f32; 4],
    multiply: [f32; 4],
    screen: [f32; 4],
    opacity: f32,
    mask_mode: u32,
    pad: [u32; 2],
}

/// A buffer reused by every draw call, grown when the data outgrows it. A
/// write lands before the next submit and after the earlier ones, so the
/// next call may overwrite what the last one drew from.
struct Scratch {
    buffer: Option<wgpu::Buffer>,
    usage: wgpu::BufferUsages,
    /// What the buffer holds, kept only for data that rarely changes (UVs and
    /// indices are the same for every frame of a model).
    held: Option<Vec<u8>>,
}

impl Scratch {
    fn new(usage: wgpu::BufferUsages, keep: bool) -> Self {
        Self {
            buffer: None,
            usage: usage | wgpu::BufferUsages::COPY_DST,
            held: keep.then(Vec::new),
        }
    }

    fn write(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        data: &[u8],
    ) -> (&wgpu::Buffer, bool) {
        let len = data.len() as u64;
        let mut reallocated = false;
        if self.buffer.as_ref().is_none_or(|b| b.size() < len) {
            self.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                label: None,
                size: len.next_power_of_two().max(256),
                usage: self.usage,
                mapped_at_creation: false,
            }));
            self.held.as_mut().map(Vec::clear);
            reallocated = true;
        }
        let buffer = self.buffer.as_ref().expect("buffer made above");
        match &mut self.held {
            Some(held) if held.as_slice() == data => {}
            held => {
                if let Some(held) = held {
                    held.clear();
                    held.extend_from_slice(data);
                }
                if !data.is_empty() {
                    queue.write_buffer(buffer, 0, data);
                }
            }
        }
        (buffer, reallocated)
    }
}

/// The spacing of per-drawable uniform slots: the largest offset alignment
/// any backend asks for.
const UNIFORM_STRIDE: usize = 256;

/// What a render pass has bound so far (addresses, only compared).
#[derive(Default)]
struct Bound {
    pipeline: usize,
    texture: usize,
    /// The index buffer and the mask group, which no draw of a pass changes.
    fixed: bool,
}

struct Pipelines {
    /// `[blend mode][double sided]`
    main: [[wgpu::RenderPipeline; 2]; 3],
    /// `[double sided]`
    mask: [wgpu::RenderPipeline; 2],
}

struct Mask {
    size: (u32, u32),
    view: wgpu::TextureView,
    bind: wgpu::BindGroup,
}

/// How [`Renderer::render_to_view_with`] differs from [`Renderer::render_to_view`].
#[derive(Clone, Copy)]
pub struct DrawOptions {
    /// Clear the target first; `false` draws over what is there.
    pub clear: bool,
    /// Draw only this mesh (an index into the model's meshes), even if it is
    /// hidden. An editor uses it to show the mesh being edited.
    pub only: Option<u32>,
}

impl Default for DrawOptions {
    fn default() -> Self {
        Self {
            clear: true,
            only: None,
        }
    }
}

/// Draws a draw list into any target texture matching its configured format.
pub struct Renderer {
    format: wgpu::TextureFormat,
    pipelines: Pipelines,
    params_layout: wgpu::BindGroupLayout,
    texture_layout: wgpu::BindGroupLayout,
    mask_layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    textures: Vec<wgpu::BindGroup>,
    mask: Option<Mask>,
    positions: Scratch,
    uvs: Scratch,
    indices: Scratch,
    uniforms: Scratch,
    /// Cached bind group for `self.uniforms`; rebuilt only when the buffer grows.
    params_bind: Option<wgpu::BindGroup>,
    /// Reusable CPU staging buffer for per-drawable uniform slots.
    uniform_staging: Vec<u8>,
}

impl Renderer {
    pub fn new(device: &wgpu::Device) -> Self {
        Self::new_with_format(device, OUTPUT_FORMAT)
    }

    /// Creates a renderer whose main pipelines target `format` (such as
    /// `Rgba8Unorm` or `Bgra8Unorm`).
    pub fn new_with_format(device: &wgpu::Device, format: wgpu::TextureFormat) -> Self {
        let uniform = |binding| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
            ty: wgpu::BindingType::Buffer {
                ty: wgpu::BufferBindingType::Uniform,
                has_dynamic_offset: true,
                min_binding_size: wgpu::BufferSize::new(size_of::<Params>() as u64),
            },
            count: None,
        };
        let texture_entry = |binding, filterable| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let layout = |entries: &[wgpu::BindGroupLayoutEntry]| {
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: None,
                entries,
            })
        };
        let params_layout = layout(&[uniform(0)]);
        let texture_layout = layout(&[
            texture_entry(0, true),
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
        ]);
        let mask_layout = layout(&[texture_entry(0, false)]);

        let shader = device.create_shader_module(wgpu::include_wgsl!("shader.wgsl"));
        let pipeline_layout = |layouts: &[Option<&wgpu::BindGroupLayout>]| {
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: None,
                bind_group_layouts: layouts,
                immediate_size: 0,
            })
        };
        let main_layout = pipeline_layout(&[
            Some(&params_layout),
            Some(&texture_layout),
            Some(&mask_layout),
        ]);
        let mask_pipeline_layout = pipeline_layout(&[Some(&params_layout), Some(&texture_layout)]);

        let vertex_buffers = [
            Some(wgpu::VertexBufferLayout {
                array_stride: 8,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![0 => Float32x2],
            }),
            Some(wgpu::VertexBufferLayout {
                array_stride: 8,
                step_mode: wgpu::VertexStepMode::Vertex,
                attributes: &wgpu::vertex_attr_array![1 => Float32x2],
            }),
        ];
        let make = |layout: &wgpu::PipelineLayout,
                    fragment: &str,
                    format,
                    blend: wgpu::BlendState,
                    double_sided: bool| {
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: None,
                layout: Some(layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: Some("vs"),
                    compilation_options: Default::default(),
                    buffers: &vertex_buffers,
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: Some(fragment),
                    compilation_options: Default::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(blend),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    cull_mode: (!double_sided).then_some(wgpu::Face::Back),
                    ..Default::default()
                },
                depth_stencil: None,
                multisample: Default::default(),
                multiview_mask: None,
                cache: None,
            })
        };

        use wgpu::BlendFactor as F;
        let component = |src, dst| wgpu::BlendComponent {
            src_factor: src,
            dst_factor: dst,
            operation: wgpu::BlendOperation::Add,
        };
        let blend = |color, alpha| wgpu::BlendState { color, alpha };
        let blends = [
            // Normal
            blend(
                component(F::One, F::OneMinusSrcAlpha),
                component(F::One, F::OneMinusSrcAlpha),
            ),
            // Additive
            blend(component(F::One, F::One), component(F::Zero, F::One)),
            // Multiply
            blend(
                component(F::Dst, F::OneMinusSrcAlpha),
                component(F::Zero, F::One),
            ),
        ];
        let max = wgpu::BlendComponent {
            src_factor: F::One,
            dst_factor: F::One,
            operation: wgpu::BlendOperation::Max,
        };
        let pipelines = Pipelines {
            main: blends.map(|b| [false, true].map(|d| make(&main_layout, "fs", format, b, d))),
            mask: [false, true].map(|d| {
                make(
                    &mask_pipeline_layout,
                    "fs_mask",
                    MASK_FORMAT,
                    blend(max, max),
                    d,
                )
            }),
        };
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        Self {
            format,
            pipelines,
            params_layout,
            texture_layout,
            mask_layout,
            sampler,
            textures: Vec::new(),
            mask: None,
            positions: Scratch::new(wgpu::BufferUsages::VERTEX, false),
            uvs: Scratch::new(wgpu::BufferUsages::VERTEX, true),
            indices: Scratch::new(wgpu::BufferUsages::INDEX, true),
            uniforms: Scratch::new(wgpu::BufferUsages::UNIFORM, false),
            params_bind: None,
            uniform_staging: Vec::new(),
        }
    }

    /// The color attachment format this renderer's main pipelines target.
    pub fn format(&self) -> wgpu::TextureFormat {
        self.format
    }

    /// Replaces the registered textures; a drawable's `texture` indexes this
    /// slice. Colors are premultiplied here (see `rendering.md` 4).
    pub fn set_textures(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        textures: &[Texture],
    ) -> Result<(), Error> {
        let mut scratch = Vec::new();
        let mut bound = Vec::with_capacity(textures.len());
        for t in textures {
            validate_texture(t)?;
            scratch.clear();
            scratch.extend_from_slice(&t.rgba);
            premultiply_rgba_in_place(&mut scratch);
            bound.push(self.upload_premultiplied(device, queue, t.width, t.height, &scratch));
        }
        self.textures = bound;
        Ok(())
    }

    /// Like [`Renderer::set_textures`], but takes ownership of `textures` and
    /// premultiplies each pixel buffer in place without an extra allocation.
    pub fn set_textures_owned(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        mut textures: Vec<Texture>,
    ) -> Result<(), Error> {
        let mut bound = Vec::with_capacity(textures.len());
        for t in &mut textures {
            validate_texture(t)?;
            premultiply_rgba_in_place(&mut t.rgba);
            bound.push(self.upload_premultiplied(device, queue, t.width, t.height, &t.rgba));
        }
        self.textures = bound;
        Ok(())
    }

    fn upload_premultiplied(
        &self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        width: u32,
        height: u32,
        data: &[u8],
    ) -> wgpu::BindGroup {
        let texture = device.create_texture_with_data(
            queue,
            &wgpu::TextureDescriptor {
                label: None,
                size: wgpu::Extent3d {
                    width,
                    height,
                    depth_or_array_layers: 1,
                },
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Rgba8Unorm,
                usage: wgpu::TextureUsages::TEXTURE_BINDING,
                view_formats: &[],
            },
            wgpu::util::TextureDataOrder::LayerMajor,
            data,
        );
        let view = texture.create_view(&Default::default());
        device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.texture_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.sampler),
                },
            ],
        })
    }

    /// Clears `target` and draws `list` into it. `view` is
    /// `(x_min, y_min, x_max, y_max)` of drawing space.
    pub fn render(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        list: &DrawList,
        view: [f32; 4],
        target: &wgpu::Texture,
    ) -> Result<(), Error> {
        if target.format() != self.format
            || !target
                .usage()
                .contains(wgpu::TextureUsages::RENDER_ATTACHMENT)
        {
            return Err(Error::BadTarget);
        }
        let target_view = target.create_view(&Default::default());
        self.render_to_view(
            device,
            queue,
            list,
            view,
            &target_view,
            (target.width(), target.height()),
        )
    }

    /// Like [`Renderer::render`], into a view the caller owns, such as the back
    /// buffer of a UI surface. A view does not expose its texture's format or
    /// usage, so the caller must pass an `Rgba8Unorm` texture with
    /// `RENDER_ATTACHMENT`, `size` wide and high.
    pub fn render_to_view(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        list: &DrawList,
        view: [f32; 4],
        target_view: &wgpu::TextureView,
        size: (u32, u32),
    ) -> Result<(), Error> {
        self.render_to_view_with(
            device,
            queue,
            list,
            view,
            target_view,
            size,
            DrawOptions::default(),
        )
    }

    /// [`Renderer::render_to_view`] that can keep the target's contents.
    #[allow(clippy::too_many_arguments)]
    pub fn render_to_view_with(
        &mut self,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        list: &DrawList,
        view: [f32; 4],
        target_view: &wgpu::TextureView,
        size: (u32, u32),
        options: DrawOptions,
    ) -> Result<(), Error> {
        if size.0 == 0 || size.1 == 0 {
            return Err(Error::BadTarget);
        }
        let span_x = view[2] - view[0];
        let span_y = view[3] - view[1];
        if !view.iter().all(|v| v.is_finite())
            || !span_x.is_finite()
            || !span_y.is_finite()
            || span_x.abs() < f32::MIN_POSITIVE
            || span_y.abs() < f32::MIN_POSITIVE
        {
            return Err(Error::BadTarget);
        }
        let single;
        let order: &[u32] = match options.only {
            Some(mesh) => {
                if (mesh as usize) >= list.len() {
                    return Err(Error::BadTarget);
                }
                single = [mesh];
                &single
            }
            None => list.order(),
        };
        let drawn = |mesh: u32| {
            let d = list.drawable(mesh as usize);
            d.opacity > 0.0 && !d.indices.is_empty()
        };
        // Check every texture (including mask meshes) up front so a failure
        // leaves the target untouched. Skipped drawables do not require one.
        for &m in order {
            if !drawn(m) {
                continue;
            }
            let d = list.drawable(m as usize);
            if self.textures.get(d.texture as usize).is_none() {
                return Err(Error::MissingTexture(d.texture));
            }
            for &mask_mesh in d.masks {
                let md = list.drawable(mask_mesh as usize);
                if !md.indices.is_empty() && self.textures.get(md.texture as usize).is_none() {
                    return Err(Error::MissingTexture(md.texture));
                }
            }
        }
        self.ensure_mask(device, size);

        let (positions, _) =
            self.positions
                .write(device, queue, bytemuck::cast_slice(list.positions()));
        let (uvs, _) = self
            .uvs
            .write(device, queue, bytemuck::cast_slice(list.uvs()));
        let (indices, _) = self
            .indices
            .write(device, queue, bytemuck::cast_slice(list.indices()));
        let view_params = [view[0], view[1], 1.0 / span_x, 1.0 / span_y];
        // Every drawable's parameters go into one buffer, a slot each at a
        // dynamic offset, rather than a buffer and a bind group each. Slot 0
        // is for the mask passes.
        let slot = |n: usize| (n * UNIFORM_STRIDE) as u32;
        let uniform_bytes = UNIFORM_STRIDE * (order.len() + 1);
        self.uniform_staging.clear();
        self.uniform_staging.resize(uniform_bytes, 0);
        let put = |staging: &mut [u8], n: usize, p: Params| {
            staging[n * UNIFORM_STRIDE..][..size_of::<Params>()]
                .copy_from_slice(bytemuck::bytes_of(&p));
        };
        put(
            &mut self.uniform_staging,
            0,
            Params {
                view: view_params,
                multiply: [1.0; 4],
                screen: [0.0; 4],
                opacity: 1.0,
                mask_mode: 0,
                pad: [0; 2],
            },
        );
        for (i, &mesh) in order.iter().enumerate() {
            let d = list.drawable(mesh as usize);
            if d.opacity <= 0.0 || d.indices.is_empty() {
                continue;
            }
            put(
                &mut self.uniform_staging,
                i + 1,
                Params {
                    view: view_params,
                    multiply: [
                        d.multiply_color[0],
                        d.multiply_color[1],
                        d.multiply_color[2],
                        1.0,
                    ],
                    screen: [d.screen_color[0], d.screen_color[1], d.screen_color[2], 0.0],
                    opacity: d.opacity,
                    mask_mode: match (!d.masks.is_empty(), d.mask_inverted) {
                        (false, _) => 0,
                        (true, false) => 1,
                        (true, true) => 2,
                    },
                    pad: [0; 2],
                },
            );
        }
        let (uniform_buffer, uniform_reallocated) =
            self.uniforms.write(device, queue, &self.uniform_staging);
        if uniform_reallocated || self.params_bind.is_none() {
            self.params_bind = Some(device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.params_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Buffer(wgpu::BufferBinding {
                        buffer: uniform_buffer,
                        offset: 0,
                        size: wgpu::BufferSize::new(size_of::<Params>() as u64),
                    }),
                }],
            }));
        }
        let params = self.params_bind.as_ref().expect("params bind group cached");
        let mask = self.mask.as_ref().expect("mask ensured above");

        let mut encoder = device.create_command_encoder(&Default::default());
        let begin_pass =
            |encoder: &mut wgpu::CommandEncoder, view: &wgpu::TextureView, clear: bool| {
                encoder
                    .begin_render_pass(&wgpu::RenderPassDescriptor {
                        label: None,
                        color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                            view,
                            depth_slice: None,
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: if clear {
                                    wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT)
                                } else {
                                    wgpu::LoadOp::Load
                                },
                                store: wgpu::StoreOp::Store,
                            },
                        })],
                        ..Default::default()
                    })
                    .forget_lifetime()
            };
        // `bound` remembers what the pass already has, so a draw only sets
        // what differs from the one before.
        let draw = |pass: &mut wgpu::RenderPass<'_>,
                    bound: &mut Bound,
                    pipeline: &wgpu::RenderPipeline,
                    offset: u32,
                    groups: &[&wgpu::BindGroup],
                    d: &Drawable| {
            let key = |r: &dyn std::any::Any| r as *const _ as *const () as usize;
            if bound.pipeline != key(pipeline) {
                pass.set_pipeline(pipeline);
                bound.pipeline = key(pipeline);
            }
            pass.set_bind_group(0, Some(params), &[offset]);
            if bound.texture != key(groups[0]) {
                pass.set_bind_group(1, Some(groups[0]), &[]);
                bound.texture = key(groups[0]);
            }
            if let (Some(g), false) = (groups.get(1), bound.fixed) {
                pass.set_bind_group(2, Some(*g), &[]);
            }
            if !bound.fixed {
                pass.set_index_buffer(indices.slice(..), wgpu::IndexFormat::Uint32);
                bound.fixed = true;
            }
            // The vertex offset goes into the buffer binding rather than into
            // `draw_indexed`'s base vertex, which WebGL2 does not have.
            let offset = d.vertex_start as u64 * 8;
            pass.set_vertex_buffer(0, positions.slice(offset..));
            pass.set_vertex_buffer(1, uvs.slice(offset..));
            let first = d.index_start as u32;
            pass.draw_indexed(first..first + d.indices.len() as u32, 0, 0..1);
        };
        // Nothing drawn: an empty pass still clears the target.
        if !order.iter().any(|&m| drawn(m)) {
            drop(begin_pass(&mut encoder, target_view, options.clear));
        }

        // Drawables sharing the same mask set reuse the rendered mask texture
        // without breaking the main pass; a new mask set renders all its mask
        // meshes in a single clear-and-max render pass.
        let mut clear = options.clear;
        let mut main: Option<(wgpu::RenderPass<'static>, Bound)> = None;
        let mut last_masks: Option<&[u32]> = None;
        for (position, &mesh) in order.iter().enumerate() {
            if !drawn(mesh) {
                continue;
            }
            let d = list.drawable(mesh as usize);
            let texture = &self.textures[d.texture as usize];
            if !d.masks.is_empty() && last_masks != Some(d.masks) {
                main = None;
                let mut mask_pass = begin_pass(&mut encoder, &mask.view, true);
                let mut mask_bound = Bound::default();
                for &m in d.masks {
                    let md = list.drawable(m as usize);
                    if md.indices.is_empty() {
                        continue;
                    }
                    let mask_texture = &self.textures[md.texture as usize];
                    draw(
                        &mut mask_pass,
                        &mut mask_bound,
                        &self.pipelines.mask[usize::from(md.double_sided)],
                        slot(0),
                        &[mask_texture],
                        &md,
                    );
                }
                drop(mask_pass);
                last_masks = Some(d.masks);
            }
            let mode = match d.blend_mode {
                BlendMode::Normal => 0,
                BlendMode::Additive => 1,
                BlendMode::Multiply => 2,
            };
            let (pass, bound) = main.get_or_insert_with(|| {
                (
                    begin_pass(&mut encoder, target_view, std::mem::take(&mut clear)),
                    Bound::default(),
                )
            });
            draw(
                pass,
                bound,
                &self.pipelines.main[mode][usize::from(d.double_sided)],
                slot(position + 1),
                &[texture, &mask.bind],
                &d,
            );
        }
        drop(main);
        queue.submit([encoder.finish()]);
        Ok(())
    }

    fn ensure_mask(&mut self, device: &wgpu::Device, size: (u32, u32)) {
        if self.mask.as_ref().is_some_and(|m| m.size == size) {
            return;
        }
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("mask"),
            size: wgpu::Extent3d {
                width: size.0,
                height: size.1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: MASK_FORMAT,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
            view_formats: &[],
        });
        let view = texture.create_view(&Default::default());
        let bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.mask_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(&view),
            }],
        });
        self.mask = Some(Mask { size, view, bind });
    }
}

fn validate_texture(t: &Texture) -> Result<(), Error> {
    let expected = (t.width as usize)
        .checked_mul(t.height as usize)
        .and_then(|n| n.checked_mul(4));
    if expected != Some(t.rgba.len()) || t.width == 0 || t.height == 0 {
        return Err(Error::BadTexture {
            width: t.width,
            height: t.height,
            len: t.rgba.len(),
        });
    }
    Ok(())
}

fn premultiply_rgba_in_place(data: &mut [u8]) {
    for px in data.as_chunks_mut::<4>().0 {
        let a = u32::from(px[3]);
        for c in &mut px[..3] {
            *c = ((u32::from(*c) * a + 127) / 255) as u8;
        }
    }
}
