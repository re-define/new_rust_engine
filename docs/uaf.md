# UAF 动画运行时

学习骨架、混合与蒙皮可从[动画基础](animation-basics.md)开始。随后对照[本项目的角色作业](animation-runtime.md)和[虚幻中的 AnimBP、UAF 与 Pose Search](unreal-animation.md)。

本文说明 `engine-uaf` 的动画图如何从资源变成骨骼矩阵，以及如何添加、验证和定位动画节点。当前版本在 Rust 里实现了 UAF 运行时的一部分，包括共享图、实例状态、按分支生成任务、姿态栈、局部空间分层混合和批量求值。现有资产沿用 Kimodo 动作库格式。UE 的编辑器、RigVM 字节码和 `.uasset` 不在本次兼容范围内。

从移动和物理追到动画时，先看[角色与刚体排查](operations.md#角色与刚体)。姿态频率、工作量统计和 GPU 蒙皮的关系见[运行时手册](modules/engine-uaf.md#谁来推进一张图)和[千人实测](engineering-review.md#游戏线程与后台物理)。

## 从哪读起

| 目标 | 入口 |
| --- | --- |
| 调整走跑分界、起跳、落地和受击 | [状态规则与 GraphPlayer](../crates/engine-uaf/src/graph.rs) |
| 修改姿态处理顺序或增加混合分支 | [默认求值图](../crates/engine-uaf/src/graph.rs) 和 [图编译](../crates/engine-uaf/src/program/compiler.rs)、[任务生成及执行](../crates/engine-uaf/src/program/vm.rs) |
| 换动作库、设置骨骼映射和分层权重 | [MotionBank 和 SkeletonBankBinding](../crates/engine-uaf/src/motion_bank.rs) |
| 修改 KD 树遍历、候选过滤或续播代价 | [动作检索](../crates/engine-uaf/src/motion_bank/search.rs) · [评分与后备规则](modules/engine-uaf.md#检索候选和续播) |
| 调整动作切换与约束 | [匹配和惯性化](../crates/engine-uaf/src/traits/matching.rs)、[脚部约束和上身叠加](../crates/engine-uaf/src/traits/modifiers.rs) |
| 调整采样频率或定位蒙皮抖动 | [批量求值、插值和骨骼矩阵](../crates/engine-uaf/src/traits/presentation.rs) |
| 检查控制器、碰撞、姿态、快照的先后关系 | [EngineRuntime](../crates/engine-runtime/src/runtime.rs)、[Mover](mover.md) 和 [运动向量](rendering.md) |
| 验证自定义求值图 | [图测试](../crates/engine-uaf/src/program/tests.rs) 和 [Studio 基准](../apps/citadel-studio/src/benchmark.rs) |

## 对照 UE 5.10 源码

本次审查使用本地 UE 源码树，`Engine/Build/Build.version` 为 5.10.0，Changelist 为 0。以下相对路径从 `Engine/Plugins/Experimental/UAF/` 起算。表中的 `AG` 表示 `UAFAnimGraph/Source/UAFAnimGraph/Private/`。行号对应审查时的工作副本，其他分支可按函数名定位。

| 源码位置 | 在 UE 中观察到的职责 | Rust 里的对应设计和差异 |
| --- | --- | --- |
| `UAF/Source/UAF/Private/Module/AnimNextModuleInstance.cpp`，`Initialize`、`QueueInputTraitEvent` | 按脚本事件建立 Tick 依赖，模块持有输入与输出事件 | 引擎每帧按固定顺序收集 Mover 和已完成的物理反馈。尚无通用模块事件依赖图 |
| `AG/Factory/AnimNextSimpleAnimGraphBuilder.cpp` 第 102–187 行，`AG/TraitCore/TraitWriter.cpp` | 先构造模板、注册节点句柄，再写节点数据和链接 | 读取 JSON 后一次性绑定名称、输入索引和片段范围。执行过程中不按字符串寻找节点 |
| `AG/Graph/AnimNextGraphInstance.cpp`，`AllocateGraphInternal`、`Release` | 共享图定义与实例变量有各自的生命周期 | `MotionBank` 共享图，`UafInstance` 持有独立状态。重新绑定图会重新建立片段时钟 |
| `AG/Graph/RigUnit_AnimNextRunAnimationGraph_v2.cpp` 第 156–160 行 | 先调用 `UpdateGraph` 再调用 `EvaluateGraph` | 每个活动角色先更新状态和事件，再由频率策略决定是否生成姿态任务 |
| `AG/TraitInterfaces/IUpdate.cpp`，`UpdateGraph` 第 504 行起 | 激活、前置更新、子节点排队、后置更新及事件清理 | `Update` 自根向叶累积权重，先分发激活和前置更新，子节点结束后回到父节点做后置更新。按相邻两次 Update 判断离开或进入 |
| `AG/TraitInterfaces/IEvaluate.cpp`，`EvaluateGraph` 第 113、238 行起 | 遍历层级，在子节点前后生成任务，再交给 VM 处理姿态、曲线和属性 | `EvaluationVm::lower` 用显式工作栈生成后序任务。姿态包携带曲线与类型化属性，根运动由固定步独立裁决 |
| `AG/Traits/SequencePlayer.cpp`，`OnBecomeRelevant`、`PreUpdate`、`PreEvaluate` | 播放时间由实例保存，采样任务引用选定时间 | 独立序列有自己的时钟。同步组由一个领导节点推进，共享标记区间内的相位，只有领导节点派发时间线通知 |
| `AG/Traits/BlendTwoWay.cpp` 和 `AG/Traits/BlendLayer.cpp` | 根据权重决定子节点是否需要参与，按需生成双姿态或按骨骼混合任务 | `blend` 和 `blend_stack` 支持全身、上身、具名骨骼权重，采用局部旋转。没有网格空间旋转混合 |
| `AG/EvaluationVM/EvaluationProgram.cpp` 第 20 行起，`AG/EvaluationVM/EvaluationVM.cpp` | 任务顺序执行，VM 用类型化栈传递结果 | Rust 使用枚举任务、当前姿态、临时姿态栈和共享节点缓存，逐工作线程复用 |
| `UAFPoseSearch/Source/UAFPoseSearch/Private/MotionMatchingTrait.cpp`，`PreUpdate` | 动作匹配通过混合栈、姿态历史与时间线接口协作 | 运行时以统一的通道布局生成数据库和实时查询，支持轨迹、双脚历史、骨骼朝向和相位。保留原有 PCA 索引与 Hermite 惯性化。固定层和动作实例可共存。动态栈的每个动作来自预编译子图 |

本轮补充对照本地 `ue6-main` 的 `8c550612d0b4`。UAFAnimGraph 与 UAFAnimNode 是两条入口。前者的 Trait 接口链与子节点排队对应这里的 `TraitView` 和 `queue_children`。后者的 `UAFAnimOp.h` 把输入数、输出数、值、通知和同步分别声明。`PoseValueBundle.h` 容纳多组类型化数据。项目的 VM 采用固定数量的姿态输入和一个多通道输出包。时钟同步和通知放在 Update，以便降频帧仍能交付事件。该调度顺序与 UE 的完整求值器有区别。

运行时分开处理移动所需的轻量轨迹和完整骨骼姿态。选中翻越后可以跳过走跑姿态、普通脚部 IK 和上身覆盖。动作匹配时钟继续推进，保证退出时有可衔接的步态。碰撞前需要的根运动在固定步内读取，完整姿态在确认移动结果后求值。

## 在双 ECS 中的位置

世界的调度图决定什么时候准备、求值和提交角色姿态。每个角色内部的状态图及姿态图决定求哪一个动作和如何混合。两层可以分别替换和验证。

- [角色装配](../crates/engine-runtime/src/simulation.rs)把 `NpcAgent` 拆成 `MoverComponent`、`AgentController`、`UafInstance` 和活动状态。角色随分区卸载时按实体代次移除，休眠时仍可保留已有姿态。
- [移动作业](../crates/engine-runtime/src/runtime/movement.rs) 借用同步查询和当前骨架的只读动画图，先处理根运动和碰撞。[动画作业](../crates/engine-runtime/src/runtime/animation.rs) 接收同一个动作标识和相位。角色作业结束才统一写回 ECS。
- `PhysicalPose` 合并骨骼物理，`BoneSockets` 更新挂点。`ExtractSnapshot` 按实体记录本帧和上次显示的蒙皮范围。`SkinComponent::pose_source` 允许多件网格共用角色姿态。渲染 ECS 接收矩阵和切片，无需持有控制器或求值图。参见[World 图和渲染图](system-graphs.md)。

## 一帧如何执行

```mermaid
flowchart TD
    A[本帧空间查询和最近的动态反馈] --> B[场景意图、障碍测量、根运动与 Mover]
    B --> C[确定胶囊位置和朝向]
    C --> D[只读上下文与本帧任务]
    D --> E[Update 选择状态和分支，推进播放、惯性化和通知]
    E --> F{需要新姿态}
    F -->|是| G[Evaluate 读取本次更新的采样位置]
    G --> H[按权重遍历图并生成任务]
    H --> I[执行任务并更新当前姿态]
    F -->|否| J[保留已有采样姿态]
    I --> K[关节空间插值]
    J --> K
    K --> L[前向运动学与求值阶段的历史]
    L --> M[全身 IK、物理覆盖与选定阶段的历史]
    M --> N[当前与上次显示的骨骼矩阵进入渲染快照]
```

1. `AgentBehavior` 提交移动意图和可选动作请求。Mover 通过 `TraversalMotion` 向只读动画图选择片段，逐步取适配后的根位移并处理碰撞。物理线程独立计算刚体。
2. `PhysicsAnimFeedback` 包含接地、速度、跳跃、着地、滑铲、冲刺、翻越目标、根运动、地面高度差以及上次完成的冲击反馈。动画工作线程只读 `UafEvalContext`，不访问可变世界或实时物理场景。
3. 在覆盖角色的矩阵前，将上次实际显示的矩阵复制到帧缓冲。按角色准备 `PoseJob`。多种骨架并存时先按骨架分组。工作线程操作互不重叠的 `UafInstance`，复用任务数组、暂存姿态、共享子图缓存、插值姿态和全局矩阵。
4. [Update](../crates/engine-uaf/src/program/update.rs) 先确定状态和分支贡献，再更新每个活跃节点。激活的动作匹配分支可以检索，隐藏时只维持走跑时钟。脚锁、片段相位、通知、惯性化计时和 `last_root_motion` 都在这里更新。角色没有作业时冻结。
5. `PoseCadence` 决定本帧是否进入 [Evaluate](../crates/engine-uaf/src/program/vm.rs)。进入时才交换前后两次采样姿态。VM 只读已选好的片段帧、权重和 Trait 状态，生成 `current_pose`。相邻两次实际采样的间隔用于速度估计，不能再给播放时钟累加一次。
6. 每个作业都执行显示插值、FK、[全身 IK](../crates/engine-uaf/src/full_body_ik.rs) 和蒙皮。按图指定的阶段采集关节历史。[动画作业](../crates/engine-runtime/src/runtime/animation.rs) 按实体顺序归并通知，物理姿态合并后发布挂点和骨骼矩阵。

### 频率与生命周期

默认策略见 `runtime.rs` 的 `pose_interval`。按投影高度估计值选择档位。处于空中、已选中、有扭曲目标或满足运行时其他关键条件的角色优先逐帧更新。受击权重仍大于零、处于落地缓冲或本帧发生状态变化时，工作线程也会要求立即采样。

| 估计投影高度 | 常规姿态求值 | 显示 |
| --- | --- | --- |
| 大于 48 像素 | 每帧 | 当前姿态 |
| 大于 20 且不超过 48 像素 | 目标 30 Hz | 使用相邻两次求值姿态插值 |
| 不超过 20 像素 | 目标 15 Hz | 同上，首次截止时间按实体索引错开 |

`PoseCadence` 在重置时直接使用新姿态。首次截止时间用角色编号映射到整个采样周期，避免同帧出现的角色都挤在周期后半段。例如显示 60 Hz、求值 30 Hz 时，约一半角色在下个显示帧求值，其余在再下个显示帧求值。后续保留小数余量，跳帧时累计实际经过时间，不补跑多轮姿态任务。卡顿跨过一整个采样周期时，直接显示新姿态，重新分配截止时间。受击、落地、状态变化、单次播放到尾和唤醒都可以提前刷新。

`actor.display_age_s()` 估算显示插值相对角色动画时钟的滞后，包含距上次求值的时间和上一段尚未插完的时间。它不包含休眠、Mover 插值或 GPU 排队。用 Studio 的 `UAF cadence` 同时看每帧求值数的最小值、P95、最大值和显示滞后。错峰降低的是集中求值的峰值，降频本身仍会引入延迟。

切换状态时冻结上一份求值姿态用于过渡。运动向量使用上一份实际显示的骨骼矩阵，这两份历史在插值期间可能不同。瞬移会让渲染侧丢弃旧变换。单纯切换动画图状态会保留可用的上一帧蒙皮数据。

### 骨架 LOD 和蒙皮索引

骨骼数量和动作更新频率独立。一个例子是角色穿上新外套后，布料多用了两根骨骼，动作的采样时间不需要改变。UE6 的 `LODPose.h` 维护 LOD 到网格、骨架和父关节的映射。这里保留原网格编号，缩小显示插值、FK、接触约束和蒙皮计算的范围。VM 仍以完整的动作通道执行图和自定义节点。

1. [运行时收集](../crates/engine-runtime/src/runtime/animation/demand.rs)合并共享同一骨架的角色和各个 `SkinComponent::pose_source` 部件。普通网格和 CLOD 都从源网格的非零权重收集关节。挂在部件上的道具追溯到真正的姿态来源。权重缓存跟随资产修订失效。可见性、主视野裁剪和动作降频不改变这个集合。
2. [骨架绑定](../crates/engine-uaf/src/motion_bank/lod.rs)沿父链补齐必需骨骼，保留根、髋、脊柱和手脚 IK 链。一次按父子顺序生成 FK 列表、插值通道和省略分支的祖先索引。独立作业可用 `binding.with_required_joints(&skeleton, indices)?` 提交全部读取者的网格关节编号。传入越界下标、逆序父链或空请求会报错。
3. 采样时，保留的关节照常做 FK 和接触修正。未被任何消费者使用的分支继承最近保留祖先的蒙皮变换，相当于保持绑定时的相对姿势。矩阵输出的长度和下标不变。完整历史会让对应作业恢复完整 FK。资产缺失、权重不可信、装配件或物理骨骼绑定会让该骨架保留完整求解。
4. 休眠期间若增加挂点或换装需要额外关节，[补全显示姿态](../crates/engine-uaf/src/traits/presentation.rs)用原插值系数重建省略部分。父关节从最后一次显示的蒙皮矩阵还原，保留已有 IK 修正。这个过程不推进时钟、不派发事件。

`UAF joints` 的 `solved/available` 比较作业实际求解和可寻址的骨骼数。多个角色共用骨架时采用需求并集。若每个关节都有人使用，保留密集循环。可对照[逐帧接触与冻结姿态](../crates/engine-uaf/src/program/tests/lod.rs)和[多部件权重与挂点](../crates/engine-runtime/src/runtime/animation/demand/tests.rs)测试。

### 活跃、求值、发布是三件事

拿离镜头较远的配送员举例。只要动画域在运行，Update 仍检查动作、时间线和通知。需要采样时才执行 Evaluate。即使这次只做插值，人物还可能转身、踩到斜坡或受物理影响，显示矩阵依然要更新。动画域休眠时，屏幕外的角色也可能投影、出现在反射中，或提供道具挂点。因此休眠时保留最后显示的矩阵。

[发布缓存](../crates/engine-runtime/src/runtime/animation/publication.rs)给每个角色分配固定的当前骨骼切片，风动矩阵排在最前。活跃角色把上次显示的矩阵追加到尾部，再把新姿态写入当前位置。休眠角色的当前与上次切片指向同一处。角色的各个网格通过带代次的实体句柄找到同一份姿态。

- 渲染线程读完快照才归还内存。同步读回时可能拿到上一帧，异步流水通常拿到前两帧。前两帧的副本可能没有角色休眠前的最后一个动作，因此单独补回刚停更的角色，优先取物理覆盖后的姿态。
- 更换 World、成员增减或复用实体槽位、骨骼数量改变、外部写入姿态、风动前缀变化时重新计算布局。缺少可信的来源帧时补齐全部休眠姿态。缓存不会改写仍在渲染的快照。GPU 上传仍传送完整的本帧矩阵列。
- 在 Studio 里用 `Agent sets` 查看动画域人数，`UAF` 查看图求值次数，`UAF publication` 中的 `written`、`restored`、`reused` 分别表示当帧发布、补回和直接沿用的角色数。三者之和是有矩阵的角色数。回归覆盖[异步归还、暂停与实体代次](../crates/engine-runtime/src/runtime/animation/publication/tests.rs)。


## 资源与编译

当前场景的[配送动作库](../assets/afterlight/dispatch/)使用 30 Hz、15 根骨骼。`idle_01` 为 180 帧，`walk_01` 为 192 帧，都标记 `looped`。运动轨迹和挂接脚本见 [parcel.py](../scenes/afterlight/blender/parcel.py)。[测试夹具](../crates/engine-uaf/tests/support/motion.rs)另外生成包含特技动作的临时库。

| 文件 | 读取方式与用途 |
| --- | --- |
| `bank.json`、`poses.bin` | 本场景提供。每帧 `28 + 4 × 骨数` 个小端 `f32`，包含特征、根朝向、髋位置及按骨序的局部四元数。15 骨时为 352 B/帧 |
| `search.json` | 可选的离线 PCA 和 KD 树索引，使用原始 24 维布局 |
| `pose-search.json` | 可选的可配置特征方案。存在时由加载器按当前动作库编译，优先于传统检索 |
| `character-profile.json`、`traversal/*.bin` | 前者指定动作和片段风格。声明 `motion` 才需要相应的根轨迹与接触文件，见[动作资产](mover.md#动作资产) |
| `pose-graphs/locomotion.json` | 可选覆盖。11 个状态各出现一次，最后为 `idle`，加载时校验阈值和持续时间 |
| `pose-graphs/evaluation.json` | 姿态节点和有向链接。缺少此文件时用编译进引擎的默认图。存在但解析失败时报告错误 |

加载入口是 `MotionBank::load_from_dir`。每个动作库持有一个 `AnimationGraph`。其内部共享 `EvaluationGraph`，每个角色独立持有 `GraphPlayer`、动作匹配游标、惯性化残差、脚部锁定、片段时钟、姿态缓冲和调度状态。
序列的 `loop_mode` 默认为 `auto`，跟随动作清单的 `looped`，省略清单标志时按单次播放。`force_loop` 与 `force_non_loop` 只覆盖这个播放器，不修改共享资产。可以把四帧序列想象成四个路标。

- 单次经过 0、1、2、3，走三段，最后停在 3。单帧动作首次激活就完成。越过终点的多余时间不会产生第二遍通知或额外根位移。
- 循环再走 3 到 0 这一段，周期为四帧。时间游标保留分数帧，姿态可跨接缝插值。根位移还须计入完整周期的累计行程，否则会在接缝处倒退。
- [序列状态](../crates/engine-uaf/src/program/timeline.rs)可按 `bank.graph.evaluation().sequence(&actor, "play")` 或 `actor.sequence_state(clock)` 读取。`just_finished` 只在到达单次末帧的那个 Update 成立，会唤醒降频求值。之后保持 `finished`，失活再加入才允许重播。循环通过 `loops_this_update` 报告实际跨过的周期。状态机和 Chooser 用 `{"finished":"play"}` 读取上一次已提交的播放结果，避免同一次更新的选择反过来改变时钟。

编译时先建立名称到整数索引的映射，再解析输入边和片段帧范围。允许向后引用。编译器从根开始检查环路与可达性，并为被多条边引用的子图分配缓存槽。图至少有一个节点。前 64 个节点使用内联位集，更大的图按需扩展。拓扑检查和求值遍历都使用显式工作栈。检查还覆盖重名、空名称、缺失输入、无效片段、非法权重、非正播放速率和多份 `foot_ik`。脚部锁定状态目前由每个角色唯一的一对脚共享。

### 节点速查

所有节点都有唯一的 `id` 和 `op`。单输入节点用 `input` 引用另一个节点。根节点输出一份完整姿态。

| 节点 | 输入或参数 | 行为 |
| --- | --- | --- |
| `motion_match` | 可选 `footsteps` | 采样选定帧对，支持镜像。多个引用共享角色的一次检索和根运动，只有一个节点能声明右、左脚事件名 |
| `mover` | `input` | 用[固定步动作图](modules/engine-mover.md)返回的游标采样，无动作时使用输入 |
| `operation` | `name`、`inputs`、`params` | 运行已注册的固定输入算子，输出一个多通道姿态包 |
| `sequence` | `clip`、可选 `rate`、`loop_mode`、`timeline`、`tracks` | 使用清单完整片段名，速率默认 1。独立序列首次激活从零开始，加入活跃组的序列按组相位采样 |
| `previous` | 无 | 使用最近一次状态切换冻结的姿态。没有冻结姿态时读取上一次求值姿态 |
| `inertialize` | `input` | 在残差有效期内应用三次 Hermite 位置和角速度衰减。放在动作匹配之后 |
| `foot_ik` | `input` | 沿世界竖直方向修正髋部，结合地面高度差、受击权重、脚底着地标记和腿长调整屈膝。离地或分支失活时清空锁定 |
| `upper_body` | `input` | 兼容原有上身摆动。由实例的 `upper_body_overlay` 开关控制。独立的上身动作片段使用下述遮罩混合 |
| `traversal` | `input` | 采样跳跃、下落、着地、翻越、攀上、滑铲或冲刺片段。没有动作时才展开普通输入分支 |
| `double_jump` | `input` | 仅在二段跳时按状态经过时间增加腿部弯曲 |
| `blend` | `a`、`b`、`weight`、可选 `mask` | 从 A 插值到 B。全身混合使用髋部线性插值和局部四元数球面插值。上身混合保留 A 的髋部 |
| `hit` | `input` | 在当前姿态上施加随冲量衰减的胸部旋转。可与移动和翻越同时生效 |
| `reference` | 无 | 髋部偏移为零，所有动画通道旋转为单位四元数 |
| `subgraph` / `graph_input` | `graph`、`inputs` / `name` | 实例化模板并连接调用者输入 |
| `slot` | `fallback`、`options` | 按角色注入已链接的动作或恢复默认分支 |
| `chooser` | `fallback`、`rows`、`blend_s` | 按声明顺序选中首条满足条件的子图 |
| `state_machine` | `entry`、`states`、`transitions` | 层次状态路径选择子图，可中断交叉淡化 |
| `trait_node` | `inputs`、`traits` | 将子图选择交给 Trait 栈。允许零输入的姿态源 |
| `trait_stack` | `input`、`traits` | 在输入姿态上依次执行已注册的自定义处理。其他节点也能附加 `traits` |
| `blend_stack` | `base`、`layers` 或 `actions` | 先按声明顺序合成固定层，再按请求顺序叠加角色自己的动态子图 |

`weight` 支持 0 至 1 的常量或以下信号。

- `transition` 取状态切换进度。若有冻结姿态，先把状态时间除以本次过渡的实际时长 并限制到 0 至 1，再按 `u²(3−2u)` 平滑。初始状态直接取 1。
- `hit` 读取受击权重。外来冲量越过阈值时触发，持续接触不会每帧重启。峰值按冲量缩放，前 20% 时间平滑进入，后 80% 恢复。详见[动画运行时](animation-runtime.md)。
- `overlay` 将角色的上身覆盖开关转成 0 或 1。

`mask` 默认是 `full_body`。权重为 0 或 1 时，普通全身混合只访问一条分支。若为 `upper_body`，有效权重为节点权重乘以动作库的逐骨骼权重。即使节点权重为 1，仍须保留基础姿态的髋部和下身。骨骼名称匹配规则见 `MotionBank::load_from_dir` 中的 `BoneMask::from_substrings`。当前只实现局部旋转混合。

### 可直接使用的分层图

这个例子让上身播放 `walk_41`，同时让基础步态、地面修正继续控制下身。开启对应实例的 `upper_body_overlay` 后生效。这个小图有意只演示分层，替换整张默认图会移除跳跃和受击分支。保留巡路动作时，把默认图的 `upper` 节点改为下例的 `layer`，将其 `id` 保留为 `upper`，再把 `arms` 加到同一份节点列表。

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

可以从场景自己的目录读取这份 JSON，在动作库被 `Arc` 共享前完成绑定。下例的 `json` 参数是文件内容。编译失败时原图保持可用。成功后下一次提交角色任务时检测图版本，立即刷新姿态并重建片段时钟。当前没有自动监视文件变更的服务。

```rust
fn bind_graph(
    bank: &mut engine_uaf::MotionBank,
    json: &[u8],
) -> anyhow::Result<()> {
    bank.set_evaluation_graph(json)
}
```

### 默认图的三条执行路径

- **地面行走**。过渡结束且上身层关闭时，访问目标分支，通常只需动作采样和脚部 IK。若有有效的惯性化残差，追加惯性化任务。
- **翻越开始**。状态变化冻结旧姿态。第一帧过渡权重为 0，只读取旧姿态。过渡期间先把旧姿态压栈，再按翻越相位采样新动作，最后弹栈混合。过渡结束只采样翻越动作。掌撑位置修正在蒙皮阶段完成。
- **共享子图**。例如 A 是基础姿态，B 是对同一基础姿态施加上身覆盖的结果。两边都参与时第一次访问基础节点后保存结果，第二次访问恢复缓存，避免重复采样。缓存只用于本次求值。工作线程可复用内存，内容不会跨角色复用。

### 播放规则和运动边界

默认优先级依次为翻过、攀上、滑铲、冲刺、着地、二段跳、起跳、下落、跑、走和待机。阈值与时长由[默认值](../crates/engine-uaf/src/graph.rs)或动作库里的 `locomotion.json` 决定。在上升段按当前竖直速度与起跳速度之比确定起跳到顶点的采样位置，在下降段按下落速度确定顶点到着地的采样位置。翻越使用 Mover 的归一化进度。落地时根据前一状态选择翻越或跳跃片段的落地尾段。

默认的 `blend_s = 0.09` 是最短过渡时长。状态切换那一刻冻结起始姿态，按目标动作或当前走跑样本估算髋部位移 `d`。三次平滑曲线在中点的斜率是平均值的 1.5 倍，因而过渡时间取 `max(blend_s, 1.5 × d / max_blend_hip_speed_mps)`。例如从滑铲低姿抬高 0.55 m，配置 6 m/s 时用约 138 ms。两段动作自身的运动仍会叠加。省略该配置项时使用固定时长。

普通序列的 [MotionWarpingTrait::warp_root_motion](../crates/engine-uaf/src/warping.rs) 在 Update 阶段接收本步根位移。两个窗口重叠时，按配置顺序选择第一个处于活动期且有同名目标的窗口，再按该窗口的结束时间提取剩余轨迹。这样，缺失目标的窗口不会改变后一个窗口的速度。暂停或找不到目标时原样返回输入位移。

翻越使用 [AnimationGraph 的 TraversalMotion 实现](../crates/engine-uaf/src/traversal.rs)，在固定步内按接近、越沿和落地三个窗口读取同一个片段的根轨迹。各窗口按原始前进进度匹配距离，抬升按原始曲线修正终点。Mover 扫掠后将实际接受的位移放入 `traversal_root`。姿态 VM 保留这份 `last_root_motion` 供诊断，避免再叠加到角色根。参阅[逐步示例](mover.md)。

## 在引擎中调用与扩展

### 调用约定

场景通常通过 [set_locomotion_for_skeleton](../scenes/afterlight/src/dispatch.rs) 将动作库、骨架和 `TraitStack` 注册给 `SceneBuilder`。为角色创建 `UafInstance` 时传入动作库的骨骼数量。绑定目标骨架的关节数可能不同，使用 `SkeletonBankBinding::build` 预先生成映射。

- **引擎批处理**。准备好每个角色的 `PoseJob` 后调用 `evaluate_pose_jobs`。它已经包含状态更新、调度、姿态求值、插值和蒙皮。调用方无需另行调用 `GraphPlayer::advance`。
- 单独运行时用 `stack.tick(&ctx, &mut instance)`。拆分调用时，每个动画更新只调用一次 `stack.update`，按需调用 `stack.evaluate`。没有新 Update 时再次 Evaluate 不推进时钟、交换姿态或重复发通知。单独调用不会自动生成蒙皮矩阵。
- **输入所有权**。角色可写状态只属于该角色。共享节点配置不应写入本帧临时数据。要增加新输入时，先在运行时收集只读快照，避免在动画工作线程中查询世界或修改物理对象。

### Rust 调用方迁移

- 用 [TraitStack::default()](../crates/engine-uaf/src/traits.rs) 创建默认栈。配置了具名窗口时调用 `TraitStack::default_locomotion(warper)`。轻量修饰器实现 `PoseTrait`，需要控制子图、提供接口或管理复杂状态时实现 `AnimationTrait`。
- 切换时长统一由 `stack.inertialization.default_duration_s` 控制，替代 `matching.inertialize_duration_s`。开始切换时将时长写入实例。修改配置只影响下一次切换。
- 直接做根运动扭曲时用 `warper.warp_root_motion(&ctx, &instance, authored_step)`。`FootIkTrait::apply` 与 `UpperBodyOverlayTrait::apply` 仅接收上下文和可写实例。使用图调用这些节点时，外部无需再次调用。
- 镜像采样使用 `MirrorBoneTable.paired_bone`。检查配对关系用 `paired_bone[i] != i`，原 `is_swapped` 数组与 `mirror_rotations` 整姿态复制接口已移除。启用 `UafInstance.mirrored` 时，在[两帧插值](../crates/engine-uaf/src/traits/matching.rs)中读取对侧关节，再对髋部 X 和旋转四元数的 Y、Z 分量取反。[镜像测试](../crates/engine-uaf/src/traits/tests.rs)同时核对左右配对和居中骨骼。

### 从场景注册姿态处理

[PoseTrait 与 TraitRegistry](../crates/engine-uaf/src/program/registry.rs) 允许场景扩展已有的姿态节点。下面的处理给模型髋部增加固定偏移。若参数涉及骨骼名，在注册的工厂里通过第二个参数解析骨骼索引，避免在采样时做字符串查找。

```rust
use engine_uaf::{CompactPose, MotionBank, PoseTrait, TraitRegistry, UafEvalContext};

struct HipOffset(f32);

impl PoseTrait for HipOffset {
    fn evaluate(&self, _: &UafEvalContext<'_>, _: &[f32], pose: &mut CompactPose) {
        pose.hip.x += self.0;
    }
}

fn attach(bank: &mut MotionBank) -> anyhow::Result<()> {
    let mut registry = TraitRegistry::default();
    registry.register("hip_offset", |x: f32, _| Ok(HipOffset(x)))?;
    bank.set_graph_with_registry(br#"{"root":"out","nodes":[
        {"id":"base","op":"motion_match"},
        {"id":"out","op":"trait_stack","input":"base",
         "traits":[{"name":"hip_offset","params":0.02}]}
    ]}"#, &registry)
}
```

如果默认图本身就引用了扩展，使用 `MotionBank::load_with_registry`。`params` 反序列化为工厂声明的类型，省略时传入 JSON 的 `null`。同一名称可以出现在多个节点或同一节点的多个位置。每个声明对应一份只读实现，所有角色共享。

1. 编译器为每个声明分配 `state_size()` 个 `f32` 的独立区间。每个角色最多 65,536 个标量。重新激活时先清零这一段，再调用 `on_enter`。
2. 按根到叶的拓扑顺序更新。同一节点的 `traits` 从后往前执行 `pre_update`，再按叶到根、声明正序执行 `post_update`。共享节点只更新一次。`TraitUpdate` 提供上下文、上一份历史、贡献权重及是否刚激活。
3. `evaluate` 按声明顺序读状态、修改输入姿态。降频帧可以完全跳过这一步，计时、事件和其他需要持续推进的逻辑应放在 Update。
4. 节点失活或下次更新检测到图已替换时，旧的活跃处理收到 `on_exit`。实例直接销毁时按 Rust 的正常所有权规则回收资源。`on_exit` 不能代替析构。

### 通用 Trait 和 Super

例如角色装备决定持枪手，受伤后又需要换手。让底层提供 `Hand`，受伤层在 `provide` 中通过 `lower.query::<Hand>()` 取得原结果，再用 `query.provide(|| ...)` 返回覆盖值。顶部选择器只查询一次 `Hand`，给左右持枪子图分配权重。拆掉受伤层仍能拿到底层结果。

- [AnimationTrait](../crates/engine-uaf/src/program/interfaces.rs) 用 `TraitRegistry::register_node` 注册。工厂按声明编译配置，`validate_inputs` 可验证子图个数。实例的 `State` 支持任意可克隆、线程安全的 Rust 数据。激活时初始化，退出后释放。保存快照时走类型自身的 Clone，带共享指针的可变资源需要实现者明确复制语义。
- 一个节点内由声明末尾向前查找第一个提供结果的层。查询从当前层以下开始，缺失得到 `None`，不会越过节点访问其他角色或相邻节点。建议每种能力定义独立的结果类型。查询结果按值传递。
- 进入按底到顶执行，使上层能读到刚初始化的下层。随后顶到底做 `pre_update`。若需要本轮全部更新后的数据，在 `queue_children` 中查询。该阶段底到顶修改同一份权重，默认第一个输入权重为一。负值和非有限数清零，再归一化。全零或空输入生成参考姿态，仍执行本节点的姿态修饰。
- Update 固化有效边，用它决定时间线、通知和退出。Evaluate 按同一组权重合成姿态，不重跑选择器。[完整示例和回归测试](../crates/engine-uaf/src/program/tests/interfaces.rs) 还演示了如何在上层拦截一种能力并透传其他能力。

### 步态同步、分层和通知

例子中的走和跑有不同时长，右脚落地分别在周期的 50% 和 40%。用 `stride` 同步组让它们在同一时刻落脚。最后一层以 0.5 的权重向参考姿态混合，`neck` 遮罩只给颈部 0.6，因此这一层对颈部的实际插值系数是 0.3。示例标记是演示值，制作正式动作时按原始片段的触地帧校准。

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

[时间线实现](../crates/engine-uaf/src/program/timeline.rs) 在加载时解析每组的公共标记。标记名称在单个片段内唯一，相位严格递增并在 `[0,1)` 内。组内共同标记的循环次序须一致。没有公共标记就按归一化相位映射。以示例为例，走到 0.25 时，跑的游标在 0.20，即各自两个标记之间的一半。

- 只从有贡献的成员里选主播放节点。优先级高的优先，再比较贡献权重、上次是否为主节点，最后按声明顺序。第一帧从相位 0 开始。更换主节点时先映射旧相位，再按新节点的速率推进。整组失活后重启从 0 开始。
- 组内只有主节点发通知。未指定 `group` 的序列独立播放。跨过 `(旧相位, 新相位]` 的事件逐个发出，支持跨循环。整组首次激活时相位零的瞬时事件立即通知。换主节点时沿用已消费的区间端点，避免重复发出刚触发的脚步。指定 `end` 会产生 `Begin` 和 `End`，结束相位小于起始相位时，循环序列的窗口跨周期，单次序列会在片尾关闭。单次序列可把瞬时事件或窗口结束放在相位 1。已完成的单次序列会让仍在播放的组员领播，自己保持末帧。进入时已在窗口内会补发 `Begin`，失活、换主节点和替换图时关闭旧窗口。
- 默认图的 `motion_match.footsteps` 按右、左脚顺序命名。连续激活且在地面时，把本次走过的旧片段内的触地边沿转换为事件，镜像播放会交换左右脚。与序列事件一起按 `fraction` 排序，0 和 1 分别表示本次更新的开始和结束。
- 单条序列最多声明 256 条通知。每个角色每次 Update 最多保留 1,024 个事件。序列、脚步和自定义算子的通知合并后按 `fraction` 稳定排序，再分配角色内递增的 `serial`。图替换会保留序号。消费时把实体代次与序号一起比较，避免把其他角色的通知当成重复事件。`instance.notify_serial()` 给出最后交付的序号，`instance.notifies()` 返回本次结果，`dropped_notifies()` 为累计截断数。World 将其归并到 `AnimationEvents`，用 `frame_id` 和 `entries` 中的实体句柄消费。下一次发布会替换旧结果，需要跨帧保存时由接收系统复制。
- 混合层按顺序叠加，权重为零或具名遮罩全部为零的层不参与。权重为 1 的完整全身层遮住其下方所有层时可跳过下层。具名遮罩由 `default`、`hip` 和精确骨骼名指定，不会沿骨骼树向下传播。拼错的骨骼名在编译时报告。

### 场景自定义状态机

内置 `GraphPlayer` 继续解释 Mover、落地和受击，保证动作相位、根轨迹和接触修正使用同一份反馈。场景可在任意子图上加 [state_machine](../crates/engine-uaf/src/program/machine.rs)，通过 `motion` 读取内置状态，也可以完全由图参数、事件和原始物理信号选动作。下面的警戒状态和巡逻状态都由场景命名。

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

`let graph = bank.graph.evaluation()` 获取编译结果。加载时缓存 `graph.parameter("armed")` 与 `graph.event("noise")` 的句柄。更新前调用 `graph.set_parameter(&mut actor, armed, Parameter::Bool(true))` 和 `graph.trigger(&mut actor, noise)`。参数在同一图内保留，事件对同一次 Update 的所有活跃消费者可见，随后清空。相同事件在一轮内合并。替换图后旧句柄失效。布尔和浮点类型严格区分，拒绝非有限数。

1. 指向组的目标沿 `initial` 进入直属子状态，直到找到带 `input` 的叶子。编译时验证父链、目标、时间和输入。进入从外到内，退出从内到外，兄弟切换保留公共父状态及其计时。
2. 每轮最多接受一条转场。先看 `priority`，值越大越优先，同分由叶到根再到 `from: "*"`，同层按声明顺序。跳过当前叶指向自身的转场。`after` 看源状态已进入的秒数，全局边看当前叶。支持 `all`、`any`、`not`、`motion`、`signal`、`event`、`parameter` 与 `test`。[条件定义](../crates/engine-uaf/src/program/machine/condition.rs) 列出了可用物理量和比较运算。
3. 逻辑切换立即反映在 `actor.active_states("behaviour")` 和 `actor.state_changes()`。画面按 `blend_s` 平滑混合。中断时保留上一轮各分支的实际贡献，再向新目标过渡。旧分支只要有权重仍会推进，归零时关闭时间线窗口、释放 Trait 状态。两个状态引用同一节点时共享时钟。希望重新起播可声明两个序列节点。
4. 姿态降频时 Update 仍处理事件。状态改变会请求刷新姿态。机器整体失活或换图时发出退出记录，再激活从入口开始。这里没有实现 UE StateTree 的任意任务调度或编辑器。

### 可复用子图、动作槽与 Chooser

下例两次调用同一份上身动作模板，左手和右手各自拥有播放器、Trait 状态和同步组。它们借 `graph_input` 都读同一份移动姿态。切手时腿部仍来自步态，过渡期间两个动作同时跑到底层的共享节点时，VM 只采一次移动。为了可以直接运行示例，两个播放器都引用测试动作库的 `walk_41`。实际场景可把两者换成不同动作。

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

[链接器](../crates/engine-uaf/src/program/compiler/link.rs) 展开调用，内部节点名带调用路径，如 `left::arms`。参数和事件共享图的名字空间，内部节点、同步组和时钟按调用隔离。输入端口必须逐一绑定。递归模板、环路和悬空端口在加载时拒绝。

- 缓存 `graph.slot("hands", Some("L"))` 返回的选择句柄，用 `graph.select_slot(&mut actor, selection, 0.15)` 请求切换。传入 `None` 解析默认分支。下一次 Update 生效，重复选择保持时钟。重入一个已彻底失活的槽会直接启动当前请求。
- `chooser` 的每行包含 `input` 与 `when`。条件语法与状态机相同。适合由姿势、速度、装备等直接选择动作，持续时间或退出顺序很重要时用状态机。动作槽、Chooser 和状态机都用[同一套中断混合](../crates/engine-uaf/src/program/branch.rs)。
- 浮点参数可直接绑定混合权重，超出范围的值按 0 到 1 限制。Update 把有效边和权重写入[本轮遍历结果](../crates/engine-uaf/src/program/walk.rs)。之后即使游戏侧改了参数，本轮 Evaluate 仍沿原来的边求值。用 `graph.contributions(&actor)` 可以看到实际起作用的节点及贡献。

### 动画 VM 的姿态包与算子

以伸手为例，手腕旋转、手腕额外平移、握紧程度和是否已经抓住物体可以随同一个序列采样。如果上层只给右手一半权重，绑定右腕的属性也只贡献一半。这样脚部 IK、上身动作和手持物不需要各维护一个相位计数器。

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

- [通道布局](../crates/engine-uaf/src/program/values.rs) 根据默认值推断 `f32`、`Vec3` 或 `bool`，通过 `graph.channel::<f32>("grip")` 绑定。在 `current_pose` 上调用句柄的 `get` 读取。图替换后旧句柄失效。未声明通道的图不会分配属性数组。
- 键按归一化相位严格递增。数值线性插值，布尔键保持到下一键。普通姿态混合对布尔属性在一半权重处换边。无骨骼绑定的通道按整个层的权重混合。`translation` 对绑定姿态加局部位移，`scale` 乘正比例，FK 后可在蒙皮矩阵看到结果。
- 接触通道 `right_hand`、`left_hand`、`right_foot`、`left_foot` 在显示姿态插值后调制手脚接触强度。它们保留已有接触目标，缺省倍率为一。设置手部曲线不会凭空生成可抓取目标。
- `blend` 或 `blend_stack` 的某一层可声明 `"additive":true`，输入必须是局部增量。增量旋转从单位四元数插值后叠到基础旋转上，平移累加，属性相对通道默认值累加，比例按相对倍数相乘。即使权重为一也保留基础分支。
- [VM](../crates/engine-uaf/src/program/vm.rs) 先展开当前有效边，用工作线程私有的姿态栈保存未完成的输入。共享节点写一次缓存，后续读取复用结果。属性数组写时复制，分支写入不污染另一个输入或冻结姿态。

自定义 [AnimOp](../crates/engine-uaf/src/program/operation.rs) 通过 `TraitRegistry::register_operation` 注册。工厂使用 `OpBindings::channel` 预绑定类型，编译器检查 `OpSignature.inputs`。每个算子输出一个姿态包，默认继承第一个输入，零输入从参考姿态开始。不同阶段可分别启用。

1. `evaluate_sync` 在 Update 遍历时给直接相连的序列指定本轮优先级和速率。有效父节点按稳定拓扑顺序写入，后写者生效。
2. `evaluate_notifies` 在序列和脚步事件已经产生后运行，可以追加瞬时通知。节点共享时只执行一次。事件由统一时间线排序并计入预算。
3. `evaluate_values` 只在确实需要新姿态时执行，读取声明顺序的输入切片，写独占的输出包。算子对象在角色间共享，计时和实例数据由 Update 阶段管理。见[双输入算子与缓存测试](../crates/engine-uaf/src/program/tests/values.rs)。

### 动态动作栈

固定混合层适合长期存在的瞄准或呼吸。需要反复开始、停止、抢占的动作可以声明为 `blend_stack.actions`。对照 UE6 的 `IBlendStack::PushGraph` 和 `BlendStackTrait.cpp`，这里把子图模板编译一次，每次激活单独拥有图实例。示例中的动作库片段取自[回归测试](../crates/engine-uaf/src/program/tests/dynamic.rs)。

```json
{
  "root":"body",
  "nodes":[
    {"id":"walk","op":"motion_match"},
    {"id":"body","op":"blend_stack","base":"walk","actions":{
      "lift":{"mask":"upper_body","blend_in_s":0.12,"blend_out_s":0.18,
        "until":"play","graph":{"root":"play","nodes":[
          {"id":"play","op":"sequence","clip":"walk_42","loop_mode":"force_non_loop"}
        ]}}
    }}
  ]
}
```

1. `let id = graph.push_layer(&mut actor, "body", "lift")?;` 在该角色的栈中排队。子图共享父图的通道布局，独立保存播放时钟、状态机、参数和 Trait 状态。重复入栈会得到两个不同的 `LayerId`。通过 `graph.layer_mut(&mut actor, id)` 取得对应子图和实例，用子图自己的句柄设参数。
2. [Update](../crates/engine-uaf/src/program/dynamic.rs)在下次更新消费请求。淡入从零开始，即使本帧不求值也推进时钟和时间线。父图采集显示历史，活跃动作可以增加读取需求。子图的通知经父图统一排序，`notify.layer` 标明外层动作实例。根运动由底层移动逻辑负责，抬手不会额外挪动胶囊。
3. [VM](../crates/engine-uaf/src/program/vm.rs)在固定层之后依次合成有权重的动作。每层有独立的局部遮罩，也可以声明增量姿态。底层继续运行，释放后回到当前步态。动作栈在图节点的装饰 Trait 之前求值。
4. 传入单次播放器名 `until` 可在到达片尾后自动淡出。循环播放器不接受这个配置。也可用 `graph.stop_layer(&mut actor, id)` 提前结束。退出、父分支失活或换图时关闭未结束的通知窗口，并释放局部状态。用 `graph.layers(&actor)` 读取阶段、权重和每层的当前实例。

#### 过渡在半途被打断

`graph.transition_to(&mut actor, "body", "brace", 0.18)?` 会把同一个栈中的旧动作一起换成新动作。假设右手动作 A 向左手动作 B 过渡了一半，这时受击动作 C 开始。第一帧的结果仍是 A 和 B 当时各占一半的组合。接下来 A、B 的混合权重保持不变，时钟和通知继续运行，C 逐渐接管。可以在 `LayerView.suspended` 观察到这种状态。这里冻结的是贡献比例，奔跑中的手臂仍会摆动。

VM 先把新动作的遮罩和增量施加在此栈的原始底姿上，再将整份目标和此前的合成结果混合。这样只动左手的新动作也能让右手平滑退回底姿。到达终点的更新会先关闭旧窗口、回收该栈旧实例，再推进目标子图。时长为零会立即切换。同一更新前排队又被取代的动作不会产生通知。中途 `stop_layer` 让目标从当前权重淡出，旧动作恢复推进。已经完成替换后再停止则回到底姿。其他栈和后来叠加的动作独立推进，克隆角色实例也会保留过渡中间状态。

#### 用时间曲线与骨骼时长控制手感

状态机的过渡边和 Chooser 接受 `curve`，默认 `smooth`。运行时的槽可调用 `select_slot_with_curve`。动作的配置放在动作定义的 `blend` 内，默认 `linear`，入栈、替换与淡出都使用该设置。例如 `"blend":{"curve":"ease_out","hip":1.2,"bones":{"wrist_r":0.5,"elbow_r":0.8}}`。还可选 `ease_in`、`smoother` 和 `sine`。`ease_out` 起步快，接近目标时减速，适合快速抬手。`smoother` 在两端的速度与加速度都回到零。

遮罩决定最后能动多少，时间倍率决定什么时候到。基础时长为 0.2 秒时，上例中的右腕 0.1 秒到位，右肘 0.16 秒到位。髋平移需要 0.24 秒，此前旧动作仍有可能贡献姿态。绑定在骨骼上的平移、缩放等通道跟随同一关节的权重，独立曲线使用基础时长。提前停止时保留当时各关节的淡入进度，逐关节乘以淡出比例。骨骼名和正时长倍率在编译阶段检查。对应实现见[混合曲线与骨骼时长](../crates/engine-uaf/src/program/blend.rs)。

#### 选择何时退出旧图

`transition_to` 读取目标动作的 `blend.method`。下面几种方式对应 UE 源码中的计时过渡、`UAFFreezeBlendTransitionNode`、`UAFInertialBlendTransitionNode` 和 `UAFDeadBlendTransitionNode` 的职责。本引擎的旋转和衰减公式在[过渡求值](../crates/engine-uaf/src/program/transition.rs)中实现。保留独立叠加的 `push_layer` 始终让底图运行。

| 方法 | 怎么衔接 | 旧动作什么时候退出 |
| --- | --- | --- |
| `live`，默认 | 持续求旧动作和新动作，按曲线混合，适用于正在迈步的角色 | 最后一个关节完成过渡时 |
| `freeze` | 缓存栈当前的整份输出，再向运动中的目标过渡，适合短暂定格 | 记录一次姿态后的下一次更新 |
| `inertial` | 从相邻两次实际输出估计髋位移和旋转的误差与相对速度。用三次 Hermite 将误差和速度差同时收敛到零 | 取得两个不同时间的样本后 |
| `dead_blend` | 估计源姿态当前速度，随时间指数衰减并外推，再按曲线交给新动作 | 同上 |

使用 `"blend":{"method":"inertial","curve":"smooth"}` 时，采集阶段按曲线混合，之后用剩余时长对每个关节做惯性收敛。角速度在四元数短弧上估算，异号的等价旋转不会被误读为转了一整圈。数值通道按剩余权重插值，开关量按阈值切换，二者均不外推。VM 首次真正求值时才采集，未求值的更新和两次同一时刻的采样不能形成速度。若时长提前耗尽，直接落到目标。可从 `graph.layers` 读取 `captured`。记录完成后停止动作会淡回此刻的底姿，已关闭的旧通知不会重新开始。所有策略都只影响显示姿态，Mover 位移仍由固定步负责。

### 在模拟步中保存和求值整张图

`actor.enable_simulation(GraphDrive::FollowMover)` 将这个角色的图交给固定步。默认的其他实例保留按显示帧更新和按距离降低求值频率的路径。两条路径共享同一个编译结果，单个角色只有一份可写的节点状态。[固定步接口](../crates/engine-uaf/src/program/simulation.rs)使用如下顺序。

1. 每个显示帧调用一次 `begin_simulation_frame(alpha, reset)`，清空本帧通知与状态变化，保留上一次模拟结果。如果没有新步，只用新的插值权重显示。重置或跳过步号后首个样本覆盖两个端点，避免瞬移时拉出一条长弧。
2. 每个被接纳的步号仅执行一次 `TraitStack::update_step`。它按照固定时长运行 Trait、状态机、子图、动作栈、播放时钟和选样，保存根运动提议。未完成本步或重复提交相同步号时不会再推进。需要骨架历史的图同时传入 `StepRig`。
3. `evaluate_step` 核对步号和图代次，执行 VM、更新固定步历史并保存碰撞后的真实位移。可以通过 `actor.simulation().unwrap().latest()` 同时看到 `root` 和 `accepted`。通知随 `step_id` 累积，几个子步的事件会一起交给显示帧，不会只留下最后一步。
4. 显示任务在最近两个真实模拟姿态之间插值，执行显示所需的 FK、接触校正和蒙皮。它用锁脚锚点的局部副本，不能把插值结果写回模拟历史。模拟图的 `published` 历史截止到该模拟步的接触解算，显示帧的物理外观覆盖仅进入画面。传统显示图仍支持发布后回写。

克隆 `UafInstance` 保存的是当前位置、播放时钟、活动状态路径、Trait 私有状态、动态栈与过渡采样、图参数、历史和插值端点。与 Mover 一起在模拟步边界做进程内快照，复演时提供相同的输入和碰撞世界。扩展节点应把需回滚的可变数据放在自身 `State` 中，外部设备、AI 和网络副作用不会自动回滚。[回归测试](../crates/engine-uaf/src/program/tests/simulation.rs)比较多种显示帧率下每一步的骨骼、足部历史、通知和选样，也覆盖在惯性过渡记录中途复制实例。

#### 场景如何给固定步图发指令

角色加入世界前启用 `GraphDrive::FollowMover`，需要根运动主导时选 `GraphDrive::RootMotion`。引擎经 [运行时适配器](../crates/engine-runtime/src/runtime/movement/animation.rs) 处理提议与回执。场景只需要实现 `AgentBehavior` 的方法。例如下面的片段假定图已声明名为 `body` 的栈和两个动作。演示用固定步号，游戏可改为读取本步命令。先验证图里的动作名再进入热路径。

```rust
fn animation_step(&mut self, step: engine_runtime::runtime::AgentGraphStep<'_>) {
    let graph = step.bank.graph.evaluation();
    match step.id {
        4 => { graph.push_layer(step.actor, "body", "guard").unwrap(); }
        13 => { graph.transition_to(step.actor, "body", "flinch", 0.22).unwrap(); }
        _ => {}
    }
}
```

[运行时联调测试](../crates/engine-runtime/src/runtime/movement/animation/tests.rs) 让普通行走意图与动画速度不同。固定步图给出的速度为每秒 1.6 米，控制器要求每秒 0.8 米。两种驱动各自验证墙前的提议和墙后的回执。在 10、30、60、120、144 Hz 显示计划下，逐步比较行程、通知和最终姿势。另一项测试在第 16 步保存两个组件，在同一查询世界里从暂停开始重新推进，逐步对照位置、旋转、动作采样和通知序号。

### 姿态历史如何进入检索

[PoseHistory](../crates/engine-uaf/src/history.rs) 最多保留最近四次显示结果。它和用于显示插值的两份采样姿态、用于运动向量的上一帧蒙皮矩阵分别维护。关闭检索历史不影响显示插值、挂点或顶点运动向量。

[编译器](../crates/engine-uaf/src/program/compiler.rs)合并扩展声明的最低读取需求。作业在 Update 前结合索引和角色本身的请求决定保存哪些数据。与 UE6 `UAFPoseHistoryNode.cpp` 中的收集骨骼、曲线和采样间隔相比，这里围绕当前检索特征提供三种范围，仍按每次显示更新采集。

| 读取需求 | 实际保存内容 |
| --- | --- |
| `HistoryScope::Disabled` | 没有读者时不分配样本。没有搜索索引的普通走跑图属于这种情况 |
| `Feet` | 有索引且图包含动作匹配时，记录髋与双踝的模型空间位置、时间、安装旋转。缺少任一关节时沿用库内脚步特征 |
| `Full` | 记录完整模型空间矩阵。显式配置图根的 `history` 也要求完整记录，可用于观察某个求解阶段 |

`AnimationTrait`、`PoseTrait` 和 `AnimOp` 可实现 `history_scope()`。未声明的扩展保留全身读取能力。玩法或调试器用 `actor.history.request(HistoryScope::Full)` 从下次作业开始追加读取需求，传 `Disabled` 释放自己的请求。切换记录范围或阶段时清空旧样本，避免把不同关节或不同求解阶段的姿态用来求速度。图根的 `history` 选择采集位置。

| 配置 | 采集点 | 适用场景 |
| --- | --- | --- |
| `evaluated` | 显示插值、FK 之后，全身接触 IK 之前 | 避免接触修正反过来影响检索 |
| `post_ik`（默认） | 全身 IK 之后 | 用实际着地脚的位置匹配下一步 |
| `published` | 先记 IK 结果，物理覆盖骨骼后原位更新同一条记录 | 希望受击等物理姿态参与下一次匹配 |

查询使用之前已完成的记录。在原有 PCA 布局中，前 12 维继续由运动轨迹提供。历史可用时，后 12 维取左右脚相对髋部的位置和差分速度，每个样本使用当时的安装旋转变换到移动坐标系。镜像时交换脚并翻转横向分量。历史不足时使用动作样本的特征。`frame(0)` 仅在完整记录时返回最近一条骨架。紧凑模式按原骨架编号调用 `joint_position`，支持按距今秒数插值，缺失的关节返回 `None`。单独调用 `stack.tick` 没有骨骼求解阶段，须通过完整的姿态作业管线才能自动记录。

### 链接独立的动作库

在主库 `bank.json` 添加 `"libraries":[{"namespace":"park","path":"../park-motions"}]`。[动作库加载器](../crates/engine-uaf/src/motion_bank/library.rs)会读该目录的 `bank.json` 和 `poses.bin`。主库的 `run_41` 和导入的 `park/run_41` 各自保留独立样本区间、循环规则、根运动累计位移与片尾过滤。动画图的 `sequence`、按前缀选片和可配置的检索方案都使用链接后的名字。

链接在加载时完成。两边的骨骼名、顺序和采样率须相同，导入库只提供直接片段，不能再嵌套导入。主库负责角色配置、翻越轨道和动画图。原有 `search.json` 的 PCA 索引只覆盖制作它的主库样本，跨库匹配使用下方的 `pose-search.json`。文件长度、重复片名、非有限数和无效旋转在发布资源前检查。

### 配置 Motion Matching 的特征通道

把 `pose-search.json` 放在 `bank.json` 同目录即可使用下列配置。也可通过 `bank.set_pose_search(json)` 校验并替换。描述中骨名不存在、持续时间超出轨迹、通道权重非正或维度超过 256 时拒绝安装，原索引仍可用。没有此文件时沿用离线索引或按片段播放。

```json
{
  "normalize": true,
  "channels": [
    {"feature":{"kind":"trajectory_position","time_s":0.35},"weight":3.0},
    {"feature":{"kind":"trajectory_heading","time_s":0.6},"weight":0.5},
    {"feature":{"kind":"speed"},"weight":2.0},
    {"feature":{"kind":"foot_position","side":"left","axes":"xz"},"weight":0.3},
    {"feature":{"kind":"foot_position","side":"right","axes":"xz"},"weight":0.3}
  ]
}
```

[特征编译器](../crates/engine-uaf/src/motion_bank/pose_search/features.rs)把每个通道解析成连续区间。每个样本按相同的次序写出一行，运行时每次查询在栈上写一行，热路径不构造字符串或分配查询数组。向量通道会分摊权重，增加轴数不会直接放大通道权重。`normalize` 会用整套样本的方差校正不同量纲，同一向量的各轴共用倍率。最后计算加权欧氏距离的平方，再加入续播偏好和近期重选惩罚。用 `PoseQuery::new(&actor, &trajectory)` 构造查询，`bank.match_pose(&q)` 返回最佳候选，`bank.channel_costs(&q, sample)` 按配置次序返回每项的原始代价，便于查明选中了某个姿态的原因。

| 输入 | 如何构造查询 |
| --- | --- |
| `trajectory_position`、`trajectory_heading`、`trajectory_velocity` | Mover 提供局部坐标轨迹，在 0 至 0.6 秒内按 `time_s` 插值，朝向归一化，速度取所在段差分。可选 `x`、`z` 或 `xz` |
| `foot_position`、`foot_velocity` | `side` 为 `left` 或 `right`，支持三维轴子集。读取上次已显示的双脚历史，缺少历史时取当前样本。仅使用轨迹的图可以省去双脚记录 |
| `hip`、`bone_rotation` | 前者取髋的局部位移，后者用 `bone` 指定骨名，使用局部旋转的两个正交基向量，避免四元数正负号歧义 |
| `speed`、`phase` | 期望速度对比样本平面速度。片段归一化相位用正余弦表示，首尾相近 |

镜像查询把预测的横向分量反向，把显示姿态还原到原始库的骨架侧。最终采样和位移再镜像回去。比较左右侧移时应得到相反的片段和相同的实际前进方向。固定片段范围和可用尾段仍是硬约束。

### 从多个数据库选样

物理文件和检索数据库分开管理。一个动作文件可用于多个数据库，一个数据库也可包含多份文件的片段。给上面的配置增加 `"databases":[{"name":"street","clips":["idle_*","walk_*"]},{"name":"rush","clips":["run_*","park/run_*"],"bias":0.15}]`。精确名或末尾通配符选择的片段在库内去重，每条规则都要能匹配。省略时建立覆盖全部片段的 `default` 数据库。所有库共享一份姿态和规范化矩阵，仅各自保存候选行和检索索引。

1. 资源就绪后用 `let set = bank.database_set(&["street","rush"])?;` 解析名字。在角色上应用 `bank.set_databases(&mut actor, Some(&set))?;`。传入 `None` 恢复全部库。句柄属于特定编译版本，换库后需要重新解析。
2. 改变选择会在下一次前台更新立即查询，重复应用相同集合保留当前时钟与冷却期。显式指定的动作范围同时约束候选。没有动作约束且存在检索配置时，运行时让查询选择步态。原有无配置场景按速度选前缀。
3. 每个入选库只接收同一行查询数据。剔除片尾不能继续播放的候选，再计算特征距离、续播偏好、重选惩罚和库的 `bias`。正偏移提高代价，负偏移鼓励使用该库。比较采用未截断的总分，显示的 `cost` 最低为零。同分先保留当前样本，再按配置顺序和样本编号决定。
4. `decision.database` 跟踪播放来源，跳过搜索的帧也可以通过 `bank.database_name(id)` 读取。候选与当前样本处于同一片段且间隔很短时继续播放。跨片段切换时计算惯性偏移。组合过滤没有候选时记录 `NoMatch`，保留当前时钟，避免跳到未选数据库的首帧。

## 诊断与回归

先看 `instance.decision`。本轮更新的 `revision` 关联 `last_update`，`from` 与 `current` 是选样前后的库下标。`reason` 能区分起播、续播、循环、后台推进、换风格、到达片尾、保持末帧和更优候选。`search` 解释选择依据。

| 检索结果 | 应该怎样排查 |
| --- | --- |
| `Skipped` | 本轮没有发起检索，先看分支贡献、风格和冷却时间 |
| `NoIndex` | 没有配置可选的 `search.json`，指定风格可从允许的片段起步。已有文件读取、解码或[结构校验](../crates/engine-uaf/src/motion_bank/search/validation.rs)失败会在加载阶段带路径报错 |
| `NoMatch` | 索引有效，但没有通过片段范围、剩余时间等条件的样本。保持可用姿态，单次片段到尾后停住 |
| `Candidate(hit)` | `sample_index` 是候选。`cost` 为特征距离 `feature_cost` 加上策略修正 `adjustment` 后截断到非负，`evaluated` 是实际评分数。是否真的换片还要看 `reason` |

从[四帧动作、混合同步组和损坏索引测试](../crates/engine-uaf/src/program/tests/playback.rs)可以单独复现这些边界。

`instance.last_evaluation` 记录最近一次完成的姿态求值，降频跳过的帧保留上一份统计。比较 `revision` 可以判断结果是否更新。用 `bank.graph.evaluation().active_nodes(&stats.active)` 将访问掩码转换成节点名。该迭代器按声明顺序返回名称。

`last_update.revision` 统计更新，`last_evaluation.revision` 统计姿态求值。降频时前者仍会增加。`last_update.deactivated` 是离开集合，`locomotion_background` 表示只推进隐藏走跑时钟，`notifies` 是当前实例本次交付的事件数。Studio 基准中的 `notifies` 是全程总数。

| 字段 | 含义 |
| --- | --- |
| `active`、`newly_relevant` | 本次求值访问的节点与对应 Update 首次激活的节点。两次求值之间的进出情况看 `last_update` |
| `task_count` | 实际执行的任务数，包含混合、压栈、缓存和恢复操作 |
| `samples` | 动作匹配姿态、序列和翻越类片段的实际取样次数。读取冻结姿态不计入，平均值可能低于 1 |
| `cache_hits` | 本次求值中从共享子图缓存恢复姿态的次数。默认图没有扇出，因此为零 |
| `blend_depth` | 计算第二个输入时仍留在临时栈上的姿态峰值数量 |

在仓库根目录运行以下命令。基准需要支持当前渲染后端的 Vulkan 设备和场景资产。

```powershell
cargo test --locked -p engine-uaf -p engine-runtime -p scene-afterlight
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --release --locked -p citadel-studio
$exe = ".\target\release\citadel-studio.exe"
& $exe --scene afterlight --npcs 1 --benchmark 600 --gpu-profile target/solo.csv --gpu-overlap
& $exe --scene afterlight --npcs 36 --benchmark 600 --gpu-profile target/crowd.csv --gpu-overlap
& $exe --scene afterlight --npcs 240 --shadows vsm --benchmark 300 --gpu-profile target/dense.csv --gpu-overlap
```

使用 `Animation actors` 检查进入过各个状态的不同角色数。场景规模和镜头路径都会改变实际激活数。`AgentPolicy.max_pose_hz` 可单独限制非关键姿态的频率。骨骼物理读取未混合的源姿态，驱动约束后只修改显示矩阵，上一帧的显示姿态另行保存。详见[实机回归](afterlight.md)。

### 实机检查

[配送员测试](../apps/citadel-studio/src/capture/tests/dispatch.rs)检查跟拍中的接地、转身、固定步最大位移、踝部高度与接触滑动。`Animation + skinning` 包含更新、采样、IK、蒙皮与发布，不能单独归因于某个 Trait。对比角色数时固定镜头和帧数。

### P1 的人群复测

对照 `fb59d69` 和 `a0d7d38`。本机 Ryzen 7 9700X、RTX 5070、Release 构建。每轮 420 帧，轮换启动顺序。下表是各版三轮均值和 P95 的中位数，单位为毫秒，人数均为 1,150。时间只计游戏线程上的动画阶段，包含等待工作线程。

| 角色分布 | 每帧动画活跃 | 动画均值，改动前 → 后 | 动画 P95，改动前 → 后 |
| --- | ---: | ---: | ---: |
| 原路线 | 16 | 0.196 → 0.079 | 0.273 → 0.095 |
| 密集短路线 | 1,150 | 0.669 → 0.646 | 0.808 → 0.796 |

**分散角色主要省在发布。** 另开 Trace 和资源校验各跑三轮，每轮 240 帧。原路线 `PhysicalPose` 均值的中位数从 127.4 降到 1.4 微秒。420 帧里平均每帧直接沿用 1,131.3 份矩阵。完整 GPU 上传和动态实例提取仍有成本。

**密集角色主要花在移动。** 交错复测里 `Agent controllers` 从 1.948 到 1.945 毫秒，`Snapshot extraction` 从 0.850 到 0.811 毫秒。带 Trace 的 `NpcMover` 在两版都约 2 毫秒。控制阶段包括生成意图、查询、位移和回写。快照仍需为可渲染部件生成当前变换、历史和包围体。两项都要单独看，不能把这些差值算成动画算法收益。所有配送员都需要全部 15 根骨骼。密集路线的图求值从每帧 798.0 到 799.3 次，来自重置后首次截止时间的变化。两条路线每轮通知总数分别保持在 239 和 12,741。

**骨架和错峰单独测。** 用配送员旋转数据扩展到 120 个关节，构造父节点为 `(j-1)/2` 的合成骨架，8 个工作线程、1,150 个角色，预热 60 帧后计 360 帧，六轮取中位数。15 Hz 下，无读者跳过全矩阵历史的作业均值从 0.502 降到 0.431 毫秒。另在同一构建内将所需关节从 120 缩到 30，作业均值从 0.437 降到 0.217 毫秒。错峰前后 30 Hz 的相邻帧求值次数从 1,149 和 1 变为各 575 次，15 Hz 时从 0 到 575 的波动缩到 286 至 289 次。该实验不包括真实人物的接触链、移动、渲染或上传。

**姿态代价仍然存在。** 用真实配送员骨架做 128 人匀速步行对照，统计 600 帧。30 Hz 和 15 Hz 的显示滞后 P95 分别约 33 和 67 毫秒。取脚锁权重至少 0.95 的样本，比较踝关节到锁定锚点的水平距离，30 Hz 均值从 26.88 到 27.01 毫米，15 Hz 从 45.07 到 44.98 毫米。错峰没有消除低频采样的接触误差，近景和关键动作仍需及时刷新。

复测原路线使用以下命令。密集路线在资产副本里仅替换 `afterlight/district.json` 的 `walks`，通过 `--assets` 指向副本。46 列、25 排，以 `(-6.62,9)` 为中心，列距 1.33 米、排距 4 米，各段沿世界 Z 轴长 2.5 米，高度 0.161 米。文件里的坐标为 `[x,-z,y]`。按起点到 `(-6.62,7.75)` 的平面距离排序。

```powershell
& .\target\release\citadel-studio.exe --scene afterlight --camera scenes/afterlight/cameras/courier.json --hour 20.65 --rays hardware --width 1280 --height 720 --npcs 1150 --benchmark 420
```

### 固定步动画图接入后的复测

**先看同一个动作能否重现。** [Pico 实机演示](modules/scene-afterlight.md#用完整动画图测试走跑与动作打断) 用脚本切换移动意图和上身动作。30、60 fps 录制后，使用 `61e1539` 版又补录 10、120、144 fps。五次都运行 11 秒，逐条比对 660 个步首记录，位置、速度、接地、上一模拟步回执、局部关节旋转、动作库、选样和层权重一致。第 207 步开始时防护层权重约为 44.9%，这一步的受击指令打断过渡。比较的是相同输入下的角色状态。光照历史、像素和录制速度不参与这个判定。

[混合时钟测试](../apps/citadel-studio/src/capture/tests/dispatch.rs) 在同一场景中启用再停用两名角色的固定步图，检查邻近普通角色继续按显示作业更新。每帧汇总所有角色的求值版本增量，与运行时工作量计数核对。另一个测试跟踪 48 人场景的第一名配送员，390 帧内都保持接地，稳定步行窗口内满权重锁脚的最大水平漂移约 0.106 毫米。

**再看未启用固定步图的人群开销。** 沿用上面的两条路线和 1,150 名配送员，比较 `c76e983` 与 `61e1539`。每版每条路线各跑三轮，每轮 420 帧。下表取 CPU 阶段均值及整帧吞吐的轮次中位数。两组都用默认显示图，用来检验新增能力给已有场景带来的成本。

| 角色分布 | 移动，毫秒 | 动画和蒙皮，毫秒 | 整帧吞吐，FPS |
| --- | ---: | ---: | ---: |
| 原路线，16 人动画活跃 | 0.062 → 0.064 | 0.071 → 0.071 | 112.1 → 111.8 |
| 密集路线，全部动画活跃 | 1.946 → 1.965 | 0.634 → 0.612 | 80.8 → 81.6 |

密集路线每帧平均求值 799.3 次，每轮 12,741 条通知，前后一致。普通批次跳过第三列的可写选择。相邻角色共用骨架查找，显示作业仅在模拟图持有锁脚状态时复制锚点。移动略慢，动画略快，两版的吞吐波动范围重叠。这组数据不能推算所有角色都逐模拟步执行完整图时的耗时。

### 常见问题

| 现象 | 优先检查 |
| --- | --- |
| 一直播放走跑，翻越没有姿态 | 查 `TraversalProbe`、片段标识、`TraversalPose.phase`、动作库中的 `motion` 数据，以及根节点能否到达 `traversal` |
| 角色连续受击但动作只触发一次 | 检查冲量是否回落到阈值以下。当前使用上升沿，持续压力只产生一次触发 |
| 切换图后上身动作没有出现 | 检查 `upper_body_overlay`、`clip` 完整名称、骨骼名称映射和实际权重。查看 `newly_relevant` 判断独立序列是否启动 |
| 自定义图每帧执行了两次相同采样 | 检查是否声明了两个独立节点。同一个节点 ID 被多个父节点引用才会复用结果 |
| 曲线或附件无法随动作变化 | 检查通道类型、骨骼绑定、层遮罩、动作相位和图代次。附件由运行时骨骼挂点系统更新 |
| 远处角色出现卡顿或拖影 | 对照检查 `revision`、更新档位、`current_pose`、插值后的矩阵和前帧矩阵。先确认是采样、蒙皮还是渲染历史问题 |

## 仍有差异的部分

图的候选边和 Trait 类型在加载时确定。接口查询使用 Rust 类型，不读取 UE 的反射信息。RigVM 编辑器、多份独立姿态输出、运行时加载任意未链接子图、动态 Pose Search 混合栈尚未实现。这里的动画图处理使用本项目的骨架、动作库和时间线数据。
