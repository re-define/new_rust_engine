# engine-rhi-vulkan · Vulkan 1.3 后端实现、多队列 RHI 线程与 NV 簇光追加速

[模块索引](../modules.md) · [包清单](../../crates/engine-rhi-vulkan/Cargo.toml) · [engine-rhi](engine-rhi.md) · [GPU 显存管理](../gpu-memory.md) · [引擎全景架构](../architecture.md)

## 1. 模块作用与定位

`engine-rhi-vulkan` 是引擎基于 `ash` + `gpu-allocator` 的 **Vulkan 1.3** 图形后端实现，完整落地 [engine-rhi](engine-rhi.md) 的后端无关契约，并通过专用 `engine-rhi-thread` 线程把多队列提交、跨平台呈现、延迟退役与硬件时间戳采集完全从渲染线程剥离：
1. **严格隔离 Vulkan 原生 ABI**：公开重导出 `engine_rhi::*`，**不再公开重导出 `ash::vk` 或 `gpu-allocator`**；仅通过极窄的 [vulkan_interop.rs](../../crates/engine-rhi-vulkan/src/vulkan_interop.rs) 逃生口向厂商 SDK 插件（如 [render-ngx](render-ngx.md)）暴露底层句柄与原始同步提交。
2. **跨厂商 KHR 光追与现代 Vulkan 1.3 能力分层**：强制启用 Dynamic Rendering、Synchronization2、Timeline Semaphore、Buffer Device Address（BDA）、`draw_indirect_count`（Vulkan 1.2 核心特性）与 `UPDATE_AFTER_BIND` 描述符索引；将**标准 KHR 光追（`KhrRayTracingDevice`：`VK_KHR_acceleration_structure` + `VK_KHR_ray_query` + `VK_KHR_deferred_host_operations`）与 NV 专有簇加速层（`MegaDevice`：`VK_NV_cluster_acceleration_structure`）彻底解耦**，使 AMD RDNA2/3/4、Intel Arc 与全系 RTX 均原生支持标准三角形 `KhrBlas` + `RayTopLevel` TLAS，同时独立探测 `VK_KHR_ray_tracing_pipeline`、SER（`VK_EXT/NV_ray_tracing_invocation_reorder`）、`VK_EXT_opacity_micromap`、`VK_EXT_descriptor_buffer` 与 `VK_EXT_shader_object`。
3. **Sync2 全局内存屏障折叠、SPIR-V 特化常量与共享簇模板**：`convert::build_vk_barriers_with_stats` 实现对标 UE `r.Vulkan.UseMemoryBarrierOpt = 1` 的 Sync2 屏障折叠，将全部 `BufferBarrierDesc` 与非布局变更（`old_layout == new_layout`）`ImageBarrierDesc` 归并为单条全局 `VkMemoryBarrier2`（仅保留真正布局切换的 `VkImageMemoryBarrier2`），并在 `RhiStats` 中实时汇报折叠前后计数；`PipelinePool` 支持原子落盘持久化 `VkPipelineCache` 与 SPIR-V `SpecializationEntry` 特化常量；`MegaDevice` 提供每 `AssetId` 仅编译一次 `op=3` 的 `SharedClusterTemplate`、`SharedClusterInstances`、`SharedScratchPool` 与 `compile_trusted`。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [lib.rs](../../crates/engine-rhi-vulkan/src/lib.rs) & [convert.rs](../../crates/engine-rhi-vulkan/src/convert.rs) | 重导出 `engine_rhi::*` 与后端核心类型；`convert.rs` 完成零开销位映射与 `build_vk_barriers_with_stats`（Sync2 全局 `VkMemoryBarrier2` 屏障折叠 + `BarrierFoldStats`） |
| [device.rs](../../crates/engine-rhi-vulkan/src/device.rs) | `VulkanDevice`、`QueueFamilyIndices`、`MAX_FRAMES_IN_FLIGHT`（2）：Vulkan 1.3 实例/物理设备/三队列族选取、独立探测标准 KHR 光追（`rt_khr`）与可选 NV 簇加速（`mega`）、`draw_indirect_count` / `descriptor_buffer` / `shader_object` / `max_push_constants_size`、`RayTracingBackend` 与 `capabilities()` 及三条时间线信号量 |
| [ray_tracing.rs](../../crates/engine-rhi-vulkan/src/ray_tracing.rs) | `KhrRayTracingProbe`、`KhrRayTracingDevice`、`KhrBlas`、`KhrBlasInput`：跨厂商标准 `VK_KHR_acceleration_structure` 三角形 BLAS（静态 `PREFER_FAST_TRACE` 构建 + 动态 `ALLOW_UPDATE` 原地 `refit`）与可选 RT Pipeline / SER / OMM 探测 |
| [resources.rs](../../crates/engine-rhi-vulkan/src/resources.rs) & [resources/images.rs](../../crates/engine-rhi-vulkan/src/resources/images.rs) | `GpuBuffer`、`GpuImage`、`TransientImage`（`at_offset` 任意偏移绑定）、`TransientMemoryHeap`（支撑动态 1D 区间 RDG 别名）、`BindlessHeap`（带时间线门控空闲表回收）、`StagingRingBuffer`、`PageLease`、`DeferredDeletionQueue` |
| [memory.rs](../../crates/engine-rhi-vulkan/src/memory.rs) & [memory/inventory.rs](../../crates/engine-rhi-vulkan/src/memory/inventory.rs) | `DeviceMemory`、`GpuAllocationReport`：按 14 类 `MemoryClass` 精确统计分配字节、物理块容量与 `VK_EXT_memory_budget` 驱动预算 |
| [pipelines.rs](../../crates/engine-rhi-vulkan/src/pipelines.rs) | `PipelinePool`：支持 `with_cache_path` + 原子 `save_cache` 的持久化 `VkPipelineCache`，支持 SPIR-V `SpecializationEntry`（`PackedSpecialization`），提供 `compute`/`compute_desc`、通用 `graphics(&GraphicsPipelineDesc)` 与 `raster` |
| [commands.rs](../../crates/engine-rhi-vulkan/src/commands.rs) & [batch_pool.rs](../../crates/engine-rhi-vulkan/src/batch_pool.rs) | `WorkerCommandPools`、`SecondaryRecorder`（实现 `RenderEncoder`，含 `cmd_draw_indexed_indirect_count`）、`VulkanImmediateEncoder`、`RhiFramePacket`、`RhiSubmitBatch`、`CompiledPassSubmit`、`BatchPool` |
| [rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) & [rhi_thread/record.rs](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs) & [rhi_thread/uploads.rs](../../crates/engine-rhi-vulkan/src/rhi_thread/uploads.rs) | `RhiThread`（`engine-rhi-thread`）：单帧 Transfer DMA 上传、Swapchain 获取/重建/Blit/Present、多队列 `vkQueueSubmit2` 与独立 `fork_timeline`、`RhiStats` 统计 Sync2 屏障折叠（`barriers_input`/`barriers_submitted`）、Split Barrier 与 `ExternalDispatch` |
| [swapchain.rs](../../crates/engine-rhi-vulkan/src/swapchain.rs) | `VulkanSwapchain`：通过 `raw-window-handle` 跨平台创建 `VkSurfaceKHR`（Win32、Wayland、Xcb、Xlib、AppKit），支持 `SwapchainConfig`（sRGB / HDR10 ST2084 / scRGB 及 `PresentMode` 协商）、100 ms 有界超时获取防拖放死锁，以及拖动缩放中旧 Swapchain 安全退役与重试 |
| [mega.rs](../../crates/engine-rhi-vulkan/src/mega.rs) | `MegaDevice`（仅探测 `VK_NV_cluster_acceleration_structure`，不再绑定 KHR RT）、`BuildResources`、`SharedClusterTemplate`、`SharedClusterInstances`、`SharedScratchPool` 与基于 `rt_khr` 的全厂商 `RayTopLevel` TLAS 构建 |
| [profiler.rs](../../crates/engine-rhi-vulkan/src/profiler.rs) & [validation.rs](../../crates/engine-rhi-vulkan/src/validation.rs) & `validation/{frame,images}.rs` | `GpuProfiler`/`TimestampSlot`（`Isolated` 与 `Overlap` 模式及多队列时钟换算）；`ResourceValidation`/`ResourceFrame`（可选单调代次句柄生命周期与别名冲突审计） |
| [vulkan_interop.rs](../../crates/engine-rhi-vulkan/src/vulkan_interop.rs) | 仅面向厂商 SDK 插件（`render-ngx`）的极窄原生 Vulkan 互操作入口（`raw_instance`/`raw_physical_device`/`raw_device`/句柄转换/`immediate_submit_raw`） |

---

## 3. 运行时每帧提交流程

```mermaid
flowchart TD
  PKT["RenderThread 提交 RhiFramePacket\n(submit_async / submit_and_wait)"] --> PREP["prepare_submission() + validation.reserve()\n校验批次等待/SplitEvent/句柄代次, 原子预留 graphics_timeline"]
  PREP --> SLOT["RhiThread 等待 slot = frame % 2\n前一次 Graphics + Compute 时间线完成"]
  SLOT --> REC["回读 TimestampSlot → 清理 DeferredDeletionQueue\n与 BindlessHeap::reclaim_completed"]
  REC --> DMA["1. Transfer 队列提交\nbuffer_uploads + image_uploads → signal transfer_timeline"]
  DMA --> ACQ["2. Swapchain 合并无锁 AtomicU64 desired_extent 尺寸重建\n并 acquire_next_image (100 ms 超时保护)"]
  ACQ --> LOOP["3. 遍历 RhiSubmitBatch (Graphics / AsyncCompute)\nrecord_pass 录制 Sync2 屏障 / 计算 / 二级光栅 / NV 簇 AS / ExternalDispatch / Blit"]
  LOOP --> SUB["4. vkQueueSubmit2 绑定 transfer / fork / compute / graphics 时间线\n+ 逐图像二值 Swapchain 信号量"]
  SUB --> PRES["5. vkQueuePresentKHR (或离屏同步回读)"]
```

- **零拖放死锁设计**：窗口尺寸变更经无锁 `AtomicU64`（`desired_extent`）合并，仅由 `RhiThread` 在帧边界安全重建 Swapchain，绝不在 UI 或游戏线程持有锁；即使在窗口连续拖动时遭遇 `create_swapchain` 失败，也会先安全退役旧句柄再拉取最新表面能力重试一次。
- **跨队列时间线隔离**：Graphics 到 AsyncCompute 的分叉同步使用专用 `fork_timeline` 信号量，保证主 `graphics_timeline` 严格按帧单调递增，避免多帧在途下计数交错。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-core](engine-core.md)（`Trace`）、[engine-rhi](engine-rhi.md)、[engine-telemetry](engine-telemetry.md)（默认无桥接特性） |
| 外部依赖 | `anyhow`、`ash`、`bytemuck`、`crossbeam-channel`、`gpu-allocator`、`raw-window-handle`、`serde`、`serde_json` |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[render-shadow](render-shadow.md)（仅 `VsmShadowState` 延迟分配）、[render-ngx](render-ngx.md)、[engine-runtime](engine-runtime.md)（另有 `render-lighting` 与 `citadel-studio` 在 `dev-dependencies` 中用于 GPU 测试） |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-rhi-vulkan
```
覆盖 `memory/tests.rs` 显存分类记账、`validation/tests.rs` 句柄代次与别名冲突检测、`pipelines::tests` 持久化 `VkPipelineCache` 落盘与混合附件校验、`batch_pool::tests` 事件池复用；在具备 NV 簇光追硬件的环境可额外运行 `mega::tests::triangle_template_to_tlas`。
