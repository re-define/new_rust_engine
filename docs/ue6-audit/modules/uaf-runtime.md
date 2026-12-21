# `UAF Runtime` — 统一多线程动画框架、Trait 栈、求值虚拟机与三套惯性过渡体系

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [上游 Mover 2.0](./mover.md) · [下游 PoseSearch](./pose-search.md) · [NRE 对标：`engine-uaf`](../../modules/engine-uaf.md)

---

## 1. 模块定位与核心职责

`UAF`（**Unreal Animation Framework**，早期代号 `AnimNext`，位于 `[UE5.10] Engine/Plugins/Experimental/UAF/`，下辖 17 个子插件）是 Unreal Engine 5.10 / 6.0 面向**多核并发、零 `UObject` 热路径耦合、跨骨架语义复用与确定性网络回滚**的新一代统一动画运行框架，从架构根基上取代传统紧耦合单体的 `UAnimInstance` / AnimBlueprint 体系。

### 核心职责与架构支柱

1. **模块级事件调度与 GT/WT 严格隔离（`UAF` 核心模块）**：以 `UUAFSystem` / `FAnimNextModuleInstance` 取代 `UAnimInstance`，通过 RigVM 事件图编译期注入 `ExecuteBindings_GT` 与 `ExecuteBindings_WT`，将一切对 `UObject` / `AActor` / `UActorComponent` 的访问收敛在主线程（GT）快照阶段，随后的绑定衍生、图更新与姿态求值全部在工作线程（WT）经 `TaskSyncManager` 批量并发执行。
2. **LOD 解耦骨架与抽象语义层（`TReferencePose` / `FLODPose` / `AbstractSkeleton` / `ValueRuntime`）**：通过按 LOD 优先级前缀排序的 `TReferencePose` 实现 $O(1)$ 前缀切片降级；通过 `UAbstractSkeletonLabelBinding`、`UAbstractSkeletonSetBinding` 与强类型 `FPoseValueBundle`，使动画图、混合遮罩与属性流彻底脱离硬编码骨骼名。
3. **数据导向 Trait 组合架构（`UAFAnimGraph`）**：摒弃传统面向对象节点继承树，将节点拆解为共享只读 `FNodeTemplate` + `FNodeDescription` 与每实例连续内存 `FNodeInstance`，由 `FTrait`（Base/Additive Trait）线性堆叠为 `FTraitStack`，经 `FExecutionContext` 分离执行 `IUpdate` 与 `IEvaluate`。
4. **不可变指令序列与栈式求值虚拟机（`FEvaluationProgram` & `FEvaluationVM`）**：`IEvaluate` 遍不直接计算蒙皮变换，而是收集不可变的 `FAnimNextEvaluationTask` 指令序列构成 `FEvaluationProgram`，随后由 `FEvaluationVM` 在 16 字节对齐的强类型命名栈上线性执行，大幅压低虚函数分支与缓存抖动。
5. **全频谱无历史/少历史惯性过渡体系**：同时涵盖传统引擎五次多项式无过冲惯性化（`FAnimNode_Inertialization`）、`UAF ValueRuntime` 三次 Hermite $\mathrm{SO}(3)$ 李代数惯性化（`UE::UAF::Transformers::FInertialize`）以及 `UAFAnimGraph` 指数衰减速度外推死混合（`DeadBlending`）。

### `[UE5.10]` 演进现状与向 `[UE6]` 的双轨过渡

> **源码核实说明**：本机 `[UE6]` 分支仅包含 `Renderer` 与 `Shaders` 渲染器演进子集，全部动画与 UAF 运行时源码均位于 `[UE5.10]` 基线（`e9e1a53c0`）。在 `[UE5.10]` 代码树中，可清晰观察到 UAF 正处于 **双轨并进** 阶段：
> - **轨道 A（`UAFAnimGraph`）**：基于 `FTrait` / `FTraitStack` / `FEvaluationProgram` / `FEvaluationVM` + `FLODPose`（SoA 变换视图）的图求值管线；
> - **轨道 B（`UAFAnimNode` + `UAF/ValueRuntime`）**：新一代面向 `UAbstractSkeleton` 与 `FPoseValueBundle`（`BoundValueMap` + `UnboundValueMap`）的 `FUAFAnimNode` / `FUAFAnimOp`（如 `UAFInertializePoseAnimOp`、`UAFDeadBlendTransitionNode`），为 UE 6.0 全面抽象骨架与属性图做铺垫。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` 本地源码）

```text
Engine/Plugins/Experimental/UAF/
├── UAF/Source/UAF/                                     # 核心模块调度、LODPose、AbstractSkeleton、ValueRuntime
│   ├── UAF.Build.cs
│   ├── Public/
│   │   ├── LODPose.h                                   # FLODPose 非拥有 SoA 视图、ELODPoseFlags
│   │   ├── ReferencePose.h                             # TReferencePose、EReferencePoseGenerationFlags::FastPath
│   │   ├── TransformArray.h / TransformArrayView.h     # SoA 变换容器 (Translations / Rotations / Scales3D)
│   │   ├── Module/
│   │   │   ├── AnimNextModule.h                        # UUAFSystem / 模块资产基类
│   │   │   ├── ModuleEvents.h / ModuleTaskContext.h    # FAnimNextModule_ActionEvent 与任务上下文
│   │   │   ├── RigVMTrait_ModuleEventDependency.h      # 跨模块/跨系统 Tick 依赖 Trait
│   │   │   └── UAFAbstractSkeletonBindingComponent.h   # 实例级抽象骨架绑定组件
│   │   ├── UAF/AbstractSkeleton/
│   │   │   ├── AbstractSkeletonLabelCollection.h       # 语义标签集合 (FUAFLabelReference)
│   │   │   ├── AbstractSkeletonLabelBinding.h          # 标签 -> USkeleton AttributeName 映射
│   │   │   ├── AbstractSkeletonSetCollection.h         # 语义骨骼/属性集合层级 (FUAFSetGuid)
│   │   │   └── AbstractSkeletonSetBinding.h            # 集合 -> 骨骼与类型化属性绑定
│   │   └── UAF/ValueRuntime/
│   │       ├── ValueBundle.h / PoseValueBundle.h       # BoundValueMap + UnboundValueMap 属性包
│   │       └── Transformers/
│   │           ├── Inertialize.h                       # 三次 Hermite SO(3) 惯性化变换器
│   │           ├── Interpolate.h / Extrapolate.h / BoneSpace.h / AdditiveSpace.h / Layer.h
│   ├── Internal/Module/
│   │   ├── AnimNextModuleInstance.h                    # FAnimNextModuleInstance、EInitState、ERunState
│   │   ├── ModuleTickFunction.h                        # FModuleEventTickFunction (TaskSyncManager / MPSC)
│   │   ├── RigUnit_AnimNextModuleEvents.h              # ExecuteBindings_GT/WT、Initialize、Pre/PostPhysics
│   │   └── RigUnit_AnimNextModuleEventDependencies.h   # 动态增删 Tick 依赖 RigUnit
│   └── Private/
│       ├── Module/ModuleTickFunction.cpp               # ExecuteTick / Run / EndTick 完整执行流
│       └── UAF/ValueRuntime/Transformers/Inertialize.cpp # 三次 Hermite SO(3) 完整实现
├── UAFAnimGraph/Source/UAFAnimGraph/                   # Trait 栈与 EvaluationVM 虚拟机
│   ├── UAFAnimGraph.Build.cs
│   ├── Public/
│   │   ├── TraitCore/
│   │   │   ├── Trait.h / TraitTemplate.h               # FTrait 基类、FNV1a32 FTraitUID、内存描述宏
│   │   │   ├── NodeTemplate.h / NodeDescription.h      # 全局共享模板与只读静态节点描述
│   │   │   ├── NodeInstance.h                          # 实例读写节点头与 TraitInstanceData 连续布局
│   │   │   ├── TraitStackBinding.h / ExecutionContext.h # FTraitStackBinding、FExecutionContext 与 ScopedInterface
│   │   ├── TraitInterfaces/
│   │   │   ├── IUpdate.h / IEvaluate.h / IHierarchy.h / ITimeline.h / IInertializerBlend.h
│   │   ├── EvaluationVM/
│   │   │   ├── EvaluationProgram.h / EvaluationTask.h  # 不可变任务序列与任务基类
│   │   │   ├── EvaluationVM.h / KeyframeState.h        # 强类型命名栈 VM 与 16B 对齐栈头
│   │   │   └── Tasks/DeadBlending.h                    # FAnimNextDeadBlendingTransitionTask / ApplyTask
│   │   └── Traits/Inertialization.h                    # FDeadBlendingState、FAnimNextInertializationRequestEvent
│   └── Private/
│       ├── EvaluationVM/Tasks/DeadBlending.cpp         # ISPC/标量 DeadBlending 完整实现
│       └── Traits/InertializationDeadBlend.{h,cpp}     # DeadBlending Trait 参数默认值与调度
└── UAFAnimNode/Source/UAFAnimNode/                     # 新一代 ValueRuntime 节点与过渡 Op
    ├── UAFAnimNode.Build.cs
    └── Public/UAF/{AnimNodes/UAFDeadBlendTransitionNode.h, AnimNodes/UAFInertialBlendTransitionNode.h, AnimOps/UAFInertializePoseAnimOp.h}

Engine/Source/Runtime/Engine/                           # 传统引擎五次多项式无过冲惯性化基准
├── Classes/Animation/AnimNode_Inertialization.h
└── Private/Animation/AnimNode_Inertialization.cpp      # CalcInertialFloat 与 FInertializationPoseDiff::InitFrom
```

### 2.2 核心源文件与类职责索引

| 源码路径（均位于 `[UE5.10]`） | 核心类 / 结构体 | 关键职责 |
| :--- | :--- | :--- |
| `UAF/Internal/Module/AnimNextModuleInstance.h` | `FAnimNextModuleInstance` | 单个 UAF 系统运行时实例；持有 `TickFunctions`、`Input/OutputEventList`、`Input/OutputVariableContext`、`InternalVariableRegistry`、`EInitState` 与 `ERunState` |
| `UAF/Internal/Module/ModuleTickFunction.h` | `UE::UAF::FModuleEventTickFunction` | 继承 `FTickFunction`（`bRunOnAnyThread = true`），管理 `PreExecuteTasks`/`PostExecuteTasks` 队列、`BatchedWorkHandle` 与 `SystemPrerequisites/Subsequents` |
| `UAF/Internal/Module/RigUnit_AnimNextModuleEvents.h` | `FRigUnit_AnimNextExecuteBindings_GT/WT`、`Pre/PostPhysicsEvent` | 定义 `EScriptEventPhase::{PreExecute, Execute}`、`SortOrder`、`IsTask()` 与 `IsGameThreadTask()` 调度元数据 |
| `UAF/Public/ReferencePose.h` & `LODPose.h` | `TReferencePose`、`FLODPose` | LOD 优先级前缀排序绑定姿态与非拥有 SoA 姿态视图，实现 $O(1)$ LOD 截断与零拷贝视图传递 |
| `UAF/Public/UAF/AbstractSkeleton/*.h` | `UAbstractSkeletonLabelBinding`、`UAbstractSkeletonSetBinding` | 跨骨架语义标签与层级集合绑定，解耦具体 `USkeleton` 骨骼拓扑 |
| `UAFAnimGraph/Public/TraitCore/Trait.h` | `UE::UAF::FTrait`、`FTraitMemoryLayout` | 编译期 FNV1a32 `FTraitUID`，分离 `FSharedData` 与 `FInstanceData`，提供零开销空结构体尺寸优化 `TGetEffectiveSize` |
| `UAFAnimGraph/Public/TraitCore/ExecutionContext.h` | `UE::UAF::FExecutionContext` | 绑定图实例、维护 `FMemStack` LIFO 作用域接口栈（`ScopedInterfaceStackHead`）与节点引用计数分配 |
| `UAFAnimGraph/Public/EvaluationVM/EvaluationVM.h` | `UE::UAF::FEvaluationVM`、`FEvaluationVMStackEntry` | 管理多命名、FNV1a32 `TypeID` 强校验栈帧，执行不可变 `FEvaluationProgram` |
| `UAF/Private/UAF/ValueRuntime/Transformers/Inertialize.cpp` | `UE::UAF::Transformers::FInertialize` | 面向 `FValueBundle` 的通用三次 Hermite $\mathrm{SO}(3)$ 李代数惯性化变换器 |
| `UAFAnimGraph/Private/EvaluationVM/Tasks/DeadBlending.cpp` | `FAnimNextDeadBlendingTransitionTask` / `ApplyTask` | ISPC SIMD 向量化指数衰减外推死混合任务，附带逐骨旋转方向翻转防护 |
| `Engine/Private/Animation/AnimNode_Inertialization.cpp` | `FAnimNode_Inertialization`、`FInertializationPoseDiff` | 引擎经典五次多项式无过冲 $C^2$ 惯性化实现，含根骨空间自动切换 |

### 2.3 关键数据结构、内存连续布局与位布局

#### 1. `FEvaluationVMStackEntry` 严格 16 字节对齐栈帧头（`EvaluationVM.h:82-105`）

| 字节偏移 | 字段名 | 类型 | 大小 | 说明与对齐约束 |
| :--- | :--- | :--- | :--- | :--- |
| `0x00` | `Prev` / `DummyPadding` | `union { FEvaluationVMStackEntry*; uint64; }` | 8 B | 指向下方相邻栈条目的链表指针；联合体保证 32/64 位统一占 8 B |
| `0x08` | `Size` | `uint32` | 4 B | 含本 16 B 头部在内的总分配字节数 |
| `0x0C` | `Flags` | `uint32` | 4 B | 条目元数据标志位 |
| `0x10` | *(Payload)* | `ValueType`（如 `TUniquePtr<FKeyframeState>`） | 可变 | `static_assert(sizeof(FEvaluationVMStackEntry) == 16)` 且要求 `alignof(ValueType) <= 16` |

#### 2. `FNodeTemplate` / `FNodeDescription` / `FNodeInstance` 三层扁平连续内存布局

| 结构 | 内存布局与大小上限 | 生命周期与共享粒度 |
| :--- | :--- | :--- |
| **`FNodeTemplate`** (`NodeTemplate.h:29-96`) | `[FNodeTemplate (12B: UID:u32, NodeSharedDataSize:u16, NodeInstanceDataSize:u16, NumTraits:u8, MinAlignment:u8, Padding[2])] + N * [FTraitTemplate]`；`MAXIMUM_SIZE = 64 KiB`；`is_trivially_copyable_v` | 全局注册表单例（`FNodeTemplateRegistry`），跨所有动画图共享 |
| **`FNodeDescription`** (`NodeDescription.h:29-88`) | `[FNodeDescription (8B: NodeID:u16, TemplateHandle:u16, NodeInstanceDataSize:u16, Padding0:u16)] + [BaseTrait SharedData + FLatentPropertiesHeader + FLatentPropertyHandle...] + [AdditiveTrait SharedData]...`；上限 `64 KiB` | 资产级只读连续缓冲（静态图共享），运行时零修改 |
| **`FNodeInstance`** (`NodeInstance.h:22-85`) | `[FNodeInstance (Owner&, ReferenceCount:u32, NodeHandle)] + [Trait 1 FInstanceData] + [Trait 2 FInstanceData]... + [Cached LatentProperty Values...]`；上限 `64 KiB` | 每角色图实例按需引用计数分配，所有 Trait 实例数据与潜伏属性单次连续分配 |

#### 3. `ELODPoseFlags` 与 `EReferencePoseGenerationFlags` 位域布局

| 枚举类型 | Bit 位 | 枚举项 | 工程语义 |
| :--- | :--- | :--- | :--- |
| `EReferencePoseGenerationFlags` (`uint8`) | `1 << 0` | `FastPath` | 仅存储单份 `LOD0` 映射表，任意 `LODLevel` 均通过 `MakeArrayView(Data, LODNumBones[LODLevel])` $O(1)$ 前缀截断 |
| `ELODPoseFlags` (`uint8`) | `1 << 0` | `Additive` | 姿态为叠加态（与 bit 4/5 共同组成掩码 `AdditiveFlags`） |
| `ELODPoseFlags` (`uint8`) | `1 << 1` | `DisableRetargeting` | 跳过骨骼重定向 |
| `ELODPoseFlags` (`uint8`) | `1 << 2` | `UseRawData` | 使用未压缩原始动画数据 |
| `ELODPoseFlags` (`uint8`) | `1 << 3` | `UseSourceData` | 使用编辑器源资产数据 |
| `ELODPoseFlags` (`uint8`) | `1 << 4` | `MeshSpaceAdditive` | 模型空间旋转叠加姿态 |
| `ELODPoseFlags` (`uint8`) | `1 << 5` | `LocalSpaceAdditive` | 局部空间叠加姿态 |

#### 4. `FModuleEventTickFunction` 紧凑标志与队列布局（`ModuleTickFunction.h:74-112`）

- 3 个 1-bit 位域：`bLastUserEvent : 1`、`bFirstUserEvent : 1`、`bUserEvent : 1`，标识当前事件是否承担帧首时钟刷新/`ExecuteBindings_WT`/`Initialize`/`BeginExecution` 以及帧尾 `EndTick` 职责。
- 并发任务队列编译期自适应：`UE_AUTORTFM` 开启时使用 `TTransactionallySafeSpscQueue<FUniqueSystemTask>`，否则使用无锁 `TMpscQueue<FUniqueSystemTask>`。

---

## 3. 核心算法原理与数学公式

### 3.1 LOD 前缀排序与零开销跨 LOD 姿态拷贝（`ReferencePose.h` & `LODPose.h`）

`TReferencePose` 在构建期将骨架全部骨骼按“**最高 LOD 仍保留的骨骼排在最前**”的原则拓扑重排（保证父骨始终先于子骨），从而令任意 LOD 层级 $L$ 的骨骼集恰好为 `LOD0` 数组的前 $N_L = \text{LODNumBones}[L]$ 个连续元素。在 `FastPath` 模式下，查询父骨映射、网格骨骼映射或骨架索引映射的复杂度均为严格 $O(1)$ 切片操作：

$$\mathcal{M}_L = \mathcal{M}_0\bigl[0 \dots N_L - 1\bigr], \qquad \text{IsBoneEnabled}(b, L) \iff b < N_L$$

在 `FLODPose::CopyFrom(SourcePose)`（`LODPose.h:46-78`）中，针对跨 LOD 拷贝分为三分支处理：
- $L_{\text{src}} = L_{\text{dst}}$：全量 SoA SIMD 拷贝；
- $L_{\text{src}} < L_{\text{dst}}$（源 LOD 更精细，$N_{\text{src}} > N_{\text{dst}}$）：仅截取前缀 $[0, N_{\text{dst}})$；
- $L_{\text{src}} > L_{\text{dst}}$（源 LOD 更粗糙，$N_{\text{src}} < N_{\text{dst}}$）：将前缀 $[0, N_{\text{src}})$ 从源拷贝，并将缺失后缀 $[N_{\text{src}}, N_{\text{dst}})$ 填充为参考姿态（叠加态则填单位元）。

---

### 3.2 三套惯性化与死混合数学公式完整推导

在高频切换场景（如 Motion Matching 每数帧触发切点）下，传统交叉淡入淡出要求同时对 $K$ 棵源子树求值，开销呈指数增长。UE 5.10 提供**三套独立且源码核实的单子树过渡数学模型**：

---

#### 方案一：引擎五次多项式无过冲惯性化（`AnimNode_Inertialization.cpp:110-225`）

**步骤 1：初始标量差值与有向速度投影（`FInertializationPoseDiff::InitFrom`）**

对每根骨骼保存前两帧历史快照 `Prev1`（距当前帧 $\Delta t_1$）与 `Prev2`：
- **平移通道**：设向量差 $\mathbf{T} = \mathbf{t}_{\text{prev1}} - \mathbf{t}_{\text{target}}$，则初始标量位移、单位方向与沿该方向的有限差分速度为：

$$x_0 = \|\mathbf{T}\|_2, \qquad \hat{\mathbf{d}}_T = \frac{\mathbf{T}}{x_0}, \qquad x_{\text{prev}} = (\mathbf{t}_{\text{prev2}} - \mathbf{t}_{\text{target}}) \cdot \hat{\mathbf{d}}_T, \qquad v_0 = \frac{x_0 - x_{\text{prev}}}{\Delta t_1}$$

- **旋转通道**：提取最短弧差值四元数 $Q = q_{\text{prev1}} q_{\text{target}}^{-1} \to (\hat{\mathbf{a}}_R, \theta_0)$（保持 $\theta_0 \ge 0$），并提取前帧差值 $Q_{\text{prev}} = q_{\text{prev2}} q_{\text{target}}^{-1}$ 沿同一轴 $\hat{\mathbf{a}}_R$ 的扭转分量：

$$\theta_{\text{prev}} = Q_{\text{prev}}.\operatorname{GetTwistAngle}(\hat{\mathbf{a}}_R), \qquad v_0 = \frac{\operatorname{UnwindRadians}(\theta_0 - \theta_{\text{prev}})}{\Delta t_1}$$

- **根骨空间自动保护**：若发生父级附着变更则切换为 `WorldSpace`；若组件旋转发生单帧突变 $|q_{\Delta,\text{comp}}.w| < 0.999$（约 $> 5.12^\circ$）则自动切换为 `WorldRotation`，防止瞬转拖影。

**步骤 2：无过冲五次多项式闭合解析解（`CalcInertialFloat`）**

构造五次多项式 $x(t) = A t^5 + B t^4 + C t^3 + D t^2 + v_0 t + x_0$，常量护栏 $\epsilon_t = \texttt{INERTIALIZATION\_TIME\_EPSILON} = 10^{-7}$（编译期断言 $\epsilon_t^5 > \texttt{FLT\_MIN}$ 防下溢）。先规范化符号使 $x_0 \ge 0$，并将远离目标的速度截断：$v_0 \leftarrow \min(v_0, 0)$。要求终点 $t_1$ 满足 $C^2$ 静止条件 $x(t_1) = x'(t_1) = x''(t_1) = 0$：

1. **防穿零过冲时长截断**：若速度曲线 $v(t)$ 在 $t_1$ 处具有四重根 $v(t) = q(t - t_1)^4$，由 $v(0) = v_0$ 与 $\int_0^{t_1} v(t)\,dt = -x_0$ 解得临界时长 $-5x_0 / v_0$。强制截断保证区间 $[0, t_1]$ 内严格单调无拐点：

$$t_1 \leftarrow \min\!\left(t_1,\; -\frac{5 x_0}{v_0}\right) \qquad (v_0 < -10^{-4})$$

2. **最小非负初加速度（终点零急动度 $x'''(t_1) = 0$）**：求解满足 $x'''(t_1) = 0$ 所需的初始加速度并取非负下界：

$$a_0 = \max\!\left(0,\; \frac{-8 t_1 v_0 - 20 x_0}{t_1^2}\right)$$

3. **五次多项式系数与 Horner 形式求值**：

$$A = -\frac{a_0 t_1^2 + 6 t_1 v_0 + 12 x_0}{2 t_1^5}, \qquad B = \frac{3 a_0 t_1^2 + 16 t_1 v_0 + 30 x_0}{2 t_1^4}$$

$$C = -\frac{3 a_0 t_1^2 + 12 t_1 v_0 + 20 x_0}{2 t_1^3}, \qquad D = \frac{a_0}{2}$$

$$x(t) = \left(\left(\left((A t + B) t + C\right) t + D\right) t + v_0\right) t + x_0$$

最后逐骨叠加至目标骨骼：$\mathbf{t} \leftarrow \mathbf{t} + \hat{\mathbf{d}}_T x_T(t)$，$q \leftarrow \operatorname{Quat}(\hat{\mathbf{a}}_R, x_\theta(t)) \cdot q$。

---

#### 方案二：UAF ValueRuntime 三次 Hermite $\mathrm{SO}(3)$ 李代数惯性化（`Inertialize.cpp:116-199`）

针对 `FValueBundle` 中的任意类型属性（浮点、向量、四元数、`FTransform` / `VQSTransform`），`UE::UAF::Transformers::FInertialize` 直接在切空间输出可叠加的残差属性包（`OutputSpace.SetIsAdditive(true)`）。

令归一化进度 $u = \operatorname{clamp}\!\left(\frac{t}{\max(D, \epsilon)},\; 0,\; 1\right)$，标准三次 Hermite 基函数（含持续时间缩放 $D$）满足 $W_0(0)=1, W_0(1)=0, W_0'(0)=W_0'(1)=0$ 及 $W_1(0)=0, W_1'(0)=1, W_1(1)=W_1'(1)=0$：

$$W_0(u) = 2u^3 - 3u^2 + 1, \qquad W_1(u) = \left(u^3 - 2u^2 + u\right) D$$

- **标量与欧氏向量通道（$\mathbb{R}, \mathbb{R}^3$）**：以帧间隔 $\Delta t = \text{PoseDeltaTime}$ 求有限差分速度 $v_s = (x_s - x_{s,\text{prev}})/\Delta t$、$v_t = (x_t - x_{t,\text{prev}})/\Delta t$：

$$\Delta(t) = W_0(u)\,(x_s - x_t) + W_1(u)\,(v_s - v_t)$$

- **$\mathrm{SO}(3)$ 旋转通道（严格在李代数 $\mathfrak{so}(3)$ 线性组合后指数映射回李群）**：取最短弧对数映射 $\log(\cdot) = (\cdot).\text{GetShortestArcWith}(I).\text{ToRotationVector}()$：

$$\boldsymbol{\omega}_s = \frac{\log\!\left(q_s q_{s,\text{prev}}^{-1}\right)}{\Delta t}, \qquad \boldsymbol{\omega}_t = \frac{\log\!\left(q_t q_{t,\text{prev}}^{-1}\right)}{\Delta t}$$

$$\Delta q(t) = \exp\!\left(W_0(u)\,\log\!\left(q_s q_t^{-1}\right) + W_1(u)\,(\boldsymbol{\omega}_s - \boldsymbol{\omega}_t)\right)$$

当缺少历史帧（`PrevSource == nullptr` 或 `PrevTarget == nullptr`）时，自动退化为仅保留 $W_0(u)$ 项的零初速三次平稳过渡。

---

#### 方案三：UAFAnimGraph Dead Blending 指数衰减外推（`DeadBlending.cpp:26-454`）

传统惯性化依赖源与目标之差，若新目标动作在过渡中途发生剧烈姿态反转或急停，会牵引残差产生“反方向拉扯”伪影。`DeadBlending` 完全解耦源与目标：在切换时刻冻结源姿态及其限幅瞬时速度，随后对冻结源姿态做**指数减速惯性滑行外推**，再与实时求值的目标姿态做标准加权融合。

**步骤 1：切换瞬间速度捕获与限幅（`Transition`，L242-302）**

基于切换前最后两帧 `Curr` 与 `Prev`（间隔 $\Delta t$）计算有限差分速度，并受 `FDeadBlendTransitionTaskParameters` 限幅（默认值：平移 $500\text{ cm/s}$、旋转 $360^\circ/\text{s} = 2\pi\text{ rad/s}$、对数缩放 $4.0\text{ s}^{-1}$）：

$$\mathbf{v}_T = \operatorname{clamp\_len}\!\left(\frac{\mathbf{t}_{\text{curr}} - \mathbf{t}_{\text{prev}}}{\Delta t},\; v_{T,\max}\right), \qquad \boldsymbol{\omega}_R = \operatorname{clamp\_len}\!\left(\frac{\log\!\left(q_{\text{curr}} q_{\text{prev}}^{-1}\right)}{\Delta t},\; \omega_{R,\max}\right)$$

$$\mathbf{v}_{\log S} = \operatorname{clamp\_len}\!\left(\frac{\ln(\mathbf{s}_{\text{curr}} \oslash \mathbf{s}_{\text{prev}})}{\Delta t},\; v_{S,\max}\right)$$

**步骤 2：逐轴自适应衰减半衰期拟合（`ComputeDecayHalfLifeFromDiffAndVelocity`，L155-187）**

按源到目标的差值 $\Delta_{\text{src}\to\text{dst}}$ 与源速度 $v_{\text{src}}$ 之比动态拟合每根骨骼每个坐标轴的衰减半衰期 $h$（默认 $h_0 = 1.0\text{ s}, h_{\min} = 0.05\text{ s}, h_{\max} = 1.0\text{ s}$）：

$$h = \operatorname{clamp}\!\left(h_0 \cdot \frac{\Delta_{\text{src}\to\text{dst}}}{\operatorname{clip}_{\ge\epsilon}(v_{\text{src}})},\; h_{\min},\; h_{\max}\right), \qquad c = \frac{\ln 2}{\max(h, \epsilon)}$$

- 若源速度与目标方向**相反**（异号），比值为负，直接钳制为极短半衰期 $h_{\min} = 0.05\text{ s}$ 令其迅速刹停；
- 若源速度与目标方向**同向**且距离尚远，则赋予更长半衰期（上限 $h_{\max} = 1.0\text{ s}$），允许源惯性自然滑向目标；
- 其中 $\operatorname{clip}_{\ge\epsilon}(x)$ 保持原符号同时避免分母趋零（$|x| < 10^{-4}$ 时取 $\pm 10^{-4}$）。

**步骤 3：指数速度衰减闭式积分外推与防翻边融合（`Apply`，L94-146, 361-453）**

假设速度按 $\mathbf{v}(\tau) = \mathbf{v}_0 e^{-c\tau}$ 衰减，对其从 $0$ 到 $t = \text{TimeSinceTransition}$ 精确积分得位移因子 $\frac{1 - e^{-ct}}{c}$（源码中使用快速倒数指数近似 `FMath::InvExpApprox(c * t)` 替代高精度 `exp`）：

$$\mathbf{t}_{\text{ext}}(t) = \mathbf{t}_0 + \frac{\mathbf{v}_T}{c_T} \odot \left(\mathbf{1} - e^{-c_T t}\right)$$

$$q_{\text{ext}}(t) = \exp\!\left(\frac{\boldsymbol{\omega}_R}{c_R} \odot \left(\mathbf{1} - e^{-c_R t}\right)\right) q_0$$

$$\mathbf{s}_{\text{ext}}(t) = \exp\!\left(\frac{\mathbf{v}_{\log S}}{c_S} \odot \left(\mathbf{1} - e^{-c_S t}\right)\right) \odot \mathbf{s}_0$$

最后令源混合权重 $\alpha = 1 - \text{AlphaToBlendOption}(\operatorname{clamp}(t / D, 0, 1))$：
- **平移**：线性插值 $\mathbf{t}_{\text{out}} = \operatorname{Lerp}(\mathbf{t}_{\text{dst}}, \mathbf{t}_{\text{ext}}, \alpha)$；
- **旋转（防半途翻边机制）**：计算差值 $q_{\Delta} = q_{\text{ext}} q_{\text{dst}}^{-1}$，强制与上一帧缓存方向 `BoneRotationDirections[b]` 取最短弧（`EnforceShortestArcWith`）并更新该缓存，再执行 $q_{\text{out}} = \exp(\alpha \log q_\Delta) q_{\text{dst}}$——彻底防止外推姿态越过 $180^\circ$ 对跖面导致骨骼瞬间反转；
- **缩放（`VectorEerp` 指数插值）**：在间距 $\ge \epsilon$ 时采用几何均值插值 $\mathbf{s}_{\text{out}} = \mathbf{s}_{\text{dst}}^{1-\alpha} \odot \mathbf{s}_{\text{ext}}^{\alpha}$，保证乘法缩放空间的匀速性。

#### 三套方案工程对比

| 对比维度 | 五次多项式 (`AnimNode_Inertialization`) | 三次 Hermite (`ValueRuntime::Inertialize`) | 死混合 (`DeadBlending`) |
| :--- | :--- | :--- | :--- |
| **连续性阶次** | $C^2$（终点位置/速度/加速度全为零） | $C^1$（位置与速度连续） | $C^1$（外推轨迹 $C^\infty$，取决于混合曲线） |
| **数学防过冲** | 严格数学证明无穿零过冲（截断 $t_1$ + 非负 $a_0$） | 无内置过冲截断（依赖外部速度限幅或平滑时长） | 源速度单调指数衰减，异向速度 $h_{\min}=0.05\text{ s}$ 急刹 |
| **抗目标突变能力** | 弱（差值绑定切换瞬间目标，若目标急停易拉扯） | 弱（同依赖切点源-目标相对速度差） | **极强**（源外推独立于目标演化，不拖累目标） |
| **历史状态内存** | 需每帧持续维护 `Prev1`/`Prev2` 全骨快照 | 需调用方传入 `PrevSource/Target` 与 `CurrSource/Target` | 仅在活跃帧记录最近 2 帧，切点后只存 1 份 `FDeadBlendingState` |
| **SIMD / ISPC** | 标量循环 | 模板类型分发 | 原生 **ISPC SIMD**（`AnimNextDeadBlendingTransition/Apply`） |

---

## 4. 运行逻辑与执行流

### 4.1 `FAnimNextModuleInstance` 初始化与运行状态机

`FAnimNextModuleInstance`（`AnimNextModuleInstance.h:410-462`）通过严格校验的 `TransitionToInitState` 与 `TransitionToRunState` 管理完整生命周期，支持 `EAnimNextModuleInitMethod::{None, InitializeAndPause, InitializeAndPauseInEditor, InitializeAndRun}`：

```mermaid
stateDiagram-v2
    [*] --> NotInitialized
    NotInitialized --> CreatingTasks: Initialize(FactoryParams)
    CreatingTasks --> BindingTasks: 分配 FModuleEventTickFunction 数组
    BindingTasks --> SetupVariables: 绑定 TickGroup 与 External/System 依赖
    SetupVariables --> PendingInitializeEvent: RegisterInputProviders 与初始化内部变量容器
    PendingInitializeEvent --> FirstUpdate: 首个用户事件触发 Initialize(ClockDeltaTime)
    FirstUpdate --> Initialized: 末个用户事件 EndTick 完成
    Initialized --> Initialized: 常规帧 Tick (Running)
    Initialized --> Paused: SetEnabled(false) 或 InitializeAndPause
    Paused --> Initialized: SetEnabled(true)
```

### 4.2 单帧 GT → WT 跨线程执行流水线与双阶段求值流

在每个渲染帧中，`UUAFSystem` 编译生成的事件图按 `(EScriptEventPhase, TickGroup, SortOrder)` 顺序链接：
1. **GT 绑定快照（`FRigUnit_AnimNextExecuteBindings_GT`）**：`Phase = PreExecute`, `SortOrder = 0`, `IsGameThreadTask = true`。安全读取 `AActor` / `UActorComponent` 属性并写入 RigVM 外部变量内存及 `InputVariableContext`。
2. **WT 事件派发（`FModuleEventTickFunction::ExecuteTick` / `Run`，`ModuleTickFunction.cpp:134-265`）**：在 `bRunOnAnyThread = true` 工作线程（或由 `TaskSyncManager` 聚合的 `BatchedWorkHandle`）执行：
   - 记录 `ExecutingTickGroup`，若 `bFirstUserEvent` 为真则向宿主 `IClockProvider` 询问缩放后的统一帧时钟 `ClockDeltaTime`；
   - 排空 `PreExecuteTasks` 队列并调用 `ApplyPendingTransforms()`；
   - `bFirstUserEvent` 内联运行 `ExecuteBindings_WT`（`IsTask = false, SortOrder = 1`），若处于 `PendingInitializeEvent` 则执行 `Initialize` 事件，随后触发模块组件 `BeginExecution`；
   - 派发 `InputEventList` 触发 Trait 事件，广播 `OnPreModuleEvent`，执行当前事件 RigVM 字节码（如 `PrePhysics` / `PostPhysics`）；
   - 在 RigVM 节点内部调用 `RunAnimationGraph` 触发 **Update → Evaluate → VM Execute** 三步：
     - **Step A (`IUpdate`)**：携带 `FUpdateTraversalContext` 向下遍历 `FTraitStack`，推进时钟/状态机/PoseSearch，自动裁剪零权重子树；
     - **Step B (`IEvaluate`)**：携带 `FEvaluateTraversalContext` 后序遍历活跃子树，将各节点 `FAnimNextEvaluationTask` 追加至不可变 `FEvaluationProgram`；
     - **Step C (`FEvaluationProgram::Execute(VM)`)**：线性回放指令序列，在 `KEYFRAME_STACK_NAME` 上逐层合成 `FLODPose` / 曲线 / 属性；
   - 排空 `PostExecuteTasks`；若 `bLastUserEvent` 为真则执行 `EndTick`（衰减事件生命周期、执行线程安全 ActionEvent、发布 `OutputVariableContext->Publish()`、将非线程安全主线程动作聚合进 `PostExecuteGameThreadTaskList` 并经 `DontCompleteUntil` 挂接至完成事件）。

```mermaid
flowchart TD
    GT_BIND["GT: ExecuteBindings_GT (Phase=PreExecute, SortOrder=0, IsGameThreadTask=true)"] --> TS["TaskSyncManager / TickGraph Prerequisite 屏障"]
    TS --> WT_FIRST["WT 首用户事件: UpdateClockDeltaTime + PreExecuteTasks + ApplyPendingTransforms"]
    WT_FIRST --> WT_BIND["WT 内联: ExecuteBindings_WT (SortOrder=1, IsTask=false) + 按需 Initialize + BeginExecution"]
    WT_BIND --> RUN_EV["WT: RaiseTraitEvents(Input) + RunScriptEvent (PrePhysics / PostPhysics RigVM)"]
    RUN_EV --> UPD["Phase 1: IUpdate 树遍历 (推进时钟 / StateTree / PoseSearch / 裁剪零权重分支)"]
    UPD --> EVAL["Phase 2: IEvaluate 后序遍历 (AppendTask 组装不可变 FEvaluationProgram)"]
    EVAL --> VM["Phase 3: FEvaluationVM 线性执行栈字节码 (PushPose / Blend / DeadBlending / ControlRig)"]
    VM --> END_TICK["WT 末用户事件 EndTick: 衰减事件 + OutputVariableContext.Publish()"]
    END_TICK --> GT_POST["GT 聚合回传: PostExecuteGameThreadTaskList + 非线程安全 ActionEvent + 渲染蒙皮提交"]
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖表（核实自 `[UE5.10]`）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames`（Runtime） | 编辑器 / 动态模块 |
| :--- | :--- | :--- | :--- |
| **`UAF`** | `Core`, `CoreUObject`, `GameplayTags`, `RigVM`, `Engine`, `RenderCore`, `HierarchyTableRuntime`, `HierarchyTableAnimationRuntime`, `RewindDebuggerRuntimeInterface`, `PropertyBindingUtils` | `AssetRegistry`, `UniversalObjectLocator`, `TraceLog`, `LiveCoding` | `RigVMDeveloper`, `ToolMenus`, `Slate`, `SlateCore`, `UnrealEd`；动态加载 `UAFUncookedOnly` |
| **`UAFAnimGraph`** | `Core`, `CoreUObject`, `RigVM`, `Engine`, `UAF`, `HierarchyTableRuntime`, `HierarchyTableAnimationRuntime`, `TraceLog` | `AssetRegistry` | `UnrealEd`, `RigVMDeveloper` |
| **`UAFAnimNode`** | `UAF`, `GameplayTags` | `Core`, `CoreUObject`, `RigVM`, `ControlRig`, `Engine`, `UAFAnimGraph`, `TraceLog` | `UAFUncookedOnly`, `UAFEditor`, `WorkspaceEditor` |

### 5.2 上下游生产者与消费者契约

- **上游生产者**：
  - `AActor` / `UUAFComponent` / 游戏玩法系统（GT）：通过 `ExecuteBindings_GT`、`SetInputVariable` 或 `QueueInputTraitEvent` 注入外部输入状态；
  - `Mover` / `ChaosMover` / `MoverAnimNext`（[Mover 手册](./mover.md)）：通过 `FRigVMTrait_ModuleEventDependency_MoverComponentTickFunctions` 锚定 Tick 相位，或在 PT 内联调用 `RunGraphStepOnce` 驱动确定性根运动；
  - `UPoseSearchInteractionSubsystem`（[PoseSearch 手册](./pose-search.md)）：通过 `FAnimNextInteractionIslandDependency` 确保多角色岛先于参演角色 `PrePhysics` 完成。
- **下游消费者**：
  - `UAFChooser` / `UAFStateTree` / `UAFPoseSearch` / `UAFWarping` / `UAFControlRig`：以 `FTrait`、`FUAFAnimNode` 或 `FAnimNextEvaluationTask` 插件形态挂载至 `UAFAnimGraph` / `UAFAnimNode` 管线；
  - `USkeletalMeshComponent` / `RenderCore`（RT）：经 `RigUnit_AnimNextWriteSkeletalMeshComponentPose` 与 `SkinnedMeshComponentExtensions` 将最终 `FLODPose` 转换为组件空间矩阵推向渲染线程（支持延迟到帧末批量刷新）；
  - `ChaosCloth` / `ChaosFlesh` / `MLDeformer`：消费求值后的局部骨骼旋转与组件空间变换执行次级物理与神经蒙皮。

### 5.3 跨线程与同步原语边界

| 同步边界 | 载体与同步原语 | 线程安全铁律 |
| :--- | :--- | :--- |
| **GT → WT（输入变量与 UObject 绑定）** | `FUAFInputVariableContext`、`FRigUnit_AnimNextExecuteBindings_GT` 依赖边 | 一切 `UObject` / `UOL` 解引用必须收敛于 `ExecuteBindings_GT`；WT 期间禁止直接访问 `UObject*`（注释明示 `GetHostObject()` 非线程安全） |
| **任意线程 → WT（外部任务与事件注入）** | `PreExecuteTasks` / `PostExecuteTasks`（`TMpscQueue` / `TTransactionallySafeSpscQueue`）、`EventListLock`（`FTransactionallySafeRWLock`） | 外部写入必须通过无锁入队或读写锁保护；`TPendingValue<FTransform>` 延迟到事件起始 `ApplyPendingTransforms()` 应用 |
| **WT 跨系统顺序同步** | `FModuleEventTickFunction::AddSystemTickDependency`（双向记录 `SystemPrerequisites`/`SystemSubsequents`） | 实例销毁时双向自动解绑，避免悬挂 `FTickPrerequisite`；并发越界由 `UE_MT_DECLARE_TS_RW_ACCESS_DETECTOR(RigVMAccessDetector)` 捕获 |
| **WT → GT（主线程回调与输出变量发布）** | `OutputVariableContext->Publish()`、`PostExecuteGameThreadTaskList` + `GetCompletionHandle()->DontCompleteUntil()` | 输出变量在 `EndTick` 原子发布快照供外部共享锁只读；所有需回主线程的 Notify/Action 聚合为单次 GT Task 并在 Tick 完成事件前收口 |

### 5.4 `NewRustEngine` 对应模块对照

本模块对应本引擎的 [`engine-uaf`](../../modules/engine-uaf.md) Crate：
- NRE 已独立实现 `abstract_skeleton`（128-bit FNV-1a 标签/集合 + 多 LOD `AttributeSchema`）、`module`（`ExecuteBindings_GT/WT` 线性化 + 三缓冲 `ModuleVariableContainer` + 跨 Actor 拓扑波次 `schedule_module_waves`）、`program`（`EvaluationGraph` + 线程局部字节码 `EvaluationVm`）以及 Cubic Hermite 惯性化与指数衰减 Dead Blending；
- 与 UE 5.10 的主要结构差异在于：NRE 尚未引入基于五次多项式无过冲 $C^2$ 解析解的惯性器与 `TaskSyncManager` 级联式批量回主线程收尾队列。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 关键 CVar 与默认值（源码核实）

| CVar 名称 | 默认值 | 源码位置（`[UE5.10]`） | 作用说明 |
| :--- | :--- | :--- | :--- |
| `a.AnimNext.GameThreadEventBatchMode` | `1` (`ModuleBatching`) | `UAF/Private/Module/ModuleTickFunction.cpp:34` | GT 事件批处理模式：`0` 无批处理、`1` 简单事件队列、`2` `TaskSyncManager` 批处理 |
| `a.AnimNext.UseDeferredRenderDataUpdate` | （全局开关） | `UAF/Private/Component/SkinnedMeshComponentExtensions.cpp:17` | 是否将骨骼渲染数据刷新延迟至帧末集中提交 |
| `a.AnimNext.GCCleanupTimeBudget` | `0.0001f` s (`100 us`) | `UAF/Private/UAFDataRegistry.cpp:36` | GC 后 UAF 数据注册表内存回收的单帧时间预算 |
| `a.AnimNext.EnableSyncLog` | `true` | `UAFAnimGraph/Private/Graph/SyncGroup_GraphInstanceComponent.cpp:140` | 开关同步组调试日志 |
| `a.AnimNext.SyncGroupMode` | `0` (`Auto Sync`) | `UAFAnimGraph/Private/Graph/SyncGroup_GraphInstanceComponent.cpp:146` | 同步组跟随者模式：`0` Auto、`1` Time Sync、`2` No Sync |
| `a.AnimNextForceAnimBP` | `0` | `UAFAnimGraph/Private/Graph/AnimGraph/AnimNode_AnimNextGraph.cpp:25` | 非零时强制绕过 UAF 图、直通传统 AnimBP 输入姿态 |
| `a.AnimNode.Inertialization.Enable` | `1` | `Engine/Private/Animation/AnimNode_Inertialization.cpp:24` | 全局启用/禁用五次多项式惯性化节点 |
| `a.AnimNode.Inertialization.IgnoreVelocity` | `0` | `Engine/Private/Animation/AnimNode_Inertialization.cpp:25` | 忽略初速度（退化为五次位置差值混合） |
| `a.AnimNode.Inertialization.IgnoreDeficit` | `0` | `Engine/Private/Animation/AnimNode_Inertialization.cpp:26` | 忽略中断导致的惯性化时间赤字补偿 |

### 6.2 关键编译宏与常量

- **`UE_ANIM_NEXT_DEAD_BLENDING_ISPC`**（默认等于 `INTEL_ISPC`）：启用 `DeadBlending.ispc` SIMD 向量化内核执行 `AnimNextDeadBlendingTransition` 与 `AnimNextDeadBlendingApply`。
- **`UE_AUTORTFM`**：决定 `FModuleEventTickFunction` 任务队列在 `TTransactionallySafeSpscQueue` 与 `TMpscQueue` 间切换。
- **`UE_ENABLE_POSE_DEBUG_FILL`**（`LODPose.h:14`，默认 `0`）：设为 `1` 时将未初始化姿态缓冲区填充为 `0xCDCDCDCD` 以便排查未写骨骼。
- **`UAF_TRACE_ENABLED`**：控制 `TRACE_UAF_MODULE` 与 Rewind Debugger 的求值程序追踪输出。
- **核心数值常量**：`MAXIMUM_NODE_SHARED_DATA_SIZE = 65536`、`MAXIMUM_NODE_INSTANCE_DATA_SIZE = 65536`、`INERTIALIZATION_TIME_EPSILON = 1.0e-7f`、`DeadBlending` 默认 `DefaultBlendDuration = 0.25f`、`ExtrapolationHalfLife = 1.0f`、`ExtrapolationHalfLifeMin = 0.05f`、`ExtrapolationHalfLifeMax = 1.0f`、`MaximumTranslationVelocity = 500.0f` cm/s、`MaximumRotationVelocity = 360.0f` deg/s、`MaximumScaleVelocity = 4.0f`。

### 6.3 源码核实索引

- `[UE5.10] Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Internal/Module/AnimNextModuleInstance.h`（L74-478）
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Internal/Module/ModuleTickFunction.h` & `Private/Module/ModuleTickFunction.cpp`（L29-265）
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Internal/Module/RigUnit_AnimNextModuleEvents.h`（L17-184）
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Public/ReferencePose.h` & `LODPose.h`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Public/UAF/AbstractSkeleton/{AbstractSkeletonLabelBinding.h, AbstractSkeletonSetBinding.h}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Private/UAF/ValueRuntime/Transformers/Inertialize.cpp`（L14-250）
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFAnimGraph/Source/UAFAnimGraph/Public/TraitCore/{Trait.h, NodeTemplate.h, NodeDescription.h, NodeInstance.h, ExecutionContext.h}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFAnimGraph/Source/UAFAnimGraph/Public/EvaluationVM/{EvaluationProgram.h, EvaluationVM.h}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFAnimGraph/Source/UAFAnimGraph/Private/EvaluationVM/Tasks/DeadBlending.cpp` & `Private/Traits/InertializationDeadBlend.h`
- `[UE5.10] Engine/Source/Runtime/Engine/Private/Animation/AnimNode_Inertialization.cpp`（L24-228）
