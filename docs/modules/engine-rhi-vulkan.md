# `engine-rhi-vulkan` — Vulkan 设备、队列与资源退役

- **所属层级**　Layer 2
- **Crate 路径**　[`crates/engine-rhi-vulkan`](../../crates/engine-rhi-vulkan/Cargo.toml)
- **实现入口**　[rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) · [commands.rs](../../crates/engine-rhi-vulkan/src/commands.rs) · [memory.rs](../../crates/engine-rhi-vulkan/src/memory.rs) · [swapchain.rs](../../crates/engine-rhi-vulkan/src/swapchain.rs) · [validation.rs](../../crates/engine-rhi-vulkan/src/validation.rs)

## 职责与边界

这里把 RHI 命令翻译为 Vulkan 操作，并管理交换链、内存、描述符和提交。图上的依赖由 RDG 声明，后端负责按实际设备能力执行并反馈完成值。

## 数据流与生命周期

创建时协商特性与队列。提交时把帧包和外部依赖转成信号、等待与屏障。只有实际完成值越过最后使用点后才归还命令池、上传切片、描述符及绑定对象。

### 协作模块与运行条件

`engine-rhi-vulkan` 是 `engine-rhi` 在现代 Vulkan 1.4/1.3 上的后端实现（`MAX_FRAMES_IN_FLIGHT = 2`），核心架构包含六大支柱：

1. **Vulkan 1.4/1.3 能力协商与无 RenderPass 管线**　双端支持 1.4 时协商 `VK_API_VERSION_1_4`（否则回退 `VK_API_VERSION_1_3`），以 RAII 守卫防止部分初始化泄漏；基于 `Dynamic Rendering`、`Synchronization2`、`Timeline Semaphore`、`Buffer Device Address (BDA)` 与 `Descriptor Indexing` 运行，并利用 `maintenance5`（1.4 核心或 `VK_KHR_maintenance5`）实现 `PipelinePool` 内联 `VkShaderModuleCreateInfo`。
2. **3 队列 + 4 Timeline Semaphores 异步提交线程（`RhiThread`）**　后台线程独占 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线延迟销毁队列，以单调提交序号 `total_submitted % MAX_FRAMES_IN_FLIGHT` 索引帧槽，支持 `VK_KHR_swapchain_maintenance1` 无停顿重建、`VK_KHR_present_wait2` + `VK_KHR_present_id2` 帧步调与 `VK_KHR_present_mode_fifo_latest_ready`。
3. **全局唯一 `PipelineLayout`**　全管线共享单一 Bindless Set 0、128 B Push Constants 与 64-bit BDA，无需逐材质或逐 Pass 绑定描述符集。
4. **并发命令池与瞬态别名堆**　`WorkerCommandPools` 按工作线程和帧槽隔离次级命令缓冲，预分配部分无锁获取。`TransientMemoryHeap` 遵循 `bufferImageGranularity`，分别管理线性缓冲和最优平铺图像。
5. **Sync2 全局内存屏障折叠与硬件校准剖析（`GpuProfiler`）**　复写式将内存屏障、Buffer 屏障与同布局图像屏障按位或折叠为栈内联 `Option<VkMemoryBarrier2>`；支持 `Isolated` / `Overlap` 双模式、`will_sample(frame_index)` 周期采样及 `VK_KHR_calibrated_timestamps`（EXT 回退 → 队列相对原点）CPU↔GPU 时钟锚定。
6. **双阶硬件光追（`ray_tracing` + `mega`）**　支持标准 `VK_KHR_acceleration_structure` 与原生 `ash::nv` CLAS / PTLAS 增量构建。

### 同步与资源契约

#### 创建失败与命令池复用

[渲染线程初始化](../../crates/engine-runtime/src/render_thread/worker.rs)先创建 `BindlessHeap`，再按工作线程数创建[次级命令池](../../crates/engine-rhi-vulkan/src/commands/pools.rs)。每个原生池、布局和采样器一旦创建就交给所属对象管理。后续分配失败时，已创建的句柄走正常析构路径。工作线程数为零或主机表预留失败时，在创建命令池前返回错误。

每个工作线程的每个帧槽预分配 8 个次级命令缓冲。耗尽后按 4 个一组扩容，复用时保留。渲染线程等到前次使用该槽的图形时间线完成，才在派发录制任务前重置该槽。空闲槽跳过 `vkResetCommandPool`，失败时保留游标供重试，其他槽不受影响。

#### 3 队列与 4 Timeline Semaphores 生命周期不变量

- **三硬件队列优选与锁自动合并**　优先发现独立 `Graphics`、无图形位的 `AsyncCompute` 与纯 DMA `Transfer` 队列族。队列族回退共享时，`transfer_lock()` 自动复用对应共享队列互斥锁。
- **第 4 条局部 `fork_timeline` 不变量（`src/rhi_thread/submit.rs`、`src/rhi_thread/batch.rs`）**
  1. `graphics_timeline` 每帧仅递增 1，且仅在该帧最后一个 `Graphics` 批次（`last_gfx_idx`）提交时 Signal；`DeferredDeletionQueue`、Bindless 槽回收与 `StagingRingBuffer` 尾指针推进全部锚定该帧号。
  2. `compute_timeline` 与 `transfer_timeline` 承担异步队列向其他队列的通知。
  3. 帧中段 `Graphics` 批次向 `AsyncCompute` 或 `Transfer` 分叉（Fork）时，递增并 Signal 专有的 **`fork_timeline`**，避免提前 Signal `graphics_timeline` 导致 CPU 侧误判整帧完结而回收后半帧在用资源。
- **帧槽与时间线等待**　每个 `FrameSlot` 按需持有图形、传输与专用异步计算（`Option<BatchPool>`）命令池、时间戳、图像可用信号量和上次提交的三条时间线目标，由单调计数 `total_submitted % MAX_FRAMES_IN_FLIGHT` 索引。复用或同步提交优先检查已完成的图形时间线快速路径，必要时一次 `vkWaitSemaphores` 等待三条时间线。`VulkanDevice::completed_graphics_timeline` 返回 `Result<u64>`，查询失败直接报错而非误判完成。
- **呈现、围栏回收与无停顿重建**　支持 `VK_KHR_swapchain_maintenance1`（或 `EXT` 回退）时，`render_done` 信号量从围栏退役池动态借出并附带 `VkSwapchainPresentFenceInfoKHR`；窗口缩放重建将旧交换链及在途围栏迁入延迟退役列表而不调用 `device.wait_idle()`，支持兼容呈现模式热切与异常中止 `release_image` 归还；缺失该扩展时回退每图像独占信号量 + `wait_idle()`。同时支持 `VK_KHR_present_id2` 与 `VK_KHR_present_wait2` 时，可按 `PresentPacing::MaxFramesQueued` 限流（基准默认 `Uncapped`）。最小化时暂停呈现，单次获取图像最多等 `100 ms`，遇 `ERROR_OUT_OF_DATE_KHR` 最多立即重建并重试一次；`composite_alpha` 按表面实际支持位选择。
- **回执与关停**　同步提交、刷新和交换链交接同时等待回执与 RHI 线程退出通知。提交失败时先记录首个错误（阻止后续调用在预留时间线前继续排队），再向同步调用者返回原始 Vulkan 错误并断开退出通知通道唤醒其他等待者。已发送的回执优先消费。退出通知只表示工作线程停止处理请求，资源回收仍须等待 GPU 排空（由 `rhi_reply_` 纯 CPU 单元测试覆盖）。

#### 全局唯一 `BindlessHeap` + 64-bit BDA 管线布局

全引擎 Graphics 与 Compute 管线共享同一 `VkPipelineLayout`：
- **Push Constants**　`128 Bytes`（`stageFlags = ALL`）。
- **Set 0（`PARTIALLY_BOUND | UPDATE_AFTER_BIND | UPDATE_UNUSED_WHILE_PENDING`）**
  - `Binding 0`：`SAMPLED_IMAGE[4096]`，布局按采样用途选择，可用通用、着色器只读或深度只读布局。
  - `Binding 1`：`STORAGE_IMAGE[1024]`（`GENERAL`）；
  - `Binding 2`：`SAMPLER[64]`（预绑 4 个全局采样器：`0 = Linear+Repeat+8xAniso`、`1 = Nearest+Clamp`、`2 = Linear+Clamp+8xAniso` [SVT 带边框图集]、`3 = Linear+Clamp`）。
- **共享模式与硬件 DCC 保护**　所有 `GpuBuffer` 启用 `SHADER_DEVICE_ADDRESS` 与跨唯一队列族 `CONCURRENT`。非深度图像启用 `CONCURRENT`，**Depth/Stencil 图像始终保持 `EXCLUSIVE`** 以保留硬件 Hi-Z / Delta Depth Compression。

[瞬态堆](../../crates/engine-rhi-vulkan/src/resources/images.rs)使用独立的非零编号标识物理分配，图像和缓冲缓存都用它区分同偏移的不同堆。设备审计的编号只用于资源账本，关闭审计不影响缓存键。

[描述符槽](../../crates/engine-rhi-vulkan/src/resources/bindless.rs)按绑定分别管理。批量登记按采样、存储的固定顺序锁住所需的表，先校验布局和双方可用数量，再一起预留。释放状态锁后才更新设备描述符。容量不足时读取实际完成值、回收并重试一次，仍不足则带需求量和余量返回错误。只有活跃槽可进入待回收队列，完成值到达后才按原顺序进入空闲表。关闭资源审计时也拒绝未分配、已退役或空闲槽的重复归还。槽号是传给着色器的裸 `u32`，复用后无法凭编号分辨新旧所有者。调用方须在退役时清除旧引用，禁止迟到的通知再次归还同一编号。

[时间线](../../crates/engine-rhi-vulkan/src/device/mod.rs)的写入归 RHI。`reserved_graphics_timeline()` 返回已预留的最后一帧，可用来安排旧资源的退役。`completed_graphics_timeline()` 读取 GPU 实际进度，决定何时允许复用。录制中的预测值只用于当前提交的资源。满槽时不阻塞等待尚未入队的帧。

#### 瞬态堆重用与绑定检查

[渲染内核重排瞬态资源](../../crates/engine-render-core/src/gpu_scene/transient_pools/mod.rs)时按堆汇总最大对齐和候选内存类型交集。[堆分配器](../../crates/engine-rhi-vulkan/src/resources/images.rs)把请求限定到首个兼容的设备本地内存类型。`memory_type_bits` 保留初始候选集合，重用时调用 `supports_binding` 检查本次允许的类型是否包含已分配的类型，并验证物理基址对齐。条件不满足时由渲染内核更换堆，原堆依旧按时间线退役。

图像与缓冲绑定前再次检查设备、堆类别、实际类型、对齐和字节区间。最优平铺图像使用非线性堆，缓冲使用线性堆。对齐或区间终点溢出时 `range()` 返回空区间，`bind_into_heap` 携带资源名返回错误，不向驱动提交无效绑定。

#### `StagingRingBuffer` 与双路径图像上传

- **`StagingRingBuffer`**　维护单调 `u64` 的 `head` 和 `tail` 游标；按 `head % capacity` 对齐物理偏移，连续尾空间不足时回绕，空环可立即回收对齐/跨界空隙以接受整环大小的单个请求；同图形时间线目标的多次提交合并至末游标，回收时二分查找。
- **`stage_required`**　用于已发布地址的网格与 DAG 元数据。环空间不足时分配独立上传缓冲并交 `DeferredDeletionQueue` 在同一时间线值后回收，可延期页/纹理请求仍受预算限制。
- **双路径纹理上传**　全新图像（`old_layout == Undefined`）经 `transfer_queue` 异步 DMA，再转入 `SHADER_READ_ONLY_OPTIMAL`。常驻图集瓦片（如 SVT 物理页）等上帧采样结束后原地拷贝。两者的图形序言和帧首等待都放在[首个实际提交到图形队列的批次](../../crates/engine-rhi-vulkan/src/rhi_thread/batch.rs)。缺少专用队列时，这可能是逻辑上的计算或传输批次。整帧完成值始终由末尾的图形批次发出。

#### Sync2 全局内存屏障折叠（`src/convert/barriers.rs`）

`build_vk_barriers_into` 复写调用方持有的 `Vec<VkImageMemoryBarrier2>` 暂存缓冲，将同一 `BarrierPlan` 内的所有 `MemoryBarrierDesc`、`CONCURRENT` `BufferBarrierDesc` 以及同布局 `ImageBarrierDesc`（`old_layout == new_layout`）按位或聚合 `(src_stage, src_access, dst_stage, dst_access)` 后折叠为栈内联 `Option<VkMemoryBarrier2>`；仅在发生图像布局转换时才追加图像屏障条目。

#### 原生 `ash::nv` CLAS 与 PTLAS（`src/mega.rs`）

- 直接复用 `ash::nv::cluster_acceleration_structure` 与 `ash::nv::partitioned_acceleration_structure` 绑定（描述符步长见 [数据结构与 ABI](../data-structures-and-abi.md)）：`NvIndirectBuild` 支持 `IMPLICIT_DESTINATIONS` / `EXPLICIT_DESTINATIONS`、`MOVE_OBJECTS`、自定义 32-bit `clusterID` 与 GPU 间接 `count_address`；`PtlasTopLevel::prepare_indirect_from` 支持原地更新（`src_as = dst_as`）与双缓冲异地更新，`address` 直接供 `RayQuery` 消费；非 PTLAS 硬件由 `RayTopLevel::prepare_from_gpu_buffer` 提供 `ALLOW_UPDATE` KHR TLAS Refit 并以不透明 `TlasRefitHandle` 封装底层句柄。
- **PTLAS 容量与驱动校验**　按需扩容至峰值 `131,072` 静态槽 + `65,536` 动态槽（共 `196,608` 实例）。分配或扩容前，`PtlasDevice::build_sizes` 按 [Vulkan VUID-10535](https://docs.vulkan.org/refpages/latest/refpages/source/VkPartitionedAccelerationStructureInstancesInputNV.html) 校验 `partition_count + max_instance_in_global_partition <= maxPartitionCount`（峰值需设备 `maxPartitionCount >= 256 + 65,536 = 65,792`），并可通过 `ptlas_` 单元测试在支持设备上无分配探查 [显存需求](https://docs.vulkan.org/refpages/latest/refpages/source/vkGetPartitionedAccelerationStructuresBuildSizesNV.html) 与最高槽 ID `196607` 回读。
- **Sync2 构建阶段契约**　[NV 簇构建](https://docs.vulkan.org/refpages/latest/refpages/source/vkCmdBuildClusterAccelerationStructureIndirectNV.html) 的 `srcInfosArray` 与 [NV 分区构建](https://docs.vulkan.org/refpages/latest/refpages/source/vkCmdBuildPartitionedAccelerationStructuresNV.html) 的 `srcInfos` 及各自 `srcInfosCount` 须在 `ACCELERATION_STRUCTURE_BUILD_KHR` 阶段按 `INDIRECT_COMMAND_READ` 读取；临时区使用加速结构读写访问，结果使用加速结构写访问；[簇命令结构](https://docs.vulkan.org/refpages/latest/refpages/source/VkClusterAccelerationStructureCommandsInfoNV.html) 的 `dstAddressesArray` 在隐式目标模式下输出地址，在显式搬移模式下提供目标地址。

#### 标准 KHR 三角形 BLAS 与姿态共享（`src/ray_tracing.rs`）

- **静态网格**　`KhrBlas::build_static(device, positions, indices, opaque)` 按 `PREFER_FAST_TRACE` 构建。首次构建临时缓冲可由 `take_static_scratch` 移交时间线退役队列。
- **动态网格与模板共享**　`KhrBlasIndices::new` 上传只读 `u32` 索引并校验非空三元组及最大索引；`KhrBlasTemplate::new(&indices, vertex_count, opaque)` 查询一次[构建尺寸](https://docs.vulkan.org/refpages/latest/refpages/source/vkGetAccelerationStructureBuildSizesKHR.html) 并持有一份覆盖构建/更新的对齐临时缓冲；`KhrBlas::build_dynamic(&template, positions)` 为每份姿态分配独立顶点与加速结构存储并通过 `Arc` 共享模板的索引和临时缓冲。共享临时缓冲的构建须拆分为独立命令，禁止同一命令多个 `pInfos` 重叠临时区（[构建与同步约束](https://docs.vulkan.org/refpages/latest/refpages/source/vkCmdBuildAccelerationStructuresKHR.html)）。
- **同步、原地更新与审计**　`AccelerationBuild::record` 在每条命令后发出 `ACCELERATION_STRUCTURE_BUILD_KHR` 加速结构读写屏障（`SHADER_WRITE` 仅配合含 `COMPUTE_SHADER` 的目标阶段，符合 [VUID-03909](https://docs.vulkan.org/spec/latest/chapters/synchronization.html#VUID-VkMemoryBarrier2-srcAccessMask-03909)）。动态构建启用 `PREFER_FAST_BUILD | ALLOW_UPDATE`，`refit(positions)` 复原同顶点数量/拓扑/不透明标志且须在上次读取提交完成后写入 `CpuToGpu` 顶点内存。资源校验开启时，`KhrBlasPool::declare` 按本帧活跃网格登记一次 `KhrBlasIndices`，仅对发生构建/更新的模板登记临时区，由 `KhrBlasBuild::validate` 在提交时复核设备地址、临时缓冲范围和加速结构句柄。

`submit_and_wait_notified` 在入队成功后立即把已保留时间线交给渲染线程，之后才等回执。接收前失败可以取消首次使用，接收后失败仍须保留槽位和退役责任。

## 修改与扩展

[同步阶段转换](../../crates/engine-rhi-vulkan/src/convert.rs)将光栅化前着色阶段集合映射到 `VK_PIPELINE_STAGE_2_PRE_RASTERIZATION_SHADERS_BIT`。它按设备支持的阶段展开，覆盖网格着色器并避免给缺少 Mesh 扩展的设备指定该扩展位。见 [Vulkan 同步阶段定义](https://docs.vulkan.org/refpages/latest/refpages/source/VkPipelineStageFlagBits2.html)。

新增设备特性先列出协商条件和不支持时的路径，再补齐创建、命令转换、错误上报与销毁。交换链尺寸变化或最小化时要保留旧提交的依赖，避免覆盖仍在使用的内存。

### 子系统布局

| 子系统 | 入口文件 | 核心职责 |
| :--- | :--- | :--- |
| **设备与时钟** | `src/device/mod.rs`、`src/vulkan_interop.rs` | Vulkan 1.4/1.3 探针、多队列创建、`VulkanRhiDevice` 适配、`VK_KHR_calibrated_timestamps` 与 NGX 原生互操作 |
| **提交与呈现** | `src/rhi_thread.rs`、`src/swapchain.rs`、`src/batch_pool.rs` | 四时间线 `RhiThread`、`FrameSlot`、回执/关停同步、交换链围栏退役池、主 CB 与 `DEVICE_ONLY` Event 池 |
| **内存与资源** | `src/memory.rs`、`src/resources/mod.rs` | `gpu-allocator` 单锁分配、`VK_EXT_memory_budget`、`GpuBuffer`/`GpuImage`/`TransientMemoryHeap`/`BindlessHeap`/`StagingRingBuffer`/`DeferredDeletionQueue` |
| **命令、屏障与管线** | `src/commands.rs`、`src/convert/barriers.rs`、`src/pipelines.rs` | `WorkerCommandPools`、`SecondaryRecorder`、Sync2 全局屏障折叠、`PipelinePool` 与 `.vkcache` 磁盘缓存 |
| **剖析与校验** | `src/profiler.rs`、`src/validation.rs` | `GpuProfiler` 硬件时间戳解析、代际资源存活账本、BDA 区间树、别名校验与 BC 拷贝足迹审计 |
| **硬件光线追踪** | `src/ray_tracing.rs`、`src/mega.rs` | KHR 静态/动态 BLAS 模板与共享暂存池；NV CLAS / PTLAS / KHR TLAS 封装与不透明 `TlasRefitHandle` |

## 验证与排障

PTLAS 与三角簇求交测试使用 [engine-shader-build](engine-shader-build.md) 的生产编译选项，追加 `spvRayQueryKHR`，入管线前核对 TLAS 与输出地址共 16 B。

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

运行 `cargo test --locked -p engine-rhi-vulkan` 后核对真机日志的 `live=0`、`faults=0` 和有效提交数。队列停滞时沿信号值回溯等待链，区分 CPU 帧槽等待与 GPU 时间。

[内存账本真机用例](../../crates/engine-rhi-vulkan/src/memory/tests.rs)覆盖类型筛选、无可用类型、非法绑定和共享堆退役。[上传与提交真机用例](../../crates/engine-rhi-vulkan/src/rhi_thread/tests.rs)在关闭资源审计时验证重复退役不会提前或重复回收描述符槽。

### 关联文档

- 后端无关 RHI 抽象契约：[engine-rhi.md](engine-rhi.md)
- 多队列 RDG 编译器：[engine-rdg.md](engine-rdg.md)
- 渲染核心持久 `GPUScene` 与 `RayScene`：[engine-render-core.md](engine-render-core.md)
- 跨语言与硬件加速结构 ABI：[../data-structures-and-abi.md](../data-structures-and-abi.md)
