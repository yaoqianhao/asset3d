//! 视口的图形侧：surface + 一条网格管线 + 一份深度缓冲。
//!
//! M-UI-3 第一刀只做「窗口能出像素」（清屏）；第二刀补上静态网格与相机：顶点/索引
//! 缓冲一次性上传，相机每帧只改 uniform；第三刀补上材质贴图：场景按材质切成若干
//! 分区，每个分区一份 `baseColor` uniform + 一张贴图，换分区只换 bind group。
//!
//! 仍然不做骨骼动画、不做透明排序、不做 PBR——判据是「打开资产能看出长什么样」，
//! 不是「还原渲染引擎」。贴图与材质 uniform 的生命周期跟着 `GpuScene` 走：换资产时
//! 整批替换，显存不会随打开次数增长。
//!
//! 渲染只在被要求时发生（`request_redraw`）：静止时 GPU 空闲，笔记本风扇不会一直转。

use std::collections::HashMap;
use std::sync::Arc;

use bytemuck::{Pod, Zeroable};
use glam::Vec3;
use wgpu::util::DeviceExt;

use winit::dpi::PhysicalSize;
use winit::window::Window;

use super::camera::Orbit;
use super::scene::{
    reference_grid, MaterialState, Scene, TexImage, UvTransform, Vertex, UV_SLOT_COUNT,
};

/// 视口底色：深蓝灰（sRGB）。比纯黑更容易看出「是视口，不是窗口没画」。
const CLEAR: wgpu::Color = wgpu::Color {
    r: 0.055,
    g: 0.063,
    b: 0.078,
    a: 1.0,
};

/// 含透射材质的场景用明亮背景：折射/体积需要可见的背景才能判断透明度
/// （MosquitoInAmber 的蚊子在深色背景下完全隐身）。
const CLEAR_TRANSMISSION: wgpu::Color = wgpu::Color {
    r: 0.55,
    g: 0.57,
    b: 0.62,
    a: 1.0,
};

/// 深度格式：32 位比 24 位省心（不需要 pack 到 depth24plus-stencil8 的对齐要求）。
const DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Depth32Float;
/// 场景颜色使用线性 HDR；色调映射与 sRGB 编码留到合成/后处理阶段。
const SCENE_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
/// 不透明几何走 4x MSAA，再 resolve 到单采样 `scene_color`。
const MSAA_SAMPLES: u32 = 4;

/// 方向光（世界空间，指向光源）。固定一个斜上方主光，够看清体积即可。
const LIGHT: [f32; 4] = [0.45, 0.8, 0.38, 0.0];

/// 着色器编进可执行文件：视口是单文件分发（`dist/asset3d-gui.exe`），
/// 外部 `.wgsl` 一旦漏打就是「开机黑屏 + 找不到文件」。
const SHADER: &str = include_str!("shader.wgsl");

/// 参考地板（地面网格 + 坐标轴）的着色器：不参与光照，顶点色直出。
const GRID_SHADER: &str = include_str!("grid.wgsl");

/// 屏幕空间覆盖层（时间轴）：顶点即裁剪空间坐标，不做光照。
const OVERLAY_SHADER: &str = include_str!("overlay.wgsl");

/// GUI 覆盖层着色器：把 GDI 画好的整屏位图贴回去（见 `ui.wgsl`）。
const UI_SHADER: &str = include_str!("ui.wgsl");
const TONEMAP_SHADER: &str = include_str!("tonemap.wgsl");
const BLUR_SHADER: &str = include_str!("blur.wgsl");
const INTEGRATE_SHADER: &str = include_str!("integrate.wgsl");

/// 骨骼线框的颜色：父端偏深、子端偏亮，一条线自带方向感。
const BONE_COLOR_FROM: [f32; 3] = [1.0, 0.52, 0.16];
const BONE_COLOR_TO: [f32; 3] = [1.0, 0.82, 0.45];
/// 关节标记的颜色：比骨头更亮一档，一眼能分出「端点」和「连线」。
const BONE_JOINT_COLOR: [f32; 3] = [1.0, 0.96, 0.78];

/// 时间轴的几何（裁剪空间）：底部一条细长槽，进度从左往右填。
const TIMELINE_Y0: f32 = -0.975;
const TIMELINE_Y1: f32 = -0.925;
const TIMELINE_X0: f32 = -0.92;
const TIMELINE_X1: f32 = 0.92;
/// 两个矩形 = 12 个顶点，槽 6 个 + 进度 6 个。
const TIMELINE_VERTICES: usize = 12;
const TIMELINE_TRACK_COLOR: [f32; 3] = [0.06, 0.07, 0.09];
const TIMELINE_FILL_COLOR: [f32; 3] = [1.0, 0.62, 0.24];

const MAX_POINT_LIGHTS: usize = 8;
const SCATTER_SAMPLES_COUNT: usize = 55;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct PointLightUniform {
    /// xyz = 世界坐标，w = range（0 = 无截断）。
    position_range: [f32; 4],
    /// rgb = color * intensity。
    color_intensity: [f32; 4],
    /// spot：xyz = 世界方向，w = innerConeCos；point 时 w=2 表示不是 spot。
    direction_inner: [f32; 4],
    /// x = outerConeCos；其余未用。
    outer_cone: [f32; 4],
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct Uniforms {
    view_proj: [[f32; 4]; 4],
    /// xyz = 主光源方向，w = 强度（0 = 关闭；默认从位置 (4.5, 8, 3.8) 指向原点）。
    light: [f32; 4],
    /// 相机世界坐标（w 未用）。法线贴图与 PBR 高光都要视线方向，只能在这里传。
    camera_pos: [f32; 4],
    /// x = 点光源数量。
    point_count: [f32; 4],
    point_lights: [PointLightUniform; MAX_POINT_LIGHTS],
    /// 世界→裁剪的逆矩阵，供屏幕空间 Burley 多重散射重建世界位置。
    inv_view_proj: [[f32; 4]; 4],
    /// x = scatterMinRadius。
    scatter_params: [f32; 4],
    /// (angle, radius, rcpPdf, 0)。bytemuck 的数组 Pod 上限是 32，
    /// 55 个采样拆成两段。
    scatter_samples_a: [[f32; 4]; 28],
    scatter_samples_b: [[f32; 4]; 27],
}

/// 逐分区的材质参数。16 字节对齐（`vec4`）是 uniform 布局的硬要求，
/// 所以哪怕只有一个 `baseColor` 也用 4 个 f32。
const SCATTER_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::Rgba16Float;
const SCATTER_LAYERS: usize = 4;
const SCATTER_DEPTH_FORMAT: wgpu::TextureFormat = wgpu::TextureFormat::R32Float;

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct BlurParams {
    /// 一个像素在 UV 空间的步长（水平或垂直）。
    texel: [f32; 2],
    /// 高斯核半径（像素）。
    radius: f32,
    _pad: f32,
}

#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct MaterialUniform {
    base_color: [f32; 4],
    /// 线性 RGB 自发光颜色（w 未用）。
    emissive: [f32; 4],
    /// x = 金属度，y = 粗糙度，z = 法线强度，w = 遮蔽强度。
    params: [f32; 4],
    /// x = 有基色贴图，y = 有法线贴图，z = 有打包 ORM，w = 有独立金属度贴图。
    flags: [f32; 4],
    /// x = 有独立粗糙度贴图，y = 有遮蔽贴图，z = 有自发光贴图，w = 有厚度贴图。
    flags2: [f32; 4],
    /// x = transmissionFactor，y = thicknessFactor，z = ior，w = dispersion。
    volume: [f32; 4],
    /// x = scatterStrengthFactor，y = scatterAnisotropy，z = attenuationDistance，w 未用。
    volume2: [f32; 4],
    /// 散射颜色（`multiscatterColorFactor`，线性 RGB）。
    scatter_color: [f32; 4],
    /// 体积吸收颜色（`attenuationColor`）。
    attenuation_color: [f32; 4],
    /// `KHR_materials_specular`：x = specularFactor，yzw = specularColorFactor。
    specular: [f32; 4],
    /// `KHR_materials_sheen`：rgb = sheenColorFactor，w = sheenRoughnessFactor。
    sheen: [f32; 4],
    /// clearcoat：x = factor，y = roughness，z = normalScale，w 未用。
    clearcoat: [f32; 4],
    /// iridescence：x = factor，y = ior，z = thicknessMin（nm），w = thicknessMax（nm）。
    iridescence: [f32; 4],
    /// x = clearcoatTexture，y = clearcoatRoughnessTexture，z = clearcoatNormalTexture，
    /// w = iridescenceTexture。
    flags3: [f32; 4],
    /// x = iridescenceThicknessTexture。
    flags4: [f32; 4],
    /// x = anisotropy strength，y = cos(rotation)，z = sin(rotation)。
    anisotropy: [f32; 4],
    /// x = diffuseTransmissionFactor，yzw = diffuseTransmissionColorFactor。
    diffuse_transmission: [f32; 4],
    /// x = retroreflectionFactor。
    retroreflection: [f32; 4],
    /// x = anisotropyTexture，y = diffuseTransmissionTexture，
    /// z = diffuseTransmissionColorTexture，w = retroreflectionTexture。
    flags5: [f32; 4],
    /// x = alphaMask 开关，y = alphaCutoff。
    alpha: [f32; 4],
    /// 每个贴图槽位 2 个 vec4：`[offset.xy, 0, 0]` 与 `[scale.xy, rotation, 0]`。
    /// 8 个槽位 × 2 = 16 个 vec4；顺序与 `scene::UV_*` 常量一致。
    uv: [[f32; 4]; 16],
}

/// 把 7 个槽位的 UV 变换压成 uniform 里的 14 个 vec4。
fn uv_uniform(uv: &[UvTransform; UV_SLOT_COUNT]) -> [[f32; 4]; 16] {
    let mut out = [[0.0f32; 4]; 16];
    for (slot, transform) in uv.iter().enumerate() {
        out[slot * 2] = [transform.offset[0], transform.offset[1], 0.0, 0.0];
        out[slot * 2 + 1] = [
            transform.scale[0],
            transform.scale[1],
            transform.rotation,
            0.0,
        ];
    }
    out
}

/// 参考 `glTF-Sample-Renderer` 的 55 个 Burley 屏幕空间采样点。
fn scatter_samples() -> ([[f32; 4]; 28], [[f32; 4]; 27], f32) {
    let d = burley_setup(1.0, 1.0);
    let golden_angle = std::f32::consts::PI * (3.0 - 5.0_f32.sqrt());
    let mut out_a = [[0.0f32; 4]; 28];
    let mut out_b = [[0.0f32; 4]; 27];
    let mut min_radius = 1.0f32;
    for i in 0..SCATTER_SAMPLES_COUNT {
        let theta = golden_angle * i as f32 + std::f32::consts::TAU * 0.5;
        let x = (0.5 + i as f32) / SCATTER_SAMPLES_COUNT as f32;
        let r = burley_sample(d, x);
        min_radius = min_radius.min(r);
        let pdf = burley_eval(d, r) / 0.9963790093708328;
        let sample = [theta, r, 1.0 / pdf.max(1e-8), 0.0];
        if i < 28 {
            out_a[i] = sample;
        } else {
            out_b[i - 28] = sample;
        }
    }
    (out_a, out_b, min_radius.max(0.00001))
}

fn burley_setup(radius: f32, albedo: f32) -> f32 {
    let s = 1.9 - albedo + 3.5 * (albedo - 0.8) * (albedo - 0.8);
    (0.25 / std::f32::consts::PI * radius) / s
}

fn burley_sample(d: f32, x: f32) -> f32 {
    let x = x * 0.9963790093708328;
    let mut r = if x <= 0.9 {
        (x * x * 2.4).exp() - 1.0
    } else {
        15.0
    };
    for _ in 0..10 {
        let exp_r_3 = (-r / 3.0).exp();
        let exp_r = exp_r_3 * exp_r_3 * exp_r_3;
        let f = 1.0 - 0.25 * exp_r - 0.75 * exp_r_3 - x;
        let f_ = 0.25 * exp_r + 0.25 * exp_r_3;
        if f.abs() < 1e-6 || f_ == 0.0 {
            break;
        }
        r = (r - f / f_).max(0.0);
    }
    r * d
}

fn burley_eval(d: f32, r: f32) -> f32 {
    if r >= 16.0 * d {
        return 0.0;
    }
    let exp_r_3 = (-r / (3.0 * d)).exp();
    let exp_r = exp_r_3 * exp_r_3 * exp_r_3;
    (exp_r + exp_r_3) / (8.0 * std::f32::consts::PI * d)
}

/// 参考地板的顶点：位置 + 顶点色。与网格分开布局——网格线不需要 UV，
/// 硬塞进 32 字节的 `Vertex` 只是白白多传一份数据，还得让网格着色器声明一个
/// 用不到的输入。
#[repr(C)]
#[derive(Clone, Copy, Pod, Zeroable)]
struct GridVertex {
    pos: [f32; 3],
    color: [f32; 3],
}

/// 上传到 GPU 的一个分区：索引区间 + 它自己的材质 bind group。
struct GpuPart {
    index_start: u32,
    index_count: u32,
    /// 多个分区共用同一材质时指向同一份 bind group。
    bind: Arc<wgpu::BindGroup>,
    /// 来自哪个网格（显示/隐藏按它过滤）。
    mesh: usize,
    /// 来自哪个场景节点（`KHR_node_visibility` 按它过滤）。
    node: u32,
    /// 透射/体积材质：不提交到不透明 pass，留到折射/散射 pass。
    transmission: bool,
    /// `KHR_materials_scatter`：走独立的扩散预通道/模糊/合成。
    scatter: bool,
    /// glTF `alphaMode: BLEND`：走透明混合 pass。
    alpha_blend: bool,
}

/// 上传到 GPU 的一份场景。
struct GpuScene {
    vertices: wgpu::Buffer,
    indices: wgpu::Buffer,
    parts: Vec<GpuPart>,
    lights: Vec<super::scene::SceneLight>,
    /// 蒙皮矩阵（`jointWorld × inverseBindMatrix`）的 storage buffer。
    /// 一份场景一份，顶点里的关节索引直接指进来。
    bones: wgpu::BindGroup,
    /// 索引总数：分区之外的兜底绘制用（正常情况下分区覆盖全部三角形）。
    index_count: u32,
    /// 各材质的 uniform 缓冲。只为持有生命周期，渲染时不直接读。
    #[allow(dead_code)]
    material_uniforms: Vec<wgpu::Buffer>,
    /// 与 `material_uniforms` 一一对应的材质下标与 CPU 侧副本：
    /// 指针动画每帧只改基色/自发光/UV 变换，写回时不必重建 bind group。
    material_keys: Vec<usize>,
    material_values: Vec<MaterialUniform>,
    /// 顶点缓冲容量，`update_vertices` 越界检查用。
    vertex_capacity: usize,
    /// 当前有效节点可见性；渲染时跳过不可见节点的分区。
    node_visible: Vec<bool>,
    /// 骨骼 storage buffer 本体：bind group 会持有它，但显式留一份引用，
    /// 避免「绑定还在、缓冲先被回收」这类只在特定后端出现的时序问题。
    #[allow(dead_code)]
    bone_buffer: wgpu::Buffer,
    /// 矩阵槽位容量：`update_bones` 写之前必须核对，越界写会被 wgpu 校验层拦住
    /// （发布版则是未定义行为）。
    bone_capacity: usize,
}

/// 骨骼线框：一条 LineList 顶点缓冲。线的**拓扑**（哪两根骨头相连）在载入时
/// 定死，每帧只改端点位置——关节数不会变，缓冲因此可以复用，不必每帧重建。
struct SkeletonLines {
    buffer: wgpu::Buffer,
    /// 每根线两端在矩阵表里的槽位。
    lines: Vec<[u16; 2]>,
    /// 关节标记（十字）的半长，世界单位。载入时按骨架尺寸定一次，之后不再改：
    /// 每帧按当前姿态重算会让标记在播动画时大小抖动。
    marker: f32,
    /// 顶点容量（= lines.len() × 2 + 关节数 × 6）。每帧写回前必须核对。
    capacity: usize,
}

/// 底部时间轴：槽 + 进度两段矩形，顶点全是裁剪空间坐标。
struct Timeline {
    buffer: wgpu::Buffer,
    visible: bool,
}

/// GUI 合成层：把一张整屏 RGBA 位图当纹理贴到画面上。
///
/// 位图由 `ui::render` 用 GDI 画好（中文文字走 GDI 的 `DrawTextW`），这里只负责
/// 上传与合成——**没有任何原生控件**，所以不会被 flip model 的交换链盖住。
struct UiOverlay {
    pipeline: wgpu::RenderPipeline,
    sampler: wgpu::Sampler,
    layout: wgpu::BindGroupLayout,
    /// 当前一帧的位图。`None` 表示这帧没有 UI（窗口最小化或还没画过）。
    frame: Option<UiFrame>,
}

struct UiFrame {
    width: u32,
    height: u32,
    bind: wgpu::BindGroup,
}

/// 渲染器。`surface` 用 `'static`：持有一份 `Arc<Window>` 的克隆，
/// 生命周期与窗口本身一致，比到处传 `&'a Window` 干净。
pub struct Gfx {
    surface: wgpu::Surface<'static>,
    device: wgpu::Device,
    queue: wgpu::Queue,
    config: wgpu::SurfaceConfiguration,
    /// 当前帧是否已经渲染过——窗口最小化时 surface 尺寸为 0，配置会失败，
    /// 这期间跳过渲染而不是每帧报错刷日志。
    configured: bool,
    pipeline: wgpu::RenderPipeline,
    uniforms: wgpu::Buffer,
    bind_group: wgpu::BindGroup,
    /// 材质绑定的布局与「兜底资源」：1×1 白纹理、平法线、黑（自发光）、线性重复采样器。
    /// 没有贴图的材质也照样绑一组，着色器里就不需要按槽位分支。
    material_layout: wgpu::BindGroupLayout,
    white_view: wgpu::TextureView,
    /// 平法线：采样值 (0.5, 0.5, 1) → 切线空间法线 (0, 0, 1)，等于「不扰动」。
    flat_normal_view: wgpu::TextureView,
    /// 纯黑：自发光槽的兜底。
    black_view: wgpu::TextureView,
    sampler: wgpu::Sampler,
    /// 程序化 IBL 贴图（漫反射 / GGX 预过滤 / BRDF LUT）。
    ibl_diffuse: wgpu::Texture,
    ibl_diffuse_view: wgpu::TextureView,
    ibl_specular: wgpu::Texture,
    ibl_specular_view: wgpu::TextureView,
    ibl_brdf: wgpu::Texture,
    ibl_brdf_view: wgpu::TextureView,
    ibl_sampler: wgpu::Sampler,
    /// 默认材质的 bind group：场景没有分区（或分区不完整）时直接用它。
    fallback_bind: wgpu::BindGroup,
    /// 骨骼绑定（group 2）的布局。管线要求 group 2 必须绑上，所以每个场景
    /// 都自带一份绑定（静态资产放一份恒等矩阵），不留「可选绑定」的分支。
    bone_layout: wgpu::BindGroupLayout,
    depth: Option<wgpu::TextureView>,
    /// 不透明场景先画到这张离屏纹理；透射材质在第二遍采样它做屏幕空间折射。
    #[allow(dead_code)]
    scene_color: wgpu::Texture,
    scene_color_view: wgpu::TextureView,
    scene_color_bind: wgpu::BindGroup,
    /// 4x MSAA 颜色/深度目标；resolve 到 `scene_color`。
    msaa_color: wgpu::Texture,
    msaa_color_view: wgpu::TextureView,
    msaa_depth: wgpu::Texture,
    msaa_depth_view: wgpu::TextureView,
    /// 只写深度的单采样 opaque 预通道，供后续透射/叠加层继承。
    opaque_depth_pipeline: wgpu::RenderPipeline,
    scene_sampler: wgpu::Sampler,
    transmission_pipeline: wgpu::RenderPipeline,
    /// `alphaMode: BLEND` 的透明混合管线（不写深度）。
    alpha_pipeline: wgpu::RenderPipeline,
    /// 最终 surface 上的 alpha 混合管线（单采样 + 色调映射）。
    alpha_final_pipeline: wgpu::RenderPipeline,
    /// HDR scene_color -> sRGB surface 的色调映射 blit。
    tonemap_pipeline: wgpu::RenderPipeline,
    /// 透射/散射材质的深度预通道：只写深度，保证颜色阶段每个像素只画最近的一层。
    transmission_depth_pipeline: wgpu::RenderPipeline,
    /// 深度剥离 + 扩散：每层颜色/深度，积分后再做可分离模糊。
    peel_pipeline: wgpu::RenderPipeline,
    peel_depth_layout: wgpu::BindGroupLayout,
    peel_prev_binds: Vec<wgpu::BindGroup>,
    peel_colors: Vec<wgpu::Texture>,
    peel_color_views: Vec<wgpu::TextureView>,
    peel_depths: Vec<wgpu::Texture>,
    peel_depth_views: Vec<wgpu::TextureView>,
    peel_target_depth: wgpu::Texture,
    peel_target_depth_view: wgpu::TextureView,
    peel_zero_depth: wgpu::Texture,
    integrate_pipeline: wgpu::RenderPipeline,
    integrate_layout: wgpu::BindGroupLayout,
    integrate_bind: wgpu::BindGroup,
    integrated: wgpu::Texture,
    integrated_view: wgpu::TextureView,
    scatter_composite_pipeline: wgpu::RenderPipeline,
    blur_pipeline: wgpu::RenderPipeline,
    scatter_a: wgpu::Texture,
    scatter_a_view: wgpu::TextureView,
    scatter_b: wgpu::Texture,
    scatter_b_view: wgpu::TextureView,
    /// 独立散射 framebuffer：前景颜色（alpha = material ID）与深度。
    scatter_front: wgpu::Texture,
    scatter_front_view: wgpu::TextureView,
    scatter_front_depth: wgpu::Texture,
    scatter_front_depth_view: wgpu::TextureView,
    scatter_front_test_depth: wgpu::Texture,
    scatter_front_test_depth_view: wgpu::TextureView,
    scatter_front_pipeline: wgpu::RenderPipeline,
    scatter_blur_layout: wgpu::BindGroupLayout,
    /// 4 个模糊 pass：small-H, small-V, large-H, large-V。
    scatter_blur_binds: [wgpu::BindGroup; 4],
    /// 合成阶段同时绑定场景颜色和最终模糊结果（group 3 的四个入口）。
    composite_layout: wgpu::BindGroupLayout,
    composite_bind: wgpu::BindGroup,
    blur_params: [wgpu::Buffer; 4],
    scene: Option<GpuScene>,
    /// 参考地板：常驻的一条线段缓冲。没有模型的空窗口靠它证明「视口活着」，
    /// 有模型时它就是地面参照，所以一直画、不随 `clear_scene` 消失。
    grid_pipeline: wgpu::RenderPipeline,
    grid_vertices: wgpu::Buffer,
    grid_vertex_count: u32,
    /// 骨骼线框管线：与地板共用着色器，但**忽略深度**（Always）——骨架被模型
    /// 包在身体里，不穿透就永远看不见，那这个功能等于没做。
    skeleton_pipeline: wgpu::RenderPipeline,
    skeleton: Option<SkeletonLines>,
    /// 「正在编辑的部件」高亮框：12 条边，世界坐标，线框画法。
    selection_box: Option<(wgpu::Buffer, u32)>,
    /// 预览里隐藏的网格（只影响显示，不影响导出）。
    hidden_meshes: std::collections::HashSet<usize>,
    skeleton_visible: bool,
    /// 时间轴覆盖层管线与常驻缓冲。
    timeline_pipeline: wgpu::RenderPipeline,
    timeline: Timeline,
    /// GUI 覆盖层（工具条、面板、状态提示的合成）。
    ui: UiOverlay,
}

impl Gfx {
    pub fn new(window: Arc<Window>) -> Result<Self, String> {
        let size = window.inner_size();
        let instance = wgpu::Instance::new(wgpu::InstanceDescriptor {
            backends: wgpu::Backends::PRIMARY,
            ..Default::default()
        });
        let surface = instance
            .create_surface(Arc::clone(&window))
            .map_err(|err| format!("创建 surface 失败：{err}"))?;

        let adapter = pollster::block_on(instance.request_adapter(&wgpu::RequestAdapterOptions {
            power_preference: wgpu::PowerPreference::HighPerformance,
            // 集成显卡也能跑：视口只画一个网格，不需要独立 GPU。
            force_fallback_adapter: false,
            compatible_surface: Some(&surface),
        }))
        .ok_or_else(|| {
            "没有找到可用的图形适配器（GPU 驱动缺失或被禁用）：视口需要一块能跑 D3D12/Vulkan 的显卡。"
                .to_string()
        })?;

        let (device, queue) = pollster::block_on(adapter.request_device(
            &wgpu::DeviceDescriptor {
                label: Some("asset3d-viewport"),
                required_features: wgpu::Features::empty(),
                // 默认 limits 就够：顶点缓冲按 MB 级算，远没到上限。
                required_limits: wgpu::Limits {
                    max_sampled_textures_per_shader_stage: 24,
                    ..wgpu::Limits::default()
                },
                memory_hints: wgpu::MemoryHints::default(),
            },
            None,
        ))
        .map_err(|err| format!("创建 GPU 设备失败：{err}"))?;

        let caps = surface.get_capabilities(&adapter);
        let format = caps
            .formats
            .iter()
            .copied()
            .find(wgpu::TextureFormat::is_srgb)
            .unwrap_or(caps.formats[0]);
        let config = wgpu::SurfaceConfiguration {
            usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
            format,
            width: size.width.max(1),
            height: size.height.max(1),
            present_mode: wgpu::PresentMode::Fifo,
            alpha_mode: caps.alpha_modes[0],
            view_formats: vec![],
            desired_maximum_frame_latency: 2,
        };
        surface.configure(&device, &config);

        let shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-shader"),
            source: wgpu::ShaderSource::Wgsl(SHADER.into()),
        });

        let uniforms = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("asset3d-viewport-uniforms"),
            size: std::mem::size_of::<Uniforms>() as u64,
            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        let bind_group_layout =
            device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
                label: Some("asset3d-viewport-bind-group-layout"),
                entries: &[wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::VERTEX_FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                }],
            });

        let bind_group = device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("asset3d-viewport-bind-group"),
            layout: &bind_group_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: uniforms.as_entire_binding(),
            }],
        });

        // ---- 材质（group 1）：uniform + 六个贴图槽 + 采样器 ----
        //
        // 槽位固定为：1 基色、3 法线、4 打包 ORM、5 金属度、6 粗糙度、7 遮蔽、
        // 8 自发光。缺哪个就绑兜底纹理，着色器只按 `flags` 决定「要不要乘进去」，
        // 不需要可选绑定。
        let texture_entry = |binding: u32| wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        };
        let material_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("asset3d-viewport-material-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Buffer {
                        ty: wgpu::BufferBindingType::Uniform,
                        has_dynamic_offset: false,
                        min_binding_size: None,
                    },
                    count: None,
                },
                texture_entry(1),
                wgpu::BindGroupLayoutEntry {
                    binding: 2,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(3),
                texture_entry(4),
                texture_entry(5),
                texture_entry(6),
                texture_entry(7),
                texture_entry(8),
                texture_entry(9),
                texture_entry(10),
                wgpu::BindGroupLayoutEntry {
                    binding: 11,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 12,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::Cube,
                        multisampled: false,
                    },
                    count: None,
                },
                texture_entry(13),
                wgpu::BindGroupLayoutEntry {
                    binding: 14,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
                texture_entry(15),
                texture_entry(16),
                texture_entry(17),
                texture_entry(18),
                texture_entry(19),
                texture_entry(20),
                texture_entry(21),
                texture_entry(22),
                texture_entry(23),
            ],
        });

        let white_view = create_solid_texture(&device, &queue, "asset3d-viewport-white", [255, 255, 255, 255]);
        // 平法线必须是线性值 (0.5, 0.5, 1)，走 sRGB 会被解成 0.21 —— 法线整体歪掉。
        let flat_normal_view = create_solid_texture(
            &device,
            &queue,
            "asset3d-viewport-flat-normal",
            [128, 128, 255, 255],
        );
        let black_view = create_solid_texture(&device, &queue, "asset3d-viewport-black", [0, 0, 0, 255]);
        let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("asset3d-viewport-sampler"),
            // Repeat：UV 在 0..1 之外时，贴图重复而不是夹边——提花类资产的 UV
            // 常故意超出 1，夹边会出现一条拉长的色带。
            address_mode_u: wgpu::AddressMode::Repeat,
            address_mode_v: wgpu::AddressMode::Repeat,
            address_mode_w: wgpu::AddressMode::Repeat,
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Linear,
            ..Default::default()
        });

        let ibl = super::ibl::create(&device, &queue);

        let fallback_bind = {
            let material = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("asset3d-viewport-fallback-material"),
                contents: bytemuck::bytes_of(&MaterialUniform {
                    // 与第一刀的冷灰蓝一致：没有材质的资产看起来不该和上一版有差别。
                    base_color: [0.62, 0.68, 0.78, 1.0],
                    emissive: [0.0, 0.0, 0.0, 1.0],
                    params: [0.0, 0.85, 1.0, 1.0],
                    flags: [0.0; 4],
                    flags2: [0.0; 4],
                    volume: [0.0, 0.0, 1.5, 0.0],
                    volume2: [0.0; 4],
                    scatter_color: [1.0, 1.0, 1.0, 0.0],
                    attenuation_color: [1.0, 1.0, 1.0, 0.0],
                    specular: [1.0, 1.0, 1.0, 1.0],
                    sheen: [0.0, 0.0, 0.0, 0.0],
                    clearcoat: [0.0, 0.0, 1.0, 0.0],
                    iridescence: [0.0, 1.3, 100.0, 400.0],
                    flags3: [0.0; 4],
                    flags4: [0.0; 4],
                    anisotropy: [0.0, 1.0, 0.0, 0.0],
                    diffuse_transmission: [0.0, 1.0, 1.0, 1.0],
                    retroreflection: [0.0; 4],
                    flags5: [0.0; 4],
                    alpha: [0.0, 0.5, 0.0, 0.0],
                    uv: uv_uniform(&[UvTransform::default(); UV_SLOT_COUNT]),
                }),
                usage: wgpu::BufferUsages::UNIFORM,
            });
            device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("asset3d-viewport-fallback-bind"),
                layout: &material_layout,
                entries: &[
                    wgpu::BindGroupEntry {
                        binding: 0,
                        resource: material.as_entire_binding(),
                    },
                    wgpu::BindGroupEntry {
                        binding: 1,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 2,
                        resource: wgpu::BindingResource::Sampler(&sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 3,
                        resource: wgpu::BindingResource::TextureView(&flat_normal_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 4,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 5,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 6,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 7,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 8,
                        resource: wgpu::BindingResource::TextureView(&black_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 9,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 10,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 11,
                        resource: wgpu::BindingResource::TextureView(&ibl.diffuse_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 12,
                        resource: wgpu::BindingResource::TextureView(&ibl.specular_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 13,
                        resource: wgpu::BindingResource::TextureView(&ibl.brdf_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 14,
                        resource: wgpu::BindingResource::Sampler(&ibl.sampler),
                    },
                    wgpu::BindGroupEntry {
                        binding: 15,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 16,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 17,
                        resource: wgpu::BindingResource::TextureView(&flat_normal_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 18,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 19,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 20,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 21,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 22,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                    wgpu::BindGroupEntry {
                        binding: 23,
                        resource: wgpu::BindingResource::TextureView(&white_view),
                    },
                ],
            })
        };

        // ---- 骨骼（group 2）：只读 storage buffer，顶点着色器按索引取矩阵 ----
        // 为什么是 storage 而不是 uniform：uniform 数组在默认 limits 下只有 64 KiB，
        // 几百根骨头就到顶了；storage 一份 256 MiB 上限，蒙皮资产的天花板高得多。
        let bone_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("asset3d-viewport-bone-layout"),
            entries: &[wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::VERTEX,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Storage { read_only: true },
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            }],
        });
        let layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout, &material_layout, &bone_layout],
            push_constant_ranges: &[],
        });

        let pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-pipeline"),
            layout: Some(&layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                        // UV：偏移量跟着 `Vertex` 的字段顺序走（3+3 个 f32 = 24 字节）。
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 24,
                            shader_location: 2,
                        },
                        // 关节索引：u16×4（WGSL 里读成 vec4<u32>），偏移 32。
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Uint16x4,
                            offset: 32,
                            shader_location: 3,
                        },
                        // 关节权重：f32×4，偏移 40（u16×4 = 8 字节对齐后）。
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 40,
                            shader_location: 4,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                // 双面渲染：资产的 winding 各家不同（FBX 常见 CW），剔除会让人以为
                // 「模型少了一半」。着色器里靠 facing 修正光照。
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::Less,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: MSAA_SAMPLES,
                ..Default::default()
            },
            multiview: None,
            cache: None,
        });

        let grid_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-grid-shader"),
            source: wgpu::ShaderSource::Wgsl(GRID_SHADER.into()),
        });
        // 地板只吃 group 0：单独一份 layout，免得每帧为了「凑齐两组绑定」
        // 白绑一次材质——多绑一次也就多一次状态校验，但没必要。
        let grid_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-grid-layout"),
            bind_group_layouts: &[&bind_group_layout],
            push_constant_ranges: &[],
        });
        // 地面网格：线段，无光照，**不写深度**。写深度的后果是模型贴地的那层三角形
        // 会被网格线「提前占位」打洞（1 米一格的线正好穿过脚底）；只读深度的
        // `LessEqual` 让网格被模型挡住，又不影响后面的模型绘制。
        let grid_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-grid-pipeline"),
            layout: Some(&grid_layout),
            vertex: wgpu::VertexState {
                module: &grid_shader,
                entry_point: "vs_grid",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GridVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &grid_shader,
                entry_point: "fs_grid",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: MSAA_SAMPLES,
                ..Default::default()
            },
            multiview: None,
            cache: None,
        });

        // ---- 骨骼线框 ----
        // 与地板同一套顶点布局/着色器，唯一差别是深度比较用 `Always`：骨架在
        // 蒙皮网格内部，按深度走会被人体整个挡住（那就白做了）。
        let skeleton_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-skeleton-pipeline"),
            layout: Some(&grid_layout),
            vertex: wgpu::VertexState {
                module: &grid_shader,
                entry_point: "vs_grid",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GridVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &grid_shader,
                entry_point: "fs_grid",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::LineList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                // 不写深度：骨架是「叠加显示」的辅助线，不该参与遮挡关系。
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::Always,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        // ---- 时间轴覆盖层 ----
        let overlay_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-overlay-shader"),
            source: wgpu::ShaderSource::Wgsl(OVERLAY_SHADER.into()),
        });
        // 覆盖层不读任何绑定：空 layout，省掉每帧为它绑 group 0。
        let overlay_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-overlay-layout"),
            bind_group_layouts: &[],
            push_constant_ranges: &[],
        });
        let timeline_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-timeline-pipeline"),
            layout: Some(&overlay_layout),
            vertex: wgpu::VertexState {
                module: &overlay_shader,
                entry_point: "vs_overlay",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<GridVertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        // 位置 z 复用成透明度（见 overlay.wgsl）。
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &overlay_shader,
                entry_point: "fs_overlay",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // 槽是半透明的：压在模型上也不该像贴了一块黑板。
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            // 覆盖层完全不参与深度：它永远在最后一层画。
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let timeline_buffer = device.create_buffer(&wgpu::BufferDescriptor {
            label: Some("asset3d-viewport-timeline"),
            size: (TIMELINE_VERTICES * std::mem::size_of::<GridVertex>()) as u64,
            usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            mapped_at_creation: false,
        });

        // ---- GUI 合成层 ----
        let ui_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-ui-shader"),
            source: wgpu::ShaderSource::Wgsl(UI_SHADER.into()),
        });
        let ui_layout = device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
            label: Some("asset3d-viewport-ui-layout"),
            entries: &[
                wgpu::BindGroupLayoutEntry {
                    binding: 0,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Texture {
                        sample_type: wgpu::TextureSampleType::Float { filterable: true },
                        view_dimension: wgpu::TextureViewDimension::D2,
                        multisampled: false,
                    },
                    count: None,
                },
                wgpu::BindGroupLayoutEntry {
                    binding: 1,
                    visibility: wgpu::ShaderStages::FRAGMENT,
                    ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                    count: None,
                },
            ],
        });
        let ui_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-ui-pipeline-layout"),
            bind_group_layouts: &[&ui_layout],
            push_constant_ranges: &[],
        });
        let ui_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-ui-pipeline"),
            layout: Some(&ui_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &ui_shader,
                entry_point: "vs_ui",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                // 顶点由着色器按 vertex_index 生成全屏矩形，不需要顶点缓冲。
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &ui_shader,
                entry_point: "fs_ui",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    // 位图里没有控件的像素 alpha=0，混合后原样透出模型。
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let tonemap_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-tonemap-shader"),
            source: wgpu::ShaderSource::Wgsl(TONEMAP_SHADER.into()),
        });
        let tonemap_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-tonemap-pipeline"),
            layout: Some(&ui_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &tonemap_shader,
                entry_point: "vs_tonemap",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &tonemap_shader,
                entry_point: "fs_tonemap",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });
        let ui_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("asset3d-viewport-ui-sampler"),
            // 位图与屏幕像素一一对应：最近邻就够，还能避免 1px 线被插值糊掉。
            mag_filter: wgpu::FilterMode::Nearest,
            min_filter: wgpu::FilterMode::Nearest,
            mipmap_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });

        // ---- 透射 / 折射：不透明场景先画进离屏纹理 ----
        let scene_sampler = device.create_sampler(&wgpu::SamplerDescriptor {
            label: Some("asset3d-viewport-scene-sampler"),
            mag_filter: wgpu::FilterMode::Linear,
            min_filter: wgpu::FilterMode::Linear,
            mipmap_filter: wgpu::FilterMode::Nearest,
            address_mode_u: wgpu::AddressMode::ClampToEdge,
            address_mode_v: wgpu::AddressMode::ClampToEdge,
            ..Default::default()
        });
        let (scene_color, scene_color_view) = create_scene_color(&device, &config);
        let scene_color_bind =
            create_scene_color_bind(&device, &ui_layout, &scene_color_view, &scene_sampler);
        let (msaa_color, msaa_color_view, msaa_depth, msaa_depth_view) =
            create_msaa_targets(&device, &config);
        let transmission_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-transmission-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout, &material_layout, &bone_layout, &ui_layout],
            push_constant_ranges: &[],
        });
        let alpha_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-alpha-pipeline-layout"),
            bind_group_layouts: &[&bind_group_layout, &material_layout, &bone_layout],
            push_constant_ranges: &[],
        });
        let transmission_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-transmission-pipeline"),
            layout: Some(&transmission_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 24,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Uint16x4,
                            offset: 32,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 40,
                            shader_location: 4,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_transmission",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::REPLACE),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                // 先跑深度预通道写入最近的一层，再按 LessEqual 只画这一层：
                // 否则 ScatteringSkull 的背面/内腔会全部叠上来，出现黑色描边。
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let alpha_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-alpha-pipeline"),
            layout: Some(&alpha_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 24, shader_location: 2 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint16x4, offset: 32, shader_location: 3 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 40, shader_location: 4 },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_alpha",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCENE_FORMAT,
                    blend: Some(wgpu::BlendState {
                        color: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::SrcAlpha,
                            dst_factor: wgpu::BlendFactor::OneMinusSrcAlpha,
                            operation: wgpu::BlendOperation::Add,
                        },
                        // 颜色混合，但 alpha 标记强制为 1，避免破坏 unlit 的
                        // tone-map-skip 标记。
                        alpha: wgpu::BlendComponent {
                            src_factor: wgpu::BlendFactor::One,
                            dst_factor: wgpu::BlendFactor::Zero,
                            operation: wgpu::BlendOperation::Add,
                        },
                    }),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState {
                count: MSAA_SAMPLES,
                ..Default::default()
            },
            multiview: None,
            cache: None,
        });

        let alpha_final_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-alpha-final-pipeline"),
            layout: Some(&alpha_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 24, shader_location: 2 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint16x4, offset: 32, shader_location: 3 },
                        wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 40, shader_location: 4 },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_alpha_final",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format,
                    blend: Some(wgpu::BlendState::ALPHA_BLENDING),
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: false,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let transmission_depth_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("asset3d-viewport-transmission-depth-layout"),
                // 顶点着色器只用到 group0/group2；group1 仍要占位，否则 bone 会
                // 被排到 group1，和 shader 的 `@group(2)` 对不上。
                bind_group_layouts: &[&bind_group_layout, &material_layout, &bone_layout],
                push_constant_ranges: &[],
            });
        let transmission_depth_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("asset3d-viewport-transmission-depth-pipeline"),
                layout: Some(&transmission_depth_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x3,
                                offset: 0,
                                shader_location: 0,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x3,
                                offset: 12,
                                shader_location: 1,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 24,
                                shader_location: 2,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Uint16x4,
                                offset: 32,
                                shader_location: 3,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x4,
                                offset: 40,
                                shader_location: 4,
                            },
                        ],
                    }],
                },
                // 深度-only：不需要片元着色器，也不写颜色。
                fragment: None,
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: true,
                    depth_compare: wgpu::CompareFunction::LessEqual,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            });

        // 单采样深度预通道：与 4x MSAA 颜色 pass 平行，供后续透射/叠加层使用。
        let opaque_depth_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("asset3d-viewport-opaque-depth-pipeline"),
                layout: Some(&transmission_depth_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 24, shader_location: 2 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint16x4, offset: 32, shader_location: 3 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 40, shader_location: 4 },
                        ],
                    }],
                },
                fragment: None,
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: true,
                    depth_compare: wgpu::CompareFunction::Less,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            });

        let scatter_blur_layout = create_scatter_blur_layout(&device);
        let blur_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-blur-shader"),
            source: wgpu::ShaderSource::Wgsl(BLUR_SHADER.into()),
        });
        let blur_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-blur-pipeline-layout"),
            bind_group_layouts: &[&scatter_blur_layout],
            push_constant_ranges: &[],
        });
        let blur_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-blur-pipeline"),
            layout: Some(&blur_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &blur_shader,
                entry_point: "vs_blur",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &blur_shader,
                entry_point: "fs_blur",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCATTER_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let composite_layout = create_composite_layout(&device);
        let scatter_composite_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("asset3d-viewport-scatter-composite-layout"),
                bind_group_layouts: &[
                    &bind_group_layout,
                    &material_layout,
                    &bone_layout,
                    &composite_layout,
                ],
                push_constant_ranges: &[],
            });
        let scatter_composite_pipeline =
            device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
                label: Some("asset3d-viewport-scatter-composite-pipeline"),
                layout: Some(&scatter_composite_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x3,
                                offset: 0,
                                shader_location: 0,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x3,
                                offset: 12,
                                shader_location: 1,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x2,
                                offset: 24,
                                shader_location: 2,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Uint16x4,
                                offset: 32,
                                shader_location: 3,
                            },
                            wgpu::VertexAttribute {
                                format: wgpu::VertexFormat::Float32x4,
                                offset: 40,
                                shader_location: 4,
                            },
                        ],
                    }],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: "fs_scatter_composite",
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[Some(wgpu::ColorTargetState {
                        format,
                        blend: Some(wgpu::BlendState::REPLACE),
                        write_mask: wgpu::ColorWrites::ALL,
                    })],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: false,
                    depth_compare: wgpu::CompareFunction::LessEqual,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            });

        let peel_depth_layout = create_peel_depth_layout(&device);
        let peel_pipeline_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-peel-layout"),
            bind_group_layouts: &[
                &bind_group_layout,
                &material_layout,
                &bone_layout,
                &peel_depth_layout,
            ],
            push_constant_ranges: &[],
        });
        let peel_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-peel-pipeline"),
            layout: Some(&peel_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &shader,
                entry_point: "vs_main",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[wgpu::VertexBufferLayout {
                    array_stride: std::mem::size_of::<Vertex>() as u64,
                    step_mode: wgpu::VertexStepMode::Vertex,
                    attributes: &[
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 0,
                            shader_location: 0,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x3,
                            offset: 12,
                            shader_location: 1,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x2,
                            offset: 24,
                            shader_location: 2,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Uint16x4,
                            offset: 32,
                            shader_location: 3,
                        },
                        wgpu::VertexAttribute {
                            format: wgpu::VertexFormat::Float32x4,
                            offset: 40,
                            shader_location: 4,
                        },
                    ],
                }],
            },
            fragment: Some(wgpu::FragmentState {
                module: &shader,
                entry_point: "fs_scatter_peel",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[
                    Some(wgpu::ColorTargetState {
                        format: SCATTER_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                    Some(wgpu::ColorTargetState {
                        format: SCATTER_DEPTH_FORMAT,
                        blend: None,
                        write_mask: wgpu::ColorWrites::ALL,
                    }),
                ],
            }),
            primitive: wgpu::PrimitiveState {
                topology: wgpu::PrimitiveTopology::TriangleList,
                strip_index_format: None,
                front_face: wgpu::FrontFace::Ccw,
                cull_mode: None,
                unclipped_depth: false,
                polygon_mode: wgpu::PolygonMode::Fill,
                conservative: false,
            },
            depth_stencil: Some(wgpu::DepthStencilState {
                format: DEPTH_FORMAT,
                depth_write_enabled: true,
                depth_compare: wgpu::CompareFunction::LessEqual,
                stencil: wgpu::StencilState::default(),
                bias: wgpu::DepthBiasState::default(),
            }),
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let scatter_front_layout = device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
            label: Some("asset3d-viewport-scatter-front-layout"),
            bind_group_layouts: &[&bind_group_layout, &material_layout, &bone_layout],
            push_constant_ranges: &[],
        });
        let scatter_front_pipeline = device.create_render_pipeline(
            &wgpu::RenderPipelineDescriptor {
                label: Some("asset3d-viewport-scatter-front-pipeline"),
                layout: Some(&scatter_front_layout),
                vertex: wgpu::VertexState {
                    module: &shader,
                    entry_point: "vs_main",
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    buffers: &[wgpu::VertexBufferLayout {
                        array_stride: std::mem::size_of::<Vertex>() as u64,
                        step_mode: wgpu::VertexStepMode::Vertex,
                        attributes: &[
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 0, shader_location: 0 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x3, offset: 12, shader_location: 1 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x2, offset: 24, shader_location: 2 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Uint16x4, offset: 32, shader_location: 3 },
                            wgpu::VertexAttribute { format: wgpu::VertexFormat::Float32x4, offset: 40, shader_location: 4 },
                        ],
                    }],
                },
                fragment: Some(wgpu::FragmentState {
                    module: &shader,
                    entry_point: "fs_scatter_front",
                    compilation_options: wgpu::PipelineCompilationOptions::default(),
                    targets: &[
                        Some(wgpu::ColorTargetState {
                            format: SCENE_FORMAT,
                            blend: None,
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                        Some(wgpu::ColorTargetState {
                            format: SCATTER_DEPTH_FORMAT,
                            blend: None,
                            write_mask: wgpu::ColorWrites::ALL,
                        }),
                    ],
                }),
                primitive: wgpu::PrimitiveState {
                    topology: wgpu::PrimitiveTopology::TriangleList,
                    strip_index_format: None,
                    front_face: wgpu::FrontFace::Ccw,
                    cull_mode: None,
                    unclipped_depth: false,
                    polygon_mode: wgpu::PolygonMode::Fill,
                    conservative: false,
                },
                depth_stencil: Some(wgpu::DepthStencilState {
                    format: DEPTH_FORMAT,
                    depth_write_enabled: true,
                    depth_compare: wgpu::CompareFunction::Less,
                    stencil: wgpu::StencilState::default(),
                    bias: wgpu::DepthBiasState::default(),
                }),
                multisample: wgpu::MultisampleState::default(),
                multiview: None,
                cache: None,
            },
        );

        let integrate_layout = create_integrate_layout(&device);
        let integrate_shader = device.create_shader_module(wgpu::ShaderModuleDescriptor {
            label: Some("asset3d-viewport-integrate-shader"),
            source: wgpu::ShaderSource::Wgsl(INTEGRATE_SHADER.into()),
        });
        let integrate_pipeline_layout =
            device.create_pipeline_layout(&wgpu::PipelineLayoutDescriptor {
                label: Some("asset3d-viewport-integrate-pipeline-layout"),
                bind_group_layouts: &[&integrate_layout],
                push_constant_ranges: &[],
            });
        let integrate_pipeline = device.create_render_pipeline(&wgpu::RenderPipelineDescriptor {
            label: Some("asset3d-viewport-integrate-pipeline"),
            layout: Some(&integrate_pipeline_layout),
            vertex: wgpu::VertexState {
                module: &integrate_shader,
                entry_point: "vs_full",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                buffers: &[],
            },
            fragment: Some(wgpu::FragmentState {
                module: &integrate_shader,
                entry_point: "fs_integrate",
                compilation_options: wgpu::PipelineCompilationOptions::default(),
                targets: &[Some(wgpu::ColorTargetState {
                    format: SCATTER_FORMAT,
                    blend: None,
                    write_mask: wgpu::ColorWrites::ALL,
                })],
            }),
            primitive: wgpu::PrimitiveState::default(),
            depth_stencil: None,
            multisample: wgpu::MultisampleState::default(),
            multiview: None,
            cache: None,
        });

        let grid = reference_grid();
        // 场景侧的顶点是 32 字节的 `Vertex`（带 UV），地板只留位置 + 颜色。
        let packed: Vec<GridVertex> = grid
            .vertices
            .iter()
            .map(|vertex| GridVertex {
                pos: vertex.pos,
                color: vertex.normal,
            })
            .collect();
        let grid_vertex_count = packed.len() as u32;
        let grid_vertices = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
            label: Some("asset3d-viewport-grid-vertices"),
            contents: bytemuck::cast_slice(&packed),
            usage: wgpu::BufferUsages::VERTEX,
        });

        let depth = create_depth(&device, &config);

        let (integrated, integrated_view) =
            create_scatter_target(&device, &config, "asset3d-viewport-scatter-integrated");
        let (scatter_a, scatter_a_view) =
            create_scatter_target(&device, &config, "asset3d-viewport-scatter-a");
        let (scatter_b, scatter_b_view) =
            create_scatter_target(&device, &config, "asset3d-viewport-scatter-b");
        let (peel_target_depth, peel_target_depth_view) =
            create_render_target(&device, &config, "asset3d-viewport-peel-depth", DEPTH_FORMAT);
        let (
            scatter_front,
            scatter_front_view,
            scatter_front_depth,
            scatter_front_depth_view,
            scatter_front_test_depth,
            scatter_front_test_depth_view,
        ) = create_scatter_front_targets(&device, &config);
        let zero_depth = device.create_texture(&wgpu::TextureDescriptor {
            label: Some("asset3d-viewport-peel-zero-depth"),
            size: wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            format: SCATTER_DEPTH_FORMAT,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &zero_depth,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            bytemuck::bytes_of(&1.0f32),
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(4),
                rows_per_image: Some(1),
            },
            wgpu::Extent3d {
                width: 1,
                height: 1,
                depth_or_array_layers: 1,
            },
        );
        let zero_depth_view = zero_depth.create_view(&wgpu::TextureViewDescriptor::default());
        let mut peel_colors = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_color_views = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_depths = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_depth_views = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_prev_binds = Vec::with_capacity(SCATTER_LAYERS);
        for index in 0..SCATTER_LAYERS {
            let (color, color_view) = create_render_target(
                &device,
                &config,
                "asset3d-viewport-peel-color",
                SCATTER_FORMAT,
            );
            let (depth_value, depth_view) = create_render_target(
                &device,
                &config,
                "asset3d-viewport-peel-layer-depth",
                SCATTER_DEPTH_FORMAT,
            );
            let previous = if index == 0 {
                &zero_depth_view
            } else {
                &peel_depth_views[index - 1]
            };
            let prev_bind = device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("asset3d-viewport-peel-prev-bind"),
                layout: &peel_depth_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(previous),
                }],
            });
            peel_colors.push(color);
            peel_color_views.push(color_view);
            peel_depths.push(depth_value);
            peel_depth_views.push(depth_view);
            peel_prev_binds.push(prev_bind);
        }
        let integrate_bind = create_integrate_bind(
            &device,
            &integrate_layout,
            &peel_color_views,
            &peel_depth_views,
            &scene_sampler,
        );

        let width = config.width.max(1) as f32;
        let height = config.height.max(1) as f32;
        let mut blur_params = Vec::with_capacity(4);
        let mut scatter_blur_binds = Vec::with_capacity(4);
        for (index, (texel, radius)) in [
            ([1.0 / width, 0.0], 2.0),
            ([0.0, 1.0 / height], 2.0),
            ([1.0 / width, 0.0], 7.0),
            ([0.0, 1.0 / height], 7.0),
        ]
        .into_iter()
        .enumerate()
        {
            let params = device.create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("asset3d-viewport-blur-params"),
                contents: bytemuck::bytes_of(&BlurParams {
                    texel,
                    radius,
                    _pad: 0.0,
                }),
                usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
            });
            // 0: integrated -> A, 1: A -> B, 2: B -> A, 3: A -> B
            let color = if index == 1 || index == 3 {
                &scatter_a_view
            } else if index == 2 {
                &scatter_b_view
            } else {
                &integrated_view
            };
            let bind = create_scatter_blur_bind(
                &device,
                &scatter_blur_layout,
                color,
                &depth,
                &scene_sampler,
                &params,
            );
            blur_params.push(params);
            scatter_blur_binds.push(bind);
        }
        let scatter_blur_binds: [wgpu::BindGroup; 4] = scatter_blur_binds
            .try_into()
            .expect("四个模糊 bind group");
        let blur_params: [wgpu::Buffer; 4] =
            blur_params.try_into().expect("四个模糊参数缓冲");
        let composite_bind = create_composite_bind(
            &device,
            &composite_layout,
            &scene_color_view,
            &scatter_front_view,
            &scatter_front_depth_view,
            &scene_sampler,
        );

        Ok(Self {
            surface,
            device,
            queue,
            config,
            configured: size.width > 0 && size.height > 0,
            pipeline,
            uniforms,
            bind_group,
            material_layout,
            white_view,
            flat_normal_view,
            black_view,
            sampler,
            ibl_diffuse: ibl.diffuse,
            ibl_diffuse_view: ibl.diffuse_view,
            ibl_specular: ibl.specular,
            ibl_specular_view: ibl.specular_view,
            ibl_brdf: ibl.brdf,
            ibl_brdf_view: ibl.brdf_view,
            ibl_sampler: ibl.sampler,
            fallback_bind,
            bone_layout,
            depth: Some(depth),
            scene_color,
            scene_color_view,
            scene_color_bind,
            msaa_color,
            msaa_color_view,
            msaa_depth,
            msaa_depth_view,
            opaque_depth_pipeline,
            scene_sampler,
            transmission_pipeline,
            alpha_pipeline,
            alpha_final_pipeline,
            tonemap_pipeline,
            transmission_depth_pipeline,
            peel_pipeline,
            peel_depth_layout,
            peel_prev_binds,
            peel_colors,
            peel_color_views,
            peel_depths,
            peel_depth_views,
            peel_target_depth,
            peel_target_depth_view,
            peel_zero_depth: zero_depth,
            integrate_pipeline,
            integrate_layout,
            integrate_bind,
            integrated,
            integrated_view,
            scatter_composite_pipeline,
            blur_pipeline,
            scatter_a,
            scatter_a_view,
            scatter_b,
            scatter_b_view,
            scatter_front,
            scatter_front_view,
            scatter_front_depth,
            scatter_front_depth_view,
            scatter_front_test_depth,
            scatter_front_test_depth_view,
            scatter_front_pipeline,
            scatter_blur_layout,
            scatter_blur_binds,
            composite_layout,
            composite_bind,
            blur_params,
            scene: None,
            grid_pipeline,
            grid_vertices,
            grid_vertex_count,
            skeleton_pipeline,
            skeleton: None,
            selection_box: None,
            hidden_meshes: std::collections::HashSet::new(),
            skeleton_visible: false,
            timeline_pipeline,
            timeline: Timeline {
                buffer: timeline_buffer,
                visible: false,
            },
            ui: UiOverlay {
                pipeline: ui_pipeline,
                sampler: ui_sampler,
                layout: ui_layout,
                frame: None,
            },
        })
    }

    /// 把解析好的场景传上 GPU。旧缓冲在这里被替换，显存跟着最新的资产走。
    ///
    /// 细微处：材质按 `key` 去重。一个资产里 200 个网格共用 3 个材质是常态，
    /// 每个分区各建一份 bind group 会把同一张 2K 贴图上传 200 次——显存直接爆。
    pub fn set_scene(&mut self, scene: &Scene) {
        let vertices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("asset3d-viewport-vertices"),
                contents: bytemuck::cast_slice(&scene.vertices),
                // morph 动画每帧改写位置/法线，必须允许 queue.write_buffer。
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            });
        let indices = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("asset3d-viewport-indices"),
                contents: bytemuck::cast_slice(&scene.indices),
                usage: wgpu::BufferUsages::INDEX,
            });

        // ---- 蒙皮矩阵：一张平铺的 storage buffer ----
        // 没有蒙皮资产时也建一份（1 个恒等矩阵），省掉渲染路径里的 Option 分支。
        // 加 `COPY_DST`：第三刀起这张表每帧随动画改写（`update_bones`）。
        let bone_matrix_count = scene.joint_matrices.len().max(1);
        let bone_buffer = {
            let contents: Vec<[f32; 16]> = if scene.joint_matrices.is_empty() {
                vec![[
                    1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0, 1.0, 0.0, 0.0, 0.0, 0.0,
                    1.0,
                ]]
            } else {
                scene.joint_matrices.clone()
            };
            self.device
                .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                    label: Some("asset3d-viewport-bones"),
                    contents: bytemuck::cast_slice(&contents),
                    usage: wgpu::BufferUsages::STORAGE | wgpu::BufferUsages::COPY_DST,
                })
        };
        let bones = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("asset3d-viewport-bones-bind"),
            layout: &self.bone_layout,
            entries: &[wgpu::BindGroupEntry {
                binding: 0,
                resource: bone_buffer.as_entire_binding(),
            }],
        });

        // bind group 本身不实现 Clone（wgpu 22 的资源句柄都是唯一所有者），
        // 所以共享同一个材质时用 Arc 传引用，而不是复制一份 GPU 资源。
        let mut cache: HashMap<usize, Arc<wgpu::BindGroup>> = HashMap::new();
        let mut material_uniforms: Vec<wgpu::Buffer> = Vec::new();
        let mut material_keys: Vec<usize> = Vec::new();
        let mut material_values: Vec<MaterialUniform> = Vec::new();
        let mut parts: Vec<GpuPart> = Vec::with_capacity(scene.parts.len());
        for part in &scene.parts {
            let bind = match cache.get(&part.material.key) {
                Some(bind) => Arc::clone(bind),
                None => {
                    let material = &part.material;
                    let flag = |present: bool| if present { 1.0 } else { 0.0 };
                    let uniform_value = MaterialUniform {
                        base_color: material.base_color,
                        emissive: [
                            material.emissive[0],
                            material.emissive[1],
                            material.emissive[2],
                            material.emissive_strength,
                        ],
                        params: [
                            material.metallic,
                            material.roughness,
                            material.normal_scale,
                            material.occlusion_strength,
                        ],
                        flags: [
                            flag(material.texture.is_some()),
                            flag(material.normal.is_some()),
                            flag(material.metallic_roughness.is_some()),
                            flag(material.metallic_texture.is_some()),
                        ],
                        flags2: [
                            flag(material.roughness_texture.is_some()),
                            flag(material.occlusion.is_some()),
                            flag(material.emissive_texture.is_some()),
                            flag(material.thickness_texture.is_some()),
                        ],
                        volume: [
                            material.transmission,
                            material.thickness,
                            material.ior,
                            material.dispersion,
                        ],
                        volume2: [
                            material.scatter,
                            material.scatter_anisotropy,
                            material.attenuation_distance,
                            part.material.key as f32 + 1.0,
                        ],
                        scatter_color: [
                            material.scatter_color[0],
                            material.scatter_color[1],
                            material.scatter_color[2],
                            0.0,
                        ],
                        attenuation_color: [
                            material.attenuation_color[0],
                            material.attenuation_color[1],
                            material.attenuation_color[2],
                            0.0,
                        ],
                        specular: [
                            material.specular_factor,
                            material.specular_color[0],
                            material.specular_color[1],
                            material.specular_color[2],
                        ],
                        sheen: [
                            material.sheen_color[0],
                            material.sheen_color[1],
                            material.sheen_color[2],
                            material.sheen_roughness,
                        ],
                        clearcoat: [
                            material.clearcoat_factor,
                            material.clearcoat_roughness,
                            material.clearcoat_normal_scale,
                            0.0,
                        ],
                        iridescence: [
                            material.iridescence_factor,
                            material.iridescence_ior,
                            material.iridescence_thickness_min,
                            material.iridescence_thickness_max,
                        ],
                        flags3: [
                            flag(material.clearcoat_texture.is_some()),
                            flag(material.clearcoat_roughness_texture.is_some()),
                            flag(material.clearcoat_normal.is_some()),
                            flag(material.iridescence_texture.is_some()),
                        ],
                        flags4: [
                            flag(material.iridescence_thickness_texture.is_some()),
                            flag(material.has_emissive_strength),
                            0.0,
                            0.0,
                        ],
                        anisotropy: [
                            material.anisotropy_strength,
                            material.anisotropy_rotation.cos(),
                            material.anisotropy_rotation.sin(),
                            0.0,
                        ],
                        diffuse_transmission: [
                            material.diffuse_transmission_factor,
                            material.diffuse_transmission_color[0],
                            material.diffuse_transmission_color[1],
                            material.diffuse_transmission_color[2],
                        ],
                        retroreflection: [
                            material.retroreflection_factor,
                            0.0,
                            0.0,
                            0.0,
                        ],
                        flags5: [
                            flag(material.anisotropy_texture.is_some()),
                            flag(material.diffuse_transmission_texture.is_some()),
                            flag(material.diffuse_transmission_color_texture.is_some()),
                            flag(material.retroreflection_texture.is_some()),
                        ],
                        alpha: [
                            if material.alpha_mask { 1.0 } else { 0.0 },
                            material.alpha_cutoff,
                            if material.unlit { 1.0 } else { 0.0 },
                            0.0,
                        ],
                        uv: uv_uniform(&material.uv),
                    };
                    let uniform = self
                        .device
                        .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                            label: Some("asset3d-viewport-material"),
                            contents: bytemuck::bytes_of(&uniform_value),
                            // 指针动画会改写基色/UV 变换，必须允许 queue.write_buffer。
                            usage: wgpu::BufferUsages::UNIFORM | wgpu::BufferUsages::COPY_DST,
                        });
                    // 色彩空间按槽位分：颜色类（基色 / 自发光）走 sRGB，数据类
                    // （法线 / ORM / 金属度 / 粗糙度 / 遮蔽）必须是线性纹理，
                    // 否则法线会被 gamma 解成歪的、粗糙度整体偏移。
                    let upload = |image: &Option<Arc<TexImage>>, srgb: bool| {
                        image
                            .as_ref()
                            .map(|image| upload_texture(&self.device, &self.queue, image, srgb))
                    };
                    let base = upload(&material.texture, true);
                    let normal = upload(&material.normal, false);
                    let mr = upload(&material.metallic_roughness, false);
                    let metallic = upload(&material.metallic_texture, false);
                    let roughness = upload(&material.roughness_texture, false);
                    let occlusion = upload(&material.occlusion, false);
                    let emissive = upload(&material.emissive_texture, true);
                    let thickness = upload(&material.thickness_texture, false);
                    let transmission = upload(&material.transmission_texture, false);
                    let clearcoat = upload(&material.clearcoat_texture, false);
                    let clearcoat_roughness =
                        upload(&material.clearcoat_roughness_texture, false);
                    let clearcoat_normal = upload(&material.clearcoat_normal, false);
                    let iridescence = upload(&material.iridescence_texture, false);
                    let iridescence_thickness =
                        upload(&material.iridescence_thickness_texture, false);
                    let anisotropy = upload(&material.anisotropy_texture, false);
                    let diffuse_transmission =
                        upload(&material.diffuse_transmission_texture, false);
                    let diffuse_transmission_color =
                        upload(&material.diffuse_transmission_color_texture, true);
                    let retroreflection = upload(&material.retroreflection_texture, false);
                    // 没贴图就绑兜底：白 × 系数 = 只用系数，平法线 = 不扰动法线，
                    // 黑 = 没有自发光。
                    let base_view = base.as_ref().unwrap_or(&self.white_view);
                    let normal_view = normal.as_ref().unwrap_or(&self.flat_normal_view);
                    let mr_view = mr.as_ref().unwrap_or(&self.white_view);
                    let metallic_view = metallic.as_ref().unwrap_or(&self.white_view);
                    let roughness_view = roughness.as_ref().unwrap_or(&self.white_view);
                    let occlusion_view = occlusion.as_ref().unwrap_or(&self.white_view);
                    let emissive_view = emissive.as_ref().unwrap_or(&self.black_view);
                    let thickness_view = thickness.as_ref().unwrap_or(&self.white_view);
                    let transmission_view = transmission.as_ref().unwrap_or(&self.white_view);
                    let clearcoat_view = clearcoat.as_ref().unwrap_or(&self.white_view);
                    let clearcoat_roughness_view =
                        clearcoat_roughness.as_ref().unwrap_or(&self.white_view);
                    let clearcoat_normal_view =
                        clearcoat_normal.as_ref().unwrap_or(&self.flat_normal_view);
                    let iridescence_view = iridescence.as_ref().unwrap_or(&self.white_view);
                    let iridescence_thickness_view =
                        iridescence_thickness.as_ref().unwrap_or(&self.white_view);
                    let anisotropy_view = anisotropy.as_ref().unwrap_or(&self.white_view);
                    let diffuse_transmission_view =
                        diffuse_transmission.as_ref().unwrap_or(&self.white_view);
                    let diffuse_transmission_color_view =
                        diffuse_transmission_color.as_ref().unwrap_or(&self.white_view);
                    let retroreflection_view =
                        retroreflection.as_ref().unwrap_or(&self.white_view);
                    let bind = Arc::new(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                        // 用材质名做调试标签：抓帧（RenderDoc / PIX）时能直接看出
                        // 哪一段是哪个材质，比 20 个同名 "material-bind" 强。
                        label: Some(if part.material.name.is_empty() {
                            "asset3d-viewport-material-bind"
                        } else {
                            &part.material.name
                        }),
                        layout: &self.material_layout,
                        entries: &[
                            wgpu::BindGroupEntry {
                                binding: 0,
                                resource: uniform.as_entire_binding(),
                            },
                            wgpu::BindGroupEntry {
                                binding: 1,
                                resource: wgpu::BindingResource::TextureView(base_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 2,
                                resource: wgpu::BindingResource::Sampler(&self.sampler),
                            },
                            wgpu::BindGroupEntry {
                                binding: 3,
                                resource: wgpu::BindingResource::TextureView(normal_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 4,
                                resource: wgpu::BindingResource::TextureView(mr_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 5,
                                resource: wgpu::BindingResource::TextureView(metallic_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 6,
                                resource: wgpu::BindingResource::TextureView(roughness_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 7,
                                resource: wgpu::BindingResource::TextureView(occlusion_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 8,
                                resource: wgpu::BindingResource::TextureView(emissive_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 9,
                                resource: wgpu::BindingResource::TextureView(thickness_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 10,
                                resource: wgpu::BindingResource::TextureView(transmission_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 11,
                                resource: wgpu::BindingResource::TextureView(&self.ibl_diffuse_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 12,
                                resource: wgpu::BindingResource::TextureView(&self.ibl_specular_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 13,
                                resource: wgpu::BindingResource::TextureView(&self.ibl_brdf_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 14,
                                resource: wgpu::BindingResource::Sampler(&self.ibl_sampler),
                            },
                            wgpu::BindGroupEntry {
                                binding: 15,
                                resource: wgpu::BindingResource::TextureView(clearcoat_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 16,
                                resource: wgpu::BindingResource::TextureView(clearcoat_roughness_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 17,
                                resource: wgpu::BindingResource::TextureView(clearcoat_normal_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 18,
                                resource: wgpu::BindingResource::TextureView(iridescence_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 19,
                                resource: wgpu::BindingResource::TextureView(iridescence_thickness_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 20,
                                resource: wgpu::BindingResource::TextureView(anisotropy_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 21,
                                resource: wgpu::BindingResource::TextureView(diffuse_transmission_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 22,
                                resource: wgpu::BindingResource::TextureView(diffuse_transmission_color_view),
                            },
                            wgpu::BindGroupEntry {
                                binding: 23,
                                resource: wgpu::BindingResource::TextureView(retroreflection_view),
                            },
                        ],
                    }));
                    cache.insert(part.material.key, Arc::clone(&bind));
                    material_uniforms.push(uniform);
                    material_keys.push(part.material.key);
                    material_values.push(uniform_value);
                    bind
                }
            };
            parts.push(GpuPart {
                index_start: part.index_start,
                index_count: part.index_count,
                bind,
                mesh: part.mesh,
                node: part.node,
                // 透射材质都走这条离屏 pass。厚度/体积是可选增强，不能作为
                // 判定条件：ChronographWatch 的表镜只有 transmissionFactor=1、
                // 没有 KHR_materials_volume，要求 thickness 会把它误画成不透明灰玻璃。
                transmission: part.material.transmission > 0.01,
                scatter: part.material.scatter > 1e-4,
                alpha_blend: part.material.alpha_blend,
            });
        }

        self.scene = Some(GpuScene {
            vertices,            indices,
            parts,
            lights: scene.lights.clone(),
            bones,
            index_count: scene.indices.len() as u32,
            // 缓冲句柄留着：bind group 会自己抓住资源，但保留一份引用能避免
            // 「绑定还在、缓冲先被回收」这种只在特定后端出现的时序问题。
            material_uniforms,
            material_keys,
            material_values,
            vertex_capacity: scene.vertices.len(),
            node_visible: scene.node_visible.clone(),
            bone_buffer,
            bone_capacity: bone_matrix_count,
        });
        // 换资产时骨架必须跟着换：旧线框图连的是旧槽位，留着就是把新模型的
        // 关节按旧拓扑连起来——画面上会出现一根不知所云的斜线。
        self.skeleton = None;
        self.timeline.visible = false;
    }

    pub fn clear_scene(&mut self) {
        self.scene = None;
        self.skeleton = None;
        self.timeline.visible = false;
    }

    /// 上传骨架拓扑与当前姿态的关节位置。
    ///
    /// 线框关着也照样建缓冲：`B` 键要能立刻显示，不该等到「下一次载入资产」才
    /// 有数据。拓扑（哪两根骨头相连）此后固定，每帧只改端点位置。
    pub fn set_skeleton(&mut self, lines: &[[u16; 2]], points: &[Vec3]) {
        if lines.is_empty() || points.is_empty() {
            self.skeleton = None;
            return;
        }
        // 标记尺寸跟骨架大小成比例：按模型量级取，不然大模型看不清、小模型糊一片。
        let marker = joint_marker_size(points);
        let vertices = skeleton_vertices(lines, points, marker);
        let capacity = vertices.len();
        let buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("asset3d-viewport-skeleton"),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX | wgpu::BufferUsages::COPY_DST,
            });
        self.skeleton = Some(SkeletonLines {
            buffer,
            lines: lines.to_vec(),
            marker,
            capacity,
        });
    }

    pub fn set_skeleton_visible(&mut self, visible: bool) {
        self.skeleton_visible = visible;
    }

    /// 设置预览里隐藏的网格集合（空集合 = 全部显示）。只影响绘制，不影响导出。
    pub fn set_hidden_meshes(&mut self, hidden: std::collections::HashSet<usize>) {
        self.hidden_meshes = hidden;
    }

    /// 高亮「正在编辑的部件」：传世界空间 AABB，画一个橙色线框；`None` 清掉。
    ///
    /// 框用骨骼线框同一条管线（深度比较 `Always`）：部件可能被别的几何挡住，
    /// 按深度走就看不见框了，而「指明正在编辑哪一块」正需要它一直可见。
    pub fn set_selection_box(&mut self, bounds: Option<([f32; 3], [f32; 3])>) {
        let Some((min, max)) = bounds else {
            self.selection_box = None;
            return;
        };
        let (min, max) = (Vec3::from_array(min), Vec3::from_array(max));
        let corners = [
            Vec3::new(min.x, min.y, min.z),
            Vec3::new(max.x, min.y, min.z),
            Vec3::new(min.x, max.y, min.z),
            Vec3::new(max.x, max.y, min.z),
            Vec3::new(min.x, min.y, max.z),
            Vec3::new(max.x, min.y, max.z),
            Vec3::new(min.x, max.y, max.z),
            Vec3::new(max.x, max.y, max.z),
        ];
        const EDGES: [(usize, usize); 12] = [
            (0, 1),
            (1, 3),
            (3, 2),
            (2, 0),
            (4, 5),
            (5, 7),
            (7, 6),
            (6, 4),
            (0, 4),
            (1, 5),
            (2, 6),
            (3, 7),
        ];
        const COLOR: [f32; 3] = [1.0, 0.58, 0.18];
        let mut vertices = Vec::with_capacity(EDGES.len() * 2);
        for (a, b) in EDGES {
            vertices.push(GridVertex {
                pos: corners[a].to_array(),
                color: COLOR,
            });
            vertices.push(GridVertex {
                pos: corners[b].to_array(),
                color: COLOR,
            });
        }
        let buffer = self
            .device
            .create_buffer_init(&wgpu::util::BufferInitDescriptor {
                label: Some("asset3d-viewport-selection-box"),
                contents: bytemuck::cast_slice(&vertices),
                usage: wgpu::BufferUsages::VERTEX,
            });
        self.selection_box = Some((buffer, vertices.len() as u32));
    }

    /// 每帧改写蒙皮矩阵。长度必须先核对：`bone_capacity` 是建缓冲时的槽位数，
    /// 越界写会被校验层拦住（发布版则是未定义行为）。
    /// morph 权重变化后重传整份顶点流。样本里的 morph 网格都不大；真遇到
    /// 几十万顶点的资产，CPU 侧改写 + 整块上传会比每帧重建场景便宜。
    pub fn update_vertices(&mut self, vertices: &[Vertex]) {
        let Some(scene) = &self.scene else {
            return;
        };
        if vertices.is_empty() || vertices.len() > scene.vertex_capacity {
            return;
        }
        self.queue
            .write_buffer(&scene.vertices, 0, bytemuck::cast_slice(vertices));
    }

    /// 更新 `KHR_node_visibility` 的逐节点有效可见性。
    pub fn set_node_visibility(&mut self, visible: &[bool]) {
        let Some(scene) = &mut self.scene else {
            return;
        };
        if scene.node_visible.len() == visible.len() {
            scene.node_visible.clone_from_slice(visible);
        } else {
            scene.node_visible = visible.to_vec();
        }
    }

    /// 把指针动画算出的基色 / 自发光 / UV 变换写回材质 uniform。
    ///
    /// 只改动态字段，贴图绑定与其它 PBR 参数保持 `set_scene` 时的值——每帧重建
    /// bind group 会把动画播放变成显存分配风暴。
    pub fn apply_material_states(&mut self, states: &[MaterialState]) {
        let Some(scene) = &mut self.scene else {
            return;
        };
        for (slot, key) in scene.material_keys.iter().enumerate() {
            let Some(state) = states.get(*key) else {
                continue;
            };
            let Some(value) = scene.material_values.get_mut(slot) else {
                continue;
            };
            value.base_color = state.base_color;
            value.emissive = [
                state.emissive[0],
                state.emissive[1],
                state.emissive[2],
                0.0,
            ];
            value.uv = uv_uniform(&state.uv);
            if let Some(buffer) = scene.material_uniforms.get(slot) {
                self.queue
                    .write_buffer(buffer, 0, bytemuck::bytes_of(value));
            }
        }
    }

    pub fn update_bones(&mut self, matrices: &[[f32; 16]]) {
        let Some(scene) = &self.scene else {
            return;
        };
        if matrices.is_empty() || matrices.len() > scene.bone_capacity {
            return;
        }
        self.queue
            .write_buffer(&scene.bone_buffer, 0, bytemuck::cast_slice(matrices));
    }

    /// 每帧改写骨骼端点与关节标记。槽位越界的线退化成一个点（画不出来），不会顺延错位。
    pub fn update_skeleton(&mut self, points: &[Vec3]) {
        let Some(skeleton) = &mut self.skeleton else {
            return;
        };
        let vertices = skeleton_vertices(&skeleton.lines, points, skeleton.marker);
        if vertices.len() != skeleton.capacity {
            return;
        }
        self.queue
            .write_buffer(&skeleton.buffer, 0, bytemuck::cast_slice(&vertices));
    }

    /// 时间轴：`None` 隐藏（没有动画的资产不该出现一条永远 0% 的进度条），
    /// `Some(p)` 按 0..1 填进度。
    pub fn set_timeline(&mut self, progress: Option<f32>) {
        let Some(progress) = progress.filter(|progress| progress.is_finite()) else {
            self.timeline.visible = false;
            return;
        };
        let progress = progress.clamp(0.0, 1.0);
        let mut vertices: Vec<GridVertex> = Vec::with_capacity(TIMELINE_VERTICES);
        // 先槽后进度：进度条盖在槽上，顺序反了就是「走到哪儿都看不见」。
        push_quad(
            &mut vertices,
            TIMELINE_X0,
            TIMELINE_X1,
            TIMELINE_TRACK_COLOR,
            0.45,
        );
        push_quad(
            &mut vertices,
            TIMELINE_X0,
            TIMELINE_X0 + (TIMELINE_X1 - TIMELINE_X0) * progress,
            TIMELINE_FILL_COLOR,
            0.9,
        );
        debug_assert_eq!(vertices.len(), TIMELINE_VERTICES);
        self.queue
            .write_buffer(&self.timeline.buffer, 0, bytemuck::cast_slice(&vertices));
        self.timeline.visible = true;
    }

    /// 上传一屏 UI 位图（RGBA，尺寸须与窗口物理像素一致）。
    ///
    /// 每帧重建纹理而不是 `write_texture` 复用旧纹理：窗口尺寸变了也不用额外处理，
    /// 而且 UI 只在状态变化时才重画（见 `ViewportApp::refresh_ui`），重建成本摊销后
    /// 可以忽略。
    pub fn set_ui_bitmap(&mut self, width: u32, height: u32, rgba: &[u8]) {
        if width == 0 || height == 0 || rgba.len() < (width as usize * height as usize * 4) {
            return;
        }
        let size = wgpu::Extent3d {
            width,
            height,
            depth_or_array_layers: 1,
        };
        let texture = self.device.create_texture(&wgpu::TextureDescriptor {
            label: Some("asset3d-viewport-ui"),
            size,
            mip_level_count: 1,
            sample_count: 1,
            dimension: wgpu::TextureDimension::D2,
            // 位图是 sRGB 字节（GDI 画的颜色就是屏幕色），用 sRGB 格式采样即可。
            format: wgpu::TextureFormat::Rgba8UnormSrgb,
            usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
            view_formats: &[],
        });
        self.queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &texture,
                mip_level: 0,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            rgba,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(width * 4),
                rows_per_image: Some(height),
            },
            size,
        );
        let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
        let bind = self.device.create_bind_group(&wgpu::BindGroupDescriptor {
            label: Some("asset3d-viewport-ui-bind"),
            layout: &self.ui.layout,
            entries: &[
                wgpu::BindGroupEntry {
                    binding: 0,
                    resource: wgpu::BindingResource::TextureView(&view),
                },
                wgpu::BindGroupEntry {
                    binding: 1,
                    resource: wgpu::BindingResource::Sampler(&self.ui.sampler),
                },
            ],
        });
        self.ui.frame = Some(UiFrame {
            width,
            height,
            bind,
        });
    }

    /// 撤掉 UI 合成层（窗口最小化时没必要再贴一张看不见的图）。
    pub fn clear_ui(&mut self) {
        self.ui.frame = None;
    }

    /// 当前交换链的物理像素尺寸。
    pub fn size(&self) -> (u32, u32) {
        (self.config.width, self.config.height)
    }

    /// 把屏幕像素坐标映射成时间轴进度。
    ///
    /// 时间轴的几何常量就在本文件里（`TIMELINE_*`），所以换算也放这里——否则上层
    /// 得自己抄一份裁剪坐标公式，写歪了就成了「看得见点不着」。
    /// 纵向只要落在槽的带高内即可，横向夹到 0..1（拖出两端就等于拖到底）。
    pub fn timeline_progress_at(&self, x: f32, y: f32) -> Option<f32> {
        let (width, height) = self.size();
        if width == 0 || height == 0 {
            return None;
        }
        // 屏幕像素 → 裁剪空间（y 轴朝下，所以要翻）。
        let nx = x / width as f32 * 2.0 - 1.0;
        let ny = 1.0 - y / height as f32 * 2.0;
        if ny < TIMELINE_Y0 || ny > TIMELINE_Y1 {
            return None;
        }
        let progress = (nx - TIMELINE_X0) / (TIMELINE_X1 - TIMELINE_X0);
        Some(progress.clamp(0.0, 1.0))
    }

    /// 窗口尺寸变化。宽或高归零（最小化）时不重配，留给下一次有效的 resize。
    pub fn resize(&mut self, size: PhysicalSize<u32>) {
        if size.width == 0 || size.height == 0 {
            self.configured = false;
            return;
        }
        self.config.width = size.width;
        self.config.height = size.height;
        self.surface.configure(&self.device, &self.config);
        // 深度缓冲必须跟着 surface 一起重建，否则大小不一致会直接 panic。
        self.depth = Some(create_depth(&self.device, &self.config));
        let (texture, view) = create_scene_color(&self.device, &self.config);
        self.scene_color = texture;
        self.scene_color_view = view;
        self.scene_color_bind = create_scene_color_bind(
            &self.device,
            &self.ui.layout,
            &self.scene_color_view,
            &self.scene_sampler,
        );
        let (msaa_color, msaa_color_view, msaa_depth, msaa_depth_view) =
            create_msaa_targets(&self.device, &self.config);
        self.msaa_color = msaa_color;
        self.msaa_color_view = msaa_color_view;
        self.msaa_depth = msaa_depth;
        self.msaa_depth_view = msaa_depth_view;

        let (integrated, integrated_view) =
            create_scatter_target(&self.device, &self.config, "asset3d-viewport-scatter-integrated");
        let (a, a_view) =
            create_scatter_target(&self.device, &self.config, "asset3d-viewport-scatter-a");
        let (b, b_view) =
            create_scatter_target(&self.device, &self.config, "asset3d-viewport-scatter-b");
        self.integrated = integrated;
        self.integrated_view = integrated_view;
        self.scatter_a = a;
        self.scatter_a_view = a_view;
        self.scatter_b = b;
        self.scatter_b_view = b_view;
        let (
            scatter_front,
            scatter_front_view,
            scatter_front_depth,
            scatter_front_depth_view,
            scatter_front_test_depth,
            scatter_front_test_depth_view,
        ) = create_scatter_front_targets(&self.device, &self.config);
        self.scatter_front = scatter_front;
        self.scatter_front_view = scatter_front_view;
        self.scatter_front_depth = scatter_front_depth;
        self.scatter_front_depth_view = scatter_front_depth_view;
        self.scatter_front_test_depth = scatter_front_test_depth;
        self.scatter_front_test_depth_view = scatter_front_test_depth_view;

        let (peel_target_depth, peel_target_depth_view) = create_render_target(
            &self.device,
            &self.config,
            "asset3d-viewport-peel-depth",
            DEPTH_FORMAT,
        );
        self.peel_target_depth = peel_target_depth;
        self.peel_target_depth_view = peel_target_depth_view;
        let zero_view = self
            .peel_zero_depth
            .create_view(&wgpu::TextureViewDescriptor::default());
        let mut peel_colors = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_color_views = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_depths = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_depth_views = Vec::with_capacity(SCATTER_LAYERS);
        let mut peel_prev_binds = Vec::with_capacity(SCATTER_LAYERS);
        for index in 0..SCATTER_LAYERS {
            let (color, color_view) = create_render_target(
                &self.device,
                &self.config,
                "asset3d-viewport-peel-color",
                SCATTER_FORMAT,
            );
            let (depth_value, depth_view) = create_render_target(
                &self.device,
                &self.config,
                "asset3d-viewport-peel-layer-depth",
                SCATTER_DEPTH_FORMAT,
            );
            let previous = if index == 0 {
                &zero_view
            } else {
                &peel_depth_views[index - 1]
            };
            peel_prev_binds.push(self.device.create_bind_group(&wgpu::BindGroupDescriptor {
                label: Some("asset3d-viewport-peel-prev-bind"),
                layout: &self.peel_depth_layout,
                entries: &[wgpu::BindGroupEntry {
                    binding: 4,
                    resource: wgpu::BindingResource::TextureView(previous),
                }],
            }));
            peel_colors.push(color);
            peel_color_views.push(color_view);
            peel_depths.push(depth_value);
            peel_depth_views.push(depth_view);
        }
        self.integrate_bind = create_integrate_bind(
            &self.device,
            &self.integrate_layout,
            &peel_color_views,
            &peel_depth_views,
            &self.scene_sampler,
        );
        self.peel_colors = peel_colors;
        self.peel_color_views = peel_color_views;
        self.peel_depths = peel_depths;
        self.peel_depth_views = peel_depth_views;
        self.peel_prev_binds = peel_prev_binds;

        let width = self.config.width.max(1) as f32;
        let height = self.config.height.max(1) as f32;
        let values = [
            ([1.0 / width, 0.0], 2.0, 0usize, 0usize),
            ([0.0, 1.0 / height], 2.0, 1usize, 1usize),
            ([1.0 / width, 0.0], 7.0, 2usize, 2usize),
            ([0.0, 1.0 / height], 7.0, 3usize, 3usize),
        ];
        let depth = self.depth.as_ref().expect("resize 后深度缓冲已重建");
        let mut binds = Vec::with_capacity(4);
        for (texel, radius, bind_index, _) in values {
            self.queue.write_buffer(
                &self.blur_params[bind_index],
                0,
                bytemuck::bytes_of(&BlurParams {
                    texel,
                    radius,
                    _pad: 0.0,
                }),
            );
            let color = if bind_index == 0 {
                &self.integrated_view
            } else if bind_index == 1 || bind_index == 3 {
                &self.scatter_a_view
            } else {
                &self.scatter_b_view
            };
            binds.push(create_scatter_blur_bind(
                &self.device,
                &self.scatter_blur_layout,
                color,
                depth,
                &self.scene_sampler,
                &self.blur_params[bind_index],
            ));
        }
        self.scatter_blur_binds = binds.try_into().expect("四个模糊 bind group");
        self.composite_bind = create_composite_bind(
            &self.device,
            &self.composite_layout,
            &self.scene_color_view,
            &self.scatter_front_view,
            &self.scatter_front_depth_view,
            &self.scene_sampler,
        );
        self.configured = true;
    }

    /// 画一帧。返回 `Err` 表示这一帧没画成——调用方只记日志，不重试，
    /// 下一次 `request_redraw` 会自然再试。
    pub fn render(
        &mut self,
        camera: &Orbit,
        light_position: [f32; 3],
        light_intensity: f32,
    ) -> Result<(), String> {
        if !self.configured {
            return Ok(());
        }
        let clear_scene = if self.scene.as_ref().is_some_and(|scene| {
            scene
                .parts
                .iter()
                .any(|part| part.transmission && !part.scatter)
        }) {
            // 纯透射资产用亮底，玻璃才看得出形状；散射体按参考截图用暗底。
            CLEAR_TRANSMISSION
        } else {
            CLEAR
        };
        let frame = match self.surface.get_current_texture() {
            Ok(frame) => frame,
            Err(wgpu::SurfaceError::Lost | wgpu::SurfaceError::Outdated) => {
                // surface 与窗口脱钩（拔显示器、改缩放）：重配一次即可。
                self.surface.configure(&self.device, &self.config);
                return Ok(());
            }
            Err(wgpu::SurfaceError::Timeout) => return Ok(()),
            Err(wgpu::SurfaceError::OutOfMemory) => {
                return Err("显存不足：关掉其他 3D 程序后重开视口。".to_string());
            }
        };
        let view = frame
            .texture
            .create_view(&wgpu::TextureViewDescriptor::default());

        let aspect = self.config.width as f32 / self.config.height.max(1) as f32;
        let fallback = Vec3::new(LIGHT[0], LIGHT[1], LIGHT[2]).normalize_or_zero();
        let mut light_dir = Vec3::from_array(light_position).normalize_or_zero();
        if light_dir.length_squared() < 0.5 {
            light_dir = fallback;
        }
        let mut point_lights = [PointLightUniform::zeroed(); MAX_POINT_LIGHTS];
        let mut point_count = 0usize;
        if let Some(scene) = &self.scene {
            for light in scene
                .lights
                .iter()
                .filter(|light| {
                    scene
                        .node_visible
                        .get(light.node as usize)
                        .copied()
                        .unwrap_or(true)
                })
                .take(MAX_POINT_LIGHTS)
            {
                point_lights[point_count].position_range = [
                    light.position.x,
                    light.position.y,
                    light.position.z,
                    light.range,
                ];
                point_lights[point_count].color_intensity = [
                    light.color.x * light.intensity,
                    light.color.y * light.intensity,
                    light.color.z * light.intensity,
                    0.0,
                ];
                if light.spot {
                    let inner = light.inner_cone.cos().clamp(-1.0, 1.0);
                    let outer = light.outer_cone.cos().clamp(-1.0, 1.0);
                    point_lights[point_count].direction_inner = [
                        light.direction.x,
                        light.direction.y,
                        light.direction.z,
                        inner,
                    ];
                    point_lights[point_count].outer_cone = [outer, 0.0, 0.0, 0.0];
                } else {
                    point_lights[point_count].direction_inner = [0.0, 0.0, 0.0, 2.0];
                    point_lights[point_count].outer_cone = [0.0; 4];
                }
                point_count += 1;
            }
        }
        let view_proj = camera.view_proj(aspect);
        let (scatter_samples_a, scatter_samples_b, scatter_min_radius) = scatter_samples();
        let uniforms = Uniforms {
            view_proj: view_proj.to_cols_array_2d(),
            light: [light_dir.x, light_dir.y, light_dir.z, light_intensity],
            camera_pos: {
                let eye = camera.eye();
                [eye.x, eye.y, eye.z, 1.0]
            },
            point_count: [point_count as f32, 0.0, 0.0, 0.0],
            point_lights,
            inv_view_proj: view_proj.inverse().to_cols_array_2d(),
            scatter_params: [scatter_min_radius, 0.0, 0.0, 0.0],
            scatter_samples_a,
            scatter_samples_b,
        };
        self.queue
            .write_buffer(&self.uniforms, 0, bytemuck::bytes_of(&uniforms));

        let mut encoder = self
            .device
            .create_command_encoder(&wgpu::CommandEncoderDescriptor {
                label: Some("asset3d-viewport-frame"),
            });
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-opaque-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.msaa_color_view,
                    resolve_target: Some(&self.scene_color_view),
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(clear_scene),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.msaa_depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            // 先画地板再画模型：地板不写深度，顺序上放前面才能让模型正常遮挡它。
            if self.grid_vertex_count > 0 {
                pass.set_pipeline(&self.grid_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, self.grid_vertices.slice(..));
                pass.draw(0..self.grid_vertex_count, 0..1);
            }
            if let Some(scene) = &self.scene {
                pass.set_pipeline(&self.pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                // group 2 是蒙皮矩阵：静态场景绑的是一份恒等矩阵占位，
                // 着色器按权重为 0 走静态分支，读都读不到它。
                pass.set_bind_group(2, &scene.bones, &[]);
                pass.set_vertex_buffer(0, scene.vertices.slice(..));
                pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                if scene.parts.is_empty() {
                    // 兜底：`scene::merge` 保证有三角形就至少一个分区，这条分支只是
                    // 防「将来改坏了 → 整块黑屏」的保险丝。
                    pass.set_bind_group(1, &self.fallback_bind, &[]);
                    pass.draw_indexed(0..scene.index_count, 0, 0..1);
                } else {
                    // 一个分区一个 draw call：换材质只换 bind group，不重建管线、
                    // 不重传缓冲。几十个材质的资产也就是几十次切换，肉眼无感。
                    for part in &scene.parts {
                        if part.transmission
                            || part.alpha_blend
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
                // alphaMode: BLEND 先合进 scene_color，透射采样才能看到符号；
                // 最终 pass 还会再画一次，处理符号位于宝石前方的情况。
                if scene.parts.iter().any(|part| part.alpha_blend) {
                    pass.set_pipeline(&self.alpha_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(2, &scene.bones, &[]);
                    pass.set_vertex_buffer(0, scene.vertices.slice(..));
                    pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for part in &scene.parts {
                        if !part.alpha_blend
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
            }
            // 时间轴与骨骼线框不在这一遍画：它们属于“屏幕叠加”，要压在不透明
            // 场景之上而不是被折射进 scene_color。
        }
        // 单采样深度预通道：4x MSAA 颜色不能直接复制深度，后面透射/叠加层
        // 需要一张单采样深度，这里用不透明几何再写一次（不画颜色，成本可控）。
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-opaque-depth-pass"),
                color_attachments: &[],
                depth_stencil_attachment: self.depth.as_ref().map(|depth| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view: depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(scene) = &self.scene {
                pass.set_pipeline(&self.opaque_depth_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_bind_group(2, &scene.bones, &[]);
                pass.set_vertex_buffer(0, scene.vertices.slice(..));
                pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                for part in &scene.parts {
                    if part.transmission
                        || part.alpha_blend
                        || self.hidden_meshes.contains(&part.mesh)
                        || !scene
                            .node_visible
                            .get(part.node as usize)
                            .copied()
                            .unwrap_or(true)
                    {
                        continue;
                    }
                    pass.set_bind_group(1, part.bind.as_ref(), &[]);
                    pass.draw_indexed(
                        part.index_start..part.index_start + part.index_count,
                        0,
                        0..1,
                    );
                }
            }
        }
        // 透射/散射材质的深度预通道：只写深度，不写颜色。头骨的背面与内腔很多，
        // 不先定深度会在颜色阶段全部叠加，出现黑色描边。
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-transmission-depth-pass"),
                color_attachments: &[],
                depth_stencil_attachment: self.depth.as_ref().map(|depth| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view: depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(scene) = &self.scene {
                let has_transmission = scene.parts.iter().any(|part| part.transmission);
                if has_transmission {
                    pass.set_pipeline(&self.transmission_depth_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(2, &scene.bones, &[]);
                    pass.set_vertex_buffer(0, scene.vertices.slice(..));
                    pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for part in &scene.parts {
                        if !part.transmission
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        // 顶点阶段用不到，但管线布局占位 group1；wgpu 要求设置。
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
            }
        }
        // 4 层深度剥离：每层把“上一层之后最近的一层”画进独立颜色/深度目标。
        if self
            .scene
            .as_ref()
            .is_some_and(|scene| scene.parts.iter().any(|part| part.scatter))
        {
            for layer in 0..SCATTER_LAYERS {
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("asset3d-viewport-scatter-peel-pass"),
                    color_attachments: &[
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.peel_color_views[layer],
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color {
                                    r: 0.0,
                                    g: 0.0,
                                    b: 0.0,
                                    a: 0.0,
                                }),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                        Some(wgpu::RenderPassColorAttachment {
                            view: &self.peel_depth_views[layer],
                            resolve_target: None,
                            ops: wgpu::Operations {
                                load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                                store: wgpu::StoreOp::Store,
                            },
                        }),
                    ],
                    depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                        view: &self.peel_target_depth_view,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Clear(1.0),
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }),
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                if let Some(scene) = &self.scene {
                    pass.set_pipeline(&self.peel_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(2, &scene.bones, &[]);
                    pass.set_bind_group(3, &self.peel_prev_binds[layer], &[]);
                    pass.set_vertex_buffer(0, scene.vertices.slice(..));
                    pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for part in &scene.parts {
                        if !part.scatter
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
            }

            // 4 层颜色/深度 -> 单张散射颜色（厚体衰减 + 多层加权）。
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-scatter-integrate-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &self.integrated_view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.integrate_pipeline);
            pass.set_bind_group(0, &self.integrate_bind, &[]);
            pass.draw(0..3, 0..1);
        }
        // 4 个可分离模糊 pass：integrated -> A -> B -> A -> B，两个尺度。
        if self
            .scene
            .as_ref()
            .is_some_and(|scene| scene.parts.iter().any(|part| part.scatter))
        {
            for (index, bind) in self.scatter_blur_binds.iter().enumerate() {
                let target = if index % 2 == 0 {
                    &self.scatter_a_view
                } else {
                    &self.scatter_b_view
                };
                let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                    label: Some("asset3d-viewport-scatter-blur-pass"),
                    color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                        view: target,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color {
                                r: 0.0,
                                g: 0.0,
                                b: 0.0,
                                a: 0.0,
                            }),
                            store: wgpu::StoreOp::Store,
                        },
                    })],
                    depth_stencil_attachment: None,
                    timestamp_writes: None,
                    occlusion_query_set: None,
                });
                pass.set_pipeline(&self.blur_pipeline);
                pass.set_bind_group(0, bind, &[]);
                pass.draw(0..3, 0..1);
            }
        }
        // 参考 scatter.frag 的独立散射 framebuffer：前景颜色（alpha=material ID）
        // 与深度，供 Burley 屏幕空间多重散射使用。
        if self
            .scene
            .as_ref()
            .is_some_and(|scene| scene.parts.iter().any(|part| part.scatter))
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-scatter-front-pass"),
                color_attachments: &[
                    Some(wgpu::RenderPassColorAttachment {
                        view: &self.scatter_front_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                    Some(wgpu::RenderPassColorAttachment {
                        view: &self.scatter_front_depth_view,
                        resolve_target: None,
                        ops: wgpu::Operations {
                            load: wgpu::LoadOp::Clear(wgpu::Color::TRANSPARENT),
                            store: wgpu::StoreOp::Store,
                        },
                    }),
                ],
                depth_stencil_attachment: Some(wgpu::RenderPassDepthStencilAttachment {
                    view: &self.scatter_front_test_depth_view,
                    depth_ops: Some(wgpu::Operations {
                        load: wgpu::LoadOp::Clear(1.0),
                        store: wgpu::StoreOp::Store,
                    }),
                    stencil_ops: None,
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(scene) = &self.scene {
                pass.set_pipeline(&self.scatter_front_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_bind_group(2, &scene.bones, &[]);
                pass.set_vertex_buffer(0, scene.vertices.slice(..));
                pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                for part in &scene.parts {
                    if !part.scatter
                        || self.hidden_meshes.contains(&part.mesh)
                        || !scene
                            .node_visible
                            .get(part.node as usize)
                            .copied()
                            .unwrap_or(true)
                    {
                        continue;
                    }
                    pass.set_bind_group(1, part.bind.as_ref(), &[]);
                    pass.draw_indexed(
                        part.index_start..part.index_start + part.index_count,
                        0,
                        0..1,
                    );
                }
            }
        }
        // 把离屏不透明场景贴回交换链；透射材质随后采样这张纹理做折射。
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-blit-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Clear(CLEAR),
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.tonemap_pipeline);
            pass.set_bind_group(0, &self.scene_color_bind, &[]);
            pass.draw(0..6, 0..1);
        }
        // 透射/折射 + 骨骼线框 + 选中框：统一在 surface 上画，深度从离屏 pass 继承。
        {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-transmission-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: self.depth.as_ref().map(|depth| {
                    wgpu::RenderPassDepthStencilAttachment {
                        view: depth,
                        depth_ops: Some(wgpu::Operations {
                            load: wgpu::LoadOp::Load,
                            store: wgpu::StoreOp::Store,
                        }),
                        stencil_ops: None,
                    }
                }),
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            if let Some(scene) = &self.scene {
                let has_transmission = scene
                    .parts
                    .iter()
                    .any(|part| part.transmission && !part.scatter);
                if has_transmission {
                    pass.set_pipeline(&self.transmission_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(2, &scene.bones, &[]);
                    pass.set_bind_group(3, &self.scene_color_bind, &[]);
                    pass.set_vertex_buffer(0, scene.vertices.slice(..));
                    pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for part in &scene.parts {
                        if !part.transmission
                            || part.scatter
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
            }
            // alphaMode: BLEND：不写深度、源 alpha 混合，画在不透明场景之后。
            if let Some(scene) = &self.scene {
                let has_alpha = scene.parts.iter().any(|part| part.alpha_blend);
                if has_alpha {
                    pass.set_pipeline(&self.alpha_final_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(2, &scene.bones, &[]);
                    pass.set_vertex_buffer(0, scene.vertices.slice(..));
                    pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for part in &scene.parts {
                        if !part.alpha_blend
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
            }
            if let Some(scene) = &self.scene {
                let has_scatter = scene.parts.iter().any(|part| part.scatter);
                if has_scatter {
                    pass.set_pipeline(&self.scatter_composite_pipeline);
                    pass.set_bind_group(0, &self.bind_group, &[]);
                    pass.set_bind_group(2, &scene.bones, &[]);
                    pass.set_bind_group(3, &self.composite_bind, &[]);
                    pass.set_vertex_buffer(0, scene.vertices.slice(..));
                    pass.set_index_buffer(scene.indices.slice(..), wgpu::IndexFormat::Uint32);
                    for part in &scene.parts {
                        if !part.scatter
                            || self.hidden_meshes.contains(&part.mesh)
                            || !scene
                                .node_visible
                                .get(part.node as usize)
                                .copied()
                                .unwrap_or(true)
                        {
                            continue;
                        }
                        pass.set_bind_group(1, part.bind.as_ref(), &[]);
                        pass.draw_indexed(
                            part.index_start..part.index_start + part.index_count,
                            0,
                            0..1,
                        );
                    }
                }
            }
            if self.skeleton_visible {
                if let Some(skeleton) = &self.skeleton {
                    if skeleton.capacity > 0 {
                        pass.set_pipeline(&self.skeleton_pipeline);
                        pass.set_bind_group(0, &self.bind_group, &[]);
                        pass.set_vertex_buffer(0, skeleton.buffer.slice(..));
                        pass.draw(0..skeleton.capacity as u32, 0..1);
                    }
                }
            }
            if let Some((buffer, count)) = &self.selection_box {
                pass.set_pipeline(&self.skeleton_pipeline);
                pass.set_bind_group(0, &self.bind_group, &[]);
                pass.set_vertex_buffer(0, buffer.slice(..));
                pass.draw(0..*count, 0..1);
            }
        }
        // 覆盖层单独一个 pass：`LoadOp::Load` 保住上一段画好的模型与骨架，不 Clear。
        if self.timeline.visible {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-timeline-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.timeline_pipeline);
            pass.set_vertex_buffer(0, self.timeline.buffer.slice(..));
            pass.draw(0..TIMELINE_VERTICES as u32, 0..1);
        }
        // GUI 层最后画：工具条要压住一切，包括时间轴与模型。同样 `LoadOp::Load`。
        // 顶点由 `ui.wgsl` 按 vertex_index 现算（全屏矩形两个三角形 = 6 个顶点）。
        if let Some(frame) = &self.ui.frame {
            let mut pass = encoder.begin_render_pass(&wgpu::RenderPassDescriptor {
                label: Some("asset3d-viewport-ui-pass"),
                color_attachments: &[Some(wgpu::RenderPassColorAttachment {
                    view: &view,
                    resolve_target: None,
                    ops: wgpu::Operations {
                        load: wgpu::LoadOp::Load,
                        store: wgpu::StoreOp::Store,
                    },
                })],
                depth_stencil_attachment: None,
                timestamp_writes: None,
                occlusion_query_set: None,
            });
            pass.set_pipeline(&self.ui.pipeline);
            pass.set_bind_group(0, &frame.bind, &[]);
            pass.draw(0..6, 0..1);
            let _ = (frame.width, frame.height);
        }
        self.queue.submit(Some(encoder.finish()));
        frame.present();
        Ok(())
    }
}

/// 把「关节槽位对」铺成 LineList 顶点，再给每个关节补一个三轴十字标记。
///
/// 槽位越界的线两端都落在原点（退化），而不是顺延去取下一根——那样画面上的连线
/// 会整体错位，比不画更误导。
///
/// 顶点排布固定为「先全部连线，再全部标记」：调用方每帧按同样的顺序重算，长度
/// 只由 `lines.len()` 与 `points.len()` 决定，所以缓冲能复用；关节数变了长度就
/// 对不上，调用方据此跳过写回，不会把旧缓冲写串。
fn skeleton_vertices(lines: &[[u16; 2]], points: &[Vec3], marker: f32) -> Vec<GridVertex> {
    let mut vertices = Vec::with_capacity(lines.len() * 2 + points.len() * 6);
    for [from, to] in lines {
        let from = points.get(*from as usize).copied().unwrap_or(Vec3::ZERO);
        let to = points.get(*to as usize).copied().unwrap_or(Vec3::ZERO);
        vertices.push(GridVertex {
            pos: from.to_array(),
            color: BONE_COLOR_FROM,
        });
        vertices.push(GridVertex {
            pos: to.to_array(),
            color: BONE_COLOR_TO,
        });
    }
    // 关节标记：每个关节画 X / Y / Z 三段短线组成的十字。用线而不是实心球，
    // 是因为这条管线只有 LineList 拓扑，而十字已经足够在地板上看出「这里有个关节」。
    let half = marker.max(0.0);
    if half > 0.0 {
        for point in points {
            // 非有限坐标退到原点而不是跳过：标记数必须与关节数严格对应，否则
            // 每帧顶点数会随姿态变化，缓冲容量对不上就只能整段不更新。
            let point = if point.is_finite() { *point } else { Vec3::ZERO };
            for axis in 0..3 {
                let mut offset = Vec3::ZERO;
                offset[axis] = half;
                vertices.push(GridVertex {
                    pos: (point - offset).to_array(),
                    color: BONE_JOINT_COLOR,
                });
                vertices.push(GridVertex {
                    pos: (point + offset).to_array(),
                    color: BONE_JOINT_COLOR,
                });
            }
        }
    }
    vertices
}

/// 关节十字的半长：按骨架包围盒最大边长取 3%，并给一个下限，免得退化骨架
/// （所有关节重合）把标记画成看不见的点。
fn joint_marker_size(points: &[Vec3]) -> f32 {
    let mut min = Vec3::splat(f32::INFINITY);
    let mut max = Vec3::splat(f32::NEG_INFINITY);
    let mut seen = false;
    for point in points {
        if !point.is_finite() {
            continue;
        }
        min = min.min(*point);
        max = max.max(*point);
        seen = true;
    }
    if !seen {
        return 0.02;
    }
    let extent = (max - min).max_element();
    if !extent.is_finite() || extent <= 1e-6 {
        0.02
    } else {
        extent * 0.03
    }
}

/// 屏幕空间的一块矩形（两个三角形）。`alpha` 借用位置向量的 z 分量传进着色器。
fn push_quad(out: &mut Vec<GridVertex>, x0: f32, x1: f32, color: [f32; 3], alpha: f32) {
    let corner = |x: f32, y: f32| GridVertex {
        pos: [x, y, alpha],
        color,
    };
    let (y0, y1) = (TIMELINE_Y0, TIMELINE_Y1);
    out.extend_from_slice(&[
        corner(x0, y0),
        corner(x1, y0),
        corner(x1, y1),
        corner(x0, y0),
        corner(x1, y1),
        corner(x0, y1),
    ]);
}

/// 上传一张解码好的贴图。
///
/// `srgb` 决定纹理解释方式：颜色贴图（基色 / 自发光）用 `Rgba8UnormSrgb`，采样时
/// 由硬件转成线性；数据贴图（法线 / ORM / 金属度 / 粗糙度 / 遮蔽）必须用
/// `Rgba8Unorm`——法线存的是方向分量，被当 sRGB 解一次会整体歪掉。
fn upload_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    image: &TexImage,
    srgb: bool,
) -> wgpu::TextureView {
    let width = image.width.max(1);
    let height = image.height.max(1);
    let size = wgpu::Extent3d {
        width,
        height,
        depth_or_array_layers: 1,
    };
    let levels = mip_chain(&image.rgba, width, height);
    let mip_level_count = levels.len() as u32;
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("asset3d-viewport-texture"),
        size,
        mip_level_count,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: if srgb {
            wgpu::TextureFormat::Rgba8UnormSrgb
        } else {
            wgpu::TextureFormat::Rgba8Unorm
        },
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // 逐级上传 2x2 box 下采样；远端纹理和缩略预览不再出现摩尔纹。
    let mut level_width = width;
    let mut level_height = height;
    for (level, pixels) in levels.iter().enumerate() {
        queue.write_texture(
            wgpu::ImageCopyTexture {
                texture: &texture,
                mip_level: level as u32,
                origin: wgpu::Origin3d::ZERO,
                aspect: wgpu::TextureAspect::All,
            },
            pixels,
            wgpu::ImageDataLayout {
                offset: 0,
                bytes_per_row: Some(level_width * 4),
                rows_per_image: Some(level_height),
            },
            wgpu::Extent3d {
                width: level_width,
                height: level_height,
                depth_or_array_layers: 1,
            },
        );
        level_width = (level_width / 2).max(1);
        level_height = (level_height / 2).max(1);
    }
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// 生成从 1×1 到原始尺寸的完整 mip 链，第 0 级就是原图。
fn mip_chain(rgba: &[u8], width: u32, height: u32) -> Vec<Vec<u8>> {
    let expected = width as usize * height as usize * 4;
    if rgba.len() < expected || width == 0 || height == 0 {
        return vec![vec![0; expected.max(4)]];
    }
    let mut levels = Vec::new();
    let mut current = rgba[..expected].to_vec();
    let mut current_width = width;
    let mut current_height = height;
    loop {
        levels.push(std::mem::take(&mut current));
        if current_width == 1 && current_height == 1 {
            break;
        }
        let next_width = (current_width / 2).max(1);
        let next_height = (current_height / 2).max(1);
        let previous = levels.last().expect("mip 链非空");
        let mut next = vec![0u8; next_width as usize * next_height as usize * 4];
        for y in 0..next_height {
            for x in 0..next_width {
                let x0 = (x * 2).min(current_width - 1);
                let x1 = (x * 2 + 1).min(current_width - 1);
                let y0 = (y * 2).min(current_height - 1);
                let y1 = (y * 2 + 1).min(current_height - 1);
                let mut sum = [0u32; 4];
                for (yy, xx) in [(y0, x0), (y0, x1), (y1, x0), (y1, x1)] {
                    let offset = ((yy * current_width + xx) * 4) as usize;
                    for channel in 0..4 {
                        sum[channel] += previous[offset + channel] as u32;
                    }
                }
                let dst = ((y * next_width + x) * 4) as usize;
                for channel in 0..4 {
                    next[dst + channel] = ((sum[channel] + 2) / 4) as u8;
                }
            }
        }
        current = next;
        current_width = next_width;
        current_height = next_height;
    }
    levels
}

/// 1×1 纯色纹理：缺贴图的槽位也绑一张，着色器的采样路径就恒定不用分支。
///
/// 统一用线性格式：白（1.0）与黑（0.0）在 sRGB / 线性下取值相同，平法线的 0.5
/// 只有按线性解释才是「不扰动」。颜色贴图的兜底只用到全白，不受影响。
fn create_solid_texture(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    rgba: [u8; 4],
) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    // 必须真写进去：新建纹理的内容是未定义的，某些驱动上会全 0（材质全黑）。
    queue.write_texture(
        texture.as_image_copy(),
        &rgba,
        wgpu::ImageDataLayout {
            offset: 0,
            bytes_per_row: Some(4),
            rows_per_image: Some(1),
        },
        wgpu::Extent3d {
            width: 1,
            height: 1,
            depth_or_array_layers: 1,
        },
    );
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

fn create_render_target(
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
    label: &str,
    format: wgpu::TextureFormat,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: config.width.max(1),
            height: config.height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn create_scatter_front_targets(
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
) -> (
    wgpu::Texture,
    wgpu::TextureView,
    wgpu::Texture,
    wgpu::TextureView,
    wgpu::Texture,
    wgpu::TextureView,
) {
    let (color, color_view) = create_render_target(
        device,
        config,
        "asset3d-viewport-scatter-front",
        SCENE_FORMAT,
    );
    let (depth, depth_view) = create_render_target(
        device,
        config,
        "asset3d-viewport-scatter-front-depth",
        SCATTER_DEPTH_FORMAT,
    );
    let (test_depth, test_depth_view) = create_render_target(
        device,
        config,
        "asset3d-viewport-scatter-front-test-depth",
        DEPTH_FORMAT,
    );
    (color, color_view, depth, depth_view, test_depth, test_depth_view)
}

fn create_scatter_target(
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
    label: &str,
) -> (wgpu::Texture, wgpu::TextureView) {
    create_render_target(device, config, label, SCATTER_FORMAT)
}

fn create_scatter_blur_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("asset3d-viewport-scatter-blur-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Depth,
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Buffer {
                    ty: wgpu::BufferBindingType::Uniform,
                    has_dynamic_offset: false,
                    min_binding_size: None,
                },
                count: None,
            },
        ],
    })
}

fn create_scatter_blur_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    color: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
    params: &wgpu::Buffer,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("asset3d-viewport-scatter-blur-bind"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(color),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::TextureView(depth),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: params.as_entire_binding(),
            },
        ],
    })
}

fn create_peel_depth_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("asset3d-viewport-peel-depth-layout"),
        entries: &[wgpu::BindGroupLayoutEntry {
            binding: 4,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        }],
    })
}

fn create_integrate_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    let mut entries = Vec::with_capacity(9);
    // 4 层颜色
    for binding in 0..4 {
        entries.push(wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: true },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        });
    }
    // 4 层深度
    for binding in 4..8 {
        entries.push(wgpu::BindGroupLayoutEntry {
            binding,
            visibility: wgpu::ShaderStages::FRAGMENT,
            ty: wgpu::BindingType::Texture {
                sample_type: wgpu::TextureSampleType::Float { filterable: false },
                view_dimension: wgpu::TextureViewDimension::D2,
                multisampled: false,
            },
            count: None,
        });
    }
    entries.push(wgpu::BindGroupLayoutEntry {
        binding: 8,
        visibility: wgpu::ShaderStages::FRAGMENT,
        ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
        count: None,
    });
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("asset3d-viewport-integrate-layout"),
        entries: &entries,
    })
}

fn create_integrate_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    colors: &[wgpu::TextureView],
    depths: &[wgpu::TextureView],
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    let mut entries: Vec<wgpu::BindGroupEntry> = Vec::with_capacity(9);
    for (index, view) in colors.iter().take(4).enumerate() {
        entries.push(wgpu::BindGroupEntry {
            binding: index as u32,
            resource: wgpu::BindingResource::TextureView(view),
        });
    }
    for (index, view) in depths.iter().take(4).enumerate() {
        entries.push(wgpu::BindGroupEntry {
            binding: 4 + index as u32,
            resource: wgpu::BindingResource::TextureView(view),
        });
    }
    entries.push(wgpu::BindGroupEntry {
        binding: 8,
        resource: wgpu::BindingResource::Sampler(sampler),
    });
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("asset3d-viewport-integrate-bind"),
        layout,
        entries: &entries,
    })
}

fn create_composite_layout(device: &wgpu::Device) -> wgpu::BindGroupLayout {
    device.create_bind_group_layout(&wgpu::BindGroupLayoutDescriptor {
        label: Some("asset3d-viewport-composite-layout"),
        entries: &[
            wgpu::BindGroupLayoutEntry {
                binding: 0,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 1,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 2,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: true },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 3,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Sampler(wgpu::SamplerBindingType::Filtering),
                count: None,
            },
            wgpu::BindGroupLayoutEntry {
                binding: 4,
                visibility: wgpu::ShaderStages::FRAGMENT,
                ty: wgpu::BindingType::Texture {
                    sample_type: wgpu::TextureSampleType::Float { filterable: false },
                    view_dimension: wgpu::TextureViewDimension::D2,
                    multisampled: false,
                },
                count: None,
            },
        ],
    })
}

fn create_composite_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    scene: &wgpu::TextureView,
    scatter: &wgpu::TextureView,
    depth: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("asset3d-viewport-composite-bind"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(scene),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 2,
                resource: wgpu::BindingResource::TextureView(scatter),
            },
            wgpu::BindGroupEntry {
                binding: 3,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
            wgpu::BindGroupEntry {
                binding: 4,
                resource: wgpu::BindingResource::TextureView(depth),
            },
        ],
    })
}

fn create_scene_color(
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
) -> (wgpu::Texture, wgpu::TextureView) {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("asset3d-viewport-scene-color"),
        size: wgpu::Extent3d {
            width: config.width.max(1),
            height: config.height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: SCENE_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    let view = texture.create_view(&wgpu::TextureViewDescriptor::default());
    (texture, view)
}

fn create_scene_color_bind(
    device: &wgpu::Device,
    layout: &wgpu::BindGroupLayout,
    view: &wgpu::TextureView,
    sampler: &wgpu::Sampler,
) -> wgpu::BindGroup {
    device.create_bind_group(&wgpu::BindGroupDescriptor {
        label: Some("asset3d-viewport-scene-color-bind"),
        layout,
        entries: &[
            wgpu::BindGroupEntry {
                binding: 0,
                resource: wgpu::BindingResource::TextureView(view),
            },
            wgpu::BindGroupEntry {
                binding: 1,
                resource: wgpu::BindingResource::Sampler(sampler),
            },
        ],
    })
}

fn create_depth(device: &wgpu::Device, config: &wgpu::SurfaceConfiguration) -> wgpu::TextureView {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("asset3d-viewport-depth"),
        size: wgpu::Extent3d {
            width: config.width.max(1),
            height: config.height.max(1),
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        // 散射扩散的深度感知模糊要采样深度，必须加 TEXTURE_BINDING。
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT | wgpu::TextureUsages::TEXTURE_BINDING,
        view_formats: &[],
    });
    texture.create_view(&wgpu::TextureViewDescriptor::default())
}

/// 4x MSAA 颜色 + 深度。颜色 resolve 到单采样 HDR scene_color。
fn create_msaa_targets(
    device: &wgpu::Device,
    config: &wgpu::SurfaceConfiguration,
) -> (wgpu::Texture, wgpu::TextureView, wgpu::Texture, wgpu::TextureView) {
    let size = wgpu::Extent3d {
        width: config.width.max(1),
        height: config.height.max(1),
        depth_or_array_layers: 1,
    };
    let color = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("asset3d-viewport-msaa-color"),
        size,
        mip_level_count: 1,
        sample_count: MSAA_SAMPLES,
        dimension: wgpu::TextureDimension::D2,
        format: SCENE_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let depth = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("asset3d-viewport-msaa-depth"),
        size,
        mip_level_count: 1,
        sample_count: MSAA_SAMPLES,
        dimension: wgpu::TextureDimension::D2,
        format: DEPTH_FORMAT,
        usage: wgpu::TextureUsages::RENDER_ATTACHMENT,
        view_formats: &[],
    });
    let color_view = color.create_view(&wgpu::TextureViewDescriptor::default());
    let depth_view = depth.create_view(&wgpu::TextureViewDescriptor::default());
    (color, color_view, depth, depth_view)
}

/// 相机与投影的默认值：没有资产时也有一台「看着原点」的相机，避免 render 里
/// 到处 `Option` 判断。
///
/// 半径取 6 米而不是 1 米：空场景里画的是 20×20 的地板网格，相机得退到能看见
/// 一片格子的位置，否则屏幕上只有两条贴在脸上的线，看起来比清屏还像没启动。
pub fn idle_camera() -> Orbit {
    Orbit::fit(glam::Vec3::new(0.0, 0.8, 0.0), 6.0)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn tuned(bones: &[[u16; 2]], joints: &[Vec3]) -> (Vec<GridVertex>, f32) {
        let marker = joint_marker_size(joints);
        (skeleton_vertices(bones, joints, marker), marker)
    }

    /// 顶点数必须是「线数×2 + 关节数×6」，否则每帧重算会和建缓冲时的容量对不上，
    /// `update_skeleton` 会整段拒绝写回（骨架就永远停在载入姿态）。
    #[test]
    fn skeleton_vertices_keep_a_stable_vertex_count() {
        let joints = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(0.0, 1.0, 0.0)];
        let (vertices, marker) = tuned(&[[0, 1]], &joints);
        assert_eq!(vertices.len(), 2 + 2 * 6);
        assert!(marker > 0.0);

        // 关节翻倍只加标记，不改每根线的顶点数。
        let joints = [
            Vec3::new(0.0, 0.0, 0.0),
            Vec3::new(0.0, 1.0, 0.0),
            Vec3::new(0.3, 1.0, 0.0),
        ];
        let (vertices, _) = tuned(&[[0, 1], [1, 2]], &joints);
        assert_eq!(vertices.len(), 2 * 2 + 3 * 6);
    }

    /// 越界槽位与坏坐标都不能改变顶点数：前者退到原点，后者退到原点但不跳过。
    #[test]
    fn skeleton_vertices_degrade_without_changing_counts() {
        let joints = [Vec3::new(0.0, 0.0, 0.0), Vec3::new(f32::NAN, 0.0, 0.0)];
        let (vertices, _) = tuned(&[[0, 9]], &joints);
        assert_eq!(vertices.len(), 2 + 2 * 6);
        for vertex in &vertices {
            assert!(vertex.pos.iter().all(|value| value.is_finite()));
        }
    }

    /// 标记尺寸跟骨架量级走：大骨架看得见，退化骨架（所有关节重合）也不能缩成 0。
    #[test]
    fn joint_marker_follows_skeleton_extent() {
        let small = [Vec3::ZERO, Vec3::new(0.0, 1.0, 0.0)];
        let large = [Vec3::ZERO, Vec3::new(0.0, 100.0, 0.0)];
        assert!(joint_marker_size(&large) > joint_marker_size(&small));
        assert!(joint_marker_size(&[Vec3::ZERO, Vec3::ZERO]) > 0.0);
        assert!(joint_marker_size(&[]) > 0.0);
    }
}
