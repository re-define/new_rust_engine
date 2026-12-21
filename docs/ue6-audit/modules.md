# Unreal Engine 5.10 / 6.0 全部 29 个核心模块总索引

> 本文档是 Unreal Engine 5.10（`ue5-main` / `e9e1a53c0`）与 Unreal Engine 6.0（`ue6-main` / 241 核心渲染演进文件）全部 **29 个深度审计核心模块（6 大架构层级）** 的权威主索引。每一项均对照本地源码仓库、45 份真实 `.Build.cs` 清单、29 份逐模块深度手册以及 `NewRustEngine` 全部 26 个 Workspace Crate 双向核验。

[返回 UE 文档中心](./README.md) · [UE 全景架构与帧流水线](./architecture.md) · [模块依赖边界与跨线程契约](./module-boundaries.md) · [差距分析与改进路线图](./05-engine-gap-analysis-and-roadmap.md) · [对照 NRE 26 模块索引](../modules.md)

---

## 源码审计全局规模一览

| 统计维度 | 真实核实规模 | 说明 |
| :--- | :---: | :--- |
| **深度审计核心模块数** | **29 个独立手册** | 严格覆盖 6 大架构层级（Layer 0: 4 · Layer 1: 5 · Layer 2: 7 · Layer 3: 4 · Layer 4: 4 · Layer 5: 5） |
| **`[UE5.10]` 源码仓库体量** | **199 Runtime 目录 / 2,261 `.Build.cs`** | 含 299 个 Runtime `.Build.cs` 与 1,962 个 Plugins `.Build.cs`（版本 `5.10.0`，分支 `UE5`） |
| **`[UE6]` 专精演进仓库** | **241 个真实文件** | 1 个 `Build.version` + 89 个 `Renderer` C++ 源码（4 新增 / 67 修改）+ 151 个着色器（Lumen 105 / LumenPT 14 / MegaLights 32） |
| **依赖边界核实范围** | **45 份 `.Build.cs` + 6 大边界** | 逐模块提取真实 `PublicDependencyModuleNames` / `PrivateDependencyModuleNames` 并验证跨线程所有权矩阵 |
| **对标 `NewRustEngine` 映射** | **26 个 Workspace Crate** | 全部 29 个 UE 模块与 `../modules/<crate>.md` 建立一对一或一对多架构对标索引 |

```mermaid
flowchart LR
    L0["Layer 0 · 核心底座与状态流 (4 模块)"]
    L1["Layer 1 · 世界流送、人群与 PCG (5 模块)"]
    L2["Layer 2 · 物理、移动与 UAF 动画 (7 模块)"]
    L3["Layer 3 · RHI、Vulkan、RDG 与 GPU 场景 (4 模块)"]
    L4["Layer 4 · 几何、材质、VT 与 VSM (4 模块)"]
    L5["Layer 5 · UE6 光照、介质与后处理 (5 模块)"]

    L0 --> L1 --> L2 --> L3 --> L4 --> L5
    L0 --> L2
    L0 --> L3
    L1 --> L3
    L2 --> L4
    L3 --> L5
```

---

## Layer 0 · 核心底座、事务内存、反射对象与无锁状态流（4 模块）

该层构成全引擎运行时的并发、内存、对象系统与跨线程通信基座，向上服务所有世界仿真与渲染管线，本身对高层游戏框架和渲染器保持严格零反向依赖。

| 模块名称 | UE 源码路径（`[UE5.10]` / `[UE6]`） | 核心职责 | 关键算法与数据结构 | 线程与依赖边界 | 详细手册 | 对标 NRE Crate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`Core` Concurrency & Memory** | `[UE5.10] Engine/Source/Runtime/Core/` | 无锁工作窃取任务调度器、LWC 大世界坐标桥、低尾耗内存分箱与跨平台原语 | 前景/背景双层 `LowLevelTasks::FScheduler` + PCG 随机受害者窃取；`UE::Tasks::FPipe`；$2^{21}\text{ cm}$ `FLargeWorldRenderPosition`（FP32 $\le 0.125\text{ cm}$）；虚拟地址算术定位 + 64 叉 `FBitTree` `FMallocBinned3` | 全引擎根基座，仅私有接入 `AutoRTFM`/`mimalloc`/`libpas`；多线程无锁共享调度与跨线程回收 | [core-concurrency-memory.md](./modules/core-concurrency-memory.md) | [engine-core](../modules/engine-core.md) · [engine-jobs](../modules/engine-jobs.md) · [engine-telemetry](../modules/engine-telemetry.md) |
| **`AutoRTFM`** | `[UE5.10] Engine/Source/Runtime/AutoRTFM/` | 编译器协同软件事务内存（STM）与无损原子嵌套回滚 | LLVM 五态编译模式与闭/开双版本函数调度；`RecordWrite` 四级快速过滤 + Fibonacci 哈希去重；惰性延迟事务、嵌套日志合并与严格逆序回滚；`EContextStatus` 状态机 | 零运行时模块依赖（仅对 `Core` 持头文件级包含并禁用 Core `new/delete` 重载），借 `FTransactionallySafeMutex` 桥接多线程 | [autortfm.md](./modules/autortfm.md) | [engine-core](../modules/engine-core.md) |
| **`CoreUObject`** | `[UE5.10] Engine/Source/Runtime/CoreUObject/` | 反射元数据系统、分块对象池、增量可达性 GC 与 ZenLoader / IoStore 异步加载 | `FStructBaseChain` $O(1)$ 继承判定；`FUObjectArray` 分块槽池；零扫描轮转标记 + 工作块窃取 + 3 级软件预取 + GC Cluster 折叠；`.utoc` 完美哈希查表与 ZenLoader 9 阶段事件图 | 仅依赖 `Core`、`TraceLog`、`CorePreciseFP`、`Json`（私有 `AutoRTFM`）；GC 与对象销毁收口于 GT，IO 读由异步线程池推进 | [coreuobject-reflection.md](./modules/coreuobject-reflection.md) | [engine-core](../modules/engine-core.md) · [engine-assets](../modules/engine-assets.md) · [engine-jobs](../modules/engine-jobs.md) |
| **`StateStream`** | `[UE5.10] Engine/Source/Runtime/StateStream/` | 无锁 GT→RT 状态复制管道、Copy-on-Write 快照与连续时间插值 | 21 桶 `FPow2ChunkedArray` 无锁倍增分桶（$b(i)=\lfloor\log_2(\lfloor i/16\rfloor+1)\rfloor$）；CoW `FTick` 位图合并；连续插值系数 $\alpha$；零 `UObject` 流间脏广播 | 仅公共依赖 `Core`、`CoreUObject`（零 `Engine`/`Renderer` 依赖）；GT `Game_EndTick` 发布，RT `Render_Update` 插值消费与异步 GC | [statestream.md](./modules/statestream.md) | [engine-world](../modules/engine-world.md) · [engine-render-core](../modules/engine-render-core.md) |

---

## Layer 1 · 开放世界流送、零 UObject 几何、大规模人群与 PCG（5 模块）

该层解决超大开放世界的空间分区流送、零组件静态场景实例化、万级 SoA 人群智能体调度避让以及多尺度程序化内容生成。

| 模块名称 | UE 源码路径（`[UE5.10]` / `[UE6]`） | 核心职责 | 关键算法与数据结构 | 线程与依赖边界 | 详细手册 | 对标 NRE Crate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`WorldPartition` & `HLOD`** | `[UE5.10] Engine/Source/Runtime/Engine/Private/WorldPartition/` | 开放世界空间分块、流送源优先级调度、三态 Cell 生命周期与 HLOD 平滑交接 | `FSquare2DGridHelper` 多级方格与 `URuntimePartitionLHGrid` 松散层次网格；流送形状半径与双路径优先级排序；Cell `Unloaded/Loaded/Activated` 状态机；HLOD 5 帧 Nanite/VT 屏幕像素预热交接 | 驻留于 `Engine` 模块；决策与关卡状态机运行在 GT，依赖 ZenLoader/IoStore 后台 IO 与 RT 预热就绪反馈 | [world-partition-hlod.md](./modules/world-partition-hlod.md) | [engine-world](../modules/engine-world.md) |
| **`FastGeoStreaming`** | `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/` | 零 `UActorComponent` 静态几何容器，彻底绕过 Actor/GC 直接注册渲染与物理 | `FFastGeoContainer` 烘焙期剥离 + `FAssetRemapArchive` 去重归档；`EFastGeoInstanceStorageMode::Auto` 变换自适应压缩；专用服务器非渲染自动剥离；多 Worker 预算切分 | 全部为私有依赖（`Engine`/`Chaos`/`RenderCore`/`RHI` 等），不向外部暴露 `UActorComponent`；WT 异步构建后直写 `FScene` 与 Chaos | [fastgeo-streaming.md](./modules/fastgeo-streaming.md) | [engine-world](../modules/engine-world.md) · [engine-render-core](../modules/engine-render-core.md) |
| **`MassEntity` & `MassLOD`** | `[UE5.10] Engine/Source/Runtime/MassEntity/` · `[UE5.10] Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/` | 128 KiB SoA 分块 ECS 引擎内核、自动化并行调度器与 250 桶变帧率人群 LOD | 128 KiB 对齐 SoA `FMassArchetypeChunk`；六类资源危害 DAG 依赖求解 + 动态冲突分块着色；`MassLOD` 250 桶计数封顶、10% 距离滞回与连续显著度两遍评估 | `MassEntity` 仅公共依赖 `Core`/`CoreUObject`/`Engine`/`MassCore`；处理管线在 GT 建立同步点并在 WT 无锁并行执行分块 | [mass-entity-lod.md](./modules/mass-entity-lod.md) | [engine-world](../modules/engine-world.md) · [engine-runtime](../modules/engine-runtime.md) |
| **`MassCrowd`, `ZoneGraph` & `SmartObjects`** | `[UE5.10] Engine/Plugins/AI/MassCrowd/` · `[UE5.10] Engine/Plugins/Runtime/ZoneGraph/` · `[UE5.10] Engine/Plugins/Runtime/SmartObjects/` | 万级人群车道导航、预测性碰撞避让与世界交互槽位占座管理 | 走廊前瞻转向与非对称椭圆速度缩放；精确 CPA 二次预测避让 + 平方分离 + Smoothstep 环境钳位；`ZoneGraph` 三次贝塞尔解析包围盒、Dubins 圆弧路口与 $O(\log N)$ 弧长查找；`SmartObjects` 槽位预留/抢占状态机 | `ZoneGraph` 与 `SmartObjects` 独立于 `MassCrowd`，由 `MassCrowd` 向上聚合；导航与避让全量在 WT 按 Mass 处理器波次并行运行 | [mass-crowd-zonegraph.md](./modules/mass-crowd-zonegraph.md) | [engine-world](../modules/engine-world.md) · [engine-runtime](../modules/engine-runtime.md) |
| **`PCG` 生态** | `[UE5.10] Engine/Plugins/PCG/` · `[UE5.10] Engine/Plugins/Experimental/PCGInterops/PCGFastGeoInterop/` · `[UE5.10] Engine/Plugins/Experimental/PCGBiomeCore/` | 分层多尺度（HiGen）时间片程序化计算图、GPU 计算核与零 UObject 直写 | 保宽高比表面采样与世界整数坐标确定性哈希；`Steepness` 连续曼哈顿密度场；RuntimeGen 距离+视线加权优先级与视锥滞回；GPU 双 Kernel 实例分析与空间网格规范化 | `PCG` 与 `FastGeoStreaming` 零直接依赖，经 `PCGFastGeoInterop` 桥接；图调度支持 GT 时间片预算、WT 并行与 GPU Compute 异构执行 | [pcg.md](./modules/pcg.md) | [engine-procgen](../modules/engine-procgen.md) |

---

## Layer 2 · Chaos 物理仿真、Mover 2.0 移动与 UAF 统一动画体系（7 模块）

该层承载确定性刚体/织物/超弹性肌肉动力学、可回滚分层角色移动控制器以及新一代多线程统一动画框架（UAF）与末端神经/物理形变。

| 模块名称 | UE 源码路径（`[UE5.10]` / `[UE6]`） | 核心职责 | 关键算法与数据结构 | 线程与依赖边界 | 详细手册 | 对标 NRE Crate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`Chaos`** | `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/` | 全引擎刚体动力学、约束求解、窄/宽相碰撞检测与异步固定步物理管线 | `FPBDRigidsEvolutionGBF` 9 步演化与一阶 Padé 四元数归一化；PBD/XPBD 接触、静/动库仑摩擦锥与 Shock Propagation；`FCharacterGroundConstraint` 四重耦合；GJK/EPA + 凸包流形裁剪；`TAABBTree`、Partial Island Sleep 与 2-Step 异步插值 | `ChaosCore`→`Chaos` **不依赖 `Engine`**（公共接入 `AutoRTFM`/`GeometryCore`/`NNE`）；演化独占异步 PT，经双缓冲结果管理器回传 GT | [chaos-physics.md](./modules/chaos-physics.md) | [engine-physics](../modules/engine-physics.md) |
| **`ChaosCloth` & `ChaosFlesh`** | `[UE5.10] Engine/Plugins/ChaosCloth/` · `[UE5.10] Engine/Plugins/Experimental/ChaosFlesh/` | 高保真织物动力学与四面体有限元软体/超弹性肌肉仿真 | 织物 XPBD 距离 + 双程分离阻尼、二面角屈曲、轴向面积、长程锚绳、气动阻力/升力/气压、Backstop 与 AnimDrive；肌肉四面体 Stable Neo-Hookean（$\Psi_{\text{NH}}$）/ Fixed Corotated 本构、体积保持与各向异性肌纤维 | `ChaosCloth`/`ChaosFlesh` 向下依赖 `Chaos`，通过 Dataflow / ComputeFramework 输出蒙皮形变；核心求解在 PT/WT 并行运行 | [chaos-cloth-flesh.md](./modules/chaos-cloth-flesh.md) | [engine-physics](../modules/engine-physics.md) |
| **`Mover 2.0`, `ChaosMover` & `MoverAnimNext`** | `[UE5.10] Engine/Plugins/Experimental/Mover/` · `[UE5.10] Engine/Plugins/Experimental/ChaosMover/` · `[UE5.10] Engine/Plugins/Experimental/MoverAnimNext/` | 确定性可回滚分层角色移动状态机、异步物理耦合与 PT 内联动画闭环 | `FLayeredMove` 优先级仲裁与 4 种 `EMoveMixMode` 混合；地板检测、可逆台阶攀爬、双墙折缝滑动；残余时间子步状态机与防死循环护栏；`UAFMoverChaosHost` 在 PT 子步内联求值 UAF 并写回 `FMoverSyncState` | `Mover` 与 `UAF` 零直接依赖，由独立插件 `ChaosMover` 与 `MoverAnimNext` 向上桥接；支持 GT 或异步 PT 确定性步进与网络回滚 | [mover.md](./modules/mover.md) | [engine-mover](../modules/engine-mover.md) |
| **`UAF Runtime`** | `[UE5.10] Engine/Plugins/Experimental/UAF/` | UE6 统一多线程动画框架、模块波次调度、Trait 栈求值虚拟机与惯性过渡 | `FAnimNextModuleInstance` 双轨 GT/WT 绑定与状态机；LOD 前缀排序零开销跨 LOD 骨骼拷贝；Update/Evaluate 分离字节码虚拟机；三套过渡公式（五次多项式惯性化、Cubic Hermite、指数半衰期 Dead Blending） | `UAF`→`UAFAnimGraph` 公共依赖 `RigVM`/`Engine`/`RenderCore`；`ExecuteBindings_GT` 仅采集边界，核心求值全量在 WT 或 PT 内联运行 | [uaf-runtime.md](./modules/uaf-runtime.md) | [engine-uaf](../modules/engine-uaf.md) |
| **`PoseSearch` & `UAFPoseSearch`** | `[UE5.10] Engine/Plugins/Animation/PoseSearch/` · `[UE5.10] Engine/Plugins/Experimental/UAF/UAFPoseSearch/` | 运动匹配多通道特征构建、高精度加速检索与多角色交互对齐 | 14+3 特征通道；离群值鲁棒 MAD 归一化；跨 CPU 确定性协方差 PCA + Parseval 严格下界 `FKDTree` 与三角不等式 `FVPTree`；早退总代价函数、镜像匹配与 `InteractionAlign` | `PoseSearch` 为独立运行时插件，通过 `UAFPoseSearch` 桥接接入 UAF Trait 栈；数据库构建离线/异步，查询在 WT/PT 无锁只读 | [pose-search.md](./modules/pose-search.md) | [engine-uaf](../modules/engine-uaf.md) |
| **`Chooser`, `StateTree` & `MotionWarping`** | `[UE5.10] Engine/Plugins/Chooser/` · `[UE5.10] Engine/Plugins/Runtime/StateTree/` · `[UE5.10] Engine/Plugins/Animation/MotionWarping/` | 数据驱动动画/资产多维选型、效用层次状态树与几何根运动扭曲 | `Chooser` 列过滤、环形角度距离与等价子集随机化；`StateTree` 4 阶段 Tick / 6 级层次更新、效用表达式与 UAF 零拷贝指针重映射；`MotionWarping` / `UAFWarping` 四大几何扭曲算法 | 三者为独立通用插件，分别经 `UAFChooser`/`UAFStateTree`/`UAFWarping` 接入 UAF；支持 WT 线程安全求值 | [chooser-statetree-warping.md](./modules/chooser-statetree-warping.md) | [engine-uaf](../modules/engine-uaf.md) |
| **`ControlRig`, `MLDeformer` & `PhysicsControl`** | `[UE5.10] Engine/Plugins/Animation/ControlRig/` · `[UE5.10] Engine/Plugins/Animation/MLDeformer/` · `[UE5.10] Engine/Plugins/Animation/PhysicsControl/` | 动画末端程序化全身 IK、神经网络蒙皮形变修正与主动物理布娃娃驱动 | `RigVM` 四相位图执行与 FBIK/CCDIK/两骨解析求解；`MLDeformer` 6D 旋转编码 + `NNERuntimeBasicCpu` 量化推理与 GPU 蒙皮修正；`PhysicsControl` 固有频率-阻尼比 PD 弹簧马达与速度前馈 | `ControlRig` 经 `UAFControlRig` 桥接 UAF；`MLDeformer` 经 `ComputeFramework`/`OptimusCore` 桥接 GPU 蒙皮；`PhysicsControl` 驱动 Chaos 关节马达 | [controlrig-mldeformer-physicscontrol.md](./modules/controlrig-mldeformer-physicscontrol.md) | [engine-uaf](../modules/engine-uaf.md) · [engine-physics](../modules/engine-physics.md) |

---

## Layer 3 · RHI 抽象、Vulkan 1.3 后端、RDG 渲染图与 GPU 场景（4 模块）

该层确立零图形 API 泄漏的硬件抽象契约、现代显式 Vulkan 1.3+ 执行后端、声明式渲染依赖图与 GPU 驱动持久化场景表及 `[UE6]` 模块化场景扩展机制。

| 模块名称 | UE 源码路径（`[UE5.10]` / `[UE6]`） | 核心职责 | 关键算法与数据结构 | 线程与依赖边界 | 详细手册 | 对标 NRE Crate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`RHI` / `RHICore` & Shader Specialization** | `[UE5.10] Engine/Source/Runtime/RHI/` · `[UE5.10] Engine/Source/Runtime/RHICore/` · `[UE6] Engine/Shaders/Private/LumenPT/` | 图形硬件抽象层、状态转换代数、并行命令翻译、特化常量与跨厂商光追 SER | `ERHIAccess` 状态合法性代数与 `FRHITransition` 无锁自动回收；`FRHICommandListExecutor` 并行翻译分块准则；着色器排列域 vs 特化常量死资源排除；`[UE6]` 跨厂商 `RayTracingHitObject` SER 执行模型 | `RHICore` 仅依赖 `Core`，`RHI` 严禁依赖任何具体图形后端或 `RenderCore`/`Renderer`；RT 录制，WT 并行翻译 | [rhi-core.md](./modules/rhi-core.md) | [engine-rhi](../modules/engine-rhi.md) · [engine-shader-build](../modules/engine-shader-build.md) |
| **`VulkanRHI`** | `[UE5.10] Engine/Source/Runtime/VulkanRHI/` | 现代 Vulkan 1.3+ 显式多队列执行、双模式 Bindless、屏障优化与光追后端 | 双模式 Bindless（`VK_EXT_descriptor_heap` / `descriptor_buffer`）；Sync2 全局屏障折叠与跨队列所有权转移；Graphics/AsyncCompute/Transfer 三队列 + Timeline Semaphore 死锁免疫批提交；瞬态堆统一对齐与 BLAS 两阶段压缩 | 单向依赖 `RHI`/`RHICore`/`RenderCore` 并注册为 `GDynamicRHI`；专用 Submission 线程独占提交，Interrupt 线程异步回收 | [vulkan-rhi.md](./modules/vulkan-rhi.md) | [engine-rhi-vulkan](../modules/engine-rhi-vulkan.md) |
| **`RenderCore` & `FRDGBuilder`** | `[UE5.10] Engine/Source/Runtime/RenderCore/` | 声明式每帧渲染依赖图、自动异步计算调度、瞬态显存别名与并行命令录制 | 声明式依赖构图 + 反向 DFS 死 Pass 裁剪；相邻光栅 RenderPass 合并与屏障折叠；AsyncCompute 自动紧致 Fork/Join 围栏；双管线生命区间冲突判定与 1D 瞬态堆 First-Fit 别名分配 | 仅公共依赖 `RHI`/`CoreUObject`（私有 `Core`/`ShaderRuntime`/`StateStream`），严禁反向依赖 `Renderer`；RT 编译，WT 并行录制 Pass | [rendercore-rdg.md](./modules/rendercore-rdg.md) | [engine-render-core](../modules/engine-render-core.md) |
| **`GPUScene`, `SceneCulling` & `[UE6]` `ISceneExtension`** | `[UE5.10] Engine/Source/Runtime/Renderer/Private/GPUScene.*` · `SceneCulling/` · `SceneExtensions.h` · `[UE6] LumenSceneExtension.h` | GPU 驱动持久化图元/实例场景表、多层空间哈希粗剔除与 UE 6.0 模块化场景扩展 | `FGPUScene` 分块平铺 Tiled-SOA 寻址 + Reserved Resource 增量扩容；64-bit LWC Tile/Offset 与 `FDFMatrix`；`FSceneCulling` 8×8×8 分层空间哈希多视图组粗剔除；`ISceneExtension` / `Updater` / `Renderer` 三段插件框架 | 驻留于 `Renderer` 核心，通过 `FSceneExtensionRegistry` 让 Nanite / Lumen / MegaLights 自治挂载；独占于 RT 并由 GPU Compute 增量更新 | [gpuscene-sceneculling.md](./modules/gpuscene-sceneculling.md) | [engine-render-core](../modules/engine-render-core.md) |

---

## Layer 4 · 虚拟几何、分层材质、虚拟纹理与虚拟阴影（4 模块）

该层构建 GPU 驱动前端管线，将亿级多边形与异构微几何、任意层次物理材质、超大虚拟纹理流送与 16K 虚拟阴影统一收束为紧凑可见性与阴影缓冲。

| 模块名称 | UE 源码路径（`[UE5.10]` / `[UE6]`） | 核心职责 | 关键算法与数据结构 | 线程与依赖边界 | 详细手册 | 对标 NRE Crate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`Nanite`** | `[UE5.10] Engine/Source/Developer/NaniteBuilder/` · `Renderer/Private/Nanite/` · `Shaders/Private/Nanite/` | 虚拟化微多边形与异构微几何（三角/组装体/体素植被/细分置换/蒙皮）全链路 | 尺度归一化 QEM + 单调父子割 Cluster DAG；自适应多级 BFS 节点剔除；双程 Reverse-Z Hi-Z + 32 px HW/SW 光栅分流 + 64-bit `VisBuffer`；Nanite Assemblies、4×4×4 体素砖 + Embree SGGX 微片 DDA、GPU 细分置换与 `FFixupChunk` 原子分页 | 离线 `NaniteBuilder` 仅编辑器/烘焙期运行；运行时全量作为 `Renderer` 子系统在 RT 经 RDG + `ISceneExtension`（Materials/RayTracing）执行 | [nanite.md](./modules/nanite.md) | [engine-assets](../modules/engine-assets.md) · [render-geometry](../modules/render-geometry.md) |
| **`Substrate`** | `[UE5.10] Engine/Source/Runtime/Renderer/Private/Substrate/` · `[UE5.10]/[UE6] Shaders/Private/Substrate/` | 基于物理的分层材质代数框架与自适应字节流 GBuffer | 多层 Slab 物理 BSDF（GGX + 多散射补偿 + Fuzz + 薄膜干涉）；Beer-Lambert 竖直透射 $T_V, T_L$ 与水平加权混合；`MaterialTextureArray` 位压缩；8×8 Tile 复杂度分类与自适应降级状态机；`[UE6]` 3D 蓝噪声集成 | 驻留于 `Renderer` 与共享着色器头；承接 Nanite / BasePass 输出，向上游 `MegaLights`/`Lumen`/`LumenPT` 统一提供材质 Closure 读取契约 | [substrate.md](./modules/substrate.md) | [render-material](../modules/render-material.md) |
| **`Virtual Texturing`** | `[UE5.10] Engine/Source/Runtime/Engine/Private/VT/` · `Renderer/Private/VT/` · `Shaders/Private/VirtualTextureCommon.ush` | 流送虚拟纹理（SVT）、运行时虚拟纹理（RVT）与自适应虚拟纹理（AVT）全链路 | 各向异性 Mip 级计算与随机单抽三线性滤波；物理图集 UV 与 Border 导数映射；LCG 水塘抽样 + 3-Pass GPU 哈希紧缩反馈；`(Frame<<4)+vLevel` 防抖动 LRU 淘汰键与祖先安全回退 | 资产/IO 页表接口位于 `Engine`，物理池分配、反馈紧缩与 RVT 页面渲染位于 `Renderer`（经 `RuntimeVirtualTextureSceneExtension` 解耦） | [virtual-texturing.md](./modules/virtual-texturing.md) | [engine-assets](../modules/engine-assets.md) · [engine-render-core](../modules/engine-render-core.md) · [render-material](../modules/render-material.md) |
| **`Virtual Shadow Maps`** | `[UE5.10] Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/` · `Shaders/Private/VirtualShadowMaps/` | 16K×16K 虚拟阴影页表管理、静动缓存分离渲染与软阴影光线投影 | 17 级方向光 Clipmap 环形卷动与局部光足迹公式；静态/动态双物理页池分离与失效状态机；与 Nanite 共享多视图剔除；SMRT（阴影贴图光线追踪）二次步进回溯与斜率深度外推；Wave-Uniform 单页 PCSS | 驻留于 `Renderer`，消费 `GPUScene` 与 Nanite 几何，向 `MegaLights`、`Lumen`、体积雾与标准直接光照提供统一阴影投影查询 | [virtual-shadow-maps.md](./modules/virtual-shadow-maps.md) | [render-shadow](../modules/render-shadow.md) |

---

## Layer 5 · UE 6.0 光照、参与介质、毛发水体与后处理（5 模块）

该层集中体现 `[UE6]`（`6.0.0`）相对于 `[UE5.10]` 的代际渲染演进——涵盖 SER 驱动的统一路径追踪、稀疏哈希世界缓存、随机多光源直接光照、物理参与介质与电影级 TSR / ACES 2.0 色彩输出。

| 模块名称 | UE 源码路径（`[UE5.10]` / `[UE6]`） | 核心职责 | 关键算法与数据结构 | 线程与依赖边界 | 详细手册 | 对标 NRE Crate |
| :--- | :--- | :--- | :--- | :--- | :--- | :--- |
| **`LumenPT`** | `[UE6] Engine/Source/Runtime/Renderer/Private/LumenPT/` · `[UE6] Engine/Shaders/Private/LumenPT/` | `[UE6]` 跨厂商 SER 1-spp 硬件路径追踪，统一直接与间接全局光照 | 跨厂商 SER `RayTracingHitObject` 相干重排；Akenine-Möller 射线锥足迹终止准则；`LumenPTWorldCache` 8–31 级 Clipmap 与 4 步线性探测；Bounded VNDF GGX + 多散射能量补偿；$\sqrt{\text{Lum}}$ 俄罗斯轮盘 | 通过 `FLumenSceneRenderer::RenderPTDirectLighting` 与 `LumenPT::RenderIndirectLighting` 经 RDG 调度，支持 AsyncCompute 与 HWRT 管线并发 | [lumen-pt.md](./modules/lumen-pt.md) | [render-lighting](../modules/render-lighting.md) |
| **`Lumen`** | `[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/` · `[UE6] Engine/Shaders/Private/Lumen/` | `[UE6]` 混合实时全局光照、反射与模块化稀疏哈希世界缓存体系 | `[UE6]` `LumenWorldCache`（24 级 Clipmap + `XXHash32` 50% 紧凑池 + 每帧 256 项退碎片 + 父级继承 + 3 反弹定点反向传播）；Screen Probes + 32-bit 短距 AO/GI；6 级球面视差 Radiance Cache；Surface Cache / Radiosity 与分段反射 | `[UE6]` 正式拆分为独立 `FLumenSceneExtension` / `FLumenSceneRenderer` + `FLumenShowFlags`，大量间接光 Pass 自动下沉 AsyncCompute | [lumen.md](./modules/lumen.md) | [render-lighting](../modules/render-lighting.md) · [render-denoise](../modules/render-denoise.md) |
| **`MegaLights`** | `[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/` · `Internal/MegaLights/` · `[UE6] Engine/Shaders/Private/MegaLights/` | `[UE6]` 万级动态阴影光源随机直接光照、体积/毛发散射与时空降噪 | 对数感知目标 PDF 与分层 WRS；128b/64b Bloom 历史引导与半影光线合并；Z-Order 二级波前压缩；VSM/HZB/HWRT 三级可见性级联；解调着色 + DPV FP16 YCoCg 时域 + Hammersley 残差早退空域；`SHADER_SPECIALIZATION_*` 特化 | `[UE6]` 独立为 `FMegaLightsSceneExtension` / `FMegaLightsSceneRenderer` + `FMegaLightsViewFamilyConfig`；采样与体积光支持 AsyncCompute | [megalights.md](./modules/megalights.md) | [render-lighting](../modules/render-lighting.md) · [render-denoise](../modules/render-denoise.md) |
| **`SkyAtmosphere`, `VolumetricFog`, `VolumetricCloud`, `HairStrands` & `SingleLayerWater`** | `[UE5.10] Engine/Source/Runtime/Renderer/Private/` · `[UE5.10] Engine/Plugins/Runtime/HairStrands/` · `[UE6] Shaders/Private/MegaLights/` | 物理天空大气、Froxel 体积雾、体积云、发丝级毛发与单层折射水体 | `SkyAtmosphere` Bruneton LUT 与几何级数多散射；`VolumetricFog` Halton(2,3,5) + Frostbite 解析积分；`VolumetricCloud` 双瓣 HG + Wrenninge 倍频多散射；`HairStrands` Marschner + Dual Scattering + `[UE6]` 体积各向异性散射；`SingleLayerWater` 双边深度折射与 Beer-Lambert | 除 `HairStrandsCore`（独立运行时插件，接 Chaos/Niagara 与 `RenderCurveSceneExtension`）外均驻留 `Renderer`；雾/云/大气高度并行于 AsyncCompute | [atmosphere-volumetrics-hair-water.md](./modules/atmosphere-volumetrics-hair-water.md) | [render-effects](../modules/render-effects.md) · [render-lighting](../modules/render-lighting.md) |
| **`PostProcess`** | `[UE5.10] Engine/Source/Runtime/Renderer/Private/PostProcess/` · `Shaders/Private/TemporalSuperResolution/` & `PostProcessTonemap.usf` | TSR 11 阶段时域超分、自动与双边局部曝光、多级/FFT Bloom 与 ACES 2.0 色彩输出 | TSR Halton 抖动 + GCS/SMCS 感知空间 + Stubbe 四次重建核 + 薄几何检测与历史复活；64-bin 线性/指数混合曝光 + 32 层双边网格局部曝光；6 级高斯与 FFT Bloom；Filmic / ACES 1.3 vs ACES 2.0（Hellwig2022 CAM16 + Michaelis-Menten，源码核实无 AgX） | 驻留于 `Renderer/Private/PostProcess/`；消费 HDR 场景色、深度与运动矢量，由 `FRDGBuilder` 统一编排至 Swapchain 最终呈现 | [postprocess-tsr-aces2.md](./modules/postprocess-tsr-aces2.md) | [render-post](../modules/render-post.md) · [render-ngx](../modules/render-ngx.md) |
