# 引擎全景架构与一帧的生命周期

[项目首页](../README.md) · [全部 25 个模块手册](modules.md) · [模块边界与扩展](module-boundaries.md) · [UAF 动画运行时](uaf.md) · [执行图](system-graphs.md) · [运行与排查](operations.md)

理解实时引擎的一帧，核心围绕三个不变量：**谁拥有当前状态、下一位读者在哪个边界看见变化、以及跨帧历史在何时合法重用或必须失效**。本文从 25 包五层拓扑、线程与硬件队列模型、启动装配、统一 60 Hz 时间基准与显示插值、World 系统图、动画/物理异步一致性交接、去中心化双 ECS 渲染与动态 1D 区间 RDG 瞬态别名编译，一直追踪到 Vulkan RHI 多队列提交与呈现。

---

## 1. 分层架构与 25 个 Crate 拓扑

整个工作区清单 [Cargo.toml](../Cargo.toml) 按严格的单向依赖组织为 5 层，共 **25 个 Crate**，并由自动化边界测试 [module_boundaries.rs](../crates/engine-runtime/tests/module_boundaries.rs) 在本地与 CI 中强制校验：

```mermaid
flowchart TB
  L0["第 0 层 · 基础、并发与遥测 (3 包)\nengine-core · engine-jobs · engine-telemetry"]
  L1["第 1 层 · 资产、程序化、世界与模拟域 (6 包)\nengine-assets · engine-procgen · engine-world\nengine-physics · engine-mover · engine-uaf"]
  L2["第 2 层 · 后端无关 RHI、着色器构建与渲染核心 (4 包)\nengine-rhi · engine-rhi-vulkan · engine-shader-build · engine-render-core"]
  L3["第 3 层 · 独立可替换渲染功能包 · 互不依赖 (8 包)\nrender-geometry · render-material · render-shadow · render-lighting\nrender-denoise · render-effects · render-post · render-ngx"]
  L4["第 4 层 · 运行时编排、界面、场景与宿主应用 (4 包)\nengine-runtime · engine-ui · scene-afterlight · citadel-studio"]

  L0 --> L1
  L0 --> L2
  L1 --> L2
  L2 --> L3
  L1 --> L4
  L2 --> L4
  L3 --> L4
```

关键架构隔离约束：
- **后端无关 RHI 契约**：`engine-rhi` 零 `ash` / `gpu-allocator` / 平台 WSI 依赖，定义了不透明句柄、格式/用途/屏障描述、图形/计算管线描述、`RenderEncoder` / `ImmediateEncoder`、`RayTracingBackend` 与 `SwapchainConfig`。`engine-rhi-vulkan` 不再公开 re-export `ash::vk`，仅向厂商 SDK 插件（`render-ngx`）暴露窄范围的 `vulkan_interop` 逃生口。
- **去中心化渲染与着色器所有权**：`engine-render-core` 不再集中持有全部着色器、管线与功能靶位。`engine-render-core`（仅编译 `ray_skin` 与烘焙 STBN 蓝噪）以及 7 个核心 `render-*` 包各自在本地 `build.rs` 中调用 `engine-shader-build` 追踪 Slang `#include`/`import` 传递依赖并按包独立编译 SPIR-V，运行期再通过 `PipelineRegistry` 与 `FeatureStorage` 惰性创建并持有专属管线和 GPU 资源。
- **`render-geometry` 零 Vulkan 耦合**：8 个 `render-*` 包之间零互相依赖；其中 `render-geometry`、`render-material`、`render-lighting`、`render-denoise`、`render-effects`、`render-post` 均不依赖 `engine-rhi-vulkan` 或 `ash`（`render-geometry` 通过 `engine-rhi::RenderEncoder` 与 `DynamicRenderingPassDesc` 录制硬件光栅二级命令缓冲；仅惰性分配 VSM 显存状态的 `render-shadow` 与外部 FFI 桥接的 `render-ngx` 引用 `engine-rhi-vulkan`）。
- **模拟域与存储/UI 隔离**：`engine-world` 不依赖物理、移动、动画或渲染核心；`engine-uaf` 生产依赖不导入 `engine-mover` 或 `engine-physics`（通过 `engine-core::motion` 契约协作）；`engine-ui` 在工作区内仅依赖 `engine-telemetry`（开启 `bridge` 特性）。

---

## 2. 线程模型、硬件队列与跨帧流水线

引擎在运行时维护 **8 类独立执行上下文** 与 **3 条 Vulkan 硬件队列**（Graphics、Dedicated AsyncCompute、Dedicated Transfer DMA），避免游戏侧逻辑、磁盘流送、二级命令录制与硬件提交互相抢占：

| 执行上下文 | 线程名称 | 所在模块 | 核心职责与并发边界 |
| --- | --- | --- | --- |
| **UI 主线程** | OS / GPUI 主线程 | `engine-ui` | 承载 `gpui` 非阻塞检查器与平台无关 `ViewportSurface`（Windows 下为浮动弹出子窗 `Win32Viewport`，非 Windows 下回退 `HeadlessViewport`）。启动期在主线程调用 `EngineRuntime::prepare_surface` 创建可安全跨线程移交的 `PreparedSurface`，运行期仅通过无锁 `UiBridge` 发送 `InputEvent` / 开放 `UiCommand` 并读取三缓冲 `TelemetrySnapshot`。 |
| **游戏线程 (GT)** | `engine-game-thread` | `engine-runtime` | 独占 `World`、`QueryWorld`、`RigCache`、`PosePublication`、`ExtractionCache`，按 `WorldSystemGraph` 推进单帧，向物理线程与渲染线程交付封印缓冲。 |
| **游戏工作池** | `engine-game-worker` | `engine-jobs` | 执行 ECS 并行波次、批量 `NpcMoverSystem`（并行安全角色分批）、`evaluate_pose_jobs` 并行姿态求值与蒙皮。 |
| **后台物理线程** | `engine-physics-thread` | `engine-physics` | 独占 `RapierBackend`，通过 `bounded(1)` 通道接收封印后的 `PhysicsInputBuffer` 与回收的 `PhysicsOutputBuffer`，与帧 N+1 游戏/渲染重叠求解，求解后将清空的 `PhysicsInputBuffer` 随输出回传复用。 |
| **渲染线程 (RT)** | `engine-render-thread` | `engine-runtime` + `engine-render-core` | 独占 `GpuSceneCache`、`PipelineRegistry`、`FeatureStorage`、`GpuTransferStaging`、`RenderSystemGraph` 与 `WorkerCommandPools`，接收不可变 `RenderSnapshot`，编译动态 1D 区间 RDG 并组装 `RhiFramePacket`。 |
| **渲染工作池** | `engine-render-worker` | `engine-jobs` | 与 `engine-game-worker` 完全隔离，专用于并行编译管线、并行组装 `RayScene` 静态实例表以及录制几何/阴影的二级命令缓冲。 |
| **RHI 提交线程** | `engine-rhi-thread` | `engine-rhi-vulkan` | 独占跨平台 `VulkanSwapchain`（`raw-window-handle`）、`BatchPool`、三类硬件队列与 `DeferredDeletionQueue`，负责时间线等待、延迟资源回收、DMA/Compute/Graphics 提交、呈现与时间戳回读。 |
| **异步 IO 池** | `engine-io-{i}` | `engine-jobs` | 优先级老化线程池，按独立配额 `IoLane` 服务 `.wcell` 分区、`.ndag` 几何页、`.vtex` 贴图瓦片与 `static.rpack` 归档读取。 |

```mermaid
sequenceDiagram
  participant UI as UI 主线程 (gpui)
  participant GT as 游戏线程 (GT)
  participant PH as 物理线程 (Rapier)
  participant RT as 渲染线程 (RT)
  participant RHI as RHI 线程 (Vulkan 3 队列)

  Note over UI,RHI: 稳态跨帧流水线 (MAX_FRAMES_IN_FLIGHT = 2)
  UI--)GT: 无锁 InputEvent / 开放 UiCommand
  PH-->>GT: PhysicsReceive 领取帧 N-1 PhysicsOutputBuffer + 回收 PhysicsInputBuffer
  GT->>GT: Streaming → FixedSimulation (60 Hz) → PhysicsBindings → SceneQuery (静/动 Qbvh)
  GT->>GT: NpcMover (60 Hz 扫掠 + 固定 UAF) → EvaluateAnimation (JointPlan + PoseCadence) → PhysicalPose (Targets)
  GT->>PH: PhysicsSimulation 异步投递帧 N PhysicsInputBuffer (附带回收输出缓冲)
  par 物理求解与后段动画/快照提取重叠
    PH->>PH: Rapier 60 Hz 子步求解 (128 m 量化 LWC 浮动原点)
  and
    GT->>GT: AnimationPostPhysics (帧 N-1 根一致性混合 + PosePublication 休眠复用) → BoneSockets → Migration → ExtractSnapshot
    RT-->>GT: 回收帧 N-1 统计与退役 SnapshotBuffers
    GT->>RT: 异步投递不可变 RenderSnapshot(N)
    GT--)UI: 无锁发布三缓冲 TelemetrySnapshot(N)
  end
  RT->>RT: 增量 GPU Scene → RayScene (共享风动模板) → 7 个渲染功能包录制 → 动态 1D 区间 RDG 编译
  RT->>RHI: 异步投递 RhiFramePacket(N)
  RHI->>RHI: 等待槽 N-2 时间线 → 延迟回收 → Transfer DMA / AsyncCompute / Graphics 提交 → Present
```

---

## 3. 启动装配与有序退出时序

1. **宿主解析与组合根**：[apps/citadel-studio/src/main.rs](../apps/citadel-studio/src/main.rs) 解析 CLI 模式与参数，经组合根 [packages.rs](../apps/citadel-studio/src/packages.rs) 注册场景包（`scene_afterlight::register`）和可选外部重建工厂（`render_ngx::create`）。
2. **表面与设备初始化**：交互模式下先在拥有原生窗口的 UI 线程调用 [EngineRuntime::prepare_surface](../crates/engine-runtime/src/runtime.rs#L421)，结合可选 `ExtensionRequest` 创建 `VulkanDevice` 与跨平台 `VulkanSwapchain`（支持 Win32 / Wayland / XCB / Xlib / AppKit Metal 与 `SwapchainConfig` HDR/PresentMode），打包为 `Send` 的 `PreparedSurface` 移交至游戏线程，避免跨线程传递 `!Send` 原始窗口句柄。
3. **运行时、管线与瞬态池装配**：[EngineRuntime::new_with_device](../crates/engine-runtime/src/runtime.rs#L515) 构建 `AssetRegistry`、`World`、双 `WorkerPool`、`IoPool`、`PhysicsThread` 与 `RenderThread`。`RenderThread::spawn` 在渲染线程执行 `default_render_systems()` 校验 `RenderSystemGraph`，通过 `pipeline.transient_lifetimes()` 计算精确逻辑寿命 `TransientLifetimePlan`，据此一次性用 1D 区间装箱初始化 `TransientTargetPool`。各 `render-*` 包的着色器管线与专有 GPU 资源（如 `VsmShadowState`）通过 `PipelineRegistry`（带磁盘 `<name>.vkcache` 持久缓存）和 `FeatureStorage` 按需惰性创建。
4. **场景加载与图校验**：[scene.rs](../crates/engine-runtime/src/scene.rs) 读取 `scene.json` 与外部流送分区，将实体、蓝图、动画库、行为与自定义系统注入 `SceneBuilder`，随后校验 `WorldSystemGraph` 与 `Schedule`。
5. **有序退出**：逆序停止新帧生成 → `RenderThread::flush()` 排空在途帧并等待三队列 GPU 时间线归零 → `PhysicsThread` 安全 Join → `PipelinePool::drop` 自动落盘 `VkPipelineCache` → 清空 `DeferredDeletionQueue` 与释放 Vulkan 对象 → 导出 Trace / 资源验证 / CSV 报告。

---

## 4. 统一 60 Hz 时间基准、显示插值与异步物理一致性

[EngineClock::advance](../crates/engine-core/src/time.rs) 将每帧输入的 `FrameInput`（墙钟增量 `wall_dt_s`、运行模式 `TimeMode`、镜头切换标志）转换为全引擎共享的 `FrameTime`：

| 字段 | 语义 | 核心消费者 |
| --- | --- | --- |
| `frame_id` | 每次主循环严格递增的帧号（暂停或零步帧同样递增） | GT、快照、RT、RHI、Trace、遥测与显存报表 |
| `steps: StepPlan` | 本帧接纳的 60 Hz（`FIXED_DT = 1/60 s`）整数步区间 `ids()` 与步数 `count` | `FixedSimulation`、`RotationMotor`、`MoverComponent`、`RapierBackend`、固定步 UAF 图 |
| `steps.alpha` | 上一固定步与当前固定步之间的显示插值权重 `[0, 1]`（单步模式锁 `1.0`） | `RotationMotor::display_rotation(alpha)`、刚体 `display_pose`、Mover 显示位姿、UAF 显示插值 |
| `history_epoch` | 首帧或镜头硬切时递增，在不倒退游戏时间的前提下使所有时域历史失效 | 重投影、TAA/DLSS/RR、阴影/反射/探针历史 |
| `QueryStamp` / `PhysicsStamp` | 分别标定“同步查询树推进至哪一帧哪一步”与“异步刚体解来自哪次提交和末步” | `SceneQueries`、`PhysicsFeedback`、UI 遥测、系统图 JSON |

围绕这一 60 Hz 统一时间基准，引擎打通了模拟确定性与高帧率平滑显示的闭环：
- **四路显示插值统一**：`RotationMotor`（维护 `prev_angle`）、`MoverComponent`、`UafInstance`（`begin_simulation_frame(alpha, reset)`）与 `RapierBackend`（`PhysicsOutputBuffer::display_pose`）全部基于同一份 `steps` 推进逻辑状态、同一份 `steps.alpha` 生成渲染显示位姿（存入 `ExtractionCache::display`，永不反写模拟状态）。
- **逐角色 Skeletal LOD 与屏幕高度迟滞降频**：`RigConsumers`（[demand.rs](../crates/engine-runtime/src/runtime/animation/demand.rs)）聚合每个骨架的网格蒙皮权重、挂点与 IK 需求编译父封闭的 `JointPlan`；同时以 `full_skeleton_actors` 精确追踪带有 `BoneCollider` 或 `AssemblyComponent` 的单个角色，避免少数物理骨骼角色拖累同骨架的全部兄弟角色退化为全骨架 FK。远景姿态更新通过 `PoseCadence` 配合 `pose_interval` 的屏幕高度双阈值迟滞（Full/30 Hz：`42 / 48 px`；30 Hz/15 Hz：`16 / 20 px`）消除像素边界抖动，关键动作（跃起、翻越、受击）立即唤醒全频求值。
- **`PhysicalPose` 帧 N-1 根一致性**：由于 `PhysicsThread` 固定 1 帧异步重叠，常规帧在 `AnimationPostPhysics` 收到的动态骨骼世界变换属于帧 N-1。`PhysicalPose`（[physical.rs](../crates/engine-runtime/src/physical.rs)）在 `prepare_targets` 记录 `submitted_root` 并滚动保存 `prev_submitted_root`，在 `blend_physics` 中使用 `prev_submitted_root`（`TimeMode::SingleStep` 同步步进时改用当前根）将帧 N-1 刚体世界位姿逆变换回角色局部空间后再混合到当前动画层级，彻底消除角色急转时的 1 帧异步旋转拖尾；相连骨骼同时保持当前父级枢轴位置并受 `FullBodyRig::lock_weight` 约束。
- **`PosePublication` 休眠调色板复用**：[publication.rs](../crates/engine-runtime/src/runtime/animation/publication.rs) 在退役回传的 `SnapshotBuffers` 蒙皮缓冲中为每个驻留角色维护稳定切片槽；休眠角色直接复用原地址上的已发布调色板，仅对本帧活跃角色追加上一显示帧的历史切片用于运动向量计算（潮汐港 48 名角色中平均约 38.5 名/帧零拷贝复用）。

---

## 5. 游戏线程一帧的精确执行顺序（WorldSystemGraph）

[EngineRuntime::step_frame](../crates/engine-runtime/src/runtime.rs#L682) 先从 `PhysicsThread::take_recycled_input()` 取出可复用 `PhysicsInputBuffer`，再按 [WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs) 编译后的确定性拓扑顺序执行以下阶段：

```mermaid
flowchart TD
  S1["1. PhysicsReceive\n领取帧 N-1 PhysicsOutputBuffer + 回收旧 PhysicsInputBuffer"] --> S2["2. PhysicsFeedback & PhysicsWriteback\n过滤外来冲量 / 更新动态 Qbvh / 写回刚体位姿与 display_pose"]
  S2 --> S3["3. PostPhysics → PreStreaming → WorldStreaming → StreamingCommit\n预测视锥+模拟原点分区流送 / 渐进提交 .wcell"]
  S3 --> S4["4. AgentActivity\n稀疏空间分域唤醒 (Physics/AI/Mover/Animation) + 4 Hz 后台 AI"]
  S4 --> S5["5. PreSimulation → FixedSimulation (x steps)\n60 Hz 固定步场景系统与 RotationMotor"]
  S5 --> S6["6. PhysicsBindings → SceneQuery\n同步刚体/代理/关节绑定 → 更新 QueryWorld 静/动分离 Qbvh 子步视图"]
  S6 --> S7["7. PreMovement → NpcMover → CharacterQueries\n并行/串行分流 Crowd + Mover 60 Hz 扫掠 + 固定步 UAF → 增量发布胶囊"]
  S7 --> S8["8. Animation → EvaluateAnimation\n刷新 RigConsumers JointPlan / 屏幕高度迟滞 PoseCadence / 并行 PoseJob"]
  S8 --> S9["9. PhysicalPose (PrePhysics) → BoneQueries\n记录 submitted_root / 提交运动学骨骼与关节马达驱动 / 同步骨骼代理"]
  S9 --> S10["10. PhysicsSimulation\n封印 PhysicsInputBuffer 异步投递至 Rapier 线程 (SingleStep 同步等待)"]
  S10 --> S11["11. AnimationPostPhysics\nPhysicalPose 帧 N-1 根一致性混合 / PosePublication 休眠复用 / UafModule PostPhysics"]
  S11 --> S12["12. BoneSockets → LateTransform → Migration\n更新挂点变换 / 脏实体跨空间块迁移"]
  S12 --> S13["13. RenderExtraction → ExtractSnapshot → EndFrame\n增量提取不可变 RenderSnapshot 并投递至渲染线程"]
```

关键交接机制：
- **同步 `QueryWorld` vs 异步 `RapierBackend`**：[QueryWorld](../crates/engine-physics/src/query.rs) 将静态几何与动态/运动学代理拆分在独立的 `statics` 与 `dynamics` `Qbvh` 分区中，移动物体永不触发静态场景树重拟合；动态分区采用懒平衡策略（累计 64 次位姿更新或结构变更时触发 `rebalance`），并完整同步 `memberships`、`filter` 与 `bone_owners` 保持与 `RapierBackend` 100% 碰撞过滤一致。
- **并行与串行控制器分流**：`NpcMoverSystem::run` 按 `AgentBehavior::parallel_safe()` 将批量群体角色与串行脚本/玩家控制器拆批，使单个串行角色不再拖慢其余并行角色。
- **自适应并行波次**：场景通过 `WorldSystemGraph::add` 注册的命名只读/写系统由 `WaveCost` 依据实测加速比与派发开销动态在游戏线程与 `engine-game-worker` 间切换，同时始终按确定性声明顺序提交 `Commands`；支持通过 `add_uaf_module_event` 按 UE6 `TickGroup` 锚定自定义 `UafModule` 事件。

---

## 6. 双 ECS 去中心化渲染流水线：从快照到 GPU 像素

```mermaid
flowchart LR
  SNAP["不可变 RenderSnapshot\n静态块复用 + 变更列 + 蒙皮切片 + 光源/相机"]
  PREP["RenderSystemGraph 固定前段\nFeedbackReceive → AssetChanges → Geometry/SurfacePool → Skin/LightUpload\nInstanceSync (聚合 RenderRequests) → Prefetch → ViewUniforms\nSceneTransfer → Texture/GeometryStreaming → RayScene → BindTargets"]
  VIS["render-geometry (零 Vulkan 依赖)\n两阶段 Hi-Z + HW/SW/MeshShader 64-bit VisBuffer"]
  MAT["render-material\n开放 MaterialPassRegistry 分桶延迟着色 → GBuffer + MV + SVT 反馈"]
  SHD["render-shadow\n硬件光追主光阴影 或 惰性 VsmShadowState (15 阶段)"]
  ENV["render-lighting (环境与网格)\nSkyLUT · GTAO · Camera/World LightGrid · WorldOccluders"]
  LGT["render-lighting + render-denoise\n阴影时域 → MegaLights 直接光/滤波 → 世界表面缓存 → GI12 / 辐照度场 → RelaxAtrous"]
  EFX["render-effects + render-denoise + render-post\n体积雾 → 混合反射追踪/时域/合成 → 透射 → 重建引导图 → 大气合成 → 粒子"]
  POST["render-post (+ render-ngx)\nTAA / DLAA / DLSS / RR → 自动曝光 → 6 级 Dual-Kawase 泛光 → CAS+ACES → LDR"]
  RDG["GpuSystemGraph (动态 1D 区间 RDG)\n死 Pass 裁剪 · 1D 区间装箱瞬态堆 · AsyncCompute 波次 · Sync2/Split Barrier"]
  RHI["Vulkan RHI 线程 (3 队列)\nTransfer DMA → AsyncCompute → Graphics → Cross-Platform Present / Readback"]

  SNAP --> PREP --> VIS --> MAT --> SHD --> ENV --> LGT --> EFX --> POST --> RDG --> RHI
```

### 渲染架构六大核心机制

1. **增量快照与静态零重提**：[ExtractionCache](../crates/engine-render-core/src/snapshot/extract.rs) 跟踪 `WorldMemoryArena` 块版本号、ECS 变更刻与 `StaticScene` HLOD 切面；未变动街区直接复用只读 `StaticBlock` 与退役 `SnapshotBuffers`，仅增量投影动态实体。
2. **去中心化编译与惰性所有权**：每个 `render-*` 包通过 `engine-shader-build` 仅编译自身 Slang 着色器，运行期经 [PipelineRegistry](../crates/engine-render-core/src/pipeline_registry.rs) 并行编译并缓存至磁盘 `VkPipelineCache`，将管线与状态存入 [FeatureStorage](../crates/engine-render-core/src/pipeline_registry.rs#L156)。例如 `render-shadow` 的 `VsmShadowState` 仅在 VSM 激活时才分配（硬件光追主光阴影开启时省约 **118 MiB** 显存）；`DynamicFrameBuffers` 内的纯 `GpuOnly` 可见性与灯光网格工作区通过 `SharedGpuScratch` 在双帧槽间安全共享，避免约 **386 MiB** 重复显存。
3. **先聚合需求、再协商能力**：`InstanceSync` 后框架遍历所有 `RenderSystem::request_resources()` 汇总光追与缓存需求（主光阴影/局部可见性/表面查询/灯网格/遮挡物修订/表面缓存），再结合 `RayTracingBackend` 硬件能力统一决策，彻底消除功能包间的配置耦合。
4. **动态 1D 区间 RDG 瞬态堆别名**：[rdg/transient.rs](../crates/engine-render-core/src/rdg/transient.rs) 取消了硬编码瞬态堆分组和手动复用声明。`RenderSystemGraph::transient_lifetimes()` 按编译拓扑为所有逻辑产物计算 `[first_use, last_use]` 区间（含端到端外部输出保护），`pack_transient_intervals` 按兼容 `memory_type_bits` 自动分桶并采用降序首次适应 1D 区间装箱将 13 个内建瞬态靶与任意插件声明的 `declare_transient_image` 靶位绑定到 `RdgDynamicTransientHeap_{i}`（`TransientMemoryHeap`）。Afterlight 场景可稳定节省约 **42 MiB** 瞬态显存，且插件扩展靶寿命时自动重排、永不产生手工冲突。
5. **Mega Geometry 共享风动模板**：[ray_scene/wind.rs](../crates/engine-render-core/src/ray_scene/wind.rs) 与 [mega.rs](../crates/engine-rhi-vulkan/src/mega.rs) 引入按 `AssetId` 唯一编译并跨所有风动姿态及双帧槽共享的只读 `SharedWindAsset`（封装 `BindVertex`、`TemplateIndices`、`[ClusterRange; C] ++ [Attribute; V]` 共享拓扑缓冲以及 `SharedClusterTemplate` 预编译 NV `ClusterTemplates`），配合每槽 `SharedScratchPool`、单调容量桶（`1, 2, 4, 8, 16`）、跳过 O(N) 字节复检的 `compile_trusted` 以及仅按 `active_poses` 裁剪蒙皮/实例化/BLAS 构建。在 Afterlight 实测中，`RayScene` CPU/录制 P95 从 **27.66 ms 降至 8.06 ms**，第 12 帧从 **27.66 ms 降至 6.08 ms**，RT 分配数降低 **48.6%**，RT 显存减少 **71.5 MiB**。
6. **外部重建解耦与同帧回退**：`render-post` 经 `engine-render-core::reconstruction` 统一派发原生 TAA 或 `render-ngx`（DLAA/DLSS/RR），SDK 运行时异常时自动在同帧无缝回退至计算着色器解析。

---

## 7. 五大开放式可扩展注册表一览

引擎已全面消除核心域的封闭枚举瓶颈，允许下游游戏与插件在不修改底层引擎包的前提下动态扩展：

| 扩展域 | 所在模块 | 开放注册表与标识类型 | 保留区间 / 扩展方式 |
| --- | --- | --- | --- |
| **实体高频标签** | `engine-core` | `EntityTags(u128)` + `TagRegistry` | 位 `0..40` 内建；位 `40..128`（88 槽）经 `EntityTags::register_custom(name)` 无冲突动态分配 |
| **着色模型与材质分桶** | `engine-assets` + `render-material` | `ShadingModel(u16)` + `MaterialSchemaRegistry`；`MaterialBinId` + `MaterialPassRegistry` | `0..16` 内建，`>= 16` 动态注册；通过 `add_material_systems_with` 注入自定义分桶着色 Pass |
| **角色移动模式** | `engine-mover` | `ModeId(u32)` + `MovementMode` | `0..1024` 内建，`>= 1024`（`ModeId::custom`/`from_name`）经 `MoverComponent::register_mode` 挂载 |
| **动画状态与图 Trait** | `engine-uaf` | `AnimState(u32)` 动态驻留表 + `TraitRegistry` | `0..11` 内建，`>= 1024` 经 `AnimState::from_name` 线程安全驻留；自定义节点经 `TraitRegistry` 扩展 |
| **UI 命令与遥测节** | `engine-telemetry` / `engine-ui` | 类型擦除 `UiCommand` + `TelemetrySections` (`TypeMap`) | 经 `UiCommand::new<T>` 与 `TelemetrySections::insert<T>` 自由扩展任意命令与观测面板 |

详细扩展规范见 [模块边界、开放注册表与扩展指南](module-boundaries.md)。

---

## 8. 排障与性能分析路径

遇到画面跳动、延迟或帧耗时异常时，建议沿着数据交接边界自上而下定位：

| 现象 | 首选检查边界 | 诊断工具与入口 |
| --- | --- | --- |
| 角色站定抖动、脚滑或转身肢体拖尾 | `MoverComponent` 步号与支撑 → `UafInstance` `PoseCadence` 迟滞与 `JointPlan` → `PhysicalPose` `prev_submitted_root` → `PosePublication` 历史切片与 `motion_vectors` | `--system-graphs`、[动画与物理同步](animation-physics-sync.md)、[engine-uaf 手册](modules/engine-uaf.md) |
| 镜头拉升/转角时建筑突现或闪缺 | `WorldStreaming` 选区 → `RepresentationIndex` HLOD 切换 → `GeometryStreamingSystem` 页预取 → `render-geometry` 两阶段 Hi-Z | `--stream-report`、`--dag-hiz all/none`、[NDAG 剔除](ndag-culling.md) |
| 固定镜头灯光、阴影或反射闪烁 | `HistoryValidity` 历史重置原因 → `MegaLights` 选灯可见性 → `GI12` 探针历史 → `Temporal::Reflection` → `TAA/RR` | `--flicker-audit`、[固定镜头验证](lighting/validation.md) |
| 单 Pass 耗时低但整帧 FPS 低或显存偏高 | `EngineClock` 多步追赶 → `PhysicsReceive` 等待 → `RayScene` 风动模板命中率 → 动态 RDG 瞬态堆节省量 → RHI 跨队列时间线等待 | `--trace`、`--gpu-profile --gpu-overlap`、`--gpu-memory-report`、`--validate-resources` |
