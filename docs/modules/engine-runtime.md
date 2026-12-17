# engine-runtime · 帧调度、场景加载与跨线程同步

[运行手册索引](../modules.md) · [包清单](../../crates/engine-runtime/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

[系统依赖与性能评审](../ecs-review.md) · [帧时间与固定步号](../engine-time.md)

## 输入与输出

Studio 打开清单后，`ScenePackage::load` 根据 streaming 配置创建全新运行时，再调用构建器并登记外部块。场景只在构建期借用 `SceneBuilder`，每帧主入口为 `EngineRuntime::step_frame`。

## 执行顺序

1. `EngineRuntime::step_frame` 运行 `WorldSystemGraph`。`PhysicsReceive` 收取已完成批次，`PhysicsFeedback` 导入动态位姿并按角色汇总外来撞击，`PhysicsWriteback` 写回 World。`PostPhysics` 可读这些结果。原始接触保留在 `physics_output().contacts`。
2. `WorldStreaming` 分别更新驻留、活动域和表示选择。`StreamingCommit` 允许装配新组件。`AgentActivity` 在 `PreSimulation` 之前复查角色的物理、动画、Mover、AI 四个位。固定阶段结束后 `PhysicsBindings` 处理启停、代理替换、延迟资产与关节变化。
3. `SceneQuery` 同步本帧环境和运动学目标。`PreMovement` 后，`NpcMover` 处理角色移动并由 `CharacterQueries` 发布新胶囊。`EvaluateAnimation` 求姿态和全身 IK，`PhysicalPose` 混合模拟骨骼，`BoneQueries` 同步骨骼代理。
4. `PhysicsSimulation` 提交异步求解。游戏线程继续更新挂点和晚期变换、迁移脏实体，并在提取前处理聚合网格的就绪与回退。`ExtractSnapshot` 发布不可变组件列与 `StaticFrame`。`EndFrame` 后由有限容量通道交给渲染线程。
5. `EngineConfig.pipeline` 创建渲染系统图。渲染线程按计划更新 GPU 场景、录制系统并编译 GPU 依赖，向 RHI 线程提交批次。需要回读或导出图时按请求帧号等待对应的回复。

`EngineRuntime` 持有 [Trace、异步 IO 和资源校验](../infrastructure.md) 的会话。场景通过 `SceneBuilder::publish_cells` 批量发布，使用打包目录时跳过这次内存发布。帧内并行任务、IO 工单、物理批次、渲染回复与提交记录都使用同一帧号，异步物理另带固定步号。

## 启动时协商重建视图

[EngineRuntime::create_device](../../crates/engine-runtime/src/runtime.rs) 为交互与离屏复用同一入口。只有请求了外部重建才调用应用注入的 `reconstruction_factory`，随后发现可选扩展、选择设备并查询输入尺寸。任何一步失败都会记录原因，再按原生输出尺寸构建设备和视图。普通 TAA 启动不创建 SDK 会话。

[快照提取](../../crates/engine-runtime/src/runtime/frame.rs) 只调整渲染相机副本的内部分辨率和抖动。流送视野、物理步长、上一显示姿态和输出窗口保持自身语义。RHI 在录制后端时可以异步上报错误。[系统图入口](../../crates/engine-render-core/src/systems.rs) 在每帧开始复制一次有效选项，各系统读取同一个决定。参见[联合重建](../lighting/reconstruction.md)。

## 角色和自定义系统

`NpcAgent` 用于装配。控制器、移动和动画实例留在 World 组件页，运行时另行维护角色活动集合。`AgentSets` 根据休眠格子、策略游标和物理活动通知构造本帧工作表。活动角色按槽位排序后从相应的列借用组件，低频行为只读移动状态。恢复时清理上一段显示插值，骨骼体随所属角色启停。

`SceneBuilder::world_graph` 可插入具有前后依赖的场景节点。声明了读写的共享节点按依赖最早可用批次运行，每批结束提交独立命令缓冲。`SceneBuilder::systems` 在以下阶段运行类型化任务。`validate_systems()` 检查图，`world_system_graph()` 导出名称、依赖和阶段展开结果。详见[案例与执行边界](../system-graphs.md)。

## 每帧 ECS 阶段

| `Phase` | 触发位置与可见性 |
| --- | --- |
| `PostPhysics` | 帧首收回上次异步求解并写回模拟姿态后。显示插值仅供渲染。 |
| `PreStreaming` | 计算预测视点和分区目标前，可增改额外模拟中心。 |
| `StreamingCommit` | 本次分区提交完成后，新加载的实体已经可见。 |
| `PreSimulation` | 场景系统的默认阶段。`AfterlightTransit` 在 `StreamingCommit` 后、此阶段前，按场景时钟更新列车。 |
| `FixedSimulation` | 按 `ctx.time.steps.ids()` 逐步执行和提交，步长 1/60 秒。角色活动表在此之前更新。接下来处理物理绑定和同步查询。 |
| `PreMovement` | 在 `SceneQuery` 之后查询当前环境，随后再运行角色控制器。 |
| `Animation` | Mover 和角色胶囊已提交，尚未求完整姿态图。 |
| `LateTransform` | 骨骼、物理姿态和挂点写回后，处理当帧脏迁移前。 |
| `RenderExtraction` | 已发出物理输入，尚未提取快照。适合写渲染覆盖。 |
| `EndFrame` | 快照已封装，交给渲染线程前。这里的世界修改最早影响下一帧画面。 |

`EngineClock` 每帧生成一次固定步计划。`FixedSimulation` 按 `ctx.step_id` 逐步调用，`ctx.time.frame_id` 保持不变。Rapier 异步消费相同的步数，调试单步等待它返回。阶段之间的直接写入及已提交命令可见，晚于物理绑定的增删在下一轮绑定时生效。调度图注册后可先调用 `validate()`。跨阶段反向依赖与环会返回错误。

## 把一次慢帧拆开看

`FrameOutcome.time` 是当前游戏帧，`RenderThreadMetrics.frame_id` 是返回的渲染帧，异步时可相差一帧。`metrics.gpu_memory`、`metrics.gpu_stream.feedback_frame_id` 和 `metrics.rhi.frame_index` 保留各自来源。整段采集结束后调用 `flush_gpu()`，再用 `render_thread.latest_metrics()` 取得尾帧。`render_thread.allocation_report()` 可核对当时仍然存活的分配，详细扫描不应放进正常帧循环。见[逐帧诊断](../gpu-memory.md)。

[step_frame](../../crates/engine-runtime/src/runtime.rs) 的 GT 计时从验证系统计划开始，直到取出快照，随后才调用 `render_frame`。所以 GT 数值很小、整帧却很慢时，需要继续看等待上轮回复、帧槽、GPU 和呈现。物理求解耗时归入领取结果的帧，查询同步在实际执行它的游戏帧统计。单步调试还会在本轮提交后领取新结果。`Named scene systems` 覆盖整批派发及命令提交，不能把同批各节点耗时再加一遍。

| 现象 | 先核对的代码和字段 |
| --- | --- |
| 角色已出现但没有起步 | [movement.rs](../../crates/engine-runtime/src/runtime/movement.rs) 中的活动位、`SceneQueries::source_frame`、支撑区 `query_ready` |
| 跟拍时角色隔帧跳动 | 对照 `MoverComponent::display_pose(alpha)` 和 `FrameOutcome::rendered_view`。启用 `use_scene_camera` 时，[提取阶段](../../crates/engine-runtime/src/runtime/frame.rs) 读取场景在 `LateTransform` 更新的镜头。流送预测仍只比较帧首输入 |
| 组件修改晚一帧 | [graph.rs](../../crates/engine-runtime/src/runtime/graph.rs) 中的阶段边界、命令提交批次和 `ExtractSnapshot` 位置 |
| 同样人数忽然全变串行 | `NpcMoverSystem::run` 的作业数量和每个活跃行为的 `parallel_safe`，再查场景任务波次的调度成本 |
| 画面已更新但统计还是旧帧 | [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs) 的 `in_flight`、回复帧和当前采样方式 |

`EngineRuntime::frame_time()` 记录本帧计划。`SceneQueries::stamp()` 记录本帧查询步计划，`PhysicsFeedback::stamp()` 记录已领取的模拟结果。低帧率时不要用渲染帧序号代替实际物理步数。详见[帧时间与模拟步](../architecture.md#帧时间与模拟步)。

## 组装与检查器

[默认渲染工厂](../../crates/engine-runtime/src/render_systems.rs)组合功能包，声明临时显存的交接点，然后保存已有数据流。各节点的读写清单跟实现放在同一包。扩展示例和依赖统计见[模块边界](../module-boundaries.md)。

[检查器](../../crates/engine-runtime/src/runtime/inspection.rs)负责消费命令、生成选中对象详情并发布遥测。仅传入桥接端时执行发布和帧时平滑。分区摘要首次、每四帧或区块装卸时刷新。其余帧共享同一份不可变数组，详细列表仍按请求生成。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-telemetry](engine-telemetry.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[scene-afterlight](scene-afterlight.md)、[engine-ui](engine-ui.md)（仅测试） |

[scene.rs](../../crates/engine-runtime/src/scene.rs) · [runtime.rs](../../crates/engine-runtime/src/runtime.rs) · [runtime/inspection.rs](../../crates/engine-runtime/src/runtime/inspection.rs) · [runtime/graph.rs](../../crates/engine-runtime/src/runtime/graph.rs) · [runtime/frame.rs](../../crates/engine-runtime/src/runtime/frame.rs) · [runtime/movement.rs](../../crates/engine-runtime/src/runtime/movement.rs) · [runtime/animation.rs](../../crates/engine-runtime/src/runtime/animation.rs) · [runtime/physics.rs](../../crates/engine-runtime/src/runtime/physics.rs) · [simulation.rs](../../crates/engine-runtime/src/simulation.rs) · [simulation/agents.rs](../../crates/engine-runtime/src/simulation/agents.rs) · [simulation/bodies.rs](../../crates/engine-runtime/src/simulation/bodies.rs) · [physical.rs](../../crates/engine-runtime/src/physical.rs) · [render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) · [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs) · [camera.rs](../../crates/engine-runtime/src/camera.rs) · [遥测和输入](engine-telemetry.md) · [bridge.rs](../../crates/engine-telemetry/src/bridge.rs)

## 排查和验证

多线程时间不可直接相加。`physics_receive` 是收取等待，`physics_solve` 累加本帧实际领取的求解时间。`physics_query_sync` 统计游戏线程导入动态位姿和同步环境、胶囊、骨骼查询的时间。`AgentPart` 只用于生命周期绑定，层级关系仍需显式 attach。

运行 `afterlight_cooked_cells_retire_and_recreate_the_same_street_lights` 检查同一街区卸载和重载后的灯源，再运行 `afterlight_delivery_motion` 检查固定步和显示插值。对比控制器、姿态、迁移、快照四段耗时，区分各阶段的负载。

```powershell
cargo test --locked -p engine-runtime
```
