# engine-mover · 角色移动、扫掠与轨迹预测

[运行手册索引](../modules.md) · [包清单](../../crates/engine-mover/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

每名 NPC 持有一个 `MoverComponent`。场景提供 `MoverInputCmd`、速度配置和可选分层移动。控制器使用本固定步的只读查询视图计算脚底位置，物理世界接收胶囊中心的运动学目标。

Mover 实现探测和准入判断。它通过 [`TraversalMotion`](../../crates/engine-core/src/motion.rs) 调用角色提供的动作库。即使动作库找到了匹配片段，路径检验仍可拒绝它。原有的 `engine_mover::TraversalPath` 等导入路径继续可用。

## 执行顺序

1. 运行时先判断模拟范围和支撑分区是否就绪。行为根据上一帧位置、速度和接触给出意图，移动系统按 [`StepPlan`](../engine-time.md) 的步号推进，可从 `last_step_id()` 查看最近一次实际积分。瞬移重置不连续的移动和显示历史。
2. 按 `ModeId` 选择行走、空中、滑铲、翻过或攀上的运动规则。离地后计数保留，允许的再次起跳更新竖直速度和跳跃次数。翻越需要障碍与落点条件满足，场景发出的请求可能失败。
3. 分层移动可贡献冲刺、击退。翻越从候选片段提取并扭曲根轨迹。胶囊沿提议位移扫掠，消除指向障碍的速度成分，再沿可通行方向处理剩余位移。支撑查询决定接地和着地事件。
4. 将同步状态、动作事件和预测轨迹传给 UAF。`body_offset` 将脚底转换为胶囊中心。显示插值用于绘制角色，下一步仍从模拟状态开始。

场景可通过 `AgentBehavior::background` 为后台角色实现低频计划。该回调接收冻结的脚底位置和模拟时间，不写入运动状态。恢复时用 `reset_frame` 重置插值。在支撑区碰撞就绪的同一帧就可以开始移动。详见[角色活动集合](../world-ecs.md)。

## World 系统接入

`NpcMover` 是[运行时节点](../../crates/engine-runtime/src/runtime/movement.rs)。它在 `AgentActivity`、`PhysicsBindings` 后执行，读取 `SceneQueries` 和本帧意图。每项作业只借用自己的 `MoverComponent` 与 `AgentController`，将结果交给统一写回。`Animation` 阶段可以读取本帧位置与移动状态，随后 `EvaluateAnimation` 消费片段请求和触发事件。物理世界仅接收角色的运动学目标，刚体积分留在后端。

## 一次输入如何穿过多个时间步

假设连续两帧各用 1/120 秒。第一帧按下跳跃，第二帧松开。第一帧可能没有模拟步，[simulate_frame](../../crates/engine-mover/src/mover.rs) 保留按下边沿直到下一次积分。连续按住只产生一次边沿，二段跳需要再次触发。若一帧推进两个子步，按键只在第一个子步消费，外部输入累计的根位移和偏航均分给两个子步。翻越走 `simulate_with_motion`，每步独立取样和校验轨迹，保持片段速度的变化。`display_pose` 从上一固定步和当前状态插值，脚底支撑仍按模拟位置判断。

| 故障 | 检查顺序 |
| --- | --- |
| 角色悬在坡面上 | 确认看到的是显示姿态还是模拟位置，核对脚底、`body_offset`、胶囊半径和支撑命中法线 |
| 翻越意图触发但不移动 | 先查 [probe_traversal](../../crates/engine-mover/src/traversal.rs) 的厚度、接触点与落点，再查 [动画候选和路径预检](../mover.md)，再看模式是否切换，最后查动画相位和扭曲目标 |
| 换区后原地踏步 | 检查活动状态，脚下格和支撑格的就绪位，以及查询的来源帧 |
| 人数增加后 CPU 突变 | [批量控制器](../../crates/engine-runtime/src/runtime.rs)要求至少 64 个作业、多个工作槽和全部活跃行为允许并行。一个不安全的活跃行为会使整批走串行路径 |

扩展移动模式时先定义速度、接地、退出条件和下一段轨迹，再接入动画。写回碰撞体时区分传送与连续运动目标。验证至少覆盖短按、长按、二次按下、零子步、连续子步和落地后的重新起跳，已有 `fixed_movement_preserves_short_press_and_frame_rate_independent_travel` 等测试可作为起点。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-physics](engine-physics.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)、[citadel-studio](citadel-studio.md)（仅测试）、[engine-uaf](engine-uaf.md)（仅测试） |

[traversal.rs](../../crates/engine-mover/src/traversal.rs) · [mover.rs](../../crates/engine-mover/src/mover.rs) · [modes.rs](../../crates/engine-mover/src/modes.rs) · [layered.rs](../../crates/engine-mover/src/layered.rs)

## 排查和验证

检查穿透时先确认碰撞体在查询树中可见、忽略句柄为自身、脚底与胶囊偏移一致。自定义行为只有在各实例独立时才应返回 `parallel_safe`。引擎没有自动路径规划。

`cargo test --locked -p engine-mover` 覆盖移动模式、扫掠和分层移动。另用 `afterlight_delivery_motion` 验证 Mover 接受的实际位移、回程和足底接触。街景只演示行走和转身，跳跃、落地与翻越规则由独立测试覆盖。

```powershell
cargo test --locked -p engine-mover
```
