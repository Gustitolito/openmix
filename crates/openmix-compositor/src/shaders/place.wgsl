// Phase 3 / overlays / Merge: 2D/3D DVE perspective quad, crop, SDF rounded border.

struct PlacementUniforms {
    geom: vec4<f32>,
    pose: vec4<f32>,
    angles_opacity: vec4<f32>,
    crop: vec4<f32>,
    border_geom: vec4<f32>,
    border_color_lin: vec4<f32>,
    fitted_px: vec4<f32>,
}

struct PlaceDraw {
    p: PlacementUniforms,
    // [wipe_angle_rad, wipe_progress, wipe_enabled, mix_b_t]
    fx: vec4<f32>,
    // [has_second_source, canvas_w, canvas_h, 0]
    fx2: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: PlaceDraw;

struct PlaceOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

fn rotate2d(v: vec2<f32>, angle: f32) -> vec2<f32> {
    let c = cos(angle);
    let s = sin(angle);
    return vec2<f32>(c * v.x - s * v.y, s * v.x + c * v.y);
}

// Projects quad corner uv in [0, 1]^2 into clip space (x, y, z_ndc [0..1], w_clip).
fn project_quad_vertex(uv: vec2<f32>, p: PlacementUniforms) -> vec4<f32> {
    let local_x = (2.0 * uv.x - 1.0) * p.geom.x * p.pose.z;
    let local_y = (1.0 - 2.0 * uv.y) * p.geom.y * p.pose.w;

    // Intrinsic Euler rotation X -> Y -> Z.
    let yz = rotate2d(vec2<f32>(local_y, 0.0), p.angles_opacity.x);
    let zx = rotate2d(vec2<f32>(yz.y, local_x), p.angles_opacity.y);
    let xy = rotate2d(vec2<f32>(zx.y, yz.x), p.angles_opacity.z)
        + vec2<f32>(p.pose.x * p.geom.z, -p.pose.y);

    let d = p.geom.w;
    let w_clip = d - zx.x;
    let z_near = 0.01;
    let z_far = 256.0;
    let z_clip = z_far * (w_clip - z_near) / (z_far - z_near);
    return vec4<f32>(d * xy.x / p.geom.z, d * xy.y, z_clip, w_clip);
}

fn sdf_rounded_box(pt_px: vec2<f32>, half_ext_px: vec2<f32>, radius_px: f32) -> f32 {
    let r = min(radius_px, min(half_ext_px.x, half_ext_px.y));
    let q = abs(pt_px) - half_ext_px + vec2<f32>(r);
    return length(max(q, vec2<f32>(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

fn apply_crop_and_border(premult_src: vec4<f32>, uv: vec2<f32>, p: PlacementUniforms) -> vec4<f32> {
    let lo = p.crop.xy;
    let hi = vec2<f32>(1.0) - p.crop.zw;
    let center_uv = 0.5 * (lo + hi);
    let half_px = max(0.5 * (hi - lo) * p.fitted_px.xy, vec2<f32>(0.0));
    let pt_px = (uv - center_uv) * p.fitted_px.xy;

    // Evaluated in uniform control flow before any conditional selection.
    let dist = sdf_rounded_box(pt_px, half_px, p.border_geom.y);
    let aa = max(0.5 * fwidth(dist), 0.001) + 0.5 * p.border_geom.z;

    if any(hi <= lo) {
        return vec4<f32>(0.0);
    }
    if p.border_geom.w == 0.0 {
        let inside = all(uv >= lo) && all(uv < hi);
        return select(vec4<f32>(0.0), premult_src * p.angles_opacity.w, inside);
    }

    let outer_cov = 1.0 - smoothstep(-aa, aa, dist);
    let inner_cov = 1.0 - smoothstep(-aa, aa, dist + p.border_geom.x);
    let border_premult = vec4<f32>(p.border_color_lin.rgb * p.border_color_lin.a, p.border_color_lin.a);
    let ring_blend = border_premult + premult_src * (1.0 - border_premult.a);
    let combined = inner_cov * premult_src + (outer_cov - inner_cov) * ring_blend;
    return combined * p.angles_opacity.w;
}

@vertex
fn vs_place(@builtin(vertex_index) index: u32) -> PlaceOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let uv = corners[index];
    var out: PlaceOut;
    out.pos = project_quad_vertex(uv, u.p);
    out.uv = uv;
    return out;
}

@fragment
fn fs_place(in: PlaceOut) -> @location(0) vec4<f32> {
    let a = textureSampleLevel(tex0, samp_linear, in.uv, 0.0);
    let b = textureSampleLevel(tex1, samp_linear, in.uv, 0.0);
    let src = select(a, mix(a, b, u.fx.w), u.fx2.x > 0.5);
    var out = apply_crop_and_border(src, in.uv, u.p);
    if u.fx.z > 0.5 {
        let screen_uv = in.pos.xy / max(u.fx2.yz, vec2<f32>(1.0));
        out = out * directional_wipe_mask(screen_uv, u.fx.y, u.fx.x, 0.0);
    }
    return out;
}
