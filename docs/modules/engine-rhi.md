# engine-rhi · 后端无关图形硬件抽象契约与命令编码接口

[模块索引](../modules.md) · [包清单](../../crates/engine-rhi/Cargo.toml) · [engine-rhi-vulkan](engine-rhi-vulkan.md) · [模块边界](../module-boundaries.md) · [引擎全景架构](../architecture.md)

## 1. 模块作用与定位

`engine-rhi` 是引擎最轻量的图形抽象基础包，为 `engine-rhi-vulkan`、`engine-render-core` 以及 7 个 `render-*` 功能包提供**完全脱离 Vulkan / `ash` / `gpu-allocator` 与平台 WSI 依赖**的统一类型与接口契约：
1. **零图形驱动与平台依赖**：`Cargo.toml` 仅依赖 `anyhow` 与 `bytemuck`，不包含 `ash`、`gpu-allocator` 或 `raw-window-handle`，确保几乎所有上层渲染功能包（`render-geometry`、`render-material`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`）均可完全隔离底层 API 细节。
2. **零开销不透明句柄与全量描述子**：通过 `#[repr(transparent)]` 封装 8 类 64-bit 不透明句柄（`BufferHandle`、`ImageHandle`、`PipelineHandle` 等），并定义格式、内存位置、用途/阶段/访问位掩码、管线状态、动态渲染附件、Sync2 屏障计划与跨平台交换链配置，由后端做零成本位映射。
3. **统一命令编码与能力探测 trait**：提供 `RenderEncoder`、`ImmediateEncoder`、`RayTracingBackend`、`ExternalKernel` 及 `ExtensionRequest`，支撑并行二级命令录制、同步初始化上传、硬件光追能力查询与外部 SDK 插件（如 `render-ngx`）扩展协商。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与 Trait | 设计职责 |
| --- | --- | --- |
| [lib.rs](../../crates/engine-rhi/src/lib.rs) | 扁平重导出全部 6 个子模块符号 | 统一向工作区暴露句柄、类型、管线、命令、编码器与表面配置契约 |
| [handles.rs](../../crates/engine-rhi/src/handles.rs) | `BufferHandle`、`ImageHandle`、`ImageViewHandle`、`SamplerHandle`、`PipelineHandle`、`PipelineLayoutHandle`、`CommandBufferHandle`、`DescriptorSetHandle`、`DeviceSize`、`WHOLE_SIZE`、`REMAINING_MIP_LEVELS`、`REMAINING_ARRAY_LAYERS` | 宏生成 64-bit 透明句柄（含 `NULL`/`is_null`/`from_raw`/`as_raw`），隔离底层原生对象指针 |
| [types.rs](../../crates/engine-rhi/src/types.rs) | `Extent2D`/`Extent3D`、`Offset2D`/`Offset3D`、`Rect2D`、`Format`（含 `Custom(i32)`）、`MemoryLocation`、`ImageLayout`、`IndexType`、`LoadOp`/`StoreOp`、`ClearValue`、`BufferCopy`/`BufferImageCopy`；位掩码 `BufferUsage`、`ImageUsage`、`ImageAspect`、`ShaderStage`、`StageFlags`、`AccessFlags`、`GeometryInstanceFlags` | 定义全部后端无关标量几何、像素/压缩格式、显存位置与 Sync2 阶段/访问位掩码（支持 `|`/`&`/`!`/`contains`/`intersects`） |
| [pipeline.rs](../../crates/engine-rhi/src/pipeline.rs) | `GraphicsPipelineDesc`、`ComputePipelineDesc`、`SpecializationEntry`、`SpecializationValue`（`Bool`/`I32`/`U32`/`F32`）、`GraphicsShaderStages`（`Vertex` / `Mesh` 含可选 `task`）、`RasterSource`、`ColorBlendAttachment`（`opaque`/`alpha_blend`/`additive`）、`CompareOp`、`CullMode`、`FrontFace`、`PolygonMode`、`SampleCount`、`ColorWriteMask` | 描述计算管线与完整动态渲染图形管线（支持多颜色附件混合、深度偏置、MSAA、SPIR-V 特化常量与传统 VS/FS 或 Task+Mesh 管线） |
| [commands.rs](../../crates/engine-rhi/src/commands.rs) | `BarrierPlan`（`MemoryBarrierDesc`、`ImageBarrierDesc`、`BufferBarrierDesc`）、`RhiQueueKind`（`Graphics`/`AsyncCompute`）、`DynamicRenderingPassDesc`/`DynamicAttachmentDesc`、`StagingCopyCmd`、`StagingImageCopyCmd`/`StagingImageRegion`、`ExternalKernel`、`ExternalDispatch`、`MAX_SPLIT_BARRIER_EVENTS`（32） | 承载 RDG 降级后的屏障计划、动态渲染通道描述、DMA 上传拷贝与外部计算核（带同帧原生计算回退参数） |
| [encoder.rs](../../crates/engine-rhi/src/encoder.rs) | `RenderEncoder`（含 `draw_indexed_indirect_count` / `supports_draw_indirect_count`）、`ImmediateEncoder`、`RayTracingTier`（`None` / `StandardKhr` / `ClusterAccelerated` / `PathTracingSer`）、`RayTracingCapabilities`（含 `ray_tracing_pipeline`/`invocation_reorder`/`opacity_micromap`/`max_ray_recursion_depth`）、`RayTracingBackend`、`DeviceCapabilities`（含 `draw_indirect_count`/`descriptor_buffer`/`shader_object`/`max_push_constants_size`）、`NativeDeviceProbe`、`ExtensionRequest` | 抽象二级/一级图形命令录制、同步初始化上传、跨厂商分级硬件光追/网格着色器/现代扩展能力查询与外部 SDK 扩展协商钩子 |
| [surface.rs](../../crates/engine-rhi/src/surface.rs) | `SwapchainConfig`（含 `hdr10()`）、`PresentMode`（`Immediate`/`Mailbox`/`Fifo`/`FifoRelaxed`）、`SurfaceColorSpace`（`SrgbNonlinear`/`Hdr10St2084`/`ExtendedSrgbLinear`）、`AcquireStatus`（`Image`/`OutOfDate`/`Timeout`） | 定义跨平台呈现表面格式、HDR 色域、呈现模式与有界超时图像获取结果 |

---

## 3. 契约分层与跨包流向

```mermaid
flowchart TD
  RHI["engine-rhi\n(纯抽象句柄 / 格式 / 屏障 / 管线描述 / Encoder & Capability Traits)"]
  VK["engine-rhi-vulkan\n(实现 RenderEncoder / ImmediateEncoder / RayTracingBackend,\nconvert.rs 零开销映射 ash::vk 与 gpu-allocator)"]
  CORE["engine-render-core\n(RDG 屏障与瞬态池 / PipelineRegistry / RenderContext)"]
  FEATS["render-geometry / render-material / render-lighting /\nrender-denoise / render-effects / render-post\n(零 engine-rhi-vulkan 与 ash 依赖)"]
  SHD["render-shadow\n(句柄与描述走 engine-rhi; 仅 VsmShadowState 延迟分配走 engine-rhi-vulkan)"]
  NGX["render-ngx\n(实现 ExtensionRequest 与 ExternalKernel 接入外部重建)"]

  RHI --> VK
  RHI --> CORE
  RHI --> FEATS
  RHI --> SHD
  VK --> CORE
  VK --> SHD
  VK --> NGX
  CORE --> FEATS
  CORE --> SHD
  CORE --> NGX
```

- **句柄安全边界**：除 `engine-rhi-vulkan::vulkan_interop` 仅面向厂商 SDK（如 `render-ngx`）开放极窄逃生口外，所有引擎上层代码均通过 `engine-rhi` 不透明句柄与描述子操作 GPU 资源。
- **零重编译隔离**：修改 Vulkan 后端内部提交或显存实现不会触发纯依赖 `engine-rhi` 的契约变动，同时为未来接入 DX12 / Metal / WebGPU 后端保留完整抽象边界。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | 无（底层叶子包） |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖 | `ash`、`gpu-allocator`、`raw-window-handle`、任何平台 WSI 或引擎上层包 |
| 上层使用者 | [engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-render-core](engine-render-core.md)、[render-geometry](render-geometry.md)、[render-material](render-material.md)、[render-shadow](render-shadow.md)、[render-lighting](render-lighting.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-post](render-post.md) |

---

## 5. 验证命令

```powershell
# 核对 engine-rhi 仅依赖 anyhow / bytemuck（零 ash / raw-window-handle）
cargo tree --locked -p engine-rhi -e normal --depth 1
cargo test --locked -p engine-rhi
```
