struct Params {
    gain: vec3<f32>,
    look: u32,
    time: f32,
    tolerance: f32,
}

@group(0) @binding(0) var live: texture_2d<f32>;
@group(0) @binding(1) var room: texture_2d<f32>;
@group(0) @binding(2) var mask: texture_2d<f32>;
@group(0) @binding(3) var smooth_sampler: sampler;
@group(0) @binding(4) var output: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(5) var<uniform> params: Params;

// Must match `Look::code` in phantom-render.
const LIVE = 0u;
const HIDDEN = 1u;
const ROOM_ONLY = 2u;
const TEST_PATTERN = 3u;

const SLATE = vec3<f32>(0.08, 0.08, 0.1);

// Eight colour bars with a white line sweeping left to right every two seconds.
fn test_pattern(uv: vec2<f32>) -> vec3<f32> {
    let bar = u32(uv.x * 8.0);
    let color = vec3<f32>(f32((bar >> 2u) & 1u), f32((bar >> 1u) & 1u), f32(bar & 1u));
    let sweep = abs(uv.x - fract(params.time * 0.5));
    return select(color * 0.75, vec3<f32>(1.0), sweep < 0.01);
}

// The room, using live pixels only where they already look like it. A pixel can
// therefore never differ from the room by more than the tolerance, even if the
// mask misses the person completely.
fn hidden(live_color: vec3<f32>, room_color: vec3<f32>, person: f32) -> vec3<f32> {
    let d = abs(live_color - room_color);
    let difference = max(d.r, max(d.g, d.b));
    let looks_like_room = 1.0 - smoothstep(params.tolerance * 0.5, params.tolerance, difference);
    let not_person = 1.0 - smoothstep(0.1, 0.4, person);
    return mix(room_color, live_color, looks_like_room * not_person);
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(output);
    if (any(id.xy >= size)) {
        return;
    }
    let uv = (vec2<f32>(id.xy) + 0.5) / vec2<f32>(size);
    let room_color = min(textureLoad(room, id.xy, 0).rgb * params.gain, vec3<f32>(1.0));
    var color = SLATE;
    if (params.look == LIVE) {
        color = textureLoad(live, id.xy, 0).rgb;
    } else if (params.look == HIDDEN) {
        let person = textureSampleLevel(mask, smooth_sampler, uv, 0.0).r;
        color = hidden(textureLoad(live, id.xy, 0).rgb, room_color, person);
    } else if (params.look == ROOM_ONLY) {
        color = room_color;
    } else if (params.look == TEST_PATTERN) {
        color = test_pattern(uv);
    }
    textureStore(output, id.xy, vec4<f32>(color, 1.0));
}
