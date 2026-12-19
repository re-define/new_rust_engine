# UAF 动画运行时（对齐 UE6 `ue6-main` 架构）

学习骨架、混合与蒙皮基础可先读 [动画基础](animation-basics.md)，随后对照 [虚幻 6 动画源码导读](unreal-animation.md)、[物理与动画时序对齐](animation-physics-sync.md) 与 [engine-uaf 模块手册](modules/engine-uaf.md)。

本文完整说明 `engine-uaf` 的架构、运行机制、JSON 节点语法、Rust 扩展接口，以及如何对照 **UE6 (`ue6-main`)** 的 UAF 源码实现四大核心子系统：
1. **模块事件、前置绑定与依赖编排**（`module/*`）
2. **抽象骨架（`AbstractSkeleton`）、预计算绑定与单角色 Skeletal LOD**（`abstract_skeleton/*`、`motion_bank/*`）
3. **加速 Motion Matching（Pose Search）、惯性化、`PoseHistory`、`InteractionAlign` 与平滑 `PoseCadence`**（`motion_bank/pose_search/*`、`history.rs`、`traits/*`）
4. **层级 `StateTree`、多列 `Chooser` / `ProxyTable`、开放 `AnimState` 与共享图并行 VM**（`program/*`、`graph.rs`）

---

## 1. 对照 UE6 (`ue6-main`) UAF 源码映射表

| UE6 UAF 源码路径 (`Engine/Plugins/Experimental/UAF/`) | UE6 职责 | 本引擎 Rust 实现位置与设计 |
| --- | --- | --- |
| `UAF/.../Module/AnimNextModuleInstance.{h,cpp}`, `ModuleTickFunction.{h,cpp}`, `Script/ScriptEventPhase.h`, `SystemDependency.h`, `TaskRunLocation.h`, `UAFVariableScope.h` | 模块事件拓扑编译、GT/WT 绑定阶段（`ExecuteBindings_GT` → `Initialize` → `ExecuteBindings_WT` → `PrePhysics` → `EndPhysics` → `PostPhysics` → `EndTick`）、跨角色依赖波次、作用域变量与延迟主线程动作 | [crates/engine-uaf/src/module/](../crates/engine-uaf/src/module/)（`events.rs`、`variables.rs`、`scheduler.rs`）+ [engine-runtime 双阶段动画调度](../crates/engine-runtime/src/runtime/animation.rs) |
| `UAF/.../AbstractSkeleton/*`, `Attributes/UAFAttributeSchema.{h,cpp}`, `BlendMask/UAFAbstractBlendMask.{h,cpp}`, `BlendProfile/UAFBlendProfile.h`, `ValueRuntime/Transformers/BoneSpace.h` | 语义标签/集合（GUID）、具体骨架绑定、多 LOD 烘焙 `AttributeSchema`、抽象混合遮罩与时间/权重因子配置、局部↔网格空间旋转转换、平移重定向模式 | [crates/engine-uaf/src/abstract_skeleton/](../crates/engine-uaf/src/abstract_skeleton/)（`collections.rs`、`bindings.rs`、`schema.rs`、`space.rs`、`blend.rs`）+ `SkeletonBankBinding::bind_model()` + `infer_default_bone_parents`（含 Spine/Chest）+ `EvaluationVm` 零分配网格空间混合 |
| `UAFPoseSearch/.../MotionMatchingNode.{h,cpp}`, `UAFPoseHistoryNode.h`, `UAFPoseSearchInteractionAlignNode.h`, `PoseSearch/PoseSearchDatabase.cpp` | PCA KD-Tree / VP-Tree / BruteForce 多库检索、`EPoseSearchInterruptMode`、禁止过渡/代价修改/事件标签注解、变量特征通道、`WantedPlayRate`、图内可放置 `PoseHistory` 与 `InteractionAlign` | [crates/engine-uaf/src/motion_bank/pose_search/](../crates/engine-uaf/src/motion_bank/pose_search/)（`index.rs`、`database.rs`、`features.rs`）、[history.rs](../crates/engine-uaf/src/history.rs)、[traits/matching.rs](../crates/engine-uaf/src/traits/matching.rs) |
| `UAFStateTree/.../UAFStateTreeNode.{h,cpp}`, `UAFAnimationTask.h`, `UAFStateTreeSetVariableTask.h`, `UAFStateTreeTransitionPayloads.h`, `UAFConditions/*` | 层级 StateTree、`SelectionBehavior`、`enter_conditions`、`SetVariable`/自定义任务、重入时间跟踪（`elapsed_s` vs `time_ignoring_reentry_s`）、`TimeRemaining`/`InBranchWindow`/`IsLooping`/`StateAnimTaskIsValid` 条件、过渡混合载荷 | [crates/engine-uaf/src/program/machine.rs](../crates/engine-uaf/src/program/machine.rs) 与 [condition.rs](../crates/engine-uaf/src/program/machine/condition.rs) |
| `UAFChooser/.../UAFChooserPlayerNodeBase.{h,cpp}`, `UAFProxyPlayerNode.h`, `UAFChooserOutputParameters.h` | `EvaluationFrequency`（`Auto`/`OnCreate`/`OnUpdate`/`OnLoop`）、多列过滤/姿态历史代价/确定性加权随机、`OutputParameter` 写回、层级继承 `ProxyTable` 与 `proxy_player` | [crates/engine-uaf/src/program/slot.rs](../crates/engine-uaf/src/program/slot.rs) |
| `UAFAnimGraph/.../IUpdate.cpp`, `IEvaluate.cpp`, `EvaluationVM.cpp`, `UAFAnimNode/UAFAnimOp.h` | Update 与 Evaluate 解耦、共享子图缓存、栈式求值 VM、类型化属性包、Trait 接口链（`Super` 查询）与声明式算子 | [crates/engine-uaf/src/program/](../crates/engine-uaf/src/program/)（`compiler.rs`、`update.rs`、`vm.rs`、`values.rs`、`interfaces.rs`、`operation.rs`） |

> 边界说明：UE 编辑器 UI、RigVM 字节码编译器与 `.uasset` 二进制格式不在本引擎兼容范围内；所有图定义与资产配置采用可静态校验的 JSON / 二进制包。

---

## 2. 模块事件与依赖编排（`UafModule`）

`crates/engine-uaf/src/module/` 按 UE6 UAF 模块执行模型拆分为三部分：
- **事件与阶段**（`events.rs`）：`TickGroup`（`PrePhysics`、`StartPhysics`、`DuringPhysics`、`EndPhysics`、`PostPhysics`）、`ScriptEventPhase`（`PreExecute` / `Execute`）、`TaskRunLocation`（`Before` / `After`）、`SystemDependency`、`EventDependencyOrdering`、`TraitEvent`（`Transient` / `Infinite` / `Ticks(n)` 生命周期与跨事件广播）、`ModuleActionEvent`（工作线程延迟至主线程执行的动作）。
- **作用域变量容器**（`variables.rs`）：`VariableScope`（`Input` / `Internal` / `Output`）、`ModuleVariableLayout`、`ModuleVariableContainer`。游戏线程在 `ExecuteBindings_GT` 写入输入代理缓存 `proxy_snapshot`，`ExecuteBindings_WT` 通过 `apply_staged_bindings()` 原子合入 `working` 并叠加调试覆盖 `overrides`，`EndTick` 执行 `publish_outputs()` 发布 `Output` 变量并递增 `output_revision`。
- **拓扑编译器与跨角色波次调度器**（`scheduler.rs`）：`UafModule::compile` 将生命周期事件（`ExecuteBindings_GT`、`Initialize`、`ExecuteBindings_WT`、`PrePhysics`、`EndPhysics`、`PostPhysics` 等）及自定义 `UserEventSpec` 线性化为 `CompiledModuleEvent` / `ModuleEventTickFunction` 链；`schedule_module_waves` 对跨角色 `CrossModuleDependency` 进行拓扑分层，输出无竞争并行波次。

在 `engine-runtime` 中的真实帧内挂载点：
1. **`EvaluateAnimation`（`PrePhysics` 阶段，姿态求值前完成绑定）**：先对挂载模块的角色依次执行 `PrePhysics::PreExecute`（`ExecuteBindings_GT`）与 `PrePhysics::Execute`（首次触发 `Initialize` + `ExecuteBindings_WT` 将暂存输入提交至 `working`），随后再向 `WorkerPool` 并行派发 `evaluate_pose_jobs`，确保 `Input` 作用域变量在**当前帧 N** 立即生效（零 1 帧延迟）。
2. **`PhysicalPose`（`PrePhysics` 阶段）**：`prepare_targets` 使用预计算的 `SkeletonBankBinding::bind_model()` 产出运动学骨骼目标与动态 `JointDrive` 马达。
3. **`PhysicsSimulation`**：封印并投递异步 Rapier 刚体批次（单步模式下同步收口）。
4. **`AnimationPostPhysics`（`EndPhysics` / `PostPhysics` 阶段）**：`PhysicalPose::blend_physics` 混合刚体姿态（按 `fill_topological_order` 遍历非拓扑骨架，异步帧采用 Frame N−1 根 `prev_submitted_root` 消除转身拖尾）→ 更新 `PoseStage::Published` 历史 → **先只读校验 `inst.has_module()` 再可变借用**（保护休眠角色 `PosePublication` 缓存不被误脏化），依次执行 `EndPhysics` / `PostPhysics` / `EndTick` 与 `flush_main_thread_actions()`。

---

## 3. 抽象骨架（`AbstractSkeleton`）、预计算绑定与 Skeletal LOD

`crates/engine-uaf/src/abstract_skeleton/` 与 `motion_bank.rs` 将动画逻辑与具体网格骨骼命名彻底解耦：
- **语义标签与层级集合**（`collections.rs`）：`AbstractSkeletonLabelCollection`（23 项 `STANDARD_BONE_LABELS` + `LabelGuid`）、`AbstractSkeletonSetCollection`（拓扑有序集合 `FullBody`、`UpperBody`、`LowerBody`、`Spine`、`LeftArm`、`RightArm`、`LeftLeg`、`RightLeg`、`Head`、`Hands`、`Feet`）。
- **具体绑定与预计算矩阵**（`bindings.rs` & `motion_bank.rs`）：
  - `AbstractSkeletonLabelBinding::map_bones_from` 先按精确骨骼名匹配，失败时按共享 `LabelGuid` 自动映射（兼容 Mixamo、UE Mannequin、Kimodo-SOMA）；`TranslationRetargetMode`（`Animation`、`Skeleton`、`AnimationScaled`、`AnimationRelative`、`OrientAndScale`）实现 UE6 平移重定向。
  - `SkeletonBankBinding::build` 在加载绑定时一次性预计算 `bind_model()`（每关节 `inverse_bind_matrices[j].inverse()`）供 `PhysicalPose` 与 `PoseHistory::publish` 复用，避免每帧矩阵求逆。
  - `infer_default_bone_parents` 在 `bank.json` 未显式标注父链时，沿完整语义层级链（包含 `Pelvis -> Spine -> Spine01 -> Spine02 -> Spine03 -> Chest -> Neck/Head/Clavicles` 及左右腿链）向上查找最近已有且索引更小的祖先，为 `BlendRotationSpace::MeshSpace` 和层次化 `BonePosition` 特征提供开箱即用的拓扑父链。
- **多 LOD `AttributeSchema`、单角色 Skeletal LOD 与 `BoneSpace`**（`schema.rs`、`blend.rs`、`space.rs`、`motion_bank/lod.rs`）：
  - `SkeletonBankBinding::set_required_joints` 合并网格蒙皮权重、挂点与 IK 必需关节并做父链闭包，烘焙父闭 `JointPlan` 与 2 级 `AttributeSchema`（LOD 0 完整骨架 / LOD 1 裁剪骨架）。
  - 单个绑定物理骨骼或装配体的角色通过 `PoseJob::force_full_skeleton` 独立走全骨架 FK，不影响同骨架其余人群的裁剪 LOD；休眠角色需求扩展时由 `UafInstance::complete_display` 原地补算省略分支。
  - `AbstractBlendMask` 支持在 JSON 中混用 `"sets"`、`"labels"` 与 `"bones"`；`BlendProfileType` 支持 `time_factor` / `weight_factor`；`BoneSpace`（`local_to_mesh_rotation` / `mesh_rotation_to_local`）配合 `EvaluationVm` 复用草稿缓冲实现零堆分配 `MeshSpace` 旋转混合。
- **跨骨架动作库导入**：在 `bank.json` 的 `libraries` 中声明 `"retarget": true`（或提供 `abstract-skeleton.json`），即可自动重映射外部动作库，同时保留默认模式下的严格骨名校验。

---

## 4. 加速 Pose Search、惯性化、平滑 `PoseCadence` 与开放 `AnimState`

### 4.1 可配置多库与空间加速索引（`pose-search.json`）

`crates/engine-uaf/src/motion_bank/pose_search/` 支持三大检索加速模式（`"index"` 字段，默认 `pca_kd_tree`）：
- **`pca_kd_tree`**：加载时对加权特征矩阵计算均值与协方差，通过幂迭代 + Gram-Schmidt 正交化 + Hotelling 降维提取最多 8 维标准正交主成分构建中位数切分 KD-Tree，利用 Parseval 不等式 `||Vᵀ(q - x)||² ≤ ||q - x||²` 与每库最小偏置下界执行数学精确的分支定界剪枝。
- **`vp_tree`**：度量空间优势点树（对应 UE6 `FVPTree` / `SearchVPTree`），利用三角不等式做精确剪枝。
- **`brute_force`**：线性全量扫描（与上述两种索引保证选出完全一致的 `(database, sample_index)` 与代价）。

### 4.2 特征通道、中断模式、注解与初始化/惯性化修正

- **特征通道（`features.rs`）**：`trajectory_position`、`trajectory_heading`、`trajectory_velocity`、`foot_position`、`foot_velocity`、`hip`、`bone_rotation`、`bone_position`、`variable_float` / `variable_bool`（实时读取角色或 `UafModule` 工作变量）、`phase`、`speed`。
- **中断模式（`PoseSearchInterruptMode`）**：`DoNotInterrupt`、`InterruptOnDatabaseChange`（默认）、`InterruptOnDatabaseChangeAndInvalidateContinuingPose`、`ForceInterrupt`、`ForceInterruptAndInvalidateContinuingPose`。
- **数据库注解（`database.rs`）**：`block_transitions`（允许续播穿越、阻止外部跃入）、`cost_modifiers`（按片段相位窗口加减代价偏置）、`events`（构建 `tag -> samples` 倒排索引供 `request_pose_search_event` / `PoseQuery.event_tag` 触发）；`actor.wanted_play_rate = Some((min, max))` 按轨迹期望速度与姿态地面速度之比缩放 `playback_speed`。
- **`UafInstance::initialized` 与 `clip_time_s` 解耦**：`initialized: bool` 独立追踪首帧初始化状态；`clip_time_s` 在循环回绕（`SelectionReason::Loop`）及 `InertializationTrait::cut` 切入新样本时准确重置为片段内相对时间，彻底消除循环或跳转误触发首次分散采样的问题。
- **精确惯性化速度捕获（`InertializationTrait::cut`）**：在捕获三次 Hermite 位置与速度残差时，同时应用 `inst.mirrored`（左右对称骨映射与 YZ 平面四元数/髋 X 反射）、`effective_fps = bank.fps * inst.playback_speed.clamp(0.45, 1.85)` 以及循环片段末尾到 `clip.start` 的无缝回绕，消除镜像和变速切入时的速度不连续过冲。
- **平滑 `PoseCadence` 切档与固定步降级保护**：`PoseCadence::tick` 在两个已预热降频档位（如 `30 Hz ↔ 15 Hz`）间切换时采用 `smooth_tier_shift` 保留 `warm` 插值连续性（不再把 `alpha` 骤拉至 `1.0`），配合运行时屏幕高度滞回（`42/48 px`、`16/20 px`）杜绝边界闪烁；启用固定步的角色若处于“仅动画域活跃、Mover 休眠”圆环（`PoseJob::mover_active == false`），自动回退到显示推进防止冻结。
- **开放 `AnimState(u32)`**（`graph.rs`）：取代封闭枚举，保留 `IDLE(0)..DASH(10)` 11 个内置运动状态，并经线程安全 `AnimState::from_name` 动态分配 `>= 1024` 的自定义状态 ID（完整支持 Serde 名称往返）。

### 4.3 `pose_history` 与 `interaction_align` 节点

- **`op: "pose_history"`**：配置环形历史容量（`pose_count` 2..=128）、采样间隔（`sampling_interval_s`）、关注骨骼与浮动曲线列表（`collected_curves`）；VM 在 `Task::CapturePoseHistory` 将当前姿态的 `PoseValues` 浮点通道暂存并在 `PoseHistory::record` 同步落盘，支持 `history.curve_value(name, age)` 线性插值回查。
- **`op: "interaction_align"`**：消费 `actor.set_interaction_align_target(pos, rot, time_remaining_s)`，在 Update 阶段按 `BlendCurve` 与线/角速度上限将 `last_root_motion` 平滑对齐至目标位置与朝向。

---

## 5. 层级 `StateTree`、多列 `Chooser` 与 `ProxyTable`

### 5.1 层级 `state_tree`（兼容 `state_machine`）

- **状态选择与准入**：父状态支持 `selection_behavior: "try_select_children_in_order" | "try_enter"`，可省去 `initial` 字段直接按子状态声明顺序尝试进入首个通过全部 `enter_conditions` 的叶子状态。
- **状态生命周期任务（`tasks`）**：支持内置 `set_variable`（`on_enter`/`on_tick`/`on_exit`）、`emit_event`、`emit_notify`，以及通过 `TraitRegistry::register_state_task` 注册的任意 Rust `StateTreeTask`；参数写入与事件脉冲通过 `GraphEffects` 在同帧立即生效。
- **UE6 UAF 条件集合（`condition.rs`）**：支持 `all`、`any`、`not`、`signal`、`motion`、`after`、`event`、`finished`、`parameter`、`test`，以及 `time_in_state { op, value, ignore_reentry }`、`time_remaining { sequence, op, value, ratio }`、`is_looping { sequence, expected }`、`in_branch_window { name }`、`angle_threshold { op, degrees }`、`distance_threshold { op, distance }`、`state_anim_task_is_valid { target }`。
- **过渡触发与混合载荷**：支持 `trigger: "on_tick" | "on_event" | "on_state_completed"`、`reenter: bool`，过渡可显式声明或继承目标状态的 `default_transition`（`blend_s`、`curve`、`method: "live" | "freeze" | "inertial" | "dead_blend"`、`rotation_space: "local" | "mesh_space"`）。非 `Live` 模式在 VM 中通过 `Task::BranchRecord` 捕获源姿态后立即裁剪离开分支并执行 `Task::BranchApplyCapture`。

### 5.2 多列 `chooser` 与层级 `proxy_player`

- **`op: "chooser"`**：支持 `frequency`（`auto` / `on_create` / `on_update` / `on_loop`）、`selection_mode`（`first_match` / `lowest_pose_cost` / `random_weighted`）、多列 `filters`（`bool_equals`、`float_range`、`condition`）以及行级 `settings`（`blend_s`/`curve`/`method`/`rotation_space`/`play_rate`/`mirrored` 与 `outputs` 参数写回）。
- **`op: "proxy_player"` + `ProxyTable`**：`ProxyTable` 支持 `with_parent(Arc<ProxyTable>)` 链式继承（最多 16 层），按角色经 `graph.set_proxy_table(&mut actor, table)` 实时切换姿态/武器映射表。

---

## 6. 节点速查表

| 节点 `op` | 关键参数 | 作用与求值行为 |
| --- | --- | --- |
| `motion_match` | 可选 `footsteps` | 执行 Pose Search / 传统 KD-Tree 检索与镜像采样，发出触地足音 |
| `sequence` | `clip`、`rate`、`loop_mode`、`timeline`、`tracks` | 播放单个片段，支持同步组标记相位映射、状态窗口通知与类型化曲线轨道 |
| `state_tree` / `state_machine` | `entry`、`states`、`transitions` | 层级状态树（准入条件、任务、重入、`Live`/`Freeze`/`Inertial`/`DeadBlend` 过渡） |
| `chooser` | `fallback`、`rows`、`frequency`、`selection_mode`、`method` | 多列条件/姿态代价/加权随机选择，支持行级结果设置与输出参数写回 |
| `proxy_player` | `key`、`fallback`、`options`、`frequency`、`method` | 通过角色绑定的层级 `ProxyTable` 动态解析抽象键到具体子图 |
| `slot` | `fallback`、`options` | 按角色句柄外部注入子图，支持 `Live`/`Freeze`/`Inertial`/`DeadBlend` |
| `pose_history` | `input`、`pose_count`、`sampling_interval_s`、`collected_bones`、`collected_curves` | 配置姿态环形历史并捕获指定 `PoseValues` 浮点曲线 |
| `interaction_align` | `input`、`blend_duration_s`、`curve`、`warp_translation`、`warp_rotation` | 按速度上限平滑对齐根运动至交互目标 |
| `blend` / `blend_stack` | `a`/`b` 或 `base`/`layers`/`actions`、`mask`、`additive`、`rotation_space` | 支持静态层、动态动作实例栈、抽象集合遮罩、叠加与零分配 `MeshSpace` 旋转混合 |
| `subgraph` / `graph_input` | `graph`、`inputs` / `name` | 编译期展开可复用模板，实例私有状态但共享外部输入边 |
| `operation` | `name`、`inputs`、`params` | 运行通过 `TraitRegistry::register_operation` 注册的多输入自定义算子 |
| `trait_node` / `trait_stack` | `inputs`/`input`、`traits` | 挂载 `PoseTrait` 与通用 `AnimationTrait`（支持 `TraitView` 下层接口查询） |
| `mover` / `traversal` | `input` | 读取固定步动作程序或翻越片段游标 |
| `inertialize` / `foot_ik` / `upper_body` / `double_jump` / `hit` | `input` | 三次 Hermite 惯性化、世界空间双脚锁定、上身叠加、二段跳收腿、受击胸椎反冲 |
| `previous` / `reference` | 无 | 读取冻结/上一帧姿态或零位参考姿态 |

---

## 7. 可执行 JSON 图示例（由单元测试自动验证）

以下示例均直接被 `crates/engine-uaf/src/program/tests*` 通过 `include_str!` 加载编译并在真实运行时中执行断言。

### 可直接使用的分层图

上身播放 `walk_41`，同时基础步态与地面 IK 继续控制下身（打开 `upper_body_overlay` 后生效）：

```json
{
  "root": "layer",
  "nodes": [
    { "id": "stride", "op": "motion_match" },
    { "id": "ground", "op": "foot_ik", "input": "stride" },
    { "id": "arms", "op": "sequence", "clip": "walk_41", "rate": 1.0 },
    { "id": "layer", "op": "blend", "a": "ground", "b": "arms", "weight": "overlay", "mask": "upper_body" }
  ]
}
```

### 步态同步、分层和通知

使用 `stride` 同步组按公共标记对齐 `walk_41` 与 `run_41` 的落脚相位，并在 `blend_stack` 中叠加带 `neck` 具名遮罩的参考姿态（同样支持 `"sets": {"UpperBody": 1.0}` 与 `"rotation_space": "mesh_space"`）：

```json
{
  "root": "mix",
  "history": "post_ik",
  "masks": {"neck": {"default": 0.0, "hip": 0.0, "bones": {"Neck_07": 0.6}}},
  "nodes": [
    {"id":"walk","op":"sequence","clip":"walk_41","timeline":{
      "group":"stride","priority":1,
      "markers":[{"name":"L","phase":0.0},{"name":"R","phase":0.5}],
      "notifies":[{"name":"left","phase":0.0},{"name":"support","phase":0.5,"end":0.8}]
    }},
    {"id":"run","op":"sequence","clip":"run_41","timeline":{
      "group":"stride",
      "markers":[{"name":"L","phase":0.0},{"name":"R","phase":0.4}]
    }},
    {"id":"neutral","op":"reference"},
    {"id":"mix","op":"blend_stack","base":"walk","layers":[
      {"input":"run","weight":0.35},
      {"input":"neutral","weight":0.5,"mask":"neck"}
    ]}
  ]
}
```

### 场景自定义状态机

使用 `state_machine`（或升级后的 `state_tree`，支持 `selection_behavior`、`enter_conditions`、`tasks`、`reenter` 与 `Freeze`/`Inertial`/`DeadBlend` 捕获过渡）通过图参数、事件与物理信号编排层级状态：

```json
{
  "root":"behaviour",
  "parameters":{"armed":false},
  "nodes":[
    {"id":"locomotion","op":"motion_match"},
    {"id":"look","op":"sequence","clip":"walk_41"},
    {"id":"behaviour","op":"state_machine","entry":"normal",
     "states":[
       {"name":"normal","initial":"patrol"},
       {"name":"patrol","parent":"normal","input":"locomotion"},
       {"name":"alert","input":"look"}
     ],
     "transitions":[
       {"from":"normal","to":"alert","blend_s":0.12,
        "when":{"all":[{"event":"noise"},{"parameter":{"name":"armed","value":true}}]}},
       {"from":"alert","to":"normal","blend_s":0.18,
        "when":{"any":[{"after":0.8},{"signal":"airborne"}]}}
     ]}
  ]
}
```

### 可复用子图、动作槽与 Chooser

两次实例化上身模板 `hold`，各自隔离时钟/同步组并通过 `graph_input` 共享底层 `move` 姿态（VM 只采样一次 `move`）；`slot`、`chooser` 与 `proxy_player` 共享同一套中断混合与捕获过渡机制：

```json
{
  "root":"hands",
  "parameters":{"strength":1.0},
  "subgraphs":{"hold":{"root":"layer","nodes":[
    {"id":"body","op":"graph_input","name":"base"},
    {"id":"arms","op":"sequence","clip":"walk_41","timeline":{
      "group":"action","notifies":[{"name":"grip","phase":0.0,"end":0.75}]}},
    {"id":"layer","op":"blend","a":"body","b":"arms","mask":"upper_body",
     "weight":{"parameter":"strength"}}
  ]}},
  "nodes":[
    {"id":"move","op":"motion_match"},
    {"id":"left","op":"subgraph","graph":"hold","inputs":{"base":"move"}},
    {"id":"right","op":"subgraph","graph":"hold","inputs":{"base":"move"}},
    {"id":"hands","op":"slot","fallback":"move","options":{"L":"left","R":"right"}}
  ]
}
```

### 动画 VM 的姿态包与算子

声明类型化 `channels`（支持精确骨名或 `AbstractSkeleton` 语义标签）并随序列相位输出接触强度、局部平移与布尔属性（写时复制，且按混合层遮罩同步插值）：

```json
{
  "root":"reach",
  "channels":{
    "grip":{"default":1.0,"bone":"wrist_r","role":"right_hand"},
    "offset":{"default":[0,0,0],"bone":"wrist_r","role":"translation"},
    "closed":{"default":false}
  },
  "nodes":[{"id":"reach","op":"sequence","clip":"walk_41","tracks":{
    "grip":[[0.0,0.0],[0.4,1.0],[0.8,1.0],[1.0,0.0]],
    "offset":[[0.0,[0,0,0]],[0.4,[0,0.03,0]],[1.0,[0,0,0]]],
    "closed":[[0.0,false],[0.4,true],[0.8,false]]
  }}]
}
```

---

## 8. 验证命令

```powershell
# 运行全部 UAF 单测与文档内嵌 JSON 图回归测试
cargo test --locked -p engine-uaf
# 运行运行时动画、物理同步与模块边界测试
cargo test --locked -p engine-runtime --lib --test module_boundaries
```
