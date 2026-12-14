# UAF 动画运行时

学习骨架、混合与蒙皮可从[动画基础](animation-basics.md)开始。随后对照[本项目的角色作业](animation-runtime.md)和[虚幻中的 AnimBP、UAF 与 Pose Search](unreal-animation.md)。

本文说明 `engine-uaf` 的动画图如何从资源变成骨骼矩阵，以及如何添加、验证和定位动画节点。当前版本在 Rust 里实现了 UAF 运行时的一部分，包括共享图、实例状态、按分支生成任务、姿态栈、局部空间分层混合和批量求值。现有资产沿用 Kimodo 动作库格式。UE 的编辑器、RigVM 字节码和 `.uasset` 不在本次兼容范围内。

从移动和物理追到动画时，先看[角色与刚体排查](operations.md#角色与刚体)。姿态频率、工作量统计和 GPU 蒙皮的关系见[运行时手册](modules/engine-uaf.md#同一个角色的三种更新频率)和[千人实测](engineering-review.md#游戏线程与后台物理)。

## 从哪读起

| 目标 | 入口 |
| --- | --- |
| 调整走跑分界、起跳、落地和受击 | [状态规则](../assets/motion/pose-graphs/locomotion.json) 和 [GraphPlayer](../crates/engine-uaf/src/graph.rs) |
| 修改姿态处理顺序或增加混合分支 | [默认求值图](../assets/motion/pose-graphs/evaluation.json) 和 [图编译、任务生成及执行](../crates/engine-uaf/src/program.rs) |
| 换动作库、设置骨骼映射和分层权重 | [MotionBank 和 SkeletonBankBinding](../crates/engine-uaf/src/motion_bank.rs) |
| 修改 KD 树遍历、候选过滤或续播代价 | [动作检索](../crates/engine-uaf/src/motion_bank/search.rs) · [评分与后备规则](modules/engine-uaf.md#检索候选和续播) |
| 调整惯性化、脚部约束或降频 | [TraitStack 与批量求值](../crates/engine-uaf/src/traits.rs) |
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
| `AG/TraitInterfaces/IUpdate.cpp`，`UpdateGraph` 第 504 行起 | 激活、前置更新、子节点排队、后置更新及事件清理 | 状态更新和姿态频率分开。节点激活依据相邻两次实际求值的访问掩码。当前未实现通用接口继承或事件冒泡 |
| `AG/TraitInterfaces/IEvaluate.cpp`，`EvaluateGraph` 第 113、238 行起 | 遍历层级，在子节点前后生成任务，再交给 VM 处理姿态、曲线和属性 | `Traversal::emit` 生成后序任务，`EvaluationVm` 按序执行。当前栈值只含姿态，根运动另行输出 |
| `AG/Traits/SequencePlayer.cpp`，`OnBecomeRelevant`、`PreUpdate`、`PreEvaluate` | 播放时间由实例保存，采样任务引用选定时间 | `sequence` 使用独立的循环帧时钟，重新激活从第零帧开始。暂未接入同步组、标记或片段通知 |
| `AG/Traits/BlendTwoWay.cpp` 和 `AG/Traits/BlendLayer.cpp` | 根据权重决定子节点是否需要参与，按需生成双姿态或按骨骼混合任务 | `blend` 支持全身和上半身局部旋转。当前没有网格空间旋转混合和常驻更新选项 |
| `AG/EvaluationVM/EvaluationProgram.cpp` 第 20 行起，`AG/EvaluationVM/EvaluationVM.cpp` | 任务顺序执行，VM 用类型化栈传递结果 | Rust 使用枚举任务、当前姿态、临时姿态栈和共享节点缓存，逐工作线程复用 |
| `UAFPoseSearch/Source/UAFPoseSearch/Private/MotionMatchingTrait.cpp`，`PreUpdate` | 动作匹配通过混合栈、姿态历史与时间线接口协作 | 沿用现有特征库、KD 树和 Hermite 惯性化。尚未实现 UE PoseSearch 数据库和全部查询接口 |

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
    D --> E[每个角色更新状态和受击事件]
    E --> F{需要新姿态}
    F -->|是| G[累计时间推进检索和根运动]
    G --> H[按权重遍历图并生成任务]
    H --> I[执行任务并更新当前姿态]
    F -->|否| J[保留已有采样姿态]
    I --> K[关节空间插值]
    J --> K
    K --> L[前向运动学与蒙皮矩阵]
    L --> M[全身 IK 与最终蒙皮]
    M --> N[当前与上次显示的骨骼矩阵进入渲染快照]
```

1. `AgentBehavior` 提交移动意图和可选动作请求。Mover 通过 `TraversalMotion` 向只读动画图选择片段，逐步取适配后的根位移并处理碰撞。物理线程独立计算刚体。
2. `PhysicsAnimFeedback` 包含接地、速度、跳跃、着地、滑铲、冲刺、翻越目标、根运动、地面高度差以及上次完成的冲击反馈。动画工作线程只读 `UafEvalContext`，不访问可变世界或实时物理场景。
3. 在覆盖角色的矩阵前，将上次实际显示的矩阵复制到帧缓冲。按角色准备 `PoseJob`。多种骨架并存时先按骨架分组。工作线程操作互不重叠的 `UafInstance`，复用任务数组、暂存姿态、共享子图缓存、插值姿态和全局矩阵。
4. `TraitStack::update` 对每个已提交的任务推进 `GraphPlayer`。状态改变、受击触发和求值图更换会打断降频。即使本帧不采样，也能处理提交给角色的瞬时事件。完全休眠且没有任务的角色不会自行推进。
5. 到达求值时刻后，把距离上次采样的累计时间交给播放、惯性化和片段时钟。任务生成后才交换历史姿态缓冲，保证动作切换能读取前两次采样的姿态。此次求值的输出写入 `current_pose` 和 `last_root_motion`。
6. 在关节空间插值后做 FK，按动作接触窗运行[全身 IK](../crates/engine-uaf/src/full_body_ik.rs)，再由模型变换与逆绑定生成调色板。降频帧仍可能发生插值和蒙皮。

### 频率与生命周期

默认策略见 `runtime.rs` 的 `pose_interval`。按投影高度估计值选择档位。处于空中、已选中、有扭曲目标或满足运行时其他关键条件的角色优先逐帧更新。受击权重仍大于零、处于落地缓冲或本帧发生状态变化时，工作线程也会要求立即采样。

| 估计投影高度 | 常规姿态求值 | 显示 |
| --- | --- | --- |
| 大于 48 像素 | 每帧 | 当前姿态 |
| 大于 20 且不超过 48 像素 | 目标 30 Hz | 使用相邻两次求值姿态插值 |
| 不超过 20 像素 | 目标 15 Hz | 同上，首次截止时间按实体索引错开 |

`PoseCadence` 在重置时直接使用新姿态。跳帧时累计经过的时间，不补跑多轮姿态任务。切换状态时冻结上一份求值姿态用于过渡。运动向量使用上一份实际显示的骨骼矩阵，这两份历史在插值期间可能不同。瞬移会让渲染侧丢弃旧变换。单纯切换动画图状态会保留可用的上一帧蒙皮数据。

## 资源与编译

默认动作库位于 [assets/motion](../assets/motion/)。本仓库的 `bank.json` 声明 39 个片段、21 根骨骼和 30 Hz 采样率。它们属于当前数据，加载其他库时以其清单为准。

| 文件 | 读取方式与用途 |
| --- | --- |
| `bank.json`、`poses.bin` | 动作片段名称、帧范围、特征、朝向、髋部位置和局部四元数。解析后按样本索引直接访问 |
| `search.json` | 动作匹配的 PCA 和 KD 树搜索数据。指定风格后先从对应样本范围选取候选 |
| `character-profile.json`、`traversal/*.bin` | 帧窗口、根轨迹、障碍匹配参数和四肢接触窗。声明了 `motion` 的动作必须有同名片段。选片和运行时数据布局见[训练场](traversal.md) |
| `pose-graphs/locomotion.json` | 11 个状态各出现一次，最后一个为 `idle`。阈值和持续时间在加载时校验 |
| `pose-graphs/evaluation.json` | 姿态节点和有向链接。缺少此文件时用编译进引擎的默认图。存在但解析失败时报告错误 |
| `pose-graphs/default.json`、`pose-graphs/upper-body.json` | 历史格式示例。当前 VM 读取 `evaluation.json`，不会自动导入旧文件 |

加载入口是 `MotionBank::load_from_dir`。每个动作库持有一个 `AnimationGraph`。其内部共享 `EvaluationGraph`，每个角色独立持有 `GraphPlayer`、动作匹配游标、惯性化残差、脚部锁定、片段时钟、姿态缓冲和调度状态。

编译时先建立名称到整数索引的映射，再解析输入边和片段帧范围。允许向后引用。编译器从根开始检查环路与可达性，并为被多条边引用的子图分配缓存槽。图必须有 1 至 64 个节点。上限来自单个 `u64` 访问掩码，也限制了递归遍历深度。检查还覆盖重名、空名称、缺失输入、无效片段、非法权重、非正播放速率和多份 `foot_ik`。脚部锁定状态目前由每个角色唯一的一对脚共享。

### 节点速查

所有节点都有唯一的 `id` 和 `op`。单输入节点用 `input` 引用另一个节点。根节点输出一份完整姿态。

| 节点 | 输入或参数 | 行为 |
| --- | --- | --- |
| `motion_match` | 无 | 采样动作匹配当前选中的帧对，支持左右镜像。动作检索和根运动只推进一次 |
| `sequence` | `clip`、可选 `rate` | 按清单中的完整片段名绑定。默认速率 1，按动作库帧率循环。首次访问或重新激活从第一帧开始 |
| `previous` | 无 | 使用最近一次状态切换冻结的姿态。没有冻结姿态时读取上一次求值姿态 |
| `inertialize` | `input` | 在残差有效期内应用三次 Hermite 位置和角速度衰减。放在动作匹配之后 |
| `foot_ik` | `input` | 沿世界竖直方向修正髋部，结合地面高度差、受击权重、脚底着地标记和腿长调整屈膝。离地或分支失活时清空锁定 |
| `upper_body` | `input` | 兼容原有上身摆动。由实例的 `upper_body_overlay` 开关控制。独立的上身动作片段使用下述遮罩混合 |
| `traversal` | `input` | 采样跳跃、下落、着地、翻越、攀上、滑铲或冲刺片段。没有动作时才展开普通输入分支 |
| `double_jump` | `input` | 仅在二段跳时按状态经过时间增加腿部弯曲 |
| `blend` | `a`、`b`、`weight`、可选 `mask` | 从 A 插值到 B。全身混合使用髋部线性插值和局部四元数球面插值。上身混合保留 A 的髋部 |
| `hit` | `input` | 在当前姿态上施加随冲量衰减的胸部旋转。可与移动和翻越同时生效 |

`weight` 支持 0 至 1 的常量或以下信号。

- `transition` 取状态切换进度。若有冻结姿态，先把状态时间除以 `blend_s` 并限制到 0 至 1，再按 `u²(3−2u)` 平滑。初始状态直接取 1。
- `hit` 读取受击权重。外来冲量越过阈值时触发，持续接触不会每帧重启。峰值按冲量缩放，前 20% 时间平滑进入，后 80% 恢复。详见[动画运行时](animation-runtime.md)。
- `overlay` 将角色的上身覆盖开关转成 0 或 1。

`mask` 默认是 `full_body`。权重为 0 或 1 时，全身混合只访问一条分支。若为 `upper_body`，有效权重为节点权重乘以动作库的逐骨骼权重。即使节点权重为 1，仍须保留基础姿态的髋部和下身。骨骼名称匹配规则见 `MotionBank::load_from_dir` 中的 `BoneMask::from_substrings`。当前只实现局部旋转混合。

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

默认优先级依次为翻越、着地、二段跳、起跳、下落、跑、走和待机。阈值与时长以 [locomotion.json](../assets/motion/pose-graphs/locomotion.json) 为准。在上升段按当前竖直速度与起跳速度之比确定起跳到顶点的采样位置，在下降段按下落速度确定顶点到着地的采样位置。翻越使用 Mover 的归一化进度。落地时根据前一状态选择翻越或跳跃片段的落地尾段。

具名锚点的 `MotionWarpingStackTrait` 提供普通序列适配。翻越使用 [AnimationGraph 的 TraversalMotion 实现](../crates/engine-uaf/src/traversal.rs)，在固定步内按接近、越沿和落地三个窗口读取同一个片段的根轨迹。各窗口按原始前进进度匹配距离，抬升按原始曲线修正终点。Mover 扫掠后将实际接受的位移放入 `traversal_root`。姿态 VM 保留这份 `last_root_motion` 供诊断，避免再叠加到角色根。参阅[逐步示例](mover.md)。

## 在引擎中调用与扩展

### 调用约定

场景通常通过 [set_locomotion 调用](../scenes/highpass/src/traffic.rs) 将动作库、骨架和 `TraitStack` 注册给 `SceneBuilder`。为角色创建 `UafInstance` 时传入动作库的骨骼数量。绑定目标骨架的关节数可能不同，使用 `SkeletonBankBinding::build` 预先生成映射。

- **引擎批处理**。准备好每个角色的 `PoseJob` 后调用 `evaluate_pose_jobs`。它已经包含状态更新、调度、姿态求值、插值和蒙皮。调用方无需另行调用 `GraphPlayer::advance`。
- **单独测试**。用同一角色和上下文先调用 `stack.update(&ctx, &mut instance)`，再调用 `stack.evaluate(&ctx, &mut instance)`。前者更新状态并返回是否需要即时采样。后者会推进播放游标和片段时间，所以对同一次采样只能调用一次。单独求值不会自动生成蒙皮矩阵。
- **输入所有权**。角色可写状态只属于该角色。共享节点配置不应写入本帧临时数据。要增加新输入时，先在运行时收集只读快照，避免在动画工作线程中查询世界或修改物理对象。

### 添加一个新姿态节点

以增加局部空间的瞄准修正为例。可以沿 [program.rs](../crates/engine-uaf/src/program.rs) 的 `UpperBody` 节点检查以下步骤。

1. 在 `Definition` 中声明序列化字段和输入，在 `Op` 中保存已解析的输入索引。编译阶段检查参数范围，骨骼名应在加载时解析。
2. 在 `EvaluationGraph::compile` 中通过现有的 `child` 解析器登记输入边。遗漏这一步会绕开环路检查和共享节点计数。
3. 在 `Traversal::emit` 中先处理输入，再按瞄准权重决定是否追加修正任务。节点有播放时间等私有状态时，用实例数据保存。若多个节点需要各自的计时器，可以参考 `sequence` 的时钟索引。
4. 增加 `Task` 和执行分支。单输入修正只修改当前姿态。两个输入同时有效时要保证压栈和弹栈匹配。不要把栈里的临时引用存入实例。
5. 测试权重 0、1 和中间值、重复激活、节点被两个父节点共享、两名角色在不同相位运行，以及降频期间出现一次性事件的情形。

当前扩展方式为增加 Rust 枚举分支并重新编译引擎。已有节点的组合和连线可直接改 JSON。

## 诊断与回归

`instance.last_evaluation` 记录最近一次完成的姿态求值，降频跳过的帧保留上一份统计。比较 `revision` 可以判断结果是否更新。用 `bank.graph.evaluation().active_nodes(stats.active)` 将访问掩码转换成节点名。该迭代器按声明顺序返回名称。

| 字段 | 含义 |
| --- | --- |
| `active`、`newly_relevant` | 本次遍历访问的节点，以及相对上次求值新增的节点。仅透传输入的修正节点也属于已访问节点 |
| `task_count` | 实际执行的任务数，包含混合、压栈、缓存和恢复操作 |
| `samples` | 动作匹配姿态、序列和翻越类片段的实际取样次数。读取冻结姿态不计入，平均值可能低于 1 |
| `cache_hits` | 本次求值中从共享子图缓存恢复姿态的次数。默认图没有扇出，因此为零 |
| `blend_depth` | 计算第二个输入时仍留在临时栈上的姿态峰值数量 |

在仓库根目录运行以下命令。基准需要支持当前渲染后端的 Vulkan 设备和场景资产。

```powershell
cargo test --locked -p engine-uaf -p engine-runtime -p scene-highpass
cargo clippy --workspace --all-targets --locked -- -D warnings
cargo build --release --locked -p citadel-studio
$exe = ".\target\release\citadel-studio.exe"
& $exe --scene highpass --npcs 1 --benchmark 600 --gpu-profile target/solo.csv --gpu-overlap
& $exe --scene highpass --npcs 36 --benchmark 600 --gpu-profile target/crowd.csv --gpu-overlap
& $exe --scene highpass --npcs 240 --shadows vsm --benchmark 300 --gpu-profile target/dense.csv --gpu-overlap
```

使用 `Animation actors` 检查进入过各个状态的不同角色数。场景规模和镜头路径都会改变实际激活数。`AgentPolicy.max_pose_hz` 可单独限制非关键姿态的频率。骨骼物理读取未混合的源姿态，驱动约束后只修改显示矩阵，上一帧的显示姿态另行保存。详见[实机回归](highpass.md)。

### 常见问题

| 现象 | 优先检查 |
| --- | --- |
| 一直播放走跑，翻越没有姿态 | 查 `TraversalProbe`、片段标识、`TraversalPose.phase`、动作库中的 `motion` 数据，以及根节点能否到达 `traversal` |
| 角色连续受击但动作只触发一次 | 检查冲量是否回落到阈值以下。当前使用上升沿，持续压力只产生一次触发 |
| 切换图后上身动作没有出现 | 检查 `upper_body_overlay`、`clip` 完整名称、骨骼名称映射和实际权重。查看 `newly_relevant` 判断独立序列是否启动 |
| 自定义图每帧执行了两次相同采样 | 检查是否声明了两个独立节点。同一个节点 ID 被多个父节点引用才会复用结果 |
| 曲线或附件无法随动作变化 | 当前姿态值只有髋部和局部旋转。附件由运行时骨骼挂点系统更新，通用曲线和属性通道尚未接入 |
| 远处角色出现卡顿或拖影 | 对照检查 `revision`、更新档位、`current_pose`、插值后的矩阵和前帧矩阵。先确认是采样、蒙皮还是渲染历史问题 |

## 后续对齐顺序

1. **时间线与同步**。为序列增加循环模式、步态标记和同步组。验收时在走跑之间反复切换，测量接地脚的漂移。
2. **事件与曲线**。按本次跨越的时间区间派发通知，跨循环和低频步进时保证事件既不漏发也不重复，再把曲线与属性加入姿态混合。
3. **动作检索与混合栈**。按实例记录姿态历史、候选代价和自然续播代价，为动作中断、重新匹配和多层叠加建立独立测试。
4. **骨架 LOD 与工具链**。建立关节子集、父骨骼闭包和挂点保留规则，在大规模角色场景评估实际蒙皮成本。随后再扩充节点注册、图调试和可视化编辑。

本阶段没有实现 UE 的通用 Trait 接口查询、RigVM 编译器、同步组、完整通知系统、通用曲线属性栈或编辑器。以上项目是后续路线，现有场景只依赖本文已列出的运行时功能。
