# 05. New Rust Engine 全 25 个 Crate 逐模块对标审视与改进路线图

[总览](README.md) · [01 核心并发与世界流送](01-core-world-streaming-crowd.md) · [02 物理、移动与 UAF](02-physics-mover-uaf.md) · [03 几何、材质、阴影与 RHI](03-geometry-material-shadow-rhi.md) · [04 UE6 光照、LumenPT 与后处理](04-lighting-lumen-lumenpt-megalights-post.md) · [06 巫师4可行性与场景蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)

本文基于 **New Rust Engine（`NRE`）** 当前真实工作区源码（[Cargo.toml](../../Cargo.toml) 全部 **25 个 Crate**、200+ Rust 源码模块与 130+ Slang 着色器），逐模块直接对标前四篇所审计的 **Unreal Engine 5.10 / 6.0** 源码基线（`[UE5.10]` 与 `[UE6]`），给出 **现状与已有优势、与 UE6 的精准差距、精确到目标文件/数据结构/公式/接口的改造方案** 以及 **P0 / P1 / P2 优先级评级与三阶段演进路线图**。

> **审计方法论与诚实基线**：
> 1. 所有现状判断均核实自当前最新代码，充分认可 `NRE` 已经完成的现代架构里程碑——包括去中心化 `render-*` 着色器与管线所有权、`engine-rhi` 零 Vulkan 契约与 `engine-shader-build` 传递编译、动态 1D 区间 RDG 瞬态堆别名、共享每 `AssetId` 的 Mega Geometry 风动模板、统一 60 Hz 显示插值与异步物理 `prev_submitted_root` 根一致性、同步静/动分离 `Qbvh` + 1 帧异步 `PhysicsThread`、五大开放式注册表，以及已对齐 UE6 思路的 `world_cache.slang` 稀疏世界缓存与 `light_screen_guide.slang` 128b+64b Bloom MegaLights 引导；
> 2. 评分标尺采用 **10 分制工程成熟度**（以 UE 5.10 / 6.0 生产级能力为 `10.0` 满分，侧重**算法完备度、硬件跨厂商通用性、大规模可扩展性与画质/物理上限**）；
> 3. 优先级定义：**`P0` 核心短板**（阻塞跨厂商运行、大场景/人群扩展或核心视觉/玩法保真度）、**`P1` 显著提质提效**（大幅拉升画面逼真度、GPU 吞吐或开发迭代效率）、**`P2` 前瞻演进**（对齐 UE 6.0 次世代硬件与极高预算特性）。

---

## 0. 全 25 个 Crate 综合对标与优先级汇总矩阵表

| 层级 | Crate | 成熟度 | 核心 UE 5.10 / 6.0 对标对象 | 现状核心优势（源码核实） | 首要 P0 / P1 改进项 | 综合评级 |
| --- | --- | :---: | --- | --- | --- | :---: |
| **L1** | `engine-core` | 8.0 | `Core`（LWC、`SystemGraph`、`Trace`、`FMallocBinned3`） | 64-bit 代次句柄、88 槽开放 `TagRegistry`、64 KiB `WorldMemoryArena`、统一 60 Hz `EngineClock`+`alpha`、`SystemGraph<T>` 冲突推导、零耦合 `motion` 契约 | 补齐统一 `WorldTilePos`（Tile + FP32 Offset）GPU 桥接原语、无锁线程局部帧临时 Arena 与细粒度 `FPipe` 契约 | **P1** |
| **L1** | `engine-jobs` | 7.8 | `LowLevelTasks` / `UE::Tasks::FPipe` / `IoDispatcher` | 隔离双 `WorkerPool`、无锁 `AtomicU8` `TripleBuffer`、带配额/老化/句柄缓存的 `IoPool` | 补齐无锁 `FPipe` 顺序管道、优先级任务窃取与 DirectStorage / `io_uring` 异步块读后端 | **P1** |
| **L1** | `engine-telemetry` | 8.2 | `UnrealInsights` / `LLM` / `StatGPU` | 默认零依赖、14 类 `MemoryClass` 双指标滞回、开放类型擦除 `UiCommand` + `TelemetrySections` | 增加 CPU/GPU 帧时间火焰图实时流、细粒度 RDG 瞬态堆热图与多帧回归基线比对契约 | **P2** |
| **L2** | `engine-assets` | 7.6 | `NaniteBuilder` / `Substrate` / `VT` / `AssetRegistry` | `.ndag` v12（QEM+16 射线 SGGX 体素+BVH8+FixupChunk）、`.vtex` v5（BC5/BC7+Alpha 校准）、12 骨植被、开放 `ShadingModel`、`NaniteAssemblyAsset` | 扩展蒙皮单簇上限至 16 骨+法线锥位移极值烘焙、引入 Substrate 风格多层 Slab 资产模型、增加异步热重载与 RVT 资产描述 | **P0** |
| **L2** | `engine-procgen` | 7.6 | `PCG`（HiGen / GPU Compute / `PCGFastGeoInterop`） | 确定性 `Rng`、3D 实体树+`NaniteAssembly`（≥5× 压缩）、Voronoi 岩石+16b 置换、直连 `.ndag` v12 烘焙、**✅ 已落地 O(1) 哈希跨层泊松排斥 + 连续 Steepness 密度场 + `HiGenScheduler` 运行时调度器（直出 `FastGeoPage` 兼容批次）** | 后续可扩展 GPU Compute PCG 端散点与可视化 PCG 图编辑器 | **P2** |
| **L2** | `engine-world` | 9.2 | `WorldPartition` / `HLOD` / `FastGeoStreaming` / `MassEntity` / `StateStream` | 双索引存储 + **✅ P0–P2 全量落地**：零迁移 `SparseStorage` + 每页 `ChunkFragment`/原子 `PageContentionMask` + 多组件元组并行 `Schedule` + 250 桶 `LodBucketScheduler` + `.wcell` v3 `FastGeoPage` 零实体视觉/碰撞通道 + HLOD 5 帧 GPU 驻留门控 + 加权多源/慢流碰撞保护 + 2D/3D `SpatialHashGrid` + `WorldPersistenceStore` + 拓扑深度 `SceneGraph` + `LooseHierarchicalGrid`（含 3D）+ `DataLayerManager` + CoW `StateStream` + `MultiViewStreamPlan` | 后续可结合真实开放世界接入流式地形/大世界离线烘焙流水线 | **已完成 P0–P2** |
| **L3** | `engine-physics` | 6.6 | `Chaos`（`EvolutionGBF` / `ChaosCloth` / `ChaosFlesh`） | 静/动分离双 `Qbvh`（64 编辑懒平衡）、100% 过滤对等、128 m LWC 浮动原点、1 帧异步 `PhysicsThread` 缓冲复用 | 补齐 `ChaosCloth` XPBD 织物+气动子解算器、引入可插拔多骨骼约束/主动布娃娃 PD（`PhysicsControl`）与 `Partial Island Sleep` 语义 | **P0** |
| **L3** | `engine-mover` | 7.7 | `Mover 2.0` / `ChaosMover` / `MoverAnimNext` | 60 Hz 确定性 `MoverSyncState`、开放 `ModeId`、`LayeredMove`、连续厚度 Vault/Mantle 与防穿隧 Sweep & Slide | 补齐完整 4 种 `EMoveMixMode` + 优先级排序、双墙折缝解算与物理线程内联回滚/推挤耦合（`ChaosMover` 模式） | **P1** |
| **L3** | `engine-uaf` | 8.3 | `UAF` / `PoseSearch` / `StateTree` / `Chooser` / `ControlRig` / `MLDeformer` | 对齐 UE6 的 `UafModule`、`AbstractSkeleton`、PCA KD-Tree/VP-Tree `PoseSearch`、`StateTree`/`Chooser`/`ProxyTable`、四模式过渡、`PoseCadence` 滞回与单角色 `JointPlan` LOD | 补齐精确五次多项式惯性化 + 指数衰减 `DeadBlending`、多目标 `AlignWarp`/`PlannedAlignmentWarp`、`ControlRig`/RigVM 通用求值与 `MLDeformer` 神经形变推理 | **P1** |
| **L4** | `engine-rhi` | 7.5 | `RHI`（跨后端 + 光追管线 + ShaderObject + Bindless Heap） | 零 `ash`/WSI 依赖、透明 64-bit 句柄、`RenderEncoder`/`ImmediateEncoder`、Sync2 `BarrierPlan`、跨平台 `SwapchainConfig` | 拆分 `RayQuery` / `AccelStruct` / `ClusterAccel` / `RayTracingPipeline` / `SER` 独立能力位，扩展间接多绘制、特化常量与着色器对象契约 | **P0** |
| **L4** | `engine-shader-build` | 7.6 | `ShaderCompiler` + UE6 `SHADER_SPECIALIZATION_*` | 零外部依赖、传递 `#include`/`import` 监听、统一 `engine_layout.slang` ABI、`PerPrimitiveEXT` SPIR-V 自动注入 | 引入 SPIR-V 特化常量（`SpecializationConstant`）元数据反射、增量文件哈希内容缓存与编译期资源绑定校验 | **P1** |
| **L4** | `engine-rhi-vulkan` | 7.4 | `VulkanRHI`（DescriptorBuffer/Heap、Sync2 折叠、Timeline、ShaderObject） | 严格隐藏 `ash::vk`、3 硬件队列+Timeline、持久化 `VkPipelineCache`、`TransientMemoryHeap` 任意偏移、NV `SharedClusterTemplate` 共享风动模板 | **P0 解耦标准 `VK_KHR_ray_query`/`VK_KHR_acceleration_structure` 与 `VK_NV_cluster_acceleration_structure` 强绑定（实现全厂商 HWRT）**；补齐全局 `VkMemoryBarrier2` 折叠、`VK_EXT_ray_tracing_invocation_reorder`（SER）、`VK_EXT_descriptor_buffer` 与 `VK_EXT_shader_object` | **P0** |
| **L4** | `engine-render-core` | 8.2 | `GPUScene` / `SceneCulling` / `FRDGBuilder` / `VT` / `RayScene` | 双 ECS 增量快照、去中心化 `PipelineRegistry`/`FeatureStorage`、自动 1D 区间 RDG 瞬态别名（省 ~42 MiB）、`SharedWindAsset` 共享模板（省 71.5 MiB / 降 P95 70%）、`.ndag`/`.vtex` 双流送 | 引入 `SceneCulling` 8×8×8 分层空间哈希多视图粗剔除、RDG 相邻 `RenderPass` 合并与异步计算自动 Fork/Join 围栏、RVT 运行时烘焙支持及非 NV GPU 通用 BLAS 管线 | **P0** |
| **L5** | `render-geometry` | 8.1 | `Nanite`（自适应 BFS、双程 Hi-Z、Assemblies、Voxels、细分置换） | **零 Vulkan 依赖**、两阶段 Hi-Z + 双层 64 路 BVH8 展开、HW/SW/MeshShader 64-bit VisBuffer、4×4×4 体素砖块与 GPU 非展平 `AssemblyPart` | 补齐 GPU 自适应细分与置换管线（`TessellationTable` + `NaniteSplit` 6 级递归 + Nießner-Loop 位移锥）、动态蒙皮簇紧致包围盒与自适应多级 BFS 无溢队列 | **P0** |
| **L5** | `render-material` | 7.1 | `Substrate`（多层 Slab、能量守恒、8×8 Tile 分类） | 开放 `MaterialPassRegistry` 间接分桶、零 Vulkan 依赖、支持清漆/各向异性/薄透射/双帧速度矢量与 SVT 8×8 抖动反馈 | 升级为多散射能量守恒双瓣 Slab + 8×8 Tile 复杂度分类、引入次表面 MFP/Burley SSS 与 Fuzz/Sheen LTC、支持微表面 Glint 与多层垂直透射率传播 | **P1** |
| **L5** | `render-shadow` | 7.3 | `VSM`（16k×16k 静/动分离、SMRT、单页 PCSS、局部光 VSM） | 硬件光追主光零 VSM 分配（省 ~118 MiB）、15 阶段双切片 VSM + 6×3 跨页 SMRT + 4 步屏幕接触阴影 | 扩展 VSM 物理页池（256→2048+ 页）与精细静态/动态失效缓存、引入 Wave-Uniform 单页 PCSS 与局部点/聚光 VSM（供非 HWRT 设备 MegaLights 级联） | **P1** |
| **L5** | `render-lighting` | 8.4 | `[UE6]` `LumenWorldCache` / `MegaLights` / `Lumen` / `LumenPT` / `SkyAtmosphere` | 已具备 UE6 级稀疏 `world_cache`（24 级/退碎片/父级继承/3 反弹）、128b+64b Bloom MegaLights + Hammersley 早退、GI12 屏幕探针 + RadianceCache/IrradianceField、Hillaire 2020 天空 | 补齐 32-bit 位掩码 `ShortRangeAO/GI`、ScreenProbe 结构化重要性采样光线细分、MegaLights 三级级联（VSM→HZB→HWRT+SSS 反向厚度射线）与体积/毛发散射，前瞻新增 `[UE6]` `LumenPT` 1-spp 路径追踪 | **P1** |
| **L5** | `render-denoise` | 6.8 | `NRD ReLAX/ReBLUR` / `Lumen` 空间过滤 / 信号专精降噪 | 三处穿插分信号滤波（Shadow/Diffuse/Reflection）、零 Vulkan 依赖、与 RR 互斥防止二次模糊 | 将单步 3×3 À-trous 升级为多尺度方差引导 À-trous（含步长 `1/2/4` 与历史长度自稳）、补齐反射镜面视差/命中距离重投影与双像素 DPV FP16 向量化 | **P1** |
| **L5** | `render-effects` | 6.4 | `VolumetricFog` / `VolumetricCloud` / `HairStrands` / `SingleLayerWater` | 160×90×64 体积雾（含 RT/VSM 丁达尔光与 LightGrid）、混合 RT/ReSTIR 反射、透射与 GPU 粒子 | 升级 2D `cloud_field.slang` 为 3D 双 HG + 多散射 `VolumetricCloud`、升级体积雾加入 Halton 抖动+时域重投影、补齐 `SingleLayerWater` 折射/吸收与 `HairStrands` Marschner 管线 | **P0** |
| **L5** | `render-post` | 7.6 | `TSR` / 64-bin + 32 层双边局部曝光 / FFT Bloom / `ACES 2.0` | GCS 5-tap Catmull-Rom TAA + 静帧细线延迟钳制、64-bin 曝光、13-tap Karis Dual-Kawase Bloom、CAS + ACES 1.x | 升级原生 TAA 至 TSR 核心子集（速度膨胀 + 历史复活 + 薄几何检测 + 四次多项式输入核）、加入 32 层双边网格局部曝光与 **ACES 2.0（Hellwig2022 + Michaelis-Menten 32³ 3D LUT）** | **P1** |
| **L5** | `render-ngx` | 8.5 | `DLSS / DLAA / DLSS-RR` 插件（与 FSR3/XeSS 多后端对照） | 默认零 SDK/`ash` 耦合、极窄 `vulkan_interop` 接入、RAII `wait_idle` 销毁与同帧原生计算热回退 | 增加 Linux Vulkan 支持与动态分辨率缩放（DRS）闭环，并预留同级 `ReconstructionProvider` 规范接入 AMD FSR 3.1 / Intel XeSS | **P2** |
| **L6** | `engine-runtime` | 7.9 | `EngineLoop` / `MassCrowd` / `ZoneGraph` / `StateStream` | 27 节点 `WorldSystemGraph`、`WaveCost` 自适应并行、统一 60 Hz 四路显示插值、`PhysicalPose` `prev_submitted_root` 对齐、`PosePublication` 休眠复用 | 在 `AgentSets` 中落地 `MassCrowd` CPA 预测避让 + `ZoneGraph` 贝塞尔车道 + `SmartObjects`、支持增量静态几何流式异步注册并引入资产热重载 | **P0** |
| **L6** | `engine-ui` | 7.0 | `UnrealEd` Viewport / `UnrealInsights` / 实时材质与光照调试 | 非阻塞 `gpui 0.2.2`、跨平台 `ViewportSurface`、零阻塞无锁 `UiBridge`、开放 `StudioPanel` | 补齐实体变换 Gizmo / 场景大纲 / 材质与大气实时滑块面板、Linux/macOS 原生视口嵌入与实时帧耗时波形图 | **P1** |
| **L6** | `scene-afterlight` | 7.8 | 城市级综合示范（对标 `CitySample` / 《巫师 4》演示） | 175k 实例 / 14.43 亿源三角 / 13,992 局部灯 / 2,390 单元 / 3 级 HLOD / 48 NPC 与可复现 `Performer` 回归 | 接入大规模人群（300–1000+ NPC 压测）与动态布料/物理道具交互，并作为新自然生态/角色场景包的架构范本 | **P2** |
| **L6** | `citadel-studio` | 8.4 | `UnrealAutomation` / `Gauntlet` / `RenderDoc` 集成 | 10 种 CLI 模式（含 `--flicker-audit`、`--validate-resources`、`--system-graphs`、`--record-video`）与 57 项端到端回归 | 补齐自动化视觉回归（SSIM / FLIP 误差门禁）、Shader 热重载监听模式与多场景批量性能回归看板 | **P2** |

---

## 1. 第一层：基础、并发与遥测层（3 个 Crate）

### 1.1 `engine-core`

#### 现状与已有优势
- **源码定位**：[crates/engine-core/src/](../../crates/engine-core/src/)（`handles.rs`、`tags.rs`、`arena.rs`、`time.rs`、`system_graph.rs`、`motion.rs`、`trace.rs`）。
- **已达成里程碑**：
  1. **身份与哈希**：64-bit 代次句柄 `EntityId { index: u32, generation: u32 }` 与零开销 `AssetHandle<T>`，全局统一 `const fn fnv1a_64` 哈希；
  2. **开放语义标签**：`EntityTags(u128)` 配合全局线程安全 `TagRegistry`，保留低 40 位引擎高频热路径标志并开放高 88 位动态注册，彻底消除封闭位域冲突；
  3. **块内存与统一时基**：`WorldMemoryArena` 提供 64 B 对齐、64 KiB 连续块池与 `BlockHeader.version` 增量版本号；`EngineClock` 以 `f64` 余量累加驱动严格 60 Hz `StepPlan` 与显示插值系数 `alpha`，统一暂停/单步/离线/切镜 `history_epoch`；
  4. **通用 DAG 编译器与领域倒置**：`SystemGraph<T>` 自动推导 RAW/WAR/WAW 依赖并输出精确环诊断；`motion.rs` / `motion/program.rs` 承载 `TraversalMotion` 与 `MotionProgram` 契约，使 `engine-mover` 与 `engine-uaf` 零互相依赖。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §1.2、§1.4）
1. **缺少标准化 GPU 大世界分块坐标原语（`FLargeWorldRenderPosition`）**：`engine-core` 当前仅有本地 `f32` `Transform` 与上层各自使用的 `glam::DVec3`，缺乏统一的 `Tile + Offset` 坐标拆解类型与精度界契约。在 UE 5.10 中，`FLargeWorldRenderPosition` 将 `FP64` 世界坐标统一拆分为块坐标 $\text{Tile} \in \mathbb{Z}^3$（块宽 $S_{\text{tile}} = 2^{21}\text{ cm} \approx 20.97\text{ km}$ 或按引擎米制取 $4096\text{ m}$）与严格落在 $[-S_{\text{tile}}/2, +S_{\text{tile}}/2)$ 内的 `FP32` 局部偏移，使相机、物理浮动原点、`WorldCache` 锚点与 `GPUScene` 无需各自实现互不兼容的重基准逻辑（例如目前 `engine-physics` 用 128 m 量化原点、`world_cache.slang` 用 4 m 锚点、`engine-world` 用 128 m/48 m 块局部坐标）。
2. **缺少通用每帧/每线程线性临时内存分配器与分箱小对象缓存（对标 `FMallocBinned3` + `FMemStack`）**：`WorldMemoryArena` 专为固定 64 KiB 空间块设计，缺少类似 UE `FMemStack` 的零锁帧内 bump-allocator 供物理/动画/渲染提取热路径共享，仍较依赖系统全局 `malloc`/Rust `Vec` 扩容。
3. **跨线程状态发布无通用版本化 CoW 容器（对标 `StateStream` `FPow2ChunkedArray`）**：目前跨线程快照（`RenderSnapshot`、`PhysicsInputBuffer`）需为每条边界手工设计双缓冲和回收逻辑。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-core/src/lwc.rs`、`crates/engine-core/src/frame_arena.rs`，扩展 `crates/engine-core/src/lib.rs`。
- **LWC 统一坐标桥接（`WorldTilePos`）**：定义 `#[repr(C)] pub struct WorldTilePos { pub tile: [i32; 3], pub offset: [f32; 3] }`，取引擎米制块宽 $S = 2^{12}\text{ m} = 4096\text{ m}$，令相对坐标计算始终满足亚毫米级 ULP 精度：

$$\mathbf{T} = \left\lfloor \frac{\mathbf{p}_{64}}{S} + \frac{1}{2} \right\rfloor, \qquad \mathbf{o}_{32} = \operatorname{f32}\!\left(\mathbf{p}_{64} - \mathbf{T}\cdot S\right) \in \left[-\frac{S}{2}, +\frac{S}{2}\right)$$

$$\Delta \mathbf{p}_{32}(\mathbf{p}_A, \mathbf{p}_B) = \operatorname{f32}\!\left((\mathbf{T}_A - \mathbf{T}_B)\cdot S\right) + (\mathbf{o}_A - \mathbf{o}_B)$$

在 $|\mathbf{o}| \le 2048\text{ m}$ 时，`FP32` 23-bit 尾数保证最坏精度优于 $2048 \times 2^{-23} \approx 0.24\text{ mm}$，可供 `engine-world`、`engine-physics`、`engine-render-core` 与 `engine_layout.slang` 共享同一套数学不变量。
- **帧内分块线性分配器（`FrameBumpArena`）**：基于 64 KiB 页链提供线程局部 `alloc_slice<T: Copy>` 与帧末 $O(1)$ `reset()`，为 ECS 命令收集、快照提取和光追实例表拼装消除稳态堆分配。

#### 优先级评级
- **`P1`（显著提质提效）**：`engine-core` 当前结构非常干净稳固，引入统一 LWC 原语与帧临时 Arena 可避免后续开放世界（数公里级场景）在物理、流送与渲染交界处出现各写一套原点换算的维护债。

---

### 1.2 `engine-jobs`

#### 现状与已有优势
- **源码定位**：[crates/engine-jobs/src/](../../crates/engine-jobs/src/)（`pool.rs`、`triple_buffer.rs`、`io.rs`、`io/worker.rs`）。
- **已达成里程碑**：
  1. 隔离的双 `WorkerPool`（`engine-game-worker` 与 `engine-render-worker`）封装命名 `rayon::ThreadPool`，暴露稳定 `TaskContext::worker_index` 供线程局部命令池与动画 VM 复用；
  2. 单字节 `AtomicU8` 无锁 `TripleBuffer` 服务 GT→UI 快照发布；
  3. 带 4 类业务配额车道（`IoLane`）、`score = priority + age * 1024` 老化防饥饿、256 槽有界背压、`Drop` 自动取消及每线程 16 槽代次文件句柄缓存的异步 `IoPool`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §1.1）
1. **缺少基于任务图的细粒度异步延续（`UE::Tasks::FTask`）与串行化无锁管道（`UE::Tasks::FPipe`）**：当前 `WorkerPool` 仅支持**帧内同步屏障式并行（fork-join `parallel_for`）**，不支持跨阶段的异步任务依赖图（例如后台边异步构建 `StaticScene` / `FastGeo` 渲染状态、边推进主帧）或对共享可变资源的轻量无锁串行管道（`FPipe` 通过单原子指针 `LastTask` 链式挂接任务，无需粗粒度 `Mutex`）。
2. **缺少优先级感知与核心亲和调度（对标 `LowLevelTasks` + `FWaitingQueue`）**：`rayon` 采用统一 FIFO/LIFO 工作窃取，不区分 `High`（主渲染录制 / 帧关键路径）与 `BackgroundLow`（离线烘焙 / 流送解码 / 预热）优先级，也无法在工作线程休眠前回调清理 TLS 内存缓存。
3. **磁盘 IO 仍基于同步阻塞 `File::seek + read_exact` 线程池**：`io/worker.rs` 用最多 32 条 OS 线程轮询同步文件读取，在 NVMe SSD 上高并发小块 `.ndag`/`.vtex`（64–128 KiB）流送时上下文切换与系统调用开销高于 Windows Overlapped IO / DirectStorage 或 Linux `io_uring` 批量异步提交。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-jobs/src/pipe.rs`、`crates/engine-jobs/src/async_task.rs`，升级 `crates/engine-jobs/src/io/worker.rs`。
- **实现轻量无锁 `TaskPipe`（对标 `UE::Tasks::FPipe`）**：
  - 维护 `last_tail: AtomicPtr<PipeNode>`，提交任务时原子 `swap` 获取前驱 `prev`；若前驱已完成则立即推入 `WorkerPool`，否则将自身挂载到前驱的 `next` 指针由前驱完成时链式唤醒。用于序列化 `FastGeo` 异步场景注册与后台资产流送提交，完全免锁。
- **双优先级队列与批提交磁盘 IO**：
  - 为 `WorkerPool` 增加 `Priority::{Critical, Normal, Background}` 分级入口（后台流送解码与网格烘焙走低优先级通道，绝不抢占帧关键路径）；
  - 在 `io/worker.rs` 下抽象 `BlockReader` trait，Windows 优先接入 `ReadFileEx` / IOCP（及可选 DirectStorage 批量队列），保留当前 16 槽句柄缓存作为可移植回退。

#### 优先级评级
- **`P1`（显著提质提效）**：直接决定千级 NPC + 高速穿梭流送场景下的帧时间 P99 稳定性（消除后台解码尖峰拖慢帧关键路径）。

---

### 1.3 `engine-telemetry`

#### 现状与已有优势
- **源码定位**：[crates/engine-telemetry/src/](../../crates/engine-telemetry/src/)（`gpu.rs`、`memory.rs`、`bridge.rs`）。
- **已达成里程碑**：默认零依赖；14 类 `MemoryClass` 独立双指标滞回显存压力机（90%/85% `High`、97%/92% `Critical`）；`bridge` 特性下采用类型擦除开放 `UiCommand` 与 `TelemetrySections`（`HashMap<TypeId, Arc<dyn Any + Send + Sync>>`），把 `engine-ui` 与整个引擎运行时彻底隔离。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §1.1、`03` §5.1）
1. **缺少跨帧时间线环形缓冲与实时火焰图契约**：目前 `GpuFrame` 仅通过 `TripleBuffer` 暴露最新一帧（滞后回读帧）的 Pass 列表，离线导出需依赖 `engine-core::trace::Trace` 事后落盘 Chrome JSON，UI 无法实时查看最近 120 帧的 CPU/GPU 帧时间曲线与瞬时尖峰（Hitch）自动捕获。
2. **缺少细粒度 RDG 瞬态堆利用率与着色器/PSO 缓存命中遥测节**：虽然 `citadel-studio` 可导出显存 CSV，但尚未在 `engine-telemetry` 中定义标准化的 `RdgTransientTelemetry`（各堆容量、别名节省率、最高水印）与 `PipelineCompileTelemetry`（缓存命中数/冷编译耗时），不便在实时 Studio 面板与 CI 门禁中直接消费。

#### 具体改进方案
- **目标文件**：扩展 `crates/engine-telemetry/src/gpu.rs` 与 `crates/engine-telemetry/src/memory.rs`，新增 `FrameHistoryRing<const N: usize>` 与 `RdgMemorySection`、`StreamingBudgetSection` 标准遥测节（挂载至现有 `TelemetrySections` 无需破坏顶层 `TelemetrySnapshot` ABI）。
- **Hitch 触发器**：当单帧 `frame_ms > 2.0 * moving_avg_ms` 时自动快照当帧 `GpuFrame` 与 Top-8 CPU Span 推入 `TelemetrySections`，供 `engine-ui` 一键定位卡顿帧。

#### 优先级评级
- **`P2`（前瞻演进）**：现有遥测体系已足够扎实且解耦优雅，属于可随 Phase B/C 迭代增强的研发效率项。

---

## 2. 第二层：资产、程序化与世界分区层（3 个 Crate）

### 2.1 `engine-assets`

#### 现状与已有优势
- **源码定位**：[crates/engine-assets/src/](../../crates/engine-assets/src/)（`registry.rs`、`types.rs`、`material_graph.rs`、`bcn/*`、`dag_bvh/*`、`dag_paging/*`、`foliage.rs`、`assembly.rs`、`sggx.rs`、`cache.rs`）。
- **已达成里程碑**：
  1. **虚拟几何 `.ndag` v12 烘焙完备度极高**：LOD0 ≤128v/128t Meshlet 切分、自底向上 QEM 边折叠与 16 射线 4D R-sequence SGGX `4×4×4` 微体素砖块竞争选择、8 路 SAH BVH、常驻 64 KiB 根页 + 128 KiB 流送页 + 水密跨页 `FixupChunk`；
  2. **虚拟纹理 `.vtex` v5**：线性/法线再归一 Mip 链、镂空 Alpha 覆盖率校准、BC5/BC7 Mode-6 编码、`136×136`（128+4px 边界）瓦片与 LZ4+CRC32 原子缓存发布；
  3. **开放材质与模块化植被**：开放 `ShadingModel(u16)` + `MaterialSchemaRegistry`、`OpticalLayers` + ≤16 寄存器 `MaterialGraph`/`SurfaceProgram` 字节码、12 骨层次植被风动蒙皮（零 WPO）以及 `NaniteAssemblyAsset`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §1.1、§1.3、§1.4、§1.5、§2、§3）
1. **缺少置换贴图法线锥位移极值与细分烘焙元数据（对标 `03` §1.5 `NaniteDisplace.cpp`）**：当前 `dag_bvh` 未为每个 Cluster / 三角形烘焙归一化位移方向锥 $(\mathbf{c}, \gamma)$（`ConeCenter`, `ConeCos`）与最小/最大位移范围 $[d_{\min}, d_{\max}]$，导致下游无法执行 Nießner & Loop (2021) 紧致位移包围盒估算与 GPU 自适应细分置换。
2. **蒙皮骨骼影响与 `GpuSkinVertex` 容量偏窄（对标 `03` §1.5 `NaniteEncodeSkinning.cpp`）**：`GpuSkinVertex` 为 8 B（4 骨 u8 索引 + 4×unorm8 权重），而 UE 5.10 Nanite 节点/簇分别支持 `NANITE_MAX_HIERARCHY_BONE_INFLUENCES = 16` 与 `NANITE_MAX_CLUSTER_BONE_INFLUENCES = 16`（5-bit 计数 + 27-bit dword 偏移打包），并在 `AssemblyPartPlacement` 中当前注释限定 `bone_index` 为 `0..3`（虽然字段为 `u32`，但未支持多骨混合驱动枝条/英雄部件）。
3. **材质图算子集受限且未支持 Substrate 多层 Slab 组合树（对标 `03` §2）**：[material_graph.rs](../../crates/engine-assets/src/material_graph.rs) 仅支持 7 种节点（`Input`/`Constant`/`Add`/`Mul`/`Mix`/`Channel`/`Saturate`）且上限 `MAX_REGISTERS = 16`，尚不支持 Substrate 风格的 `Vertical(Top, Bottom)` / `Horizontal(Mix)` 多 Slab 堆叠描述、MFP 次表面散射参数、Fuzz/Sheen 绒毛层及 SpecularProfile/Glint 元数据。
4. **缺少运行时资产热重载与发丝/布料/软体专用资产类型**：`AssetRegistry` 已有 4096 项 `changes_since(rev)` 变更日志，但尚无文件监听热重载通道，且未定义 `HairGroomAsset`（发丝曲线/簇/导向发）与 `ClothAsset`（XPBD 约束/距离/二面角弯曲/气动参数）。

#### 具体改进方案
- **目标文件**：`crates/engine-assets/src/dag_bvh/surface.rs`、`crates/engine-assets/src/dag_paging/codec.rs`（升版 `.ndag` v13）、`crates/engine-assets/src/material_graph.rs`、`crates/engine-assets/src/types.rs`，新增 `crates/engine-assets/src/groom.rs` 与 `crates/engine-assets/src/cloth.rs`。
- **`.ndag` v13 烘焙扩展**：
  - 在 `GpuMeshlet` 扩展位移元数据（16-bit 八面体 `cone_center`、unorm16 `cone_cos`、f16 `[disp_min, disp_max]`），离线根据网格位移图求保守上下界：
    $$d_{\min} = \min_{(u,v)\in \mathcal{C}} H(u,v) \cdot s_d + b_d, \qquad d_{\max} = \max_{(u,v)\in \mathcal{C}} H(u,v) \cdot s_d + b_d$$
  - 为 `GpuBvhNode` 增加可选紧致骨骼影响区间（最多 16 骨索引表偏移），替代粗略全骨架包络，显著降低动态角色簇剔除假阳性。
- **材质模型扩展（`SlabGraph`）**：在保持 `SurfaceProgram` 快速路径不变的基础上，在 `OpticalLayers` 中补充 `mfp_cm: [f32; 3]`（平均自由程，用于 Burley SSS 与介质透射 $\sigma_t = 1/\max(\text{MFP}, 10^{-6})$）、`fuzz_amount: f32`、`fuzz_roughness: f32`、`fuzz_color: [f32; 3]` 与 `dual_lobe_haze: [f32; 2]`；同时扩展 `MaterialGraph::Node` 支持 `Pow`/`Smoothstep`/`Remap`/`Dot`/`SampleTex(slot)`（保持寄存器上界 ≤24）。

#### 优先级评级
- **`P0`（核心短板）**：`.ndag` 位移元数据与扩展材质/布料资产定义是解锁 GPU 真实置换地形/岩石、次表面皮肤与角色布料的上游契约底座。

---

### 2.2 `engine-procgen`

#### 现状与已有优势
- **源码定位**：[crates/engine-procgen/src/](../../crates/engine-procgen/src/)（`rng.rs`、`foliage.rs`、`geology.rs`、`biome.rs`、`baker.rs`）。
- **已达成里程碑**：纯 Rust 确定性生成高精 3D 实体植被（零卡片插片，含 12 骨风动与 4 部件 `NaniteAssembly` 5×–12× 压缩）、Voronoi 断裂岩石 + 16-bit 置换贴图、以及直连 `.ndag` v12 烘焙。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §5.1–§5.4）
1. **`biome.rs` 竞争排斥为单层 $O(N^2)$ 扫描且无跨层生态位关系**：实读 [biome.rs:113-120](../../crates/engine-procgen/src/biome.rs#L113-L120) 可见，当前仅用 `layer_pts.iter().any(...)` 在单层内部线性比对距离，既不支持**高冠层乔木排斥林下灌木/岩石的跨层层级竞争**（UE `PCGBiomeCore` 的层级减法/差集算子），在每区块数万草丛/碎石点时 $O(N^2)$ 扫描也会迅速退化。
2. **缺少 UE 5.10 `PCG` HiGen 多尺度层级网格与动态运行时生成（`RuntimeGen`）**：UE PCG 通过 `HiGen`（如 256 m 森林大树层 → 64 m 中型灌木岩石层 → 16 m 草皮碎石层）与 `UPCGSchedulingPolicyDistanceAndDirection`（距离 + 视线方向权重调度）按需分帧生成，而非全图静态一次性展开。
3. **缺少 `Steepness` 连续曼哈顿密度场与图编译执行器（CPU 多线程 + GPU Compute）**：当前 `BiomeLayerRule` 仅支持硬阈值 `min/max` 过滤（容易在海拔/坡度交界处产生人工锯齿带），缺少 UE `PCGSurfaceSampler` 的连续平滑衰减密度与 `DensityFilter` / `SelfPruning` 算子，也尚无 GPU Compute 端程序化散点（`render-effects::WorldScatter` 仅服务于 13³ 粒子，不产生持久静态渲染实例）。
4. **尚未接入 `StaticScene` 零实体直通管线（对标 `PCGFastGeoInterop`）**：目前 `evaluate_pcg_chunk` 仅返回 `Vec<PcgPlacement>`，若把百万级地被草丛/碎石全部创建为 `engine-world` 实体将极大浪费 ECS 内存与流送开销。

#### 具体改进方案
- **目标文件**：重构 `crates/engine-procgen/src/biome.rs`，新增 `crates/engine-procgen/src/graph.rs` 与 `crates/engine-procgen/src/higen.rs`。
- **空间网格 $O(1)$ 跨层泊松排斥与连续生态密度场**：
  - 用二维均匀哈希网格（单元尺寸 $h = r_{\text{comp}} / \sqrt{2}$）替代 `Vec` 线性扫描，使每点竞争查询降至 $O(1)$（仅检查周边 $3\times 3$ 格），并支持按 `priority` 从乔木 → 灌木 → 岩石 → 地被的跨层排斥。
  - 引入基于 `Steepness` 的连续概率密度函数（对照 `01` §5.2）：
    $$\rho(\mathbf{x}) = \operatorname{smoothstep}(a_0, a_1, y) \cdot \operatorname{smoothstep}(s_0, s_1, n_y) \cdot \operatorname{clamp}\!\left(\frac{d_{\text{edge}}}{1 - \text{Steepness}}, 0, 1\right)$$
    配合蓝噪声/抖动阈值比较实现自然生态过渡带。
- **多尺度 `HiGenGrid` + 直通 `StaticScene` 输出**：
  - 定义 `HiGenTier { cell_size_m: f32, gen_radius_m: f32, rules: Vec<BiomeLayerRule> }`（例如 `256 m / 64 m / 16 m` 三级），引入面向视角与距离的优先级函数：
    $$P(\text{cell}) = \frac{1}{\max(d, 1.0)} \cdot \left(1 + \beta \cdot \max(\hat{\mathbf{v}}_{\text{cam}}\cdot \hat{\mathbf{d}}_{\text{cell}}, 0)\right)$$
  - 为纯视觉高频植被/碎石输出轻量 `FastGeoBatch`（`mesh_id` + `material_id` + `Transform` + `wind_variant`），绕过游戏 ECS 直接提交给 `engine-render-core::StaticScene`（对标 `PCGFastGeoInterop`）。

#### 优先级评级
- **`P0`（核心短板）**：对于开放自然世界（如《巫师 4》科维尔松林/雪原/河谷），`engine-procgen` 是核心生产力与性能杠杆，必须从单层测试套件升级为多尺度 HiGen + FastGeo 直通引擎。

---

### 2.3 `engine-world`

#### 现状与已有优势
- **源码定位**：[crates/engine-world/src/](../../crates/engine-world/src/)（`block_soa.rs`、`world.rs`、`ecs/*`、`streaming/*`、`representation.rs`）。
- **已达成里程碑**：
  1. 双索引架构：64 KiB 空间 SoA 块（736 实体/块，写脏递增 `BlockHeader.version`）+ 32 KiB 连续原型页（≤512 行/页，按区块隔离），越界迁移不动组件页地址；
  2. 10 相位并行 `Schedule`、`SimulationDomain`（`Any`/`Physics`/`Animation`/`Mover`/`Ai`）页级位掩码跳过与静体保活；
  3. `.wcell` v2（Proxy/Shared/Detail 三层）分帧渐进流送、多模拟原点、`ElevatedHorizon` 高空视距扩展，以及带滞回/预警/退场保留的 `RepresentationIndex` HLOD 后序切面选择器。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §3.1–§3.4、§4.1–§4.2）
1. **缺少 `FastGeoStreaming` 零实体直通路径（对标 `01` §3.4）**：当前 `.wcell` v2 加载静态建筑与装饰道具时，虽支持 `StaticScene` 渲染聚合，但仍须在游戏线程渐进构建大量 `World` 实体或 `ChunkBlueprint` 记录；UE 5.10 `FastGeoStreaming` 将无游戏逻辑的纯静态网格彻底剥离出游戏世界容器，直接在后台 `FPipe` 线程异步写入 `FScene`/`GPUScene` 与物理静态树，GT 帧耗几乎归零。
2. **HLOD 切换缺少与 GPU 端 Nanite/VT 驻留反馈联动的精确 5 帧预热门控（对标 `01` §3.3）**：实读 [representation.rs](../../crates/engine-world/src/representation.rs) 可见，`RepresentationIndex` 已基于距离 `prewarm_m` 产出 `selection.prewarm` 列表，但该列表与下游 `.ndag`/`.vtex` 物理页实际驻留完成之间缺少显式的“预热确认门控（`WarmupFrames = 5` 或页就绪位掩码）”，高速拉近镜头时在极端 IO 拥塞下仍可能出现短暂粗模闪烁。
3. **缺少面向十万级人群的 `MassLOD` 250 桶变帧率调度与 `ActiveContentionMask` 并发着色（对标 `01` §4.1–§4.2）**：当前 `Schedule` 在页级静态按组件读写类型划分波次，缺乏 UE 5.10 `MassEntity` 的原型分块动态竞争着色与 `MassLOD` 距离+计数上限封顶的 4 级 LOD（`High`/`Medium`/`Low`/`Off`）+ ±10% 随机抖动变帧率防同步尖峰机制。
4. **缺少 UE 5.10 `URuntimePartitionLHGrid` 跨尺度松散层次流送网格与角度调制流送优先级（对标 `01` §3.1–§3.2）**：当前空间流送采用单一 `chunk_size_m` 均匀 2D 网格（Afterlight 为 48 m），大跨度地标建筑只能靠 `shared_entities` 静态归类，而非按包围盒尺寸自动落入多尺度松散网格层。

#### 具体改进方案
- **目标文件**：`crates/engine-world/src/streaming/cell.rs`（升版 `.wcell` v3）、`crates/engine-world/src/representation.rs`、`crates/engine-world/src/ecs/schedule.rs`，新增 `crates/engine-world/src/fast_geo.rs` 与 `crates/engine-world/src/lod_buckets.rs`。
- **`.wcell` v3 `FastGeoChunk` 零实体静态层**：在 `.wcell` 增加 `fast_geo_blob` 段（紧密存储静态网格实例数组与静态碰撞描述符），流送加载完成后绕开 `EntityRegistry` 直接生成只读 `Arc<FastGeoPage>` 分别提交给 `QueryWorld` 静态树与 `StaticScene`。
- **HLOD 驻留确认门控**：在 `RepresentationIndex` 的 `History` 结构中增加 `warmup_frames: u8` 与 `ready_mask: bool` 反馈入口；当节点从 `aggregate` 切向 `original` 时先发出预热请求并锁定旧表示，直至下游 `GeometryStreamingSystem` 回报目标页驻留就绪或满 5 帧后原子翻转可见切面。
- **角度调制流送排序（对照 `01` §3.2）与 `MassLOD` 250 桶分频（对照 `01` §4.2）**：
  - 流送优先级按视线夹角调制有效距离（正前方优先于背后）：
    $$d_{\text{eff}} = d \cdot \left(1 + \alpha_{\text{ang}} \cdot \frac{1 - \cos\theta}{2}\right)$$
  - 新增 `LodBucketScheduler`：将 $[0, d_{\max}]$ 划分为 $B = 250$ 个桶，线性累加实体数量按 `max_count[High/Med/Low]` 封顶并施加 10% 滞回区间，对不同 LOD 级施加 $T_{\text{tick}} \cdot (1 + u_i \in [-0.1, +0.1])$ 错峰抖动，支撑 1,000+ 至 10,000+ 场景人群平滑降级。

#### 优先级评级
- **`P0`（核心短板）**：`FastGeo` 零实体静态流送与 `MassLOD` 分桶调度是从 48 NPC 城市迈向百人/千人级开放城镇与百万级植被地表的决定性基础设施。

---

## 3. 第三层：物理、移动与动画层（3 个 Crate）

### 3.1 `engine-physics`

#### 现状与已有优势
- **源码定位**：[crates/engine-physics/src/](../../crates/engine-physics/src/)（`backend.rs`、`geometry.rs`、`query.rs`、`rapier_backend.rs`、`thread.rs`）。
- **已达成里程碑**：
  1. **静/动双树同步空间查询（`QueryWorld` / `QueryView`）**：将静态环境与动态/运动学代理隔离到两棵独立的 `Qbvh<u32>` 树，动态树采用 `REBALANCE_EDIT_THRESHOLD = 64` 惰性重平衡 + 运动学子步插值扫掠（`at_substep`），主线程零阻塞并发查询；
  2. **100% 查询-求解碰撞过滤对等**：`ResolvedFilter::allows` 与 `OwnerFilterHooks` 严格对称排除自身、归属骨骼与同主兄弟骨骼，同时保留跨角色物理交互；
  3. **1 帧异步 LWC 刚体求解与零稳态分配**：`PhysicsThread` 经 `bounded(1)` 通道双向回收 `PhysicsInputBuffer` / `PhysicsOutputBuffer`，`RapierBackend` 采用 256 m 触发 / 128 m 量化浮动原点、按 `EntityId` 排序保证确定性输出、球形关节 `w >= 0` 最短弧 + Rapier 0.22 `2·asin(q.xyz)` 精确马达映射及 `8 / 5 m/s` 滞回按需 CCD。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `02` §1.1–§1.6、§2.1–§2.2、§4.9）
1. **完全缺失布料（`ChaosCloth`）与软体/肌肉（`ChaosFlesh`）子解算器（对照 `02` §2.1–§2.2）**：`engine-physics` 当前仅覆盖刚体与球形关节，无法模拟披风、裙摆、绳索、旗帜的 XPBD 拉伸/二面角弯曲/锚绳（Tether）/空气动力学阻力与升力，也无法模拟四面体超弹性肌肉与软组织形变。这是高保真动作 RPG 角色表现力（如斗篷、马鞍挂饰、植被柔体交互）的头号物理缺口。
2. **缺少基于物理参数化的主动布娃娃 PD 控制器（对标 `02` §4.9 `PhysicsControl`）**：当前 `JointDrive` 直接暴露底层 `stiffness` / `damping` 与 `max_force`，缺乏按固有角频率 $\omega_n$、阻尼比 $\zeta$ 与骨骼有效转动惯量自动换算的角弹簧 PD 语义，也不支持骨骼组级世界空间/父空间混合驱动（如受击局部物理反馈 + 肌肉张力渐复）。
3. **底层求解器缺少 `Partial Island Sleep` 与刚体-角色耦合地面约束（对照 `02` §1.2、§1.5）**：`rapier3d 0.22` 采用整岛（Whole Island）休眠判定，在复杂堆叠体或多人物理交互中单个微动刚体即可唤醒整座物理岛；且缺少 Chaos 的 `CharacterGroundConstraint` 与 Shock Propagation（堆叠稳态逐层刚化），角色胶囊体目前仅以纯运动学方式推入物理世界，无法自然承受/反馈动态刚体质量推挤与船体/电梯惯性耦合。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-physics/src/cloth.rs`（XPBD 布料子解算器）、`crates/engine-physics/src/control.rs`（`PhysicsControl` PD 驱动换算），扩展 `crates/engine-physics/src/backend.rs` 与 `rapier_backend.rs`。
- **内置轻量 XPBD 织物解算器（`ClothSolver`，对齐 `02` §2.1）**：
  - 在 `PhysicsThread` 内于刚体子步后执行 4–8 步 XPBD 迭代，支持距离约束、二面角弯曲约束（Dihedral Bending）、长程锚绳（Tether）防拉长、胶囊/凸包骨骼碰撞投影，以及基于风场速度 $\mathbf{v}_{\text{rel}} = \mathbf{v}_{\text{tri}} - \mathbf{v}_{\text{wind}}$ 的气动阻力与升力：
    $$\Delta \lambda_i = \frac{-C_i(\mathbf{x}) - \tilde{\alpha}_i \lambda_i}{\nabla C_i \mathbf{M}^{-1} \nabla C_i^\top + \tilde{\alpha}_i}, \qquad \tilde{\alpha}_i = \frac{\alpha_i}{\Delta t^2}$$

    $$\mathbf{F}_{\text{aero}} = -\frac{1}{2} \rho_{\text{air}} A \left[ C_D \|\mathbf{v}_{\text{rel}}\| (\mathbf{v}_{\text{rel}} \cdot \hat{\mathbf{n}}) \hat{\mathbf{n}} + C_L \|\mathbf{v}_{\text{rel}}\| (\mathbf{v}_{\text{rel}} \times \hat{\mathbf{n}}) \times \hat{\mathbf{v}}_{\text{rel}} \right]$$
  - 输出顶点位置+法线增量缓冲经 `PhysicsOutputBuffer` 交付至 `engine-render-core` 蒙皮/顶点变形管线。
- **固有频率/阻尼比 PD 驱动（`PhysicsControlDrive`，对齐 `02` §4.9）**：
  - 按骨骼局部转动惯量 $I_{\text{eff}}$、目标频率 $f\ (\text{Hz})$ 与阻尼比 $\zeta$ 自动计算稳定弹簧刚度与阻尼：
    $$\omega_n = 2\pi f, \qquad k_p = I_{\text{eff}}\,\omega_n^2, \qquad k_d = 2\zeta\,I_{\text{eff}}\,\omega_n$$
- **面向未来开放世界的分层休眠与质量耦合**：在 `PhysicsBodySpawn` 中新增 `CharacterGroundLink`（允许角色胶囊向动态支撑平台施加反作用力冲量），并对超出局部活跃半径的刚体在进入休眠前按速度/角速度双阈值分岛冻结。

#### 优先级评级
- **`P0`（核心短板）**：布料物理（披风/衣物/绳索）与主动布娃娃 PD 控制是拉近次世代角色动态表现力差距的刚性需求。

---

### 3.2 `engine-mover`

#### 现状与已有优势
- **源码定位**：[crates/engine-mover/src/](../../crates/engine-mover/src/)（`mover.rs`、`modes.rs`、`layered.rs`、`traversal.rs`、`mover/{playback,simulation}.rs`）。
- **已达成里程碑**：纯数据 `MoverSyncState` + `MoverCheckpoint` 步级回放、统一 60 Hz 显示插值、开放 `ModeId(u32)`（内置 5 态 + `>= 1024` 热注册）、叠加 `LayeredMove`、连续厚度 Vault/Mantle 无死区探测、擦壁微推防穿隧 Sweep & Slide 以及零依赖 `engine-uaf` 的 `StepGraph` 契约。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `02` §3.3–§3.6）
1. **缺少 `LayeredMove` 优先级裁决与完整 4 种 `EMoveMixMode` 语义（对照 `02` §3.3）**：当前 [layered.rs](../../crates/engine-mover/src/layered.rs) 仅含 `Additive`、`Override` 与 `Blend(w)`，未区分 `OverrideVelocity`（仅覆写瞬时速度）与 `OverrideVelocityWithMaintainHorizontalMomentum` / `OverrideAll`，且缺少确定性 `priority` 排序（当冲刺、受击击退与技能突进同时生效时无法严格裁决）。
2. **扫掠滑动迭代未实现双墙折缝解算与残余时间子步防死循环状态机（对照 `02` §3.4–§3.5）**：当前 `mover.rs` 执行固定 3 次迭代 Sweep & Slide，遇到锐角双墙夹缝（Two-Wall Crease）时易出现来回震荡或速度骤降，且翻越/滑铲模式在单帧内中途结束时，未将**残余子步时间 $\Delta t_{\text{rem}}$** 结转给新模式继续推进（UE 5.10 `Mover` 通过时间片循环 + 最大迭代上限无缝过渡模式切换帧）。
3. **缺少物理线程内联求解（`ChaosMover` + `MoverAnimNext` 模式，对照 `02` §3.6）**：当前 `NpcMoverSystem` 与 `StepGraph` 全部运行在游戏线程上（基于同步 `QueryWorld`），当角色站在移动/旋转的物理船体、受爆炸冲击波推挤或与动态箱子互相挤压时，存在 1 帧刚体反馈滞后，无法像 `ChaosMover` 那样在异步物理线程子步内与刚体联合求解并执行确定性网络/物理回滚。

#### 具体改进方案
- **目标文件**：`crates/engine-mover/src/layered.rs`、`crates/engine-mover/src/mover.rs`、`crates/engine-mover/src/mover/simulation.rs`。
- **双墙折缝精确投影（对齐 `02` §3.5）**：当连续两次碰撞法线 $\hat{\mathbf{n}}_1, \hat{\mathbf{n}}_2$ 满足 $|\hat{\mathbf{n}}_1 \cdot \hat{\mathbf{n}}_2| < 0.99$ 时，直接沿两平面交线（折缝）方向投影剩余位移 $\mathbf{d}_{\text{rem}}$：
  $$\hat{\mathbf{c}} = \operatorname{normalize}(\hat{\mathbf{n}}_1 \times \hat{\mathbf{n}}_2), \qquad \mathbf{d}_{\text{slide}} = (\mathbf{d}_{\text{rem}} \cdot \hat{\mathbf{c}})\,\hat{\mathbf{c}}$$
  同时维持 3 次迭代后的残余时间切分循环（`while rem_dt > 1e-4 && iter < 4`），使模式中途切换时无缝消费剩余时间片。
- **补全 `LayeredMove::priority: u16` 与 4 态 `MixMode`**：按 `(priority desc, id asc)` 确定性归约，保证多个并发位移层行为可预测。
- **可选 `PhysicsCoupledHost` 适配器**：为需要物理推挤与移动平台精确附着的主角/坐骑提供在 `PhysicsThread` 子步内运行 `MoverComponent::integrate` 的可选路径，而普通人群继续保留高并发游戏线程 `QueryView` 批处理。

#### 优先级评级
- **`P1`（显著提质提效）**：现有 `engine-mover` 在城市探索与动作翻越上已非常扎实；补齐双墙折缝、残余时间片与可选物理耦合后，可完备支撑复杂地形/骑乘/战斗击退交互。

---

### 3.3 `engine-uaf`

#### 现状与已有优势
- **源码定位**：[crates/engine-uaf/src/](../../crates/engine-uaf/src/)（`module/*`、`abstract_skeleton/*`、`motion_bank/*`、`program/*`、`traits/*`、`graph.rs`、`warping.rs`、`history.rs`、`full_body_ik.rs`）。
- **已达成里程碑**（当前引擎对标 UE6 成熟度最高的模拟域模块之一！）：
  1. 完整落地 UE6 风格的 `UafModule` / `UafModuleInstance`（`TickGroup`、`ExecuteBindings_GT` + `ExecuteBindings_WT` 本帧零延迟生效）；
  2. `AbstractSkeleton` GUID 语义骨骼集合与跨骨架重映射、`SkeletonBankBinding` 预计算 `bind_model()` 与父闭 `JointPlan` 单角色骨骼 LOD；
  3. 加速 `PoseSearch`（精确剪枝 PCA KD-Tree、VP-Tree、BruteForce、注解与事件标签索引、`InteractionAlign`）、层次 `StateTree` + 多列 `Chooser` + `ProxyTable` + 零分配并行 `EvaluationVm`；
  4. 开放 `AnimState(u32)`、平滑档位切换 `PoseCadence`、`FullBodyRig` 全身 IK、4 种过渡模式（`Live`/`Freeze`/`Inertial`/`DeadBlend`）与 3 模式 `MotionWarpingTrait`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `02` §4.2–§4.8）
1. **惯性化与死混合数学模型可进一步升级至 UE 5.10 精确解析形式（对照 `02` §4.3）**：实读 [program/transition.rs](../../crates/engine-uaf/src/program/transition.rs) 可见，当前 `Motion::estimate` 已实现两帧差分速度捕获，但尚未采用 UE 5.10 的**带过零截断保护的五次多项式惯性化**（确保位置/速度/加速度在 $t_1$ 处连续归零、永不反向过冲）以及**带阻尼外推指数衰减的精确 `DeadBlending`**（含旋转角速度指数衰减半衰期 `ExtrapolationHalfLife`）。
2. **`MotionWarpingTrait` 仅支持单窗口且缺少精确接触对齐模式（对照 `02` §4.6）**：实读 [warping.rs:151](../../crates/engine-uaf/src/warping.rs#L151) 可见循环命中首个窗口即 `break`，且尚未利用 `WarpTarget::anchor_entity` 追踪移动目标（如奔跑中的坐骑/敌人），也缺少 UE 5.10 `UAFWarping` 的 `AdjustmentBlendWarp` 与多点 `PlannedAlignmentWarp`。
3. **缺少通用过程化绑定图（`ControlRig` / `RigVM`，对照 `02` §4.7）**：当前仅有硬编码的 `FullBodyRig`（骨盆/脊柱迭代吸收 + 4 肢 2-Bone IK），难以支持四足动物（马匹四肢地形贴合 + 颈脊柱弯曲）、双持武器手部约束、目光/头部 `LookAt` 或披风/挂件次级骨骼弹簧的资产化数据驱动编排。
4. **缺少神经网络蒙皮形变推理（`MLDeformer`，对照 `02` §4.8）**：对于英雄角色肩部/肘部/服饰褶皱与坐骑肌肉动态鼓包，线性混合蒙皮（LBS）存在“糖果纸扭曲”与体积塌陷，UE 5.10 通过 `NeuralMorphModel`（轻量 MLP + Morph Target 基矩阵）在 GPU Compute 上以极低成本（< 0.1 ms/角色）还原离线有限元肌肉/布料精度。
5. **`PoseSearch` 通道标准化与多角色同步岛（对照 `02` §4.2）**：可补齐 MAD（中位数绝对偏差）抗异常值通道归一化与多人协作 `InteractionIsland` 联合代价求解器（如上马、双人处决、递物对齐）。

#### 具体改进方案
- **目标文件**：`crates/engine-uaf/src/program/transition.rs`、`crates/engine-uaf/src/warping.rs`、`crates/engine-uaf/src/motion_bank/pose_search/`，新增 `crates/engine-uaf/src/rig_vm.rs` 与 `crates/engine-uaf/src/ml_deformer.rs`。
- **精确五次多项式惯性化与指数 `DeadBlending`（对齐 `02` §4.3）**：
  - 对每个标量偏差 $x_0$ 与初始速度 $v_0$，先求防过冲有效时长 $t_1 = \min\!\big(T,\; \max(-5 x_0 / v_0, \epsilon)\big)$（当 $x_0 v_0 < 0$ 时），构造初始加速度 $a_0 = \max\!\big((-8 v_0 t_1 - 20 x_0) / t_1^2,\; 0\big)$（同号抑制），解析求得五次多项式系数 $(A, B, C)$ 使 $x(t_1) = x'(t_1) = x''(t_1) = 0$：
    $$A = -\frac{a_0 t_1^2 + 6 v_0 t_1 + 12 x_0}{2 t_1^5}, \qquad B = \frac{3 a_0 t_1^2 + 16 v_0 t_1 + 30 x_0}{2 t_1^4}, \qquad C = -\frac{3 a_0 t_1^2 + 12 v_0 t_1 + 20 x_0}{2 t_1^3}$$

    $$x(t) = A t^5 + B t^4 + C t^3 + \frac{a_0}{2} t^2 + v_0 t + x_0$$
  - `DeadBlending` 对捕获的源姿态速度施加半衰期 $\tau$ 指数外推（$\mathbf{x}_{\text{ext}}(t) = \mathbf{x}_0 + \mathbf{v}_0 \frac{1 - e^{-\lambda t}}{\lambda}$，$\lambda = \ln 2 / \tau$），再以平滑曲线混入目标姿态，实现零额外源分支求值开销的高自然度中断过渡。
- **轻量数据驱动 `RigStack`（对标 `ControlRig`）**：在 `FullBodyRig` 之上抽象 JSON/资产可编排的 `RigOp` 节点序列（`AimConstraint` / `TwoBoneIk` / `FabrikChain` / `SpringBone` / `CopyTransform` / `TwistDistrib`），同时服务人形与四足坐骑骨架。
- **GPU `NeuralMorphModel`（Phase C，对标 `02` §4.8）**：将训练好的 2 层 MLP 权重（`Hidden = 128..256`）与稀疏 PCA Morph 基烘焙为 `MlDeformerAsset`，在 `engine-render-core` 蒙皮前计算着色器中前向推理输出每顶点位移增量。

#### 优先级评级
- **`P1`（显著提质提效）**：惯性化数学升级与 `RigStack`（支持四足/武器/LookAt）属近期高性价比升级；`MLDeformer` 归入 Phase C 英雄角色精修。

---

## 4. 第四层：RHI、着色器构建与渲染核心层（4 个 Crate）

### 4.1 `engine-rhi`

#### 现状与已有优势
- **源码定位**：[crates/engine-rhi/src/](../../crates/engine-rhi/src/)（`handles.rs`、`types.rs`、`pipeline.rs`、`commands.rs`、`encoder.rs`、`surface.rs`）。
- **已达成里程碑**：零 `ash`/`gpu-allocator`/WSI 依赖；全套 64-bit 透明句柄、Sync2 `BarrierPlan`、`DynamicRenderingPassDesc`、`RenderEncoder`/`ImmediateEncoder`、`RayTracingCapabilities` 与跨平台 HDR `SwapchainConfig`，使 6 个核心 `render-*` 功能包彻底脱离 Vulkan 绑定。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §5.2、`04` §2.1、§3.4）
1. **光追能力描述缺少跨厂商分级与现代扩展位**：实读 [engine-rhi/src/encoder.rs](../../crates/engine-rhi/src/encoder.rs) 与 [device.rs:85-96](../../crates/engine-rhi-vulkan/src/device.rs#L85-L96)，`RayTracingCapabilities` 仅有 `ray_query`、`acceleration_structure`、`cluster_acceleration`，缺少 `ray_tracing_pipeline`（SBT / `DispatchRaysIndirect`）、`shader_execution_reordering`（SER，`HitObject` 重排，UE 6.0 `LumenPT` 刚需）与 `opacity_micromap`（植被镂空光追加速）。
2. **管线描述子缺少特化常量与现代动态管线原语**：`ComputePipelineDesc` 与 `GraphicsPipelineDesc` 尚不支持 `SpecializationEntry`（对应 SPIR-V `OpSpecConstant`），导致着色器变体仍依赖预编译多份 SPIR-V；缺少 `draw_indexed_indirect_count`（GPU 驱动可变绘制数）、`ShaderObject` 独立着色阶段绑定及 Variable Rate Shading（VRS）附件描述。
3. **跨后端抽象尚未补齐异步计算/光追编码器方法**：`RenderEncoder` 目前偏重二级图形光栅命令，光追构建与 `DispatchRays` 仍未完全纳入后端无关命令契约。

#### 具体改进方案
- **目标文件**：`crates/engine-rhi/src/encoder.rs`、`crates/engine-rhi/src/pipeline.rs`、`crates/engine-rhi/src/commands.rs`。
- **扩展 `RayTracingCapabilities` 与光追管线契约**：
  - 增加 `ray_tracing_pipeline: bool`、`invocation_reorder: bool`（SER）、`opacity_micromap: bool`、`max_ray_recursion_depth: u32`；
  - 明确区分 `RayTracingTier::{None, StandardKhr, ClusterAccelerated, PathTracingSer}`，让上游自动适配 AMD / Intel / NVIDIA 全系光追硬件。
- **在 `ComputePipelineDesc` / `GraphicsPipelineDesc` 加入 `specialization: &'a [SpecializationValue]`**，对接 SPIR-V 特化常量与 UE6 `SHADER_SPECIALIZATION_*` 理念。

#### 优先级评级与落地状态
- **`P0`（已落地）**：已完成 `RayTracingTier::{None, StandardKhr, ClusterAccelerated, PathTracingSer}`、`RayTracingCapabilities` 现代扩展位（`ray_tracing_pipeline` / `invocation_reorder` / `opacity_micromap` / `max_ray_recursion_depth`）、`DeviceCapabilities` 扩展位（`draw_indirect_count` / `descriptor_buffer` / `shader_object` / `max_push_constants_size`）、`SpecializationEntry`/`SpecializationValue` 管线特化常量及 `RenderEncoder::draw_indexed_indirect_count`。

---

### 4.2 `engine-shader-build`

#### 现状与已有优势
- **源码定位**：[crates/engine-shader-build/src/lib.rs](../../crates/engine-shader-build/src/lib.rs)。
- **已达成里程碑**：纯标准库零外部依赖；自动生成共享 `engine_layout.slang` ABI 头文件；静态递归追踪 `#include` / `import` 输出精确 `cargo:rerun-if-changed`；作用域线程池并行编译 SPIR-V 1.6；自动向 Mesh Shader 配对片元着色器注入 `MeshShadingEXT` 与 `PerPrimitiveEXT`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §3.4）
1. **缺少特化常量（`SpecializationConstant`）代码生成与排列缩减机制**：当前 [render-lighting/build.rs](../../crates/render-lighting/build.rs) 需编译 **66 个**独立 SPIR-V 目标，大量变体仅差异在布尔宏开关（如 `USE_RAY_QUERY`、`AUDIT`、`IRRADIANCE` 等）。UE 6.0 将高频编译排列转为 `SHADER_SPECIALIZATION_BOOL/INT`，大幅削减编译时间与磁盘/内存 PSO 体积。
2. **缺少跨构建目录的内容哈希磁盘缓存**：`cargo clean` 或切换特性分支会触发全工作区 143 个 Slang 目标重新调用 `slangc`，未按 `(source_tree_sha256 + engine_layout_hash + slangc_version + flags)` 复用编译产物。
3. **缺少 SPIR-V 反射校验**：目前仅靠人工在 Rust 端写 `const _: () = assert!(size_of::<Push>() == ...)`，尚未自动解析 SPIR-V `OpMemberDecorate Offset` 与 PushConstant 块大小，易在复杂结构体增删字段时出现隐蔽对齐错位。

#### 具体改进方案
- **目标文件**：`crates/engine-shader-build/src/lib.rs`。
- **内容哈希缓存（`.shader-cache/`）**：基于已收集的传递依赖源文件集合 + `engine_layout.slang` + `slangc --version` 计算 SHA-256，命中直接拷贝 `.spv` 并跳过进程启动，将干净全量构建着色器耗时压降至亚秒级。
- **SPIR-V 特化常量支持与 PushConstant 反射断言**：为 `ShaderTarget` 新增 `.with_spec_constants(...)` 与反射校验器，构建期解析编译出的 SPIR-V 校验 `OpTypeStruct` PushConstant 字节大小并输出常量表供 `PipelineRegistry` 安全传参。

#### 优先级评级
- **`P1`（显著提质提效）**：随着渲染功能扩展（Substrate / TSR / VolumetricCloud / HairStrands / LumenPT），着色器目标数将突破 250+，内容哈希缓存与特化常量对开发效率与 PSO 内存控制至关重要。

---

### 4.3 `engine-rhi-vulkan`

#### 现状与已有优势
- **源码定位**：[crates/engine-rhi-vulkan/src/](../../crates/engine-rhi-vulkan/src/)（`device.rs`、`resources.rs`、`pipelines.rs`、`commands.rs`、`rhi_thread/*`、`swapchain.rs`、`mega.rs`、`profiler.rs`、`validation.rs`、`vulkan_interop.rs`）。
- **已达成里程碑**：
  1. 严格屏蔽 `ash::vk`（仅保留窄接口 `vulkan_interop`）；
  2. Vulkan 1.3 Dynamic Rendering + Sync2 + Timeline Semaphore + 3 硬件队列（Graphics / Dedicated AsyncCompute / Dedicated Transfer DMA）+ 无锁 `AtomicU64` 视口合并与 100 ms 防拖放死锁跨平台 `VulkanSwapchain`（含 HDR10 / scRGB）；
  3. 磁盘持久化 `VkPipelineCache`、支持任意偏移绑定的 `TransientMemoryHeap`、`GpuProfiler`（`Isolated`/`Overlap`）与单调代次 `ResourceValidation`；
  4. 前沿的 NV `MegaDevice`（`SharedClusterTemplate`、`SharedClusterInstances`、`SharedScratchPool`、`compile_trusted`）。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §5.2、`04` §2.1）
1. **【P0 硬短板】硬件光追被硬绑定在 `VK_NV_cluster_acceleration_structure` 上**：源码核实 [device.rs:84-97, 327-336](../../crates/engine-rhi-vulkan/src/device.rs#L84-L97) 与 [mega.rs:38-64](../../crates/engine-rhi-vulkan/src/mega.rs#L38-L64)，`Features::probe` 要求同时具备 `VK_NV_cluster_acceleration_structure` + `VK_KHR_acceleration_structure` + `VK_KHR_ray_query`。只要硬件不支持 NV 专有簇加速结构（**所有 AMD RDNA2/3/4、Intel Arc、以及未装最新 NV 驱动的 RTX 显卡**），`device.mega` 直接退化为 `None`，导致 `ray_query` 与 `acceleration_structure` 全军覆没，退回纯屏幕空间/VSM！
2. **缺少标准 `VK_KHR_ray_tracing_pipeline` 与跨厂商 SER（`VK_EXT_ray_tracing_invocation_reorder` / `VK_NV_ray_tracing_invocation_reorder`）**：无法运行 UE 6.0 `LumenPT` 与全材质 Hit Lighting（需要 RayGen/CHS/AHS/Miss Shader Binding Table 与 `HitObject` 波前重排）。
3. **Bindless 描述符仍为旧式 `UPDATE_AFTER_BIND` 固定槽位集（对标 `03` §5.2 `DescriptorBuffer` / `DescriptorHeap`）**：当前 `BindlessHeap` 上限为 `4096 Sampled / 1024 Storage / 64 Samplers` 与 `128 B` Push Constants，在超大开放世界（上万虚拟纹理图集、SVT/RVT 页表、大量临时资源与复杂材质参数）中受限于驱动描述符更新开销与 128 B Push 上限（UE 5.10 `VulkanBindlessDescriptorManager` 已采用 `VK_EXT_descriptor_buffer` / `VK_EXT_descriptor_heap` + 256 B Push Data）。
4. **Sync2 屏障未做全局内存屏障折叠 & 缺少独立中断回收线程（对照 `03` §5.2）**：当前 [rhi_thread/record.rs](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs) 逐项提交 `BufferBarrierDesc` 与非布局变更 `ImageBarrierDesc`，未应用 UE `r.Vulkan.UseMemoryBarrierOpt = 1` 将无布局转换的屏障全部折叠进单条全局 `VkMemoryBarrier2`；且提交与 Timeline 回收同处单条 `RhiThread`，缺少类似 UE `Submission Thread + Interrupt Thread` 的解耦以进一步隐藏阻塞等待与反馈回读延迟。
5. **缺少 `VK_EXT_shader_object` 与有界 LRU PSO 驱逐**：长会话动态流送场景中，无界缓存全部图形 PSO 可能导致驱动主机内存缓慢增长，且动态材质组合在冷编译时易产生微卡顿。

#### 具体改进方案
- **目标文件**：`crates/engine-rhi-vulkan/src/device.rs`、`crates/engine-rhi-vulkan/src/mega.rs`、新增 `crates/engine-rhi-vulkan/src/ray_tracing.rs`（标准 KHR BLAS/TLAS 与可选 RT Pipeline/SER），优化 `crates/engine-rhi-vulkan/src/rhi_thread/record.rs` 与 `pipelines.rs`。
- **【P0】彻底解耦标准 KHR 光追与 NV 簇光追**：
  - 将 `VulkanDevice::mega` 拆分为 `rt_khr: Option<KhrRayTracingDevice>`（仅需 `VK_KHR_acceleration_structure` + `VK_KHR_ray_query` + `VK_KHR_deferred_host_operations`，全厂商 AMD/Intel/NV 通用）与可选加速层 `mega_nv: Option<MegaDevice>`（`VK_NV_cluster_acceleration_structure`）；
  - `KhrRayTracingDevice` 实现标准三角形 BLAS 构建/更新（支持 `PREFER_FAST_TRACE` 静态与 `ALLOW_UPDATE` 蒙皮/风动动态 BLAS）与统一 TLAS 构建，`RayTracingCapabilities` 独立回报 `ray_query`、`acceleration_structure` 与 `cluster_acceleration`。
- **【P1】Sync2 全局内存屏障折叠**：在 `record_pass` 降级 `BarrierPlan` 时，将全部 `BufferBarrierDesc` 以及满足 `old_layout == new_layout` 的 `ImageBarrierDesc` 的 `(src_stage, src_access, dst_stage, dst_access)` 按位或归并到单条 `VkMemoryBarrier2`，减少 40%–70% 驱动屏障遍历 CPU 开销。
- **【P2】硬件前沿扩展**：在探测到扩展时依次启用 `VK_KHR_ray_tracing_pipeline` + `VK_EXT/NV_ray_tracing_invocation_reorder`（支撑 `LumenPT`）、`VK_EXT_descriptor_buffer`（将 Push Data 扩至 256 B 并消除描述符池碎片）与 `VK_EXT_shader_object`。

#### 优先级评级与落地状态
- **`P0`（核心 P0/P1 已落地）**：已在 [ray_tracing.rs](../../crates/engine-rhi-vulkan/src/ray_tracing.rs)、[device.rs](../../crates/engine-rhi-vulkan/src/device.rs)、[mega.rs](../../crates/engine-rhi-vulkan/src/mega.rs)、[convert.rs](../../crates/engine-rhi-vulkan/src/convert.rs) 与 [pipelines.rs](../../crates/engine-rhi-vulkan/src/pipelines.rs) 落地：
  1. 标准 KHR 光追（`KhrRayTracingDevice` + `KhrBlas` 静态构建/动态 `ALLOW_UPDATE` refit + 通用 `RayTopLevel`）彻底与 NV `MegaDevice` 解耦；
  2. 独立探测 RT Pipeline / SER / OMM / DescriptorBuffer / ShaderObject / `draw_indirect_count` / `max_push_constants_size`；
  3. Sync2 全局内存屏障折叠（`build_vk_barriers_with_stats` + `RhiStats::barriers_input/barriers_submitted`，RTX 5070 实测 `afterlight` 单帧提交屏障 `386 -> 195`（降 49.5%，91.6 FPS，`faults: 0`）、`kovir` `345 -> 181`（降 47.5%，126.1 FPS，`faults: 0`））与 SPIR-V 特化常量（`PackedSpecialization`）及 `cmd_draw_indexed_indirect_count`。

---

### 4.4 `engine-render-core`

#### 现状与已有优势
- **源码定位**：[crates/engine-render-core/src/](../../crates/engine-render-core/src/)（`snapshot/*`、`static_scene/*`、`gpu_scene/*`、`geometry_streaming/*`、`virtual_texture/*`、`ray_scene/*`、`rdg/*`、`pipeline_registry.rs`、`reconstruction/*`）。
- **已达成里程碑**（当前引擎最具含金量的核心中台！）：
  1. 双 ECS 增量快照（未变更静态块零重提）+ `.hcut` HLOD 聚合与 `static.rpack` 按需流送；
  2. 去中心化 `PipelineRegistry`（并行编译 + `.vkcache`）与支持视口缩放自动退役的 `FeatureStorage`；
  3. **动态 1D 区间 RDG 瞬态堆别名**（[rdg/transient.rs](../../crates/engine-render-core/src/rdg/transient.rs)，降序首次适应自动装箱 13 个内置靶 + 任意插件 `declare_transient_image`，实测省 ~42 MiB）+ `SharedGpuScratch` 跨帧槽复用（省 ~386 MiB）；
  4. **Mega Geometry 共享每 `AssetId` 风动模板**（[ray_scene/wind.rs](../../crates/engine-render-core/src/ray_scene/wind.rs)，实测将 `RayScene` CPU/录制 P95 从 27.66 ms 压降至 8.06 ms、RT 显存降 71.5 MiB）；
  5. 完整的 `.ndag` v12 虚拟几何流送与 `.vtex` v5 SVT 稀疏虚拟纹理流送闭环。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §1.6、§3、§5.1）
1. **缺少 `FSceneCulling` 分层 8×8×8 空间哈希粗剔除（对照 `03` §1.6）**：当前 `GpuSceneCache` 将全部活跃实例扁平存放在 `instances_gpu_buf`，每帧主视图、Recovery 视图以及 VSM 阴影视图均需线性扫描全量实例表执行剔除。在百万实例级开放世界与多盏局部光 VSM 视图下，线性扫描将成为 GPU 剔除瓶颈（UE 5.10 通过 8×8×8 分层空间哈希 + 64-bit `CoarseCellMask` + 64 实例 Chunk + 32-bit `ActiveViewMask` 实现多视图组共享粗剔除）。
2. **`GpuSystemGraph`（RDG）缺少相邻 `RenderPass` 合并、自动最优 `AsyncCompute` Fork/Join 围栏与跨队列瞬态别名（对照 `03` §5.1）**：
   - 当前动态 1D 区间装箱基于 `RenderSystemGraph` 静态系统拓扑序计算单队列区间 `[first_use, last_use]`，尚不支持如 UE `FRHITransientAllocationFences` 那样精确追踪双管线（Graphics + AsyncCompute）的异步瞬态别名，且目前仅 `LightGrid` 运行在 `AsyncCompute` 队列（未把 `HiZ`、`ShadowCulling`、`LightingCache`、`VolumetricFog` 或 `Bloom` 卸载至异步计算队列并由 RDG 自动计算最紧致 $P_{\text{fork}} / P_{\text{join}}$ 围栏）；
   - RDG 尚未实现相邻兼容图形附件的 `RenderPass` 自动合并（`MergeRenderPasses`）及多线程并发 RDG 过渡编译。
3. **`RayScene` 缺少标准 KHR BLAS 路径与双层级近/远场 TLAS（`FarFieldTLAS`，对照 `04` §4.5）**：当前 `RayScene` 依赖 NV 簇模板，且采用单一 TLAS；在数公里级开放世界（山脉、远城、天际线）中，将全部远景放入精细 TLAS 会造成显存和 BVH 遍历崩溃，需要近场精细 TLAS + 远场 HLOD 代理 `FarFieldTLAS` 抖动衔接。
4. **`VirtualTextureSystem` 仅有 SVT，缺少 Runtime Virtual Texturing（RVT，对照 `03` §3）**：对于开放世界多材质混合地形（雪地、泥路、草皮、车辙、贴花、足迹），若无 RVT 按页实时烘焙并 GPU BC 压缩缓存，每像素须采样 8–16 张贴图并反复混合，带宽开销极高。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-render-core/src/gpu_scene/spatial_culling.rs`、`crates/engine-render-core/src/ray_scene/khr_blas.rs`、`crates/engine-render-core/src/virtual_texture/rvt.rs`，升级 `crates/engine-render-core/src/rdg/plan.rs` 与 `rdg/transient.rs`。
- **【P0】`RayScene` 双层光追与全厂商 KHR BLAS 适配**：
  - 按 `DeviceCapabilities::ray_tracing` 透明分派：支持 NV CLAS 时走现有 `SharedWindAsset` + `ClusterTemplates` 快路径；仅支持标准 KHR 光追时走 `KhrBlasPool`（基于每 `AssetId` 根切面/高精网格构建共享静态 BLAS，动态角色/风动植被走 `ALLOW_UPDATE` refit）；
  - 增设 `FarFieldTLAS` 承接 `RepresentationIndex` 选出的远景 HLOD 聚合网格，近远场通过抖动半径 $d_{\text{near}} \in [180, 220]\text{ m}$ 平滑衔接。
- **【P0】`SceneCulling` 分层空间哈希粗剔除（对齐 `03` §1.6）**：
  - 将静态与动态实例按尺度层级 $\ell = \lceil \log_2(2 R_{\text{sphere}} / S_0) \rceil$ 归入 $8\times 8\times 8$ 哈希块，每块维护 64-bit `CoarseCellMask` 与 64-实例紧凑 Chunk（20 B `PackedChunkAttributes`），单次多视图粗剔除输出带 `active_view_mask: u32` 的工作项，同时喂给主几何与多级 VSM 阴影。
- **【P1】RDG 双管线 Fork/Join 自动围栏与更多 AsyncCompute 卸载**：
  - 在 `rdg/plan.rs` 实现正反两趟扫描计算精确跨队列同步边界：
    $$P_{\text{fork}} = \max(\text{CrossPipeProducer},\; P_{\text{fork,curr}}), \qquad P_{\text{join}} = \min(\text{CrossPipeConsumer},\; P_{\text{join,curr}})$$
  - 在 `rdg/transient.rs` 扩展 `TransientInterval` 为双管线围栏对 `(gfx_range, compute_range)`，将 `Gtao`、`LightingCache`、`VolumetricFog` 与 `Bloom` 逐步卸载至 `AsyncCompute` 队列并与主图形光栅重叠执行（目标释放 1.0–2.5 ms/帧 GPU 冒泡时间）。
- **【P1】Runtime Virtual Texturing（RVT）**：复用现有 `VirtualTextureSystem` 页表与 `136×136` 物理池机制，新增 GPU Compute 页烘焙器（支持地形混合/路网/雪地足迹贴花）与实时快速 BC1/BC5 压缩 Pass，按需响应 SVT 同款反馈哈希流式刷新。

#### 优先级评级与落地状态
- **`P0`（核心 P0/P1 已落地）**：已在 [ray_scene/khr_blas.rs](../../crates/engine-render-core/src/ray_scene/khr_blas.rs)、[gpu_scene/spatial_culling.rs](../../crates/engine-render-core/src/gpu_scene/spatial_culling.rs)、[rdg/batches.rs](../../crates/engine-render-core/src/rdg/batches.rs)、[rdg/transient.rs](../../crates/engine-render-core/src/rdg/transient.rs)、[rdg/lower.rs](../../crates/engine-render-core/src/rdg/lower.rs) 与 [virtual_texture/rvt.rs](../../crates/engine-render-core/src/virtual_texture/rvt.rs) 落地：
  1. `RayScene` 按能力自动分派 NV CLAS 快路径或跨厂商 `KhrBlasPool` 标准 KHR 路径，并引入近/远场 `[180, 220] m` 衔接的 `FarFieldTlas`；
  2. `SpatialHashSceneIndex`（8×8×8 块、64-bit `coarse_cell_mask`、64 实例 Chunk / 20B `PackedChunkAttributes`、32 视图多视锥粗剔除）随脏补丁增量接入 `GpuSceneCache`；
  3. RDG 暴露两趟跨队列 Fork/Join 围栏计数、双管线安全 `TransientInterval`（`async_range` / `queue_mask`）与支持 `Load`/`DontCare` 的相邻 `RenderPass` 合并；
  4. 落地 `RuntimeVirtualTexture`（RVT 页表祖先回退、世界坐标 `RvtDirtyRect` 脏区失效与帧预算烘焙队列）。

---

## 5. 第五层：独立渲染功能层（8 个 Crate，彼此零依赖）

### 5.1 `render-geometry`

#### 现状与已有优势
- **源码定位**：[crates/render-geometry/src/](../../crates/render-geometry/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`culling.rs`、`raster.rs`、`push.rs`）与 20 个 Slang 目标（`cluster_{instances,bvh,occlusion,mesh,soft_rast}.slang`、`brick_*.slang`、`hiz_build.slang`、`geometry_vis.slang`）。
- **已达成里程碑**：
  1. **零 `engine-rhi-vulkan` / `ash` 依赖**，完全通过 `engine-rhi::RenderEncoder` 与 `DynamicRenderingPassDesc` 录制二级光栅命令；
  2. 两阶段遮挡剔除（`Main` + `HiZMid` + `Recovery` + `HiZFinal`），支持双层 64 路 BVH8 组内展开（[cluster_bvh.slang](../../shaders/cluster_bvh.slang)）；
  3. 统一 64-bit `vis64_buf` 四路混合光栅：传统间接绘制、`VK_EXT_mesh_shader` 硬件不透明/镂空簇、计算软光栅微三角形、以及按 64 深度桶排序的 `4×4×4` SGGX 微体素砖块硬件/软件光栅，且已支持 GPU 原生非展平 `GpuAssemblyPart` 遍历（`openPart`）。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §1.2–§1.5）
1. **缺失 GPU 自适应细分与微多边形置换管线（对标 `03` §1.5 `NaniteSplit` / `TessellationTable` / `NaniteDice`）**：当前无法在运行时依据置换贴图把中低精度岩石、雪地、路面、树皮动态切分为约 2 像素宽的微三角形并写入 `vis64_buf`，导致地表与近景岩石微轮廓高度依赖离线超高模或法线贴图假凹凸。
2. **BVH8 固定层级乒乓派发易触发队列溢出（对照 `03` §1.2 自适应多级 BFS）**：实读 [cluster_bvh.slang:91-95](../../shaders/cluster_bvh.slang#L91-L95) 与 [cluster_occlusion.slang:38-44](../../shaders/cluster_occlusion.slang#L38-L44) 可见，当前采用固定深度间接乒乓缓冲与静态硬上限（`DAG_TRI_LIMIT = 1 << 21`、`DAG_BRICK_LIMIT = 524_288`），在深层级超大景观或多级 `NaniteAssembly` 嵌套下容易增加 `CARGS_STAT_QUEUE_OVERFLOW`。
3. **动态蒙皮簇剔除包围盒未做逐节点 16 骨紧致变换（对照 `03` §1.5 `SkinClusterBounds`）**：当前对蒙皮实例采用保守膨胀包围球，在数百名近景角色同屏时会导致大量本可剔除的背面/越界簇进入光栅化阶段。

#### 具体改进方案
- **目标文件**：新增 `shaders/cluster_split.slang`、`shaders/cluster_dice_rast.slang` 及 `crates/render-geometry/src/tessellation.rs`，更新 `crates/render-geometry/src/schedule.rs`、`culling.rs` 与 `build.rs`。
- **GPU 自适应细分与置换（对齐 `03` §1.5）**：
  - 在 `engine-render-core` 预生成 `TessellationTable`（`SIZE = 14`，15-bit 定点重心坐标查找表）；
  - 在 `ClusterOcclusion`（Main 与 Recovery 两阶段）对带置换标志的三角形计算屏幕边细分因子：
    $$T_i = \frac{\|\mathbf{P}_{i_0} - \mathbf{P}_{i_1}\|}{\max\!\big(\min(z_{i_0}, z_{i_1}),\; z_{\text{near}}\big)} \cdot \text{LODScale} \cdot \text{InvDiceRate} \cdot \text{DistantScale}$$
  - 当 $\max(T_x, T_y, T_z) > 14$ 时进入 `cluster_split.slang` 最多 6 级递归拆分，采用 **Nießner & Loop (2021) 位移法线锥紧致包围盒**剔除子 Patch：
    $$\mathbf{A} = \gamma\,|\mathbf{c}|, \qquad \mathbf{B} = \sqrt{\max(0, 1 - \gamma^2)\cdot \max(0, \mathbf{1} - \mathbf{c}\odot\mathbf{c})}$$

    $$\text{Cap}_{\min} = \mathbf{A} - \mathbf{B}, \qquad \text{Cap}_{\max,k} = \begin{cases} 1.0, & |c_k| \ge \gamma \\ A_k + B_k, & |c_k| < \gamma \end{cases}$$
  - 最终在 `cluster_dice_rast.slang` 中查表生成微三角形、采样置换贴图并经 `InterlockedMax` 原子写入 `vis64_buf`。
- **紧致蒙皮节点包围盒**：消费 `.ndag` v13 节点级最多 16 骨索引表，在 `cluster_bvh.slang` 中用活动骨骼最小/最大位移重构紧致局部 AABB。

#### 优先级评级
- **`P0`（核心短板）**：GPU 自适应细分置换是《巫师 4》级自然地表、岩石、积雪车辙与树干微几何保真度的决定性能力。

---

### 5.2 `render-material`

#### 现状与已有优势
- **源码定位**：[crates/render-material/src/](../../crates/render-material/src/)（`build.rs`、`pipelines.rs`、`lib.rs`）与 `shaders/{material_bin_*, material_resolve, material_eval, bsdf}.slang`。
- **已达成里程碑**：零 Vulkan/`ash` 依赖；基于 `vis64_buf` 的 5 阶段间接分桶延迟着色（`Clear → Count → Reserve → Scatter → Shade`）；开放 `MaterialPassRegistry` + `MaterialBinId` 扩展机制；[material_resolve.slang](../../shaders/material_resolve.slang) 支持解析透视重心梯度、双帧蒙皮精准运动矢量与 8×8 抖动 SVT 反馈；[bsdf.slang](../../shaders/bsdf.slang) 支持清漆（`coat`）、椭圆各向异性 GGX（`ellipticalD`）、薄透射与 `coverageEmission`。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §2 `Substrate`）
1. **`surface_buf` 仅支持 1024 材质上限且缺少多闭合（Multi-Closure）物理分层表达**：实读 [bsdf.slang:16-18](../../shaders/bsdf.slang#L16-L18) 可见 `surfaceMaterial` 使用 `key & 1023` 仅保留 **10-bit 材质槽索引（上限 1024 种材质）**，且 G-Buffer 固定为单层标量属性（`gbuf_albedo` + `gbuf_normal` + 32-bit `surface_buf`）。面对复杂材质（泥泞湿甲、绒毛织物+皮革、皮肤次表面+汗水清漆、积雪覆盖岩石），无法像 Substrate 那样通过 `MaterialTextureArray`（`Layout 0/1/2`）按像素自适应编码多闭合 Slab 并执行精确的垂直/水平透射衰减与粗糙度折射传播。
2. **缺少 GGX 多散射能量守恒补偿与粗糙漫反射（对照 `03` §2c）**：当前 BRDF 未叠加 Turquin / Fdez-Agüera 多散射能量补偿项，高粗糙度金属与暗色介质在掠射角存在能量损失偏暗；且缺少次表面散射 **Burley / MFP 近似** 与布料 **Disney Sheen LTC（Fuzz）**。
3. **光照端未按材质复杂度执行 8×8 Tile 分类**：简单石材/墙面像素与包含清漆/各向异性/次表面的复杂像素在后续光照 Pass 中走同一条分支路径，浪费高寄存器占用率。

#### 具体改进方案
- **目标文件**：`shaders/bsdf.slang`、`shaders/material_resolve.slang`、`shaders/material_eval.slang`、`crates/render-material/src/lib.rs`，新增 `shaders/material_tile_classify.slang`。
- **突破 1024 材质上限并引入精简 Substrate 双闭合编码**：
  - 将 `surface_buf` 从 32-bit 升级为 **64-bit（`uint2`）核心头 + 可选扩展侧池**（`material_id` 扩至 16-bit 支持 65,536 种材质，保留 22-bit 切线与 12-bit 特性掩码 `[Coat | Aniso | Fuzz | SssMfp | DualLobe | MultiSlab]`）；
  - 在 `MaterialResolve` 末尾增加轻量 8×8 `WaveActiveBitOr` Tile 分类 Pass，输出 `Simple` / `Single` / `Complex` 三类间接派发列表供 `render-lighting` 零分支特化消费。
- **多散射能量守恒与垂直涂层透射公式（对齐 `03` §2c）**：
  - 基于现有 `brdf_lut`（存储方向反照率 $E(\mu) = f_x + f_y$）施加多散射能量补偿与漫反射能量守恒：
    $$f_{\text{ms}} = 1 + F_0 \left(\frac{1}{E(\mathbf{n}\cdot\mathbf{v})} - 1\right), \qquad k_d = (1 - m)\cdot\big(1 - \bar{F}_{\text{spec}}(\mathbf{n}\cdot\mathbf{v})\big)$$
  - 为垂直双层（如湿泥/清漆覆于底层）实现视图与光照方向 Beer-Lambert 透射衰减与下层粗糙度方差叠加：
    $$T_V(\theta_v) = \exp\!\left(-\frac{\sigma_t d}{\max(|\cos\theta_v|, 10^{-4})}\right), \qquad T_L(\theta_l) = T_N^{1 / \max(\cos\theta_l, 10^{-3})}$$
  - 新增 `SheenLTC` 绒毛衰减 $\text{Atten}_{\text{under}} = \operatorname{lerp}(1, 1 - E_{\text{cloth}}, w_{\text{fuzz}})$ 与 `Burley` 次表面透射项，直接服务角色皮肤、毛皮披风与叶片。

#### 优先级评级
- **`P1`（显著提质提效）**：材质槽扩展至 16-bit、多散射能量守恒、Fuzz/SSS 与 8×8 Tile 分类可在不推翻现有分桶框架的前提下显著拉升角色皮肤/皮革/雪地/金属质感。

---

### 5.3 `render-shadow`

#### 现状与已有优势
- **源码定位**：[crates/render-shadow/src/](../../crates/render-shadow/src/)（`build.rs`、`pipelines.rs`、`vsm_state.rs`、`schedule.rs`、`culling.rs`、`raster.rs`、`lib.rs`）与 `shaders/{ray_shadow, shadow_mask, vsm_*}.slang`。
- **已达成里程碑**：零 `ash` 依赖；硬件光追主光阴影（`RayShadows`）与 15 阶段双切片 VSM（`Vsm`）完全互斥，`RayShadows` 激活时 `VsmShadowState` 零分配（省 ~118 MiB）；[shadow_mask.slang](../../shaders/shadow_mask.slang) 已具备 6 射线 × 3 步跨页 SMRT 接触硬化软影与 4 步屏幕空间 HZB 接触阴影。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `03` §4 `VSM`）
1. **VSM 物理页池容量过小（仅 256 页）且仅支持 1 盏主方向光**：当前 `vsm_pool` 为 `2048×4096`（每切片 256 个 `128×128` 物理页，覆盖 5 级 Clipmap `[8..128 m]`），在 4K 显示或复杂高空远眺视角下页池极易饱和退回远景级联 `shadow_map_far`；且**完全缺少点/聚/面局部光 VSM**，导致无 HWRT 设备或开启混合光追降级时局部阴影缺失第一级 VSM 加速。
2. **静态/动态物理页缓存失效粒度粗**：尚未实现 UE 5.10 的**静态物理页跨帧零重光栅持久化 + 仅动态移动物体包围盒精准失效动态切片**（`FVirtualShadowMapArrayCacheManager`），导致静态建筑与地形在相机微动或少量角色行走时仍重复光栅化大量静态簇。
3. **缺少 Wave-Uniform 单页 PCSS 快路径**：实读 [shadow_mask.slang:57-82](../../shaders/shadow_mask.slang#L57-L82) 可见，每条 SMRT 步进均独立执行跨页坐标换算与页表间接查询；UE 5.10 通过 `WaveActiveAllEqual(PageCoord)` 检测同波前落入同一物理页时直接走零跨页寻址的单页 PCSS/SMRT，显著降低 VSM 解析耗时。
4. **残留 `engine-rhi-vulkan` 直接依赖**：仅用于 `vsm_state.rs` 创建缓冲与图像，尚未彻底收口至 `engine-rhi`。

#### 具体改进方案
- **目标文件**：`crates/render-shadow/src/vsm_state.rs`、`shaders/vsm_invalidate.slang`、`shaders/vsm_allocate.slang`、`shaders/shadow_mask.slang`。
- **可配置大容量双切片物理池 + 静态页真缓存**：
  - 将 `vsm_pool` 升级为按显存预算可配置（默认 1024 页 `4096×8192`，高配 2048–4096 页，采用 `R32Uint` 原子深度 + `Static` / `Dynamic` 真正独立缓存），仅当移动刚体/蒙皮/风动实例 AABB 投影与某页相交时标记该页动态切片脏，静态切片跨帧零重绘；
  - 接入 `engine-render-core` 新增的 `SceneCulling` 32-bit `ActiveViewMask`，实现主光多级 Clipmap + 局部光 Cubemap/Spot VSM 共享粗剔除。
- **Wave-Uniform 单页快路径**：在 `shadow_mask.slang` 中检测 `WaveActiveAllEqual(vid)` 且样本偏移不越出当前 `128×128` 页边界时直接索引缓存的 `tile_origin`，跳过循环内页表间接加载。
- **清除 `engine-rhi-vulkan` 依赖**：通过 `engine-render-core` 提供的后端无关资源工厂接口分配 `VsmShadowState`，使全部 7 个核心 `render-*` 包达成 100% 零 Vulkan 依赖。

#### 优先级评级
- **`P1`（显著提质提效）**：对于无硬件光追（或需大规模局部光 VSM 级联）的平台与 4K 阴影锐度，升级 VSM 缓存与容量是关键保障。

---

### 5.4 `render-lighting`

#### 现状与已有优势
- **源码定位**：[crates/render-lighting/src/](../../crates/render-lighting/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`light_grid.rs`、`world_grid.rs`、`direct/*`、`cache.rs`、`gi.rs`、`radiance.rs`、`irradiance.rs`）与 66 个 Slang 计算着色器。
- **已达成里程碑**（**本引擎当前最具前瞻性、最逼近 UE 6.0 核心理念的模块！**）：
  1. **已落地 UE 6.0 级稀疏世界表面缓存（`LightingCache`）**：实读 [world_cache.slang](../../shaders/world_cache.slang)、[world_cache_update.slang](../../shaders/world_cache_update.slang) 与 [layout.rs:153-162](../../crates/engine-render-core/src/layout.rs#L153-L162)——20-bit 哈希目录（1M 槽）、524,288 紧凑数据池（50% 负载）、24 级尺度（`WC_FINE = 0.128 m`）、每帧 256 条尾部 `cs_defrag` 退碎片、`worldParent` 父级历史继承、自适应 `worldRetention` TTL、以及 3 反弹 `cs_propagate` 反向传播与大气衰减 `throughAir`；
  2. **已落地 UE 6.0 级 MegaLights 直接光核心**：实读 [light_screen_guide.slang](../../shaders/light_screen_guide.slang)（128-bit `visible` + 64-bit `hidden` 8×8 Tile Bloom 引导）、[light_proposal.slang](../../shaders/light_proposal.slang)（`StratifiedCdf4` 分层 WRS + 相邻同光射线合并）、[direct_denoise.slang](../../shaders/direct_denoise.slang)（12-tap Catmull-Rom + 21-tap YCoCg LDS 时域）与 [direct_spatial.slang](../../shaders/direct_spatial.slang)（Hammersley 同心圆盘 + CV 残差噪声早退 + 置信度方差检测）；
  3. **多模式间接光照与物理大气**：14 阶段 `Gi12` 屏幕定向探针（16 px 间距 + 自适应探针）+ 4 级 `RadianceCache` / 6 级 `IrradianceField`、异步计算两级 `LightGrid`（支持 2048 活跃灯）、`WorldOccluders` 离屏失效以及 Hillaire 2020 物理天空 LUT。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §2、§3、§4）
1. **缺少 UE 6.0 `LumenPT` 全统一 1-spp 硬件路径追踪管线（对照 `04` §2）**：当前光照仍为“MegaLights 直接光 + GI12/IrradianceField 间接光 + Reflections 反射”三路分治，需要分别维护各自降噪与历史拼接；尚未引入 UE 6.0 的 `LumenPT`（跨厂商 SER `HitObject` + 射线锥终止接入 `world_cache` + Bounded VNDF + $\sqrt{\text{Lum}}$ 俄罗斯轮盘 + 无需专用降噪器直接由 TSR/RR 吸收）。
2. **`MegaLights` 尚缺四项 UE 5.10 / 6.0 关键优化（对照 `04` §3.3–§3.4）**：
   - 缺少 **4-Rooks `2×2` 降采样 + 随机双线性上采样** 与 **Z-Order `32×32` 莫顿曲线波前压缩**（直接影响 4K 下百万局部光追踪吞吐）；
   - 缺少 **VSM → 50 步 HZB 前推 `RayDistance` → HWRT / `FarFieldTLAS` 三级可见性级联** 与 **SSS 光源向表面反向追踪厚度测量**（$\text{Thickness} = t_{\max} - t_{\text{hit}}$）；
   - 缺少 **DPV FP16 双像素向量化**（`direct_denoise.slang` 当前为 FP32 单像素）以及体积雾/毛发 MegaLights 散射（`HAIR_VOLUMETRIC_SCATTERING`）；
   - 缺少 **着色器特化常量**，当前编译 66 个独立 SPIR-V 目标。
3. **`Gi12` 屏幕探针与 `RadianceCache` 缺少三项高频细节与能量守恒机制（对照 `04` §4.2–§4.3）**：
   - 缺少 **32-bit 扇区可见性位掩码 Short-Range AO / Bent Normal / Short-Range GI**（当前 `Gtao` 仅为半分辨率传统地平线 AO，近景墙角/窗棂/脸部皱褶缺乏像素级短距溢色与精确弯曲法线）；
   - 缺少 Screen Probe 的 **结构化重要性采样（Structured Importance Sampling）**——在 LDS 中把 3 条低 PDF 光线名额回收、将 1 条最高 PDF 光线细分为 4 条子光线以消灭窄窗洞漏光闪烁；
   - `RadianceCache` 当前为 4 级 Clipmap（`RC_LEVELS = 4`）且尚缺球面视差重投影的精确立体角雅可比修正 $\text{Correction} = \frac{T^2}{R\,(d'\cdot d)}$，也未向体积雾和半透明输出 **2 阶球谐 `TranslucencyGIVolume`**。

#### 具体改进方案
- **目标文件**：`shaders/gtao_pass.slang`、`shaders/gi_schedule.slang`、`shaders/radiance_*.slang`、`shaders/light_visibility.slang`、`shaders/direct_denoise.slang`，新增 `shaders/translucency_gi_volume.slang` 与 Phase C 的 `shaders/lumen_pt_*.slang` + `crates/render-lighting/src/lumen_pt.rs`。
- **【P1】32-bit 位掩码短距 AO + Bent Normal + 短距 GI（对齐 `04` §4.2）**：
  - 升级 `gtao_pass.slang`：每切片维护 32-bit 扇区遮挡掩码 `OccludedMask`，步长按二次分布 $r_i = (i + \xi)^2 \cdot R_{\max} / N^2$ 展开；同步采样上一帧 `hdr_color` 按新置位比特占比累加短距色彩溢色：
    $$w_{\text{SRGI}} = \frac{\operatorname{countbits}\!\left(\text{StepMask} \ \& \ \sim\text{OccludedMaskForGI}\right)}{32}$$
- **【P1】ScreenProbe 结构化重要性采样 + 6 级 RadianceCache 球面视差修正 + `TranslucencyGIVolume`（对齐 `04` §4.2–§4.3）**：
  - 在 `gi_schedule.slang` 中以 `LightingPDF * BrdfPDF` 执行波前/LDS 重分配，将最低 PDF 3 条光线让渡给最高 PDF 方向 4 细分；
  - 将 `RC_LEVELS` 扩至 6 级，在探针重投影查表时乘以立体角雅可比 $\frac{T^2}{R\,(d'\cdot d)}$；新增 32×18×32 的 L2 SH `TranslucencyGIVolume` 供体积雾与半透明水/玻璃/粒子读取间接光。
- **【P1】MegaLights 4-Rooks 降采样、Z-Order 压缩、三级可见性级联与 SSS 反向厚度射线**：
  - 引入 4-Rooks `2×2` 可选降采样模式（4K 高帧率模式直降 75% 光照追踪射线数）、Z-Order 莫顿排序压缩与 HZB 前推 `RayDistance` 接续 HWRT；对 `subsurface > 0` 像素追加反向光迹计算穿透厚度 $\text{Thickness} = t_{\max} - t_{\text{hit}}$ 驱动皮肤/叶片透射。
- **【P2】UE 6.0 `LumenPT` 统一路径追踪模式（Phase C，对齐 `04` §2）**：
  - 复用 `render-lighting` 现已成熟的 `world_cache.slang` 作为 `LumenPTWorldCache` 终点，在具备 SER 硬件的设备上提供 `--gi lumen-pt` 1-spp 全路径追踪模式（射线锥终止准则 $r_{\text{cone}} > k \cdot w_{\text{cell}}$ + Bounded VNDF 采样 + $\sqrt{\text{Lum}}$ 俄罗斯轮盘）。

#### 优先级评级
- **`P1`（显著提质提效）**：短距位掩码 GI/AO、ScreenProbe 重要性细分、MegaLights 4-Rooks/SSS 反向射线与 `TranslucencyGIVolume` 性价比极高；`LumenPT` 作为 Phase C 前瞻跃迁。

---

### 5.5 `render-denoise`

#### 现状与已有优势
- **源码定位**：[crates/render-denoise/src/](../../crates/render-denoise/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`temporal.rs`、`lib.rs`）与 `shaders/{denoise_atrous, temporal, reflection_denoise}.slang`。
- **已达成里程碑**：零 Vulkan/`ash` 依赖；将主光阴影、漫反射 GI 与镜面反射拆分为三处精准穿插的分信号计算 Pass；严格支持 `DenoiseMode::Off` 透传与 `RR` 光线重建开启时自动跳过反射时域滤波以防二次模糊。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §3.3.4、§4.5）
1. **漫反射 À-trous 仅为单步固定步长（`stride = 2`）且无方差引导（源码核实 [denoise_atrous.slang:58-77](../../shaders/denoise_atrous.slang#L58-L77)）**：当前 `RelaxAtrousDenoiser` 只跑 1 趟 `stride = 2` 的 3×3 卷积，且权重 `pow(dot(N0, Nq), 16.0) * exp(-dot(Pq - P0, Pq - P0) * 1.5)` 完全不感知距离缩放、亮度方差 $\sigma_L$ 或历史累积长度 `history_len`——在刚去遮挡的高噪区域降噪半径严重不足（仅 ±2 px），而在收敛区域又盲目模糊细节。
2. **`Temporal::Shadow` 采用最近邻取整重投影且未利用半影命中距离**：[temporal.slang:40](../../shaders/temporal.slang#L40) 使用 `int2(round(plane.pixel))` 单点采样，相机斜向慢移时会产生轻微阴影锯齿爬行；且 5-tap 十字钳制未按阴影遮挡距离（HitT）自适应调整历史权重。
3. **`Temporal::Reflection` 缺少虚拟命中视差重投影与 DPV FP16 优化**：对于低粗糙度光滑表面（水洼、抛光石材、金属盔甲），仅按表面运动矢量重投影会在相机旋转时出现严重反射拖影，需结合反射命中距离 $t_{\text{hit}}$ 构造虚拟点重投影运动矢量。

#### 具体改进方案
- **目标文件**：`shaders/denoise_atrous.slang`、`shaders/temporal.slang`、`shaders/reflection_denoise.slang`、`crates/render-denoise/src/lib.rs`。
- **多尺度方差引导 ReLAX / SVGF À-trous（3 趟 `stride = 1, 2, 4`）**：
  - 将漫反射 GI 历史一阶/二阶亮度矩 $(M_1, M_2)$ 传入 `denoise_atrous.slang`，计算方差 $\sigma = \sqrt{\max(M_2 - M_1^2, 0)}$，当历史帧数已稳定且 $\sigma / \max(M_1, \epsilon) < 0.25$ 时自动跳过第 3 趟（类似 MegaLights 残差早退交由 TSR 吸收）；
  - 采用平面距离 + 亮度方差双边边缘保持核：
    $$w_{pq} = h_k \cdot \max(\mathbf{n}_p\cdot\mathbf{n}_q, 0)^{\alpha_n} \cdot \exp\!\left(-\frac{|\mathbf{n}_p\cdot(\mathbf{x}_q - \mathbf{x}_p)|^2}{\sigma_z^2\,z^2} - \frac{|L_p - L_q|}{\sigma_L \sqrt{\operatorname{Var}(p)} + \epsilon}\right)$$
- **反射虚拟点视差重投影**：对光滑反射（roughness $< 0.25$）利用命中距离 $t_{\text{hit}}$ 计算虚拟反射点 $\mathbf{x}_{\text{virt}} = \mathbf{x}_{\text{cam}} + \hat{\mathbf{v}}\,(d_{\text{surf}} + t_{\text{hit}})$ 在上一帧的屏幕投影，并与表面重投影做双候选置信度选取，彻底消除光滑表面反射拖影。

#### 优先级评级
- **`P1`（显著提质提效）**：显著改善低样本 GI 去遮挡斑块与光滑铠甲/水面的动态反射拖影。

---

### 5.6 `render-effects`

#### 现状与已有优势
- **源码定位**：[crates/render-effects/src/](../../crates/render-effects/src/)（`build.rs`、`pipelines.rs`、`schedule.rs`、`lib.rs`、`reflections.rs`、`transmission.rs`、`particles.rs`）与 14 个 Slang 计算着色器。
- **已达成里程碑**：零 Vulkan/`ash` 依赖；160×90×64 Froxel 体积雾（支持硬件光追/VSM 太阳丁达尔光与 LightGrid 局部光源散射）；混合光追/屏幕空间反射（含可选时空路径重采样 `SpecularPathA/B`）；按需启用透射折射与 GPU 粒子系统。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §5.2–§5.4）
1. **云层仍为 2D 平面噪声贴图而非 3D 物理 `VolumetricCloud`（对照 `04` §5.2）**：源码核实 [cloud_field.slang:20-37](../../shaders/cloud_field.slang#L20-L37)，当前云层仅是在 2D 纹理上生成 4 通道噪声片并叠加在天空合成中，缺少 3D 行星曲率球壳步进、3D Worley/Perlin 侵蚀、双 Henyey-Greenstein 相函数（银边前向散射 + 后向柔光）、多散射级数近似、云层向地面/体积雾投射的动态云影图（Cloud Shadow Map）以及 1/4 分辨率时域棋盘格重投影。
2. **体积雾缺少亚体素 Halton 抖动、时域重投影与 `TranslucencyGIVolume` 间接散射（对照 `04` §5.2）**：实读 [volumetric_fog.slang:84-94](../../shaders/volumetric_fog.slang#L84-L94) 可见，每个 Froxel 采样固定取中心 `0.5 * (z0 + z1)` 且无跨帧时域累积缓冲，在强逆光穿林丁达尔光束下容易出现切片条带闪烁；同时只做主光阴影，未接入局部光遮挡与间接 GI 多散射。
3. **缺少物理单层水体管线（`SingleLayerWater`，对照 `04` §5.4）**：当前水体仅在 `material_resolve.slang` 叠加简单正弦波偏移并复用通用 `transmission.slang`，缺少 UE 5.10 的单趟水下深度 Beer-Lambert 物理吸收/散射、水底焦散、基于水深的折射扰动与独立水面反射/雾气合成。
4. **完全缺失发丝级毛发渲染管线（`HairStrands`，对照 `04` §5.3）**：目前角色毛发与马鬃/皮草只能用三角面片或透明卡片，缺少 1D 曲线/微胶囊可见性光栅、发丝深层阴影体素（Deep Opacity / DOM）与 **Marschner（$R / TT / TRT$）+ Dual Scattering** 物理毛发着色。
5. **GPU 粒子系统偏原型化**：[particles.slang](../../shaders/particles.slang) 为硬编码解析式萤火虫/飘雪 5×5 原子 Splat，缺少通用的状态缓冲仿真（位置/速度/寿命/风场力/深度图碰撞/烟雾软粒子与光照采样）。

#### 具体改进方案
- **目标文件**：`shaders/volumetric_fog.slang`、`shaders/cloud_field.slang`、`shaders/transmission.slang`、`shaders/particles.slang`，新增 `shaders/volumetric_cloud.slang`、`shaders/single_layer_water.slang`、`crates/render-effects/src/water.rs` 与 Phase C 的 `shaders/hair_strands.slang` + `crates/render-effects/src/hair.rs`。
- **【P0】体积雾时域重投影 + 3D `VolumetricCloud`（对齐 `04` §5.2）**：
  - 为 `volumetric_fog.slang` 加入 3D Halton 亚体素抖动 + 历史 `vol_fog_history` 3D 重投影（`alpha = 0.05..0.15` + 越界回退）并接入 `TranslucencyGIVolume` 间接散射；
  - 用 `volumetric_cloud.slang`（1/4 分辨率棋盘格时域追踪 + 256×256 云影图）取代 2D `cloud_field`，采用双瓣 HG 相函数与 $N=4$ 阶多散射级数：
    $$\Phi_{\text{dual}}(\theta) = (1 - w)\,\Phi_{\text{HG}}(\theta, g_1) + w\,\Phi_{\text{HG}}(\theta, g_2), \qquad L_{\text{ms}} = \sum_{n=0}^{3} a^n \exp\!\left(-b^n \tau\right) \Phi_{\text{dual}}(\theta; c^n g)$$
- **【P0】物理 `SingleLayerWater` 通道（对齐 `04` §5.4）**：
  - 独立于不透明 G-Buffer 渲染水体表面，读取不透明深度与预雾场景色 `SceneColorBeforeWater`，按水体穿越厚度 $d_w = z_{\text{bed}} - z_{\text{surf}}$ 计算物理吸收与散射：
    $$T_w = \exp\!\left(-(\boldsymbol{\sigma}_a + \boldsymbol{\sigma}_s)\,d_w\right), \qquad L_{\text{water}} = L_{\text{bed}} T_w + \frac{\boldsymbol{\sigma}_s}{\boldsymbol{\sigma}_a + \boldsymbol{\sigma}_s}(1 - T_w)\,L_{\text{in}} + F(\theta_v)\,L_{\text{refl}}$$
- **【P2】`HairStrands` 曲线毛发管线（Phase C，对齐 `04` §5.3）**：以 Mesh Shader 展开 B-Spline 发丝缎带写入专用 `HairVisBuffer`，结合 `Marschner`（$R/TT/TRT$ 纵横散射项）与深层体素透射率，支撑英雄长发与坐骑鬃毛。

#### 优先级评级
- **`P0`（核心短板）**：3D 体积云+云影、时域抗锯齿体积雾与物理单层水体直接决定开放自然大场景的视觉氛围天花板；`HairStrands` 与通用粒子系统按 Phase B/C 分步落地。

---

### 5.7 `render-post`

#### 现状与已有优势
- **源码定位**：[crates/render-post/src/](../../crates/render-post/src/)（`build.rs`、`pipelines.rs`、`reconstruct.rs`、`lib.rs`）与 8 个 Slang 计算着色器（`post_taa_aces.slang`、`camera_response.slang`、`auto_exposure.slang`、`bloom_pass.slang`、`reconstruction_guides.slang`）。
- **已达成里程碑**：零 Vulkan/`ash`/`render-ngx` 依赖；原生 TAA 已采用 UE5 感知 GCS 空间（$c / (c + 0.17)$）、5-tap Catmull-Rom 历史采样、天空解析相机旋转运动矢量以及精巧的静帧亚像素细线延迟钳制（`deferDisplayClamp`）；64-bin $\log_2$ 直方图自动曝光（带 10%/5% 离群裁剪）；6 级 13-tap Karis-Jimenez + Dual-Kawase 泛光金字塔；完整的外部重建（DLAA/DLSS/RR）引导图提取与同帧热回退。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `04` §6.1–§6.4）
1. **原生 TAA 尚不能承担跨厂商超分辨率与去遮挡历史复活（对标 `04` §6.1 `TSR`）**：实读 [post_taa_aces.slang](../../shaders/post_taa_aces.slang) 可见，`cs_taa` 仅工作在原生 1:1 分辨率，在非 NVIDIA 显卡上缺乏内置的 50%–75% 渲染分辨率高质量时域超分（`TSR`），且缺少速度膨胀（`DilateVelocity` + Reprojection Field 雅可比）、**历史复活（`History Resurrection`）**、周期性摩尔纹检测（SMCS 空间 `ComputeMoireError`）、`DetectThinGeometry` + 去遮挡单帧空域抗锯齿（`TSRSpatialAntiAliasing`）以及 TSR 四次多项式输入重构核。
2. **自动曝光缺少混合线性/指数适应与 32 层双边网格局部曝光（对照 `04` §6.2）**：实读 [camera_response.slang:18-22](../../shaders/camera_response.slang#L18-L22) 与 [auto_exposure.slang](../../shaders/auto_exposure.slang)，当前仅为纯指数适应且无局部曝光（Local Exposure），在室内望向雪山/强阳光或暗巷望向霓虹招牌的极端光比下，无法保留局部微对比度同时压制高光过曝与暗部死黑。
3. **色调映射停留在 ACES 1.x 拟合且硬编码 sRGB 输出（对照 `04` §6.4 `ACES 2.0`）**：源码核实 [post_taa_aces.slang:233-235](../../shaders/post_taa_aces.slang#L233-L235)，当前直接逐像素执行 `linearToSrgb(acesFilmic(...))`：
   - 缺失 **32³ 3D Color Grading + Tonemap LUT**（无法支撑零额外每像素开销的影视调色与复杂感知模型）；
   - 缺失 **ACES 2.0（Hellwig2022 CAM16 $JMh$ + Michaelis-Menten）**，导致高饱和霓虹蓝、火把橙与魔法光效发生经典 ACES 1.x 偏紫/偏黄失真；
   - 尽管 `VulkanSwapchain` 已支持 `SwapchainConfig::hdr10()` / `ExtendedSrgbLinear`，但 `cs_tonemap` 尚未根据表面色域输出 **HDR10 ST2084（PQ）** 或 **scRGB**。

#### 具体改进方案
- **目标文件**：`shaders/post_taa_aces.slang`、`shaders/auto_exposure.slang`、`shaders/camera_response.slang`、`crates/render-post/src/lib.rs`，新增 `shaders/tsr_*.slang`、`shaders/local_exposure_bilateral.slang`、`shaders/combine_lut_aces2.slang`。
- **【P1】原生轻量 TSR 演进（对齐 `04` §6.1，服务全厂商超分）**：
  - 拆出 4 个核心 Pass：`DilateVelocity`（3×3 最近深度速度膨胀）→ `RejectAndResurrect`（历史拒绝 + 复活快照比对 + 3×3 细几何检测）→ `UpdateHistory`（输入分辨率 $\rightarrow$ 显示分辨率 Stubbe 5-tap Catmull-Rom + 四次多项式输入核 $W(x) = \operatorname{sat}(0.9 x^4 - 1.9 x^2 + 1 + w_{\min})$ + 自动纹理负 Mip 偏置 $\text{MipBias} = \log_2(f_{\text{res}})$）→ `SpatialAA`（去遮挡像素边缘保形抗锯齿）。
- **【P1】32 层双边网格局部曝光 + 混合线性/指数适应（对齐 `04` §6.2）**：
  - 将 `adaptTo` 升级为：当 $|\Delta\text{EV}| > d_0$ 时恒速线性步进，进入阈值内切入指数平滑收敛 $\log_2 E_t = \log_2 E_{t-1} + \Delta\text{EV}(1 - 2^{-\Delta t \cdot v})$；
  - 新增 32 层 `(X, Y, LogLum)` 双边网格构建与可分离模糊 Pass，分解 `BaseLogLum` 与 `DetailLogLum = LogLum - BaseLogLum`，仅对基频高光/阴影施加压缩以保留高频纹理反差。
- **【P1】32³ 3D LUT + ACES 2.0 + 真 HDR10/scRGB 输出（对齐 `04` §6.4）**：
  - 每帧（或参数变更时）由 `combine_lut_aces2.slang` 在 $32^3$ 3D LUT 上烘焙完整调色与 **ACES 2.0**：Hellwig2022 CAM16 $JMh$ 正向非线性压缩 + Michaelis-Menten 感知色调曲线 + 360 槽位色相边界色度压缩：
    $$c' = \frac{400\,\operatorname{sign}(c)\,(F_L |c|/100)^{0.42}}{27.13 + (F_L |c|/100)^{0.42}}, \qquad f(x) = m_2\!\left(\frac{\max(0, x)}{x + s_2}\right)^{g}, \qquad Y_{\text{out}} = n_r\frac{f^2}{f + t_1}$$
  - `cs_tonemap` 仅执行一次 3D LUT 硬件三线性查表，并按 `SwapchainColorSpace` 输出 sRGB、HDR10 ST2084（BT.2020 + PQ EOTF）或 scRGB。

#### 优先级评级
- **`P1`（显著提质提效）**：ACES 2.0 3D LUT、局部曝光与原生 TSR 是低工程风险、肉眼观感提升最直观的三件套。

---

### 5.8 `render-ngx`

#### 现状与已有优势
- **源码定位**：[crates/render-ngx/src/](../../crates/render-ngx/src/)（`lib.rs`、`native.rs`、`bridge.cpp`、`build.rs`、`setup.ps1`）。
- **已达成里程碑**：默认零 SDK/`ash` 依赖，架构解耦典范；经极窄 `vulkan_interop` 与 `ExtensionRequest`/`ReconstructionProvider` 接入 DLAA / DLSS / DLSS-RR（Preset E），具备 RAII `wait_idle` 安全销毁与运行期异常同帧原生计算热回退。

#### 对标 UE 5.10 / 6.0 的具体差距
1. **仅限 Windows MSVC 与 NVIDIA 单一厂商**：[build.rs](../../crates/render-ngx/build.rs) 锁定 `x86_64-pc-windows-msvc`，尚未打通 Linux Vulkan NGX；同时工作区缺少同级插件（如 `render-fsr` 封装 AMD FSR 3.1 / `render-xess` 封装 Intel XeSS）实现全厂商硬件超分覆盖。
2. **缺少动态分辨率缩放（DRS）闭环**：目前输入渲染分辨率在初始化期固定，未能根据 `GpuFrame` 实测帧耗在上下界（如 55%–100%）内平滑动态调整渲染比例以死锁 60 FPS。

#### 具体改进方案
- **目标文件**：`crates/render-ngx/build.rs`、`crates/render-ngx/src/native.rs`，并在 `engine-render-core::reconstruction` 补充 `DynamicScalePolicy`；后续按同级零耦合模式增设 `crates/render-fsr`（可选）。
- **支持动态输入分辨率（DRS）**：在 `ReconstructionFrame` 传入当帧有效输入裁剪区 `input_rect`，`nre_ngx_record` 透传 `RenderSubrectDimensions`，使 `EngineRuntime` 按滑动窗口 GPU 耗时自动微调分辨率并同步更新 `gradient_scale()` 与负 Mip 偏置。

#### 优先级评级
- **`P2`（前瞻演进）**：现有 `render-ngx` 工程质量极高，结合 Phase B 的原生 TSR 已能覆盖大多数非 NV 场景，DRS 与 Linux/FSR 扩展可置于 Phase C。

---

## 6. 第六层：运行时、UI、场景与宿主应用层（4 个 Crate）

### 6.1 `engine-runtime`

#### 现状与已有优势
- **源码定位**：[crates/engine-runtime/src/](../../crates/engine-runtime/src/)（`runtime.rs`、`runtime/{graph,frame,physics,movement,animation,inspection}.rs`、`physical.rs`、`simulation/*`、`render_systems.rs`、`render_thread.rs`、`scene.rs`、`camera.rs`）。
- **已达成里程碑**：
  1. 27 节点确定性 `WorldSystemGraph` + `WaveCost` 自适应并行波次 + UE6 `TickGroup` UAF 事件挂载；
  2. 统一 60 Hz 四路显示插值（`RotationMotor` / `Mover` / `UAF` / `Rapier`）、`SingleStep` 防重放守卫、`PhysicalPose` `prev_submitted_root` 异步根一致性对齐、以及 `PosePublication` 休眠调色板零拷贝复用（实测 38.5/48 角色免重传）；
  3. 唯一默认渲染装配点 `default_render_systems()`、跨平台线程安全 `PreparedSurface` 与自动化工作区边界守门单测 [module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs)。

#### 对标 UE 5.10 / 6.0 的具体差距（对照 `01` §4.3–§4.4、`02` §3.6）
1. **缺少 `MassCrowd` 预测避让（CPA）、`ZoneGraph` 车道网络与 `SmartObjects` 交互槽（对照 `01` §4.3–§4.4）**：实读 [simulation/agents.rs](../../crates/engine-runtime/src/simulation/agents.rs) 可见，`AgentSets` 已具备优雅的稀疏睡眠唤醒网格与 4 Hz 后台 AI 调度，但人群移动仍依赖场景自定义的简单路点巡游（无相互避让，百人高密城镇中角色会直接互相穿模，且缺乏自然转弯车道与环境交互行为如靠墙交谈、搬货、避让主角/马匹）。
2. **缺少开发期实时热重载闭环（Shader / 材质 / 动画图 / 场景参数）**：目前修改 Slang 着色器或 UAF JSON 必须重启进程，限制了复杂美术场景与光照调优的迭代速度。
3. **缺少音频/事件总线挂钩与布料物理提交接线**：尚未把 `UafModule` 脚步/武器动画事件与 `PhysicsFeedback` 碰撞冲量接入统一事件流，也尚未在 `PhysicalPose` 旁增加 `ClothSimulation` 绑定。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-runtime/src/crowd/`（`avoidance.rs`、`zone_graph.rs`、`smart_objects.rs`）与 `crates/engine-runtime/src/hot_reload.rs`，扩展 `crates/engine-runtime/src/simulation/agents.rs` 与 `runtime/graph.rs`。
- **【P0】`MassCrowd` 预测避让 + `ZoneGraph` + `SmartObjects`（对齐 `01` §4.3–§4.4）**：
  - 在 `NpcMover` 之前新增并行 `CrowdSteering` 波次：利用空间哈希检索邻近角色，计算**最近接近时间（CPA）预测避让力 + 平方分离力 + 幽灵站立避让力**：
    $$t_{\text{CPA}} = \operatorname{clamp}\!\left(-\frac{\Delta\mathbf{p}\cdot\Delta\mathbf{v}}{\max(\|\Delta\mathbf{v}\|^2, \epsilon)},\; 0,\; T_{\text{horizon}}\right), \qquad \mathbf{d}_{\text{CPA}} = \Delta\mathbf{p} + t_{\text{CPA}}\,\Delta\mathbf{v}$$

    $$\mathbf{F}_{\text{avoid}} = w_{\text{avoid}}\,\left(1 - \frac{t_{\text{CPA}}}{T_{\text{horizon}}}\right) \max\!\left(0,\, r_i + r_j + m - \|\mathbf{d}_{\text{CPA}}\|\right) \frac{\mathbf{d}_{\text{CPA}}}{\max(\|\mathbf{d}_{\text{CPA}}\|, \epsilon)}$$
  - 引入 `ZoneGraph`（三次贝塞尔/圆弧道路车道与交叉口槽位）与 `SmartObjectRegistry`（带占用原子锁的环境交互槽，如集市摊位、铁匠铺、酒馆座椅），结合 `engine-world` 的 `LodBucketScheduler` 支撑 300–1,000+ 有机城镇居民生态。
- **【P1】开发期热重载子系统**：监听 `shaders/` 与 `assets/` 文件变更，后台异步调用 `slangc` 重编单个 SPIR-V，通过无锁队列通知 `RenderThread` 重建对应 `PipelineRegistry` 句柄并通过 `DeferredDeletionQueue` 安全退役旧管线。

#### 优先级评级
- **`P0`（核心短板）**：没有 CPA 预测避让 + `ZoneGraph` + `SmartObjects`，高密度城镇 NPC 只能“走直线穿模”，无法呈现《巫师 4》Valdrest 集市级别的鲜活人群。

---

### 6.2 `engine-ui`

#### 现状与已有优势
- **源码定位**：[crates/engine-ui/src/](../../crates/engine-ui/src/)（`lib.rs`、`viewport.rs`、`studio.rs`、`studio/{partition,gpu}.rs`）。
- **已达成里程碑**：基于 `gpui 0.2.2` 的非阻塞调试界面；CI 强制仅依赖 `engine-telemetry(bridge)`；跨平台 `ViewportSurface` 接口与 Windows `WS_POPUP` 无焦点抢占平滑视口宿主；开放 `PanelId` / `StudioPanel` 扩展机制与虚拟化 GPU Pass 列表。

#### 对标 UE 5.10 / 6.0 的具体差距
1. **调试界面偏只读观测，缺少交互式场景/光照/材质调参面板与视口 Gizmo**：目前仅支持阴影/降噪/TAA/昼夜四个布尔开关与分区/实体只读检查，无法在视口中实时拖动时间滑块、调整雾密度/云覆盖/曝光 EV/ACES 2.0 调色、点选实体编辑 Transform 或切换调试视图（VisBuffer / Overdraw / WorldCache / VSM / MotionVectors / Roughness）。
2. **非 Windows 平台尚为 `HeadlessViewport` 回退**：Linux（Wayland/X11）与 macOS（AppKit Metal Layer）尚未实现原生子视图嵌入。
3. **缺少实时帧时间曲线与卡顿诊断视图**：不直观呈现 120 帧 GT/RT/GPU 帧耗波形与 RDG 瞬态堆内存条形图。

#### 具体改进方案
- **目标文件**：新增 `crates/engine-ui/src/studio/environment.rs`（光照/大气/曝光/调试视图面板）、`crates/engine-ui/src/studio/timeline.rs`（120 帧波形图），扩展 `crates/engine-ui/src/viewport.rs`。
- **基于现有开放 `UiCommand` + `StudioPanel` 零耦合扩展**：新增 `SetDebugView(DebugViewMode)`、`SetAtmosphereParams`、`SetExposureOverride`、`ReloadShaders` 等命令结构体并接入 `Controls` / `Environment` 面板，全程不破坏 `engine-ui` 仅依赖 `engine-telemetry` 的铁律。

#### 优先级评级与落地状态
- **`P1`（已落地）**：已新增 [studio/environment.rs](../../crates/engine-ui/src/studio/environment.rs)（时间/曝光 EV/雾密度/云覆盖/风力/8 档 `DebugViewMode`/`Reload Shaders`）、[studio/timeline.rs](../../crates/engine-ui/src/studio/timeline.rs)（120 帧波形图、`> 2x avg` 卡顿告警、RDG 瞬态显存条与 Sync2 屏障折叠比）与 `ViewportPlatform` 跨平台宿主诊断标签，并通过开放 `UiCommand` + `TelemetrySections` 端到端接入 `engine-runtime`，保持 `engine-ui` 唯一工作区依赖为 `engine-telemetry`。

---

### 6.3 `scene-afterlight`

#### 现状与已有优势
- **源码定位**：[scenes/afterlight/](../../scenes/afterlight/)（`scene.json`、`src/{lib,library,dispatch,dispatch/review,sky}.rs`）。
- **已达成里程碑**：极其扎实的大规模城市压测标杆——84 唯一模型、4.75M 唯一源三角、175,481 实例（14.43 亿源三角）、13,992 局部灯、2,390 分区单元、3 级 HLOD、往返列车、48 名多部件 Pico NPC 与机器可复核的 `Performer` 回归审查模式，且完全零渲染核心依赖。

#### 对标 UE 5.10 / 6.0 标杆场景的具体差距
1. **覆盖维度的天然边界**：Afterlight 是赛博/港湾夜景城市压测场，主要验证海量硬表面建筑、上万局部霓虹/灯笼与 48 人基础巡路；尚未覆盖**大规模自然生态植被（百万 3D 针叶树/灌木 `NaniteAssembly` + HiGen PCG）**、**细分置换雪山/泥路/岩石**、**3D 体积云 + 物理单层水体**、**高密 300+ 人群避让交互**以及**英雄角色布料/毛发/骑乘动作**。
2. **人群规模与交互深度待拉升**：现有 `--npcs 48` 远未触及 `engine-world` / `engine-uaf` / `engine-runtime` 的人群吞吐上限。

#### 具体改进方案
- **目标文件**：`scenes/afterlight/src/dispatch.rs`（接入新 `CrowdSteering` 与 `ZoneGraph`，支持 `--npcs 300` 城镇高峰压测）；同时保持 `scene-afterlight` 稳定作为城市/上万局部光回归基线，在**独立新场景包**（详见 [06 巫师4可行性与场景蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)）中全面验证自然生态、置换地表、体积云水体与英雄布料/人群生态。

#### 优先级评级
- **`P2`（前瞻演进）**：保持 `scene-afterlight` 作为黄金城市回归基准并小幅接入 `CrowdSteering` 即可，重型自然/RPG 特性交由新场景包验证。

---

### 6.4 `citadel-studio`

#### 现状与已有优势
- **源码定位**：[apps/citadel-studio/src/](../../apps/citadel-studio/src/)（`main.rs`、`cli.rs`、`packages.rs`、`interactive.rs`、`bake.rs`、`benchmark.rs`、`capture/*`、`graphs.rs`、`video.rs`、`gpu_report.rs`、`memory_report.rs`、`stream_report.rs`）。
- **已达成里程碑**：全工作区唯一组合根，10 种工程 CLI 模式覆盖基准、抓帧、三帧闪烁审计、原生 H.264 MP4 录像、单帧全链路交互式 `systems.html` 系统图导出、RHI 资源生命周期校验以及 57 项 Vulkan 集成回归测试，工程自动化素养在自研引擎中极其突出。

#### 对标 UE 5.10 / 6.0 的具体差距
1. **缺少自动化感知图像回归比对（FLIP / SSIM 门禁）**：目前 `--shots` 与 `--flicker-audit` 产出 PNG 与 CSV，但尚未内置与基线金图的自动化感知误差（NVIDIA FLIP / SSIM）回归判定，改动着色器或降噪器后仍依赖肉眼对照。
2. **缺少 `--watch-shaders` 实时迭代模式与多路径基准对照矩阵**：在补齐 KHR 标准光追与原生 TSR 后，需要一键批量跑完 `KHR-RT vs NV-CLAS vs VSM` 与 `TSR vs DLSS-RR` 的性能/显存对比表。

#### 具体改进方案
- **目标文件**：`apps/citadel-studio/src/capture/audit.rs`、`apps/citadel-studio/src/cli.rs`、`apps/citadel-studio/src/interactive.rs`。
- **新增 `--compare-baseline <dir>` 感知回归模式**：在纯 Rust 中计算逐通道 sRGB/Lab 均方误差与局部 SSIM，超过阈值时自动生成差异热图并以非零码退出，直接接入回归测试流水线。
- **在 `interactive.rs` 接入热重载监听器**：开启 `--watch-shaders` 时后台热更着色器并在标题栏/Toast 提示重编耗时与成功状态。

#### 优先级评级
- **`P2`（前瞻演进）**：现有诊断工具链已高度成熟，感知回归比对与热重载监听将随 Phase B/C 迭代自然补齐。

---

## 7. 分阶段实施路线图与跨模块依赖图

综合全 25 个 Crate 的优先级与上下游依赖关系，建议按 **Phase A → Phase B → Phase C** 三个工程里程碑推进，每一阶段均有清晰可量化的验收门禁：

### Phase A · 基础通用性、微几何置换、自然 PCG 与大规模人群突破（全部 `P0` 核心短板清零）

- **核心目标**：打通全厂商硬件光追（AMD/Intel/NV 通用）、解锁 GPU 自适应细分置换、升级自然生态 HiGen PCG + `FastGeo` 零实体流送、补齐 `MassCrowd` 300–1,000+ 人群生态与基础 XPBD 布料物理。
- **关键交付物**：
  1. `engine-rhi` + `engine-rhi-vulkan` + `engine-render-core`：拆分标准 `KhrRayTracingDevice` 与可选 `MegaDevice`（解除 NV CLAS 强绑定），补齐 `KhrBlasPool` + `FarFieldTLAS` 与 `SceneCulling` 8×8×8 空间哈希多视图粗剔除；
  2. `engine-assets` + `render-geometry`：`.ndag` v13 位移法线锥与 16 骨节点边界 + `TessellationTable` / `cluster_split`（Nießner-Loop 位移锥）/ `cluster_dice_rast` 微三角形置换光栅；
  3. `engine-procgen` + `engine-world`：空间网格 $O(1)$ 跨层竞争 + 多尺度 `HiGenGrid` + `.wcell` v3 `FastGeoChunk` 直通 `StaticScene` + `LodBucketScheduler`（250 桶变帧率）+ HLOD 5 帧驻留确认门控；
  4. `engine-physics` + `engine-runtime`：XPBD `ClothSolver`（距离/二面角弯曲/气动/胶囊碰撞）+ `PhysicsControlDrive`（$\omega_n, \zeta$）+ `MassCrowd` CPA 预测避让 + `ZoneGraph` 贝塞尔车道 + `SmartObjects`。
- **量化验收门禁**：AMD / 非 CLAS GPU 完整运行硬件光追主光阴影 + GI12 + 反射；100k+ 3D 植被与置换地表在 1440p 下 `render-geometry` ≤ 3.5 ms；300 NPC 城镇高峰无穿模、GT 帧耗 ≤ 5.0 ms。

### Phase B · 次世代自然大气水体、材质/光照精细化与 TSR + ACES 2.0 后处理跃迁（高 ROI `P1` 全面落地）

- **核心目标**：将画面质感全面推向 UE 5.10 / 6.0 旗舰标准，同时借助 RDG 异步计算卸载与着色器特化常量回收 1.5–3.0 ms GPU 预算。
- **关键交付物**：
  1. `render-effects`：真 3D 双 HG 多散射 `VolumetricCloud`（含云影图）、Halton 时域抗锯齿 `VolumetricFog` + `SingleLayerWater` 物理水体通道；
  2. `render-post`：原生轻量 `TSR`（50%–75% 渲染比例超分 + 速度膨胀 + 历史复活 + 细几何检测）、32 层双边网格局部曝光、32³ 3D LUT **ACES 2.0** 与真 HDR10 ST2084 / scRGB 输出；
  3. `render-material` + `render-lighting` + `render-denoise`：16-bit 材质槽 + 多散射能量守恒 + Fuzz/Burley SSS + 8×8 Tile 分类；32-bit 位掩码 `ShortRangeAO/GI` + ScreenProbe 重要性细分 + 6 级 `RadianceCache` 球面视差修正 + `TranslucencyGIVolume` + MegaLights 4-Rooks/三级级联/SSS 反向射线；多趟方差引导 À-trous 与反射虚拟点视差重投影；
  4. `render-shadow` + `engine-render-core` + `engine-rhi-vulkan` + `engine-shader-build`：大容量 VSM 静态真缓存 + 局部光 VSM + Wave-Uniform 单页 PCSS；RDG 自动 Fork/Join 围栏与多 Pass `AsyncCompute` 卸载 + RVT 地形实时烘焙；Sync2 全局 `VkMemoryBarrier2` 折叠；着色器内容哈希缓存与 SPIR-V 特化常量；
  5. `engine-core` + `engine-jobs` + `engine-mover` + `engine-uaf` + `engine-ui`：统一 `WorldTilePos`、`TaskPipe`、双墙折缝 + 残余时间片、五次多项式惯性化 + 指数 `DeadBlending` + 资产化 `RigStack`（支持四足坐骑）以及交互式 Look-Dev 调试面板与热重载。
- **量化验收门禁**：1440p TSR 67% 内部分辨率画质逼近原生 1440p 且 GPU 总帧耗 ≤ 14.5 ms（稳定 ≥ 60 FPS）；高反差室内外光比与霓虹夜景无 ACES 1.x 色相偏移；`--flicker-audit` 时域反转像素率 < 0.15%。

### Phase C · UE 6.0 `LumenPT`、发丝毛发、肌肉软体与现代 RHI 终极演进（`P2` 次世代前沿）

- **核心目标**：全面对标 UE 6.0 旗舰路线，面向 RTX 50 / RDNA 4+ 与下一代主机硬件解锁全路径追踪与电影级角色细节。
- **关键交付物**：
  1. `engine-rhi` + `engine-rhi-vulkan` + `render-lighting`：`VK_KHR_ray_tracing_pipeline` + 跨厂商 SER（`VK_EXT/NV_ray_tracing_invocation_reorder`）+ **`LumenPT` 1-spp 统一路径追踪**（直接复用并增强 `world_cache`）；
  2. `render-effects` + `engine-assets` + `engine-uaf` + `engine-physics`：**`HairStrands`** 曲线光栅 + Marschner 双散射毛发、**`MLDeformer`** GPU 神经肌肉/布料形变推理、`ChaosFlesh` 四面体软体与 `ChaosMover` 物理线程内联回滚；
  3. `engine-rhi-vulkan` + `render-ngx` + `citadel-studio` + `engine-telemetry`：`VK_EXT_descriptor_buffer`（256 B Push Data）+ `VK_EXT_shader_object` + 独立 Interrupt Thread；DRS 动态分辨率闭环 + 可选 `render-fsr`；FLIP/SSIM 自动化视觉回归 CI 与实时火焰图遥测。

### 跨模块依赖演进路线图

```mermaid
flowchart LR
  subgraph PA["Phase A · 通用底座、置换微几何、自然 PCG 与大规模模拟"]
    A1["engine-rhi / engine-rhi-vulkan\n标准 KHR 光追解耦 NV CLAS"]
    A2["engine-render-core\nKhrBlasPool + FarFieldTLAS\nSceneCulling 8x8x8 空间哈希"]
    A3["engine-assets + render-geometry\n.ndag v13 位移锥 + GPU 细分置换"]
    A4["engine-procgen + engine-world\nHiGen PCG + FastGeoChunk\nMassLOD 250 桶 + HLOD 门控"]
    A5["engine-physics + engine-runtime\nXPBD ClothSolver + PhysicsControl\nMassCrowd CPA + ZoneGraph"]
  end

  subgraph PB["Phase B · 大气水体、物理材质、光照精修与 TSR / ACES 2.0"]
    B1["engine-shader-build + engine-rhi-vulkan\n内容哈希缓存 + SPIR-V 特化常量\nSync2 全局内存屏障折叠"]
    B2["engine-render-core + render-shadow\nRDG 自动 Fork/Join AsyncCompute\nRVT 烘焙 + 大容量静态缓存 VSM"]
    B3["render-material + render-lighting + render-denoise\n16b 材质槽 + 多散射/SSS/Fuzz + Tile 分类\n32b ShortRangeGI + MegaLights 级联 + 多趟 À-trous"]
    B4["render-effects + render-post\n3D VolumetricCloud + 时域体积雾 + SingleLayerWater\n原生 TSR + 双边局部曝光 + ACES 2.0 3D LUT"]
    B5["engine-core/jobs/mover/uaf/ui\nWorldTilePos + TaskPipe + 五次惯性化\nRigStack 四足 + Look-Dev 面板与热重载"]
  end

  subgraph PC["Phase C · UE6 LumenPT、发丝毛发、神经形变与前沿 RHI"]
    C1["engine-rhi / engine-rhi-vulkan\nRT Pipeline + 跨厂商 SER\nDescriptorBuffer + ShaderObject"]
    C2["render-lighting\nUE 6.0 LumenPT 1-spp 统一路径追踪"]
    C3["render-effects + engine-uaf + engine-physics\nHairStrands Marschner + MLDeformer\nChaosFlesh + ChaosMover PT 内联"]
    C4["render-ngx + citadel-studio + telemetry\nDRS 动态分辨率 + FSR 插件\nFLIP/SSIM 视觉回归 CI"]
  end

  A1 --> A2
  A2 --> B2
  A2 --> B3
  A3 --> B3
  A3 --> B4
  A4 --> A5
  A4 --> B2
  A5 --> B5
  B1 --> B2
  B1 --> B3
  B2 --> B3
  B3 --> B4
  B1 --> C1
  B3 --> C2
  C1 --> C2
  B4 --> C3
  B5 --> C3
  B4 --> C4
```

---

[总览](README.md) · [01 核心并发与世界流送](01-core-world-streaming-crowd.md) · [02 物理、移动与 UAF](02-physics-mover-uaf.md) · [03 几何、材质、阴影与 RHI](03-geometry-material-shadow-rhi.md) · [04 UE6 光照、LumenPT 与后处理](04-lighting-lumen-lumenpt-megalights-post.md) · [06 巫师4可行性与场景蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)
