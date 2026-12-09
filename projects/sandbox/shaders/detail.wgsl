// @description Multiplies the surface by a tiling detail texture of its own.
// @texture detail: color Detail
// @param tiling: float = 4.0 [0.25, 16] Tiling
fn surface(input: SurfaceInput, s: Surface) -> Surface {
    var o = s;
    let detail = sample_texture(TEXTURE_DETAIL, input.uv * input.params.tiling);
    o.base_color = s.base_color * detail.rgb;
    return o;
}
