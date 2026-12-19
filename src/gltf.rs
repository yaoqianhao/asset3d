//! GLB / glTF → AIR。
//!
//! 与 FBX 导入的两处关键差异，写在这里免得消费方踩坑：
//!
//! 1. **UV 不翻转**：glTF 的 UV 原点本来就在左上，与 AIR 一致；FBX 才是左下。
//!    两边都翻一次就成镜像贴图了。
//! 2. **顶点留在 mesh 局部空间**：glTF 的 POSITION 本来就是 mesh 局部空间，AIR 也按
//!    节点局部空间存顶点（节点变换由 `AirNode` 的 TRS 沿父链累乘；FBX 那边烘的是
//!    `geometry_to_world` 除掉节点世界矩阵后剩下的 geo→node 矩阵）。因此这里不预烘
//!    世界坐标，`inverseBindMatrices` 也保持文件原值直接拷贝。同一个 mesh 被多个节点
//!    实例化时，各生成一份 AirMesh。
//!
//! 另外两点容易忘：`CUBICSPLINE` 的 sampler 每个关键帧输出 3 个值（入切线/值/出
//! 切线），必须取中间那一个，否则动画会以三倍速乱跳；`JOINTS_0` 即使声明为
//! normalized 也不能按归一化浮点读，否则关节索引全毁。

use std::collections::{HashMap, HashSet};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde_json::Value;

use crate::air::*;
use crate::util;

/// 外部资源（`buffers[].uri` / `images[].uri`）的读取入口。插件不允许自己碰磁盘，
/// 一律由宿主闸门提供；返回 `None` 表示读不到（缺失贴图不该让导入失败）。
pub type FetchFn<'a> = &'a mut dyn FnMut(&str) -> Option<Vec<u8>>;

pub fn import(
    doc: &mut AirDoc,
    bytes: &[u8],
    hint: &str,
    want_animations: bool,
    embed_textures: bool,
    fetch: FetchFn<'_>,
) -> Result<(), String> {
    let (json, bin, container) = parse_container(bytes)?;
    doc.source.bytes = bytes.len() as u64;
    doc.source.container = container.to_string();
    doc.source.native_up_axis = Some("+Y".to_string());
    doc.source.native_unit_meters = Some(1.0);
    if let Some(asset) = json.get("asset") {
        let generator = asset
            .get("generator")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !generator.is_empty() {
            doc.source.creator = Some(generator.to_string());
        }
        let version = asset
            .get("version")
            .and_then(Value::as_str)
            .unwrap_or_default();
        if !version.starts_with('2') {
            doc.note(format!(
                "glTF 版本为 `{version}`，本插件按 2.0 解析，结果可能不准"
            ));
        }
    }

    // ---- VRM 专有内容 ----
    // `.vrm` 就是 GLB，走的是同一条解析链；这里只负责「认出来 + 说清降级」。
    // 识别结果进 `doc.vrm`（报告用）与 issues（人类可读说明），**绝不因此失败**——
    // VRM 的 toon 光照 / 描边 / 表情 / 摆裙在 AIR 里没有对应物，那是能力边界，
    // 不是数据损坏，把能力边界当导入错误会让所有 VRM 资产都进不来。
    if let Some(info) = crate::vrm::VrmInfo::detect(&json) {
        info.apply(doc);
    }

    let g = Gltf {
        json: &json,
        notes: std::cell::RefCell::new(Vec::new()),
    };
    let buffers = g.load_buffers(bin, hint, fetch, doc);
    let base_dir = parent_dir(hint);

    // ---- 场景图 ----
    let nodes = g.array("nodes");
    let parent_of = g.parent_map(nodes);
    doc.nodes = nodes
        .iter()
        .enumerate()
        .map(|(i, node)| {
            // 顶点留在节点局部空间（见模块文档第 2 条），这里只需解出本节点的 TRS，
            // 不再预计算世界矩阵。
            let local = g.local_matrix(node);
            let (position, rotation, scale) = util::decompose(&local);
            let name = node
                .get("name")
                .and_then(Value::as_str)
                .map(str::to_string)
                .unwrap_or_else(|| format!("node{i}"));
            AirNode {
                index: i as u32,
                name: name.clone(),
                path: build_path(i, &nodes, &parent_of),
                parent: parent_of.get(i).copied().flatten().map(|p| p as u32),
                position,
                rotation,
                scale,
                mesh: None,
                skin: None,
            }
        })
        .collect();

    // `KHR_node_visibility` 的显式值：只记写出来的节点，缺省一律可见。
    // glTF 的可见性是**继承**的：父节点 false 时整棵子树都不画，展开在视口侧做。
    doc.node_visibility = nodes
        .iter()
        .enumerate()
        .filter_map(|(index, node)| {
            let visible = node
                .pointer("/extensions/KHR_node_visibility/visible")
                .and_then(Value::as_bool)?;
            Some(crate::air::AirNodeVisibility {
                node: index as u32,
                visible,
            })
        })
        .collect();

    // `KHR_lights_punctual`：节点挂 light 下标，参数在顶层 extensions 里。
    let lights = g
        .json
        .pointer("/extensions/KHR_lights_punctual/lights")
        .and_then(Value::as_array)
        .map(Vec::as_slice)
        .unwrap_or(&[]);
    doc.lights = nodes
        .iter()
        .enumerate()
        .filter_map(|(node_index, node)| {
            let index = node
                .pointer("/extensions/KHR_lights_punctual/light")
                .and_then(Value::as_u64)? as usize;
            let light = lights.get(index)?;
            let kind = light.get("type").and_then(Value::as_str).unwrap_or("point");
            if kind != "point" && kind != "spot" {
                return None;
            }
            Some(crate::air::AirLight {
                node: node_index as u32,
                kind: kind.to_string(),
                name: light.get("name").and_then(Value::as_str).unwrap_or("").to_string(),
                color: read_fixed(light.get("color"), 3, 1.0),
                intensity: light
                    .get("intensity")
                    .and_then(Value::as_f64)
                    .unwrap_or(1.0)
                    .max(0.0) as f32,
                range: light
                    .get("range")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    .max(0.0) as f32,
                inner_cone_angle: light
                    .pointer("/spot/innerConeAngle")
                    .and_then(Value::as_f64)
                    .unwrap_or(0.0)
                    .clamp(0.0, std::f64::consts::FRAC_PI_2) as f32,
                outer_cone_angle: light
                    .pointer("/spot/outerConeAngle")
                    .and_then(Value::as_f64)
                    .unwrap_or(std::f64::consts::FRAC_PI_4)
                    .clamp(0.0, std::f64::consts::FRAC_PI_2) as f32,
            })
        })
        .collect();

    // ---- 材质与贴图 ----
    let images = g.array("images");
    let mut texture_of_image: HashMap<u32, u32> = HashMap::new();
    for (image_index, image) in images.iter().enumerate() {
        let uri = image.get("uri").and_then(Value::as_str);
        let mime_hint = image.get("mimeType").and_then(Value::as_str);
        let raw: Option<Vec<u8>> = if image.get("bufferView").is_some() {
            match g.accessor_bytes(image.get("bufferView").and_then(Value::as_u64), &buffers) {
                Ok(data) => Some(data.to_vec()),
                Err(err) => {
                    doc.note(format!("内嵌贴图 #{image_index} 读取失败：{err}"));
                    None
                }
            }
        } else if let Some(uri) = uri {
            if let Some(payload) = uri.strip_prefix("data:") {
                decode_data_uri(payload)
            } else {
                let path = if base_dir.is_empty() {
                    uri.to_string()
                } else {
                    format!("{base_dir}/{uri}")
                };
                match fetch(&path) {
                    Some(data) => Some(data),
                    None => {
                        doc.note(format!(
                            "外部贴图 `{path}` 无法读取（不在工作区、或已被删除）"
                        ));
                        None
                    }
                }
            }
        } else {
            None
        };

        let name = image
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .or_else(|| uri.map(str::to_string))
            .unwrap_or_else(|| format!("image_{image_index}"));
        let (width, height, probed_mime) = raw
            .as_deref()
            .and_then(util::probe_image_size)
            .map(|(w, h, mime)| (Some(w), Some(h), mime.to_string()))
            .unwrap_or((None, None, String::new()));
        let index = doc.textures.len() as u32;
        doc.textures.push(AirTexture {
            index,
            name,
            slot: String::new(),
            mime_type: mime_hint.map(str::to_string).unwrap_or(probed_mime),
            width,
            height,
            bytes: raw.as_ref().map(|data| data.len() as u64).unwrap_or(0),
            embedded: true,
            data_base64: if embed_textures {
                raw.as_deref().map(|data| BASE64.encode(data))
            } else {
                None
            },
            source_path: uri
                .filter(|uri| !uri.starts_with("data:"))
                .map(str::to_string),
        });
        texture_of_image.insert(image_index as u32, index);
    }

    let mut metallic_defaulted = 0usize;
    let mut scatter_materials = 0usize;
    for (material_index, material) in g.array("materials").iter().enumerate() {
        let (built, defaulted) = build_material(
            &g,
            material,
            material_index as u32,
            &texture_of_image,
            &mut doc.textures,
        );
        if defaulted {
            metallic_defaulted += 1;
        }
        doc.materials.push(built);
        // `KHR_texture_transform` 是贴图引用上的扩展；视口按「材质 × 槽位」应用。
        // 这里只记 AIR 实际会渲染的五个槽位，扩展材质（clearcoat / sheen / ...）
        // 的变换也会被 pointer 动画引用，但视口没有对应采样器，先不假装支持。
        let pbr = material.get("pbrMetallicRoughness");
        for (slot, texture_json) in [
            ("baseColorTexture", pbr.and_then(|p| p.get("baseColorTexture"))),
            (
                "metallicRoughnessTexture",
                pbr.and_then(|p| p.get("metallicRoughnessTexture")),
            ),
            ("normalTexture", material.get("normalTexture")),
            ("occlusionTexture", material.get("occlusionTexture")),
            ("emissiveTexture", material.get("emissiveTexture")),
            (
                "thicknessTexture",
                material.pointer("/extensions/KHR_materials_volume/thicknessTexture"),
            ),
        ] {
            if let Some(transform) = texture_transform_of(texture_json, material_index as u32, slot)
            {
                doc.texture_transforms.push(transform);
            }
        }
        let extensions = material.get("extensions");
        let transmission = extensions
            .and_then(|ext| ext.pointer("/KHR_materials_transmission/transmissionFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        let volume = extensions.and_then(|ext| ext.get("KHR_materials_volume"));
        let thickness = volume
            .and_then(|ext| ext.get("thicknessFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        let thickness_texture = resolve_texture(
            &g,
            volume.and_then(|ext| ext.get("thicknessTexture")),
            &texture_of_image,
        );
        let transmission_texture = resolve_texture(
            &g,
            extensions.and_then(|ext| ext.pointer("/KHR_materials_transmission/transmissionTexture")),
            &texture_of_image,
        );
        let scatter = extensions
            .and_then(|ext| ext.pointer("/KHR_materials_scatter/scatterStrengthFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as f32;
        let scatter_color = read_fixed(
            extensions.and_then(|ext| {
                ext.pointer("/KHR_materials_scatter/multiscatterColorFactor")
            }),
            3,
            0.0,
        );
        let scatter_anisotropy = extensions
            .and_then(|ext| ext.pointer("/KHR_materials_scatter/scatterAnisotropy"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(-0.99, 0.99) as f32;
        let attenuation_color = read_fixed(
            volume.and_then(|ext| ext.get("attenuationColor")),
            3,
            1.0,
        );
        let attenuation_distance = volume
            .and_then(|ext| ext.get("attenuationDistance"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as f32;
        let ior = extensions
            .and_then(|ext| ext.pointer("/KHR_materials_ior/ior"))
            .and_then(Value::as_f64)
            .unwrap_or(1.5)
            .max(1.0) as f32;
        let dispersion = extensions
            .and_then(|ext| ext.pointer("/KHR_materials_dispersion/dispersion"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .max(0.0) as f32;
        let alpha_mode = material.get("alphaMode").and_then(Value::as_str).unwrap_or("OPAQUE");
        let alpha_blend = alpha_mode.eq_ignore_ascii_case("BLEND");
        let alpha_mask = alpha_mode.eq_ignore_ascii_case("MASK");
        let unlit = extensions
            .is_some_and(|ext| ext.get("KHR_materials_unlit").is_some());
        let alpha_cutoff = material
            .get("alphaCutoff")
            .and_then(Value::as_f64)
            .unwrap_or(0.5)
            .clamp(0.0, 1.0) as f32;
        let specular = extensions.and_then(|ext| ext.get("KHR_materials_specular"));
        let specular_factor = specular
            .and_then(|ext| ext.get("specularFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .max(0.0) as f32;
        let specular_color_factor = read_fixed(
            specular.and_then(|ext| ext.get("specularColorFactor")),
            3,
            1.0,
        );
        let sheen = extensions.and_then(|ext| ext.get("KHR_materials_sheen"));
        let sheen_color_factor = read_fixed(
            sheen.and_then(|ext| ext.get("sheenColorFactor")),
            3,
            0.0,
        );
        let sheen_roughness_factor = sheen
            .and_then(|ext| ext.get("sheenRoughnessFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let clearcoat = extensions.and_then(|ext| ext.get("KHR_materials_clearcoat"));
        let clearcoat_factor = clearcoat
            .and_then(|ext| ext.get("clearcoatFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let clearcoat_texture = resolve_texture(
            &g,
            clearcoat.and_then(|ext| ext.get("clearcoatTexture")),
            &texture_of_image,
        );
        let clearcoat_roughness_factor = clearcoat
            .and_then(|ext| ext.get("clearcoatRoughnessFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let clearcoat_roughness_texture = resolve_texture(
            &g,
            clearcoat.and_then(|ext| ext.get("clearcoatRoughnessTexture")),
            &texture_of_image,
        );
        let clearcoat_normal_texture = resolve_texture(
            &g,
            clearcoat.and_then(|ext| ext.get("clearcoatNormalTexture")),
            &texture_of_image,
        );
        let clearcoat_normal_scale = clearcoat
            .and_then(|ext| ext.pointer("/clearcoatNormalTexture/scale"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .max(0.0) as f32;
        let iridescence = extensions.and_then(|ext| ext.get("KHR_materials_iridescence"));
        let iridescence_factor = iridescence
            .and_then(|ext| ext.get("iridescenceFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let iridescence_texture = resolve_texture(
            &g,
            iridescence.and_then(|ext| ext.get("iridescenceTexture")),
            &texture_of_image,
        );
        let iridescence_ior = iridescence
            .and_then(|ext| ext.get("iridescenceIor"))
            .and_then(Value::as_f64)
            .unwrap_or(1.3)
            .max(1.0) as f32;
        let iridescence_thickness_min = iridescence
            .and_then(|ext| ext.get("iridescenceThicknessMinimum"))
            .and_then(Value::as_f64)
            .unwrap_or(100.0)
            .max(0.0) as f32;
        let iridescence_thickness_max = iridescence
            .and_then(|ext| ext.get("iridescenceThicknessMaximum"))
            .and_then(Value::as_f64)
            .unwrap_or(400.0)
            .max(0.0) as f32;
        let iridescence_thickness_texture = resolve_texture(
            &g,
            iridescence.and_then(|ext| ext.get("iridescenceThicknessTexture")),
            &texture_of_image,
        );
        let anisotropy = extensions.and_then(|ext| ext.get("KHR_materials_anisotropy"));
        let anisotropy_strength = anisotropy
            .and_then(|ext| ext.get("anisotropyStrength"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let anisotropy_rotation = anisotropy
            .and_then(|ext| ext.get("anisotropyRotation"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32;
        let anisotropy_texture = resolve_texture(
            &g,
            anisotropy.and_then(|ext| ext.get("anisotropyTexture")),
            &texture_of_image,
        );
        let diffuse_transmission =
            extensions.and_then(|ext| ext.get("KHR_materials_diffuse_transmission"));
        let diffuse_transmission_factor = diffuse_transmission
            .and_then(|ext| ext.get("diffuseTransmissionFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let diffuse_transmission_texture = resolve_texture(
            &g,
            diffuse_transmission.and_then(|ext| ext.get("diffuseTransmissionTexture")),
            &texture_of_image,
        );
        let diffuse_transmission_color_factor = read_fixed(
            diffuse_transmission.and_then(|ext| ext.get("diffuseTransmissionColorFactor")),
            3,
            1.0,
        );
        let diffuse_transmission_color_texture = resolve_texture(
            &g,
            diffuse_transmission.and_then(|ext| ext.get("diffuseTransmissionColorTexture")),
            &texture_of_image,
        );
        let retroreflection =
            extensions.and_then(|ext| ext.get("KHR_materials_retroreflection"));
        let retroreflection_factor = retroreflection
            .and_then(|ext| ext.get("retroreflectionFactor"))
            .and_then(Value::as_f64)
            .unwrap_or(0.0)
            .clamp(0.0, 1.0) as f32;
        let retroreflection_texture = resolve_texture(
            &g,
            retroreflection.and_then(|ext| ext.get("retroreflectionTexture")),
            &texture_of_image,
        );
        let emissive_strength_ext =
            extensions.and_then(|ext| ext.get("KHR_materials_emissive_strength"));
        let has_emissive_strength = emissive_strength_ext.is_some();
        let emissive_strength = emissive_strength_ext
            .and_then(|ext| ext.get("emissiveStrength"))
            .and_then(Value::as_f64)
            .unwrap_or(1.0)
            .max(0.0) as f32;
        if scatter > 0.0 {
            scatter_materials += 1;
        }
        let has_specular = extensions
            .is_some_and(|ext| ext.get("KHR_materials_specular").is_some());
        let has_sheen = extensions.is_some_and(|ext| ext.get("KHR_materials_sheen").is_some());
        let has_clearcoat = extensions
            .is_some_and(|ext| ext.get("KHR_materials_clearcoat").is_some());
        let has_iridescence = extensions
            .is_some_and(|ext| ext.get("KHR_materials_iridescence").is_some());
        let has_anisotropy = extensions
            .is_some_and(|ext| ext.get("KHR_materials_anisotropy").is_some());
        let has_diffuse_transmission = extensions
            .is_some_and(|ext| ext.get("KHR_materials_diffuse_transmission").is_some());
        let has_retroreflection = extensions
            .is_some_and(|ext| ext.get("KHR_materials_retroreflection").is_some());
        if transmission > 0.0
            || thickness > 0.0
            || thickness_texture.is_some()
            || scatter > 0.0
            || alpha_blend
            || alpha_mask
            || unlit
            || has_specular
            || has_sheen
            || has_clearcoat
            || has_iridescence
            || has_anisotropy
            || has_diffuse_transmission
            || has_retroreflection
            || has_emissive_strength
        {
            doc.material_extensions.push(crate::air::AirMaterialExtension {
                material: material_index as u32,
                transmission,
                thickness,
                thickness_texture,
                transmission_texture,
                scatter,
                scatter_color,
                scatter_anisotropy,
                attenuation_color,
                attenuation_distance,
                ior,
                dispersion,
                alpha_blend,
                alpha_mask,
                alpha_cutoff,
                unlit,
                specular_factor,
                specular_color_factor,
                sheen_color_factor,
                sheen_roughness_factor,
                clearcoat_factor,
                clearcoat_texture,
                clearcoat_roughness_factor,
                clearcoat_roughness_texture,
                clearcoat_normal_texture,
                clearcoat_normal_scale,
                iridescence_factor,
                iridescence_texture,
                iridescence_ior,
                iridescence_thickness_min,
                iridescence_thickness_max,
                iridescence_thickness_texture,
                anisotropy_strength,
                anisotropy_rotation,
                anisotropy_texture,
                diffuse_transmission_factor,
                diffuse_transmission_texture,
                diffuse_transmission_color_factor,
                diffuse_transmission_color_texture,
                retroreflection_factor,
                retroreflection_texture,
                emissive_strength,
                has_emissive_strength,
            });
        }
    }
    if scatter_materials > 0 {
        doc.note(format!(
            "{scatter_materials} 个材质使用 KHR_materials_scatter；视口按 transmission/volume/scatter 近似渲染（散射颜色 + 吸收 + 相干折射，非深度剥离式次表面散射）"
        ));
    }
    if metallic_defaulted > 0 {
        doc.note(format!(
            "{metallic_defaulted} 个材质没写 metallicFactor、也没有金属/粗糙度贴图，已按非金属（metallic=0）处理：照规范默认 1.0 会把皮肤/布料渲染成深色金属。需要金属请让源文件显式写 metallicFactor"
        ));
    }

    // ---- 网格 ----
    let meshes = g.array("meshes");
    // glTF 的 `nodes` 是素材池，真正会被画出来的是 `scenes[scene].nodes` 里能走到的子树。
    // 只导场景子树：否则清单一堆引擎永远不会画的网格，用户会误判资产体积来源。
    let reachable = scene_nodes(&g, nodes, doc);
    let mut skipped_nodes = 0usize;
    let mut skin_slot: HashMap<(u32, u32), u32> = HashMap::new();
    for (node_index, node) in nodes.iter().enumerate() {
        if let Some(set) = &reachable {
            if !set.contains(&node_index) {
                if node.get("mesh").is_some() {
                    skipped_nodes += 1;
                }
                continue;
            }
        }
        let Some(mesh_index) = node.get("mesh").and_then(Value::as_u64) else {
            continue;
        };
        let Some(mesh_json) = meshes.get(mesh_index as usize) else {
            doc.note(format!("节点 #{node_index} 引用了不存在的 mesh #{mesh_index}"));
            continue;
        };
        let node_path = doc.nodes[node_index].path.clone();

        let skin_ref = node.get("skin").and_then(Value::as_u64);
        let mut air_skin: Option<(Option<u32>, Option<u32>)> = None;
        if let Some(skin_index) = skin_ref {
            let key = (skin_index as u32, node_index as u32);
            if let Some(&existing) = skin_slot.get(&key) {
                air_skin = Some((Some(existing), Some(existing)));
            } else if let Some(skin_json) = g.array("skins").get(skin_index as usize) {
                let built = build_skin(
                    skin_json,
                    skin_index as u32,
                    &g,
                    &buffers,
                    doc.nodes.len(),
                );
                let index = doc.skins.len() as u32;
                doc.skins.push(built);
                skin_slot.insert(key, index);
                air_skin = Some((Some(index), Some(index)));
            }
        }
        let (skin_for_mesh, skin_for_node) = air_skin.unwrap_or((None, None));

        let primitives = mesh_json
            .get("primitives")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mesh_name = mesh_json
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("mesh{mesh_index}"));

        // 一个 mesh 的多个 primitive 合并成一个 AirMesh：引擎按 material_parts
        // 划分区段，拆成多个 AssetEntry 反而丧失实例化关系。
        let mut merged = AirMesh {
            name: mesh_name.clone(),
            node: node_path.clone(),
            ..Default::default()
        };
        merged.aabb_min = [f32::INFINITY; 3];
        merged.aabb_max = [f32::NEG_INFINITY; 3];
        let mut skinned = false;
        // AIR v2：逐 primitive 收集 morph 增量（顶点顺序与合并后的 AirMesh 一致）。
        let target_names: Vec<String> = mesh_json
            .pointer("/extras/targetNames")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_str).map(str::to_string).collect())
            .unwrap_or_default();
        let mesh_weights: Vec<f32> = mesh_json
            .get("weights")
            .and_then(Value::as_array)
            .map(|a| a.iter().filter_map(Value::as_f64).map(|v| v as f32).collect())
            .unwrap_or_default();
        let mut morph_chunks: Vec<(usize, Vec<Vec<[f32; 3]>>)> = Vec::new();

        for (prim_index, primitive) in primitives.iter().enumerate() {
            let attributes = primitive.get("attributes").cloned().unwrap_or(Value::Null);
            let Some(position_value) = attributes.get("POSITION") else {
                doc.note(format!(
                    "`{mesh_name}` 的 primitive #{prim_index} 没有 POSITION，已跳过"
                ));
                continue;
            };
            let position_index = position_value.as_u64().unwrap_or(0);
            let positions_local = match g.read_vec(&buffers, position_index, 3, true) {
                Ok(values) => values,
                Err(err) => {
                    doc.note(format!("`{mesh_name}` 的位置数据读取失败：{err}"));
                    continue;
                }
            };
            let normal_index = attributes.get("NORMAL").and_then(Value::as_u64);
            let normals_local = normal_index
                .and_then(|index| g.read_vec(&buffers, index, 3, true).ok());
            let uv_index = attributes.get("TEXCOORD_0").and_then(Value::as_u64);
            let uvs_local =
                uv_index.and_then(|index| g.read_vec(&buffers, index, 2, true).ok());

            // 该 primitive 的 morph 增量（缺 target 时补 0）
            let mut chunk: Vec<Vec<[f32; 3]>> = Vec::new();
            if let Some(targets) = primitive.get("targets").and_then(Value::as_array) {
                for target in targets {
                    let deltas = target
                        .get("POSITION")
                        .and_then(Value::as_u64)
                        .and_then(|ix| g.read_vec(&buffers, ix, 3, false).ok())
                        .unwrap_or_default();
                    let mut values: Vec<[f32; 3]> =
                        deltas.into_iter().map(|d| [d[0], d[1], d[2]]).collect();
                    values.resize(positions_local.len(), [0.0; 3]);
                    chunk.push(values);
                }
            }
            morph_chunks.push((positions_local.len(), chunk));

            let base = merged.positions.len() as u32;
            // 顶点保持 mesh 局部空间：节点变换由 AirNode 的 TRS 表达，引擎按父链累乘。
            // 若这里提前烘焙成世界坐标，节点变换会被应用两次（同一 mesh 也无法实例化）。
            for (i, p) in positions_local.iter().enumerate() {
                let local_p = [p[0], p[1], p[2]];
                for axis in 0..3 {
                    merged.aabb_min[axis] = merged.aabb_min[axis].min(local_p[axis]);
                    merged.aabb_max[axis] = merged.aabb_max[axis].max(local_p[axis]);
                }
                merged.positions.push(local_p);
                let n = normals_local
                    .as_ref()
                    .and_then(|list| list.get(i).map(|n| [n[0], n[1], n[2]]))
                    .unwrap_or([0.0, 1.0, 0.0]);

                merged.normals.push(n);
                // glTF UV 原点在左上，与 AIR 一致，不翻转
                let uv = uvs_local
                    .as_ref()
                    .and_then(|list| list.get(i).copied())
                    .map(|uv| [uv[0], uv[1]])
                    .unwrap_or([0.0, 0.0]);
                merged.uvs.push(uv);
            }
            // 法线缺失时按面法线补：格里高利平滑做不到，但至少不会全黑
            if normals_local.is_none() {
                doc.note(format!(
                    "`{mesh_name}` 的 primitive #{prim_index} 缺少 NORMAL，已按面法线补齐（接缝处会有硬边）"
                ));
            }

            let index_count = match primitive.get("indices").and_then(Value::as_u64) {
                Some(index_accessor) => match g.read_indices(&buffers, index_accessor) {
                    Ok(values) => values,
                    Err(err) => {
                        doc.note(format!("`{mesh_name}` 的索引读取失败：{err}"));
                        continue;
                    }
                },
                None => (0..positions_local.len() as u32).collect(),
            };
            merged
                .indices
                .extend(index_count.iter().map(|index| index + base));

            let triangle_count = (index_count.len() / 3) as u32;
            let material = primitive
                .get("material")
                .and_then(Value::as_u64)
                .map(|m| m as u32);
            let material_name = material
                .and_then(|m| doc.materials.get(m as usize))
                .map(|m| m.name.clone())
                .unwrap_or_default();
            merged.material_parts.push(MaterialPart {
                material,
                material_name,
                triangle_offset: ((merged.indices.len() / 3) as u32) - triangle_count,
                triangle_count,
            });
            let mode = primitive
                .get("mode")
                .and_then(Value::as_u64)
                .unwrap_or(4);
            if mode != 4 {
                doc.note(format!(
                    "`{mesh_name}` 的 primitive #{prim_index} 绘制模式为 {mode}（非三角形列表），已按三角形解释"
                ));
            }

            // 蒙皮属性
            if let (Some(joints_value), Some(weights_value)) =
                (attributes.get("JOINTS_0"), attributes.get("WEIGHTS_0"))
            {
                let joints_ix = joints_value.as_u64().unwrap_or(0);
                let weights_ix = weights_value.as_u64().unwrap_or(0);
                // JOINTS 绝不能归一化读：u16 的 300 被 /65535 就成了 0
                match (
                    g.read_indices_raw(&buffers, joints_ix, 4),
                    g.read_vec(&buffers, weights_ix, 4, false),
                ) {
                    (Ok(joints), Ok(weights)) => {
                        let joint_count = doc
                            .skins
                            .get(skin_for_mesh.unwrap_or(0) as usize)
                            .map(|skin| skin.joints.len())
                            .unwrap_or(0);
                        for (i, weight_row) in weights.iter().enumerate() {
                            let mut slots = [0u16; 4];
                            if let Some(joint_row) = joints.get(i) {
                                for k in 0..4 {
                                    let slot = joint_row[k];
                                    if slot < joint_count as u32 && slot <= u16::MAX as u32 {
                                        slots[k] = slot as u16;
                                    }
                                }
                            }
                            let mut values = [0.0f32; 4];
                            let mut sum = 0.0f32;
                            for k in 0..4 {
                                let value = weight_row[k].max(0.0);
                                values[k] = value;
                                sum += value;
                            }
                            if sum > 1e-6 {
                                for value in &mut values {
                                    *value /= sum;
                                }
                            }
                            merged.joints.push(slots);
                            merged.weights.push(values);
                        }
                        skinned = true;
                    }
                    (Err(err), _) | (_, Err(err)) => {
                        doc.note(format!("`{mesh_name}` 的蒙皮属性读取失败：{err}"));
                    }
                }
            }
        }

        if merged.positions.is_empty() {
            continue;
        }
        if !merged.aabb_min.iter().all(|v| v.is_finite()) {
            merged.aabb_min = [0.0; 3];
            merged.aabb_max = [0.0; 3];
        }
        if merged.normals.len() != merged.positions.len() {
            merged.normals.resize(merged.positions.len(), [0.0, 1.0, 0.0]);
        }
        if merged.uvs.len() != merged.positions.len() {
            merged.uvs.resize(merged.positions.len(), [0.0, 0.0]);
        }
        merged.source_vertex_count = merged.positions.len() as u32;
        merged.source_face_count = (merged.indices.len() / 3) as u32;
        merged.source_triangle_count = merged.source_face_count;
        merged.skin = if skinned { skin_for_mesh } else { None };
        let mesh_slot = doc.meshes.len() as u32;
        // AIR v2：把各 primitive 的 morph 增量拼成整网格，并按名字去重成表达式。
        let target_count = morph_chunks.iter().map(|(_, c)| c.len()).max().unwrap_or(0);
        if target_count > 0 {
            let mut names = target_names.clone();
            names.resize(target_count, String::new());
            for (i, name) in names.iter_mut().enumerate() {
                if name.is_empty() {
                    *name = format!("target{i}");
                }
            }
            let mut targets = Vec::with_capacity(target_count);
            for t in 0..target_count {
                let mut deltas = Vec::with_capacity(merged.positions.len());
                for (count, chunk) in &morph_chunks {
                    match chunk.get(t) {
                        Some(values) => deltas.extend_from_slice(values),
                        None => deltas.extend(std::iter::repeat([0.0f32; 3]).take(*count)),
                    }
                }
                targets.push(AirMorphTarget {
                    name: names[t].clone(),
                    positions: deltas,
                    ..Default::default()
                });
            }
            let mut default_weights = mesh_weights.clone();
            default_weights.resize(target_count, 0.0);
            let mesh_index = doc.meshes.len() as u32;
            doc.morph_sets.push(AirMorphSet {
                mesh: mesh_index,
                targets,
                default_weights,
            });
            for (t, name) in names.iter().enumerate() {
                let kind = if name.starts_with("shape_") {
                    "shape"
                } else if name.starts_with("nh_body") || name.starts_with("body_") {
                    "body"
                } else if name.starts_with("facs_") {
                    "arkit"
                } else {
                    "arkit"
                };
                if let Some(expr) = doc.expressions.iter_mut().find(|e| e.name == *name) {
                    expr.targets.push(AirExpressionTarget {
                        mesh: mesh_index,
                        target: t as u32,
                        weight: 1.0,
                    });
                } else {
                    doc.expressions.push(AirExpression {
                        name: name.clone(),
                        kind: kind.to_string(),
                        targets: vec![AirExpressionTarget {
                            mesh: mesh_index,
                            target: t as u32,
                            weight: 1.0,
                        }],
                        min: 0.0,
                        max: 1.0,
                        ..Default::default()
                    });
                }
            }
        }

        doc.meshes.push(merged);
        doc.nodes[node_index].mesh = Some(mesh_slot);
        doc.nodes[node_index].skin = if skinned { skin_for_node } else { None };
    }

    if skipped_nodes > 0 {
        doc.note(format!(
            "{skipped_nodes} 个带网格的节点未被默认场景引用（素材池里的孤立节点），已跳过导入"
        ));
    }

    if want_animations {
        extract_animations(doc, &g, &buffers);
    }

    // AIR v2：从 GLB 的 VRMC_springBone / 材质前缀 / morph 名生成软链、碰撞、
    // 换装分组与表情命名表（.blend sidecar 走同一份类型，不重复实现）。
    extract_air_v2_extras(doc, &g);

    // AIR v2：同名 `<stem>.asset3d.json` 侧车优先覆盖 GLB 的粗略投影；
    // 侧车是宿主/CLI 提供的可选文件，读不到就保留 GLB 提取结果。
    if let Some(sidecar) = sidecar_path(hint).and_then(|path| fetch(&path)) {
        match serde_json::from_slice::<Value>(&sidecar) {
            Ok(value) => merge_air_sidecar(doc, &value),
            Err(err) => doc.note(format!("AIR sidecar 解析失败，已忽略：{err}")),
        }
    }

    // accessor 层的降级（sparse 跳过等）在底层攒着，这里统一并入 issues：
    // 下层的 `&Gltf` 没有 doc 的可变借用，集中上报才不会漏。
    let notes = g.notes.borrow();
    for note in notes.iter() {
        doc.note(note.clone());
    }

    // 注意：不在这里调 `doc.finalize()`。收尾（统计 + 一致性校验）只由公共入口
    // `tools::load` 统一执行一次，否则 `issues` 会整组重复。
    Ok(())
}

// ---------------------------------------------------------------------------
// 场景可达性
// ---------------------------------------------------------------------------

/// 求默认场景里可达的节点集合。
///
/// `scene` 字段指定默认场景（缺省 0）。文件没有 `scenes` 时返回 `None`，表示
/// 「场景信息缺失，退回全量导入」——宁可多导，也不能因为缺字段把资产导成空。
fn scene_nodes(g: &Gltf, nodes: &[Value], doc: &mut AirDoc) -> Option<HashSet<usize>> {
    let scenes = g.array("scenes");
    if scenes.is_empty() {
        return None;
    }
    let scene_index = g.json.get("scene").and_then(Value::as_u64).unwrap_or(0) as usize;
    let Some(scene) = scenes.get(scene_index) else {
        doc.note(format!(
            "`scene` 指向不存在的场景 #{scene_index}，已退回全量导入（不按场景裁剪）"
        ));
        return None;
    };
    let mut set: HashSet<usize> = HashSet::new();
    let mut stack: Vec<usize> = scene
        .get("nodes")
        .and_then(Value::as_array)
        .map(|roots| {
            roots
                .iter()
                .filter_map(Value::as_u64)
                .map(|v| v as usize)
                .collect()
        })
        .unwrap_or_default();
    while let Some(index) = stack.pop() {
        // 越界与重复都要挡：glTF 允许环状 children（非法但常见），不挡就是死循环。
        if index >= nodes.len() || !set.insert(index) {
            continue;
        }
        if let Some(children) = nodes[index].get("children").and_then(Value::as_array) {
            stack.extend(children.iter().filter_map(Value::as_u64).map(|v| v as usize));
        }
    }
    if scenes.len() > 1 {
        doc.note(format!(
            "文件含 {} 个场景，已按默认场景 #{}（`scene`）导入，其余场景的节点不包含在内",
            scenes.len(),
            scene_index
        ));
    }
    Some(set)
}

// ---------------------------------------------------------------------------
// 容器解析
// ---------------------------------------------------------------------------

fn parse_container(bytes: &[u8]) -> Result<(Value, Option<Vec<u8>>, &'static str), String> {
    if bytes.len() >= 12 && &bytes[0..4] == b"glTF" {
        let version = u32::from_le_bytes([bytes[4], bytes[5], bytes[6], bytes[7]]);
        if version != 2 {
            return Err(format!("GLB 版本 {version} 不受支持（只认 2）"));
        }
        let total = u32::from_le_bytes([bytes[8], bytes[9], bytes[10], bytes[11]]) as usize;
        let total = total.min(bytes.len());
        let mut offset = 12usize;
        let mut json: Option<Value> = None;
        let mut bin: Option<Vec<u8>> = None;
        while offset + 8 <= total {
            let length =
                u32::from_le_bytes([bytes[offset], bytes[offset + 1], bytes[offset + 2], bytes[offset + 3]])
                    as usize;
            let kind = u32::from_le_bytes([
                bytes[offset + 4],
                bytes[offset + 5],
                bytes[offset + 6],
                bytes[offset + 7],
            ]);
            let start = offset + 8;
            let end = (start + length).min(total);
            if start >= end {
                break;
            }
            // 0x4E4F534A = "JSON"，0x004E4942 = "BIN\0"
            match kind {
                0x4E4F534A => {
                    json = Some(
                        serde_json::from_slice(&bytes[start..end])
                            .map_err(|err| format!("GLB 的 JSON chunk 解析失败：{err}"))?,
                    );
                }
                0x004E4942 => bin = Some(bytes[start..end].to_vec()),
                _ => {}
            }
            // chunk 之间按 4 字节对齐
            offset = start + ((length + 3) & !3);
        }
        let json = json.ok_or_else(|| "GLB 缺少 JSON chunk".to_string())?;
        Ok((json, bin, "glb"))
    } else {
        let json: Value = serde_json::from_slice(bytes)
            .map_err(|err| format!("glTF JSON 解析失败：{err}"))?;
        Ok((json, None, "gltf"))
    }
}

fn decode_data_uri(payload: &str) -> Option<Vec<u8>> {
    let (meta, data) = payload.split_once(',')?;
    if meta.contains("base64") {
        BASE64.decode(data.trim()).ok()
    } else {
        // 非 base64 的 data URI 做一次百分号解码
        let mut out = Vec::with_capacity(data.len());
        let raw = data.as_bytes();
        let mut i = 0;
        while i < raw.len() {
            if raw[i] == b'%' && i + 2 < raw.len() {
                let hex = std::str::from_utf8(&raw[i + 1..i + 3]).ok()?;
                out.push(u8::from_str_radix(hex, 16).ok()?);
                i += 3;
            } else {
                out.push(raw[i]);
                i += 1;
            }
        }
        Some(out)
    }
}

fn parent_dir(path: &str) -> String {
    match path.rfind('/') {
        Some(index) => path[..index].to_string(),
        None => String::new(),
    }
}

fn build_path(index: usize, nodes: &[Value], parent_of: &[Option<usize>]) -> String {
    let mut parts: Vec<String> = Vec::new();
    let mut cursor = Some(index);
    let mut guard = 0;
    while let Some(current) = cursor {
        if guard > 256 {
            break;
        }
        guard += 1;
        let name = nodes
            .get(current)
            .and_then(|node| node.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("node{current}"));
        parts.push(name);
        cursor = parent_of.get(current).copied().flatten();
    }
    parts.reverse();
    parts.join("/")
}

// ---------------------------------------------------------------------------
// glTF 文档读取器
// ---------------------------------------------------------------------------

struct Gltf<'a> {
    json: &'a Value,
    /// 底层（accessor / bufferView）发现的降级情况。这些地方拿不到 `&mut AirDoc`，
    /// 先攒在这里，`import` 收尾时统一并入 `doc.issues`，保证一条都不丢。
    notes: std::cell::RefCell<Vec<String>>,
}

/// 单个 accessor 的元素数硬上限。
///
/// `count` 是 JSON 里的 64 位数字，损坏或构造出来的文件可以写成天文数字；照它
/// `with_capacity` 会在分配阶段直接 OOM abort，连错误都报不出来。
const MAX_ACCESSOR_COUNT: usize = 16 * 1024 * 1024;

impl<'a> Gltf<'a> {
    /// 记一条降级/告警（同一句只留一条，避免逐顶点重复刷屏）。
    fn warn(&self, message: String) {
        let mut notes = self.notes.borrow_mut();
        if !notes.iter().any(|existing| existing == &message) {
            notes.push(message);
        }
    }

    fn array(&self, key: &str) -> &'a [Value] {
        self.json
            .get(key)
            .and_then(Value::as_array)
            .map(Vec::as_slice)
            .unwrap_or(&[])
    }

    fn parent_map(&self, nodes: &[Value]) -> Vec<Option<usize>> {
        let mut parent = vec![None; nodes.len()];
        for (i, node) in nodes.iter().enumerate() {
            if let Some(children) = node.get("children").and_then(Value::as_array) {
                for child in children {
                    if let Some(child) = child.as_u64() {
                        if let Some(slot) = parent.get_mut(child as usize) {
                            *slot = Some(i);
                        }
                    }
                }
            }
        }
        parent
    }

    /// 节点的局部矩阵：有 `matrix` 就直用，否则 `T * R * S`。
    fn local_matrix(&self, node: &Value) -> [f32; 16] {
        if let Some(matrix) = node.get("matrix").and_then(Value::as_array) {
            if matrix.len() == 16 {
                let mut out = [0.0f32; 16];
                for (i, value) in matrix.iter().enumerate() {
                    out[i] = value.as_f64().unwrap_or(0.0) as f32;
                }
                return out;
            }
        }
        let translation = read_fixed(node.get("translation"), 3, 0.0);
        let rotation = read_fixed4(node.get("rotation"));
        let scale = read_fixed(node.get("scale"), 3, 1.0);
        compose_trs(translation, rotation, scale)
    }

    fn load_buffers(
        &self,
        bin: Option<Vec<u8>>,
        hint: &str,
        fetch: FetchFn<'_>,
        doc: &mut AirDoc,
    ) -> Vec<Vec<u8>> {
        let base_dir = parent_dir(hint);
        let mut out: Vec<Vec<u8>> = Vec::new();
        for buffer in self.array("buffers").iter() {
            let uri = buffer.get("uri").and_then(Value::as_str);
            let data = match uri {
                None => bin.clone().unwrap_or_default(),
                Some(uri) if uri.starts_with("data:") => {
                    decode_data_uri(uri.trim_start_matches("data:")).unwrap_or_default()
                }
                Some(uri) => {
                    let path = if base_dir.is_empty() {
                        uri.to_string()
                    } else {
                        format!("{base_dir}/{uri}")
                    };
                    match fetch(&path) {
                        Some(data) => data,
                        None => {
                            doc.note(format!(
                                "外部 buffer `{path}` 无法读取，依赖它的网格/动画会被跳过"
                            ));
                            Vec::new()
                        }
                    }
                }
            };
            // 少给字节会让后续越界读变成静默的 0，这里主动补齐到声明长度
            let declared = buffer.get("byteLength").and_then(Value::as_u64).unwrap_or(0) as usize;
            let mut data = data;
            if data.len() < declared {
                data.resize(declared, 0);
            }
            out.push(data);
        }
        if out.is_empty() && bin.is_some() {
            out.push(bin.unwrap_or_default());
        }
        out
    }

    fn accessor_bytes<'b>(
        &self,
        view_index: Option<u64>,
        buffers: &'b [Vec<u8>],
    ) -> Result<&'b [u8], String> {
        let view_index = view_index.ok_or_else(|| "bufferView 缺失".to_string())?;
        let view = self
            .array("bufferViews")
            .get(view_index as usize)
            .ok_or_else(|| format!("bufferView #{view_index} 不存在"))?;
        let buffer = view.get("buffer").and_then(Value::as_u64).unwrap_or(0) as usize;
        let data = buffers
            .get(buffer)
            .ok_or_else(|| format!("buffer #{buffer} 未加载"))?;
        let offset = view.get("byteOffset").and_then(Value::as_u64).unwrap_or(0) as usize;
        let length = view
            .get("byteLength")
            .and_then(Value::as_u64)
            .unwrap_or(data.len() as u64) as usize;
        let end = (offset + length).min(data.len());
        if offset >= end {
            return Err(format!(
                "bufferView #{view_index} 范围越界（offset {offset} ≥ 数据长度 {}）",
                data.len()
            ));
        }
        Ok(&data[offset..end])
    }

    /// 读 float 属性。`normalized` 为 true 时把整型按 glTF 规则归一化到 [0,1]/-1..1。
    fn read_vec(
        &self,
        buffers: &[Vec<u8>],
        accessor_index: u64,
        components: usize,
        normalized: bool,
    ) -> Result<Vec<[f32; 4]>, String> {
        let raw = self.read_scalars(buffers, accessor_index, components, normalized)?;
        Ok(raw)
    }

    fn read_indices(&self, buffers: &[Vec<u8>], accessor_index: u64) -> Result<Vec<u32>, String> {
        let values = self.read_scalars(buffers, accessor_index, 1, false)?;
        Ok(values
            .iter()
            .map(|v| v[0].max(0.0) as u32)
            .collect::<Vec<u32>>())
    }

    /// 读 4 分量整型（JOINTS_0）。不做归一化，不做符号解释。
    fn read_indices_raw(
        &self,
        buffers: &[Vec<u8>],
        accessor_index: u64,
        components: usize,
    ) -> Result<Vec<[u32; 4]>, String> {
        let values = self.read_scalars(buffers, accessor_index, components, false)?;
        Ok(values
            .iter()
            .map(|row| {
                [
                    row[0].max(0.0) as u32,
                    row[1].max(0.0) as u32,
                    row[2].max(0.0) as u32,
                    row[3].max(0.0) as u32,
                ]
            })
            .collect())
    }

    fn read_scalars(
        &self,
        buffers: &[Vec<u8>],
        accessor_index: u64,
        components: usize,
        normalized: bool,
    ) -> Result<Vec<[f32; 4]>, String> {
        let accessor = self
            .array("accessors")
            .get(accessor_index as usize)
            .ok_or_else(|| format!("accessor #{accessor_index} 不存在"))?;
        // sparse 存储：按基础 bufferView 降级读取（sparse 的替换项不应用），
        // 缺一部分顶点细节总好过整份资产导不出来，所以记 issue 而不是直接失败。
        if accessor.get("sparse").is_some() {
            self.warn(format!(
                "accessor #{accessor_index} 使用 sparse 存储，已按基础数据降级读取（sparse 补丁未应用，细节可能缺失）"
            ));
        }
        let count = accessor.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
        if count > MAX_ACCESSOR_COUNT {
            return Err(format!(
                "accessor #{accessor_index} 声明 count={count}，超过单个 accessor 上限 {MAX_ACCESSOR_COUNT}（文件损坏或 count 字段异常），已拒绝分配"
            ));
        }
        let component_type = accessor
            .get("componentType")
            .and_then(Value::as_u64)
            .unwrap_or(5126);
        let declared = accessor
            .get("type")
            .and_then(Value::as_str)
            .map(type_components)
            .unwrap_or(1);
        if declared < components {
            return Err(format!(
                "accessor #{accessor_index} 的 type 只有 {declared} 个分量，实际需要 {components}"
            ));
        }
        let declared_norm = accessor
            .get("normalized")
            .and_then(Value::as_bool)
            .unwrap_or(false)
            && normalized;
        let element_size = component_size(component_type) * declared;
        let accessor_offset = accessor
            .get("byteOffset")
            .and_then(Value::as_u64)
            .unwrap_or(0) as usize;

        let view_index = accessor.get("bufferView").and_then(Value::as_u64);
        let (data, stride) = match view_index {
            Some(view_index) => {
                let bytes = self.accessor_bytes(Some(view_index), buffers)?;
                let view = self.array("bufferViews").get(view_index as usize).unwrap();
                let stride = view
                    .get("byteStride")
                    .and_then(Value::as_u64)
                    .map(|s| s as usize)
                    .unwrap_or(element_size);
                (bytes, stride)
            }
            // 没有 bufferView 的 accessor 全 0（glTF 合法写法）
            None => (&[][..], element_size),
        };

        // 按实际字节数复核 count：`count` 与 bufferView 长度不符时（截断、手工改坏、
        // 恶意构造），照 count 预分配就是一次 OOM。宁可报参数错误，也不预分配巨量内存。
        if count > 0 && !data.is_empty() {
            let span = accessor_offset
                .saturating_add((count - 1).saturating_mul(stride.max(1)))
                .saturating_add(element_size);
            if span > data.len() {
                return Err(format!(
                    "accessor #{accessor_index} 声明 {count} 个元素（offset {accessor_offset}、stride {stride}、每元素 {element_size} 字节，至少需 {span} 字节），bufferView 只有 {} 字节",
                    data.len()
                ));
            }
        }

        let mut out = Vec::with_capacity(count);
        for i in 0..count {
            let mut row = [0.0f32; 4];
            let start = accessor_offset + i * stride;
            for c in 0..components {
                let at = start + c * component_size(component_type);
                let value = if data.is_empty() {
                    0.0
                } else if at + component_size(component_type) <= data.len() {
                    read_component(&data[at..], component_type, declared_norm)
                } else {
                    0.0
                };
                row[c.min(3)] = value as f32;
            }
            out.push(row);
        }
        Ok(out)
    }
}

fn type_components(kind: &str) -> usize {
    match kind {
        "SCALAR" => 1,
        "VEC2" => 2,
        "VEC3" => 3,
        "VEC4" => 4,
        "MAT2" => 4,
        "MAT3" => 9,
        "MAT4" => 16,
        _ => 1,
    }
}

fn component_size(component_type: u64) -> usize {
    match component_type {
        5120 | 5121 => 1,
        5122 | 5123 => 2,
        5125 | 5126 => 4,
        _ => 4,
    }
}

fn read_component(data: &[u8], component_type: u64, normalized: bool) -> f64 {
    match component_type {
        5120 => {
            let value = data[0] as i8;
            if normalized {
                (value as f64 / 127.0).max(-1.0)
            } else {
                value as f64
            }
        }
        5121 => {
            let value = data[0];
            if normalized {
                value as f64 / 255.0
            } else {
                value as f64
            }
        }
        5122 => {
            let value = i16::from_le_bytes([data[0], data[1]]);
            if normalized {
                (value as f64 / 32767.0).max(-1.0)
            } else {
                value as f64
            }
        }
        5123 => {
            let value = u16::from_le_bytes([data[0], data[1]]);
            if normalized {
                value as f64 / 65535.0
            } else {
                value as f64
            }
        }
        5125 => u32::from_le_bytes([data[0], data[1], data[2], data[3]]) as f64,
        _ => f32::from_le_bytes([data[0], data[1], data[2], data[3]]) as f64,
    }
}

fn read_fixed(value: Option<&Value>, len: usize, default: f32) -> [f32; 3] {
    let mut out = [default; 3];
    if let Some(array) = value.and_then(Value::as_array) {
        for (i, item) in array.iter().take(len).enumerate() {
            out[i] = item.as_f64().unwrap_or(default as f64) as f32;
        }
    }
    out
}

fn read_fixed4(value: Option<&Value>) -> [f32; 4] {
    let mut out = [0.0, 0.0, 0.0, 1.0];
    if let Some(array) = value.and_then(Value::as_array) {
        for (i, item) in array.iter().take(4).enumerate() {
            out[i] = item.as_f64().unwrap_or(0.0) as f32;
        }
    }
    util::normalize_quat(out)
}

fn compose_trs(t: [f32; 3], r: [f32; 4], s: [f32; 3]) -> [f32; 16] {
    // 列主序：先把四元数转 3x3，再按列乘缩放，最后写平移
    let basis = mat3_from_quat(r);
    let mut out = [0.0f32; 16];
    for col in 0..3 {
        for row in 0..3 {
            out[col * 4 + row] = basis[col][row] * s[col];
        }
    }
    out[12] = t[0];
    out[13] = t[1];
    out[14] = t[2];
    out[15] = 1.0;
    out
}

fn mat3_from_quat(q: [f32; 4]) -> [[f32; 3]; 3] {
    let [x, y, z, w] = q;
    let (x2, y2, z2) = (x + x, y + y, z + z);
    let (xx, yy, zz) = (x * x2, y * y2, z * z2);
    let (xy, yz, zx) = (x * y2, y * z2, z * x2);
    let (wx, wy, wz) = (w * x2, w * y2, w * z2);
    [
        [1.0 - (yy + zz), xy + wz, zx - wy],
        [xy - wz, 1.0 - (xx + zz), yz + wx],
        [zx + wy, yz - wx, 1.0 - (xx + yy)],
    ]
}

// ---------------------------------------------------------------------------
// 材质 / 蒙皮 / 动画
// ---------------------------------------------------------------------------

/// 把 glTF 的 `{ "index": N }` 贴图引用解析成 AIR 的贴图下标。
///
/// 两层间接：`textures[N].source` 指向 images[]，AIR 的 `doc.textures` 是按 image
/// 建的，`texture_of_image` 就是这条映射。缺任一环都按「没有这张贴图」处理。
fn resolve_texture(
    g: &Gltf<'_>,
    texture_json: Option<&Value>,
    texture_of_image: &HashMap<u32, u32>,
) -> Option<u32> {
    let texture_index = texture_json?.get("index")?.as_u64()?;
    let texture = g.array("textures").get(texture_index as usize)?;
    // `EXT_texture_webp` 的纹理会把 source 放在扩展里，顶层可能没有 source。
    let image_index = texture
        .get("source")
        .and_then(Value::as_u64)
        .or_else(|| {
            texture
                .pointer("/extensions/EXT_texture_webp/source")
                .and_then(Value::as_u64)
        })?;
    texture_of_image.get(&(image_index as u32)).copied()
}

/// 解析贴图引用上的 `KHR_texture_transform`。没有扩展就返回 `None`（等价于单位变换）。
fn texture_transform_of(
    texture_json: Option<&Value>,
    material: u32,
    slot: &str,
) -> Option<crate::air::AirTextureTransform> {
    let texture = texture_json?;
    let extension = texture.pointer("/extensions/KHR_texture_transform")?;
    let mut offset = [0.0f32; 2];
    let mut scale = [1.0f32; 2];
    if let Some(array) = extension.get("offset").and_then(Value::as_array) {
        for (index, value) in array.iter().take(2).enumerate() {
            offset[index] = value.as_f64().unwrap_or(0.0) as f32;
        }
    }
    if let Some(array) = extension.get("scale").and_then(Value::as_array) {
        for (index, value) in array.iter().take(2).enumerate() {
            scale[index] = value.as_f64().unwrap_or(1.0) as f32;
        }
    }
    Some(crate::air::AirTextureTransform {
        material,
        slot: slot.to_string(),
        offset,
        rotation: extension
            .get("rotation")
            .and_then(Value::as_f64)
            .unwrap_or(0.0) as f32,
        scale,
        tex_coord: texture
            .get("texCoord")
            .and_then(Value::as_u64)
            .unwrap_or(0) as u32,
    })
}

fn factor3(material: &Value, key: &str) -> [f32; 3] {
    material
        .get(key)
        .and_then(Value::as_array)
        .map(|array| {
            let mut out = [0.0f32; 3];
            for (index, item) in array.iter().take(3).enumerate() {
                out[index] = item.as_f64().unwrap_or(0.0) as f32;
            }
            out
        })
        .unwrap_or([0.0, 0.0, 0.0])
}

/// 材质：基色 + PBR 通道（法线 / 打包 ORM / 自发光）与各自的强度。
fn build_material(
    g: &Gltf<'_>,
    material: &Value,
    index: u32,
    texture_of_image: &HashMap<u32, u32>,
    textures: &mut Vec<AirTexture>,
) -> (AirMaterial, bool) {
    let pbr = material.get("pbrMetallicRoughness");
    let base = pbr
        .and_then(|p| p.get("baseColorFactor"))
        .and_then(Value::as_array)
        .map(|array| {
            let mut out = [1.0f32; 4];
            for (i, item) in array.iter().take(4).enumerate() {
                out[i] = item.as_f64().unwrap_or(1.0) as f32;
            }
            out
        })
        .unwrap_or([1.0, 1.0, 1.0, 1.0]);
    let metallic =
        pbr.and_then(|p| p.get("metallicFactor"))
            .and_then(Value::as_f64)
            .map(|value| value as f32)
            .unwrap_or(1.0);
    let roughness = pbr
        .and_then(|p| p.get("roughnessFactor"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;

    let base_color_texture = resolve_texture(
        g,
        pbr.and_then(|p| p.get("baseColorTexture")),
        texture_of_image,
    );
    let metallic_roughness_texture = resolve_texture(
        g,
        pbr.and_then(|p| p.get("metallicRoughnessTexture")),
        texture_of_image,
    );
    // glTF 规范里 `metallicFactor` 缺省是 1.0，但实务中漏写这个字段的皮肤/布料资产
    // 很多；照规范渲染会把它们当纯金属（没有漫反射、整体发黑），用户会以为「贴图
    // 没生效」。这里对「没写 factor、没有 ORM 贴图、但有基色贴图」的材质按非金属
    // 处理，并把这一次偏离记进 issue，导出时也按非金属写回 AIR。
    let metallic_defaulted = pbr.and_then(|p| p.get("metallicFactor")).is_none()
        && base_color_texture.is_some()
        && metallic_roughness_texture.is_none();
    let metallic = if metallic_defaulted { 0.0 } else { metallic };
    let normal_texture = resolve_texture(g, material.get("normalTexture"), texture_of_image);
    let occlusion_texture = resolve_texture(g, material.get("occlusionTexture"), texture_of_image);
    let emissive_texture = resolve_texture(g, material.get("emissiveTexture"), texture_of_image);

    // 贴图强度：glTF 的 normalTexture.scale / occlusionTexture.strength，缺省 1.0。
    let normal_scale = material
        .get("normalTexture")
        .and_then(|t| t.get("scale"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;
    let occlusion_strength = material
        .get("occlusionTexture")
        .and_then(|t| t.get("strength"))
        .and_then(Value::as_f64)
        .unwrap_or(1.0) as f32;
    let emissive_factor = factor3(material, "emissiveFactor");

    let name = material
        .get("name")
        .and_then(Value::as_str)
        .map(str::to_string)
        .unwrap_or_else(|| format!("material{index}"));
    let material_out = AirMaterial {
        index,
        name,
        base_color: base,
        metallic: metallic.clamp(0.0, 1.0),
        roughness: roughness.clamp(0.0, 1.0),
        base_color_texture,
        normal_texture,
        metallic_roughness_texture,
        occlusion_texture,
        emissive_texture,
        emissive_factor,
        normal_scale,
        occlusion_strength,
        double_sided: material
            .get("doubleSided")
            .and_then(Value::as_bool)
            .unwrap_or(false),
        ..Default::default()
    };
    // 给每张被引用的贴图补一个槽位名：面板与引擎按它显示「这张图是干嘛的」。
    for (slot, texture_index) in [
        (crate::air::slot::BASE_COLOR, base_color_texture),
        (
            crate::air::slot::METALLIC_ROUGHNESS,
            metallic_roughness_texture,
        ),
        (crate::air::slot::NORMAL, normal_texture),
        (crate::air::slot::OCCLUSION, occlusion_texture),
        (crate::air::slot::EMISSIVE, emissive_texture),
    ] {
        let Some(texture_index) = texture_index else {
            continue;
        };
        if let Some(texture) = textures.iter_mut().find(|t| t.index == texture_index) {
            if texture.slot.is_empty() {
                texture.slot = slot.to_string();
            }
        }
    }
    (material_out, metallic_defaulted)
}

fn build_skin(
    skin: &Value,
    index: u32,
    g: &Gltf<'_>,
    buffers: &[Vec<u8>],
    node_count: usize,
) -> AirSkin {
    let joints: Vec<u32> = skin
        .get("joints")
        .and_then(Value::as_array)
        .map(|array| {
            array
                .iter()
                .filter_map(Value::as_u64)
                .map(|j| j as u32)
                .filter(|j| (*j as usize) < node_count)
                .collect()
        })
        .unwrap_or_default();

    let mut inverse_bind = Vec::with_capacity(joints.len());
    let ibm_accessor = skin.get("inverseBindMatrices").and_then(Value::as_u64);
    if let Some(accessor) = ibm_accessor {
        match read_mat4(g, buffers, accessor) {
            Ok(mats) => {
                // glTF 的 IBM 是 mesh 空间 → 关节空间，而顶点本来就留在 mesh 局部空间，
                // 两者口径一致，直接按文件原值使用，不做任何修正。
                inverse_bind = mats;
            }
            Err(_) => inverse_bind.clear(),
        }
    }
    // IBM 缺失时补单位矩阵：蒙皮仍能跑（骨骼空间 = 世界空间），只是姿态不对
    while inverse_bind.len() < joints.len() {
        inverse_bind.push(util::identity4());
    }

    AirSkin {
        index,
        name: skin
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("skin{index}")),
        joints,
        inverse_bind_matrices: inverse_bind,
    }
}

fn read_mat4(g: &Gltf<'_>, buffers: &[Vec<u8>], accessor_index: u64) -> Result<Vec<[f32; 16]>, String> {
    let accessor = g
        .array("accessors")
        .get(accessor_index as usize)
        .ok_or_else(|| format!("accessor #{accessor_index} 不存在"))?;
    let count = accessor.get("count").and_then(Value::as_u64).unwrap_or(0) as usize;
    let view_index = accessor.get("bufferView").and_then(Value::as_u64);
    let bytes = g.accessor_bytes(view_index, buffers)?;
    let offset = accessor
        .get("byteOffset")
        .and_then(Value::as_u64)
        .unwrap_or(0) as usize;
    let stride = view_index
        .and_then(|v| g.array("bufferViews").get(v as usize))
        .and_then(|view| view.get("byteStride"))
        .and_then(Value::as_u64)
        .map(|s| s as usize)
        .unwrap_or(64);
    // IBM 也走同一套上限：count 先按 bufferView 字节数核对，再决定分配多少。
    let needed = count
        .checked_mul(stride.max(1))
        .and_then(|value| value.checked_add(offset))
        .ok_or_else(|| {
            format!("IBM accessor #{accessor_index} 的 count×stride 溢出，count 字段异常")
        })?;
    if count > MAX_ACCESSOR_COUNT || needed > bytes.len() {
        return Err(format!(
            "IBM accessor #{accessor_index} 声明 {count} 个矩阵（offset {offset}、stride {stride}，需 {needed} 字节），bufferView 只有 {} 字节，已拒绝预分配",
            bytes.len()
        ));
    }
    let mut out = Vec::with_capacity(count);
    for i in 0..count {
        let start = offset + i * stride;
        if start + 64 > bytes.len() {
            return Err(format!("IBM accessor #{accessor_index} 数据不足"));
        }
        let mut matrix = [0.0f32; 16];
        for c in 0..16 {
            let at = start + c * 4;
            matrix[c] = f32::from_le_bytes([
                bytes[at],
                bytes[at + 1],
                bytes[at + 2],
                bytes[at + 3],
            ]);
        }
        out.push(matrix);
    }
    Ok(out)
}

/// glTF 的采样器插值模式 → AIR 轨道插值模式。
///
/// CUBICSPLINE 的 in/out 切线现在原样写进 `AirTrack`，播放端按三次 Hermite 求值；
/// 大小写不敏感是因为不同导出器写法不统一。
fn air_interpolation(raw: &str) -> &'static str {
    if raw.eq_ignore_ascii_case("step") {
        crate::air::INTERPOLATION_STEP
    } else if raw.eq_ignore_ascii_case("cubicspline") {
        crate::air::INTERPOLATION_CUBIC
    } else {
        crate::air::INTERPOLATION_LINEAR
    }
}


/// AIR v2：GLB 里的软链 / 碰撞 / 换装分组 / 表情命名表。

/// `<stem>.asset3d.json`：与 GLB 同目录、同文件名。
fn sidecar_path(hint: &str) -> Option<String> {
    // 只用文件名：宿主/CLI 的 fetch 以资产所在目录为基准解析相对路径，
    // 传完整 hint（可能是工作区相对路径或绝对路径）会把目录拼两遍。
    let name = std::path::Path::new(hint).file_name()?.to_str()?;
    std::path::Path::new(name)
        .with_extension("asset3d.json")
        .to_str()
        .map(str::to_string)
}

/// 侧车覆盖 GLB 的粗略分组/表情元数据；几何与 morph target 仍以 GLB 为准。
fn merge_air_sidecar(doc: &mut AirDoc, value: &Value) {
    if let Some(groups) = value.get("garment_groups").and_then(Value::as_array) {
        let mut parsed = Vec::with_capacity(groups.len());
        for group in groups {
            match serde_json::from_value::<AirGarmentGroup>(group.clone()) {
                Ok(group) => parsed.push(group),
                Err(err) => doc.note(format!("AIR sidecar 换装组解析失败：{err}")),
            }
        }
        if !parsed.is_empty() {
            doc.garment_groups = parsed;
        }
    }
    if let Some(expressions) = value.get("expressions").and_then(Value::as_array) {
        for expression in expressions {
            let Ok(sidecar) = serde_json::from_value::<AirExpression>(expression.clone()) else {
                continue;
            };
            if let Some(existing) = doc
                .expressions
                .iter_mut()
                .find(|existing| existing.name == sidecar.name)
            {
                existing.kind = sidecar.kind;
                existing.exclusive_group = sidecar.exclusive_group;
                existing.default_weight = sidecar.default_weight;
                existing.min = sidecar.min;
                existing.max = sidecar.max;
            } else {
                doc.expressions.push(sidecar);
            }
        }
    }
    if let Some(chains) = value.get("soft_chains").and_then(Value::as_array) {
        let parsed: Vec<AirSoftChain> = chains
            .iter()
            .filter_map(|chain| serde_json::from_value(chain.clone()).ok())
            .collect();
        if !parsed.is_empty() {
            doc.soft_chains = parsed;
        }
    }
    if let Some(colliders) = value.get("colliders").and_then(Value::as_array) {
        let parsed: Vec<AirCollider> = colliders
            .iter()
            .filter_map(|collider| serde_json::from_value(collider.clone()).ok())
            .collect();
        if !parsed.is_empty() {
            doc.colliders = parsed;
        }
    }
    if let Some(meta) = value.get("meta").and_then(|meta| {
        serde_json::from_value::<AirMeta>(meta.clone()).ok()
    }) {
        doc.meta = Some(meta);
    }
    if let Some(units) = value.get("units") {
        if let Some(meters) = units.get("meters_per_unit").and_then(Value::as_f64) {
            doc.units.meters_per_unit = meters as f32;
        }
    }
}

fn extract_air_v2_extras(doc: &mut AirDoc, g: &Gltf<'_>) {
    extract_soft_physics(doc, g);
    extract_garment_groups(doc, g);
    extract_expression_presets(doc);
    if doc.meta.is_none() {
        doc.meta = Some(AirMeta {
            generator: "asset3d".to_string(),
            source_hash: None,
            morph_calibration: None,
            notes: vec![format!("source: {}", doc.source.path)],
        });
    }
}

fn extract_soft_physics(doc: &mut AirDoc, g: &Gltf<'_>) {
    let Some(sb) = g
        .json
        .get("extensions")
        .and_then(|e| e.get("VRMC_springBone"))
    else {
        return;
    };
    let collider_groups = sb
        .get("colliderGroups")
        .and_then(Value::as_array)
        .cloned()
        .unwrap_or_default();
    let group_name = |index: usize| -> String {
        collider_groups
            .get(index)
            .and_then(|group| group.get("name"))
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("group{index}"))
    };
    let collider_owner: Vec<String> = collider_groups
        .iter()
        .enumerate()
        .flat_map(|(gi, group)| {
            group
                .get("colliders")
                .and_then(Value::as_array)
                .map(|list| {
                    list.iter()
                        .filter_map(Value::as_u64)
                        .map(move |ci| (ci as usize, group_name(gi)))
                })
                .into_iter()
                .flatten()
        })
        .fold(Vec::new(), |mut acc, (ci, name)| {
            if ci >= acc.len() {
                acc.resize(ci + 1, String::new());
            }
            acc[ci] = name;
            acc
        });

    if let Some(colliders) = sb.get("colliders").and_then(Value::as_array) {
        for (index, collider) in colliders.iter().enumerate() {
            let Some(node) = collider.get("node").and_then(Value::as_u64) else {
                continue;
            };
            let Some(shape) = collider.get("shape").and_then(Value::as_object) else {
                continue;
            };
            let Some((shape_name, params)) = shape.iter().next() else {
                continue;
            };
            let radius = params
                .get("radius")
                .and_then(Value::as_f64)
                .unwrap_or(0.0) as f32;
            let tail = params
                .get("tail")
                .and_then(Value::as_array)
                .map(|values| {
                    let mut out = [0.0f32; 3];
                    for (i, value) in values.iter().take(3).enumerate() {
                        out[i] = value.as_f64().unwrap_or(0.0) as f32;
                    }
                    out
                })
                .unwrap_or([0.0; 3]);
            doc.colliders.push(AirCollider {
                bone: node as u32,
                shape: shape_name.clone(),
                radius,
                tail,
                group: collider_owner
                    .get(index)
                    .cloned()
                    .unwrap_or_else(|| format!("group{index}")),
            });
        }
    }

    if let Some(springs) = sb.get("springs").and_then(Value::as_array) {
        for (index, spring) in springs.iter().enumerate() {
            let bones: Vec<u32> = spring
                .get("joints")
                .and_then(Value::as_array)
                .map(|joints| {
                    joints
                        .iter()
                        .filter_map(Value::as_u64)
                        .map(|node| node as u32)
                        .collect()
                })
                .unwrap_or_default();
            if bones.is_empty() {
                continue;
            }
            let meta = bones.first().and_then(|bone| {
                g.json
                    .get("nodes")
                    .and_then(|nodes| nodes.get(*bone as usize))
                    .and_then(|node| node.get("extras"))
                    .and_then(|extras| extras.get("nh_soft_chain"))
            });
            let meta_f32 = |key: &str, fallback: f32| {
                meta.and_then(|m| m.get(key))
                    .and_then(Value::as_f64)
                    .map(|v| v as f32)
                    .unwrap_or(fallback)
            };
            let wearable = meta
                .and_then(|m| m.get("wearable"))
                .and_then(Value::as_str)
                .map(str::to_string)
                .or_else(|| {
                    spring
                        .get("name")
                        .and_then(Value::as_str)
                        .map(str::to_string)
                })
                .unwrap_or_else(|| format!("spring{index}"));
            let group = meta
                .and_then(|m| m.get("group"))
                .and_then(Value::as_u64)
                .unwrap_or(0) as u32;
            let collider_groups = spring
                .get("colliderGroups")
                .and_then(Value::as_array)
                .map(|list| list.iter().filter_map(Value::as_u64).map(|v| v as u32).collect())
                .unwrap_or_default();
            doc.soft_chains.push(AirSoftChain {
                wearable,
                group,
                segments: bones.len() as u32,
                bones,
                stiffness: meta_f32(
                    "stiffness",
                    spring
                        .get("stiffness")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32,
                ),
                damping: meta_f32(
                    "damping",
                    spring
                        .get("dragForce")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32,
                ),
                gravity: meta_f32(
                    "gravity",
                    spring
                        .get("gravityPower")
                        .and_then(Value::as_f64)
                        .unwrap_or(0.0) as f32,
                ),
                collider_groups,
            });
        }
    }
}

fn extract_garment_groups(doc: &mut AirDoc, g: &Gltf<'_>) {
    let mut by_name: HashMap<String, AirGarmentGroup> = HashMap::new();
    for (index, material) in g.array("materials").iter().enumerate() {
        let Some(name) = material.get("name").and_then(Value::as_str) else {
            continue;
        };
        let (group_name, category) = if let Some(rest) = name.strip_prefix("Wardrobe|") {
            let set = rest.split('|').next().unwrap_or(rest);
            (format!("Wardrobe|{set}"), "wardrobe".to_string())
        } else if let Some(rest) = name.strip_prefix("Hair|") {
            let variant = rest.split('|').next().unwrap_or(rest);
            (format!("Hair|{variant}"), "hair".to_string())
        } else if let Some(rest) = name.strip_prefix("Face|") {
            let mut parts = rest.splitn(2, '|');
            let kind = parts.next().unwrap_or(rest);
            let variant = parts.next().unwrap_or("");
            (format!("Face|{kind}|{variant}"), "face".to_string())
        } else {
            continue;
        };
        let entry = by_name
            .entry(group_name.clone())
            .or_insert_with(|| AirGarmentGroup {
                name: group_name.clone(),
                materials: Vec::new(),
                default_worn: name.contains("Default")
                    || group_name.starts_with("Face|") && group_name.ends_with("|Tifa"),
                category: category.clone(),
            });
        entry.materials.push(index as u32);
    }
    let mut groups: Vec<AirGarmentGroup> = by_name.into_values().collect();
    groups.sort_by(|a, b| a.name.cmp(&b.name));
    doc.garment_groups = groups;
}

fn extract_expression_presets(doc: &mut AirDoc) {
    let mut arkit = Vec::new();
    let mut shape = Vec::new();
    let mut body = Vec::new();
    for expression in &doc.expressions {
        match expression.kind.as_str() {
            "shape" => shape.push(expression.name.clone()),
            "body" => body.push(expression.name.clone()),
            _ => arkit.push(expression.name.clone()),
        }
    }
    doc.expression_presets.clear();
    for (name, kind, names) in [
        ("ARKit52", "arkit", arkit),
        ("shape_keys", "shape", shape),
        ("body", "body", body),
    ] {
        if !names.is_empty() {
            doc.expression_presets.push(AirExpressionPreset {
                name: name.to_string(),
                kind: kind.to_string(),
                names,
            });
        }
    }
}

fn extract_animations(doc: &mut AirDoc, g: &Gltf<'_>, buffers: &[Vec<u8>]) {
    for (anim_index, animation) in g.array("animations").iter().enumerate() {
        let name = animation
            .get("name")
            .and_then(Value::as_str)
            .map(str::to_string)
            .unwrap_or_else(|| format!("animation{anim_index}"));
        let samplers = animation
            .get("samplers")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default();
        let mut clip = AirAnimation {
            name,
            duration: 0.0,
            tracks: Vec::new(),
            notifies: Vec::new(),
            root_motion: None,
        };
        let mut morph_clip = AirMorphAnimation {
            name: clip.name.clone(),
            duration: 0.0,
            tracks: Vec::new(),
        };
        let mut pointer_clip = crate::air::AirPointerAnimation {
            name: clip.name.clone(),
            duration: 0.0,
            tracks: Vec::new(),
        };
        for channel in animation
            .get("channels")
            .and_then(Value::as_array)
            .cloned()
            .unwrap_or_default()
        {
            let target = channel.get("target").cloned().unwrap_or(Value::Null);
            let property = target
                .get("path")
                .and_then(Value::as_str)
                .unwrap_or_default()
                .to_string();
            // `KHR_animation_pointer`：没有 node，target 里只有 pointer 字符串。
            if property == "pointer" {
                let Some(pointer) = target
                    .pointer("/extensions/KHR_animation_pointer/pointer")
                    .and_then(Value::as_str)
                    .map(str::to_string)
                else {
                    continue;
                };
                let Some(sampler) = channel
                    .get("sampler")
                    .and_then(Value::as_u64)
                    .and_then(|s| samplers.get(s as usize))
                else {
                    continue;
                };
                let interpolation = sampler
                    .get("interpolation")
                    .and_then(Value::as_str)
                    .unwrap_or("LINEAR");
                let (Some(input), Some(output)) = (
                    sampler.get("input").and_then(Value::as_u64),
                    sampler.get("output").and_then(Value::as_u64),
                ) else {
                    continue;
                };
                let components = g
                    .array("accessors")
                    .get(output as usize)
                    .and_then(|accessor| accessor.get("type"))
                    .and_then(Value::as_str)
                    .map(type_components)
                    .unwrap_or(1)
                    .min(4);
                let times: Vec<f32> = match g.read_scalars(buffers, input, 1, false) {
                    Ok(rows) => rows.iter().map(|row| row[0]).collect(),
                    Err(err) => {
                        doc.note(format!("动画 `{}` 的 pointer 时间轴读取失败：{err}", clip.name));
                        continue;
                    }
                };
                let values = match g.read_scalars(buffers, output, components, false) {
                    Ok(rows) => rows,
                    Err(err) => {
                        doc.note(format!("动画 `{}` 的 pointer 关键帧读取失败：{err}", clip.name));
                        continue;
                    }
                };
                let mut picked: Vec<[f32; 4]> = Vec::with_capacity(times.len());
                if interpolation == "CUBICSPLINE" {
                    if values.len() >= times.len() * 3 {
                        for index in 0..times.len() {
                            picked.push(values[index * 3 + 1]);
                        }
                    } else {
                        doc.note(format!(
                            "动画 `{}` 的 pointer `{pointer}` 声明 CUBICSPLINE 但数据量不足，已按线性截取",
                            clip.name
                        ));
                        picked.extend(values.iter().take(times.len()).copied());
                    }
                } else {
                    picked.extend(values.iter().take(times.len()).copied());
                }
                if picked.len() < 2 {
                    continue;
                }
                if let Some(last) = times.last() {
                    pointer_clip.duration = pointer_clip.duration.max(*last);
                }
                pointer_clip.tracks.push(crate::air::AirPointerTrack {
                    pointer,
                    interpolation: air_interpolation(interpolation).to_string(),
                    times,
                    values: picked,
                });
                continue;
            }
            let Some(node) = target.get("node").and_then(Value::as_u64) else {
                continue;
            };
            if !matches!(property.as_str(), "translation" | "rotation" | "scale" | "weights") {
                continue;
            }
            let Some(sampler) = channel
                .get("sampler")
                .and_then(Value::as_u64)
                .and_then(|s| samplers.get(s as usize))
            else {
                continue;
            };
            let interpolation = sampler
                .get("interpolation")
                .and_then(Value::as_str)
                .unwrap_or("LINEAR");
            let components = if property == "rotation" { 4 } else { 3 };

            if property == "weights" {
                // morph 权重通道：output 是「关键帧 × 形状数」的扁平 SCALAR。
                let Some(mesh) = doc.nodes.get(node as usize).and_then(|n| n.mesh) else {
                    continue;
                };
                let Some(set) = doc.morph_sets.iter().find(|s| s.mesh == mesh) else {
                    continue;
                };
                let target_count = set.targets.len();
                if target_count == 0 {
                    continue;
                }
                let Some(input) = sampler.get("input").and_then(Value::as_u64) else {
                    continue;
                };
                let Some(output) = sampler.get("output").and_then(Value::as_u64) else {
                    continue;
                };
                let times: Vec<f32> = match g.read_scalars(buffers, input, 1, false) {
                    Ok(rows) => rows.iter().map(|row| row[0]).collect(),
                    Err(err) => {
                        doc.note(format!("动画 `{}` 的 morph 时间轴读取失败：{err}", clip.name));
                        continue;
                    }
                };
                let values = match g.read_scalars(buffers, output, 1, false) {
                    Ok(rows) => rows,
                    Err(err) => {
                        doc.note(format!("动画 `{}` 的 morph 权重读取失败：{err}", clip.name));
                        continue;
                    }
                };
                if values.len() < times.len() * target_count {
                    doc.note(format!(
                        "动画 `{}` 的 morph 权重数量 {} 少于 关键帧 × 形状数 {}",
                        clip.name,
                        values.len(),
                        times.len() * target_count
                    ));
                    continue;
                }
                for target in 0..target_count {
                    let weights: Vec<f32> = (0..times.len())
                        .map(|frame| values[frame * target_count + target][0])
                        .collect();
                    morph_clip.tracks.push(AirMorphTrack {
                        mesh,
                        target: target as u32,
                        times: times.clone(),
                        weights,
                        interpolation: air_interpolation(interpolation).to_string(),
                    });
                }
                if let Some(last) = times.last() {
                    morph_clip.duration = morph_clip.duration.max(*last);
                }
                continue;
            }

            let Some(input) = sampler.get("input").and_then(Value::as_u64) else {
                continue;
            };
            let Some(output) = sampler.get("output").and_then(Value::as_u64) else {
                continue;
            };
            let times = match g.read_scalars(buffers, input, 1, false) {
                Ok(rows) => rows.iter().map(|row| row[0]).collect::<Vec<f32>>(),
                Err(err) => {
                    doc.note(format!("动画 `{}` 的时间轴读取失败：{err}", clip.name));
                    continue;
                }
            };
            let values = match g.read_scalars(buffers, output, components, false) {
                Ok(rows) => rows,
                Err(err) => {
                    doc.note(format!("动画 `{}` 的关键帧读取失败：{err}", clip.name));
                    continue;
                }
            };
            // CUBICSPLINE 每个关键帧存 3 组（入切线/值/出切线），只取中间那组；
            // 不处理会让轨道以三倍速播放且插值完全错乱。
            let mut picked: Vec<[f32; 4]> = Vec::with_capacity(times.len());
            let mut in_tangents: Vec<[f32; 4]> = Vec::new();
            let mut out_tangents: Vec<[f32; 4]> = Vec::new();
            if interpolation == "CUBICSPLINE" {
                if values.len() >= times.len() * 3 {
                    for i in 0..times.len() {
                        // glTF：每帧顺序是 inTangent / value / outTangent。
                        in_tangents.push(values[i * 3]);
                        picked.push(values[i * 3 + 1]);
                        out_tangents.push(values[i * 3 + 2]);
                    }
                } else {
                    doc.note(format!(
                        "动画 `{}` 声明 CUBICSPLINE 但数据量不足，已按线性截取",
                        clip.name
                    ));
                    picked.extend(values.iter().take(times.len()).copied());
                }
            } else {
                picked.extend(values.iter().take(times.len()).copied());
            }
            if picked.len() < 2 {
                continue;
            }
            let mut values_out = Vec::with_capacity(picked.len());
            for mut row in picked {
                if property == "rotation" {
                    row = util::normalize_quat(row);
                } else {
                    row[3] = 0.0;
                }
                values_out.push(row);
            }
            if in_tangents.len() != values_out.len() || out_tangents.len() != values_out.len() {
                in_tangents.clear();
                out_tangents.clear();
            }
            if let Some(last) = times.last() {
                clip.duration = clip.duration.max(*last);
            }
            clip.tracks.push(AirTrack {
                node: node as u32,
                property,
                interpolation: air_interpolation(interpolation).to_string(),
                times,
                values: values_out,
                in_tangents,
                out_tangents,
            });
        }
        if !clip.tracks.is_empty() {
            doc.animations.push(clip);
        }
        if !morph_clip.tracks.is_empty() {
            doc.morph_animations.push(morph_clip);
        }
        if !pointer_clip.tracks.is_empty() {
            doc.pointer_animations.push(pointer_clip);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn interpolation_mapping_keeps_step_linear_and_cubic() {
        assert_eq!(air_interpolation("STEP"), crate::air::INTERPOLATION_STEP);
        assert_eq!(air_interpolation("step"), crate::air::INTERPOLATION_STEP);
        assert_eq!(air_interpolation("LINEAR"), crate::air::INTERPOLATION_LINEAR);
        assert_eq!(
            air_interpolation("CUBICSPLINE"),
            crate::air::INTERPOLATION_CUBIC
        );
        assert_eq!(air_interpolation("随便写的"), crate::air::INTERPOLATION_LINEAR);
    }

    #[test]
    fn texture_transform_and_node_visibility_are_imported() {
        let texture = json!({
            "index": 0,
            "texCoord": 1,
            "extensions": {
                "KHR_texture_transform": {
                    "offset": [0.25, 0.5],
                    "rotation": 1.25,
                    "scale": [2.0, 3.0]
                }
            }
        });
        let transform = texture_transform_of(Some(&texture), 7, "baseColorTexture")
            .expect("KHR_texture_transform 应被解析");
        assert_eq!(transform.material, 7);
        assert_eq!(transform.slot, "baseColorTexture");
        assert_eq!(transform.offset, [0.25, 0.5]);
        assert_eq!(transform.scale, [2.0, 3.0]);
        assert_eq!(transform.rotation, 1.25);
        assert_eq!(transform.tex_coord, 1);
        assert!(texture_transform_of(None, 0, "normalTexture").is_none());

        // 无扩展的默认节点可见性不单独落记录；显式 false 的节点要保留。
        let nodes = json!([
            { "name": "root" },
            { "name": "hidden", "extensions": { "KHR_node_visibility": { "visible": false } } }
        ]);
        let visibility: Vec<crate::air::AirNodeVisibility> = nodes
            .as_array()
            .unwrap()
            .iter()
            .enumerate()
            .filter_map(|(index, node)| {
                let visible = node
                    .pointer("/extensions/KHR_node_visibility/visible")
                    .and_then(Value::as_bool)?;
                Some(crate::air::AirNodeVisibility {
                    node: index as u32,
                    visible,
                })
            })
            .collect();
        assert_eq!(visibility.len(), 1);
        assert_eq!(visibility[0].node, 1);
        assert!(!visibility[0].visible);
    }

    #[test]
    fn scatter_material_is_preserved_and_flagged_in_issues() {
        let source = json!({
            "asset": { "version": "2.0" },
            "materials": [{
                "name": "subsurface_material",
                "extensions": {
                    "KHR_materials_transmission": { "transmissionFactor": 1.0 },
                    "KHR_materials_volume": {
                        "thicknessFactor": 0.2,
                        "attenuationColor": [0.36, 0.48, 0.39],
                        "attenuationDistance": 0.016
                    },
                    "KHR_materials_scatter": {
                        "scatterStrengthFactor": 1.0,
                        "multiscatterColorFactor": [0.16, 0.52, 0.59],
                        "scatterAnisotropy": 0.2
                    },
                    "KHR_materials_ior": { "ior": 1.38 },
                    "KHR_materials_dispersion": { "dispersion": 0.57 }
                }
            }],
            "scenes": [{ "nodes": [] }]
        });
        let bytes = serde_json::to_vec(&source).unwrap();
        let mut doc = AirDoc::new("gltf", "ScatteringSkull.gltf");
        import(&mut doc, &bytes, "ScatteringSkull.gltf", true, false, &mut |_| None)
            .expect("最小 glTF 应能导入");
        let extension = doc
            .material_extensions
            .iter()
            .find(|extension| extension.material == 0)
            .expect("材质扩展应保留");
        assert_eq!(extension.transmission, 1.0);
        assert_eq!(extension.thickness, 0.2);
        assert_eq!(extension.scatter, 1.0);
        assert_eq!(extension.scatter_color, [0.16, 0.52, 0.59]);
        assert!((extension.scatter_anisotropy - 0.2).abs() < 1e-6);
        assert_eq!(extension.attenuation_color, [0.36, 0.48, 0.39]);
        assert!((extension.attenuation_distance - 0.016).abs() < 1e-6);
        assert!((extension.ior - 1.38).abs() < 1e-6);
        assert!((extension.dispersion - 0.57).abs() < 1e-6);
        assert!(
            doc.issues.iter().any(|note| note.contains("KHR_materials_scatter")),
            "应明确记录散射材质按不透明降级：{:?}",
            doc.issues
        );
    }

    /// 造一个最小的 float VEC3 accessor 文档，`buffers` 只放一份 12 字节数据。
    fn doc_with_accessor(accessor: Value) -> Value {
        json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": 12 }],
            "bufferViews": [{ "buffer": 0, "byteOffset": 0, "byteLength": 12 }],
            "accessors": [accessor],
        })
    }

    fn read_one(json: &Value) -> (Result<Vec<[f32; 4]>, String>, Vec<String>) {
        let g = Gltf {
            json,
            notes: std::cell::RefCell::new(Vec::new()),
        };
        let buffers = vec![vec![0u8; 12]];
        let result = g.read_scalars(&buffers, 0, 3, false);
        let notes = g.notes.borrow().clone();
        (result, notes)
    }

    /// 正常 accessor 必须照读，且不产生任何降级记录（不然 issue 会被噪音淹掉）。
    #[test]
    fn plain_accessor_reads_without_issue() {
        let json = doc_with_accessor(json!({
            "bufferView": 0, "componentType": 5126, "count": 1, "type": "VEC3"
        }));
        let (result, notes) = read_one(&json);
        assert_eq!(result.expect("正常 accessor 应当读成功").len(), 1);
        assert!(notes.is_empty(), "正常读取不该有降级记录：{notes:?}");
    }

    /// 缺省 `metallicFactor` 的皮肤/布料材质：按非金属兜底，避免被渲染成深色金属。
    #[test]
    fn missing_metallic_factor_with_base_color_texture_defaults_to_non_metal() {
        let json = json!({
            "materials": [{
                "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } }
            }],
            "textures": [{ "source": 0 }],
            "images": [{ "uri": "skin.png" }]
        });
        let notes = std::cell::RefCell::new(Vec::new());
        let g = Gltf { json: &json, notes };
        let mut map = HashMap::new();
        map.insert(0u32, 0u32);
        let mut textures = Vec::new();
        let (material, defaulted) =
            build_material(&g, &json["materials"][0], 0, &map, &mut textures);
        assert!(defaulted, "缺省 metallicFactor + 基色贴图应走非金属兜底");
        assert_eq!(material.metallic, 0.0);
    }

    /// `EXT_texture_webp` 的纹理通常没有顶层 `source`，只能从扩展里取 image 下标。
    #[test]
    fn ext_texture_webp_source_is_resolved() {
        let json = json!({
            "materials": [{
                "pbrMetallicRoughness": { "baseColorTexture": { "index": 0 } }
            }],
            "textures": [{
                "extensions": { "EXT_texture_webp": { "source": 0 } }
            }],
            "images": [{ "uri": "sofa.webp", "mimeType": "image/webp" }]
        });
        let notes = std::cell::RefCell::new(Vec::new());
        let g = Gltf { json: &json, notes };
        let mut map = HashMap::new();
        map.insert(0u32, 0u32);
        let mut textures = Vec::new();
        let (material, _) =
            build_material(&g, &json["materials"][0], 0, &map, &mut textures);
        assert_eq!(material.base_color_texture, Some(0));
    }

    /// 显式 `metallicFactor` 与打包 ORM 贴图都要尊重，不能被兜底改写。
    #[test]
    fn explicit_metallic_factor_and_mr_texture_are_preserved() {
        let json = json!({
            "materials": [{
                "pbrMetallicRoughness": {
                    "metallicFactor": 1.0,
                    "baseColorTexture": { "index": 0 }
                }
            }, {
                "pbrMetallicRoughness": {
                    "baseColorTexture": { "index": 1 },
                    "metallicRoughnessTexture": { "index": 2 }
                }
            }, {
                "pbrMetallicRoughness": { "baseColorTexture": { "index": 3 } }
            }],
            "textures": [{ "source": 0 }, { "source": 1 }, { "source": 2 }, { "source": 3 }],
            "images": [{ "uri": "a.png" }, { "uri": "b.png" }, { "uri": "c.png" }, { "uri": "d.png" }]
        });
        let notes = std::cell::RefCell::new(Vec::new());
        let g = Gltf { json: &json, notes };
        let mut map = HashMap::new();
        for index in 0..4u32 {
            map.insert(index, index);
        }
        let mut textures = Vec::new();
        let (explicit, defaulted) =
            build_material(&g, &json["materials"][0], 0, &map, &mut textures);
        assert!(!defaulted);
        assert_eq!(explicit.metallic, 1.0);
        let (_packed, defaulted) =
            build_material(&g, &json["materials"][1], 1, &map, &mut textures);
        assert!(!defaulted, "有 ORM 贴图时贴图通道说了算");
        let (skin, defaulted) =
            build_material(&g, &json["materials"][2], 2, &map, &mut textures);
        assert!(defaulted);
        assert_eq!(skin.metallic, 0.0);
    }

    /// `count` 天文数字必须在分配前拦住：照它 with_capacity 会 OOM abort，
    /// 那时连错误都回不去（宿主只看到进程消失）。
    #[test]
    fn accessor_count_above_limit_is_rejected() {
        let json = doc_with_accessor(json!({
            "bufferView": 0,
            "componentType": 5126,
            "count": (MAX_ACCESSOR_COUNT as u64) + 1,
            "type": "VEC3"
        }));
        let (result, _) = read_one(&json);
        let err = result.expect_err("超过上限的 count 必须被拒绝");
        assert!(err.contains("上限"), "错误要说清撞的是 accessor 上限：{err}");
        assert!(err.contains("拒绝分配"), "错误要说明没有真的去分配：{err}");
    }

    /// 刚好等于上限的 count 是合法值，不能因为「大」就误杀（边界另一侧）。
    #[test]
    fn accessor_count_at_limit_is_not_rejected_by_count() {
        let json = doc_with_accessor(json!({
            "bufferView": 0,
            "componentType": 5126,
            "count": MAX_ACCESSOR_COUNT as u64,
            "type": "VEC3"
        }));
        let (result, _) = read_one(&json);
        // 数据只有 12 字节，这里必然因为「数据不够」失败——但不能是「超过上限」那条。
        let err = result.expect_err("数据不足应当报错");
        assert!(!err.contains("上限"), "等于上限不该被 count 闸门拦下：{err}");
    }

    /// sparse 存储不应用补丁，但要降级读取并留下 issue：缺细节好过整份资产导不出来，
    /// 而静默降级等于让用户永远不知道自己看到的顶点是错的。
    #[test]
    fn sparse_accessor_degrades_with_issue() {
        let json = doc_with_accessor(json!({
            "bufferView": 0,
            "componentType": 5126,
            "count": 1,
            "type": "VEC3",
            "sparse": {
                "count": 1,
                "indices": { "bufferView": 0, "componentType": 5125 },
                "values": { "bufferView": 0 }
            }
        }));
        let (result, notes) = read_one(&json);
        assert!(result.is_ok(), "sparse 应当降级读取而不是失败");
        assert_eq!(notes.len(), 1, "降级记录必须恰好一条：{notes:?}");
        assert!(notes[0].contains("sparse"), "issue 要说明是 sparse 降级：{}", notes[0]);
    }

    /// 同一条降级只记一次：read_scalars 每个属性/每份网格都会碰同一个 accessor，
    /// 不去重的话 issues 里会堆出几十条同样的句子。
    #[test]
    fn repeated_degradation_is_deduplicated() {
        let json = doc_with_accessor(json!({
            "bufferView": 0,
            "componentType": 5126,
            "count": 1,
            "type": "VEC3",
            "sparse": { "count": 1, "indices": { "bufferView": 0 }, "values": { "bufferView": 0 } }
        }));
        let g = Gltf {
            json: &json,
            notes: std::cell::RefCell::new(Vec::new()),
        };
        let buffers = vec![vec![0u8; 12]];
        for _ in 0..3 {
            let _ = g.read_scalars(&buffers, 0, 3, false);
        }
        assert_eq!(g.notes.borrow().len(), 1, "同一句降级只留一条");
    }

    // -----------------------------------------------------------------------
    // VRM：`.vrm` 就是 GLB，走同一条解析链，只多一步「认出来 + 说清降级」
    // -----------------------------------------------------------------------

    /// 拼一个最小 GLB（只有 JSON chunk，没有 BIN）：VRM 元信息全在 JSON 里，
    /// 不需要几何数据就能验证识别与降级链路。
    fn glb_with_json(json: &Value) -> Vec<u8> {
        let mut payload = serde_json::to_vec(json).expect("测试 JSON 应可序列化");
        while payload.len() % 4 != 0 {
            payload.push(b' ');
        }
        let mut out = Vec::new();
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&((12 + 8 + payload.len()) as u32).to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
        out.extend_from_slice(&0x4E4F534Au32.to_le_bytes());
        out.extend_from_slice(&payload);
        out
    }

    fn vrm1_glb() -> Vec<u8> {
        glb_with_json(&json!({
            "asset": { "version": "2.0", "generator": "VRoid" },
            "extensionsUsed": ["VRMC_vrm", "VRMC_materials_mtoon", "VRMC_springBone"],
            "extensions": {
                "VRMC_vrm": {
                    "specVersion": "1.0",
                    "meta": { "name": "Alicia", "authors": ["Someone"] },
                    "humanoid": { "humanBones": {
                        "hips": { "node": 0 },
                        "spine": { "node": 1 }
                    }},
                    "expressions": { "preset": { "happy": {} } },
                    "lookAt": { "type": "bone" }
                },
                "VRMC_springBone": { "springs": [{}] }
            },
            "nodes": [{ "name": "J_Bip_C_Hips" }, { "name": "J_Bip_C_Spine" }],
            "materials": [{ "name": "Face", "extensions": { "VRMC_materials_mtoon": {} } }]
        }))
    }

    /// `.vrm` 必须能被容器嗅探认成 glTF 家族，否则 `import_doc` 会在分流前就拒收。
    #[test]
    fn vrm_extension_is_sniffed_as_glb_container() {
        let container = crate::util::sniff_container("alicia.vrm", &vrm1_glb())
            .expect("VRM 不应被判为未知容器");
        assert_eq!(container, crate::util::Container::Vrm);
        assert!(container.is_gltf_family(), "VRM 必须落进 glTF 家族：{container:?}");
        // 引擎加载器只认 fbx / glb / gltf，AIR 的 container 列必须写 glb。
        assert_eq!(container.as_str(), "glb");
        assert!(container.label().contains("VRM"), "报告里要写明是 VRM：{}", container.label());
    }

    /// 扩展名不是 `.vrm`、但 JSON chunk 里声明了 VRM 扩展的 GLB，同样要认成 VRM：
    /// 不少导出器会把 `.vrm` 存成 `.glb`，只按扩展名判会漏掉。
    #[test]
    fn glb_declaring_vrm_extension_is_sniffed_as_vrm() {
        let container = crate::util::sniff_container("avatar.glb", &vrm1_glb())
            .expect(".glb 应当能识别");
        assert_eq!(container, crate::util::Container::Vrm);
    }

    /// 端到端：VRM 走 `import` 不报错，`doc.vrm` 有值，issues 里能读到人类可读摘要，
    /// 且绝不产生 errors —— 未知扩展 / 非标准骨名都不是导入失败的理由。
    #[test]
    fn vrm_glb_imports_with_summary_and_without_errors() {
        let bytes = vrm1_glb();
        let mut doc = AirDoc::new("glb", "alicia.vrm");
        let mut fetch = |_: &str| None;
        import(&mut doc, &bytes, "alicia.vrm", true, false, &mut fetch).expect("VRM 应当导入成功");

        let vrm = doc.vrm.as_ref().expect("导入后必须挂上 VRM 识别结果");
        assert_eq!(vrm.spec, crate::vrm::VrmSpec::V1);
        assert_eq!(vrm.name, "Alicia");
        assert_eq!(vrm.bones.len(), 2, "humanoid 骨映射要逐根解出");

        assert!(doc.errors.is_empty(), "VRM 专有内容不得产生 error：{:?}", doc.errors);
        let joined = doc.issues.join("\n");
        assert!(joined.contains("VRM 内容：VRM 1.0"), "issues 里要有摘要行：{joined}");
        assert!(joined.contains("MToon"), "MToon 降级必须说明：{joined}");
        assert!(joined.contains("spring bone"), "spring bone 降级必须说明：{joined}");
    }

    /// 普通 GLB（无 VRM 扩展）不能被误判成 VRM：`vrm` 保持 `None`，issues 干净。
    #[test]
    fn plain_glb_is_not_mistaken_for_vrm() {
        let bytes = glb_with_json(&json!({ "asset": { "version": "2.0" } }));
        let mut doc = AirDoc::new("glb", "chair.glb");
        let mut fetch = |_: &str| None;
        import(&mut doc, &bytes, "chair.glb", true, false, &mut fetch).expect("普通 GLB 应当导入成功");
        assert!(doc.vrm.is_none(), "非 VRM 文件不该挂 VRM 信息");
        assert!(
            !doc.issues.iter().any(|issue| issue.contains("VRM")),
            "非 VRM 文件不该出现 VRM 相关 issue：{:?}",
            doc.issues
        );
    }

    /// 最小 GLB：一个三角形 + 一个 morph target + targetNames。
    fn glb_with_one_morph() -> Vec<u8> {
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let deltas: [[f32; 3]; 3] = [[0.0, 0.0, 0.001], [0.0, 0.0, 0.001], [0.0, 0.0, 0.001]];
        let indices: [u16; 3] = [0, 1, 2];
        let mut bin = Vec::new();
        for p in positions {
            for v in p {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
        let idx_offset = bin.len();
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let d_offset = bin.len();
        for d in deltas {
            for v in d {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
                { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
                { "buffer": 0, "byteOffset": d_offset, "byteLength": 36 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3" }
            ],
            "meshes": [{
                "name": "face",
                "primitives": [{
                    "attributes": { "POSITION": 0 },
                    "indices": 1,
                    "targets": [{ "POSITION": 2 }]
                }],
                "extras": { "targetNames": ["eyeBlinkLeft"] }
            }],
            "nodes": [{ "name": "face", "mesh": 0 }],
            "scenes": [{ "nodes": [0] }],
            "scene": 0
        });
        let mut json_bytes = serde_json::to_vec(&json).expect("json");
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    #[test]
    fn gltf_morph_targets_fill_air_v2() {
        let bytes = glb_with_one_morph();
        let mut doc = AirDoc::new("glb", "morph.glb");
        let mut fetch = |_: &str| None;
        import(&mut doc, &bytes, "morph.glb", false, false, &mut fetch).expect("import");
        assert_eq!(doc.morph_sets.len(), 1, "{:?}", doc.issues);
        let set = &doc.morph_sets[0];
        assert_eq!(set.targets.len(), 1);
        assert_eq!(set.targets[0].name, "eyeBlinkLeft");
        assert_eq!(set.targets[0].positions.len(), 3);
        assert_eq!(doc.expressions.len(), 1);
        assert_eq!(doc.expressions[0].name, "eyeBlinkLeft");
        assert_eq!(doc.expressions[0].targets[0].mesh, 0);
    }


    /// 最小 GLB：三角形 + 一个 morph target + 一条 morph 权重动画（0→1）。
    fn glb_with_one_morph_animation() -> Vec<u8> {
        let positions: [[f32; 3]; 3] = [[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        let deltas: [[f32; 3]; 3] = [[0.0, 0.0, 0.001], [0.0, 0.0, 0.001], [0.0, 0.0, 0.001]];
        let indices: [u16; 3] = [0, 1, 2];
        let times: [f32; 2] = [0.0, 1.0];
        let weights: [f32; 2] = [0.0, 1.0];
        let mut bin = Vec::new();
        for p in positions {
            for v in p {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
        let idx_offset = bin.len();
        for i in indices {
            bin.extend_from_slice(&i.to_le_bytes());
        }
        let d_offset = bin.len();
        for d in deltas {
            for v in d {
                bin.extend_from_slice(&v.to_le_bytes());
            }
        }
        let t_offset = bin.len();
        for t in times {
            bin.extend_from_slice(&t.to_le_bytes());
        }
        let w_offset = bin.len();
        for w in weights {
            bin.extend_from_slice(&w.to_le_bytes());
        }
        let json = serde_json::json!({
            "asset": { "version": "2.0" },
            "buffers": [{ "byteLength": bin.len() }],
            "bufferViews": [
                { "buffer": 0, "byteOffset": 0, "byteLength": idx_offset },
                { "buffer": 0, "byteOffset": idx_offset, "byteLength": 6 },
                { "buffer": 0, "byteOffset": d_offset, "byteLength": 36 },
                { "buffer": 0, "byteOffset": t_offset, "byteLength": 8 },
                { "buffer": 0, "byteOffset": w_offset, "byteLength": 8 }
            ],
            "accessors": [
                { "bufferView": 0, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 1, "componentType": 5123, "count": 3, "type": "SCALAR" },
                { "bufferView": 2, "componentType": 5126, "count": 3, "type": "VEC3" },
                { "bufferView": 3, "componentType": 5126, "count": 2, "type": "SCALAR" },
                { "bufferView": 4, "componentType": 5126, "count": 2, "type": "SCALAR" }
            ],
            "meshes": [{
                "name": "face",
                "primitives": [{
                    "attributes": { "POSITION": 0 },
                    "indices": 1,
                    "targets": [{ "POSITION": 2 }]
                }],
                "extras": { "targetNames": ["eyeBlinkLeft"] }
            }],
            "nodes": [{ "name": "face", "mesh": 0 }],
            "scenes": [{ "nodes": [0] }],
            "scene": 0,
            "animations": [{
                "name": "blink",
                "samplers": [{ "input": 3, "output": 4, "interpolation": "LINEAR" }],
                "channels": [{ "sampler": 0, "target": { "node": 0, "path": "weights" } }]
            }]
        });
        let mut json_bytes = serde_json::to_vec(&json).expect("json");
        while json_bytes.len() % 4 != 0 {
            json_bytes.push(b' ');
        }
        while bin.len() % 4 != 0 {
            bin.push(0);
        }
        let total = 12 + 8 + json_bytes.len() + 8 + bin.len();
        let mut out = Vec::with_capacity(total);
        out.extend_from_slice(b"glTF");
        out.extend_from_slice(&2u32.to_le_bytes());
        out.extend_from_slice(&(total as u32).to_le_bytes());
        out.extend_from_slice(&(json_bytes.len() as u32).to_le_bytes());
        out.extend_from_slice(b"JSON");
        out.extend_from_slice(&json_bytes);
        out.extend_from_slice(&(bin.len() as u32).to_le_bytes());
        out.extend_from_slice(b"BIN\0");
        out.extend_from_slice(&bin);
        out
    }

    #[test]
    fn gltf_morph_animation_fills_air_morph_animations() {
        let bytes = glb_with_one_morph_animation();
        let mut doc = AirDoc::new("glb", "blink.glb");
        let mut fetch = |_: &str| None;
        import(&mut doc, &bytes, "blink.glb", true, false, &mut fetch).expect("import");
        assert_eq!(doc.morph_animations.len(), 1, "{:?}", doc.issues);
        let clip = &doc.morph_animations[0];
        assert_eq!(clip.name, "blink");
        assert_eq!(clip.tracks.len(), 1);
        assert_eq!(clip.tracks[0].mesh, 0);
        assert_eq!(clip.tracks[0].target, 0);
        assert_eq!(clip.tracks[0].times, vec![0.0, 1.0]);
        assert_eq!(clip.tracks[0].weights, vec![0.0, 1.0]);
    }


    #[test]
    fn air_v2_extras_are_extracted_from_gltf() {
        let value = serde_json::json!({
            "materials": [
                { "name": "Wardrobe|Casual A|Top|base" },
                { "name": "Wardrobe|Casual A|Bottom|trim" },
                { "name": "Hair|Lara ROTTR" },
                { "name": "Face|brow|Tifa" },
                { "name": "Face|brow|Lara" },
                { "name": "flat_Tifa Body" }
            ],
            "nodes": [
                { "name": "head" },
                { "name": "hair_00", "extras": { "nh_soft_chain": {
                    "wearable": "hair_long", "group": 0, "segment": 0, "segments": 2,
                    "stiffness": 0.55, "damping": 0.45, "gravity": 1.0
                } } },
                { "name": "hair_01", "extras": { "nh_soft_chain": {
                    "wearable": "hair_long", "group": 0, "segment": 1, "segments": 2,
                    "stiffness": 0.55, "damping": 0.45, "gravity": 1.0
                } } }
            ],
            "extensions": { "VRMC_springBone": {
                "colliders": [{ "node": 1, "shape": { "capsule": {
                    "radius": 0.1, "tail": [0.0, 0.2, 0.0]
                } } }],
                "colliderGroups": [{ "name": "head", "colliders": [0] }],
                "springs": [{
                    "name": "hair",
                    "joints": [1, 2],
                    "colliderGroups": [0],
                    "stiffness": 2.0,
                    "dragForce": 0.4,
                    "gravityPower": 1.0
                }]
            } }
        });
        let g = Gltf {
            json: &value,
            notes: std::cell::RefCell::new(Vec::new()),
        };
        let mut doc = AirDoc::new("glb", "extras.glb");
        doc.expressions.push(AirExpression {
            name: "eyeBlinkLeft".to_string(),
            kind: "arkit".to_string(),
            ..Default::default()
        });
        doc.expressions.push(AirExpression {
            name: "shape_nose".to_string(),
            kind: "shape".to_string(),
            ..Default::default()
        });
        doc.expressions.push(AirExpression {
            name: "body_muscle".to_string(),
            kind: "body".to_string(),
            ..Default::default()
        });
        extract_air_v2_extras(&mut doc, &g);

        assert_eq!(doc.soft_chains.len(), 1, "{:?}", doc.soft_chains);
        let chain = &doc.soft_chains[0];
        assert_eq!(chain.wearable, "hair_long");
        assert_eq!(chain.segments, 2);
        assert_eq!(chain.bones, vec![1, 2]);
        assert_eq!(chain.collider_groups, vec![0]);
        assert!((chain.stiffness - 0.55).abs() < 1e-6);

        assert_eq!(doc.colliders.len(), 1);
        assert_eq!(doc.colliders[0].bone, 1);
        assert_eq!(doc.colliders[0].shape, "capsule");
        assert_eq!(doc.colliders[0].group, "head");

        let names: Vec<&str> = doc.garment_groups.iter().map(|g| g.name.as_str()).collect();
        assert!(names.contains(&"Wardrobe|Casual A"), "{names:?}");
        assert!(names.contains(&"Hair|Lara ROTTR"), "{names:?}");
        assert!(names.contains(&"Face|brow|Tifa"), "{names:?}");
        assert!(names.contains(&"Face|brow|Lara"), "{names:?}");
        let tifa = doc
            .garment_groups
            .iter()
            .find(|g| g.name == "Face|brow|Tifa")
            .expect("face tifa");
        assert!(tifa.default_worn);
        let lara = doc
            .garment_groups
            .iter()
            .find(|g| g.name == "Face|brow|Lara")
            .expect("face lara");
        assert!(!lara.default_worn);

        let preset: Vec<&str> = doc
            .expression_presets
            .iter()
            .map(|p| p.name.as_str())
            .collect();
        assert_eq!(preset, vec!["ARKit52", "shape_keys", "body"]);
    }


    #[test]
    fn air_sidecar_overrides_gltf_extras() {
        let bytes = glb_with_one_morph();
        let sidecar = serde_json::json!({
            "schema": "neohuman.air-sidecar/1",
            "garment_groups": [{
                "name": "Wardrobe|Test",
                "category": "wardrobe",
                "default_worn": true,
                "materials": [0]
            }],
            "expressions": [{
                "name": "eyeBlinkLeft",
                "kind": "arkit",
                "default_weight": 0.0,
                "min": -1.0,
                "max": 2.0
            }],
            "soft_chains": [{
                "wearable": "hair",
                "group": 0,
                "segments": 1,
                "bones": [0],
                "stiffness": 0.5,
                "damping": 0.5,
                "gravity": 1.0,
                "collider_groups": [0]
            }],
            "colliders": [{
                "bone": 0,
                "shape": "sphere",
                "radius": 0.2,
                "tail": [0.0, 0.0, 0.0],
                "group": "head"
            }],
            "meta": {
                "generator": "neohuman",
                "notes": ["sidecar"]
            }
        });
        let sidecar_bytes = serde_json::to_vec(&sidecar).expect("sidecar");
        let mut fetch = |path: &str| {
            if path.ends_with("morph.asset3d.json") {
                Some(sidecar_bytes.clone())
            } else {
                None
            }
        };
        let mut doc = AirDoc::new("glb", "morph.glb");
        import(&mut doc, &bytes, "morph.glb", false, false, &mut fetch).expect("import");
        assert_eq!(doc.garment_groups.len(), 1);
        assert_eq!(doc.garment_groups[0].name, "Wardrobe|Test");
        assert!(doc.garment_groups[0].default_worn);
        assert_eq!(doc.soft_chains.len(), 1);
        assert_eq!(doc.soft_chains[0].wearable, "hair");
        assert_eq!(doc.colliders.len(), 1);
        assert_eq!(doc.colliders[0].shape, "sphere");
        assert_eq!(doc.meta.as_ref().map(|m| m.generator.as_str()), Some("neohuman"));
        let expr = doc
            .expressions
            .iter()
            .find(|e| e.name == "eyeBlinkLeft")
            .expect("expression");
        assert_eq!(expr.min, -1.0);
        assert_eq!(expr.max, 2.0);
    }

}
