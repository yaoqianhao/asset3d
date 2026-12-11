//! 头发次级运动 + 碰撞烘焙。
//!
//! 很多角色（如 Tifa）的头发只有一两根“头发骨”，而且这些骨既不带头骨动画、
//! 也常挂在 `textured_body` 这类非头节点下：播放时头发要么纹丝不动、要么直接
//! 插进身体。这里做的是离线烘焙：
//!
//! 1. 识别名字里带 `hair` / `ponytail` / `braid` 等的骨骼，按父子关系组成链；
//! 2. 每根头发骨虚拟挂到头骨（保留绑定相对变换），逐帧跟随 + 低通惯性 + 重力；
//! 3. 用头、颈、胸、肩的球体近似身体，用头发长度采样点做碰撞推离；
//! 4. 把结果写成该动作的 `translation` / `rotation` 轨道，导出后引擎直接播放。
//!
//! 局限：碰撞是骨骼级球体近似，不是逐顶点布料；超长发丝仍可能穿过手臂这类
//! 细长部位。参数可在 `HairOptions` 里调。

use std::collections::{HashMap, HashSet};

use glam::{Mat4, Quat, Vec3};

use crate::air::{AirDoc, AirNode};

#[derive(Debug, Clone)]
pub struct HairOptions {
    /// 每帧向目标姿态靠拢的比例：越小越“拖”，惯性越强。
    pub stiffness: f32,
    /// 重力弯曲（弧度/秒）。
    pub gravity: f32,
    /// 碰撞球半径缩放。
    pub collider_scale: f32,
    /// 采样帧率。
    pub fps: f32,
}

impl Default for HairOptions {
    fn default() -> Self {
        Self {
            stiffness: 0.35,
            gravity: 0.9,
            collider_scale: 1.0,
            fps: 30.0,
        }
    }
}

#[derive(Debug, Clone, Default)]
pub struct HairReport {
    pub chains: usize,
    pub bones: usize,
    pub colliders: usize,
    pub clips: usize,
    pub keys: usize,
}

impl HairReport {
    pub fn is_empty(&self) -> bool {
        self.bones == 0
    }

    pub fn summary(&self) -> String {
        format!(
            "头发物理：{} 条链 / {} 根骨 / {} 个碰撞体，烘焙 {} 条动作（{} 个关键帧）",
            self.chains, self.bones, self.colliders, self.clips, self.keys
        )
    }
}

fn is_hair_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    [
        "hair",
        "ponytail",
        "braid",
        "bangs",
        "ahoge",
        "twintail",
        "hairs",
    ]
    .iter()
    .any(|keyword| lower.contains(keyword))
}

fn find_head(nodes: &[AirNode]) -> Option<u32> {
    nodes
        .iter()
        .enumerate()
        .find(|(_, node)| node.name.eq_ignore_ascii_case("head"))
        .map(|(index, _)| index as u32)
        .or_else(|| {
            nodes
                .iter()
                .enumerate()
                .find(|(_, node)| node.name.to_ascii_lowercase().contains("head"))
                .map(|(index, _)| index as u32)
        })
}

fn local_matrix(node: &AirNode) -> Mat4 {
    Mat4::from_scale_rotation_translation(
        Vec3::from_array(node.scale),
        Quat::from_xyzw(
            node.rotation[0],
            node.rotation[1],
            node.rotation[2],
            node.rotation[3],
        )
        .normalize(),
        Vec3::from_array(node.position),
    )
}

fn rest_world(nodes: &[AirNode]) -> Vec<Mat4> {
    fn solve(index: usize, nodes: &[AirNode], cache: &mut Vec<Option<Mat4>>) -> Mat4 {
        if let Some(matrix) = cache[index] {
            return matrix;
        }
        let node = &nodes[index];
        let local = local_matrix(node);
        let world = match node.parent {
            Some(parent) if (parent as usize) < nodes.len() => {
                solve(parent as usize, nodes, cache) * local
            }
            _ => local,
        };
        cache[index] = Some(world);
        world
    }
    let mut cache = vec![None; nodes.len()];
    (0..nodes.len())
        .map(|index| solve(index, nodes, &mut cache))
        .collect()
}

/// 按父子关系把头发骨切成链（根在前、梢在后）。
pub fn detect_chains(doc: &AirDoc) -> Vec<Vec<u32>> {
    let nodes = &doc.nodes;
    let hair: HashSet<u32> = nodes
        .iter()
        .enumerate()
        .filter(|(_, node)| is_hair_name(&node.name))
        .map(|(index, _)| index as u32)
        .collect();
    let mut chains: Vec<Vec<u32>> = Vec::new();
    for &index in &hair {
        let parent_is_hair = nodes
            .get(index as usize)
            .and_then(|node| node.parent)
            .map(|parent| hair.contains(&parent))
            .unwrap_or(false);
        if parent_is_hair {
            continue;
        }
        // 从根往梢收集同一链上的头发骨
        let mut chain = vec![index];
        let mut current = index;
        loop {
            let next = nodes
                .iter()
                .enumerate()
                .find(|(_, node)| node.parent == Some(current) && is_hair_name(&node.name))
                .map(|(child, _)| child as u32);
            match next {
                Some(child) => {
                    chain.push(child);
                    current = child;
                }
                None => break,
            }
        }
        chains.push(chain);
    }
    chains.sort_by_key(|chain| chain[0]);
    chains
}

#[derive(Debug, Clone, Copy)]
struct Collider {
    bone: u32,
    /// 相对骨骼绑定空间的球心偏移。
    offset: Vec3,
    radius: f32,
}

fn model_height(doc: &AirDoc) -> f32 {
    let mut min = f32::INFINITY;
    let mut max = f32::NEG_INFINITY;
    for mesh in &doc.meshes {
        for value in mesh.aabb_min {
            min = min.min(value);
        }
        for value in mesh.aabb_max {
            max = max.max(value);
        }
    }
    if min.is_finite() && max.is_finite() && max > min {
        (max - min).clamp(0.2, 10.0)
    } else {
        1.7
    }
}

fn build_colliders(doc: &AirDoc, rest: &[Mat4], head: Option<u32>) -> Vec<Collider> {
    let height = model_height(doc);
    let mut colliders = Vec::new();
    let mut push = |name: &str, radius: f32, offset: Vec3| {
        if let Some((index, node)) = doc
            .nodes
            .iter()
            .enumerate()
            .find(|(_, node)| node.name.to_ascii_lowercase().contains(name))
        {
            let rotation = rest[index].to_scale_rotation_translation().1;
            colliders.push(Collider {
                bone: index as u32,
                offset: rotation.inverse() * offset,
                radius: radius * height,
            });
            let _ = node;
        }
    };
    if head.is_some() {
        push("head", 0.072, Vec3::Y * 0.05);
    }
    push("neck", 0.052, Vec3::ZERO);
    push("spine_03", 0.105, Vec3::ZERO);
    push("chest", 0.105, Vec3::ZERO);
    push("upperarm_l", 0.045, Vec3::ZERO);
    push("upperarm_r", 0.045, Vec3::ZERO);
    colliders
}

/// 估算每根头发骨的长度：优先用同链子骨间距，其次用它权重覆盖的网格顶点最远距离。
fn hair_lengths(doc: &AirDoc, rest: &[Mat4], chains: &[Vec<u32>]) -> HashMap<u32, f32> {
    let mut lengths = HashMap::new();
    for chain in chains {
        for (position, &bone) in chain.iter().enumerate() {
            if let Some(&child) = chain.get(position + 1) {
                let length = (rest[child as usize].w_axis.truncate()
                    - rest[bone as usize].w_axis.truncate())
                .length();
                if length > 1e-4 {
                    lengths.insert(bone, length.min(1.5));
                    continue;
                }
            }
            lengths.insert(bone, mesh_hair_length(doc, bone).unwrap_or(0.18).clamp(0.02, 1.5));
        }
    }
    lengths
}

fn mesh_hair_length(doc: &AirDoc, bone: u32) -> Option<f32> {
    let mut best = 0.0f32;
    let mut found = false;
    for mesh in &doc.meshes {
        let Some(skin_index) = mesh.skin else {
            continue;
        };
        let Some(skin) = doc.skins.get(skin_index as usize) else {
            continue;
        };
        if !skin.joints.contains(&bone) {
            continue;
        }
        // 网格顶点在节点局部空间：用离原点最远的顶点做长度上界
        for vertex in &mesh.positions {
            let position = Vec3::from_array(*vertex);
            let distance = position.length();
            if distance > best {
                best = distance;
                found = true;
            }
        }
    }
    found.then_some(best)
}

/// 对文档里的每条动作烘焙头发运动；没有头发骨时原样返回。
pub fn bake(doc: &mut AirDoc, options: &HairOptions) -> Result<HairReport, String> {
    let chains = detect_chains(doc);
    let mut report = HairReport {
        chains: chains.len(),
        ..Default::default()
    };
    if chains.is_empty() {
        return Ok(report);
    }
    let rest = rest_world(&doc.nodes);
    let head = find_head(&doc.nodes);
    let colliders = build_colliders(doc, &rest, head);
    report.colliders = colliders.len();
    let lengths = hair_lengths(doc, &rest, &chains);
    report.bones = chains.iter().map(Vec::len).sum();

    let hair_nodes: HashSet<u32> = chains.iter().flatten().copied().collect();
    let fps = options.fps.clamp(5.0, 120.0);
    let dt = 1.0 / fps;

    // 先算出每条动作的采样，再统一替换轨道，避免边算边改造成重复取样
    let mut baked: Vec<(usize, HashMap<u32, (Vec<f32>, Vec<[f32; 4]>, Vec<[f32; 4]>)>)> =
        Vec::new();
    for (clip_index, clip) in doc.animations.iter().enumerate() {
        if clip.tracks.is_empty() || clip.duration <= 0.0 {
            continue;
        }
        let frames = ((clip.duration * fps).ceil() as usize + 1).max(2);
        let mut samples: HashMap<u32, (Vec<f32>, Vec<[f32; 4]>, Vec<[f32; 4]>)> = HashMap::new();
        let mut previous: HashMap<u32, Quat> = hair_nodes
            .iter()
            .map(|&bone| {
                let rotation = rest[bone as usize].to_scale_rotation_translation().1;
                (bone, rotation)
            })
            .collect();

        for frame in 0..frames {
            let time = (frame as f32 * dt).min(clip.duration);
            let mut pose = doc.nodes.clone();
            clip.apply_at(time, &mut pose);
            let posed = world_of(&pose);

            for chain in &chains {
                // 链根：优先虚拟挂到头骨，让头发跟头走
                let node = &doc.nodes[chain[0] as usize];
                let parent_index = match head {
                    Some(head) if node.parent != Some(head) => head,
                    _ => node.parent.unwrap_or(chain[0]),
                };
                let mut parent_world = posed
                    .get(parent_index as usize)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);
                let mut rest_parent = rest
                    .get(parent_index as usize)
                    .copied()
                    .unwrap_or(Mat4::IDENTITY);

                for &bone in chain {
                    let rest_offset = rest_parent.inverse() * rest[bone as usize];
                    let desired = parent_world * rest_offset;
                    let (_, desired_rot, _) = desired.to_scale_rotation_translation();
                    let rest_rot = rest[bone as usize].to_scale_rotation_translation().1;

                    let prev = previous.get(&bone).copied().unwrap_or(desired_rot);
                    let mut rotation = prev.slerp(desired_rot, options.stiffness.clamp(0.01, 1.0));

                    // 静止方向（世界）与当前方向
                    let rest_dir = (rest[bone as usize].w_axis.truncate()
                        - rest_parent.w_axis.truncate())
                    .normalize_or_zero();
                    let rest_dir = if rest_dir.length_squared() > 0.5 {
                        rest_dir
                    } else {
                        Vec3::NEG_Y
                    };
                    let mut direction = rotation * (rest_rot.inverse() * rest_dir);

                    // 重力：朝 -Y 弯
                    let axis = direction.cross(Vec3::NEG_Y);
                    if axis.length_squared() > 1e-6 {
                        rotation = Quat::from_axis_angle(
                            axis.normalize(),
                            options.gravity.max(0.0) * dt,
                        ) * rotation;
                        direction = rotation * (rest_rot.inverse() * rest_dir);
                    }

                    // 碰撞：沿头发方向采样，压出球体
                    let origin = desired.w_axis.truncate();
                    let length = lengths.get(&bone).copied().unwrap_or(0.18);
                    'collision: for collider in &colliders {
                        let center = posed
                            .get(collider.bone as usize)
                            .map(|matrix| matrix.transform_point3(collider.offset))
                            .unwrap_or(Vec3::ZERO);
                        let radius = (collider.radius * options.collider_scale).max(0.01);
                        for factor in [1.0f32, 0.65, 0.4] {
                            let sample = origin + direction * (length * factor);
                            let offset = sample - center;
                            if offset.length() >= radius {
                                continue;
                            }
                            let pushed = center + offset.normalize_or_zero() * radius;
                            let target = (pushed - origin).normalize_or_zero();
                            if target.length_squared() > 0.5 {
                                rotation = Quat::from_rotation_arc(direction, target) * rotation;
                                direction = target;
                                break 'collision;
                            }
                        }
                    }

                    let origin = desired.w_axis.truncate();
                    let parent_rotation = parent_world.to_scale_rotation_translation().1;
                    let local_rotation = parent_rotation.inverse() * rotation;
                    let local_position = parent_world.inverse().transform_point3(origin);

                    let entry = samples.entry(bone).or_insert_with(|| {
                        (
                            Vec::with_capacity(frames),
                            Vec::with_capacity(frames),
                            Vec::with_capacity(frames),
                        )
                    });
                    entry.0.push(time);
                    entry
                        .1
                        .push([local_position.x, local_position.y, local_position.z, 0.0]);
                    entry.2.push([
                        local_rotation.x,
                        local_rotation.y,
                        local_rotation.z,
                        local_rotation.w,
                    ]);
                    previous.insert(bone, rotation);

                    // 下一根骨以当前的模拟世界为父
                    parent_world = Mat4::from_scale_rotation_translation(
                        Vec3::ONE,
                        rotation,
                        origin,
                    );
                    rest_parent = rest[bone as usize];
                }
            }
        }
        baked.push((clip_index, samples));
    }

    for (clip_index, samples) in baked {
        let clip = &mut doc.animations[clip_index];
        clip.tracks.retain(|track| {
            !(hair_nodes.contains(&track.node)
                && (track.property == "translation" || track.property == "rotation"))
        });
        for (bone, (mut times, translations, rotations)) in samples {
            if times.len() < 2 {
                continue;
            }
            // 时间轴单调去重（采样是等距的，正常不会重复）
            times.dedup_by(|a, b| (*a - *b).abs() < 1e-6);
            let count = times.len().min(translations.len()).min(rotations.len());
            if count < 2 {
                continue;
            }
            clip.tracks.push(crate::air::AirTrack {
                node: bone,
                property: "translation".to_string(),
                interpolation: "linear".to_string(),
                times: times[..count].to_vec(),
                values: translations[..count].to_vec(),
                ..Default::default()
            });
            clip.tracks.push(crate::air::AirTrack {
                node: bone,
                property: "rotation".to_string(),
                interpolation: "linear".to_string(),
                times: times[..count].to_vec(),
                values: rotations[..count].to_vec(),
                ..Default::default()
            });
            report.keys += count;
        }
        report.clips += 1;
    }
    Ok(report)
}

fn world_of(nodes: &[AirNode]) -> Vec<Mat4> {
    rest_world(nodes)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::air::{AirAnimation, AirMesh, AirNode, AirSkin, AirTrack};

    fn node(index: u32, name: &str, parent: Option<u32>, position: [f32; 3]) -> AirNode {
        AirNode {
            index,
            name: name.to_string(),
            path: name.to_string(),
            parent,
            position,
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            mesh: None,
            skin: None,
        }
    }

    fn doc_with_hair() -> AirDoc {
        let mut doc = AirDoc::new("glb", "character.glb");
        doc.nodes = vec![
            node(0, "root", None, [0.0, 0.0, 0.0]),
            node(1, "head", Some(0), [0.0, 1.6, 0.0]),
            node(2, "textured_body", Some(0), [0.0, 0.0, 0.0]),
            node(3, "Tifa Hair Loose", Some(2), [0.0, 1.72, 0.04]),
        ];
        let mut mesh = AirMesh {
            name: "hair".to_string(),
            node: "textured_body".to_string(),
            positions: vec![
                [0.0, 1.72, 0.04],
                [0.0, 1.7, 0.02],
                [0.0, 1.55, 0.0],
                [0.0, 1.45, 0.0],
            ],
            aabb_min: [-0.3, 0.0, -0.3],
            aabb_max: [0.3, 1.8, 0.3],
            joints: vec![[0, 0, 0, 0]; 4],
            weights: vec![[1.0, 0.0, 0.0, 0.0]; 4],
            ..Default::default()
        };
        mesh.skin = Some(0);
        doc.meshes.push(mesh);
        doc.skins.push(AirSkin {
            index: 0,
            name: "hair_skin".to_string(),
            joints: vec![3],
            inverse_bind_matrices: vec![[1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0]],
        });
        // 头绕 Y 转 90°+ 原点抖动，头发应跟随并产生滞后
        doc.animations.push(AirAnimation {
            name: "turn".to_string(),
            duration: 1.0,
            tracks: vec![AirTrack {
                node: 1,
                property: "rotation".to_string(),
                interpolation: "linear".to_string(),
                times: vec![0.0, 0.5, 1.0],
                values: vec![
                    [0.0, 0.0, 0.0, 1.0],
                    [0.0, 0.7071068, 0.0, 0.7071068],
                    [0.0, 0.0, 0.0, 1.0],
                ],
                ..Default::default()
            }],
            notifies: Vec::new(),
            root_motion: None,
        });
        doc
    }

    #[test]
    fn detects_hair_bone_even_when_parent_is_body() {
        let doc = doc_with_hair();
        let chains = detect_chains(&doc);
        assert_eq!(chains.len(), 1);
        assert_eq!(chains[0], vec![3]);
    }

    #[test]
    fn bakes_translation_and_rotation_tracks_for_hair() {
        let mut doc = doc_with_hair();
        let report = bake(&mut doc, &HairOptions::default()).expect("烘焙应成功");
        assert_eq!(report.bones, 1);
        assert_eq!(report.clips, 1);
        let clip = &doc.animations[0];
        let tracks: Vec<_> = clip.tracks.iter().filter(|track| track.node == 3).collect();
        assert_eq!(tracks.len(), 2, "头发应有位移与旋转两条轨道");
        // 头转了 90°，而头发父节点 textured_body 不动：局部位移必须变化才能跟头
        let translation = tracks
            .iter()
            .find(|track| track.property == "translation")
            .expect("位移轨道");
        let moved = translation
            .values
            .iter()
            .any(|value| (value[0].abs() + value[1].abs() + value[2].abs()) > 0.01);
        assert!(moved, "头发应跟随头骨移动");
    }

    #[test]
    fn hair_tip_is_pushed_out_of_head_collider() {
        let mut doc = doc_with_hair();
        bake(&mut doc, &HairOptions::default()).expect("烘焙应成功");
        let clip = &doc.animations[0];
        let rest = rest_world(&doc.nodes);
        let colliders = build_colliders(&doc, &rest, find_head(&doc.nodes));
        for step in 0..=10 {
            let time = step as f32 * 0.1;
            let mut frame = doc.nodes.clone();
            clip.apply_at(time, &mut frame);
            let world = world_of(&frame);
            let origin = world[3].w_axis.truncate();
            let rotation = world[3].to_scale_rotation_translation().1;
            let tip = origin + rotation * Vec3::NEG_Y * 0.18;
            for collider in &colliders {
                let center = world
                    .get(collider.bone as usize)
                    .map(|matrix| matrix.transform_point3(collider.offset))
                    .unwrap_or(Vec3::ZERO);
                let radius = collider.radius;
                assert!(
                    (tip - center).length() >= radius - 0.02,
                    "发梢穿进碰撞球：t={time} tip={tip:?} center={center:?} r={radius}"
                );
            }
        }
    }

    #[test]
    fn no_hair_means_no_change() {
        let mut doc = AirDoc::new("glb", "plain.glb");
        doc.nodes = vec![node(0, "root", None, [0.0, 0.0, 0.0])];
        let report = bake(&mut doc, &HairOptions::default()).expect("无头发应直接返回");
        assert!(report.is_empty());
        assert_eq!(doc.animations.len(), 0);
    }
}
