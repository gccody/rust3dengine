// Eye adaptation and the exposure meter: one 16x16 workgroup meters the HDR image (a 64x64
// grid of samples, center weighted) into a 64-bin histogram of log2(luminance / 0.18),
// averages the bins between the low and high percentiles, and moves the stored EV towards
// the clamped result with an exponential approach. The EV persists in a storage buffer
// across frames; the unclamped average and the histogram (each bin's share of the samples)
// follow it there for the editor's exposure readout.

struct ExposureParams {
    // x: min EV, y: max EV, z: low percent, w: high percent.
    range: vec4<f32>,
    // x: speed up, y: speed down, z: delta time, w: 1 to adapt instantly.
    adapt: vec4<f32>,
};

@group(0) @binding(0) var t_scene: texture_2d<f32>;
@group(0) @binding(1) var<uniform> exposure_params: ExposureParams;
// 0: adapted EV, 1: target EV (clamped), 2: 1 once adapted, 3: metered average EV
// (unclamped), 4..68: the histogram (share of the weighted samples per bin).
@group(0) @binding(2) var<storage, read_write> state: array<f32, 68>;

const BINS: u32 = 64u;
const HIST_MIN_EV: f32 = -16.0;
const HIST_MAX_EV: f32 = 16.0;

var<workgroup> histogram: array<atomic<u32>, 64>;
// Weighted sum of the samples' EV per bin in 1/256 EV units, so the meter averages exact
// values instead of bin centers.
var<workgroup> histogram_ev: array<atomic<i32>, 64>;

fn bin_ev(bin: u32) -> f32 {
    let count = atomicLoad(&histogram[bin]);
    if count == 0u {
        return HIST_MIN_EV + (f32(bin) + 0.5) * (HIST_MAX_EV - HIST_MIN_EV) / f32(BINS);
    }
    return f32(atomicLoad(&histogram_ev[bin])) / (256.0 * f32(count));
}

@compute @workgroup_size(16, 16, 1)
fn cs_meter(@builtin(local_invocation_id) lid: vec3<u32>, @builtin(local_invocation_index) index: u32) {
    if index < BINS {
        atomicStore(&histogram[index], 0u);
        atomicStore(&histogram_ev[index], 0);
    }
    workgroupBarrier();

    let dims = vec2<f32>(textureDimensions(t_scene));
    // Each invocation meters a 4x4 block of the 64x64 sample grid.
    for (var j = 0u; j < 4u; j++) {
        for (var i = 0u; i < 4u; i++) {
            let cell = vec2<f32>(f32(lid.x * 4u + i), f32(lid.y * 4u + j));
            let uv = (cell + vec2<f32>(0.5)) / 64.0;
            let px = vec2<i32>(uv * dims);
            let c = textureLoad(t_scene, px, 0).rgb;
            let lum = dot(c, vec3<f32>(0.2126, 0.7152, 0.0722));
            let ev = clamp(log2(max(lum, 1e-8) / 0.18), HIST_MIN_EV, HIST_MAX_EV - 1e-3);
            let bin = u32((ev - HIST_MIN_EV) / (HIST_MAX_EV - HIST_MIN_EV) * f32(BINS));
            // Center weighting: 4 in the middle, 1 at the corners.
            let d = length(uv - vec2<f32>(0.5)) * 1.41421356;
            let weight = u32(round(mix(4.0, 1.0, clamp(d, 0.0, 1.0))));
            let b = min(bin, BINS - 1u);
            atomicAdd(&histogram[b], weight);
            atomicAdd(&histogram_ev[b], i32(round(ev * 256.0)) * i32(weight));
        }
    }
    workgroupBarrier();

    if index == 0u {
        var total = 0.0;
        for (var b = 0u; b < BINS; b++) {
            total += f32(atomicLoad(&histogram[b]));
        }
        let low = total * clamp(exposure_params.range.z, 0.0, 0.99);
        let high = total * clamp(exposure_params.range.w, exposure_params.range.z + 0.01, 1.0);
        var below = 0.0;
        var sum = 0.0;
        var weight = 0.0;
        for (var b = 0u; b < BINS; b++) {
            let count = f32(atomicLoad(&histogram[b]));
            // Part of this bin inside [low, high].
            let start = max(below, low);
            let end = min(below + count, high);
            let inside = max(end - start, 0.0);
            sum += inside * bin_ev(b);
            weight += inside;
            below += count;
        }
        var target_ev = 0.0;
        if weight > 0.0 {
            target_ev = sum / weight;
        }
        state[3] = target_ev;
        for (var b = 0u; b < BINS; b++) {
            state[4u + b] = f32(atomicLoad(&histogram[b])) / max(total, 1.0);
        }
        target_ev = clamp(target_ev, exposure_params.range.x, exposure_params.range.y);
        var ev = state[0];
        let dt = exposure_params.adapt.z;
        if exposure_params.adapt.w > 0.5 || state[2] < 0.5 || ev != ev {
            ev = target_ev;
        } else {
            // Brighter scene (higher EV) adapts at `speed up`, darker at `speed down`.
            let speed = select(exposure_params.adapt.y, exposure_params.adapt.x, target_ev > ev);
            ev = ev + (target_ev - ev) * (1.0 - exp(-dt * max(speed, 0.0)));
        }
        state[0] = clamp(ev, exposure_params.range.x, exposure_params.range.y);
        state[1] = target_ev;
        state[2] = 1.0;
    }
}
