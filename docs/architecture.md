# NewRustEngine 系统架构全景（System Architecture）

本文描述 Rust 2024 工作区的六层依赖、运行线程与单帧数据流。原有 34 个包维持原分层，视口输入与 HUD 各自独立成包，现有 36 个包。

---

## 1. 六层 36-Crate 单向依赖拓扑

引擎严格遵循自底向上的六层无环依赖架构，由 `crates/engine-runtime/tests/module_boundaries.rs` 在每次测试时以传递依赖闭包与源码扫描强制校验：

```mermaid
flowchart TD
    L5["Layer 5 — 场景包与宿主应用 (3 Crates)<br/>citadel-studio · scene-afterlight · scene-meadow"]
    L4B["Layer 4B — GPU 总装与评测/编辑器/测试 (5 Crates)<br/>engine-runtime · engine-ui · engine-harness · engine-baker · engine-gpu-tests"]
    L4A["Layer 4A — 纯 CPU 仿真与场景契约 (1 Crate, 零 GPU)<br/>engine-sim"]
    L3["Layer 3 — 去中心化渲染特性层 (8 Crates, 互不依赖)<br/>render-geometry · render-material · render-shadow · render-lighting<br/>render-denoise · render-effects · render-post · render-ngx"]
    L2B["Layer 2B — 渲染内核与 Vulkan 后端 (3 Crates)<br/>engine-render-core · engine-rdg · engine-rhi-vulkan"]
    L2A["Layer 2A — 零 Vulkan 渲染与 RHI 契约 (2 Crates)<br/>engine-render-api · engine-rhi"]
    L1["Layer 1 — 资产与模拟领域层 (7 Crates)<br/>engine-assets · engine-procgen · engine-world (含 StaticScene + FastGeo)<br/>engine-physics · engine-mover · engine-uaf · engine-vfx"]
    L0["Layer 0 — 基础原语、输入、HUD、任务调度与构建底座 (7 Crates)<br/>engine-core · engine-gpu-abi · engine-jobs · engine-telemetry<br/>engine-input · engine-hud · engine-shader-build"]
    L5 --> L0
    L4A --> L0
    L4B --> L0
    L3 --> L0

    L5 --> L4A
    L5 --> L4B
    L4B --> L4A
    L4B --> L3
    L4B --> L2B
    L4A --> L2A
    L4A --> L1
    L3 --> L2B
    L2B --> L2A
    L2B --> L1
    L2A --> L1
    L2A --> L0
    L1 --> L0
```

### 六层职责速览

| 层级 | Crate 数量 | 包含模块 | 核心职责与架构隔离铁律 |
| :--- | :---: | :--- | :--- |
| **Layer 0** | **7** | `engine-core`, `engine-gpu-abi`, `engine-jobs`, `engine-telemetry`, `engine-shader-build`, `engine-input`, `engine-hud` | 内存、调度、目录和遥测、原生视口事件与震动、显示列表、Slang 编译及核心、VFX、HUD 共享布局。 |
| **Layer 1** | **7** | `engine-assets`, `engine-procgen`, `engine-world`, `engine-physics`, `engine-mover`, `engine-uaf`, `engine-vfx` | 开放资产注册表、`.ndag` v13 / `.vtex` v5 烘焙、纯数据多尺度 `HiGen`、三态 World Partition + 统一 `StaticScene`/`FastGeo` + 32 KiB 分页并行 ECS、同步双 `Qbvh` 查询 + 异步 Rapier 刚体、Mover 2.0 运动学、UE6 UAF 动画 VM、Niagara 特效帧包编译。**零渲染器 / 零 Vulkan 依赖；`engine-uaf` 与 `engine-mover`/`engine-physics` 零直接依赖**。 |
| **Layer 2** | **5** | `engine-rhi`, `engine-render-api`, `engine-rhi-vulkan`, `engine-rdg`, `engine-render-core` | 零后端依赖的 `engine-rhi`（`RhiDevice`/`RhiBuffer`/`RhiImage`）、**零 Vulkan/零 World 渲染公共接口包 `engine-render-api`**（`RenderSnapshot`/`RenderColumns`/`FrameColumn`/配置/物理曝光/大气/SVT/RVT/`BlackboardSlot`/`SnapshotExtensions`/`DynamicLightPacket`）与 `engine-rdg` 四阶段多队列图编译器；Vulkan 1.3 单 Bindless + 64-bit BDA + `VulkanRhiDevice` + 3 队列/4 Timeline + NV CLAS rev 4 + PTLAS rev 1 后端；**零 `engine-world`/零 `engine-vfx` 依赖**的 `engine-render-core` 持久双端 `GPUScene`、全统一 `.ndag` MegaGeometry + PTLAS 128 m 分区与 KHR 双级回退 `RayScene`、全 9 跨特性信号 `BlackboardSlot` 写审计、共享 `RootPage` NDAG/SVT/RVT 流式与去中心化特性宿主（`resources`/`signals`/`blackboard`/`reconstruction` 零 Vulkan 导入）。 |
| **Layer 3** | **8** | `render-geometry`, `render-material`, `render-shadow`, `render-lighting`, `render-denoise`, `render-effects`, `render-post`, `render-ngx` | 每个渲染特性包各自编译私有 SPIR-V、通过 `PipelineRegistry` / `FeatureStorage` 自治管线与显存，仅通过 `RenderBlackboard`（含强类型 `BlackboardSlot`）与 `prod::*` 令牌交互。**全部 8 个特性包传递零 `engine-world` 依赖且彼此禁止互相依赖；除原生 C++ SDK 桥接器 `render-ngx` 外，其余 7 个特性包禁止依赖 `engine-rhi-vulkan` 或 `ash`**。 |
| **Layer 4** | **6** | `engine-sim`, `engine-baker`, `engine-harness`, `engine-ui`, `engine-runtime`, `engine-gpu-tests` | **完整纯 CPU 零 GPU 仿真与提取运行时 `engine-sim`**（`SimRuntime` 单帧闭环、`ExtractionCache`/`RenderWorld`、`SceneHost`/`SceneBuilder`/`CpuSceneContext`/`WorldSystemGraph`/`WorldExtractor`/`HiGenRuntime`）、纯 CPU 无头烘焙器 `engine-baker`、无头评测/录屏包 `engine-harness`（仅经 `engine-runtime` + `engine-render-api` 门面，零 `engine-ui`/`gpui`/`engine-uaf`/`engine-assets`/`engine-render-core`）、**仅依赖 `engine-telemetry`** 的 GPUI 桌面工作台 `engine-ui`、瘦身组合式 GPU 四线程总装根 `engine-runtime`（`SimRuntime` + `RenderThread` + `StudioState` + 全生命周期 `EnginePlugin`），以及独立零生产依赖的 GPU 集成与光学契约测试包 `engine-gpu-tests`。 |
| **Layer 5** | **3** | `scene-afterlight`, `scene-meadow`, `citadel-studio` | 声明式 `ScenePackage` 场景内容包仅依赖 `engine-sim`（+ `engine-render-api`），传递依赖可经渲染 API 到达抽象 RDG 和 RHI，禁止引入 `engine-runtime`、渲染内核、Vulkan、渲染特性和 UI；`citadel-studio` 为唯一瘦身顶层宿主（`ui` 为可选 Cargo Feature，`--no-default-features` 可零 `gpui` 纯无头编译）。任何 `engine-*` 或 `render-*` 严禁反向依赖 `scene-*`。 |

---

## 2. 跨线程并发与双线程池执行模型

交互模式有窗口、游戏、物理、渲染、RHI 五条主线程。模拟和渲染任务共享一个 `WorkerPool`，后台读取进入 `IoPool`。无头运行省去 GPUI 窗口线程。资产预览按需使用独立工作线程。GPU 同时在途的帧数上限为 2。

```mermaid
sequenceDiagram
    participant UI as UI Thread (GPUI / Win32)
    participant GT as Game Thread + shared WorkerPool
    participant PT as Physics Thread (Rapier3D)
    participant RT as Render Thread + shared WorkerPool
    participant RHI as RHI Thread (Vulkan 3-Queue)
    participant IO as IoPool (Async Disk Read/LZ4)

    UI->>GT: engine-input 交换原生鼠标与键盘队列，Studio 另发类型化命令
    Note over GT: 每帧读取 XInput 并合并动作，按需输出震动
    IO-->>GT: .wcell 的 CellRows 与逻辑载荷字节数
    PT-->>GT: bounded(1) 回收 Frame N-1 PhysicsOutputBuffer
    Note over GT: WorldStreaming -> SceneQuery -> 并行 NpcMover<br/>-> 并行 UAF 动画 VM -> PhysicalPose
    GT->>PT: bounded(1) 提交 Frame N PhysicsInputBuffer
    par 物理后台步进 || 主线程后半帧并发
        Note over PT: Rapier FIXED_DT 子步求解 & 关节投影
    and
        Note over GT: AnimationPostPhysics -> BoneSockets<br/>-> Migration -> ExtractSnapshot
    end
    GT->>RT: bounded(1) 移交不可变 RenderSnapshot，含可选 HUD
    IO-->>RT: 已解码 .ndag 几何页 & .vtex SVT 瓦片
    Note over RT: GPUScene 脏槽同步 -> RayScene 构建<br/>-> RenderSystemGraph -> engine-rdg 四阶段编译<br/>-> WorkerPool 并行录制 Secondary CB
    RT->>RHI: RhiFramePacket (target_tl = N)
    Note over RHI: Sync2 屏障折叠 -> Graphics / AsyncCompute / Transfer<br/>4-Timeline 提交 -> Present -> 时间线延迟回收
    RT-->>GT: 上一提交的指标或当前同步读回
    GT-->>UI: 按订阅组装并发布三缓冲 TelemetrySnapshot
```

### 并发隔离与防死锁不变量

1. **统一引擎级 Chase-Lev 工作窃取 `WorkerPool`**：GT 模拟侧（`NpcMover`、UAF `evaluate_pose_jobs`、ECS `Schedule` 带 `WaveCost` 自适应门控）与 RT 渲染侧（`PipelineRegistry` 并行编译、并行次级命令缓冲录制与光追任务）共享统一 `WorkerPool`，消除 8 核机器上的双池线程超配；Worker 线程派生的子任务与 `ScopedJobGraph` 解锁后继通过线程局部 `ActiveWorker` 直推 Chase-Lev 本地 LIFO 双端队列（其他空闲 Worker 经 `Stealer` 偷取），`parallel_for` 基于栈上 `AtomicUsize` 区间游标实现零装箱负载均衡；`IoPool` 强制累计字节配额防超读。
2. **背压有界单步通道（`bounded(1)`）**：`GT -> PT`、`GT -> RT` 与 `RT -> RHI` 均采用有界深度控制（GPU 端严格限制 `MAX_FRAMES_IN_FLIGHT = 2`），既实现 CPU-GPU 全重叠吞吐，又防止输入到显示的帧延迟失控累积。
3. Win32 窗口子类过程只收集视口键鼠事件。`engine-input` 使用两个可容纳 128 项事件的数组，短暂加锁交换后在锁外分发。游戏线程采样手柄、处理震动，在切场景重建前后各重置一次输入。控制台与视口共享焦点标志，失焦和溢出会释放持续状态。
4. 默认画面下无侧栏。GPUI 管理控制台、面板与预览窗口，`UiCommand` 负责工具指令。`TelemetrySections` 按订阅生成分区、环境、控制、GPU 和时间线数据。基本帧统计和工程变更通知保持可用。打开时间线后，下一次异步渲染回执才含资源名称。显式抓图表时不依赖面板。 项目命令绑定签发时的会话，在同一批次和异步文件选择中都校验代次。切换有未保存改动的项目时由用户选择如何处理清单。
5. 工作台通过 GPUI 前台任务每隔约 16 ms 读取一次遥测和预览。主窗最小化时继续处理消息，Vulkan 提交独立于该任务。关闭时先发 `Shutdown`，等游戏线程释放运行时和交换链、断开遥测桥，再销毁 HWND。RHI 工作线程另有一条独立的退出通知，防止错误退出后仍由队列持有发送端而使等待方卡住。

---

## 3. 单帧端到端生命周期（End-to-End Frame Lifecycle）

### 3.1 游戏主线程（[`WorldSystemGraph` 默认节点](../crates/engine-sim/src/graph/builtin.rs) + `engine_world::Schedule`）

1. **异步物理回收（`PhysicsReceive -> PhysicsFeedback / PhysicsWriteback`）**：取回上一帧完成的动态刚体位姿、接触冲量峰值（`StepImpulses`）与触发器事件，更新 `QueryWorld` 动态 `Qbvh` 分区。
2. **三态空间流式与程序化生态（`WorldStreaming`）**：
   - `WorldPartition` 根据 `StreamView`、速度和来源优先级选择 `Unloaded / Loaded / Activated`。`Loaded` 可分帧隐式构建，激活时复用已有页和实体，仍需按行发送驻留通知和维护仿真掩码。
   - 异步区块队列最多保留 32 个请求，按 512 MiB 预算准入。工人线程解码后回传实际逻辑字节。严格碰撞需求复用在途请求与部分构建。空间存储在插入、移除和状态变更时维护驻留数，访问候选时记录是否有滞留计时。稳定视角无需再次扫描全部驻留区块。
   - `HiGenRuntime` 推进多层级 `HiGenScheduler`，将新生成的植被/岩体挂载为零 ECS 实体的 `FastGeoPage`。
3. **四域独立迟滞激活与 250 桶背景仿真（`AgentActivity`）**：所有代理实体句柄统一托管于 `World` 原生 `AgentRoster` 资源；Physics、Animation、Mover、AI 各自按独立的 `enter_m / exit_m` 水平滞回圈激活 `SystemActivity` 位掩码；远景非活跃个体由 `LodBucketScheduler` 按 250 桶硬数量配额与 $\pm 10\%$ 抖动周期错峰轮询。
   - 名单只读时由多个系统共享，结构发生变更才复制。休眠代理通过空间候选或事件唤醒。按页过滤 `query_activated` 与按仿真域过滤 `query_domain` 分别控制世界可见性和具体系统的工作集。
4. **同步空间查询与并行运动学（`SceneQuery -> NpcMover`）**：构建三维 128 m 动态原点与 4 km 宽容静态原点分离的只读 `QueryView`（含多子步运动学平台轨迹、高速动态刚体速度外推包络与 `SweepHit::{surface_normal, started_penetrating}`），在 `WorkerPool` 中并行执行移动平台基底刚体跟随（`support_delta` + 离地切向/抬升动量继承）、可插拔 `MovementTransition` 与步内 `RemainingMs` 时间退还、`InstantMovementEffect` / `MovementModifier`（含层级 `GameplayTag` 取消与 `StanceModifier`）/ `SimBlackboard`、胶囊体 4 次迭代 Sweep & Slide、自动上台阶、可选 `GroundReactionConfig` 动态刚体反作用冲量注入、四阶段 Vault/Mantle 探测、2.0 s 过去+模式推演未来轨迹预测以及经全 3D `mesh_root_rot` 共轭变换的 `StepGraph` 固定步 UAF 根运动握手。
5. **屏幕像素高度自适应动画求值与 `UAFMass` 远景人群切片复用（`EvaluateAnimation -> PhysicalPose`）**：
   - 按角色投影像素高度迟滞分级：`Full (> 42/48 px)`、`30 Hz (> 16/20 px)`、`15 Hz`（自动切换至深度 $\le 2$ 的 16 骨轮廓 `distant_lod`）；
   - `RigConsumers` 自动识别无需挂件插槽或物理骨骼的角色并裁剪手指等末端骨骼 FK；
   - 对 `> 80 m`、`15 Hz` 无插槽/物理骨骼/扭曲/模拟图的远景人群按 `(skeleton, clip_range, 16 相位桶, mirrored)` 仅求值 1 个桶代表，其余角色直接零拷贝别名共享其 `SkinMatrices` 切片；
   - `WorkerPool` 通过 `thread_local!` 栈式 `EvaluationVm` 无锁并行求值动画图、三次 Hermite 惯性化、有界 `BlendStack`（`N=4` 溢出 DeadBlend 折叠）、命名运行时 `InjectionSite`、`OffsetRootBone`/`Steering`/`StrafeWarping` 三件套、对称双人 `InteractionAlignment`、多列 `ChooserTable` 与 8 次迭代全身接触 IK。
6. **异步物理分叉与渲染快照提取（`PhysicsSimulation || AnimationPostPhysics -> BoneSockets -> Migration -> ExtractSnapshot`）**：
   - 将封存的 `PhysicsInputBuffer` 送入后台 `PhysicsThread`；
   - 主线程并行完成 N-1 物理骨骼融合、插槽层级变换传播、跨 128 m 区块空间行滞回搬移、`VfxWorld` 相机相对帧包编译、`RvtWorld` 图章推进，最终提取列式 `FrameColumn<T>` 不可变 `RenderSnapshot`（并消费渲染线程回传的静态页驻留差集闭合 5 帧 HLOD 预热门控）。
   - 场景通过 `WorldExtractor` 将 `engine_sim::HudFrame` 放进 `SnapshotExtensions`。若用户打开内置诊断，运行时在同一个列表后追加信息，保留生产者持有的共享数据。

### 3.2 渲染线程（`RenderSystemGraph` $\to$ `engine-rdg` 四阶段编译）

1. **反馈消费与持久 `GPUScene` 增量同步（`FeedbackReceive -> Upload -> SceneSync`）**：
   - 首次加载多个静态网格时由工作线程分批准备 CPU 数据，渲染线程按静态页、预热页的原有顺序发布槽位。`SceneTransfer` 准备网格表和基础缓冲。`GeometryStreaming` 先把首帧驻留链接合入新组表，再把 BVH、簇组、描述符和页数据放进同一个帧传输批次。每个目标范围只写一次，不再逐资产等待独立传输。
   - 解析 GPU 回传的开放寻址请求表（`32,776 B`），在同一 Staging 批次内原子安装就绪的 `.ndag` 128 KiB 几何页（同步修补 `resident_page_cluster` 与父集群 `STREAMING_LEAF` 位）及 `.vtex` `136×136` SVT 瓦片（开启 8 步三线性跨 Mip 渐变）；
   - 在 `1024 m` 量化浮动原点下，仅将本帧变动的动态实体打包为 100 B 零填充 `GpuInstancePatch` 散射更新，静态/FastGeo 常驻块零重传；
   - `RayScene` 与 `GeometryStreamingSystem` 共享同一套 `.ndag` 物理页与全统一 **MegaGeometry** 流水线：页安装时由 `ClasPagePool` 直接构建并紧缩 Per-Page NV CLAS 与蒙皮/风场 `TriangleClusterTemplate`；静态网格（含小道具、体素树保底粗三角常驻切面与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理）经 `DagBlasPool` 维护 3 档 GPU-Driven CLOD Cluster-BLAS；所有蒙皮角色（含 `UAFMass` 共享骨骼切片的人群 NPC，每名角色仅 1 个 TLAS 实例）与近场风场植被经 `DeformedMegaPool` 统一在 GPU 上直读 `.ndag` 变形实例化；顶层在支持硬件上经 `cs_ptlas_emit` 写入单份常驻原地 **PTLAS**（静态 128 m World Partition 空间分区 + 动态 `PTLAS_PARTITION_GLOBAL`），非 PTLAS 硬件或类型化运行时配置 `RayAccelBackend::{KhrTlas, StandardKhr}`（CLI `--ray-backend khr-tlas` / `--ray-backend khr`）无缝回退至共享 `PersistentRayPool` KHR TLAS Refit 或全量厂商无关 KHR BLAS+TLAS。
   - 光追实例池将静态页和动态实例分开计数。静态页上限为 131,072 个实例，动态全局区保留 65,536 个槽。两者共享稳定的自定义实例 ID 和绑定表。PTLAS 按实际高水位增长，扩容时重发所有常驻槽。
   - 光追加速后端在创建 GPU 场景时决定。变更后端需重新创建场景。自动模式和 KHR TLAS 搭配 NV CLAS 时，22 m 内符合条件的行才使用风动姿态。其他行保留静态几何，共用相位的远景不会跟随近景更新。
2. **去中心化特性图录制（15 组内置特性包）**：
   - **可见性与 RVT**：`RvtBakeStage` 增量重绘脏地形页 $\to$ `render-geometry` 双遍 Reverse-Z Hi-Z + 8 叉双层融合 BVH + 硬件三分箱 Mesh Shader + 24.8 定点软光栅 + 双路径 Nanite 曲面细分 + 64 桶 SGGX 体素 3D DDA $\to$ 输出单一 64-bit `VisBuffer64`。静态图集保存干燥底色和覆雪遮罩，材质采样时再应用当帧调色、覆雪及局部脚印。
   - **延迟材质解析**：`render-material` 8×8 Morton Z 序 7 分箱 $\to$ 解析重心微分 / 2 次迭代位移重心逆解 $\to$ 16 寄存器 SSA 材质 VM $\to$ 16 B/px Slim GBuffer + 运动矢量。
   - **阴影与全局光照**：`render-shadow`（硬件 `RayShadow` 或 15 阶段 5 级联双切片 VSM + SMRT）+ `render-lighting`（`AsyncCompute` 物理天空 LUT / HZB GTAO / 两级 Froxel 光源网格 $\to$ MegaLights 随机多光源直接光 $\to$ 24 级联空间哈希 `WorldCache` + 三段式波前方向 `RadianceCache` + `Gi12` 屏幕探针与二次弹射）+ `render-denoise`（阴影时间滤波、漫反射 À-Trous、镜面虚像点视差时间滤波）。
   - **光学、天空、特效与后处理**。`render-effects` 默认先查屏幕空间反射，置信度不足时用硬件光追补查。该模块还处理电介质透射、积云天穹、环境粒子、Niagara 特效与刀光。`render-post` 负责 GCS 5 点 Catmull-Rom TAA，或交给 `render-ngx` 执行 DLAA、DLSS-SR 和 DLSS-RR。开启原生 TAA 时，半影调色先与同一位置的材质采样对齐，再进入时域重构、64 桶测光与六层 Bloom。其他重构模式在色调映射阶段执行半影调色。最后输出 ACES 色调映射结果。
   - `render-post` 的 `HudComposite` 在重构、色调映射和调试视图之后读写 LDR 输出，随后交给 `FrameOutput` 呈现或读回。覆盖区域按 16×16 像素分块。没有图元时不分发合成任务。HUD 不进入曝光、降噪或 TAA 历史。
3. **四阶段 RDG 编译**：
   - 阶段 1：二维子资源/字节子区间覆盖感知反向死 Pass 剔除（被剔除特性的 `Deferred` 闭包零执行）；
   - 阶段 2：双趟窗口收紧 + EDF 单调多波次 3 队列（`Graphics / AsyncCompute / Transfer`）Fork/Join 调度 + **3D 向量时钟因果完备性证明**；
   - 阶段 3 采样资源寿命并计算图像、缓冲两类瞬态堆的放置和别名。已录制的命令继续引用本帧资源。更新后的布局在下一帧绑定目标前应用，配置变化会使旧布局失效。
   - 阶段 4：32 槽 Split-Barrier 提升 + `MergeRenderPasses`（序言屏障上提 / 尾声事件下沉）+ `WorkerPool` 并行录制连续 Compute 次级命令缓冲，产出 `RhiFramePacket`。

### 3.3 RHI 提交线程（`RhiThread` Vulkan 1.3 执行）

- 将同批所有内存屏障、Buffer 屏障与同布局图像屏障按位或**折叠为单条全局 `VkMemoryBarrier2`**；
- 按 4-Timeline 协议（中间 Graphics 分叉走专用 `fork_timeline`，仅最末 Graphics 批次 Signal 单调帧号 `graphics_timeline`）执行 `vkQueueSubmit2` 与 `vkQueuePresentKHR`，并按已完成时间线无阻塞回收延迟销毁资源、Bindless 槽位与 `StagingRingBuffer` 空间。

---

## 4. 延伸阅读

- [核心、VFX 和 HUD 的跨语言布局与磁盘格式](data-structures-and-abi.md)
- [跨模块 Trait、消息与本地边界检查](contracts-and-interfaces.md)
- 架构、数据结构与接口深度重构审计报告：[architecture-audit.md](architecture-audit.md)
- [36 个模块手册](README.md)、[逐模块审查](module-review.md) 与 [验证数据](validation.md)
