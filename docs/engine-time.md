# 统一引擎时钟与固定步执行

[架构](architecture.md#帧时间与模拟步) · [物理](physics.md) · [动画节拍](animation-runtime.md#三种时钟) · [ECS 评审](ecs-review.md)

**每个 World 只有一处计算本帧应跑多少个固定步。** [EngineClock](../crates/engine-core/src/time.rs) 归 [EngineRuntime](../crates/engine-runtime/src/runtime.rs) 持有。World 固定系统、已激活且支撑就绪的 Mover 和物理后端消费同一份 `StepPlan`。动画仍可降频，渲染仍可插值，流送仍可在暂停时处理请求。

## 先用一个例子理解三种数字

游戏帧记录一次输入，固定步记录一次模拟推进。120 FPS 下，每两帧平均推进一次 60 Hz 模拟。第一帧即使没有整步，`SceneQuery` 也可以登记新碰撞体。第二帧把积累的时间合成一步。`query_frame` 变化两次，`query_step` 只变化一次。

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
    P --> V[QueryStamp 与当前运动学目标]
    V --> M[Mover 逐步查询与积分]
    P --> S[物理线程按批推进]
    S --> Q[PhysicsStamp 与动态位姿及接触]
    Q -->|正常模式下一次领取| V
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

[昼夜](../crates/engine-runtime/src/scene/clock.rs)读取同一个 `FrameInput`，按游戏秒数推进双精度小时值，保留独立调节昼夜周期、固定小时和关闭昼夜的选项。基准、录像镜头沿取景路径采样，轨迹进度仍由场景和输出帧数决定。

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
2. [控制器](../crates/engine-runtime/src/runtime/movement.rs)在 Mover 开启且查询就绪时，按 AI 位或玩家输入每帧采样意图。[Mover](../crates/engine-mover/src/mover.rs) 在零步短帧保留按键边沿，在第一个有效步消费，根位移按本批步数均分。`last_step_id()` 表示实际推进到的步号。休眠或等支撑时可以落后，恢复只接当前计划。动画、物理、Mover 与 AI 共用时间基准，允许[分别暂停和恢复](animation-runtime.md#安装和活动集合)。
3. [物理线程](../crates/engine-physics/src/thread.rs) 在零步也接受结构和姿态编辑。`PhysicsStamp` 随结果返回，包含 `submission_frame` 和 `steps`。`QueryStamp` 在游戏线程产生，记录本帧 `frame_id` 和 `steps`。
4. [UAF](../crates/engine-uaf/src/traits/presentation.rs) 以接纳时间推进每个实例的状态和采样截止时间。远处角色可能隔几帧才重采。动画节点的局部时间和混合进度仍属于实例。风动和 [GPU 视图](../crates/engine-render-core/src/gpu_scene/systems.rs) 取 `game_end_s`，着色器所需的浮点秒数在消费侧转换。运动时间差直接取快照间隔，避免相减两个长期累计的单精度大数。
5. [提取](../crates/engine-render-core/src/snapshot/extract.rs) 把同一个 `FrameTime` 交给渲染。`with_camera_cut()` 标记一次不连续，`history_epoch` 变为该帧号。首帧和显式切镜重置前帧矩阵、骨骼与风动历史，GPU 也保留方向突变、远距离跳跃和漏帧检测。切镜不会倒退模拟。单个角色传送仍只使该实体及相关子件的运动历史失效。
6. 交互相机和流送预测读 `view_dt()`。资源回收按 Vulkan 时间线，性能预算按墙钟，ECS 变更游标按写入次序。暂停不会冻结这些计数。时域采样和相机抖动也可能继续，游戏暂停不保证相邻图像逐像素相同。

## 统一时间之后仍有哪些边界

[动画和物理怎样同步](animation-physics-sync.md)追踪同一个角色的落地、受击和骨骼回写。[平台实验](animation-physics-sync.md#实验平台从脚下移开)对比了零步帧、一步帧及多步帧实际读到的支撑状态。

离线 10 FPS 时每帧 6 步，Mover 按 `QueryView::at_substep` 读取运动学平台的中间状态，翻越根位移也按 6 步分别取样。动态体使用上次交付的模拟结果，批内不会因每个胶囊扫掠等待求解器。场景行为和完整动画图仍按帧推进。跨帧输入时机不同可能引起路线和姿态差异。

单步模式在 `PhysicsSimulation` 提交后收回本次动态体结果并更新查询。控制器和骨骼混合不会重跑。正常模式使用 `FrameOutcome.query_stamp` 和 `simulation_stamp` 分别查看同步查询帧和最近完成的求解提交。

## 从 UE 借鉴什么

本地 `e9e1a53c0` 的 `Engine/Source/Runtime/Engine/Private/LevelTick.cpp` 1587～1614 保存真实时间增量，再应用世界时间缩放与修正，并区分暂停时仍推进的累计量和游戏时间。`Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Framework/PhysicsSolverBase.cpp` 586～650 对固定异步步长、变步拆分和刷新分别处理。`ChaosMarshallingManager.cpp` 还会记录外部提交和内部步号。参阅[求解时间线](unreal-physics.md#第三遍时间和数据如何穿过线程)及 [Epic 的 Tick 顺序](https://dev.epicgames.com/documentation/en-us/unreal-engine/actor-ticking-in-unreal-engine)。

## 回归与复测

```powershell
cargo test --locked -p engine-core time::tests
cargo test --locked -p engine-mover -p engine-physics
cargo test --locked -p citadel-studio afterlight_shared_clock -- --ignored --test-threads=1
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene afterlight --npcs 36 --shadows vsm --system-graphs target/clock-graph --graph-frame 12
(Get-Content target/clock-graph/world.json -Raw | ConvertFrom-Json).metadata.time
foreach ($fps in 10,24) {
    & $studio --scene afterlight --npcs 3 --record-video "target/clock-$fps.mp4" --width 640 --height 360 --fps $fps --seconds 1
}
```

在 Afterlight 第 12 帧导出的 `world.json` 和 `render.json` 中，检查逻辑时间 0.2 s、末步 12、查询帧与查询步 12、求解提交帧与求解步 11。离线 10 和 24 FPS 各录制一秒时都应推进 60 个固定步。预热帧数随资产就绪情况变化。

[联合测试](../apps/citadel-studio/src/capture/tests.rs)给 Afterlight 注册一个真正的固定系统，检查逐步回调、角色步号、查询和求解的独立时间戳、暂停时的姿态与昼夜、单步等待和显式切镜。另有 300 帧暂停、非有限输入、1～240 FPS 多种输出频率以及[零步后六步只起跳一次](../crates/engine-mover/src/mover.rs)的回归测试。
