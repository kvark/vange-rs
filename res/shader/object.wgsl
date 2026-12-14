//!include body.inc globals.inc quat.inc shadow.inc surface.inc

const c_BodyColorId: u32 = 1u;
const c_WheelColorId: u32 = 3u;
const c_WindowColorId: u32 = 2u;

struct Storage {
    bodies: array<Body>,
};

@group(0) @binding(2) var<storage, read> s_Storage: Storage;

// Per-Y water level. Lives on the same bind group as the surface
// uniforms / terrain meta (@group(1)) — these are all bound from the
// terrain pipeline, or from the model-viewer stub.
@group(1) @binding(4) var t_Flood: texture_2d<f32>;

// Object-local resources: per-color lookup, palette texture, sampler.
@group(2) @binding(0) var t_ColorTable: texture_2d<u32>;
@group(2) @binding(1) var t_Palette: texture_2d<f32>;
// Palette sampler comes from globals — this group's binding 2 is the
// `NonFiltering` colour-table sampler used only by the vertex stage.
@group(0) @binding(1) var s_PaletteSampler: sampler;

struct Geometry {
    @location(3) pos_scale: vec4<f32>,
    @location(4) orientation: vec4<f32>,
    @location(6) body_and_color_id: vec2<u32>,
};

struct BodyGeometry {
    orient: vec4<f32>,
    pos: vec3<f32>,
    scale: f32,
};

fn get_body(id: u32) -> BodyGeometry {
    //let pos_scale = s_Storage.bodies[id].pos_scale;
    //let orient = s_Storage.bodies[body_id].orientation;
    let pos_scale = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    let orient = vec4<f32>(0.0, 0.0, 0.0, 1.0);
    return BodyGeometry(
        orient,
        pos_scale.xyz,
        pos_scale.w,
    );
}

@vertex
fn geometry_vs(
    @location(0) vertex: vec4<i32>,
    geo: Geometry,
) -> @builtin(position) vec4<f32> {
    let body = get_body(geo.body_and_color_id.x);

    let local = qrot(geo.orientation, vec3<f32>(vertex.xyz)) * geo.pos_scale.w + geo.pos_scale.xyz;
    let world = qrot(body.orient, local) * body.scale + body.pos;
    return u_Globals.view_proj * vec4<f32>(world, 1.0);
}

struct Varyings {
    @builtin(position) proj_pos: vec4<f32>,
    @location(0) palette_range: vec2<f32>,
    @location(1) position: vec3<f32>,
    @location(2) normal: vec3<f32>,
    // WGSL requires an integer inter-stage value to be explicitly flat;
    // there is no other way to interpolate one. Naga and Chrome accept
    // the omission, WebKit rejects the module outright.
    @location(3) @interpolate(flat) color_id: u32,
    // Original per-normal specular power (`n_power`), 0 = diffuse.
    @location(4) power: f32,
    // Vertex position in the part's own model frame (m3d units, about
    // +-127), for detail that sticks to the body rather than the world.
    @location(5) model_pos: vec3<f32>,
};

@vertex
fn color_vs(
    @location(0) vertex: vec4<i32>,
    @location(1) color_index: u32,
    @location(2) normal: vec4<f32>,
    geo: Geometry,
) -> Varyings {
    let body = get_body(geo.body_and_color_id.x);

    let local = qrot(geo.orientation, vec3<f32>(vertex.xyz)) * geo.pos_scale.w + geo.pos_scale.xyz;
    let world = qrot(body.orient, local) * body.scale + body.pos;

    let color_id = select(color_index, geo.body_and_color_id.y, color_index == c_BodyColorId);
    let range = textureLoad(t_ColorTable, vec2<i32>(i32(color_id), 0), 0).xy;
    let palette_range = vec2<f32>(vec2<u32>(range.x, range.x + (128u >> range.y)));

    let n = normalize(normal.xyz);
    let world_normal = qrot(body.orient, qrot(geo.orientation, n));
    return Varyings(
        u_Globals.view_proj * vec4<f32>(world, 1.0),
        palette_range,
        world,
        world_normal,
        color_id,
        normal.w * 127.0,
        vec3<f32>(vertex.xyz),
    );
}

const c_WaterTerrain: u32 = 0u;

// Per-Y flood map sample, scaled into world Z. Mirrors the formula in
// `water.wgsl::main_vs`. Sampling a 1×1 stub texture (model viewer)
// returns 0; a stub `texture_scale.z = 0` then keeps the resulting
// water Z at 0, which makes the fragment-side submersion check a
// no-op for vehicles above ground.
fn flood_z_at(world_y: f32) -> f32 {
    let dim = textureDimensions(t_Flood);
    let section_y = u_Surface.texture_scale.y / f32(dim.x);
    let row_raw = i32(floor(world_y / section_y));
    let row = ((row_raw % i32(dim.x)) + i32(dim.x)) % i32(dim.x);
    let raw = textureLoad(t_Flood, vec2<i32>(row, 0), 0).x;
    return raw * u_Surface.texture_scale.z;
}

// Matches the documented fallback water tint from
// `src/level/mod.rs::load` (`0 => (0.0, 0.0, 200.0), // blue (water)`)
// and the surface tone in `water.wgsl`.

// IEC 61966-2-1, as in the terrain shaders (#447).
fn srgb_to_linear(c: vec3<f32>) -> vec3<f32> {
    return select(
        pow((c + 0.055) / 1.055, vec3<f32>(2.4)),
        c / 12.92,
        c <= vec3<f32>(0.04045),
    );
}
fn linear_to_srgb(c: vec3<f32>) -> vec3<f32> {
    let x = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    return select(
        1.055 * pow(x, vec3<f32>(1.0 / 2.4)) - 0.055,
        x * 12.92,
        x <= vec3<f32>(0.0031308),
    );
}

fn palette_at(index: f32) -> vec3<f32> {
    let tc = (index + 0.5) / 256.0;
    return textureSample(t_Palette, s_PaletteSampler, vec2<f32>(tc, 0.5)).rgb;
}

// Mechos shading in linear RGB, through the same sun and local-light
// colours as the terrain (#447). The colour id's palette range is the
// original's ramp for that material; its dark and bright ends become the
// shadow and lit tones, and the light interpolates between them in linear
// RGB. Normals the original marked as metal (`n_power` > 0) add its
// specular term, (R·V)^power, and a faint rim so silhouettes separate
// from the ground.
@fragment
fn color_fs(in: Varyings, @builtin(front_facing) is_front: bool) -> @location(0) vec4<f32> {
    let shadow_visibility = fetch_shadow_visibility(in.position);
    let normal = normalize(in.normal) * select(-1.0, 1.0, is_front);
    let light = normalize(u_Globals.light_pos.xyz - in.position * u_Globals.light_pos.w);
    let sun = max(0.0, dot(normal, light));
    let local = closest_local_light(in.position, normal);

    let lo = in.palette_range.x;
    let hi = in.palette_range.y - 1.0;
    var dark = palette_at(lo);
    var bright = palette_at(hi);
    if (in.color_id == c_WheelColorId) {
        dark = vec3<f32>(0.0);
        bright = vec3<f32>(60.0 / 255.0);
    }
    let target_srgb = u_Globals.light_color.w > 0.5;
    // The palette texture follows the target format, so on an sRGB target
    // the samples arrive linear. The original walked the ramp by palette
    // index, i.e. in encoded values; mixing the decoded ends in linear
    // light lifts the mid-tones toward the bright end (the washed-out
    // bright green). Decode back to encoded here, shade there, and encode
    // the result for the target at the end.
    if (target_srgb) {
        dark = linear_to_srgb(dark);
        bright = linear_to_srgb(bright);
    }
    // Ambient floor. A floor on every face flattened the body panels, so
    // the body keeps only a small floor, and the larger floor that keeps
    // shadowed weapon and wheel faces from going black (their ramps start
    // at black) applies to those parts only.
    let is_body =
        in.color_id != 5u && in.color_id != c_WheelColorId && in.color_id != c_WindowColorId;
    let ambient = select(0.22, 0.06, is_body);
    // The body's top faces sit well off the sun, so a plain n·L keeps
    // them in the middle of the ramp: flat and darker than the 1998
    // highlights. Scale the body's sun term so lit panels climb toward
    // the bright end of the original ramp, while faces turned away stay
    // low because the scale multiplies rather than lifts.
    // The cycle light scales the intensity, as in the original, rather
    // than the resulting colour (which `light_color` already carries).
    let cycle_light = clamp(u_Globals.camera_pos.w, 0.0, 1.0);
    let lit_raw = sun * shadow_visibility * cycle_light;
    let lit = select(lit_raw, min(lit_raw * 1.8, 1.0), is_body);
    let diffuse = ambient + (1.0 - ambient) * lit;
    // Undo the cycle scale baked into `light_color`; it is applied to the
    // intensity above instead.
    let sun_color = max(u_Globals.light_color.xyz, vec3<f32>(0.0)) / max(cycle_light, 0.001);
    var color = mix(dark, bright, clamp(diffuse, 0.0, 1.0)) * sun_color;
    // Local lights are shadowed like the sun was in the original
    // (`fetch_shadow` scaled `max(sun, local)`).
    color += (bright - dark) * local * shadow_visibility * u_Globals.local_light_color.xyz;

    // Body detail, procedural and in RGB: the 1998 sprites read as worn
    // painted metal, not one flat ramp. A grime gradient darkens the lower
    // hull (and the underside the sun never reaches), and a low-frequency
    // mottle in the model frame breaks up the large panels.
    if (is_body) {
        let h = clamp(in.model_pos.z / 96.0 * 0.5 + 0.5, 0.0, 1.0);
        let grime = mix(0.62, 1.0, smoothstep(0.15, 0.75, h));
        let m = in.model_pos * 0.09;
        let mottle = 0.5 + 0.25 * (sin(m.x * 1.7 + sin(m.y * 1.3)) + sin(m.y * 2.1 + m.z * 1.1));
        // The 1998 paint is slightly less than fully saturated, so a
        // small 6% pull toward luminance, not the earlier 25%.
        let luma = dot(color, vec3<f32>(0.299, 0.587, 0.114));
        color = mix(color, vec3<f32>(luma), 0.06) * grime * mix(0.86, 1.04, mottle);
    }

    let view = normalize(u_Globals.camera_pos.xyz - in.position);
    if (in.power > 0.5) {
        let refl = reflect(-light, normal);
        let rv = max(0.0, dot(refl, view));
        var spec = 0.35 * pow(rv, in.power) * sun * shadow_visibility * cycle_light;
        // Shading runs in encoded values, so the white highlight is
        // encoded too before it is added.
        if (target_srgb) {
            spec = linear_to_srgb(vec3<f32>(spec)).x;
        }
        color += vec3<f32>(spec) * sun_color;
    }
    let rim = pow(1.0 - max(0.0, dot(normal, view)), 3.0) * 0.12 * (0.3 + 0.7 * sun);
    color += (bright - dark) * rim;

    // Underwater. The original draws a vehicle pixel below the water level
    // as `*draw_vbuf = colour & 15` (src/3d/optimize.cpp:1037, :1099): the low
    // four bits of the palette index are the shade step, and indices 0..15
    // are the world palette's first (water) entries, so a submerged part
    // keeps its shading but is painted in the water's colours.
    // (`WaterColorTable`, hobj.cpp:2515, is only used by the wave sprite in
    // particle/df.cpp:281, not by vehicles.) The gate is the world height
    // against the flood level, so it does not depend on the draw order; the
    // water pass still draws last and blends over this.
    let surface = get_surface(in.position.xy);
    let water_z = flood_z_at(in.position.y);
    // The shade picks a tone between the water entries 0 and 15, as
    // `colour & 15` does, but as a continuous RGB blend of the two ends
    // (in encoded values, like the body ramp) rather than an index lookup.
    // Sampled outside the branch to keep control flow uniform.
    var water_dark = palette_at(0.0);
    var water_bright = palette_at(15.0);
    if (target_srgb) {
        water_dark = linear_to_srgb(water_dark);
        water_bright = linear_to_srgb(water_bright);
    }
    let water_color = mix(water_dark, water_bright, clamp(diffuse, 0.0, 1.0));
    if (surface.low_type == c_WaterTerrain && water_z - in.position.z > 0.0) {
        color = water_color;
    }
    if (target_srgb) {
        color = srgb_to_linear(color);
    }
    // Distance haze, the same as the terrain's, so a far vehicle fades
    // with the ground under it. The haze colour is linear; on a Unorm
    // target the colour here is still encoded.
    let fog_distance = length(in.position.xy - u_Globals.camera_pos.xy);
    let fog_amount = smoothstep(u_Globals.fog_params.x, u_Globals.fog_params.y, fog_distance);
    let fog_color = select(linear_to_srgb(u_Globals.fog_color.rgb), u_Globals.fog_color.rgb, target_srgb);
    color = mix(color, fog_color, fog_amount);
    return vec4<f32>(color, 1.0);
}
