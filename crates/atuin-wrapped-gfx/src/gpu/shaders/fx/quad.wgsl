// fx/quad.wgsl: instanced quads in px.

// The corners of -1..1 for a 4-vertex triangle strip: (-1,-1) (1,-1) (-1,1) (1,1).
fn quad_corner(vi: u32) -> vec2f {
    let x = f32((0x2Au >> vi) & 1u);
    let y = f32((0x1Cu >> vi) & 1u);
    return vec2f(x, y) * 2.0 - 1.0;
}

fn to_clip(px: vec2f) -> vec4f {
    let ndc = px / globals.size_time.xy * 2.0 - 1.0;
    return vec4f(ndc.x, -ndc.y, 0.0, 1.0);
}
