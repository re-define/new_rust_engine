# engine-runtime · 引擎运行时总装、WorldSystemGraph、渲染装配与线程协调

[模块索引](../modules.md) · [包清单](../../crates/engine-runtime/Cargo.toml) · [引擎全景架构](../architecture.md) · [模块边界](../module-boundaries.md) · [动画与物理同步](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-runtime` 是整个引擎的**运行期编排枢纽与唯一默认管线装配点**，将独立的模拟域（`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`）与 7 个彼此隔离的渲染功能包（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`）编织为确定性的双帧流水线：
1. **游戏线程帧图（`WorldSystemGraph`）**：显式声明并编译从 `PhysicsReceive` 到 `ExtractSnapshot` 的全部 18 个核心系统与 ECS 相位，并为外部注册的独立场景系统执行自适应并行波次准入。
2. **默认渲染管线装配（`default_render_systems`）**：唯一统一装配 7 个 `render-*` 功能包与瞬态显存别名约束（`with_target_reuse`）的位置，同时支持外部替换节点或注入扩展。
3. **跨线程协调器**：管理独立双 `WorkerPool`（`engine-game-worker` 与 `engine-render-worker`）、`IoPool`、`PhysicsThread`、`RenderThread`（含 `RhiThread`）以及面向 `engine-ui` 的无锁遥测发布。
4. **场景包框架与相机控制**：提供 `SceneRegistry<S>` / `ScenePackage<S>` / `SceneBuilder`、`.wcell` + `static.rpack` 离线打包、`SceneClock` 昼夜系统以及平滑混合的巡游/自由相机控制器。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [runtime.rs](../../crates/engine-runtime/src/runtime.rs) | `EngineConfig`、`EngineRuntime`（初始化设备/重建提供者/双工作池/物理与渲染线程、主入口 `step_frame`、`flush_gpu`、`add_agent`、`set_locomotion_for_skeleton`） |
| [runtime/graph.rs](../../crates/engine-runtime/src/runtime/graph.rs) | `WorldSystemGraph`、`WaveCost`（自适应并行开销/收益准入）、`add_uaf_module_event`（支持按 `TickGroup` 挂载自定义 UAF 模块事件节点） |
| [runtime/frame.rs](../../crates/engine-runtime/src/runtime/frame.rs) | 每帧临时帧上下文 `Frame`、`stream_world`（预测视锥 + 模拟原点流送）、`migrate`、`extract_render_snapshot` |
| [runtime/physics.rs](../../crates/engine-runtime/src/runtime/physics.rs) | `SceneQueries`、`PhysicsFeedback`（外来冲量过滤）、`receive_physics`、`publish_feedback`、`sync_queries`、`sync_query_edits`、`writeback_physics`、`bind_bodies`、`submit_physics` |
| [runtime/movement.rs](../../crates/engine-runtime/src/runtime/movement.rs) & [animation.rs](../../crates/engine-runtime/src/runtime/movement/animation.rs) | `NpcMoverSystem`、`AgentGraphStep`、`Driver`（固定步 UAF `StepGraph` 适配器）、`refresh_agents`、`move_agents`（≥64 角色且全部 `parallel_safe` 时并行派发） |
| [runtime/animation.rs](../../crates/engine-runtime/src/runtime/animation.rs) & `animation/{demand,publication}.rs` | `RigCache`、`RigConsumers`（收集网格权重/挂点/碰撞体需求并动态更新共享 `SkeletonBankBinding` LOD 及休眠补全）、`PosePublication`（跨帧退役蒙皮切片复用）、`evaluate_animation`、`publish_poses`、`finalize_post_physics_animation`、`attach_sockets` |
| [physical.rs](../../crates/engine-runtime/src/physical.rs) | `BoneCollider`、`PhysicalPose`（拆分为 `reconcile`、PrePhysics `prepare_targets` 与 PostPhysics `blend_physics`） |
| [simulation.rs](../../crates/engine-runtime/src/simulation.rs) & `simulation/{agents,bodies}.rs` | `AgentPolicy`、`AgentActivity`、`AgentPart`、`AgentSets`（稀疏空间唤醒网格 + 4 Hz 后台 AI）、`BodyBindings`（统一刚体/代理/关节/触发器/过滤同步）、`RotationMotor` |
| [render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) | `default_render_systems()`：按依赖顺序注册全部 7 个核心 `render-*` 包并声明瞬态显存别名约束 |
| [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs) | `RenderThread`（`engine-render-thread`）：`bounded(1)` GT→RT 重叠、无锁 `AtomicU64` 视口尺寸合并、按槽等待 `N - MAX_FRAMES_IN_FLIGHT`、`SnapshotBuffers` 回收与 `flush()` |
| [scene.rs](../../crates/engine-runtime/src/scene.rs) & [scene/clock.rs](../../crates/engine-runtime/src/scene/clock.rs) | `SceneRegistry`、`ScenePackage`、`SceneBuilder`、`cook_cells`、`SceneClock`、`CelestialFrame` |
| [camera.rs](../../crates/engine-runtime/src/camera.rs) & [controls.rs](../../crates/engine-runtime/src/controls.rs) & [runtime/inspection.rs](../../crates/engine-runtime/src/runtime/inspection.rs) | `CameraPath`（保形三次 Hermite 巡游）、`CameraController`、`SceneControls`/`PlayerInput`、`drain_ui_commands`、`publish_telemetry`（每 4 帧或装卸刷新分区摘要） |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  STEP["EngineRuntime::step_frame"] --> P1["PhysicsReceive → PhysicsFeedback & PhysicsWriteback"]
  P1 --> P2["PostPhysics → PreStreaming → WorldStreaming → StreamingCommit"]
  P2 --> P3["AgentActivity (唤醒域+4Hz 后台 AI) → PreSimulation → FixedSimulation (× steps)"]
  P3 --> P4["PhysicsBindings → SceneQuery (子步运动学查询树)"]
  P4 --> P5["PreMovement → NpcMover (Mover+固定步 UAF) → CharacterQueries"]
  P5 --> P6["Animation → EvaluateAnimation (UafModule PrePhysics + 并行 PoseJob)"]
  P6 --> P7["PhysicalPose (prepare_targets) → BoneQueries → PhysicsSimulation (异步提交)"]
  P7 --> P8["AnimationPostPhysics (blend_physics + Published 历史 + UafModule PostPhysics/EndTick)"]
  P8 --> P9["BoneSockets → LateTransform → Migration → ExtractSnapshot → EndFrame"]
  P9 --> RT["RenderThread::render_frame<br/>回收帧 N-1 统计/缓冲 → 异步投递帧 N 快照 → publish_telemetry"]
```

- **渲染装配顺序（`default_render_systems`）**：
  `render-geometry`（可见性 + 双 Hi-Z）→ `render-material`（7 桶延迟解析）→ `render-shadow`（RayShadows 或 VSM）→ `render-lighting`（环境 + 灯光网格）→ `render-denoise`（阴影时域）→ `render-lighting`（直接光 + 表面缓存 + 间接光）→ `render-denoise`（漫反射 À-trous）→ `render-effects`（雾 + 反射追踪）→ `render-denoise`（反射时域）→ `render-effects`（反射/透射合成）→ `render-post`（重建引导图）→ `render-effects`（大气 + 粒子）→ `render-post`（TAA/外部重建 + 曝光 + 泛光 + 色调映射）。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | `engine-assets`、`engine-core`、`engine-jobs`、`engine-mover`、`engine-physics`、`engine-render-core`、`engine-rhi-vulkan`、`engine-telemetry`（`bridge`）、`engine-uaf`、`engine-world`，以及全部 7 个核心 `render-*` 包 |
| 禁止依赖（CI 强制） | 任何 `scene-*`、`engine-ui`、`render-ngx`（通过 `EngineConfig::reconstruction_factory` 外部注入） |
| 边界门禁 | [tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) |

---

## 5. 验证命令

```powershell
# 运行全部 34+ 项运行时单测与工作区依赖边界测试
cargo test --locked -p engine-runtime --lib --test module_boundaries
```
重点覆盖 `runtime::graph::tests`（含 `AnimationPostPhysics` 与 `add_uaf_module_event`）、`render_systems::tests`（节点替换、扩展与别名寿命）、`simulation::tests`（流送休眠/恢复与代理热换）、`runtime::animation::{demand,publication}::tests` 与 `runtime::movement::animation::tests`。
