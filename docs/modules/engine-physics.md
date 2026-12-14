# engine-physics · 同步场景查询与异步刚体世界

[运行手册索引](../modules.md) · [包清单](../../crates/engine-physics/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

[从刚体开始](../physics-basics.md) · [本引擎的求解与查询](../physics.md) · [虚幻 Chaos 源码](../unreal-physics.md)

## 两个世界分别保存什么

[PhysicsShape](../../crates/engine-physics/src/geometry.rs) 持有不可变的碰撞几何。场景在生成 `PhysicsBodySpawn` 时从 `ColliderShape` 构造一次。游戏线程和求解器各自保存位姿、空间索引和生命周期，几何可以共享。移除查询代理不会使在途求解失去形状。

| 所有者 | 输入 | 产物 |
| --- | --- | --- |
| 游戏线程 [QueryWorld](../../crates/engine-physics/src/query.rs) | 结构编辑、静态体位置、运动学目标、胶囊变形、最近交付的动态体位姿 | 可在作用域内并行读取的 `QueryView`。射线、重叠、支撑和形状扫掠立即返回 |
| 物理线程 [PhysicsBackend](../../crates/engine-physics/src/backend.rs) | 同一份输入，再加物理材料、关节、冲量和固定步计划 | `PhysicsOutputBuffer` 内的动态变换、插值端点、速度、接触、触发以及求解时间 |

## 每帧怎样更新

1. `PhysicsReceive` 取回上一批结果。`PhysicsFeedback` 用 `sync_dynamics` 导入动态体模拟位姿并按拥有者归并接触。`PhysicsWriteback` 写回 World。`PostPhysics` 可在这里消费冲击。新的区块和平台目标要等后面的查询同步。
2. [PhysicsBindings](../../crates/engine-runtime/src/simulation/bodies.rs) 合并分区、角色活动、代理编辑、资产重载和关节绑定。[SceneQuery](../../crates/engine-runtime/src/runtime/physics.rs) 调用 `sync_inputs`。先删除，再按需重定位，接着添加代理、设置骨骼和触发归属，最后应用形状、目标和传送。零步帧也执行这一轮。
3. `PreMovement` 可以读到本帧环境。`NpcMover` 对每个固定步调用 `at_substep`，所有角色共享这一轮的只读视图。作业收齐才在 `CharacterQueries` 发布新的胶囊。`PhysicalPose` 后的 `BoneQueries` 更新骨骼代理。两次都按 `QueryCursor` 只消费自上一次写入后追加的编辑。
4. `PhysicsSimulation` 把输入交给 [PhysicsThread](../../crates/engine-physics/src/thread.rs)，最多一批在途。常规帧在下一轮收取，求解滞后时可能在收取点等待。调试单步在提交后收回并重新发布动态位姿。已经执行的 Mover 和姿态作业不会重算。

## 查询索引与时间

`Vec<Proxy>` 保存稠密代理，实体完整句柄映射到槽号。删除采用 `swap_remove`，同时退休树中原尾槽并刷新发生交换的叶。修改的叶加入 Qbvh 更新集，`refit` 和 `rebalance` 复用工作区。只读系统从 `SceneQueries::spatial()` 借用视图，作用域结束才可编辑。查询不会克隆求解器世界。

一个运动学平台在多步批次中有若干中间位置，叶包围盒覆盖所有这些位置和末端。精查使用第 i 步的插值姿态。`spatial()` 默认使用末端。传送直接换位置，普通动态刚体仅提供已完成的模拟位姿。世界空间使用双精度位置，局部原点重定位后更新所有叶。参见[平台对照实验](../animation-physics-sync.md#实验平台从脚下移开)。

| API | 约定 |
| --- | --- |
| `raycast`、`raycast_down` | 输入世界坐标和最大距离，`toi` 单位为米 |
| `support` | 从脚底上方发向下的射线，法线 Y 至少为 0.65 |
| `sweep_capsule`、`sweep_sphere` | 传入本次位移，返回 `toi` 为可走比例。忽略自身同时排除所属骨骼 |
| `overlap_sphere` | 清空调用者的缓冲，再按实体句柄排序 |
| `body_kind`、`surface_impulse` | 为落点检查和弹跳面提供辅助数据 |

## 求解与动画

[RapierBackend](../../crates/engine-physics/src/rapier_backend.rs) 按引擎提供的 1/60 秒步长处理重力、接触、摩擦、关节和睡眠。运动学目标在批内逐步插值。球关节以双方局部锚点连接。对运动学父体带动的动态子体，求解后再校正锚点和线速度，保留子体旋转。显示插值只用于绘制。

每个子步都在锚点投影之前校验运动学刚体的世界质心。投影后的骨长正常仍可能掩盖异常的锚点速度，回归测试同时检查这两个量。

`ContactEvent.substep` 从 1 开始。`normal_speeds` 记录双方接触点沿法线朝向对方的速度，二者之和是闭合速度。[受击筛选](../physics.md) 在角色归属和来向判定后，才将外来冲量交给 `StepImpulses`。它累加同一步内属于同一角色的冲量，再给出整批峰值和最后一步的值。零步没有新的结束信号。详见[受击实验](../animation-physics-sync.md#实验持续接触会不会重复触发受击)。

## 排查和验证

系统图的 `query_frame/query_step` 对应本帧输入，`simulation_frame/simulation_step` 对应已交付结果。性能看 `Query sync (GT)`、`Physics solve (async)` 和 `Physics receive`。第一项包含动态导入和查询树维护，控制器实际发射线和扫掠的时间归 `Agent controllers`。

```powershell
cargo test --locked -p engine-physics
cargo test --locked -p citadel-studio traversal_streams -- --ignored --nocapture
```

[查询单测](../../crates/engine-physics/src/query/tests.rs) 会让后端停在一次求解内，验证查询和编辑仍可进行。第二条需要 Vulkan，覆盖[训练场](../traversal.md)中的碰撞驻留、骨骼锚点、区块卸载与重新激活。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md) |
| 上层使用者 | [engine-mover](engine-mover.md)、[engine-runtime](engine-runtime.md)、[scene-highpass](scene-highpass.md)、[scene-shared](scene-shared.md)、[scene-traversal](../traversal.md)、[engine-uaf](engine-uaf.md)（仅测试）、[citadel-studio](citadel-studio.md)（仅测试） |
