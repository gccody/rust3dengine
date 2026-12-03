// @description Vertex-colour blending: paints a second layer (moss, dirt, snow) over the material where the mesh's vertex colour red channel is high, with a noisy, natural edge. "Top coverage" also grows the layer on upward faces.
// @param layer_color: color = 0.2, 0.36, 0.1 Layer colour
// @param layer_roughness: float = 0.9 [0, 1] Layer roughness
// @param edge_noise: float = 0.35 [0, 1] Edge breakup
// @param noise_scale: float = 4.0 [0.1, 32] Noise scale
// @param edge_width: float = 0.12 [0.01, 1] Edge width
// @param top_coverage: float = 0.0 [0, 1] Top coverage

fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var out = s;
    let p = input.params;
    // The vertex colour is the blend mask here, so the base layer is not tinted by it.
    let base = input.tint.rgb * input.base_texture.rgb;
    let breakup = (fbm3(input.position * p.noise_scale) - 0.5) * p.edge_noise;
    let mask_in = input.color.r + p.top_coverage * max(s.normal.y, 0.0) + breakup;
    let w = max(p.edge_width, 0.01) * 0.5;
    let mask = smoothstep(0.5 - w, 0.5 + w, mask_in);
    let detail = 0.75 + 0.5 * noise3(input.position * p.noise_scale * 3.0);
    out.base_color = mix(base, p.layer_color * detail, mask);
    out.roughness = mix(s.roughness, p.layer_roughness, mask);
    out.metallic = mix(s.metallic, 0.0, mask);
    out.normal = normalize(mix(s.normal, input.normal, mask * 0.5));
    return out;
}
