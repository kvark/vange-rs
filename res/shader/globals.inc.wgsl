struct Globals {
    camera_pos: vec4<f32>,
    view_proj: mat4x4<f32>,
    inv_view_proj: mat4x4<f32>,
    light_view_proj: mat4x4<f32>,
    light_pos: vec4<f32>,
    light_color: vec4<f32>,
    /// Closest local point light. `w` is radius; 0 disables it.
    local_light_pos: vec4<f32>,
    local_light_color: vec4<f32>,
    /// Vehicle we keep visible through intervening terrain. `xyz` is the
    /// body, `w` is its radius; 0 disables the hole.
    focus_pos: vec4<f32>,
    /// Distance haze, linear RGB.
    fog_color: vec4<f32>,
    /// X = haze start distance, Y = full haze.
    fog_params: vec4<f32>,
    /// Map lights, pairs of (xyz, radius) and (rgb, ring), see `MapLight`.
    map_lights: array<vec4<f32>, 12>,
};

@group(0) @binding(0) var<uniform> u_Globals: Globals;

/// 4×4 Bayer threshold in 0..1, stable in screen space (Diablo-style dissolve).
fn bayer4(frag_xy: vec2<f32>) -> f32 {
    let x = u32(frag_xy.x) & 3u;
    let y = u32(frag_xy.y) & 3u;
    // Row-major Bayer matrix / 16.
    let i = y * 4u + x;
    var m: array<f32, 16> = array<f32, 16>(
        0.0 / 16.0, 8.0 / 16.0, 2.0 / 16.0, 10.0 / 16.0,
        12.0 / 16.0, 4.0 / 16.0, 14.0 / 16.0, 6.0 / 16.0,
        3.0 / 16.0, 11.0 / 16.0, 1.0 / 16.0, 9.0 / 16.0,
        15.0 / 16.0, 7.0 / 16.0, 13.0 / 16.0, 5.0 / 16.0,
    );
    return m[i];
}

/// How solid terrain should stay at `pos` (1 = opaque, 0 = fully dissolved).
/// Soft along-axis and radial falloffs so the hole eases in/out like Diablo.
fn focus_cover(pos: vec3<f32>) -> f32 {
    let f = u_Globals.focus_pos;
    if (f.w <= 0.001) {
        return 1.0;
    }
    let cam = u_Globals.camera_pos.xyz;
    let car = f.xyz;
    let to_car = car - cam;
    let dist_car = length(to_car);
    if (dist_car <= f.w) {
        return 1.0;
    }
    let to_pos = pos - cam;
    let dist_pos = length(to_pos);
    // Past the car body: never dissolve the ground under/behind the mechos.
    if (dist_pos >= dist_car - f.w * 0.25) {
        return 1.0;
    }
    let axis = to_car / dist_car;
    let along = dot(to_pos, axis);
    if (along <= 0.0) {
        return 1.0;
    }
    let along_n = along / dist_car;
    // Soft ramp from the camera, soft ramp back near the car.
    let along_w = smoothstep(0.02, 0.22, along_n) * (1.0 - smoothstep(0.68, 0.96, along_n));
    let perp = length(to_pos - axis * along);
    let cone_r = max(f.w * 0.4, f.w * along_n * 2.0);
    // 1 on the view axis, 0 outside the cone.
    let radial = 1.0 - smoothstep(cone_r * 0.45, cone_r, perp);
    let dissolve = clamp(along_w * radial, 0.0, 1.0);
    return 1.0 - dissolve;
}

/// Screen opacity: soft cover + Bayer dither band (blend + dissolve).
fn focus_opacity(pos: vec3<f32>, frag_xy: vec2<f32>) -> f32 {
    let cover = focus_cover(pos);
    if (cover >= 0.999) {
        return 1.0;
    }
    if (cover <= 0.001) {
        return 0.0;
    }
    let dither = bayer4(frag_xy);
    // Soft threshold around the Bayer value — pixels dissolve gradually
    // instead of a hard screen-door or a muddy flat veil.
    return smoothstep(dither - 0.14, dither + 0.14, cover);
}

/// Back-compat alias used by older call sites; no dither (prefer focus_opacity).
fn focus_visibility(pos: vec3<f32>) -> f32 {
    return focus_cover(pos);
}

// The original's dynamic map lights (`particle/light.cpp`): they raise the
// terrain's shade under them, so the result scales the albedo. A ring lights
// a band around its radius on the ground (`LIGHT_TYPE::TOR`).
// Cap on the summed lift the map lights add to the albedo.
const c_MapLightMax: f32 = 0.3;

fn map_light(pos: vec3<f32>, normal: vec3<f32>) -> vec3<f32> {
    var sum = vec3<f32>(0.0);
    for (var i = 0u; i < 6u; i++) {
        let p = u_Globals.map_lights[2u * i];
        let c = u_Globals.map_lights[2u * i + 1u];
        if (p.w <= 0.0) {
            continue;
        }
        var f = 0.0;
        if (c.w > 0.5) {
            let t = (length(pos.xy - p.xy) - p.w) / max(p.w * 0.12, 3.0);
            // A ring is a line on the ground: it lights ground-facing
            // surfaces near its own height, not the walls rising around
            // it, so a station reads as an outline, not a flood.
            let dz = (pos.z - p.z) / 100.0;
            f = exp(-t * t) * exp(-dz * dz) * clamp(normal.z, 0.0, 1.0);
        } else {
            let to_l = p.xyz - pos;
            let dist = length(to_l);
            let a = clamp(1.0 - dist / p.w, 0.0, 1.0);
            f = a * a * max(0.0, dot(normal, to_l / max(dist, 0.001)));
        }
        sum += c.rgb * f;
    }
    // Overlapping rings (a station cluster) must not stack into a flood.
    return min(sum, vec3<f32>(c_MapLightMax));
}

fn closest_local_light(pos: vec3<f32>, normal: vec3<f32>) -> f32 {
    let pl = u_Globals.local_light_pos;
    if (pl.w <= 0.001) {
        return 0.0;
    }
    let to_l = pl.xyz - pos;
    let dist = length(to_l);
    let atten = clamp(1.0 - dist / pl.w, 0.0, 1.0);
    return atten * atten * max(0.0, dot(normal, to_l / max(dist, 0.001)));
}
