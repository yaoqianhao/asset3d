# glTF → AIR 批量回归验证

这套脚本把 Khronos `glTF-Sample-Assets` 的 153 个基础 `.gltf` 模型逐个导入、导出为
AIR、再重新加载 AIR 截图，用截图差异判断转存是否忠实。

## 结果（2026-12-11）

| 项目 | 数值 |
|---|---:|
| 模型 | 153 |
| 静态姿态通过（SSIM = 1、MAE = 0） | 153 |
| 警告 / 失败 | 0 / 0 |
| 带动画模型（TRS / morph / pointer） | 28 |
| 多相位动画验证通过（5%/10%/25%/50%/75%，源↔AIR SSIM = 1） | 28 / 28 |
| 网格 / 材质 / 贴图 / 三角形 | 12,376 / 11,932 / 725 / 8,431,870 |
| 动画片段（TRS / morph / pointer） | 31 / 5 / 5 |
| AIR 二进制 / AIR JSON | 882 MiB / 2,545 MiB |

完整报告：`../assets/AIR/report.md`；可浏览的图库：`../assets/AIR/index.html`；
代表性模型拼图：`../assets/AIR/contact-sheet.png`。

每个模型在 `assets/AIR/<模型>/` 下都有：

| 文件 | 含义 |
|---|---|
| `<模型>.air.bin` | AIRB v1 二进制（引擎侧首选） |
| `<模型>.air.json` | AIR JSON（便于 diff / 手改；与 BIN 同源、写盘前回读自检） |
| `preview_source.png` | 源 `.gltf` 在 asset3d 视口中的截图 |
| `preview_air.png` | 回读 `.air.bin` 后的同相机、同姿态截图 |
| `compare.png` | 源 / AIR / 差异 ×4 三联图 |
| `preview_source_p5/10/25/50/75.png`、`preview_air_p5/...png` | 带动画模型的 5 个相位截图 |
| `preview_source_anim.png`、`preview_air_anim.png`、`compare_anim.png` | 运动最明显相位的源/AIR 对比证据 |
| `heat-animation.gif`（PotOfCoals） | 16 帧热折射渲染，便于和官方 GIF 对照 |
| `result.json` | 导出统计、截图路径、SSIM/MAE/边缘 IoU 等全部指标 |
| `export.json` | 导出命令、退出码、产物大小与 stderr |

## 方法

1. `asset3d --export-air <gltf> --out-dir <dir> --stem <name> --format both`
   走的是与 `export_asset` 工具完全相同的 `export_core::import_doc` →
   `export_doc`：阻断级问题检查、AIRB/JSON 编码、写盘前回读校验。
2. 源文件与 `<name>.air.bin` 各启动一次 `asset3d-gui --standalone`，设置
   `ASSET3D_SHOT_OUT`，由视口在载入后把播放头钉在 t=0、关闭工具条/时间轴/选中框、
   等 6 帧稳定后抓客户区 PNG 并退出。两次截图使用同一 auto-fit 相机与窗口尺寸
   （1650×1080）。
3. 裁掉窗口标题栏（`CROP_TOP = 64`，源文件名与 `.air.bin` 的差异只在这里），
   比较 RGB 像素、SSIM、边缘 IoU、dHash；`pass` 阈值为 SSIM ≥ 0.999、
   差异像素（>8/255）≤ 0.05%、MAE ≤ 0.2。
4. 对含任意动画通道的 28 个模型，在 `ASSET3D_SHOT_TIME = 5% / 10% / 25% / 50% / 75%`
   五个相位各截一对源/AIR 图。单看 50% 不够：AnimatedCube、MorphStressTest 的
   部分循环在 50% 恰好回到起始姿态。取“源 t=0 ↔ 相位”运动最大的相位生成
   `compare_anim.png`，并保证所有相位源/AIR 一致。
5. 动画覆盖四类：节点 TRS（含非蒙皮网格）、morph target 权重、蒙皮关节、
   `KHR_animation_pointer`（基色 / 自发光 / 节点可见性 / 五个内置贴图槽位的
   `KHR_texture_transform`）。

## 运行

```powershell
# 全量（产物写入 E:\asset3d\assets\AIR）
python air_validation/air_roundtrip.py --force --out E:\asset3d\assets\AIR

# 只跑指定模型
python air_validation/air_roundtrip.py --models Box,DamagedHelmet --out E:\asset3d\assets\AIR

# 已跑过的模型快速续跑（读 result.json）
python air_validation/air_roundtrip.py --out E:\asset3d\assets\AIR

# 只补动画多相位验证（5/10/25/50/75%）
python air_validation/air_roundtrip.py --animated-pass --out E:\asset3d\assets\AIR

# 从已有 result.json 重建报告
python air_validation/air_roundtrip.py --aggregate --out E:\asset3d\assets\AIR

# 汇总统计 + 代表性拼图
python air_validation/make_summary.py
```

依赖：Python 3.12、Pillow、NumPy；`asset3d.exe` / `asset3d-gui.exe` 取
`target\release\` 下的构建产物。脚本假定工作区路径为 `E:\asset3d`。

## 转存验证发现并修复的缺陷

1. **容器嗅探只看头部 2 KiB**：`asset3d` 在 `util::sniff_container` 里只扫前
   2048 字节找 `"asset"` / `"meshes"` / `"scenes"`。glTF 不规定 `asset` 的位置，
   样本集 153 个文件里有 37 个的 `"asset"` 在 2 KiB 之后（`CarConcept.gltf` 在
   167 KiB 处），会被误报为「无法识别的 3D 容器」。修复：头部快路径不命中时，
   回退解析顶层 JSON 对象核对键。新增单测
   `util::tests::gltf_with_late_asset_key_is_still_sniffed`。
2. **导出链不解码 glTF URI 转义**：源文件 `Box With Spaces` 的贴图 URI 是
   `Normal%20Map.png`，视口侧 `read_sibling` 会解码，导出侧直接 `join` 原串，
   导致 AIR 里三张贴图全部丢失、模型退回纯灰。截图对比第一时间暴露了这处差异
   （SSIM 0.853 / MAE 19.24）。修复：`export_core::import_doc` 的 glTF fetch
   先做百分号解码。新增单测
   `export_core::tests::percent_encoded_gltf_uri_decodes_for_local_reads`。

修复后两处都复测通过。

### 动画支持补齐（本轮）

3. **非蒙皮网格的节点 TRS 动画不动**：视口建场景时把节点世界矩阵烘进顶点，
   运行时只更新了蒙皮关节矩阵。AnimatedCube / BoxAnimated / InterpolationTest /
   CommercialRefrigerator 等“节点动、网格不动”的动画因此完全看不到变化。
   修复：记录每个网格实例的节点与绑定世界矩阵，每帧按
   `animated_world × bind_world⁻¹` 重放非蒙皮顶点（`Scene::apply_node_animation`）。
4. **morph 权重动画只进 AIR、视口不消费**：AnimatedMorphCube / SimpleMorph /
   MorphStressTest 的时间轴此前根本不存在。修复：AIR 的 `morph_animations`
   与 TRS/pointer 合并成统一动画列表，视口按权重重算顶点位置/法线并上传
   （`Scene::apply_morph`）。
5. **多 primitive morph 网格被按部件拆开**：MorphStressTest 的 morph 增量按
   合并后顶点顺序排列，拆成 Base/TestMaterial 两个网格后增量与顶点错位，
   morph 等于没生效。修复：`parts::split_by_parts` 跳过带 morph set 的网格。
6. **`KHR_animation_pointer` 被整体忽略**：AnimatedColorsCube 的颜色、
   CubeVisibility 的节点显隐、AnimationPointerUVs / PotOfCoals 的
   `KHR_texture_transform` 都不播。修复：AIR 新增 `pointer_animations` /
   `texture_transforms` / `node_visibility`，视口支持基色、自发光、节点可见性
   与五个内置贴图槽位的 UV 变换。
7. **CUBICSPLINE 切线被丢弃**：InterpolationTest 的三条 CubicSpline 轨道此前
   降级为线性。修复：`AirTrack` 保留 in/out 切线，按三次 Hermite 求值。

当前单测：`cargo test --release --lib` 119 项、
`cargo test --release --bin asset3d` 28 项、`cargo test --release --bin asset3d-gui` 55 项（2 ignored）全绿。

## 能力边界

- **光源动画**：`LightVisibility` 只切换 `KHR_lights_punctual` 的节点可见性；
  视口使用固定方向光、没有灯具体，所以动画数据与时间轴正常，但没有可比较的
  几何/光照像素变化（报告中运动幅度为 0，属预期）。
- **被不透明外壳遮挡的动画**：ChronographWatch 的秒针在玻璃表镜下，视口没有
  该材质的透射/透明排序，秒针旋转被玻璃遮住；不是动画轨道丢失。
- **镜头外动画**：VirtualCity 的 73 条节点轨道驱动的是远离取景中心的小物体，
  默认 auto-fit 视角下像素变化约 1e-6。
- **透射/体积是近似**：PotOfCoalsAnimationPointer 的 HeatDome 现在走离屏不透明
  场景 + 屏幕空间折射，normal 与 thickness 两张贴图分别按 pointer 轨道反向旋转，
  视觉上能复现热浪与煤火。但它不是物理正确的体积散射：没有吸收/散射积分、
  没有 bloom，红色光晕比官方 Sample Viewer 弱。
- **扩展材质其余指针**：`KHR_animation_pointer` 指向 clearcoat / sheen /
  transmission 等扩展材质贴图时，AIR 保留原始 pointer 轨道；视口当前只消费
  基色、自发光、节点可见性、五个内置槽位和体积厚度贴图，其余指针不产生像素变化。
- **morph 动画的 cubic 插值**：样本集没有 morph CUBICSPLINE；当前 morph
  轨道按 linear/step 求值，若后续遇到需要补切线存储。
- 截图对比证明「源文件 → AIR → 回读」渲染一致，不证明 asset3d 实现了 glTF
  全部扩展语义；两侧走同一解析器，扩展降级在两张图上会同样呈现。
