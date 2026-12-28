# `scene-meadow` — 吉卜力风格化四季流转、RVT 步道与 3D 曲面细分雪印场景包

- **所属层级**：Layer 5 — 场景包与宿主应用层（Stylized 3-Season Transition, Unified-Normal Foliage, RVT & Nanite Tessellation Showcase Scene Crate）
- **Crate 路径**：`scenes/meadow`
- **工作区依赖**：`engine-core`、`engine-assets`、`engine-procgen`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-vfx`、`engine-render-api`、`engine-sim`（**CI 传递闭包强制断言零 `engine-runtime`、`engine-render-core`、`engine-rhi-vulkan`、`ash` 及任何 `render-*` 着色器依赖**）。

---

## 1. 模块职责与艺术技术亮点

`scene-meadow`（`scenes/meadow/scene.json`）在 18 秒无缝循环中演绎**盛夏 $\to$ 金秋 $\to$ 寒冬**三季流转，集中验证引擎风格化渲染、运行时虚拟纹理（RVT）与 UE6 Nanite 曲面细分三大技术链路：

1. **解析丘陵基底 + `3.125 cm/texel` RVT + Nanite 曲面细分 3D 雪地足迹**：仅用 $64\times 64$（8,192 三角形）轻量 `DAG_ELIGIBLE` 地形基底配合覆盖 $256\text{ m}\times 256\text{ m}$、虚拟分辨率 $8192^2$ 的 `SurfaceAndHeight` `RvtWorld`。夏秋两季将磨损泥土步道以 `ColorDecal` 图章零重绘烘焙进 RVT；入冬后角色每奔跑 $0.48\text{ m}$ 向 RVT 压入椭圆凹坑与正弦隆起雪堤 `GpuRvtStamp::snow_footprint`，由 GPU `ClusterTessRast` / `TessPatchSplit` 实时细分为 ~2 px 微三角形雕刻出真实立体雪印并激发 Niagara 踏雪烟尘。
2. **外包球面法线传递叶簇与三级渐进落叶**：交叉叶簇网格从外包树冠球体解析传递光滑法线并配合九瓣扇形 SDF Alpha Cutout 纹理，营造蓬松手绘团块光影；入秋至入冬分 `30% / 35% / 35%` 三批渐进凋落直至显露覆雪枯枝。
3. **岩石 4D 无缝位移曲面细分、零实体 GPU 草地（风浪 + RVT 踩踏倒伏）与风格化高饱和明暗交界线（`M_PP_SaturatedPenumbra`）**。
4. **场景层最佳实践**：约 650 株草丛压缩进一个 `FastGeoPage` 并挂载到 Data Layer `MEADOW_GRASS_LAYER = DataLayerId(1)`（"MeadowGrass"），每帧 CPU 草丛变换更新为 **0**；潜水钟本体、告示牌、栅栏与灌木枝干等静止地标以无 `MOVABLE` 标记的 `spawn_prop(..., false)` 挂载（零每帧 `GpuPrevModel` 写入，稳定态 `DirtyPatches = 13/f`）；远景起伏丘陵碎石微散布通过 `engine-procgen` + `HiGenRuntime` 按相机动态增量挂载零实体 `FastGeoPage`；静态程序化网格自动启用 `MeshCpuRetention::ReleaseAfterGpuUpload` 在上传后释放冷 CPU 几何内存；季节道具统一用 `World::set_visible` 隐藏。

---

## 2. 真实源码目录结构

```text
scenes/meadow/
├── scene.json       # 18 秒三季循环镜头与流式/仿真配置清单
└── src/
    ├── lib.rs       # register() 入口、统一 spawn_prop、RvtWorld 配置与场景地标装配
    ├── materials.rs # 全部程序化贴图注册与 18 套风格化/RVT/细分材质构建 (MeadowMaterials)
    ├── higen.rs     # 零实体 FastGeoPage 草地 Data Layer、野花散布与远景丘陵 PCG HiGenRuntime 装配
    ├── runner.rs    # 风格化探险者角色骨骼、背负式枪箱 BoneSocketAttachment 与 Mover/UAF 接线
    ├── terrain.rs   # 解析起伏草坡地形高度/法线函数与 64x64 基底网格生成
    ├── assets/      # 潜水钟遗迹、球面法线传递三阶段树冠叶簇与叙事道具网格生成 (mod.rs MeshAcc, diving_bell.rs, foliage.rs, props.rs)
    ├── textures.rs  # 九瓣扇形叶簇 SDF、手绘笔触风化纹理与岩石连续高度位移图程序化合成
    └── season/      # SeasonController 四季曲线插值与 Data Layer 切换 (mod.rs, weather_vfx.rs 四季 Niagara 预设, trail.rs 步态追踪/RVT 步道/Runner 行为)
```

---

## 3. 核心算法与数学公式

### 3.1 树冠外包球面法线传递（`src/assets.rs`）
为消除交叉植物面片的刚硬几何折痕，每个叶簇顶点 $\mathbf{p}_i$ 的法线由树冠外包球心 $\mathbf{c}_{\text{dome}}$ 向上偏置解析导出：
$$\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max\!\big(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|,\ 0.05\big)} + (0,\ 0.22,\ 0)\right)$$

### 3.2 三季平滑权重、RVT 雪印压痕与草丛踩踏恢复（`src/season.rs`）
- **四季时间驱动权重**（$t \in [0, 18)\text{ s}$）：
  $$w_{\text{aut}} = \operatorname{smoothstep}(5.4,\ 6.8,\ t), \qquad w_{\text{win}} = \operatorname{smoothstep}(11.2,\ 12.6,\ t)$$
  同步插值 `GpuStylizedParams`（天顶/地平线色阶、7 塔花椰菜积云覆盖度与冷暖半影色偏）、`GpuWorldSurfaceParams`（`MAT_FLAG_TOP_COAT` 积雪厚度）、2% 量化步长的世界材质调色板刷新以及夏花粉 / 秋落叶 / 冬飞雪三套 Niagara 粒子系统。
- **GPU 草丛风浪（P3）**：草丛网格经 `engine_assets::foliage::skin_foliage_mesh` 绑定 12 骨植物骨架，`FastGeoInstance` 带 `EntityTags::WIND_ANIMATED`，由共享 32 变体风场调色板在 GPU 蒙皮摆动（零 WPO、带精确运动矢量）。
- **GPU RVT 踩踏倒伏（P3）**：夏秋两季角色每移动 $0.32\text{ m}$ 写入一个 `GpuRvtStamp::grass_trample`（复用 `HeightSculpt` 种类，`disp_delta = 0`，仅降低 `HeightDisp.z` cavity AO，强度 $0.62$、半径 $0.95\text{ m}$）。草材质带 `RVT_SAMPLE_HEIGHT | VERTEX_PALETTE` 且非 `RVT_WRITER`，顶点阶段 `rvtSampleFoliageTrample` 读取踩踏量 $\tau = \operatorname{saturate}(1.45(1 - \text{ao}))$ 与 AO 四邻差分梯度方向 $\hat{\mathbf{g}}$，按叶片高度 $v = \text{uv}.y$ 计算 $b = \tau v$：
  $$y' = y\,(1 - 0.72\,b), \qquad \mathbf{p}' = \mathbf{p} + 0.28\,b\,\mathbf{M}^{-1}(\hat g_x, 0, \hat g_z)$$
  `shaders/geometry/cluster_mesh.slang`、`shaders/geometry/cluster_soft_rast.slang`、`shaders/geometry/geometry_vis.slang` 与 `shaders/material/material_resolve.slang` 使用同一公式（`applyClusterRvtFoliageTrample` / `rvtSampleFoliageTrample`，当前/上一帧同偏移），使全场景 100% 道具、角色与 641 株草丛统一运行在 Cluster DAG（零传统索引绘制）下仍保持可见性与材质重建完全一致。季节切换（夏秋踩踏 ↔ 冬季雪印）时清空动态图章。
- **冬季草地 O(1) 卸载**：$w_{\text{win}} > 0.65$ 时 `MEADOW_GRASS_LAYER` 切到 `DataLayerState::Loaded`（卸下 FastGeo 页），否则 `Activated`。

---

## 4. 相关文档

- 纯 CPU 场景包构建契约：[engine-sim.md](engine-sim.md)
- 零 Vulkan 渲染配置与 RVT API：[engine-render-api.md](engine-render-api.md)
- GPU Nanite 曲面细分管线（`ClusterTessRast` / `TessPatchSplit`）：[render-geometry.md](render-geometry.md)
- RVT 俯视烘焙与 `GpuRvtStamp` 终态合成：[render-material.md](render-material.md)
- 风格化积云天穹与高饱和半影后处理：[render-effects.md](render-effects.md)、[render-post.md](render-post.md)
