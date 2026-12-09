// Dynamic irradiance volumes: moves the probes a volume shows towards the ones its relight
// captured last (an exponential blend, `factor` per frame), so newly lit probes fade in
// instead of popping. A factor of 1 copies them exactly.

struct BlendParams {
    // x: vec4 words to blend (four per probe).
    count: vec4<u32>,
    // x: how far to move towards the latest light (0..1).
    factor: vec4<f32>,
};

@group(0) @binding(0) var<uniform> blend: BlendParams;
@group(0) @binding(1) var<storage, read> latest: array<vec4<f32>>;
@group(0) @binding(2) var<storage, read_write> shown: array<vec4<f32>>;

@compute @workgroup_size(64)
fn cs_blend(@builtin(global_invocation_id) id: vec3<u32>) {
    let i = id.x;
    if i >= min(blend.count.x, min(arrayLength(&latest), arrayLength(&shown))) {
        return;
    }
    let t = clamp(blend.factor.x, 0.0, 1.0);
    if t >= 1.0 {
        shown[i] = latest[i];
    } else {
        shown[i] = mix(shown[i], latest[i], vec4<f32>(t));
    }
}
