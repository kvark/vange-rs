//!include globals.inc terrain/locals.inc surface.inc shadow.inc terrain/color.inc

struct Varyings {
    @location(0) vpos: vec4<f32>,
    @builtin(position) proj_pos: vec4<f32>,
};

@vertex
fn main_vs(
    @builtin(vertex_index) vert_index: u32,
    @builtin(instance_index) inst_index: u32,
) -> Varyings {
    let r = u_Locals.sample_range;
    // Slices are spread over the whole `0..height` range: the last
    // instance always lands at z = 0. Anchoring them at unit spacing
    // instead would make a reduced count truncate the *bottom* of the
    // range, deleting low terrain rather than coarsening all of it.
    let vpos = vec4<f32>(
        select(r.x, r.y, (vert_index & 1u) != 0u),
        select(r.z, r.w, (vert_index & 2u) != 0u),
        u_Surface.texture_scale.z - f32(inst_index + 1u) * u_Locals.terrain_params.x,
        1.0);
    return Varyings(vpos, u_Globals.view_proj * vpos);
}


//imported: Surface, u_TextureScale, get_surface, evaluate_color

@fragment
fn main_fs(in: Varyings) -> @location(0) vec4<f32> {
    let surface = get_surface(in.vpos.xy);
    var ty = 0u;
    if (in.vpos.z <= surface.low_alt) {
        ty = surface.low_type;
    } else if (in.vpos.z >= surface.mid_alt && in.vpos.z <= surface.high_alt) {
        ty = surface.high_type;
    } else {
        discard;
    };

    let cave_visibility = select(0.25, 1.0, in.vpos.z > surface.low_alt || surface.low_alt == surface.high_alt);
    let visibility = cave_visibility * fetch_shadow_visibility(in.vpos.xyz);
    return apply_fog(evaluate_color_faced(ty, in.vpos.xyz, visibility), in.vpos.xy);
}
