# `engine-runtime` — 四线程 GPU 总装根、异步渲染/物理线程与插件运行时

- **所属层级**：Layer 4B — GPU 运行时总装层（Engine GPU Composition Root & Pipelined Frame Orchestrator）
- **Crate 路径**：`crates/engine-runtime`
- **工作区依赖**：汇聚纯 CPU 仿真运行时 `engine-sim`（`SimRuntime`）与 `engine-core`、`engine-jobs`、`engine-assets`、`engine-world`、`engine-physics`、`engine-uaf`、`engine-telemetry`、`engine-rhi-vulkan`、`engine-render-core` 及 7 个核心 `render-*` 特性包（已移除未使用的 `engine-mover` / `engine-vfx` / `engine-render-api` 依赖；`render-ngx` 通过 `EngineConfig::reconstruction_factory` 动态注入；**场景包不再依赖 `engine-runtime`**）。

---

## 1. 模块职责与系统定位

`engine-runtime` 是引擎所有独立领域层与去中心化渲染特性包的唯一组装根（Composition Root）：

1. **四主线程 + 统一 Chase-Lev `WorkerPool` + 异步 I/O 池并发拓扑**：
   - `Game Thread`（推进 `WorldSystemGraph` 与 `engine_world::Schedule`）与 `Render Thread`（消费不可变 `RenderSnapshot`，编译 `RenderSystemGraph` + `engine-rdg` 并行录制次级命令缓冲）共享同一引擎级 `WorkerPool`（避免双池线程超配，Worker 子任务通过 Chase-Lev 本地 LIFO 双端队列窃取执行）；
   - `Physics Thread`（异步推进 `RapierBackend` 固定步长刚体与关节，单步在途 `bounded(1)`）；
   - `Rhi Thread`（独占 Vulkan 3 队列 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线延迟回收）；
   - `IoPool`（后台无阻塞加载 `.wcell`、`.ndag` 流式页与 `.vtex` SVT 瓦片）。
2. **瘦身组合式 `EngineRuntime`（`SimRuntime` + `RenderThread` + `StudioState`）与场景热切换**：`EngineRuntime` 将全部纯 CPU 仿真、物理回传、并行 Mover/UAF 握手与快照提取完整委托给内嵌 `pub sim: engine_sim::SimRuntime`（实现 `Deref<Target = SimRuntime>` 与 `SceneHost` 转发），将全部交互式工作室/编辑器状态（实体选中、区块检视目标、场景工程与资产清单 `scene_project`、昼夜覆写、视口尺寸、环境控制与帧时间线历史）独立抽离至 `pub studio: StudioState`，自身专注于 Vulkan 设备/交换链、异步 `RenderThread` 帧派发、HLOD GPU 驻留差集反馈闭环与遥测桥接发布（含 `SelectedEntityAssets`）；并提供 `EngineRuntime::into_prepared_surface` + `RenderThread::into_swapchain`，在热切换场景工程文件夹时彻底排空并销毁旧场景显存与延迟销毁队列后原样交回活体 `VulkanDevice` / `VulkanSwapchain` / `Reconstruction`。
3. **全生命周期插件与 UI 命令总线（`EnginePlugin` / `PluginApp` / `UiCommandRegistry`）**：`EnginePlugin` 现同时支持渲染线程前置钩子 `build_render(&mut RenderSystemGraph)`（通过 `EngineConfig::with_plugin` 在 `RenderThread` 校验和瞬态生命周期打包前注册自定义 `RenderSystem` 与 `declare_transient_image`）与游戏线程钩子 `build(&mut PluginApp)`（统一注册 ECS 系统、`WorldSystemGraph` 节点、`WorldExtractor` 与 `TypeId` 开放 `UiCommand` 处理器）。
4. **CI 全工作区架构边界守卫（`tests/module_boundaries.rs`）**：在每次 `cargo test` 中通过 `cargo metadata` 传递依赖闭包计算与源码静态扫描，强制守护零 Vulkan 泄漏、`engine-sim`/`scene-*`/`engine-render-api` 传递零 GPU 隔离、`engine-render-core` 与全 `render-*` 子树传递零 `engine-world`（及 `engine-render-core` 零 `engine-vfx`）隔离，以及 `engine-harness` 仅经 `engine-runtime` / `engine-render-api` 门面隔离（零 `engine-ui`/`gpui`/`engine-uaf`/`engine-assets`/`engine-render-core`）。

---

## 2. 真实源码目录结构

```text
crates/engine-runtime/
├── src/
│   ├── lib.rs                      # 公共运行时类型与 engine-sim / GpuStreamStats 透明重导出
│   ├── plugin.rs                   # 全生命周期 EnginePlugin (build_render + build)、PluginApp 与 TypeId 开放式 UiCommandRegistry
│   ├── studio.rs                   # StudioState (从核心仿真解耦的编辑器/UI 选中、区块检视、scene_project 清单、环境控制与帧时间线状态)
│   ├── render_systems.rs           # default_render_systems() 组装 7 个核心 render-* 特性包 (含 tests.rs)
│   ├── render_thread.rs            # RenderThread bounded(1) 异步帧循环（含 into_swapchain 显存排空与交换链回收）、单调 frame_slot 轮转与热重载
│   └── runtime.rs                  # 瘦身组合根 EngineRuntime (sim: SimRuntime + render_thread + reconstruction + studio)、into_prepared_surface 场景热切换、事务化 load_scene_with_surface / SceneSwitchError 回滚、SceneHost 与 load_scene()
│       ├── types.rs                # EngineConfig (含 plugins 列表与 with_plugin), FrameOutcome, PreparedSurface
│       └── inspection.rs           # Studio UI 命令分派与区块/实体实时检查遥测发布
└── tests/
    └── module_boundaries.rs        # 强制验证全工作区单向依赖、零 GPU/零 engine-world 传递隔离与零 Vulkan 泄漏边界测试
```

---

## 3. 单帧 27 节点执行拓扑与核心算法

### 3.1 `WorldSystemGraph` 端到端单帧数据流
1. **上一帧物理回收**：`PhysicsReceive` $\to$ (`PhysicsFeedback`, `PhysicsWriteback`) $\to$ `Phase::PostPhysics`。
2. **世界分区与生态流式**：`Phase::PreStreaming` $\to$ `WorldStreaming`（推进三态区块加载并调用 `HiGenRuntime::tick` 挂载零实体 `FastGeoPage`）$\to$ `Phase::StreamingCommit`。
3. **4 域独立激活与 250 桶背景 LOD**：`AgentActivity`（Physics / Animation / Mover / AI 四套独立进出迟滞圈 + `BodyBindings` 基于 `PhysicsShape::xz_bounding_radius` 的大尺寸静态地面碰撞体足迹驻留保护 + 250 桶错峰背景 AI）$\to$ `Phase::PreSimulation`。
4. **固定步空间查询与并行运动学**：`Phase::FixedSimulation` $\to$ `PhysicsBindings` $\to$ `SceneQuery` $\to$ `Phase::PreMovement` $\to$ `NpcMover`（`WorkerPool` 并行扫掠 + `StepGraph` 经全 3D `mesh_root_rot` 共轭空间变换双向根运动握手 + `GroundReactionConfig` 动态反作用冲量汇聚注入 `PhysicsInputBuffer::impulses` + 跨阶悬挑骨盆下沉衰减 `ground_offset` + 原子成对回滚快照 `MoverUafCheckpoint`）$\to$ `CharacterQueries`。
5. **屏幕像素高度自适应动画求值与 `UAFMass` 远景人群相位桶去重**：`Phase::Animation` $\to$ `EvaluateAnimation`（按屏幕高度迟滞切分：`Full > 42/48 px`、`30 Hz > 16/20 px`、`15 Hz` 远景 16 骨轮廓；无插槽/物理骨骼消费者的角色自动裁剪手指等末端 FK；对 `> 80 m`、`15 Hz` 且无插槽/无物理骨骼/无 `WarpTarget`/无 `StepGraph` 的远景人群按 `(skeleton, clip_range, 16 桶量化相位, mirrored)` 共享单次 FK 与 `SkinMatrices` 切片，由 `PosePublicationStats::crowd_aliased` 统计，靠近或休眠时无缝还原独立槽位）$\to$ `PhysicalPose`。
6. **物理线程异步分叉 || 后半帧渲染提取并发**：
   - 分支 A：`PhysicsSimulation` 封存 `PhysicsInputBuffer` 送入后台 `PhysicsThread`；
   - 分支 B（主线程并发推进）：`AnimationPostPhysics`（融合 N-1 物理骨骼姿态 + UAF `PostPhysics`）$\to$ `BoneSockets` $\to$ `Phase::LateTransform` $\to$ `Migration` $\to$ `Phase::RenderExtraction` $\to$ `ExtractSnapshot`（按注册顺序执行全部 `WorldExtractor` 将环境/VFX/RVT 及自定义子系统包直写 `SnapshotExtensions`，向 `RenderThread` 发送不可变 `RenderSnapshot`，并回填 GPU 静态页驻留差集闭合 5 帧 HLOD 预热门控）$\to$ `Phase::EndFrame`。

### 3.2 `WaveCost` 在线关键路径自适应并行门控（`engine_world::WaveCost` & `runtime/graph.rs`）
对同一拓扑波前内的多个场景系统，在线统计单任务耗时 $t_i$ 与实测墙钟耗时 $t_{\text{wall}}$：
$$\text{span} = \max\!\left(\max_i t_i,\ \frac{\sum_i t_i}{\text{worker\_slots}}\right), \quad \text{gain} = \max\!\left(0,\ \sum_i t_i - \text{span}\right), \quad \text{overhead} = \max(0,\ t_{\text{wall}} - \text{span})$$
以指数滑动平均（$0.75\text{ old} + 0.25\text{ new}$）跟踪 `saving_ms` 与 `overhead_ms`，仅在满足迟滞判据 $\text{saving\_ms} > \text{overhead\_ms}\times (0.8\text{ [当前并行]}\ \text{或}\ 1.2\text{ [当前串行]})$ 时才派发至 `WorkerPool::scoped_dag`（每 64 帧自动重采样探测负载变化），并在波前汇合后**严格按注册顺序确定性回放 `Commands`**，兼顾微任务零调度损耗与重负载多核线性扩展。

---

## 4. 相关文档

- 纯 CPU 仿真层与场景构建 API：[engine-sim.md](engine-sim.md)
- 全引擎架构与四线程并发全景图：[../architecture.md](../architecture.md)
- CI 边界规则与跨模块契约完整手册：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
- 下游宿主工具链入口：[citadel-studio.md](citadel-studio.md)
