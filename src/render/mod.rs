use crate::{
    config::settings,
    level, model,
    space::{Camera, Transform},
};

use bytemuck::{Pod, Zeroable};

use std::{collections::HashMap, io::Error as IoError, mem, ops::Range, sync::Arc};

#[cfg(not(target_arch = "wasm32"))]
use std::{
    fs::File,
    io::{BufReader, Read},
    path::PathBuf,
};

pub mod debug;
pub mod global;
pub mod motion;
pub mod object;
mod shadow;
pub mod terrain;
mod water;

pub use shadow::FORMAT as SHADOW_FORMAT;
pub const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;

/// Prefer an sRGB swapchain so palette sampling and the color target
/// both convert. Shaders light in linear; the GPU encodes on write.
pub fn pick_surface_format(formats: &[wgpu::TextureFormat]) -> wgpu::TextureFormat {
    formats
        .iter()
        .copied()
        .find(wgpu::TextureFormat::is_srgb)
        .or_else(|| formats.first().copied())
        .unwrap_or(wgpu::TextureFormat::Bgra8UnormSrgb)
}

/// Where the haze starts and where it is full: the far half of the view
/// distance, or the last `fog.depth` units if that band is wider.
pub fn fog_range(cam: &crate::space::Camera, fog: &settings::Fog) -> (f32, f32) {
    let far = cam.depth_range().end;
    ((far - fog.depth).min(far * 0.5), far)
}

#[cfg(test)]
mod format_tests {
    use super::{Palette, pick_surface_format};
    use wgpu::TextureFormat::{Bgra8Unorm, Bgra8UnormSrgb, Rgba8Unorm, Rgba8UnormSrgb};

    #[test]
    fn prefers_an_srgb_swapchain() {
        assert_eq!(
            pick_surface_format(&[Bgra8Unorm, Bgra8UnormSrgb]),
            Bgra8UnormSrgb
        );
        assert_eq!(pick_surface_format(&[Rgba8Unorm]), Rgba8Unorm);
    }

    #[test]
    fn palette_matches_the_target_transfer() {
        assert_eq!(Palette::format_for_target(Bgra8UnormSrgb), Rgba8UnormSrgb);
        assert_eq!(Palette::format_for_target(Bgra8Unorm), Rgba8Unorm);
    }
}

#[derive(Clone, Copy, Debug)]
pub struct VertexStorageNotSupported;

#[derive(Copy, Clone)]
pub struct GpuTransform {
    pub pos_scale: [f32; 4],
    pub orientation: [f32; 4],
}

impl GpuTransform {
    pub fn new(t: &Transform) -> Self {
        GpuTransform {
            pos_scale: [t.disp.x, t.disp.y, t.disp.z, t.scale],
            orientation: [t.rot.x, t.rot.y, t.rot.z, t.rot.w],
        }
    }
}

pub struct ScreenTargets<'a> {
    pub extent: wgpu::Extent3d,
    pub color: &'a wgpu::TextureView,
    pub depth: &'a wgpu::TextureView,
}

pub struct SurfaceData {
    pub constants: wgpu::Buffer,
    pub height: (wgpu::TextureView, wgpu::Sampler),
    pub meta: (wgpu::TextureView, wgpu::Sampler),
}

pub struct DirtyRect {
    pub rect: Rect,
    pub z_range: Range<u16>,
    pub need_upload: bool,
}

pub type ShapeVertex = [f32; 4];

#[repr(C)]
#[derive(Clone, Copy)]
pub struct ShapePolygon {
    pub indices: [u16; 4],
    pub normal: [i8; 4],
    pub origin_square: [f32; 4],
}
unsafe impl Pod for ShapePolygon {}
unsafe impl Zeroable for ShapePolygon {}

#[derive(Copy, Clone)]
pub struct ShapeVertexDesc {
    attributes: [wgpu::VertexAttribute; 3],
}

impl ShapeVertexDesc {
    pub fn new() -> Self {
        ShapeVertexDesc {
            attributes: wgpu::vertex_attr_array![0 => Uint16x4, 1 => Snorm8x4, 2 => Float32x4],
        }
    }

    pub fn buffer_desc(&self) -> wgpu::VertexBufferLayout<'_> {
        wgpu::VertexBufferLayout {
            array_stride: mem::size_of::<ShapePolygon>() as wgpu::BufferAddress,
            step_mode: wgpu::VertexStepMode::Instance,
            attributes: &self.attributes,
        }
    }
}

/// On WASM, shaders are embedded at compile time since there's no filesystem.
#[cfg(target_arch = "wasm32")]
fn embedded_shader(name: &str) -> Option<&'static str> {
    Some(match name {
        "body.inc.wgsl" => include_str!("../../res/shader/body.inc.wgsl"),
        "debug.wgsl" => include_str!("../../res/shader/debug.wgsl"),
        "globals.inc.wgsl" => include_str!("../../res/shader/globals.inc.wgsl"),
        "morton.inc.wgsl" => include_str!("../../res/shader/morton.inc.wgsl"),
        "object.wgsl" => include_str!("../../res/shader/object.wgsl"),
        "quat.inc.wgsl" => include_str!("../../res/shader/quat.inc.wgsl"),
        "shadow.inc.wgsl" => include_str!("../../res/shader/shadow.inc.wgsl"),
        "surface.inc.wgsl" => include_str!("../../res/shader/surface.inc.wgsl"),
        "water.wgsl" => include_str!("../../res/shader/water.wgsl"),
        "terrain/color.inc.wgsl" => include_str!("../../res/shader/terrain/color.inc.wgsl"),
        "terrain/locals.inc.wgsl" => include_str!("../../res/shader/terrain/locals.inc.wgsl"),
        "terrain/mesh.wgsl" => include_str!("../../res/shader/terrain/mesh.wgsl"),
        "terrain/paint.wgsl" => include_str!("../../res/shader/terrain/paint.wgsl"),
        "terrain/ray.wgsl" => include_str!("../../res/shader/terrain/ray.wgsl"),
        "terrain/scatter.wgsl" => include_str!("../../res/shader/terrain/scatter.wgsl"),
        "terrain/slice.wgsl" => include_str!("../../res/shader/terrain/slice.wgsl"),
        "terrain/voxel-bake.wgsl" => include_str!("../../res/shader/terrain/voxel-bake.wgsl"),
        "terrain/voxel-draw.wgsl" => include_str!("../../res/shader/terrain/voxel-draw.wgsl"),
        "terrain/voxel.inc.wgsl" => include_str!("../../res/shader/terrain/voxel.inc.wgsl"),
        _ => return None,
    })
}

#[cfg(target_arch = "wasm32")]
fn read_shader_source(base: &str, name_with_ext: &str) -> Result<String, IoError> {
    let key = if base.is_empty() {
        name_with_ext.to_string()
    } else {
        format!("{}/{}", base, name_with_ext)
    };
    embedded_shader(&key).map(|s| s.to_string()).ok_or_else(|| {
        IoError::new(
            std::io::ErrorKind::NotFound,
            format!("Shader not found: {}", key),
        )
    })
}

#[cfg(not(target_arch = "wasm32"))]
fn read_shader_source(base_path: &str, name_with_ext: &str) -> Result<String, IoError> {
    let path = PathBuf::from("res")
        .join("shader")
        .join(base_path)
        .join(name_with_ext);
    let mut source = String::new();
    BufReader::new(File::open(&path)?).read_to_string(&mut source)?;
    Ok(source)
}

pub fn make_shader_code(name: &str, substitutions: &[(&str, String)]) -> Result<String, IoError> {
    // Split "terrain/slice" into base="terrain", stem="slice"
    let (base, stem) = match name.rsplit_once('/') {
        Some((b, s)) => (b, s),
        None => ("", name),
    };

    let source = read_shader_source(base, &format!("{}.wgsl", stem))?;
    let mut buf = String::new();

    // parse meta-data: //!include directives
    {
        let mut lines = source.lines();
        let first = lines.next().unwrap();
        if first.starts_with("//!include") {
            for include in first.split_whitespace().skip(1) {
                let inc_name = format!("{}.wgsl", include);
                // Includes can be "globals.inc" (root) or "terrain/locals.inc" (subdir)
                let (inc_base, inc_file) = match inc_name.rsplit_once('/') {
                    Some((b, f)) => (b, f),
                    None => ("", inc_name.as_str()),
                };
                match read_shader_source(inc_base, inc_file) {
                    Ok(content) => buf.push_str(&content),
                    Err(e) => panic!("Unable to include {:?}: {:?}", inc_name, e),
                };
            }
        }
    }

    buf.push_str(&source);
    for &(key_inner, ref value) in substitutions {
        let key = format!("`{}`", key_inner);
        buf = buf.replace(&key, value);
    }
    Ok(buf)
}

pub fn load_shader(
    name: &str,
    substitutions: &[(&str, String)],
    device: &wgpu::Device,
) -> Result<wgpu::ShaderModule, IoError> {
    profiling::scope!("Load Shaders", name);

    let code = make_shader_code(name, substitutions)?;
    debug!("shader '{}':\n{}", name, code);
    if cfg!(debug_assertions) {
        std::fs::write("last-shader.wgsl", &code).unwrap();
    }

    Ok(device.create_shader_module(wgpu::ShaderModuleDescriptor {
        label: Some(name),
        source: wgpu::ShaderSource::Wgsl(code.into()),
    }))
}

pub struct Palette {
    pub texture: wgpu::Texture,
    pub view: wgpu::TextureView,
}

impl Palette {
    /// Match the color target: sRGB target → sRGB palette (sample linear,
    /// write linear). Unorm target → Unorm palette (no extra transfer).
    pub fn format_for_target(target: wgpu::TextureFormat) -> wgpu::TextureFormat {
        if target.is_srgb() {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        }
    }

    pub fn new(device: &wgpu::Device, target: wgpu::TextureFormat) -> Self {
        profiling::scope!("Create Palette");
        let extent = wgpu::Extent3d {
            width: 0x100,
            height: 1,
            depth_or_array_layers: 1,
        };
        let texture = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("Palette"),
            size: extent,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: Self::format_for_target(target),
            view_formats: &[],
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        });

        Palette {
            view: texture.create_view(&wgpu::TextureViewDescriptor::default()),
            texture,
        }
    }

    pub fn init(&self, queue: &wgpu::Queue, data: &[[u8; 4]]) {
        queue.write_texture(
            self.texture.as_image_copy(),
            bytemuck::cast_slice(data),
            wgpu::TexelCopyBufferLayout::default(),
            wgpu::Extent3d {
                width: 0x100,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
    }
}

struct InstanceArray {
    data: Vec<object::Instance>,
    // holding the mesh alive, while the key is just a raw pointer
    mesh: Arc<model::Mesh>,
    // actual hardware buffer for this data
    buffer: Option<wgpu::Buffer>,
}

pub struct Batcher {
    instances: HashMap<*const model::Mesh, InstanceArray>,
    debug_shapes: Vec<Arc<model::Shape>>,
    debug_instances: Vec<object::Instance>,
}

impl Batcher {
    pub fn new() -> Self {
        Batcher {
            instances: HashMap::new(),
            debug_shapes: Vec::new(),
            debug_instances: Vec::new(),
        }
    }

    pub fn add_mesh(&mut self, mesh: &Arc<model::Mesh>, instance: object::Instance) {
        self.instances
            .entry(&**mesh)
            .or_insert_with(|| InstanceArray {
                data: Vec::new(),
                mesh: Arc::clone(mesh),
                buffer: None,
            })
            .data
            .push(instance);
    }

    pub fn add_model(
        &mut self,
        model: &model::VisualModel,
        base_transform: &Transform,
        debug_shape_scale: Option<f32>,
        color: object::BodyColor,
    ) {
        self.add_model_posed(model, base_transform, debug_shape_scale, color, None);
    }

    /// [`Self::add_model`] with optional wheel animation (render only).
    pub fn add_model_posed(
        &mut self,
        model: &model::VisualModel,
        base_transform: &Transform,
        debug_shape_scale: Option<f32>,
        color: object::BodyColor,
        wheels: Option<&motion::WheelAnim>,
    ) {
        // body
        self.add_mesh(
            &model.body,
            object::Instance::new(base_transform, 0.0, color as u8),
        );
        if let Some(shape_scale) = debug_shape_scale {
            self.debug_shapes.push(Arc::clone(&model.shape));
            self.debug_instances.push(object::Instance::new(
                base_transform,
                shape_scale,
                color as u8,
            ));
        }

        // wheels
        for (i, w) in model.wheels.iter().enumerate() {
            if let Some(ref mesh) = w.mesh {
                // Original draws a steering wheel turned by the rudder
                // about Z (`DBM A_c2p = DBM(rudder, Z_AXIS)`); spin and
                // suspension are ours, about the axle (X) and along Z.
                let (rot, lift) = match wheels {
                    Some(anim) => {
                        let steer = if w.steer != 0 { anim.steer } else { 0.0 };
                        let spin = anim.spin.get(i).copied().unwrap_or(0.0);
                        let lift = anim.compress.get(i).copied().unwrap_or(0.0);
                        (
                            glam::Quat::from_rotation_z(steer) * glam::Quat::from_rotation_x(spin),
                            lift,
                        )
                    }
                    None => (glam::Quat::IDENTITY, 0.0),
                };
                let offset = glam::Vec3::from(mesh.offset);
                let pivot = glam::Vec3::from(w.pos);
                // Turn about the wheel's own centre, then move it along
                // the body's up axis by the suspension travel.
                let disp = pivot + rot * (offset - pivot) + glam::Vec3::Z * lift;
                let transform = base_transform.concat(&Transform {
                    disp,
                    rot,
                    scale: 1.0,
                });
                self.add_mesh(mesh, object::Instance::new(&transform, 0.0, color as u8));
            }
        }

        // slots
        for s in model.slots.iter() {
            if let Some(ref mesh) = s.mesh {
                let mut local = Transform {
                    disp: glam::Vec3::new(s.pos[0] as f32, s.pos[1] as f32, s.pos[2] as f32),
                    rot: glam::Quat::from_rotation_y((s.angle as f32).to_radians()),
                    scale: s.scale / base_transform.scale,
                };
                local.disp -= local.transform_vector(glam::Vec3::from(mesh.offset));
                let transform = base_transform.concat(&local);
                self.add_mesh(mesh, object::Instance::new(&transform, 0.0, color as u8));
            }
        }
    }

    pub fn prepare(&mut self, device: &wgpu::Device, queue: &wgpu::Queue) {
        for array in self.instances.values_mut() {
            if array.data.is_empty() {
                continue;
            }
            let bytes = bytemuck::cast_slice(&array.data);
            let need = bytes.len() as u64;
            let have = array.buffer.as_ref().map(|b| b.size()).unwrap_or(0);
            if have < need {
                let size = grow_buffer_bytes(have, need);
                array.buffer = Some(device.create_buffer(&wgpu::BufferDescriptor {
                    label: Some("instance"),
                    size,
                    usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
                    mapped_at_creation: false,
                }));
            }
            queue.write_buffer(array.buffer.as_ref().unwrap(), 0, bytes);
        }
    }

    pub fn draw<'a>(&'a self, pass: &mut wgpu::RenderPass<'a>) {
        for array in self.instances.values() {
            if array.data.is_empty() {
                continue;
            }
            pass.set_vertex_buffer(0, array.mesh.vertex_buf.slice(..));
            pass.set_vertex_buffer(1, array.buffer.as_ref().unwrap().slice(..));
            pass.draw(
                0..array.mesh.num_vertices as u32,
                0..array.data.len() as u32,
            );
        }
    }

    pub fn clear(&mut self) {
        for array in self.instances.values_mut() {
            array.data.clear();
        }
        self.debug_shapes.clear();
        self.debug_instances.clear();
    }
}

/// Next GPU buffer size: keep slack, grow by powers of two.
pub(crate) fn grow_buffer_bytes(current: u64, needed: u64) -> u64 {
    if needed <= current {
        current
    } else {
        needed.next_power_of_two().max(256)
    }
}

#[cfg(test)]
mod buffer_tests {
    #[test]
    fn gpu_storage_grows_in_powers_of_two_and_keeps_slack() {
        assert_eq!(super::grow_buffer_bytes(0, 10), 256);
        assert_eq!(super::grow_buffer_bytes(256, 10), 256);
        assert_eq!(super::grow_buffer_bytes(256, 257), 512);
        assert_eq!(super::grow_buffer_bytes(1024, 1024), 1024);
    }
}

pub struct PipelineSet {
    main: wgpu::RenderPipeline,
    shadow: wgpu::RenderPipeline,
}

#[derive(Copy, Clone)]
pub enum PipelineKind {
    Main,
    Shadow,
}

impl PipelineSet {
    pub fn select(&self, kind: PipelineKind) -> &wgpu::RenderPipeline {
        match kind {
            PipelineKind::Main => &self.main,
            PipelineKind::Shadow => &self.shadow,
        }
    }
}

#[derive(Copy, Clone)]
pub struct Rect {
    pub x: u16,
    pub y: u16,
    pub w: u16,
    pub h: u16,
}

pub struct GraphicsContext {
    pub device: wgpu::Device,
    pub queue: wgpu::Queue,
    pub downlevel_caps: wgpu::DownlevelCapabilities,
    pub color_format: wgpu::TextureFormat,
    pub screen_size: wgpu::Extent3d,
}

pub struct Render {
    global: global::Context,
    pub object: object::Context,
    pub terrain: terrain::Context,
    pub water: water::Context,
    pub debug: debug::Context,
    pub shadow: Option<shadow::Shadow>,
    pub light_config: settings::Light,
    /// Scale the world's current story cycle puts on that light.
    /// `WorldLightParam` of the original, which dims Fostral's third
    /// cycle well below its first.
    light_modulation: f32,
    /// Closest local point light, for forward shading.
    local_light: Option<(glam::Vec3, f32, [f32; 3])>,
    map_lights: Vec<global::MapLight>,
    local_light_boost: f32,
    /// Vehicle to keep visible through intervening terrain. `None` disables the hole.
    focus: Option<(glam::Vec3, f32)>,
    pub fog_config: settings::Fog,
    /// Terrain coverage of the level the haze colour is weighted by, keyed
    /// by the meta map it was sampled from.
    haze_coverage: Option<((usize, usize), Vec<f32>)>,
    screen_size: wgpu::Extent3d,
}

impl Render {
    /// Mark the rectangles a moving-land quant rewrote so the next draw
    /// re-uploads them (and refits the mesh / rebakes voxels).
    /// Sets how much of the authored light this world's cycle lets through.
    pub fn set_light_modulation(&mut self, scale: f32) {
        self.light_modulation = scale;
    }

    /// How much of the authored light the cycle currently lets through.
    pub fn light_modulation(&self) -> f32 {
        self.light_modulation
    }

    /// The map lights to draw this frame, nearest first; extras are dropped.
    pub fn set_map_lights(&mut self, lights: Vec<global::MapLight>) {
        self.map_lights = lights;
    }

    /// Extra warm light the terrain under the local light gets on top of
    /// its albedo-lit share, 0 by day. Objects are not boosted.
    pub fn set_local_light_boost(&mut self, boost: f32) {
        self.local_light_boost = boost;
    }

    pub fn set_local_light(&mut self, pos: glam::Vec3, radius: f32, color: [f32; 3]) {
        self.local_light = Some((pos, radius, color));
    }

    pub fn set_focus(&mut self, pos: glam::Vec3, radius: f32) {
        self.focus = Some((pos, radius));
    }

    pub fn clear_focus(&mut self) {
        self.focus = None;
    }

    /// The light as the current cycle leaves it.
    fn lit(&self) -> settings::Light {
        let mut light = self.light_config;
        light.color = light.color.map(|c| c * self.light_modulation);
        light
    }

    /// Marks a run of palette entries for re-upload, merging with anything
    /// already pending.
    pub fn dirty_palette(&mut self, range: std::ops::Range<u32>) {
        if range.start == range.end {
            return;
        }
        let pending = &mut self.terrain.dirty_palette;
        *pending = if pending.start == pending.end {
            range
        } else {
            pending.start.min(range.start)..pending.end.max(range.end)
        };
    }

    /// Marks every texel of `regions` for re-upload. Both the moving land
    /// and the deformation the cars leave behind report what they touched
    /// this way.
    ///
    /// These are real edits of the level, so the tiles of the multiplayer
    /// track overlay under them go: their copy of the ground is stale.
    pub fn dirty_terrain(&mut self, regions: &[level::Region], height: u16) {
        if !self.terrain.tracks.is_empty() {
            let mut dropped = Vec::new();
            self.terrain.tracks.invalidate(regions, &mut dropped);
            self.mark_dirty(&dropped, height);
        }
        self.mark_dirty(regions, height);
    }

    /// Cuts the treads `tracks` recorded into the track overlay rather
    /// than the level, which is left exactly as it was (multiplayer: the
    /// level is the server's), and marks what changed for re-upload.
    /// Returns the wheel stretches, for the dust.
    pub fn cut_tracks(
        &mut self,
        level: &mut level::Level,
        config: &level::terraform::Config,
        tracks: &mut level::terraform::Tracks,
    ) -> Vec<level::terraform::Track> {
        let mut regions = Vec::new();
        let treads = self
            .terrain
            .tracks
            .cut_vehicle(level, config, tracks, &mut regions);
        regions.sort_unstable();
        regions.dedup();
        self.mark_dirty(&regions, level.geometry.height as u16);
        treads
    }

    /// Drops the track overlay, putting the level's own ground back on
    /// screen.
    pub fn clear_tracks(&mut self, level: &level::Level) {
        if self.terrain.tracks.is_empty() {
            return;
        }
        let mut dropped = Vec::new();
        self.terrain.tracks.clear(&mut dropped);
        self.mark_dirty(&dropped, level.geometry.height as u16);
    }

    /// The track overlay, for inspection.
    pub fn tracks(&self) -> &level::overlay::TrackOverlay {
        &self.terrain.tracks
    }

    /// Marks `regions` for re-upload without touching the track overlay.
    fn mark_dirty(&mut self, regions: &[level::Region], height: u16) {
        let z_range = 0..height;
        for r in regions {
            let mut rect = Rect {
                x: r.x as u16,
                y: r.y as u16,
                w: r.w as u16,
                h: r.h as u16,
            };
            // Coalesce overlapping/touching uploads when doing so does not
            // include more unchanged texels than the separate rectangles.
            // Moving land and four tyres otherwise generate many duplicate
            // staging allocations and texture writes for the same patch.
            let mut i = 0;
            while i < self.terrain.dirty_rects.len() {
                let old = &self.terrain.dirty_rects[i];
                if !old.need_upload || old.z_range != z_range {
                    i += 1;
                    continue;
                }
                let a = old.rect;
                let x0 = a.x.min(rect.x);
                let y0 = a.y.min(rect.y);
                let x1 = (a.x as u32 + a.w as u32).max(rect.x as u32 + rect.w as u32);
                let y1 = (a.y as u32 + a.h as u32).max(rect.y as u32 + rect.h as u32);
                let union_area = (x1 - x0 as u32) * (y1 - y0 as u32);
                let separate_area = a.w as u32 * a.h as u32 + rect.w as u32 * rect.h as u32;
                if union_area <= separate_area {
                    rect = Rect {
                        x: x0,
                        y: y0,
                        w: (x1 - x0 as u32) as u16,
                        h: (y1 - y0 as u32) as u16,
                    };
                    self.terrain.dirty_rects.swap_remove(i);
                } else {
                    i += 1;
                }
            }
            self.terrain.dirty_rects.push(DirtyRect {
                rect,
                z_range: z_range.clone(),
                need_upload: true,
            });
        }
    }

    pub fn new(
        gfx: &GraphicsContext,
        level: &level::LevelConfig,
        object_palette: &[[u8; 4]],
        settings: &settings::Render,
        geometry: &settings::Geometry,
        front_face: wgpu::FrontFace,
    ) -> Self {
        profiling::scope!("Init Renderer");

        info!("Creating shadow...");
        let shadow = if settings.light.shadow.size != 0 {
            Some(shadow::Shadow::new(&settings.light.shadow, &gfx.device))
        } else {
            None
        };

        info!("Creating global context...");
        let global = global::Context::new(
            gfx,
            shadow.as_ref().map(|shadow| &shadow.view),
            matches!(settings.terrain, settings::Terrain::Scattered { .. }),
        );
        info!("Creating terrain context...");
        let terrain = terrain::Context::new(
            gfx,
            level,
            geometry.height,
            &global,
            &settings.terrain,
            &settings.light.shadow.terrain,
            settings.ray_steps,
        );
        info!("Creating object context...");
        let terrain_view = terrain
            .terrain_texture
            .create_view(&wgpu::TextureViewDescriptor {
                dimension: Some(wgpu::TextureViewDimension::D2Array),
                ..Default::default()
            });
        let flood_view = terrain
            .flood
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());
        let object = object::Context::new(
            gfx,
            front_face,
            object_palette,
            &global,
            object::SurfaceInputs {
                uniform_buf: &terrain.surface_uni_buf,
                terrain_view: &terrain_view,
                flood_view: &flood_view,
            },
        );
        info!("Creating water context...");
        let water = water::Context::new(&gfx.device, &settings.water, &global, &terrain);
        info!("Creating debug context...");
        let debug = debug::Context::new(&gfx.device, &settings.debug, &global, &object);
        info!("Renderer initialized");

        Render {
            global,
            object,
            terrain,
            water,
            debug,
            shadow,
            light_config: settings.light,
            light_modulation: 1.0,
            local_light: None,
            map_lights: Vec::new(),
            local_light_boost: 0.0,
            focus: None,
            fog_config: settings.fog,
            haze_coverage: None,
            screen_size: gfx.screen_size,
        }
    }

    pub fn draw_ui(&mut self, ui: &mut egui::Ui) {
        let lpos = &mut self.light_config.pos;
        ui.horizontal(|ui| {
            ui.label("Sun pos");
            ui.add(egui::DragValue::new(&mut lpos[0]).speed(0.1).prefix("x:"));
            ui.add(egui::DragValue::new(&mut lpos[1]).speed(0.1).prefix("y:"));
            ui.add(egui::DragValue::new(&mut lpos[2]).speed(0.1).prefix("z:"));
        });
        ui.label("z ≈ 1.34 at (1, 2) matches the 1998 palette look");
        ui.horizontal(|ui| {
            ui.label("Sun color");
            ui.color_edit_button_rgb(&mut self.light_config.color);
        });
        ui.horizontal(|ui| {
            // The haze colour is derived from the terrain every frame, so
            // the swatch only shows it.
            ui.label("Fog color (from terrain)");
            let mut haze = self.fog_config.color;
            ui.add_enabled_ui(false, |ui| ui.color_edit_button_rgb(&mut haze));
        });
        ui.add(egui::Slider::new(&mut self.fog_config.depth, 0.0..=100.0).text("Fog depth"));
        ui.group(|ui| {
            ui.label("Terrain:");
            self.terrain.draw_ui(ui);
        });
    }

    pub fn draw_world(
        &mut self,
        encoder: &mut wgpu::CommandEncoder,
        batcher: &mut Batcher,
        level: &level::Level,
        cam: &Camera,
        targets: ScreenTargets<'_>,
        viewport: Option<Rect>,
        device: &wgpu::Device,
        queue: &wgpu::Queue,
        lines: Option<&debug::LineBuffer>,
    ) {
        profiling::scope!("draw_world");
        batcher.prepare(device, queue);
        self.terrain.update_dirty(encoder, level, device, queue);

        //TODO: common routine for draw passes
        //TODO: use `write_buffer`

        let lit = self.lit();
        if let Some(ref mut shadow) = self.shadow {
            profiling::scope!("Shadow Pass");
            shadow.update_view(&self.light_config.pos, cam, level.geometry.height as f32);

            let constants = global::Constants::new(&shadow.cam, &lit, None);
            queue.write_buffer(
                &self.global.shadow_uniform_buf,
                0,
                bytemuck::bytes_of(&constants),
            );

            self.terrain.prepare_shadow(
                encoder,
                device,
                cam,
                wgpu::Extent3d {
                    width: shadow.size,
                    height: shadow.size,
                    depth_or_array_layers: 1,
                },
            );

            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("shadow"),
                color_attachments: &[],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &shadow.view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });

            pass.set_bind_group(0, &self.global.shadow_bind_group, &[]);
            pass.push_debug_group("terrain");
            self.terrain.draw_shadow(&mut pass);
            pass.pop_debug_group();

            pass.push_debug_group("vehicles");
            pass.set_pipeline(&self.object.pipelines.shadow);
            pass.set_bind_group(1, &self.object.surface_bind_group, &[]);
            pass.set_bind_group(2, &self.object.bind_group, &[]);
            batcher.draw(&mut pass);
            pass.pop_debug_group();
        }
        // main pass
        {
            profiling::scope!("Main Pass");
            let mut constants =
                global::Constants::new(cam, &lit, self.shadow.as_ref().map(|shadow| &shadow.cam))
                    .with_target_srgb(self.object.color_format.is_srgb());
            constants = constants.with_light_scale(self.light_modulation);
            // The haze takes the terrain's own colours: the lit tones of
            // each land type's fitted ramp, weighted by coverage, from the
            // current (cycled) palette and dimmed by the cycle light. It also clears the
            // background, so the horizon is the haze rather than a flat
            // unrelated colour.
            let key = (level.meta.as_ptr() as usize, level.meta.len());
            if self.haze_coverage.as_ref().map(|c| c.0) != Some(key) {
                self.haze_coverage = Some((key, terrain::material::terrain_coverage(level)));
            }
            let coverage = self.haze_coverage.as_ref().map_or(&[][..], |c| &c.1[..]);
            self.fog_config.color = terrain::material::haze_color(
                &level.palette,
                &level.terrains,
                coverage,
                self.light_modulation,
            );
            let (fog_near, fog_far) = fog_range(cam, &self.fog_config);
            constants = constants.with_fog(self.fog_config.color, fog_near, fog_far);
            constants = constants.with_map_lights(&self.map_lights);
            if let Some((pos, radius, color)) = self.local_light {
                constants = constants.with_local_light(pos, radius, color, self.local_light_boost);
            }
            if self.terrain.after_vehicles()
                && let Some((pos, radius)) = self.focus
            {
                constants = constants.with_focus(pos, radius);
            }
            queue.write_buffer(&self.global.uniform_buf, 0, bytemuck::bytes_of(&constants));

            self.terrain.prepare(
                encoder,
                device,
                &self.global,
                &self.fog_config,
                level.geometry.height,
                cam,
                viewport.unwrap_or(Rect {
                    x: 0,
                    y: 0,
                    w: self.screen_size.width as u16,
                    h: self.screen_size.height as u16,
                }),
            );
            self.water.prepare(encoder, device, cam);

            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("main"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: targets.color,
                    resolve_target: None,
                    depth_slice: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear({
                            let c = self.fog_config.color;
                            wgpu::Color {
                                r: c[0] as f64,
                                g: c[1] as f64,
                                b: c[2] as f64,
                                a: 1.0,
                            }
                        }),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: targets.depth,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                ..Default::default()
            });

            if let Some(ref r) = viewport {
                pass.set_viewport(r.x as f32, r.y as f32, r.w as f32, r.h as f32, 0.0, 1.0);
            }

            pass.set_bind_group(0, &self.global.bind_group, &[]);
            let terrain_after = self.terrain.after_vehicles();
            if !terrain_after {
                pass.push_debug_group("terrain");
                self.terrain.draw(&mut pass);
                pass.pop_debug_group();
            }
            pass.push_debug_group("vehicles");
            pass.set_pipeline(&self.object.pipelines.main);
            pass.set_bind_group(1, &self.object.surface_bind_group, &[]);
            pass.set_bind_group(2, &self.object.bind_group, &[]);
            batcher.draw(&mut pass);
            pass.pop_debug_group();
            if terrain_after {
                pass.push_debug_group("terrain");
                self.terrain.draw(&mut pass);
                pass.pop_debug_group();
            }

            // Water goes last, as before: it only tests depth, so a vehicle
            // behind the lake would otherwise draw over the surface instead
            // of under it, and mesh terrain (drawn after the vehicles) would
            // paint its lake bed over the water.
            pass.push_debug_group("water");
            pass.set_bind_group(1, &self.terrain.bind_group, &[]);
            self.water.draw(&mut pass);
            pass.pop_debug_group();

            if let Some(lines) = lines
                && !lines.is_empty()
            {
                pass.push_debug_group("particles");
                self.debug.draw_lines(&mut pass, device, queue, lines);
                pass.pop_debug_group();
            }
        }
    }

    pub fn reload(&mut self, device: &wgpu::Device) {
        info!("Reloading shaders");
        self.object.reload(device);
        self.terrain.reload(device);
        self.water.reload(device);
    }

    pub fn resize(&mut self, extent: wgpu::Extent3d, device: &wgpu::Device) {
        self.terrain.resize(extent, device);
        self.screen_size = extent;
    }

    /*
    pub fn surface_data(&self) -> SurfaceData {
        SurfaceData {
            constants: self.terrain_data.suf_constants.clone(),
            height: self.terrain_data.height.clone(),
            meta: self.terrain_data.meta.clone(),
        }
    }*/

    /*
    pub fn target_color(&self) -> gfx::handle::RenderTargetView<R, ColorFormat> {
        self.terrain_data.out_color.clone()
    }*/
}
