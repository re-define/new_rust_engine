# 虚幻 6（UE6）动画源码对照导读

[动画基础](animation-basics.md) · [本引擎 UAF 运行时](uaf.md) · [物理与动画时序](animation-physics-sync.md) · [engine-uaf 手册](modules/engine-uaf.md)

本文基于本地 **UE6 开发树（`ue6-main` 提交 `8c550612`，`Engine/Build/Build.version` = `6.0.0`）** 与 **UE 5.10（`e9e1a53c0`）** 静态源码，对照梳理传统 Animation Blueprint 与新一代 **UAF（Unreal Animation Framework）** 的核心执行架构，并逐项说明本引擎在 Rust 中的落地方式与边界差异。

---

## 1. 两条执行路径：传统 AnimBP vs UE6 UAF

- **传统 AnimBP 路径**：`USkeletalMeshComponent::TickPose` → `UAnimInstance::UpdateAnimation` → `FAnimInstanceProxy::UpdateAnimation_WithRoot` → `RefreshBoneTransforms` → `ParallelEvaluateAnimation`。数据与节点状态耦合在 `UAnimInstance` 代理中，调度粒度停留在整个骨骼网格组件。
- **UE6 UAF 路径**：从模块事件图（`AnimNextModuleInstance`）出发，将动画计算拆分为独立的**模块事件 Tick 函数**（分布在 `PrePhysics`、`DuringPhysics`、`EndPhysics`、`PostPhysics`），通过抽象骨架（`AbstractSkeleton`）和烘焙属性架构（`AttributeSchema`）解耦具体骨架，再驱动图实例的 `UpdateGraph` → `EvaluateGraph` → `EvaluationVM` 程序求值。

---

## 2. UE6 UAF 四大子系统与本引擎对照

### 2.1 模块事件与依赖编排

| UE6 源码位置（`Engine/Plugins/Experimental/UAF/UAF/Source/UAF/`） | UE6 机制 | 本引擎实现 |
| --- | --- | --- |
| `Public/Script/ScriptEventPhase.h`, `Internal/Module/ModuleTickFunction.h`, `Public/Module/TaskRunLocation.h`, `Public/Module/SystemDependency.h` | 按 `PreExecute`/`Execute`/`PostExecute` 分阶段组织模块事件；支持用户自定义事件与 `Before`/`After` 系统依赖边；主线程 `ExecuteBindings_GT` 与工作线程 `ExecuteBindings_WT` 分离 | [crates/engine-uaf/src/module/](../crates/engine-uaf/src/module/) 完整实现 `ScriptEventPhase`、`TickGroup`、`TaskRunLocation`、`SystemDependency`、`UafModule::compile`、`UafModuleInstance`、`ModuleVariableContainer` 与跨角色 `schedule_module_waves`；`engine-runtime` 在 `EvaluateAnimation` 与 `AnimationPostPhysics` 中分别驱动 `PrePhysics` 与 `EndPhysics`/`PostPhysics` |
| `Public/TraitCore/TraitEvent.h`, `Internal/Module/AnimNextModuleInstance.cpp` | `TraitEvent` 携带生命周期与输入/输出队列；工作线程通过主线程回调队列延迟执行非线程安全操作 | `TraitEvent`（`TraitEventLifetime`、`TraitEventPayload`）与 `ModuleActionEvent`（在 `AnimationPostPhysics` 中通过 `flush_main_thread_actions()` 统一交付） |

### 2.2 抽象骨架（`AbstractSkeleton`）与骨架解耦

| UE6 源码位置（`UAF/Source/UAF/`） | UE6 机制 | 本引擎实现 |
| --- | --- | --- |
| `Public/AbstractSkeleton/AbstractSkeletonLabelCollection.h`, `AbstractSkeletonSetCollection.h`, `AbstractSkeletonLabelBinding.h`, `AbstractSkeletonSetBinding.h` | 通过稳定 GUID 定义抽象骨骼标签与拓扑层级集合，资产与遮罩仅引用语义名称，运行时绑定到任意具体骨架 | [crates/engine-uaf/src/abstract_skeleton/collections.rs](../crates/engine-uaf/src/abstract_skeleton/collections.rs) 与 [bindings.rs](../crates/engine-uaf/src/abstract_skeleton/bindings.rs)：`LabelGuid`/`SetGuid`、23 项标准人形标签、`AbstractSkeletonLabelBinding::map_bones_from` 跨骨架映射、`TranslationRetargetMode` 完整 5 种模式 |
| `Public/Attributes/UAFAttributeSchema.h`, `Public/BlendMask/UAFAbstractBlendMask.h`, `Public/BlendProfile/UAFBlendProfile.h` | 针对各 LOD 烘焙 `AttributeSchema`；`AbstractBlendMask` 按集合层级继承权重写入 `WeightValueBundle`；`BlendProfile` 支持时间因子与权重因子 | [schema.rs](../crates/engine-uaf/src/abstract_skeleton/schema.rs) 与 [blend.rs](../crates/engine-uaf/src/abstract_skeleton/blend.rs)：`AttributeSchema::bake` 接入 `SkeletonBankBinding` 与 `JointPlan` LOD；`MaskSpec` 支持 `sets`/`labels`/`bones`；`BlendProfileType::{TimeFactor, WeightFactor}` |
| `Public/ValueRuntime/Transformers/BoneSpace.h`, `Public/ValueRuntime/ValueSpace.h` | `LocalSpace` 与 `MeshSpace` 旋转互转，消除层级遮罩混合时父骨旋转误差累积 | [space.rs](../crates/engine-uaf/src/abstract_skeleton/space.rs) + `MotionBank` 默认父链推导 + `EvaluationVm` 复用草稿缓冲实现零堆分配 `BlendRotationSpace::MeshSpace` 混合 |

### 2.3 Motion Matching（Pose Search）、`PoseHistory` 与 `InteractionAlign`

| UE6 源码位置（`UAFPoseSearch` & `PoseSearch`） | UE6 机制 | 本引擎实现 |
| --- | --- | --- |
| `PoseSearch/Source/Runtime/Private/PoseSearchDatabase.cpp` (`SearchPCAKDTree`, `SearchVPTree`, `SearchBruteForce`) | 按数据库构建 PCA KD-Tree 或 VP-Tree 加速最近邻检索；支持 `EPoseSearchInterruptMode`、`BlockTransition`、`ModifyCost`、`PoseSearchEvent` 标签检索、变量通道与 `WantedPlayRate` | [crates/engine-uaf/src/motion_bank/pose_search/](../crates/engine-uaf/src/motion_bank/pose_search/) 实现精确剪枝的 `PcaKdTreeIndex`、`VpTreeIndex` 与 `BruteForce`、`PoseSearchInterruptMode` 5 种模式、窗口注解、事件标签索引、`variable_float`/`variable_bool`/`bone_position` 通道与 `wanted_play_rate` |
| `UAFPoseSearch/.../UAFPoseHistoryNode.h`, `UAFPoseSearchInteractionAlignNode.h` | 动画图内可放置 `PoseHistory` 节点控制采样间隔、历史帧数与捕获曲线；`InteractionAlign` 将根运动平滑对齐至交互目标 | [history.rs](../crates/engine-uaf/src/history.rs) + `op: "pose_history"` 与 `op: "interaction_align"` 节点，支持动态容量、采样间隔与 `PoseValues` 浮点曲线历史插值 |

### 2.4 `StateTree`、`Chooser` 与 `ProxyTable`

| UE6 源码位置（`UAFStateTree` & `UAFChooser`） | UE6 机制 | 本引擎实现 |
| --- | --- | --- |
| `UAFStateTree/.../UAFStateTreeNode.{h,cpp}`, `UAFAnimationTask.h`, `UAFStateTreeSetVariableTask.h`, `UAFStateTreeTransitionPayloads.h`, `UAFConditions/*` | 层级状态树、`TrySelectChildrenInOrder`、`enter_conditions`、生命周期任务、`TimeInState`（含 `TimeIgnoringReentry`）、`TimeRemaining`/`InBranchWindow`/`IsLooping`/`StateAnimTaskIsValid` 条件、过渡混合载荷与惯性/冻结捕获 | [program/machine.rs](../crates/engine-uaf/src/program/machine.rs) + [condition.rs](../crates/engine-uaf/src/program/machine/condition.rs) + [branch.rs](../crates/engine-uaf/src/program/branch.rs) + [vm.rs](../crates/engine-uaf/src/program/vm.rs)：完整实现上述语义并在 VM 中原生支持 `Live`/`Freeze`/`Inertial`/`DeadBlend` 捕获与旧分支即时裁剪 |
| `UAFChooser/.../UAFChooserPlayerNodeBase.{h,cpp}`, `UAFProxyPlayerNode.h`, `UAFChooserOutputParameters.h` | `EUAFChooserEvaluationFrequency`（`Auto`/`OnCreate`/`OnUpdate`/`OnLoop`）、多列过滤/姿态代价/随机列、输出参数写回、层级继承 `UProxyTable` | [program/slot.rs](../crates/engine-uaf/src/program/slot.rs)：完整实现 `EvaluationFrequency`、`ChooserSelectionMode`、`ChooserFilterSpec`、`ChooserResultSpec`（含 `play_rate`/`mirrored`/`outputs`）、`ProxyTable` 继承链与 `op: "proxy_player"` |

---

## 3. 有意保留的架构差异

1. **编译产物形态**：UE6 依赖 Unreal Editor + RigVM 虚拟机编译蓝图脚本；本引擎使用静态校验的 JSON 图 + Rust `TraitRegistry`（`PoseTrait`、`AnimationTrait`、`AnimOp`、`StateTreeTask`），无解释器字节码开销且可全部离线单测。
2. **模拟步与显示降频**：本引擎针对大群 NPC 默认采用“每帧 Update + 错峰降频 Evaluate + 关节空间显示插值”，仅对需要精确物理/回放一致性的近景或主角启用固定步 `SimulationState`（对应 UE6 `MoverAnimNext` 的 `UAFMoverGraphStep` 路径）。
3. **骨骼物理交付**：UE6 在 `TG_EndPhysics` 同步阻塞等待当前步 Chaos 完成；本引擎常规模式允许后台 Rapier 与下一帧重叠以最大化吞吐，通过拆分的 `PhysicalPose`（提交前准备目标）与 `AnimationPostPhysics`（提交后混合已交付刚体结果并执行 `PostPhysics` 模块事件）达成相同职责分层。
