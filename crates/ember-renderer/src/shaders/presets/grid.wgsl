// @description Blockout grid: a world-aligned grid of metre cells with a heavier line every few cells, drawn over the material's colour and projected along the three world axes (like the prototype grids of ProBuilder and Unreal), so every wall, floor, ramp and step shows the same metre squares however it is scaled.
// @param cell: float = 1.0 [0.05, 16] Cell size (m)
// @param major_every: float = 4.0 [0, 64] Heavier line every N cells (0: none)
// @param line_width: float = 0.02 [0.002, 0.25] Line width (m)
// @param line_color: color = 0.1, 0.1, 0.11 Line colour
// @param line_strength: float = 0.5 [0, 1] Line strength

// Coverage (0..1) of grid lines `width` wide every `cell` along the 2D point `p`,
// antialiased and faded out where the cells get smaller than a few pixels.
fn grid_coverage(p: vec2<f32>, cell: f32, width: f32) -> f32 {
    let q = p / cell;
    let fw = max(fwidth(q), vec2<f32>(1e-5));
    // Distance (in cells) to the nearest line on each axis.
    let d = abs(fract(q - 0.5) - 0.5);
    let half_width = 0.5 * width / cell;
    // Lines never thinner than a pixel, dimmed instead so they keep their weight.
    let hw = max(vec2<f32>(half_width), fw * 0.5);
    let weight = min(vec2<f32>(1.0), vec2<f32>(half_width) / hw);
    let cov = clamp((hw - d) / fw + 0.5, vec2<f32>(0.0), vec2<f32>(1.0)) * weight;
    let fade = 1.0 - smoothstep(0.25, 0.5, max(fw.x, fw.y));
    return max(cov.x, cov.y) * fade;
}

fn grid_lines(p: vec2<f32>, params: Params) -> f32 {
    let cell = max(params.cell, 0.01);
    let width = max(params.line_width, 0.001);
    var c = grid_coverage(p, cell, width) * 0.7;
    if params.major_every >= 1.0 {
        c = max(c, grid_coverage(p, cell * floor(params.major_every), width * 2.0));
    }
    return c;
}

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.position;
    let n = abs(input.normal);
    // Sharp blend: blockout faces are axis-aligned or close to it.
    var w = pow(n, vec3<f32>(8.0));
    w = w / max(w.x + w.y + w.z, 1e-5);
    let lines = grid_lines(p.zy, input.params) * w.x
        + grid_lines(p.xz, input.params) * w.y
        + grid_lines(p.xy, input.params) * w.z;
    let k = clamp(lines * input.params.line_strength, 0.0, 1.0);
    out.base_color = mix(s.base_color, input.params.line_color, k);
    return out;
}
