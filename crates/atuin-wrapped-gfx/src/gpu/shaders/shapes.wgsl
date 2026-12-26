// shapes.wgsl: one instanced quad per flat shape, a pixel past its edge for the antialiasing.
// Premultiplied output.

const SHAPE_ROUND_BOX: u32 = 0u;
const SHAPE_FRAME: u32 = 1u;

// `spec::Shape`, field for field.
struct Shape {
    @location(0) rect: vec4f,
    @location(1) params: vec4f,
    @location(2) color: vec4f,
    @location(3) shimmer: vec4f,
}

struct ShapeOut {
    @builtin(position) pos: vec4f,
    // px from the shape's centre
    @location(0) local: vec2f,
    // half w, h
    @location(1) @interpolate(flat) half: vec2f,
    @location(2) @interpolate(flat) params: vec4f,
    @location(3) @interpolate(flat) color: vec4f,
    @location(4) @interpolate(flat) shimmer: vec4f,
    @location(5) @interpolate(flat) layer: u32,
}

@vertex
fn vs_shape(@builtin(vertex_index) vi: u32, @builtin(instance_index) ii: u32, shape: Shape)
    -> ShapeOut {
    let local = quad_corner(vi) * (shape.rect.zw + shape.params.z * 0.5 + 1.0);
    var out: ShapeOut;
    out.pos = to_clip(shape.rect.xy + local);
    out.local = local;
    out.half = shape.rect.zw;
    out.params = shape.params;
    out.color = shape.color;
    out.shimmer = shape.shimmer;
    out.layer = layer_of(ii, globals.counts.x);
    return out;
}

fn shape_distance(in: ShapeOut) -> f32 {
    switch u32(in.params.x) {
        case SHAPE_FRAME: {
            return abs(sd_round_box(in.local, in.half, in.params.y)) - max(in.params.z, 1.0) * 0.5;
        }
        // SHAPE_ROUND_BOX, and a kind this build doesn't know
        default: { return sd_round_box(in.local, in.half, in.params.y); }
    }
}

@fragment
fn fs_shape(in: ShapeOut) -> @location(0) vec4f {
    let p = in.pos.xy;
    let a = fill(shape_distance(in)) * clamp(in.color.a, 0.0, 1.0) * layer_weight(in.layer, p);
    if a <= 0.0 {
        discard;
    }
    let rgb = mark_rgb(in.layer, p, in.color.rgb, in.shimmer, in.params.w);
    return vec4f(rgb * a, a);
}
