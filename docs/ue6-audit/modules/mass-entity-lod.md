# `MassEntity` & `MassLOD` — 128 KiB SoA 分块 ECS 内核、冲突着色调度与 250 桶变帧率 LOD

[返回审计总览](../README.md) · [全景架构](../architecture.md) · [UE 模块索引](../modules.md) · [跨模块边界](../module-boundaries.md) · [本引擎对标与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相关模块: `MassCrowd` & `ZoneGraph`](./mass-crowd-zonegraph.md) · [`WorldPartition`](./world-partition-hlod.md) · [NRE 对标: `engine-world`](../../modules/engine-world.md) / [`engine-runtime`](../../modules/engine-runtime.md)

---

## 1. 模块定位与核心职责

`MassEntity`（`Engine/Source/Runtime/MassEntity` + `MassCore`）与 `MassLOD`（`Engine/Plugins/Runtime/MassGameplay/Source/MassLOD`）是 Unreal Engine 5.10 / 6.0 面向十万级实体、大规模城市人群与高频模拟打造的**面向数据（DOD / Archetype ECS）核心计算引擎与分级降频子系统**。

* **架构层级**：Layer 1 实体数据内核与并行仿真调度层（位于 `Core` 任务线程池之上，为 `MassCrowd`、`MassZoneGraphNavigation`、`MassSmartObjects`、`MassRepresentation` 与 `UAFMass` 提供统一的内存布局与 DAG 调度底座）。
* **核心设计动机与 UE 5.10 演进**：
  1. **128 KiB 缓存友好 SoA 分块（`FMassArchetypeChunk`）**：按组件组合签名（Archetype）将相同结构的实体聚合至连续 128 KiB 块内，每种 `FMassFragment` 紧致排布为连续数组，彻底消除 `AActor`/`UObject` 指针追逐与虚函数分发。
  2. **UE 5.10 双项关键内核革新**：
     * **`SparseElements`（`UE::Mass::FChunkSparseElements`）**：在 Chunk 级维护稀疏存在位图与外部存储 `FSparseElementsStorage`，允许高频瞬态状态附加/移除而**彻底规避昂贵的 Archetype 整实体迁移**。
     * **`FProcessingQueue` + 64 位 `ActiveContentionMask` 动态分块着色**：取代粗粒度整处理器串行锁，让存在理论数据冲突的两个查询在不同 Chunk 上并发推进，仅在碰撞到同一 Chunk 的同一颜色位时轻量延后重试。
  3. **延迟结构变更（`FMassCommandBuffer`）**：迭代 Chunk 期间禁止直接改写 Archetype 拓扑；所有增删 Fragment/Tag、销毁实体与迁移操作按线程隔离入队并按类型批合并，在阶段同步点集中冲刷。
  4. **计数封顶 + 变帧率 LOD（`MassLOD`）**：在密集人群场景下用 250 桶直方图动态收缩 LOD 距离上限保证预算绝对可控，再配合 10% 距离滞回与 Chunk 级 $\pm 10\%$ 随机抖动变帧率控制，避免边界跳变与同帧共振尖峰。

---

## 2. 代码架构与真实文件布局

### 2.1 UE 5.10 真实源码目录树

```text
[UE5.10] Engine/Source/Runtime/Mass/MassCore/Public/Mass/
└── EntityHandle.h                              # FMassEntityHandle (alignas(8), Index + SerialNumber)

[UE5.10] Engine/Source/Runtime/MassEntity/
├── MassEntity.Build.cs                         # 运行时核心模块依赖
├── Internal/
│   └── MassArchetypeData.h                     # FMassArchetypeChunk / FChunkSparseElements / ActiveContentionMask
├── Public/
│   ├── MassEntitySettings.h                    # ChunkMemorySize = 128 KiB 与 6 阶段配置
│   ├── MassEntityManager.h                     # 实体生命周期、Archetype 注册表与 ProcessingScope
│   ├── MassEntityQuery.h                       # 片段/标签/ChunkFilter 查询构建与并行执行入口
│   ├── MassProcessingTypes.h                   # EProcessorExecutionFlags / FMassRuntimePipeline / MASS_DO_PARALLEL
│   ├── MassProcessingPhaseManager.h            # FMassProcessingPhase (6 个 ETickingGroup) 与 PhaseManager
│   ├── MassProcessorDependencySolver.h         # 6 类资源 Read/Write 位图与 DAG 依赖图求解器
│   ├── MassProcessingQueue.h                   # UE 5.10 FProcessingQueue 动态着色异步执行队列
│   ├── MassCommandBuffer.h / MassCommands.h    # 线程归属检查 + 类型去重批处理延迟命令缓冲
│   ├── MassSparseElementsStorage.h             # UE 5.10 外部稀疏元素存储
│   ├── MassObserverManager.h                   # 实体/元素增删改观察者回调合并与锁
│   └── MassEntityRelations.h / Relations/MassChildOf.h
└── Private/
    ├── MassArchetypeData.cpp                   # ConfigureFragments 对齐排版与 SanitizeChunkMemorySize
    ├── MassProcessorDependencySolver.cpp       # RAW/WAR/WAW 危害连边与 Archetype 不交裁剪
    ├── MassProcessingPhaseManager.cpp          # 6 阶段 TickGroup 映射与并行收束
    ├── MassProcessingQueue.cpp                 # CriticalPath 优先级与 ActiveContentionMask 调度
    └── MassCommandBuffer.cpp                   # 集中 Flush 与观察者锁控制

[UE5.10] Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/
├── MassLOD.Build.cs
├── Public/
│   ├── MassLODTypes.h                          # EMassLOD (High/Medium/Low/Off) 与 MaxBucketsPerLOD = 250
│   ├── MassLODFragments.h                      # 4 类 LOD Tag / FMassViewerInfoFragment / FMassVariableTickChunkFragment
│   ├── MassLODCollector.h / CollectorProcessor.h  # TMassLODCollector 与 UMassLODCollectorProcessor (4 分流查询)
│   ├── MassLODCalculator.h                     # 250 桶直方图计数封顶、10% 滞回与连续 LODSignificance
│   ├── MassLODTickRateController.h             # TMassLODTickRateController (±10% 抖动与 SerialModificationNumber)
│   ├── MassSimulationLOD.h                     # 默认距离/人数上限/节拍参数与仿真 LOD 处理器
│   └── MassLODSubsystem.h                      # 多 Viewer (玩家相机/视锥) 聚合管理
└── Private/
    ├── MassLODCollectorProcessor.cpp
    ├── MassLODSubsystem.cpp
    └── MassSimulationLOD.cpp
```

### 2.2 核心源文件与职责索引

| 源码路径 | 核心类 / 结构体 | 关键工程职责 |
| --- | --- | --- |
| `[UE5.10] .../MassCore/Public/Mass/EntityHandle.h` | `FMassEntityHandle` | 8 字节强对齐实体世代句柄，支持无字节序歧义的 64 位整数双向打包 |
| `[UE5.10] .../MassEntity/Internal/MassArchetypeData.h` | `FMassArchetypeData`、`FMassArchetypeChunk`、`UE::Mass::FChunkSparseElements` | 128 KiB SoA 块内存排版、64 位 `ActiveContentionMask` 原子门控与稀疏元素位图 |
| `[UE5.10] .../MassEntity/Public/MassProcessingPhaseManager.h` | `FMassProcessingPhaseManager`、`FMassProcessingPhase` | 绑定 6 个引擎 `ETickingGroup`，驱动每阶段 `FProcessingQueue` 并收束命令冲刷 |
| `[UE5.10] .../MassEntity/Public/MassProcessorDependencySolver.h` | `FMassProcessorDependencySolver`、`FMassExecutionRequirements` | 编译 6 类资源危害边 + 显式前后序，输出无环并行图与着色冲突集 |
| `[UE5.10] .../MassEntity/Public/MassCommandBuffer.h` | `FMassCommandBuffer`、`FMassBatchedCommand` | 线程安全延迟结构修改缓冲，按命令类型聚合成批量实体操作 |
| `[UE5.10] .../MassLOD/Public/MassLODCollectorProcessor.h` | `UMassLODCollectorProcessor`、`TMassLODCollector` | 采集最近 Viewer 平方距离与视锥距离，写入 `FMassViewerInfoFragment` |
| `[UE5.10] .../MassLOD/Public/MassLODCalculator.h` | `TMassLODCalculator` | 250 桶直方图统计、视锥优先计数封顶与 10% 距离滞回计算 |
| `[UE5.10] .../MassLOD/Public/MassLODTickRateController.h` | `TMassLODTickRateController`、`FMassVariableTickChunkFragment` | Chunk 级变帧率倒计时、$\pm 10\%$ 随机防共振与累计 `DeltaTime` 回写 |

### 2.3 核心数据结构与内存 / 位布局

#### (1) `FMassEntityHandle`（严格 8 字节，`alignas(8)`）

| 位区间 | 位宽 | 字段 | 语义说明 |
| --- | --- | --- | --- |
| `[0..31]` | 32 bit | `Index` (`int32`) | 实体数组槽位下标（`0` 表示无效） |
| `[32..63]` | 32 bit | `SerialNumber` (`int32`) | 世代防悬空版本号（与 `AsNumber()` 编码 `(SerialNumber << 32) | Index` 严格绑定） |

#### (2) `FMassArchetypeChunk` 128 KiB SoA 连续内存布局

| 区域 | 起始偏移 / 大小 | 存放内容与不变量 |
| --- | --- | --- |
| **Chunk 头部元数据**（独立于 `RawMemory`） | `RawMemory`、`AllocSize`、`NumInstances`、`SerialModificationNumber`、`int64 ActiveContentionMask`、`ChunkFragmentData`、`SharedFragmentValues`、`ElementTypeCounts[256 inline]`、`FChunkSparseElements` | `ActiveContentionMask` 刻意使用普通 `int64` + `FPlatformAtomics` 而非 `std::atomic`，以保持 `FMassArchetypeChunk` 在 `TArray` 中可平凡重定位 |
| **`RawMemory` 实体句柄列** | 偏移 `0`，占 `N * 8` B | `FMassEntityHandle[NumEntitiesPerChunk]` |
| **`RawMemory` Fragment $k$ 列** | `Offset_k = Align(PrevEnd, alignof(f_k))` | 按 `FScriptStructSortOperator` 确定性排序后的紧致 SoA 数组 `f_k[NumEntitiesPerChunk]` |
| **Tags（零字节标记）** | Chunk 内 **0 字节** | 完全编码在 Archetype 的 `FMassElementBitSet` 与折叠哈希 `CompositionSignature` 中 |
| **Shared / ConstShared Fragments** | 每 Chunk 一组值签名 | 经 `FMassArchetypeSharedFragmentValues` 哈希分群，相同共享配置的实体自动汇聚至同一 Chunk |

#### (3) `MassLOD` 关键默认参数与 Chunk 片段布局

| 结构体 | 核心字段 | 源码默认值 / 语义 |
| --- | --- | --- |
| `FMassViewerInfoFragment` | `ClosestViewerDistanceSq (float)`、`ClosestDistanceToFrustum (float)` | 单实体 8 字节，由 `UMassLODCollectorProcessor` 写入 |
| `FMassVariableTickChunkFragment` | `bShouldTickThisFrame (bool)`、`LOD (EMassLOD::Type)`、`TimeUntilNextTick (float)`、`LastChunkSerialModificationNumber (int32)` | 每 Chunk 仅一份；`SetLOD()` 断言终生只能设置一次（不同 LOD 由不同 Tag 隔离在不同 Archetype） |
| `FMassSimulationLODParameters` | `LODDistance = {0, 5000, 10000, 30000}` cm、`LODMaxCount = {100, 200, 300, INT_MAX}`、`BufferHysteresisOnDistancePercentage = 10.0%` | 分别对应 `High(0)` / `Medium(1)` / `Low(2)` / `Off(3)` |
| `FMassSimulationVariableTickParameters` | `TickRates = {0.0, 0.5, 1.0, 1.5}` s | High 每帧执行，Medium 2 Hz，Low 1 Hz，Off 0.67 Hz |

---

## 3. 核心算法原理与数学公式

### 3.1 128 KiB Chunk 容量计算与对齐预留

`UMassEntitySettings::ChunkMemorySize` 默认为 $128 \times 1024 = 131072$ 字节，经 `UE::Mass::SanitizeChunkMemorySize` 钳位至 $[1024,\; 524288]$ 字节（1 KiB – 512 KiB）。在 `FMassArchetypeData::ConfigureFragments` 中，为保证所有 SoA 列按自然边界对齐且绝不越界：

$$\text{TotalBytesPerEntity} = \text{sizeof}(\texttt{FMassEntityHandle}) + \sum_{f \in \mathcal{F}} \text{sizeof}(f), \qquad \text{AlignmentPadding} = \sum_{f \in \mathcal{F}} \text{alignof}(f)$$

$$\text{NumEntitiesPerChunk} = \left\lfloor \frac{\text{ChunkAllocSize} - \text{AlignmentPadding}}{\text{TotalBytesPerEntity}} \right\rfloor$$

列起始地址递推：$\text{Offset}_0 = 0$（`FMassEntityHandle`），后续各 Fragment 列为 $\text{Offset}_k = \text{Align}(\text{Offset}_{k-1} + N \cdot \text{sizeof}(f_{k-1}),\; \text{alignof}(f_k))$。

### 3.2 六类资源危害依赖求解与动态冲突分块着色

#### (1) `FMassProcessorDependencySolver` 危害图构建
`FMassExecutionRequirements` 追踪 6 类读写资源：`Fragments`、`IndirectFragments`、`ChunkFragments`、`SharedFragments`、`RequiredSubsystems`、`SparseElements`（外加只读 `ConstSharedFragments` 与标签过滤）。对任意顺序先后出现的两个节点 $A, B$ 及同一资源 $r$：
* **RAW（读依赖写）**：$B \in \text{Read}(r)$ 对所有当前活跃写者 $A \in \text{Write}(r)$ 添加依赖边 $A \to B$；
* **WAR / WAW（写依赖所有活跃读者与写者）**：$B \in \text{Write}(r)$ 对全部活跃读者与写者添加依赖边，并将活跃写者集替换为 $\{B\}$。
* **构型不交裁剪（Archetype-Overlap Pruning）**：仅对直接 `Fragments` 检测 `DoArchetypeContainersOverlap(A.ValidArchetypes, B.ValidArchetypes)`，若集合无交集则**剪除危害边**允许完全并行；但对 **`IndirectFragments`**（如避让查询邻居位置）、**`SparseElements`** 与 **`RequiredSubsystems`**，因其属于跨 Archetype 访问，**严禁裁剪**，强制保留依赖边。优先级沿逻辑依赖链反向传播：$P_{\max}(u) = \max(P_{\max}(u),\; P_{\max}(v) + 1)$，遇环则规范哈希记录并告警。

#### (2) `ActiveContentionMask` 无锁 64 位着色门控
在 UE 5.10 `UE::Mass::FProcessingQueue` 中，对于存在直接 Chunk 竞争且允许并行的查询对，静态分配共享颜色位掩码 $M \in \mathbb{Z}_{2^{64}}$。工作线程获取某 Chunk 执行权时执行无锁 CAS 自旋（`MassArchetypeData.h:335-366`）：

$$\text{Acquire}(C, M): \quad (C.\text{Mask} \mathbin{\&} M == 0) \;\land\; \text{CAS}\left(C.\text{Mask},\; \text{Old},\; \text{Old} \mathbin{|} M\right)$$

$$\text{Release}(C, M): \quad \text{CAS}\left(C.\text{Mask},\; \text{Old},\; \text{Old} \mathbin{\&} \neg M\right)$$

若 `TryAcquireContention(M)` 返回 `false`，说明另一冲突查询正占用该 Chunk，调度器不阻塞线程，而是将该 Chunk 任务轻量化重新入队或切换处理其他空闲 Chunk，释放极高的多核吞吐。

### 3.3 `MassLOD` 250 桶计数封顶、10% 滞回与连续显著度

#### (1) 晋升滞回与 250 桶初筛
定义常量 `UE::MassLOD::MaxBucketsPerLOD = 250`。对档位 $L \in \{0, 1, 2\}$（`High` / `Medium` / `Low`），其原始距离区间 $[D_L, D_{L+1}]$ 的桶宽为 $B_L = (D_{L+1} - D_L) / 250$。当实体尝试向更精细档位晋升 1 级（$\text{PrevLOD} - \text{NewLOD} = 1$）时，必须向内跨越由 `BufferHysteresisOnDistancePercentage`（默认 $h = 0.1$）定义的滞回门限：

$$D_{\text{hyst}}(\text{NewLOD}) = \text{Lerp}\left(D_{\text{NewLOD}},\; D_{\text{NewLOD}+1},\; 1 - h\right) = D_{\text{NewLOD}} + (1 - h)(D_{\text{NewLOD}+1} - D_{\text{NewLOD}})$$

可见性判定同理受 `VisibleDistanceToFrustum + VisibleDistanceToFrustumHysteresis` 缓冲带保护。每个实体按距离 $d = \sqrt{\text{ClosestViewerDistanceSq}}$ 落入桶号与初始连续显著度：

$$b = \text{clamp}\left(\left\lfloor \frac{d - D_L}{B_L} \right\rfloor,\; 0,\; 249\right), \qquad \text{LODSignificance} = \begin{cases} L + \dfrac{b}{250.0} & L < 3 \\ 3.0 & L = \texttt{Off} \end{cases}$$

#### (2) 视锥优先计数封顶与动态半径收缩（`AdjustDistancesFromCount`）
当 `bDoVisibilityLogic == true` 时，每个 LOD 维护独立的 `Visible` 与 `Base` 两套 250 桶直方图。算法由近及远累计实体数量（**优先消耗视锥内 `Visible` 桶，再计不可见实体**）。一旦第 $L$ 档累计人数超过预算上限 `LODMaxCount[L]`（默认 `{100, 200, 300, INT_MAX}`），立即在第 $b^*$ 桶处截断并收缩该档外边界：

$$D'_{L+1} = \text{AdjustedLODDistance}[L+1] = D_{L_{\text{bucket}}} + b^* \cdot B_{L_{\text{bucket}}}$$

若任何档位发生了距离收缩，则触发二遍扫描 `AdjustLODFromCount`，按收缩后的区间 $[D'_L, D'_{L+1}]$ 重新映射实体最终 LOD 与精确连续显著度：

$$\text{LODSignificance}' = L + \frac{\max\left(d - D'_L,\; 0\right)}{D'_{L+1} - D'_L}$$

#### (3) Chunk 级 $\pm 10\%$ 随机抖动变帧率控制（`TMassLODTickRateController`）
实体按计算出的 LOD 经 `FMassCommandBuffer::SwapTags` 切换 `FMassHighLODTag` .. `FMassOffLODTag`，从而自动按 LOD 物理分块。每帧 `UpdateTickRateFromLOD` 仅操作 Chunk 级字段 `FMassVariableTickChunkFragment`（时间复杂度 $O(\text{NumChunks})$）：

$$\text{TimeUntilNextTick} \leftarrow \begin{cases} \texttt{IsDeterministic()} \;?\; 0.5\,R_L : \mathcal{U}(0, R_L) & \text{首次初始化分摊} \\ \texttt{IsDeterministic()} \;?\; R_L : R_L \cdot \left(1 + \mathcal{U}(-0.1, +0.1)\right) & \text{上帧已触发更新} \\ \text{TimeUntilNextTick} - \Delta t & \text{休眠倒计时} \end{cases}$$

当满足 `TimeUntilNextTick <= 0.0f` **或** `LastChunkSerialModificationNumber != ChunkSerialModificationNumber`（发生新实体迁入/结构变更时立即唤醒一次）时，置 `bShouldTickThisFrame = true`，并回写本块内所有实体的累计步长 `TickRate.DeltaTime = WorldTime - LastTickedTime`。下游处理器仅需在 Query 注册 `SetChunkFilter(&FMassSimulationVariableTickChunkFragment::ShouldTickChunkThisFrame)` 即可整块 $O(1)$ 跳过休眠实体。

---

## 4. 运行逻辑与执行流

### 4.1 6 阶段 Tick 生命周期与 `FProcessingQueue` 并行执行流

`FMassProcessingPhaseManager` 将 6 个 `EMassProcessingPhase` 注册为独立的引擎 `FTickFunction`：
`PrePhysics (TG_PrePhysics)` $\rightarrow$ `StartPhysics (TG_StartPhysics)` $\rightarrow$ `DuringPhysics (TG_DuringPhysics)` $\rightarrow$ `EndPhysics (TG_EndPhysics)` $\rightarrow$ `PostPhysics (TG_PostPhysics)` $\rightarrow$ `FrameEnd (TG_LastDemotable)`。

在每阶段 `ExecuteTick` 内：
1. 广播 `OnPhaseStart` 并建立 `FMassEntityManager::FScopedProcessing` 作用域（开启并发结构修改保护，任何试图直接改写 Archetype 的调用都会触发断言）。
2. 当 `mass.UseProcessingQueue == true`（默认开启）且非 `-nothreading` 时，通过 `UE::Mass::FProcessingQueue` 按 DAG 依赖与 `ActiveContentionMask` 将各个 Processor 的 Chunk 迭代任务派发至 `LowLevelTasks` 工作线程；标记为仅限主线程的 Processor 或 `bCriticalPathMainThreadOnly` 节点留在 Game Thread 执行，关键路径异步节点可自动提权至 High Priority（`mass.ProcessingQueue.CriticalPathHighPriority = true`）。
3. 各线程在迭代中通过各自私有的 `FMassCommandBuffer` 推入结构修改命令（如 `AddTag`/`SwapTags`/`DestroyEntity`）。
4. 阶段所有并行任务收束（`OnParallelExecutionDone`）退出 `FScopedProcessing` 后，在主线程统一执行 `FMassCommandBuffer::Flush()`，按类型批量迁移实体、更新 Chunk 的 `SerialModificationNumber`，并合并冲刷 `FMassObserverManager` 观察者通知，最后广播 `OnPhaseEnd`。

```mermaid
flowchart TB
  subgraph PHASE["FMassProcessingPhase::ExecuteTick (对应 6 个 ETickingGroup)"]
    START["OnPhaseStart 广播 + 开启 FScopedProcessing"]
    SOLVE["FMassProcessorDependencySolver 静态编译 DAG\n(6类资源危害 + Archetype 不交裁剪 + 着色掩码)"]
    QUEUE["UE::Mass::FProcessingQueue 并行派发"]
  end

  subgraph WORKERS["LowLevelTasks 工作线程 + GameThread"]
    W1["Worker A: TryAcquireContention(Chunk i, Mask A)"]
    W2["Worker B: TryAcquireContention(Chunk j, Mask B)"]
    CONFLICT{"同一 Chunk 掩码碰撞?"}
    RUN["顺序遍历 128KiB SoA 列\n向线程本地 FMassCommandBuffer 入队变更"]
    DEFER["轻量延后 Chunk 任务 (零阻塞)"]
    REL["ReleaseContention(Chunk, Mask)"]
  end

  subgraph SYNC["阶段末同步屏障 (GameThread)"]
    EXIT["退出 FScopedProcessing"]
    FLUSH["FMassCommandBuffer::Flush()\n批量 Archetype 迁移 / 增删 Tag / 销毁实体"]
    OBS["FMassObserverManager 合并触发观察者"]
    END["OnPhaseEnd 广播"]
  end

  START --> SOLVE --> QUEUE
  QUEUE --> W1
  QUEUE --> W2
  W1 --> CONFLICT
  W2 --> CONFLICT
  CONFLICT -->|"CAS 成功"| RUN --> REL
  CONFLICT -->|"CAS 失败"| DEFER --> QUEUE
  REL -->|"全阶段完成"| EXIT --> FLUSH --> OBS --> END
```

### 4.2 `MassLOD` 两遍评估与变帧率协同流程

```mermaid
sequenceDiagram
  participant SUB as UMassLODSubsystem
  participant COL as UMassLODCollectorProcessor (4 分流查询)
  participant CALC as TMassLODCalculator (250 桶直方图)
  participant CTRL as TMassLODTickRateController
  participant CMD as FMassCommandBuffer & 下游处理器

  SUB->>COL: 提供多 Viewer 位姿与视锥平面
  COL->>COL: 仅对需更新 Chunk 写入 ClosestViewerDistanceSq / DistanceToFrustum
  COL->>CALC: Pass 1 CalculateLOD() (10% 滞回 + 填 Visible/Base 250 桶)
  CALC->>CALC: AdjustDistancesFromCount() 视锥优先累加, 超 LODMaxCount 收缩半径
  alt 发生半径收缩
    CALC->>CALC: Pass 2 AdjustLODFromCount() 更新最终 LOD 与连续 LODSignificance
  end
  CALC->>CTRL: UpdateTickRateFromLOD() 更新 Chunk 倒计时 (±10% 抖动)
  CTRL->>CMD: LOD 变更实体推入 SwapTags(OldLODTag, NewLODTag)
  CMD->>CMD: 阶段末 Flush 按 LOD 标签重新物理归桶 Chunk
  CTRL-->>CMD: 下游处理器通过 ChunkFilter 整块跳过休眠 Chunk
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 模块依赖（`.Build.cs` 核实）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames` |
| --- | --- | --- |
| **`MassEntity`**（`Engine/Source/Runtime/MassEntity/MassEntity.Build.cs`） | `Core`、`CoreUObject`、`Engine`、`DeveloperSettings`、`MassCore`、`TraceLog` | `RewindDebuggerRuntimeInterface`；Editor 下追加 `UnrealEd`、`EditorSubsystem` |
| **`MassLOD`**（`Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/MassLOD.Build.cs`） | `Core`、`CoreUObject`、`Engine`、`AIModule`、`MassCore`、`MassEntity`、`MassCommon`、`MassSimulation`、`MassSpawner` | Editor 下追加 `UnrealEd` |

### 5.2 跨线程与上下游模块边界

| 交互边界 | 同步机制与契约不变量 |
| --- | --- |
| **Worker $\rightarrow$ Chunk 数据竞争隔离** | 直接 `Fragments` 由依赖求解器的 Archetype 重叠检测 + `ActiveContentionMask` 64 位 CAS 双重保护；`IndirectFragments`、`SparseElements` 与 `RequiredSubsystems` 严禁做构型不交裁剪。 |
| **Worker $\rightarrow$ `FMassCommandBuffer`** | 严禁跨线程共享同一命令缓冲（`COMMAND_PUSHING_CHECK` 强制断言 `OwnerThreadId == GetCurrentThreadId()` 且 `!IsFlushing()`）；每条工作线程拥有独立命令槽，阶段结束时于主线程按序合并 Flush。 |
| **`MassLOD` $\rightarrow$ `MassCrowd` 避让与移动** | `UMassMovingAvoidanceProcessor` 仅对持有 `FMassHighLODTag` 的实体执行精细 CPA 避让；中低 LOD 通过 `FMassSimulationVariableTickChunkFragment::ShouldTickChunkThisFrame` 整块跳过休眠帧并按累计 `DeltaTime` 大步推进。详见 [`mass-crowd-zonegraph.md`](./mass-crowd-zonegraph.md)。 |
| **`MassLOD` $\rightarrow$ `MassRepresentation` & `WorldPartition`** | `UMassRepresentationProcessor` 消费 `LODSignificance` 并查询 `WorldPartition` 的 `IsCollisionLoaded`：近景 High LOD 水合完整 `AActor` + Chaos 碰撞 + 骨骼动画/UAF；中远景则批处理进 ISM 或直写 `FSkinnedMeshSceneProxy` / `GPUScene`。 |
| **NRE 对应模块** | [`engine-world`](../../modules/engine-world.md)、[`engine-runtime`](../../modules/engine-runtime.md) — 可直接对标本引擎 Rust Archetype/Table ECS 的分块并行调度、`SparseElements` 防迁移设计以及 250 桶预算封顶变帧率 LOD。 |

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 核实表

| CVar 名称 | 源码默认值 | 所属源文件 | 作用说明 |
| --- | --- | --- | --- |
| `mass.FullyParallel` | `MASS_DO_PARALLEL`（`!UE_SERVER`） | `MassProcessingPhaseManager.cpp` | 控制是否将 Mass 处理器图分发至全部可用工作线程并行执行 |
| `mass.UseProcessingQueue` | `true` | `MassProcessingPhaseManager.cpp` | 启用 UE 5.10 `FProcessingQueue`（含动态分块冲突着色）执行阶段图 |
| `mass.MakePrePhysicsTickFunctionHighPriority` | `true` | `MassProcessingPhaseManager.cpp` | 提升 PrePhysics 阶段 Tick 优先级，尽早启动并行任务减少 GT 等待 |
| `mass.ProcessingQueue.CriticalPathHighPriority` | `true` | `MassProcessingQueue.cpp` | 将处于主线程关键路径上的异步处理器提升为 High 任务优先级 |
| `mass.ProcessingQueue.CriticalPathMainThreadOnly` | `false` | `MassProcessingQueue.cpp` | 若为 `true`，关键路径处理器即便线程安全也强制留在主线程执行 |
| `mass.AllowQueryParallelFor` | `true`（Cheat） | `MassEntityQuery.cpp` | 允许单个 `FMassEntityQuery` 内部对多个 Chunk 展开 `ParallelFor` |
| `mass.commands.LockObserversDuringFlushing` | 默认启控 | `MassCommandBuffer.cpp` | 冲刷命令缓冲期间是否锁定并延迟合并观察者回调 |
| `mass.observers.CoalesceBufferedNotifications` | 默认启控 | `MassObserverManager.cpp` | 合并缓冲期内对同一实体的重复观察者通知 |
| `mass.lod.pause` | `0` | `MassLODUtils.cpp` | 非零时全局暂停所有 MassLOD 距离/桶/变帧率重算 |
| `UMassEntitySettings::ChunkMemorySize`（Config） | `131072`（128 KiB） | `MassEntitySettings.h` | SoA Archetype Chunk 字节大小，运行时钳位至 `[1 KiB, 512 KiB]` |

### 6.2 编译特性宏与关键源码锚点

* `MASS_DO_PARALLEL`：默认 `!UE_SERVER`（专用服务器默认单线程同步以减少上下文切换开销，客户端默认开启全并行）。
* `WITH_MASSENTITY_DEBUG` / `MASS_CONCURRENCY_STATS` / `UE_MASS_TRACE_ENABLED`：开启 Fragment 写断点、并发高水位线 Counter Trace（`MassProcessing_ActiveProcessors` / `GlobalHWM`）及 Rewind Debugger 录制。
* **关键核实锚点**：
  * `[UE5.10] Engine/Source/Runtime/Mass/MassCore/Public/Mass/EntityHandle.h`（`FMassEntityHandle` 64 位布局 L13–L100）
  * `[UE5.10] Engine/Source/Runtime/MassEntity/Internal/MassArchetypeData.h`（`FChunkSparseElements`、`FMassArchetypeChunk`、`TryAcquireContention`/`ReleaseContention` L33–L366）
  * `[UE5.10] Engine/Source/Runtime/MassEntity/Public/MassProcessorDependencySolver.h`（`FMassExecutionRequirements` 6 类资源位图 L74–L94）
  * `[UE5.10] Engine/Source/Runtime/MassEntity/Private/MassProcessingPhaseManager.cpp`（6 阶段 `ETickingGroup` 映射与 CVar L30–L54）
  * `[UE5.10] Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/Public/MassLODTickRateController.h`（±10% 抖动与 `SerialModificationNumber` 唤醒 L100–L160）
