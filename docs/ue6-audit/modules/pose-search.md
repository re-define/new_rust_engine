# `PoseSearch` & `UAFPoseSearch` — 运动匹配特征管道、MAD/PCA/KD-Tree/VP-Tree 检索与多角色交互对齐

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [UAF 核心运行时](./uaf-runtime.md) · [Chooser/StateTree/Warping](./chooser-statetree-warping.md) · [NRE 对标：`engine-uaf`](../../modules/engine-uaf.md)

---

## 1. 模块定位与核心职责

`PoseSearch`（`[UE5.10] Engine/Plugins/Animation/PoseSearch/`）与 UAF 集成层 `UAFPoseSearch`（`[UE5.10] Engine/Plugins/Experimental/UAF/UAFPoseSearch/`）构成了 Unreal Engine 5.10 / 6.0 的**数据驱动运动匹配（Motion Matching）与多角色交互匹配引擎**。它通过将大量动作捕捉片段离线索引为高维归一化特征数据库，在运行时每一帧（或按需）根据角色当前骨骼姿态历史与未来期望轨迹执行近似/精确最近邻检索，取代传统爆炸增长的手工 Locomotion 状态机。

### 核心职责

1. **多通道可组合特征 Schema（`UPoseSearchSchema`）**：支持 14 种核心特征通道（轨迹、复合姿态、位置、速度、朝向、相位、16 字节对齐填充、事件倒计时、曲线、距离、分组、采样时间、排列时间、防双腿交叉过滤）及 `UAFPoseSearch` 新增的 3 种 RigVM 变量特征通道；原生支持多角色 Role 骨架列表（`TArray<FPoseSearchRoledSkeleton>`）。
2. **离线 DDC 索引与离群值鲁棒标准化（`PoseSearchDerivedData`）**：在派生数据缓存（DDC）异步构建期完成 30 Hz 默认采样、离线镜像展开、基于 **平均绝对偏差（MAD）** 的稳健缩放、**跨 CPU 逐比特确定性协方差矩阵**与特征值分解 PCA 降维，以及特征去重压缩。
3. **双空间检索索引（`FKDTree` & `FVPTree`）与 SIMD 精排**：默认在低维 PCA 空间利用 `nanoflann` KD-Tree 搭配大顶堆召回 Top-$k$ 候选，或在原特征空间使用度量球树 `FVPTree` 借三角不等式剪枝，随后经 16 字节对齐 SIMD 核 `EvaluatePoseKernel` 计算含代价偏置与过滤器的全维精确代价。
4. **多角色交互岛与 UAF 线程安全对齐（`InteractionIsland` & `InteractionAlign`）**：`UPoseSearchInteractionSubsystem` 将邻近交互角色聚类为 `FPoseSearchInteractionIsland`，组合搜索 `UMultiAnimAsset` 并按贪心优先级分配互不冲突的角色；`UAFPoseSearch` 通过 `FAnimNextInteractionIslandDependency` 编排 Tick 前置依赖，再由 `FUAFPoseSearchInteractionAlignNode` 在 Worker Thread 并发读取对齐变换覆写根运动。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` 本地源码）

```text
Engine/Plugins/Animation/PoseSearch/Source/Runtime/
├── PoseSearch.Build.cs
├── Public/PoseSearch/
│   ├── PoseSearchSchema.h                              # UPoseSearchSchema、FPoseSearchRoledSkeleton、SampleRate=30
│   ├── PoseSearchDatabase.h                            # UPoseSearchDatabase、EPoseSearchMode、代价偏置与 KNN 参数
│   ├── PoseSearchIndex.h                               # FPoseMetadata (紧凑位域)、FSearchIndexAsset、FSearchIndex
│   ├── PoseSearchCost.h                                # FPoseSearchCost (Shipping 仅 4B TotalCost)
│   ├── KDTree.h                                        # nanoflann 封装、FKNNMaxHeapResultSet / FFilteredKNNMaxHeapResultSet
│   ├── VPTree.h                                        # FVPTree、16B FVPTreeNode、内联堆与非递归遍历栈
│   ├── PoseSearchHistory.h / PoseSearchContext.h       # 姿态/轨迹历史缓冲与 FSearchContext 查询上下文
│   ├── PoseSearchFilter.h / PoseSearchConstraints.h    # IPoseSearchFilter、可选/禁选索引集合
│   ├── PoseSearchFeatureChannel_*.h                    # 全部 14 个核心特征通道 (Trajectory/Pose/Position/Velocity/Heading/Phase/Padding/TimeToEvent/Curve/Distance/Group/SamplingTime/PermutationTime/FilterCrashingLegs)
│   ├── MultiAnimAsset.h / PoseSearchInteractionAsset.h # 多角色动画资产与加权参考系对齐求解
│   ├── PoseSearchInteractionIsland.h                   # 多角色交互岛与组合搜索分配
│   └── PoseSearchInteractionSubsystem.h                # 世界级交互子系统与 GetResult_AnyThread
└── Private/
    ├── PoseSearchDerivedData.cpp                       # FMeanDeviationCalculator (MAD) + 确定性协方差 PCA + DDC
    ├── PoseSearchDatabase.cpp                          # SearchPCAKDTree / SearchVPTree / SearchBruteForce / EvaluatePoseKernel
    ├── PoseSearchAssetIndexer.cpp                      # 资产离线采样、CostAddend 烘焙与镜像索引展开
    ├── KDTree.cpp                                      # nanoflann L2_Simple_Adaptor 适配与迭代建树校验
    └── PoseSearchInteractionIsland.cpp / PoseSearchInteractionAsset.cpp

Engine/Plugins/Experimental/UAF/UAFPoseSearch/Source/UAFPoseSearch/
├── UAFPoseSearch.Build.cs
├── Public/{IPoseHistory.h, PoseHistoryEvaluation.h}
├── Internal/AnimNode/{MotionMatchingNode.h, IUAFAnimNodePoseHistory.h}
└── Private/
    ├── MotionMatchingTrait.{h,cpp}                     # UAFAnimGraph Motion Matching Trait
    ├── HistoryCollectorTrait.{h,cpp}                   # UAF 姿态历史采集 Trait
    ├── AnimNode/UAFPoseSearchInteractionAlignNode.{h,cpp} # 多角色交互对齐节点与 PostAnimOp
    ├── AnimNextInteractionIslandDependency.{h,cpp}     # 交互岛 <-> UUAFComponent PrePhysics Tick 依赖桥
    └── PoseSearchFeatureChannel_{DistanceFromAnimNextVar,HeadingFromVar,PositionFromVar}.{h,cpp}
```

### 2.2 全部 14 + 3 个特征通道索引

| 分类 | 通道类名（前缀 `UPoseSearchFeatureChannel_`） | 特征含义与工程要点 |
| :--- | :--- | :--- |
| **运动轨迹与核心姿态** | `Trajectory`, `Pose`, `Position`, `Velocity`, `Heading` | 过去/未来根位置・朝向・速度轨迹；复合骨骼组及单骨位置/线速度/轴向朝向 |
| **相位与事件** | `Phase`, `TimeToEvent`, `SamplingTime`, `PermutationTime` | 周期循环相位、距 `GameplayTag` 事件时间、绝对采样时间与多排列偏移时间 |
| **曲线与关系** | `Curve`, `Distance`, `Group` | 动画曲线值、跨 Role 相对距离（多角色核心特征）、通道分组权重与共享归一化作用域 |
| **性能与约束过滤** | `Padding`, `FilterCrashingLegs` | `bAddDataPadding` 注入的 16 字节 SIMD 对齐填充通道；防双腿交叉打结运行时过滤器 |
| **UAF RigVM 扩展** | `DistanceFromAnimNextVar`, `HeadingFromVar`, `PositionFromVar` | 位于 `UAFPoseSearch`，直接绑定 UAF RigVM 外部变量参与特征距离度量 |

### 2.3 核心数据结构与紧凑位布局

#### 1. `FPoseMetadata` 紧凑位域打包（`PoseSearchIndex.h:21-33`）

数据库中每一帧采样姿态均附带一条紧凑元数据记录，压低 L2/L3 缓存占用：

| 字段 | 类型与位宽 | 取值上限 / 说明 |
| :--- | :--- | :--- |
| `ValueOffset` | `uint32 : 27` | 指向特征矩阵的 float 起始偏移，最大索引 $2^{27} - 1 = 134{,}217{,}727$ |
| `AssetIndex` | `uint32 : 20` | 指向 `FSearchIndexAsset` 数组下标，最大支持 $2^{20} - 1 = 1{,}048{,}575$ 条索引资产 |
| `bBlockTransition` | `bool : 1` | 标记该采样帧落入 `BlockTransition` 通知区间，禁止外部跳转至此帧 |
| `CostAddend` | `FFloat16` (16 bit) | 离线烘焙的半精度基础代价偏置（融合 `BaseCostBias`、Notify 覆写与 `LoopingCostBias`） |

#### 2. `FPoseSearchCost` 与 `FVPTreeNode` 内存布局

| 结构体 | 字段与字节大小 | 说明 |
| :--- | :--- | :--- |
| **`FPoseSearchCost`** (`PoseSearchCost.h:9-103`) | Shipping: `float TotalCost = MAX_flt` (**4 B**)；Editor: 另增 4 个 `float` 分解偏置 (`20 B`) | `NotifyCostAddend`、`ContinuingPoseCostAddend`、`ContinuingInteractionCostAddend`、`ContinuingContextInteractionCostAddend` 仅在 `WITH_EDITORONLY_DATA` 保留供 Rewind Debugger 诊断 |
| **`FVPTreeNode`** (`VPTree.h:30-76`) | `int32 Index` (4B) + `float Distance` (4B) + `int32 LeftIndex` (4B) + `int32 RightIndex` (4B) = **16 B** | 恰好 4 个节点占满一条 64 B 缓存行；`Distance` 为优势点划分中位球半径 $\mu$ |
| **`FSearchIndexAsset`** (`PoseSearchIndex.h:87-155`) | `SourceAssetIdx`, `bMirrored`, `bLooping`, `bDisableReselection`, `PermutationIdx`, `BlendParameterX/Y`, `FirstPoseIdx`, `FirstSampleIdx`, `LastSampleIdx`, `ToRealTimeFactor` | 单个源动画若开启镜像/BlendSpace 网格采样/多排列，会离线展开为多条独立的 `FSearchIndexAsset` |

---

## 3. 核心算法原理与数学公式

### 3.1 离群值鲁棒 MAD 特征归一化（`PoseSearchDerivedData.cpp:350-424`）

不同物理量纲（如厘米级骨骼位置、cm/s 速度、无量纲朝向向量与弧度相位）直接求 L2 距离会导致大尺度通道吞噬小尺度通道。`FMeanDeviationCalculator` 明确援引 Gorard (2005)，**摒弃传统 L2 标准差**（因平方会指数级放大冲刺/翻滚等极端离群动作的偏差），改用**分组欧氏平均绝对偏差（Mean Absolute Deviation, MAD）**进行修正 Z-Score 归一化：

1. 将跨数据库（含 `UPoseSearchNormalizationSet` 中所有共享同构特征语义的数据库）的同组通道样本拼接为矩阵 $\mathbf{X}_g \in \mathbb{R}^{N \times d_g}$，计算通道质心与平均欧氏偏差：

$$\bar{\mathbf{x}}_g = \frac{1}{N}\sum_{i=1}^{N} \mathbf{x}_{i,g}, \qquad \hat{d}_g = \frac{1}{N}\sum_{i=1}^{N} \left\|\mathbf{x}_{i,g} - \bar{\mathbf{x}}_g\right\|_2$$

2. **防除零下限退回**（`MinFeatureMeanDeviation = 0.1f`）：若某特征几乎静止（$\hat{d}_g \le 0.1$），为避免噪声被无限放大，直接令偏差因子回退为 $1.0$：

$$d_g = \begin{cases} \hat{d}_g, & \hat{d}_g > 0.1 \\ 1.0, & \hat{d}_g \le 0.1 \end{cases}$$

3. 合并设计师通道权重 $w_j$ 与归一化偏差，离线预计算平方根权重向量 `WeightsSqrt`：

$$w_{\text{sqrt},j} = \frac{\sqrt{w_j}}{d_j}$$

运行时查询与数据库特征无需逐帧做除法，只需在点差向量上乘以 `DynamicWeightsSqrt` 后求平方和即可完成等价加权归一化度量。

---

### 3.2 跨 CPU 确定性协方差 PCA 降维与 Parseval 定理分析（`PoseSearchDerivedData.cpp:737-860`）

1. **加权中心化**：设原始特征矩阵 $\mathbf{X} \in \mathbb{R}^{N \times D}$，逐列乘以平方根权重并中心化：

$$\tilde{\mathbf{X}} = \mathbf{X} \odot \mathbf{w}_{\text{sqrt}}, \qquad \boldsymbol{\mu} = \frac{1}{N}\sum_{i=1}^{N} \tilde{\mathbf{x}}_i, \qquad \mathbf{C} = \tilde{\mathbf{X}} - \mathbf{1}\boldsymbol{\mu}^\top$$

2. **确定性列点积协方差矩阵**：UE 5.10 刻意**避免调用 `Eigen` 矩阵乘法 $\mathbf{C}^\top \mathbf{C}$**——因为 Eigen 会在运行时探测本机 CPU L1 缓存大小以决定 GEMM 分块尺寸，导致不同机器上浮点加法归约顺序出现末尾 bit 差异，经特征分解放大后破坏多机共享 DDC 缓存与烹饪确定性。源码显式改为只依赖向量长度的逐对列点积（对称填满上/下三角）：

$$\Sigma_{rc} = \Sigma_{cr} = \frac{1}{N - 1} \sum_{i=1}^{N} C_{ir} C_{ic} \qquad (0 \le r \le c < D)$$

3. **特征分解与正交投影**：通过 `Eigen::SelfAdjointEigenSolver` 求全部特征值/特征向量并按特征值降序排列，选取前 $K$（`NumberOfPrincipalComponents`，默认 `4`，范围 $[1, 64]$）个标准正交特征向量构成投影矩阵 $\mathbf{P} \in \mathbb{R}^{D \times K}$（满足 $\mathbf{P}^\top \mathbf{P} = \mathbf{I}_K$）。离线特征投影与在线查询投影/重构为：

$$\mathbf{z}_i = (\tilde{\mathbf{x}}_i - \boldsymbol{\mu})\mathbf{P}, \qquad \mathbf{q}_{\text{PCA}} = (\mathbf{q}\odot\mathbf{w}_{\text{sqrt}} - \boldsymbol{\mu})\mathbf{P}, \qquad \hat{\mathbf{x}}_i = (\mathbf{z}_i\mathbf{P}^\top + \boldsymbol{\mu}) \oslash \mathbf{w}_{\text{sqrt}}$$

4. **Parseval 能量守恒与 UE 5.10 检索策略的精确辨析**：
   由正交补空间分解与 Parseval 恒等式，任意全维加权平方距离必然大于等于其在前 $K$ 维正交主成分子空间中的平方距离：

$$\|\tilde{\mathbf{x}}_i - \tilde{\mathbf{q}}\|_2^2 = \|(\tilde{\mathbf{x}}_i - \tilde{\mathbf{q}})\mathbf{P}\|_2^2 + \|(\tilde{\mathbf{x}}_i - \tilde{\mathbf{q}})\mathbf{P}_\perp\|_2^2 \ge \|\mathbf{z}_i - \mathbf{q}_{\text{PCA}}\|_2^2$$

   > **源码核实精度区分**：
   > - **`[UE5.10]` `SearchPCAKDTree` 采用两阶段近似召回 + 精排**：阶段一在 $K$ 维 PCA 空间用 `nanoflann` KD-Tree（`KDTreeMaxLeafSize = 16`）搭配 `FKNNMaxHeapResultSet` 召回近似最近的 $k = \text{KDTreeQueryNumNeighbors}$（默认 `200`）个候选（可选离线阈值去重 `PCAValuesPruningSimilarityThreshold` 展开后受 `KDTreeQueryNumNeighborsWithDuplicates` 限流）；阶段二对这 $k$ 个候选调用 SIMD `EvaluatePoseKernel` 计算全维精确代价。当设 `KDTreeQueryNumNeighbors = 1` 时，引擎直接剥离 `SearchIndex.Values` 仅保留 `PCAValues`，以极小内存做纯低维近似检索。
   > - **精确 Parseval 分支定界（Exact Parseval Pruning）**：若希望 100% 保证召回全局最优解而不依赖经验 $k=200$，可将上述 Parseval 不等式与子树 AABB 结合作为分支定界下界 $\mathrm{LB}_{\text{AABB}}(\mathbf{q}_{\text{PCA}}) + b_{\min} > C_{\text{best}}$ 实施安全剪枝（这也是 NRE `engine-uaf` `PcaKdTreeIndex` 所采用的精确剪枝路径）。

---

### 3.3 `FKDTree` 与 `FVPTree` 空间检索剪枝算法

1. **`FKDTree`（`KDTree.h`, `KDTree.cpp`）**：基于 `nanoflann::KDTreeSingleIndexAdaptor`（`L2_Simple_Adaptor`）在 `PCAValues` 上建树。遍历维护一个定长栈分配大顶堆 `FKNNMaxHeapResultSet`（通过 `FMemory_Alloca` 零堆分配），仅当查询点到分割超平面的平方距离小于当前堆顶第 $k$ 大平方距离时才下探远侧子树；当存在禁选姿态索引且未启用 PCA 去重时，直接向 KD-Tree 传入 `FFilteredKNNMaxHeapResultSet` 在叶节点扫描阶段即时跳过非法姿态。
2. **`FVPTree`（Vantage-Point Tree，`VPTree.h:202-355`）**：直接工作在原始高维特征空间，不依赖 PCA 线性降维，适用于高度非线性流形动作库。
   - **度量空间三角不等式要求**：为保证三角不等式 $|d(q, x) - d(v, x)| \le d(q, v)$ 严格成立，`FVPTreeDataSource::GetDistance` 必须返回**开方后的欧氏距离** $d(\mathbf{a}, \mathbf{b}) = \sqrt{\sum_j ((a_j - b_j) w_{\text{sqrt},j})^2}$。
   - **零堆分配非递归迭代剪枝**：使用 `TInlineAllocator<512>` 的显式栈 `NodesToSearch` 与 `TInlineAllocator<256>` 的最大堆 `FVPTreeResultSet`。设当前优势点为 $v$、中位划分半径为 $\mu = \text{Node.Distance}$、当前第 $k$ 近邻距离上界为 $\tau = \text{ResultSet.GetWorstDistance}()$，则左右子树入栈判据为：

$$\text{探索左子树（球内 } d(v,x) \le \mu\text{）} \iff d(v, q) < \mu + \tau$$

$$\text{探索右子树（球外 } d(v,x) \ge \mu\text{）} \iff d(v, q) \ge \mu - \tau$$

   复杂度方面，平衡树高为 $O(\log N)$；在低本征维数动作流形上查询期望访问 $O(k \log N)$ 个节点，远低于 `BruteForce` 的 $O(ND)$。

---

### 3.4 完整总代价函数、早退条件与镜像机制核实

核实自 `PoseSearchCost.h:21`、`PoseSearchDatabase.h:542-566`、`PoseSearchDatabase.cpp:187, 2106`：

$$C_{\text{total}}(p, q) = \sum_{j=1}^{D} \Bigl((p_j - q_j)\, w_{\text{dyn,sqrt},j}\Bigr)^2 + C_{\text{meta}}(p) + C_{\text{cont\_pose}} + C_{\text{cont\_inter}} + C_{\text{cont\_ctx\_inter}}$$

| 代价分量 | 默认值 | 计算时机与覆盖机制 |
| :--- | :--- | :--- |
| 特征不相似度 $\sum ((p_j - q_j) w_{\text{dyn,sqrt},j})^2$ | $\ge 0$ | 运行时 `CompareFeatureVectors<bAlignedAndPadded>`（开启 `bAddDataPadding` 时走 16 字节对齐 SIMD 向量化路径） |
| $C_{\text{meta}}$（`FPoseMetadata::CostAddend`） | `BaseCostBias = 0.f`；循环再加 `LoopingCostBias = -0.005f` | 离线烘焙为 `FFloat16`；若采样帧落在 `UAnimNotifyState_PoseSearchModifyCost` 区间内则被 Notify 覆写 |
| $C_{\text{cont\_pose}}$（`ContinuingPoseCostBias`） | `-0.01f`（排除出 DDC Hash） | 仅作用于正在播放的持续姿态，抑制相邻帧高频抖动切换；可被 `UAnimNotifyState_PoseSearchOverrideContinuingPoseCostBias` 覆盖 |
| $C_{\text{cont\_inter}}$ / $C_{\text{cont\_ctx\_inter}}$ | `0.f` / `0.f` | 多角色交互延续偏置（同角色分配 / 同参演 Actor 组合） |

- **数据库级整库早退（`PoseSearchDatabase.cpp:2106`）**：因特征平方和非负，整个数据库任意姿态的代价下界必不小于 `MinCostAddend + ContinuingPoseCostAddend + ContinuingInteractionCostAddend + ContinuingContextInteractionCostAddend`。一旦先期 `SearchContinuingPose` 或前置数据库已获得更优解，满足以下条件时直接跳过整库索引遍历：

$$C_{\text{best}} \le C_{\text{meta},\min} + C_{\text{cont\_pose}} + C_{\text{cont\_inter}} + C_{\text{cont\_ctx\_inter}}$$

- **镜像机制源码核实**：UE 5.10 **不存在**独立的运行时 `MirrorMismatchCostBias` 参数。配置在 `FPoseSearchRoledSkeleton::MirrorDataTable` 上的镜像表在离线索引阶段直接将资产展开为两条独立 `FSearchIndexAsset`（`bMirrored = false` 与 `bMirrored = true`），运行时镜像与非镜像姿态平等参与检索，其切换阻力完全由骨架特征差异与 `ContinuingPoseCostBias` 自然主导。
- **过滤与标签机制**：`UPoseSearchDatabase::Tags`（`TArray<FName>`）供上游 Chooser/RigUnit（`RigUnit_PoseSearchDatabaseGetTags`）按语义筛选库集合；运行时 `FSearchFilters` 组合 `FSelectableAssetIdx`（白名单资产）、`FNonSelectableIdx`（禁用重选区间/排除资产）、`bBlockTransition` 位以及通道级过滤器（如 `FilterCrashingLegs`）过滤候选姿态。

---

### 3.5 多角色 `InteractionIsland` 求解与 `InteractionAlign` 根对齐数学

1. **多角色贪心无冲突分配（`PoseSearchInteractionIsland.cpp:194-262`）**：
   `UPoseSearchInteractionSubsystem` 按空间邻近与可用性将交互角色聚类为 `FPoseSearchInteractionIsland`。岛内枚举候选 Role 组合并执行多 Role `UPoseSearchDatabase` 搜索，随后对所有搜索结果执行稳定排序（`StableSort`），优先级严格为：**有效性 `IsValid` → 参与角色数 `NumRoles` 降序（优先满足高人数协同交互）→ `PoseCost` 升序**。最后遍历排序列表，利用 `VisitedAnimContexts` 集合贪心锁死不重叠的角色组合。
2. **加权参考系对齐（`UPoseSearchInteractionAsset.cpp:50-167`）**：
   设多角色平移权重归一化为 $\hat{w}_{t,i}$、旋转权重归一化为 $\hat{w}_{r,i}$：
   - 计算角色世界加权参考质心 $\mathbf{p}_{\text{ref}} = \sum_i \hat{w}_{t,i} \mathbf{p}_i$（支持最多 3 轮高度与 `WarpingBankingWeight` 倾斜迭代）；
   - 将资产参考质心经当前角色根骨变换映射到世界得 $\mathbf{p}_{\text{ref,asset}}$，构造位移向量 $\mathbf{d}_{\text{asset}} = \mathbf{p}_{\text{ref,asset}} - \mathbf{p}_i$ 与 $\mathbf{d}_{\text{world}} = \mathbf{p}_{\text{ref}} - \mathbf{p}_i$，分别提取水平 Yaw 与俯仰 Pitch 最短弧旋转 $\Delta q_{\text{yaw}}, \Delta q_{\text{pitch}}$，沿 $\mathbf{d}_{\text{world}}$ 保持资产距参考质心距离求得完全对齐根变换：

$$\mathbf{p}_{i,\text{aligned}} = \mathbf{p}_{\text{ref}} - \mathbf{d}_{\text{world}} \frac{\|\mathbf{d}_{\text{asset}}\|_2}{\|\mathbf{d}_{\text{world}}\|_2}, \qquad q_{i,\text{aligned}} = q_i \cdot \Delta q_{\text{yaw}} \cdot \Delta q_{\text{pitch}}$$

3. **UAF 根运动覆写（`UAFPoseSearchInteractionAlignNode.cpp:75-96, 123-180`）**：
   在有效对齐时间窗 `[SpanStartTime, SpanEndTime]` 内，首帧调用 `InteractionSubsystem->GetResult_AnyThread` 获取 `FullAlignedActorRootBoneTransforms[RoleIndex]` 作为 `WarpEnd`，记录当前根变换为 `WarpStart`。每帧按缓动进度 $\alpha$ 混合并覆写 `FPoseValueBundle` 中的 `IAnimRootMotionProvider::AttributeName` 属性（未开启平移或旋转扭曲的分量保留原始动画增量）：

$$T_{\text{curr}} = \operatorname{Blend}(T_{\text{start}}, T_{\text{end}}, \alpha), \qquad T_{\text{root\_motion}} = T_{\text{curr}} \cdot T_{\text{context}}^{-1}$$

---

## 4. 运行逻辑与执行流

### 4.1 离线索引构建与运行时 Motion Matching 查询全流程

```mermaid
flowchart TD
    subgraph OFFLINE["离线 DDC 索引构建 (PoseSearchDerivedData)"]
        S0["UPoseSearchSchema (30Hz, 14 通道, MirrorDataTable)"] --> S1["PoseSearchAssetIndexer 采样与镜像展开 -> FSearchIndexAsset & FPoseMetadata"]
        S1 --> S2["FMeanDeviationCalculator 计算分组 MAD -> WeightsSqrt"]
        S2 --> S3["确定性列点积协方差 -> Eigen 特征分解 -> 前 K 主成分 PCAProjectionMatrix"]
        S3 --> S4["构建 FKDTree (PCA空间) 或 FVPTree (原空间) + 可选阈值去重"]
    end

    subgraph RUNTIME["运行时单帧检索 (Worker Thread / PT)"]
        R0["构建查询向量 QueryValues (PoseHistory + Mover未来轨迹 + RigVM变量)"] --> R1["先评估 ContinuingPoseCost -> 播种紧致上界 C_best"]
        R1 --> R2{"数据库早退判定: C_best <= MinCostAddend + Biases?"}
        R2 -- "是" --> SKIP["跳过整库搜索"]
        R2 -- "否" --> R3{"EPoseSearchMode 分派"}
        R3 -- "PCAKDTree" --> KD["投影至 PCA 空间 -> FKDTree 召回 Top-K (默认200)"]
        R3 -- "VPTree" --> VP["原特征空间 -> FVPTree 三角不等式剪枝召回 Top-K"]
        R3 -- "BruteForce" --> BF["全量遍历非禁选姿态"]
        KD --> KERNEL["EvaluatePoseKernel: 16B SIMD 全维精算 + SearchFilters + 代价偏置"]
        VP --> KERNEL
        BF --> KERNEL
        KERNEL --> OUT["输出最优 FPoseSearchBlueprintResult -> BlendStack / DeadBlending"]
    end
```

### 4.2 多角色 `InteractionIsland` 与 `UAF` 跨线程依赖时序

```mermaid
sequenceDiagram
    autonumber
    participant GT as Game Thread
    participant ISL as FPoseSearchInteractionIsland (Tick)
    participant WT1 as Character A UUAFComponent (WT)
    participant WT2 as Character B UUAFComponent (WT)

    GT->>ISL: 注册交互意图与可用数据库 (UPoseSearchInteractionSubsystem)
    GT->>ISL: FAnimNextInteractionIslandDependency 建立 Prerequisite 边
    ISL->>ISL: 聚类交互岛 -> 组合搜索多 Role 数据库
    ISL->>ISL: 贪心分配无冲突组合 (Valid > NumRoles > PoseCost)
    ISL->>ISL: CalculateWarpTransforms 计算各角色 FullAlignedTransforms
    Note over ISL,WT2: Tick Prerequisite 屏障解除，参演角色并发进入 PrePhysics
    par 参演角色并发求值 (Worker Threads)
        WT1->>ISL: GetResult_AnyThread(AnimContextA)
        WT1->>WT1: FUAFPoseSearchInteractionAlignNode 覆写根运动属性
    and
        WT2->>ISL: GetResult_AnyThread(AnimContextB)
        WT2->>WT2: FUAFPoseSearchInteractionAlignNode 覆写根运动属性
    end
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖表（核实自 `[UE5.10]`）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames`（Runtime） | 编辑器依赖 |
| :--- | :--- | :--- | :--- |
| **`PoseSearch`** | `AnimationCore`, `AnimGraphRuntime`, `BlendStack`, `Chooser`, `Core`, `CoreUObject`, `Engine`, `TraceLog` | `AnimationWarpingRuntime`, `DeveloperSettings`, `GameplayTags`, `MotionWarping`, `RewindDebuggerRuntimeInterface` | `AnimationModifiers`, `AnimationBlueprintLibrary`, `DerivedDataCache`, `RigVM`, `RigVMDeveloper`, `UnrealEd` |
| **`UAFPoseSearch`** | `Chooser`, `Core`, `CoreUObject`, `Engine`, `EvaluationNotifiesRuntime`, `HierarchyTableAnimationRuntime`, `HierarchyTableRuntime`, `PoseSearch`, `RigVM`, `UAF`, `UAFAnimGraph`, `UAFAnimNode`, `UAFMirroring` | *(核心全置于 Public)* | *(独立 UncookedOnly / Editor 模块)* |

### 5.2 上下游契约与跨线程同步边界

- **上游输入**：
  - `Chooser`（[Chooser 手册](./chooser-statetree-warping.md)）：根据移动状态与标签动态选出候选 `UPoseSearchDatabase` 集合；
  - `Mover` / `MoverAnimNext`（[Mover 手册](./mover.md)）：供给组件空间过去+未来轨迹（`GetMotionMatchingTrajectory`），或在 PT 固定步长内直接调用 `MotionMatchingNode`；
  - `HistoryCollectorTrait` / `UAFPoseHistoryNode`：在求值流末尾环形记录近期关键骨骼位姿与速度历史。
- **下游输出**：选定资产、精确起始时间与镜像标志交给 `BlendStack`、`Inertialization` / `DeadBlending`（[UAF Runtime](./uaf-runtime.md)）执行无跳变过渡，对齐根运动交由 `UAFWarping` / `Mover` 驱动位移。
- **线程安全边界**：
  - `UPoseSearchDatabase::GetSearchIndex()` 在运行时严格只读（`PostLoad` 异步构建由 `FAsyncPoseSearchDatabasesManagement` 守卫），查询工作缓冲区（`DynamicWeightsSqrtBuffer`, `Results`, `SortedResultsIndexes`）全部通过 `FMemory_Alloca` 在当前工作线程栈上分配，零锁零堆分配；
  - 多角色场景下，`FAnimNextInteractionIslandDependency` 强制在 `FPoseSearchInteractionIsland` 的 Tick 与每个参演角色 `UUAFComponent` 的 `PrePhysics` Tick 间建立前后置依赖，确保 `GetContextTransform(AnimContext, false)` 与 `GetResult_AnyThread` 绝对无数据竞争。

### 5.3 `NewRustEngine` 对应模块对照

对应 [`engine-uaf`](../../modules/engine-uaf.md) 的 `motion_bank`（`pose_search/{features,database,index}.rs`）：
- NRE 已实现多通道特征提取（含 6D 连续骨骼旋转）、通道共享方差归一化、**精确 Parseval 下界分支定界 `PcaKdTreeIndex`**（24 轮幂迭代 + Gram-Schmidt + Hotelling 紧缩）与 **`VpTreeIndex`**、延续姿态播种早退、禁选/代价窗口与 `MirrorBoneTable`；
- 差距在于 NRE 尚未实现 UE 5.10 的 **MAD 离群值鲁棒归一化**、**`UPoseSearchNormalizationSet` 跨库联合归一化**以及**多角色 `InteractionIsland` + `InteractionAlign`** 协同对齐求解器。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 关键 CVar 与默认值（源码核实）

| CVar 名称 | 作用说明 | 源码位置（`[UE5.10]`） |
| :--- | :--- | :--- |
| `a.MotionMatch.CompareAgainstBruteForce` | 运行时将 KD-Tree / VP-Tree 结果与暴力搜索逐帧比对以验证召回精度 | `PoseSearchDatabase.cpp:58` |
| `a.MotionMatch.ValidateKNNSearch` | 校验 PCA KD-Tree KNN 搜索与过滤一致性 | `PoseSearchDatabase.cpp:61` |
| `a.MotionMatch.ProfileMaxHeapKNNSearch` | 对比 `FKNNMaxHeapResultSet` 与旧 `FKNNResultSet` 性能及输出 | `PoseSearchDatabase.cpp:64` |
| `a.MotionMatch.RequestAsyncBuildIndexOnPostLoad` | 控制数据库加载时是否异步构建索引 | `PoseSearchDatabase.cpp:70` |
| `a.MotionMatch.DebugWeightGroupID` | 仅保留指定调试权重分组的非零权重以隔离调参 | `PoseSearchDatabase.cpp:74` |
| `a.MotionMatch.Test.IterativeKDTreeConstruction` | 对比迭代式与递归式 KD-Tree 建树结果 | `KDTree.cpp:27` |
| `a.AnimNode.PoseHistory.PublishAttribute` | 是否将 PoseHistory 作为自定义动画属性发布至输出姿态（默认 `false`） | `AnimNode_PoseSearchHistoryCollector.cpp:26` |
| `a.PoseSearchInteraction.DiagnoseTickDependencies` | 启用交互岛 Tick 依赖环路诊断（重开销调试开关） | `PoseSearchInteractionIsland.cpp:28` |

### 6.2 关键默认参数与编译特性

- **Schema 默认值**：`SampleRate = 30` Hz、`DataPreprocessor = EPoseSearchDataPreprocessor::Normalize`、`NumberOfPermutations = 1`、`bAddDataPadding = false`（设为 `true` 启用 16 B 对齐 SIMD 比较内核）。
- **Database 默认值**：`PoseSearchMode = EPoseSearchMode::PCAKDTree`、`NumberOfPrincipalComponents = 4`、`KDTreeMaxLeafSize = 16`、`KDTreeQueryNumNeighbors = 200`、`ContinuingPoseCostBias = -0.01f`、`LoopingCostBias = -0.005f`、`BaseCostBias = 0.f`、`ExcludeFromDatabaseParameters = [0.f, -0.3f]`。
- **内部硬常量**：`MinFeatureMeanDeviation = 0.1f`、`FVPTreeResultSet::HeapDefaultMaxSize = 256`、`FVPTree::NodesToSearchDefaultMaxSize = 512`。
- **编译宏**：`UE_POSE_SEARCH_TRACE_ENABLED`（Rewind Debugger 候选追踪）、`VALIDATE_FINDNEIGHBORS`（VP-Tree 暴力校验，默认 `0`）。

### 6.3 源码核实索引

- `[UE5.10] Engine/Plugins/Animation/PoseSearch/Source/Runtime/Public/PoseSearch/{PoseSearchSchema.h, PoseSearchDatabase.h, PoseSearchIndex.h, PoseSearchCost.h, KDTree.h, VPTree.h}`
- `[UE5.10] Engine/Plugins/Animation/PoseSearch/Source/Runtime/Private/{PoseSearchDerivedData.cpp, PoseSearchDatabase.cpp, KDTree.cpp, PoseSearchInteractionIsland.cpp, PoseSearchInteractionAsset.cpp}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFPoseSearch/Source/UAFPoseSearch/Private/{AnimNextInteractionIslandDependency.cpp, AnimNode/UAFPoseSearchInteractionAlignNode.cpp}`
