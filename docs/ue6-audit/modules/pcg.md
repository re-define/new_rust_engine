# `PCG`、`PCGCompute`、`PCGFastGeoInterop` & `PCGBiomeCore` — 分层时间片程序化图、GPU 计算核与零 UObject 直写

[返回审计总览](../README.md) · [全景架构](../architecture.md) · [UE 模块索引](../modules.md) · [跨模块边界](../module-boundaries.md) · [本引擎对标与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相关模块: `WorldPartition`](./world-partition-hlod.md) · [`FastGeoStreaming`](./fastgeo-streaming.md) · [NRE 对标: `engine-procgen`](../../modules/engine-procgen.md)

---

## 1. 模块定位与核心职责

`PCG`（Procedural Content Generation）在 Unreal Engine 5.10 / 6.0 中已从离线关卡布景工具进化为**集成了分层运行时流式生成（HiGen / RuntimeGen）、SoA 零拷贝点云数据模型、ComputeFramework GPU 异构图编译（`PCGCompute`）与零 `UObject` 直写 GPUScene（`PCGFastGeoInterop`）**的实时程序化基础设施。

* **架构层级**：Layer 1 世界程序化内容生成层（上游消费 `WorldPartition` 流送源与地形/体素/网格采样输入；下游通过三级复用 CPU ISM 或 `PCGFastGeoInterop` 异步直写 `FScene` / `GPUScene`）。
* **核心设计动机与 UE 5.10 演进**：
  1. **严格帧预算时间片 DAG 执行器（`FPCGGraphExecutor`）**：基于 2 级 CRC 缓存、编译期静态裁剪 + 64 位引脚失效掩码动态裁剪，在 `pcg.FrameTime = 5.0 ms` 预算下协调多线程工作池与主线程专属队列。
  2. **UE 5.10 点云 SoA + 写时继承革新（`UPCGPointArrayData`）**：在经典 AoS `UPCGPointData`（`TArray<FPCGPoint>`）之外，UE 5.10 推出基类 `UPCGBasePointData` 与 SoA 子类 `UPCGPointArrayData`——8 项原生点属性按需分配，未改动的属性列通过 `InheritedProperties` 位掩码**零拷贝共享父节点数组**。
  3. **多尺度嵌套网格按需生成（HiGen + RuntimeGen）**：将单一图按 `EPCGHiGenGrid` 拆分为 4 m – 2048 m 多尺度子图并以 `GridLinkage` 桥接，运行时按距离+视线方向归一化优先级流式生灭。
  4. **全显存驻留 GPU Compute 管线 + `PCGFastGeoInterop`**：将连续 GPU 兼容节点聚合成 `UPCGComputeGraph`（经 `ComputeFramework` 编译 HLSL 内核并绑定 DataInterface），配合 `PCGCompute` 低层 RDG 渲染器扩展与 `FPCGPrimitiveFactoryFastGeoPISMC`，实现**零 `AActor`、零 `UInstancedStaticMeshComponent`、零 CPU 实例回读**的实时海量植被/碎石生成。
  5. **`PCGBiomeCore` 源码核实**：在 UE 5.10 源码树中，`PCGBiomeCore`（`Version 0.2`, `IsExperimentalVersion: true`）为内容承载型插件（`CanContainContent: true`，依赖 `PCG` 与 `PCGGeometryScriptInterop`），其 C++ 模块仅含空壳 `IModuleInterface`；全部生态群落混合、优先级覆写与资产装配逻辑均构建于 PCG Graph 与 DataAsset 资产层。

---

## 2. 代码架构与真实文件布局

### 2.1 UE 5.10 真实源码目录树

```text
[UE5.10] Engine/Plugins/PCG/Source/
├── PCG/
│   ├── PCG.Build.cs                                    # 依赖 ComputeFramework / PCGCompute / Landscape / Renderer
│   ├── Public/
│   │   ├── PCGCommon.h                                 # EPCGHiGenGrid (2的幂次米级位标志 + Unbounded)
│   │   ├── PCGPoint.h                                  # FPCGPoint / EPCGPointProperties (14 种原生点属性)
│   │   ├── Data/
│   │   │   ├── PCGBasePointData.h / PCGPointData.h     # 抽象点云基类与传统 AoS 点云
│   │   │   └── PCGPointArrayData.h                     # UE 5.10 SoA + ParentData 零拷贝属性继承点云
│   │   ├── Metadata/PCGAttributePropertySelector.h     # @Last / @Source / $Property / @Domain 统一选择器
│   │   ├── Grid/PCGGridDescriptor.h                    # {GridSize, 2D, Runtime, DataLayers, HLOD} CRC 描述符
│   │   ├── RuntimeGen/                                 # RuntimeGen 调度器与生成源接口
│   │   └── Compute/
│   │       ├── PCGComputeCommon.h / PCGComputeKernel.h # UPCGComputeKernel (继承 UComputeKernel) 与参数覆写
│   │       ├── Data/PCGProxyForGPUData.h / RawBufferData.h
│   │       ├── DataInterfaces/PCGComputeDataInterface.h
│   │       └── PrimitiveFactories/IPCGRuntimePrimitiveFactory.h
│   └── Private/
│       ├── Graph/
│       │   ├── PCGGraphCompiler.cpp                    # 静态展平、HiGen 切分与 CNF 引脚静态裁剪
│       │   ├── PCGGraphCompilerGPU.cpp                 # 连续 GPU 节点聚类、UPCGComputeGraph 与 GridLinkage 透传
│       │   ├── PCGGraphExecutor.h / .cpp               # 帧预算 DAG 调度器、两级缓存与动态 64 位引脚裁剪
│       │   ├── PCGPinDependencyExpression.h / .cpp     # 引脚存活 CNF 布尔表达式
│       │   └── PCGGraphCache.h / PCGGraphPerExecutionCache.cpp
│       ├── Elements/
│       │   ├── PCGSurfaceSampler.cpp                   # 保宽高比网格抖动与世界整数坐标确定性采样
│       │   ├── PCGDensityFilter.cpp / PCGDensityRemapElement.cpp / PCGNormalToDensity.cpp
│       │   └── PCGStaticMeshSpawner.cpp / PCGStaticMeshSpawnerKernel.cpp  # CPU 三级复用与双 Kernel GPU 生成
│       └── RuntimeGen/
│           ├── PCGRuntimeGenScheduler.cpp              # 池化分区、流送查询联动与 RVT 预热
│           └── SchedulingPolicies/PCGSchedulingPolicyDistanceAndDirection.cpp
├── PCGCompute/                                         # RDG 底层计算着色器模块 (直连 Renderer/Private)
│   ├── PCGCompute.Build.cs
│   ├── Internal/
│   │   ├── PCGSceneWriterCS.h / PCGGrassMapUnpackerCS.h
│   │   ├── PCGRayTrace.h / PCGRayTracingUVCacheUtils.h
│   │   └── PCGDilate.h / PCGTextureCopy.h / PCGTextureDownsample.h / PCGUnwrapMesh.h
│   └── Public/PCGTextureReadback.h

[UE5.10] Engine/Plugins/Experimental/PCGInterops/PCGFastGeoInterop/Source/PCGFastGeoInterop/
├── PCGFastGeoInterop.Build.cs
└── Private/
    ├── Components/PCGManagedFastGeoContainer.h / .cpp  # 托管运行时 UFastGeoContainer 生命周期
    └── Compute/PrimitiveFactories/PCGPrimitiveFactoryFastGeoPISMC.h / .cpp  # FastGeo PISMC 零 UObject 工厂

[UE5.10] Engine/Plugins/Experimental/PCGBiomeCore/
├── PCGBiomeCore.uplugin                                # Experimental 内容插件 (依赖 PCG + PCGGeometryScriptInterop)
└── Source/PCGBiomeCore/Private/PCGBiomeCore.cpp        # 空模块壳 (逻辑完全在资产/图层面)
```

### 2.2 核心源文件与职责索引

| 源码路径 | 核心类 / 结构体 | 关键工程职责 |
| --- | --- | --- |
| `[UE5.10] .../PCG/Private/Graph/PCGGraphExecutor.h/.cpp` | `FPCGGraphExecutor`、`FCachedResult`、`FPCGPerExecutionCache` | 帧预算 DAG 调度、工作线程/主线程分流、取消级联与两级 CRC 缓存 |
| `[UE5.10] .../PCG/Private/Graph/PCGGraphCompiler.cpp` | `FPCGGraphCompiler`、`FPCGPinDependencyExpression` | 子图静态展平、HiGen 跨尺度 `GridLinkage` 插桩与静态/动态引脚裁剪 |
| `[UE5.10] .../PCG/Private/Graph/PCGGraphCompilerGPU.cpp` | `UPCGComputeGraph`、`FPCGKernelEdge` | 将连续 GPU 节点聚合成 `UPCGComputeGraph`，校验 Kernel 引脚拓扑与 GPU 代理透传 |
| `[UE5.10] .../PCG/Public/Data/PCGPointArrayData.h` | `UPCGPointArrayData`、`UPCGBasePointData` | SoA 8 列懒分配点云与 `ParentData` 零拷贝属性继承 |
| `[UE5.10] .../PCG/Public/Metadata/PCGAttributePropertySelector.h` | `FPCGAttributePropertySelector` | 统一寻址 `@Domain`、`Attribute`、`$Property`（点属性/额外属性）与 `.x/.y` 分量访问器 |
| `[UE5.10] .../PCG/Public/Compute/PCGComputeKernel.h` | `UPCGComputeKernel`、`FPCGKernelOverridableParam` | 继承 `UComputeKernel`，生成 HLSL 源码并绑定 `UPCGComputeDataInterface` |
| `[UE5.10] .../PCGFastGeoInterop/.../PCGPrimitiveFactoryFastGeoPISMC.cpp` | `FPCGPrimitiveFactoryFastGeoPISMC`、`UPCGManagedFastGeoContainer` | 创建运行时 `UFastGeoContainer` + `FFastGeoProceduralISMComponent` 并等待 GPUScene 槽位就绪 |

### 2.3 核心数据结构与内存 / 位布局

#### (1) `FPCGPoint` 与 `UPCGPointArrayData` 8 项原生属性列

| 属性枚举 (`EPCGPointProperties`) | 底层类型 | 默认值 | `UPCGPointArrayData` 继承/分配特性 |
| --- | --- | --- | --- |
| `Transform`（含 `Position`/`Rotation`/`Scale`） | `FTransform` | 单位变换 | 按需分配独立列；未修改时置位 `InheritedProperties` 零拷贝指向 `ParentData` |
| `Density` | `float` | `1.0f` | 标量密度值，参与曼哈顿密度场与滤波重映射 |
| `BoundsMin` / `BoundsMax` | `FVector` × 2 | `(-1,-1,-1)` / `(+1,+1,+1)` | 定义局部空间体积包围盒（推导 `Extents` / `LocalCenter` / `LocalSize`） |
| `Color` | `FVector4` | `(1,1,1,1)` | RGBA 四通道颜色属性 |
| `Steepness` | `float` | `0.5f` | $\in [0, 1]$，控制连续曼哈顿密度势场软边宽度（$1$ 为硬盒，$0$ 为 $2\times$ 线性衰减） |
| `Seed` | `int32` | `0` | 逐点确定性随机种子 |
| `MetadataEntry` | `int64` | `-1` | 指向 `UPCGMetadata` 稀疏属性表行索引（`-1` 表示无自定义元数据覆写） |

#### (2) `EPCGHiGenGrid` 与 `FPCGRuntimeGenerationRadii`
* **`EPCGHiGenGrid`**（32 位位标志）：值为 2 的幂次米级枚举（`Grid4 = 4` $\to$ 400 cm 至常规暴露 `Grid2048` $\to$ 204,800 cm，枚举上限 `Grid4194304`），换算 `GridToGridSize = Grid * 100`；最高位 `Unbounded = 1u << 31` 表示无界全局域。
* **`FPCGRuntimeGenerationRadii`**：按画质等级 `FPerQualityLevelFloat` 存储每级网格生成半径，默认 `DefaultGenerationRadiusMultiplier = 2.0`（即 `2 * GridSize`），带清理滞回系数 `CleanupRadiusScalar = 1.1`；池化分区 `BasePoolSize = 100`，默认并发生成组件上限 `NumGeneratingComponents = 16`。
* **动态引脚裁剪**：每个任务的 `FPCGDataCollection` 携带 **64 位 `InactiveOutputPinBitmask`**，沿 `FPCGPinDependencyExpression`（上游引脚 ID 析取项的合取式 CNF）向下游级联剪除无效分支任务。

---

## 3. 核心算法原理与数学公式

### 3.1 保宽高比表面采样与世界整数坐标确定性哈希（`PCGSurfaceSampler`）

给定每平方米目标点数 $P = \texttt{PointsPerSquaredMeter}$ 与点半尺寸 $\mathbf{e} = (e_x, e_y, e_z)$，算法先按单点目标面积 $A_{\text{pt}} = 10000 / P\text{ cm}^2$ 构造保宽高比采样格网，再于格内划出不重叠的松散抖动内盒（$L = \text{clamp}(\text{Looseness}, 0, 1)$）：

$$c_{\min} = 2\min(e_x, e_y), \qquad c_{\max} = 2\max(e_x, e_y), \qquad B = \sqrt{\frac{A_{\text{pt}}}{c_{\max} / c_{\min}}}$$

$$\text{CellSize}_{xy} = \max\left(2 e_{xy},\;\; B \cdot \frac{2 e_{xy}}{c_{\min}}\right), \qquad \text{CellRemainder} = \text{CellSize} - 2\mathbf{e}$$

$$\text{InnerCellSize} = \text{CellRemainder} \cdot L, \qquad \text{InnerCellOffset} = \frac{1 - L}{2}\text{CellRemainder}$$

对每个世界空间绝对整数网格坐标 $(i_x, i_y)$，调用 `PCGHelpers::ComputeSeed(Seed, ix, iy)` 计算确定性种子（生成前先验证 `sizeof(FPCGPoint) * CellCount < 0.8 * min(AvailPhys, AvailVirt)` 防止内存爆仓）：

$$\text{Seed}(A, B, C) = (A \cdot 196314165\text{U} + 907633515\text{U}) \oplus (B \cdot 73148459\text{U} + 453816763\text{U}) \oplus (C \cdot 34731343\text{U} + 453816743\text{U})$$

因为随机流仅绑定于绝对网格索引 $(i_x, i_y)$，**无论 HiGen 或 WorldPartition 如何切分区域，任意共享边界两侧采样结果保持比特级一致，彻底消除分块接缝**。

### 3.2 `Steepness` 连续曼哈顿密度场与滤波算子

每个点的有效密度影响范围随陡峭度 $s \in [0, 1]$ 缩放为 $(2 - s) \cdot [\text{BoundsMin}, \text{BoundsMax}]$。对任意查询点 $\mathbf{p}$，经逆变换得到归一化局部坐标 $\mathbf{u} = (\text{InvTransform}(\mathbf{p}) - \text{LocalCenter}) / \text{Extents}$；仅当三轴均满足 $u_i \in (s - 2,\; 2 - s]$ 时有贡献，逐轴线性衰减斜率与总密度场为：

$$r_i = \frac{\max\left(0,\; |u_i| - s\right)}{\max\left(2 - 2s,\; \epsilon\right)}, \qquad \rho(\mathbf{p}) = \sum_{k} D_k \prod_{i \in \{x,y,z\}} \left(1 - r_{k,i}\right)$$

* 点查询通过 `PCGPointOctree` 聚合，属性插值权重采用 `InverseEuclidianDistance` $= 1 - \|\mathbf{r}\|_2$；体查询采用 `VolumeOverlap` 重叠体积比并在总贡献 $> 1$ 时归一化。
* **密度重映射（`PCGDensityRemap`）与法线映射（`PCGNormalToDensity`）**：

$$\rho' = \text{clamp}\left(\frac{\text{OutMax} - \text{OutMin}}{\text{InMax} - \text{InMin}}(\rho - \text{InMin}) + \text{OutMin},\; 0,\; 1\right)$$

$$\rho_{\text{norm}} = \text{clamp}\left(\left\langle \hat{\mathbf{u}}_{\text{point}},\; \hat{\mathbf{n}} \right\rangle + \text{Offset},\; 0,\; 1\right)^{\frac{1}{\max(10^{-4},\;\text{Strength})}}$$

### 3.3 RuntimeGen 距离与视线方向综合优先级及视锥滞回

在 `UPCGSchedulingPolicyDistanceAndDirection::CalculatePriority` 中，若生成源已在单元包围盒内部则直接返回 `1.0`；否则令 $\mathbf{v} = \text{ClosestPoint}(\text{Bounds}, \mathbf{p}_{\text{src}}) - \mathbf{p}_{\text{src}}$（2D 网格置 $v_z = 0$），按单元尺寸归一化距离 $\text{DistInCells} = \|\mathbf{v}\|_2 / \max(\text{Size}_x, \text{Size}_y)$：

$$P_{\text{dist}} = \frac{1}{\max\left(\text{DistInCells},\; 1.0\right)}, \qquad P_{\text{dir}} = w_{\text{dir}} \cdot \left(0.5 + 0.5\left\langle \hat{\mathbf{v}},\; \hat{\mathbf{d}}_{\text{src}} \right\rangle\right)$$

$$P = \frac{P_{\text{dist}} + P_{\text{dir}}}{1 + w_{\text{dir}}} \in [0, 1]$$

视锥生成与清理滞回门控：生成测试检查 `ViewFrustum.IntersectBox(Center, Extents * GenerateBoundsModifier)`，清理测试则强制扩大缓冲带 `Extents * max(GenerateBoundsModifier + 0.1, CleanupBoundsModifier)`，配合 `CleanupRadiusScalar = 1.1` 彻底消除转头或临界距离处的反复生灭抖动。

### 3.4 GPU 双 Kernel 实例分析与空间剔除网格规范化

`UPCGStaticMeshSpawnerSettings::CreateKernels` 编译两阶段 GPU Compute 流水线：
1. **`UPCGSMSpawnerAnalysisKernel`**：GPU 并行统计各静态网格总实例数以及每个空间剔除单元内的实例计数，其中剔除网格粒度规范化为 2 的幂次：
   $$\text{CullGridSize} = \text{RoundUpToPowerOfTwo}\left(\max(\text{InGridSize},\; 64)\right)$$
2. **`UPCGStaticMeshSpawnerKernel`**：通过 `UPCGInstanceDataInterface` 将实例变换直接写入 `GPUScene` 实例缓冲区对应偏移区间。

---

## 4. 运行逻辑与执行流

### 4.1 图编译、HiGen 多尺度切分与时间片 DAG 执行流

1. **图编译（`FPCGGraphCompiler` + `FPCGGraphCompilerGPU`）**：
   * 展平非动态、非递归子图；按节点 `EPCGHiGenGrid` 归属切分出多张尺度子图，并在跨尺度边插桩 `GridLinkage` 桥接任务。
   * 对常量分支化简 `FPCGPinDependencyExpression` 执行静态裁剪（`pcg.GraphExecution.TaskStaticCulling`）。
   * 当 `pcg.GraphExecution.GPU.Enable = true` 时，识别连续 GPU 兼容节点子集，调用各节点 `CreateKernels()` 汇总 HLSL 源码与 `UPCGComputeDataInterface`，编译为单个 `UPCGComputeGraph` 批节点；开启 `pcg.Graph.GPU.PassGPUDataThroughGridLinks = true` 后，跨尺度链接透传 `UPCGProxyForGPUData`，数据**全程驻留显存，免除回读 CPU**。
2. **帧预算时间片调度（`FPCGGraphExecutor::Execute`）**：
   * 每帧读取 `GetTickBudgetInSeconds()`（运行时默认 `pcg.FrameTime = 5.0 ms`）。
   * 线程安全节点在 `MaxExecutingThreads`（默认 `min(8, 30% * 90% * NumCores)`）与 `MaxProcessingTasks = 4096` 上限内，以 `UE::Tasks::Launch` 并发派发至工作线程；仅限主线程的节点（如修改 Actor/UObject/创建 FastGeoContainer）落入 `ActiveTasksGameThreadOnly` 串行推进。
   * 节点完成时若输出置位 `InactiveOutputPinBitmask`，`CullInactiveDownstreamNodes` 立即级联取消下游无用分支；输出结果按 CRC 写入全局 `FPCGGraphCache` 与 `FPCGPerExecutionCache`。

```mermaid
flowchart TB
  subgraph COMP["图编译与异构打包 (FPCGGraphCompiler)"]
    GRAPH["UPCGGraph 输入图"]
    FLAT["静态展平子图 + HiGen 尺度切分\n(插桩 GridLinkage 跨尺桥梁)"]
    SCULL["CNF 引脚静态裁剪"]
    GPUC["FPCGGraphCompilerGPU\n聚类连续 GPU 节点 -> UPCGComputeGraph (HLSL + DI)"]
  end

  subgraph EXEC["FPCGGraphExecutor 时间片 DAG 调度 (5.0ms 预算)"]
    SCHED["ProcessScheduledTasks / ExecuteScheduling"]
    WT["LowLevelTasks 工作线程 (Max 8 并发)\n纯数据 CPU 算子 + SoA UPCGPointArrayData"]
    GT["GameThread 专属队列\nUObject/世界修改 + 三级 ISM 复用 / FastGeo CreateRuntime"]
    RT["ComputeFramework / RDG (Render Thread)\nUPCGComputeGraph 派发 + ProxyForGPUData 常驻显存"]
    DCULL["64位 InactiveOutputPinBitmask\n运行期动态裁剪下游节点"]
  end

  GRAPH --> FLAT --> SCULL --> GPUC --> SCHED
  SCHED --> WT
  SCHED --> GT
  SCHED --> RT
  WT --> DCULL --> SCHED
  GT --> DCULL
  RT -->|"GPU 完成回调唤醒"| SCHED
```

### 4.2 `PCGFastGeoInterop` GPU 零 UObject 直写 GPUScene 握手时序

```mermaid
sequenceDiagram
  participant RG as FPCGRuntimeGenScheduler (GT)
  participant EXEC as FPCGGraphExecutor (GT/WT)
  participant FG as FastGeoPISMC Factory & FastGeo (GT-FPipe)
  participant FSC as FScene / GPUScene (RT)
  participant GPU as RDG GPU Compute (Analysis + Spawner)

  RG->>RG: WorldPartition Cell 就绪 + 距离方向优先级排序
  RG->>EXEC: 调度 HiGen Cell 的 UPCGComputeGraph
  EXEC->>GPU: Kernel 1 UPCGSMSpawnerAnalysisKernel (统计实例数 & 空间剔除格)
  GPU-->>EXEC: 轻量计数元信息就绪
  EXEC->>FG: FPCGPrimitiveFactoryFastGeoPISMC Create()
  FG->>FG: UFastGeoContainer CreateRuntime(bCollectReferences=false) 构建 PISMC + SpatialHashes
  FG->>FSC: FastGeo FPipe 后台线程异步 Scene AddPrimitive(&Desc)
  FSC->>FSC: 分配 FPrimitiveSceneInfo 与 GPUScene InstanceSceneDataOffset
  EXEC->>FG: 轮询 IsRenderStateCreated() bFastGeoRegistered && Offset != -1
  FG-->>EXEC: 就绪屏障通过
  EXEC->>GPU: Kernel 2 UPCGStaticMeshSpawnerKernel 经 InstanceDataInterface 直写 GPUScene 偏移槽
  Note over FG,GPU: 全链路 0 AActor / 0 UInstancedStaticMeshComponent / 0 CPU 实例回读
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 模块依赖（`.Build.cs` 核实）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames` |
| --- | --- | --- |
| **`PCG`**（`Engine/Plugins/PCG/Source/PCG/PCG.Build.cs`） | `ComputeFramework`、`Core`、`CoreUObject`、`DeveloperSettings`、`Engine`、`Foliage`、`GeometryAlgorithms`、`GeometryCore`、`GeometryFramework`、`Landscape`、`PhysicsCore`、`Projects`、`RenderCore`、`RHI` | `NavigationSystem`、`PCGCompute`、`Renderer`、`Voronoi`、`Json`；Editor 下追加 `UnrealEd`、`Settings`、`SourceControl`、`InteractiveToolsFramework`、`DataHierarchyEditor` |
| **`PCGCompute`**（`Engine/Plugins/PCG/Source/PCGCompute/PCGCompute.Build.cs`） | `Core`、`CoreUObject`、`Projects`、`RHI`、`RenderCore`、`Renderer` | `Engine`（含 `Renderer/Private` 私有头路径，用于 `PCGSceneWriterCS` / `PCGRayTrace` 等 RDG 扩展） |
| **`PCGFastGeoInterop`**（`.../PCGFastGeoInterop.Build.cs`） | `Core`、`CoreUObject`、`Engine` | `FastGeoStreaming`、`PCG` |

### 5.2 跨线程与跨模块同步边界

| 交互边界 | 同步机制与契约不变量 |
| --- | --- |
| **`FPCGGraphExecutor` 内部锁序** | 严格遵循固定锁序层次（如 `ScheduleLock` $\rightarrow$ `LiveTasksLock`），杜绝多线程 `Schedule` / `Cancel` / `QueueNextTasks` 交叉死锁；工作线程产出的新 `UObject` 在提交前统一经 `PCGGraphExecutor::ClearAsyncFlags` 清理 `RF_Async`，确保 GC 安全。 |
| **PCG $\leftrightarrow$ `WorldPartition`** | 通过 `UPCGGenSourceWPStreamingSource` 共享世界流送源；开启 `pcg.RuntimeGeneration.EnableWorldStreamingQueries = true` 时，调度器等待底层 WorldPartition Cell 流送就绪再执行本地生成，防止植被/碎石悬空；配合 `pcg.VirtualTexturePriming.Enable` 预热地表 RVT。详见 [`world-partition-hlod.md`](./world-partition-hlod.md)。 |
| **PCG $\leftrightarrow$ `FastGeoStreaming` / `GPUScene`** | 异步创建握手以 `IsRenderStateCreated()` 为硬屏障：必须同时满足 `*bFastGeoRegistered == true`（`UFastGeoContainer` 完成后台注册）且每个 `SceneProxy->GetPrimitiveSceneInfo()->GetInstanceSceneDataOffset() != -1`，才放行 `UPCGStaticMeshSpawnerKernel` 写入 GPUScene 显存槽位。详见 [`fastgeo-streaming.md`](./fastgeo-streaming.md)。 |
| **NRE 对应模块** | [`engine-procgen`](../../modules/engine-procgen.md) — 对标本引擎的程序化生成模块，可直接吸收 SoA 写时继承点云、世界整数坐标确定性采样、HiGen 视锥滞回调度与 GPU Compute 直写实例化缓冲架构。 |

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 核实表

| CVar 名称 | 源码默认值 | 所属源文件 | 作用说明 |
| --- | --- | --- | --- |
| `pcg.FrameTime` | `5.0f`（ms） | `PCGGraphExecutor.cpp` | 运行时 `FPCGGraphExecutor` 单帧时间片总预算 |
| `pcg.GraphMultithreading` | `true` | `PCGGraphExecutor.cpp` | 允许图执行器并发派发多个无依赖任务至工作线程 |
| `pcg.Runtime.MaxProcessingTasks` | `4096` | `PCGGraphExecutor.cpp` | 运行时允许同时在途的异步 PCG 任务数量上限 |
| `pcg.Runtime.MaxPercentageOfThreadsToUse` | `0.9f` | `PCGGraphExecutor.cpp` | PCG 异步处理可占用的总线程池比例上限 |
| `pcg.Runtime.MaxPercentageOfExecutingThreads` / `MaxExecutingThreads` | `0.3f` / `8` | `PCGGraphExecutor.cpp` | 图调度并发执行线程占比及硬上限（默认 8 线程） |
| `pcg.Runtime.EnablePostExecuteConsumerThread` | `false` | `PCGGraphExecutor.cpp` | 是否启用独立单消费者线程集中处理 PostExecute 与后继派发（预算 `5.0 ms`） |
| `pcg.GraphExecution.TaskStaticCulling` | `true` | `PCGGraphCompiler.cpp` | 编译期基于 `FPCGPinDependencyExpression` 静态裁剪不可达任务 |
| `pcg.GraphExecution.GPU.Enable` | `true` | `PCGGraphCompiler.cpp` | 启用 `UPCGComputeGraph` GPU 节点聚类与 ComputeFramework 异构执行 |
| `pcg.RuntimeGeneration.Enable` | `true` | `PCGRuntimeGenScheduler.cpp` | 启用 HiGen / RuntimeGen 动态流式生成调度器 |
| `pcg.RuntimeGeneration.NumGeneratingComponents` | `16` | `PCGRuntimeGenScheduler.cpp` | 同一时刻允许并行生成中的 RuntimeGen 分区组件数上限 |
| `pcg.RuntimeGeneration.BasePoolSize` | `100` | `PCGRuntimeGenScheduler.cpp` | 池化分区 Actor / 执行源基础预分配池大小 |
| `pcg.RuntimeGeneration.EnableWorldStreamingQueries` | `true` | `PCGRuntimeGenScheduler.cpp` | 生成前查询 WorldPartition Cell 加载完成度，避免悬空采样 |
| `pcg.ISM.AllowReuse` | `true` | `PCGStaticMeshSpawner.cpp` | 启用 CPU ISM 三级复用（全复用 / 部分复用 / 组件复用） |

### 6.2 编译特性宏与关键源码锚点

* `PCG_GPU_KERNEL_PROFILING`（`PCGComputeKernel.h:34`）：配合 `EPCGComputeKernelFlags::RepeatDispatchForProfiling` 支持逐帧重复派发指定 ComputeGraph 以供 RenderDoc / GPU Profiler 采样。
* `WITH_EDITOR`：HLSL 内核源码组装（`UPCGComputeKernel::GetCookedSource`）与 `FPCGGraphCompilerGPU` 图编译校验均在编辑器/Cook 期完成，运行时直接消费预编译 `UPCGComputeGraph` 资产与着色器字节码。
* **关键核实锚点**：
  * `[UE5.10] Engine/Plugins/PCG/Source/PCG/Private/Graph/PCGGraphExecutor.cpp`（帧预算与线程配比 CVar L49–L120）
  * `[UE5.10] Engine/Plugins/PCG/Source/PCG/Public/Data/PCGPointArrayData.h`（SoA + `InheritedProperties` 零拷贝继承 L13–L120）
  * `[UE5.10] Engine/Plugins/PCG/Source/PCG/Public/Metadata/PCGAttributePropertySelector.h`（统一属性/域选择器 L14–L179）
  * `[UE5.10] Engine/Plugins/PCG/Source/PCG/Public/Compute/PCGComputeKernel.h` & `Private/Graph/PCGGraphCompilerGPU.cpp`（HLSL 编译与引脚验证）
  * `[UE5.10] Engine/Plugins/Experimental/PCGInterops/PCGFastGeoInterop/Source/PCGFastGeoInterop/Private/Compute/PrimitiveFactories/PCGPrimitiveFactoryFastGeoPISMC.cpp`（`IsRenderStateCreated` 与 `CreateRuntime` L18–L180）
  * `[UE5.10] Engine/Plugins/Experimental/PCGBiomeCore/PCGBiomeCore.uplugin`（纯内容壳插件核实 L1–L35）
