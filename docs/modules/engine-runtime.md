# engine-runtime · 引擎运行时总装、WorldSystemGraph、渲染装配与线程协调

[模块索引](../modules.md) · [包清单](../../crates/engine-runtime/Cargo.toml) · [引擎全景架构](../architecture.md) · [模块边界](../module-boundaries.md) · [动画与物理同步](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-runtime` 是整个引擎的**运行期编排枢纽与唯一默认管线装配点**，将独立的模拟域（`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`）与 7 个彼此隔离、自包含着色器与管线的渲染功能包（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`）编织为确定性的双帧流水线：

1. **游戏线程帧图（`WorldSystemGraph`）与统一 60 Hz 时基**：显式声明并编译从 `PhysicsReceive` 到 `EndFrame` 的全部 **27 个内置节点**（17 个核心引擎系统 + 10 个 ECS 阶段屏障），为外部注册的独立场景系统执行自适应并行波次准入（`WaveCost`），并支持按 `TickGroup` 与 `ModuleEventDependency` 挂载 `UafModule` 事件节点。`RotationMotor`（`advance_motors`）在 `Phase::FixedSimulation` 以固定 `FIXED_DT` 推进，并通过 `prev_angle` + `display_rotation(alpha)` 写入 `extraction_cache.display` 实现平滑显示插值；`TimeMode::SingleStep` 经 `single_step_consumed` 守卫防止下一帧重复消费瞬态接触事件与回写。
2. **默认渲染管线装配（`default_render_systems`）**：唯一统一装配全部 7 个核心 `render-*` 功能包并冻结生产/消费依赖顺序的位置，同时支持外部替换节点或注入扩展；瞬态渲染目标的物理显存别名完全由 RDG 根据编译后生命周期区间自动推导（`pipeline.transient_lifetimes()`），无需手工维护复用提示。
3. **跨线程协调器与跨平台呈现**：管理独立双 `WorkerPool`（`engine-game-worker` 与 `engine-render-worker`）、`IoPool`、GT 同步空间查询树（`SceneQueries` / `QueryWorld`）+ 异步 `PhysicsThread`（含 `take_recycled_input` 缓冲回收）、重构为私有 `RenderWorker` 执行体的 `RenderThread`（含 `RhiThread`）、基于 `raw-window-handle` 的线程安全 `PreparedSurface`，以及从 `engine_telemetry` 规范重导出的无锁遥测与开放命令分发。
4. **场景包框架与相机控制**：提供 `SceneRegistry<S>` / `ScenePackage<S>` / `SceneBuilder`、`.wcell` + `static.rpack` 离线打包、`SceneClock` 昼夜系统以及平滑混合的巡游/自由相机控制器。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [lib.rs](../../crates/engine-runtime/src/lib.rs) | 顶层导出：统一暴露 `EngineRuntime`、`EngineConfig`、`PreparedSurface`、`WorldSystemGraph`、`default_render_systems`、`RenderThread`，并从 `engine_telemetry` 规范重导出 `TelemetrySnapshot`、`UiBridge`、`UiCommand`、`GpuFrame`、`MemoryClass` 等全部遥测与桥接类型 |
| [runtime.rs](../../crates/engine-runtime/src/runtime.rs) | `EngineConfig`、`PreparedSurface`（`prepare_surface` / `new_with_prepared_surface` / `new_with_surface` 在 UI 线程安全创建跨平台设备与 Swapchain 并移交游戏线程）、`EngineRuntime`（双工作池、物理/渲染线程、默认在 `Phase::FixedSimulation` 注册 `RotationMotor`、主入口 `step_frame`、`flush_gpu`、`add_agent`、`lod_bucket_stats` / `set_lod_bucket_config`）、`NpcMoverSystem`（将 `parallel_safe()` 群体角色与串行行为分区执行，保留原始注册顺序，单个串行角色不再导致全体 NPC 退化回单线程）、`pose_interval`（屏幕高度滞回 `42/48 px` 与 `16/20 px`，消除单像素边界振荡）、`RotationMotor`（含 `prev_angle`） |
| [runtime/graph.rs](../../crates/engine-runtime/src/runtime/graph.rs) | `WorldSystemGraph`（27 个内置节点 + 跨帧 `PhysicsSimulation -> PhysicsReceive` 反馈边）、`WaveCost`（独立波次自适应并行收益/开销准入）、`add_uaf_module_event`（按 UE6 `TickGroup` 与 `ModuleEventDependency` 锚定自定义 UAF 模块事件节点） |
| [runtime/frame.rs](../../crates/engine-runtime/src/runtime/frame.rs) | 每帧临时帧上下文 `Frame`（复用 `PhysicsThread::take_recycled_input()` 归还的 `PhysicsInputBuffer`）、`stream_world`（预测视锥 + 模拟原点流送、静态场景归档预备与 HLOD 页驻留反馈回写 `RepresentationIndex`）、`migrate`（先触发 `propagate_hierarchy_transforms` 再执行脏迁移）、`extract_render_snapshot`（含零实体 `FastGeoPage` O(1) 缓存直提） |
| [runtime/physics.rs](../../crates/engine-runtime/src/runtime/physics.rs) | GT 同步查询 `SceneQueries`（封装 `Arc<QueryWorld>`）与异步 `PhysicsThread` 交互、`PhysicsFeedback`（过滤自撞、静载与支撑接触，仅转发有效外来冲量）、`receive_physics`（带 `single_step_consumed` 防重放守卫并调用 `recycle_output` 归还旧缓冲）、`publish_feedback`、`sync_queries`、`sync_query_edits`（增量同步位置/瞬移/形状变更至 `QueryWorld`）、`writeback_physics`、`bind_bodies`（同步刚体并将活跃 `RotationMotor` 的 `display_rotation(alpha)` 写入 `extraction_cache.display`）、`submit_physics`（普通帧异步投递；`TimeMode::SingleStep` 同步回收并置位 `single_step_consumed`） |
| [runtime/movement.rs](../../crates/engine-runtime/src/runtime/movement.rs) & [runtime/movement/animation.rs](../../crates/engine-runtime/src/runtime/movement/animation.rs) | `ControllerJob`、`AgentGraphStep`、`Driver`（固定步 UAF `StepGraph` 适配器）、`refresh_agents`、`move_agents`（经 `NpcMoverSystem::run` 分区并行驱动 Mover 与固定步 UAF，组装携带统一显示变换 `display_pos` / `display_facing` / `display_rot`、按 `alpha` 插值的 `traversal_time` 与 `mover_active` 的 `ActorInput`） |
| [runtime/animation.rs](../../crates/engine-runtime/src/runtime/animation.rs)、[demand.rs](../../crates/engine-runtime/src/runtime/animation/demand.rs) & [publication.rs](../../crates/engine-runtime/src/runtime/animation/publication.rs) | `RigCache` & `RigConsumers`（收集网格权重/挂点/碰撞体需求，按角色粒度维护 `full_skeleton_actors`，使未挂 `BoneCollider`/`AssemblyComponent` 的兄弟角色保留简化骨骼 LOD）；`evaluate_animation`（在并行 `evaluate_pose_jobs` 之前先运行 `PrePhysics::PreExecute` 与 `PrePhysics::Execute` 提交暂存输入变量，消除 1 帧绑定延迟）；`publish_poses`；`finalize_post_physics_animation`（先只读检查 `inst.has_module()` 再按需可变借用，避免无模块角色误增 ECS `change_tick` 而破坏 `PosePublication` 休眠调色板复用）；`PosePublication`（稳定切片布局 + 跨帧退役缓冲复用）；`attach_sockets` |
| [physical.rs](../../crates/engine-runtime/src/physical.rs) | `BoneCollider`、`PhysicalPose`（`reconcile`、PrePhysics `prepare_targets`、PostPhysics `blend_physics`）：直接使用预计算的 `SkeletonBankBinding::bind_model()` 避免每帧求逆；拓扑顺序遍历兼容非拓扑排序骨架；对动态关节 `JointDrive` 规范化 `w >= 0` 四元数半球；追踪 `prev_submitted_root` / `submitted_root`，在异步帧（`!sync_step`）将第 `N-1` 帧动态骨骼经第 `N-1` 帧根变换转回角色局部空间后再混合至第 `N` 帧动画父链，消除快速转向时的 1 帧旋转拖尾 |
| [simulation.rs](../../crates/engine-runtime/src/simulation.rs)、[agents.rs](../../crates/engine-runtime/src/simulation/agents.rs) & [bodies.rs](../../crates/engine-runtime/src/simulation/bodies.rs) | `RotationMotor` / `advance_motors`（固定步积分并保留 `prev_angle`）、`AgentPolicy`、`AgentActivity`、`AgentPart`、`AgentSets`（稀疏空间唤醒网格 + 内嵌 250-Bucket `LodBucketScheduler` 驱动多 NPC 错峰后台 AI，避免全员同步帧尖峰）、`BodyBindings`（统一刚体/代理/关节/触发器同步，并直连 `World::drain_fast_geo_deltas()` 以高位代理键将零实体 `FastGeoCollider` 静态碰撞体同步注入 `QueryWorld` 与 `RapierBackend`） |
| [render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) | `default_render_systems()`：按生产/消费依赖顺序注册全部 7 个核心 `render-*` 包并调用 `preserve_dependencies()`，瞬态显存别名由 RDG 生命周期规划自动生成 |
| [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs) | `RenderThread`（`engine-render-thread`）与私有执行体 `RenderWorker`：`bounded(1)` GT→RT 重叠派发、无锁 `AtomicU64` 视口尺寸合并、启动期计算 `pipeline.transient_lifetimes()`、按槽位等待 `N - MAX_FRAMES_IN_FLIGHT`、`SnapshotBuffers` 回收与 `flush()` |
| [scene.rs](../../crates/engine-runtime/src/scene.rs) & [scene/clock.rs](../../crates/engine-runtime/src/scene/clock.rs) | `SceneRegistry`、`ScenePackage`、`SceneBuilder`、`cook_cells`、`SceneClock`、`CelestialFrame` |
| [camera.rs](../../crates/engine-runtime/src/camera.rs)、[controls.rs](../../crates/engine-runtime/src/controls.rs) & [runtime/inspection.rs](../../crates/engine-runtime/src/runtime/inspection.rs) | `CameraPath`（保形三次 Hermite 巡游）、`CameraController`、`SceneControls`/`PlayerInput`、`drain_ui_commands` / `drain_ui_commands_with`（开放 `UiCommand` 向下转型与自定义命令扩展）、`publish_telemetry`（经 `TelemetrySections` 发布 `StudioControlState`，每 4 帧或装卸刷新分区摘要） |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  STEP["EngineRuntime::step_frame<br/>advance clock + take_recycled_input()"] --> P1["PhysicsReceive (SingleStep 防重放守卫)<br/>→ PhysicsFeedback (同步 QueryWorld 动态体) & PhysicsWriteback"]
  P1 --> P2["PostPhysics → PreStreaming → WorldStreaming → StreamingCommit"]
  P2 --> P3["AgentActivity (稀疏唤醒域 + 4Hz 后台 AI) → PreSimulation → FixedSimulation (× steps, 含 RotationMotor)"]
  P3 --> P4["PhysicsBindings (刚体同步 + Motor display_rotation(alpha)) → SceneQuery (GT QueryWorld)"]
  P4 --> P5["PreMovement → NpcMover (分区并行 Mover + 固定步 UAF + 滞回 PoseCadence) → CharacterQueries"]
  P5 --> P6["Animation → EvaluateAnimation (PrePhysics::PreExecute/Execute 先于并行 PoseJob)"]
  P6 --> P7["PhysicalPose (prepare_targets + bind_model + canonical JointDrive) → BoneQueries → PhysicsSimulation (异步提交)"]
  P7 --> P8["AnimationPostPhysics (blend_physics 经 prev_submitted_root 对齐 + has_module 只读守卫 + PostPhysics/EndPhysics)"]
  P8 --> P9["BoneSockets → LateTransform → Migration → RenderExtraction → ExtractSnapshot → EndFrame"]
  P9 --> RT["RenderThread::render_frame → RenderWorker::execute_frame<br/>回收帧 N-1 统计/缓冲 → 异步投递帧 N 快照 → publish_telemetry"]
```

- **渲染装配顺序（`default_render_systems`）**：
  `render-geometry`（可见性 + 双 Hi-Z）→ `render-material`（开放分桶延迟解析，默认 7 桶）→ `render-shadow`（RayShadows 或 VSM）→ `render-lighting`（环境 + 灯光网格）→ `render-denoise`（阴影时域）→ `render-lighting`（直接光 + 表面缓存 + 间接光）→ `render-denoise`（漫反射 À-trous）→ `render-effects`（雾 + 反射追踪）→ `render-denoise`（反射时域）→ `render-effects`（反射/透射合成）→ `render-post`（重建引导图）→ `render-effects`（大气 + 粒子）→ `render-post`（TAA/外部重建 + 曝光 + 泛光 + 色调映射）。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | `engine-assets`、`engine-core`、`engine-jobs`、`engine-mover`、`engine-physics`、`engine-render-core`、`engine-rhi-vulkan`、`engine-telemetry`（`bridge`）、`engine-uaf`、`engine-world`，以及全部 7 个核心 `render-*` 包（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`） |
| 关键外部依赖 | `anyhow`、`crossbeam-channel`、`glam`、`raw-window-handle`、`serde`、`serde_json` |
| 禁止依赖（CI 强制） | 任何 `scene-*`、`engine-ui`、`render-ngx`（外部重建通过 `EngineConfig::reconstruction_factory` 注入） |
| 边界门禁 | [tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) |

---

## 5. 验证命令

```powershell
# 运行全部 34 项运行时单测与工作区依赖边界测试
cargo test --locked -p engine-runtime --lib --test module_boundaries
```

重点覆盖 `runtime::graph::tests`（含 `AnimationPostPhysics` 与 `add_uaf_module_event`）、`runtime::controller_tests`（`NpcMoverSystem` 并行/串行分区与滞回节拍）、`render_systems::tests`（节点替换、扩展与 RDG 动态瞬态区间打包）、`simulation::tests`（多域独立唤醒、流送休眠/恢复与代理热换）、`runtime::animation::{demand,publication}::tests`（`full_skeleton_actors` 与休眠调色板复用）以及 `runtime::movement::animation::tests`。
