# 09. Unreal Engine 5.7+ RDG（Render Dependency Graph）编译器、瞬态显存别名与多队列调度深度对比

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 为什么现代 Vulkan 1.3 / D3D12 引擎必须构建声明式 RDG？

在底层显式图形 API（Vulkan 1.3 / D3D12）下，一帧高端渲染管线包含超过 100 个 Pass、数十张 RenderTarget 与上百个 GPU 缓冲区。若依赖手工编写内存屏障、手管显存分配与多队列信号量：
1. **同步极易遗漏或过度保守**：遗漏缓存可见性会触发竞态闪烁或驱动崩溃，过度保守（全 `ALL_COMMANDS`）则会把 GPU 流水线打成串行气泡；
2. **显存爆炸**：几十张 1080p/4K `RGBA16F` 中间目标同时常驻将轻松吃掉 `120–300 MiB` 瞬态显存；
3. **多队列重叠与死 Pass 剔除几乎不可能手工维护**：当后处理或阴影开关动态变化时，手工屏障与 Async Compute Fork/Join 会瞬间失配。

**UE 5.7+ RDG**（`Engine/Source/Runtime/RenderCore/Private/RenderGraphBuilder.cpp` + `RHICoreTransientResourceAllocator.cpp`）与 **`new_rust_engine` 升级版 UE 5.7 级 RDG**（[rdg.rs](../../crates/engine-render-core/src/rdg.rs) + [gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs)）的核心任务都是把**“Pass 声明”**编译为**“最优最小同步 + 显存别名复用 + 多队列并行批次”**的 GPU 执行计划。

```mermaid
flowchart TB
    subgraph Phase1["一、声明与构图 (Graph Setup)"]
        D1["注册资源: 纹理 (含 Mip/Slice) + 缓冲 + 别名堆区域"]
        D2["声明 Pass: 读写状态 + 目标队列 (Graphics / AsyncCompute)"]
        D3["标记外部输出: ExternalOutputs + FinalUsage"]
    end

    subgraph Phase2["二、分析与编译 (RDG Compile)"]
        C1["1. 双路死 Pass 剔除\n(Image + Buffer 反向可达性 / 增量 CullStack DFS)"]
        C2["2. 多队列 Async Compute 调度\n(真依赖 DAG -> 计算 Fork/Join 窗口 -> 合并 AsyncWave)"]
        C3["3. 瞬态显存别名分析\n(跨 Fork/Join 扩展生命期 -> 区间不重叠校验 / 动态堆分配)"]
        C4["4. 屏障与子资源状态合成\n(Per-Mip 状态追踪 + Read->Read 消除 + UAV Overlap + Aliasing Barrier)"]
        C5["5. 执行优化\n(GPU-Only Split Events 合并 + 兼容 Dynamic Rendering RenderPass 合并)"]
        C1 --> C2 --> C3 --> C4 --> C5
    end

    subgraph Phase3["三、多队列执行与提交 (RHI Submit)"]
        E1["Batch 0 (Graphics): VisGeo + Material -> Epilogue 转换 -> Signal fork_timeline"]
        E2["Batch 1 (AsyncCompute): Wait fork -> 9 Lighting/Sky/GTAO Pass -> Signal compute_timeline"]
        E3["Batch 2 (Graphics, 与 Batch 1 并发!): Shadow Near/Far + 5x VSM -> ShadowMask"]
        E4["Batch 3 (Graphics): Wait compute -> Lighting Join -> Denoise -> Effects -> Post -> External Epilogue"]
        E1 --> E2
        E1 --> E3
        E2 --> E4
        E3 --> E4
    end

    Phase1 --> Phase2 --> Phase3
```

---

## 2. UE 5.7+ RDG 六大核心编译算法深度解析

### 2.1 延迟资源物化、线性 Arena 与着色器参数反射
- **零 `malloc` 线性 Arena**：`FRDGBuilder` 持有三块基于 `FMemStackBase` 的撞针分配器（`Root / Task / Transition`），整帧全部 Pass 节点、子资源状态表、屏障描述符全部按页顺序 bump 分配，帧末一次性释放。
- **逻辑与物理彻底解耦**：`CreateTexture` / `CreateBuffer` 仅记录轻量化描述（`FRDGTextureDesc`），不分配任何 RHI 句柄；真正的物理显存在 `Compile()` 阶段完成死 Pass 剔除与生命期压缩后，才统一由 `FRHITransientResourceAllocator` 分配。
- **编译期反射自动采集依赖**：`FRDGParameterStruct` 自动遍历着色器参数结构体的反射元数据（含嵌套 `UniformBuffer`、渲染目标槽、Depth/Stencil 双平面与 VRS 贴图），自动映射为精确的 `ERHIAccess` 位掩码——**着色器只要绑了资源就绝不可能漏写屏障**！

### 2.2 增量死 Pass 剔除（Per-Subresource Producer + `CullPassStack`）
- 每个纹理的每个 `(Mip, ArraySlice, PlaneSlice)` 子资源分别维护双管线最近生产者表 `LastProducers[Pipeline]`（记录正常写者、跳过 UAV 屏障写者、跨管线读者）；
- 全部 Pass 初始标记 `bCulled = true`；每当一个 Pass 写入外部/提取资源（`IsCullRoot()`）、非 RDG UAV 或带有 `ERDGPassFlags::NeverCull` 时，立即压入 `CullPassStack` 并做增量反向 DFS 解剔除其所有生产者；
- 最终未被解剔除的 Pass 会扣减所引用资源的 `ReferenceCount`；引用计数归零的瞬态资源在物理分配阶段直接跳过，**零显存、零 CPU 录制开销**。

### 2.3 前瞻状态合并（`IsMergeAllowed`）与跨管线分裂屏障模型
UE 5.7+ 屏障合成采用经典的 **“两趟前瞻 + 分裂屏障批（Begin/End）”** 策略：
1. **第一趟前瞻合并（`CompilePassBarriers`）**：顺序扫描存活 Pass，若连续访问满足 `IsMergeAllowed`（例如连续只读且同属 `GRHIMergeableAccessMask`，或跨 Graphics+AsyncCompute 同属 `GRHIMultiPipelineMergeableAccessMask`，或同句柄 `SkipBarrier` UAV），直接将 `Access` 位求并集并把两者的 `MergeState` 指向同一状态对象——于是多个不同阶段的只读访问（如 `SRVGraphics | SRVCompute`）会在**第一个读者之前一次性完成合并转换**，后续读者零屏障！
2. **第二趟分裂屏障收集（`FRDGBarrierBatchBegin` / `End`）**：
   - 同管线远距过渡（`BeginPass < EndPass`）：把 `BeginTransitions` 挂在生产者 Epilogue，`EndTransitions` 挂在最早消费者 Prologue；
   - 1-对-多跨管线过渡：生产者 Epilogue 发起 Begin，对同管线分支立刻 End（防止跨管线屏障环死锁），对异管线分支在目标管线首个消费者 Prologue End；
   - 多-对-多汇聚：按 `(Producers, PipelinesAfter)` 哈希去重共享 Begin 批次，并在 `CreatePassBarriers` 中用 `ParallelFor` 并行创建 `FRHITransition`。
   - **Vulkan 后端落地细节**：UE 5.7+ VulkanRHI 默认开启 `r.Vulkan.UseMemoryBarrierOpt = 1`（把同布局图像屏障与所有缓冲屏障塌缩为单个 `VkMemoryBarrier2`），但默认关闭 `r.Vulkan.AllowSplitBarriers = 0`（在消费端以非分裂 `vkCmdPipelineBarrier2` 落地）。

### 2.4 动态瞬态显存别名分配器（两套物理引擎）
UE 5.7+ 为瞬态资源提供两套可切换的动态底层分配器，支持**纹理与缓冲区混排别名**：
1. **放置式堆分配器（`FRHITransientResourceHeapAllocator`）**：
   - 维护 128 MB（64 KB 对齐）物理堆池与首次适配（First-Fit）空闲区间链表；
   - **多管线异步围栏区间（`FRHITransientAllocationFences`）**：每个资源分配/释放携带 `(Graphics, AsyncCompute, GraphicsForkJoin: TInterval)` 围栏。分配器通过 `Contains(Discard, Acquire)` 严禁任何资源的 `GraphicsForkJoin` 区间与另一资源的 `Graphics` 时刻重叠；支持精确计算 `AliasingOverlaps` 列表并仅在需要处插入 `AddAliasingTransition` 与 `ERHIAccess::Discard`；
   - 每个堆内置 64 槽位 `CityHash64(Desc, Offset)` 缓存，帧间若落在同一偏移则直接复用 `VkImage/VkBuffer` 对象零重建开销。
2. **虚拟页池分配器（`FRHITransientResourcePageAllocator`）**：
   - 将物理显存切为 64 KB 非连续页跨度（`FPageSpan`），彻底消除大纹理连续对齐碎片，并对跨度数组求哈希跳过未变化的 GPU 虚拟页表重映射。

### 2.5 单调双趟 Async Compute Fork/Join 调度
UE 5.7+ **不对 Pass 做重排序**（要求调用方将 AsyncCompute Pass 声明在可重叠的 Graphics Pass 之前），编译器用两趟 $O(N)$ 单调扫描插入跨队列信号量：
- **正向扫（Fork）**：维护单调不减的 `CurrentGraphicsForkPassHandle = max(CrossPipelineProducer, CurrentFork)`，每次推进即标记 `bGraphicsFork` 与 `bAsyncComputeBegin`，附带硬件队列 Fence；
- **反向扫（Join）**：维护单调不增的 `CurrentGraphicsJoinPassHandle = min(CrossPipelineConsumer, CurrentJoin)`，每次变化即标记 `bAsyncComputeEnd` 与 `bGraphicsJoin`；
- **为何必须单调？** GPU 硬件队列是严格 FIFO 的，若后声明的 Async Pass 等待早于前一个 Async Pass 的 Fork 点，或早于前一个 Join 点归队，会造成死锁或无意义串行化。

### 2.6 四级 CPU 并行编译/执行与 RenderPass 合并
- **四级并行**：`AsyncSetupQueue`（后台建图依赖）→ `ParallelCompile`（10+ 编译子任务并行）→ `ParallelExecute`（按每组 ≤32 工作量切分 `FParallelPassSet` 并行录制独立 RHI 命令列表，支持 `Async` Pass 延迟至帧外由 `FAsyncDeleter` 保活）→ `FRDGDispatchPass`（单 Pass 内多子命令列表并行光栅化）；
- **RenderPass 合并（`MergeRenderPasses`）**：在 Tile GPU 上（且与 AsyncCompute 互斥），合并连续无 UAV 写入、附件一致且后继 `LoadAction != Clear` 的光栅 Pass，把区间内所有前置屏障提升到首 Pass 之前、后置屏障推迟到末 Pass 之后。

---

## 3. `new_rust_engine` UE 5.7 级 RDG 现状与逐维度细节对比

`new_rust_engine` 的新版 RDG（[rdg.rs](../../crates/engine-render-core/src/rdg.rs) + [gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs) + [rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs)）已补齐 6 大工业级能力，并在 RTX 5070 1080p 三场景通过 **Khronos Core + Synchronization Validation 0 错误 / 0 冒险**实测：

| 对比维度 | UE 5.7+ RDG | `new_rust_engine` RDG (`ef451bf`) | 对比评价与细微差异 |
| :--- | :--- | :--- | :--- |
| **资源注册与绑定模型** | 逻辑描述符延迟创建 + 着色器参数反射自动枚举访问 + 线性 Arena 零堆分配 | 预分配物理 `GpuImage` / `GpuBuffer` + 全局 Bindless/BDA 推送常量；帧内 `register_aliased_image` / `track_buffer` 手动声明读写列表（零手写 `BufferBarrier` Pass） | Bindless+BDA 零绑定开销、实现极简；但缺乏着色器反射自动校验（依赖声明纪律），且帧内构图仍有 `Vec` 堆分配 |
| **死 Pass 剔除与外部输出** | Per-Subresource 生产者表 + 增量 DFS + 引用计数归零跳过物理分配 + `QueueExtraction(AccessFinal)` | Image + Buffer 双路反向可达性扫描（全管线 **0 个 `pinned = true`**）+ `mark_external_output_with_usage` / `mark_external_buffer_output` | 已消除全部哑转换 Pass；但剔除按整图粒度且 Secondary CmdBuf 在 `compile()` 前已急切录制，剔除仅省 GPU 不省 CPU |
| **子资源状态与 Read→Read 消除** | 3D `(Mip, Slice, Plane)` + 两趟前瞻状态合并（单次过渡到合并读态）+ `SkipBarrier` UAV 重叠 | 逐 Mip `SubresourceTrack` + 统一态合并 `REMAINING_MIP_LEVELS`；按 Vulkan 1.3 内存模型 `(visible_stages, visible_accesses)` 精确做 Read→Read 消除（单帧省 **163 次** 屏障）+ `ComputeAtomicOverlap` | 精确通过 Khronos Sync Validation；但单趟贪心模式在 `Compute Read → Indirect/Fragment Read` 跨阶段读时会发 2 条而非前瞻合并为 1 条；暂无 ArraySlice / Depth+Stencil 双平面追踪 |
| **Split Barriers（分裂屏障）** | 通用 `BarrierBatchBegin/End`（但 VulkanRHI 默认关闭 `AllowSplitBarriers=0`） | 真正落地 Vulkan 1.3 **`VK_EVENT_CREATE_DEVICE_ONLY_BIT` GPU-Only Split Events**，按 `(prod_pos, local_pos)` 合并 RenderTarget 远距过渡（单帧 **6 个** 合并事件），SSBO 直接合批进 `vkCmdPipelineBarrier2` | 在桌面 RTX 5070 上实测优于无差别分裂（Kovir 60.9 FPS / Skybridge 127.7 FPS / Citadel 121.7 FPS）；**审计发现边界缺陷**：单 Batch 退化路径会丢弃 `used_split_events` 导致未 Reset（多 Batch AsyncCompute 路径不受影响） |
| **瞬态显存别名** | 动态 128 MB 堆 / 64 KB 虚拟页池，纹理+缓冲混排自动打包 + `FRHITransientAllocationFences` 跨管线重用 | 静态 4 物理堆（`TransientMemoryHeap` + `VK_IMAGE_CREATE_ALIAS_BIT`）打包 12 张 RenderTarget（1080p 实省 **60.62 MiB / ~47%**），RDG 扩展 AsyncCompute `[fork, join]` 区间校验零重叠并自动发 `VkMemoryBarrier2` 交接 | 已实现显著显存收益与自动交接；但静态 4 堆无法随开关动态重构，Buffer 未参与别名，且重叠校验目前仅在 `debug_assert!` 生效 |
| **多队列 Async Compute** | 声明序双趟单调 Fork/Join（不重排 Pass）；每跨管线屏障池化二值 `FVulkanSemaphore` | **真依赖 DAG 自动提升（Pass Hoisting）** + `AsyncWave` 区间合并 + 独立 `fork_timeline` / `compute_timeline` Timeline Semaphore；[render-lighting](../../crates/render-lighting/src/lib.rs) 9 个 Pass 自动前移与 `render-shadow` 100% 硬件重叠（4 Batches） | **亮点**：自动前移彻底解耦模块注册顺序与异步重叠调度！**审计发现边界缺陷**：① Post-Join Wait 阶段硬编码 `COMPUTE_SHADER`（若光栅/传输消费异步产物需扩展）；② 多 Wave 场景下空 Batch 合并与 `collapsed` 序号重算需加固；③ Epilogue 转换硬编码 `SHADER_READ_ONLY_OPTIMAL` 与 Mip 0 |
| **CPU 并行与 RenderPass 合并** | 4 级并行（Setup/Compile/ParallelExecute/DispatchPass）；Tile GPU 合并 RenderPass 并前后提升屏障 | 帧级流水线 `GT(N+1) ‖ RT(N) ‖ RHI(N) ‖ GPU(N-1)` + 光栅 Pass 内 Worker 并行 Secondary CmdBuf；支持全平台与 AsyncCompute 共存的 `can_merge_dynamic_rendering` | 桌面 GPU 可随时合并动态渲染；**审计发现小缺陷**：合并时应继承后继 Pass 的 `store_op` 并允许 `DONT_CARE`，且尚无跨 Pass 屏障提升与主命令缓冲多线程录制 |

---

## 4. `new_rust_engine` RDG 精准加固与 P2 演进路线

### 立即加固项（审计发现的 4 处边界稳健性修复）
1. **单 Batch Split Event Reset 保护**：取消单 Batch 弹出 `compiled_batches[0]` 丢弃 `used_split_events` 的退化分支，确保即便关闭 AsyncCompute，每帧末也严格执行 `vkCmdResetEvent2`。
2. **多 Mip Epilogue/ExternalFinal 逐 Mip 转换与动态目标布局**：在 `epilogue_read_images` 中记录实际消费者 `RdgUsage`（支持 `DepthAttachmentReadOnly` 等非 `SHADER_READ_ONLY_OPTIMAL` 布局），并按 Mip 分组生成精确 `oldLayout`。
3. **Post-Join 信号量等待阶段聚合 + 多 AsyncWave 稳健性**：将 Post-Join 等待阶段从硬编码 `COMPUTE_SHADER` 改为该 Batch 所有消费异步产物的阶段并集；修复多 Wave 合并与 `collapsed` 后剩余 Wave 序号重算。
4. **`can_merge_dynamic_rendering` 保留后继 `store_op`**：合并相邻 `GraphicsSecondary` 时同步更新 `prev_ren` 的 `store_op = next_ren.store_op`，防止 `DONT_CARE → STORE` 丢失写回。

### P2 架构级演进方向
1. **动态 First-Fit 瞬态资源分配器（纹理 + 缓冲统一别名）**：将静态 4 堆升级为按帧编译结果自动分配偏移的 `TransientResourceAllocator`（带 `(Desc, Offset)` 对象缓存与 `RdgAliasRegion` Release 级安全回退），把 `vis64_buf` / `shading_mask_buf` / 临时剔除缓冲一并纳入别名池。
2. **两趟前瞻状态合并 + `VkMemoryBarrier2` 缓冲区屏障塌缩**：在屏障合成前增加前瞻 Read-Merge 趟合并跨阶段只读访问，并在 RHI 层将连续同阶段 `VkBufferMemoryBarrier2` 塌缩为单条全局 `VkMemoryBarrier2`（对标 UE `r.Vulkan.UseMemoryBarrierOpt=1`），进一步削减驱动命令构建开销。
3. **延迟 Lambda Pass 录制 + 帧线性 Bump Arena**：将 `GraphicsSecondary` 录制改为 `compile()` 死 Pass 剔除后的延迟执行回调（支持多线程按 Batch 并行录制 Primary/Secondary CmdBuf），同时用 `bumpalo` 帧 Arena 消除 `RdgBuilder` 堆分配。
