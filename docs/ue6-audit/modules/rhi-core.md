# `RHI` / `RHICore` & Shader Specialization — 硬件抽象契约、并行命令翻译与着色器特化体系

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块总表](../modules.md) · [模块边界](../module-boundaries.md) · [NRE 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [VulkanRHI 后端](./vulkan-rhi.md) · [RenderCore RDG](./rendercore-rdg.md) · [NRE 对标：`engine-rhi`](../../modules/engine-rhi.md) / [`engine-shader-build`](../../modules/engine-shader-build.md)

---

## 1. 模块定位与核心职责

`RHI`（Render Hardware Interface）与 `RHICore` 构成 Unreal Engine 5.10 / 6.0 渲染技术栈最底层的**平台无关图形硬件抽象层**（Layer 1），配合 `RenderCore` 的着色器 ABI（`ShaderPermutation` / `ShaderCore` / `ShaderParameterStruct`），将上层声明式渲染图（[`RenderCore` RDG](./rendercore-rdg.md)）与具体硬件后端（[`VulkanRHI`](./vulkan-rhi.md)、`D3D12RHI`、`MetalRHI`、`NullDrv`）彻底解耦。

其五大核心工程职责如下：

1. **统一设备与命令录制契约**：通过 `FDynamicRHI`（资源创建、状态对象工厂、队列提交）、`IRHIComputeContext` / `IRHICommandContext`（底层 GPU 上下文翻译接口）及 `FRHICommandListBase` / `FRHIComputeCommandList` / `FRHICommandList` / `FRHICommandListImmediate`（线程安全命令流录制器）分离“前端录制（Top-of-Pipe）”与“后端翻译提交（Bottom-of-Pipe）”。
2. **显式资源状态与拆分屏障（Split Barriers）**：以 20-bit 显式访问状态代数 `ERHIAccess`、2-bit 双管线掩码 `ERHIPipeline`（`Graphics` / `AsyncCompute`）与尾部内联后端私有数据的 `FRHITransition`，表达单队列拆分屏障、跨队列所有权转移及预留资源（Reserved Resource）按需物理提交。
3. **无绑定描述符堆抽象（Bindless Descriptor Heap Model）**：通过 `FRHIDescriptorHandle`、`ERHIBindlessConfiguration` 分级与 `RHICore` 中的通用范围空闲表分配器 `FRHIDescriptorAllocator` / `FRHIHeapDescriptorAllocator`，统一 D3D12 Descriptor Heap、Vulkan `VK_EXT_descriptor_buffer` / `VK_EXT_descriptor_heap` 与 Metal Argument Buffer。
4. **硬件光线追踪与跨厂商 SER 抽象**：定义 `FRHIRayTracingGeometry`（BLAS）、`FRHIRayTracingScene`（TLAS）、集群加速结构操作（`ERayTracingClusterOperationType`：CLAS / Clustered BLAS）与 `FRHIShaderBindingTable`；在 `[UE6]` 中进一步将着色器执行重排（SER）从厂商私有内建升级为跨厂商 `RayTracingHitObject.ush` 契约。
5. **异步 PSO 预缓存与着色器特化常量**：通过 `PipelineStateCache` + `FPipelineFileCacheManager` 消除运行时 PSO 编译卡顿；以 `SHADER_SPECIALIZATION_*` 替代部分 `SHADER_PERMUTATION_*` 维度，并配以离线 SPIR-V 死资源反射排除表（`FSpecializationConstantData`），从源头遏制排列组合爆炸。

### `[UE5.10]` → `[UE6]` 关键演进增量

| 演进维度 | `[UE5.10]` 基线实现 | `[UE6]` 源码实证演进 |
| :--- | :--- | :--- |
| **硬件光追 SER 接口** | `LumenPT` 等直接依赖 NVIDIA 专属 `NvReorderThread` / `NvInvokeHitObject` 与 `HitObject.GetClusterID()` | `[UE6]` `LumenPTRayTracing.ush` 全面切换至平台无关 `RayTracingHitObject.ush`（`FRayHitObject`、`HitObjectTraceRay`、`HitObjectReorderThread`、`HitObjectInvoke`、`HitObjectGetWorldGeometryNormal`） |
| **着色器特化常量落地** | `RenderCore/Public/ShaderPermutation.h` 与 `ShaderCompilerCommon` 已完成 `SHADER_SPECIALIZATION_*` 与 `FSpecializationConstantData` 基础设施搭建 | `[UE6]` `MegaLightsResolve.cpp` / `MegaLightsSampling.cpp` 率先将 `FReferenceMode`、`FDownsampleFactorX`、`FDownsampleFactorY` 从 `SHADER_PERMUTATION_*` 迁至 `SHADER_SPECIALIZATION_*`，实测缩减排列体积与编译耗时 |
| **RHI 命令并行翻译** | `FRHICommandListExecutor` 引入 Dispatch / Translate / Submit 三段 `FTaskPipe` 流水线与 256 命令分块阈值 | 配合 `FRDGBuilder` `ERDGPassTaskMode::Async` 进一步扩大无阻塞并行翻译窗口 |

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` 与 `[UE6]`）

```text
Engine/Source/Runtime/
├── RHI/
│   ├── RHI.Build.cs
│   ├── Public/
│   │   ├── DynamicRHI.h                     # FDynamicRHI、FDynamicRHIPSOFallback
│   │   ├── RHIContext.h                     # IRHIComputeContext、IRHICommandContext、IRHIPlatformCommandList
│   │   ├── RHICommandList.h / .inl          # FRHICommandListBase/Compute/Immediate、FRHICommand<T>
│   │   ├── RHIAccess.h                      # ERHIAccess 20-bit 访问掩码与合法性谓词
│   │   ├── RHIPipeline.h                    # ERHIPipeline (Graphics/AsyncCompute)、TRHIPipelineArray<T>
│   │   ├── RHITransition.h                  # FRHISubresourceRange、FRHITransitionInfo、FRHITransition
│   │   ├── RHIDefinitions.h                 # EShaderFrequency、FRHIDescriptorHandle、ERHIBindlessConfiguration
│   │   ├── RHIResources.h                   # FRHIShader、FRHIRayTracingGeometry/Scene、FGraphicsPipelineStateInitializer
│   │   ├── RHITransientResourceAllocator.h  # FRHITransientAllocationFences、FRHITransientResource
│   │   ├── PipelineStateCache.h             # PipelineStateCache 异步 PSO 编译/预缓存 API
│   │   ├── PipelineFileCache.h              # FPipelineFileCacheManager 离线/用户 PSO 文件缓存
│   │   ├── DataDrivenShaderPlatformInfo.h   # bSupportsSpecializationConstants 等平台特性位表
│   │   └── RHIValidation.h / Context.h      # 跨后端统一 RHI 状态机校验包装器
│   └── Private/
│       ├── RHICommandList.cpp               # Dispatch/Translate/Submit 三级 FTaskPipe 并行翻译引擎
│       ├── PipelineStateCache.cpp           # PSO 预编译线程池、优先级升级与卡顿健康度诊断
│       ├── PipelineFileCache.cpp            # 增量/裁剪 PSO 文件持久化与 UsageMask 过滤
│       └── DynamicRHI.cpp / RHITransition.cpp
├── RHICore/
│   ├── RHICore.Build.cs
│   ├── Public/
│   │   ├── RHIDescriptorAllocator.h         # FRHIDescriptorAllocator / FRHIHeapDescriptorAllocator
│   │   ├── RHICoreTransientResourceAllocator.h # 1D 堆与 Page-Span 瞬态别名通用基类
│   │   ├── RHIPoolAllocator.h               # 通用 GPU 子分配池 + 碎片整理拷贝队列
│   │   ├── RHIDiagnosticBuffer.h            # GPU Crash Breadcrumb / Assert 诊断回读缓冲
│   │   └── RHICoreNvidiaAftermath.h / IntelBreadcrumbs.h
│   └── Private/
│       ├── RHIDescriptorAllocator.cpp
│       ├── RHICoreTransientResourceAllocator.cpp
│       └── RHICoreShader.cpp / RHIRayTracingUtils.cpp
└── RenderCore/ (Shader ABI 关联核心)
    ├── Public/
    │   ├── ShaderPermutation.h              # TShaderPermutationDomain、SHADER_PERMUTATION_* / SHADER_SPECIALIZATION_*
    │   ├── ShaderPermutationUtils.h         # ConvertToUnspecializedId 平台降级映射
    │   ├── ShaderCore.h                     # FSpecializationConstantData (Values + Exclusions)
    │   ├── Shader.h                         # TShaderRefBase::SpecConsts
    │   └── ShaderParameterStruct.h          # GetSpecializationResourceExclusions 绑定裁剪
    └── [UE6] Engine/Shaders/Private/LumenPT/LumenPTRayTracing.ush  # 消费 RayTracingHitObject.ush
```

### 2.2 核心文件与关键类职责表

| 源码路径 | 核心符号 | 职责说明 |
| :--- | :--- | :--- |
| `[UE5.10] Engine/Source/Runtime/RHI/Public/DynamicRHI.h` | `FDynamicRHI` | 全局单态 `GDynamicRHI` 抽象基类，定义资源创建、过渡私有数据初始化及 `RHICloseTranslateChain` / `RHISubmitCommandLists` |
| `[UE5.10] Engine/Source/Runtime/RHI/Public/RHIContext.h` | `IRHIComputeContext`, `IRHICommandContext` | 后端命令上下文接口；`IRHICommandContext` 继承 `IRHIComputeContext`，分别服务 `AsyncCompute` 与 `Graphics` 管线 |
| `[UE5.10] Engine/Source/Runtime/RHI/Private/RHICommandList.cpp` | `FRHICommandListBase`, `FRHICommandListExecutor` | 基于 `FMemStackBase` 线性分配命令链表，经 Dispatch / Translate / Submit 三级 `FTaskPipe` 并行翻译为 `IRHIPlatformCommandList` |
| `[UE5.10] Engine/Source/Runtime/RHI/Public/RHITransition.h` | `FRHITransition`, `FRHITransitionCreateInfo` | 尾部追加对齐后的后端私有数据块（`GRHITransitionPrivateData_SizeInBytes`），用原子位掩码 `State` 管理 Begin/End 双阶段自动销毁 |
| `[UE5.10] Engine/Source/Runtime/RHICore/Public/RHIDescriptorAllocator.h` | `FRHIHeapDescriptorAllocator`, `FRHIOffsetHeapDescriptorAllocator` | 线程安全连续空闲区间数组 `TArray<FRHIDescriptorAllocatorRange>`，支持堆扩容 `ResizeGrowAndAllocate` 与类型掩码过滤 |
| `[UE5.10] Engine/Source/Runtime/RHI/Public/PipelineStateCache.h` | `PipelineStateCache`, `FPSOPrecacheRequestID` | 运行时内存 PSO 缓存、4 级优先级异步预编译与驱逐管理；`FPipelineFileCacheManager` 提供磁盘 `.upipelinecache` 持久化 |
| `[UE5.10] Engine/Source/Runtime/RenderCore/Public/ShaderPermutation.h` | `TShaderPermutationDomain`, `SHADER_SPECIALIZATION_*` | 统一编译期宏排列与 SPIR-V 特化常量维度编码，自动映射 `UnspecializedId` 与 `FSpecializationContainerType` |

### 2.3 核心数据结构与精确位/内存布局

| 结构 / 枚举 | 大小 / 位宽 | 精确位布局与对齐（源码核实） | 工程语义 |
| :--- | :---: | :--- | :--- |
| **`ERHIAccess`** (`RHIAccess.h:11-86`) | `uint32`（有效 20 bit） | `[0]` CPURead, `[1]` Present, `[2]` IndirectArgs, `[3]` VertexOrIndexBuffer, `[4]` SRVCompute, `[5]` SRVGraphicsPixel, `[6]` SRVGraphicsNonPixel, `[7]` CopySrc, `[8]` ResolveSrc, `[9]` DSVRead, `[10]` UAVCompute, `[11]` UAVGraphics, `[12]` RTV, `[13]` CopyDest, `[14]` ResolveDst, `[15]` DSVWrite, `[16]` BVHRead, `[17]` BVHWrite, `[18]` Discard, `[19]` ShadingRateSource | 区分 `ReadOnlyExclusiveMask` / `WriteOnlyExclusiveMask` / `DSVRead\|DSVWrite` 等复合合法状态；作为 RDG 屏障折叠与后端 Sync2/D3D12 映射的唯一源状态 |
| **`ERHIPipeline`** (`RHIPipeline.h:13-21`) | `uint8`（有效 2 bit） | `[0]` `Graphics (1<<0)`, `[1]` `AsyncCompute (1<<1)`, `All = 0b11`, `Num = 2` | `FRHITransition::State`（`int8`）低 2 位存 `SrcPipelines`，高 2 位（`<< 2`）存 `DstPipelines` |
| **`FRHITransition`** (`RHITransition.h:446-545`) | `Align(sizeof(FRHITransition), AlignPriv) + SizePriv` | 头部：`mutable int8 State`、`ERHITransitionCreateFlags Flags`；尾部紧跟 `GetPrivateData<T>()` 平台私有过渡载荷（如 `FVulkanTransitionData`） | 单次内存分配合并抽象头与后端载荷，零二级指针跳转；最后一位被 `InterlockedAnd` 清零时自动调用 `Cleanup()` |
| **`FRHIDescriptorHandle`** (`RHIDefinitions.h:1410-1443`) | 8 B（4B+1B+3B pad） | `uint32 Index`（无效哨兵 `MAX_uint32`）+ `ERHIDescriptorType Type`（`uint8`：`BufferSRV`..`AccelerationStructure`, `Invalid`） | CPU 端强类型描述符槽句柄；传入着色器时仅序列化 32-bit `Index` 进根常量/UniformBuffer |
| **`FPSOPrecacheRequestID`** (`PipelineStateCache.h:93-120`) | 4 B（32-bit 位域） | `[1:0]` `Type`（2 bit：`0=Invalid, 1=Graphics, 2=Compute`）；`[31:2]` `RequestID`（30 bit，最多 $2^{30}-1$ 并发请求） | 支持按请求 ID 将 `High` 优先级异步 PSO 预缓存任务提升至 `Highest` |
| **`EShaderFrequency`** (`RHIDefinitions.h:196-221`) | `uint8`（`SF_NumBits = 4`） | `0..4` Graphics（`Vertex/Mesh/Amplification/Pixel/Geometry`）、`5` `Compute`、`6..9` RayTracing（`RayGen/Miss/HitGroup/Callable`）、`10..11` WorkGraph（`Root/ComputeNode`） | 涵盖 Mesh Shader、光线追踪及 GPU WorkGraph 共 12 种着色阶段 |
| **`FGraphicsPipelineStateInitializer`** (`RHIResources.h:4874-5050`) | 值聚合描述体 | `FBoundShaderStateInput` + Blend/Rasterizer/DepthStencil 状态指针 + `TStaticArray<uint8, 8>` RT 格式 + `TStaticArray<ETextureCreateFlags, 8>` RT 标志 + DS Load/Store 与 `FExclusiveDepthStencil` + `NumSamples`/`SubpassHint`/`MultiViewCount`/`ShadingRate` + `StatePrecachePSOHash` | 仅比较影响底层格式的特征标志 `RelevantRenderTargetFlagMask = SRGB \| Shared`，防止无关纹理创建位导致 PSO 键分裂 |

---

## 3. 核心算法原理与数学公式

### 3.1 `ERHIAccess` 状态合法性代数与 `FRHITransition` 无锁自动回收

`RHIAccess.h:89-124` 将 20-bit 访问空间划分为四个特征掩码集合：独占只读集 $R_{\text{ex}}$（`ReadOnlyExclusiveMask`）、只读集 $R = R_{\text{ex}} \cup \{\text{DSVRead}, \text{ShadingRateSource}\}$、独占只写集 $W_{\text{ex}} = \{\text{RTV}, \text{CopyDest}, \text{ResolveDst}\}$、可写集 $W = W_{\text{ex}} \cup \{\text{DSVWrite}, \text{UAVCompute}, \text{UAVGraphics}, \text{BVHWrite}\}$ 与可读集 $R_{\text{all}} = R \cup \{\text{UAVCompute}, \text{UAVGraphics}\}$。任意组合访问掩码 $A \in \{0,1\}^{20}$ 合法（`IsValidAccess(A)`）当且仅当不存在读写互斥冲突：

$$
\text{Valid}(A) \iff \neg\Big(\big((A \land R_{\text{ex}}) \neq 0 \land (A \land W) \neq 0\big) \;\lor\; \big((A \land W_{\text{ex}}) \neq 0 \land (A \land R_{\text{all}}) \neq 0\big)\Big)
$$

允许的合法复合状态包括 `DSVRead | DSVWrite`（深度可写+模板只读）、`UAVCompute | UAVGraphics`（双管线 UAV）以及任意多个只读位之并集（如 `SRVGraphics | SRVCompute | CopySrc`）。

对于拆分屏障对象 `FRHITransition`（`RHITransition.h:475-533`），其生命周期状态字初始化为：

$$
S_0 = P_{\text{src}} \;\lor\; (P_{\text{dst}} \ll N_{\text{pipe}}), \qquad N_{\text{pipe}} = \text{ERHIPipeline::Num} = 2
$$

当某条管线 $p \in \{1, 2\}$ 调用 `MarkBegin(p)`（清掩码 $m = p$）或 `MarkEnd(p)`（清掩码 $m = p \ll 2$）时，执行无锁原子位清除 $S_{\text{prev}} = \text{InterlockedAnd}(S, \neg m)$：
- **双调检测不变量**：$(S_{\text{prev}} \land m) = m$，确保每条源/目标管线严格仅执行一次 Begin 与一次 End；
- **零锁自动销毁条件**：当且仅当 $S_{\text{prev}} = m$（即该操作清除了最后一个存活比特）时触发 `Cleanup()` 归还内存与后端 `VkEvent`/信号量，允许 Graphics 与 AsyncCompute 线程完全并发地完成跨管线拆分屏障而无需互斥锁。

### 3.2 `FRHICommandListExecutor` 并行翻译分块准则

在 `RHICommandList.cpp:849-960` 中，每条录制完成的 `FRHICommandListBase` 进入 `FSubmitState::Dispatch_ProcessCommandList`。记当前翻译链 `TranslateJobs.Current` 的并行标记为 $b_{\text{cur}} \in \{0,1\}$、累计命令数为 $C_{\text{cur}}$、子命令列表标记为 $s_{\text{cur}}$，新到达命令列表属性为 $(b_{\text{new}}, C_{\text{new}}, s_{\text{new}})$，最大分块阈值为 $C_{\max} = \text{r.RHICmd.ParallelTranslate.MaxCommandsPerTranslate}$（默认 `256`）。触发切分新翻译任务（`Dispatch_CloseTranslateChain`）的精确布尔准则为：

$$
\text{Split} = \text{Split}_{\text{parallel}} \;\lor\; \text{Split}_{\text{threshold}} \;\lor\; \text{Split}_{\text{sub}}
$$

$$
\text{Split}_{\text{parallel}} = \begin{cases} b_{\text{cur}} \land \neg b_{\text{new}}, & \text{CombineSingleAndParallel} = \text{true} \\ b_{\text{cur}} \neq b_{\text{new}}, & \text{CombineSingleAndParallel} = \text{false (默认)} \end{cases}
$$

$$
\text{Split}_{\text{threshold}} = \begin{cases} \text{true}, & C_{\max} < 0 \\ \text{false}, & C_{\max} = 0 \\ (C_{\text{cur}} + C_{\text{new}}) > C_{\max}, & C_{\max} > 0 \end{cases}, \qquad \text{Split}_{\text{sub}} = (s_{\text{new}} \neq s_{\text{cur}})
$$

切分出的多个并行翻译链在后台工作线程上并发执行 `CmdList->Execute()`（各持独立后端 `IRHICommandContext`），最终在顺序 Submit Pipe 中通过 `FTranslateState::Next` 无锁链表严格按原始录制序串行喂给 `GDynamicRHI->RHISubmitCommandLists`。若遇到未完成的翻译链，Submit 任务调用 `Task.ExtendTask({ Current->TranslateEvent }, ...)` 非阻塞挂起自身而非阻塞工作线程。

### 3.3 着色器排列域 vs 特化常量映射与死资源排除

在 `ShaderPermutation.h:452-584` 中，一个包含 $K$ 个维度的排列域 $D = \langle d_0, d_1, \dots, d_{K-1} \rangle$（各维基数 $n_i = d_i::\text{PermutationCount}$，特化标记 $\sigma_i \in \{0, 1\}$），其完整排列 ID（`ToDimensionValueId`）与去特化基排列 ID（`ToDimensionUnspecializedId`）满足混合基数进制编码：

$$
\text{PermID}(\mathbf{v}) = \sum_{i=0}^{K-1} v_i \prod_{j=0}^{i-1} n_j, \qquad \text{BaseID}(\mathbf{v}) = \sum_{i=0}^{K-1} (1 - \sigma_i)\, v_i \prod_{j=0}^{i-1} n_j
$$

其中 $\mathbf{v} = (v_0, \dots, v_{K-1})$，$v_i \in [0, n_i)$。当平台启用 `GetSupportsSpecializationConstants(Platform)` 时（`ShaderPermutationUtils.h:151-161`）：

1. **排列数指数级压缩**：后端着色器编译器仅需为满足 $\forall i: \sigma_i = 1 \implies v_i = 0$ 的基排列编译 **1 份** SPIR-V 字节码，压缩倍率为：
   $$
   \text{CompressionRatio} = \prod_{i : \sigma_i = 1} n_i
   $$
   以 `[UE6]` `MegaLightsResolve.cpp:130-137` 的 `FShadeLightSamplesCS` 为例：`FDownsampleFactorX`（2 档）、`FDownsampleFactorY`（2 档）与 `FReferenceMode`（2 档）均迁至 `SHADER_SPECIALIZATION_*`，在保持 `RemapPermutation` 约束下将离线着色器编译量缩减数倍，同时向编译环境注入 `<NAME>_DEFAULT` 与 `<NAME>_INDEX` 两个宏及全值域 `OutEnvironment.SpecializationConstantValues`。
2. **离线死资源反射排除（`FSpecializationConstantData`）**：由于不同特化常量取值会导致 SPIR-V 中不同分支（及分支内纹理/缓冲绑定）在驱动优化期成为死代码，`ProcessSpirvSpecializationConstants` 在离线阶段遍历 `SpecializationConstantValues` 的全部笛卡尔积组合，通过 SPIRV-Reflect 计算每种特化哈希 $h = \text{GetTypeHash}(\mathbf{s})$ 下未被引用的绑定点集合 $E(h)$，序列化为 `FSpecializationConstantData::Exclusions`。运行时 `GetSpecializationResourceExclusions`（`ShaderParameterStruct.cpp:651-683`）按 `(BindPoint, SpecializationHash)` 精确跳过冗余绑定与无效资源校验。

### 3.4 跨厂商 SER `RayTracingHitObject` 执行模型（`[UE6]`）

在硬件路径追踪（如 `LumenPT`）的二次弹射中，相邻像素射线命中完全不同的网格与材质，直接调用 Closest-Hit Shader（CHS）会造成严重 SIMT 波前发散（Wavefront Divergence）。`[UE6]` `LumenPTRayTracing.ush:49-97` 将光追过程拆分为“追踪产生 HitObject → 硬件重排线程 → 调用材质着色”三阶段：

1. **`HitObjectTraceRay`**：仅遍历 BVH 加速结构并运行 Any-Hit Shader，将命中结果（`HitT`、`HitKind`、`InstanceID`、`GeometryIndex`、`ShaderTableIndex`）暂存于轻量句柄 `FRayHitObject` 而不立即执行昂贵的 CHS；
2. **`HitObjectReorderThread(HitObject)`**：向硬件调度器提交重排提示，将命中相同 `ShaderTableIndex`（同材质着色器）的线程重新聚拢进同一波前，最大化指令缓存命中与标量/纹理内存合并度；
3. **`HitObjectInvoke(TLAS, HitObject, Payload)`**：在重排后的高连贯波前上执行材质 Closest-Hit 评估；对于计算着色器路径（`#if COMPUTESHADER`），自动无缝降级为 Inline RayQuery（`TraceLumenMinimalRay`）。

---

## 4. 运行逻辑与执行流

### 4.1 命令录制、并行翻译与提交三段流水线

```mermaid
flowchart LR
  RT["Render Thread / RDG Parallel Workers\n(录制 FRHICommandListBase 链表)"] --> DISP["Dispatch Pipe (串行)\nDispatch_ProcessCommandList\n准备 Breadcrumb & 按 256 命令切分 FTranslateState"]
  DISP --> T1["Translate Job #1 (Worker)\nCmdList->Execute() -> IRHICommandContext\nRHICloseTranslateChain()"]
  DISP --> T2["Translate Job #2 (Worker)\nCmdList->Execute() -> IRHICommandContext\nRHICloseTranslateChain()"]
  DISP --> T3["Translate Job #N (Single/RHI Thread)\nImmediate / LockFence CmdList"]
  T1 --> SUB["Submit Pipe (顺序 FTranslateState 链表)\nSubmit_SubmitToGPU -> ExtendTask 非阻塞等待\nGDynamicRHI->RHISubmitCommandLists()"]
  T2 --> SUB
  T3 --> SUB
  SUB --> GPU["后端 RHI Submission Thread\n(VulkanRHI / D3D12RHI 多队列提交)"]
```

执行阶段关键步骤（核实自 `RHICommandList.cpp:849-1415`）：
1. **Top-of-Pipe 录制**：渲染线程或 RDG Worker 调用 `FRHICommandListBase::AllocCommand<TCmd>()`，在每条命令列表独占的 `FMemStackBase` 线性栈中构造侵入式单向链表节点，记录资源引用、Draw/Dispatch 与 `FRHITransition` 指针，最后调用 `FinishRecording()` 解除 `DispatchEvent`。
2. **Dispatch Pipe（序化分块）**：待 `CmdList->DispatchEvent` 就绪，按严格录制序修补 CPU/GPU Breadcrumb 树，依据 `AllowParallelTranslate()`、`MaxCommandsPerTranslate`（256）及 `IsSubCommandList()` 将命令列表分组装入 `FTranslateState`；遇 `LastLockFenceCommand`（如 `RHILockBuffer` 写入锁）则推高全局 `LastMutate` 屏障，保证后续翻译不提前越界读取未写入缓冲。
3. **Translate Pipe（并发翻译）**：每个并行 `FTranslateState` 在任务线程中回放命令流，驱动具体后端的 `IRHICommandContext` / `IRHIComputeContext` 生成原生命令缓冲（`VkCommandBuffer` / `ID3D12GraphicsCommandList`），并通过 `RHICloseTranslateChain` 产出 `IRHIPlatformCommandList`。
4. **Submit Pipe（保序聚合提交）**：沿 `FTranslateState::Next` 原子链表顺序收集已完成翻译的 `UploadCommandList` 与各 `ERHIPipeline` 平台命令列表，一次性批传给 `GDynamicRHI->RHISubmitCommandLists()`。

### 4.2 PSO 预缓存、优先级升级与文件缓存生命周期

```mermaid
stateDiagram-v2
  [*] --> Precaching: "PrecacheGraphics/ComputePSO\n(Low/Medium/High 后台线程池)"
  Precaching --> Complete: "异步驱动编译完成\n(Cached 驻留内存 / Uncached 仅写驱动缓存)"
  Precaching --> Escalated: "绘制期命中 Active/TooLate\n(PermitPriorityEscalation=1 升至 Highest)"
  Escalated --> Complete: "高优线程优先完成编译"
  [*] --> Missed: "绘制期未曾预缓存 (Missed)"
  Missed --> RuntimeCompile: "同步/RHI 线程紧急编译\n(>20ms 记入 FPSORuntimeCreationStats 统计)"
  RuntimeCompile --> LoggedFileCache: "FPipelineFileCacheManager 记录新 PSO\n(增量保存至用户/打包 .upipelinecache)"
  Complete --> Evicted: "超过 r.pso.evictiontime (60s) 未绑定\nFlushResources() 内存驱逐"
```

1. **分级异步预缓存**：资产加载与 `FMeshPassProcessor` 收集期调用 `PipelineStateCache::PrecacheGraphicsPipelineState` / `PrecacheComputePipelineState`，分配 30-bit `FPSOPrecacheRequestID` 并推入独立 PSO 预编译线程池（支持按 `EPSOPrecachePriority::Low..Highest` 排序及 `r.PSOPrecaching.TaskPriorityThreshold` 动态门限过滤）。
2. **健康度监测与缓存失效告警**：若某曾预缓存的 PSO 在绘制期再次触发耗时超过 `r.PSOPrecache.UnhealthyCacheHitchThresholdMs`（默认 `80 ms`）的编译且累计超过 `100` 次，置位 `FPSORuntimeCreationStats::bDriverCacheSuspectedUnhealthy`，向遥测/上层系统暴露驱动磁盘缓存失效异常。
3. **跨会话 `.upipelinecache` 闭环**：`FPipelineFileCacheManager` 维护只读打包缓存与可写用户缓存两类 `FPipelineCacheFile`，支持按 `GameUsageMask` 过滤画质档位并在启动期按 `PSOOrder::MostToLeastUsed` 预热编译。

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（核实自 `RHI.Build.cs` 与 `RHICore.Build.cs`）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames` | `DynamicallyLoadedModuleNames` / 第三方依赖 |
| :--- | :--- | :--- | :--- |
| **`RHI`** | *（无公共模块依赖，头文件保持极度纯净）* | `Core`, `TraceLog`, `ApplicationCore`, `Cbor`；Windows 下追加 `WindowsD3D` | `NullDrv`, `D3D11RHI`, `D3D12RHI`, `VulkanRHI`, `OpenGLDrv`（运行时按平台与命令行动态加载具体 RHI 实现）；Editor 追加 `TargetPlatform` |
| **`RHICore`** | `RHI`, `RenderCore` | `Core` | 第三方静态库：`NVAftermath`, `IntelExtensionsFramework`（GPU Crash Breadcrumbs）；Windows 定义 `RHICORE_PLATFORM_DXGI_H=<dxgi1_4.h>` |

### 5.2 上下游生产/消费契约与线程同步边界

- **上游生产者**：
  - [`RenderCore` RDG](./rendercore-rdg.md)：向 `FRHICommandList` 录制渲染图编译产物，向 `RHICreateTransition` 批量提交跨管线/别名过渡，通过 `FShaderParameterStruct` 与 `FRHIBatchedShaderParameters` 注入资源与特化常量。
  - `Engine` / `Renderer`：在资产加载线程发起 PSO Precache、在渲染线程构建 `FRHIRayTracingGeometry`（BLAS）与 `FRHIRayTracingScene`（TLAS）。
- **下游消费者**：
  - [`VulkanRHI`](./vulkan-rhi.md) / `D3D12RHI` / `MetalRHI`：继承 `FDynamicRHI` 与 `IRHICommandContext`，复用 `RHICore` 的 `FRHIHeapDescriptorAllocator`、`FRHITransientResourceHeapAllocator` 及 `FRHIDiagnosticBuffer`。
- **跨线程同步红线**：
  - **Game Thread (GT) → Render Thread (RT)**：严格禁止 GT 直接操作非线程安全 RHI 命令列表；仅 `RHICreateSampler/Rasterizer/DepthStencil/BlendState` 与 `Precache*PipelineState` 标注为 `Thread safe`。
  - **RT / Parallel Workers → RHI Thread / Translate Workers**：通过 `FRHICommandListBase::FinishRecording()` 移交所有权；当需要阻塞式 CPU-GPU/RHI 读锁（如 `LockBuffer` `RLM_ReadOnly` 或禁用写入缓冲时）触发 `FRHICommandListScopedFlushAndExecute` 或 `FScopedRHIThreadStaller`；写锁在 `r.RHICmdBufferWriteLocks=1` 时于 Top-of-Pipe 分配临时 16B 对齐 CPU 缓冲并在 Bottom-of-Pipe 拷贝，避免打断并行流水线。
  - **RHI 校验隔离**：开启 `ENABLE_RHI_VALIDATION` 时，`FDynamicRHI` 与 `IRHICommandContext` 均包裹在 `FValidationRHI` / `FValidationContext` 代理层内，校验 `ERHIAccess` 状态转换与瞬态别名重叠而不侵入具体后端逻辑。

> **本引擎（`NewRustEngine`）对标参考**：对应本引擎零驱动依赖的纯 Rust 硬件契约层 [`engine-rhi`](../../modules/engine-rhi.md)（64-bit 透明句柄、位掩码半格、`RayTracingTier` 4 级分层、SPIR-V `SpecializationEntry`）与离线着色器编译管线 [`engine-shader-build`](../../modules/engine-shader-build.md)。详细差距剖析与改进项见 [差距分析与路线图](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（全部核实自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程作用 |
| :--- | :---: | :--- | :--- |
| `r.RHICmdBypass` | `0` | `RHICommandList.cpp:57` | `1` 绕过命令列表直调后端（仅调试单线程，禁止多线程渲染） |
| `r.RHICmdWidth` | `8` | `RHICommandList.cpp:64` | 并行渲染器任务拆分基础宽度 |
| `r.RHICmd.ParallelTranslate.Enable` | `true` | `RHICommandList.cpp:69` | 开启多 Worker 线程并行将 `FRHICommandList` 翻译为底层平台命令缓冲 |
| `r.RHICmd.ParallelTranslate.MaxCommandsPerTranslate` | `256` | `RHICommandList.cpp:81` | 单个翻译任务目标命令上限；`0` 不切分，`<0` 逐列表独立切分 |
| `r.RHICmd.ParallelTranslate.BatchSubmissions` | `false` | `RHICommandList.cpp:75` | `false` 时翻译链关闭即送后端降低延迟；`true` 攒批至 `SubmitToGPU` |
| `r.RHICmdBufferWriteLocks` | `1` | `RHICommandList.cpp:96` | `1` 在 Top-of-Pipe 缓冲 `RLM_WriteOnly` 锁写数据，避免 RHI 线程停顿 |
| `r.RHICmd.MaxAccelerationStructureBuildScratchSize` | `-1`（上限 2 GB） | `RHICommandList.cpp:101` | 批量 BLAS 构建的 Scratch 缓冲上限；超限自动分批构建 |
| `r.AsyncPipelineCompile` | `1`（`All`） | `PipelineStateCache.cpp:161` | 异步创建 PSO 模式（`0` 同步，`1` 全部异步，`2` 仅预编译，`3` 仅非预编译） |
| `r.PSOPrecaching` | `1` | `PipelineStateCache.cpp:214` | 总开关：启用资产/材质驱动的运行时异步 PSO 预缓存 |
| `r.PSOPrecaching.PermitPriorityEscalation` | `true` | `PipelineStateCache.cpp:235` | 绘制期命中正在编译的 `High` 任务时，允许动态升格至 `Highest` |
| `r.pso.evictiontime` | `60`（秒） | `PipelineStateCache.cpp:190` | PSO 内存缓存空闲驱逐周期（`0` 永不驱逐） |
| `r.PSO.RuntimeCreationHitchThreshold` | `20`（ms） | `PipelineStateCache.cpp:197` | 计入运行时 PSO 卡顿统计的耗时门槛 |
| `r.PSOPrecache.UnhealthyCacheHitchThresholdMs` / `MaxHitches` | `80` / `100` | `PipelineStateCache.cpp:266-274` | 判定底层驱动 PSO 缓存异常失效的耗时阈值与次数上限 |
| `r.RayTracing.PSOCacheSize` | `50` | `PipelineStateCache.cpp:205` | 内存驻留光追 RTPSO 数量上限 |
| `r.ShaderPipelineCache.Enabled` | 平台默认宏 | `PipelineFileCache.cpp:114` | 启用 `.upipelinecache` 离线/用户 PSO 文件缓存读写 |

### 6.2 核心编译宏与特性开关

- `SHADER_PARAMETER_STRUCT_ALIGNMENT = 16`、`SHADER_PARAMETER_POINTER_ALIGNMENT = sizeof(uint64)`（`RHIDefinitions.h:26-37`）：保证 C++ UniformBuffer 内存布局与 HLSL/SPIR-V 常量缓冲严格一致。
- `RHI_RAYTRACING`、`WITH_MGPU`、`WITH_RHI_BREADCRUMBS`、`ENABLE_RHI_VALIDATION`、`PLATFORM_SUPPORTS_SPECIALIZATION_CONSTANTS`、`ENABLE_SPECIALIZATION_CONSTANTS`：控制硬件光追、多 GPU 掩码、GPU Crash 面包屑、状态机校验与特化常量路径。
- `RAY_TRACING_USE_SER=1`（`[UE6]` `LumenPT.cpp`）与 `UE_EVAL` / `UE_DECL`（`Platform.ush:1613-1622`）：着色器编译期控制跨厂商 SER 与特化常量宏求值。

### 6.3 源码核实锚点索引

- `[UE5.10] Engine/Source/Runtime/RHI/Public/RHIAccess.h:11-133`（`ERHIAccess` 位布局与互斥代数）
- `[UE5.10] Engine/Source/Runtime/RHI/Public/RHITransition.h:21-547`（`FRHITransition` 尾部私有载荷与原子位回收）
- `[UE5.10] Engine/Source/Runtime/RHI/Public/RHIDefinitions.h:196-256, 1357-1558`（`EShaderFrequency`、`FRHIDescriptorHandle`、`ERHIBindlessConfiguration`、`ERHITransitionCreateFlags`）
- `[UE5.10] Engine/Source/Runtime/RHI/Public/RHIResources.h:875-965, 3980-4120, 4874-5050`（`FRHIShader` 特化排除、`FRHIRayTracingGeometry`/`Scene`/CLAS、`FGraphicsPipelineStateInitializer`）
- `[UE5.10] Engine/Source/Runtime/RHI/Private/RHICommandList.cpp:57-115, 842-1415, 2128-2300`（三段并行翻译流水线、分块阈值、BLAS 批量构建、写锁缓冲）
- `[UE5.10] Engine/Source/Runtime/RHICore/Public/RHIDescriptorAllocator.h:12-157`（Bindless 堆区间分配器）
- `[UE5.10] Engine/Source/Runtime/RenderCore/Public/ShaderPermutation.h:366-695` 与 `ShaderCore.h:964-1008` 与 `ShaderParameterStruct.cpp:651-683`（`SHADER_SPECIALIZATION_*` 与死资源反射排除表）
- `[UE6] Engine/Shaders/Private/LumenPT/LumenPTRayTracing.ush:6-99`（跨厂商 `RayTracingHitObject.ush` SER 抽象）
- `[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsResolve.cpp:129-165`（`SHADER_SPECIALIZATION_*` 生产实战用法）
