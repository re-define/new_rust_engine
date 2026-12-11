# 08. Unreal Engine 5.7+ 几何系统（Mesh / GPUScene / Nanite 编码流式与自适应剔除 / 混合光栅化 / Assemblies / Tessellation）源码与算法深度剖析及 `new_rust_engine` 对比

> 返回总索引：[UE5 八大核心子系统源码分析总览](../ue5_source_analysis.md) · 相关专章：[07. Nanite 体素化、SGGX 与骨骼蒙皮算法全解](07_nanite_voxelization_and_skinning.md)

---

## 1. `ue5-main`（5.10.0）几何系统的五大最新代际演进

直接通读 `ue5-main` 源码可以发现，UE 5.7+ 的几何与 Nanite 架构相比早期 UE 5.0–5.4 已发生五次重大演进：
1. **彻底废除 Persistent Threads（持久线程）BVH 剔除**：旧 `MainAndPostNodesAndClusterBatches` 持久线程工作窃取循环已从 `Engine/Shaders/Private/Nanite/` 与 `Renderer/Private/Nanite/` 中完全移除，全面替换为 **Simple/Complex 双端队列分类 + 多级投机自适应扇出间接派发（单次 Dispatch 最多下探 3 层 BVH）+ 32 簇稀疏候选范围记录（单次 64-bit Wave 原子）**。
2. **统一 `FFixupChunk` 取代 `FClusterFixup`/`FHierarchyFixup`**：单个部件的安装/卸载可同时修补多个共享层级位置，原生支撑零展平 **Nanite Assemblies** 与按需光追 **CLAS**。
3. **统一 `FSkinningSceneExtension`**：合并原 Nanite 专用蒙皮扩展与传统 GPU 蒙皮，通过 6 个持久化 GPU 场景缓冲与可插拔 `FSkinningTransformProvider` 统一驱动所有蒙皮几何。
4. **`FGPUScene` 分块 SOA + 2 GiB Reserved Resources + 48 B 压缩实例**，以及无 `UObject` 的 **`FastGeo`** 流式容器。
5. **两阶段 Nanite Tessellation 细分与位移**：内联 Wave-Cache 立即切分（$\le 8$）+ 6 级 `PatchSplit` 法线锥位移包围盒与 HZB 剔除 + 预计算无裂缝细分表。

---

## 2. Unreal Engine 5.7+ 核心网格、蒙皮、`FGPUScene` 与运行时几何

### 2.1 创作拓扑 IR（`FMeshDescription`）vs 拆分 SOA 烘焙流（`FStaticMeshLODResources`）

- **编辑器拓扑 IR（`FMeshDescription`，`Engine/Source/Runtime/MeshDescription/Public/MeshDescription.h`）**：仅存在于 `WITH_EDITORONLY_DATA`，永不直传 GPU。以 7 个类型化元素容器分离拓扑顶点（`FVertexID`）与着色切角（`FVertexInstanceID`，支持 n 边形 `FPolygonID`、最多 8 套 UV）、8 个惰性反向邻接索引器（`FMeshElementIndexer`），并通过内容寻址 `FIoHash`（`FMeshDescriptionCacheId`）驱动 DDC 增量烘焙。
- **传统静态网格拆分 SOA 流（`StaticMeshResources.h`、`PositionVertexBuffer.h`、`StaticMeshVertexBuffer.h`、`RawIndexBuffer.h`）**：
  - `FPositionVertexBuffer`：**12 B/vert** 纯位置流（深度/阴影通道**仅拉取此流**，极大节省 L2 带宽）；
  - `FStaticMeshVertexBuffer`：进一步拆分为 `TangentsVertexBuffer`（`TangentX + TangentZ`，默认 `FPackedNormal` **8 B/vert**，高精 16 B）与 `TexCoordVertexBuffer`（默认 `FVector2DHalf` **4 B/UV**）；
  - `FColorVertexBuffer`：可选 4 B 顶点色。**默认静态顶点总计仅 24 B/vert**！
  - `FRawStaticIndexBuffer` 自动选用 **16-bit / 32-bit** 索引，并额外焊接相同位置跨 UV 缝顶点构建 `DepthOnlyIndexBuffer` 减少深度 Pass 顶点着色次数；非内联 LOD 存 `StreamingBulkData` 经 `FRHIResourceReplaceBatcher` 无缝热换。
- **运行时程序化网格（`FDynamicMesh3`，`Engine/Source/Runtime/GeometryCore/Public/DynamicMesh/DynamicMesh3.h`）**：面向实时布尔/重网格化/雕刻的索引边-三角流形结构，采用分块 `TDynamicVector<FVector3d>`（双精度位置防数值退化）、4 元组 `FEdge { Vert[2], Tri[2] }`、`FSmallListSet` 1-环边表、引用计数稀疏 ID（`FRefCountVector` 支持 $O(1)$ 删改）与独立角点属性覆盖层（`FDynamicMeshAttributeSet`）。

### 2.2 统一蒙皮扩展（`FSkinningSceneExtension`）与 `FGPUSkinCache`

- **`FSkinningSceneExtension`**（`Engine/Source/Runtime/Renderer/Private/Skinning/SkinningSceneExtension.{h,cpp}`、`Engine/Shaders/Shared/SkinningDefinitions.h`）：
  - 维护 6 个持久化 GPU 场景缓冲（按需自动碎片整理 `r.Skinning.Buffers.Defrag`）：`HeaderDataBuffer`（位打包偏移 + **1-bit `CurrentTransformSlot` 双帧当前/上帧乒乓**）、`PrimitiveToBatchBuffer`（群体/植被共享骨架槽与可见性裁剪）、`BoneMap`/`BoneHierarchy`/`BoneObjectSpace`、以及 `TransformDataBuffer`（`FMatrix3x4` **48 B/骨** 或 `float3 + 9×fp16` **32 B/骨** 压缩矩阵）。
  - 通过可插拔 `FSkinningTransformProvider`（`RefPose` / `MeshObject` / `AnimBank` / `AnimSequence` / `AnimRuntime`）解耦动画求值与渲染，并支持 GPU 挂点解析（`FResolveAttachmentBlockHeader`）直写 `GPUScene`。
- **`FGPUSkinCache`**（`Engine/Source/Runtime/Engine/Private/GPUSkinCache.cpp`）：对多通道复用的传统高模蒙皮角色单帧仅执行一次 Compute 蒙皮输出双缓冲 `PositionBuffers[2]` + `Tangents`（供 PrePass/Shadow/BasePass/Velocity/RayTracing BLAS 零拷贝复用）；UE 5.7+ 默认采用 **`HalfEdgeGather`**（基于 `FSkeletalMeshHalfEdgeBuffer` 遍历 1-环顶点，**零原子操作重算切线**）并输出 GPU 动态紧密包围盒（`FDynamicMeshBoundsBuffer`）。

### 2.3 持久化 `FGPUScene`、`FMeshDrawCommand` 与 `FastGeo`

- **`FGPUScene`**（`Engine/Source/Runtime/Renderer/Private/GPUScene.{h,cpp}`、`Engine/Shaders/Private/SceneData.ush`）：
  - 5 个持久化 VRAM 缓冲：`PrimitiveBuffer`（704 B/图元，含 LWC `FDFMatrix` 与 `NaniteAssemblyTransformOffset/Count`）、`InstanceSceneDataBuffer`（最高 16M 实例，**4,096 实例/Tile 的分块 SOA 布局** + **2 GiB Reserved Resources** 按 16 MiB 步长按需提交物理显存）、`InstancePayloadDataBuffer`（按 12-bit 标志位变长存储——**静态实例不存 `PrevLocalToWorld`（0 字节）**）、`LightmapDataBuffer` 与 `LightDataBuffer`。
  - **压缩实例变换（48 B/实例）**：将旋转 + 非均匀缩放压入 1 个 `uint4`（16 B：半球八面体 16+16 bit Z 轴 + 15-bit 自旋 + 3×16-bit 缩放尾数 + 8-bit 共享指数）+ 12 B 平移 = 32 B 变换 + 16 B 头。
  - **脏增量散射上传**：仅对脏图元/实例并行打包 `FRDGAsyncScatterUploadBuffer` 由 Compute Shader 散射写入 VRAM，静态场景每帧上传接近 **0 字节**。
- **`FMeshDrawCommand` 缓存与 `FastGeo`**：静态传统网格在 `AddToScene` 时一次性缓存 PSO/绑定/流并支持自动合批，经 `FInstanceCullingManager` 批处理 GPU 剔除；`FastGeo`（`Engine/Plugins/Experimental/FastGeoStreaming/`）将 World Partition 静态单元编译为无 `UObject`/无 GC 的连续 C++ 结构体数组（`FFastGeoComponentCluster`），在 Worker 线程异步完成 PSO 预编译、渲染代理与 Chaos 物理注册。

---

## 3. Nanite 离线构建、比特流编码、Assemblies 与虚拟页流算法

```mermaid
flowchart TB
    subgraph Build["一、NaniteBuilder & NaniteEncode (离线构建与编码)"]
        B1["METIS 图划分 (<=128 tris/簇)\n+ Morton 局部性连接 + 跨组共享边加权破缝"] --> B2["边界锁定 Hoppe 属性 QEM\n(2^k 幂次无损归一化 + 体积/边界二次型)"]
        B2 --> B3["FClusterDAG 2:1 归约\n共享父 LODBounds + 单调 ParentLODError\n(同步支持 Voxels / Curves / Assemblies)"]
        B3 --> B4["无环粗->细页分配 (32KB Root / 128KB Stream)\n+ 21b 网格量化 + 32 缓存条带 + 八面体法线 + 20b UV\n+ 统一 FFixupChunk"]
    end

    subgraph Stream["二、NaniteStreamingManager (虚拟页流与 GPU 转码)"]
        S1["GPU 发射 FStreamingRequest (优先值 + 祖父依赖+1)"] --> S2["FNaniteStreamingLRU + QualityScaleFactor [0.3..1.0]\n+ IOStore 异步批量读"]
        S2 --> S3["两阶段 GPU 转码 (TranscodePageToGPU)\nPass1 独立解码 + Wave 前缀和\nPass2 解析父页 VertexRefs"]
        S3 --> S4["哈希合并散射修补 (ScatterUpdates)\n更新 Cluster 叶子位与 Hierarchy MinLODError 符号位"]
    end

    subgraph CullRast["三、自适应剔除、Tessellation 与混合 HW/SW 光栅化"]
        C1["InstanceCull -> Simple/Complex 双端队列"] --> C2["NodeCull_0..N (单次最多下探 3 层投机自适应扇出)\n+ 32 簇稀疏范围记录 (单次 64b Wave 原子) + 两阶段 HZB"]
        C2 --> C3["ClusterCull: GetProjectedEdgeScales 精确球投影截断\n分流: SW Micropoly / HW Mesh / Voxel / Tessellation"]
        C3 --> C4["Nanite Tessellation: <=8 内联 Wave-Cache 立即切分\n>8 经 6 级 PatchSplit (法线锥 DisplaceBounds + HZB)"]
        C3 --> C5["SW 16.8 亚像素无分支 Top-Left 扫描线光栅化\n+ HW Mesh/WorkGraph -> 64b InterlockedMax VisBuffer64"]
        C4 --> C5
    end

    B4 --> S2
    S4 --> C2
```

### 3.1 METIS 图划分、边界锁定属性 QEM 与单调 DAG 不变量

源码位于 `Engine/Source/Developer/NaniteBuilder/Private/{ClusterDAG.cpp, Cluster.cpp, GraphPartitioner.cpp}` 与 `MeshSimplifier/Private/Quadric.h`：

1. **图划分与破缝加权**：
   - 叶层以 `FGraphPartitioner(NumTris, 124, 128)` 递归调用 `METIS_PartGraphRecursive`（2 路切分，共享网格边权重 `260`、30-bit Morton 邻域 `BuildLocalityLinks` 权重 `1`）。
   - 分组归约（8–32 簇/组，2:1 缩减）时，共享簇边权重为 `NumSharedEdges * (bSiblings ? 12 : 16) + 4`——**故意给非兄弟簇更高权重以打破上一层分组边界**，确保上一层被锁死的边界顶点在下一层立即解冻参与简化！
2. **无损缩放 Hoppe 属性 QEM**：
   - 简化前将顶点按 2 的整数次幂 $2^{\text{Exp}(0.25) - \text{Exp}(\sqrt{A/N})}$ 归一化（IEEE 754 仅改指数零舍入误差），用双精度 `FQuadricAttr`（几何平面 + 体积约束 + 法线/切线/UV/顶点色属性二次型 + 边界 `FEdgeQuadric` 权重 `2.0`）塌缩；组外共享边两端点执行 `LockPosition` 锁死，保证跨 LOD 严格无裂缝。
3. **共享截断不变量**：同组生成的全部父簇强制赋以**完全相同的** `LODBounds = EnclosingSphere(Children.LODBounds)` 与单调误差 `LODError = max(max(Child.LODError * Scale), SimplifyError)`，使相邻簇在 GPU 端做出严格同步的 LOD 截断判定。

### 3.2 极高压缩率比特流编码与两阶段 GPU 转码

源码位于 `NaniteBuilder/Private/Encode/NaniteEncode*.cpp` 与 `NaniteTranscode.usf`：

- **无环页分配**：Root 页固定 **32 KB（最多 64 簇，常驻）**，Streaming 页 **128 KB（最多 256 簇，可相对编码且依赖链上限 6 层）**；按 `(AssemblyPartIndex asc, MipLevel desc, 奇偶交替 MortonXYZ)` 排序，确保父页编号严格小于子页，构成无环流式依赖 DAG。
- **比特级压缩编码**：
  - **位置量化**：全局统一网格 $2^{\text{PositionPrecision}}$（自动精度 $\ge 2^{-4} = 1/16\text{ cm}$，每轴上限 21-bit，3 轴共 63 < 64 bit），每簇按局部最小整数 `PosStart` 与每轴紧致位宽 `PosBits.{x,y,z}` 位打包；磁盘侧通过 `VertexRef` 引用同页/父页共享顶点，非引用顶点做 ZigZag + 低/中/高字节分流提升 Oodle 压缩率。
  - **32 缓存约束条带索引**：强制三角形 3 顶点落在最近 32 顶点滑动窗内，磁盘以 `SMask/LMask/WMask` 位掩码 + 10-bit 前缀和存储；GPU 转码时旋转最小索引为 `BaseIndex`，编码为 `BaseIndex | Delta0(5b) | Delta1(5b)`，解码仅需位提取。
  - **高精度八面体法线与单调 20-bit UV**：`OctahedronEncodePreciseSIMD` 在 2×2 整数邻域内搜索与真法线点积最大的量化对（默认 8+8 bit）；切线基于**解码后的量化法线**构建参考系存 7-bit 极角 + 1-bit 符号；`EncodeUVFloat`（1 符号 + 5 指数 + 14 尾数，`[0,1]` 均匀非规格化）保持无符号整型序与浮点序一致，支持集群内 `Encoded - Min` 变长位打包。
- **两阶段 GPU 转码 + 哈希合并散射修补**：`TranscodePageToGPU` 先以 `WaveInclusivePrefixSum` 解码页内独立数据（Pass 1），再按拓扑顺序跨页解析父页 `VertexRefs` 并重定位量化原点（Pass 2）；`FOrderedScatterUpdater` 用乘法哈希 `(Offset * 2654435761u) >> HashShift` 合并同址写操作后由 `ScatterUpdates` 原子更新页表与 `HierarchyBuffer` 符号位。

### 3.3 零展平 Nanite Assemblies

源码位于 `NaniteAssemblyBuild.cpp`、`NaniteEncodeAssemblies.cpp`、`NaniteAssemblyTransform.ush`：
- 每个唯一部件独立构建子 DAG 至单根簇并只拷贝进 `FClusterDAG` **一次**；根部粗 Mip 尾合并简化/体素化各部件变换后的根簇，精细层完全共享部件子 DAG。
- `FPackedHierarchyNode::Misc2` 携带 16-bit `AssemblyTransformIndex`（上限 65,535 个部件实例）；`NodeCull` 遇到部件切换节点时暂停下探，动态向 `InOutAssemblyTransforms` 申请运行期槽位（静态 1 槽；**蒙皮装配体 3 槽：`[当前蒙皮, 上帧蒙皮, 绑定姿态]`**，用绑定姿态保底单调 LOD 误差计算，彻底避免 CPU 展平实体！）。

---

## 4. Nanite GPU 剔除、精确投影公式、SW 亚像素光栅化与 Tessellation 细分算法

### 4.1 替代持久线程：多级投机自适应扇出 + 32 簇稀疏范围记录

源码位于 `NaniteCullRaster.cpp`、`NaniteHierarchyTraversal.ush`、`NaniteHierarchyTraversalCommon.ush`、`NaniteCullingQueue.ush`：
1. **Simple/Complex 双端队列**：静态刚体走 `Class 1`（编译裁掉全部蒙皮/WPO/位移/装配体分支），复杂动态体走 `Class 0`；双向共用同一 `CandidateNodes` / `CandidateClusters` 缓冲。
2. **自适应扇出（单次派发最多下探 3 层）**：每级 `NodeCull_k`（`FANOUT = 4`，工作组 64 线程）依据当前前沿节点数 $N$ 与目标组预算 $B = 96$ 动态决定下探深度：
   - 深度 1：`16 根/组 × 4 通道`；深度 2：`4 根/组 × 16 通道`；深度 3：`1 根/组 × 64 通道`；
   - 中间层利用单调包围球跳过冗余 LOD 检测直接投机下探，遇未加载页、叶节点或 Assembly 变换边界置 `bStopDescent` 停止。
3. **32 簇稀疏范围记录**：叶节点不再把所有簇逐个写入队列，而是整 Wave 用 **1 条 64-bit 原子指令** 写入 1 条稀疏记录与 3-dword 块头，`ClusterCull` 用 `firstbithigh + countbits` 在 $O(1)$ 映射到具体簇。

### 4.2 精确透视球切线投影与 LOD 截断公式（`GetProjectedEdgeScales`）

给定相机相对球心 $C$、缩放半径 $R$、视向深度 $Z = \text{dot}(V_{\text{fwd}}, C)$、$d^2 = \|C\|^2$、横向距 $X = \sqrt{\max(0, d^2 - Z^2)}$、切线长 $L_T = \sqrt{\max(0, d^2 - R^2)}$，精确球轮廓上下切线余弦为（`NaniteCullingCommon.ush`）：

$$
B_y = \frac{-R X + L_T Z}{d^2}, \qquad T_y = \frac{+R X + L_T Z}{d^2}
$$

取 $\text{MinZ} = \max(Z - R, Z_{\text{Near}})$、$\text{MaxZ} = \max(Z + R, Z_{\text{Near}})$，得最近/最远屏幕投影分母对 $\text{ProjectedEdgeScales} = (\text{MinZ}\cdot T_y,\ \text{MaxZ}\cdot B_y)$（跨视轴时 $B_y \to 1$）。令 $\text{LODScale} = \frac{0.5 \cdot P_{11} \cdot H}{\text{MaxPixelsPerEdge}}$（默认 1 px）：
- **簇截断条件（`SmallEnoughToDraw`）**：$\text{ProjectedEdgeScales}.x > s_{\min} \cdot \epsilon_{\text{cluster}} \cdot \text{LODScale}$ 或为当前流式叶簇；
- **HW vs SW 分流**：$\text{ProjectedEdgeScales}.x < s_{\max} \cdot |\text{EdgeLength}| \cdot \text{LODScaleHW}$（默认 `MinPixelsPerEdgeHW = 32 px`）或需近平面裁剪/带 `ddx` 硬件导数材质走 HW，其余海量微三角全部走 SW Compute 光栅化器！

### 4.3 SW Compute 亚像素微多边形扫描线光栅化算法（`SetupTriangle<256>`）

源码位于 `Engine/Shaders/Private/Nanite/NaniteRasterizer.ush` & `.usf`：
1. **16.8 定点亚像素吸附**（`NANITE_SUBPIXEL_BITS = 8`，256 亚像素/像素）：
   $V_{xy} = \lfloor p_{\text{sub}} \cdot 256 + 0.5 \rfloor$，边向量 $E_{01} = V_0 - V_1$ 等，行列式 $\text{DetXY} = E_{01}.y E_{20}.x - E_{01}.x E_{20}.y \ge 0$ 剔除背面。
2. **像素中心重定位 + 无分支 Top-Left 填充规则**（严格对齐 Vulkan/D3D11 硬件规则，相邻共享边零重绘零裂缝）：
   以 `BaseSubpixel = MinPixel * 256 + 128` 归零后算 3 条半空间边方程常数 $C_0, C_1, C_2$，执行无分支 Top-Left 偏移：
   $$
   C_0 \mathrel{-}= \text{saturate}\!\left(E_{12}.y + \text{saturate}(1.0 - E_{12}.x)\right)
   $$
3. **线性深度平面 + 自适应 Scanline / Rect 循环**：
   $\text{DeviceZ}(x, y) = V_0.z + \frac{256(V_1.z - V_0.z)}{\sum C} C_1 + \frac{256(V_2.z - V_0.z)}{\sum C} C_2$；宽三角形（`MaxPixel.x - MinPixel.x > 4` 或可编程像素）走 `RasterizeTri_Scanline` 逐行解析求解精确有效跨度 $[x_0, x_1]$ 跳过空盒像素，最后经单指令 64-bit `InterlockedMax` 写入 `VisBuffer64`（高 32 位 Reverse-Z 深度 + 低 32 位 `(ClusterIdx+1)<<8 | TriIdx`）。

### 4.4 Nanite Tessellation 细分与位移算法（`TessellationTable.cpp`、`NaniteSplit.usf`）

1. **两张预计算无裂缝细分表**：
   - **常规表（上限 14）**：对所有规范排序边因子 $1 \le Z \le Y \le X \le 14$ 用 64 轮 `FDynamicMesh3` 各向同性重网格化预生成最优三角剖分，并用 `SnapAtEdges` 量化至 15-bit 定点重心（对称吸附向较小重心分量），确保共享边两邻三角生成**比特完全一致**的边界顶点。
   - **立即模式表（上限 8）**：约束至 32 顶点滑动窗并插入最多 2 个退化三角达成 **1:1 顶点-三角节拍**，使 `ClusterRasterize` 内每个 GPU 通道每步仅算 1 个新顶点、其余 2 顶点直接用 `WaveReadLaneAt` 从寄存器读取（零全局内存往返！）。
2. **端点对称无裂缝边因子（`GetTessFactors`）**：每条边 $(i_0, i_1)$ 的细分因子仅依赖两端点视图坐标的无序对：
   $$
   \text{TessFactor}_e = \frac{\|P_{\text{view}}[i_0] - P_{\text{view}}[i_1]\|}{\max(\min(P_{\text{view}}[i_0].z, P_{\text{view}}[i_1].z), Z_{\text{Near}})} \cdot \text{LODScale} \cdot \frac{\text{MaxPixelsPerEdge}}{\text{DicingRate}}
   $$
3. **两阶段细分管线**：因子 $\le 8$ 在 `ClusterRasterize` 内直接 Wave-Cache 切分并光栅化；因子 $> 8$ 压入 `SplitWorkQueue`，经最多 6 级 `PatchSplit` 结合 Nießner & Loop (2021) 法线锥 **`DisplaceBounds`** 膨胀包围盒并做视锥 + HZB 剔除（剔除后的微补丁进入 Post Pass），最终落入 `PatchRasterize`（120 顶点 LDS 缓存）按各向同性 UV 密度导数采样置换图完成无裂缝位移！

---

## 5. `new_rust_engine` 几何管线源码现状与逐项对比（P2 簇页级流式 + GPU 零展平装配体落地态）

`new_rust_engine` 现已落地完全解耦、零启发式的 Bindless + BDA VisBuffer64 几何管线（[dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs)、[dag_paging.rs](../../crates/engine-assets/src/dag_paging.rs)、[geometry_streaming.rs](../../crates/engine-render-core/src/geometry_streaming.rs)、[gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs)、[render-geometry/src/lib.rs](../../crates/render-geometry/src/lib.rs)）：在显式 `MeshFlags`、真持久 `EntityId -> GPUScene slot`、保守屏幕范围 SW 路由与统一 BVH8 主/影遍历的基础上，P2 将几何从“整资产常驻”升级为 `NDAG` v10 簇页级按需流式（自包含 64 KiB 根页 / 128 KiB 流式页 + `FFixupChunk` + GPU 反馈），并以持久化 `AssemblyTransforms` SSBO 实现 GPU 原生零展平 Nanite Assemblies。

| 对比维度 | UE 5.7+（`ue5-main`） | `new_rust_engine`（当前重构落地态） |
| :--- | :--- | :--- |
| **顶点与索引布局** | 传统拆分 SOA **24 B/vert**（12B Pos + 8B 法切 + 4B 半精度 UV）+ 16/32-bit 索引 + `DepthOnlyIB`；Nanite 比特流量化（Pos $\le 21$b/轴、8+8b 八面体法线、5b 增量索引） | 传统网格：**24 B/vert** 紧致 `GpuVertex` + 可选 **8 B/vert** `GpuSkinVertex` + 自动 16/32-bit 索引；DAG 网格：**零整资产顶点/索引显存**，页内自包含 24B 顶点 + 8B 蒙皮流 + 局部三角/体素砖/骨骼影响（尚无簇内比特流量化，`.ndag` v10 磁盘 422 MiB） |
| **GPU 场景与实例同步** | 持久化 `FGPUScene`：4096/Tile SOA + 2 GiB Reserved Resources + **48 B/实例**压缩变换 + 0 B 静态上帧变换 + 脏增量散射上传（静态世界 ~0 B/帧） | 持久化 `GpuOnly` GPUScene：**112 B/实例** `GpuDrawInstance`（`float3x4` + LWC 1024m 区块偏移 + 按需动态 `prev_model` + `assembly_transform_offset/count`）+ 真持久 `EntityId -> slot` + `INST_FLAG_TOMBSTONE` 空闲表 + 128B 补丁 Compute 脏散射；传统网格 `BTreeMap` 确定性分批；阴影/VSM 全 `f64` LWC 精度 |
| **BVH 遍历与剔除** | 废除持久线程 → **Simple/Complex 双端队列 + 单次最多 3 层投机自适应扇出** + 32 簇稀疏范围记录 + **节点级 HZB** + 精确切线球投影 `GetProjectedEdgeScales` | **1–8 层自适应 LOD 分桶 BVH8 遍历 + 节点级双趟 Hi-Z 剔除** + 数学等价的通用 **$O(1)$ 连续根组早停**（消除 `ProxyOnly` 24 组 / 阴影 48 组尾扫 Hack）+ **单一 64 深栈 BVH8 主/影混合（三角+体素砖）遍历**；共享 Rust/Slang `cluster_args::*` / `CARGS_*` 常量与数据驱动 `shadow_cascade_params` |
| **混合 HW/SW 光栅化** | HW Mesh/WorkGraph + **SW Compute 16.8 亚像素无分支 Top-Left 三角形扫描线光栅化** + SW 体素砖 + SW 曲线 | **双 Compute SW 光栅化器 + HW `VK_EXT_mesh_shader` 全打通**：UE `SetupTriangle<256>` 24.8 定点无裂缝 SW 微三角光栅器（[cluster_soft_rast.slang](../../shaders/cluster_soft_rast.slang)）+ UE 5.7 `BRICK_TRACE_WORK_REDISTRIBUTION` 64 深度桶 SW SGGX 体素砖光栅器（[brick_soft_rast.slang](../../shaders/brick_soft_rast.slang)）；通过保守裁剪空间 `projectSphereScreenExtent` 路由（微三角 `<= 28 px`、体素砖 `<= 14 px` 且 8 角点严格在近平面前），彻底杜绝裁剪截断 |
| **虚拟几何流式** | 32 KB Root + 128 KB Streaming 页 + `FFixupChunk` + GPU 请求/LRU/质量缩放 + 两阶段 `TranscodePageToGPU` + 哈希合并散射修补 | **`NDAG` v10 已落地**：自包含 **64 KiB 常驻根页**（512 槽 / 32 MiB）+ **128 KiB 流式页**（2,048 槽 / 256 MiB），按 `(lod_level DESC, Morton3D)` 无环分配；统一 `FFixupChunk` 同时修补组 `resident_page_cluster` 与父簇 `MESHLET_FLAG_STREAMING_LEAF`；GPU 1024 槽开放寻址哈希去重页请求 + 2,048-bit 活跃页位图；`DiskIoService` CRC32 异步读 + `MAX_PENDING_PAGES = 128` 优先级预算 + `AddParentRequests` 父页先行 + `child_resident_count` 子先于父淘汰 + `O(log N)` 惰性 LRU；同帧页体与 4 字节修补原位合并，专用 Transfer 零 WAW。尚无 `TranscodePageToGPU` 压缩转码与质量缩放 |
| **Assemblies / Tessellation / Skinning** | 零展平 GPU `AssemblyTransforms`（静态 1 槽 / 蒙皮 3 槽）；两阶段无裂缝 Tessellation & Displacement；统一持久化 `FSkinningSceneExtension`（48B/32B 骨）+ `HalfEdgeGather` `FGPUSkinCache` | **GPU 原生零展平 Assemblies 已落地**：按唯一装配体资产共享的 80B `GpuAssemblyPart` SSBO（`MAX_ASSEMBLY_PARTS = 16,384`），实例级粗剔除后直接展开共享部件子 DAG，`part_slot` 经队列 `job.w` 贯穿光栅与材质；Modified Gram-Schmidt 正交化父骨变换，**未蒙皮矩阵算 LOD 误差、蒙皮矩阵算剔除/光栅**（等价 UE 绑定姿态槽）；Kovir 6 棵英雄针叶树由 ~300 个展平实体收敛为 6 个（其中 5 个位于可生成地形）。`World.bone_attachments` 保留给武器/道具等通用挂载；尚待持久化 `float3x4` 骨骼池与两阶段细分置换 |
| **世界流式容器与程序化拓扑** | `FastGeo` 去 `UObject` 化；`FMeshDescription` + `FDynamicMesh3`（双精度流形编辑） | **结构优势**：64 KiB SoA 分块 ECS 天然零 `UObject`/GC 负担；但缺少索引边-三角流形编辑 IR |

---

## 6. `new_rust_engine` 几何系统演进路线（现状与下一阶段）

- **已完成（P0 + P1 + 通用化重构）**：持久化 `GpuOnly` GPUScene（真持久 `EntityId -> slot` + `TOMBSTONE` 空闲表 + 实例脏散射）、24B `GpuVertex` + 8B 可选蒙皮流 + 16/32-bit 索引、显式 `MeshFlags`（零启发式）、1–8 层自适应 BVH8 + 节点级双趟 Hi-Z + 通用 $O(1)$ 根组早停 + 单一混合 BVH8 阴影遍历、保守范围路由的 SW 微三角与 SW SGGX 体素砖光栅化器、阴影/VSM `f64` LWC 精度。
- **已完成（P2）— 真实簇页级按需几何流式与 GPU 原生 Nanite Assemblies**（详见 [refactor_progress.md](../refactor_progress.md) P2-1 ~ P2-4）：
  - `NDAG` v10：真实父簇→子组依赖、自包含 64/128 KiB 页、拆分磁盘布局（启动仅读元数据与根页）、形式化单测验证逐页安装/淘汰 100% 无缝。
  - `GeometryStreamingSystem`：256 MiB 流式池 + 32 MiB 根池、GPU 反馈、有界在途页、父先子后安装与子先父后淘汰、零 WAW Transfer 修补；录制路径流式收敛预热。
  - GPU 零展平装配体：112B `GpuDrawInstance` + 80B `GpuAssemblyPart` SSBO + `uint4` BVH 队列 + 双帧正交化父骨 + 逐部件材质分桶。
  - 实测（RTX 5070 · 1080p）：Citadel 101–112 / Skybridge 108–120 / Kovir 58.7–59.7 FPS，三场景 SyncVal 0 错误，稳态 0 淘汰 / 0 未决 I/O。较 v9 全量驻留约低 6–15%（每簇多一次页头读取与更宽 BVH 队列），换取 DAG 网格全量顶点/索引显存清零与按需驻留。
1. **P3 — 簇内比特流压缩、持久化 `float3x4` 蒙皮池与两阶段 Tessellation**：
   - 为 `NDAG` 页引入簇内 21-bit 位置量化与 32 顶点滑动窗增量索引 + Compute 转码（对应 UE `TranscodePageToGPU`），缩减当前 422 MiB 磁盘与页池占用，并抵消本轮的页头读取开销。
   - 引入 UE 式流式质量缩放（页池压力时自动提高误差阈值），使工作集超过页池时优雅降级而非抖动。
   - 升级 `skins_buf` 为持久化 `GpuOnly` 双槽乒乓 `float3x4`（48 B/骨）池，支持 GPU Compute 植被风动 Provider 零 CPU 上传，并按需叠加无裂缝 Nanite Tessellation & Displacement。
