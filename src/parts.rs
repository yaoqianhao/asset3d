//! 按部件组织：把「一个网格挂多个材质」拆成「一个部件一个网格」。
//!
//! 为什么需要：分块组织的角色/服装模型在 glTF 里通常是一张 mesh 下挂十几个
//! primitive、每个 primitive 一个材质；引擎侧又是**按部件加载贴图**的。合成一张
//! 大网格后，材质配置只能按材质给，做不到「同一个材质下不同部件配不同贴图」，
//! 部件名也无处安放。
//!
//! 拆分规则：
//!
//! 1. 只拆**有多个材质段**的网格；单段网格原样保留（绝大多数资产不受影响）；
//! 2. 每个材质段变成一个独立 `AirMesh` + 一个独立 `AirMaterial`（材质克隆，
//!    贴图仍按下标共享，不会复制贴图字节）；
//! 3. 原节点不再挂网格，改为在它下面**追加子节点**挂各部件——只追加、不重排，
//!    所以动画轨道指向的节点下标、蒙皮引用的关节下标都不受影响；
//! 4. 部件名默认取源材质名（用户可在视口里改名），重名自动加 ` #2`。
//!
//! 拆分后 `material_parts` 仍是每网格一段，AIR 结构对旧消费方保持兼容。

// 这个模块会被主程序、`export_core`（多个离线小工具共用）和视口分别编译，
// 每份副本只用得到其中一部分函数；按模块统一关掉 dead_code，避免一份副本的
// 「未使用」告警淹没真正的告警。
#![allow(dead_code)]

use std::collections::HashMap;

use crate::air::{AirDoc, AirMaterial, AirMesh, AirNode, MaterialPart};

/// 面板/绑定用的一次「部件」引用。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PartRef {
    pub mesh: usize,
    pub part: usize,
    pub material: Option<u32>,
    pub label: String,
}

/// 列出一份文档里的所有部件（按网格、再按材质段顺序）。
pub fn parts_of(doc: &AirDoc) -> Vec<PartRef> {
    let mut out = Vec::new();
    for (mesh_index, mesh) in doc.meshes.iter().enumerate() {
        if mesh.material_parts.is_empty() {
            out.push(PartRef {
                mesh: mesh_index,
                part: 0,
                material: None,
                label: fallback_label(&mesh.name, mesh_index),
            });
            continue;
        }
        for (part_index, part) in mesh.material_parts.iter().enumerate() {
            // 拆分后每个网格只有一个材质段，网格名就是部件名；未拆分的多段网格
            // 只能回退到材质名（同一材质下的多个部件本来就无法区分）。
            let label = if mesh.material_parts.len() == 1 && !mesh.name.trim().is_empty() {
                mesh.name.clone()
            } else if !part.material_name.trim().is_empty() {
                part.material_name.clone()
            } else if !mesh.name.trim().is_empty() {
                format!("{}.part{}", mesh.name, part_index + 1)
            } else {
                format!("part{}", part_index + 1)
            };
            out.push(PartRef {
                mesh: mesh_index,
                part: part_index,
                material: part.material,
                label,
            });
        }
    }
    out
}

/// 把多材质段的网格拆成按部件的独立网格/材质。返回新建的部件数。
pub fn split_by_parts(doc: &mut AirDoc) -> usize {
    let source_meshes = doc.meshes.len();
    let mut created = 0usize;

    for mesh_index in 0..source_meshes {
        let parts = doc.meshes[mesh_index].material_parts.clone();
        if parts.len() <= 1 {
            continue;
        }
        // 带 morph target 的网格不拆：morph 增量按「原网格顶点顺序」排列，拆成
        // 多个部件后每个部件的顶点子集不同，继续共用一份增量会错位（样本集
        // MorphStressTest 就是 Base + TestMaterial 两个 primitive 共用 8 个 morph）。
        // 保留多材质段仍能正常渲染；宁可少拆，也不要让 morph 动画看起来没生效。
        if doc
            .morph_sets
            .iter()
            .any(|set| set.mesh == mesh_index as u32)
        {
            continue;
        }
        // 没有节点挂载就没法建子节点：保留原样（宁可少拆，也不要造出孤儿网格）。
        let Some(node_index) = doc
            .nodes
            .iter()
            .position(|node| node.mesh == Some(mesh_index as u32))
        else {
            continue;
        };
        let (node_path, skin) = {
            let node = &doc.nodes[node_index];
            (node.path.clone(), node.skin.or(doc.meshes[mesh_index].skin))
        };

        // 同一材质被多个部件引用时才克隆：各自持有独立材质，互不影响。
        let mut claimed: std::collections::HashSet<u32> = std::collections::HashSet::new();
        let mut sub_meshes: Vec<AirMesh> = Vec::with_capacity(parts.len());
        for (part_index, part) in parts.iter().enumerate() {
            let mut sub = slice_part(doc, mesh_index, part, part_index);
            sub.node = node_path.clone();
            sub.skin = skin;
            if let Some(material_index) = part.material {
                let material_index = if claimed.insert(material_index) {
                    material_index
                } else {
                    // 后面用到的同名材质在材料表末尾追加一份克隆。
                    let mut cloned = doc.materials[material_index as usize].clone();
                    cloned.index = doc.materials.len() as u32;
                    let new_index = cloned.index;
                    doc.materials.push(cloned);
                    new_index
                };
                if let Some(slot) = sub.material_parts.first_mut() {
                    slot.material = Some(material_index);
                }
            }
            // 部件名：源材质名优先；重名加后缀，保证面板能区分。
            sub.name = unique_name(&sub.name, &doc.meshes, &sub_meshes);
            sub_meshes.push(sub);
        }

        // 第一个部件原地替换原网格，原节点继续挂着它；其余部件追加网格 + 子节点。
        // 这样节点/网格下标对动画、蒙皮都是稳定的（只动被拆的那一格）。
        let mut rest = sub_meshes.split_off(1);
        let first = sub_meshes.pop().expect("至少一个部件");
        doc.meshes[mesh_index] = first;
        created += rest.len();
        for sub in rest.drain(..) {
            let mesh_index_new = doc.meshes.len() as u32;
            let label = sub.name.clone();
            doc.meshes.push(sub);
            let path = if node_path.is_empty() {
                label.clone()
            } else {
                format!("{node_path}/{label}")
            };
            let path = unique_path(doc, path);
            let index = doc.nodes.len() as u32;
            doc.nodes.push(AirNode {
                index,
                name: label,
                path,
                parent: Some(node_index as u32),
                position: [0.0, 0.0, 0.0],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                mesh: Some(mesh_index_new),
                skin,
            });
        }
    }

    if created > 0 {
        doc.stats.node_count = doc.nodes.len() as u32;
        doc.stats.mesh_count = doc.meshes.len() as u32;
        doc.stats.material_count = doc.materials.len() as u32;
    }
    created
}

/// 取一个材质段的顶点/索引子集，生成单段网格。
fn slice_part(doc: &AirDoc, mesh_index: usize, part: &MaterialPart, part_index: usize) -> AirMesh {
    let source = &doc.meshes[mesh_index];
    let start = (part.triangle_offset as usize * 3).min(source.indices.len());
    let end = (start + part.triangle_count as usize * 3).min(source.indices.len());
    let mut sub = AirMesh {
        name: part_label(part, &source.name, part_index),
        node: source.node.clone(),
        skin: source.skin,
        ..Default::default()
    };

    let mut remap: HashMap<u32, u32> = HashMap::new();
    for &old in &source.indices[start..end] {
        let new = *remap.entry(old).or_insert_with(|| {
            let index = sub.positions.len() as u32;
            let at = old as usize;
            sub.positions
                .push(*source.positions.get(at).unwrap_or(&[0.0, 0.0, 0.0]));
            sub.normals.push(*source.normals.get(at).unwrap_or(&[0.0, 1.0, 0.0]));
            sub.uvs.push(*source.uvs.get(at).unwrap_or(&[0.0, 0.0]));
            if !source.joints.is_empty() {
                sub.joints.push(*source.joints.get(at).unwrap_or(&[0; 4]));
            }
            if !source.weights.is_empty() {
                sub.weights.push(*source.weights.get(at).unwrap_or(&[0.0; 4]));
            }
            index
        });
        sub.indices.push(new);
    }

    sub.aabb_min = [f32::INFINITY; 3];
    sub.aabb_max = [f32::NEG_INFINITY; 3];
    for position in &sub.positions {
        for axis in 0..3 {
            sub.aabb_min[axis] = sub.aabb_min[axis].min(position[axis]);
            sub.aabb_max[axis] = sub.aabb_max[axis].max(position[axis]);
        }
    }
    if sub.positions.is_empty() {
        sub.aabb_min = [0.0; 3];
        sub.aabb_max = [0.0; 3];
    }
    sub.material_parts.push(MaterialPart {
        material: part.material,
        material_name: part.material_name.clone(),
        triangle_offset: 0,
        triangle_count: (sub.indices.len() / 3) as u32,
    });
    sub.source_vertex_count = sub.positions.len() as u32;
    sub.source_face_count = (sub.indices.len() / 3) as u32;
    sub.source_triangle_count = (sub.indices.len() / 3) as u32;
    sub
}

fn part_label(part: &MaterialPart, mesh_name: &str, part_index: usize) -> String {
    if !part.material_name.trim().is_empty() {
        return part.material_name.clone();
    }
    if !mesh_name.trim().is_empty() {
        return format!("{mesh_name}.part{}", part_index + 1);
    }
    format!("part{}", part_index + 1)
}

fn fallback_label(mesh_name: &str, mesh_index: usize) -> String {
    if mesh_name.trim().is_empty() {
        format!("mesh{mesh_index}")
    } else {
        mesh_name.to_string()
    }
}

fn unique_name(name: &str, existing: &[AirMesh], pending: &[AirMesh]) -> String {
    let taken = |candidate: &str| {
        existing.iter().any(|mesh| mesh.name == candidate)
            || pending.iter().any(|mesh| mesh.name == candidate)
    };
    if !taken(name) {
        return name.to_string();
    }
    for n in 2..10_000 {
        let candidate = format!("{name} #{n}");
        if !taken(&candidate) {
            return candidate;
        }
    }
    format!("{name} #dup")
}

fn unique_path(doc: &AirDoc, path: String) -> String {
    if !doc.nodes.iter().any(|node| node.path == path) {
        return path;
    }
    for n in 2..10_000 {
        let candidate = format!("{path} #{n}");
        if !doc.nodes.iter().any(|node| node.path == candidate) {
            return candidate;
        }
    }
    format!("{path} #dup")
}

/// 删除一个网格（连同挂它的节点引用）。返回被删网格的名字。
///
/// 只动 `AirDoc` 里的网格表：几何、材质、贴图都随网格一起离开导出；节点只是
/// 不再引用它（节点本身保留，避免打乱动画/蒙皮引用的下标）。
pub fn remove_mesh(doc: &mut AirDoc, mesh_index: usize) -> Result<String, String> {
    if mesh_index >= doc.meshes.len() {
        return Err(format!("网格 #{mesh_index} 不存在"));
    }
    let removed = doc.meshes.remove(mesh_index);
    for node in &mut doc.nodes {
        match node.mesh {
            Some(index) if index as usize == mesh_index => node.mesh = None,
            Some(index) if index as usize > mesh_index => node.mesh = Some(index - 1),
            _ => {}
        }
    }
    doc.stats.mesh_count = doc.meshes.len() as u32;
    Ok(removed.name)
}

/// 只保留一个网格，删除其余全部（菜单里的「删除其它网格」）。
pub fn keep_only_mesh(doc: &mut AirDoc, mesh_index: usize) -> Result<usize, String> {
    if mesh_index >= doc.meshes.len() {
        return Err(format!("网格 #{mesh_index} 不存在"));
    }
    let mut removed = 0usize;
    for index in (0..doc.meshes.len()).rev() {
        if index != mesh_index {
            remove_mesh(doc, index)?;
            removed += 1;
        }
    }
    Ok(removed)
}

/// 重命名一个部件：同时改网格名与部件名（面板显示的就是部件名）。
pub fn rename_part(doc: &mut AirDoc, mesh_index: usize, part_index: usize, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("名字不能为空".to_string());
    }
    let mesh = doc
        .meshes
        .get_mut(mesh_index)
        .ok_or_else(|| format!("网格 #{mesh_index} 不存在"))?;
    if part_index >= mesh.material_parts.len() {
        return Err(format!("网格 #{mesh_index} 没有部件 #{part_index}"));
    }
    mesh.name = name.to_string();
    Ok(())
}

/// 重命名材质：同步它所有部件上的 `material_name`，面板按材质名回退时也一致。
pub fn rename_material(doc: &mut AirDoc, material_index: usize, name: &str) -> Result<(), String> {
    let name = name.trim();
    if name.is_empty() {
        return Err("名字不能为空".to_string());
    }
    let material = doc
        .materials
        .get_mut(material_index)
        .ok_or_else(|| format!("材质 #{material_index} 不存在"))?;
    material.name = name.to_string();
    for mesh in &mut doc.meshes {
        for part in &mut mesh.material_parts {
            if part.material == Some(material_index as u32) {
                part.material_name = name.to_string();
            }
        }
    }
    Ok(())
}

/// 一个材质克隆成部件独立材质（供导入后需要「同材质不同贴图」的场合复用）。
pub fn clone_material(doc: &mut AirDoc, source: usize) -> Option<u32> {
    let mut cloned: AirMaterial = doc.materials.get(source)?.clone();
    cloned.index = doc.materials.len() as u32;
    let index = cloned.index;
    doc.materials.push(cloned);
    Some(index)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::air::{AirMaterial, AirNode, MaterialPart};

    fn quad_mesh(parts: Vec<MaterialPart>) -> AirMesh {
        AirMesh {
            name: "body".to_string(),
            node: "Root/body".to_string(),
            positions: vec![
                [-1.0, 0.0, -1.0],
                [1.0, 0.0, -1.0],
                [1.0, 0.0, 1.0],
                [-1.0, 0.0, 1.0],
                [2.0, 0.0, 2.0],
                [3.0, 0.0, 2.0],
            ],
            normals: vec![[0.0, 1.0, 0.0]; 6],
            uvs: vec![[0.0, 0.0], [1.0, 0.0], [1.0, 1.0], [0.0, 1.0], [0.5, 0.5], [0.6, 0.6]],
            indices: vec![0, 1, 2, 0, 2, 3, 4, 5, 0],
            material_parts: parts,
            aabb_min: [-1.0, 0.0, -1.0],
            aabb_max: [3.0, 0.0, 2.0],
            ..Default::default()
        }
    }

    fn node(index: u32, name: &str, path: &str, mesh: Option<u32>) -> AirNode {
        AirNode {
            index,
            name: name.to_string(),
            path: path.to_string(),
            parent: None,
            position: [0.0; 3],
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0; 3],
            mesh,
            skin: None,
        }
    }

    fn doc_with(parts: Vec<MaterialPart>, materials: Vec<AirMaterial>) -> AirDoc {
        let mut doc = AirDoc::new("glb", "m.glb");
        doc.nodes = vec![node(0, "body", "Root/body", Some(0))];
        doc.meshes = vec![quad_mesh(parts)];
        doc.materials = materials;
        doc
    }

    fn mat(index: u32, name: &str) -> AirMaterial {
        AirMaterial {
            index,
            name: name.to_string(),
            base_color: [1.0; 4],
            metallic: 0.0,
            roughness: 0.8,
            ..Default::default()
        }
    }

    fn part(material: u32, name: &str, offset: u32, count: u32) -> MaterialPart {
        MaterialPart {
            material: Some(material),
            material_name: name.to_string(),
            triangle_offset: offset,
            triangle_count: count,
        }
    }

    #[test]
    fn multi_part_mesh_is_split_into_independent_parts() {
        let mut doc = doc_with(
            vec![part(0, "skin", 0, 2), part(1, "shirt", 2, 1)],
            vec![mat(0, "skin"), mat(1, "shirt")],
        );

        let created = split_by_parts(&mut doc);
        assert_eq!(created, 1, "拆成 2 个部件 = 原地 1 个 + 追加 1 个");
        assert_eq!(doc.meshes.len(), 2, "原网格被第一个部件替换 + 追加一个");
        assert_eq!(doc.materials.len(), 2, "两个部件本来就各用各的材质，不必克隆");
        // 原节点继续挂第一个部件，第二个部件挂在追加的子节点上
        assert_eq!(doc.nodes[0].mesh, Some(0));
        let children: Vec<&AirNode> = doc.nodes.iter().filter(|n| n.parent == Some(0)).collect();
        assert_eq!(children.len(), 1);
        assert_eq!(children[0].name, "shirt");
        // 每个部件只有一段材质，且材质下标互不相同
        let a = &doc.meshes[0];
        let b = &doc.meshes[1];
        assert_eq!(a.material_parts.len(), 1);
        assert_eq!(b.material_parts.len(), 1);
        assert_ne!(a.material_parts[0].material, b.material_parts[0].material);
        assert_eq!(a.material_parts[0].triangle_count, 2);
        assert_eq!(b.material_parts[0].triangle_count, 1);
        // 顶点/索引是子集，索引从 0 开始重新编号
        assert_eq!(a.indices.len(), 6);
        assert_eq!(b.indices.len(), 3);
        assert!(a.indices.iter().all(|i| (*i as usize) < a.positions.len()));
        assert!(b.indices.iter().all(|i| (*i as usize) < b.positions.len()));
        assert_eq!(a.uvs.len(), a.positions.len());
        assert_eq!(doc.stats.mesh_count, 2);
        assert_eq!(doc.stats.material_count, 2);
    }

    #[test]
    fn remove_mesh_remaps_node_references() {
        let mut doc = doc_with(vec![part(0, "a", 0, 3)], vec![mat(0, "a")]);
        let mut second = quad_mesh(vec![part(0, "b", 0, 3)]);
        second.name = "second".to_string();
        doc.meshes.push(second);
        doc.nodes.push(node(1, "extra", "Root/extra", Some(1)));

        let removed = remove_mesh(&mut doc, 0).expect("应能删除");
        assert_eq!(removed, "body");
        assert_eq!(doc.meshes.len(), 1);
        assert_eq!(doc.meshes[0].name, "second");
        // 原来挂 0 的节点不再挂网格；原来挂 1 的节点跟着前移成 0。
        assert_eq!(doc.nodes[0].mesh, None);
        assert_eq!(doc.nodes[1].mesh, Some(0));
        assert_eq!(doc.stats.mesh_count, 1);
    }

    #[test]
    fn keep_only_mesh_removes_the_rest() {
        let mut doc = doc_with(vec![part(0, "a", 0, 3)], vec![mat(0, "a")]);
        for name in ["b", "c"] {
            let mut extra = quad_mesh(vec![part(0, name, 0, 3)]);
            extra.name = name.to_string();
            doc.meshes.push(extra);
        }
        for (index, name) in [(1u32, "nb"), (2u32, "nc")] {
            doc.nodes.push(node(index, name, "Root/extra", Some(index)));
        }

        let removed = keep_only_mesh(&mut doc, 1).expect("应能保留");
        assert_eq!(removed, 2);
        assert_eq!(doc.meshes.len(), 1);
        assert_eq!(doc.meshes[0].name, "b");
        let references: Vec<Option<u32>> = doc.nodes.iter().map(|node| node.mesh).collect();
        assert_eq!(references, vec![None, Some(0), None]);
    }

    #[test]
    fn single_part_mesh_is_left_untouched() {
        let mut doc = doc_with(vec![part(0, "skin", 0, 3)], vec![mat(0, "skin")]);
        let created = split_by_parts(&mut doc);
        assert_eq!(created, 0);
        assert_eq!(doc.meshes.len(), 1);
        assert!(doc.nodes[0].mesh.is_some());
        assert_eq!(doc.materials.len(), 1);
    }

    #[test]
    fn split_keeps_material_textures_shared_by_index() {
        let mut skin = mat(0, "skin");
        skin.base_color_texture = Some(7);
        let mut doc = doc_with(
            vec![part(0, "skin", 0, 2), part(0, "skin", 2, 1)],
            vec![skin],
        );
        split_by_parts(&mut doc);
        // 两个部件共用源材质：第一个继续用原材质，第二个克隆一份，但都指向同一张
        // 贴图下标，不复制贴图字节。
        assert_eq!(doc.materials.len(), 2);
        assert_eq!(doc.materials[0].base_color_texture, Some(7));
        assert_eq!(doc.materials[1].base_color_texture, Some(7));
        // 同名部件要自动加后缀，面板才分得开
        assert_eq!(doc.meshes[0].name, "skin");
        assert_eq!(doc.meshes[1].name, "skin #2");
        // 独立材质互不影响：给第二个部件换贴图，第一个部件的材质不动。
        doc.materials[1].base_color_texture = Some(9);
        assert_eq!(doc.materials[0].base_color_texture, Some(7));
    }

    #[test]
    fn parts_of_reports_every_part_with_materials() {
        let mut doc = doc_with(
            vec![part(0, "skin", 0, 2), part(1, "shirt", 2, 1)],
            vec![mat(0, "skin"), mat(1, "shirt")],
        );
        let parts = parts_of(&doc);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].label, "skin");
        assert_eq!(parts[1].material, Some(1));
        split_by_parts(&mut doc);
        let parts = parts_of(&doc);
        assert_eq!(parts.len(), 2);
        assert_eq!(parts[0].label, "skin");
        assert_eq!(parts[1].label, "shirt");
    }

    #[test]
    fn rename_part_and_material_are_reflected_everywhere() {
        let mut doc = doc_with(vec![part(0, "skin", 0, 3)], vec![mat(0, "skin")]);
        rename_part(&mut doc, 0, 0, "脸部").unwrap();
        assert_eq!(doc.meshes[0].name, "脸部");
        assert_eq!(parts_of(&doc)[0].label, "脸部");

        rename_material(&mut doc, 0, "皮肤").unwrap();
        assert_eq!(doc.materials[0].name, "皮肤");
        assert_eq!(doc.meshes[0].material_parts[0].material_name, "皮肤");
        assert!(rename_part(&mut doc, 0, 0, "   ").is_err());
    }
}
