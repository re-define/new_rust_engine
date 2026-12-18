# engine-uaf · 一张动画图怎样驱动不同节奏的角色

[模块索引](../modules.md) · [包清单](../../crates/engine-uaf/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [物理与动画的时序](../animation-physics-sync.md)

看一个送货员从慢走变为奔跑，再扶着护栏翻过去。行走时系统要选下一段步态，越过栏杆时要保证手掌接触，远处的角色还要减少骨骼采样。把这三件事拆开，才能解释为什么有些帧足音正常触发，动画图却没有重新采样任何骨骼。

这里的 UAF 是本工程的动画运行时。学习动作片段、局部姿态、正向运动学和逆向运动学可先读 [动画基础](../animation-basics.md)。图配置和扩展接口见 [UAF 专题](../uaf.md)，对照阅读见 [虚幻动画源码导读](../unreal-animation.md)。

## 加载时先分清谁能共享

- [MotionBank](../../crates/engine-uaf/src/motion_bank.rs#L233) 保存一套动作样本、片段范围、特征索引和动画图。[AnimationGraph](../../crates/engine-uaf/src/graph.rs#L163) 持有状态规则、动作和求值程序。多个角色可以读同一份。
- [SkeletonBankBinding](../../crates/engine-uaf/src/motion_bank.rs#L15) 解决“库里的第几个关节对应模型的哪块骨头”。绑定时准备关节映射、初始局部变换、骨长和可用的 IK 链。不同模型即使播放同一段动作，骨架绑定也可能不同。
- [UafInstance](../../crates/engine-uaf/src/traits.rs#L78) 留在角色身上，保存样本与小数相位、状态机、序列时钟、图节点的独立内存、姿态历史、足锁与蒙皮结果。共享一张图的两人可以处在不同步态。
- [PoseWorker](../../crates/engine-uaf/src/traits/presentation.rs#L121) 保存工作线程临时使用的姿态栈和混合缓冲。切换线程不会改变角色的播放进度。

[编译器](../../crates/engine-uaf/src/program/compiler.rs#L94) 把节点名、输入连线、遮罩、序列和扩展 Trait 解析为可执行图。未知引用、环和不可达节点会在装载时暴露。假设“上身举物”和“普通走路”都用同一份走路姿态，编译器可以给共享结果预留缓存槽。手臂遮罩全为零时，举物分支可以省掉。遮罩只盖住上身时，即使举物权重已满，腿仍要读下层。

## 同一个角色的三种更新频率

```mermaid
flowchart TD
  A["固定步移动与物理反馈"] --> B["收集本帧姿态作业"]
  B --> C["Update 推进状态、相位与事件"]
  C --> D{"求值到期或需要刷新"}
  D -->|是| E["Evaluate 采样当前姿态"]
  D -->|否| F["使用保留的姿态对"]
  E --> G["关节插值与正向运动学"]
  F --> G
  G --> H["手脚接触、蒙皮与发布"]
```

1. [角色移动](engine-mover.md) 按固定步推进。一次显示帧里可能走多步，也可能只缓存输入。活动范围和支撑就绪决定角色能否继续走。
2. [运行时组装 PoseJob](../../crates/engine-runtime/src/runtime/animation.rs#L137)，给每个入选角色传入运动、冲击、轨迹、动作库和求值间隔。[工作线程](../../crates/engine-uaf/src/traits/presentation.rs#L159) 先执行 Update。只在周期到达或需要刷新时执行 Evaluate。状态切换、落地、受击及其结束、重置与骨架尺寸变化会打破原有节奏。
3. 对已提交的姿态作业，显示路径每次都可使用最近两份骨骼姿态继续插值、解接触、生成蒙皮矩阵。没有进入作业的休眠角色另由运行时处理。减少 Evaluate 次数不会自动省掉胶囊扫掠、全部蒙皮或可见网格绘制。

[PoseCadence](../../crates/engine-uaf/src/traits/presentation.rs) 用角色编号把首次截止时间分到整个更新周期，并将跳过的求值时间积累起来。到期后用真实累计间隔采样。若简单丢弃未求值帧的时间，远处角色会像在慢放。

## Update 怎样确定这一帧发生了什么

[GraphPlayer](../../crates/engine-uaf/src/graph.rs#L174) 先结合移动速度、是否离地、跳跃、滑铲和翻越信号选择状态，记录过渡所需的源姿态。受击还要分辨新的冲击和持续接触。物理模拟本帧可能没走步，缺少新样本时不能假定刚发生了一次接触结束。

[贡献传播](../../crates/engine-uaf/src/program/update.rs#L6) 从根节点向输入端传播权重。多条路径读同一个节点时，先合并来自父节点的贡献，再决定它是否活跃。完整覆盖的下层可以停掉代价较高的检索。对比上次活跃集合，[扩展节点](../../crates/engine-uaf/src/program/registry.rs#L17) 才知道何时进入、更新和退出，重新绑定也要释放旧状态。

[同步组与通知](../../crates/engine-uaf/src/program/timeline.rs) 优先选择还在播放的序列，再按优先级、贡献、原领播者和声明次序选出领播序列。假设走和跑的左脚落地时刻不同，跟播序列映射的是相邻标记之间的进度，直接复制秒数会错脚。只有领播者负责组内事件，检查的是上次端点之后直到本次端点的整个区间。即使跨循环或跳过了骨骼采样，也有机会正确发出落脚和窗口开闭通知。单次序列到达末帧时交付一次结束事件，之后维持末帧。只有循环序列会跨接缝。各来源的通知按帧内时间排序，再赋予角色内递增序号。

## 检索候选和续播

送货员向右转时，最合适的样本既要指向右侧，又要接得上现在支撑身体的那只脚。[构造查询](../../crates/engine-uaf/src/traits/matching.rs#L57) 从当前样本的特征出发，用 Mover 的局部预测覆盖未来位置与朝向，用 [姿态历史](../../crates/engine-uaf/src/history.rs) 覆盖髋部相对的双脚位置和速度。历史不够、时间跨度不可靠或骨架缺少对应关节时，脚部特征沿用库中样本。镜像角色还要交换左右并反射坐标。

[PCA 与 KD 树](../../crates/engine-uaf/src/motion_bank/search.rs#L84) 先在降维空间估计一整片候选可能达到的最近距离，跳过无法改善当前结果的分支，再用完整特征计算候选代价。查询策略可以限制动作家族、片段剩余时间、排除邻近帧，并对最近选过的姿态加代价。所有候选都被筛掉时返回空结果。没有配置索引时允许按风格播放，已配置的文件损坏则在加载时报告路径和原因。用 [MotionDecision](../uaf.md#诊断与回归) 将检索结果、候选代价与实际换片原因分开读。

[播放策略](../../crates/engine-uaf/src/traits/matching.rs#L102) 让循环步态跨尾帧时保留小数相位。指定风格时先在可用片段里错开起步相位，再根据风格变化或片段结尾重新选择。自由检索需要等冷却和最短续播时间，最佳结果仍在当前片段内时可以继续播。完全被遮住的行走分支可推进时间而跳过搜索。发生切换时，[惯性过渡](../../crates/engine-uaf/src/traits/matching.rs#L284) 记录新旧姿态的位置、旋转与速度差，随后衰减这部分残差，减少膝盖突然反折或髋部跳动。

## 翻越为何读两次同一个片段

**第一次为脚底求路径。** Mover 得到障碍高度、厚度、入场速度和落点后，[动作选择](../../crates/engine-uaf/src/traversal.rs#L215) 在同类片段内按代价从低到高提出候选，每次请 Mover 做整段碰撞预检。[根运动变形](../../crates/engine-uaf/src/traversal.rs#L149) 以两个动作标记切开接近、越障和落地三段。前进距离按原始根曲线重新映射，竖向校正分段摊开，保留腾起弧线。已经选中的路径仍要交给固定步碰撞处理。

**第二次为身体求姿态。** [把接触点变换到显示根局部空间](../../crates/engine-runtime/src/runtime/movement.rs#L239) 后，图按同一个片段编号和相位采样骨骼。[根运动出口](../../crates/engine-uaf/src/program/update.rs#L162) 直接采用 Mover 已执行的翻越增量。普通移动的 [目标窗口修正](../../crates/engine-uaf/src/warping.rs#L75) 不会再给这段翻越追加一次根位移。

## Evaluate 怎样把关节交给网格

[求值虚拟机](../../crates/engine-uaf/src/program/vm.rs#L112) 根据活跃分支生成当前任务，采样片段，用姿态栈保留下层，按遮罩逐骨混合上层。共享子图第一次执行后缓存，再次用到时恢复。图未绑定或同一更新版本已经完成求值时不会重复推进。

随后 [显示处理](../../crates/engine-uaf/src/traits/presentation.rs#L193) 在关节空间插值，沿父子关系计算模型空间变换。普通落脚可用世界锚点锁住支撑脚。翻越时 [全身 IK](../../crates/engine-uaf/src/full_body_ik.rs#L252) 按手脚接触窗口建立目标，将够不到目标的误差分给骨盆和脊柱，再解各条肢体链。最终骨骼变换与逆绑定变换组合为网格可用的蒙皮矩阵。

[骨架 LOD](../uaf.md#骨架-lod-和蒙皮索引)独立于求值频率。场景角色按共享骨架合并网格权重、挂点和约束。工作线程只为保留关节及父链做显示插值和 FK，未使用分支继承最近保留祖先的蒙皮变换。切换读取需求时仍保持网格和挂点约定的原下标。

[历史范围](../uaf.md#姿态历史如何进入检索)与记录点分别控制写入内容和采集时机。内置检索只读髋与双踝的位置。没有索引且没有其他读取者时不写历史，也不会影响渲染用的上一帧骨骼切片。`Evaluated` 记录接触修正之前的模型姿态，`PostIk` 包含修正，`Published` 还允许 [运行时发布](../../crates/engine-runtime/src/runtime/animation.rs) 用物理覆盖后的结果替换本次记录。若对接手掌正确、切回走路时脚却跳动，先确认检索读取的是哪一层历史。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md) |
| 仅测试时依赖 | [engine-mover](engine-mover.md)、[engine-physics](engine-physics.md) |

## 验证

从 [共享子图](../../crates/engine-uaf/src/program/tests.rs#L107)、[跨帧通知](../../crates/engine-uaf/src/program/tests.rs#L666)、[低频角色受击](../../crates/engine-uaf/src/program/tests.rs#L226) 和 [临时障碍与落点卸载](../../crates/engine-uaf/tests/traversal.rs#L258) 四个测试入手。

```powershell
cargo test --locked -p engine-uaf
```

调试时按顺序看 `last_update` 的版本与活跃分支、通知队列、`last_evaluation` 的采样和缓存命中、最后发布的骨骼切片。版本在前进而采样数没增加时，先确认是否到了求值时刻。已经有新姿态但屏幕仍显示旧动作时，继续查 [姿态发布](engine-runtime.md) 与 [快照提取](engine-world.md)。
