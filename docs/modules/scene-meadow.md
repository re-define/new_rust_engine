# `scene-meadow` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`scene-meadow`（仓库路径 `scenes/meadow/`，清单标题 **`Stylized Diving Bell Meadow | Four Seasons & Interactive Foliage`**）是 `NewRustEngine` 位于 **场景内容层（Layer 5 · Scene Package Layer）** 的风格化全流程展示场景，参照 UE5 风格化四季与交互演示工作流（[BV1FHCczFEpZ](https://www.bilibili.com/video/BV1FHCczFEpZ/)）构建。与写实都市压测场 `scene-afterlight` 及北欧峡湾自然场景 `scene-kovir` 形成互补，`scene-meadow` 专注验证引擎在非写实绘本风渲染、动态季相演进与实时地形/植被交互上的通用架构能力：

- **全程序化风格化场景资产与纹理**：零外部大型静态模型依赖，全部环境几何（倾斜锈蚀潜水钟、破口大树与三级渐进树冠、18 株灌木、760 簇交互草丛、115 簇野花、晾衣绳与 4 件彩衣、警示牌、4 段倾斜铁丝网围栏、14 组切面巨岩、冬季雪人与旅行背包）与 5 张风格化 2D 纹理均在加载期确定性生成。
- **数据驱动风格化渲染管线验证**：通过标准 ECS 资源 `GpuStylizedParams`、`GpuWorldSurfaceParams`、`GpuAtmosphereParams` 与材质标志 `ShadingModel::TOON`、`MaterialFlags::VERTEX_PALETTE | TOP_COAT | WORLD_DISPLACEMENT`，在不修改渲染器业务分支的前提下组合出卡通软明暗、后处理高饱和半影（`M_PP_SaturatedPenumbra`）、吉卜力高耸积云与无缝地平线雾。
- **18 秒夏 $\to$ 秋 $\to$ 冬三季实时演进**：自定义 ECS 系统 `MeadowSeasonController`（`Phase::LateTransform`）统一编排天空/云层、半影色阶、顶面积雪、材质调色板、三级渐进落叶与 UE6 Niagara GPU 天气粒子。
- **双模式角色地面交互**：复用 UAF 探索者骨架（`ShadingModel::TOON` + `BoneSocketAttachment` 武器箱），在夏/秋季经 `GroundTrailField` 实时压倒草丛并弹性回弹，在冬季经 `SnowDisplacementMap` 驱动真实 GPU 顶点位移与 4-tap 法线扰动雕刻 3D 雪地靴坑与挤出雪垄。

> 完整的渲染着色器数学推导、后处理半影公式与视觉迭代复盘请参阅专题手册：[风格化渲染管线与潜水钟草甸场景技术手册](../stylized-meadow.md)。

---

## 2. 代码架构与真实文件布局

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../scenes/meadow/Cargo.toml) | crate 清单 (`scene-meadow`) | 仅依赖 `engine-runtime`、`engine-render-core`、`engine-world`、`engine-assets`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-vfx` 等公共接口 |
| [scene.json](../../scenes/meadow/scene.json) | 场景清单 (`version: 1`, `builder: "meadow"`, `npcs: 0`) | 配置 128 m 流送分区、物理/动画/Mover 激活距离迟滞，以及 9 关键帧 `18.0 s` 巡游镜头（$\text{FOV}_y = 50^\circ$） |
| [src/lib.rs](../../scenes/meadow/src/lib.rs) | `register`、`build`、`spawn_stylized_runner`、`sample_meadow_sky` | 初始化夏日 `RenderConfig`、3/4 左上斜阳、静态物理地平面、程序化纹理/材质与全部场景实体，注册 UAF 探索者、Niagara 天气系统与 `MeadowSeasonController` |
| [src/terrain.rs](../../scenes/meadow/src/terrain.rs) | `terrain_height`、`terrain_normal`、`map_focused_axis`、`build_meadow_terrain_mesh` | 解析柔和丘陵高度场（中央 $r < 6.2\text{ m}$ 平滑归零至 $y = 0$）与非均匀聚焦 `192×192` 地形网格（核心区 `~0.15 m` 顶点间距） |
| [src/textures.rs](../../scenes/meadow/src/textures.rs) | `build_rusted_metal_texture`、`build_leaf_cluster_alpha_texture`、`build_warning_sign_texture`、`build_no_walk_sign_texture`、`build_chainlink_fence_texture` | 程序化生成 512×512 厚涂锈蚀船板、256×256 九瓣有机 SDF 叶簇 Alpha-Cutout、警示牌与菱形铁丝网纹理 |
| [src/assets.rs](../../scenes/meadow/src/assets.rs) | `MeshAcc`、`build_diving_bell_*`、`build_canopy_leaf_stages`、`build_stylized_bush_meshes`、`build_grass_tuft_mesh`、`build_winter_snowman_and_backpack_meshes` | 生成全部程序化网格，包含统一球顶法线传递（`push_unified_normal_leaf_cluster`）与 3 级渐进落叶拆分 |
| [src/season.rs](../../scenes/meadow/src/season.rs) | `MeadowClock`、`SeasonController`、`GroundTrailField`、`SnowDisplacementMap`、`MeadowRunnerBehavior`、4 套 Niagara VFX 工厂 | 驱动 18 s 三季演进、2% 量化材质热更、3 级落叶与季节道具显隐、760 簇交互草地压倒、128×128 GPU 雪地足迹位移图雕刻与天气粒子突发 |

---

## 3. 核心算法原理与数学公式

### 3.1 非均匀聚焦 `192×192` 地形坐标映射（`terrain.rs`）

为兼顾远方 $\pm 120\text{ m}$ 宽阔山丘与前景雪地足迹的几何雕刻精度，`map_focused_axis` 将参数域 $u \in [0.18, 0.82]$ 线性聚焦至中央交互区（$x \in [-10, +10]\text{ m}$、$z \in [-8, +10]\text{ m}$，顶点间距 $\approx 0.15\text{ m}$），外侧以三次曲线拉伸至地平线：

$$
f(u) = \begin{cases}
c_{\text{lo}} - (c_{\text{lo}} - x_{\text{neg}})(0.20\,t_1 + 0.80\,t_1^3), & u < 0.18,\; t_1 = \frac{0.18 - u}{0.18} \\
c_{\text{lo}} + (c_{\text{hi}} - c_{\text{lo}})\frac{u - 0.18}{0.64}, & 0.18 \le u \le 0.82 \\
c_{\text{hi}} + (x_{\text{pos}} - c_{\text{hi}})(0.20\,t_2 + 0.80\,t_2^3), & u > 0.82,\; t_2 = \frac{u - 0.82}{0.18}
\end{cases}
$$

中央活动区 $r = \sqrt{x^2 + (z - 1.2)^2} < 6.2\text{ m}$ 经 Smoothstep 阻尼平滑归零至 $y = 0.0\text{ m}$，保证物理底板、UAF 角色脚底与 GPU 位移贴图基准面精确重合。

### 3.2 统一球顶法线传递与三级渐进落叶（`assets.rs`）

树冠与灌木的每簇交叉叶面片顶点法线直接由其外包光滑穹顶中心 $\mathbf{c}_{\text{dome}}$ 传递，消除碎片化受光跳变：

$$
\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|, 0.05)} + (0, 0.22, 0)\right)
$$

535 簇树冠叶丛按 `i % 10` 切分为 `Stage0 (30%)` / `Stage1 (35%)` / `Stage2 (35%)`，在 `SeasonController` 中分别于 $t \in [6.2, 7.3]\text{ s}$、$[8.6, 9.8]\text{ s}$、$[11.1, 12.1]\text{ s}$ 渐进退场，入冬后仅留被 `MAT_FLAG_TOP_COAT` 积雪覆盖的裸枝。

### 3.3 实时草地压倒与冬季 `128×128` 位移贴图雪地足迹（`season.rs`）

1. **草地压倒与 5 秒弹性恢复**：每步 $0.32\text{ m}$ 写入 `GroundTrailField`（上限 64 槽、寿命 $5.0\text{ s}$），对半径 $1.15\text{ m}$ 内的草丛施加 Smoothstep 径向压弯（最大 $1.28\text{ rad} \approx 73.3^\circ$）与 $1 - 0.35\,w$ 高度压缩，叠加世界行波微风。
2. **冬季 3D 雪地靴坑与挤出雪垄**：当 `winter_w > 0.55` 且每步跨距 $\ge 0.48\text{ m}$ 时，`SnowDisplacementMap` 在覆盖 `20 m × 18 m`（振幅 $A_{\max} = 0.32\text{ m}$）的 `128×128` 线性 RGBA8 高度图上沿步向雕刻椭圆靴坑与外缘雪垄：

$$
r_{\text{boot}} = \sqrt{\left(\frac{d_{\parallel}}{0.38}\right)^2 + \left(\frac{d_{\perp}}{0.25}\right)^2}, \qquad
h_{\text{norm}} = \begin{cases}
-0.96\,(1 - r_{\text{boot}}^2)^{0.80}, & r_{\text{boot}} < 1.0 \\
+0.38\,\sin^{1.15}\!\left(\pi\frac{r_{\text{boot}} - 1.0}{0.85}\right), & 1.0 \le r_{\text{boot}} < 1.85 \land h_{\text{cur}} \ge -0.05
\end{cases}
$$

随后以 `assets.insert_with_id` 原地热更新至 Direct-Bindless GPU 贴图，触发 `geometry_vis.slang` + `material_resolve.slang` 双阶段对称顶点位移与 `material_eval.slang` 4-tap 有限差分法线扰动和冰蓝凹坑着色。

---

## 4. 运行时逻辑与执行流程

```mermaid
flowchart TD
    M["scene.json (9 关键帧 18s 轨道 + 128m 分区)"] --> Build["scene_meadow::build"]
    Build --> Tex["textures.rs: 5 张程序化纹理 + 128×128 中性雪地高度图"]
    Build --> Geo["terrain.rs + assets.rs: 192×192 聚焦地形 + 潜水钟/树冠/灌木/760 草丛/叙事道具"]
    Build --> Char["spawn_stylized_runner: Pico UAF 骨架 (SHADING_TOON) + GunCase BoneSocketAttachment"]
    Build --> Vfx["注册 4 套 Niagara GPU VFX (Pollen / AlphaBlend Leaves / Snow / StepPuff)"]
    Tex --> Sys["注册 MeadowSeasonController (Phase::LateTransform)"]
    Geo --> Sys
    Char --> Sys
    Vfx --> Sys
    Sys --> Tick["每帧演化: GpuStylizedParams / WorldSurface / 量化材质热更 / 3级落叶 / 草地压倒 / 雪地高度图热上传 / Niagara 突发"]
    Tick --> Sync["EngineRuntime::extract_render_snapshot 自动同步至 RenderConfig 与双缓冲 UBO"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **最小暴露接口**：仅对外导出 `scene_meadow::register(&mut SceneRegistry<SceneClock>)`，由 [`apps/citadel-studio/src/packages.rs`](../../apps/citadel-studio/src/packages.rs) 统一装配。
- **零反向依赖红线**：严格遵守 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) 约束，底层所有 `engine-*` 与 `render-*` crate 对 `scene-meadow` 完全无感知。
- **通用资源驱动接口**：全部风格化视觉效果均通过通用 `GpuStylizedParams`、`GpuWorldSurfaceParams`、`GpuAtmosphereParams` 与 `MaterialFlags::WORLD_DISPLACEMENT` 驱动，任何其他场景包均可零侵入复用同一套能力。

---

## 6. 验证命令与实测基准数据

### 6.1 常用运行与验证命令

```powershell
# 交互式 GPUI Studio 漫游
cargo run --release -p citadel-studio -- --scene meadow

# Vulkan 资源与 Sync2 屏障完整性校验
.\target\release\citadel-studio.exe --scene meadow --validate-resources

# 导出 3 个标准季节审计机位（summer_hero / autumn_hero / winter_hero）
.\target\release\citadel-studio.exe --scene meadow --shots target/shots/meadow

# 录制 18 秒三季演进展示视频（1280×720 @ 30 FPS）
.\target\release\citadel-studio.exe --scene meadow --record-video captures/stylized_meadow_showcase.mp4 --fps 30 --seconds 18
```

### 6.2 实测性能数据（RTX 5070 · 1280×720 · 18 s 完整三季录屏）

| 实测维度 | 结果 |
| :--- | :--- |
| **平均帧耗时（GT / RT / RHI）** | **`0.35 ms` / `3.19 ms` / `4.24 ms`（≈ 235 FPS）** |
| **帧间亮度跳变 (`Avg dLuma`)** | **`0.180 / 255`** |
| **资源生命周期校验 (`--validate-resources`)** | **`faults: 0`**（`created: 666, live: 0, destroyed: 666, checked_references: 35688`） |
| **Clippy & Studio 场景发现单测** | `clippy -D warnings` 零警告；`packages::tests` 通过 |
