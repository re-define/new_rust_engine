# `scene-meadow` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`scene-meadow`（仓库路径 `scenes/meadow/`，清单标题 **`Stylized Diving Bell Meadow | Four Seasons & Interactive Foliage`**）是 `NewRustEngine` 位于 **场景内容层（Layer 5 · Scene Package Layer）** 的风格化全流程展示场景，参照 UE5 风格化四季与交互演示工作流（[BV1FHCczFEpZ](https://www.bilibili.com/video/BV1FHCczFEpZ/)）构建。与写实都市压测场 `scene-afterlight` 形成互补，`scene-meadow` 专注验证引擎在非写实绘本风渲染、系统性 RVT、动态季相演进与实时地形/植被交互上的通用架构能力：

- **全程序化风格化场景资产与纹理**：零外部大型静态模型依赖，全部环境几何（倾斜锈蚀潜水钟、破口大树与三级渐进树冠、18 株灌木、760 簇交互草丛、115 簇野花、晾衣绳与 4 件彩衣、警示牌、4 段倾斜铁丝网围栏、14 组水密平滑法线 NDAG 巨岩、冬季雪人与旅行背包）与 6 张风格化 2D 纹理（含无缝可平铺 `256×256` 线性巨岩位移高度图）均在加载期确定性生成。
- **数据驱动风格化渲染、系统性 RVT 与 UE6 Nanite Tessellation 验证**：通过标准 ECS 资源 `GpuStylizedParams`、`GpuWorldSurfaceParams`、`GpuAtmosphereParams`、`RvtWorld`（`256 m × 256 m` / `8192²` / `3.125 cm/texel`）与材质标志 `ShadingModel::TOON`、`MaterialFlags::VERTEX_PALETTE | TOP_COAT | RVT_* | TESSELLATE_DISPLACE | TESSELLATE_PN | TESSELLATE_HEIGHT_MAP`，在不修改渲染器业务分支的前提下组合出卡通软明暗、高饱和半影（`M_PP_SaturatedPenumbra`）、吉卜力高耸积云、零 Overdraw 土路贴花、草地 RVT 融地、巨岩高度贴图/PN 曲面细分雕塑与轻量 `64×64` NDAG 地形的动态 3D 雪地足迹细分。
- **18 秒夏 $\to$ 秋 $\to$ 冬三季实时演进**：自定义 ECS 系统 `MeadowSeasonController`（`Phase::LateTransform`）统一编排天空/云层、半影色阶、顶面积雪、材质调色板、RVT 季节全量失效、土路雪掩切换、三级渐进落叶与 UE6 Niagara GPU 天气粒子。
- **双模式角色地面交互**：复用 UAF 探索者骨架（`ShadingModel::TOON` + `BoneSocketAttachment` 武器箱），在夏/秋季经 `GroundTrailField` 实时压倒草丛并弹性回弹，在冬季经 `GpuRvtStamp::snow_footprint` + `request_preload` 驱动系统性 RVT 分页 GPU 顶点位移与 4-Tap 法线扰动雕刻 3D 雪地靴坑与挤出雪垄。

> 完整的渲染着色器数学推导与视觉迭代复盘请参阅：[风格化渲染管线与潜水钟草甸场景技术手册](../stylized-meadow.md) · [系统性 RVT 技术手册](../rvt.md)。

---

## 2. 代码架构与真实文件布局

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../scenes/meadow/Cargo.toml) | crate 清单 (`scene-meadow`) | 仅依赖 `engine-runtime`、`engine-render-core`、`engine-world`、`engine-assets`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-vfx` 等公共接口 |
| [scene.json](../../scenes/meadow/scene.json) | 场景清单 (`version: 1`, `builder: "meadow"`, `npcs: 0`) | 配置 128 m 流送分区、物理/动画/Mover 激活距离迟滞，以及 9 关键帧 `18.0 s` 巡游镜头（$\text{FOV}_y = 50^\circ$） |
| [src/lib.rs](../../scenes/meadow/src/lib.rs) | `register`、`build`、`spawn_stylized_runner`、`sample_meadow_sky` | 初始化夏日 `RenderConfig`、3/4 左上斜阳、静态物理地平面、`MeadowWorldRvt` 体积与磨损土路 `ColorDecal`、程序化纹理/材质（标注 `RVT_*` 角色）与全部场景实体，注册 UAF 探索者、Niagara 天气系统与 `MeadowSeasonController` |
| [src/terrain.rs](../../scenes/meadow/src/terrain.rs) | `terrain_height`、`terrain_normal`、`build_meadow_terrain_mesh` | 解析柔和丘陵高度场（中央 $r < 6.2\text{ m}$ 平滑归零至 $y = 0$）与轻量均匀 `64×64` NDAG 地形基础网格（`DAG_ELIGIBLE \| RETAIN_BASE_BUFFERS`，8,192 基三角，较旧预加密方案轻 9×，由 UE6 Nanite Tessellation 实时细分至 ~2 px 微三角） |
| [src/textures.rs](../../scenes/meadow/src/textures.rs) | `build_rusted_metal_texture`、`build_leaf_cluster_alpha_texture`、`build_warning_sign_texture`、`build_no_walk_sign_texture`、`build_chainlink_fence_texture`、`build_rock_displacement_texture` | 程序化生成 512×512 厚涂锈蚀船板、256×256 九瓣有机 SDF 叶簇 Alpha-Cutout、警示牌、菱形铁丝网与极点渐隐无缝 256×256 线性岩层位移高度图 |
| [src/assets.rs](../../scenes/meadow/src/assets.rs) | `MeshAcc`、`build_diving_bell_*`、`build_canopy_leaf_stages`、`build_stylized_bush_meshes`、`build_grass_tuft_mesh`、`build_winter_snowman_and_backpack_meshes` | 生成全部程序化网格，包含统一球顶法线传递（`push_unified_normal_leaf_cluster`）与 3 级渐进落叶拆分 |
| [src/season.rs](../../scenes/meadow/src/season.rs) | `MeadowClock`、`SeasonController`、`GroundTrailField`、`meadow_footpath_stamps`、`MeadowRunnerBehavior`、4 套 Niagara VFX 工厂 | 驱动 18 s 三季演进、2% 量化材质热更与 RVT 全量失效、土路雪掩切换、3 级落叶与季节道具显隐、760 簇交互草地压倒、冬季 `GpuRvtStamp::snow_footprint` 实时雕刻与天气粒子突发 |

---

## 3. 核心算法原理与数学公式

### 3.1 轻量均匀 `64×64` NDAG 地形与 UE6 Nanite Tessellation 动态细分（`terrain.rs`）

早期方案依赖静态非均匀加密的 `192×192` 传统网格（73,728 基三角）才能在主角周围雕刻雪坑。现在 `build_meadow_terrain_mesh` 直接生成均匀 `64×64`（仅 **8,192 基三角，减重 9×**）的 `DAG_ELIGIBLE | RETAIN_BASE_BUFFERS` 网格：
- `RETAIN_BASE_BUFFERS` 保留轻量基础顶点/索引缓冲供 `RvtBake` 顶视光栅化；
- 主视口则走完整 UE6 对标 Nanite Tessellation（`ClusterTessRast` Immediate Dice + 6 级递归 `TessPatchSplit` + `TessPatchRasterize`），在相机/角色附近任意位置自适应细分出 ~2 px 级微三角形并采样 RVT `HeightDisp.g` 雕刻 3D 雪地靴坑与 Phong/PN 丘陵曲面，远景自动折减至低细分。
- 同理，14 组 `MeadowBoulder` 采用水密焊接平滑法线 NDAG 网格并启用 `TESSELLATE_DISPLACE | TESSELLATE_PN | TESSELLATE_HEIGHT_MAP` + `rock_disp_tex` 实现零裂缝 3D 岩层浮雕。

中央活动区 $r = \sqrt{x^2 + (z - 1.2)^2} < 6.2\text{ m}$ 经 Smoothstep 阻尼平滑归零至 $y = 0.0\text{ m}$，保证物理底板、UAF 角色脚底与 GPU 位移贴图基准面精确重合。

### 3.2 统一球顶法线传递与三级渐进落叶（`assets.rs`）

树冠与灌木的每簇交叉叶面片顶点法线直接由其外包光滑穹顶中心 $\mathbf{c}_{\text{dome}}$ 传递，消除碎片化受光跳变：

$$
\mathbf{n}_i = \operatorname{normalize}\!\left(\frac{\mathbf{p}_i - \mathbf{c}_{\text{dome}}}{\max(\|\mathbf{p}_i - \mathbf{c}_{\text{dome}}\|, 0.05)} + (0, 0.22, 0)\right)
$$

535 簇树冠叶丛按 `i % 10` 切分为 `Stage0 (30%)` / `Stage1 (35%)` / `Stage2 (35%)`，在 `SeasonController` 中分别于 $t \in [6.2, 7.3]\text{ s}$、$[8.6, 9.8]\text{ s}$、$[11.1, 12.1]\text{ s}$ 渐进退场，入冬后仅留被 `MAT_FLAG_TOP_COAT` 积雪覆盖的裸枝。

### 3.3 实时草地压倒与系统性 RVT 3D 雪地足迹（`season.rs`）

1. **草地压倒与 5 秒弹性恢复**：每步 $0.32\text{ m}$ 写入 `GroundTrailField`（上限 64 槽、寿命 $5.0\text{ s}$），对半径 $1.15\text{ m}$ 内的草丛施加 Smoothstep 径向压弯（最大 $1.28\text{ rad} \approx 73.3^\circ$）与 $1 - 0.35\,w$ 高度压缩，叠加世界行波微风；草丛通过 `MAT_FLAG_RVT_SAMPLE_SURFACE` 实时继承脚下 RVT 地面色与土路边缘过渡。
2. **冬季 RVT 分页 3D 雪地靴坑与挤出雪垄**：当 `winter_w > 0.55` 且每步跨距 $\ge 0.48\text{ m}$ 时，`SeasonController` 向 `RvtWorld` 提交 64 B `GpuRvtStamp::snow_footprint` 并调用 `request_preload`；GPU `cs_rvt_finalize` 在 `3.125 cm/texel` 的 Mip 0 物理瓦片中直接烘焙凹坑（`-0.30 m`）与挤出雪垄（`+0.12 m`）：

$$
r = \sqrt{\left(\frac{d_{\parallel}}{0.38}\right)^2 + \left(\frac{d_{\perp}}{0.25}\right)^2}, \qquad
\Delta y(r) = \begin{cases}
-0.30\,(1 - r^2)^{0.80}\text{ m}, & r < 1.0 \\
+0.12\,\sin^{1.15}\!\left(\pi\frac{r - 1.0}{0.85}\right)\text{ m}, & 1.0 \le r < 1.85 \land \Delta y_{\text{cur}} \ge -0.02
\end{cases}
$$

随后由 Nanite Tessellation（`evaluateTessDomain`）同步执行 `rvtSampleDisplacementDelta` 微三角位移、由 `material_resolve.slang` 运行 2 次迭代 `computeDisplacedBary` 还原重心坐标与零抖动运动矢量，并由 `material_eval.slang` `rvtApplyHeightDetail` 执行 4-Tap 有限差分法线扰动（详见 [系统性 RVT 手册](../rvt.md) 与 [`render-geometry` 手册](./render-geometry.md)）。

---

## 4. 运行时逻辑与执行流程

```mermaid
flowchart TD
    M["scene.json (9 关键帧 18s 轨道 + 128m 分区)"] --> Build["scene_meadow::build"]
    Build --> Tex["textures.rs: 6 张程序化纹理 (含岩层位移高度图) + RvtWorld (MeadowWorldRvt + 磨损土路 ColorDecal)"]
    Build --> Geo["terrain.rs + assets.rs: 64×64 NDAG 细分地形 + 水密 NDAG 细分巨岩 + 潜水钟/树冠/灌木/760 草丛/叙事道具"]
    Build --> Char["spawn_stylized_runner: Pico UAF 骨架 (SHADING_TOON) + GunCase BoneSocketAttachment"]
    Build --> Vfx["注册 4 套 Niagara GPU VFX (Pollen / AlphaBlend Leaves / Snow / StepPuff)"]
    Tex --> Sys["注册 MeadowSeasonController (Phase::LateTransform)"]
    Geo --> Sys
    Char --> Sys
    Vfx --> Sys
    Sys --> Tick["每帧演化: GpuStylizedParams / WorldSurface / 量化材质热更 + RVT 失效 / 3级落叶 / 草地压倒 / 冬季 SnowFootprint 印章 / Niagara 突发"]
    Tick --> Sync["EngineRuntime::extract_render_snapshot 自动同步 RenderConfig 与 RvtFramePacket -> RvtBakeStage GPU 烘焙"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **最小暴露接口**：仅对外导出 `scene_meadow::register(&mut SceneRegistry<SceneClock>)`，由 [`apps/citadel-studio/src/packages.rs`](../../apps/citadel-studio/src/packages.rs) 统一装配。
- **零反向依赖红线**：严格遵守 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) 约束，底层所有 `engine-*` 与 `render-*` crate 对 `scene-meadow` 完全无感知。
- **通用资源驱动接口**：全部风格化视觉与地形交互能力均通过通用 `GpuStylizedParams`、`GpuWorldSurfaceParams`、`GpuAtmosphereParams`、`RvtWorld` 与 `MaterialFlags::RVT_*` 驱动，任何其他场景包均可零侵入复用同一套能力。

---

## 6. 验证命令与实测基准数据

### 6.1 常用运行与验证命令

```powershell
# 交互式 GPUI Studio 漫游
cargo run --release -p citadel-studio -- --scene meadow

# 60 帧零回读基准 + Vulkan 资源与 Sync2 屏障完整性校验
.\target\release\citadel-studio.exe --scene meadow --benchmark 60 --validate-resources

# 导出 3 个标准季节审计机位（summer_hero / autumn_hero / winter_hero）
.\target\release\citadel-studio.exe --scene meadow --shots target/shots/meadow

# 录制 18 秒三季演进展示视频（1280×720 @ 30 FPS）
.\target\release\citadel-studio.exe --scene meadow --record-video captures/stylized_meadow_showcase.mp4 --fps 30 --seconds 18
```

### 6.2 实测性能数据（RTX 5070 · 1280×720 · UE6 Nanite Tessellation + 系统性 RVT）

| 实测维度 | 结果 |
| :--- | :--- |
| **零回读 60 帧基准吞吐 (`--benchmark 60`)** | **`184.3 FPS` (`5.43 ms/f`)**（`GT 0.22 ms / RT 1.33 ms / RHI 0.69 ms`，含全套两级递归细分 2.70M 动态微三角/帧） |
| **Nanite Tessellation 实测遥测 (`Nanite Tess`)** | `Clusters 57 \| Imm Tris 7184 \| Split Patches 62333 \| Vis Patches 28302 \| Patch Tris 2699770 \| HZB Occluded 4734`（GPU 全套细分耗时仅 **`0.45 ms`**，`overflow = 0`） |
| **RVT 物理池遥测 (`RVT Physical`)** | `Volumes 1 \| Writers 1 \| Resident 256/256 \| Baked 1/f \| Dirty 0 \| Evicted 1` |
| **资源生命周期校验 (`--validate-resources`)** | **`faults: 0`**（`created: 766, live: 0, destroyed: 766, checked_references: 37764`） |
| **Clippy & 单元/边界测试** | 全工作区 `clippy -D warnings` 零警告；`tessellation::tests`（560+120 零裂缝证明）、`rvt::tests`、`module_boundaries` 全绿 |
