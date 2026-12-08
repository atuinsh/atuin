// fx/globals.wgsl: the frame's uniforms (the fields equal `spec::Globals`), Taylor's floods and
// leaves as weights per pixel, and her shimmer.

struct Globals {
    size_time: vec4f,
    cell: vec4f,
    stage: vec4f,
    transition: vec4f,
    floods: array<vec4f, 2>,
    flood_background: array<vec4f, 2>,
    flood_foreground: array<vec4f, 2>,
    counts: vec4u,
    clear: array<vec4f, 4>,
}

@group(0) @binding(0) var<uniform> globals: Globals;

const TRANSITION_NONE: u32 = 0u;
const TRANSITION_DISSOLVE: u32 = 1u;
const TRANSITION_SWEEP: u32 = 2u;
const TRANSITION_ENGULF: u32 = 3u;

const LAYER_CURRENT: u32 = 0u;
const LAYER_LEAVING: u32 = 1u;

// Taylor's shimmer: `Timing::default().shimmer_flow_ms`, after which its colours repeat.
const SHIMMER_FLOW_S: f32 = 6.0;
// The shimmer's ends in HSL (degrees, 0..1, 0..1): `Palette::default().heading`, her emphasis
// `#ff6ec7` and value `#5ef2c5`.
const SHIMMER_FROM_H: f32 = 323.1724138;
const SHIMMER_FROM_S: f32 = 1.0;
const SHIMMER_FROM_L: f32 = 0.7156863;
const SHIMMER_TO_H: f32 = 161.7567568;
const SHIMMER_TO_S: f32 = 0.8505747;
const SHIMMER_TO_L: f32 = 0.6588235;

// How much of layer `layer` is flooded at `x`: her front with a smooth feather.
fn flooded(layer: u32, x: f32) -> f32 {
    let flood = globals.floods[layer];
    let half = max(flood.y, 1.0) * 0.5;
    return flood.z * (1.0 - smoothstep(flood.x - half, flood.x + half, x));
}

// Layer `layer`'s background at `x`: the stage, and the flood behind its front.
fn layer_background(layer: u32, x: f32) -> vec3f {
    let flood = globals.flood_background[layer].rgb;
    return mix_oklab(globals.stage.rgb, flood, flooded(layer, x));
}

// How far the engulf's box has to grow from the centre to reach `p`, in px from the centre to
// the box's left or right side: the box keeps the screen's proportions (W/player/effects.rs
// `Spread`).
fn engulf_spread(p: vec2f) -> f32 {
    let size = max(globals.size_time.xy, vec2f(1.0));
    let off = abs(p - size * 0.5);
    return max(off.x, off.y * size.x / size.y);
}

// How much of the leaving layer's background still shows at `p`.
fn leaving_background(p: vec2f) -> f32 {
    let progress = globals.transition.y;
    switch u32(globals.transition.x) {
        // Her leave: the background fades to the stage.
        case TRANSITION_DISSOLVE: { return 1.0 - progress; }
        case TRANSITION_SWEEP: { return sweep_leaving(p.x); }
        case TRANSITION_ENGULF: {
            // The box's clean edge, feathered inside it; it runs on a feather past the edges,
            // so the flood covers the screen at the end and takes nothing at the start.
            let feather = max(globals.floods[LAYER_LEAVING].y, 1.0);
            let front = progress * (globals.size_time.x * 0.5 + feather);
            return smoothstep(front - feather, front, engulf_spread(p));
        }
        default: { return 0.0; }
    }
}

// Taylor's scene sweep (W/player/effects.rs:123-137): a soft edge from the left takes the old
// screen to the stage.
fn sweep_leaving(x: f32) -> f32 {
    let edge = max(globals.transition.z, 1.0);
    let front = globals.transition.y * (globals.size_time.x + edge);
    return smoothstep(front - edge, front, x);
}

// How much of a mark of `layer` shows at `p` during the frame's leave. A dissolve fades each
// mark on the CPU, so it weighs nothing here.
fn layer_weight(layer: u32, p: vec2f) -> f32 {
    switch u32(globals.transition.x) {
        case TRANSITION_SWEEP: {
            let leaving = sweep_leaving(p.x);
            return select(1.0 - leaving, leaving, layer == LAYER_LEAVING);
        }
        case TRANSITION_ENGULF: {
            if layer == LAYER_CURRENT {
                return 1.0 - leaving_background(p);
            }
            // Her engulf (W/player/effects.rs `engulf`): text fades into the flood behind the
            // box's edge, and near the screen's edges over what is left to them, so only the
            // flood is left at the end.
            let half_width = globals.size_time.x * 0.5;
            let spread = engulf_spread(p);
            let feather = max(globals.floods[LAYER_LEAVING].y, 1.0);
            let front = globals.transition.y * (half_width + feather);
            let band = max(min(globals.transition.w, half_width - spread), 1.0);
            return 1.0 - clamp((front - spread) / band, 0.0, 1.0);
        }
        default: { return 1.0; }
    }
}

// Taylor's heading colour at `along` its run, `elapsed` s into its shimmer
// (W/player/effects.rs:233-282): the HSL blend from emphasis to value, mirrored back to emphasis
// across a second run off the screen, both runs flowing right through the run every flow.
fn shimmer(along: f32, elapsed: f32) -> vec3f {
    let flowed = along - 2.0 * fract(elapsed / SHIMMER_FLOW_S);
    let mirrored = flowed - 2.0 * floor(flowed / 2.0);
    let at = 1.0 - abs(1.0 - mirrored);
    let hue = mix(SHIMMER_FROM_H, SHIMMER_TO_H, at);
    let s = mix(SHIMMER_FROM_S, SHIMMER_TO_S, at);
    let l = mix(SHIMMER_FROM_L, SHIMMER_TO_L, at);
    return srgb_to_linear(hsl_to_srgb(hue, s, l));
}

// A mark's colour at `p`: its own or her shimmer across its run, then the flood's foreground
// where the flood has passed, unless it keeps its colour.
fn mark_rgb(layer: u32, p: vec2f, rgb: vec3f, run: vec4f, keeps: f32) -> vec3f {
    var col = rgb;
    if run.y > 0.0 {
        col = shimmer(clamp((p.x - run.x) / run.y, 0.0, 1.0), run.z);
    }
    if keeps > 0.0 || globals.floods[layer].z <= 0.0 {
        return col;
    }
    return mix_oklab(col, globals.flood_foreground[layer].rgb, flooded(layer, p.x));
}

// Which layer instance `index` of a buffer whose first `current` instances are the current one's.
fn layer_of(index: u32, current: u32) -> u32 {
    return select(LAYER_LEAVING, LAYER_CURRENT, index < current);
}
