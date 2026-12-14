//!include globals.inc

struct Debug {
    color: vec4<f32>,
};

@group(1) @binding(0) var<uniform> c_Debug: Debug;

struct Varyings {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
};

@vertex
fn main_vs(@location(0) pos: vec4<f32>, @location(1) color: vec4<f32>) -> Varyings {
    return Varyings(
        u_Globals.view_proj * pos,
        color,
    );
}

@fragment
fn main_fs(in: Varyings) -> @location(0) vec4<f32> {
    return in.color;
}

// Soft camera-facing splats (dust puffs). The camera axes come from the rows
// of the view-projection matrix, so no extra uniform is needed; a billboard is
// symmetric, so the road camera's flipped Y does not matter.
struct SplatVaryings {
    @builtin(position) pos: vec4<f32>,
    @location(0) corner: vec2<f32>,
    @location(1) color: vec4<f32>,
};

@vertex
fn splat_vs(
    @location(0) center: vec4<f32>,
    @location(1) corner: vec2<f32>,
    @location(2) color: vec4<f32>,
) -> SplatVaryings {
    let m = u_Globals.view_proj;
    let right = normalize(vec3<f32>(m[0][0], m[1][0], m[2][0]));
    let up = normalize(vec3<f32>(m[0][1], m[1][1], m[2][1]));
    let world = center.xyz + (right * corner.x + up * corner.y) * center.w;
    return SplatVaryings(m * vec4<f32>(world, 1.0), corner, color);
}

@fragment
fn splat_fs(in: SplatVaryings) -> @location(0) vec4<f32> {
    let r2 = dot(in.corner, in.corner);
    // Round, soft-edged: 1 at the centre, 0 at the rim, no hard edge.
    let falloff = (1.0 - min(r2, 1.0));
    return vec4<f32>(in.color.rgb, in.color.a * falloff * falloff);
}
