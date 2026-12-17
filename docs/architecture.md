# 引擎架构与一帧的生命周期

[首页](../README.md) · [23 个包的运行手册](modules.md) · [模块边界实测](module-boundaries.md) · [按问题排查](operations.md) · [性能与改进计划](engineering-review.md)

一名 NPC 走过桥面时，位置由 Mover 计算，碰撞来自当前查询树和最近一次交付的动态位姿，动画根据这次移动选择姿态。World 把显示变换和前后两份骨骼数据交给渲染线程。渲染线程从这些数据准备可见性、阴影和运动向量，最后由 RHI 提交给 GPU。要定位角色抖动，第一步是确认从哪一次交接开始，数据偏离了预期。

## 按任务阅读

| 要解决的问题 | 先看 | 再看 |
| --- | --- | --- |
| 我想从零跑一帧 | [构建与操作](../README.md) | [启动与退出](#启动与退出) |
| 理解 ECS 分层与缓存局部性 | [ECS 评审](ecs-review.md) | [流送和驻留](streaming.md)、[内存分布](memory-layout.md) |
| 从零理解角色动画和碰撞 | [动画基础](animation-basics.md)、[物理基础](physics-basics.md) | [角色的每一帧](animation-runtime.md)、[查询与求解](physics.md) |
| 我要加入游戏规则或一种新实体 | [场景约定](scenes.md) | [组件与批处理](world-ecs.md)、[系统注册](system-graphs.md) |
| 地形和人群要按距离加载 | [驻留与更新](scenes.md#驻留与更新) | [World 页与迁移](modules/engine-world.md)、[流送排查](operations.md#流送和资源) |
| 改行为、碰撞或姿态 | [角色移动](mover.md) | [物理](modules/engine-physics.md)、[UAF](uaf.md)、[帧时间与模拟步](#帧时间与模拟步) |
| 改画面、换算法或查队列 | [渲染流程](rendering.md) | [光照手册](lighting/README.md)、[GPU 图与 RHI](#从渲染系统到硬件队列)、[实测瓶颈](engineering-review.md) |
| 我要做性能回归 | [统一测量方法](operations.md#性能与回归) | [当前样本](engineering-review.md)、[历史对照](dual-ecs-benchmark.md) |

## 代码边界

`Cargo.toml` 中的依赖说明谁可以调用谁。运行时的系统图另外规定本帧谁先读写。两者要分开查。例如 `engine-runtime` 依赖各渲染算法包来装配默认管线，算法包通过 `engine-render-core` 提供的接口工作，无需引用具体的场景构建器。

| 层 | 负责的数据与决策 | 修改入口 |
| --- | --- | --- |
| 应用和窗口 | 解析命令行、注册可用场景、窗口输入、导出和基准 | [Studio](modules/citadel-studio.md)、[UI](modules/engine-ui.md) |
| 内容 | 相机路径、日夜、NPC 路线、资产选择、分区蓝图及场景系统 | [潮汐港场景模块](modules/scene-afterlight.md)、[新增场景](scenes.md)、[Blender 生成器](../scenes/afterlight/blender/) |
| 基础服务 | 身份、坐标、内存、依赖分析、工作池、资源句柄、程序化生成 | [Core](modules/engine-core.md)、[Jobs](modules/engine-jobs.md)、[Assets](modules/engine-assets.md)、[Procgen](modules/engine-procgen.md) |
| 仿真 | 组件、空间索引、活动集合、角色移动、碰撞、动画状态 | [World](modules/engine-world.md)、[Mover](modules/engine-mover.md)、[Physics](modules/engine-physics.md)、[UAF](modules/engine-uaf.md) |
| 编排 | 装配依赖，推进帧，安排查询发布、线程交接、快照提取 | [Runtime](modules/engine-runtime.md) |
| 渲染基础设施 | 渲染列、资源池、驻留、系统录制、GPU 图编译、提交与回收 | [Render Core](modules/engine-render-core.md)、[Vulkan RHI](modules/engine-rhi-vulkan.md) |
| 画面算法 | 可见性、表面、光照和屏幕输出 | [几何](modules/render-geometry.md)、[材质](modules/render-material.md)、[阴影](modules/render-shadow.md)、[光照](modules/render-lighting.md)、[降噪](modules/render-denoise.md)、[特效](modules/render-effects.md)、[后处理](modules/render-post.md) |

例如新增可推动的木箱，场景决定摆在哪里、显示什么网格、使用哪种碰撞代理。物理模块提供通用刚体能力。运行时把实体与刚体绑定，渲染端只需要读显示变换、表面和几何。若新增一套材质参数，先检查能否复用表面池，无需为每个箱子复制纹理。

[分区入口](streaming.md)每帧产生三类结果。世界实体驻留选择共享层和附加层，四个独立活动位决定模拟工作，渲染表示树选择可见与预热页。前两路在 World ECS 中更新实体，第三路把静态块交给 Render ECS。普通索引 Mesh 和 CLOD 使用相同的 GPU Scene 和表面池。`ChunkResidency` 不进入渲染组件。

## 启动与退出

1. [应用入口](../apps/citadel-studio/src/main.rs)选择窗口或离屏模式。[packages.rs](../apps/citadel-studio/src/packages.rs) 的 `catalog` 通过 `scene_afterlight::register` 注册内置场景构建器。简单名字在场景目录解析，显式传入的目录或清单可以在工作区之外。`--list-scenes` 可先验证清单发现。
2. [SceneRegistry](../crates/engine-runtime/src/scene.rs) 按 `builder` 关联已编译的构建函数，检查清单版本、镜头、流送配置与外部分区。新 JSON 可复用已有构建器。增加新的 Rust 构建器需要链接并注册场景包。
3. `ScenePackage::load` 把清单中的流送策略写入配置，用传入的创建函数构造运行时。交互模式需要表面和交换链，离屏模式仍需 Vulkan 设备。`EngineConfig.pipeline` 提供渲染系统图工厂，渲染线程初始化时验证系统图。
4. 构建器借用 `SceneBuilder` 创建资源、角色、活动中心、动画映射和场景系统。`publish_cells` 提交内存编排。有 `render_blocks` 时改为安装打包目录与清单中的 `.wcell`。外部文件按坐标覆盖同格内存来源。打包保存初始数据，速度、接触和动画相位仍由运行时管理。
5. 每轮应用传入相机和时间步，调用 [step_frame](../crates/engine-runtime/src/runtime.rs)。离屏基准走流水线，视频和图像审计等待像素，系统图导出会等对应帧的记录。三种负载的耗时不能直接比较。
6. 需要精确收尾时调用 `flush_gpu` 收回在途渲染回复并排空 RHI。在 [RenderThread](../crates/engine-runtime/src/render_thread.rs) 析构中会发送退出消息并等待线程结束。销毁 GPU 资源仍须满足时间线条件。World 已经删除实体只代表后续快照不再包含它。

## 一帧的读写顺序

下图以逻辑帧 N 为准。实线指同帧数据依赖，虚线指稍后消费的结果。节点内还可拆出工作池任务。完整依赖和本机队列用 [系统图导出命令](system-graphs.md)查看。

```mermaid
flowchart TD
    A[上次物理输出] --> B[PhysicsFeedback 与 PhysicsWriteback]
    B --> C[PostPhysics 和 PreStreaming]
    C --> D[WorldStreaming 和 StreamingCommit]
    D --> E[AgentActivity 先于 PreSimulation]
    E --> F[FixedSimulation 与 PhysicsBindings]
    F --> Q[SceneQuery 和 PreMovement]
    Q --> G[NpcMover]
    G --> R[CharacterQueries]
    R --> H[Animation 和 EvaluateAnimation]
    H --> I[PhysicalPose]
    I --> S[BoneQueries]
    S --> J[PhysicsSimulation 提交]
    J -. 下一帧收取 .-> A
    I --> K[BoneSockets 和 LateTransform]
    K --> L[Migration]
    L --> M[RenderExtraction]
    J --> M
    M --> N[ExtractSnapshot 和 EndFrame]
    N --> O[渲染 ECS 与资源池]
    O --> P[GPU 图与 RHI 提交]
    P -. 帧槽退役 .-> O
```

[WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs) 编排引擎任务、类型化 ECS 阶段和命名场景任务。`PhysicsFeedback` 导入最近求解的动态位姿和冲量，`PhysicsWriteback` 写回 World。`SceneQuery` 在流送与绑定后更新当前碰撞世界。可并行执行的任务还要满足借用和提交规则。

| 时点 | 此时可靠的输入 | 此时写入会影响什么 |
| --- | --- | --- |
| `PostPhysics` | 最新已完成求解，首次可能没有结果 | 本帧流送前的游戏状态 |
| `PreStreaming` | 当前相机与已有分区 | 本次驻留选择，例如额外模拟中心 |
| `StreamingCommit` | 已完成发布的区块 | 组装本帧组件，碰撞资产就绪后可在本帧进入查询 |
| `AgentActivity` | 已发布的组件、激活来源和四域范围 | 四个活动掩码，供接下来的场景系统、绑定、Mover 和动画使用 |
| `PreSimulation` 和 `FixedSimulation` | 本帧活动集合及已发布的组件 | 刚体绑定及移动输入。下一次活动选择会考虑新写入的策略和位置 |
| `PreMovement` | 已完成本帧绑定的同步查询 | 角色行为与运动意图 |
| `Animation` | Mover 的模拟状态、事件和新胶囊 | 随后的图求值和物理姿态 |
| `LateTransform` | 当前蒙皮和骨骼挂点 | 本次迁移与提取。已经交给物理的输入不会追溯修改 |
| `RenderExtraction` | 空间索引已迁移 | 本次快照可见的表现数据 |
| `EndFrame` | 不可变快照已形成 | 后续帧状态。已经提取的列保持不变 |

常规模式下 `PhysicsSimulation` 节点计时覆盖提交动作。后台求解可以同挂点、迁移、提取重叠。若求解太慢，游戏线程下一次在 `PhysicsReceive` 才出现等待。调试单步在提交节点内等待并重新发布结果。详见[移动时读取的查询与帧末结果](animation-physics-sync.md#用同一个实体逐项对照)。分析时同时读 `Physics solve (async)`、`Query sync (GT)` 和 `Physics receive`。

## 显示端的可选重建

场景定义视点、内容和时间。应用负责选择后端，运行时协商输入尺寸，Render ECS 根据有效模式提取引导图，RHI 负责外部录制和队列同步。世界系统与光照缓存不引用厂商 SDK。输入和显示尺寸不同的视图只在渲染快照中改变相机副本。详细交接见[图像重建](lighting/reconstruction.md)和 [NGX 提供者](modules/render-ngx.md)。

## 帧时间与模拟步

[统一引擎时钟](engine-time.md)由运行时持有。每帧提交一份 `FrameInput`，帧号、逻辑时间和 60 Hz 固定步计划一起进入 `FrameTime`。每帧都规划步号，包括没有注册固定玩法系统的场景。

| 使用者 | 执行方式 | 读数 |
| --- | --- | --- |
| [固定阶段](../crates/engine-runtime/src/runtime/graph.rs) | 沿 `steps.ids()` 逐步运行已注册系统 | `ctx.time.frame_id` 相同，`ctx.step_id` 逐次增加，`ctx.dt()` 为 1/60 |
| [Mover](../crates/engine-mover/src/mover.rs) | 已就绪的角色消费当前步区间，未激活的角色不补历史 | `last_step_id()` 反映角色实际积分进度 |
| [查询树](../crates/engine-physics/src/query.rs) | 游戏线程同步编辑，控制器按步读取 | `SceneQueries::stamp()` 提供查询帧和步计划 |
| [物理线程](../crates/engine-physics/src/thread.rs) | 同步输入并按本批步数求解，零步也接收结构变更 | `PhysicsFeedback::stamp()` 标识最近完成的提交 |
| [渲染](../crates/engine-render-core/src/snapshot.rs) | 从 `RenderSnapshot.time` 取得同一份帧时间 | `history_epoch` 标记切镜，帧号仍连续 |

交互帧接纳最多 50 ms 的游戏时间。录像按输出帧率推进全部到期步。普通模式下一轮领取物理，调试单步会等待当前提交。UI、性能计时和资源回收仍独立工作。

## 身份、存储与生命周期

以一个带骨骼和多个外观部件的角色为例。控制器要跨区保持连续，外观可以更换，GPU 可以压紧实例槽。因此需要分别跟踪下列身份。

| 身份 | 负责定位 | 失效与复用条件 |
| --- | --- | --- |
| `EntityId` | World 内的逻辑对象 | 删除后代次失效，共享层换档保留 ID，附加层重新创建 |
| 静态页编号和 `Arc` 身份 | 一组无实体的渲染放置 | 目录重建后页号可复用，旧帧仍引用旧内容 |
| 空间块及行 | 变换、空间位置和迁移 | 换区或紧凑删除会改变行号。不要向异步任务传长期行号 |
| 原型页及行 | 同类组件的连续列 | 增删组件会换原型。运行时实体跨区可以保留组件位置 |
| `AssetHandle<T>` 和修订 | 共享网格、骨架、材质、纹理和碰撞资源 | 同一 ID 的数据也可能替换。使用者需消费修订或重新核对 |
| `RenderSnapshot` 中的行与蒙皮切片 | 某一帧显示状态 | 外观部件可共享姿态源。旧帧仍持有自己的列和历史 |
| GPU 实例槽、物理页和帧槽 | 当前表项、驻留及上传内存 | 实例表可压紧，资源会淘汰，帧槽复用要等对应提交完成 |

[World 组件](world-ecs.md)通过实体 ID 连接[快照列](../crates/engine-render-core/src/snapshot/extract.rs)。另一路从 [StaticFrame](../crates/engine-render-core/src/static_scene.rs) 获得只读静态页。动态变换和骨骼逐帧发布，物理输入使用模拟姿态，运动向量使用前后两次显示姿态。换表示、传送、姿态来源或代次变化时断开无效历史。跨线程时间与资源退休见[基础设施](infrastructure.md)。

## 从渲染系统到硬件队列

1. [渲染线程](../crates/engine-runtime/src/render_thread.rs) 收到快照。游戏到渲染的请求和回复通道容量各为 1。普通帧先收上一份回复再发送当前快照，因此 UI 里的 RT 数据可以落后于 GT。`readback_rgba` 还需要等当前像素，`capture_graph` 等当前渲染回复。
2. 帧槽按 `time.frame_id % MAX_FRAMES_IN_FLIGHT` 选择，当前有两个。渲染线程先等该槽上次提交的时间线，再使用它的反馈、命令池和上传资源。`GPU slot-wait` 高时检查 GPU 工作和队列等待，不能直接归因给 CPU 录制。
3. [RenderSystemGraph](../crates/engine-render-core/src/systems.rs) 先处理资产修订、表面与几何绑定、灯光、实例、蒙皮和页请求。[默认算法装配](../crates/engine-runtime/src/render_systems.rs)组合每个包提供的节点并固定已有数据流。各节点按需申请主光、局部光可见性、表面查询及世界灯网格，再把具体资源访问和执行命令交给 GPU 图。
4. GPU 图按最终输出反向保留工作，分析图像子资源、缓冲和加速结构的使用顺序，安排屏障、可复用的临时资源以及跨队列信号。渲染系统可能跳过，也可能展开到多个 GPU 工作，例如每级 Hi-Z。系统数、GPU 工作数和提交数应分别统计。
5. [RHI](modules/engine-rhi-vulkan.md) 接收 `RhiFramePacket` 并提交。上传还可在独立传输队列上出现。图中的队列分配、实际设备队列族和 CSV 中的时间戳共同说明执行情况。下一次使用相同帧槽时才能安全回收对应的临时资源。

### 一次真实导出的读法

Afterlight、48 名机器人、1920×1080、RTX 5070，夜间第 12 帧。World 有 29 个节点、69 条边，渲染图有 105 个节点、573 条边。自动阴影选中 MegaGeometry，跳过 19 个渲染节点，GPU 保留 111 项工作。强制 VSM 后跳过 6 个渲染节点，GPU 保留 131 项。下表给出本次导出的批次，换设备、配置、镜头或帧可能改变结果。

| 批次 | 本机队列 | 前置条件与内容 |
| --- | --- | --- |
| 0 | Graphics | 70 项工作，准备场景、主视图可见性和材质。光追路径还构建加速结构 |
| 1 | AsyncCompute | 9 项工作，等批次 0，更新天空、GTAO 和光网格 |
| 2 | Graphics | 同队列接在批次 0 后。光追阴影 1 项，VSM 21 项，可以与批次 1 重叠 |
| 3 | Graphics | 31 项工作，接在批次 2 后，另等批次 1。消费光网格和阴影，做光照、降噪和后处理 |

`render.json` 的 `systems` 描述渲染节点，`gpu` 描述展开后的工作，`batches` 是依赖计划，`rhi` 是采样记录。上传记录可能出现 `index = null`。没有显式跨队列等待也要考虑同队列的先后关系。具体复现办法见[排查手册](operations.md#核对系统图)。

## 扩展一个功能时的检查顺序

1. 先找权威写入者。想给角色加冰面滑行，地表属性放在场景或组件，意图由行为提供，速度变化交给 Mover，动画读取状态。避免物理、动画和控制器同时改脚底坐标。
2. 选择可见时间。若下一个系统必须本帧读到新增组件，确认中间有提交边界。若运行在后台，保存来源帧和带代次身份，安排过期结果处理。
3. 选择如何显示。仅改颜色先用实例覆盖或共享表面。新增可见列要覆盖提取、资产修订、静态页失效和历史连续性。新增 GPU 写入还要登记资源范围与输出依赖。
4. 准备最小样例和压力样例。先验证创建、卸载、重建、迁移与空输入，再验证人群、低帧率和高速镜头。记录一组关闭采样的吞吐和一组开启采样的归因，保留相同的场景和参数。
