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

struct Uniforms {
    view_proj: mat4x4<f32>,
    // xyz = 方向光（世界空间，指向光源），w 未用。用 vec4 是为了 16 字节对齐。
    light: vec4<f32>,
    // 相机世界坐标（w 未用）：法线贴图与高光都需要视线方向。
    camera_pos: vec4<f32>,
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
// 全体关节矩阵，按顶点里的索引随机访问。运行时长度数组，容量由缓冲大小决定。
@group(2) @binding(0) var<storage, read> bones: array<mat4x4<f32>>;
// 透射 pass 专用：不透明场景的屏幕颜色。
@group(3) @binding(0) var scene_tex: texture_2d<f32>;
@group(3) @binding(1) var scene_sampler: sampler;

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
        let perturbed = basis.t * scaled.x + basis.b * scaled.y + n * nz;
        if (dot(perturbed, perturbed) > 1e-12) {
            n = normalize(perturbed);
        }
    }

    // ---- 基色与 PBR 系数 ----
    var albedo = m.base_color.rgb;
    if (m.flags.x > 0.5) {
        // 贴图是 sRGB 格式，采样时硬件已转成线性；baseColorFactor 在 glTF 里本就是
        // 线性值，两者直接相乘即物理上说的 albedo。
        albedo = albedo * textureSample(base_tex, samp, uv_base).rgb;
    }
    var metallic = m.params.x;
    var roughness = clamp(m.params.y, 0.04, 1.0);
    var ao = 1.0;
    if (m.flags.z > 0.5) {
        // glTF 打包 ORM：G = 粗糙度，B = 金属度，R = 遮蔽。
        let orm = textureSample(mr_tex, samp, uv_mr);
        roughness = roughness * orm.g;
        metallic = metallic * orm.b;
        ao = orm.r;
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

    var emissive = max(m.emissive.rgb, vec3<f32>(0.0));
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

    // 电介质反射率固定 0.04，金属用基色当 F0。
    let f0 = mix(vec3<f32>(0.04), albedo, metallic);
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / max(PI * denom * denom, 1e-6);
    let f = f0 + (vec3<f32>(1.0) - f0) * pow(1.0 - vdh, 5.0);
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let g = (ndl / max(ndl * (1.0 - k) + k, 1e-4)) * (ndv / max(ndv * (1.0 - k) + k, 1e-4));
    let spec = d * f * g / max(4.0 * ndl * ndv, 1e-4);

    // 方向光强度 2.4：与上一版的观感接近（那版是 0.65 * NdotL 的固定照明）。
    let light_color = vec3<f32>(1.0) * 2.4;
    let diffuse = albedo * (1.0 - metallic) * (1.0 / PI);
    let direct = (diffuse + spec) * light_color * ndl;
    // 环境项给到 0.35：纯方向光下背光面全是死黑，资产细节看不出来；被 AO 压暗。
    let ambient = albedo * (1.0 - metallic) * 0.35 * occlusion;
    // 一点点轮廓光，纯黑背景下更容易看清剪影。
    let rim = pow(1.0 - ndv, 3.0) * 0.10;

    // 自发光略微提亮：样本里的热煤/灯罩在 tone mapping 后比纯 PBR 更亮，
    // 不提这一档红色煤火会显得发灰，热折射少了“热源”。
    var color = direct + ambient + emissive * 2.0 + vec3<f32>(rim, rim, rim);
    // 轻量色调映射：高光不至于爆成一片白；emissive 很强时也还能看出形状。
    color = color / (color + vec3<f32>(1.0));
    // alpha 恒为 1：本刀不做透明排序，半透明资产按不透明画（只取它的颜色）。
    return vec4<f32>(color, 1.0);
}

/// 透射 / 体积材质的屏幕空间折射。
///
/// HeatDome 这种材质没有可画的不透明颜色：它是一层折射空气。这里用两套
/// 反向旋转的贴图（normal 制造偏移、thickness 调制强度）采样离屏的不透明场景，
/// 得到热浪效果；比真正做体积散射便宜，但颜色、运动方向和两图干涉关系与
/// KHR_animation_pointer 样本一致。
/// `KHR_materials_scatter` 的薄壁/体积散射近似。
///
/// 没有做真正的次表面散射积分（那需要深度剥离/扩散剖面），这里按 glTF 草稿的
/// 语义把 transmission 能量拆成「相干折射」和「散射」两部分：
/// - scatterStrength 决定散射占比；
/// - multiscatterColor 提供散射颜色（与 baseColor 独立）；
/// - attenuationColor / attenuationDistance / thickness 做 Beer-Lambert 吸收；
/// - scatterAnisotropy 让前向/后向散射比例可调；
/// - IOR 控制折射偏移与 Fresnel 高光。
/// ScatteringSkull 的目标是「磨砂玻璃头骨」，这个近似能得到青色透光体积和柔和高光。
fn scatter_shading(in: VsOut, uv_normal: vec2<f32>, thickness: f32) -> vec4<f32> {
    var n = normalize(in.normal);
    let v = normalize(u.camera_pos.xyz - in.world);
    let l = normalize(u.light.xyz);
    if (dot(n, v) < 0.0) {
        n = -n;
    }

    if (m.flags.y > 0.5) {
        let sampled = textureSample(normal_tex, samp, uv_normal).xyz * 2.0 - vec3<f32>(1.0);
        let scaled = vec2<f32>(sampled.x, sampled.y) * m.params.z;
        let nz = sqrt(max(1.0 - dot(scaled, scaled), 0.0));
        let basis = tangent_basis(in.world, n, uv_normal);
        let perturbed = basis.t * scaled.x + basis.b * scaled.y + n * nz;
        if (dot(perturbed, perturbed) > 1e-12) {
            n = normalize(perturbed);
        }
    }

    let uv_base = transform_uv(in.uv, 0u);
    var albedo = m.base_color.rgb;
    if (m.flags.x > 0.5) {
        albedo = albedo * textureSample(base_tex, samp, uv_base).rgb;
    }

    var roughness = clamp(m.params.y, 0.04, 1.0);
    var ao = 1.0;
    if (m.flags.z > 0.5) {
        let orm = textureSample(mr_tex, samp, transform_uv(in.uv, 2u));
        roughness = roughness * orm.g;
        ao = orm.r;
    }
    if (m.flags2.y > 0.5) {
        ao = textureSample(occlusion_tex, samp, transform_uv(in.uv, 5u)).r;
    }
    let occlusion = mix(1.0, clamp(ao, 0.0, 1.0), clamp(m.params.w, 0.0, 1.0));

    let scatter_strength = clamp(m.volume2.x, 0.0, 1.0);
    let scatter_color = max(m.scatter_color.rgb, vec3<f32>(0.0));
    let base_color = mix(albedo, scatter_color, scatter_strength);

    // 几何厚度：thicknessFactor × thicknessTexture（贴图值 0..1）。
    let thickness_world = clamp(thickness * m.volume.y, 0.0, 1.0);
    var absorption = mix(
        vec3<f32>(1.0),
        clamp(m.attenuation_color.rgb, vec3<f32>(0.0), vec3<f32>(1.0)),
        clamp(thickness_world * 4.0, 0.0, 1.0),
    );
    if (m.volume2.z > 1e-6) {
        // 0.05 是预览用的经验缩放：按真实 attenuationDistance 直接算，0.2m 的
        // 头骨在 1.7cm 吸收距离下会接近全黑，和官方磨砂玻璃观感不符。
        let optical = thickness_world / max(m.volume2.z, 1e-4) * 0.05;
        absorption = exp(-optical * (vec3<f32>(1.0) - m.attenuation_color.rgb));
    }

    // 漫反射用原始 ndl（允许背面接收前向散射）；高光必须截到非负，否则
    // 眼睛/牙缝的擦边像素会出现负的 spec，表现为黑边和亮斑。
    let ndl_raw = dot(n, l);
    let ndl = max(ndl_raw, 0.0);
    let ndv = max(dot(n, v), 1e-4);
    // 对比度优先：背光面留一点前向散射，但不要用大 wrap 把阴影抹平。
    let wrap = clamp((ndl_raw + 0.15) / 1.15, 0.0, 1.0);
    let back = pow(clamp(dot(-n, l), 0.0, 1.0), 1.5);
    let anisotropy = clamp(m.volume2.y, -0.99, 0.99);
    let back_weight = 0.5 + 0.5 * anisotropy;
    let scatter_light = base_color
        * (0.18 + 0.70 * wrap + 0.40 * back * back_weight)
        * occlusion * 2.4;
    let ambient = scatter_color * (0.05 + 0.04 * occlusion);

    // 相干透射：采样离屏场景，带轻微 IOR 折射和色散分离。
    let dims = vec2<f32>(textureDimensions(scene_tex));
    let screen = in.clip.xy / dims;
    let ior = clamp(m.volume.z, 1.0, 2.5);
    let ior_scale = clamp((ior - 1.0) * 0.6, 0.0, 1.0);
    let strength = (0.004 + thickness * 0.03) * ior_scale;
    let offset = vec2<f32>(n.x, -n.y) * strength;
    let dispersion = clamp(m.volume.w, 0.0, 1.0) * 0.012;
    let uv_r = clamp(screen + offset * (1.0 + dispersion), vec2<f32>(0.002), vec2<f32>(0.998));
    let uv_g = clamp(screen + offset, vec2<f32>(0.002), vec2<f32>(0.998));
    let uv_b = clamp(screen + offset * (1.0 + dispersion * 2.0), vec2<f32>(0.002), vec2<f32>(0.998));
    let transmitted = vec3<f32>(
        textureSample(scene_tex, scene_sampler, uv_r).r,
        textureSample(scene_tex, scene_sampler, uv_g).g,
        textureSample(scene_tex, scene_sampler, uv_b).b,
    ) * absorption;

    // Fresnel 高光：IOR 1.38 的 F0 约 0.025，边缘更亮。
    let f0 = pow((ior - 1.0) / (ior + 1.0), 2.0);
    let h = normalize(l + v);
    let ndh = max(dot(n, h), 0.0);
    let vdh = max(dot(v, h), 0.0);
    let a = roughness * roughness;
    let a2 = a * a;
    let denom = ndh * ndh * (a2 - 1.0) + 1.0;
    let d = a2 / max(PI * denom * denom, 1e-6);
    let f = f0 + (1.0 - f0) * pow(1.0 - vdh, 5.0);
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    let g = (ndl / max(ndl * (1.0 - k) + k, 1e-4))
        * (ndv / max(ndv * (1.0 - k) + k, 1e-4));
    // 上界防止掠射角的 D/G 爆出孤立白点。
    let spec = min(d * f * g / max(4.0 * ndl * ndv, 1e-4), 8.0) * 1.6;
    let rim = pow(1.0 - ndv, 3.0) * 0.18;

    var color = mix(transmitted, scatter_light, scatter_strength) + ambient;
    color = color + vec3<f32>(spec * 0.9 + rim);
    // 青色散射在 ACES/Reinhard 后容易发灰，轻推一下饱和度，接近官方磨砂玻璃。
    let luma = dot(color, vec3<f32>(0.2126, 0.7152, 0.0722));
    color = max(mix(vec3<f32>(luma), color, 1.35), vec3<f32>(0.0));
    color = color / (color + vec3<f32>(1.0));
    return vec4<f32>(color, 1.0);
}

@fragment
fn fs_transmission(in: VsOut) -> @location(0) vec4<f32> {
    let uv_normal = transform_uv(in.uv, 1u);
    let uv_thickness = transform_uv(in.uv, 7u);
    let normal = textureSample(normal_tex, samp, uv_normal).xyz * 2.0 - vec3<f32>(1.0);
    var thickness = 0.0;
    if (m.flags2.w > 0.5) {
        thickness = clamp(textureSample(thickness_tex, samp, uv_thickness).r, 0.0, 1.0);
    }
    if (m.volume2.x > 1e-4) {
        return scatter_shading(in, uv_normal, thickness);
    }
    // 偏移以屏幕比例计；0.004 是极轻的底噪，thickness 让中心热浪明显、边缘收敛。
    let strength = 0.010 + thickness * (0.045 + clamp(m.volume.y * 10.0, 0.0, 1.0) * 0.045);
    let dims = vec2<f32>(textureDimensions(scene_tex));
    let screen = in.clip.xy / dims;
    // 屏幕 y 向下、切线空间 y 向上，所以 y 取反；越界一律夹到边缘。
    let offset = vec2<f32>(normal.x, -normal.y) * strength;
    let refracted = textureSample(
        scene_tex,
        scene_sampler,
        clamp(screen + offset, vec2<f32>(0.002), vec2<f32>(0.998)),
    );
    return vec4<f32>(refracted.rgb, 1.0);
}
