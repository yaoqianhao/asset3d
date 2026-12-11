//! 动作合并：把**同一个骨骼网格体**的多个动作包并进一份 AIR。
//!
//! 为什么单独成模块：合并有两套容易写错的规则，它们必须只写一遍——
//!
//! 1. **节点映射**：动作轨道里的 `node` 是数组下标，不同文件里同一个骨骼的下标
//!    很可能不一样（导出顺序、是否带辅助节点）。这里按「节点路径 → 节点名」两级
//!    映射，把源文件的轨道翻译到底模的下标空间；映射不到就丢弃并在报告里计数，
//!    绝不硬套到「下标相同的另一个节点」上——那会驱动错骨头，比不播还难查。
//! 2. **命名**：两个文件都有 `walk` 时不能同名覆盖（消费端按数组下标与名字都能
//!    索引），这里自动改成 `walk (2)`、`walk (3)`。
//!
//! 合并只动 `animations`：几何、材质、贴图、蒙皮都以底模为准。动作包的来源可以是
//! FBX / GLB / VRM，也可以是本工具导出的 `.air.bin` / `.air.json`（读回后同样是
//! `AirDoc`，合并逻辑不需要知道它从哪来）。

use std::collections::HashMap;

use crate::air::{AirAnimation, AirDoc};

/// 一次合并的结果。`dropped_tracks` 是「源里有、但底模找不到对应节点」的轨道数。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MergeReport {
    /// 成功并入的动作包数。
    pub added_clips: usize,
    /// 因为重名被改名的动作包数。
    pub renamed_clips: usize,
    /// 因为底模没有对应节点而丢弃的轨道数。
    pub dropped_tracks: usize,
    /// 轨道全部被丢弃、因而没有并入的动作包数。
    pub empty_clips: usize,
}

impl MergeReport {
    /// 回包 / 状态条用的一句话。
    pub fn summary(&self) -> String {
        let mut text = format!("并入 {} 条动作", self.added_clips);
        if self.renamed_clips > 0 {
            text.push_str(&format!("，{} 条重名已改名", self.renamed_clips));
        }
        if self.dropped_tracks > 0 {
            text.push_str(&format!(
                "，{} 条轨道在底模里找不到对应骨骼已跳过",
                self.dropped_tracks
            ));
        }
        if self.empty_clips > 0 {
            text.push_str(&format!("，{} 条动作整条无法映射被丢弃", self.empty_clips));
        }
        text
    }
}

/// 把 `source` 的动作包并进 `base`。
///
/// 调用方负责两件事：`base` 是骨骼网格体（有网格），`source` 是同一套骨架的动作
/// 文件。这里只做映射、改名与追加，不碰几何/材质/贴图。
pub fn merge_into(base: &mut AirDoc, source: &AirDoc, label: &str) -> Result<MergeReport, String> {
    if base.meshes.is_empty() {
        return Err(format!(
            "底模 `{}` 没有网格：请把骨骼网格体作为底模，动作文件作为来源",
            if base.source.path.is_empty() {
                "<未知>"
            } else {
                &base.source.path
            }
        ));
    }
    if source.animations.is_empty() {
        return Err(format!("`{label}` 里没有任何动作包"));
    }

    let mapping = node_mapping(base, source);
    let matched = mapping.iter().filter(|slot| slot.is_some()).count();
    if matched == 0 {
        return Err(format!(
            "`{label}` 与底模没有同名节点：两边不是同一套骨架（底模 {} 个节点，来源 {} 个）",
            base.nodes.len(),
            source.nodes.len()
        ));
    }

    // 两边的绑定世界矩阵：位移增量要从源父空间搬到目标父空间（含根节点的轴向/单位缩放）。
    let source_world = rest_world(&source.nodes);
    let base_world = rest_world(&base.nodes);

    let mut report = MergeReport::default();
    let mut taken: Vec<String> = base
        .animations
        .iter()
        .map(|clip| clip.name.clone())
        .collect();

    for clip in &source.animations {
        let mut tracks = Vec::with_capacity(clip.tracks.len());
        for track in &clip.tracks {
            match mapping
                .get(track.node as usize)
                .copied()
                .flatten()
            {
                Some(node) => {
                    let mut moved = track.clone();
                    moved.node = node;
                    if let (Some(source_node), Some(base_node)) = (
                        source.nodes.get(track.node as usize),
                        base.nodes.get(node as usize),
                    ) {
                        // 源父空间 → 目标父空间的换算矩阵（含缩放与根轴向）。
                        let src_parent = parent_world(source_node, &source_world);
                        let dst_parent = parent_world(base_node, &base_world);
                        let to_target = dst_parent.inverse() * src_parent;
                        retarget_track(&mut moved, source_node, base_node, to_target);
                    }
                    tracks.push(moved);
                }
                None => report.dropped_tracks += 1,
            }
        }
        if tracks.is_empty() {
            report.empty_clips += 1;
            continue;
        }
        let (name, renamed) =
            unique_name(&clip_display_name(&clip.name, label, source.animations.len()), &taken);
        if renamed {
            report.renamed_clips += 1;
        }
        taken.push(name.clone());
        base.animations.push(AirAnimation {
            name,
            duration: clip.duration,
            tracks,
            notifies: clip.notifies.clone(),
            root_motion: None,
        });
        report.added_clips += 1;
    }

    if report.added_clips == 0 {
        return Err(format!(
            "`{label}` 的动作包没有任何一条轨道能映射到底模骨骼（共 {} 条轨道被跳过）",
            report.dropped_tracks
        ));
    }
    base.stats.animation_count = base.animations.len() as u32;
    // 合并后的文档要经导出链路再校验一次（时间轴、节点下标……），这里只更新计数；
    // 调 `finalize` 会把底模已有的 issues 再追加一遍。
    Ok(report)
}

/// 源节点下标 → 底模节点下标。
///
/// 两级匹配：先按**路径**（`Root/Hips/Spine`，跨文件唯一），再按**名字**且要求
/// 名字在底模里唯一；重名节点不猜，直接留空（对应的轨道会被计入 dropped）。
fn node_mapping(base: &AirDoc, source: &AirDoc) -> Vec<Option<u32>> {
    let mut by_path: HashMap<&str, u32> = HashMap::with_capacity(base.nodes.len());
    let mut by_name: HashMap<&str, Vec<u32>> = HashMap::with_capacity(base.nodes.len());
    // 轨道的 `node` 指向**数组下标**（AIR 的约定），所以映射值用 enumerate 的下标，
    // 不用节点自带的 `index` 字段——手改过的文件里两者可能不一致。
    for (position, node) in base.nodes.iter().enumerate() {
        if !node.path.is_empty() {
            by_path.insert(node.path.as_str(), position as u32);
        }
        if !node.name.is_empty() {
            by_name
                .entry(node.name.as_str())
                .or_default()
                .push(position as u32);
        }
    }
    source
        .nodes
        .iter()
        .map(|node| {
            if !node.path.is_empty() {
                if let Some(index) = by_path.get(node.path.as_str()) {
                    return Some(*index);
                }
            }
            match by_name.get(node.name.as_str()) {
                Some(indices) if indices.len() == 1 => Some(indices[0]),
                _ => None,
            }
        })
        .collect()
}

/// 动作包里常见的通用 take 名。FBX（尤其 UE 导出的）里每个文件的 take 都叫
/// `Unreal Take`，直接并进来会变成 `Unreal Take (2)`…`(31)`，用户根本分不清；
/// 单动作的源文件改用文件名（`TwinSword_Idle`），这才是动作的身份。
fn clip_display_name(name: &str, label: &str, source_clip_count: usize) -> String {
    let trimmed = name.trim();
    let generic = trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("unreal take")
        || trimmed.eq_ignore_ascii_case("take 001")
        || trimmed.eq_ignore_ascii_case("scene")
        || trimmed.eq_ignore_ascii_case("mixamo.com");
    if generic && source_clip_count == 1 {
        let stem = label
            .rsplit_once('.')
            .map(|(stem, _)| stem)
            .unwrap_or(label);
        if !stem.trim().is_empty() {
            return stem.trim().to_string();
        }
    }
    if trimmed.is_empty() {
        "clip".to_string()
    } else {
        trimmed.to_string()
    }
}

/// 把一条轨道从源骨架的局部空间换算到底模骨架的局部空间。
///
/// 直接拷贝局部变换只在「两边绑定姿态完全一致」时成立；实战里同一个 UE Mannequin
/// 骨架也可能有 T-pose / A-pose、不同骨长、不同绑定位移。UE 的重定向做法是**保留
/// 相对绑定姿态的差量**：
///
/// - 旋转：`q' = R_base · (R_src⁻¹ · q)`——先去掉源绑定姿态，再叠到底模绑定姿态上；
/// - 位移：`t' = t_base + (t - t_src)`——平移增量照搬，基准换成底模的骨长；
/// - 缩放：按 `base_scale / src_scale` 的比例缩放。
///
/// 两边绑定姿态相同时，上面三式分别退化为 `q`、`t`、`s`，与直接拷贝一致。
fn retarget_track(
    track: &mut crate::air::AirTrack,
    src: &crate::air::AirNode,
    base: &crate::air::AirNode,
    to_target: glam::Mat4,
) {
    match track.property.as_str() {
        "rotation" => {
            let src_rest = normalize_quat(src.rotation);
            let base_rest = normalize_quat(base.rotation);
            for value in &mut track.values {
                let q = normalize_quat([value[0], value[1], value[2], value[3]]);
                // 源绑定姿态的逆 → 动画相对绑定姿态的增量
                let delta = quat_mul(quat_conjugate(src_rest), q);
                let out = normalize_quat(quat_mul(base_rest, delta));
                *value = [out[0], out[1], out[2], out[3]];
            }
        }
        "translation" => {
            // 首帧锚定到目标 rest，之后把**位移增量**从源父空间换到目标父空间：
            // 源 FBX 的根节点带 -90°X 与 0.01 缩放，直接的厘米局部值必须经过它。
            let anchor = track
                .values
                .first()
                .map(|value| glam::Vec3::new(value[0], value[1], value[2]))
                .unwrap_or_else(|| glam::Vec3::from_array(src.position));
            let base_rest = glam::Vec3::from_array(base.position);
            for value in &mut track.values {
                let delta = glam::Vec3::new(value[0], value[1], value[2]) - anchor;
                let moved = base_rest + to_target.transform_vector3(delta);
                *value = [moved.x, moved.y, moved.z, value[3]];
            }
        }
        "scale" => {
            let ratio = [
                safe_ratio(base.scale[0], src.scale[0]),
                safe_ratio(base.scale[1], src.scale[1]),
                safe_ratio(base.scale[2], src.scale[2]),
            ];
            for value in &mut track.values {
                value[0] *= ratio[0];
                value[1] *= ratio[1];
                value[2] *= ratio[2];
            }
        }
        _ => {}
    }
}

/// 每个节点的**绑定姿态世界矩阵**（父链 TRS 累乘）。
fn rest_world(nodes: &[crate::air::AirNode]) -> Vec<glam::Mat4> {
    fn solve(
        index: usize,
        nodes: &[crate::air::AirNode],
        cache: &mut Vec<Option<glam::Mat4>>,
    ) -> glam::Mat4 {
        if let Some(matrix) = cache[index] {
            return matrix;
        }
        let node = &nodes[index];
        let local = glam::Mat4::from_scale_rotation_translation(
            glam::Vec3::from_array(node.scale),
            glam::Quat::from_xyzw(
                node.rotation[0],
                node.rotation[1],
                node.rotation[2],
                node.rotation[3],
            )
            .normalize(),
            glam::Vec3::from_array(node.position),
        );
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

fn parent_world(node: &crate::air::AirNode, worlds: &[glam::Mat4]) -> glam::Mat4 {
    node.parent
        .and_then(|parent| worlds.get(parent as usize).copied())
        .unwrap_or(glam::Mat4::IDENTITY)
}

fn safe_ratio(base: f32, src: f32) -> f32 {
    if src.is_finite() && src.abs() > 1e-6 && base.is_finite() && base.abs() > 1e-6 {
        base / src
    } else {
        1.0
    }
}

fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let len = (q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3]).sqrt();
    if len > 1e-8 && len.is_finite() {
        [q[0] / len, q[1] / len, q[2] / len, q[3] / len]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

fn quat_mul(a: [f32; 4], b: [f32; 4]) -> [f32; 4] {
    let (ax, ay, az, aw) = (a[0], a[1], a[2], a[3]);
    let (bx, by, bz, bw) = (b[0], b[1], b[2], b[3]);
    [
        aw * bx + ax * bw + ay * bz - az * by,
        aw * by - ax * bz + ay * bw + az * bx,
        aw * bz + ax * by - ay * bx + az * bw,
        aw * bw - ax * bx - ay * by - az * bz,
    ]
}

fn quat_conjugate(q: [f32; 4]) -> [f32; 4] {
    [-q[0], -q[1], -q[2], q[3]]
}

/// 动作包重名时追加 ` (2)`、` (3)`……直到不冲突。
fn unique_name(name: &str, taken: &[String]) -> (String, bool) {
    let base = if name.trim().is_empty() {
        "clip".to_string()
    } else {
        name.to_string()
    };
    if !taken.iter().any(|existing| existing == &base) {
        return (base, false);
    }
    for n in 2..10_000 {
        let candidate = format!("{base} ({n})");
        if !taken.iter().any(|existing| existing == &candidate) {
            return (candidate, true);
        }
    }
    // 一万条同名动作包：给个不可能冲突的兜底，绝不覆盖已有名字。
    (format!("{base} (dup)"), true)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::air::{AirMesh, AirNode, AirTrack, INTERPOLATION_LINEAR};

    fn node(index: u32, name: &str, path: &str) -> AirNode {
        AirNode {
            index,
            name: name.to_string(),
            path: path.to_string(),
            rotation: [0.0, 0.0, 0.0, 1.0],
            scale: [1.0, 1.0, 1.0],
            ..Default::default()
        }
    }

    fn base_doc() -> AirDoc {
        let mut doc = AirDoc::new("fbx", "char.fbx");
        doc.nodes = vec![
            node(0, "Root", "Root"),
            node(1, "Hips", "Root/Hips"),
            node(2, "Spine", "Root/Hips/Spine"),
        ];
        doc.meshes.push(AirMesh {
            name: "body".to_string(),
            ..Default::default()
        });
        doc
    }

    fn clip(name: &str, node: u32) -> AirAnimation {
        AirAnimation {
            name: name.to_string(),
            duration: 1.0,
            tracks: vec![AirTrack {
                node,
                property: "rotation".to_string(),
                interpolation: INTERPOLATION_LINEAR.to_string(),
                times: vec![0.0, 1.0],
                values: vec![[0.0, 0.0, 0.0, 1.0]; 2],
                ..Default::default()
            }],
            notifies: Vec::new(),
            root_motion: None,
        }
    }

    #[test]
    fn tracks_are_remapped_by_path_even_when_order_differs() {
        let mut base = base_doc();
        // 来源节点顺序不同：Spine 在下标 0。
        let mut source = AirDoc::new("fbx", "walk.fbx");
        source.nodes = vec![
            node(0, "Spine", "Root/Hips/Spine"),
            node(1, "Root", "Root"),
            node(2, "Hips", "Root/Hips"),
        ];
        source.animations = vec![clip("walk", 0)];

        let report = merge_into(&mut base, &source, "walk.fbx").expect("应能合并");
        assert_eq!(report.added_clips, 1);
        assert_eq!(report.dropped_tracks, 0);
        assert_eq!(base.animations.len(), 1);
        assert_eq!(base.animations[0].tracks[0].node, 2, "Spine 的下标应映射成底模的 2");
        assert_eq!(base.stats.animation_count, 1);
    }

    #[test]
    fn generic_take_names_fall_back_to_file_names() {
        let mut base = base_doc();
        let mut source = AirDoc::new("fbx", "TwinSword_Idle.FBX");
        source.nodes = base.nodes.clone();
        source.animations = vec![clip("Unreal Take", 1)];
        merge_into(&mut base, &source, "TwinSword_Idle.FBX").expect("应能合并");
        assert_eq!(base.animations[0].name, "TwinSword_Idle");
    }

    #[test]
    fn meaningful_clip_names_are_kept() {
        let mut base = base_doc();
        let mut source = AirDoc::new("glb", "hero.glb");
        source.nodes = base.nodes.clone();
        source.animations = vec![clip("Run", 1)];
        merge_into(&mut base, &source, "hero.glb").expect("应能合并");
        assert_eq!(base.animations[0].name, "Run");
    }

    #[test]
    fn retarget_preserves_rest_when_animation_is_neutral() {
        // 源绑定姿态单位旋转、底模绑定姿态是绕 Y 的 90°：中性动画落到目标后应等于
        // 底模的绑定姿态，而不是把底模掰回单位旋转。
        let mut base = base_doc();
        let mut source = AirDoc::new("fbx", "a.fbx");
        source.nodes = vec![node(0, "Hips", "Root/Hips")];
        base.nodes[1].rotation = [0.0, std::f32::consts::FRAC_1_SQRT_2, 0.0, std::f32::consts::FRAC_1_SQRT_2];
        let mut clip = clip("walk", 0);
        // 源里的 Hips 是 base 的下标 1，轨道改指向源的下标 0
        clip.tracks[0].values = vec![[0.0, 0.0, 0.0, 1.0]; 2];
        source.animations = vec![clip];

        merge_into(&mut base, &source, "a.fbx").expect("应能合并");
        let value = base.animations[0].tracks[0].values[0];
        let expected = base.nodes[1].rotation;
        for axis in 0..4 {
            assert!(
                (value[axis] - expected[axis]).abs() < 1e-4,
                "分量 {axis}: {:?} vs {:?}",
                value,
                expected
            );
        }
    }

    #[test]
    fn retarget_offsets_translation_to_base_rest() {
        let mut base = base_doc();
        base.nodes[1].position = [0.0, 1.2, 0.0];
        let mut source = AirDoc::new("fbx", "a.fbx");
        source.nodes = vec![node(0, "Hips", "Root/Hips")];
        source.nodes[0].position = [0.0, 0.2, 0.0];
        let mut clip = clip("walk", 0);
        clip.tracks[0].property = "translation".to_string();
        clip.tracks[0].values = vec![[0.0, 0.3, 0.0, 0.0], [0.0, 0.5, 0.0, 0.0]];
        source.animations = vec![clip];

        merge_into(&mut base, &source, "a.fbx").expect("应能合并");
        let values = &base.animations[0].tracks[0].values;
        // 首帧锚到底模 rest(1.2)，第二帧保留 +0.2 的运动
        assert!((values[0][1] - 1.2).abs() < 1e-4, "{:?}", values[0]);
        assert!((values[1][1] - 1.4).abs() < 1e-4, "{:?}", values[1]);
    }

    #[test]
    fn translation_is_converted_from_source_parent_space() {
        // 源根节点是 UE 的 -90°X + 0.01（厘米）骨架；底模根是单位变换（米）。
        let mut base = AirDoc::new("glb", "b.glb");
        base.nodes = vec![
            AirNode {
                index: 0,
                name: "root".to_string(),
                path: "root".to_string(),
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                ..Default::default()
            },
            AirNode {
                index: 1,
                name: "pelvis".to_string(),
                path: "root/pelvis".to_string(),
                parent: Some(0),
                position: [0.0, 0.968, -0.011],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                ..Default::default()
            },
        ];
        base.meshes.push(AirMesh { name: "body".to_string(), ..Default::default() });

        let mut source = AirDoc::new("fbx", "a.fbx");
        source.nodes = vec![
            AirNode {
                index: 0,
                name: "root".to_string(),
                path: "root".to_string(),
                rotation: [-0.7071068, 0.0, 0.0, 0.7071068],
                scale: [0.01, 0.01, 0.01],
                ..Default::default()
            },
            AirNode {
                index: 1,
                name: "pelvis".to_string(),
                path: "root/pelvis".to_string(),
                parent: Some(0),
                position: [0.0, 1.056, 96.751],
                rotation: [0.0, 0.0, 0.0, 1.0],
                scale: [1.0, 1.0, 1.0],
                ..Default::default()
            },
        ];
        let mut clip = clip("walk", 1);
        clip.tracks[0].property = "translation".to_string();
        // 源关键帧是厘米：首帧 86.6、末帧 95.0（差 8.4 cm = 0.084 m）
        clip.tracks[0].values = vec![[0.0, 0.0, 86.6, 0.0], [0.0, 0.0, 95.0, 0.0]];
        source.animations = vec![clip];

        merge_into(&mut base, &source, "a.fbx").expect("应能合并");
        let values = &base.animations[0].tracks[0].values;
        // 首帧锚定到底模 rest
        assert!((values[0][1] - 0.968).abs() < 1e-4, "{:?}", values[0]);
        // 末帧 = rest + 0.084（-90°X 把 +Z 转成 +Y）
        assert!((values[1][1] - 1.052).abs() < 1e-3, "{:?}", values[1]);
    }

    #[test]
    fn duplicate_clip_names_are_renamed_not_overwritten() {
        let mut base = base_doc();
        base.animations.push(clip("walk", 1));
        let mut source = AirDoc::new("fbx", "walk2.fbx");
        source.nodes = base.nodes.clone();
        source.animations = vec![clip("walk", 1), clip("run", 1)];

        let report = merge_into(&mut base, &source, "walk2.fbx").expect("应能合并");
        assert_eq!(report.added_clips, 2);
        assert_eq!(report.renamed_clips, 1);
        let names: Vec<&str> = base.animations.iter().map(|c| c.name.as_str()).collect();
        assert_eq!(names, vec!["walk", "walk (2)", "run"]);
    }

    #[test]
    fn unmapped_tracks_are_dropped_and_reported() {
        let mut base = base_doc();
        let mut source = AirDoc::new("fbx", "jump.fbx");
        source.nodes = vec![
            node(0, "Hips", "Root/Hips"),
            node(1, "Tail", "Root/Tail"),
        ];
        let mut jump = clip("jump", 0);
        jump.tracks.push(AirTrack {
            node: 1,
            property: "rotation".to_string(),
            interpolation: INTERPOLATION_LINEAR.to_string(),
            times: vec![0.0],
            values: vec![[0.0, 0.0, 0.0, 1.0]],
            ..Default::default()
        });
        source.animations = vec![jump];

        let report = merge_into(&mut base, &source, "jump.fbx").expect("部分轨道可映射");
        assert_eq!(report.added_clips, 1);
        assert_eq!(report.dropped_tracks, 1, "Tail 不在底模里，应丢弃并计数");
        assert_eq!(base.animations[0].tracks.len(), 1);
        assert_eq!(base.animations[0].tracks[0].node, 1);
    }

    #[test]
    fn nothing_maps_is_an_error_not_a_silent_noop() {
        let mut base = base_doc();
        let mut source = AirDoc::new("fbx", "other.fbx");
        source.nodes = vec![node(0, "BoneA", "Armature/BoneA")];
        source.animations = vec![clip("idle", 0)];
        let err = merge_into(&mut base, &source, "other.fbx").expect_err("骨架不同必须报错");
        assert!(err.contains("没有同名节点"), "{err}");
        assert!(base.animations.is_empty(), "失败时不能留下半截数据");
    }

    #[test]
    fn base_without_mesh_is_rejected() {
        let mut base = AirDoc::new("fbx", "anim.fbx");
        base.nodes = vec![node(0, "Root", "Root")];
        let mut source = AirDoc::new("fbx", "walk.fbx");
        source.nodes = base.nodes.clone();
        source.animations = vec![clip("walk", 0)];
        let err = merge_into(&mut base, &source, "walk.fbx").expect_err("纯动作文件不能当底模");
        assert!(err.contains("没有网格"), "{err}");
    }

    #[test]
    fn clip_with_all_tracks_dropped_is_counted_as_empty() {
        let mut base = base_doc();
        let mut source = AirDoc::new("fbx", "mix.fbx");
        source.nodes = vec![node(0, "Hips", "Root/Hips"), node(1, "Ghost", "Ghost")];
        // 两条动作：一条整条映射不上（应计入 empty_clips），一条能映射。
        source.animations = vec![clip("ghost", 1), clip("walk", 0)];
        let report = merge_into(&mut base, &source, "mix.fbx").expect("至少有一条能并入");
        assert_eq!(report.added_clips, 1);
        assert_eq!(report.empty_clips, 1, "整条映射不上的动作要单独计数");
        assert_eq!(report.dropped_tracks, 1);
        assert_eq!(base.animations.len(), 1);
        assert_eq!(base.animations[0].name, "walk");
    }

    #[test]
    fn name_collision_with_suffixed_name_still_unique() {
        let mut base = base_doc();
        base.animations.push(clip("walk", 1));
        base.animations.push(clip("walk (2)", 1));
        let mut source = AirDoc::new("fbx", "walk.fbx");
        source.nodes = base.nodes.clone();
        source.animations = vec![clip("walk", 1)];
        merge_into(&mut base, &source, "walk.fbx").expect("应能合并");
        assert_eq!(base.animations.last().unwrap().name, "walk (3)");
    }
}
