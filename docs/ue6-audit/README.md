# Unreal Engine 5.10 / 6.0 源码全景审计与本引擎对标改进总览

[返回仓库首页](../../README.md) · [引擎文档总入口](../README.md) · [本引擎 25 模块手册](../modules.md) · [本引擎全景架构](../architecture.md)

本专题基于本机真实源码开展全链路只读审计，覆盖 **Core / Concurrency / StateStream / WorldPartition / FastGeo / Mass / PCG**、**Chaos / ChaosCloth / ChaosFlesh / Mover 2.0 / UAF**、**Nanite / Substrate / VT / VSM / RDG / VulkanRHI** 以及 **UE 6.0 `LumenPT` / `Lumen` / `MegaLights` / 大气水体毛发与 TSR/ACES 2.0 后处理**，并以此为严格工程标尺逐一审视 **New Rust Engine 全部 25 个工作区 Crate**，输出可落地的架构/算法改进路线图及《巫师 4》UE 5.6 技术演示还原可行性评估。

---

## 1. 审计源码基线

| 标记 | 本地路径 | 版本与分支 | 审计覆盖范围 |
| --- | --- | --- | --- |
| **`[UE5.10]`** | `D:\resource\code\UnrealEngine` | `5.10.0`（分支 `UE5`，提交 `e9e1a53c0`） | 全部 199 个 Runtime 模块与核心 Plugins（`Core`、`StateStream`、`WorldPartition`、`FastGeoStreaming`、`MassEntity`/`MassCrowd`、`ZoneGraph`、`PCG`、`Chaos`/`ChaosCloth`/`ChaosFlesh`、`Mover`/`ChaosMover`/`MoverAnimNext`、`UAF`/`PoseSearch`/`Chooser`/`StateTree`/`ControlRig`/`MLDeformer`/`PhysicsControl`、`Nanite`、`Substrate`、`VT`、`VSM`、`Lumen`、`LumenPT`、`MegaLights`、`SkyAtmosphere`、`VolumetricFog`/`Cloud`、`HairStrands`、`SingleLayerWater`、`PostProcess`/TSR、`RenderCore`/RDG、`VulkanRHI`） |
| **`[UE6]`** | `D:\resource\code\UnrealEngine-ue6-main` | `6.0.0`（分支 `UE6`，241 个渲染器与着色器文件） | 专精渲染器演进分支：`Renderer/Private/{Lumen, LumenPT, MegaLights}` 与对应 `Shaders/Private/{Lumen, LumenPT, MegaLights}`（含跨厂商 SER `RayTracingHitObject`、`LumenWorldCache` 稀疏哈希+退碎片+多反弹反向传播、`FLumenSceneExtension`/`FMegaLightsSceneExtension` 模块化扩展、MegaLights 特化常量与体积毛发散射） |
| **`[NRE]`** | `D:\resource\code\rust\new_rust_engine` | Rust 2024 + Vulkan 1.3（25 个 Crate） | 全工作区逐包代码对标与改进路线图 |

---

## 2. 文档导航

| 编号 | 文档 | 核心内容 |
| --- | --- | --- |
| **01** | [核心并发、StateStream、世界流送、Mass 人群与 PCG](01-core-world-streaming-crowd.md) | `LowLevelTasks` 工作窃取、`FLargeWorldRenderPosition` ($2^{21}\text{ cm}$)、`AutoRTFM`、`FMallocBinned3`、`StateStream` CoW 快照与插值、`WorldPartition`/HLOD/`FastGeoStreaming`、`MassEntity`/`MassLOD`/`MassCrowd` 预测避让与 `ZoneGraph` 贝塞尔车道、`PCG` HiGen 与 `PCGFastGeoInterop` |
| **02** | [Chaos 物理、布料/软体、Mover 2.0 与 UAF 动画体系](02-physics-mover-uaf.md) | `FPBDRigidsEvolutionGBF` 9 步演化、PBD/XPBD 接触/摩擦锥/Shock Propagation/关节/`CharacterGroundConstraint`、GJK/EPA、`TAABBTree`、Partial Island Sleep、Async Tick 2-step 插值、`ChaosCloth` XPBD+气动、`ChaosFlesh` Stable Neo-Hookean/Fixed Corotated/肌纤维、`Mover 2.0`/`ChaosMover`/`MoverAnimNext`、`UAF` 模块调度/`PoseSearch` MAD+PCA+KD/VP-Tree+`InteractionAlign`、三套惯性化公式、`Chooser`/`StateTree`/`MotionWarping`/`ControlRig`/`MLDeformer`/`PhysicsControl` |
| **03** | [Nanite、Substrate、VT、VSM、RDG 与 VulkanRHI](03-geometry-material-shadow-rhi.md) | `Nanite` Cluster DAG/QEM 单调割、UE 5.10 自适应多级 BFS 节点剔除、双程 Hi-Z、`VisBuffer64`、32 px HW/SW 分流、**Nanite Assemblies**、**Nanite Voxels/Foliage**（4×4×4 砖块+Embree SGGX+10 步 DDA）、Nanite 细分置换、`GPUScene`/`SceneCulling`、`Substrate` 多层 Slab 能量守恒与 8×8 Tile 分类、`VT` 各向异性 Mip 与 GPU 哈希反馈、`VSM` 静/动物理页分离与 SMRT/单页 PCSS、`RDG` Pass 合并/异步计算围栏/1D 区间别名、`VulkanRHI` Bindless/Sync2/Timeline |
| **04** | [UE 6.0 LumenPT、Lumen、MegaLights、大气水体毛发与后处理](04-lighting-lumen-lumenpt-megalights-post.md) | **UE 6.0 `LumenPT`**（跨厂商 SER + 射线锥终止 + `LumenPTWorldCache` + Bounded VNDF + $\sqrt{\text{Lum}}$ 俄罗斯轮盘 + 无降噪器）、**UE 6.0 vs 5.10 `MegaLights`**（128b/64b Bloom 引导 + 分层 WRS + Z-Order 压缩 + DPV FP16 YCoCg 时域 + Hammersley 残差早退空域）、**UE 6.0 vs 5.10 `Lumen`**（Screen Probes + 32-bit 短距 AO/GI + Radiance Cache + Surface Cache + **UE 6.0 `LumenWorldCache` 稀疏哈希/退碎片/父级继承/反向传播**）、`SkyAtmosphere`、`VolumetricFog`/`Cloud`、`HairStrands`、`SingleLayerWater`、**TSR**、直方图/双边网格曝光、Bloom 与 **ACES 2.0（Hellwig2022 + Michaelis-Menten）** |
| **05** | [本引擎全 25 个 Crate 逐模块对标审视与改进路线图](05-engine-gap-analysis-and-roadmap.md) | 逐一对标全部 25 个工作区 Crate：现状与优势、与 UE6 的核心差距、精确到模块/算法/公式的改造方案、P0/P1/P2 优先级矩阵与分阶段演进路线图 |
| **06** | [《巫师 4》UE 5.6 技术演示还原可行性、差距清单与 Blender 场景蓝图](06-witcher4-demo-feasibility-and-scene-plan.md) | 拆解 Kovir / Valdrest 演示全部关键技术栈，诚实界定“本引擎现阶段可直接达到的效果”与“逼近官方 60 FPS 演示还必须补齐的硬缺口”，并给出 Blender + Rust 新场景制作蓝图 |

---

## 3. UE 5.10 / 6.0 全景六层架构与跨线程数据流

```mermaid
flowchart TB
  subgraph L1["1. 基础并发、内存与状态复制层"]
    CORE["Core: LowLevelTasks / UE::Tasks / FPipe<br/>FLargeWorldRenderPosition (2^21 cm) / FMallocBinned3 / AutoRTFM"]
    SS["StateStream: FPow2ChunkedArray + CoW FTick<br/>GT 增量发布 → RT 插值消费 & 异步 GC"]
  end

  subgraph L2["2. 世界流送、大规模人群与程序化层"]
    WP["WorldPartition + HLOD (5 帧 Nanite/VT 预热)<br/>FastGeoStreaming (零 UObject 直写 FScene/GPUScene)"]
    MASS["MassEntity (128KB SoA Chunk) + MassLOD (250 桶变帧率)<br/>MassCrowd (CPA+平方分离+幽灵避让) + ZoneGraph + SmartObjects"]
    PCG["PCG HiGen + GPU Compute Graph<br/>PCGFastGeoInterop → ProceduralISM"]
  end

  subgraph L3["3. 物理、确定性移动与 UAF 动画层"]
    CHAOS["Chaos: FPBDRigidsEvolutionGBF (PBD/XPBD + ShockProp + GJK/EPA)<br/>ChaosCloth (XPBD+气动) / ChaosFlesh (Stable NH + Corotated)"]
    MOVER["Mover 2.0 / ChaosMover / MoverAnimNext<br/>分层混合 + 残余子步 + 确定性回滚 + PT 内联 UAF"]
    UAF["UAF: Module(GT/WT绑定) + AbstractSkeleton + EvaluationVM<br/>PoseSearch(MAD+PCA+KD/VP+InteractionAlign) + StateTree + Chooser<br/>Inertialization/DeadBlending + Warping + ControlRig + MLDeformer"]
  end

  subgraph L4["4. 几何、材质与虚拟阴影层"]
    NANITE["GPUScene + SceneCulling (8x8x8 哈希块)<br/>Nanite: 自适应 BFS 剔除 + 双程 Hi-Z + VisBuffer64<br/>Assemblies + 4x4x4 体素/SGGX + 细分置换 + 蒙皮"]
    SUB["Substrate: 多层 Slab + 竖直/水平透射 + 8x8 Tile 分类<br/>VT: 各向异性 Mip + GPU 哈希反馈 + (Frame<<4)+vLevel LRU"]
    VSM["VSM: 16k×16k 静/动物理页分离<br/>SMRT 二次步长回溯 + Wave-Uniform 单页 PCSS"]
  end

  subgraph L5["5. UE 6.0 光照、体积、毛发水体与后处理层"]
    MEGA["[UE6] MegaLights: 128b/64b Bloom 引导 + 分层 WRS<br/>VSM/HZB/HWRT + DPV FP16 YCoCg 时域 + Hammersley 空域"]
    LUMEN["[UE6] Lumen / LumenPT:<br/>Classic: ScreenProbe + RadianceCache + SurfaceCache + WorldCache(退碎片/反向传播)<br/>LumenPT: 跨厂商 SER 1-spp 路径追踪 → LumenPTWorldCache"]
    ENV["SkyAtmosphere + VolumetricFog(Halton/Beer-Lambert)<br/>VolumetricCloud(双HG/多散射) + HairStrands(Marschner) + SingleLayerWater"]
    POST["PostProcess: TSR (Halton + Stubbe Catmull-Rom + 历史复活)<br/>64-bin 曝光 + 32层双边局部曝光 + Gaussian/FFT Bloom + ACES 2.0"]
  end

  subgraph L6["6. 渲染图与硬件抽象层"]
    RDG["RenderCore RDG: 拓扑裁剪 + RenderPass 合并<br/>AsyncCompute Fork/Join + 1D 寿命区间别名"]
    RHI["VulkanRHI: DescriptorHeap/Buffer Bindless<br/>Sync2 屏障合并 + Timeline 多队列 + PSO/ShaderObject"]
  end

  CORE --> SS
  CORE --> WP
  CORE --> MASS
  CORE --> PCG
  PCG --> WP
  MASS --> CHAOS
  MASS --> UAF
  CHAOS <--> MOVER
  MOVER <--> UAF
  WP --> NANITE
  SS --> NANITE
  UAF --> NANITE
  CHAOS --> NANITE
  NANITE --> SUB
  NANITE --> VSM
  SUB --> MEGA
  SUB --> LUMEN
  VSM --> MEGA
  MEGA --> ENV
  LUMEN --> ENV
  ENV --> POST
  NANITE --> RDG
  SUB --> RDG
  VSM --> RDG
  MEGA --> RDG
  LUMEN --> RDG
  POST --> RDG
  RDG --> RHI
```

### 跨线程帧同步全景时序

```mermaid
sequenceDiagram
  autonumber
  participant GT as Game Thread
  participant PT as Async Physics Thread (Chaos)
  participant WT as Worker Threads (LowLevelTasks)
  participant RT as Render Thread (RDG)
  participant RHI as RHI / GPU Queues (Gfx/Async/Xfer)

  GT->>GT: 收集输入 / WorldPartition 流送源 / UAF ExecuteBindings_GT
  GT->>PT: PushPhysicsState(Fixed AsyncDt N 步 + Mover 输入)
  GT->>WT: 派发 MassEntity 分块(ContentionMask) & PCG RuntimeGen
  par 后台异步物理求解
    PT->>PT: ChaosMover + UAFMoverChaosHost (PT 内联确定性 UAF)
    PT->>PT: EvolutionGBF (GJK/EPA + Fused-Wave XPBD + Cloth/Flesh)
    PT-->>GT: 发布 PT 快照至 FChaosResultsManager (2-step 插值)
  and Worker 并行动画求值
    WT->>WT: InteractionIsland 求解 → UAF ExecuteBindings_WT
    WT->>WT: StateTree/Chooser/PoseSearch → Warping/DeadBlending/ControlRig → MLDeformer
  end
  GT->>RT: StateStream Game_EndTick + FastGeo 异步 RenderState 任务
  RT->>RT: StateStream Render_Update(插值) & 异步 GC + GPUScene/SceneCulling 更新
  RT->>RT: FRDGBuilder 编译 (Nanite→Substrate→VSM→MegaLights→Lumen/LumenPT→Volumetrics→TSR→ACES2)
  RT->>RHI: 录制并提交 Graphics / AsyncCompute / Transfer Timeline Payloads
  RHI-->>RT: Timeline Interrupt 回收瞬态堆与反馈读回 (VT/HZB)
```

---

## 4. 关键架构演进洞见（UE 5.10 → UE 6.0）

基于本地源码比对，UE6 时代最核心的架构趋势可归纳为六点，也是审视本引擎改进方向的直接依据：
1. **彻底去 UObject / 去中心化的渲染解耦**：`FastGeoStreaming` 绕开 Actor/Component 直接向 `FScene`/`GPUScene` 异步注册静态几何；`StateStream` 用无锁 `FPow2ChunkedArray` + CoW `FTick` 替代传统 GT→RT Proxy 推送；`[UE6]` `FLumenSceneExtension` 与 `FMegaLightsSceneExtension` 将复杂光照彻底拆出单体 `FDeferredShadingSceneRenderer`。
2. **统一世界级空间哈希缓存与路径追踪融合**：`[UE6]` 新增 `LumenPT`（跨厂商 SER `RayTracingHitObject` 驱动 1-spp 统一直接+间接路径追踪）并大幅重构 `LumenWorldCache`（稀疏哈希表 + 50% 紧凑数据池 + 每帧 256 项后台退碎片 + 父级剪贴图历史继承 + 3 反弹路径反向传播）。
3. **广度优先自适应集群剔除 + 异构微几何融合**：UE 5.10 `Nanite` 已用自适应多级 BFS 节点剔除替代旧版 Persistent Threads，将 **Assemblies（层次非展平部件）**、**4×4×4 Voxels + SGGX 微片（植被针叶）**、**GPU 细分置换** 与 **16 骨蒙皮** 全部统一进 64-bit `VisBuffer` 与两阶段 Hi-Z。
4. **移动、物理与动画的确定性深度闭环**：`Mover 2.0` + `ChaosMover` + `MoverAnimNext` 让 UAF 动画图可以直接在异步物理线程子步内运行并将快照写回 `FMoverSyncState`，实现根运动、碰撞与多人/多角色 `InteractionAlign` 的确定性回滚与零拖影插值。
5. **物理能量守恒与感知色彩管线**：`Substrate` 用多层 Slab 透射率公式统一材质表达；`MegaLights` 用 128b/64b Bloom 历史引导 + 残差早退空域降噪把成千上万局部光压缩到固定射线预算；后处理以 `TSR`（含薄几何检测与历史复活）+ `ACES 2.0`（Hellwig2022 CAM16 + Michaelis-Menten）收尾。
6. **现代硬件抽象与编译期特化**：`VulkanRHI` 拥抱 `VK_EXT_descriptor_heap`/`descriptor_buffer`、`VK_EXT_shader_object` 与 Sync2 屏障折叠；`[UE6]` `MegaLights` 推动 `SHADER_SPECIALIZATION_*` 消除排列爆炸。
