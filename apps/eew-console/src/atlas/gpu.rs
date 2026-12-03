//! Native relief reconstruction. The same draw is used for pan, zoom and captures.
use eframe::egui_wgpu::{Callback, CallbackResources, CallbackTrait, RenderState};
use egui::{ColorImage, Painter, Rect};
use std::sync::Arc;
use wgpu::util::DeviceExt as _;

const RADIUS: f64 = 2.233_130_594;
const FIRST_ZERO: f64 = 1.219_669_891;

fn jinc(r: f64) -> f64 {
    let z = -(std::f64::consts::PI * r * 0.5).powi(2);
    let (mut sum, mut term) = (1., 1.);
    for k in 1..=20 {
        term *= z / f64::from(k * (k + 1));
        sum += term;
    }
    sum
}

#[expect(
    clippy::cast_possible_truncation,
    reason = "Normalized Jinc weights become shader floats."
)]
fn kernel() -> Vec<f32> {
    (0..260)
        .map(|i| {
            let r = (f64::from(i) / 256.).sqrt();
            if i >= 256 {
                0.
            } else {
                (jinc(r * RADIUS) * jinc(r * FIRST_ZERO)) as f32
            }
        })
        .collect()
}

pub(super) struct Gpu {
    device: wgpu::Device,
    queue: wgpu::Queue,
    layout: wgpu::BindGroupLayout,
    sampler: wgpu::Sampler,
    shared: Arc<Pipeline>,
    filter: f32,
}
struct Pipeline {
    pipeline: wgpu::RenderPipeline,
    weights: wgpu::BindGroup,
}

impl Gpu {
    pub(super) fn new(state: &RenderState) -> Self {
        let d = &state.device;
        let shader = d.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("geographic relief"),
            source: wgpu::ShaderSource::Wgsl(include_str!("relief.wgsl").into()),
        });
        let pipeline = d.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("cartographic reconstruction"),
            layout: None,
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: Some("vs"),
                compilation_options: Default::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: 24,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &wgpu::vertex_attr_array![0=>Float32x2,1=>Float32x2,2=>Float32x2],
                }],
            },
            primitive: Default::default(),
            depth_stencil: None,
            multisample: Default::default(),
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: Some(if state.target_format.is_srgb() {
                    "fs_srgb"
                } else {
                    "fs_gamma"
                }),
                compilation_options: Default::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: state.target_format,
                    blend: Some(wgpu::BlendState::PREMULTIPLIED_ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            multiview: None,
            cache: None,
        });
        let buffer = d.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("windowed Jinc kernel"),
            contents: bytemuck::cast_slice(&kernel()),
            usage: wgpu::BufferUsages::UNIFORM,
        });
        let weights = d.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("relief kernel"),
            layout: &pipeline.get_bind_group_layout(1),
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: buffer.as_entire_binding(),
            }],
        });
        let sampler = d.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("relief linear sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let filter = match std::env::var("SHAKEMON_TERRAIN_FILTER").as_deref() {
            Ok("nearest") => 3.,
            Ok("linear") => 0.,
            Ok("ewa") => 2.,
            _ => 1.,
        };
        Self {
            device: d.clone(),
            queue: state.queue.clone(),
            layout: pipeline.get_bind_group_layout(0),
            sampler,
            shared: Arc::new(Pipeline { pipeline, weights }),
            filter,
        }
    }

    #[expect(
        clippy::cast_possible_truncation,
        reason = "Atlas uploads are at most 520 texels per axis, including the sampling gutter."
    )]
    pub(super) fn upload(&self, image: &ColorImage) -> wgpu::BindGroup {
        let [w, h] = image.size.map(|v| v as u32);
        let size = wgpu::Extent3d {
            width: w,
            height: h,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("relief tile"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Rgba8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        let bytes: Vec<_> = image.pixels.iter().map(|c| c.to_array()).collect();
        self.queue.write_texture(
            texture.as_image_copy(),
            bytemuck::cast_slice(&bytes),
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: None,
            },
            size,
        );
        let view = texture.create_view(&Default::default());
        self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("relief tile"),
            layout: &self.layout,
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

    pub(super) fn draw(
        &self,
        p: &Painter,
        tiles: Vec<(Rect, Rect, wgpu::BindGroup)>,
        opacity: f32,
        reconstruct: bool,
    ) {
        if tiles.is_empty() {
            return;
        }
        let view = p.clip_rect();
        let mode = if reconstruct { self.filter } else { 0. };
        let mut vertices = Vec::with_capacity(tiles.len() * 6);
        let mut groups = Vec::with_capacity(tiles.len());
        for (rect, uv, group) in tiles {
            for (x, y, u, v) in [
                (rect.left(), rect.top(), uv.left(), uv.top()),
                (rect.left(), rect.bottom(), uv.left(), uv.bottom()),
                (rect.right(), rect.top(), uv.right(), uv.top()),
                (rect.right(), rect.top(), uv.right(), uv.top()),
                (rect.left(), rect.bottom(), uv.left(), uv.bottom()),
                (rect.right(), rect.bottom(), uv.right(), uv.bottom()),
            ] {
                vertices.push([
                    (x - view.left()) * 2. / view.width() - 1.,
                    1. - (y - view.top()) * 2. / view.height(),
                    u,
                    v,
                    opacity,
                    mode,
                ]);
            }
            groups.push(group);
        }
        let buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("visible relief rectangles"),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        p.add(Callback::new_paint_callback(
            view,
            Draw {
                shared: Arc::clone(&self.shared),
                vertices: buffer,
                groups,
            },
        ));
    }
}

struct Draw {
    shared: Arc<Pipeline>,
    vertices: wgpu::Buffer,
    groups: Vec<wgpu::BindGroup>,
}
impl CallbackTrait for Draw {
    fn paint(
        &self,
        _: egui::PaintCallbackInfo,
        pass: &mut wgpu::RenderPass<'static>,
        _: &CallbackResources,
    ) {
        pass.set_pipeline(&self.shared.pipeline);
        pass.set_bind_group(1, &self.shared.weights, &[]);
        pass.set_vertex_buffer(0, self.vertices.slice(..));
        for (i, group) in (0u32..).zip(&self.groups) {
            pass.set_bind_group(0, group, &[]);
            pass.draw(i * 6..i * 6 + 6, 0..1);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn radial_kernel_keeps_its_two_lobes_and_cuts_off() {
        let k = kernel();
        assert!((k[0] - 1.).abs() < f32::EPSILON);
        assert!(jinc(FIRST_ZERO).abs() < 1e-7 && jinc(RADIUS).abs() < 1e-7);
        assert!(k[128] < 0.);
        assert_eq!(k[256], 0.);
    }
}
