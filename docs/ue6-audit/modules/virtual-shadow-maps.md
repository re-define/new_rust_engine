# `Virtual Shadow Maps` — 16K 虚拟阴影、静动页分离与 SMRT / 单页 PCSS

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 关联模块：[Nanite](./nanite.md) · [GPUScene / SceneCulling](./gpuscene-sceneculling.md) · [MegaLights](./megalights.md) · [RenderCore RDG](./rendercore-rdg.md) · NRE 对标：[`render-shadow`](../../modules/render-shadow.md)

> **源码基线**：`[UE5.10]` `D:\resource\code\UnrealEngine`（提交 `e9e1a53c0`）。本文全部 2D 页表规格、32-bit 页表项位布局、17 级 Clipmap 参数、静动缓存失效架构、SMRT 二次步进/斜率外推公式、Wave-Uniform 单页 PCSS 及 CVar 默认值均直接核验自 `Renderer/Private/VirtualShadowMaps/`、`Shaders/Shared/VirtualShadowMapDefinitions.h` 与 `Shaders/Private/VirtualShadowMaps/`。

---

## 1. 模块定位与核心职责

`Virtual Shadow Maps`（VSM）位于 Unreal Engine 渲染主干 **Layer 4（几何、材质与虚拟阴影层）**，旨在以统一的 **16384 × 16384 虚拟阴影地址空间**全面取代传统级联阴影贴图（CSM）与受分辨率掣肘的局部光源阴影图，精准匹配 `Nanite` 像素级微几何细节并在大规模动态场景中实现亚像素级锐利接触阴影与物理半影。

核心工程职责与设计支柱涵盖五方面：
1. **统一 16K 虚拟空间与按像素需求分页**：每个完整 VSM 由 $128 \times 128$ 个虚拟页构成，每页 $128 \times 128$ 纹素（总分辨率 $16384 \times 16384$，共 8 级 Mip）。方向光采用以相机为中心的 **17 级环形卷动 Clipmap**；局部聚光与 6 面点光采用 8 级 Mip 链；远距光源采用**单页缓存（Single-Page Distant Lights）**与可选 1 纹素边框预滤波表示，上限高达 **8192 盏**。
2. **静态 / 动态物理页彻底分离与极高跨帧复用率**：`PhysicalPagePool` 维护独立的动态切片（Slice 0）与静态缓存切片（`StaticCachedArrayIndex`，配对独立 `StaticHZBArrayIndex`）。当动态角色移动或植被 WPO 摇曳时，仅失效并重绘动态页，静态建筑与地形维持 **95%+ 跨帧缓存命中率**，仅在投影前将静/动深度合并。
3. **精细化场景失效管道（`FVirtualShadowMapArrayCacheManager`）**：以 `ISceneExtension` 挂载于 `FScene`，通过 `FVirtualShadowMapInvalidationSceneUpdater` 监听图元增删/变换/形变事件，经 `FInvalidatingPrimitiveCollector` 批量送交 GPU 结合 VSM HZB 做遮挡过滤失效；对 Nanite 流送 LOD 变化触发的静态失效采用可限流的延迟失效预算（`DeferredInvalidationBudget`）摊销至多帧。
4. **多视图组紧缩与 Nanite 窗口化直写光栅化**：利用 `SceneCulling` 共享空间哈希与 `VirtualShadowMapCompactViews`（每组最多 48 个活跃视图）驱动 `Nanite`（`VIRTUAL_TEXTURE_TARGET = 1`）按 4×4 页窗口直接将 Reverse-Z 深度原子写入物理页池，并借助每页 **8×8 接收者掩码（`PageReceiverMasks`）**精准剪枝无屏幕接收像素的阴影投射物。
5. **双模软阴影投影（SMRT + Wave-Uniform 单页 PCSS）**：默认提供面向高品质半影与抗自阴影伪影的 **SMRT（Shadow Map Ray Tracing，二次步长回溯 + 斜率深度外推）**，同时在 UE 5.10 中为方向光提供高性能 **Wave-Uniform 单页 PCSS（锥形阻挡偏置 + 波前单页无页表直采）**，并支持 One-Pass Projection（OPP）将每像素至多 16 盏局部光一次性打包投影。

---

## 2. 代码架构与真实文件布局

### 2.1 目录与真实文件树

```text
[UE5.10] Engine/
├── Source/Runtime/Renderer/Private/VirtualShadowMaps/
│   ├── VirtualShadowMapArray.{h,cpp}            # FVirtualShadowMapArray 单帧 VSM 编排、页池管理、Nanite/非 Nanite 绘制与核心 CVar
│   ├── VirtualShadowMapClipmap.{h,cpp}          # FVirtualShadowMapClipmap 17 级方向光 Clipmap、32 页对齐卷动与 WPO 禁用距离
│   ├── VirtualShadowMapCacheManager.{h,cpp}     # FVirtualShadowMapArrayCacheManager (ISceneExtension) + InvalidationUpdater + 静动切换
│   ├── VirtualShadowMapProjection.{h,cpp}       # 单光/One-Pass 阴影投影 Pass、SMRT/PCSS 参数与深度感知上采样合成
│   └── VirtualShadowMapShaders.h                # 公共着色器基类与 Uniform 结构声明
└── Shaders/
    ├── Shared/VirtualShadowMapDefinitions.h     # 16K/128px/8Mip/8192 单页/48 视图组常量与 FPhysicalPageMetaData 等共享结构
    └── Private/VirtualShadowMaps/
        ├── VirtualShadowMapPageAccessCommon.ush # 32-bit 页表项编解码与 2D 128x192 + 单页条带坐标映射
        ├── VirtualShadowMapPageCacheCommon.ush  # 物理页标记 (STATIC_UNCACHED / DYNAMIC_UNCACHED / DEFERRED_INVALIDATION)
        ├── VirtualShadowMapPageMarking.{ush,usf} # PruneLightGridCS, GeneratePageFlagsFromPixels, MarkPageFroxel, 8x8 接收者掩码
        ├── VirtualShadowMapPageManagement.usf   # PropagateMappedMips, 页表层次构建与页边界矩形计算
        ├── VirtualShadowMapPhysicalPageManagement.usf # UpdatePhysicalPageAddresses, 4 队列 GPU LRU 分配, 静动合并与 Clear
        ├── VirtualShadowMapCacheGPUInvalidation.usf # GPU 端图元包围盒 + HZB 遮挡过滤失效着色器
        ├── VirtualShadowMapCacheInvalidation.ush # 失效页范围与静态/动态标记更新工具
        ├── VirtualShadowMapCompactViews.usf     # 紧缩活跃 Clipmap/Mip 为 <=48 视图的 Nanite 渲染视图组
        ├── VirtualShadowMapBuildPerPageDrawCommands.usf # 非 Nanite 逐页间接绘制命令构建
        ├── VirtualShadowMapSMRTTemplate.ush     # SMRT 从远到近二次步进、斜率外推与波前早退模板
        ├── VirtualShadowMapSMRTCommon.ush       # SMRT 射线长度截断与圆盘采样公共工具
        ├── VirtualShadowMapProjectionCommon.ush # Clipmap 级别公式与局部光投影足迹 GetMipLevelLocal
        ├── VirtualShadowMapProjectionDirectional.ush # 方向光 SMRT 投影入口与法线斜率偏置
        ├── VirtualShadowMapProjectionSpot.ush   # 局部聚光/点光 SMRT 投影与远距单页分支
        ├── VirtualShadowMapProjectionPCSS.ush   # R4DiskSample, TaperPCSSKernelRadius, 锥形阻挡偏置与 Wave-Uniform 单页直采
        ├── VirtualShadowMapProjection.usf       # 统一单光/OPP 投影主计算着色器 (8x8 Tile / TileList)
        ├── VirtualShadowMapProjectionComposite.usf # 低分辨率投影深度感知双边上采样合成
        └── VirtualShadowMap{ScreenRayTrace,TransmissionCommon,Throttle,Visualize}.{ush,usf}
```

### 2.2 核心源码模块职责速查

| 源码文件 | 关键类 / 函数 | 核心工程职责 |
| :--- | :--- | :--- |
| `[UE5.10]` `VirtualShadowMapArray.{h,cpp}` | `FVirtualShadowMapArray`、`BuildPageAllocations`、`RenderVirtualShadowMapsNanite` | 单帧 VSM 生命周期总控：光源分配、页标记、GPU 物理页管理、Nanite/非 Nanite 绘制、静动合并与 VSM HZB 构建 |
| `[UE5.10]` `VirtualShadowMapClipmap.{h,cpp}` | `FVirtualShadowMapClipmap`、`UpdateClipmap` | 计算 17 级方向光正交视图矩阵、`PageAddressOffset` 环形偏移、ZRange 范围与按级 WPO 裁剪阈值 |
| `[UE5.10]` `VirtualShadowMapCacheManager.{h,cpp}` | `FVirtualShadowMapArrayCacheManager`、`FVirtualShadowMapInvalidationSceneUpdater`、`FInvalidatingPrimitiveCollector` | 持久化 `PhysicalPagePool` / `HZBPhysicalPagePoolArray`、追踪静/动态图元转换（`FramesStaticThreshold = 100`）与 GPU 失效派发 |
| `[UE5.10]` `VirtualShadowMapProjection.{h,cpp}` | `RenderVirtualShadowMapProjection`、`FVirtualShadowMapProjectionCS` | 按 `r.Shadow.Virtual.ProjectionMethodDirectional` 切换 SMRT / PCSS，支持 One-Pass 最多 16 局部光及半分辨率深度感知上采样 |
| `[UE5.10]` `VirtualShadowMapPhysicalPageManagement.usf` | `UpdatePhysicalPageAddresses`、`UpdatePhysicalPages`、`MergeStaticPhysicalPages` | 跨帧继承物理页地址、4 队列 GPU LRU 分配/回收、物理页清空与静态切片合并至动态切片 |
| `[UE5.10]` `VirtualShadowMapSMRTTemplate.ush` / `ProjectionPCSS.ush` | `SMRTRayCast`、`SampleVirtualShadowMapDirectionalPCSS` | 实现 SMRT 二次步长回溯+斜率外推，以及 Wave-Uniform 单页 PCSS 零页表直采 |

### 2.3 核心数据结构、2D 页表几何与精确位布局

1. **虚拟地址空间与 2D `PageTable`（`R32_UINT`）紧凑几何布局**（核验自 `[UE5.10]` `VirtualShadowMapDefinitions.h`）：
   - `VSM_PAGE_SIZE = 128`（$2^7$），`VSM_LEVEL0_DIM_PAGES_XY = 128`（$2^7$）$\Rightarrow$ 虚拟阴影分辨率 **$16384 \times 16384$**，共 `VSM_MAX_MIP_LEVELS = 8` 级（`128×128` 页递减至 `1×1` 页）。
   - 单张 2D `PageTable` 纹理分为两区：
     - **顶部单页条带**：专存最多 `VSM_MAX_SINGLE_PAGE_SHADOW_MAPS = 8192` 个远距单页局部光页表项；
     - **下方完整 VSM 阵区**：每个完整 VSM 占据 **`128 × 192`** 纹素矩形（`VSM_PAGE_TABLE_TEX2D_SIZE_X = 128`, `Y = 128 + 64 = 192`），上方 `128×128` 存 Level 0，下方 `128×64` 紧凑排布全部 Mip 1..7 尾表。

2. **32-bit VSM 页表项精确位布局**（核验自 `[UE5.10]` `VirtualShadowMapPageAccessCommon.ush`）：

| 位区间 | 位宽 | 字段名 | 编码规则与语义 |
| :--- | :---: | :--- | :--- |
| `[31]` | 1 bit | `bAnyLODValid` | 当前层级或任意更粗 Mip 层存在有效物理页映射（`0x80000000`） |
| `[30]` | 1 bit | `bThisLODValidForRendering` | 本层直接拥有独立物理页且允许光栅化写入（`0x40000000`） |
| `[29]` | 1 bit | `bIsSecondaryRequest` | 标记该页由次级请求（如远距/体积雾/粗级请求）触发（`0x20000000`） |
| `[28:26]` | 3 bit | *Reserved* | 未使用保留位 |
| `[25:20]` | 6 bit | `LODOffset` | `0` 表示本层直连物理页；$>0$ 表示经 `PropagateMappedMips` 指向粗 `LODOffset` 层的回退物理页 |
| `[19:10]` | 10 bit | `pPageY` | 物理页池 Y 坐标（`0..1023`） |
| `[9:0]` | 10 bit | `pPageX` | 物理页池 X 坐标（`0..1023`） |

3. **物理页池、元数据与接收者掩码结构**（核验自 `[UE5.10]` `VirtualShadowMapDefinitions.h`、`VirtualShadowMapCacheManager.h`）：

| 结构 / 缓冲 | 规格与布局 | 工程用途 |
| :--- | :--- | :--- |
| **`PhysicalPagePool`** | `Texture2DArray<uint>`（每页 `128×128`，默认上限 `2048` 页，支持 Reserved Resource） | Slice `0` 存动态/最终合并 Reverse-Z 深度；`StaticCachedArrayIndex` 独立存储静态缓存深度；另有可选预滤波远距页池（每页 `130×130`，含 1 纹素双线性边框） |
| **`HZBPhysicalPagePoolArray`** | 对应物理页池的层级深度金字塔数组 | 静态投射物查 `StaticHZBArrayIndex`，动态投射物查合并 HZB，同时供 `VirtualShadowMapCacheGPUInvalidation` 遮挡过滤失效 |
| **`FPhysicalPageMetaData`** | `6 × uint32`（`24 B/页`） | `Flags`（`VSM_FLAG_*` 与 `VSM_EXTENDED_FLAG_*`）、`LastRequestedSceneFrameNumber`、反向指针 `(VirtualShadowMapId, MipLevel, PageAddress)` |
| **`FNextVirtualShadowMapData`** | `4 × uint32`（`16 B/VSM`） | `Flags`（`KEEP_PAGE \| ID_VALID`）、`NextVirtualShadowMapId`、`int2 PageAddressOffset`（跨帧映射与 Clipmap 平移增量） |
| **`OutPageReceiverMasks`** | 每页 `8 × 8` 位图（`4 × 16 bit`） | `VSM_RECEIVER_MASK_SIZE = 8`，标记页内哪些 $16 \times 16$ 纹素子块真实覆盖了屏幕表面，动态/非静态光栅直接剪枝空子块投射物 |
| **`FViewData::InstanceState`** | 每实例 `2 bit` 持久化位向量 | Bit 0：`CacheAsDynamic`；Bit 1：`IsTracked`；跟踪实例连续无失效帧数（达 `FramesStaticThreshold = 100` 转入静态缓存） |

---

## 3. 核心算法原理与数学公式

### 3.1 17 级方向光 Clipmap 环形卷动与局部光足迹公式

1. **方向光 17 级 Clipmap**（`VirtualShadowMapClipmap.cpp`、`VirtualShadowMapProjectionCommon.ush`）：
   默认覆盖 `FirstLevel = 6` 至 `LastLevel = 22` 共 **17 级**，第 $L$ 级世界覆盖半径 $R(L) = 2^{L+1}$，深度范围缩放 `ZRangeScale = 1000.0`。每级原点按 `128 / 4 = 32` 页粒度对齐步进，平移增量写入 `FNextVirtualShadowMapData::PageAddressOffset`，在页表与物理页继承时执行**环形卷动（Toroidal Page Scrolling）**，使相机漫游时视野内已缓存物理页保持 100% 地址连续复用、仅对新卷入边缘条带执行失效分配。
   全局分辨率偏置与像素采样层级计算为：

$$\text{LodScale} = \frac{0.5}{\text{ProjScale}_X} \cdot \frac{16384}{W_{\text{viewport}}}, \qquad \text{ResolutionLodBias} = \max\!\big(0,\; \text{BaseBias} + \log_2(\text{LodScale}) + \text{LightBias}\big)$$

$$L_{\text{clip}} = \frac{1}{2}\log_2\!\big(\|\mathbf{P} - \mathbf{O}_{\text{clip}}\|^2\big) + \text{DOFBias} + \text{ResolutionLodBias}$$

   其中 `DOFBias`（受 `r.Shadow.Virtual.MaxDOFResolutionBias = 1.0` 控制）自动降低景深散焦区的 VSM 页分辨率需求以节省页池容量。

2. **局部光（聚光 / 6 面点光）Mip 足迹选择**（`VirtualShadowMapProjectionCommon.ush`、`VirtualShadowMapDefinitions.h`）：
   将相机像素在世界空间的投影半径 $r_{\text{world}} = \text{DepthScale} / \min(W_{\text{view}} s_x,\; H_{\text{view}} s_y)$ 经 `ShadowViewToClipMatrix` 变换至阴影裁剪空间，求纹素足迹并选定目标 Mip（`GetMipLevelLocal`）：

$$\text{Footprint} = \left|\frac{r_{\text{clip},x}}{r_{\text{clip},w}}\right| \cdot 2 \cdot 16384, \qquad m_{\text{local}} = \text{clamp}\!\big(\lfloor \log_2(\text{Footprint}) + \text{ShadowBias} + \text{GlobalBias} \rfloor,\; 0,\; 7\big)$$

### 3.2 SMRT（阴影贴图光线追踪）：二次步进回溯与斜率深度外推

在 `VirtualShadowMapSMRTTemplate.ush` 与 `VirtualShadowMapProjection{Directional,Spot}.ush` 中，SMRT 沿接收点向光源面采样圆盘（`UniformSampleDiskConcentric * Light.SourceRadius`）发射 `RayCount` 条抖动光线（默认方向光与局部光均为 `7` 条，每条 `SamplesPerRay = 8` 步）：

1. **射线长度截断**：方向光射程按相机距离缩放 $L_{\text{ray}} = \text{SMRTRayLengthScale} \cdot \|\mathbf{P} - \mathbf{O}_{\text{view}}\|$（默认 `1.5`）；局部光按光线与入射方向夹角 $\theta$ 截断为 $0.75 \cdot \operatorname{saturate}\!\left(\frac{1.5}{\cos\theta + \cot(\alpha_{\max})\sin\theta}\right)$（默认 $\alpha_{\max} = 0.03\text{ rad}$）。
2. **从远到近（Back-to-Front）二次分布步进**：执行 $N + 1$ 步（$i = 0 \dots N$），将采样点密集汇聚于接收面附近以精准捕捉薄壁接触阴影并抑制近场自遮挡：

$$t_i = \begin{cases} 0, & i = N \\[4pt] \left(1 - \dfrac{i + 1 - \text{StepOffset}}{N}\right)^2, & 0 \le i < N \end{cases}$$

3. **斜率深度外推（防遮挡物背面空洞穿漏）**：
   设参考深度容差 $\tau = 1.05\,|\Delta z_{\text{ref}}|$。当某步采样深度 $z_{\text{sample}}$ 显著落在参考深度后方（$z_{\text{sample}} - z_{\text{ref}} > \tau$），表明阴影图已被更靠前物体遮挡、光线正穿过前景遮挡物背后的“深度空洞”，此时停止直接采信空洞深度，改用上一次有效斜率线性外推连续遮挡表面；否则刷新受 `ExtrapolateMaxSlope`（局部 `0.05` / 方向 `5.0`）钳制的深度斜率与历史记录：

$$z_{\text{cmp}} = \begin{cases} s_{\text{slope}}\cdot \text{DepthSlope}\cdot (t_i - t_{\text{hist}}) + z_{\text{hist}}, & z_{\text{sample}} - z_{\text{ref}} > \tau \\ z_{\text{sample}}, & \text{otherwise} \end{cases}$$

$$\text{DepthSlope} = \text{clamp}\!\left(\frac{z_{\text{sample}} - z_{\text{hist}}}{t_i - t_{\text{hist}}},\; -\text{SlopeClamp},\; +\text{SlopeClamp}\right)$$

   命中判定条件为 $\big|(z_{\text{ref}} - z_{\text{cmp}}) + 0.5\,\tau\big| < 0.5\,\tau$，叠加最优法线斜率偏置 $2\max(0, \nabla z_{\text{UV}} \cdot \Delta \mathbf{u})$。若开启 `r.Shadow.Virtual.SMRT.AdaptiveRayCount = 1`，当第 0 条光线全波前未命中（`WaveActiveAllTrue(!bHit)`）或经自适应条数全波前命中（`WaveActiveAllTrue(RayMissCount == 0)`）即触发波前级早退，将全亮/全暗区域开销砍半以上。

### 3.3 Wave-Uniform 单页 PCSS（方向光高速软阴影）

当 `r.Shadow.Virtual.ProjectionMethodDirectional = 1` 时，方向光切换至 `VirtualShadowMapProjectionPCSS.ush`（默认 `8` 样本）：

1. **R4 黄金比例圆盘采样与二次核半径渐缩**：使用四维黄金比例准随机序列有限拒绝采样 `R4DiskSample`（约 95% 命中率）生成均匀单位圆盘偏移；为消除 Clipmap 级联边界半影跳变，最大核半径随小数级平滑倍增 $R_{\max,\text{UV}} = \text{MaxRadiusTexels}\cdot 2^{\operatorname{sat}(L_{\text{clip}} - \lfloor L_{\text{clip}}\rfloor)} / 16384$，并施加平滑二次渐缩函数（令 $r_c = \min(r, 2 R_{\max})$）：

$$\text{TaperPCSSKernelRadius}(r, R_{\max}) = r_c \left(1 - \frac{r_c}{4 R_{\max}}\right)$$

2. **锥形阻挡偏置（Cone-Shaped Blocker Bias）**：在 $1.20\times$ 扩展搜索半径内执行 `TotalSamples / 8` 次加权阻挡采样（首采样复用已解析物理页零页表开销），引入随圆盘半径线性增长的深度门槛彻底杜绝倾斜表面自误判为阻挡物：

$$z_{\text{blocker\_thresh}} = z_{\text{eff}} + \text{BlockerConeDepthScale}\cdot \|\text{SearchDisk}\|$$

3. **波前平均阻挡距离与单页无页表直采快路径**：
   通过 `WaveActiveSum` / `WaveActiveCountBits` 求整条波前的平均遮挡距离 $\bar{d}_{\text{occ}}$ 与一致滤波半径：

$$r_{\text{scaled}} = \max\!\Big(\text{TaperPCSSKernelRadius}\big(\text{clamp}(R_{\text{light}}\cdot \bar{d}_{\text{occ}}\cdot s_{\text{world}\to\text{UV}},\; 0.01 r_0,\; r_0),\; R_{\max,\text{UV}}\big),\; r_{\min,\text{UV}}\Big)$$

   随后检测整条波前是否位于同一 Clipmap 层且每条 Lane 的滤波核包围盒均完全落在 Lane 0 解析出的单一物理页内：

$$\text{bSinglePage} = \text{bClipmapUniform} \land \text{SharedPage.bValid} \land \text{WaveActiveAllTrue}(\text{bThisLaneFits} \land \text{MatchingLevel})$$

   一旦成立，整个 PCF 采样循环完全绕开 `PageTable` 间接查询，直接以物理页基址加位掩码偏移执行 `PhysicalPagePool.Load`，将纹理间接访存减半；最终施加 `Sharpening`（默认 `0.15`）与 `LitEdgePull`（默认 `0.25`）收束半影亮边噪点。

---

## 4. 运行逻辑与执行流

### 4.1 单帧 VSM 页管理、静动分离渲染与阴影投影执行流

1. **帧首失效采集（`FVirtualShadowMapInvalidationSceneUpdater`）**：
   - `PreLightsUpdate` 清理被移除光源的缓存表项；
   - `PreSceneUpdate` 与 `PostSceneUpdate` 分别记录图元删除、移动前旧包围盒与移动后新包围盒以及形变/WPO 图元，汇入 `FInvalidatingPrimitiveCollector`；
   - `PostGPUSceneUpdate` 派发 `VirtualShadowMapCacheGPUInvalidation.usf`，利用上帧 VSM HZB 剔除被完全遮挡的移动物体（`r.Shadow.Virtual.Cache.InvalidateUseHZB = 1`），仅标脏真正可见影响的物理页；动态物体仅标脏 `VSM_FLAG_DYNAMIC_UNCACHED`，持续 `100` 帧未失效的图元平滑升格为静态缓存。
2. **屏幕像素与 Froxel 页标记（`VirtualShadowMapPageMarking.usf`）**：
   - `PruneLightGridCS` 过滤出投射 VSM 的活跃光源（常规全表光源在前，远距单页光源在后）；
   - `GeneratePageFlagsFromPixels` 扫描当帧 `SceneDepth`（含 SingleLayerWater 与 HairStrands），可选叠加 `MarkPageFroxel`（体积雾 Froxel），写 `OutPageRequestFlags` 并原子置位每页 $8 \times 8$ `OutPageReceiverMasks`。
3. **GPU 物理页 LRU 管理与页表传播（`VirtualShadowMapPhysicalPageManagement.usf` + `PageManagement.usf`）**：
   - `UpdatePhysicalPageAddresses` 应用 `FNextVirtualShadowMapData::PageAddressOffset` 环形继承前帧物理页并合并当帧失效标记（含受 `DeferredInvalidationBudget` 限流的 Nanite LOD 变化延迟失效）；
   - `UpdatePhysicalPages` 维护 4 条 GPU 物理页队列（`LRU`、`AVAILABLE`、`EMPTY`、`REQUESTED`），按 LRU 顺序（`r.Shadow.Virtual.Cache.AllocateViaLRU = 1`）将空闲或最久未用页分配给新请求，若池负载超过 `MaxPagePoolLoadFactor = 0.85` 则自动抬升全局 `GlobalResolutionLodBias` 防溢出；
   - `PropagateMappedMips` 向下填充未分配细页的 `LODOffset` 回退指针，并清空待重绘物理页。
4. **多视图紧缩、Nanite 窗口化光栅与非 Nanite 阴影绘制**：
   - `VirtualShadowMapCompactViews.usf` 将活跃 Clipmap/Mip 紧缩为每组 $\le 48$ 个视图的批处理组，复用 `FSceneCulling` 空间哈希块执行多视图共享粗剔除；
   - `Nanite` 以 `VIRTUAL_TEXTURE_TARGET = 1` 运行（静态投射物查静态 HZB 且关闭接收者掩码确保整页静态几何完整可复用；动态投射物查合并 HZB 并开启 $8 \times 8$ 接收者掩码剔除），将跨页簇切分为 $4 \times 4$ 页窗口化 `FVisibleCluster`（SW 光栅启用 $8 \times 8$ 延迟页表缓存）直接 `InterlockedMax` 原子写入动态或静态物理切片；非 Nanite 实例走 `VirtualShadowMapBuildPerPageDrawCommands.usf` 逐页间接绘制。
5. **静动合并、VSM HZB 构建与投影着色**：
   - 仅对本帧有动态绘制或失效的页执行静态切片到动态 Slice 0 的合并（`MergeStaticPhysicalPages`），随后重建 VSM 物理页 HZB（供下帧剔除与失效过滤使用）；
   - `VirtualShadowMapProjection.usf`（可选 AsyncCompute 或 `ProjectionResolutionScale < 1` 降分辨率）执行方向光 SMRT / Wave-Uniform 单页 PCSS，以及局部光 One-Pass Projection（每像素打包最多 16 盏局部光阴影因子），最后输出供 `RenderLights`、`MegaLights`（`MegaLightsVSMTracing.usf`）与 `VolumetricFog` 消费。

```mermaid
flowchart TD
  UPD["SceneUpdater (Pre/PostSceneUpdate -> FInvalidatingPrimitiveCollector -> GPU HZB 过滤失效)"] --> INIT["VSM Array Init (17 级 Clipmap 环形平移 + 局部/远距单页光源分配)"]
  DEPTH["Main SceneDepth / SLW / Hair / Froxel"] --> MARK["PageMarking: PruneLightGrid + GeneratePageFlags + 8x8 ReceiverMasks"]
  INIT --> MARK
  MARK --> PMGT["PhysicalPageManagement: 地址继承 + 4 队列 LRU 分配 + PropagateMappedMips + Clear"]
  PMGT --> COMP["CompactViews (最多 48 视图组) + SceneCulling 空间哈希多视图共享粗剔除"]
  COMP --> NRAST["Nanite VSM 光栅 (4x4 页窗口 / 8x8 SW 页表缓存 / 静动分离切片 + 接收者掩码)"]
  COMP --> NNR["Non-Nanite VSM (PerPageDrawCommands 间接绘制)"]
  NRAST --> MERGE["MergeStaticPhysicalPages (静态切片合并入 Slice 0) + Build VSM HZB"]
  NNR --> MERGE
  MERGE --> PROJ["VSM Projection: 方向光 SMRT (二次步长+斜率外推) 或 Wave-Uniform 单页 PCSS + 局部光 OPP"]
  PROJ --> CONS["RenderLights / MegaLights (VSM 级联首层追踪) / VolumetricFog"]
  MERGE -. "持久化 PhysicalPagePool / StaticHZB / PrevBuffers 供下帧复用" .-> UPD
```

### 4.2 静/动态物理页缓存状态机

```mermaid
stateDiagram-v2
  [*] --> EmptyPool : 物理页槽初始为空 (EMPTY 队列)
  EmptyPool --> DynamicUncached : 新页被屏幕标记 -> LRU 队列分配物理槽
  DynamicUncached --> StaticAndDynamicCached : 渲染静态几何至 StaticSlice + 动态几何至 DynamicSlice -> 合并至 Slice 0
  StaticAndDynamicCached --> StaticAndDynamicCached : 下帧继续命中且无失效 (零重绘, 仅刷新 LastRequestedFrame)
  StaticAndDynamicCached --> DynamicInvalidated : 动态物体移动 / WPO 变形 (仅置 DYNAMIC_UNCACHED, 静态切片原封不动)
  DynamicInvalidated --> StaticAndDynamicCached : 仅重绘动态几何 + 快速合并 StaticSlice -> Slice 0
  StaticAndDynamicCached --> StaticInvalidated : 静态物体增删 / 光源旋转 / Nanite LOD 延迟失效预算命中
  StaticInvalidated --> StaticAndDynamicCached : 重绘 StaticSlice (关闭 ReceiverMask 保证整页完整) + 合并
  StaticAndDynamicCached --> EvictedToLRU : 超过 MaxPageAge 或池满按 LRU 回收 -> 退回 AVAILABLE 队列
  EvictedToLRU --> DynamicUncached : 重新分配给新虚拟页
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖关系

`Virtual Shadow Maps` 作为 `Renderer` 的核心内建阴影模块，复用 `Engine` 场景/光源代理、`RenderCore` RDG 与 `RHI` Reserved Resource 物理池：

| 宿主模块 | 依赖类别 | 真实依赖模块（核验自 `.Build.cs`） |
| :--- | :--- | :--- |
| **`Renderer`**（VSM 宿主模块） | `PublicDependencyModuleNames` | `Core`, `Engine` |
| **`Renderer`** | `PrivateDependencyModuleNames` | `TargetPlatform`, `GeometryCore`, `NaniteUtilities`, `CoreUObject`, `ApplicationCore`, `RenderCore`, `ImageWriteQueue`, `RHI`, `MaterialShaderQualitySettings`, `StateStream`, `TraceLog` |

### 5.2 上下游数据契约与跨线程/队列边界

- **Game Thread → Render Thread 失效契约**：
  - 物体移动、增删、隐藏/显隐切换或光源方向/范围变化时，GT 将变更提交至 `FScene` 变更集（`FScenePreUpdateChangeSet` / `FScenePostUpdateChangeSet` / `FLightSceneChangeSet`）；`FVirtualShadowMapInvalidationSceneUpdater` 在 RT 的 `GPUScene` 更新前后同步拦截，无需业务代码手工管理阴影脏标记；
  - 针对持续运动后静止的物体，系统自动记录 `LastPrimitiveInvalidatedFrame`，静止满 `100` 帧（`FramesStaticThreshold`）自动迁回静态缓存，消除永久动态污染。
- **跨渲染子系统 RDG 同步边界**：
  - **强前置依赖**：页标记阶段强依赖主视图 `NaniteDepthExport` 与非 Nanite PrePass/BasePass 产出的 `SceneDepth`（及 `SingleLayerWater`、`HairStrands`）；
  - **并行重叠窗口**：VSM 阴影光栅化可与 `Substrate` 8×8 Tile 分类（`r.Substrate.AsyncClassification = 1`）在 Graphics / AsyncCompute 双队列并发重叠；VSM 投影亦支持通过 `r.Shadow.Virtual.AsyncProjection = 1` 切入 AsyncCompute 队列；
  - **多消费者只读契约**：静/动合并并重建 VSM HZB 后，`PhysicalPagePool` 与 `PageTable` 经 RDG 转为 `SRV` 只读状态，同时服务于常规 `RenderLights`、`MegaLights`（`MegaLightsVSMTracing.usf` 作为 VSM → HZB → HWRT 级联追踪首层）以及 `VolumetricFog` 光照散射；
  - **跨帧持久化**：帧尾 `ExtractFrameData` 将 `PhysicalPagePool`、`HZBPhysicalPagePoolArray`、`PhysicalPageMetaData` 与 `PrevBuffers` 提取注册为跨帧持久化 RDG 池化资源（若为临时缩略图渲染等 `bAllowPersistentData = false` 场景则安全丢弃）。
- **NRE 引擎对标参考**：对应本引擎虚拟阴影与软阴影过滤模块 [`render-shadow`](../../modules/render-shadow.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 速查（默认值核验自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程语义 |
| :--- | :---: | :--- | :--- |
| `r.Shadow.Virtual.Enable` | `0`（项目设置开启为 `1`） | `VirtualShadowMapArray.cpp:178` | 全局启用 Virtual Shadow Maps 主开关 |
| `r.Shadow.Virtual.MaxPhysicalPages` | `2048` | `VirtualShadowMapArray.cpp:210` | 物理页池最大 128×128 页数（每页 64 KB uint32 深度，2048 页约 128 MB/切片） |
| `r.Shadow.Virtual.AllocatePagePoolAsReservedResource` | `1` | `VirtualShadowMapCacheManager.cpp:151` | 以虚拟保留资源（Reserved Resource）分页映射物理页池降低大块显存碎片 |
| `r.Shadow.Virtual.Cache` / `InvalidateUseHZB` | `1` / `1` | `VirtualShadowMapCacheManager.cpp:99-110` | 开启跨帧阴影页缓存及基于 HZB 遮挡测试的失效过滤 |
| `r.Shadow.Virtual.Cache.FramesStaticThreshold` | `100` | `VirtualShadowMapCacheManager.cpp:144` | 物体连续无失效 100 帧后由动态缓存自动升格为静态缓存 |
| `r.Shadow.Virtual.Cache.AllocateViaLRU` | `1` | `VirtualShadowMapArray.cpp:578` | 启用 GPU 4 队列严格 LRU 物理页淘汰分配 |
| `r.Shadow.Virtual.DynamicRes.MaxPagePoolLoadFactor` | `0.85` | `VirtualShadowMapCacheManager.cpp:185` | 页池占用超 85% 时自动抬升全局 LOD Bias（上限 `MaxResolutionLodBias = 2.0`） |
| `r.Shadow.Virtual.DeferredInvalidationBudget` | `-1`（不限） | `VirtualShadowMapArray.cpp:122` | 限流每帧消费 Nanite LOD 变化触发的静态延迟失效页数 |
| `r.Shadow.Virtual.Clipmap.FirstLevel` / `LastLevel` | `6` / `22` | `VirtualShadowMapClipmap.cpp:58-69` | 17 级方向光 Clipmap 起始与终止级（半径 $2^{L+1}$，`ZRangeScale = 1000.0`） |
| `r.Shadow.Virtual.MarkCoarsePagesDirectional` | `2` | `VirtualShadowMapClipmap.cpp:143` | 性能模式：标记粗级页（15..18 与末级）但抑制粗级页上的动态失效 |
| `r.Shadow.Virtual.OnePassProjection.MaxLightsPerPixel` | `16` | `VirtualShadowMapArray.cpp:533` | One-Pass 投影每像素支持全过滤局部光上限（64 bpp） |
| `r.Shadow.Virtual.ProjectionMethodDirectional` | `0` | `VirtualShadowMapProjection.cpp:118` | 方向光投影算法：`0` = SMRT（默认高品质），`1` = Wave-Uniform 单页 PCSS（高速） |
| `r.Shadow.Virtual.SMRT.RayCountDirectional` / `Local` | `7` / `7` | `VirtualShadowMapArray.cpp:733, 780` | SMRT 方向光与局部光每像素射线数（每射线默认 `SamplesPerRay = 8` 步） |
| `r.Shadow.Virtual.SMRT.AdaptiveRayCount` | `1` | `VirtualShadowMapArray.cpp:726` | 启用波前级自适应早退减少全亮/全暗区域射线数 |
| `r.Shadow.Virtual.SMRT.ExtrapolateMaxSlopeDirectional` / `Local` | `5.0` / `0.05` | `VirtualShadowMapArray.cpp:756, 794` | SMRT 遮挡物后方斜率深度外推钳制上限 |
| `r.Shadow.Virtual.PCSS.SampleCountDirectional` / `MinRadiusTexels` / `MaxRadiusTexels` | `8` / `2.0` / `16.0` | `VirtualShadowMapProjection.cpp:145-180` | 方向光 PCSS 样本数与纹素滤波核半径上下限（`BlockerConeBias = 0.25`, `Sharpening = 0.15`） |
| `r.Shadow.Virtual.ProjectionResolutionScale` | `1.0` | `VirtualShadowMapProjection.cpp:109` | 阴影投影分辨率缩放（`< 1.0` 时自动启用深度感知双边上采样合成） |

### 6.2 关键编译宏与特性开关

- `VSM_PAGE_SIZE = 128` / `VSM_LEVEL0_DIM_PAGES_XY = 128` / `VSM_MAX_MIP_LEVELS = 8` / `VSM_VIRTUAL_MAX_RESOLUTION_XY = 16384`
- `VSM_MAX_SINGLE_PAGE_SHADOW_MAPS = 8192` / `VSM_MAX_VIEWS_PER_GROUP = 48` / `VSM_RASTER_WINDOW_PAGES = 4` / `VSM_RECEIVER_MASK_SIZE = 8`
- 投影排列宏：`DIRECTIONAL_LIGHT`、`ONE_PASS_PROJECTION`、`HAS_HAIR_STRANDS`、`SMRT_EXTRAPOLATE_SLOPE`、`USE_TILE_LIST`、`FIRST_PERSON_SHADOW`、`PREFILTERED_DISTANT_CLIPMAP`。

### 6.3 源码核实索引

- 共享定义：`[UE5.10] Engine/Shaders/Shared/VirtualShadowMapDefinitions.h`
- C++ 核心管理与投影：`[UE5.10] Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/{VirtualShadowMapArray.{h,cpp},VirtualShadowMapClipmap.{h,cpp},VirtualShadowMapCacheManager.{h,cpp},VirtualShadowMapProjection.{h,cpp}}`
- 核心 HLSL 管线：`[UE5.10] Engine/Shaders/Private/VirtualShadowMaps/{VirtualShadowMapPageAccessCommon.ush,VirtualShadowMapPageMarking.usf,VirtualShadowMapPageManagement.usf,VirtualShadowMapPhysicalPageManagement.usf,VirtualShadowMapCacheGPUInvalidation.usf,VirtualShadowMapCompactViews.usf,VirtualShadowMapProjectionCommon.ush,VirtualShadowMapProjectionDirectional.ush,VirtualShadowMapProjectionSpot.ush,VirtualShadowMapSMRTTemplate.ush,VirtualShadowMapProjectionPCSS.ush}`
