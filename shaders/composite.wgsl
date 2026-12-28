struct Params {
    mode: u32,
    time: f32,
}

@group(0) @binding(0) var source: texture_2d<f32>;
@group(0) @binding(1) var output: texture_storage_2d<rgba8unorm, write>;
@group(0) @binding(2) var<uniform> params: Params;

// Eight colour bars with a white line sweeping left to right every two seconds.
fn test_pattern(uv: vec2<f32>) -> vec3<f32> {
    let bar = u32(uv.x * 8.0);
    let color = vec3<f32>(f32((bar >> 2u) & 1u), f32((bar >> 1u) & 1u), f32(bar & 1u));
    let sweep = abs(uv.x - fract(params.time * 0.5));
    return select(color * 0.75, vec3<f32>(1.0), sweep < 0.01);
}

@compute @workgroup_size(8, 8)
fn main(@builtin(global_invocation_id) id: vec3<u32>) {
    let size = textureDimensions(output);
    if (any(id.xy >= size)) {
        return;
    }
    var color = textureLoad(source, id.xy, 0).rgb;
    if (params.mode == 1u) {
        color = test_pattern((vec2<f32>(id.xy) + 0.5) / vec2<f32>(size));
    }
    textureStore(output, id.xy, vec4<f32>(color, 1.0));
}
