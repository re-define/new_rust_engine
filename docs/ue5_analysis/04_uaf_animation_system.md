# 04. Unreal Engine 5.7+ UAF 动画系统（原 AnimNext）、PoseSearch 与 MotionWarping 源码深度剖析与 `new_rust_engine` 对比

> 返回总索引：[UE5 五大子系统源码分析总览](../ue5_source_analysis.md)

---

## 1. Unreal Engine 5.7+（`ue5-main`）UAF 动画体系源码架构

直接审计 `Engine/Plugins/Experimental/UAF/UAF/Source/UAF/README.md` 揭示了 `ue5-main` 最关键的架构实情：**AnimNext 已正式更名为 UAF（Unreal Animation Framework）**，且当前源码树内**并存两代图运行时**：
1. **旧一代 Trait Stack + `FEvaluationVM`（`UAFAnimGraph`）**：`UAF/README.md` 已明确标注为 *“being deprecated and should not be extended”*（正逐步废弃，不再扩展），虽仍完整保留在源码中；
2. **新一代 `FUAFAnimNode` + `FUAFAnimOp` + `ValueRuntime`（`UAFAnimNode` + `UAF/ValueRuntime`）**：当前主力演进路线——以可聚类跳过空转、原生支持 `NetSerialize` 回滚快照的节点树、`Copy-on-Write` `FPoseValueBundle` 值栈以及 `AbstractSkeleton` 抽象骨骼取代旧 Trait 栈。

### 1.1 核心底座：RigVM `UUAFSystem`、作用域变量与多线程调度

```mermaid
flowchart LR
    GT["Game Thread\nUUAFComponent::SetVariable (Input)"] -->|"CopyProxyVariables (帧边界)"| Mod["FAnimNextModuleInstance\n(UUAFSystem : URigVMHost)"]
    Mod --> EvPre["FModuleEventTickFunction\n(PrePhysics / PostPhysics, bRunOnAnyThread=true)"]
    EvPre --> RigVM["RigVM EventGraph\n(ExecuteBindings_WT -> RunAnimNode_v2 / RunAnimationGraph_v2)"]
    RigVM --> Graph["UAFAnimNode 树 (新) / UAFAnimGraph Trait栈 (旧)\n+ PoseSearch + UAFWarping"]
    Graph --> WritePose["FSkinnedMeshComponentExtensions::CompleteAndDispatch\n(Worker 直写 ComponentSpace + FlipEditableSpaceBases)"]
    Mod -->|"EndTick::Publish()"| OutVar["FUAFOutputVariableContext\n(GT 安全读取 Output 变量)"]
    Mod -->|"PostExecuteGameThreadTaskList"| DeferredGT["单批 GT 任务\n(Morph/Bounds/Socket/Kinematic)"]
```

- **System (EventGraph) 与 AnimationGraph 解耦**：
  - `UUAFRigVMAsset`（`Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Public/AnimNextRigVMAsset.h`）继承 `URigVMHost`，持有编译后的 `URigVM*`、实例复用的 `FRigVMExtendedExecuteContext` 与按作用域分区的 `FInstancedPropertyBag`。
  - `UUAFSystem`（原 `UAnimNextModule`，`Public/Module/AnimNextModule.h`）挂载于 `UUAFComponent`（实现 `ISystemOutputAdapter` 与 `IClockProvider`），通过 RigVM 编排 `PrePhysics`、`PostPhysics`、`Initialize` 等事件节点，在事件内调用 `FRigUnit_RunAnimNode_v2`（新）或 `FRigUnit_AnimNextRunAnimationGraph_v2`（旧），最后由 `FRigUnit_AnimNextWriteSkeletalMeshComponentPose` 输出骨骼。
- **作用域变量取代旧 DataInterface**：
  - `FAnimNextNativeDataInterface` 已标记 `DEPRECATED`，全面由 `UUAFSharedVariables` + `EUAFVariableScope`（`Public/Variables/UAFVariableScope.h`）替代：
    - `Input`：GT 写入 `FUAFInputVariableContext`（切换 System 不丢失），帧边界批量拷贝，**图内只读**；
    - `Output`：Worker 写入，在 `EndTick` 原子发布 `FUAFOutputVariableContext::Publish()` 供 GT 读取；
    - `Internal` / `Local` / `Parameter`：实例链内持久化状态与只读外部参数。
- **AnyThread 任务 DAG 与 Mass 群体**：
  - `FAnimNextModuleInstance` 将每个事件编译为 `FModuleEventTickFunction`（`bRunOnAnyThread = true`），支持跨 System 依赖（`AddSystemTickDependency`）、无锁 `TMpscQueue` 前后置队列、UE `TaskSyncManager` 批处理（`a.AnimNext.GameThreadEventBatchMode`），以及在 Worker 线程直接将 `FLODPoseHeap` 转为组件空间并 `FlipEditableSpaceBases()`，将 Bounds/Morph/物理更新批量延后至单一 GT 任务。群体动画则由 `UAFMass`（`UMassUAFProcessor`）原生衔接 Mass ECS。

### 1.2 两代图运行时对比：旧 Trait 栈 vs 新 `FUAFAnimNode` / `FUAFAnimOp`

- **旧 `UAFAnimGraph`（Trait Stack + `FEvaluationVM`）**：
  - 编译期将 Trait 栈烘焙为扁平 `SharedDataBuffer`，动态引脚编译为按需求值的 `FRigUnit_AnimNextGraphEvaluator`。
  - `FTrait`（`Trait.h`）完全无状态，单例 Placement-new 进 8 KiB `StaticTraitBuffer`（`FTraitRegistry`），分 `FBaseTrait` 与可覆写 `GetInterfaceSuper` 的 `FAdditiveTrait`，通过 16B 引用计数 `FTraitPtr` 索引实例状态，经 FNV1a UID `ITraitInterface`（`IUpdate`/`IEvaluate`/`IDiscreteBlend`/`IInertializerBlend` 等）和 `FExecutionContext` 作用域接口驱动。
  - `EvaluateGraph` 发射线性字节码 `FEvaluationProgram` 交由 `FEvaluationVM` 在 SoA `FLODPose`（`#define DEFAULT_SOA 1`，32B SIMD 对齐 + LOD 骨重映射与 `RefPose` 回填）上求值；`FInertializationDeadBlendTrait` 通过 `DeadBlending.ispc` 执行 2 帧速度估算 + 方向性衰减半衰期拟合的 Dead Blending。
- **新 `UAFAnimNode` + `FUAFAnimOp` + `ValueRuntime`（`ue5-main` 主力路线）**：
  - `UUAFAnimTree`（`UAFAnimNode/.../Public/UAF/AnimNodeCore/UAFAnimTree.h`）管理 `FUAFAnimNode` 树、修饰链（`bIsModifier`）、拓扑缓存 `TUAFAnimNodeInterfaceCache` 以及 **Node Cluster（`FUAFAnimNodeCluster`，按 `EUAFAnimNodeChangeRate::{Never, OnDemand, Always}` 跳过稳定帧空转并缓存展平的 `FUAFAnimOp*` 序列）**。
  - **原生网络/回滚序列化**：每个 `FUAFAnimNode` 与 `FUAFAnimOp` 实现 `NetSerialize(FUAFNetArchive&)`，支持确定性快照捕获与回滚恢复。
  - **三通道 `FUAFAnimOp` 与 CoW `FPoseValueBundle`**：将求值拆为 `EvaluateValues`、`EvaluateNotifies`、`EvaluateSynchronization`，在基于 `TMemStackAllocator` 的 `TUAFStack<FPoseValueBundleCoWRef>` 上零冗余拷贝操作 `FBoneTransformAnimationAttribute` 与 `FFloatAnimationAttribute`，并原生内置两种速度连续过渡变换器：
    - **Dead Blending**：`FUAFDeadBlendTransitionNode` + `FUAFExtrapolateTowardsPoseAnimOp`；
    - **三次 Hermite 惯性化**：`FUAFInertialBlendTransitionNode` 调用 `Transformers::FInertialize`（`Inertialize.cpp`），以精确三次 Hermite 权重 $W_0 = 2t^3 - 3t^2 + 1$、$W_1 = (t^3 - 2t^2 + t)D$ 同时连续匹配源/目标姿态偏移与一阶角/线速度。

### 1.3 PoseSearch、MotionWarping 与 `MoverAnimNext` 锁步回滚

- **PoseSearch（`Engine/Plugins/Animation/PoseSearch/` + `UAFPoseSearch`）**：
  - `UPoseSearchSchema` 组合可插拔特征通道（Position/Velocity/Heading/Trajectory/Phase/Pose/Curve/Group），支持 `UMirrorDataTable` 自动运行时镜像与多角色 `UMultiAnimAsset`；`FSearchIndex` 存 `WeightsSqrt`、均值、PCA 矩阵（默认 4 维）、位打包 `FPoseMetadata`、去重剪枝及 Nanoflann `FKDTree` / `FVPTree`。
  - **两阶段检索（`UPoseSearchDatabase::SearchPCAKDTree`）**：先评估 Continuing Pose 并借 `MinCostAddend` 早停 → 投影至 PCA 空间经栈分配最大堆检索 Top-$K$（默认 `K=200`）→ 在全特征空间用 SIMD `CompareFeatureVectors` 重打分，应用 `PoseJumpThresholdTime`、`PoseReselectHistory` 与动态 `PlayRate` 调速。
  - `UPoseSearchTrajectoryLibrary` 生成**过去 + 未来**轨迹，支持移动/旋转平台补偿、碰撞投影与 MotionWarping 预演。
- **MotionWarping（`Engine/Plugins/Animation/MotionWarping/` + `UAFWarping`）**：
  - `URootMotionModifier_SkewWarp`（`RootMotionModifier_SkewWarp.cpp`）精确提取窗口剩余总根运动 `[PrevPos, EndTime]` 与当前步进 `[PrevPos, CurPos]`，构建对齐目标方向的 `ToRootSyncSpace` 正交系并施加 `ScaleMatrix * ShearXAlongY * ShearXAlongZ` 剪切缩放矩阵 + `MaxSpeedClampRatio` 限速 + 4 种旋转扭曲策略，支持跟踪移动 `USceneComponent`/骨骼。
  - `UAFWarping` 提供 Notify 注入式 `FUAFAlignWarpAnimNode`，通过 `FUAFPoseAttributeRequestComponent` 向任意上游姿势源查询窗口末端骨骼/根变换完成对齐。
- **`MoverAnimNext`（`Engine/Plugins/Experimental/MoverAnimNext/`）**：
  - **`FUAFMoverMixer`** 直接在 **Mover 模拟线程** 拦截 `FinalizeMoveMix` 并执行 `RunGraphStepOnce`，经后端无关接口 `IUAFMoverSimulationHost` 同时支持 Kinematic 与 Chaos Physics Mover。
  - **`FRigUnit_UAFMoverRunAnimNode`** + **`FUAFMoverSnapshotSyncExtension`** 将 `FUAFAnimNode` 树快照（带帧号与 CRC 校验优化）写入 Mover 同步状态，实现**移动、物理与动画图三者的确定性网络回滚与重演**；渲染帧经 `FUAFMoverInterpolatedPoseNode` 插值平滑输出。

---

## 1.5 核心动画算法数学推导与源码实现细节

### A. Motion Matching（特征标准化 + PCA 降维 + KD-Tree 两阶段/分支定界检索）

1. **特征向量构建与标准化**（UE `UPoseSearchSchema` / `FSearchIndex` vs `new_rust_engine` [motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs)）：
   - 对每个采样帧 $i$，拼接**角色局部空间**特征向量 $f_i \in \mathbb{R}^D$（`new_rust_engine` 为 $D=24$：未来 $+0.2\text{s}, +0.4\text{s}, +0.6\text{s}$ 根位移与朝向共 12 维 + 左右脚位置与速度 12 维；UE5 按 `UPoseSearchFeatureChannel` 自由拼装过去+未来轨迹、骨骼位置/速度/朝向/相位）。
   - 计算全局均值 $\mu$ 与标准差 $\sigma$，叠加通道权重平方根 $w_d = \sqrt{\text{weight}_d}/\sigma_d$（UE `WeightsSqrt` / `new_rust_engine` `gain`），得加权标准化特征：
     $$
     \tilde{f}_{i,d} = (f_{i,d} - \mu_d)\cdot w_d
     $$
   - 任意两帧的加权特征代价即欧氏距离平方 $C(q, i) = \|\tilde{q} - \tilde{f}_i\|_2^2 + b_{\text{bias}}(i)$，其中当前继续播放的相邻帧叠加负偏置 `ContinuingPoseCostBias`（UE 默认 `-0.01`；`new_rust_engine` 以乘子 `continuing_pose_bias` 降低跳转抖动）。
2. **PCA 降维与精确下界剪枝证明**：
   - 对协方差矩阵 $\Sigma = \frac{1}{N}\sum \tilde{f}_i \tilde{f}_i^T$ 取前 $k$ 个单位正交主成分 $P \in \mathbb{R}^{k\times D}$（$P P^T = I_k$；UE 默认 $k=4$，`new_rust_engine` 取 $k=6$），将高维特征投影至低维空间 $z_i = P \tilde{f}_i \in \mathbb{R}^k$ 并在 $\mathbb{R}^k$ 建立 KD-Tree。
   - **正交投影距离不增定理**：由于正交矩阵仅保留能量子空间，对任意查询 $\tilde{q}$ 与样本 $\tilde{f}_i$ 必满足：
     $$
     \|P\tilde{q} - P\tilde{f}_i\|_2^2 = \|P(\tilde{q} - \tilde{f}_i)\|_2^2 \le \|\tilde{q} - \tilde{f}_i\|_2^2
     $$
   - **`new_rust_engine` 精确分支定界（`PcaKdTree::query`）**：以固定 `[usize; 64]` 栈优先访问距查询点 $z_q = P\tilde{q}$ 更近的子树；若某节点 6D AABB 到 $z_q$ 的最小距离平方 `lower_bound_sq >= best_cost`，由上述定理可知该子树内**数学上不可能存在更优解**，直接整枝剪掉；仅在叶节点计算全 24D 加权距离平方。
   - **UE5 两阶段检索（`UPoseSearchDatabase::SearchPCAKDTree`）**：先检验当前继续姿态并借 `MinCostAddend` 早停；再用 Nanoflann `FKDTree` 在 PCA 空间取 Top-$K$ 候选（默认 $K=200$，栈分配最大堆 `FKNNMaxHeapResultSet`）；最后用 16B 对齐 SIMD `CompareFeatureVectors` 对这 $K$ 个候选在全维空间重打分，结合 `PoseJumpThresholdTime`（禁止同片段短距跳回）与 `PoseReselectHistory`（防止两帧间乒乓切换）选出最佳姿态。

### B. 速度连续过渡算法：三次 Hermite 惯性化 vs Dead Blending vs 一阶衰减

传统 Crossfade 需要同时求值两棵动画子树并逐骨混合；**惯性化（Inertialization）**与**死混合（Dead Blending）**在切换瞬间立即丢弃旧子树，仅靠骨骼偏移或惯性外推实现零额外动画解码开销的丝滑过渡：

1. **UE5 新一代三次 Hermite 惯性化**（`Engine/Plugins/Experimental/UAF/UAF/Source/UAF/Private/UAF/ValueRuntime/Transformers/Inertialize.cpp:116-181`）：
   - 切换瞬间保留源动画与目标动画各 2 帧（`PrevSource/CurrSource`、`PrevTarget/CurrTarget`），计算精确相对位姿差与一阶速度差：
     - **平移/标量**：$\Delta x_0 = x_{\text{src}} - x_{\text{tgt}}$，$v_{\text{src}} = (x_{\text{curr,src}} - x_{\text{prev,src}})/\Delta t$，$\Delta v_0 = v_{\text{src}} - v_{\text{tgt}}$。
     - **四元数旋转**（在李代数 $\mathfrak{so}(3)$ 旋转向量空间完成，经 `GetShortestArcWith(Identity)` 保证最短弧半球对齐）：
       $$
       \theta_0 = \text{Log}\!\left(q_{\text{curr,src}}\, q_{\text{curr,tgt}}^{-1}\right), \qquad \omega_{\text{src}} = \frac{\text{Log}(q_{\text{curr,src}}\, q_{\text{prev,src}}^{-1})}{\Delta t}
       $$
   - 归一化过渡进度 $T = \text{clamp}(t / D, 0, 1)$，采用满足 $W_0(0)=1, W_0(1)=0, W_0'(0)=W_0'(1)=0$ 与 $W_1(0)=W_1(1)=0, W_1'(0)=D, W_1'(1)=0$ 的**三次 Hermite 基函数**：
     $$
     W_0(T) = 2T^3 - 3T^2 + 1, \qquad W_1(T) = (T^3 - 2T^2 + T)\cdot D
     $$
   - 叠加至目标姿态的增量偏移为 $\Delta x(t) = W_0 \Delta x_0 + W_1 \Delta v_0$、$\Delta q(t) = \text{Exp}(W_0 \theta_0 + W_1 (\omega_{\text{src}} - \omega_{\text{tgt}}))$。求导可见 $t=0$ 时位置与速度与源动画严格重合，$t=D$ 时与目标动画严格 $C^1$ 连续！
2. **UE5 Dead Blending（ISPC 加速）**（`DeadBlending.cpp:94-187`）：
   - 与惯性化“衰减差值”不同，Dead Blending 将旧动画**按阻尼指数外推成一条虚拟衰减轨迹**，再随时间权重混合至新动画：
     - 依据源-目标差值 $\Delta$ 与源速度 $v_{\text{src}}$ 同向/反向关系自适应计算每轴衰减半衰期：
       $$
       h = \text{clamp}\!\left(h_0 \cdot \frac{\Delta}{\text{ClipEps}(v_{\text{src}})},\ h_{\min},\ h_{\max}\right), \qquad c = \frac{\ln 2}{h}
       $$
       （当速度与目标方向相反时，负值直接被钳制到极短的 $h_{\min}$ 快速刹停，避免“过冲打滑”！）
     - 平移/旋转/缩放精确解析阻尼外推（速度按 $e^{-ct}$ 衰减的闭式积分）：
       $$
       p(t) = p_0 + \frac{v_0}{c}(1 - e^{-ct}), \qquad q(t) = \text{Exp}\!\left(\frac{\omega_0}{c}(1 - e^{-ct})\right)\cdot q_0, \qquad s(t) = \exp\!\left(\frac{v_s}{c}(1 - e^{-ct})\right)\odot s_0
       $$
     - 最后用 `AlphaBlend` 曲线把外推姿态 $p(t), q(t), s(t)$ 混合到目标新姿态，天然规避惯性化在目标动画剧烈反向运动时的“拉扯扭曲”。
3. **`new_rust_engine` 现状差异**（[traits.rs](../../crates/engine-uaf/src/traits.rs)）：仅记录切换瞬间的静态偏移 $\theta_0, \Delta p_0$，每帧乘以一阶指数因子 $e^{-\ln 2\cdot \Delta t / 0.14}$，因缺乏 $W_1$ 速度项，在急停/急转切帧处存在 $C^1$ 速度折角。

### C. Motion Warping（UE5 精确 3D Sync-Space SkewWarp 算法）

为在不破坏原始脚步节奏的前提下把角色精准扭曲到攀爬/跳跃/攻击目标点 $P_{\text{target}}$，UE5 `URootMotionModifier_SkewWarp::WarpTranslation`（`Engine/Plugins/Animation/MotionWarping/Source/MotionWarping/Private/RootMotionModifier_SkewWarp.cpp`）执行以下步骤：

1. **提取精确剩余根运动**：从原始动画曲线积分当前窗口剩余总位移 $V_{\text{orig}} = \text{ExtractRootMotion}(t_{\text{prev}}, t_{\text{end}})$（世界空间）与当前单步位移 $\Delta p = \text{ExtractRootMotion}(t_{\text{prev}}, t_{\text{curr}})$，并计算角色当前点到目标的期望总位移 $V_{\text{desired}} = P_{\text{target}} - P_{\text{curr}}$。
2. **构造正交同步空间基 `ToRootSyncSpace`**：以 $X' = \widehat{V_{\text{orig}}}$ 为前向轴、$Z' = \text{normalize}(\text{Up} - (\text{Up}\cdot X')X')$ 为竖直正交轴、$Y' = Z' \times X'$，将 $V_{\text{desired}}$ 投影至该基下得 $(d_x, d_y, d_z)$。
3. **构建 3×3 缩放-剪切矩阵 `ScaledSkewMatrix`**：
   - 沿主运动轴缩放比例 $s_x = d_x / \|V_{\text{orig}}\|$，水平剪切 $\tan\theta_y = d_y / d_x$，竖直剪切 $\tan\theta_z = d_z / d_x$：
     $$
     M_{\text{skew}} = \begin{bmatrix} s_x & 0 & 0 \\ \frac{d_y}{\|V_{\text{orig}}\|} & 1 & 0 \\ \frac{d_z}{\|V_{\text{orig}}\|} & 0 & 1 \end{bmatrix}
     $$
   - 将当前步进 $\Delta p$ 转入同步空间、乘以 $M_{\text{skew}}$ 再转回世界空间，并按 `MaxSpeedClampRatio` 限制最大拉伸倍速：
     $$
     \Delta p_{\text{warped}} = R_{\text{sync}}\, M_{\text{skew}}\, R_{\text{sync}}^T\, \Delta p
     $$
   - **算法优势**：当动作在窗口内某几帧停顿（$\|\Delta p\|=0$）时，$\Delta p_{\text{warped}}$ 自然为 0（**绝不会原地脚底滑步**）；迈步发力帧则按原速度曲线比例精准伸缩与偏转至目标点！对比 `new_rust_engine` [warping.rs](../../crates/engine-uaf/src/warping.rs)，目前仍以 `step * 12.0` 近似剩余位移且直接线性叠加误差向量，升级至累积根运动表 + 上述 $M_{\text{skew}}$ 即可完全对齐 UE5 品质。

### D. 前向动力学、12 骨骼层级风动与双帧 GPU 蒙皮速度场

- **前向动力学（FK）与蒙皮矩阵**：按拓扑父序递推 $M_{\text{model}}[j] = M_{\text{model}}[\text{parent}(j)] \cdot T_{\text{local}}[j]$，右乘逆绑定矩阵 $M_{\text{skin}}[j] = M_{\text{model}}[j] \cdot M_{\text{inv\_bind}}[j]$。
- **双帧线性混合蒙皮与精确骨骼 TAA 运动矢量**（[material_resolve.slang](../../shaders/material_resolve.slang) `skinVertexDual`）：
  每个顶点使用同一组 4 骨骼索引与归一化权重，同时用 `skin_offset`（当前帧）与 `prev_skin_offset`（上一帧）蒙皮出 $p_{\text{curr}}$ 与 $p_{\text{prev}}$，经 `model`/`prev_model` 与 `view_proj`/`prev_view_proj` 投影求差，彻底消除奔跑角色肢体与风动树枝的 TAA 拖影重影。

---

## 2. `new_rust_engine`（`engine-uaf` + `engine-mover` + `engine-runtime`）源码现状

- **`crates/engine-uaf` 核心亮点**（[traits.rs](../../crates/engine-uaf/src/traits.rs)、[motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs)、[warping.rs](../../crates/engine-uaf/src/warping.rs)）：
  - **零 ECS 耦合的纯净只读接口**：`UafEvalContext<'a>` 仅借用变换、轨迹、Warp 目标、`PhysicsAnimFeedback` 与 `&MotionBank`，天然支持无锁多线程。
  - **精确分支定界 24D→6D PCA KD-Tree**：`MotionBank` 加载 Kimodo-SOMA 动作库（30 Hz、21 骨骼、≥4,000 帧、24D = 12D 未来轨迹 + 12D 足部位置/速度），`PcaKdTree::query()` 基于正交 PCA 投影距离不增性质，以栈数组 `[usize; 64]` 实现零堆分配精确下界剪枝与 `continuing_pose_bias`。
  - **独立 Worker 池并行批求值 + 双帧骨骼 TAA 运动矢量**（[runtime.rs](../../crates/engine-runtime/src/runtime.rs)）：专用 `engine-game-worker` 池经 `parallel_for(..., chunk=4)` 并行求值活跃距离环内 NPC 姿态与蒙皮（外圈直接复用 `npc_cached_skins`），并在覆写前原地快照 `npc_prev_skins` 同步上传双帧矩阵（含 32×12 骨骼双帧植被风动调色板），使 `material_resolve.slang` 得出精确骨骼级 TAA 速度矢量。
- **`crates/engine-mover` 亮点**（[mover.rs](../../crates/engine-mover/src/mover.rs)、[modes.rs](../../crates/engine-mover/src/modes.rs)、[layered.rs](../../crates/engine-mover/src/layered.rs)）：
  - 纯数据 `Copy + Serialize` 的 `MoverSyncState`（f64 `DVec3` 坐标）、互斥模式（`Walking`/`Falling`/`Vaulting`）+ 可叠加分层移动（`Dash`/`Knockback`/`RootMotionWarpMove`，支持 `Additive`/`Override`/`Blend`）+ 3 点未来 `TrajectoryPrediction`。
- **源码审计暴露的关键短板与脱节**：
  1. **固定线性 5 级 `TraitStack` 无图能力**：`TraitStack::default_locomotion` 写死为 `MotionMatching → Inertialization → MotionWarping → FootIk → UpperBodyOverlay`，不支持状态机/分支混合树/局部遮罩/注入点；磁盘上已有的 `assets/motion/pose-graphs/*.json` 与 `traversal/*.bin` 尚未解析接入。
  2. **热路径存在大量每帧堆分配与字符串哈希**：`bake_skin_matrices`（[traits.rs](../../crates/engine-uaf/src/traits.rs)）对每个活跃 NPC 每帧新建 `HashMap<&str, Quat>` 与 `Vec<Mat4>`；`runtime.rs` 每帧克隆全部活跃 `UafInstance` 并重新 `to_vec()` 写入 `npc_cached_skins`。
  3. **实时主循环未真正启用 KD-Tree、Root Motion 与碰撞裁决**：[runtime.rs](../../crates/engine-runtime/src/runtime.rs) 对所有角色设置了 `desired_clip_range`（绕过 `PcaKdTree::query` 改走线性步长-2 足部匹配），向 `MoverComponent::simulate_step` 传入 `warped_root_motion = None` 与 `query = None`，UAF 的 `last_root_motion` 从未回灌 Mover。
  4. **惯性化、SkewWarp 与 IK 过于简化**：`InertializationTrait` 仅做一阶指数衰减（无速度连续，快切易出现 $C^1$ 折角）；`MotionWarpingStackTrait` 以 `step * 12.0` 粗估剩余根位移而非积分真实片段，`SkewWarp` 仅线性叠加世界误差而非同步空间剪切矩阵；`FootIkTrait` 仅上下平移骨盆（已计算的 `MotionPose::planted` 脚部锁定标志未被使用）；`UpperBodyOverlayTrait` 硬编码骨骼索引 `2` 与 `6`。

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`）UAF + PoseSearch + Warping + MoverAnimNext | `new_rust_engine`（`engine-uaf` + `engine-mover`） |
| :--- | :--- | :--- |
| **图与编译架构** | 双层编译图：`UUAFSystem`（RigVM EventGraph）驱动 `UUAFAnimTree`（`FUAFAnimNode` 聚类 + `FUAFAnimOp` 字节码，主力）或 `UUAFAnimGraph`（旧 Trait 栈，已标废弃）+ 严格 `EUAFVariableScope` 边界 | 代码硬编码 5 级线性 `TraitStack`；无分支图/混合树/注入点/字节码；只读 `UafEvalContext<'a>` 线程隔离干净 |
| **求值与多线程** | `FModuleEventTickFunction`（AnyThread DAG）+ `TaskSyncManager` 批处理 + SoA `FLODPose` / CoW `FPoseValueBundle` + 骨骼 LOD 回填 + Worker 直写骨骼 + `UAFMass` | `WorkerPool::parallel_for` 批量求值 + 活跃环休眠缓存 + **双帧骨骼矩阵上传（精确 TAA 速度）**；无骨骼 LOD、无 SoA 骨骼数学，热路径存在每帧堆分配与字符串哈希 |
| **Motion Matching** | 可插拔 `UPoseSearchSchema` + 自动镜像 + 多角色 + 过去/未来轨迹 + Nanoflann PCA KD-Tree 两阶段检索 + `PoseJumpThresholdTime` / `PoseReselectHistory` + 动态 `PlayRate` | 固定 24D→6D 正交 PCA KD-Tree 栈式精确剪枝（零依赖高效）；但无过去轨迹、无镜像表、无重选冷却历史，且实时场景强制 `desired_clip_range` 绕过了 KD-Tree |
| **惯性化与混合** | 速度连续 **ISPC Dead Blending** + **Cubic Hermite `Transformers::FInertialize`**（匹配位置+一阶速度）+ 完整 `FUAFBlendStackNode` 与骨骼权重遮罩 | 一阶指数衰减偏移（无速度连续）；无 Crossfade 混合栈、无骨骼遮罩、`UpperBodyOverlay` 硬编码索引 `2`/`6` |
| **Motion Warping** | 精确积分 `[PrevPos, EndTime]` 剩余根运动 + 3D `ToRootSyncSpace` 缩放剪切矩阵 + 4 种旋转模式 + 移动锚点 + Notify 注入 `FUAFAlignWarpAnimNode` | `step * 12.0` 近似剩余位移 + 世界误差线性叠加；`anchor_entity` 未使用；结果未回灌 Mover |
| **Mover / 物理耦合** | `MoverAnimNext` 在模拟线程经 `FUAFMoverMixer` 锁步运行 UAF，`NetSerialize` 快照嵌入 Mover SyncState 实现全链路回滚，渲染帧平滑插值 | GT 单向解耦（Mover 生成 3 点未来轨迹喂给 UAF，未回灌 Root Motion 且未传入物理场景查询）；`MoverSyncState` 已支持 `Copy + Serialize` |

---

## 4. `new_rust_engine` 演进路线建议

1. **P0 — 消除每帧分配与闭合 UAF ↔ Mover 环路**：
   - 加载期预建 `SkeletonBankBinding { joint_to_bank_bone: Vec<Option<u16>> }`，彻底移除 `bake_skin_matrices` 每帧 `HashMap<&str, Quat>`；原地并发切片求值 `UafInstance` 并采用双缓冲 `Vec<Mat4>` 帧间指针翻转实现零拷贝 `prev_skins`。
   - 在 `MotionBank` 预计算累积根运动表，升级 `WarpMode::SkewWarp` 为 UE5 精确 `ToRootSyncSpace` 剪切+缩放矩阵，解析 `WarpTarget::anchor_entity`，并将 `last_root_motion` 经 `RootMotionWarpMove` 与双缓冲 `PhysicsSceneQuery` 一并接入 `MoverComponent::simulate_step`。
2. **P1 — 速度连续惯性化、真实 Motion Matching 与脚部锁定 IK**：
   - 在 `UafInstance` 保留 1 帧前姿态实现 UE5 **Cubic Hermite `FInertialize`**（$W_0 = 2t^3 - 3t^2 + 1, W_1 = (t^3 - 2t^2 + t)D$）或 **Dead Blending**。
   - 补齐过去+未来轨迹环形历史、`PoseJumpThresholdTime`、`PoseReselectHistory`、带标签掩码的 KD-Tree 查询（替代线性风格扫描）与 `MirrorBoneTable` 镜像。
   - 利用已算出的 `MotionPose::planted` 落地标志实现解析 2-Bone 腿部 IK 与脚部防滑锁定，引入按骨名解析的数据驱动 `BoneMask` 取代硬编码叠加。
3. **P2 — 对标 UE5 新一代 `UAFAnimNode` + `AnimOp` 路线（而非旧 Trait 栈）**：
   - 将 `assets/motion/pose-graphs/*.json` 落地为轻量 `AnimNode` 图描述符 + 线性 `AnimOp` 字节码评估器（`update -> SmallVec<[AnimOp; 16]>` 与 SoA `PoseStack` 求值分离），加入距离分级骨骼 LOD 与可序列化的确定性动画快照以支持未来联机回滚。
