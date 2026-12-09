// Screen-space outlines of open, masked and blended surfaces (`renderer/outline_flood.rs`).
// The seed pass wrote each outlined surface's fogged outline colour (rgb) and width in
// pixels (a) plus its depth. A jump flood then gives every pixel the coordinates of the
// nearest seed pixel, and the composite draws the outline where a pixel lies within that
// seed's width, at the seed's depth. Prepended by `fullscreen.wgsl`.

const NO_SEED: u32 = 0xffffu;

struct FloodStep {
    // x: the step in pixels.
    step: vec4<u32>,
};

@group(0) @binding(0) var t_seed: texture_2d<f32>;
@group(0) @binding(1) var t_flood: texture_2d<u32>;
@group(0) @binding(2) var t_seed_depth: texture_depth_2d;
@group(0) @binding(3) var<uniform> flood_step: FloodStep;

// Seeds: pixels an outlined surface covers point at themselves.
@fragment
fn fs_flood_init(in: FullscreenOut) -> @location(0) vec4<u32> {
    let p = vec2<i32>(in.position.xy);
    if textureLoad(t_seed, p, 0).a > 0.0 {
        return vec4<u32>(vec2<u32>(p), 0u, 0u);
    }
    return vec4<u32>(NO_SEED, NO_SEED, 0u, 0u);
}

fn dist2(a: vec2<i32>, b: vec2<u32>) -> i32 {
    let d = a - vec2<i32>(b);
    return d.x * d.x + d.y * d.y;
}

// One jump-flood step: keep the nearest seed among the pixel's and its eight neighbours'
// at `step` pixels.
@fragment
fn fs_flood_step(in: FullscreenOut) -> @location(0) vec4<u32> {
    let p = vec2<i32>(in.position.xy);
    let size = vec2<i32>(textureDimensions(t_flood));
    let k = i32(flood_step.step.x);
    var best = vec2<u32>(NO_SEED);
    var best_d = 0x7fffffff;
    for (var y = -1; y <= 1; y++) {
        for (var x = -1; x <= 1; x++) {
            let q = p + vec2<i32>(x, y) * k;
            if any(q < vec2<i32>(0)) || any(q >= size) {
                continue;
            }
            let s = textureLoad(t_flood, q, 0).xy;
            if s.x == NO_SEED {
                continue;
            }
            let d = dist2(p, s);
            if d < best_d {
                best_d = d;
                best = s;
            }
        }
    }
    return vec4<u32>(best, 0u, 0u);
}

struct CompositeOut {
    @location(0) color: vec4<f32>,
    @builtin(frag_depth) depth: f32,
};

// The outline: premultiplied colour with a one-pixel soft outer edge, at the seed's depth
// (depth tested and written like an inverted hull, so nearer geometry hides it and the
// sky, fog and transparents treat it as a surface).
@fragment
fn fs_flood_composite(in: FullscreenOut) -> CompositeOut {
    let p = vec2<i32>(in.position.xy);
    let s = textureLoad(t_flood, p, 0).xy;
    if s.x == NO_SEED {
        discard;
    }
    let sp = vec2<i32>(s);
    // Inside the outlined surface itself.
    if all(sp == p) {
        discard;
    }
    let seed = textureLoad(t_seed, sp, 0);
    let d = sqrt(f32(dist2(p, s)));
    let cover = clamp(seed.a - d + 1.0, 0.0, 1.0);
    if cover <= 0.0 {
        discard;
    }
    var out: CompositeOut;
    out.color = vec4<f32>(seed.rgb * cover, cover);
    out.depth = textureLoad(t_seed_depth, sp, 0);
    return out;
}
