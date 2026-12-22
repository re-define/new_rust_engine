# `NewRustEngine` 全景架构与端到端帧流水线

> 本文档完整呈现 `NewRustEngine` 的 **6 层 26 Crate 依赖拓扑**、**五线程 + 双隔离工作池帧重叠流水线**、**从输入到 Swapchain 呈现的端到端单帧数据流**、**跨子系统核心数学基础**以及 **RTX 5070 真机实测基线**。

[返回文档中心](./README.md) · [**交互式可视化架构网页**](./architecture.html) · [26 个模块总索引](./modules.md) · [模块依赖边界与 CI 守卫](./module-boundaries.md) · [基础设施与并发原语](./infrastructure.md) · [系统依赖与执行图](./system-graphs.md)

---

## 1. 设计哲学与核心架构支柱

`NewRustEngine` 面向超大规模开放世界与高密度动态场景（如 Afterlight 175,481 实例 / 14.43 亿源三角 / 13,992 局部灯，以及 Kovir 1,393 株 12 骨风动植被与 65 名双骨架 UAF 角色），确立了五条贯通全栈的架构第一性原理：

1. **双 ECS 读写隔离（World ECS $\neq$ Render ECS）**：游戏逻辑存储（[`engine-world`](./modules/engine-world.md)）严禁引入任何物理、动画、移动或渲染执行器；渲染侧（[`engine-render-core`](./modules/engine-render-core.md)）绝不直接持有 `&World` 或实体裸指针，双方仅通过块版本号缓存的不可变 `RenderSnapshot` 与可回收 `SnapshotBuffers` 跨线程交接。
2. **去中心化渲染特性装配**：全部 8 个 `render-*` 特性包彼此**零直接依赖**，核心 7 包各自通过 `build.rs` + [`engine-shader-build`](./modules/engine-shader-build.md) 独立编译所属 Slang 着色器；其中 6 个包生产零 `engine-rhi-vulkan` / `ash` 依赖，全部管线由 [`engine-runtime`](./modules/engine-runtime.md) 在 `default_render_systems()` 中按逻辑产品读写契约装配。
3. **因果分离的同步查询与异步求解**：物理空间查询（`QueryWorld`，静/动分离双 `Qbvh`）在游戏线程同步更新并签发当前帧 `QueryStamp(N)`，保证角色移动与翻越探测零延迟；重负载刚体与关节约束（`RapierBackend`）则在独立 `PhysicsThread` 异步执行，以 `PhysicsStamp(N-1)` 跨帧重叠回收，配合帧 $N-1$ 根变换补偿实现高速转身零拖影。
4. **双精度大世界坐标（LWC）分级相对化**：世界坐标与运动契约统一使用 IEEE-754 `f64`（`DVec3`），而在物理求解器（128 m 量化 / 256 m 迟滞浮动原点）、渲染场景（1024 m 量化 `GpuSceneCache` 原点）与相机运动矢量（当前帧相机原点 $\mathbf{c}_N$）分层减基降精至 `f32`，在千万米级大世界中彻底根除浮点抖动与重投影漂移。
5. **非阻塞全链路无锁通信与硬件级可验证性**：UI 主线程（`gpui 0.2.2`）仅通过无锁 `UiBridge`（双无界 MPSC + Wait-Free 单字节 `TripleBuffer`）与后台交互；Vulkan 后端内置单调代次 `ResourceValidation` 审计器与四条时间线信号量 DAG，确保零 UAF、零显存泄漏与防拖放死锁呈现。

---

## 2. 六层 26-Crate 依赖有向无环图（DAG）

下图精确对应当前工作区 [`Cargo.toml`](../Cargo.toml) 的生产依赖拓扑（不包含 `[dev-dependencies]` 与构建期 `[build-dependencies]`；全部 8 个渲染包在构建期额外引用 `engine-shader-build`，全部边均经 [`module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) CI 审计）：

```mermaid
flowchart TB
    subgraph L5["Layer 5 · 场景包与顶层总装宿主 (3 Crates)"]
        CS["citadel-studio (唯一 Composition Root)"]
        SA["scene-afterlight"]
        SK["scene-kovir"]
    end

    subgraph L4["Layer 4 · 运行时编排与非阻塞 Studio UI (2 Crates)"]
        RT["engine-runtime (WorldSystemGraph + Render装配)"]
        UI["engine-ui (gpui 0.2.2 + ViewportSurface)"]
    end

    subgraph L3["Layer 3 · 去中心化渲染特性包 (8 Crates · 彼此零互依赖)"]
        RG["render-geometry"]
        RM["render-material"]
        RS["render-shadow"]
        RL["render-lighting"]
        RD["render-denoise"]
        RE["render-effects"]
        RP["render-post"]
        RN["render-ngx (可选 DLSS/RR)"]
    end

    subgraph L2["Layer 2 · RHI 抽象、Vulkan 1.3 后端与渲染内核 (3 Crates)"]
        RC["engine-render-core (Render ECS + RDG + RayScene)"]
        VK["engine-rhi-vulkan (Vulkan 1.3 + RhiThread)"]
        RHI["engine-rhi (零 ash/WSI 纯契约)"]
    end

    subgraph L1["Layer 1 · 资产烘焙、程序化与世界仿真 (6 Crates)"]
        W["engine-world (ECS + World Partition)"]
        PH["engine-physics (QueryWorld + RapierBackend)"]
        MV["engine-mover (Mover 2.0)"]
        UAF["engine-uaf (UE6 UAF)"]
        PR["engine-procgen (3D 植被/岩体/HiGen)"]
        AS["engine-assets (NDAG v12 + VTEX v5)"]
    end

    subgraph L0["Layer 0 · 核心原语、并发、遥测与着色器构建 (4 Crates)"]
        TEL["engine-telemetry (GPU/VRAM + UiBridge)"]
        JOB["engine-jobs (WorkerPool + TripleBuffer + IoPool)"]
        CORE["engine-core (Handles + Arena + Clock + SystemGraph + Motion)"]
        SB["engine-shader-build (构建期 build-dep · 零运行时链接)"]
    end

    CS --> RT
    CS --> UI
    CS --> SA
    CS --> SK
    CS --> RN
    SA --> RT
    SK --> RT

    UI --> TEL

    RT --> RG
    RT --> RM
    RT --> RS
    RT --> RL
    RT --> RD
    RT --> RE
    RT --> RP
    RT --> RC
    RT --> VK
    RT --> W
    RT --> PH
    RT --> MV
    RT --> UAF
    RT --> TEL

    RG --> RC
    RM --> RC
    RS --> RC
    RL --> RC
    RD --> RC
    RE --> RC
    RP --> RC
    RN --> RC

    RS --> VK
    RN --> VK

    RC --> VK
    RC --> W
    RC --> AS
    RC --> TEL
    RC --> JOB
    VK --> RHI
    VK --> TEL
    VK --> CORE

    PR --> AS
    W --> JOB
    W --> CORE
    PH --> AS
    PH --> CORE
    MV --> PH
    MV --> CORE
    UAF --> AS
    UAF --> JOB
    UAF --> CORE
    AS --> CORE

    TEL --> JOB
    TEL --> CORE
    JOB --> CORE
```

> 关键边界特征：
> - **`render-*` 之间零边**、**`engine-render-core` 不指向任何 `render-*`**；
> - **`engine-uaf` 不指向 `engine-mover` 或 `engine-physics`**（经 `engine-core::motion` 在 `engine-runtime` 桥接）；
> - **`engine-world` 不指向任何执行器**（`physics` / `mover` / `uaf` / `render-core`）；
> - **`engine-ui` 唯一内部生产依赖为 `engine-telemetry`**，彻底切断 UI 与引擎后端的编译与运行耦合；
> - 完整规则列表与 26×26 禁止依赖矩阵见 [docs/module-boundaries.md](./module-boundaries.md)。

---

## 3. 五线程 + 双隔离工作池帧重叠流水线

引擎将单帧拆分为 **5 条常驻角色线程 + 1 组有界阻塞 IO 池 + 2 个物理隔离的 Rayon 工作窃取池**，在 `MAX_FRAMES_IN_FLIGHT = 2`（帧槽 $s(N) = N \bmod 2$）约束下，稳定维持四级帧重叠与跨帧异步物理重叠：

$$
\text{UI}(\text{Display}) \;\parallel\; \text{GT}(N+1) \;\parallel\; \text{RT}(N) \;\parallel\; \text{RHI}(N) \;\parallel\; \text{GPU}(N-1), \qquad \text{PhysicsThread}(\text{Frame } N) \;\parallel\; \text{GT}_{\text{tail}}(N) \cup \text{GT}_{\text{head}}(N+1)
$$

### 线程归属与有界队列拓扑

| 线程 / 池名称 | 归属 Crate | 独占状态与职责 | 跨线程同步边界 |
| :--- | :--- | :--- | :--- |
| **OS / UI 主线程** | `engine-ui` (`gpui 0.2.2`) | 窗口事件循环、Win32 `WS_POPUP` 视口定位与指针捕获、5 大检视面板重绘 | 无界 MPSC 发送 `InputEvent`/`UiCommand`；Wait-Free `TripleBuffer::latest()` 读 `TelemetrySnapshot`；`AtomicU64` 合并视口尺寸 |
| **游戏线程（GT：`engine-game-thread`）** | `engine-runtime` | 独占 `&mut World`、`EngineClock`、25 节点 `WorldSystemGraph`、`QueryWorld` 同步写边界、`ExtractionCache` | `bounded(1)` 与 `PhysicsThread` / `RenderThread` 交换回收缓冲；`TripleBuffer::publish()` 发布遥测 |
| **游戏工作池（`engine-game-worker`）** | `engine-jobs::WorkerPool` | $W_{\text{game}} = \operatorname{clamp}(\text{cores}, 2, 8)$；并行执行 `SceneJob` 波次、`NpcMover`、`UafInstance` 姿态评估 | 与渲染池物理隔离，杜绝窃取 Vulkan CommandPool 槽位 |
| **异步物理线程（`engine-physics-thread`）** | `engine-physics::PhysicsThread` | 独占 `RapierBackend`（60 Hz 固定子步刚体、接触、关节与 LWC 重基） | `bounded(1)` 接收 `PhysicsInputBuffer` 并回传 `PhysicsOutputBuffer`（循环复用容量） |
| **渲染线程（RT：`RenderThread`）** | `engine-runtime` + `engine-render-core` | 独占 `GpuSceneCache`、`RayScene`、几何/纹理流送管理器、16+ 渲染系统与 RDG 四阶段编译 | 仅等待 `slot_in_flight_tl[N mod 2]`（即 $T_{N-2}$），绝不阻塞 $N-1$；`bounded(6)` 投递 `RhiFramePacket` |
| **渲染工作池（`engine-render-worker`）** | `engine-jobs::WorkerPool` | $W_{\text{render}} = \operatorname{clamp}(W_{\text{game}}, 2, 6)$；并行录制 `SecondaryRecorder` 命令缓冲 | `worker_index` 严格一对一索引 `WorkerCommandPools[worker][slot]` |
| **RHI 提交线程（`engine-rhi-thread`）** | `engine-rhi-vulkan::RhiThread` | 独占 `vkQueueSubmit2`、`vkQueuePresentKHR`、延迟销毁队列、`BindlessHeap` 回收与交换链重建 | 4 条 64-bit Timeline Semaphores（$T_G, T_C, T_X, T_F$）+ 100 ms 有界 `vkAcquireNextImageKHR` |
| **共享阻塞 IO 池（`engine-io-{i}`）** | `engine-jobs::IoPool` | 1–32 独立阻塞线程，按车道独立配额服务 `.wcell`、`.ndag` 128 KiB 页、`.vtex` 瓦片磁盘读与 LZ4/CRC32 解码 | 全局 256 槽老化优先级队列 + 每线程 16 槽代次文件句柄缓存；非阻塞 `IoTicket::poll()` 回收 |

### 跨线程单帧流水线时序图

```mermaid
sequenceDiagram
    participant UI as "UI 主线程 (gpui 0.2.2)"
    participant GT as "Game Thread (GT)"
    participant GW as "engine-game-worker"
    participant PT as "PhysicsThread (Rapier)"
    participant IO as "IoPool (WorldCell / NDAG / VTEX)"
    participant RT as "RenderThread (RT + render-worker)"
    participant RHI as "RhiThread (Vulkan 1.3 Multi-Queue)"

    UI->>GT: "InputEvent / UiCommand (无界 MPSC)"
    GT->>PT: "collect_previous_output() 收割 Frame N-1 (PhysicsStamp N-1)"
    PT-->>GT: "PhysicsOutputBuffer + 回收 InputBuffer"
    GT->>IO: "poll() 回收异步 .wcell 分块并按帧预算 Build::step()"
    GT->>GW: "WorldSystemGraph 波次: SceneJobs / NpcMover / UAF PoseJob"
    GW-->>GT: "权威 Transform / 胶囊更新 / 骨骼调色板"
    GT->>PT: "submit_step(Frame N) 异步投递 60 Hz 固定子步"
    Note over PT: "与 GT 尾部及 Frame N+1 头部重叠求解 Rapier 动力学"
    GT->>RT: "collect_pending() 回收 Frame N-1 指标与 SnapshotBuffers"
    RT-->>GT: "RenderThreadMetrics + Retired SnapshotBuffers"
    GT->>RT: "send RenderFrame(Frame N 不可变 RenderSnapshot) [bounded(1)]"
    GT->>UI: "TripleBuffer::publish(TelemetrySnapshot) [Wait-Free AtomicU8]"
    UI->>UI: "on_next_frame -> telemetry_rx.latest() 重绘 5 面板"
    Note over GT: "GT 零等待立即开始 Frame N+1"

    RT->>RHI: "wait_frame(T_G >= slot_tl[N mod 2]) 仅等待 Frame N-2"
    RT->>IO: "poll() 安装 .ndag FixupChunk 与 .vtex BC5/BC7 物理瓦片"
    RT->>RT: "GpuSceneCache 脏补丁 + RayScene + 8 特性包录制 + 四阶段 RDG 编译"
    RT->>RHI: "submit_async(RhiFramePacket N) [bounded(6)]"
    RHI->>RHI: "Transfer (T_X) -> Graphics (T_G / T_F) || AsyncCompute (T_C) -> Sync2 折叠 -> Present"
```

---

## 4. 端到端单帧全链路数据流（从输入到呈现）

单帧数据从操作系统键鼠输入出发，依次穿越 **模拟世界阶段（GT）**、**快照提取边界（GT→RT）**、**渲染图编排与特性执行（RT）** 以及 **多队列提交与交换链呈现（RHI→GPU）** 四个阶段：

```mermaid
flowchart TD
    subgraph S1["阶段 1 · 输入采集、时钟裁决与 25 节点世界模拟 (GT)"]
        In["OS 键鼠 / Win32Viewport DPI 归一化输入 + UiCommand"] --> Clk["EngineClock::advance() (60 Hz StepPlan + alpha + history_epoch)"]
        Clk --> PR["PhysicsReceive -> PhysicsFeedback -> PhysicsWriteback (回收 N-1)"]
        PR --> Stream["WorldStreaming (四态迟滞 + 视锥前瞻 + .wcell v3 分帧 Build + FastGeo)"]
        Stream --> Act["AgentActivity (四级活动集 + 250 桶 MassLOD) -> PhysicsBindings -> SceneQuery (QueryStamp N)"]
        Act --> Move["NpcMover (60 Hz Sweep-and-Slide + 翻越探测 + 屏幕高度降频) -> CharacterQueries"]
        Move --> Anim["EvaluateAnimation (RigConsumers 裁剪 + 12 骨风场 + UAF VM / PoseSearch / IK)"]
        Anim --> PhysB["PhysicalPose -> BoneQueries -> PhysicsSimulation (投递 Frame N) -> AnimationPostPhysics"]
        PhysB --> Late["BoneSockets -> LateTransform -> Migration (跨 64 KiB 块 O(1) 迁移)"]
    end

    subgraph S2["阶段 2 · 双 ECS 增量提取与快照交接 (GT -> RT)"]
        Late --> Ext["ExtractionCache::extract (块版本号缓存 + FastGeo O(1) + StaticScene HLOD 淡入)"]
        Ext --> Pub["PosePublication (稳定槽位休眠调色板零拷贝复用) + 相机相对历史 VP 矩阵"]
        Pub --> Snap["不可变 RenderSnapshot"]
    end

    subgraph S3["阶段 3 · Render ECS、GPU Scene、特性渲染包与四阶段 RDG (RT)"]
        Snap --> Sync["FeedbackReceive -> InstanceSync (1024 m LWC + 128 B 脏补丁 + 8x8x8 空间哈希)"]
        Sync --> StrmGPU["GeometryPrefetch / .ndag FixupChunk 流送 + SVT/RVT 物理瓦片上传 + RayScene (CLAS / KHR BLAS + FarFieldTlas)"]
        StrmGPU --> Geo["render-geometry: 两趟 Hi-Z + 8-Way BVH + Mesh / 24.8 SW / SGGX 砖 -> vis64_buf"]
        Geo --> Mat["render-material: 7 桶 Shading Binning + 解析偏导 + 材质 VM -> 16 B/px GBuffer + Motion"]
        Mat --> Shad["render-shadow: 硬件 RayQuery 或 5 级 VSM + SMRT -> ShadowMask"]
        Shad --> DenS["render-denoise: TemporalShadow -> FilteredShadow"]
        DenS --> Lgt["render-lighting: 大气 LUT / GTAO / LightGrid (AsyncCompute) + MegaLights + WorldCache + Gi12/Irradiance"]
        Lgt --> DenD["render-denoise: RelaxAtrous (间接光 À-Trous + 合成 -> ResolvedLighting)"]
        DenD --> Fx["render-effects: 体积雾 + SSR/RT/ReSTIR 反射 -> TemporalReflections -> 透射 -> 大气与 PCG 粒子 -> hdr_color"]
        Fx --> Post["render-post (+ 可选 render-ngx): Guides -> GCS TAA / DLSS-RR -> 自动曝光 -> 6 级 Bloom -> CAS + ACES -> ldr_output"]
        Post --> Rdg["GpuSystemGraph::compile (死 Pass 裁剪 -> Fork/Join -> 1D 区间瞬态别名 -> Lowering/Merge)"]
    end

    subgraph S4["阶段 4 · Vulkan 1.3 多队列提交与呈现 (RHI -> GPU)"]
        Rdg --> Fold["Sync2 全局内存屏障折叠 (-47.5%~49.5%) + ResourceValidation 单调代次预留"]
        Fold --> Submit["Transfer (DMA) -> Graphics || AsyncCompute (4 Timeline Semaphores) -> Swapchain Present"]
    end
```

### 关键跨阶段内存与所有权不变量

1. **零裸指针跨区边界**：外部系统仅持有 64-bit `EntityId`；`engine-world` 跨 64 KiB 块迁移只移动 88 B 空间行（`EntityId + EntityTags + Transform + Bounds`），32 KiB 组件原型页不动；静态环境通过 `FastGeoPage` 与 `StaticScene` 彻底绕过 ECS 实体分配。
2. **增量零重传 GPU 同步**：只要相机处于同一 $1024\text{ m}$ 量化格内，静态实例生成的 112 B `GpuDrawInstance` 与上帧缓存严格 bit-identical，仅变更槽位以 128 B `GpuInstancePatch` 散射更新；同样，休眠角色在 `PosePublication` 中直接复用回收缓冲槽位，消除无效蒙皮上传。
3. **瞬态显存别名安全**：RDG 自动分析 13 个内置瞬态图像与插件声明瞬态图的图形/异步计算双管线生命周期，通过首次适应 1D 字节区间装箱共享物理堆，交接重叠字节区时自动插入 `MemoryBarrierDesc`（例如 `gtao_filtered` 物理显存安全复用给 `resolved_lighting`，镜面遮蔽值经 `.a` 通道无损透传）。
4. **全路径水密无裂隙流送**：`.ndag` v12 满足 $\text{page}(\text{parent}) \le \text{page}(\text{child})$ 无环偏序，`FixupChunk` 与页数据在同一 Transfer 批内先写页体再翻动父簇 `STREAMING_LEAF` 位；SVT 新瓦片在 8 步淡入期间通过 `prior_mip` 实时追踪有效祖先，绝不出现黑块或破洞。

---

## 5. 全子系统核心数学基础汇总

下表将分布在 26 个模块中的核心数值算法与解析方程收束为统一数学参考；各公式的完整边界条件与证明见对应子模块文档：

| 所属领域 | 核心机制 | 关键数学方程与数值保障 | 详见文档 |
| :--- | :--- | :--- | :--- |
| **大世界精度与时钟** | LWC ULP 精度界与 60 Hz 步长累积 | $\varepsilon_{\text{f32}}(R) \approx R\cdot 2^{-23},\; \varepsilon_{\text{f64}}(R) \approx R\cdot 2^{-52}$；$\tau_k = r_{k-1} + 60\,\Delta t_{\text{game}},\; c_k = \lfloor \tau_k + 10^{-12} \rfloor$，实时上限 $0.05\text{ s}$ 防死亡螺旋；物理 128 m 量化 / 256 m 迟滞重基，渲染 1024 m 量化原点。 | [engine-core](./modules/engine-core.md) · [engine-physics](./modules/engine-physics.md) · [engine-render-core](./modules/engine-render-core.md) |
| **无锁并发与 IO** | 三缓冲置换不变式与防饥饿老化 | `TripleBuffer` 满足 $\{w, m, r\} = \{0, 1, 2\}$ 恒等置换与 `AcqRel` 双向 Happens-Before；`IoPool` 得分 $\text{score}_j = p_j + 1024\cdot\text{age}_j$ 保证最低优任务至多 $\lceil 65535/1024 \rceil = 64$ 轮必调度。 | [infrastructure.md](./infrastructure.md) · [engine-jobs](./modules/engine-jobs.md) |
| **虚拟几何烘焙** | QEM 属性消元与 SGGX 微薄片分布 | 5 维属性 Schur 消元 $\mathbf{Q}_{\text{total}} = \mathbf{Q}_{\text{geom}} + \sum_{k=1}^5(\sum w_f \mathbf{h}_{f,k}\mathbf{h}_{f,k}^T - \frac{1}{W}\mathbf{G}_k\mathbf{G}_k^T)$ + 局部体积守恒拉格朗日约束；SGGX 投影面积 $\sigma(\boldsymbol{\omega}) = \sqrt{\max(0, \boldsymbol{\omega}^T \mathbf{S}\boldsymbol{\omega})}$ + 16 步 Jacobi 分解。 | [engine-assets](./modules/engine-assets.md) |
| **物理与移动** | 迟滞 CCD、Sweep-and-Slide 与坡度判据 | CCD 双阈值 $\|\mathbf{v}\|_2^2 > 64$ 开启、$< 25$ 关闭；3 轮胶囊扫掠 1 mm 皮肤回退 + 内向法向投影 $\mathbf{r}' = \mathbf{r} - (\mathbf{r}\cdot\mathbf{n})\mathbf{n}$；可行走坡度 $\mathbf{n}\cdot\mathbf{u}_y \ge 0.65$（$\le 49.46^\circ$）。 | [engine-physics](./modules/engine-physics.md) · [engine-mover](./modules/engine-mover.md) |
| **统一动画 UAF** | Pose Search 剪枝与惯性/Dead Blending | PCA KD-Tree Parseval 严格下界 $\|\mathbf{q}-\mathbf{x}\|_2^2 \ge \mathrm{LB}_{\text{AABB}}(\mathbf{p})$；Cubic Hermite 基 $h_{00}(u)=2u^3-3u^2+1,\; h_{10}(u)=(u^3-2u^2+u)d$；Dead Blending 指数积分 $s(\Delta t) = -\tau_d\,\operatorname{expm1}(-\Delta t/\tau_d)$。 | [engine-uaf](./modules/engine-uaf.md) |
| **可见性与材质** | Reverse-Z 64-bit 键与解析屏幕偏导 | $K(z, \text{vis}) = (\operatorname{asuint}(z) \ll 32) \mid \text{vis}$ 单原子 `InterlockedMax`；24.8 定点精确边缘方程与 Top-Left 填充；透视商法则解析偏导 $\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum D_{w,i}}{S}\cdot\frac{2}{W}$ 驱动 8× 各向异性 SVT 与无切线法线扰动。 | [render-geometry](./modules/render-geometry.md) · [render-material](./modules/render-material.md) |
| **RDG 与 Sync2** | 四时间线 DAG、屏障半格折叠与 1D 装箱 | 并半格折叠 $S^* = \bigvee_{b \in \mathcal{F}} S(b)$ 保留全部跨布局 $\mathcal{I}_{\neq}$，使 $N_{\text{out}} = \mathbb{I}[\mathcal{F}\neq\varnothing] + |\mathcal{I}_{\neq}|$；跨队列真并发条件 $P_{\text{fork}} + 1 < P_{\text{join}} < |G|$；双管线冲突区间首次适应装箱。 | [engine-rhi-vulkan](./modules/engine-rhi-vulkan.md) · [engine-render-core](./modules/engine-render-core.md) |
| **光照与大气** | 多散射闭合解、RIS 重要性、LTC 与切比雪夫 | Hillaire 多散射 $\boldsymbol{\Psi}_{\text{ms}} = \mathbf{L}_{2\text{nd}}/\max(\mathbf{1}-0.92\mathbf{f}_{\text{ms}}, 0.08)$；SGGX 卷积 $\alpha_{\text{spec}}^2 = \frac{\alpha_g^2+\alpha_g\alpha_m+\alpha_m^2}{1+\alpha_g\alpha_m+\alpha_g^2\alpha_m^2}$；MegaLights 分层 CDF RIS 逆概率权 $W_j = \min(\sum m_i / m_{s_j}, W_{\max})$；辐照度场切比雪夫遮挡 $V(d) = (\frac{\sigma^2}{\sigma^2+(d-\mu)^2})^3$。 | [render-lighting](./modules/render-lighting.md) · [render-effects](./modules/render-effects.md) |
| **降噪与重建** | 虚像视差重投影、GCS TAA 与 $\text{EV}_{100}$ 曝光 | 虚像反射点 $\mathbf{p}_{\text{virt}} = \mathbf{h}_{\text{old}} - 2\mathbf{n}((\mathbf{h}_{\text{old}}-\mathbf{p}_{\text{recv,prev}})\cdot\mathbf{n})$；感知压缩 $\mathbf{g}(\mathbf{c}) = \mathbf{c}/(\mathbf{c}+0.17)$；Halton 抖动位移 $\Delta \mathbf{p}_{\text{px}} = -(\Phi_{2,3}(n)-0.5)$；$\text{EV}_{100} = \log_2(N^2/t) - \log_2(S/100)$ 与 Narkowicz ACES。 | [render-denoise](./modules/render-denoise.md) · [render-post](./modules/render-post.md) · [render-ngx](./modules/render-ngx.md) |

---

## 6. 真机端到端实测基准（RTX 5070 · 1280×720）

以下为当前重构主干在 **NVIDIA GeForce RTX 5070**（1280×720，10 帧预热后连续 240 帧零回读基准，全程开启 `--validate-resources` 单调代次资源/BDA/屏障生命周期审计）的权威实测结果：

| 评测指标 | **Afterlight（Port Meridian）** | **Kovir（Valdrest Fjord）** |
| :--- | :---: | :---: |
| **实测命令** | `--scene scenes/afterlight --benchmark 240 --validate-resources` | `--scene scenes/kovir --benchmark 240 --validate-resources` |
| **唯一模型 / 三角形** | 84 模型 · 4,748,726 唯一三角 | 76 模型 · 188,706 唯一三角 |
| **场景实例 / 源三角形** | 175,481 实例（14.43 亿源三角） | 2,210 实例（4.64M 源三角） |
| **光源 / 分区 / 角色与植被** | 13,992 局部灯 · 2,390 单元（48 m）· 3 级 HLOD · 48 名 7 部件 Pico NPC | 34 局部灯 · 21 单元（48 m）· 65 名双骨架 UAF 角色 · 1,393 株 12 骨风动与 SGGX 植被 |
| **平均吞吐帧率（FPS）** | **92.2 FPS** | **126.5 FPS** |
| **平均单帧壁钟耗时** | **10.84 ms** | **7.90 ms** |
| **Vulkan Sync2 屏障折叠** | **`386 -> 195`**（节省 191 屏障，**-49.5%**） | **`345 -> 181`**（节省 164 屏障，**-47.5%**） |
| **资源与屏障审计故障 (`faults`)** | **`0`**（零 UAF、零泄漏、零 BDA 越界） | **`0`**（零 UAF、零泄漏、零 BDA 越界） |

---

## 7. 全链路复现与诊断命令

```powershell
# 1. 复现 Afterlight 与 Kovir 240 帧基准与全量资源审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources

# 2. 冻结第 12 帧，导出单帧 CPU World + Render ECS + RDG 瞬态别名 + RHI 多队列 HTML 可视化图
cargo run --release -p citadel-studio -- --scene scenes/afterlight --system-graphs target/graphs/afterlight --graph-frame 12

# 3. 导出 Chrome Trace（CPU pid=1 + 队列相对 GPU pid=2）与逐帧 GPU/VRAM CSV
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --gpu-profile target/gpu.csv --gpu-overlap --gpu-memory-report target/mem.csv --trace target/trace.json --validate-resources

# 4. 运行全工作区单元测试与 CI 架构依赖边界守卫
cargo test --workspace --locked
cargo test --locked -p engine-runtime --test module_boundaries
```
