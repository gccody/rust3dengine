// @description Wind: sways vertices (grass, leaves, flags, trees) with layered gusts that travel across the scene. The sway grows with the height above the object's origin, or follows the vertex colour red channel when "Weight by vertex colour" is 1. Shadows sway too.
// @param strength: float = 0.15 [0, 2] Sway (metres)
// @param speed: float = 1.5 [0, 10] Speed
// @param gust_scale: float = 0.2 [0.01, 2] Gust size (1/metres)
// @param direction: vec3 = 1.0, 0.0, 0.3 Wind direction
// @param height: float = 1.0 [0.01, 20] Height of full sway (metres)
// @param use_vertex_color: float = 0.0 [0, 1] Weight by vertex colour
// @bounds 3

fn vertex(input: VertexInput) -> vec3<f32> {
    let p = input.params;
    let above = clamp((input.position.y - input.origin.y) / max(p.height, 0.01), 0.0, 1.0);
    let weight = mix(above * above, input.color.r, clamp(p.use_vertex_color, 0.0, 1.0));
    let len = length(p.direction);
    let dir = select(vec3<f32>(1.0, 0.0, 0.0), p.direction / len, len > 1e-5);
    let phase = dot(input.position.xz, dir.xz) * p.gust_scale * 6.2831853;
    let t = input.time * p.speed;
    let gust = sin(t - phase) * 0.6
        + sin(t * 2.3 - phase * 1.7) * 0.25
        + (noise3(vec3<f32>(input.position.xz * p.gust_scale, t * 0.5)) - 0.5) * 0.6;
    let sway = dir * (gust * p.strength * weight);
    // Bend rather than shear: a swaying tip also dips a little.
    let dip = vec3<f32>(0.0, -abs(gust) * p.strength * weight * 0.15, 0.0);
    return input.position + sway + dip;
}
