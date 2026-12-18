# 动画、同步查询与异步刚体的精确对齐

[引擎全景架构](architecture.md) · [引擎时钟](engine-time.md) · [角色移动](mover.md) · [UAF 动画运行时](uaf.md) · [虚幻 6 对照](unreal-animation.md)

实时角色系统中最容易产生视觉抖动、穿墙或手臂拉长的原因，是**把来自不同模拟时刻的两份变换做了加减或混合**。本引擎将碰撞数据明确拆分为两条独立路径：**本帧同步空间查询（`QueryWorld`）**与**跨帧异步刚体求解（`PhysicsThread` / `RapierBackend`）**，并按 UE6 UAF 的 `PrePhysics` / `PostPhysics` 契约将骨骼目标提交与物理混合彻底分离。

| 问题 | 数据生效时刻 |
| --- | --- |
| 本帧刚流进来的桥面能否站立？ | 静态行已提交、区块 Mover/物理域开启且碰撞资产已在 `SceneQuery` 注册 → **本帧即可踩踏** |
| 运动学平台本帧推进 3 个 60 Hz 步 | `QueryWorld::sync_inputs` 为每个子步生成线性插值位姿 `at_substep(i)` → **与求解器逐子步一致** |
| 动态木箱被撞飞后的实时位姿与冲量 | 来自 `PhysicsReceive` 回收的最近一次已完成刚体批（常规帧 N−1，单步模式为帧 N） |
| 翻越时谁决定角色位移？ | UAF 提供候选根轨迹，Mover 通过 `QueryView` 逐段胶囊扫掠裁决，`last_root_motion` 不重复叠加 |
| 骨骼物理驱动与回读何时发生？ | `PhysicalPose` 在物理提交前写入运动学骨骼目标与关节马达；`AnimationPostPhysics` 在提交后混合已同步刚体旋转并更新 `PoseStage::Published` 与 `PostPhysics` 模块事件 |

---

## 1. 一帧内的完整双路径数据流

在 [WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs) 中，物理、移动与动画按如下严格拓扑连接：

```mermaid
flowchart TD
  R["1. PhysicsReceive<br/>领取帧 N-1 PhysicsOutputBuffer"] --> F["2. PhysicsFeedback<br/>外来冲量过滤 + QueryWorld::sync_dynamics"]
  R --> W["2. PhysicsWriteback<br/>写回刚体变换与显示插值 + 重生传送"]
  F --> S["3. Streaming / AgentActivity / FixedSimulation / PhysicsBindings"]
  W --> S
  S --> Q["4. SceneQuery<br/>QueryWorld::sync_inputs(steps) 建立子步运动学查询树"]
  Q --> M["5. NpcMover<br/>60Hz 固定步 Mover + 可选固定步 StepGraph UAF"]
  M --> CQ["6. CharacterQueries<br/>增量同步角色胶囊到 QueryWorld"]
  CQ --> A["7. EvaluateAnimation (PrePhysics)<br/>UafModule PreExecute(GT) → 并行 PoseJob → Execute(WT)"]
  A --> P1["8. PhysicalPose (PrePhysics)<br/>复制活跃蒙皮 + prepare_targets(运动学骨骼/关节驱动)"]
  P1 --> BQ["9. BoneQueries<br/>增量同步骨骼碰撞代理到 QueryWorld"]
  BQ --> SIM["10. PhysicsSimulation<br/>封印 PhysicsInputBuffer 投递至后台 Rapier 线程"]
  SIM --> A2["11. AnimationPostPhysics<br/>PhysicalPose::blend_physics + PoseStage::Published + UafModule EndPhysics/PostPhysics/EndTick"]
  A2 --> BK["12. BoneSockets → LateTransform → Migration → ExtractSnapshot"]
  SIM -. "异步 Rapier 求解，下一帧回收" .-> R
```

---

## 2. 关键同步边界详解

### 2.1 `QueryStamp` 与 `PhysicsStamp`
- **`QueryStamp`**（[SceneQueries](../crates/engine-runtime/src/runtime/physics.rs)）：标记 `QueryWorld` 最后一次接收本帧静态/运动学/胶囊编辑的帧号与末步号。不可用于推断动态刚体已经解算到该步。
- **`PhysicsStamp`**（[PhysicsFeedback](../crates/engine-runtime/src/runtime/physics.rs)）：标记最近一次完成并回收的 `PhysicsOutputBuffer` 的原始提交帧与步计划。接触冲量经 `collect_impacts` 剔除自碰撞、支撑脚面与同速接触，仅保留有闭合速度的外来冲击，并按子步聚合为 `StepImpulses`（峰值 + 末步是否仍接触），防止持续承重重复触发受击边沿。

### 2.2 两种动画时钟模式与多子步一致性
1. **显示频率模式（默认人群，`UafInstance.simulation == None`）**：
   - `NpcMover` 推进本帧所有 60 Hz 固定步并输出最终状态与预测轨迹。
   - `EvaluateAnimation` 每帧执行 `EvaluationGraph::update`（保证状态树、时间线、通知和事件零遗漏），由错峰 `PoseCadence` 决定本帧是否执行 `EvaluationVm` 骨骼采样，再通过关节空间显示插值输出蒙皮。
2. **固定步模拟模式（`SimulationState`，通过 [movement/animation.rs](../crates/engine-runtime/src/runtime/movement/animation.rs) 接入 `StepGraph`）**：
   - **`GraphDrive::FollowMover`**：每个 60 Hz 步先扫掠碰撞，再用真实接受的位置/速度/支撑更新并求值动画图。
   - **`GraphDrive::RootMotion`**：先更新动画图提取提议根位移，交给 Mover 与玩法意图混合并扫掠，再用碰撞后的实际位移求值姿态；腾空、翻越或分层位移自动退回跟随模式。
   - 同帧若追赶多步，所有步的 `AnimationNotify` 保留各自 `step_id`，显示阶段仅插值最后两步的模拟姿态，避免显示帧率改变任何模拟逻辑或历史。支持通过 `checkpoint` / `restore` 连同图节点状态完整回放。

### 2.3 PrePhysics 目标提交与 PostPhysics 混合拆分
[crates/engine-runtime/src/physical.rs](../crates/engine-runtime/src/physical.rs) 将原先耦合在一起的物理骨骼逻辑严格拆分为两个阶段：
1. **`PhysicalPose::prepare_targets`**（在 `PhysicalPose` 系统、`PhysicsSimulation` 之前执行）：根据本帧最新 FK 姿态为运动学骨骼写入 `pose_targets`，为自由/受驱动动态骨骼生成球形关节角马达 `JointDrive`。
2. **`PhysicalPose::blend_physics`**（在 `AnimationPostPhysics` 系统、`PhysicsSimulation` 之后执行）：对带有刚体模拟的骨骼，**保持当前父关节给出的世界枢轴点不变，仅混合旋转**（避免两帧平移混减导致肢体拉伸），并按 `FullBodyRig::lock_weight` 抑制已被 IK 锁定的手脚链物理覆盖；随后若图请求 `PoseStage::Published`，就地以混合后的最终蒙皮矩阵覆盖 `PoseHistory` 最新帧，再执行 `UafModule` 的 `EndPhysics`、`PostPhysics`、`EndTick`（发布输出变量）与 `flush_main_thread_actions()`。

### 2.4 单步调试（`TimeMode::SingleStep`）
交互模式按下 `N` 键进入单步：`PhysicsSimulation` 提交后会同步等待本次 Rapier 步完成并立即写回动态刚体位姿，但已执行过的 Mover 与动画不会倒回重跑；`EngineClock` 将显示插值系数 `alpha` 锁定在 `1.0` 并在后续零步暂停帧保持，确保开发者检查的是精确的步末状态。

---

## 3. 验证与复现实验

```powershell
# 固定步回放、多帧率一致性和外来冲击过滤单测
cargo test --locked -p engine-runtime runtime::movement::animation::tests
cargo test --locked -p engine-runtime runtime::physics
cargo test --locked -p engine-runtime runtime::graph::tests
# 导出同一帧的 World + Render 依赖图核对 QueryStamp / PhysicsStamp 与各节点顺序
cargo run --release --locked -p citadel-studio -- --scene afterlight --npcs 1 --system-graphs target/graphs --graph-frame 12
```
