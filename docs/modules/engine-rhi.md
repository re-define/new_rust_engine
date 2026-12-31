# `engine-rhi` — 设备抽象、帧包与命令编码

- **所属层级**　Layer 2
- **Crate 路径**　`crates/engine-rhi`
- **实现入口**　[device.rs](../../crates/engine-rhi/src/device.rs) · [commands.rs](../../crates/engine-rhi/src/commands.rs) · [encoder.rs](../../crates/engine-rhi/src/encoder.rs) · [mock.rs](../../crates/engine-rhi/src/mock.rs)

## 职责与边界

渲染图和渲染系统通过这个包描述资源、命令与同步。公共类型保持后端无关。Vulkan 对象、原生窗口与具体队列的操作留在设备实现中。

- **工作区依赖**　无（外部仅依赖 `anyhow`、`bytemuck`；依赖边界见 [跨模块契约](../contracts-and-interfaces.md)）。

## 数据流与生命周期

调用方使用类型化句柄编码访问和提交依赖。帧包交给设备后，相关资源持续有效直到对应完成值到达。审计设备用于在 CPU 上检查引用顺序与释放行为。

### 协作模块与运行条件

`engine-rhi` 定义图编译器（`engine-rdg`）与渲染特性（`render-*`）面向 GPU 的抽象契约：

1. **64 位类型安全句柄与状态掩码（`src/handles.rs`、`src/types.rs`）**　以 7 类 `#[repr(transparent)] u64` 句柄隐藏底层图形 API 指针，提供 24 种像素 `Format`、对齐 Sync2 语义的 64 位 `StageFlags` / `AccessFlags` 及 128 B 栈内联 `PushConstants`。
2. **纯数据帧提交中间表示（`src/commands.rs`）**　将整帧多队列批次、13 类 `CompiledPassSubmit` 原语、跨批次信号量等待边与批内 32 槽 Split-Barrier 事件编码为可静态校验的数据结构，并在 `RhiFramePacket::prepare_submission` 中闭合因果不变量。
3. **设备资源、管线与命令编码契约（`src/device.rs`、`src/encoder.rs`、`src/pipeline.rs`、`src/surface.rs`）**　以 `RhiDevice` / `RhiBuffer` / `RhiImage` 抽象缓冲与 2D 图像创建、主机映射写入、Bindless 槽注册/延迟退役与即时提交；以 `RenderEncoder` / `ImmediateEncoder` 抽象 Vertex / Task+Mesh 光栅绘制、单渲染通道内动态视口/裁剪切换（`set_viewport_scissor`）及设备能力探测（含 `DeviceCapabilities::r11g11b10_storage` 与四级光追能力）；以 `RhiPipelineBuilder`、`GraphicsPipelineDesc`（默认 Reverse-Z `GreaterOrEqual`、`ColorWriteMask::RGB` 与 alpha/additive/premultiplied 混合预设）和 `SwapchainConfig`（`PresentMode::FifoLatestReady`、`PresentPacing`、`AcquireStatus::DeviceLost`、SDR/HDR10）统一描述管线与呈现。
   - [`RhiDevice::register_images`](../../crates/engine-rhi/src/device.rs) 接收可变的 `RhiImageBinding` 切片。`sampled` 指定采样布局，`storage` 请求存储槽，`paired` 同时申请两种槽。输入须为未注册的有效视图。成功后将槽号写回原项，未申请的一侧仍为 `u32::MAX`。任何一项无效或可用容量不足时整批报错，调用方可以安全释放本批未发布的图像和视图。
4. **无头资源审计桩（`src/mock.rs`）**　无需显卡驱动或 Vulkan Loader 即可在纯 CPU 单元测试中验证 RDG 编译产物的资源导入、别名区间与读写声明。

### 布局

- **7 类 `#[repr(transparent)] u64` 不透明句柄（`src/handles.rs`）**
  `BufferHandle`、`ImageHandle`、`ImageViewHandle`、`PipelineHandle`、`PipelineLayoutHandle`、`CommandBufferHandle`、`DescriptorSetHandle`（`0` 为 `null()`），配套 `WHOLE_SIZE` / `REMAINING_*` 哨兵常量。
- **栈内联 `PushConstants`（`src/types.rs`）**
  `struct PushConstants { data: [u8; 128], len: u8 }`（**129 B**），匹配 Vulkan 最低保证的 128 B 预算。`from_pod::<T>` 在编译期断言大小，`from_bytes` 在构造时断言长度（发布构建同样拒绝超长输入）。
- **四级光线追踪能力阶梯 `RayTracingTier`（`src/encoder.rs`）**
  - `None`：不支持 `ray_query` 或 `acceleration_structure`；
  - `StandardKhr`：标准 `VK_KHR_acceleration_structure` + `VK_KHR_ray_query`；
  - `ClusterAccelerated`：额外支持 `VK_NV_cluster_acceleration_structure` 与可选空间分区顶层加速结构（`partitioned_acceleration`，对应 `VK_NV_partitioned_acceleration_structure`）；
  - `PathTracingSer`：同时具备硬件光追管线与 Shader Execution Reordering。
- **`CompiledPassSubmit` 13 类执行原语（`src/commands.rs`）**
  `External`（DLSS/NGX 等原生内核 + 内联回退）、`Acceleration`、`GraphicsSecondary`、`ParallelSecondary`、`ComputeDispatch`、`ComputeDispatchIndirect`、`CopyImageToBuffer`、`BarrierOnly`、`ClearColorImage`、`FillBuffer`、`CopyBuffer`、`SetSplitEvent`、`WaitSplitEvent`。
- **审计、管线构建与原生桥接契约**　`ResourceAuditFrame` 提供 `import_image` / `image_slot` / `import_buffer` / `record_rejection` / `audit_image` / `audit_buffer` / `audit_sampled_slot` / `audit_pass(queue, pass)` / `before_execute`；`RhiPipelineBuilder` 封装管线编译；`NativeDeviceHandle` 以类型擦除 `Arc<dyn Any + Send + Sync>` 桥接外部原生插件（如 `render-ngx`）。

### `RhiFramePacket::prepare_submission` 的提交前检查

在将帧包送入后端提交线程前，`prepare_submission(&mut self)` 先检查上传命令和批次，再补全帧尾等待。拒绝非法输入时不追加批次，也不预留时间线值。无上传的空帧仍可提交。

1. **严格前向批次等待**　每条跨队列等待边满足 `wait.source_batch < batch_idx`，源批次已置位 `needs_signal = true`，且消费者等待阶段非空。只有满足这些条件的边才可计入帧尾汇合。
2. **外部内核契约**　`CompiledPassSubmit::External` 仅允许驻留 `RhiQueueKind::Graphics`，须声明至少一个写入目标、提供非空回退管线且三个调度维度均大于零。
3. **Split-Barrier 事件配对**　每批至多使用 32 个槽；每个声明槽必须先执行一次 `SetSplitEvent`，再在同批执行至少一次 `WaitSplitEvent`；重复 Set、越界、未使用或未等待的槽在分配时间线值前被拒绝。
4. **帧尾多队列汇合**　当批次列表为空或末尾批次不在 `Graphics` 队列时，追加空 `Graphics` 批次；从帧尾逆序扫描一次，按队列记录已覆盖的 FIFO 前缀并沿显式等待边扩展覆盖，仅对尚未覆盖的 `AsyncCompute` 与 `Transfer` 尾批次追加 `StageFlags::ALL_COMMANDS` 等待。处理 $B$ 个批次与 $E$ 条等待边耗时 $O(B + E)$，除输出等待边外仅需三个队列计数器。

上传检查在资源审计关闭时也执行。上传两端都须提供有效的非空句柄。缓冲复制用明确的正字节数，禁止 `WHOLE_SIZE` 和两端的偏移加长度溢出。图像仅接受 `Undefined` 新建上传与 `ShaderReadOnlyOptimal` 常驻更新，至少有一个区域，且每个区域的偏移非负、各维尺寸非零、mip 位于声明范围内。实际分配大小、压缩块边界和资源存活期由[设备资源审计](engine-rhi-vulkan.md)核对。

边界回归见 [commands/tests.rs](../../crates/engine-rhi/src/commands/tests.rs)；无头测试通过 `MockResourceAudit::strict()` 核对 RDG 资源导入映射、别名区间与读写审计。

## 修改与扩展

`StageFlags::PRE_RASTERIZATION_SHADERS` 表示设备已启用的光栅化前着色阶段。跨传统顶点和 Mesh 路径的着色器读取用这个集合，异步计算队列只声明计算阶段。着色器阶段和访问掩码须同时满足[图编译契约](engine-rdg.md)。

增加命令时同时更新编码器、帧包访问枚举、审计实现、后端翻译和必要的 RDG 降级路径。明确偏移使用字节还是元素，并说明零长度区间与所有权。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-rhi`。

先构造非法资源引用或错误提交顺序，确认审计设备能发现。再核对实际后端录制，检查提交后没有引用被提前重用，设备退出时无存活资源。

### 关联文档

- Vulkan 1.4/1.3 后端实现：[engine-rhi-vulkan.md](engine-rhi-vulkan.md)
- 纯 CPU 确定性 RDG 图编译器：[engine-rdg.md](engine-rdg.md)
- 跨模块 RHI 与模块边界契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
