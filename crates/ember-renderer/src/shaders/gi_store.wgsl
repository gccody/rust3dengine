// Dynamic irradiance volumes: copies the surface captures of a batch of probes (`fs_surface`'s
// atlas: a probe per row of tiles, a cube face per column) into their slots of the volume's
// surface cache, three words a texel (layout in gi.wgsl). One invocation per texel.

struct StoreParams {
    // x: slot of the batch's first probe, y: slots in the cache (later probes wrap around),
    // z: face size, w: probes in the batch.
    batch: vec4<u32>,
};

@group(0) @binding(0) var<uniform> store: StoreParams;
@group(0) @binding(1) var store_atlas: texture_2d<u32>;
@group(0) @binding(2) var<storage, read_write> store_out: array<u32>;

@compute @workgroup_size(64)
fn cs_store(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = max(store.batch.z, 1u);
    let per_face = size * size;
    let per_probe = per_face * 6u;
    let i = id.x;
    if i >= per_probe * store.batch.w {
        return;
    }
    let probe = i / per_probe;
    let texel = i % per_probe;
    let face = texel / per_face;
    let rem = texel % per_face;
    let xy = vec2<u32>(face * size + rem % size, probe * size + rem / size);
    let words = textureLoad(store_atlas, xy, 0).xyz;
    let slot = (store.batch.x + probe) % max(store.batch.y, 1u);
    let base = (slot * per_probe + texel) * 3u;
    if base + 2u >= arrayLength(&store_out) {
        return;
    }
    store_out[base] = words.x;
    store_out[base + 1u] = words.y;
    store_out[base + 2u] = words.z;
}
