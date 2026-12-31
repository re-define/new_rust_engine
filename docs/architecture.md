# 系统架构与单帧交接

从一帧的输入追到输出，可以分清三类所有权。世界拥有实体和驻留状态。渲染端拥有设备资源及其完成时间线。交互宿主拥有窗口、输入与场景音频。计算池和 I/O 池按职责复用，跨线程交换快照、命令与回执。

| 要解决的问题 | 生产者与消费者 | 何时可见或可回收 |
| --- | --- | --- |
| 大区块进入视野 | I/O 工作者 → 分帧构建 → 世界 | 解码完成仍不可查询，在整区发布时写入位置索引与变更刻度 |
| 活跃角色跨区 | 移动和物理写入 → 迁移屏障 → 提取 | 同一实体只处理最新位置。满池可沿运行时路径搬移或轮转，空块在修复尾行索引后归还 |
| 场景事件到点 | 游戏时钟 → 时间线 → 世界消息 → 播放工作线程 | 只在推进帧派发，每个订阅者独立推进游标 |
| 画面与 HUD | 提取器 → 只读快照 → 渲染系统 → 后处理 | 快照交接后仿真不能改写。设备完成最后一次使用后才能复用 GPU 槽 |
| 控制台操作 | 工作台 → 类型化命令 → 宿主或运行时 | 接收者验证意图。UI 从最新遥测读取处理结果 |

详细字段见[接口契约](contracts-and-interfaces.md)，布局和格式见[数据结构与 ABI](data-structures-and-abi.md)，按包定位见[手册目录](README.md)。

## 六层依赖与包的职责

引擎遵循自底向上的六层无环依赖架构，由 `crates/engine-runtime/tests/module_boundaries.rs` 基于离线 Cargo 元数据与源码扫描强制校验（完整依赖策略见[跨模块接口契约](contracts-and-interfaces.md)）：

```mermaid
flowchart TD
    L5["Layer 5 — 场景包与宿主应用 (5 Crates)<br/>citadel-studio · scene-afterlight · scene-meadow<br/>game-skyway · player-skyway"]
    L4B["Layer 4B — GPU 总装、编辑器与工具 (6 Crates)<br/>engine-runtime · engine-ui · engine-harness<br/>engine-baker · engine-gpu-tests · engine-player"]
    L4A["Layer 4A — 纯 CPU 仿真与场景契约 (1 Crate)<br/>engine-sim"]
    L3["Layer 3 — 去中心化渲染特性层 (8 Crates)<br/>render-geometry · render-material · render-shadow · render-lighting<br/>render-denoise · render-effects · render-post · render-ngx"]
    L2B["Layer 2B — 渲染内核与 Vulkan 后端 (3 Crates)<br/>engine-render-core · engine-rdg · engine-rhi-vulkan"]
    L2A["Layer 2A — 渲染与 RHI 抽象契约 (2 Crates)<br/>engine-render-api · engine-rhi"]
    L1["Layer 1 — 资产与模拟领域层 (7 Crates)<br/>engine-assets · engine-procgen · engine-world<br/>engine-physics · engine-mover · engine-uaf · engine-vfx"]
    L0["Layer 0 — 基础原语、输入、音频、HUD 与构建底座 (8 Crates)<br/>engine-core · engine-gpu-abi · engine-jobs · engine-telemetry<br/>engine-input · engine-audio · engine-hud · engine-shader-build"]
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

| 层级 | Crate 数量 | 包含模块 | 核心职责与关键边界 |
| :--- | :---: | :--- | :--- |
| **Layer 0** | **8** | `engine-core`, `engine-gpu-abi`, `engine-jobs`, `engine-telemetry`, `engine-shader-build`, `engine-input`, `engine-audio`, `engine-hud` | 内存池与代次句柄、GPU 常量单一真相源、任务/I/O 池、遥测协议、Slang 编译与布局断言、视口输入、音频事件和 HUD 绘制列表。 |
| **Layer 1** | **7** | `engine-assets`, `engine-procgen`, `engine-world`, `engine-physics`, `engine-mover`, `engine-uaf`, `engine-vfx` | 资产注册表与 `.ndag`/`.vtex` 烘焙、纯数据 `HiGen`、三态 World Partition + `StaticScene`/`FastGeo` + 分页并行 ECS、双轨物理、Mover 2.0、UAF 动画 VM 与 Niagara 特效编译。无渲染器/Vulkan 依赖；`engine-uaf` 不直接依赖 `engine-mover`/`engine-physics`。 |
| **Layer 2** | **5** | `engine-rhi`, `engine-render-api`, `engine-rhi-vulkan`, `engine-rdg`, `engine-render-core` | 后端无关 `engine-rhi`、渲染公共契约 `engine-render-api`、四阶段多队列图编译器 `engine-rdg`、Vulkan 1.4/1.3 Bindless/BDA/CLAS/PTLAS 后端 `engine-rhi-vulkan`，以及无 `engine-world`/`engine-vfx` 依赖的 `engine-render-core`（持久 `GPUScene`、MegaGeometry `RayScene`、NDAG/SVT/RVT 流式与特性宿主）。 |
| **Layer 3** | **8** | `render-geometry`, `render-material`, `render-shadow`, `render-lighting`, `render-denoise`, `render-effects`, `render-post`, `render-ngx` | 互不依赖的自治 `RenderSystem` 插件，各自管理私有管线与 `FeatureStorage`，仅经 `RenderBlackboard` 与 `prod::*` 令牌协作。全部 8 包无 `engine-world` 依赖；除原生 SDK 桥接器 `render-ngx` 外均无 `engine-rhi-vulkan`/`ash` 依赖。 |
| **Layer 4** | **7** | `engine-sim`, `engine-baker`, `engine-harness`, `engine-ui`, `engine-runtime`, `engine-gpu-tests`, `engine-player` | 仿真、烘焙、评测、工作台、渲染总装、真机测试与独立窗口宿主。宿主共用运行时，独立游戏不需要编辑器或视频编码器。 |
| **Layer 5** | **5** | `scene-afterlight`, `scene-meadow`, `citadel-studio`, `game-skyway`, `player-skyway` | 场景包和游戏库只编排 CPU 内容。Studio 装配内置场景，游戏二进制只链接项目和通用宿主。 |

## 两种交互宿主

[Studio](modules/citadel-studio.md)装配 GPUI、工具面板和内置场景注册表，也可以禁用 `ui` 只运行离线工具。[独立宿主](modules/engine-player.md)只创建一个 Win32 窗口。二者都把 HWND 交给输入模块，让渲染运行时管理交换链。关闭时先停止游戏循环并等待设备收尾，窗口线程最后销毁窗口。

独立应用的游戏库实现 [GameProject](../crates/engine-sim/src/game.rs)。入口把泛型参数传给 `engine_player::run`。清单选择匹配的逻辑和场景，注册表创建世界，系统与提取器由项目安装。流送改变行位置和激活集合，玩法只保存有代次的实体标识。项目在 `PreMovement` 将动作表转成按住状态和按下边缘，可为角色注册[固定步移动策略](modules/engine-mover.md#项目移动策略)。策略状态随 Mover 一起迁移和回滚，最终位移经过物理扫掠，UAF 消费实际运动并产生骨骼姿态。时钟、资产闭包和版本责任见[跨模块契约](contracts-and-interfaces.md)。

开发时从项目和源资产目录加载。发布时从同一个 CPU 世界生成区块、静态渲染目录和几何纹理归档，重新打开暂存目录验证后一次性发布。运行时按 EXE 所在目录定位只读数据。[归档目录](modules/engine-assets.md)分离已发布文件和可写缓存，用户目录不可写时允许只读启动。操作命令集中在[开发与导出](game-projects.md)。

[场景音频](modules/engine-audio.md)沿独立路径输出。`engine-sim` 将游戏时间命中的事件写入世界消息。交互宿主在帧末读取，已登记音频的场景独占一个播放控制线程，Kira 管理设备回调及长音频解码。关停时先断开该场景的命令通道并等待控制线程退出。

## 一帧如何在线程之间交接

交互模式由窗口（UI）、游戏（GT）、物理（PT）、渲染（RT）、RHI 五条主线程协作；GT 与 RT 共享统一的引擎级 `WorkerPool`，后台磁盘读取与解压进入 `IoPool`。无头模式省去 GPUI 窗口线程；资产预览按需使用独立工作线程。GPU 同时在途帧数上限 `MAX_FRAMES_IN_FLIGHT = 2`。

```mermaid
sequenceDiagram
    participant UI as UI Thread (GPUI / Win32)
    participant GT as Game Thread + shared WorkerPool
    participant PT as Physics Thread (Rapier3D)
    participant RT as Render Thread + shared WorkerPool
    participant RHI as RHI Thread (Vulkan 3-Queue)
    participant IO as IoPool (Async Disk Read/LZ4)
    participant AU as 可选的场景音频线程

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
    opt 已启用场景音频
        GT->>AU: 独立游标读取本帧事件和暂停状态
        Note over AU: 加载流、混音控制、停止与回收
    end
```

### 并发隔离与防死锁不变量

1. **统一 Chase-Lev 工作窃取 `WorkerPool` 与限额 `IoPool`**：GT 模拟侧（`NpcMover`、UAF 姿态求值、带 `WaveCost` 门控的 ECS `Schedule`）与 RT 渲染侧（并行管线编译、并行次级命令录制）共享同一 `WorkerPool`，避免线程超配；Worker 派生子任务经线程局部 `ActiveWorker` 直推本地 LIFO 队列，空闲线程经 `Stealer` 偷取；`parallel_for` 通过栈上 `AtomicUsize` 区间游标实现零装箱负载均衡；`IoPool` 按累计字节配额流控防超读。
2. **背压与帧槽**　[物理线程](../crates/engine-physics/src/thread.rs)与[渲染线程](../crates/engine-runtime/src/render_thread/connection.rs)和 GT 之间的命令与回执各用容量为 1 的通道。[RHI 消息通道](../crates/engine-rhi-vulkan/src/rhi_thread.rs)容量为 `MAX_FRAMES_IN_FLIGHT + 4`，还承载控制消息。GPU 在途帧上限由帧槽与时间线约束。
3. **无阻塞输入交换与焦点隔离**：Win32 子类过程仅向 `engine-input` 双 128 槽数组写入视口键鼠事件，短暂加锁交换后在锁外分发；游戏线程采样 XInput 手柄与震动，控制台与视口共享焦点标志（完整契约见[跨模块接口契约](contracts-and-interfaces.md)）。
4. **按需遥测轮询与有序关停**：工作台前台任务每约 16 ms 读取三缓冲遥测与预览，Vulkan 提交独立于 UI 轮询；关闭时先发 `Shutdown`，待游戏线程释放运行时与交换链并断开桥接后再销毁 HWND，RHI 线程另配独立退出通知通道防止异常退出阻塞等待方。

---

## 从仿真到显示的执行顺序

### 游戏主线程（[`WorldSystemGraph` 默认节点](../crates/engine-sim/src/graph/builtin.rs) + `engine_world::Schedule`）

1. **异步物理回收（`PhysicsReceive -> PhysicsFeedback / PhysicsWriteback`）**：取回上一帧动态刚体位姿、接触冲量峰值（`StepImpulses`）与触发器事件，刷新 `QueryWorld` 动态 `Qbvh` 分区。
2. **三态空间流式与程序化生态（`WorldStreaming`）**：
   - `WorldPartition` 依据 `StreamView`、速度与优先级在 `Unloaded / Loaded / Activated` 间迁移；`Loaded` 可分帧构建，激活时复用已有页与实体并发送驻留通知、更新仿真掩码。分帧构建将组件写入未发布的列页，原始载荷持续占用流送预算。移动实体首次离开蓝图块后只迁移空间行，按同一归属回填并回收空块。超过全部流送源的保留范围后，[动态行按当前位置休眠](modules/engine-world.md)，重访生成新句柄，原始槽号同时负责去重。
   - 异步区块队列受 32 项与 512 MiB 逻辑载荷预算约束，严格碰撞需求可接管在途请求与部分构建；`HiGenRuntime` 推进多尺度 `HiGenScheduler` 并将生态散布挂载为零实体的 `FastGeoPage`。
3. **四域独立迟滞激活与 250 桶背景仿真（`AgentActivity`）**：代理句柄集中托管于只读共享的 `AgentRoster`；Physics、Animation、Mover、AI 按各自 `enter_m / exit_m` 滞回圈更新 `SystemActivity` 位掩码；远景个体由 `LodBucketScheduler` 按 250 桶数量配额与 $\pm 10\%$ 抖动周期错峰轮询，休眠代理通过空间候选或事件唤醒。
4. **同步空间查询与并行运动学（`SceneQuery -> NpcMover`）**：构建静态（4 km 原点阈值）与动态（128 m 量化原点）分离的只读 `QueryView`（含多子步平台轨迹与高速刚体速度外推包络），在 `WorkerPool` 并行执行平台跟随（`support_delta` + 离地动量继承）、可插拔模式转换与步内 `RemainingMs` 退还、`MovementModifier`/`SimBlackboard`、4 次迭代 Sweep & Slide、自动上台阶、反作用冲量注入、四阶段翻越探测、2.0 s 轨迹预测及 `StepGraph` 根运动握手。
5. **自适应动画求值与 `UAFMass` 远景切片共享（`EvaluateAnimation -> PhysicalPose`）**：
   - 按屏幕投影像素高度迟滞分级：`Full (> 42/48 px)`、`30 Hz (> 16/20 px)`、`15 Hz`（切换至 16 骨 `distant_lod`），`RigConsumers` 自动裁剪无插槽/物理骨骼角色的末端骨骼 FK。
   - 远景 `> 80 m`、`15 Hz` 且无插槽/物理骨骼/扭曲/模拟图的个体按 `(skeleton, clip_range, 16 相位桶, mirrored)` 共享同一代表求值的 `SkinMatrices` 切片。
   - `WorkerPool` 通过 `thread_local!` `EvaluationVm` 并行执行动画图、三次 Hermite 惯性化、`BlendStack(N=4)`、命名 `InjectionSite`、`OffsetRootBone`/`Steering`/`StrafeWarping`、`InteractionAlignment`、多列 `ChooserTable` 与 8 迭代全身接触 IK。
6. **异步物理分叉与快照提取（`PhysicsSimulation || AnimationPostPhysics -> BoneSockets -> Migration -> ExtractSnapshot`）**：
   - 已烘焙的静态目录保留可重读偏移。`StaticScene` 按需求和缓存预算管理代理几何，`StaticFrame` 与交接历史共同持有网格租约。CPU 冷热位变化只更新对应页，GPU 驻留回执另行提交。
   - FastGeo 挂卸消息不持有页引用，物理绑定对同一页一轮内的变更去重。区块碰撞缺依赖时等待资产就绪，退出时同步移除查询和解算代理。
   - 提交 `PhysicsInputBuffer` 至后台 `PhysicsThread`，主线程并发完成 N-1 物理骨骼融合、插槽变换传播、跨 128 m 区块滞回搬移、`VfxWorld` 帧包编译与 `RvtWorld` 图章推进。
   - 通过 `WorldExtractor` 链组装列式不可变 `RenderSnapshot`（含 `SnapshotExtensions` 与可选 `HudFrame`），并消费渲染线程回传的静态页驻留差集闭合 5 帧 HLOD 预热门控。

### 渲染线程（`RenderSystemGraph` $\to$ `engine-rdg` 四阶段编译）

1. **反馈消费与持久 `GPUScene` 增量同步（`FeedbackReceive -> Upload -> SceneSync`）**：
   - 工作线程并行准备新注册静态网格数据，渲染线程按静态页与预热页顺序发布槽位；`GeometryStreaming` 将首帧驻留链接合入组表，连同 BVH、簇组、描述符与几何页在单次传输批次中以互不重叠的目标范围提交。
   - 解析 GPU 回传请求表，在同一 Staging 批次内原子安装就绪的 `.ndag` 128 KiB 几何页与 `.vtex` `136×136` SVT 瓦片（8 步三线性跨 Mip 淡入）；在 1024 m 量化浮动原点下仅以 100 B `GpuInstancePatch` 散射更新当帧变动动态实体，静态/FastGeo 常驻块零重传。
   - `RayScene` 复用驻留 `.ndag` 物理页构建统一 MegaGeometry 流水线：页安装时由 `ClasPagePool` 构建紧缩 Per-Page NV CLAS 与变形模板，`DagBlasPool` 维护 3 档 GPU-Driven CLOD Cluster-BLAS，`DeformedMegaPool` 统一在 GPU 变形所有蒙皮角色（每名角色 1 个 TLAS 实例）与 22 m 内符合条件的风动植被。顶层在支持硬件上经 `cs_ptlas_emit` 原地更新 128 m 空间分区 PTLAS（按高水位增长，静态页 131,072 槽 + 动态全局区 65,536 槽），或按初始化选定的 `RayAccelBackend::{KhrTlas, StandardKhr}` 回退至 KHR TLAS Refit / 全厂商 KHR BLAS+TLAS。
2. **去中心化特性图录制（15 组内置特性包）**：
   - **可见性与 RVT**：`RvtBakeStage` 增量重绘脏地形页 $\to$ `render-geometry` 双遍 Reverse-Z Hi-Z + 8 叉融合 BVH + 硬件三分箱 Mesh Shader + 24.8 定点软光栅 + 双路径 Nanite 曲面细分 + 64 桶 SGGX 体素 3D DDA $\to$ 输出 64-bit `VisBuffer64`。RVT 静态图集保存干燥底色与静态覆雪遮罩，材质采样时叠加实时调色、积雪与脚印。
   - **延迟材质解析**：`render-material` 8×8 Morton Z 序 7 分箱 $\to$ 解析重心微分 / 2 次迭代位移重心逆解 $\to$ 16 寄存器 SSA 材质 VM $\to$ 16 B/px Slim GBuffer + 运动矢量。
   - **阴影与全局光照**：`render-shadow`（硬件 `RayShadow` 或 15 阶段 5 级联双切片 VSM + SMRT）+ `render-lighting`（`AsyncCompute` 物理天空 LUT / HZB GTAO / 两级 Froxel 光源网格 $\to$ MegaLights 随机多光源 $\to$ 24 级联 `WorldCache` + 波前方向 `RadianceCache` + `Gi12` 屏幕探针二次弹射）+ `render-denoise`（阴影时间滤波、漫反射 À-Trous、镜面虚像点视差时间滤波）。
   - **光学、天空、特效与后处理**：`render-effects` 执行屏幕优先硬件补查混合反射、Snell 电介质透射、积云天穹、环境粒子与 65K Niagara 特效/刀光；`render-post` 执行原生 GCS 5 点 Catmull-Rom TAA（半影调色先与材质对齐）或转交 `render-ngx` 执行 DLAA / DLSS-SR / DLSS-RR，随后完成 64 桶自动曝光、六层 Bloom、ACES 色调映射与调试视图。
   - **画面内叠加**：`HudComposite` 在调试视图之后、`FrameOutput` 之前按 16×16 像素块将 HUD 合成到 LDR 输出（无图元时跳过，不进入曝光、降噪或 TAA 历史）。
3. **四阶段 RDG 编译**：
   - 阶段 1：逆序标记活跃 Pass，按声明顺序输出。剔除时图像按层和 mip 跟踪，缓冲按整体保守保留。建立依赖时再按字节区间区分缓冲冲突。
   - 阶段 2：双趟窗口收紧 + EDF 单调多波次 3 队列（`Graphics / AsyncCompute / Transfer`）Fork/Join 调度 + 3D 向量时钟因果完备性证明；
   - 阶段 3：记录资源寿命并计算图像/缓冲双轨瞬态堆的放置与别名（已录制命令保持当帧地址有效，重排后的布局在下帧绑定目标前生效，配置变更时失效重算）；
   - 阶段 4：32 槽 Split-Barrier 提升 + `MergeRenderPasses` + `WorkerPool` 并行录制连续 Compute 次级命令缓冲，产出 `RhiFramePacket`。

### RHI 提交线程（`RhiThread` Vulkan 1.4/1.3 执行）

- 将同批所有内存屏障、Buffer 屏障与同布局图像屏障按位或折叠为单条全局 `VkMemoryBarrier2`；
- 按 4-Timeline 协议（中间 Graphics 分叉走专用 `fork_timeline`，仅最末 Graphics 批次 Signal 单调帧号 `graphics_timeline`）执行 `vkQueueSubmit2` 与 `vkQueuePresentKHR`，并按已完成时间线无阻塞回收延迟销毁资源、Bindless 槽位与 `StagingRingBuffer` 空间。

---

## 三个容易混淆的时刻

- **读完与可查询**　异步票据完成后，`ready_bytes` 继续包含分帧构建的原始载荷。撤销请求时同时退还预留句柄、隐藏块与临时列页。只有发布后的实体才参与一般查询。
- **跨区与改变组件**　蓝图行第一次离开源区块时迁出区块组件页。此后仅改变空间行与索引，跨区本身不应触发新的原型搬迁。组件增删仍可能改变原型。
- **事件到期与听见声音**　到期由游戏时间确定。设备播放还要经过命令队列、解码和硬件缓冲。`audio status` 可区分时间未到、无设备和解码错误。

## 维护入口

- [核心、VFX 与 HUD 的跨语言布局与磁盘格式](data-structures-and-abi.md)
- [跨模块 Trait、开放注册表与本地边界检查](contracts-and-interfaces.md)
- [模块手册](README.md) · [逐模块审查](module-review.md) · [验证数据](validation.md) · [架构审计记录](architecture-audit.md)
