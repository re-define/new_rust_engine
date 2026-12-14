# 引擎时钟，现状和统一方案

[架构](architecture.md#三个时钟) · [物理](physics.md) · [姿态节拍](animation-runtime.md#三种时钟) · [ECS 评审](ecs-review.md)

**建议统一时间输入、固定步规划、时间戳和暂停规则。** 物理与活动角色可共享 60 Hz 步号，动画按重要性决定何时采样，渲染保留自己的显示序号和历史时间。GPU 完成时间线继续管理资源安全。以下先描述当前代码，再给出设计。提到的 `FrameTime`、`StepPlan` 和新接口都是建议，尚未接入运行时。

## 现在有哪些时间来源

| 位置 | 输入和处理 | 可观察后果 |
| --- | --- | --- |
| [交互](../apps/citadel-studio/src/interactive.rs) | 首帧 1/60 s，随后以 `Instant` 求帧间隔，截到 0.0001～0.05 s | 交互入口已经截掉长卡顿，无法从运行时收到的数值还原全部墙钟时间 |
| [基准](../apps/citadel-studio/src/benchmark.rs)、[系统图](../apps/citadel-studio/src/graphs.rs) | 固定传入 1/60 s。基准巡游位置按帧序号除以总帧数采样 | 240 FPS 的基准也只给每帧 1/60 s 逻辑时间。改变总帧数会改变每步巡游距离 |
| [离屏捕获](../apps/citadel-studio/src/capture.rs) | 闪烁审计使用 1/30 s，录像传入 1/fps，录像预热给 0 | 零时间仍可推进帧序号、资源上传、结构提交和显示历史 |
| [Runtime](../crates/engine-runtime/src/runtime.rs) | `step_frame` 先递增 `frame_index`，再把传入的 `dt` 累加到 `f32 elapsed_s` | 角色和风动可看到更新后的累计时间。长期运行需要评估单精度分辨率 |
| [World 固定阶段](../crates/engine-runtime/src/runtime/graph.rs) | 有 `FixedSimulation` 系统才推进 `FixedClock`。把秒乘 60，保留小数，最多执行 4 个整步 | 同帧子步共享 `ctx.frame`，只有 `dt` 改成 1/60。超过 4 的整步被丢弃 |
| [物理线程](../crates/engine-physics/src/thread.rs) | 独立 `SimulationClock` 先把每次输入截到 0～0.05 s，累积步数最多为 4，再补极小容差取整 | 输出带本批步数和插值系数，游戏侧按提交帧识别查询来源 |
| [Mover](../crates/engine-mover/src/mover.rs) | 每个实例有自己的 `SimulationClock`，只在安排实际移动时推进 | 等待支撑或休眠时本地余量可能与全局不同。激活不能重放整个离线时段 |
| [动画](../crates/engine-uaf/src/traits.rs)和[背景行为](../crates/engine-runtime/src/simulation/agents.rs) | 姿态节拍保留累计时间和下次截止时间。背景行为共用至少 0.25 s 的累计门限 | 有些帧只插值，事件可以提前求值。背景回调会一起触发 |
| [场景昼夜](../scenes/shared/src/lib.rs) | `SceneClock` 根据周期把经过秒数映射到小时，也支持指定小时 | 暂停昼夜和暂停角色是不同操作。具体昼夜周期属于场景 |
| [GPU 视图](../crates/engine-render-core/src/gpu_scene/systems.rs)和[后处理](../crates/render-post/src/lib.rs) | GPU 相机带 `cam.time_s`，位移时间差取相邻渲染时间之差，镜头切换时置零。部分后处理把快照 dt 限制为 0.0001～0.1 s | 传入 0 不能自动保证所有视觉状态冻结。暂停和清历史要分别表达 |

## 三个能复现差异的例子

**长帧入口。** 假设直接调用 `step_frame`，两个累计器初始余量都是零，World 注册了固定系统，Mover 全程活动。下表每行独立计算，忽略浮点微小误差。

| 传入 dt | World 固定步 | 物理与单个活动 Mover 各自步数 | Runtime 累计时间增量 |
| --- | ---: | ---: | ---: |
| 1/120 s | 0 | 0 | 8.33 ms |
| 1/30 s | 2 | 2 | 33.33 ms |
| 50 ms | 3 | 3 | 50 ms |
| 100 ms | 4 | 3 | 100 ms |
| 0 | 0 | 0 | 0 |

100 ms 是直接调用或低帧率离线输入示例。交互入口会先截到 50 ms。若以 10 FPS 录制并直接给每帧 0.1 s，现有子系统会消费不同长度的时间。完整离线模式需要拆成足够多的逻辑步，不能静默丢掉剩余步数。

**同帧的两个采样时刻。** [交互入口](../apps/citadel-studio/src/interactive.rs)和[基准入口](../apps/citadel-studio/src/benchmark.rs)在调用 `step_frame` 前将旧 `engine.elapsed_s` 传给 [make_camera](../apps/citadel-studio/src/camera.rs)。之后 Runtime 才累加 dt，[风动调色板](../crates/engine-runtime/src/runtime/animation.rs)读取新时间。首帧从 0 开始、dt 为 1/60 时，镜头时间为 0，风动时间约为 0.01667 s。两者可以有意选用不同时间，但应明确分别取帧首、帧尾还是显示时间。这个差异本身无法证明存在可见闪烁。

**共用步长也不等于同步结果。** 如果本帧安排三个 Mover 子步，当前实现仍然从同一份已完成查询读取碰撞。[物理提交](../crates/engine-runtime/src/runtime/physics.rs)收到一批运动学目标，后台再分步逼近目标。统一步号能解决推进量不一致，不能让第三步自动看到第二步的刚体结果。需要逐步接触反馈的局部玩法可以另外评估同步小步或预测与校正，其等待成本要单独测量。

## 从 UE 借鉴什么

本地 `e9e1a53c0` 的 `Engine/Source/Runtime/Engine/Private/LevelTick.cpp` 1587～1614 保存真实时间增量，再应用世界时间缩放与修正，并区分暂停时仍推进的累计量和游戏时间。`Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Framework/PhysicsSolverBase.cpp` 586～650 对固定异步步长、变步拆分和刷新分别处理。`ChaosMarshallingManager.cpp` 还会记录外部提交和内部步号。参阅[求解时间线](unreal-physics.md#第三遍时间和数据如何穿过线程)及 [Epic 的 Tick 顺序](https://dev.epicgames.com/documentation/en-us/unreal-engine/actor-ticking-in-unreal-engine)。

值得借用的是可追溯的时间来源和跨线程交接。World 仍然可以用一份固定步计划。求解器内部如需更小子步，应在外部固定步内细分，并保证总时长相同。

## 建议的数据接口

```text
FrameTime
  frame_id                        本次引擎帧的单调序号
  real_dt                         原始墙钟间隔，仅用于输入、遥测和真实预算
  game_start, game_end            经过暂停、缩放和策略后的逻辑秒数，f64
  step_plan                       本帧唯一的模拟步计划
  render_time, previous_render_time  这一帧与上一显示帧的采样时刻
  history_epoch                   跳时、重置或切世界时改变
  mode                            interactive / benchmark / offline / warmup / paused / single_step

StepPlan
  first_step, step_count          第一个待执行步号和步数
  fixed_dt, alpha                 固定间隔和剩余比例
  dropped_time, carried_time      明确丢弃或仍欠下的时间

PhysicsStamp
  submission_frame, last_completed_step, sim_time, origin_revision
```

`frame_id` 和 `step_id` 用独立 `u64`。例如上一轮结束于 420 步，本轮 `first_step = 421, step_count = 2`，则执行 421、422。零步仍可提交增删和传送，结果可以有新的提交帧但相同的最后步号。显示插值应取**已收回的姿态对**及其时间，不能把新计划的 `alpha` 套到尚未返回的物理状态。

### 谁负责推进

1. 应用入口只决定采样来源和模式。先生成 `FrameTime` 再采样相机、昼夜和系统上下文。真实间隔先校验有限且非负。固定回放采用有理帧率或整数刻度，避免长期累加单精度误差。
2. World 在帧首只计算一次计划，阶段内逐步传 `step_id`。Mover 消费相同步区间。休眠角色恢复时对齐当前步号、重置局部历史，明确是否保留一次性输入。零步缓存按键边沿，多步不能重复消费。
3. 物理线程接收封好的计划和命令，使用已有 `PhysicsBackend::advance(inputs, fixed_dt, steps)`。删除重复累计前，先并行记录旧计划和新计划的差异。每次回传附带 `PhysicsStamp`，区分查询年龄和线程等待。
4. 姿态求值按角色保留上次采样时间和截止时间，使用经过的逻辑秒数。重要事件可以提前采样。帧内多步的起跳、落地和受击需要事件序号，避免最后状态覆盖早先边沿。渲染沿用前一次真正显示的调色板。
5. 流送的预取速度按视点时间估算，提交时间预算用单调墙钟。暂停时自由镜头仍能请求代理，禁止用接近零的模拟 dt 推断镜头速度。GPU 资源退休检查 Vulkan 已完成时间线。ECS 变更 tick 继续表示写入顺序，任何时间缩放都不能改动这两种计数。

### 各模式的建议契约

| 模式 | 模拟和事件 | 显示与流送 |
| --- | --- | --- |
| 交互 | 先维持 50 ms 兼容上限，统一记录舍弃时间。大卡顿只运行允许的整步 | 显示插值，后台读取和资源回收照常进行 |
| 暂停 | 不累积恢复后要补的游戏时间，允许零步结构同步 | UI 和自由相机可继续，按选项冻结视觉时间、抖动和历史 |
| 单步 | 不受实时帧率影响，恰好推进一个固定步并等待对应结果后再检查 | 调试显示最新步，防止把上一轮结果误判为单步无效 |
| 基准 | 显式固定输入和轨迹长度，保留当前吞吐测试模式 | 分开记录模拟时间和实际墙钟时间 |
| 录像 | 按输出时间戳推进所有到期步，不丢逻辑时间。24 FPS 配 60 Hz 时平均每帧 2.5 步 | 输出按指定时间采样，预热阶段独立处理 |
| 预热与跳时 | 预热推进资源，不推进游戏。跳时需从确定的状态恢复，禁止直接送负 dt | 跳时时清掉不连续的姿态、位移和时域历史，用新 epoch 拒绝旧结果 |

## 落地顺序与验收

- **第一阶段**只加可观测字段。输出帧序号、三个旧时钟各自步数、最大差、查询来源、渲染采样时间和丢弃时间。验证旧画面及基准不变。
- **第二阶段**把纯时间规划放在 `engine-core`，由 `engine-runtime` 持有可变状态，系统读不可变计划。兼容测试通过后移除 World、物理线程和活动 Mover 的重复整步累计。
- **第三阶段**接入 UAF 截止时间、昼夜、GPU 视图、录像和重置。策略仍由场景选择。单独保留墙钟、资源退休和编辑器操作路径。

验收时每组从零余量启动。连续 120 个 1/120 s 输入应推进 60 步，24 个 1/24 s 离线输入也应推进 60 步。暂停 300 帧后恢复不能补跑 300 帧。100 ms 交互输入在建议兼容策略下接纳 50 ms 并明确记录剩余 50 ms。10 FPS 录像每帧推进 6 步。零步提交一次跳跃、下一帧跑两步时只能起跳一次。模拟线程故意延后一轮时查询步号不得超前。传送后第一张图不得沿用旧姿态历史。

这些是拟议的联合测试。现有单模块回归可从 `fixed_clock_preserves_fraction_and_limits_catchup`、`interpolation_uses_final_substep_and_resets_on_teleport` 和 `cadence_preserves_elapsed_time_and_interrupts_without_lag` 开始。
