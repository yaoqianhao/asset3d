---
AIGC:
    Label: "1"
    ContentProducer: 001191440300708461136T1XGW3
    ProduceID: 04526fdd866a8c5c9aceee6b83ed2c05_73c13af3d9bc11f1ba6252540064ee0f
    ReservedCode1: TPvA2U2fAg+Xmmm5OwkyZYV1ko/I+XcMAy3t5rW3n7SX1tDo5uVbBJfic8/t6e7vX6plQRnYDtudE/E9Cecu44UunYlAyu1HWocDbMuluLlJBG68AoQZR514xs0PNLrPpQHL/2KhVy5kb1Gs+l9bizr04WsgK6XF4jgBoiu7AkXQtKEosEk+7Epbwr0=
    ContentPropagator: 001191440300708461136T1XGW3
    PropagateID: 04526fdd866a8c5c9aceee6b83ed2c05_73c13af3d9bc11f1ba6252540064ee0f
    ReservedCode2: TPvA2U2fAg+Xmmm5OwkyZYV1ko/I+XcMAy3t5rW3n7SX1tDo5uVbBJfic8/t6e7vX6plQRnYDtudE/E9Cecu44UunYlAyu1HWocDbMuluLlJBG68AoQZR514xs0PNLrPpQHL/2KhVy5kb1Gs+l9bizr04WsgK6XF4jgBoiu7AkXQtKEosEk+7Epbwr0=
---



# 变更记录

格式参考 Keep a Changelog，版本遵循语义化版本。`AIRB` 格式与 `pluginApi` 的兼容性单独标注。

## [Unreleased]

### 修复：SheenwoodLeatherSofa 颜色变成黑白

- 根因：资产所有纹理通过 `EXT_texture_webp` 引用，`textures` 顶层没有 `source`，且视口只允许 PNG/JPEG/TIFF，导致基色、法线和 ORM 纹理全部缺失，沙发退化成灰白。
- `resolve_texture` 支持从 `textures[].extensions.EXT_texture_webp.source` 解析 image 下标。
- 视口图片解码支持 WebP（`image` 开启 `webp` feature，`decode` 接受 `ImageFormat::WebP`）。
- 增加 `EXT_texture_webp` 材质贴图解析单测。
- `SheenwoodLeatherSofa` 源/AIR 渲染逐像素一致；完整测试通过；dist 重新打包。

### 修复：ClearCoatTest 与参考截图不一致

- 根因：程序化棚拍环境按 LDR 亮度构建，黑漆/清漆的 4% Fresnel 反射在 0.03 粗糙度下被压到几乎不可见，导致 `Coating Only` 列和 clearcoat 行看起来没有涂层高光。
- 在无 punctual lights 的场景中，仅为低粗糙度高光（含 clearcoat）补足 HDR 动态范围：
  - `roughness` 低于约 0.35 的镜面反射按最多 4 倍环境亮度采样；
  - 粗糙基底层和点光源测试场景保持原亮度；
  - clearcoat 使用独立的 `clearcoatRoughness` 做同样补偿。
- `ClearCoatTest` 的 Simple/Partial coating、Roughness variations、Base/Shared/Coat normal 各行均可分辨清漆高光；`CompareClearcoat` 无回归。
- 源/AIR 渲染逐像素一致；完整测试通过；dist 重新打包。

### 修复：LightVisibility 无显示

- `KHR_lights_punctual` 现在支持 `spot` 光源：
  - 解析 `type: "spot"`、`innerConeAngle`、`outerConeAngle`；
  - 用节点世界变换计算局部 `-Z` 世界方向；
  - direct/IBL/scatter 路径加入参考实现的 spot 锥衰减 `((cosθ-cosOuter)/(cosInner-cosOuter))²`。
- 光源渲染时按节点 `KHR_node_visibility` 动态过滤；`KHR_animation_pointer` 驱动 `own_visible` 后，蓝色 spot 每 0.5 秒隐藏/显示。
- `LightVisibility` 不再显示红色不可见光源；绿色常亮、蓝色按动画闪烁。
- 源/AIR 渲染逐像素一致；完整测试通过；dist 重新打包。

### 散射：独立 framebuffer 与 material ID 分组

- 新增独立 `scatter_front` framebuffer：
  - color（`Rgba16Float`，alpha 存 material ID）
  - front depth（`R32Float`）
  - 独立深度测试 buffer
- scatter pass 不再依赖深度剥离的第一层作为采样源，直接写入参考实现的散射前景 framebuffer。
- Burley 屏幕空间采样按 `center.a == sample.a` 做 material ID 分组，避免不同散射材质互相扩散。
- 散射前景颜色（IBL + 点光源）和深度与参考 `scatter.frag`/`getSubsurfaceScattering` 对齐。
- `ScatterAnemone`、`ScatteringSkull` 验证；源/AIR 逐像素一致；完整测试通过。

### KHR_materials_scatter：完整多重散射模型

- 散射前景颜色改为参考 `scatter.frag` 的 IBL + 点光源漫反射颜色，不再只输出基色。
- 移植 `multiToSingleScatter()`（Kulla & Conty 2017）把多散射反照率映射到单散射反照率。
- 移植 16 步体积单散射：折射方向 ray march、Henyey-Greenstein 相位、Beer-Lambert 吸收/透射。
- 移植 Christensen & Burley 屏幕空间多重散射：55 点 Burley 扩散采样、深度重建、`scatterMinRadius` 和按深度/材料分组（当前按散射层深度）。
- IBL Fresnel 加入 Fdez-Aguera 多重散射补偿。
- `ScatterAnemone`、`ScatteringSkull` 验证；ScatterAnemone 源/AIR 逐像素一致；完整测试通过。

### 材质扩展：anisotropy / diffuse transmission / retroreflection / emissive strength

- `KHR_materials_anisotropy`：strength、rotation、anisotropyTexture（R/G/B 方向与强度）；direct 走各向异性 GGX，IBL 用 bent normal 预过滤采样。
- `KHR_materials_diffuse_transmission`：factor、colorFactor、factor 纹理（A）与 color 纹理（RGB）；正反面 Lambert 混合，direct/IBL 均支持背光透射。
- `KHR_materials_retroreflection`：factor 与 retroreflectionTexture（R）；用反射后的观察方向 `reflect(-v, n)` 重算 direct/IBL 高光并按 factor 混合。
- `KHR_materials_emissive_strength`：`emissiveStrength` 进入 emissive 倍率；未声明该扩展时保留原有 2 倍预览补偿。
- 材质 bind group 再增加 4 个纹理槽，采样上限放宽到 24。
- `CompareAnisotropy`、`DiffuseTransmissionTest`、`TrafficCone`、`CompareEmissiveStrength` 验证通过；diffuse transmission/AIR 逐像素一致；完整测试通过。

### 材质扩展：KHR_materials_clearcoat 与 KHR_materials_iridescence

- clearcoat：
  - 解析 `clearcoatFactor`、`clearcoatTexture`（R）、`clearcoatRoughnessFactor`、`clearcoatRoughnessTexture`（G）、`clearcoatNormalTexture` 与 scale；
  - 独立法线/粗糙度计算，direct light 与 IBL 都叠加 clearcoat 介电高光，按 `factor × Fresnel` 覆盖底层；
  - AIR 保存全部参数与纹理引用，旧 AIR 文件按默认值兼容。
- iridescence：
  - 解析 `iridescenceFactor`、`iridescenceTexture`（R）、`iridescenceIor`、thickness min/max 与 thicknessTexture（G）；
  - 采用与 glTF Sample Viewer 相同的 Belcour 薄膜干涉公式，输出 iridescence Fresnel，替换 direct/IBL 高光的 Fresnel；
  - thickness 纹理按 min/max 插值，纹理缺失时使用 thicknessMaximum。
- 材质 bind group 增加 5 个纹理槽，`max_sampled_textures_per_shader_stage` 放宽到 20。
- `CompareClearcoat`、`CompareIridescence`、`ClearCoatTest`、`IridescenceLamp` 验证通过；源/AIR 逐像素一致；完整测试通过。

### 渲染质量：mipmap、4x MSAA、HDR 与程序化 IBL

参考 `glTF-Sample-Renderer` 的渲染路径，分两阶段补齐视口质量：

**Phase 1：抗锯齿、纹理过滤与色调映射**

- 贴图上传时生成完整 2x2 box mip 链，材质采样器启用 trilinear 过滤，消除远处摩尔纹。
- 不透明/alpha 几何走 4x MSAA，resolve 到单采样 HDR `scene_color`；额外写一条单采样深度预通道供透射与叠加层继承。
- `scene_color` 改为线性 `Rgba16Float`，opaque/alpha 输出线性 HDR；透射、散射合成、alpha 最终合成和 blit 统一做 **Khronos PBR Neutral** 色调映射（默认曝光 1.0）。
- unlit 通过 alpha 低位标记跳过色调映射，标签不被 filmic 压暗。

**Phase 2：split-sum 环境 IBL**

- 启动时程序化生成摄影棚 HDR 环境：
  - 16×16 漫反射辐照度立方体贴图（余弦加权积分，预除 π）；
  - 5 级 GGX 预过滤高光立方体贴图（64→4）；
  - 64×64 BRDF LUT。
- 主 PBR 着色使用 `diffuse IBL + specular IBL (BRDF LUT)`，替代原来的程序化天空/高光近似；alpha 与散射路径也读取同一环境。
- IBL 贴图通过材质 bind group 的 11-14 号绑定共享；点光源测试场景保持较低环境增益（0.25）。
- 源文件/AIR 截图逐像素一致；完整测试通过。

### 修复：ScatterAnemone 预览无颜色

- `scatter_source_color` 用 `mix(albedo, multiscatterColorFactor, strength)` 直接覆盖了 baseColor；该资产 `scatterStrength=1`、颜色为白色，海葵贴图被冲成白色。改为用 `multiscatterColorFactor` 对 albedo 染色，保留 baseColor 贴图。
- 散射合成只认主方向光；点光源资产默认关闭主光后，海葵只剩灰色 Fresnel。散射合成现在也累加点光源（1/d² + range 窗函数）并保留少量环境散射。
- 散射体资产使用暗背景，与 Sample Viewer 的散射展示一致。
- 源/AIR 截图逐像素一致；dist 重新打包。

### 新增：KHR_lights_punctual 点光源与 KHR_materials_unlit

- 导入/保留 `KHR_lights_punctual` point light：颜色、intensity、range，按节点世界矩阵定位到 AIR `lights`；场景支持最多 8 个点光源。
- 着色器按 `1/d²` + `(1-(d/range)^4)^2` 窗函数衰减，并加入相机方向的主光源；点光源场景自动关闭默认方向光，环境底噪降低到 0.08。
- 点光源亮度按 Sample Viewer 曝光做 4 倍补偿，`PointLightIntensityTest` 的红/绿/蓝/白/灰光斑与参考截图对齐。
- 解析 `KHR_materials_unlit`，标签材质直接输出 baseColor，不再被光照/色调映射压灰。
- 源/AIR 截图逐像素一致；dist 重新打包。

### 修复：Sponza 中央灰色占位旗帜

- Sponza 的 `material2`（默认名 `material2`）只引用一张 4×4 的 `white.png`，没有任何 PBR 贴图槽，是导出器留下的 gi_flag/未贴图横幅；视口把它当普通材质，在旗帜中央显示成一块灰面。
- 场景构建时跳过“默认材质名 + ≤4×4 纯色占位贴图 + 无 PBR 槽”的部件，并记录一条 note；彩旗材质不受影响。

### 修复：Sponza 室内下方旗帜发灰

- 根因：Sponza 的旗帜材质声明了 `metallicRoughnessTexture`，但没有 `occlusionTexture`；shader 仍把 MR 贴图的 R 通道当 AO。旗帜 ORM 的 R≈0，环境光被乘成 0，背光侧只剩方向光，便呈灰色。
- 只有材质声明了 `occlusionTexture` 时才从打包 ORM 取 R；没有 occlusion 时 AO 保持 1，重复采样独立 occlusion 贴图的逻辑不变。
- Sponza 室内背光侧的彩旗恢复红/蓝/绿；完整测试通过。

### 修复：TransmissionOrderTest 的 alpha 顺序

- `alphaMode: MASK` 之前未解析，符号整张平面被画成不透明；现在解析 `alphaMode` / `alphaCutoff`，主着色按基色 alpha discard。
- `alphaMode: BLEND` 之前只在最终画面叠加，透射宝石采样 `scene_color` 时看不到符号；现在先合进 `scene_color` 再画透射，最后仍在表面叠加一次以保留前方符号。
- 宝石后/中/前的 alpha 符号顺序与 Sample Viewer 的实时近似一致；MASK/OPAQUE 行符号正常显示。

### 修复：ABeautifulGame 城堡砖块法线反向

- glTF 法线贴图 +Y 向上，而纹理 V 向下；`tangent_basis` 的 B 沿 +V，旧 shader 用 `+B * y`，把砖块凸起画成了凹缝，砖块结构发平。
- 法线扰动改为 `T*x - B*y + N*z`（主着色与散射合成两处），`ABeautifulGame` 的 Castle 砖块恢复为凸起方块。
- 源文件与回读 AIR 镜头/动画一致；完整测试通过。

### 修复：AnimatedColorsCube 运动变色未生效

- 根因：单动作文件导出时 `normalize_action_names` 把 `animations` 的 clip 名改成文件名，却没有同步改 `pointer_animations` / `morph_animations`。视口按名字合并动画时把 TRS（移动）和 pointer（变色）拆成两条，默认只播了移动。
- `normalize_action_names` 现在把改名映射同步应用到 pointer / morph 动画，三者重新合并为同一个 clip。
- `AnimatedColorsCube` 的移动与 baseColorFactor 变色同时生效；源/AIR 动画中途画面逐像素一致。

### 新增：可配置主光源

- GUI 工具条新增 **光源** 按钮，模态框可开关主光源、调整 X/Y/Z 位置与强度，并可一键恢复默认。
- 默认方向光集成到设置中：位置 `(4.5, 8.0, 3.8)`、强度 `2.4`，与旧固定光方向/画面一致。
- 光源方向/强度通过 `Uniforms.light` 传入 shader（w = 强度，0 表示关闭主光）；关闭后保留环境反射、自发光和透射内容。
- 透射场景的明亮背景继续保留，便于观察玻璃/琥珀内部。

### 改进：MosquitoInAmber 透明度与内部可见性

- 根因：含透射材质的场景此前与普通模型共用深色背景；琥珀 75% 透射采样到的仍是深灰背景，蚊子在深色底下不可见，看起来像不透明。
- 含 transmission 材质的场景改用明亮中性背景（仅 scene_color 的 clear，不影响非透射资产），折射/体积内容可读，MosquitoInAmber 的蚊子可见。
- 源/AIR 镜头稳定后逐像素一致；完整测试通过。

### 修复：SpecularSilkPouf 缺少红色丝光

- 根因：该材质靠 `KHR_materials_specular.specularColorFactor = [10, 0.6, 0]` 产生红色高光，并叠加 `KHR_materials_sheen`；旧视口两个扩展都没解析，只显示深蓝基色。
- `AirMaterialExtension` 新增 `specular_factor` / `specular_color_factor` / `sheen_color_factor` / `sheen_roughness_factor`，AIR 完整保留。
- 着色器支持介电 F0 的有色/HDR specularColorFactor（并叠加 sheen 掠射项），红色丝光高光恢复。
- 源/AIR 镜头稳定后逐像素一致。

### 修复：GlassHurricaneCandleHolder 不显示 logo

- 根因：该样本的 glTF logo 直接画在 `baseColorTexture` 中；透射 shader 在 `transmissionFactor=1` 时用 `mix(base, refracted, 1)` 把 baseColor 完全丢弃。
- 透射光改为 `refracted * baseColor * volumeAbsorption`，baseColor 按 glTF 语义对透射着色；logo 恢复为绿色。
- 源文件与回读 AIR 镜头稳定后逐像素一致。

### 修复：Suzanne 眼睛颜色不对

- 根因：Suzanne 的眼睛是金属材质（MR 贴图 B=1、G=0.2），且 AO 通道为 0；旧视口没有环境反射项，金属失去漫反射后只剩黑色。
- 增加程序化天空/地面环境反射，按 Fresnel 与粗糙度加权；环境高光不被 AO 清零，避免金属在背光面直接死黑。
- 眼睛恢复为基色贴图中的黄色，源文件与回读 AIR 在镜头稳定后逐像素一致。

### 修复：CompareTransmission / CompareVolume 未达预期

- `alphaMode: BLEND` 此前被忽略，CompareTransmission 左侧 alpha 球被画成不透明；`AirMaterialExtension` 新增 `alpha_blend`，GUI 增加独立透明混合管线（ALPHA_BLENDING、不写深度），基色贴图 alpha 与 baseColorFactor 生效。
- `KHR_materials_volume.thicknessTexture` 的厚度在 **G 通道**，旧 shader 取 R 导致厚度恒为 0；改为 G 后 CompareVolume 右侧出现绿色 Beer-Lambert 吸收。
- 透射着色补充 emissive 贴图，CompareTransmission/CompareVolume 的 glTF logo 可见。
- 源文件与回读 AIR 截图逐像素一致（MAE 0）。

### 修复：ChronographWatch 表镜显示为灰色

- 根因：`Glass Face` 只有 `KHR_materials_transmission.transmissionFactor: 1`，没有 `KHR_materials_volume`/thickness；`GpuPart.transmission` 之前要求 thickness > 0 或厚度贴图，玻璃表镜因此被当不透明材质画成灰面。
- 透射判定改为只看 `transmissionFactor > 0.01`；厚度/体积成为可选增强，不再作为进入透射 pass 的门槛。
- 表镜现在透明，表盘/指针可见；源文件与回读 AIR 截图逐像素一致。

### 修复：CompareDispersion 玻璃球无法正确显示

- 根因：`CompareDispersion` 用 `transmissionTexture` 控制透射，旧视口只读 `transmissionFactor`；且透射分支只采样背景，不画基色/Fresnel，球体直接融进棋盘。
- `AirMaterialExtension` 新增 `transmission_texture`，`Material`/`material_layout` 增加对应绑定与采样。
- 透射着色改为：`transmissionTexture` R 通道遮罩 × `transmissionFactor`，遮罩为 0 的区域回混基色；几何法线用于玻璃切面折射，normal 贴图存在时仍用于热浪；加入 Fresnel、IOR 折射强度与 RGB 色散采样。
- `CompareDispersion` 左侧无 Dispersion、右侧有 Dispersion 的差异现在可见，源文件与回读 AIR 截图像素一致。

### 新增：离线 CPU 路径追踪 BSSRDF

- 新 CLI `asset3d-pathtrace <asset> --out <png> [--samples N] [--bounces N] [--width N] [--height N] [--density 0..1] [--env env.hdr] [--env-intensity N] [--no-denoise]`。
- CPU BVH + 蒙特卡洛路径追踪；`KHR_materials_scatter` 材质按闭合体积做随机游走（自由程采样 + Henyey-Greenstein 相函数 + Fresnel 边界 + Beer-Lambert 吸收），得到多次散射 BSSRDF 参考图。
- 支持 baseColor / occlusion / thickness 纹理采样、预计算三维体素密度场（三线性插值 + delta tracking）、HDR 环境亮度 CDF 重要性采样与 MIS、RGB 通道光谱色散、逐像素自适应采样、HDR 双边去噪。
- `--out *.exr` 写线性 HDR f32；`--env` 支持 `.hdr` / `.exr`；`--voxel-res` 控制密度场分辨率。
- GUI 工具条新增 **离线渲染**：设置模态框可调分辨率/采样/反弹/密度/体素/阈值/自适应/去噪/格式/HDR 环境/环境强度；后台线程跑当前内存文档（保留贴图/隐藏网格），完成后自动弹出渲染预览，不阻塞视口。
- 仍使用节点 TRS 的绑定姿态，不播放蒙皮/morph 动画；定位是材质参考渲染器。
- 实测 ScatteringSkull 512×512 / 512 spp / 24 bounces 约 36 秒；生成 `skull.pathtrace.png`。参考图：[scattering-skull-pathtrace.png](docs/images/scattering-skull-pathtrace.png)。

### 改进：ScatteringSkull 完整透射/体积/散射预览

- 根因：`ScatteringSkull` 的材质同时有 `transmission=1`、`thickness=0.2` 和 `KHR_materials_scatter`；旧逻辑把所有带厚度的透射材质都当「纯折射空气」画，头骨完全变成背景采样，看起来像空场景。
- `AirMaterialExtension` 新增 `scatter` / `scatter_color` / `scatter_anisotropy` / `attenuation_color` / `attenuation_distance` / `ior` / `dispersion`，AIR 完整保留原始扩展参数。
- 视口新增 **4 层深度剥离**：每层用上一层深度做 discard 条件，逐层捕获前/后/多层表面，输出层颜色 + 层深度；再按层加权和深度差做散射积分，厚体后层自动衰减。
- 积分结果再走 **2 个尺度的水平/垂直可分离高斯模糊（共 4 pass，带深度权重）**，最后做散射合成；transmission 能量按 `scatterStrengthFactor` 分成相干折射与散射，`multiscatterColorFactor` 提供青色散射色，`attenuationColor` / `attenuationDistance` / `thicknessTexture` 做吸收，`scatterAnisotropy` 调前向/后向比例，IOR 控制折射与 Fresnel，dispersion 做 RGB 分离采样。
- 新增透射/散射深度预通道（只写深度，不写颜色），颜色阶段只画最近一层；解决头骨背面/内腔叠加造成的黑边。
- 已重新导出验证：`ScatteringSkull` 呈青色透光头骨；源文件与回读 AIR 截图逐像素一致。
- 单测 +1：散射/吸收/IOR/色散字段保留与解析。
- 修复前后截图：[before](docs/images/scattering-skull-before.png) / [after](docs/images/scattering-skull-after.png)。
- 说明：这是屏幕空间近似，不是深度剥离/扩散剖面的物理次表面散射；颜色、吸收和透光方向可用，极端厚度/多层散射仍会有偏差。

### 修复：合并/导出动作统一使用动作包文件名

- 单动作动作包（绝大多数 FBX）在合并、导出、视口载入、插件 `export_asset` 时统一使用文件名作为动作名：`TwinSword_Attack01.FBX` → `TwinSword_Attack01`，不再出现 `Unreal Take` / `Take 001`。
- 多动作文件保留有意义的 clip 名；只有通用 take 名退回文件名，重名追加 ` (2)`、` (3)`，不会覆盖已有动作。
- 命名规则集中到 `util::action_pack_stem` / `action_display_name` / `unique_action_name`，合并与导出共用，避免两条链路再次分叉。
- 单测 +8：文件名去扩展名（含 `.air.bin` / `.air.json`）、单动作优先文件名、多动作保留名字、通用 take 去重、导出重名后缀。

### 新增：glTF/GLB 动画完整支持 + AIR 批量回归验证

- 新 CLI `asset3d --export-air <资产> [--out-dir <目录>] [--stem <名字>] [--format bin|json|both]`：无宿主批量导出，与 `export_asset` 共用 `export_core` 链（阻断级检查 + 编码 + 写盘前回读自检）。
- 新截图开关 `ASSET3D_SHOT_OUT` / `ASSET3D_SHOT_FRAMES` / `ASSET3D_SHOT_TIME`：视口载入后固定姿态、清除工具条/时间轴/选中框，抓客户区 PNG 后退出；`SHOT_TIME` 用于动画中间姿态验证。
- 修复 `util::sniff_container` 只扫头部 2 KiB 的问题：`asset3d` 的 153 个 glTF 样本中有 37 个的 `"asset"` 在 2 KiB 之后（最远 167 KiB），原实现会误报「无法识别的 3D 容器」；现回退解析顶层 JSON 核对键。
- 修复 `export_core::import_doc` 不解码 glTF URI 转义的问题：`Box With Spaces` 的 `Normal%20Map.png` 等三张贴图在导出时全部丢失、AIR 退回纯灰；现先做百分号解码。
- **动画补齐 1：非蒙皮节点 TRS**。视口之前把节点世界矩阵烘进顶点，运行时只更新蒙皮关节矩阵，AnimatedCube / BoxAnimated / InterpolationTest 等“节点动、网格不动”的动画完全看不到。现在记录每个网格实例的节点与绑定世界矩阵，每帧按 `animated_world × bind_world⁻¹` 重放非蒙皮顶点。
- **动画补齐 2：morph 权重**。`morph_animations` 之前只进 AIR、视口不消费。现在与 TRS/pointer 合并成统一动画列表，按权重重算顶点位置/法线并上传；`parts::split_by_parts` 不再拆带 morph set 的网格（MorphStressTest 的增量曾与拆分后顶点错位）。
- **动画补齐 3：`KHR_animation_pointer`**。AIR 新增 `pointer_animations` / `texture_transforms` / `node_visibility`；视口支持基色、自发光、节点显隐与五个内置贴图槽位的 `KHR_texture_transform`（offset/scale/rotation 进材质 uniform，着色器逐槽位采样）。
- **动画补齐 4：CUBICSPLINE**。`AirTrack` 保留 in/out 切线，按三次 Hermite 求值，不再降级线性。
- **透射 / 体积折射**：`KHR_materials_transmission` / `KHR_materials_volume` 写进 AIR 的 `material_extensions`，thicknessTexture 及其 `KHR_texture_transform` 一起保存；视口改为「不透明场景画到离屏纹理 → 屏幕空间折射」，`PotOfCoalsAnimationPointer` 的 HeatDome 现在能看到 normal / thickness 双贴图反向旋转产生的热浪，自动取景对有体积折射罩的资产抬高俯角。
- 验证：Khronos glTF-Sample-Assets 153 个基础 `.gltf` 全部导出为 `.air.bin` + `.air.json`，源文件与回读 AIR 截图 153/153 逐像素一致（SSIM 1.0 / MAE 0）；28 个含动画模型在 5%/10%/25%/50%/75% 五个相位全部源↔AIR 一致。报告与截图见 `assets/AIR/`，脚本见 `air_validation/`。
- 单测：`asset3d` 147 项、`asset3d-gui` 174 项（2 ignored）全绿。
- 重构（M0.2）：抽出 `asset3d_core` 库目标（`src/lib.rs`），`asset3d` 与 `asset3d-gui` 改为链接它；解析/导出逻辑未改，3 个样本（AnimatedCube / MorphStressTest / PotOfCoalsAnimationPointer）导出的 AIR JSON 与改动前逐字段一致。单测命令改为 `cargo test --release --lib --bin asset3d --bin asset3d-gui`（119 + 28 + 55，2 ignored）。

### 新增：头发次级运动 + 碰撞烘焙

- 新模块 `src/hair.rs`：识别头发骨链（名字含 `hair` / `ponytail` / `braid` 等），虚拟挂到头骨，逐帧跟随 + 惯性 + 重力，并用头/颈/胸/肩球体做碰撞推离；结果写成每条动作的 `translation` / `rotation` 轨道。
- 入口：工具条 **头发** 按钮；CLI `asset3d --bake-hair <资产> [--out 文件]`（无 GUI 批量）。
- `export_core::import_doc` 现在优先按 AIRB/JSON 内容嗅探读回 `.air.bin`，不再被扩展名挡住。
- 单测 +4（头发骨识别、位移/旋转轨道生成、发梢不进入头球、无头发不改动）；插件 143 / 视口 168 全绿。
- 成品：`female_base_tifa_master_shape.hair.air.bin`（170.5 MB，31 动作，2 条发链 / 5 个碰撞体 / 3118 关键帧）。

### 修复：直接导入 FBX 显示错误（动画空间重复换算）

- FBX 关键帧保持**源文件原生空间**，单位/轴系由它自己的根节点承担（UE 导出的 FBX 根节点带 `-90°X` 与 `0.01` 缩放，pelvis 局部位移 86.6 cm）。之前导入时又乘了 `×0.01` 并旋转一次，等于换算两遍：直接打开 `TwinSword_Attack01.FBX` 会显示成一个塌缩的怪形状。
- 跨骨架合并所需的换算移到 `anim_merge`：用源/目标**父节点绑定世界矩阵**把位移增量搬到目标空间（`P_target⁻¹ · P_source`），首帧锚定目标 rest；旋转仍按相对绑定姿态的差量。这样直开 FBX 与合并到 UE 骨架两个场景同时正确。
- 单测调整：新增「源根 -90°X + 0.01 → 目标单位根」的位移换算用例（86.6→0.866 m）；插件 140 / 视口 158 全绿。
- 成品重出：`default_male_baked.air.bin`（76.5 MB）与 `female_base_tifa_master_shape.air.bin`（178.4 MB，31 动作/20 网格/13 贴图），均直立可播。

### 新增：按绑定姿态差量重定向（UE Mannequin 骨架）

- `anim_merge` 不再直接拷贝局部变换，而是按「相对绑定姿态的差量」换算到目标骨架：旋转 `q' = R_base·(R_src⁻¹·q)`、位移以**动画首帧**为锚（`t' = t_base + (t - t_首帧)`）、缩放按 `base/src` 比例。两边绑定姿态一致时退化为原拷贝。
- 位移锚定首帧而不是源 rest：实测 TwinSword 的 pelvis 绑定位置带 96.75 m 的场景偏移，用 rest 做基准会把整个人推到 96 m 外。
- 旋转**不做**轴系换算（ufbx 已烘到目标轴系，只有平移值仍是原生单位/轴系）；平移按 `original_unit_meters`（cm×0.01）并乘轴系矩阵。`ASSET3D_FBX_ROT_AXIS` 保留为诊断开关。
- 单测 +4：差量旋转保持目标 rest、位移锚定首帧、Z-up 平移换算、左手系拒绝。
- 实测成品：`default_male_baked`（76.5 MB bin / 31 动作 / 22 贴图）与 `female_base_tifa_master`（159 MB bin / 31 动作 / 98 贴图 / 596k 三角形）均可直立播放。

### 修复：FBX 动作并进米制底模后姿态错乱

- FBX 平移关键帧是**源文件原生单位**（厘米文件髋骨 z≈86.6），而底模是米；导入时按 `original_unit_meters` 换算（×0.01）。此前把 31 条动作并进 `default_male_wardrobe_shape.glb` 后，骨骼被推到 86 米外，预览里整个人消失。
- 关键帧的局部变换还要做**轴系换算**（源 right/up/front → 目标 X/Y/Z）：平移按 `M·t`，旋转按 `M⁻¹·q·M`（旋转的换算方向与平移相反，实测以 Idle 首帧对齐绑定姿态为准）。左手系（行列式 -1）拒绝换算并记 issue。
- 单测 +1：Z-up 源轴系把 +Z 位移换到 +Y；左手系被拒绝。
- 验证：`default_male_wardrobe_shape.glb` + `Inplace` 31 条动作导出后，视口打开成品可直立播放（`TwinSword_Attack01` 三帧截图互不相同），髋骨位移 `0.866 m`。

### 新增：合并动作目录 + 批量合并修复

- 「合并动作」按钮改成菜单：**合并动作文件…** / **合并动作目录…**。目录模式递归收集 FBX / GLB / GLTF / VRM / AIR，一次全部并入。
- 批量合并只在最后重建一次场景，并在重建前 `clear_scene()` 释放旧贴图：此前 31 个动作逐个重建会把 9 张 4K 贴图反复上传，直接 `Queue::write_texture: Not enough memory left`。
- 动作名统一按动作包文件名：单动作源（绝大多数 FBX）合并和导出都使用文件名（`TwinSword_Idle.FBX` → `TwinSword_Idle`），不会再出现 `Unreal Take`；多动作文件保留有意义的 clip 名，只有 `Unreal Take` / `Take 001` / `Scene` / `mixamo.com` 等通用 take 名退回文件名。
- 单测 +4：单动作优先文件名、多动作保留有意义名字、通用 take 多动作重名追加后缀、导出命名与合并共用同一规则。
- 实测：`default_male_wardrobe_shape.glb`（17 网格 / 17 材质 / 22 贴图）+ `Animation/Inplace` 31 个 FBX → AIR 31 条动作（名称即文件名）、6231 条轨道，回读自检一致；产物见 `packages/`。

### 新增：网格菜单（编辑外壳网格）

- 贴图面板的网格选择条新增 **编辑 ▾** 菜单：隐藏/显示此件、只看此件、重命名此件、**删除此网格**、**删除其它网格**（只留当前）、恢复全部显示。
- 删除从 `AirDoc` 移除网格并重映射节点引用（只追加不改写，动画/蒙皮下标稳定），导出不再包含该网格；源文件不动，`Home` 重载可恢复。材质/贴图保留，便于别的网格继续使用。
- 自测新增 `ASSET3D_GUI_SELFTEST_DELETE=15,16`（删网格后截图 + 导出只剩 15 个网格）与 `ASSET3D_GUI_SELFTEST_MENU=1`（打开菜单截图）。
- 单测 +2：删除后节点引用重映射、只保留一个网格。

### 修复：材质发黑 / 颜色不对（metallicFactor 缺省）

- glTF 的 `metallicFactor` 缺省值是 1.0；不少皮肤/布料资产漏写这个字段，照着规范渲染就成了纯金属：没有漫反射、整体发黑，看起来像「贴图没生效」。导入时对「没写 factor、没有 ORM 贴图、但有基色贴图」的材质按非金属（0）处理，并记一条导入问题说明这次偏离；显式写了 factor 或带 ORM 贴图的材质保持原值。
- 单测 +2：缺省时兜底 0；显式 factor / ORM 贴图不被改写。
- 验证：`default_male_wardrobe.glb` 的 13 个皮肤材质导入后 `metallic=0`，隐藏外层衣服壳后胸口由 `(100,94,92)` 变为 `(176,156,147)`（皮肤色）。

### 新增：预览里隐藏 / 只看某个网格

- 贴图面板顶部新增 **隐藏此件** / **只看此件**：分层模型（身体 + 衣服壳）可以剥掉外层直接看里层材质；再点恢复。只影响预览，导出的 AIR 仍包含全部网格。
- 右侧面板行随当前网格切换；隐藏状态在面板底部有计数提示。
- 自测新增 `ASSET3D_GUI_SELFTEST_HIDE=15,16`：隐藏指定网格后截图（`02c-hidden`）。

### 变更：贴图面板按 mesh 分组，预览高亮当前编辑的部件

- 面板顶部新增网格选择条 `◀ 网格 名字（i/n） ▶`：一次只显示当前网格的 7 个 PBR 槽位，17 部件的模型从 119 行降到 7 行 + 一个切换条。
- 切换网格时视口用**橙色 AABB 线框**框出正在编辑的网格（`Always` 深度比较，被几何挡住也可见），顶部同时显示「正在编辑：<网格名>（N 三角形）」。
- 面板行、改名、选图、内置贴图菜单的目标都跟着当前网格走；导出/绑定逻辑不变（仍按材质）。
- 单测：视口场景新增 `mesh_bounds`（每个网格的世界包围盒）；UI 布局测试补网格选择条字段。
- 自测新增 `ASSET3D_GUI_SELFTEST_MESH`：切到下一个网格，校验行数、行目标、高亮框数据，并留 `02b-mesh-switch` 截图。

### 新增：资产自带贴图可选、默认绑定可见

- 「选图」不再只能挑磁盘文件：先弹**贴图来源菜单**，列出资产内嵌的全部贴图（名称 + 尺寸），最后一项「从文件…」。选内置贴图按 `texture_index` 直接引用，不复制字节、不读磁盘。
- 面板把资产自带的贴图显示为 **默认 `<贴图名>`**，与用户绑定（`✓ 文件` / `✓ 内置 名`）区分；清除自定义绑定后回到资产默认。
- `.texmap.json` 的 `Binding` 新增可选 `texture_index` / `texture_name`：内置贴图没有文件路径，记下标并附名字；重新导入后下标漂移时按名字重定位。旧文件（只有 `texture`）照常读取。
- 单测 +3：内置贴图按索引绑定（断言不读磁盘）、下标漂移按名字重定位、内置/文件绑定 JSON 往返。

### 新增：按部件组织与配置（分块模型）

- 新模块 `parts`：导入时把「一张网格挂多个材质段」拆成「一个部件一个网格 + 一份独立材质」。第一个部件原地替换原网格，其余部件追加为子节点（不重排节点，动画/蒙皮下标稳定）；共享材质时自动克隆，部件间互不影响；部件名默认取源材质名，重名加 ` #2`。
- 贴图面板改为「部件 × 槽位」：17 部件的模型 119 行，每个部件可单独配七个 PBR 槽位；`.texmap.json` 的旧下标对不上时按材质名重定位。
- 视口新增 **部件改名** / **材质改名**：选中行后弹输入框（Enter 确认、Esc 取消），改的是 AIR 里的名字，随导出带走。
- 单测 +6：拆分后的网格/材质/节点结构、索引重编号、共享材质克隆且贴图仍共享、部件枚举、改名生效、单段网格不动。
- 端到端：`default_male_wardrobe.glb` 导入为 17 网格 / 17 材质 / 109 节点 / 7 贴图，面板 119 行；改名后导出的 AIR 首个部件为 `lambert12-selftest`。

### 新增：同一套骨架的多个动作包合并成一个文件

- 新模块 `anim_merge`：按节点**路径**优先、名字（底模内唯一）兜底把源动作的轨道下标翻译到底模空间；映射不到的轨道丢弃并计数，一条都映射不上则报错；重名动作自动改名为 `walk (2)`、`walk (3)`。合并只动 `animations`，几何/材质/贴图/蒙皮取底模。
- 新工具 `merge_animations`：`path`（骨骼网格体底模）+ `sources`（动作文件数组）+ `format` / `out` / `embedTextures`，产物默认 `<名字>.merged.air.bin` / `.json`，写盘后走同一套回读自检；底模的 `.texmap.json` 绑定照常套用。
- 视口工具条新增 **合并动作**：逐个选文件并入当前模型，可重复；状态条显示并入条数/改名数/跳过轨道数；之后「导出 AIR」即合并结果。自测新增可选的合并步骤（`ASSET3D_GUI_SELFTEST_MERGE`）与截图。
- 单测 +8：乱序节点按路径映射、重名改名、部分/全部轨道无法映射、底模无网格拒绝、空轨道动作计数、后缀重名递增。

### 新增：导出的 AIR 能读回来（`.air.bin` / `.air.json` 当资产打开）

- 新增共享入口 `export_core::try_load_air`：按**内容**判定（`AIRB` 魔数 / JSON 的 `format == "air"`），不是 AIR 返回 `None` 让调用方继续按 FBX / glTF 解析——改名的 AIR 能开，改名的 glTF 不会被硬解。
- 读回统一收尾：版本高于本工具直接报错；重算统计（不信任文件里的旧值）；跑同一套 `validate` 并把导入期 `issues` 去重。
- 接入点：视口打开/拖放/`--standalone`、插件 `inspect_asset` / `export_asset` / `preview_asset` / `view_render` 全部支持 AIR 源；`list_assets` 把 AIR 单列 `AIR`。
- 双扩展名识别：工作区扫描与对话框过滤器按完整后缀认 `.air.bin` / `.air.json`（`Path::extension()` 只会给出 `bin` / `json`）。
- 顺带把「AIR 当源再导出」打通：`.air.json` ↔ `.air.bin` 可以直接互转，也可以读回继续配 PBR 贴图再导出。
- 单测 +6：AIRB / AIR JSON 读回后通过自检、glTF JSON 不被误判、截断 AIRB 报错、双扩展名识别（插件与视口各一组）、视口能把导出的 AIR 解析成场景。

### 变更：导出的 AIR 默认自包含（贴图字节随 AIR 走）

- `export_asset.embedTextures` 默认从 `false` 改为 **`true`**：基色 + 法线 / 金属度 / 粗糙度 / 遮蔽 / 自发光全部以 base64 内嵌，引擎拿到就能渲染；显式传 `false` 才只写贴图元数据、由引擎按 `source_path` 自找。
- **FBX 外部贴图真正读进来**：`fbx::import` 新增 `fetch` 回调，按 `RelativeFilename` 去资产同目录取图（插件经宿主 `host/fs.read`、视口直接读盘、离线工具传空回调）。此前 FBX 只内嵌文件里自带的那部分，`FBX + textures/` 这种最常见的交付方式导出的 AIR 只有路径没有字节。
- `AirTexture.embedded` 语义收口为「字节是否随 AIR 走」：源文件内嵌或导出时读到外部文件都算；`source_path` 仍留给「没带上字节」的场景。
- 单测 +2：最小 ASCII FBX（外部贴图）经 `fetch` 内嵌成功；文件缺失时退回「只有路径」且不编造字节。
- 端到端：`quad.fbx + quad_color.png` 经 GUI 导出，AIR 里 `slot=baseColorTexture, mime=image/png, 4×4, 125 B, embedded=true, b64=true`，回读自检通过。

### 新增：TIFF 贴图支持

- `image` 解码特性加上 `tiff`，视口 `decode` 接受 `ImageFormat::Tiff`（16 位按 RGBA8 保留，不做色调映射）；
- `util::probe_image_size` 新增 TIFF 嗅探（`II*\0` / `MM\0*` 两种字节序，读 IFD 里的宽高），摘要与 AIR 的 `mime_type` 能正确写成 `image/tiff`；
- 贴图后缀与文件对话框过滤器扩到 `.png` / `.jpg` / `.jpeg` / `.tif` / `.tiff`；
- 单测：两种字节序的 TIFF 头嗅探、截断/坏标记不 panic、`.tif`/`.TIFF` 后缀识别。

### 修复：FBX 自发光把每个材质都点亮成白色

- FBX 的 `EmissiveColor` 必须乘 `EmissiveFactor`：很多 FBX 把颜色写成 `(1,1,1)`、强度写成 `0`（表示没有自发光）。原来只取颜色，导致**每个** FBX 材质都带 `emissiveFactor=(1,1,1)`，PBR 着色下整只模型泛白——白模贴图看上去就像「贴图没生效」。
- 现在强度缺省按 0 处理，只有显式声明的自发光才认；套自发光贴图时仍会自动把系数抬到 1（`texmap::apply`）。
- 用 1×1 纯色贴图做了 PNG / 32 位 TIFF / 24 位 TIFF 三组对照：修正前三种都是灰白，修正后红 PNG → RGB(165,10,10)、蓝 TIFF → RGB(33,116,149)。

### 新增：完整 PBR 贴图（法线 / 金属度 / 粗糙度 / 遮蔽 / 自发光）

- **AIR 材质扩成七个贴图槽**：`baseColor`（原有）、`normalTexture`、`metallicTexture`、`roughnessTexture`、`metallicRoughnessTexture`（glTF 打包 ORM）、`occlusionTexture`、`emissiveTexture`，外加 `emissiveFactor` / `normalScale` / `occlusionStrength` 三个系数。全部是**可选附加字段**（`#[serde(default)]` + 空值不序列化）：旧 AIR 文件照常读，旧消费方忽略新字段即可，`AIR_VERSION` 不升。
- **glTF 导入**：`normalTexture` / `metallicRoughnessTexture` / `occlusionTexture` / `emissiveTexture` + `emissiveFactor` + `normalTexture.scale` + `occlusionTexture.strength` 全部带进 AIR，并给贴图补上槽位名。
- **FBX 导入**：按材质属性名（`NormalMap` / `Bump` / `Metalness` / `Roughness` / `AmbientColor` / `EmissiveColor`）分槽，再用 ufbx 的强类型 `pbr.*` / `fbx.*` 贴图槽兜底；`BumpFactor` 映射成法线强度。同一张图被不同槽位引用时各留一条元数据（键从「元素 id」改成「元素 id + 槽位」）。
- **视口着色器升级**：GGX 高光 + Lambert 漫反射 + 环境项；法线贴图用屏幕空间导数构造 TBN（不要求 AIR 存切线）；独立金属度/粗糙度优先于打包 ORM；颜色贴图走 sRGB、数据贴图走线性纹理；自发光贴图会把 `emissiveFactor` 从黑色抬到 1。
- **贴图面板改成「材质 × 槽位」行**：每个材质 7 行（基色 / 法线 / 金属度 / 粗糙度 / 金属+粗糙(ORM) / 遮蔽 / 自发光），选图、拖放、清除都按行定位；自动匹配先按文件名关键词分槽，再按材质名打分。
- **绑定文件 v2**：每条绑定带 `slot`；v1 文件（无 `slot`）按基色读回。空表照写。
- **IDE 面板**：材质表新增「PBR 贴图」列，一眼看出哪些通道已配。
- **单测 +10 条**：槽位关键词识别、v1 绑定兼容、按槽位套用、按槽位自动匹配、打包 ORM 的「仅在无独立通道时补」、自发光系数抬升等；插件 94 条 / 视口 118 条全绿。

### 新增：白模贴图（给 FBX 白模套准备好的贴图）

- **视口「贴图」面板**（工具条 `贴图`，快捷键 `T`）：右侧按材质列出全部材质，每行可 `选图` / `清除`，顶部 `自动匹配`（`M`）按文件名配图；把 png/jpg 拖进窗口会套到当前选中的材质。改绑定只重建场景，相机与播放头不动，状态条说明套上了哪张、多大。
- **绑定文件 `<资产>.texmap.json`**：只记「材质 → 贴图文件」，相对资产目录存路径，工作区整体搬走仍然有效；下次打开自动恢复。空表也会写回，删掉的绑定不会「自己长回来」。
- **自动匹配规则**（`src/texmap.rs`）：材质名与贴图文件名归一化后按「完全相同 > 双向子串 > 词元交集」打分，单字符与纯数字不参与；打平视为歧义直接跳过，已绑定的材质不覆盖——错配一张图比漏配难查得多。
- **导出带上贴图**：视口导出改用内存里的 AIR（新增 `export_core::export_doc`），不再回头重读源文件；贴图以 base64 内嵌。插件 `export_asset` 会读同目录 `.texmap.json`，并新增参数 `textureDir` 做目录级自动匹配后导出，所以 IDE 侧「导出 AIR」与视口看到的是同一份资产。
- **白模补材质**：没有材质的白模补一个「默认材质」并把网格分段收编进来（否则贴图无处可挂）；网格没有 UV 时状态条明确提示「贴图只会显示单色」。
- **单测**：新增 20 余条，覆盖匹配打分 / 歧义跳过 / 保留已有绑定、套用与缺图报告、默认材质与孤儿分段、sidecar 往返与版本拒绝、绑定贴图经 `AIRB` 往返仍带 base64、空 MIME 贴图必须能往返、`export_doc` 阻断级拒绝与按给定文档落盘、内嵌贴图真的绑上材质、视口贴图面板的行与按钮命中。当前插件侧 89 条、视口侧 113 条全绿。

### 变更

- `export_asset` 新增可选参数 `textureDir`（默认空），并在导出前自动套用资产同目录的 `.texmap.json`。
- 视口载入资产时保留解析后的 `AirDoc`（`scene::parse` / `scene::build` 拆分），供贴图绑定与导出复用。
- 视口自测新增「打开贴图面板 + 截图」两步（`03-texture-panel`），回读基准改成「视口当前文档（含贴图绑定）」——原来拿重读源文件的文档比对，套过贴图之后必然差一张。
- 修 `AirTexture.mime_type` 的往返缺陷：字段「空则省略」却没有 `#[serde(default)]`，一张外部贴图早已丢失、嗅探不出 MIME 的资产会因为 `missing field mime_type` 永远导不出来（回读自检在写盘前就拦住）。

M-UI-4 第一刀：把动画从「只统计条数」推进到「能按时间点求值」。这一刀不碰渲染，也不动 `AIRB` 布局与 `pluginApi`——判据是：给定一条 AIR 轨道和任意时间，能算出该节点该时刻的 TRS，且这个结果能被单测钉住。

### 新增

- **轨道采样 `AirTrack::sample_at`**：按时间求值并处理四种边界——越界不外推（两端保持）、单关键帧视为常量、`time` 为 `NaN` 退回首帧（`NaN` 参与比较会得到未定义摆位）、时间轴重复时不除零（取后一帧）。`linear` 走线性插值，`rotation` 走球面插值，`step` 保持前一帧。
- **`AirTrack::interpolation`（`linear` / `step`）**：省略即 `linear`，老 AIR 文件反序列化时自动补齐，不需要迁移。`glTF` 的 `STEP` 采样器现在原样带进 AIR——它表达的是「保持」，降级成线性会把闪光/开关类动画抹平；`CUBICSPLINE` 的切线在提取阶段就已丢弃，仍按 `linear` 走，不假装支持三次插值。FBX 侧轨道由 ufbx 按帧烘焙，固定 `linear`。
- **片段级接口**：`effective_duration`（`duration` 缺失或短于轨道末端时按末端兜底）、`wrap_time`（循环取模，负时间也能取到正确相位）、`apply_at`（把某时刻采样写回节点 TRS，旋转写回前归一化）、`keyframe_count` / `driven_node_count`（摘要与预算用）。
- **`util::slerp_quat`**：最短路径球面插值。`q` 与 `-q` 表示同一旋转，按点积判号取反，否则会绕远路（180° 的插值会变成 260° 的回转）。
- **导入期动画校验**：`validate` 分级报告动画问题。阻断级（`errors`）为属性名不是 `translation` / `rotation` / `scale`、轨道目标节点下标越界、时间点数与关键值数不等、时间轴非单调；提示级（`issues`）为片段无轨道、常量轨道、旋转关键帧未归一化、未知插值方式、`duration` 与轨道末端不符。这些错误此前全部静默通过，表现为「动画在面板里有名字，播出来不动」。
- **`inspect_asset` 摘要的动画段**：每片段补出有效时长、关键帧数、被驱动节点数、`STEP` 轨道数——判断一段动画值不值得导，靠这几个数比看 `duration` 有用。
- **单测 +13 条**：`air` 侧覆盖线性/端点/保持、`NaN`、`step`、单关键帧、球面插值与 `q`/`-q` 同解、重复时间戳、`duration` 兜底、`wrap_time` 负相位、`apply_at` 三通道写回与归一化、校验分级、`interpolation` 的序列化省略与反序列化补齐；`air_bin` 侧覆盖动画块经 `AIRB` 往返后采样值逐点一致；`gltf` 侧覆盖插值模式映射（`STEP` 保留、`CUBICSPLINE` 降级）。插件主 crate 57 条、视口 bin 50 条全绿。

### 变更

- `AirTrack` 新增字段 `interpolation`，`Default` 为空串（序列化时省略），构造处统一走 `crate::air::INTERPOLATION_LINEAR` / `INTERPOLATION_STEP` 常量，避免各处手写字符串。

### 已知限制

- 采样是逐轨道独立求值，不含骨骼层级与蒙皮：`apply_at` 只把 TRS 写到节点自身，父子叠加与 `skin` 权重留给第二刀（视口骨骼矩阵 + 蒙皮着色器）。
- 只支持 `linear` / `step`。`CUBICSPLINE` 的切线在 AIR 里没有存放位置，降级是既定口径，不是待办。

### VRM（`.vrm`）导入

- **支持导入 `.vrm`（VRM 0.x / VRM 1.0）**：VRM 本质是 GLB 容器，因此不走第二条解析路径——几何、贴图、材质、节点、蒙皮、动画全部复用现有 `gltf` 解析器，`AirDoc::source.container` 仍写 `glb`（引擎加载器只认 `fbx` / `glb` / `gltf`），VRM 身份由新增的 `AirDoc::vrm` 承载，只用于报告。
- **VRM 识别不只看扩展名**：`util::sniff_container` 新增 `Container::Vrm`；`.vrm` 扩展名或 GLB JSON chunk 中出现 `"VRM"` / `"VRMC_vrm"` 声明都算 VRM。不少导出器把虚拟形象存成 `.glb`，只按扩展名判会漏。
- **`src/vrm.rs`：VRM 专有内容识别与降级说明**：读取头像名 / 作者 / 授权 / 版本、`humanoid` 骨映射数量、MToon 材质数、表情数、spring bone 链数、lookAt 与缩略图，拼成一行摘要与逐类降级说明进 `issues`；**只进 `issues`、绝不进 `errors`**——VRM 专有语义缺失是能力边界，判成阻断级会让所有 VRM 都无法导出。
- **三个入口全覆盖**：`list_assets` 扫描 `.vrm` 并在清单里标注 `VRM`；`inspect_asset` / `export_asset` / `preview_asset` / `view_render` / `open_viewport` 与命令 `export_engine_loader` 均可直接喂 `.vrm`；`asset3d-gui.exe` 的 `--standalone`、拖放、`O` 文件对话框与工作区扫描的过滤器接受 `.vrm`；`asset3d-retarget --target` 可指向虚拟形象（`--out` 仍只写 `.glb`）。
- **面板概览写明规范**：`view_render` 的概览在 VRM 资产上多出「规范」「VRM」两行（如 `VRM 1.0` + 摘要），否则 `container` 一行恒为 `glb`，用户看不出这个文件是 VRM。
- **未知扩展与 VRM 骨名不导致失败**：`extensionsUsed` 里的 VRM 族与非 VRM 扩展、`J_Bip_C_*` 一类非标准骨名，一律按普通 glTF 语义照读，不拒收、不报错。
- **单测 +6 条**：`vrm` 侧覆盖 0.x/1.0 规范判定、只报 issue 不报 error、MToon/表情/spring bone 计数；`gltf` 侧覆盖「扩展声明被嗅探成 VRM」「`.vrm` 端到端可导入且无 errors」「普通 `.glb` 不被误判成 VRM」；`ui` 侧覆盖概览出现规范行、普通资产不出现 VRM 行。
- **文档**：README 增补「VRM（`.vrm`）」小节（识别口径 + 逐项降级对照表），能力边界、`list_assets` 描述与「已知限制」同步更新；`asset3d-retarget` 帮助文案写明 `--target` 可传 `.vrm`。

## [0.4.0] - 2026-10-28

本版把「面板里只有一棵描述树」补成了「能看见形状」：新增独立视口进程 `asset3d-gui.exe`，宿主按 `views[].external` 拉起它，两者以命名管道跑会话协议 `asset3d.session/1`；视口从「空窗口」一路做到网格 + 材质贴图 + 轨道相机 + 包围盒取景。`pluginApi` 升到 `1.1`（新增 `views` 与 `commands`），`AIRB` 仍为 `v1`——视口只消费既有 AIR 字段，不改格式。

### 新增

- **视口进程 `asset3d-gui.exe`**（独立 `[[bin]]`，winit + wgpu）：不与插件同进程——winit 的事件循环要独占线程，塞进宿主 stdio 帧泵里两边只会互相等死。三种启动形态：`--pipe <name>`（IDE 托管）、`--standalone <asset>`（独立看图，同资产只开一个窗口）、无参数（双击，抢 `Local\asset3d.viewport` 互斥体，抢不到就把已有窗口置前后退出）。退出码：参数错误 `2`、路径错误 `3`、正常 `0`。
- **会话协议 `asset3d.session/1`**：行分隔 JSON `{"v":1,"op":"...","seq":N,...}`，op 为 `open` / `close` / `focus` / `ping` / `screenshot`。三条硬规则落在代码里：未知 op 与未知字段一律忽略（协议要能往前加）、`seq=0` 为单向通知不回包、`seq>0` 按同 `seq` 回；`screenshot` 本期是占位，明确回 `error{code:"unsupported"}` 而不是静默超时；握手 `ready.capabilities` 只报 `["static"]`。
- **网格渲染**：顶点带位置/法线/UV，按 AIR 的 `material_parts` 把同一 mesh 切成若干索引区间，一段一个 draw call，材质相同的分区共用 bind group 与 uniform。
- **材质贴图**：`scene.rs` 解析纹理解码，`gfx.rs` 新增 sampler + texture bind group。贴图读取优先级为「内嵌 base64 → 资产同目录的相对 `uri`」，外部 `uri` 只允许落在资产同目录，越界当读不到；UV 按 AIR 的 `units.uv_origin` 决定是否翻 v（读字段不猜格式名）；缺贴图退回 baseColor 纯色，贴图损坏只记一条 `notes`，不放大成打不开。
- **轨道相机与取景**：`Orbit::fit` 按包围球自动定距离与近远裁剪面，左键拖动转视角、滚轮推拉，不同尺度资产都不用先手动调距离。
- **参考地板与坐标轴**：1 米一格地面网格 + X 轴红 / Z 轴蓝；空窗口与 `Esc` 清空后都靠它证明程序还活着。
- **面板视图入口 `view_render` 工具**：把资产折成声明式描述树（概览/材质/贴图/动画/骨骼/导入问题/动作按钮）交给宿主面板渲染，`path` 省略时列出工作区可打开资产。
- **`open_viewport` 命令**：把资产路径发给已启动的视口；视口没起来先由宿主拉起进程，`pipe` 省略时发默认管道（手动双击那个窗口）。
- **单测补 13 条**：`scene` 侧覆盖分区切分（`material_parts`）、UV 翻转、越界索引丢弃、贴图解码降级、`percent_decode` 等；`asset3d-gui` 侧共 38 条、插件主 crate 44 条全绿。

### 变更

- 版本号升到 `0.4.0`（`Cargo.toml` 为唯一真源），`pluginApi` 由 `1.0` 升到 `1.1`，`dist/` 打包清单多一件 `asset3d-gui.exe`。
- `Cargo.toml` 新增视口依赖与 `image` 的 `png` / `jpeg` 解码特性（贴图在视口侧要展开成 RGBA，插件侧仍只搬字节）。
- `README.md` 新增「视口：asset3d-gui.exe」一节（启动形态、交互、协议表、画面构成、取舍），工具表补到 6 个并单列 `commands`，版本与已知限制同步更新。
- 视口复用插件源文件的 `air` / `fbx` / `gltf` / `util` / `pipe` 模块（`#[path]` 引入），保证「宿主读出来的 AIR」与「视口画出来的形状」永远一致，不复制第二份解析器。

### 已知限制

- 视口只做**静态渲染**：不播动画、不做蒙皮；`capabilities` 只报 `static`，动画留给 M-UI-4。
- 贴图超过 4096×4096 不解码，画面上退回纯色并在 `notes` 里给原因。
- 不排序半透明（alpha 一律当不透明）、不打 mipmap（远处贴图有摩尔纹）。
- `screenshot` op 为协议占位，本节要图请用系统截图。

## [0.3.0] - 2026-10-27

本版把「单体资产读不进来」这个天花板拆掉了：宿主新增了 `host/fs.read` 的 `offset` 与 `host/fs.write` 的 `append` / `offset`，插件侧改成循环分片读写，上限从约 720 KiB 抬到 96 MiB，并对旧宿主保留整文件降级路径。`pluginApi` 仍为 `1.0`，`AIRB` 仍为 `v1`——只改读写方式，不改格式与约定。

### 新增

- **分片读**：`Host::read_asset` 按 `READ_WINDOW_BYTES = 512 KiB`（取宿主 `MAX_READ_WINDOW_BYTES`）循环调用 `host/fs.read` 并带 `offset`，严格依回包里的 `bytes` / `eof` / `size` 推进：`bytes` 为 0 或 `size` 与已读字节数不符（文件在读取期间被改）都直接报错，绝不拼一个错位资产。512 KiB base64 后约 683 KB，仍在 960 KiB 帧载荷预算内，因此这一侧的真实瓶颈是宿主窗口而非帧预算。
- **分片写**：`Host::write_sharded` 先按路径现算片长（`write_chunk_bytes` = 帧预算反推的原始字节与 512 KiB 取小，与读侧同片长），装得进一帧照旧整文件写，装不进则第 0 片以整替换建文件、后续片按 `append` / `offset` 定位续写；任一分片失败即清理已写半截文件并返回可读原因（不留大小对、内容截断的产物）。
- **上限抬到 96 MiB**：`MAX_ASSET_BYTES` 由帧预算的副产物（约 720 KiB）改为按真实能力设定——512 KiB 窗口 × 200 次调用 ≈ 100 MiB，取 96 MiB 留余量。超限由插件自己拦下，诊断里写明实际大小、上限、以及上限怎么算出来的（读满需 192 次 `host/fs.read`），并建议拆 `.gltf` + 外部 `.bin`，不再把问题甩给宿主去判协议违规。
- **旧宿主降级**：`host/fs.read` / `host/fs.write` 因不认 `offset` / `append` 返回参数错误时，自动退回整文件路径；装得进一帧照常工作（行为与 0.2.0 一致），装不进则明确报「宿主版本过旧」并给出资产真实大小与当前宿主单帧上限，提示升级宿主即可解决。
- **联调台支持分片语义**：`dev/harness.py` 的模拟宿主实现 `offset` 读与 `append` / `offset` 写（含 1 MiB 帧闸门、200 次调用配额、`--legacy` 旧宿主模式），新增 `huge_1m.glb`（1.04 MiB）与 `huge_3m.glb`（2.87 MiB）两个量级的端到端用例，`inspect_asset` / `export_asset` / `preview_asset` 三工具全通，并逐字节核对内嵌贴图哈希、校验分片数与单片长度、核对半截文件不残留。
- 新增夹具脚本 `dev/make_huge_fixture.py`（随机噪声 PNG 撑体积，贴图哈希可复算）。
- 单测补到 35 条：新增「资产上限反映分片能力」「写分片装得进一帧且不超配额」。

### 变更

- 版本号升到 `0.3.0`（`Cargo.toml` 为唯一真源，`plugin.json` 由 `asset3d --manifest` 重新生成，无 BOM）。
- `README.md` 补「分片读写：为什么要循环，以及上限怎么算」与「旧宿主降级」两节，已知限制改写为 96 MiB 与旧宿主两条。
- `dev/harness.py` 的 `run_huge` 用显式 `.air.json` 作 `out`，避免被工具按后缀规范成 `.json` 后与断言文件名对不上（工具行为正确，是断言写错了）。

### 已知限制

- 单个资产超过 96 MiB 仍读不进来：上限由「宿主单次窗口 × 单次调用配额」决定；且宿主单次调用有 120 秒硬超时，接近上限的资产能读但很慢，仍建议拆 `.gltf` + 外部 `.bin`。
- 旧宿主（不认识 `offset` / `append`）上仍有约 720 KiB 天花板。
- 预览不播动画、不做蒙皮变形；`maxTriangles` 只影响预览，导出始终完整。

## [0.2.0] - 2026-10-27

本版围绕「不把宿主搞挂、不静默丢数据」收紧：宿主 1 MiB 单帧是硬顶，触碰即协议违规、插件被踢下线，因此所有大产物都改走预算内分片；同时把「预览能看」与「导出完整」彻底分开。

### 修复

- **预览分片突破宿主 1 MiB 上限**：分片预算改为按真实路径与编码算，每片再留 1 KiB 余量（`SHARD_MARGIN`），保证每片严格低于预算；此前按固定切片，最后一片会超限并被宿主判协议违规。HTML 骨架也走同一条闸门，超限时明确报错而不是写出半成品。
- **预览不再烘焙动画轨道**：预览页只画静态网格，动画没有任何消费方，却会白占分片体积、把本来能单片的资产顶成多片。`preview_asset` 现在按 `animations: false` 载入，回包与页面都写明「动画轨道未载入」；`export_asset` 照常带动画。
- **贴图超限时不再吞数据**：贴图超过单张 6 MiB / 合计 24 MiB 时，此前 `take()` 之后直接丢弃，导致导出结果比源资产少一张图。现在把字节原样放回 `texture.data_base64`，只在预览里不内嵌，并在回包里点名是哪几张。
- **单网格超三角预算被整网格丢弃**：`maxTriangles` 触发时，此前把整个网格扔掉，用户看到的是空白页面。现在先丢小网格、保住大件；只剩一个网格时改为**截断索引并压掉用不到的顶点**，HUD 与回包标注 "26450 → 1000" 之类的降级明细，统计数字跟着截断后的几何走。
- **viewer 的 MIME 判定与失败容错**：贴图 MIME 改为先看魔数（PNG/JPEG/GIF/WebP）、认不出才回落到声明值，避免贴图全黑；分片缺失/损坏时 `AIR` 置为 `null` 并给出面板提示（写明缺哪个文件、必须与 HTML 同目录），不再白屏或画出错乱几何。
- **`estimate_binary_bytes` 漏算蒙皮与动画**：估算此前只按几何平铺算，带骨骼的资产会被低估。现在计入每关节 64 B 的逆绑定矩阵与动画采样头部开销，估算值不再低于真实落盘体积。
- **handshake 期 `host/workspace.info` 阻塞 20 秒**：该调用改用 2 秒短超时（`HOST_CALL_TIMEOUT_SHORT`），失败就降级为「无工作区」继续握手，其余宿主调用仍为 20 秒。宿主不响应时插件不再卡死在启动阶段。

### 新增

- 单测补到 33 条，覆盖此前只有联调台能验的路径：
  - `gltf`：accessor `count` 上限、sparse 降级去重、等于上限的边界；
  - `rpc`：帧预算「刚好等于」放行 / 略超拦截、base64 编码长度口径、握手短超时非零且远小于 20 秒；
  - `view`：分片严格低于预算、单网格超预算截断不丢、贴图超限放回并点名、三角预算只在超限时才裁；
  - `fbx`：四边形三角化与绕序、索引越界兜底、超过 4 根骨按权重截断并归一化、零权重/NaN 兜底。
- `dev/harness.py` 增两条真链路断言：带节点 TRS 的蒙皮资产（2 关节 / 2 份 IBM / 1 段动画，顶点必须留在局部空间，节点位移不能被烘进顶点）；超 1 MiB 预览必须分片、每片低于预算、骨架与分片都落盘。
- 新增夹具 `dev/make_skin_fixture.py`（`skin.glb`，带节点位移+旋转）、`dev/make_big_fixture.py`（`big.glb`，26450 三角形，专压分片路径）。
- `README.md`、`CHANGELOG.md`、`.gitignore`。
- `.gitignore` 覆盖 `target/`、`.tmp-ws/`、`*.log` / `*.err` / `*.out`、`__pycache__/`。

### 变更

- 版本号统一升到 `0.2.0`。真源只有 `Cargo.toml`，清单与握手回包都取 `env!("CARGO_PKG_VERSION")`，三处因此必然一致；`plugin.json` 由 `asset3d --manifest` 生成（无 BOM）。
- 清理仓库根目录的一次性探针与日志（`temp_manifest.json`、`dev/probe.py` 及各构建/调试日志）。
- `plugin.json` 仍为 `pluginApi 1.0`，`AIRB` 仍为 `v1`：本版只改行为，不改格式。

### 已知限制

- 单体资产超过约 720 KiB 仍读不进来：宿主 `host/fs.read` 没有 offset/分片参数，插件也不能绕过能力闸门直读磁盘。规避方式是 `.gltf` + 外部 `.bin`；根治需要宿主提供分段读取。
- 预览不播动画、不做蒙皮变形；`maxTriangles` 只影响预览，导出始终完整。

## [0.1.0]

首个可用版本：`inspect_asset` / `export_asset` / `preview_asset` / `list_assets` / `export_engine_loader` 五个工具，FBX（ufbx）与 glTF/GLB 解析，AIR JSON / AIRB v1 二进制导出，离线 HTML + 数据分片预览，节点 TRS 不烘焙（顶点保持 mesh 局部空间）。
*（内容由AI生成，仅供参考）*
*（内容由AI生成，仅供参考）*
