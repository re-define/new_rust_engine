# `engine-runtime` — 四线程流水线总装、WorldSystemGraph、自适应仿真与场景包运行时

- **所属层级**：Layer 4 — 运行时组装、编辑器与工具链层（Engine Composition Root & Pipelined Frame Orchestrator）
- **Crate 路径**：`crates/engine-runtime`
- **工作区依赖**：汇聚 `engine-core`、`engine-jobs`、`engine-assets`、`engine-procgen`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-vfx`、`engine-telemetry`、`engine-rhi-vulkan`、`engine-render-core` 及 7 个核心 `render-*` 特性包（`render-ngx` 通过 `EngineConfig::reconstruction_factory` 动态注入）。

---

## 1. 模块职责与系统定位

`engine-runtime` 是引擎所有独立领域层与去中心化渲染特性包的唯一组装根（Composition Root）：

1. **四主线程 + 统一 Chase-Lev `WorkerPool` + 异步 I/O 池并发拓扑**：
   - `Game Thread`（推进 `WorldSystemGraph` 与 `engine_world::Schedule`）与 `Render Thread`（消费不可变 `RenderSnapshot`，编译 `RenderSystemGraph` + `engine-rdg` 并行录制次级命令缓冲）共享同一引擎级 `WorkerPool`（避免双池线程超配，Worker 子任务通过 Chase-Lev 本地 LIFO 双端队列窃取执行）；
   - `Physics Thread`（异步推进 `RapierBackend` 固定步长刚体与关节，单步在途 `bounded(1)`）；
   - `Rhi Thread`（独占 Vulkan 3 队列 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线延迟回收）；
   - `IoPool`（后台无阻塞加载 `.wcell`、`.ndag` 流式页与 `.vtex` SVT 瓦片）。
2. **`WorldSystemGraph` 28 节点单帧编排、统一 `WaveCost` 与原生 `AgentRoster`**：复用 `engine_world::WaveCost` 对 `WorldSystemGraph` 与 `engine_world::Schedule` 实施一致的自适应并行门控；全部 NPC 代理实体句柄统一托管于 `World` 原生 `AgentRoster` 资源（彻底消除 `EngineRuntime` 旁路 `agent_ids` 数组）。
3. **声明式场景包架构（`ScenePackage<S>` / `SceneBuilder` / `CpuSceneContext`）与插件命令总线（`EnginePlugin` / `UiCommandRegistry`）**：`SceneBuilder` 支持 `BuildTarget::{Runtime, Cpu}` 双目标，`ScenePackage::build_cpu` 仅构建纯 CPU `CpuSceneContext`（`World + AssetRegistry + IoPool + WorkerPool`）驱动 `cook_cells(&World, &AssetRegistry, ...)` 与离线烘焙，**零 Vulkan 设备/线程依赖**。
4. **CI 架构边界守卫（`tests/module_boundaries.rs`）**：在每次 `cargo test` 中通过 `cargo metadata` 与源码扫描强制执行全工作区 10 条模块隔离铁律。

---

## 2. 真实源码目录结构

```text
crates/engine-runtime/
├── src/
│   ├── lib.rs                      # 公共运行时类型重导出
│   ├── extractor.rs                # WorldExtractor 开放提取插件接口与内置 EnvironmentConfig / Vfx / Rvt 提取器
│   ├── render_systems.rs           # default_render_systems() 组装 7 个核心 render-* 特性包
│   ├── render_thread.rs            # RenderThread bounded(1) 异步帧循环、单调提交号 frame_slot 轮转、着色器热重载与截帧回读
│   ├── scene.rs & scene/clock.rs   # ScenePackage, SceneRegistry, SceneBuilder, 纯 CPU CpuSceneContext (build_cpu/cook_cells) 与 SceneClock
│   ├── higen.rs                    # HiGenRuntime 桥接 engine-procgen::HiGenScheduler -> 零实体 FastGeoPage
│   ├── physical.rs                 # 物理动画骨骼绑定、运动学目标与 JointDrive 关节电机驱动器
│   ├── camera.rs & controls.rs     # 自由飞行/漫游轨迹相机与无锁输入环消费器
│   ├── plugin.rs                   # EnginePlugin trait 与 TypeId 开放式 UiCommandRegistry
│   ├── simulation/                 # NpcAgent, World 原生 AgentRoster 资源, AgentSets 4 域迟滞激活集与刚体消息桥接器
│   └── runtime.rs                  # EngineRuntime 主门面
│       ├── types.rs & frame.rs     # EngineConfig, TimeMode (5 种时钟模式), MoverUafCheckpoint (原 AgentCheckpoint) 与 FrameOutcome
│       ├── graph.rs & builtin.rs   # WorldSystemGraph 27 个强类型 wsys::* 系统标签与 wprod::* 产品令牌及 WaveCost 自适应并行调度器
│       ├── physics.rs              # PhysicsReceive / Feedback / Writeback / Simulation 跨线程同步
│       ├── movement.rs & animation.rs # WorkerPool 并行 Mover + StepGraph UAF 固定步双向握手
│       ├── animation/              # 屏幕高度迟滞分级、RigConsumers 末端裁剪与 N-2 调色板复用发布
│       └── inspection.rs           # Studio UI 区块/实体实时检查快照生成
└── tests/
    └── module_boundaries.rs        # 强制验证全工作区 10 条单向依赖与零 Vulkan 泄漏边界测试
```

---

## 3. 单帧 28 节点执行拓扑与核心算法

### 3.1 `WorldSystemGraph` 端到端单帧数据流
1. **上一帧物理回收**：`PhysicsReceive` $\to$ (`PhysicsFeedback`, `PhysicsWriteback`) $\to$ `Phase::PostPhysics`。
2. **世界分区与生态流式**：`Phase::PreStreaming` $\to$ `WorldStreaming`（推进三态区块加载并调用 `HiGenRuntime::tick` 挂载零实体 `FastGeoPage`）$\to$ `Phase::StreamingCommit`。
3. **4 域独立激活与 250 桶背景 LOD**：`AgentActivity`（Physics / Animation / Mover / AI 四套独立进出迟滞圈 + `BodyBindings` 基于 `PhysicsShape::xz_bounding_radius` 的大尺寸静态地面碰撞体足迹驻留保护 + 250 桶错峰背景 AI）$\to$ `Phase::PreSimulation`。
4. **固定步空间查询与并行运动学**：`Phase::FixedSimulation` $\to$ `PhysicsBindings` $\to$ `SceneQuery` $\to$ `Phase::PreMovement` $\to$ `NpcMover`（`WorkerPool` 并行扫掠 + `StepGraph` 经全 3D `mesh_root_rot` 共轭空间变换双向根运动握手 + `GroundReactionConfig` 动态反作用冲量汇聚注入 `PhysicsInputBuffer::impulses` + 跨阶悬挑骨盆下沉衰减 `ground_offset` + 原子成对回滚快照 `MoverUafCheckpoint`）$\to$ `CharacterQueries`。
5. **屏幕像素高度自适应动画求值与 `UAFMass` 远景人群相位桶去重**：`Phase::Animation` $\to$ `EvaluateAnimation`（按屏幕高度迟滞切分：`Full > 42/48 px`、`30 Hz > 16/20 px`、`15 Hz` 远景 16 骨轮廓；无插槽/物理骨骼消费者的角色自动裁剪手指等末端 FK；对 `> 80 m`、`15 Hz` 且无插槽/无物理骨骼/无 `WarpTarget`/无 `StepGraph`/无 `UafModule` 的远景人群按 `(skeleton, clip_range, 16 桶量化相位, mirrored)` 共享单次 FK 与 `SkinMatrices` 切片，由 `PosePublicationStats::crowd_aliased` 统计，靠近或休眠时无缝还原独立槽位）$\to$ `PhysicalPose` $\to$ `BoneQueries`。
6. **物理线程异步分叉 || 后半帧渲染提取并发**：
   - 分支 A：`PhysicsSimulation` 封存 `PhysicsInputBuffer` 送入后台 `PhysicsThread`；
   - 分支 B（主线程并发推进）：`AnimationPostPhysics`（融合 N-1 物理骨骼姿态 + UAF `PostPhysics`）$\to$ `BoneSockets` $\to$ `Phase::LateTransform` $\to$ `Migration` $\to$ `Phase::RenderExtraction` $\to$ `ExtractSnapshot`（按注册顺序执行全部 `WorldExtractor` 将环境/VFX/RVT 及自定义子系统包直写 `SnapshotExtensions`，向 `RenderThread` 发送不可变 `RenderSnapshot`，并回填 GPU 静态页驻留差集闭合 5 帧 HLOD 预热门控）$\to$ `Phase::EndFrame`。

### 3.2 `WaveCost` 在线关键路径自适应并行门控（`engine_world::WaveCost` & `runtime/graph.rs`）
对同一拓扑波前内的多个场景系统，在线统计单任务耗时 $t_i$ 与实测墙钟耗时 $t_{\text{wall}}$：
$$\text{span} = \max\!\left(\max_i t_i,\ \frac{\sum_i t_i}{\text{worker\_slots}}\right), \quad \text{gain} = \max\!\left(0,\ \sum_i t_i - \text{span}\right), \quad \text{overhead} = \max(0,\ t_{\text{wall}} - \text{span})$$
以指数滑动平均（$0.75\text{ old} + 0.25\text{ new}$）跟踪 `saving_ms` 与 `overhead_ms`，仅在满足迟滞判据 $\text{saving\_ms} > \text{overhead\_ms}\times (0.8\text{ [当前并行]}\ \text{或}\ 1.2\text{ [当前串行]})$ 时才派发至 `WorkerPool::scoped_dag`（每 64 帧自动重采样探测负载变化），并在波前汇合后**严格按注册顺序确定性回放 `Commands`**，兼顾微任务零调度损耗与重负载多核线性扩展。

---

## 4. 相关文档

- 全引擎架构与四线程并发全景图：[../architecture.md](../architecture.md)
- CI 边界规则与跨模块契约完整手册：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
- 下游宿主工具链入口：[citadel-studio.md](citadel-studio.md)
