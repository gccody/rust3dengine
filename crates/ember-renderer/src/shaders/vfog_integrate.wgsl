// Volumetric fog, pass 2: integration along the view rays. Appended to vfog_common.wgsl.
//
// Every froxel column walks its slices front to back and stores, per slice, the light
// scattered towards the camera and the transmittance from the camera to the slice's far
// edge. The scattering of a slice is integrated analytically over its length (energy
// conserving for any density, Hillaire 2015), so thick fog in coarse slices does not glow.

@group(0) @binding(0) var<uniform> vfog: Vfog;
@group(0) @binding(1) var vfog_injected: texture_3d<f32>;
@group(0) @binding(2) var vfog_integrated: texture_storage_3d<rgba16float, write>;

@compute @workgroup_size(8, 8, 1)
fn cs_integrate(@builtin(global_invocation_id) id: vec3<u32>) {
    let grid = vfog.grid.xyz;
    if id.x >= grid.x || id.y >= grid.y {
        return;
    }
    let uv = vfog_column_uv(vec2<f32>(id.xy) + vec2<f32>(0.5));
    // World length of the ray per unit of view depth (1 / cos of its angle to the axis).
    let stretch = length(vfog_view_point(uv, 2.0) - vfog_view_point(uv, 1.0));
    let slices = f32(grid.z);
    var light = vec3<f32>(0.0);
    var transmittance = 1.0;
    for (var k = 0u; k < grid.z; k++) {
        let s = textureLoad(vfog_injected, vec3<i32>(vec3<u32>(id.xy, k)), 0);
        let near = vfog_slice_depth(f32(k) / slices);
        let far = vfog_slice_depth(f32(k + 1u) / slices);
        let segment = (far - near) * stretch;
        let extinction = max(s.a, 1e-6);
        let step_transmittance = exp(-extinction * segment);
        light += transmittance * s.rgb * ((1.0 - step_transmittance) / extinction);
        transmittance *= step_transmittance;
        textureStore(vfog_integrated, vec3<u32>(id.xy, k), vec4<f32>(min(light, vec3<f32>(65000.0)), transmittance));
    }
}
