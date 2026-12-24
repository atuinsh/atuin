// fx/sdf.wgsl: signed distances in px (negative inside) and their coverage.

fn sd_round_box(p: vec2f, half: vec2f, r: f32) -> f32 {
    let q = abs(p) - half + r;
    return length(max(q, vec2f(0.0))) + min(max(q.x, q.y), 0.0) - r;
}

// Coverage of a 1 px anti-aliased edge.
fn fill(d: f32) -> f32 {
    return clamp(0.5 - d, 0.0, 1.0);
}
