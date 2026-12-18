# engine-runtime · 从场景装配到交出一帧

[模块索引](../modules.md) · [包清单](../../crates/engine-runtime/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [系统图](../system-graphs.md) · [帧时钟](../engine-time.md)

假设玩家站在地铁口，镜头飞到街区另一端，画面里一名 NPC 正跨上列车。此时有三个位置都合理。玩家决定附近哪些物体需要模拟，早期相机决定下一批街景往哪里预取，动画和跟随系统完成后才得到最终拍摄位置。运行时负责把它们放在正确的时刻交给正确的系统。

## 场景怎样进入引擎

从 [SceneRegistry](../../crates/engine-runtime/src/scene.rs#L200) 开始。应用登记能够构建的场景，清单给出场景类型、流送配置、相机及外部数据位置。打开包时先解析和校验。[ScenePackage::load](../../crates/engine-runtime/src/scene.rs#L344) 把清单里的流送配置写入引擎配置，再调用应用提供的创建函数。每次加载得到新的运行时，场景构建函数只在装配期间借用 [SceneBuilder](../../crates/engine-runtime/src/scene.rs#L53)。

构建器可以登记资源、实体、角色、物理绑定和系统。场景有两种交付静态内容的方式。

- 使用源区块时，`publish_cells` 先收集蓝图，构建结束后统一安装。外部区块对源内容的替换要先于渲染块提取，否则替换前的物体还会留在远景里。
- 已有 `render_blocks` 目录时，跳过上述内存收集，从 [静态渲染归档](engine-render-core.md) 安装索引。外部 World 区块文件仍需登记。这样相机看到远处建筑时，不必先创建楼里全部可交互实体。

完成登记后校验系统计划。设备创建也有一条独立的协商路径。[create_device](../../crates/engine-runtime/src/runtime.rs#L392) 在请求外部重建时调用应用提供的工厂，先收集 Vulkan 扩展，再开重建会话。开通失败时记录原因并回到原生分辨率、TAA 与配置的降噪器。具体输入契约见 [图像重建](../lighting/reconstruction.md)。

## 从一次 step_frame 看系统依赖

[step_frame](../../crates/engine-runtime/src/runtime.rs#L609) 只推进一次时钟。固定步计划、帧号、插值比例和重置标记随上下文流过整张 [World 系统图](../../crates/engine-runtime/src/runtime/graph.rs#L121)。模拟中心优先使用显式指定的位置，其次是受控角色脚底，最后才取相机。下面按数据变得可用的顺序读图。

### 收回上轮结果，再决定装入什么

`PhysicsReceive` 领取上次提交的刚体输出。`PhysicsFeedback` 发布冲击并同步动态查询形状，`PhysicsWriteback` 回写物体。`PostPhysics` 的场景系统能读到这些变化。若要添加另一个模拟中心，在 `PreStreaming` 完成。

[WorldStreaming](../../crates/engine-runtime/src/runtime/frame.rs#L45) 用连续两次早期视点之差推测前进方向，按镜头视野和预取上限截断。时间重置、视图时间没有前进或位置变化过大时关闭这次外推。这样传送不会沿旧位置和新位置之间拉出一条加载带。World 提交驻留变化，同时准备静态渲染内容，`StreamingCommit` 可以给已进入的实体补充组件。

### 同步查询怎样赶上本帧移动

`AgentActivity` 在流送提交后更新角色集合。`PreSimulation` 每帧运行，`FixedSimulation` 遍历本帧计划的步号。无步帧会跳过后者，多步帧在同一个 `frame_id` 下多次运行。[逐步执行](../../crates/engine-runtime/src/runtime/graph.rs#L567) 的是固定阶段内的系统，外层图仍走一遍。

[PhysicsBindings 和 SceneQuery](../../crates/engine-runtime/src/runtime/physics.rs#L235) 准备碰撞体与运动学目标，把输入同步到游戏线程查询世界并留下游标。此时 `PreMovement` 已可查询本帧环境。动态刚体的位置来自最近一次回收的模拟，正在求解的未来结果还不可见。

[NpcMover](../../crates/engine-runtime/src/runtime/movement.rs#L136) 按活动集合借用控制器与移动组件，确认脚下的碰撞区域已经就绪。符合条件的独立行为可以并行执行，收集完成后按场景次序写回。随后 `CharacterQueries` 从游标之后追加新的目标、传送与形状改动。若要检测这一批角色移动**之后**的胶囊，选在它后面的 `Animation` 阶段。同批角色不能依赖另一名角色恰好先跑完。

### 什么时候要把动画图放进 Mover

需要让招式决定碰撞位移，或让连击窗口精确到某个模拟步的角色，在注册前调用 `npc.uaf.enable_simulation(drive)`。普通人群保持默认，显示阶段可以按投影大小降低求值频率。两种角色可以在同一批运行。[角色任务](../../crates/engine-runtime/src/runtime/movement.rs) 只给选择固定步的行借出可写的 `UafInstance`，提前解析骨架和锚点。共享骨架的角色复用绑定，节点与层栈属于各自的实例。

- `AgentBehavior::update` 每次输入帧至多运行一次，返回移动意图。步数为零时 Mover 仍可缓存按键边沿。暂停帧跳过输入求值。
- [animation_step](../../crates/engine-runtime/src/runtime/movement/animation.rs) 在每个实际接纳的步号上运行一次，可在这里设图参数、推入一层或打断一次混合。参数里的 `state` 是扫掠前的状态。需要真实接触结果的节点读求值上下文或上一步的回执。
- `GraphDrive::FollowMover` 等碰撞解算后才执行图更新。选择 `RootMotion` 时，普通地面移动在扫掠前更新图，交给 Mover 混合和碰撞，扫描结束再求值姿态。翻越、显式根运动和分层冲量优先，此时图退回跟随。两个过程每步各执行一次。
- 同一显示帧内多个子步产生的通知按角色汇集，即使该角色本帧不需要蒙皮也能发出。零步帧不重复发送。刚体冲击在等候模拟步时保留峰值和最近的结束值。

### 动画怎样接回物理和显示

[EvaluateAnimation](../../crates/engine-runtime/src/runtime/animation.rs) 让常规 [动画图](engine-uaf.md) 消费移动、受击和轨迹，收集通知。固定步角色只插值与 Mover 相同的两个端点，显示阶段不能再推进图时钟。`PhysicalPose` 发布姿态、蒙皮切片与骨骼碰撞目标。`BoneQueries` 再用 [增量同步](../../crates/engine-runtime/src/runtime/physics.rs#L195) 更新查询视图。这样不必为了每批新目标重建整个查询世界。

[PhysicsSimulation](../../crates/engine-runtime/src/runtime/physics.rs#L262) 将输入交给独立求解线程。通常可以继续处理骨骼挂点、`LateTransform` 和脏实体迁移。调试单步会等这次求解完成并发布新结果，重生等玩法反应仍在下一个输入边界处理。挂点如果读取握把所在的骨头，应在姿态发布后处理。挂点带来的区块迁移则由随后的 `Migration` 统一收尾。

### 哪些改动能出现在本帧

`RenderExtraction` 是快照封装前的场景阶段。[ExtractSnapshot](../../crates/engine-runtime/src/runtime/frame.rs#L96) 复制相机，给渲染视图设置内部尺寸和抖动。跟随模式还可换成场景刚算出的镜头。上一帧未抖动矩阵按相机原点差校正，发生历史重置时改用当前矩阵。当前和上一份显示骨骼切片随快照一起交出。休眠角色保留上次显示的骨骼切片。渲染线程归还缓冲后，[姿态发布缓存](../../crates/engine-runtime/src/runtime/animation/publication.rs)根据来源帧和布局判断哪些姿态需要补回。详见[活跃、求值与发布](../uaf.md#活跃求值发布是三件事)。

`EndFrame` 运行时快照已经封装。此处修改 World 只能影响后续提取。若跟拍画面隔帧跳动，先比对 [镜头控制权](../../crates/engine-runtime/src/camera.rs#L203)、角色显示姿态与 `FrameOutcome.rendered_view`。用早期流送相机去核对晚期镜头，容易误判为移动计算错误。

## 加一个场景系统该选哪种入口

- 需要在已有阶段处理一组组件，使用 [SceneBuilder::systems](../../crates/engine-runtime/src/scene.rs#L103)。例如在 `StreamingCommit` 补组件，在 `FixedSimulation` 推进固定步状态。按数据何时就绪来选阶段。
- 需要表达“在这个生产者之后、那个消费者之前”，使用 [SceneBuilder::world_graph](../../crates/engine-runtime/src/scene.rs#L100)。声明读写和前后依赖后，[批次计划](../../crates/engine-runtime/src/runtime/graph.rs#L349) 会将有条件共享读取的场景作业排进允许的最早批次。每个作业积累自己的命令，在批次末尾按确定次序提交。批内读取同一份世界，若 B 需要看到 A 的写入，应显式建立依赖。
- 需要增加 GPU 工作，从 [渲染系统装配](../../crates/engine-runtime/src/render_systems.rs#L5) 和 `EngineConfig.pipeline` 进入。着色器所需的场景数据先通过快照传递，渲染线程不会回头借用正在推进的 World。

## 为什么游戏帧、渲染帧和统计标号不同

[render_frame](../../crates/engine-runtime/src/render_thread.rs#L213) 先收取仍在途的上一份回复，再将新快照发送给渲染线程。交互模式允许直接返回最近一次统计。请求像素回读时会等到指定帧完成。抓图结构时也会等对应的 CPU 录制计划，但不额外插入颜色回读。[渲染线程](../../crates/engine-runtime/src/render_thread.rs#L288) 等本次要复用的帧槽，录制 GPU 工作，再把执行包交给 [RHI 线程](engine-rhi-vulkan.md)。

读一帧卡顿时，先区分四个来源。

| 问题 | 对照的字段或事件 |
| --- | --- |
| 这次输入推进了哪些步 | `FrameOutcome.time` 和固定步范围 |
| 扫掠看见的是哪批形状 | `query_stamp` 标出同步查询的输入帧与步计划，`simulation_stamp` 标出已消费的刚体批次 |
| 画面统计对应哪次录制 | `metrics.frame_id`，流送反馈另有自己的来源帧 |
| 时间花在计算还是等待 | `gt_ms` 在派发渲染前截止，继续看 `WaitRTReply`、`WaitGPUSlot` 和求解回收等待 |

[遥测发布](../../crates/engine-runtime/src/runtime/inspection.rs#L88) 将这些来源交给检查器。后台求解、游戏更新与渲染可以重叠，把各线程耗时相加会重复计算这段重叠时间。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-telemetry](engine-telemetry.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[scene-afterlight](scene-afterlight.md) |
| 仅测试时使用本包 | [engine-ui](engine-ui.md) |

## 验证

[源区块替换](../../crates/engine-runtime/src/scene.rs#L407)、[共享读取与稳定提交](../../crates/engine-runtime/src/runtime/graph.rs#L708) 和 [控制器并行条件](../../crates/engine-runtime/src/runtime.rs#L748) 分别覆盖装配、调度和角色行为。再用 [街区卸载与灯源重建](../../apps/citadel-studio/src/capture/tests.rs#L960) 检查跨包协作。

```powershell
cargo test --locked -p engine-runtime
```

以下集成测试需要 Vulkan 设备和已处理的 Afterlight 资产，常规测试会跳过它。

```powershell
cargo test --release --locked -p citadel-studio afterlight_cooked_cells_retire_and_recreate_the_same_street_lights -- --ignored --nocapture
```
