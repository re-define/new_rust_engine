# `RenderCore` & `FRDGBuilder` — 声明式渲染依赖图、自动异步计算调度、瞬态显存别名与并行录制

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块总表](../modules.md) · [模块边界](../module-boundaries.md) · [NRE 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [RHI/RHICore 抽象](./rhi-core.md) · [VulkanRHI 后端](./vulkan-rhi.md) · [GPUScene 与 SceneCulling](./gpuscene-sceneculling.md) · [NRE 对标：`engine-render-core`](../../modules/engine-render-core.md)

---

## 1. 模块定位与核心职责

`RenderCore` 处于 Unreal Engine 渲染架构的承上启下枢纽层（位于 [`RHI`](./rhi-core.md) 之上、`Renderer` 之下），一方面托管全局着色器反射与参数绑定基础设施（`FGlobalShader`、`FShaderParameterStruct`、`FRenderResource`、渲染线程命令管道 `ENQUEUE_RENDER_COMMAND`），另一方面承载现代 UE 全帧渲染的统一声明式调度编译器——**Render Dependency Graph（`FRDGBuilder`）**。

在一帧包含数百个 Nanite、Substrate、Virtual Texturing、Virtual Shadow Maps、Lumen/LumenPT、MegaLights 与 TSR 后处理 Pass 的复杂渲染管线中，人工手写资源屏障、异步计算同步与显存复用既极易出错又无法跨平台最优。`FRDGBuilder` 将“图构建（Setup）— 依赖编译（Compile）— 瞬态分配与并行执行（Execute）”分离，核心职责包括：

1. **声明式 Pass 与资源参数图注册**：通过 `BEGIN_SHADER_PARAMETER_STRUCT` 生成编译期反射元数据 `FShaderParametersMetadata`，调用 `AddPass` 时由图自动枚举 `FRDGParameterStruct` 中的全部纹理/缓冲/RenderTarget 绑定，推导子资源粒度 `ERHIAccess` 状态转换。
2. **反向 DFS 死 Pass 裁剪（Dead-Pass Culling）**：以 `bCullRoot` 外部提取资源与 `ERDGPassFlags::NeverCull` 节点为根执行反向可达性分析，彻底剔除未触达 Pass 及其孤立中间资源的执行与显存分配。
3. **相邻光栅 RenderPass 自动合并**：合并共享兼容 `FRenderTargetBindingSlots` 且仅写渲染目标（`bRenderPassOnlyWrites`）的相邻光栅 Pass，提升前置屏障、沉降后置屏障，消除桌面与移动端 Tile-Based GPU 的 Load/Store 带宽浪费。
4. **自动 AsyncCompute Fork/Join 围栏与状态折叠**：通过前向/反向两趟最晚生产者与最早消费者扫描，在 `Graphics` 与 `AsyncCompute` 双管线之间插入最紧致的跨队列 Fence，最大化重叠窗口，并折叠冗余 Read→Read 与允许重叠的 UAV 屏障。
5. **1D 堆区间与 Page-Span 瞬态显存别名（Transient Memory Aliasing）**：联合 `RHICore` 的 `FRHITransientResourceHeapAllocator` / `FRHITransientPageSpanAllocator`，依据每项资源在双管线上的精确生命区间做首次适配（First-Fit）显存重叠复用，并自动注入底层 Aliasing Barrier 与 Placed Resource 哈希缓存。
6. **并行 Setup / Compile / Parallel Execute 全链路多线程化**：支持 `ERDGBuilderFlags::Parallel`（含 `FRDGAsyncTask` 非阻塞异步执行模式）将百余 Pass 按批次切片交由 Worker 线程并发录制 `FRHICommandList`，无阻塞移交 [`RHI`](./rhi-core.md) 并行翻译流水线。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` `RenderCore` 与 `RHICore`）

```text
Engine/Source/Runtime/
├── RenderCore/
│   ├── RenderCore.Build.cs
│   ├── Public/
│   │   ├── RenderGraphBuilder.h / .inl       # FRDGBuilder 主调度接口与模板 AddPass
│   │   ├── RenderGraphDefinitions.h          # ERDGBuilderFlags、ERDGPassFlags、ERDGTexture/BufferFlags、FRDGAsyncTask
│   │   ├── RenderGraphPass.h                 # FRDGPass、FRDGTransitionInfo、FRDGBarrierBatchBegin/End
│   │   ├── RenderGraphResources.h / .inl     # FRDGTexture、FRDGBuffer、FRDGSubresourceState、SRV/UAV 视图
│   │   ├── RenderGraphParameter.h / .inl     # FRDGParameterStruct、FRenderTargetBindingSlots 参数反射遍历
│   │   ├── RenderGraphAllocator.h            # 帧级线性内存池（Allocators.Root / Transition / Task）
│   │   ├── RenderGraphBlackboard.h           # FRDGBlackboard 跨子系统类型安全帧级共享黑板
│   │   ├── RenderGraphUtils.h                # AddClearUAVPass / FComputeShaderUtils / FPixelShaderUtils
│   │   ├── GlobalShader.h                    # FGlobalShader、FGlobalShaderType、FGlobalShaderMapSection
│   │   ├── ShaderParameterStruct.h / Macros.h # BEGIN_SHADER_PARAMETER_STRUCT、SetShaderParameters
│   │   ├── ShaderPermutation.h / Utils.h     # SHADER_PERMUTATION_* / SHADER_SPECIALIZATION_*
│   │   ├── RenderResource.h / RenderTargetPool.h
│   │   └── RenderingThread.h / RenderCommandFence.h
│   └── Private/
│       ├── RenderGraphBuilder.cpp            # Compile()、SetupPassDependencies、MergeRenderPasses、AsyncComputeFences、SetupParallelExecute
│       ├── RenderGraphPrivate.cpp / .h       # 全部 r.RDG.* CVar 与调试 Clobber/Filter 实现
│       ├── RenderGraphPass.cpp / Resources.cpp / ResourcePool.cpp
│       ├── RenderGraphValidation.cpp / Trace.cpp
│       ├── GlobalShader.cpp / ShaderParameterStruct.cpp
│       └── RenderingThread.cpp / RenderCommandPipe.cpp
└── RHICore/ (RDG 瞬态内存别名物理引擎)
    ├── Public/RHICoreTransientResourceAllocator.h  # TRHITransientResourceCache、FRHITransientHeapAllocator、FRHITransientPageSpanAllocator
    └── Private/RHICoreTransientResourceAllocator.cpp # 1D 堆 First-Fit 分配、AliasingOverlap 收集与 Page-Span 映射
```

### 2.2 核心文件与关键类职责表

| 源码路径 | 核心类 / 函数 | 职责说明 |
| :--- | :--- | :--- |
| `[UE5.10] .../RenderCore/Private/RenderGraphBuilder.cpp` | `FRDGBuilder::Compile`, `Execute`, `SetupPassDependencies`, `SetupParallelExecute` | RDG 编译器主干：异步依赖收集、反向 DFS 裁剪、RenderPass 合并、AsyncCompute Fork/Join、屏障折叠、瞬态分配及并行任务切片 |
| `[UE5.10] .../RenderCore/Public/RenderGraphPass.h` | `FRDGPass`, `FRDGBarrierBatchBegin`, `FRDGTransitionInfo` | 记录 Pass 管线、参数、Producer/Consumer 边、合并标志与批量待建过渡列表 |
| `[UE5.10] .../RenderCore/Public/RenderGraphResources.h` | `FRDGTexture`, `FRDGBuffer`, `FRDGSubresourceState` | 托管图内资源句柄、引用计数、外部/瞬态属性及每子资源的管线状态与生命窗口 |
| `[UE5.10] .../RHI/Public/RHITransientResourceAllocator.h` | `FRHITransientAllocationFences`, `FRHITransientResource` | 编码 Graphics / AsyncCompute 双管线获取/释放栅栏与冲突检测谓词 |
| `[UE5.10] .../RHICore/Private/RHICoreTransientResourceAllocator.cpp` | `FRHITransientHeapAllocator`, `TRHITransientResourceCache` | 1D 堆空闲区间链表的 First-Fit 分配/释放/合并，按 `CityHash64WithSeed(CreateInfo, HeapOffset)` 缓存已放置 RHI 对象 |
| `[UE5.10] .../RenderCore/Public/GlobalShader.h` | `FGlobalShader`, `FGlobalShaderMapSection` | 无材质/顶点工厂耦合的全局计算/像素/光追着色器基类，支持按排列域与特化常量索引 `TShaderRef<T>` |
| `[UE5.10] .../RenderCore/Public/ShaderParameterStruct.h` | `FShaderParameterBindings`, `SetShaderParameters` | 编译期反射结构体成员偏移至着色器绑定点，运行时跳过特化常量死资源排除项并批量写入 `FRHIBatchedShaderParameters` |

### 2.3 核心数据结构与精确位/内存布局

| 结构 / 字段 | 位宽 / 大小 | 精确位布局与语义（源码核实） |
| :--- | :---: | :--- |
| **`FRDGTransitionInfo`** (`RenderGraphPass.h:59-85`) | 16 B（8B 位域 + 8B 联合体） | 首 64-bit 位域：`[20:0]` `AccessBefore` (21b) \| `[41:21]` `AccessAfter` (21b) \| `[57:42]` `ResourceHandle` (16b，最多 65535 资源) \| `[60:58]` `ResourceType` (3b) \| `[63:61]` `ResourceTransitionFlags` (3b)；次 64-bit 联合体：`Texture{uint16 ArraySlice; uint8 MipIndex; uint8 PlaneSlice}` 或 `Buffer{uint64 CommitSize}` |
| **`ERDGPassFlags`** (`RenderGraphDefinitions.h:130-161`) | `uint16`（有效 8 bit） | `[0]` Raster、`[1]` Compute、`[2]` AsyncCompute、`[3]` Copy、`[4]` NeverCull、`[5]` SkipRenderPass、`[6]` NeverMerge、`[7]` NeverParallel；`Readback = Copy \| NeverCull` |
| **`ERDGBuilderFlags`** (`RenderGraphDefinitions.h:112-126`) | `uint32`（有效 3 bit） | `[0]` `ParallelSetup`、`[1]` `ParallelCompile`、`[2]` `ParallelExecute`；`Parallel = 0b111` |
| **`FRHITransientAllocationFences`** (`RHITransientResourceAllocator.h:23-120`) | 20 B（含对齐 24 B） | `uint32 Graphics`（无效哨兵 `MAX_uint32`）+ `uint32 AsyncCompute` + `TInterval<uint32> GraphicsForkJoin` (`Min`, `Max`) + `ERHIPipeline Pipelines` |
| **`FRHITransientHeapAllocation`** (`RHITransientResourceAllocator.h:161-176`) | 32 B | `FRHITransientHeap* Heap` + `uint64 Size` + `uint64 Offset` + `uint32 AlignmentPad`（释放时按 `Offset - AlignmentPad` 与 `Size + AlignmentPad` 无损还原对齐前空闲区间） |
| **`FRHITransientPageSpan`** (`RHITransientResourceAllocator.h:122-129`) | 4 B | `uint16 Offset`（页池起始页号）+ `uint16 Count`（连续物理页数），用于非连续虚拟页映射消除外部碎片 |
| **`FParallelPassSet`** (`RenderGraphBuilder.cpp:15-22`) | 继承 `FQueuedCommandList` | `TArray<FRDGPass*, FRDGArrayAllocator> Passes` + `bool bDispatchAfterExecute` + `bool bTaskModeAsync` |

---

## 3. 核心算法原理与数学公式

### 3.1 依赖构图与反向 DFS 死 Pass 裁剪

Pass 按拓扑顺序被追加至数组 $[P_{\text{prologue}}, P_1, \dots, P_N, P_{\text{epilogue}}]$，默认初始标记 `bCulled = 1`。在 `SetupPassDependencies` / `AddCullingDependency`（`RenderGraphBuilder.cpp:1208-1371`）中，对每个子资源按双管线维护最近写入状态 `LastProducers[Pipe]`（含 `Pass`、`Access`、`NoUAVBarrierHandle`、`PassIfSkipUAVBarrier` 与 `PassIfReadAccess`）：

1. **有向依赖边集 $E$ 构造**：
   - **RAW / WAW 边**：若任意管线存在有效 `LastProducer`，连接边 `LastProducerPass -> CurrentPass`；若跨管线跳过 UAV 屏障（`SkipUAVBarrier` 且平台支持 `GRHIMultiPipelineMergeableAccessMask`），回退连边至 `PassIfSkipUAVBarrier` 确保围栏语义严格正确；
   - **跨管线 WAR 边**：当当前 Pass 执行写访问（`IsWritableAccess`）时，额外连边 `OtherPipe.PassIfReadAccess -> CurrentPass`，防止异步计算队列在图形队列读完前提前覆写同一资源。
   - **跨管线索引维护**：若 `Producer->Pipeline != Consumer->Pipeline`，则二分有序插入 `Producer->CrossPipelineConsumers`，并单调推进 `Consumer->CrossPipelineProducer = max(Consumer->CrossPipelineProducer, Producer->Handle)`。
2. **反向可达性标活（`FlushCullStack`）**：将所有满足以下任一条件的 Pass 压入栈 $S_{\text{cull}}$：
   - 标记了 `ERDGPassFlags::NeverCull`；
   - 作为任一 `bCullRoot` 外部/提取资源的 `LastProducers`。
   迭代弹出节点 $u \in S_{\text{cull}}$：若 $u.\text{bCulled} = 1$，置 $u.\text{bCulled} \leftarrow 0$ 并将 $u.\text{Producers}$ 全部压栈。最终未标活的 Pass 在 `Compile()` 中扣减各资源引用计数，时间复杂度严格线性：
   $$
   T_{\text{cull}} = O(|V| + |E|)
   $$

### 3.2 相邻光栅 RenderPass 合并与状态屏障折叠

1. **RenderPass 合并（`MergeRenderPasses`，`RenderGraphBuilder.cpp:1475-1608`）**：
   沿图形管线顺序扫描全部存活 Pass，记满足如下谓词的连续光栅 Pass 序列为区间 $[B, X_1, \dots, X_k, E]$：
   - 无 `SkipRenderPass` / `NeverMerge` 标志，且 `bRenderPassOnlyWrites == true`（不在 RenderPass 外写入 UAV 等资源）；
   - 相邻两 Pass 满足 `PrevRenderTargets->CanMergeBefore(RenderTargets)` 且 MultiGPU 掩码一致（中间穿插的 `AsyncCompute` Pass 不打断图形管线合并序列）。
   合并重写规则：
   - 首 Pass $B$ 置 `bSkipRenderPassEnd = 1`；中间 Pass $X_i$ 置 `bSkipRenderPassBegin = bSkipRenderPassEnd = 1`；末 Pass $E$ 置 `bSkipRenderPassBegin = 1`；
   - 所有中间与末 Pass 的前置资源获取/屏障提升至 $B$（`PrologueBarrierPass = B`），所有首与中间 Pass 的后置释放/屏障沉降至 $E$（`EpilogueBarrierPass = E`），彻底禁止在 RenderPass 内部触发非法子资源布局转换。
2. **子资源访问状态折叠（`MakeValidAccess` & `CompilePassBarriers`）**：
   对于同一子资源上连续兼容的只读或允许重叠 UAV 访问（由 `GRHIMergeableAccessMask` 界定，且未禁用 `r.RDG.OverlapUAVs`），将前状态 $A_{\text{old}}$ 与新状态 $A_{\text{new}}$ 合并为：
   $$
   A_{\text{merged}} = \begin{cases} (A_{\text{old}} \lor A_{\text{new}}) \land \neg R_{\text{ex}}, & \text{IsWritable}(A_{\text{old}} \lor A_{\text{new}}) \\ A_{\text{old}} \lor A_{\text{new}}, & \text{otherwise} \end{cases}
   $$
   并延展该状态的连续有效生命窗 $[FirstPass[\text{Pipe}], LastPass[\text{Pipe}]]$，在进入首个非兼容状态时才发射一条合成的 `FRDGTransitionInfo` 推入 `FRDGBarrierBatchBegin`。

### 3.3 AsyncCompute 自动 Fork / Join 紧致围栏算法

在 `RenderGraphBuilder.cpp:1610-1715` 中，UE RDG 不依赖复杂昂贵的全局关键路径整数规划，而是利用 Pass 的拓扑序与预存的跨管线最晚生产者/最早消费者句柄，以**线性 $O(|V|)$ 正反两趟扫描**给出紧致且保序的最优 Fork/Join 点：

- **前向扫描（求最晚图形 Fork 点）**：维护单调递增游标 $F_{\text{cur}}$，对每个存活的异步计算 Pass $P_a$：
  $$
  F(P_a) = \max\!\Big(P_a.\text{CrossPipelineProducer},\; F_{\text{cur}},\; P_{\text{prologue}}\Big)
  $$
  每当 $F(P_a) \neq F_{\text{cur}}$（出现新的跨队列同步推进点），更新 $F_{\text{cur}} \leftarrow F(P_a)$，标记图形侧 $F(P_a).\text{bGraphicsFork} = 1$、异步侧 $P_a.\text{bAsyncComputeBegin} = 1$，在其 `EpilogueBarriersToBeginForAsyncCompute` 上启用跨管线围栏 `SetUseCrossPipelineFence()`，并将其挂为 $P_a$ 前置屏障等待依赖。
- **反向扫描（求最早图形 Join 点）**：维护单调递减游标 $J_{\text{cur}}$，从 `EpiloguePass - 1` 逆序扫描每个存活异步计算 Pass $P_a$，在其有序列表 `CrossPipelineConsumers` 中取第一个未裁剪消费者 $C_{\min}(P_a)$：
  $$
  J(P_a) = \min\!\Big(C_{\min}(P_a),\; J_{\text{cur}},\; P_{\text{epilogue}}\Big)
  $$
  每当 $J(P_a) \neq J_{\text{cur}}$，更新 $J_{\text{cur}} \leftarrow J(P_a)$，标记异步侧 $P_a.\text{bAsyncComputeEnd} = 1$、图形侧 $J(P_a).\text{bGraphicsJoin} = 1$，将带跨管线围栏的 `EpilogueBarriersToBeginForGraphics` 挂为 $J(P_a)$ 前置屏障等待依赖。

单调性保证了双管线围栏**永不交叉死锁**（$F_1 \le F_2 \implies \text{AsyncBegin}_1 < \text{AsyncBegin}_2$，$J_1 \le J_2 \implies \text{AsyncEnd}_1 < \text{AsyncEnd}_2$）。每个异步计算 Pass 由此获得确定的图形重叠区间 $[F(P_a), J(P_a)]$；若未启用 `r.RDG.AsyncComputeTransientAliasing`，则将该 Pass 触及的瞬态资源生命周期保守延展至 $[F(P_a).\text{Prologue},\; J(P_a).\text{Epilogue}]$。

### 3.4 双管线生命区间冲突判定与 1D 堆 First-Fit 别名分配

1. **双管线安全别名判定（`FRHITransientAllocationFences::Contains`）**（`RHITransientResourceAllocator.h:57-68`）：
   设已释放旧资源的围栏信息为 $D = (g_D, a_D, [f_D, j_D])$，待分配新资源的围栏信息为 $Q = (g_Q, a_Q, [f_Q, j_Q])$（其中单管线分配仅启用 $g_Q$ 或 $(a_Q, [f_Q, j_Q])$）。定义开区间包含谓词 $\text{In}((f, j), x) \iff (f < j) \land (f < x < j)$。两段显存**存在并发冲突、禁止重叠复用**当且仅当：
   $$
   \text{Conflict}(D, Q) \iff \text{In}\big([f_D, j_D],\; g_Q\big) \;\lor\; \text{In}\big([f_Q, j_Q],\; g_D\big) \;\lor\; W_{\text{gfx\_discard}}(D, Q)
   $$
   其中 $W_{\text{gfx\_discard}}$ 仅在硬件需图形管线执行丢弃（`NeedsTransientDiscardOnGraphicsWorkaround`）且 $D.\text{Pipelines} = \text{All}, Q.\text{Pipelines} = \text{AsyncCompute}, f_Q < j_D$ 时触发。当无冲突时，`GetAcquireFence(D, Q)` 精确决定别名屏障必须等待的逻辑时间点：
   $$
   t_{\text{acq}}(D, Q) = \begin{cases} g_D, & D \text{ 仅 Graphics} \\ f_Q, & D \text{ 含双管线且 } Q \text{ 为 AsyncCompute} \\ a_D, & D, Q \text{ 均仅 AsyncCompute} \\ j_D, & D \text{ 含 AsyncCompute 且 } Q \text{ 为 Graphics} \end{cases}
   $$
2. **1D 堆区间 First-Fit 扫描与合并（`FRHITransientHeapAllocator::Allocate`，`RHICoreTransientResourceAllocator.cpp:133-260`）**：
   每个瞬态堆（默认容量 `RHI.TransientAllocator.MinimumHeapSize = 128 MB`）维护按偏移升序链接的空闲区间节点 `FRange(Offset, Size, Resource, Fences)`。分配请求 $(S, A, Q)$ 时：
   - 对齐目标起始偏移 $O_{\text{align}} = \text{Align}(\text{VA}_{\text{base}} + r.\text{Offset}, \max(A, A_{\min})) - \text{VA}_{\text{base}}$；
   - 线性扫描连续相邻（$r_k.\text{Offset} = r_{k-1}.\text{Offset} + r_{k-1}.\text{Size}$）且满足 $\neg \text{Conflict}(r_k.\text{Fences}, Q)$ 的空闲段集合 $\{r_1, \dots, r_m\}$，直至覆盖 $O_{\text{align}} + S$；
   - 收集区间内每个非空旧资源 $r_k.\text{Resource}$ 生成 `FAliasingOverlap(PrevResource, GetAcquireFence(r_k.Fences, Q))`，供 RDG 在最早不早于 $\max_k t_{\text{acq}}$ 的位置自动插入 Aliasing Barrier；
   - 裁剪尾部剩余区间 `LeftoverSize`，并以 `Hash = CityHash64WithSeed(CreateInfo, O_align)` 查询每堆 `TRHITransientResourceCache`（默认每堆缓存 `64` 张纹理 + `64` 个缓冲，GC 延迟 `16` 周期），命中即直接复用已有 Placed RHI 纹理/缓冲，免除每帧驱动对象重建。

---

## 4. 运行逻辑与执行流

### 4.1 `FRDGBuilder` 单帧编译、分配与并行执行全链路

```mermaid
flowchart TD
  SETUP["Stage 1: Graph Setup (Render Thread + AsyncSetupQueue)\nCreateTexture/Buffer + AddPass(FRDGParameterStruct)\n后台异步执行 SetupPassDependencies 构建依赖边"] --> COMP["Stage 2: FRDGBuilder::Compile()"]
  subgraph COMPILE["Compile 核心子阶段 (RenderGraphBuilder.cpp:1375-1722)"]
    C1["1. FlushCullStack 反向 DFS 死 Pass 裁剪\n(NeverCull + Extracted bCullRoot)"] --> C2["2. MergeRenderPasses 相邻光栅 Pass 合并\n(提升 Prologue / 沉降 Epilogue 屏障)"]
    C2 --> C3["3. AsyncComputeFences 正反两趟扫描\n(确定最紧致 GraphicsFork / GraphicsJoin 围栏)"]
    C3 --> C4["4. CompilePassBarriers 状态折叠\n与 AllocateTransientResources 1D 区间别名"]
  end
  COMP --> C1
  C4 --> EXEC["Stage 3: FRDGBuilder::Execute()"]
  subgraph PARALLEL["并行屏障构造 + 并行 Pass 录制 (SetupParallelExecute)"]
    P1["ParallelFor 批量构造 TransitionCreateQueue -> RHICreateTransition"]
    P2["按 PassMin=1..PassMax=32 切分 FParallelPassSet\n保护合并 RenderPass 完整边界不跨任务劈裂"]
    P3["ERDGPassTaskMode::Await (帧尾 Execute 等待)\nERDGPassTaskMode::Async (FRDGAsyncTask 跨帧异步生命周期)"]
  end
  EXEC --> P1
  P1 --> P2
  P2 --> P3
  P3 --> RHI_Q["FRHICommandListImmediate::QueueAsyncCommandListSubmit\n移交 RHI Dispatch/Translate/Submit 流水线"]
  RHI_Q --> GC["AsyncDeleter 异步回收图内存与池化资源"]
```

### 4.2 双管线 AsyncCompute Fork / Join 与瞬态别名时序

```mermaid
sequenceDiagram
  autonumber
  participant GFX as Graphics Pipe (RDG)
  participant AC as AsyncCompute Pipe (RDG)
  participant HEAP as FRHITransientHeap (128 MB 1D 别名堆)

  GFX->>HEAP: Acquire TexA (Graphics Pass 10)
  GFX->>GFX: Pass 10 渲染写入 TexA，触发 bGraphicsFork=1
  GFX-->>AC: Cross-Pipeline Fence (Fork: Signal -> Wait)
  par 双队列并发重叠执行区间 [Fork, Join]
    GFX->>GFX: Pass 11..15 图形光栅化 (不与 AC 冲突的区域可并发别名)
    GFX->>HEAP: Discard TexB (Pass 12) -> Acquire TexC (Pass 13, Check !Contains)
  and
    AC->>AC: Pass 11A (bAsyncComputeBegin=1) 采样 TexA 写入 TexD
    AC->>HEAP: Acquire TexD (Fences 记录 [Fork=10, Join=16])
    AC->>AC: Pass 14A (bAsyncComputeEnd=1) 完成异步计算
  end
  AC-->>GFX: Cross-Pipeline Fence (Join: Signal -> Wait)
  GFX->>GFX: Pass 16 (bGraphicsJoin=1) 读取 TexD 并合成 SceneColor
  GFX->>HEAP: Discard TexD (安全归还至空闲区间链表，供后续 Pass 复用)
```

### 4.3 并行录制安全切分机制（`SetupParallelExecute`）

核实自 `RenderGraphBuilder.cpp:2909-3030`：
1. **合并 RenderPass 边界保护**：若一个并行候选窗口的首 Pass 落在某合并 RenderPass 中段（`FirstPass->PrologueBarrierPass < FirstPass->Handle`），则将窗口起点前推至该合并区间结束之后；若末 Pass 落在某合并 RenderPass 中段（`LastPass->EpilogueBarrierPass > LastPass->Handle`），则将窗口终点回退至该合并区间起点之前，保证同一个 RHI RenderPass 绝不会横跨两条不同的 `FRHICommandList`。
2. **三档任务执行模式（`ERDGPassTaskMode`）**：
   - **`Inline`**：Lambda 参数签名含 `FRHICommandListImmediate&` 或 Pass 标有 `ERDGPassFlags::NeverParallel`，必须在渲染线程内联顺序执行并切分前序并行批；
   - **`Await`**：普通 `FRHICommandList&` Lambda，在 Worker 线程并行录制，由 `FRDGBuilder::Execute()` 尾声等待完成；
   - **`Async`**：首参显式标注 `FRDGAsyncTask` 且开启 `r.RDG.ParallelExecute=2`（默认），`Execute()` 返回时不阻塞渲染线程，而是通过 `AsyncDeleter.Prerequisites` 将图内存与对象析构延迟到所有异步录制任务结束之后，并通过静态任务链 `FRDGBuilder::GetAsyncExecuteTask()` 与后续帧衔接。
3. **跨模式切换门限**：当批次内已累积负载达到 `r.RDG.ParallelExecute.PassTaskModeThreshold`（默认 `2`）且新 Pass 的 Async/Await 模式不同时，主动冲刷当前批次以最大化非阻塞 Async 任务的并发度。

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（核实自 `RenderCore.Build.cs`）

| 依赖类型 | 模块列表 | 说明 |
| :--- | :--- | :--- |
| **`PublicDependencyModuleNames`** | `RHI`, `CoreUObject` | 向所有上层渲染模块（`Engine`、`Renderer`、`Niagara`、`PCG` 等）透传 RHI 与反射类型 |
| **`PrivateDependencyModuleNames`** | `Core`, `ShaderRuntime`, `Projects`, `ApplicationCore`, `TraceLog`, `StateStream`, `Json`, `BuildSettings`；Editor 追加 `DerivedDataCache`, `FileUtilities`；非 Shipping 桌面端追加 `ImageWrapper` | 支持着色器运行时加载、Insights RDG Trace、`StateStream` 渲染命令桥接及 `r.DumpGPU` 帧转储 |
| **`PublicIncludePathModuleNames`** | `RHI`；Windows/Android/Linux 追加 `OpenGLDrv` | 公开头文件暴露 |

### 5.2 上下游边界与跨线程同步契约

- **上游生产者**：
  - `Renderer`（`FDeferredShadingSceneRenderer::Render`、[`GPUScene`/`SceneCulling`](./gpuscene-sceneculling.md)、[Nanite](./nanite.md)、[Substrate](./substrate.md)、[VSM](./virtual-shadow-maps.md)、[Lumen](./lumen.md)、[LumenPT](./lumen-pt.md)、[MegaLights](./megalights.md)、[后处理/TSR](./postprocess-tsr-aces2.md)）：在 Render Thread 上调用 `FRDGBuilder` 注册全部 Pass，并通过 `FRDGBlackboard` 无耦合共享帧级句柄（如 `FSceneTextureUniformParameters`、`FVirtualShadowMapArray`），对跨帧持久化缓冲（如历史 HZB、TSR 历史、Lumen WorldCache）调用 `RegisterExternalTexture/Buffer` 与 `QueueTexture/BufferExtraction`。
  - `Engine` / `Game Thread`：通过 `ENQUEUE_RENDER_COMMAND` 与 `RenderCommandPipe` 异步投递场景与资源更新，不直接接触 `FRDGBuilder`。
- **下游消费者**：
  - [`RHI`](./rhi-core.md) 与 [`VulkanRHI`](./vulkan-rhi.md) / `D3D12RHI`：消费编译生成的批量 `FRHITransition`、瞬态 Placed 资源及并行录制的 `FRHICommandList` 数组。
- **跨线程同步边界**：
  - **Setup Tasks 同步点（`ERDGSetupTaskWaitPoint`）**：通过 `AddSetupTask` 派发的 CPU 准备任务（如 `SceneCulling` 粗剔除或缓冲尺寸计算）默认在 `Compile` 前自动同步；不改变图拓扑的任务可声明 `ERDGSetupTaskWaitPoint::Execute`，进一步延后至 `Execute` 前同步，扩大 CPU 并行窗口。
  - **异步析构安全**：当 `r.RDG.ParallelDestruction=1`（默认）且 `r.RDG.ParallelExecute=2` 时，`FRDGBuilder` 析构时仅把线性分配器内存释放与中间结构析构封装进依赖 `TasksAsync` 的后台任务，渲染线程立刻返回准备下一帧。

> **本引擎（`NewRustEngine`）对标参考**：对应本引擎核心渲染图与资源调度包 [`engine-render-core`](../../modules/engine-render-core.md)（RDG 编译、瞬态资源池、统一渲染管线基础设施）。详细差距剖析与改进项见 [差距分析与路线图](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（全部核实自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程作用 |
| :--- | :---: | :--- | :--- |
| `r.RDG.CullPasses` | `1` | `RenderGraphPrivate.cpp:233` | 启用基于 `bCullRoot` 与 `NeverCull` 的反向 DFS 死 Pass 裁剪 |
| `r.RDG.MergeRenderPasses` | `1` | `RenderGraphPrivate.cpp:242` | 合并共享兼容 RenderTarget 且无外部写入的相邻光栅 Pass |
| `r.RDG.AsyncCompute` | `1` | `RenderGraphPrivate.cpp:213` | `0` 关闭；`1` 仅对标记 `AsyncCompute` 的 Pass 启用；`2` 全部兼容计算 Pass 均走异步计算 |
| `r.RDG.AsyncComputeTransientAliasing` | `1` | `RenderGraphPrivate.cpp:269` | 允许 Graphics 与 AsyncCompute 资源借助双管线围栏共享同一瞬态显存堆 |
| `r.RDG.TransientAllocator` | `1` | `RenderGraphPrivate.cpp:251` | `0` 关闭；`1` 全量启用瞬态别名；`2` 仅对 `FastVRAM` 标志资源启用 |
| `r.RDG.TransientExtractedResources` | `1` | `RenderGraphPrivate.cpp:260` | 允许被跨帧提取的资源在单帧结束后仍参与瞬态池化管理 |
| `r.RDG.TransientAllocator.IndirectArgumentBuffers` | `0` | `RenderGraphPrivate.cpp:419` | 默认禁用间接参数缓冲瞬态别名，规避部分 IHV 驱动间接绘制竞态（UE-115982） |
| `r.RDG.ParallelSetup` / `AsyncSetupQueue` / `ParallelCompile` | `1` / `1` / `1` | `RenderGraphPrivate.cpp:299-316` | 开启异步 Setup 任务、后台依赖构图队列与并行图编译 |
| `r.RDG.ParallelExecute` | `2` | `RenderGraphPrivate.cpp:329` | `0` 串行；`1` 并行且 Execute 尾等待；`2` 并行且支持 `FRDGAsyncTask` 非阻塞异步执行 |
| `r.RDG.ParallelExecute.PassMin` / `PassMax` / `PassTaskModeThreshold` | `1` / `32` / `2` | `RenderGraphPrivate.cpp:353-366` | 并行录制任务批的最小/最大 Pass 跨度与 Await/Async 混排切分阈值 |
| `r.RDG.ParallelDestruction` | `1` | `RenderGraphPrivate.cpp:291` | 将 RDG 图对象与线性内存池释放卸载至后台异步任务 |
| `r.RDG.OverlapUAVs` | `1` | `RenderGraphPrivate.cpp:71` | 允许标记 `ERDGUnorderedAccessViewFlags::SkipBarrier` 的连续 UAV 写入免屏障重叠 |
| `r.RDG.Validation` / `ClobberResources` / `Debug.ExtendResourceLifetimes` | `1` / `0` / `0` | `RenderGraphPrivate.cpp:25-61` | 调试期 API 状态校验、分配期 `NaN`/`1000` 覆写查未初始化错误、拉长生命周期排查别名越界 |
| `RHI.TransientAllocator.MinimumHeapSize` | `128`（MB） | `RHICoreTransientResourceAllocator.cpp:22` | 单个 1D 瞬态别名堆默认最小分配尺寸 |
| `RHI.TransientAllocator.TextureCacheSize` / `BufferCacheSize` | `64` / `64` | `RHICoreTransientResourceAllocator.cpp:29-36` | 每堆缓存的 Placed RHI 纹理/缓冲对象上限 |
| `RHI.TransientAllocator.GarbageCollectLatency` | `16`（周期） | `RHICoreTransientResourceAllocator.cpp:43` | 超出缓存上限后触发对象回收的帧延迟周期数 |
| `RHI.TransientAllocator.ParallelResourceCreation` | `true` | `RHICoreTransientResourceAllocator.cpp:15` | 缓存未命中时以并行任务异步创建 Placed RHI 资源 |

### 6.2 源码核实锚点索引

- `[UE5.10] Engine/Source/Runtime/RenderCore/Public/RenderGraphDefinitions.h:108-248`（`FRDGAsyncTask`、`ERDGBuilderFlags`、`ERDGPassFlags`、`ERDGSetupTaskWaitPoint`）
- `[UE5.10] Engine/Source/Runtime/RenderCore/Public/RenderGraphPass.h:34-160`（`FRDGTransitionInfo` 精确 64-bit 位域布局与 `FRDGBarrierBatchBegin`）
- `[UE5.10] Engine/Source/Runtime/RenderCore/Private/RenderGraphBuilder.cpp:15-170, 1194-1722, 2909-3030`（`MakeValidAccess`、依赖构图、`FlushCullStack`、`MergeRenderPasses`、`AsyncComputeFences`、`SetupParallelExecute`）
- `[UE5.10] Engine/Source/Runtime/RenderCore/Private/RenderGraphPrivate.cpp:17-425`（全部 `r.RDG.*` CVar 默认值）
- `[UE5.10] Engine/Source/Runtime/RHI/Public/RHITransientResourceAllocator.h:23-260`（`FRHITransientAllocationFences` 冲突判定与 `GetAcquireFence`）
- `[UE5.10] Engine/Source/Runtime/RHICore/Public/RHICoreTransientResourceAllocator.h:16-250` 与 `.cpp:14-320`（`CityHash64WithSeed` 资源缓存、1D 堆 First-Fit 分配与 `FAliasingOverlap` 生成）
- `[UE5.10] Engine/Source/Runtime/RenderCore/Public/GlobalShader.h:45-180`（`FGlobalShaderType` 与 `FGlobalShaderMapSection`）
