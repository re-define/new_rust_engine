# `Chooser`, `StateTree` & `MotionWarping` — 数据驱动资产选择、层次状态树与几何根运动扭曲

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [UAF 核心运行时](./uaf-runtime.md) · [PoseSearch](./pose-search.md) · [NRE 对标：`engine-uaf`](../../modules/engine-uaf.md)

---

## 1. 模块定位与核心职责

在 UE 5.10 / 6.0 的数据驱动动画决策与精确动作落点体系中，`Chooser`、`StateTree` 与 `MotionWarping`（连同其 UAF 集成插件 `UAFChooser`、`UAFStateTree`、`UAFWarping`）分别承担**表格化上下文筛选、高层行为与状态编排、几何根运动实时重塑**三大正交职责，共同构成位于 `Mover` 与 `PoseSearch`/`UAF Runtime` 之间的核心逻辑控制层：

1. **`Chooser` & `ProxyTable`（`[UE5.10] Engine/Plugins/Chooser/` + `UAFChooser`）**：面向动画师的声明式多维决策表。根据布尔、枚举、浮点区间/环形距离、GameplayTag 等列条件零堆分配筛选行，支持按列代价排序、防重复随机抽样、输出参数回写、递归嵌套子表，以及经由 `UProxyTable` 的 `FGuid` 资产间接层（一套逻辑表无损切换多角色资产库）。
2. **`StateTree`（`[UE5.10] Engine/Plugins/Runtime/StateTree/` + `UAFStateTree`）**：融合层次有限状态机（HFSM）、行为树树形选子与效用 AI（Utility AI）的编译型扁平状态执行引擎。运行时彻底摆脱节点指针跳转，所有状态、转换、条件与任务均编译为紧凑扁平切片数组；在 UAF 中通过内存基址逆偏移技巧实现与 RigVM 外部变量的**零拷贝属性绑定**。
3. **`MotionWarping` & `UAFWarping`（`[UE5.10] Engine/Plugins/Animation/MotionWarping/` + `UAFWarping`）**：在不破坏原动作发力曲线与脚步节奏的前提下，通过正交同步空间仿射切变（`SkewWarp`）、60 Hz 按位移占比分摊（`AdjustmentBlendWarp`）、对齐骨误差衰减（`UAFAlignWarp`）以及 30 Hz 双锚点整段未来轨迹重规划（`UAFPlannedAlignmentWarp`），将角色根运动或指定肢体骨骼精确贴合动态世界目标。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` 本地源码）

```text
Engine/Plugins/Chooser/Source/
├── Chooser/
│   ├── Chooser.Build.cs
│   ├── Public/
│   │   ├── Chooser.h / ChooserIndexArray.h             # UChooserTable、FChooserIndexArray
│   │   ├── IChooserColumn.h / IObjectChooser.h         # 列求值与结果多选抽象接口
│   │   ├── BoolColumn.h / EnumColumn.h / MultiEnumColumn.h / NameColumn.h
│   │   ├── FloatRangeColumn.h / FloatDistanceColumn.h  # 区间过滤与线性/环形距离计费列
│   │   ├── GameplayTagColumn.h / GameplayTagQueryColumn.h
│   │   ├── RandomizeColumn.h                           # 等价代价子集加权防重复抽样列
│   │   └── Output{Bool,Enum,Float,GameplayTag,Name,Object,Struct}Column.h
│   └── Private/{Chooser.cpp, FloatDistanceColumn.cpp, RandomizeColumn.cpp, ChooserPropertyAccess.cpp}
└── ProxyTable/
    ├── ProxyTable.Build.cs
    └── Public/{ProxyAsset.h, ProxyTable.h}             # UProxyTable (Keys:FGuid -> FRuntimeProxyValue)

Engine/Plugins/Runtime/StateTree/Source/StateTreeModule/
├── StateTreeModule.Build.cs
├── Public/
│   ├── StateTree.h                                     # UStateTree 资产与编译后扁平数组
│   ├── StateTreeTypes.h                                # FCompactStateTreeState、FCompactStateTransition、FStateTreeRandomTimeDuration
│   ├── StateTreeExecutionContext.h                     # FStateTreeExecutionContext 4 阶段 Tick API
│   ├── StateTreePropertyBindings.h                     # 编译期批量属性拷贝描述
│   └── {StateTreeTaskBase.h, StateTreeEvaluatorBase.h, StateTreeConditionBase.h, StateTreeConsiderationBase.h}
└── Private/{StateTree.cpp, StateTreeExecutionContext.cpp}

Engine/Plugins/Animation/MotionWarping/Source/MotionWarping/
├── MotionWarping.Build.cs
├── Public/{MotionWarpingComponent.h, RootMotionModifier.h, RootMotionModifier_SkewWarp.h, RootMotionModifier_AdjustmentBlendWarp.h}
└── Private/{MotionWarpingComponent.cpp, RootMotionModifier.cpp, RootMotionModifier_SkewWarp.cpp, RootMotionModifier_AdjustmentBlendWarp.cpp}

Engine/Plugins/Experimental/UAF/
├── UAFChooser/Source/UAFChooser/                       # ChooserPlayerTrait、UAFChooserPlayerNode、UAFProxyPlayerNode、RigUnit_EvaluateChooser
├── UAFStateTree/Source/UAFStateTree/                   # AnimStateTreeTrait (零拷贝绑定)、16 个 UAF 条件与动画任务
└── UAFWarping/Source/UAFWarping/                       # OffsetRootBoneTrait、SteeringTrait、StrafeWarpingTrait、UAFAlignWarpAnimNode、UAFPlannedAlignmentWarpAnimNode
```

### 2.2 关键数据结构与紧凑位布局

#### 1. `Chooser` 零堆分配栈内存布局与 `UProxyTable` 间接表

| 结构 | 内存 / 字段布局 | 工程作用 |
| :--- | :--- | :--- |
| **`EvaluateChooser` 栈帧布局** (`Chooser.cpp:760-830`) | `Indices1` / `Indices2`（`FChooserIndexArray`，`FMemory_Alloca` 栈分配乒乓缓冲）+ `ScratchArea`（`FMemory_Alloca_Aligned(..., 16)`，按 16 字节对齐汇总所有列临时缓冲） | 全程零 `FMemory::Malloc`，每列通过 `Column.GetScratchAreaSize()` 声明栈上暂存区 |
| **`FChooserIndexArray::FIndexData`** | `{ uint32 Index; float Cost; }`（8 B） | 记录存活行号与累计代价，过滤结束且 `HasCosts()` 时原位 `Algo::Sort` |
| **`FRandomizationState`** (`RandomizeColumn.cpp:22-60`) | `TArray<int32> RecentlySelectedRows`（定长环形缓冲，长度匹配 `RepeatProbabilityMultipliers`）+ `int32 LastSelectedRow` | 按年龄索引 `(LastSelectedRow - Idx + N) % N` 查表惩罚近选行 |
| **`UProxyTable`** (`ProxyTable.h:87-117`) | `TArray<FGuid> Keys` + `TArray<FRuntimeProxyValue> RuntimeValues`（含 `ProxyAsset`、`FInstancedStruct Value`、`TArray<FProxyStructOutput> OutputStructData`） | 编译/加载期展平 `InheritEntriesFrom` 继承链，运行时通过 `FGuid` 映射到具体资产并输出伴随结构参数 |

#### 2. `UStateTree` 编译后扁平状态与转换位布局（`StateTreeTypes.h:583-1030`）

| 结构 | 核心紧凑字段与位域 | 工程意义 |
| :--- | :--- | :--- |
| **`FCompactStateTreeState`** | **扁平切片索引**：`Parent` (`FStateTreeStateHandle`)、`ChildrenBegin/End` (`uint16`)、`EnterConditionsBegin` (`uint16` + `Num:uint8`)、`UtilityConsiderationsBegin` (`uint16` + `Num:uint8`)、`TransitionsBegin` (`uint16` + `Num:uint8`)、`TasksBegin` (`uint16` + `Num:uint8`)；**完成位掩码**：`uint32 CompletionTasksMask` + `BufferIndex/BitsOffset/NumberOfBits` (`uint8`)；**14+ 个 1-bit 睡眠/唤醒剪枝标志位**：`bHasTickTasks`, `bHasTickTasksOnlyOnEvents`, `bCachedRequestTick`, `bHasTickTriggerTransitions`, `bHasEventTriggerTransitions`, `bHasDelegateTriggerTransitions`, `bHasCompleted/Succeeded/FailedTriggerTransitions` 等 | 整棵层级树被拍平进单一连续数组 `TArray<FCompactStateTreeState>`；兄弟跳转直接取 `GetNextSibling() == ChildrenEnd`；每帧靠位标志 $O(1)$ 跳过无需 Tick 的静态状态 |
| **`FCompactStateTransition`** | `RequiredEvent` (`FCompactEventDesc`)、`RequiredDelegateDispatcher`、`ConditionsBegin` (`uint16` + `ConditionsNum:uint8`)、目标 `FStateTreeStateHandle State`、`Delay` (`FStateTreeRandomTimeDuration`)、`Trigger`、`Priority`、`Fallback`、`ChangeTypeTargetStateRule`；2 个 1-bit 标志 `bTransitionEnabled : 1`、`bConsumeEventOnSelect : 1` | 支持事件/委托/完成/Tick 四类触发与延迟计时器，紧凑编码避免分支散落 |
| **`FStateTreeRandomTimeDuration`** | `uint16 Duration` + `uint16 RandomVariance`（定点数缩放因子 `Scale = 100.0f`，精度 $0.01\text{ s}$，范围 $0 \sim 655.35\text{ s}$） | 以 4 字节替代 8 字节双浮点，节省状态转换表缓存带宽 |

---

## 3. 核心算法原理与数学公式

### 3.1 `Chooser` 列过滤管道、环形距离与等价子集随机化

1. **多列串行乒乓过滤（`UChooserTable::EvaluateChooser`，`Chooser.cpp:761-958`）**：
   设初始启用行数为 $R$，列数为 $C$。逐列执行 `Swap(IndicesIn, IndicesOut)` 与 `Column.Filter(Context, *IndicesIn, *IndicesOut, Scratch)`：
   - **布尔/枚举/标签/区间列**（`FBoolColumn`, `FEnumColumn`, `FFloatRangeColumn`, `FGameplayTagColumn`）：执行硬过滤，$O(|S_c|)$ 剔除不匹配行；
   - **`FFloatDistanceColumn`（线性与环形周期距离，`FloatDistanceColumn.cpp:96-160`）**：对输入值 $x$ 与第 $i$ 行参考值 $r_i$，普通线性距离与周期区间 $[\text{Min}, \text{Max}]$（如 $[-180^\circ, 180^\circ]$ 偏航角）上的环形包裹距离分别为：

$$d_{\text{lin}} = |x - r_i|, \qquad x_{\text{wrap}} = \operatorname{Wrap}(x, \text{Min}, \text{Max})$$

$$d_{\text{wrap}} = \min\!\Bigl(|x_{\text{wrap}} - r_i|,\; (\text{Max} - \text{Min}) - |x_{\text{wrap}} - r_i|\Bigr)$$

   当 `bFilterOverMaxDistance` 为真且 $d > D_{\max}$ 时淘汰该行；否则累加裁剪后的归一化代价：

$$C_i \mathrel{+}= \text{CostMultiplier} \cdot \min\!\left(\frac{d}{D_{\max}},\; 1.0\right)$$

2. **`FRandomizeColumn` 等价最优子集与近选衰减抽样（`RandomizeColumn.cpp:22-155`）**：
   - 若上游列产生了代价（`IndexListIn.HasCosts()`），先遍历找出最小代价 $C_{\min}$，仅保留满足 $|C_i - C_{\min}| \le \epsilon_{\text{eq}}$（`EqualCostThreshold`）的近最优等价子集 $\mathcal{E}$；若 $|\mathcal{E}| = 1$ 直接确定性返回唯一最优行。
   - 对每个候选行 $i \in \mathcal{E}$，检查环形历史 `RecentlySelectedRows` 是否命中；若在年龄 $a = (\text{Last} - \text{pos} + L) \bmod L$ 处命中，则有效权重乘以历史惩罚系数 $m(a) = \text{RepeatProbabilityMultipliers}[a]$（否则 $m = 1$）：

$$w_i^{\text{eff}} = w_i \cdot m(\text{age}(i)), \qquad P(i) = \frac{w_i^{\text{eff}}}{\sum_{j \in \mathcal{E}} w_j^{\text{eff}}}$$

   若总权重 $\sum w_j^{\text{eff}} < \epsilon$，自动注入均匀权重 $1 / |\mathcal{E}|$ 防止除零死锁。最终在 `SetOutputs` 阶段写回 `FOutputFloatColumn` 等输出列并更新环形历史。整体时间复杂度为 $O(C \cdot R + K \log K)$（$K$ 为最终存活行数，仅当 $K > 1$ 且含代价时排序）。

---

### 3.2 `StateTree` 效用表达式求解与 UAF 零拷贝指针重映射

1. **栈式效用表达式求值（`FStateTreeExecutionContext::EvaluateUtilityWithValidation`）**：
   每个状态的 `UtilityConsiderations` 是一组带括号深度与布尔/代数运算符的 `FStateTreeConsiderationBase`，每个节点返回归一化分数 $s_k \in [0, 1]$。StateTree 在零堆分配栈上按运算符归约，再乘以状态基础权重 `State.Weight`：

$$\operatorname{And}(a, b) = \min(a, b), \qquad \operatorname{Or}(a, b) = \max(a, b), \qquad \operatorname{Multiply}(a, b) = a \cdot b, \qquad U(S) = w_S \cdot \operatorname{EvalExpr}(s_1, \dots, s_m)$$

   5 种选子策略（`EStateTreeStateSelectionBehavior`）：`TrySelectChildrenInOrder`、`TrySelectChildrenAtRandom`、`TrySelectChildrenWithHighestUtility`（取 $\arg\max U(S)$）、`TrySelectChildrenAtRandomWeightedByUtility`（按 $U(S) / \sum U$ 轮盘赌）以及 `TryFollowTransitions`，均原生穿透 `Linked` 状态与 `LinkedAsset` 子树。

2. **`UAFStateTree` 零拷贝外部参数绑定（`AnimStateTreeTrait.cpp:119-180`）**：
   传统 StateTree 每帧需通过属性拷贝批次将外部参数逐字段复制到实例内存。`FStateTreeTrait::OnBecomeRelevant` 校验 RigVM 外部变量布局与 `StateTree->GetDefaultParameters()` 一致后，记录每个顶层属性在 `FPropertyBagStruct` 中的内部偏移 $\text{StartPropertyOffsets}[k]$。对每一条指向 `EStateTreeDataSourceType::ExternalGlobalParameterData` 的绑定 `Copy`，依据其 `SourceIndirection.Offset` 定位所属变量下标 $k$，将虚拟基址指针反向减去该偏移：

$$\text{BasePtr}_k = \text{ExtendedExecuteContext.ExternalVariableRuntimeData}[k].\text{Memory} - \text{StartPropertyOffsets}[k]$$

   当 StateTree 运行时以常规偏移寻址 `BasePtr_k + RequiredOffset` 读取（或写入结构体子字段）时，偏移量精确抵消，直接命中 RigVM 的实时内存槽位——实现**零拷贝、零每帧同步开销**的内存共享！

---

### 3.3 `MotionWarping` 与 `UAFWarping` 四大几何扭曲算法

#### 1. `SkewWarp` 正交同步空间仿射切变矩阵（`RootMotionModifier_SkewWarp.cpp:33-210`）

设当前剩余窗口动画总根位移为 $\Delta\mathbf{p}_{\text{total}}$、本帧原始根位移为 $\Delta\mathbf{p}$、期望剩余世界总位移为 $\Delta\mathbf{p}_{\text{world}}$（扣除窗口结束后的剩余根运动 `RootMotionRemainingAfterNotify`）。

- **Step 1：构造防奇异正交同步基 $\mathbf{M}_{\text{sync}}$**：以 $+X = \hat{\mathbf{r}} = \operatorname{normalize}(\Delta\mathbf{p}_{\text{total}})$ 为主轴，在当前旋转的 $X/Y/Z$ 轴中挑选与 $\hat{\mathbf{r}}$ 夹角最大的正交参考轴调用 `FRotationMatrix::MakeFromXZ` 构造同步空间，将三者变换至同步空间得 $\Delta\mathbf{p}_{\text{sync}}, \Delta\mathbf{p}_{\text{world,sync}}, \Delta\mathbf{p}_{\text{total,sync}}$。
- **Step 2：求解主轴缩放与双平面剪切角**：记单位向量 $\hat{\mathbf{u}} = \operatorname{normalize}(\Delta\mathbf{p}_{\text{world,sync}})$、$\hat{\mathbf{r}}_s = \operatorname{normalize}(\Delta\mathbf{p}_{\text{total,sync}})$，分别投影到 $XY$ 平面与 $XZ$ 平面求有符号偏航切变角 $\theta_Z$ 与俯仰切变角 $\theta_Y$：

$$\theta_Z = \operatorname{sgn}(\hat{u}_{XY,y})\,\arccos\!\left(\hat{\mathbf{u}}_{XY}\cdot\hat{\mathbf{r}}_{s,XY}\right), \qquad \theta_Y = \operatorname{sgn}(\hat{u}_{XZ,z})\,\arccos\!\left(\hat{\mathbf{u}}_{XZ}\cdot\hat{\mathbf{r}}_{s,XZ}\right)$$

$$s_X = \frac{\Delta\mathbf{p}_{\text{world,sync}} \cdot \hat{\mathbf{r}}_s}{\|\Delta\mathbf{p}_{\text{total,sync}}\|_2}$$

- **Step 3：行向量仿射切变矩阵（$\mathbf{v}' = \mathbf{v}\,\mathbf{M}_{\text{skew}}$）**：先沿主轴缩放 $s_X$，再依次沿 $Y$ 与 $Z$ 施加剪切变换，随后逆变换回世界/网格空间：

$$\mathbf{M}_{\text{skew}} = \begin{pmatrix} s_X & 0 & 0 \\ 0 & 1 & 0 \\ 0 & 0 & 1 \end{pmatrix} \begin{pmatrix} 1 & \tan\theta_Z & 0 \\ 0 & 1 & 0 \\ 0 & 0 & 1 \end{pmatrix} \begin{pmatrix} 1 & 0 & \tan\theta_Y \\ 0 & 1 & 0 \\ 0 & 0 & 1 \end{pmatrix}$$

  - **边界回退与限速**：当 $s_X = 0$（目标方向与原始总位移正交）时，将按模长比例 $\|\Delta\mathbf{p}_{\text{world,sync}}\| / \|\Delta\mathbf{p}_{\text{total,sync}}\|$ 缩放后的本帧步长直接投影到目标方向 $\hat{\mathbf{u}}$；总窗口位移低于阈值 `RootMotionThreshold = 2e-4` 时退化为直接 `Lerp` 注入；配置 `MaxSpeedClampRatio > 0` 时对输出位移模长按动画原速倍率限幅。
- **Step 4：旋转扭曲与条件步进缓动（`RootMotionModifier.cpp:638-774`）**：支持 `Scale`（按比例缩放 Yaw/Pitch 并受 `WarpMaxRotationRate * Dt` 钳制）、`Slerp`、`SlerpWithClampedRate` 与 `ConstantRate`。若通过单调缓动曲线 $e(t) \in [0, 1]$ 注入残余旋转误差，为保证累计乘积精确收敛至目标，单帧增量球面插值系数采用**条件进度比**：

$$\alpha_{\text{step}} = \frac{e(t_1) - e(t_0)}{1 - e(t_0)}$$

#### 2. `AdjustmentBlendWarp` 按帧位移占比误差分摊（`RootMotionModifier_AdjustmentBlendWarp.cpp`）

以 60 Hz 预采样窗口内根骨与 `IKBones` 逐帧位移 $\Delta_{k,\text{axis}}$，将总误差按各轴原始发力占比分摊至每一帧（静止轴退化为线性进度 $\alpha$），消除原地蓄力帧的滑步伪影：

$$\Delta \mathbf{e}_{k,\text{axis}} = \mathbf{e}_{\text{total,axis}} \cdot \frac{\Delta_{k,\text{axis}}}{\sum_m \Delta_{m,\text{axis}}}$$

#### 3. UAF `AlignWarp` 与 30 Hz 双锚点 `PlannedAlignmentWarp`（`UAFAlignWarpAnimNode.cpp`, `UAFPlannedAlignmentWarpAnimNode.cpp`）

- **`FUAFAlignWarpAnimNode`**：经 `UAFPoseAttributeRequest` 向源动画请求窗口末尾对齐骨位姿 $B_{\text{end}}$（无对齐骨则回退剩余根运动），反推期望根终点 $T_{\text{wanted}} = B_{\text{end}}^{-1} T_{\text{align}}$；首帧锁存初始误差 $E_0 = T_{\text{root}} T_{\text{wanted}}^{-1}$，随缓动进度将误差向单位元衰减 $E(\alpha) = \operatorname{Blend}(E_0, I, \alpha)$，输出单帧根运动 $(E(\alpha) T_{\text{wanted}}) T_{\text{root}}^{-1}$。
- **`FUAFPlannedAlignmentWarpAnimNode`（双锚点未来轨迹重规划）**：
  1. 以固定步长 `FrameTime = 1/30 s` 异步采样窗口内整段未来原始根轨迹 $A[0 \dots N-1]$ 与对齐骨终点 $B_{\text{end}}$；
  2. 扣除终点根运动反推组件空间对齐骨位姿 $B_{\text{local}} = B_{\text{end}} \cdot A[N-1]^{-1}$，求得目标终点根位姿 $T_{\text{target}} = B_{\text{local}}^{-1} (T_{\text{offset}} T_{\text{world}})$（开启 `bForceTargetTransformUpright` 时剥离 Roll/Pitch）；
  3. 同步构造**起点前向锚定轨迹**与**终点后向锚定轨迹**：

$$T_{\text{from\_root}}[i] = A[i]\, T_{\text{start}}, \qquad T_{\text{from\_target}}[i] = A[i]\, A[N-1]^{-1}\, T_{\text{target}}$$

  4. 计算归一化累计平移弧长曲线 $c_T[i]$ 与转角曲线 $c_R[i]$（或选用三次 `EaseIn/Out/InOut` 曲线），支持沿移动方向 $\hat{\mathbf{m}}$ 与垂直方向分离权重 $(w_{\parallel}, w_{\perp})$ 混合整条新轨迹：

$$\Delta\mathbf{p}_i = \mathbf{p}_{\text{from\_target}}[i] - \mathbf{p}_{\text{from\_root}}[i], \qquad \Delta\mathbf{p}_{i,\parallel} = (\Delta\mathbf{p}_i \cdot \hat{\mathbf{m}})\hat{\mathbf{m}}$$

$$\mathbf{p}_{\text{new}}[i] = \mathbf{p}_{\text{from\_root}}[i] + w_{\parallel}(t_i)\,\Delta\mathbf{p}_{i,\parallel} + w_{\perp}(t_i)\,(\Delta\mathbf{p}_i - \Delta\mathbf{p}_{i,\parallel})$$

  5. 若开启 `bEnableSteering`，按每帧扭曲前后水平速度方向差 $\Delta q_{\text{dir}}$ 叠加转向修正，并可选通过 `UKismetMathLibrary::QuaternionSpringInterp` 对转向目标做弹簧滤波，保证大角度跨障/攀爬路径 $C^1$ 平滑且零偏差命中落点。

---

## 4. 运行逻辑与执行流

### 4.1 `StateTree` 4 阶段 Tick 与 6 级层次更新流

`FStateTreeExecutionContext::Tick(DeltaTime)` 严格按 4 个阶段推进，且在默认开启 `StateTree.TickGlobalNodesFollowingTreeHierarchy = true` 时按自顶向下 6 级顺序更新任务，确保根评估器写入的黑板/属性数据立即对同帧下层 Linked Asset 可见：

```mermaid
flowchart TD
    T0["1. TickPrelude: 收集外部数据视图 -> 进入 TickStateTree 相位"] --> T1["2. TickUpdateTasksInternal (6 级自顶向下层次更新)"]
    subgraph HIER["6 级层次更新顺序 (TickGlobalNodesFollowingTreeHierarchy = true)"]
        H1["(1) Root Evaluators"] --> H2["(2) Root Global Tasks"]
        H2 --> H3["(3) Active Root State Tasks"]
        H3 --> H4["(4) Linked-Asset Evaluators"]
        H4 --> H5["(5) Linked-Asset Global Tasks"]
        H5 --> H6["(6) Linked-Asset State Tasks"]
    end
    T1 --> H1
    H6 --> T2["3. TickTriggerTransitionsInternal: 评估 Completed / Event / Delegate / Tick 转换 + 延迟计时器"]
    T2 --> SEL{"触发状态切换?"}
    SEL -- "是" --> ENTER["SelectState (EnterConditions + 5 种选子策略/效用表达式) -> Exit 旧状态 -> Enter 新状态"]
    SEL -- "否" --> T3["4. TickPostlude: 处理延迟 Stop 请求与事件队列清理"]
    ENTER --> T3
```

### 4.2 UAF 动画帧内 `StateTree → Chooser/ProxyTable → MotionWarping` 协同管线

```mermaid
sequenceDiagram
    autonumber
    participant GT as Game Thread
    participant ST as UAFStateTree (FStateTreeTrait)
    participant CH as UAFChooser & UProxyTable
    participant PS as PoseSearch / Source Player
    participant WP as UAFWarping (PlannedAlignmentWarp)

    GT->>GT: ExecuteBindings_GT 快照游戏变量与目标 WarpTarget 至 RigVM 内存
    Note over ST,WP: Worker Thread 并发阶段 (IUpdate -> IEvaluate -> EvaluationVM / AnimOp)
    ST->>ST: PreUpdate: 零拷贝读取 RigVM 变量 -> Tick StateTree 决策高层状态与任务
    ST->>CH: 输出状态标签/参数 -> EvaluateChooser (栈上全零堆分配过滤与计费排序)
    CH->>CH: 可选经 UProxyTable (FGuid) 映射角色专属资产与伴随结构体输出
    CH->>PS: 交付目标 UPoseSearchDatabase 或 Montage / Sequence 资产
    WP->>PS: 通过 UAFPoseAttributeRequest 请求未来 30Hz 根轨迹与末端对齐骨位姿
    PS-->>WP: 在 FPoseValueBundle UnboundMap 回填 AnimTrajectory[0..N] 与 AlignBone
    WP->>WP: TryPlan 构造双锚点轨迹 + 弧长权重混合 + 弹簧转向 -> 覆写根运动属性
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖表（核实自 `[UE5.10]`）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames`（Runtime） | 编辑器依赖 |
| :--- | :--- | :--- | :--- |
| **`Chooser`** | *(空，纯接口与私有依赖实现)* | `Core`, `CoreUObject`, `Engine`, `GameplayTags`, `AnimationCore`, `AnimGraphRuntime`, `BlendStack`, `TraceLog`, `RewindDebuggerRuntimeInterface` | *(独立 `ChooserEditor`)* |
| **`ProxyTable`** | `Chooser` | `Core`, `CoreUObject`, `Engine` | *(独立 `ProxyTableEditor`)* |
| **`StateTreeModule`** | `Core`, `CoreUObject`, `DeveloperSettings`, `Engine`, `AIModule`, `GameplayTags`, `PropertyBindingUtils` | `PropertyPath` | `UnrealEd`, `BlueprintGraph`, `StructUtilsEditor` |
| **`MotionWarping`** | `Core`, `CoreUObject`, `Engine`, `NetCore` | `Slate`, `SlateCore` | *(独立 Editor 模块)* |
| **`UAFChooser`** | `UAF`, `Chooser` | `Core`, `CoreUObject`, `PropertyBindingUtils`, `RigVM`, `ControlRig`, `Engine`, `GameplayTags`, `ProxyTable`, `UAFAnimGraph`, `UAFAnimNode`, `UAFMirroring` | `UAFUncookedOnly`, `UAFEditor`, `WorkspaceEditor`, `UAFChooserUncookedOnly` |
| **`UAFStateTree`** | `Core`, `CoreUObject`, `StateTreeModule`, `Engine`, `GameplayTags`, `UAF`, `HierarchyTableRuntime`, `HierarchyTableAnimationRuntime` | `RigVM`, `UAFAnimGraph`, `UAFAnimNode`, `UAFDefaultNotifies` | `UAFAnimGraphUncookedOnly`, `UAFEditor`, `UAFUncookedOnly`, `RigVMDeveloper`, `StateTreeEditorModule`, `UnrealEd` |
| **`UAFWarping`** | *(核心全置 Private)* | `Core`, `CoreUObject`, `AnimationCore`, `RigVM`, `Engine`, `UAF`, `UAFAnimGraph`, `UAFAnimNode` | *(独立 Editor 模块)* |

### 5.2 跨线程边界与契约铁律

- **GT → WT（目标与参数输入）**：传统 `UMotionWarpingComponent` 在 GT 维护 `FMotionWarpingTarget` 并通过 `UMotionWarpingBaseAdapter` 对接 `UCharacterMovementComponent` 或 `UMoverComponent`；在 UAF 管线中，游戏逻辑在 GT 写入目标变换与状态变量，由 `ExecuteBindings_GT` 一次性快照到 RigVM 外部变量内存。
- **WT 内无锁零拷贝协同**：
  - `FStateTreeTrait` 运行于 UAF `IUpdate` 阶段，直接通过反向偏移基址读写当前实例私有的 RigVM 外部变量，严禁访问非线程安全 `UObject`；
  - `UChooserTable::EvaluateChooser` 在当前工作线程栈上通过 `FMemory_Alloca_Aligned` 分配全部工作内存，完全可重入且无锁（`FChooserRandomizationContext` 按实例持有）；
  - `FUAFAlignWarpAnimNode` / `FUAFPlannedAlignmentWarpAnimNode` 仅通过 `FPoseValueBundle` 与上游动画源以异步属性请求协议交互，待完整 30 Hz 采样回填后在 WT 覆写根运动属性，最终交给下游 `Mover` / `ChaosMover`（[Mover 手册](./mover.md)）推进角色物理位移。

### 5.3 `NewRustEngine` 对应模块对照

对应 [`engine-uaf`](../../modules/engine-uaf.md) 的 `program/{machine,slot,branch}.rs` 与 `warping.rs` / `traversal.rs`：
- NRE 已在 Rust 图程序内原生实现层级 StateTree（含 16 种 UE6 条件）、多列 Chooser、ProxyTable/ProxyPlayer、`SkewWarp` 以及三段翻越根扭曲；
- 与 UE 5.10 的主要能力差距在于：NRE 尚未补齐 `StateTree` 的**效用表达式树（Utility Considerations）与加权随机选子**、`Chooser` 的**环形包裹距离列与近选惩罚环形缓冲**，以及 `UAFPlannedAlignmentWarp` 的**30 Hz 双锚点整段未来轨迹重规划 + 四元数弹簧转向滤波**。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 关键 CVar 与默认值（源码核实）

| CVar 名称 | 默认值 | 源码位置（`[UE5.10]`） | 作用说明 |
| :--- | :--- | :--- | :--- |
| `StateTree.TickGlobalNodesFollowingTreeHierarchy` | `true` | `StateTreeExecutionContext.cpp:52` | 按 6 级树层级顺序 Tick 根/子资产的 Evaluator 与 Global Task（设为 `false` 回退 5.5 旧序） |
| `StateTree.GlobalTasksCompleteOwningFrame` | `true` | `StateTreeExecutionContext.cpp:62` | Global Task 完成时仅结束所属 Frame（根或 Linked Asset），而非强制终止整棵树 |
| `StateTree.CopyBoundPropertiesOnNonTickedTask` | `false` | `StateTreeExecutionContext.cpp:45` | 任务禁用 Tick 或已完成时是否仍拷贝其属性绑定 |
| `StateTree.CaptureStateEventPayloadForSustainedState` | `true` | `StateTreeExecutionContext.cpp:87` | 状态保持（Sustained）而非重新进入时是否依然捕获事件载荷 |
| `StateTree.RuntimeValidation.InstanceDataGC` | （校验开关） | `StateTreeModule.cpp:47` | 开启实例数据 GC 悬空引用运行时校验 |
| `a.StateTree.LogPropertyBindingMemoryPtrInfo` | `false` | `UAFStateTree/Private/AnimStateTreeTrait.cpp:31` | 打印 RigVM 与 StateTree 零拷贝内存基址映射日志 |
| `a.MotionWarping.Disable` | `0` | `MotionWarpingComponent.cpp:30` | 全局禁用 Motion Warping（Cheat 标志） |
| `a.MotionWarping.Debug` | `0` | `MotionWarpingComponent.cpp:31` | 调试可视化：`0` 关闭、`1` 日志、`2` 绘制、`3` 日志+绘制 |
| `a.MotionWarping.DrawDebugLifeTime` | `1.f` s | `MotionWarpingComponent.cpp:32` | Motion Warping 调试几何体留存时间 |
| `a.MotionWarping.Debug.Target` | `false` | `MotionWarpingComponent.cpp:33` | 显示 WarpTarget（`1` 选中 Actor、`2` 全部 Actor） |

### 6.2 关键编译宏与常量

- **`WITH_STATETREE_TRACE`** / **`WITH_STATETREE_TRACE_DEBUGGER`**（`StateTreeModule.Build.cs:37-53`）：非 Shipping 或编辑器目标自动启用 StateTree 轨迹录制与调试器分析。
- **核心数值常量**：
  - `Chooser`：`ScratchAreaAlignment = 16`；
  - `StateTree`：`FStateTreeRandomTimeDuration::Scale = 100.0f`；
  - `MotionWarping`：`RootMotionThreshold = 2e-4`、`UAFPlannedAlignmentWarp` 固定采样周期 `FrameTime = 1.0f / 30.0f` s、三次缓动指数 `3.0f`。

### 6.3 源码核实索引

- `[UE5.10] Engine/Plugins/Chooser/Source/Chooser/Private/{Chooser.cpp, FloatDistanceColumn.cpp, RandomizeColumn.cpp}`
- `[UE5.10] Engine/Plugins/Chooser/Source/ProxyTable/{ProxyTable.Build.cs, Public/ProxyTable.h}`
- `[UE5.10] Engine/Plugins/Runtime/StateTree/Source/StateTreeModule/{StateTreeModule.Build.cs, Public/StateTreeTypes.h, Private/StateTreeExecutionContext.cpp}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFStateTree/Source/UAFStateTree/Private/AnimStateTreeTrait.cpp`
- `[UE5.10] Engine/Plugins/Animation/MotionWarping/Source/MotionWarping/Private/{MotionWarpingComponent.cpp, RootMotionModifier.cpp, RootMotionModifier_SkewWarp.cpp, RootMotionModifier_AdjustmentBlendWarp.cpp}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFWarping/Source/UAFWarping/Private/AnimNode/{UAFAlignWarpAnimNode.cpp, UAFPlannedAlignmentWarpAnimNode.cpp}`
