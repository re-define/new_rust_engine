# `GPUScene`, `SceneCulling` & `[UE6]` `ISceneExtension` — GPU 驱动场景表、空间哈希粗剔除与模块化渲染器架构

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块总表](../modules.md) · [模块边界](../module-boundaries.md) · [NRE 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [RenderCore RDG](./rendercore-rdg.md) · [Nanite 虚拟几何](./nanite.md) · [VSM 虚拟阴影](./virtual-shadow-maps.md) · [Lumen](./lumen.md) · [MegaLights](./megalights.md) · [NRE 对标：`engine-render-core`](../../modules/engine-render-core.md)

---

## 1. 模块定位与核心职责

在大规模开放世界（数十万图元、数百万实例化静态/动态/植被几何体）中，传统由 CPU 逐物体视锥剔除、逐 DrawCall 绑定 UniformBuffer 的渲染模式会彻底淹没主线程与 PCIe 带宽；与此同时，高度复杂化的特性（Nanite、VSM、Lumen、LumenPT、MegaLights）若全部硬编码进巨型单体类 `FDeferredShadingSceneRenderer`，将引发严重的头文件耦合与跨帧状态维护灾难。

Unreal Engine 5.10 与 6.0 在 `Renderer` 模块底层构建了三位一体的场景数据与扩展基座：

1. **`FGPUScene`（统一 GPU 驻留场景数据库）**：将全场景图元（最多 $2^{20} = 1,048,576$ 个）、实例（最多 $2^{24} = 16,777,216$ 个）、变长实例载荷、光照贴图元数据与光源表持久化托管于 GPU 端 SOA（Structure-of-Arrays）与分块平铺（Tiled Reserved Resource）缓冲中；每帧仅通过异步散射上传（`FRDGAsyncScatterUploadBuffer`）增量更新脏槽位，并通过 `FGPUScenePrimitiveCollector` 将动态临时图元零冲突追加至尾部。
2. **`FSceneCulling`（分层 8×8×8 空间哈希粗剔除引擎）**：本身以 `ISceneExtension` 形态挂载于 `FScene`，维护按对象包围球直径分层的 3D 空间哈希网格（`THierarchicalSpatialHashGrid`，每块 $8\times 8\times 8 = 512$ 个 Cell + 64-bit `CoarseCellMask`），将实例分组打包进最多 64 个实例的紧缩 Chunk 与显式压缩包围盒，使主视图及多达 32 视图/组的 VSM 阴影视图共享一次粗剔除（Broad-Phase Culling），并同时支持 CPU 分层 LOD 紧缩剔除。
3. **`ISceneExtension` / `ISceneExtensionRenderer` 模块化渲染器架构（UE 5.10 奠基、`[UE6]` 全面落地）**：通过 `ISceneExtension`（持久化场景扩展）+ `ISceneExtensionUpdater`（变更集驱动增量更新）+ `ISceneExtensionRenderer`（帧级渲染器扩展）+ `UE_DEFINE_MODULAR_SHOW_FLAGS` + `FScenePrimitiveData::TDataArraySparse`，将原先塞满 `FDeferredShadingSceneRenderer` 的核心子系统（如 `[UE6]` 的 `FLumenSceneExtension` / `FLumenSceneRenderer` 与 `FMegaLightsSceneExtension` / `FMegaLightsSceneRenderer`）彻底解耦为可插拔独立模块。

### `[UE5.10]` → `[UE6]` 模块化演进增量

| 维度 | `[UE5.10]` 架构状态 | `[UE6]` 源码实证演进 |
| :--- | :--- | :--- |
| **`Lumen` / `LumenPT` 归属** | 大量渲染与数据成员直接驻留于 `FScene`（如 `DefaultLumenSceneData`）及单体 `FDeferredShadingSceneRenderer` | `[UE6]` 新增 `LumenSceneExtension.{h,cpp}`、`LumenSceneRenderer.h`、`LumenShowFlags.h`：场景数据与图元追踪全部迁入 `FLumenSceneExtension`，渲染方法拆入 `FLumenSceneRenderer`，`LumenPT` 迁移至 `FLumenSceneRenderer::RenderPTDirectLighting` 与 `LumenPT::RenderIndirectLighting` |
| **`MegaLights` 归属** | 成员函数直接声明于 `FDeferredShadingSceneRenderer` | `[UE6]` `MegaLights.{h,cpp}` 引入 `FMegaLightsSceneExtension` + `FMegaLightsSceneRenderer` + `UE_DEFINE_MODULAR_SHOW_FLAGS(FMegaLightsShowFlags, ...)` |
| **稀疏图元数据与变更过滤** | 多数扩展直接消费 `FScenePre/PostUpdateChangeSet` 线性索引数组 | `[UE6]` `LumenSceneExtension` 采用 `FScenePrimitiveData::TDataArraySparse<T>`（稀疏绑定 `SceneData::FPrimitiveId`）与 `PrimitiveData.MakeFilter().OnlyDeleted()` / `.Dirty(PrimitiveData.IsDrawnChanged)` 声明式过滤器，避免全量图元常驻内存膨胀 |

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` 与 `[UE6]`）

```text
Engine/
├── Shaders/
│   ├── Shared/
│   │   ├── SceneDefinitions.h               # PRIMITIVE/INSTANCE_ID 位宽、PRIMITIVE_SCENE_DATA_STRIDE=44、标志位定义
│   │   └── SceneCullingDefinitions.h        # FPackedCellHeader、FCellBlockData、FInstanceCullingGroupWork、FPackedChunkAttributes
│   └── Private/
│       ├── SceneData.ush                    # CalcInstanceDataIndex Tiled-SOA 寻址、GetPrimitiveData、EncodeScaleAndRotation
│       └── LargeWorldCoordinates.ush        # FLWCVector3/Matrix 与 DoubleFloat (FDFVector3/FDFMatrix) 运算
└── Source/Runtime/
    ├── Core/Public/Misc/
    │   └── LargeWorldRenderPosition.h       # UE_LWC_RENDER_TILE_SIZE = 2097152.0 (2^21 cm)
    ├── Engine/Public/
    │   ├── PrimitiveSceneShaderData.h       # FPrimitiveSceneShaderData (44 x float4 = 704 B)
    │   └── InstanceUniformShaderParameters.h # FInstanceSceneShaderData (3或4 x float4)、FInstanceDynamicData
    └── Renderer/
        ├── Renderer.Build.cs
        └── Private/
            ├── GPUScene.{h,cpp}             # FGPUScene、FGPUScenePrimitiveCollector、FGPUSceneDynamicContext
            ├── SceneExtensions.{h,cpp}      # ISceneExtension / Updater / Renderer / Registry 基础设施
            ├── SceneCulling/
            │   ├── HierarchicalSpatialHashGrid.h # THierarchicalSpatialHashGrid<FBlockTraits> (8x8x8 块 + 64b CoarseCellMask)
            │   ├── SceneCulling.{h,cpp,inl} # FSceneCulling (ISceneExtension)、FUpdater、FBlockLocAligned、Chunk 分配管理
            │   └── SceneCullingRenderer.{h,cpp} # FSceneCullingRenderer、FSceneInstanceCullingQuery、FSceneInstanceCullResult
            ├── [UE6] Lumen/
            │   ├── LumenSceneExtension.{h,cpp} # FLumenSceneExtension + FUpdater + TDataArraySparse<FPrimitiveGroupIndexArray>
            │   ├── LumenSceneRenderer.h     # FLumenSceneRenderer (ISceneExtensionRenderer)
            │   └── LumenShowFlags.h         # UE_DECLARE_MODULAR_SHOW_FLAGS(FLumenShowFlags, ...)
            └── [UE6] MegaLights/
                ├── MegaLights.{h,cpp}       # FMegaLightsSceneExtension + FMegaLightsSceneRenderer
                └── MegaLightsRayTracing.cpp # UE_DEFINE_MODULAR_SHOW_FLAGS(FMegaLightsShowFlags, ...)
```

### 2.2 核心文件与关键类职责表

| 源码路径 | 核心类 / 结构 | 职责说明 |
| :--- | :--- | :--- |
| `[UE5.10] .../Renderer/Private/GPUScene.{h,cpp}` | `FGPUScene`, `FGPUScenePrimitiveCollector`, `FGPUSceneDynamicContext` | 管理 5 张核心全局 GPU 场景缓冲、槽位 `FSpanAllocator`、并行增量散射上传及帧内每视图动态图元尾部临时区 |
| `[UE5.10] .../Engine/Public/InstanceUniformShaderParameters.h` | `FInstanceSceneShaderData`, `FInstanceDynamicData` | 打包单实例元数据、压缩/非压缩变换矩阵与上帧变换（速度矢量），保证 `Orthogonalize()` 去剪切 |
| `[UE5.10] .../Renderer/Private/SceneCulling/HierarchicalSpatialHashGrid.h` | `THierarchicalSpatialHashGrid`, `FCellBlock` | 4D 哈希键 `(X,Y,Z,Level)` 索引 $8\times 8\times 8$ 块，内嵌 64-bit `CoarseCellMask` 加速空 $2\times 2\times 2$ 子块跳过 |
| `[UE5.10] .../Renderer/Private/SceneCulling/SceneCulling.{h,cpp}` | `FSceneCulling`, `FSceneCulling::FUpdater` | 继承 `ISceneExtension`，在 `PreSceneUpdate`/`PostSceneUpdate` 异步增量维护静态/动态 Chunk 与显式包围盒 |
| `[UE5.10] .../Renderer/Private/SceneCulling/SceneCullingRenderer.{h,cpp}` | `FSceneCullingRenderer`, `FSceneInstanceCullingQuery`, `FSceneCullingRendererHierarchicalCullingQuery` | 面向多视图组执行异步粗剔除，产出 `TGPUWorkGroupLoadBalancer<FCellChunkDraw>` 喂给 Nanite / VSM / 非 Nanite 剔除管线 |
| `[UE5.10] .../Renderer/Private/SceneExtensions.{h,cpp}` | `ISceneExtension`, `ISceneExtensionUpdater`, `ISceneExtensionRenderer`, `FSceneExtensionRegistry` | 静态工厂注册表与全生命周期回调钩子（Scene Update ↔ Visibility ↔ SceneUB ↔ PreRender/PostRender） |
| `[UE6] .../Renderer/Private/Lumen/LumenSceneExtension.{h,cpp}` | `FLumenSceneExtension`, `FLumenSceneRenderer` | 以 `TDataArraySparse` 稀疏追踪图元卡片组索引，将 Lumen 与 LumenPT 渲染逻辑完全脱离单体渲染器 |

### 2.3 核心数据结构与精确位/内存布局

#### (1) `FGPUScene` 图元与实例数据布局（核实自 `SceneDefinitions.h`、`InstanceUniformShaderParameters.h`、`SceneData.ush`）

| 结构 / 缓冲 | 规格 / 步幅 | 精确位/字段布局 | 说明 |
| :--- | :---: | :--- | :--- |
| **`FPrimitiveSceneShaderData`** (`GPUScenePrimitiveSceneData`) | `44 × float4` = **704 B** | `PRIMITIVE_SCENE_DATA_STRIDE = 44`；含 32b `Flags`、11b `VisibilityFlags`、LWC `PositionHigh` + `LocalToRelativeWorld` / `RelativeWorldToLocal` / `Previous*`、`ObjectWorldPosition`/`ActorWorldPosition`、`InstanceSceneDataOffset`/`PayloadDataOffset`、Nanite 资源/层级/Assembly 偏移、距离平方剔除阈值、9×`float4` `CustomPrimitiveData` | 单图元全量属性；上限 `MAX_PRIMITIVE_ID = 2^20`（104.8 万） |
| **`FInstanceSceneShaderData`** (`GPUSceneInstanceSceneData`) | 非压缩 `4 × float4`（64 B）或压缩 `3 × float4`（48 B），**Tiled-SOA 存储** | `Data[0].x` (`Packed0`)：`[31:20]` `InstanceFlags` (12b) \| `[19:0]` `PrimitiveId` (20b)<br>`Data[0].y` (`Packed1`)：`[31:24]` `CustomDataCount` (8b) \| `[23:0]` `RelativeId` (24b)<br>`Data[0].z`：`LastUpdateFrame` (32b)；`Data[0].w`：`RandomID` (fp32)<br>`Data[1..3]`（非压缩）：3×`float4` 转置 $3\times 4$ 相对世界矩阵；或 `Data[1..2]`（压缩）：`FCompressedTransform`（`uint4` 旋转缩放 + `float3` 平移） | 上限 `MAX_INSTANCE_ID = 2^24`（1677.7 万）；通过 `Data[0]` 仅 16 B 即可完成基础元信息与可见性/标志判定 |
| **`GPUSceneInstancePayloadData`** | 变长 `float4[]`（上限 2 GB） | 按 `InstanceFlags` 置位按需紧缩追加：`RandomID`、`PrevLocalToWorld`（`FInstanceDynamicData`）、`SkinningData`、`LightMapAndShadowMapUVBias`、`HierarchyOffset`、`LocalBounds`、`EditorData`、`CustomData` 与 `PayloadExtension`（最大 255 float4） | 静态无动画实例零额外载荷开销，消除结构体稀疏浪费 |
| **`GPUSceneLightData`** | `ByteAddressBuffer` | 上限 `MAX_LIGHT_ID = 2^23`（838.8 万），由 `r.GPUScene.Lights.AsyncSetup=1` 异步准备 | 统一供给延迟光照、MegaLights 与光追光源采样 |

#### (2) `FSceneCulling` 空间哈希块、Cell 头与 Chunk 位布局（核实自 `SceneCullingDefinitions.h`、`SceneCulling.h`）

| 结构 | 大小 | 精确位/字段布局 | 工程用途 |
| :--- | :---: | :--- | :--- |
| **`FBlockLocAligned`** | 16 B（`alignas(16)`） | `FIntVector4 Data(X, Y, Z, Level)`；4 个 32-bit 坐标（`CellBlockDimLog2 = 3`，即每块 $8\times 8\times 8 = 512$ Cell） | 哈希混合：`uint32(X*1150168907 + Y*1235029793 + Z*1282581571 + Level*1264559321)` |
| **`FCellBlock::CoarseCellMask`** | 8 B（`uint64`） | `CoarseCellMaskDimLog2 = 2`（$4\times 4\times 4 = 64$ bit），每个 bit 对应块内一个 $2\times 2\times 2$ 子 Cell 区域是否非空 | 查询遍历 512 Cell 时按位与 `BuildFootPrintMask`，单条 `ctz`/位测试跳过整片空区 |
| **`FPackedCellHeader`** | 8 B（`2 × uint32`） | `ItemChunksOffset`（22 bit）\| `NumStaticChunks`（21 bit）\| `NumDynamicChunks`（21 bit）（合计精确 64 bit） | 压缩记录单个 Cell 挂载的静态与动态 Chunk 连续区间 |
| **`PackedItemChunkDesc`** | 4 B（`uint32`） | `[31]` `COMPRESSED_FLAG`（`1<<31`）\| `[30:24]` Chunk 内实例数（7 bit，上限 `INSTANCE_HIERARCHY_MAX_CHUNK_SIZE = 64`）\| `[23:0]` 24-bit 起始实例 ID 或非连续索引表偏移 | 置位 `COMPRESSED_FLAG` 时表示 64 个实例 ID 连续递增（零额外 `InstanceIds` 间接查表） |
| **`FPackedChunkAttributes`** | 20 B | `uint2 Aabb`（64-bit 相对 Cell 量化包围盒）+ `float2 InstanceDrawDistanceMinMaxSquared` + `float MinAnimationMinScreenSize` | GPU 单线程即可对整块 64 实例 Chunk 做紧致包围盒、距离平方与动画屏幕尺寸粗剔除 |
| **`FInstanceCullingGroupWork`** | 12 B | `uint ViewGroupId` + `uint PackedItemChunkDesc` + `uint ActiveViewMask`（32-bit 视图位图） | 1 个工作项直接映射 1 个 64 线程 GPU 工作组，单次加载驱动最多 32 个子视图（如 VSM Clipmap 级联或点光 6 面） |
| **`FOccludedChunkDraw`** | 12 B | `uint ViewGroupId` + `uint OccludedViewMask` + `uint ChunkId` | Main Pass 被前帧 HZB 遮挡的整块 Chunk 记录，留给 Post Pass 用当帧 HZB 复核 |

---

## 3. 核心算法原理与数学公式

### 3.1 `FGPUScene` 分块平铺 SOA（Tiled-SOA）寻址与 Reserved Resource 增量扩容

早期纯线性 SOA 布局（`ArrayIndex * MaxInstances + InstanceId`）在实例总数动态扩容时必须整体搬移并重算所有列的步幅；UE 5.10 引入 **Tiled-SOA** 布局（默认块大小 `r.GPUScene.InstanceDataTileSizeLog2 = 12`，即每 Tile 包含 $T = 2^{12} = 4096$ 个实例，掩码 $M = T - 1 = 4095$），并默认开启 `r.GPUScene.UseReservedResources = true` 按需提交虚拟内存页。

设单个实例占用 $S_{\text{inst}} \in \{3, 4\}$ 个 `float4`（Tile 步幅 $\text{TileStride} = S_{\text{inst}} \cdot T$），则任意实例 ID $i \in [0, 2^{24})$ 的第 $k \in [0, S_{\text{inst}})$ 个 `float4` 属性在 `GPUSceneInstanceSceneData` 中的精确索引为（核实自 `SceneData.ush:673-679`）：

$$
\text{TileId}(i) = i \gg 12, \qquad \text{IdInTile}(i) = i \ \& \ 4095
$$

$$
\text{Index}(i, k) = \text{TileStride} \cdot \text{TileId}(i) + (k \ll 12) + \text{IdInTile}(i)
$$

该寻址兼具三大硬件优势：
1. **波前访存完美合并（Coalesced Wave Load）**：连续实例 ID 落在同一 Tile 内的连续 16 B 地址上，64 线程读取 `ArrayIndex = 0`（仅需 16 B 元数据即可剔除隐藏或无关实例）时缓存行利用率达 100%，完全不污染旋转/平移矩阵所在缓存行；
2. **零数据搬迁动态扩容**：由于每个 Tile 自包含完整 SOA 列块，场景实例增长或收缩只需在尾部通过 `FRHICommitResourceInfo` 增减物理页映射，前置所有 Tile 的偏移保持绝对不变；
3. **增量并行散射上传**：当脏图元/实例数超过 `r.GPUScene.ParallelUpdate`（默认 `2048`）时，CPU 多线程并行打包脏槽位写入暂存上传缓冲，GPU 端派发单个 Compute Shader 将脏数据散射写入 `GPUSceneInstanceSceneData` / `GPUScenePrimitiveSceneData`。

### 3.2 64-bit 大世界坐标（LWC）Tile/Offset 与 Double-Float（`FDFMatrix`）编码

为在大至 $20\text{ km}+$（甚至太阳系尺度）开放世界中消除 FP32 尾数（仅 24 bit）在远离世界原点时的顶点击穿与抖动，UE 在 `LargeWorldRenderPosition.h:15-80` 与 `SceneData.ush:154-171` 中采用**以原点为中心的分块高/低双单精度编码**（LWC Tile 边长固定为 $L_{\text{tile}} = \text{UE\_LWC\_RENDER\_TILE\_SIZE} = 2^{21}\text{ cm} = 2,097,152.0\text{ cm} \approx 20.97\text{ km}$）：

对任意双精度世界坐标分量 $p \in \mathbb{R}$：

$$
\text{Tile}(p) = \left\lfloor \frac{p}{2^{21}} + 0.5 \right\rfloor, \qquad \text{Offset}(p) = \text{float32}\!\left(p - \text{Tile}(p)\cdot 2^{21}\right) \in \big[-2^{20},\; 2^{20}\big]
$$

在 `FPrimitiveSceneData` 与 `FInstanceSceneData` 中，变换矩阵以 **`FDFMatrix`**（`PositionHigh` + 相对局部 $4\times 3$ 浮点矩阵 $\mathbf{M}_{\text{rel}}$）表达；GPU 着色器渲染至相机平移世界空间（Translated World Space, TWS）时，先执行高位相减消除大数抵消误差，再叠加低位偏移：

$$
\mathbf{P}_{\text{TWS}} = \big(\text{PositionHigh} + \text{PreViewTranslationHigh}\big) + \big(\mathbf{P}_{\text{local}}\,\mathbf{M}_{\text{rel}} + \text{PreViewTranslationLow}\big)
$$

对于启用压缩变换（`PLATFORM_ALLOW_SCENE_DATA_COMPRESSED_TRANSFORMS`）的实例，`EncodeScaleAndRotation`（`SceneData.ush:770-810`）先借由 **Frisvad (2012) 无归一化半球正交基** `GetHemiOrthoBasis` 与半球八面体映射 `UnitVectorToHemiOctahedron(Axis[2])` 编码局部 $Z$ 轴，再将局部 $X$ 轴在切平面上的旋转角与三轴非均匀缩放（8-bit 共享/独立指数 + 16-bit 符号尾数）压缩进单个 `uint4`（16 B），加 12 B 平移共占用 **3 × `float4`（48 B）**，节省 25% 实例缓冲显存带宽。

### 3.3 `FSceneCulling` 分层 8×8×8 空间哈希与多视图组粗剔除

1. **按尺度分层的 2 的幂 Cell 归属**：
   设最小 Cell 边长 $S_{\min} = \text{r.SceneCulling.MinCellSize}$（默认 `4096.0 cm` $= 40.96\text{ m}$，向上取整至 2 的幂），最大 Cell 边长 $S_{\max} = \text{r.SceneCulling.MaxCellSize}$（默认 `UE_OLD_HALF_WORLD_MAX`）。对于包围球半径为 $R$ 的实例/图元，按直径 $2R$ 确定唯一层级 $L$：
   $$
   L = \text{clamp}\!\Big(\left\lceil \log_2(\max(2R, S_{\min})) \right\rceil,\; L_{\min},\; L_{\max}\Big), \qquad S(L) = 2^L
   $$
   超出 $S_{\max}$ 或启用 `r.SceneCulling.TreatInstancedDynamicAsUnCullable=1` 的动态大物体直接归入 `Uncullable` 列表免去哈希维护；其余实例插入对应层级网格坐标 $\mathbf{c} = \lfloor \mathbf{P}_{\text{world}} / 2^L \rfloor$ 所在的块 $\mathbf{b} = \mathbf{c} \gg 3$（块内局部坐标 $\mathbf{c}_{\text{loc}} = \mathbf{c} \ \& \ 7 \in [0,7]^3$），并置位块的 64-bit 粗掩码：
   $$
   \text{CoarseCellMask} \;\mathrel{|}=\; 1\text{ULL} \ll \Big(((\mathbf{c}_{\text{loc}}.z \gg 1) \ll 4) + ((\mathbf{c}_{\text{loc}}.y \gg 1) \ll 2) + (\mathbf{c}_{\text{loc}}.x \gg 1)\Big)
   $$
   每个 Cell 内将归属实例按静态/动态拆装为最多 **64 个实例/Chunk**，静态连续实例置 `COMPRESSED_FLAG` 省去间接索引表。
2. **小足迹直查 vs 哈希表遍历与多视图共享**：
   `FSceneInstanceCullingQuery` 收到一组共享粗剔除特征的视图组 `FViewDrawGroup(FirstView, NumViews)`（如 17 级方向光 VSM Clipmap、点光 6 面或立体渲染双眼）与对应 `FCullingVolume`（凸多面体视锥或包围球）：
   - 当查询体在最细层级的覆盖边长不超过 `r.SceneCulling.SmallFootprintSideThreshold`（默认 `16` 个 Cell，即至多 $2\times 2\times 2 = 8$ 个块）时，直接枚举足迹网格键 $O(\text{Footprint})$ 查哈希表；
   - 否则遍历活跃块数组并用 `ConvexVolume.IntersectBox` / `SphereAABBIntersection` 加 `CoarseCellMask` 位运算快速剪枝空子区，将所有相交非空 Cell 压入 `TGPUWorkGroupLoadBalancer<FCellChunkDraw>`；
   - GPU 端粗剔除阶段（Chunk Cull）以每线程处理 1 个 Chunk，利用 20 字节 `FPackedChunkAttributes`（64-bit 压缩 AABB + 距离平方区间）针对组内最多 32 个子视图并行测试，输出携有 32-bit `ActiveViewMask` 的 `FInstanceCullingGroupWork`，实现**一次粗剔除服务整组主/阴影视图**。

---

## 4. 运行逻辑与执行流

### 4.1 帧内 `ISceneExtension` 生命周期、GPU 场景更新与粗剔除协作流

```mermaid
sequenceDiagram
  autonumber
  participant FScene as FScene::UpdateAllPrimitiveSceneInfos
  participant EXT_U as ISceneExtensionUpdater\n(SceneCulling / UE6 Lumen)
  participant GPUS as FGPUScene
  participant EXT_R as ISceneExtensionRenderer\n(SceneCulling / Lumen / MegaLights)
  participant CULL as Nanite / VSM / InstanceCulling

  FScene->>EXT_U: PreSceneUpdate(RDG, PreUpdateChangeSet)\n[UE6 Lumen 过滤 OnlyDeleted 清理卡片组]
  FScene->>EXT_U: 同步/异步收集移除与变更图元
  FScene->>EXT_U: PostSceneUpdate(RDG, PostUpdateChangeSet)\n[SceneCulling 异步任务更新 8x8x8 块与 64 实例 Chunk]
  FScene->>EXT_R: PreVisibilityTasks(RDG)\n[SceneCullingRenderer 准备主视图 CPU 分层查询]
  FScene->>GPUS: BeginRender & UpdateGPUScene\n(ParallelFor 打包脏槽位 -> ScatterUpload 至 Tiled-SOA 缓冲)
  FScene->>EXT_U: PostGPUSceneUpdate(RDG)
  FScene->>EXT_R: PreInitViews / UpdateViewData / UpdateSceneUniformBuffer\n(将 GPUScene + 扩展参数写入 FSceneUniformBuffer)
  EXT_R->>GPUS: View.DynamicPrimitiveCollector.Commit()\n(动态临时图元追加至 GPUScene 尾部并上传)
  EXT_R->>CULL: SceneCullingRenderer::CullInstances()\n产出 CellChunkDraws -> ChunkCull -> FInstanceCullingGroupWork (32b ActiveViewMask)
  CULL->>EXT_R: Nanite/VSM/BasePass 消费统一只读 SceneUB\n随后调用 FLumenSceneRenderer / FMegaLightsSceneRenderer
  FScene->>EXT_R: PostRender(RDG) & GPUScene::EndRender()
```

### 4.2 `[UE6]` 模块化渲染器解耦架构（`ISceneExtension` 体系）

```mermaid
flowchart TB
  REG["FSceneExtensionRegistry (全局静态注册表)\nIMPLEMENT_SCENE_EXTENSION(T)"] --> SCENE["FScene 持有 FSceneExtensions\n(TSparseArray: ISceneExtension*)"]
  SCENE --> E_SC["FSceneCulling\n8x8x8 哈希网格 + 64 实例 Chunk"]
  SCENE --> E_LU["[UE6] FLumenSceneExtension\nDefaultLumenSceneData + PerViewMap\nTDataArraySparse (PrimitiveGroupIndices)"]
  SCENE --> E_ML["[UE6] FMegaLightsSceneExtension\nUE_DEFINE_MODULAR_SHOW_FLAGS(FMegaLightsShowFlags)"]

  E_SC --> U_SC["FSceneCulling::FUpdater\n异步增量维护哈希块"]
  E_LU --> U_LU["FLumenSceneExtension::FUpdater\n按 PrimitiveData.MakeFilter() 响应式更新"]

  E_SC --> R_SC["FSceneCullingRenderer\nFSceneInstanceCullingQuery 异步粗剔除"]
  E_LU --> R_LU["[UE6] FLumenSceneRenderer\nLumen GI/Reflections + LumenPT Direct/Indirect"]
  E_ML --> R_ML["[UE6] FMegaLightsSceneRenderer\nCreateTemporaries / GenerateSamples / RenderMegaLights"]

  R_SC -. "FSceneExtensionsRenderers 生命周期调度" .-> DSR["FDeferredShadingSceneRenderer\n仅保留轻量级主骨架编排"]
  R_LU -. "零成员变量入侵" .-> DSR
  R_ML -. "通过 GetExtensionRenderer 访问" .-> DSR
```

核心运行特征：
1. **声明式注册与按需实例化**：各特性模块仅需在自身 `.cpp` 中声明 `IMPLEMENT_SCENE_EXTENSION(T)`，通过静态谓词 `ShouldCreateExtension(FScene&)` 控制是否在当前平台/预览场景创建；帧渲染器构造时经 `FSceneExtensions::CreateRenderers(SceneRenderer, EngineShowFlags, OutRenderers)` 按 `FEngineShowFlags`（含 `[UE6]` 模块化 ShowFlag `UE_DECLARE/DEFINE_MODULAR_SHOW_FLAGS`）动态实例化所需扩展渲染器。
2. **无拷贝稀疏属性表（`[UE6]` `TDataArraySparse`）**：如 `FLumenSceneExtension::PrimitiveGroupIndices` 挂载于 `Scene.PrimitiveData`，仅对真正参与 Lumen 场景的图元分配 `SceneData::FPrimitiveId` 槽位，并以只读/可写视图（`GetReadView()` / `GetWriteView()`）显式划分并发访问权限。

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（核实自 `Renderer.Build.cs`）

| 依赖类型 | 模块列表 | 说明 |
| :--- | :--- | :--- |
| **`PublicDependencyModuleNames`** | `Core`, `Engine` | 对外暴露 `IRendererModule`、`ISceneInterface` 与公共场景渲染接口 |
| **`PrivateDependencyModuleNames`** | `CoreUObject`, `ApplicationCore`, `RenderCore`, `ImageWriteQueue`, `RHI`, `MaterialShaderQualitySettings`, `StateStream`, `TraceLog`；Editor 下追加 `TargetPlatform`, `GeometryCore`, `NaniteUtilities` | 消费 [`RenderCore` RDG](./rendercore-rdg.md)、[`RHI`](./rhi-core.md) 与 `StateStream` 无锁状态快照 |
| **`DynamicallyLoadedModuleNames`** | `HeadMountedDisplay`, `EyeTracker` | XR 与眼动追踪按需动态加载 |

### 5.2 上下游边界与跨线程同步契约

- **上游生产者**：
  - `Engine`（`UPrimitiveComponent` / `FPrimitiveSceneProxy`）、[`FastGeoStreaming`](./fastgeo-streaming.md)（零 `UObject` 异步构建代理直写 `FScene`）与 [`StateStream`](./statestream.md)（CoW 快照插值）：在 Game Thread / 后台任务线程发布变换、可见性与实例化变更，经渲染命令队列汇聚至 Render Thread 的 `FScene::UpdateAllPrimitiveSceneInfos`。
  - 每视图动态几何体（粒子、编辑器 Gizmo、程序化网格）通过 `FGPUScenePrimitiveCollector::Add()` 并发收集（受 `FGPUSceneDynamicContext::DymamicPrimitiveUploadDataMutex` 保护），在 `FGPUScene::BeginRender` / `EndRender` 窗口内统一 `Commit()` 分配尾部连续 ID 并上传。
- **下游消费者**：
  - 所有现代 GPU 驱动渲染特性——[Nanite](./nanite.md)（`NaniteInstanceCulling` 直接消费 `FInstanceCullingGroupWork` 与 `GPUScene`）、[VSM](./virtual-shadow-maps.md)（17 级 Clipmap + 局部光共享 `FSceneInstanceCullingQuery`）、非 Nanite `FInstanceCullingManager`、[Lumen](./lumen.md) / [LumenPT](./lumen-pt.md)（光追命中点按 `GPUSceneInstanceId` 还原 `FInstanceSceneData`）与 [MegaLights](./megalights.md)——均通过统一的只读 **`FSceneUniformBuffer`**（`DECLARE_SCENE_UB_STRUCT(FGPUSceneResourceParameters, GPUScene)`）访问全部场景数据。
- **跨线程与 RDG 同步边界**：
  - **SceneCulling 异步任务与 RDG Setup 汇合**：`FSceneCulling::FUpdater::PostSceneUpdate` 与 `FSceneInstanceCullingQuery::Dispatch` 均默认在后台 Worker 线程异步执行（`r.SceneCulling.Async.Update=1`、`r.SceneCulling.Async.Query=1`），并在真正绑定 `FInstanceHierarchyParameters` 或执行 `GetResult()` 前通过 `UE::Tasks::FTask` 精准汇合，充分利用 Render Thread 准备视图与构建前置 RDG Pass 的时间窗口。
  - **RDG 资源状态边界**：`UpdateGPUScene` 与 `UploadDynamicPrimitiveShaderDataForView` 均作为标准 RDG Compute Pass 执行散射写入，随后的全部主视图与阴影视图剔除/着色 Pass 在 RDG 自动屏障保护下进入只读 `SRVGraphics | SRVCompute` 状态，确保 `Graphics` 与 `AsyncCompute` 双队列并发安全读取。

> **本引擎（`NewRustEngine`）对标参考**：对应本引擎 GPU 驱动场景表与渲染基础设施包 [`engine-render-core`](../../modules/engine-render-core.md)（当前含 `GpuScene` / 实例缓冲与剔除基础，可进一步引入 Tiled-SOA、8×8×8 空间哈希粗剔除及 `ISceneExtension` 扩展解耦架构）。详细差距剖析与改进项见 [差距分析与路线图](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（全部核实自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程作用 |
| :--- | :---: | :--- | :--- |
| `r.GPUScene.InstanceDataTileSizeLog2` | `12`（4096 实例/Tile） | `GPUScene.cpp:143` | Tiled-SOA 块尺寸对数；`<0` 关闭分块并禁用 Reserved Resource |
| `r.GPUScene.UseReservedResources` | `true` | `GPUScene.cpp:152` | 默认以硬件 Reserved Resource 虚拟地址按需物理提交 `GPUScene` 缓冲 |
| `r.GPUScene.ParallelUpdate` | `2048` | `GPUScene.cpp:101` | 脏图元/实例数超过该阈值时开启多线程 `ParallelFor` 打包上传数据 |
| `r.GPUScene.Lights.AsyncSetup` | `1` | `GPUScene.cpp:136` | 将 `GPUSceneLightData` 缓冲打包卸载至异步任务线程 |
| `r.GPUScene.MaxPooledUploadBufferSize` | `256000` | `GPUScene.cpp:94` | 池化散射上传缓冲尺寸上限 |
| `r.GPUScene.UploadEveryFrame` | `0` | `GPUScene.cpp:87` | 调试开关：`1` 强制每帧全量重新上传整个 `GPUScene` |
| `r.SceneCulling.Async.Update` / `Async.Query` | `1` / `1` | `SceneCulling.cpp:120-126` | 开启 8×8×8 空间哈希增量更新与多视图组粗剔除的后台异步任务 |
| `r.SceneCulling.MinCellSize` | `4096.0`（cm） | `SceneCulling.cpp:132` | 空间哈希最细层级 Cell 最小边长（向下截断保护内存与构图开销） |
| `r.SceneCulling.MaxCellSize` | `UE_OLD_HALF_WORLD_MAX` | `SceneCulling.cpp:141` | 超过该尺度的超大物体归类为 `Uncullable` 免进空间哈希 |
| `r.SceneCulling.SmallFootprintSideThreshold` | `16`（Cell） | `SceneCulling.cpp:154` | 查询覆盖足迹 $\le 16\times 16\times 16$ Cell（8 块）时走 O(Footprint) 哈希直查快路径 |
| `r.SceneCulling.TreatInstancedDynamicAsUnCullable` | `0` | `SceneCulling.cpp:147` | `1` 将动态实例化图元豁免于 CPU 哈希更新，交由 GPU 粗剔除直扫 |
| `r.SceneCulling.HierarchicalCPUCulling` | `true` | `SceneCulling.cpp:173` | 开启基于预计算实例包围盒的 CPU 分层 LOD 紧缩范围剔除 |
| `r.SceneCulling.Precomputed` | `0` | `SceneCulling.cpp:114` | 是否启用离线预计算静态 ISM 空间哈希键 |
| `r.LumenScene.SurfaceCache.AllowPersistOnVisibilityChange` | `1` | `[UE6] LumenSceneExtension.cpp:15` | 隐藏但仍影响间接光的图元在切换可见性时保留其 Surface Cache 卡片 |

### 6.2 源码核实锚点索引

- `[UE5.10] Engine/Shaders/Shared/SceneDefinitions.h:15-122`（`PRIMITIVE_ID_NUM_BITS=20`、`INSTANCE_ID_NUM_BITS=24`、`PRIMITIVE_SCENE_DATA_STRIDE=44` 及全部图元/实例标志）
- `[UE5.10] Engine/Source/Runtime/Engine/Public/InstanceUniformShaderParameters.h:44-174`（`FInstanceDynamicData`、`FInstanceSceneShaderData` 压缩/非压缩打包布局）
- `[UE5.10] Engine/Shaders/Private/SceneData.ush:68-268, 673-810`（`CalcInstanceDataIndex` Tiled-SOA 公式、`FDFMatrix` 解码与 `EncodeScaleAndRotation`）
- `[UE5.10] Engine/Source/Runtime/Core/Public/Misc/LargeWorldRenderPosition.h:15-100`（`UE_LWC_RENDER_TILE_SIZE = 2097152.0`）
- `[UE5.10] Engine/Source/Runtime/Renderer/Private/GPUScene.{h,cpp}`（`FGPUScene`、`FGPUScenePrimitiveCollector`、`FGPUSceneResourceParameters` 与全部 CVar）
- `[UE5.10] Engine/Shaders/Shared/SceneCullingDefinitions.h:6-112`（`FPackedCellHeader`、`FPackedChunkAttributes`、`FInstanceCullingGroupWork`、`FOccludedChunkDraw`）
- `[UE5.10] Engine/Source/Runtime/Renderer/Private/SceneCulling/{HierarchicalSpatialHashGrid.h, SceneCulling.h, SceneCulling.cpp, SceneCullingRenderer.h}`（8×8×8 块、64-bit `CoarseCellMask`、多视图组粗剔除与异步查询）
- `[UE5.10] Engine/Source/Runtime/Renderer/Private/SceneExtensions.h:24-260`（`ISceneExtension` / `Updater` / `Renderer` / `FSceneExtensionRegistry`）
- `[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/{LumenSceneExtension.h, LumenSceneExtension.cpp, LumenShowFlags.h}` 与 `MegaLights/{MegaLights.h, MegaLightsRayTracing.cpp}`（UE6 模块化光照渲染器扩展与 `TDataArraySparse` / `UE_DEFINE_MODULAR_SHOW_FLAGS` 实战实现）
