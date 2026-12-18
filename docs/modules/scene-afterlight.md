# scene-afterlight · Afterlight · 潮汐港场景装配、昼夜、列车与派送角色

[模块索引](../modules.md) · [包清单](../../scenes/afterlight/Cargo.toml) · [潮汐港实验手册](../afterlight.md) · [场景装配指南](../scenes.md)

## 1. 模块作用与定位

`scene-afterlight` 是引擎内置的完整城市级示范场景包（**Afterlight · 潮汐港**），通过标准 `SceneRegistry` 与 `SceneBuilder` 接口接入运行时，**完全不依赖任何渲染核心或 Vulkan 包**：
1. **城市资产与材质装配**：从 `assets/afterlight/district.json` 与 `.glb` 模型库加载街区建筑、招牌、水体、灯笼、植被与道具，自动执行 Blender Z-up 到引擎 Y-up 坐标转换、材质图/光学层编译、12 骨风动植被绑定及 `CLUSTER_LOD`/`TRADITIONAL_MESH` 分类。
2. **World Partition 分区切分**：将全城静态网格与局部灯具按空间块装入 `ChunkBlueprint`（区分远景 `horizon -> shared_entities` 与细节 `detail_entities`），支持运行时流送和 `--cook-cells` 二进制导出。
3. **动态世界系统**：注册两个运行于 `StreamingCommit` 与 `PreSimulation` 之间的自定义 ECS 系统——往返高架列车 `AfterlightTransit` 与昼夜天光 `AfterlightSky`。
4. **人群与可复现动作编排**：沿路线生成可配置数量的 `"Pico"` 派送员 NPC（具备 `MotionBank`、`MoverComponent`、`UafInstance` 与人行道碰撞），支持默认巡路 `Delivery` 行为与逐固定步编排的 `Performer` 回归审查模式。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [lib.rs](../../scenes/afterlight/src/lib.rs) | `register(registry)`、`Inventory`、`build()`、`AfterlightTransit` | 场景唯一公开注册入口（构建器名 `"afterlight"`）；解析 `district.json` 层次 `Group`、生成持久往返列车并注册 `AfterlightTransit` 系统、按区块收集静态与灯具蓝图、汇总并向 `World` 插入 `Inventory` 资源 |
| [library.rs](../../scenes/afterlight/src/library.rs) | `Library`、`Model`、`Part`、`Surface`、`load()` | 导入 `.glb` 原型库至 `AssetRegistry`、绑定 `{name}_{color,normal,orm}.png` 贴图集、校验骨架父序、编译 `OpticalLayers`/`MaterialGraph`/水体/发光材质、计算植被风动包围盒与 `bake_coverage_pair` |
| [dispatch.rs](../../scenes/afterlight/src/dispatch.rs) | `Delivery`、`spawn_couriers()` | 加载 `"Pico"` 骨骼与配送 `MotionBank`，铺设人行道静态 Rapier 碰撞体，沿 `walks` 路线装配 NPC（`MoverComponent`、`UafInstance`、`DrawDistance(260..360)`、`Delivery` 往返行为） |
| [dispatch/review.rs](../../scenes/afterlight/src/dispatch/review.rs) | `Review`、`Performer` | 加载可选 `dispatch/review.json`，以 `GraphDrive::FollowMover` 按固定步号精确触发速度切换、上身动作压栈/打断与停止指令，输出可机器核对的 `PICO ...` 轨迹日志 |
| [sky.rs](../../scenes/afterlight/src/sky.rs) | `install()`、`AfterlightSky` | 写入海港雾效与云层默认大气参数、生成持久方向光 `"Celestial key"`、注册 `AfterlightSky` 按 `CelestialFrame` 切换日/月主光并配置 5 组 `audit_shots`（默认时刻 `20.65h`） |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  REG["citadel-studio::packages::catalog()<br/>scene_afterlight::register()"] --> BLD["build(SceneBuilder)<br/>1. library::load(.glb + 材质图 + 贴图)<br/>2. sky::install (默认大气 + Celestial key)<br/>3. 展开 district.json → ChunkBlueprint (shared/detail)<br/>4. dispatch::spawn_couriers (Pico NPC + 路面碰撞)"]
  BLD --> FRAME["每帧 WorldSystemGraph"]
  FRAME --> S1["StreamingCommit → AfterlightTransit<br/>按 game_end_s 折返更新列车与车灯变换"]
  S1 --> S2["AfterlightSky<br/>按 CelestialFrame 更新主光朝向、色温与强度"]
  S2 --> S3["NpcMover → Delivery / Performer::update<br/>计算派送意图或按 step_id 播放编排动作"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | `engine-assets`、`engine-core`、`engine-mover`、`engine-physics`、`engine-uaf`、`engine-runtime`、`engine-world` |
| 禁止反向被依赖（CI 强制） | 任何 `engine-*` 或 `render-*` 包均不得导入 `scene-afterlight` |
| 渲染边界 | 不依赖 `engine-render-core`、`engine-rhi-vulkan` 或 `render-*`；仅通过 `SceneBuilder::render_config()` 配置场景默认大气/渲染参数 |
| 上层使用者 | [citadel-studio](citadel-studio.md)（经 `packages.rs` 组合根链接） |

---

## 5. 验证命令

```powershell
# 场景包自身单测
cargo test --locked -p scene-afterlight
# 运行交互式潮汐港或离线 120 帧基准
cargo run --release --locked -p citadel-studio -- --scene afterlight --hour 20.65 --benchmark 120
```
