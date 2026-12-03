// @description Toon ramp: every light is shaded through three colour bands (shadow, mid-tone, lit) instead of the smooth PBR falloff; shadows fall into the shadow band. An optional rim light outlines the silhouette.
// @param shadow_color: color = 0.32, 0.34, 0.55 Shadow colour
// @param mid_color: color = 0.78, 0.76, 0.85 Mid-tone colour
// @param lit_color: color = 1.0, 1.0, 1.0 Lit colour
// @param mid_edge: float = 0.35 [0, 1] Shadow edge
// @param lit_edge: float = 0.72 [0, 1] Highlight edge
// @param softness: float = 0.05 [0, 0.5] Edge softness
// @param rim: float = 0.0 [0, 4] Rim light

const INV_PI: f32 = 0.31830988;

fn light(input: LightInput, s: Surface) -> vec3<f32> {
    // Half-Lambert, darkened by the shadow, picks the band.
    let x = (dot(input.normal, input.direction) * 0.5 + 0.5) * input.shadow;
    let p = input.params;
    let band = ramp3(x, p.shadow_color, p.mid_color, p.lit_color, p.mid_edge, p.lit_edge, p.softness);
    return s.base_color * band * input.color * INV_PI;
}

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let facing = clamp(dot(s.normal, input.view_dir), 0.0, 1.0);
    let rim = smoothstep(0.55, 0.75, 1.0 - facing) * input.params.rim;
    out.emissive = s.emissive + input.params.lit_color * s.base_color * rim;
    return out;
}
