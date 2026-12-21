# 03 · Unreal Engine 5.10 几何、材质、虚拟纹理、虚拟阴影、RDG 与 VulkanRHI 源码审计

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [01 Core/World/Mass/PCG](01-core-world-streaming-crowd.md) · [02 物理/Mover/UAF](02-physics-mover-uaf.md) · [04 UE6 光照/后处理](04-lighting-lumen-lumenpt-megalights-post.md) · [05 26模块改进方案](05-engine-gap-analysis-and-roadmap.md) · [06 《巫师 4》演示蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)

> **源码基线**：`[UE5.10]` `D:\resource\code\UnrealEngine`（提交 `e9e1a53c0`）。本文全部文件路径相对于 `D:\resource\code\UnrealEngine\`，所有 C++/HLSL 符号、位域布局、常量与数学公式均已直接对照源码核验。

> **按模块独立深读入口（8 篇独立手册）**：本篇专题涵盖的 8 大底层硬件抽象、渲染图与几何/材质/阴影子系统均已拆分为包含文件树、位布局、数学推导、运行流、`.Build.cs` 依赖边界与 CVar 索引的独立深度手册：

| 模块独立手册 | 核心覆盖范围 |
| :--- | :--- |
| [`RHI` / `RHICore` & Shader Specialization](./modules/rhi-core.md) | 硬件抽象契约、并行命令翻译与着色器特化体系 |
| [`VulkanRHI`](./modules/vulkan-rhi.md) | 现代 Vulkan 1.3+ Bindless、Sync2 屏障折叠、Timeline 多队列与硬件光追后端 |
| [`RenderCore` & `FRDGBuilder`](./modules/rendercore-rdg.md) | 声明式渲染依赖图、自动异步计算调度、瞬态显存别名与并行录制 |
| [`GPUScene`, `SceneCulling` & UE 6.0 `ISceneExtension`](./modules/gpuscene-sceneculling.md) | GPU 驱动场景表、空间哈希粗剔除与模块化渲染器架构 |
| [`Nanite`](./modules/nanite.md) | 虚拟化微多边形、Cluster DAG、Assemblies、4×4×4 体素/SGGX 与异构微几何全链路 |
| [`Substrate`](./modules/substrate.md) | 基于物理的分层材质代数、能量守恒透射与自适应 GBuffer 框架 |
| [`Virtual Texturing`](./modules/virtual-texturing.md) | 流送与运行时虚拟纹理全链路（SVT / RVT / AVT）与 GPU 反馈页表 |
| [`Virtual Shadow Maps`](./modules/virtual-shadow-maps.md) | 16K 虚拟阴影、静动页分离缓存与 SMRT / Wave-Uniform 单页 PCSS |

本文系统剖析 Unreal Engine 5.10 渲染主干中承上启下的五大核心子系统——**Nanite 虚拟几何**（含 `GPUScene` 与 `SceneCulling`）、**Substrate 物理分层材质**、**Virtual Texturing（RVT/SVT）**、**Virtual Shadow Maps（VSM）**，以及底层调度与硬件抽象层 **RenderCore RDG** 与 **VulkanRHI**。每个子系统均按 **模块作用与定位 → 核心数据结构与位布局 → 具体算法、数学公式与原理解析 → 上下游交互与跨线程/队列同步边界** 四维展开，最后以单帧端到端数据契约图贯通全链路。

---

## 1. `Nanite` 虚拟几何全景管线

### 1.1 Cluster DAG 构建、QEM 简化与单调父子割

#### (a) 模块作用与定位
`NaniteBuilder` 在离线资产构建阶段将任意高模网格转化为无裂缝、支持按页流送（Page Streaming）的多分辨率 **Cluster DAG（有向无环图）**，使运行时无需任何裙边（Skirt）或手工 LOD 过渡，即可在单帧 GPU 剔除中按屏幕空间误差（默认 1 像素）精确切出连续水密的三角形/体素/曲线集合。核心实现位于：
- `Engine/Source/Developer/NaniteBuilder/Private/ClusterDAG.{h,cpp}`（`Nanite::FClusterDAG`、`FClusterGroup`）
- `Engine/Source/Developer/NaniteBuilder/Private/Cluster.{h,cpp}`（`Nanite::FCluster`、`FCluster::SimplifyTriangles`）
- `Engine/Source/Developer/NaniteBuilder/Private/GraphPartitioner.{h,cpp}`、`BVHCluster.{h,cpp}`
- `Engine/Shaders/Shared/NaniteDefinitions.h`、`Engine/Shaders/Private/Nanite/{NaniteCullingCommon.ush,NaniteClusterCulling.usf}`

#### (b) 核心数据结构与常量约束

| 符号 / 字段 | 数值 / 类型 | 所在位置与语义 |
| --- | --- | --- |
| `NANITE_MAX_CLUSTER_TRIANGLES` | `128` | 单簇三角形上限；图划分目标区间 `[124, 128]`（`FCluster::ClusterSize`） |
| `NANITE_MAX_CLUSTER_VERTICES` | `256` | 单簇顶点数上限，保证单波前/单工作组可装入 Groupshared 内存 |
| `MinGroupSize` / `MaxGroupSize` | `8` / `32` | 每层简化分组的簇数量区间（`NANITE_MAX_CLUSTERS_PER_GROUP_TARGET = 128`） |
| `FClusterGroup::LODBounds` | `FSphere3f` | 组内全部子簇 `LODBounds` 的最小外接并集球 |
| `FClusterGroup::ParentLODError` | `float` | 组级单调父误差；根节点强制赋予 `1e10f` |
| `NANITE_CLUSTER_FLAG_STREAMING_LEAF` | bit flag | 标记该簇为流送叶节点（无更细层级或处于最细流送边界） |

#### (c) 具体算法、数学公式与原理解析

1. **叶簇图划分（Leaf Triangle Graph Partitioning）**
   在 `ClusterDAG.cpp:136-175` 中，`FGraphPartitioner` 将输入网格三角形构造成无向加权图并做递归二分，严格限制每个叶簇包含 $[124, 128]$ 个三角形：
   - 共享边邻接权重：$w_{\text{edge}} = 4 \times 65 = 260$（强偏向拓扑连通、周长最小的紧凑三角形团块，降低外边界锁死顶点数）。
   - 空间局部性近邻连边权重：$w_{\text{spatial}} = 1$（保证非流形/多壳体部件的空间聚集度，提升后续视锥与 HZB 剔除紧致性）。

2. **组划分防兄弟惩罚（Sibling-Penalized Group Partitioning）**
   在 `FClusterDAG::ReduceMesh`（`ClusterDAG.cpp:1070-1307`）的每一层归约中，将当前层簇通过 `FGraphPartitioner` 聚合成 $[8, 32]$ 个簇组成的 `FClusterGroup`。任意两簇之间的图边权重定义为：
   $$w(c_i, c_j) = N_{\text{shared\_edges}}(c_i, c_j) \cdot \begin{cases} 12, & c_i.\text{GeneratingGroupIndex} = c_j.\text{GeneratingGroupIndex} \\ 16, & c_i.\text{GeneratingGroupIndex} \ne c_j.\text{GeneratingGroupIndex} \end{cases} + 4$$
   对源自同一 `GeneratingGroupIndex` 的“兄弟簇”施加 `12 vs 16` 的刻意惩罚，迫使当前层划分边界尽可能错开上一层的组边界——上一层被锁定不可简化的外边界边，在本层变为组内共享内部边而得以折叠简化，彻底消除跨层死锁裂缝（Locked-Boundary Ridge）。

3. **尺度归一化 QEM 简化与属性二次误差权重**
   `FCluster::SimplifyTriangles`（`Cluster.cpp:956-1150`）在合并一组子簇并简化为父簇时，首先执行仅修改 IEEE-754 指数位的**无损浮点尺度归一化**以维持 QEM 矩阵条件数：
   $$s_{\text{pos}} \approx \frac{0.25}{\sqrt{A_{\text{surface}} / N_{\text{tri}}}}$$
   同时为顶点属性配置差异化二次误差权重：
   - `Normal`：$1.0$；`TangentX`：$0.0625$；`TangentYSign`：$0.5$；`Color`：$0.0625$；
   - 第 $i$ 套 `UV[i]` 权重按单三角形平均 UV 面积反比归一化：
     $$w_{\text{UV},i} = \frac{1}{128.0 \cdot \max\!\left(\sqrt{A_{\text{UV},i} / N_{\text{tri}}},\, \text{THRESH\_UVS\_ARE\_SAME}\right)}$$
   - `BoneInfluences` 权重为 $0.0$（禁止线性插值骨骼权重，强制从最近源顶点整体拷贝）；
   - UV 镜像接缝通过有符号面积注入属性不连续位：`MaterialIndexes[TriIndex] |= (SignedArea >= 0) << (UVIndex + 24)`，防止跨越镜像缝错误塌陷。
   组外边界顶点通过 `Simplifier.LockPosition` 锁死并配以 `EdgeWeight = 2.0f`。`FMeshSimplifier::Simplify` 返回归一化空间最大平方误差 $\text{MaxErrorSqr}$，还原到局部空间的世界尺度误差：
   $$\text{SimplifyError} = \frac{\sqrt{\text{MaxErrorSqr}}}{s_{\text{pos}}}$$

4. **单调父子割（Monotonic Parent-Child Cut）与屏幕误差投影**
   为保证运行时仅靠局部判定即可切出全局唯一、无缝且无重叠的割集，构建期（`ClusterDAG.cpp:1441-1607`）强加两条单调不变量：
   $$\mathcal{B}_{\text{group}} = \text{BoundingSphere}\!\left(\bigcup_{c \in \text{Children}} c.\text{LODBounds}\right)$$
   $$E_{\text{parent}} = \max\!\left(\max_{c \in \text{Children}} c.\text{LODError},\; \text{SimplifyError}\right)$$
   该组生成的所有父簇均共享**完全相同**的 $(\mathcal{B}_{\text{group}}, E_{\text{parent}})$，从而确保同组子簇要么同时被细化，要么同时被父簇替代。

   运行时（`NaniteShared.cpp:205-213`、`NaniteCullingCommon.ush:113-160`、`NaniteClusterCulling.usf:243-297`）计算视口投影因子：
   $$\text{ViewToPixels} = \frac{1}{2} M_{\text{ViewToClip}}[1][1] \cdot H_{\text{view}}, \qquad \text{LODScale} = \frac{\text{ViewToPixels}}{\text{r.Nanite.MaxPixelsPerEdge}}$$
   其中 `r.Nanite.MaxPixelsPerEdge` 默认为 `1.0f`。对任意包围球 $(\mathbf{C}, R)$（已变换至 `TranslatedWorld`，半径乘以最大非均匀缩放 `InstanceData.NonUniformScale.w`），`GetProjectedEdgeScales` 在相机坐标系下求视锥切线锥角余弦与深度的紧致极值对（正交投影退化为 $(1, 1)$）：
   - 设 $d^2 = \|\mathbf{C}\|^2$，$Z = \mathbf{V}_{\text{fwd}}\cdot\mathbf{C}$，$X = \sqrt{\max(0, d^2 - Z^2)}$，$d_T = \sqrt{\max(0, d^2 - R^2)}$；
   - 切线方向余弦边界：
     $$B_y = \frac{R X + d_T Z}{d^2}, \qquad T_y = \frac{-R X + d_T Z}{d^2}$$
     若球体包裹相机或切点落在近平面 $z_{\text{near}}$ 后方（$d^2 - R^2 < 0$ 或 $B_y d_T < z_{\text{near}}$ / $T_y d_T < z_{\text{near}}$），则改用球与近平面交圆的投影余弦修正；若可视张角跨过光轴（$R^2 - X^2 \ge \max(z_{\text{near}} - Z, 0)^2$），则 $\cos_{\max} = 1$，否则 $\cos_{\max} = B_y$；$\cos_{\min} = T_y$；
   - 输出单调区间（当 $Z + R > z_{\text{near}}$，否则 $(0, 0)$）：
     $$\text{ProjectedEdgeScales} = \Big(\max(Z - R, z_{\text{near}})\cdot \cos_{\min},\; \max(Z + R, z_{\text{near}})\cdot \cos_{\max}\Big)$$

   记保守最小缩放系数 $S_u = \text{Bounds.MeshMinDeformScale}\cdot \min(s_x, s_y, s_z)$，则：
   - **BVH 节点下钻条件（`ShouldVisitChildInternal`）**：
     $$\text{ProjectedEdgeScales}.x \le \text{LODScale} \cdot S_u \cdot \text{Slice.MaxParentLODError}$$
     （对于叶切片，额外校验上界 $\text{ProjectedEdgeScales}.y \ge \text{LODScale} \cdot S_u \cdot \text{Slice.MinLODError}$ 以提前剪枝整批过细簇）。
   - **簇绘制割条件（`SmallEnoughToDraw`）**：仅当父节点满足下钻条件且当前簇自身满足以下条件时，该簇位于割面上并进入光栅化：
     $$\text{ProjectedEdgeScales}.x > \text{LODScale} \cdot S_u \cdot \text{Cluster.LODError} \;\lor\; (\text{Cluster.Flags}\ \&\ \text{NANITE\_CLUSTER\_FLAG\_STREAMING\_LEAF})$$

#### (d) 上下游交互与同步边界
离线 `NaniteBuilder` 将 DAG 切分为固定大小的 Root Pages 与 Streaming Pages，写入 `Nanite::FResources` 并随资产序列化；运行时流送管理器（`Nanite::FStreamingManager`）根据渲染线程读回的页面请求计数，在异步 IO 线程与 Transfer 队列将缺页上传到全局 `ClusterPageData` 与 `HierarchyBuffer`，在帧首由渲染线程通过 Fixup Pass 原子修补层级节点驻留状态。

---

### 1.2 UE 5.10 自适应多级 BFS 节点剔除、双程 Hi-Z、`VisBuffer64` 与 HW/SW 分流

#### (a) 模块作用与定位
UE 5.10 对 Nanite 的核心 GPU 剔除引擎进行了架构级重构：**废弃旧版容易引发跨厂商死锁风险与 VGPR 压力过高的 Persistent Threads 单一循环（`PersistentCull`）**，替换为**自适应多级广度优先间接派发（Adaptive Multi-Level BFS Node Culling）**，并结合双程 Hi-Z 遮挡剔除、64-bit 原子 `VisBuffer64` 与基于 32 像素边长阈值的 HW/SW 双向队列分流，统一承载常规三角形、Assemblies、体素、细分曲面与曲线。核心文件：
- `Engine/Source/Runtime/Renderer/Private/Nanite/NaniteCullRaster.cpp`（`FRenderer::AddPass_NodeAndClusterCull`）
- `Engine/Shaders/Private/Nanite/{NaniteHierarchyTraversal.ush,NaniteHierarchyTraversalCommon.ush,NaniteClusterCulling.usf,NaniteCullingCommon.ush,NaniteHZBCull.ush,NaniteWritePixel.ush,NaniteDataDecode.ush}`

#### (b) 核心数据结构与精确位布局

1. **`VisBuffer64`（`R64_UINT` / `UlongType`）精确 64-bit 位布局**（`NaniteWritePixel.ush:21-97`、`NaniteDataDecode.ush:1016-1037`）
   所有不透明主视图几何通过单条 64-bit 原子最大值指令 `ImageInterlockedMaxUInt64(OutVisBuffer64, PixelPos, PackUlongType(uint2(PixelValue, DepthInt)))` 写入，利用 Reverse-Z 浮点数的 IEEE-754 正数保序特性实现无锁最近深度胜出：

   | 位区间 | 位宽 | 字段名 | 编码规则与解码说明 |
   | --- | --- | --- | --- |
   | `[63:32]` | 32 bit | `DepthInt` | `asuint(saturate(Depth))`，Reverse-Z（近为 `1.0`，远为 `0.0`），无符号整数最大值即为最近表面 |
   | `[31:8]` | 24 bit | `VisibleClusterIndex + 1` | 1-based 可见簇索引（`0` 保留表示背景空像素；解码为 `(x >> 8) - 1`） |
   | `[7:0]` | 8 bit | `TriIndex` | 图元索引：三角形 `0..127`、体素砖块内图元索引或曲线段索引（*注：细分 Patch 内部队列采用 7-bit 打包 `PackClusterIndexAndTriIndex = (VisibleClusterIndex << 7) | TriIndex`*） |

2. **`FVisibleCluster` 紧凑位打包与双向队列布局**（`NaniteDataDecode.ush:382-460`、`NaniteClusterCulling.usf:604-617`）
   `PackVisibleCluster` 按位流依次打包：`Flags`（`NANITE_NUM_CULLING_FLAG_BITS`）| `ViewId` | `InstanceId`（24b）| `PackedClusterRef`（`PageIndex` + `ClusterIndex` 扁平池索引）；启用 `NANITE_EXTENDED_VISIBLE_CLUSTERS` 时追加 `AssemblyTransformIndex`（24b）与 `DepthBucket`（总计 3 dword = 12B）；若携带 VSM 页窗口数据（`bHasPageData = true`），再追加 `vPage.x`（13b）| `vPage.y`（13b）| `Delta.x`（3b）| `Delta.y`（3b）（总计 4 dword = 16B）。
   输出缓冲 `OutVisibleClustersSWHW` 采用**两端相向生长的双向队列**：SW 簇从索引 `0` 向上递增写入，HW 簇从 `MaxVisibleClusters - 1` 向下递减写入，避免预先切分静态内存配额。

3. **Simple / Complex 节点分流着色器类**（`NaniteCullingCommon.ush:212-227`）
   `IsComplexNodeClass` 将节点划分为两套独立编译的 Indirect 队列：
   - **Simple 类（`NANITE_CULLING_SIMPLE = 1`）**：纯静态、无骨骼、无 WPO/置换、无 Assembly 变换且本帧未更新的实例，寄存器占用极低、吞吐最高；
   - **Complex 类**：满足以下任一条件即归入 Complex：具备动态数据（`INSTANCE_SCENE_DATA_FLAG_HAS_DYNAMIC_DATA`）、Spline/Skinned/FirstPerson 标记、含 `NaniteAssemblyTransformOffset != 0xFFFFFFFF`、启用 WPO（`MaxWPOExtent > 0`）、含材质位移（`GetAbsMaxMaterialDisplacement > 0`）或 `InstanceData.LastUpdateSceneFrameNumber == FrameNumber`。

#### (c) 具体算法、数学公式与原理解析

1. **自适应多级 BFS 节点剔除（`GetNodeCullSplit`）**
   `AddPass_NodeAndClusterCull`（`NaniteCullRaster.cpp:4507-4702`）为 Simple 与 Complex 两类各自派发乒乓（Ping-Pong）间接调用链 `NodeCull_0 .. NodeCull_{MaxLevels-1}`，随后进入 `ClusterCull`。
   每个工作组固定 `NANITE_NODE_CULLING_GROUP_SIZE = 64` 线程，BVH 节点扇出 `NANITE_MAX_BVH_NODE_FANOUT = 4`（`FANOUT_BITS = 2`），单次 Dispatch 最多连续下钻 `NANITE_NODE_MAX_LEVELS_PER_DISPATCH = 3` 层（即 1 棵 4 叉树下钻 3 层恰好 $4^3 = 64$ 个叶槽，刚好填满一个 64 线程工作组；下钻 2 层每根需 $4^2 = 16$ 线程故每组处理 4 根；下钻 1 层每根需 4 线程故每组处理 16 根）。

   为防止浅层节点少时 GPU 波前利用率不足、深层节点多时产生过多 Dispatch 开销，`NaniteHierarchyTraversalCommon.ush:32-58` 根据目标线程预算 $B = \text{NodeCullAdaptiveFanoutGroupBudget} = \lfloor \text{r.Nanite.NodeCullAdaptiveFanoutThreadBudget} / 64 \rfloor$ 动态求解工作组数与混合深度拆分（`FNodeCullSplit`）：
   $$G = \text{clamp}\!\left(B,\; \left\lceil \frac{N}{16} \right\rceil,\; N\right), \qquad B_{\text{eff}} = \min(B, N)$$
   $$\begin{cases} \text{BaseDepth} = 2,\quad U = \left\lfloor \dfrac{4 B_{\text{eff}} - N}{3} \right\rfloor, & N \le 4 B_{\text{eff}} \\[10pt] \text{BaseDepth} = 1,\quad U = \left\lfloor \dfrac{16 B_{\text{eff}} - \min(N, 16 B_{\text{eff}})}{12} \right\rfloor, & N > 4 B_{\text{eff}} \end{cases}$$
   其中前 $U$ 个工作组（`GroupID < UpgradedGroups`）执行更深的 $\text{BaseDepth} + 1$ 层下钻（在 Depth 2→3 时每升级 1 组用 3 个根槽换取多下钻 1 层；Depth 1→2 时用 12 个根槽换取多下钻 1 层），其余工作组执行 $\text{BaseDepth}$ 层下钻。
   由于父子 LOD 误差单调，内部中间层跳过完整 LOD 误差计算，将剔除推迟到本次 Dispatch 的前沿层（`NaniteHierarchyTraversal.ush:138`）；仅当遇到未加载切片、叶节点或携带 `AssemblyTransformIndex` 时提前终止本次下钻并将子节点写入下一级队列。

2. **双程 Hi-Z 遮挡剔除（Two-Pass Hi-Z Occlusion Culling）**
   在 `NaniteHZBCull.ush` 与 `NaniteCullingCommon.ush:613-681` 中，HZB Mip 0 起始于半分辨率（`Rect.HZBTexels = Rect.Pixels >> 1`）。给定屏幕像素包围盒 `RectPixels = (x_0, y_0, x_1, y_1)`，`MipLevelForRect(RectPixels, 4)` 按 $4\times 4$ 采样窗口计算目标层级：
   $$m_0 = \max\!\big(\max(\text{firstbithigh}(\Delta x),\, \text{firstbithigh}(\Delta y)) - 1,\; 0\big)$$
   $$m = m_0 + \mathbf{1}\!\Big[\exists k \in \{x,y\}:\; (r_{\max,k} \gg m_0) - (r_{\min,k} \gg m_0) > 3\Big]$$
   随后 `IsVisibleHZB` 执行 4 次 2×2 `GatherLODRed`（合计覆盖 $4\times 4$ HZB 纹素）求取区间最远（最小 Reverse-Z）深度 $z_{\min}$，仅当包围盒最近深度满足 $z_{\text{rect}} \ge z_{\min}$ 时判定可见。

   - **Main Pass（`CULLING_PASS_OCCLUSION_MAIN = 1`）**：先用**当帧**矩阵做视锥裁剪，再用**前帧**变换矩阵（`PrevTranslatedWorldToClip`、`PrevLocalToTranslatedWorld`）将包围盒投影至**前帧 HZB** 测试。被前帧遮挡的节点通过 `WaveActiveBallot(bOccluded)` 波前合并后写入 `CandidateNodes` Pass-1（`EmitOccludedNode`），被遮挡的簇写入 `CandidateClusters` Pass-1。所有未遮挡簇立即光栅化至 `VisBuffer64`，紧接着基于当帧 `VisBuffer64` 深度构建**当帧 HZB（`BuildHZB`）**。
   - **Post Pass（`CULLING_PASS_OCCLUSION_POST = 2`）**：仅对 Pass-1 记录的被遮挡候选节点与簇，使用**当帧 HZB** 重新测试（若未开启 `TEST_LOD`，直接复用缓存的 `NANITE_CULLING_FLAG_USE_HW` 标志位），光栅化因相机或物体运动而新露出的几何体，从而实现零延迟、无闪烁的精确遮挡剔除。

3. **32 像素边长 HW/SW 光栅器分流**
   在 `NaniteClusterCulling.usf:272-297, 785-796` 与 `NaniteCullRaster.cpp:137-149` 中，定义硬件光栅缩放系数：
   $$\text{LODScaleHW} = \frac{\text{ViewToPixels}}{\text{r.Nanite.MinPixelsPerEdgeHW}} \qquad (\text{默认 } \text{MinPixelsPerEdgeHW} = 32.0)$$
   硬件光栅化判定条件：
   $$\text{bUseHWRaster} = \Big(\text{ProjectedEdgeScale} < (s_{\max} \cdot \text{Bounds.NodeMaxDeformScale}) \cdot |\text{Cluster.EdgeLength}| \cdot \text{LODScaleHW}\Big) \;\lor\; \text{Cull.bNeedsClipping} \;\lor\; \text{ForceHW}$$
   当投影后的平均三角形边长超过 **32 像素**、或簇跨越近/远/全局裁剪平面时，分配至 **HW 光栅化**（Mesh Shader / Primitive Shader / VS+PS，避开 SW 扫线遍历过长三角形的开销）；边长 $\le 32\text{ px}$ 的微三角形簇进入 **SW Compute 光栅化**（`NaniteRasterizer.usf`，避开硬件 2×2 Quad Helper Lane 极高浪费率）。曲线簇强制走 SW（`bUseHWRaster = false`）。

#### (d) 上下游交互与同步边界
```mermaid
flowchart LR
  SC["SceneCulling (8x8x8 哈希块与 Chunk)"] --> IC["NaniteInstanceCulling"]
  IC --> BFS_M["Main Pass: 自适应多级 BFS NodeCull (Simple / Complex)"]
  BFS_M --> CC_M["Main Pass: ClusterCull (前帧 HZB 测试)"]
  CC_M --> SPLIT_M["NaniteSplit (细分置换 Patch 拆分)"]
  CC_M --> RAST_M["HW / SW / Voxel / Curve 光栅化 -> VisBuffer64"]
  SPLIT_M --> RAST_M
  RAST_M --> HZB["BuildHZB (当帧 Hi-Z)"]
  CC_M -. "被前帧遮挡候选节点/簇" .-> BFS_P["Post Pass: NodeCull + ClusterCull (当帧 HZB)"]
  HZB --> BFS_P
  BFS_P --> RAST_P["Post Pass 光栅化补全 VisBuffer64"]
  RAST_P --> EXP["NaniteDepthExport (SceneDepth / Stencil / Velocity)"]
  RAST_P --> BIN["NaniteShadeBinning -> Substrate MaterialBuffer"]
```
RDG 中，Main Pass 与 Post Pass 通过 `CandidateNodes` / `CandidateClusters` 与当帧 `HZB` 形成严格的数据依赖；`NaniteDepthExport` 产出的 `SceneDepth` 既供后续非 Nanite BasePass 与 VSM 页标记消费，也与 `VisBuffer64` 一同成为 `NaniteShadeBinning` 的输入。

---

### 1.3 Nanite Assemblies（层次非展平部件实例化）

#### (a) 模块作用与定位
在大型机械、植被树枝簇或建筑模块化资产中，将重复部件直接展平为静态网格会造成显存与磁盘占用爆炸。UE 5.10 的 **Nanite Assemblies** 在单个 Nanite 资产的 DAG 内部直接引用共享的子部件 DAG（非展平），支持静态刚体装配与高达多骨骼影响的蒙皮装配，使运行时在不复制子部件集群的前提下完成细粒度 LOD 剔除、光栅化与运动矢量输出。核心文件：
- `Engine/Source/Developer/NaniteBuilder/Private/NaniteAssemblyBuild.{h,cpp}`、`Encode/NaniteEncodeAssemblies.{h,cpp}`
- `Engine/Source/Runtime/Engine/Classes/Engine/NaniteAssemblyData.h`、`Engine/Source/Runtime/Engine/Public/Rendering/NaniteResources.h`
- `Engine/Shaders/Private/Nanite/{NaniteAssemblyTransform.ush,NaniteHierarchyTraversal.ush,NaniteClusterCulling.usf}`

#### (b) 核心数据结构与位布局

| 结构 / 字段 | 位宽 / 类型 | 所在位置与语义 |
| --- | --- | --- |
| `Resources.AssemblyTransforms` | `float3x4[]`（转置存储） | 静态局部部件变换表；索引 16-bit，上限 `NANITE_HIERARCHY_MAX_ASSEMBLY_TRANSFORMS = 65535` |
| `FHierarchyNodeSlice::AssemblyTransformIndex` | 16 bit | BVH 节点切片上的静态部件变换索引 |
| `Resources.AssemblyBoneAttachmentData` | `uint32` 头 + 变长载荷 | `[31:24]`（8 bit）：骨骼影响数 `NumInfluences`；若为 `1`，`[23:0]` 内联单个 24-bit `SingleBoneIndex`；若 `> 1`，`[23:0]` 为偏移，指向紧缩的 `(BoneIndex << 8) | Weight8` 数组 |
| `InOutAssemblyTransforms` | 运行时 `float3x4[]` | GPU 剔除阶段动态分配池；运行时 24-bit 索引（上限 `NANITE_MAX_ASSEMBLY_TRANSFORMS`），写入 `FCandidateNode` 与扩展 3-dword `FVisibleCluster` |

#### (c) 具体算法、数学公式与原理解析

1. **构建期非展平共享与粗层级即时归约**
   `AddAssemblyPart`（`NaniteAssemblyBuild.cpp:15-146`）将每个唯一部件的 `FClusterDAG` **仅拷贝一次**进父装配体 DAG；页面分配阶段按 `AssemblyPartIndex` 排序，保证每个部件的全部簇占据连续的 `(PageIndex, ClusterOffset)` 区间（记录于 `AssemblyPartFirstClusters` 与 `AssemblyPartFirstTransforms`）。
   在装配点位置，各部件的根簇以实例化引用 `FClusterRef(InstanceIndex, DstClusterIndex)` 插入顶层 `MeshInput[0]`。高于部件根的粗 LOD 归约阶段仅即时变换这些根簇（归约为合并三角形或体素），形成无缝的远景粗 Mip 尾巴；而近景高精 LOD 直接下钻进入同一份共享的、未展平的子部件 DAG。

2. **运行时提前截断与改进 Gram-Schmidt 蒙皮去剪切**
   - 在 `NodeCull` 阶段，凡是遇到有效 `AssemblyTransformIndex` 的节点（仅 Complex 类），立即置位 `bStopDescent = NANITE_CULLING_COMPLEX && IsValidHierarchyAssemblyTransformIndex(...)`（`NaniteHierarchyTraversal.ush:129`），强制结束本轮多级下钻并移交 `ShouldVisitChild` 精确展开。
   - 在 `NaniteClusterCulling.usf:410-530` 中，线程加载部件静态矩阵 $\mathbf{M}_{\text{part}}$；若所属图元带有 `PRIMITIVE_SCENE_DATA_FLAG_SKINNED_MESH`，调用 `SkinNaniteHierarchyAssemblyTransform`（`NaniteAssemblyTransform.ush:23-56`）对骨骼矩阵加权求线性混合蒙皮矩阵 $\mathbf{M}_{\text{skin}} = \sum_k w_k \mathbf{B}_k$（单骨影响走无循环快路径），并与部件矩阵相乘后执行**改进 Gram-Schmidt 正交化（`Orthogonalize`）**以消除线性混合蒙皮引入的非刚性剪切形变（同时保留各轴原始尺度模长）：
     $$\mathbf{x}' = \mathbf{x}$$
     $$\mathbf{y}' = \mathbf{y} - \frac{\mathbf{y}\cdot \mathbf{x}'}{\mathbf{x}'\cdot \mathbf{x}'}\mathbf{x}'$$
     $$\mathbf{z}' = \mathbf{z} - \frac{\mathbf{z}\cdot \mathbf{x}'}{\mathbf{x}'\cdot \mathbf{x}'}\mathbf{x}' - \frac{\mathbf{z}\cdot \mathbf{y}'}{\mathbf{y}'\cdot \mathbf{y}'}\mathbf{y}'$$
   - 随后通过波前合并原子操作 `WaveInterlockedAdd_(QueueState[0].AssemblyTransformsWriteOffset, ...)` 在运行时瞬态缓冲 `InOutAssemblyTransforms` 中分配槽位：静态部件分配 **1** 个 `float3x4`，蒙皮部件分配 **3** 个 `float3x4`（依次存放 `[Current, Prev, UnskinnedForLOD]`），并将 24-bit 运行时句柄向下游传递。

#### (d) 上下游交互与同步边界
`InOutAssemblyTransforms` 由剔除阶段写入、在 RDG 依赖下作为只读 `ByteAddressBuffer`（`NaniteShading.AssemblyTransforms`）绑定给光栅化、材质着色与速度矢量导出 Pass；蒙皮骨骼矩阵来自 `SkinningSceneData`（由上游动画/UAF/蒙皮上传 Pass 在同帧 `GPUScene` 更新阶段同步就绪）。

---

### 1.4 Nanite Voxels / Foliage（4×4×4 体素砖块、3D DDA 与 SGGX 微片）

#### (a) 模块作用与定位
传统三角形网格在面对高密度植被（针叶林、草丛、灌木）的远距离缩小时，单簇内大量极细叶片会出现严重几何走样、透明裁剪过绘与 QEM 简化崩塌。UE 5.10 将**稀疏体素砖块（4×4×4 Bricks）**与 **SGGX 椭球微片法线分布（Microflake NDF）**原生融入 Nanite DAG 粗层级，实现近景精确三角形叶面与中远景保覆盖率、保光照各向异性的体素无缝衔接。核心文件：
- `Engine/Source/Developer/NaniteBuilder/Private/ClusterDAG.cpp:887-1068, 1492-1553`、`Cluster.cpp:1649-2288`
- `Engine/Shaders/Private/Nanite/{NaniteRasterizer.usf,NaniteVertexFactory.ush}`、`Voxel/{Voxel.ush,Brick.ush,RasterizeBricks.usf}`
- `Engine/Shaders/Private/SGGX.ush`

#### (b) 核心数据结构与位布局

| 结构 / 字段 | 布局 / 规格 | 所在位置与语义 |
| --- | --- | --- |
| `FBrick` | $4\times 4\times 4$ 立方体块 | `Cluster.cpp:2202-2288`：按材质分组打包体素，含 64-bit 占据掩码 `VoxelMask`（着色器端反转位序为 `ReverseVoxelMask64`）、`StartPos`、`BrickMax`、`VertOffset` 及每砖块刚体 `BoneIndex` |
| 顶点 `Color.A` | 8-bit 归一化标量 $a \in [0, 1]$ | 编码各向同性 SGGX 椭球纵横比（Aspect Ratio）；可选 `Color.B` 编码不透明度 |
| `GroupWorkEnd` / `GroupBrickData` / `GroupSourceLaneAndPixelPos` | Groupshared 工作队列 | `NaniteRasterizer.usf:1221-1570`，用于将不均匀投影面积的砖块-像素任务在线程组内重新负载均衡 |

#### (c) 具体算法、数学公式与原理解析

1. **构建期 26 邻域体素化与 Embree `FRay16` 覆盖率/SGGX 拟合**
   在 `ReduceGroup` 中，当资产配置 `ShapePreservation == ENaniteShapePreservation::Voxelize`（或子簇已是体素）时，初始化体素尺寸：
   $$v_0 = \max\!\left(0.75\sqrt{\frac{A_{\text{group}}}{N_{\text{target}}}},\; \text{Group.ParentLODError}\right), \qquad N_{\text{target}} = \max\!\left(1,\, \left\lfloor \frac{3 N_{\text{verts}}}{4} \right\rfloor\right)$$
   若体素数或砖块数超标，则以 $\times 1.1$ 递增步进放宽 $v$，直至满足 `Verts <= TargetNumVoxels && Bricks <= TargetNumBricks` 且 $v < \text{SimplifyError}$。
   `FCluster::Voxelize`（`Cluster.cpp:1649-2200`）先对三角形执行 26-连通保守体素化（`VoxelizeTri26`），再利用 **Embree 16 宽射线包（`FRay16`，`Settings.NumRays`）**在每个体素内发射随机方向光线：
   - 统计定向覆盖率 $C = N_{\text{hit}} / N_{\text{ray}}$；
   - 基于命中法线分布拟合轴对称 SGGX 微片分布 `TSGGX<float>::FitIsotropic(AvgNormal, Alpha)`。

2. **保覆盖率抽稀公式（Coverage-Preserving Decimation）**
   在 `Cluster.cpp:1974-2084` 中，为确保简化后树冠轮廓不发虚也不膨胀，使用最小堆 `CoverageHeap` 维护所有体素；只要 `CoverageHeap.Num() > CoverageSum`（保留体素个数等于总覆盖率积分），就弹出覆盖率最低的源体素 $s$，将其覆盖率与 SGGX NDF 按方向投影面积权重 $w_d = \text{NDF}_s.\text{ProjectedArea}(\mathbf{d})$ 分摊给 26 个相邻体素 $d$：
   $$\text{SrcBlend} = 1 - 0.5\, C_{\text{dst}}, \qquad \text{DstBlend} = 1 - 0.5\, C_{\text{src}}$$
   $$C_{\text{new}} = C_{\text{src}} + C_{\text{dst}} - C_{\text{src}} C_{\text{dst}}$$
   并采用 Sobol 低差异序列随机择优保留材质属性，避免颜色与法线过度模糊。最终将 SGGX 纵横比编码进顶点 `Color.A`：
   $$a_{\text{enc}} = \begin{cases} 1 - 0.5\dfrac{\alpha_y}{\alpha_x}, & \alpha_x > \alpha_y \\[6pt] 0.5\dfrac{\alpha_x}{\alpha_y}, & \alpha_x \le \alpha_y \end{cases}$$
   随后 `VoxelsToBricks` 按材质封装为 4×4×4 砖块，`GroupVoxelClusters` 通过 30-bit 3D Morton 码排序加 `SearchRadius = 16` 的贪心成对合并（最小化并集球半径）构造体素层级分组。

3. **运行时 10 步 3D DDA 砖块光栅化**
   `ClusterTraceBricks` 与 `ProcessBrickPixel`（`NaniteRasterizer.usf:1221-1570`）将相机视线变换至体素局部网格空间（缩放因子 $\text{RcpVoxelSize} = 1 / \text{Cluster.LODError}$），将每个 $4\times 4\times 4$ 砖块 AABB 投影至屏幕，经由 Groupshared 队列把砖块覆盖的像素均匀分发给全部线程，随后执行有界 **3D DDA（`InitDDA` / `StartDDA` / `StepDDA`）**：
   - 因砖块维度为 $4\times 4\times 4$，任意射线最多跨越 $3 + 3 + 3 + 1 = 10$ 个体素即可穿出，循环上界严格为 **10 步**；
   - 占据测试仅需一次 64-bit 移位与符号位判定：
     $$\text{bOccupied} = \big(\text{UnpackUlongType}(\text{ReverseVoxelMask64} \ll \text{DDA.VoxelIndex}).y < 0\big)$$
   - 首次命中时取体素段中点深度 $t = 0.5(t_0 + t_{\text{next}})$，直接通过 `FVisBufferPixel::Write()` 写入 `VisBuffer64`。

4. **SGGX 可见微片法线采样（`SGGX_DvisSample`）**
   在延迟材质求值阶段（`NaniteVertexFactory.ush:916-944`、`SGGX.ush:47-78`），由 `Color.A` 还原三轴椭球半轴向量 $\mathbf{a} = (a_x, a_y, a_z)$：
   $$\mathbf{a} = \begin{cases} (1,\; 1,\; 2 - 2 a_{\text{enc}}), & a_{\text{enc}} > 0.5 \\ (2 a_{\text{enc}},\; 2 a_{\text{enc}},\; 1), & a_{\text{enc}} \le 0.5 \end{cases}$$
   给定切空间视线 $\mathbf{v}$ 与二维随机数 $\mathbf{E}$，先将视线映射到单位球空间再做余弦半球采样并逆映射回椭球空间：
   $$\mathbf{v}_s = \frac{\mathbf{a}\odot\mathbf{v}}{\|\mathbf{a}\odot\mathbf{v}\|}, \qquad \mathbf{m}_s \sim \text{CosineHemisphere}(\mathbf{E}, \mathbf{v}_s), \qquad \mathbf{m} = \frac{\mathbf{a}\odot\mathbf{m}_s}{\|\mathbf{a}\odot\mathbf{m}_s\|}$$
   其 SGGX 法线分布 $D_{\text{SGGX}}$、投影面积 $\sigma(\mathbf{v})$ 与可见法线概率密度 $p(\mathbf{m}\mid\mathbf{v})$ 为（记 $a_3 = a_x a_y a_z$）：
   $$D_{\text{SGGX}}(\mathbf{a}, \mathbf{m}) = \frac{a_3}{\pi} \left(\frac{a_3}{(a_y m_x)(a_z m_x) + (a_x m_y)(a_z m_y) + (a_x m_z)(a_y m_z)}\right)^2 = \frac{1}{\pi a_3 \left(\frac{m_x^2}{a_x^2} + \frac{m_y^2}{a_y^2} + \frac{m_z^2}{a_z^2}\right)^2}$$
   $$\sigma(\mathbf{v}) = \|\mathbf{a}\odot\mathbf{v}\|, \qquad p(\mathbf{m}\mid\mathbf{v}) = \frac{\max(0, \mathbf{v}\cdot\mathbf{m})\, D_{\text{SGGX}}(\mathbf{a}, \mathbf{m})}{\|\mathbf{a}\odot\mathbf{v}\|}$$
   此外，`SGGX.ush` 还提供用于植被粗糙度卷积的 `SGGX_Convolve(Geo_a2, Mat_a2)` 与球面漫反射近似 `SGGX_Diffuse(VoL)`。

#### (d) 上下游交互与同步边界
体素砖块共享同一套 `VisBuffer64` 与双程 HZB 通道（由 SW Compute 路径直接光栅化），并在 `NaniteShadeBinning` 后的统一材质计算着色器中通过 `NaniteVertexFactory.ush` 透明生成随机可见法线写入 Substrate `MaterialTextureArray`，与下游 TSR 时域积分、VSM 阴影及 Lumen 表面缓存无缝协同。

---

### 1.5 Nanite 蒙皮、细分与置换（Skinning, Tessellation & Displacement）

#### (a) 模块作用与定位
为打破早期 Nanite 仅限静态刚体的局限，UE 5.10 在剔除与 SW 光栅化阶段原生内联了**骨骼蒙皮变形**与**基于预计算细分表的递归 Patch 拆分及位移贴图微多边形切分（Dicing）**，无需硬件 Tessellator（HS/DS）即可渲染像素级真实置换表面。核心文件：
- `Engine/Shaders/Private/Nanite/{NaniteVertexDeformation.ush,NaniteTessellation.ush,NaniteSplit.usf,NaniteDice.ush,NaniteRasterizer.usf}`
- `Engine/Source/Runtime/Renderer/Private/Nanite/TessellationTable.cpp`
- `Engine/Source/Developer/NaniteBuilder/Private/Encode/NaniteEncodeSkinning.cpp`、`NaniteDisplace.cpp`

#### (b) 核心数据结构与位布局

| 结构 / 常量 | 规格 / 布局 | 所在位置与语义 |
| --- | --- | --- |
| `NANITE_MAX_HIERARCHY_BONE_INFLUENCES` | `16` | BVH 节点关联的最大骨骼数；以 **5-bit 计数 + 27-bit dword 偏移**打包，用于计算紧致蒙皮节点 AABB（`NaniteClusterCulling.usf:186-212`） |
| `NANITE_MAX_CLUSTER_BONE_INFLUENCES` | `16` | 单簇最大骨骼影响数（`SkinClusterBounds`）；体素砖块支持每砖块 1 骨骼刚体蒙皮（`SampleVoxelPerBrickSkinningTransforms`） |
| `TessellationTable` | `SIZE = 14`, `PO2 = 16`, `IMMEDIATE = 8` | 预计算三角形细分查找表（`TessellationTable_Offsets` / `VertsAndIndexes`），按排序后三条边因子 $(T_x \ge T_y \ge T_z)$ 加绕序翻转位 `0x1000` 索引，存储 **15-bit 定点重心坐标**（`BarycentricMax = 1 << 15 = 32768`） |
| `FSplitTask::Encoded` | `uint4`（16 字节） | `.x` 打包 `(VisibleClusterIndex << 7) | TriIndex`；`.yzw` 紧凑编码子 Patch 三个顶点的 15-bit 重心坐标对 |

#### (c) 具体算法、数学公式与原理解析

1. **实时蒙皮变形与精准速度矢量**
   `DeformLocalNaniteVertex`（`NaniteVertexDeformation.ush:94-151`）从全局 `SkinningSceneData` 读取当帧与前帧的 `float4x3` 骨骼矩阵执行双帧 LBS（Linear Blend Skinning），同步变换顶点位置、法线与切线，确保蒙皮角色在 `NaniteDepthExport` 与 TSR 阶段拥有零误差逐像素运动矢量。

2. **屏幕自适应边缘细分因子**
   在 `NaniteTessellation.ush:63-102` 中，对每条三角形边 $(i_0, i_1)$ 计算屏幕空间目标细分段数 $T_i$：
   $$T_i = \frac{\|\mathbf{P}_{i_0} - \mathbf{P}_{i_1}\|}{\max\!\big(\min(z_{i_0}, z_{i_1}),\; z_{\text{near}}\big)} \cdot \text{LODScale} \cdot \text{InvDiceRate} \cdot \text{DistantScale}$$
   其中：
   - $\text{InvDiceRate} = \text{r.Nanite.MaxPixelsPerEdge} / \text{r.Nanite.DicingRate}$（默认 `1.0 / 2.0 = 0.5`，即目标切分为约 2 像素宽的微多边形）；
   - 当距离超过渐隐阈值 $d_{\text{low}} = \text{MaxDisp}\cdot \text{Scale}\cdot \text{LODScale} / \text{FadeOutSize}$ 时，降采样因子 $\text{DistantScale} = 0.25$ 以节约远景细分开销。

3. **Nießner & Loop (2021) 法线锥位移包围盒与 6 级递归拆分**
   当任意三角形满足 $\max(T_x, T_y, T_z) > 14$（超出单次查找表上限）时，进入 `NaniteSplit.usf`，借助 `WorkDistribution.ush` 进行最多 `NANITE_TESSELLATION_MAX_PATCH_SPLIT_LEVELS = 6` 级的递归 Patch 拆分。为避免保守膨胀过度导致剔除失效，每一级拆分均调用 `DisplaceBounds`（`NaniteSplit.usf:23-39`，源自 Nießner & Loop 2021）根据 Patch 的归一化位移方向锥（中心轴 $\mathbf{c} = \text{ConeCenter}$、半顶角余弦 $\gamma = \text{ConeCos}$）与材质位移极值 $[d_{\min}, d_{\max}]$ 计算三轴紧致包围盒增量：
   $$\mathbf{A} = \gamma \,|\mathbf{c}|, \qquad \mathbf{B} = \sqrt{\max(0, 1 - \gamma^2)\cdot \max(0, \mathbf{1} - \mathbf{c}\odot\mathbf{c})}$$
   $$\text{Cap}_{\min} = \mathbf{A} - \mathbf{B}, \qquad \text{Cap}_{\max,k} = \begin{cases} 1.0, & |c_k| \ge \gamma \\ A_k + B_k, & |c_k| < \gamma \end{cases}$$
   （利用三角恒等式 $\cos(\arccos |c_k| \pm \arccos \gamma) = \gamma|c_k| \mp \sqrt{(1-\gamma^2)(1-c_k^2)}$ 精确求得圆锥在各坐标轴上的投影极值），再依 $d_{\min}, d_{\max}$ 及 $c_k$ 符号精确扩展 `BoundsMin` / `BoundsMax`。
   每个子 Patch 同样接受视锥与双程 HZB 剔除（被前帧遮挡者写入 `OccludedPatches` 供 Post Pass 复查），最终可见的 `FSplitPatch` 写入 `RWVisiblePatches`，在 SW `NaniteRasterizer.usf` 中查表完成微三角形切分、求值位移贴图并原子光栅化至 `VisBuffer64`。

#### (d) 上下游交互与同步边界
`NaniteSplit` 紧随 `ClusterCull`（Main Pass 与 Post Pass 均各自运行）并输出 `RWVisiblePatches`；置换贴图与材质属性通过绑定的 Raster Bin Shader 采样。蒙皮数据由上游骨骼变换上传 Pass 写入 `SkinningSceneData`，与 `GPUScene` 在同一 RDG 屏障点完成可见性同步。

---

### 1.6 `GPUScene` 与 `SceneCulling`（空间哈希粗剔除）

#### (a) 模块作用与定位
在大世界（数十万至数百万实例化几何体）中，若对主视图及几十个 VSM 阴影视图逐一扫描全量 `GPUScene` 实例表，GPU 实例剔除将成为严重瓶颈。UE 5.10 以 **`FGPUScene`** 统一托管全部 SOA 场景数据，并以 **`FSceneCulling`** 维护分层 8×8×8 空间哈希网格与 64 实例 Chunk，使多视图组（如 17 级方向光 Clipmap 或点光 6 面）共享一次粗剔除（Broad-Phase Culling）。核心文件：
- `Engine/Source/Runtime/Renderer/Private/GPUScene.{h,cpp}`
- `Engine/Source/Runtime/Renderer/Private/SceneCulling/{HierarchicalSpatialHashGrid.h,SceneCulling.{h,cpp,inl},SceneCullingRenderer.{h,cpp}}`
- `Engine/Shaders/Shared/SceneCullingDefinitions.h`

#### (b) 核心数据结构与位布局

1. **`FGPUScene` SOA GPU 缓冲布局**：
   包含 `GPUSceneInstanceSceneData`、`GPUSceneInstancePayloadData`、`GPUScenePrimitiveSceneData`、`GPUSceneLightmapData` 与 `GPUSceneLightData`，最大支持 `NANITE_MAX_INSTANCES = 2^24`（1677 万）实例。槽位由 `FSpanAllocator` 管理，脏数据经 `FRDGAsyncScatterUploadBuffer` 增量异步散射上传；每视图动态图元通过 `FGPUScenePrimitiveCollector` 在 `BeginRender` / `EndRender` 区间追加至尾部临时区。

2. **`FSceneCulling` 空间哈希块与 Chunk 位布局**（`SceneCullingDefinitions.h:6-112`、`SceneCulling.h:159-170`）：
   - **空间网格结构**：`THierarchicalSpatialHashGrid<FBlockTraits>` 按 2 的幂划分尺度层级 $\text{Level} = \text{CalcLevel}(2 R_{\text{sphere}})$，每个块包含 **$8\times 8\times 8 = 512$ 个 Cell**（`CellBlockDimLog2 = 3`），以 4D 键 `(X, Y, Z, Level)` 哈希索引，并自带 **64-bit `CoarseCellMask`**（对应块内 $4\times 4\times 4$ 子块占据位图，单指令跳过空区域）。
   - **`FPackedCellHeader`（64 bit = 2 × `uint32`）**：
     - `ItemChunksOffset`：22 bit（`INSTANCE_HIERARCHY_CELL_HEADER_OFFSET_BITS = 22`）；
     - `NumStaticChunks`：21 bit（`INSTANCE_HIERARCHY_CELL_HEADER_COUNT_BITS = 21`）；
     - `NumDynamicChunks`：21 bit。
   - **Chunk 描述符（32 bit）**：`[31]` 压缩标志 `INSTANCE_HIERARCHY_ITEM_CHUNK_COMPRESSED_FLAG`；`[30:24]` 7-bit Chunk 内实例计数（上限 `INSTANCE_HIERARCHY_MAX_CHUNK_SIZE = 64`）；`[23:0]` 24-bit 起始实例 ID/索引偏移。
   - **`FPackedChunkAttributes`（20 字节）**：预计算的压缩 64-bit `uint2 Aabb` + `float2 InstanceDrawDistanceMinMaxSquared` + `float MinAnimationMinScreenSize`。
   - **`FInstanceCullingGroupWork`（12 字节）**：`ViewGroupId` + `PackedItemChunkDesc` + **32-bit `ActiveViewMask`**（单次粗剔除输出可同时标记多达 32 个子视图的可见性，被遮挡 Chunk 另记入 `FOccludedChunkDraw` 供 Post Pass 复核）。

#### (c) 具体算法与多视图共享粗剔除原理
1. **分层空间哈希插入与位图加速**：每个图元按包围球直径定位至对应 2 的幂尺度层级 $\text{Level} = \text{CalcLevel}(2 R_{\text{sphere}})$，插入所属 $8\times 8\times 8$ 块的静态或动态 Chunk 链，并同步维护 64-bit `CoarseCellMask`。遍历块内 512 个 Cell 时，通过 `CoarseCellMask` 单指令跳过全部空 $2\times 2\times 2$ 子区。
2. **多视图组共享粗剔除（`FViewDrawGroup`）**：`SceneCullingRenderer` 针对一组共享视锥特征的视图（如 17 级方向光 Clipmap 或点光 6 面）执行一次 Cell/Chunk 视锥与距离粗剔除，通过 `FPackedChunkAttributes` 的压缩 64-bit AABB 与绘制距离平方区间过滤整块 64 实例 Chunk，仅产出活跃的 `FCellChunkDraw` → `FInstanceCullingGroupWork`（携带 32-bit `ActiveViewMask`）。被遮挡的 Chunk 则记入 `FOccludedChunkDraw` 供 Post Pass 复核。

#### (d) 上下游交互与同步边界
在渲染线程帧首 `FScene::UpdateAllPrimitiveSceneInfos` 期间，CPU 增量更新 `FGPUScene`（通过 `FRDGAsyncScatterUploadBuffer` 异步散射上传脏槽位）与 `FSceneCulling` 空间哈希块；随后 `SceneCullingRenderer` 产出的 `FInstanceCullingGroupWork` 直接喂给 `NaniteInstanceCulling`（每 64 线程工作组对应 1 个 64-实例 Chunk，按 `ActiveViewMask` 展开至对应视图）及非 Nanite `FInstanceCullingManager`。动态新增的 `FastGeoStreaming` 或 `StateStream` 实例均通过 `FScene` 统一进入该增量更新通道，在 RDG 依赖边界内确保对全部主视图与 VSM 阴影视图只读可见，彻底解耦游戏线程与 GPU 场景内存。

---

## 2. `Substrate` 物理分层材质系统

#### (a) 模块作用与定位
`Substrate` 取代了 UE 传统固定 ShadingModel（DefaultLit / ClearCoat / Subsurface / Cloth 等互斥分支）架构，以统一的物理基元 **Slab（介质薄板）** 与组合代数树（`FSubstrateTree`）表达任意多层、混合、各向异性、次表面散射及微表面闪烁材质，并按像素复杂度自适应压缩写入 `MaterialTextureArray`，再经 8×8 Tile 分类驱动特化延迟光照路径。核心文件：
- `Engine/Shaders/Shared/SubstrateDefinitions.h`
- `Engine/Shaders/Private/Substrate/{Substrate.ush,SubstrateTree.ush,SubstrateEvaluation.ush,SubstrateExport.ush,SubstrateMaterialClassification.usf,SubstrateTile.ush,SubstrateStatisticalOperators.ush}`
- `Engine/Shaders/Private/ParticipatingMediaCommon.ush`
- `Engine/Source/Runtime/Renderer/Private/Substrate/Substrate.{h,cpp}`
- `Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf`

#### (b) 核心数据结构与位布局

1. **材质树容量上限**（`SubstrateDefinitions.h`）：
   - 单像素最大闭合（BSDF Closure）数：`SUBSTRATE_MAX_CLOSURE_COUNT = 8`；
   - 单材质最大算子数：`SUBSTRATE_MAX_OPERATOR_COUNT = 15`；
   - 共享局部切空间基寄存器数：`SUBSTRATE_MAX_SHAREDLOCALBASES_REGISTERS = 4`。

2. **`MaterialTextureArray`（`Texture2DArray<uint>`）三种核心位压缩布局**（`Substrate.ush:331-470`、`SubstrateExport.ush`）
   每个像素的数据跨切片存储于 `Slice 0 .. MaxBytesPerPixel/4 - 1`，顶层法线与粗糙度独立写入 `TopLayerTexture`（供 SSR、Lumen、AO 与 Simple/Single 布局零额外开销复用），SSS 辅助数据写入起始于 `FirstSliceStoringSubstrateSSSData` 的侧切片。

   通用 8-bit `Header.State` 位域：`[2:0] MaterialMode`（None / SlabSimple / SlabSingle / SlabComplex / SLW / Hair / Eye）、`[3] HasPrecShadowMask`、`[4] ZeroPrecShadowMask`（静态光照关闭时复用为 `IsFirstPerson`）、`[5] CastContactShadow`、`[6] HasDynIndirectShadowCaster`、`[7] HasSubsurface`。

   | 布局类别 | 切片 / 载荷结构 | 精确位布局 | 适用场景与法线来源 |
   | --- | --- | --- | --- |
   | **Layout 0**（Simple / Fast，固定 2 uint = **8 B**） | Slice 0（Header 32b）<br>Slice 1（BSDF 32b） | Slice 0：`[State:8 \| AO:8 \| Roughness:8 \| DiffuseAlbedo_lo:8]`<br>Slice 1：`[F0_RGB:20 \| DiffuseAlbedo_hi:12]` | 无额外特性的单 Slab；法线直接读自 `TopLayerTexture`，零 Basis/State 开销 |
   | **Layout 1**（Single，自适应 uint 数） | Slice 0（Header 30b）<br>Slice 1..k（变长载荷） | Slice 0：`[State:8 \| AO:8 \| OptLegacyMode:3 \| Aniso:1 \| TopLayer:1 \| SSSType:2 \| GreyWeightV:1 \| Haze:1 \| F90:1 \| SimpleVol:1 \| MFP:1 \| Fuzz:1 \| Thin:1]` + 按置位标志紧缩追加属性 | 单 BSDF 但含清晰涂层/Fuzz/SSS/MFP 等特性；法线读自 `TopLayerTexture`（不支持自定义切线各向异性） |
   | **Layout 2**（Complex / ComplexSpecial，自适应 uint 数） | Slice 0（Header 29b）<br>Basis(0..M-1)<br>State(i) + BSDF(i) | Slice 0：`[State:8 \| AO:8 \| BSDFCount:4 \| BasisCount:3 \| BasisType:4 \| ComplexPathMode:2]`（`0=Slab, 1=SlabSpecial, 2=Toon`）；<br>每个 `Basis`（32b）：`Oct 16/16` 法线（各向异性时追加 `11/11/10` 切线）；<br>每个闭合头 `State(i)`（16b）：`[BSDFType:3 \| NormalId:2 \| Aniso:1 \| TopLayer:1 \| SSSType:2 \| GreyWeightV:1 \| Haze:1 \| F90:1 \| SimpleVol:1 \| MFP:1 \| Fuzz:1 \| Thin:1]` + 变长载荷 | 多层混合/垂直堆叠、各向异性或 Glint/SpecularProfile 特殊闭合 |

   > **扩展专用布局**：`Eye`、`Hair` 与 `SingleLayerWater`（SLW）共用相同 16-bit `[State:8 | AO:8]` 头前缀并复用 `TopLayerTexture` 法线，以固定 2–3 个 `uint32` 存储虹膜法线/毛发散射参数/分离主方向光 `R11G11B10F` 辐亮度。

3. **8×8 Tile 分类与多闭合分发缓冲**（`SubstrateMaterialClassification.usf`、`Substrate.cpp:337-381`）
   - `ESubstrateTileType` 9 类屏幕 Tile 列表（默认 `SUBSTRATE_TILE_SIZE = 8`，可选 16）：`Simple`、`Single`、`Complex`、`ComplexSpecial`、`OpaqueRoughRefraction`、`OpaqueRoughRefractionSSSWithout`、`DecalSimple`、`DecalSingle`、`DecalComplex`。
   - `RWClosureOffsetTexture`（32 bit/像素）：8 个闭合 × 4 bit，编码像素内每个次级闭合在 `MaterialTextureArray` 中的起始切片偏移。
   - `RWClosureTileBuffer` 及 1× / 2× / 4× 下采样 `ClosureTileDispatchIndirectBuffer` / `ClosureTileRaytracingIndirectBuffer`：供延迟光照、Lumen 与 MegaLights 独立遍历 `ClosureIndex ∈ [1 .. ClosureCount - 1]`。

#### (c) 具体算法、数学公式与原理解析

1. **物理 Slab 参数化与多散射能量守恒**（`SubstrateEvaluation.ush:491-1158`）
   - **镜面反射（Specular）**：粗糙度钳制 $\alpha_r = \max(\text{Roughness}, 0.02)$；掠射反射率经微遮蔽调制 $F_{90}' = F_{90} \cdot \text{F0RGBToMicroOcclusion}(F_0)$。采用 GGX（`D_GGX` / `D_GGXaniso`）+ Smith 联合遮蔽（`Vis_SmithJoint` / `Vis_SmithJointAniso`）+ Schlick Fresnel $F_{\text{Schlick}}(F_0, F_{90}', \mathbf{v}\cdot\mathbf{h})$，并乘以多散射能量补偿项 $\text{MSScale} = \text{ComputeEnergyConservation}(\text{EnergyTerms})$；面光源走 `RectGGXApproxLTC` 线性变换余弦积分。
   - **漫反射与能量守恒（Diffuse）**：使用 Lambert 或粗糙 GGX 漫反射 `Diffuse_GGX_Rough`（高质量路径下反向剔除 Chan 模型内嵌的 $F_0 = 0.04$），乘以镜面透射方向反照率 $\text{ComputeEnergyPreservation}(\text{EnergyTerms})$，严格确保镜面与漫反射总反照率不违背能量守恒。
   - **Haziness 与 SimpleClearCoat**：紧缩结构 `FHaziness` 支持两种模式——双瓣镜面插值 $\text{lerp}(\text{Spec}, \text{SpecHaze}, w_{\text{haze}})$，或轻量单闭合清漆 **SimpleClearCoat**（固定 $F_{0,\text{coat}} = 0.04, F_{90,\text{coat}} = 1.0$、可选打包底层八面体法线 `BottomNormalOct` 与折射涂层透射 `SimpleClearCoatTransmittance`）。
   - **次表面散射与参与介质（SSS / MFP）**：支持 7 种模式 `SSS_TYPE_{NONE, WRAP, TWO_SIDED_WRAP, DIFFUSION, DIFFUSION_PROFILE, SIMPLEVOLUME, TRANSMITTANCE_SHADOW}`。
     - `DIFFUSION` / `DIFFUSION_PROFILE` 使用 Burley 近似 `GetBurleyTransmission(Albedo, MFP_cm, OpticalDepth)` 结合 `HenyeyGreensteinPhase(g, L · refract(V, -N, 1/IOR))`；
     - `SIMPLEVOLUME`（单次+多次体散射均匀介质板）在 `ParticipatingMediaCommon.ush:213-331` 中通过 **$11 \times 11 \times 9 \times 8$ 四维查找表**（维度依次为 MFP、BaseColor、$\mathbf{n}\cdot\mathbf{l}$、$\mathbf{n}\cdot\mathbf{v}$）或有理多项式 ALU 拟合快速求解。
   - **绒毛（Fuzz / Sheen LTC）**：顶层叠加 Disney Sheen LTC（`SheenLTC_Eval` / `RectSheenApproxLTC`，最小粗糙度 `SUBSTRATE_MIN_FUZZ_ROUGHNESS = 0.02`），按布料方向反照率 $E_{\text{cloth}}$ 衰减下层漫反射、镜面反射与透射通量：
     $$\text{Attenuation}_{\text{under}} = \text{lerp}(1.0,\; 1.0 - E_{\text{cloth}},\; \text{FuzzAmount})$$
   - **SpecularProfile 与 Beckmann Glint**：Complex 路径支持查找表调制 `EvaluateSpecularProfile(ProfileID, NoV, NoL, VoH, NoH)`；`SUBSTRATE_COMPLEXSPECIALPATH` 用微表面 Beckmann 闪烁分布 $f_P(\mathbf{v}_t, \mathbf{l}_t, \text{Beckmann}, g, \mathbf{u}, \frac{\partial \mathbf{u}}{\partial x}, \frac{\partial \mathbf{u}}{\partial y})$（`Glint/GlintThirdParty.ush`）替换 GGX $D$ 项，并在 `GlintValue ∈ [0.95, 1.0]` 区间线性平滑过渡回标准 GGX。

2. **多 Slab 组合算子与精确视图/光照方向透射率**（`SubstrateTree.ush`、`ShadingCommon.ush:209-239`、`SubstrateEvaluation.ush:243-280`、`ParticipatingMediaCommon.ush:333-342`）
   非底层/薄片 Slab 先将厚度归一化至参考厚度 `SUBSTRATE_SIMPLEVOLUME_THICKNESS_CM = 100.0f`（1 m，同时等比缩放 MFP），定义消光系数 $\sigma_t = 1 / \max(\text{MFP}, 10^{-12})$。

   - **沿视线方向透射率（BasePass 内联计算，`IsotropicMediumSlabTransmittance`）**：
     结合经界面折射后的视线余弦 $\cos\theta_v$（`SubstrateComputeTransmittanceNoV`），Beer-Lambert 衰减为：
     $$T_V(\theta_v) = \exp\!\left(-\max(\sigma_t, 10^{-6}) \cdot \frac{d}{\max(|\cos\theta_v|, 10^{-4})}\right)$$
   - **沿光照方向透射率（延迟光照期计算，`LuminanceWeight`）**：
     BasePass 将法线方向基准透射率 $T_N = \exp(-\sigma_t d)$ 累积存入 `TransmittanceAboveAlongN`；延迟光照对任意光源方向 $\mathbf{l}$ 时，按默认上层折射率 $n_{\text{above}} = 1.5$（并随上层覆盖率 $C_{\text{above}}$ 渐隐）求折射光线 $\mathbf{l}' = \text{refract}(-\mathbf{l}, \mathbf{n}, \text{lerp}(1.0, 1/1.5, C_{\text{above}}))$，令 $\cos\theta_l = \text{saturate}(\mathbf{n}\cdot(-\mathbf{l}'))$，于是：
     $$T_L(\theta_l) = \big(\max(T_N, 10^{-4})\big)^{1 / \max(\cos\theta_l, 10^{-3})} = \exp\!\left(-\frac{\sigma_t d}{\cos\theta_l}\right)$$
     $$\text{Weight}(\mathbf{l}) = \text{LuminanceWeightV} \cdot \text{lerp}\!\big(1.0,\; T_L(\theta_l),\; C_{\text{above}}\big)$$

   - **四大组合算子（自顶向下统计 + 自底向上权重传播）**：
     1. **`Weight(w)`**：$\text{Coverage} = w\cdot C_A$；自底向上将子 BSDF 的 `LuminanceWeightV`、`Coverage` 与 `TopLayerDataWeight` 均乘以 $\text{saturate}(w)$。
     2. **`Horizontal(Mix = m)`**：表面积水平混合，令 $a = 1-m, b = m$：
        $$C = a C_A + b C_B, \qquad T = \frac{a C_A T_A + b C_B T_B}{\max(\epsilon,\, a C_A + b C_B)}$$
        自底向上将分支 A 乘以 $1-m$、分支 B 乘以 $m$。
     3. **`Vertical(Top = A, Bottom = B)`**：采用非相关覆盖率分解 `GetVerticalLayeringInfo(C_top, C_bot)`（`ShadingCommon.ush:224-239`）：
        $$\begin{aligned}
        w_{\text{both}} &= C_{\text{top}} C_{\text{bot}}, & w_{\text{onlyBot}} &= (1 - C_{\text{top}}) C_{\text{bot}}, & w_{\text{onlyTop}} &= (1 - C_{\text{bot}}) C_{\text{top}} \\
        C_{\text{total}} &= C_{\text{top}} + (1 - C_{\text{top}}) C_{\text{bot}}, & T_{\text{total}} &= w_{\text{onlyTop}} T_{\text{top}} + w_{\text{onlyBot}} T_{\text{bot}} + w_{\text{both}} T_{\text{top}} T_{\text{bot}}
        \end{aligned}$$
        自底向上访问底层 BSDF 时：
        - 视线权重衰减：$\text{LuminanceWeightV} \leftarrow \text{LuminanceWeightV} \cdot \big((1 - C_{\text{top}}) + C_{\text{top}} T_{\text{top},V}\big)$；
        - 累积上层法向透射与覆盖率：用 `GetVerticalLayeringInfo(C_top, CoverageAboveAlongN)` 合并更新 `CoverageAboveAlongN` 与重归一化后的 `TransmittanceAboveAlongN`；
        - 粗糙度传播（`SUBSTRATE_MATERIAL_ROUGHNESS_TRACKING`）：经 `SubstrateGetRefractedLobe` 将顶层粗糙折射产生的波瓣方差 $\sigma^2$ 传播叠加到底层粗糙度上，物理还原磨砂涂层下的模糊反射。
     4. **`Add`**：覆盖率截断相加 $C = \text{saturate}(C_A + C_B)$，透射率按两者覆盖率占比插值。

3. **8×8 Tile 分类与 Nanite `NaniteShadeBinning` 衔接**
   - **Nanite 侧（`NaniteShadeBinning.usf`）**：读取 `VisBuffer64` 与 `ShadingMask`，按像素所属材质 `ShadingBin` 进行归桶（支持 VRS 的像素/2×2 Quad 紧凑编码 `PackShadingPixel` / `PackShadingQuad`，并将整块同材质的 Full-Tile 与离散像素 Loose Elements 分离），随后按材质分桶调度高连贯性 Compute Shader，解析几何属性、执行 `FSubstrateTree` 算子并**直接导出至 Substrate 的 `MaterialTextureArray` 与 `TopLayerTexture`**。
   - **分类侧（`SubstrateMaterialClassification.usf`）**：BasePass（含 Nanite 与非 Nanite）结束后，`TileMainCS` 以每组 8×8 线程扫描 `MaterialTextureArray` 头字节，利用波前规约 `WaveActiveBitOr` 零原子冲突地确定 Tile 最高复杂度，将 Tile 坐标写入对应 `ESubstrateTileType` 缓冲并累加间接绘制/派发参数；对含多闭合的 Tile，额外运行 `ClosureTileMainCS` 填充 `RWClosureOffsetTexture` 与次级闭合任务列表。

#### (d) 上下游交互与同步边界
- **上游**：Nanite `NaniteShadeBinning` + Compute 材质着色器与非 Nanite BasePass 共同作为 `MaterialTextureArray` / `TopLayerTexture` 的生产者（附带 Substrate DBuffer 贴花混合）。
- **下游**：延迟直接光（`RenderLights`、`SubstrateDeferredLighting.ush`）、`MegaLights`、`Lumen`、`AddSubstrateOpaqueRoughRefractionPasses` 与屏幕空间 SSS 均消费 9 类 Tile 间接参数与 `RWClosureTileBuffer`，彻底规避 Uber-Shader 在简单像素上的寄存器与带宽浪费。

---

## 3. `Virtual Texturing`（RVT / SVT）

#### (a) 模块作用与定位
`Virtual Texturing` 同时承担 **Streaming Virtual Texturing（SVT，超大稀疏贴图按需流送）** 与 **Runtime Virtual Texturing（RVT，地形/贴花/多材质混合结果按页实时烘焙并 GPU 块压缩缓存）**，通过“虚拟页表寻址 → 物理缓存池采样 → 低开销 GPU 反馈哈希紧缩 → 异步 CPU LRU 换页”闭环，将 TB 级纹理工作集压入固定容量的物理图集池。核心文件：
- `Engine/Shaders/Private/{VirtualTextureCommon.ush,VirtualTextureCompress.usf}`
- `Engine/Source/Runtime/Renderer/Private/VT/{VirtualTextureFeedbackResource.cpp,VirtualTextureFeedback.{h,cpp},VirtualTextureFeedbackBuffer.cpp,TexturePagePool.{h,cpp},VirtualTextureSystem.{h,cpp},VirtualTextureSpace.{h,cpp},AdaptiveVirtualTexture.{h,cpp}}`

#### (b) 核心数据结构与精确位布局

1. **页表项（Page Table Entry，`Texture2D<uint4>`）位布局**（`VirtualTextureCommon.ush:185-238, 813-839`）
   每个物理缓存层对应页表纹素的 1 个通道，支持 **16-bit** 与 **32-bit** 两种规格（当 `(val >> 4) == 0` 时表示未映射，自动回退 `FallbackValue`）：

   | 页表规格 | 位域 `[3:0]` | 位域 `pPageX` | 位域 `pPageY` | 单页池寻址上限 |
   | --- | --- | --- | --- | --- |
   | **16-bit 页表项** | `vLevel`（4b，驻留实际 Mip 级） | `[9:4]`（6b，`0..63`） | `[15:10]`（6b，`0..63`） | $64\times 64 = 4096$ 页 |
   | **32-bit 页表项** | `vLevel`（4b，驻留实际 Mip 级） | `[11:4]`（8b，`0..255`） | `[19:12]`（8b，`0..255`） | $256\times 256 = 65536$ 页 |

   对 Adaptive Virtual Texture，当请求级别 `vLevel < 0`（超出低分辨率主表精度）时，`ApplyAdaptivePageTableUniform` 查询 `PageTableIndirection`（`[11:0] XOffset | [23:12] YOffset | [27:24] MaxLevel`）重定向至高精自适应子页表并重缩放导数。

2. **GPU 32-bit 反馈请求包位布局**（`VirtualTextureCommon.ush:401-410`）：

   | 位区间 | 位宽 | 字段名 | 语义 |
   | --- | --- | --- | --- |
   | `[31:28]` | 4 bit | `ShiftedPageTableID` | 虚拟纹理空间页表 ID（最多 16 个独立页表） |
   | `[27:24]` | 4 bit | `vFeedbackLevel` | `clamp(vLevel + VirtualTextureFeedbackBias, 0, MaxLevel + Bias)`；CPU 减去偏置可识别负数 `vLevel`（指示自适应页表需扩容） |
   | `[23:12]` | 12 bit | `vPageY` | 虚拟页 Y 坐标（`0..4095`） |
   | `[11:0]` | 12 bit | `vPageX` | 虚拟页 X 坐标（`0..4095`） |

3. **CPU 物理页池与 LRU 最小堆**（`TexturePagePool.{h,cpp}`）：
   `FTexturePagePool` 保留 `pAddress = 0`（`NumReservedPages = 1`，留作未映射哨兵），通过 `PageHash`、`ProducerToPageIndex` 哈希表以及侵入式 `FPageMapping` 链表追踪所有物理页映射，并使用最小二叉堆 `FBinaryHeap<uint32, uint16> FreeHeap` 维护全部未锁定的可淘汰物理页。

#### (c) 具体算法、数学公式与原理解析

1. **各向异性 Mip 选择与随机单抽三线性滤波**（`VirtualTextureCommon.ush:162-182, 297-325`）
   设虚拟页空间 UV 屏幕导数为 $\mathbf{d}_x = \frac{\partial \mathbf{u}}{\partial x}\odot\text{SizeInPages}$、$\mathbf{d}_y = \frac{\partial \mathbf{u}}{\partial y}\odot\text{SizeInPages}$，平方模长 $p_x = \|\mathbf{d}_x\|^2$、$p_y = \|\mathbf{d}_y\|^2$。
   - 各向同性（`MipLevel2D`）：$\lambda_{\text{iso}} = \frac{1}{2}\log_2\max(p_x, p_y)$；
   - **各向异性（`MipLevelAniso2D`，VT 默认始终启用）**：
     $$\lambda_{\min} = \frac{1}{2}\log_2\min(p_x, p_y), \qquad \lambda_{\max} = \frac{1}{2}\log_2\max(p_x, p_y)$$
     $$\lambda = \lambda_{\max} - \min(\lambda_{\max} - \lambda_{\min},\; \text{MaxAnisoLog2})$$
   - **最终整数页级选择**：
     $$L = \left\lfloor \lambda + \text{MipBias} + \text{GlobalMipBias} + \eta \right\rfloor + \text{vPageTableMipBias}$$
     - **随机单抽三线性（默认高性能路径）**：$\eta = \text{InterleavedGradientNoise}(\text{SvPosition}_{xy}, \text{StateFrameIndexMod8})$，配合下游 TSR 时域重建，仅需 **1 次**页表读取与 **1 次**物理纹理采样即可获得无断层三线性效果；
     - **手动双抽三线性（`VIRTUAL_TEXTURE_MANUAL_TRILINEAR_FILTERING`）**：$\eta = 0$，同时查 $L$ 与 $L+1$ 两级页表并在奇偶帧轮替提交反馈请求。

2. **物理 UV 与导数变换公式（`VTComputePhysicalUVs`）**
   读取页表获知实际驻留级别 `vLevel`（可能粗于请求级）及物理页坐标 $(pPageX, pPageY)$ 后，将虚拟 UV 与导数精确映射至含边界填充（Border）的物理图集空间：
   $$\text{UVScale} = \frac{4096 \gg \text{vLevel}}{4096.0} = 2^{-\text{vLevel}}$$
   $$\mathbf{pUV} = (pPageX, pPageY)\cdot \text{pPageSize} + \text{frac}(\mathbf{vUV}\cdot \text{UVScale})\cdot \text{vPageSize} + \text{vPageBorderSize}$$
   $$\mathbf{dUV}'_{dx,dy} = \mathbf{dUV}_{dx,dy} \cdot (\text{UVScale} \cdot \text{vPageSize})$$
   启用各向异性过滤时调用 `Physical.SampleGrad(Sampler, pUV, dUV'dx, dUV'dy)`（否则 `SampleLevel(..., 0)`），依靠物理页周围预留的 Border 纹素消除跨页各向异性采样接缝。

3. **3-Pass GPU 哈希表反馈紧缩与 8 槽非阻塞读回环**（`VirtualTextureCommon.ush:49-126`、`VirtualTextureFeedbackResource.cpp:122-288`、`VirtualTextureFeedback.cpp`）
   - **着色器写入端**：每像素若有多次 VT 采样，仅通过 LCG 水塘抽样（`r = 1664525 * r + 1013904223`，以概率 $1/\text{Count}$ 替换）或轮询索引 `RequestIndex` 保留 **1 条**请求；仅当像素命中当前帧反馈瓦片抖动位置（`PixelTileIndex == FeedbackJitterOffset`）时，执行 `InterlockedAdd(OutputBuffer[0], 1)` 写入原始反馈缓冲。
   - **3-Pass GPU 紧缩（`r.VT.FeedbackCompaction == 1`）**：在 `FVirtualTextureFeedbackBufferResource::End()` 中依次派发：
     1. `FBuildFeedbackHashTableIndirectArgsCS`：根据 `OutputBuffer[0]` 写入量生成后续 Indirect 参数；
     2. `FBuildFeedbackHashTableCS`：将海量重复页请求插入开放寻址 GPU 哈希表（表长 $\text{HashTableSize} = 2 \times \text{CompactedSize}$，其中 $\text{CompactedSize} = \text{FeedbackBufferSize} / \text{r.vt.FeedbackCompactionFactor}$，默认压缩比 `16`），原子累加同一页的请求频次；
     3. `FCompactFeedbackHashTableCS`：将非空哈希槽紧缩为交错的 `(PageID, Count)` `uint2` 数组（首元素存唯一页总数）。
   - **非阻塞 CPU 读回环**：`FVirtualTextureFeedback::TransferGPUToCPU` 将紧缩结果拷贝进 **8 槽** `FStagingBufferRHIRef` + `FGPUFenceRHIRef` 环形队列（默认延迟 `r.vt.FeedbackLatency = 3` 帧），CPU 仅 `Map()` 已触发 Fence 的历史槽位，彻底杜绝 GPU-CPU 管线停顿。

4. **防父先于子抖动的 LRU 淘汰键与 RVT 压缩**（`TexturePagePool.cpp:305, 331, 345`、`VirtualTextureCompress.usf`）
   物理页 $p$ 在 `FreeHeap` 中的最小堆优先级键定义为：
   $$\text{HeapKey}(p) = (\text{Frame} \ll 4) + (\text{Local\_vLevel}\ \&\ 0\text{xF})$$
   - 高位为最后使用帧号 `Frame`：优先淘汰最久未使用的页（且 `AnyFreeAvailable` 强制检查 `(TopKey >> 4) + FreeThreshold < Frame` 防止刚渲染的页被立即回收）；
   - 低 4 位为 `Local_vLevel`（0 最精细，数值越大越粗糙）：**同帧内严格先淘汰更精细的子 Mip，后淘汰更粗糙的父 Mip**，彻底避免父页被先驱逐导致整棵子页树缺失回退祖先而引发的缓存抖动（Thrashing）。
   - 被锁定页（常驻尾 Mip）移出 `FreeHeap`；当某物理页被淘汰时，系统沿 2D Morton 编码逐级右移 `Local_vAddress >>= 2`（`FindNearestPageAddress`）定位最近常驻祖先页并原子更新页表指针。对于 RVT 新分配页，GPU 直接将地形/材质渲染进临时渲染目标并经 `VirtualTextureCompress.usf` 实时块压缩（BC1 / BC3 / ASTC / ETC2）拷贝入物理缓存图集。

#### (d) 上下游交互与同步边界
```mermaid
sequenceDiagram
  autonumber
  participant RT as Render Thread (VT System)
  participant GPU_G as GPU Graphics / Compute
  participant IO as Streaming IO / RVT Render
  RT->>RT: BeginUpdate: Map() 3 帧前已就绪 Staging 槽 (8 槽环)
  RT->>RT: 按 (Frame<<4)+vLevel 最小堆淘汰并分配物理页
  RT->>IO: 发起 SVT 异步磁盘流送 / 入队 RVT 渲染+块压缩
  IO-->>GPU_G: EndUpdate/FinalizeRequests 更新物理池与 PageTable
  GPU_G->>GPU_G: BasePass / NaniteShade 采样 VT 并写入 Feedback UAV (1px/Tile)
  GPU_G->>GPU_G: 3-Pass GPU 哈希紧缩 (BuildArgs -> Hash -> Compact)
  GPU_G-->>RT: Copy 至 Staging Ring + Signal FGPUFence
```
帧首 `FVirtualTextureSystem::BeginUpdate` 与 `EndUpdate` 位于 BasePass 之前完成页表与物理缓存刷新，保证当帧所有材质着色器看到的页表完全一致；帧尾 `EndVirtualTextureFeedback` 紧缩与 Staging 拷贝可在 RDG 异步计算/传输窗口并行执行。

---

## 4. `Virtual Shadow Maps`（VSM）

#### (a) 模块作用与定位
`Virtual Shadow Maps` 以统一的 **16384 × 16384 虚拟阴影分辨率**替代传统级联阴影（CSM）与低分辨率局部阴影图，仅按屏幕像素可见足迹按需分配 **128 × 128 物理页**，结合**静态/动态物理页缓存分离**、**Nanite 窗口化直接光栅化**、**SMRT 光线步进软阴影**与 **Wave-Uniform 单页 PCSS**，在超高几何密度与大规模光照下实现亚像素级锐利接触与平滑半影。核心文件：
- `Engine/Shaders/Shared/VirtualShadowMapDefinitions.h`
- `Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/{VirtualShadowMapArray.{h,cpp},VirtualShadowMapClipmap.{h,cpp},VirtualShadowMapCacheManager.{h,cpp},VirtualShadowMapProjection.{h,cpp}}`
- `Engine/Shaders/Private/VirtualShadowMaps/{VirtualShadowMapPageAccessCommon.ush,VirtualShadowMapPageMarking.usf,VirtualShadowMapPhysicalPageManagement.usf,VirtualShadowMapProjectionCommon.ush,VirtualShadowMapProjectionDirectional.ush,VirtualShadowMapProjectionSpot.ush,VirtualShadowMapSMRTTemplate.ush,VirtualShadowMapProjectionPCSS.ush}`

#### (b) 核心数据结构与精确位布局

1. **虚拟空间与 2D `PageTable` 几何规格**：
   - `VSM_PAGE_SIZE = 128`（$2^7$），`VSM_LEVEL0_DIM_PAGES_XY = 128`（$2^7$）$\Rightarrow$ 虚拟阴影分辨率 **$16384 \times 16384$**，最多 `VSM_MAX_MIP_LEVELS = 8` 级 Mip（`128×128` 页直至 `1×1` 页）；
   - `PageTable` 为单张 2D `R32_UINT` 纹理：顶部预留专用条带存放最多 `VSM_MAX_SINGLE_PAGE_SHADOW_MAPS = 8192` 个远距单页局部光，下方每个完整 VSM 占据 **`128 × 192`** 纹素矩形（上方 `128×128` 为 Level 0，下方 `128×64` 紧凑排布全部 Mip 1..7 尾表）。

2. **32-bit VSM 页表项精确位布局**（`VirtualShadowMapPageAccessCommon.ush:242-304`）：

   | 位区间 | 位宽 | 字段名 | 语义 |
   | --- | --- | --- | --- |
   | `[31]` | 1 bit | `bAnyLODValid` | 当前层级或某个更粗 Mip 层存在有效物理页映射（`0x80000000`） |
   | `[30]` | 1 bit | `bThisLODValidForRendering` | 本层直接绑定物理页且允许光栅化写入（`0x40000000`） |
   | `[29]` | 1 bit | `bIsSecondaryRequest` | 标记该页由次级请求（如远距/体积）触发（`0x20000000`） |
   | `[28:26]` | 3 bit | *Reserved* | 未使用保留位 |
   | `[25:20]` | 6 bit | `LODOffset` | `0` 表示本层直连物理页；$>0$ 表示经 `PropagateMappedMips` 指向更粗 `LODOffset` 层的回退物理页 |
   | `[19:10]` | 10 bit | `pPageY` | 物理页池 Y 坐标（`0..1023`） |
   | `[9:0]` | 10 bit | `pPageX` | 物理页池 X 坐标（`0..1023`） |

3. **物理页池与 8×8 接收者掩码**：
   - `PhysicalPagePool`（`Texture2DArray<uint>`）：Slice `0` 存放最终合并/动态 Reverse-Z 深度，独立切片 `StaticCachedArrayIndex` 专存**静态缓存深度**，并配对维护独立的静态 HZB 切片 `StaticHZBArrayIndex`；
   - `OutPageReceiverMasks`：每页 **$8\times 8$ 接收者位图**（按四个 4×4 `uint` 掩码存储），用于精确剔除未覆盖任何屏幕接收像素的阴影投射物。

#### (c) 具体算法、数学公式与原理解析

1. **17 级方向光 Clipmap 与局部光足迹公式**
   - **方向光 Clipmap（`VirtualShadowMapClipmap.cpp:58-350`、`VirtualShadowMapProjectionCommon.ush:42-76`）**：默认覆盖 `FirstLevel = 6` 至 `LastLevel = 22` 共 **17 级**，第 $L$ 级半径 $R(L) = 2^{L+1}$，深度范围缩放 `ZRangeScale = 1000.0`。每级中心按 `128 / 4 = 32` 页粒度对齐平移（`PageAddressOffset` 环形卷动），使相机移动时已缓存的物理页无需失效。分辨率偏置与像素采样层级：
     $$\text{LodScale} = \frac{0.5}{\text{ProjScale}_X} \cdot \frac{16384}{W_{\text{viewport}}}, \qquad \text{ResolutionLodBias} = \max(0,\, \text{BaseBias} + \log_2(\text{LodScale}) + \text{LightBias})$$
     $$L_{\text{clip}} = \frac{1}{2}\log_2\!\big(\|\mathbf{P} - \mathbf{O}_{\text{clip}}\|^2\big) + \text{DOFBias} + \text{ResolutionLodBias}$$
   - **局部光（聚光 / 6 面点光，`VirtualShadowMapProjectionCommon.ush:97-136`）**：将相机像素在世界空间的投影半径 $r_{\text{world}} = \text{DepthScale} / \min(W_{\text{view}}\cdot s_x, H_{\text{view}}\cdot s_y)$ 经 `ShadowViewToClipMatrix` 投影至阴影裁剪空间，求纹素足迹并选定 Mip（`GetMipLevelLocal`）：
     $$\text{Footprint} = \left|\frac{r_{\text{clip},x}}{r_{\text{clip},w}}\right| \cdot 2 \cdot 16384, \qquad m_{\text{local}} = \text{clamp}\!\big(\lfloor \log_2(\text{Footprint}) + \text{ShadowBias} + \text{GlobalBias} \rfloor,\; 0,\; 7\big)$$

2. **页标记、静/动物理页分离与延迟失效预算**（`VirtualShadowMapPageMarking.usf`、`VirtualShadowMapPhysicalPageManagement.usf`）
   - `PruneLightGridCS` 将分簇光照网格精简为投射 VSM 的光源列表（常规光源在前、远距单页光源在后）；`GeneratePageFlagsFromPixels`（遍历 SceneDepth / GBuffer / SingleLayerWater / HairStrands）与 `MarkPageFroxel`（遍历 Froxel 体积网格）联合标记 `OutPageRequestFlags`（`VSM_FLAG_ALLOCATED | VSM_FLAG_DETAIL_GEOMETRY | VSM_FLAG_PRIMARY_REQUEST`）并置位 8×8 `OutPageReceiverMasks`。
   - `UpdatePhysicalPageAddresses` 依据 `NextVirtualShadowMapData` 映射前帧缓存页（应用 Clipmap `PageAddressOffset`）并继承失效标记；`UpdatePhysicalPages` 在 GPU 端维护 4 条物理页队列（`LRU`、`AVAILABLE`、`EMPTY`、`REQUESTED`）保持跨帧 LRU 顺序。
   - **静/动彻底分离**：严格区分 `VSM_FLAG_STATIC_UNCACHED` 与 `VSM_FLAG_DYNAMIC_UNCACHED`。动态物体移动或启用 WPO 时，**仅失效动态页**而不触动 `StaticCachedArrayIndex` 切片；静态几何保持 95%+ 跨帧复用率，仅在投影前将静态切片快速拷贝/合并至 Slice 0。由 Nanite 流送 LOD 变化触发的静态失效走专用 `VSM_EXTENDED_FLAG_DEFERRED_INVALIDATION` 通道，并受 `DeferredInvalidationBudget` 限流摊销至多帧，避免镜头切换瞬间重绘尖峰。

3. **Nanite VSM 窗口化光栅化**（`NaniteClusterCulling.usf:665-865`、`NaniteCullingCommon.ush:552-680`）
   `VirtualShadowMapCompactViews.usf` 将活跃 Clipmap/Mip 视图紧缩为最多 `VSM_MAX_VIEWS_PER_GROUP = 48` 个的视图组。Nanite 剔除以 `VIRTUAL_TEXTURE_TARGET = 1` 运行：
   - 对照分层 `PageFlags`、`PageReceiverMasks`（渲染静态缓存页时关闭接收者掩码剔除，确保整页静态几何完整可复用）以及 `IsVisibleMaskedHZB`（静态投射物查静态 HZB，动态投射物查合并 HZB）；
   - 将跨多页的可见簇切分为窗口化 `FVisibleCluster`（HW 光栅窗口 `VSM_RASTER_WINDOW_PAGES = 4`，SW 光栅延迟页表缓存维度 `NANITE_VSM_PAGE_TABLE_CACHE_DIM = 8`），同时自动标脏 WPO/变形/LOD 变化触及的页；
   - 光栅化直接通过 `InterlockedMax(OutDepthBufferArray[PhysicalPosition], DepthInt)` 将 uint32 Reverse-Z 深度原子写入物理页池。

4. **SMRT 二次步长回溯与斜率深度外推**（`VirtualShadowMapSMRTTemplate.ush`、`VirtualShadowMapProjection{Directional,Spot}.ush`）
   - 对光源圆盘/球面采用 `UniformSampleDiskConcentric * Light.SourceRadius` 发射 `RayCount` 条抖动光线（方向光射程 `SMRTRayLengthScale * DistFromViewOrigin`，局部光按 $0.75\cdot\text{saturate}\!\left(\frac{1.5}{\cos\theta + \text{SMRTCotMaxRayAngleFromLight}\sin\theta}\right)$ 截断）。
   - 每条光线沿**从远到近（Back-to-Front）**方向执行 $N + 1$ 步（`SamplesPerRay + 1`），步进时间 $t_i \in [0, 1]$ 采用**二次分布**（近接收面采样更密以消除自阴影伪影）：
     $$t_i = \begin{cases} 0, & i = N \\[4pt] \left(1 - \dfrac{i + 1 - \text{StepOffset}}{N}\right)^2, & 0 \le i < N \end{cases}$$
   - **斜率深度外推防穿漏与防自遮挡**：定义参考深度容差 $\tau = 1.05\,|\Delta z_{\text{ref}}|$；当采样深度落在参考深度后方超出容差（$z_{\text{sample}} - z_{\text{ref}} > \tau$）时，认为光线穿过了前景遮挡物背后的空洞，改用此前记录的斜率线性外推连续表面深度，否则用受 `ExtrapolateSlope` 钳制的差分更新斜率并刷新历史：
     $$z_{\text{cmp}} = \begin{cases} s_{\text{slope}}\cdot \text{DepthSlope}\cdot (t_i - t_{\text{hist}}) + z_{\text{hist}}, & z_{\text{sample}} - z_{\text{ref}} > \tau \\ z_{\text{sample}}, & \text{otherwise} \end{cases}$$
     $$\text{DepthSlope} = \text{clamp}\!\left(\frac{z_{\text{sample}} - z_{\text{hist}}}{t_i - t_{\text{hist}}},\; -\text{SlopeClamp},\; +\text{SlopeClamp}\right)$$
     命中判定为 $|(z_{\text{ref}} - z_{\text{cmp}}) + 0.5\tau| < 0.5\tau$，并叠加最优法线斜率偏置 $2\max(0, \nabla z_{\text{UV}}\cdot \Delta \mathbf{u})$ 及波前级自适应早退（第 0 条全未命中 `WaveActiveAllTrue(!bHit)` 或经过 `SMRTAdaptiveRayCount` 条全命中 `WaveActiveAllTrue(RayMissCount == 0)` 即提前返回）。

5. **Wave-Uniform 单页 PCSS 锥形阻挡与无页表遍历优化**（`VirtualShadowMapProjectionPCSS.ush`）
   - 采用四维黄金比例准随机序列有限拒绝采样 `R4DiskSample` 生成近似均匀单位圆盘样本（命中率 ~95%）；
   - **二次核半径渐缩与 Clipmap 边界平滑**：令 $r_c = \min(r, 2 R_{\max})$，
     $$\text{TaperPCSSKernelRadius}(r, R_{\max}) = r_c \left(1 - \frac{r_c}{4 R_{\max}}\right)$$
     并通过 $R_{\max,\text{UV}} = \text{MaxRadiusTexels}\cdot 2^{\text{saturate}(L_{\text{clip}} - \lfloor L_{\text{clip}}\rfloor)} / 16384$ 随 Clipmap 小数层级平滑倍增最大纹素半径，消除级联交界处半影突变。
   - **锥形阻挡偏置（Cone-Shaped Blocker Bias）**：在扩展 $1.20\times$ 的搜索半径内采样阻挡物，并施加随圆盘半径线性增长的锥形深度门槛防止接收面自误判：
     $$z_{\text{blocker\_thresh}} = z_{\text{eff}} + \text{BlockerConeDepthScale}\cdot \|\text{SearchDisk}\|$$
     额外复用首采样已解析物理页（`SampleResolvedPageDepth`）零页表开销完成 `TotalSamples / 8` 次加权阻挡采样。
   - **波前平均阻挡距离与单页直采快路径**：以 `WaveActiveSum` / `WaveActiveCountBits` 计算波前一致的平均遮挡距离 $\bar{d}_{\text{occ}}$ 与统一滤波核半径：
     $$r_{\text{scaled}} = \max\!\Big(\text{TaperPCSSKernelRadius}\big(\text{clamp}(R_{\text{light}}\cdot \bar{d}_{\text{occ}}\cdot s_{\text{world}\to\text{UV}},\; 0.01 r_0,\; r_0),\; R_{\max,\text{UV}}\big),\; r_{\min,\text{UV}}\Big)$$
     随后判断整条波前是否落入**同一 Clipmap 级别且每条 Lane 的滤波包围盒均完全包含在 Lane 0 解析出的单一物理页 L0 UV 矩形内**：
     $$\text{bSinglePage} = \text{bClipmapUniform} \land \text{SharedPage.bValid} \land \text{WaveActiveAllTrue}(\text{bThisLaneFits} \land \text{MatchingLevel})$$
     一旦成立，整个 PCF 循环绕开 `PageTable` 查找，直接用物理页基址加位掩码偏移读取 `PhysicalPagePool.Load`，将高采样数软阴影的纹理访存减半。

#### (d) 上下游交互与同步边界
VSM 在主视图 `SceneDepth`（及 SingleLayerWater / HairStrands）就绪后立即执行页标记与物理页管理，随后驱动 Nanite VSM（消费 `FSceneCulling` 公共空间哈希与 `VirtualShadowMapCompactViews`）及非 Nanite 阴影绘制填充 `PhysicalPagePool`；紧接着静/动合并并重建 VSM HZB，供下游 `RenderLights`、`MegaLights`（VSM 屏幕/阴影测试）及体积雾光照采样消费。

---

## 5. `RenderCore` RDG 与 `VulkanRHI`

### 5.1 `RenderCore` RDG（Render Dependency Graph）

#### (a) 模块作用与定位
`FRDGBuilder` 是 UE 现代帧渲染的统一声明式调度编译器，将 `DeferredShadingRenderer` 注册的数百个 Nanite / Substrate / VT / VSM / 光照 / 后处理 Pass 编译为精简、并发、内存复用的 RHI 命令流，自动化完成**死 Pass 裁剪、RenderPass 合并、子资源屏障折叠、异步计算跨队列 Fork/Join 围栏插入与瞬态显存别名分配**。核心文件：
- `Engine/Source/Runtime/RenderCore/Private/RenderGraphBuilder.cpp`
- `Engine/Source/Runtime/RHICore/{Public,Private}/RHICoreTransientResourceAllocator.{h,cpp}`

#### (b) 核心数据结构与状态表示

| 结构 / 字段 | 所在文件 | 职责与内部表示 |
| --- | --- | --- |
| `FRDGBuilder` | `RenderGraphBuilder.cpp` | 按拓扑提交序维护 Pass 数组（`ProloguePass .. EpiloguePass`）、`CullPassStack` 与 `TransitionCreateQueue` |
| `FRDGSubresourceState` | `RenderGraphBuilder.cpp` | 追踪单个纹理子资源/缓冲的 `Access` 掩码、所属管线及有效生命窗口 `[FirstPass[Pipe], LastPass[Pipe]]` |
| `FRDGBarrierBatchBegin` / `End` | `RenderGraphBuilder.cpp` | 批量归集的 RHI 过渡提交容器，支持标记跨管线围栏 `SetUseCrossPipelineFence()` |
| `FRHITransientAllocationFences` | `RHICoreTransientResourceAllocator.h` | 记录瞬态资源在 Graphics 与 AsyncCompute 双管线上的精确获取/释放 Pass 边界，用于区间冲突判定 |
| `FRange` & `FAliasingOverlap` | `RHICoreTransientResourceAllocator.{h,cpp}` | 1D 堆空闲区间节点（`Offset`, `Size`, `Resource`, `Fences`）与被复写旧资源的别名屏障记录 |
| `TRHITransientResourceCache` | `RHICoreTransientResourceAllocator.h` | 按 `CityHash64WithSeed(CreateInfo, HeapOffset)` 缓存已放置（Placed）的 RHI 纹理/缓冲对象，免除每帧重复 `vkCreateImage` / `vkBindImageMemory` 开销 |

#### (c) 具体算法、数学公式与原理解析

1. **异步依赖构建与反向 DFS 死 Pass 裁剪**（`FRDGBuilder::Compile`，`RenderGraphBuilder.cpp:1375-1722`）
   - Pass 按拓扑顺序追加进图，`SetupPassDependencies`（可通过 `ProcessAsyncSetupQueue` 分发到后台 Worker 线程并行解析）逐子资源记录 Producer → Consumer 边以及跨管线 Producer/Consumer 句柄。
   - 外部提取资源（`AddCullRootTexture` / `AddCullRootBuffer`）与标记 `ERDGPassFlags::NeverCull` 的 Pass 作为根节点压入 `CullPassStack`；`FlushCullStack` 执行反向深度优先遍历（Backward DFS）标活所有可达 Pass，未触达的死 Pass 自动递减资源引用计数并被彻底剔除，零 GPU 执行与瞬态内存开销。

2. **相邻图形 RenderPass 合并（`MergeRenderPasses`）**（`RenderGraphBuilder.cpp:1475-1608`）
   顺序扫描存活的图形光栅 Pass，若相邻 Pass 共享兼容的 RenderTarget 绑定且无写后读冲突（`CanMergeBefore`、`bRenderPassOnlyWrites`），则将其合并为**单个 RHI RenderPass**（极大降低 Tile-Based GPU 与桌面端 Load/Store 带宽及子通道开销）：
   - 将整组全部前置屏障提升（Hoist）到首 Pass 前，对中间 Pass 置 `bSkipRenderPassEnd = 1` 与 `bSkipRenderPassBegin = 1`；
   - 将全部后置屏障沉降到末 Pass 后统一发出。

3. **屏障状态折叠与并行构建（`CompilePassBarriers` / `CollectPassBarriers`）**（`RenderGraphBuilder.cpp:3861-3995`）
   - `CompilePassBarriers` 遍历存活 Pass，对兼容的连续只读或允许重叠的 UAV 访问调用 `FRDGSubresourceState::IsMergeAllowed`，执行按位合并 `Access |= PassState->Access` 并向后延展 `[FirstPass[Pipe], LastPass[Pipe]]`，一次性消除冗余的 Read→Read 与非依赖 UAV 屏障。
   - `CollectPassBarriers` 生成批量 `FRDGBarrierBatchBegin` / `FRDGBarrierBatchEnd` 推入 `TransitionCreateQueue`，在 RHI 过渡编译阶段由多线程并发构造底层同步对象。

4. **Async Compute Fork / Join 自动围栏插入**（`RenderGraphBuilder.cpp:1610-1715`）
   RDG 通过正反两趟扫描为每段异步计算窗口计算最紧致的跨队列同步点，最大化图形与异步计算的重叠窗口（如 HZB、Lumen、VSM 与图形光栅并行）：
   - **前向扫描（Fork）**：对每个存活的 `AsyncCompute` Pass，求最晚图形前置依赖：
     $$P_{\text{fork}} = \max\!\big(\text{CrossPipelineProducer},\; P_{\text{fork,curr}},\; P_{\text{prologue}}\big)$$
     当 Fork 点推进时，置位 `GraphicsForkPass->bGraphicsFork = 1` 与 `AsyncComputePass->bAsyncComputeBegin = 1`，开启 `EpilogueBarriersToBeginForAsyncCompute.SetUseCrossPipelineFence()`，并将其挂载为异步计算 Pass 前置屏障的显式等待依赖。
   - **反向扫描（Join）**：寻找最早的存活图形消费端：
     $$P_{\text{join}} = \min\!\big(\text{CrossPipelineConsumer},\; P_{\text{join,curr}},\; P_{\text{epilogue}}\big)$$
     当 Join 点收敛时，置位 `AsyncComputePass->bAsyncComputeEnd = 1` 与 `GraphicsJoinPass->bGraphicsJoin = 1`，将带跨队列围栏的 `EpilogueBarriersToBeginForGraphics` 挂载至 `GraphicsJoinPass` 的前置屏障。
   - **安全生命周期保守扩展**：若未启用 `bAsyncComputeTransientAliasing`，凡被异步计算触及的瞬态资源，其显存占用区间自动扩展至 $[P_{\text{fork}}.\text{Prologue},\; P_{\text{join}}.\text{Epilogue}]$，杜绝跨队列内存覆写竞态。

5. **1D 堆区间与 Page-Span 瞬态显存别名分配**（`FRDGBuilder::AllocateTransientResources`、`RHICoreTransientResourceAllocator.{h,cpp}`）
   RDG 按 Pass 顺序发射 `FCollectResourceOp::{Allocate, Deallocate}` 生命周期事件流（附带双管线 `FRHITransientAllocationFences`），交由两套物理别名策略处理：
   - **1D 堆区间别名（`FRHITransientHeapAllocator`，Vulkan / D3D12 / Metal 主路径）**：维护按字节偏移排序的空闲区间链表 `FRange`。分配时采用 First-Fit 扫描连续空闲区间，检查双管线围栏无交叠冲突：
     $$\neg\,\text{FRHITransientAllocationFences::Contains}(\text{Range.Fences},\; \text{AllocFences})$$
     收集被覆写旧资源列表 `FAliasingOverlap(PrevResource, AcquireFence)` 以自动插入底层 Aliasing Barrier；通过 `TRHITransientResourceCache` 按 `CityHash64WithSeed(CreateInfo, HeapOffset)` 复用放置资源（默认单堆 `MinimumHeapSize = 128 MB`，每堆缓存 64 张纹理 + 64 个缓冲，GC 延迟 16 周期，支持 `ERHITransientResourceCreateMode::Task` 多线程异步创建）。
   - **Page-Span 虚拟页别名（`FRHITransientPageSpanAllocator` / `FRHITransientPagePool`）**：在支持虚拟地址映射的平台上，将物理页切分为非连续 Span（`PageToSpanStart/End`、`FPageMapRequest`）映射至连续虚拟地址空间，根除大尺寸纹理导致的 1D 堆外部碎片。

#### (d) 上下游交互与同步边界
Render Thread 在每帧 `DeferredShadingRenderer::Render` 中仅做轻量级图构建，真正繁重的 RHI 过渡创建、Placed 资源获取与并行命令列表录制均在 `FRDGBuilder::Execute()` 中以 TaskGraph 任务并发派发，并将生成的 `FRHICommandList` 批次移交 RHI 线程/提交队列。

---

### 5.2 `VulkanRHI` 现代硬件抽象层

#### (a) 模块作用与定位
UE 5.10 的 `VulkanRHI` 全面迈向 Vulkan 1.3+ 现代无绑定、显式同步与低卡顿管线架构：支持 **`VK_EXT_descriptor_heap` 与 `VK_EXT_descriptor_buffer` 双模式 Bindless**、**Sync2 屏障折叠与 Split Barrier**、**三类硬件队列 + Timeline Semaphore 无锁提交/中断回收**，以及 **LRU/分块 PSO 缓存与 `VK_EXT_shader_object`**。核心文件位于 `Engine/Source/Runtime/VulkanRHI/Private/`：
- `VulkanBindlessDescriptorManager.{h,cpp}`
- `VulkanBarriers.{h,cpp}`
- `VulkanSubmission.{h,cpp}`、`VulkanQueue.{h,cpp}`
- `VulkanPipeline.{h,cpp}`、`VulkanChunkedPipelineCache.{h,cpp}`、`VulkanShaderObjectManager.{h,cpp}`

#### (b) 核心数据结构与双模式 Bindless 布局

1. **双模式硬件 Bindless 描述符管理（`FVulkanBindlessDescriptorManager`）**
   初始化时根据设备扩展能力选择 `EBindlessType`，统一由 `FRHIHeapDescriptorAllocator` 管理独立的 GPU `SamplerState` 堆与 `ResourceState` 堆，并配套固定 **256 字节 Push Data**（`RequiredPushDataSize = 256`）传递根常量与表偏移：

   | Bindless 模式 | Vulkan 扩展与创建标志 | 堆绑定与描述符写入接口 |
   | --- | --- | --- |
   | **`DescriptorHeap`** | `VK_EXT_descriptor_heap` + `VK_PIPELINE_CREATE_2_DESCRIPTOR_HEAP_BIT_EXT` | `VkBindHeapInfoEXT` 绑定堆；直接经 `VkImageDescriptorInfoEXT`、`VkTexelBufferDescriptorInfoEXT`、`VkDeviceAddressRangeEXT` 写入；每着色阶段配置 `VkDescriptorSetAndBindingMappingEXT` |
   | **`DescriptorBuffer`** | `VK_EXT_descriptor_buffer` + `VK_PIPELINE_CREATE_2_DESCRIPTOR_BUFFER_BIT_EXT` | `VkDescriptorBufferBindingInfoEXT` + `BindlessPipelineLayout` 绑定；CPU 将原始硬件描述符字节直接写入映射缓冲区（`CPUDescriptorMemory` / `MappedPointer`） |

2. **三类硬件队列与无锁同步对象**（`VulkanSubmission.{h,cpp}`、`VulkanQueue.{h,cpp}`）
   - 显式划分三种队列 `EVulkanQueueType`：**`Graphics`**、**`AsyncCompute`**、**`Transfer`**。
   - 每条队列独占两条无锁 `TSpscQueue`（`PendingSubmission` 与 `PendingInterrupt`）及一条单调递增的 **`VK_SEMAPHORE_TYPE_TIMELINE_KHR`** 信号量（`NextTimelineSemaphoreValue` / `CompletedTimelineSemaphoreValue`），对外封装为引用计数的 `FVulkanSyncPoint`（关联 `FGraphEvent`）。

#### (c) 核心算法与同步/管线编译原理解析

1. **Sync2 屏障折叠与 Split Barrier（`FVulkanPipelineBarrier`）**
   - 统一批处理 `VkMemoryBarrier2`、`VkImageMemoryBarrier2` 与 `VkBufferMemoryBarrier2`，经 `vkCmdPipelineBarrier2KHR`（`VkDependencyInfo`）单次提交；
   - **全局内存屏障折叠（`r.Vulkan.UseMemoryBarrierOpt = 1`）**：将所有 Buffer 屏障及**不触发图像布局转换（No Layout Transition）**的 Image 屏障自动合并进**单条全局 `VkMemoryBarrier2`**，大幅缩减驱动遍历屏障数组的 CPU 开销；
   - 支持按 `r.Vulkan.MaxBarriersPerBatch` 分批提交，开启 `r.Vulkan.AllowSplitBarriers` 时使用 Sync2 `VkEvent` 实现异步拆分屏障（`FVulkanTransitionData::EventHandle`，将等待推迟到真正消费的 Pass 之前）；跨队列所有权转移则自动使用 `FVulkanTransitionData::Semaphore`。

2. **Timeline Semaphore 批量提交与中断线程回收（`FVulkanQueue::SubmitQueuedPayloads`）**
   - **批量提交流程**：
     1. 校验该 Payload 等待的全部跨队列 Binary Semaphore 均已被对应源队列发出（查询 `SignaledSemas` 映射表），否则暂缓提交防止死锁；
     2. 当 `Device.UseMinimalSubmits()` 为真时，将相邻无外部依赖的 Payload 合并以减少内核态切换；
     3. 稀疏内存绑定经 `vkQueueBindSparse` 独立处理；
     4. 将所有就绪 Payload 打包进单次批量 `vkQueueSubmit`，串联 `VkTimelineSemaphoreSubmitInfo` 在命令末尾递增信号 `Payload->TimelineSemaphoreValue`。
   - **专用中断回收线程（`ProcessInterruptQueue`）**：查询或阻塞等待各队列 Timeline Semaphore 推进值，按序退役已完成 Payload、回收 `FVulkanDescriptorPoolSetContainer` 与 `TransientDescriptors` 描述符槽位，并触发 CPU 端 `FVulkanSyncPoint` 事件（驱动 VT Staging 读回、帧节拍释放与延迟销毁队列）。

3. **PSO LRU/分块缓存与 `VK_EXT_shader_object`**
   - **`FVulkanPipelineStateCacheManager`**：维护受 `FRWLock` 保护的 `GlobalPSOCache` 与 `CurrentPrecompilingPSOCache`（`VkPipelineCache`），以 `FVulkanPSOKey`（`FGfxPipelineDesc::CreateKey2`）索引 `GraphicsPSOLockedMap`；支持内存有界的 LRU 管线驱逐（`FVulkanGraphicsPipelineStateLRU` + `LRU2SizeList`，持久化于 `FVulkanLRUCacheFile`）防止长会话显存膨胀。
   - **`FVulkanChunkedPipelineCacheManager`**：提供分块磁盘/预编译 PSO 缓存（`CreateIfPresent` / `CreateAndStorePSO`），降低首次启动与流送加载时的集中编译尖峰。
   - **`FVulkanShaderObjectManager`**：封装 **`VK_EXT_shader_object`**（`CreateShaderObject` / `CreateLinkedShaderObjects`），允许各着色器阶段解耦独立编译与绑定，从根源规避巨型组合 PSO 编译引发的帧率卡顿（Shader Compilation Hitch）。

#### (d) 上下游交互与跨线程同步边界
```mermaid
flowchart LR
  RDG["FRDGBuilder::Execute (并行任务录制 RHI CmdList)"] --> CTX["FVulkanCommandListContext (Sync2 屏障折叠 / Bindless 堆绑定 / PSO 或 ShaderObject)"]
  CTX --> SUB_Q["TSpscQueue PendingSubmission (Graphics / AsyncCompute / Transfer)"]
  SUB_Q --> SUB_TH["Submission Thread: SubmitQueuedPayloads (校验 SignaledSemas -> 批量 vkQueueSubmit + TimelineSemaphore)"]
  SUB_TH --> GPU["GPU 三类硬件队列并行执行 (Graphics / AsyncCompute / Transfer)"]
  GPU --> INT_TH["Interrupt Thread: ProcessInterruptQueue (轮询/等待 Timeline Value)"]
  INT_TH --> REC["退役 Payload / 回收 DescriptorPool 与 TransientDescriptors / 触发 FVulkanSyncPoint"]
  REC -. "释放 Staging Fence / 帧预算" .-> RDG
```
整个 RHI 后端通过 `TSpscQueue` 与 `TimelineSemaphore` 将“命令录制（Parallel Workers）— 内核提交（Submission Thread）— 硬件完成回收（Interrupt Thread）”彻底解耦为无锁三段流水线。

---

## 6. 单帧几何 → 材质 → 阴影 → RDG → RHI 全链路交互全景

基于 `DeferredShadingRenderer.cpp:1771-3535` 的真实帧执行顺序，以下全景图与数据契约表给出上述五大子系统在单帧内的精确上下游依赖、队列归属与跨帧同步环路。

### 6.1 单帧端到端数据流全景图

```mermaid
flowchart TD
  subgraph S0["Phase 0: 帧首状态同步与增量更新 (DeferredShadingRenderer.cpp:1771-2322)"]
    VT_BEGIN["FVirtualTextureSystem::BeginUpdate (Map 3 帧前 Staging 环 -> LRU 换页 -> RVT 压缩/页表刷新)"]
    GPUSCENE["FScene::UpdateAllPrimitiveSceneInfos (GPUScene 异步散射上传 + SceneCulling 8x8x8 哈希块与 64 实例 Chunk 更新)"]
    VSM_INIT["FVirtualShadowMapArray::Initialize (分配 17 级 Clipmap 与局部光槽位) + BeginInitViews/EndInitViews"]
    SUB_INIT["Substrate::InitialiseSubstrateFrameSceneData (分配 MaterialTextureArray / TopLayerTexture / Tile 缓冲)"]
  end

  subgraph S1["Phase 1: Nanite 主可见性几何管线 (DeferredShadingRenderer.cpp:2406)"]
    SC_BROAD["SceneCullingRenderer (Cell/Chunk 粗剔除 -> 32-bit ActiveViewMask 工作项)"]
    N_MAIN["Nanite Main Pass: InstanceCull -> 自适应多级 BFS NodeCull (Simple/Complex) -> ClusterCull (前帧 HZB) + Assembly 变换池"]
    N_SPLIT1["NaniteSplit Main (6 级递归细分 + Niessner-Loop 法线锥包围盒)"]
    N_RAST1["Main 光栅化: 32px HW/SW 分流 + 4x4x4 体素 10 步 DDA + 细分 Dicing -> VisBuffer64"]
    HZB_BUILD["BuildHZB (基于当帧 VisBuffer64 构建 Hi-Z)"]
    N_POST["Nanite Post Pass: 复查被前帧遮挡节点/簇/Patch (当帧 HZB) -> 补全 VisBuffer64"]
    N_DEPTH["NaniteDepthExport (导出 SceneDepth / Stencil / Velocity)"]
  end

  subgraph S2["Phase 2: BasePass 与 Substrate 材质导出 (DeferredShadingRenderer.cpp:2997)"]
    N_BIN["NaniteShadeBinning (VisBuffer64 VRS 感知分桶 -> Compute 材质求值 + SGGX 采样 + VT 采样/反馈)"]
    NON_N["Non-Nanite BasePass (硬件光栅 + VT 采样/反馈)"]
    SUB_EXP["FSubstrateTree 算子求值 -> 压缩写入 MaterialTextureArray (Layout 0/1/2) + TopLayerTexture"]
  end

  subgraph S3["Phase 3: Substrate 分类与 VSM 阴影生成 (DeferredShadingRenderer.cpp:3106-3300)"]
    SUB_CLS["Substrate TileMainCS (8x8 9 分类) + ClosureTileMainCS (多闭合偏移表) + DBuffer 贴花"]
    VSM_MARK["VSM PageMarking (SceneDepth/Froxel/SLW/Hair -> PageFlags + 8x8 ReceiverMasks)"]
    VSM_MGT["VSM PhysicalPageManagement (4 队列 LRU + 静/动物理页分离 + 延迟失效预算)"]
    VSM_RAST["CompactViews (<=48 视图组) -> Nanite VSM 窗口化光栅 + Non-Nanite VSM -> PhysicalPagePool + 静动合并 + VSM HZB"]
  end

  subgraph S4["Phase 4: 延迟光照、后处理与 VT 反馈回读 (DeferredShadingRenderer.cpp:3431-3535)"]
    LIGHTS["RenderLights / MegaLights: VSM (SMRT 二次步长斜率外推 / Wave-Uniform 单页 PCSS) + Substrate 分 Tile 闭合求值"]
    SUB_POST["Substrate OpaqueRoughRefraction + SSS 扩散 Pass"]
    VT_COMP["EndVirtualTextureFeedback (3-Pass GPU 哈希紧缩 -> Copy 至 8 槽 Staging Ring + Signal Fence)"]
  end

  subgraph S5["Phase 5: RDG 编译与 VulkanRHI 多队列执行 (FRDGBuilder::Execute)"]
    RDG_COMP["FRDGBuilder::Compile (死 Pass 裁剪 / RenderPass 合并 / Sync2 屏障折叠 / AsyncCompute Fork-Join / 1D 与 Page-Span 瞬态别名)"]
    VK_EXEC["VulkanRHI (DescriptorHeap 或 DescriptorBuffer Bindless / vkCmdPipelineBarrier2KHR / PSO LRU 或 ShaderObject / 三队列 Timeline Submit)"]
  end

  VT_BEGIN --> N_BIN
  VT_BEGIN --> NON_N
  GPUSCENE --> SC_BROAD
  GPUSCENE --> VSM_RAST
  VSM_INIT --> VSM_MARK
  SUB_INIT --> SUB_EXP

  SC_BROAD --> N_MAIN
  N_MAIN --> N_SPLIT1
  N_MAIN --> N_RAST1
  N_SPLIT1 --> N_RAST1
  N_RAST1 --> HZB_BUILD
  N_MAIN -. "Occluded Pass-1 队列" .-> N_POST
  HZB_BUILD --> N_POST
  N_POST --> N_DEPTH

  N_POST --> N_BIN
  N_DEPTH --> NON_N
  N_BIN --> SUB_EXP
  NON_N --> SUB_EXP

  SUB_EXP --> SUB_CLS
  N_DEPTH --> VSM_MARK
  VSM_MARK --> VSM_MGT
  VSM_MGT --> VSM_RAST
  SC_BROAD --> VSM_RAST

  SUB_CLS --> LIGHTS
  VSM_RAST --> LIGHTS
  LIGHTS --> SUB_POST
  SUB_EXP --> VT_COMP
  VT_COMP -. "3 帧后无阻塞读回" .-> VT_BEGIN

  SUB_POST --> RDG_COMP
  VT_COMP --> RDG_COMP
  RDG_COMP --> VK_EXEC
```

### 6.2 跨模块关键数据契约与同步边界总表

| 生产者模块 | 消费者模块 | 核心数据契约（资源 / 位布局） | 跨线程 / 跨队列同步边界 |
| --- | --- | --- | --- |
| **`FGPUScene` + `FSceneCulling`** | `Nanite` 主视图 & VSM / 非 Nanite 剔除 | SOA `GPUScene*` 缓冲（24-bit InstanceId）、8×8×8 哈希块 `FPackedCellHeader`、64 实例 Chunk 与 32-bit `ActiveViewMask` | 帧首 RT 增量提交 `FRDGAsyncScatterUploadBuffer`；RDG 屏障确保所有实例剔除开始前上传完成 |
| **`Nanite` 剔除与光栅化** | `NaniteShadeBinning`、`NaniteDepthExport`、HZB | 64-bit `VisBuffer64`（`[63:32]` Reverse-Z + `[31:8]` 1-based Cluster + `[7:0]` Prim）、`VisibleClustersSWHW` 双向队列、24-bit `InOutAssemblyTransforms` | Main Pass 与 Post Pass 之间由当帧 `BuildHZB` 严格串行；`NaniteSplit` 通过间接参数链衔接 SW 光栅化 |
| **`NaniteShadeBinning` + BasePass** | `Substrate` 分类与延迟光照 | `MaterialTextureArray`（Layout 0 固定 8B / Layout 1 Single / Layout 2 Complex）、`TopLayerTexture`、VT 32-bit 原始反馈 UAV | 全屏 `TileMainCS` 前由 RDG 自动插入 `UAV -> SRV` 过渡屏障（Sync2 `VkMemoryBarrier2` 折叠） |
| **`Substrate` 分类 Pass** | `RenderLights`、`MegaLights`、`Lumen`、SSS / 粗糙折射 | 9 类 8×8 Tile 间接参数缓冲、`RWClosureOffsetTexture`（8×4b）、1×/2×/4× `RWClosureTileBuffer` | 分类可与 VSM 光栅化并行调度；后续所有光照/GI Pass 消费只读 Tile Indirect Args，避免同步冲突 |
| **`Virtual Texturing`（GPU 紧缩）** | 下一帧 `FVirtualTextureSystem::BeginUpdate`（CPU） | 紧缩 `(PageID, Count)` `uint2` 列表、16b/32b `PageTable`、物理缓存图集（含 RVT BC/ASTC 块压缩） | 8 槽 `FStagingBufferRHIRef` + `FGPUFenceRHIRef` 环形缓冲（默认 3 帧延迟）；Interrupt Thread 信号 `FVulkanSyncPoint` 后 CPU 零阻塞 `Map()` |
| **`Virtual Shadow Maps`** | `RenderLights`、`MegaLights`、体积雾 | 2D `PageTable`（`128×192` + 8192 单页条带）、`PhysicalPagePool`（静态/动态切片）、`StaticHZB`、8×8 `OutPageReceiverMasks` | 依赖 `SceneDepth` 后启动；Nanite VSM 复用 `FSceneCulling` 视图组；静/动切片合并并建 VSM HZB 后方可进入 SMRT/PCSS 投影 |
| **`FRDGBuilder`** | `VulkanRHI` 三类硬件队列 | 合并 RenderPass、批量 `FRDGBarrierBatch`、Fork/Join 跨队列围栏、`FRHITransientHeapAllocator` 1D/Page-Span 别名资源 + `FAliasingOverlap` | 并行录制 CmdList → `TSpscQueue` 送交 Submission Thread → 批量 `vkQueueSubmit` + `TimelineSemaphore` → Interrupt Thread 异步回收描述符与帧资源 |
