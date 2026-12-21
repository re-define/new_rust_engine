# `Chaos` — 刚体动力学、PBD/XPBD 求解、空间加速与异步物理管线

[审计总览](../README.md) · [UE6 全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 Crate 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相邻：`ChaosCloth`/`ChaosFlesh`](./chaos-cloth-flesh.md) · [相邻：`Mover 2.0`/`ChaosMover`](./mover.md) · [对标 NRE：`engine-physics`](../../modules/engine-physics.md)

> **源码基线**：本文所有类/结构体名、内存与位域布局、数学公式、CVar 默认值与线程契约均核实自本地只读源码树 `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/` ``、`ChaosCore/`、`PhysicsCore/` 及 `Engine/Public/Physics/`（提交 `e9e1a53c0`）。注：本地 UE 6.0 专精渲染分支不包含 `Chaos` 模块源码，UE 5.10 即当前最新刚体物理主线基线。

---

## 1. 模块定位与核心职责

`Chaos` 位于 UE 5.10/6.0 全景架构的 **Layer 2A（物理与确定性移动层）**，是引擎统一的刚体动力学、碰撞检测、多约束求解、刚体破碎（Clustering）与场景几何查询内核。相比传统的纯速度冲量型引擎（PhysX PGS/TGS），UE 5.10 `Chaos` 采用 **基于约束图的位置基动力学（PBD / XPBD）+ 隐式速度推导 + 速度阶段恢复/摩擦修正 + 投影阶段硬约束消除** 的三阶段混合架构，并在 5.10 主线完成了多项关键工程演进：

1. **统一演化器与缓存热区重构**：`FPBDRigidsEvolutionGBF`（Graph-Based Framework）将刚体碰撞、6-DOF XPBD 关节、`FCharacterGroundConstraint`（角色地面约束）与悬架约束纳入同一迭代框架，通过 Gather/Scatter 把 SoA 粒子映射至 FP64/FP32 混合精度的 `FSolverBody` 热区。
2. **跨容器无锁并行调度（Fused-Wave + 空间区域划分）**：在保留按岛分组（`FPBDIslandGroup`）与贪心图着色（`FGreedyConstraintColoring`）的基础上，UE 5.10 引入 **空间片区划分（`FSpatialRegionPartitioning`）** 与 **融合波次调度（`ApplyConstraintsFusedWaves`）**，以原子计数器消除多约束容器间的 TaskGraph 派发延迟。
3. **局部岛休眠（Partial Island Sleep）与 LSD 基数排序**：针对大规模连片堆叠场景引入基于图 `Level` 与动量衰减传播的局部休眠/唤醒机制，同时支持大规模岛约束边的精确 LSD 基数排序。
4. **确定性固定步长异步管线**：通过 `FPhysicsSolverBase`、`FChaosResultsManager` 双通道 2-Step 滞后插值与 `FProxyInterpolationBase` 回滚误差衰减，将可变帧率 Game Thread（GT）与固定步长 Async Physics Thread（PT）彻底解耦，原生支撑 `NetworkPhysics` 与 `ChaosMover` 的网络预测回滚。

---

## 2. 代码架构与真实文件布局

### 2.1 目录树（`[UE5.10]`）

```text
Engine/Source/Runtime/Experimental/Chaos/
├── Chaos.Build.cs
├── Public/Chaos/
│   ├── PBDRigidsEvolutionGBF.h          # 世界级 9 步刚体演化器
│   ├── PBDRigidsSOAs.h                  # SoA 刚体粒子存储池
│   ├── AABBTree.h                       # 动态/静态层次 BVH + 脏元素网格 + 分帧重建
│   ├── ISpatialAcceleration.h           # BroadPhase 与 SceneQuery 统一接口
│   ├── GJK.h / EPA.h                    # 窄相 GJK / EPA / 保守射线扫掠
│   ├── PBDJointConstraints.h            # 6-DOF 关节约束容器与句柄
│   ├── Evolution/
│   │   ├── SolverBody.h                 # FSolverBody (LWC+FP32 热区) & FConstraintSolverBody
│   │   ├── ConstraintGroupSolver.h      # 岛组四阶段求解 & Fused-Wave 调度
│   │   ├── SolverPartitionManager.h     # 图着色 / 空间片区划分 / Fused-Wave 参数
│   │   └── IterationSettings.h          # Position / Velocity / Projection 迭代配置
│   ├── Collision/
│   │   ├── ContactPoint.h               # TContactPoint / FManifoldPoint (8-bit FFlags)
│   │   ├── ConvexContactPoint.h         # TConvexContactPoint / FConvexFeature
│   │   ├── ConvexContactPointUtilities.h# 轴投影与凸特征提取
│   │   ├── PBDCollisionConstraint.h     # 碰撞约束与材质/BoundsTestFlags
│   │   ├── PBDCollisionSolver.h         # FPBDCollisionSolverManifoldPoint (272 B)
│   │   └── PBDCollisionContainerSolver.h# 接触容器求解与 Shock Propagation
│   ├── Joint/
│   │   └── PBDJointSolverGaussSeidel.h  # 3x3 Delassus 硬约束 + 软 XPBD 关节求解器
│   ├── Character/
│   │   ├── CharacterGroundConstraint.h          # 角色地面约束容器/句柄
│   │   └── CharacterGroundConstraintSettings.h  # 地面约束静态设置与每帧动态目标
│   ├── Island/
│   │   ├── IslandManager.h              # FPBDIslandParticle / FPBDIslandConstraint / 岛管理
│   │   └── IslandGroup.h / IslandGroupManager.h # 并行岛组分配与求解入口
│   └── Framework/
│       ├── PhysicsSolverBase.h          # Async Tick 累计、TGraphTask 链、EAsyncBlockMode
│       └── ChaosResultsManager.h        # PT->GT 多通道双步插值与 Resim 目标管理
└── Private/Chaos/
    ├── PBDRigidsEvolutionGBF.cpp
    ├── CollisionOneShotManifolds.cpp    # 凸包-凸包单次流形裁剪与 4 点面积最大化约简
    ├── AABBTree.cpp
    ├── Evolution/ConstraintGroupSolver.cpp
    ├── Evolution/SolverPartitionManager.cpp
    ├── Collision/PBDCollisionSolver.cpp / PBDCollisionContainerSolver.cpp / PBDCollisionSolver.ispc
    ├── Joint/PBDJointSolverGaussSeidel.cpp
    ├── Character/CharacterGroundConstraintSolver.{h,cpp}
    ├── Island/IslandManager.cpp
    └── Framework/PhysicsSolverBase.cpp / ChaosResultsManager.cpp
```

### 2.2 核心源文件职责矩阵

| 源文件（相对 `Engine/Source/Runtime/Experimental/Chaos/`） | 核心类 / 函数 | 工程职责 |
| :--- | :--- | :--- |
| `Private/Chaos/PBDRigidsEvolutionGBF.cpp` | `FPBDRigidsEvolutionGBF::Advance`, `AdvanceOneTimeStepImpl`, `Integrate`, `ApplyKinematicTargets`, `UpdateInertiaConditioning` | 驱动单步 9 阶段刚体物理管线、子步拆分、外力/陀螺仪积分、惯量条件化与休眠/破碎更新 |
| `Public/Chaos/Evolution/SolverBody.h` | `FSolverBody`, `FConstraintSolverBody`, `SetImplicitVelocity`, `ApplyCorrections` | LWC 双精度位姿与 FP32 求解热区分离；逐约束质量/惯量/ShockPropagation 缩放装饰器 |
| `Private/Chaos/Evolution/ConstraintGroupSolver.cpp` | `FPBDConstraintGroupSolver::BuildFusedSchedule`, `FusedParticipate`, `ApplyConstraintsFusedWaves` | 岛组内跨容器（碰撞/关节/角色地面）四阶段迭代与无锁自旋波次并行调度 |
| `Private/Chaos/Collision/PBDCollisionSolver.cpp` & `PBDCollisionContainerSolver.cpp` | `FPBDCollisionSolver`, `ApplyFrictionCone`, `ApplyVelocityCorrection` | 位置阶段法向推离、静/动库仑摩擦锥投影、Split-Impulse、速度恢复系数与 Shock Propagation |
| `Private/Chaos/CollisionOneShotManifolds.cpp` | `ConstructConvexConvexOneShotManifold`, `ClipVerticesAgainstPlane`, `ReduceManifoldContactPoints` | 基于 GJK/EPA 热启动的参考/入射面选择、Sutherland-Hodgman 裁剪与 4 点面积最大化流形约简 |
| `Public/Chaos/GJK.h` & `EPA.h` | `FGeomGJKHelperSIMD`, `GJKIntersectionSimd`, `GJKPenetrationWarmStartable`, `EPA<T>`, `GJKRaycast` | 窄相距离/穿透深度求解、保守射线扫掠与无堆分配栈上 EPA 多面体扩张 |
| `Private/Chaos/Joint/PBDJointSolverGaussSeidel.cpp` | `FPBDJointSolver::ApplyPointPositionConstraintDD`, `ApplyPositionConstraintSoft`, `ApplyRotationConstraintSoftDD` | 6-DOF 硬 3-DOF Delassus 矩阵求解、XPBD 软弹簧/阻尼驱动与 60 Hz 容差缩放 |
| `Private/Chaos/Character/CharacterGroundConstraintSolver.cpp` | `FCharacterGroundConstraintSolver::SolveCorrectionSingleBody`, `SolvePositionSingleBody/TwoBody` | 角色高度维持、直立 Swing 力矩、地面水平驱动/陡坡摩擦裁剪与竖直 Twist 朝向四重耦合求解 |
| `Public/Chaos/AABBTree.h` & `Private/Chaos/AABBTree.cpp` | `TAABBTree`, `TAABBTreeNode<T>`, `TAABBTreeLeafArray`, `ProgressAsyncTimeSlicing` | 动态/静态双树、4-wide SIMD 重叠/扫掠查询、脏元素空间哈希网格与毫秒预算分帧异步重建 |
| `Private/Chaos/Island/IslandManager.cpp` | `FPBDIslandManager`, `AssignIslandLevels`, `UpdateParticleSleepMetrics` | 持久化约束图、BFS 层级分配、EMA 休眠检测、LSD 基数边排序与 Partial Island Sleep/Wake |
| `Private/Chaos/Framework/PhysicsSolverBase.cpp` & `ChaosResultsManager.cpp` | `FPhysicsSolverBase::AdvanceAndDispatch_External`, `FChaosResultsChannel::PullAsyncPhysicsResults_External` | GT 固定步累计、4 阶段 TaskGraph 串行链、2-step 滞后插值与回滚误差平滑 |

### 2.3 关键数据结构与内存/位域布局

| 结构体与源码锚点 | 关键成员与精确布局 | 字节 / 对齐 / 精度 | 设计意图 |
| :--- | :--- | :--- | :--- |
| **`FSolverBody::FState`** (`SolverBody.h:448-526`) | 位置热区 `alignas(16) DP, DQ`（FP32）；速度热区 `alignas(16) V, W`（FP32）；世界逆惯量 `InvI`（FP32 $3\times 3$）；LWC 姿态 `RoM, R, Q`（FP64 `FRotation3` 16B 对齐）与 `CoM, X, P`（FP64 `FVec3`）；局部对角逆惯量 `InvILocal` + `InvM`（FP32）；Split-Impulse 累加器 `CP, CQ`（FP32）；图深度 `int32 Level`（4 B） | FP64 世界位姿 + FP32 增量热区（`CHAOS_CONSTRAINTSOLVER_LOWPRECISION = 1`） | 保持 LWC 大世界精度同时规避 AVX2 缺乏双精度快速 `rsqrt` 瓶颈；`PrefetchPositionSolverData()` 从 `&State.DP` 预取 32 B，`PrefetchVelocitySolverData()` 从 `&State.V` 预取 32 B |
| **`FConstraintSolverBody`** (`SolverBody.h:543-685`) | `FSolverBody* Body` + `FSolverReal InvMScale, InvIScale, ShockPropagationScale` | 8 B 指针 + 12 B 缩放因子 | 装饰器模式：有效逆质量动态返回 $(\text{ShockPropagationScale}\cdot\text{InvMScale})\cdot\text{Body->InvM}()$，使同一刚体在不同约束下拥有独立质量权重 |
| **`FPBDCollisionSolverManifoldPoint`** (`PBDCollisionSolver.h:35-98`) | 接触相对点 `RelativeContactPoints[2]`、正交基 `N, U, V`、三轴初始分离、法向目标速度、6 组力臂叉积 `RxN/U/V`、6 组角响应 `InvI*(RxAxis)`、3 个有效质量、7 个累计推离/冲量标量、`StaticFrictionRatio` + 1 字节 4-bit `FFlags`（`bDisablePositionSolve:1`, `bDisableVelocitySolve:1`, `bDisableFriction:1`, `bSplitImpulse:1`） | **272 字节/接触点**（见 `PBDCollisionContainerSolver.cpp:45`）；`static_assert(sizeof(FFlags) == 1)` | 预计算全部 Jacobian 与 Delassus 标量，内循环零矩阵乘法；`CollisionScratchUninitialized=1` 可跳过每点 272 B 零初始化 |
| **`FManifoldPoint::FFlags`** (`ContactPoint.h:105-126`) | `bDisabled:1`, `bWasRestored:1`, `bWasReplaced:1`, `bHasStaticFrictionAnchor:1`, `bInitialContact:1`, `bDisablePositionSolve:1`, `bDisableVelocitySolve:1`, `bDisableFriction:1` | **1 字节（8 bits 满占）** | 记录流形跨帧复用、边缘裁剪禁用与静摩擦锚点恢复状态 |
| **`FImplicitBoundsTestFlags`** (`PBDCollisionConstraint.h:138-151`) | `bEnableAABBCheck:1`, `bEnableOBBCheck0:1`, `bEnableOBBCheck1:1`, `bEnableDistanceCheck:1`, `bEnableManifoldUpdate:1`, `bIsProbe:1` | **1 字节（6 bits）** | MidPhase 按几何组合裁剪冗余包围盒测试 |
| **`TAABBTreeNode<T>`** (`AABBTree.h:648-711`) | `TAABB<T,3> ChildrenBounds[2]`（FP64 共 96 B）、`int32 ChildrenNodes[2]`、`int32 ParentNode`（12 B）、`bool bLeaf:1`, `bool bDirtyNode:1` | ~112 B 紧凑节点 | 内联双子节点 AABB，访问子节点包围盒无需二次指针解引用 |
| **`FAABBTreePayloadInfo`** (`AABBTree.h:720-730`) | `GlobalPayloadIdx`, `DirtyPayloadIdx`, `LeafIdx`, `DirtyGridOverflowIdx`, `NodeIdx`（5 个 `int32`） | 20 B | 反向索引映射表，实现动态元素 $O(1)$ 原地增量更新与移除 |
| **`FPBDIslandParticle`** (`IslandManager.h:41-146`) | 7-bit 位域 `uint32 Bits`（`bIsDynamic`, `bIsSleeping`, `bIsMoving`, `bNeedsResim`, `bWasUpdated`, `bWasProcessed`, `bWasTransformSetExplicitly`）、`Level`、`VisitEpoch`、三组平方速度阈值（Sleep/Wake/Disable）与 `SleepCounterThreshold` | 持久化图顶点 | `VisitEpoch` 免清零 BFS 遍历；持久化图避免每帧重建连通分量 |

---

## 3. 核心算法原理与数学公式

### 3.1 子步积分、隐式速度推导与一阶 Padé 四元数归一化

`FPBDRigidsEvolutionGBF::Advance(Dt, MaxStepDt, MaxSteps)` 将外部步长均分为 $N_{\text{steps}}$ 个子步：

$$N_{\text{steps}} = \operatorname{clamp}\!\left(\left\lceil \frac{\Delta t}{\Delta t_{\max}} \right\rceil,\; 1,\; N_{\max}\right), \qquad \Delta t_{\text{step}} = \frac{\Delta t}{N_{\text{steps}}}, \qquad f_{\text{step}} = \frac{k + 1}{N_{\text{steps}}}$$

在 `Integrate(Dt)` 中，先计算线性与角阻尼因子 $m_v = \max(0, 1 - d_v\Delta t)$、$m_\omega = \max(0, 1 - d_\omega\Delta t)$，执行半隐式欧拉速度更新（默认先加外力加速度再乘阻尼，若 `p.Chaos.Solver.ApplyDragBeforeVelocityIntegration=1` 则顺序反转）：

$$\mathbf{V} \leftarrow \left(\mathbf{V} + \mathbf{a}\Delta t + \Delta\mathbf{V}_{\text{imp}}\right) m_v, \qquad \mathbf{W} \leftarrow \operatorname{ClampSpeed}\!\left(\operatorname{GyroAdjust}(\mathbf{R}_{\text{CoM}}, \mathbf{I}, \mathbf{W}, \Delta t) \cdot m_\omega,\; \omega_{\max}\right)$$

默认角速度硬限幅 $\omega_{\max} = 1000\text{ rad/s}$（`p.HackMaxAngularVelocity = 1000.f`）。随后预测质心姿态并将包围盒沿速度反方向扫掠膨胀 $\Delta \mathbf{B}_v = (-M_v\Delta t)\mathbf{V}$：

$$\mathbf{P}_{\text{CoM}} = \mathbf{X}_{\text{CoM}} + \mathbf{V}\Delta t, \qquad \mathbf{Q}_{\text{CoM}} = \operatorname{IntegrateRotation}(\mathbf{Q}_{\text{CoM}}, \mathbf{W}, \Delta t)$$

完成 $N_{\text{pos}}$ 轮位置阶段约束迭代后，`FSolverBody::SetImplicitVelocity(Dt)`（`SolverBody.h:143-151`）将位置修正换算为隐式速度增量，并严格剥离 Split-Impulse 累加器 $(\mathbf{C}_P, \mathbf{C}_Q)$ 以避免初始去穿透向刚体注入虚假反弹动能：

$$\mathbf{V} \leftarrow \mathbf{V} + \frac{\Delta\mathbf{P} - \mathbf{C}_P}{\Delta t}, \qquad \mathbf{W} \leftarrow \mathbf{W} + \frac{\Delta\mathbf{Q} - \mathbf{C}_Q}{\Delta t}$$

速度阶段结束后，`FSolverBody::ApplyCorrections()` 将位移回写至 $\mathbf{P}$，旋转四元数使用无开方的一阶 **Padé 近似归一化**（`SolverBody.h:57-77`）规避双精度 `sqrt` 瓶颈（最终回写 SOA 前执行精确归一化防漂移）：

$$\hat{q} \approx q \cdot \frac{2}{1 + \|q\|^2}$$

### 3.2 PBD/XPBD 接触、静/动库仑摩擦锥、恢复系数与 Shock Propagation

对一对刚体在接触力臂 $\mathbf{r}_0, \mathbf{r}_1$ 处沿世界正交基 $\mathbf{a} \in \{\mathbf{N}, \mathbf{U}, \mathbf{V}\}$ 的广义逆质量与有效质量：

$$w_a = m_0^{-1} + (\mathbf{r}_0 \times \mathbf{a})^\top \mathbf{I}_0^{-1} (\mathbf{r}_0 \times \mathbf{a}) + m_1^{-1} + (\mathbf{r}_1 \times \mathbf{a})^\top \mathbf{I}_1^{-1} (\mathbf{r}_1 \times \mathbf{a}), \qquad M_a = w_a^{-1}$$

1. **位置阶段法向推离与初始穿透限速**：先按 `MaxDepenetrationVelocity` 截断初始穿透深度 $\phi_{\text{init}} \leftarrow \min(\phi_{\text{init}} + v_{\text{depen},\max}\Delta t, 0)$，计算单边法向推离 $\Delta p_N^{\text{raw}} = -k_{\text{stiff}}(\delta_N - \phi_{\text{init}})M_N$ 并投影满足 $p_N^{\text{net}} + \Delta p_N \ge 0$。启用 `Flags.bSplitImpulse` 时，增量写入 $(\mathbf{C}_P, \mathbf{C}_Q)$ 且不累加至 `NetPushOutNormal`。
2. **位置阶段库仑摩擦锥与静/动摩擦切换（`ApplyFrictionCone`）**：切向刚度取 $k_f = k_{\text{stiff}} \cdot k_{\text{sf}}$（默认 $k_{\text{sf}} = 0.5$，`p.Chaos.PBDCollisionSolver.Position.StaticFriction.Stiffness`）。计算试探切向累计推离：

$$\Delta p_U = -k_f M_U \delta_U, \qquad \Delta p_V = -k_f M_V \delta_V, \qquad p_{N,\max} = \max\!\left(p_{\min},\; p_N^{\text{net}} + p_{N,\text{soft}}^{\text{net}}\right)$$

$$\mathbf{p}_T^{\text{net}} = \left(p_U^{\text{net}} + \Delta p_U,\; p_V^{\text{net}} + \Delta p_V\right)$$

当 $\|\mathbf{p}_T^{\text{net}}\|^2 > (\mu_s p_{N,\max})^2$ 时判定突破静摩擦，立即回缩至**动摩擦锥**半径 $\mu_d p_{N,\max}$，并记录回缩比供 Scatter 阶段拉回静摩擦锚点以消除切换抖动：

$$\gamma = \frac{\mu_d p_{N,\max}}{\|\mathbf{p}_T^{\text{net}}\|}, \qquad \mathbf{p}_T^{\text{net}} \leftarrow \gamma\,\mathbf{p}_T^{\text{net}}, \qquad \text{StaticFrictionRatio} \leftarrow \gamma$$

3. **速度阶段恢复系数与耦合动摩擦（`ApplyVelocityCorrection`）**：若法向接近速度满足 $v_N < -v_{\text{restitution\_thresh}}\Delta t$，则 $v_N^{\text{target}} = -e v_N$（开启 `RestitutionUsePreIntegrateVelocity` 时先扣除外力加速度分量 $(\mathbf{a}_0 - \mathbf{a}_1)\Delta t\cdot\mathbf{N}$）。速度阶段法向冲量满足带下界的单边投影：

$$\Delta j_N = -k_{\text{stiff}} M_N \left(v_N - v_N^{\text{target}}\right), \qquad j_N^{\text{net}} + \Delta j_N \ge j_{N,\min} = \min\!\left(0,\; -\frac{p_N^{\text{net}} + p_{N,\text{soft}}^{\text{net}}}{\Delta t}\right)$$

该下界允许速度阶段施加有界负冲量，精确抵消位置推离带来的过冲速度，同时保证总法向冲量非负。切向动摩擦锥融合位置推离与速度冲量：

$$J_N^{\text{tot}} = j_N^{\text{net}} + \frac{p_N^{\text{net}} + p_{N,\text{soft}}^{\text{net}}}{\Delta t}, \qquad J_{T,\max} = \mu_d \max\!\left(\frac{p_{\min}}{\Delta t},\; J_N^{\text{tot}}\right)$$

将总切向冲量 $\mathbf{J}_T^{\text{tot}} = \mathbf{j}_T^{\text{net}} + \mathbf{p}_T^{\text{net}}/\Delta t + \Delta\mathbf{j}_T$ 裁剪至圆盘 $\|\mathbf{J}_T^{\text{tot}}\| \le J_{T,\max}$（开启 `p.Chaos.Solver.Use1DFriction=1` 时退化为沿相对切速方向的 1D 投影）。

4. **Shock Propagation（冲击传播）**：`IslandManager::AssignIslandLevels` 从所有静态/运动学刚体出发做 BFS 赋予接触图深度 `Level`。在最后 `NumPositionShockPropagationIterations` / `NumVelocityShockPropagationIterations` 轮迭代中，对 $\text{Level}_0 \ne \text{Level}_1$ 的双动态接触，对较低层级（靠近地面）刚体施加缩放系数（`PBDCollisionSolver.cpp:34,47`）：

$$\text{ShockPropagationScale} = \text{MinInvMassScale} = 0.77$$

在不冻结底层刚体的前提下显著提高堆叠底部等效惯量，防止高塔底层塌陷穿模。

### 3.3 关节 XPBD 约束与 `FCharacterGroundConstraint` 四重耦合

1. **6-DOF 关节求解器（`PBDJointSolverGaussSeidel.cpp`）**：
   - **60 Hz 容差缩放**：$\text{ToleranceScale} = \min(1, 3600\Delta t^2)$，确保高帧率子步下误差阈值与 60 Hz 一致。
   - **硬 3-DOF 点约束（`ApplyPointPositionConstraintDD`）**：组装耦合 $3\times 3$ Delassus 矩阵并一次联立求解，消除三轴逐次 Gauss-Seidel 滞后：

$$\mathbf{M}_i = m_i^{-1}\mathbf{I}_3 - [\mathbf{r}_i]_\times \mathbf{I}_i^{-1} [\mathbf{r}_i]_\times, \qquad \Delta\mathbf{X} = k_{\text{stiff}}(\mathbf{M}_0 + \mathbf{M}_1)^{-1}(\mathbf{c}_1 - \mathbf{c}_0)$$

   - **软线性/角向 XPBD 驱动与限位**：设轴向广义逆质量 $w$（线性 $w = m_0^{-1} + \mathbf{a}_0^\top\mathbf{I}_0^{-1}\mathbf{a}_0 + m_1^{-1} + \mathbf{a}_1^\top\mathbf{I}_1^{-1}\mathbf{a}_1$，角向 $w = \mathbf{n}^\top(\mathbf{I}_0^{-1} + \mathbf{I}_1^{-1})\mathbf{n}$）；`AccelerationMode` 下 $m_{\text{scale}} = 1/w$（或 $1/(m_0^{-1}+m_1^{-1})$），`ForceMode` 下 $m_{\text{scale}} = 1$。定义无量纲刚度 $S = m_{\text{scale}} k\Delta t^2$、阻尼 $D = m_{\text{scale}} c\Delta t$：

$$\Delta\lambda = \omega_{\text{solver}} \frac{S\cdot C - D\left(v_{\text{target}}\Delta t + \Delta\mathbf{x}_{\text{rel}}\cdot\mathbf{n}\right) - \lambda}{(S + D)w + 1}, \qquad \lambda \leftarrow \operatorname{clamp}\!\left(\lambda + \Delta\lambda,\; -F_{\max}\Delta t^2,\; +F_{\max}\Delta t^2\right)$$

2. **`FCharacterGroundConstraint` 四重耦合约束（`CharacterGroundConstraintSolver.cpp`）**：`GatherInput` 先将 `GroundInvM / CharacterInvM` 上限钳制于 `MaxCharacterGroundMassRatio`（避免轻动态地面被踩飞），并静态绑定单刚体/双刚体函数指针（消除热循环分支），随后耦合求解 4 个子约束：
   - **单边法向地面支撑**：去穿透写入 `CP`，高度维持与竖直阻尼 `DampingFactor` 写入 `DP`，满足单边不等式 $\mathbf{n}\cdot(\Delta\mathbf{p}_c - \Delta\mathbf{p}_g - \Delta\mathbf{q}_g\times\mathbf{r}_g) + E_{0,\text{proj}} < 0$；
   - **直立 Swing 力矩**：将旋转后角色竖直轴 $\hat{\mathbf{u}}_c' = \operatorname{normalize}(\hat{\mathbf{u}}_c + \Delta\mathbf{q}_c\times\hat{\mathbf{u}}_c)$ 与世界竖直轴 $\hat{\mathbf{u}}$ 的叉积角误差投影为角冲量，上限为 `SwingTorqueLimit * Dt^2`（默认 `5000.0`）；
   - **水平驱动与陡坡摩擦裁剪**：若表面可行走（$\hat{\mathbf{u}}\cdot\mathbf{n} > \cos\theta_{\text{walk}}$，默认 `0.633`），径向冲量上限为 $\max(F_{\text{radial},\max}\Delta t^2,\; M_T\cdot\text{RadialForceMotionTargetScaling}\cdot\|\mathbf{e}\|)$（默认 `RadialForceLimit = 1500.0`）；否则剥离上坡驱动分量并钳制至 `FrictionForceLimit * Dt^2`（默认 `100.0`），双体反作用按 `MotionTargetMassBias` 分配；
   - **竖直 Twist 朝向**：沿 $\hat{\mathbf{u}}$ 求解目标转角误差，上限 `TwistTorqueLimit * Dt^2`（默认 `1000.0`）。

### 3.4 窄相 GJK/EPA、保守射线扫掠与凸包单次流形裁剪

1. **GJK 与 EPA（`GJK.h`, `EPA.h`）**：`FGeomGJKHelperSIMD` 使用函数指针 `SupportCoreSimd` 替代两两模板笛卡尔积（消除 ~2000 份模板膨胀）。`GJKIntersectionSimd` 最多迭代 32 轮（几何尺寸 $> 10^5\text{ cm}$ 时自动升至 FP64），发现分离轴即早退：

$$\mathbf{v}\cdot\mathbf{w} > r_A + r_B + 10^{-6}\epsilon_{\text{scale}}$$

`GJKPenetrationWarmStartable` 在外包 Margin 收敛判据 $\mathbf{v}\cdot\mathbf{w} > (1 - 10^{-4})d$ 不成立且核心距离 $d < 10^{-3}$ 时，将 4 顶点单纯形移交栈上 `TEPAWorkingArray<32>` 驱动的 `EPA<T>`（退化面面积阈值 FP32 为 $10^{-16}$、FP64 为 $10^{-32}$），输出最终穿透深度与表面点：

$$\text{Penetration} = d_{\text{EPA}} + r_A + r_B, \qquad \mathbf{p}_A = \mathbf{c}_A + \mathbf{n}\,r_A, \qquad \mathbf{p}_B = \mathbf{c}_B - \mathbf{n}\,r_B$$

`GJKRaycast` 采用 Gino van den Bergen 保守射线步进，当 $\mathbf{v}\cdot(\mathbf{x} - \mathbf{p}) > 0$ 且 $\mathbf{v}\cdot\mathbf{d} < 0$ 时以分离超平面交点更新步进参数 $\lambda \leftarrow \lambda - (\mathbf{v}\cdot\mathbf{w})/(\mathbf{v}\cdot\mathbf{d})$，直至 $\|\mathbf{v}\|^2 < 10^{-6}$。

2. **凸包单次流形生成与 4 点面积最大化约简（`CollisionOneShotManifolds.cpp:269-356, 821-1045`）**：
   - 先运行热启动 `GJKContactPointMargin` 获取最深穿透点及支撑顶点索引；
   - 分别选取与分离方向最反向的参考面与入射面，对凸体 2 施加 `SmallBiasToPreventFeatureFlipping = 0.002f` 防止相邻帧参考面翻转；
   - 若为面接触，使用 Sutherland-Hodgman 算法（`ClipVerticesAgainstPlane`）将入射面多边形依次针对参考面所有侧平面裁剪；
   - 当裁剪后顶点数 $> 4$ 时，`ReduceManifoldContactPoints` 在分离平面坐标系（$Z$ 轴为分离法线）下以 $O(N)$ 贪心策略选出 4 个最大稳定支撑点：① 穿透最深点 $P_0 = \arg\min_i z_i$；② 2D 投影距 $P_0$ 最远点 $P_1 = \arg\max_i \|(P_i - P_0)_{xy}\|^2$；③ 与边 $\overline{P_0 P_1}$ 构成最大有符号面积三角形的点 $P_2$（若面积为负则交换 $P_0, P_1$ 保持统一绕序）；④ 与三角形 $(P_0, P_1, P_2)$ 任一条有向边构成最大正面积的点 $P_3$。

### 3.5 `TAABBTree` 宽相空间加速、EMA 休眠与 2-Step 异步插值

1. **`TAABBTree`（`AABBTree.h`, `AABBTree.cpp`）**：
   - **建树与查询**：沿元素中心方差最大轴（`SplitOnVarianceAxis=1`）与均值中心（`SplitAtAverageCenter=1`）划分；动态树叶容量默认 `8`，节点盒膨胀 `DynamicTreeBoundingBoxPadding = 5.0 cm` 与叶膨胀率 `10%`（`0.1f`）吸收高频微动。`OverlapFast` 采用 4-wide SIMD FP64 批量相交；`Sweep` 将查询半尺寸叠加至节点 AABB 构造闵可夫斯基膨胀盒 $[\mathbf{B}_{\min} - \mathbf{e}_q,\; \mathbf{B}_{\max} + \mathbf{e}_q]$ 并直接复用 `Bounds.RaycastFast`。
   - **脏元素网格与分帧重建**：移动体先注册入脏空间哈希网格（默认单元 `1000 cm`、单格上限 `32`、跨越超 `16` 格溢出至 `DirtyGridOverflow`、单次查询超 `340` 格退化线性扫描）；后台完整重建通过 `ProgressAsyncTimeSlicing` 受时间预算 `MaxProcessingTimePerSliceSeconds = 0.001 s`（1 ms）分帧推进后原子替换树句柄。
2. **岛休眠、排序键与 Partial Island Sleep（`IslandManager.cpp`）**：
   - 持久化约束边排序键 $\text{SortKey} = (\text{uint64}(\text{Level}) \ll 32) \mid \text{uint64}(\text{LevelSortKey})$，边数达 `p.Chaos.Solver.Island.RadixEdgeSortMin` 时切换精确 LSD 基数排序；
   - 隐式速度经 EMA 平滑（默认平滑率 $\alpha_s = 0.3$，`p.Chaos.SmoothedPositionLerpRate`）：

$$\mathbf{V}_{\text{imp}} = \frac{\mathbf{P} - \mathbf{X}}{\Delta t}, \qquad \mathbf{V}_{\text{smooth}} \leftarrow \operatorname{Lerp}\!\left(\mathbf{V}_{\text{smooth}},\; \mathbf{V}_{\text{imp}},\; 0.3\right)$$

   连续 `20` 帧低于 `LinearSleepThreshold = 0.001 cm/s` 与 `AngularSleepThreshold = 0.0087 rad/s`（$\approx 0.5^\circ/\text{s}$）即休眠。开启 `p.Chaos.Solver.Sleep.PartialIslandSleep` 后，当静止节点占比 $\ge 0.1$ 且连续持续 `10` 步时允许单岛内部分静止节点休眠；唤醒信号沿更高 `Level` 传播且动量按 `0.3` 衰减，步后速度变化平方超 `20.0^2` 触发二次唤醒。
3. **Async 固定步长与 2-Step 滞后插值（`PhysicsSolverBase.cpp`, `ChaosResultsManager.cpp`）**：
   GT 按固定步 $\Delta t_{\text{async}}$ 累计派发 $N_{\text{steps}} = \lfloor T_{\text{acc}} / \Delta t_{\text{async}} \rfloor$ 步，结果拉取滞后 `p.AsyncInterpolationMultiplier = 2.0` 个固定步（第二通道额外延迟 `p.SecondChannelDelay = 0.05 s`），插值系数 $\alpha = \min(1, (t_{\text{results}} - t_{\text{start}})/(t_{\text{end}} - t_{\text{start}}))$，`FSingleParticlePhysicsProxy::PullFromPhysicsState` 叠加回滚误差平滑项 $\mathbf{E}_X(\alpha), \mathbf{E}_R(\alpha)$：

$$\mathbf{X}_{\text{target}} = \operatorname{Lerp}(\mathbf{X}_{\text{prev}}, \mathbf{X}_{\text{next}}, \alpha) + \mathbf{E}_X(\alpha), \qquad \mathbf{R}_{\text{target}} = \operatorname{Lerp}(\mathbf{R}_{\text{prev}}, \mathbf{R}_{\text{next}}, \alpha)\cdot\mathbf{E}_R(\alpha)$$

---

## 4. 运行逻辑与执行流

### 4.1 `FPBDRigidsEvolutionGBF` 单子步 9 阶段流水线与 Fused-Wave 求解

每个子步严格按 `AdvanceOneTimeStepImpl` 的 9 个阶段推进，并在第 8 阶段按岛组（IslandGroup）展开四步求解：

```mermaid
flowchart TD
  S1["1. ReleasePendingIndices 与 PreIntegrateCallback (含 ChaosMover 预步进)"] --> S2["2. Integrate: 外力/阻尼/陀螺仪/半隐式预测与速度包围盒膨胀"]
  S2 --> S3["3. ApplyKinematicTargets: 子步 Lerp/Slerp 与有限差分速度"]
  S3 --> S4["4. PostIntegrate: 更新约束位置态与空间加速结构增量更新"]
  S4 --> S5["5. 碰撞检测: TAABBTree BroadPhase -> MidPhase -> GJK/EPA 与 OneShot 流形"]
  S5 --> S6["6. TransferJointCollisions -> InertiaConditioning -> CCD 扫掠 -> 碰撞修改器"]
  S6 --> S7["7. ConstraintGraph: 岛连通分量、BFS Level、LSD 边排序与 IslandGroup 分组"]
  S7 --> S8["8. IslandGroupManager.Solve (并行岛组 / Fused-Wave 原子波次)"]
  S8 --> S8A["8a. Position 迭代 N_pos 轮 (法向推离 + 静/动摩擦锥 + ShockProp)"]
  S8A --> S8B["8b. SetImplicitVelocity (剥离 Split-Impulse CP/CQ)"]
  S8B --> S8C["8c. Velocity 迭代 N_vel 轮 (恢复系数 + 耦合动摩擦)"]
  S8C --> S8D["8d. ApplyCorrections (Pade 归一化) -> Projection 迭代 N_proj 轮"]
  S8D --> S9["9. ProjectCCD -> EMA/Partial Island Sleep -> Clustering -> Rewind 快照"]
```

在 `ApplyConstraintsFusedWaves`（`ConstraintGroupSolver.cpp:656-835`）中，`BuildFusedSchedule` 先将所有约束容器的串行颜色/片区批次和刚体更新批次展平为线性波次表 `FusedWaves` 与工作单元表 `FusedUnits`；随后仅派发一次最多 `Min(MaxUnits - 1, NumWorkers - 1)` 个长生命周期 Helper Task，所有线程在 `FusedParticipate()` 中通过 `InterlockedIncrement(&FusedClaimed[WaveIndex])` 无锁抢占工作单元，最后一个完成当前波次（`InterlockedIncrement(&FusedDone[WaveIndex]) == Wave.NumUnits`）的线程原子推进 `FusedWaveIndex`，其余等待线程先自旋 `4096` 次 `YieldCycles(64)` 再退让线程片，大幅削减波次间的 TaskGraph 调度抖动。

### 4.2 GT ↔ PT 异步固定步长与双步插值时序

```mermaid
sequenceDiagram
  autonumber
  participant GT as Game Thread (GT)
  participant MQ as Marshalling Queue (FPushPhysicsData)
  participant PT as Async Physics Thread (CPrio_FPhysicsTickTask)
  participant RM as FChaosResultsManager (Dual Channel)

  GT->>GT: 收集脏代理/外力/输入 (UAsyncPhysicsInputComponent 冗余 4)
  GT->>MQ: AdvanceAndDispatch_External -> PushPhysicsState (累计 N_steps 个 AsyncDt)
  MQ->>PT: 派发严格串行依赖 TGraphTask 链
  PT->>PT: FPhysicsSolverRewindTask (按需网络回滚重演, RewindBeforeAdvance=1)
  PT->>PT: FPhysicsSolverProcessPushDataTask (消费 GT 脏数据并准备步进)
  opt 存在冻结 GT 预回调
    PT->>GT: FPhysicsSolverFrozenGTPreSimCallbacks (受 FFrozenGameThreadContextScope 保护)
  end
  loop N_steps 次固定步长 AsyncDt
    PT->>PT: PreAdvanceCallback (ChaosMover / UAFMoverChaosHost)
    PT->>PT: FPBDRigidsEvolutionGBF::AdvanceOneTimeStepImpl (9 阶段)
    PT->>RM: 发布不可变时间戳快照 (FPullPhysicsData)
  end
  GT->>RM: PullAsyncPhysicsResults_External (滞后 2*AsyncDt, 按 EAsyncBlockMode 阻塞策略)
  RM->>GT: 返回 (Prev, Next) + alpha -> Lerp/Slerp + InterpData 回滚误差衰减
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖

核实自 `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Chaos.Build.cs` `` 与 `ChaosCore.Build.cs`、`PhysicsCore.Build.cs`：

| 模块 | 依赖类别 | 依赖模块列表 | 核心作用 |
| :--- | :--- | :--- | :--- |
| **`Chaos`** | `PublicDependencyModuleNames` | `AutoRTFM`, `Core`, `CoreUObject`, `ChaosCore`, `IntelISPC`, `TraceLog`, `Voronoi`, `GeometryCore`, `ChaosVDRuntime`, `TraceBasedDebuggers`, `NNE` | 基础并发/容器、ISPC 向量内核、破碎 Voronoi、`ChaosVisualDebugger` 追踪、`FMLLevelSet` NNE 推理 |
| **`Chaos`** | `PrivateDependencyModuleNames` | `Eigen`, `MeshDescription` | 矩阵特征/线性代数分解与网格描述 |
| **`Chaos`** | `PrivateIncludePathModuleNames` | `PhysicsCore` | 接入 `ChaosEngineInterface.h` 桥接材质与物理接口 |
| **`ChaosCore`** | `PublicDependencyModuleNames` | `Core`, `IntelISPC` | 轻量数学基底（`FVec3`, `FRotation3`, `FMatrix33`）与 SIMD 基础设施 |

### 5.2 上下游模块与跨线程契约边界

| 边界方向 | 上游 / 下游模块 | 数据载体与同步原语 | 工程契约 |
| :--- | :--- | :--- | :--- |
| **GT → PT（控制与输入）** | `Engine` (`FPhysScene_Chaos`, `UAsyncPhysicsInputComponent`) → `Chaos` (`FPhysicsSolverBase`) | `FPushPhysicsData` 脏队列、`UAsyncPhysicsData`（`ReplicationRedundancy = 4`）、串行 `TGraphTask` 链 | GT 仅写 External Proxy 并置脏位；PT 绝不直接解引用 `UObject` 或 `AActor` |
| **PT 内部（确定性移动耦合）** | `ChaosMover` (`UChaosMoverSimulation`) / `MoverAnimNext` (`FUAFMoverChaosHost`) ↔ `Chaos` (`FPBDRigidsEvolutionGBF`) | `EventPreSolve` / `PreIntegrateCallback`、`FCharacterGroundConstraintHandle`、`FPBDJointConstraintHandle` | 同线程零锁耦合，角色地面目标与驱动关节在当步直接参与 Fused-Wave 求解，并随 `FRewindData` 同步回滚 |
| **PT → GT（位姿与查询）** | `Chaos` (`FChaosResultsManager`, `TAABBTree`) → `Engine` (`USceneComponent`, `StateStream`) | 按时间戳排序的 `FPullPhysicsData` 双端队列、`EAsyncBlockMode`、原子交换的 `ExternalAccelerationStructure` | GT 以 2-step 滞后拉取插值并平滑吸收 Resim 跳变；GT 场景查询只读锁无关的已发布 `TAABBTree` 快照 |
| **独立并列求解（软体）** | `ChaosCloth` / `ChaosFlesh` 复用 `Chaos` 内核数学与粒子库 | 独立 `FPBDEvolution` / `FDeformableSolver` 与快照碰撞体 | 与主刚体演化隔离，避免软体高频子步阻塞主物理岛求解 |

> **对标 NewRustEngine**：本模块对应本引擎 [`engine-physics`](../../modules/engine-physics.md)（见 [25 Crate 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) 中关于 XPBD 混合求解、Shock Propagation、GJK/EPA 单次流形与 Async 2-step 插值的改进规划）。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 与默认值（源码核实）

| CVar 名称 | 默认值 | 定义锚点（`[UE5.10]`） | 作用说明 |
| :--- | :--- | :--- | :--- |
| `p.Chaos.Solver.Collision.SolverType` | `-1` (Gauss-Seidel) | `PBDRigidsEvolutionGBF.cpp:76` | `-1/0`: Gauss-Seidel；`1`: GS SoA；`2`: Partial Jacobi |
| `p.Chaos.Solver.ApplyDragBeforeVelocityIntegration` | `false` | `PBDRigidsEvolutionGBF.cpp:108-109` | 切换阻尼施加在加速度积分前还是积分后 |
| `p.HackMaxAngularVelocity` | `1000.f` (rad/s) | `PBDRigidsEvolutionGBF.cpp:51-52` | 刚体角速度全局硬上限（`-1` 禁用） |
| `p.Chaos.Solver.PersistentGraph` | `true` | `PBDRigidsEvolutionGBF.cpp:177-178` | 启用持久化约束岛图以减少每帧拓扑重建 |
| `p.Chaos.Solver.PartitionManager.Partitioning` | `0` | `SolverPartitionManager.cpp:19-20` | `0`: 关；`1`: 贪心图着色（最小 `1000` 约束）；`2`: 空间片区划分（默认 `6` 区、最小 `512` 约束） |
| `p.Chaos.Solver.PartitionManager.FusedWaves` | `0` | `SolverPartitionManager.cpp:41-43` | `1`: 启用无锁 Fused-Wave 协同自旋波次求解；`0`: 传统逐单元 TaskGraph 链 |
| `p.Chaos.Solver.PartitionManager.FusedWaveSpinYields` | `4096` | `SolverPartitionManager.cpp:49-51` | Fused-Wave 等待波次切换时的自旋暂停次数阈值 |
| `p.Chaos.PBDCollisionSolver.Position.MinInvMassScale` | `0.77f` | `PBDCollisionSolver.cpp:34,38` | Shock Propagation 底层刚体逆质量/逆惯量缩放系数（速度阶段同源） |
| `p.Chaos.PBDCollisionSolver.Position.StaticFriction.Stiffness` | `0.5f` | `PBDCollisionSolver.cpp:35,39` | 位置阶段静摩擦切向刚度系数 |
| `p.Chaos.Solver.Use1DFriction` | `false` | `PBDCollisionSolver.cpp:58-59` | 退化为沿相对切速方向的 1D 摩擦以换取性能 |
| `p.Chaos.Solver.CollisionScratchUninitialized` | `0` | `PBDCollisionContainerSolver.cpp:46-48` | `1`: 跳过每流形点 272 B 零初始化（精确等价优化） |
| `p.Chaos.Solver.SweepPrefetch` | `0` | `PBDCollisionContainerSolver.cpp:53-55` | Gauss-Seidel 扫描中提前预取后续约束 `FSolverBody` 的步数 |
| `p.Chaos.Solver.Sleep.Enabled` | `true` | `IslandManager.cpp:54-55` | 全局岛休眠开关 |
| `p.Chaos.Solver.Sleep.Defaults.{Linear,Angular,Counter}` | `0.001` / `0.0087` / `20` | `IslandManager.cpp:129-138` | 默认休眠线速、角速与连续静止帧数阈值 |
| `p.Chaos.SmoothedPositionLerpRate` | `0.3f` | `PBDRigidsEvolutionGBF.cpp:64-65` | 休眠检测隐式速度 EMA 平滑率 $\alpha_s$ |
| `p.Chaos.Solver.Sleep.PartialIslandSleep` | `false` | `IslandManager.cpp:58,64` | 实验性局部岛休眠主开关（含 `MinimumMotionlessRatio=0.1`、`MomentumPropagation=0.3`、`PostStepWakeThreshold=20.0`） |
| `p.Chaos.Solver.Island.RadixEdgeSortMin` | `0` | `IslandManager.cpp:61-63` | 岛边数达阈值时改用精确 LSD 基数排序 |
| `p.aabbtree.DirtyElementGridCellSize` | `1000` (cm) | `AABBTree.cpp:9-10` | 脏元素空间哈希网格单元尺寸（单格上限 `32`，最大跨越 `16` 格） |
| `p.aabbtree.MaxProcessingTimePerSliceSeconds` | `0.001f` (1 ms) | `AABBTree.cpp:41-42` | 异步重建 `TAABBTree` 的每帧时间片预算 |
| `p.AsyncInterpolationMultiplier` | `2.0f` | `PhysicsSolverBase.cpp:289-290` | GT 结果拉取滞后固定步数（默认 2 步） |
| `p.SecondChannelDelay` | `0.05f` (s) | `ChaosResultsManager.cpp:278-279` | 第二插值通道的额外时间延迟 |
| `p.Resim.RewindBeforeAdvance` | `1` | `PhysicsSolverBase.cpp:33-34` | 确定性网络回滚任务先于步进任务执行 |
| `p.PhysicsRunsOnGT` | `0` | `PhysicsSolverBase.cpp:110-111` | `1`: 强制物理步进在 GT 运行（调试/兼容模式） |

### 6.2 编译宏与特性开关

- `CHAOS_CONSTRAINTSOLVER_LOWPRECISION=1`（`SolverBody.h:16`）：求解热区强制 FP32 增量与惯量，外部保持 FP64 LWC 世界坐标。
- `CHAOS_INCLUDE_LEVEL_1=1` / `COMPILE_WITHOUT_UNREAL_SUPPORT=0`（`Chaos.Build.cs:37-38`）：启用完整引擎支持与 Chaos 内部头文件层级。
- `CHAOS_MEMORY_TRACKING`（`Chaos.Build.cs:42-49`）：按 Target 配置开启细粒度 Chaos 内存追踪。
- `INTEL_ISPC`（`PBDCollisionSolver.cpp:16-18`）：启用 `PBDCollisionSolver.ispc` 宽向量碰撞约束内核。
- `PHYSICS_THREAD_CONTEXT`（`PhysicsSolverBase.cpp:139-141`）：运行期线程上下文断言守卫（含 `FFrozenGameThreadContextScope` 防止冻结回调误访 GT 脏状态）。

### 6.3 关键源码核实索引

- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Chaos.Build.cs` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/PBDRigidsEvolutionGBF.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Evolution/SolverBody.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Evolution/ConstraintGroupSolver.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Evolution/SolverPartitionManager.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Collision/PBDCollisionSolver.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Collision/PBDCollisionSolver.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Collision/PBDCollisionContainerSolver.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/CollisionOneShotManifolds.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Collision/ContactPoint.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/GJK.h` `` & `` `EPA.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Joint/PBDJointSolverGaussSeidel.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Character/CharacterGroundConstraintSettings.h` `` & `` `Private/Chaos/Character/CharacterGroundConstraintSolver.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/AABBTree.h` `` & `` `Private/Chaos/AABBTree.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Island/IslandManager.h` `` & `` `Private/Chaos/Island/IslandManager.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/Framework/PhysicsSolverBase.cpp` `` & `` `ChaosResultsManager.cpp` ``
