// 屏幕空间扩散剖面：可分离高斯模糊，带深度权重，避免把散射渗到背景/前景。
//
// 由 gfx.rs 用全屏三角形调用；每个 pass 只做一维（H 或 V），两个尺度各跑一对。

struct BlurParams {
    texel: vec2<f32>,
    radius: f32,
    _pad: f32,
};

@group(0) @binding(0) var color_tex: texture_2d<f32>;
@group(0) @binding(1) var depth_tex: texture_depth_2d;
@group(0) @binding(2) var samp: sampler;
@group(0) @binding(3) var<uniform> p: BlurParams;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_blur(@builtin(vertex_index) index: u32) -> VsOut {
    // 全屏三角形：覆盖 clip 空间，uv 以左上角为原点。
    var positions = array<vec2<f32>, 3>(
        vec2<f32>(-1.0, -1.0),
        vec2<f32>(3.0, -1.0),
        vec2<f32>(-1.0, 3.0),
    );
    let p = positions[index];
    var out: VsOut;
    out.pos = vec4<f32>(p, 0.0, 1.0);
    out.uv = vec2<f32>(p.x * 0.5 + 0.5, 0.5 - p.y * 0.5);
    return out;
}

fn load_depth(pixel: vec2<i32>) -> f32 {
    let size = vec2<i32>(textureDimensions(depth_tex));
    let clamped = clamp(pixel, vec2<i32>(0), size - vec2<i32>(1));
    return textureLoad(depth_tex, clamped, 0);
}

@fragment
fn fs_blur(in: VsOut) -> @location(0) vec4<f32> {
    let center = textureSample(color_tex, samp, in.uv);
    let center_depth = load_depth(vec2<i32>(in.pos.xy));
    // 5-tap 高斯核（边缘权重）。naga 不允许动态下标访存数组，这里展开。
    var sum = center.rgb;
    var alpha = center.a;
    var total = 1.0;
    let dims = vec2<f32>(textureDimensions(color_tex));

    let o1 = p.texel * p.radius;
    let s1p = textureSample(color_tex, samp, clamp(in.uv + o1, vec2<f32>(0.0), vec2<f32>(1.0)));
    let s1n = textureSample(color_tex, samp, clamp(in.uv - o1, vec2<f32>(0.0), vec2<f32>(1.0)));
    let d1p = load_depth(vec2<i32>(in.pos.xy + o1 * dims));
    let d1n = load_depth(vec2<i32>(in.pos.xy - o1 * dims));
    let w1p = 0.194 * (1.0 - smoothstep(0.0, 0.02, abs(d1p - center_depth)));
    let w1n = 0.194 * (1.0 - smoothstep(0.0, 0.02, abs(d1n - center_depth)));
    sum = sum + s1p.rgb * w1p + s1n.rgb * w1n;
    alpha = alpha + s1p.a * w1p + s1n.a * w1n;
    total = total + w1p + w1n;

    let o2 = p.texel * p.radius * 2.0;
    let s2p = textureSample(color_tex, samp, clamp(in.uv + o2, vec2<f32>(0.0), vec2<f32>(1.0)));
    let s2n = textureSample(color_tex, samp, clamp(in.uv - o2, vec2<f32>(0.0), vec2<f32>(1.0)));
    let d2p = load_depth(vec2<i32>(in.pos.xy + o2 * dims));
    let d2n = load_depth(vec2<i32>(in.pos.xy - o2 * dims));
    let w2p = 0.121 * (1.0 - smoothstep(0.0, 0.02, abs(d2p - center_depth)));
    let w2n = 0.121 * (1.0 - smoothstep(0.0, 0.02, abs(d2n - center_depth)));
    sum = sum + s2p.rgb * w2p + s2n.rgb * w2n;
    alpha = alpha + s2p.a * w2p + s2n.a * w2n;
    total = total + w2p + w2n;

    let o3 = p.texel * p.radius * 3.0;
    let s3p = textureSample(color_tex, samp, clamp(in.uv + o3, vec2<f32>(0.0), vec2<f32>(1.0)));
    let s3n = textureSample(color_tex, samp, clamp(in.uv - o3, vec2<f32>(0.0), vec2<f32>(1.0)));
    let d3p = load_depth(vec2<i32>(in.pos.xy + o3 * dims));
    let d3n = load_depth(vec2<i32>(in.pos.xy - o3 * dims));
    let w3p = 0.054 * (1.0 - smoothstep(0.0, 0.02, abs(d3p - center_depth)));
    let w3n = 0.054 * (1.0 - smoothstep(0.0, 0.02, abs(d3n - center_depth)));
    sum = sum + s3p.rgb * w3p + s3n.rgb * w3n;
    alpha = alpha + s3p.a * w3p + s3n.a * w3n;
    total = total + w3p + w3n;

    let o4 = p.texel * p.radius * 4.0;
    let s4p = textureSample(color_tex, samp, clamp(in.uv + o4, vec2<f32>(0.0), vec2<f32>(1.0)));
    let s4n = textureSample(color_tex, samp, clamp(in.uv - o4, vec2<f32>(0.0), vec2<f32>(1.0)));
    let d4p = load_depth(vec2<i32>(in.pos.xy + o4 * dims));
    let d4n = load_depth(vec2<i32>(in.pos.xy - o4 * dims));
    let w4p = 0.016 * (1.0 - smoothstep(0.0, 0.02, abs(d4p - center_depth)));
    let w4n = 0.016 * (1.0 - smoothstep(0.0, 0.02, abs(d4n - center_depth)));
    sum = sum + s4p.rgb * w4p + s4n.rgb * w4n;
    alpha = alpha + s4p.a * w4p + s4n.a * w4n;
    total = total + w4p + w4n;

    return vec4<f32>(sum / max(total, 1e-4), alpha / max(total, 1e-4));
}
