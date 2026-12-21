# `Nanite` — 虚拟化微多边形与异构微几何全链路管线

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 关联模块：[GPUScene / SceneCulling](./gpuscene-sceneculling.md) · [Substrate](./substrate.md) · [Virtual Shadow Maps](./virtual-shadow-maps.md) · [RenderCore RDG](./rendercore-rdg.md) · NRE 对标：[`engine-assets`](../../modules/engine-assets.md) · [`render-geometry`](../../modules/render-geometry.md)

> **源码基线**：`[UE5.10]` `D:\resource\code\UnrealEngine`（提交 `e9e1a53c0`）。本文全部结构体、位布局、数学公式、常量及 CVar 默认值均直接核验自 `NaniteBuilder`、`Engine/Public/Rendering/Nanite*.h`、`Renderer/Private/Nanite/` 与 `Engine/Shaders/{Shared,Private}/Nanite/` 源码。

---

## 1. 模块定位与核心职责

`Nanite` 位于 Unreal Engine 渲染主干 **Layer 4（几何、材质与虚拟阴影层）**，是连接资产离线构建（`NaniteBuilder`）、全局场景数据库（`GPUScene` + `SceneCulling`）与延迟可编程材质（`Substrate`）及虚拟阴影（`VSM`）的核心几何虚拟化引擎。其设计动机是彻底打破传统“静态离散 LOD 网格 + 硬件光栅化三角形面积瓶颈 + CPU DrawCall 爆炸”的三角困局：

1. **离线多分辨率 Cluster DAG 与按页流送**：`NaniteBuilder` 将任意千万级三角网格、骨骼网格或植被网格递归划分为 128 三角形的微簇（Cluster），以 **METIS 图划分 + 尺度归一化 QEM 边折叠**构造水密无裂缝、满足单调父子误差不变量的 Cluster DAG 与 4 叉 BVH 层级，并编码为 32 KB Root Pages 与 128 KB Streaming Pages（附 `FFixupChunk` 依赖修补元数据），实现显存与磁盘工作集的按像素需求流送。
2. **GPU 驱动无裂缝剔除与 64-bit `VisBuffer64` 解耦**：运行时彻底取消 CPU 逐物体 LOD 与 DrawCall 提交，由 GPU 直接对 `SceneCulling` 粗剔除输出的实例列表执行**双程 Reverse-Z Hi-Z 遮挡剔除**与像素级屏幕误差割（默认 1 像素/边），再按 **32 像素投影边长阈值**将微三角形分流至 Software Compute 光栅器、大三角形分流至 Hardware（Mesh Shader / Primitive Shader / VS+PS）光栅器，统一原子写入 64-bit `VisBuffer64`，随后按材质 `ShadingBin` 聚合执行高波前连贯性的延迟材质着色。
3. **UE 5.10 架构级演进与异构微几何统一**：
   - **自适应多级 BFS 节点剔除取代旧版 Persistent Threads**：旧版单一持久化循环（`PersistentCull`）在跨 GPU 厂商调度下存在死锁隐患且 VGPR 占用极高；UE 5.10 全面重构为按 Simple / Complex 节点分类的乒乓间接派发多级 BFS（`GetNodeCullSplit`），在浅层与深层自适应调整单次下钻深度（1–3 层）。
   - **Nanite Assemblies（层次非展平部件实例化）**：在单个资产 DAG 内部直接复用共享子部件 DAG，支持静态刚体与多骨骼蒙皮装配，避免机械/建筑/枝叶展平导致的显存爆炸。
   - **Nanite Voxels / Foliage（4×4×4 体素砖块 + SGGX 微片）**：在粗 LOD 层级原生将针叶与细碎枝叶转化为保覆盖率体素砖块，借助 Embree 16 宽射线包拟合 SGGX 微片分布，运行时以严格有界 10 步 3D DDA 光栅化并随机采样可见微法线。
   - **Nanite Tessellation & Displacement**：废弃硬件 HS/DS，以预计算查找表 `FTessellationTable` 驱动最多 6 级递归 Patch 拆分（`NaniteSplit`）与 Nießner-Loop 法线锥位移包围盒裁剪，在 SW 光栅器内联微多边形切分（Dicing）。
   - **Nanite Skinning**：支持 16 骨节点/簇紧致蒙皮包围盒与双帧 LBS（当帧 + 前帧骨骼矩阵）实时变形，输出零误差逐像素速度矢量；同时引入需求驱动硬件光追 **CLAS（Cluster-Level Acceleration Structure）** 流送安装与回收。

---

## 2. 代码架构与真实文件布局

### 2.1 目录与真实文件树

```text
[UE5.10] Engine/
├── Source/Developer/NaniteBuilder/              # 离线 DAG 构建、简化、体素化与位流编码
│   ├── NaniteBuilder.Build.cs                   # 依赖 METIS, MikkTSpace, Embree, QuadricMeshReduction
│   ├── Public/NaniteBuilder.h
│   └── Private/
│       ├── NaniteBuilder.cpp                    # 主构建入口与 DDC 流水线
│       ├── Cluster.{h,cpp}                      # FCluster、QEM 简化、Voxelize/VoxelsToBricks
│       ├── ClusterDAG.{h,cpp}                   # FClusterDAG、FClusterGroup、防兄弟惩罚分组、单调割
│       ├── GraphPartitioner.{h,cpp}             # METIS 图划分封装
│       ├── BVHCluster.{h,cpp}                   # 4 叉 BVH 层次构造
│       ├── NaniteAssemblyBuild.{h,cpp}          # 非展平装配部件合并与根簇即时归约
│       ├── NaniteDisplace.cpp                   # 离线置换包围盒与位移预处理
│       └── Encode/
│           ├── NaniteEncode.{h,cpp}             # 总编码调度
│           ├── NaniteEncodePageAssignment.{h,cpp}  # Root/Streaming Page 切分与部件连续排布
│           ├── NaniteEncodeFixup.{h,cpp}        # 页间依赖与 FFixupChunk 生成
│           ├── NaniteEncodeGeometryData.{h,cpp} # 位置/八面体法线/UVFloat/ZigZag 量化位流
│           ├── NaniteEncodeHierarchy.{h,cpp}    # FPackedHierarchyNode 打包
│           ├── NaniteEncodeAssemblies.{h,cpp}   # 静态变换表与骨骼附着编码
│           ├── NaniteEncodeSkinning.{h,cpp}     # 16 骨簇/节点蒙皮权重编码
│           └── NaniteEncode{Material,TriStrip,VertReuseBatch,RayTracing}.{h,cpp}
├── Source/Runtime/Engine/
│   ├── Public/Rendering/
│   │   ├── NaniteResources.h                    # FPackedHierarchyNode, FPackedCluster, FResources
│   │   └── NaniteStreamingManager.h             # FStreamingManager (Async IO / Fixup / CLAS)
│   ├── Internal/Nanite/NaniteFixupChunk.h       # FFixupChunk 精确页修补二进制头与表项
│   └── Private/Rendering/
│       ├── NaniteResources.cpp                  # 资源注册、序列化与 r.Nanite.AllowVoxels 等开关
│       └── NaniteStreamingManager.cpp           # GPU 反馈读回、页面装卸、质量缩放与 CLAS 回收
├── Source/Runtime/Renderer/Private/Nanite/      # 运行时 RDG 剔除、光栅、分桶、着色与光追
│   ├── Nanite.{h,cpp}                           # 模块入口与主渲染调度
│   ├── NaniteCullRaster.{h,cpp}                 # AddPass_NodeAndClusterCull / Split / HW & SW Raster
│   ├── NaniteShading.{h,cpp}                    # ShadeBinning / DispatchBasePass / LumenCard Capture
│   ├── NaniteMaterials.{h,cpp}                  # RasterBin / ShadingBin 元数据与管线管理
│   ├── NaniteMaterialsSceneExtension.{h,cpp}    # 场景级图元材质表异步更新与退碎片
│   ├── NaniteComposition.{h,cpp}                # NaniteDepthExport (Depth / Stencil / Velocity)
│   ├── NaniteShared.{h,cpp}                     # 视图打包、LODScale 与核心容量 CVar
│   ├── TessellationTable.{h,cpp}                # FTessellationTable (SIZE=14, PO2=16, 816 模式)
│   ├── NaniteRayTracing.{h,cpp}                 # Nanite 硬件光追切面与 CLAS 管理
│   └── Nanite{Translucency,CurveRaster,Visibility,StreamOut,Feedback,Editor}.{h,cpp,inl}
└── Shaders/
    ├── Shared/NaniteDefinitions.h               # C++/HLSL 共享位宽、上限、Flags 与 Bin 常量
    └── Private/
        ├── SGGX.ush                             # SGGX NDF、Dvis 采样、卷积与球面漫反射近似
        └── Nanite/
            ├── NaniteHierarchyTraversalCommon.ush  # GetNodeCullSplit / GetNodeCullGroupCount
            ├── NaniteHierarchyTraversal.ush     # 多级 BFS 下钻主体与 Assembly 截断
            ├── NaniteCullingCommon.ush          # GetProjectedEdgeScales / IsComplexNodeClass / VSM 掩码
            ├── NaniteInstanceCulling.usf        # SceneCulling Chunk 展开为初始候选节点
            ├── NaniteClusterCulling.usf         # 节点/簇误差割、双程 HZB、32px HW/SW 分流、Assembly 蒙皮
            ├── NaniteHZBCull.ush                # MipLevelForRect(4x4) 与 4x GatherLODRed 测试
            ├── NaniteSplit.usf                  # 6 级递归细分与 Nießner-Loop DisplaceBounds
            ├── NaniteTessellation.ush           # 屏幕自适应边细分因子与查表解码
            ├── NaniteDice.ush                   # SW 微多边形切分（Dicing）
            ├── NaniteRasterBinning.usf          # RasterBin Count / Reserve / Scatter / DepthBlock
            ├── NaniteRasterizer.usf             # SW Compute 光栅化、4x4x4 体素 10 步 DDA、细分微三角光栅
            ├── NaniteWritePixel.ush             # 64-bit VisBuffer64 与 VSM Depth 原子写入
            ├── NaniteDataDecode.ush             # FVisibleCluster 打包/解包与 VisBuffer64 解码
            ├── NaniteShadeBinning.usf           # VisBuffer64 VRS 感知 Full-Tile / Loose 归桶
            ├── NaniteAssemblyTransform.ush      # 骨骼线性混合 + 改进 Gram-Schmidt 去剪切
            ├── NaniteVertexDeformation.ush      # 双帧 LBS 蒙皮变形（当前帧 + 前帧位置/法线/切线）
            ├── NaniteVertexFactory.ush          # 延迟材质属性解码与体素 SGGX 可见微法线采样
            └── Voxel/{Voxel.ush,Brick.ush,RasterizeBricks.usf,ScatterBricks.usf,TileBricks.usf}
```

### 2.2 核心源码模块职责速查

| 源码文件 | 关键类 / 函数 | 核心工程职责 |
| :--- | :--- | :--- |
| `[UE5.10]` `ClusterDAG.cpp` | `FClusterDAG::ReduceMesh`、`ReduceGroup`、`GroupVoxelClusters` | 驱动 METIS 叶簇/组划分（防兄弟惩罚）、QEM/体素归约与单调父子包围球/误差赋值 |
| `[UE5.10]` `Cluster.cpp` | `FCluster::SimplifyTriangles`、`Voxelize`、`VoxelsToBricks` | 无损指数尺度归一化 QEM 简化；26-连通保守体素化 + Embree `FRay16` 覆盖率/SGGX 拟合 + 4×4×4 砖块打包 |
| `[UE5.10]` `NaniteEncodeFixup.cpp` | `CalculatePageDependenciesAndFixups`、`PerformPageInternalFixup` | 生成跨页依赖图、`FFixupChunk` 二进制表与页内 `STREAMING_LEAF` / `ROOT_LEAF` 初始标志 |
| `[UE5.10]` `NaniteStreamingManager.cpp` | `FStreamingManager::BeginAsyncUpdate` / `EndAsyncUpdate` | 异步 Worker 解析 GPU 流送请求、IoStore/DDC 读页、GPU 转码上传、原子修补层级与 CLAS 按需回收 |
| `[UE5.10]` `NaniteCullRaster.cpp` | `FRenderer::AddPass_NodeAndClusterCull`、`Rasterize` | 编排 Simple/Complex 自适应多级 BFS 剔除、双程 HZB、`NaniteSplit`、RasterBinning 与 HW/SW 异步光栅 |
| `[UE5.10]` `NaniteShading.cpp` | `Nanite::ShadeBinning`、`DispatchBasePass` | 将 `VisBuffer64` 归桶并派发 Compute 材质着色器直写 Substrate `MaterialTextureArray` |

### 2.3 核心结构体、内存与精确位布局

1. **`VisBuffer64`（`R64_UINT`，单像素 64 bit）**（核验自 `[UE5.10]` `NaniteWritePixel.ush`、`NaniteDataDecode.ush`）：通过单条 `ImageInterlockedMaxUInt64` 利用 Reverse-Z IEEE-754 正浮点保序性完成无锁最近表面胜出。

| 位区间 | 位宽 | 字段名 | 编码与解码规则 |
| :--- | :---: | :--- | :--- |
| `[63:32]` | 32 bit | `DepthInt` | `asuint(saturate(Depth))`；Reverse-Z（近 `1.0`、远 `0.0`），无符号整数最大即最近 |
| `[31:8]` | 24 bit | `VisibleClusterIndex + 1` | 1-based 可见簇索引（`0` 为背景哨兵；解码 `(Val >> 8) - 1`） |
| `[7:0]` | 8 bit | `TriIndex` | 三角形索引 `0..127`、体素砖块内图元或曲线段索引（细分 Patch 队列内采用 7-bit `(VisibleClusterIndex << 7) \| TriIndex`） |

2. **全局页池、集群与层级节点布局**（核验自 `[UE5.10]` `NaniteDefinitions.h`、`NaniteResources.h`、`NaniteFixupChunk.h`）：

| 结构体 / 常量 | 总大小 / 上限 | 精确字段与位域打包 |
| :--- | :--- | :--- |
| **Root / Streaming Page** | Root `32 KB` (`2^15`) / Streaming `128 KB` (`2^17`) | 单页最大簇数：Root `64` / Streaming `256`（`NANITE_CLUSTER_MIN_EXPECTED_GPU_SIZE_BITS = 9`）；全局页池上限 `131072` 页（`17 bit`） |
| **`FPackedHierarchyNode`** | `60 dword = 240 B` | 4 叉扇出（`NANITE_MAX_BVH_NODE_FANOUT = 4`）：`LODBounds[4]` (`float4`) + `Misc0[4]` (`BoxCenter` + `MinLODError_MaxParentLODError` 双 FP16，高位符号位标非叶) + `Misc1[4]` (`BoxExtent` + `ChildStartReference`) + `Misc2[4]` (`ResourcePageRangeKey` + `GroupPartSize_AssemblyPartIndex` + `NumBones(5b)\|BoneIndicesOffset(27b)`) |
| **`FPackedCluster`** | `32 dword = 128 B` (`8 × float4` + `VertReuseBatchInfo[4]`) | `NumVerts(14b)\|PositionOffset(18b)`、`NumTris(8b)\|IndexOffset(24b)`、`ColorMin`、`ColorBits(4.4.4.4)\|GroupIndex(16b)`、`PosStart(int3)`、`BitsPerIndex(3b)\|PosPrecision(6b)\|PosBits(5.5.5)\|NormalPrec(4b)\|TangentPrec(4b)`、`LODBounds`、`BoxCenter/Extent`、`LODErrorAndEdgeLength`、`Flags(4b)\|NumClusterBoneInfluences(5b)`（bit 9 为 `RAYTRACING_LEAF`）、`AttributeOffset(22b)\|BitsPerAttribute(10b)`、`DecodeInfoOffset(22b)\|bTangents(1b)\|bSkinning(1b)\|NumUVs(3b)\|ColorMode(1b)`、`UVBitOffsets(8.8.8.8)`、`PackedMaterialInfo`、`ExtendedDataOffset_Num`、`BrickDataOffset_Num`、`Curve` 复用字段、`ParentLODError\|ParentRadius` |
| **`FPageRangeKey`** | `32 bit` | `[4:0]` 页/区间数（上限 31）；`[29:5]` `StartIndex`（25 bit）；`[30]` `FLAG_HAS_STREAMING_PAGES`；`[31]` `FLAG_MULTI_RANGE` |
| **`FFixupChunk`** | 变长二进制块（`Header = 24 B`） | `Magic = 0x464E` (`"NF"`), `NumGroupFixups`, `NumPartFixups`, `NumClusters`, `NumReconsiderPages`, `NumParentFixups`, `NumHierarchyLocations`, `NumClusterIndices`；紧接 6 段紧凑数组：`FGroupFixup`、`FPartFixup`（含 `LeafCounter`）、`FParentFixup`、`FHierarchyLocation`（`NodeIndex(16b)\|ChildIndex(2b)`）、`ReconsiderPages(uint16)`、`ClusterIndices(uint8)` |
| **`FVisibleCluster`** | `2 / 3 / 4 dword` (`8 / 12 / 16 B`) | 基础 2 dword：`Flags(5b)` + `ViewId(12b)` + `InstanceId(24b)` + `PackedClusterRef(23b)`；扩展 3 dword 追加 `AssemblyTransformIndex(24b)` + `DepthBucket(8b)`；VSM 4 dword 追加 `vPage.x(13b)\|vPage.y(13b)\|Delta.x(3b)\|Delta.y(3b)`。输出至 `OutVisibleClustersSWHW` 双向队列（SW 从 `0` 向上、HW 从 `MaxVisibleClusters - 1` 向下相向生长） |
| **顶点压缩量化上限** | 逐簇自适应位宽 | Position 最高 `21 bit/轴`（3 轴合计 $63 < 64$ bit，以 $2^{\text{PosPrecision}}$ 网格量化）；八面体法线最高 `15 bit/轴`；切线最高 `12 bit + 1 bit 符号`；自定义保序 `UVFloat`（`1` 符号 + `5` 指数 + `14` 尾数 = `20 bit`，`[0,1]` 区间采用非规格化均匀精度）；颜色 `0..8 bit/通道`（常量或变长模式） |

---

## 3. 核心算法原理与数学公式

### 3.1 Cluster DAG 图划分、尺度归一化 QEM 与单调父子割

1. **叶簇与组划分（METIS + 防兄弟惩罚）**（`ClusterDAG.cpp`）：
   - 叶层将三角形构造为无向加权图，递归二分至每个叶簇包含 $[124, 128]$ 个三角形（`NANITE_MAX_CLUSTER_TRIANGLES = 128`，顶点数上限 `256`）。共享拓扑边权 $w_{\text{edge}} = 4 \times 65 = 260$，空间近邻边权 $w_{\text{spatial}} = 1$，最小化簇周长以减少被锁定边界顶点。
   - 归约层将当前层簇聚合成 $[8, 32]$ 个簇组成的 `FClusterGroup`，两簇间图边权对同源兄弟簇刻意施压（`12` vs `16`）：

$$w(c_i, c_j) = N_{\text{shared\_edges}}(c_i, c_j) \cdot \begin{cases} 12, & c_i.\text{GeneratingGroupIndex} = c_j.\text{GeneratingGroupIndex} \\ 16, & c_i.\text{GeneratingGroupIndex} \ne c_j.\text{GeneratingGroupIndex} \end{cases} + 4$$

   该惩罚迫使本层分组边界错开上层组边界，使上层被锁死的外边界边在本层变为内部边得以折叠，彻底消除跨层死锁裂缝（Locked-Boundary Ridge）。

2. **尺度归一化 QEM 简化与属性权重**（`Cluster.cpp`）：
   合并子簇简化前，对位置做仅修改 IEEE-754 指数位的无损尺度归一化以保持二次误差矩阵条件数：

$$s_{\text{pos}} \approx \frac{0.25}{\sqrt{A_{\text{surface}} / N_{\text{tri}}}}, \qquad w_{\text{UV},i} = \frac{1}{128.0 \cdot \max\!\left(\sqrt{A_{\text{UV},i} / N_{\text{tri}}},\; \text{THRESH\_UVS\_ARE\_SAME}\right)}$$

   其余属性二次误差权重：`Normal = 1.0`，`TangentX = 0.0625`，`TangentYSign = 0.5`，`Color = 0.0625`，`BoneInfluences = 0.0`（禁止线性插值骨骼权重，强制从最近源顶点整体拷贝）；组外边界顶点通过 `LockPosition` + `EdgeWeight = 2.0` 锁死，UV 镜像缝通过 `(SignedArea >= 0) << (UVIndex + 24)` 注入属性不连续位。还原至局部空间误差：

$$\text{SimplifyError} = \frac{\sqrt{\text{MaxErrorSqr}}}{s_{\text{pos}}}$$

3. **单调父子割不变量与屏幕空间误差投影**（`ClusterDAG.cpp`、`NaniteCullingCommon.ush`、`NaniteClusterCulling.usf`）：
   离线构建强制组内全部父簇共享同一包围球与单调不减误差（根节点置 `1e10f`）：

$$\mathcal{B}_{\text{group}} = \text{BoundingSphere}\!\left(\bigcup_{c \in \text{Children}} c.\text{LODBounds}\right), \qquad E_{\text{parent}} = \max\!\left(\max_{c \in \text{Children}} c.\text{LODError},\; \text{SimplifyError}\right)$$

   运行时定义视口投影因子（`r.Nanite.MaxPixelsPerEdge` 默认 `1.0f`）：

$$\text{ViewToPixels} = \frac{1}{2} M_{\text{ViewToClip}}[1][1] \cdot H_{\text{view}}, \qquad \text{LODScale} = \frac{\text{ViewToPixels}}{\text{r.Nanite.MaxPixelsPerEdge}}$$

   对已变换至 `TranslatedWorld`、半径乘最大非均匀缩放 `NonUniformScale.w` 的包围球 $(\mathbf{C}, R)$，设 $d^2 = \|\mathbf{C}\|^2$、$Z = \mathbf{V}_{\text{fwd}} \cdot \mathbf{C}$、$X = \sqrt{\max(0, d^2 - Z^2)}$、$d_T = \sqrt{\max(0, d^2 - R^2)}$，`GetProjectedEdgeScales` 求视锥切线余弦上下界：

$$B_y = \frac{R X + d_T Z}{d^2}, \qquad T_y = \frac{-R X + d_T Z}{d^2}$$

   经近平面 $z_{\text{near}}$ 交圆与跨光轴（$R^2 - X^2 \ge \max(z_{\text{near}} - Z, 0)^2 \Rightarrow \cos_{\max} = 1$）修正后，得单调投影误差区间（当 $Z + R > z_{\text{near}}$，否则为 $(0, 0)$）：

$$\text{ProjectedEdgeScales} = \Big(\max(Z - R, z_{\text{near}}) \cdot \cos_{\min},\; \max(Z + R, z_{\text{near}}) \cdot \cos_{\max}\Big)$$

   记保守最小缩放 $S_u = \text{MeshMinDeformScale} \cdot \min(s_x, s_y, s_z)$，则 BVH 下钻与簇绘制割面判定完全局部化且全局水密唯一：

$$\text{VisitChild} \iff \text{ProjectedEdgeScales}.x \le \text{LODScale} \cdot S_u \cdot \text{Slice.MaxParentLODError}$$

$$\text{DrawCluster} \iff \text{ProjectedEdgeScales}.x > \text{LODScale} \cdot S_u \cdot \text{Cluster.LODError} \;\lor\; (\text{Cluster.Flags} \ \& \ \text{STREAMING\_LEAF})$$

### 3.2 自适应多级 BFS 节点剔除与双程 Hi-Z / 32px HW-SW 分流

1. **自适应多级 BFS 拆分（`GetNodeCullSplit`）**（`NaniteHierarchyTraversalCommon.ush`）：
   固定每工作组 `NANITE_NODE_CULLING_GROUP_SIZE = 64` 线程，4 叉 BVH 单次 Dispatch 最多连续下钻 `NANITE_NODE_MAX_LEVELS_PER_DISPATCH = 3` 层（下钻 3 层每根占 $4^3 = 64$ 线程，下钻 2 层每组处理 4 根，下钻 1 层每组处理 16 根）。给定当前前沿节点数 $N$ 与工作组预算 $B = \lfloor \text{r.Nanite.Culling.AdaptiveFanoutThreadBudget} / 64 \rfloor$（默认 $6144 / 64 = 96$ 组）：

$$G = \text{clamp}\!\left(B,\; \left\lceil \frac{N}{16} \right\rceil,\; N\right), \qquad B_{\text{eff}} = \min(B, N)$$

$$\begin{cases} \text{BaseDepth} = 2,\quad U = \left\lfloor \dfrac{4 B_{\text{eff}} - N}{3} \right\rfloor, & N \le 4 B_{\text{eff}} \\[10pt] \text{BaseDepth} = 1,\quad U = \left\lfloor \dfrac{16 B_{\text{eff}} - \min(N, 16 B_{\text{eff}})}{12} \right\rfloor, & N > 4 B_{\text{eff}} \end{cases}$$

   其中前 $U$ 个工作组（`GroupID < UpgradedGroups`）下钻 $\text{BaseDepth} + 1$ 层，其余工作组下钻 $\text{BaseDepth}$ 层，在浅层节点少时拉满波前占用率、深层节点多时压缩间接派发次数。节点按 `IsComplexNodeClass` 分为 **Simple**（静态无变形，极低 VGPR）与 **Complex**（含动态数据 / WPO / 位移 / 骨骼 / Spline / FirstPerson / Assembly 变换）两套独立编译队列。

2. **双程 Reverse-Z Hi-Z 遮挡剔除**（`NaniteHZBCull.ush`）：
   HZB Mip 0 起始于半分辨率（`Rect.HZBTexels = Rect.Pixels >> 1`）。给定像素矩形 `RectPixels`（宽高 $\Delta x, \Delta y$），$4 \times 4$ 窗口 Mip 层级为：

$$m_0 = \max\!\big(\max(\text{firstbithigh}(\Delta x),\, \text{firstbithigh}(\Delta y)) - 1,\; 0\big)$$

$$m = m_0 + \mathbf{1}\!\Big[\exists k \in \{x,y\}:\; (r_{\max,k} \gg m_0) - (r_{\min,k} \gg m_0) > 3\Big]$$

   `IsVisibleHZB` 执行 4 次 $2 \times 2$ `GatherLODRed` 求区域最小 Reverse-Z 深度 $z_{\min}$，判定可见当且仅当包围盒最近深度 $z_{\text{rect}} \ge z_{\min}$。Main Pass 用前帧变换与前帧 HZB 测试并将被遮挡节点/簇经 `WaveActiveBallot` 写入 Pass-1 队列；Main 光栅化后重建当帧 HZB，Post Pass 仅对 Pass-1 队列复查当帧 HZB 并补全光栅化，达成零延迟、无闪烁遮挡剔除。

3. **32 像素 HW/SW 光栅器分流**（`NaniteClusterCulling.usf`）：

$$\text{LODScaleHW} = \frac{\text{ViewToPixels}}{\text{r.Nanite.MinPixelsPerEdgeHW}} \qquad (\text{默认 } 32.0)$$

$$\text{bUseHWRaster} = \Big(\text{ProjectedEdgeScale} < (s_{\max} \cdot \text{NodeMaxDeformScale}) \cdot |\text{Cluster.EdgeLength}| \cdot \text{LODScaleHW}\Big) \;\lor\; \text{bNeedsClipping} \;\lor\; \text{ForceHW}$$

   平均边长 $> 32\text{ px}$ 或跨裁剪平面的大三角形进入硬件光栅（避开 SW 扫线遍历长三角形开销）；微三角形（$\le 32\text{ px}$）进入 SW Compute 光栅（规避硬件 $2 \times 2$ Quad Helper Lane 极高浪费）。

### 3.3 异构微几何数学模型：Assemblies、Voxels/SGGX 与细分置换

1. **Nanite Assemblies 改进 Gram-Schmidt 蒙皮去剪切**（`NaniteAssemblyTransform.ush`）：
   NodeCull 遇到有效 `AssemblyTransformIndex` 时立即截断本轮下钻；ClusterCull 加载部件矩阵 $\mathbf{M}_{\text{part}}$，对蒙皮装配执行线性混合 $\mathbf{M}_{\text{skin}} = \sum_k w_k \mathbf{B}_k$ 并与 $\mathbf{M}_{\text{part}}$ 相乘，随后对基底三轴执行保留各轴尺度的改进 Gram-Schmidt 正交化消除剪切：

$$\mathbf{x}' = \mathbf{x}, \qquad \mathbf{y}' = \mathbf{y} - \frac{\mathbf{y}\cdot \mathbf{x}'}{\mathbf{x}'\cdot \mathbf{x}'}\mathbf{x}', \qquad \mathbf{z}' = \mathbf{z} - \frac{\mathbf{z}\cdot \mathbf{x}'}{\mathbf{x}'\cdot \mathbf{x}'}\mathbf{x}' - \frac{\mathbf{z}\cdot \mathbf{y}'}{\mathbf{y}'\cdot \mathbf{y}'}\mathbf{y}'$$

   经波前原子分配写入运行时 `InOutAssemblyTransforms`（静态部件 1 个 `float3x4`，蒙皮部件 3 个 `float3x4`：`[Current, Prev, UnskinnedForLOD]`）。

2. **Nanite Voxels 保覆盖率抽稀、10 步 3D DDA 与 SGGX 可见微法线**（`Cluster.cpp`、`NaniteRasterizer.usf`、`SGGX.ush`）：
   - 离线以初始体素尺寸 $v_0 = \max\!\big(0.75\sqrt{A_{\text{group}} / N_{\text{target}}},\; \text{Group.ParentLODError}\big)$（$N_{\text{target}} = \max(1, \lfloor 3 N_{\text{verts}} / 4 \rfloor)$）执行 26-连通保守体素化，并用 Embree 16 宽射线包 `FRay16` 测得覆盖率 $C = N_{\text{hit}} / N_{\text{ray}}$ 与轴对称 SGGX 分布。通过最小堆按方向投影面积将低覆盖率源体素合并至 26 邻域，维持总覆盖率守恒：

$$C_{\text{new}} = C_{\text{src}} + C_{\text{dst}} - C_{\text{src}} C_{\text{dst}}, \qquad a_{\text{enc}} = \begin{cases} 1 - 0.5\dfrac{\alpha_y}{\alpha_x}, & \alpha_x > \alpha_y \\[6pt] 0.5\dfrac{\alpha_x}{\alpha_y}, & \alpha_x \le \alpha_y \end{cases}$$

   - 运行时在 $4 \times 4 \times 4$ 砖块内，任意射线最多跨越 $3 + 3 + 3 + 1 = 10$ 步穿出，以单条 64-bit 移位测试占据位 `UnpackUlongType(ReverseVoxelMask64 << DDA.VoxelIndex).y < 0`，命中后取体素段中点深度 $t = 0.5(t_0 + t_{\text{next}})$ 原子写入 `VisBuffer64`。
   - 着色阶段由顶点 `Color.A` 还原三轴半轴 $\mathbf{a} = (a_x, a_y, a_z)$，令 $a_3 = a_x a_y a_z$，将切空间视线 $\mathbf{v}$ 压入单位球执行余弦半球采样并逆映射回椭球，满足 SGGX 可见法线分布：

$$\mathbf{v}_s = \frac{\mathbf{a}\odot\mathbf{v}}{\|\mathbf{a}\odot\mathbf{v}\|}, \qquad \mathbf{m}_s \sim \text{CosineHemisphere}(\mathbf{E}, \mathbf{v}_s), \qquad \mathbf{m} = \frac{\mathbf{a}\odot\mathbf{m}_s}{\|\mathbf{a}\odot\mathbf{m}_s\|}$$

$$D_{\text{SGGX}}(\mathbf{a}, \mathbf{m}) = \frac{1}{\pi a_3 \left(\frac{m_x^2}{a_x^2} + \frac{m_y^2}{a_y^2} + \frac{m_z^2}{a_z^2}\right)^2}, \qquad p(\mathbf{m}\mid\mathbf{v}) = \frac{\max(0, \mathbf{v}\cdot\mathbf{m})\, D_{\text{SGGX}}(\mathbf{a}, \mathbf{m})}{\|\mathbf{a}\odot\mathbf{v}\|}$$

3. **Nanite 细分因子与 Nießner-Loop 法线锥位移包围盒**（`NaniteTessellation.ush`、`NaniteSplit.usf`）：
   屏幕自适应边细分段数（`InvDiceRate = MaxPixelsPerEdge / DicingRate`，默认 $1.0 / 2.0 = 0.5$）：

$$T_i = \frac{\|\mathbf{P}_{i_0} - \mathbf{P}_{i_1}\|}{\max\!\big(\min(z_{i_0}, z_{i_1}),\; z_{\text{near}}\big)} \cdot \text{LODScale} \cdot \text{InvDiceRate} \cdot \text{DistantScale}$$

   当 $\max(T_x, T_y, T_z) > 14$ 时进入 `NaniteSplit.usf` 最多 6 级递归拆分。对归一化位移方向锥（中心轴 $\mathbf{c}$、半顶角余弦 $\gamma$）与位移区间 $[d_{\min}, d_{\max}]$，`DisplaceBounds` 给出精确三轴投影极值（避免保守膨胀破坏剔除率）：

$$\mathbf{A} = \gamma \,|\mathbf{c}|, \qquad \mathbf{B} = \sqrt{\max(0, 1 - \gamma^2)\cdot \max(0, \mathbf{1} - \mathbf{c}\odot\mathbf{c})}$$

$$\text{Cap}_{\min} = \mathbf{A} - \mathbf{B}, \qquad \text{Cap}_{\max,k} = \begin{cases} 1.0, & |c_k| \ge \gamma \\ A_k + B_k, & |c_k| < \gamma \end{cases}$$

   可见 `FSplitPatch`（`uint4`，编码 15-bit 重心坐标 `BarycentricMax = 32768`）进入 SW 光栅器查预计算 `FTessellationTable`（共 $\binom{14+2}{3} = 816$ 种标准模式）完成微多边形切分与置换贴图求值。

---

## 4. 运行逻辑与执行流

### 4.1 单帧 GPU 剔除、异构光栅化与延迟分桶着色执行流

1. **流送页修补与资源就绪**：帧首 `FStreamingManager::BeginAsyncUpdate` / `EndAsyncUpdate` 读回上帧 GPU `StreamingRequestsBuffer`，按优先级在后台 Worker 线程从 IoStore / DDC 异步加载缺失 Streaming Page，在 GPU 端经 `NaniteTranscode.usf` 转码写入全局 `ClusterPageData` 并按 `FFixupChunk` 原子更新 `HierarchyBuffer` 驻留状态与父簇 `STREAMING_LEAF` 位。
2. **粗剔除接入与实例展开**：消费 `SceneCullingRenderer` 产出的 64 实例 Chunk + 32-bit `ActiveViewMask` 工作项，`NaniteInstanceCulling.usf` 按实例静态/动态特征分类写入 Simple / Complex 初始 `CandidateNodes`。
3. **Main Pass（前帧 HZB）**：
   - 乒乓派发自适应多级 BFS `NodeCull_0 .. NodeCull_k`（分别运行 Simple 与 Complex 着色器变体）；
   - `ClusterCull` 执行屏幕误差割判定、前帧 HZB 测试、Assembly 蒙皮正交化及 32 px HW/SW 分流，并将被前帧遮挡节点/簇压入 Pass-1 队列；
   - 含置换材质的三角形经 `NaniteSplit` 递归拆分并产出 `RWVisiblePatches`；
   - `NaniteRasterBinning`（Count → Reserve → Scatter → DepthBlock → Finalize）将可见簇/Patch 按固定功能 Bin（`Opaque` / `TwoSided` / `Spline` / `Skinned` / `Voxel` / `Curve`）与可编程材质 Bin（WPO / Masked / PDO / Displacement）分组与深度分桶排序，随后并行驱动 HW 光栅与 SW Compute 光栅（可运行于 AsyncCompute 队列）原子写入 `VisBuffer64`。
4. **当帧 HZB 构建与 Post Pass（当帧 HZB）**：基于 Main Pass 产出的 `VisBuffer64` 深度重建当帧 Hi-Z；Post Pass 仅复查 Pass-1 被前帧遮挡的候选节点、簇与 Patch，补全漏出几何体的光栅化。
5. **深度导出与延迟分桶着色**：`NaniteDepthExport` 从 `VisBuffer64` 解码输出 `SceneDepth`、`Stencil` 与双帧精确 `Velocity`（供非 Nanite BasePass、VSM 页标记与 TSR 消费）；`NaniteShadeBinning` 读取 `VisBuffer64` 与 `ShadingMask`，区分 Full-Tile 与 Loose 像素/Quad（支持 VRS），按材质 `ShadingBin` 派发高连贯性 Compute Shader，解码属性、采样体素 SGGX 微法线并直接导出至 `Substrate` `MaterialTextureArray`。

```mermaid
flowchart TD
  STREAM["FStreamingManager (Async IO + Transcode + FFixupChunk 原子修补)"] --> HIER["HierarchyBuffer + ClusterPageData"]
  SC["SceneCulling (8x8x8 哈希块 + 64 实例 Chunk)"] --> IC["NaniteInstanceCulling (分流 Simple / Complex 节点)"]
  HIER --> BFS1["Main Pass: 自适应多级 BFS NodeCull (GetNodeCullSplit 1-3 层)"]
  IC --> BFS1
  BFS1 --> CC1["Main Pass: ClusterCull (误差割 + 前帧 HZB + Assembly 变换池 + 32px HW/SW)"]
  CC1 --> SPLIT1["NaniteSplit Main (6 级递归 + Niessner-Loop 包围盒)"]
  CC1 --> RBIN1["NaniteRasterBinning (固定/可编程 Bin + DepthBucket 排序)"]
  SPLIT1 --> RBIN1
  RBIN1 --> RAST1["Main 光栅化: HW MeshShader + SW Compute (微三角 / 4x4x4 体素 10 步 DDA / Dicing) -> VisBuffer64"]
  RAST1 --> HZB["BuildHZB (基于当帧 VisBuffer64 构建 Hi-Z)"]
  CC1 -. "前帧遮挡 CandidateNodes/Clusters/Patches" .-> BFS2["Post Pass: NodeCull + ClusterCull + Split (当帧 HZB)"]
  HZB --> BFS2
  BFS2 --> RAST2["Post Pass 光栅化补全 VisBuffer64"]
  RAST2 --> EXP["NaniteDepthExport (SceneDepth / Stencil / Velocity)"]
  RAST2 --> SBIN["NaniteShadeBinning (Full-Tile / Loose + VRS) -> Compute 材质直写 Substrate"]
  CC1 -. "缺页请求缓冲" .-> STREAM
```

### 4.2 页面流送与 `FFixupChunk` 状态机

```mermaid
stateDiagram-v2
  [*] --> RootResident : 资产加载完成 (Root Pages 常驻, ROOT_LEAF 生效)
  RootResident --> StreamingRequested : GPU 剔除发现未加载子页并写入 StreamingRequestsBuffer
  StreamingRequested --> AsyncIORead : CPU BeginAsyncUpdate 排序请求并派发 IoStore / DDC 异步读
  AsyncIORead --> GPUTranscode : 数据就绪 -> NaniteTranscode.usf 解压至 ClusterPageData 槽位
  GPUTranscode --> FixupApplied : 遍历 FFixupChunk (FGroupFixup / FPartFixup / FParentFixup) 清除父簇 STREAMING_LEAF
  FixupApplied --> ResidentActive : GPU 下帧直接下钻至细层级簇 (可选按需构建光追 CLAS)
  ResidentActive --> Evicting : 物理页池超载触发 LRU 驱逐 (先卸子页再卸父页)
  Evicting --> RootResident : 反向应用 FFixupChunk 恢复父簇 STREAMING_LEAF 并释放页槽
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖关系

| 模块 | 依赖类别 | 真实依赖模块（核验自 `.Build.cs`） |
| :--- | :--- | :--- |
| **`NaniteBuilder`**（离线 Developer 模块） | `PrivateDependencyModuleNames` | `Core`, `CoreUObject`, `Engine`, `GeometryCore`, `ImageCore`, `RenderCore`, `NaniteUtilities`, `QuadricMeshReduction` |
| **`NaniteBuilder`** | 第三方静态库 | `metis`（图划分）, `MikkTSpace`（切线空间）, `Embree`（体素 16 宽射线拟合） |
| **`NaniteUtilities`**（共享工具模块） | `Public` / `Private` | Public：`Core`, `Engine`；Private：`ImageCore`, `DesktopWidgets`, `GeometryCore` |
| **`Renderer`**（运行时 Nanite 宿主） | `Public` / `Private` | Public：`Core`, `Engine`；Private：`TargetPlatform`, `GeometryCore`, `NaniteUtilities`, `CoreUObject`, `ApplicationCore`, `RenderCore`, `ImageWriteQueue`, `RHI`, `MaterialShaderQualitySettings`, `StateStream`, `TraceLog` |

### 5.2 上下游数据契约与跨线程/队列边界

- **Game Thread / Worker Thread → Render Thread**：
  - 静态与骨骼网格通过 `FSceneProxy`（或 `FastGeoStreaming` / `StateStream` 无 UObject 通道）将 `Nanite::FResources*` 注册至 `FStreamingManager::Add` 与 `FGPUScene`；动画/UAF 线程产出的骨骼矩阵经 `SkinningSceneData` 在同帧 `GPUScene` 散射上传阶段同步就绪。
  - `FStreamingManager::BeginAsyncUpdate`（默认 `r.Nanite.Streaming.Async = 1`）将繁重的流送请求聚合、LRU 驱逐与依赖排序下放至后台 Worker 线程，在 `EndAsyncUpdate` 汇合并录制 GPU 转码与修补命令。
- **GPU Graphics ↔ AsyncCompute 队列边界**：
  - `r.Nanite.AsyncRasterization = 1` 允许 SW Compute 光栅化在 RDG `AsyncCompute` 队列与硬件光栅（Mesh Shader / VS+PS）并行执行，RDG 自动在 `VisBuffer64` 汇聚点与 `BuildHZB` 处插入跨队列围栏（Fork/Join Fence）。
  - 下游 `Substrate`（通过 `NaniteShadeBinning` 直写 `MaterialTextureArray`）、`VSM`（通过 `VIRTUAL_TEXTURE_TARGET = 1` 复用 Nanite 剔除与窗口化光栅直写 `PhysicalPagePool`）及 `Lumen`（Mesh Card Capture 与需求驱动 CLAS 硬件光追）均以 RDG 显式依赖消费 Nanite 产物。
- **NRE 引擎对标参考**：对应本引擎离线网格构建与集群资产管线 [`engine-assets`](../../modules/engine-assets.md) 及 GPU 驱动集群剔除/微多边形渲染模块 [`render-geometry`](../../modules/render-geometry.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 速查（默认值核验自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程语义 |
| :--- | :---: | :--- | :--- |
| `r.Nanite.MaxPixelsPerEdge` | `1.0` | `NaniteCullRaster.cpp:137` | 屏幕误差割目标三角形边长（像素），直接决定 `LODScale` |
| `r.Nanite.MinPixelsPerEdgeHW` | `32.0` | `NaniteCullRaster.cpp:144` | HW 与 SW 光栅分流阈值（投影平均边长 $> 32\text{ px}$ 走硬件光栅） |
| `r.Nanite.Culling.AdaptiveFanoutThreadBudget` | `6144` | `NaniteShared.cpp:48` | 自适应多级 BFS 目标线程预算（$6144 / 64 = 96$ 组；`0` 退化为固定 1 层扇出） |
| `r.Nanite.MaxNodes` / `MaxCandidateClusters` / `MaxVisibleClusters` | `2M` / `16M` / `4M` | `NaniteShared.cpp:39-70` | GPU 节点、候选簇与双向可见簇缓冲容量上限 |
| `r.Nanite.MaxVisibleAssemblyParts` | `262144` | `NaniteShared.cpp:88` | 运行时 `InOutAssemblyTransforms` 最大可见装配部件槽位数 |
| `r.Nanite.Tessellation` / `r.Nanite.DicingRate` | `1` / `2.0` | `NaniteCullRaster.cpp:97, 151` | 启用运行时细分置换与目标微多边形切分尺寸（像素） |
| `r.Nanite.ComputeRasterization` / `AsyncRasterization` | `1` / `1` | `NaniteCullRaster.cpp:55, 83` | 开启 SW Compute 光栅及异步计算队列重叠 |
| `r.Nanite.ProgrammableRaster` / `DepthBucketing` | `1` / `1` | `NaniteCullRaster.cpp:90, 179` | 开启 WPO/Masked/Displacement 可编程光栅 Bin 与深度分桶排序 |
| `r.Nanite.MeshShaderRasterization` | `1` | `NaniteShared.cpp:112` | 硬件光栅优先启用 Mesh Shader Tier 1 |
| `r.Nanite.Streaming.StreamingPoolSize` | `512` (MB) | `NaniteStreamingManager.cpp:57` | GPU 流送页池显存上限（不含 Root Pages，初始 2048 根页可动态增长） |
| `r.Nanite.Streaming.MaxPageInstallsPerFrame` | `128` | `NaniteStreamingManager.cpp:90` | 单帧最大安装流送页数，控制转码与修补尖峰 |
| `r.Nanite.Streaming.QualityScale.MinPoolPercentage` / `MaxPoolPercentage` | `70.0` / `85.0` | `NaniteStreamingManager.cpp:108-122` | 页池超载自动动态放宽像素误差阈值（最低质量 `MinQuality = 0.3`） |
| `r.RayTracing.Nanite.CLAS.DemandDriven` / `Reclaim` | `1` / `1` | `NaniteStreamingManager.cpp:206-225` | 仅对光追引用的驻留页按需构建 CLAS 并按 LRU 回收（上限 128 页/次） |

### 6.2 关键编译宏与特性开关

- `NANITE_MAX_CLUSTER_TRIANGLES = 128` / `NANITE_MAX_CLUSTER_VERTICES = 256` / `NANITE_MAX_BVH_NODE_FANOUT = 4` / `NANITE_NODE_MAX_LEVELS_PER_DISPATCH = 3`
- `NANITE_TESSELLATION_TABLE_SIZE = 14` / `NANITE_TESSELLATION_MAX_PATCH_SPLIT_LEVELS = 6`
- `NANITE_MAX_HIERARCHY_BONE_INFLUENCES = 16` / `NANITE_MAX_CLUSTER_BONE_INFLUENCES = 16` / `NANITE_MAX_VOXEL_ANIMATION_BONE_INFLUENCES = 1`
- `NANITE_CULLING_SIMPLE` / `NANITE_CULLING_COMPLEX`（节点着色器双类编译开关）；`NANITE_EXTENDED_VISIBLE_CLUSTERS`（开启 Assembly/DepthBucket 扩展载荷）；`VIRTUAL_TEXTURE_TARGET`（VSM 窗口化光栅编译开关）；`NANITE_CANDIDATE_RANGE_RECORDS`（64-bit 原子范围记录，Metal 自动回退）。

### 6.3 源码核实索引

- 离线构建与编码：`[UE5.10] Engine/Source/Developer/NaniteBuilder/Private/{ClusterDAG.cpp,Cluster.cpp,NaniteAssemblyBuild.cpp,Encode/NaniteEncodeFixup.cpp,Encode/NaniteEncodeGeometryData.cpp}`
- 数据定义与流送：`[UE5.10] Engine/Shaders/Shared/NaniteDefinitions.h`、`[UE5.10] Engine/Source/Runtime/Engine/Public/Rendering/{NaniteResources.h,NaniteStreamingManager.h}`、`[UE5.10] Engine/Source/Runtime/Engine/Internal/Nanite/NaniteFixupChunk.h`、`[UE5.10] Engine/Source/Runtime/Engine/Private/Rendering/NaniteStreamingManager.cpp`
- 剔除、光栅与着色：`[UE5.10] Engine/Source/Runtime/Renderer/Private/Nanite/{NaniteCullRaster.cpp,NaniteShared.cpp,NaniteShading.cpp,TessellationTable.cpp}`、`[UE5.10] Engine/Shaders/Private/Nanite/{NaniteHierarchyTraversalCommon.ush,NaniteHierarchyTraversal.ush,NaniteCullingCommon.ush,NaniteClusterCulling.usf,NaniteHZBCull.ush,NaniteSplit.usf,NaniteTessellation.ush,NaniteRasterizer.usf,NaniteWritePixel.ush,NaniteDataDecode.ush,NaniteShadeBinning.usf,NaniteAssemblyTransform.ush,NaniteVertexDeformation.ush,NaniteVertexFactory.ush}`、`[UE5.10] Engine/Shaders/Private/SGGX.ush`
