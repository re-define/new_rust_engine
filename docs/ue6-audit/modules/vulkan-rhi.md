# `VulkanRHI` — 现代 Vulkan 1.3+ Bindless、Sync2 屏障折叠、Timeline 多队列与硬件光追后端

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块总表](../modules.md) · [模块边界](../module-boundaries.md) · [NRE 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [RHI/RHICore 抽象](./rhi-core.md) · [RenderCore RDG](./rendercore-rdg.md) · [NRE 对标：`engine-rhi-vulkan`](../../modules/engine-rhi-vulkan.md)

---

## 1. 模块定位与核心职责

`VulkanRHI` 是 Unreal Engine 5.10 / 6.0 面向 Windows、Linux 与 Android 的现代显式图形后端，实现 [`RHI`](./rhi-core.md) 定义的 `FDynamicRHI` 与 `IRHICommandContext` 契约，并深度复用 `RHICore` 提供的描述符分配器与瞬态堆别名框架。

对比早期 UE4 / UE5.0 基于传统 `VkDescriptorSet` 池、单线程 `FVulkanLayoutManager` 全局布局追踪与粗粒度 `VkFence` 的设计，UE 5.10 `VulkanRHI` 已全面重构为**并行友好、无绑定（Bindless）、无锁多队列流水线**，核心职责涵盖六大支柱：

1. **三类硬件队列与无锁提交/中断线程解耦**：`FVulkanDevice` 管理 `Graphics`、`AsyncCompute`、`Transfer` 三类 `FVulkanQueue`，配合独立 `FVulkanThread`（Submission Thread + Interrupt Thread）、单调递增的 **Timeline Semaphore**（`VK_KHR_timeline_semaphore`）与单生产单消费无锁队列 `TSpscQueue<FVulkanPayload*>`，彻底剥离“录制—提交—回收”临界区。
2. **双模式现代 Bindless 描述符管理**：`FVulkanBindlessDescriptorManager` 支持 **`VK_EXT_descriptor_buffer`**（默认）与下一代 **`VK_EXT_descriptor_heap`** 双路径，采用固定 256 B Push Data 根常量与分离的 Sampler / Resource 堆，将描述符合成开销降至近零。
3. **无全局追踪器的 Sync2 屏障折叠与拆分屏障**：UE 5.10 **废除了传统集中式 `FVulkanLayoutManager` 全局状态追踪**，在启用 `VK_KHR_synchronization2` + `VK_KHR_separate_depth_stencil_layouts`（`r.Vulkan.AllowSynchronization2=1`）时，完全依赖 RDG 传入的 `ERHIAccess` 确定性映射 `VkImageLayout`，并将所有 Buffer 屏障及无布局转换 Image 屏障折叠进单条全局 `VkMemoryBarrier2`；同时支持 Sync2 `VkEvent` Split Barriers 与跨队列所有权转移。
4. **三级反卡顿管线编译体系**：以 `FVulkanPipelineStateCacheManager`（含内存有界 LRU 驱逐）、`FVulkanChunkedPipelineCacheManager`（分块磁盘/内存映射缓存）以及现代扩展 **`VK_EXT_graphics_pipeline_library`** 与 **`VK_EXT_shader_object`**（`FVulkanShaderObjectManager`）从根源压制桌面/移动端 PSO 编译卡顿。
5. **分层显存子分配与瞬态堆别名**：`VulkanRHI::FMemoryManager` 通过 `FDeviceMemoryManager` → `FVulkanResourceHeap` → `FVulkanSubresourceAllocator` 与多档小缓冲池规避 `maxMemoryAllocationCount` 限制；`FVulkanTransientResourceAllocator` 将 RDG 瞬态纹理与缓冲统一放置（Alias）在共享 `FVulkanTransientHeap` 上。
6. **Vulkan KHR 硬件光线追踪**：实现 `FVulkanRayTracingGeometry`（BLAS 构建、查询与 `VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR` 原地压缩）、`FVulkanRayTracingScene`（面向瞬态缓冲的延迟视图 TLAS）与 `FVulkanRayTracingShaderTable`（SBT 区域管理）。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` `Engine/Source/Runtime/VulkanRHI/`）

```text
Engine/Source/Runtime/VulkanRHI/
├── VulkanRHI.Build.cs
├── Public/
│   ├── IVulkanDynamicRHI.h                  # 跨模块公开扩展接口（原生 VkInstance/VkDevice 逃生舱）
│   ├── VulkanCommon.h / Configuration.h     # 公共枚举与编译常量
│   ├── VulkanDynamicRHI.h                   # 对外导出头
│   └── VulkanShaderResources.h              # 着色器头与绑定表序列化布局
└── Private/
    ├── VulkanRHI.cpp / VulkanDynamicRHI.h   # FVulkanDynamicRHI 生命周期与入口实现
    ├── VulkanDevice.{h,cpp}                 # FVulkanDevice：三队列初始化、扩展特征、查询池与缓冲池
    ├── VulkanExtensions.{h,cpp}             # 实例/设备扩展协商（Sync2/DynamicRendering/Bindless/RT/ShaderObject）
    ├── VulkanQueue.{h,cpp}                  # FVulkanQueue：TSpscQueue、Timeline 提交、BindSparse 与中断回收
    ├── VulkanSubmission.{h,cpp}             # FVulkanPayload、FVulkanSyncPoint、FVulkanThread (Submit/Interrupt)
    ├── VulkanContext.{h,cpp}                # FVulkanCommandListContext / FVulkanUploadContext 并行录制上下文
    ├── VulkanCommandBuffer.{h,cpp}          # Primary/Secondary 命令缓冲池与 Split Barrier 事件管理
    ├── VulkanBarriers.{h,cpp}               # FVulkanPipelineBarrier、FVulkanTransitionData、ProcessTransitionSync2
    ├── VulkanBindlessDescriptorManager.{h,cpp} # VK_EXT_descriptor_buffer 与 VK_EXT_descriptor_heap 双模式管理
    ├── VulkanDescriptorSets.{h,cpp}         # 传统 DescriptorPool 回退路径与单次 UB 绑定
    ├── VulkanLayout.{h,cpp}                 # FVulkanLayout（VkPipelineLayout 封装，注意非旧版全局图像布局追踪器）
    ├── VulkanMemory.{h,cpp}                 # FMemoryManager / FDeviceMemoryManager / FVulkanResourceHeap / 子分配器
    ├── VulkanTransientResourceAllocator.{h,cpp} # FVulkanTransientHeap / Cache / Allocator（对接 RHICore 1D 别名）
    ├── VulkanPipeline.{h,cpp}               # FVulkanPipelineStateCacheManager、LRU 驱逐与 GPL 链接
    ├── VulkanChunkedPipelineCache.{h,cpp}   # FVulkanChunkedPipelineCacheManager 分块 PSO 缓存
    ├── VulkanShaderObjectManager.{h,cpp}    # VK_EXT_shader_object 异步编译与链接管理
    ├── VulkanRayTracing.{h,cpp}             # BLAS/TLAS/SBT/RTPSO 构建与异步 BLAS 压缩
    ├── VulkanRenderpass.{h,cpp} / VulkanFramebuffer.{h,cpp} / VulkanRenderTargetLayout.{h,cpp}
    ├── VulkanBuffer.cpp / VulkanTexture.cpp / VulkanView.cpp / VulkanSwapChain.{h,cpp}
    └── {Windows,Linux,Android,Mac}/         # 平台 WSI 与 Swappy/SDL3 适配
```

### 2.2 核心文件与关键类职责表

| 源码路径 | 核心类 / 函数 | 职责说明 |
| :--- | :--- | :--- |
| `[UE5.10] .../VulkanRHI/Private/VulkanDevice.h` | `FVulkanDevice` | 持有三类 `FVulkanQueue`、内存管理器、瞬态堆缓存、Bindless 管理器、PSO 缓存、ShaderObject 管理器及延迟销毁队列 |
| `[UE5.10] .../VulkanRHI/Private/VulkanSubmission.{h,cpp}` | `FVulkanPayload`, `FVulkanSyncPoint`, `FVulkanThread` | `FVulkanPayload` 封装单次提交的命令缓冲、信号量、同步点、瞬态描述符与稀疏绑定；`FVulkanSyncPoint` 以无锁内存池包装 `FGraphEvent` |
| `[UE5.10] .../VulkanRHI/Private/VulkanQueue.{h,cpp}` | `FVulkanQueue::SubmitQueuedPayloads`, `ProcessInterruptQueue` | 校验跨队列 Binary Semaphore 依赖防死锁，合批 `vkQueueSubmit` + `VkTimelineSemaphoreSubmitInfo`；中断线程推进完成值并回收资源 |
| `[UE5.10] .../VulkanRHI/Private/VulkanBindlessDescriptorManager.{h,cpp}` | `FVulkanBindlessDescriptorManager` | 依据扩展与 CVar 选择 `DescriptorHeap` 或 `DescriptorBuffer`，经 `FRHIHeapDescriptorAllocator` 管理独立 Sampler/Resource 堆 |
| `[UE5.10] .../VulkanRHI/Private/VulkanBarriers.{h,cpp}` | `FVulkanPipelineBarrier`, `ProcessTransitionSync2` | `ERHIAccess` 确定性映射 `VkImageLayout`，全局 `VkMemoryBarrier2` 折叠、Sync2 `VkEvent` Split Barrier 与队列所有权转移 |
| `[UE5.10] .../VulkanRHI/Private/VulkanMemory.{h,cpp}` | `VulkanRHI::FMemoryManager`, `FVulkanResourceHeap` | 按内存类型管理 `FVulkanResourceHeap`、小缓冲定长池（128 B..16 KB）、大块子分配与专用图像内存 |
| `[UE5.10] .../VulkanRHI/Private/VulkanTransientResourceAllocator.{h,cpp}` | `FVulkanTransientHeap`, `FVulkanTransientResourceAllocator` | 继承 `FRHITransientResourceHeapAllocator`，在单个统一 `VkDeviceMemory` + 共享 `VkBuffer` 堆上混布纹理与缓冲 |
| `[UE5.10] .../VulkanRHI/Private/VulkanRayTracing.{h,cpp}` | `FVulkanRayTracingGeometry`, `FVulkanRayTracingScene`, `FVulkanRayTracingShaderTable` | BLAS 批量构建、属性查询与压缩拷贝、面向瞬态分配的 TLAS 视图以及 HitGroup 本地根参数布局 |

### 2.3 核心数据结构、队列槽位与内存布局

| 结构 / 资源 | 精确布局 / 规格（核实自源码） | 工程意义 |
| :--- | :--- | :--- |
| **`FVulkanBindlessDescriptorManager`** (`VulkanBindlessDescriptorManager.h:34-204`) | `RequiredPushDataSize = 256` B；默认 `MaxSamplerDescriptorCount = 2048`、`MaxResourceDescriptorCount = 768 * 1024`（786,432）；独立维护 `SamplerState` 与 `ResourceState`（各自持有 `FRHIHeapDescriptorAllocator`、`DescriptorSize`、`VkBuffer`、`MappedPointer`） | 256 B Push Data 覆盖所有着色器阶段全局根常量；768K 资源槽满足大世界 Nanite + VT + 光追全场景无绑定驻留 |
| **`FVulkanTransitionData`** (`VulkanBarriers.h:40-46`) | `ERHIPipeline SrcPipelines, DstPipelines` + `TRefCountPtr<FVulkanSemaphore> Semaphore`（跨队列）+ `VkEvent EventHandle`（Split Barrier）+ `TArray<FRHITransitionInfo>` | 直接内嵌于 `FRHITransition::GetPrivateData<FVulkanTransitionData>()` 尾部，免去堆外二次寻址 |
| **`FVulkanQueue`** (`VulkanQueue.h:27-183`) | 3 类 `EVulkanQueueType`：`Graphics(0)`, `AsyncCompute(1)`, `Transfer(2)`；每队列独占 `PendingSubmission` 与 `PendingInterrupt` 两条 `TSpscQueue<FVulkanPayload*>`，1 条 `VK_SEMAPHORE_TYPE_TIMELINE_KHR`（`NextTimelineSemaphoreValue` 初值 `1`，`CompletedTimelineSemaphoreValue` 初值 `0`） | 无锁单生产单消费队列保证 Submission Thread 与 Interrupt Thread 零互斥争用 |
| **`VulkanRHI::FMemoryManager` 小缓冲定长池** (`VulkanMemory.h:781-828`) | `BufferAllocationSize = 1 MB`、`UniformBufferAllocationSize = 2 MB`；6 档常用小缓冲池尺寸 `PoolSizes[] = {128, 256, 512, 1024, 2048, 8192}` B（枚举含 `E16k`），对应池块 `BufferSizes[] = {128K, 128K, 256K, 256K, 512K, 512K, 1M, 1M}` | 极大降低高频小缓冲与单帧 UniformBuffer 引起的子分配碎片与 `vkAllocateMemory` 调用数 |
| **`FVulkanHitGroupSystemParameters`** (`VulkanRayTracing.h:28-38`) | `FHitGroupSystemRootConstants RootConstants` + `uint32 BindlessHitGroupSystemIndexBuffer` + `uint32 BindlessHitGroupSystemVertexBuffer` + `uint32 BindlessUniformBuffers[32]`，后接 4B 对齐的 Loose Globals | 写入 SBT HitGroup Record（单条默认步幅上限 `r.Vulkan.RayTracing.MaxShaderGroupStride = 512` B），让 CHS 直接经 Bindless 索引读取几何顶点与材质 UB |
| **`FVulkanDiagnosticBuffer`** (`VulkanQueue.h:190-230`) | 每硬件队列独立持久化映射缓冲（`MarkerIn` / `MarkerOut` + 延长存活的 `ExtendedBreadcrumbAllocators`） | GPU 崩溃（`VK_ERROR_DEVICE_LOST`）后仍可读回每个硬件队列精确停驻的 RDG/RHI Breadcrumb 节点 |

---

## 3. 核心算法原理与数学公式

### 3.1 Sync2 全局屏障折叠与跨队列所有权转移

在 `VulkanBarriers.cpp:1394-1709` 中，开启 `r.Vulkan.AllowSynchronization2 = 1` 与 `r.Vulkan.UseMemoryBarrierOpt = 1`（均为默认）时，面对一批输入过渡集合 $\mathcal{T} = \{t_1, \dots, t_m\}$，`ConvertTransitionToBarriers` 将其分为两类处理：

1. **全局 `VkMemoryBarrier2` 折叠（半格并运算）**：对于所有 Buffer 过渡，以及满足**布局不变条件**（`oldLayout == newLayout`）的 Image 过渡，跳过构造独立的 `VkBufferMemoryBarrier2` / `VkImageMemoryBarrier2`，直接将其阶段与访问掩码折叠归并至单一全局屏障 `MemoryBarriers[0]`：
   $$
   S_{\text{src}} \leftarrow S_{\text{src}} \lor s_i^{\text{src}}, \qquad S_{\text{dst}} \leftarrow S_{\text{dst}} \lor s_i^{\text{dst}}, \qquad A_{\text{src}} \leftarrow A_{\text{src}} \lor a_i^{\text{src}}, \qquad A_{\text{dst}} \leftarrow A_{\text{dst}} \lor a_i^{\text{dst}}
   $$
   同时剥离仅在非写阶段无意义的冗余源访问位（`MergeBarrierAccessMask`），将原本 $O(m)$ 个独立驱动屏障对象压缩为 $O(1)$ 条全局内存屏障加少量真正发生 `oldLayout != newLayout` 的图像屏障。
2. **确定性布局映射取代旧版 `FVulkanLayoutManager`**：由于 UE 5.10 已全面切换至 RDG 显式状态驱动与 `VK_KHR_separate_depth_stencil_layouts`，任意非 `Unknown` 状态的图像布局直接由纯函数 $\mathcal{L}(\text{Texture}, \text{ERHIAccess})$（`FVulkanPipelineBarrier::GetDefaultLayout` / `GetDepthOrStencilLayout`）离线确定；仅在 `ERHIAccess::Unknown` 遗留路径下读取每纹理自身缓存的 `AllPlanesTrackedAccess[PlaneSlice]`，彻底消除了多线程并发录制命令缓冲时争抢全局布局表锁的瓶颈。
3. **跨队列所有权转移与 1→N / N→1 拆分**（`PatchCrossPipeTransitions`，`VulkanBarriers.cpp:1292-1560`）：
   - **1 → 1 跨队列（`Graphics` ↔ `AsyncCompute`）**：若图像非 `VK_SHARING_MODE_CONCURRENT` 且双队列族不同（`NeedsQueueFamilyOwnershipTransfers()`），在源队列 `BeginTransition` 发 Release 屏障（置 `dstAccessMask = 0`）并随后触发 `FVulkanTransitionData::Semaphore`，在目标队列 `EndTransition` 等待该信号量后发 Acquire 屏障（置 `srcAccessMask = 0`），且将布局转换合并进同一对 Release/Acquire 屏障中；对于 Buffer，依赖 Vulkan Maintenance9 约定免除所有权转移，仅对计算队列屏蔽不支持的图形管线阶段（`MaskSupportedAsyncFlags`）。
   - **1 → N 或 N → 1（涉及 `ERHIPipeline::All`）**：先在单一侧队列执行 Pre/Post 布局转换，再剥离布局变化单独执行所有权转移，保证双方队列只看见自身合法的管线阶段位。
   - **单队列 Split Barrier（`r.Vulkan.AllowSplitBarriers=1`）**：将 `BeginTransition` 映射为 `vkCmdSetEvent2(EventHandle, &DependencyInfo)`、`EndTransition` 映射为 `vkCmdWaitEvents2`，允许驱动在 Begin 与 End 之间调度无关 Pass 重叠执行。

### 3.2 双模式 Bindless 硬件描述符寻址模型

`VulkanBindlessDescriptorManager.{h,cpp}` 对两代 Vulkan 无绑定扩展提供统一抽象，由 `r.Vulkan.Bindless.PreferredExtension`（`0` = `DescriptorBuffer` 默认，`1` = `DescriptorHeap`）控制：

| 对比维度 | `VK_EXT_descriptor_buffer`（默认） | `VK_EXT_descriptor_heap`（次世代） |
| :--- | :--- | :--- |
| **管线创建标志** | `VK_PIPELINE_CREATE_2_DESCRIPTOR_BUFFER_BIT_EXT` | `VK_PIPELINE_CREATE_2_DESCRIPTOR_HEAP_BIT_EXT` / `VK_SHADER_CREATE_DESCRIPTOR_HEAP_BIT_EXT` |
| **布局与管线耦合** | 仍需预创建全局 `BindlessDescriptorSetLayouts` 与 `BindlessPipelineLayout` | **零 `VkDescriptorSetLayout` / 零 `VkPipelineLayout`**，按阶段通过 `VkDescriptorSetAndBindingMappingEXT` 将绑定映射至堆偏移或 Push Data |
| **命令缓冲绑定** | `vkCmdBindDescriptorBuffersEXT` + `vkCmdSetDescriptorBufferOffsetsEXT` | `vkCmdBindSamplerHeapEXT(&SamplerBindHeapInfo)` + `vkCmdBindResourceHeapEXT(&ResourceBindHeapInfo)` |
| **描述符写入方式** | `vkGetDescriptorEXT` 将原始硬件字节写入 CPU 影子/映射内存 `MappedPointer + Index * DescriptorSize` | 直接构造 `VkImageDescriptorInfoEXT` / `VkTexelBufferDescriptorInfoEXT` / `VkDeviceAddressRangeEXT` 写入堆内存 |
| **单帧临时 UB 传递** | 通过 `SingleUseUBDescriptorSetLayout` 分配单帧临时块（每块默认 `r.Vulkan.TempBlockSizeKB = 4096` KB） | `Binding0` 直接通过 Push Address 指向临时块设备地址（`GraphicsBindingMappingsWithPushAddr`） |

两种模式下，任意句柄 $h = (\text{Type}, \text{Index})$ 在堆内的字节偏移均为常数时间直算：

$$
\text{ByteOffset}(h) = h.\text{Index} \times \text{State}(\text{Type}).\text{DescriptorSize}
$$

且帧内短暂生成的临时描述符索引追加至当前 `FVulkanPayload::TransientDescriptors`，待对应 Timeline 值完成后由中断线程统一归还 `FRHIHeapDescriptorAllocator`，彻底免除 CPU-GPU 竞态。

### 3.3 多队列死锁免疫与 Timeline Semaphore 批提交算法

当多个队列（`Graphics` / `AsyncCompute` / `Transfer`）通过 Binary Semaphore 交叉同步时，若在源队列尚未将 `SignalSemaphore` 提交给内核前就先提交了等待该信号量的目标队列 Payload，Vulkan 规范会导致驱动死锁。`FVulkanQueue::SubmitQueuedPayloads`（`VulkanQueue.cpp:173-248`）通过集中维护全局已发射信号量表 `TMap<VkSemaphore, FBinarySemaphoreSignalInfo> SignaledSemas` 严格杜绝死锁：

1. **就绪判定（`CanBeProcessed`）**：对队首 `Payload` 的每一个非外部等待信号量 $s \in \text{WaitSemaphores}$，检查 $s \in \text{SignaledSemas}$；只要存在任意未发射信号量，立即中止本队列当前轮次扫描，交由 Submission Thread 轮询其他队列优先把源 Payload 提交出去；
2. **最小提交合并**：当 `Device.UseMinimalSubmits()`（`r.Vulkan.UseMinimalSubmits`）开启时，将相邻无独立等待/信号语义的 `Payload` 命令缓冲合并，减少系统调用；
3. **稀疏内存与单调 Timeline 递增**：若 `Payload->ReservedResourcesToCommit` 非空，先冲刷前置 `SubmitInfos`，通过 `vkQueueBindSparse` 完成预留缓冲/纹理的物理页映射，再为每个有效 `VkSubmitInfo` 挂载 `VkTimelineSemaphoreSubmitInfo` 并在末尾追加队列专属 Timeline Semaphore，分配严格递增目标值：
   $$
   v_{\text{payload}} = V_{\text{next}}, \qquad V_{\text{next}} \leftarrow V_{\text{next}} + 1
   $$
   同时把全部非外部 `SignalSemaphores` 注册进 `SignaledSemas`（附带 `{v_payload, QueueType}` 供 GPU Profiler 绘制精确跨队列等待箭头），最后一次性打包调用 `vkQueueSubmit` 并将退役追踪权移交 `PendingInterrupt` 队列。

### 3.4 瞬态堆统一对齐与 BLAS 两阶段压缩

1. **瞬态堆缓冲/图像混布对齐**（`VulkanTransientResourceAllocator.cpp:69-133`）：`FVulkanTransientHeapCache` 置 `bSupportsAllHeapFlags = true`，在单块专用 `VkDeviceMemory` 上创建一个覆盖全堆的多用途大 `VkBuffer`（包含 `Uniform|Vertex|Index|Indirect|UAV|Structured|SRV|RayTracingScratch` 标志），同时满足缓冲与图像混布的最小粒度对齐：
   $$
   A_{\text{heap}} = \max\!\big(\text{Limits.bufferImageGranularity},\; 256\big)
   $$
   每个瞬态纹理/缓冲的 `FVulkanAllocation` 直接复用该堆的 `InternalAllocation` 句柄并偏移 `HeapAllocation.Offset`，复用 `RHICore` 1D 堆区间别名引擎（详见 [`RenderCore` RDG](./rendercore-rdg.md) §3.4）。
2. **BLAS 条件筛选与两阶段 GPU 压缩**（`VulkanRayTracing.cpp:167-170, 1170-1327`）：
   - 仅当 `!bFastBuild && !bAllowUpdate && bAllowCompaction && r.Vulkan.RayTracing.AllowCompaction != 0` 且图元总数达到 `r.Vulkan.RayTracing.Compaction.MinPrimitiveCount`（默认 `128`）时，才在构建标志注入 `VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_COMPACTION_BIT_KHR`（避免小网格压缩元数据开销反超收益）；
   - **阶段 1**：`vkCmdBuildAccelerationStructuresKHR` 批量构建未压缩 BLAS → `AddAccelerationStructureBuildBarrier` → 从 `Device.AcquireCompactedSizeQueryPool` 借用查询池执行 `vkCmdWriteAccelerationStructuresPropertiesKHR(..., VK_QUERY_TYPE_ACCELERATION_STRUCTURE_COMPACTED_SIZE_KHR)` → `vkCmdCopyQueryPoolResults(..., VK_QUERY_RESULT_64_BIT | VK_QUERY_RESULT_WAIT_BIT)` 将精确压缩后字节数写回 GPU 输出缓冲（供读回分配紧缩目标缓冲）；
   - **阶段 2**：待紧缩目标 BLAS 创建后，调用 `vkCmdCopyAccelerationStructureKHR(..., VK_COPY_ACCELERATION_STRUCTURE_MODE_COMPACT_KHR)` 完成无 CPU 干预的 GPU 端压缩拷贝并释放原始未压缩缓冲，通常可节约 **40%–60%** BLAS 显存。

---

## 4. 运行逻辑与执行流

### 4.1 三段无锁多队列提交与中断回收流水线

```mermaid
flowchart LR
  REC["Parallel Workers / RHI Thread\nFVulkanCommandListContext 录制 VkCommandBuffer\n构造 FVulkanPayload (Wait/Signal Sema, CmdBufs, SyncPoints)"] --> Q_SUB["每队列无锁 TSpscQueue\nPendingSubmission\n(Graphics / AsyncCompute / Transfer)"]
  Q_SUB --> SUB_TH["FVulkanThread: Submission Thread\n循环轮询 3 队列 SubmitQueuedPayloads\n校验 SignaledSemas 防死锁 -> 批量 vkQueueSubmit + Timeline++"]
  SUB_TH --> GPU["GPU 三类硬件队列并行执行\n(Graphics / AsyncCompute / Transfer)"]
  SUB_TH --> Q_INT["每队列无锁 TSpscQueue\nPendingInterrupt"]
  GPU -. "硬件推进 VkSemaphore (Timeline Value)" .-> INT_TH["FVulkanThread: Interrupt Thread\nProcessInterruptQueue 轮询/阻塞等待 Timeline 值"]
  Q_INT --> INT_TH
  INT_TH --> CLEAN["按序退役已完成 Payload:\n回收 CommandBuffer / QueryPool / DescriptorPoolSetContainer\n释放 TransientDescriptors -> 触发 FVulkanSyncPoint::GraphEvent"]
```

> **线程退化保护**（`VulkanSubmission.cpp:153-160`）：仅当硬件支持 `VK_KHR_timeline_semaphore` 且 `GetNumWorkerThreads() > 6` 时，才会按 `r.Vulkan.Submission.UseSubmissionThread=1` 与 `UseInterruptThread=1` 创建两个专属操作系统线程；低核数移动端自动退化为 RHI 线程直接轮询提交与回收，避免线程上下文切换过载。

### 4.2 图形管线编译与 `VK_EXT_shader_object` / LRU 缓存决策流

```mermaid
flowchart TD
  REQ["请求图形管线状态\nFGraphicsPipelineStateInitializer"] --> SO_CHK{"Device 启用\nVK_EXT_shader_object?"}
  SO_CHK -- "是 (r.Vulkan.AllowShaderObject=1)" --> SO_MGR["FVulkanShaderObjectManager\n异步创建单阶段 VkShaderEXT 或\nCreateLinkedShaderObjects (需 Bindless)"]
  SO_CHK -- "否" --> CACHE_LK["FVulkanPipelineStateCacheManager\nFRWLock 查 GraphicsPSOLockedMap (FGfxPipelineDesc::CreateKey2)"]
  CACHE_LK -- "命中" --> BIND["绑定 VkPipeline\n更新 LRU 队列热度"]
  CACHE_LK -- "未命中" --> CHUNK["查 FVulkanChunkedPipelineCacheManager\n(分块磁盘/mmap 缓存) 或 GlobalPSOCache"]
  CHUNK --> GPL_CHK{"启用 VK_EXT_graphics_pipeline_library?"}
  GPL_CHK -- "是" --> GPL["按着色器阶段库独立预编译 + 快速链接"]
  GPL_CHK -- "否" --> MONO["vkCreateGraphicsPipelines 整管线创建"]
  GPL --> LRU["若 r.Vulkan.EnablePipelineLRUCache=1:\n超容量/显存上限则按 LRU 驱逐旧管线至磁盘"]
  MONO --> LRU
  SO_MGR --> EXEC["命令缓冲直接绑定着色器对象与动态状态\n(零单块组合 PSO 卡顿)"]
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（核实自 `VulkanRHI.Build.cs`）

| 依赖类型 | 模块 / 第三方库列表 | 条件与用途说明 |
| :--- | :--- | :--- |
| **`PrivateDependencyModuleNames`** | `Core`, `CoreUObject`, `ApplicationCore`, `Engine`, `RHI`, `RHICore`, `RenderCore`, `HeadMountedDisplay`, `PreLoadScreen`, `BuildSettings`, `TraceLog` | 全平台核心运行时依赖（`VulkanRHI` 对外仅通过 `IDynamicRHIModule` 与 `IVulkanDynamicRHI` 暴露，无 `PublicDependencyModuleNames`） |
| **Android 平台追加私有依赖** | `Launch`, `GoogleGameSDK`, `ArmlibGPUInfo` | 启用 `USE_ANDROID_VULKAN_SWAPPY=1` 帧节拍器与移动端 GPU 硬件识别 |
| **第三方静态依赖** | `Vulkan`（公共头文件暴露）、Windows 下 `AMD_AGS`、Windows/Linux 下 `NVAftermath`、Linux 下 `SDL3` | Vulkan SDK 头文件与崩溃诊断/WSI 运行时 |

### 5.2 上下游边界与跨线程同步契约

- **上游生产者**：[`RHI`](./rhi-core.md) 并行翻译作业（`FTranslateState`）在多个工作线程上分别获取独立的 `FVulkanCommandListContext`（从 `FVulkanQueue::AcquireCommandBufferPool` 借用线程私有 `VkCommandPool`）并行录制原生 `VkCommandBuffer`，通过 `RHICloseTranslateChain` 打包为 `FVulkanPlatformCommandList`（即 `TArray<FVulkanPayload*>`），随后经 `RHISubmitCommandLists` 推入对应 `FVulkanQueue::PendingSubmission`。
- **延迟销毁与多帧安全**：任何正在被 GPU 引用的 `VkBuffer`、`VkImage`、`VkPipeline` 或 `VkAccelerationStructureKHR` 绝不直接调用 `vkDestroy*`，而是统一入队至 `FVulkanDeferredDeletionQueue`，直到 Interrupt Thread 确认所有硬件队列的 `CompletedTimelineSemaphoreValue` 越过该资源最后使用帧的 Timeline 水位线后才真正销毁。
- **Swapchain 延迟获取（`r.Vulkan.DelayAcquireBackBuffer=1`）**：默认不在帧首调用 `vkAcquireNextImageKHR`（避免阻塞 Render Thread 等待显示扫描），而是先渲染到中间离屏图像，直到 `EndDrawingViewport` 临近 Present 时才获取真正后备缓冲并拷贝呈现。
- **第三方扩展与多模块交互**：`IVulkanDynamicRHI` 向 `OpenXR`、`DLSS/NGX` 等插件提供受控的 `VkInstance`/`VkDevice`/`VkQueue` 查询与扩展注册钩子（在 `FVulkanExtensions` 创建设备前注入所需实例/设备扩展列表）。

> **本引擎（`NewRustEngine`）对标参考**：对应本引擎 Vulkan 1.3 后端实现 [`engine-rhi-vulkan`](../../modules/engine-rhi-vulkan.md)（含 Sync2 全局屏障折叠、Timeline 多队列提交、Bindless 描述符与硬件光追支持）。详细差距剖析与改进项见 [差距分析与路线图](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（全部核实自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程作用 |
| :--- | :---: | :--- | :--- |
| `r.Vulkan.AllowSynchronization2` | `1` | `VulkanExtensions.cpp:66` | 启用 `VK_KHR_synchronization2` + 分离深度模板布局（并行命令缓冲录制前提） |
| `r.Vulkan.UseMemoryBarrierOpt` | `1` | `VulkanBarriers.cpp:17` | 将所有 Buffer 屏障及无布局变化 Image 屏障折叠为单条全局 `VkMemoryBarrier2` |
| `r.Vulkan.MaxBarriersPerBatch` | `-1`（不限） | `VulkanBarriers.cpp:27` | 正值时按每批上限拆分 `vkCmdPipelineBarrier2KHR`，规避特定驱动大批次异常 |
| `r.Vulkan.AllowSplitBarriers` | `0` | `VulkanBarriers.cpp:37` | `1` 启用基于 Sync2 `VkEvent` 的单队列异步拆分屏障 |
| `r.Vulkan.AllowDynamicRendering` | `1` | `VulkanExtensions.cpp:77` | 启用 `VK_KHR_dynamic_rendering` 移除传统 `VkRenderPass` / `VkFramebuffer` |
| `r.Vulkan.Bindless.PreferredExtension` | `0` | `VulkanBindlessDescriptorManager.cpp:28` | `0` 优先使用 `VK_EXT_descriptor_buffer`；`1` 优先使用 `VK_EXT_descriptor_heap` |
| `r.Vulkan.Bindless.MaxSamplerDescriptorCount` | `2048` | `VulkanBindlessDescriptorManager.cpp:12` | Bindless 采样器描述符堆槽位上限 |
| `r.Vulkan.Bindless.MaxResourceDescriptorCount` | `786432`（`768*1024`） | `VulkanBindlessDescriptorManager.cpp:20` | Bindless 资源描述符堆槽位上限 |
| `r.Vulkan.AllowAsyncCompute` | `1` | `VulkanDevice.cpp:27` | 允许创建独立 `AsyncCompute` 硬件队列 |
| `r.Vulkan.AllowTransferQueue` | `0` | `VulkanDevice.cpp:35` | 是否启用独立 `Transfer` 队列（默认关闭，以防跨队列所有权开销） |
| `r.Vulkan.Submission.UseSubmissionThread` / `UseInterruptThread` | `1` / `1` | `VulkanSubmission.cpp:137-149` | 启用专属无锁提交线程与 Timeline 中断回收线程（需 `WorkerThreads > 6`） |
| `r.Vulkan.UseMinimalSubmits` | `0` | `VulkanDevice.cpp:72` | 面向低端/单队列设备合并相邻 Payload 降低 `vkQueueSubmit` 次数 |
| `r.Vulkan.DelayAcquireBackBuffer` | `1` | `VulkanDevice.cpp:87` | 推迟 `vkAcquireNextImageKHR` 至 Present 阶段前，避免阻塞主帧渲染 |
| `r.Vulkan.TempBlockSizeKB` | `4096` | `VulkanDevice.cpp:65` | 单上下文临时块尺寸（KB），用于单次 UB 与暂存拷贝 |
| `r.Vulkan.AllowShaderObject` | `0` | `VulkanExtensions.cpp:101` | 启用 `VK_EXT_shader_object` 取代单块图形 PSO |
| `r.Vulkan.AsyncShaderObjectCompilation` | `1` | `VulkanShaderObjectManager.cpp:12` | 异步任务线程编译 `VkShaderEXT` 着色器对象 |
| `r.Vulkan.AllowGraphicPipelineLibrary` | `0` | `VulkanExtensions.cpp:110` | 启用 `VK_EXT_graphics_pipeline_library` 分段预编译与快速链接 |
| `r.Vulkan.EnablePipelineLRUCache` / `PipelineLRUSize` / `PipelineLRUCapactiy` | `0` / `512 MB`（PC） / `8192`（PC） | `VulkanPipeline.cpp:44-103` | PSO 内存有界 LRU 驱逐开关、字节上限与条目上限（Android 默认 `10 MB` / `2048`） |
| `r.Vulkan.RayTracing` | `1` | `VulkanExtensions.cpp:50` | 启用 Vulkan KHR 硬件光线追踪扩展 |
| `r.Vulkan.RayTracing.AllowCompaction` / `Compaction.MinPrimitiveCount` | `1` / `128` | `VulkanRayTracing.cpp:18-30` | BLAS 压缩总开关与最小三角形数门槛 |
| `r.Vulkan.RayTracing.MaxShaderGroupStride` | `512` | `VulkanRayTracing.cpp:33` | SBT 单条 Shader Group Record 分配步幅（字节） |

### 6.2 源码核实锚点索引

- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanBindlessDescriptorManager.{h,cpp}`（`EBindlessType` 双模式、`RequiredPushDataSize=256`、768K 槽位上限）
- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanBarriers.{h,cpp}`（`ProcessTransitionSync2`、`PatchCrossPipeTransitions`、`AddMemoryBarrier` 全局屏障折叠）
- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanSubmission.{h,cpp}` 与 `VulkanQueue.{h,cpp}`（`FVulkanPayload`、`FVulkanSyncPoint`、`FVulkanThread`、`SubmitQueuedPayloads` 死锁免疫校验与 Timeline 推进）
- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanMemory.h:89-180, 725-830`（`FMemoryManager`、定长小缓冲池表与 `FVulkanResourceHeap`）
- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanTransientResourceAllocator.{h,cpp}`（单堆统一 `bufferImageGranularity` 对齐与混布别名）
- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanShaderObjectManager.{h,cpp}` 与 `VulkanPipeline.cpp:44-120`（`VK_EXT_shader_object`、`VK_EXT_graphics_pipeline_library` 与 LRU 缓存）
- `[UE5.10] Engine/Source/Runtime/VulkanRHI/Private/VulkanRayTracing.{h,cpp}`（`FVulkanHitGroupSystemParameters`、BLAS 构建/查询/压缩两阶段流水线与 TLAS 瞬态视图）
