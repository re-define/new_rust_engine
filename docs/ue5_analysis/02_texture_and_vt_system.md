# 02. Unreal Engine 5.7+ 贴图与虚拟纹理系统源码深度剖析与 `new_rust_engine` 对比

> 返回总索引：[UE5 五大子系统源码分析总览](../ue5_source_analysis.md)

---

## 1. Unreal Engine 5.7+（`ue5-main`）贴图与虚拟纹理系统源码架构

Unreal Engine 的贴图体系由三条紧密协同的管线组成：**资产压缩与 DDC 烘焙管线**、**基于 4-Wide SIMD 屏幕像素密度估算的传统 Mip 流式管理器**，以及**融合 SVT（流式虚拟纹理）、RVT（运行时虚拟纹理）与 Adaptive VT（自适应虚拟纹理）的统一虚拟纹理引擎**。

### 1.1 资产、三层 Cooked BulkData、Oodle RDO 与 RHI 生命周期

- **核心类分层**：
  - `UStreamableRenderAsset`（`Engine/Source/Runtime/Engine/Classes/Engine/StreamableRenderAsset.h`）：贴图与流式网格共享基类，管理 `PendingUpdate`（`FRenderAssetUpdate`）、游戏线程镜像 `FStreamableRenderResourceState CachedSRRState` 与 `StreamIn`/`StreamOut` 接口。
  - `UTexture` / `UTexture2D`（`Texture.h`、`Texture2D.h`）：编辑器态持有基于 `FEditorBulkData` 的多块 UDIM / 多层 `FTextureSource`，运行态持有 `FTexturePlatformData`（内含 `Mips` **或** `FVirtualTextureBuiltData* VTData`）、无栅栏渲染线程镜像 `PrivateResourceRenderThread` 及跨重载稳定的 `FTextureReference`。
- **三层 Cooked BulkData 与 Mip Tail**（`Engine/Source/Runtime/Engine/Private/TextureDerivedData.cpp::SerializePlatformData`）：
  1. **Optional Streamed Mips**：`BULKDATA_Force_NOT_InlinePayload | BULKDATA_OptionalPayload`（高精可选 `.uptnl` / IOStore 块）；
  2. **Non-Optional Streamed Mips**：`BULKDATA_Force_NOT_InlinePayload`（常规流式 `.ubulk` / IOStore 块）；
  3. **Inline Mips + 打包 Mip Tail**：`BULKDATA_ForceInlinePayload | BULKDATA_SingleUse`（随资产头常驻，确保至少包含硬件要求的 `OptData.NumMipsInTail`）。
- **异步 DDC 与 Oodle Texture RDO**（`TextureDerivedDataTask.cpp`、`TextureDerivedData.cpp`）：
  - `FTextureCacheDerivedDataWorker` 查询 DDC1/DDC2（含 Shared Linear Texture Encoding `ITextureTiler` 键），未命中时调用 `ITextureCompressorModule::BuildTexture` 或 `FVirtualTextureDataBuilder::Build`。
  - 通过 `ETextureLossyCompressionAmount`（`TLCA_None`=0 至 `TLCA_Highest`=40）映射为 `FTextureBuildSettings::OodleRDO` 率失真优化参数（显著提升 BC7/BC5/BC1 磁盘与流式压缩率），编辑器下编译中则先返回默认代理贴图避免阻塞。
- **RHI 资源抽象**（`TextureResource.h`、`StreamableTextureResource.h/.cpp`、`Texture2DResource.h/.cpp`）：
  - `FTextureResource` 持有间接 `FTextureReferenceRHIRef`，流式换 Mip 时仅原子调用 `RHICmdList.UpdateTextureReference`，上层材质零感知。
  - `FVirtualTexture2DResource` 将 `MaxAnisotropy` 严格钳制在 `<= VTData->TileBorderSize`，防止硬件各向异性采样越过物理瓦片边界渗色。

### 1.2 传统 Mip 流式管理器（`FRenderAssetStreamingManager`）

位于 `Engine/Source/Runtime/Engine/Private/Streaming/StreamingManagerTexture.h/.cpp`、`TextureInstanceView.h/.cpp`、`AsyncTextureStreaming.cpp` 与 `Texture2DStreamIn_IO*.cpp`：

1. **分帧摊平的异步更新环**：将全场景流式资产均摊到 `Settings.FramesForFullUpdate` 帧（Stage 0 启动后台 `FRenderAssetStreamingMipCalcTask`，中间帧增量更新并即时响应 `TickFastResponseAssets`，末帧回收结果执行 `StreamRenderAssets`），使用原子 `FStreamingRenderAssetFlags` 与 `FAtomicTimestamp` 消除数据竞争。
2. **4-Wide SIMD 像素密度启发式**：静态关卡实例（`FLevelRenderAssetManager`）与动态图元将包围盒打包为 4-Wide SoA `FBounds4`，`UpdateBoundSizes()` 以 SIMD 批量计算 `ScreenSize / sqrt(ClampedDistSq) * TexelFactor` 得出精确需求尺寸 `MaxSize`。
3. **三阶段显存预算仲裁**（`UpdateBudgetedMips_Async`）：按 `RetentionPriority` 与归一化屏幕尺寸排序后依次执行：① `TryDropMaxResolutions`（逐级提升 `BudgetMipBias`）→ ② `TryDropMips`（优先淘汰低优先级资产高 Mip）→ ③ `TryKeepMips`（在预算余量内保留已驻留 Mip）。
4. **IOStore 批量直读与三条 GPU 更新后端**：
   - `FTexture2DStreamIn_IO` 将多个目标 Mip 合并为单次 `FBulkDataBatchRequest::NewBatch()`（带 `AIOP_FLAG_DONTCACHE | AIOP_FLAG_HW_TARGET_MEMORY` 直读映射内存），按平台能力自动选择：
     - **PRT 硬件稀疏驻留**（`FTexture2DStreamIn_IO_Virtual`：`TexCreate_Virtual` + `VirtualTextureSetFirstMipInMemory/Visible`，零纹理拷贝）；
     - **后台异步创建**（`FTexture2DStreamIn_IO_AsyncCreate`：在异步线程直接创建并填充，RT 仅拷贝共享 Mip 与原子切换引用）；
     - **异步重分配**（`FTexture2DStreamIn_IO_AsyncReallocate`）。

### 1.3 统一虚拟纹理引擎（SVT + RVT + Adaptive VT）

核心位于 `Engine/Source/Runtime/Renderer/Private/VT/` 与 `Engine/Shaders/Private/VirtualTextureCommon.ush`：

```mermaid
flowchart LR
    subgraph GPU_Sample["Shader 采样与反馈 (VirtualTextureCommon.ush)"]
        S1["MipLevelAniso2D + GlobalResidencyBias\n+ InterleavedGradientNoise"]
        S2["PageTable0/1.Load(vPage, vLevel)\n(Adaptive 负 Mip 走 PageTableIndirection)"]
        S3["VTComputePhysicalUVs\n(自动祖先回退 UVScale + Border 偏移)\n-> PhysicalAtlas.SampleGrad"]
        S4["时间抖动空间降采样 + Reservoir 选择\n-> RWStructuredBuffer FeedbackBuffer"]
        S1 --> S2 --> S3
        S2 --> S4
    end

    subgraph GPU_Compact["3-Pass GPU 反馈压缩与 Fence 读回"]
        C1["BuildFeedbackHashTableCS\n-> CompactFeedbackHashTableCS (16x 压缩)"]
        C2["8-Slot Staging Ring + FGPUFenceRHIRef\n(CanMap 无阻塞轮询，目标延迟 3 帧)"]
        S4 --> C1 --> C2
    end

    subgraph CPU_VT["FVirtualTextureSystem (异步任务 + 分池管理)"]
        V1["FeedbackAnalysisTask -> GatherRequestsTask\n(RVT / SVT 独立帧预算节流)"]
        V2["FTexturePagePool: O(log N) Min-Heap LRU\nKey = (Frame << 4) | (Local_vLevel & 0xF)"]
        V3["FVirtualTextureSpace + FTexturePageMap\n(四叉树分配 + 祖先回退 + Masked 展开)"]
        V4["ResidencyMipMapBias 自动升偏压\n+ GrowPhysicalPools 动态扩容"]
        C2 --> V1 --> V2 --> V3
        V2 --> V4
    end

    subgraph Producers["双源生产者与 GPU 上传/压缩"]
        P1["SVT: FUploadingVirtualTexture\n-> IFileCacheHandle -> TranscodeTask\n-> FVirtualTextureUploadCache"]
        P2["RVT: FRuntimeVirtualTextureProducer\n-> 正交渲染瓦片 -> VirtualTextureCompress.usf\n(UAV 格式别名直出 BCn/ASTC)"]
        V1 --> P1
        V1 --> P2
        P1 -->|"RDG Copy"| PT["Physical Atlas + PageTableUpdate.usf"]
        P2 -->|"RDG Compute/Copy"| PT
        V3 --> PT
    end
```

- **四叉树虚拟空间与祖先回退页表**（`VirtualTextureAllocator.h`、`VirtualTextureSpace.h/.cpp`、`TexturePageMap.h/.cpp`、`PageTableUpdate.usf`）：
  - `FVirtualTextureAllocator` 以四叉树管理 Morton 序虚拟页（最大 `4096×4096` 页）；GPU 侧由 1–2 张带完整 Mip 链的整型页表纹理（`R16*` 支持 ≤64² 物理池、`R32*` 支持 ≤256²，最多 8 层）承载。
  - `FTexturePageMap` 在 CPU 侧维护哈希+排序后代镜像：每当精细页被驱逐（`UnmapPage`），自动查找最近已驻留的粗糙祖先页（`FindNearestPageIndex`），通过 `ExpandPageTableUpdateMasked()` 经 `PageTableUpdate.usf` 批量光栅化写入页表，保证采样**永不黑屏、永不越界**。
- **物理池 `O(log N)` 最小堆 LRU 与自适应偏压**（`VirtualTexturePhysicalSpace.h/.cpp`、`TexturePagePool.h/.cpp`）：
  - 按像素格式分池管理 2D 物理图集（含线性/sRGB 双 SRV 与 UAV 别名），`pAddress = 0` 保留为未映射哨兵。
  - 驱逐堆 `FBinaryHeap<uint32, uint16> FreeHeap` 以 `(Frame << 4) + (Local_vLevel & 0xf)` 为键——**同帧优先淘汰高分辨率子页、保留粗祖先页**，并结合 `PageFreeThreshold` 防止热页抖动；根页与 `VirtualTexturePrefetchMips` 通过 `FTexturePageLocks` 锁定移出堆。
  - 当可见页驻留率超过 `0.95` 时，`UpdateResidencyTracking()` 平滑拉高 `ResidencyMipMapBias`（导出至 `View.GlobalVirtualTextureMipBias`），必要时 `GrowPhysicalPools()` 动态扩容物理池。
- **3-Pass GPU 哈希表反馈压缩与 8 槽 Fence Ring**（`VirtualTextureFeedbackResource.cpp`、`VirtualTextureFeedback.h/.cpp`）：
  - 帧末执行 `FBuildFeedbackHashTableIndirectArgsCS` → `FBuildFeedbackHashTableCS`（GPU 端去重聚合像素计数）→ `FCompactFeedbackHashTableCS`（默认 16× 压缩输出 `(PageId, Count)` 对），经 8 槽 Staging Ring + `FGPUFenceRHIRef` 零阻塞读回。
- **SVT 异步转码与 RVT 实时 GPU 压缩**：
  - SVT（`FUploadingVirtualTexture`、`VirtualTextureTranscodeCache.cpp`、`VirtualTextureUploadCache.cpp`）合并同瓦片多图层单次 IO 读取，在 TaskGraph 并发解包 `RawGPU`/常量瓦片，通过持久化锁定上传缓冲（`UpdateFromBufferTexture2D`）写入物理图集。
  - RVT（`RuntimeVirtualTextureProducer.cpp`、`VirtualTextureCompress.usf`）按需批量正交渲染地形/贴花/样条，并在支持 UAV 格式别名的设备上直接通过 Compute Shader 将结果实时压缩为 BC1/BC3(YCoCg)/BC5/ASTC 写入物理池。
  - Adaptive VT（`AdaptiveVirtualTexture.h/.cpp`）利用 `PageTableIndirection` 纹理与 `RemapPages()` 无缝重分配超大画布的局部高精区域。

---

## 2. `new_rust_engine` 贴图与虚拟纹理系统源码现状（真实压缩 SVT 重构态）

- **纯 Rust 线性 Mip 链、BC7/BC5 硬件块压缩与 `.vtex` v2 预压缩分块缓存**（[bcn.rs](../../crates/engine-assets/src/bcn.rs)、[gltf_loader.rs](../../crates/engine-assets/src/gltf_loader.rs)）：
  - 引入语义分类 `TextureUsage::{ Color, NormalMap, LinearData, LutPalette }`；在线性辐亮度空间生成 Mip 链（法线贴图逐级重归一化），彻底消除 sRGB 硬件 Blit 低 Mip 偏暗缺陷，同时修复程序化 Albedo 贴图线性字节标 `srgb: true` 的压暗问题（`linear_to_srgb_u8`）。
  - 启用 Vulkan `PhysicalDeviceFeatures::texture_compression_bc`，实现 Khronos 规范 **BC7 Mode-6**（Color `BC7_SRGB_BLOCK` / ORM `BC7_UNORM_BLOCK`）与 **BC5**（Normal `BC5_UNORM_BLOCK`，解析重建 $z=\sqrt{1-x^2-y^2}$），单像素显存直降 **4×**。
  - 尺寸 `> 128 px` 贴图在多核 CPU 上并行切分并预压缩为 **`136×136`（`128² + 4px` 环绕边框、`34×34` BC 块 = `18,496 B`/瓦片）** 完整 Mip 金字塔（收敛至 `1×1` 根瓦片），落盘至内容寻址 **`.vtex` v2** 缓存（`assets/baked_vtex/`，`--bake-dags` 一并预烘，二次启动 125/125 100% 命中）；`<= 128×128` 或 `LutPalette` 走直接 Bindless 压缩 Mip 链。
- **格式分离 3 池真实 2D SVT 引擎与安全资源回收**（[virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs)、[resources.rs](../../crates/engine-rhi-vulkan/src/resources.rs)、[rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs)）：
  - **彻底清除假写只桩代码**：删除旧版 `streaming.rs` 中 18.9 MiB 未被着色器采样的假 RGBA8 `svt_atlas` 与冲突式 `key % 65536` 桩页表。
  - **3 个格式分离压缩 2D 物理瓦片池（总容量 `1,088` 瓦片 / `19.20 MiB` VRAM，无 BC 硬件时自动回退 RGBA8）**：
    - `Pool 0`（`BC7_SRGB_BLOCK`）：`24×24 = 576` 瓦片（`3264×3264`，`10.16 MiB`）；
    - `Pool 1`（`BC5_UNORM_BLOCK`）：`16×16 = 256` 瓦片（`2176×2176`，`4.52 MiB`）；
    - `Pool 2`（`BC7_UNORM_BLOCK`）：`16×16 = 256` 瓦片（`2176×2176`，`4.52 MiB`）。
  - **无冲突 Mip 金字塔页表 + 锁定根瓦片 + 顶向下 DP 祖先回退**：`vt_table_buf`（32B `GpuVtDescriptor`）与 `svt_page_table_buf`（`u32[65536]`）均常驻 `MemoryLocation::GpuOnly`；每张 SVT 纹理拥有独立无冲突连续切片并永久锁定 `1×1` 根瓦片（`root_mip - 1` 预取受 `>50%` 空闲余量门控），每次映射/淘汰执行顶向下 DP 保证单次 BDA 查表必中有效祖先；持久化 `BTreeSet` 脏集合（`dirty_vt_descs` / `dirty_pt_vts`）防止同偏移 Transfer WAW 冒险且保证瞬时满环永不丢页表更新。
  - **`O(log N)` 惰性最小堆 LRU + 动态 `ResidencyMipMapBias` + 合法异步 DMA & 回收**：LRU 优先级键 `(last_used_timeline << 4) | (mip & 0xF)`；全量上传走 64 MiB 单调 64-bit 游标 `StagingRingBuffer`（新图在专用 `transfer_queue` 写入 `TRANSFER_DST_OPTIMAL`，首 Graphics Batch 入口合法转 `SHADER_READ_ONLY_OPTIMAL` 并执行在位物理图集瓦片拷入）；`unload_texture` 完整接入 Timeline 门控 `DeferredDeletionQueue` 与 `BindlessHeap::retire_sampled_image`。
- **着色器真 SVT 采样与全槽位 26-bit GPU 哈希反馈**（[virtual_texture.slang](../../shaders/virtual_texture.slang)）：
  - `GpuCamera.svt_page_table_bda` 直通所有着色器；`vtSampleGradEx` 执行真实 8× 各向异性 Mip + `ResidencyMipMapBias` + IGN 随机三线性选级、26-bit 无冲突开放寻址 GPU 哈希去重反馈（`uint[512]` 哈希表 + `uint[257]` 紧凑键表，带帧间时间抖动与 `slot_salt` 覆盖 Albedo / Normal / ORM / Triplanar 全部槽位）、单次页表加载、基于查表驻留瓦片 `(res_tx, res_ty)` 锚定防缝隙跳变的物理 UV 计算（`saturate(uv - floor(uv))`）与 4px 边界钳位 `gSamplers[2]` 8× 各向异性采样；`vtSampleAlpha` 同步支持 SVT 透明度裁切；`vtLoadPalette` 按 `d.width` 动态钳位；三平面采样函数严格先调用 `vtSampleGradEx` 填充描述符再调用 `vtDecodeColor`/`vtDecodeNormal`。

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`） | `new_rust_engine`（当前重构落地态） |
| :--- | :--- | :--- |
| **资产 / DDC / 压缩** | UDIM/多层 `FTextureSource` → 异步 DDC + Oodle RDO **BC1/BC3/BC4/BC5/BC6H/BC7/ASTC**；三层 Cooked BulkData（Inline+MipTail / Streamed / Optional） | 纯 Rust 线性空间 Mip 链 + **BC7 Mode-6（sRGB/Unorm）+ BC5** 硬件块压缩 + 内容寻址 **`.vtex` v2** 预压缩分块缓存（4× VRAM 压缩，硬件 sRGB 解码）；暂无 Oodle RDO 与逐页按需磁盘流读 |
| **流式架构** | **双引擎**：SIMD `FBounds4` 传统 Mip 流式（3 阶段预算仲裁 + PRT / AsyncCreate / AsyncReallocate）+ 完整 **SVT** 瓦片流式 + 预取锁 | **真实压缩分块 SVT 引擎已落地**：`>128px` 走 3 池 BC7/BC5 SVT 按需瓦片 DMA + 锁定根瓦片 + 头 room 门控预取；`<=128px`/LUT 走专用 Transfer 异步直传 + 1×1 占位（零 `immediate_submit()` 卡顿） |
| **页表与物理池** | 四叉树 `FVirtualTextureSpace` + 1–2 张 Mipped 整型 GPU 页表（8 层）+ `FTexturePageMap` 祖先回退 + 2D 带边框格式分池图集 + `O(log N)` 最小堆 LRU `(Frame<<4)\|vLevel` + 动态 `ResidencyMipMapBias` & 池扩容 | **3 格式分离压缩 2D 物理池**（576 BC7_SRGB + 256 BC5 + 256 BC7_UNORM = **1,088 瓦片 / 19.20 MiB**，`136×136` 含 4px 边框）+ 无冲突 `GpuOnly` 连续页表 + 顶向下 DP 祖先回退 + `O(log N)` 惰性最小堆 LRU + 动态 `ResidencyMipMapBias` + Timeline 回收 Free-List；池容量固定（暂无动态扩容） |
| **GPU 反馈机制** | 每像素轮询/蓄水池采样 + 时间抖动空间降采样 → **3-Pass GPU 哈希表压缩（~16× 去重+计数）** → 8 槽 Staging Ring + `FGPUFenceRHIRef` 异步读回 | 时间抖动 8×8 + `slot_salt` 全槽位采样 → **26-bit 无冲突 GPU 开放寻址哈希表（512 槽）+ 256 项紧凑读回队列**（N-2 帧零停顿读回）；单帧唯一键上限 256 |
| **RVT 与 Adaptive VT** | 完整 **RVT** 地形/贴花按需渲染 + `VirtualTextureCompress.usf` UAV 别名实时 BCn 压缩；完整 **Adaptive VT**（`PageTableIndirection` + `RemapPages`） | **暂无 RVT / Adaptive VT**；三平面地形直接消费 SVT 物理图集（4 贴图 + 法线 + ORM） |
| **着色器解耦** | 统一走 `VirtualTextureCommon.ush`（各向异性 Mip、随机/手动三线性、祖先回退与 Fallback 值） | 全部纹理采样统一经 `virtual_texture.slang` 封装，无缝支持直采小图与 SVT 物理池（含三平面、法线 BC5、ORM 线性与 Alpha-Cutout） |
| **异步 IO 与 DMA** | IOStore `FBulkDataBatchRequest` + TaskGraph `FTranscodeTask` + 持久化 `UploadCache` | **全面接入专用 Transfer 队列 + 64 MiB 单调 64-bit `StagingRingBuffer`**（SyncVal 0 冒险）；`.vtex` 文件加载目前在首次注册时同步读盘，尚待接入 `DiskIoService` 异步磁盘按瓦片读 |

---

## 4. `new_rust_engine` 演进路线（现状与下一阶段）

- **已完成（P0 + P1）**：纯 Rust 线性 Mip + BC7/BC5 压缩 + `.vtex` v2 预压缩分块缓存；3 格式分离压缩 2D 物理瓦片池（1,088 瓦片 / 19.20 MiB）+ 无冲突 `GpuOnly` 页表 + 顶向下 DP 祖先回退 + 锁定根瓦片 + `O(log N)` 最小堆 LRU + 动态 `ResidencyMipMapBias` + 全槽位 26-bit GPU 哈希反馈 + 专用 Transfer 队列合法 DMA + `DeferredDeletionQueue` / `BindlessHeap` 回收。
1. **P2 — 逐瓦片异步磁盘流读与地形 RVT**：
   - 将 `.vtex` v2 瓦片载荷改为按偏移经 `DiskIoService` 异步按需流读（仅将 `root_mip` 常驻 CPU 内存，消除大场景主机 RAM 占用）。
   - 为 `SHADING_TERRAIN` 实现按需正交渲染 RVT 生产者 + 基于 `VK_IMAGE_CREATE_BLOCK_TEXEL_VIEW_COMPATIBLE_BIT` 的 Compute BCn 实时压缩，将三平面地形多层采样压降至 2 次 VT 采样。
2. **P3 — 动态物理池扩容、Adaptive VT 与可选硬件稀疏 Mip**：
   - 按池分别计算 `ResidencyMipMapBias` 并支持溢出时动态扩容物理图集；对超大地形/UI/天空盒可选引入 Adaptive VT 与 `VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT`。
