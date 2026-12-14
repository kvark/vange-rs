//!include globals.inc terrain/locals.inc surface.inc shadow.inc terrain/color.inc

struct Storage {
    data: array<atomic<u32>>,
};
@group(2) @binding(0) var<storage, read_write> s_Storage: Storage;

// This has to match SCATTER_GROUP_SIZE
//TODO: use specialization constants
@compute @workgroup_size(16, 16, 1)
fn clear(@builtin(global_invocation_id) pos: vec3<u32>) {
    let r = u_Locals.screen_rect;
    if (pos.x >= r.x && pos.y >= r.y && pos.x < r.x + r.z && pos.y < r.y + r.w) {
        //TODO: 0xFFFFFF00U when hex is supported
        atomicStore(&s_Storage.data[pos.y * r.z + pos.x], 4294967040u);
    }
}

@vertex
fn copy_vs(@builtin(vertex_index) index: u32) -> @builtin(position) vec4<f32> {
    return vec4<f32>(
        select(-1.0, 1.0, index < 2u),
        select(-1.0, 1.0, (index & 1u) == 1u),
        0.0, 1.0,
    );
}

struct CopyOutput {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

@fragment
fn copy_fs(@builtin(position) pos: vec4<f32>) -> CopyOutput {
    let value = atomicLoad(&s_Storage.data[u32(pos.y) * u_Locals.screen_rect.z + u32(pos.x)]);
    let depth_bits = value >> 8u;
    let depth = f32(depth_bits) / 16777215.0; //TODO: 0xFFFFFFu
    if (depth_bits == 16777215u) {
        return CopyOutput(u_Locals.fog_color, depth);
    }
    let world_pos = get_frag_world(pos.xy, depth);
    let surface = get_surface(world_pos.xy);
    let cave_visibility = select(
        0.25,
        1.0,
        world_pos.z > surface.low_alt || surface.low_alt == surface.high_alt,
    );
    let visibility = cave_visibility * fetch_shadow_visibility(world_pos);
    let color = apply_fog(evaluate_color_faced(value & 255u, world_pos, visibility), world_pos.xy);
    return CopyOutput(color, depth);
}


fn is_visible(p: vec4<f32>) -> bool {
    return p.w > 0.0 && p.z >= 0.0 &&
        p.x >= -p.w && p.x <= p.w &&
        p.y >= -p.w && p.y <= p.w;
}

fn add_voxel(pos: vec2<f32>, altitude: f32, ty: u32) {
    let screen_pos = u_Globals.view_proj * vec4<f32>(pos, altitude, 1.0);
    if (!is_visible(screen_pos)) {
        return;
    }
    var ndc = screen_pos.xyz / screen_pos.w;
    ndc.y *= -1.0; // flip Y
    let depth = clamp(ndc.z, 0.0, 1.0);
    let value = (u32(depth * 16777215.0) << 8u) | (ty & 255u); //TODO: 0xFFFFFFu

    let r = u_Locals.screen_rect;
    let tc = r.xy + clamp(
        vec2<u32>(round((ndc.xy * 0.5 + 0.5) * vec2<f32>(r.zw))),
        vec2<u32>(0u),
        r.zw - vec2<u32>(1u),
    );
    let _old = atomicMin(&s_Storage.data[tc.y * r.z + tc.x], value);
}

fn generate_scatter_pos(source_coord: vec2<f32>) -> vec2<f32> {
    var y: f32;
    if (true) {
        let y_sqrt = mix(
            sqrt(abs(u_Locals.sample_range.z)) * sign(u_Locals.sample_range.z),
            sqrt(abs(u_Locals.sample_range.w)) * sign(u_Locals.sample_range.w),
            source_coord.y
        );
        y = y_sqrt * y_sqrt * sign(y_sqrt);
    } else {
        y = mix(u_Locals.sample_range.z, u_Locals.sample_range.w, source_coord.y);
    }

    let x_limit = mix(
        u_Locals.sample_range.x, u_Locals.sample_range.y,
        (y - u_Locals.sample_range.z) / (u_Locals.sample_range.w - u_Locals.sample_range.z)
    );
    let x = mix(-x_limit, x_limit, source_coord.x);

    return u_Locals.cam_origin_dir.xy + u_Locals.cam_origin_dir.zw * y +
        vec2<f32>(u_Locals.cam_origin_dir.w, -u_Locals.cam_origin_dir.z) * x;
}

@compute @workgroup_size(16,16,1)
fn main(
    @builtin(global_invocation_id) global_id: vec3<u32>,
    @builtin(num_workgroups) num_workgroups: vec3<u32>,
) {
    let wg_size: vec3<u32> = vec3<u32>(16u, 16u, 1u); // has to match SCATTER_GROUP_SIZE
    let source_coord = vec2<f32>(global_id.xy) /
        vec2<f32>(num_workgroups.xy * wg_size.xy - vec2<u32>(1u));
    let pos = generate_scatter_pos(source_coord);

    let suf = get_surface(pos);
    var base = 0.0;
    let t = f32(global_id.z) / f32(num_workgroups.z * wg_size.z);

    if (suf.low_alt < suf.high_alt) {
        let alt = mix(suf.low_alt, 0.0, t);
        add_voxel(pos, alt, suf.low_type);
        base = suf.mid_alt;
    }
    if (true) {
        let alt = mix(suf.high_alt, base, t);
        add_voxel(pos, alt, suf.high_type);
    }
}
