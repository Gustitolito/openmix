// Phase 2: unpack producer planes / procedural sources, Y'CbCr -> R'G'B',
// chroma key + spill, luma key, 3-way grade, -> linear premultiplied RGBA.

struct GradeKeyUniforms {
    key_color_sim: vec4<f32>,
    chroma_edge: vec4<f32>,
    luma_params: vec4<f32>,
    lift: vec4<f32>,
    gamma: vec4<f32>,
    gain: vec4<f32>,
    adjust: vec4<f32>,
    flags: vec4<u32>,
}

struct NormalizeUniforms {
    grade: GradeKeyUniforms,
    // [source_mode, matrix_id, range_limited, alpha_mode]
    mode: vec4<u32>,
    // [chroma_centered, pattern_kind, pattern_animated, 0]
    mode2: vec4<u32>,
    color: vec4<f32>,
    // [clock_seconds, source_width, source_height, 0]
    params: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: NormalizeUniforms;

const MODE_RGBA: u32 = 0u;
const MODE_NV12: u32 = 1u;
const MODE_I420: u32 = 2u;
const MODE_UYVY: u32 = 3u;
const MODE_YUY2: u32 = 4u;
const MODE_COLOR: u32 = 5u;
const MODE_PATTERN: u32 = 6u;
const MODE_LINEAR_PREMUL: u32 = 7u;

// matrix_id: 0u = Bt709, 1u = Bt601, 2u = Bt2020
fn color_matrix_kr_kb(matrix_id: u32) -> vec2<f32> {
    if matrix_id == 1u {
        return vec2<f32>(0.2990, 0.1140);
    }
    if matrix_id == 2u {
        return vec2<f32>(0.2627, 0.0593);
    }
    return vec2<f32>(0.2126, 0.0722);
}

fn ycbcr_to_nonlinear_rgb(code: vec3<f32>, matrix_id: u32, is_limited: bool) -> vec3<f32> {
    let kr_kb = color_matrix_kr_kb(matrix_id);
    let kg = 1.0 - kr_kb.x - kr_kb.y;
    let y = select(code.x, (255.0 * code.x - 16.0) / 219.0, is_limited);
    let cb_cr = (255.0 * code.yz - vec2<f32>(128.0)) / select(255.0, 224.0, is_limited);
    let r_unclamped = y + 2.0 * (1.0 - kr_kb.x) * cb_cr.y;
    let b_unclamped = y + 2.0 * (1.0 - kr_kb.y) * cb_cr.x;
    let g_unclamped = (y - kr_kb.x * r_unclamped - kr_kb.y * b_unclamped) / kg;
    return clamp(vec3<f32>(r_unclamped, g_unclamped, b_unclamped), vec3<f32>(0.0), vec3<f32>(1.0));
}

// Packed 4:2:2 macro-pixel reconstruction (UYVY: r=Cb g=Y0 b=Cr a=Y1; YUY2: r=Y0 g=Cb b=Y1 a=Cr).
fn unpack_422_ycbcr(xy: vec2<i32>, is_uyvy: bool, centered_chroma: bool) -> vec3<f32> {
    let macro_w = i32(textureDimensions(tex0).x);
    let pair = textureLoad(tex0, vec2<i32>(xy.x / 2, xy.y), 0);
    let is_odd = (xy.x & 1) != 0;
    let y_uyvy = select(pair.g, pair.a, is_odd);
    let y_yuy2 = select(pair.r, pair.b, is_odd);
    let y_raw = select(y_yuy2, y_uyvy, is_uyvy);

    let chroma_pos = (f32(xy.x) - select(0.0, 0.5, centered_chroma)) * 0.5;
    let i0 = i32(floor(chroma_pos));
    let frac = fract(chroma_pos);
    let p0 = textureLoad(tex0, vec2<i32>(clamp(i0, 0, macro_w - 1), xy.y), 0);
    let p1 = textureLoad(tex0, vec2<i32>(clamp(i0 + 1, 0, macro_w - 1), xy.y), 0);
    let uv0 = select(p0.ga, p0.rb, is_uyvy);
    let uv1 = select(p1.ga, p1.rb, is_uyvy);
    let uv_raw = mix(uv0, uv1, frac);
    return vec3<f32>(y_raw, uv_raw.x, uv_raw.y);
}

// Normalized 4:2:0 chroma UV for integer luma pixel `xy`.
fn chroma_uv_420(xy: vec2<i32>, centered: bool, chroma_dims: vec2<f32>) -> vec2<f32> {
    let x = f32(xy.x);
    let y = f32(xy.y);
    let cx = select(x * 0.5, (x - 0.5) * 0.5, centered);
    let cy = (y - 0.5) * 0.5;
    return (vec2<f32>(cx, cy) + vec2<f32>(0.5)) / chroma_dims;
}

fn rgb_to_cbcr(c: vec3<f32>, y: f32) -> vec2<f32> {
    return vec2<f32>(
        (c.b - y) / (2.0 * (1.0 - LUMA_709.b)),
        (c.r - y) / (2.0 * (1.0 - LUMA_709.r)),
    );
}

fn ycbcr_rebuild_709(y: f32, cbcr: vec2<f32>) -> vec3<f32> {
    let b = y + 2.0 * (1.0 - LUMA_709.b) * cbcr.x;
    let r = y + 2.0 * (1.0 - LUMA_709.r) * cbcr.y;
    let g = (y - LUMA_709.r * r - LUMA_709.b * b) / LUMA_709.g;
    return vec3<f32>(r, g, b);
}

fn evaluate_key_and_grade(straight_srgb: vec3<f32>, in_alpha: f32) -> vec4<f32> {
    let g = u.grade;
    let y0 = dot(LUMA_709, straight_srgb);
    var rgb = straight_srgb;
    var alpha = clamp(in_alpha, 0.0, 1.0);

    // 1. Chroma key & luma-preserving spill suppression.
    if g.flags.x != 0u {
        let uv = rgb_to_cbcr(straight_srgb, y0);
        let key_y = dot(LUMA_709, g.key_color_sim.rgb);
        let key_uv = rgb_to_cbcr(g.key_color_sim.rgb, key_y);
        let dist = length(uv - key_uv);
        let sim = g.key_color_sim.w;
        let smooth_w = g.chroma_edge.x;
        var mask = select(0.0, 1.0, dist > sim);
        if smooth_w > 0.0 {
            mask = smoothstep(sim, sim + smooth_w, dist);
        }
        let key_axis = key_uv / max(length(key_uv), 1e-6);
        let spill_proj = max(dot(uv, key_axis), 0.0);
        let despill_uv = uv - key_axis * spill_proj * g.chroma_edge.y * (1.0 - mask);
        rgb = clamp(ycbcr_rebuild_709(y0, despill_uv), vec3<f32>(0.0), vec3<f32>(1.0));
        alpha = alpha * clamp(mask * g.chroma_edge.z, 0.0, 1.0);
    }

    // 2. Luma key against the unmodified source luminance.
    if g.flags.y != 0u {
        let dist_outside = max(g.luma_params.x - y0, y0 - g.luma_params.y);
        var luma_mask = select(0.0, 1.0, dist_outside > 0.0);
        if g.luma_params.z > 0.0 {
            luma_mask = smoothstep(0.0, g.luma_params.z, dist_outside);
        }
        alpha = alpha * select(luma_mask, 1.0 - luma_mask, g.flags.z != 0u);
    }

    // 3. Lift / gamma / gain, contrast / brightness, luma-preserving saturation & hue.
    if g.flags.w != 0u {
        let lifted = clamp(
            (rgb + g.lift.rgb + vec3<f32>(g.lift.w)) * (g.gain.rgb * g.gain.w),
            vec3<f32>(0.0),
            vec3<f32>(1.0),
        );
        let inv_gamma = vec3<f32>(1.0) / max(g.gamma.rgb * g.gamma.w, vec3<f32>(0.05));
        var graded = pow(max(lifted, vec3<f32>(0.0)), inv_gamma);
        graded = (graded - vec3<f32>(0.5)) * g.adjust.y + vec3<f32>(0.5 + g.adjust.x);
        let y_cc = dot(LUMA_709, graded);
        let uv_cc = rgb_to_cbcr(graded, y_cc) * g.adjust.z;
        let cos_h = cos(g.adjust.w);
        let sin_h = sin(g.adjust.w);
        let uv_rot = vec2<f32>(cos_h * uv_cc.x - sin_h * uv_cc.y, sin_h * uv_cc.x + cos_h * uv_cc.y);
        rgb = clamp(ycbcr_rebuild_709(y_cc, uv_rot), vec3<f32>(0.0), vec3<f32>(1.0));
    }

    let lin = srgb_to_linear_safe(rgb);
    return vec4<f32>(lin * alpha, alpha);
}

fn bar_color(index: i32) -> vec3<f32> {
    // 75% bars: white, yellow, cyan, green, magenta, red, blue, black.
    let l = 191.0 / 255.0;
    switch index {
        case 0: { return vec3<f32>(l, l, l); }
        case 1: { return vec3<f32>(l, l, 0.0); }
        case 2: { return vec3<f32>(0.0, l, l); }
        case 3: { return vec3<f32>(0.0, l, 0.0); }
        case 4: { return vec3<f32>(l, 0.0, l); }
        case 5: { return vec3<f32>(l, 0.0, 0.0); }
        case 6: { return vec3<f32>(0.0, 0.0, l); }
        default: { return vec3<f32>(0.0); }
    }
}

fn test_pattern(xy: vec2<i32>) -> vec3<f32> {
    let dims = max(u.params.yz, vec2<f32>(1.0));
    let p = (vec2<f32>(xy) + vec2<f32>(0.5)) / dims;
    let kind = u.mode2.y;
    let time = select(0.0, u.params.x, u.mode2.z != 0u);
    if kind == 0u {
        // SMPTE-style: 7 bars over the top 2/3, reverse castellation below.
        if p.y < 2.0 / 3.0 {
            return bar_color(i32(floor(p.x * 7.0)));
        }
        let i = i32(floor(p.x * 7.0));
        let rev = select(7, 6 - i, i % 2 == 0);
        return bar_color(rev);
    }
    if kind == 1u {
        return bar_color(i32(floor(p.x * 8.0)));
    }
    if kind == 2u {
        let cell = vec2<i32>(floor(p * vec2<f32>(16.0, 9.0)));
        let on = ((cell.x + cell.y) & 1) == 0;
        return select(vec3<f32>(0.1), vec3<f32>(0.9), on);
    }
    if kind == 3u {
        let pos = fract(time * 0.5);
        let d = abs(p.x - pos);
        let bar = 1.0 - smoothstep(0.01, 0.03, d);
        return mix(vec3<f32>(0.25), vec3<f32>(1.0), bar);
    }
    let line = vec2<f32>(dims) / vec2<f32>(16.0, 9.0);
    let m = vec2<f32>(xy) - floor(vec2<f32>(xy) / line) * line;
    let on_line = any(m < vec2<f32>(1.0));
    return select(vec3<f32>(0.0), vec3<f32>(1.0), on_line);
}

@fragment
fn fs_normalize(in: FsIn) -> @location(0) vec4<f32> {
    let xy = vec2<i32>(floor(in.pos.xy));
    let mode = u.mode.x;
    let limited = u.mode.z != 0u;
    let centered = u.mode2.x != 0u;

    if mode == MODE_RGBA {
        let texel = textureLoad(tex0, xy, 0);
        var rgb = texel.rgb;
        var a = texel.a;
        if u.mode.w == 0u {
            a = 1.0;
        } else if u.mode.w == 1u {
            if a <= 0.0 {
                return vec4<f32>(0.0);
            }
        } else {
            if a <= 1e-5 {
                return vec4<f32>(0.0);
            }
            rgb = clamp(rgb / a, vec3<f32>(0.0), vec3<f32>(1.0));
        }
        return evaluate_key_and_grade(rgb, a);
    }
    if mode == MODE_NV12 || mode == MODE_I420 {
        let y_raw = textureLoad(tex0, xy, 0).r;
        let cdims = vec2<f32>(textureDimensions(tex1));
        let cuv = chroma_uv_420(xy, centered, cdims);
        var cbcr = textureSampleLevel(tex1, samp_linear, cuv, 0.0).rg;
        if mode == MODE_I420 {
            cbcr = vec2<f32>(cbcr.x, textureSampleLevel(tex2, samp_linear, cuv, 0.0).r);
        }
        let rgb = ycbcr_to_nonlinear_rgb(vec3<f32>(y_raw, cbcr), u.mode.y, limited);
        return evaluate_key_and_grade(rgb, 1.0);
    }
    if mode == MODE_UYVY || mode == MODE_YUY2 {
        let code = unpack_422_ycbcr(xy, mode == MODE_UYVY, centered);
        let rgb = ycbcr_to_nonlinear_rgb(code, u.mode.y, limited);
        return evaluate_key_and_grade(rgb, 1.0);
    }
    if mode == MODE_COLOR {
        if u.color.a <= 0.0 {
            return vec4<f32>(0.0);
        }
        return evaluate_key_and_grade(u.color.rgb, u.color.a);
    }
    if mode == MODE_PATTERN {
        return evaluate_key_and_grade(test_pattern(xy), 1.0);
    }
    // MODE_LINEAR_PREMUL: re-entry of an already composed linear premultiplied canvas.
    let texel = textureLoad(tex0, xy, 0);
    if texel.a <= 1e-5 {
        return vec4<f32>(0.0);
    }
    let straight = linear_to_srgb_safe(clamp(texel.rgb / texel.a, vec3<f32>(0.0), vec3<f32>(1.0)));
    return evaluate_key_and_grade(straight, texel.a);
}
