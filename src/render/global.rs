use crate::{config::settings, space::Camera};
use bytemuck::{Pod, Zeroable};
use std::mem;

#[repr(C)]
#[derive(Clone, Copy)]
pub struct Constants {
    camera_pos: [f32; 4],
    m_vp: [[f32; 4]; 4],
    m_inv_vp: [[f32; 4]; 4],
    m_light_vp: [[f32; 4]; 4],
    light_pos: [f32; 4],
    light_color: [f32; 3],
    pad: f32,
    local_light_pos: [f32; 4],
    local_light_color: [f32; 4],
    focus_pos: [f32; 4],
    /// Haze colour in linear RGB; `w` unused.
    fog_color: [f32; 4],
    /// X = distance where the haze starts, Y = where it is full.
    fog_params: [f32; 4],
    /// [`MAP_LIGHTS`] pairs: `[x, y, z, radius]`, `[r, g, b, ring]`. A zero
    /// radius is an empty slot; `ring` > 0.5 lights a torus on the ground.
    map_lights: [[f32; 4]; 2 * MAP_LIGHTS],
}

/// Fixed number of map light slots in the globals uniform.
pub const MAP_LIGHTS: usize = 6;

/// One of the original's dynamic map lights (`LightPoint`), as pure RGB.
#[derive(Clone, Copy, Debug)]
pub struct MapLight {
    pub pos: glam::Vec3,
    pub radius: f32,
    /// Linear RGB times intensity.
    pub color: [f32; 3],
    /// A torus (`LIGHT_TYPE::TOR`) rather than a disk.
    pub ring: bool,
}
unsafe impl Pod for Constants {}
unsafe impl Zeroable for Constants {}

impl Constants {
    pub fn new(cam: &Camera, light: &settings::Light, shadow_cam: Option<&Camera>) -> Self {
        //Note: zero matrix is handled specially in `fetch_shadow` shader
        let m_light_vp = shadow_cam
            .map_or(glam::Mat4::ZERO, |sc| sc.get_view_proj())
            .to_cols_array_2d();
        let mx_vp = cam.get_view_proj();
        Constants {
            camera_pos: cam.loc.extend(1.0).into(),
            // `camera_pos.w` carries the cycle light scale, see `with_light_scale`.
            m_vp: mx_vp.to_cols_array_2d(),
            m_inv_vp: mx_vp.inverse().to_cols_array_2d(),
            m_light_vp,
            light_pos: light.pos,
            light_color: light.color,
            pad: 1.0,
            local_light_pos: [0.0; 4],
            local_light_color: [0.0; 4],
            focus_pos: [0.0; 4],
            fog_color: [0.0; 4],
            fog_params: [1.0e7, 1.0e7, 0.0, 0.0],
            map_lights: [[0.0; 4]; 2 * MAP_LIGHTS],
        }
    }

    /// Record the world's cycle light scale (`WorldLightParam / 256` of the
    /// original) in the otherwise unused `camera_pos.w`. The light colour
    /// itself already includes this scale; object shading needs the scale
    /// on its own, because the original scaled the light *intensity* that
    /// picks the shade (`ModulatedNORMAL`, src/road.cpp), not the final RGB.
    pub fn with_light_scale(mut self, scale: f32) -> Self {
        self.camera_pos[3] = scale;
        self
    }

    /// Record whether the colour target is sRGB (`srgb` = true), in the
    /// otherwise unused `light_color.w`. Shaders that light in linear RGB
    /// use it to decide whether to encode their output.
    pub fn with_target_srgb(mut self, srgb: bool) -> Self {
        self.pad = if srgb { 1.0 } else { 0.0 };
        self
    }

    pub fn with_map_lights(mut self, lights: &[MapLight]) -> Self {
        for (i, l) in lights.iter().take(MAP_LIGHTS).enumerate() {
            self.map_lights[2 * i] = [l.pos.x, l.pos.y, l.pos.z, l.radius];
            let ring = if l.ring { 1.0 } else { 0.0 };
            self.map_lights[2 * i + 1] = [l.color[0], l.color[1], l.color[2], ring];
        }
        self
    }

    /// `boost` is extra light the terrain gets as added warm light rather than
    /// through its albedo (the night pool); objects ignore it.
    pub fn with_local_light(
        mut self,
        pos: glam::Vec3,
        radius: f32,
        color: [f32; 3],
        boost: f32,
    ) -> Self {
        self.local_light_pos = [pos.x, pos.y, pos.z, radius];
        self.local_light_color = [color[0], color[1], color[2], boost];
        self
    }

    /// Distance haze for objects, matching the terrain's.
    pub fn with_fog(mut self, color: [f32; 3], near: f32, far: f32) -> Self {
        self.fog_color = [color[0], color[1], color[2], 1.0];
        self.fog_params = [near, far, 0.0, 0.0];
        self
    }

    pub fn with_focus(mut self, pos: glam::Vec3, radius: f32) -> Self {
        self.focus_pos = [pos.x, pos.y, pos.z, radius];
        self
    }
}

pub struct Context {
    pub bind_group_layout: wgpu::BindGroupLayout,
    /// Constants for the main pass.
    pub uniform_buf: wgpu::Buffer,
    /// Constants for the shadow pass — *must* be a separate buffer
    /// because we update both via `queue.write_buffer` between
    /// recording the shadow + main passes into one encoder. With a
    /// shared buffer the second write would land before the encoder
    /// ran and the shadow pass would read the main camera's matrix.
    pub shadow_uniform_buf: wgpu::Buffer,
    pub bind_group: wgpu::BindGroup,
    pub shadow_bind_group: wgpu::BindGroup,
    pub color_format: wgpu::TextureFormat,
}

impl Context {
    /// `compute_reads_globals` extends the uniform's visibility to the
    /// compute stage. The scatter terrain reads `u_Globals` from a compute
    /// shader - it projects terrain samples to the screen, so it needs the
    /// camera - and a layout that omits the stage fails pipeline creation
    /// outright. It is a parameter rather than always-on because the
    /// stage is not available on downlevel devices that have no compute at
    /// all, and only the terrain context knows whether it is wanted.
    pub fn new(
        gfx: &super::GraphicsContext,
        shadow_view: Option<&wgpu::TextureView>,
        compute_reads_globals: bool,
    ) -> Self {
        let global_visibility = if compute_reads_globals {
            wgpu::ShaderStages::VERTEX_FRAGMENT | wgpu::ShaderStages::COMPUTE
        } else {
            wgpu::ShaderStages::VERTEX_FRAGMENT
        };
        let bind_group_layout =
            gfx.device
                .create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                    label: Some("Global"),
                    entries: &[
                        wgpu::BindGroupLayoutEntry {
                            binding: 0,
                            visibility: global_visibility,
                            ty: wgpu::BindingType::Buffer {
                                ty: wgpu::BufferBindingType::Uniform,
                                has_dynamic_offset: false,
                                min_binding_size: None,
                            },
                            count: None,
                        },
                        // palette sampler
                        wgpu::BindGroupLayoutEntry {
                            binding: 1,
                            visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                            count: None,
                        },
                        // shadow texture
                        wgpu::BindGroupLayoutEntry {
                            binding: 3,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Texture {
                                sample_type: wgpu::TextureSampleType::Depth,
                                view_dimension: wgpu::TextureViewDimension::D2,
                                multisampled: false,
                            },
                            count: None,
                        },
                        // shadow sampler
                        wgpu::BindGroupLayoutEntry {
                            binding: 4,
                            visibility: wgpu::ShaderStages::FRAGMENT,
                            ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Comparison),
                            count: None,
                        },
                    ],
                });
        let uniform_buf = gfx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Uniform"),
            size: mem::size_of::<Constants>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let shadow_uniform_buf = gfx.device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("Uniform.Shadow"),
            size: mem::size_of::<Constants>() as wgpu::BufferAddress,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });
        let palette_sampler = gfx.device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            ..Default::default()
        });
        let shadow_sampler = gfx.device.create_sampler(&wgpu::SamplerDescriptor {
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            address_mode_w: wgpu::AddressMode::ClampToEdge,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::MipmapFilterMode::Nearest,
            compare: Some(wgpu::CompareFunction::LessEqual),
            ..Default::default()
        });
        let dummy_shadow_view = {
            let size = wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            };
            let texture = gfx.device.create_texture(&wgpu::TextureDescriptor {
                label: Some("DummyShadow"),
                size,
                mip_level_count: 1,
                sample_count: 1,
                dimension: wgpu::TextureDimension::D2,
                format: wgpu::TextureFormat::Depth32Float,
                view_formats: &[],
                usage: wgpu::TextureUsages::TEXTURE_BINDING
                    | wgpu::TextureUsages::RENDER_ATTACHMENT,
            });
            let view = texture.create_view(&wgpu::TextureViewDescriptor::default());

            let mut cmd_encoder = gfx.device.create_command_encoder(&Default::default());
            cmd_encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow clear"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });
            gfx.queue.submit(Some(cmd_encoder.finish()));
            view
        };

        let bind_group = gfx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("Global"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&palette_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(
                        shadow_view.unwrap_or(&dummy_shadow_view),
                    ),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
            ],
        });
        let shadow_bind_group = gfx.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("GlobalShadow"),
            layout: &bind_group_layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: shadow_uniform_buf.as_entire_binding(),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&palette_sampler),
                },
                wgpu::BindGroupEntry {
                    binding: 3,
                    resource: wgpu::BindingResource::TextureView(&dummy_shadow_view),
                },
                wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::Sampler(&shadow_sampler),
                },
            ],
        });

        Context {
            bind_group_layout,
            uniform_buf,
            shadow_uniform_buf,
            bind_group,
            shadow_bind_group,
            color_format: gfx.color_format,
        }
    }
}
