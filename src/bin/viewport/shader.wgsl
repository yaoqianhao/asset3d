//! 视口的着色器（M-UI-3 第二刀 + 第三刀材质贴图 + M-UI-4 第二刀骨骼蒙皮
//! + 白模 PBR 贴图）。
//!
//! 第二刀只做「把三角形画出来」；第三刀补上 baseColorFactor 与 baseColorTexture。
//! 这一刀把材质扩成完整 PBR 通道：基色 / 法线 / 打包 ORM（G 粗糙度、B 金属度、
//! R 遮蔽）/ 独立金属度 / 独立粗糙度 / 遮蔽 / 自发光。
//!
//! 三个刻意的取舍：
//! 1. **不存切线**：AIR 没有切线属性，白模的几何也未必带；法线贴图用屏幕空间导数
//!    构造 TBN（`dpdx/dpdy`），所有带 UV 的网格都能用，代价是 UV 严重拉伸处会有
//!    一点误差。
//! 2. **独立通道优先于打包 ORM**：用户在面板上单独挑的金属度 / 粗糙度不能被一张
//!    旧的打包图盖掉。
//! 3. **光照是「能看清材质」级别的 PBR**：GGX 高光 + Lambert 漫反射 + 一点环境项
//!    与轮廓光，不做 IBL、不做能量守恒的多次反弹。判据是「换成金属/粗糙度不同的
//!    贴图，画面要能看出差别」。
//!
//! 三套绑定：`group(0)` 每帧不变的相机与光照，`group(1)` 逐分区材质，
//! `group(2)` 骨骼矩阵——换材质只换 bind group，不重建管线。

const PI: f32 = 3.14159265;

/// Khronos PBR Neutral 色调映射；与 glTF Sample Viewer 默认值一致。
/// 最终 surface 是 sRGB 格式，这里只输出线性值，由硬件做 sRGB 编码。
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

fn f_schlick_vec(f0: vec3<f32>, f90: vec3<f32>, cos_theta: f32) -> vec3<f32> {
    return f0 + (f90 - f0) * pow(clamp(1.0 - cos_theta, 0.0, 1.0), 5.0);
}

fn fresnel0_to_ior(f0: vec3<f32>) -> vec3<f32> {
    let sqrt_f0 = sqrt(clamp(f0, vec3<f32>(0.0), vec3<f32>(0.9999)));
    return (vec3<f32>(1.0) + sqrt_f0) / (vec3<f32>(1.0) - sqrt_f0);
}

fn ior_to_fresnel0(transmitted_ior: vec3<f32>, incident_ior: vec3<f32>) -> vec3<f32> {
    let ratio = (transmitted_ior - incident_ior) / (transmitted_ior + incident_ior);
    return ratio * ratio;
}

fn eval_sensitivity(opd: f32, shift: vec3<f32>) -> vec3<f32> {
    let phase = 2.0 * PI * opd * 1.0e-9;
    let val = vec3<f32>(5.4856e-13, 4.4201e-13, 5.2481e-13);
    let pos = vec3<f32>(1.6810e6, 1.7953e6, 2.2084e6);
    let variance = vec3<f32>(4.3278e9, 9.3046e9, 6.6121e9);
    var xyz = val * sqrt(2.0 * PI * variance) * cos(pos * phase + shift)
        * exp(-(phase * phase) * variance);
    xyz.x += 9.7470e-14 * sqrt(2.0 * PI * 4.5282e9)
        * cos(2.2399e6 * phase + shift.x)
        * exp(-4.5282e9 * phase * phase);
    xyz /= 1.0685e-7;
    return vec3<f32>(
        3.2404542 * xyz.x - 0.9692660 * xyz.y + 0.0556434 * xyz.z,
        -1.5371385 * xyz.x + 1.8760108 * xyz.y - 0.2040259 * xyz.z,
        -0.4985314 * xyz.x + 0.0415560 * xyz.y + 1.0572252 * xyz.z,
    );
}

/// KHR_materials_iridescence 的薄膜干涉（Belcour 2017），与 Sample Viewer 同公式。
fn eval_iridescence(
    outside_ior: f32,
    eta2: f32,
    cos_theta1: f32,
    thin_film_thickness: f32,
    base_f0: vec3<f32>,
) -> vec3<f32> {
    let iridescence_ior = mix(
        outside_ior,
        eta2,
        smoothstep(0.0, 0.03, thin_film_thickness),
    );
    let sin_theta2_sq = (outside_ior / iridescence_ior)
        * (outside_ior / iridescence_ior)
        * (1.0 - cos_theta1 * cos_theta1);
    let cos_theta2_sq = 1.0 - sin_theta2_sq;
    if (cos_theta2_sq < 0.0) {
        return vec3<f32>(1.0);
    }
    let cos_theta2 = sqrt(cos_theta2_sq);
    let r0 = (iridescence_ior - outside_ior) / (iridescence_ior + outside_ior);
    let r12 = r0 + (1.0 - r0) * pow(clamp(1.0 - cos_theta1, 0.0, 1.0), 5.0);
    let r21 = r12;
    let t121 = 1.0 - r12;
    let phi12 = select(0.0, PI, iridescence_ior < outside_ior);
    let phi21 = PI - phi12;
    let base_ior = fresnel0_to_ior(base_f0);
    let r1 = ior_to_fresnel0(base_ior, vec3<f32>(iridescence_ior));
    let r23 = f_schlick_vec(r1, vec3<f32>(1.0), cos_theta2);
    var phi23 = vec3<f32>(0.0);
    if (base_ior.x < iridescence_ior) { phi23.x = PI; }
    if (base_ior.y < iridescence_ior) { phi23.y = PI; }
    if (base_ior.z < iridescence_ior) { phi23.z = PI; }
    let opd = 2.0 * iridescence_ior * thin_film_thickness * cos_theta2;
    let phi = vec3<f32>(phi21) + phi23;
    let r123 = clamp(vec3<f32>(r12) * r23, vec3<f32>(1e-5), vec3<f32>(0.9999));
    let rs = (t121 * t121) * r23 / (vec3<f32>(1.0) - r123);
    let c0 = vec3<f32>(r12) + rs;
    var result = c0;
    var cm = rs - vec3<f32>(t121);
    for (var m = 1; m <= 2; m = m + 1) {
        cm = cm * sqrt(r123);
        let fm = f32(m);
        result += cm * (2.0 * eval_sensitivity(fm * opd, fm * phi));
    }
    return max(result, vec3<f32>(0.0));
}

fn clearcoat_spec(n: vec3<f32>, v: vec3<f32>, l: vec3<f32>, roughness: f32) -> f32 {
    let ndl = max(dot(n, l), 0.0);
    if (ndl <= 0.0) {
        return 0.0;
    }
    let ndv = max(dot(n, v), 1e-4);
    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / max(PI * denom * denom, 1e-6);
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let g = (ndl / max(ndl * (1.0 - k) + k, 1e-4))
        * (ndv / max(ndv * (1.0 - k) + k, 1e-4));
    return d * g / max(4.0 * ndl * ndv, 1e-4);
}

fn specular_ggx_anisotropic(
    alpha_roughness: f32,
    strength: f32,
    n: vec3<f32>,
    v: vec3<f32>,
    l: vec3<f32>,
    h: vec3<f32>,
    t: vec3<f32>,
    b: vec3<f32>,
) -> f32 {
    let at = mix(alpha_roughness, 1.0, strength * strength);
    let ab = clamp(alpha_roughness, 0.001, 1.0);
    let ndl = clamp(dot(n, l), 0.0, 1.0);
    let ndh = clamp(dot(n, h), 0.001, 1.0);
    let ndv = max(dot(n, v), 1e-4);
    let tdh = dot(t, h);
    let bdh = dot(b, h);
    let a2 = at * ab;
    let fvec = vec3<f32>(ab * tdh, at * bdh, a2 * ndh);
    let w2 = a2 / max(dot(fvec, fvec), 1e-6);
    let d = a2 * w2 * w2 / PI;
    let tdv = dot(t, v);
    let bdv = dot(b, v);
    let tdl = dot(t, l);
    let bdl = dot(b, l);
    let ggxv = ndl * length(vec3<f32>(at * tdv, ab * bdv, ndv));
    let ggxl = ndv * length(vec3<f32>(at * tdl, ab * bdl, ndl));
    let vis = 0.5 / max(ggxv + ggxl, 1e-5);
    return vis * d;
}

struct PointLight {
    // xyz = 世界坐标，w = range（0 = 无截断）。
    position_range: vec4<f32>,
    // rgb = color * intensity。
    color_intensity: vec4<f32>,
    // spot：xyz = 世界方向，w = innerConeCos；point 时 w=2 表示不是 spot。
    direction_inner: vec4<f32>,
    // x = outerConeCos。
    outer_cone: vec4<f32>,
};

fn spot_attenuation(light: PointLight, to_light: vec3<f32>) -> f32 {
    let inner = light.direction_inner.w;
    if (inner > 1.5) {
        return 1.0;
    }
    let direction = normalize(light.direction_inner.xyz);
    let cos_angle = dot(direction, normalize(-to_light));
    let outer = light.outer_cone.x;
    if (cos_angle <= outer) {
        return 0.0;
    }
    if (cos_angle < inner) {
        let t = (cos_angle - outer) / max(inner - outer, 1e-5);
        return t * t;
    }
    return 1.0;
}

struct Uniforms {
    view_proj: mat4x4<f32>,
    // xyz = 主光源方向（世界空间，指向光源），w = 强度；0 表示关闭主光源。
    // 用 vec4 是为了 16 字节对齐。
    light: vec4<f32>,
    // 相机世界坐标（w 未用）：法线贴图与高光都需要视线方向。
    camera_pos: vec4<f32>,
    // x = 点光源数量。
    point_count: vec4<f32>,
    point_lights: array<PointLight, 8>,
    // 世界→裁剪逆矩阵，屏幕空间 Burley 多重散射重建位置。
    inv_view_proj: mat4x4<f32>,
    // x = scatterMinRadius。
    scatter_params: vec4<f32>,
    // (angle, radius, rcpPdf, 0)；55 个采样拆成两段。
    scatter_samples_a: array<vec4<f32>, 28>,
    scatter_samples_b: array<vec4<f32>, 27>,
};

struct Material {
    // glTF 的 baseColorFactor / FBX 的 DiffuseColor，已 clamp 到 0..1。
    base_color: vec4<f32>,
    // 线性 RGB 自发光（w 未用）。
    emissive: vec4<f32>,
    // x = 金属度，y = 粗糙度，z = 法线强度，w = 遮蔽强度。
    params: vec4<f32>,
    // x = 有基色贴图，y = 有法线贴图，z = 有打包 ORM，w = 有独立金属度贴图。
    flags: vec4<f32>,
    // x = 有独立粗糙度贴图，y = 有遮蔽贴图，z = 有自发光贴图，w = 有厚度贴图。
    flags2: vec4<f32>,
    // x = transmissionFactor，y = thicknessFactor，z = ior，w = dispersion。
    volume: vec4<f32>,
    // x = scatterStrengthFactor，y = scatterAnisotropy，z = attenuationDistance，w 未用。
    volume2: vec4<f32>,
    // 散射颜色（multiscatterColorFactor，线性 RGB）。
    scatter_color: vec4<f32>,
    // 体积吸收颜色（attenuationColor）。
    attenuation_color: vec4<f32>,
    // x = specularFactor，yzw = specularColorFactor（线性，允许 HDR > 1）。
    specular: vec4<f32>,
    // rgb = sheenColorFactor，w = sheenRoughnessFactor。
    sheen: vec4<f32>,
    // clearcoat: x = factor, y = roughness, z = normal scale.
    clearcoat: vec4<f32>,
    // iridescence: x = factor, y = ior, z = thicknessMin (nm), w = thicknessMax (nm).
    iridescence: vec4<f32>,
    // x = clearcoatTexture, y = clearcoatRoughnessTexture,
    // z = clearcoatNormalTexture, w = iridescenceTexture.
    flags3: vec4<f32>,
    // x = iridescenceThicknessTexture.
    flags4: vec4<f32>,
    // x = anisotropy strength, y = cos(rotation), z = sin(rotation).
    anisotropy: vec4<f32>,
    // x = diffuseTransmissionFactor, yzw = diffuseTransmissionColorFactor.
    diffuse_transmission: vec4<f32>,
    // x = retroreflectionFactor.
    retroreflection: vec4<f32>,
    // x = anisotropyTexture, y = diffuseTransmissionTexture,
    // z = diffuseTransmissionColorTexture, w = retroreflectionTexture.
    flags5: vec4<f32>,
    // x = alphaMode MASK，y = alphaCutoff。
    alpha: vec4<f32>,
    // 每个贴图槽位 2 个 vec4：offset（xy）与 scale/rotation（xy=scale, z=rotation）。
    // 顺序：base / normal / metallicRoughness / metallic / roughness / occlusion / emissive / thickness。
    uv: array<vec4<f32>, 16>,
};

@group(0) @binding(0) var<uniform> u: Uniforms;
@group(1) @binding(0) var<uniform> m: Material;
// 固定七个采样槽：没有贴图时绑兜底纹理（白 / 平法线 / 黑），着色器里只按 flags
// 决定要不要乘进去，不需要可选绑定。
@group(1) @binding(1) var base_tex: texture_2d<f32>;
@group(1) @binding(2) var samp: sampler;
@group(1) @binding(3) var normal_tex: texture_2d<f32>;
@group(1) @binding(4) var mr_tex: texture_2d<f32>;
@group(1) @binding(5) var metallic_tex: texture_2d<f32>;
@group(1) @binding(6) var roughness_tex: texture_2d<f32>;
@group(1) @binding(7) var occlusion_tex: texture_2d<f32>;
@group(1) @binding(8) var emissive_tex: texture_2d<f32>;
@group(1) @binding(9) var thickness_tex: texture_2d<f32>;
@group(1) @binding(10) var transmission_tex: texture_2d<f32>;
@group(1) @binding(11) var diffuse_env_tex: texture_cube<f32>;
@group(1) @binding(12) var specular_env_tex: texture_cube<f32>;
@group(1) @binding(13) var brdf_lut_tex: texture_2d<f32>;
@group(1) @binding(14) var ibl_sampler: sampler;
@group(1) @binding(15) var clearcoat_tex: texture_2d<f32>;
@group(1) @binding(16) var clearcoat_roughness_tex: texture_2d<f32>;
@group(1) @binding(17) var clearcoat_normal_tex: texture_2d<f32>;
@group(1) @binding(18) var iridescence_tex: texture_2d<f32>;
@group(1) @binding(19) var iridescence_thickness_tex: texture_2d<f32>;
@group(1) @binding(20) var anisotropy_tex: texture_2d<f32>;
@group(1) @binding(21) var diffuse_transmission_tex: texture_2d<f32>;
@group(1) @binding(22) var diffuse_transmission_color_tex: texture_2d<f32>;
@group(1) @binding(23) var retroreflection_tex: texture_2d<f32>;
// 全体关节矩阵，按顶点里的索引随机访问。运行时长度数组，容量由缓冲大小决定。
@group(2) @binding(0) var<storage, read> bones: array<mat4x4<f32>>;
// 透射 pass 专用：不透明场景的屏幕颜色。
@group(3) @binding(0) var scene_tex: texture_2d<f32>;
@group(3) @binding(1) var scene_sampler: sampler;
// 扩散模糊后的散射颜色（scatter composite 专用）。
@group(3) @binding(2) var scatter_tex: texture_2d<f32>;
@group(3) @binding(3) var scatter_sampler: sampler;
// 深度剥离的上一层深度（R32Float，textureLoad）。
@group(3) @binding(4) var prev_depth: texture_2d<f32>;

struct VsIn {
    @location(0) pos: vec3<f32>,
    @location(1) normal: vec3<f32>,
    @location(2) uv: vec2<f32>,
    // u16x4 顶点格式在 WGSL 里读成 vec4<u32>。
    @location(3) joints: vec4<u32>,
    @location(4) weights: vec4<f32>,
};

struct VsOut {
    @builtin(position) clip: vec4<f32>,
    @location(0) normal: vec3<f32>,
    @location(1) world: vec3<f32>,
    @location(2) uv: vec2<f32>,
};

@vertex
fn vs_main(in: VsIn) -> VsOut {
    var pos = in.pos;
    var nrm = in.normal;

    // 权重和：CPU 侧已归一化，这里再除一次是为了容忍手写/畸形数据。
    // 和为 0 就是静态顶点，位置与法线本来就在世界空间，直接跳过整个蒙皮。
    let weight_sum = in.weights.x + in.weights.y + in.weights.z + in.weights.w;
    if (weight_sum > 1e-6) {
        var skinned_pos = vec3<f32>(0.0, 0.0, 0.0);
        var skinned_nrm = vec3<f32>(0.0, 0.0, 0.0);
        for (var slot = 0u; slot < 4u; slot = slot + 1u) {
            let weight = in.weights[slot] / weight_sum;
            if (weight <= 0.0) {
                continue;
            }
            // 越界索引只会读到 0 矩阵（robust access），顶点会塌到原点——
            // CPU 侧已在建表时把所有越界权重重置为静态路径，这里不再判。
            let joint = bones[in.joints[slot]];
            skinned_pos = skinned_pos + weight * (joint * vec4<f32>(in.pos, 1.0)).xyz;
            // 法线只吃线性部分：平移对方向没有意义。
            skinned_nrm = skinned_nrm + weight * (joint * vec4<f32>(in.normal, 0.0)).xyz;
        }
        pos = skinned_pos;
        // 退化（权重互相抵消）时退回原法线，免得 normalize(0) 出黑色噪点。
        if (dot(skinned_nrm, skinned_nrm) > 1e-12) {
            nrm = skinned_nrm;
        }
    }

    var out: VsOut;
    out.clip = u.view_proj * vec4<f32>(pos, 1.0);
    out.normal = nrm;
    out.world = pos;
    out.uv = in.uv;
    return out;
}

/// 用屏幕空间导数构造切线基（不需要 AIR 存切线）。
///
/// 返回已经正交化到法线所在平面的 (T, B)。UV 退化成一条线时 T/B 会接近 0，
/// 调用方按「没有法线贴图」处理即可。
struct TangentBasis {
    t: vec3<f32>,
    b: vec3<f32>,
};

fn tangent_basis(world: vec3<f32>, n: vec3<f32>, uv: vec2<f32>) -> TangentBasis {
    let dp1 = dpdx(world);
    let dp2 = dpdy(world);
    let duv1 = dpdx(uv);
    let duv2 = dpdy(uv);
    let dp2perp = cross(dp2, n);
    let dp1perp = cross(n, dp1);
    let tangent = dp2perp * duv1.x + dp1perp * duv2.x;
    let bitangent = dp2perp * duv1.y + dp1perp * duv2.y;
    let limit = max(max(dot(tangent, tangent), dot(bitangent, bitangent)), 1e-12);
    let scale = inverseSqrt(limit);
    var basis: TangentBasis;
    basis.t = tangent * scale;
    basis.b = bitangent * scale;
    return basis;
}

/// `KHR_texture_transform`：`uv' = offset + rotation * (uv * scale)`。
fn transform_uv(uv: vec2<f32>, slot: u32) -> vec2<f32> {
    let offset = m.uv[slot * 2u].xy;
    let scale_rot = m.uv[slot * 2u + 1u];
    let scaled = uv * scale_rot.xy;
    let c = cos(scale_rot.z);
    let s = sin(scale_rot.z);
    return vec2<f32>(
        scaled.x * c - scaled.y * s,
        scaled.x * s + scaled.y * c,
    ) + offset;
}

@fragment
fn fs_main(in: VsOut) -> @location(0) vec4<f32> {
    var n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world);
    let l = normalize(u.light.xyz);

    // 双面：法线背向相机时翻过来，否则背面全黑，看起来像破面。
    if (dot(n, v) < 0.0) {
        n = -n;
    }

    // 每个槽位独立的 `KHR_texture_transform`：指针动画只改 uniform，不重建管线。
    let uv_base = transform_uv(in.uv, 0u);
    let uv_normal = transform_uv(in.uv, 1u);
    let uv_mr = transform_uv(in.uv, 2u);
    let uv_metallic = transform_uv(in.uv, 3u);
    let uv_roughness = transform_uv(in.uv, 4u);
    let uv_occlusion = transform_uv(in.uv, 5u);
    let uv_emissive = transform_uv(in.uv, 6u);

    // ---- 法线贴图 ----
    if (m.flags.y > 0.5) {
        let sampled = textureSample(normal_tex, samp, uv_normal).xyz * 2.0 - vec3<f32>(1.0);
        let scaled = vec2<f32>(sampled.x, sampled.y) * m.params.z;
        // 重正交化：只让贴图扰动 xy，z 由「单位长度」反推，避免贴图本身不归一时法线爆掉。
        let nz = sqrt(max(1.0 - dot(scaled, scaled), 0.0));
        let basis = tangent_basis(in.world, n, uv_normal);
        // glTF 法线贴图 +Y 向上，而纹理 V 向下：B 沿 +V，所以 Y 要取反。
        let perturbed = basis.t * scaled.x - basis.b * scaled.y + n * nz;
        if (dot(perturbed, perturbed) > 1e-12) {
            n = normalize(perturbed);
        }
    }

    // KHR_materials_clearcoat：独立法线 + 权重/粗糙度贴图。
    var clearcoat_factor = clamp(m.clearcoat.x, 0.0, 1.0);
    var clearcoat_roughness = clamp(m.clearcoat.y, 0.0, 1.0);
    if (m.flags3.x > 0.5) {
        clearcoat_factor *= textureSample(clearcoat_tex, samp, in.uv).r;
    }
    if (m.flags3.y > 0.5) {
        clearcoat_roughness *= textureSample(clearcoat_roughness_tex, samp, in.uv).g;
    }
    clearcoat_roughness = clamp(clearcoat_roughness, 0.04, 1.0);
    var clearcoat_normal = n;
    if (clearcoat_factor > 0.0 && m.flags3.z > 0.5) {
        let sampled = textureSample(clearcoat_normal_tex, samp, in.uv).xyz * 2.0
            - vec3<f32>(1.0);
        let scaled = vec2<f32>(sampled.x, sampled.y) * m.clearcoat.z;
        let nz = sqrt(max(1.0 - dot(scaled, scaled), 0.0));
        let basis = tangent_basis(in.world, n, in.uv);
        let perturbed = basis.t * scaled.x - basis.b * scaled.y + n * nz;
        if (dot(perturbed, perturbed) > 1e-12) {
            clearcoat_normal = normalize(perturbed);
        }
    }

    // KHR_materials_anisotropy：R = strength，G = tan 分量，B = bitan 分量。
    var anisotropy_strength = clamp(m.anisotropy.x, 0.0, 1.0);
    var anisotropy_direction = vec2<f32>(1.0, 0.0);
    if (m.flags5.x > 0.5) {
        let anisotropy_sample = textureSample(anisotropy_tex, samp, in.uv).rgb;
        anisotropy_direction = anisotropy_sample.xy * 2.0 - vec2<f32>(1.0);
        anisotropy_strength = clamp(anisotropy_strength * anisotropy_sample.z, 0.0, 1.0);
    }
    let rotation = mat2x2<f32>(
        m.anisotropy.y,
        m.anisotropy.z,
        -m.anisotropy.z,
        m.anisotropy.y,
    );
    anisotropy_direction = rotation * anisotropy_direction;
    let aniso_basis = tangent_basis(in.world, n, in.uv);
    var anisotropy_t = aniso_basis.t;
    var anisotropy_b = aniso_basis.b;
    if (length(anisotropy_direction) > 1e-4) {
        anisotropy_t = normalize(
            aniso_basis.t * anisotropy_direction.x
                + aniso_basis.b * anisotropy_direction.y,
        );
        anisotropy_b = normalize(cross(n, anisotropy_t));
    }

    // ---- 基色与 PBR 系数 ----
    var albedo = m.base_color.rgb;
    var base_sample = vec4<f32>(1.0, 1.0, 1.0, 1.0);
    if (m.flags.x > 0.5) {
        // 贴图是 sRGB 格式，采样时硬件已转成线性；baseColorFactor 在 glTF 里本就是
        // 线性值，两者直接相乘即物理上说的 albedo。
        base_sample = textureSample(base_tex, samp, uv_base);
        albedo = albedo * base_sample.rgb;
    }
    if (m.alpha.x > 0.5) {
        let alpha = clamp(m.base_color.a * base_sample.a, 0.0, 1.0);
        if (alpha < m.alpha.y) {
            discard;
        }
    }
    if (m.alpha.z > 0.5) {
        // alpha < 0.5 作为「跳过色调映射」的标记，供最终 blit 识别 unlit。
        return vec4<f32>(albedo, 0.0);
    }
    var metallic = m.params.x;
    var roughness = clamp(m.params.y, 0.04, 1.0);
    var ao = 1.0;
    if (m.flags.z > 0.5) {
        // glTF 打包 ORM：G = 粗糙度，B = 金属度；R 只有在材质声明了
        // occlusionTexture 时才作为遮蔽（Sponza 的旗帜没有 occlusionTexture，
        // 若强行用 R 会把整面旗的环境光压成 0，背光时发灰）。
        let orm = textureSample(mr_tex, samp, uv_mr);
        roughness = roughness * orm.g;
        metallic = metallic * orm.b;
        if (m.flags2.y > 0.5) {
            ao = orm.r;
        }
    }
    if (m.flags.w > 0.5) {
        metallic = metallic * textureSample(metallic_tex, samp, uv_metallic).r;
    }
    if (m.flags2.x > 0.5) {
        roughness = roughness * textureSample(roughness_tex, samp, uv_roughness).r;
    }
    if (m.flags2.y > 0.5) {
        ao = textureSample(occlusion_tex, samp, uv_occlusion).r;
    }
    metallic = clamp(metallic, 0.0, 1.0);
    roughness = clamp(roughness, 0.04, 1.0);
    // 遮蔽强度：0 = 忽略 AO，1 = 全量。
    let occlusion = mix(1.0, clamp(ao, 0.0, 1.0), clamp(m.params.w, 0.0, 1.0));

    var emissive = max(m.emissive.rgb, vec3<f32>(0.0))
        * select(2.0, max(m.emissive.w, 0.0), m.flags4.y > 0.5);
    if (m.flags2.z > 0.5) {
        emissive = emissive * textureSample(emissive_tex, samp, uv_emissive).rgb;
        // 没有 bloom 通道时，把自发光颜色稍微渗进基色，近似“灯罩/煤火把周围
        // 照亮”的观感；否则热煤只有裂缝发红，和 Sample Viewer 差一截。
        albedo = mix(albedo, emissive, 0.75);
    }

    // ---- 光照：GGX 高光 + Lambert 漫反射 + 环境项 ----
    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 1e-4);
    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let vdh = max(dot(v, h), 0.0);

    // 电介质反射率默认 0.04；KHR_materials_specular 允许改成有色/高动态
    // 反射率（SpecularSilkPouf 用 [10, 0.6, 0] 得到红色丝光高光）。
    let dielectric_f0 = min(vec3<f32>(0.04) * m.specular.yzw, vec3<f32>(1.0)) * m.specular.x;
    let f0 = mix(dielectric_f0, albedo, metallic);
    var irid_factor = 0.0;
    var irid_fresnel = vec3<f32>(0.0);
    if (m.iridescence.x > 0.0 && m.iridescence.w > 0.0) {
        var thickness = m.iridescence.w;
        if (m.flags4.x > 0.5) {
            let thickness_sample = textureSample(
                iridescence_thickness_tex,
                samp,
                in.uv,
            ).g;
            thickness = mix(m.iridescence.z, m.iridescence.w, thickness_sample);
        }
        if (m.flags3.w > 0.5) {
            irid_factor = m.iridescence.x
                * textureSample(iridescence_tex, samp, in.uv).r;
        } else {
            irid_factor = m.iridescence.x;
        }
        irid_factor = clamp(irid_factor, 0.0, 1.0);
        if (thickness > 0.0) {
            irid_fresnel = eval_iridescence(
                1.0,
                max(m.iridescence.y, 1.0),
                ndv,
                thickness,
                f0,
            );
        } else {
            irid_factor = 0.0;
        }
    }
    var diffuse_transmission_factor = clamp(m.diffuse_transmission.x, 0.0, 1.0);
    var diffuse_transmission_color = m.diffuse_transmission.yzw;
    if (m.flags5.y > 0.5) {
        diffuse_transmission_factor *= textureSample(
            diffuse_transmission_tex,
            samp,
            in.uv,
        ).a;
    }
    if (m.flags5.z > 0.5) {
        diffuse_transmission_color *= textureSample(
            diffuse_transmission_color_tex,
            samp,
            in.uv,
        ).rgb;
    }
    diffuse_transmission_factor = clamp(diffuse_transmission_factor, 0.0, 1.0);
    var retroreflection_factor = clamp(m.retroreflection.x, 0.0, 1.0);
    if (m.flags5.w > 0.5) {
        retroreflection_factor *= textureSample(
            retroreflection_tex,
            samp,
            in.uv,
        ).r;
    }
    retroreflection_factor = clamp(retroreflection_factor, 0.0, 1.0);
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / max(PI * denom * denom, 1e-6);
    let f = mix(
        f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vdh, 5.0),
        irid_fresnel,
        irid_factor,
    );
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let g = (ndl / max(ndl * (1.0 - k) + k, 1e-4)) * (ndv / max(ndv * (1.0 - k) + k, 1e-4));
    var spec = d * f * g / max(4.0 * ndl * ndv, 1e-4);
    if (anisotropy_strength > 0.0) {
        spec = specular_ggx_anisotropic(
            a,
            anisotropy_strength,
            n,
            v,
            l,
            h,
            anisotropy_t,
            anisotropy_b,
        ) * f;
    }

    // u.light.w = 光源强度；关闭主光源时传 0，只保留环境/自发光。
    let light_color = vec3<f32>(1.0) * u.light.w;
    let diffuse = albedo * (1.0 - metallic) * (1.0 - diffuse_transmission_factor) * (1.0 / PI);
    var direct_spec = spec;
    if (retroreflection_factor > 0.0) {
        let v_retro = normalize(reflect(-v, n));
        let h_retro = normalize(l + v_retro);
        let ndh_retro = max(dot(n, h_retro), 0.0);
        let vdh_retro = abs(dot(v_retro, h_retro));
        let denom_retro = ndh_retro * ndh_retro * (a2 - 1.0) + 1.0;
        let d_retro = a2 / max(PI * denom_retro * denom_retro, 1e-6);
        let f_retro = f0 + (vec3<f32>(1.0) - f0)
            * pow(clamp(1.0 - vdh_retro, 0.0, 1.0), 5.0);
        let g_retro = (ndl / max(ndl * (1.0 - k) + k, 1e-4))
            * (ndv / max(ndv * (1.0 - k) + k, 1e-4));
        let spec_retro = d_retro * f_retro * g_retro / max(4.0 * ndl * ndv, 1e-4);
        direct_spec = mix(spec, spec_retro, retroreflection_factor);
    }
    let direct_main = (diffuse + direct_spec) * light_color * ndl;
    let diffuse_transmission_direct = diffuse_transmission_color
        * (1.0 - metallic)
        * (1.0 / PI)
        * light_color
        * max(dot(-n, l), 0.0)
        * diffuse_transmission_factor;
    let clearcoat_ndv = max(dot(clearcoat_normal, v), 1e-4);
    let clearcoat_ior = clamp(m.volume.z, 1.0, 2.5);
    let clearcoat_f0 = pow((clearcoat_ior - 1.0) / (clearcoat_ior + 1.0), 2.0);
    let clearcoat_fresnel = clearcoat_f0 + (1.0 - clearcoat_f0)
        * pow(1.0 - clearcoat_ndv, 5.0);
    var clearcoat_direct = clearcoat_spec(clearcoat_normal, v, l, clearcoat_roughness)
        * light_color
        * max(dot(clearcoat_normal, l), 0.0);
    // KHR_lights_punctual：1/d² 衰减 + range 的 (1 - (d/range)^4)^2 截断。
    var point_direct = vec3<f32>(0.0);
    for (var i = 0u; i < 8u; i = i + 1u) {
        if (f32(i) >= u.point_count.x) {
            break;
        }
        let pr = u.point_lights[i].position_range;
        let to_light = pr.xyz - in.world;
        let dist2 = max(dot(to_light, to_light), 1e-4);
        let dist = sqrt(dist2);
        let lp = to_light / dist;
        let point_ndl = max(dot(n, lp), 0.0);
        if (point_ndl > 0.0) {
            var attenuation = 1.0 / dist2;
            if (pr.w > 0.0) {
                let ratio = clamp(dist / pr.w, 0.0, 1.0);
                let window = max(1.0 - pow(ratio, 4.0), 0.0);
                attenuation *= window * window;
            }
            attenuation *= spot_attenuation(u.point_lights[i], to_light);
            // 与 Sample Viewer 的曝光观感对齐：点光源亮度在简单 Reinhard
            // 色调映射下需要约 4 倍补偿，否则光斑偏小、颜色偏灰。
            point_direct += diffuse * u.point_lights[i].color_intensity.rgb * attenuation * point_ndl * 4.0;
            if (clearcoat_factor > 0.0) {
                let cc_ndl = max(dot(clearcoat_normal, lp), 0.0);
                clearcoat_direct += clearcoat_spec(
                    clearcoat_normal,
                    v,
                    lp,
                    clearcoat_roughness,
                ) * u.point_lights[i].color_intensity.rgb * attenuation * cc_ndl * 4.0;
            }
        }
        if (diffuse_transmission_factor > 0.0) {
            let back_ndl = max(dot(-n, lp), 0.0);
            var attenuation = 1.0 / dist2;
            if (pr.w > 0.0) {
                let ratio = clamp(dist / pr.w, 0.0, 1.0);
                let window = max(1.0 - pow(ratio, 4.0), 0.0);
                attenuation *= window * window;
            }
            attenuation *= spot_attenuation(u.point_lights[i], to_light);
            point_direct += diffuse_transmission_color
                * (1.0 - metallic)
                * (1.0 / PI)
                * u.point_lights[i].color_intensity.rgb
                * attenuation
                * back_ndl
                * diffuse_transmission_factor
                * 4.0;
        }
    }
    let direct = direct_main + point_direct + diffuse_transmission_direct;
    // split-sum IBL：漫反射辐照度 + GGX 预过滤高光 + BRDF LUT。
    var r = reflect(-v, n);
    if (anisotropy_strength > 0.0) {
        let anisotropic_tangent = cross(anisotropy_b, v);
        let anisotropic_normal = cross(anisotropic_tangent, anisotropy_b);
        let bend_factor = 1.0 - anisotropy_strength * (1.0 - roughness);
        let bent_normal = normalize(
            mix(
                anisotropic_normal,
                n,
                bend_factor * bend_factor * bend_factor * bend_factor,
            ),
        );
        r = reflect(-v, bent_normal);
    }
    let diffuse_env = mix(
        textureSample(diffuse_env_tex, ibl_sampler, n).rgb * albedo,
        textureSample(diffuse_env_tex, ibl_sampler, -n).rgb
            * diffuse_transmission_color,
        diffuse_transmission_factor,
    );
    var specular_env = textureSampleLevel(
        specular_env_tex,
        ibl_sampler,
        r,
        roughness * 4.0,
    ).rgb;
    if (retroreflection_factor > 0.0) {
        let v_retro = normalize(reflect(-v, n));
        let retro_reflection = reflect(-v_retro, n);
        let retro_env = textureSampleLevel(
            specular_env_tex,
            ibl_sampler,
            retro_reflection,
            roughness * 4.0,
        ).rgb;
        specular_env = mix(specular_env, retro_env, retroreflection_factor);
    }
    let brdf = textureSample(
        brdf_lut_tex,
        ibl_sampler,
        vec2<f32>(clamp(ndv, 0.0, 1.0), clamp(roughness, 0.0, 1.0)),
    ).rg;
    // Fdez-Aguera 多重散射补偿：BDL Fdez-Aguera 2018。
    let ems = 1.0 - (brdf.x + brdf.y);
    let fss_base = f0 * brdf.x + vec3<f32>(brdf.y);
    let f_avg_base = f0 + (vec3<f32>(1.0) - f0) / 21.0;
    let ibl_base = fss_base
        + fss_base * f_avg_base * ems / max(vec3<f32>(1.0) - f_avg_base * ems, vec3<f32>(1e-4));
    let fss_irid = irid_fresnel * brdf.x + vec3<f32>(brdf.y);
    let f_avg_irid = irid_fresnel + (vec3<f32>(1.0) - irid_fresnel) / 21.0;
    let ibl_irid = fss_irid
        + fss_irid * f_avg_irid * ems / max(vec3<f32>(1.0) - f_avg_irid * ems, vec3<f32>(1e-4));
    let ibl_fresnel = mix(ibl_base, ibl_irid, irid_factor);
    // 点光源测试场景保持暗背景；普通资产使用完整环境。
    let env_gain = mix(1.0, 0.25, step(0.5, u.point_count.x));
    // 程序化棚拍环境只有 LDR 亮度。参考截图里的黑漆/清漆靠高光反射辨认，
    // 对低粗糙度高光补足 HDR 动态范围；粗糙漫反射基底层不受影响。
    let hdr_spec_boost = select(1.0, 4.0, u.point_count.x < 0.5);
    let specular_env_gain = env_gain
        * (1.0 + (hdr_spec_boost - 1.0) * (1.0 - smoothstep(0.04, 0.35, roughness)));
    let specular_ibl = specular_env * ibl_fresnel * specular_env_gain;
    let clearcoat_reflect = reflect(-v, clearcoat_normal);
    let clearcoat_env_gain = env_gain
        * (1.0
            + (hdr_spec_boost - 1.0)
                * (1.0 - smoothstep(0.04, 0.35, clearcoat_roughness)));
    let clearcoat_ibl = textureSampleLevel(
        specular_env_tex,
        ibl_sampler,
        clearcoat_reflect,
        clearcoat_roughness * 4.0,
    ).rgb * clearcoat_env_gain;
    // KHR_materials_sheen：掠射角丝光，按 sheenRoughness 做简单像素近似。
    let sheen_lobe = pow(1.0 - ndv, 3.0) * m.sheen.rgb * (1.0 - m.sheen.w * 0.7) * 0.5;
    let diffuse_ibl = diffuse_env * (1.0 - metallic) * occlusion * env_gain;
    let ambient = diffuse_ibl + specular_ibl * occlusion + sheen_lobe;
    // 一点点轮廓光，纯黑背景下更容易看清剪影。
    let rim = pow(1.0 - ndv, 3.0) * 0.02;

    // 自发光略微提亮：样本里的热煤/灯罩在 tone mapping 后比纯 PBR 更亮，
    // 不提这一档红色煤火会显得发灰，热折射少了“热源”。
    var color = direct + ambient + emissive + vec3<f32>(rim, rim, rim);
    // clearcoat 作为最外层介电层，按 (factor × Fresnel) 覆盖底层颜色。
    let clearcoat_weight = clamp(clearcoat_factor * clearcoat_fresnel, 0.0, 1.0);
    color = mix(
        color,
        clearcoat_direct + clearcoat_ibl,
        clearcoat_weight,
    );
    // 场景目标是线性 HDR；色调映射统一放在 tonemap pass / 最终合成。
    return vec4<f32>(color, 1.0);
}

/// 透射 / 体积材质的屏幕空间折射。
///
/// HeatDome 这种材质没有可画的不透明颜色：它是一层折射空气。这里用两套
/// 反向旋转的贴图（normal 制造偏移、thickness 调制强度）采样离屏的不透明场景，
/// 得到热浪效果；比真正做体积散射便宜，但颜色、运动方向和两图干涉关系与
/// KHR_animation_pointer 样本一致。
@fragment
fn fs_transmission(in: VsOut) -> @location(0) vec4<f32> {
    let uv_normal = transform_uv(in.uv, 1u);
    let uv_thickness = transform_uv(in.uv, 7u);
    let normal = textureSample(normal_tex, samp, uv_normal).xyz * 2.0 - vec3<f32>(1.0);
    var thickness = clamp(m.volume.y, 0.0, 1.0);
    if (m.flags2.w > 0.5) {
        // glTF：thicknessTexture 的 G 通道乘 thicknessFactor。
        thickness = clamp(textureSample(thickness_tex, samp, uv_thickness).g * m.volume.y, 0.0, 1.0);
    }

    // transmissionTexture 的 R 通道是透射遮罩：黑色的地方保持基色（例如 logo）。
    let raw_mask = textureSample(transmission_tex, samp, in.uv).r;
    let transmission = clamp(m.volume.x * raw_mask, 0.0, 1.0);

    var n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world);
    if (dot(n, v) < 0.0) {
        n = -n;
    }
    let ior = clamp(m.volume.z, 1.0, 2.5);
    let ior_scale = clamp((ior - 1.0) * 0.7, 0.0, 1.5);
    let strength = (0.006 + thickness * 0.05) * ior_scale;
    let dims = vec2<f32>(textureDimensions(scene_tex));
    let screen = in.clip.xy / dims;
    // 有法线贴图时用贴图制造热浪；没有法线贴图的玻璃球用几何法线，
    // 每个切面折射方向不同，才会出现样本里的多面体玻璃。
    var surface = n.xy;
    if (m.flags.y > 0.5) {
        surface = normal.xy;
    }
    let offset = vec2<f32>(surface.x, -surface.y) * strength;

    // 色散：R/G/B 用不同折射偏移采样；dispersion=0 时三通道重合。
    let spread = (0.01 + clamp(m.volume.w, 0.0, 5.0) * 0.04) * ior_scale;
    let uv_r = clamp(screen + offset * (1.0 + spread), vec2<f32>(0.002), vec2<f32>(0.998));
    let uv_g = clamp(screen + offset, vec2<f32>(0.002), vec2<f32>(0.998));
    let uv_b = clamp(screen + offset * (1.0 - spread), vec2<f32>(0.002), vec2<f32>(0.998));
    let refracted = vec3<f32>(
        textureSample(scene_tex, scene_sampler, uv_r).r,
        textureSample(scene_tex, scene_sampler, uv_g).g,
        textureSample(scene_tex, scene_sampler, uv_b).b,
    );

    var base = m.base_color.rgb;
    if (m.flags.x > 0.5) {
        base = base * textureSample(base_tex, samp, transform_uv(in.uv, 0u)).rgb;
    }
    let ndv = max(dot(n, v), 1e-4);
    let f0 = pow((ior - 1.0) / (ior + 1.0), 2.0);
    let fresnel = f0 + (1.0 - f0) * pow(1.0 - ndv, 5.0);
    let specular = vec3<f32>(fresnel * 0.8 + pow(1.0 - ndv, 4.0) * 0.12);

    // Beer-Lambert 体积吸收：attenuationDistance=0 表示不吸收。
    var absorb = vec3<f32>(1.0);
    let attenuation_distance = m.volume2.z;
    if (attenuation_distance > 1e-4) {
        let path = thickness / attenuation_distance;
        absorb = pow(clamp(m.attenuation_color.rgb, vec3<f32>(0.001), vec3<f32>(1.0)), vec3<f32>(path));
    }

    // 透射区显示折射背景，并用 baseColor 着色（GlassHurricaneCandleHolder 的
    // logo 就在 baseColorTexture 里）；遮罩 0 区保持基色。
    var color = mix(base, refracted * base * absorb, transmission);
    var emissive = m.emissive.rgb
        * select(2.0, max(m.emissive.w, 0.0), m.flags4.y > 0.5);
    if (m.flags2.z > 0.5) {
        emissive = emissive * textureSample(emissive_tex, samp, transform_uv(in.uv, 6u)).rgb;
    }
    color = color + specular + emissive;
    return vec4<f32>(tonemap_pbr_neutral(color), 1.0);
}

/// alphaMode: BLEND 的颜色计算；管线用 ALPHA_BLENDING 且不写深度。
fn alpha_shade(in: VsOut) -> vec4<f32> {
    let uv_base = transform_uv(in.uv, 0u);
    var base = m.base_color;
    if (m.flags.x > 0.5) {
        base = base * textureSample(base_tex, samp, uv_base);
    }
    var n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world);
    if (dot(n, v) < 0.0) {
        n = -n;
    }
    let l = normalize(u.light.xyz);
    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 1e-4);
    let metallic = clamp(m.params.x, 0.0, 1.0);
    let albedo = base.rgb;
    let diffuse = albedo * (1.0 - metallic) / 3.14159265;
    var emissive = m.emissive.rgb
        * select(2.0, max(m.emissive.w, 0.0), m.flags4.y > 0.5);
    if (m.flags2.z > 0.5) {
        emissive = emissive * textureSample(emissive_tex, samp, transform_uv(in.uv, 2u)).rgb;
    }
    let direct = diffuse * vec3<f32>(1.0) * u.light.w * ndl;
    let env_gain = mix(1.0, 0.25, step(0.5, u.point_count.x));
    let ambient = textureSample(diffuse_env_tex, ibl_sampler, n).rgb
        * albedo
        * (1.0 - metallic)
        * env_gain;
    let rim = pow(1.0 - ndv, 3.0) * 0.08;
    var color = direct + ambient + emissive + vec3<f32>(rim, rim, rim);
    return vec4<f32>(color, clamp(base.a, 0.0, 1.0));
}

@fragment
fn fs_alpha(in: VsOut) -> @location(0) vec4<f32> {
    return alpha_shade(in);
}

/// 最终 surface 上的 alpha 混合：同一套着色，但先做色调映射。
@fragment
fn fs_alpha_final(in: VsOut) -> @location(0) vec4<f32> {
    let shaded = alpha_shade(in);
    return vec4<f32>(tonemap_pbr_neutral(shaded.rgb), shaded.a);
}

/// 扩散预通道：只输出散射源颜色 + 覆盖掩码，不在这里做方向光。
/// 模糊在 gfx.rs 的 4 个 pass 里完成，方向光/高光留到合成阶段。
fn scatter_source_color(in: VsOut) -> vec3<f32> {
    let uv_base = transform_uv(in.uv, 0u);
    var albedo = m.base_color.rgb;
    if (m.flags.x > 0.5) {
        albedo = albedo * textureSample(base_tex, samp, uv_base).rgb;
    }

    var ao = 1.0;
    if (m.flags.z > 0.5) {
        ao = textureSample(mr_tex, samp, transform_uv(in.uv, 2u)).r;
    }
    if (m.flags2.y > 0.5) {
        ao = textureSample(occlusion_tex, samp, transform_uv(in.uv, 5u)).r;
    }
    ao = mix(1.0, clamp(ao, 0.0, 1.0), clamp(m.params.w, 0.0, 1.0));

    // multiscatterColorFactor 是多重散射的染色，不是替换 baseColor；
    // 直接 mix(albedo, scatter_color) 会把带贴图的海葵冲成白色。
    let base = albedo;

    var thickness = 0.0;
    if (m.flags2.w > 0.5) {
        thickness = clamp(textureSample(thickness_tex, samp, transform_uv(in.uv, 7u)).r, 0.0, 1.0);
    }
    let thickness_world = clamp(thickness * m.volume.y, 0.0, 1.0);
    var attenuation = mix(
        vec3<f32>(1.0),
        clamp(m.attenuation_color.rgb, vec3<f32>(0.0), vec3<f32>(1.0)),
        clamp(thickness_world * 4.0, 0.0, 1.0),
    );
    if (m.volume2.z > 1e-6) {
        let optical = thickness_world / max(m.volume2.z, 1e-4) * 0.05;
        attenuation = exp(-optical * (vec3<f32>(1.0) - m.attenuation_color.rgb));
    }
    var n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world);
    if (dot(n, v) < 0.0) {
        n = -n;
    }
    // 参考 scatter.frag：前景颜色包含 IBL 与点光源的漫反射。
    var lighting = textureSample(diffuse_env_tex, ibl_sampler, n).rgb;
    for (var i = 0u; i < 8u; i = i + 1u) {
        if (f32(i) >= u.point_count.x) {
            break;
        }
        let pr = u.point_lights[i].position_range;
        let to_light = pr.xyz - in.world;
        let dist2 = max(dot(to_light, to_light), 1e-4);
        let dist = sqrt(dist2);
        let l = to_light / dist;
        var light_attenuation = 1.0 / dist2;
        if (pr.w > 0.0) {
            let ratio = clamp(dist / pr.w, 0.0, 1.0);
            let window = max(1.0 - pow(ratio, 4.0), 0.0);
            light_attenuation *= window * window;
        }
        light_attenuation *= spot_attenuation(u.point_lights[i], to_light);
        lighting += u.point_lights[i].color_intensity.rgb
            * light_attenuation
            * max(dot(n, l), 0.0)
            * (1.0 / PI)
            * 4.0;
    }
    return base * attenuation * ao * lighting;
}

@fragment
fn fs_scatter_source(in: VsOut) -> @location(0) vec4<f32> {
    return vec4<f32>(scatter_source_color(in), 1.0);
}

struct PeelOut {
    @location(0) color: vec4<f32>,
    @location(1) depth: vec4<f32>,
};

struct ScatterFrontOut {
    @location(0) color: vec4<f32>,
    @location(1) depth: vec4<f32>,
};

/// 独立散射 framebuffer：前景颜色 + depth + material ID（alpha）。
@fragment
fn fs_scatter_front(in: VsOut) -> ScatterFrontOut {
    let depth = in.clip.z / max(in.clip.w, 1e-6);
    var out: ScatterFrontOut;
    out.color = vec4<f32>(
        scatter_source_color(in),
        clamp(m.volume2.w / 255.0, 0.0, 1.0),
    );
    out.depth = vec4<f32>(depth, 0.0, 0.0, 1.0);
    return out;
}

/// 单层深度剥离：`prev_depth` 是上一层的深度（第一层绑 1.0）。
/// 丢弃 <= prev 的片元后，深度测试会选出下一层最近表面。
@fragment
fn fs_scatter_peel(in: VsOut) -> PeelOut {
    let depth = in.clip.z / max(in.clip.w, 1e-6);
    let prev = textureLoad(prev_depth, vec2<i32>(in.clip.xy), 0).r;
    if (depth <= prev + 1e-6) {
        discard;
    }
    var out: PeelOut;
    out.color = vec4<f32>(scatter_source_color(in), 1.0);
    out.depth = vec4<f32>(depth, 0.0, 0.0, 1.0);
    return out;
}

/// 扩散合成：把模糊后的散射颜色按几何光照叠回画面，并加上 Fresnel 高光/相干透射。
fn multi_to_single_scatter(strength: f32, color: vec3<f32>, anisotropy: f32) -> vec3<f32> {
    let rho_ms = clamp(color, vec3<f32>(0.0), vec3<f32>(1.0)) * clamp(strength, 0.0, 1.0);
    var s = 4.09712 + 4.20863 * rho_ms
        - sqrt(9.59217 + 41.6808 * rho_ms + 17.7126 * rho_ms * rho_ms);
    s = clamp(s, vec3<f32>(0.0), vec3<f32>(1.0));
    s = select(s, vec3<f32>(1.0), rho_ms == vec3<f32>(0.0));
    let rho_ss = (vec3<f32>(1.0) - s * s)
        / (vec3<f32>(1.0) - vec3<f32>(anisotropy) * s * s);
    return clamp(rho_ss, vec3<f32>(0.0), vec3<f32>(1.0));
}

fn henyey_greenstein(g: f32, cos_theta: f32) -> f32 {
    let g2 = g * g;
    let denom = 1.0 + g2 - 2.0 * g * cos_theta;
    return (1.0 - g2) / (4.0 * PI * pow(max(denom, 1e-5), 1.5));
}

fn burley_setup(radius: vec3<f32>, albedo: vec3<f32>) -> vec3<f32> {
    let s = vec3<f32>(1.9) - albedo + 3.5 * (albedo - vec3<f32>(0.8)) * (albedo - vec3<f32>(0.8));
    return (vec3<f32>(0.25 / PI) * radius) / s;
}

fn burley_eval(d: vec3<f32>, r: vec3<f32>) -> vec3<f32> {
    let exp_r_3 = exp(-r / (vec3<f32>(3.0) * d));
    let exp_r = exp_r_3 * exp_r_3 * exp_r_3;
    return (exp_r + exp_r_3) / (vec3<f32>(4.0) * d);
}

fn reconstruct_world(screen: vec2<f32>, depth: f32) -> vec3<f32> {
    let ndc = vec3<f32>(screen.x * 2.0 - 1.0, screen.y * 2.0 - 1.0, depth * 2.0 - 1.0);
    let clip = u.inv_view_proj * vec4<f32>(ndc, 1.0);
    return clip.xyz / max(clip.w, 1e-6);
}

fn get_subsurface_scattering(
    screen: vec2<f32>,
    dims: vec2<f32>,
    center: vec4<f32>,
) -> vec3<f32> {
    let diffuse_color = max(m.scatter_color.rgb, vec3<f32>(0.0));
    let attenuation_distance = m.volume2.z;
    if (attenuation_distance <= 1e-6) {
        return center.rgb * diffuse_color;
    }
    let anisotropy = clamp(m.volume2.y, -0.99, 0.99);
    let multi_scatter = clamp(m.volume2.x, 0.0, 1.0) * diffuse_color;
    let single_scatter = multi_to_single_scatter(m.volume2.x, diffuse_color, anisotropy);
    let scatter_distance = attenuation_distance
        * mix(multi_scatter, single_scatter, abs(anisotropy));
    let max_color = max(scatter_distance.x, max(scatter_distance.y, scatter_distance.z));
    if (max_color <= 1e-6) {
        return center.rgb * diffuse_color;
    }
    let center_depth = textureLoad(prev_depth, vec2<i32>(screen * dims), 0).r;
    let center_world = reconstruct_world(screen, center_depth);
    let next_world = reconstruct_world(
        screen + vec2<f32>(1.0 / dims.x, 0.0),
        textureLoad(prev_depth, vec2<i32>(screen * dims + vec2<f32>(1.0, 0.0)), 0).r,
    );
    let meters_per_pixel = max(distance(center_world, next_world), 1e-6);
    let max_radius_pixels = max_color / meters_per_pixel;
    if (max_radius_pixels <= 1.0) {
        return center.rgb * diffuse_color;
    }
    let clamped = max(vec3<f32>(u.scatter_params.x), scatter_distance / max_color) * max_color;
    let d = burley_setup(clamped, vec3<f32>(1.0));
    var total_weight = vec3<f32>(0.0);
    var total_diffuse = vec3<f32>(0.0);
    for (var i = 0u; i < 55u; i = i + 1u) {
        var scatter_sample = vec4<f32>(0.0);
        if (i < 28u) {
            scatter_sample = u.scatter_samples_a[i];
        } else {
            scatter_sample = u.scatter_samples_b[i - 28u];
        }
        let radius = scatter_sample.y * max_radius_pixels / dims.x;
        let angle = scatter_sample.x;
        let sample_uv = clamp(
            screen + vec2<f32>(cos(angle) * radius, sin(angle) * radius),
            vec2<f32>(0.0),
            vec2<f32>(1.0),
        );
        let sample = textureSample(scatter_tex, scatter_sampler, sample_uv);
        if (abs(sample.a - center.a) > 0.002) {
            continue;
        }
        let sample_depth = textureLoad(
            prev_depth,
            vec2<i32>(sample_uv * dims),
            0,
        ).r;
        let sample_world = reconstruct_world(sample_uv, sample_depth);
        let weight = burley_eval(d, vec3<f32>(distance(sample_world, center_world)))
            * scatter_sample.z;
        total_weight += weight;
        total_diffuse += weight * sample.rgb;
    }
    return total_diffuse / max(total_weight, vec3<f32>(0.0001)) * diffuse_color;
}

fn get_volume_single_scattering(in: VsOut, n: vec3<f32>, v: vec3<f32>) -> vec3<f32> {
    if m.volume.y <= 0.0 || m.volume2.z <= 1e-6 {
        return vec3<f32>(0.0);
    }
    var thickness = clamp(m.volume.y, 0.0, 1.0);
    if (m.flags2.w > 0.5) {
        thickness = clamp(
            textureSample(thickness_tex, samp, transform_uv(in.uv, 7u)).g * m.volume.y,
            0.0,
            1.0,
        );
    }
    let ior = clamp(m.volume.z, 1.0, 2.5);
    var refracted = refract(-v, n, 1.0 / ior);
    if (dot(refracted, refracted) < 1e-4) {
        refracted = -v;
    }
    refracted = normalize(refracted);
    let sigma_t = -log(
        max(clamp(m.attenuation_color.rgb, vec3<f32>(0.0), vec3<f32>(1.0)), vec3<f32>(1e-4)),
    ) / max(m.volume2.z, 1e-4);
    let sigma_s = sigma_t * multi_to_single_scatter(m.volume2.x, m.scatter_color.rgb, m.volume2.y);
    let step_length = thickness / 16.0;
    var scattered = vec3<f32>(0.0);
    for (var i = 1; i <= 16; i = i + 1) {
        let t = (f32(i) - 0.5) * step_length;
        let sample_pos = in.world + refracted * t;
        var inscatter = vec3<f32>(0.0);
        for (var l = 0u; l < 8u; l = l + 1u) {
            if (f32(l) >= u.point_count.x) {
                break;
            }
            let pr = u.point_lights[l].position_range;
            let to_light = pr.xyz - sample_pos;
            let dist2 = max(dot(to_light, to_light), 1e-4);
            let dist = sqrt(dist2);
            let light_dir = -to_light / dist;
            var attenuation = 1.0 / dist2;
            if (pr.w > 0.0) {
                let ratio = clamp(dist / pr.w, 0.0, 1.0);
                let window = max(1.0 - pow(ratio, 4.0), 0.0);
                attenuation *= window * window;
            }
            attenuation *= spot_attenuation(u.point_lights[l], to_light);
            inscatter += u.point_lights[l].color_intensity.rgb
                * attenuation
                * henyey_greenstein(m.volume2.y, dot(light_dir, v));
        }
        inscatter += textureSample(diffuse_env_tex, ibl_sampler, n).rgb / PI;
        inscatter *= sigma_s;
        let transmittance = exp(-sigma_t * t * 2.0);
        scattered += inscatter * transmittance * step_length;
    }
    return scattered;
}

@fragment
fn fs_scatter_composite(in: VsOut) -> @location(0) vec4<f32> {
    let dims = vec2<f32>(textureDimensions(scene_tex));
    let screen = clamp(in.clip.xy / dims, vec2<f32>(0.002), vec2<f32>(0.998));
    let diffuse = textureSample(scatter_tex, scatter_sampler, screen);

    var n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world);
    let l = normalize(u.light.xyz);
    if (dot(n, v) < 0.0) {
        n = -n;
    }
    if (m.flags.y > 0.5) {
        let sampled = textureSample(normal_tex, samp, transform_uv(in.uv, 1u)).xyz * 2.0 - vec3<f32>(1.0);
        let scaled = vec2<f32>(sampled.x, sampled.y) * m.params.z;
        let nz = sqrt(max(1.0 - dot(scaled, scaled), 0.0));
        let basis = tangent_basis(in.world, n, transform_uv(in.uv, 1u));
        // glTF 法线贴图 +Y 向上，而纹理 V 向下：B 沿 +V，所以 Y 要取反。
        let perturbed = basis.t * scaled.x - basis.b * scaled.y + n * nz;
        if (dot(perturbed, perturbed) > 1e-12) {
            n = normalize(perturbed);
        }
    }

    let ndl = max(dot(n, l), 0.0);
    let ndv = max(dot(n, v), 1e-4);
    let light_gain = u.light.w / 2.4;

    // 参考模型：前景颜色来自 scatter.frag；体积内走 16 步 Henyey-Greenstein
    // 单次散射，表面外再按 Burley 扩散剖面做屏幕空间多重散射。
    let subsurface = get_subsurface_scattering(screen, dims, diffuse);
    let single = get_volume_single_scattering(in, n, v);
    var scattered = subsurface + single;

    // 相干透射：背景/环境透过散射体，带 IOR 偏移和吸收。
    let ior = clamp(m.volume.z, 1.0, 2.5);
    let ior_scale = clamp((ior - 1.0) * 0.6, 0.0, 1.0);
    let strength = 0.004 * ior_scale;
    let offset = vec2<f32>(n.x, -n.y) * strength;
    let transmitted = textureSample(scene_tex, scene_sampler, clamp(screen + offset, vec2<f32>(0.002), vec2<f32>(0.998))).rgb;

    let f0 = pow((ior - 1.0) / (ior + 1.0), 2.0);
    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let vdh = max(dot(v, h), 0.0);
    let roughness = clamp(m.params.y, 0.04, 1.0);
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / max(PI * denom * denom, 1e-6);
    let f = f0 + (1.0 - f0) * pow(1.0 - vdh, 5.0);
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let g = (ndl / max(ndl * (1.0 - k) + k, 1e-4))
        * (ndv / max(ndv * (1.0 - k) + k, 1e-4));
    let spec = min(d * f * g / max(4.0 * ndl * ndv, 1e-4), 8.0) * 1.6 * light_gain;
    let rim = pow(1.0 - ndv, 3.0) * 0.18;

    // 散射前景 alpha 是 material ID，不是覆盖率。
    let mask = 1.0;
    var color = mix(transmitted, scattered + max(m.scatter_color.rgb, vec3<f32>(0.0)) * 0.05, mask);
    color = color + vec3<f32>(spec * 0.9 + rim);
    return vec4<f32>(tonemap_pbr_neutral(color), 1.0);
}
