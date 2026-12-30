# `engine-runtime` — 四线程 GPU 总装根、异步渲染/物理线程与插件运行时

- **所属层级**：Layer 4B — GPU 运行时总装层（Engine GPU Composition Root & Pipelined Frame Orchestrator）
- **Crate 路径**：`crates/engine-runtime`
- **工作区依赖**：汇聚纯 CPU 仿真运行时 `engine-sim`（`SimRuntime`）与 `engine-hud`、`engine-core`、`engine-jobs`、`engine-assets`、`engine-world`、`engine-physics`、`engine-uaf`、`engine-telemetry`、`engine-rhi-vulkan`、`engine-render-core` 及 7 个核心 `render-*` 特性包（已移除未使用的 `engine-mover` / `engine-vfx` / `engine-render-api` 依赖；`render-ngx` 通过 `EngineConfig::reconstruction_factory` 动态注入；**场景包不再依赖 `engine-runtime`**）。

---

渲染线程回读可见性时按完整的 8 字节原生端序记录还原 `u64`。该布局保持高 32 位反向深度、低 32 位可见性标识，供画质检查区分投影变化和临时绘制编号的变化。

## 1. 模块职责与系统定位

`engine-runtime` 是引擎所有独立领域层与去中心化渲染特性包的唯一组装根（Composition Root）：

1. **四主线程 + 统一 Chase-Lev `WorkerPool` + 异步 I/O 池并发拓扑**：
   - `Game Thread`（推进 `WorldSystemGraph` 与 `engine_world::Schedule`）与 `Render Thread`（消费不可变 `RenderSnapshot`，编译 `RenderSystemGraph` + `engine-rdg` 并行录制次级命令缓冲）共享同一引擎级 `WorkerPool`（避免双池线程超配，Worker 子任务通过 Chase-Lev 本地 LIFO 双端队列窃取执行）；
   - `Physics Thread`（异步推进 `RapierBackend` 固定步长刚体与关节，单步在途 `bounded(1)`）；
   - `Rhi Thread`（独占 Vulkan 3 队列 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线延迟回收）；
   - `IoPool`（后台无阻塞加载 `.wcell`、`.ndag` 流式页与 `.vtex` SVT 瓦片）。
2. **瘦身组合式 `EngineRuntime`（`SimRuntime` + `RenderThread` + `StudioState`）与场景热切换**：`EngineRuntime` 将全部纯 CPU 仿真、物理回传、并行 Mover/UAF 握手与快照提取完整委托给内嵌 `pub sim: engine_sim::SimRuntime`（实现 `Deref<Target = SimRuntime>` 与 `SceneHost` 转发），将全部交互式工作室/编辑器状态（实体选中、区块检视目标、场景工程与资产清单 `scene_project`、昼夜覆写、视口尺寸、环境控制与帧时间线历史）独立抽离至 `pub studio: StudioState`，自身专注于 Vulkan 设备/交换链、异步 `RenderThread` 帧派发、HLOD GPU 驻留差集反馈闭环与遥测桥接发布（含 `SelectedEntityAssets`）；并提供 `EngineRuntime::into_prepared_surface` + `RenderThread::into_swapchain`，在热切换场景工程文件夹时彻底排空并销毁旧场景显存与延迟销毁队列后原样交回活体 `VulkanDevice` / `VulkanSwapchain` / `Reconstruction`。
3. **全生命周期插件与 UI 命令总线（`EnginePlugin` / `PluginApp` / `UiCommandRegistry`）**：`EnginePlugin` 现同时支持渲染线程前置钩子 `build_render(&mut RenderSystemGraph)`（通过 `EngineConfig::with_plugin` 在 `RenderThread` 校验和瞬态生命周期打包前注册自定义 `RenderSystem` 与 `declare_transient_image`）与游戏线程钩子 `build(&mut PluginApp)`（统一注册 ECS 系统、`WorldSystemGraph` 节点、`WorldExtractor` 与 `TypeId` 开放 `UiCommand` 处理器）。
4. **架构边界**由[模块边界测试](../../crates/engine-runtime/tests/module_boundaries.rs)守护。测试读取离线 Cargo 元数据，检查六层依赖方向、工作区内可达路径、特性声明和指定源码。生产依赖包含可选声明与各平台声明。场景只可直接引用 `engine-sim` 和 `engine-render-api` 两个引擎包，模拟层与场景的传递闭包排除 UI、GPU 执行器和渲染特性包。`engine-render-core` 与各个 `render-*` 的传递闭包排除 `engine-world`，内核也排除 `engine-vfx`。
5. **视口与 UI 隔离**。`engine-input/native` 只允许交互宿主按可选依赖启用。`engine-hud` 的工作区依赖只有 `engine-gpu-abi`。`engine-sim` 只请求 `engine-telemetry/catalog`，`engine-ui` 只直接引用一个工作区包 `engine-telemetry` 并启用 `bridge`。

---

场景构造、系统校验或首帧视图预热失败时统一调用 `EngineRuntime::recover_scene_switch`。成功保留交换链即可回到原场景，回收失败则把原因和原始错误一并上报。

## 2. 真实源码目录结构

```text
crates/engine-runtime/
├── src/
│   ├── lib.rs                      # 公共运行时类型、输入和 HUD 类型、仿真门面与 GpuStreamStats 重导出
│   ├── plugin.rs                   # 全生命周期 EnginePlugin (build_render + build)、PluginApp 与 TypeId 开放式 UiCommandRegistry
│   ├── studio.rs                   # StudioState (从核心仿真解耦的编辑器/UI 选中、区块检视、scene_project 清单、环境控制与帧时间线状态)
│   ├── render_systems.rs           # default_render_systems() 组装 7 个核心 render-* 特性包 (含 tests.rs)
│   ├── render_thread.rs            # RenderThread 启动结果回传与 bounded(1) 异步帧循环（含 into_swapchain 显存排空与交换链回收）、单调 frame_slot 轮转与热重载
│   │   └── worker.rs               # 渲染线程侧 RenderWorker 初始化、热重载/缩放应用、帧录制提交与显存回收
│   └── runtime.rs                  # 瘦身组合根 EngineRuntime (sim: SimRuntime + render_thread + reconstruction + studio)、设备/表面初始化与单帧推进
│       ├── types.rs                # EngineConfig (含 plugins 列表与 with_plugin), FrameOutcome, PreparedSurface
│       ├── scene_loader.rs         # SceneHost 转发、into_prepared_surface / recover_scene_switch 场景热切换、事务化 load_scene_with_surface / SceneSwitchError 与 load_scene()
│       └── inspection.rs           # Studio UI 命令分派与区块/实体实时检查遥测发布
└── tests/
    ├── module_boundaries.rs        # 加载工作区清单，执行依赖和源码检查
    ├── module_boundaries/          # 共享元数据和分层表，依赖规则、特性检查及反例
    ├── documentation.rs            # 核对工作区手册、分层与文档引用
    ├── documentation/              # 目录、架构图和引用检查
    ├── repo_hygiene.rs             # 机械守护禁用 #[allow]、环境变量白名单、着色器目录与孤立检测、文件行数上限、GPU #[ignore] 隔离与门禁过滤名
    └── repo_hygiene/               # Rust 注释/字符串剥离词法器 (lexer.rs)
```

---

## 3. 单帧执行拓扑与核心算法

### 3.1 `WorldSystemGraph` 端到端单帧数据流

默认图由 [`WorldSystemGraph::default`](../../crates/engine-sim/src/graph/builtin.rs) 注册引擎步骤与 ECS 阶段。插件和场景可追加节点，同一内置步骤也能在不同节点复用。

1. **上一帧物理回收**：`PhysicsReceive` $\to$ (`PhysicsFeedback`, `PhysicsWriteback`) $\to$ `Phase::PostPhysics`。
2. **世界分区与生态流式**：`Phase::PreStreaming` $\to$ `WorldStreaming`（推进三态区块加载并调用 `HiGenRuntime::tick` 挂载零实体 `FastGeoPage`）$\to$ `Phase::StreamingCommit`。
3. **4 域独立激活与 250 桶背景 LOD**：`AgentActivity`（Physics / Animation / Mover / AI 四套独立进出迟滞圈 + `BodyBindings` 基于 `PhysicsShape::xz_bounding_radius` 的大尺寸静态地面碰撞体足迹驻留保护 + 250 桶错峰背景 AI）$\to$ `Phase::PreSimulation`。
4. **固定步空间查询与并行运动学**：`Phase::FixedSimulation` $\to$ `PhysicsBindings` $\to$ `SceneQuery` $\to$ `Phase::PreMovement` $\to$ `NpcMover`（`WorkerPool` 并行扫掠 + `StepGraph` 经全 3D `mesh_root_rot` 共轭空间变换双向根运动握手 + `GroundReactionConfig` 动态反作用冲量汇聚注入 `PhysicsInputBuffer::impulses` + 跨阶悬挑骨盆下沉衰减 `ground_offset` + 原子成对回滚快照 `MoverUafCheckpoint`）$\to$ `CharacterQueries`。
5. **屏幕像素高度自适应动画求值与 `UAFMass` 远景人群相位桶去重**：`Phase::Animation` $\to$ `EvaluateAnimation`（按屏幕高度迟滞切分：`Full > 42/48 px`、`30 Hz > 16/20 px`、`15 Hz` 远景 16 骨轮廓；无插槽/物理骨骼消费者的角色自动裁剪手指等末端 FK；对 `> 80 m`、`15 Hz` 且无插槽/无物理骨骼/无 `WarpTarget`/无 `StepGraph` 的远景人群按 `(skeleton, clip_range, 16 桶量化相位, mirrored)` 共享单次 FK 与 `SkinMatrices` 切片，由 `PosePublicationStats::crowd_aliased` 统计，靠近或休眠时无缝还原独立槽位）$\to$ `PhysicalPose` $\to$ `BoneQueries`。后者和 `CharacterQueries` 复用同一个内置步骤，在提交物理前同步骨骼碰撞体变更。
6. **物理线程异步分叉 || 后半帧渲染提取并发**：
   - 分支 A：`PhysicsSimulation` 封存 `PhysicsInputBuffer` 送入后台 `PhysicsThread`。单步模式等待本步结果并立即发布；
   - 分支 B（主线程并发推进）：`AnimationPostPhysics`（普通帧融合 N-1 物理骨骼姿态 + UAF `PostPhysics`）$\to$ `BoneSockets` $\to$ `Phase::LateTransform` $\to$ `Migration` $\to$ `Phase::RenderExtraction` $\to$ `ExtractSnapshot`（按注册顺序执行全部 `WorldExtractor` 将环境/VFX/RVT 及自定义子系统包直写 `SnapshotExtensions`，向 `RenderThread` 发送不可变 `RenderSnapshot`，并回填 GPU 静态页驻留差集闭合 5 帧 HLOD 预热门控）$\to$ `Phase::EndFrame`。

### 3.2 任务分派

`SimRuntime::run_world` 执行世界图。声明读写产品的独立场景任务才能组成共享批次，内置步骤和 ECS 阶段形成批次边界。共享批次先对只读世界记录命令，待全部任务结束后按注册顺序回放。`WaveCost` 根据节省时间和派发开销选择并行或内联执行，具体公式见 [engine-sim](engine-sim.md)。

### 3.3 渲染回执与工作台数据

- 普通异步帧消费上一帧的渲染指标并派发当前帧。切换到 RGBA 读回或图捕获时，`finish_async_feedback` 先处理未回收的旧帧，再按提交顺序应用当前帧的 HLOD 驻留差集。`flush_gpu` 同样消费尾帧。重复排空时不会重放缓存指标。
- 渲染线程在录制前统一处理热重载与窗口尺寸变化。仅当 RHI 排空成功后才清零各帧槽等待值。热切换与普通加载都经过 `build_scene` 构建并校验系统图。若热切换失败，`SceneSwitchError` 携带可复用的表面，回收失败时同时报告场景错误和回收错误。
- `StudioState.panel` 默认为 `None`。`SetPanel` 切换订阅，离开 `chunks` 时清除目标、选中项和摘要缓存。区块摘要仅在订阅期间按首次读取、每四帧或本帧加载/卸载刷新，通过 `Arc` 共享。实体详情与 `SelectedEntityAssets` 共用一次网格和材质查询，单个区块最多列出 160 个实体。
- `controls`、`environment`、`gpu` 和 `timeline` 各自按需提供控制状态、环境、GPU 帧和时间线。运行时保留滚动的帧耗时历史。`timeline` 订阅将当帧传给渲染线程的 `RenderConfig.capture_timeline` 设为 `true`，也可显式设置该字段或开启图捕获以收集甘特图。`timeline_snapshot` 只在检视器订阅时组装对应遥测。场景目录的 `Arc<SceneProjectSnapshot>` 始终发布，供独立预览识别过期版本。
- [原生输入](engine-input.md) 由宿主接入。`EngineRuntime::drain_ui_commands_with` 将注册表尚未消费的命令交给宿主处理，允许场景会话与视口控制共用一个类型化命令入口。

### 3.4 诊断 HUD 与自定义画面元素

- 通过 `EnginePlugin::build` 调用 `PluginApp::add_extractor`，或由场景使用 `SceneBuilder::add_extractor` 发布 `HudFrame`。在 `EngineRuntime::step_frame` 中，仿真和提取完成后、渲染派发前，根据 `StudioState.hud.visible` 决定是否追加诊断。`SetHud` 只更新指定项，关闭诊断仍保留自定义内容。
- `compose_hud` 取出已有的 `Arc<HudFrame>`，以 `Arc::make_mut` 追加数据。只有其他生产者保留同一帧时才发生图元复制。布局使用 `reconstruction.output` 输出尺寸。非空帧重新放回 `SnapshotExtensions`，由 [render-post](render-post.md) 在调试视图之后合成。HUD 支持交互呈现、离屏回读和录制。
- 存在 UI 桥或开启诊断时，`sample_wall_time` 用单调时钟记录相邻帧墙钟时间，首值 16.6 ms，样本限制在 0.5 到 250 ms。平滑系数 0.15，显示帧率为 `1000 / smoothed_wall_ms`。即使仿真暂停该统计也会推进。它反映帧间隔，GPU 执行耗时需查看 GPU 剖析器。

---

## 4. 自动化检查

- `cargo test -p engine-runtime --test module_boundaries` 检查[依赖与源码契约](../contracts-and-interfaces.md)。失败输出包含违规依赖路径或源码文件。回归用例在内存里修改实际元数据，覆盖别名转发、默认特性、可选依赖和测试包隔离。
- `cargo test -p engine-runtime --test documentation` 检查模块手册、索引、架构图和本地引用。两套检查共用[分层表](../../crates/engine-runtime/tests/module_boundaries/layers.rs)，未分类的工作区成员会使检查失败。

## 5. 相关文档

- 纯 CPU 仿真层与场景构建 API：[engine-sim.md](engine-sim.md)
- 全引擎架构与四线程并发全景图：[../architecture.md](../architecture.md)
- 本地边界检查与跨模块契约完整手册：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
- 下游宿主工具链入口：[citadel-studio.md](citadel-studio.md)
