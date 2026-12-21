# `WorldPartition` & `HLOD` — 开放世界空间分块、异步流送决策与 5 帧资源预热交接

[返回审计总览](../README.md) · [全景架构](../architecture.md) · [UE 模块索引](../modules.md) · [跨模块边界](../module-boundaries.md) · [本引擎对标与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相关模块: `FastGeoStreaming`](./fastgeo-streaming.md) · [`PCG`](./pcg.md) · [NRE 对标: `engine-world`](../../modules/engine-world.md)

---

## 1. 模块定位与核心职责

`WorldPartition` 与 `HLOD`（Hierarchical Level of Detail）位于 `Runtime/Engine` 模块核心层，构成 Unreal Engine 5.10 / 6.0 大规模开放世界（数十平方公里至行星级）的**空间单元划分、按需流送状态机、数据层逻辑合成与远近景无闪烁切换**中枢。

* **架构层级**：Layer 1 世界流送与空间语义层（依托 `Core` 的 `UE::Tasks` / `FGCScopeGuard` 与 `Engine` 的 `ULevelStreaming`、`FSceneViewExtension` 管线）。
* **核心设计动机**：
  1. **消除传统 Sublevel 手工切分**：编辑器期按 One File Per Actor（OFPA）与 `FWorldPartitionActorDesc` 轻量化索引全图，烘焙期自动将海量 Actor 离散归桶为独立的运行时流送单元包（`UWorldPartitionRuntimeCell`）。
  2. **双代运行时空间索引共存与演进**：
     * 经典 `UWorldPartitionRuntimeSpatialHash`：基于 `FSquare2DGridHelper` 的多级 2D 错缝方格与角度调制加权排序。
     * 新一代 `UWorldPartitionRuntimeHashSet`（UE 5.4+ 主力，5.10 全面深化）：引入可插拔 `URuntimePartition`（如松散层次网格 `URuntimePartitionLHGrid`）、按 Hilbert 曲线排序的静态 R-Tree 索引（`TStaticSpatialIndexRTree`），原生支持 2D/3D 混合分区与速度矢量加权排序。
  3. **去主线程卡顿的异步状态决策**：通过量化位姿哈希跳帧（`ComputeUpdateStreamingHash`）与工作线程任务 `AsyncUpdateStreamingStateTask`（持有 `FGCScopeGuard`），将全图 Cell 查询、数据层求值与优先级排序移出 Game Thread。
  4. **零闪烁 HLOD 交接（5 帧驻留预热）**：远景代理（`AWorldPartitionHLOD` / `StandaloneHLOD` / `CustomHLOD` / 零 UObject `FFastGeoHLOD`）与近景精细 Cell 切换前，通过 `UWorldPartitionHLODRuntimeSubsystem` 与 `FHLODResourcesResidencySceneViewExtension` 强制预热 `5` 帧 Nanite 与 Virtual Texture（VT）物理页。

---

## 2. 代码架构与真实文件布局

### 2.1 UE 5.10 真实源码目录树

```text
[UE5.10] Engine/Source/Runtime/Engine/
├── Public/WorldPartition/
│   ├── WorldPartition.h                                # UWorldPartition 顶层入口与流送纪元
│   ├── WorldPartitionSubsystem.h                       # 世界级流送源聚合与帧驱动子系统
│   ├── WorldPartitionRuntimeHash.h                     # 运行时空间哈希抽象基类与慢流送判定
│   ├── WorldPartitionRuntimeSpatialHash.h              # 经典 2D 多级空间哈希实现
│   ├── WorldPartitionRuntimeCell.h                     # EWorldPartitionRuntimeCellState 与 Cell 抽象
│   ├── WorldPartitionRuntimeCellData.h                 # RuntimeHashSet 通用排序缓存与速度-角度优先级
│   ├── WorldPartitionRuntimeCellDataSpatialHash.h      # SpatialHash 专用 5 点角度调制排序缓存
│   ├── WorldPartitionStreamingPolicy.h                 # 流送策略基类、三状态集合与异步任务状态机
│   ├── WorldPartitionLevelStreamingPolicy.h            # 基于 ULevelStreaming 的运行时实现
│   ├── WorldPartitionStreamingSource.h                 # FSphericalSector / FStreamingSourceShape / QuerySource
│   ├── RuntimeSpatialHash/
│   │   └── RuntimeSpatialHashGridHelper.h              # FSquare2DGridHelper 2D 多级错缝网格
│   ├── RuntimeHashSet/
│   │   ├── WorldPartitionRuntimeHashSet.h              # Hilbert R-Tree 静态空间索引与 PartitionDesc
│   │   ├── RuntimePartition.h                          # 分区抽象基类（LHGrid / Persistent / LevelStreaming）
│   │   ├── RuntimePartitionLHGrid.h                    # 松散层次网格（2D/3D 最小 1600 cm）
│   │   └── WorldPartitionRuntimeCellDataHashSet.h      # HashSet 专用 2D/3D 标记扩展
│   ├── DataLayer/
│   │   ├── DataLayerManager.h                          # 运行时数据层状态机与有效状态表
│   │   ├── DataLayerInstance.h                         # EDataLayerRuntimeState 与层级实例
│   │   ├── ExternalDataLayerAsset.h / Manager.h        # 外部可插拔内容包数据层（DLC/UGC）
│   │   └── WorldDataLayers.h                           # FWorldDataLayersEffectiveStates 网络同步容器
│   └── HLOD/
│       ├── IWorldPartitionHLODObject.h                 # 统一 HLOD 接口（兼容 AActor 与 FFastGeoHLOD）
│       ├── HLODActor.h                                 # AWorldPartitionHLOD (bRequireWarmup, SourceCellGuid)
│       ├── HLODLayer.h                                 # 6 种 HLOD 构建类型与 ParentLayer 层次链
│       └── HLODRuntimeSubsystem.h                      # FCellData 映射与 FWorldPartitionHLODWarmupState
└── Private/WorldPartition/
    ├── WorldPartitionStreamingPolicy.cpp               # UpdateStreamingState / AsyncTask / Hash 跳帧
    ├── WorldPartitionRuntimeHash.cpp                   # SlowStreaming / BlockOnSlowStreaming 评估
    ├── WorldPartitionRuntimeCellData.cpp               # HashSet 速度+角度+距离优先级实现
    ├── WorldPartitionRuntimeCellDataSpatialHash.cpp    # SpatialHash 5 点角度调制与四级字典序
    ├── WorldPartitionStreamingSource.cpp               # 位置/旋转量化 CVar 与状态哈希
    ├── RuntimeSpatialHash/RuntimeSpatialHashGridHelper.cpp
    ├── RuntimeHashSet/RuntimePartitionLHGrid.cpp       # FCellCoord 与 1/4 CellSize 松散下沉算法
    └── HLOD/HLODRuntimeSubsystem.cpp                   # 5 帧预热门控与 SceneViewExtension 预取
```

### 2.2 核心源文件与职责索引

| 源码路径 | 核心类 / 结构体 | 关键工程职责 |
| --- | --- | --- |
| `[UE5.10] .../Public/WorldPartition/WorldPartitionStreamingSource.h` | `FSphericalSector`、`FStreamingSourceShape`、`FWorldPartitionStreamingSource`、`FWorldPartitionStreamingQuerySource` | 定义球体/球扇区流送形状、5 档优先级（`0..255`）及对外同步/异步查询接口 |
| `[UE5.10] .../Public/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.h` | `UWorldPartitionRuntimeHashSet`、`FRuntimePartitionStreamingData` | 持有 3D/2D Hilbert R-Tree（`TStaticSpatialIndexRTree`）及外部流送对象注入点 |
| `[UE5.10] .../Private/WorldPartition/RuntimeHashSet/RuntimePartitionLHGrid.cpp` | `URuntimePartitionLHGrid`、`FCellCoord` | 松散层次网格烘焙划分，支持 `InCellSize / 4` 下沉容差与 2D/3D 自动扩展 |
| `[UE5.10] .../Public/WorldPartition/WorldPartitionStreamingPolicy.h` | `UWorldPartitionStreamingPolicy`、`FActivatedCells`、`FWorldPartitionUpdateStreamingTargetState` | 维护 `LoadedCells` / `ActivatedCells` 状态集、双缓冲异步载荷与 `AsyncUpdateStreamingStateTask` |
| `[UE5.10] .../Private/WorldPartition/WorldPartitionRuntimeCellData.cpp` | `UWorldPartitionRuntimeCellData` | `RuntimeHashSet` 路径下的 `AppendStreamingSourceInfo` 与 `SortCompare` |
| `[UE5.10] .../Private/WorldPartition/WorldPartitionRuntimeCellDataSpatialHash.cpp` | `UWorldPartitionRuntimeCellDataSpatialHash` | `RuntimeSpatialHash` 路径下的 5 点角度因子与多源加权调制距离 |
| `[UE5.10] .../Public/WorldPartition/HLOD/HLODActor.h` | `AWorldPartitionHLOD`、`IWorldPartitionHLODObject` | HLOD 代理实体基类，暴露 `bRequireWarmup`、`GetAssetsToWarmup()` 与 `SourceCellGuid` |
| `[UE5.10] .../Private/WorldPartition/HLOD/HLODRuntimeSubsystem.cpp` | `UWorldPartitionHLODRuntimeSubsystem`、`FHLODResourcesResidencySceneViewExtension` | 拦截 `CanMakeVisible`/`CanMakeInvisible` 执行 5 帧 VT/Nanite 预取与可见性翻转 |

### 2.3 核心数据结构与状态字段布局

| 结构体 / 类 | 关键字段与类型 | 默认值 / 编码语义 |
| --- | --- | --- |
| `EWorldPartitionRuntimeCellState` (`uint8`) | `Unloaded (0)` < `Loaded (1)` < `Activated (2)` | 静态断言保证单调序，供 `IsStreamingCompleted` 区间比较 |
| `EDataLayerRuntimeState` (`uint8`) | `Unloaded (0)`、`Loaded (1)`、`Activated (2)` | 数据层运行时目标态；支持 `AND` / `OR` 逻辑算子合成 Cell 有效期望态 |
| `EStreamingSourcePriority` (`uint8`) | `Highest=0`、`High=64`、`Normal=128`、`Low=192`、`Lowest=255` | 数值越小优先级越高；权重归一化为 $w_i = 1 - \text{Priority}_i / 255$ |
| `FStreamingSourceShape` | `bUseGridLoadingRange(true)`、`LoadingRangeScale(1.0f)`、`Radius(10000.0f)`、`bIsSector(false)`、`SectorAngle(360.0f)` | 局部坐标下的球或球扇区，经 `FStreamingSourceShapeHelper::ForEachShape` 变换至世界空间 |
| `FRuntimePartitionStreamingData` | `SpatiallyLoadedCells`、`NonSpatiallyLoadedCells`、`SpatialIndex` (3D R-Tree)、`SpatialIndexForce2D`、`SpatialIndex2D` | 均使用 `TNodeSorterHilbert<Profile, 65536>` 构树，消除运行期动态插删成本 |
| `FWorldPartitionHLODWarmupState` | `WarmupLastRequestedFrame (uint32)`、`WarmupCallsUntilReady (uint32)`、`WarmupBounds (FBox)` | 逐 HLOD 对象跟踪剩余预热帧数与连续性检测（断帧自动重置） |
| `AWorldPartitionHLOD` | `LODLevel (uint32)`、`bRequireWarmup (bool)`、`SourceCellGuid (FGuid)`、`StandaloneHLODGuid (FGuid)` | 与源 Cell 通过 GUID 绑定；支持常规、Standalone 与 Custom 三类 HLOD 覆写 |

---

## 3. 核心算法原理与数学公式

### 3.1 经典多级方格（`FSquare2DGridHelper`）与松散层次网格（`URuntimePartitionLHGrid`）

#### (1) `FSquare2DGridHelper` 错缝层次构建
给定世界包围盒 `WorldBounds` 与网格原点 $O = (O_x, O_y)$，基础单格尺寸 `CellSize_0`（默认 `12800` cm，即 128 m；默认加载半径 `LoadingRange = 25600` cm）：

$$E_{\max} = \max\left(\left\|(\text{WorldBounds.Min} - O)_{xy}\right\|_\infty,\; \left\|(\text{WorldBounds.Max} - O)_{xy}\right\|_\infty\right)$$

$$\text{GridSize}_0 = 2^{\left\lceil \log_2\left(2 \cdot \lceil E_{\max} / \text{CellSize}_0 \rceil\right) \right\rceil}, \qquad \text{GridLevelCount} = \lfloor \log_2(\text{GridSize}_0) \rfloor + 1$$

第 $L \in [0, \text{GridLevelCount} - 1]$ 层的格宽与单边格数为：

$$\text{CellSize}_L = \text{CellSize}_0 \ll L, \qquad \text{GridSize}_L = \begin{cases} \text{GridSize}_0 \gg L & \texttt{bUseAlignedGridLevels == true} \text{ 或 } L = L_{\max} \\ (\text{GridSize}_0 \gg L) + 1 & \texttt{bUseAlignedGridLevels == false} \text{ 且 } L < L_{\max} \end{cases}$$

非对齐模式给非顶层加 `+1` 格，使相邻层级网格缝隙天然错开，避免跨在坐标轴上的中小型 Actor 被连续推至顶层 AlwaysLoaded 格。点 $p = (p_x, p_y)$ 在第 $L$ 层的坐标与线性索引为：

$$\text{Coord}(p) = \left(\left\lfloor \frac{p_x - O_x}{\text{CellSize}_L} + \frac{\text{GridSize}_L}{2} \right\rfloor,\; \left\lfloor \frac{p_y - O_y}{\text{CellSize}_L} + \frac{\text{GridSize}_L}{2} \right\rfloor\right), \qquad \text{CellIndex} = y \cdot \text{GridSize}_L + x$$

球体与 2D Cell 精确相交测试采用最近点平方距离：

$$\left\|\mathbf{c} - \text{clamp}(\mathbf{c},\; \text{Cell.Min},\; \text{Cell.Max})\right\|_2^2 < R_{\text{shape}}^2$$

当流送源为扇区（$\text{SectorAngle} < 360^\circ$）时，追加 `FSphericalSector::IntersectsBox(CellBounds)` 测试。

#### (2) `URuntimePartitionLHGrid` 松散下沉算法
`URuntimePartitionLHGrid`（`CellSize` 默认 `25600` cm，`SetDefaultValues()` 置为 `LoadingRange / 2`，最小钳位 `1600` cm）以原点 $O$ 建立有符号整数格网坐标：

$$\text{CellSize}_L = \text{CellSize}_0 \cdot 2^L, \qquad \mathbf{c}(p, L) = \left\lfloor \frac{p - O}{\text{CellSize}_L} \right\rfloor$$

在 `FCellCoord::GetLevelForBox`（`RuntimePartitionLHGrid.cpp:38-60`）中，由包围盒最大边长 $M = \max(\Delta x, \Delta y, \Delta z)$ 先算基础层级：

$$L = \left\lceil \max\left(0,\; \log_2\frac{M}{\text{CellSize}_0}\right) \right\rceil$$

若 $L > 0$，取包围盒中心在第 $L - 1$ 层的对应网格单元 `CellBounds`，计算各轴最大溢出量：

$$\text{MaxUnderLap} = \max\left(\text{CellBounds.Min} - \text{Box.Min},\; \text{Box.Max} - \text{CellBounds.Max},\; \mathbf{0}\right)$$

当且仅当 $\max(\text{MaxUnderLap}_x, \text{MaxUnderLap}_y, \text{MaxUnderLap}_z) < \frac{\text{CellSize}_0}{4}$ 时，允许该 Actor 下沉保留在更精细的第 $L - 1$ 层。运行期则将全部空间 Cell 构建为基于 16-bit Hilbert 曲线（`65536` 分辨率）排序的静态 R-Tree（`TStaticSpatialIndexRTree`），空间查询复杂度降至 $O(\log N + k)$。

### 3.2 流送形状半径与双路径 Cell 优先级排序公式

对任意流送源形状，实际生效半径与张角由 `FStreamingSourceShapeHelper::ForEachShape` 计算：

$$R_{\text{shape}} = \left(\texttt{bUseGridLoadingRange} \;\text{?}\; R_{\text{grid}} \cdot \text{LoadingRangeScale} : \text{Shape.Radius}\right) + \text{ExtraRadius}$$

$$\theta_{\text{shape}} = \texttt{bIsSector} \;\text{?}\; \min(\text{Shape.SectorAngle} + \text{ExtraAngle},\; 360^\circ) : 360^\circ$$

#### (1) `RuntimeSpatialHash` 5 点角度调制距离（`UWorldPartitionRuntimeCellDataSpatialHash`）
在 `ComputeSourceToCellAngleFactor` 中，若前向射线直接命中 Cell 的 2D AABB，则 $\theta = 0$；否则取 Cell 4 个角点与中心共 5 个采样点中的最大方向余弦：

$$\text{MaxDot} = \max_{k \in \{4\text{ corners},\;\text{center}\}} \left\langle \hat{\mathbf{f}}_{\text{src}},\; \widehat{\mathbf{p}_k - \mathbf{c}_{\text{src}}} \right\rangle, \qquad \theta = \frac{|\arccos(\text{MaxDot})|}{\pi}$$

结合角度贡献指数 $\gamma = \texttt{wp.Runtime.RuntimeSpatialHashCellToSourceAngleContributionToCellImportance} = 0.4$ 与归一化权重 $w_i = 1 - \text{Priority}_i / 255$：

$$\text{AngleFactor}_i = \text{clamp}\left(\theta,\; \frac{\pi}{180},\; 1.0\right)^{\gamma}, \qquad d_{\text{mod},i}^2 = d_{2D,i}^2 \cdot \text{AngleFactor}_i^2$$

$$\text{CachedSourceSortingDistance} = \min\left(\min_{i \in \arg\max w_i} d_{\text{mod},i}^2,\;\; \frac{\sum_i d_{\text{mod},i}^2 \cdot w_i}{\sum_i w_i}\right)$$

四级字典序比较（小值优先）：(1) `CachedMinSourcePriority` 升序 $\rightarrow$ (2) `Extent` 降序（或 `HierarchicalLevel` 降序）$\rightarrow$ (3) Cell 自定义 `Priority` 升序 $\rightarrow$ (4) `CachedSourceSortingDistance` 升序（平局回退 `CachedMinSquareDistanceToSource2D`）。

#### (2) `RuntimeHashSet` 速度-方向调制距离（`UWorldPartitionRuntimeCellData`）
在 `UWorldPartitionRuntimeCellData::AppendStreamingSourceInfo`（`WorldPartitionRuntimeCellData.cpp:58-101`）中，直接基于 `ContentBounds` 最近点计算从单元指向流送源的单位向量 $\hat{\mathbf{n}}_{\text{c}\to\text{s}} = \widehat{\mathbf{c}_{\text{src}} - \text{ClosestPoint}(\text{ContentBounds}, \mathbf{c}_{\text{src}})}$，并允许叠加运动速度方向：

$$\hat{\mathbf{a}}_{\text{src}} = \begin{cases} \widehat{\hat{\mathbf{f}}_{\text{shape}} + \mathbf{v}_{\text{src}}} & \texttt{bUseVelocityContributionToCellsSorting == true} \\ \hat{\mathbf{f}}_{\text{shape}} & \text{otherwise} \end{cases}$$

$$c_\theta = \begin{cases} -1.0 & \mathbf{c}_{\text{src}} \in \text{ContentBounds} \\ \langle \hat{\mathbf{a}}_{\text{src}},\; \hat{\mathbf{n}}_{\text{c}\to\text{s}} \rangle & \text{otherwise} \end{cases}, \qquad r_\theta = 0.5\,c_\theta + 0.5 \in [0, 1]$$

$$r_d = \text{clamp}\left(\frac{\text{DistSq}(\text{ContentBounds}, \mathbf{c}_{\text{src}})}{R_{\text{shape}}^2},\; 0,\; 1\right), \qquad \text{SortingPriority} = r_d \cdot r_\theta$$

当 Cell 恰好位于流送源正前方时，$\hat{\mathbf{n}}_{\text{c}\to\text{s}} = -\hat{\mathbf{a}}_{\text{src}} \Rightarrow c_\theta = -1 \Rightarrow r_\theta = 0$，取得最高排序优先级；多源取 $\min$ 写入 `CachedMinSpatialSortingPriority`。

#### (3) 慢流送预警与强阻塞判据
对尚未进入世界的目标激活 Cell 计算距离比 $r = d / R_{\text{shape}}$：

* 当 $r < \texttt{SlowStreamingRatio} \times \texttt{SlowStreamingWarningFactor} = 0.25 \times 2.0 = 0.50$ 时，进入 `EWorldPartitionStreamingPerformance::Slow` 告警态；
* 当 $r < \texttt{BlockOnSlowStreamingRatio} = 0.25$ 且开启 `wp.Runtime.BlockOnSlowStreaming = 1` 与源/单元阻塞标志时，进入 `Critical` 态，主线程调用 `UWorld::BlockTillLevelStreamingCompleted()` 强制等待，防止高速移动穿模坠落。

### 3.3 HLOD 5 帧 Nanite / VT 预热屏幕像素估算公式

在 `UWorldPartitionHLODRuntimeSubsystem::OnBeginRenderViews`（`HLODRuntimeSubsystem.cpp:911-1025`）中，遍历所有处于 `HLODObjectsToWarmup` 且通过视锥相交测试（`View->ViewFrustum.IntersectBox`）的 HLOD 对象，计算其跨视口最大屏幕像素需求：

$$\text{ScreenPixels} = \max_{V \in \text{Views}} \left(\text{ComputeBoundsScreenSize}\left(\mathbf{o},\; \|\mathbf{e}\|_2,\; V\right) \cdot V.\text{ViewMatrices.GetScreenScale}() \cdot 2.0\right)$$

对材质请求的 VT 物理页目标分辨率额外施加包裹系数并安全钳位：

$$\text{VTRequestedPixels} = \min\left(\text{ScreenPixels} \cdot \texttt{WarmupVTScaleFactor},\;\; \texttt{WarmupVTSizeClamp}\right)$$

默认值 `WarmupVTScaleFactor = 2.0f`、`WarmupVTSizeClamp = 2048`，并按 `UMaterialInterface*` 去重取最大值；Nanite 网格则在倒计时首次进入（`WarmupCallsUntilReady == 5`）时以 `NumFramesUntilRender = 5` 提交 `PrefetchNaniteResource`，若倒计时归零仍在等待（如等待服务器可见性确认）则以 `NumFramesUntilRender = 1` 持续保活。

---

## 4. 运行逻辑与执行流

### 4.1 Cell 三态状态机与异步流送帧生命周期

`UWorldPartitionStreamingPolicy::UpdateStreamingState` 每帧在 Game Thread 执行：

1. **前置检查与量化哈希跳帧**：更新流送源位姿（若未变化仅刷新速度）；当 `wp.Runtime.UpdateStreaming.EnableOptimization = 1` 且流送源位移未超过 `LocationQuantization`（默认 `400` cm）、旋转未超过 `RotationQuantization`（默认 `10` 度）时，若 `ComputeUpdateStreamingHash` 匹配则跳过计算。异步模式下因为任务滞后一帧快照，需连续 `AsyncShouldSkipUpdateCounter >= 2` 帧哈希一致才安全跳过。
2. **同步 vs 异步派发**：
   * 当 `wp.Runtime.UpdateStreaming.EnableAsyncUpdate = 1` 且非 Dedicated Server、非阻塞加载期间，将 `AsyncUpdateTaskState` 置为 `Pending`。待 `UWorldPartitionSubsystem` 完成本帧 `GetCellsToUpdate` 排序处理后，回调 `OnStreamingStateUpdated()` 拷贝 `CurrentState` 与 `FWorldDataLayersEffectiveStates` 快照，并在 `UE::Tasks::Launch`（`ETaskPriority::Normal`）中持有 `FGCScopeGuard` 执行只读空间查询与差集计算（`ToActivateCells`、`ToLoadCells`、`ToDeactivateCells`、`ToUnloadCells`）。
   * 下一帧主线程在 `WaitForAsyncUpdateStreamingState()` 回收 `AsyncTaskTargetState`，并调用 `PostUpdateStreamingStateInternal_GameThread` 驱动 `SetCellsStateToUnloaded`、服务器即时反激活以及性能状态更新。
3. **增量加载与激活**：`UWorldPartitionSubsystem` 按排序后的优先级调用 `SetCellStateToLoaded` / `SetCellStateToActivated`，底层由 `UWorldPartitionLevelStreamingDynamic` 驱动异步包加载与分帧 `AddToWorld` / `RemoveFromWorld`。

```mermaid
stateDiagram-v2
  [*] --> Unloaded
  Unloaded --> Loaded: Load() 命中 Loaded 源或 DataLayer=Loaded
  Unloaded --> Activated: Activate() 命中 Activated 源 (先异步加载包)
  Loaded --> Activated: Activate() 进入激活范围 (CanMakeVisible 5帧预热门控)
  Activated --> Loaded: Deactivate() 退出激活范围 (CanMakeInvisible 5帧预热门控)
  Loaded --> Unloaded: Unload() 退出全部流送源且 CanUnload()==true
  Activated --> Unloaded: Unload() 经 CanMakeInvisible 门控后移除并卸载
```

### 4.2 HLOD 5 帧预热交接时序（GT + RT 协同）

无论近景 Cell 即将隐藏显示 HLOD（`CanMakeInvisible`），还是远景 HLOD Cell 自身即将显示（`CanMakeVisible`），均由 `PrepareToWarmup` 拦截可见性切换连续 `5` 帧（若中间有帧未请求，因 `WarmupLastRequestedFrame + 1 < GFrameNumber` 自动重置计数器）。若处于阻塞加载或 Dedicated Server，则 `ShouldPerformWarmupForCell` 直接放行。

```mermaid
sequenceDiagram
  participant WP as WorldPartition (GT)
  participant HLOD as HLODRuntimeSubsystem (GT)
  participant SVE as HLOD SceneViewExtension (GT-RT)
  participant REN as Renderer VT & Nanite (RT)

  WP->>HLOD: Frame N..N+4 CanMakeInvisible(SourceCell) / CanMakeVisible(HLODCell)
  HLOD->>HLOD: PrepareToWarmup() WarmupCallsUntilReady 5 to 1
  HLOD-->>WP: 返回 false (保持精细 Cell 可见 / 推迟 HLOD 显示)
  SVE->>HLOD: BeginRenderViewFamily -> OnBeginRenderViews(ViewFamily)
  HLOD->>HLOD: 视锥裁剪 + 计算 ScreenPixels (x2.0, clamp 2048)
  HLOD->>REN: ENQUEUE_RENDER_COMMAND(MakeHLODRenderResourcesResident)
  REN->>REN: RequestVirtualTextureTiles() + PrefetchNaniteResource()
  WP->>HLOD: Frame N+5 WarmupCallsUntilReady == 0 返回 true
  WP->>WP: 完成 Level RemoveFromWorld / AddToWorld
  WP->>HLOD: OnCellHidden / OnCellShown 原子翻转 HLODObject SetVisibility()
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 模块依赖（`.Build.cs` 核实）

`WorldPartition` 与 `HLOD` 均编译于核心运行时模块 `Engine`（`[UE5.10] Engine/Source/Runtime/Engine/Engine.Build.cs`）：

| 依赖类别 | 关键依赖模块 | 交互用途 |
| --- | --- | --- |
| `PublicDependencyModuleNames` | `Core`、`CoreUObject`、`RenderCore`、`RHI`、`AssetRegistry`、`PakFile`、`PhysicsCore`、`StateStream`、`IoStoreOnDemandCore`、`DeveloperSettings` | `UE::Tasks` 线程池、`FGCScopeGuard`、包流送、渲染视图扩展与 I/O 按需拉取 |
| `PrivateDependencyModuleNames` | `AutoRTFM`、`Landscape`、`IoStoreOnDemand`、`GeometryCore`、`TraceLog` | 事务安全锁（`FTransactionallySafeRWLock`）、地形分区代理与 World Streaming Trace 埋点 |
| `PublicIncludePathModuleNames` | `Renderer`、`RHI`、`Shaders` | `GetRendererModule().RequestVirtualTextureTiles` / `PrefetchNaniteResource` |

### 5.2 线程与跨模块同步边界

| 交互方向 | 涉及模块 / 线程 | 契约与同步屏障 |
| --- | --- | --- |
| **GT $\rightarrow$ WT** | `UWorldPartitionStreamingPolicy` $\rightarrow$ `AsyncUpdateStreamingStateTask` | 任务在 `OnStreamingStateUpdated` 派发，捕获 `CurrentState` 与 `FWorldDataLayersEffectiveStates` 独立副本并加锁 `FGCScopeGuard`；任何修改流送内容（如注入外部流送对象、变更数据层）前**必须**调用 `OnPreChangeStreamingContent()` $\rightarrow$ `WaitForAsyncUpdateStreamingState()` 硬等待。 |
| **GT $\rightarrow$ RT** | `UWorldPartitionHLODRuntimeSubsystem` $\rightarrow$ `Renderer` | 通过 `FHLODResourcesResidencySceneViewExtension::BeginRenderViewFamily` 收集 `VTRequests` 与 `NaniteRequests` 两个值拷贝 `TMap`，以 `ENQUEUE_RENDER_COMMAND(MakeHLODRenderResourcesResident)` 单次提交 RT，零共享锁。 |
| **WorldPartition $\leftrightarrow$ `FastGeoStreaming`** | `UFastGeoWorldPartitionRuntimeCellTransformer` & `FFastGeoHLOD` | 烘焙期剥离静态 Actor 至 `UFastGeoContainer`；运行期 `FFastGeoHLOD` 通过 `ForEachHLODObjectInCellEvent` 接入 `IWorldPartitionHLODObject`（其 `GetUObject() == nullptr`），无缝复用 5 帧预热。详见 [`fastgeo-streaming.md`](./fastgeo-streaming.md)。 |
| **WorldPartition $\rightarrow$ `PCG` / `Mass`** | `UPCGGenSourceWPStreamingSource`、`UMassRepresentationProcessor` | 共享同一套 `FWorldPartitionStreamingSource`；PCG 查询 Cell 就绪度避免悬空生成，Mass 通过 `IsCollisionLoaded` 判定是否允许水合带碰撞的近景 `AActor`。详见 [`pcg.md`](./pcg.md)、[`mass-entity-lod.md`](./mass-entity-lod.md)。 |
| **NRE 对应模块** | [`engine-world`](../../modules/engine-world.md) | 对应本引擎的世界分区流送调度与开放世界 Cell 生命周期管理，可借鉴 Hilbert R-Tree、量化跳帧与 5 帧资源预热状态机。 |

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 核实表

| CVar 名称 | 源码默认值 | 所属源文件 | 作用说明 |
| --- | --- | --- | --- |
| `wp.Runtime.UpdateStreaming.EnableOptimization` | `true` | `WorldPartitionStreamingPolicy.cpp` | 开启基于量化位姿与纪元哈希的流送评估跳帧优化 |
| `wp.Runtime.UpdateStreaming.EnableAsyncUpdate` | `false` | `WorldPartitionStreamingPolicy.cpp` | 将 `UpdateStreamingStateInternal` 卸载至 `UE::Tasks` 工作线程异步执行 |
| `wp.Runtime.UpdateStreaming.ForceUpdateFrameCount` | `0` | `WorldPartitionStreamingPolicy.cpp` | 强制间隔帧数执行流送更新（`0` 表示关闭） |
| `wp.Runtime.UpdateStreaming.LocationQuantization` | `400` | `WorldPartitionStreamingSource.cpp` | 流送源位置变化量化阈值（cm），小于此值不刷新哈希 |
| `wp.Runtime.UpdateStreaming.RotationQuantization` | `10` | `WorldPartitionStreamingSource.cpp` | 流送源旋转变化量化阈值（度） |
| `wp.Runtime.RuntimeSpatialHashCellToSourceAngleContributionToCellImportance` | `0.4f` | `WorldPartitionRuntimeCellDataSpatialHash.cpp` | SpatialHash 视线角度因子幂指数 $\gamma$ |
| `wp.Runtime.SlowStreamingRatio` | `0.25f` | `WorldPartitionRuntimeHash.cpp` | 慢流送基础距离比阈值（配合 `WarningFactor = 2.0f` 构成 `0.50` 警告线） |
| `wp.Runtime.BlockOnSlowStreaming` / `BlockOnSlowStreamingRatio` | `1` / `0.25f` | `WorldPartitionStreamingPolicy.cpp` / `Hash.cpp` | 启用慢流送强同步阻塞及触发距离比阈值 |
| `wp.Runtime.HLOD.WarmupEnabled` | `1` | `HLODRuntimeSubsystem.cpp` | 总开关：控制 HLOD 切换前是否启用资源驻留预热 |
| `wp.Runtime.HLOD.WarmupNumFrames` | `5` | `HLODRuntimeSubsystem.cpp` | 预热延迟帧数；置 `0` 禁用预热 |
| `wp.Runtime.HLOD.WarmupVT` / `WarmupNanite` | `1` / `1` | `HLODRuntimeSubsystem.cpp` | 分别开关 VT 物理页与 Nanite 页预取 |
| `wp.Runtime.HLOD.WarmupVTScaleFactor` / `WarmupVTSizeClamp` | `2.0f` / `2048` | `HLODRuntimeSubsystem.cpp` | VT 预取像素放缩系数与最大像素安全钳位上限 |

### 6.2 编译特性宏与关键源码锚点

* `UE_TRACE_WORLD_STREAMING_PRIORITY_ENABLED`：在 `WorldPartitionStreamingPolicy.cpp` 中控制是否记录 Cell 归一化优先级至 Unreal Insights World Streaming 通道。
* `WITH_EDITOR` / `WITH_EDITORONLY_DATA`：完整剔除编辑器期 `FWorldPartitionActorDesc`、OFPA 对象映射（`FWorldPartitionRuntimeCellObjectMapping`）与 HLOD 构建统计数据，大幅缩减打包后运行时内存占用。
* **关键核实锚点**：
  * `[UE5.10] Engine/Source/Runtime/Engine/Private/WorldPartition/RuntimeHashSet/RuntimePartitionLHGrid.cpp`（`FCellCoord::GetLevelForBox` L38–L60）
  * `[UE5.10] Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeCellData.cpp`（`AppendStreamingSourceInfo` & `SortCompare` L58–L135）
  * `[UE5.10] Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp`（`UpdateStreamingState` & `OnStreamingStateUpdated` L350–L818）
  * `[UE5.10] Engine/Source/Runtime/Engine/Private/WorldPartition/HLOD/HLODRuntimeSubsystem.cpp`（`PrepareToWarmup`、`CanMakeVisible`/`CanMakeInvisible`、`OnBeginRenderViews` L753–L1025）
