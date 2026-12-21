# `engine-rhi` 模块技术文档

> **架构层级**：Layer 1 — 后端无关图形硬件抽象层（Backend-Agnostic RHI Contract）  
> **物理路径**：[`crates/engine-rhi/`](../../crates/engine-rhi/)  
> **核心定位**：定义引擎渲染层与底层图形 API 之间的纯类型契约（透明 64-bit 资源句柄、位掩码标志代数、管线与特化常量描述、Dynamic Rendering / Synchronization2 屏障模型、跨厂商硬件光追分级、命令编码器 Trait 与外部 SDK 扩展钩子），严格保持**零 `ash`、零 `gpu-allocator`、零平台 WSI 依赖**。

---

## 1. 模块定位与核心职责

在 `NewRustEngine` 的分层渲染体系中，`engine-rhi` 处于最底层的抽象接口位置，为上层 [`engine-render-core`](../../crates/engine-render-core/) 与全部 8 个 `render-*` 特性渲染包屏蔽具体图形 API（当前实现为 [`engine-rhi-vulkan`](../../crates/engine-rhi-vulkan/)，未来可扩展 DX12 / Metal）的头文件、C FFI 结构体与句柄生命周期细节。

其核心职责可归纳为五条不可变契约：

1. **零开销类型安全资源句柄（Opaque 64-bit Handles）**：通过 `#[repr(transparent)]` 封装 8 类 GPU 对象句柄（`BufferHandle`、`ImageHandle`、`ImageViewHandle`、`SamplerHandle`、`PipelineHandle`、`PipelineLayoutHandle`、`CommandBufferHandle`、`DescriptorSetHandle`），在 ABI 上与 `u64` 完全等价，同时在 Rust 类型系统层面彻底杜绝缓冲区/图像/视图句柄混用。
2. **统一位掩码与数据格式词汇表**：提供涵盖 24 种像素格式变体（23 种标准格式 + `Undefined` + `Custom(i32)`）、11 种图像布局（`ImageLayout`）、管线阶段掩码（`StageFlags`）、内存访问掩码（`AccessFlags`）及光追实例标志（`GeometryInstanceFlags`）的纯 Rust 类型系统。
3. **现代显式管线与特化常量模型**：以 Reverse-Z（默认 `CompareOp::GreaterOrEqual`）、无传统 `VkRenderPass` 的 Dynamic Rendering（`DynamicRenderingPassDesc`）和 Vertex / Task+Mesh 双光栅化路径（`GraphicsShaderStages`）为核心，内建 SPIR-V 特化常量（`SpecializationEntry` / `SpecializationValue`）4 字节小端编码。
4. **跨厂商硬件光追分层与能力探测**：通过 `RayTracingCapabilities`、`RayTracingTier`（4 级枚举）与 `RayTracingBackend` Trait 解耦 NVIDIA CLAS 集群加速结构、AMD/Intel 标准 KHR 硬件光线查询以及未来 SER 路径追踪管线。
5. **命令编码与第三方 SDK 逃生舱**：定义 `RenderEncoder`、`ImmediateEncoder` 编码接口，以及供 `render-ngx`（DLSS / NGX）等外部 SDK 接入设备扩展协商与 RDG 外部 Compute Kernel 录制的 `ExtensionRequest` / `NativeDeviceProbe` / `ExternalKernel` / `ExternalDispatch`（含强制回退管线机制）。

---

## 2. 代码架构与真实文件布局

[`crates/engine-rhi/`](../../crates/engine-rhi/) 仅依赖工作区中的 `anyhow` 与 `bytemuck` 两个轻量基础库，无任何图形驱动或窗口系统依赖。全包共 8 个文件：

| 文件路径 | 核心职责与公开符号 |
| :--- | :--- |
| [`crates/engine-rhi/Cargo.toml`](../../crates/engine-rhi/Cargo.toml) | 包配置，仅声明 `anyhow` 与 `bytemuck` 两项依赖（严格零 `ash` / 零 `gpu-allocator` / 零 WSI） |
| [`crates/engine-rhi/src/lib.rs`](../../crates/engine-rhi/src/lib.rs) | 顶层模块入口，平坦重导出 `commands`、`encoder`、`handles`、`pipeline`、`surface`、`types` 全部核心符号 |
| [`crates/engine-rhi/src/handles.rs`](../../crates/engine-rhi/src/handles.rs) | `define_handle!` 宏与 8 种透明 64-bit GPU 句柄；`DeviceSize`、`WHOLE_SIZE`、`REMAINING_MIP_LEVELS`、`REMAINING_ARRAY_LAYERS` |
| [`crates/engine-rhi/src/types.rs`](../../crates/engine-rhi/src/types.rs) | `define_flags!` 位掩码宏；零堆分配内联 `PushConstants`（`[u8; 128]`）；`Format`、`MemoryLocation`、`BufferUsage`、`ImageUsage`、`ImageAspect`、`ShaderStage`、`StageFlags`、`AccessFlags`、`GeometryInstanceFlags`、`ImageLayout`、`LoadOp`/`StoreOp`、`ClearValue`、`BufferCopy`、`BufferImageCopy` |
| [`crates/engine-rhi/src/pipeline.rs`](../../crates/engine-rhi/src/pipeline.rs) | `RasterSource`、`GraphicsShaderStages`、`GraphicsPipelineDesc`、`ComputePipelineDesc`、`ColorBlendAttachment`、`ColorWriteMask`、`SpecializationValue`、`SpecializationEntry` 及单元测试 |
| [`crates/engine-rhi/src/commands.rs`](../../crates/engine-rhi/src/commands.rs) | `MAX_SPLIT_BARRIER_EVENTS`（32）、`ImageBarrierDesc`、`MemoryBarrierDesc`、`BufferBarrierDesc`、`BarrierPlan`、`RhiQueueKind`（`Graphics`/`AsyncCompute`/`Transfer`）、`DynamicAttachmentDesc`、`DynamicRenderingPassDesc`、`StagingCopyCmd`、`StagingImageRegion`、`StagingImageCopyCmd`、`ExternalKernel`、`ExternalDispatch`、`AccelerationKernel`、`ResourceSiteDesc`、`ResourceAuditFrame`、`CompiledPassSubmit`（含 `ParallelSecondary` / `ClearColorImage` / 字节范围 `FillBuffer` & `CopyBuffer`）、`RhiSubmitBatch`、`RhiFramePacket`（三队列因果校验 `prepare_submission`） |
| [`crates/engine-rhi/src/encoder.rs`](../../crates/engine-rhi/src/encoder.rs) | `RenderEncoder`、`ImmediateEncoder`、`RayTracingTier`、`RayTracingCapabilities`、`RayTracingBackend`、`DeviceCapabilities`、`NativeDeviceProbe`、`ExtensionRequest` |
| [`crates/engine-rhi/src/surface.rs`](../../crates/engine-rhi/src/surface.rs) | `AcquireStatus`、`PresentMode`、`SurfaceColorSpace`、`SwapchainConfig`（SDR 默认与 HDR10 预设） |

---

## 3. 核心算法原理与数学公式

虽然 `engine-rhi` 是纯抽象接口层，但其 ABI 映射、位掩码代数、光追能力分级、特化常量二进制编码以及 Sync2 内存依赖抽象均具备严格的形式化定义，是后端无损翻译与零开销运行的数学前提。

### 3.1 透明 64-bit 句柄的零开销双射映射

[`handles.rs`](../../crates/engine-rhi/src/handles.rs) 通过 `define_handle!` 为每一类 GPU 对象生成 `#[repr(transparent)] pub struct H(u64)`，满足内存布局恒等式：

$$
\operatorname{size\_of}(H) = 8\text{ B}, \qquad \operatorname{align\_of}(H) = 8\text{ B}, \qquad H::\text{null}() \iff 0 \in \mathbb{Z}_{2^{64}}
$$

对于任意 Vulkan 对象句柄 $v \in \mathcal{V}_k$（如 `vk::Buffer`、`vk::Image`，在 Vulkan 规范中通过 `ash::vk::Handle::as_raw` 统一为 64-bit 整数）与抽象句柄 $h \in \mathcal{H}_k$，存在编译期可完全内联的双射 $\phi_k : \mathcal{V}_k \leftrightarrow \mathcal{H}_k$：

$$
\phi_k(v) = H_k::\text{from\_raw}(v.\text{as\_raw}()), \qquad \phi_k^{-1}(h) = V_k::\text{from\_raw}(h.\text{as\_raw}())
$$

由于每个句柄都是独立的新类型（Newtype），类型检查器在编译期静态禁止不同域 $k_1 \neq k_2$ 之间的隐式混淆（$\mathcal{H}_{k_1} \cap \mathcal{H}_{k_2} = \varnothing$），而运行时生成的机器指令与直接传递寄存器宽度 `u64` 完全相同（**零堆分配、零查表开销**）。同时定义三个哨兵全范围常量：

$$
\text{WHOLE\_SIZE} = 2^{64} - 1, \qquad \text{REMAINING\_MIP\_LEVELS} = 2^{32} - 1, \qquad \text{REMAINING\_ARRAY\_LAYERS} = 2^{32} - 1
$$

恰好与 Vulkan `VK_WHOLE_SIZE`、`VK_REMAINING_MIP_LEVELS`、`VK_REMAINING_ARRAY_LAYERS` 数值一致，在 [`ImageBarrierDesc::full_range`](../../crates/engine-rhi/src/commands.rs) 中直接构造全子资源范围屏障描述。

### 3.2 位掩码偏序代数（Bounded Join-Semilattice）

[`types.rs`](../../crates/engine-rhi/src/types.rs) 的 `define_flags!` 宏与 [`pipeline.rs`](../../crates/engine-rhi/src/pipeline.rs) 的 `ColorWriteMask` 为每个位标志域 $F \subseteq \{0, 1\}^w$（$w \in \{32, 64\}$）定义了有界并半格结构 $(F, \lor, \mathbf{0}, \sqsubseteq)$：

- **空元（底元）**：$x.\text{is\_empty}() \iff x = \mathbf{0}$
- **并运算（BitOr / BitOrAssign）**：$x \lor y = \text{bitwise\_or}(x, y)$，满足交换律、结合律与幂等律（$x \lor x = x$），构成后续 `engine-rhi-vulkan` Sync2 全局屏障折叠归并的代数基础
- **偏序包含关系（`contains`）**：$x \sqsupseteq y \iff (x \land y) = y$
- **非空交集判定（`intersects`）**：$x \cap y \neq \varnothing \iff (x \land y) \neq \mathbf{0}$

其中关键位宽与编码如下：

| 位掩码类型 | 底层宽度 $w$ | 已分配有效位 | 典型语义 |
| :--- | :---: | :---: | :--- |
| `BufferUsage` | `u32` | 10 bits（`0..9`） | 含 BDA `SHADER_DEVICE_ADDRESS`（`1<<7`）及光追 AS 构建/存储位（`1<<8`, `1<<9`） |
| `ImageUsage` | `u32` | 6 bits（`0..5`） | `TRANSFER_SRC/DST`, `SAMPLED`, `STORAGE`, `COLOR_ATTACHMENT`, `DEPTH_STENCIL_ATTACHMENT` |
| `ImageAspect` | `u32` | 3 bits（`0..2`） | `COLOR`, `DEPTH`, `STENCIL` |
| `ShaderStage` | `u32` | 5 atomic bits + 2 组合 | `ALL_GRAPHICS = VERTEX \| FRAGMENT \| TASK \| MESH`；`ALL = ALL_GRAPHICS \| COMPUTE` |
| `StageFlags` | `u64` | 15 bits（`0..14`） | 对应 Sync2 `VkPipelineStageFlags2`（含 `ACCELERATION_STRUCTURE_BUILD`、`MESH_SHADER`、`TASK_SHADER`） |
| `AccessFlags` | `u64` | 19 bits（`0..18`） | 对应 Sync2 `VkAccessFlags2`（含 `ACCELERATION_STRUCTURE_READ/WRITE`） |
| `GeometryInstanceFlags` | `u32` | 4 bits（`0..3`） | 严格对齐 `VkGeometryInstanceFlagBitsKHR` 低 4 位 |
| `ColorWriteMask` | `u32` | 4 bits（`0..3`） | `R \| G \| B \| A = 0b1111 = ALL` |

### 3.3 跨厂商硬件光追分层判定函数 `RayTracingTier`

[`encoder.rs`](../../crates/engine-rhi/src/encoder.rs) 定义了 4 级全序能力枚举 `RayTracingTier`（`None(0) < StandardKhr(1) < ClusterAccelerated(2) < PathTracingSer(3)`）。设硬件能力布尔向量为：

$$
\mathbf{c} = (q,\; a,\; c_{\text{clas}},\; p_{\text{rt}},\; r_{\text{ser}}) \in \{0, 1\}^5
$$

其中 $q = \text{ray\_query}$、$a = \text{acceleration\_structure}$、$c_{\text{clas}} = \text{cluster\_acceleration}$、$p_{\text{rt}} = \text{ray\_tracing\_pipeline}$、$r_{\text{ser}} = \text{invocation\_reorder}$。则 `RayTracingCapabilities::tier(self)` 实现的确定性分段判定函数为：

$$
T(\mathbf{c}) = \begin{cases}
\text{None}\ (0), & \text{if } \neg(q \land a) \\
\text{PathTracingSer}\ (3), & \text{if } (q \land a) \land (p_{\text{rt}} \land r_{\text{ser}}) \\
\text{ClusterAccelerated}\ (2), & \text{if } (q \land a) \land \neg(p_{\text{rt}} \land r_{\text{ser}}) \land c_{\text{clas}} \\
\text{StandardKhr}\ (1), & \text{if } (q \land a) \land \neg(p_{\text{rt}} \land r_{\text{ser}}) \land \neg c_{\text{clas}}
\end{cases}
$$

同时提供标准跨厂商基线谓词：

$$
\text{supports\_standard\_khr}(\mathbf{c}) \iff q \land a \iff T(\mathbf{c}) \ge \text{StandardKhr}
$$

**工程意义**：
- 无硬光追核显或旧显卡满足 $\neg(q \land a)$，落入 `None`，渲染管线自动退回屏幕空间与软件光线求交；
- AMD RDNA2/3/4、Intel Arc、NVIDIA Turing/Ampere/Ada（未启用 CLAS）均满足 $q \land a$，进入 `StandardKhr`，驱动 `engine-render-core` 中的跨厂商 `KhrBlasPool`；
- 支持 `VK_NV_cluster_acceleration_structure` 的 NVIDIA Blackwell/Ada 驱动进入 `ClusterAccelerated`，启用集群模板 CLAS 零冗余构建；
- 同时具备 RT Pipeline 与 Shader Execution Reordering（`VK_NV_ray_tracing_invocation_reorder`）的平台晋级 `PathTracingSer`。

### 3.4 SPIR-V 特化常量 4 字节小端等宽打包

在 [`pipeline.rs`](../../crates/engine-rhi/src/pipeline.rs) 中，`SpecializationValue` 覆盖 SPIR-V 规范最常用的四种标量类型（`Bool`、`I32`、`U32`、`F32`）。为了与 `VkSpecializationMapEntry` / `VkSpecializationInfo` 的内存布局无缝衔接，`to_le_bytes(self)` 将全部 4 种变体等宽编码为 4 字节小端字（32-bit word）：

$$
\operatorname{enc}(v) = \begin{cases}
\text{LE}_{32}(\mathbb{I}[b]), & v = \text{Bool}(b),\quad \mathbb{I}[\text{true}]=1,\ \mathbb{I}[\text{false}]=0\ (\text{匹配 } \texttt{VkBool32}) \\
\text{LE}_{32}(x_{\text{two's comp}}), & v = \text{I32}(x) \\
\text{LE}_{32}(u), & v = \text{U32}(u) \\
\text{LE}_{32}(\text{IEEE754}_{32}(f)), & v = \text{F32}(f)
\end{cases}
$$

对于包含 $n$ 个条目的特化切片 $[(k_0, v_0), \dots, (k_{n-1}, v_{n-1})]$，后端只需构造连续字节流 $B \in \{0,\dots,255\}^{4n}$，第 $i$ 项的偏移恒为 $\text{offset}_i = 4i$、长度恒为 $\text{size}_i = 4$，彻底消除跨类型对齐填充歧义并保持 $O(n)$ 编码复杂度。

### 3.5 Dynamic Rendering 与 Sync2 两级依赖抽象模型

[`commands.rs`](../../crates/engine-rhi/src/commands.rs) 将渲染目标生命周期与管线同步抽象为两个正交数据结构：

1. **Dynamic Rendering 描述（`DynamicRenderingPassDesc`）**：彻底移除 Vulkan 1.0 时代复杂的 `VkRenderPass` / `VkFramebuffer` 兼容性矩阵，每通道仅声明渲染矩形 `render_area: Rect2D`、可变长颜色附件列表 `color_attachments: Vec<DynamicAttachmentDesc>` 和可选深度附件 `depth_attachment: Option<DynamicAttachmentDesc>`。每个附件明确其视图、预期布局、`(load_op, store_op)` 与 `clear_value`。
2. **Synchronization2 屏障计划（`BarrierPlan`）**：将同一点同步拆分为三类描述符集合：

   $$
   \mathcal{P} = \bigl(\mathcal{M},\; \mathcal{I},\; \mathcal{B}\bigr)
   $$

   - $\mathcal{M}$：`Vec<MemoryBarrierDesc>`，表示全局内存范围执行+内存依赖 $(S_{\text{src}}, A_{\text{src}}) \to (S_{\text{dst}}, A_{\text{dst}})$，广泛用于瞬态堆别名交接与纯计算间同步；
   - $\mathcal{I}$：`Vec<ImageBarrierDesc>`，附加子资源范围 $(m_0, \Delta m, l_0, \Delta l, \text{aspect})$ 及布局迁移 $L_{\text{old}} \to L_{\text{new}}$；
   - $\mathcal{B}$：`Vec<BufferBarrierDesc>`，附加字节区间 $[\text{offset}, \text{offset} + \text{size})$。
   - 此外，`MAX_SPLIT_BARRIER_EVENTS = 32` 规定了单批次中 RDG 可分配给拆分屏障（`SetEvent`/`WaitEvents`）的 GPU-only 事件上限。

---

## 4. 运行时逻辑与执行流程

`engine-rhi` 自身不拥有任何线程、队列或运行时状态；它作为纯静态契约，贯穿“设备初始化能力协商 → 管线创建 → RDG 录制与外部内核派发 → 队列提交与呈现”全链路。下图展示了 `engine-rhi` 各类契约在引擎运行时的数据流向：

```mermaid
flowchart LR
    subgraph Bootstrap["设备引导与能力协商"]
        ExtReq["ExtensionRequest + NativeDeviceProbe"]
        Caps["DeviceCapabilities / RayTracingCapabilities"]
        Tier["RayTracingTier (0..3)"]
        Caps --> Tier
    end

    subgraph Build["管线与资源描述符构建"]
        Handles["8x Opaque u64 Handles"]
        PipeDesc["GraphicsPipelineDesc / ComputePipelineDesc"]
        Spec["SpecializationEntry (4B LE)"]
        Spec --> PipeDesc
    end

    subgraph Record["命令编码与 RDG 翻译"]
        Plan["BarrierPlan (Memory/Image/Buffer)"]
        DynRP["DynamicRenderingPassDesc"]
        RE["RenderEncoder Trait"]
        IE["ImmediateEncoder Trait"]
        ExtK["ExternalDispatch (ExternalKernel + Fallback)"]
        Queue["RhiQueueKind (Graphics / AsyncCompute)"]
    end

    subgraph TransferAndWSI["传输与交换链表面"]
        DMA["StagingCopyCmd / StagingImageCopyCmd"]
        Swap["SwapchainConfig / AcquireStatus"]
    end

    Bootstrap -->|"驱动功能分支"| Build
    Build -->|"零开销 u64 传递"| Record
    Record -->|"后端翻译为 Vulkan 1.3"| Vulkan["engine-rhi-vulkan"]
    TransferAndWSI -->|"异步 DMA & 呈现"| Vulkan
```

在 `RenderEncoder` 的运行时契约中，一个关键的渐进降级设计体现在 [`draw_indexed_indirect_count`](../../crates/engine-rhi/src/encoder.rs) 的默认实现上：
- 当硬件/后端支持 `VK_KHR_draw_indirect_count`（`supports_draw_indirect_count() == true`）时，后端覆写该方法直接录制 GPU 驱动的变长间接绘制；
- 若不支持，默认实现自动安全回退到固定上限 `draw_indexed_indirect(buffer, offset, max_draw_count, stride)`，由着色器侧将超出有效数量的实例设为 0 顶点的空槽。

同理，[`ExternalDispatch`](../../crates/engine-rhi/src/commands.rs) 在契约层面强制每个 `ExternalKernel`（如 DLSS-RR / NGX 外部评价）都必须携带 `fallback_pipeline`、`fallback_push` 与 `groups`：即便外部插件在运行期评测失败，RHI 线程也必须立即回退执行内置后备计算管线，确保下游 RDG Pass 总能读到有效图像而不触发黑屏或验证错误。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上下游依赖拓扑

- **上游输入**：仅依赖 `anyhow`（错误处理）与 `bytemuck`（`push_constants<T: Pod>` 的零拷贝字节视图转换）。**不依赖任何其他工作区内部 crate，零 `ash` 依赖，零 `gpu-allocator` 依赖，零窗口系统依赖**。
- **下游消费方**：
  - [`engine-rhi-vulkan`](../../crates/engine-rhi-vulkan/)：将全部句柄、位掩码、屏障计划、管线描述符翻译为 Vulkan 1.3 / Sync2 / Dynamic Rendering / KHR & NV 光追调用，并实现 `RenderEncoder`、`ImmediateEncoder`、`RayTracingBackend`。
  - [`engine-render-core`](../../crates/engine-render-core/)：基于 `engine-rhi` 类型构建 RDG、瞬态资源、GPU 场景与管线注册表（同时通过 `engine-rhi` 暴露统一命令与管线抽象给上层特性包）。
  - 全部特性渲染包：[`render-geometry`](../../crates/render-geometry/)、[`render-material`](../../crates/render-material/)、[`render-shadow`](../../crates/render-shadow/)、[`render-lighting`](../../crates/render-lighting/)、[`render-denoise`](../../crates/render-denoise/)、[`render-effects`](../../crates/render-effects/)、[`render-post`](../../crates/render-post/) 均直接依赖 `engine-rhi` 构造管线与屏障描述符。

### 5.2 CI 依赖边界守卫

工作区边界测试 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) 在 CI 中通过 `cargo metadata --no-deps --offline --locked` 强校验以下架构红线：

1. **`engine-rhi` 零后端污染**：`engine-rhi/Cargo.toml` 严禁引入 `ash`、`engine-rhi-vulkan` 或任何 `scene-*`/`render-*` crate。
2. **`render-*` 零互依赖**：所有 `render-*` 包及 `engine-render-core` 均不得相互依赖（禁止 `render-A -> render-B` 或 `engine-render-core -> render-*`），由 `engine-runtime` 统一装配。
3. **特性渲染包禁直连 Vulkan**：`render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 生产依赖中禁止出现 `engine-rhi-vulkan` 或 `ash`（`render-lighting` 仅在 `[dev-dependencies]` 中用于集成测试）。
4. **场景归属单向性**：所有 `engine-*` 与 `render-*` 包禁止反向依赖任何 `scene-*` 包。

---

## 6. 验证命令与测试覆盖

### 6.1 单元测试与边界检查命令

```powershell
# 运行 engine-rhi 全部单元测试（含特化常量 4B 小端编码与 4 级光追 Tier 矩阵判定）
cargo test -p engine-rhi

# 验证工作区模块边界（确认零 ash 污染与零 render-* 互依赖）
cargo test -p engine-runtime --test module_boundaries
```

当前 [`crates/engine-rhi/src/pipeline.rs`](../../crates/engine-rhi/src/pipeline.rs) 内置单元测试覆盖：
- `specialization_values_encode_four_byte_words`：验证 `Bool(true/false)`、`U32`、`I32`、`F32` 精确编码为 4 字节小端字（含 `VkBool32` 语义）。
- `ray_tracing_tiers_classify_all_vendor_profiles`：验证无硬光追（`None`）、AMD RDNA / 标准 KHR（`StandardKhr`）、NVIDIA CLAS（`ClusterAccelerated`）及 SER 路径追踪（`PathTracingSer`）四类厂商画像的完整分层与 `DeviceCapabilities` 集成。

### 6.2 端到端真机回归基线（RTX 5070）

依托 `engine-rhi` 统一句柄与 Sync2/Dynamic Rendering 抽象层，全引擎在 NVIDIA RTX 5070 真机实测中达到以下零故障基线：

| 测试场景 | 平均帧率 | GPU 故障 / 校验错误 | 备注 |
| :--- | :---: | :---: | :--- |
| `scene-afterlight`（Afterlight） | **92.2 FPS** | `faults: 0` | 全功能光追照明 + 虚拟几何 + VSM + 重建管线 |
| `scene-kovir`（Kovir） | **126.5 FPS** | `faults: 0` | 大世界植被与开放环境管线 |
