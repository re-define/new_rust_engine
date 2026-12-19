# 统一引擎时钟、固定步执行与显示 `alpha` 插值

[架构](architecture.md#帧时间与模拟步) · [物理](physics.md) · [动画与物理对齐](animation-physics-sync.md) · [动画节拍](animation-runtime.md#三种时钟) · [ECS 评审](ecs-review.md)

**每个 World 只有一处计算本帧应跑多少个 60 Hz 固定步。** [EngineClock](../crates/engine-core/src/time.rs) 归 [EngineRuntime](../crates/engine-runtime/src/runtime.rs) 独占。World 的 `FixedSimulation` 系统（含 `RotationMotor`）、已激活且支撑就绪的 Mover、固定步 UAF 以及后台物理后端消费同一份 `StepPlan`。在此基础上，不同子系统统一通过显示插值权重 `alpha`（或自带节拍插值）将离散 60 Hz 模拟平滑映射到任意显示刷新率，同时允许动画降频、流送预测与相机控制在暂停时独立运行。

---

## 1. 先用一个例子理解三种数字

游戏帧记录一次输入，固定步记录一次 60 Hz 模拟推进。在 120 FPS 下，每两帧平均推进一次 60 Hz 模拟：
- 第 1 帧虽然只积累了 `0.5` 个固定步（`count = 0`、`alpha = 0.5`），但 `SceneQuery` 仍照常登记流送与编辑产生的新碰撞体，渲染端也按 `alpha = 0.5` 插值呈现中间位姿；
- 第 2 帧把余量合成整步（`count = 1`、`alpha = 0.0`），`query_frame` 变化两次，`query_step` 只变化一次。

在 Studio 中按 `P` 暂停或恢复，按 `N` 进入 `TimeMode::SingleStep` 推进恰好 1 个 `1/60 s` 模拟步并保持暂停。暂停时可继续移动自由相机、观察流送与检查器。按 `N` 后 `last_step` 递增 1 且 `alpha` 锁定在 `1.0`，随后无论停留在多少个零步暂停帧上，角色与刚体都不会继续下落或向旧位姿回弹。

---

## 2. 一帧从哪里得到时间

```mermaid
flowchart TD
    A["交互墙钟 / 基准 / 离线帧率"] --> B["FrameInput 确定接纳时间"]
    B --> VW["view_dt(): 自由相机与流送预测"]
    B --> DY["SceneClock: 场景昼夜"]
    B --> C["EngineClock::advance (全局唯一累加器)"]
    C --> F["FrameTime (frame_id / game_end_s / history_epoch)"]
    F --> P["StepPlan (last_step / count / alpha)"]
    P --> W["FixedSimulation (含 RotationMotor 逐固定步积分)"]
    P --> Q["QueryStamp & QueryWorld::sync_inputs(steps)"]
    Q --> M["Mover 逐子步扫掠 + 可选固定步 StepGraph UAF"]
    P --> S["PhysicsThread 后台批量推进"]
    S --> PS["PhysicsStamp (含该批专属 alpha 与 previous_dynamic)"]
    PS -. "正常模式下一帧领取 / SingleStep 同帧收口" .-> Q
    M --> U["UAF 状态更新 + PoseCadence / 固定步 alpha 插值"]
    F --> U
    F --> R["RenderSnapshot / 风动双帧 / 切镜 history_epoch"]
    W -->|"display_rotation(alpha)"| R
    M -->|"display_pose(alpha)"| R
    PS -->|"display_pose(stamp.alpha) + PhysicalPose"| R
    U --> R
    DY --> R
```

| 入口 | `TimeMode` | 接纳规则 | 使用场景 |
| --- | --- | --- | --- |
| `FrameInput::interactive(real_s, scale)` | `Interactive` | 负值或非有限间隔归零；缩放后的游戏时间上限 `REALTIME_LIMIT = 50 ms`，超额记入 `dropped_s()` | [窗口](../apps/citadel-studio/src/interactive.rs)默认倍率 `1.0`，首帧用 `1/60 s`；缩放只作用于模拟 |
| `FrameInput::interactive(real_s, 0.0)` | `Paused` | 游戏时间为 `0`，不积累补步债务；`view_dt()` 返回上限 `50 ms` 的真实墙钟增量 | 暂停时仍能自由漫游、流送区块、刷新查询与检查器 |
| `FrameInput::SINGLE_STEP` | `SingleStep` | 追加恰好 `1/60 s`（1 个完整固定步），保留原小数余量，并将 `alpha` 锁定为 `1.0` | 单步调试：同帧等待新物理输出写回；恢复实时播放后若首帧为零步，保持 `alpha = 1.0` 避免姿态倒退 |
| `FrameInput::BENCHMARK` | `Benchmark` | 每帧固定 `1/60 s`，与宿主机快慢无关 | [基准](../apps/citadel-studio/src/benchmark.rs)预跑与计时帧、[系统图导出](../apps/citadel-studio/src/graphs.rs) |
| `FrameInput::offline(fps)` | `Offline` | 双精度 `1.0 / fps`（要求 `fps > 0`），不截断、全部到期步均执行 | [录像](../apps/citadel-studio/src/capture.rs)按输出帧率精确守恒总步数，动态闪烁审计常用 30 FPS |
| `FrameInput::WARMUP` | `Warmup` | 游戏时间为 `0`，但照常递增帧号、提交上传、刷新查询并初始化缺失蒙皮调色板 | 录像预热与静止画面对照 |

[SceneClock](../crates/engine-runtime/src/scene/clock.rs) 共享同一份 `FrameInput`，按 `input.game_s()` 推进双精度小时值，保留独立开关昼夜循环或固定小时的能力。

---

## 3. 一次规划怎样算出步号与 `alpha`

`EngineClock` 以固定步为单位在 `f64` 中保存小数余量 `fraction`（`FIXED_HZ = 60`、`FIXED_DT = 1/60`），在整数边界附近加 `1e-12` 消除浮点舍入欠步（例如 144 Hz 下 144 帧严格完成 60 步）：

```text
ticks      = prev_fraction + input.game_s × 60
count      = floor(ticks + 1e-12)
fraction   = max(ticks − count, 0)
last_step  = prev_last_step + count
alpha      = 1.0  (若 mode == SingleStep，或 count == 0 且上一帧 alpha == 1.0)
             fraction as f32 (其余情况)
game_end_s = (last_step + fraction) / 60
```

`StepPlan::ids()` 返回闭区间 `(last_step - count + 1)..=last_step`（零步时为空区间）。以 24 FPS 离线录像、初始余量为 `0` 为例：

| 输出帧 | `ticks` | 执行的步号 | `alpha` | `game_end_s` |
| ---: | ---: | --- | ---: | ---: |
| 1 | 2.5 | 1、2 | 0.5 | 41.67 ms |
| 2 | 3.0 | 3、4、5 | 0.0 | 83.33 ms |
| 3 | 2.5 | 6、7 | 0.5 | 125.00 ms |
| 4 | 3.0 | 8、9、10 | 0.0 | 166.67 ms |

两帧合计 5 步，一秒严格 60 步。对同一段 100 ms 间隔：交互模式默认倍率钳制到 50 ms（丢弃 50 ms），推进 3 步；10 FPS 离线录像完整接纳 100 ms，推进 6 步。所有子系统不再私自截断 `dt`。

---

## 4. 统一显示 `alpha` 插值协议（四大消费者）

**核心原则：模拟状态与物理查询永远读写权威整数步姿态；渲染快照与运动向量通过 `ExtractionCache::display` 消费插值后的显示姿态，绝不把显示插值写回物理或游戏逻辑。**

| 消费系统 | 模拟态（权威 60 Hz） | 显示插值态（渲染 & 视觉派生） | 关键源码 |
| --- | --- | --- | --- |
| **`RotationMotor`** | `Phase::FixedSimulation` 的 `advance_motors` 逐固定步保存 `prev_angle = Some(angle)` 并累加 `angle += omega * FIXED_DT`；向物理提交精确 `motor.rotation()` | `PhysicsBindings` 按当前帧 `time.steps.alpha` 计算 `motor.display_rotation(alpha)`，写入 `extraction_cache.display` 驱动渲染与旋转物体 TAA 运动向量 | [simulation.rs](../crates/engine-runtime/src/simulation.rs)、[runtime/physics.rs](../crates/engine-runtime/src/runtime/physics.rs) |
| **`MoverComponent`** | 仅对 `StepPlan` 新增步号以 `FIXED_DT` 执行 `integrate`，零步短帧锁存按键边沿并保留 `frame.previous`；胶囊物理目标使用权威 `state.position` / `state.orientation` | `mover.display_pose(alpha)` 在最后两步间 `lerp` / `slerp` 并写入 `extraction_cache.display`（含子挂点）；`mover.display_motion(alpha)` 仅在同动作/同序列号/同镜像时插值帧号；`TraversalPose::new` 将 `mode_time` 按 `FIXED_DT * (1 - alpha)` 对齐到 `display_pos`/`display_rot` | [mover.rs](../crates/engine-mover/src/mover.rs)、[mover/playback.rs](../crates/engine-mover/src/mover/playback.rs)、[runtime/movement.rs](../crates/engine-runtime/src/runtime/movement.rs) |
| **`UAF` 动画** | **固定步模式（`SimulationState`）**：随 `Mover` 每步执行 `update_step` / `evaluate_step`，维护最后两步的 `prev_pose` / `current_pose`；**显示频率模式（`simulation == None`）**：每帧必跑 `EvaluationGraph::update` | 固定步模式使用 `time.steps.alpha` 在关节空间插值再执行 FK（若角色处于仅动画域活跃、`mover_active == false` 则自动退回显示推进防止冻结）；显示频率模式由 `PoseCadence` 按 `elapsed / span` 在采样间隔内插值，并在降频档位切换（`30 Hz ↔ 15 Hz`）时保持 `warm` 连续性 | [traits/presentation.rs](../crates/engine-uaf/src/traits/presentation.rs)、[runtime/animation.rs](../crates/engine-runtime/src/runtime/animation.rs) |
| **`PhysicsOutputBuffer` 与 `PhysicalPose`** | 后台 Rapier 每步求解前记录动态刚体 `previous`，输出至 `previous_dynamic`；`QueryWorld::sync_dynamics` 与 `World` 写入权威步末 `pos`/`rot` | `PhysicsOutputBuffer::display_pose(i)` 使用**该批输出自身携带的 `stamp.steps.alpha`**（而非可能已超前的新游戏帧 `alpha`）插值独立动态刚体写入 `extraction_cache.display`；连接至角色的物理骨骼经 `PhysicalPose` 使用 `prev_submitted_root`（异步帧）或当前根（`SingleStep`）保持帧间根一致 | [backend.rs](../crates/engine-physics/src/backend.rs)、[physical.rs](../crates/engine-runtime/src/physical.rs) |

---

## 5. 各模块的时间职责与边界

1. **World 系统图**（[runtime/graph.rs](../crates/engine-runtime/src/runtime/graph.rs)）：仅当存在 `Phase::FixedSimulation` 系统时才按 `ctx.time.steps.ids()` 逐固定步派发（此时 `ctx.step_id = Some(step_id)`、`ctx.dt() = FIXED_DT`）；其余相位 `ctx.step_id = None`、`ctx.dt() = input.dt()`。切勿把批次末尾 `steps.last_step` 当作当前正在执行的步号。
2. **切镜与历史重置**：首帧或显式调用 `FrameInput::with_camera_cut()` 时 `history_epoch = frame_id`（`resets_history() == true`），[快照提取](../crates/engine-render-core/src/snapshot/extract.rs) 与 [EvaluateAnimation](../crates/engine-runtime/src/runtime/animation.rs) 同步重置前帧视图投影、骨骼与风动历史，但不回退模拟步号。单个角色传送仅使该实体及其子件的运动历史失效。
3. **风动与 GPU 视图时间**：植被风动（`evaluate_foliage_wind_palettes`）与 [GPU 视图](../crates/engine-render-core/src/gpu_scene/systems.rs) 消费 `FrameTime::game_end_s`，帧间增量直接取快照间隔，避免两个长期累加单精度浮点数相减丢失精度。
4. **独立于游戏时间的时钟**：自由相机和流送预测读 `input.view_dt()`；Vulkan 延迟删除走 GPU Timeline Semaphore；流送提交预算（`commit_budget_ms`）与性能采样走单调墙钟；ECS 变更游标走写入次序。游戏暂停不会冻结这些机制。
5. **单步调试与防重放**：`TimeMode::SingleStep` 在 `PhysicsSimulation` 提交后立即阻塞回收本次 Rapier 输出、写回 `World` 与 `extraction_cache.display` 并置位 `single_step_consumed = true`；下一帧进入 `PhysicsReceive` 时因无在途批次，主动清空陈旧 `contacts` 与 `trigger_events`，避免把单步的受击冲量在恢复后的下一帧重放。

---

## 6. 从 UE 借鉴的设计要点

对照本地 UE 源码的 `Engine/Source/Runtime/Engine/Private/LevelTick.cpp`（保存真实增量后再施加时间缩放与钳制，并区分暂停时继续推进的流送/相机时间）与 Chaos 的 `PhysicsSolverBase.cpp` / `ChaosMarshallingManager.cpp`（固定步拆分、外部提交与内部步号双时间戳）。进一步对照见 [求解时间线](unreal-physics.md#第三遍时间和数据如何穿过线程) 与 [动画与物理对齐](animation-physics-sync.md)。

---

## 7. 回归与复测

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

在 Afterlight 第 12 帧导出的 `world.json` 与 `render.json` 中，逻辑时间为 `0.2 s`、末步为 `12`、查询戳为 `(frame 12, step 12)`、异步求解戳为 `(submission_frame 11, step 11)`；10 FPS 与 24 FPS 各录制 1 秒均精确推进 60 个固定步。[联合测试](../apps/citadel-studio/src/capture/tests.rs) 同时覆盖固定系统回调、暂停昼夜与姿态冻结、单步等待以及显式切镜。
