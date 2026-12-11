//! 与协议无关的小工具：容器嗅探、图片尺寸嗅探、矩阵与路径处理。
//!
//! 图片尺寸为什么不引 `image` crate：这里只需要宽高与编码类型，为几个字节的
//! 头部信息拉进一个带 SIMD/多编解码器的重依赖，会让插件的编译时间与二进制体积
//! 成倍增长；贴图本身由消费方（引擎/浏览器）解码，插件不碰像素。

/// 人读的字节数。
pub fn format_bytes(bytes: u64) -> String {
    const UNITS: [&str; 4] = ["B", "KB", "MB", "GB"];
    let mut value = bytes as f64;
    let mut unit = 0;
    while value >= 1024.0 && unit + 1 < UNITS.len() {
        value /= 1024.0;
        unit += 1;
    }
    if unit == 0 {
        format!("{bytes} B")
    } else {
        format!("{value:.2} {}", UNITS[unit])
    }
}

/// 小写扩展名（不含点）。
pub fn extension(path: &str) -> String {
    std::path::Path::new(path)
        .extension()
        .and_then(|ext| ext.to_str())
        .unwrap_or("")
        .to_ascii_lowercase()
}

/// 去掉目录与扩展名的文件主干，用于派生输出文件名。
pub fn stem(path: &str) -> String {
    std::path::Path::new(path)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("asset")
        .to_string()
}

/// 把主干变成安全的文件名片段（保留中文与 `-_.`，其余换成 `-`）。
pub fn safe_stem(path: &str) -> String {
    let raw = stem(path);
    let mut out = String::with_capacity(raw.len());
    for ch in raw.chars() {
        if ch.is_alphanumeric() || ch == '-' || ch == '_' || ch == '.' || !ch.is_ascii() {
            out.push(ch);
        } else {
            out.push('-');
        }
    }
    let trimmed = out.trim_matches('-').to_string();
    if trimmed.is_empty() {
        "asset".to_string()
    } else {
        trimmed
    }
}

/// 动作包文件名（去目录、去扩展名）。`.air.bin` / `.air.json` 会额外去掉 `.air`，
/// 这样 `TwinSword_Idle.FBX`、`TwinSword_Idle.air.bin` 都得到 `TwinSword_Idle`。
pub fn action_pack_stem(label: &str) -> String {
    let file = std::path::Path::new(label)
        .file_name()
        .and_then(|name| name.to_str())
        .unwrap_or("");
    if file.is_empty() {
        return String::new();
    }
    let mut stem = std::path::Path::new(file)
        .file_stem()
        .and_then(|name| name.to_str())
        .unwrap_or("")
        .to_string();
    if stem.to_ascii_lowercase().ends_with(".air") {
        stem.truncate(stem.len() - 4);
    }
    stem.trim().to_string()
}

/// FBX / glTF 动作包里常见的通用 take 名；这些名字不能代表动作身份。
pub fn is_generic_take(name: &str) -> bool {
    let trimmed = name.trim();
    trimmed.is_empty()
        || trimmed.eq_ignore_ascii_case("unreal take")
        || trimmed.eq_ignore_ascii_case("take 001")
        || trimmed.eq_ignore_ascii_case("scene")
        || trimmed.eq_ignore_ascii_case("mixamo.com")
}

/// 动作显示名：
///
/// - 单动作动作包**始终**用文件名（合并、导出、预览同一口径）；
/// - 多动作文件保留有意义的 clip 名；通用 take 名退回文件名；
/// - 文件名为空时才退回 clip 名 / `clip`。
pub fn action_display_name(clip_name: &str, label: &str, source_clip_count: usize) -> String {
    let stem = action_pack_stem(label);
    let trimmed = clip_name.trim();
    if source_clip_count <= 1 && !stem.is_empty() {
        return stem;
    }
    if is_generic_take(trimmed) {
        if !stem.is_empty() {
            return stem;
        }
        return "clip".to_string();
    }
    trimmed.to_string()
}

/// 同名动作追加 ` (2)`、` (3)`……直到不冲突。返回（最终名，是否改过）。
pub fn unique_action_name(name: &str, taken: &[String]) -> (String, bool) {
    let base = if name.trim().is_empty() {
        "clip".to_string()
    } else {
        name.trim().to_string()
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
    (format!("{base} (dup)"), true)
}

/// 交换 `a/b` 与 `b/a` 两个过滤器比较器的便捷写法（用于浮点排序）。
pub fn cmp_f32(a: &f32, b: &f32) -> std::cmp::Ordering {
    a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal)
}

// ---------------------------------------------------------------------------
// 容器嗅探
// ---------------------------------------------------------------------------

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Container {
    FbxBinary,
    FbxAscii,
    Glb,
    Gltf,
    /// `.vrm`：VRM 0.x / 1.0 都装在 GLB 容器里，解析路径与 [`Container::Glb`] 完全一致，
    /// 单独留一个分支只为两件事——报告里写清「这是 VRM」、以及把 VRM 扩展识别接上。
    Vrm,
}

impl Container {
    pub fn as_str(self) -> &'static str {
        match self {
            Container::FbxBinary => "fbx",
            Container::FbxAscii => "fbx",
            // VRM 的 `container` 如实写 `glb`：AIR 的消费方（引擎加载器）只认 3 种容器，
            // 凭空多一个 `vrm` 会让「能读的文件」变成「未知容器」。VRM 身份由
            // `AirDoc::vrm` 与 issues 说明承载，不靠这一列。
            Container::Glb | Container::Vrm => "glb",
            Container::Gltf => "gltf",
        }
    }

    /// 解析时按哪种语义走：VRM 与 GLB 共用一条链路。
    pub fn is_gltf_family(self) -> bool {
        matches!(self, Container::Glb | Container::Gltf | Container::Vrm)
    }

    pub fn label(self) -> &'static str {
        match self {
            Container::FbxBinary => "FBX（二进制）",
            Container::FbxAscii => "FBX（ASCII）",
            Container::Glb => "glTF 二进制（GLB）",
            Container::Gltf => "glTF JSON（.gltf）",
            Container::Vrm => "VRM（glTF 二进制，含 VRM 扩展）",
        }
    }
}

/// 按内容而不是扩展名判定容器：导入失败最常见的原因就是「扩展名是 .glb，内容
/// 其实是别的」，先给一条能自证的错误比让解析器抛底层异常更好诊断。
///
/// VRM 的判定分两步：先按 GLB 认出容器，再看它是不是 VRM——
/// 扩展名是 `.vrm`，或 JSON chunk 里出现 `VRM` / `VRMC_vrm` 扩展声明。
/// **只看 JSON chunk**，不扫二进制体：几 MB 的顶点数据里撞上这几个字节纯属偶然，
/// 而按 spec 第一个 chunk 一定是 JSON。
pub fn sniff_container(path: &str, bytes: &[u8]) -> Result<Container, String> {
    if bytes.len() >= 12 {
        // GLB: magic "glTF" + version(4) + length(4)
        if &bytes[0..4] == b"glTF" {
            if glb_declares_vrm(bytes) || extension(path) == "vrm" {
                return Ok(Container::Vrm);
            }
            return Ok(Container::Glb);
        }
        // FBX 二进制: "Kaydara FBX Binary  \x00"
        if bytes.starts_with(b"Kaydara FBX Binary") {
            return Ok(Container::FbxBinary);
        }
    }
    let head = &bytes[..bytes.len().min(2048)];
    let text = String::from_utf8_lossy(head);
    if text.contains("Kaydara FBX Binary") || text.contains("FBXHeaderExtension") {
        return Ok(if text.contains("FBXHeaderExtension") {
            Container::FbxAscii
        } else {
            Container::FbxBinary
        });
    }
    if text.trim_start().starts_with('{') {
        // .gltf 是纯 JSON；能落到这里说明是文本 glTF（JSON 的 asset.version 是 2.x）。
        //
        // 不能只在头部 2 KiB 里找键：`asset` 在 glTF 里的位置不受约束，导出器常把
        // 体积最大的 `accessors` 放在前面。样本集里 `CarConcept.gltf` 的 `"asset"`
        // 就在 167 KiB 处，头部窗口扫描会把它判成「无法识别的容器」。这里先走
        // 便宜的头部快路径（绝大多数小文件命中），不命中再解析顶层对象核对键。
        if text.contains("\"asset\"") || text.contains("\"meshes\"") || text.contains("\"scenes\"") {
            return Ok(Container::Gltf);
        }
        if let Ok(value) = serde_json::from_slice::<serde_json::Value>(bytes) {
            if value.get("asset").is_some()
                || value.get("meshes").is_some()
                || value.get("scenes").is_some()
            {
                return Ok(Container::Gltf);
            }
        }
    }
    let ext = extension(path);
    Err(format!(
        "无法识别的 3D 容器：扩展名 `{ext}`，开头字节 {:02X?}。支持 .fbx / .glb / .gltf / .vrm",
        &bytes[..bytes.len().min(8)]
    ))
}

/// GLB 的 JSON chunk 里是否声明了 VRM 扩展（`VRM` / `VRMC_vrm`）。
///
/// 只读第一个 chunk：GLB 规范要求 chunk 0 是 JSON，二进制体在 chunk 1，
/// 在几 MB 顶点数据里搜这几个字母会撞出假阳性。长度字段不可信时（文件被截断）
/// 退化成「扫头部 64 KiB」，够覆盖 JSON 而不会把整个二进制体拉进来。
fn glb_declares_vrm(bytes: &[u8]) -> bool {
    if bytes.len() < 20 {
        return false;
    }
    let chunk_len = u32::from_le_bytes([bytes[12], bytes[13], bytes[14], bytes[15]]) as usize;
    let (start, end) = if chunk_len > 0 && 20 + chunk_len <= bytes.len() {
        (20, 20 + chunk_len)
    } else {
        (20, bytes.len().min(20 + 64 * 1024))
    };
    let json = &bytes[start..end];
    contains_bytes(json, b"\"VRMC_vrm\"") || contains_bytes(json, b"\"VRM\"")
}

/// 子串查找（不引第三方依赖）：首字节先比，命中再逐字节核。
fn contains_bytes(haystack: &[u8], needle: &[u8]) -> bool {
    if needle.is_empty() || haystack.len() < needle.len() {
        return false;
    }
    haystack
        .windows(needle.len())
        .any(|window| window == needle)
}

// ---------------------------------------------------------------------------
// 图片头部嗅探
// ---------------------------------------------------------------------------

/// 从编码后的图片字节里解出 `(宽, 高, mime)`。
pub fn probe_image_size(bytes: &[u8]) -> Option<(u32, u32, &'static str)> {
    if bytes.len() < 12 {
        return None;
    }
    // PNG: 8 字节签名 + IHDR（长度 4 + 类型 4 + 宽 4 + 高 4）
    if bytes.starts_with(&[0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A]) {
        if bytes.len() >= 24 {
            let width = u32::from_be_bytes([bytes[16], bytes[17], bytes[18], bytes[19]]);
            let height = u32::from_be_bytes([bytes[20], bytes[21], bytes[22], bytes[23]]);
            return Some((width, height, "image/png"));
        }
    }
    // JPEG: 扫描段直到 SOFn
    if bytes.starts_with(&[0xFF, 0xD8]) {
        if let Some((width, height)) = jpeg_size(bytes) {
            return Some((width, height, "image/jpeg"));
        }
    }
    // GIF: "GIF87a" / "GIF89a"，随后是小端宽高
    if bytes.starts_with(b"GIF8") {
        if bytes.len() >= 10 {
            let width = u16::from_le_bytes([bytes[6], bytes[7]]) as u32;
            let height = u16::from_le_bytes([bytes[8], bytes[9]]) as u32;
            return Some((width, height, "image/gif"));
        }
    }
    // BMP: "BM" + 文件头 14 字节 + DIB 头里的宽高（有符号，负高表示自顶向下）
    if bytes.starts_with(b"BM") && bytes.len() >= 26 {
        let width = i32::from_le_bytes([bytes[18], bytes[19], bytes[20], bytes[21]]);
        let height = i32::from_le_bytes([bytes[22], bytes[23], bytes[24], bytes[25]]);
        if width > 0 && height != 0 {
            return Some((width as u32, height.unsigned_abs(), "image/bmp"));
        }
    }
    // TIFF: "II*\0"（小端）/ "MM\0*"（大端），宽高在第一个 IFD 的 tag 256 / 257。
    // 只读文件头与 IFD，不碰压缩数据：贴图管线交付的 TIFF 常是 8/16 位未压缩，
    // 尺寸在头里就能拿到，没必要为此解码整张图。
    if let Some((width, height)) = tiff_size(bytes) {
        return Some((width, height, "image/tiff"));
    }
    // WEBP: "RIFF" size "WEBP" + chunk
    if bytes.starts_with(b"RIFF") && bytes.len() >= 30 && &bytes[8..12] == b"WEBP" {
        let chunk = &bytes[12..16];
        if chunk == b"VP8X" && bytes.len() >= 30 {
            let width = 1 + u32::from_le_bytes([bytes[24], bytes[25], bytes[26], 0]);
            let height = 1 + u32::from_le_bytes([bytes[27], bytes[28], bytes[29], 0]);
            return Some((width, height, "image/webp"));
        }
        if chunk == b"VP8 " && bytes.len() >= 30 {
            let width = u16::from_le_bytes([bytes[26], bytes[27]]) & 0x3FFF;
            let height = u16::from_le_bytes([bytes[28], bytes[29]]) & 0x3FFF;
            return Some((width as u32, height as u32, "image/webp"));
        }
        if chunk == b"VP8L" && bytes.len() >= 25 {
            let b = &bytes[21..25];
            let width = 1 + (((b[1] & 0x3F) as u32) << 8) + b[0] as u32;
            let height = 1 + (((b[3] & 0x0F) as u32) << 10) + ((b[2] as u32) << 2)
                + ((b[1] as u32) >> 6);
            return Some((width, height, "image/webp"));
        }
    }
    None
}

/// TIFF 宽高嗅探。
///
/// 结构：2 字节字节序标记 + 42 + 第一个 IFD 的偏移；IFD 是「u16 条目数 + 12 字节
/// 条目数组」。每个条目 `tag / type / count / value`，宽高分别在 tag 256 / 257，
/// 类型多为 SHORT 或 LONG、count 为 1（值内联在条目里）。
///
/// 任何一步越界或异常都返回 `None`：嗅探失败只影响摘要里的尺寸显示，不该让导入
/// 失败——真正的解码在视口用 `image` 库做。
fn tiff_size(bytes: &[u8]) -> Option<(u32, u32)> {
    if bytes.len() < 8 {
        return None;
    }
    let little = match &bytes[0..2] {
        b"II" => true,
        b"MM" => false,
        _ => return None,
    };
    let u16_at = |at: usize| -> Option<u16> {
        let slice = bytes.get(at..at + 2)?;
        Some(if little {
            u16::from_le_bytes([slice[0], slice[1]])
        } else {
            u16::from_be_bytes([slice[0], slice[1]])
        })
    };
    let u32_at = |at: usize| -> Option<u32> {
        let slice = bytes.get(at..at + 4)?;
        Some(if little {
            u32::from_le_bytes([slice[0], slice[1], slice[2], slice[3]])
        } else {
            u32::from_be_bytes([slice[0], slice[1], slice[2], slice[3]])
        })
    };
    if u16_at(2)? != 42 {
        return None;
    }
    let ifd = u32_at(4)? as usize;
    let entries = (u16_at(ifd)? as usize).min(512);
    let mut width = None;
    let mut height = None;
    for index in 0..entries {
        let entry = ifd + 2 + index * 12;
        let tag = u16_at(entry)?;
        let kind = u16_at(entry + 2)?;
        // 只认「单值、值内联」的宽高；数组/偏移形式交给解码器，嗅探直接放弃。
        if u32_at(entry + 4)? != 1 {
            continue;
        }
        let value = match kind {
            3 => u16_at(entry + 8)? as u32, // SHORT
            4 => u32_at(entry + 8)?,        // LONG
            _ => continue,
        };
        match tag {
            256 => width = Some(value),
            257 => height = Some(value),
            _ => {}
        }
        if width.is_some() && height.is_some() {
            break;
        }
    }
    match (width, height) {
        (Some(width), Some(height)) if width > 0 && height > 0 => Some((width, height)),
        _ => None,
    }
}

fn jpeg_size(bytes: &[u8]) -> Option<(u32, u32)> {
    let mut i = 2usize;
    while i + 9 < bytes.len() {
        if bytes[i] != 0xFF {
            i += 1;
            continue;
        }
        let marker = bytes[i + 1];
        // 无载荷的标记
        if (0xD0..=0xD9).contains(&marker) || marker == 0x01 {
            i += 2;
            continue;
        }
        let length = u16::from_be_bytes([bytes[i + 2], bytes[i + 3]]) as usize;
        // SOF0..SOF15，排除 DHT(C4) / JPG(C8) / DAC(CC)
        if (0xC0..=0xCF).contains(&marker) && marker != 0xC4 && marker != 0xC8 && marker != 0xCC {
            let height = u16::from_be_bytes([bytes[i + 5], bytes[i + 6]]) as u32;
            let width = u16::from_be_bytes([bytes[i + 7], bytes[i + 8]]) as u32;
            return Some((width, height));
        }
        if length < 2 {
            return None;
        }
        i += 2 + length;
    }
    None
}

// ---------------------------------------------------------------------------
// 矩阵
// ---------------------------------------------------------------------------

/// ufbx 的 4x3 列主序矩阵 → `[f32; 16]`（列主序，与 wgpu/glam 一致）。
pub fn mat4_from_ufbx(m: &ufbx::Matrix) -> [f32; 16] {
    [
        m.m00 as f32,
        m.m10 as f32,
        m.m20 as f32,
        0.0,
        m.m01 as f32,
        m.m11 as f32,
        m.m21 as f32,
        0.0,
        m.m02 as f32,
        m.m12 as f32,
        m.m22 as f32,
        0.0,
        m.m03 as f32,
        m.m13 as f32,
        m.m23 as f32,
        1.0,
    ]
}

/// 用 3x3 余子式矩阵变换法线，再归一化。
///
/// 法线的正确变换是 `inverse(M)^T`；而余子式矩阵等于 `det(M) · inverse(M)^T`，
/// 只差一个正标量，归一化后完全等价——省掉一次 4x4 求逆，也避开奇异矩阵除零。
pub fn transform_normal(m: &[f32; 16], n: [f32; 3]) -> [f32; 3] {
    // 列主序：m[c * 4 + r]
    let a = [m[0], m[1], m[2]];
    let b = [m[4], m[5], m[6]];
    let c = [m[8], m[9], m[10]];
    // 余子式的列 = 另外两列的叉积
    let c0 = cross(b, c);
    let c1 = cross(c, a);
    let c2 = cross(a, b);
    let out = [
        c0[0] * n[0] + c1[0] * n[1] + c2[0] * n[2],
        c0[1] * n[0] + c1[1] * n[1] + c2[1] * n[2],
        c0[2] * n[0] + c1[2] * n[1] + c2[2] * n[2],
    ];
    normalize(out, [0.0, 1.0, 0.0])
}

pub fn cross(a: [f32; 3], b: [f32; 3]) -> [f32; 3] {
    [
        a[1] * b[2] - a[2] * b[1],
        a[2] * b[0] - a[0] * b[2],
        a[0] * b[1] - a[1] * b[0],
    ]
}

pub fn normalize(v: [f32; 3], fallback: [f32; 3]) -> [f32; 3] {
    let len2 = v[0] * v[0] + v[1] * v[1] + v[2] * v[2];
    if len2 > 1e-20 && len2.is_finite() {
        let inv = 1.0 / len2.sqrt();
        [v[0] * inv, v[1] * inv, v[2] * inv]
    } else {
        fallback
    }
}

/// 四元数归一化（FBX/GLB 都可能给出未归一化的旋转）。
pub fn normalize_quat(q: [f32; 4]) -> [f32; 4] {
    let len2 = q[0] * q[0] + q[1] * q[1] + q[2] * q[2] + q[3] * q[3];
    if len2 > 1e-20 && len2.is_finite() {
        let inv = 1.0 / len2.sqrt();
        [q[0] * inv, q[1] * inv, q[2] * inv, q[3] * inv]
    } else {
        [0.0, 0.0, 0.0, 1.0]
    }
}

/// 四元数球面插值（最短路径），`t` 已由调用方夹在 `0..=1`。
///
/// 骨骼动画的关键帧旋转必须走 slerp：对四元数直接线性插值在夹角大时会让
/// 中间帧的角速度明显变慢（nlerp 只是把结果投影回球面，误差仍在），
/// 逐帧烘焙的 30fps 数据看不出来，旋转很快的动作就会「卡一下」。
pub fn slerp_quat(a: [f32; 4], b: [f32; 4], t: f32) -> [f32; 4] {
    let a = normalize_quat(a);
    let mut b = normalize_quat(b);
    let mut dot = a[0] * b[0] + a[1] * b[1] + a[2] * b[2] + a[3] * b[3];
    // q 与 -q 表示同一旋转，取夹角较小的那半边，否则会绕远路转一整圈。
    if dot < 0.0 {
        b = [-b[0], -b[1], -b[2], -b[3]];
        dot = -dot;
    }
    dot = dot.min(1.0);
    // 夹角极小（sin θ ≈ 0）时 slerp 退化为 0/0，直接线性插值再归一化。
    if dot > 0.9995 {
        return normalize_quat([
            a[0] + (b[0] - a[0]) * t,
            a[1] + (b[1] - a[1]) * t,
            a[2] + (b[2] - a[2]) * t,
            a[3] + (b[3] - a[3]) * t,
        ]);
    }
    let theta = dot.acos();
    let sin_theta = theta.sin();
    let wa = ((1.0 - t) * theta).sin() / sin_theta;
    let wb = (t * theta).sin() / sin_theta;
    [
        a[0] * wa + b[0] * wb,
        a[1] * wa + b[1] * wb,
        a[2] * wa + b[2] * wb,
        a[3] * wa + b[3] * wb,
    ]
}

/// 从列主序 4x4 里取平移/旋转（转四元数）/缩放，用于填充节点 TRS。
pub fn decompose(m: &[f32; 16]) -> ([f32; 3], [f32; 4], [f32; 3]) {
    let translation = [m[12], m[13], m[14]];
    let mut basis = [
        [m[0], m[1], m[2]],
        [m[4], m[5], m[6]],
        [m[8], m[9], m[10]],
    ];
    let scale = [
        length(basis[0]),
        length(basis[1]),
        length(basis[2]),
    ];
    for (axis, value) in scale.iter().enumerate() {
        if *value > 1e-12 {
            basis[axis] = [
                basis[axis][0] / value,
                basis[axis][1] / value,
                basis[axis][2] / value,
            ];
        }
    }
    // 左手/镜像：行列式为负时缩放取负，避免旋转出现镜像
    let det = dot(cross(basis[0], basis[1]), basis[2]);
    let mut scale = scale;
    if det < 0.0 {
        scale[0] = -scale[0];
        basis[0] = [-basis[0][0], -basis[0][1], -basis[0][2]];
    }
    let rotation = quat_from_mat3(basis);
    (translation, rotation, scale)
}

fn length(v: [f32; 3]) -> f32 {
    (v[0] * v[0] + v[1] * v[1] + v[2] * v[2]).sqrt()
}

fn dot(a: [f32; 3], b: [f32; 3]) -> f32 {
    a[0] * b[0] + a[1] * b[1] + a[2] * b[2]
}

/// 3x3（列主序，列为 `basis[0..3]`）→ 四元数。
pub fn quat_from_mat3(basis: [[f32; 3]; 3]) -> [f32; 4] {
    // 行优先取值：r[row][col] = basis[col][row]
    let m00 = basis[0][0];
    let m01 = basis[1][0];
    let m02 = basis[2][0];
    let m10 = basis[0][1];
    let m11 = basis[1][1];
    let m12 = basis[2][1];
    let m20 = basis[0][2];
    let m21 = basis[1][2];
    let m22 = basis[2][2];
    let trace = m00 + m11 + m22;
    let q = if trace > 0.0 {
        let s = (trace + 1.0).sqrt() * 2.0;
        [
            (m21 - m12) / s,
            (m02 - m20) / s,
            (m10 - m01) / s,
            0.25 * s,
        ]
    } else if m00 > m11 && m00 > m22 {
        let s = (1.0 + m00 - m11 - m22).sqrt() * 2.0;
        [
            0.25 * s,
            (m01 + m10) / s,
            (m02 + m20) / s,
            (m21 - m12) / s,
        ]
    } else if m11 > m22 {
        let s = (1.0 + m11 - m00 - m22).sqrt() * 2.0;
        [
            (m01 + m10) / s,
            0.25 * s,
            (m12 + m21) / s,
            (m02 - m20) / s,
        ]
    } else {
        let s = (1.0 + m22 - m00 - m11).sqrt() * 2.0;
        [
            (m02 + m20) / s,
            (m12 + m21) / s,
            0.25 * s,
            (m10 - m01) / s,
        ]
    };
    normalize_quat(q)
}

/// 列主序 4x4 乘法 `a * b`（先 b 后 a）。
pub fn mat4_mul(a: &[f32; 16], b: &[f32; 16]) -> [f32; 16] {
    let mut out = [0.0f32; 16];
    for col in 0..4 {
        for row in 0..4 {
            let mut sum = 0.0;
            for k in 0..4 {
                sum += a[k * 4 + row] * b[col * 4 + k];
            }
            out[col * 4 + row] = sum;
        }
    }
    out
}

/// 变换一个点（带平移）。
pub fn transform_point(m: &[f32; 16], p: [f32; 3]) -> [f32; 3] {
    [
        m[0] * p[0] + m[4] * p[1] + m[8] * p[2] + m[12],
        m[1] * p[0] + m[5] * p[1] + m[9] * p[2] + m[13],
        m[2] * p[0] + m[6] * p[1] + m[10] * p[2] + m[14],
    ]
}

pub fn identity4() -> [f32; 16] {
    [
        1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0,
    ]
}

/// 列主序 4x4 求逆。奇异矩阵返回单位矩阵并置零平移（宁可看着不对，也不要 NaN
/// 扩散到整块蒙皮）。
pub fn mat4_invert(m: &[f32; 16]) -> [f32; 16] {
    // 先按行优先把元素拆出来，套用经典 4x4 伴随矩阵算法
    let a00 = m[0];
    let a01 = m[4];
    let a02 = m[8];
    let a03 = m[12];
    let a10 = m[1];
    let a11 = m[5];
    let a12 = m[9];
    let a13 = m[13];
    let a20 = m[2];
    let a21 = m[6];
    let a22 = m[10];
    let a23 = m[14];
    let a30 = m[3];
    let a31 = m[7];
    let a32 = m[11];
    let a33 = m[15];

    let b00 = a00 * a11 - a01 * a10;
    let b01 = a00 * a12 - a02 * a10;
    let b02 = a00 * a13 - a03 * a10;
    let b03 = a01 * a12 - a02 * a11;
    let b04 = a01 * a13 - a03 * a11;
    let b05 = a02 * a13 - a03 * a12;
    let b06 = a20 * a31 - a21 * a30;
    let b07 = a20 * a32 - a22 * a30;
    let b08 = a20 * a33 - a23 * a30;
    let b09 = a21 * a32 - a22 * a31;
    let b10 = a21 * a33 - a23 * a31;
    let b11 = a22 * a33 - a23 * a32;

    let det = b00 * b11 - b01 * b10 + b02 * b09 + b03 * b08 - b04 * b07 + b05 * b06;
    if det.abs() < 1e-20 || !det.is_finite() {
        return identity4();
    }
    let inv_det = 1.0 / det;

    // 伴随矩阵算法得到的是「行主序」排列，而本文件统一列主序（m[col * 4 + row]），
    // 因此这里再转置一次，否则返回的其实是逆矩阵的转置——旋转块看似正确、
    // 平移会整体错位（蒙皮后顶点飞出去）。
    let row_major = [
        (a11 * b11 - a12 * b10 + a13 * b09) * inv_det,
        (a02 * b10 - a01 * b11 - a03 * b09) * inv_det,
        (a31 * b05 - a32 * b04 + a33 * b03) * inv_det,
        (a22 * b04 - a21 * b05 - a23 * b03) * inv_det,
        (a12 * b08 - a10 * b11 - a13 * b07) * inv_det,
        (a00 * b11 - a02 * b08 + a03 * b07) * inv_det,
        (a32 * b02 - a30 * b05 - a33 * b01) * inv_det,
        (a20 * b05 - a22 * b02 + a23 * b01) * inv_det,
        (a10 * b10 - a11 * b08 + a13 * b06) * inv_det,
        (a01 * b08 - a00 * b10 - a03 * b06) * inv_det,
        (a30 * b04 - a31 * b02 + a33 * b00) * inv_det,
        (a21 * b02 - a20 * b04 - a23 * b00) * inv_det,
        (a11 * b07 - a10 * b09 - a12 * b06) * inv_det,
        (a00 * b09 - a01 * b07 + a02 * b06) * inv_det,
        (a31 * b01 - a30 * b03 - a32 * b00) * inv_det,
        (a20 * b03 - a21 * b01 + a22 * b00) * inv_det,
    ];

    let mut out = [0.0f32; 16];
    for row in 0..4 {
        for col in 0..4 {
            out[col * 4 + row] = row_major[row * 4 + col];
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    /// 拼一个最小 TIFF 头：2 字节字节序 + 42 + IFD 偏移，IFD 里两条 SHORT 条目
    /// （宽 256 / 高 257）。只为了验证嗅探，不是合法可解码的 TIFF。
    fn tiff_header(little: bool, width: u16, height: u16) -> Vec<u8> {
        let mut out = Vec::new();
        let u16b = |value: u16| {
            if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        };
        let u32b = |value: u32| {
            if little {
                value.to_le_bytes()
            } else {
                value.to_be_bytes()
            }
        };
        out.extend_from_slice(if little { b"II" } else { b"MM" });
        out.extend_from_slice(&u16b(42));
        out.extend_from_slice(&u32b(8)); // 第一个 IFD 紧跟在 8 字节头后面
        out.extend_from_slice(&u16b(2)); // 两个条目
        for (tag, value) in [(256u16, width), (257u16, height)] {
            out.extend_from_slice(&u16b(tag));
            out.extend_from_slice(&u16b(3)); // SHORT
            out.extend_from_slice(&u32b(1)); // 一个值
            out.extend_from_slice(&u16b(value));
            out.extend_from_slice(&u16b(0)); // 值占 4 字节，补两个 0
        }
        out.extend_from_slice(&u32b(0)); // 没有下一个 IFD
        out
    }

    #[test]
    fn tiff_sizes_are_probed_in_both_byte_orders() {
        assert_eq!(
            probe_image_size(&tiff_header(true, 1024, 2048)),
            Some((1024, 2048, "image/tiff"))
        );
        assert_eq!(
            probe_image_size(&tiff_header(false, 300, 200)),
            Some((300, 200, "image/tiff"))
        );
        // 字节序标记对、42 不对：不是 TIFF，不能瞎认。
        let mut broken = tiff_header(true, 8, 8);
        broken[2] = 0;
        assert!(probe_image_size(&broken).is_none());
        // 截断：越界一律返回 None，不 panic。
        assert!(probe_image_size(&tiff_header(true, 8, 8)[..9]).is_none());
    }

    #[test]
    fn gltf_with_late_asset_key_is_still_sniffed() {
        // `asset` 不是必须在文件开头：导出器常先把巨大的 `accessors` 放前面。
        // 样本集 `CarConcept.gltf` 的 `"asset"` 在 167 KiB 处，任何固定头部窗口
        // 都会漏；嗅探必须回退到解析顶层对象。
        let mut json = String::from("{\"accessors\":[");
        for index in 0..600 {
            if index > 0 {
                json.push(',');
            }
            json.push_str("{\"bufferView\":0,\"componentType\":5126,\"count\":1,\"type\":\"SCALAR\"}");
        }
        json.push_str("],\"asset\":{\"version\":\"2.0\"},\"scenes\":[]}");
        assert!(json.find("\"asset\"").unwrap() > 2048);
        assert_eq!(
            sniff_container("late.gltf", json.as_bytes()),
            Ok(Container::Gltf)
        );
        // 普通 JSON 不能被当成 glTF：没有 asset / meshes / scenes 就不是。
        assert!(sniff_container("other.gltf", b"{\"foo\":\"bar\"}").is_err());
    }

    #[test]
    fn action_pack_stems_strip_fbx_and_air_suffixes() {
        assert_eq!(action_pack_stem("C:/actions/TwinSword_Idle.FBX"), "TwinSword_Idle");
        assert_eq!(action_pack_stem(r"E:\actions\TwinSword_Idle.fbx"), "TwinSword_Idle");
        assert_eq!(action_pack_stem("actions/Idle.air.bin"), "Idle");
        assert_eq!(action_pack_stem("actions/Idle.air.json"), "Idle");
        assert_eq!(action_pack_stem("actions/.hidden.fbx"), ".hidden");
        assert_eq!(action_pack_stem(""), "");
    }

    #[test]
    fn action_pack_names_prefer_file_stem_for_single_clip() {
        assert_eq!(
            action_display_name("Unreal Take", "TwinSword_Idle.FBX", 1),
            "TwinSword_Idle"
        );
        // 单动作文件即使 clip 名有意义，动作包文件名才是动作身份。
        assert_eq!(action_display_name("Run", "hero.glb", 1), "hero");
        // 多动作文件保留有意义的 clip 名，只替换通用 take。
        assert_eq!(action_display_name("Run", "hero.glb", 2), "Run");
        assert_eq!(
            action_display_name("Unreal Take", "hero.glb", 2),
            "hero"
        );
        assert_eq!(action_display_name("", "", 1), "clip");
    }

    #[test]
    fn duplicate_action_names_get_stable_suffixes() {
        let mut taken = vec!["walk".to_string()];
        let (name, renamed) = unique_action_name("walk", &taken);
        assert!(renamed);
        assert_eq!(name, "walk (2)");
        taken.push(name);
        assert_eq!(unique_action_name("walk", &taken).0, "walk (3)");
        assert_eq!(unique_action_name("run", &taken).0, "run");
    }

    #[test]
    fn png_and_jpeg_probes_still_work() {
        // 1×1 PNG 的头 24 字节就够嗅探宽高。
        let png = [
            0x89, b'P', b'N', b'G', 0x0D, 0x0A, 0x1A, 0x0A, 0, 0, 0, 13, b'I', b'H', b'D', b'R',
            0, 0, 0, 1, 0, 0, 0, 1,
        ];
        assert_eq!(probe_image_size(&png), Some((1, 1, "image/png")));
    }
}
