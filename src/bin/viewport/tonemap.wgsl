// HDR scene_color -> sRGB surface 的最终色调映射。
// Khronos PBR Neutral：与 glTF Sample Viewer 默认色调映射一致。

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) uv: vec2<f32>,
};

@group(0) @binding(0) var hdr_tex: texture_2d<f32>;
@group(0) @binding(1) var hdr_sampler: sampler;

@vertex
fn vs_tonemap(@builtin(vertex_index) index: u32) -> VsOut {
    var corners = array<vec2<f32>, 6>(
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 0.0),
        vec2<f32>(1.0, 1.0),
        vec2<f32>(0.0, 1.0),
    );
    let corner = corners[index];
    var out: VsOut;
    out.clip = vec4<f32>(corner.x * 2.0 - 1.0, 1.0 - corner.y * 2.0, 0.0, 1.0);
    out.uv = corner;
    return out;
}

fn tonemap_pbr_neutral(color: vec3<f32>) -> vec3<f32> {
    let start_compression = 0.8 - 0.04;
    let desaturation = 0.15;
    let x = min(color.r, min(color.g, color.b));
    let offset = select(x - 6.25 * x * x, 0.04, x >= 0.08);
    let c = color - vec3<f32>(offset);
    let peak = max(c.r, max(c.g, c.b));
    if (peak < start_compression) {
        return max(c, vec3<f32>(0.0));
    }
    let d = 1.0 - start_compression;
    let new_peak = 1.0 - d * d / (peak + d - start_compression);
    let compressed = c * (new_peak / peak);
    let g = 1.0 - 1.0 / (desaturation * (peak - new_peak) + 1.0);
    return mix(compressed, vec3<f32>(new_peak), g);
}

@fragment
fn fs_tonemap(in: VsOut) -> @location(0) vec4<f32> {
    let hdr = textureSample(hdr_tex, hdr_sampler, in.uv);
    // alpha < 0.5 标记 unlit：直接输出 baseColor，不再经过 filmic 压暗。
    if (hdr.a < 0.5) {
        return vec4<f32>(max(hdr.rgb, vec3<f32>(0.0)), 1.0);
    }
    return vec4<f32>(tonemap_pbr_neutral(max(hdr.rgb, vec3<f32>(0.0))), 1.0);
}
