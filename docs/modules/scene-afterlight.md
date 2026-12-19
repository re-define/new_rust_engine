# scene-afterlight · Afterlight · 潮汐港场景装配、昼夜、列车与派送角色

[模块索引](../modules.md) · [包清单](../../scenes/afterlight/Cargo.toml) · [潮汐港实验手册](../afterlight.md) · [场景装配指南](../scenes.md)

## 1. 模块作用与定位

`scene-afterlight` 是引擎内置的完整城市级示范场景包（**Afterlight · 潮汐港**，清单标题 `Afterlight | Port Meridian`），通过标准 `SceneRegistry` 与 `SceneBuilder` 接口接入运行时，**完全不依赖任何渲染核心或 Vulkan 包**：

1. **城市资产与材质装配（`library.rs`）**：从 `assets/afterlight/district.json` 与 17 个 `.glb` 原型库加载建筑、招牌、水体、灯笼、植被与道具，自动执行 Blender Z-up 到引擎 Y-up 坐标转换、骨架父序与单位变换校验、基于开放 `ShadingModel` 常量的材质图/光学层编译、12 骨风动植被蒙皮、`bind_bake_surface` 烘焙表面绑定、`CLUSTER_LOD`/`TRADITIONAL_MESH` 分类以及刚性模型的方向覆盖配对烘焙（`bake_coverage_pair`）。
2. **World Partition 分区切分与实测规模**：将全城静态网格与局部灯具按 48 m 空间块装入 `ChunkBlueprint`（远景模型进入 `shared_entities`，其余细节进入 `detail_entities`），支持运行时流送、3 级 HLOD 表示（128 m 叶格）及 `--cook-cells` 二进制打包导出。当前实测规模：**84 个唯一模型**、**4,748,726 个唯一源三角形（约 4.75M）**、默认 `--npcs 48` 下展开 **175,481 个实例（约 175k，14.43 亿源三角形）**、**13,992 盏局部灯**（其中 7,398 盏投射阴影）与 1 盏持久方向光、**2,390 个空间单元**以及 **48 名默认 `"Pico"` 派送员 NPC**（全城共 1,150 条路线）。
3. **动态世界系统（`AfterlightTransit` & `AfterlightSky`）**：在 `StreamingCommit` 之后、`PreSimulation` 之前注册两个写集正交的自定义 ECS 系统——往返高架列车 `AfterlightTransit` 与昼夜天光 `AfterlightSky`，可由 `WorldSystemGraph` 归入同一并行波次调度。
4. **人群与可复现动作编排（`Delivery` & `Performer`）**：沿 `walks` 路线铺设静态人行道碰撞体并生成多部件 `"Pico"` NPC（主实体持 `MoverComponent` + `UafInstance`，子部件挂载 `AgentPart` + `SkinComponent` + `DrawDistance(260..360)`），默认采用 `parallel_safe() == true` 的 `Delivery` 往返巡路行为；当存在 `dispatch/review.json` 时自动切换为逐固定步驱动的 `Performer` 回归审查模式。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [scene.json](../../scenes/afterlight/scene.json) | 场景清单 | 声明 `builder = "afterlight"`、默认 `npcs = 48`、`chunk_size_m = 48`、流送半径（`active 80m` / `prefetch 152m` / `proxy 310m` / 高空扩展最高 `716m`）、3 级 HLOD `representation`（`leaf 128m` / `aggregate 110m` / `max_error_px 0.85`）与 100 秒巡游相机轨 |
| [lib.rs](../../scenes/afterlight/src/lib.rs) | `register(registry)`、`Inventory`、`build()`、`expand()`、`run_transit()`、`AfterlightTransit` | 场景唯一公开注册入口（构建器名 `"afterlight"`）；解析 `district.json`、生成持久往返列车并注册 `AfterlightTransit` 系统；当 `builder.needs_source_cells()` 为真时按区块展开静态几何与灯具蓝图，汇总打印规模统计并将 `Inventory` 写入 `World` 资源 |
| [library.rs](../../scenes/afterlight/src/library.rs) | `Library`、`Model`、`Part`、`Source`、`Surface`、`load()`、`filter_pair()`、`load_maps()` | 导入 `.glb` 原型库至 `AssetRegistry`、按需加载 `{name}_{color,normal,orm}.png` 贴图集、校验骨架父序与单位变换；使用开放 `ShadingModel` 常量（`PBR`/`EMITTER`/`WATER`/`FOLIAGE`）编译 `OpticalLayers`、`MaterialGraph::compile()`、水体与发光材质；计算风动植被包围盒（`skin_foliage_mesh_in_bounds`）与 `MeshFlags::ALLOW_VOXEL_FALLBACK`、绑定 `bind_bake_surface` 并执行刚性模型 `bake_coverage_pair` |
| [dispatch.rs](../../scenes/afterlight/src/dispatch.rs) | `Route`、`Delivery`、`pavement()`、`install()` | 加载 `"Pico"` 骨架与配送 `MotionBank` 并注册 `set_locomotion_for_skeleton`，铺设人行道静态 Rapier 碰撞盒，沿 `walks` 路线装配多部件 NPC（`MoverComponent`、`UafInstance`、`AgentPart`、`SkinComponent`、`DrawDistance(260..360)` 及并行安全 `Delivery` 往返行为） |
| [dispatch/review.rs](../../scenes/afterlight/src/dispatch/review.rs) | `Review`、`Pace`、`Cue`、`Performer` | 加载可选 `dispatch/review.json`，加载期预校验动作绑定，以 `GraphDrive::FollowMover` 按固定步号精确触发速度切换（`Rest`/`Walk`/`Run`）与层动作压栈/过渡/停止，输出可机器核对的 `PICO { ... }` JSON 轨迹日志 |
| [sky.rs](../../scenes/afterlight/src/sky.rs) | `sample()`、`install()`、`AfterlightSky` | 写入海港雾效与云层默认大气参数、生成持久方向光 `"Celestial key"`、注册 `AfterlightSky` 按 `CelestialFrame` 切换日/月主光朝向与强度，并返回 `SceneClock`（默认时刻 `20.65h`、`cycle_seconds = 2400`，内置 `market`/`bar`/`rooftops`/`koi`/`garden` 共 5 组 `audit_shots`） |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  REG["citadel-studio::packages::catalog()<br/>scene_afterlight::register()"] --> BLD["build(SceneBuilder)<br/>1. library::load (.glb + 贴图 + 材质图/光学层 + coverage)<br/>2. run_transit (持久列车 + AfterlightTransit)<br/>3. dispatch::install (Pico NPC + 路面碰撞 + Delivery/Performer)<br/>4. needs_source_cells → 展开 district.json 至 ChunkBlueprint (shared/detail)<br/>5. sky::install (默认大气 + Celestial key + AfterlightSky + SceneClock)"]
  BLD --> FRAME["每帧 WorldSystemGraph"]
  FRAME --> S1["StreamingCommit → AfterlightTransit<br/>按 game_end_s 折返更新列车与车灯变换"]
  FRAME --> S2["StreamingCommit → AfterlightSky<br/>按 CelestialFrame 更新主光朝向、色温与强度"]
  S1 & S2 --> S3["PreSimulation → ... → NpcMover<br/>Delivery (并行安全巡路) 或 Performer (按 step_id 编排)"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | `engine-assets`、`engine-core`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-runtime`、`engine-world` |
| 禁止反向被依赖（CI 强制） | 任何 `engine-*` 或 `render-*` 包均不得导入 `scene-afterlight` |
| 渲染边界 | 不依赖 `engine-render-core`、`engine-rhi-vulkan` 或任何 `render-*` 包；仅通过 `SceneBuilder::render_config()` 配置场景默认大气/渲染参数 |
| 上层使用者 | [citadel-studio](citadel-studio.md)（经 `packages.rs` 组合根链接） |

---

## 5. 验证命令

```powershell
# 场景包自身单测（Review 步号调度与有序性验证）
cargo test --locked -p scene-afterlight
# 运行交互式潮汐港或离线 120 帧基准（默认 48 NPC、20.65h 夜景）
cargo run --release --locked -p citadel-studio -- --scene afterlight --hour 20.65 --benchmark 120
```
