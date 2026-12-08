// Phase 6: single batched instanced pass for every Multiview HUD quad and glyph.

struct HudUniforms {
    // [target_w, target_h, atlas_w, atlas_h]
    dimensions: vec4<f32>,
}

@group(0) @binding(0) var<uniform> u: HudUniforms;

struct HudInstance {
    @location(0) rect: vec4<f32>,
    @location(1) color: vec4<f32>,
    @location(2) glyph: vec4<f32>,
    @location(3) reserved: vec4<f32>,
}

struct HudOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) color: vec4<f32>,
    @location(1) atlas_uv: vec2<f32>,
    @location(2) @interpolate(flat) solid: u32,
}

@vertex
fn vs_hud(@builtin(vertex_index) index: u32, inst: HudInstance) -> HudOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(0.0, 1.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
    );
    let c = corners[index];
    let px = mix(inst.rect.xy, inst.rect.zw, c);
    let target_size = max(u.dimensions.xy, vec2<f32>(1.0));
    var out: HudOut;
    out.pos = vec4<f32>(2.0 * px.x / target_size.x - 1.0, 1.0 - 2.0 * px.y / target_size.y, 0.0, 1.0);
    out.color = inst.color;
    out.atlas_uv = mix(inst.glyph.xy, inst.glyph.zw, c) / max(u.dimensions.zw, vec2<f32>(1.0));
    out.solid = select(0u, 1u, inst.glyph.z <= inst.glyph.x);
    return out;
}

@fragment
fn fs_hud(in: HudOut) -> @location(0) vec4<f32> {
    let coverage = textureSampleLevel(tex0, samp_nearest, in.atlas_uv, 0.0).r;
    return in.color * select(coverage, 1.0, in.solid != 0u);
}
