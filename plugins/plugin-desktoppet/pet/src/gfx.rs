//! wgpu 渲染器：实体方块管线 + 气泡纹理管线，清屏为全透明。

use std::sync::Arc;

use winit::window::Window;

use crate::model::Vertex;

const MAX_VERTS: usize = 8192;
const MAX_TVERTS: usize = 64;

const SHADER: &str = r#"
struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
}
@vertex
fn vs(@location(0) pos: vec4<f32>, @location(1) col: vec4<f32>) -> VOut {
    return VOut(pos, col);
}
@fragment
fn fs(v: VOut) -> @location(0) vec4<f32> {
    return v.col;
}
"#;

const BUBBLE_SHADER: &str = r#"
struct VOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) col: vec4<f32>,
    @location(1) uv: vec2<f32>,
}
@vertex
fn vs(@location(0) pos: vec4<f32>, @location(1) col: vec4<f32>, @location(2) uv: vec2<f32>) -> VOut {
    return VOut(pos, col, uv);
}
@group(0) @binding(0) var s: sampler;
@group(0) @binding(1) var t: texture_2d<f32>;
@fragment
fn fs(v: VOut) -> @location(0) vec4<f32> {
    return textureSample(t, s, v.uv) * v.col;
}
"#;

/// 气泡顶点：屏幕空间 + UV + 预乘颜色
#[repr(C)]
#[derive(Clone, Copy)]
pub struct TVertex {
    pub pos: [f32; 4],
    pub col: [f32; 4],
    pub uv: [f32; 2],
}
unsafe impl bytemuck::Pod for TVertex {}
unsafe impl bytemuck::Zeroable for TVertex {}

pub struct Gfx {
    device: wgpu::Device,
    queue: wgpu::Queue,
    surface: wgpu::Surface<'static>,
    config: wgpu::SurfaceConfiguration,
    pipeline: wgpu::RenderPipeline,
    bubble_pipeline: wgpu::RenderPipeline,
    bubble_bind: Option<wgpu::BindGroup>,
    shadow_bind: Option<wgpu::BindGroup>,
    depth_view: wgpu::TextureView,
    msaa_view: wgpu::TextureView,
    vbuf: wgpu::Buffer,
    vcap: u64,
    tbuf: wgpu::Buffer,
    tcap: u64,
}

impl Gfx {
    pub async fn new(window: Arc<Window>) -> Self {
        // 桌宠需要逐像素透明：默认的 DxgiFromHwnd 不支持透明，
        // 必须用 DirectComposition 视觉（DxgiFromVisual），因此锁定 DX12 后端。
        let mut desc = wgpu::InstanceDescriptor::new_without_display_handle();
        desc.backends = wgpu::Backends::DX12;
        desc.backend_options.dx12.presentation_system = wgpu::Dx12SwapchainKind::DxgiFromVisual;
        let instance = wgpu::Instance::new(desc);
        let surface = instance
            .create_surface(window.clone())
            .expect("创建 surface 失败");
        let adapter = instance
            .request_adapter(&wgpu::RequestAdapterOptions {
                power_preference: wgpu::PowerPreference::LowPower,
                compatible_surface: Some(&surface),
                force_fallback_adapter: false,
                apply_limit_buckets: false,
            })
            .await
            .expect("没有可用的 GPU 适配器");
        let (device, queue) = adapter
            .request_device(&wgpu::DeviceDescriptor::default())
            .await
            .expect("创建 GPU 设备失败");

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(|f| !f.is_srgb())
            .unwrap_or(caps.formats[0]);
        // DirectComposition 交换链支持预乘 alpha 透明合成
        let alpha_mode = if caps
            .alpha_modes
            .contains(&wgpu::CompositeAlphaMode::PreMultiplied)
        {
            wgpu::CompositeAlphaMode::PreMultiplied
        } else {
            caps.alpha_modes[0]
        };

        let size = window.inner_size();
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::COPY_DST,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode,
            color_space: wgpu::SurfaceColorSpace::Auto,
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let solid = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pet-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });
        let bubble = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("pet-bubble-shader"),
            source: wgpu::ShaderSource::Wgsl(BUBBLE_SHADER.into()),
        });
        let bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: None,
            entries: &[],
        });
        let bubble_bgl = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("pet-bubble-bgl"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
            ],
        });
        let playout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bgl)],
            immediate_size: 0,
        });
        let bubble_playout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: None,
            bind_group_layouts: &[Some(&bubble_bgl)],
            immediate_size: 0,
        });
        let vlayout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<Vertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 1,
                },
            ],
        };
        let tvlayout = wgpu::VertexBufferLayout {
            array_stride: std::mem::size_of::<TVertex>() as u64,
            step_mode: wgpu::VertexStepMode::Vertex,
            attributes: &[
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 0,
                    shader_location: 0,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x4,
                    offset: 16,
                    shader_location: 1,
                },
                wgpu::VertexAttribute {
                    format: wgpu::VertexFormat::Float32x2,
                    offset: 32,
                    shader_location: 2,
                },
            ],
        };
        let blend = wgpu::BlendState {
            color: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
            alpha: wgpu::BlendComponent {
                src_factor: wgpu::BlendFactor::One,
                dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                operation: wgpu::BlendOperation::Add,
            },
        };
        let target = wgpu::ColorTargetState {
            format,
            blend: Some(blend),
            write_mask: wgpu::ColorWrites::ALL,
        };
        let mk_pipeline =
            |layout, module, entry, buffers: &[Option<wgpu::VertexBufferLayout>], depth| {
                device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                    label: None,
                    layout: Some(&layout),
                    vertex: wgpu::VertexState {
                        module: &module,
                        entry_point: Some(entry),
                        compilation_options: Default::default(),
                        buffers,
                    },
                    fragment: Some(wgpu::FragmentState {
                        module: &module,
                        entry_point: Some("fs"),
                        compilation_options: Default::default(),
                        targets: &[Some(target.clone())],
                    }),
                    primitive: wgpu::PrimitiveState {
                        topology: wgpu::PrimitiveTopology::TriangleList,
                        cull_mode: None,
                        ..Default::default()
                    },
                    depth_stencil: depth,
                    multisample: wgpu::MultisampleState {
                        count: 4,
                        ..Default::default()
                    },
                    multiview_mask: None,
                    cache: None,
                })
            };
        let depth_state = Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth24Plus,
            depth_write_enabled: Some(true),
            depth_compare: Some(wgpu::CompareFunction::Less),
            stencil: Default::default(),
            bias: Default::default(),
        });
        let pipeline = mk_pipeline(playout, solid, "vs", &[Some(vlayout)], depth_state);
        // 气泡管线：声明同样的深度附件（pass 兼容性要求），但关闭深度测试与写入（永远最后画、盖在最上面）
        let bubble_no_depth = Some(wgpu::DepthStencilState {
            format: wgpu::TextureFormat::Depth24Plus,
            depth_write_enabled: Some(false),
            depth_compare: Some(wgpu::CompareFunction::Always),
            stencil: Default::default(),
            bias: Default::default(),
        });
        let bubble_pipeline = mk_pipeline(
            bubble_playout,
            bubble,
            "vs",
            &[Some(tvlayout)],
            bubble_no_depth,
        );

        let vbuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pet-verts"),
            size: (MAX_VERTS * std::mem::size_of::<Vertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let tbuf = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("pet-tverts"),
            size: (MAX_TVERTS * std::mem::size_of::<TVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let (depth_view, msaa_view) = make_targets(&device, config.width, config.height, format);

        Self {
            device,
            queue,
            surface,
            config,
            pipeline,
            bubble_pipeline,
            bubble_bind: None,
            shadow_bind: None,
            depth_view,
            msaa_view,
            vbuf,
            vcap: (MAX_VERTS * std::mem::size_of::<Vertex>()) as u64,
            tbuf,
            tcap: (MAX_TVERTS * std::mem::size_of::<TVertex>()) as u64,
        }
    }

    /// 上传/重建气泡纹理（预乘 alpha 的 RGBA8）
    pub fn set_bubble_texture(&mut self, pixels: &[u8], w: u32, h: u32) {
        self.bubble_bind = Some(self.make_texture(pixels, w, h));
    }

    pub fn set_shadow_texture(&mut self, pixels: &[u8], w: u32, h: u32) {
        self.shadow_bind = Some(self.make_texture(pixels, w, h));
    }

    fn make_texture(&self, pixels: &[u8], w: u32, h: u32) -> wgpu::BindGroup {
        if w == 0 || h == 0 {
            return self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: None,
                layout: &self.bubble_pipeline.get_bind_group_layout(0),
                entries: &[],
            });
        }
        let tex = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("pet-bubble"),
            size: wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Bgra8Unorm,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        // 我们的像素是 RGBA8，BGRA 目标需要摆动 R/B
        let mut bgra = pixels.to_vec();
        for px in bgra.chunks_exact_mut(4) {
            px.swap(0, 2);
        }
        self.queue.write_texture(
            wgpu::TexelCopyTextureInfo {
                texture: &tex,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            &bgra,
            wgpu::TexelCopyBufferLayout {
                offset: 0,
                bytes_per_row: Some(w * 4),
                rows_per_image: Some(h),
            },
            wgpu::Extent3d {
                width: w,
                height: h,
                depth_or_array_layers: 1,
            },
        );
        let view = tex.create_view(&Default::default());
        let sampler = self.device.create_sampler(&wgpu::SamplerDescriptor {
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: None,
            layout: &self.bubble_pipeline.get_bind_group_layout(0),
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::Sampler(&sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
            ],
        });
        bind
    }

    pub fn resize(&mut self, w: u32, h: u32) {
        if w == 0 || h == 0 {
            return;
        }
        self.config.width = w;
        self.config.height = h;
        self.surface.configure(&self.device, &self.config);
        let (d, m) = make_targets(&self.device, w, h, self.config.format);
        self.depth_view = d;
        self.msaa_view = m;
    }

    pub fn render(&mut self, verts: &[Vertex], shadow_tverts: &[TVertex], tverts: &[TVertex]) {
        let need = std::mem::size_of_val(verts) as u64;
        if need > self.vcap {
            self.vbuf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pet-verts"),
                size: need * 2,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.vcap = need * 2;
        }
        self.queue
            .write_buffer(&self.vbuf, 0, bytemuck::cast_slice(verts));
        let tneed = ((shadow_tverts.len() + tverts.len()) * std::mem::size_of::<TVertex>()) as u64;
        if tneed > self.tcap {
            self.tbuf = self.device.create_buffer(&wgpu::BufferDescriptor {
                label: Some("pet-tverts"),
                size: tneed * 2,
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                mapped_at_creation: false,
            });
            self.tcap = tneed * 2;
        }
        let mut all = Vec::with_capacity(shadow_tverts.len() + tverts.len());
        all.extend_from_slice(bytemuck::cast_slice(shadow_tverts));
        all.extend_from_slice(bytemuck::cast_slice(tverts));
        self.queue.write_buffer(&self.tbuf, 0, &all);

        let frame = match self.surface.get_current_texture() {
            wgpu::CurrentSurfaceTexture::Success(t)
            | wgpu::CurrentSurfaceTexture::Suboptimal(t) => t,
            _ => {
                self.surface.configure(&self.device, &self.config);
                return;
            }
        };
        let view = frame.texture.create_view(&Default::default());
        let mut enc = self.device.create_command_encoder(&Default::default());
        {
            let mut rp = enc.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("pet-frame"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.msaa_view,
                    resolve_target: Some(&view),
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
                multiview_mask: None,
            });
            // 影子最先画（无深度，被角色覆盖）
            let shadow_len = shadow_tverts.len() as u32;
            if shadow_len > 0 {
                if let Some(shadow_bind) = &self.shadow_bind {
                    rp.set_pipeline(&self.bubble_pipeline);
                    rp.set_bind_group(0, shadow_bind, &[]);
                    rp.set_vertex_buffer(0, self.tbuf.slice(..));
                    rp.draw(0..shadow_len, 0..1);
                }
            }
            rp.set_pipeline(&self.pipeline);
            rp.set_vertex_buffer(0, self.vbuf.slice(..));
            rp.draw(0..verts.len() as u32, 0..1);
            // 气泡：盖在最上面
            if !tverts.is_empty() {
                if let Some(bind) = &self.bubble_bind {
                    rp.set_pipeline(&self.bubble_pipeline);
                    rp.set_bind_group(0, bind, &[]);
                    let off = std::mem::size_of_val(shadow_tverts) as u64;
                    // 缓冲已切片偏移到气泡数据开头，draw 从 0 数（此前写成 shadow_len..，
                    // 双重偏移读到越界零顶点——气泡自 v0.3 起从未真正画出来过）
                    rp.set_vertex_buffer(0, self.tbuf.slice(off..));
                    rp.draw(0..tverts.len() as u32, 0..1);
                }
            }
        }
        self.queue.submit([enc.finish()]);
        self.queue.present(frame);
    }
}

fn make_targets(
    device: &wgpu::Device,
    w: u32,
    h: u32,
    format: wgpu::TextureFormat,
) -> (wgpu::TextureView, wgpu::TextureView) {
    let depth = device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w.max(1),
                height: h.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 4,
            dimension: wgpu::TextureDimension::D2,
            format: wgpu::TextureFormat::Depth24Plus,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    let msaa = device
        .create_texture(&wgpu::TextureDescriptor {
            label: None,
            size: wgpu::Extent3d {
                width: w.max(1),
                height: h.max(1),
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 4,
            dimension: wgpu::TextureDimension::D2,
            format,
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            view_formats: &[],
        })
        .create_view(&Default::default());
    (depth, msaa)
}
