// bg.wgsl: the flat stage, each layer's flood behind its front, and the leaving layer's
// background as far as its leave has not taken it.

@fragment
fn fs_bg(in: FullscreenOut) -> @location(0) vec4f {
    let p = in.pos.xy;
    let current = layer_background(LAYER_CURRENT, p.x);
    if u32(globals.transition.x) == TRANSITION_NONE {
        return vec4f(current, 1.0);
    }
    let leaving = layer_background(LAYER_LEAVING, p.x);
    return vec4f(mix_oklab(current, leaving, leaving_background(p)), 1.0);
}
