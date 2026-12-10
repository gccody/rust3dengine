// Dynamic irradiance volumes: copies the six captured surface faces of one probe
// (`fs_surface`'s two targets) into its slot of the volume's surface cache, five words a
// texel (layout in gi.wgsl). One invocation per texel.

struct StoreParams {
    // x: slot, y: face size.
    slot: vec4<u32>,
};

@group(0) @binding(0) var<uniform> store: StoreParams;
@group(0) @binding(1) var store_words: texture_2d_array<u32>;
@group(0) @binding(2) var store_extra: texture_2d_array<u32>;
@group(0) @binding(3) var<storage, read_write> store_out: array<u32>;

@compute @workgroup_size(64)
fn cs_store(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = max(store.slot.y, 1u);
    let per_face = size * size;
    let total = per_face * 6u;
    let i = id.x;
    if i >= total {
        return;
    }
    let face = i / per_face;
    let rem = i % per_face;
    let xy = vec2<u32>(rem % size, rem / size);
    let words = textureLoad(store_words, xy, face, 0);
    let extra = textureLoad(store_extra, xy, face, 0).x;
    let base = (store.slot.x * total + i) * 5u;
    if base + 4u >= arrayLength(&store_out) {
        return;
    }
    store_out[base] = words.x;
    store_out[base + 1u] = words.y;
    store_out[base + 2u] = words.z;
    store_out[base + 3u] = words.w;
    store_out[base + 4u] = extra;
}
