# engine-rhi-vulkan · Vulkan 1.3 硬件抽象、全局 Bindless、多队列 RHI 线程与 NV 簇光追

[模块索引](../modules.md) · [包清单](../../crates/engine-rhi-vulkan/Cargo.toml) · [GPU 显存管理](../gpu-memory.md) · [引擎全景架构](../architecture.md)

## 1. 模块作用与定位

`engine-rhi-vulkan` 是引擎最底层的图形硬件与提交层，封装 **Vulkan 1.3** 设备初始化、无绑定资源堆、多队列时间线同步、显存分配与延迟退役，并通过专用 `engine-rhi-thread` 线程把提交、呈现与硬件时间戳采集完全从渲染线程剥离：
1. **现代 Vulkan 1.3 契约**：强制启用 Dynamic Rendering、Synchronization2、Timeline Semaphore、Buffer Device Address（BDA）与 `UPDATE_AFTER_BIND` 描述符索引，按需探测 `VK_EXT_mesh_shader` 与 `VK_NV_cluster_acceleration_structure` + KHR RayQuery，并通过 `ExtensionRequest` 钩子接纳外部 SDK（如 `render-ngx`）所需扩展。
2. **统一全局 Bindless 布局**：整个引擎共用单个 `BindlessHeap` 描述符集（Binding 0: 4096 Sampled Images、Binding 1: 1024 Storage Images、Binding 2: 64 Samplers）+ 128 字节 Push Constants，消除每 Draw 切描述符集开销。
3. **严格时间线门控生命周期与可选运行时验证**：依托 `DeferredDeletionQueue` 与 `ResourceValidation` 确保任何在途缓冲、图像、别名堆与描述符槽位在对应 GPU 时间线完成前永不复用或销毁。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [device.rs](../../crates/engine-rhi-vulkan/src/device.rs) | `VulkanDevice`、`ExtensionRequest`、`DeviceQueueFamily`：实例/物理设备/三队列族（Graphics/Compute/Transfer）选取、特性协商、`gpu-allocator` 初始化与三条时间线信号量管理 |
| [resources.rs](../../crates/engine-rhi-vulkan/src/resources.rs) & [resources/images.rs](../../crates/engine-rhi-vulkan/src/resources/images.rs) | `GpuBuffer`、`GpuImage`、`TransientImage`、`TransientMemoryHeap`（瞬态堆别名分配）、`BindlessHeap`、`StagingRingBuffer`、`PageLease`、`DeferredDeletionQueue` |
| [memory.rs](../../crates/engine-rhi-vulkan/src/memory.rs) & [memory/inventory.rs](../../crates/engine-rhi-vulkan/src/memory/inventory.rs) | `DeviceMemory`、`MemoryInventory`：按 14 类 `MemoryClass` 统计精确分配字节与 Vulkan 物理堆预算 |
| [pipelines.rs](../../crates/engine-rhi-vulkan/src/pipelines.rs) | `PipelinePool`：创建计算、光追计算、传统 VS/FS 动态渲染与 Mesh Shader 动态渲染管线 |
| [commands.rs](../../crates/engine-rhi-vulkan/src/commands.rs) & [batch_pool.rs](../../crates/engine-rhi-vulkan/src/batch_pool.rs) | `WorkerCommandPools`、`SecondaryRecorder`（间接索引绘制与间接 Mesh Task 绘制）、`RhiFramePacket`、`RhiSubmitBatch`、`CompiledPassSubmit`、`ExternalPass`、`SplitEventOp`、`BatchPool`（每槽主命令缓冲与 `VkEvent` 池） |
| [rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) & `rhi_thread/{record,uploads}.rs` | `RhiThread`（`engine-rhi-thread`）：单帧 DMA 上传、Swapchain 获取/重建/Blit/Present、多队列 `vkQueueSubmit2` 依赖接线、Split Barrier 录制与外部 Pass 派发 |
| [swapchain.rs](../../crates/engine-rhi-vulkan/src/swapchain.rs) | `VulkanSwapchain`：Win32 `KHR_win32_surface`、`MAILBOX`/`FIFO` 选择、100 ms 有界获取防拖放死锁（仅维护直接 Blit 所需的 `images`，无冗余 `VkImageView`） |
| [mega.rs](../../crates/engine-rhi-vulkan/src/mega.rs) | `MegaDevice` & `BuildResources`：直接对接 `VK_NV_cluster_acceleration_structure`（rev 4）簇模板/隐式 BLAS 与 KHR TLAS 构建 |
| [profiler.rs](../../crates/engine-rhi-vulkan/src/profiler.rs) & [validation.rs](../../crates/engine-rhi-vulkan/src/validation.rs) & `validation/{frame,images}.rs` | `GpuProfiler`/`TimestampSlot`（支持 `Isolated` 与 `Overlap` 模式及跨队列时钟校准）；`ResourceValidation`/`ResourceFrame`（可选代次与别名寿命审计 + JSON 导出） |

---

## 3. 运行时每帧提交流程

```mermaid
flowchart TD
  PKT["RenderThread 提交 RhiFramePacket<br/>(submit_async / submit_and_wait)"] --> PREP["prepare_submission() + validation.reserve()<br/>校验批次等待/SplitEvent/句柄代次，原子分配 graphics_timeline"]
  PREP --> SLOT["RhiThread 等待 slot = frame % 2<br/>前一次 Graphics + Compute 时间线完成"]
  SLOT --> REC["回读 TimestampSlot → 清理 DeferredDeletionQueue<br/>与 BindlessHeap::reclaim_completed"]
  REC --> DMA["1. Transfer 队列提交<br/>buffer_uploads + UNDEFINED image_uploads → signal transfer_tl"]
  DMA --> ACQ["2. Swapchain 合并 desired_extent 尺寸重建<br/>并 acquire_next_image (100ms 超时保护)"]
  ACQ --> LOOP["3. 遍历 RhiSubmitBatch (Graphics / AsyncCompute)<br/>record_pass 录制 Sync2 屏障、计算/二级光栅/ExternalPass、Blit 到 Swapchain"]
  LOOP --> SUB["4. vkQueueSubmit2 绑定 transfer/fork/compute/graphics 时间线<br/>+ 二值 Swapchain 信号量"]
  SUB --> PRES["5. vkQueuePresentKHR (或离屏同步回读)"]
```

- **零拖放死锁设计**：窗口尺寸变更通过无锁 `AtomicU64`（`desired_extent`）合并，仅由 `RhiThread` 在帧边界安全重建 Swapchain，绝不在 UI 或游戏线程持有锁。
- **独立回读同步**：离屏抓帧、视频录制或系统图导出调用 `submit_and_wait` 显式等待 `graphics_timeline` 与 `compute_timeline` 后再解析时间戳与读取 RGBA8 缓冲。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)（`Trace`）、[engine-telemetry](engine-telemetry.md)（默认零依赖部分） |
| 外部依赖 | `anyhow`、`ash`、`bytemuck`、`crossbeam-channel`、`gpu-allocator`、`raw-window-handle`、`serde`、`serde_json` |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[render-geometry](render-geometry.md)、[render-shadow](render-shadow.md)、[render-ngx](render-ngx.md)、[engine-runtime](engine-runtime.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-rhi-vulkan
```
覆盖 `memory/tests.rs` 显存分类记账、`validation/tests.rs` 句柄代次与别名冲突检测；在具备 NV 簇光追硬件的环境可额外运行 `mega::tests::triangle_template_to_tlas`。
