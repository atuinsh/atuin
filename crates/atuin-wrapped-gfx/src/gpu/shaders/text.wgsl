// text.wgsl: glyphs from the single-channel SDF atlas; premultiplied output.

@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;

// Texels of distance across the 0..1 range around the 0.5 edge (`atlas::SPREAD`).
const SPREAD: f32 = 8.0;

// `spec::Glyph`, field for field.
struct Glyph {
    @location(0) dst: vec4f,
    @location(1) uv: vec4f,
    @location(2) color: vec4f,
    @location(3) style: vec4f,
    @location(4) shimmer: vec4f,
}

struct GlyphOut {
    @builtin(position) pos: vec4f,
    @location(0) uv: vec2f,
    @location(1) @interpolate(flat) color: vec4f,
    @location(2) @interpolate(flat) style: vec4f,
    @location(3) @interpolate(flat) shimmer: vec4f,
    @location(4) @interpolate(flat) layer: u32,
}

@vertex
fn vs_glyph(
    @builtin(vertex_index) vi: u32,
    @builtin(instance_index) ii: u32,
    glyph: Glyph,
) -> GlyphOut {
    let corner = quad_corner(vi) * 0.5 + 0.5;
    var at = mix(glyph.dst.xy, glyph.dst.zw, corner);
    // Its slant: px right per px up, about the quad's middle.
    at.x += glyph.shimmer.w * (0.5 * (glyph.dst.y + glyph.dst.w) - at.y);
    var out: GlyphOut;
    out.pos = to_clip(at);
    out.uv = mix(glyph.uv.xy, glyph.uv.zw, corner);
    out.color = glyph.color;
    out.style = glyph.style;
    out.shimmer = glyph.shimmer;
    out.layer = layer_of(ii, globals.counts.y);
    return out;
}

// Coverage of the atlas sample `s`: its distance in px, grown by the embolden px, ramped over
// the edge's px.
fn coverage(s: f32, style: vec4f) -> f32 {
    let d = (s - 0.5) * 2.0 * SPREAD * style.x + style.y;
    return clamp(d / max(style.z, 1e-3) + 0.5, 0.0, 1.0);
}

@fragment
fn fs_glyph(in: GlyphOut) -> @location(0) vec4f {
    let p = in.pos.xy;
    let s = textureSampleLevel(atlas, atlas_sampler, in.uv, 0.0).r;
    let opacity = clamp(in.color.a, 0.0, 1.0) * layer_weight(in.layer, p);
    let a = coverage(s, in.style) * opacity;
    if a <= 0.0 {
        discard;
    }
    let rgb = mark_rgb(in.layer, p, in.color.rgb, in.shimmer, in.style.w);
    return vec4f(rgb * a, a);
}
