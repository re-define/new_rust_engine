# 虚幻动画源码导读，跟一次跑步和抬手

[基础概念](animation-basics.md) · [虚幻物理](unreal-physics.md) · [本项目的运行时](animation-runtime.md) · [UAF 节点对照](uaf.md#对照-ue-510-源码)

源码基准为本地 UnrealEngine 提交 `e9e1a53c0`，`Engine/Build/Build.version` 标记 5.10.0、Changelist 0。Epic 链接用于查阅 5.9 文档中的概念和编辑器操作。下面的路径、函数和行号来自本地开发树，其他分支优先按函数名检索。本文是静态源码导读，实验步骤供调试时复现。

## 先辨认两条执行路径

传统 Animation Blueprint 路径从骨骼网格组件进入 `UAnimInstance` 和代理，再由动画节点更新、求值。UAF 路径从模块事件和图实例进入 Trait 遍历，生成求值程序。读普通角色时先查组件上的动画实例类。看到 Anim Blueprint 并不能推断任务经过 UAF。当前源码里的 `Engine/Plugins/Experimental/UAF/UAF/UAF.uplugin` 标记实验性，默认关闭。参阅 [Epic 的动画蓝图说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/animation-blueprints-in-unreal-engine)及 [5.9 发布说明中的 UAF](https://dev.epicgames.com/documentation/en-us/unreal-engine/unreal-engine-5-9-release-notes)。

以下 `E` 代表 `Engine/Source/Runtime/Engine/Private`，`A` 代表 `Engine/Plugins/Experimental/UAF/UAFAnimGraph/Source/UAFAnimGraph/Private`。例如 `E/Animation/AnimInstance.cpp` 可以直接在本机找到。

```powershell
$ue = 'D:\resource\code\UnrealEngine'
$e = "$ue\Engine\Source\Runtime\Engine\Private"
$a = "$ue\Engine\Plugins\Experimental\UAF\UAFAnimGraph\Source\UAFAnimGraph\Private"
rg -n '::(TickAnimation|TickPose|RefreshBoneTransforms|PostAnimEvaluation)\(' "$e\Components\SkeletalMeshComponent.cpp"
rg -n 'UpdateGraph\(|EvaluateGraph\(' "$a\Graph\RigUnit_AnimNextRunAnimationGraph_v2.cpp"
```

## 第一遍，沿传统角色的调用链走

以角色从静止开始跑步、随后上身播放挥手动作为例。先用速度选择下身动作，再看挥手片段如何参与混合。把“更新播放状态”“取样姿态”“发布给组件”分别设断点。

| 阅读位置 | 观察对象 | 这一步能回答什么 |
| --- | --- | --- |
| `E/Components/SkinnedMeshComponent.cpp`，`TickComponent` 1991，重点 2018～2039 | `ShouldTickPose`、`ShouldUpdateTransform`、`TickPose` 和 `RefreshBoneTransforms` | 本帧要推进动画吗？要重新计算骨骼变换吗？两者有独立条件 |
| `E/Components/SkeletalMeshComponent.cpp`，`TickPose` 1938，`TickAnimation` 1696 | 更新频率、全局播放倍率、Linked 实例、主实例和后处理实例 | 到达主动画实例的时间增量是多少？是否只处理部分实例或跳过更新？ |
| `E/Animation/AnimInstance.cpp`，`UpdateAnimation` 743 | 常规路径依次准备代理，更新 Montage、同步组和评估信息，执行原生及蓝图更新，再决定是否立即处理 | 跑步参数和挥手片段时间何时改变？注意特殊模式可提前返回 |
| `E/Animation/AnimInstanceProxy.cpp`，`UpdateAnimation` 1233，`UpdateAnimation_WithRoot` 1272，`UpdateAnimationNode_WithRoot` 134 | 线程安全更新、根节点 `Update_AnyThread`、资产播放器同步 | 哪些子节点相关，权重、状态和同步时间如何传递？ |
| `E/Components/SkeletalMeshComponent.cpp`，`RefreshBoneTransforms` 2873 | 更新频率优化、骨骼及曲线缓存有效性、是否求值、是否插值、是否并行 | 为什么状态变了，整套骨骼却没有在这一帧重算？ |
| 同文件 `PerformAnimationProcessing` 2547，`EvaluateAnimation` 2463 | 补做尚未完成的更新，求值主实例与后处理，再填充组件空间变换 | 从局部姿态到组件空间在哪一步发生？ |
| `E/Animation/AnimInstance.cpp`，`ParallelEvaluateAnimation` 1157 和 `E/Animation/AnimInstanceProxy.cpp`，`EvaluateAnimationNode_WithRoot` 1518 | `FPoseContext`、根节点 `Evaluate_AnyThread`、姿态、曲线和属性 | 哪些输出属于动画图？材质曲线是否与骨骼同一时间产生？ |
| `E/Components/SkeletalMeshComponent.cpp`，`PostAnimEvaluation` 3192 | 后更新、插值、向运动学体传递骨骼、决定是否等物理混合 | 当前姿态能立刻作为最终显示结果吗？ |

**如何理解这些对象**。组件拥有场景里的骨骼网格和最终变换。动画实例保存角色的运行状态和事件。代理为动画图提供数据和缓冲，执行路径会根据上下文切换。在 `UAnimInstance::PostUpdateAnimation` 935 一带可看到翻转代理写索引、后更新、提取根运动并合并排队的根运动。动画通知另有 `DispatchQueuedAnimEvents` 1028 和 `TriggerAnimNotifies` 1990。不要在采样一段姿态时立刻把同一个通知当作游戏事件执行多次。

### 为什么看见 AnyThread 仍可能在游戏线程执行

`UAnimInstance::NeedsImmediateUpdate` 1101 会检查是否当前就需要有效的全图根运动、是否允许并行、调试状态、并行开关和零时间增量等条件。`RefreshBoneTransforms` 还有一套求值与插值条件。更新和求值的并行资格要分开检查。Epic 的[动画优化说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/animation-optimization-in-unreal-engine)介绍了如何把适合的逻辑移到线程安全更新路径。

1. `DispatchParallelEvaluationTasks` 3072 交换上下文缓冲，创建求值任务，再创建依赖它的完成任务，并把完成事件接到 Tick 完成条件上。
2. `ParallelAnimationEvaluation` 4891 使用本轮求值上下文。组件可以在另一处继续处理没有依赖该结果的工作。
3. `CompleteParallelAnimationEvaluation` 4984 释放任务引用，检查动画实例、网格以及缓冲条件是否仍然匹配，再交换结果、做后处理并清上下文。若调试中突然换网格，尤其要看这道检查。
4. `HandleExistingParallelEvaluationTask` 4999 是观察等待的入口。即便工作在线程池运行，游戏线程过早读取结果也可能把并行收益抵消。

### 动手读一次跑步挥手

假设角色一直在跑。收到打招呼指令后，上身抬手，脚步仍按原节奏下落。先想象把同一份跑步姿态复制两份。一份保留完整步态，另一份送进插槽，让 Montage 在此叠加或替换动作。最后对照每根骨骼的权重表，在两份姿态之间选择。这个例子是阅读传统动画蓝图的入门练习。

```mermaid
flowchart LR
    A[跑步状态机] --> B[缓存跑步姿态]
    B -->|基础姿态| D[Layered Blend per Bone]
    B --> C[Slot 上身插槽]
    M[挥手 Montage] --> C
    C -->|混合层| D
    D --> E[输出姿态]
```

先在动画蓝图和 Montage 里对照插槽名，参阅 [Epic 的动画插槽说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/animation-slots-in-unreal-engine)。在这个示例中，把混合层的分支根放在合适的脊柱骨上，脚和骨盆保留基础层。插槽名只决定把播放接到哪里。上身范围来自后面的逐骨混合。若手抬起时腿停住，先看插槽输出是否直接覆盖了整条基础路径。

本地 `Engine/Source/Runtime/AnimGraphRuntime/Private/AnimNodes` 下有两份关键文件。

1. `AnimNode_Slot.cpp` 第 50～86 行。记录 `SlotName`、`SlotNodeWeight` 和 `SourceWeight`。检查 `bAlwaysUpdateSourcePose`，即使当前不显示源姿态，也可能需要继续推进它的时钟，以便挥手结束后接上正确的步态。
2. 同文件第 98～120 行。插槽权重极小时直接求源姿态。存在插槽贡献时，检查是否还要求源姿态，再进入 `SlotEvaluatePose`。这里能看到“本帧更新了该分支”和“本帧采样了该分支”的区别。
3. `AnimNode_LayeredBoneBlend.cpp` 第 153～232 行跟踪子图权重、`CurrentBoneBlendWeights` 和根运动权重。第 247～331 行查看基础姿态、有效子姿态、旋转空间标记与 `BlendPosesPerBoneFilter`。分别选择脚踝、肩、手腕三个骨骼索引，观察它们实际选中的源和权重。

练习时可先取一根手臂骨，基础层和挥手层的局部角度分别为 10° 和 70°。假设插槽已完全输出挥手、两侧绕同一轴、采用局部空间短弧混合且该骨最终权重为 0.5，预期约 40°。脚踝权重为零，仍取跑步姿态。如果局部结果正确但世界手腕点错了，沿胸、肩、肘往下核对父级旋转。开启网格空间旋转混合后要在对应空间比较。

对应 Rust 时可以先看[一次共享子图的测试](../crates/engine-uaf/src/program/tests.rs)。同一走跑姿态一边直接使用，一边叠加上身动作，最后按 0.4 混合。断言只有一次采样和一次缓存命中。测试覆盖姿态复用，Montage 的插槽、组和通知仍是 UE 侧需单独研究的机制。

## 第二遍，用 UAF 跟踪两段动作的混合

假设有两个 Sequence Player，A 站立、B 跑步，根为 Blend Two Way。先把 B 的权重设成 0，再调到 0.4，最后调到 1。以下是读源码时可以验证的预期，具体分支受节点设置和相关性阈值影响。

| 顺序 | 本地路径与符号 | 观察方法 |
| --- | --- | --- |
| 1 | `Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Private/Module/AnimNextModuleInstance.cpp`，`Initialize` 90、`QueueInputTraitEvent` 401 | 找模块的事件和 Tick 依赖，再找到当前图实例。区分共享定义和本次播放的数据 |
| 2 | `A/Graph/RigUnit_AnimNextRunAnimationGraph_v2.cpp` 156～160 | 在同一运行入口观察先 `UpdateGraph`、再 `EvaluateGraph`，记下参考姿态和目标 LOD |
| 3 | `A/TraitInterfaces/IUpdate.cpp`，`UpdateGraph` 504 | 观察输入输出事件、首次相关的 `OnBecomeRelevant`、进入时 `PreUpdate`、安排子节点以及返回时 `PostUpdate` |
| 4 | `A/Traits/BlendTwoWay.cpp`，`PreUpdate` 45、`QueueChildrenForTraversal` 109 | 记下两个子节点的有效权重和是否进入更新。把更新访问与最终采样任务数分开记 |
| 5 | `A/Traits/SequencePlayer.cpp`，`OnBecomeRelevant` 168、`PreUpdate` 187、`PreEvaluate` 43 | 跟踪实例的播放时间。求值阶段创建带序列、采样时刻、插值和循环参数的关键帧任务 |
| 6 | `A/Traits/BlendTwoWay.cpp`，`PostEvaluate` 25 | 当两个输入都参与时，在子任务之后追加混合任务。只剩有效单分支时检查是否省掉混合 |
| 7 | `A/TraitInterfaces/IEvaluate.cpp` 113、238 和 `A/EvaluationVM/EvaluationProgram.cpp` 20 | 遍历生成程序，按序执行任务，从关键帧栈取结果。追踪没有有效输出时参考姿态如何补位 |

可以把中间权重的计算手写成 `采样 A → 采样 B → 取两份关键帧混合 → 留下一份结果`。栈深依次为 1、2、1。这是简化的姿态栈示例，UE 还要携带曲线、属性和参考姿态等数据。程序里许多任务按顺序执行，节点数量并不等于工作线程数量。

## 第三遍，比较 Motion Matching 的两种接入方式

读 [Epic Motion Matching](https://dev.epicgames.com/documentation/en-us/unreal-engine/motion-matching-in-unreal-engine) 时先分清三个对象。Schema 决定用哪些通道描述动作，数据库保存候选资产与检索数据，姿态历史及轨迹提供当前查询的输入。要调试一次意外切换，应把当前续播结果、候选代价和最终切换决定放在同一时刻比较。

- 传统节点位于 `Engine/Plugins/Animation/PoseSearch/Source/Runtime/Private/AnimNode_MotionMatching.cpp`。从 `UpdateAssetPlayer` 73 追到混合栈的 `BlendTo` 282 和 `Evaluate_AnyThread` 307。先观察何时换片段，再看姿态如何产生。
- UAF 入口在 `Engine/Plugins/Experimental/UAF/UAFPoseSearch/Source/UAFPoseSearch/Private/MotionMatchingTrait.cpp`。`PreUpdate` 76 建立搜索上下文，约 245 行调用 `UPoseSearchLibrary::MotionMatch`，后续根据被选中的时间、资源和播放速率调整活动图。
- 回到 PoseSearch 的 `PoseSearchLibrary.cpp` 837～883。中断策略和能否续播决定是否为旧姿态评分，再在候选数据库中搜索并取结果。`PoseSearchDatabase.cpp` 的 `SearchContinuingPose` 1857、`SearchPCAKDTree` 2093、`SearchVPTree` 2463、`SearchBruteForce` 2590 是比较入口。数据库配置决定搜索路径。
- 调试时固定一段输入，分别记录预期轨迹、当前脚相位、续播代价、新候选代价、选择时刻和混合时间。若检索本身稳定但画面脚滑，下一步查根位移与实际 Mover 速度。参阅 [Motion Matching 调试工具](https://dev.epicgames.com/documentation/en-us/unreal-engine/motion-matching-debugging-in-unreal-engine)。

想知道动画事件可以放在物理前还是物理后、哪些动画逻辑能跟着移动步执行，可继续看 [UAF 模块事件、ChaosMover 和 MoverAnimNext 的源码对照](animation-physics-sync.md#mover-和-uaf-还有哪些接法)。

## 带回 Rust 引擎的三个实验

1. **观察分支成本**。给 [VM](../crates/engine-uaf/src/program/vm.rs) 的双分支图输入 0、0.4、1 三组权重，比较活动掩码、采样次数、任务数和栈深。再让两路引用同一子图，观察共享缓存。
2. **观察相机与动画频率**。保持角色行为不变，逐步拉远摄像机，比较控制器、姿态求值、FK 和矩阵发布成本。UE 的[动画预算分配器](https://dev.epicgames.com/documentation/en-us/unreal-engine/animation-budget-allocator-in-unreal-engine)按重要性协调预算。本引擎目前以屏幕尺寸和关键事件为主，可先增加分项成本，再试总预算控制。
3. **观察物理交接**。让前臂带动态刚体，比较动画目标、模拟输出和最终显示矩阵。UE 的物理混合可能推迟最终定稿。本引擎主要消费前一轮结果，随后才提交新目标。下一篇跟踪[Chaos 与骨骼物理](unreal-physics.md)。

Rust 的[姿态运行时](uaf.md)已有可注册的姿态处理、实例状态、分支权重、同步组、标记、通知、姿态历史和批量作业。对照 UE 时注意边界。这里的 Trait 作用在已绑定的节点上，分层拓扑在加载时确定。UE 的通用接口查询、曲线属性栈、编辑器编译和动态 Pose Search 混合栈仍需另外实现。
