---
AIGC:
    Label: "1"
    ContentProducer: 001191440300708461136T1XGW3
    ProduceID: 04526fdd866a8c5c9aceee6b83ed2c05_727334bdd9bc11f1bc42525400638852
    ReservedCode1: OVqGHUCSpNXehDENS3VFIdqCmk2oY9pHJ1xIu22HtxwuVRDz6xBmt1XcDvXng3CPfkLkYiNJckyjXzdfA0Blq4LbvPq21Ze3haEaOLMYXDuatrIZLsMd8zdoRyJUVmEZejwFf2k50bioKKkSXe3fJDa6PM4uu86hLtcBezPSyhW1qJI1aB6J6lXLnXo=
    ContentPropagator: 001191440300708461136T1XGW3
    PropagateID: 04526fdd866a8c5c9aceee6b83ed2c05_727334bdd9bc11f1bc42525400638852
    ReservedCode2: OVqGHUCSpNXehDENS3VFIdqCmk2oY9pHJ1xIu22HtxwuVRDz6xBmt1XcDvXng3CPfkLkYiNJckyjXzdfA0Blq4LbvPq21Ze3haEaOLMYXDuatrIZLsMd8zdoRyJUVmEZejwFf2k50bioKKkSXe3fJDa6PM4uu86hLtcBezPSyhW1qJI1aB6J6lXLnXo=
---



# asset3d

ai-ide 的 3D 资产导入插件：把 `.fbx` / `.glb` / `.gltf` / `.vrm` 解析成引擎内核可直接消费的 **AIR** 数据，并给出离线预览。

插件本体是一个独立可执行文件（Windows 下为 `asset3d.exe`），通过 NDJSON 帧协议与宿主通信；不参与宿主内核的 Cargo workspace。

自 0.4.0 起还多一个**视口进程** `asset3d-gui.exe`：宿主需要把资产画给人看时把它拉起来，两者之间走命名管道，画面上不下发几何数据（见「视口」一节）。

## 安装

1. 构建：

   ```powershell
   cargo build --release
   ```

   > 本机工具链（MinGW，供 `ufbx` 的 C 代码编译）按需先配置好；`rust-version = "1.79"`。

2. 打包目录（`dist/`）需要三件东西：

   | 文件 | 说明 |
   | --- | --- |
   | `asset3d.exe` | `target/release/asset3d.exe` 的原样副本（**不要**再 strip 或改名） |
   | `asset3d-gui.exe` | `target/release/asset3d-gui.exe` 的原样副本。`plugin.json` 的 `views[].external` 按文件名找它，改名等于视口失效 |
   | `plugin.json` | 清单。必须由可执行文件自己生成，见下 |
   | — | 无其他运行时依赖；贴图/JSON 都由宿主原语读写 |

   复制并生成清单：

   ```powershell
   Copy-Item target\release\asset3d.exe dist\asset3d.exe -Force
   Copy-Item target\release\asset3d-gui.exe dist\asset3d-gui.exe -Force
   # 清单与工具目录同源（tools::catalog），不要手工维护第二份
   .\dist\asset3d.exe --manifest | Set-Content dist\plugin.json -Encoding utf8NoBOM
   ```

   `plugin.json` 必须是 **无 BOM** 的 UTF-8：带 BOM 时宿主解析清单会失败（`dev/harness.py` 会直接报出来）。

3. 安装到宿主：把整个 `dist/` 目录放进宿主的插件目录，由宿主按 `main` 字段拉起。清单里的 `id`（`asset3d`）决定工具命名空间，改了它等于换插件。

版本号只有一处真源：`Cargo.toml` 的 `version`。清单与握手回包都取 `env!("CARGO_PKG_VERSION")`，因此三者天然一致；当前为 `0.4.0`。

## 工具

插件对外 7 个工具，参数与 `plugin.json` 完全一致。

| 工具 | 风险 | 作用 |
| --- | --- | --- |
| `inspect_asset` | read | 解析资产并输出 AIR 摘要：网格/材质/贴图/骨骼/动画/包围盒 + 导入期问题清单。只读，不写盘 |
| `export_asset` | write | 导出 `.air.bin`（AIRB v1 二进制，几何平铺可直灌顶点缓冲）与/或 `.air.json`（便于 diff 与手改），写盘后立即回读校验 |
| `merge_animations` | write | 把同一套骨架的多个动作文件并进一个骨骼网格体，导出一份包含全部动作包的 AIR（轨道按节点路径/名字映射；动作名用动作包文件名，重名自动追加后缀） |
| `preview_asset` | write | 生成离线预览：薄 HTML 骨架 + 若干 `.shard.NN.js` 数据分片，浏览器/Electron 直接打开，无需服务器 |
| `list_assets` | read | 递归扫描工作区目录，列出所有 `.fbx` / `.glb` / `.gltf` / `.vrm`（以及本工具导出的 `.air.bin` / `.air.json`）及体积（`.vrm` 单独标 `VRM`，AIR 标 `AIR`），便于批量导入前摸家底 |
| `view_render` | read | 插件面板视图入口（`aiide.view/1`）：把资产折成一棵声明式描述树（概览/材质/贴图/动画/骨骼/导入问题/动作按钮）交给宿主面板渲染；省略 `path` 时列出工作区可打开的资产。只读，不解析动画轨道 |
| `export_engine_loader` | write | 把引擎侧读取 AIR/AIRB 的 Rust 加载器源码（纯 std + serde）写到指定路径，附格式说明 |

插件还对外一个**命令**（`plugin.json` 的 `commands`，供宿主菜单/快捷键直接调）：

| 命令 | 风险 | 作用 |
| --- | --- | --- |
| `open_viewport` | read | 把资产路径发给已启动的视口窗口；视口没起来时先由宿主拉起进程。参数 `path` 必填，`pipe` 省略时发默认管道（手动双击那个窗口） |

常用参数：

- `inspect_asset` / `export_asset` / `preview_asset` 的 `path` 支持工作区相对路径与工作区内绝对路径；源也可以是本工具导出的 `.air.bin` / `.air.json`（读回后按同一套流程处理）。
- `export_asset.format`：`bin` / `json` / `both`（默认 `both`）。
- `export_asset.animations`、`inspect_asset.animations`：是否解析/导出动画，默认 `true`。
- `export_asset.embedTextures`：是否把贴图（含 PBR 的法线 / 金属度 / 粗糙度 / 遮蔽 / 自发光）以 base64 内嵌进 AIR，默认 `true`——导出的 AIR 默认自包含，引擎拿到就能渲染；传 `false` 只写贴图元数据，由引擎按 `source_path` 自己找图。
- `export_asset.textureDir`：可选，按文件名把该目录（工作区相对）里的 png / jpg / tif 自动匹配到材质上再导出。
- `preview_asset.maxTriangles`：预览三角形预算，默认 `400000`；`0` 表示不限制。
- `list_assets.limit` 默认 `200`，`recursive` 默认 `true`。
- `merge_animations.sources`：动作文件路径数组（必填）；`format` / `out` / `embedTextures` 与 `export_asset` 同义，省略 `out` 时写 `<名字>.merged.air.bin` / `.merged.air.json`。

## 合并动作（同一套骨架的多个动作包 → 一个文件）

一个骨骼网格体配一堆动作文件（`walk.fbx` / `run.fbx` / `attack.glb`）是常见交付方式，
现在可以直接合并成一份 AIR：

```jsonc
// 工具调用
{ "tool": "merge_animations", "arguments": {
    "path": "char/hero.fbx",            // 底模：几何/材质/贴图/骨架都以它为准
    "sources": ["char/walk.fbx", "char/run.glb", "char/attack.air.bin"],
    "format": "both"                     // 产物：hero.merged.air.bin / .air.json
}}
```

合并规则：

1. **骨架映射**：按节点**路径**（`Root/Hips/Spine`）优先、节点名（底模内唯一）兜底，
   把源文件轨道里的下标翻译到底模的下标空间——两边导出顺序不同也能对上；
2. **不硬套**：映射不到的轨道直接丢弃并计数（回包会写「跳过 N 条无法映射的轨道」），
   绝不把轨道套到「下标相同的另一个骨骼」上；一条都映射不上则整次合并报错；
3. **重名改名**：已有 `walk` 时并入的 `walk` 变成 `walk (2)`、`walk (3)`，不覆盖；
4. **只并动作**：几何、材质、PBR 贴图、蒙皮一律取底模；底模自己的 `.texmap.json`
   绑定照常生效，贴图默认内嵌；
5. **产物默认不覆盖底模**：写 `<名字>.merged.air.bin` / `.merged.air.json`，写盘后
   走同一套回读自检。

批量合并注意：整个目录一次并 30+ 个动作时，视口**只在最后重建一次场景**并先释放旧场景；
逐个合并、每次重建会把整套 4K 贴图反复上传，显存不够的机器会直接 OOM。

视口里也能做：工具条 **合并动作 ▾** → **合并动作文件…** 选一个并入当前模型，或
**合并动作目录…** 选一整个动作包目录（递归收 FBX / GLB / GLTF / VRM / AIR），一次全部并入后
只重建一次场景。状态条会显示「并入 N 条（重名改名 M，跳过 K 条轨道），当前共 T 条」；
之后点 **导出 AIR** 导出的就是合并结果（内存里的那份文档）。单动作动作包（绝大多数
FBX）直接使用动作包文件名当动作名（`TwinSword_Idle.FBX` → `TwinSword_Idle`），合并和
导出都一样；`Unreal Take` / `Take 001` 这类通用 take 名不会再出现在 AIR 里。多动作
文件仍保留有意义的 clip 名，只有通用 take 会退回文件名。

## 动作包预览

合并完成后不用导出就能看：视口会直接播放当前选中的动作。

- `空格` 播放 / 暂停，`N` 或工具条 **上一动画 / 下一动画** 切换动作；
- 底部时间轴可以拖动，标题栏显示「动画 i/N · 名称 · 当前时间/总时长」；
- 合并 31 条动作后按 `N` 逐条翻，或直接拖时间轴看关键帧；
- 想单独看身体、排除衣服外层：贴图面板 **编辑 ▾ → 隐藏此件 / 只看此件**。

> FBX 的动作关键帧按**源文件原生空间**保存（单位/轴系由它自己的根节点承担）；直接打开 FBX
> 与 Blender 一致。合并到别的骨架时，`anim_merge` 用父节点绑定世界矩阵把位移增量换算到
> 目标空间，并按相对绑定姿态的差量重定向旋转。

## 头发次级运动（防穿模 + 摆动）

工具条 **头发** 按钮（CLI：`asset3d --bake-hair <资产> [--out 文件]`）会给当前文档的
**每条动作**烘焙头发运动：

- 识别名字含 `hair` / `ponytail` / `braid` / `bangs` / `ahoge` / `twintail` 的骨骼，按父子关系组成链；
- 头发骨虚拟挂到头骨（保留绑定相对变换），逐帧跟随并带低通惯性 + 重力，产生滞后摆动；
- 用头、颈、胸、肩的球体近似身体，沿头发方向采样并把发丝推离球体；
- 结果写进动作的 `translation` / `rotation` 轨道，导出 AIR 后引擎直接播放，运行时不需要物理。

参数在 `src/hair.rs` 的 `HairOptions`：`stiffness`（越小越拖）、`gravity`、`collider_scale`、`fps`。

> 局限：碰撞是**骨骼级球体近似**，不是逐顶点布料。超长发丝仍可能穿过手臂等细长部位；
> 需要更精确时，把球体换成胶囊/逐顶点碰撞，或接入引擎自带的 spring bone。

## 读回导出的 AIR
导出不是单向的：`.air.bin` / `.air.json` 可以像普通资产一样被本工具重新打开。

导出动作时的命名与合并一致：单动作动作包用文件名（`TwinSword_Attack01.FBX` →
`TwinSword_Attack01`），不会把 `Unreal Take` 写进 AIR；多动作文件保留有意义的 clip 名。

| 入口 | 行为 |
|---|---|
| 视口 | 拖进窗口 / `O` 打开 / `--standalone`，与 FBX、GLB 同一条流程；打开后能继续看 PBR、配贴图、再导出 |
| 面板 | 「在 3D 视口中打开」「导出 AIR」「预览」都接受 AIR 路径 |
| 工具 | `inspect_asset` / `export_asset` / `preview_asset` / `list_assets` / `view_render` 全部支持 |

判定**按内容**，不看扩展名：`AIRB` 魔数走二进制解码，JSON 里 `format == "air"` 走文本解析；
把 `.air.bin` 改名成 `.dat` 也能打开，反过来把普通 glTF 改名成 `.air.json` 不会被当成 AIR 硬解。

读回时会做的事：

1. **版本检查**：`air_version` 高于本工具直接报错（请升级），不猜字段；
2. **重算统计**：节点/网格/顶点/三角形/骨骼/动画数与几何字节按读到的数据重算，不信任文件里的旧值；
3. **一致性校验**：索引越界、法线/UV/权重数量不符、动画轨道越界等走同一套 `validate`，问题进 `issues` 展示；
4. 读回的文档与「从源文件导入」的文档结构完全一致，所以**再导出、再套贴图、再预览都是同一条链路**（可用于 AIR JSON ↔ AIRB 互转、把 AIR 当中间结果继续加工）。

边界：AIR 是归一化后的引擎数据，不是 DCC 交换格式——读回不能还原 FBX 的节点类型、建模历史或 VRM 专有扩展。

## 按部件组织（分块模型）

分块交付的角色/服装模型，在 glTF 里常常是**一张网格挂十几个 primitive、每个 primitive
一个材质**；引擎侧又是按部件加载贴图的。导入时会把这种网格拆成「一个部件 = 一个网格 +
一份独立材质」：

- 只拆**多材质段**的网格，单段网格原样不动；
- 第一个部件原地替换原网格，其余部件追加成子节点（只追加、不重排，动画轨道与蒙皮引用的
  节点下标不受影响）；
- 同一材质被多个部件共用时，后出现的部件自动克隆一份材质——给其中一个部件换贴图不会
  影响另一个；
- **部件名默认取源材质名**（`lambert14`、`Wardrobe|Male|T-Shirt|cloth`），重名自动加
  ` #2`；贴图仍按下标共享，不会复制贴图字节；
- 面板按 **mesh 分组**：顶部 `◀ 网格 名字（i/n） ▶` 只切换当前编辑对象，下面固定 7 行
  （该网格的七个 PBR 槽位）；17 个部件的模型不再是一屏 119 行。
- 顶部还有 **隐藏此件 / 只看此件**：衣服、外壳这类包住身体的分层模型，可以剥掉外层直接
  看里层材质与贴图（只影响预览，导出仍含全部网格）。
- 网格选择条右侧 **编辑 ▾** 打开网格菜单：显示/隐藏、只看此件、**重命名此件**、**删除此网格**
  （导出也不再包含）、**删除其它网格**（只留当前）、恢复全部显示。删除只改内存里的文档，
  源文件不动，按 `Home` 重载即可还原。
- 资产自带的贴图在行尾显示为 **默认 `<贴图名>`**；点「选图」会先列出资产里的全部贴图
  （名称 + 尺寸），可以直接把内置贴图改绑到别的部件/槽位，也可以「从文件…」。清掉自定义
  绑定后回到资产默认的那张。
- 切换网格时预览里用橙色 AABB 线框框出正在编辑的网格，顶部提示「正在编辑：<名字>」。高亮框
  走 `Always` 深度比较，被身体挡住也能看见。

改名在视口里做：贴图面板选中任意一行，点 **部件改名**（改网格名，也就是部件身份）或
**材质改名**（改材质表条目，并同步到所有引用它的部件）。改名只改 AIR 里的名字，随导出
一起带走，不触碰源文件。

## 白模贴图（给 FBX 白模套准备好的贴图）

白模（几何齐全、材质没有贴图或贴图早已丢失）最常见的下一步就是「把做好的贴图按上去」。
AIR 的材质现在有七个贴图槽：**基色 / 法线 / 金属度 / 粗糙度 / 打包 ORM / 环境遮蔽 / 自发光**
（另有 `emissiveFactor`、`normalScale`、`occlusionStrength` 三个系数）。套图在数据上就是
「把材质对应槽位指向一张新贴图」，并让贴图字节随 AIR 一起走（base64 内嵌）——贴图和模型
常常不在同一个目录，靠相对路径引用迟早读丢。

### 视口里怎么用（推荐）

1. `asset3d-gui.exe` 打开白模，点工具条 **贴图**（快捷键 `T`），右侧按 **mesh 分组**：顶部
   `◀ 网格 <名字>（i/n） ▶` 切换当前编辑的网格，下面只列这个网格的 7 个槽位
   （基色 / 法线 / 金属度 / 粗糙度 / 金属+粗糙(ORM) / 环境遮蔽 / 自发光）；
   分块模型导入时已按部件拆成一个个网格，见「按部件组织」一节；
2. 切换网格时，**预览里会用橙色线框框出正在编辑的那一块**，视口顶部同时显示
   「正在编辑：<网格名>（N 三角形）」，不会出现「改了半天不知道改的是哪」；
3. 三件事任选：
   - 某一行点 **选图**：弹出贴图来源菜单——上半是**资产自带贴图**（名称 + 尺寸），最后一项是
     「从文件…」；选内置贴图直接引用资产里的那张图（不复制字节），选文件才走磁盘；
   - 直接把图片**拖进窗口**：套到当前选中行（没选就套到第一个空着的槽位）；
   - 点面板顶部 **自动匹配**（快捷键 `M`）：按文件名里的槽位关键词 + 材质名挑图，已绑定的不动；
4. 画面立刻更新（换贴图只重建场景，不重置相机与播放头），状态条会说明套上了哪个槽位、哪张图、多大；
5. 绑定**自动保存**为模型同目录的 `<模型名>.texmap.json`，下次打开自动恢复；绑定内置贴图时
   记的是 `texture_index` + `texture_name`（重新导入后下标漂移就按名字找回来）；
6. 工具条 **导出 AIR** 导出的就是「带贴图的那份」：贴图以 base64 内嵌进 `.air.bin` / `.air.json`。

绑定文件记「材质 + 槽位 → 贴图文件」，不复制图片字节：

```json
{
  "version": 2,
  "asset": "Akita_IP.fbx",
  "bindings": [
    { "material": 0, "material_name": "Akita", "slot": "baseColor",  "texture": "textures/akita_basecolor.png" },
    { "material": 0, "material_name": "Akita", "slot": "normal",     "texture": "textures/akita_normal.png" },
    { "material": 0, "material_name": "Akita", "slot": "roughness",  "texture": "textures/akita_roughness.png" },
    { "material": 0, "material_name": "Akita", "slot": "occlusion",  "texture": "textures/akita_ao.png" },
    { "material": 0, "material_name": "Akita", "slot": "emissive",   "texture": "textures/akita_emissive.png" }
  ]
}
```

v1 的绑定文件（没有 `slot`）照常能读：缺槽位按基色处理。
相对路径按「源资产所在目录」解析：整个工作区搬走绑定仍然有效；选到目录外的图片才存绝对路径。

### 自动匹配的规则

- 先按文件名里的**槽位关键词**分流：`normal` / `nrm` / `bump` → 法线，`rough` → 粗糙度，
  `metal` → 金属度，`orm` / 同时含 metal+rough → 打包 ORM，`ao` / `occlusion` / `ambient` → 遮蔽，
  `emiss` / `glow` → 自发光，其余当基色（`skin.png` / `body_diffuse.png` 都归基色）；
- 再按材质名与贴图文件名归一化（忽略大小写、空格、下划线、连字符）打分：
  完全相同 > 双向子串（`skin` ↔ `skin_basecolor`）> 词元交集（`Hand_L_Sleeve` ↔ `sleeve_hand`）；
- 单字符与纯数字不参与匹配（`M` / `01` 是标记和序号，不是语义）；
- **打平视为歧义、直接跳过**，留给人工选——错配一张图比漏配难查得多；
- 已经绑定过、或资产自带贴图的槽位不会被覆盖；打包 ORM 只在独立金属度/粗糙度都没配上时补。

### IDE / 插件侧

`export_asset` 在写盘前会：

1. 读资产同目录的 `<资产>.texmap.json`（在视口里配好的结果），有就套用；
2. 若传了 `textureDir`，再按同样的规则把该目录里的贴图自动补到还没绑定的材质上。

两条都在回包里逐行说明套了几张、哪几张读不到。也就是说：**在视口里配好贴图，回 IDE 点
「导出 AIR」同样生效**，不需要重配。

贴图字节默认随 AIR 一起走（`export_asset.embedTextures` 默认 `true`）：

- glTF / GLB / VRM 的内嵌 image、data URI、同目录外部 `uri` 都会读进来；
- **FBX 的外部贴图也会按 `RelativeFilename` 去资产同目录找**（`textures/` 这种布局很常见），
  找到就内嵌，找不到才退回「只有路径」；
- 引擎侧只需要认 `data_base64`，不用回工作区找图。想保留外链就显式传 `embedTextures=false`。

### 视口里的 PBR 光照

着色器从「基色 × 一个方向光」升级成能做材质判断的 PBR 近似：

- 法线贴图用**屏幕空间导数**构造 TBN（AIR 不存切线，白模的几何也未必有），按 glTF +Y 向上约定处理 G 通道；UV 严重拉伸处会有一点误差；
- GGX 高光 + Lambert 漫反射 + split-sum 环境 IBL（程序化摄影棚环境、GGX 预过滤高光、BRDF LUT）；金属度/粗糙度既吃系数也吃贴图，金属眼睛/金戒指在背光面不会死黑；
- 上传贴图生成完整 mip 链；不透明/alpha 几何 4x MSAA；场景在线性 HDR 中合成，最后用 **Khronos PBR Neutral** 色调映射到 sRGB；
- 含 `KHR_materials_transmission` 的场景使用明亮中性背景，折射/体积里的内容（MosquitoInAmber 的蚊子）可见；非透射场景保持深色背景与网格；
- 工具条 **光源** 可开关主方向光、调 X/Y/Z 位置与强度、恢复默认；默认位置 `(4.5, 8.0, 3.8)`、强度 `2.4`，关闭后仍有环境反射/自发光；
- 独立金属度 / 粗糙度**优先于**打包 ORM（用户在面板上单独挑的图不能被旧打包图盖掉）；打包 ORM 的 R 只在声明了 `occlusionTexture` 时当 AO，否则 AO=1（Sponza 旗帜）；默认材质名 + ≤4×4 纯色占位贴图 + 无 PBR 槽的 gi_flag/未贴图横幅会跳过；
- 色彩空间按槽位分：颜色贴图走 sRGB，法线 / 金属度 / 粗糙度 / 遮蔽走线性纹理；
- 自发光贴图会自动把 `emissiveFactor` 从黑色抬到 1（否则乘出来还是黑，用户会以为没生效）。

![MetalRoughSpheres IBL](docs/images/ibl-metal-rough-spheres.png)

![CompareClearcoat](docs/images/compare-clearcoat.png)

![ClearCoatTest](docs/images/clear-coat-test.png)

![SheenwoodLeatherSofa](docs/images/sheenwood-leather-sofa.png)

![CompareIridescence](docs/images/compare-iridescence.png)

![CompareAnisotropy](docs/images/compare-anisotropy.png)

![DiffuseTransmissionTest](docs/images/diffuse-transmission-test.png)

![TrafficCone retroreflection](docs/images/traffic-cone-retroreflection.png)

![CompareEmissiveStrength](docs/images/compare-emissive-strength.png)

![ScatterAnemone](docs/images/scatter-anemone.png)

![ScatteringSkull](docs/images/scattering-skull.png)

![LightVisibility](docs/images/light-visibility.png)

### 边界

- 只支持 PNG / JPEG / TIFF / WebP（`.png` / `.jpg` / `.jpeg` / `.tif` / `.tiff` / `.webp`；视口解码开了这四种特性），其它格式会被拒绝而不是「绑上了但画面纯色」；TIFF 解码后统一转 RGBA8（16 位按高 8 位保留，不做色调映射）；浏览器不支持 TIFF，所以 HTML 预览里这类贴图会退回纯色（视口与导出的 AIR 不受影响）；
- **`metallicFactor` 缺省值的处理**：glTF 规范里缺省是 `1.0`（纯金属），但实务中漏写这个字段的皮肤/布料资产很多，照规范渲染会变成「深色金属、像没贴图」。导入时对「没写 `metallicFactor`、没有金属/粗糙度贴图、但有基色贴图」的材质按 **非金属（0）** 处理，并在导入问题里记一条说明；显式写了 factor 或带 ORM 贴图的材质不受影响。
- 白模没有 UV 时贴图只能采样到一个纹素：状态条会明确提示「这个网格没有 UV」；
- 不转码、不缩放、不生成 mipmap；贴图按原字节内嵌，引擎侧自解（视口上传时会生成 mip，见上）；
- 法线贴图按**切线空间**解释（+Y 向上），不做 Object/World 空间法线贴图的转换；
- 一个材质一个槽位一张图；同一张图被多个材质/槽位引用时只内嵌一份（槽位名不同各留一份元数据）。

## 能力边界

- **只认 `.fbx` / `.glb` / `.gltf` / `.vrm`**，外加本工具自己导出的 `.air.bin` / `.air.json`（读回）。`.obj` / `.dae` / `.usd` / `.blend` 一概不处理，也不做格式互转。
- **只读不查盘**：所有文件访问都走宿主 `host/fs.read` / `host/fs.write` / `host/fs.stat` / `host/fs.list` 原语，插件自己不开文件句柄。因此路径必须落在宿主工作区内——越界路径由宿主闸门拒绝；插件侧不做路径预判，也不绕闸门读盘。
- **不做纹理转码**：贴图按原字节（base64 或原样）搬运，不解 PNG/JPEG/TIFF/WebP、不生成 mipmap、不改色彩空间。**视口进程是例外**——它为了把花纹画出来会解码 PNG/JPEG/TIFF/WebP（见「视口」一节），但插件侧的输出仍不动贴图字节。
- **不烘焙**：节点 TRS 原样进 AIR，顶点保持 mesh 局部空间（蒙皮/骨骼动画都靠节点链与关节矩阵在引擎侧还原）。HTML 预览不做蒙皮变形；视口按绑定姿态做（见「视口」一节）。
- **动画只到「轨道级求值」**：`air::AirTrack::sample_at` 能按时间算出某节点的 TRS，`AirAnimation::apply_at` 把它写回节点，`wrap_time` 负责循环相位；插值只有 `linear` 与 `step`（`CUBICSPLINE` 的切线在提取阶段就丢了，降级为 `linear`，见 `interpolation` 字段）。父子链叠加、`skin` 权重与蒙皮变形不在这一层——它们的输入是关节矩阵，属于消费端。
- **不做网格优化**：不去重顶点、不重排索引、不生成 LOD；只有预览在超预算时才截断三角形（见下）。
- **不写引擎资产格式**：输出只有 AIR（`.air.bin` / `.air.json`），不生成 glTF/FBX，也不写引擎自定义二进制。

### VRM（`.vrm`）

`.vrm` 不是新容器：VRM 0.x 与 VRM 1.0 都是 **GLB**，因此解析、导出、预览、视口全部复用同一个 `gltf` 解析器，**没有第二条代码路径**。多出来的是三件事：

1. **认出来**：容器嗅探有独立的 `Container::Vrm` 分支（`src/util.rs`）。判据是扩展名 `.vrm` **或** GLB 的 JSON chunk 里出现 `"VRM"` / `"VRMC_vrm"` 声明——不少导出器把 VRM 存成 `.glb`，只按扩展名判会漏。识别结果落在 `AirDoc::vrm`（`src/vrm.rs`），只用于报告；`source.container` 仍写 `glb`，因为引擎加载器只认 `fbx` / `glb` / `gltf` 三种。
2. **说清楚降级**：头像名 / 作者 / 授权 / humanoid 骨映射数 / MToon 材质 / 表情数 / spring bone 链数 / lookAt 会拼成一行摘要进 `issues`，每类专有语义各附一条降级说明。**只进 `issues`、绝不进 `errors`**：VRM 专有内容缺失是能力边界，当成阻断级问题会让所有 VRM 都无法导出。
3. **不因未知内容失败**：`extensionsUsed` 里的 VRM 族与非 VRM 扩展、`J_Bip_C_*` 这类非 glTF 标准骨名，一律按普通 glTF 语义照读，不拒收。

| VRM 内容 | 在 AIR 里的去向 |
| --- | --- |
| 几何 / 贴图 / 材质 / 节点 / 蒙皮 / 动画 | 与 GLB 完全一致 |
| humanoid 骨映射（`humanBones`） | 不单独保存；骨骼按 glTF 节点与蒙皮原样导入，节点名与骨名一一对应，重定向按名字匹配 |
| MToon 材质 | 按 glTF PBR 降级（基色 / 金属度 / 粗糙度 / 贴图）；明暗分界、描边、toon 渐变、光照模型不进 AIR |
| 表情（`blendShapeGroups` / `expressions`） | morph target 只作为网格变形数据；表情名与权重控制不进 AIR，播放侧无法按名驱动 |
| spring bone（摆裙 / 头发） | 不导入：AIR 未定义物理节点，需引擎侧自行实现 |
| lookAt / firstPerson | 不导入 |
| 缩略图（`meta.texture`） | 只把贴图下标写进摘要，不当资产导出 |

视口（`asset3d-gui.exe --standalone`、拖放、`O` 文件对话框）与 `asset3d-retarget --target` 同样接受 `.vrm`；重定向输出仍是 `.glb`（`--out` 只认 `.glb`）。

## 视口：asset3d-gui.exe

宿主面板里只有一棵声明式描述树，看不到形状。形状由**另一个进程**画：`asset3d-gui.exe`（winit + wgpu），与插件分进程是硬要求——winit 的事件循环要独占线程，塞进宿主的 stdio 帧泵里两边只会互相等死。

### 三种启动形态（argv 区分）

| argv | 形态 | 行为 |
| --- | --- | --- |
| `--pipe <name>` | IDE 托管 | 监听宿主给的命名管道，`open` 指令决定画面；宿主断开后进程继续存活 |
| `--standalone <asset>` | 独立看图 | 不建管道，启动即打开该资产；同一资产只开一个窗口 |
| 无参数 | 手动双击 | 抢 `Local\asset3d.viewport` 互斥体；抢不到就把已有窗口置前后退出（只留一个视口）；抢到就弹文件对话框 |

退出码：参数错误 `2`、路径错误 `3`，正常 `0`。

### 无头截图开关

批量回归验证用环境变量驱动，不改变正常看图行为：

| 环境变量 | 作用 |
| --- | --- |
| `ASSET3D_SHOT_OUT=<png>` | 载入 `--standalone` 的资产后，把播放头固定、清掉工具条/时间轴/选中框，等若干帧抓客户区并退出 |
| `ASSET3D_SHOT_FRAMES=<n>` | 抓图前等待的帧数，默认 `6`；纹理上传与首帧呈现各需要一拍 |
| `ASSET3D_SHOT_TIME=<0..1>` | 播放头停在动画时长的比例处，默认 `0`；用于验证动画/蒙皮随 AIR 往返保留 |

配合 `asset3d --export-air <资产> --out-dir <目录> --format both` 可以无宿主地做
「源文件截图 ↔ 回读 AIR 截图」的逐像素比对；完整脚本与结果见
`air_validation/` 与 `assets/AIR/`。

### 交互

左键拖动转视角、滚轮推拉、`O` 打开文件、把文件拖进窗口直接看、`Esc` 清空。相机是轨道相机，打开资产时按包围球自动取景（`Orbit::fit`），所以不同尺度的资产都不用自己先调距离。

工具条 **贴图**（`T`）展开右侧的材质贴图面板：按「材质 × 槽位」每行一个，可 **选图** / **清除**，顶部 **自动匹配**（`M`）按文件名配图；把图片拖进窗口会直接套到当前选中行。工具条 **合并动作** 逐个并入其它动作文件（见「合并动作」一节）。绑定自动存为模型同目录的 `.texmap.json`，导出 AIR 时一并带走（见「白模贴图」）。

### 协议 `asset3d.session/1`

行分隔 JSON，`{"v":1,"op":"...","seq":N,...}`，走命名管道：

| op | 作用 | 回包 |
| --- | --- | --- |
| `open` | 打开资产（`path` 为工作区相对路径，由插件宿主校验后转发） | `ok` + 网格/三角形/贴图数与 `notes` |
| `close` | 清空画面，进程不退 | `ok` |
| `focus` | 置前抢焦点 | `ok` |
| `ping` | 心跳 | `pong` |
| `screenshot` | 截图（本期占位） | `error{code:"unsupported"}` |

三条硬规则：未知 `op` / 未知字段一律忽略（协议要能往前加）；`seq=0` 是单向通知不回包，`seq>0` 按同 `seq` 回；握手 `ready.capabilities` 自述 `["static","animated"]`——视口这一刀起真的跟时间轴走，对端可以按动画资产对待它（老宿主不认 `animated` 时按 `static` 处理也不会坏）。占位 op 明确回 `unsupported` 而不是静默超时——让对端知道"不是没收到，是这版不做"。

### 画面里有什么

- **网格 + 材质贴图**：顶点带位置/法线/UV，同一 mesh 按 AIR 的 `material_parts` 切成若干索引区间，每段一份 baseColor 与（可选）解码后的贴图，渲染侧一段一个 draw call、材质相同的分区共用 bind group。缺贴图就退回 baseColor 纯色，贴图坏了只记一条 `notes`，不至于看不到模型。
- **轨道相机 + 包围球**：近远裁剪面按 `radius` 推算，默认视角略高于桌面。
- **参考地板与坐标轴**：1 米一格的地面网格 + X 轴红 / Z 轴蓝，给尺度感；空窗口和清空之后都靠它证明"程序是活的"。
- **贴图读取优先级**：内嵌 base64（GLB / FBX 内嵌）→ 资产同目录的相对 `uri`。外部 `uri` 只允许落在资产同目录，越界一律当读不到。
- **UV 翻转**：FBX 的 UV 原点在左下、glTF 在左上，按 AIR 的 `units.uv_origin` 决定是否翻 v（读字段而不是猜格式名）。

### 视口侧的取舍

- **一次上传、不打 mipmap**：贴图按 `Rgba8UnormSrgb` 上传，采样 `Repeat` + `Linear`。不打 mipmap 的代价是远处有摩尔纹，收益是省掉一整条生成链——M-UI-3 的判据是"能看懂一个资产"。
- **超过 4096×4096 的贴图不解码**：只记一条 `notes` 说清"太大没展开"。为了看一眼资产把 8K 贴图展成 256 MB 像素不划算。
- **不排序半透明**：baseColor 的 alpha 一律当不透明画。透明资产会显得实心，但不会出现黑洞或前后乱序。
- **蒙皮跟时间轴走**：顶点带 4 个关节槽位与权重，`group(2)` 一张只读 storage buffer 放 `jointWorld × inverseBindMatrix`，顶点着色器里做线性混合蒙皮；关节矩阵每帧由 `Rig::pose_at` 按播放头重算，所以暂停时是绑定姿态、播放时是当前帧姿态（见下一节）。
- **四类 GLB/glTF 动画**：节点 TRS（非蒙皮网格按 `animated_world × bind_world⁻¹` 重放顶点，蒙皮网格走关节矩阵）、morph target 权重（CPU 重算顶点后整块上传）、`KHR_animation_pointer`（基色 / 自发光 / 节点可见性 / 五个内置贴图槽位的 `KHR_texture_transform`）、以及 `CUBICSPLINE` 三次 Hermite 插值。三类轨道按动画名合并成一个播放列表，`N` 键在多条动画间循环。

### 蒙皮（M-UI-4 第二刀）

绑定姿态下的变形全在 GPU 上做，CPU 只负责建表与洗数据：

- **矩阵表**：每个 skin 的每个槽位算 `jointWorld × inverseBindMatrix`，按 skin 顺序平铺成一张表，顶点里的关节索引是**全局下标**（`skin 偏移 + 槽位号`）。整张表一份 storage buffer，默认 limits 下 256 MiB 上限，几万根骨头都不紧。
- **为什么用 storage 而不是 uniform**：uniform 数组默认 64 KiB，声明的数组长度还得编译期固定；storage buffer 是运行时长度的 `array<mat4x4<f32>>`，顶点着色器直接下标访问。
- **顶点布局**：`pos/normal/uv` 之后接 `joints: Uint16x4` 与 `weights: Float32x4`，步长 56 字节。静态与蒙皮共用一套布局，靠权重和区分——权重全零就是静态顶点，位置和法线在 CPU 侧已经烘成世界坐标，着色器读到权重为 0 直接跳过整个蒙皮分支。
- **权重清洗**：NaN 与负值按槽位丢弃后重新归一化；只有「有效权重和为 0」或「非零权重指向越界关节」才让这个顶点退回静态路径。宁可一块面不跟着骨骼动，也不要让顶点塌到原点（越界读到的是 0 矩阵，整块会缩成一个点）。
- **取景包围盒按绑定姿态算**：蒙皮顶点在缓冲里是 mesh 局部坐标，如果拿它定相机距离，带位移的骨骼会让模型跑到画面外，所以 CPU 侧再用同一套矩阵算一遍"实际上画在哪"。
- **踩坑**：`wgpu` 的顶点格式里 `Uint16x4` 对应 WGSL 的 `vec4<u32>`，`Uint8x4` 是 `vec4<u32>` 但需要 `unorm`/整型区分；用 `u16` 是为了关节数超过 255 时不至于就地溢出。

## 时间轴与骨骼线框（M-UI-4 第三刀）

视口从"能摆对绑定姿态"变成"能播"：

| 键 | 作用 |
| --- | --- |
| `空格` | 播放 / 暂停 |
| `←` / `→` | 逐帧（1/30 秒） |
| `PageUp` / `PageDown` | 跳半秒 |
| `L` | 循环开关 |
| `B` | 骨骼线框开关 |
| `N` | 切下一条动画 |

- **播放头**：`scene::advance_playhead(time, dt, duration, looping)` 是纯函数，单测覆盖"跨末尾 wrap / 停住 / 跨多个循环长度 / 负 `dt`"。单帧最多推进 0.1 秒——断点或拖动窗口会让 `dt` 变得很大，按真实间隔推进会"一恢复就跳好几秒"。
- **驱动方式**：winit 没有每帧回调，用 `about_to_wait` 当泵：还在播就推进一步并 `request_redraw`，重绘完又回到这里。暂停后返回 `false`，GPU 立刻停——静止画面不烧显卡，也不与"只在需要时重绘"的既有约定打架。
- **求值路径**：`Rig::pose_at(index, time)` 把轨道采样写回节点局部 TRS，再沿父链累乘出世界矩阵、乘 `inverseBindMatrix` 得到蒙皮矩阵，整表 `write_buffer` 覆盖 `group(2)`；骨骼线框用的是**关节世界位置**而不是蒙皮矩阵，所以线和模型永远对得上。
- **骨骼线框忽略深度**（`Always`）：骨架被身体包在内部，不穿透就永远看不见，那这个开关等于没做。
- **时间轴覆盖层**：屏幕空间的四块矩形（轨道底、已播进度、游标、循环/播放状态点），全部走一个无顶点缓冲的 `vertex_index` 着色器，随时长与进度算坐标，不引入任何 UI 库。
- **没有动画时不空转**：`duration <= 0` 直接把 `playing` 收回 false，避免一个没动画的资产让 `about_to_wait` 无限重绘。
- **`capabilities` 到这一刀才报 `animated`**：上一刀虽然已经在 GPU 上蒙皮，但画面不随时间变，如实只能说 `static`。能力自述跟着真实行为走，才能让宿主放心缓存与复用视口进程。

### GLB / glTF 动画支持范围

| 通道 | AIR 去向 | 视口行为 |
| --- | --- | --- |
| 节点 `translation` / `rotation` / `scale` | `animations[].tracks` | 蒙皮网格走关节矩阵；非蒙皮网格按 `animated_world × bind_world⁻¹` 重放顶点 |
| morph `weights` | `morph_animations` + `morph_sets` | CPU 按权重累加位置/法线增量，整块重传顶点缓冲 |
| `KHR_animation_pointer` | `pointer_animations` | 基色 / 自发光 / 节点可见性 / 内置贴图槽位的 `KHR_texture_transform` / 体积厚度贴图；单动作导出改名时与 TRS/morph 同步，避免同一 clip 被拆开（AnimatedColorsCube） |
| `KHR_materials_transmission` + `KHR_materials_volume` | `material_extensions` | `transmissionTexture` 遮罩 + 离屏折射 + Fresnel；`thicknessTexture` **G 通道** × thicknessFactor + attenuationColor/attenuationDistance 做 Beer-Lambert 吸收；`IOR`/`dispersion` 做折射强度与 RGB 色散；emissive 贴图参与透射；`baseColorTexture` 按 glTF 语义给透射光着色（GlassHurricaneCandleHolder 的 logo）；只有 `transmissionFactor`、没有 volume 的薄壁表镜（ChronographWatch）也走透射 |
| `alphaMode: BLEND` / `MASK` | `material_extensions.alpha_blend` / `alpha_mask` | BLEND 先合进 `scene_color` 再采样透射，最终再叠加；MASK 按 `alphaCutoff` discard；CompareTransmission、TransmissionOrderTest 顺序可见 |
| `KHR_lights_punctual` | `lights` | point/spot 的颜色、intensity、range、spot 内外锥角和节点世界位置/方向；最多 8 个；点光源 1/d² + range 窗函数；spot 追加锥衰减；按 `KHR_node_visibility` 动态过滤，支持 `KHR_animation_pointer` 可见性动画 |
| `EXT_texture_webp` | `textures` | 从 `textures[].extensions.EXT_texture_webp.source` 解析 image 下标；视口启用 WebP 解码，基色/法线/ORM 纹理均可正常上传 |
| `KHR_materials_unlit` | `material_extensions.unlit` | 直接输出 baseColor，跳过光照与色调映射 |
| `KHR_materials_specular` / `KHR_materials_sheen` | `material_extensions` | 有色/HDR `specularColorFactor` 进入介电 F0；sheen 颜色/粗糙度作为掠射角丝光项（SpecularSilkPouf 红色丝光） |
| `KHR_materials_clearcoat` | `material_extensions` | factor / roughness / normal 纹理 + clearcoat 介电高光；direct 与 IBL 均按 factor × Fresnel 覆盖底层；无 punctual light 时低粗糙度高光做 HDR 环境亮度补足 |
| `KHR_materials_iridescence` | `material_extensions` | Belcour 薄膜干涉；factor / thickness 纹理、Ior、thickness min/max；替换 direct/IBL 高光 Fresnel |
| `KHR_materials_anisotropy` | `material_extensions` | strength / rotation / anisotropyTexture；各向异性 GGX direct + bent-normal IBL |
| `KHR_materials_diffuse_transmission` | `material_extensions` | factor / color factor / 两张纹理；正反面 Lambert direct 与 IBL 混合 |
| `KHR_materials_retroreflection` | `material_extensions` | factor / R 纹理；反射观察方向重算高光并按 factor 混合 |
| `KHR_materials_emissive_strength` | `material_extensions` | emissiveStrength 进入自发光倍率；无扩展时保留旧 2 倍补偿 |
| `KHR_materials_scatter` | `material_extensions` | 参考实现的多重散射：独立 scatter framebuffer（颜色+深度+material ID 分组）、multi→single albedo 映射、16 步 Henyey-Greenstein 体积单散射、55 点 Burley 屏幕空间多重散射 + 深度重建；前景颜色含 IBL/点光源；散射资产用暗背景 |
| `STEP` / `LINEAR` / `CUBICSPLINE` | `interpolation` + in/out 切线 | step 保持、linear 插值、cubic 走三次 Hermite |

### 离线路径追踪 BSSRDF 参考图

实时视口是屏幕空间近似；需要物理参考时用独立的 CPU 路径追踪器：

```powershell
cargo run --release --bin asset3d-pathtrace -- `
  glTF-Sample-Assets\Models\ScatteringSkull\glTF\ScatteringSkull.gltf `
  --out skull.pathtrace.exr --width 512 --height 512 --samples 512 --bounces 24 `
  --density 0.45 --voxel-res 48 --threshold 0.02
```

需要 HDR 环境光时：

```powershell
dist\asset3d-pathtrace.exe model.glb --out model.png --env studio.hdr --env-intensity 1.2
```

GUI 里也可以直接用：工具条 **离线渲染** 打开设置模态框，可调：

- 宽/高、采样数、反弹次数
- 异质密度、体素分辨率、自适应阈值
- 自适应/去噪开关
- 输出格式 EXR/PNG、HDR 环境路径与环境强度

设置完成后在后台线程渲染当前内存文档（含已配贴图/隐藏网格），不冻结视口；
完成后自动弹出渲染结果预览，可关闭回到场景，状态条同时显示输出路径。

- BVH + 蒙特卡洛路径追踪；`KHR_materials_scatter` 在闭合体积内做多次散射 BSSRDF，不再走 4 层屏幕剥离。
- **纹理采样**：baseColor / occlusion / thickness 贴图（sRGB→线性、双线性、wrap）。
- **真正的体素密度场**：构建期预计算 `voxel-res³` 三维密度网格（默认 48），路径追踪时三线性插值；`--density 0..1` 调制消光，体积内用 delta tracking（Woodcock）采样，`0` 退化为均匀介质。
- **重要性采样 + MIS**：余弦/HG 相函数；HDR 环境按亮度 CDF 采样方向，NEE 与 BSDF/相函数采样用 power heuristic 做 MIS 加权。
- **HDR 环境光**：`--env env.hdr|env.exr --env-intensity N`；支持 Radiance `.hdr` 与 OpenEXR `.exr`，背景、间接光和 NEE 都来自贴图。
- **光谱/色散**：每个 sample 随机选 RGB 通道，按 `KHR_materials_dispersion` 给该通道不同的 IOR 做折射；多次采样合成彩色色散。
- **自适应采样**：逐像素方差估计，达到 `--threshold`（默认 0.02）提前停止；`--no-adaptive` 固定采样数。
- **EXR 输出**：`--out xxx.exr` 直接写线性 HDR f32；PNG 走色调映射。
- **去噪**：HDR 颜色双边滤波（默认开启，`--no-denoise` 关闭）。
- 当前仍使用节点的绑定变换，**不播放蒙皮/morph 动画**；它是材质参考渲染器，不是完整离线动画渲染器。
- 512×512 / 512 spp / 24 bounces 的 ScatteringSkull 约 36 秒（本机 CPU）。

![ScatteringSkull 路径追踪 BSSRDF](docs/images/scattering-skull-pathtrace.png)

线性 HDR 版本：[scattering-skull-pathtrace.exr](docs/images/scattering-skull-pathtrace.exr)。

- 播放列表按动画名合并 TRS / morph / pointer 三份数组；`N` 键在全部动画间循环，不再只认第一条。
- 静态 `KHR_texture_transform` 也写进 AIR 并由着色器逐槽位应用，所以带 UV 变换的材质在源文件与回读 AIR 两侧一致。
- 已知边界：只切灯光可见性的动画（`LightVisibility`）在固定方向光视口里没有像素变化；被不透明玻璃遮住的秒针（`ChronographWatch`）与镜头外的城市小物体（`VirtualCity`）同理——动画数据和时间轴都在，缺的是对应材质/取景能力。

## 宿主约束：单帧 1 MiB 与预览分片

宿主与插件之间的每条 NDJSON 帧上限 **1 MiB**（`FRAME_LIMIT_BYTES`）。超限不是"截断"，而是协议违规、插件被踢下线，所以预算必须提前算，不能写完再发现。

插件侧的算法（`src/rpc.rs`）：

- 预留 64 KiB 给 JSON 外壳、路径、字段名（`FRAME_RESERVE_BYTES`），剩约 960 KiB 才是载荷预算。
- 预算按**编码后**长度算：`base64` 是 4/3 膨胀，用原始字节数去比预算会高估写入量。
- 回包只放摘要文本；一切大产物走 `host/fs.write`。
- **单体资产不再受单帧限制**：读走 `host/fs.read` 的 `offset` 分片（每片 ≤ 宿主单次窗口 512 KiB，再按帧预算扣掉 JSON 与 base64 的 4/3 膨胀），循环推进直到 `eof`；写走 `host/fs.write` 的分片模式（首片整替换建文件，后续片 `append` 或 `offset` 定位续写）。
- 握手期取 `host/workspace.info` 用 **2 秒**短超时（`HOST_CALL_TIMEOUT_SHORT`）：失败就降级为"无工作区"继续握手，绝不让一个不响应的宿主把启动卡满 20 秒；其余宿主调用仍用 20 秒。

预览分片机制（`src/view.rs` + `tools::preview`）：

- `preview_asset` 把几何/材质/贴图序列化成一个 JSON 载荷，再切成 `<base>.shard.NN.js`，每片严格低于单帧预算（再留 1 KiB 余量 `SHARD_MARGIN`，按最长分片名算路径开销）。
- HTML 骨架本身也走同一条闸门；超了直接报错并建议缩短 `out` 路径（骨架无法分片，因为它是入口）。
- 写入顺序是「先分片、后 HTML」：中途失败时用户手上不会出现一个指向空目录的页面。
- 分片必须与 HTML **放在同一目录**，缺片页面会在界面上提示。
- 三角形预算：单个网格超 `maxTriangles` 时**截断索引并压掉用不到的顶点**（不是整网格丢光），多个网格时先丢小网格、保住大件，所有降级都写在页面 HUD 与工具回包里。
- 贴图超限（单片 6 MiB / 合计 24 MiB）时**不内嵌**，但把数据原样放回 AIR，并在回包里点名，导出仍然完整。
- 预览只画静态网格与材质：**不载入动画轨道**（无消费方，白占分片体积），也不做蒙皮变形；要动画数据请用 `export_asset`。

## 分片读写：为什么要循环，以及上限怎么算

宿主帧闸门没变（1 MiB / 帧），变的是**每次 `host/*` 调用只搬一小片**，大资产靠多次往返拼起来（`src/rpc.rs`）：

- **读**：`READ_WINDOW_BYTES = 512 KiB`，直接取宿主 `MAX_READ_WINDOW_BYTES` 之值——512 KiB base64 后约 683 KB，加路径与字段名仍在一帧的 960 KiB 载荷预算内，所以这一侧真正的瓶颈是宿主窗口而不是帧预算。响应里的 `bytes` / `eof` / `size` 是唯一真相：按回包的 `bytes` 推进 `offset`，`eof` 为真才收工，绝不假设"窗口要多少就回多少"。`size` 与已读字节不一致（文件在读取期间被改）时直接报错，不拼一个错位资产。
- **写**：片长 `write_chunk_bytes` 按路径现算——先把帧预算反推成原始字节（`payload_budget / 4 × 3`），再与 512 KiB 取小，读写两侧用同一片长，排障时"第几片"能直接对上。载荷装得进一帧就照旧整文件写（老宿主也认），装不进才切分片：第 0 片以整替换语义建文件，后续片按 `append`（`offset` 定位）续写。任一分片失败即尽力清理已写的半截文件，回包里给出可读原因而不是留一个大小正确、内容截断的产物。
- **配额实测**：3 MiB 资产读 6 片、预览写出 6 片，单次工具调用最多用掉 26 / 200 次宿主调用，离配额还有余量。
- **上限 `MAX_ASSET_BYTES` = 96 MiB**：按真实能力推算——512 KiB 窗口 × 200 次调用 ≈ 100 MiB，取 96 MiB 留安全边际。超限由**插件自己**报，附上具体大小、上限、以及"这个上限是怎么算出来的"（读满需要 192 次 `host/fs.read`），并建议拆 `.gltf` + 外部 `.bin`；不把问题推给宿主闸门去判违规。此外宿主单次调用还有 120 秒硬超时，96 MiB 属于"能读但很慢"的量级，超大资产仍建议拆分以便反复迭代。

## 旧宿主降级

分片能力是宿主新增的。对着旧宿主跑时，`host/fs.read` / `host/fs.write` 会因为不认 `offset` / `append` 参数而报参数错误，插件据此判定宿主版本过旧并走原有整文件路径：

- 资产本身装得进一帧（约 720 KiB 以内）→ 照常工作，行为与 0.2.0 一致；
- 装不进一帧 → 明确报"宿主版本过旧"，并写清两个数字：资产的真实大小、当前宿主单帧能带回的上限，以及升级宿主即可解决。不会静默截断，也不会拿半截数据去解析。

## 已知限制

1. **超过 96 MiB 的单个资产仍读不进来**：分片读写把旧的天花板（约 720 KiB）抬到了 96 MiB，但不是无限——上限由"宿主单次窗口 × 单次调用配额"决定，超大资产建议拆成 `.gltf` + 外部 `.bin`。另外宿主单次调用有 120 秒硬超时，接近上限的资产即便能读完也会很慢。
2. **旧宿主上仍有约 720 KiB 天花板**：宿主不认 `offset` / `append` 时插件退回整文件路径，此时超过单帧预算的资产会被拦下并提示"宿主版本过旧"。升级宿主即可解除。
3. **HTML 预览不播动画、不做蒙皮**：预览是"看图找问题"的工具，不是播放器。骨骼/权重只在导出里完整保留；视口会按绑定姿态在 GPU 上蒙皮，但不跟时间轴。
4. **预览骨架不能分片**：极长的 `out` 路径（含长目录名）会把骨架预算吃光，工具会直接报错而不是生成半成品。
5. **`maxTriangles` 只影响预览**：导出始终是完整几何，不会因为预览截断而丢数据。
6. **FBX 兼容性取决于 ufbx**：加密/压缩过的老版 FBX、以及 ufbx 未覆盖的扩展属性会降级或跳过，导入期以 issue 形式记录，不静默丢弃。
7. **贴图只搬字节**：插件不转码、不缩放，超大贴图在预览里会被排除（导出不受影响）；视口会解码，但超过 4096×4096 的贴图不解码，画面上退回纯色并在 `notes` 里给原因。
8. **视口不排序半透明、不打 mipmap**：alpha 一律当不透明，远处贴图会有摩尔纹。静态渲染的取舍，不是 bug。
9. **视口截图是协议占位**：`screenshot` 回 `unsupported`，要图请用系统截图。
10. **VRM 只按 glTF 语义导入**：MToon 的描边/toon 明暗、表情名与权重控制、spring bone 物理、lookAt、firstPerson 都不进 AIR（见「VRM」一节的对照表）；这些内容以 issue 形式记录，不会让导入失败。
11. **单进程单线程处理工具调用**：工具在独立线程执行（否则解析期间连宿主回包都收不到），但同一时刻只跑一个工具；并发调用会排队。

## 开发与验证

```powershell
cargo test --release        # 单测：帧预算/accessor 上限/sparse 降级/三角化/蒙皮/分片/三角预算
cargo clippy --release      # 0 error；现存 warning 是未使用的辅助函数与风格建议
python dev\harness.py       # 宿主侧联调：真 1 MiB 闸门 + 分片读写 + 旧宿主降级 + 真 exe
python dev\verify_preview.py
```

`dev/harness.py` 会现场生成夹具（`.tmp-ws/`）：`cube.gltf`、`cube.glb`（同源对照）、`quad.fbx`（四边形三角化 + UV 翻转）、`skin.glb`（2 关节 + IBM + 动画 + 节点 TRS）、`big.glb`（26450 三角形，专压 1 MiB 分片路径）、`huge_1m.glb` / `huge_3m.glb`（1.04 MiB / 2.87 MiB，专压分片读写与 96 MiB 上限之外的诊断）。它自己实现 6 个 `host/*` 方法并带真实帧上限，任何超限帧都会被记为失败——不必开 IDE 就能撞出帧预算问题。

## 版本

- 格式与协议版本：`pluginApi 1.1`、AIRB `v1`、视口会话 `asset3d.session/1`
- 插件版本：见 `CHANGELOG.md`，当前 `0.4.0`
*（内容由AI生成，仅供参考）*
*（内容由AI生成，仅供参考）*
