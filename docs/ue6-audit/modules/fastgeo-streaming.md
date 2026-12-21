# `FastGeoStreaming` — 零 `UActorComponent` 静态几何容器与异步直写 `FScene` / Chaos 管线

[返回审计总览](../README.md) · [全景架构](../architecture.md) · [UE 模块索引](../modules.md) · [跨模块边界](../module-boundaries.md) · [本引擎对标与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相关模块: `WorldPartition`](./world-partition-hlod.md) · [`PCG`](./pcg.md) · [NRE 对标: `engine-world`](../../modules/engine-world.md) / [`engine-render-core`](../../modules/engine-render-core.md)

---

## 1. 模块定位与核心职责

`FastGeoStreaming`（位于 `Engine/Plugins/Experimental/FastGeoStreaming`）是 Unreal Engine 5.10 针对超大开放世界流送推出的里程碑式**去 `UObject` 化静态几何流送架构**。

* **架构层级**：Layer 1 世界流送与零 `UObject` 渲染/物理直写桥接层（上游对接 `WorldPartition` 烘焙管线与 `PCGFastGeoInterop` 运行时创建；下游在后台工作线程直接驱动 `FScene::AddPrimitive` 进入 `GPUScene` 以及 Chaos 异步静态刚体注册）。
* **核心设计动机**：
  1. **消除开放世界流送的 CPU 反序列化与 GC 墙**：传统 WorldPartition Cell 流送数千个静态 `AActor` / `UStaticMeshComponent` 时，磁盘读取早已不是瓶颈，真正的尖峰来自 `UObject` 分配、反射属性反序列化、GC 拓扑图膨胀以及主线程同步 `CreateRenderState`。
  2. **单容器锚点 + 内部纯 C++ 紧凑分列存储**：整个 `ULevel` Cell 仅保留一个 `UFastGeoContainer`（继承 `UAssetUserData`）作为 UObject 生命周期与资源引用锚点；内部全部图元（静态网格、ISM、蒙皮、ProceduralISM、贴花、三类局部光、HLOD）均降维为无 `UObject`、无 GC 追踪、以 `FFastGeoElementType` 轻量 RTTI 标识的纯 C++ 结构体簇 `FFastGeoComponentCluster`。
  3. **后台 `UE::Tasks::FPipe` 异步渲染代理提交与 PSO 门控**：在 Cooked 模式下（`FastGeo.AllowAsyncRenderWork = true`），脱离 Game Thread 在独立串行管道上以 `ETaskPriority::BackgroundHigh` 并发构造 `Nanite::FSceneProxy` / `FStaticMeshSceneProxy` 并直接调用 `Scene->AddPrimitive(&Desc)`，完整集成 `DelayUntilPSOPrecached` 与 `UseFallbackMaterialUntilPSOPrecached` 两种防着色器卡顿策略。
  4. **异步 Chaos 物理与代理反查**：实现 `IAsyncPhysicsStateProcessor` 异步构建静态 `FBodyInstance`，并借助单容器轻量代理 `AFastGeoSurrogateActor` + 位编码索引 `FFastGeoSurrogateBodyInstanceIndex` 保证 `FHitResult` / `FOverlapResult` 向下兼容。

---

## 2. 代码架构与真实文件布局

### 2.1 UE 5.10 真实源码目录树

```text
[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/
├── FastGeoStreaming.Build.cs                           # 模块依赖定义（无 Renderer 编译期耦合）
├── Public/
│   ├── FastGeoStreamingModule.h                        # 模块入口与全局开关 CVar
│   └── FastGeoWorldPartitionRuntimeCellTransformer.h   # Cook 期 Cell 剥离变换器与压缩阈值配置
├── Internal/
│   ├── FastGeoContainer.h                              # UFastGeoContainer (UAssetUserData + 异步物理接口)
│   ├── FastGeoComponentCluster.h                       # FFastGeoComponentCluster 9 类连续 TArray 存储
│   ├── FastGeoElementType.h / IFastGeoElement.h        # 零 UClass 轻量静态 RTTI 继承链与弱引用基类
│   ├── FastGeoWeakElement.h                            # FWeakFastGeoComponent 跨线程安全弱句柄
│   ├── FastGeoComponent.h                              # 纯 C++ 组件基类与代理状态机
│   ├── FastGeoPrimitiveComponent.h                     # IPrimitiveComponent 实现、内联 SceneInfoData 与 BodyInstance
│   ├── FastGeoMeshComponent.h                          # 网格组件公共材质覆写基类
│   ├── FastGeoStaticMeshComponent.h                    # 静态网格与 Nanite 资源访问封装
│   ├── FastGeoInstancedStaticMeshComponent.h           # 双精度/压缩 FTransform3f 双模实例存储
│   ├── FastGeoProceduralISMComponent.h                 # 供 PCGFastGeoInterop GPU 直写的程序化 ISM
│   ├── FastGeoSkinnedMeshComponent.h / InstancedSkinnedMeshComponent.h
│   ├── FastGeoDecalComponent.h / FastGeoLocalLightComponent.h / Rect|Spot|PointLightComponent.h
│   ├── FastGeoHLOD.h                                   # FFastGeoHLOD (继承 Cluster + IWorldPartitionHLODObject)
│   ├── FastGeoAsyncRenderStateJobQueue.h               # 基于 UE::Tasks::FPipe 的 5 类异步作业队列
│   ├── FastGeoWorldSubsystem.h                         # 关卡挂载钩子、帧时间片预算器与阻塞等待协调
│   ├── FastGeoDestroyRenderStateContext.h              # 渲染代理批量销毁上下文
│   ├── FastGeoPhysicsBodyInstanceOwner.h               # Chaos UserDefinedEntity 回调宿主
│   └── FastGeoSurrogateActor.h / Component.h / BodyInstanceIndex.h / ComponentDescriptor.h
└── Private/
    ├── FastGeoStreamingModule.cpp                      # IPrimitiveComponent/IStaticMeshComponent 接口注册
    ├── FastGeoWorldPartitionRuntimeCellTransformer.cpp # 白/黑名单过滤与源 Actor 销毁
    ├── FastGeoContainer.cpp                            # FAssetRemapArchive 序列化、并发任务与非渲染进程剔除
    ├── FastGeoAsyncRenderStateJobQueue.cpp             # OnAllLevelsChanged 门控与 FPipe 调度
    ├── FastGeoPrimitiveComponent.cpp                   # BuildSceneDesc / Scene->AddPrimitive / 异步物理
    ├── FastGeoStaticMeshComponent.cpp / FastGeoInstancedStaticMeshComponent.cpp
    └── FastGeoWorldSubsystem.cpp                       # 帧预算原子分配与生命周期管理
```

### 2.2 核心源文件与职责索引

| 源码路径 | 核心类 / 结构体 | 关键工程职责 |
| --- | --- | --- |
| `[UE5.10] .../Public/FastGeoWorldPartitionRuntimeCellTransformer.h` | `UFastGeoWorldPartitionRuntimeCellTransformer`、`UFastGeoTransformerSettings` | Cook/PIE 阶段过滤静态 Actor，抽取组件写入 `UFastGeoContainer` 并删除源 `AActor` |
| `[UE5.10] .../Internal/FastGeoContainer.h` | `UFastGeoContainer`、`FFastGeoAsyncContext`、`FFastGeoMaterialPostLoadInit`、`FFastGeoMaterialRelevanceInit` | 关卡级唯一 `UAssetUserData` 容器；GT 预热材质与缓存指针，协调渲染/PSO/物理三轨异步任务 |
| `[UE5.10] .../Internal/FastGeoComponentCluster.h` | `FFastGeoComponentCluster` | 按具体组件类型分列存放 9 条连续 `TArray`，通过编译期模板 `ForEachComponent` 零虚函数分发 |
| `[UE5.10] .../Internal/FastGeoPrimitiveComponent.h` | `FFastGeoPrimitiveComponent` | 实现 `IPrimitiveComponent`，内嵌 `FPrimitiveSceneInfoData`、`FBodyInstance` 与序列化 `FPrimitiveSceneProxyDesc` |
| `[UE5.10] .../Internal/FastGeoAsyncRenderStateJobQueue.h` | `FFastGeoAsyncRenderStateJobQueue`、`FJob`、`FJobSet` | 封装命名管道 `UE::Tasks::FPipe("FastGeoAsyncJobQueue")` 与 `OnAllLevelsChanged` 事件触发器 |
| `[UE5.10] .../Internal/FastGeoHLOD.h` | `FFastGeoHLOD` | 零 UObject HLOD 簇（`GetUObject() == nullptr`），直接实现 `IWorldPartitionHLODObject` 接入 5 帧预热 |
| `[UE5.10] .../Internal/FastGeoSurrogateBodyInstanceIndex.h` | `FFastGeoSurrogateBodyInstanceIndex` | 用 Bit 30 标记的代理刚体索引编码器，支撑物理命中无损反查回具体 FastGeo 刚体 |

### 2.3 核心数据结构与内存 / 位布局

#### (1) `FFastGeoComponentCluster` 9 类同构连续分列存储
每个簇直接内联 9 条 `TArray`（免除逐组件堆分配与 `UObject` 头部 56B+ 元数据开销）：
`StaticMeshComponents`、`InstancedStaticMeshComponents`、`SkinnedMeshComponents`、`InstancedSkinnedMeshComponents`、`ProceduralISMComponents`、`DecalComponents`、`RectLightComponents`、`SpotLightComponents`、`PointLightComponents`。

#### (2) `FFastGeoPrimitiveComponent` 紧凑位域与内联关键字段

| 字段类别 | 关键字段与布局 | 工程语义 |
| --- | --- | --- |
| **1 字节位域包** | `bIsVisible:1`、`bStaticWhenNotMoveable:1`、`bFillCollisionUnderneathForNavmesh:1`、`bRasterizeAsFilledConvexVolume:1`、`bCanEverAffectNavigation:1`、`bMultiBodyOverlap:1` | 6 个布尔状态压缩至单字节，序列化时用 `FArchive_Serialize_BitfieldBool` 紧凑落盘 |
| **渲染内联态** | `FPrimitiveSceneInfoData PrimitiveSceneData`、`FStaticMeshSceneProxyDesc`（子类持有）、`FCustomPrimitiveData` | `PrimitiveSceneId` 与 `SceneProxy` 指针原地存储，直接组装 `FPrimitiveSceneDesc` 喂给 `FScene::AddPrimitive` |
| **物理内联态** | `FBodyInstance BodyInstance`、`FFastGeoPhysicsBodyInstanceOwner BodyInstanceOwner`、`TOptional<FAsyncTermBodyPayload>` | 当 `SceneProxyDesc.bCollisionEnabled == false`（如 HLOD）时跳过 `BodyInstance` 序列化 |
| **代理状态机** | `EProxyCreationState { None, Creating, Created, Delayed }` + `bCreatedWithPSOFallbackMaterial` | 与 `FWriteScopeLock` 协同管理 PSO 延迟创建与材质回退重建 |

#### (3) `FFastGeoSurrogateBodyInstanceIndex`（32 位有符号整数位布局）

| 位区间 | 位宽 | 掩码 / 常量 | 语义说明 |
| --- | --- | --- | --- |
| `[0..29]` | 30 bit | `~BodyInstanceIndexEncodeBit` | 原始刚体序号 `RawIndex`（覆盖 $[0,\; 2^{30}-1]$） |
| `[30]` | 1 bit | `BodyInstanceIndexEncodeBit = 1 << 30` | 编码标记位：`1` 表示为 FastGeo 代理组件编码索引 |
| `[31]` | 1 bit | 符号位恒为 `0` | 保证所有有效编码值 $\ge 0$，与 `INDEX_NONE (-1)` 严格互斥 |

#### (4) `FFastGeoElementType`（16 字节零 `UClass` RTTI）
由单调递增 `uint32 ID`（无效哨兵 `0xFFFFFFFF`）与指向父类的 `const FFastGeoElementType* ParentType` 组成，`IsA(Other)` 沿链表递归比对，省去 UHT 反射注册与 `UClass` 查找开销。

---

## 3. 核心算法原理与数学公式

### 3.1 `EFastGeoInstanceStorageMode::Auto` 实例变换自适应压缩判据

在 `FFastGeoInstancedStaticMeshComponent::InitializePerInstanceSMData`（`FastGeoInstancedStaticMeshComponent.cpp:186-236`）中，为了将每个静态实例的变换从完整 FP64 `FMatrix`（`128` 字节）压缩至 FP32 `FTransform3f`（`48` 字节，内存降幅 $62.5\%$），烘焙期对簇内所有实例逐个构造 `CompressedTransform = FTransform3f(OrigTransform)` 并执行三项 $L_\infty$ 误差校验：

$$\left\|\mathbf{t}_{\text{orig}} - \mathbf{t}_{\text{fp32}}\right\|_\infty \le \varepsilon_p, \qquad \left\|\mathbf{q}_{\text{orig}} - \mathbf{q}_{\text{fp32}}\right\|_\infty \le \varepsilon_r, \qquad \left\|\mathbf{s}_{\text{orig}} - \mathbf{s}_{\text{fp32}}\right\|_\infty \le \varepsilon_s$$

源码默认阈值（`FFastGeoInstanceCompressionSettings`）：
* 位置误差上限 $\varepsilon_p = \texttt{PositionEpsilon} = 5 \times 10^{-2}\text{ cm} = 0.05\text{ cm}$；
* 旋转四元数分量上限 $\varepsilon_r = \texttt{RotationEpsilon} = 10^{-4}$；
* 缩放分量上限 $\varepsilon_s = \texttt{ScaleEpsilon} = 10^{-4}$。

只要单个组件内**任意一个**实例超出任一误差界，立即触发早退回退标志 `bUseHighPrecisionPerInstanceSMData = true`，释放低精度数组并保留完整 `HighPrecisionPerInstanceSMData`；全部通过则仅序列化 `LowPrecisionPerInstanceSMData`，兼顾大坐标/极端缩放精度与海量植被内存密度。

### 3.2 资产去重重映射归档（`FAssetRemapArchive`）

在 `UFastGeoContainer::Serialize` 中，容器并非在每个纯 C++ 组件内重复写入完整的 `UObject*` 引用表，而是先将整个容器引用的所有资产（`UStaticMesh`、`UMaterialInterface`、`URuntimeVirtualTexture`、`UPhysicalMaterial` 等）去重汇总至单个 `TArray<TObjectPtr<UObject>> UniqueAssets`（使 UObject GC 仅需扫描这一个数组），再用 `FAssetRemapArchive` 把所有组件内部的 `UObject*` 序列化为 32 位整数索引 `Index`，大幅压缩包体与反序列化随机访存。对于运行期动态创建的容器（如 `PCGFastGeoInterop` 调用 `UFastGeoContainer::CreateRuntime(..., bInCollectReferences = false)`），若调用方外部已持有资产强引用，可直接跳过序列化归档收集过程，实现零额外开销。

### 3.3 并发任务预算切分与多 Worker 扩展模型

后台创建渲染代理时，`UFastGeoContainer::OnCreateRenderState_Concurrent` 通过 `UFastGeoWorldSubsystem::RequestAsyncRenderStateTasksBudget_Concurrent` 申请当前帧剩余时间预算 $T_{\text{avail}}$（由 `FastGeo.AsyncRenderStateTask.TimeBudgetMS` 控制，`0` 表示无限制）与组件数量预算 $N_{\text{avail}}$（由 `FastGeo.AsyncRenderStateTask.MaxNumComponentsToProcess` 控制）：

$$N_{\text{batch}} = \min\left(N_{\text{remaining}},\; N_{\text{avail}}\right)$$

当 `FastGeo.AsyncRenderStateTask.ParallelWorkerCount > 1` 时，容器在单次作业内通过 `ParallelFor` 展开最多 $W$ 个并行工作线程同时构造代理并调用线程安全的 `FScene::AddPrimitive`；每处理完一批即检查超时与阻塞等待标志 `bIsInBlockingWait`，超预算则记录 `TotalNumProcessed` 断点并在下一帧无缝续传。

### 3.4 非渲染进程自动剥离（Dedicated Server 瘦身）

在 Cooked 非编辑器构建下，当 `FastGeo.StripRenderOnlyComponentsOnNonRenderingProcess = true` 且当前进程为无渲染服务器（Dedicated Server）时，`FFastGeoComponentCluster::StripRenderOnlyComponents()` 直接剔除既无碰撞（`!IsCollisionEnabled()`）又无导航贡献（`!IsNavigationRelevant()`）的纯视觉组件，显著压低服务端内存足迹。

---

## 4. 运行逻辑与执行流

### 4.1 烘焙期剥离 + 运行期三阶段异步渲染/物理注册全流程

1. **Cook / PIE 烘焙期**：`UFastGeoWorldPartitionRuntimeCellTransformer::Transform(ULevel*)` 遍历 Cell 关卡内所有 Actor，依据 `UFastGeoTransformerSettings` 的白/黑名单与静态移动性校验把合格静态组件转化为 `FFastGeoComponentCluster` 装入 `UFastGeoContainer`（同时可选为带碰撞组件分配 `FFastGeoSurrogateBodyInstanceIndex` 并生成单个 `AFastGeoSurrogateActor`），随后彻底销毁已完全转化的 `AActor` 与 `UActorComponent`。
2. **GT 轻量预热阶段（关卡加入世界或 `CreateRuntime`）**：
   * `FFastGeoMaterialPostLoadInit`：对所有引用材质调用 `ConditionalPostLoad`，确保清除 `RF_NeedPostLoad`；
   * `FFastGeoMaterialRelevanceInit`：预热 `UMaterialInterface::CachedRelevance`（含默认材质），使工作线程无需访问仅限 GT 的 `GameThreadShaderMap`；
   * `FFastGeoAsyncContext::Initialize`：缓存 `World`、`Scene`、`PhysicsScene`、`WorldSubsystem` 与原子 `TimeSeconds`；对 `UMeshPaintVirtualTexture` 预缓存 `CachedMeshPaintTextureResource`；
   * 调用 `FFastGeoAsyncRenderStateJobQueue::AddJob` 入队 `PrecachePSOs` / `CreateRenderState` 作业，并在 GT 执行对应 `On*Begin_GameThread` 钩子。
3. **跨关卡批处理放行与 `FPipe` 后台执行**：
   * `FFastGeoAsyncRenderStateJobQueue::Launch()` 将本帧 `PendingJobs` 打包进 `PipedJobs` 并推入串行管道 `UE::Tasks::FPipe("FastGeoAsyncJobQueue")`，前置依赖挂载为 `UE::Tasks::FTaskEvent IsReadyToRunAsyncTasksEvent`，优先级设为 `ETaskPriority::BackgroundHigh`。
   * 当引擎完成本帧关卡流送批变更并触发 `UWorld::OnAllLevelsChanged()` 时，`TriggerIsReadyToRunAsyncTasksEvent()` 统一放行管道任务（防止流送过程中多关卡未稳定就并发改写场景）。
   * 工作线程执行 `FFastGeoPrimitiveComponent::CreateRenderState` $\rightarrow$ `CreateSceneProxy`（`new Nanite::FSceneProxy` 或 `new FStaticMeshSceneProxy`） $\rightarrow$ `BuildSceneDesc()` $\rightarrow$ **`Scene->AddPrimitive(&Desc)`** 直写 `FScene` / `GPUScene`。
   * 若遇到未就绪 PSO：在 `DelayUntilPSOPrecached` 策略下标记 `EProxyCreationState::Delayed` 并挂起至 `PSODeferredPendingComponents`，待 PSO 编译完成回调 `OnComponentPSOPrecacheCompleted` 经 `DeferredCreateRenderState` 补建；在 `UseFallbackMaterialUntilPSOPrecached` 策略下先用回退材质立即创建代理，完成后经 `RecreateRenderState` 无缝替换真材质。
   * 若引擎进入 `BlockTillLevelStreamingCompleted` 阻塞等待，自动强制跳过 PSO 延迟与回退材质，立即调用 `WaitForAsyncTasksExecution()` 同步落盘。
4. **并行 Chaos 静态刚体创建**：`UFastGeoContainer` 经由 `IAsyncPhysicsStateProcessor` 接口：GT 侧 `OnAsyncCreatePhysicsStateBegin_GameThread` 调用 `BodyInstance.CachePhysicsCreationInputs(...)` 预取 `UBodySetup`；随后后台物理初始化线程并发调用 `BodyInstance.InitBody(...)` 并在 `Chaos::FPhysicsObject` 上绑定 `SetUserDefinedEntity(&BodyInstanceOwner)`；销毁时通过 `StartAsyncTermBody_GameThread()` + 后台 `FBodyInstance::AsyncTermBody()` 异步释放。

```mermaid
sequenceDiagram
  participant WP as WorldPartition / ULevel (GT)
  participant SUB as FastGeoWorldSubsystem & Container (GT)
  participant Q as FastGeoAsyncRenderStateJobQueue (FPipe)
  participant WT as Worker Threads (BackgroundHigh)
  participant FSC as FScene / GPUScene & Chaos

  WP->>SUB: OnAddLevelToWorldExtension / CreateRuntime()
  SUB->>SUB: MaterialPostLoad + CachedRelevance + AsyncContext Init
  SUB->>Q: AddJob(PrecachePSOs / CreateRenderState)
  SUB->>FSC: IAsyncPhysicsStateProcessor CachePhysicsCreationInputs (GT)
  WP->>Q: World OnAllLevelsChanged() 触发 IsReadyToRunAsyncTasksEvent
  Q->>WT: Pipe.Launch(NewJobs Execute, BackgroundHigh)
  WT->>WT: CreateStaticMeshSceneProxy (Nanite / StaticMesh)
  WT->>FSC: Scene AddPrimitive(&FPrimitiveSceneDesc) 直写 FScene/GPUScene
  WT->>FSC: OnAsyncCreatePhysicsState BodyInstance.InitBody() + SetUserDefinedEntity
  SUB->>Q: Tick() 检测 PipeTasks[i].IsCompleted()
  Q->>SUB: OnPostExecute_GameThread() 完成状态与 PSO 回调检查
```

### 4.2 渲染代理 PSO 门控状态机

```mermaid
stateDiagram-v2
  [*] --> None
  None --> Creating: CreateRenderState() (持有 FWriteScopeLock)
  Creating --> Created: CreateSceneProxy 成功并调用 Scene AddPrimitive(&Desc)
  Creating --> Delayed: Error == WaitingPSOs (DelayUntilPSOPrecached)
  Delayed --> Creating: OnComponentPSOPrecacheCompleted 触发 DeferredCreateRenderState
  Created --> Created: UseFallbackMaterial PSO就绪触发 RecreateRenderState 换真材质
  Created --> None: DestroyRenderState() 销毁 Proxy 并清空 SceneProxy
  Delayed --> None: DestroyRenderState() 取消延迟排队
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 模块依赖（`.Build.cs` 核实）

来自 `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/FastGeoStreaming.Build.cs`：

| 依赖类别 | 依赖模块列表 | 架构意义 |
| --- | --- | --- |
| `PrivateDependencyModuleNames` | `Core`、`CoreUObject`、`Engine`、`NavigationSystem`、`Chaos`、`PhysicsCore`、`RenderCore`、`RHI`、`TraceLog` | 仅依赖 `Engine` 的 `FSceneInterface` / `FPrimitiveSceneDesc` 抽象层与 `Chaos` 物理接口，**完全不依赖 `Renderer` 私有实现** |
| `PrivateDependencyModuleNames+` (Editor) | `UnrealEd` | 仅编辑器/Cook 期启用 `UFastGeoWorldPartitionRuntimeCellTransformer` |

### 5.2 跨线程与跨模块同步边界

| 边界 / 模块 | 同步契约与不变量 |
| --- | --- |
| **GT $\rightarrow$ WT 材质与上下文屏障** | 任何后台线程执行 `CreateRenderState` 前，GT 必须已完成 `FFastGeoMaterialPostLoadInit`（清 `RF_NeedPostLoad`）、`FFastGeoMaterialRelevanceInit`（预热 `CachedRelevance`）以及 `FFastGeoAsyncContext::Initialize`（缓存 `World`/`Scene`/`PhysicsScene` 指针，禁止工作线程查 Subsystem 表）。 |
| **`FPipe` 串行与并行边界** | `FFastGeoAsyncRenderStateJobQueue` 内部以单一 `UE::Tasks::FPipe` 保证同一世界的不同批次 `FJobSet` 严格 FIFO 顺序（杜绝先 Create 后 Destroy 倒序竞态），同时允许单个 `FJobSet` 内部按 `ParallelWorkerCount` 并行切块执行；`PipedJobs` 与 `PipeTasks` 必须保持等长对齐不变量。 |
| **前置流送依赖** | 模块运行时要求开启轻量流送资产管理器：`s.StreamableAssets.UseSimpleStreamableAssetManager=1`（见 `FastGeoWorldSubsystem.cpp:1057` 告警检查）。 |
| **对接 `WorldPartition` / `HLOD`** | `FFastGeoHLOD` 通过 `UWorldPartitionHLODRuntimeSubsystem::GetForEachHLODObjectInCellEvent()` 注册进 Cell 的 HLOD 列表，其 `GetUObject() == nullptr`，无缝享受 5 帧 Nanite/VT 预热交接。详见 [`world-partition-hlod.md`](./world-partition-hlod.md)。 |
| **对接 `PCGFastGeoInterop`** | PCG GPU Spawner 通过 `UFastGeoContainer::CreateRuntime(..., bInCollectReferences = false)` 动态注入 `FFastGeoProceduralISMComponent`，待后台注册完 `SceneProxy` 且获得 `InstanceSceneDataOffset != -1` 后由 GPU Compute Shader 直接填充实例矩阵。详见 [`pcg.md`](./pcg.md)。 |
| **对接 `NavigationSystem` & `Chaos`** | `FFastGeoPrimitiveComponent` 导出 `GetNavigationData` 给 NavMesh；物理碰撞体通过 `FFastGeoPhysicsBodyInstanceOwner` 响应 `IPhysicsBodyInstanceOwnerResolver`，当使用 `AFastGeoSurrogateActor` 时，`HitResult.Item` 编码为 Bit-30 标记的 `FFastGeoSurrogateBodyInstanceIndex` 反查原组件。 |
| **NRE 对应模块** | [`engine-world`](../../modules/engine-world.md)、[`engine-render-core`](../../modules/engine-render-core.md) — 本引擎基于 Rust ECS + 无 GC 架构，天然具备类似 `FastGeoComponentCluster` 的紧凑同构批加载与异步直写 GPU 场景缓冲的工程优势。 |

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 核实表

| CVar 名称 | 源码默认值 | 标志 / 适用环境 | 所属源文件 | 作用说明 |
| --- | --- | --- | --- | --- |
| `FastGeo.Enable` | `true` | `ECVF_ReadOnly` | `FastGeoStreamingModule.cpp` | 总开关，控制 PIE 与 Cook 期是否启用 FastGeo 管线 |
| `FastGeo.EnableTransformer` | `true` | Default | `FastGeoWorldPartitionRuntimeCellTransformer.cpp` | 控制 Cell 变换器是否将静态 Actor 剥离转化为 FastGeo |
| `FastGeo.AllowAsyncRenderWork` | `true` | `ECVF_ReadOnly`（**仅 Cooked**） | `FastGeoStreamingModule.cpp` | Cooked 下开启后台 `FPipe` 异步渲染状态构建；Editor/PIE 强制同步分帧 |
| `FastGeo.AsyncRenderStateTask.ParallelWorkerCount` | `1` | Default | `FastGeoContainer.cpp` | 单次创建渲染状态作业可展开的最大 `ParallelFor` 工作线程数 |
| `FastGeo.AsyncRenderStateTask.TimeBudgetMS` | `0.0f` | Default | `FastGeoWorldSubsystem.cpp` | 异步渲染状态任务单帧时间预算（ms，`0` 表示无限制） |
| `FastGeo.AsyncRenderStateTask.MaxNumComponentsToProcess` | `0` | Default | `FastGeoWorldSubsystem.cpp` | 单帧最多处理的 FastGeo 组件数量上限（`0` 表示无限制） |
| `FastGeo.SyncPSORecreateRenderState.TimeBudgetMS` | `0.0f` | Default | `FastGeoWorldSubsystem.cpp` | 同步模式下 PSO 完成后重建真实材质代理的每帧预算（ms） |
| `FastGeo.AllowSurrogateComponents` | `true` | `ECVF_ReadOnly` | `FastGeoWorldSubsystem.cpp` | 启动期开关，允许为物理命中生成并绑定 `AFastGeoSurrogateActor` |
| `FastGeo.StripRenderOnlyComponentsOnNonRenderingProcess` | `true` | `ECVF_ReadOnly`（**仅 Cooked**） | `FastGeoContainer.cpp` | Dedicated Server 等无渲染进程加载时自动剥离纯视觉组件 |
| `s.StreamableAssets.UseSimpleStreamableAssetManager` | 需设为 `1` | 外部 Engine 前置依赖 | `FastGeoWorldSubsystem.cpp` | FastGeo 依赖的轻量流送资产管理器前置条件 |

### 6.2 编译特性宏与关键源码锚点

* `UE_WITH_PSO_PRECACHING` + `!WITH_EDITOR`：启用完整的异步 `PrecachePSOs` / `DeferredCreateRenderState` / `RecreateRenderState` 三态 PSO 门控与回调安全网轮询（`CheckPSODeferredReadiness`）。
* `WITH_STATE_STREAM`：控制 `FPrimitiveSceneProxyDesc` 是否仍需携带 `UWorld*` 指针（见 `FastGeoPrimitiveComponent.cpp:280`），体现 FastGeo 与 `StateStream` 的演进衔接。
* **关键核实锚点**：
  * `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/Internal/FastGeoContainer.h`（`FFastGeoAsyncContext`、`FFastGeoMaterialRelevanceInit`、`UFastGeoContainer` L55–L300）
  * `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/Private/FastGeoAsyncRenderStateJobQueue.cpp`（`Launch`、`OnAllLevelsChanged`、`Tick` L11–L166）
  * `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/Private/FastGeoPrimitiveComponent.cpp`（`BuildSceneDesc`、`CreateRenderState`、`OnAsyncCreatePhysicsState` L304–L509）
  * `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/Private/FastGeoInstancedStaticMeshComponent.cpp`（`InitializePerInstanceSMData` 压缩判据 L186–L236）
  * `[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/Internal/FastGeoSurrogateBodyInstanceIndex.h`（Bit-30 编码 L8–L99）
