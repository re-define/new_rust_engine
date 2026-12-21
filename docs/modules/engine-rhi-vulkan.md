# `engine-rhi-vulkan` 模块技术文档

> **架构层级**：Layer 2 — Vulkan 1.3 现代显式后端实现层（Vulkan 1.3 RHI Backend）  
> **物理路径**：[`crates/engine-rhi-vulkan/`](../../crates/engine-rhi-vulkan/)  
> **核心定位**：基于 `ash` 与 `gpu-allocator` 实现 [`engine-rhi`](../../crates/engine-rhi/) 抽象契约，提供三硬件队列与四条时间线信号量并发调度、Synchronization2 全局内存屏障折叠、跨厂商标准 KHR 光追与 NVIDIA CLAS 集群共享模板加速、无锁并行 Secondary Command Buffer 录制、防拖放死锁交换链状态机以及零 UAF 单调代次生命周期审计。

---

## 1. 模块定位与核心职责

`engine-rhi-vulkan` 是引擎底层与物理 GPU 驱动之间的唯一直接边界。除面向第三方原生 SDK（如 `render-ngx` / DLSS）的极窄受控通道 [`vulkan_interop.rs`](../../crates/engine-rhi-vulkan/src/vulkan_interop.rs) 外，本包在公共 API 中**不重导出任何 `ash::vk` 或 `gpu-allocator` 类型**，而是平坦重导出 `engine_rhi::*` 与后端托管资源类型。

其核心职责分为六大支柱：

1. **Vulkan 1.3 设备引导与多队列拓扑**：优先选取支持 Vulkan 1.3 的独立 GPU，自动探测独立 Async Compute 与 Dedicated DMA Transfer 队列族，启用 Dynamic Rendering、Synchronization2、Timeline Semaphores、Buffer Device Address（BDA）、Bindless Descriptor Indexing、Scalar Block Layout、`VK_EXT_mesh_shader`、跨厂商 KHR 光追及可选 NV CLAS。
2. **专属 RHI 线程与四时间线 DAG 提交引擎**：在独立操作系统线程 `engine-rhi-thread` 中独占 `vkQueueSubmit2`、`vkQueuePresentKHR`、延迟销毁回收（`DeferredDeletionQueue`）与 Bindless 槽位回收（`BindlessHeap::reclaim_completed`），保持 `MAX_FRAMES_IN_FLIGHT = 2` 帧深度流水线。
3. **Sync2 全局内存屏障折叠（`r.Vulkan.UseMemoryBarrierOpt`）**：在后端降低层自动将所有 `MemoryBarrierDesc`、无队列族所有权迁移的 `BufferBarrierDesc` 以及同布局 `ImageBarrierDesc` 位或折叠为单个 `VkMemoryBarrier2`，仅对真实发生布局迁移的图像发射 `VkImageMemoryBarrier2`。
4. **双层硬件光追引擎（Standard KHR + NV CLAS）**：既支持面向 AMD RDNA2+/Intel Arc/NVIDIA 的跨厂商 `KhrBlas`（静态 `PREFER_FAST_TRACE` 与动态 `ALLOW_UPDATE` 原地 Refit）与 `RayTopLevel`，也支持 `VK_NV_cluster_acceleration_structure` rev 4 的 `SharedClusterTemplate` 资产级模板共享与多姿态零冗余实例化。
5. **多线程无锁命令录制与持久化管线缓存**：提供 `worker_slots × MAX_FRAMES_IN_FLIGHT` 矩阵式 `WorkerCommandPools`、`SecondaryRecorder`（Dynamic Rendering 继承）与磁盘持久化 `PipelinePool`（`VkPipelineCache` 原子落盘）。
6. **VRAM 统一账本、GPU 时间戳剖析与单调代次审计**：基于 `gpu-allocator` 实现物理显存分类计费、瞬态堆别名绑定（`TransientMemoryHeap`）、独立队列时钟域时间戳解码（`GpuProfiler`）与可选全量代次安全审计器（`ResourceValidation`）。

---

## 2. 代码架构与真实文件布局

[`crates/engine-rhi-vulkan/`](../../crates/engine-rhi-vulkan/) 经模块化拆分后共包含 38 个文件（含 1 个测试用 `.slang` 光追验证着色器），全部按职责内聚组织：

| 模块目录 / 文件路径 | 核心职责与关键类型 |
| :--- | :--- |
| [`Cargo.toml`](../../crates/engine-rhi-vulkan/Cargo.toml) / [`src/lib.rs`](../../crates/engine-rhi-vulkan/src/lib.rs) | 依赖声明（`ash`, `gpu-allocator`, `crossbeam-channel`, `raw-window-handle`, `engine-rhi`, `engine-core`, `engine-telemetry`）与公共 API 导出 |
| [`src/device.rs`](../../crates/engine-rhi-vulkan/src/device.rs) | `VulkanDevice`、`QueueFamilyIndices`、`MAX_FRAMES_IN_FLIGHT = 2`、物理设备评分选择、扩展协商、`immediate_submit` / `immediate_transfer_submit` |
| [`src/convert.rs`](../../crates/engine-rhi-vulkan/src/convert.rs) | `engine-rhi` 句柄/格式/位掩码到 `ash::vk` / `gpu-allocator` 的内联零开销转换 |
| [`src/convert/barriers.rs`](../../crates/engine-rhi-vulkan/src/convert/barriers.rs) | Sync2 全局内存屏障折叠算法 `build_vk_barriers_with_stats` 与 `BarrierFoldStats` 及单元测试 |
| [`src/ray_tracing.rs`](../../crates/engine-rhi-vulkan/src/ray_tracing.rs) | 跨厂商 KHR 光追探测 `KhrRayTracingProbe`、`KhrRayTracingDevice`、`KhrBlas`（构建 + `refit`）、`KhrBlasInput` 与 GPU 单元测试 |
| [`src/mega.rs`](../../crates/engine-rhi-vulkan/src/mega.rs) | `VK_NV_cluster_acceleration_structure` rev 4 子模块入口 |
| [`src/mega/abi.rs`](../../crates/engine-rhi-vulkan/src/mega/abi.rs) | NV CLAS rev 4 扩展特征探测、`MegaDevice` 函数指针加载、`Limits`、`Template`(72B)/`Instantiate`(32B)/`Bottom`(16B) 布局断言 |
| [`src/mega/build.rs`](../../crates/engine-rhi-vulkan/src/mega/build.rs) | `AccelerationBuild`（统一封装 `Clusters`/`KhrBlas`/`Scene`）、`ClusterRange`、`GeometryInput`、`ResidentClusters`、`BuildResources`（`compile` / `compile_trusted`） |
| [`src/mega/shared.rs`](../../crates/engine-rhi-vulkan/src/mega/shared.rs) | `SharedScratchPool`、`SharedClusterTemplate`（资产级一次 `op=3` 编译）、`SharedClusterInstances`（多姿态 `op=4` + `op=1` 零冗余实例化） |
| [`src/mega/tlas.rs`](../../crates/engine-rhi-vulkan/src/mega/tlas.rs) | `RayInstance`（64B，编译期断言等价 `VkAccelerationStructureInstanceKHR`）、`RayTopLevel`（2 的幂次自动扩容 TLAS） |
| [`src/mega/tests.rs`](../../crates/engine-rhi-vulkan/src/mega/tests.rs) / [`src/test_ray.slang`](../../crates/engine-rhi-vulkan/src/test_ray.slang) | NV CLAS 模板→实例→BLAS→TLAS→RayQuery 端到端 GPU 回归测试与多姿态共享模板测试 |
| [`src/rhi_thread.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) | `RhiThread` 线程句柄、`RhiStats`（含 `bind_calls_saved`、`parallel_secondary_cmds`）、`submit_async` / `submit_and_wait` / `wait_frame` / `flush` / 无锁 `resize_swapchain` |
| [`src/rhi_thread/submit.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/submit.rs) | `rhi_thread_loop`、`submit_transfer_batch`、三队列（Graphics / AsyncCompute / 独立 Transfer 帧内批）+ 四时间线 Fork/Join 多波次调度核心 |
| [`src/rhi_thread/record.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs) | `record_pass`（13 种 `CompiledPassSubmit` 变体）、`RecordState` 计算管线与 Bindless 描述符集绑定去重、`record_parallel_secondary_slice` Worker 并行二级录制、Split Barrier（`SetEvent2`/`WaitEvents2`）与 `ExternalDispatch` 异常回退 |
| [`src/rhi_thread/uploads.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/uploads.rs) | 新建图像（`Transfer` 拷贝 + `Graphics` 布局转换）与常驻图集补丁（`Graphics` 原地更新）的双路径上传逻辑 |
| [`src/rhi_thread/present.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/present.rs) | `pack_extent`/`unpack_extent`、`acquire_swapchain_image`、`record_swapchain_blit` |
| [`src/rhi_thread/tests.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/tests.rs) | Secondary CmdBuf + DMA 读回测试与 10 帧异步流水线压力测试 |
| [`src/commands.rs`](../../crates/engine-rhi-vulkan/src/commands.rs) | 命令子模块入口 |
| [`src/commands/pools.rs`](../../crates/engine-rhi-vulkan/src/commands/pools.rs) | `WorkerCommandPools`（每 Worker 每帧槽预分配 8 个 Secondary CmdBuf + 动态 4 批溢出缓存） |
| [`src/commands/encoders.rs`](../../crates/engine-rhi-vulkan/src/commands/encoders.rs) | `SecondaryRecorder`（实现 `RenderEncoder`）与 `VulkanImmediateEncoder`（实现 `ImmediateEncoder`） |
| [`src/commands/packet.rs`](../../crates/engine-rhi-vulkan/src/commands/packet.rs) | 从 `engine-rhi` 重导出后端无关的 `CompiledPassSubmit`、`RhiSubmitBatch`、`RhiFramePacket`（支持 `Graphics` / `AsyncCompute` / `Transfer` 三队列因果校验） |
| [`src/commands/tests.rs`](../../crates/engine-rhi-vulkan/src/commands/tests.rs) | 计算尾自动 Join、External 校验与非法依赖/Split Event 拦截单元测试 |
| [`src/batch_pool.rs`](../../crates/engine-rhi-vulkan/src/batch_pool.rs) | `BatchPool`（每队列族每帧槽高水位 Primary CmdBuf 与 `DEVICE_ONLY` `VkEvent` 池） |
| [`src/memory.rs`](../../crates/engine-rhi-vulkan/src/memory.rs) / [`src/memory/inventory.rs`](../../crates/engine-rhi-vulkan/src/memory/inventory.rs) / [`src/memory/tests.rs`](../../crates/engine-rhi-vulkan/src/memory/tests.rs) | `DeviceMemory`、`DeviceAllocation`、按 `MemoryClass` 计费账本、`VK_EXT_memory_budget` 预算查询与 `GpuAllocationReport` 块级对账审计 |
| [`src/resources.rs`](../../crates/engine-rhi-vulkan/src/resources.rs) / [`src/resources/images.rs`](../../crates/engine-rhi-vulkan/src/resources/images.rs) | `GpuBuffer`（`BufferMemory::{Owned, Shared}`）、`GpuImage`、持久池化线性/非线性 `TransientMemoryHeap`、`TransientImage`、`TransientBuffer`、`BindlessHeap`（4096 Sampled / 1024 Storage / 64 Sampler / 128B PushConstant）、`StagingRingBuffer`、`PageLease`、`DeferredDeletionQueue` |
| [`src/pipelines.rs`](../../crates/engine-rhi-vulkan/src/pipelines.rs) | `PipelinePool`（支持 `PackedSpecialization`、Task+Mesh/Vertex 图形管线、`VkPipelineCache` 原子磁盘持久化） |
| [`src/swapchain.rs`](../../crates/engine-rhi-vulkan/src/swapchain.rs) | `VulkanSwapchain`（跨 Win32/Wayland/Xcb/Xlib/Metal 表面、HDR10/scRGB/sRGB 格式协商、100 ms 有界获取、安全旧链退休重试） |
| [`src/validation.rs`](../../crates/engine-rhi-vulkan/src/validation.rs) / [`src/validation/frame.rs`](../../crates/engine-rhi-vulkan/src/validation/frame.rs) / [`src/validation/images.rs`](../../crates/engine-rhi-vulkan/src/validation/images.rs) / [`src/validation/tests.rs`](../../crates/engine-rhi-vulkan/src/validation/tests.rs) | `ResourceValidation`、`ResourceFrame`、`ResourceSite`、`ImageInfo`（单调代次句柄/BDA/BC 压缩块拷贝/别名堆全链路生命周期审计） |
| [`src/profiler.rs`](../../crates/engine-rhi-vulkan/src/profiler.rs) | `GpuProfiler`、`TimestampSlot`（支持 `Isolated`/`Overlap` 双模式与独立队列时钟域回绕解码） |
| [`src/vulkan_interop.rs`](../../crates/engine-rhi-vulkan/src/vulkan_interop.rs) | 专供 `render-ngx` 等厂商 SDK 插件使用的极窄原生 Vulkan 句柄出口 |

---

## 3. 核心算法原理与数学公式

### 3.1 Vulkan 1.3 三硬件队列与四条时间线信号量 DAG 同步数学模型

在 [`device.rs`](../../crates/engine-rhi-vulkan/src/device.rs) 与 [`rhi_thread/submit.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/submit.rs) 中，引擎识别三类独立硬件队列族 $\mathcal{Q} = \{Q_G, Q_C, Q_X\}$：
- $Q_G$（Graphics + Compute）：主图形与回退队列；
- $Q_C$（Dedicated Async Compute）：满足 `COMPUTE && !GRAPHICS` 的独立异步计算队列（不可用时退化至 $Q_G$）；
- $Q_X$（Dedicated Transfer）：满足 `TRANSFER && !GRAPHICS && !COMPUTE` 的独立 DMA 传输队列（不可用时退化至 $Q_G$）。

为消除跨队列的队列族所有权转移（QFOT）开销，[`GpuBuffer`](../../crates/engine-rhi-vulkan/src/resources.rs) 与常规可采样/存储 [`GpuImage`](../../crates/engine-rhi-vulkan/src/resources/images.rs) 默认以 `VK_SHARING_MODE_CONCURRENT` 声明所有参与队列族，而深度附件（`DEPTH_STENCIL_ATTACHMENT`）刻意保持 `VK_SHARING_MODE_EXCLUSIVE` 以保留硬件层级 Z 压缩（HiZ / DCC）。

系统维护 **4 条 64-bit 单调递增时间线信号量（Timeline Semaphores）** 构成全局跨队列偏序时钟：

$$
\mathcal{T} = \{\, T_G\ (\texttt{graphics\_timeline}),\; T_C\ (\texttt{compute\_timeline}),\; T_X\ (\texttt{transfer\_timeline}),\; T_F\ (\texttt{fork\_timeline}) \,\}
$$

其中引入独立于 $T_G$ 的 `fork_timeline`（$T_F$，由 RHI 线程独占）至关重要：它承载帧内 `Graphics -> AsyncCompute` 的 Fork 信号，从而保证 $T_G$ **严格保持每帧原子递增 1**（帧 $f$ 保留唯一目标值 $t_f$），使延迟销毁队列、Bindless 槽位回收与帧槽轮转只需订阅单调标量 $T_G$。

设并发帧槽数 $M = \texttt{MAX\_FRAMES\_IN\_FLIGHT} = 2$，帧 $f$ 映射到槽位 $s = f \bmod M$，记前一帧已提交的图形时间线为 $t_{\text{prev}}$，本帧预留的目标时间线为 $t_f = t_{\text{prev}} + 1$。整帧提交流程构成严格的无环有向图（DAG）：

1. **槽位复用等待（仅等待 $N - M$ 帧，绝不阻塞 $N - 1$ 帧）**：

   $$
   \text{CPU\_Wait}\bigl(T_G \ge \text{slot\_tl}[s]\bigr) \;\land\; \text{CPU\_Wait}\bigl(T_C \ge \text{slot\_comp\_tl}[s]\bigr)
   $$

   等待完成后立即推进资源回收：$\text{completed} = \operatorname{query}(T_G)$，触发 `deletion_queue.collect(completed)` 与 `bindless.reclaim_completed(completed)`。

2. **异步 DMA 传输批（$Q_X$）**：将 `packet.image_copies` 按 `old_layout == Undefined` 划分为新建图像集 $\mathcal{U}_{\text{fresh}}$ 与常驻图集补丁集 $\mathcal{U}_{\text{res}}$（Vulkan 1.3 规范禁止纯 Transfer 队列将图像转换至 `SHADER_READ_ONLY_OPTIMAL`）：
   - 当缓冲拷贝集 $\mathcal{C}_{\text{buf}} \neq \varnothing$ 或 $\mathcal{U}_{\text{fresh}} \neq \varnothing$ 时，在 $Q_X$ 录制并提交：

     $$
     \text{Wait}(Q_X) = \begin{cases} \{(T_G, t_{\text{prev}}, \texttt{COPY})\}, & \text{if } \mathcal{C}_{\text{buf}} \neq \varnothing \land t_{\text{prev}} > 0 \\ \varnothing, & \text{otherwise} \end{cases}, \qquad \text{Signal}(Q_X) = \{(T_X, v_X)\}
     $$
   - $\mathcal{U}_{\text{fresh}}$ 在 $Q_X$ 处于 `TRANSFER_DST_OPTIMAL` 完成拷贝后，在首图形批 $b_{\text{first\_gfx}}$ 序言阶段执行 `uploads::make_sampled` 切入 `SHADER_READ_ONLY_OPTIMAL`；而 $\mathcal{U}_{\text{res}}$（如 SVT 物理瓦片图集原地补丁）直接在 $b_{\text{first\_gfx}}$ 序言阶段执行，天然排在帧 $N-1$ 着色器读之后。

3. **多队列 Fork/Join 批次集合 $\{B_0, B_1, \dots, B_{K-1}\}$**：
   令 `starts_frame(i)` 为 $i = b_{\text{first\_gfx}} \lor (\text{is\_async}(B_i) \land B_i.\text{wait\_batches} = \varnothing)$，批次 $B_i$ 的等待集合 $W(B_i)$ 与信号集合 $S(B_i)$ 严格定义为：
   $$
   W(B_i) = \underbrace{\mathbb{I}[\text{starts\_frame}(i)] \cdot \bigl(\{(T_G, t_{\text{prev}})\} \cup \{(T_X, v_X) \mid v_X > 0\}\bigr)}_{\text{帧间及 DMA 依赖}} \;\cup\; \underbrace{\bigl\{\, (\sigma_j, v_j, \text{stage}_{j \to i}) \mid (j, \text{stage}_{j \to i}) \in B_i.\text{wait\_batches} \,\bigr\}}_{\text{帧内跨队列 Fork/Join 边}} \;\cup\; \underbrace{\mathbb{I}[i = b_{\text{last\_gfx}} \land \text{acq}] \cdot \{S_{\text{acq}}[s]\}}_{\text{交换链图像就绪}}
   $$
   $$
   S(B_i) = \begin{cases}
   \{(T_C, v_C)\}, & \text{if } \text{is\_async}(B_i) \\
   \mathbb{I}[B_i.\text{needs\_signal}] \cdot \{(T_F, v_F)\} \;\cup\; \mathbb{I}[i = b_{\text{last\_gfx}}] \cdot \bigl(\{(T_G, t_f)\} \cup \{S_{\text{pres}}[\text{img\_idx}]\}\bigr), & \text{if } \neg\text{is\_async}(B_i)
   \end{cases}
   $$
   此外，[`RhiFramePacket::prepare_submission`](../../crates/engine-rhi-vulkan/src/commands/packet.rs) 在预留时间线前静态强制校验所有依赖边满足因果偏序 $j < i \land B_j.\text{needs\_signal}$、所有 Split Event 满足先 `Set` 后 `Wait` 且无重设，并自动追加尾图形批汇合未 Join 的异步计算尾批，从而严格证明：**当 $T_G \ge t_f$ 时，帧 $f$ 的所有图形、计算与传输批次必已全部退休**。

### 3.2 Sync2 全局内存屏障折叠（`r.Vulkan.UseMemoryBarrierOpt`）

在 [`convert/barriers.rs`](../../crates/engine-rhi-vulkan/src/convert/barriers.rs) 中，给定 RDG 下发的逻辑屏障计划 $\mathcal{P} = (\mathcal{M}, \mathcal{I}, \mathcal{B})$，记输入屏障总数为 $N_{\text{in}} = |\mathcal{M}| + |\mathcal{I}| + |\mathcal{B}|$。由于引擎跨队列缓冲全部采用 `CONCURRENT` 共享模式（无队列族所有权转移），将图像屏障集 $\mathcal{I}$ 依据是否发生物理布局切换二分为：

$$
\mathcal{I}_{=} = \{\, b \in \mathcal{I} \mid L_{\text{old}}(b) = L_{\text{new}}(b) \,\}, \qquad \mathcal{I}_{\neq} = \{\, b \in \mathcal{I} \mid L_{\text{old}}(b) \neq L_{\text{new}}(b) \,\}
$$

构造可折叠集合 $\mathcal{F} = \mathcal{M} \cup \mathcal{B} \cup \mathcal{I}_{=}$。利用 Vulkan Synchronization2 阶段与访问掩码构成的有界并半格单调性，在单次线性扫描中将 $\mathcal{F}$ 内全部逻辑屏障按位或归并为一个全局 `VkMemoryBarrier2`：

$$
\begin{aligned}
S_{\text{src}}^{*} &= \bigvee_{b \in \mathcal{F}} \operatorname{vk\_stage}(b.\text{src\_stage}), &
A_{\text{src}}^{*} &= \bigvee_{b \in \mathcal{F}} \operatorname{vk\_access}(b.\text{src\_access}), \\
S_{\text{dst}}^{*} &= \bigvee_{b \in \mathcal{F}} \operatorname{vk\_stage}(b.\text{dst\_stage}), &
A_{\text{dst}}^{*} &= \bigvee_{b \in \mathcal{F}} \operatorname{vk\_access}(b.\text{dst\_access})
\end{aligned}
$$

**布局切换保底定理（Layout-Transition Preservation & Soundness）**：
1. **无损安全性**：对任意 $b \in \mathcal{F}$，因 $S_{\text{src}}(b) \sqsubseteq S_{\text{src}}^{*}$、$A_{\text{src}}(b) \sqsubseteq A_{\text{src}}^{*}$、$S_{\text{dst}}(b) \sqsubseteq S_{\text{dst}}^{*}$、$A_{\text{dst}}(b) \sqsubseteq A_{\text{dst}}^{*}$，且全局内存作用域覆盖全部缓冲区与图像内存范围，归并后的单条 `VkMemoryBarrier2` 在 Vulkan 内存模型中严格蕴含 $\mathcal{F}$ 中每一条可用性/可见性依赖边，绝不引入数据竞争；
2. **布局保底不变式**：对所有 $b \in \mathcal{I}_{\neq}$（例如 `ColorAttachmentOptimal -> ShaderReadOnlyOptimal` 或 `Undefined -> General`），必须逐条保留为带精确 `VkImageSubresourceRange` 的 `VkImageMemoryBarrier2`，确保驱动正确执行硬件压缩元数据（DCC/HTILE）解压缩或清除操作；
3. **屏障压缩率**：最终提交给驱动的物理屏障结构体数量为
   $$
   N_{\text{out}} = \mathbb{I}[\mathcal{F} \neq \varnothing] + |\mathcal{I}_{\neq}| \le N_{\text{in}}, \qquad \text{saved} = N_{\text{in}} - N_{\text{out}}
   $$
   从而大幅减少驱动命令处理器的每对象 Cache Flush 与 `VkDependencyInfo` 描述符遍历开销。

**RTX 5070 真机实测压缩收益**：

| 实测场景 | 折叠前逻辑屏障 $N_{\text{in}}$ | 折叠后物理屏障 $N_{\text{out}}$ | 节省屏障数 | 降幅 |
| :--- | :---: | :---: | :---: | :---: |
| `scene-afterlight`（Afterlight） | **386** | **195** | 191 | **49.5%** |
| `scene-kovir`（Kovir） | **345** | **181** | 164 | **47.5%** |

两类代表性大场景物理 Sync2 屏障降幅均稳定在 **~48–50%**。

### 3.3 跨厂商标准 KHR 光追与 NVIDIA CLAS 共享模板加速数学模型

#### (A) 跨厂商标准 KHR 光追（[`ray_tracing.rs`](../../crates/engine-rhi-vulkan/src/ray_tracing.rs) & [`mega/tlas.rs`](../../crates/engine-rhi-vulkan/src/mega/tlas.rs)）

`KhrRayTracingProbe::probe` 仅强依赖三项零厂商绑定的标准扩展（`VK_KHR_acceleration_structure`、`VK_KHR_deferred_host_operations`、`VK_KHR_ray_query`），并独立探测可选高阶能力（`VK_KHR_ray_tracing_pipeline`、通过原语结构 `sType = 1_000_581_000 / 1_000_490_000` 精确探测 `VK_EXT/NV_ray_tracing_invocation_reorder`、以及 `VK_EXT_opacity_micromap`）。

- **双模式 `KhrBlas` 构建策略**：

  $$
  \text{flags}(\text{allow\_update}) = \begin{cases} \texttt{PREFER\_FAST\_BUILD} \mid \texttt{ALLOW\_UPDATE}, & \text{动态变形网格（支持原地 Refit）} \\ \texttt{PREFER\_FAST\_TRACE}, & \text{静态网格（最高求交吞吐）} \end{cases}
  $$

- **Scratch 地址对齐与容量包络**：查询 `vkGetAccelerationStructureBuildSizesKHR` 得到 $(S_{\text{as}}, S_{\text{build}}, S_{\text{update}})$，统一按

  $$
  S_{\text{scratch}} = \max(S_{\text{build}}, S_{\text{update}}, 256) + A_{\text{scratch}}, \qquad \text{addr}_{\text{scratch}} = \operatorname{align\_up}\bigl(\text{BDA}(\text{scratch}),\; A_{\text{scratch}}\bigr)
  $$

  预分配，使后续动态 `KhrBlas::refit` 仅需原地覆写 `vertices` 缓冲并发射 `BuildAccelerationStructureModeKHR::UPDATE`（`src = dst = handle`），零重新分配。
- **`RayTopLevel` 实例与扩容**：`RayInstance` 严格 `#[repr(C)]` 64 B（编译期断言 `size_of::<RayInstance>() == size_of::<VkAccelerationStructureInstanceKHR>()`），按 $C_{\text{cap}} = \operatorname{next\_power\_of\_two}(\max(N_{\text{inst}}, 1))$ 几何扩容，均摊扩容开销 $O(1)$。

#### (B) NVIDIA CLAS 集群加速与资产级共享模板（[`mega/{abi,build,shared}.rs`](../../crates/engine-rhi-vulkan/src/mega/shared.rs)）

面向 `VK_NV_cluster_acceleration_structure` rev 4（枚举基址 `NV_BASE = 1_000_569_000`），引擎手写并编译期验证三类核心间接构建记录布局：

$$
\operatorname{size\_of}(\texttt{Template}) = 72\text{ B}, \qquad \operatorname{size\_of}(\texttt{Instantiate}) = 32\text{ B}, \qquad \operatorname{size\_of}(\texttt{Bottom}) = 16\text{ B}
$$

每个集群满足硬件限制 $1 \le v \le \min(V_{\max}, 256)$、$1 \le t \le \min(T_{\max}, 511)$，并在 `Template.counts` 中按 32-bit 位域打包：

$$
\text{counts} = t \;\mid\; (v \ll 9) \;\mid\; (1 \ll 24) \;\mid\; (1 \ll 28), \qquad \text{geometry} = 4 \ll 29
$$

表示 9-bit 三角形/顶点数、全精度 `R32G32B32_SFLOAT` 顶点、1 字节 `UINT8` 局部索引与不透明三角形标志。

硬件驱动对齐常数取三类结构上确界与 256 B 下界：

$$
a = \max\bigl(p.\text{cluster},\; p.\text{template},\; p.\text{blas},\; 256\bigr), \qquad a_{\text{scratch}} = \max\bigl(p.\text{scratch},\; A_{\text{khr\_scratch}},\; 1\bigr)
$$

三阶段 CLAS 管线步长分别为：

$$
\Delta_{\text{tpl}} = \operatorname{align\_up}(S_{\text{op}=3}^{(1)},\; a), \qquad \Delta_{\text{inst}} = \operatorname{align\_up}(S_{\text{op}=4}^{(1)},\; a), \qquad \Delta_{\text{blas}} = \operatorname{align\_up}(S_{\text{op}=1}^{(C)},\; a)
$$

- **传统全量编译（`BuildResources::compile`）**：每批依次发射 3 条间接操作：`op = 3`（模板编译）→ `op = 4`（集群实例化）→ `op = 1`（集群 BLAS 装配）。
- **资产级共享模板优化（`SharedClusterTemplate` + `SharedClusterInstances`）**：对同一蒙皮/风动资产（含 $C$ 个集群），仅在资产首次出现时执行**一次** `op = 3` 编译得到持久 `SharedClusterTemplate`；此后每帧对 $P$ 个活跃变形姿态（$1 \le P \le P_{\text{cap}}$），将单份 `GpuOnly` 存储缓冲划分为 $[\text{CLAS 区域}: C P \Delta_{\text{inst}} \;\mid\; \text{BLAS 区域}: P \Delta_{\text{blas}}]$，并将全部间接控制数组以 16 B 对齐紧致打包进**单一** `CpuToGpu` 缓冲（`[clas_dst_addrs | blas_dst_addrs | Instantiate[CP] | Bottom[P]]`），每帧仅执行两条命令 `[op = 4, op = 1]`，彻底实现 **`op = 3` 零冗余重编**，同时经由按 $\max(2^{\lceil \log_2 \text{need}\rceil}, 1\text{ MiB})$ 增长的 `SharedScratchPool` 复用临时 Scratch 显存。
- **阶段间自动屏障**：每条 `AccelerationBuild::record` 末尾统一发射一条 Sync2 `ACCELERATION_STRUCTURE_BUILD_KHR -> (ACCELERATION_STRUCTURE_BUILD_KHR | COMPUTE_SHADER)` 内存屏障，保障 `op=3 -> op=4 -> op=1 -> TLAS -> RayQuery` 全链路地址与结构可见性。

### 3.4 无锁 `AtomicU64` 视口合并与 100 ms 防拖放死锁交换链状态机

在 Windows/Linux 窗口实时拖拽缩放期间，操作系统事件循环每秒可产生数百次尺寸变更；若通过阻塞通道发送 Resize 消息或以 `u64::MAX` 无限等待 `vkAcquireNextImageKHR`，极易与 Win32 模态拖拽循环产生死锁。

[`rhi_thread/present.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/present.rs) 与 [`swapchain.rs`](../../crates/engine-rhi-vulkan/src/swapchain.rs) 采用两级解耦机制根治该问题：

1. **Wait-Free `AtomicU64` 视口合并方程**：

   $$
   \text{pack}(w, h) = \bigl((w \text{ as u64}) \ll 32\bigr) \;\mid\; (h \text{ as u64}), \qquad \text{unpack}(p) = \bigl((p \gg 32)\text{ as u32},\; (p \land \texttt{0xFFFF\_FFFF})\text{ as u32}\bigr)
   $$

   UI/主线程调用 `RhiThread::resize_swapchain` 仅执行一次 `desired_extent.store(pack(w, h), Release)`（严格 $O(1)$ 无锁、永不阻塞），自动将连续抖动的中间尺寸合并为最新目标值；RHI 线程在提交帧前以 `Acquire` 加载并比对当前 `sc.extent`。
2. **100 ms 有界获取与旧链安全退休状态机**：
   - `VulkanSwapchain::acquire_next_image` 使用固定超时 $\tau_{\text{acq}} = 100{,}000{,}000\text{ ns} = 100\text{ ms}$，在拖拽阻塞时返回 `AcquireStatus::Timeout`，RHI 线程干净跳过本帧 Blit/Present 而不挂起；
   - `VulkanSwapchain::recreate` 在调用 `vkCreateSwapchainKHR` 之前先将 `old = self.swapchain` 移出并置 `self.swapchain = null()`——因为 Vulkan 规范规定即便新建失败，`oldSwapchain` 也已退休不可再用——随后立即销毁 `old`；若因拖拽瞬间表面尺寸突变导致创建失败，立即以 `old = null()` 重新查询 `surface_capabilities` 重试一次；
   - 当窗口最小化至 $0 \times 0$ 时返回 `Ok(false)` 并保持 `need_recreate = true`，跳过呈现直至窗口恢复；
   - 同步等待接口 [`RhiThread::wait_frame`](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) 同样以 100 ms 时间片轮询 `vkWaitSemaphores` 并结合 `check_health()` 监视 RHI 线程故障锁（`OnceLock<String>`），彻底防止后端异常时主线程永久死等。

### 3.5 单调代次句柄生命周期审计（`ResourceValidation`）

[`validation.rs`](../../crates/engine-rhi-vulkan/src/validation.rs)、[`validation/frame.rs`](../../crates/engine-rhi-vulkan/src/validation/frame.rs) 与 [`validation/images.rs`](../../crates/engine-rhi-vulkan/src/validation/images.rs) 实现零侵入（关闭时仅单次 `Option` 分支开销）、开启时 100% 精准捕获 GPU UAF / 句柄复用混淆 / BDA 越界 / 瞬态别名越界与内存泄漏的设备级账本：

1. **严格单调代次分配**：每注册一个资源节点 $k \in \{\text{Allocation}, \text{Buffer}, \text{Image}, \text{View}, \text{Acceleration}, \text{Descriptor}(s, b, i)\}$，分配全局单调递增代次 $g = \text{next\_id} \gets \text{next\_id} + 1$，并写入活跃映射 `current[k] = g`。驱动或 Bindless 空闲链表回收旧裸句柄并复用时，必分配新代次 $g' > g$，从而保证 `expected[k] != current[k]` 立即检出陈旧句柄误用。
2. **所有权父链传递保护**：资源节点形成有根森林：

   $$
   \text{Descriptor} \to \text{View} \to \text{Image} \to \text{Allocation}, \qquad \text{Acceleration} \to \text{Buffer} \to \text{Allocation}
   $$

   帧清单 `ResourceFrame::touch(k)` 沿父指针一路向上遍历整条祖先链，对每个代次 $g$ 校验存活且未被标记退休（`retire_after.is_none()`），并记录帧级读写位置 `ResourceSite`。
3. **两阶段原子时间线预留（零时间线空洞不变式）**：`ResourceValidation::reserve` 在 `inspect_commands` 中验证全部 Buffer Copy、Image DMA、BDA 区间（基于 `BTreeMap<u64, u64>` 前驱查找 $\max\{a \in \text{addresses} \mid a \le p\}$，检验 $\text{size} > 0 \land (p - a) + \text{size} \le \text{bytes}$）、`AccelerationBuild` 及 `External` 附件；**全部通过后**才原子递增 `graphics_timeline_value`，并刷新每个受保护代次的保护水位 $\text{protection}(g) = t_f$。任何被拒绝的帧绝不会在时间线上留下无法 Signal 的空洞。
4. **压缩块与子资源拷贝字节足迹验证（[`validation/images.rs`](../../crates/engine-rhi-vulkan/src/validation/images.rs)）**：对 Mip 层级 $m$、块尺寸 $(b_x, b_y, b_z)$（BC5/BC7 为 $(4,4,1)$、每块 16 B；非压缩格式为 $(1,1,1)$、每像素 $B_{\text{blk}} \in \{1,4,8\}\text{ B}$）、起始偏移 $\text{start}_d$ 与拷贝边长 $\text{len}_d$，校验维度边界 $L_d(m) = \max(E_d \gg m, 1)$ 与块对齐约束：

   $$
   b_d \mid \text{start}_d \;\land\; \bigl(b_d \mid \text{len}_d \;\lor\; \text{start}_d + \text{len}_d = L_d(m)\bigr), \qquad \text{bytes} = B_{\text{blk}} \cdot \prod_{d \in \{x,y,z\}} \left\lceil \frac{\text{len}_d}{b_d} \right\rceil
   $$

5. **销毁与收尾定理**：任何资源在完成时间线 $t_{\text{done}}$ 处销毁时，必须满足 $\text{protection}(g) \le t_{\text{done}} \land (\text{retire\_after} \le t_{\text{done}})$；引擎关闭调用 `ResourceValidation::finish()` 时强制断言 $\text{faults} = 0 \land \text{live} = \varnothing$。

### 3.6 单调环形 Staging 缓冲、VRAM 对账与 GPU 时间戳回绕解码

- **单调 64-bit `StagingRingBuffer`（[`resources.rs`](../../crates/engine-rhi-vulkan/src/resources.rs)）**：维护单调不回绕的逻辑指针 $h$（`head`）与 $t$（`tail`），容量 $C$。分配长度 $L$、对齐 $a \ge 16$ 时，令 $h' = \operatorname{align\_up}(h, a)$、$p = h' \bmod C$；若 $p + L > C$ 则显式绕回尾部填充 $\Delta = C - p$，使物理偏移 $p \gets 0$、起点 $s = h' + \Delta$，终点 $e = s + L$，仅当 $e - t \le C$ 时分配成功。因 $h, t$ 永不取模截断，彻底消除满环绕边界覆写活跃 GPU 字节的经典 Bug。
- **GPU 独立队列时间戳回绕解码（[`profiler.rs`](../../crates/engine-rhi-vulkan/src/profiler.rs)）**：严禁跨不同硬件队列相减时钟；对有效位宽为 $v$、时钟周期为 $p_{\text{ns}}$ 的硬件队列，掩码 $M_v = \texttt{u64::MAX} \gg (64 - v)$，两相邻时间戳 $a, b$ 的耗时精确解码为：

  $$
  \Delta t_{\text{ms}}(a, b) = \bigl((b \mathbin{\ominus_{64}} a) \land M_v\bigr) \cdot p_{\text{ns}} \cdot 10^{-6}
  $$

- **VRAM 块级对账不变式（[`memory/inventory.rs`](../../crates/engine-rhi-vulkan/src/memory/inventory.rs)）**：`GpuAllocationReport::from_snapshot` 在锁外核对两项恒等式及每块内 Chunk 严格不重叠（$\text{offset}_k \ge \text{end}_{k-1}$）：

  $$
  \sum_{c \in \text{MemoryClass}} \text{usage}(c) = \text{live}, \qquad \text{live.bytes} + \text{padding} = \text{occupied}, \qquad \text{occupied} + \text{unused} = \text{block\_capacity}
  $$

---

## 4. 运行时逻辑与执行流程

### 4.1 跨线程并发与 RHI 线程提交时序

```mermaid
sequenceDiagram
    participant RT as Render Thread + Task Workers
    participant Pools as WorkerCommandPools (W x 2)
    participant RHI as RhiThread (engine-rhi-thread)
    participant QX as Transfer Queue (T_X)
    participant QG as Graphics Queue (T_G / T_F)
    participant QC as AsyncCompute Queue (T_C)

    RT->>Pools: reset_frame_slot(slot) 并行 acquire_secondary + SecondaryRecorder
    RT->>RHI: submit_async(RhiFramePacket) prepare_submission + validation.reserve
    RHI->>RHI: wait_timeline(T_G, slot_tl) & wait_timeline(T_C, slot_comp_tl)
    RHI->>RHI: deletion_queue.collect & bindless.reclaim_completed
    RHI->>QX: vkQueueSubmit2 (Buffers + Fresh UNDEFINED Images) Signal T_X
    RHI->>RHI: acquire_swapchain_image (AtomicU64 合并 + 100ms 有界获取)
    RHI->>QG: Batch 0 (Wait T_G_prev, T_X) TransitionUploads + Passes Signal T_F
    RHI->>QC: AsyncCompute Batch (Wait T_F) Compute Passes Signal T_C
    RHI->>QG: Final Graphics Batch (Wait T_C, img_avail_sem) Blit Signal T_G & render_done_sem
    RHI->>QG: vkQueuePresentKHR (Wait render_done_sem)
```

### 4.2 防拖放死锁交换链状态机

```mermaid
stateDiagram-v2
    [*] --> Ready: Swapchain 创建成功 (extent > 0)
    Ready --> Recreating: AtomicU64 尺寸变化 / need_recreate / OutOfDate
    Recreating --> Minimized: surface_caps.current_extent == 0x0
    Recreating --> Recreating: 拖拽中瞬态失败 (销毁 old 后重试 null)
    Recreating --> Ready: 创建新 Swapchain 并更新 vk_images
    Minimized --> Recreating: 下一帧检测窗口恢复
    Ready --> Presenting: acquire_next_image(100ms) 返回 Image(idx, subopt)
    Ready --> SkipPresent: acquire_next_image(100ms) 返回 Timeout (防死锁跳过)
    SkipPresent --> Ready: 继续下一帧渲染
    Presenting --> Ready: Present Ok (若 suboptimal 则置 need_recreate)
    Presenting --> Recreating: Present Err (锁外延后重建)
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上下游契约

- **上游输入**：
  - [`engine-rhi`](../../crates/engine-rhi/)：提供全部后端无关句柄、管线描述符、屏障描述符、`RenderEncoder`/`ImmediateEncoder`、`RayTracingBackend` 与 `ExtensionRequest` 契约；
  - [`engine-core`](../../crates/engine-core/)（帧级 Trace Span）与 [`engine-telemetry`](../../crates/engine-telemetry/)（显存与 GPU 计时数据结构）；
  - 系统 Vulkan 1.3 驱动 Loader（通过 `ash` 动态加载）与窗口原生句柄（`raw-window-handle`）。
- **下游输出**：
  - [`engine-render-core`](../../crates/engine-render-core/)：直接消费 `VulkanDevice`、`BindlessHeap`、`GpuBuffer`/`GpuImage`/`TransientImage`、`PipelinePool`、`WorkerCommandPools`、`RhiThread`、`KhrBlas`/`SharedClusterTemplate`/`RayTopLevel` 构建 GPU 场景与 RDG 后端；
  - [`engine-runtime`](../../crates/engine-runtime/)：创建 `VulkanDevice`、`VulkanSwapchain`、`RhiThread` 并驱动主循环；
  - [`render-ngx`](../../crates/render-ngx/)：通过唯一受控原生逃生舱 [`vulkan_interop.rs`](../../crates/engine-rhi-vulkan/src/vulkan_interop.rs) 接入 NVIDIA DLSS/NGX SDK；
  - [`render-shadow`](../../crates/render-shadow/)：直接消费后端管线/资源辅助接口（注：其余核心特性渲染包 `render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 在生产依赖上严禁直连 `engine-rhi-vulkan`）。

### 5.2 CI 依赖边界守卫

在 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) 中严格校验：
1. `engine-rhi` 保持零 `ash` / 零 `engine-rhi-vulkan`；
2. `render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 生产依赖禁止出现 `engine-rhi-vulkan` 或 `ash`，统一经由 `engine-render-core` 提供的 `clusters_active`、`read_exposure`、`PipelineRegistry`、`FeatureStorage` 与 RDG 命令契约完成录制；
3. 所有 `render-*` 包之间零互依赖，且所有 `engine-*` 包严禁反向依赖 `scene-*`。

---

## 6. 验证命令与测试覆盖

### 6.1 单元与 GPU 集成测试命令

```powershell
# 运行 engine-rhi-vulkan 全部纯 CPU + GPU 真机测试
cargo test -p engine-rhi-vulkan

# 定向运行 Sync2 全局屏障折叠测试
cargo test -p engine-rhi-vulkan sync2_folds_buffers_and_same_layout_images_into_single_memory_barrier

# 定向运行标准 KHR BLAS 构建/Refit/TLAS GPU 测试
cargo test -p engine-rhi-vulkan standard_khr_blas_build_refit_and_tlas_on_gpu

# 定向运行 NV CLAS 模板->TLAS->RayQuery 与多姿态共享模板 GPU 测试
cargo test -p engine-rhi-vulkan triangle_template_to_tlas
cargo test -p engine-rhi-vulkan shared_template_instantiates_multiple_poses_into_tlas

# 定向运行单调代次资源生命周期审计测试（6 项覆盖 UAF/回收复用/BDA/BC 拷贝/别名堆）
cargo test -p engine-rhi-vulkan validation::tests

# 定向运行 VRAM 账本与延迟销毁、RHI 异步帧流水线测试
cargo test -p engine-rhi-vulkan memory::tests
cargo test -p engine-rhi-vulkan rhi_thread::tests

# 验证工作区依赖边界
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 真机性能与可靠性实测数据（NVIDIA RTX 5070）

| 评测维度 / 场景 | 实测指标 | 生命周期审计（`ResourceValidation`） | Sync2 屏障折叠效果 |
| :--- | :---: | :---: | :---: |
| `scene-afterlight`（Afterlight） | **92.2 FPS** | `faults: 0`（零泄漏、零 UAF） | `386 -> 195`（降幅 **49.5%**） |
| `scene-kovir`（Kovir） | **126.5 FPS** | `faults: 0`（零泄漏、零 UAF） | `345 -> 181`（降幅 **47.5%**） |
