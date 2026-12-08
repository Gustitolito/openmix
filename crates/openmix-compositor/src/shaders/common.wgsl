// OpenMix compositor — shared WGSL bindings and color-science helpers.
// Clean-room formulation from IEC 61966-2-1 (sRGB) and ITU-R BT.601/709/2020.

@group(1) @binding(0) var tex0: texture_2d<f32>;
@group(1) @binding(1) var tex1: texture_2d<f32>;
@group(1) @binding(2) var tex2: texture_2d<f32>;
@group(1) @binding(3) var samp_linear: sampler;
@group(1) @binding(4) var samp_nearest: sampler;

const PI: f32 = 3.14159265;
const LUMA_709: vec3<f32> = vec3<f32>(0.2126, 0.7152, 0.0722);

struct FsIn {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
}

// One oversized triangle covering the viewport; `uv` spans [0, 1] across the viewport.
@vertex
fn vs_fullscreen(@builtin(vertex_index) index: u32) -> FsIn {
    let x = f32((index << 1u) & 2u);
    let y = f32(index & 2u);
    var out: FsIn;
    out.pos = vec4<f32>(2.0 * x - 1.0, 1.0 - 2.0 * y, 0.0, 1.0);
    out.uv = vec2<f32>(x, y);
    return out;
}

fn srgb_to_linear_safe(c: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(c, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = pow(max((clamped + vec3<f32>(0.055)) / 1.055, vec3<f32>(0.0)), vec3<f32>(2.4));
    let lo = clamped / 12.92;
    return select(hi, lo, clamped <= vec3<f32>(0.04045));
}

fn linear_to_srgb_safe(l: vec3<f32>) -> vec3<f32> {
    let clamped = clamp(l, vec3<f32>(0.0), vec3<f32>(1.0));
    let hi = 1.055 * pow(max(clamped, vec3<f32>(0.0)), vec3<f32>(1.0 / 2.4)) - vec3<f32>(0.055);
    let lo = 12.92 * clamped;
    return select(hi, lo, clamped <= vec3<f32>(0.0031308));
}

fn blend_over(src: vec4<f32>, dst: vec4<f32>) -> vec4<f32> {
    return src + dst * (1.0 - src.a);
}

fn directional_wipe_mask(uv: vec2<f32>, t: f32, angle_rad: f32, softness: f32) -> f32 {
    let n = vec2<f32>(cos(angle_rad), sin(angle_rad));
    let span = abs(n.x) + abs(n.y);
    let proj = 0.5 + dot(uv - vec2<f32>(0.5), n) / max(span, 1e-6);
    if softness <= 0.0 {
        return select(0.0, 1.0, proj <= t);
    }
    let edge = mix(-0.5 * softness, 1.0 + 0.5 * softness, t);
    return 1.0 - smoothstep(edge - 0.5 * softness, edge + 0.5 * softness, proj);
}
