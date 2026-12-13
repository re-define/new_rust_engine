# engine-mover · 角色移动、扫掠与轨迹预测

[运行手册索引](../modules.md) · [包清单](../../crates/engine-mover/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

每名 NPC 持有一个 `MoverComponent`。场景提供 `MoverInputCmd`、速度配置和可选分层移动。控制器使用上一份不可变查询快照计算脚底位置，物理世界接收胶囊中心的运动学目标。

## 执行顺序

1. 运行时先判断模拟范围和支撑分区是否就绪。行为根据上一帧位置、速度和接触给出意图，移动系统按固定步推进。瞬移重置不连续的移动和显示历史。
2. `WalkingMode`、`FallingMode`、`VaultingMode` 选择运动规则。离地后计数保留，允许的再次起跳更新竖直速度和跳跃次数。翻越需要障碍与落点条件满足，场景发出的请求可能失败。
3. 分层移动通过混合模式贡献冲刺、击退或根运动。胶囊沿提议位移扫掠，消除指向障碍的速度成分，再沿可通行方向处理剩余位移。支撑查询决定接地和着地事件。
4. 将同步状态、动作事件和预测轨迹传给 UAF。`body_offset` 将脚底转换为胶囊中心。显示插值用于绘制角色，下一步仍从模拟状态开始。

场景可通过 `AgentBehavior::background` 为后台角色实现低频计划。该回调接收冻结的脚底位置和模拟时间，不写入运动状态。恢复时用 `reset_frame` 重置插值并等待最新碰撞查询。详见[角色活动集合](../world-ecs.md)。

## World 系统接入

`NpcMover` 是[运行时节点](../../crates/engine-runtime/src/runtime/movement.rs)。它在 `AgentActivity`、`PhysicsBindings` 后执行，读取 `SceneQueries` 和本帧意图。每项作业只借用自己的 `MoverComponent` 与 `AgentController`，将结果交给统一写回。`Animation` 阶段可以读取本帧位置与移动状态，随后 `EvaluateAnimation` 消费片段请求和触发事件。物理世界仅接收角色的运动学目标，刚体积分留在后端。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-physics](engine-physics.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[scene-highpass](scene-highpass.md) |

[mover.rs](../../crates/engine-mover/src/mover.rs) · [modes.rs](../../crates/engine-mover/src/modes.rs) · [layered.rs](../../crates/engine-mover/src/layered.rs)

## 排查和验证

检查穿透时先确认碰撞体在快照中可见、忽略句柄为自身、脚底与胶囊偏移一致。自定义行为只有在各实例独立时才应返回 `parallel_safe`。引擎没有自动路径规划。

运行移动模式、扫掠、分层移动测试，再运行 Highpass 的固定步往返测试。分别看跳跃事件、落地次数和到达位置，单看动画片段无法判定翻越是否成功。

```powershell
cargo test --locked -p engine-mover
```
