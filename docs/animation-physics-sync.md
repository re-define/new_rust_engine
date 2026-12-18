# 动画、同步查询和异步刚体怎样对齐

[引擎时钟](engine-time.md) · [角色移动](mover.md) · [旧训练场记录](traversal.md) · [平台实验](#实验平台从脚下移开) · [受击实验](#实验持续接触会不会重复触发受击) · [虚幻源码对照](#虚幻引擎如何处理同一个问题)

**判断角色能否翻过去，先看本步已知的空间。判断箱子撞人有多重，等真实的刚体求解结果。** 两个问题的输入在不同时间准备好。World 因而把查询维护和求解提交拆成了两条路径。

| 问题 | 可以据此作决定的时点 |
| --- | --- |
| 这一帧刚流进来的桥能踩吗 | 带静态查询形状的行已发布，格的 Mover 或物理域开启且碰撞资产已在 `SceneQuery` 登记，本帧就能踩到 |
| 平台这帧会从 X=1 移到 1.3，计划走三步 | 有已知目标的运动学平台按步取 1.1、1.2、1.3。扫掠立即返回 |
| 动态木箱正被另一只箱子撞开 | 查询只能使用最近交付的动态位姿。撞开多少、产生多少冲量要由求解器决定 |
| 手碰到栏杆时谁移动角色 | UAF 按匹配的片段提取并适配根轨迹，Mover 只接受通过碰撞检测的位移。姿态解算再修正手脚 |
| 动画能在落地这帧切换吗 | Mover 找到支撑后当帧就给出 `landed`。进入 `Land` 的第一张画面可能仍保留前一姿态的过渡权重 |

## 跟一帧走完两条反馈路径

在 [World 图](../crates/engine-runtime/src/runtime/graph.rs) 找系统，在 [physics.rs](../crates/engine-runtime/src/runtime/physics.rs) 看系统之间传什么。

```mermaid
flowchart TD
    R[PhysicsReceive 领取已完成批次] --> F[PhysicsFeedback 导入动态位姿与接触]
    R --> W[PhysicsWriteback 更新逻辑变换]
    F --> B[流送提交、固定逻辑、活动集合与 PhysicsBindings]
    W --> B
    B --> Q[SceneQuery 同步更新查询树]
    Q --> P[PreMovement 场景可主动查询]
    P --> M[NpcMover 执行固定步、可选的逐步动画图和碰撞]
    M --> C[CharacterQueries 发布角色胶囊]
    C --> A[Animation 与 EvaluateAnimation 更新显示图或插值模拟结果]
    A --> H[PhysicalPose 与 BoneQueries 写入骨骼目标]
    H --> S[PhysicsSimulation 提交本批]
    S --> D[异步 Rapier 求解]
    S --> E[挂点、迁移与渲染提取]
    D -.下一次领取.-> R
```

### 哪些输入属于本帧

`EngineClock` 每帧只决定一次经过多少游戏时间、要做哪些 60 Hz 固定步和最终显示插值权重。以普通帧 N 为例。

1. `PhysicsReceive` 收取上一次在途提交。若求解较慢，这个交接点会等。普通帧最多有一批在途。没有查询需要跨线程发请求。
2. `PhysicsFeedback` 将动态体最近一次完成的位姿写进查询树，也按角色归并接触。`PhysicsWriteback` 更新 World。这里的 `PostPhysics` 指领取之后，尚未提交本帧。
3. 流送和场景固定逻辑先运行。`PhysicsBindings` 提交这一帧已知的形状、目标、传送与删除。`QueryWorld::sync_inputs` 在游戏线程更新增量空间索引。角色作业只借用 `QueryView`，共享读取期间不会有其他作业修改查询树。
4. `NpcMover` 读取各自固定步的运动学目标。并行角色互相看见的是本批开始时的一致代理。`CharacterQueries` 才统一发布新胶囊，避免遍历顺序改变结果。`Animation` 阶段可以读到这些胶囊。
5. 翻越轨迹由 `MoverSyncState.mode_time` 驱动。显式动作有独立的片段游标。固定步图读取同一步的回执，常规显示图读取最近的移动输出。经骨盆、脊柱和四肢修正后，`PhysicalPose` 对自由骨骼混合模拟，`BoneQueries` 再同步骨骼代理。
6. `PhysicsSimulation` 把同一批编辑和 `StepPlan` 移入物理线程。一般模式继续处理挂点和提取。按 N 单步会在返回前收回刚刚提交的动态结果，已经运行过的角色与动画不会倒回重跑。

| 观察点 | 普通帧 N | 单步返回时 |
| --- | --- | --- |
| `query_frame` / `query_step` | N 和本帧计划末步 | 当前帧与当前末步 |
| `simulation_frame` / `simulation_step` | 最近完成的提交，通常是 N−1，首次可为空 | 本次单步提交及其末步 |
| `MoverComponent::last_step_id` | 实际运行的最近一步，休眠或等碰撞资产时可能停留 | 已激活且就绪的角色推进一步 |

`QueryStamp` 标记整棵树最后一次接受本帧输入的时间。树内不同类型的代理仍有各自的数据来源，尤其不能用它推断动态刚体已经解算到本步。图导出入口见[系统图](system-graphs.md)。

### 一帧里有多步，动画怎样保持一致

游戏逻辑发出本帧的移动意图。选择固定步动画的角色由 [运行时适配器](../crates/engine-runtime/src/runtime/movement/animation.rs) 在每个被 Mover 接纳的步号上调用一次场景的 `animation_step`。这里可以换动作、写图参数。上一个接触反馈批次已经完成的冲击结果会交给下一次图更新，等待期间遇到零步帧仍会保留。多个子步不会重复触发同一批的冲击。

假定角色正朝一堵墙走，图提出前进 3 厘米，碰撞只允许通过 1 厘米。

- 跟随模式先扫掠，用最终的位置、速度和支撑更新动画图，再执行求值。步态会收到实际减速。
- 根运动模式先更新图以获取位移，再由 Mover 与玩法速度混合、扫掠。随后求值姿态，把这 1 厘米和图的提议分开保存。位于碰撞前的更新节点可在下一步读到前一步的结果。腾空、翻越或显式动作接管时，这条路径退回跟随。
- 显示阶段只需要最近一对模拟结果。若同帧还补了两步，最早一步的通知依旧可以通过 `step_id` 找回。可在步与步之间用 `AgentView::checkpoint` 连同节点状态保存，再提供相同的查询世界、命令和冲击反馈复演。这个快照不回滚其他刚体、网络或 AI。详见[固定步回放测试](../crates/engine-runtime/src/runtime/movement/animation/tests.rs)。

### 为什么状态已切换，画面还没跟上

过渡第一帧的混合量可为零。动作图已经选择了新状态，显示仍从上一姿态起步。另一个因素是 `display_pose(alpha)` 插值。计算物理命中用逻辑脚点，手脚约束则把固定的世界支点转换到**当前显示根**局部空间。假设一帧相差 8 cm，误用逻辑根换算，手掌即使数学上达到目标，也会在画面上偏 8 cm。

### 为什么手臂和箱子看上去又慢了一点

物理提交携带自己的前后两个动态姿态和插值系数。手臂的物理结果与当前骨骼目标分属两次更新，直接混合两次世界平移会拉长上臂。现在对连接的骨骼保留当前父级给出的枢轴，只混合旋转。完全锁定的手脚会抑制相应链上的物理覆盖。箱子仍按自己的求解插值对显示。对同一个关节测长度时，必须拿同一次提交的父、子姿态比较。

## 一帧旧数据究竟差多少

当平台每秒移动 `v` 米，查询落后 `k` 个固定步，单纯平移误差约为 `v × k / 60` 米。速度 3 m/s 时，一步是 5 cm，两步是 10 cm，六步是 30 cm。这个数可以改变“有没有支撑”这样的离散判断。旋转平台还要算接触点到转轴的距离。

新路径为已知运动学目标建立逐步视图。动态体仍然有结果交付延迟。已经站稳后跟随某个平移或旋转基座，还需要保存相对基座的脚点并处理基座变换。当前实现只保存支撑实体并复查支撑，遇到明显移动或消失的翻越目标会取消动作。

## 实验，平台从脚下移开

![水平位置相同的一条射线，平台移开五厘米后落空](figures/platform-query.svg)

[独立探针](measurements/platform-query.rs) 把两套完全相同的 Mover 和动作图放到同一平台边缘。对照组保留上一批位置，实验组在移动前同步运动学目标。角色从脚底高 2 cm 处下落，脚底中心在平台左缘内侧 2 cm。平台沿 +X 以 3 m/s 移开，第一步就会露出 3 cm 的空隙。

| 每秒提交帧数 | 首次有步的帧号 | 首批步数 | 上一批位置 | 本步查询 |
| ---: | ---: | ---: | --- | --- |
| 120 | 3 | 1 | Land | Fall |
| 60 | 2 | 1 | Land | Fall |
| 30 | 2 | 2 | Land | Fall |
| 24 | 2 | 2 | Land | Fall |
| 10 | 2 | 6 | Land | Fall |
| 60，静止平台 | 2 | 1 | Land | Land |

每组推进 12 个物理步。五个移动组中，对照组各误报一次落地，本步查询组均为零次。静止组两边各落地一次。120 FPS 时，预热后的首帧积累半步，下一帧才推进。详见[全部 61 行数据](measurements/platform-query.csv)和[复跑命令](measurements/README.md#实验五平台移开后角色何时发现失去支撑)。

## 实验，持续接触会不会重复触发受击

[接触探针](measurements/contact-feedback.rs) 用球体持续压着运动学盒子。每组接收六个固定步。探针直接把接触冲量送给静止动画实例，用来单测动画图的边沿逻辑。完整运行时还会先检查[受击来向](../crates/engine-runtime/src/runtime/physics.rs)。静止负重缺少闭合速度，在场景中两种球都不会触发受击。

| 球质量 | FPS | 首步与后续步的接触强度 | 直接输入动画图时的受击次数 |
| ---: | ---: | ---: | ---: |
| 20 kg | 60 | 3.270 → 4.088 | 1 |
| 20 kg | 120 | 3.270 → 4.088 | 1 |
| 8 kg | 60 | 1.308 → 1.635 | 0 |
| 8 kg | 30 | 1.308 → 1.635 | 0 |

当前图阈值是 2.0。`ContactEvent.substep` 记录批内步号。`StepImpulses` 先在同一物理步内按所有者求和，再取这批的峰值。30 FPS 时，两次 1.635 各自都低于阈值。零步提交没有观察到接触变化，不会重新武装受击边沿。真正有求解步且末步没有接触时才视为松开。这个汇总为每批提供峰值与末步状态，批内多次独立碰撞仍可能合并为一次动画反馈。见[原始 CSV](measurements/contact-feedback.csv)。

## 虚幻引擎如何处理同一个问题

下面按本地虚幻开发树 `e9e1a53c0` 阅读，`Engine/Build/Build.version` 为 5.10.0，Changelist 0。行号供定位，未运行 UE 编辑器。Epic 的公开文档用于核对概念，对应版本以链接页面为准。以下路径用 `E` 表示 `Engine/Source/Runtime/Engine/Private`，`C` 表示 `Engine/Source/Runtime/Experimental/Chaos`，`X` 表示 `Engine/Plugins/Experimental`。

### 先看世界在哪个阶段交付数据

UE 让组件指定开始运行的 Tick 组，必要时再添加前置依赖，明确等哪个任务完成。常规同步物理路径可以让本帧较晚的任务读取本轮已同步结果。异步固定步模式还要检查交付的是哪个模拟时刻。参阅 [Epic 的 Tick 组与依赖说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/actor-ticking-in-unreal-engine)。

| UE 阶段 | 相关工作 | 和本引擎对应时要注意什么 |
| --- | --- | --- |
| `TG_PrePhysics` | 角色移动、骨骼目标等可以在启动物理前准备。此时刚体模拟反馈通常来自上一轮 | 接近我们收取结果后的移动和目标生成 |
| `TG_StartPhysics` | World 启动物理场景，将输入交给 Solver | 接近我们的 `PhysicsSimulation` 提交点 |
| `TG_DuringPhysics` | 可以执行无关任务。不能靠所在组判断物理是否完成 | 适合与求解重叠的工作，依赖新结果的逻辑要建立明确依赖 |
| `TG_EndPhysics` | 根据完成事件执行 `FinishPhysicsSim`，同步场景。需要物理混合的骨骼组件可在同组依赖 World 的结束任务 | 我们常规路径把领取放在下一帧开头，骨骼混合在提交之前 |
| `TG_PostPhysics` | 可读取经本次场景同步交付的状态，用于平台跟随等工作 | 我们同名的 `PostPhysics` 在提交之前。比较时请看读写依赖和步号 |

按下面三处追一次执行。

1. `E/LevelTick.cpp:1753–1781` 的 `UWorld::Tick` 排列各组。`E/PhysicsEngine/PhysLevel.cpp:217–293` 的结束任务在结果未就绪时，把 `FinishPhysicsSim` 接到完成事件之后，后续组受这条依赖约束。等待可以表现为任务依赖。
2. `Engine/Source/Runtime/PhysicsCore/Private/ChaosScene.cpp:365–390, 551–582` 的 `StartFrame` 收集求解器返回的事件。`EndFrame` 检查这些事件，更新外部空间加速结构，同步刚体，交付事件。`E/PhysicsEngine/Experimental/PhysScene_Chaos.cpp:2528–2757` 的 `OnSyncBodies` 再分派发生变化的代理。
3. 若一个渲染挂点还要依赖另一个组件的修正，仅仅处于同一组不足以指定谁先执行。看组件的 `AddPrerequisite` 或任务完成依赖。把所有工作整体搬到物理后，也会让本来需要在物理前交付的目标错过提交。

### 再看角色怎样跟着平台走

传统 `ACharacter` 是很好的对照。`E/Character.cpp:120–156` 把网格主 Tick 放在 `TG_PrePhysics`，并在条件满足时让它依赖移动组件。这样网格更新便能读到该轮移动状态。下列行号均在 `E/Components/CharacterMovementComponent.cpp`。

| 想追的现象 | 真实入口与分支 |
| --- | --- |
| 下落与着地 | `PhysFalling` 4906 起，检查命中和可着陆条件后可直接调用 `ProcessLanded`，如 5072。6392 起可通知 `CharacterOwner->Landed`。这条路径可由移动检测触发，无须先收到刚体碰撞回调 |
| 脚下平台由代码驱动 | `MaybeUpdateBasedMovement` 2486–2529 检查是否使用相对位置及基座是否参与物理模拟。非模拟基座路径可以依靠 Tick 依赖和 `UpdateBasedMovement` 处理 |
| 脚下基座或父级参与物理模拟 | 可启用 `bDeferUpdateBasedMovement` 和附加的 `TG_PostPhysics` Tick。`PostPhysicsTickComponent` 1833–1847 调用 `UpdateBasedMovement` 并保存基座位置。`p.BasedMovementMode` 为 2 时常规更新阶段也可处理。实际分支取决于配置 |
| 为什么旋转平台不能只加线速度 | `UpdateBasedMovement` 2541 起读取基座新旧位姿，处理旋转和位置差。离转轴越远，同一个转角带来的脚点位移越大 |
| 动画根运动要驱动移动 | `PerformMovement` 2936–2950 在满足根运动条件时会提前调用 `TickCharacterPose`。所以不能把普通网格的 Tick 顺序推广到所有动画输入 |

这条路线最值得借鉴的是**保留角色相对支撑物的位置，再在恰当的时点处理基座变化**。我们目前有支撑实体和分区就绪检查，常规 [WalkingMode](../crates/engine-mover/src/modes.rs) 主要计算角色自己的水平速度。角色站在平移或旋转平台上，还缺少等价的完整基座跟随流程。上面的落地实验专门测试刚接触边缘的情况，已经站稳后的跟随是另一个需要单测的问题。

### 骨骼可以在物理前给目标，物理后再定稿

沿传统 `USkeletalMeshComponent` 的一条带模拟骨骼的路径看。公开示例见 [Epic 物理驱动动画](https://dev.epicgames.com/documentation/en-us/unreal-engine/physics-driven-animation-in-unreal-engine)。

1. **提交前**，`E/Components/SkeletalMeshComponent.cpp:3340–3371` 的 `PostAnimEvaluation` 按需更新运动学骨骼与关节马达。允许延迟的目标还可在 `E/PhysicsEngine/Experimental/PhysScene_Chaos.cpp:2348–2386` 的 `OnStartFrame` 中处理。无需混合的路径可较早定稿。
2. **安排依赖**，`E/Components/SkeletalMeshComponent.cpp:452, 778–788` 把需要的组件结束 Tick 放进 `TG_EndPhysics` 并依赖 World 的物理结束 Tick。
3. **收取后**，`E/SkeletalMeshComponentPhysics.cpp:3420–3457` 中 `EndPhysicsTickComponent` 按注册、模拟和唤醒状态同步组件，满足条件时调用 `BlendInPhysicsInternal`。`E/PhysicsEngine/PhysAnim.cpp:422–470, 528–532` 选择并行或直接混合。并行路径把完成任务挂回 Tick，之后完成姿态定稿。

这样可以只为依赖物理的骨骼增加一次收尾工作。我们当前的 `PhysicalPose` 同时准备驱动并混入上次刚体姿态。如果将整个节点挪到求解之后，当前求解就会缺少本帧的骨骼目标。要采用这条设计，先拆开两项职责。

### 异步 Chaos 到底等哪一步

`TG_EndPhysics` 等到的是求解器**承诺交付的任务**。配置决定是否包含刚派发的所有步骤。

- `C/Private/Chaos/Framework/PhysicsSolverBase.cpp:586–661, 702–764` 的 `AdvanceAndDispatch_External` 决定步数与等待事件。常规同步路径会更新等待对象以覆盖新任务。异步模式 0 以先前待完成的任务为界，模式 1 可以等到只剩最新任务，模式 2 不阻塞且过载时可能丢步。可对照 `p.AsyncPhysicsBlockMode`。
- `C/Public/Chaos/Framework/PhysicsSolverBase.h:713–720, 769–781` 区分异步结果和启用插值的固定步。在该固定步分支，结果采样时刻为 `外部时间 + 累积余量 − AsyncDt × AsyncMultiplier`。这个开发树的 `p.AsyncInterpolationMultiplier` 初始值为 2，见上述 CPP 的 289 行。假设物理步长 1/60 秒、倍率 2，目标采样时间会回看约 33.33 ms。这个数按物理步长计算，无法据此断定所有 UE 游戏都晚两帧。
- `C/Public/Chaos/PhysicsSolverBaseImpl.h:47–83` 的 `PullPhysicsStateForEachDirtyProxy_External` 按结果时间拉取可用数据。连续量可插值，离散状态、被游戏线程覆盖的数据和删除对象要分别处理。这个采样时间也不能直接当作所有射线命中的时间戳。

**还要分清两种“异步”。** 普通 `LineTraceSingleByChannel` 和 Sweep 立即在允许的查询视图里取结果。`E/Collision/SceneQuery.cpp:436–456, 780–794` 区分游戏线程视图与特定固定回调中的物理视图。游戏侧的空间结构也可随对象更新，见 `ChaosScene.cpp:208–234`。

另一个接口 [`AsyncLineTraceByChannel`](https://dev.epicgames.com/documentation/unreal-engine/API/Runtime/Engine/UWorld/AsyncLineTraceByChannel?application_version=5.8) 将请求排队，`E/Collision/WorldCollisionAsync.cpp:609–630` 的 `QueryTraceData` 检查上一帧句柄及任务完成状态。我们的 Mover 属于即时查询一份已发布视图的情形。

接触通知又是另一条通道。UE 子步可能在一次交付里带回同一对物体的多次回调，见 [Epic 物理子步](https://dev.epicgames.com/documentation/en-us/unreal-engine/physics-sub-stepping-in-unreal-engine)。本引擎的 `impact` 只给求和后的强度，不能据此还原发生顺序。

### Mover 和 UAF 还有哪些接法

[UE 的 Mover](https://dev.epicgames.com/documentation/en-us/unreal-engine/mover-features-and-concepts-in-unreal-engine) 支持不同后端。以下是开发树中的实验插件，各自有启用和绑定条件。使用 UAF 或 Mover 不会自动启用以下所有路径。

| 在源码中跟什么 | 关键行为 |
| --- | --- |
| 动画模块事件何时运行 | `X/UAF/UAF/Source/UAF/Internal/Module/RigUnit_AnimNextModuleEvents.h:127–181` 提供物理前和物理后事件。相对同一个 `UAF` 目录的 `Private/Module/AnimNextModuleInstance.cpp:140–189` 建立事件 Tick、组别和前置依赖。模块可以安排不同工作在不同阶段执行 |
| 想在物理步内算移动 | `X/ChaosMover/Source/ChaosMover/Private/Backends/ChaosMoverAsyncCallback.cpp:77–120, 193–201` 在 `OnPreSimulate_Internal` 中用求解器的步时间调用 `SimulationTick`。移动计算与物理步联系得更紧，仍然要把结果交回游戏侧 |
| 游戏侧何时能读移动结果 | 同目录 `ChaosMoverSubsystem.cpp:86–103, 209–250` 把输入与定稿分别挂到 `TG_StartPhysics` 和 `TG_PostPhysics`，后者依赖 World 结束任务。`ChaosMoverBackend.cpp:1257–1307` 用结果时刻选择插值输出，再用受控粒子的实际变换和速度修正位置等字段 |
| 部分动画确实要每步运行怎么办 | `X/MoverAnimNext/Source/MoverAnimNext/Private/UAFMoverGraphStep.cpp:61–75, 103–162` 的 `RunGraphStepOnce` 以图 ID 和 `ServerFrame` 检查已算结果，向绑定事件提供步长和起始状态，有姿态输出时随步结果一起传递 |
| 显示端怎样避免一次更新混读两个版本 | 同目录 `UAFMoverOutputCache.cpp:70–107` 每次执行开始清缓存，按需读取移动输出。`UAFMoverInterpolatedPoseNode.cpp:30–64` 从该缓存取得有效姿态供显示节点使用 |

本引擎同样把模拟结果与显示插值分开。[UAF 逐步执行](../crates/engine-uaf/src/program/simulation.rs) 按角色、图代次和模拟步号管理节点状态，运行在游戏侧的 Mover 任务中。Rapier 继续在物理线程解算刚体。默认人群仍由显示作业更新动作图，可以按重要性降低姿态求值频率。详见[UE 动画调用链](unreal-animation.md)与 [Chaos 数据传递](unreal-physics.md)。

## 怎样判断延迟来自哪里

### 在 Afterlight 找到交接点

```powershell
cargo build --release --locked -p citadel-studio
.\target\release\citadel-studio.exe --scene afterlight --npcs 1 --system-graphs target/ecs-notes/sync --graph-frame 12
```

### 用同一个实体逐项对照

- 查 `world.json` 的 `metadata.time`，确认本帧查询时间和最近完成的动态求解时间。再查 `PhysicsReceive` 是否在等求解。
- 假如静态桥不生效，查[活动范围](streaming.md#p2四个模拟域)、碰撞资产版本、`pending_cells` 和支撑实体代次。脚下和支撑所在的已编排格均要通过检查。原始与合并 Mesh 的视觉变化不应增删碰撞。
- 假如脚点正确却播放错误动作，跟踪探测结果、`clip_id`、相位、动作图状态和过渡权重。检查 `ContactReport` 时只在权重达到 1 的时间窗衡量锁定误差。
- 假如显示手臂被拉长，先匹配同一物理步的肩和肘，再检查连接骨骼的旋转混合。不要把下一次肩部目标同上一批肘部结果相减。
- 假如接触次数随 FPS 改变，复跑[两个独立实验](measurements/README.md)，同时检查本次交付步数及末步接触是否存在。

[时钟与角色测试](../apps/citadel-studio/src/capture/tests.rs)覆盖异步模拟回执、同步物理查询、离线录制、暂停和单步。[邮差测试](../apps/citadel-studio/src/capture/tests/dispatch.rs)从完整的 FK 姿态读取脚踝落点。在 [Afterlight](afterlight.md) 使用 `--npcs 1 --camera scenes/afterlight/cameras/courier.json` 跟拍。
