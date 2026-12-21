# Unreal Engine 5.10 / 6.0 全景架构与端到端帧流水线

> 本文档完整呈现 **Unreal Engine 5.10（`ue5-main` / `e9e1a53c0`）与 Unreal Engine 6.0（`ue6-main` / 241 渲染核心演进文件）** 的 **6 层 29 模块依赖拓扑**、**五线程 + 三硬件队列重叠帧流水线**、**从输入流送到 Swapchain 呈现的端到端单帧数据流**、`[UE6]` vs `[UE5.10]` 精确文件级演进增量以及 **跨子系统核心数学基础**。

[返回 UE 文档中心](./README.md) · [29 个核心模块总索引](./modules.md) · [模块依赖边界与跨线程契约](./module-boundaries.md) · [全模块差距分析](./05-engine-gap-analysis-and-roadmap.md) · [《巫师 4》演示蓝图](./06-witcher4-demo-feasibility-and-scene-plan.md) · [对照 NRE 全景架构](../architecture.md)

---

## 1. 设计哲学与五大核心架构支柱

面对超大规模动态开放世界、万级集群智能体与电影级全动态实时光照需求，Unreal Engine 5.10 至 6.0 演进出五条贯通全栈的系统级架构第一性原理：

1. **无锁工作窃取调度与编译器协同事务内存（`LowLevelTasks` + `AutoRTFM` + `FMallocBinned3` + LWC）**：
   - 运行时通过 [`Core`](./modules/core-concurrency-memory.md) 的前景/背景双层 `FScheduler`（随机受害者 PCG 窃取 + 等待休眠防自旋）与 `UE::Tasks::FPipe` 承载全引擎并行任务；
   - 内存层采用虚拟地址算术定位的 `FMallocBinned3`（64 叉 `FBitTree` + 跨线程回收）消除中心锁竞争；
   - 空间坐标采用 `FLargeWorldRenderPosition`（$2^{21}\text{ cm} = 20.97152\text{ km}$ 分块Tile + FP32 相对偏移，将渲染侧 ULP 误差严格锁死在 $0.125\text{ cm}$ 以内）；
   - [`AutoRTFM`](./modules/autortfm.md) 通过 LLVM 编译器五态插桩与 Fibonacci 哈希写拦截实现无损嵌套事务回滚，在 `Core` / `CoreUObject` / `Chaos` 中为脚本与引擎内核提供原子失败保障。
2. **零 `UObject` 的 GT→RT 状态隔离与异步直写流送（`StateStream` + `FastGeoStreaming` + `WorldPartition`）**：
   - 传统 `UActorComponent` 生命周期与 GC 扫描在大规模开放世界中构成游戏线程瓶颈。[`FastGeoStreaming`](./modules/fastgeo-streaming.md) 在烘焙期将纯静态图元从 Actor 剥离为紧凑 `FFastGeoContainer`，运行期经由多 Worker 异步任务直接写入 `FScene` / `GPUScene` 与 Chaos 空间树，完全绕开 `UObject` 分配与 GC 追踪；
   - [`StateStream`](./modules/statestream.md) 用无锁倍增分桶 `FPow2ChunkedArray` 与 Copy-on-Write `FTick` 位图快照取代传统命令队列推送，实现 GT 增量发布与 RT 时间连续插值消费的零锁解耦。
3. **确定性异步物理、角色移动与 PT 内联 UAF 闭环（`Chaos` + `Mover 2.0` + `UAF`）**：
   - [`Chaos`](./modules/chaos-physics.md) 在独立异步物理线程（PT）以固定步长执行 `FPBDRigidsEvolutionGBF` 9 步演化、PBD/XPBD 接触、Shock Propagation、GJK/EPA 与 Partial Island Sleep，并经 `FChaosResultsManager` 2-Step 插值回传 GT；
   - [`Mover 2.0`](./modules/mover.md) 通过 `ChaosMover` 与 `MoverAnimNext` 让 [`UAF`](./modules/uaf-runtime.md) 动画图与 [`PoseSearch`](./modules/pose-search.md) 可直接在 PT 确定性子步内求值，将根运动、碰撞滑动与网络/回滚状态统一收口于 `FMoverSyncState`，彻底消除角色高速转向与移动平台交互中的帧间拖影。
4. **GPU 驱动异构微几何、物理分层材质、显式依赖图与现代 Vulkan 后端（`Nanite` + `Substrate` + `VSM` + `RDG` + `VulkanRHI`）**：
   - [`Nanite`](./modules/nanite.md) 以自适应多级 BFS 节点剔除替代旧版 Persistent Threads，将常规三角网格、**Assemblies（层次未展平组装件）**、**4×4×4 SGGX 体素植被**、**GPU 细分置换** 与 **蒙皮骨骼** 统一收敛进双程 Hi-Z 与 64-bit `VisBuffer`；
   - [`Substrate`](./modules/substrate.md) 以能量守恒的多层 Slab + Beer-Lambert 透射代数取代固定 GBuffer 枚举，配合 [`Virtual Shadow Maps`](./modules/virtual-shadow-maps.md) 16K 静/动物理页分离与 [`Virtual Texturing`](./modules/virtual-texturing.md) 各向异性页表形成全 GPU 驱动前端；
   - [`RenderCore`（`FRDGBuilder`）](./modules/rendercore-rdg.md) 与 [`VulkanRHI`](./modules/vulkan-rhi.md) 联手实现死 Pass 裁剪、RenderPass 合并、自动 AsyncCompute 紧致 Fork/Join、1D 瞬态堆别名、双模式 Bindless、Sync2 全局屏障折叠与三队列 Timeline 提交。
5. **`[UE6]` 去中心化场景扩展、统一世界缓存与跨厂商 SER 路径追踪融合（`ISceneExtension` + `LumenWorldCache` + `LumenPT` + `MegaLights`）**：
   - UE 6.0 引入 `FLumenSceneExtension` / `FLumenSceneRenderer`、`FMegaLightsSceneExtension` / `FMegaLightsSceneRenderer` 与 `UE_DECLARE_MODULAR_SHOW_FLAGS`，将复杂光照子系统从单体 `FDeferredShadingSceneRenderer` 彻底拆解为自治插件；
   - 渲染算法上，[`LumenPT`](./modules/lumen-pt.md) 以跨厂商 SER `RayTracingHitObject` 驱动 1-spp 统一直接+间接路径追踪，与 [`Lumen`](./modules/lumen.md) 共享新一代稀疏哈希 **`LumenWorldCache`**（50% 紧凑数据池 + 每帧 256 项后台退碎片 + 父级剪贴图继承 + 3 反弹反向传播），同时 [`MegaLights`](./modules/megalights.md) 通过特化常量与 Bloom 历史引导将海量动态局部光收敛至恒定射线预算。

---

## 2. 六层 29 模块依赖有向无环图（DAG）

下图呈现本专题审计的 **6 大架构层级、全部 29 个核心模块** 的高层逻辑与运行依赖拓扑（精确的 45 份 `.Build.cs` 公共/私有模块依赖与跨线程禁止越界规则见 [模块依赖边界与跨线程契约](./module-boundaries.md)）：

```mermaid
flowchart TB
    subgraph L5["Layer 5 · UE 6.0 光照、参与介质、毛发水体与后处理 (5 模块)"]
        LPT["LumenPT (SER 1-spp 路径追踪)"]
        LUM["Lumen (WorldCache / ScreenProbe / RadianceCache)"]
        MEGA["MegaLights (Bloom 引导 RIS + DPV 降噪)"]
        ENV["SkyAtmosphere / Fog / Cloud / Hair / Water"]
        POST["PostProcess (TSR 11 阶段 + Exposure + ACES 2.0)"]
    end

    subgraph L4["Layer 4 · 虚拟几何、分层材质、虚拟纹理与虚拟阴影 (4 模块)"]
        NAN["Nanite (BFS 剔除 + Assemblies + SGGX 体素 + 置换)"]
        SUB["Substrate (多层 Slab BSDF + 8x8 Tile 分类)"]
        VT["Virtual Texturing (SVT / RVT / AVT)"]
        VSM["Virtual Shadow Maps (16K 静动分页 + SMRT/PCSS)"]
    end

    subgraph L3["Layer 3 · RHI 抽象、Vulkan 1.3 后端、RDG 与 GPU 场景 (4 模块)"]
        GS["GPUScene / SceneCulling / ISceneExtension"]
        RDG["RenderCore (FRDGBuilder + AsyncCompute + 1D 别名)"]
        VKRHI["VulkanRHI (Bindless + Sync2 + Timeline 多队列)"]
        RHI["RHI / RHICore (ERHIAccess + Shader Specialization)"]
    end

    subgraph L2["Layer 2 · Chaos 物理、Mover 2.0 移动与 UAF 统一动画 (7 模块)"]
        CHAOS["Chaos (EvolutionGBF + XPBD + GJK/EPA + TAABBTree)"]
        CF["ChaosCloth & ChaosFlesh (XPBD 织物 + 超弹性肌肉)"]
        MOV["Mover 2.0 / ChaosMover / MoverAnimNext"]
        UAF["UAF Runtime (Module + EvaluationVM + 3 套惯性化)"]
        PS["PoseSearch & UAFPoseSearch (MAD + PCA + KD/VP-Tree)"]
        CSW["Chooser / StateTree / MotionWarping"]
        CMP["ControlRig / MLDeformer / PhysicsControl"]
    end

    subgraph L1["Layer 1 · 开放世界流送、零 UObject 几何、Mass 人群与 PCG (5 模块)"]
        WP["WorldPartition & HLOD (5 帧预热交接)"]
        FG["FastGeoStreaming (零 UActorComponent 直写)"]
        ME["MassEntity & MassLOD (128 KiB SoA + 250 桶 LOD)"]
        MC["MassCrowd / ZoneGraph / SmartObjects"]
        PCG["PCG / PCGCompute / PCGFastGeoInterop / Biome"]
    end

    subgraph L0["Layer 0 · 核心并发、事务内存、反射对象与无锁状态流 (4 模块)"]
        CORE["Core (LowLevelTasks + LWC + FMallocBinned3)"]
        RTFM["AutoRTFM (编译器协同 STM 事务回滚)"]
        CUO["CoreUObject (反射 + 增量 GC + ZenLoader/IoStore)"]
        SS["StateStream (FPow2ChunkedArray + CoW FTick)"]
    end

    CORE --> RTFM
    CORE --> CUO
    CUO --> SS
    CORE --> SS

    CUO --> WP
    WP --> FG
    CUO --> ME
    ME --> MC
    WP --> PCG
    PCG --> FG

    CORE --> CHAOS
    RTFM --> CHAOS
    CHAOS --> CF
    CHAOS --> MOV
    MC --> CHAOS
    CUO --> UAF
    MOV --> UAF
    UAF --> PS
    UAF --> CSW
    UAF --> CMP
    CHAOS --> CMP
    ME --> UAF

    CORE --> RHI
    RHI --> VKRHI
    RHI --> RDG
    SS --> RDG
    RDG --> GS
    SS --> GS
    FG --> GS
    WP --> GS

    GS --> NAN
    GS --> VSM
    NAN --> SUB
    VT --> SUB
    NAN --> VSM
    NAN --> RDG
    SUB --> RDG
    VT --> RDG
    VSM --> RDG

    SUB --> MEGA
    VSM --> MEGA
    SUB --> LUM
    SUB --> LPT
    GS --> LPT
    GS --> LUM
    MEGA --> ENV
    LUM --> ENV
    LPT --> ENV
    ENV --> POST
    MEGA --> RDG
    LUM --> RDG
    LPT --> RDG
    POST --> RDG
    RDG --> VKRHI
```

> 架构拓扑要点：
> - **依赖严格向下收敛**：`Core` 与 `AutoRTFM` 构成最底层（`AutoRTFM` 对 `Core` 仅头文件级依赖，打破循环）；`RHI` / `RHICore` 零反向依赖 `VulkanRHI` 或 `RenderCore`；
> - **去中心化桥接插件**：`Mover` 与 `UAF` 彼此不直接依赖，通过 `MoverAnimNext` 与 `ChaosMover` 桥接；`PCG` 与 `FastGeoStreaming` 彼此解耦，通过 `PCGFastGeoInterop` 桥接；
> - **UE 6.0 渲染器插件化**：`Lumen`、`MegaLights` 等大型子系统通过 `ISceneExtension` / `ISceneExtensionRenderer` 自动注册到 `FScene` / `FSceneRendererBase`，不再向核心渲染器注入侵入式成员。

---

## 3. 五线程 + 多硬件队列重叠帧流水线

Unreal Engine 将单帧工作解耦为 **5 条核心 CPU 角色执行线（含并行工作池）** 与 **3 条并行 GPU 硬件队列**，通过异步物理 2-Step 插值、无锁 `StateStream` / RenderCommand 队列、并行 RHI 命令翻译与 Vulkan 64-bit Timeline Semaphores 实现高吞吐跨帧流水线重叠：

$$
\text{GT}(N+1) \;\parallel\; \text{PT}(\text{Fixed Substeps}) \;\parallel\; \text{WT}(\text{LowLevelTasks}) \;\parallel\; \text{RT}(N,\;\text{FRDGBuilder}) \;\parallel\; \text{RHI}(\text{Submit}/\text{Interrupt}) \;\parallel\; \text{GPU}_{N-1}(\text{Gfx} \parallel \text{Async} \parallel \text{Xfer})
$$

### 线程与硬件队列职责矩阵

| 执行实体 | 所属模块 | 独占核心状态与职责 | 跨线程通信与同步契约 |
| :--- | :--- | :--- | :--- |
| **Game Thread（GT）** | `Engine` / `CoreUObject` / `WorldPartition` | 独占 `UWorld`、输入采集、WorldPartition 流送决策、HLOD 5 帧状态机、增量可达性 GC、`UAF ExecuteBindings_GT`、MassEntity 同步点 | `StateStream Game_EndTick` 发布 CoW 快照；`PushPhysicsState` 推 PT；`ENQUEUE_RENDER_COMMAND` 推 RT |
| **Async Physics Thread（PT）** | `Chaos` / `ChaosMover` / `MoverAnimNext` | 独占 `FPBDRigidsEvolutionGBF` 固定步长演化、`ChaosCloth`/`ChaosFlesh` 求解、`ChaosMover` 移动子步与 PT 内联 UAF 评估 | 消费 GT 锁步输入缓冲；发布双缓冲 PT 快照至 `FChaosResultsManager` 供 GT 2-Step 插值回写 |
| **Worker Threads（WT）** | `Core`（`LowLevelTasks::FScheduler`） | 前景池（$N_{\text{fg}} = \operatorname{clamp}(N_{\text{spawn}}-1, 1, 2)$）+ 背景池；并行执行 Mass 冲突着色分块、PCG 时间片任务、UAF `ExecuteBindings_WT`/PoseSearch/IK、FastGeo 异步构建、RDG 并行 Pass 录制与 RHI 并行翻译 | 每线程无锁双端窃取队列 + `UE::Tasks::FPipe` 串行化互斥链 + `FTaskEvent` DAG 依赖触发 |
| **Render Thread（RT）** | `RenderCore` / `Renderer` | 独占 `FScene`、`FGPUScene`、`FSceneCulling`、`ISceneExtension` 实例、每帧 `FRDGBuilder` 图构建/编译/瞬态堆分配/AsyncCompute 调度 | 消费 `StateStream Render_Update`（时间插值 + 异步 GC）与 FastGeo 异步代理；向 RHI 翻译管线派发 `FRHICommandList` |
| **RHI Submission & Interrupt 线程** | `RHI` / `VulkanRHI` | Submission 线程独占三队列 `vkQueueSubmit2`、`vkQueuePresentKHR`、Sync2 屏障折叠与 Timeline 推进；Interrupt 线程异步轮询 Fence / Timeline 完成并触发延迟销毁与 GPU 反馈回读 | 与 RT 通过无锁 `FVulkanPayload` 队列解耦，杜绝主渲染线程阻塞在驱动提交或等待交换链 |
| **GPU 三硬件队列** | `VulkanRHI`（Graphics / AsyncCompute / Transfer） | **Transfer** 负责异步 DMA 上传与资源流送；**Graphics** 执行 Nanite/VSM/Substrate/光栅后处理；**AsyncCompute** 并行执行 Lumen/MegaLights/体积雾/TSR 异步波次 | 跨队列通过 `vkSemaphoreSubmitInfo` 64-bit Timeline Semaphore 精确表达 Fork/Join，避免隐式全管线停顿 |

### 跨线程单帧重叠流水线时序图

```mermaid
sequenceDiagram
    autonumber
    participant GT as "Game Thread (GT)"
    participant PT as "Async Physics Thread (Chaos + Mover)"
    participant WT as "Worker Threads (LowLevelTasks)"
    participant RT as "Render Thread (FScene + FRDGBuilder)"
    participant RHI as "RHI Submission & Interrupt (VulkanRHI)"
    participant GPU as "GPU Queues (Gfx / Async / Xfer)"

    GT->>GT: "输入采集 / WorldPartition 流送决策 / UAF ExecuteBindings_GT"
    GT->>PT: "PushPhysicsState (Fixed AsyncDt N 步 + FMoverInputCmdContext)"
    GT->>WT: "派发 MassEntity 分块(冲突着色) / PCG RuntimeGen / FastGeo 异步注册"

    par 后台固定子步异步物理
        PT->>PT: "ChaosMover + UAFMoverChaosHost (PT 内联确定性 UAF)"
        PT->>PT: "FPBDRigidsEvolutionGBF (PBD/XPBD + ShockProp + Cloth/Flesh)"
        PT-->>GT: "发布 PT 快照至 FChaosResultsManager (2-Step 线性插值)"
    and Worker 并行动画与世界计算
        WT->>WT: "MassCrowd CPA 避让 + ZoneGraph 推进 + SmartObjects 状态更新"
        WT->>WT: "UAF ExecuteBindings_WT -> StateTree/Chooser/PoseSearch -> Warping/IK -> MLDeformer"
    end

    GT->>RT: "StateStream Game_EndTick (CoW FTick) + FastGeo RenderState 异步完成"
    Note over GT: "GT 释放本帧同步点，立即启动 Frame N+1"

    RT->>RT: "StateStream Render_Update (连续插值 & 异步 GC) + ISceneExtensionUpdater"
    RT->>RT: "FGPUScene 增量更新 + FSceneCulling 8x8x8 哈希块粗剔除"
    RT->>WT: "FRDGBuilder 并行录制 Pass + FRHICommandListExecutor 并行翻译"
    WT-->>RT: "编译完成：死 Pass 裁剪 + RenderPass 合并 + AsyncCompute Fork/Join + 1D 别名"
    RT->>RHI: "提交 FVulkanPayload (Graphics / AsyncCompute / Transfer)"
    RHI->>GPU: "Sync2 屏障折叠 + vkQueueSubmit2 (64-bit Timeline Semaphores) + Present"
    GPU-->>RHI: "Interrupt 线程监听 Timeline 完成，回收瞬态堆与 VT/HZB/Lumen 反馈回读"
```

---

## 4. 端到端单帧全链路数据流（从输入到呈现）

单帧数据从操作系统输入与磁盘异步 IO 出发，依次穿越 **世界流送与多角色仿真阶段（GT / PT / WT）**、**零 UObject 跨线程状态交接阶段（GT → RT）**、**RDG 声明式全链路渲染阶段（RT）** 与 **多队列提交与交换链呈现阶段（RHI → GPU）**：

```mermaid
flowchart TD
    subgraph S1["阶段 1 · 输入、流送、大规模人群、物理与 UAF 仿真 (GT / PT / WT)"]
        In["OS 输入 / ZenLoader IoStore .utoc 异步读"] --> WP["WorldPartition 流送源与 Cell 三态 + HLOD 5 帧预热"]
        WP --> FG["FastGeoStreaming (零 UActorComponent 容器) + PCG HiGen / PCGFastGeoInterop"]
        FG --> Mass["MassEntity 128 KiB SoA + MassLOD 250 桶 + MassCrowd CPA/ZoneGraph/SmartObjects"]
        Mass --> Phys["Async PT: Chaos EvolutionGBF (GJK/EPA + XPBD + Cloth/Flesh) + ChaosMover + PT 内联 UAF"]
        Phys --> Anim["WT: UAF Module -> StateTree/Chooser/PoseSearch -> Warping/DeadBlending -> ControlRig/PhysicsControl/MLDeformer"]
    end

    subgraph S2["阶段 2 · 零 UObject 增量快照与场景更新边界 (GT -> RT)"]
        Anim --> SS["StateStream Game_EndTick (CoW FTick) + Render_Update 连续插值"]
        FG --> ExtUpd["ISceneExtensionUpdater (Pre/PostSceneUpdate + Pre/PostLightsUpdate)"]
        SS --> ExtUpd
        ExtUpd --> GPUS["FGPUScene (Tiled-SOA + LWC FDFMatrix) + FSceneCulling (8x8x8 空间哈希多视图粗剔除)"]
    end

    subgraph S3["阶段 3 · RDG 全链路渲染管线 (RT · FRDGBuilder)"]
        GPUS --> Nan["Nanite: 自适应多级 BFS 剔除 -> 双程 Hi-Z -> HW/SW 32px 分流 + Assemblies + 4x4x4 SGGX 体素 + 细分置换 -> VisBuffer64"]
        Nan --> Sub["Substrate + VT: 8x8 Tile 分类 -> 多层 Slab BSDF & Beer-Lambert -> MaterialTextureArray + SVT/RVT GPU 哈希反馈"]
        Nan --> VSM["VSM: 17 级方向光 Clipmap + 16K 静/动物理页分离 -> SMRT 二次回溯 / 单页 PCSS"]
        Sub --> Mega["[UE6] MegaLights: 对数 RIS + 128b/64b Bloom 引导 -> Z-Order 压缩 -> VSM/HZB/HWRT -> DPV FP16 YCoCg + Hammersley 空域"]
        VSM --> Mega
        Sub --> Lum["[UE6] Lumen / LumenPT: SER 1-spp 路径追踪 或 ScreenProbe + RadianceCache + SurfaceCache + LumenWorldCache (退碎片/3 反弹反向传播)"]
        Mega --> Env["SkyAtmosphere + VolumetricFog (Halton/Frostbite) + VolumetricCloud (双瓣 HG) + HairStrands (Marschner/体积) + SingleLayerWater"]
        Lum --> Env
        Env --> Post["PostProcess: TSR 11 阶段 (GCS/SMCS + 四次核 + 历史复活) -> 64-bin/双边曝光 -> 6 级/FFT Bloom -> ACES 2.0 (Hellwig2022)"]
        Post --> Comp["FRDGBuilder::Execute: 反向 DFS 裁剪 -> RenderPass 合并 -> AsyncCompute 紧致 Fork/Join -> 1D 区间瞬态堆别名"]
    end

    subgraph S4["阶段 4 · 并行 RHI 翻译、Sync2 折叠与多队列提交 (RHI -> GPU)"]
        Comp --> Trans["FRHICommandListExecutor 并行翻译 + Bindless DescriptorHeap/Buffer 绑定"]
        Trans --> Subm["VulkanRHI Submission: Sync2 屏障折叠 + Transfer/Graphics/AsyncCompute Timeline 提交 -> Swapchain Present"]
    end
```

### 关键跨阶段内存与所有权不变量

1. **零 `UObject` 穿透渲染核心**：`StateStream` 与 `FastGeoStreaming` 确保游戏侧对象句柄绝不直接暴露给渲染线程；GC 增量可达性扫描与对象销毁在 GT 按预算分摊，而 RT 持有的 `FPow2ChunkedArray` 状态桶与 `FFastGeoPrimitiveSceneProxy` 均按引用/版本号异步回收，零竞态零悬空指针。
2. **大世界双精度分层降精不变量**：GT 与物理侧以双精度（`FVector` / `FTransform` `double`）存储世界坐标，进入 `FGPUScene` 时统一按 $2^{21}\text{ cm}$ 切分为 `Tile` + FP32 `Offset`（`FLargeWorldRenderPosition` / `FDFMatrix`），着色器内部以当前视角平移世界空间（Translated World Space, TWS）运算，杜绝万米级场景抖动与阴影泳动。
3. **水密无裂隙流送与预热交接**：WorldPartition HLOD 切换前强制执行 5 帧资源预热（精确估算屏幕像素面积预加载 Nanite 根页与 VT 物理瓦片）；Nanite `FFixupChunk` 在同一提交内原子翻转父子割标志；VT 页表在物理瓦片缺页期间通过 Mip 链回退有效祖先，彻底避免画面空洞与闪烁。
4. **双管线瞬态显存别名安全**：`FRDGBuilder` 统一追踪全部资源在 Graphics 与 AsyncCompute 双队列上的严格生命区间 $[P_{\text{first}}, P_{\text{last}}]$，结合紧致 Fork/Join 围栏保证别名复用物理显存段时必经显式 `FRHITransition` 内存屏障，并与 `VulkanRHI` 的 Sync2 全局屏障折叠无缝配合。

---

## 5. `[UE6]` vs `[UE5.10]` 精确文件级差异与四大架构演进主题

基于本机只读仓库 `D:\resource\code\UnrealEngine`（`5.10.0`）与 `D:\resource\code\UnrealEngine-ue6-main`（`6.0.0`，共 **241 个真实文件**）的逐文件 SHA-256 精确比对，实测差异分布如下：

| 子系统 / 目录 | 源码类别 | `[UE6]` 总文件数 | 与 `[UE5.10]` 一致 | `[UE6]` 修改 | `[UE6]` 独占新增 | 说明与关键新增文件 |
| :--- | :--- | :---: | :---: | :---: | :---: | :--- |
| **`LumenPT`** | C++ (`Renderer/Private/LumenPT/`) | **8** | 5 | **3** | 0 | `LumenPT.cpp`、`LumenPTWorldCache.cpp` 等围绕 SER 与 WorldCache 重构 |
| **`LumenPT`** | Shaders (`Shaders/Private/LumenPT/`) | **14** | 5 | **9** | 0 | 跨厂商 SER `RayTracingHitObject`、射线锥终止与 Bounded VNDF 优化 |
| **`MegaLights`** | C++ (`Renderer/Private/MegaLights/`) | **13** | 5 | **8** | 0 | 新增 `FMegaLightsSceneExtension` / `FMegaLightsSceneRenderer` 与特化常量 |
| **`MegaLights`** | Internal (`Renderer/Internal/MegaLights/`) | **1** | 0 | **1** | 0 | `MegaLightsViewFamilyConfig.h`（继承 `ISceneViewFamilyExtentionData`） |
| **`MegaLights`** | Shaders (`Shaders/Private/MegaLights/`) | **32** | 28 | **4** | 0 | 体积毛发各向异性散射、特化常量与采样/降噪优化 |
| **`Lumen`** | C++ (`Renderer/Private/Lumen/`) | **67** | 8 | **55** | **4** | 独占新增：`LumenSceneExtension.h/.cpp`、`LumenSceneRenderer.h`、`LumenShowFlags.h` |
| **`Lumen`** | Shaders (`Shaders/Private/Lumen/`) | **105** | 70 | **35** | 0 | 新一代稀疏哈希 `LumenWorldCache`（退碎片 / 父级继承 / 3 反弹反向传播）与 3D 蓝噪声 |
| **版本清单** | `Engine/Build/Build.version` | **1** | 0 | **1** | 0 | `5.10.0 (UE5)` → `6.0.0 (UE6)` |
| **合计** | **全仓库（6 目录无删减文件）** | **241** | **116** | **121** | **4** | 聚焦渲染器模块化拆解 + 实时路径追踪/世界缓存代际跃迁 |

### UE 6.0 四大核心架构演进主题

1. **模块化渲染器拆解（`ISceneExtension` + `UE_DECLARE_MODULAR_SHOW_FLAGS` + `ISceneViewFamilyExtentionData`）**：
   - 在 `[UE6]` 中，Lumen 与 MegaLights 正式从单体 `FScene` 和 `FDeferredShadingSceneRenderer` 中抽离为独立注册的 `FLumenSceneExtension` / `FLumenSceneRenderer` 与 `FMegaLightsSceneExtension` / `FMegaLightsSceneRenderer`；
   - ShowFlags 通过 `UE_DECLARE_MODULAR_SHOW_FLAGS(FLumenShowFlags, ...)` 与 `UE_IMPLEMENT_MODULAR_SHOW_FLAGS(FLumenShowFlags, Lumen, SFG_Lumen)` 去中心化声明，视图族级配置通过 `FMegaLightsViewFamilyConfig` 扩展数据注入，大幅降低核心渲染器耦合面。
2. **统一稀疏哈希世界缓存（`LumenWorldCache`）代际重构**：
   - `[UE6]` 重写 `LumenWorldCache`，采用 24 级对数 Clipmap + `XXHash32` 稀疏开放地址哈希表 + 50% 紧凑数据池；每帧后台执行 256 项增量退碎片（Defragmentation），支持跨级父剪贴图历史继承与最多 3 跳光线路径的定点原子辐射度反向传播（`Accum += round(L_total * 1000)`），显著压缩显存占用并提升多反弹收敛速度。
3. **跨厂商 SER 驱动的 1-spp 硬件路径追踪（`LumenPT`）**：
   - `[UE6]` `LumenPT` 通过硬件无关的 `RayTracingHitObject` 抽象利用 NVIDIA SER / 跨厂商线程重排提升次级光线相干性，在单帧 1-spp 下统一直接光与间接光传输；借助 Akenine-Möller 射线锥足迹准则精确判定何时提前终止光线并无缝查表 `LumenPTWorldCache`，配合 Bounded VNDF GGX 与 $\sqrt{\text{Lum}}$ 俄罗斯轮盘实现低方差收敛。
4. **随机多光源工业化成熟（`MegaLights`）**：
   - `[UE6]` `MegaLights` 引入着色器特化常量（`SHADER_SPECIALIZATION_*`）抑制排列爆炸，通过 128-bit / 64-bit Bloom 历史可见性引导与对数感知 RIS 将万级局部光压缩进固定射线预算；经由 Z-Order 二级波前压缩、VSM/HZB/HWRT 三级可见性级联，以及 DPV FP16 YCoCg 时域与 Hammersley 残差早退空域降噪，并延伸至体积雾与发丝毛发各向异性散射。

---

## 6. 跨子系统核心数学基础汇总

下表将分布在 29 份源码手册中的关键数值算法与解析方程收束为统一参考（全部常量、推导过程与边界条件均核实自本地源码，详见各对应子模块手册）：

| 所属模块 | 核心机制 | 关键数学方程与数值保障 | 详细手册 |
| :--- | :--- | :--- | :--- |
| **`Core` LWC** | $2^{21}\text{ cm}$ 分块坐标与 IEEE-754 误差界 | $\operatorname{Tile}(x) = \lfloor x/2^{21} + 0.5 \rfloor,\; \operatorname{Offset}(x) = x - \operatorname{Tile}(x)\cdot 2^{21} \in [-2^{20}, +2^{20})$；FP32 误差界 $\varepsilon_{\text{FP32}} \le 2^{-(24-21)} = 0.125\text{ cm}$，FP64 误差界 $\varepsilon_{\text{FP64}} \le 2^{-32}\text{ cm}$。 | [core-concurrency-memory](./modules/core-concurrency-memory.md) |
| **`StateStream`** | `FPow2ChunkedArray` 无锁倍增分桶与连续插值 | 21 桶（$\text{MinSize}=16$）：$b(i) = \lfloor \log_2(\lfloor i/16 \rfloor + 1) \rfloor,\; S(b)=16(2^b-1),\; o(i)=i-S(b(i))$；跨帧位图合并 $M_{\text{merged}}=\bigvee_{j=1}^k T_{m+j}.\texttt{ModifiedInstances}$，插值系数 $\alpha = (t_{\text{render}}-T_{\text{prev}}.\text{Time})/\Delta t \in (0,1)$。 | [statestream](./modules/statestream.md) |
| **`Chaos` / `Cloth` / `Flesh`** | XPBD 双程分离阻尼与 Stable Neo-Hookean 超弹性 | 织物 XPBD 距离步长 $\Delta\lambda = \frac{-\tilde{\alpha}^{-1}(d-L_0)-\lambda}{\tilde{\alpha}^{-1}w+1}$；肌肉四面体 Stable Neo-Hookean 能量密度 $\Psi_{\text{NH}}(\mathbf{F}) = \frac{\mu}{2}(\mathrm{tr}(\mathbf{F}\mathbf{F}^\top)-3) + \frac{\hat{\lambda}}{2}(J-\gamma)^2$ 及第一 Piola-Kirchhoff 应力 $\mathbf{P}_{\text{NH}} = \mu\mathbf{F} + \hat{\lambda}(J-\gamma)J\mathbf{F}^{-\top}$。 | [chaos-physics](./modules/chaos-physics.md) · [chaos-cloth-flesh](./modules/chaos-cloth-flesh.md) |
| **`PoseSearch`** | MAD 归一化、确定性 PCA 与 KD/VP-Tree 剪枝 | 离群值鲁棒缩放 $w_{\text{sqrt},j} = \sqrt{w_j}/d_j$（$d_j=\max(\hat{d}_j, 1.0\text{ if }\le 0.1)$）；Parseval 严格下界 $\|\tilde{\mathbf{x}}_i - \tilde{\mathbf{q}}\|_2^2 \ge \|\mathbf{z}_i - \mathbf{q}_{\text{PCA}}\|_2^2$ 驱动 `FKDTree` 剪枝；`FVPTree` 球内探索判据 $d(v,q) < \mu + \tau$。 | [pose-search](./modules/pose-search.md) |
| **`UAF Runtime`** | 五次多项式惯性化、Cubic Hermite 与 Dead Blending | 五次惯性化 $x(t)=((((At+B)t+C)t+D)t+v_0)t+x_0$（$t_1 \le -5x_0/v_0$）；Dead Blending 半衰期指数外推 $\mathbf{t}_{\text{ext}}(t) = \mathbf{t}_0 + \frac{\mathbf{v}_T}{c_T}\odot(\mathbf{1}-e^{-c_T t})$（$c = \ln 2 / h$）与李代数旋转外推 $q_{\text{ext}}(t)=\exp(\frac{\boldsymbol{\omega}_R}{c_R}\odot(\mathbf{1}-e^{-c_R t}))q_0$。 | [uaf-runtime](./modules/uaf-runtime.md) |
| **`Nanite`** | 尺度归一化 QEM 单调割、自适应 BFS 与 SGGX | 单调父误差 $E_{\text{parent}} = \max(\max_{c} c.\text{LODError},\, \text{SimplifyError})$；切线视锥割判定 $\text{VisitChild} \iff \text{ProjectedEdgeScales}.x \le \text{LODScale}\cdot S_u\cdot \text{Slice.MaxParentLODError}$；32 px HW/SW 分流与 SGGX 分布 $D_{\text{SGGX}}(\mathbf{a},\mathbf{m}) = [\pi a_3(m_x^2/a_x^2 + m_y^2/a_y^2 + m_z^2/a_z^2)^2]^{-1}$。 | [nanite](./modules/nanite.md) |
| **`Substrate`** | 多层 Slab 能量守恒与 Beer-Lambert 透射代数 | 视线与光照方向透射率 $T_V(\theta_v) = \exp(-\max(\sigma_t,10^{-6})\frac{d}{\max(|\cos\theta_v|,10^{-4})})$、$T_L(\theta_l) = \exp(-\sigma_t d / \cos\theta_l)$；水平混合权重 $C = a C_A + b C_B,\; T = \frac{a C_A T_A + b C_B T_B}{\max(\epsilon, a C_A + b C_B)}$。 | [substrate](./modules/substrate.md) |
| **`LumenPT`** | Akenine-Möller 射线锥终止与 Bounded VNDF GGX | 射线锥足迹 $F(t,\text{PathRoughness}) = t\sqrt{\frac{0.5\alpha^2}{1-\alpha^2}}$，命中 `LumenPTWorldCache` 终止判据 $t > S(c)\sqrt{3} \land F > S(c)$；Bounded VNDF 权重 $W_{\text{spec}} = F_{\text{Schlick}}\frac{(N\cdot L)(k(N\cdot V)+L_V)}{(N\cdot V)L_L+(N\cdot L)L_V} W_{\text{energy}} W_{\text{lobe}}$。 | [lumen-pt](./modules/lumen-pt.md) |
| **`[UE6] LumenWorldCache` & `MegaLights`** | 24 级对数哈希缓存 3 反弹反向传播与对数 RIS | Clipmap 层级 $c = \operatorname{clamp}(\lfloor 0.5\log_2(\|P_{\text{rel}}\|^2(2/R_0)^2)\rfloor, 0, 23)$，路径辐射度反向传播 $L_{\text{total},v} = L_{\text{direct},v} + \rho_v L_{\text{next}}$ 并定点累加 $\lfloor 1000 L_{\text{total},v} + 0.5 \rfloor$；MegaLights 对数感知权重 $\hat{p}_i = \log_2(\operatorname{Lum}(L_i\cdot m_i)+1)$。 | [lumen](./modules/lumen.md) · [megalights](./modules/megalights.md) |
| **`PostProcess`** | TSR 感知空间四次核与 ACES 2.0（Hellwig2022） | TSR 感知压缩 $g(x) = x/(x+0.17),\; s(g)=g^2$ 与 Stubbe 四次重建核 $W(x) = \operatorname{sat}(0.9 x^4 - 1.9 x^2 + 1 + w_{\min})$；ACES 2.0 CAM16 响应 $c' = \frac{400\operatorname{sign}(c)(F_L|c|/100)^{0.42}}{27.13+(F_L|c|/100)^{0.42}}$ 与 Michaelis-Menten 色调映射 $f(x) = m_2(\frac{\max(0,x)}{x+s_2})^g,\; Y_{\text{out}} = n_r \frac{f^2}{f+t_1}$。 | [postprocess-tsr-aces2](./modules/postprocess-tsr-aces2.md) |
