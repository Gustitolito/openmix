// Blit (linear canvas -> linear target), single-pass sRGB output resolve with
// Fade-To-Black, and the GPU RGBA -> NV12 readback conversion.

struct BlitUniforms {
    // [fade_to_black, box_taps, flatten_over_black, opacity]
    params: vec4<f32>,
    src_rect: vec4<f32>,
    // [kr, kb, range_limited, 0]
    matrix: vec4<f32>,
    // [src_w, src_h, dst_w, dst_h]
    size: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: BlitUniforms;

// Box-filtered sample over the destination pixel footprint (`taps x taps` bilinear taps).
fn sample_linear(uv: vec2<f32>) -> vec4<f32> {
    let c = textureSampleLevel(tex0, samp_linear, uv, 0.0);
    if u.matrix.w > 0.5 { return vec4<f32>(srgb_to_linear_safe(c.rgb), c.a); }
    return c;
}

fn sample_box(uv_in: vec2<f32>, footprint: vec2<f32>) -> vec4<f32> {
    let uv = mix(u.src_rect.xy, u.src_rect.zw, uv_in);
    let taps = i32(clamp(u.params.y, 1.0, 8.0));
    if taps <= 1 {
        return sample_linear(uv);
    }
    var acc = vec4<f32>(0.0);
    let n = f32(taps);
    for (var j = 0; j < taps; j = j + 1) {
        for (var i = 0; i < taps; i = i + 1) {
            let o = (vec2<f32>(f32(i), f32(j)) + vec2<f32>(0.5)) / n - vec2<f32>(0.5);
            acc = acc + sample_linear(uv + o * footprint);
        }
    }
    return acc / (n * n);
}

fn footprint_of(uv: vec2<f32>) -> vec2<f32> {
    let span = u.src_rect.zw - u.src_rect.xy;
    return vec2<f32>(abs(dpdx(uv).x), abs(dpdy(uv).y)) * span;
}

@fragment
fn fs_blit(in: FsIn) -> @location(0) vec4<f32> {
    let footprint = footprint_of(in.uv);
    let color = sample_box(in.uv, footprint) * u.params.w;
    return vec4<f32>(color.rgb * (1.0 - clamp(u.params.x, 0.0, 1.0)), color.a);
}

@fragment
fn fs_resolve(in: FsIn) -> @location(0) vec4<f32> {
    let footprint = footprint_of(in.uv);
    let c = sample_box(in.uv, footprint);
    // Premultiplied over opaque black == premultiplied rgb; then FTB, then encode once.
    let lin = c.rgb * (1.0 - clamp(u.params.x, 0.0, 1.0));
    return vec4<f32>(linear_to_srgb_safe(lin), 1.0);
}

fn rgb_to_ycbcr_norm(rgb: vec3<f32>) -> vec3<f32> {
    let kr = u.matrix.x;
    let kb = u.matrix.y;
    let y = kr * rgb.r + (1.0 - kr - kb) * rgb.g + kb * rgb.b;
    let cb = (rgb.b - y) / (2.0 * (1.0 - kb));
    let cr = (rgb.r - y) / (2.0 * (1.0 - kr));
    return vec3<f32>(y, cb, cr);
}

fn rgb_for_nv12(xy: vec2<i32>) -> vec3<f32> {
    let dims = vec2<i32>(textureDimensions(tex0)) - vec2<i32>(1);
    let lin = textureLoad(tex0, min(xy, dims), 0).rgb;
    return linear_to_srgb_safe(lin * (1.0 - clamp(u.params.x, 0.0, 1.0)));
}

@fragment
fn fs_nv12_luma(in: FsIn) -> @location(0) vec4<f32> {
    let xy = vec2<i32>(floor(in.pos.xy));
    let rgb = rgb_for_nv12(xy);
    let ycc = rgb_to_ycbcr_norm(rgb);
    let limited = u.matrix.z > 0.5;
    let code = select(255.0 * ycc.x, 16.0 + 219.0 * ycc.x, limited) / 255.0;
    return vec4<f32>(code, 0.0, 0.0, 1.0);
}

@fragment
fn fs_nv12_chroma(in: FsIn) -> @location(0) vec4<f32> {
    let base = 2 * vec2<i32>(floor(in.pos.xy));
    var acc = vec2<f32>(0.0);
    for (var j = 0; j < 2; j = j + 1) {
        for (var i = 0; i < 2; i = i + 1) {
            acc = acc + rgb_to_ycbcr_norm(rgb_for_nv12(base + vec2<i32>(i, j))).yz;
        }
    }
    let c = acc * 0.25;
    let limited = u.matrix.z > 0.5;
    let code = (vec2<f32>(128.0) + select(255.0, 224.0, limited) * c) / 255.0;
    return vec4<f32>(code, 0.0, 1.0);
}
