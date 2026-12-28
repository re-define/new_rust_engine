# `engine-rhi-vulkan` — Vulkan 1.3 多队列后端、Bindless+BDA、Sync2 折叠与 NV CLAS

- **所属层级**：Layer 2 — 渲染硬件接口与图编译层（Modern Vulkan 1.3 Production Backend）
- **Crate 路径**：`crates/engine-rhi-vulkan`
- **工作区依赖**：`engine-core`、`engine-rhi`、`engine-telemetry`（外部依赖 `ash 0.38`、`gpu-allocator 0.28`、`raw-window-handle 0.6`、`crossbeam-channel`、`serde`、`serde_json`）。

---

## 1. 模块职责与系统定位

`engine-rhi-vulkan` 是 `engine-rhi` 在现代 Vulkan 1.3 上的生产级实现（`MAX_FRAMES_IN_FLIGHT = 2`），建立在六大架构支柱之上：

1. **纯现代 Vulkan 1.3 基线**：强制启用 `Dynamic Rendering`、`Synchronization2`、`Timeline Semaphore`、`Buffer Device Address (BDA)` 与 `Descriptor Indexing`（零传统 `VkRenderPass` / `VkFramebuffer` 对象）。
2. **3 队列 + 4 Timeline Semaphores 异步提交线程（`RhiThread`）**：专职后台线程独占 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线门控延迟销毁队列，使主渲染线程在完成 RDG 编译与次级录制后零驱动锁阻塞推进下一帧。
3. **全局唯一 `PipelineLayout`（单 Bindless Set 0 + 128 B Push Constants + 64-bit BDA）**：彻底废除逐材质/逐 Pass 的 `VkDescriptorSet` 分配与绑定。
4. **无锁二维 `WorkerCommandPools` 与线性/非线性隔离 `TransientMemoryHeap`**：支持任务线程池并发录制次级光栅/计算命令缓冲，并严格遵循 Vulkan `bufferImageGranularity` 分离绑定瞬态 Buffer 与 `OPTIMAL` Image 物理别名堆。
5. **Sync2 全局内存屏障折叠与双模式时间戳剖析（`GpuProfiler`）**：将同批内存屏障、Buffer 屏障与同布局图像屏障按位或折叠为单条 `VkMemoryBarrier2`，并提供 `Isolated` / `Overlap` 双模式三队列校准时间戳采集。
6. **双阶光线追踪硬件层（`ray_tracing` + `mega`）**：同时支持标准 `VK_KHR_acceleration_structure` 与手写 C-ABI 的 NVIDIA `VK_NV_cluster_acceleration_structure`（rev 4 全原语：`BUILD_TRIANGLE_CLUSTER`、`IMPLICIT_DESTINATIONS`、`MOVE_OBJECTS`、间接 `count_address`）及 `VK_NV_partitioned_acceleration_structure`（rev 1 空间分区 PTLAS）增量构建。

---

## 2. 真实源码目录结构

```text
crates/engine-rhi-vulkan/src/
├── lib.rs                      # 公共导出门面与 MAX_FRAMES_IN_FLIGHT = 2
├── device/                     # VulkanDevice (mod.rs)、实例/设备/队列探针 (probe.rs) 与生产 VulkanRhiDevice: RhiDevice 适配器 (rhi_adapter.rs)
├── batch_pool.rs               # 按 (queue_family, frame_slot) 管理的 Primary CB 与 32 槽 DEVICE_ONLY Event 池
├── memory.rs & inventory.rs    # 单锁 DeviceMemory (gpu-allocator)、VK_EXT_memory_budget 与 MemoryClass 统计账单
├── pipelines.rs                # PipelinePool (Vertex/Task+Mesh, 4B Specialization, 原子重命名磁盘 .vkcache)
├── swapchain.rs                # 跨平台 Surface、SDR/HDR10 交换链与 100ms 有界超时 acquire_next_image
├── profiler.rs                 # GpuProfiler Isolated/Overlap 双模式与三队列独立时钟原点校准
├── resources/                  # GpuBuffer(buffer.rs), GpuImage & TransientMemoryHeap(images.rs), BindlessHeap(bindless.rs), StagingRingBuffer(staging.rs), DeferredDeletionQueue(deletion.rs)
├── commands/                   # WorkerCommandPools 无锁二维池、SecondaryRecorder 与 ImmediateCommands
├── convert.rs & barriers.rs    # RHI <-> ash::vk 映射与 Sync2 全局单 VkMemoryBarrier2 折叠器
├── rhi_thread/                 # 独立提交线程（含 into_swapchain 优雅回收活体交换链以支持无闪烁场景热切换）、4-Timeline 同步状态机、双路径纹理上传、状态去重与 Present
├── validation/                 # ResourceValidation 代际资源存活账本、BDA 区间树、audit_pass 预折叠校验、别名与 BC 块边界逐帧审计
├── ray_tracing.rs              # VK_KHR_acceleration_structure RayBottomLevel 与 64B RayInstance
├── mega/                       # VK_NV_cluster_acceleration_structure rev 4 全原语 (abi/build) + VK_NV_partitioned_acceleration_structure rev 1 (ptlas.rs) 与 RayTopLevel
└── vulkan_interop.rs           # 供 render-ngx 原生 SDK 使用的窄原始句柄桥接层
```

---

## 3. 核心架构机制与精确契约

### 3.1 3 队列与 4 Timeline Semaphores 生命周期安全不变量

- **三硬件队列优选与锁自动合并**：`VulkanDevice` 优先发现独立的 `Graphics`、不含图形位的专用 `AsyncCompute` 以及纯 DMA `Transfer` 队列族；当硬件队列族回退共享时，`transfer_lock()` 自动借用对应共享队列互斥锁，严格满足外部同步规范且零死锁。
- **第 4 条局部 `fork_timeline` 不变量（`rhi_thread/submit.rs`）**：
  1. `graphics_timeline` **严格每帧仅递增 1**，且**唯独在该帧最后一个 Graphics 批次（`last_gfx_idx`）提交时才在 GPU 上 Signal**——全引擎所有 `DeferredDeletionQueue`、Bindless 槽位回收与 `StagingRingBuffer` 尾指针推进全部锚定该帧号；
  2. `compute_timeline` 与 `transfer_timeline` 承担异步队列向其他队列的通知；
  3. 当一帧包含多个 Graphics 批次并在帧中段向 `AsyncCompute` 或 `Transfer` 分叉（Fork）时，**中间 Graphics 批次绝不提前 Signal `graphics_timeline`**，而是递增并 Signal `RhiThread` 专有的第 4 个时间线信号量 **`fork_timeline`**，严防 CPU 侧误判整帧提前完结而销毁后半帧仍在使用的资源。

### 3.2 全局唯一 `BindlessHeap` + 64-bit BDA 管线布局

全引擎所有 Graphics 与 Compute 管线共享同一个 `VkPipelineLayout`：
- **Push Constants**：`128 Bytes`（`stageFlags = ALL`）。
- **Set 0（`PARTIALLY_BOUND | UPDATE_AFTER_BIND | UPDATE_UNUSED_WHILE_PENDING`）**：
  - `Binding 0`：`SAMPLED_IMAGE[4096]`（`SHADER_READ_ONLY_OPTIMAL`）；
  - `Binding 1`：`STORAGE_IMAGE[1024]`（`GENERAL`）；
  - `Binding 2`：`SAMPLER[64]`（固定预绑 4 个全局采样器：`0 = Linear+Repeat+8xAniso`、`1 = Nearest+Clamp`、`2 = Linear+Clamp+8xAniso` [SVT 带边框图集专用]、`3 = Linear+Clamp`）。
- **共享模式与硬件 DCC 保护**：所有 `GpuBuffer` 强制开启 `SHADER_DEVICE_ADDRESS` 与跨唯一队列族 `CONCURRENT`；非深度采样/存储图像开启 `CONCURRENT`，**唯独 Depth/Stencil 图像强制保持 `EXCLUSIVE`** 以保留 GPU 硬件 Hi-Z / Delta Depth Compression 压缩率。

### 3.3 单调无回绕 `StagingRingBuffer` 与双路径图像上传

- **`StagingRingBuffer`**：维护永不取模回绕的单调 `u64` `head` 与 `tail` 游标（仅在计算物理地址 `aligned_head % capacity` 时取模，彻底消除 `head == tail` 满/空二义性）；尾部跨界自动垫高至下一环起点，空间不足时无阻塞返回 `Ok(None)` 交由流式系统背压节流。
- **Transfer / Graphics 双路径纹理上传**：全新图像（`old_layout == Undefined`）走 `transfer_queue` 异步 DMA 并在首个 Graphics 批次序言完成 `SHADER_READ_ONLY_OPTIMAL` 收尾转换；常驻图集原地瓦片更新（如 SVT 物理页写入）直接在首个 Graphics 批次序言等待上帧时间线后原地拷贝，杜绝异步 DMA 并发写正在被上帧采样的图集。

### 3.4 Sync2 全局内存屏障折叠（`convert/barriers.rs`）

利用 Vulkan 1.3 `VK_KHR_synchronization2` 语义，同一 `BarrierPlan` 内的所有 `MemoryBarrierDesc`、所有 `BufferBarrierDesc`（因 Buffer 为 `CONCURRENT` 无队列族所有权转移）以及所有**不改变布局**的 `ImageBarrierDesc`（`old_layout == new_layout`）按位或聚合 `(src_stage, src_access, dst_stage, dst_access)` 后**折叠为至多 1 条全局 `VkMemoryBarrier2`**；仅在发生真实图像布局转换时才发射 `VkImageMemoryBarrier2`。

### 3.5 NV CLAS 全原语集群加速结构与 PTLAS 分区顶层加速结构（`mega/*`）

- 手写 `VK_NV_cluster_acceleration_structure` (rev 4, 基址 `1_000_569_000`) 完整间接构建描述符：`TriangleClusterInfo` (`op = 2`, **64 B**)、`Template` (`op = 3`, **72 B**)、`Instantiate` (`op = 4`, **32 B**)、`Bottom` (`op = 1`, **16 B**)、`MoveObjectsInfo` (`op = 0`, **8 B**)，通过 `NvIndirectBuild` 完整支持 `IMPLICIT_DESTINATIONS` / `EXPLICIT_DESTINATIONS`、紧缩搬移 `MOVE_OBJECTS`、自定义 32-bit `clusterID` 与 GPU 间接 `count_address`。
- 手写 `VK_NV_partitioned_acceleration_structure` (rev 1, 基址 `1_000_570_000`) 设备探针与 `PtlasTopLevel`（`PtlasIndirectCommand` **24 B**、`PtlasWriteInstance` **104 B**、`PTLAS_PARTITION_GLOBAL = u32::MAX`），通过 `prepare_indirect_from` 同时支持单缓冲原地增量更新（`src_as = dst_as`）与双缓冲异地 Ping-Pong 更新（`src_as = prev -> dst_as = cur`），其 `address` 直接由 `RayQuery` 零改动消费。
- 所有静态与变形（蒙皮/风场）MegaGeometry 簇构建、模板编译、实例化与 Cluster-BLAS 组装统一通过零冗余 `NvIndirectBuild` 执行；`RayTopLevel::prepare_from_gpu_buffer` 为非 PTLAS 硬件保留 GPU 压紧 `RayInstance` 直驱与 `ALLOW_UPDATE` 跨帧 TLAS Refit 回退。

---

## 4. 相关文档

- 后端无关 RHI 抽象契约：[engine-rhi.md](engine-rhi.md)
- 多队列 RDG 编译器：[engine-rdg.md](engine-rdg.md)
- 渲染核心持久 `GPUScene` 与 `RayScene`：[engine-render-core.md](engine-render-core.md)
