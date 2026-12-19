# 动画、同步查询与异步刚体的精确对齐

[引擎全景架构](architecture.md) · [引擎时钟](engine-time.md) · [物理专题](physics.md) · [角色移动](mover.md) · [UAF 动画运行时](uaf.md) · [虚幻 6 对照](unreal-animation.md)

实时角色系统中最容易引发视觉抖动、穿墙、旋转拖尾或肢体拉长的根源，是**把来自不同模拟时刻的两份变换直接加减或混合**。本引擎将碰撞明确拆分为**本帧同步空间查询（`QueryWorld` / `QueryStamp`）**与**跨帧异步刚体求解（`PhysicsThread` / `PhysicsStamp`）**，并围绕 **Frame N−1 根一致性、单角色 Skeletal LOD、`PoseCadence` 滞回平滑与休眠调色板复用** 构建了完整的帧内与跨帧同步不变量。

| 问题 | 数据生效时刻与保证机制 |
| --- | --- |
| 本帧刚流进来的桥面能否站立？ | 静态行已提交、区块 Mover/物理域开启且资产已在 `SceneQuery` 登记 → **本帧即可踩踏**（`BodyBindings::query_ready` 守卫） |
| 运动学平台本帧推进 3 个 60 Hz 步 | `QueryWorld::sync_inputs` 与 `RapierBackend::advance` 共用 `substep_pose`，Mover 按 `SubstepQuery` / `at_substep(i)` 逐子步采样 → **零偏差** |
| 动态木箱与受击冲量属于哪一帧？ | 来自 `PhysicsReceive` 回收的最近已完成求解批（常规帧 N−1，单步模式帧 N），带独立 `PhysicsStamp` |
| 角色急速转身时，异步动态手臂会不会拖尾？ | `PhysicalPose` 记录每次提交的根 `submitted_root` 与上一批 `prev_submitted_root`，异步帧用 Frame N−1 根还原局部旋转，并锁定当前父关节世界枢轴 → **零旋转拖尾、零肢体拉伸** |
| 绑定物理骨骼的英雄角色会不会拖垮人群 Skeletal LOD？ | `RigConsumers` 按实体粒度追踪 `full_skeleton_actors`，仅对该实体置位 `PoseJob::force_full_skeleton` → **同骨架人群保留裁剪 `JointPlan` LOD** |
| 休眠或远景角色每帧是否需要重拷蒙皮矩阵？ | `PosePublication` 在回收缓冲中维持稳定常驻槽位，休眠角色零拷贝就地复用（`reused`），且无 `UafModule` 角色只读检测不脏化 `change_tick` |

---

## 1. 一帧内的完整双路径数据流

在 [WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs) 中，物理、移动、UAF 模块与渲染提取按如下拓扑严格串联：

```mermaid
flowchart TD
  R["1. PhysicsReceive<br/>领取帧 N-1 Output + 回收清空 Input 缓冲<br/>(若上帧 SingleStep 已消费则清空瞬态事件)"] --> F["2. PhysicsFeedback<br/>collect_impacts 过滤 + QueryWorld::sync_dynamics"]
  R --> W["2. PhysicsWriteback<br/>写回刚体变换与 display_pose(stamp.alpha) + 重生传送"]
  F --> S["3. Streaming / AgentActivity / FixedSimulation / PhysicsBindings<br/>BodyBindings 同步 + RotationMotor display_rotation(alpha)"]
  W --> S
  S --> Q["4. SceneQuery<br/>QueryWorld::sync_inputs(steps) 建立子步运动学查询树 (QueryStamp)"]
  Q --> M["5. NpcMover<br/>并行 60 Hz Mover + 可选固定步 StepGraph UAF<br/>发布 display_pose(alpha) 与 screen-height 滞回 interval"]
  M --> CQ["6. CharacterQueries<br/>QueryWorld::sync_edits 增量同步角色胶囊"]
  CQ --> A["7. EvaluateAnimation (PrePhysics)<br/>RigConsumers 刷新 → PosePublication 准备常驻槽位<br/>UafModule ExecuteBindings_GT + ExecuteBindings_WT (姿态求值前!)<br/>→ WorkerPool 并行 evaluate_pose_jobs"]
  A --> P1["8. PhysicalPose (PrePhysics)<br/>copy_current 写入活跃蒙皮 + prepare_targets (使用 bind_model())<br/>记录 submitted_root / prev_submitted_root 并提交运动学骨骼与 JointDrive"]
  P1 --> BQ["9. BoneQueries<br/>QueryWorld::sync_edits 增量同步骨骼碰撞代理"]
  BQ --> SIM["10. PhysicsSimulation<br/>封印 PhysicsInputBuffer 投递至后台 Rapier 线程<br/>(SingleStep 时同步等待完成并置 single_step_consumed)"]
  SIM --> A2["11. AnimationPostPhysics<br/>PhysicalPose::blend_physics (用 prev_submitted_root 或当前根)<br/>→ PoseStage::Published → 仅对 has_module() 角色跑 EndPhysics/PostPhysics/EndTick"]
  A2 --> BK["12. BoneSockets → LateTransform → Migration → ExtractSnapshot"]
  SIM -. "异步 1 帧 Rapier 求解，下一帧回收" .-> R
```

---

## 2. 关键同步机制深度解析

### 2.1 `QueryStamp` 与 `PhysicsStamp`
- **`QueryStamp`**（[SceneQueries](../crates/engine-runtime/src/runtime/physics.rs)）：记录 `QueryWorld` 最后一次接收本帧静态/运动学/胶囊编辑的 `(frame_id, steps)`，**绝不表示动态刚体已解算到该步**。
- **`PhysicsStamp`**（[PhysicsFeedback](../crates/engine-runtime/src/runtime/physics.rs)）：记录最近已完成并回收的 `PhysicsOutputBuffer` 的 `(submission_frame, steps)`。`collect_impacts` 将骨骼接触映射回所属角色，过滤自碰撞、支撑脚面与来向/闭合速度 `< 1 m/s` 的静压，再经 `StepImpulses` 区分批内峰值冲量与末步接触状态。

### 2.2 `UafModule` 绑定前置与零 1 帧延迟
在 [EvaluateAnimation](../crates/engine-runtime/src/runtime/animation.rs) 派发并行 `evaluate_pose_jobs` **之前**，运行时先对挂载 `UafModuleInstance` 的角色依次运行：
1. `TickGroup::PrePhysics` / `ScriptEventPhase::PreExecute`（执行 `ExecuteBindings_GT`，采集游戏线程输入代理快照）；
2. `TickGroup::PrePhysics` / `ScriptEventPhase::Execute`（首次触发 `Initialize`，随后执行 `ExecuteBindings_WT` 调用 `apply_staged_bindings()` 将暂存输入提交至 `working` 缓冲）。

这样 PoseSearch 的 `variable_float` / `variable_bool` 通道与动画图逻辑在**当前帧 N** 立即读取到最新的 `Input` 作用域变量，消除 1 帧绑定延迟；而 `EndPhysics` / `PostPhysics` / `EndTick`（`publish_outputs()`）与 `flush_main_thread_actions()` 则在 `AnimationPostPhysics` 中于物理混合完成后执行。

### 2.3 `PhysicalPose` 的 Frame N−1 根一致性与非拓扑骨架支持
[crates/engine-runtime/src/physical.rs](../crates/engine-runtime/src/physical.rs) 将物理骨骼严格拆分为 `PrePhysics` 目标准备与 `PostPhysics` 姿态混合两段：
1. **`prepare_targets`（`PhysicalPose` 阶段）**：
   - 借助 `SkeletonBankBinding::bind_model()`（构建绑定时预计算好的 `inverse_bind_matrices[i].inverse()`）将当前蒙皮调色板还原为模型空间姿态，彻底消除每帧逐骨骼矩阵求逆；
   - 更新异步根历史：`prev_submitted_root = if reset { Some(current_root) } else { submitted_root.or(Some(current_root)) }`、`submitted_root = Some(current_root)`；
   - 通过 `safe_decompose`（对退化或负行列式安全兜底）提取世界坐标与旋转，为运动学骨骼提交 `pose_targets`，为动态子骨骼提交经 `canonical_quat`（规范化至 `w >= 0`）处理后的相对旋转马达 `JointDrive`。
2. **`blend_physics`（`AnimationPostPhysics` 阶段）**：
   - **Frame N−1 根一致性**：当 `constraints.sync_step == false`（常规异步帧）时，`World` 中动态骨骼刚体的世界位姿属于 Frame N−1 求解批次。`blend_physics` 使用 `prev_submitted_root`（而非当前已转过身的新根 `current_root`）将刚体世界旋转与位置反变换到角色局部空间，随后以当前帧动画父关节给出的局部枢轴 `p` 固定连接关节（`if linked { p } else { p.lerp(local_p, weight) }`）并仅球面混合旋转 `r.slerp(local_q, weight)`。这既消除了角色急转弯时的 1 帧动态肢体拖尾，也杜绝了跨帧平移混减造成的肢体拉伸。当 `sync_step == true`（`TimeMode::SingleStep` 同帧完成求解）时则直接使用当前根。
   - **非拓扑 glTF 骨架兼容**：通过 `fill_topological_order(&skeleton.parents, &mut self.order)` 预先计算父先于子的遍历序，保证即便是节点编号未按父子递增排序的 glTF 骨架也能正确传播父级混合后的变换。
   - **IK 锁权重尊重与历史发布**：按 `FullBodyRig::lock_weight(joint, contacts)` 衰减手脚已锁定时段的物理覆盖权重；若动画图声明 `PoseStage::Published`，就地调用 `inst.history.publish(&rig.binding, palette)` 以最终物理混合后的姿态覆盖历史槽。

### 2.4 Skeletal LOD 与 `PoseCadence` 协同兼容
- **单角色 Skeletal LOD（[demand.rs](../crates/engine-runtime/src/runtime/animation/demand.rs)）**：`RigConsumers` 汇总每副骨架所有网格蒙皮权重与 `BoneSocketAttachment` 所需的关节并集，为共享骨架生成父闭裁剪计划 `JointPlan` 与 2 级 `AttributeSchema`。若某单个角色挂载了 `BoneCollider` 或 `AssemblyComponent`，它被登记进 `full_skeleton_actors` 并在派发时设置 `PoseJob::force_full_skeleton = true`，**同骨架上的其余人群角色继续享受裁剪 Skeletal LOD 加速**。当休眠角色因新增挂点/部件使需求扩大时，`RigConsumers::refresh` 调用 `UafInstance::complete_display` 利用原有插值端点补算省略分支，不推进时钟、不发通知、不重跑 IK。
- **`PoseCadence` 滞回与平滑切档（[runtime.rs](../crates/engine-runtime/src/runtime.rs) & [presentation.rs](../crates/engine-uaf/src/traits/presentation.rs)）**：
  - `pose_interval` 按屏幕投影高度与滞回阈值分档：全速/30 Hz 阈值为 `42 px`（降档）/ `48 px`（升档），30 Hz/15 Hz 阈值为 `16 px`（降档）/ `20 px`（升档）；选中实体、离地、滑铲、冲刺、翻越/动作程序、受击（`impact_now > 2.0`）或固定步角色标记为 `critical` 强制全速。
  - `PoseCadence::tick` 在 `30 Hz ↔ 15 Hz` 等两个已预热降频档位间切换时执行 `smooth_tier_shift`，仅收紧 `until_next` 而维持 `warm` 插值连续性，避免 `alpha` 突然跳变到 `1.0`。
- **固定步角色在仅动画圆环中的回退**：若启用 `SimulationState` 的角色离开 Mover 活跃圆环但仍处于 Animation 活跃圆环（`PoseJob::mover_active == false`），`PoseWorker::run` 自动回退到 `advance_display`，防止角色在远景中静止僵死。

### 2.5 休眠角色 `PosePublication` 调色板复用与零无效脏化
[PosePublication](../crates/engine-runtime/src/runtime/animation/publication.rs) 在渲染线程归还的 `skin_matrices` 缓冲区中为所有常驻角色分配稳定槽位：
1. **常驻区 + 活跃历史尾段**：缓冲区头部固定存放植被风动双帧调色板与全部角色的当前常驻槽位（`resident`）；仅本帧活跃更新的角色将上一帧显示调色板追加到缓冲区尾部作为 `previous` 切片供 TAA 运动向量采样，休眠角色的 `previous` 直接复用其常驻槽位地址（零运动向量）。
2. **`written` / `restored` / `reused` 三路零冗余**：当回收缓冲来自最近两帧兼容布局（`cache.frames.contains(&source)`）且未触发结构失效时：
   - 本帧活跃角色写入当前槽位（`stats.written`）；
   - 仅在上帧活跃、本帧刚进入休眠/暂停的角色被回填一次（`stats.restored`），且优先拷贝 `PhysicalPose::previous` 以保留暂停瞬间可见的物理骨骼覆盖而非退回未混合的 UAF 源姿态；
   - 持续休眠的角色调色板保持在原地址不动（`stats.reused`），实现零 CPU 拷贝。
3. **保护 ECS 变更游标**：`PosePublication::finish` 在发布结束后记录 `world.change_tick()`，以此检测外部修改（如检查点恢复）导致的失效。因此在 `finalize_post_physics_animation` 中，运行时先以只读 `component::<UafInstance>(entity).is_some_and(|i| i.has_module())` 过滤，**绝不对未挂载 `UafModule` 的角色调用 `component_mut`**，避免误递增 `change_tick` 使整张休眠调色板缓存失效。

---

## 3. 两种动画时钟模式速览

1. **显示频率模式（默认人群，`simulation == None`）**：`NpcMover` 推进 60 Hz 固定步并输出轨迹与事件；`EvaluateAnimation` 每帧执行 `EvaluationGraph::update`，由 `PoseCadence` 控频执行 `EvaluationVm` 并在关节空间插值。
2. **固定步模拟模式（`SimulationState`，经 [movement/animation.rs](../crates/engine-runtime/src/runtime/movement/animation.rs) 挂载 `StepGraph`）**：
   - `GraphDrive::FollowMover`：每步先扫掠碰撞，再用接受的位姿/速度/支撑更新并求值动画图；
   - `GraphDrive::RootMotion`：在地面行走且无翻越/分层位移时先更新动画图提出根位移，经 Mover 与玩法意图混合并扫掠碰撞，再按实际接受位移求值姿态；
   - 多步帧中每步通知携带精确 `step_id`，显示阶段按 `time.steps.alpha` 在最后两步姿态间插值，并可通过 `AgentCheckpoint` 连同 `MoverComponent` 与 `UafInstance` 一致回放。

---

## 4. 验证与复现命令

```powershell
# 固定步回放、多帧率一致性、PosePublication 休眠复用、RigConsumers LOD 与外来冲击过滤
cargo test --locked -p engine-runtime runtime::movement::animation::tests
cargo test --locked -p engine-runtime runtime::animation::demand::tests
cargo test --locked -p engine-runtime runtime::animation::publication::tests
cargo test --locked -p engine-runtime runtime::physics
cargo test --locked -p engine-runtime runtime::graph::tests
# 导出同一帧的 World + Render 依赖图核对 QueryStamp / PhysicsStamp 与各节点顺序
cargo run --release --locked -p citadel-studio -- --scene afterlight --npcs 1 --system-graphs target/graphs --graph-frame 12
```
