# engine-physics · 异步物理世界、碰撞与查询

[运行手册索引](../modules.md) · [包清单](../../crates/engine-physics/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

游戏线程提交 `PhysicsInputBuffer`。物理线程独占 Rapier 世界、关节和查询加速结构，上一条结果被领取后才能再提交。游戏线程持有只读 `PhysicsOutputBuffer` 与查询 Arc。

## 执行顺序

1. `SimulationClock` 把本帧最多 50 ms 的时间累积成 60 Hz 子步。零子步仍同步结构修改、传送和新碰撞体。重定位按 128 米网格处理，世界查询以双精度坐标为输入。
2. 先移除失活体，再建立新刚体、碰撞形状、骨骼归属与关节。`JointLink` 在子体上描述一个球关节，锚点为各自局部坐标。`JointDrive` 将相对旋转目标转换为三个角轴的驱动。
3. 运动学目标在多个子步间分配。动态体交给 Rapier 处理重力、接触、睡眠和高速连续检测。输出包含最后子步前后的变换、线速度、角速度、接触冲量和触发事件，显示插值只供渲染。
4. 查询无变化时复用已发布快照。旧缓冲独占、拓扑标记和原点相同时，比较可移动碰撞体的位置，只对变化的句柄更新查询树。还有读者、结构改变或原点切换时重建，旧 Arc 可继续用于查询。

角色离开模拟范围时撤回胶囊及关联骨骼体。绑定拓扑变化时重建骨骼归属，平时使用角色活动变化和分区事件同步。尚在分批构建的分区仅在完整发布后发出物理事件。详见[角色活动集合](../world-ecs.md)。

## 与 ECS 的同步点

`PhysicsSimulation` 提交这一帧的输入，下一帧 `PhysicsReceive` 收回。`SceneQuery` 将可共享的查询结果与冲击强度发布为资源，`PhysicsWriteback` 校验实体代次并写回变换。`SceneQueries::source_frame` 可判断查询来自哪一帧，启动时查询可能尚未就绪。

[PhysicsBindings](../../crates/engine-runtime/src/simulation/bodies.rs)合并进入和退出事件、`PhysicsProxyComponent` 的变更和移除、同一 ID 的资产修订以及延迟加载结果。暂停的刚体保留可恢复速度。重新绑定时同步依附的关节。角色等待支撑区的碰撞体出现在查询快照后再移动。排查掉落应同时核对分区驻留、物理提交帧和查询来源帧。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md) |
| 上层使用者 | [engine-mover](engine-mover.md)、[engine-runtime](engine-runtime.md)、[scene-highpass](scene-highpass.md) |

[backend.rs](../../crates/engine-physics/src/backend.rs) · [thread.rs](../../crates/engine-physics/src/thread.rs) · [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs)

## 排查和验证

`raycast` 的 toi 是米，`sweep_sphere` 和 `sweep_capsule` 是位移比例。`overlap_sphere` 清空输出并按实体 ID 排序。忽略角色时连同其骨骼碰撞体一起排除。运行时把碰撞组高两位用于骨骼和角色胶囊。

`recycled_query_refits` 同时检查固定读者与回收缓冲。检查 `refitted_colliders` 时，Some(0) 表示走了增量路径且无位移，None 也可能是未发生求解的直接复用。关节生命周期由实机往返测试覆盖。

```powershell
cargo test --locked -p engine-physics
```
