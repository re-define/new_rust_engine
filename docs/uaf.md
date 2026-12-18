# UAF 动画运行时（对齐 UE6 `ue6-main` 架构）

学习骨架、混合与蒙皮基础可先读 [动画基础](animation-basics.md)，随后对照 [虚幻 6 动画源码导读](unreal-animation.md)、[物理与动画时序对齐](animation-physics-sync.md) 与 [engine-uaf 模块手册](modules/engine-uaf.md)。

本文完整说明 `engine-uaf` 的架构、运行机制、JSON 节点语法、Rust 扩展接口，以及如何对照 **UE6 (`ue6-main`, `8c550612`)** 的 UAF 源码实现四大核心子系统：
1. **模块事件与依赖编排**（`module/*`）
2. **抽象骨架（`AbstractSkeleton`）与骨架解耦**（`abstract_skeleton/*`）
3. **Motion Matching（Pose Search）、`PoseHistory` 与 `InteractionAlign`**（`motion_bank/pose_search/*`、`history.rs`）
4. **层级 `StateTree`、多列 `Chooser` 与 `ProxyTable`、以及共享图与并行求值 VM**（`program/*`、`traits/*`）

---

## 1. 对照 UE6 (`ue6-main`) UAF 源码映射表

| UE6 UAF 源码路径 (`Engine/Plugins/Experimental/UAF/`) | UE6 职责 | 本引擎 Rust 实现位置与设计 |
| --- | --- | --- |
| `UAF/.../Module/AnimNextModuleInstance.{h,cpp}`, `ModuleTickFunction.{h,cpp}`, `Script/ScriptEventPhase.h`, `SystemDependency.h`, `TaskRunLocation.h`, `UAFVariableScope.h` | 模块事件拓扑编译、GT/WT 绑定阶段（`ExecuteBindings_GT` → `Initialize` → `ExecuteBindings_WT` → `PrePhysics` → `EndPhysics` → `PostPhysics` → `EndTick`）、跨角色依赖波次、作用域变量与延迟主线程动作 | [crates/engine-uaf/src/module/](../crates/engine-uaf/src/module/)（`events.rs`、`variables.rs`、`scheduler.rs`）+ [engine-runtime 动画与物理双阶段调度](../crates/engine-runtime/src/runtime/animation.rs) |
| `UAF/.../AbstractSkeleton/*`, `Attributes/UAFAttributeSchema.{h,cpp}`, `BlendMask/UAFAbstractBlendMask.{h,cpp}`, `BlendProfile/UAFBlendProfile.h`, `ValueRuntime/Transformers/BoneSpace.h` | 语义标签/集合集合（GUID）、具体骨架绑定、多 LOD 烘焙 `AttributeSchema`、抽象混合遮罩与时间/权重因子配置、局部↔网格空间旋转转换、平移重定向模式 | [crates/engine-uaf/src/abstract_skeleton/](../crates/engine-uaf/src/abstract_skeleton/)（`collections.rs`、`bindings.rs`、`schema.rs`、`space.rs`、`blend.rs`）+ `MotionBank` 默认父链推导与 `EvaluationVm` 零分配网格空间混合 |
| `UAFPoseSearch/.../MotionMatchingNode.{h,cpp}`, `UAFPoseHistoryNode.h`, `UAFPoseSearchInteractionAlignNode.h`, `PoseSearch/PoseSearchDatabase.cpp` | PCA KD-Tree / VP-Tree / BruteForce 多库检索、`EPoseSearchInterruptMode`、禁止过渡/代价修改/事件标签注解、变量特征通道、`WantedPlayRate`、图内可放置 `PoseHistory` 与 `InteractionAlign` | [crates/engine-uaf/src/motion_bank/pose_search/](../crates/engine-uaf/src/motion_bank/pose_search/)（`index.rs`、`database.rs`、`features.rs`）、[history.rs](../crates/engine-uaf/src/history.rs)、[traits/matching.rs](../crates/engine-uaf/src/traits/matching.rs) |
| `UAFStateTree/.../UAFStateTreeNode.{h,cpp}`, `UAFAnimationTask.h`, `UAFStateTreeSetVariableTask.h`, `UAFStateTreeTransitionPayloads.h`, `UAFConditions/*` | 层级 StateTree、`SelectionBehavior`、`enter_conditions`、`SetVariable`/自定义任务、重入时间跟踪（`elapsed_s` vs `time_ignoring_reentry_s`）、`TimeRemaining`/`InBranchWindow`/`IsLooping`/`StateAnimTaskIsValid` 条件、过渡混合载荷 | [crates/engine-uaf/src/program/machine.rs](../crates/engine-uaf/src/program/machine.rs) 与 [condition.rs](../crates/engine-uaf/src/program/machine/condition.rs) |
| `UAFChooser/.../UAFChooserPlayerNodeBase.{h,cpp}`, `UAFProxyPlayerNode.h`, `UAFChooserOutputParameters.h` | `EvaluationFrequency`（`Auto`/`OnCreate`/`OnUpdate`/`OnLoop`）、多列过滤/姿态历史代价/确定性加权随机、`OutputParameter` 写回、层级继承 `ProxyTable` 与 `proxy_player` | [crates/engine-uaf/src/program/slot.rs](../crates/engine-uaf/src/program/slot.rs) |
| `UAFAnimGraph/.../IUpdate.cpp`, `IEvaluate.cpp`, `EvaluationVM.cpp`, `UAFAnimNode/UAFAnimOp.h` | Update 与 Evaluate 解耦、共享子图缓存、栈式求值 VM、类型化属性包、Trait 接口链（`Super` 查询）与声明式算子 | [crates/engine-uaf/src/program/](../crates/engine-uaf/src/program/)（`compiler.rs`、`update.rs`、`vm.rs`、`values.rs`、`interfaces.rs`、`operation.rs`） |

> 边界说明：UE 编辑器 UI、RigVM 字节码编译器与 `.uasset` 二进制格式不在本引擎兼容范围内；所有图定义与资产配置采用可静态校验的 JSON / 二进制包。

---

## 2. 模块事件与依赖编排（`UafModule`）

`crates/engine-uaf/src/module/` 严格按 UE6 UAF 的模块执行模型拆分为三部分：
- **事件与阶段**（`events.rs`）：`TickGroup`（`PrePhysics`、`DuringPhysics`、`EndPhysics`、`PostPhysics`）、`ScriptEventPhase`（`PreExecute` / `Execute` / `PostExecute`）、`TaskRunLocation`（`Before` / `After`）、`SystemDependency`、`EventDependencyOrdering`、`TraitEvent`（`Lifetime` 生命周期与跨事件广播）、`ModuleActionEvent`（工作线程延迟至主线程执行的动作）。
- **作用域变量容器**（`variables.rs`）：`VariableScope`（`Input` / `Output` / `Internal`）、`ModuleVariableLayout`、`ModuleVariableContainer`。游戏线程在 `ExecuteBindings_GT` 写入输入代理缓存，工作线程在 `ExecuteBindings_WT` 拉取快照并隔离写入内部/输出草稿，`EndTick` 原子执行 `publish_outputs()` 对外发布。
- **拓扑编译器与跨角色波次调度器**（`scheduler.rs`）：`UafModule::compile` 将生命周期事件（`Initialize`、`ExecuteBindings_GT`、`ExecuteBindings_WT`、`PrePhysics`、`EndPhysics`、`PostPhysics`、`EndTick`）及自定义 `UserEventSpec` 编译为线性化 `ModuleEventTickFunction` 列表；`schedule_module_waves` 对跨角色 `CrossModuleDependency` 进行拓扑分层，输出无数据竞争的并行波次。

在 `engine-runtime` 中的真实帧内挂载点：
1. `EvaluateAnimation`：主线程运行 `PrePhysics::PreExecute`（GT 绑定） → `WorkerPool` 并行执行 `evaluate_pose_jobs` → 运行 `PrePhysics::Execute`。
2. `PhysicalPose`：`prepare_targets` 输出运动学骨骼目标与关节马达。
3. `PhysicsSimulation`：提交异步 Rapier 刚体批次。
4. `AnimationPostPhysics`：`PhysicalPose::blend_physics` 混合刚体姿态 → 更新 `PoseStage::Published` 历史 → 运行 `EndPhysics` / `PostPhysics` 模块事件 → `EndTick` 发布输出变量 → `flush_main_thread_actions()` 刷新延迟主线程动作。

---

## 3. 抽象骨架（`AbstractSkeleton`）与骨架解耦

`crates/engine-uaf/src/abstract_skeleton/` 将动画逻辑与具体网格骨骼命名彻底解耦：
- **语义标签与层级集合**（`collections.rs`）：`AbstractSkeletonLabelCollection`（23 项标准人形语义标签 `STANDARD_BONE_LABELS` + `LabelGuid`）、`AbstractSkeletonSetCollection`（拓扑有序骨骼集合如 `FullBody`、`UpperBody`、`LowerBody`、`Spine`、`LeftArm`、`RightArm`、`LeftLeg`、`RightLeg`、`Head`、`Hands`、`Feet`）。
- **具体绑定与跨骨架映射**（`bindings.rs`）：`AbstractSkeletonLabelBinding` 将抽象标签映射到具体骨骼（兼容 Mixamo、UE Mannequin、Kimodo 等命名）；`map_bones_from` 先按精确骨骼名匹配，失败时按共享 `LabelGuid` 自动映射；`TranslationRetargetMode`（`Animation`、`Skeleton`、`AnimationScaled`、`AnimationRelative`、`OrientAndScale`）实现 UE6 平移重定向数学。
- **多 LOD 属性架构与遮罩/配置**（`schema.rs`、`blend.rs`、`space.rs`）：
  - `AttributeSchema::bake` 针对完整骨架（LOD 0）和 `JointPlan` 裁剪骨架（LOD 1）一次性烘焙 `NamedSetSchema` / `TypedSetSchema`。
  - `AbstractBlendMask` 按拓扑父集合权重继承填充 `WeightValueBundle`，在 JSON 中支持 `"sets": {"UpperBody": 1.0}`、`"labels": {"RightHand": 0.5}` 与 `"bones"` 混合声明。
  - `BlendProfileType` 同时支持 `time_factor` 与 `weight_factor`。
  - `BoneSpace`（`local_to_mesh_rotation` / `mesh_rotation_to_local`）配合 `MotionBank` 自动推导的父链与 `EvaluationVm` 复用草稿缓冲实现零堆分配的 `BlendRotationSpace::MeshSpace` 旋转混合。
- **跨骨架动作库导入**：在 `bank.json` 的 `libraries` 中声明 `"retarget": true`（或提供 `abstract-skeleton.json`），即可将不同骨架命名的外部动作库按 `AbstractSkeletonLabelBinding` 自动重映射到目标库，同时保留默认未开启时的严格骨名错误校验。

---

## 4. Motion Matching（Pose Search）、`PoseHistory` 与 `InteractionAlign`

### 4.1 可配置多库与空间加速索引（`pose-search.json`）

`crates/engine-uaf/src/motion_bank/pose_search/` 支持三大检索加速模式（`"index"` 字段，默认 `pca_kd_tree`）：
- **`pca_kd_tree`**：加载时对加权特征矩阵计算均值与协方差矩阵，通过幂迭代 + Gram-Schmidt 正交化提取最多 8 维标准正交主成分，构建中位数切分 KD-Tree；利用 Parseval 不等式 `||Vᵀ(q - x)||² ≤ ||q - x||²` 与每库最小负偏置下界做**数学严格精确**的分支定界剪枝。
- **`vp_tree`**：度量空间优势点树（对应 UE6 `FVPTree` / `SearchVPTree`），利用三角不等式与球面上下界做精确剪枝。
- **`brute_force`**：线性全量扫描（可用于回归验证，上述三种模式保证选出完全一致的 `(database, sample_index)` 与代价）。

### 4.2 特征通道、中断模式与数据库注解

- **特征通道（`features.rs`）**：`trajectory_position`、`trajectory_heading`、`trajectory_velocity`、`foot_position`、`foot_velocity`、`hip`、`bone_rotation`（抽象标签或骨名，无四元数符号跳变）、`bone_position`（沿推导父链的髋相对位置）、`variable_float` / `variable_bool`（实时读取角色或 `UafModule` 变量，对照各片段标注值）、`phase`、`speed`。
- **中断模式（`PoseSearchInterruptMode`）**：`DoNotInterrupt`、`InterruptOnDatabaseChange`（默认）、`InterruptOnDatabaseChangeAndInvalidateContinuingPose`、`ForceInterrupt`、`ForceInterruptAndInvalidateContinuingPose`。
- **数据库注解（`database.rs`）**：
  - `block_transitions`：允许续播穿越窗口，阻止外部跃迁进入禁止过渡区间。
  - `cost_modifiers`：为指定片段相位窗口叠加正/负 `cost_bias`。
  - `events`：构建 `tag -> samples` 倒排索引，通过 `actor.request_pose_search_event("tag")` 或 `PoseQuery.event_tag` 触发事件标签检索。
- **期望播放速率**：`actor.wanted_play_rate = Some((min, max))` 按期望轨迹速度与所选姿态地面速度之比平滑缩放 `playback_speed`。

### 4.3 `pose_history` 与 `interaction_align` 节点

- **`op: "pose_history"`**：配置环形历史容量（`pose_count` 2..=128）、采样间隔（`sampling_interval_s`）、关注骨骼（抽象标签/骨名）及浮动曲线捕获列表（`collected_curves`）；VM 在 `Task::CapturePoseHistory` 将当前姿态的 `PoseValues` 浮点通道暂存并在 `PoseHistory::record` 推进槽位时同步落盘，支持 `history.curve_value(name, age)` 线性插值回查。
- **`op: "interaction_align"`**：消费 `actor.set_interaction_align_target(pos, rot, time_remaining_s)`，在 Update 阶段按 `BlendCurve` 与线/角速度上限将 `last_root_motion` 平滑对齐至目标位置与朝向。

---

## 5. 层级 `StateTree`、多列 `Chooser` 与 `ProxyTable`

### 5.1 层级 `state_tree`（兼容 `state_machine`）

- **状态选择与准入**：父状态支持 `selection_behavior: "try_select_children_in_order" | "try_enter"`，可省去 `initial` 字段直接按子状态声明顺序尝试进入首个通过全部 `enter_conditions` 的叶子状态。
- **状态生命周期任务（`tasks`）**：支持内置 `set_variable`（`on_enter`/`on_tick`/`on_exit`）、`emit_event`、`emit_notify`，以及通过 `TraitRegistry::register_state_task` 注册的任意 Rust `StateTreeTask`；参数写入与事件脉冲通过 `GraphEffects` 在同帧立即生效。
- **UE6 UAF 条件集合（`condition.rs`）**：除 `all`/`any`/`not`/`signal`/`motion`/`after`/`event`/`finished`/`parameter`/`test` 外，新增：
  - `time_in_state { op, value, ignore_reentry }`（配合 `reenter: true` 区分 `elapsed_s` 与跨重入累计的 `time_ignoring_reentry_s`）
  - `time_remaining { sequence, op, value, ratio }`（支持秒或归一化剩余比例，缺省自动检查当前叶序列）
  - `is_looping { sequence, expected }`
  - `in_branch_window { name }`（查询当前活跃的具名状态通知窗口）
  - `angle_threshold { op, degrees }` 与 `distance_threshold { op, distance }`
  - `state_anim_task_is_valid { target }`（预检目标 `Chooser` 或 `ProxyPlayer` 是否有有效非兜底匹配项）
- **过渡触发与混合载荷**：支持 `trigger: "on_tick" | "on_event" | "on_state_completed"`、`reenter: bool`，过渡可显式声明或继承目标状态的 `default_transition`（`blend_s`、`curve`、`method: "live" | "freeze" | "inertial" | "dead_blend"`、`rotation_space: "local" | "mesh_space"`）。非 `Live` 模式在 VM 中通过 `Task::BranchRecord` 捕获源姿态（及速度残差）后立即裁剪离开分支并执行 `Task::BranchApplyCapture`。

### 5.2 多列 `chooser` 与层级 `proxy_player`

- **`op: "chooser"`**：
  - `frequency`：`auto` / `on_create`（首次相关锁定）/ `on_update` / `on_loop`（在所选序列循环或结束时重评估）。
  - `selection_mode`：`first_match`（默认）/ `lowest_pose_cost`（结合 `PoseHistory` 双脚特征或期望速度评分）/ `random_weighted`（基于实体号与帧修订的确定性加权抽样）。
  - 每行支持 `when` + 多列 `filters`（`bool_equals`、`float_range`、`condition`）+ `settings`（行级 `blend_s`/`curve`/`method`/`rotation_space`/`play_rate`/`mirrored` 与 `outputs` 参数写回）。
- **`op: "proxy_player"` + `ProxyTable`**：
  - `ProxyTable` 支持 `with_parent(Arc<ProxyTable>)` 链式继承（最多 16 层），按角色通过 `graph.set_proxy_table(&mut actor, table)` 实时绑定或切换武器/姿态配置表，自动按 `frequency` 与过渡模式平滑切换子图。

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
# 运行全部 UAF 单测（含 module、abstract_skeleton、uaf_ue6、lod、search、simulation 等）
cargo test --locked -p engine-uaf
# 运行运行时动画、物理同步与模块边界测试
cargo test --locked -p engine-runtime --lib --test module_boundaries
```
