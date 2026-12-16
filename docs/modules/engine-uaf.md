# engine-uaf · 动画图编译、检索与姿态执行

[运行手册索引](../modules.md) · [包清单](../../crates/engine-uaf/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

[动画入门](../animation-basics.md) · [角色作业与姿态发布](../animation-runtime.md) · [虚幻动画源码](../unreal-animation.md)

## 输入与输出

输入为共享 `MotionBank`、骨架绑定、每个角色的 `UafInstance` 和本帧移动与物理反馈。输出为当前姿态、蒙皮矩阵、根运动结果与求值统计。图结构和节点示例见[UAF 手册](../uaf.md)。

共享数据来自 [`engine_core::motion`](../../crates/engine-core/src/motion.rs)。`AnimationGraph` 实现 `TraversalMotion`，按代价提议路径并接受调用方的准入回调。运行时传入轨迹和接触结果。编译动画库时无需 Mover 或物理求解器，[端到端翻越测试](../../crates/engine-uaf/tests/traversal.rs)仍会使用它们。

## 执行顺序

1. 加载动作库时读取骨骼名称、动作片段、姿态样本和检索索引。`SkeletonBankBinding` 预计算目标骨架映射和绑定姿态。资源版本变化时重新建立绑定。
2. [图编译](../../crates/engine-uaf/src/program/compiler.rs)绑定拓扑、遮罩、序列、[扩展 Trait](../../crates/engine-uaf/src/program/registry.rs) 和状态区间。[Update](../../crates/engine-uaf/src/program/update.rs) 先选状态，再按根到叶顺序合并贡献。走跑被完全遮盖时不检索。有贡献的序列在[时间线](../../crates/engine-uaf/src/program/timeline.rs)上同步相位并发事件。
3. [Evaluate](../../crates/engine-uaf/src/program/vm.rs) 只在到期或强制刷新时采样、分层、混合和修正。共享子图只算一次。单独重复调用 Evaluate 保留上次结果，所有时钟和根运动都在 Update 推进。
4. [evaluate_pose_jobs](../../crates/engine-uaf/src/traits/presentation.rs) 对所有已提交的角色做显示插值、FK、接触 IK 和蒙皮。切换、冲击和着地等条件可提前求值。运行时按实体顺序归并 `AnimationEvents`，再叠加骨骼物理。详见[同步和通知示例](../uaf.md#步态同步分层和通知)。

活动与降频角色按槽号进入姿态任务。低频图求值间的帧仍更新状态和插值。当前和上一帧的蒙皮切片通过[分页索引](engine-render-core.md)查找，同一角色的各外观部件引用相同切片。未拿到首次有效姿态的远处角色可以补一次显示姿态，之后复用最后的调色板。详见[角色活动集合](../world-ecs.md)。

## 运行时任务的数据来源

`UafInstance` 属于 World 原型页，`AgentActivity` 决定本轮需要处理哪些实体。`NpcMover` 写入运动结果后，[EvaluateAnimation](../../crates/engine-runtime/src/runtime/animation.rs)按稳定工作表借用实例，处理冷启动、动作切换、扭曲目标及缓存。`PhysicalPose` 再按权重叠加刚体结果。显示蒙皮切片由 `SkinComponent` 指定的姿态源共享。运行时系统图控制先后依赖，单个角色的姿态程序仍根据图节点决定本次实际工作量。

## 翻越的两次取样

1. 在 Mover 作业中只读 [AnimationGraph 的候选表](../../crates/engine-uaf/src/traversal.rs)。利用碰撞高度、厚度、进入速度和落点距离打分。候选必须先通过整段路径的胶囊预检。运行中按固定步取出位置和偏航，按三个区段匹配实际障碍。每步返回的是累计轨迹上的点，Mover 扣除已经走过的距离后再碰撞。
2. 在姿态作业中以相同 `clip_id` 和相位取骨骼通道，并将已执行的根增量原样发布。`TraversalPose::new` 把接触目标转入显示根局部空间。插值和正向运动学之后，[FullBodyRig](../../crates/engine-uaf/src/full_body_ik.rs) 先联合调整骨盆和脊柱，再解双臂、双腿，最后统一生成蒙皮矩阵。`ContactReport` 保存右掌、左掌、右脚和左脚的权重及求解前后距离。

改片段和同步窗口见[动作资产](../mover.md#动作资产)，验证运动轨迹见[跟拍集成测试](../../apps/citadel-studio/src/capture/tests/dispatch.rs)及[自动跨越测试](../../crates/engine-uaf/tests/traversal.rs)。

## 同一个角色的三种更新频率

| 工作 | 负责模块 | 可以省掉的工作 |
| --- | --- | --- |
| 移动和事件 | [控制器执行](../../crates/engine-runtime/src/runtime/movement.rs) | 活动和支撑状态决定是否前进。降低姿态求值频率不会自动减少扫掠次数 |
| 动画图求值 | `UafInstance` 与 [姿态作业](../../crates/engine-runtime/src/runtime/animation.rs) | 根据角色重要性、片段和状态决定本次是否采样和混合 |
| 显示与运动历史 | `PhysicalPose`、快照与 GPU 蒙皮 | 可复用已有姿态或共用骨骼切片。渲染仍要处理可见几何和上一显示姿态 |

[基础频率](../../crates/engine-runtime/src/runtime.rs)按 `屏高 / tan(垂直视场角 / 2) / 距离` 估算重要性。大于 48 时允许每帧求值，大于 20 且不超过 48 时取 30 Hz，否则取 15 Hz。场景策略还可限制最高频率。选中、存在扭曲目标、离地、滑铲、冲刺或冲量大于 2 时会触发关键路径。切换片段和命中事件还可能打断原定间隔。

例如 Afterlight 可通过 `--npcs 1150` 分配全城路线，求值预算只消耗在本帧需要姿态的实体上。可见网格数、图求值次数和光追蒙皮量分属三个指标。先比较 `Agent sets` 和 `UAF`，再读 `UAF VM` 的任务数、采样数、缓存命中和混合深度。对照 `cadence_preserves_elapsed_time_and_interrupts_without_lag` 检查降频后的时间推进，改图时用 `shared_subgraph_is_sampled_once_and_blended_on_the_pose_stack` 验证共享分支。

## 检索候选和续播

[PoseHistory](../../crates/engine-uaf/src/history.rs) 保存四个时刻的关节矩阵和安装旋转。检索发生时才从最近两次有效姿态提取左右脚的髋部相对位置和速度。相隔超过 0.25 秒、关节缺失或历史不足时复用库内样本特征。阶段可选 `evaluated`、`post_ik` 和 `published`。实际关节历史和避免近期重复选片的 `reselect_history` 用途不同。

[动作库](../../crates/engine-uaf/src/motion_bank.rs)管理片段、样本和骨架绑定。[PcaKdTree](../../crates/engine-uaf/src/motion_bank/search.rs) 的 `query` 和 `query_filtered` 共用一次树遍历。先用 6 维投影的包围盒下界剪枝，命中叶节点后用 24 维原始特征的加权平方距离评分。续播偏置从当前样本的代价中扣除，结果最低为 0。只有严格更低的代价才替换当前候选，因此相同代价下的遍历顺序会影响动作选择。

带过滤的查询可以限定片段范围、要求片段剩余长度足够并排除给定索引前后 28 个样本。非续播候选落在最近选择记录前后 10 个样本内时加 1.5 分。当前样本不合格时，以允许范围起点或索引 0 为后备。非空树中所有候选都被排除时保留后备索引和 `f32::MAX` 代价。修改筛选策略时运行 `search_respects_bias_history_filters_and_tie_order`。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md)（仅测试）、[engine-physics](engine-physics.md)（仅测试） |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md) |

[graph.rs](../../crates/engine-uaf/src/graph.rs) · [program.rs](../../crates/engine-uaf/src/program.rs) · [motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs) · [traits.rs](../../crates/engine-uaf/src/traits.rs) · [traversal.rs](../../crates/engine-uaf/src/traversal.rs) · [warping.rs](../../crates/engine-uaf/src/warping.rs)

[TraitStack](../../crates/engine-uaf/src/traits.rs) 保存匹配、惯性化和根运动配置。播放时钟、转场时间和脚锁分属各自的实例。[匹配器](../../crates/engine-uaf/src/traits/matching.rs)与触地通知使用同一个帧步长，转场在切换时锁定时长。[姿态修正](../../crates/engine-uaf/src/traits/modifiers.rs)只改变当前姿态。单个角色和批量作业共用线程本地的临时姿态与虚拟机。旧接口迁移见 [UAF 调用约定](../uaf.md#rust-调用方迁移)。

## 排查和验证

排查抖动时同时看活动节点、求值 revision、上一帧显示矩阵和根变换。重用前一姿态属于正常降频。骨架关节数变化时，前一矩阵切片不能继续用于重投影。

检查 `last_evaluation` 中的 task_count、samples 和 cache_hits。搭配 `--npcs 1` 与 `--npcs 240` 观察求值频率、关键状态唤醒和蒙皮时间。图测试覆盖分层混合和共享子图。

```powershell
cargo test --locked -p engine-uaf
```
