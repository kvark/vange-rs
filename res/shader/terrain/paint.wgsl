//!include globals.inc terrain/locals.inc surface.inc shadow.inc terrain/color.inc

fn generate_paint_pos(instance_index: u32) -> vec2<f32> {
    let row_size = u32(ceil(u_Locals.sample_range.y - u_Locals.sample_range.x));
    let rel_x = f32(instance_index % row_size);
    let rel_y = f32(instance_index / row_size);
    let x = select(u_Locals.sample_range.y - rel_x, u_Locals.sample_range.x + rel_x, u_Locals.cam_origin_dir.z > 0.0);
    let y = select(u_Locals.sample_range.w - rel_y, u_Locals.sample_range.z + rel_y, u_Locals.cam_origin_dir.w > 0.0);
    return vec2<f32>(x, y);
}

/// A step down to the camera-side neighbour smaller than this (world
/// units) is drawn as a ramp instead of a vertical box side, so a slope
/// reads as a slope rather than a stack of column walls. Bigger steps are
/// real cliffs and stay vertical.
const c_RampMaxDrop: f32 = 24.0;

struct Varyings {
    @builtin(position) position: vec4<f32>,
    @location(0) world_pos: vec3<f32>,
    @location(1) @interpolate(flat) ty: u32,
    @location(2) plane_pos: vec3<f32>,
};

@vertex
fn vertex(
    @builtin(vertex_index) vertex_index: u32,
    @builtin(instance_index) instance_index: u32,
) -> Varyings {
    let pos_center = generate_paint_pos(instance_index);

    let suf = get_surface(pos_center);

    let axis = (vec3<u32>(vertex_index) & vec3<u32>(1u, 2u, 4u)) != vec3<u32>(0u);
    let is_high = (vertex_index & 0x10u) != 0u;
    let heights = vec4<f32>(0.0, suf.low_alt, suf.mid_alt, suf.high_alt);
    let shift = (u_Globals.camera_pos.xyz > vec3<f32>(pos_center, heights.z)) != axis;
    let h2 = select(heights.xy, heights.zw, is_high);
    let altitude = select(h2.x, h2.y, shift.z);
    var plane_pos = vec3<f32>(pos_center, altitude);

    var pos = vec3<f32>(floor(pos_center) + vec2<f32>(shift.xy), altitude);
    // The bottom edge of a side face of a single-level column, seen from
    // above: if the neighbour on that side (toward the camera) is a little
    // lower, slide the edge onto the neighbour's far edge at its height, so
    // the side becomes a ramp down to it. Index bit 3 marks the Y-facing
    // side (it shares its bottom corner with the X-facing one). Tops, and
    // anything flat, are untouched.
    let single = suf.low_alt == suf.high_alt;
    if (!is_high && axis.z && single && u_Globals.camera_pos.z > suf.high_alt) {
        let toward = select(vec2<f32>(-1.0), vec2<f32>(1.0), u_Globals.camera_pos.xy > pos_center);
        let step = select(vec2<f32>(toward.x, 0.0), vec2<f32>(0.0, toward.y), (vertex_index & 8u) != 0u);
        let next = get_surface(pos_center + step);
        let drop = suf.high_alt - next.high_alt;
        if (drop > 0.0 && drop < c_RampMaxDrop && next.low_alt == next.high_alt) {
            pos = vec3<f32>(pos.xy + step, next.high_alt);
            plane_pos = vec3<f32>(pos_center + step, next.high_alt);
        }
    }
    let ty = select(suf.low_type, suf.high_type, is_high);

    return Varyings(
        u_Globals.view_proj * vec4<f32>(pos, 1.0),
        pos,
        ty,
        plane_pos,
    );
}

//imported: Surface, u_Globals, get_surface, evaluate_color, apply_fog, fetch_shadow

@fragment
fn fragment(in: Varyings) -> @location(0) vec4<f32> {
    let visibility = fetch_shadow_visibility(in.plane_pos);
    let terrain_color = evaluate_color(in.ty, in.world_pos, visibility);
    return apply_fog(terrain_color, in.plane_pos.xy);
}
