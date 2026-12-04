//! 贴图绑定：给「白模」的材质套上准备好的图片（白模上色）。
//!
//! 为什么单独成模块：三条路径必须用**同一套规则**，否则三边各说各话——
//!
//! - 视口 GUI 的贴图面板：选图 / 拖放 / 按文件名自动匹配；
//! - 插件工具 `export_asset`：读到同名 `.texmap.json` 时自动套用（IDE 侧导出
//!   不能把用户在视口里刚配好的贴图丢掉）；
//! - 单元测试：不需要开窗口、不需要宿主，纯数据进出。
//!
//! AIR 只有**一个**基色贴图槽（`AirMaterial::base_color_texture`），所以「给白模
//! 上色」在数据上就是「把材质指向一张新贴图」。贴图字节一律以 base64 内嵌进
//! AIR：白模和贴图常常不在一起，靠相对路径引用迟早读丢。
//!
//! 绑定本身落在源资产旁边的 `<资产名>.texmap.json`，只记「材质 → 贴图文件」，
//! 不复制图片字节——图片还在原地，改一张图重开视口就生效。

// 这个模块被插件与视口两个 bin 共用，各自只用到其中一部分（插件经宿主读盘、视口
// 直接读磁盘）。按单个 target 判「未使用」会在这两个 bin 里各报一半噪声，整模块放行。
#![allow(dead_code)]

use std::path::{Path, PathBuf};

use base64::engine::general_purpose::STANDARD as BASE64;
use base64::Engine as _;
use serde::{Deserialize, Serialize};

use crate::air::{AirDoc, AirMaterial, AirTexture, MaterialPart};
use crate::util;

/// 绑定文件的版本。字段增删必须升版本，读端遇到更高的版本按「不认识」报错。
///
/// v1 只有「材质 → 一张图」（基色）；v2 起每条绑定带槽位（基色 / 法线 / 金属度 /
/// 粗糙度 / 打包 ORM / 遮蔽 / 自发光）。v1 文件照常能读：缺槽位按基色处理。
pub const BINDINGS_VERSION: u32 = 2;

/// 绑定文件后缀：`model.fbx` → `model.fbx.texmap.json`。
pub const SIDECAR_SUFFIX: &str = ".texmap.json";

/// 能直接用的贴图扩展名。
///
/// 与 `Cargo.toml` 里 `image` 的解码特性一致：PNG / JPEG / TIFF。收下别的格式等于
/// 「绑定成功但画面还是纯色」，比直接拒绝更让人费解。TIFF 两种后缀都认
/// （`.tif` / `.tiff` 是同一个格式）。
pub const IMAGE_EXTS: [&str; 5] = ["png", "jpg", "jpeg", "tif", "tiff"];

// ---------------------------------------------------------------------------
// 数据结构
/// 材质上的贴图槽位。
///
/// 与 AIR 的字段一一对应：基色 / 法线 / 独立金属度 / 独立粗糙度 / 打包 ORM（glTF
/// 的 G=粗糙度、B=金属度、R=遮蔽）/ 环境遮蔽 / 自发光。打包与独立槽并存时，
/// 视口按「独立优先」采样——用户在面板上单独挑的图不能被一张旧的打包图盖掉。
#[derive(
    Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Default, Serialize, Deserialize,
)]
#[serde(rename_all = "camelCase")]
pub enum Slot {
    #[default]
    BaseColor,
    Normal,
    Metallic,
    Roughness,
    /// glTF 的打包 ORM 贴图（一个通道组），只能整张绑定。
    MetallicRoughness,
    Occlusion,
    Emissive,
}

impl Slot {
    /// 面板顺序：基色 → 法线 → 金属度 → 粗糙度 → 打包 ORM → 遮蔽 → 自发光。
    pub const ALL: [Slot; 7] = [
        Slot::BaseColor,
        Slot::Normal,
        Slot::Metallic,
        Slot::Roughness,
        Slot::MetallicRoughness,
        Slot::Occlusion,
        Slot::Emissive,
    ];

    /// 给用户看的槽位名（面板状态行）。
    pub fn label(self) -> &'static str {
        match self {
            Slot::BaseColor => "基色",
            Slot::Normal => "法线",
            Slot::Metallic => "金属度",
            Slot::Roughness => "粗糙度",
            Slot::MetallicRoughness => "金属+粗糙(ORM)",
            Slot::Occlusion => "环境遮蔽",
            Slot::Emissive => "自发光",
        }
    }

    /// 写进 `AirTexture.slot` 的字符串（与 AIR 的口径一致）。
    pub fn air_slot(self) -> &'static str {
        match self {
            Slot::BaseColor => crate::air::slot::BASE_COLOR,
            Slot::Normal => crate::air::slot::NORMAL,
            Slot::Metallic => crate::air::slot::METALLIC,
            Slot::Roughness => crate::air::slot::ROUGHNESS,
            Slot::MetallicRoughness => crate::air::slot::METALLIC_ROUGHNESS,
            Slot::Occlusion => crate::air::slot::OCCLUSION,
            Slot::Emissive => crate::air::slot::EMISSIVE,
        }
    }

    /// 材质上这个槽位当前指向哪张贴图。
    pub fn index(self, material: &AirMaterial) -> Option<u32> {
        match self {
            Slot::BaseColor => material.base_color_texture,
            Slot::Normal => material.normal_texture,
            Slot::Metallic => material.metallic_texture,
            Slot::Roughness => material.roughness_texture,
            Slot::MetallicRoughness => material.metallic_roughness_texture,
            Slot::Occlusion => material.occlusion_texture,
            Slot::Emissive => material.emissive_texture,
        }
    }

    /// 把材质上这个槽位指向 `index`。
    pub fn set_index(self, material: &mut AirMaterial, index: u32) {
        match self {
            Slot::BaseColor => material.base_color_texture = Some(index),
            Slot::Normal => material.normal_texture = Some(index),
            Slot::Metallic => material.metallic_texture = Some(index),
            Slot::Roughness => material.roughness_texture = Some(index),
            Slot::MetallicRoughness => material.metallic_roughness_texture = Some(index),
            Slot::Occlusion => material.occlusion_texture = Some(index),
            Slot::Emissive => material.emissive_texture = Some(index),
        }
    }
}

// ---------------------------------------------------------------------------
// 数据结构
// ---------------------------------------------------------------------------

/// 一条绑定：某个材质的某个槽位用哪张图片。
#[derive(Debug, Clone, PartialEq, Eq, Serialize, Deserialize)]
pub struct Binding {
    /// 材质在 `AirDoc::materials` 里的下标。
    pub material: usize,
    /// 材质名，只作人类可读的备份：资产重新导出后下标可能漂移，名字还在。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub material_name: String,
    /// 槽位。v1 的绑定文件没有这个字段，读回时按基色处理（那时只有基色一个槽）。
    #[serde(default)]
    pub slot: Slot,
    /// 贴图路径。相对路径按「源资产所在目录」解析，绝对路径原样用。
    /// 绑定的是资产内置贴图时为空（看 `texture_index`）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub texture: String,
    /// 绑定到**资产自带贴图**的下标（`AirDoc::textures`）。与 `texture` 二选一：
    /// 内置贴图没有磁盘文件，只能按下标引用；下标漂移时用 `texture_name` 重定位。
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub texture_index: Option<u32>,
    /// 内置贴图名（人类可读备份 + 下标漂移后的重定位依据）。
    #[serde(default, skip_serializing_if = "String::is_empty")]
    pub texture_name: String,
}

/// 一次资产的完整绑定表。按 `(material, slot)` 去重并保持有序。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Bindings {
    items: Vec<Binding>,
}

impl Bindings {
    pub fn get(&self, material: usize, slot: Slot) -> Option<&str> {
        self.get_binding(material, slot)
            .map(|binding| binding.texture.as_str())
    }

    /// 完整绑定（区分文件绑定与内置贴图绑定）。
    pub fn get_binding(&self, material: usize, slot: Slot) -> Option<&Binding> {
        self.items
            .iter()
            .find(|binding| binding.material == material && binding.slot == slot)
    }

    /// 设置 / 覆盖一条绑定。同一材质的同一槽位只会留一条。
    pub fn set(
        &mut self,
        material: usize,
        material_name: &str,
        slot: Slot,
        texture: impl Into<String>,
    ) {
        let texture = texture.into();
        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|binding| binding.material == material && binding.slot == slot)
        {
            existing.material_name = material_name.to_string();
            existing.texture = texture;
            existing.texture_index = None;
            existing.texture_name.clear();
            return;
        }
        self.items.push(Binding {
            material,
            material_name: material_name.to_string(),
            slot,
            texture,
            texture_index: None,
            texture_name: String::new(),
        });
        self.items
            .sort_by_key(|binding| (binding.material, binding.slot));
    }

    /// 把某个槽位绑到资产自带的第 `index` 张贴图（不复制图片、不需要磁盘文件）。
    pub fn set_index(
        &mut self,
        material: usize,
        material_name: &str,
        slot: Slot,
        texture_index: u32,
        texture_name: &str,
    ) {
        if let Some(existing) = self
            .items
            .iter_mut()
            .find(|binding| binding.material == material && binding.slot == slot)
        {
            existing.material_name = material_name.to_string();
            existing.texture.clear();
            existing.texture_index = Some(texture_index);
            existing.texture_name = texture_name.to_string();
            return;
        }
        self.items.push(Binding {
            material,
            material_name: material_name.to_string(),
            slot,
            texture: String::new(),
            texture_index: Some(texture_index),
            texture_name: texture_name.to_string(),
        });
        self.items
            .sort_by_key(|binding| (binding.material, binding.slot));
    }

    pub fn clear(&mut self, material: usize, slot: Slot) -> bool {
        let before = self.items.len();
        self.items
            .retain(|binding| binding.material != material || binding.slot != slot);
        before != self.items.len()
    }

    /// 清掉某个材质的全部槽位，返回清掉的条数。
    pub fn clear_material(&mut self, material: usize) -> usize {
        let before = self.items.len();
        self.items.retain(|binding| binding.material != material);
        before - self.items.len()
    }

    pub fn clear_all(&mut self) {
        self.items.clear();
    }

    pub fn len(&self) -> usize {
        self.items.len()
    }

    pub fn is_empty(&self) -> bool {
        self.items.is_empty()
    }

    pub fn iter(&self) -> impl Iterator<Item = &Binding> {
        self.items.iter()
    }

    /// 只保留仍然存在的材质（资产换了、材质删了的时候用）。
    pub fn retain_materials(&mut self, count: usize) {
        self.items.retain(|binding| binding.material < count);
    }

    /// 序列化成绑定文件正文。`asset` 只作记录，读回时不参与判断。
    pub fn to_json(&self, asset: &str) -> String {
        #[derive(Serialize)]
        struct File<'a> {
            version: u32,
            asset: &'a str,
            bindings: &'a [Binding],
        }
        let file = File {
            version: BINDINGS_VERSION,
            asset,
            bindings: &self.items,
        };
        serde_json::to_string_pretty(&file).unwrap_or_else(|_| "{}".to_string())
    }

    /// 从绑定文件正文读回。坏 JSON 一律报错：静默当成「没有绑定」会让用户以为
    /// 贴图莫名其妙丢了。
    pub fn from_json(text: &str) -> Result<Self, String> {
        #[derive(Deserialize)]
        struct File {
            #[serde(default)]
            version: u32,
            #[serde(default)]
            bindings: Vec<Binding>,
        }
        let file: File = serde_json::from_str(text).map_err(|err| format!("绑定文件不是合法 JSON：{err}"))?;
        if file.version > BINDINGS_VERSION {
            return Err(format!(
                "绑定文件版本 {} 高于本工具（{BINDINGS_VERSION}），请升级 asset3d",
                file.version
            ));
        }
        let mut out = Self::default();
        for binding in file.bindings {
            // 同一材质同一槽位出现两次时后者覆盖前者，与 GUI 的「再选一次就是改」一致。
            if let Some(index) = binding.texture_index {
                out.set_index(
                    binding.material,
                    &binding.material_name,
                    binding.slot,
                    index,
                    &binding.texture_name,
                );
            } else {
                out.set(
                    binding.material,
                    &binding.material_name,
                    binding.slot,
                    binding.texture,
                );
            }
        }
        Ok(out)
    }
}

/// 自动匹配的候选贴图。
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Candidate {
    /// 显示名（相对扫描根目录的路径），给状态条与日志用。
    pub label: String,
    /// 实际路径（扫描时是绝对路径）。
    pub path: String,
}

/// 自动匹配的报告：匹配上几个、哪些因为歧义跳过、哪些材质没找到。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct MatchReport {
    pub candidates: usize,
    pub matched: usize,
    pub ambiguous: Vec<String>,
    pub unmatched: Vec<String>,
}

impl MatchReport {
    /// 给状态条用的一句话。
    pub fn summary(&self) -> String {
        let mut text = format!("自动匹配 {} 个材质（候选 {} 张）", self.matched, self.candidates);
        if !self.ambiguous.is_empty() {
            text.push_str(&format!("，{} 个名字有歧义已跳过", self.ambiguous.len()));
        }
        if !self.unmatched.is_empty() {
            text.push_str(&format!("，{} 个材质没匹配到", self.unmatched.len()));
        }
        text
    }
}

/// 套用结果：成功几张、哪些读不到（读不到的不会改动它的材质）。
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct ApplyReport {
    pub applied: usize,
    pub failed: Vec<String>,
}

impl ApplyReport {
    pub fn summary(&self) -> String {
        let mut text = format!("已套用 {} 张贴图", self.applied);
        if !self.failed.is_empty() {
            text.push_str(&format!("，{} 张读取失败", self.failed.len()));
        }
        text
    }
}

// ---------------------------------------------------------------------------
// 路径
// ---------------------------------------------------------------------------

/// 资产文件的绑定文件路径：`dir/model.fbx` → `dir/model.fbx.texmap.json`。
pub fn sidecar_path(asset: &Path) -> PathBuf {
    let mut name = asset
        .file_name()
        .map(|name| name.to_os_string())
        .unwrap_or_default();
    name.push(SIDECAR_SUFFIX);
    match asset.parent() {
        Some(dir) if !dir.as_os_str().is_empty() => dir.join(name),
        _ => PathBuf::from(name),
    }
}

/// 工作区相对路径版本的 [`sidecar_path`]（插件侧用：宿主只认工作区相对路径）。
pub fn sidecar_rel(asset_rel: &str) -> String {
    let (dir, name) = split_rel(asset_rel);
    join_rel(dir, &format!("{name}{SIDECAR_SUFFIX}"))
}

/// 把一条绑定路径解析成「读盘用的路径」。
pub fn resolve_path(base_dir: &str, texture: &str) -> String {
    let texture = texture.replace('\\', "/");
    if Path::new(&texture).is_absolute() {
        return texture;
    }
    let base = base_dir.replace('\\', "/");
    let base = base.trim_end_matches('/');
    if base.is_empty() {
        texture
    } else {
        format!("{base}/{texture}")
    }
}

/// 把用户选的图片路径存成「尽量相对」的形式：在资产目录里就存相对路径，
/// 这样整个工作区搬走之后绑定仍然有效；在目录外才退回绝对路径。
pub fn relativize(asset_dir: &Path, texture: &Path) -> String {
    let dir = asset_dir.canonicalize().unwrap_or_else(|_| asset_dir.to_path_buf());
    let file = texture.canonicalize().unwrap_or_else(|_| texture.to_path_buf());
    match file.strip_prefix(&dir) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => file.to_string_lossy().replace('\\', "/"),
    }
}

fn split_rel(path: &str) -> (&str, &str) {
    match path.rsplit_once('/') {
        Some((dir, name)) => (dir, name),
        None => ("", path),
    }
}

fn join_rel(dir: &str, name: &str) -> String {
    if dir.is_empty() {
        name.to_string()
    } else {
        format!("{dir}/{name}")
    }
}

/// 文件名是不是能用的贴图（按扩展名，大小写不敏感）。
pub fn is_image_name(name: &str) -> bool {
    Path::new(name)
        .extension()
        .and_then(|ext| ext.to_str())
        .map(|ext| IMAGE_EXTS.iter().any(|want| ext.eq_ignore_ascii_case(want)))
        .unwrap_or(false)
}

// ---------------------------------------------------------------------------
// 绑定文件读写
// ---------------------------------------------------------------------------

/// 读资产旁边的绑定文件；不存在返回空表（这是常态，不是错误）。
pub fn load_sidecar(asset: &Path) -> Bindings {
    let path = sidecar_path(asset);
    match std::fs::read_to_string(&path) {
        Ok(text) => Bindings::from_json(&text).unwrap_or_else(|err| {
            eprintln!("asset3d: 绑定文件 {} 读不懂：{err}", path.display());
            Bindings::default()
        }),
        Err(_) => Bindings::default(),
    }
}

/// 写绑定文件。空表也照写：用户把最后一条删掉之后，旧文件必须被清掉，
/// 否则下次打开又会「自己长回来」。
pub fn save_sidecar(asset: &Path, bindings: &Bindings) -> Result<PathBuf, String> {
    let path = sidecar_path(asset);
    let asset_name = asset
        .file_name()
        .map(|name| name.to_string_lossy().to_string())
        .unwrap_or_default();
    let text = bindings.to_json(&asset_name);
    std::fs::write(&path, text).map_err(|err| format!("写入 {} 失败：{err}", path.display()))?;
    Ok(path)
}

// ---------------------------------------------------------------------------
// 自动匹配
// ---------------------------------------------------------------------------

/// 扫一个目录（含一级子目录）找候选贴图。
///
/// 只下探一层：贴图通常放 `textures/` 或 `maps/`，无限递归会把整个工作区扫一遍，
/// 还可能把别的资产的贴图匹配进来。噪声目录（`target` / `.git` / `node_modules`）
/// 直接跳过。
///
/// 这个入口归视口用：插件侧只能经宿主 `host/fs.read` 读盘，枚举由 `tools.rs`
/// 用 `host/fs.list` 自己做，然后喂给 [`auto_match`]。
#[allow(dead_code)]
pub fn enumerate_images(dir: &Path, limit: usize) -> Vec<Candidate> {
    let mut out: Vec<Candidate> = Vec::new();
    walk_images(dir, dir, 0, limit, &mut out);
    out.sort_by(|a, b| a.label.to_lowercase().cmp(&b.label.to_lowercase()));
    out
}

#[allow(dead_code)]
fn walk_images(root: &Path, current: &Path, depth: usize, limit: usize, out: &mut Vec<Candidate>) {
    const NOISE: [&str; 6] = ["target", ".git", "node_modules", "dist", "build", "vendor"];
    let Ok(entries) = std::fs::read_dir(current) else {
        return;
    };
    let mut subdirs: Vec<PathBuf> = Vec::new();
    for entry in entries.flatten() {
        if out.len() >= limit {
            return;
        }
        let path = entry.path();
        let name = entry.file_name().to_string_lossy().to_string();
        if name.starts_with('.') {
            continue;
        }
        match entry.file_type() {
            Ok(kind) if kind.is_dir() => {
                if depth == 0 && !NOISE.contains(&name.as_str()) {
                    subdirs.push(path);
                }
            }
            Ok(kind) if kind.is_file() && is_image_name(&name) => {
                out.push(Candidate {
                    label: relative_label(root, &path),
                    path: path.to_string_lossy().replace('\\', "/"),
                });
            }
            _ => {}
        }
    }
    subdirs.sort();
    for subdir in subdirs {
        walk_images(root, &subdir, depth + 1, limit, out);
        if out.len() >= limit {
            return;
        }
    }
}

#[allow(dead_code)]
fn relative_label(root: &Path, path: &Path) -> String {
    match path.strip_prefix(root) {
        Ok(rel) => rel.to_string_lossy().replace('\\', "/"),
        Err(_) => path.to_string_lossy().replace('\\', "/"),
    }
}

/// 把材质名和贴图文件名都压成「只留字母数字」的形式再比。
///
/// 中英文都算字母数字：`皮肤_BaseColor` 与 `皮肤-base-color` 归一化后都能对上。
fn normalize(text: &str) -> String {
    text.chars()
        .filter(|ch| ch.is_alphanumeric())
        .flat_map(|ch| ch.to_lowercase())
        .collect()
}

/// 按「完整子串 + 公共词元」给一对名字打分。0 表示不匹配。
fn score(material: &str, texture_stem: &str) -> u32 {
    let material_norm = normalize(material);
    let texture_norm = normalize(texture_stem);
    if material_norm.is_empty() || texture_norm.is_empty() {
        return 0;
    }
    if material_norm == texture_norm {
        return 1000;
    }
    // 双向子串：`skin` ↔ `skin_basecolor`、`M_Skin_A` ↔ `skin` 都算命中。
    // 短于 2 个字符的名字不参与子串匹配，否则 `a` 会匹配到所有贴图。
    if material_norm.len() >= 2 && texture_norm.len() >= 2 {
        if texture_norm.contains(&material_norm) || material_norm.contains(&texture_norm) {
            let diff = material_norm.chars().count().abs_diff(texture_norm.chars().count());
            return 700u32.saturating_sub(diff as u32 * 10);
        }
    }
    // 词元交集：`Hand_L_Sleeve` 与 `sleeve_hand.png` 共享 hand / sleeve。
    let material_tokens = tokens(material);
    let texture_tokens = tokens(texture_stem);
    let shared = material_tokens
        .iter()
        .filter(|token| texture_tokens.contains(token))
        .count();
    if shared == 0 {
        return 0;
    }
    let extra = material_tokens.len().saturating_sub(shared);
    ((100 * shared) as u32)
        .saturating_sub(10 * extra as u32)
        .max(1)
}

/// 拆词元：`M_Skin_01` → `["skin"]`、`skin01_albedo` → `["skin", "albedo"]`。
///
/// 丢掉三类噪声：单字符（`M` / `L` 这种左右标记）、纯数字（`01`）、以及词元末尾
/// 的序号（`skin01` → `skin`）。材质名里的左右标记与贴图名里的序号几乎从不承载
/// 语义，留着只会让本该命中的名字错开。
fn tokens(text: &str) -> Vec<String> {
    let mut out: Vec<String> = text
        .split(|ch: char| !ch.is_alphanumeric())
        .filter(|part| part.chars().count() >= 2)
        .map(|part| {
            let lower = normalize(part);
            lower.trim_end_matches(|ch: char| ch.is_ascii_digit()).to_string()
        })
        .filter(|part| !part.is_empty() && !part.chars().all(|ch| ch.is_ascii_digit()))
        .collect();
    out.sort();
    out.dedup();
    out
}

/// 自动匹配：按「文件名里的槽位关键词 + 材质名」给每个 (材质, 槽位) 挑图。
///
/// 三条保守规则（宁可漏配，不可错配）：
/// - 两个候选打平 → 跳过并记进 `ambiguous`，让人自己选；
/// - 已经绑定过、或资产自带贴图的槽位默认不动（`overwrite=false`）；
/// - 打包 ORM 只在「独立金属度 / 粗糙度都没配上」时补，避免一张打包图把用户
///   单独挑的通道盖掉。
pub fn auto_match(
    doc: &AirDoc,
    candidates: &[Candidate],
    overwrite: bool,
    existing: &Bindings,
) -> (Bindings, MatchReport) {
    let mut bindings = existing.clone();
    let mut report = MatchReport {
        candidates: candidates.len(),
        ..Default::default()
    };
    // 先把候选按槽位分类：每个槽位都要筛一遍，分类只做一次。
    let classified: Vec<(Slot, &Candidate, String)> = candidates
        .iter()
        .map(|candidate| {
            let stem = stem_of(candidate);
            (slot_of(&stem), candidate, stem)
        })
        .collect();

    for (index, material) in doc.materials.iter().enumerate() {
        let label = material_label(material, index);
        // 独立槽位先来；打包 ORM 单独处理。
        let mut separate_metal = false;
        let mut separate_rough = false;
        for slot in [
            Slot::BaseColor,
            Slot::Normal,
            Slot::Metallic,
            Slot::Roughness,
            Slot::Occlusion,
            Slot::Emissive,
        ] {
            if !overwrite
                && (bindings.get(index, slot).is_some() || slot.index(material).is_some())
            {
                if slot == Slot::Metallic {
                    separate_metal = true;
                }
                if slot == Slot::Roughness {
                    separate_rough = true;
                }
                continue;
            }
            let relevant: Vec<(Slot, &Candidate, String)> = classified
                .iter()
                .filter(|(candidate_slot, ..)| *candidate_slot == slot)
                .map(|(slot, candidate, stem)| (*slot, *candidate, stem.clone()))
                .collect();
            if relevant.is_empty() {
                // 这个槽位根本没有候选图：白模常见，不值得报「没匹配到」。
                continue;
            }
            match best_match(&material.name, slot, &relevant) {
                Best::Unique(candidate) => {
                    bindings.set(index, &material.name, slot, &candidate.path);
                    report.matched += 1;
                    if slot == Slot::Metallic {
                        separate_metal = true;
                    }
                    if slot == Slot::Roughness {
                        separate_rough = true;
                    }
                }
                Best::Ambiguous => report.ambiguous.push(format!("{label} / {}", slot.label())),
                Best::None => report.unmatched.push(format!("{label} / {}", slot.label())),
            }
        }

        // 打包 ORM：只在独立金属度与粗糙度都空着时补一张。
        if !separate_metal
            && !separate_rough
            && (overwrite
                || (bindings.get(index, Slot::MetallicRoughness).is_none()
                    && material.metallic_roughness_texture.is_none()))
        {
            let relevant: Vec<(Slot, &Candidate, String)> = classified
                .iter()
                .filter(|(candidate_slot, ..)| *candidate_slot == Slot::MetallicRoughness)
                .map(|(slot, candidate, stem)| (*slot, *candidate, stem.clone()))
                .collect();
            if !relevant.is_empty() {
                match best_match(&material.name, Slot::MetallicRoughness, &relevant) {
                    Best::Unique(candidate) => {
                        bindings.set(index, &material.name, Slot::MetallicRoughness, &candidate.path);
                        report.matched += 1;
                    }
                    Best::Ambiguous => report
                        .ambiguous
                        .push(format!("{label} / {}", Slot::MetallicRoughness.label())),
                    Best::None => report
                        .unmatched
                        .push(format!("{label} / {}", Slot::MetallicRoughness.label())),
                }
            }
        }
    }
    (bindings, report)
}

enum Best<'a> {
    Unique(&'a Candidate),
    Ambiguous,
    None,
}

/// 在「已按槽位筛过」的候选里挑与材质名最像的一张；打平算歧义。
fn best_match<'a>(
    material_name: &str,
    _slot: Slot,
    candidates: &[(Slot, &'a Candidate, String)],
) -> Best<'a> {
    let mut best: Option<(u32, &'a Candidate)> = None;
    let mut second = 0u32;
    for (_, candidate, stem) in candidates {
        let score = score(material_name, stem);
        if score == 0 {
            continue;
        }
        match best {
            Some((best_score, _)) if score > best_score => {
                second = best_score;
                best = Some((score, *candidate));
            }
            Some((best_score, _)) if score == best_score => second = score,
            None => best = Some((score, *candidate)),
            _ => {}
        }
    }
    match best {
        Some((score, candidate)) if score > second => Best::Unique(candidate),
        Some(_) => Best::Ambiguous,
        None => Best::None,
    }
}

fn material_label(material: &AirMaterial, index: usize) -> String {
    if material.name.trim().is_empty() {
        format!("#{index}")
    } else {
        material.name.clone()
    }
}

fn stem_of(candidate: &Candidate) -> String {
    Path::new(&candidate.path)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .unwrap_or_else(|| candidate.label.clone())
}

/// 从文件名猜槽位。
///
/// 顺序要紧：`normal` 归一化之后含 `orm` 子串，法线必须排在打包 ORM 前面判。
fn slot_of(stem: &str) -> Slot {
    let norm = normalize(stem);
    let words = tokens(stem);
    if norm.contains("normal") || norm.contains("nrm") || norm.contains("bump") {
        return Slot::Normal;
    }
    if norm.contains("orm") || (norm.contains("metal") && norm.contains("rough")) {
        return Slot::MetallicRoughness;
    }
    if norm.contains("rough") {
        return Slot::Roughness;
    }
    if norm.contains("metal") {
        return Slot::Metallic;
    }
    if norm.contains("occlusion")
        || norm.contains("ambient")
        || words.iter().any(|word| word == "ao")
    {
        return Slot::Occlusion;
    }
    if norm.contains("emiss") || norm.contains("glow") {
        return Slot::Emissive;
    }
    // 认不出来的图当基色：`skin.png` / `body_diffuse_2k.png` 都属于这一类。
    Slot::BaseColor
}

// ---------------------------------------------------------------------------
// 套用
// ---------------------------------------------------------------------------

/// 没有材质的白模补一个默认材质，让贴图有地方挂。
///
/// 返回是否改动过文档。规则刻意保守：
/// - 完全没有材质 → 建一个「默认材质」，所有网格分段都指向它；
/// - 只有一个材质 → 把没指材质的网格分段也收编进来（白模常见：网格存在但
///   材质关联丢了，不收回来的话贴上去也看不见）；
/// - 多个材质 → 只补空网格分段，不去猜哪一段该用哪个材质。
pub fn ensure_materials(doc: &mut AirDoc) -> bool {
    let mut changed = false;
    if doc.materials.is_empty() {
        doc.materials.push(AirMaterial {
            index: 0,
            name: "默认材质".to_string(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            metallic: 0.0,
            roughness: 0.85,
            ..Default::default()
        });
        changed = true;
    }
    let count = doc.materials.len();
    let only = if count == 1 {
        doc.materials[0].name.clone()
    } else {
        String::new()
    };
    for mesh in &mut doc.meshes {
        if mesh.material_parts.is_empty() {
            mesh.material_parts.push(MaterialPart {
                material: Some(0),
                material_name: doc.materials[0].name.clone(),
                triangle_offset: 0,
                triangle_count: (mesh.indices.len() / 3) as u32,
            });
            changed = true;
            continue;
        }
        if count == 1 {
            for part in &mut mesh.material_parts {
                if part.material.is_none() {
                    part.material = Some(0);
                    part.material_name = only.clone();
                    changed = true;
                }
            }
        }
    }
    doc.stats.material_count = doc.materials.len() as u32;
    changed
}

/// 某材质的网格到底有没有 UV。
///
/// 白模常常没有 UV：贴图套上去只会采样到一个纹素，看起来像「贴图没生效」。
/// 视口用它给一条明确的提示，而不是让用户对着纯色发呆。
#[allow(dead_code)]
pub fn has_uv(doc: &AirDoc, material: usize) -> bool {
    for mesh in &doc.meshes {
        let uses = if mesh.material_parts.is_empty() {
            material == 0
        } else {
            mesh.material_parts
                .iter()
                .any(|part| part.material == Some(material as u32))
        };
        if uses && mesh.uvs.iter().any(|uv| uv[0] != 0.0 || uv[1] != 0.0) {
            return true;
        }
    }
    false
}

/// 按绑定表把贴图灌进文档：新贴图追加到 `doc.textures`，材质指向它。
///
/// `read` 收「读盘用的路径」并返回原始字节。为什么不让这里直接开文件：插件侧
/// 只能经宿主 `host/fs.read` 读（工作区闸门），视口侧才用 `std::fs`——把读盘
/// 留在调用方，两边才能共用同一套绑定与编码逻辑。
pub fn apply(
    doc: &mut AirDoc,
    bindings: &Bindings,
    base_dir: &str,
    read: &mut dyn FnMut(&str) -> Result<Vec<u8>, String>,
) -> ApplyReport {
    let mut report = ApplyReport::default();
    if bindings.is_empty() {
        return report;
    }
    ensure_materials(doc);
    // 同一张图被多个材质 / 多个槽位引用时只加一份：贴图是 base64 内嵌的，复制 N 份
    // 会让 AIR 体积按 N 倍膨胀，而渲染侧本来就按材质去重。槽位名不同的同图路径
    // 各留一份，否则面板与引擎看到的「这张图是干嘛的」会错。
    let mut cache: std::collections::HashMap<String, u32> = std::collections::HashMap::new();
    for binding in bindings.iter() {
        // 按部件拆分后材质下标会变（每个部件克隆一份），旧 sidecar 里的下标可能已经
        // 指向另一个部件。名字还在：下标对不上名字时就按名字重定位，避免绑错部件。
        let mut slot_material = binding.material;
        if doc
            .materials
            .get(slot_material)
            .map(|material| {
                !binding.material_name.is_empty()
                    && !material.name.is_empty()
                    && material.name != binding.material_name
            })
            .unwrap_or(false)
        {
            if let Some(found) = doc
                .materials
                .iter()
                .position(|material| material.name == binding.material_name)
            {
                slot_material = found;
            }
        }
        if slot_material >= doc.materials.len() {
            report.failed.push(format!(
                "材质 #{} 不存在（{}）",
                binding.material, binding.texture
            ));
            continue;
        }
        let resolved = if let Some(index) = binding.texture_index {
            // 内置贴图：不读磁盘，直接按下标引用；下标漂移就按名字找回来。
            resolve_builtin(doc, index, &binding.texture_name)
        } else {
            let path = resolve_path(base_dir, &binding.texture);
            let key = format!("{path}|{}", binding.slot.air_slot());
            let mut index = cache.get(&key).copied();
            if index.is_none() {
                if let Ok(bytes) = read(&path) {
                    if !bytes.is_empty() {
                        let created = doc.textures.len() as u32;
                        doc.textures
                            .push(build_texture(created, &binding.texture, binding.slot, bytes));
                        cache.insert(key, created);
                        index = Some(created);
                    }
                }
            }
            index
        };
        match resolved {
            Some(index) => {
                binding
                    .slot
                    .set_index(&mut doc.materials[slot_material], index);
                // 自发光贴图要能看见：glTF 的 emissiveFactor 默认是黑的（0,0,0），
                // 只绑图不抬系数的话贴图会被乘成黑色，用户会以为「贴了没反应」。
                if binding.slot == Slot::Emissive {
                    let material = &mut doc.materials[slot_material];
                    if material.emissive_factor.iter().all(|value| *value <= 0.0) {
                        material.emissive_factor = [1.0, 1.0, 1.0];
                    }
                }
                report.applied += 1;
            }
            None => report.failed.push(if binding.texture_index.is_some() {
                format!("内置贴图「{}」", binding.texture_name)
            } else {
                binding.texture.clone()
            }),
        }
    }
    doc.stats.texture_count = doc.textures.len() as u32;
    report
}

/// 内置贴图下标解析：下标有效且名字对得上就用它；否则按名字重定位；都没有返回 `None`。
///
/// 名字优先于下标是刻意的：资产重新导入后贴图顺序可能变（多一张少一张），名字通常
/// 还是那个名字，按名字找回来的绑定才是用户想要的那张图。
fn resolve_builtin(doc: &AirDoc, index: u32, name: &str) -> Option<u32> {
    if let Some(texture) = doc.textures.get(index as usize) {
        if name.is_empty() || texture.name == name {
            return Some(index);
        }
    }
    if name.is_empty() {
        return None;
    }
    doc.textures
        .iter()
        .position(|texture| texture.name == name)
        .map(|position| position as u32)
}

fn build_texture(index: u32, source: &str, slot: Slot, bytes: Vec<u8>) -> AirTexture {    let (width, height, mime) = util::probe_image_size(&bytes)
        .map(|(w, h, mime)| (Some(w), Some(h), mime.to_string()))
        .unwrap_or((None, None, String::new()));
    let name = Path::new(source)
        .file_stem()
        .map(|stem| stem.to_string_lossy().to_string())
        .filter(|stem| !stem.is_empty())
        .unwrap_or_else(|| format!("texture_{index}"));
    AirTexture {
        index,
        name,
        // 槽位名与 AIR 的口径对齐：面板与引擎都按它显示「这张图是干嘛的」。
        slot: slot.air_slot().to_string(),
        mime_type: mime,
        width,
        height,
        bytes: bytes.len() as u64,
        // 绑定贴图随 AIR 一起走（base64），所以在 AIR 里它就是「已内嵌」。
        embedded: true,
        data_base64: Some(BASE64.encode(&bytes)),
        source_path: Some(source.to_string()),
    }
}

// ---------------------------------------------------------------------------
// 测试
// ---------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// 1×1 PNG：只为了让 `probe_image_size` 能认出尺寸与 MIME。
    const PNG_1X1: &str = "iVBORw0KGgoAAAANSUhEUgAAAAEAAAABCAYAAAAfFcSJAAAADUlEQVR42mP8z8BQDwAEhQGAhKmMIQAAAABJRU5ErkJggg==";

    fn png() -> Vec<u8> {
        BASE64.decode(PNG_1X1).expect("测试用的 PNG 必须能解码")
    }

    fn candidate(path: &str) -> Candidate {
        Candidate {
            label: path.rsplit('/').next().unwrap_or(path).to_string(),
            path: path.to_string(),
        }
    }

    fn doc_with_material(name: &str) -> AirDoc {
        let mut doc = AirDoc::new("fbx", "models/white.fbx");
        doc.materials.push(AirMaterial {
            index: 0,
            name: name.to_string(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            ..Default::default()
        });
        doc
    }

    fn mesh(triangles: u32) -> crate::air::AirMesh {
        let mut mesh = crate::air::AirMesh::default();
        mesh.name = "body".to_string();
        mesh.indices = (0..triangles * 3).collect();
        mesh
    }

    #[test]
    fn bindings_are_deduped_and_ordered() {
        let mut bindings = Bindings::default();
        bindings.set(2, "b", Slot::BaseColor, "b.png");
        bindings.set(0, "a", Slot::BaseColor, "a.png");
        bindings.set(2, "b", Slot::BaseColor, "b2.png");
        assert_eq!(bindings.len(), 2);
        assert_eq!(bindings.get(2, Slot::BaseColor), Some("b2.png"));
        assert_eq!(
            bindings.iter().map(|b| b.material).collect::<Vec<_>>(),
            vec![0, 2]
        );
        assert!(bindings.clear(2, Slot::BaseColor));
        assert!(!bindings.clear(2, Slot::BaseColor));
    }

    #[test]
    fn sidecar_round_trip_keeps_relative_texture() {
        let mut bindings = Bindings::default();
        bindings.set(0, "皮肤", Slot::BaseColor, "textures/skin.png");
        let text = bindings.to_json("white.fbx");
        let back = Bindings::from_json(&text).expect("读回");
        assert_eq!(back, bindings);
        assert_eq!(back.get(0, Slot::BaseColor), Some("textures/skin.png"));
    }

    #[test]
    fn sidecar_rejects_newer_version_and_bad_json() {
        let newer = r#"{"version":99,"bindings":[]}"#;
        assert!(Bindings::from_json(newer).is_err());
        assert!(Bindings::from_json("{oops").is_err());
    }

    #[test]
    fn sidecar_path_appends_after_full_name() {
        let path = sidecar_path(Path::new(r"E:\work\模型.fbx"));
        assert_eq!(
            path.file_name().unwrap().to_string_lossy(),
            "模型.fbx.texmap.json"
        );
        assert_eq!(sidecar_rel("a/b/m.fbx"), "a/b/m.fbx.texmap.json");
        assert_eq!(sidecar_rel("m.fbx"), "m.fbx.texmap.json");
    }

    #[test]
    fn resolve_path_keeps_absolute_and_joins_relative() {
        assert_eq!(
            resolve_path("E:/work", "textures/skin.png"),
            "E:/work/textures/skin.png"
        );
        assert_eq!(resolve_path("E:/work", r"E:\art\skin.png"), "E:/art/skin.png");
        assert_eq!(resolve_path("", "skin.png"), "skin.png");
    }

    #[test]
    fn name_scoring_prefers_exact_then_suffix_then_tokens() {
        assert_eq!(score("Skin", "skin"), 1000);
        assert!(score("Skin", "skin_basecolor") > score("Skin", "fur"));
        assert_eq!(score("Skin", "fur"), 0);
        assert!(score("Hand_L_Sleeve", "sleeve_hand") > 0);
        assert!(score("M_Skin_01", "skin01_albedo") > 0);
        // 单字符不参与子串匹配，避免 `a` 命中所有贴图。
        assert_eq!(score("a", "albedo"), 0);
    }

    #[test]
    fn auto_match_prefers_unique_best_and_skips_ambiguous() {
        let mut doc = AirDoc::new("fbx", "m.fbx");
        for (index, name) in ["Skin", "Hair", "Cloth"].iter().enumerate() {
            doc.materials.push(AirMaterial {
                index: index as u32,
                name: name.to_string(),
                ..Default::default()
            });
        }
        let candidates = vec![
            Candidate {
                label: "skin.png".to_string(),
                path: "/art/skin.png".to_string(),
            },
            Candidate {
                label: "hair_a.png".to_string(),
                path: "/art/hair_a.png".to_string(),
            },
            Candidate {
                label: "hair_b.png".to_string(),
                path: "/art/hair_b.png".to_string(),
            },
        ];
        let (bindings, report) = auto_match(&doc, &candidates, false, &Bindings::default());
        assert_eq!(report.matched, 1);
        assert_eq!(bindings.get(0, Slot::BaseColor), Some("/art/skin.png"));
        assert!(report.ambiguous.iter().any(|entry| entry.starts_with("Hair")));
        assert!(report.unmatched.iter().any(|entry| entry.starts_with("Cloth")));
    }

    #[test]
    fn auto_match_keeps_existing_bindings_unless_overwrite() {
        let doc = doc_with_material("Skin");
        let candidates = vec![Candidate {
            label: "skin.png".to_string(),
            path: "/art/skin.png".to_string(),
        }];
        let mut existing = Bindings::default();
        existing.set(0, "Skin", Slot::BaseColor, "old.png");
        let (kept, _) = auto_match(&doc, &candidates, false, &existing);
        assert_eq!(kept.get(0, Slot::BaseColor), Some("old.png"));
        let (replaced, _) = auto_match(&doc, &candidates, true, &existing);
        assert_eq!(replaced.get(0, Slot::BaseColor), Some("/art/skin.png"));
    }

    #[test]
    fn apply_binds_builtin_texture_by_index_without_reading_files() {
        let mut doc = doc_with_material("Skin");
        doc.textures.push(crate::air::AirTexture {
            index: 0,
            name: "内置皮肤".to_string(),
            slot: "baseColorTexture".to_string(),
            mime_type: "image/png".to_string(),
            width: Some(8),
            height: Some(8),
            bytes: 4,
            embedded: true,
            data_base64: None,
            source_path: None,
        });
        let mut bindings = Bindings::default();
        bindings.set_index(0, "Skin", Slot::BaseColor, 0, "内置皮肤");
        let mut read = |_path: &str| -> Result<Vec<u8>, String> {
            panic!("内置贴图绑定不应读磁盘")
        };
        let report = apply(&mut doc, &bindings, "E:/art", &mut read);
        assert_eq!(report.applied, 1);
        assert!(report.failed.is_empty());
        assert_eq!(doc.materials[0].base_color_texture, Some(0));
    }

    #[test]
    fn apply_relocates_builtin_texture_by_name_when_index_moved() {
        let mut doc = doc_with_material("Skin");
        for (index, name) in ["A", "B"].iter().enumerate() {
            doc.textures.push(crate::air::AirTexture {
                index: index as u32,
                name: name.to_string(),
                slot: "baseColorTexture".to_string(),
                mime_type: "image/png".to_string(),
                width: Some(1),
                height: Some(1),
                bytes: 1,
                embedded: true,
                data_base64: None,
                source_path: None,
            });
        }
        let mut bindings = Bindings::default();
        // 存的是下标 0，但名字是 B：重新导入后顺序变了，按名字找回来。
        bindings.set_index(0, "Skin", Slot::BaseColor, 0, "B");
        let mut read = |_path: &str| -> Result<Vec<u8>, String> { Err("不应读盘".to_string()) };
        let report = apply(&mut doc, &bindings, "", &mut read);
        assert_eq!(report.applied, 1);
        assert_eq!(doc.materials[0].base_color_texture, Some(1));
    }

    #[test]
    fn builtin_binding_round_trips_json() {
        let mut bindings = Bindings::default();
        bindings.set_index(3, "Skin", Slot::Normal, 5, "nrm");
        bindings.set(3, "Skin", Slot::BaseColor, "skin.png");
        let text = bindings.to_json("m.glb");
        let back = Bindings::from_json(&text).expect("应能读回");
        assert_eq!(back.get_binding(3, Slot::Normal).and_then(|b| b.texture_index), Some(5));
        assert_eq!(back.get_binding(3, Slot::Normal).map(|b| b.texture_name.as_str()), Some("nrm"));
        assert_eq!(back.get(3, Slot::BaseColor), Some("skin.png"));
        assert_eq!(back.get_binding(3, Slot::BaseColor).and_then(|b| b.texture_index), None);
    }

    #[test]
    fn apply_point_material_to_texture_and_marks_stats() {
        let mut doc = doc_with_material("Skin");
        let mut bindings = Bindings::default();
        bindings.set(0, "Skin", Slot::BaseColor, "skin.png");
        let mut read = |path: &str| {
            assert_eq!(path, "E:/art/skin.png");
            Ok(png())
        };
        let report = apply(&mut doc, &bindings, "E:/art", &mut read);
        assert_eq!(report.applied, 1);
        assert!(report.failed.is_empty());
        let index = doc.materials[0].base_color_texture.expect("材质应指向新贴图");
        let texture = &doc.textures[index as usize];
        assert_eq!(texture.width, Some(1));
        assert_eq!(texture.height, Some(1));
        assert_eq!(texture.mime_type, "image/png");
        assert_eq!(texture.slot, "baseColorTexture");
        assert!(texture.data_base64.is_some(), "绑定贴图必须内嵌，否则 AIR 不自包含");
        assert_eq!(doc.stats.texture_count, 1);
    }

    #[test]
    fn apply_reports_missing_file_without_touching_material() {
        let mut doc = doc_with_material("Skin");
        let mut bindings = Bindings::default();
        bindings.set(0, "Skin", Slot::BaseColor, "gone.png");
        let mut read = |_path: &str| Err("读不到".to_string());
        let report = apply(&mut doc, &bindings, "E:/art", &mut read);
        assert_eq!(report.applied, 0);
        assert_eq!(report.failed, vec!["gone.png".to_string()]);
        assert!(doc.materials[0].base_color_texture.is_none());
    }

    #[test]
    fn empty_material_list_gets_a_default_and_keeps_parts_attached() {
        let mut doc = AirDoc::new("fbx", "white.fbx");
        doc.meshes.push(mesh(2));
        assert!(ensure_materials(&mut doc));
        assert_eq!(doc.materials.len(), 1);
        assert_eq!(doc.materials[0].name, "默认材质");
        assert_eq!(doc.meshes[0].material_parts.len(), 1);
        assert_eq!(doc.meshes[0].material_parts[0].material, Some(0));
        assert_eq!(doc.meshes[0].material_parts[0].triangle_count, 2);
    }

    #[test]
    fn single_material_adopts_orphan_parts() {
        let mut doc = doc_with_material("Skin");
        let mut m = mesh(1);
        m.material_parts.push(MaterialPart {
            material: None,
            material_name: String::new(),
            triangle_offset: 0,
            triangle_count: 1,
        });
        doc.meshes.push(m);
        assert!(ensure_materials(&mut doc));
        assert_eq!(doc.meshes[0].material_parts[0].material, Some(0));
        assert_eq!(doc.meshes[0].material_parts[0].material_name, "Skin");
    }

    #[test]
    fn has_uv_reports_white_model_without_uvs() {
        let mut doc = doc_with_material("Skin");
        let mut m = mesh(1);
        m.material_parts.push(MaterialPart {
            material: Some(0),
            material_name: "Skin".to_string(),
            triangle_offset: 0,
            triangle_count: 1,
        });
        doc.meshes.push(m);
        assert!(!has_uv(&doc, 0), "全零 UV 等于没有 UV");
        doc.meshes[0].uvs = vec![[0.5, 0.5], [0.0, 1.0], [0.0, 0.0]];
        assert!(has_uv(&doc, 0));
    }

    #[test]
    fn enumerate_images_finds_nested_textures_dir_and_skips_noise() {
        let root = std::env::temp_dir().join(format!("asset3d-texmap-{}", std::process::id()));
        let textures = root.join("textures");
        let noise = root.join("target");
        std::fs::create_dir_all(&textures).unwrap();
        std::fs::create_dir_all(&noise).unwrap();
        std::fs::write(textures.join("skin.png"), png()).unwrap();
        std::fs::write(root.join("hair.JPG"), png()).unwrap();
        std::fs::write(root.join("notes.txt"), b"x").unwrap();
        std::fs::write(noise.join("ignored.png"), png()).unwrap();

        let found = enumerate_images(&root, 100);
        let labels: Vec<String> = found.iter().map(|c| c.label.clone()).collect();
        assert_eq!(labels, vec!["hair.JPG", "textures/skin.png"]);
        let _ = std::fs::remove_dir_all(&root);
    }

    #[test]
    fn sidecar_v1_without_slot_reads_as_base_color() {
        let v1 = r#"{"version":1,"asset":"m.fbx","bindings":[{"material":0,"material_name":"Skin","texture":"skin.png"}]}"#;
        let bindings = Bindings::from_json(v1).expect("v1 绑定文件必须能读");
        assert_eq!(bindings.get(0, Slot::BaseColor), Some("skin.png"));
    }

    #[test]
    fn slot_keywords_are_recognized() {
        assert_eq!(slot_of("skin_basecolor"), Slot::BaseColor);
        assert_eq!(slot_of("skin_albedo"), Slot::BaseColor);
        assert_eq!(slot_of("skin_normal"), Slot::Normal);
        assert_eq!(slot_of("skin_nrm"), Slot::Normal);
        assert_eq!(slot_of("skin_roughness"), Slot::Roughness);
        assert_eq!(slot_of("skin_metallic"), Slot::Metallic);
        assert_eq!(slot_of("skin_orm"), Slot::MetallicRoughness);
        assert_eq!(slot_of("skin_ao"), Slot::Occlusion);
        assert_eq!(slot_of("skin_occlusion"), Slot::Occlusion);
        assert_eq!(slot_of("skin_emissive"), Slot::Emissive);
        // `normal` 里含 `orm` 子串：法线必须优先，别被误判成打包 ORM。
        assert_ne!(slot_of("normal"), Slot::MetallicRoughness);
    }

    #[test]
    fn apply_fills_each_slot_field() {
        let mut doc = doc_with_material("Skin");
        let mut bindings = Bindings::default();
        for (slot, path) in [
            (Slot::BaseColor, "base.png"),
            (Slot::Normal, "normal.png"),
            (Slot::Metallic, "metal.png"),
            (Slot::Roughness, "rough.png"),
            (Slot::Occlusion, "ao.png"),
            (Slot::Emissive, "glow.png"),
        ] {
            bindings.set(0, "Skin", slot, path);
        }
        let mut read = |_path: &str| Ok(png());
        let report = apply(&mut doc, &bindings, "E:/art", &mut read);
        assert_eq!(report.applied, 6);
        for slot in [
            Slot::BaseColor,
            Slot::Normal,
            Slot::Metallic,
            Slot::Roughness,
            Slot::Occlusion,
            Slot::Emissive,
        ] {
            assert!(
                slot.index(&doc.materials[0]).is_some(),
                "{} 槽位应指向贴图",
                slot.label()
            );
        }
        assert_eq!(doc.textures.len(), 6, "槽位不同各留一份贴图元数据");
        assert_eq!(doc.stats.texture_count, 6);
    }

    #[test]
    fn auto_match_fills_pbr_slots_by_keywords() {
        let doc = doc_with_material("Akita");
        let candidates = vec![
            candidate("/art/akita_basecolor.png"),
            candidate("/art/akita_normal.png"),
            candidate("/art/akita_roughness.png"),
            candidate("/art/akita_metallic.png"),
            candidate("/art/akita_ao.png"),
            candidate("/art/akita_emissive.png"),
        ];
        let (bindings, report) = auto_match(&doc, &candidates, false, &Bindings::default());
        assert_eq!(report.matched, 6);
        assert_eq!(
            bindings.get(0, Slot::BaseColor),
            Some("/art/akita_basecolor.png")
        );
        assert_eq!(bindings.get(0, Slot::Normal), Some("/art/akita_normal.png"));
        assert_eq!(
            bindings.get(0, Slot::Roughness),
            Some("/art/akita_roughness.png")
        );
        assert_eq!(
            bindings.get(0, Slot::Metallic),
            Some("/art/akita_metallic.png")
        );
        assert_eq!(bindings.get(0, Slot::Occlusion), Some("/art/akita_ao.png"));
        assert_eq!(
            bindings.get(0, Slot::Emissive),
            Some("/art/akita_emissive.png")
        );
    }

    #[test]
    fn auto_match_prefers_packed_orm_only_without_separate_maps() {
        let doc = doc_with_material("Akita");
        let packed = vec![
            candidate("/art/akita_basecolor.png"),
            candidate("/art/akita_orm.png"),
        ];
        let (bound, report) = auto_match(&doc, &packed, false, &Bindings::default());
        assert_eq!(report.matched, 2, "基色 + 打包 ORM");
        assert_eq!(
            bound.get(0, Slot::MetallicRoughness),
            Some("/art/akita_orm.png")
        );
        // 有独立粗糙度时不碰打包图。
        let mixed = vec![
            candidate("/art/akita_roughness.png"),
            candidate("/art/akita_orm.png"),
        ];
        let (bound, _) = auto_match(&doc, &mixed, false, &Bindings::default());
        assert_eq!(bound.get(0, Slot::MetallicRoughness), None);
        assert_eq!(
            bound.get(0, Slot::Roughness),
            Some("/art/akita_roughness.png")
        );
    }

    #[test]
    fn applied_texture_survives_airb_round_trip() {
        let mut doc = doc_with_material("Skin");
        let mut bindings = Bindings::default();
        bindings.set(0, "Skin", Slot::BaseColor, "skin.png");
        let mut read = |_path: &str| Ok(png());
        apply(&mut doc, &bindings, "", &mut read);

        let encoded = crate::air_bin::encode(&doc);
        let back = crate::air_bin::decode(&encoded.bytes).expect("AIRB 回读");
        assert_eq!(back.textures.len(), 1, "绑定贴图必须进 AIRB 的 JSON 头");
        assert!(
            back.textures[0].data_base64.is_some(),
            "base64 必须原样穿过二进制容器，否则引擎拿到的是没有像素的贴图"
        );
        assert_eq!(back.materials[0].base_color_texture, Some(0));
    }

    #[test]
    fn is_image_name_is_case_insensitive() {
        assert!(is_image_name("A.PNG"));
        assert!(is_image_name("a.jpg"));
        assert!(is_image_name("a.jpeg"));
        // TIFF 两种后缀都认：贴图管线经常交付 `.tif`。
        assert!(is_image_name("a.tif"));
        assert!(is_image_name("A.TIFF"));
        assert!(!is_image_name("a.webp"));
        assert!(!is_image_name("a.txt"));
    }
}
