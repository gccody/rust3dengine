// @description Dissolve: burns the surface away along a noise pattern with a glowing edge. Animate "Amount" from 0 (whole) to 1 (gone), for example from a script with set_shader_param. Shadows dissolve too.
// @param amount: float = 0.0 [0, 1] Amount
// @param scale: float = 3.0 [0.1, 32] Noise scale
// @param edge_width: float = 0.06 [0, 0.5] Edge width
// @param edge_color: color = 1.0, 0.45, 0.1 Edge colour
// @param edge_intensity: float = 8.0 [0, 64] Edge glow
// @alpha_clip

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.params;
    // Noise in the object's frame of reference (relative to its origin), so the pattern
    // moves with the object.
    let n = fbm3((input.position - input.origin) * p.scale);
    let width = max(p.edge_width, 1e-4);
    let threshold = clamp(p.amount, 0.0, 1.0) * (1.0 + width);
    let d = n - threshold;
    if d < 0.0 {
        out.alpha = 0.0;
    }
    let edge = (1.0 - smoothstep(0.0, width, d)) * step(1e-4, p.amount);
    out.emissive = s.emissive + p.edge_color * p.edge_intensity * edge;
    return out;
}
