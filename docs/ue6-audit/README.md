# Unreal Engine 5.10 / 6.0 源码深度文档中心

> 面向引擎架构师、图形程序员、物理/动画仿真工程师与技术美术的 UE 5.10 / 6.0 系统级源码参考手册。全部文档均基于本机只读源码仓库（`[UE5.10]` `5.10.0` + `[UE6]` `6.0.0`）逐文件、逐结构体、逐公式与逐 `.Build.cs` 依赖核实，并与 `NewRustEngine` 全部 26 个 Workspace Crate 双向映射。

[仓库主页](../../README.md) · [NRE 技术文档中心](../README.md) · [UE 全景架构与帧流水线](./architecture.md) · [29 个核心模块总索引](./modules.md) · [模块依赖边界与跨线程契约](./module-boundaries.md) · [全模块差距分析与路线图](./05-engine-gap-analysis-and-roadmap.md) · [《巫师 4》演示可行性与蓝图](./06-witcher4-demo-feasibility-and-scene-plan.md)

---

## 审计源码基线

| 标记 | 本地只读路径 | 版本、分支与规模 | 审计覆盖范围 |
| :--- | :--- | :--- | :--- |
| **`[UE5.10]`** | `D:\resource\code\UnrealEngine` | `5.10.0`（分支 `ue5-main` / `UE5`，提交 `e9e1a53c0`；199 个 Runtime 目录 / 299 个 Runtime `.Build.cs` + 1,962 个 Plugin `.Build.cs`） | 全栈底层运行时与核心插件：`Core` / `AutoRTFM` / `CoreUObject` / `StateStream`、`WorldPartition` / `HLOD` / `FastGeoStreaming` / `MassEntity` / `MassLOD` / `MassCrowd` / `ZoneGraph` / `SmartObjects` / `PCG`、`Chaos` / `ChaosCloth` / `ChaosFlesh` / `Mover` / `ChaosMover` / `MoverAnimNext` / `UAF` / `PoseSearch` / `Chooser` / `StateTree` / `MotionWarping` / `ControlRig` / `MLDeformer` / `PhysicsControl`、`RHI` / `RHICore` / `VulkanRHI` / `RenderCore` (RDG) / `GPUScene` / `SceneCulling`、`Nanite` / `Substrate` / `VT` / `VSM`、`SkyAtmosphere` / `VolumetricFog` / `VolumetricCloud` / `HairStrands` / `SingleLayerWater` / `PostProcess` (TSR / ACES 2.0) |
| **`[UE6]`** | `D:\resource\code\UnrealEngine-ue6-main` | `6.0.0`（分支 `ue6-main` / `UE6`；共 **241 个真实源码文件**：1 个 `Build.version` + 89 个 `Renderer` C++ 源码 + 151 个着色器） | UE 6.0 专精渲染器演进：`Renderer/Private/{Lumen, LumenPT, MegaLights}`、`Renderer/Internal/MegaLights/MegaLightsViewFamilyConfig.h` 与 `Shaders/Private/{Lumen, LumenPT, MegaLights}`（`LumenPT` 跨厂商 SER `RayTracingHitObject`、`LumenWorldCache` 稀疏哈希/退碎片/父级继承/3 反弹反向传播、`FLumenSceneExtension` / `FMegaLightsSceneExtension` 与 `UE_DECLARE_MODULAR_SHOW_FLAGS` 模块化拆解、`MegaLights` 特化常量与 Bloom 历史引导） |
| **`[NRE]`** | `d:\resource\code\rust\new_rust_engine` | Rust 2024 · Vulkan 1.3 · **6 层 26 个 Workspace Crate** | 与 UE 5.10 / 6.0 逐模块对标（见 [NRE 26 模块索引](../modules.md) 与 [差距分析路线图](./05-engine-gap-analysis-and-roadmap.md)） |

---

## 核心全景与决策文档（推荐优先阅读）

| 文档 | 覆盖范围与核心价值 |
| :--- | :--- |
| [**UE 全景架构与帧流水线**](./architecture.md) | 5 大核心架构支柱、6 层 29 模块依赖 DAG、五线程 + 三硬件队列重叠帧流水线、端到端单帧全链路数据流、`[UE6]` vs `[UE5.10]` 241 文件精确差异统计与跨子系统核心数学基础汇总。 |
| [**29 个核心模块总索引**](./modules.md) | 按 6 大架构层级（Layer 0–5）完整索引全部 **29 份独立源码模块手册**，汇总每个模块的真实 UE 路径、核心算法数据结构、线程与依赖边界，并直达对应 `NewRustEngine` Crate 手册。 |
| [**模块依赖边界与跨线程契约**](./module-boundaries.md) | 基于本地实采 45 份 `.Build.cs` 依赖清单与 `[UE6]` `SceneExtensions` 源码，逐条剖析 UE 的 6 大解耦边界、全模块真实 `Public`/`Private` 依赖全景表及 GT / PT / WT / RT / RHI / GPU 跨线程所有权矩阵。 |
| [**全模块差距分析与改进路线图**](./05-engine-gap-analysis-and-roadmap.md) | 以 UE 5.10 / 6.0 为工程标尺逐模块审视 `NewRustEngine`，给出精确到结构体、公式与 Pass 的 P0/P1/P2 改造方案与分阶段演进路线。 |
| [**《巫师 4》演示可行性与场景蓝图**](./06-witcher4-demo-feasibility-and-scene-plan.md) | 拆解 Kovir / Valdrest UE 5.6 技术演示的核心技术栈，界定当前引擎可达效果与必须补齐的硬缺口，并给出 Blender + Rust 场景制作蓝图。 |

---

## 按工程问题选择阅读路线

阅读 UE 5.10 / 6.0 源码时，建议先通过全景图确立全局线程与模块边界，再沿着具体工程问题直达对应的逐模块深度手册：

| 想弄清的工程问题 | 推荐阅读路径 |
| :--- | :--- |
| **1. 整体结构、6 层拓扑与 UE6 演进**：29 个核心子系统如何分层解耦，UE 6.0 相对 UE 5.10 究竟改了什么？ | [全景架构](./architecture.md) → [29 模块总索引](./modules.md) → [模块边界与跨线程契约](./module-boundaries.md) |
| **2. 并发调度、事务内存、大世界精度与跨线程同步**：`LowLevelTasks` 工作窃取、`AutoRTFM` 回滚、LWC $2^{21}\text{ cm}$ 分块、`FMallocBinned3`、增量 GC 与无锁 `StateStream` 如何协同？ | [core-concurrency-memory](./modules/core-concurrency-memory.md) → [autortfm](./modules/autortfm.md) → [coreuobject-reflection](./modules/coreuobject-reflection.md) → [statestream](./modules/statestream.md) |
| **3. 开放世界流送、零 UObject 静态几何与大规模人群/PCG**：WorldPartition 与 5 帧 HLOD 预热、`FastGeoStreaming` 绕开组件直写场景、MassEntity 128 KiB SoA / 250 桶 LOD / CPA 避让与 PCG GPU HiGen 如何工作？ | [world-partition-hlod](./modules/world-partition-hlod.md) → [fastgeo-streaming](./modules/fastgeo-streaming.md) → [mass-entity-lod](./modules/mass-entity-lod.md) → [mass-crowd-zonegraph](./modules/mass-crowd-zonegraph.md) → [pcg](./modules/pcg.md) |
| **4. 确定性物理、布料/肌肉与 Mover 2.0 角色控制**：`FPBDRigidsEvolutionGBF` 9 步演化、XPBD 织物与 Stable Neo-Hookean 四面体肌肉、以及 `ChaosMover` + `MoverAnimNext` 在 PT 子步内联 UAF 如何零拖影同步？ | [chaos-physics](./modules/chaos-physics.md) → [chaos-cloth-flesh](./modules/chaos-cloth-flesh.md) → [mover](./modules/mover.md) |
| **5. 统一动画 UAF、运动匹配与末端形变**：UAF 模块调度与三套惯性化、`PoseSearch` MAD+PCA+KD/VP-Tree 与多角色对齐、`Chooser`/`StateTree`/`MotionWarping`、`ControlRig`/`MLDeformer`/`PhysicsControl` 如何串联？ | [uaf-runtime](./modules/uaf-runtime.md) → [pose-search](./modules/pose-search.md) → [chooser-statetree-warping](./modules/chooser-statetree-warping.md) → [controlrig-mldeformer-physicscontrol](./modules/controlrig-mldeformer-physicscontrol.md) |
| **6. RHI 抽象、Vulkan 1.3 现代后端、RDG 与 GPU 场景**：`ERHIAccess` 屏障代数、特化常量、Vulkan Bindless/Sync2/Timeline 多队列、`FRDGBuilder` 自动异步计算与 1D 别名、`GPUScene` 与 `[UE6]` `ISceneExtension` 如何解耦？ | [rhi-core](./modules/rhi-core.md) → [vulkan-rhi](./modules/vulkan-rhi.md) → [rendercore-rdg](./modules/rendercore-rdg.md) → [gpuscene-sceneculling](./modules/gpuscene-sceneculling.md) |
| **7. 虚拟微几何、物理材质、虚拟纹理与虚拟阴影**：Nanite 自适应 BFS + Assemblies + 4×4×4 SGGX 体素 + 细分置换、Substrate 多层 Slab 能量守恒、SVT/RVT 各向异性与 LRU、VSM 16K 静动分离与 SMRT/PCSS 如何实现？ | [nanite](./modules/nanite.md) → [substrate](./modules/substrate.md) → [virtual-texturing](./modules/virtual-texturing.md) → [virtual-shadow-maps](./modules/virtual-shadow-maps.md) |
| **8. UE 6.0 光照革命、参与介质毛发水体与后处理**：`LumenPT` 跨厂商 SER 1-spp 路径追踪、`Lumen` 稀疏哈希 `LumenWorldCache`（退碎片/反向传播）、`MegaLights` Bloom 历史引导与时空降噪、大气云雾发丝水体及 TSR + ACES 2.0 如何衔接？ | [lumen-pt](./modules/lumen-pt.md) → [lumen](./modules/lumen.md) → [megalights](./modules/megalights.md) → [atmosphere-volumetrics-hair-water](./modules/atmosphere-volumetrics-hair-water.md) → [postprocess-tsr-aces2](./modules/postprocess-tsr-aces2.md) |

---

## 29 个核心模块深度手册目录（按 6 层架构组织）

每份模块手册严格遵循统一的 6 段式源码工程结构（模块定位 → 真实目录与位布局 → 核心算法与 LaTeX 数学推导 → 运行执行流与 Mermaid 图 → `.Build.cs` 依赖与跨线程契约 → CVar / 宏与源码核实索引）：

### Layer 0 · 核心底座、事务内存、反射对象与无锁状态流（4 模块）
- [`Core` Concurrency & Memory](./modules/core-concurrency-memory.md) — `LowLevelTasks` 无锁工作窃取调度器、`FLargeWorldRenderPosition` ($2^{21}\text{ cm}$) 与 `FMallocBinned3` 64 叉 `FBitTree` 分配器
- [`AutoRTFM`](./modules/autortfm.md) — 编译器协同五态软件事务内存（STM）、Fibonacci 哈希写去重与嵌套无损原子回滚
- [`CoreUObject`](./modules/coreuobject-reflection.md) — $O(1)$ `FStructBaseChain` 反射、分块对象池、3 级软件预取增量可达性 GC 与 ZenLoader / IoStore 异步加载
- [`StateStream`](./modules/statestream.md) — `FPow2ChunkedArray` 无锁倍增分桶、CoW `FTick` 快照合并与 GT→RT 连续时间插值复制

### Layer 1 · 开放世界流送、零 UObject 几何、大规模人群与 PCG（5 模块）
- [`WorldPartition` & `HLOD`](./modules/world-partition-hlod.md) — 多级方格与松散层次网格分块、流送优先级排序与 5 帧 Nanite / VT 预热交接
- [`FastGeoStreaming`](./modules/fastgeo-streaming.md) — 零 `UActorComponent` 静态几何容器、自适应实例压缩与异步直写 `FScene` / Chaos 管线
- [`MassEntity` & `MassLOD`](./modules/mass-entity-lod.md) — 128 KiB SoA 分块 ECS 内核、六类资源危害冲突着色调度与 250 桶 10% 滞回变帧率 LOD
- [`MassCrowd`, `ZoneGraph` & `SmartObjects`](./modules/mass-crowd-zonegraph.md) — 力驱动 CPA 二次预测避让、三次贝塞尔 / Dubins 车道图与交互槽位占座状态机
- [`PCG`, `PCGCompute`, `PCGFastGeoInterop` & `PCGBiomeCore`](./modules/pcg.md) — HiGen 多尺度时间片图执行、GPU 计算核分析与零 UObject 直写 `FastGeo`

### Layer 2 · Chaos 物理仿真、Mover 2.0 移动与 UAF 统一动画体系（7 模块）
- [`Chaos`](./modules/chaos-physics.md) — `FPBDRigidsEvolutionGBF` 9 步演化、PBD/XPBD 接触与 Shock Propagation、GJK/EPA、`TAABBTree` 与 2-Step 异步插值
- [`ChaosCloth` & `ChaosFlesh`](./modules/chaos-cloth-flesh.md) — XPBD 双程分离阻尼织物动力学、气动自碰撞与 Stable Neo-Hookean / Fixed Corotated 四面体肌肉
- [`Mover 2.0`, `ChaosMover` & `MoverAnimNext`](./modules/mover.md) — 确定性分层移动状态机、残余时间子步回滚与异步物理线程内联 UAF 闭环
- [`UAF Runtime`](./modules/uaf-runtime.md) — 统一多线程动画框架、LOD 前缀零开销骨架、Trait 栈求值虚拟机与三套惯性化 / Dead Blending 公式
- [`PoseSearch` & `UAFPoseSearch`](./modules/pose-search.md) — 14+3 特征通道、离群值鲁棒 MAD、确定性 PCA + Parseval KD-Tree / VP-Tree 检索与多角色交互对齐
- [`Chooser`, `StateTree` & `MotionWarping`](./modules/chooser-statetree-warping.md) — 列过滤资产选择、效用驱动层次状态树零拷贝绑定与几何根运动扭曲
- [`ControlRig`, `MLDeformer` & `PhysicsControl`](./modules/controlrig-mldeformer-physicscontrol.md) — RigVM 全身 IK 求解、6D 神经形变量化推理与固有频率-阻尼比主动布娃娃控制

### Layer 3 · RHI 抽象、Vulkan 1.3 后端、RDG 渲染图与 GPU 场景（4 模块）
- [`RHI` / `RHICore` & Shader Specialization](./modules/rhi-core.md) — `ERHIAccess` 状态代数、并行命令翻译分块、着色器特化常量与 `[UE6]` 跨厂商 SER `RayTracingHitObject`
- [`VulkanRHI`](./modules/vulkan-rhi.md) — 双模式 Bindless（`descriptor_heap` / `descriptor_buffer`）、Sync2 全局屏障折叠、Timeline 多队列死锁免疫与 BLAS 压缩
- [`RenderCore` & `FRDGBuilder`](./modules/rendercore-rdg.md) — 声明式渲染依赖图、反向 DFS 死 Pass 裁剪、RenderPass 合并、AsyncCompute 紧致 Fork/Join 与 1D 瞬态堆别名
- [`GPUScene`, `SceneCulling` & `[UE6]` `ISceneExtension`](./modules/gpuscene-sceneculling.md) — Tiled-SOA 场景表、LWC Double-Float 矩阵、8×8×8 空间哈希多视图粗剔除与模块化扩展框架

### Layer 4 · 虚拟几何、分层材质、虚拟纹理与虚拟阴影（4 模块）
- [`Nanite`](./modules/nanite.md) — Cluster DAG 与 QEM 单调父子割、自适应多级 BFS 剔除、双程 Hi-Z / 32 px HW-SW 分流、Assemblies、4×4×4 SGGX 体素与细分置换
- [`Substrate`](./modules/substrate.md) — 多层 Slab 能量守恒 BSDF、Beer-Lambert 竖直/水平透射代数、`MaterialTextureArray` 位压缩与 8×8 Tile 自适应降级
- [`Virtual Texturing`](./modules/virtual-texturing.md) — SVT / RVT / AVT 全链路、各向异性 Mip 梯度映射、3-Pass GPU 哈希反馈紧缩与防抖动 LRU 淘汰键
- [`Virtual Shadow Maps`](./modules/virtual-shadow-maps.md) — 16K 虚拟阴影、17 级方向光 Clipmap 环形卷动、静/动态物理页分离、SMRT 二次回溯与 Wave-Uniform 单页 PCSS

### Layer 5 · UE 6.0 光照、参与介质、毛发水体与后处理（5 模块）
- [`LumenPT`](./modules/lumen-pt.md) — `[UE6]` 跨厂商 SER 1-spp 硬件路径追踪、Akenine-Möller 射线锥终止、Bounded VNDF GGX 与 `LumenPTWorldCache`
- [`Lumen`](./modules/lumen.md) — `[UE6]` 稀疏哈希 `LumenWorldCache`（退碎片/父级继承/3 反弹反向传播）、Screen Probes、32-bit 短距 AO/GI、Radiance Cache 与 Surface Cache
- [`MegaLights`](./modules/megalights.md) — `[UE6]` 对数感知 RIS、128b/64b Bloom 历史引导、Z-Order 二级波前压缩、DPV FP16 YCoCg 时域与残差早退空域降噪
- [`SkyAtmosphere`, `VolumetricFog`, `VolumetricCloud`, `HairStrands` & `SingleLayerWater`](./modules/atmosphere-volumetrics-hair-water.md) — Bruneton 多散射大气、Frostbite 解析雾、双瓣 HG 云、Marschner / `[UE6]` 体积发丝与 Beer-Lambert 单层水体
- [`PostProcess`](./modules/postprocess-tsr-aces2.md) — TSR 11 阶段时域超分（GCS/SMCS + 四次核 + 历史复活）、64-bin 与双边网格局部曝光、Bloom 及 ACES 2.0（Hellwig2022 + Michaelis-Menten）

---

## 四大领域综合审计专题（01–04）

如需按“横向领域综述”而非“单模块手册”快速通览，可直接查阅以下 4 份长篇源码审计报告：

| 编号 | 领域综合审计文档 | 涵盖范围 |
| :---: | :--- | :--- |
| **01** | [核心并发、StateStream、世界流送、Mass 人群与 PCG](./01-core-world-streaming-crowd.md) | 汇总 Layer 0 与 Layer 1 的跨模块设计演进与源码对照 |
| **02** | [Chaos 物理、布料/软体、Mover 2.0 与 UAF 动画体系](./02-physics-mover-uaf.md) | 汇总 Layer 2 的物理、确定性移动与统一动画全链路 |
| **03** | [Nanite、Substrate、VT、VSM、RDG 与 VulkanRHI](./03-geometry-material-shadow-rhi.md) | 汇总 Layer 3 与 Layer 4 的几何、材质、阴影与底层 RDG/RHI |
| **04** | [UE 6.0 LumenPT、Lumen、MegaLights、大气水体毛发与后处理](./04-lighting-lumen-lumenpt-megalights-post.md) | 汇总 Layer 5 与 `[UE6]` vs `[UE5.10]` 光照管线深度对比 |
