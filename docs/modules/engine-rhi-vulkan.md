# `engine-rhi-vulkan` — Vulkan 1.4/1.3 多队列后端、Bindless+BDA、Sync2 折叠与原生 NV CLAS/PTLAS

- **所属层级**：Layer 2 — 渲染硬件接口与图编译层（Modern Vulkan 1.4 / 1.3 Production Backend）
- **Crate 路径**：`crates/engine-rhi-vulkan`
- **工作区依赖**：`engine-core`、`engine-rhi`、`engine-telemetry`（外部依赖 `anyhow`、`bytemuck`、`ash` git `master` [0.39-dev / Vulkan 1.4.352]、`gpu-allocator` git `ash-next`、`raw-window-handle 0.6`、`crossbeam-channel`、`serde`、`serde_json`）。

---

## 1. 模块职责与系统定位

`engine-rhi-vulkan` 是 `engine-rhi` 在现代 Vulkan 1.4 / 1.3 上的生产级实现（`MAX_FRAMES_IN_FLIGHT = 2`），建立在六大架构支柱之上：

1. **Vulkan 1.4 协商 + Vulkan 1.3 洁净回退**：启动时探测 Loader 与物理设备版本，双端支持 1.4 时协商 `VK_API_VERSION_1_4`（否则无损回退 `VK_API_VERSION_1_3`），并以 RAII 守卫杜绝部分初始化句柄泄漏；强制启用 `Dynamic Rendering`、`Synchronization2`、`Timeline Semaphore`、`Buffer Device Address (BDA)` 与 `Descriptor Indexing`（零传统 `VkRenderPass` / `VkFramebuffer` 对象）；启用 `maintenance5`（1.4 核心或 1.3 `VK_KHR_maintenance5`）实现 `PipelinePool` 内联 `VkShaderModuleCreateInfo` 零临时着色器模块创建与零拷贝对齐 SPIR-V 解码。
2. **3 队列 + 4 Timeline Semaphores 异步提交线程（`RhiThread`）**：专职后台线程独占 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线门控延迟销毁队列，采用单调提交序号 `total_submitted % MAX_FRAMES_IN_FLIGHT` 索引帧槽（与 `RenderWorker::submission_seq` 对齐，支持同帧多视口提交零冲突）、可复用提交/屏障暂存缓冲与快速路径时间线轮询；并在交换链侧支持 `VK_KHR_swapchain_maintenance1`（EXT 回退 → 传统 `wait_idle`）、`VK_KHR_present_wait2` + `VK_KHR_present_id2` 帧步调与 `VK_KHR_present_mode_fifo_latest_ready`。
3. **全局唯一 `PipelineLayout`（单 Bindless Set 0 + 128 B Push Constants + 64-bit BDA）**：彻底废除逐材质/逐 Pass 的 `VkDescriptorSet` 分配与绑定。
4. **无锁二维 `WorkerCommandPools` 与线性/非线性隔离 `TransientMemoryHeap`**：支持任务线程池并发录制次级光栅/计算命令缓冲（空闲工作槽跳过 `vkResetCommandPool`），并严格遵循 Vulkan `bufferImageGranularity` 分离绑定瞬态 Buffer 与 `OPTIMAL` Image 物理别名堆。
5. **零分配 Sync2 全局内存屏障折叠与硬件校准时间戳剖析（`GpuProfiler`）**：复写式将同批内存屏障、Buffer 屏障与同布局图像屏障按位或折叠为栈内联 `Option<VkMemoryBarrier2>`；支持 `Isolated` / `Overlap` 双模式、`will_sample(frame_index)` 周期性采样判定（非采样帧保持并行次级计算录制）以及 `VK_KHR_calibrated_timestamps`（EXT 回退 → 队列相对原点）CPU↔GPU 统一时钟锚定导出。
6. **双阶光线追踪硬件层（`ray_tracing` + `mega`）**：同时支持标准 `VK_KHR_acceleration_structure` 与原生 `ash::nv::cluster_acceleration_structure`（全原语：`BUILD_TRIANGLE_CLUSTER`、`IMPLICIT_DESTINATIONS`、`MOVE_OBJECTS`、间接 `count_address`）及 `ash::nv::partitioned_acceleration_structure`（空间分区 PTLAS）增量构建，零手写 C-ABI 结构体或手工函数指针转换。

---

## 2. 真实源码目录结构

```text
crates/engine-rhi-vulkan/src/
├── lib.rs                      # 公共导出门面与 MAX_FRAMES_IN_FLIGHT = 2
├── device/                     # VulkanDevice 生命周期与 1.4/1.3 多队列初始化
│   ├── mod.rs & clock.rs       # VulkanDevice、RAII 守卫与 VK_KHR_calibrated_timestamps 跨时钟锚定
│   ├── probe.rs & logical.rs   # 实例/物理设备/队列族探针与 Vulkan 1.4/1.3 能力查询及逻辑设备创建
│   └── rhi_adapter.rs          # VulkanRhiDevice: RhiDevice 后端无关适配器
├── batch_pool.rs               # 按 (queue_family, frame_slot) 管理的 Primary CB 与按实际批次需求增长的 DEVICE_ONLY Event 池
├── memory.rs & memory/inventory.rs    # 单锁 DeviceMemory (gpu-allocator)、VK_EXT_memory_budget 与 MemoryClass 统计账单
├── pipelines.rs                # PipelinePool (maintenance5 内联 ShaderModuleCreateInfo + 1.3 回退, 脏标记去重磁盘 .vkcache)
├── swapchain.rs & swapchain/   # VulkanSwapchain 生命周期、present_wait2/id2 与 FIFO_LATEST_READY
│   └── surface.rs & retirement.rs  # 跨平台 Surface/格式/缩放选择与 swapchain_maintenance1 零 wait_idle 围栏信号量退役池
├── profiler.rs & profiler/tests.rs     # GpuProfiler Isolated/Overlap 双模式、will_sample 周期判定与校准时钟解析
├── resources/                  # GpuBuffer(buffer.rs), GpuImage & TransientMemoryHeap(images.rs), BindlessHeap(bindless.rs), StagingRingBuffer(staging.rs), DeferredDeletionQueue(deletion.rs)
├── commands/                   # WorkerCommandPools 无锁二维池（空闲槽跳过重置）、SecondaryRecorder 与 VulkanImmediateEncoder
├── convert.rs & convert/barriers.rs    # RHI <-> ash::vk 映射与零分配 Sync2 全局单 VkMemoryBarrier2 折叠器 (`build_vk_barriers_into`)
├── rhi_thread.rs & rhi_thread/ # 独立提交线程与帧生命周期
│   ├── frame_slot.rs           # FrameSlot（按需分配 compute 池）、FrameTimelines 与多队列联合等待
│   ├── replies.rs              # 同步提交、刷新与交换链交接的回执和线程退出通知
│   ├── submit.rs & batch.rs    # 四条时间线提交、单调提交槽位、可复用暂存缓冲、多队列批次录制与 GPU 排空
│   ├── record.rs & uploads.rs  # 批次命令录制（复用屏障暂存）与纹理上传（Sync2 Stage::NONE）
│   ├── present.rs              # 交换链重建、围栏回收、获取、拷贝与呈现
│   └── tests.rs                # 回执与关停、分配回绕、跨队列提交、校准时钟与同帧号多提交回归
├── validation.rs & validation/ # ResourceValidation 代际资源存活账本、BDA 区间树与逐帧审计
│   ├── frame.rs & audit.rs     # 帧内资源导入、别名区间校验与 CompiledPassSubmit 预折叠审计
│   ├── images.rs               # 图像拷贝字节足迹与 BC 块边界校验
│   └── tests.rs                # 代际、BDA、别名与压缩拷贝回归测试
├── ray_tracing.rs & ray_tracing/tests.rs   # VK_KHR_acceleration_structure 设备探测、KhrBlasIndices、KhrBlas 与构建和更新命令
├── mega/                       # 基于 ash::nv 的 VK_NV_cluster_acceleration_structure 与 VK_NV_partitioned_acceleration_structure、RayTopLevel 与不透明 TlasRefitHandle
└── vulkan_interop.rs           # 供 render-ngx 原生 SDK 使用的窄原始句柄桥接层
```

---

## 3. 核心架构机制与精确契约

### 3.1 3 队列与 4 Timeline Semaphores 生命周期安全不变量

- **三硬件队列优选与锁自动合并**：`VulkanDevice` 优先发现独立的 `Graphics`、不含图形位的专用 `AsyncCompute` 以及纯 DMA `Transfer` 队列族；当硬件队列族回退共享时，`transfer_lock()` 自动借用对应共享队列互斥锁，严格满足外部同步规范且零死锁。
- **第 4 条局部 `fork_timeline` 不变量（`rhi_thread/submit.rs` / `rhi_thread/batch.rs`）**：
  1. `graphics_timeline` **严格每帧仅递增 1**，且**唯独在该帧最后一个 Graphics 批次（`last_gfx_idx`）提交时才在 GPU 上 Signal**——全引擎所有 `DeferredDeletionQueue`、Bindless 槽位回收与 `StagingRingBuffer` 尾指针推进全部锚定该帧号；
  2. `compute_timeline` 与 `transfer_timeline` 承担异步队列向其他队列的通知；
  3. 当一帧包含多个 Graphics 批次并在帧中段向 `AsyncCompute` 或 `Transfer` 分叉（Fork）时，**中间 Graphics 批次绝不提前 Signal `graphics_timeline`**，而是递增并 Signal `RhiThread` 专有的第 4 个时间线信号量 **`fork_timeline`**，严防 CPU 侧误判整帧提前完结而销毁后半帧仍在使用的资源。

- **帧槽与交换链图像的独立生命周期**。每个 `FrameSlot` 按需拥有图形、传输与专用异步计算（`Option<BatchPool>`）命令池、时间戳、图像可用信号量和上次提交的三条时间线目标，并由单调提交计数 `total_submitted % MAX_FRAMES_IN_FLIGHT` 索引。复用该槽或同步提交时优先检查已完成的图形时间线快速路径，必要时再通过一次 `vkWaitSemaphores` 等待三条时间线，未参与的队列目标为零。刷新时汇总各队列最大目标，待完成后按图形时间线顺序解析时间戳并回收退役交换链。`VulkanDevice::completed_graphics_timeline` 返回 `Result<u64>`，查询失败时向调用者报告错误，避免回收逻辑把失败解释成已完成帧。
- **呈现、围栏回收与无停顿重建**。支持 `VK_KHR_swapchain_maintenance1`（或 `EXT` 回退）时，`render_done` 信号量从围栏退役池动态借出并附带 `VkSwapchainPresentFenceInfoKHR`，确保严格满足规范复用条件；拖拽缩放重建直接将旧交换链及其在途围栏迁入延迟退役列表而不调用 `device.wait_idle()`，并支持兼容呈现模式热切换、平滑缩放与异常中止时的 `release_image` 归还。缺少该扩展时自动回退至每图像独占信号量与 `wait_idle()` 路径。若设备与表面同时支持 `VK_KHR_present_id2` 与 `VK_KHR_present_wait2`，可按 `PresentPacing::MaxFramesQueued` 限制排队呈现帧数（基准默认 `Uncapped`）。窗口最小化时暂停呈现，单次获取图像最多等 100 ms，遇到 `ERROR_OUT_OF_DATE_KHR` 最多立即重建并重试一次；`composite_alpha` 按表面实际支持位选择，设备丢失、表面丢失和分配错误向上返回。
- **回执与关停**。同步提交、刷新和交换链交接同时等待本次回执与 RHI 线程退出通知。关闭时，队列中尚未执行的请求仍可能持有回执发送端。提交失败时先记录首个错误，让立即重试的调用者在预留时间线之前被拒绝，再向同步调用者返回原始 Vulkan 错误，最后断开退出通知通道，在清理设备前唤醒其他等待者。线程正常退出或 panic 展开也会断开通知通道。已发送的回执优先，正常交接的交换链不会丢失。通知只说明工作线程停止处理请求，资源回收仍须等待 GPU 排空。运行 `cargo test --locked -p engine-rhi-vulkan rhi_reply_` 可在 CPU 上验证排队刷新遇到提交失败、同步错误与重试顺序、线程 panic、正常交接与缺失回执。

### 3.2 全局唯一 `BindlessHeap` + 64-bit BDA 管线布局

全引擎所有 Graphics 与 Compute 管线共享同一个 `VkPipelineLayout`：
- **Push Constants**：`128 Bytes`（`stageFlags = ALL`）。
- **Set 0（`PARTIALLY_BOUND | UPDATE_AFTER_BIND | UPDATE_UNUSED_WHILE_PENDING`）**：
  - `Binding 0`：`SAMPLED_IMAGE[4096]`（`SHADER_READ_ONLY_OPTIMAL`）；
  - `Binding 1`：`STORAGE_IMAGE[1024]`（`GENERAL`）；
  - `Binding 2`：`SAMPLER[64]`（固定预绑 4 个全局采样器：`0 = Linear+Repeat+8xAniso`、`1 = Nearest+Clamp`、`2 = Linear+Clamp+8xAniso` [SVT 带边框图集专用]、`3 = Linear+Clamp`）。
- **共享模式与硬件 DCC 保护**：所有 `GpuBuffer` 强制开启 `SHADER_DEVICE_ADDRESS` 与跨唯一队列族 `CONCURRENT`；非深度采样/存储/传输图像开启 `CONCURRENT`，**唯独 Depth/Stencil 图像在计算与传输队列均强制保持 `EXCLUSIVE`** 以保留 GPU 硬件 Hi-Z / Delta Depth Compression 压缩率。

### 3.3 单调游标的 `StagingRingBuffer` 与双路径图像上传

- **`StagingRingBuffer`** 保留单调 `u64` 的 `head` 和 `tail` 游标。先取 `head % capacity` 再对齐物理偏移，剩余连续空间不足时回绕。空环可以立即回收本次对齐和跨界产生的空隙，从任意空闲位置都能写入整环大小的单个请求。活跃数据仍受时间线保护，可用空间不足时返回 `Ok(None)`。同一个图形时间线目标的多次提交合并到最后一个游标，回收时对有序目标二分查找。
- `stage_required` 用于已发布地址的网格和 DAG 元数据。环空间不足时单独分配上传缓冲，交给 `DeferredDeletionQueue` 在同一帧目标值之后回收。可延期的几何页和纹理请求仍受预算限制。真机测试填满环后再提交第二笔必需数据，检查传输源不同、时间线未到时不可回收，并直接读回第二个目的缓冲。
- **Transfer / Graphics 双路径纹理上传**：全新图像（`old_layout == Undefined`）走 `transfer_queue` 异步 DMA 并在首个 Graphics 批次序言完成 `SHADER_READ_ONLY_OPTIMAL` 收尾转换；常驻图集原地瓦片更新（如 SVT 物理页写入）直接在首个 Graphics 批次序言等待上帧时间线后原地拷贝，杜绝异步 DMA 并发写正在被上帧采样的图集。

### 3.4 零分配 Sync2 全局内存屏障折叠（`convert/barriers.rs`）

利用 Vulkan 1.3 `VK_KHR_synchronization2` 语义，`build_vk_barriers_into` 复写调用方持有的 `Vec<VkImageMemoryBarrier2>` 暂存缓冲并将同一 `BarrierPlan` 内的所有 `MemoryBarrierDesc`、所有 `BufferBarrierDesc`（因 Buffer 为 `CONCURRENT` 无队列族所有权转移）以及所有**不改变布局**的 `ImageBarrierDesc`（`old_layout == new_layout`）按位或聚合 `(src_stage, src_access, dst_stage, dst_access)` 后**折叠为栈内联的 `Option<VkMemoryBarrier2>`**；仅在发生真实图像布局转换时才写入图像屏障切片。

### 3.5 原生 `ash::nv` CLAS 全原语集群加速结构与 PTLAS 分区顶层加速结构（`mega/*`）

- 直接采用 `ash::nv::cluster_acceleration_structure` 官方绑定与编译器校验的步长常量（`TRIANGLE_CLUSTER_INFO_BYTES = 64`、`CLUSTER_TEMPLATE_INFO_BYTES = 72`、`INSTANTIATE_CLUSTER_INFO_BYTES = 32`、`CLUSTERS_BOTTOM_LEVEL_INFO_BYTES = 16`、`MOVE_OBJECTS_INFO_BYTES = 8`，零手写 C-ABI 镜像），通过 `NvIndirectBuild` 完整支持 `IMPLICIT_DESTINATIONS` / `EXPLICIT_DESTINATIONS`、紧缩搬移 `MOVE_OBJECTS`、自定义 32-bit `clusterID` 与 GPU 间接 `count_address`。
- 直接采用 `ash::nv::partitioned_acceleration_structure` 官方绑定与 `PtlasTopLevel`（`PTLAS_INDIRECT_COMMAND_BYTES = 24`、`PTLAS_WRITE_INSTANCE_BYTES = 104`、`PTLAS_PARTITION_GLOBAL = vk::PARTITIONED_ACCELERATION_STRUCTURE_PARTITION_INDEX_GLOBAL_NV`），通过 `prepare_indirect_from` 同时支持单缓冲原地增量更新（`src_as = dst_as`）与双缓冲异地 Ping-Pong 更新（`src_as = prev -> dst_as = cur`），其 `address` 直接由 `RayQuery` 零改动消费。
- 渲染核心按需扩大 **PTLAS 容量**，峰值为 131,072 个静态槽与 65,536 个动态槽，共 196,608 个实例。静态实例可以集中在同一个空间分区，单分区上限随静态配额增长。首次分配或扩容前，`PtlasDevice::build_sizes` 按 [Vulkan VUID-10535](https://docs.vulkan.org/refpages/latest/refpages/source/VkPartitionedAccelerationStructureInstancesInputNV.html) 校验 `partition_count + max_instance_in_global_partition <= maxPartitionCount`。峰值配置要求设备的 `maxPartitionCount` 至少为 256 + 65,536 = 65,792。已有缓冲容量足够时直接复用。
- 运行 `cargo test -p engine-rhi-vulkan ptlas_ -- --nocapture` 可在支持 PTLAS 的设备上通过 [Vulkan 显存需求查询](https://docs.vulkan.org/refpages/latest/refpages/source/vkGetPartitionedAccelerationStructuresBuildSizesNV.html) 对比原始容量、仅扩大总容量、同时扩大总容量和单分区容量时的存储与临时缓冲需求。探针不为这三组配置分配显存。支持 NV CLAS 的设备还会在小规模 PTLAS 上验证初建、原地更新和异地更新后均能读回最高静态槽 ID `196607`。
- 所有静态与变形（蒙皮/风场）MegaGeometry 簇构建、模板编译、实例化与 Cluster-BLAS 组装统一通过零冗余 `NvIndirectBuild` 执行；`RayTopLevel::prepare_from_gpu_buffer` 为非 PTLAS 硬件保留 GPU 压紧 `RayInstance` 直驱与 `ALLOW_UPDATE` 跨帧 TLAS Refit 回退，并以不透明 `TlasRefitHandle` 封装底层 `VkAccelerationStructureKHR` 句柄。
- [NV 簇构建](https://docs.vulkan.org/refpages/latest/refpages/source/vkCmdBuildClusterAccelerationStructureIndirectNV.html) 的 `srcInfosArray` 与 [NV 分区构建](https://docs.vulkan.org/refpages/latest/refpages/source/vkCmdBuildPartitionedAccelerationStructuresNV.html) 的 `srcInfos` 连同各自的 `srcInfosCount`，必须在 `ACCELERATION_STRUCTURE_BUILD_KHR` 阶段按 `INDIRECT_COMMAND_READ` 读取。临时区使用加速结构读写访问，结果使用加速结构写访问。[簇命令结构](https://docs.vulkan.org/refpages/latest/refpages/source/VkClusterAccelerationStructureCommandsInfoNV.html) 的 `dstAddressesArray` 在隐式目标模式下输出地址，在显式搬移模式下提供目标地址。

### 3.6 标准 KHR 三角形 BLAS 与姿态共享（`ray_tracing.rs`）

- 静态网格用 `KhrBlas::build_static(device, positions, indices, opaque)` 上传三角形并按 `PREFER_FAST_TRACE` 构建。首次构建所需的临时缓冲可由 `take_static_scratch` 交给时间线退役队列。
- 动态网格通过 `KhrBlasIndices::new(device, indices)` 上传一份只读 `u32` 索引，校验非空三元组并记录最大索引。`KhrBlasTemplate::new(&indices, vertex_count, opaque)` 按网格及不透明标志创建模板，校验顶点范围并查询一次[驱动要求的构建尺寸](https://docs.vulkan.org/refpages/latest/refpages/source/vkGetAccelerationStructureBuildSizesKHR.html)。每个模板保留一份满足设备对齐要求的临时缓冲，容量覆盖构建和更新两种操作。
- `KhrBlas::build_dynamic(&template, positions)` 为每份姿态分配独立的顶点与加速结构存储。姿态通过 `Arc` 保留模板中的索引和临时缓冲，最后一个持有者退役后才释放。共享临时缓冲的构建必须分成独立命令，禁止在同一条命令的多个 `pInfos` 中使用重叠区间。[Vulkan 构建与同步约束](https://docs.vulkan.org/refpages/latest/refpages/source/vkCmdBuildAccelerationStructuresKHR.html)
- `AccelerationBuild::record` 在每条命令后发出 `ACCELERATION_STRUCTURE_BUILD_KHR` 阶段的加速结构读写屏障。源访问掩码覆盖加速结构读写和传输写入，`SHADER_WRITE` 只用于包含 `COMPUTE_SHADER` 的目标阶段，符合 [Vulkan 同步规则 03909](https://docs.vulkan.org/spec/latest/chapters/synchronization.html#VUID-VkMemoryBarrier2-srcAccessMask-03909)。
- [RDG](engine-rdg.md) 依次调度构建和光追查询，跨队列依赖由批次信号与等待连接。下一帧的首批工作等待前一帧的 `graphics_timeline`，避免在途提交同时写入模板的临时缓冲。
- 动态构建启用 `PREFER_FAST_BUILD | ALLOW_UPDATE`。`refit(positions)` 仅更新原顶点数量的坐标，复用原拓扑与不透明标志。表面、顶点和索引缓冲采用 `CpuToGpu` 映射内存（`HOST_VISIBLE | HOST_COHERENT`），调用方须确认前次读取该姿态的提交已完成，才可写入其顶点。
- 资源校验开启时，`KhrBlasPool::declare` 为本帧使用的动态网格调用一次 `KhrBlasIndices::declare`，仅对实际构建或更新的模板调用 `KhrBlasTemplate::declare`。`KhrBlas::declare` 审计每份 BLAS 的顶点与存储，并包含静态网格的独占索引和未退役的临时缓冲。`KhrBlasBuild::validate` 在提交时另行检查命令引用的设备地址、完整临时缓冲范围和加速结构句柄。

---

## 4. 相关文档

- 后端无关 RHI 抽象契约：[engine-rhi.md](engine-rhi.md)
- 多队列 RDG 编译器：[engine-rdg.md](engine-rdg.md)
- 渲染核心持久 `GPUScene` 与 `RayScene`：[engine-render-core.md](engine-render-core.md)
