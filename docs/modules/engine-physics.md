# engine-physics · 异步物理世界、碰撞与查询

[运行手册索引](../modules.md) · [包清单](../../crates/engine-physics/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

[从刚体开始](../physics-basics.md) · [本引擎的求解与查询](../physics.md) · [虚幻 Chaos 源码](../unreal-physics.md)

## 输入与输出

游戏线程提交 `PhysicsInputBuffer`。物理线程独占 Rapier 世界、关节和查询加速结构，上一条结果被领取后才能再提交。游戏线程持有只读 `PhysicsOutputBuffer` 与查询 Arc。

## 执行顺序

1. 物理线程直接使用 [`FrameTime.steps`](../engine-time.md) 中的步数，固定间隔 1/60 s。零子步仍同步结构修改、传送和新碰撞体。重定位按 128 米网格处理，世界查询以双精度坐标为输入。
2. 先移除失活体，再建立新刚体、碰撞形状、骨骼归属与关节。`JointLink` 在子体上描述一个球关节，锚点为各自局部坐标。`JointDrive` 将相对旋转目标转换为三个角轴的驱动。
3. 运动学目标在多个子步间分配。动态体交给 Rapier 处理重力、接触、睡眠和高速连续检测。输出包含最后子步前后的变换、线速度、角速度、接触冲量和触发事件，显示插值只供渲染。
4. 查询无变化时复用已发布快照。旧缓冲独占、拓扑标记和原点相同时，比较可移动碰撞体的位置，只对变化的句柄更新查询树。还有读者、结构改变或原点切换时重建，旧 Arc 可继续用于查询。

角色离开模拟范围时撤回胶囊及关联骨骼体。绑定拓扑变化时重建骨骼归属，平时使用角色活动变化和分区事件同步。尚在分批构建的分区仅在完整发布后发出物理事件。详见[角色活动集合](../world-ecs.md)。

## 与 ECS 的同步点

`PhysicsSimulation` 提交这一帧的输入，下一帧 `PhysicsReceive` 收回。`SceneQuery` 将可共享的查询结果与冲击强度发布为资源，`PhysicsWriteback` 校验实体代次并写回变换。`SceneQueries::source_frame` 可判断查询来自哪一帧，启动时查询可能尚未就绪。

[PhysicsBindings](../../crates/engine-runtime/src/simulation/bodies.rs)合并进入和退出事件、`PhysicsProxyComponent` 的变更和移除、同一 ID 的资产修订以及延迟加载结果。暂停的刚体保留可恢复速度。重新绑定时同步依附的关节。角色等待支撑区的碰撞体出现在查询快照后再移动。排查掉落应同时核对分区驻留、物理提交帧和查询来源帧。

## 输入、输出与空间查询

[PhysicsInputBuffer](../../crates/engine-physics/src/backend.rs) 分开保存结构变更、运动学目标、传送、冲量、骨骼所有者、过滤规则和关节驱动。控制器在游戏线程提交意图后，物理线程独占后端。`PhysicsOutputBuffer` 保存动态体姿态、接触、触发、查询快照和性能统计。[线程循环](../../crates/engine-physics/src/thread.rs)的请求与回复通道容量各为 1，收回上一轮才能持续推进。

| 需求 | 查询与坐标 | 常见误读 |
| --- | --- | --- |
| 找脚下支撑 | `support` 或 `raycast_down`，传世界坐标与探测距离 | 拿到上一轮的地面后仍要确认脚下分区未被替换 |
| 检查路径是否被挡 | `sweep_sphere`、`sweep_capsule`，传位移和应忽略的实体 | 胶囊扫掠的 `toi` 是本次位移比例。移动 2 米时命中 0.25 表示沿路径 0.5 米处接触 |
| 范围检查 | `overlap_sphere` | 范围相交不代表已经发生有冲量的接触 |
| 判断受击 | 读 `SceneQueries::impact` | [发布查询](../../crates/engine-runtime/src/runtime/physics.rs)把骨骼碰撞体映射到拥有者，累计接触冲量。运动状态仍由 Mover 解释 |

[身体绑定](../../crates/engine-runtime/src/simulation/bodies.rs)检查脚下格和另一个可能不同的支撑格。已注册蓝图的格子需要达到 `ActiveSim`，处在 `pending_cells` 中的格子还要等查询更新。由此可以区分模型已显示、物理已注册和查询可用三个时点。

## 诊断查询开销

读取 `stamp.submission_frame`、`stamp.steps.count`、`stamp.steps.last_step`、`step_ms`、`query_clone_ms`、`refitted_colliders` 和 `physics_origin`。查询发布开销升高时，先查拓扑或原点是否频繁变化，再查调用者是否长期保留旧查询。旧读者保证其视图稳定，也可能阻止缓冲区独占复用。用 `recycled_query_refits_exclusive_buffers_and_preserves_pinned_readers` 覆盖这两种情况，再用 `interpolation_uses_final_substep_and_resets_on_teleport` 验证显示历史。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md) |
| 上层使用者 | [engine-mover](engine-mover.md)、[engine-runtime](engine-runtime.md)、[scene-highpass](scene-highpass.md)、[scene-shared](scene-shared.md) |

[backend.rs](../../crates/engine-physics/src/backend.rs) · [thread.rs](../../crates/engine-physics/src/thread.rs) · [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs)

## 排查和验证

`raycast` 的 toi 是米，`sweep_sphere` 和 `sweep_capsule` 是位移比例。`overlap_sphere` 清空输出并按实体 ID 排序。忽略角色时连同其骨骼碰撞体一起排除。运行时把碰撞组高两位用于骨骼和角色胶囊。

`recycled_query_refits` 同时检查固定读者与回收缓冲。检查 `refitted_colliders` 时，Some(0) 表示走了增量路径且无位移，None 也可能是未发生求解的直接复用。关节生命周期由实机往返测试覆盖。

```powershell
cargo test --locked -p engine-physics
```
