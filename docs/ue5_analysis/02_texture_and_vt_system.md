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

## 2. `new_rust_engine` 贴图与虚拟纹理系统源码现状

- **资产表示与加载**（[types.rs](../../crates/engine-assets/src/types.rs)、[gltf_loader.rs](../../crates/engine-assets/src/gltf_loader.rs)）：
  - `TextureAsset` 仅保存未压缩 CPU 内存 `rgba8: Vec<u8>`（同步解码 PNG/JPG/glTF 并全部扩展为 4 字节/像素）。无 BCn/ASTC 压缩、无离线 Mip 链、无 DDC、无块状虚拟贴图文件格式。
  - GPU 端忽略 `TextureAsset.srgb` 字段，统一创建 `VK_FORMAT_R8G8B8A8_UNORM`，由着色器手动 `srgbToLinear()`。
- **Bindless 描述符与 `VirtualTextureSystem` 逻辑解耦**（[resources.rs](../../crates/engine-rhi-vulkan/src/resources.rs)、[virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs)、[virtual_texture.slang](../../shaders/virtual_texture.slang)）：
  - **已具备的良好工程骨架**：全局 Vulkan 1.3 `UPDATE_AFTER_BIND` Bindless 堆（4096 Sampled / 1024 Storage / 64 Samplers）；逻辑资产通过不透明 `vt_id` → 32 字节 `GpuVtDescriptor` BDA 表完全与材质解耦；`RhiThread` 拥有专用 Vulkan Transfer 队列（`transfer_queue` + `transfer_timeline`）、16 MiB `StagingRingBuffer`、Timeline 门控 `PageLease` 以及单线程优先队列 `DiskIoService`（CRC32 校验，当前供 64 KiB 几何 `.pages` 使用）。
  - **源码审计发现的关键断层（必须正视的现实）**：
    1. **同步阻塞全量上传**：`VirtualTextureSystem::resolve_or_upload()`（[virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs)）完全绕过了 `RhiThread` 专用 Transfer 队列，直接调用 `device.immediate_submit()` 在 `graphics_queue` 上创建整张未压缩全 Mip 链 `GpuImage`、串行 `vkCmdBlitImage` 生成 Mip（且对 sRGB 字节做线性过滤导致低 Mip 偏暗）并 **Timeline 硬阻塞渲染线程**；上传后永久驻留且 `BindlessHeap` 单调 `AtomicU32` 分配**无 Free-List 回收**。
    2. **着色器直采整图、未接页表**：[virtual_texture.slang](../../shaders/virtual_texture.slang) 的 `vtSampleGrad` 直接对完整 Bindless 图像执行 `gTextures[d.physical_slot].SampleGrad`，**无页表查表、无虚拟→物理 UV 重映射、无边框物理图集、无祖先 Mip 回退**。
    3. **`svt_tile_pool` 与 `svt_page_table` 处于桩代码状态**：[streaming.rs](../../crates/engine-render-core/src/streaming.rs) 中的 `svt_tile_pool` 是 16 MiB `STORAGE_BUFFER`（非 2D `VkImage`，硬件采样器无法读取），`tick_svt_feedback()` 仅构造 `vec![0x80u8; 65536]` 灰色桩数据走 DMA 跑通压测；`svt_page_table` 为无冲突解决、无祖先回退的 `key % 65536` 平坦数组且从未传给任何着色器；淘汰为 $O(N)$ 线性扫描。
    4. **反馈通道受限**：`emitSvtFeedback()` 采用固定 8×8 步长（**无帧间时间抖动**）、各向同性 Mip `0..7`、硬编码 4×4 瓦片网格、仅对 Albedo 槽发反馈（法线/ORM/三平面地形全漏发），且直写 128B `GpuFeedbackPacket` 的 **16 个无去重环形槽位**（单帧严重覆盖）。

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`） | `new_rust_engine`（当前源码真实状态） |
| :--- | :--- | :--- |
| **资产 / DDC / 压缩** | UDIM/多层 `FTextureSource` → 异步 DDC + Oodle RDO **BC1/BC3/BC4/BC5/BC6H/BC7/ASTC**；三层 Cooked BulkData（Inline+MipTail / Streamed / Optional） | 未压缩 `RGBA8` CPU 同步解码；无 BCn 压缩、无预计算 Mip 链、无 DDC、无硬件 sRGB 视图（线性 Blit 过滤 sRGB 字节） |
| **流式架构** | **双引擎**：SIMD `FBounds4` 传统 Mip 流式（3 阶段预算仲裁 + PRT / AsyncCreate / AsyncReallocate）+ 完整 **SVT** 瓦片流式 + 预取锁 | **暂无真实贴图流式**：首次遇见时 `immediate_submit()` 同步上传整图并永久驻留；`tick_svt_feedback` 并行空转 `0x80` 桩 DMA |
| **页表与物理池** | 四叉树 `FVirtualTextureSpace` + 1–2 张 Mipped 整型 GPU 页表（8 层）+ `FTexturePageMap` 祖先回退 + 2D 带边框格式分池图集 + `O(log N)` 最小堆 LRU `(Frame<<4)\|vLevel` + 动态 `ResidencyMipMapBias` & 池扩容 | `GpuVtDescriptor[2048]` 映射至整图 `BindlessHeap` 槽（无 Free-List）；桩 `svt_page_table` 为碰撞不处理的 `key % 65536` 缓冲，桩 `svt_tile_pool` 为 `STORAGE_BUFFER`，着色器零消费 |
| **GPU 反馈机制** | 每像素轮询/蓄水池采样 + 时间抖动空间降采样 → **3-Pass GPU 哈希表压缩（~16× 去重+计数）** → 8 槽 Staging Ring + `FGPUFenceRHIRef` 异步读回 | 固定 8×8 无抖动、仅 Albedo、各向同性 Mip `0..7`、硬编码 4×4 网格 → **16 槽无去重覆盖式环形缓冲**（N-2 帧无阻塞读回） |
| **RVT 与 Adaptive VT** | 完整 **RVT** 地形/贴花按需渲染 + `VirtualTextureCompress.usf` UAV 别名实时 BCn 压缩；完整 **Adaptive VT**（`PageTableIndirection` + `RemapPages`） | **无 RVT / 无 Adaptive VT**；地形每像素每帧现场评估 4× 三平面 Albedo + 法线 + FBM（多达 15 次贴图采样） |
| **着色器解耦** | 统一走 `VirtualTextureCommon.ush`（各向异性 Mip、随机/手动三线性、祖先回退与 Fallback 值） | 几何与材质解耦良好，全部通过 `virtual_texture.slang` 封装，但内部实为直接 `gTextures[].SampleGrad` |
| **异步 IO 与 DMA** | IOStore `FBulkDataBatchRequest` + TaskGraph `FTranscodeTask` + 持久化 `UploadCache` | **已有优秀 RHI 底座**（专用 Transfer 队列 + 16 MiB `StagingRingBuffer` + `DiskIoService`），但贴图上传尚未接入该底座 |

---

## 4. `new_rust_engine` 演进路线建议

1. **P0 — 立刻见效（显存/带宽直降 4×–8×，消灭加载掉帧）**：
   - **离线/加载期 BCn 压缩 + 线性预生成 Mip**：引入 `.vtex` / KTX2 容器，Albedo 存 `VK_FORMAT_BC7_SRGB_BLOCK`、法线存 `VK_FORMAT_BC5_UNORM_BLOCK`、ORM 存 `BC7_UNORM`/`BC1`，彻底修复 sRGB Blit 偏暗问题。
   - **贴图上传接入 `RhiThread` 专用 Transfer 队列**：扩展 `StagingCopyCmd` 支持 `vkCmdCopyBufferToImage2` 与布局转换，上传期间 `GpuVtDescriptor` 指向默认 1×1 占位槽或低 Mip Tail，彻底拔除 `immediate_submit()` 卡顿。
   - **`BindlessHeap` 增加 Timeline 门控 Free-List**：配合 `DeferredDeletionQueue` 让卸载区块的贴图可真正释放显存与槽位。
2. **P1 — 将 SVT 桩扶正为真实虚拟纹理引擎**：
   - 将 `svt_tile_pool` 替换为按格式分池的 2D `GpuImage` 物理图集（`136×136` = `128²` 瓦片 + `4px` 边框以安全支持 8× 各向异性）。
   - 用 Mipped `VK_FORMAT_R32_UINT` 页表纹理 + 祖先回退更新 Pass 替代 `key % 65536` 缓冲，升级 `vtSampleGrad` 执行完整页表寻址与祖先 UV 缩放。
   - 用专用 `RWStructuredBuffer<uint>` + GPU 哈希表压缩 Pass 替代 16 槽环形缓冲，补充帧间时间抖动、各向异性 Mip、全槽位轮询/蓄水池反馈、`O(log N)` 最小堆 LRU（`(timeline<<4)|mip`）与动态 `ResidencyMipMapBias`。
3. **P2 — 地形 RVT 与可选硬件稀疏 Mip 流式**：
   - 为 `SHADING_TERRAIN` 实现按需正交渲染 RVT 生产者 + 基于 `VK_IMAGE_CREATE_BLOCK_TEXEL_VIEW_COMPATIBLE_BIT` 的 Compute BCn 压缩，将 15+ 次/像素三平面采样压降至 2 次 VT 采样。
   - 对非 VT 资产（UI/天空盒/小道具）可选接入 `VK_IMAGE_CREATE_SPARSE_RESIDENCY_BIT`（`vkQueueBindSparse`）轻量化 Mip 流式。
