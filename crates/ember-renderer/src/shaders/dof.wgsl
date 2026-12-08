// Depth of field: a scatter-as-gather disk blur of the HDR image driven by a thin-lens
// circle of confusion (CoC) computed from the scene depth.
//
// Three passes:
// 1. `fs_dof_tile`: per 16×16 tile, the largest CoC of anything in front of the focus plane
//    (the near field, which spills over whatever is behind it).
// 2. `fs_dof_dilate`: every tile takes the largest near-field CoC of the tiles that CoC can
//    reach.
// 3. `fs_dof`: every pixel gathers over its own CoC, widened to the dilated near-field CoC
//    so a blurred foreground reaches the sharp pixels around it. Gathering over the
//    pixel's own radius (instead of the frame's largest) keeps the samples dense where the
//    blur is small, so a moderately blurred object is blurred, not repeated.
//
// The gather is scatter-as-gather: a sample counts when its own CoC reaches the centre
// pixel, and it is weighted by the area it represents divided by its CoC area (a point
// blurred over a larger disk spreads its light thinner). Samples *behind* the centre are
// limited to the centre's CoC, so a sharp foreground object never gets smeared by the
// blurred background behind it. Sample radii are spread uniformly in r^(4/3) (denser near
// the centre than uniform area), so small, close contributors are resolved inside a large
// disk, and the spiral is rotated per pixel with interleaved gradient noise, which turns
// any leftover undersampling into fine noise instead of shifted copies.

const DOF_TILE: i32 = 16;
// Sample radius exponent: r = R · t^P with t uniform.
const DOF_RADIUS_POWER: f32 = 0.75;

struct DofParams {
    inv_proj: mat4x4<f32>,
    // x: CoC scale in pixels, y: focus distance, z: max radius in pixels, w: sample count.
    params: vec4<f32>,
    // x, y: size in pixels, z: tile size, w: dilation range in tiles.
    screen: vec4<f32>,
};

@group(0) @binding(0) var t_color: texture_2d<f32>;
@group(0) @binding(1) var t_depth: texture_2d<f32>;
@group(0) @binding(2) var<uniform> dof: DofParams;
// Tile pass: unused. Dilate pass: the tile CoCs. Gather: the dilated tile CoCs.
@group(0) @binding(3) var t_tiles: texture_2d<f32>;

// Distance from the camera plane of a reversed-Z depth value.
fn dof_linear_depth(px: vec2<i32>) -> f32 {
    let d = textureLoad(t_depth, px, 0).r;
    let v = dof.inv_proj * vec4<f32>(0.0, 0.0, d, 1.0);
    let w = select(v.w, 1e-8, abs(v.w) < 1e-8);
    return max(-v.z / w, 1e-4);
}

// Signed CoC radius in pixels (negative in front of the focus plane).
fn dof_coc(depth: f32) -> f32 {
    let c = dof.params.x * (depth - dof.params.y) / depth;
    return clamp(c, -dof.params.z, dof.params.z);
}

// Jimenez's interleaved gradient noise in [0, 1).
fn dof_ign(px: vec2<f32>) -> f32 {
    return fract(52.9829189 * fract(dot(px, vec2<f32>(0.06711056, 0.00583715))));
}

@fragment
fn fs_dof_tile(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(dof.screen.xy);
    let base = vec2<i32>(in.position.xy) * DOF_TILE;
    var near = 0.0;
    for (var y = 0; y < DOF_TILE; y++) {
        for (var x = 0; x < DOF_TILE; x++) {
            let p = base + vec2<i32>(x, y);
            if p.x < size.x && p.y < size.y {
                near = max(near, -dof_coc(dof_linear_depth(p)));
            }
        }
    }
    return vec4<f32>(near, 0.0, 0.0, 1.0);
}

@fragment
fn fs_dof_dilate(in: FullscreenOut) -> @location(0) vec4<f32> {
    let tiles = vec2<i32>(textureDimensions(t_tiles));
    let t = vec2<i32>(in.position.xy);
    let range = i32(dof.screen.w);
    var near = 0.0;
    for (var dy = -range; dy <= range; dy++) {
        for (var dx = -range; dx <= range; dx++) {
            let q = t + vec2<i32>(dx, dy);
            if any(q < vec2<i32>(0)) || any(q >= tiles) {
                continue;
            }
            let c = textureLoad(t_tiles, q, 0).r;
            // Only tiles whose near field can reach this one (tiles between them are
            // at least `distance - 1` tiles wide).
            let gap = f32(max(max(abs(dx), abs(dy)) - 1, 0) * DOF_TILE);
            if c >= gap {
                near = max(near, c);
            }
        }
    }
    return vec4<f32>(near, 0.0, 0.0, 1.0);
}

@fragment
fn fs_dof(in: FullscreenOut) -> @location(0) vec4<f32> {
    let size = vec2<i32>(dof.screen.xy);
    let px = vec2<i32>(in.position.xy);
    let center = textureLoad(t_color, px, 0).rgb;
    let center_depth = dof_linear_depth(px);
    let own = abs(dof_coc(center_depth));
    let near = textureLoad(t_tiles, px / DOF_TILE, 0).r;
    let radius = min(max(own, near), dof.params.z);
    if radius < 0.5 {
        return vec4<f32>(center, 1.0);
    }
    let count = max(u32(dof.params.w), 1u);
    let rotation = dof_ign(in.position.xy) * 6.28318530;
    // The centre pixel itself: area 1, spread over its own CoC.
    let center_weight = 1.0 / max(own * own, 0.25);
    var sum = center * center_weight;
    var weight = center_weight;
    // Area of the ring a sample stands for: 2π r dr with r = R t^P, dr = R P t^(P-1) dt.
    let area_scale = 6.28318530 * DOF_RADIUS_POWER * radius * radius / f32(count);
    for (var i = 0u; i < count; i++) {
        let t = (f32(i) + 0.5) / f32(count);
        let r = radius * pow(t, DOF_RADIUS_POWER);
        let angle = f32(i) * 2.39996323 + rotation;
        let offset = vec2<f32>(cos(angle), sin(angle)) * r;
        let spx = clamp(px + vec2<i32>(round(offset)), vec2<i32>(0), size - vec2<i32>(1));
        let sample_depth = dof_linear_depth(spx);
        var coc = abs(dof_coc(sample_depth));
        if sample_depth > center_depth {
            coc = min(coc, own);
        }
        let reach = clamp(coc - r + 1.0, 0.0, 1.0);
        let area = area_scale * pow(t, 2.0 * DOF_RADIUS_POWER - 1.0);
        let w = reach * area / max(coc * coc, 0.25);
        sum += textureLoad(t_color, spx, 0).rgb * w;
        weight += w;
    }
    return vec4<f32>(min(sum / weight, vec3<f32>(65000.0)), 1.0);
}
