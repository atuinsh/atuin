// collage.wgsl: an archetype card's paper cut-outs, one instanced quad each (design 15). A piece
// is its photo in duotone, or a 45-degree halftone, between its ink and its paper; cut along the
// SDF of its cut line with a torn edge and a lighter fibre rim; a faint static paper grain; a
// small soft shadow beneath. Nothing draws inside its layer's clear rects. Premultiplied output.

@group(1) @binding(0) var atlas: texture_2d<f32>;
@group(1) @binding(1) var atlas_sampler: sampler;
@group(1) @binding(2) var photos: texture_2d_array<f32>;

// Atlas texels across the 0..1 range around the 0.5 edge (`atlas::SPREAD`).
const SPREAD: f32 = 8.0;
// Atlas texels per image px of a cut line (`atlas::CUT_TEXELS_PER_PX`).
const CUT_TEXELS_PER_PX: f32 = 0.5;
// The photo array's side (`assets::PHOTO_SIDE`).
const PHOTO_SIDE: f32 = 512.0;

const MASK_CUT: u32 = 0u;
const MASK_LUMA: u32 = 1u;

// The light comes from the top left: the shadow falls this many px right and down.
const SHADOW_DROP: vec2f = vec2f(3.0, 5.0);
// Its soft edge, in px either side of the cut line.
const SHADOW_SOFT: f32 = 5.0;
// Px of quad past the image on every side, for the shadow and the tear.
const MARGIN_PX: f32 = 14.0;
// The tear's ripples, in paper px: a coarse wander and a fine ragged edge.
const TEAR_COARSE_PX: f32 = 11.0;
const TEAR_FINE_PX: f32 = 2.2;
// The paper's grain: its size in paper px and its strength, kept faint.
const GRAIN_PX: f32 = 1.7;
const GRAIN: f32 = 0.045;
// How far the fibre rim goes from the paper towards white.
const FIBRE_LIGHT: f32 = 0.6;
// The luminance key: tones darker than this are ink, over this ramp.
const LUMA_KEY: f32 = 0.55;
const LUMA_RAMP: f32 = 0.12;

// `spec::Piece`, field for field.
struct Piece {
    @location(0) place: vec4f,
    @location(1) image: vec4f,
    @location(2) cut_uv: vec4f,
    @location(3) cut_box: vec4f,
    @location(4) ink: vec4f,
    @location(5) paper: vec4f,
    @location(6) style: vec4f,
    @location(7) screen: vec4f,
}

struct PieceOut {
    @builtin(position) pos: vec4f,
    // image px
    @location(0) local: vec2f,
    @location(1) @interpolate(flat) place: vec4f,
    @location(2) @interpolate(flat) image: vec4f,
    @location(3) @interpolate(flat) cut_uv: vec4f,
    @location(4) @interpolate(flat) cut_box: vec4f,
    @location(5) @interpolate(flat) ink: vec4f,
    @location(6) @interpolate(flat) paper: vec4f,
    @location(7) @interpolate(flat) style: vec4f,
    @location(8) @interpolate(flat) screen: vec4f,
    @location(9) @interpolate(flat) layer: u32,
}

// `v` turned `a` radians clockwise on the y-down screen.
fn turn(v: vec2f, a: f32) -> vec2f {
    let c = cos(a);
    let s = sin(a);
    return vec2f(c * v.x - s * v.y, s * v.x + c * v.y);
}

@vertex
fn vs_piece(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32, piece: Piece)
    -> PieceOut {
    let scale = max(piece.place.w, 1e-3);
    let half = piece.image.xy * 0.5;
    let local = half + quad_corner(vi) * (half + MARGIN_PX / scale);
    var out: PieceOut;
    out.pos = to_clip(piece.place.xy + turn((local - half) * scale, piece.place.z));
    out.local = local;
    out.place = vec4f(piece.place.xyz, scale);
    out.image = piece.image;
    out.cut_uv = piece.cut_uv;
    out.cut_box = piece.cut_box;
    out.ink = piece.ink;
    out.paper = piece.paper;
    out.style = piece.style;
    out.screen = piece.screen;
    out.layer = layer_of(ii, globals.counts.z);
    return out;
}

fn hash(p: vec2f) -> f32 {
    var p3 = fract(vec3f(p.xyx) * 0.1031);
    p3 += dot(p3, p3.yzx + 33.33);
    return fract((p3.x + p3.y) * p3.z);
}

// Smooth noise in 0..1 with features about one unit across.
fn value_noise(p: vec2f) -> f32 {
    let i = floor(p);
    let f = fract(p);
    let u = f * f * (3.0 - 2.0 * f);
    let a = hash(i);
    let b = hash(i + vec2f(1.0, 0.0));
    let c = hash(i + vec2f(0.0, 1.0));
    let d = hash(i + vec2f(1.0, 1.0));
    return mix(mix(a, b, u.x), mix(c, d, u.x), u.y);
}

// Whether `p` is in one of `layer`'s clear rects, where her text stays on pure flood.
fn is_clear(layer: u32, p: vec2f) -> bool {
    for (var i = 0u; i < 2u; i++) {
        let r = globals.clear[layer * 2u + i];
        if p.x >= r.x && p.x <= r.z && p.y >= r.y && p.y <= r.w {
            return true;
        }
    }
    return false;
}

// The photo's tone at image px `q`, 0 ink to 1 paper, after contrast and brightness. Plain
// paper shades towards its bottom by its contrast, for a halftone gradient.
fn tone(in: PieceOut, q: vec2f) -> f32 {
    if in.image.z < 0.0 {
        let down = clamp(q.y / max(in.image.y, 1.0), 0.0, 1.0);
        return clamp(1.0 + in.screen.y - in.paper.w * down, 0.0, 1.0);
    }
    let at = clamp(q, vec2f(0.5), in.image.xy - 0.5) / PHOTO_SIDE;
    let v = textureSampleLevel(photos, atlas_sampler, at, i32(in.image.z + 0.5), 0.0).r;
    return clamp((v - 0.5) * in.paper.w + 0.5 + in.screen.y, 0.0, 1.0);
}

// Px from the cut line at image px `q`, negative inside; past its entry, as far as the SDF goes.
fn cut_distance(in: PieceOut, q: vec2f) -> f32 {
    let far = SPREAD / CUT_TEXELS_PER_PX * in.place.w;
    let at = (q - in.cut_box.xy) / max(in.cut_box.zw - in.cut_box.xy, vec2f(1e-3));
    if any(at < vec2f(0.0)) || any(at > vec2f(1.0)) {
        return far;
    }
    let texel = 0.5 / vec2f(textureDimensions(atlas));
    let uv = clamp(mix(in.cut_uv.xy, in.cut_uv.zw, at), in.cut_uv.xy + texel, in.cut_uv.zw - texel);
    let s = textureSampleLevel(atlas, atlas_sampler, uv, 0.0).r;
    return (0.5 - s) * 2.0 * far;
}

// The luminance key's edge as a distance: negative where the photo is ink.
fn luma_distance(in: PieceOut, q: vec2f) -> f32 {
    if any(q < vec2f(0.0)) || any(q > in.image.xy) {
        return 1.0e3;
    }
    return (tone(in, q) - LUMA_KEY) / LUMA_RAMP;
}

fn mask_distance(in: PieceOut, q: vec2f) -> f32 {
    if u32(in.image.w) == MASK_LUMA {
        return luma_distance(in, q);
    }
    return cut_distance(in, q);
}

// The tone as colour: a duotone from ink to paper, and its 45-degree dot screen in paper px.
fn screened(in: PieceOut, t: f32, paper_px: vec2f) -> vec3f {
    let duotone = mix_oklab(in.ink.rgb, in.paper.rgb, t);
    let period = in.screen.x;
    if in.ink.w <= 0.0 || period <= 0.0 {
        return duotone;
    }
    let r = vec2f(paper_px.x + paper_px.y, paper_px.y - paper_px.x) * 0.70710678;
    let cell = (fract(r / period) - 0.5) * period;
    // a dot's area is the share of ink, a little over so solid ink closes the screen
    let radius = sqrt((1.0 - t) / 3.14159265) * period * 1.08;
    let ink = clamp(radius - length(cell) + 0.5, 0.0, 1.0);
    return mix(duotone, mix_oklab(in.paper.rgb, in.ink.rgb, ink), in.ink.w);
}

@fragment
fn fs_piece(in: PieceOut) -> @location(0) vec4f {
    let p = in.pos.xy;
    if is_clear(in.layer, p) {
        discard;
    }
    let scale = in.place.w;
    let q = in.local;
    let seed = vec2f(fract(in.style.x * 0.618034), fract(in.style.x * 0.754878)) * 977.0;
    let paper_px = q * scale + seed;
    var d = mask_distance(in, q);
    if u32(in.image.w) == MASK_CUT {
        let coarse = value_noise(paper_px / TEAR_COARSE_PX) - 0.5;
        let fine = value_noise(paper_px / TEAR_FINE_PX) - 0.5;
        d += in.style.y * (1.5 * coarse + 0.5 * fine);
    }
    let cover = clamp(0.5 - d, 0.0, 1.0);
    let drop = turn(SHADOW_DROP, -in.place.z) / scale;
    let soft = min(SHADOW_SOFT, 0.45 * SPREAD / CUT_TEXELS_PER_PX * scale);
    let shade = (1.0 - smoothstep(-soft, soft, mask_distance(in, q - drop))) * in.style.z;
    let opacity = clamp(in.style.w, 0.0, 1.0) * layer_weight(in.layer, p);
    let a = cover * opacity;
    let shadow = shade * opacity * (1.0 - cover);
    if a + shadow <= 0.0 {
        discard;
    }
    var rgb = screened(in, tone(in, q), paper_px);
    if in.screen.z > 0.0 {
        let rim_px = in.screen.z * (0.4 + 1.2 * value_noise(paper_px / 1.4));
        let rim = 1.0 - smoothstep(rim_px - 0.6, rim_px + 0.6, -d);
        rgb = mix(rgb, mix(in.paper.rgb, vec3f(1.0), FIBRE_LIGHT), rim);
    }
    rgb *= 1.0 + GRAIN * (value_noise(paper_px / GRAIN_PX) - 0.5) * 2.0;
    return vec4f(rgb * a, a + shadow);
}
