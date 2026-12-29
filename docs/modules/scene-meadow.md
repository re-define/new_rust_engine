# `scene-meadow` — 风格化三季流转、RVT 步道与 3D 曲面细分雪印场景包

- **所属层级**：Layer 5 — 场景包与宿主应用层（Stylized 3-Season Transition, Unified-Normal Foliage, RVT & Nanite Tessellation Showcase Scene Crate）
- **Crate 路径**：`scenes/meadow`
- **工作区依赖**仅有 `engine-sim` 与 `engine-render-api`。资产、世界、物理、运动、动画、生态和特效由 `engine_sim::authoring` 提供场景构建类型。渲染参数与 RVT 印记来自 `engine_render_api`。依赖测试禁止场景传递引用 `engine-runtime`、`engine-render-core`、`engine-rhi-vulkan`、`ash`、`gpui` 和 `render-*`。

---

## 1. 模块职责与艺术技术亮点

`scene-meadow`（`scenes/meadow/scene.json`）在 18 秒循环中演绎**盛夏 $\to$ 金秋 $\to$ 寒冬**三季流转，集中验证引擎风格化渲染、运行时虚拟纹理（RVT）与 UE6 Nanite 曲面细分三大技术链路：

1. **丘陵、RVT 和立体雪印**。$64\times 64$ 的地形基底包含 8,192 个三角形。`SurfaceAndHeight` 卷覆盖 $256\text{ m}\times 256\text{ m}$，虚拟分辨率为 $8192^2$，每个纹素对应 3.125 cm。泥土步道以 `ColorDecal` 静态印记烘焙在干地底层。入冬后角色每奔跑 $0.48\text{ m}$ 写入一个 `GpuRvtStamp::snow_footprint`，`ClusterTessRast` 与 `TessPatchSplit` 将地面细分为约 2 px 的微三角形，形成凹坑和隆起的雪堤，Niagara 同步发射踏雪烟尘。
2. **外包球面法线传递叶簇与三级渐进落叶**：交叉叶簇网格从外包树冠球体解析传递光滑法线并配合九瓣扇形 SDF Alpha Cutout 纹理，营造蓬松手绘团块光影；入秋至入冬分 `30% / 35% / 35%` 三批渐进凋落直至显露覆雪枯枝。
3. **岩石 4D 无缝位移曲面细分、零实体 GPU 草地（风浪 + RVT 踩踏倒伏）与风格化高饱和明暗交界线（`M_PP_SaturatedPenumbra`）**。
4. **场景层最佳实践**：约 650 株草丛压缩进一个 `FastGeoPage` 并挂载到 Data Layer `MEADOW_GRASS_LAYER = DataLayerId(1)`（"MeadowGrass"），每帧 CPU 草丛变换更新为 **0**；潜水钟本体、告示牌、栅栏与灌木枝干等静止地标以无 `MOVABLE` 标记的 `spawn_prop(..., false)` 挂载，无需逐帧回写静态变换；远景起伏丘陵碎石微散布通过 `engine-procgen` + `HiGenRuntime` 按相机动态增量挂载零实体 `FastGeoPage`；`MeshAcc::finish` 为程序化网格请求 `MeshCpuRetention::ReleaseAfterGpuUpload`。渲染器只在静态非体素 DAG 网格具有匹配的磁盘归档且已完成必要上传、光追构建时回收冷几何。纯内存、风动蒙皮和 RVT 基底等仍保留 CPU 数据；季节道具统一用 `World::set_visible` 隐藏。

---

## 2. 真实源码目录结构

```text
scenes/meadow/
├── scene.json       # 18 秒三季循环镜头与流式/仿真配置清单
└── src/
    ├── lib.rs       # 注册入口、环境与物理地面、RvtWorld、地形及季节系统安装
    ├── landmarks.rs # 潜水钟与树冠、晾衣绳、标牌、篱笆、岩石、灌木和冬季道具的有序装配
    ├── materials.rs # 全部程序化贴图注册与 18 套风格化/RVT/细分材质构建 (MeadowMaterials)
    ├── higen.rs     # 零实体 FastGeoPage 草地 Data Layer、野花散布与远景丘陵 PCG HiGenRuntime 装配
    ├── runner.rs    # 风格化探险者角色骨骼、背负式枪箱 BoneSocketAttachment 与 Mover/UAF 接线
    ├── terrain.rs   # 解析起伏草坡地形高度/法线函数与 64x64 基底网格生成
    ├── assets/      # 潜水钟遗迹、球面法线传递三阶段树冠叶簇与叙事道具网格生成 (mod.rs MeshAcc, diving_bell.rs, foliage.rs, props.rs)
    ├── textures.rs  # 九瓣扇形叶簇 SDF、手绘笔触风化纹理与岩石连续高度位移图程序化合成
    └── season/      # SeasonController 三季曲线与 Data Layer 切换
        ├── mod.rs         # 气候权重、渐显、运动与天气事件
        ├── palette.rs     # 干地调色矩阵与树冠、灌木实例染色
        ├── weather_vfx.rs # 三季 Niagara 预设
        ├── trail.rs       # 步态追踪与 RVT 步道
        └── tests.rs       # 调色锚点与渐显回归
```

---

## 3. 核心算法与数学公式

### 3.1 树冠外包球面法线传递（`src/assets/foliage.rs`）
为消除交叉植物面片的刚硬几何折痕，每个叶簇顶点 $\mathbf{p}_i$ 的法线由树冠外包球心 $\mathbf{c}_{\text{dome}}$ 向上偏置解析导出：
$$\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max\!\big(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|,\ 0.05\big)} + (0,\ 0.22,\ 0)\right)$$

### 3.2 三季平滑权重、RVT 雪印压痕与草丛踩踏恢复（`src/season/mod.rs`）
- **三季时间驱动权重**（$t \in [0, 18)\text{ s}$）：
  $$w_{\text{aut}} = \operatorname{smoothstep}(5.4,\ 6.8,\ t), \qquad w_{\text{win}} = \operatorname{smoothstep}(11.2,\ 12.6,\ t)$$
  `GpuStylizedParams` 控制天空、云层和半影。场景装配时一次性设置物理大气，夜间地平线辉光强度为 0。可见地平线颜色由风格化参数更新，避免改动无效的辉光颜色使天气版本逐帧改变、重置显示和间接光历史。夏花粉、秋落叶、冬飞雪分别由 Niagara 发射器生成。 原生 TAA 在同一抖动位置对齐照明与材质，明暗交界着色进入时间积累，避免机器人与标牌轮廓反复切色。
- **夏秋调色**。`palette.rs` 在装配时用夏季主色、副色和步道色组成列矩阵 $S$，另用秋季主色、副色和同一条步道色组成 $A$。将 $A S^{-1}$ 的三行写入 `GpuWorldSurfaceParams`，每帧只更新 `palette_weight` 为 $w_{\text{aut}}$。在满遮罩区域，线性变换将两种地色及它们的任意混合映射到秋色，保持步道色不变，实际采样受图集 8 位量化影响。草叶继承地色，叶尖也使用同一矩阵。树冠和灌木只在权重变化时写入少量 `TintComponent`，材质基色为中性灰 $255/300$，8 位染色每级对应 $1/300$ 的线性亮度，可精确表示原有两位小数的夏秋端点。
- **入冬覆雪**。`coat_altitude.z` 使用 $w_{\text{win}}^2$，让第一层明亮积雪更加缓慢地出现。冬季保留秋季底色，五枚固定步道贴花常驻地表，在积雪下逐渐淡出。季节循环回盛夏时两项权重归零。
- **避免分页跳亮和历史失效**。Meadow 的 RVT 有 $16^2=256$ 个物理页，每帧可烘焙 16 页，脏页积压时上限 32 页。若每次改变季节都重烘，满池轮转需要 8 帧。调色和雪量通过逐帧参数传递，地形、草叶和岩石接触带同步变化，无需发布新材质或重置显示历史。新增脚印、踩踏和印记清理仍按世界空间脏区刷新，真实材质热编辑继续触发原有失效流程。
- **GPU 草丛风浪（P3）**：草丛网格经 `engine_sim::authoring::skin_foliage_mesh` 绑定 12 骨植物骨架，`FastGeoInstance` 带 `EntityTags::WIND_ANIMATED`，由共享 32 变体风场调色板在 GPU 蒙皮摆动（零 WPO、带精确运动矢量）。
- **GPU RVT 踩踏倒伏（P3）**：夏秋两季角色每移动 $0.32\text{ m}$ 写入一个 `GpuRvtStamp::grass_trample`（复用 `HeightSculpt` 种类，`disp_delta = 0`，仅降低 `HeightDisp.z` cavity AO，强度 $0.62$、半径 $0.95\text{ m}$）。草材质带 `RVT_SAMPLE_HEIGHT | VERTEX_PALETTE` 且非 `RVT_WRITER`，顶点阶段 `rvtSampleFoliageTrample` 读取踩踏量 $\tau = \operatorname{saturate}(1.45(1 - \text{ao}))$ 与 AO 四邻差分梯度方向 $\hat{\mathbf{g}}$，按叶片高度 $v = \text{uv}.y$ 计算 $b = \tau v$：
  $$y' = y\,(1 - 0.72\,b), \qquad \mathbf{p}' = \mathbf{p} + 0.28\,b\,\mathbf{M}^{-1}(\hat g_x, 0, \hat g_z)$$
  `shaders/geometry/cluster_mesh.slang`、`shaders/geometry/cluster_soft_rast.slang`、`shaders/geometry/geometry_vis.slang` 与 `shaders/material/material_resolve.slang` 使用同一公式（`applyClusterRvtFoliageTrample` / `rvtSampleFoliageTrample`，当前/上一帧同偏移），使全场景 100% 道具、角色与 641 株草丛统一运行在 Cluster DAG（零传统索引绘制）下仍保持可见性与材质重建完全一致。季节切换（夏秋踩踏 ↔ 冬季雪印）时清空动态图章。
- **冬季草地 O(1) 卸载**：$w_{\text{win}} > 0.65$ 时 `MEADOW_GRASS_LAYER` 切到 `DataLayerState::Loaded`（卸下 FastGeo 页），否则 `Activated`。

---

### 3.3 季节系统的更新范围

- `MeadowClock` 通过 `OnceLock<f64>` 让跑者和季节控制器共享同一起点。`SeasonControllerDesc` 持有固定的场景绑定，控制器单独保存轨迹、印记模式和五组渐显权重。
- 每帧计算三组树叶、野花和冬季道具的目标比例。灌木与最早、最晚两组落叶共享权重。比例稳定时跳过整组 ECS 遍历，跨越 0.02 阈值才切换可见性，渐显终点始终恢复完整基础缩放。随风摆动的衣物独立更新。
- 跑者通过 `World::spatial_sample` 一次取得高精度位置和朝向。五枚固定步道贴花使用数组，天气系统仅在有飘落或脚步事件时取得可变特效资源。
- 角色骨架必须提供 `spine` 挂点，缺失时载入返回错误。晾衣绳几何与衣物锚点共用 `clothesline_point`，地标与散布系统复用相同的排除区坐标。

---

## 4. 相关文档

- 纯 CPU 场景包构建契约：[engine-sim.md](engine-sim.md)
- 零 Vulkan 渲染配置与 RVT API：[engine-render-api.md](engine-render-api.md)
- GPU Nanite 曲面细分管线（`ClusterTessRast` / `TessPatchSplit`）：[render-geometry.md](render-geometry.md)
- RVT 俯视烘焙与 `GpuRvtStamp` 终态合成：[render-material.md](render-material.md)
- 风格化积云天穹与高饱和半影后处理：[render-effects.md](render-effects.md)、[render-post.md](render-post.md)
