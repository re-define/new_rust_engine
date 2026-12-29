# `engine-rhi` — 零后端依赖的硬件抽象契约与无头测试桩

- **所属层级**：Layer 2 — 渲染硬件接口与图编译层（Backend-Agnostic Render Hardware Interface Contract Layer）
- **Crate 路径**：`crates/engine-rhi`
- **工作区依赖**：**零引擎内部依赖**（外部仅依赖 `anyhow` 与 `bytemuck`；**零 `ash`、零 `gpu-allocator`、零平台窗口依赖**）。

---

## 1. 模块职责与系统定位

`engine-rhi` 定义引擎所有上层图编译器（`engine-rdg`）与去中心化渲染特性（`render-*`）面向 GPU 的唯一契约面：

1. **64 位类型安全透明句柄与格式/状态掩码**：以 8 类 `#[repr(transparent)] u64` 句柄隐藏底层图形 API 指针，并提供对齐现代 Sync2 语义的 64 位 `StageFlags` / `AccessFlags` 及零堆分配 128 B 内联 `PushConstants`。
2. **纯数据帧提交中间表示（`RhiFramePacket`）**：将整帧多队列批次、13 类 `CompiledPassSubmit` 原语、跨批次信号量等待边与批内 32 槽 Split-Barrier 事件编码为可静态校验的数据结构，并在 `prepare_submission` 中自动闭合因果不变量。
3. **设备资源与命令编码契约（`RhiDevice` / `RhiBuffer` / `RhiImage` / `RenderEncoder` / `ImmediateEncoder` / `RayTracingTier`）**：以 `RhiDevice` + `RhiBuffer` + `RhiImage` 统一抽象缓冲/2D 图像创建、主机映射写入、Bindless 槽注册/延迟退役（`retire_sampled_image` / `retire_storage_image`）与即时提交（由 `engine-rhi-vulkan` 与 `MockRhiDevice` 双端实现），彻底解耦 `engine-render-core` 资源与信号模块对具体驱动类型的依赖；统一抽象 Vertex / Task+Mesh 光栅绘制、交换链获取状态（含致命 `AcquireStatus::DeviceLost`）与四级光追硬件能力探测。
4. **完整无头 Mock RHI 实现（`mock`）**：无需安装显卡驱动或 Vulkan Loader 即可在纯 CPU 单元测试中验证 RDG 编译器、特性命令录制与资源生命周期审计。

---

## 2. 真实源码目录结构

```text
crates/engine-rhi/src/
├── lib.rs       # 顶层扁平 pub use 导出门面（对齐计算统一使用标准库 next_multiple_of）
├── handles.rs   # define_handle! 8 类 64-bit 不透明句柄与 WHOLE_SIZE / REMAINING_* 哨兵常量
├── types.rs     # Extent/Rect, 25 种像素 Format, BufferUsage/ImageUsage, 64-bit StageFlags/AccessFlags, 128B PushConstants, ClearColorValue::Float
├── commands.rs  # BarrierPlan, DynamicRenderingPassDesc, 13 种 CompiledPassSubmit (ExternalDispatch 内联 PushConstants), RhiFramePacket 与 ResourceAuditFrame
├── commands/tests.rs # 跨队列依赖、批内事件与 Push Constants 边界回归
├── device.rs    # RhiBufferDesc, RhiImageDesc, RhiBuffer, RhiImage 与 RhiDevice 后端无关设备分配契约
├── encoder.rs   # RenderEncoder, ImmediateEncoder, NativeDeviceHandle, RayTracingTier/RayTracingBackend, DeviceCapabilities (含 r11g11b10_storage)
├── pipeline.rs  # RhiPipelineBuilder, GraphicsPipelineDesc (默认 Reverse-Z GreaterOrEqual), ColorWriteMask::RGB 与 alpha_blend_rgb/additive_rgb/premultiplied_alpha_rgb 混合预设, ComputePipelineDesc, SpecializationEntry
├── surface.rs   # AcquireStatus, PresentMode (默认 Mailbox), SurfaceColorSpace, SDR/HDR10 SwapchainConfig
├── mock.rs      # MockRenderEncoder, MockImmediateEncoder, MockRayTracingBackend 与严格导入校验 MockResourceAudit
└── mock/
    ├── device.rs # MockRhiDevice, MockRhiBuffer, MockRhiImage
    └── tests.rs  # 映射边界、设备地址范围和绘制命令计数回归
```

---

## 3. 核心数据结构与精确布局

- **8 类 `#[repr(transparent)] u64` 不透明句柄（`handles.rs`）**：
  `BufferHandle`、`ImageHandle`、`ImageViewHandle`、`SamplerHandle`、`PipelineHandle`、`PipelineLayoutHandle`、`CommandBufferHandle`、`DescriptorSetHandle`（`0` 为 `null()`）。
- **零堆分配 `PushConstants`（`types.rs`）**：
  `struct PushConstants { data: [u8; 128], len: u8 }`（**129 B** 栈内联），遵循 Vulkan 1.3 最低保证的 128 B Push Constant 预算。`from_pod::<T>` 在编译期检查类型大小，`from_bytes` 在构造时断言长度，在发布构建中同样拒绝超长输入。
- **四级光线追踪能力阶梯 `RayTracingTier` 与 `RayTracingCapabilities`（`encoder.rs`）**：
  - `None`：不支持 `ray_query` 或 `acceleration_structure`；
  - `StandardKhr`：标准 `VK_KHR_acceleration_structure` + `VK_KHR_ray_query`（兼容 AMD RDNA / Intel Arc / NVIDIA）；
  - `ClusterAccelerated`：额外支持集群级底层加速结构（`VK_NV_cluster_acceleration_structure`）与可选空间分区顶层加速结构（`partitioned_acceleration`，对应 `VK_NV_partitioned_acceleration_structure`）；
  - `PathTracingSer`：同时具备硬件光追管线与着色器执行重排序（Shader Execution Reordering）。
- **`CompiledPassSubmit` 13 类执行原语（`commands.rs`）**：
  `External`（DLSS/NGX 等原生内核 + 计算回退）、`Acceleration`、`GraphicsSecondary`、`ParallelSecondary`、`ComputeDispatch`、`ComputeDispatchIndirect`、`CopyImageToBuffer`、`BarrierOnly`、`ClearColorImage`、`FillBuffer`、`CopyBuffer`、`SetSplitEvent`、`WaitSplitEvent`。
- **帧资源审计与管线构建契约（`ResourceAuditFrame` / `RhiPipelineBuilder` / `NativeDeviceHandle`）**：`ResourceAuditFrame` 提供 `import_image` / `image_slot` / `import_buffer` / `record_rejection` / `audit_image` / `audit_buffer` / `audit_sampled_slot` / `audit_device_address` / `audit_pass(queue, pass)` / `before_execute`（消除上层对具体后端 `ResourceFrame` 的 `downcast_mut`）；`RhiPipelineBuilder` 封装计算与光栅管线编译（消除向 Layer 3 泄漏 `PipelinePool`）；`NativeDeviceHandle` 以类型擦除 `Arc<dyn Any + Send + Sync>` 安全桥接外部原生插件（如 `render-ngx`）。

---

## 4. `RhiFramePacket::prepare_submission` 四项因果不变量

在将编译后的 `RhiFramePacket` 送入任何后端提交线程前，`prepare_submission(&mut self)` 强制验证并正规化：

1. **严格前向批次等待**：每条跨队列等待边 `wait.source_batch < batch_idx`，且目标源批次已置位 `needs_signal = true`。
2. **外部内核契约**：`CompiledPassSubmit::External` 仅允许驻留 `RhiQueueKind::Graphics`，须声明至少一个写入目标，提供非空回退管线，且三个调度维度均大于零。
3. **Split-Barrier 事件配对**：每批至多使用 32 个槽。每个声明槽都必须先执行一次 `SetSplitEvent`，随后在同批执行至少一次 `WaitSplitEvent`。重复 Set、越界、未使用或未等待的槽会在分配时间线值前被拒绝。
4. **帧尾多队列汇合**：当批次列表为空或末尾批次不在 `Graphics` 队列时，追加一个空 `Graphics` 批次。从帧尾逆序扫描一次，按队列记录已覆盖的 FIFO 前缀，并沿显式等待边扩展覆盖。仅对尚未覆盖的 `AsyncCompute` 与 `Transfer` 尾批次增加 `StageFlags::ALL_COMMANDS` 等待。处理 B 个批次与 E 条等待边需要 O(B + E) 时间，除输出等待边外只需三个队列计数器。

`prepare_submission` 在分配时间线值前执行，完成后的图形尾批次覆盖其他队列的工作。可用 [commands/tests.rs](../../crates/engine-rhi/src/commands/tests.rs) 检查前向等待、传递覆盖和事件边界。

无头测试中，`MockResourceAudit::strict()` 直接核对导入映射。模拟设备按缓冲完整长度向上对齐到 4 KiB 预留地址范围，映射写入按实际长度校验。`MockRenderEncoder::draw_count` 统计提交的绘制命令条数，一条间接命令内的多次绘制合计为一条。

---

## 5. 相关文档

- Vulkan 1.3 生产级后端实现：[engine-rhi-vulkan.md](engine-rhi-vulkan.md)
- 纯 CPU 确定性 RDG 图编译器：[engine-rdg.md](engine-rdg.md)
- 跨模块 RHI 与 CI 边界契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
