//! 导出核心：AIR 二进制 / JSON 编码、回读自检、引擎加载器模板渲染。
//!
//! 这里的实现**同时**被两条路径调用：
//!
//! - 插件工具（`tools.rs` 的 `export_asset` / `export_engine_loader`，走宿主 `host/fs.write`）；
//! - 视口进程（`asset3d-gui` 的导出按键，走本地 `std::fs`）。
//!
//! 两边共用同一份编码与自检代码，写出的字节因此逐比特一致——这也是「不要在 GUI 里
//! 复制一份格式实现」的落点：格式只在这里定义一次，任何一侧要改格式都必须改这里。

use std::collections::HashMap;
use std::path::{Path, PathBuf};

use crate::air::AirDoc;
use crate::air_bin;
use crate::util::{self, Container};

// 按部件拆分与插件主程序共用同一份实现。这里用 `#[path]` 引入而不是 `crate::parts`：
// `export_core` 会被多个离线小工具以 `#[path]` 复用，它们各自没有 `mod parts`，
// 用相对路径引入才能让所有消费者都编得过。
#[path = "parts.rs"]
mod parts;

/// 一次导出实际落盘的文件：绝对路径 + 字节数。
#[derive(Debug, Clone)]
pub struct Exported {
    pub paths: Vec<(PathBuf, u64)>,
}

impl Exported {
    pub fn summary(&self) -> String {
        self.paths
            .iter()
            .map(|(path, size)| format!("{}（{}）", path.display(), util::format_bytes(*size)))
            .collect::<Vec<_>>()
            .join("；")
    }
}

/// 读盘并解析成 AIR。口径与插件 `export_asset` 的导入一致：
/// 带动画、内嵌贴图（导出的 AIR 要能独立被引擎读，不能指望引擎回工作区找贴图）。
pub fn import_doc(source: &Path) -> Result<AirDoc, String> {
    let bytes = std::fs::read(source)
        .map_err(|err| format!("读取 {} 失败：{err}", source.display()))?;
    if bytes.is_empty() {
        return Err(format!("{} 是空文件", source.display()));
    }
    // 路径统一成正斜杠：`sniff_container` 与 glTF 的相对引用都按它切目录。
    let hint = source.to_string_lossy().replace('\\', "/");
    // 已经是 AIR（AIRB 二进制或 `format:"air"` JSON）就直接读回：扩展名可能是任意
    // `.air.bin`，不能只靠容器嗅探。分块拆分/收尾在导出时已经做过，这里不重复。
    if let Some(result) = try_load_air(&bytes, &hint) {
        return result;
    }
    let container = util::sniff_container(&hint, &bytes)?;
    let mut doc = AirDoc::new(container.as_str(), &hint);
    match container {
        Container::FbxBinary | Container::FbxAscii => {
            // 外部贴图按源文件同目录解析：视口/导出工具都要把「FBX + textures/」
            // 这种最普通的交付方式读全，否则 AIR 里只有路径没有字节。
            let base: PathBuf = source.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut fetch = |rel: &str| -> Option<Vec<u8>> { std::fs::read(base.join(rel)).ok() };
            crate::fbx::import(&mut doc, &bytes, &hint, true, true, &mut fetch)?;
        }
        // VRM 与 GLB 是同一个容器、同一条解析路径：VRM 专有扩展的识别在
        // `gltf::import` 内部完成（认出来 + 记降级说明，不阻断）。
        Container::Glb | Container::Gltf | Container::Vrm => {
            // glTF 的外部 buffer / 贴图相对源文件目录；视口有真实磁盘权限，
            // 直接按目录拼接即可（`join` 遇到绝对路径会自动替换 base）。
            let base: PathBuf = source.parent().map(Path::to_path_buf).unwrap_or_default();
            let mut fetch = |rel: &str| -> Option<Vec<u8>> {
                // glTF 的 `uri` 按 URI 编码（`Normal%20Map.png`），磁盘上的文件名
                // 是解码后的空格。直接 `join` 原串会把带空格的贴图全部漏掉——
                // 样本集 `Box With Spaces` 正是这种资产：源资产有 logo 贴图，
                // 导出的 AIR 却退回纯灰。视口侧的 `read_sibling` 早已解码，这里
                // 是导出链漏掉的一处。
                let decoded = percent_decode(rel);
                let candidate = base.join(decoded);
                std::fs::read(&candidate).ok()
            };
            crate::gltf::import(&mut doc, &bytes, &hint, true, true, &mut fetch)?;
        }
    }
    // 分块资产按部件拆成独立网格 + 独立材质：与插件工具、视口保持同一口径。
    parts::split_by_parts(&mut doc);
    doc.finalize();
    // 单动作动作包用文件名当动作名；FBX 的 `Unreal Take` 不能带到导出 AIR 里。
    normalize_action_names(&mut doc, &hint);
    Ok(doc)
}

/// 把「动作包文件名」写回动画名：
///
/// - 单动作源（绝大多数 FBX 动作包）始终用文件名，如 `TwinSword_Idle.FBX`；
/// - 多动作源保留有意义的 clip 名，只把 `Unreal Take` / `Take 001` / `Scene`
///   这类通用 take 换成文件名；
/// - 重名追加 ` (2)`、` (3)`，保持稳定顺序。
///
/// 已经是 AIR 的输入不走这里（`import_doc` 提前 return）：AIR 里的名字是上次
/// 导出/合并的结果，重新导出不应被输出文件名覆盖。
pub fn normalize_action_names(doc: &mut AirDoc, label: &str) -> usize {
    let count = doc.animations.len();
    if count == 0 {
        return 0;
    }
    let mut taken: Vec<String> = Vec::with_capacity(count);
    let mut renamed = 0;
    let mut rename_map: HashMap<String, String> = HashMap::new();
    for clip in &mut doc.animations {
        let old_name = clip.name.clone();
        let base = util::action_display_name(&clip.name, label, count);
        let (name, collision) = util::unique_action_name(&base, &taken);
        if collision || name != clip.name {
            renamed += 1;
            clip.name = name.clone();
        }
        taken.push(name.clone());
        rename_map.entry(old_name).or_insert(name);
    }
    // pointer / morph 在 AIR 里是独立的动画数组，但它们在 glTF 里与 TRS
    // 共用同一个 clip 名。改名必须同步，否则视口会把「移动」和「变色」拆成
    // 两条动作（AnimatedColorsCube 就是 pointer 没改名的典型）。
    for clip in &mut doc.pointer_animations {
        if let Some(name) = rename_map.get(&clip.name) {
            clip.name = name.clone();
        }
    }
    for clip in &mut doc.morph_animations {
        if let Some(name) = rename_map.get(&clip.name) {
            clip.name = name.clone();
        }
    }
    renamed
}

/// 编码 AIRB 并回读自检，返回可直接落盘的字节。
///
/// 自检放在**写盘之前**：布局写错在这里就能发现，不会先产出一个坏文件再解释。
pub fn encode_bin(doc: &AirDoc) -> Result<Vec<u8>, String> {
    let encoded = air_bin::encode(doc);
    let check = air_bin::decode(&encoded.bytes)
        .map_err(|err| format!("AIRB 自检失败（不会写出坏文件）：{err}"))?;
    verify(doc, &check)?;
    Ok(encoded.bytes)
}

/// 编码 AIR JSON（pretty）并回读自检，返回可直接落盘的文本。
pub fn encode_json(doc: &AirDoc) -> Result<String, String> {
    let text = serde_json::to_string_pretty(doc)
        .map_err(|err| format!("序列化 JSON 失败：{err}"))?;
    let check: AirDoc = serde_json::from_str(&text)
        .map_err(|err| format!("AIR JSON 自检失败：{err}"))?;
    verify(doc, &check)?;
    Ok(text)
}

/// 一步导出：解析 → 阻断级问题检查 → 按 `format`（bin / json / both）编码 → 写盘。
///
/// `out_bin` / `out_json` 是调用方已经选定的目标路径；`format` 决定实际写哪几个。
pub fn export_air(
    source: &Path,
    format: &str,
    out_bin: Option<&Path>,
    out_json: Option<&Path>,
) -> Result<Exported, String> {
    let doc = import_doc(source)?;
    export_doc(&doc, format, out_bin, out_json)
}

/// 把**已经在内存里的** AIR 落盘。
///
/// 与 [`export_air`] 的区别只有「文档从哪来」：视口在内存里改了材质贴图（白模
/// 上色），导出必须用这份改过的文档，而不是回头重读源文件——重读会把用户刚配好
/// 的贴图全部丢掉。插件侧没有内存文档，走 [`export_air`]。
pub fn export_doc(
    doc: &AirDoc,
    format: &str,
    out_bin: Option<&Path>,
    out_json: Option<&Path>,
) -> Result<Exported, String> {
    if !matches!(format, "bin" | "json" | "both") {
        return Err(format!("format 只能是 bin / json / both，收到 `{format}`"));
    }
    // 阻断级问题一律不落盘：写出「能读但画不对」的资产，比直接报错难查一个数量级。
    if doc.has_errors() {
        return Err(format!(
            "存在 {} 条阻断级问题，已拒绝写出 AIR：\n{}",
            doc.errors.len(),
            doc.error_report()
        ));
    }
    let mut paths: Vec<(PathBuf, u64)> = Vec::new();
    if format == "bin" || format == "both" {
        let target = out_bin.ok_or_else(|| "缺少 .air.bin 目标路径".to_string())?;
        let bytes = encode_bin(doc)?;
        write_bytes(target, &bytes)?;
        paths.push((target.to_path_buf(), bytes.len() as u64));
    }
    if format == "json" || format == "both" {
        let target = out_json.ok_or_else(|| "缺少 .air.json 目标路径".to_string())?;
        let text = encode_json(doc)?;
        write_bytes(target, text.as_bytes())?;
        paths.push((target.to_path_buf(), text.len() as u64));
    }
    Ok(Exported { paths })
}

/// 把引擎加载器源码写到 `target`，返回字节数。
pub fn export_loader(target: &Path) -> Result<u64, String> {
    let source = render_loader()?;
    write_bytes(target, source.as_bytes())?;
    Ok(source.len() as u64)
}

/// `%20` 这类 URI 转义：glTF 的外部 `uri` 按 URI 编码，磁盘文件名是解码后的。
///
/// 只处理百分号转义，不做完整 URI 解析：调用方已经在本地目录拼接，`://` /
/// `data:` 由解析器自己处理（不会走到这里）。
fn percent_decode(input: &str) -> String {
    let bytes = input.as_bytes();
    let mut out: Vec<u8> = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] == b'%' && index + 2 < bytes.len() {
            let hex = std::str::from_utf8(&bytes[index + 1..index + 3]).ok();
            if let Some(byte) = hex.and_then(|hex| u8::from_str_radix(hex, 16).ok()) {
                out.push(byte);
                index += 3;
                continue;
            }
        }
        out.push(bytes[index]);
        index += 1;
    }
    String::from_utf8(out).unwrap_or_else(|_| input.to_string())
}

fn write_bytes(target: &Path, bytes: &[u8]) -> Result<(), String> {
    if let Some(parent) = target.parent() {
        if !parent.as_os_str().is_empty() && !parent.exists() {
            std::fs::create_dir_all(parent)
                .map_err(|err| format!("创建目录 {} 失败：{err}", parent.display()))?;
        }
    }
    std::fs::write(target, bytes).map_err(|err| format!("写入 {} 失败：{err}", target.display()))
}

// ---------------------------------------------------------------------------
// AIR 回读：把导出的 .air.bin / .air.json 当资产重新打开
// ---------------------------------------------------------------------------

/// 尝试按 AIR 读取；不是 AIR 就返回 `None`，调用方继续按 FBX / glTF 解析。
///
/// 判定完全按**内容**，不看扩展名：`.air.bin` 的真实后缀是 `bin`，改名成 `.dat`
/// 也该能打开；反过来，把 glTF 改名成 `.air.json` 不该被当成 AIR 硬解。
/// 两段式：先做一次便宜的头判断，确认像 AIR 才付全量 JSON 解析的代价。
pub fn try_load_air(bytes: &[u8], hint: &str) -> Option<Result<AirDoc, String>> {
    if crate::air_bin::looks_like_airb(bytes) {
        return Some(
            crate::air_bin::decode(bytes).and_then(|doc| finish_air(doc, hint)),
        );
    }
    if !looks_like_air_json(bytes) {
        return None;
    }
    let doc: AirDoc = match serde_json::from_slice(bytes) {
        Ok(doc) => doc,
        // 长得像 JSON 但不是 AIR：交给上层按 .gltf 处理，不要在这里报错。
        Err(_) => return None,
    };
    if doc.format != "air" {
        return None;
    }
    Some(finish_air(doc, hint))
}

/// 便宜的头判断：JSON 开头 + 前 4 KiB 里同时出现 `"format"` 与 `"air"`。
///
/// 不能只看第一个字段的名字：AIR 可能是别人手写/重排过字段的，宁可多解析几次，
/// 也不要把一份合法 AIR 当成 glTF。
fn looks_like_air_json(bytes: &[u8]) -> bool {
    let start = bytes
        .iter()
        .position(|byte| !byte.is_ascii_whitespace())
        .unwrap_or(bytes.len());
    if bytes.get(start) != Some(&b'{') {
        return false;
    }
    let head = &bytes[..bytes.len().min(4096)];
    let text = String::from_utf8_lossy(head);
    text.contains("\"format\"") && text.contains("\"air\"")
}

/// 读回来的统一收尾：版本检查 + 统计重算 + 一致性校验。
///
/// 文件可能是手改过的（AIR 的 JSON 本来就是给人改的），所以校验不能跳过；
/// `issues` 去重是因为原文件里已经带了一份导入期问题，`finalize` 会再算一遍。
fn finish_air(mut doc: AirDoc, hint: &str) -> Result<AirDoc, String> {
    if doc.air_version > crate::air::AIR_VERSION {
        return Err(format!(
            "AIR 版本 {} 高于本工具（{}）：请升级 asset3d",
            doc.air_version,
            crate::air::AIR_VERSION
        ));
    }
    if doc.source.path.is_empty() {
        doc.source.path = hint.to_string();
    }
    doc.finalize();
    let mut seen = std::collections::HashSet::new();
    doc.issues.retain(|issue| seen.insert(issue.clone()));
    Ok(doc)
}

// ---------------------------------------------------------------------------
// 回读自检
// ---------------------------------------------------------------------------

/// 导出后的回读自检：结构、抽样数值、AABB 重算三层。
///
/// 只比长度抓不到「字段布局错位把 x 读成 y」这类错误——长度分毫不差，画面却全歪。
/// 所以每个网格再抽首/中/末三个顶点逐分量比位置、法线、UV、权重，索引比首尾，
/// 最后用回读的 positions 重算 AABB 和文件里存的包围盒对照。
pub fn verify(expected: &AirDoc, actual: &AirDoc) -> Result<(), String> {
    if expected.meshes.len() != actual.meshes.len() {
        return Err(format!(
            "自检失败：网格数 {} → {}",
            expected.meshes.len(),
            actual.meshes.len()
        ));
    }
    if expected.nodes.len() != actual.nodes.len()
        || expected.materials.len() != actual.materials.len()
        || expected.textures.len() != actual.textures.len()
        || expected.skins.len() != actual.skins.len()
        || expected.animations.len() != actual.animations.len()
        || expected.morph_animations.len() != actual.morph_animations.len()
        || expected.pointer_animations.len() != actual.pointer_animations.len()
        || expected.texture_transforms.len() != actual.texture_transforms.len()
        || expected.material_extensions.len() != actual.material_extensions.len()
        || expected.node_visibility.len() != actual.node_visibility.len()
    {
        return Err(format!(
            "自检失败：结构长度不一致（节点 {}→{}、材质 {}→{}、贴图 {}→{}、蒙皮 {}→{}、动画 {}→{}）",
            expected.nodes.len(),
            actual.nodes.len(),
            expected.materials.len(),
            actual.materials.len(),
            expected.textures.len(),
            actual.textures.len(),
            expected.skins.len(),
            actual.skins.len(),
            expected.animations.len(),
            actual.animations.len()
        ));
    }
    for (i, (a, b)) in expected.meshes.iter().zip(actual.meshes.iter()).enumerate() {
        if a.positions.len() != b.positions.len() || a.indices.len() != b.indices.len() {
            return Err(format!(
                "自检失败：网格 #{i} 顶点 {} → {}、索引 {} → {}",
                a.positions.len(),
                b.positions.len(),
                a.indices.len(),
                b.indices.len()
            ));
        }
        if a.joints.len() != b.joints.len() || a.weights.len() != b.weights.len() {
            return Err(format!("自检失败：网格 #{i} 的关节/权重长度不一致"));
        }
        // 抽样逐分量比对：首、中、末三个顶点足以抓住整体错位，又不用遍历全量。
        for probe in sample_indices(a.positions.len()) {
            // 位置用位模式比：回读必须是逐比特还原，带容差反而会漏掉低位写坏。
            let same_position = a.positions[probe]
                .iter()
                .map(|v| v.to_bits())
                .eq(b.positions[probe].iter().map(|v| v.to_bits()));
            if !same_position {
                return Err(format!(
                    "自检失败：网格 #{i} 顶点 #{probe} 位置不一致 {:?} → {:?}",
                    a.positions[probe], b.positions[probe]
                ));
            }
            if let (Some(na), Some(nb)) = (a.normals.get(probe), b.normals.get(probe)) {
                if !approx_eq3(na, nb, 1e-6) {
                    return Err(format!(
                        "自检失败：网格 #{i} 顶点 #{probe} 法线不一致 {na:?} → {nb:?}"
                    ));
                }
            }
            if let (Some(ua), Some(ub)) = (a.uvs.get(probe), b.uvs.get(probe)) {
                if !approx_eq2(ua, ub, 1e-6) {
                    return Err(format!(
                        "自检失败：网格 #{i} 顶点 #{probe} UV 不一致 {ua:?} → {ub:?}"
                    ));
                }
            }
            if let (Some(wa), Some(wb)) = (a.weights.get(probe), b.weights.get(probe)) {
                if !approx_eq4(wa, wb, 1e-5) {
                    return Err(format!(
                        "自检失败：网格 #{i} 顶点 #{probe} 权重不一致 {wa:?} → {wb:?}"
                    ));
                }
            }
            if let (Some(ja), Some(jb)) = (a.joints.get(probe), b.joints.get(probe)) {
                if ja != jb {
                    return Err(format!(
                        "自检失败：网格 #{i} 顶点 #{probe} 关节索引不一致 {ja:?} → {jb:?}"
                    ));
                }
            }
        }
        // 索引比首尾：索引用 `u32` 定长写，错位会直接表现成首尾元素对不上。
        if a.indices.first() != b.indices.first() || a.indices.last() != b.indices.last() {
            return Err(format!(
                "自检失败：网格 #{i} 索引首尾不一致 {:?}/{:?} → {:?}/{:?}",
                a.indices.first(),
                a.indices.last(),
                b.indices.first(),
                b.indices.last()
            ));
        }
        // AABB 重算：包围盒是导出时算好写死的，回读后用顶点重算一遍才能真正对上。
        let (min, max) = recompute_aabb(&b.positions);
        if !approx_eq3(&min, &b.aabb_min, 1e-4) || !approx_eq3(&max, &b.aabb_max, 1e-4) {
            return Err(format!(
                "自检失败：网格 #{i} AABB 与顶点不符（重算 {min:?}~{max:?}，文件存 {:?}~{:?}）",
                b.aabb_min, b.aabb_max
            ));
        }
    }
    // 蒙皮：关节表逐项比，IBM 抽首/末两个矩阵（单次导出最多几十根骨，抽检够用）。
    for (i, (a, b)) in expected.skins.iter().zip(actual.skins.iter()).enumerate() {
        if a.joints != b.joints {
            return Err(format!(
                "自检失败：蒙皮 #{i} 关节表不一致（{} → {} 项）",
                a.joints.len(),
                b.joints.len()
            ));
        }
        if a.inverse_bind_matrices.len() != b.inverse_bind_matrices.len() {
            return Err(format!(
                "自检失败：蒙皮 #{i} IBM 数量 {} → {}",
                a.inverse_bind_matrices.len(),
                b.inverse_bind_matrices.len()
            ));
        }
        for probe in sample_indices(a.inverse_bind_matrices.len()) {
            let (ma, mb) = (&a.inverse_bind_matrices[probe], &b.inverse_bind_matrices[probe]);
            if !approx_eq16(ma, mb, 1e-5) {
                return Err(format!(
                    "自检失败：蒙皮 #{i} 第 {probe} 个 IBM 不一致 {ma:?} → {mb:?}"
                ));
            }
        }
    }
    Ok(())
}

/// 抽样下标：首、中、末（去重后返回，空集返回空）。
fn sample_indices(len: usize) -> Vec<usize> {
    match len {
        0 => Vec::new(),
        1 => vec![0],
        2 => vec![0, 1],
        _ => vec![0, len / 2, len - 1],
    }
}

fn approx_eq3(a: &[f32; 3], b: &[f32; 3], tol: f32) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| (x - y).abs() <= tol * x.abs().max(1.0))
}

fn approx_eq2(a: &[f32; 2], b: &[f32; 2], tol: f32) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| (x - y).abs() <= tol * x.abs().max(1.0))
}

fn approx_eq4(a: &[f32; 4], b: &[f32; 4], tol: f32) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| (x - y).abs() <= tol * x.abs().max(1.0))
}

fn approx_eq16(a: &[f32; 16], b: &[f32; 16], tol: f32) -> bool {
    a.iter()
        .zip(b.iter())
        .all(|(x, y)| (x - y).abs() <= tol * x.abs().max(1.0))
}

/// 用顶点重算 AABB；空网格回零盒（与导出侧口径一致）。
fn recompute_aabb(positions: &[[f32; 3]]) -> ([f32; 3], [f32; 3]) {
    if positions.is_empty() {
        return ([0.0; 3], [0.0; 3]);
    }
    let mut min = [f32::INFINITY; 3];
    let mut max = [f32::NEG_INFINITY; 3];
    for p in positions {
        for axis in 0..3 {
            min[axis] = min[axis].min(p[axis]);
            max[axis] = max[axis].max(p[axis]);
        }
    }
    (min, max)
}

// ---------------------------------------------------------------------------
// 引擎加载器模板渲染
// ---------------------------------------------------------------------------

/// 加载器模板里的四个占位符——全部都要替换，少一个就不许落盘。
pub const LOADER_PLACEHOLDERS: [&str; 4] = [
    "__GENERATED_FROM__",
    "__GENERATED_AT__",
    "__AIR_VERSION__",
    "__AIRB_VERSION__",
];

/// 渲染 `assets/air_loader.rs.txt`：占位符全量替换 + 残留兜底。
///
/// 返回 `Err` 的两种情形都是**模板自身缺陷**，宁可报错，也不要把带 `__XXX__`
/// 的源码写进用户的工程里。
pub fn render_loader() -> Result<String, String> {
    let template = include_str!("../assets/air_loader.rs.txt");
    let air_version = crate::air::AIR_VERSION;
    let airb_version = air_bin::VERSION;

    let mut source = template.to_string();
    let rendered = [
        (
            LOADER_PLACEHOLDERS[0],
            format!("asset3d 插件 export_engine_loader｜AIR v{air_version} / AIRB v{airb_version}"),
        ),
        (LOADER_PLACEHOLDERS[1], utc_timestamp_now()),
        (LOADER_PLACEHOLDERS[2], air_version.to_string()),
        (LOADER_PLACEHOLDERS[3], airb_version.to_string()),
    ];
    for (token, value) in rendered {
        source = source.replace(token, &value);
    }

    if let Some(token) = find_placeholder(&source) {
        return Err(format!(
            "加载器模板存在未替换的占位符 {token}：请修 assets/air_loader.rs.txt 或 render_loader"
        ));
    }
    Ok(source)
}

/// 在文本里找 `__LIKE_THIS__` 形状的残留占位符。
///
/// 只认「`__` + 全大写/数字/下划线 + `__`」，避免把普通文本里的 `__` 误判成占位符。
pub fn find_placeholder(text: &str) -> Option<String> {
    let bytes = text.as_bytes();
    let mut i = 0usize;
    while i + 1 < bytes.len() {
        if bytes[i] == b'_' && bytes[i + 1] == b'_' {
            let start = i;
            let mut j = i + 2;
            loop {
                // 先看是不是闭合的 "__"：位置必须晚于名字的至少一个字符。
                if j + 1 < bytes.len() && bytes[j] == b'_' && bytes[j + 1] == b'_' {
                    if j > start + 2 {
                        return Some(text[start..j + 2].to_string());
                    }
                    break;
                }
                // 名字段只允许大写字母、数字、下划线。
                if j >= bytes.len()
                    || !(bytes[j].is_ascii_uppercase()
                        || bytes[j].is_ascii_digit()
                        || bytes[j] == b'_')
                {
                    break;
                }
                j += 1;
            }
            i += 2;
        } else {
            i += 1;
        }
    }
    None
}

/// 当前 UTC 时间，格式 `YYYY-MM-DD HH:MM:SS UTC`。
///
/// 只为一行注释引入 chrono 不值得，这里直接用 `SystemTime` + 公历换算。
pub fn utc_timestamp_now() -> String {
    let secs = std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_secs())
        .unwrap_or(0);
    let days = (secs / 86_400) as i64;
    let rem = secs % 86_400;
    let (year, month, day) = civil_from_unix_days(days);
    format!(
        "{year:04}-{month:02}-{day:02} {:02}:{:02}:{:02} UTC",
        rem / 3_600,
        (rem % 3_600) / 60,
        rem % 60
    )
}

/// Unix 天数 → (年, 月, 日)，Howard Hinnant 的 civil_from_days 算法。
pub fn civil_from_unix_days(days: i64) -> (i64, u32, u32) {
    let z = days + 719_468;
    let era = if z >= 0 { z } else { z - 146_096 } / 146_097;
    let doe = z - era * 146_097;
    let yoe = (doe - doe / 1_460 + doe / 36_524 - doe / 146_096) / 365;
    let y = yoe + era * 400;
    let doy = doe - (365 * yoe + yoe / 4 - yoe / 100);
    let mp = (5 * doy + 2) / 153;
    let day = (doy - (153 * mp + 2) / 5 + 1) as u32;
    let month = if mp < 10 { mp + 3 } else { mp - 9 } as u32;
    (if month <= 2 { y + 1 } else { y }, month, day)
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::air::{AirMaterial, AirMesh};

    fn sample() -> AirDoc {
        let mut doc = AirDoc::new("fbx", "white.fbx");
        doc.materials.push(AirMaterial {
            index: 0,
            name: "Skin".to_string(),
            base_color: [1.0, 1.0, 1.0, 1.0],
            ..Default::default()
        });
        let mut mesh = AirMesh::default();
        mesh.name = "body".to_string();
        mesh.positions = vec![[0.0, 0.0, 0.0], [1.0, 0.0, 0.0], [0.0, 1.0, 0.0]];
        mesh.normals = vec![[0.0, 0.0, 1.0]; 3];
        mesh.uvs = vec![[0.0, 0.0]; 3];
        mesh.indices = vec![0, 1, 2];
        // AABB 由导入器算好写死，`finalize` 不会重算；这里手工对齐，否则导出的
        // 回读自检会按「AABB 与顶点不符」拒写。
        mesh.aabb_min = [0.0, 0.0, 0.0];
        mesh.aabb_max = [1.0, 1.0, 0.0];
        doc.meshes.push(mesh);
        doc.finalize();
        doc
    }

    fn animation(name: &str) -> crate::air::AirAnimation {
        crate::air::AirAnimation {
            name: name.to_string(),
            duration: 1.0,
            tracks: Vec::new(),
            notifies: Vec::new(),
            root_motion: None,
        }
    }

    #[test]
    fn export_names_single_action_pack_after_its_file() {
        let mut doc = sample();
        doc.animations = vec![animation("Unreal Take")];
        let renamed = normalize_action_names(&mut doc, "C:/actions/TwinSword_Idle.FBX");
        assert_eq!(renamed, 1);
        assert_eq!(doc.animations[0].name, "TwinSword_Idle");
    }

    #[test]
    fn action_rename_syncs_pointer_and_morph_clips() {
        let mut doc = sample();
        doc.animations = vec![animation("Cube Animation")];
        doc.pointer_animations
            .push(crate::air::AirPointerAnimation {
                name: "Cube Animation".to_string(),
                duration: 2.5,
                tracks: Vec::new(),
            });
        doc.morph_animations
            .push(crate::air::AirMorphAnimation {
                name: "Cube Animation".to_string(),
                duration: 2.5,
                tracks: Vec::new(),
            });
        normalize_action_names(&mut doc, "AnimatedColorsCube.gltf");
        assert_eq!(doc.animations[0].name, "AnimatedColorsCube");
        assert_eq!(doc.pointer_animations[0].name, "AnimatedColorsCube");
        assert_eq!(doc.morph_animations[0].name, "AnimatedColorsCube");
    }

    #[test]
    fn export_keeps_meaningful_names_of_multi_clip_files() {
        let mut doc = sample();
        doc.animations = vec![animation("Run"), animation("Walk")];
        assert_eq!(normalize_action_names(&mut doc, "hero.glb"), 0);
        assert_eq!(doc.animations[0].name, "Run");
        assert_eq!(doc.animations[1].name, "Walk");
    }

    #[test]
    fn export_replaces_generic_takes_and_suffixes_duplicates() {
        let mut doc = sample();
        doc.animations = vec![
            animation("Unreal Take"),
            animation("Unreal Take"),
            animation("Take 001"),
        ];
        normalize_action_names(&mut doc, "TwinSword.FBX");
        assert_eq!(doc.animations[0].name, "TwinSword");
        assert_eq!(doc.animations[1].name, "TwinSword (2)");
        assert_eq!(doc.animations[2].name, "TwinSword (3)");
    }

    #[test]
    fn percent_encoded_gltf_uri_decodes_for_local_reads() {
        // glTF 的 `images[].uri` 是 URI：磁盘文件名是空格，JSON 里写 `%20`。
        // 不解码时 `Box With Spaces` 的三张贴图全部读不到，AIR 退回纯灰。
        assert_eq!(percent_decode("Normal%20Map.png"), "Normal Map.png");
        assert_eq!(
            percent_decode("glTF%20Logo%20With%20Spaces.png"),
            "glTF Logo With Spaces.png"
        );
        assert_eq!(percent_decode("100%.png"), "100%.png");
        assert_eq!(percent_decode("a%zzb.png"), "a%zzb.png");
    }

    /// 贴图 MIME 为空（外部贴图已丢失）时也要能编码 + 回读。
    ///
    /// 字段带 `skip_serializing_if` 却没有 `default` 的经典陷阱：JSON 里省掉字段，
    /// 回读按必填报错，于是「带一张坏贴图的资产」永远导不出来。
    /// 导出的 AIRB 必须能原样读回来（含贴图与动画），而且读回后仍通过自检。
    #[test]
    fn exported_air_bin_reads_back_as_document() {
        let mut doc = sample();
        doc.textures.push(crate::air::AirTexture {
            index: 0,
            name: "skin".to_string(),
            slot: "baseColorTexture".to_string(),
            mime_type: "image/png".to_string(),
            width: Some(1),
            height: Some(1),
            bytes: 68,
            embedded: true,
            data_base64: Some("AA==".to_string()),
            source_path: None,
        });
        doc.materials[0].base_color_texture = Some(0);
        doc.stats.texture_count = 1;
        doc.animations.push(crate::air::AirAnimation {
            name: "walk".to_string(),
            duration: 1.0,
            tracks: Vec::new(),
            notifies: Vec::new(),
            root_motion: None,
        });

        let bytes = encode_bin(&doc).expect("编码 AIRB");
        let loaded = try_load_air(&bytes, "models/white.air.bin")
            .expect("AIRB 魔数应被识别")
            .expect("AIRB 应能读回");
        verify(&doc, &loaded).expect("读回后必须通过自检");
        assert_eq!(loaded.air_version, crate::air::AIR_VERSION);
        assert_eq!(loaded.textures.len(), 1);
        assert!(loaded.textures[0].data_base64.is_some(), "贴图字节要一起读回");
        assert_eq!(loaded.animations.len(), 1);
    }

    /// JSON 版同样要能读回：手改过的 AIR 也要能被工具继续消费。
    #[test]
    fn exported_air_json_reads_back_as_document() {
        let mut doc = sample();
        doc.textures.push(crate::air::AirTexture {
            index: 0,
            name: "skin".to_string(),
            slot: "baseColorTexture".to_string(),
            mime_type: "image/png".to_string(),
            width: Some(1),
            height: Some(1),
            bytes: 68,
            embedded: true,
            data_base64: Some("AA==".to_string()),
            source_path: None,
        });
        doc.materials[0].base_color_texture = Some(0);

        let text = encode_json(&doc).expect("编码 JSON");
        let loaded = try_load_air(text.as_bytes(), "models/white.air.json")
            .expect("JSON 应被识别为 AIR")
            .expect("AIR JSON 应能读回");
        verify(&doc, &loaded).expect("读回后必须通过自检");
        assert_eq!(loaded.materials[0].base_color_texture, Some(0));
    }

    /// 普通 glTF 的 JSON 不能被误当成 AIR 硬解。
    #[test]
    fn non_air_json_is_not_mistaken_for_air() {
        let gltf = br#"{"asset":{"version":"2.0"},"meshes":[],"nodes":[]}"#;
        assert!(
            try_load_air(gltf, "models/a.gltf").is_none(),
            "glTF 应交给 glTF 解析器，不该在这里被吞掉"
        );
    }

    /// 截断的 AIRB 必须报错，而不是「读出一份空文档」。
    #[test]
    fn truncated_airb_is_reported() {
        let doc = sample();
        let mut bytes = encode_bin(&doc).expect("编码 AIRB");
        bytes.truncate(bytes.len() - 4);
        let result = try_load_air(&bytes, "models/white.air.bin")
            .expect("AIRB 魔数应被识别");
        assert!(result.is_err(), "截断的 AIRB 必须报错");
    }

    #[test]
    fn texture_without_mime_round_trips_json() {
        let mut doc = sample();
        doc.textures.push(crate::air::AirTexture {
            index: 0,
            name: "missing_external".to_string(),
            slot: "DiffuseColor".to_string(),
            mime_type: String::new(),
            bytes: 0,
            source_path: Some("D:/gone/skin.png".to_string()),
            ..Default::default()
        });
        doc.materials[0].base_color_texture = Some(0);
        doc.stats.texture_count = 1;

        let text = encode_json(&doc).expect("空 MIME 的贴图必须能编码并回读");
        assert!(
            !text.contains("\"mime_type\""),
            "空 MIME 不该写进 JSON：{text}"
        );
    }

    #[test]
    fn export_doc_refuses_blocking_errors() {
        let mut doc = sample();
        doc.errors.push("网格 #0 索引越界".to_string());
        let err = export_doc(&doc, "json", None, Some(Path::new("out.air.json"))).unwrap_err();
        assert!(err.contains("阻断级"), "应拒绝导出，实际：{err}");
    }

    #[test]
    fn export_doc_requires_target_per_format() {
        let doc = sample();
        assert!(export_doc(&doc, "bin", None, None).is_err());
        assert!(export_doc(&doc, "json", None, None).is_err());
        assert!(export_doc(&doc, "both", None, None).is_err());
        assert!(export_doc(&doc, "obj", None, None).is_err());
    }

    /// 视口导出走的是 `export_doc`：内存里改过的材质贴图必须原样落进 JSON。
    #[test]
    fn export_doc_writes_the_document_it_was_given() {
        let mut doc = sample();
        doc.textures.push(crate::air::AirTexture {
            index: 0,
            name: "skin".to_string(),
            slot: "baseColorTexture".to_string(),
            mime_type: "image/png".to_string(),
            width: Some(1),
            height: Some(1),
            bytes: 1,
            embedded: true,
            data_base64: Some("AA==".to_string()),
            source_path: None,
        });
        doc.materials[0].base_color_texture = Some(0);
        doc.stats.texture_count = 1;

        let dir = std::env::temp_dir().join(format!("asset3d-export-{}", std::process::id()));
        std::fs::create_dir_all(&dir).unwrap();
        let target = dir.join("white.air.json");
        let exported = export_doc(&doc, "json", None, Some(&target)).expect("导出应成功");
        assert_eq!(exported.paths.len(), 1);
        let text = std::fs::read_to_string(&target).unwrap();
        assert!(text.contains("\"baseColorTexture\""), "材质应指向贴图");
        assert!(text.contains("\"image/png\""), "贴图元数据应落盘");
        assert!(text.contains("\"format\": \"air\""));
        let _ = std::fs::remove_dir_all(&dir);
    }
}
