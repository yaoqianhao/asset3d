// 深度剥离层的散射积分：4 层颜色 + 4 层深度 -> 单张散射颜色。
//
// 前向层贡献大、后向层贡献小；层间深度用于厚体衰减。积分结果随后走
// 可分离扩散模糊，再与场景/高光合成。

@group(0) @binding(0) var color0: texture_2d<f32>;
@group(0) @binding(1) var color1: texture_2d<f32>;
@group(0) @binding(2) var color2: texture_2d<f32>;
@group(0) @binding(3) var color3: texture_2d<f32>;
@group(0) @binding(4) var depth0: texture_2d<f32>;
@group(0) @binding(5) var depth1: texture_2d<f32>;
@group(0) @binding(6) var depth2: texture_2d<f32>;
@group(0) @binding(7) var depth3: texture_2d<f32>;
@group(0) @binding(8) var samp: sampler;

struct VsOut {
    @builtin(position) pos: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@vertex
fn vs_full(@builtin(vertex_index) index: u32) -> VsOut {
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

fn layer_depth(tex: texture_2d<f32>, pixel: vec2<i32>) -> f32 {
    let size = vec2<i32>(textureDimensions(tex));
    return textureLoad(tex, clamp(pixel, vec2<i32>(0), size - vec2<i32>(1)), 0).r;
}

@fragment
fn fs_integrate(in: VsOut) -> @location(0) vec4<f32> {
    let c0 = textureSample(color0, samp, in.uv);
    let c1 = textureSample(color1, samp, in.uv);
    let c2 = textureSample(color2, samp, in.uv);
    let c3 = textureSample(color3, samp, in.uv);

    let pixel = vec2<i32>(in.pos.xy);
    let d0 = layer_depth(depth0, pixel);
    let d3 = layer_depth(depth3, pixel);
    // NDC 深度差 → 厚体衰减；极厚时后向层贡献被压低。
    let thickness = clamp(abs(d3 - d0) * 40.0, 0.0, 1.0);
    let transmission = exp(-thickness * 2.2);

    // 多层的扩散积分：前层权重大，后层提供体积感。
    let sum = c0.rgb * 0.85
        + c1.rgb * 0.50 * transmission
        + c2.rgb * 0.28 * transmission
        + c3.rgb * 0.15 * transmission;
    let coverage = max(max(c0.a, c1.a), max(c2.a, c3.a));
    return vec4<f32>(sum, coverage);
}
