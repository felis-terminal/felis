// 0: copy, 1: to straight alpha, 2: to alpha premultiplied on the sRGB
// encoding. The target is an sRGB view, so the result is written in
// linear light and the hardware encodes it.
override mode: u32 = 0u;

@group(0) @binding(0) var source: texture_2d<f32>;

fn srgb_encode(c: vec3<f32>) -> vec3<f32> {
    return select(1.055 * pow(c, vec3<f32>(1.0 / 2.4)) - 0.055, c * 12.92, c <= vec3<f32>(0.0031308));
}

fn srgb_decode(c: vec3<f32>) -> vec3<f32> {
    return select(pow((c + 0.055) / 1.055, vec3<f32>(2.4)), c / 12.92, c <= vec3<f32>(0.04045));
}

@fragment
fn fs_finish(@builtin(position) position: vec4<f32>) -> @location(0) vec4<f32> {
    let p = textureLoad(source, vec2<i32>(position.xy), 0);
    if mode == 0u {
        return p;
    }
    if p.a <= 0.0 {
        return vec4<f32>(0.0);
    }
    // A stage that wrote color above its alpha leaves an invalid
    // premultiplied texel; clamping keeps the result a valid color.
    let straight = min(p.rgb / p.a, vec3<f32>(1.0));
    if mode == 1u {
        return vec4<f32>(straight, p.a);
    }
    return vec4<f32>(srgb_decode(srgb_encode(straight) * p.a), p.a);
}
