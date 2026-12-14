# 统一引擎时钟与固定步执行

[架构](architecture.md#帧时间与模拟步) · [物理](physics.md) · [动画节拍](animation-runtime.md#三种时钟) · [ECS 评审](ecs-review.md)

**每个 World 只有一处计算本帧应跑多少个固定步。** [EngineClock](../crates/engine-core/src/time.rs) 归 [EngineRuntime](../crates/engine-runtime/src/runtime.rs) 持有。World 固定系统、已激活且支撑就绪的 Mover 和物理后端消费同一份 `StepPlan`。动画仍可降频，渲染仍可插值，流送仍可在暂停时处理请求。

## 先用一个例子理解三种数字

游戏帧像提交单，步号像完成的计算次数。显示器刷新 120 次，60 Hz 模拟只需推进 60 步。第 1 帧可以提交一次新碰撞体，物理在零步内就能刷新查询。第 2 帧把两帧积攒的时间合成一个整步。查询的**提交帧**变了两次，**模拟步号**只变了一次，GPU 还有自己的**完成时间线**。

在 Studio 里按 `P` 暂停或恢复，按 `N` 运行一个 1/60 秒的模拟步并保持暂停。顶部显示暂停状态和最后步号。暂停时可继续移动自由相机。观察同一个 NPC，记录角色脚底、平台与查询的步号。按 N 后应有一个新步，随后再等几十帧也不会继续下落。

## 一帧从哪里得到时间

```mermaid
flowchart TD
    A[交互墙钟、基准或录像帧率] --> B[FrameInput 确定接纳时间]
    B --> V[视点控制与流送预测]
    B --> L[场景昼夜]
    B --> C[EngineClock 只累计一次]
    C --> F[FrameTime 帧号、逻辑时间、历史起点]
    F --> P[StepPlan 步号范围与显示权重]
    P --> W[FixedSimulation 每步调用]
    P --> M[Mover 逐步积分]
    P --> S[物理线程按批推进]
    S --> Q[PhysicsStamp 与只读查询]
    Q -->|常规路径下一轮读取| M
    M --> U[动画状态和按需求值]
    F --> U
    F --> R[RenderSnapshot 与风动]
    U --> R
    L --> R
```

| 入口 | 接纳规则 | 使用场景 |
| --- | --- | --- |
| `FrameInput::interactive(real_s, scale)` | 负值或非有限间隔归零。缩放后的游戏时间最多接纳 50 ms，超额记入 `dropped_s()` | [窗口](../apps/citadel-studio/src/interactive.rs)默认倍率 1，首帧用 1/60 s。缩放只影响游戏时间 |
| 同一入口，倍率为零 | 游戏时间不前进，视点用独立的实际间隔，上限 50 ms | 暂停时仍能看周围、流送和刷新查询。恢复时不补暂停债务 |
| `SINGLE_STEP` | 追加一个完整固定步，保留原本的小数余量，显示最新结果 | 调试时等待新物理输出。继续播放后若首帧没有新步，保持已检查的姿态，避免回退 |
| `BENCHMARK` | 每帧 1/60 s，与实际运行速度无关 | [基准](../apps/citadel-studio/src/benchmark.rs)的 10 帧预跑也推进模拟，只排除在计时样本之外。[系统图](../apps/citadel-studio/src/graphs.rs)也走这一路 |
| `offline(fps)` | 每帧使用双精度的 1/fps，帧率必须为正，所有到期步都执行 | [录像](../apps/citadel-studio/src/capture.rs)采用指定输出帧率，动态闪烁审计为 30 FPS |
| `WARMUP` | 游戏时间为零，仍有帧号、上传、结构同步、查询发布和显示历史 | 录像预热和静止画面对照。暂停与预热都能初始化缺失的调色板 |

[昼夜](../scenes/shared/src/lib.rs)读取同一个 `FrameInput`，按游戏秒数推进双精度小时值，保留独立调节昼夜周期、固定小时和关闭昼夜的选项。基准、录像镜头沿取景路径采样，轨迹进度仍由场景和输出帧数决定。

## 一次规划怎样算出步号

时钟以固定步为单位保存双精度余数。`FIXED_HZ = 60`。下面省略整数边界的微小浮点修正。

```text
本轮可用步数 = 上轮小数余量 + 本轮游戏秒数 × 60
count        = 向下取整
新余量       = 本轮可用步数 − count
last_step    = 上轮 last_step + count
game_end_s   = (last_step + 新余量) / 60
```

`StepPlan::ids()` 返回连续的步号，第一步从 1 开始，零步时范围为空。`alpha` 通常等于余量，调试单步有单独的显示规则。以 24 FPS 录像、初始余量为零为例。

| 输出帧 | 加上余量后 | 执行的步号 | alpha | 逻辑时间 |
| ---: | ---: | --- | ---: | ---: |
| 1 | 2.5 | 1、2 | 0.5 | 41.67 ms |
| 2 | 3.0 | 3、4、5 | 0 | 83.33 ms |
| 3 | 2.5 | 6、7 | 0.5 | 125 ms |
| 4 | 3.0 | 8、9、10 | 0 | 166.67 ms |

两帧合计 5 步，一秒合计 60 步。对同样的 100 ms 间隔，交互默认倍率接纳 50 ms，记下丢弃的 50 ms，执行 3 步。10 FPS 录像完整接纳 100 ms，执行 6 步。应用入口明确选择模式，子系统不再各自截断。

## 各模块怎样使用

1. [World 图](../crates/engine-runtime/src/runtime/graph.rs) 仅在有固定系统时调用 `FixedSimulation`，时钟本身每帧都推进。固定回调中的 `ctx.step_id` 为本步，`ctx.dt()` 为 1/60。其他阶段步号为 `None`，`ctx.dt()` 为整帧游戏间隔。`ctx.time.steps.last_step` 是整批末尾，不能拿来替代正在运行的步号。
2. [控制器](../crates/engine-runtime/src/runtime/movement.rs) 每个可运行角色每帧采样一次意图。[Mover](../crates/engine-mover/src/mover.rs) 在零步短帧保留按键边沿，在第一个有效步消费，根位移按本批步数均分。`last_step_id()` 给出实际推进到的步号。休眠或等支撑时可以落后，恢复只接当前计划。零游戏时间帧保留已显示姿态并跳过常规行为。
3. [物理线程](../crates/engine-physics/src/thread.rs) 在零步也同步输入。`PhysicsStamp` 随结果一起返回，包含 `submission_frame` 和 `steps`。查询使用 `SceneQueries::stamp()`，已完成时间用 `steps.sim_time_s()`，浮动原点从对应输出的 `physics_origin` 读。动态体显示只用这份结果的插值权重。见[运动平台的三个中间目标](physics.md#时间空间和求解步骤)。
4. [UAF](../crates/engine-uaf/src/traits.rs) 以接纳时间推进每个实例的状态和采样截止时间。远处角色可能隔几帧才重采。动画节点的局部时间和混合进度仍属于实例。风动和 [GPU 视图](../crates/engine-render-core/src/gpu_scene/systems.rs) 取 `game_end_s`，着色器所需的浮点秒数在消费侧转换。运动时间差直接取快照间隔，避免相减两个长期累计的单精度大数。
5. [提取](../crates/engine-render-core/src/snapshot/extract.rs) 把同一个 `FrameTime` 交给渲染。`with_camera_cut()` 标记一次不连续，`history_epoch` 变为该帧号。首帧和显式切镜重置前帧矩阵、骨骼与风动历史，GPU 也保留方向突变、远距离跳跃和漏帧检测。切镜不会倒退模拟。单个角色传送仍只使该实体及相关子件的运动历史失效。
6. 交互相机和流送预测读 `view_dt()`。资源回收按 Vulkan 时间线，性能预算按墙钟，ECS 变更游标按写入次序。暂停不会冻结这些计数。时域采样和相机抖动也可能继续，游戏暂停不保证相邻图像逐像素相同。

## 统一时间之后仍有哪些边界

同一帧 6 个 Mover 步使用同一份已发布查询，随后才交给物理线程本批目标。统一步号没有在每个子步后等待刚体。行为决策和动画状态每帧仍只更新一次。高速交互或多次接触需要逐步反馈时，应评估同步局部求解、事件序列或预测校正。相同模拟秒数不保证不同输出帧率下的角色路线、碰撞和像素完全一致。

单步模式在 `PhysicsSimulation` 提交后等待，更新查询和动态体变换。早先的控制器和物理骨骼混合不会回头重算。常规模式继续异步，`FrameOutcome.query_stamp` 表示帧结束时已发布的最新视图。历史切断也不提供保存和回滚整个 World 的能力。

## 从 UE 借鉴什么

本地 `e9e1a53c0` 的 `Engine/Source/Runtime/Engine/Private/LevelTick.cpp` 1587～1614 保存真实时间增量，再应用世界时间缩放与修正，并区分暂停时仍推进的累计量和游戏时间。`Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Framework/PhysicsSolverBase.cpp` 586～650 对固定异步步长、变步拆分和刷新分别处理。`ChaosMarshallingManager.cpp` 还会记录外部提交和内部步号。参阅[求解时间线](unreal-physics.md#第三遍时间和数据如何穿过线程)及 [Epic 的 Tick 顺序](https://dev.epicgames.com/documentation/en-us/unreal-engine/actor-ticking-in-unreal-engine)。

## 回归与复测

```powershell
cargo test --locked -p engine-core time::tests
cargo test --locked -p engine-mover -p engine-physics
cargo test --locked -p citadel-studio highpass_shared_clock -- --ignored --test-threads=1
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene highpass --npcs 36 --shadows vsm --system-graphs target/clock-graph --graph-frame 12
(Get-Content target/clock-graph/world.json -Raw | ConvertFrom-Json).metadata.time
foreach ($fps in 10,24) {
    & $studio --scene highpass --npcs 3 --record-video "target/clock-$fps.mp4" --width 640 --height 360 --fps $fps --seconds 1
}
```

本次 Highpass 第 12 帧的 `world.json` 和 `render.json` 都报告逻辑时间 0.2 s、末步 12、查询帧 11、查询步 11。两次实录分别写出 10 帧与 24 帧，均为 1.000000 s、60 个固定步，各有 12 帧预热。预热帧数随资源就绪情况变化。

[联合测试](../apps/citadel-studio/src/capture/tests.rs)给 Highpass 注册一个真正的固定系统，检查逐步回调、角色步号、异步查询来源、暂停时的姿态与昼夜、单步等待和显式切镜。另有 300 帧暂停、非有限输入、1～240 FPS 多种输出频率以及[零步后六步只起跳一次](../crates/engine-mover/src/mover.rs)的回归测试。
