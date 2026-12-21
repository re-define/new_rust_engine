# Unreal Engine 5.10 深度源码审计（二）：Chaos 物理、布料/软体、Mover 2.0 与 UAF 动画体系

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [01 Core/World/Mass/PCG](01-core-world-streaming-crowd.md) · [03 几何/材质/阴影/RHI](03-geometry-material-shadow-rhi.md) · [04 UE6 光照/后处理](04-lighting-lumen-lumenpt-megalights-post.md) · [05 26模块改进方案](05-engine-gap-analysis-and-roadmap.md) · [06 《巫师 4》演示蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)

> **源码基线**：本文所有类/结构体名、位布局、默认常量、数学推导与跨线程同步边界均严格核实自本机 Unreal Engine 5.10 只读源码树（`D:\resource\code\UnrealEngine\Engine\...`，提交基线 `e9e1a53c0`）。文中相对路径均以 `Engine/` 为根。

> **按模块独立深读入口（7 篇独立手册）**：本篇专题涵盖的 7 大物理、角色移动与动画子系统均已拆分为包含文件树、位布局、数学推导、运行流、`.Build.cs` 依赖边界与 CVar 索引的独立深度手册：

| 模块独立手册 | 核心覆盖范围 |
| :--- | :--- |
| [`Chaos`](./modules/chaos-physics.md) | 刚体动力学、`FPBDRigidsEvolutionGBF` Fused-Wave 求解、空间加速与异步物理管线 |
| [`ChaosCloth` & `ChaosFlesh`](./modules/chaos-cloth-flesh.md) | XPBD 织物动力学、气动自碰撞与四面体超弹性肌肉仿真 |
| [`Mover 2.0`, `ChaosMover` & `MoverAnimNext`](./modules/mover.md) | 确定性状态机移动、异步物理耦合、网络回滚与 PT 内联 UAF 闭环 |
| [`UAF Runtime`](./modules/uaf-runtime.md) | 统一多线程动画框架、Trait 栈、求值虚拟机与三套惯性过渡体系 |
| [`PoseSearch` & `UAFPoseSearch`](./modules/pose-search.md) | 运动匹配特征管道、MAD/PCA/KD-Tree/VP-Tree 检索与多角色交互对齐 |
| [`Chooser`, `StateTree` & `MotionWarping`](./modules/chooser-statetree-warping.md) | 数据驱动资产选择、层次状态树与几何根运动扭曲 |
| [`ControlRig`, `MLDeformer` & `PhysicsControl`](./modules/controlrig-mldeformer-physicscontrol.md) | 程序化全身 IK、神经形变蒙皮与主动布娃娃物理控制 |

---

## 1. Chaos 刚体物理、空间加速、岛图与异步管线

### 1.1 刚体演化管线：`FPBDRigidsEvolutionGBF` 与 Fused-Wave 求解器

#### （a）模块作用与定位
`FPBDRigidsEvolutionGBF`（Graph-Based Framework，位于 `Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/PBDRigidsEvolutionGBF.cpp`）是 UE 5.10 默认的世界级刚体与多约束统一演化器。它取代了旧式基于冲量的纯速度迭代管线，采用 **位置基动力学（PBD / XPBD）+ 隐式速度推导 + 速度阶段恢复/动摩擦修正 + 投影阶段硬约束消除** 的三阶段求解架构，并在 UE 5.10 中引入了跨约束容器的无锁 **Fused-Wave（融合波次）并行求解器**，统一调度刚体碰撞、XPBD 关节、`CharacterGroundConstraint`、悬架及自定义约束。

#### （b）核心数据结构与位布局
求解热循环不直接读写 SoA 粒子数组（`FPBDRigidsSOAs`），而是在岛图构建后通过 Gather/Scatter 机制将粒子状态拷贝至缓存友好的 `FSolverBody`（`Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Evolution/SolverBody.h`），并由 `FConstraintSolverBody` 装饰器附加逐约束质量缩放。

关键精度编译开关与内存布局如下：
- **双/单精度混合策略**：外部世界坐标 `FReal` 为 `double`（支持 LWC 大世界），但 `CHAOS_CONSTRAINTSOLVER_LOWPRECISION = 1` 将求解器内部增量、速度、质量与惯量全部强制为单精度 `FSolverReal = FRealSingle`（`SolverBody.h:16,38-47`），避免 AVX2 缺乏双精度快速 `rsqrt` 导致的性能悬崖。
- **`FSolverBody::FState` 缓存行与对齐布局**（`SolverBody.h:448-526`）：

| 字段组 | 成员与类型 | 对齐 / 精度 | 求解阶段与预取职责 |
| :--- | :--- | :--- | :--- |
| 位置求解热区 | `DP`, `DQ` (`FSolverVec3`) | `alignas(16)` / FP32 | 位置阶段累加位移/角位移；`PrefetchPositionSolverData()` 预取 `&State.DP` 起 8 个 float（32 B） |
| 速度求解热区 | `V`, `W` (`FSolverVec3`) | `alignas(16)` / FP32 | 质心线/角速度；`PrefetchVelocitySolverData()` 预取 `&State.V` 起 8 个 float（32 B） |
| 世界逆惯量 | `InvI` (`FSolverMatrix33`) | FP32 $3\times 3$ | 质心世界空间逆惯量张量，随旋转更新 |
| LWC 姿态基底 | `RoM`, `R`, `Q` (`FRotation3`)；`CoM`, `X`, `P` (`FVec3`) | FP64（`FRotation3` 为 16B 对齐） | 子步初态 `(X, R)`、预测态 `(P, Q)`、Actor 到质心偏移 `(CoM, RoM)`；位置迭代中不改写 `P, Q`，仅累加 `DP, DQ` |
| 质量与局域惯量 | `InvILocal` (`FSolverVec3`), `InvM` (`FSolverReal`) | FP32 | 局部对角逆惯量与逆质量；`ZeroMassThreshold() = std::numeric_limits<float>::min()` |
| Split-Impulse 累加器 | `CP`, `CQ` (`FSolverVec3`) | FP32 | 无速度注入的去穿透平移/旋转修正量 |
| 图拓扑层级 | `Level` (`int32`) | 4 B | 接触图中到静态/运动学刚体的 BFS 距离，供 Shock Propagation 使用 |

- **`FConstraintSolverBody` 装饰器**（`SolverBody.h:543-685`）：持有 `FSolverBody* Body` 及 3 个逐约束缩放系数 `InvMScale`、`InvIScale`、`ShockPropagationScale`（均 `FSolverReal`），访问有效逆质量时动态返回 $(\text{ShockPropagationScale} \cdot \text{InvMScale}) \cdot \text{Body->InvM}()$。这使得同一刚体在不同约束（如 `bParentDominates` 关节 vs 堆叠碰撞）中可呈现独立质量权重。

#### （c）具体算法、数学公式与原理解析

##### 1. 子步划分与 9 阶段演化流水线
`FPBDRigidsEvolutionGBF::Advance(Dt, MaxStepDt, MaxSteps)` 将单帧步长切分为均匀子步：

$$N_{\text{steps}} = \operatorname{clamp}\!\left(\left\lceil \frac{\Delta t}{\Delta t_{\max}} \right\rceil,\; 1,\; N_{\max}\right), \qquad \Delta t_{\text{step}} = \frac{\Delta t}{N_{\text{steps}}}, \qquad f_{\text{step}} = \frac{k + 1}{N_{\text{steps}}}$$

每个子步严格执行 `AdvanceOneTimeStepImpl` 的 **9 个有序阶段**：

```mermaid
flowchart LR
  S1["1. ReleasePendingIndices + PreIntegrateCallback"] --> S2["2. Integrate: 外力/阻尼/陀螺仪/半隐式预测 + 速度包围盒膨胀"]
  S2 --> S3["3. ApplyKinematicTargets: 子步 Lerp/Slerp 与有限差分速度"]
  S3 --> S4["4. PostIntegrate + 更新约束位置态 + 空间加速结构构建"]
  S4 --> S5["5. 碰撞检测: BroadPhase -> MidPhaseModifier -> NarrowPhase"]
  S5 --> S6["6. TransferJointCollisions + InertiaConditioning + CCD"]
  S6 --> S7["7. ConstraintGraph + CreateIslands + ReloadCache + BuildGroups"]
  S7 --> S8["8. IslandGroupManager.Solve: 位置 -> 隐式速度 -> 速度 -> 投影"]
  S8 --> S9["9. ProjectCCD + Sleep/Disable + Clustering + Rewind + Probe"]
```

- **阶段 2（`Integrate(Dt)`）**：保存 `PreV`/`PreW` 后评估 `ForceRules`（重力、外力/外力矩）。计算线性/角阻尼乘子 $m_v = \max(0, 1 - d_v \Delta t)$ 与 $m_\omega = \max(0, 1 - d_\omega \Delta t)$：

$$\mathbf{V} \leftarrow \left(\mathbf{V} + \mathbf{a}\Delta t + \Delta\mathbf{V}_{\text{imp}}\right) m_v$$

（若开启 `p.Chaos.Solver.ApplyDragBeforeVelocityIntegration=1` 则先乘阻尼再积分加速度）；角速度可选执行隐式陀螺仪力矩校正 `Utilities::GetAngularVelocityAdjustedForGyroscopicTorques(RCom, I, W, Dt)`，并按 `MaxLinearSpeedSq`、`MaxAngularSpeedSq`（`p.HackMaxAngularVelocity = 1000.f`）限幅。随后执行半隐式欧拉预测：

$$\mathbf{P}_{\text{CoM}} = \mathbf{X}_{\text{CoM}} + \mathbf{V}\Delta t, \qquad \mathbf{Q}_{\text{CoM}} = \operatorname{IntegrateRotation}(\mathbf{Q}_{\text{CoM}}, \mathbf{W}, \Delta t)$$

同时将包围盒沿速度反方向扫掠膨胀 $\Delta \mathbf{B}_v = (-M_v \Delta t)\mathbf{V}$（并受独立 MACD 倍率与立方限幅约束），提交至 `InternalAccelerationQueue`。
- **阶段 3（`ApplyKinematicTargets`）**：针对 `EKinematicTargetMode::{None, Reset, Position, Velocity}` 按子步分数 `PseudoFraction` 对目标位置/旋转做 `Lerp`/`Slerp`，并用有限差分反推运动学速度供动态刚体碰撞响应使用。
- **阶段 6（`UpdateInertiaConditioning` 与 CCD）**：先转移关节约束关联碰撞、执行 CCD 修改器，再执行惯量条件化（默认参数 `Enabled=true`, `Distance=20`, `RotationRatio=2.5f`, `InvInertiaTolerance=1e-4`）以抑制细长刚体高转动惯量比引发的约束震荡，然后由 `CCDManager.ApplyCCD` 执行连续碰撞扫掠，最后应用碰撞修改器（默认置于 CCD 之后）。
- **阶段 8（`FPBDConstraintGroupSolver` 与 Fused-Wave 并行调度）**：在 `ConstraintGroupSolver.cpp` 中，除串行与按岛组 TaskGraph 批处理外，UE 5.10 引入 **`ApplyConstraintsFusedWaves`**——跨不同约束容器（碰撞、关节、角色地面等）维护无锁原子计数器 `FusedClaimed`、`FusedDone`、`FusedWaveIndex`，工作线程以无锁原子抢占方式推进同一波次内的独立约束批次，消除多容器间重复的 TaskGraph 派发开销与屏障等待。每个岛组内部严格按四步推进：
  1. **位置阶段**：`PreApplyPositionConstraints` 后迭代 $N_{\text{pos}}$ 轮 `ApplyPositionConstraints`，仅更新 `DP, DQ`（以及 Split-Impulse 的 `CP, CQ`）。
  2. **隐式速度推导**（`FSolverBody::SetImplicitVelocity(Dt)`，`SolverBody.h:143-151`）：仅将**非 Split-Impulse** 产生的位置修正换算为速度增量：

$$\mathbf{V} \leftarrow \mathbf{V} + \frac{\Delta\mathbf{P} - \mathbf{C}_P}{\Delta t}, \qquad \mathbf{W} \leftarrow \mathbf{W} + \frac{\Delta\mathbf{Q} - \mathbf{C}_Q}{\Delta t}$$

  其中 $\mathbf{C}_P, \mathbf{C}_Q$ 直接消解初始穿透，却不向刚体注入虚假反弹动能。
  3. **速度阶段**：`PreApplyVelocityConstraints` 后迭代 $N_{\text{vel}}$ 轮 `ApplyVelocityConstraints`（处理恢复系数、动摩擦与速度伺服）。
  4. **状态回写与一阶 Padé 归一化 + 投影阶段**：`FSolverBody::ApplyCorrections()` 执行 $\mathbf{P} \leftarrow \mathbf{P} + \Delta\mathbf{P}$，旋转增量使用无开方的一阶 **Padé 近似四元数归一化**（`SolverBody.h:57-77`）：

$$\hat{q} \approx q \cdot \frac{2}{1 + \|q\|^2}$$

  相比泰勒展开，该式对小角位移增量精度更高且规避了 AVX2 双精度 `sqrt` 瓶颈（最终回写粒子 SOA 前会做精确归一化以防误差累积）。最后迭代 $N_{\text{proj}}$ 轮 `ApplyProjectionConstraints` 执行硬关节位置投影。

---

### 1.2 PBD/XPBD 接触、库仑摩擦锥、Shock Propagation、关节与角色地面约束

#### （a）模块作用与定位
约束求解核心由三大专精求解器构成：
1. **刚体接触求解器**（`PBDCollisionSolver.{h,cpp}`、`PBDCollisionContainerSolver.cpp`、`PBDCollisionSolverUtilities.h`）：处理流形接触点单边法向推离、静/动库仑摩擦锥、恢复系数与堆叠冲击传播。
2. **关节 XPBD 求解器**（`Private/Chaos/Joint/PBDJointSolverGaussSeidel.cpp`）：处理 6-DOF 刚体关节的硬锁死、软弹簧/阻尼驱动与限位。
3. **角色地面约束求解器**（`Private/Chaos/Character/CharacterGroundConstraintSolver.{h,cpp}`）：专供 `ChaosMover` 等物理驱动角色使用，将支撑高度、直立平衡、水平驱动与朝向旋转耦合进单一 PBD 约束。

#### （b）核心数据结构与位布局
- **`FPBDCollisionSolverManifoldPoint`**（`PBDCollisionSolver.h:35-98`）：为每个流形接触点预计算世界空间切平面基 $(\mathbf{N}, \mathbf{U}, \mathbf{V})$、力臂叉积 `ContactRxNormal0/1` / `TangentU/V`、角响应向量 `InvI0.(R0xN)`、三轴有效质量 `ContactMassNormal/TangentU/V`、7 个累计冲量/推离标量（`NetPushOutNormal/U/V`、`NetImpulseNormal/U/V`、`NetSoftPushOutNormal`）、静摩擦超限比例 `StaticFrictionRatio`，以及紧凑的 **1 字节 4-bit 标志位联合体**：

```cpp
// Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Collision/PBDCollisionSolver.h:82-97
union FFlags {
    struct {
        uint8 bDisablePositionSolve : 1; // bit 0: 禁用位置求解
        uint8 bDisableVelocitySolve : 1; // bit 1: 禁用速度求解
        uint8 bDisableFriction      : 1; // bit 2: 禁用摩擦
        uint8 bSplitImpulse         : 1; // bit 3: 启用 Split-Impulse
    };
    uint8 Bits; // static_assert(sizeof(FFlags) == 1)
};
```

- **`FCharacterGroundConstraintSolver`**（`CharacterGroundConstraintSolver.h:20-117`）：内部拆分为 `FBodyData`（两个 `FConstraintSolverBody`）、`FImpulseData`（`LinearPositionImpulse`, `AngularSwingImpulse`, `AngularImpulse`, `LinearCorrectionImpulse`）与 `FConstraintData`（`CharacterInvI`, `GroundInvI`, `GroundOffset`, `Normal`, `VerticalAxis`, `MotionTargetError`, `EffectiveMassN/T`, `EffectiveInertiaT`, `MassBiasT/F`, 三个冲量限幅与 `AssumedOnGroundHeight`）。通过函数指针 `PositionSolveFunction` / `CorrectionSolveFunction` 在初始化阶段静态分派到单刚体（地面静态/运动学）或双刚体（地面动态）实现，避免内循环分支。

#### （c）具体算法、数学公式与原理解析

##### 1. 接触有效逆质量与位置阶段法向推离
沿任意世界单位轴 $\mathbf{a} \in \{\mathbf{N}, \mathbf{U}, \mathbf{V}\}$，一对刚体在接触力臂 $\mathbf{r}_0, \mathbf{r}_1$ 处的广义逆质量与有效质量为：

$$w_a = m_0^{-1} + (\mathbf{r}_0 \times \mathbf{a})^\top \mathbf{I}_0^{-1} (\mathbf{r}_0 \times \mathbf{a}) + m_1^{-1} + (\mathbf{r}_1 \times \mathbf{a})^\top \mathbf{I}_1^{-1} (\mathbf{r}_1 \times \mathbf{a}), \qquad M_a = w_a^{-1}$$

位置阶段首先按 `MaxDepenetrationVelocity` 截断初始穿透深度：

$$\phi_{\text{init}} \leftarrow \min\!\left(\phi_{\text{init}} + v_{\text{depen},\max}\Delta t,\; 0\right), \qquad \delta_N \leftarrow \delta_N - \phi_{\text{init}}$$

单边法向推离增量 $\Delta p_N^{\text{raw}} = -k_{\text{stiff}} \delta_N M_N$，并强制非负累计约束 $p_N^{\text{net}} + \Delta p_N \ge 0$。当接触点启用 Split-Impulse（`Flags.bSplitImpulse == 1`）时，修正量通过 `ApplyPositionCorrectionDelta` 写入 $(\mathbf{C}_P, \mathbf{C}_Q)$ 且跳过 `NetPushOutNormal` 累加，从而彻底隔绝去穿透推力与后续隐式速度。

##### 2. 位置阶段库仑摩擦锥与静/动摩擦切换（`ApplyFrictionCone`）
切向刚度取 $k_f = k_{\text{stiff}} \cdot 0.5$（受 CVar `p.Chaos.PBDCollisionSolver.Position.StaticFriction.Stiffness = 0.5f` 控制）。沿正交切向 $\mathbf{U}, \mathbf{V}$ 计算试探推离：

$$\Delta p_U = -k_f M_U \delta_U, \qquad \Delta p_V = -k_f M_V \delta_V$$

$$p_{N,\max} = \max\!\left(p_{\min},\; p_N^{\text{net}} + p_{N,\text{soft}}^{\text{net}}\right), \qquad \mathbf{p}_T^{\text{net}} = \left(p_U^{\text{net}} + \Delta p_U,\; p_V^{\text{net}} + \Delta p_V\right)$$

**静摩擦 → 动摩擦切换判定**：若 $\|\mathbf{p}_T^{\text{net}}\|^2 > (\mu_s p_{N,\max})^2$，则判定锚点突破静摩擦阈值，立即将其回缩投影至**动摩擦锥**半径 $\mu_d p_{N,\max}$：

$$\gamma = \frac{\mu_d p_{N,\max}}{\|\mathbf{p}_T^{\text{net}}\|}, \qquad \mathbf{p}_T^{\text{net}} \leftarrow \gamma\,\mathbf{p}_T^{\text{net}}, \qquad \text{StaticFrictionRatio} \leftarrow \gamma$$

Scatter 阶段再利用 `StaticFrictionRatio` 将持久化接触锚点拉回摩擦锥边界，消除静/动摩擦切换时的跳变抖动。

##### 3. 速度阶段恢复系数与耦合动摩擦（`ApplyVelocityCorrection`）
- **法向恢复系数**：在 `UpdateCollisionSolverContactPointFromConstraint` 中，若法向接近速度满足 $v_N < -v_{\text{restitution\_thresh}} \cdot \Delta t$，则设定目标反弹速度 $v_N^{\text{target}} = -e v_N$（若启用 `RestitutionUsePreIntegrateVelocity`，会先扣除本步重力/外力加速度分量 $(\mathbf{a}_0 - \mathbf{a}_1)\Delta t \cdot \mathbf{N}$，防止静止物体在重力下微跳）。法向冲量增量：

$$\Delta j_N = -k_{\text{stiff}} M_N \left(v_N - v_N^{\text{target}}\right), \qquad j_N^{\text{net}} + \Delta j_N \ge j_{N,\min}$$

其中下界 $j_{N,\min} = \min\!\left(0,\; -\frac{p_N^{\text{net}} + p_{N,\text{soft}}^{\text{net}}}{\Delta t}\right)$——这是一个极为精巧的 PBD 耦合机制：允许速度阶段施加**有限负冲量**，其幅度严格不超过抵消位置阶段推离所产生的隐式速度，从而避免高刚度碰撞过冲。
- **速度阶段摩擦锥**：将位置推离与速度冲量合并计算总法向冲量与最大切向冲量半径：

$$J_N^{\text{tot}} = j_N^{\text{net}} + \frac{p_N^{\text{net}} + p_{N,\text{soft}}^{\text{net}}}{\Delta t}, \qquad J_{T,\max} = \mu_d \max\!\left(\frac{p_{\min}}{\Delta t},\; J_N^{\text{tot}}\right)$$

将总切向冲量 $\mathbf{J}_T^{\text{tot}} = \mathbf{j}_T^{\text{net}} + \frac{\mathbf{p}_T^{\text{net}}}{\Delta t} + \Delta\mathbf{j}_T$ 裁剪到半径 $J_{T,\max}$ 的圆盘内（亦可通过 `p.Chaos.Solver.Use1DFriction` 退化为沿相对切速方向的 1D 摩擦以提速）。

##### 4. Shock Propagation（冲击传播）
位于 `PBDCollisionContainerSolver.cpp:1141` 与 `PBDCollisionSolverUtilities.h:15`。在岛图构建期间，`IslandManager::AssignIslandLevels` 从所有静态/运动学刚体出发做广度优先遍历（BFS）为每个动态刚体分配层级 `Level`（直接接触地面的刚体为 `Level = 1`，依次递增）。在位置/速度迭代的最后 `NumPositionShockPropagationIterations` / `NumVelocityShockPropagationIterations` 轮中，对于双动态刚体碰撞，若 $\text{Level}_0 \ne \text{Level}_1$，则对**较低层级（更靠近地面）**的刚体施加逆质量与逆惯量缩放：

$$\text{ShockPropagationScale} = \text{MinInvMassScale} = 0.77$$

（CVar `p.Chaos.PBDCollisionSolver.Position.MinInvMassScale`）。该机制在不冻结底层刚体的前提下显著提高底层等效质量，大幅改善高堆叠箱体塔的收敛稳定性。

##### 5. 关节 XPBD 求解器（`PBDJointSolverGaussSeidel.cpp`）
- **60 Hz 容差缩放**：$\text{ToleranceScale} = \min(1, 3600\Delta t^2)$，使高帧率子步下位置误差判据与 60 Hz 行为一致。
- **硬 3-DOF 点约束（`ApplyPointPositionConstraintDD`）**：直接组装 $3\times 3$ 关节 Delassus 矩阵并求解联立线性系统，消除逐轴 Gauss-Seidel 耦合滞后：

$$\mathbf{M}_i = m_i^{-1}\mathbf{I}_3 - [\mathbf{r}_i]_\times \mathbf{I}_i^{-1} [\mathbf{r}_i]_\times, \qquad \Delta\mathbf{X} = k_{\text{stiff}}(\mathbf{M}_0 + \mathbf{M}_1)^{-1}(\mathbf{c}_1 - \mathbf{c}_0)$$

- **软线性/角向 XPBD 约束**（`ApplyPositionConstraintSoft` L1265、`ApplyRotationConstraintSoftDD` L1464）：设轴向广义逆质量为 $w = m_0^{-1} + \mathbf{a}_0^\top \mathbf{I}_0^{-1}\mathbf{a}_0 + m_1^{-1} + \mathbf{a}_1^\top \mathbf{I}_1^{-1}\mathbf{a}_1$（角约束则为 $w = \mathbf{n}^\top(\mathbf{I}_0^{-1} + \mathbf{I}_1^{-1})\mathbf{n}$）。令质量缩放因子 $m_{\text{scale}}$ 在 `AccelerationMode` 下取 $1/(m_0^{-1}+m_1^{-1})$（或 $1/w$），在 `ForceMode` 下取 $1$，定义无量纲刚度 $S = m_{\text{scale}} k \Delta t^2$（即逆柔顺度 $\tilde{\alpha}^{-1} = S$）与阻尼 $D = m_{\text{scale}} c \Delta t$，则带拉格朗日乘子累计 $\lambda$ 的 XPBD 增量公式为：

$$\Delta\lambda = \omega_{\text{solver}} \frac{S \cdot C - D \cdot \left(v_{\text{target}}\Delta t + \Delta\mathbf{x}_{\text{rel}}\cdot\mathbf{n}\right) - \lambda}{(S + D)w + 1}, \qquad \lambda \leftarrow \lambda + \Delta\lambda$$

并受最大力/力矩冲量 $\Lambda_{\max} = F_{\max}\Delta t^2$ 钳制：$\Delta\lambda \in [-\Lambda_{\max} - \lambda,\; \Lambda_{\max} - \lambda]$。

##### 6. `CharacterGroundConstraint` 四重耦合子约束
在 `GatherInput` 中先执行质量比条件化，将 `GroundInvM / CharacterInvM` 上限钳制在 `MaxCharacterGroundMassRatio`（避免轻质动态地板被角色一脚踩飞）。随后在 `SolveCorrectionSingleBody` + `SolvePositionSingleBody` / `SolvePositionTwoBody` 中耦合求解 4 个子约束：
1. **单边法向地面高度维持**：位置去穿透（写入 `CP`）与隐式高度维持（写入 `DP`）满足单边不等式 $E_N = \mathbf{n}\cdot(\Delta\mathbf{p}_c - \Delta\mathbf{p}_g - \Delta\mathbf{q}_g \times \mathbf{r}_g) + E_{0,\text{proj}} < 0$，附带竖直阻尼系数 $\in [0, 1]$ 吸收着陆弹跳。
2. **直立 Swing 力矩约束**：计算旋转后的角色竖直轴 $\hat{\mathbf{u}}_c' = \operatorname{normalize}(\hat{\mathbf{u}}_c + \Delta\mathbf{q}_c \times \hat{\mathbf{u}}_c)$ 与目标世界竖直轴 $\hat{\mathbf{u}}$ 的叉积误差，施加角冲量并钳制于 `SwingTorqueLimit * Dt^2`。
3. **地面平面运动目标与陡坡摩擦裁剪**：将目标位移误差投影至垂直于地面法线 $\mathbf{n}$ 的平面，若表面可行走（$\hat{\mathbf{u}}\cdot\mathbf{n} > \cos\theta_{\text{walk}}$），径向冲量上限取 $\max(F_{\text{radial},\max}\Delta t^2,\; M_T \cdot \text{RadialForceMotionTargetScaling} \cdot \|\mathbf{e}\|)$；若处于不可行走陡坡（$\hat{\mathbf{u}}\cdot\mathbf{n} \le \cos\theta_{\text{walk}}$），剥离上坡驱动分量并将冲量收紧至 `FrictionForceLimit * Dt^2`。双体模式下对动态地面施加的反作用力按 `MassBiasT` 分配。
4. **竖直轴 Twist 朝向约束**：沿 $\hat{\mathbf{u}}$ 轴求解目标朝向角误差，钳制于 `TwistTorqueLimit * Dt^2`（双体反作用按 `MassBiasF` 分配）。

---

### 1.3 GJK、EPA 与保守扫掠射线查询（`GJKRaycast`）

#### （a）模块作用与定位
`Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/GJK.h` 与 `EPA.h` 构成 Chaos 窄相碰撞检测与场景查询（Sweep / Overlap / Raycast）的统一几何求交引擎，覆盖球体、胶囊体、凸包、三角形及隐式缩放几何。

#### （b）核心数据结构与位布局
- **`FGeomGJKHelperSIMD`**：采用函数指针分发 `SupportCoreSimd`，彻底消除了传统 C++ 模板两两组合导致的约 2000 份模板代码膨胀与 I-Cache 抖动。
- **`TGJKSimplexData<T>`**：存储最多 4 个闵可夫斯基差（CSO）单纯形顶点及其在原几何 $A, B$ 上的支撑点对 $(A_i, B_i)$，支持跨帧热启动（Warm-Starting）。
- **`TEPAWorkingArray<32>`**：EPA 多面体面片与邻接拓扑的栈上定长工作数组，避免窄相查询期间触发任何堆分配。

#### （c）具体算法、数学公式与原理解析
1. **查询边距策略（`CalculateQueryMargins`）**：球体与胶囊体退化为核心点/核心线段并将完整半径作为外包 Margin；凸包对凸包仅对较小形状施加 `SweepMarginScale = 0.05f` 的内缩边距以减少尖角退化。
2. **`GJKIntersectionSimd`**：最多迭代 32 轮；遇到大世界几何（最大维度 $> 10^5$ cm）时自动升级到 `double` 精度计算。核心迭代利用 `VectorSimplexFindClosestToOrigin` 寻找单纯形上距原点最近点 $\mathbf{v}$，并在发现分离轴条件满足时提前退出：

$$\mathbf{v}\cdot\mathbf{w} > r_A + r_B + 10^{-6}\epsilon_{\text{scale}}$$

3. **`GJKPenetrationWarmStartable` 与 `EPA<T>`**：
   - GJK 收敛判据：$\mathbf{v}\cdot\mathbf{w} > (1 - 10^{-4})d$（此时核心未穿透，外包 Margin 接触或分离）。
   - 核心穿透回退：当核心距离 $d < \epsilon$（默认 $10^{-3}$）时，将 4 顶点单纯形 $(A_i, B_i)$ 移交 `EPA<T>`。EPA 维护凸多面体面邻接表，每次弹出距原点最近面片并沿其法线查询新支撑点，使用洪水填充构建可见地平线边环（`EPAComputeVisibilityBorder`），对退化面积采用极严容差（FP32 为 $(10^{-4})^4 = 10^{-16}$，FP64 为 $(10^{-8})^4 = 10^{-32}$）。最终穿透深度与表面接触点为：

$$\text{Penetration} = d_{\text{EPA}} + r_A + r_B, \qquad \mathbf{p}_A = \mathbf{c}_A + \mathbf{n}\,r_A, \qquad \mathbf{p}_B = \mathbf{c}_B - \mathbf{n}\,r_B$$

4. **`GJKRaycast`（Gino van den Bergen 保守射线步进）**：在闵可夫斯基差 $A \ominus B$ 中沿射线 $\mathbf{x}(\lambda) = \mathbf{x}_0 + \lambda\mathbf{d}$ 保守前进。当当前支持点满足 $\mathbf{v}\cdot(\mathbf{x} - \mathbf{p}) > 0$ 时：若 $\mathbf{v}\cdot\mathbf{d} \ge 0$ 则必然永不相交直接返回 Miss；否则以分离超平面交点更新参数：

$$\lambda \leftarrow \lambda - \frac{\mathbf{v}\cdot\mathbf{w}}{\mathbf{v}\cdot\mathbf{d}}, \qquad \mathbf{x} \leftarrow \mathbf{x}_0 + \lambda\mathbf{d}$$

同时平移单纯形顶点以保持局部原点对齐，直至 $\|\mathbf{v}\|^2 < 10^{-6}$（命中）或 $\lambda > L_{\text{ray}}$（超出射程）。

---

### 1.4 空间加速结构：`ISpatialAcceleration` 与 `TAABBTree`

#### （a）模块作用与定位
`ISpatialAcceleration<TPayloadType, T, d>`（`ISpatialAcceleration.h`）与核心实现 `TAABBTree`（`AABBTree.h`）同时服务于 Chaos 宽相碰撞检测（BroadPhase）与游戏线程场景查询（Scene Queries: `Raycast` / `Sweep` / `Overlap`）。

#### （b）核心数据结构与位布局
- **`TAABBTreeNode<T>`**（`AABBTree.h:648-711`）：紧凑二叉树节点，直接内联两个子节点的包围盒以减少指针跳转：
  - `TAABB<T, 3> ChildrenBounds[2]`（FP64 模式下每盒 48 B，共 96 B）
  - `int32 ChildrenNodes[2]`、`int32 ParentNode`（12 B）
  - `bool bLeaf : 1`、`bool bDirtyNode : 1`（位域标志）
- **`TAABBTreeLeafArray`** 与特化 **`TLeafContainer`**：叶子节点存储 `TArray<TPayloadBoundsElement>` 与 `bDirtyLeaf`；针对 `FAccelerationStructureHandle` 特化的 `TLeafContainer` 在重置时仅 `Reset()` 子数组容量而不释放内存，大幅降低重建时的堆分配。
- **`FAABBTreePayloadInfo`**（`AABBTree.h:720-730`）：每个注册物体维护 5 个 `int32` 反向索引：`GlobalPayloadIdx`、`DirtyPayloadIdx`、`LeafIdx`、`DirtyGridOverflowIdx`、`NodeIdx`，实现 $O(1)$ 增量更新与移除。

#### （c）具体算法、数学公式与原理解析
1. **4-Wide SIMD 查询与 Minkowski 扫掠**：
   - `Overlap` 在 `TAABBTreeLeafArray::OverlapFast` 中以 4-wide SIMD 双精度包围盒批量测试叶元素。
   - `Sweep` 将查询体的半尺寸 `QueryHalfExtents` 叠加到树节点包围盒上构成闵可夫斯基膨胀盒 $[\mathbf{B}_{\min} - \mathbf{e}_q,\; \mathbf{B}_{\max} + \mathbf{e}_q]$，直接复用 `Bounds.RaycastFast`（Slab 射线-AABB 求交）完成扫掠剔除（`AABBTree.h:195-204`）。
2. **启发式划分与动态叶松弛**：建树支持沿方差最大轴划分（`SplitOnVarianceAxis`）或按平均中心划分（`SplitAtAverageCenter`）。动态树通过 `DynamicTreeLeafEnlargePercent` 与 `DynamicTreeBoundingBoxPadding` 适度膨胀叶子，吸收小幅运动以减少树结构抖动。
3. **脏元素哈希网格与分帧异步重建**：
   - 频繁移动的物体先落入脏网格（由 `FAABBTreeDirtyGridCVars` 控制 `DirtyElementGridCellSize`、`DirtyElementMaxPhysicalSizeInCells`、`DirtyElementMaxCellCapacity`），超大物体归入 `DirtyGridOverflow`。
   - 后台完整重建通过 **`ProgressAsyncTimeSlicing`** 受 `FAABBTimeSliceCVars::MaxProcessingTimePerSliceSeconds`（毫秒预算）与最小节点块检查粒度分帧推进，完成后原子交换树句柄，保证大世界场景查询零卡顿。

---

### 1.5 岛图、休眠与 UE 5.10 Partial Island Sleep

#### （a）模块作用与定位
`FPBDIslandManager`（`Public/Chaos/Island/IslandManager.h`、`Private/Chaos/Island/{IslandManager.cpp, IslandGroup.cpp}`）维护全局约束连接图，将物理世界划分为互相独立的连通分量（`FPBDIsland`），既为多线程并行求解提供无数据竞争的分组单元（`FPBDIslandGroup`），又主导刚体的休眠/唤醒决策。

#### （b）核心数据结构与位布局
- **`FPBDIslandParticle`**（`IslandManager.h:41-146`）：持久化图顶点（`p.Chaos.Solver.PersistentGraph = true`），核心标志压缩为 **7-bit 位域 `uint32 Bits`**（`bIsDynamic`, `bIsSleeping`, `bIsMoving`, `bNeedsResim`, `bWasUpdated`, `bWasProcessed`, `bWasTransformSetExplicitly`），同时内联 `Level`（BFS 层级）、`VisitEpoch`（免清零遍历纪元）以及三组平方速度阈值（`Sleep*ThresholdSq`、`Wake*ThresholdSq`、`Disable*ThresholdSq`）和 `SleepCounterThreshold`。
- **`FPBDIslandConstraint`**（`IslandManager.h:151-180`）：持久化图边，提供 64-bit 排序键 `GetSortKey()` 用于确定性排序与可选的 **LSD 基数边排序**（`p.Chaos.Solver.Island.RadixEdgeSortMin`）：

$$\text{SortKey} = \left(\text{uint64}(\text{Level}) \ll 32\right) \;\big|\; \text{uint64}(\text{LevelSortKey})$$

#### （c）具体算法、数学公式与原理解析
1. **EMA 平滑休眠指标（`UpdateParticleSleepMetrics`）**：为防止单帧微震阻断休眠，Chaos 对隐式速度做指数滑动平均（EMA，默认平滑率 $\alpha_s = 0.3$，`p.Chaos.SmoothedPositionLerpRate = 0.3f`）：

$$\mathbf{V}_{\text{imp}} = \frac{\mathbf{P} - \mathbf{X}}{\Delta t}, \qquad \mathbf{V}_{\text{smooth}} \leftarrow \operatorname{Lerp}\!\left(\mathbf{V}_{\text{smooth}},\; \mathbf{V}_{\text{imp}},\; 0.3\right)$$

当岛内所有动态粒子的平滑线速度与角速度连续 `SleepCounterThreshold = 20` 帧低于阈值（默认 `LinearSleepThreshold = 0.001` cm/s，`AngularSleepThreshold = 0.0087` rad/s $\approx 0.5^\circ/\text{s}$）时，整个岛进入休眠。
2. **UE 5.10 实验性 Partial Island Sleep / Wake（局部岛休眠与唤醒）**：由 `p.Chaos.Solver.Sleep.PartialIslandSleep` 启用。传统岛休眠在大面积连片堆叠（如倒塌建筑废墟）中会因边缘单块砖晃动导致整个千刚体岛无法休眠。UE 5.10 引入基于图 `Level` 的局部唤醒传播：
   - 当局部区域运动静止比例超过 `MinimumMotionlessRatio = 0.1f` 时，允许低扰动子集先进入局部休眠；
   - 唤醒脉冲按动量传播比 `0.3f` 逐级衰减，并结合步后 VBD（Vertex/Body Displacement）唤醒阈值 `20.0f` 决定是否继续唤醒邻接层级，大幅降低复杂场景的活跃约束数。

---

### 1.6 Async Physics 固定步长管线与 GT 双步插值 / 回滚平滑

#### （a）模块作用与定位
`FPhysicsSolverBase`（`PhysicsSolverBase.{h,cpp}`）、`FChaosResultsManager`（`ChaosResultsManager.cpp`）、`FSingleParticlePhysicsProxy`（`SingleParticlePhysicsProxy.cpp`）及 `UAsyncPhysicsInputComponent` / `UAsyncPhysicsData`（`Engine/Source/Runtime/Engine/Public/Physics/`）实现渲染帧率可变的游戏线程（GT）与固定时间步长 `AsyncDt` 的异步物理线程（PT）之间的解耦、确定性网络回滚与平滑视觉呈现。

#### （b）核心数据结构与位布局
- **`UAsyncPhysicsData` 与 `UAsyncPhysicsInputComponent`**：GT 写入 `DataToWrite` 并通过 `ServerRPCBufferInput` 以 **`ReplicationRedundancy = 4`**（4 份冗余包）发往服务端；PT 在对应模拟帧消费 `DataToConsume` 并触发 `AsyncPhysicsTickComponent(DeltaTime, SimTime)`。
- **`EAsyncBlockMode` 阻塞策略**：`0 = BlockOnlyPastFrames`（默认，仅阻塞已落后帧以保证管线并行）、`1 = BlockForBestInterpolation`（等待最新帧以优化插值精度）、`2 = DoNoBlock`（完全非阻塞）。
- **`FChaosResultsManager` / `FChaosResultsChannel`**：维护按仿真时间戳排序的 PT 输出快照双端队列，供 GT 按滞后时间点拉取相邻两帧 `(Prev, Next)`。

#### （c）具体算法、数学公式与原理解析
1. **固定步长累计与 TaskGraph 链式派发**：GT 每帧调用 `FPhysicsSolverBase::AdvanceAndDispatch_External(InDt)`：

$$T_{\text{acc}} \leftarrow T_{\text{acc}} + \Delta t_{\text{pause}}, \qquad N_{\text{steps}} = \left\lfloor \frac{T_{\text{acc}}}{\Delta t_{\text{async}}} \right\rfloor, \qquad T_{\text{acc}} \leftarrow T_{\text{acc}} - N_{\text{steps}}\Delta t_{\text{async}}$$

随后通过 `PushPhysicsState(InternalDt, NumSteps, ExternalSteps)` 将脏粒子/约束/输入队列打包推送，并为每步在 `CPrio_FPhysicsTickTask` 高优先级工作线程（除非启动参数 `-PhysicsRunsOnGT`）派发严格串行依赖的 `TGraphTask` 链（默认 `RewindBeforeAdvance = 1`）：

```mermaid
flowchart LR
  GT["GT: AdvanceAndDispatch_External / PushPhysicsState"] --> T1["FPhysicsSolverRewindTask (网络回滚重演)"]
  T1 --> T2["FPhysicsSolverProcessPushDataTask (消费 GT 脏队列)"]
  T2 --> T3["(可选) FPhysicsSolverFrozenGTPreSimCallbacks (GT 同步回调)"]
  T3 --> T4["FPhysicsSolverAdvanceTask (PT 执行 EvolutionGBF 步进)"]
  T4 --> RM["FChaosResultsManager (发布 PT 快照队列)"]
```

2. **2-Step Lookbehind GT 插值与回滚误差指数衰减**：为吸收 GT 与 PT 之间的抖动，结果拉取时间点滞后固定步长 `p.AsyncInterpolationMultiplier = 2.f`（即 2 个固定步；第二通道可选 `p.SecondChannelDelay = 0.05f`）。`ComputeAlphaHelper` 计算插值权重：

$$\alpha = \min\!\left(1,\; \frac{t_{\text{results}} - t_{\text{start}}}{t_{\text{end}} - t_{\text{start}}}\right)$$

`FSingleParticlePhysicsProxy::PullFromPhysicsState` 将插值位姿与网络回滚误差衰减叠加：

$$\mathbf{X}_{\text{target}} = \operatorname{Lerp}(\mathbf{X}_{\text{prev}}, \mathbf{X}_{\text{next}}, \alpha) + \mathbf{E}_X(\alpha) \;\; (+ \mathbf{E}_{\text{velSmooth},X})$$

$$\mathbf{R}_{\text{target}} = \operatorname{Lerp}(\mathbf{R}_{\text{prev}}, \mathbf{R}_{\text{next}}, \alpha) \cdot \mathbf{E}_R(\alpha)$$

其中 $\mathbf{E}_X(\alpha) = \text{InterpData->GetErrorX}(\alpha)$ 与 $\mathbf{E}_R(\alpha) = \text{InterpData->GetErrorR}(\alpha)$ 在回滚发生后将旧视觉位姿与新权威轨迹的跳变差值在数帧内平滑收敛至零。

#### （d）与上下游模块的交互机制与跨线程/队列同步边界
- **GT → PT（单向写队列）**：GT 仅修改 `FSingleParticlePhysicsProxy` 外部缓冲并置脏位，在 `PushPhysicsState` 处原子提交 `FPushPhysicsData` 给 PT；PT 永不直接访问 `UObject` 或 `AActor`。
- **PT 内部**：`PreIntegrateCallback` / `PreSolveCallback` 承接 `UChaosMoverSubsystem` 与 `UAFMoverChaosHost` 的物理线程内联回调；Chaos 空间加速更新与岛图求解决策全在 PT 与其派生的 Worker 并行批次内闭环。
- **PT → GT（单向快照通道）**：PT 步进末将活跃粒子位姿/速度发布至 `FChaosResultsManager`，GT 在下帧 `EndPhysics` / 同步点拉取插值，驱动 `USceneComponent` 变换与 `StateStream` 发布。

---

## 2. ChaosCloth 与 ChaosFlesh 软体/布料动力学

### 2.1 ChaosCloth：XPBD 弹性/分离阻尼、二面角屈曲、锚绳、气动与碰撞投影

#### （a）模块作用与定位
`ChaosCloth`（核心求解约束位于 `Engine/Source/Runtime/Experimental/Chaos/{Public,Private}/Chaos/`，资产与编排位于 `Engine/Plugins/ChaosCloth/`）采用基于 **图着色（`FGraphColoring`）+ ISPC SIMD 向量化** 的 XPBD 粒子动力学，在骨骼动画之后（或独立子步中）解算服装拉伸、弯曲、长程限位、空气动力学与角色碰撞。

#### （b）核心数据结构与位布局
- **`FSolverSoftsParticles` / `FSolverParticlesRange`**：SoA 存储每粒子上一子步位置 $\mathbf{x}_i$、当前预测位置 $\mathbf{p}_i$、速度 $\mathbf{v}_i$ 与逆质量 $w_i = m_i^{-1}$（运动学/固定粒子 $w_i = 0$）。
- **约束图着色批次**：`FXPBDSpringConstraints` 与 `FXPBDBendingConstraints` 在初始化时使用 `FGraphColoring` 将无共享顶点的约束分入同一颜色桶，桶内通过 `.ispc` 内核做 AVX2/NEON 宽向量无锁并行更新。
- **双程分离阻尼开关**：`EXPBDSplitDampingMode::TwoPassBefore`（默认）为每条边维护独立乘子 $\lambda$（弹性）与 $\lambda_d$（阻尼）；弯曲约束同理支持 `p.Chaos.XPBDBending.SplitLambdaDamping = true`。

#### （c）具体算法、数学公式与原理解析

##### 1. XPBD 弹性/双程分离阻尼弹簧（`SoftsSpring.h`, `XPBDSpringConstraints.cpp`）
对连接粒子 $1, 2$、静长 $L_0$ 的边，令 $d = \|\mathbf{p}_1 - \mathbf{p}_2\|$，$\hat{\mathbf{d}} = (\mathbf{p}_1 - \mathbf{p}_2)/d$，约束 $C = d - L_0$，有效逆质量 $w = w_1 + w_2$。定义逆柔顺度 $\tilde{\alpha}^{-1} = k\Delta t^2$，临界阻尼系数与无量纲阻尼项为：

$$c = 2\zeta\sqrt{\frac{k}{w}} \cdot \frac{1}{L_0}, \qquad \beta\Delta t = c\Delta t, \qquad \Delta\mathbf{v}\Delta t = (\mathbf{p}_1 - \mathbf{x}_1) - (\mathbf{p}_2 - \mathbf{x}_2)$$

- **默认分离模式（`EXPBDSplitDampingMode::TwoPassBefore`）**——先单独求解阻尼、再单独求解弹性，核心目的是**防止高阻尼项 $\beta\Delta t$ 增大联合分母从而人为软化布料拉伸刚度**：
  - 独立阻尼程：

$$\Delta\lambda_d = \frac{-\beta\Delta t\left(\hat{\mathbf{d}}\cdot\Delta\mathbf{v}\Delta t\right) - \lambda_d}{\beta\Delta t\,w + 1}$$

  - 纯弹性程：

$$\Delta\lambda = \frac{-\tilde{\alpha}^{-1}(d - L_0) - \lambda}{\tilde{\alpha}^{-1} w + 1}, \qquad \Delta\mathbf{p}_1 = +w_1\Delta\lambda\hat{\mathbf{d}}, \qquad \Delta\mathbf{p}_2 = -w_2\Delta\lambda\hat{\mathbf{d}}$$

- **合并单乘子模式**：

$$\Delta\lambda = \frac{-\tilde{\alpha}^{-1}(d - L_0) - \lambda - \beta\Delta t\left(\hat{\mathbf{d}}\cdot\Delta\mathbf{v}\Delta t\right)}{(\tilde{\alpha}^{-1} + \beta\Delta t)w + 1}$$

##### 2. XPBD 二面角弯曲与双相屈曲（`XPBDBendingConstraints.cpp:238`）
对共享一条内部边的四顶点模板 $(p_1, p_2, p_3, p_4)$，以二面角差 $C = \theta - \theta_0$ 为约束，引入**双相屈曲刚度**以真实模拟织物大折角屈曲软化：

$$k_{\text{eff}} = \begin{cases} k_{\text{buckle}}, & \text{IsBuckled (超出屈曲角阈值)} \\ k, & \text{否则} \end{cases}, \qquad c = 2\zeta\sqrt{\frac{k_{\text{eff}}}{\sum_{i=1}^4 w_i}}$$

令 $\tilde{\alpha}^{-1} = k_{\text{eff}}\Delta t^2$、$\beta\Delta t = c\Delta t$，则拉格朗日乘子增量与四顶点修正为：

$$\Delta\lambda = \frac{-\tilde{\alpha}^{-1}(\theta - \theta_0) - \beta\Delta t \sum_{i=1}^4 (\mathbf{p}_i - \mathbf{x}_i)\cdot\nabla_i\theta - \lambda}{(\tilde{\alpha}^{-1} + \beta\Delta t)\sum_{i=1}^4 w_i \|\nabla_i\theta\|^2 + 1}, \qquad \Delta\mathbf{p}_i = \Delta\lambda\, w_i \nabla_i\theta$$

（开启 `p.Chaos.XPBDBending.SplitLambdaDamping = true` 时同样分离为独立阻尼程与弹性程）。

##### 3. XPBD 长程锚绳（Long-Range / Tether，`XPBDLongRangeConstraints.h:223`）
针对布料大步幅高速奔跑下的过度拉伸，将每个动态粒子通过单边绳索锚定至最近运动学顶点（`GetDelta` 仅在超长时返回正向 `Offset` 与方向 $\hat{\mathbf{d}}$）。柔顺度 $\tilde{\alpha} = 1/(k\Delta t^2)$（刚度范围 $[10^{-1}, 10^7]$）：

$$\Delta\lambda = \frac{\text{Offset} - \tilde{\alpha}\lambda}{1 + \tilde{\alpha}}, \qquad \mathbf{p}_{\text{end}} \leftarrow \mathbf{p}_{\text{end}} + \Delta\lambda\,\hat{\mathbf{d}}$$

##### 4. 气动阻力、升力与压力场（`VelocityField.h:245`, `VelocityField.cpp`）
对每个三角形（面积 $A = \frac{1}{2}\|\mathbf{e}_2 \times \mathbf{e}_1\|$，单位法线 $\hat{\mathbf{n}}$），取三角形质心相对风速 $\mathbf{v} = \mathbf{v}_{\text{wind}} - \frac{1}{3}(\mathbf{v}_0 + \mathbf{v}_1 + \mathbf{v}_2)$。默认空气密度 $\rho = 1.225$、阻力系数 $C_d = 0.5$、升力系数 $C_l = 0.1$。引入**层流（线性阻力）与湍流（二次阻力）混合因子**：

$$T_f = \frac{1 - T_r}{\|\mathbf{v}\|} + T_r$$

并根据风向相对法线的正负号（迎风内面 vs 迎风外面）分别选用 $(C_{dI}, C_{lI})$ 与 $(C_{dO}, C_{lO})$，加上法向气压项 $A C_p \hat{\mathbf{n}}$：

$$\mathbf{F}_{\text{tri}} = \frac{1}{2}\rho A T_f \begin{cases} (C_{dI} - C_{lI})(\mathbf{v}\cdot\hat{\mathbf{n}})\mathbf{v} + C_{lI}\|\mathbf{v}\|^2\hat{\mathbf{n}}, & \mathbf{v}\cdot\hat{\mathbf{n}} \ge 0 \\[6pt] (C_{lO} - C_{dO})(\mathbf{v}\cdot\hat{\mathbf{n}})\mathbf{v} - C_{lO}\|\mathbf{v}\|^2\hat{\mathbf{n}}, & \mathbf{v}\cdot\hat{\mathbf{n}} < 0 \end{cases} + A C_p \hat{\mathbf{n}}$$

该合力按 $1/3$ 均摊至三角形三个顶点参与外力积分。

##### 5. 胶囊/SDF/Skinned LevelSet/`FMLLevelSet` 碰撞与切向摩擦投影
在 `PBDSoftBodyCollisionConstraint.{h,cpp}` 中，每个布料粒子对图元碰撞体（球体、胶囊、锥形胶囊、凸包）以及批量 SDF 碰撞体（`TWeightedLatticeImplicitObject<FLevelSet>`、神经网络预测驱动的 `FMLLevelSet`）执行 $(\phi, \hat{\mathbf{n}}) = \text{PhiWithNormal}(\mathbf{p})$ 查询：
- **法向投影**：当穿透量 $\delta = t_{\text{cloth}}(i) + t_{\text{collider}} - \phi > 0$ 时，执行 $\mathbf{p} \leftarrow \mathbf{p} + \delta\hat{\mathbf{n}}_{\text{world}}$（或在缓存平面模式下生成 `FPBDPlanarConstraints`）。高速碰撞 CCD 针对上一帧碰撞体变换 `LastCollisionTransforms` 执行 `FindClosestIntersection`。
- **切向库仑摩擦**（`Private::ApplyFrictionAndReturnVelocity`）：先计入碰撞体表面速度 $\mathbf{v}_c = \mathbf{v}_{\text{col}} + \boldsymbol{\omega}_{\text{col}} \times (\mathbf{p} - \mathbf{x}_{\text{col}})$，计算相对切向位移：

$$\Delta\mathbf{x}_{\text{rel}} = (\mathbf{p} - \mathbf{x}) - \mathbf{v}_c\Delta t, \qquad \Delta\mathbf{x}_T = \Delta\mathbf{x}_{\text{rel}} - (\Delta\mathbf{x}_{\text{rel}}\cdot\hat{\mathbf{n}})\hat{\mathbf{n}}$$

$$\mathbf{p} \leftarrow \mathbf{p} - \min\!\left(\mu\delta,\; \|\Delta\mathbf{x}_T\|\right)\frac{\Delta\mathbf{x}_T}{\|\Delta\mathbf{x}_T\|}$$

---

### 2.2 ChaosFlesh：四面体超弹性本构模型与各向异性肌纤维

#### （a）模块作用与定位
`ChaosFlesh`（核心数学位于 `Engine/Source/Runtime/Experimental/Chaos/{Public,Private}/Chaos/{NeohookeanModel, NewtonCorotatedCache, XPBDCorotatedConstraints, XPBDCorotatedFiberConstraints}` 及 `Deformable/GaussSeidelNeohookeanConstraints.cpp`，插件层位于 `Engine/Plugins/Experimental/ChaosFlesh/`）用于高精度肌肉、脂肪与软组织体积形变仿真，支持 **XPBD** 与 **Gauss-Seidel Newton-SOR** 两套求解路径。

> **源码核实结论（无裸 StVK）**：经对 UE 5.10 `Chaos` 与 `ChaosFlesh` 全量代码库检索确认，**UE 5.10 未实现裸 Saint Venant-Kirchhoff（StVK）本构模型**（因 StVK 在大压缩与四面体翻转 $J < 0$ 下应变能失稳）。UE 5.10 全面采用 **Stable Neo-Hookean**、**Fixed Corotated** 与 **Blemker 2005 各向异性肌纤维** 三大抗翻转超弹性模型。

#### （b）核心数据结构与运动学量
对每个四面体单元 $(\mathbf{x}_0, \mathbf{x}_1, \mathbf{x}_2, \mathbf{x}_3)$：
- 静态参考边矩阵 $\mathbf{D}_m = [\mathbf{x}_1 - \mathbf{x}_0,\; \mathbf{x}_2 - \mathbf{x}_0,\; \mathbf{x}_3 - \mathbf{x}_0]$（预存 $\mathbf{D}_m^{-1}$），静体积 $V_0 = \frac{1}{6}|\det\mathbf{D}_m|$。
- 当前形变梯度 $\mathbf{F} = \mathbf{D}_s\mathbf{D}_m^{-1}$，体积比 $J = \det\mathbf{F}$。
- 由杨氏模量 $E$ 与泊松比 $\nu$ 导出的 Lamé 参数：

$$\mu = \frac{E}{2(1 + \nu)}, \qquad \lambda = \frac{E\nu}{(1 + \nu)(1 - 2\nu)}$$

#### （c）三大本构应变能密度 $\Psi(\mathbf{F})$、第一 Piola-Kirchhoff 应力 $\mathbf{P}(\mathbf{F})$ 与求解投影

##### 1. Stable Neo-Hookean（Macklin & Müller，`NeohookeanModel.cpp:12,23`）
令修正拉梅参数 $\hat{\lambda} = \mu + \lambda$，无应力参考偏移 $\gamma = 1 + \frac{\mu}{\hat{\lambda}}$（确保 $\mathbf{F}=\mathbf{I}$ 时 $\mathbf{P}(\mathbf{I})=\mathbf{0}$ 且在 $J \le 0$ 翻转区仍保持严格凸性复原力）：

$$\Psi_{\text{NH}}(\mathbf{F}) = \frac{\mu}{2}\left(\mathrm{tr}(\mathbf{F}\mathbf{F}^\top) - 3\right) + \frac{\hat{\lambda}}{2}(J - \gamma)^2$$

$$\mathbf{P}_{\text{NH}}(\mathbf{F}) = \frac{\partial\Psi_{\text{NH}}}{\partial\mathbf{F}} = \mu\mathbf{F} + \hat{\lambda}(J - \gamma) J\mathbf{F}^{-\top}$$

在 `FGaussSeidelNeohookeanTetrahedralConstraints`（`GaussSeidelNeohookeanConstraints.cpp`）中，对每个节点解析构造 $3\times 3$ 对角块海森矩阵：

$$\mathbf{H}_{ii} = c\mu\|\mathbf{g}_i\|^2\mathbf{I}_3 + c\hat{\lambda}\,\mathbf{l}\,\mathbf{l}^\top$$

并以超松弛因子 $\omega_{\text{SOR}}$ 执行逐节点牛顿-SOR 迭代更新，在大变形生物组织模拟中收敛远快于纯一阶 XPBD。

##### 2. Fixed Corotated（Stomakhin et al. 2012，`NewtonCorotatedCache.cpp:100,117`、`XPBDCorotatedConstraints.cpp`）
先通过 `Chaos::PolarDecomposition` 对 $\mathbf{F}$ 做极分解 $\mathbf{F} = \mathbf{R}\mathbf{S}$（$\mathbf{R} \in \mathrm{SO}(3)$）：

$$\Psi_{\text{CR}}(\mathbf{F}) = \mu\|\mathbf{F} - \mathbf{R}\|_F^2 + \frac{\lambda}{2}(J - 1)^2$$

$$\mathbf{P}_{\text{CR}}(\mathbf{F}) = 2\mu(\mathbf{F} - \mathbf{R}) + \lambda(J - 1)J\mathbf{F}^{-\top}$$

- **XPBD 偏应力 / 静水压分离投影（`FXPBDCorotatedTetrahedralConstraints`）**：将形变约束解耦为形状畸变（Deviatoric）与体积保持（Hydrostatic）两步投影，且支持通过 `ModifyDmInverseFromMuscleLength` 动态缩放参考形态实现主动肌收缩：
  - **偏应力约束（Deviatoric）**：

$$C_1 = \left\|\mathbf{F} - \alpha_J^{1/3}\mathbf{R}\right\|_F, \qquad \tilde{\alpha}_1 = \frac{1}{\Delta t^2 \mu V_0}, \qquad \Delta\lambda_1 = \frac{-C_1 - \tilde{\alpha}_1\lambda_1}{\tilde{\alpha}_1 + \sum_{k=0}^3 w_k \|\nabla_k C_1\|^2}$$

  - **静水压约束（Hydrostatic，当 $J - \alpha_J \ge \text{Tol}$ 时激活）**：

$$C_2 = J - \alpha_J, \qquad \tilde{\alpha}_2 = \frac{2}{\Delta t^2 \lambda V_0}, \qquad \Delta\lambda_2 = \frac{(\alpha_J - J) - \tilde{\alpha}_2\lambda_2}{\tilde{\alpha}_2 + \sum_{k=0}^3 w_k \|\nabla_k C_2\|^2}$$

##### 3. Blemker 2005 各向异性肌纤维模型（`XPBDCorotatedFiberConstraints.h`）
沿每个四面体的局部肌纤维方向向量 $\mathbf{v}_{\text{fiber}}$ 定义纤维拉伸比 $L = \|\mathbf{F}^\top \mathbf{v}_{\text{fiber}}\|$，将肌肉被动弹性势能 $F_p^{\text{int}}(L)$ 与神经激活度 $\alpha_{\text{act}}$ 调制的主动收缩势能 $F_a^{\text{int}}(L)$ 组合为单边 XPBD 纤维约束：

$$C_3(\mathbf{F}) = \sqrt{F_p^{\text{int}}(L) + \alpha_{\text{act}} F_a^{\text{int}}(L)}, \qquad \tilde{\alpha}_3 = \frac{\lambda_{\text{OFL}}}{\sigma_{\max}\Delta t^2 V_0}$$

源码内置生物力学默认常量：最佳纤维长度比 $\lambda_{\text{OFL}} = 1.4$、被动指数系数 $P_1 = 0.05$、$P_2 = 6.6$、峰值等长应力 $\sigma_{\max} = 3\times 10^5$。

#### （d）与上下游模块的交互机制与跨线程/队列同步边界
- **上游输入**：`UAF` / `USkeletalMeshComponent` 在 Worker Thread 完成骨骼求值后，将运动学锚点与碰撞体（胶囊/骨骼绑定 SDF/`FMLLevelSet`）提交给 `ChaosClothingSimulationSolver` 或 `ChaosFlesh` Deformable 求解器。
- **异步求解**：布料与软体均在独立并行任务中按固定子步运行（ISPC 向量化），与主刚体管线通过快照碰撞体隔离，无锁竞争。
- **下游输出**：模拟后的顶点位移与重算切线/法线写入 `FClothingSimulationOutputData` / `FleshDeformer` 顶点缓冲区，由 Render Thread 传入 GPU 蒙皮与 DeformerGraph 渲染。

---

## 3. Mover 2.0、ChaosMover 与 MoverAnimNext

### 3.1 模块作用与定位
`Mover 2.0`（`Engine/Plugins/Experimental/Mover/`）、`ChaosMover`（`Engine/Plugins/Experimental/ChaosMover/`）与 `MoverAnimNext`（`Engine/Plugins/Experimental/MoverAnimNext/`）共同构成了 UE 5.10 面向下一代多人确定性动作游戏的**数据驱动移动框架**，全面替代传统紧耦合单体 `UCharacterMovementComponent`。其核心突破在于：
1. **状态与逻辑彻底分离**：输入、同步态、辅助态均为可网络序列化、可对比回滚、可插值的纯结构体集合。
2. **双后端可插拔**：既支持运动学扫描的 `NetworkPrediction` 后端，又支持在 **Chaos 异步物理线程（PT）** 中直接耦合刚体约束的 `ChaosMover` 后端。
3. **动画-移动同频确定性闭环**：`MoverAnimNext` 将 UAF 动画图内联进物理/移动固定步长内求值，并把动画状态快照直接打包进 `FMoverSyncState`，使根运动与物理碰撞一起参与确定性网络回滚。

### 3.2 核心数据结构与状态模型
源码位于 `Engine/Plugins/Experimental/Mover/Source/Mover/Public/{MoverSimulationTypes.h, MoverSyncState.h, MoverTypes.h, LayeredMove.h}`：

| 核心结构体 | 字段组成与职责 | 序列化 / 回滚 / 插值能力 |
| :--- | :--- | :--- |
| **`FMoverTickStartData`** | `{ FMoverInputCmdContext InputCmd; FMoverSyncState SyncState; FMoverAuxStateContext AuxState; }` | 单次仿真步的只读完整输入快照 |
| **`FMoverSyncState`** | `FName MovementMode`、`FLayeredMoveGroup LayeredMoves`、`FLayeredMoveInstanceGroup LayeredMoveInstances`、`FMovementModifierGroup MovementModifiers`、`FMovementModifierInstanceGroup InstancedMovementModifiers`、`FMoverDataCollection SyncStateCollection` | `WithNetSerializer = true`（绕过 UPROPERTY 反射直接流式序列化集合）；实现 `ShouldReconcile`、`Interpolate`（模式/分层动作取 `To`，`SyncStateCollection` 按 `Pct` 插值） |
| **`FMoverDefaultSyncState`** | 位于 `SyncStateCollection` 内：`Location`、`Orientation`、`Velocity`、`MoveDirectionIntent`、`MovementBase` | 所有 Mover Actor 必备核心运动学同步态 |
| **`FMoverAuxStateContext`** | `FMoverDataCollection AuxStateCollection` | 低频变更配置（最大速度、重力、胶囊体尺寸等），独立做 `ShouldReconcile` |
| **`FMoverTimeStep`** | `{ ServerFrame, BaseSimTimeMs, StepMs, bIsResimulating, bIsFirstResimFrame }` | 携带权威帧号、毫秒仿真钟与回滚重演标记 |
| **`EMoverTickPhase`** | `ProduceInput` → `SimulateMovement` → `ApplyState` | 供外部系统（如 UAF 模块）精确挂接 Tick 前置依赖 |

### 3.3 `LayeredMove` 优先级与 4 种 `EMoveMixMode` 混合语义
源码：`LayeredMove.h`、`Private/LayeredMoveGroup.cpp`、`Private/MoveLibrary/MovementMixer.cpp`。

UE 5.10 同时兼容旧结构体派生 `FLayeredMoveBase` 与新一代**数据/逻辑分离架构** `FLayeredMoveInstance`（纯数据，进 `FMoverSyncState` 同步）+ `ULayeredMoveLogic`（无状态逻辑对象），均携带 `EMoveMixMode MixMode`、`uint8 Priority`、`float DurationMs`（`>0` 定时失效、`0` 仅执行一帧、`<0` 手动结束）、`double StartSimTimeMs` 与结束速度策略 `FLayeredMoveFinishVelocitySettings`（`MaintainLastRootMotionVelocity`、`SetVelocity`、`ClampVelocity`——注意 `ClampVelocity` 不截断向下的负 Z 坠落速度，但截断正 Z 上升速度）。

1. **优先级仲裁（`FMovementMixer::CheckPriority`）**：数值越大的 `Priority` 胜出；若优先级相同，**更早启动**者胜出（`StartSimTimeMs < CurrentLayeredMoveStartTimeMs`）。
2. **四种 `EMoveMixMode` 混合语义**：
   - **`AdditiveVelocity`**：将 `LinearVelocity` 与 `AngularVelocityDegrees` 累加至分层结果；但若本步已有 `OverrideVelocity` 或 `OverrideAll` 赢得分层仲裁，则叠加项在分层阶段被抑制，而在 `MixProposedMoves` 中叠加到基础移动模式的 `FProposedMove` 上。
   - **`OverrideVelocity`**：赢得优先级后，覆写线速度与角速度（保留基础模式的 `PreferredMode` 与意图）。
   - **`OverrideAll`**：赢得优先级后，整体替换整个 `FProposedMove`（含 `PreferredMode`、`DirectionIntent`、速度）。
   - **`OverrideAllExceptVerticalVelocity`**：替换水平速度、模式与意图，但**保留现有竖直速度**（沿 `UpDirection` 单位向量 $\hat{\mathbf{u}}$ 的投影）：

$$\mathbf{v}_{\text{out}} = \left(\mathbf{v}_{\text{in}} - \operatorname{proj}_{\hat{\mathbf{u}}}\mathbf{v}_{\text{in}}\right) + \operatorname{proj}_{\hat{\mathbf{u}}}\mathbf{v}_{\text{existing}}$$

   特别地，当根运动分层动作携带标签 `Mover_AnimRootMotion` 且当前 `UMovementMode` 带有 `Mover_SkipVerticalAnimRootMotion` 标签时，混合器会自动将 `OverrideAll` 降级转换为 `OverrideAllExceptVerticalVelocity`，使重力自由落体与动画水平根运动无缝共存。

### 3.4 残余时间子步状态机与防死循环机制
源码：`Engine/Plugins/Experimental/Mover/Source/Mover/Private/MovementModeStateMachine.cpp:350-810`。

`UMovementModeStateMachine::OnSimulationTick` 采用**残余时间驱动的子步循环**（`while (SubTimeStep.StepMs > 0)`），使单帧内“跑动 → 踩空触发 Transition → 切换 Falling 模式并消费剩余时间”在同一步内原子完成：

```mermaid
flowchart TD
  L0["进入子步循环 (SubTimeStep.StepMs > 0)"] --> L1["1. 解析 Logic / 清理取消项 / 淘汰到期 Modifier (上子步消耗 > 0ms) / 激活与 OnPreMovement"]
  L1 --> L2["2. 应用队列 InstantMovementEffects (若切模式则立即更新 CurrentMode)"]
  L2 --> L3["3. MovementMixer 混合 LayeredMoveInstances + Legacy LayeredMoves (首帧遵循 PreferredMode)"]
  L3 --> L4["4. CurrentMode->GenerateMove -> MixProposedMoves -> Finish ResidualVelocity -> FinalizeMoveMix"]
  L4 --> L5{"5. 评估 CurrentMode->Transitions 与 GlobalTransitions"}
  L5 -- "触发转换" --> L5A["写 NextModeName / 全额退还 RemainingMs = StepMs / Transition->Trigger (受 MaxConsecutiveFullRefundedSubsteps 限制)"]
  L5 -- "未触发" --> L5B["执行 CurrentMode->SimulationTick -> 输出已用与剩余时间 RemainingMs"]
  L5A --> L6["6. 后置 InstantEffects -> 推进 BaseSimTimeMs -> AdvanceToNextMode -> OnPostMovement"]
  L5B --> L6
  L6 --> L7{"RemainingMs > 0?"}
  L7 -- "是" --> L0
  L7 -- "否" --> DONE["结束本帧 SimulationTick"]
```

- **全额时间退还与防死循环护栏**：当 Transition 触发时，不执行旧模式的 `SimulationTick`，而是将本子步全部时间 `RemainingMs = SubTimeStep.StepMs` 原样退还给下一个模式立即执行；为了防止两个模式在 0 ms 内互相乒乓跳转导致死循环，引擎强制以 `MaxConsecutiveFullRefundedSubsteps` 限制连续全额退还次数，并确保只有在前一子步确实消耗了 $> 0$ ms 时才令 `bRemoveFinishedLayeredMoves = true` 淘汰到期 Modifier。
- **回滚处理（`OnSimulationPreRollback` / `OnSimulationRollback`）**：恢复到权威 `MovementMode` 时**不重新触发 `OnEnter`**（避免重复副作用），并清除所有满足 `SchedulingInfo.ShouldRollBackAtTimeStep(NewBaseTimeStep)` 的排队 LayeredMove 与 InstantEffect。

### 3.5 地板检测、台阶攀爬、双墙折缝滑动与转向刹车数学
源码：`Engine/Plugins/Experimental/Mover/Source/Mover/Private/MoveLibrary/{FloorQueryUtils.cpp, GroundMovementUtils.cpp, MovementUtils.cpp}`。

关键工程常量：
- `MIN_FLOOR_DIST = 1.9f` cm、`MAX_FLOOR_DIST = 2.4f` cm（悬浮目标中心 `AvgFloorDist = 2.15f` cm）
- `SWEEP_EDGE_REJECT_DISTANCE = 0.15f` cm、`MAX_STEP_SIDE_DOT = 0.08f`、`VERTICAL_SLOPE_NORMAL_MAX_DOT = 0.001f`、`SMALL_MOVE_DISTANCE = 1e-3`

1. **地板扫描（`ComputeFloorDist`）**：
   - 使用收缩胶囊体向下扫掠：缩放因子 `ShrinkScale = 0.9f`，高度收缩 `ShrinkHeight = (H - R) * 0.1f`，扫掠距离 `TraceDist = FloorSweepDist + ShrinkHeight`。
   - 若起点即穿透或命中点超出边缘容差 `IsWithinEdgeTolerance`（有效半径 $r_{\text{eff}} = R - 0.15$），则以更激进的半径收缩与 `ShrinkScaleOverlap = 0.1f` 重试。
   - **可行走判据**：$\hat{\mathbf{n}}_{\text{impact}} \cdot \hat{\mathbf{u}} \ge \cos\theta_{\text{walk}}$（遵循碰撞体 `FWalkableSlopeOverride`）。
   - **平底盒与栖息半径（Flat-Base & Perch）**：启用平底模式时以胶囊内接正方形盒（半宽 $\text{halfExtent} = 0.707\,r_{\text{eff}}$）分别在 $45^\circ$ 与 $0^\circ$ 朝向扫掠；边缘栖息判定有效半径 `ValidPerchRadius = clamp(R - PerchRadiusThreshold, 0.1, R)`，防止角色脚尖悬空站立在极窄棱边上；若均失败则退化为中心射线检测。
2. **三段可逆台阶攀爬（`TryMoveToStepUp`）**：包裹在 `FScopedMovementUpdate` 事务块内执行三步试探：
   - ① 向上扫掠 `MaxStepHeight - FloorDist`；
   - ② 向前扫掠 `MoveDelta`（遇阻调用 `TryWalkToSlideAlongSurface` 沿表面滑动）；
   - ③ 向下扫掠 `MaxStepHeight + 2 * MAX_FLOOR_DIST` 落回新地面。
   仅当实际抬升高度 $\le \text{MaxStepHeight}$、落点可行走、在边缘容差内且满足 `ValidPerchRadius` 时提交事务，否则调用 `RevertMove()` 零残留回滚。
3. **单墙与双墙折缝滑动公式（`ComputeSlideDelta`, `ComputeTwoWallAdjustedDelta`）**：
   - **单墙滑动**：命中法线 $\hat{\mathbf{n}}_1$、命中时间比例 $t_1 \in [0,1]$：

$$\boldsymbol{\Delta}_1 = \operatorname{ProjectToPlane}(\boldsymbol{\Delta},\; \hat{\mathbf{n}}_1)\,(1 - t_1)$$

   - **双墙折缝滑动**：滑行中撞击第二面墙 $\hat{\mathbf{n}}_2$（时间比例 $t_2$）。当两墙形成锐角/直角夹角（$\hat{\mathbf{n}}_1 \cdot \hat{\mathbf{n}}_2 \le 0$）时，沿两墙交线折缝向量推进：

$$\hat{\mathbf{d}}_{\text{crease}} = \operatorname{normalize}(\hat{\mathbf{n}}_2 \times \hat{\mathbf{n}}_1), \qquad \boldsymbol{\Delta}_2 = (\boldsymbol{\Delta}_1 \cdot \hat{\mathbf{d}}_{\text{crease}})(1 - t_2)\,\hat{\mathbf{d}}_{\text{crease}}$$

   若 $\boldsymbol{\Delta}_2$ 与原始移动意图反向则取反或归零；当两墙近乎共面（$\hat{\mathbf{n}}_1 \cdot \hat{\mathbf{n}}_2 \approx 1$）时额外施加 $+0.01\,\hat{\mathbf{n}}_2$ 推离微调防止卡死。
4. **地面转向加速与刹车公式（`ComputeVelocity`）**：
   - **转向助推（`TurningBoost`）**：在不增加当前速率 $\|\mathbf{v}\|$ 的前提下，将速度向量快速转向控制加速度方向 $\hat{\mathbf{a}}_{\text{ctrl}}$，消除冰面漂移感：

$$\mathbf{v} \leftarrow \mathbf{v} + \left(\hat{\mathbf{a}}_{\text{ctrl}}\|\mathbf{v}\| - \mathbf{v}\right)\min\!\left(\operatorname{clamp}(\Delta t \cdot \text{TurningBoost},\; 0,\; 1)\cdot\text{Friction},\; 1\right)$$

   - **超速与停止刹车**：当当前速率超过目标速度（或无输入）时按摩擦与减速度共同衰减：

$$\|\mathbf{v}\| \leftarrow \max\!\left(\|\mathbf{v}\| - \left|\text{Friction}\cdot\|\mathbf{v}\| + \text{Decel}\right|\Delta t,\; 0\right)$$

### 3.6 双后端对比（Kinematic `NetworkPrediction` vs `ChaosMover`）与 `MoverAnimNext` 确定性闭环
- **Kinematic `NetworkPrediction` 后端**（`MoverNetworkPredictionLiaison.h`）：`UMoverNetworkPredictionLiaisonComponent : UNetworkPredictionComponent` 模板实例化 `TNetworkPredictionStateTypes<FMoverInputCmdContext, FMoverSyncState, FMoverAuxStateContext>`，实现 `ProduceInput`、`SimulationTick`、`ShouldReconcile`、`RestoreFrame`、`FinalizeFrame`、`FinalizeSmoothingFrame`，驱动运动学胶囊扫掠。
- **`ChaosMover` 异步物理后端**（`ChaosMoverBackend.h`, `ChaosMoverSimulation.cpp`）：完全运行于 **Chaos 异步物理线程（PT）**。通过 `UChaosMoverSubsystem` 注册异步预步进回调，配合 `UNetworkPhysicsComponent`（`FAsyncNetworkPhysicsComponent` 历史环形缓冲 + `FChaosMoverInputStateHandler` + Proposed-Auth SimActions）直接驱动刚体的 `Chaos::FCharacterGroundConstraint` 与驱动关节 `FJointConstraint`，并在回滚期间通过 Blackboard 的 `BackupState`/`RestoreState` 恢复非同步辅助数据。
- **`MoverAnimNext` 在 PT 内联执行 UAF 的确定性闭环**（`UAFMoverSimulationHost.h`, `UAFMoverGraphStep.h`, `UAFMoverOutputCache.h`, `RigUnit_UAFMoverStep.h`, `UAFMoverSnapshotSyncExtension.h`, `Private/UAFMoverChaosHost.h`）：
  1. `IUAFMoverSimulationHost` 提供两个宿主实现：`UAFMoverChaosHost`（挂载到 PT 上的 `UChaosMoverSimulation`）与 `UAFMoverKinematicHost`（挂载到运动学 Mover）。
  2. 在每个 Mover 固定步内，宿主调用 `UE::UAF::Mover::RunGraphStepOnce` **直接在模拟线程（对 ChaosMover 即异步物理线程 PT）执行 UAF 步进图**：先从当前状态恢复确定性 UAF 快照 → 执行步进 RigVM 事件 → 将生成的根运动通过 `SetStepRootMotion` 回馈至 `FUAFMoverMixer` → 捕获新 UAF 快照。
  3. 启用 `UAFMover.SnapshotInSyncState` 时，`FUAFMoverSnapshotSyncExtension` 将该确定性 UAF 快照**直接内嵌进 `FMoverSyncState`** 随网络帧复制与回滚——当发生服务器纠偏重演时，动画状态机、姿态时间与根运动随物理步逐帧完美重演，零漂移。
  4. 步内专用 RigUnit（`RigUnit_UAFMoverStep.h`）暴露 `GetStepInfo`、`GetTransformState`、`GetMovementMode`、`GetGameplayTags`、`GetFloorResult`、`GetStepTrajectory`、`GetMotionMatchingTrajectory`（视觉组件空间下的历史+预测未来轨迹）、`SetStepPose`、`SetStepRootMotion`。
  5. 下游渲染帧呈现时，`FUAFMoverOutputCacheComponent` 每模块执行缓存一次，`UAFMoverInterpolatedPoseNode` 对固定步长产出的缓存姿态在渲染帧时间戳间做平滑插值，而 `FRigVMTrait_ModuleEventDependency_MoverComponentTickFunctions` 负责将外层 UAF 模块 Tick 精准锚定到 `EMoverTickPhase::{ProduceInput, SimulateMovement, ApplyState}`。

#### （d）与上下游模块的交互机制与跨线程/队列同步边界
- **GT ↔ PT（ChaosMover）**：GT 在 `ProduceInput` 填充 `FMoverInputCmdContext` 并交由 `UNetworkPhysicsComponent` 随 `AsyncPhysicsInput` 推向 PT；PT 执行 `UChaosMoverSimulation` + `UAFMoverChaosHost` 后，一方面输出力/目标写入 `FCharacterGroundConstraint` 参与本步 Chaos 求解，另一方面把最新的 `FMoverSyncState` 与步姿态缓存回传 GT/WT 做 2-step 插值呈现。
- **Mover ↔ UAF**：彻底打破“动画只能滞后物理一帧”的宿命——根运动驱动部分（含 Motion Matching 决策）下沉至 PT 同频执行，装饰性全身求解（ControlRig / 物理布料 / MLDeformer）保留在 WT 渲染帧率下以插值姿态驱动。

---

## 4. UAF（Unreal Animation Framework）与动画全生态

### 4.1 UAF 核心架构：`UafModule`、`FTraitStack`、`FEvaluationVM`、`FLODPose` 与 `FAbstractSkeleton`

#### （a）模块作用与定位
`UAF`（旧称 `AnimNext`，位于 `Engine/Plugins/Experimental/UAF/`，下辖 17 个子插件：`UAF`, `UAFAnimGraph`, `UAFAnimNode`, `UAFChooser`, `UAFControlRig`, `UAFPoseSearch`, `UAFStateTree`, `UAFWarping`, `UAFLayering`, `UAFMirroring`, `UAFMass`, `UAFACLPlugin`, `UAFAnimGen`, `UAFDefaultNotifies`, `UAFSandbox`, `UAFSharedAssets`, `UAFTestSuites`）是 UE 5.10/6.0 面向多线程、零 UObject 耦合、彻底脱离传统蓝图 AnimInstance 束缚的新一代可组合动画运行框架。

#### （b）核心数据结构与位布局
1. **模块事件与任务同步**（`RigUnit_AnimNextModuleEvents.h`, `ModuleTickFunction.h`, `ScriptEventPhase.h`）：
   - `EScriptEventPhase::{PreExecute, Execute}` 将每次模块执行严格划分为绑定收集与业务求值。
   - `FModuleEventTickFunction : FTickFunction`（`bRunOnAnyThread = true`）结合 `UE::Tick::FActiveSyncWorkHandle`（`TaskSyncManager`）进行批量工作线程派发，并维护 MPSC 无锁队列 `PreExecuteTasks` / `PostExecuteTasks` 及回主线程收尾队列 `PostExecuteGameThreadTaskList`。
2. **Trait 组合与栈式求值虚拟机**（`Trait.h`, `EvaluationProgram.h`, `EvaluationVM.h`）：
   - `FTrait` 使用编译期 FNV1a32 `FTraitUID`，将共享只读资产数据 `FSharedData` 与实例动态数据 `FInstanceData` 分离，实现 `ITraitInterface`（`IUpdate`、`IEvaluate`、`IHierarchy`），线性拼装成 `FTraitStack` / `FNodeTemplate` + `FNodeDescription` + `FNodeInstance`。
   - `FEvaluationVM` 管理多个带名称和 FNV1a32 `TypeID` 校验的强类型栈（`FEvaluationVMStack`），每个栈条目头部严格 16 字节对齐（`EvaluationVM.h:82-105`）：

```cpp
// Engine/Plugins/Experimental/UAF/UAFAnimGraph/Source/UAFAnimGraph/Public/EvaluationVM/EvaluationVM.h:82-105
struct alignas(16) FEvaluationVMStackEntry final {
    union {
        FEvaluationVMStackEntry* Prev = nullptr;
        uint64 DummyPadding; // 保证 32/64 位统一 8 字节
    };
    uint32 Size  = 0;        // 含本头部的总分配字节数
    uint32 Flags = 0;        // 元数据标志
    // 紧随其后即为 16 字节对齐的载荷数据（如 FKeyframeState / FLODPose）
};
static_assert(sizeof(FEvaluationVMStackEntry) == 16);
```

3. **LOD 前缀截断骨架与 SoA 姿态**（`ReferencePose.h`, `LODPose.h`）：
   - **`TReferencePose`**：`ReferenceLocalTransforms` 采用 SoA `TTransformArray` 并**按 LOD 优先级排序（高 LOD 保留骨骼排在数组前缀）**。开启 `EReferencePoseGenerationFlags::FastPath`（bit 0）时，只需存储一份 `LOD0` 映射表，任意 `LODLevel` 均通过 $O(1)$ 前缀切片 `MakeArrayView(Data, LODNumBones[LODLevel])` 截断完成降级！同时自带 `uint32 SerialNumber` 供外部缓存快速失效校验。
   - **`FLODPose`**（`LODPose.h:19-43`）：非拥有视图，仅持有 SoA `FTransformArrayView LocalTransformsView`、`const FReferencePose* RefPose`、`int32 LODLevel` 与 **6-bit 位域 `ELODPoseFlags : uint8`**：

| Bit | `ELODPoseFlags` 枚举项 | 语义 |
| :--- | :--- | :--- |
| `1 << 0` | `Additive` | 标记为叠加姿态 |
| `1 << 1` | `DisableRetargeting` | 跳过骨架重定向 |
| `1 << 2` | `UseRawData` | 使用未压缩源数据 |
| `1 << 3` | `UseSourceData` | 使用原始资产数据 |
| `1 << 4` | `MeshSpaceAdditive` | 模型空间叠加姿态 |
| `1 << 5` | `LocalSpaceAdditive` | 局部空间叠加姿态 |

4. **`FAbstractSkeleton` 与 `FPoseValueBundle`**（`AbstractSkeletonLabelBinding.h`, `PoseValueBundle.h`）：
   - `UAbstractSkeletonLabelBinding` 将跨骨架语义标签 `FUAFLabelReference` 映射到具体 `USkeleton` 上的 `FName AttributeName`；`UAbstractSkeletonSetBinding` 管理语义属性集合（如“上肢”、“手部 IK”），使动画图无需硬编码骨骼名即可在任意拓扑骨架间复用。
   - `FPoseValueBundle` 以强类型映射表同时承载绑定与未绑定属性（`FBoneTransformAnimationAttribute`、浮点曲线、`IAnimRootMotionProvider::AttributeName`），流经 `FUAFAnimOp` 与 `UE::UAF::Transformers`。

#### （c）执行相位与双阶段求值原理
1. **编译期注入的 GT/WT 绑定分离**：编译器自动在每个 UAF 模块中插入：
   - `FRigUnit_AnimNextExecuteBindings_GT`（`Phase = PreExecute`, `SortOrder = 0`, `IsGameThreadTask = true`）：仅在 GT 运行，安全抓取 UObject/Actor/Component 上的外部变量值快照至 RigVM 外部变量内存；
   - `FRigUnit_AnimNextExecuteBindings_WT`（`Phase = PreExecute`, `SortOrder = 1`, `IsTask = false`）：在 Worker Thread 事件开始时**内联**运行，处理线程安全的跨变量计算与派生绑定。
2. **用户事件相位（`Phase = Execute`）**：`FRigUnit_AnimNextInitializeEvent` → `FRigUnit_AnimNextPrePhysicsEvent`（`TG_PrePhysics`）→ `FRigUnit_AnimNextPostPhysicsEvent`（`TG_PostPhysics`）。
3. **Update / Evaluate 分离**：先沿 Trait 树做 `IUpdate` 更新状态机/时间轴并裁剪零权重分支；再做 `IEvaluate` 收集不可变指令序列 `FEvaluationProgram`（`FAnimNextEvaluationTask` 列表）；最后由 `FEvaluationVM` 按栈机模式一次线性执行，极大减少虚拟函数调用与缓存抖动。

#### （d）与上下游模块的交互机制与跨线程/队列同步边界
- **GT → WT 严格隔离**：所有对 Actor/Component/UObject 的读取收敛在 `ExecuteBindings_GT`（`SortOrder = 0`）中快照至 `ExternalVariableRuntimeData`，随后的 `ExecuteBindings_WT`、`IUpdate`、`IEvaluate` 及 `FEvaluationVM` 全程在 `TaskSyncManager` 调度的 Worker Thread 并发运行，无锁、零 UObject 指针访问；仅需回主线程触发的通知通过 `PostExecuteGameThreadTaskList` 延迟投递。
- **与 Mover / PoseSearch 同步**：通过 `FRigVMTrait_ModuleEventDependency_MoverComponentTickFunctions` 与 `FAnimNextInteractionIslandDependency` 向 Tick 图注册前置/后继依赖，确保状态与交互结果完全就绪。

---

### 4.2 PoseSearch（Motion Matching 与多角色 `InteractionAlign`）

#### （a）模块作用与定位
`PoseSearch`（`Engine/Plugins/Animation/PoseSearch/` + `Engine/Plugins/Experimental/UAF/UAFPoseSearch/`）是 UE 5.10 的数据驱动动作匹配引擎，通过高维运动特征向量、离群值鲁棒标准化、PCA 降维、KD-Tree / VP-Tree 最近邻剪枝以及多角色交互岛求解，替代手工状态机完成自然移动与双人/多人协同动作对齐。

#### （b）核心数据结构、全部 14 通道与位布局
1. **全部 14 个核心 Schema 特征通道**（`Public/PoseSearch/PoseSearchFeatureChannel_*.h`）：
   1. `Trajectory`（过去/未来根位置、朝向与速度轨迹）
   2. `Pose`（骨骼组局域位置/速度/朝向复合通道）
   3. `Position`（单骨位置）
   4. `Velocity`（单骨线速度）
   5. `Heading`（单骨轴向朝向）
   6. `Phase`（周期动作相位编码）
   7. `Padding`（**16 字节 SIMD 对齐填充通道**）
   8. `TimeToEvent`（距指定 `GameplayTag` 事件的时间）
   9. `Curve`（动画曲线值）
   10. `Distance`（相对距离特征）
   11. `Group`（通道分组加权与共享作用域）
   12. `SamplingTime`（采样时间戳）
   13. `PermutationTime`（排列时间偏移）
   14. `FilterCrashingLegs`（防双腿交叉打结过滤通道）
   *(注：`UAFPoseSearch` 额外扩展了直接读取 RigVM 变量的 `DistanceFromAnimNextVar`、`HeadingFromVar`、`PositionFromVar` 通道。)*

2. **紧凑位打包元数据 `FPoseMetadata`**（`PoseSearchIndex.h:21-81`）：数据库中每一帧采样姿态的元数据压缩在极小位宽内：

```cpp
// Engine/Plugins/Animation/PoseSearch/Source/Runtime/Public/PoseSearch/PoseSearchIndex.h:21-32
struct FPoseMetadata {
    uint32  ValueOffset      : 27; // 最大索引 134,217,727 个 float 特征偏移
    uint32  AssetIndex       : 20; // 最大支持 1,048,575 个 FSearchIndexAsset
    bool    bBlockTransition :  1; // 禁止从当前状态切换至此姿态
    FFloat16 CostAddend      = 0.f;// 烘焙的半精度基础代价偏置 (Notify/Base/Looping)
};
```

3. **`FPoseSearchCost`**（`PoseSearchCost.h:9-103`）：Shipping 下仅保留单个 `float TotalCost`（默认 `MAX_flt`），Editor 下额外记录 4 项分解偏置用于 Rewind Debugger 诊断。

#### （c）具体算法、数学公式与原理解析

##### 1. 离群值鲁棒 MAD 归一化（`PoseSearchDerivedData.cpp:250-422, 676-734`）
UE 5.10 **摒弃传统 L2 标准差**，在 `FMeanDeviationCalculator::CalculateEntriesMeanDeviation`（引用 Gorard 2005）中使用**平均绝对偏差（MAD）**以避免极端冲刺/跳跃帧污染特征尺度：对每个特征分组，先求均值 $\bar{\mathbf{x}}$，再计算平均欧氏偏差并设下限 `MinFeatureMeanDeviation = 0.1f`（否则退回 $1.0$）：

$$d_g = \max\!\left(0.1,\; \frac{1}{N}\sum_{i=1}^N \left\|\mathbf{x}_{i,g} - \bar{\mathbf{x}}_g\right\|_2\right)$$

将权重（可选经 `Normalize` / `NormalizeWithCommonSchema` 跨 Schema 归一化）与偏差合并进预计算平方根权重向量 `WeightsSqrt`：

$$w_{\text{sqrt},j} = \frac{\sqrt{w_j}}{d_j}$$

##### 2. 确定性协方差 PCA 投影与重构（`PoseSearchDerivedData.cpp:737-860`, `PoseSearchIndex.cpp:671-747`）
- 构造加权样本矩阵 $\tilde{\mathbf{X}} = \mathbf{X} \odot \mathbf{w}_{\text{sqrt}}$，列均值 $\boldsymbol{\mu} = \operatorname{colwise\_mean}(\tilde{\mathbf{X}})$，中心化 $\mathbf{C} = \tilde{\mathbf{X}} - \mathbf{1}\boldsymbol{\mu}^\top$。
- **确定性协方差计算**：显式按行列点积 $\Sigma_{rc} = \frac{1}{N - 1}\,\mathbf{c}_r \cdot \mathbf{c}_c$ 避免 BLAS/多线程浮点归约次序差异，确保不同 CPU 构建出**逐比特一致的 DDC 缓存**。随后通过 `Eigen::SelfAdjointEigenSolver` 取前 $K$（`NumberOfPrincipalComponents`，默认 `4`）个主特征向量构成投影矩阵 $\mathbf{P} \in \mathbb{R}^{D \times K}$。
- 运行时查询投影与剔除原始特征后的重构公式：

$$\mathbf{q}_{\text{PCA}} = \left(\mathbf{q}\odot\mathbf{w}_{\text{sqrt}} - \boldsymbol{\mu}\right)\mathbf{P}, \qquad \hat{\mathbf{x}} = \left(\mathbf{z}_{\text{PCA}}\mathbf{P}^\top + \boldsymbol{\mu}\right) \oslash \mathbf{w}_{\text{sqrt}}$$

##### 3. KD-Tree 与 VP-Tree 空间检索剪枝（`KDTree.h`, `VPTree.h`, `PoseSearchDatabase.cpp:2093,2518`）
- **KD-Tree**：基于 nanoflann 在 $K$ 维 `PCAValues` 空间构建（默认 `KDTreeMaxLeafSize = 16`），以平方欧氏距离搭配 `FKNNMaxHeapResultSet` 召回 Top-$k$ 候选（`KDTreeQueryNumNeighbors`），再通过 16 字节对齐 SIMD 核 `EvaluatePoseKernel`（`CompareFeatureVectors<true>`）在全维空间精算精确代价。
- **VP-Tree（Vantage-Point Tree，`FVPTree::FindNeighbors`）**：为使度量空间**三角不等式**严格成立，`FVPTreeDataSource::GetDistance` 使用**未平方的欧氏距离** $d(\mathbf{a}, \mathbf{b}) = \sqrt{\sum_j (a_j - b_j)^2}$。设当前优势点为 $v$，中位球半径为 $\mu = \text{Node.Distance}$，当前第 $k$ 近邻距离上界为 $\tau$，则子树剪枝判据为：

$$\text{探索左子树（球内）} \iff d(v, q) < \mu + \tau, \qquad \text{探索右子树（球外）} \iff d(v, q) \ge \mu - \tau$$

##### 4. 完整总代价公式、早退与镜像机制核实
源码：`PoseSearchCost.h:21`, `PoseSearchDatabase.h:542-566`, `PoseSearchAssetIndexer.cpp:200-227`, `PoseSearchDatabase.cpp:187,1867`：

$$C_{\text{total}} = \sum_{j=1}^D \left((p_j - q_j)\,w_{\text{dyn,sqrt},j}\right)^2 + C_{\text{meta}} + C_{\text{cont\_pose}} + C_{\text{cont\_inter}} + C_{\text{cont\_ctx\_inter}}$$

- **$C_{\text{meta}}$（烘焙进 `FPoseMetadata::CostAddend`）**：初值为数据库 `BaseCostBias`（默认 `0.f`）；若采样帧被 `UAnimNotifyState_PoseSearchModifyCost` 覆盖则替换为 Notify 代价；若所属资产为循环动作，再叠加 `LoopingCostBias`（默认 `-0.005f`）。
- **运行时偏置项**：`ContinuingPoseCostBias`（默认 `-0.01f`，抑制高频抖动切换）、`ContinuingInteractionCostBias`（`0.f`）、`ContinuingContextInteractionCostBias`（`0.f`），三者均可被活跃动画上的对应 `UAnimNotifyState_*` 动态覆盖。
- **数据库级早退**：若当前已有最优代价满足 $C_{\text{best}} < \text{MinCostAddend} + C_{\text{cont\_pose}} + C_{\text{cont\_inter}} + C_{\text{cont\_ctx\_inter}}$（因特征平方和非负），直接整库跳过搜索。
- **镜像核实说明**：UE 5.10 **不存在**独立的运行时 `MirrorMismatchCostBias` 字段；镜像动画在离线索引阶段即通过 `UMirrorDataTable` 生成独立的 `FSearchIndexAsset`（`bMirrored = true`），镜像切换的代价差异自然由特征不相似度与 `ContinuingPoseCostBias` 共同决定。

##### 5. 多角色 `InteractionIsland` 与 UAF `InteractionAlign`
- **`UPoseSearchInteractionSubsystem` & `FPoseSearchInteractionIsland`**（`PoseSearchInteractionIsland.cpp`）：将临近且存在交互意向的多个角色聚类为独立交互岛，对多 Role Schema 执行组合搜索，并按「有效性 → 角色数量降序 `NumRoles` → `PoseCost` 升序」贪心分配互不重叠的角色组合。
- **对称/加权齐次对齐（`UPoseSearchInteractionAsset::CalculateWarpTransforms`）**：先按归一化平移权重计算多角色参考质心 $\mathbf{p}_{\text{ref}} = \sum_i \hat{w}_{t,i}\mathbf{p}_i$，执行最多 3 轮高度与倾斜调整（`WarpingBankingWeight`），再依据权重最重与最轻角色求解参考朝向（`FindReferenceOrientation`），输出各角色的 `FullAlignedActorRootBoneTransforms`。
- **UAF `InteractionAlign`**（`UAFPoseSearchInteractionAlignNode.cpp`, `AnimNextInteractionIslandDependency.cpp`）：
  - `FUAFPoseSearchInteractionAlignNode` 线程安全调用 `InteractionSubsystem->GetResult_AnyThread`，首帧依据 `TimeOffset = SpanEndTime - SelectedTime` 计算 `WarpStart = ContextTransform` 与 `WarpEnd = FullAlignedTransforms[RoleIndex]`，逐帧插值 `WarpCurrent.Blend(WarpStart, WarpEnd, EasedAlpha)`，并以 `WarpCurrent.GetRelativeTransform(ContextTransform)` 覆写根运动属性；
  - `FAnimNextInteractionIslandDependency` 自动在 `FPoseSearchInteractionIsland` 的 Tick 与每个参演角色 `UUAFComponent` 的 `FRigUnit_AnimNextPrePhysicsEvent` 之间建立前置/后继依赖，确保 `GetContextTransform` 绝对无竞态。

#### （d）与上下游模块的交互机制与跨线程/队列同步边界
- **上游轨迹与变量**：消费 `Mover` / `MoverAnimNext` 生成的组件空间过去+未来轨迹（`GetMotionMatchingTrajectory`）以及 `Chooser` 选出的候选 `UPoseSearchDatabase` 集合。
- **多线程岛协同与下游消费**：多角色 `FPoseSearchInteractionIsland` 先于所有参演角色的 `PrePhysics` UAF 模块运行，各角色随后在 Worker Thread 并发只读调用 `GetResult_AnyThread()`，将选定资产/时间戳送入 `BlendStack` / `Inertialization` / `DeadBlending`，并将对齐根运动送入 `UAFWarping` / `Mover`。

---

### 4.3 惯性化（Inertialization）与死混合（Dead Blending）完整三套数学推导

#### （a）模块作用与定位
在 Motion Matching 与频繁状态切换场景中，传统双姿态交叉淡入淡出需同时求值多棵子树导致算力呈指数膨胀。UE 5.10 提供**三套独立且源码核实的惯性过渡机制**——引擎五次多项式惯性化（`AnimNode_Inertialization`）、UAF ValueRuntime 三次 Hermite $\mathrm{SO}(3)$ 惯性化（`Inertialize.cpp`）与 UAF AnimGraph 死混合（`DeadBlending.cpp`），在仅求值单棵目标子树的前提下保证位置与速度 $C^1/C^2$ 连续。

#### （b）核心数据结构
- 传统 `FAnimNode_Inertialization` 维护 `Prev1` / `Prev2` 两帧全骨快照与逐骨 `FInertializationPoseDiff`（标量位移、方向/轴向量、速度、根空间模式 `Local`/`WorldSpace`/`WorldRotation`）。
- UAF ValueRuntime `Inertialize` 直接作用于 `FPoseValueBundle` 中的任意标量、向量与四元数属性；UAF AnimGraph `DeadBlending` 任务仅需在切换瞬间在 `FEvaluationVM` 上缓存 1 份源姿态与瞬时速度，无需长期维持双历史环。

#### （c）完整三套数学公式与原理解析

##### 1. 引擎五次多项式无过冲惯性化（`AnimNode_Inertialization.cpp:110-225, 780-1120`）
- **初始差值与有向速度投影（`InitFrom`, L881-950）**：
  - 平移：$\mathbf{T} = \mathbf{t}_{\text{prev1}} - \mathbf{t}_{\text{target}}$，标量初位移 $x_0 = \|\mathbf{T}\|$，方向 $\hat{\mathbf{d}} = \mathbf{T}/x_0$，前两帧沿该方向的投影 $x_{\text{prev}} = (\mathbf{t}_{\text{prev2}} - \mathbf{t}_{\text{target}})\cdot\hat{\mathbf{d}}$，初速度 $v_0 = (x_0 - x_{\text{prev}})/\Delta t_{\text{prev1}}$（缩放通道同理）。
  - 旋转：差值四元数 $Q = q_{\text{prev1}} q_{\text{target}}^{-1} \to (\hat{\mathbf{a}}, \theta_0)$（展平为 $\theta_0 \ge 0$），前帧 $Q_{\text{prev}} = q_{\text{prev2}} q_{\text{target}}^{-1}$ 沿同一轴提取扭转角 $\theta_{\text{prev}} = Q_{\text{prev}}.\text{GetTwistAngle}(\hat{\mathbf{a}})$，角初速度 $v_0 = \operatorname{UnwindRadians}(\theta_0 - \theta_{\text{prev}})/\Delta t_{\text{prev1}}$。
  - **根骨空间自动切换**：若发生附着父级变化自动切至 `WorldSpace`，若组件旋转跳变满足 $|q_{\Delta,\text{comp}}.w| < 0.999$（约 $> 5^\circ$ 突变）自动切至 `WorldRotation`。
- **五次多项式无过冲解析解（`CalcInertialFloat`, L110-225）**：构造 $x(t) = A t^5 + B t^4 + C t^3 + D t^2 + v_0 t + x_0$，满足边界条件 $x(0) = x_0 \ge 0$、$x'(0) = v_0 \le 0$（若 $x_0 < 0$ 先整体翻号；若 $v_0 > 0$ 即远离目标则截断为 $0$）及终点 $C^2$ 静止条件 $x(t_1) = x'(t_1) = x''(t_1) = 0$：
  1. **防过冲时长截断**（使 $x'(t)$ 在 $t_1$ 处最多存在四重根，确保单调不穿零）：

$$t_1 \leftarrow \min\!\left(t_1,\; -\frac{5 x_0}{v_0}\right) \qquad (\text{当 } v_0 < -\epsilon)$$

  2. **最小非负初加速度**（令终点三阶导 $x'''(t_1) = 0$ 消除终点急动度）：

$$a_0 = \max\!\left(0,\; \frac{-8 t_1 v_0 - 20 x_0}{t_1^2}\right)$$

  3. **五次多项式闭合系数**：

$$A = -\frac{a_0 t_1^2 + 6 t_1 v_0 + 12 x_0}{2 t_1^5}, \qquad B = \frac{3 a_0 t_1^2 + 16 t_1 v_0 + 30 x_0}{2 t_1^4}$$

$$C = -\frac{3 a_0 t_1^2 + 12 t_1 v_0 + 20 x_0}{2 t_1^3}, \qquad D = \frac{a_0}{2}$$

  4. 逐骨叠加：$\mathbf{t} \leftarrow \mathbf{t} + \hat{\mathbf{d}}_T x_T(t)$，$q \leftarrow \operatorname{Quat}(\hat{\mathbf{a}}_R, x_\theta(t)) \cdot q$。

##### 2. UAF ValueRuntime 三次 Hermite $\mathrm{SO}(3)$ 李代数惯性化（`Inertialize.cpp:116-199`）
令归一化时间 $u = \operatorname{clamp}(t / D, 0, 1)$，使用标准三次 Hermite 基函数（含持续时间缩放 $D$）：

$$W_0(u) = 2u^3 - 3u^2 + 1, \qquad W_1(u) = \left(u^3 - 2u^2 + u\right) D$$

- **标量/向量属性**：

$$\Delta(t) = W_0(u)\,(x_s - x_t) + W_1(u)\,(v_s - v_t)$$

- **$\mathrm{SO}(3)$ 旋转属性**（严格在切空间 $\mathfrak{so}(3)$ 线性组合后经指数映射返回李群）：

$$\Delta q(t) = \exp\!\left(W_0(u)\,\log(q_s q_t^{-1}) + W_1(u)\,(\boldsymbol{\omega}_s - \boldsymbol{\omega}_t)\right), \qquad \boldsymbol{\omega} = \frac{\log(q_{\text{curr}} q_{\text{prev}}^{-1})}{\Delta t}$$

##### 3. UAF AnimGraph Dead Blending 指数速度外推（`DeadBlending.cpp`）
Dead Blending 摆脱了传统惯性化要求同时保存源姿态历史或受目标突变拖累的弱点：在切换瞬间仅捕获源姿态与有限差分速度 $(\mathbf{v}_T, \boldsymbol{\omega}_R, \mathbf{v}_{\log S})$，按源/目标差值与源速度比值计算**自适应逐轴半衰期**与衰减率：

$$h = \operatorname{clamp}\!\left(h_0 \frac{\Delta_{\text{src}\to\text{dst}}}{\operatorname{clip}(v_{\text{src}}, \epsilon)},\; h_{\min},\; h_{\max}\right), \qquad c = \frac{\ln 2}{h}$$

在过渡期内对冻结的源姿态按指数衰减速度做**解析闭式外推**：

$$\mathbf{p}(t) = \mathbf{p}_0 + \frac{\mathbf{v}_0}{c}\left(1 - e^{-ct}\right), \qquad \mathbf{q}(t) = \exp\!\left(\frac{\boldsymbol{\omega}_0}{c}\left(1 - e^{-ct}\right)\right)\mathbf{q}_0, \qquad \mathbf{s}(t) = \exp\!\left(\frac{\mathbf{v}_{\log S}}{c}\left(1 - e^{-ct}\right)\right) \odot \mathbf{s}_0$$

最后通过 `EAlphaBlendOption` 曲线将外推源姿态与新目标姿态在 `BlendDuration` 内执行标准淡入淡出混合。

#### （d）与上下游模块的交互机制与跨线程/队列同步边界
当上游 `PoseSearch` / `StateTree` / `BlendStack` 发出过渡请求事件时，惯性化/Dead Blending 任务在 `FEvaluationVM` 的 Worker Thread 栈帧内原位修改 `KEYFRAME_STACK_NAME` 栈顶 `FLODPose`（或 `FPoseValueBundle`），全过程无堆分配、线程隔离，无缝衔接下游 `UAFControlRig` 与 `MLDeformer`。

---

### 4.4 Chooser：零堆分配条件筛选、环形距离与近选惩罚随机化

#### （a）模块作用与定位
`Chooser`（`Engine/Plugins/Chooser/Source/Chooser/{Public/Chooser.h, Private/{Chooser.cpp, FloatDistanceColumn.cpp, RandomizeColumn.cpp}}` + `UAFChooser`）是数据驱动资产选择器（用于根据状态/速度/角度/GameplayTag 动态选择 `UPoseSearchDatabase`、蒙太奇或行为资产），彻底取代臃肿的嵌套 Switch/Branch 蓝图。

#### （b）核心数据结构与零堆分配内存布局
- `UChooserTable::EvaluateChooser` 严禁在热路径执行 `FMemory::Malloc`：它在当前栈帧上通过 **`FMemory_Alloca`** 分配两块乒乓候选行索引数组（`Indices1`, `Indices2`）与一块 **16 字节对齐的逐列 Scratch 缓冲区**。
- `FRandomizationState::RecentlySelectedRows` 以定长环形缓冲区维护最近选中的行历史，支持跨帧防重复。

#### （c）具体算法、数学公式与原理解析
1. **串行过滤与按代价排序**：逐列调用 `Column.Filter(Context, *IndicesIn, *IndicesOut, ScratchArea)`，将存活行索引在 `Indices1`/`Indices2` 间乒乓倒换；若任意列产生代价（`HasCosts()`），对存活行执行 `Algo::Sort(*IndicesOut)` 升序排列。
2. **`FFloatDistanceColumn`（线性与环形包裹距离）**：对目标参考值 $r_i$ 与输入值 $x$，支持普通线性距离与周期环形距离（如 $[-180^\circ, 180^\circ]$ 角度）：

$$d_{\text{lin}} = |x - r_i|, \qquad d_{\text{wrap}} = \min\!\left(|x_{\text{wrap}} - r_i|,\; (\text{Max} - \text{Min}) - |x_{\text{wrap}} - r_i|\right)$$

当开启 `bFilterOverMaxDistance` 且 $d \ge D_{\max}$ 时直接剔除该行；否则累加归一化距离代价：

$$C_i \mathrel{+}= \text{CostMultiplier} \cdot \min\!\left(\frac{d}{D_{\max}},\; 1.0\right)$$

3. **`FRandomizeColumn`（等价阈值筛选与近选衰减权重）**：当存在列代价时，仅在满足 $C_i \le C_{\text{lowest}} + \text{EqualCostThreshold}$ 的近最优子集内抽样；每行抽样权重乘以环形历史中的近选惩罚因子 `RepeatProbabilityMultipliers[age]`（刚选过的行惩罚最大，随年龄恢复），并在 `SetOutputs` 阶段将胜出行压入 `RecentlySelectedRows`。
4. **输出写回与递归嵌套**：依次调用 `Column.SetOutputs`，执行 `SelectedResult->ChooseMulti`（原生支持递归 `FNestedChooser` / `FEvaluateChooser`）；若全行被滤空则返回 `FallbackResult`。

#### （d）交互机制与同步边界
在 UAF 中由 `UAFChooser` Trait 于 Worker Thread 栈帧内无锁执行，只读采样 RigVM 变量快照并输出资产引用，无 UObject 写副作用。

---

### 4.5 StateTree：层次任务调度、效用表达式与 UAF 零拷贝桥接

#### （a）模块作用与定位
`StateTree`（`Engine/Plugins/Runtime/StateTree/Source/StateTreeModule/{Public/StateTreeExecutionContext.h, Private/StateTreeExecutionContext.cpp}` + `UAFStateTree/Private/AnimStateTreeTrait.cpp`）结合了层次有限状态机（HFSM）的严谨转换与行为树/效用 AI 的多条件筛选能力，同时服务于 AI 决策与 UAF 动画状态机。

#### （b）核心数据结构与零拷贝绑定
- `FStateTreeExecutionContext` 封装实例存储与外部数据视图。
- **UAF 零拷贝桥接（`FStateTreeTrait::OnBecomeRelevant`）**：直接将 `EStateTreeDataSourceType::ExternalGlobalParameterData` 的基址指向：

$$\text{BasePtr} = \text{FUAFRigVMComponent::GetExtendedExecuteContext().ExternalVariableRuntimeData}[\text{Index}].\text{Memory} - \text{StartPropertyOffsets}[\text{Index}]$$

实现 StateTree 属性绑定与 RigVM 外部变量的**零拷贝内存共享**，完全省去每帧变量来回搬运。

#### （c）具体算法、数学公式与原理解析
1. **4 阶段 Tick 与 6 级层次执行顺序（`FStateTreeExecutionContext::Tick(DeltaTime)`）**：
   - `TickPrelude`：收集外部数据视图，切入 `TickStateTree` 相位。
   - `TickUpdateTasksInternal`（默认 `TickGlobalNodesFollowingTreeHierarchy = true`）：按严格 6 级自顶向下顺序更新——① 根 Evaluators → ② 根 Global Tasks → ③ 活跃 State Tasks → ④ Linked-Asset Evaluators → ⑤ Linked-Asset Global Tasks → ⑥ Linked-Asset State Tasks。
   - `TickTriggerTransitionsInternal`：按序评估 `OnStateCompleted` / `OnEvent` / `OnTick` / `OnDelegate` 转换及延迟触发计时器。
   - `TickPostlude`：处理延迟停止请求。
2. **栈式效用表达式求值（`EvaluateUtilityWithValidation`, L5732）**：在无堆分配栈上解析 `FStateTreeConsiderationBase::GetNormalizedScore` 组成的带括号布尔/代数表达式树：

$$\operatorname{And}(a, b) = \min(a, b), \qquad \operatorname{Or}(a, b) = \max(a, b), \qquad \operatorname{Multiply}(a, b) = a \cdot b$$

3. **5 种选子策略**：`TrySelectChildrenInOrder`、`TrySelectChildrenAtRandom`、`TrySelectChildrenWithHighestUtility`、`TrySelectChildrenAtRandomWeightedByUtility`、`TryFollowTransitions`（均原生穿透 Linked States / Linked Assets）。

#### （d）交互机制与同步边界
`FStateTreeTrait` 在 UAF 的 `IUpdate::PreUpdate` 阶段于 Worker Thread 执行，直接读写 RigVM 外部变量内存区，将选中的状态驱动下游 Chooser / PoseSearch / BlendStack。

---

### 4.6 MotionWarping 与 UAFWarping（SkewWarp / AdjustmentBlendWarp / AlignWarp / PlannedAlignmentWarp）

#### （a）模块作用与定位
`MotionWarping`（`Engine/Plugins/Animation/MotionWarping/`）与 `UAFWarping`（`Engine/Plugins/Experimental/UAF/UAFWarping/`）在保留原动作自然发力节奏与脚步曲线的前提下，通过几何切变、按份额误差分配或双锚点未来轨迹重规划，将角色根运动或指定对齐骨骼（如手掌抓边缘、脚落点）精确贴合动态世界目标。

#### （b）核心数据结构
- 传统 `URootMotionModifier_SkewWarp` / `URootMotionModifier_AdjustmentBlendWarp` 消费 `UMotionWarpingComponent` 维护的 `FMotionWarpingTarget` 列表。
- UAF 侧 `FUAFAlignWarpAnimNode` 与 `FUAFPlannedAlignmentWarpAnimNode`（`FUAFPlannedAlignmentWarpPostAnimOp`）依托 `FUAFPoseAttributeRequestComponent` 向源动画请求未来窗口末端的对齐骨骼位姿 $B_{\text{end}}$ 及 30 Hz 未来根轨迹 `AnimTrajectory[0..N-1]`，通过 `FPoseValueBundle` 异步回填并生成修改后的根运动属性。

#### （c）具体算法、数学公式与原理解析

##### 1. `SkewWarp` 精确切变仿射矩阵（`RootMotionModifier_SkewWarp.cpp:33-255`）
1. **构造正交同步空间基 $\mathbf{M}_{\text{sync}}$**：以剩余动画总位移方向为 $+X = \hat{\mathbf{r}} = \operatorname{normalize}(\Delta\mathbf{p}_{\text{total}})$（上轴从 Actor $Z$ 或 $X$ 中择一以避免共线），将单帧根位移 $\Delta\mathbf{p}$、期望世界总位移 $\Delta\mathbf{p}_{\text{world}}$ 与动画总位移 $\Delta\mathbf{p}_{\text{total}}$ 全部变换至同步空间。
2. **求解切变偏航角、俯仰角与主轴缩放**：

$$\theta_Z = \pm\arccos\!\left(\hat{\mathbf{u}}_{XY}\cdot\hat{\mathbf{r}}_{XY}\right), \qquad \theta_Y = \pm\arccos\!\left(\hat{\mathbf{u}}_{XZ}\cdot\hat{\mathbf{r}}_{XZ}\right), \qquad s_X = \frac{\Delta\mathbf{p}_{\text{world,sync}}\cdot\hat{\mathbf{r}}_{\text{sync}}}{\left\|\Delta\mathbf{p}_{\text{total,sync}}\right\|}$$

3. **行向量仿射切变矩阵（$\mathbf{v}' = \mathbf{v}\,\mathbf{M}_{\text{skew}}$）**：先沿主运动轴缩放 $s_X$，再依次施加 $XY$ 平面与 $XZ$ 平面剪切，最后变换回世界/网格空间：

$$\mathbf{M}_{\text{skew}} = \begin{pmatrix} s_X & 0 & 0 \\ 0 & 1 & 0 \\ 0 & 0 & 1 \end{pmatrix}\begin{pmatrix} 1 & \tan\theta_Z & 0 \\ 0 & 1 & 0 \\ 0 & 0 & 1 \end{pmatrix}\begin{pmatrix} 1 & 0 & \tan\theta_Y \\ 0 & 1 & 0 \\ 0 & 0 & 1 \end{pmatrix}$$

   *(边界回退：当 $s_X = 0$ 时将缩放后模长直接投影至目标方向 $\hat{\mathbf{u}}_{\text{sync}}$；可选 `MaxSpeedClampRatio` 限速；零平移动画则直接注入 $\operatorname{Lerp}(\mathbf{p}_{\text{start}}, \mathbf{p}_{\text{target}}, \alpha_{\text{eased}})$。)*
4. **旋转扭曲（`RootMotionModifier.cpp:638-774`）**：组合 $\Delta q_{\text{out}} = (q_{\text{frame\_target}} q_{\text{total}}^{-1}) q_{\text{delta}}$，支持 `Scale`（展开 Yaw/Pitch 比例并受 `WarpMaxRotationRate * Dt` 钳制）、`Slerp`、`SlerpWithClampedRate`（Z 轴回退限速）与 `ConstantRate`。带缓动曲线注入旋转时，单帧增量球面插值系数采用条件概率形式：

$$\alpha_{\text{step}} = \frac{e_1 - e_0}{1 - e_0}$$

##### 2. `AdjustmentBlendWarp`（`RootMotionModifier_AdjustmentBlendWarp.cpp:107-350`）
以 60 Hz 预计算根骨骼与 `IKBones` 的逐帧增量轨迹，将总平移/欧拉角误差按每帧在各轴上的原始运动占比进行加权分配：

$$\Delta \mathbf{e}_{k,\text{axis}} = \mathbf{e}_{\text{total,axis}} \cdot \frac{\Delta_{k,\text{axis}}}{\sum_m \Delta_{m,\text{axis}}}$$

（在无位移的静止轴上自动退化为线性进度 $\alpha$ 分配），从而避免角色在原地蓄力帧出现诡异滑步。

##### 3. UAF `AlignWarp` 与 30 Hz 双锚点 `PlannedAlignmentWarp`（AnchorWarp）
- **`FUAFAlignWarpAnimNode`**：请求窗口末尾对齐骨位姿 $B_{\text{end}}$，计算期望根终点 $T_{\text{wanted}} = B_{\text{end}}^{-1} T_{\text{align}}$；激活首帧捕获初误差 $E_0 = T_{\text{root}} T_{\text{wanted}}^{-1}$，随缓动进度衰减 $E(\alpha) = \operatorname{Blend}(E_0, I, \alpha)$，输出单帧根运动 $(E(\alpha) T_{\text{wanted}}) T_{\text{root}}^{-1}$。
- **`FUAFPlannedAlignmentWarpAnimNode`**（`UAFPlannedAlignmentWarpAnimNode.cpp:24-300`）：以固定 `FrameTime = 1/30 s` 采样未来整段动画根轨迹 $A[0..N-1]$，计算目标终点 $T_{\text{planned\_target}} = B_{\text{end}}^{-1}(T_{\text{offset}} T_{\text{target}})$（开启 `bForceTargetTransformUpright` 时剥离 Roll/Pitch），同时构建**起点前向锚定轨迹**与**终点后向锚定轨迹**：

$$T_{\text{from\_root}}[i] = A[i]\,T_{\text{start}}, \qquad T_{\text{from\_target}}[i] = A[i]\,A[N - 1]^{-1}\,T_{\text{planned\_target}}$$

随后根据累计根平移弧长归一化曲线、累计根转角归一化曲线或三次缓动曲线求取权重 $w(t)$（可选拆分为沿运动方向 $w_{\parallel}$ 与垂直运动方向 $w_{\perp}$ 两条独立曲线），混合生成整段新轨迹：

$$\mathbf{p}_{\text{new}}[i] = \operatorname{Lerp}\!\left(\mathbf{p}_{\text{from\_root}}[i],\; \mathbf{p}_{\text{from\_target}}[i],\; w(t_i)\right)$$

并配合四元数弹簧滤波器（`UKismetMathLibrary::QuaternionSpringInterp`）对转向偏角做平滑修正，使大角度起跳/翻越路径保持 $C^1$ 连续且严格命中落点。

#### （d）交互机制与同步边界
GT 更新世界目标 `FMotionWarpingTarget` 并通过 `ExecuteBindings_GT` 同步进 UAF 外部变量；扭曲求值全程在 Worker Thread（或 MoverAnimNext 步进内）修改根运动属性，最终由 Mover / ChaosMover 消费驱动角色位移。

---

### 4.7 ControlRig、RigVM 与 UAFControlRig

#### （a）模块作用与定位
`RigVM`（`Engine/Plugins/Runtime/RigVM/`）是 UE 5.10 统一支撑 ControlRig、UAF 模块图与 Dataflow 的通用字节码虚拟机；`ControlRig`（`Engine/Plugins/Animation/ControlRig/`）与 `UAFControlRig`（`ControlRigTask.cpp`）提供程序化骨骼 IK/FK 绑定、反向求解与模块化组合能力。

#### （b）核心数据结构与三区内存分离
- **`FRigVMByteCode`**：扁平字节码指令数组（`Execute`, `InvokeCallable`, `Copy`, `Jump*`, `BeginBlock`, `JumpToBranch`, `SetupTraits`），支持基于 `CanonicalVMHash` 匹配的 **C++ 原生化（Nativization）** 以跳过解释器分发开销。
- **三区分离内存模型**：
  1. `LiteralMemoryStorage`：全局只读常量池，所有实例共享；
  2. `DefaultWorkMemoryStorage`：CDO 模板默认内存镜像；
  3. `FRigVMExtendedExecuteContext::WorkMemoryStorage`：每实例独立的扁平连续寄存器切片，运行时零堆分配。
- **`UControlRig : URigVMHost`**：持有动态骨架层级 `URigHierarchy* DynamicHierarchy`（统一管理 Bones、Controls、Nulls、Curves、Connectors），并支持 `UModularRig` 层次化模块拼装。

#### （c）执行流程与 UAF 集成原理
`UControlRig` 支持四类图执行模式：`PrepareForExecution`（Construction 构造骨架）、`ForwardsSolve`（`FRigUnit_BeginExecution` 前向 IK/约束求解）、`BackwardsSolve`（从骨骼姿态反推控制器）以及 `InvertInputPose`（叠加控制器反演）。

在 UAF 中，`FAnimNextControlRigTask` 作为 `FEvaluationVM` 任务运行：
1. 加锁 `ControlRig->GetEvaluateMutex()`；
2. 将栈顶 `FLODPose` 的属性映射至 `FMeshAttributeContainer`，若 LOD 变更则重建 Construction/Hierarchy 映射表（`FAnimNextControlRigHierarchyMappings`）；
3. 传入姿态并调用线程安全的 `ControlRig->Evaluate_AnyThread()`；
4. 将求解后的骨骼姿态与属性写回 `FEvaluationVM` 的 `KEYFRAME_STACK_NAME` 栈顶。

#### （d）同步边界
`WorkMemoryStorage` 严格实例私有；`ControlRig->Evaluate_AnyThread()` 在 Worker Thread 并发运行，仅通过实例级 `EvaluateMutex` 防止同一实例跨事件重入。

---

### 4.8 MLDeformer（`NeuralMorphModel` / `NearestNeighborModel` / `VertexDeltaModel`）与 NNE

#### （a）模块作用与定位
`MLDeformer`（`Engine/Plugins/Animation/MLDeformer/`）结合轻量级 CPU 神经网络运行时 `NNERuntimeBasicCpu`（`Engine/Plugins/Experimental/NNERuntimeBasicCpu/`），将离线高精有限元（如 ChaosFlesh / Houdini 肌肉与布料解算）蒸馏为实时低延迟神经变形权重，在 GPU 蒙皮阶段以极低开销还原次级皮肤滑动与褶皱。

#### （b）核心数据结构与 `.ubnne` 二进制布局
- **`NNERuntimeBasicCpu`** 加载 `.ubnne` 紧凑二进制权重文件，所有浮点与量化权重张量严格按 **64 字节（Cache Line / AVX-512）对齐**（`NNERuntimeBasicCpuModel.cpp:88-143`），支持全套 ISPC SIMD 算子内核（`NNE_RUNTIME_BASIC_ENABLE_ISPC`）。
- **`FExternalMorphSet` / `FMorphTargetVertexInfoBuffers`**：GPU 端压缩增量变形目标缓冲区。

#### （c）具体算法、数学公式与原理解析

##### 1. 6D 连续旋转编码与输入标准化
传统欧拉角存在万向锁、四元数存在 $q \equiv -q$ 双倍覆盖跳变。`UMLDeformerInputInfo::RotationToTwoVectorsAsSixFloats` 将每个父相对骨骼旋转四元数 $q = (x, y, z, w)$ 编码为对应 $3\times 3$ 旋转矩阵的 **X 列与 Y 列共 6 个浮点数**（连续且无双覆盖歧义）：

$$\mathbf{r}_X = \left(1 - 2(y^2 + z^2),\; 2(xy - wz),\; 2(xz + wy)\right)$$

$$\mathbf{r}_Y = \left(2(xy + wz),\; 1 - 2(x^2 + z^2),\; 2(yz - wx)\right)$$

曲线输入在 `Global` 模式下每条占 1 个 float，在 `Local` 模式下零填充为 6 个 float 对齐骨骼通道。随后在 `UNeuralMorphModelInstance::FillNetworkInputs` 中逐维标准化：

$$\hat{x}_i = \frac{x_i - \mu_i}{\sigma_i}$$

##### 2. `NNERuntimeBasicCpu` 四大 ISPC 向量化层公式（`NNERuntimeBasicCpuModel.cpp:611-834`）
- **`Linear`**：$y_j = b_j + \sum_i x_i W_{ij}$
- **`CompressedLinear`（`uint16` 逐输入行仿射量化）**：每输入通道存储 `WeightScales` $s_i$ 与 `WeightOffsets` $o_i$，推理时先融合标量乘子 $x_i s_i$ 与 $x_i o_i$ 再做内积，大幅减半显存/L2 带宽：

$$y_j = b_j + \sum_i x_i \left(s_i W_{ij}^{(\text{u16})} + o_i\right)$$

- **`MultiLinear`（Local 模式块对角 MLP）**：为 $B$ 个独立骨骼/曲线分组并行运行互不干扰的小型 MLP：

$$y_{b,j} = b_{b,j} + \sum_i x_{b,i} W_{b,i,j}$$

- **`ELU` 激活函数**（使用快速倒数指数近似 `FMath::InvExpApprox`）：

$$\sigma(z) = \begin{cases} z, & z > 0 \\ \operatorname{InvExpApprox}(-z) - 1, & z \le 0 \end{cases}$$

##### 3. 三类变形模型输出与顶点还原
- **`NeuralMorphModel`**：网络输出 $M$ 个变形权重，第 0 号固定为均值变形目标权重 $w_0 = \text{ModelWeight}$，其余 $w_{k+1} = \text{NetworkOutputs}[k] \cdot \text{ModelWeight}$（可选钳制在训练集 `[Min, Max]`）。GPU 蒙皮/DeformerGraph 执行线性基叠加：

$$\Delta\mathbf{v}_i = w_0 \bar{\boldsymbol{\delta}}_i + \sum_{k=1}^M w_k \boldsymbol{\delta}_{k,i}$$

- **`VertexDeltaModel`**（`VertexDeltaModel.ush`）：在 GPU DeformerGraph 直接按顶点映射表索引计算 `PositionDeltaBuffer[VertexMap[v] * 3] * Weight`。
- **`NearestNeighborModel`**（`NearestNeighborModelInstance.cpp`）：NNE 先预测低维 PCA 系数 $\mathbf{c}$，再按分段计算与离线邻居库 $\mathbf{c}_n$ 的平方 L2 距离 $\|\mathbf{c} - \mathbf{c}_n\|_2^2$ 检索最近邻细节修正，并以帧率无关指数平滑抑制邻居切换抖动：

$$w_t = (1 - \alpha_{\text{decay}})\,w_{\text{new}} + \alpha_{\text{decay}}\,w_{t-1}, \qquad \alpha_{\text{decay}} = \frac{\operatorname{FastExpM1}\!\left(\max\!\left((f_{\text{decay}} - 1)\Delta t + \Delta_0,\; 0\right)\right)}{\operatorname{FastExpM1}(\Delta_0)}$$

其中基准帧间隔 $\Delta_0 = 1/30$，`FastExpM1` 为三次泰勒展开近似 `FastExpMinusOne`。

#### （d）交互机制与同步边界
在骨骼动画（UAF / AnimGraph）产出最终局部旋转后，`UMLDeformerComponent` 于 Worker Thread / Post-Anim 阶段运行纯 CPU ISPC 推理，将标量权重数组 `FExternalMorphSetWeights` 推至 Render Thread，由 DeformerGraph 在 GPU 蒙皮 Compute Shader 中与 ChaosCloth/ChaosFlesh 顶点缓冲协同叠加。

---

### 4.9 PhysicsControl：基于固有频率与阻尼比的主动布娃娃 PD 控制

#### （a）模块作用与定位
`PhysicsControl`（`Engine/Plugins/Animation/PhysicsControl/Source/PhysicsControl/{Public/{PhysicsControlData.h, PhysicsControlHelpers.h}, Private/PhysicsControlComponentImpl.cpp}`）提供物理驱动动画（Active Ragdoll / 物理受击反馈）的统一控制层，同时支撑世界物理组件 `UPhysicsControlComponent` 与动画蓝图即时模式节点 `AnimNode_RigidBodyWithControl`（RBWC / RBAN）。

#### （b）核心数据结构与稀疏掩码位布局
- `EPhysicsMovementType`（`Static`, `Kinematic`, `Simulated`, `Default`）、`EPhysicsControlType`（`WorldSpace` 独立世界跟踪 vs `ParentSpace` 相对父骨跟踪）、`EPhysicsControlKinematicTargetSpace`（6 种空间：`World`, `Component`, `OffsetInBoneSpace`, `OffsetInWorldSpace`, `OffsetInComponentSpace`, `IgnoreTarget`）。
- **`FPhysicsControlSparseData` / `FPhysicsControlModifierSparseData`**（`PhysicsControlData.h:137-520`）：每个物理参数均配有一个 **1-bit `bEnable*` 稀疏覆写标志位**（如 `bUseAccelerationDriveMode : 1` + `bEnablebUseAccelerationDriveMode : 1`），允许运行时局部覆盖单个刚体或肢体集合的刚度/阻尼而不破坏其余配置。

#### （c）频率-阻尼比转弹簧参数公式（`PhysicsControlHelpers.h:59-69`）
为让动画师摆脱对质量与惯量敏感的原始弹簧劲度调参，`UE::PhysicsControl::ConvertStrengthToSpringParams` 以**固有频率 `Strength` $S \ge 0$（Hz）**、**无量纲阻尼比 `DampingRatio` $\zeta$**（$\zeta = 1$ 为临界阻尼无过冲，$\zeta < 1$ 欠阻尼弹跳，$\zeta > 1$ 过阻尼）与附加阻尼 $c_{\text{extra}}$ 参数化二阶阻尼谐振子：

$$\omega = 2\pi S, \qquad k_{\text{spring}} = \omega^2, \qquad c_{\text{damping}} = c_{\text{extra}} + 2\zeta\omega$$

随后通过 `SetDriveParams` 写入 Chaos 6-DOF `FConstraintInstance` 驱动（旋转采用 `EAngularDriveMode::SLERP`，默认 **`bUseAccelerationDriveMode = true`**，使 $k_{\text{spring}}, c_{\text{damping}}$ 自动按刚体质量/惯量缩放，等效于第 1.2 节关节 XPBD 中的 $m_{\text{scale}} = 1/w$ 质量无关加速度驱动），并叠加骨骼动画目标线/角速度前馈（`CalculateLinearVelocity` / `CalculateAngularVelocity` $\times$ `TargetVelocityMultiplier`）以消除高速挥臂时的相位滞后。

#### （d）交互机制与同步边界
- **世界模式（`UPhysicsControlComponent`）**：GT/动画后更新 `FConstraintInstance` 目标位姿与速度前馈，通过 Chaos 代理推送至 PT 与世界刚体耦合；
- **即时模式（`AnimNode_RigidBodyWithControl`）**：直接在动画求值 Worker Thread 内部运行隔离的轻量 `FImmediatePhysicsSimulation`，零主物理世界锁竞争。

---

## 5. GT ↔ Worker Threads ↔ Async Physics Thread 全链路跨线程同步交互架构

UE 5.10 将物理、移动与动画三大子系统深度解耦至 **Game Thread（GT）**、**Async Physics Thread（PT，`CPrio_FPhysicsTickTask`）**、**Worker Threads（WT，`TaskSyncManager` / `LowLevelTasks`）** 以及 **Render Thread（RT）** 四条并发流水线，仅在严格受控的快照/队列边界处同步。

### 5.1 端到端跨线程时序图（单渲染帧周期）

```mermaid
sequenceDiagram
  autonumber
  participant GT as Game Thread (GT)
  participant PT as Async Physics Thread (PT)
  participant WT as Worker Threads (WT)
  participant RT as Render Thread (RT)

  Note over GT: 1. 输入收集与前物理绑定
  GT->>GT: 采集玩家输入 -> FMoverInputCmdContext / FAsyncPhysicsInput (冗余 4)
  GT->>GT: 更新 FMotionWarpingTarget & UPhysicsControlComponent 稀疏参数
  GT->>GT: UUAFComponent 运行 ExecuteBindings_GT (PreExecute, SortOrder=0)
  GT->>PT: FPhysicsSolverBase::AdvanceAndDispatch_External -> PushPhysicsState (N 个 AsyncDt)

  par 异步物理线程固定步长演化 (PT)
    PT->>PT: FPhysicsSolverRewindTask (按需网络回滚 + Blackboard RestoreState)
    PT->>PT: FPhysicsSolverProcessPushDataTask (消费 GT 脏代理队列)
    loop 每个固定步 AsyncDt
      PT->>PT: UChaosMoverSubsystem PreStep -> UChaosMoverSimulation::OnSimulationTick
      PT->>PT: UAFMoverChaosHost::RunGraphStepOnce (恢复快照 -> PT 内联 UAF -> 根运动回馈 -> 快照写回 FMoverSyncState)
      PT->>PT: 写入 Chaos::FCharacterGroundConstraint 与驱动关节目标
      PT->>PT: FPBDRigidsEvolutionGBF (9 阶段演化 + GJK/EPA + Fused-Wave XPBD + Sleep/Rewind)
    end
    PT-->>GT: 发布 PT 输出快照至 FChaosResultsManager
  and Worker 线程并行动画与形变求值 (WT)
    WT->>WT: FAnimNextInteractionIslandDependency 保证 InteractionIsland 先于角色 PrePhysics
    WT->>WT: FModuleEventTickFunction (TaskSyncManager) 内联 ExecuteBindings_WT
    WT->>WT: StateTree (零拷贝 RigVM) -> Chooser (零堆分配) -> PoseSearch (KD/VP-Tree + InteractionAlign)
    WT->>WT: UAFMoverInterpolatedPoseNode (插值 PT 缓存姿态) -> UAFWarping -> DeadBlending/Inertialize
    WT->>WT: FAnimNextControlRigTask (Evaluate_AnyThread) -> FEvaluationVM 输出 FLODPose / FPoseValueBundle
    WT->>WT: ChaosCloth / ChaosFlesh (ISPC XPBD) & UMLDeformerComponent (NNE ISPC 6D -> MorphWeights)
  end

  Note over GT,RT: 3. GT 双步插值与渲染提交
  GT->>GT: FChaosResultsManager 拉取 2-step 滞后快照 -> Lerp/Slerp + InterpData 回滚误差衰减
  GT->>RT: 提交骨骼矩阵、FExternalMorphSetWeights、布料/软体顶点缓冲与 StateStream
  RT->>RT: GPU 蒙皮 / DeformerGraph 叠加神经与软体形变 -> RDG 渲染管线
```

### 5.2 模块间数据流与队列边界架构图

```mermaid
flowchart LR
  subgraph GT_ZONE["Game Thread (仅此线程可读写 UObject / Actor)"]
    INP["UAsyncPhysicsInputComponent (Redundancy=4)"]
    BIND_GT["ExecuteBindings_GT (UObject 属性快照)"]
    RES_PULL["FChaosResultsManager 拉取 (2-step Lookbehind + ErrorDecay)"]
  end

  subgraph PT_ZONE["Async Physics Thread (固定 AsyncDt / 可确定性回滚)"]
    NP["UNetworkPhysicsComponent (历史环形缓冲 + Rewind)"]
    CM["UChaosMoverSimulation (残余子步状态机 + MovementMixer)"]
    UAF_PT["UAFMoverChaosHost (PT 内联 UAF + SnapshotInSyncState)"]
    CGC["Chaos::FCharacterGroundConstraint (4 耦合子约束)"]
    EVOL["FPBDRigidsEvolutionGBF (GJK/EPA + TAABBTree + Fused-Wave)"]
  end

  subgraph WT_ZONE["Worker Threads (LowLevelTasks / TaskSyncManager)"]
    ISLAND["FPoseSearchInteractionIsland (多角色协同求解)"]
    UAF_WT["UAF EvaluationVM (StateTree / Chooser / PoseSearch / Warping / DeadBlending / ControlRig)"]
    DEFORM["ChaosCloth / ChaosFlesh (ISPC) + MLDeformer NNE BasicCpu (ISPC)"]
  end

  subgraph RT_ZONE["Render Thread / GPU"]
    GPU["GPU Skinning + DeformerGraph (FExternalMorphSet + 软体顶点缓冲)"]
  end

  INP -- "PushPhysicsState 单向队列" --> NP
  NP --> CM
  CM <--> UAF_PT
  UAF_PT -- "根运动 -> FUAFMoverMixer / 步姿态 -> OutputCache" --> CM
  CM --> CGC
  CGC --> EVOL
  EVOL -- "PT 不可变快照队列" --> RES_PULL
  BIND_GT -- "RigVM ExternalVariable 内存" --> UAF_WT
  UAF_PT -- "FUAFMoverOutputCacheComponent" --> UAF_WT
  ISLAND -- "FAnimNextInteractionIslandDependency" --> UAF_WT
  UAF_WT -- "FLODPose / 6D 旋转" --> DEFORM
  RES_PULL --> GPU
  UAF_WT --> GPU
  DEFORM --> GPU
```

### 5.3 线程所有权、队列与同步原语约束表

| 同步边界 | 上游生产者 | 下游消费者 | 数据载体与同步原语 | 工程铁律 / 竞态防护 |
| :--- | :--- | :--- | :--- | :--- |
| **GT → PT（物理状态与输入）** | GT (`PhysScene` / `UAsyncPhysicsInputComponent`) | PT (`FPhysicsSolverProcessPushDataTask`) | `FPushPhysicsData` 脏队列、`UAsyncPhysicsData`（RPC 冗余 4） | GT 只写 External Proxy；PT 通过 `TGraphTask` 链消费，绝不触碰 UObject |
| **PT 内部（Mover ↔ UAF ↔ Chaos）** | `UChaosMoverSimulation` / `UAFMoverChaosHost` | `FPBDRigidsEvolutionGBF` / `FCharacterGroundConstraint` | 同线程回调（`UChaosMoverSubsystem`）、`FUAFMoverSnapshotSyncExtension` 内嵌于 `FMoverSyncState` | 全程同频无锁；网络回滚时随 `FMoverSyncState` + Blackboard 原子回溯 |
| **PT → GT（位姿与回滚平滑）** | PT (`FPhysicsSolverAdvanceTask`) | GT (`FChaosResultsManager` / `SingleParticlePhysicsProxy`) | 双端时间戳快照通道、`EAsyncBlockMode`、`AsyncInterpolationMultiplier = 2` | 滞后 2 个固定步做 `Lerp/Slerp` + `InterpData->GetErrorX/R` 吸收回滚跳变 |
| **GT → WT（UAF 属性抓取）** | GT (`FRigUnit_AnimNextExecuteBindings_GT`) | WT (`FRigUnit_AnimNextExecuteBindings_WT` & `Execute`) | `FRigVMExtendedExecuteContext::ExternalVariableRuntimeData`、`FModuleEventTickFunction` 前置依赖 | 所有 UObject 读取严格收敛在 `SortOrder=0` 的 GT 任务，WT 阶段零 UObject 指针解引用 |
| **WT 内部（多角色与 Mover 排序）** | `UPoseSearchInteractionSubsystem` / `UMoverComponent` | 各角色 `UUAFComponent` (`PrePhysics`/`PostPhysics`) | `FAnimNextInteractionIslandDependency`、`FRigVMTrait_ModuleEventDependency_MoverComponentTickFunctions`、`TaskSyncManager` | 显式 Tick Prerequisite 图保证岛求解完毕后各角色再并发读 `GetResult_AnyThread` |
| **WT 内部（求解器并发隔离）** | `FPBDConstraintGroupSolver` / `ControlRigTask` / `NNE` | 多核工作线程 | Fused-Wave 原子计数器（`FusedClaimed`/`FusedDone`/`FusedWaveIndex`）、`FGraphColoring`、实例级 `ControlRig->GetEvaluateMutex()` | 刚体按岛隔离、布料按图着色无锁 SIMD、ControlRig 按实例互斥、Chooser 全栈零堆分配 |
| **WT/GT → RT（形变与蒙皮提交）** | `UAF` / `MLDeformer` / `ChaosCloth` / `ChaosFlesh` | Render Thread / DeformerGraph | `FLODPose` 转换骨骼矩阵、`FExternalMorphSetWeights`、双缓冲软体顶点数据 | Render Thread 仅消费不可变帧快照，零回读 GT/WT |
