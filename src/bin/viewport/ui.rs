//! 视口里的可点击 UI：布局、命中测试、以及「GDI 画到位图再当纹理贴回去」。
//!
//! 为什么不用原生控件（`CreateWindowEx` 建按钮 / `TrackMouseEvent`）：视口是
//! DX12 flip model 的交换链，任何 Win32 子窗口都会被 swapchain 覆盖——这是本任务
//! 一开始就排除的方案。所以按钮只能是**画的**：
//!
//! 1. [`Layout::compute`] 用真实字体度量算出每个控件在物理像素里的矩形；
//! 2. [`render`] 用 GDI 把背景、文字、hover / 按下态画进一张 32 位 DIB；
//! 3. 位图拷成 RGBA（不在任何控件矩形内的像素 alpha=0）交给 `gfx` 当纹理整屏合成；
//! 4. 鼠标事件用**同一份** [`Layout`] 做 CPU 矩形命中测试。
//!
//! 所以「点哪儿」和「亮哪儿」天生一致：两者读的是同一个矩形表。中文文字走 GDI
//! 的 `DrawTextW`，字体用微软雅黑，不依赖任何字形烘焙。

use std::ffi::c_void;

// ---------------------------------------------------------------------------
// 几何与命中
// ---------------------------------------------------------------------------

/// 一块屏幕矩形（物理像素，原点左上）。
#[derive(Debug, Clone, Copy, Default, PartialEq)]
pub struct Rect {
    pub x: f32,
    pub y: f32,
    pub w: f32,
    pub h: f32,
}

impl Rect {
    pub fn new(x: f32, y: f32, w: f32, h: f32) -> Self {
        Self { x, y, w, h }
    }

    pub fn contains(&self, px: f32, py: f32) -> bool {
        px >= self.x && px <= self.x + self.w && py >= self.y && py <= self.y + self.h
    }
}

/// 工具条上的按键。顺序即绘制顺序（从左到右）。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum ButtonId {
    Import,
    Play,
    Loop,
    PrevAnim,
    NextAnim,
    /// 骨骼线框开关（默认关，按下后画骨架）。
    Bones,
    Panel,
    /// 贴图绑定面板（白模上色）。
    Textures,
    /// 把其它动作文件并进当前骨骼网格体。
    MergeActions,
    /// 烘焙头发次级运动与碰撞（当前文档的所有动作）。
    Hair,
    ExportAir,
    ExportLoader,
    /// 离线 CPU 路径追踪渲染（PNG / EXR）。
    OfflineRender,
    /// 可开关、可调位置的主光源设置。
    Light,
}

impl ButtonId {
    pub const ALL: [ButtonId; 14] = [
        ButtonId::Import,
        ButtonId::Play,
        ButtonId::Loop,
        ButtonId::PrevAnim,
        ButtonId::NextAnim,
        ButtonId::Bones,
        ButtonId::Panel,
        ButtonId::Textures,
        ButtonId::MergeActions,
        ButtonId::Hair,
        ButtonId::ExportAir,
        ButtonId::ExportLoader,
        ButtonId::OfflineRender,
        ButtonId::Light,
    ];
}

/// 贴图面板顶部的动作。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum TexOp {
    /// 按文件名把目录里的贴图匹配到材质上。
    Auto,
    /// 清掉全部绑定。
    ClearAll,
    /// 重命名选中行的部件（网格名）。
    RenamePart,
    /// 重命名选中行的材质。
    RenameMaterial,
    /// 预览里隐藏 / 显示当前网格。
    ToggleVisible,
    /// 预览里只显示当前网格（再点恢复）。
    IsolateMesh,
}

/// 一次命中测试的结果。
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Hit {
    Button(ButtonId),
    /// 工作区面板的第 `n` 条（绝对下标，含滚动偏移）。
    Row(usize),
    /// AIR 导出模式菜单的第 `n` 项（0=bin，1=json，2=两者）。
    PopupItem(usize),
    /// 贴图面板的第 `n` 行（选中该材质）。
    TexRow(usize),
    /// 贴图面板第 `n` 行的「选图」按钮。
    TexPick(usize),
    /// 贴图面板第 `n` 行的「清除」按钮。
    TexClear(usize),
    /// 贴图面板顶部动作。
    TexOp(TexOp),
    /// 贴图来源菜单的第 `n` 项：前 `n < 内置数` 项是资产自带贴图，最后一项是「从文件…」。
    PickItem(usize),
    /// 贴图面板顶部的网格选择：上一个 / 下一个。
    TexMeshPrev,
    TexMeshNext,
    /// 打开「网格编辑」菜单（隐藏 / 只看 / 改名 / 删除）。
    TexMeshEdit,
    /// 网格编辑菜单的第 `n` 项。
    MeshMenuItem(usize),
    /// 「合并动作」菜单的第 `n` 项（0=选文件，1=选目录）。
    MergeMenuItem(usize),
    /// 离线渲染设置：数值项 +/-。
    OfflineAdjust(OfflineField, i32),
    OfflineToggle(OfflineToggle),
    OfflineFormat,
    OfflineEnv,
    OfflineStart,
    OfflineCancel,
    /// 渲染结果预览的关闭按钮。
    PreviewClose,
    /// 光源设置：数值项 +/-、开关、恢复默认、关闭。
    LightAdjust(LightAxis, i32),
    LightToggle,
    LightReset,
    LightClose,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum LightAxis {
    X,
    Y,
    Z,
    Intensity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineField {
    Width,
    Height,
    Samples,
    Bounces,
    Density,
    Voxel,
    Threshold,
    EnvIntensity,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum OfflineToggle {
    Adaptive,
    Denoise,
}

/// 贴图面板里的一行：材质 + 两个按钮。绘制与命中测试共用同一份矩形。
#[derive(Debug, Clone, Copy)]
pub struct TexRowLayout {
    pub index: usize,
    pub rect: Rect,
    pub pick: Rect,
    pub clear: Rect,
}

/// 贴图面板的内容（部件名 + 当前贴图状态）。
#[derive(Debug, Clone, Copy)]
pub struct TexView<'a> {
    pub open: bool,
    pub selected: Option<usize>,
    pub scroll: usize,
    /// `(部件名, 贴图状态文本)`，下标与 `AirDoc::meshes` 对齐（只含当前选中的网格）。
    pub rows: &'a [(String, String)],
    /// 当前编辑的网格：名字 / 序号 / 总数，面板顶部显示「名称 (i/n)」。
    pub mesh_name: &'a str,
    pub mesh_index: usize,
    pub mesh_count: usize,
    /// 当前网格在预览里是否被隐藏 / 是否处于「只看此件」。
    pub mesh_hidden: bool,
    pub mesh_isolated: bool,
    /// 面板底部说明（绑定条数 / 自动保存位置）。空串表示不显示。
    pub footer: &'a str,
}

/// 面板里一屏能显示的内容。
#[derive(Debug, Clone, Copy)]
pub struct PanelView<'a> {
    pub open: bool,
    pub scanning: bool,
    pub truncated: bool,
    pub scroll: usize,
    /// 资产相对路径。
    pub labels: &'a [String],
}

/// 重命名输入框（模态）：只画框与光标，键盘输入由 GUI 事件循环喂进来。
#[derive(Debug, Clone, Copy)]
pub struct RenameView<'a> {
    pub title: &'a str,
    pub buffer: &'a str,
}

/// 贴图来源菜单：点「选图」后从资产自带贴图里挑，或落到「从文件…」。
#[derive(Debug, Clone, Copy)]
pub struct PickView<'a> {
    /// 菜单左上角（通常是「选图」按钮的下沿）。
    pub anchor: (f32, f32),
    pub labels: &'a [String],
}

#[derive(Debug, Clone, Copy)]
pub struct OfflineView<'a> {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub bounces: u32,
    pub density: f32,
    pub voxel: u32,
    pub threshold: f32,
    pub env_intensity: f32,
    pub adaptive: bool,
    pub denoise: bool,
    pub env: &'a str,
    pub format: &'a str,
    pub busy: bool,
}

#[derive(Debug, Clone, Copy)]
pub struct LightView {
    pub enabled: bool,
    pub position: [f32; 3],
    pub intensity: f32,
}

#[derive(Debug, Clone, Copy)]
pub struct PreviewView<'a> {
    pub pixels: &'a [u8],
    pub width: u32,
    pub height: u32,
    pub title: &'a str,
}

/// 布局输入：所有会改变控件尺寸或文字的状态都从这里进。
pub struct LayoutInput<'a> {
    pub width: u32,
    pub height: u32,
    pub scale: f32,
    pub playing: bool,
    pub looping: bool,
    /// 骨骼线框当前是否可见：按钮文字与高亮都读它。
    pub show_bones: bool,
    pub has_asset: bool,
    pub panel: PanelView<'a>,
    pub tex: TexView<'a>,
    pub popup: bool,
    pub status: &'a str,
    pub status_bad: bool,
    pub timeline_info: &'a str,
    /// 重命名输入框；`None` 表示没打开。
    pub rename: Option<RenameView<'a>>,
    /// 贴图来源菜单；`None` 表示没打开。
    pub pick: Option<PickView<'a>>,
    /// 网格编辑菜单；`None` 表示没打开。
    pub mesh_menu: Option<PickView<'a>>,
    /// 「合并动作」菜单；`None` 表示没打开。
    pub merge_menu: Option<PickView<'a>>,
    /// 离线渲染设置模态框；`None` 表示没打开。
    pub offline: Option<OfflineView<'a>>,
    /// 渲染结果预览；`None` 表示没打开。
    pub preview: Option<PreviewView<'a>>,
    /// 光源设置模态框；`None` 表示没打开。
    pub light: Option<LightView>,
    /// 视口左上角的一行提示（「正在编辑：xxx」）；空串不画。
    pub edit_hint: &'a str,
    pub hover: Option<Hit>,
    pub pressed: Option<Hit>,
}

/// 一屏控件的矩形表。**绘制与命中测试共用这一份**，两边不会错位。
#[derive(Debug, Clone)]
pub struct Layout {
    pub width: f32,
    pub height: f32,
    pub scale: f32,
    pub font_px: f32,
    pub small_px: f32,
    pub toolbar: Rect,
    pub buttons: Vec<(ButtonId, Rect, String)>,
    pub panel: Option<Rect>,
    pub panel_header: Option<Rect>,
    pub rows: Vec<(usize, Rect, String)>,
    pub visible_rows: usize,
    pub panel_footer: Option<String>,
    /// 贴图面板：整块矩形 / 标题栏 / 顶部动作 / 材质行 / 底部说明。
    pub tex_panel: Option<Rect>,
    pub tex_header: Option<Rect>,
    pub tex_title: String,
    pub tex_ops: Vec<(TexOp, Rect, String)>,
    /// 网格选择条：上一件 / 名字 / 下一件。
    pub tex_mesh_prev: Option<Rect>,
    pub tex_mesh_next: Option<Rect>,
    pub tex_mesh_edit: Option<Rect>,
    pub tex_mesh_label: Option<Rect>,
    pub tex_mesh_text: String,
    /// 网格编辑菜单：整块矩形 + 每项矩形。
    pub mesh_menu: Option<Rect>,
    pub mesh_menu_items: Vec<Rect>,
    /// 「合并动作」菜单：整块矩形 + 每项矩形。
    pub merge_menu: Option<Rect>,
    pub merge_menu_items: Vec<Rect>,
    /// 离线渲染设置：面板、数值行、开关、格式/环境、开始/取消。
    pub offline: Option<Rect>,
    pub offline_rows: Vec<(OfflineField, Rect, Rect, Rect, String)>,
    pub offline_adaptive: Option<Rect>,
    pub offline_denoise: Option<Rect>,
    pub offline_format: Option<Rect>,
    pub offline_env: Option<Rect>,
    pub offline_start: Option<Rect>,
    pub offline_cancel: Option<Rect>,
    /// 渲染预览：整块矩形 + 图像区 + 关闭按钮。
    pub preview: Option<Rect>,
    pub preview_image: Option<Rect>,
    pub preview_close: Option<Rect>,
    /// 光源设置：面板、数值行、开关、恢复默认/关闭。
    pub light: Option<Rect>,
    pub light_rows: Vec<(LightAxis, Rect, Rect, Rect, String)>,
    pub light_toggle: Option<Rect>,
    pub light_reset: Option<Rect>,
    pub light_close: Option<Rect>,
    pub tex_rows: Vec<TexRowLayout>,
    pub tex_visible_rows: usize,
    pub tex_footer: Option<String>,
    pub popup: Option<Rect>,
    pub popup_items: Vec<Rect>,
    /// 贴图来源菜单（点「选图」弹出）：整块矩形 + 每项矩形。
    pub pick_menu: Option<Rect>,
    pub pick_items: Vec<Rect>,
    pub status: Option<Rect>,
    pub hint: Option<Rect>,
    pub timeline_info: Rect,
    pub status_text: String,
    pub status_bad: bool,
    pub hover: Option<Hit>,
    pub pressed: Option<Hit>,
}

/// 估算一行文字的宽度（物理像素）。
///
/// 用估算而不是 `GetTextExtentPoint32W`：布局要在**没有 DC** 的场合（鼠标事件里）
/// 也能重算，而绘制与命中必须读到同一个值。系数按微软雅黑的平均字宽取——CJK 是
/// 全角 1.0em，数字/大写 0.62em，其余半个字身，误差在几个像素内，按钮留的内边距
/// 足以吸收。
pub fn text_width(text: &str, px: f32) -> f32 {
    let mut width = 0.0;
    for ch in text.chars() {
        let factor = if (ch as u32) >= 0x2e80 {
            1.0
        } else if ch == ' ' {
            0.34
        } else if ch.is_ascii_uppercase() || ch.is_ascii_digit() {
            0.62
        } else {
            0.52
        };
        width += factor * px;
    }
    width
}

/// 按钮文字随状态变：播放/暂停、循环开关、面板开合。
fn label_of(id: ButtonId, input: &LayoutInput) -> &'static str {
    match id {
        ButtonId::Import => "导入资产",
        ButtonId::Play => {
            if input.playing {
                "暂停"
            } else {
                "播放"
            }
        }
        ButtonId::Loop => {
            if input.looping {
                "循环：开"
            } else {
                "循环：关"
            }
        }
        ButtonId::PrevAnim => "上一动画",
        ButtonId::NextAnim => "下一动画",
        ButtonId::Bones => {
            // 文字直接说「现在是什么状态」，不用再去猜高亮色代表开还是关。
            if input.show_bones {
                "骨骼：开"
            } else {
                "骨骼：关"
            }
        }
        ButtonId::Panel => {
            if input.panel.open {
                "目录 ▲"
            } else {
                "目录 ▼"
            }
        }
        ButtonId::Textures => "贴图",
        ButtonId::MergeActions => "合并动作",
        ButtonId::Hair => "头发",
        ButtonId::ExportAir => "导出 AIR",
        ButtonId::ExportLoader => "导出 .rs",
        ButtonId::OfflineRender => "离线渲染",
        ButtonId::Light => "光源",
    }
}

impl Layout {
    /// 算一屏布局。
    pub fn compute(input: &LayoutInput) -> Layout {
        let scale = input.scale.max(0.5);
        let width = input.width as f32;
        let height = input.height as f32;
        let toolbar_h = 44.0 * scale;
        let toolbar = Rect::new(0.0, 0.0, width, toolbar_h);

        // 窗口窄到放不下时按比例缩字号与内边距，而不是让按钮跑到屏幕外。
        let mut k = 1.0_f32;
        let mut font_px = 14.0 * scale;
        let mut pad = 20.0 * scale;
        let mut gap = 6.0 * scale;
        for _ in 0..16 {
            font_px = 14.0 * scale * k;
            pad = 20.0 * scale * k;
            gap = 6.0 * scale * k;
            let mut total = gap;
            for id in ButtonId::ALL {
                total += text_width(label_of(id, input), font_px) + pad + gap;
            }
            if total <= width - 10.0 * scale {
                break;
            }
            k *= 0.9;
        }

        let btn_h = (toolbar_h - 10.0 * scale).max(18.0);
        let btn_y = (toolbar_h - btn_h) * 0.5;
        let mut buttons: Vec<(ButtonId, Rect, String)> = Vec::with_capacity(ButtonId::ALL.len());
        let mut x = gap;
        for id in ButtonId::ALL {
            let text = label_of(id, input).to_string();
            let w = text_width(&text, font_px) + pad;
            buttons.push((id, Rect::new(x, btn_y, w, btn_h), text));
            x += w + gap;
        }

        let small_px = (12.0 * scale).max(9.0);

        // ---- 工作区面板 ----
        let (panel, panel_header, rows, visible_rows, panel_footer) = if input.panel.open {
            let panel_w = (420.0 * scale).min(width * 0.92);
            let panel_h = ((height - toolbar_h) * 0.66).max(80.0);
            let panel_rect = Rect::new(0.0, toolbar_h, panel_w, panel_h);
            let header_h = 30.0 * scale;
            let header_rect = Rect::new(0.0, toolbar_h, panel_w, header_h);
            let row_h = 24.0 * scale;
            let body_top = toolbar_h + header_h;
            let body_h = (panel_h - header_h).max(0.0);
            let visible = ((body_h / row_h).floor() as usize).max(0);
            let total = input.panel.labels.len();
            let start = input.panel.scroll.min(total);
            let mut rows: Vec<(usize, Rect, String)> = Vec::new();
            for slot in 0..visible {
                let index = start + slot;
                if index >= total {
                    break;
                }
                rows.push((
                    index,
                    Rect::new(0.0, body_top + slot as f32 * row_h, panel_w, row_h),
                    input.panel.labels[index].clone(),
                ));
            }
            let footer = if input.panel.scanning {
                Some("扫描中…".to_string())
            } else if total == 0 {
                Some("没有找到 .glb / .gltf / .vrm / .fbx".to_string())
            } else {
                let last = (start + rows.len()).min(total);
                let mut text = format!("{}-{} / {total}", start + 1, last);
                if input.panel.truncated {
                    text.push_str("（已达上限）");
                }
                Some(text)
            };
            (
                Some(panel_rect),
                Some(header_rect),
                rows,
                visible,
                footer,
            )
        } else {
            (None, None, Vec::new(), 0, None)
        };

        // ---- 导出菜单 ----
        let (popup, popup_items) = if input.popup {
            let anchor = buttons
                .iter()
                .find(|(id, _, _)| *id == ButtonId::ExportAir)
                .map(|(_, rect, _)| *rect);
            match anchor {
                Some(anchor) => {
                    let item_h = 28.0 * scale;
                    let popup_w = (250.0 * scale).min(width - anchor.x - 2.0);
                    let top = anchor.y + anchor.h + 4.0 * scale;
                    let rect = Rect::new(anchor.x, top, popup_w, item_h * 3.0 + 4.0 * scale);
                    let mut items = Vec::with_capacity(3);
                    for i in 0..3 {
                        items.push(Rect::new(
                            rect.x + 2.0 * scale,
                            rect.y + 2.0 * scale + i as f32 * item_h,
                            popup_w - 4.0 * scale,
                            item_h,
                        ));
                    }
                    (Some(rect), items)
                }
                None => (None, Vec::new()),
            }
        } else {
            (None, Vec::new())
        };

        // ---- 贴图绑定面板 ----
        //
        // 放右侧而不是左侧：工作区目录面板在左边，两个面板同时开着时互不遮挡。
        // 窗口太窄时按 0.92 宽度收口，但右侧对齐，保证右下角的按钮始终可点。
        let tex_total = input.tex.rows.len();
        let (
            tex_panel,
            tex_header,
            tex_ops,
            (tex_mesh_prev, tex_mesh_next, tex_mesh_edit, tex_mesh_label, tex_mesh_text),
            tex_rows,
            tex_visible_rows,
            tex_footer,
            tex_title,
        ) = if input.tex.open {
                let tex_w = (380.0 * scale).min(width * 0.92);
                let tex_h = ((height - toolbar_h) * 0.62).max(96.0);
                let tex_x = (width - tex_w).max(0.0);
                let panel = Rect::new(tex_x, toolbar_h, tex_w, tex_h);
                let header_h = 30.0 * scale;
                let header = Rect::new(tex_x, toolbar_h, tex_w, header_h);

                let gap = 6.0 * scale;
                let ops_h = 96.0 * scale;
                let ops_y = toolbar_h + header_h;
                let btn_w = ((tex_w - gap * 3.0) / 2.0).max(24.0);
                let btn_h = ((ops_h - gap * 3.0) / 3.0).max(14.0);
                let row1 = ops_y + gap * 0.5;
                let row2 = row1 + btn_h + gap * 0.5;
                let row3 = row2 + btn_h + gap * 0.5;
                let left = tex_x + gap;
                let right = left + btn_w + gap;
                let ops = vec![
                    (
                        TexOp::Auto,
                        Rect::new(left, row1, btn_w, btn_h),
                        "自动匹配".to_string(),
                    ),
                    (
                        TexOp::ClearAll,
                        Rect::new(right, row1, btn_w, btn_h),
                        "全部清除".to_string(),
                    ),
                    (
                        TexOp::RenamePart,
                        Rect::new(left, row2, btn_w, btn_h),
                        "部件改名".to_string(),
                    ),
                    (
                        TexOp::RenameMaterial,
                        Rect::new(right, row2, btn_w, btn_h),
                        "材质改名".to_string(),
                    ),
                    (
                        TexOp::ToggleVisible,
                        Rect::new(left, row3, btn_w, btn_h),
                        if input.tex.mesh_hidden {
                            "显示此件".to_string()
                        } else {
                            "隐藏此件".to_string()
                        },
                    ),
                    (
                        TexOp::IsolateMesh,
                        Rect::new(right, row3, btn_w, btn_h),
                        if input.tex.mesh_isolated {
                            "恢复全显".to_string()
                        } else {
                            "只看此件".to_string()
                        },
                    ),
                ];

                // ---- 网格选择条：按 mesh 分组，一次只看/只编辑一个网格 ----
                let selector_h = 30.0 * scale;
                let sel_y = toolbar_h + header_h + ops_h;
                let nav_w = 30.0 * scale;
                let edit_w = 56.0 * scale;
                let mesh_prev = Rect::new(tex_x + gap, sel_y + gap * 0.5, nav_w, selector_h - gap);
                let mesh_next = Rect::new(
                    tex_x + tex_w - gap - nav_w,
                    sel_y + gap * 0.5,
                    nav_w,
                    selector_h - gap,
                );
                let mesh_edit = Rect::new(
                    mesh_next.x - gap - edit_w,
                    sel_y + gap * 0.5,
                    edit_w,
                    selector_h - gap,
                );
                let mesh_label = Rect::new(
                    mesh_prev.x + nav_w + gap * 0.5,
                    sel_y + gap * 0.5,
                    (mesh_edit.x - mesh_prev.x - nav_w - gap).max(20.0),
                    selector_h - gap,
                );
                let mesh_text = if input.tex.mesh_count == 0 {
                    "没有网格".to_string()
                } else {
                    format!(
                        "网格 {}（{}/{}）",
                        input.tex.mesh_name,
                        input.tex.mesh_index + 1,
                        input.tex.mesh_count
                    )
                };

                let body_top = sel_y + selector_h;
                let footer_h = 22.0 * scale;
                let row_h = 34.0 * scale;
                let body_h = (tex_h - header_h - ops_h - selector_h - footer_h).max(0.0);
                let visible = ((body_h / row_h).floor() as usize).max(0);
                let start = input.tex.scroll.min(tex_total);
                let pick_w = 50.0 * scale;
                let clear_w = 50.0 * scale;
                let mut tex_rows: Vec<TexRowLayout> = Vec::new();
                for slot in 0..visible {
                    let index = start + slot;
                    if index >= tex_total {
                        break;
                    }
                    let rect = Rect::new(tex_x, body_top + slot as f32 * row_h, tex_w, row_h);
                    let inner_h = (row_h - 8.0 * scale).max(14.0);
                    let btn_y = rect.y + (row_h - inner_h) * 0.5;
                    let clear = Rect::new(
                        rect.x + tex_w - gap - clear_w,
                        btn_y,
                        clear_w,
                        inner_h,
                    );
                    let pick = Rect::new(clear.x - gap - pick_w, btn_y, pick_w, inner_h);
                    tex_rows.push(TexRowLayout {
                        index,
                        rect,
                        pick,
                        clear,
                    });
                }
                // 行是「材质 × 槽位」，所以标题说「项」而不是「个材质」。
                let title = format!("贴图绑定 · {tex_total} 项");
                let footer = if input.tex.footer.is_empty() {
                    None
                } else {
                    Some(input.tex.footer.to_string())
                };
                (
                    Some(panel),
                    Some(header),
                    ops,
                    (
                        Some(mesh_prev),
                        Some(mesh_next),
                        Some(mesh_edit),
                        Some(mesh_label),
                        mesh_text,
                    ),
                    tex_rows,
                    visible,
                    footer,
                    title,
                )
            } else {
                (
                    None,
                    None,
                    Vec::new(),
                    (None, None, None, None, String::new()),
                    Vec::new(),
                    0,
                    None,
                    String::new(),
                )
            };

        // ---- 状态提示 / 空场景提示 / 时间轴说明 ----
        let status = if input.status.is_empty() {
            None
        } else {
            let w = (text_width(input.status, small_px) + 22.0 * scale).min(width - 20.0 * scale);
            Some(Rect::new(
                10.0 * scale,
                height - 96.0 * scale,
                w,
                22.0 * scale,
            ))
        };
        let hint = if input.has_asset {
            None
        } else {
            let text = "拖入模型，或按 O，或点左上角「导入资产」";
            let w = (text_width(text, font_px) + 28.0 * scale).min(width * 0.9);
            Some(Rect::new(
                (width - w) * 0.5,
                toolbar_h + 24.0 * scale,
                w,
                30.0 * scale,
            ))
        };
        let timeline_info = if input.timeline_info.is_empty() {
            Rect::default()
        } else {
            let w = (text_width(input.timeline_info, small_px) + 16.0 * scale)
                .min(width - 20.0 * scale);
            Rect::new(10.0 * scale, height - 68.0 * scale, w, 18.0 * scale)
        };

        // ---- 贴图来源菜单（「选图」下拉）----
        let item_h = 28.0 * scale;
        let (pick_menu, pick_items) = match input.pick {
            Some(pick) if !pick.labels.is_empty() => {
                let w = (300.0 * scale).min(width - 8.0 * scale);
                let h = item_h * pick.labels.len() as f32 + 4.0 * scale;
                let x = pick.anchor.0.min(width - w - 4.0 * scale).max(4.0 * scale);
                let mut y = pick.anchor.1;
                // 底部放不下就翻到鼠标上方：菜单不能跑出窗口，否则最后几项点不到。
                if y + h > height - 4.0 * scale {
                    y = (pick.anchor.1 - h - item_h).max(toolbar_h + 4.0 * scale);
                }
                let rect = Rect::new(x, y, w, h);
                let items = (0..pick.labels.len())
                    .map(|index| {
                        Rect::new(
                            rect.x + 2.0 * scale,
                            rect.y + 2.0 * scale + index as f32 * item_h,
                            w - 4.0 * scale,
                            item_h,
                        )
                    })
                    .collect();
                (Some(rect), items)
            }
            _ => (None, Vec::new()),
        };

        // ---- 网格编辑菜单（隐藏 / 只看 / 改名 / 删除）----
        let (mesh_menu, mesh_menu_items) = match input.mesh_menu {
            Some(view) if !view.labels.is_empty() => {
                let w = (220.0 * scale).min(width - 8.0 * scale);
                let h = item_h * view.labels.len() as f32 + 4.0 * scale;
                let x = view.anchor.0.min(width - w - 4.0 * scale).max(4.0 * scale);
                let mut y = view.anchor.1;
                if y + h > height - 4.0 * scale {
                    y = (view.anchor.1 - h - item_h).max(toolbar_h + 4.0 * scale);
                }
                let rect = Rect::new(x, y, w, h);
                let items = (0..view.labels.len())
                    .map(|index| {
                        Rect::new(
                            rect.x + 2.0 * scale,
                            rect.y + 2.0 * scale + index as f32 * item_h,
                            w - 4.0 * scale,
                            item_h,
                        )
                    })
                    .collect();
                (Some(rect), items)
            }
            _ => (None, Vec::new()),
        };

        // ---- 「合并动作」菜单（选文件 / 选目录）----
        let (merge_menu, merge_menu_items) = match input.merge_menu {
            Some(view) if !view.labels.is_empty() => {
                let w = (240.0 * scale).min(width - 8.0 * scale);
                let h = item_h * view.labels.len() as f32 + 4.0 * scale;
                let x = view.anchor.0.min(width - w - 4.0 * scale).max(4.0 * scale);
                let mut y = view.anchor.1;
                if y + h > height - 4.0 * scale {
                    y = (view.anchor.1 - h - item_h).max(toolbar_h + 4.0 * scale);
                }
                let rect = Rect::new(x, y, w, h);
                let items = (0..view.labels.len())
                    .map(|index| {
                        Rect::new(
                            rect.x + 2.0 * scale,
                            rect.y + 2.0 * scale + index as f32 * item_h,
                            w - 4.0 * scale,
                            item_h,
                        )
                    })
                    .collect();
                (Some(rect), items)
            }
            _ => (None, Vec::new()),
        };

        let mut offline = None;
        let mut offline_rows = Vec::new();
        let mut offline_adaptive = None;
        let mut offline_denoise = None;
        let mut offline_format = None;
        let mut offline_env = None;
        let mut offline_start = None;
        let mut offline_cancel = None;
        let mut preview = None;
        let mut preview_image = None;
        let mut preview_close = None;
        let mut light = None;
        let mut light_rows = Vec::new();
        let mut light_toggle = None;
        let mut light_reset = None;
        let mut light_close = None;

        if let Some(view) = input.offline {
            let w = (560.0 * scale).min(width - 40.0 * scale);
            let h = (520.0 * scale).min(height - 40.0 * scale);
            let x = (width - w) * 0.5;
            let y = (height - h) * 0.5;
            let panel = Rect::new(x, y, w, h);
            offline = Some(panel);
            let row_h = 30.0 * scale;
            let mut cy = y + 44.0 * scale;
            for field in [
                OfflineField::Width,
                OfflineField::Height,
                OfflineField::Samples,
                OfflineField::Bounces,
                OfflineField::Density,
                OfflineField::Voxel,
                OfflineField::Threshold,
                OfflineField::EnvIntensity,
            ] {
                let value = match field {
                    OfflineField::Width => format!("{}", view.width),
                    OfflineField::Height => format!("{}", view.height),
                    OfflineField::Samples => format!("{}", view.samples),
                    OfflineField::Bounces => format!("{}", view.bounces),
                    OfflineField::Density => format!("{:.2}", view.density),
                    OfflineField::Voxel => format!("{}", view.voxel),
                    OfflineField::Threshold => format!("{:.3}", view.threshold),
                    OfflineField::EnvIntensity => format!("{:.2}", view.env_intensity),
                };
                offline_rows.push((
                    field,
                    Rect::new(x + 18.0 * scale, cy, 170.0 * scale, row_h),
                    Rect::new(x + w - 170.0 * scale, cy, 30.0 * scale, row_h),
                    Rect::new(x + w - 52.0 * scale, cy, 30.0 * scale, row_h),
                    value,
                ));
                cy += row_h + 4.0 * scale;
            }
            let toggle_w = (w - 36.0 * scale) * 0.5 - 5.0 * scale;
            offline_adaptive = Some(Rect::new(x + 18.0 * scale, cy, toggle_w, row_h));
            offline_denoise = Some(Rect::new(
                x + 18.0 * scale + toggle_w + 10.0 * scale,
                cy,
                toggle_w,
                row_h,
            ));
            cy += row_h + 6.0 * scale;
            offline_format = Some(Rect::new(x + 18.0 * scale, cy, toggle_w, row_h));
            offline_env = Some(Rect::new(
                x + 18.0 * scale + toggle_w + 10.0 * scale,
                cy,
                toggle_w,
                row_h,
            ));
            cy += row_h + 10.0 * scale;
            offline_start = Some(Rect::new(x + w - 210.0 * scale, cy, 90.0 * scale, row_h));
            offline_cancel = Some(Rect::new(x + w - 110.0 * scale, cy, 90.0 * scale, row_h));
        }

        if let Some(view) = input.preview {
            let w = (width - 80.0 * scale).max(200.0);
            let h = (height - 100.0 * scale).max(160.0);
            let x = (width - w) * 0.5;
            let y = (height - h) * 0.5;
            preview = Some(Rect::new(x, y, w, h));
            preview_image = Some(Rect::new(
                x + 12.0 * scale,
                y + 38.0 * scale,
                w - 24.0 * scale,
                h - 86.0 * scale,
            ));
            preview_close = Some(Rect::new(x + w - 100.0 * scale, y + h - 38.0 * scale, 84.0 * scale, 26.0 * scale));
            let _ = view;
        }

        if let Some(view) = input.light {
            let w = (460.0 * scale).min(width - 40.0 * scale);
            let h = (338.0 * scale).min(height - 40.0 * scale);
            let x = (width - w) * 0.5;
            let y = (height - h) * 0.5;
            let panel = Rect::new(x, y, w, h);
            light = Some(panel);
            let row_h = 30.0 * scale;
            let mut cy = y + 44.0 * scale;
            for (axis, value) in [
                (LightAxis::X, format!("{:.2}", view.position[0])),
                (LightAxis::Y, format!("{:.2}", view.position[1])),
                (LightAxis::Z, format!("{:.2}", view.position[2])),
                (LightAxis::Intensity, format!("{:.2}", view.intensity)),
            ] {
                light_rows.push((
                    axis,
                    Rect::new(x + 18.0 * scale, cy, 160.0 * scale, row_h),
                    Rect::new(x + w - 150.0 * scale, cy, 30.0 * scale, row_h),
                    Rect::new(x + w - 52.0 * scale, cy, 30.0 * scale, row_h),
                    value,
                ));
                cy += row_h + 6.0 * scale;
            }
            light_toggle = Some(Rect::new(x + 18.0 * scale, cy, w - 36.0 * scale, row_h));
            cy += row_h + 14.0 * scale;
            light_reset = Some(Rect::new(x + 18.0 * scale, cy, 120.0 * scale, row_h));
            light_close = Some(Rect::new(x + w - 110.0 * scale, cy, 92.0 * scale, row_h));
        }

        Layout {
            width,
            height,
            scale,
            font_px,
            small_px,
            toolbar,
            buttons,
            panel,
            panel_header,
            rows,
            visible_rows,
            panel_footer,
            tex_panel,
            tex_header,
            tex_title,
            tex_ops,
            tex_mesh_prev,
            tex_mesh_next,
            tex_mesh_edit,
            tex_mesh_label,
            tex_mesh_text,
            mesh_menu,
            mesh_menu_items,
            merge_menu,
            merge_menu_items,
            offline,
            offline_rows,
            offline_adaptive,
            offline_denoise,
            offline_format,
            offline_env,
            offline_start,
            offline_cancel,
            preview,
            preview_image,
            preview_close,
            light,
            light_rows,
            light_toggle,
            light_reset,
            light_close,
            tex_rows,
            tex_visible_rows,
            tex_footer,
            popup,
            popup_items,
            pick_menu,
            pick_items,
            status,
            hint,
            timeline_info,
            status_text: input.status.to_string(),
            status_bad: input.status_bad,
            hover: input.hover,
            pressed: input.pressed,
        }
    }

    /// 命中测试。顺序按「谁压在上面」来：菜单 → 按钮 → 面板条目。
    pub fn hit(&self, x: f32, y: f32) -> Option<Hit> {
        // 视口之外一律不命中：鼠标拖出窗口再松开、或高 DPI 下的负坐标，都不该算
        // 点中了某个按钮（`CursorMoved` 会把出界坐标原样带进来）。
        if !(0.0..=self.width).contains(&x) || !(0.0..=self.height).contains(&y) {
            return None;
        }
        if let Some(preview) = self.preview {
            if self.preview_close.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::PreviewClose);
            }
            if preview.contains(x, y) {
                return None;
            }
            return None;
        }
        if let Some(offline) = self.offline {
            if !offline.contains(x, y) {
                return None;
            }
            for (field, _, minus, plus, _) in &self.offline_rows {
                if minus.contains(x, y) {
                    return Some(Hit::OfflineAdjust(*field, -1));
                }
                if plus.contains(x, y) {
                    return Some(Hit::OfflineAdjust(*field, 1));
                }
            }
            if self.offline_adaptive.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::OfflineToggle(OfflineToggle::Adaptive));
            }
            if self.offline_denoise.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::OfflineToggle(OfflineToggle::Denoise));
            }
            if self.offline_format.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::OfflineFormat);
            }
            if self.offline_env.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::OfflineEnv);
            }
            if self.offline_start.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::OfflineStart);
            }
            if self.offline_cancel.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::OfflineCancel);
            }
            return None;
        }
        if let Some(panel) = self.light {
            if !panel.contains(x, y) {
                return None;
            }
            for (axis, _, minus, plus, _) in &self.light_rows {
                if minus.contains(x, y) {
                    return Some(Hit::LightAdjust(*axis, -1));
                }
                if plus.contains(x, y) {
                    return Some(Hit::LightAdjust(*axis, 1));
                }
            }
            if self.light_toggle.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::LightToggle);
            }
            if self.light_reset.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::LightReset);
            }
            if self.light_close.is_some_and(|rect| rect.contains(x, y)) {
                return Some(Hit::LightClose);
            }
            return None;
        }
        for (index, rect) in self.popup_items.iter().enumerate() {
            if rect.contains(x, y) {
                return Some(Hit::PopupItem(index));
            }
        }
        // 贴图来源菜单比导出菜单更「模态」：先判它，点在菜单里就是选项，点到
        // 菜单外由 GUI 负责收起（否则会顺手点到下面的行）。
        for (index, rect) in self.pick_items.iter().enumerate() {
            if rect.contains(x, y) {
                return Some(Hit::PickItem(index));
            }
        }
        for (index, rect) in self.merge_menu_items.iter().enumerate() {
            if rect.contains(x, y) {
                return Some(Hit::MergeMenuItem(index));
            }
        }
        for (index, rect) in self.mesh_menu_items.iter().enumerate() {
            if rect.contains(x, y) {
                return Some(Hit::MeshMenuItem(index));
            }
        }
        if let Some(menu) = self.mesh_menu {
            if menu.contains(x, y) {
                return None;
            }
        }
        if let Some(menu) = self.merge_menu {
            if menu.contains(x, y) {
                return None;
            }
        }
        if let Some(menu) = self.pick_menu {
            if menu.contains(x, y) {
                return None;
            }
        }
        // 菜单展开时点在菜单矩形内但落在间隙上：不算命中按钮，免得「点菜单缝里」
        // 顺手把菜单又切一次。
        if let Some(popup) = self.popup {
            if popup.contains(x, y) {
                return None;
            }
        }
        for (id, rect, _) in &self.buttons {
            if rect.contains(x, y) {
                return Some(Hit::Button(*id));
            }
        }
        // 贴图面板压在工作区面板上面：先判它，否则两个面板重叠时右侧的按钮点不到。
        if let Some(prev) = self.tex_mesh_prev {
            if prev.contains(x, y) {
                return Some(Hit::TexMeshPrev);
            }
        }
        if let Some(next) = self.tex_mesh_next {
            if next.contains(x, y) {
                return Some(Hit::TexMeshNext);
            }
        }
        if let Some(edit) = self.tex_mesh_edit {
            if edit.contains(x, y) {
                return Some(Hit::TexMeshEdit);
            }
        }
        for (op, rect, _) in &self.tex_ops {
            if rect.contains(x, y) {
                return Some(Hit::TexOp(*op));
            }
        }
        for row in &self.tex_rows {
            if row.pick.contains(x, y) {
                return Some(Hit::TexPick(row.index));
            }
            if row.clear.contains(x, y) {
                return Some(Hit::TexClear(row.index));
            }
            if row.rect.contains(x, y) {
                return Some(Hit::TexRow(row.index));
            }
        }
        for (index, rect, _) in &self.rows {
            if rect.contains(x, y) {
                return Some(Hit::Row(*index));
            }
        }
        None
    }

    /// 面板矩形是否覆盖某点：滚轮与「点空白处收起菜单」要用。
    pub fn panel_covers(&self, x: f32, y: f32) -> bool {
        self.panel.map(|r| r.contains(x, y)).unwrap_or(false)
            || self.tex_panel.map(|r| r.contains(x, y)).unwrap_or(false)
    }
}

/// 导出菜单的三项。第 2 项会同时写出 `.air.bin` 与 `.air.json`。
pub const POPUP_ITEMS: [&str; 3] = [
    "AIR 二进制（.air.bin）",
    "AIR JSON（.air.json）",
    "两者都导（.air.bin + .json）",
];

// ---------------------------------------------------------------------------
// 配色（GDI 的 COLORREF 是 0x00BBGGRR，不是 RGB）
// ---------------------------------------------------------------------------

const TOOLBAR_BG: u32 = 0x0028_1e1a;
const TOOLBAR_LINE: u32 = 0x0056_423a;
const BTN_BG: u32 = 0x004e_3c34;
const BTN_HOVER: u32 = 0x0070_564a;
const BTN_PRESS: u32 = 0x0038_2a24;
const BTN_ACCENT: u32 = 0x00c0_7030;
const BTN_ACCENT_HOVER: u32 = 0x00dc_8840;
const TEXT: u32 = 0x00f4_ece8;
const TEXT_DIM: u32 = 0x00b0_a096;
const PANEL_BG: u32 = 0x0018_1412;
const PANEL_LINE: u32 = 0x0054_4038;
const ROW_HOVER: u32 = 0x0048_362e;
const ROW_CUR: u32 = 0x0050_423a;
const STATUS_BG: u32 = 0x002e_221c;
const OK_COLOR: u32 = 0x0096_c88c;
const BAD_COLOR: u32 = 0x0070_70e6;
const WARN_COLOR: u32 = 0x005a_aaf0;

// ---------------------------------------------------------------------------
// GDI 绘制
// ---------------------------------------------------------------------------

#[repr(C)]
struct RectI {
    left: i32,
    top: i32,
    right: i32,
    bottom: i32,
}

fn rect_i(rect: Rect) -> RectI {
    RectI {
        left: rect.x.round() as i32,
        top: rect.y.round() as i32,
        right: (rect.x + rect.w).round() as i32,
        bottom: (rect.y + rect.h).round() as i32,
    }
}

#[repr(C)]
struct BitmapInfoHeader {
    size: u32,
    width: i32,
    height: i32,
    planes: u16,
    bit_count: u16,
    compression: u32,
    size_image: u32,
    x_pels: i32,
    y_pels: i32,
    clr_used: u32,
    clr_important: u32,
}

#[repr(C)]
struct BitmapInfo {
    header: BitmapInfoHeader,
    colors: [u32; 1],
}

const DT_LEFT: u32 = 0x0000;
const DT_CENTER: u32 = 0x0001;
const DT_VCENTER: u32 = 0x0004;
const DT_SINGLELINE: u32 = 0x0020;
const DT_NOPREFIX: u32 = 0x0800;
const DT_END_ELLIPSIS: u32 = 0x8000;

const TRANSPARENT_BK: i32 = 1;
const ANTIALIASED_QUALITY: u32 = 4;
const DEFAULT_CHARSET: u32 = 1;

/// 一块「可画的内存位图」：32 位 DIB + 兼容 DC。
///
/// DIB 用 `biHeight = -h`（自上而下）：行序与屏幕一致，回传给 GPU 时不用翻转。
struct Canvas {
    dc: isize,
    dib: isize,
    old_bitmap: isize,
    bits: *mut u8,
    width: u32,
    height: u32,
    /// 建过就欠着的 GDI 对象（字体），Drop 时统一释放。
    owned: Vec<isize>,
}

impl Canvas {
    fn new(width: u32, height: u32) -> Option<Self> {
        if width == 0 || height == 0 {
            return None;
        }
        let info = BitmapInfo {
            header: BitmapInfoHeader {
                size: std::mem::size_of::<BitmapInfoHeader>() as u32,
                width: width as i32,
                height: -(height as i32),
                planes: 1,
                bit_count: 32,
                compression: 0, // BI_RGB
                size_image: width * height * 4,
                x_pels: 0,
                y_pels: 0,
                clr_used: 0,
                clr_important: 0,
            },
            colors: [0],
        };
        let mut bits: *mut c_void = std::ptr::null_mut();
        unsafe {
            let dib = CreateDIBSection(0, &info, 0, &mut bits, 0, 0);
            if dib == 0 || bits.is_null() {
                return None;
            }
            let dc = CreateCompatibleDC(0);
            if dc == 0 {
                DeleteObject(dib);
                return None;
            }
            let old_bitmap = SelectObject(dc, dib);
            SetBkMode(dc, TRANSPARENT_BK);
            Some(Self {
                dc,
                dib,
                old_bitmap,
                bits: bits as *mut u8,
                width,
                height,
                owned: Vec::new(),
            })
        }
    }

    fn fill(&self, rect: Rect, color: u32) {
        if rect.w <= 0.0 || rect.h <= 0.0 {
            return;
        }
        let area = rect_i(rect);
        unsafe {
            let brush = CreateSolidBrush(color);
            if brush == 0 {
                return;
            }
            FillRect(self.dc, &area, brush);
            DeleteObject(brush);
        }
    }

    fn font(&mut self, px: f32, weight: i32) -> isize {
        let face: Vec<u16> = "Microsoft YaHei UI\0".encode_utf16().collect();
        let font = unsafe {
            CreateFontW(
                -(px.round() as i32).max(8),
                0,
                0,
                0,
                weight,
                0,
                0,
                0,
                DEFAULT_CHARSET,
                0,
                0,
                ANTIALIASED_QUALITY,
                0,
                face.as_ptr(),
            )
        };
        if font != 0 {
            self.owned.push(font);
        }
        font
    }

    /// 把 RGBA 预览图最近邻缩放到 rect，写进 DIB（BGRA 顺序）。
    fn blit_rgba(&self, pixels: &[u8], src_w: u32, src_h: u32, dest: Rect) {
        if pixels.len() < (src_w * src_h * 4) as usize || dest.w <= 0.0 || dest.h <= 0.0 {
            return;
        }
        let x0 = dest.x.max(0.0) as u32;
        let y0 = dest.y.max(0.0) as u32;
        let x1 = ((dest.x + dest.w) as u32).min(self.width);
        let y1 = ((dest.y + dest.h) as u32).min(self.height);
        if x0 >= x1 || y0 >= y1 {
            return;
        }
        let scale_x = src_w as f32 / dest.w.max(1.0);
        let scale_y = src_h as f32 / dest.h.max(1.0);
        for y in y0..y1 {
            for x in x0..x1 {
                let sx = (((x as f32 - dest.x) * scale_x) as u32).min(src_w - 1);
                let sy = (((y as f32 - dest.y) * scale_y) as u32).min(src_h - 1);
                let src = ((sy * src_w + sx) * 4) as usize;
                let dst = ((y * self.width + x) * 4) as usize;
                unsafe {
                    let bits = self.bits.add(dst);
                    *bits.add(0) = pixels[src + 2];
                    *bits.add(1) = pixels[src + 1];
                    *bits.add(2) = pixels[src];
                    *bits.add(3) = 255;
                }
            }
        }
    }

    fn text(&self, font: isize, rect: Rect, text: &str, color: u32, center: bool) {
        if font == 0 || text.is_empty() || rect.w <= 2.0 || rect.h <= 2.0 {
            return;
        }
        let units: Vec<u16> = text.encode_utf16().collect();
        let mut area = rect_i(rect);
        let format = DT_SINGLELINE
            | DT_VCENTER
            | DT_END_ELLIPSIS
            | DT_NOPREFIX
            | if center { DT_CENTER } else { DT_LEFT };
        unsafe {
            let previous = SelectObject(self.dc, font);
            SetTextColor(self.dc, color);
            DrawTextW(self.dc, units.as_ptr(), units.len() as i32, &mut area, format);
            SelectObject(self.dc, previous);
        }
    }

    /// 转成 RGBA：GDI 写的是 BGRA，这里换字节序；`masks` 之外一律 alpha=0。
    ///
    /// 透明度不用像素值推断（「黑色即透明」会把深色工具栏一起抠掉），而是由调用方
    /// 给出「画过东西的矩形」——UI 的每一块背景都是实心矩形，这个口径是准的。
    fn finish(self, masks: &[Rect]) -> Vec<u8> {
        let count = (self.width * self.height) as usize;
        let mut out = vec![0u8; count * 4];
        let src = unsafe { std::slice::from_raw_parts(self.bits, count * 4) };
        for index in 0..count {
            out[index * 4] = src[index * 4 + 2];
            out[index * 4 + 1] = src[index * 4 + 1];
            out[index * 4 + 2] = src[index * 4];
        }
        for mask in masks {
            let x0 = (mask.x.max(0.0).round() as u32).min(self.width);
            let y0 = (mask.y.max(0.0).round() as u32).min(self.height);
            let x1 = ((mask.x + mask.w).max(0.0).round() as u32).min(self.width);
            let y1 = ((mask.y + mask.h).max(0.0).round() as u32).min(self.height);
            for y in y0..y1 {
                for x in x0..x1 {
                    let offset = ((y as usize * self.width as usize) + x as usize) * 4 + 3;
                    out[offset] = 255;
                }
            }
        }
        out
    }
}

impl Drop for Canvas {
    fn drop(&mut self) {
        unsafe {
            SelectObject(self.dc, self.old_bitmap);
            DeleteDC(self.dc);
            DeleteObject(self.dib);
            for object in std::mem::take(&mut self.owned) {
                DeleteObject(object);
            }
        }
    }
}

/// 把一屏 UI 画成位图，返回 `(宽, 高, RGBA)`。
///
/// 返回 `None` 只发生在 GDI 建位图失败（极小概率的显存不足）：调用方保留上一帧
/// 的纹理即可，不该因此崩进程。
pub fn render(input: &LayoutInput, layout: &Layout) -> Option<(u32, u32, Vec<u8>)> {
    let mut canvas = Canvas::new(input.width, input.height)?;
    let scale = layout.scale;
    let mut masks: Vec<Rect> = Vec::new();

    // ---- 工具条 ----
    canvas.fill(layout.toolbar, TOOLBAR_BG);
    canvas.fill(
        Rect::new(
            0.0,
            layout.toolbar.h - scale.max(1.0),
            layout.width,
            scale.max(1.0),
        ),
        TOOLBAR_LINE,
    );
    masks.push(layout.toolbar);

    let font = canvas.font(layout.font_px, 400);
    let small = canvas.font(layout.small_px, 400);

    for (id, rect, text) in &layout.buttons {
        let pressed = layout.pressed == Some(Hit::Button(*id));
        let hovered = layout.hover == Some(Hit::Button(*id));
        let accent = *id == ButtonId::Import
            || (*id == ButtonId::Bones && input.show_bones)
            || (*id == ButtonId::Textures && input.tex.open);
        let background = if pressed {
            BTN_PRESS
        } else if hovered {
            if accent {
                BTN_ACCENT_HOVER
            } else {
                BTN_HOVER
            }
        } else if accent {
            BTN_ACCENT
        } else {
            BTN_BG
        };
        canvas.fill(*rect, background);
        // 按下时文字整体下移 1px：不需要额外边框也能看出「按下去了」。
        let text_rect = if pressed {
            Rect::new(rect.x, rect.y + scale, rect.w, rect.h)
        } else {
            *rect
        };
        canvas.text(font, text_rect, text, TEXT, true);
        masks.push(*rect);
    }

    // ---- 工作区面板 ----
    if let (Some(panel), Some(header)) = (layout.panel, layout.panel_header) {
        canvas.fill(panel, PANEL_BG);
        canvas.fill(
            Rect::new(panel.x, panel.y + panel.h - scale.max(1.0), panel.w, scale.max(1.0)),
            PANEL_LINE,
        );
        canvas.fill(header, ROW_CUR);
        let title = if input.panel.scanning {
            "工作区资产 · 扫描中".to_string()
        } else {
            format!(
                "工作区资产 · {} 项{}",
                input.panel.labels.len(),
                if input.panel.truncated { "（已截断）" } else { "" }
            )
        };
        canvas.text(
            font,
            Rect::new(
                header.x + 10.0 * scale,
                header.y,
                header.w - 20.0 * scale,
                header.h,
            ),
            &title,
            TEXT,
            false,
        );
        for (index, rect, label) in &layout.rows {
            let hovered = layout.hover == Some(Hit::Row(*index));
            if hovered {
                canvas.fill(*rect, ROW_HOVER);
                masks.push(*rect);
            }
            canvas.text(
                small,
                Rect::new(rect.x + 10.0 * scale, rect.y, rect.w - 16.0 * scale, rect.h),
                label,
                if hovered { TEXT } else { TEXT_DIM },
                false,
            );
        }
        // 页脚贴在面板底部，给滚动位置 / 空列表 / 截断提示用。
        if let Some(footer) = &layout.panel_footer {
            let foot_rect = Rect::new(
                panel.x + 10.0 * scale,
                panel.y + panel.h - 24.0 * scale,
                panel.w - 20.0 * scale,
                18.0 * scale,
            );
            canvas.fill(
                Rect::new(panel.x, panel.y + panel.h - 26.0 * scale, panel.w, 24.0 * scale),
                PANEL_BG,
            );
            canvas.text(
                small,
                foot_rect,
                footer,
                if layout.rows.is_empty() {
                    WARN_COLOR
                } else {
                    TEXT_DIM
                },
                false,
            );
        }
        masks.push(panel);
    }

    // ---- 贴图绑定面板 ----
    if let (Some(panel), Some(header)) = (layout.tex_panel, layout.tex_header) {
        canvas.fill(panel, PANEL_BG);
        canvas.fill(
            Rect::new(panel.x, panel.y + panel.h - scale.max(1.0), panel.w, scale.max(1.0)),
            PANEL_LINE,
        );
        canvas.fill(header, ROW_CUR);
        canvas.text(
            font,
            Rect::new(
                header.x + 10.0 * scale,
                header.y,
                header.w - 20.0 * scale,
                header.h,
            ),
            &layout.tex_title,
            TEXT,
            false,
        );
        for (op, rect, label) in &layout.tex_ops {
            let pressed = layout.pressed == Some(Hit::TexOp(*op));
            let hovered = layout.hover == Some(Hit::TexOp(*op));
            let background = if pressed {
                BTN_PRESS
            } else if hovered {
                BTN_HOVER
            } else {
                BTN_BG
            };
            canvas.fill(*rect, background);
            canvas.text(small, *rect, label, TEXT, true);
            masks.push(*rect);
        }
        // 网格选择条：◀ 名字（i/n） ▶。按 mesh 分组后，面板一次只显示一个网格。
        if let Some(prev) = layout.tex_mesh_prev {
            let hovered = layout.hover == Some(Hit::TexMeshPrev);
            canvas.fill(prev, if hovered { BTN_HOVER } else { BTN_BG });
            canvas.text(small, prev, "◀", TEXT, true);
            masks.push(prev);
        }
        if let Some(next) = layout.tex_mesh_next {
            let hovered = layout.hover == Some(Hit::TexMeshNext);
            canvas.fill(next, if hovered { BTN_HOVER } else { BTN_BG });
            canvas.text(small, next, "▶", TEXT, true);
            masks.push(next);
        }
        if let Some(edit) = layout.tex_mesh_edit {
            let hovered = layout.hover == Some(Hit::TexMeshEdit)
                || layout.pressed == Some(Hit::TexMeshEdit);
            canvas.fill(edit, if hovered { BTN_HOVER } else { BTN_BG });
            canvas.text(small, edit, "编辑 ▾", TEXT, true);
            masks.push(edit);
        }
        if let Some(label) = layout.tex_mesh_label {
            canvas.text(small, label, &layout.tex_mesh_text, TEXT, true);
        }
        for row in &layout.tex_rows {
            let hovered = layout.hover == Some(Hit::TexRow(row.index));
            let selected = input.tex.selected == Some(row.index);
            if selected {
                canvas.fill(row.rect, ROW_CUR);
            } else if hovered {
                canvas.fill(row.rect, ROW_HOVER);
            }
            if selected || hovered {
                masks.push(row.rect);
            }
            let (name, status) = &input.tex.rows[row.index];
            let left = row.rect.x + 10.0 * scale;
            let right = (row.pick.x - 8.0 * scale).max(left);
            // 材质名先占位、状态跟在后面；名字太长时状态会被挤没，这比两边都画一半好读。
            let name_w = text_width(name, layout.small_px).min(right - left);
            canvas.text(
                small,
                Rect::new(left, row.rect.y, name_w, row.rect.h),
                name,
                TEXT,
                false,
            );
            let status_left = left + name_w + 8.0 * scale;
            if status_left < right {
                canvas.text(
                    small,
                    Rect::new(status_left, row.rect.y, right - status_left, row.rect.h),
                    status,
                    if selected { TEXT } else { TEXT_DIM },
                    false,
                );
            }
            for (rect, hit, label, accent) in [
                (row.pick, Hit::TexPick(row.index), "选图", false),
                (row.clear, Hit::TexClear(row.index), "清除", true),
            ] {
                let pressed = layout.pressed == Some(hit);
                let hovered = layout.hover == Some(hit);
                let background = if pressed {
                    BTN_PRESS
                } else if hovered {
                    BTN_HOVER
                } else {
                    BTN_BG
                };
                canvas.fill(rect, background);
                canvas.text(small, rect, label, if accent { TEXT_DIM } else { TEXT }, true);
                masks.push(rect);
            }
        }
        if let Some(footer) = &layout.tex_footer {
            canvas.text(
                small,
                Rect::new(
                    panel.x + 10.0 * scale,
                    panel.y + panel.h - 20.0 * scale,
                    panel.w - 20.0 * scale,
                    16.0 * scale,
                ),
                footer,
                TEXT_DIM,
                false,
            );
        }
        masks.push(panel);
    }

    // ---- 导出菜单 ----
    if let Some(popup) = layout.popup {
        canvas.fill(popup, PANEL_BG);
        canvas.fill(
            Rect::new(popup.x, popup.y, popup.w, scale.max(1.0)),
            PANEL_LINE,
        );
        for (index, rect) in layout.popup_items.iter().enumerate() {
            let hovered = layout.hover == Some(Hit::PopupItem(index));
            if hovered {
                canvas.fill(*rect, ROW_HOVER);
            }
            canvas.text(
                font,
                Rect::new(rect.x + 10.0 * scale, rect.y, rect.w - 14.0 * scale, rect.h),
                POPUP_ITEMS[index],
                if hovered { TEXT } else { TEXT_DIM },
                false,
            );
        }
        masks.push(popup);
    }

    // ---- 贴图来源菜单（内置贴图 / 从文件…）----
    if let (Some(menu), Some(pick)) = (layout.pick_menu, input.pick) {
        canvas.fill(menu, PANEL_BG);
        canvas.fill(
            Rect::new(menu.x, menu.y, menu.w, scale.max(1.0)),
            PANEL_LINE,
        );
        for (index, rect) in layout.pick_items.iter().enumerate() {
            let hovered = layout.hover == Some(Hit::PickItem(index));
            if hovered {
                canvas.fill(*rect, ROW_HOVER);
            }
            canvas.text(
                small,
                Rect::new(
                    rect.x + 8.0 * scale,
                    rect.y,
                    rect.w - 10.0 * scale,
                    rect.h,
                ),
                &pick.labels[index],
                if hovered { TEXT } else { TEXT_DIM },
                false,
            );
        }
        masks.push(menu);
    }

    // ---- 时间轴说明（时间轴本体由 gfx 用 GPU 画，这里只补一行文字）----
    if layout.timeline_info.w > 0.0 {
        canvas.fill(layout.timeline_info, STATUS_BG);
        canvas.fill(
            Rect::new(
                layout.timeline_info.x,
                layout.timeline_info.y,
                scale,
                layout.timeline_info.h,
            ),
            PANEL_LINE,
        );
        canvas.text(
            small,
            Rect::new(
                layout.timeline_info.x + 8.0 * scale,
                layout.timeline_info.y,
                layout.timeline_info.w - 10.0 * scale,
                layout.timeline_info.h,
            ),
            input.timeline_info,
            TEXT_DIM,
            false,
        );
        masks.push(layout.timeline_info);
    }

    // ---- 状态提示 ----
    if let Some(status) = layout.status {
        canvas.fill(status, STATUS_BG);
        canvas.fill(
            Rect::new(status.x, status.y, scale.max(1.0), status.h),
            if layout.status_bad { BAD_COLOR } else { OK_COLOR },
        );
        canvas.text(
            small,
            Rect::new(
                status.x + 12.0 * scale,
                status.y,
                status.w - 14.0 * scale,
                status.h,
            ),
            &layout.status_text,
            if layout.status_bad { BAD_COLOR } else { OK_COLOR },
            false,
        );
        masks.push(status);
    }

    // ---- 空场景引导 ----
    if let Some(hint) = layout.hint {
        canvas.fill(hint, STATUS_BG);
        canvas.text(
            font,
            Rect::new(hint.x + 14.0 * scale, hint.y, hint.w - 20.0 * scale, hint.h),
            "拖入模型，或按 O，或点左上角「导入资产」",
            TEXT_DIM,
            false,
        );
        masks.push(hint);
    }

    // ---- 「合并动作」菜单 ----
    if let (Some(menu), Some(view)) = (layout.merge_menu, input.merge_menu) {
        canvas.fill(menu, STATUS_BG);
        canvas.fill(
            Rect::new(menu.x, menu.y, menu.w, scale.max(1.0)),
            PANEL_LINE,
        );
        canvas.fill(
            Rect::new(menu.x, menu.y + menu.h - scale.max(1.0), menu.w, scale.max(1.0)),
            PANEL_LINE,
        );
        for (index, rect) in layout.merge_menu_items.iter().enumerate() {
            let hovered = layout.hover == Some(Hit::MergeMenuItem(index));
            if hovered {
                canvas.fill(*rect, ROW_HOVER);
            }
            canvas.text(
                small,
                Rect::new(
                    rect.x + 8.0 * scale,
                    rect.y,
                    rect.w - 10.0 * scale,
                    rect.h,
                ),
                &view.labels[index],
                if hovered { TEXT } else { TEXT_DIM },
                false,
            );
        }
        masks.push(menu);
    }

    // ---- 网格编辑菜单 ----
    if let (Some(menu), Some(view)) = (layout.mesh_menu, input.mesh_menu) {
        canvas.fill(menu, STATUS_BG);
        canvas.fill(
            Rect::new(menu.x, menu.y, menu.w, scale.max(1.0)),
            PANEL_LINE,
        );
        canvas.fill(
            Rect::new(menu.x, menu.y + menu.h - scale.max(1.0), menu.w, scale.max(1.0)),
            PANEL_LINE,
        );
        for (index, rect) in layout.mesh_menu_items.iter().enumerate() {
            let hovered = layout.hover == Some(Hit::MeshMenuItem(index));
            if hovered {
                canvas.fill(*rect, ROW_HOVER);
            }
            canvas.text(
                small,
                Rect::new(
                    rect.x + 8.0 * scale,
                    rect.y,
                    rect.w - 10.0 * scale,
                    rect.h,
                ),
                &view.labels[index],
                if hovered { TEXT } else { TEXT_DIM },
                false,
            );
        }
        masks.push(menu);
    }

    // ---- 正在编辑的部件提示（视口顶部居中）----
    if !input.edit_hint.is_empty() {
        let view_w = input.width as f32;
        let w = (text_width(input.edit_hint, layout.small_px) + 24.0 * scale).min(view_w * 0.8);
        let rect = Rect::new(
            (view_w - w) * 0.5,
            layout.toolbar.h + 8.0 * scale,
            w,
            24.0 * scale,
        );
        canvas.fill(rect, STATUS_BG);
        canvas.text(
            small,
            Rect::new(
                rect.x + 10.0 * scale,
                rect.y,
                rect.w - 14.0 * scale,
                rect.h,
            ),
            input.edit_hint,
            TEXT,
            false,
        );
        masks.push(rect);
    }

    // ---- 重命名输入框（模态，画在最上层）----
    if let Some(rename) = &input.rename {
        let view_w = input.width as f32;
        let view_h = input.height as f32;
        let box_w = (520.0 * scale).min(view_w * 0.82);
        let box_h = 138.0 * scale;
        let rect = Rect::new(
            (view_w - box_w) * 0.5,
            (view_h - box_h) * 0.5,
            box_w,
            box_h,
        );
        canvas.fill(rect, PANEL_BG);
        canvas.fill(Rect::new(rect.x, rect.y, rect.w, scale.max(1.0)), PANEL_LINE);
        canvas.fill(
            Rect::new(rect.x, rect.y + rect.h - scale.max(1.0), rect.w, scale.max(1.0)),
            PANEL_LINE,
        );
        canvas.text(
            font,
            Rect::new(
                rect.x + 14.0 * scale,
                rect.y + 10.0 * scale,
                rect.w - 28.0 * scale,
                24.0 * scale,
            ),
            rename.title,
            TEXT,
            false,
        );
        let field = Rect::new(
            rect.x + 14.0 * scale,
            rect.y + 46.0 * scale,
            rect.w - 28.0 * scale,
            30.0 * scale,
        );
        canvas.fill(field, STATUS_BG);
        canvas.text(
            small,
            Rect::new(
                field.x + 8.0 * scale,
                field.y,
                field.w - 16.0 * scale,
                field.h,
            ),
            &format!("{}▏", rename.buffer),
            TEXT,
            false,
        );
        canvas.text(
            small,
            Rect::new(
                rect.x + 14.0 * scale,
                rect.y + rect.h - 30.0 * scale,
                rect.w - 28.0 * scale,
                18.0 * scale,
            ),
            "Enter 确认 · Esc 取消 · Backspace 删除",
            TEXT_DIM,
            false,
        );
        masks.push(rect);
    }

    // ---- 离线渲染设置（模态，画在最上层）----
    if let (Some(panel), Some(view)) = (layout.offline, input.offline) {
        canvas.fill(panel, PANEL_BG);
        canvas.fill(
            Rect::new(panel.x, panel.y, panel.w, 34.0 * scale),
            TOOLBAR_BG,
        );
        canvas.text(
            font,
            Rect::new(panel.x + 16.0 * scale, panel.y, panel.w - 32.0 * scale, 34.0 * scale),
            "离线路径追踪设置",
            TEXT,
            false,
        );
        for (field, label, minus, plus, value) in &layout.offline_rows {
            let name = match field {
                OfflineField::Width => "宽度",
                OfflineField::Height => "高度",
                OfflineField::Samples => "采样数",
                OfflineField::Bounces => "反弹次数",
                OfflineField::Density => "密度",
                OfflineField::Voxel => "体素分辨率",
                OfflineField::Threshold => "自适应阈值",
                OfflineField::EnvIntensity => "环境强度",
            };
            canvas.text(small, *label, name, TEXT_DIM, false);
            for (rect, sign) in [(minus, "-"), (plus, "+")] {
                let hovered = layout.hover == Some(Hit::OfflineAdjust(*field, if sign == "-" { -1 } else { 1 }));
                canvas.fill(*rect, if hovered { BTN_HOVER } else { BTN_BG });
                canvas.text(small, *rect, sign, TEXT, true);
                masks.push(*rect);
            }
            let value_rect = Rect::new(
                minus.x + minus.w + 6.0 * scale,
                minus.y,
                (plus.x - minus.x - minus.w - 12.0 * scale).max(20.0 * scale),
                minus.h,
            );
            canvas.text(small, value_rect, value, TEXT, false);
        }
        if let Some(rect) = layout.offline_adaptive {
            canvas.fill(rect, if view.adaptive { BTN_ACCENT } else { BTN_BG });
            canvas.text(small, rect, if view.adaptive { "自适应：开" } else { "自适应：关" }, TEXT, true);
            masks.push(rect);
        }
        if let Some(rect) = layout.offline_denoise {
            canvas.fill(rect, if view.denoise { BTN_ACCENT } else { BTN_BG });
            canvas.text(small, rect, if view.denoise { "去噪：开" } else { "去噪：关" }, TEXT, true);
            masks.push(rect);
        }
        if let Some(rect) = layout.offline_format {
            canvas.fill(rect, BTN_BG);
            canvas.text(small, rect, &format!("格式：{}", view.format), TEXT, true);
            masks.push(rect);
        }
        if let Some(rect) = layout.offline_env {
            canvas.fill(rect, BTN_BG);
            canvas.text(small, rect, &format!("环境：{}", view.env), TEXT, true);
            masks.push(rect);
        }
        if let Some(rect) = layout.offline_start {
            canvas.fill(rect, if view.busy { BTN_PRESS } else { BTN_ACCENT });
            canvas.text(small, rect, if view.busy { "渲染中…" } else { "开始渲染" }, TEXT, true);
            masks.push(rect);
        }
        if let Some(rect) = layout.offline_cancel {
            canvas.fill(rect, BTN_BG);
            canvas.text(small, rect, "取消", TEXT, true);
            masks.push(rect);
        }
        masks.push(panel);
    }

    // ---- 渲染结果预览（模态）----
    if let (Some(panel), Some(view)) = (layout.preview, input.preview) {
        canvas.fill(panel, PANEL_BG);
        canvas.text(
            font,
            Rect::new(panel.x + 16.0 * scale, panel.y, panel.w - 32.0 * scale, 32.0 * scale),
            view.title,
            TEXT,
            false,
        );
        if let Some(image_rect) = layout.preview_image {
            canvas.fill(image_rect, 0x0010_0c0a);
            canvas.blit_rgba(view.pixels, view.width, view.height, image_rect);
            masks.push(image_rect);
        }
        if let Some(close) = layout.preview_close {
            let hovered = layout.hover == Some(Hit::PreviewClose);
            canvas.fill(close, if hovered { BTN_HOVER } else { BTN_BG });
            canvas.text(small, close, "关闭", TEXT, true);
            masks.push(close);
        }
        masks.push(panel);
    }

    // ---- 光源设置（模态）----
    if let (Some(panel), Some(view)) = (layout.light, input.light) {
        canvas.fill(panel, PANEL_BG);
        canvas.fill(
            Rect::new(panel.x, panel.y, panel.w, 34.0 * scale),
            TOOLBAR_BG,
        );
        canvas.text(
            font,
            Rect::new(panel.x + 16.0 * scale, panel.y, panel.w - 32.0 * scale, 34.0 * scale),
            "光源设置（方向光）",
            TEXT,
            false,
        );
        for (axis, label, minus, plus, value) in &layout.light_rows {
            let name = match axis {
                LightAxis::X => "光源 X",
                LightAxis::Y => "光源 Y",
                LightAxis::Z => "光源 Z",
                LightAxis::Intensity => "强度",
            };
            canvas.text(small, *label, name, TEXT_DIM, false);
            for (rect, sign) in [(minus, "-"), (plus, "+")] {
                let hovered = layout.hover
                    == Some(Hit::LightAdjust(
                        *axis,
                        if sign == "-" { -1 } else { 1 },
                    ));
                canvas.fill(*rect, if hovered { BTN_HOVER } else { BTN_BG });
                canvas.text(small, *rect, sign, TEXT, true);
                masks.push(*rect);
            }
            let value_rect = Rect::new(
                minus.x + minus.w + 6.0 * scale,
                minus.y,
                (plus.x - minus.x - minus.w - 12.0 * scale).max(20.0 * scale),
                minus.h,
            );
            canvas.text(small, value_rect, value, TEXT, false);
        }
        if let Some(rect) = layout.light_toggle {
            canvas.fill(
                rect,
                if view.enabled { BTN_ACCENT } else { BTN_BG },
            );
            canvas.text(
                small,
                rect,
                if view.enabled { "光源：开" } else { "光源：关" },
                TEXT,
                true,
            );
            masks.push(rect);
        }
        if let Some(rect) = layout.light_reset {
            canvas.fill(rect, BTN_BG);
            canvas.text(small, rect, "恢复默认", TEXT, true);
            masks.push(rect);
        }
        if let Some(rect) = layout.light_close {
            canvas.fill(rect, BTN_BG);
            canvas.text(small, rect, "关闭", TEXT, true);
            masks.push(rect);
        }
        masks.push(panel);
    }

    let width = canvas.width;
    let height = canvas.height;
    Some((width, height, canvas.finish(&masks)))
}

#[link(name = "gdi32")]
extern "system" {
    fn CreateCompatibleDC(dc: isize) -> isize;
    fn DeleteDC(dc: isize) -> i32;
    fn CreateDIBSection(
        dc: isize,
        info: *const BitmapInfo,
        usage: u32,
        bits: *mut *mut c_void,
        section: isize,
        offset: u32,
    ) -> isize;
    fn SelectObject(dc: isize, object: isize) -> isize;
    fn DeleteObject(object: isize) -> i32;
    fn CreateSolidBrush(color: u32) -> isize;
    #[allow(clippy::too_many_arguments)]
    fn CreateFontW(
        height: i32,
        width: i32,
        escapement: i32,
        orientation: i32,
        weight: i32,
        italic: u32,
        underline: u32,
        strike_out: u32,
        charset: u32,
        out_precision: u32,
        clip_precision: u32,
        quality: u32,
        pitch_and_family: u32,
        face: *const u16,
    ) -> isize;
    fn SetTextColor(dc: isize, color: u32) -> u32;
    fn SetBkMode(dc: isize, mode: i32) -> i32;
}

#[link(name = "user32")]
extern "system" {
    fn FillRect(dc: isize, rect: *const RectI, brush: isize) -> i32;
    fn DrawTextW(dc: isize, text: *const u16, len: i32, rect: *mut RectI, format: u32) -> i32;
}

#[cfg(test)]
mod tests {
    use super::*;

    fn labels(count: usize) -> Vec<String> {
        (0..count).map(|i| format!("assets/m{i}.glb")).collect()
    }

    fn sample(labels: &[String], panel_open: bool) -> LayoutInput<'_> {
        LayoutInput {
            width: 1280,
            height: 800,
            scale: 1.0,
            playing: false,
            looping: true,
            show_bones: false,
            has_asset: true,
            panel: PanelView {
                open: panel_open,
                scanning: false,
                truncated: false,
                scroll: 0,
                labels,
            },
            popup: false,
            tex: TexView {
                open: false,
                selected: None,
                scroll: 0,
                rows: &[],
                mesh_name: "",
                mesh_index: 0,
                mesh_count: 0,
                mesh_hidden: false,
                mesh_isolated: false,
                footer: "",
            },
            status: "",
            status_bad: false,
            timeline_info: "",
            rename: None,
            pick: None,
            mesh_menu: None,
            merge_menu: None,
            offline: None,
            preview: None,
            light: None,
            edit_hint: "",
            hover: None,
            pressed: None,
        }
    }

    #[test]
    fn light_modal_hits_controls() {
        let names = labels(0);
        let mut state = sample(&names, false);
        state.light = Some(LightView {
            enabled: true,
            position: [4.5, 8.0, 3.8],
            intensity: 2.4,
        });
        let layout = Layout::compute(&state);
        assert_eq!(layout.light_rows.len(), 4);
        let (axis, _, minus, plus, _) = &layout.light_rows[0];
        assert_eq!(*axis, LightAxis::X);
        assert_eq!(
            layout.hit(minus.x + 2.0, minus.y + 2.0),
            Some(Hit::LightAdjust(LightAxis::X, -1))
        );
        assert_eq!(
            layout.hit(plus.x + 2.0, plus.y + 2.0),
            Some(Hit::LightAdjust(LightAxis::X, 1))
        );
        assert!(layout.light_toggle.is_some());
        assert!(layout.light_reset.is_some());
        assert!(layout.light_close.is_some());
    }

    #[test]
    fn offline_settings_modal_hits_all_controls() {
        let names = labels(0);
        let mut state = sample(&names, false);
        state.offline = Some(OfflineView {
            width: 512,
            height: 512,
            samples: 256,
            bounces: 16,
            density: 0.45,
            voxel: 48,
            threshold: 0.02,
            env_intensity: 1.0,
            adaptive: true,
            denoise: true,
            env: "无",
            format: "EXR",
            busy: false,
        });
        let layout = Layout::compute(&state);
        assert_eq!(layout.offline_rows.len(), 8);
        let (field, _, minus, plus, _) = &layout.offline_rows[0];
        assert_eq!(*field, OfflineField::Width);
        assert_eq!(
            layout.hit(minus.x + 2.0, minus.y + 2.0),
            Some(Hit::OfflineAdjust(OfflineField::Width, -1))
        );
        assert_eq!(
            layout.hit(plus.x + 2.0, plus.y + 2.0),
            Some(Hit::OfflineAdjust(OfflineField::Width, 1))
        );
        assert!(layout.offline_start.is_some());
        assert!(layout.offline_cancel.is_some());
        assert_eq!(layout.hit(1.0, 1.0), None, "模态框外不应命中底层按钮");
    }

    #[test]
    fn preview_modal_has_image_and_close() {
        let names = labels(0);
        let mut state = sample(&names, false);
        let pixels = vec![255u8; 4 * 4 * 4];
        state.preview = Some(PreviewView {
            pixels: &pixels,
            width: 4,
            height: 4,
            title: "预览",
        });
        let layout = Layout::compute(&state);
        assert!(layout.preview.is_some());
        assert!(layout.preview_image.is_some());
        let close = layout.preview_close.expect("关闭按钮");
        assert_eq!(
            layout.hit(close.x + 2.0, close.y + 2.0),
            Some(Hit::PreviewClose)
        );
    }

    #[test]
    fn buttons_fit_inside_window_and_do_not_overlap() {
        let names = labels(0);
        let layout = Layout::compute(&sample(&names, false));
        assert_eq!(layout.buttons.len(), ButtonId::ALL.len());
        let mut previous_right = 0.0;
        for (_, rect, _) in &layout.buttons {
            assert!(rect.x >= previous_right, "按钮重叠：{rect:?}");
            assert!(rect.x + rect.w <= layout.width, "按钮越界：{rect:?}");
            assert!(rect.y + rect.h <= layout.toolbar.h);
            previous_right = rect.x + rect.w;
        }
    }

    #[test]
    fn narrow_window_shrinks_buttons_instead_of_overflowing() {
        let names = labels(0);
        // 480 才是真放不下：中文标签按全角算，八个按钮在 640 下本来就排得开，
        // 那里还缩字号反而说明测量偏小。
        let mut narrow = sample(&names, false);
        narrow.width = 480;
        let layout = Layout::compute(&narrow);
        let last = layout.buttons.last().unwrap().1;
        assert!(last.x + last.w <= 480.0, "窄窗口下按钮越界：{last:?}");
        assert!(layout.font_px < 14.0, "应当缩小字号");
    }

    #[test]
    fn hit_test_prefers_popup_then_buttons_then_rows() {
        let names = labels(40);
        let mut with_popup = sample(&names, true);
        with_popup.popup = true;
        let layout = Layout::compute(&with_popup);

        let item = layout.popup_items[1];
        assert_eq!(
            layout.hit(item.x + 5.0, item.y + 5.0),
            Some(Hit::PopupItem(1))
        );

        let import = layout.buttons[0].1;
        assert_eq!(
            layout.hit(import.x + 3.0, import.y + 3.0),
            Some(Hit::Button(ButtonId::Import))
        );

        let row = layout.rows[0].1;
        assert_eq!(layout.hit(row.x + 5.0, row.y + 5.0), Some(Hit::Row(0)));

        assert_eq!(layout.hit(layout.width - 5.0, layout.height - 5.0), None);
    }

    #[test]
    fn panel_rows_respect_scroll_offset_and_visible_count() {
        let names = labels(40);
        let mut scrolled = sample(&names, true);
        scrolled.panel.scroll = 12;
        let layout = Layout::compute(&scrolled);
        assert_eq!(layout.rows[0].0, 12);
        assert_eq!(layout.rows[0].2, "assets/m12.glb");
        assert!(layout.rows.len() < 40);
        assert_eq!(layout.rows.len(), layout.visible_rows.min(40 - 12));
        // 面板不能盖住整屏：底部时间轴还得能点。
        let panel = layout.panel.unwrap();
        assert!(panel.y + panel.h < layout.height - 40.0);
    }

    #[test]
    fn labels_switch_with_state() {
        let names = labels(0);
        let mut state = sample(&names, true);
        state.playing = true;
        state.looping = false;
        let layout = Layout::compute(&state);
        let label = |id: ButtonId| {
            layout
                .buttons
                .iter()
                .find(|(button, _, _)| *button == id)
                .map(|(_, _, text)| text.clone())
                .unwrap()
        };
        assert_eq!(label(ButtonId::Play), "暂停");
        assert_eq!(label(ButtonId::Loop), "循环：关");
        assert_eq!(label(ButtonId::Panel), "目录 ▲");
        assert_eq!(label(ButtonId::Bones), "骨骼：关");
    }

    /// 骨骼按钮：默认「关」（骨架默认不画），点一下切成「开」，且命中矩形落在
    /// 工具条内、与其它按钮不重叠。
    #[test]
    fn bones_button_starts_hidden_and_toggles_label() {
        let names = labels(0);
        let off = sample(&names, false);
        assert!(!off.show_bones, "骨架默认必须是隐藏的");
        let off_layout = Layout::compute(&off);
        let bones = off_layout
            .buttons
            .iter()
            .find(|(id, _, _)| *id == ButtonId::Bones)
            .map(|(_, rect, text)| (*rect, text.clone()))
            .expect("工具条上必须有骨骼按钮");
        assert_eq!(bones.1, "骨骼：关");
        assert!(bones.0.y + bones.0.h <= off_layout.toolbar.h);
        assert_eq!(
            off_layout.hit(bones.0.x + 3.0, bones.0.y + 3.0),
            Some(Hit::Button(ButtonId::Bones))
        );

        let mut on = sample(&names, false);
        on.show_bones = true;
        let on_layout = Layout::compute(&on);
        let label = on_layout
            .buttons
            .iter()
            .find(|(id, _, _)| *id == ButtonId::Bones)
            .map(|(_, _, text)| text.clone())
            .unwrap();
        assert_eq!(label, "骨骼：开");
        // 开关只改文字、不改宽度：文字长度相同，布局矩形必须一模一样，否则每次
        // 切换整条工具条都会横向抖一下。
        let on_rect = on_layout
            .buttons
            .iter()
            .find(|(id, _, _)| *id == ButtonId::Bones)
            .map(|(_, rect, _)| *rect)
            .unwrap();
        assert_eq!(on_rect, bones.0);
    }

    #[test]
    fn text_width_counts_cjk_as_full_em() {
        assert!((text_width("导入", 20.0) - 40.0).abs() < 0.01);
        assert!(text_width("AIR", 20.0) < 40.0);
        assert_eq!(text_width("", 20.0), 0.0);
    }

    /// 贴图面板：行、两个按钮、顶部动作都要能命中，且互不重叠、不出界。
    #[test]
    fn texture_panel_hits_rows_and_buttons() {
        let names = labels(0);
        let rows: Vec<(String, String)> = vec![
            ("皮肤".to_string(), "未贴图".to_string()),
            ("头发".to_string(), "内置 hair".to_string()),
        ];
        let mut state = sample(&names, false);
        state.tex = TexView {
            open: true,
            selected: Some(0),
            scroll: 0,
            rows: &rows,
            mesh_name: "body",
            mesh_index: 0,
            mesh_count: 1,
            mesh_hidden: false,
            mesh_isolated: false,
            footer: "0 条绑定",
        };
        let layout = Layout::compute(&state);
        let panel = layout.tex_panel.expect("面板应展开");
        assert!(panel.x + panel.w <= layout.width + 0.01);
        assert!(panel.y >= layout.toolbar.h - 0.01);
        assert_eq!(layout.tex_rows.len(), 2);

        let row = layout.tex_rows[0];
        assert_eq!(
            layout.hit(row.rect.x + 2.0, row.rect.y + row.rect.h * 0.5),
            Some(Hit::TexRow(0))
        );
        assert_eq!(
            layout.hit(row.pick.x + 2.0, row.pick.y + 2.0),
            Some(Hit::TexPick(0))
        );
        assert_eq!(
            layout.hit(row.clear.x + 2.0, row.clear.y + 2.0),
            Some(Hit::TexClear(0))
        );
        let auto = layout.tex_ops[0].1;
        assert_eq!(layout.hit(auto.x + 2.0, auto.y + 2.0), Some(Hit::TexOp(TexOp::Auto)));

        // 按钮不重叠、不越出行矩形；贴图面板压住的地方不能再被当成工作区行。
        assert!(row.pick.x + row.pick.w <= row.clear.x);
        assert!(row.clear.x + row.clear.w <= row.rect.x + row.rect.w);
        assert!(layout.panel_covers(panel.x + 2.0, panel.y + panel.h - 4.0));
    }

    /// 面板开关与滚动：关掉不留矩形，滚动偏移按绝对下标生效。
    #[test]
    fn texture_panel_scrolls_and_hides_when_closed() {
        let names = labels(0);
        let many: Vec<(String, String)> = (0..40)
            .map(|i| (format!("m{i}"), "未贴图".to_string()))
            .collect();
        let mut state = sample(&names, false);
        state.tex = TexView {
            open: true,
            selected: None,
            scroll: 12,
            rows: &many,
            mesh_name: "body",
            mesh_index: 0,
            mesh_count: 1,
            mesh_hidden: false,
            mesh_isolated: false,
            footer: "",
        };
        let layout = Layout::compute(&state);
        assert_eq!(layout.tex_rows[0].index, 12);
        assert!(layout.tex_rows.len() < 40);
        assert!(layout.tex_rows.len() <= layout.tex_visible_rows);

        let mut closed = sample(&names, false);
        closed.tex = TexView {
            open: false,
            selected: None,
            scroll: 0,
            rows: &many,
            mesh_name: "",
            mesh_index: 0,
            mesh_count: 0,
            mesh_hidden: false,
            mesh_isolated: false,
            footer: "",
        };
        let layout = Layout::compute(&closed);
        assert!(layout.tex_panel.is_none());
        assert!(layout.tex_rows.is_empty());
        assert!(layout.tex_ops.is_empty());
    }
}
