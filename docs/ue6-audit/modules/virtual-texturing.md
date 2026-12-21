# `Virtual Texturing` — 流送与运行时虚拟纹理全链路（SVT / RVT / AVT）

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 关联模块：[Nanite](./nanite.md) · [Substrate](./substrate.md) · [RenderCore RDG](./rendercore-rdg.md) · [RHI Core](./rhi-core.md) · NRE 对标：[`engine-assets`](../../modules/engine-assets.md) · [`engine-render-core`](../../modules/engine-render-core.md) · [`render-material`](../../modules/render-material.md)

> **源码基线**：`[UE5.10]` `D:\resource\code\UnrealEngine`（提交 `e9e1a53c0`）。本文全部源码路径、页表与反馈位布局、各向异性 Mip 公式、LRU 堆优先级键及 CVar 默认值均直接核验自 `Renderer/Private/VT/`、`Engine/{Classes,Public,Private}/VT/` 与 `Shaders/Private/{VirtualTextureCommon.ush,GPUFeedbackCompaction.usf,VirtualTextureCompress.usf}`。

---

## 1. 模块定位与核心职责

`Virtual Texturing` 位于 Unreal Engine 渲染主干 **Layer 4（几何、材质与虚拟阴影层）**，以统一的“虚拟页表间接寻址 → 固定容量物理缓存图集池 → 低开销 GPU 反馈哈希紧缩 → 异步 CPU LRU 换页与生产者填充”闭环，将 TB 级纹理资产与程序化地形混合工作集压缩进恒定可控的 GPU 物理显存池中。

该子系统统一承载三种生产模式：
1. **SVT（Streaming Virtual Texturing，流送虚拟纹理）**：针对 UDIM、超大高清贴图及光照贴图（Lightmap VT），按相机屏幕可见纹素按需从磁盘/IoStore 流送压缩块，经后台线程 `FVirtualTextureTranscodeCache` 异步解码/转码并经 `FVirtualTextureUploadCache` 上传至物理图集池，彻底消除未见 Mip 层的显存常驻浪费。
2. **RVT（Runtime Virtual Texturing，运行时虚拟纹理）**：面向大世界地形（Landscape）、道路样条与多层混合贴花，通过 `FRuntimeVirtualTextureProducer` 按需在 GPU 端实时将地形材质光栅化渲染至目标虚拟页，再经 `VirtualTextureCompress.usf` 实时块压缩（BC1 / BC3 / ASTC / ETC2）写入物理缓存，并支持**世界包围盒脏矩形局部失效（Dirty Rect Invalidation）**以及将粗糙低级 Mip 静态烘焙为 SVT 混合拼接（Hybrid RVT + Streaming Low Mips）。
3. **AVT（Adaptive Virtual Texturing，自适应虚拟纹理）**：通过二级页表重定向纹理（`PageTableIndirection`），允许同一虚拟空间在不同局部区域动态扩缩分辨率等级（支持负数 `vLevel` 反馈请求触发局部精细子页表分配），解决超大开放世界地形局部高精度贴花与全局页表显存之间的矛盾。

---

## 2. 代码架构与真实文件布局

### 2.1 目录与真实文件树

```text
[UE5.10] Engine/
├── Source/Runtime/Renderer/Private/VT/          # 渲染器核心 VT 运行时调度、页池、反馈与 RVT 渲染
│   ├── VirtualTextureSystem.{h,cpp}             # FVirtualTextureSystem 全局单例 (BeginUpdate / EndUpdate / FlushCache)
│   ├── VirtualTextureSpace.{h,cpp}              # FVirtualTextureSpace (虚拟页表纹理管理与局部更新)
│   ├── VirtualTexturePhysicalSpace.{h,cpp}      # FVirtualTexturePhysicalSpace (多层物理图集纹理与驻留率 MipBias)
│   ├── TexturePagePool.{h,cpp}                  # FTexturePagePool (LRU 最小二叉堆 FreeHeap、FPageMapping 侵入链表)
│   ├── TexturePageMap.{h,cpp}                   # FTexturePageMap (页表 2D 映射树与 Morton 覆盖查询)
│   ├── TexturePageLocks.{h,cpp}                 # 常驻尾 Mip 锁定引用计数管理
│   ├── VirtualTextureAllocator.{h,cpp}          # 虚拟空间四叉树区间分配器
│   ├── AllocatedVirtualTexture.{h,cpp}          # 逻辑 VT 句柄、Uniform 打包与空间绑定
│   ├── AdaptiveVirtualTexture.{h,cpp}           # 自适应子页表动态扩缩与 PageTableIndirection 更新
│   ├── VirtualTextureFeedback.{h,cpp}           # FVirtualTextureFeedback (8 槽 StagingBuffer + FGPUFence 读回环)
│   ├── VirtualTextureFeedbackBuffer.cpp         # Feedback 描述符提交入口
│   ├── VirtualTextureFeedbackResource.cpp       # FVirtualTextureFeedbackBufferResource (3-Pass GPU 哈希紧缩调度)
│   ├── VirtualTextureProducer.{h,cpp}           # IVirtualTexture 生产者注册表
│   ├── RuntimeVirtualTextureProducer.{h,cpp}    # FRuntimeVirtualTextureProducer / FRuntimeVirtualTextureFinalizer
│   ├── RuntimeVirtualTextureRender.cpp          # RVT 地形/图元按页批次渲染 + GPU 实时块压缩派发
│   ├── RuntimeVirtualTextureSceneProxy.{h,cpp}  # FRuntimeVirtualTextureSceneProxy (Dirty Rects 收集与混合 SVT 低 Mip)
│   ├── RuntimeVirtualTextureSceneExtension.{h,cpp} # 场景级 RVT 扩展集成
│   └── MeshPaintVirtualTextureSceneExtension.{h,cpp} # 网格绘制 VT 扩展
├── Source/Runtime/Engine/
│   ├── Classes/VT/                              # URuntimeVirtualTexture, UVirtualTexture2D, UVirtualTexturePoolConfig 等资产类
│   ├── Public/VT/{RuntimeVirtualTextureEnum.h,VirtualTextureScalability.h}
│   └── Private/VT/                              # SVT 磁盘分块、后台转码与上传缓存
│       ├── UploadingVirtualTexture.{h,cpp}      # FUploadingVirtualTexture (SVT 生产者实现)
│       ├── VirtualTextureChunkManager.{h,cpp}   # SVT 磁盘 Chunk 异步 IO 读取管理
│       ├── VirtualTextureTranscodeCache.{h,cpp} # FVirtualTextureTranscodeCache (Worker 线程 Crunch/Codec 解码)
│       ├── VirtualTextureUploadCache.{h,cpp}    # FVirtualTextureUploadCache (分帧预算纹理上传暂存池)
│       ├── VirtualTextureBuiltData.{h,cpp}      # 离线烘焙的 SVT 分块与 Morton 页偏移表
│       └── VirtualTextureScalability.cpp        # r.VT.MaxUploadsPerFrame / FeedbackFactor / PageFreeThreshold 等 CVar
└── Shaders/Private/
    ├── VirtualTextureCommon.ush                 # 各向异性 Mip、页表解码、物理 UV 变换、水塘抽样反馈写入
    ├── GPUFeedbackCompaction.usf                # 3-Pass GPU 哈希紧缩 (IndirectArgs / BuildHashTable / Compact)
    ├── VirtualTextureCompress.usf               # RVT GPU 实时块压缩 (BC1 / BC3 / ASTC / ETC2)
    ├── VirtualTextureMaterial.{ush,usf}         # RVT 渲染到物理页时的材质输出着色器
    └── VisualizeVirtualTexture.usf              # 页表、驻留率与边框调试可视化
```

### 2.2 核心源码模块职责速查

| 源码文件 | 关键类 / 函数 | 核心工程职责 |
| :--- | :--- | :--- |
| `[UE5.10]` `VirtualTextureCommon.ush` | `MipLevelAniso2D`、`VTComputePhysicalUVs`、`StoreVirtualTextureFeedback` | 材质采样期计算各向异性 Mip、页表查表与物理 UV 变换、像素级 LCG 水塘抽样写入反馈 UAV |
| `[UE5.10]` `VirtualTextureFeedbackResource.cpp` | `FVirtualTextureFeedbackBufferResource::Begin` / `End` | 分配原始反馈 UAV，在帧尾调度 `GPUFeedbackCompaction.usf` 3-Pass 哈希紧缩去重 |
| `[UE5.10]` `VirtualTextureFeedback.cpp` | `FVirtualTextureFeedback::TransferGPUToCPU`、`Map` | 管理 8 槽 `FStagingBufferRHIRef` + `FFeedbackGPUFencePool` 环形队列，实现零 GPU 停顿异步读回 |
| `[UE5.10]` `TexturePagePool.{h,cpp}` | `FTexturePagePool::Alloc`、`UpdateUsage`、`FindNearestPageAddress` | 维护物理页池状态、`(Frame << 4) + vLevel` 最小二叉堆淘汰、Morton 祖先回退与映射侵入链表 |
| `[UE5.10]` `VirtualTexturePhysicalSpace.{h,cpp}` | `FVirtualTexturePhysicalSpace`、`UpdateResidencyTracking` | 托管多层物理缓存图集纹理（最多 `VIRTUALTEXTURE_SPACE_MAXLAYERS` 层）及超载自适应 MipBias |
| `[UE5.10]` `VirtualTextureTranscodeCache.{h,cpp}` | `FVirtualTextureTranscodeCache::SubmitTask` | SVT 后台 Worker 异步解码/转码压缩页并衔接 `FVirtualTextureUploadCache` 上传 |
| `[UE5.10]` `RuntimeVirtualTextureSceneProxy.cpp` | `FRuntimeVirtualTextureSceneProxy::Dirty`、`FlushDirtyPages` | 将动态物体/地形修改的世界包围盒投影至 RVT 纹素脏矩形并触发精准局部失效重绘 |

### 2.3 核心结构体、页表与反馈精确位布局

1. **页表项（Page Table Entry，`Texture2D<uint4>`）精确位布局**（核验自 `[UE5.10]` `VirtualTextureCommon.ush`、`VirtualTexturePhysicalSpace.h`）：
   每个物理缓存层占用页表纹素的一个通道，`(val >> 4) == 0` 表示未映射（对应 `pAddress = 0` 保留哨兵），触发回退颜色 `FallbackValue`。

| 页表格式 | `[3:0]` `vLevel` | `pPageX` 位域 | `pPageY` 位域 | 单物理空间最大页数 |
| :--- | :---: | :---: | :---: | :---: |
| **16-bit 页表项**（`SizeInTiles <= 64`） | 4 bit（实际驻留 Mip 级 `0..15`） | `[9:4]`（6 bit，`0..63`） | `[15:10]`（6 bit，`0..63`） | $64 \times 64 = 4096$ 页 |
| **32-bit 页表项**（大容量物理池） | 4 bit（实际驻留 Mip 级 `0..15`） | `[11:4]`（8 bit，`0..255`） | `[19:12]`（8 bit，`0..255`） | $256 \times 256 = 65536$ 页 |

   - **Adaptive VT 重定向表项（`PageTableIndirection`）**：当请求级 `vLevel < 0` 时查询 `[11:0] XOffset` | `[23:12] YOffset` | `[27:24] MaxLevel`，将坐标重定向至自适应精细子页表并按差值重缩放 UV 导数。

2. **GPU 32-bit 反馈请求包位布局**（核验自 `[UE5.10]` `VirtualTextureCommon.ush`）：

| 位区间 | 位宽 | 字段名 | 编码语义 |
| :--- | :---: | :--- | :--- |
| `[31:28]` | 4 bit | `ShiftedPageTableID` | 虚拟纹理空间页表 ID（最多 16 个独立页表） |
| `[27:24]` | 4 bit | `vFeedbackLevel` | `clamp(vLevel + VirtualTextureFeedbackBias, 0, MaxLevel + Bias)`；CPU 减去偏置可辨识负值请求以驱动 AVT 扩容 |
| `[23:12]` | 12 bit | `vPageY` | 虚拟页 Y 坐标（`0..4095`） |
| `[11:0]` | 12 bit | `vPageX` | 虚拟页 X 坐标（`0..4095`） |

3. **CPU `FTexturePagePool` 关键数据结构**（核验自 `[UE5.10]` `TexturePagePool.h`、`VirtualTextureTranscodeCache.h`）：

| 结构体 | 大小 / 字段打包 | 用途与工程设计 |
| :--- | :--- | :--- |
| **`FPageEntry`** | `uint64`（8 B） | `PackedProducerHandle (32b)` \| `Local_vAddress (24b, 2D Morton 编码)` \| `Local_vLevel (4b)` \| `GroupIndex (4b)` |
| **`FPageMapping`** | `3 × uint32`（12 B） | `vAddress(24b)\|vLogSize(4b)\|MaxLevel(4b)`、`NextIndex(24b)\|SpaceID(8b)`、`PrevIndex(24b)\|PageTableLayerIndex(8b)`；每物理页维护侵入式双向映射链表 |
| **`FreeHeap`** | `FBinaryHeap<uint32, uint16>` | 索引为 16-bit `pAddress`（保留 `0` 为未映射哨兵），键为 32-bit `(Frame << 4) + (Local_vLevel & 0xF)`；锁定页（常驻尾 Mip）移出堆外 |
| **`FVTTranscodeKey`** | `uint64 + uint16` | `ProducerID(32b)\|vAddress(24b)\|vLevel(4b)\|LayerMask(4b)` + 16-bit Hash，用于 SVT 后台转码任务去重 |

---

## 3. 核心算法原理与数学公式

### 3.1 各向异性 Mip 级计算与随机单抽三线性滤波

设虚拟纹理尺寸以页为单位为 $\mathbf{S}_{\text{pages}}$，像素屏幕空间 UV 偏导数（由硬件 `ddx`/`ddy` 或 Nanite 解析偏导提供）变换至虚拟页空间：

$$\mathbf{d}_x = \frac{\partial \mathbf{u}}{\partial x} \odot \mathbf{S}_{\text{pages}}, \qquad \mathbf{d}_y = \frac{\partial \mathbf{u}}{\partial y} \odot \mathbf{S}_{\text{pages}}, \qquad p_x = \|\mathbf{d}_x\|^2, \quad p_y = \|\mathbf{d}_y\|^2$$

在 `VirtualTextureCommon.ush` 中，VT 默认启用各向异性 Mip 选择（`MipLevelAniso2D`，各向同性退化为 $\lambda_{\text{iso}} = \frac{1}{2}\log_2\max(p_x, p_y)$）：

$$\lambda_{\min} = \frac{1}{2}\log_2\min(p_x, p_y), \qquad \lambda_{\max} = \frac{1}{2}\log_2\max(p_x, p_y)$$

$$\lambda = \lambda_{\max} - \min\!\big(\lambda_{\max} - \lambda_{\min},\; \text{MaxAnisoLog2}\big)$$

最终查表整数页级 $L$ 为：

$$L = \left\lfloor \lambda + \text{MipBias} + \text{GlobalMipBias} + \eta \right\rfloor + \text{vPageTableMipBias}$$

其中 $\eta$ 区分两种三线性滤波策略：
- **随机单抽三线性（桌面/主机默认高性能路径）**：$\eta = \text{InterleavedGradientNoise}(\text{SvPosition}_{xy}, \text{StateFrameIndexMod8}) \in [0, 1)$，利用下游 TSR 时域重建平滑抖动，每像素仅需 **1 次页表读取 + 1 次物理缓存采样**即可实现无接缝三线性效果。
- **手动双抽三线性（`VIRTUAL_TEXTURE_MANUAL_TRILINEAR_FILTERING`，无 TAA 移动端路径）**：$\eta = 0$，同时读取 $L$ 与 $L+1$ 两级页表并按小数部分线性插值，奇偶帧轮替提交两级反馈。

### 3.2 物理图集 UV、Border 填充与各向异性导数映射

读取页表获得该虚拟区域实际驻留级别 `vLevel`（若请求级尚未加载，页表已由祖先回退指向更粗的驻留级 `vLevel >= L`）及物理页坐标 $(pPageX, pPageY)$。由于物理缓存将不同虚拟页紧密打包于同一张 2D 图集纹理，硬件双线性或最大 $8\times$ 各向异性采样器若直接跨页边界采样会产生严重的跨页颜色渗漏（Atlas Bleeding）。因此每个物理页四周均烘焙/渲染了宽度为 $\text{vPageBorderSize}$ 的冗余像素边框（典型如 $128 \times 128$ 逻辑页配 $4\text{ px}$ 边框构成 $136 \times 136$ 物理瓦片）。

`VTComputePhysicalUVs` 执行如下无损坐标与导数重映射：

$$\text{UVScale} = \frac{4096 \gg \text{vLevel}}{4096.0} = 2^{-\text{vLevel}}$$

$$\mathbf{pUV} = (pPageX, pPageY)\cdot \text{pPageSize} + \operatorname{frac}(\mathbf{vUV}\cdot \text{UVScale})\cdot \text{vPageSize} + \text{vPageBorderSize}$$

$$\mathbf{dUV}'_{dx} = \mathbf{dUV}_{dx} \cdot (\text{UVScale} \cdot \text{vPageSize}), \qquad \mathbf{dUV}'_{dy} = \mathbf{dUV}_{dy} \cdot (\text{UVScale} \cdot \text{vPageSize})$$

启用各向异性过滤时调用 `Physical.SampleGrad(Sampler, pUV, dUV'dx, dUV'dy)`（否则 `SampleLevel(..., 0)`），依靠物理边框纹素与缩放后的梯度保证硬件滤波器完全收敛于当前物理页内部。

### 3.3 LCG 水塘抽样、3-Pass GPU 哈希紧缩与防抖动 LRU 淘汰键

1. **像素端稀疏抽样与水塘抽样（`VirtualTextureCommon.ush`）**：
   - 屏幕按反馈缩放因子 $F = \text{NextPow2}(\text{r.vt.FeedbackFactor})$（默认 `16`，即每 $16 \times 16$ 像素瓦片每帧仅允许 1 个像素写入反馈）按帧抖动选中代表像素（`PixelTileIndex == FeedbackJitterOffset`），将原始写入量缩减至全分辨率的 $1/256$。
   - 若单像素采样多张 VT（如多层 Substrate 材质），采用 LCG 伪随机水塘抽样（$r \leftarrow 1664525\,r + 1013904223$，第 $k$ 次请求以 $1/k$ 概率覆盖当前槽），确保每代表像素至多发出 1 次全局原子写 `InterlockedAdd(OutputBuffer[0], 1)`。

2. **3-Pass GPU 哈希表反馈紧缩（`GPUFeedbackCompaction.usf`）**：
   设原始反馈缓冲大小为 $N_{\text{raw}}$，紧缩后目标上限 $N_{\text{cmp}} = N_{\text{raw}} / \text{r.vt.FeedbackCompactionFactor}$（默认压缩比 `16`），开放寻址哈希表大小 $M_{\text{hash}} = 2 N_{\text{cmp}}$（装填因子 $\le 0.5$ 保证 $O(1)$ 线性探测期望步长）。三步紧缩将几十万条重复页请求压缩为数千条唯一 `(PageID, Count)` 对：
   - Pass 1（`FBuildFeedbackHashTableIndirectArgsCS`）：读取 `OutputBuffer[0]` 生成精确 Dispatch Indirect 组数；
   - Pass 2（`FBuildFeedbackHashTableCS`）：以 `InterlockedCompareExchange` 插入唯一 `PageID` 并原子累加频次 `HashTableElementCounts`；
   - Pass 3（`FCompactFeedbackHashTableCS`）：将非空桶紧缩写入交错 `uint2(PageID, Count)` 缓冲（索引 0 存储唯一页总数）。

3. **防父先于子抖动的 LRU 淘汰堆键（`TexturePagePool.cpp`）**：
   物理页 $p$ 在 `FreeHeap` 中的 32-bit 最小堆键严格定义为：

$$\text{HeapKey}(p) = (\text{Frame} \ll 4) + (\text{Local\_vLevel} \ \& \ 0\text{xF})$$

   - **高位 `Frame`**：优先淘汰最久未命中的物理页，同时 `AnyFreeAvailable` 强制检查安全窗口 $\big(\text{TopKey} \gg 4\big) + \text{FreeThreshold} < \text{Frame}$（`r.VT.PageFreeThreshold = 15` 帧），防止因 3 帧反馈延迟导致屏幕内活跃页被误驱逐；
   - **低 4 位 `Local_vLevel`**：$0$ 为最精细叶级，数值越大越粗糙。**同帧淘汰时严格先驱逐精细子页、后驱逐粗糙父页**，彻底根除“父页先于子页被淘汰导致整棵子树丢失回退祖先并反复重载”的缓存抖动（Thrashing）；
   - **Morton 祖先回退**：每当页 $p$ 被驱逐或失效，沿着 2D Morton 曲线逐级右移 2 位（$\text{Local\_vAddress} \leftarrow \text{Local\_vAddress} \gg 2$，`Local_vLevel += 1`）在 `PageHash` 中定位最近常驻祖先，并批量更新所有指向该区域的 `FVirtualTextureSpace` 页表纹素。

4. **RVT 世界包围盒脏矩形投影（`RuntimeVirtualTextureSceneProxy.cpp`）**：
   当场景动态贴花或地形高度修改触发 `Dirty(InBounds, Priority)` 时，将包围球 $(\mathbf{C}, R)$ 投影至 RVT 局部正交平面 $(\mathbf{O}, \mathbf{U}, \mathbf{V})$：

$$\mathbf{u}_{\text{center}} = \big((\mathbf{C} - \mathbf{O})\cdot \mathbf{U},\; (\mathbf{C} - \mathbf{O})\cdot \mathbf{V}\big), \qquad r_{\text{UV}} = R \cdot \max\!\left(\frac{1}{s_x}, \frac{1}{s_y}\right)$$

   裁剪至纹素空间矩形并调用 `FlushCache`；在混合 RVT+SVT 模式下，仅失效 `MaxDirtyLevel = TransitionLevel - 1` 以下的运行时动态 Mip，不触动静态烘焙的低级 SVT 尾 Mip；最近 8 帧内使用过的脏页保持映射（`r.VT.RVT.DirtyPagesKeptMappedFrames = 8`）并原地排队重绘，消除先卸载后反馈导致的瞬间闪烁。

---

## 4. 运行逻辑与执行流

### 4.1 跨帧异步反馈、换页与生产闭环

1. **帧首异步读回（`FVirtualTextureSystem::BeginUpdate`）**：检查 8 槽 Staging 环形队列中 `FGPUFence` 已就绪的历史槽位（默认允许 `r.vt.FeedbackLatency = 3` 帧延迟），无阻塞 `Map()` 读取紧缩后的 `(PageID, Count)` 数组，叠加显式预加载请求（`RequestTiles`）与 RVT 脏页重绘请求。
2. **后台任务请求聚合与优先级排序（`r.VT.AsyncPageRequestTask = 1`）**：
   - 将请求按 `(SpaceID, ProducerHandle, vAddress, vLevel)` 去重并按请求频次与优先级排序（`r.VT.SortTileRequestsByPriority = 1`）；
   - 对已驻留物理页调用 `FTexturePagePool::UpdateUsage(Frame, pAddress)` 刷新堆键；对未驻留页计算所需祖先链，并按物理池驻留率动态调整 `ResidencyMipMapBias` 防止超载。
3. **生产者异步准备（SVT vs RVT 双分支）**：
   - **SVT 路径**：受 `r.VT.MaxUploadsPerFrame.Streaming = 32` 预算约束，通过 `FVirtualTextureChunkManager` 异步读取磁盘/IoStore 压缩块，提交后台 Worker 任务至 `FVirtualTextureTranscodeCache` 解码/转码进 `FVirtualTextureUploadCache` 暂存纹理，就绪后拷贝入物理图集目标瓦片。
   - **RVT 路径**：受 `r.VT.MaxUploadsPerFrame = 2`（编辑器 `32`）与 `r.VT.MaxTilesProducedPerFrame = 32` 约束，将待生成页加入 `FRuntimeVirtualTextureFinalizer::Tiles` 队列；在 `RenderFinalize` 中将同批地形/图元渲染至临时渲染目标，经 `VirtualTextureCompress.usf` 实时 GPU 块压缩后拷贝入多层物理缓存池。
4. **页表批量增量刷新（`FVirtualTextureSystem::EndUpdate`）**：收集所有新增映射与驱逐回退的页表变更矩形，采用带掩码四边形（`r.VT.MaskedPageTableUpdates = 1`）一次性更新 `FVirtualTextureSpace` 页表纹理（以及 AVT 重定向纹理），并在 BasePass 前通过 `FinalizeTextures` 统一转换所有物理图集至只读 SRV 状态。
5. **主渲染采样与帧尾反馈紧缩**：Nanite Compute 着色器与非 Nanite BasePass / 贴花 / 地形统一采样 `PageTable` + 物理图集并稀疏写入全局 `FeedbackBuffer` UAV；帧尾 `EndVirtualTextureFeedback` 派发 3-Pass `GPUFeedbackCompaction.usf` 并异步拷贝至下一个 Staging 环槽位，同时写入 `FGPUFence` 闭合跨帧环路。

```mermaid
sequenceDiagram
  autonumber
  participant RT as Render Thread (FVirtualTextureSystem)
  participant WT as Worker Threads (AsyncTask / Transcode / IO)
  participant GPU as GPU (Graphics / Compute)
  RT->>RT: BeginUpdate: 轮询 8 槽 Staging Ring Fence 并无阻塞 Map() 3 帧前紧缩反馈
  RT->>WT: 派发 AsyncPageRequestTask (请求去重、优先级排序、LRU 淘汰评估)
  WT-->>RT: 汇总待生产页清单 (SVT 请求 + RVT 脏页/缺页 + AVT 扩容)
  par SVT 异步流送转码
    RT->>WT: ChunkManager 异步读盘 -> TranscodeCache 解码 -> UploadCache 暂存
  and RVT 实时渲染压缩
    RT->>GPU: RuntimeVirtualTextureFinalizer 按页光栅地形/贴花 -> VirtualTextureCompress 块压缩
  end
  RT->>GPU: EndUpdate: 拷贝新瓦片至 PhysicalSpace 图集 + 掩码更新 PageTable + 转换至 SRV
  GPU->>GPU: NaniteShade / BasePass: 各向异性 Mip -> PageTable -> SampleGrad(物理图集) + 水塘抽样写 Feedback UAV
  GPU->>GPU: EndFeedback: 3-Pass GPUFeedbackCompaction (IndirectArgs -> HashTable -> Compact)
  GPU-->>RT: Copy 至 Staging Ring 下一槽位 + WriteGPUFence (3 帧后消费)
```

### 4.2 物理页生命周期与淘汰回退状态机

```mermaid
stateDiagram-v2
  [*] --> FreeInHeap : 初始化 (pAddress = 0 保留未映射哨兵, 其余入 FreeHeap)
  FreeInHeap --> PendingProduce : Alloc() 弹出最小 Frame*16+vLevel 页槽 (页龄超过 FreeThreshold)
  PendingProduce --> MappedResident : SVT 上传完成 OR RVT 渲染压缩完成, MapPage 写入 PageTable
  MappedResident --> MappedResident : 反馈命中, UpdateUsage 刷新 Frame 高位
  MappedResident --> LockedResident : 常驻尾 Mip Lock() 移出 FreeHeap 永不淘汰
  LockedResident --> MappedResident : Unlock() 重新入堆
  MappedResident --> DirtyUpdating : RVT DirtyRect 命中且页龄不超过 8 帧 (保持映射防闪烁, 原地重绘)
  DirtyUpdating --> MappedResident : 新帧 RVT 重绘并覆写物理瓦片
  MappedResident --> Evicting : 池满被 LRU 驱逐 OR RVT 超龄脏页失效 (严格先细后粗)
  Evicting --> FreeInHeap : 沿 Morton 祖先链右移 2 位定位常驻祖先重写 PageTable 并释放页槽
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖关系

`Virtual Texturing` 跨 `Engine`（资产类、SVT 块管理、转码/上传缓存与可扩展性策略）与 `Renderer`（全局 `FVirtualTextureSystem`、物理空间、GPU 紧缩与 RVT 渲染）两大核心运行时模块：

| 宿主模块 | 依赖类别 | 真实依赖模块（核验自 `.Build.cs`） |
| :--- | :--- | :--- |
| **`Engine`**（SVT / 资产 / 转码缓存） | `Public` / `Private` | Public：`Core`, `CoreUObject`, `ImageCore`, `RenderCore`, `RHI`, `PakFile`, `IoStoreOnDemandCore`；Private：`Landscape`, `DerivedDataCache`, `TextureCompressor`, `Zen`, `TraceLog` |
| **`Renderer`**（VT 系统 / RVT / 反馈紧缩） | `Public` / `Private` | Public：`Core`, `Engine`；Private：`CoreUObject`, `RenderCore`, `RHI`, `MaterialShaderQualitySettings`, `StateStream`, `TraceLog` |
| **`Landscape`**（RVT 主要上游生产者） | `PrivateDependencyModuleNames` | `Core`, `CoreUObject`, `Engine`, `RenderCore`, `ImageCore`, `RHI`, `Renderer`, `Foliage`, `GeometryCore`, `TraceLog` |

### 5.2 上下游数据契约与跨线程/队列边界

- **Game Thread → Render Thread**：
  - 资产加载、地形修改或动态贴花移动时，Game Thread 通过 `URuntimeVirtualTextureComponent` / `FRuntimeVirtualTextureSceneProxy::Dirty` 异步入队渲染命令，将世界包围盒脏矩形与优先级传递至 RT 的 `FVirtualTextureSystem::FlushCache`；
  - `WorldPartition` 与 `HLOD` 流送前可调用 `RequestPreload` / `RequestTiles` 提前 5 帧预热可见区域 VT 瓦片，消除镜头切入瞬间模糊。
- **Render Thread ↔ Background Worker Threads**：
  - `r.VT.AsyncPageRequestTask = 1` 将反馈解析与页面调度解耦至 Worker 线程；SVT 的磁盘异步 IO（IoStore / `IBulkDataIORequest`）与块解码（`FVirtualTextureTranscodeCache`）完全在后台 Worker 线程完成，仅在目标页数据就绪后由 RT 触发 `FVirtualTextureUploadCache` 拷贝至 GPU。
- **Render Thread ↔ RHI / GPU Sync 边界**：
  - 反馈读回经 `FVirtualTextureFeedback` 8 槽 `FStagingBufferRHIRef` 与 `FGPUFenceRHIRef` 与底层 Vulkan/D3D12 Interrupt 线程解耦，绝不阻塞等待当帧 GPU 完成；
  - `FVirtualTextureSystem::BeginUpdate` / `EndUpdate` 必须在当帧 `Nanite` 着色与 `BasePass` 之前将所有页表与物理缓存池转换为 `ERHIAccess::SRVMask`；而帧尾 `FeedbackBuffer` 须用 `BeginUAVOverlap` / `EndUAVOverlap` 允许全帧 BasePass / Nanite / Decal / Translucency 并发原子写入而不触发无谓 UAV 屏障。
- **NRE 引擎对标参考**：对应本引擎纹理资产与流送管理 [`engine-assets`](../../modules/engine-assets.md)、渲染核心页池/缓冲抽象 [`engine-render-core`](../../modules/engine-render-core.md) 及材质采样管线 [`render-material`](../../modules/render-material.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 速查（默认值核验自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程语义 |
| :--- | :---: | :--- | :--- |
| `r.VT.EnableFeedback` / `EnableFeedback.Produce` | `1` / `1` | `VirtualTextureSystem.cpp:80-91` | 开启 GPU 反馈处理及由反馈触发的按需页加载 |
| `r.VT.FeedbackCompaction` | `1` | `VirtualTextureFeedbackResource.cpp:40` | 开启 3-Pass GPU 哈希表紧缩去重（WebKit 等无原子平台设为 0） |
| `r.vt.FeedbackCompactionFactor` | `16` | `VirtualTextureFeedbackResource.cpp:32` | 紧缩缓冲相对原始反馈缓冲的缩减倍数（哈希表大小为紧缩后 2 倍） |
| `r.vt.FeedbackFactor` | `16` | `VirtualTextureScalability.cpp:96` | 屏幕空间反馈降采样因子（向上取 2 的幂，默认 $16\times 16$ 像素抽 1 像素） |
| `r.vt.FeedbackOverdrawFactor` | `2` | `VirtualTextureFeedbackResource.cpp:24` | 为贴花/半透明过绘预留的反馈缓冲倍数 |
| `r.vt.FeedbackLatency` | `3` | `VirtualTextureFeedback.cpp:10` | GPU 反馈到 CPU 读回的允许延迟帧数（基于 8 槽 Staging 环） |
| `r.VT.PageFreeThreshold` | `15` | `VirtualTextureScalability.cpp:104` | 物理页距上次使用至少经过 15 帧才允许被 LRU 淘汰 |
| `r.VT.MaxUploadsPerFrame` / `.Streaming` | `2` / `32` | `VirtualTextureScalability.cpp:12-26` | 单帧非流送（RVT）与流送（SVT）最大上传页数预算（编辑器为 `32` / `500`） |
| `r.VT.MaxTilesProducedPerFrame` | `32` | `VirtualTextureScalability.cpp:28` | 单帧最大生产页总数预算 |
| `r.VT.RVT.DirtyPagesKeptMappedFrames` | `8` | `VirtualTextureScalability.cpp:112` | RVT 脏页在 8 帧活跃期内保持映射原地重绘，避免卸载闪烁 |
| `r.VT.AnisotropicFiltering` / `MaxAnisotropy` | `0` / `8` | `VirtualTextureScalability.cpp:157-168` | 启用 VT 各向异性过滤开关与最大各向异性采样倍率 |
| `r.VT.AsyncPageRequestTask` | `1` | `VirtualTextureSystem.cpp:148` | 将 VT 页请求处理卸载至后台异步任务线程 |
| `r.VT.MaskedPageTableUpdates` | `1` | `VirtualTextureSpace.cpp:32` | 对页表更新四边形做掩码裁剪以降低像素填充开销 |
| `r.VT.AVT.MaxAllocPerFrame` / `LevelIncrement` | `1` / `3` | `AdaptiveVirtualTexture.cpp:17, 56` | 自适应 VT 每帧最大扩容数与单次增长 Mip 级数 |

### 6.2 关键编译宏与特性开关

- `VIRTUALTEXTURE_SPACE_MAXLAYERS`（单物理空间最大并行图集层数，如 BaseColor / Normal / Specular-Roughness-Mask）
- `VIRTUAL_TEXTURE_MANUAL_TRILINEAR_FILTERING`（无 TAA 平台双抽三线性编译开关）
- `VIRTUAL_TEXTURE_FEEDBACK_MASK` / `VIRTUAL_TEXTURE_ANISOTROPIC_FILTERING`（着色器端反馈写入与 `SampleGrad` 编译宏）
- `r.VT.Mobile.ManualTrilinearFiltering`（默认 `1`，只读编译期特性开关）

### 6.3 源码核实索引

- 着色器采样、反馈与压缩：`[UE5.10] Engine/Shaders/Private/{VirtualTextureCommon.ush,GPUFeedbackCompaction.usf,VirtualTextureCompress.usf,VirtualTextureMaterial.usf}`
- 渲染器核心 VT 子系统：`[UE5.10] Engine/Source/Runtime/Renderer/Private/VT/{VirtualTextureSystem.{h,cpp},VirtualTexturePhysicalSpace.{h,cpp},TexturePagePool.{h,cpp},VirtualTextureSpace.{h,cpp},AdaptiveVirtualTexture.{h,cpp},VirtualTextureFeedback.{h,cpp},VirtualTextureFeedbackResource.cpp,RuntimeVirtualTextureProducer.{h,cpp},RuntimeVirtualTextureRender.cpp,RuntimeVirtualTextureSceneProxy.{h,cpp}}`
- 引擎层 SVT 流送与可扩展性：`[UE5.10] Engine/Source/Runtime/Engine/Private/VT/{UploadingVirtualTexture.{h,cpp},VirtualTextureChunkManager.{h,cpp},VirtualTextureTranscodeCache.{h,cpp},VirtualTextureUploadCache.{h,cpp},VirtualTextureScalability.cpp}`
