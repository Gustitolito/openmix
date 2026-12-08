// Phase 4: full-screen transition evaluation for every GpuTransitionOpcode.
// tex0 = A (outgoing), tex1 = B (incoming), tex2 = stinger media canvas.

struct TransitionUniforms {
    mode: vec4<u32>,
    time: vec4<f32>,
    anchor: vec4<f32>,
    camera: vec4<f32>,
    media: vec4<u32>,
}

@group(0) @binding(0) var<uniform> u: TransitionUniforms;

const OP_CUT: u32 = 0u;
const OP_FADE: u32 = 1u;
const OP_WIPE: u32 = 2u;
const OP_SLIDE: u32 = 3u;
const OP_ZOOM: u32 = 4u;
const OP_CROSS_ZOOM: u32 = 5u;
const OP_FLY: u32 = 6u;
const OP_FLY_ROTATE: u32 = 7u;
const OP_CUBE: u32 = 8u;
const OP_CUBE_ZOOM: u32 = 9u;
const OP_MERGE: u32 = 10u;
const OP_STINGER: u32 = 11u;

fn eval_easing(r: f32, easing_mode: u32) -> f32 {
    if easing_mode == 1u {
        return r * r * (3.0 - 2.0 * r);
    }
    if easing_mode == 2u {
        let v = 2.0 * (1.0 - r);
        return select(1.0 - 0.5 * v * v * v, 4.0 * r * r * r, r < 0.5);
    }
    return r;
}

fn sample_bounded_card(tex: texture_2d<f32>, samp: sampler, uv: vec2<f32>) -> vec4<f32> {
    let c = textureSampleLevel(tex, samp, clamp(uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
    let in_bounds = all(uv >= vec2<f32>(0.0)) && all(uv < vec2<f32>(1.0));
    return select(vec4<f32>(0.0), c, in_bounds);
}

fn radial_zoom_blur(
    tex: texture_2d<f32>,
    samp: sampler,
    uv: vec2<f32>,
    center: vec2<f32>,
    scale: f32,
    t: f32,
) -> vec4<f32> {
    var acc = vec4<f32>(0.0);
    let sin_env = sin(PI * t);
    for (var i = 0u; i < 8u; i = i + 1u) {
        let tap_pull = 1.0 - 0.12 * sin_env * (f32(i) / 7.0);
        let sample_uv = center + (uv - center) * (tap_pull / max(scale, 1e-4));
        acc = acc + textureSampleLevel(tex, samp, clamp(sample_uv, vec2<f32>(0.0), vec2<f32>(1.0)), 0.0);
    }
    return acc * 0.125;
}

fn rot_y(v: vec3<f32>, c: f32, s: f32) -> vec3<f32> {
    return vec3<f32>(c * v.x + s * v.z, v.y, -s * v.x + c * v.z);
}

// Ray / rectangular face intersection. Returns (q, h, s) with s < 0 on a miss.
fn face_hit(
    cam: vec3<f32>,
    dir: vec3<f32>,
    center: vec3<f32>,
    eq: vec3<f32>,
    eh: vec3<f32>,
    normal: vec3<f32>,
) -> vec3<f32> {
    let miss = vec3<f32>(0.0, 0.0, -1.0);
    if dot(normal, cam - center) <= 0.0 {
        return miss;
    }
    let denom = dot(dir, normal);
    if abs(denom) < 1e-6 {
        return miss;
    }
    let s = dot(center - cam, normal) / denom;
    if s <= 0.0 {
        return miss;
    }
    let p = cam + s * dir - center;
    let q = dot(p, eq) / dot(eq, eq);
    let h = dot(p, eh) / dot(eh, eh);
    if abs(q) > 1.0 || abs(h) > 1.0 {
        return miss;
    }
    return vec3<f32>(q, h, s);
}

fn eval_cube(uv: vec2<f32>, t: f32, zoom: bool) -> vec4<f32> {
    let a = u.camera.x;
    let d = u.camera.y;
    let reverse = u.mode.z != 0u;
    let ndc = vec2<f32>(2.0 * uv.x - 1.0, 1.0 - 2.0 * uv.y);
    let cam = vec3<f32>(0.0, 0.0, d);
    let dir = vec3<f32>(ndc.x * a, ndc.y, 0.0) - cam;
    let phi = select(-t, t, reverse) * 0.5 * PI;
    let c = cos(phi);
    let s = sin(phi);
    let pull = select(0.0, u.camera.z * sin(PI * t), zoom);
    let offset = vec3<f32>(0.0, 0.0, -a - pull);
    let eh = vec3<f32>(0.0, 1.0, 0.0);

    let hit_a = face_hit(
        cam,
        dir,
        rot_y(vec3<f32>(0.0, 0.0, a), c, s) + offset,
        rot_y(vec3<f32>(a, 0.0, 0.0), c, s),
        eh,
        rot_y(vec3<f32>(0.0, 0.0, 1.0), c, s),
    );
    let side = select(1.0, -1.0, reverse);
    let hit_b = face_hit(
        cam,
        dir,
        rot_y(vec3<f32>(side * a, 0.0, 0.0), c, s) + offset,
        rot_y(vec3<f32>(0.0, 0.0, -side * a), c, s),
        eh,
        rot_y(vec3<f32>(side, 0.0, 0.0), c, s),
    );
    let color_a = textureSampleLevel(tex0, samp_linear, vec2<f32>(0.5 * (hit_a.x + 1.0), 0.5 * (1.0 - hit_a.y)), 0.0);
    let color_b = textureSampleLevel(tex1, samp_linear, vec2<f32>(0.5 * (hit_b.x + 1.0), 0.5 * (1.0 - hit_b.y)), 0.0);
    let a_ok = hit_a.z > 0.0;
    let b_ok = hit_b.z > 0.0;
    if a_ok && (!b_ok || hit_a.z <= hit_b.z) {
        return color_a;
    }
    if b_ok {
        return color_b;
    }
    return vec4<f32>(0.0);
}

@fragment
fn fs_transition(in: FsIn) -> @location(0) vec4<f32> {
    let uv = in.uv;
    let a_exact = textureSampleLevel(tex0, samp_nearest, uv, 0.0);
    let b_exact = textureSampleLevel(tex1, samp_nearest, uv, 0.0);
    let r = clamp(u.time.x, 0.0, 1.0);
    let opcode = u.mode.x;

    if opcode == OP_STINGER {
        let base = select(a_exact, b_exact, u.media.y != 0u);
        let media = textureSampleLevel(tex2, samp_linear, uv, 0.0);
        return blend_over(media, base);
    }
    if r <= 0.0 {
        return a_exact;
    }
    if r >= 1.0 {
        return b_exact;
    }
    let t = eval_easing(r, u.mode.y);
    let center = u.anchor.xy;

    switch opcode {
        case OP_CUT: {
            return select(a_exact, b_exact, r >= 0.5);
        }
        case OP_WIPE: {
            return mix(a_exact, b_exact, directional_wipe_mask(uv, t, u.time.y, u.time.z));
        }
        case OP_SLIDE: {
            let v = u.anchor.zw;
            let incoming = sample_bounded_card(tex1, samp_linear, uv + (1.0 - t) * v);
            let base = select(a_exact, sample_bounded_card(tex0, samp_linear, uv - t * v), u.mode.w != 0u);
            return blend_over(incoming, base);
        }
        case OP_ZOOM: {
            let s = max(t, 1e-4);
            let incoming = sample_bounded_card(tex1, samp_linear, center + (uv - center) / s)
                * smoothstep(0.0, 0.05, t);
            return blend_over(incoming, a_exact);
        }
        case OP_CROSS_ZOOM: {
            let k = u.time.w;
            let za = radial_zoom_blur(tex0, samp_linear, uv, center, 1.0 + k * t, t);
            let zb = radial_zoom_blur(tex1, samp_linear, uv, center, 1.0 + k * (1.0 - t), t);
            return mix(za, zb, t);
        }
        case OP_FLY: {
            let v = normalize(select(u.anchor.zw, vec2<f32>(1.0, 0.0), dot(u.anchor.zw, u.anchor.zw) < 1e-8));
            let s = 0.8 + 0.2 * t;
            let h = -(1.0 - t) * v;
            let q = center + (uv - h - center) / s;
            let shadow_a = 0.22 * sin(PI * t)
                * sample_bounded_card(tex1, samp_linear, q - vec2<f32>(0.015, 0.02) / s).a;
            let shadowed = blend_over(vec4<f32>(0.0, 0.0, 0.0, shadow_a), a_exact);
            return blend_over(sample_bounded_card(tex1, samp_linear, q), shadowed);
        }
        case OP_FLY_ROTATE: {
            // Incoming card is drawn by the perspective placement pipeline.
            return a_exact;
        }
        case OP_CUBE: {
            return eval_cube(uv, t, false);
        }
        case OP_CUBE_ZOOM: {
            return eval_cube(uv, t, true);
        }
        default: {
            // OP_FADE and the zero-match OP_MERGE fallback.
            return mix(a_exact, b_exact, t);
        }
    }
}
