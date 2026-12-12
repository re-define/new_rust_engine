# engine-runtime · 帧调度、场景加载与跨线程同步

[运行手册索引](../modules.md) · [包清单](../../crates/engine-runtime/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

Studio 打开清单后，`ScenePackage::load` 根据 streaming 配置创建全新运行时，再调用构建器并登记外部块。场景只在构建期借用 `SceneBuilder`，每帧主入口为 `EngineRuntime::step_frame`。

## 执行顺序

1. 帧首收取物理输出，把接触冲量按实体汇总，骨骼接触转交所属角色。模拟变换写入 World，显示插值暂存。摄像机和独立模拟中心共同驱动 CPU 分区提交，随后运行场景系统。
2. `AgentSets::refresh` 回收失效的控制器及附属外观，刷新 `AgentActivity`。`BodyBindings` 对进入、离开、资产重试和关节变化求最终状态。支撑块仍在等待碰撞代理时，控制器保留上一姿态。
3. `NpcMoverSystem` 分发行为与移动，按顺序写回角色和子网格。构造 UAF 输入并缓存旧蒙皮切片。`PhysicalPose` 从蒙皮矩阵和绑定矩阵还原骨骼空间，发出运动学目标或关节驱动，并在显示调色板混合物理姿态。
4. 迁移当帧脏实体，发送下一步物理输入，提取不可变快照。渲染线程同步 GPU 场景、处理反馈、编译 RDG，交 RHI 提交。容量有限的请求与回复通道提供背压，等待回读时消费对应帧的结果。

## 角色调度

[角色集合](../../crates/engine-runtime/src/simulation/agents.rs) 通过休眠格子索引、策略变更游标和物理活动通知构建本帧工作列表。列表按角色槽位排序，控制器与姿态任务按相同顺序提交。有序槽位通过迭代器跳过休眠区间。低频行为不持有可写 Mover，恢复时清理上一段显示插值。骨骼体随所属角色启停。参见[四种活动状态](../world-ecs.md)。

## 每帧 ECS 阶段

| `Phase` | 触发位置与可见性 |
| --- | --- |
| `PostPhysics` | 帧首收回上次异步求解并写回模拟姿态后。显示插值仅供渲染。 |
| `PreStreaming` | 计算预测视点和分区目标前，可增改额外模拟中心。 |
| `StreamingCommit` | 本次分区提交完成后，新加载的实体已经可见。 |
| `PreSimulation` | 场景系统的默认阶段。旋转电机和 Highpass 信标在这里运行。 |
| `FixedSimulation` | 每帧按累积时间执行 0 至 4 次，每步 1/60 秒并各自提交。随后统一更新角色活动和物理绑定，再运行 Mover。 |
| `Animation` | Mover 写回后、构建蒙皮调色板和求值 UAF 前。此时本帧物理绑定已完成。 |
| `LateTransform` | 骨骼、物理姿态和挂点写回后，处理当帧脏迁移前。 |
| `RenderExtraction` | 已发出物理输入，尚未提取快照。适合写渲染覆盖。 |
| `EndFrame` | 快照已封装，交给渲染线程前。这里的世界修改最早影响下一帧画面。 |

`FixedClock` 仅对已注册的固定步玩法系统累积，保留不足一步的时间，长帧超过四步的整步积压丢弃。同一帧的多步共享帧号。Rapier 仍按原异步输入和求解节奏工作。阶段之间的直接写入及已提交命令可见，晚于物理绑定的增删在下一轮绑定时生效。调度图注册后可先调用 `validate()`。跨阶段反向依赖与环会返回错误。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |
| 上层使用者 | [engine-ui](engine-ui.md)、[scene-highpass](scene-highpass.md)、[citadel-studio](citadel-studio.md) |

[scene.rs](../../crates/engine-runtime/src/scene.rs) · [runtime.rs](../../crates/engine-runtime/src/runtime.rs) · [simulation.rs](../../crates/engine-runtime/src/simulation.rs) · [physical.rs](../../crates/engine-runtime/src/physical.rs) · [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs) · [camera.rs](../../crates/engine-runtime/src/camera.rs) · [telemetry.rs](../../crates/engine-runtime/src/telemetry.rs)

## 排查和验证

多线程时间不可直接相加。`physics_receive` 是收取等待，`physics_solve`、`physics_query_clone` 是上一份异步结果的内部时间。后者也包含增量重整。`AgentPart` 只用于生命周期绑定，层级关系仍需显式 attach。

运行 `highpass_streaming_round_trip`，检查碰撞层就绪、关节计数和角色销毁。对比控制器、姿态、迁移、快照四段耗时，确认负载出现在哪一个阶段。

```powershell
cargo test --locked -p engine-runtime
```
