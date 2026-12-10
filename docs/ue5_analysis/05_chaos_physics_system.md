# 05. Unreal Engine 5.7+ Chaos 物理系统源码深度剖析与 `new_rust_engine` 对比

> 返回总索引：[UE5 五大子系统源码分析总览](../ue5_source_analysis.md)

---

## 1. Unreal Engine 5.7+（`ue5-main`）Chaos 物理系统源码架构

Chaos（`Engine/Source/Runtime/Experimental/Chaos/`）是一套从零为多核并发、LWC 大世界双精度、低开销破碎/布料耦合以及确定性网络回滚而设计的 **SoA + PBD/XPBD** 物理引擎。

### 1.1 分桶 SoA 粒子存储与无锁跨线程同步（Marshalling）

- **9 类分桶 SoA（`FPBDRigidsSOAs`）**（`Public/Chaos/PBDRigidsSOAs.h`、`GeometryParticles.h`、`RigidParticles.h`、`PBDRigidParticles.h`）：
  - 基于 `TArrayCollection` 将物理线程（PT）粒子划分为 9 个独立类型化 SoA 容器（Static / StaticDisabled / Kinematic / KinematicDisabled / Dynamic / DynamicKinematic / DynamicDisabled / Clustered / GeometryCollection），核心位置 `MX`/`MP` 采用 `FReal`（LWC `double`），预测旋转/预速度 `MQ`/`MPreV`/`MPreW` 紧凑使用单精度，并将宽相热标志打包进 `FRigidParticleCoreData`。
  - 通过 `O(1)` Swap-Remove `TParticleMapArray` 暴露零拷贝视图（`ActiveParticlesView`、`DirtyParticlesView`、`ResimActiveParticlesMapArray` 等），由无锁分页 `FParticleUniqueIndicesMultithreaded` 分配全局 ID，非虚句柄 `TParticleHandleBase` 跨越 Swap-Remove 保持稳定。
- **增量无锁 Push/Pull 与时间戳防覆盖**（`ChaosMarshallingManager.h`、`SingleParticlePhysicsProxy.h`、`ChaosResultsManager.h`）：
  - **GT → PT**：`FDirtySet` 按代理类型分桶仅收集脏代理，在 `PushPhysicsState` 中并行序列化进池化的 `FPushPhysicsData`（`TSpscQueue PushDataPool`）。`FSingleParticleProxyTimestamp` 记录每属性写时间戳，防止在途的旧 PT 结果覆盖 GT 新发出的瞬移/设速指令。
  - **PT → GT**：`BufferPhysicsResults` 并行仅打包 `DirtyParticlesView`（活跃 + 刚休眠 + 移动运动学体）至 `FPullPhysicsData` 经 `TPhysicsSpscQueue` 送回 GT；`FChaosResultsManager` 支持同步与双延迟通道异步插值（`Prev/Next/Alpha` + 回滚后指数平滑误差修正）。

### 1.2 `FPBDRigidsEvolutionGBF` 完整步进管线与三缓冲 SIMD 加速结构

```mermaid
flowchart TB
    S1["1. Integrate(Dt) + ApplyKinematicTargets\n(并行批积分 / 陀螺力矩 / 速度与 MACD 包围盒膨胀)"] --> S2["2. ComputeIntermediateSpatialAcceleration\n(4-Wide Double SIMD TAABBTree + 分片异步重建)"]
    S2 --> S3["3. BroadPhase -> MidPhaseModifier -> NarrowPhase\n(持久 FParticlePairMidPhase + SIMD GJK / 向量化 EPA / SAT)"]
    S3 --> S4["4. UpdateInertiaConditioning + Swept CCD\n(惯性张量调理 + 扫掠连续碰撞)"]
    S4 --> S5["5. FPBDIslandManager 构建约束图与岛\n(BFS 层级计算 + 确定性排序 + 跳过已同步 Resim 岛)"]
    S5 --> S6["6. FPBDIslandGroupManager 并行求解\n(8 位置 / 2 速度 / 1 投影 + 岛内着色/空间分区 + FusedWaves)"]
    S6 --> S7["7. 休眠(含局部岛休眠) + FRigidClustering 破碎 + CaptureRewindData + 提交 P,Q->X,R"]

    S2 -.->|"TSpscQueue ExternalStructuresQueue\n(三缓冲无锁移交 + PendingSpatialOperations 叠加)"| GT_SQ["GT / SceneQuery 线程\n零阻塞实时 Raycast / Sweep"]
```

- **三缓冲异步 `TAABBTree`（`AABBTree.h`、`PBDRigidsEvolution.h/.cpp`、`SpatialAccelerationCollection.h`）**：
  - 按静态/动态/仅查询 4 桶组织，叶子重叠与射线求交采用 **`VectorRegister4Double` 4-Wide 双精度 SIMD**；支持动态树增量更新与 2D 脏元素空间哈希网格。
  - 通过 `InternalAcceleration`、`AsyncInternalAcceleration`、`AsyncExternalAcceleration` 三指针与后台 `FChaosAccelerationStructureTask` 分片（`FAABBTimeSliceCVars`）重建，就绪后经无锁 `ExternalStructuresQueue` 移交 GT/场景查询线程，并叠加 GT 端 `PendingSpatialOperations_External`，实现 **GT 零等待、零锁、立即可见的实时射线与扫掠查询**。

### 1.3 窄相、PBD/XPBD 求解器、局部岛休眠与双层融合波并行

- **持久 Midphase 与 SIMD 窄相**（`ParticlePairMidPhase.h`、`GJK.h`、`EPAVectorized.h`、`SATConvexTriangle.h`）：
  - `FParticlePairMidPhase` 细分为 `Generic`、`ShapePair` 与 `SphereApproximation`，由带纪元回收的分配器跨帧缓存接触流形（休眠岛唤醒直接复用）。`FGeomGJKHelperSIMD` 采用函数指针分发消除 ~2,000 份模板膨胀（省 ~4 MB 代码体积），配合 `VectorRegister4Float` 向量化 EPA 与 `PruneEdgeCollisions` 消除三角网格内部棱边绊脚。
- **PBD/XPBD 求解器**（`PBDCollisionConstraints.h`、`PBDCollisionSolverSimd.h`）：
  - 默认 **8 位置迭代 + 2 速度迭代 + 1 投影迭代**，支持运行时切换 `GaussSeidel`、4-Lane `GaussSeidelSimd` 与 `PartialJacobi`；内置按 BFS 支撑层级驱动的 **Shock Propagation**、Split Impulse、软接触、1D/2D 库仑静/动摩擦锥以及消除多点弹性旋转伪影的 `SolveVelocityAverage`。
- **局部岛休眠（Partial Island Sleep）与双层并行**（`IslandManager.h`、`IslandGroupManager.h`、`SolverPartitionManager.h`）：
  - 除整岛休眠外，支持 `ProcessPartialIslandSleep` / `PropagatePartialIslandWake`（按动量平方阈值唤醒），使大型堆积体中静止区域先行休眠而不打断活跃区域。
  - **两级并行**：岛间由 `FPBDIslandGroupManager` 均衡分包至 `UE::Tasks`；超大单岛内由 `FSolverPartitionManager` 选用 **贪心图着色（`FGreedyConstraintColoring`，64 色掩码）** 或 **空间切片分区（`FSpatialRegionPartitioning`，最长轴按约束权重切 `K` 块并发 + 边界串行，保证确定性）**，并经 **`ApplyConstraintsFusedWaves`** 以原子计数器自旋领取波次单元，消除每轮迭代的任务图派发开销。

### 1.4 破碎、布料、气泡回滚、`ChaosMover` 与可视化调试（CVD）

- **破碎与布料**：`FRigidClustering`（`PBDRigidClustering.h`）将预破碎子块合并为刚体簇并在 `AdvanceClustering` 中依据碰撞冲量与 `FPerSolverFieldSystem` 应变场动态裂解（发射 Break/Crumble/Removal 事件）；`Chaos::Softs::FEvolution` 同时提供全套 XPBD 与隐式牛顿布料/软体求解。
- **异步物理与气泡回滚（Bubble Resim）**（`PhysicsSolverBase.h/.cpp`、`RewindData.h`）：支持固定步长异步推演（`EAsyncBlockMode`）或变步长子步，`FRewindData` 维护环形帧历史与 `EResimType::{FullResim, ResimAsFollower, FrozenDuringResim}`，网络回滚重演时冻结未受影响的岛与粒子以大幅压缩重算耗时。
- **`ChaosMover`**（`Engine/Plugins/Experimental/ChaosMover/`）：直接在 PT 线程运行 `UChaosMoverSimulation`，经 **`FCharacterGroundConstraintHandle`** 将真实动态刚体与地面/移动平台双向耦合，支持接触修改、轨迹预测与网络回滚。
- **`ChaosVisualDebugger`（CVD）**：基于 Unreal Trace 逐子步（`EvolutionStart → BroadPhase → NarrowPhase → PreSolve → PostSolve → End`）实时流录粒子、接触流形、岛图、加速树、查询与 Mover 状态。

---

## 1.5 核心物理求解与碰撞检测算法详解（Chaos PBD/XPBD vs Rapier TGS-Soft）

### A. 刚体半隐式欧拉积分、隐式陀螺力矩与惯性调理

在 `FPBDRigidsEvolutionGBF::Integrate(Dt)` 中，对每个活跃动态刚体执行以下预测积分（输出预测位姿 $P, Q$ 供后续约束投影修正，而非直接覆盖 $X, R$）：

1. **线速度与角速度积分 + 空气阻尼（Ether Drag）**：
   $$
   v \leftarrow \frac{v + (g + a_{\text{ext}})\Delta t}{1 + c_{\text{lin}} \Delta t}, \qquad \omega \leftarrow \frac{\omega + \alpha_{\text{ext}}\Delta t}{1 + c_{\text{ang}} \Delta t}
   $$
2. **世界空间逆惯性张量与隐式陀螺稳定项**：
   刚体在世界坐标系下的逆惯性张量为 $I_w^{-1} = R\, I_b^{-1}\, R^T$。高速旋转的非对称刚体（网球拍效应）若用显式陀螺项 $-\omega \times (I\omega)$ 易能量爆炸，Chaos 在 `GetAngularVelocityAdjustedForGyroscopicTorques` 中采用 **Newton-Raphson 隐式求解**（Erin Catto 2015）：在物体局部系解 $f(\omega_{n+1}) = I_b(\omega_{n+1} - \omega_n) + \Delta t\,\omega_{n+1}\times(I_b\omega_{n+1}) = 0$，单次迭代雅可比 $J = I_b + \Delta t\left([\omega]_\times I_b - [I_b\omega]_\times\right)$ 即保持绝对能量稳定。
3. **惯性张量调理（`UpdateInertiaConditioning`）**：
   面对细长杆、薄板或大质量比堆叠，原始 $I_b$ 主轴特征值比极大导致约束求解条件数恶化。Chaos 按刚体包围盒尺度与最大约束力臂适当抬高最小主轴惯量下界，极大改善堆叠稳定性。
4. **预测位姿与速度膨胀包围盒**：
   $$
   P = X + v\,\Delta t, \qquad Q = \text{normalize}\!\left(R + \frac{\Delta t}{2}(0, \omega)\otimes R\right)
   $$
   同时沿位移向量 $v\Delta t$ 膨胀宽相 AABB（`BoundsVelocityInflation` / MACD）以捕获高速穿透候选对。

### B. 宽相 4-Wide Double SIMD `TAABBTree` 与窄相 GJK / 向量化 EPA / 流形裁剪

1. **宽相 4-Wide 双精度 SIMD 遍历**：`TAABBTree` 叶节点将 4 个子盒的 `MinX/Y/Z`、`MaxX/Y/Z` 按 SoA 打包进 `VectorRegister4Double`（支持 LWC 公里级双精度不抖动）。射线 Slab 检测一次并行计算 4 个盒子的 $t_{\min} = \max_a \min((b_{\min,a}-o_a)d_a^{-1}, (b_{\max,a}-o_a)d_a^{-1})$ 与 $t_{\max}$ 并压出 4-bit 命中掩码；高频移动体写入 2D 空间哈希脏网格，避免每帧全树重建。
2. **窄相 GJK + 向量化 EPA**：
   - **GJK（Gilbert-Johnson-Keerthi）**：在 Minkowski 差 $A \ominus B = \{a - b\}$ 上迭代调用支撑函数 $S_{A\ominus B}(d) = S_A(d) - S_B(-d)$，将单纯形（点→线段→三角形→四面体）不断朝原点推近；若原点被四面体包围则判定穿透，否则输出精确最近点与分离距离。
   - **向量化 EPA（Expanding Polytope Algorithm，`EPAVectorized.h`）**：穿透时从 GJK 四面体出发，用小顶堆选出距原点最近的面，沿其外法线求新支撑点并将多面体沿可视地平线边扩张，直至距离收敛，即得最小穿透深度 $\phi$ 与法线 $n$。
   - **接触流形裁剪与棱边剔除**：取主碰撞面作为参考面、对方最平行面作为入射面，执行 2D Sutherland-Hodgman 裁剪并缩减至最多 4 个最大面积接触点（持久缓存于 `FParticlePairMidPhase`）；对静态三角网格调用 `PruneEdgeCollisions`，若接触法线落在相邻三角形法线扇区之外则修正至面法线，消除地面网格接缝处高速物体被莫名绊飞的经典 Bug。

### C. Chaos PBD/XPBD 接触、Split Impulse、Shock Propagation 与库仑摩擦算法

核心源码位于 `Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Collision/PBDCollisionSolver.h:452-620` 与 `PBDCollisionSolver.cpp:100-182`，每步执行 **8 位置迭代 → 速度导出 → 2 速度迭代 → 1 投影迭代**：

1. **单接触点广义逆质量（Generalized Inverse Mass）**：
   设接触点相对两刚体质心力臂为 $r_0, r_1$，接触法线为 $n$，则法向有效逆质量（`ContactMassInvNormal`）与有效质量为：
   $$
   w_n = m_0^{-1} + (r_0 \times n)^T I_0^{-1}(r_0 \times n) + m_1^{-1} + (r_1 \times n)^T I_1^{-1}(r_1 \times n), \qquad K_n = \frac{1}{w_n}
   $$
2. **法向单边位置修正与 Split Impulse**（`CalculatePositionCorrectionNormal` / `ApplyPositionCorrectionNormal`）：
   - 穿透深度 $\phi < 0$ 时计算推挤冲量 $\Delta \lambda_n = -\text{Stiffness}\cdot \phi \cdot K_n$；单边非粘附约束要求**累计净推挤** $\lambda_n^{\text{net}} + \Delta \lambda_n \ge 0$（否则钳制为 $\Delta \lambda_n = -\lambda_n^{\text{net}}$，允许同子步内回退过度修正但不允许拉扯粘连）。
   - 位姿更新：$\Delta P_0 = m_0^{-1}\Delta \lambda_n\, n$，$\Delta \theta_0 = I_0^{-1}(r_0\times n)\Delta \lambda_n$（刚体 1 取反）。
   - **Split Impulse 机制（`bSplitImpulse`）**：当初始重叠深度较大时，若把 $\Delta P$ 直接算入最终速度导出 $v = (P - X)/\Delta t$，物体会获得虚假的高速弹飞能量！开启 Split Impulse 后，超出容差的推挤仅施加到独立位置修正偏移而不计入 `NetPushOutNormal` 速度导出，做到“瞬间解穿插、零能量爆炸”。
3. **2D 库仑静/动摩擦圆锥投影**（`ApplyFrictionCone`，`PBDCollisionSolver.h:484-530`）：
   - 对接触切面双正交轴 $(u, v)$ 分别求双边切向修正 $\Delta \lambda_u, \Delta \lambda_v$，累加至候选净切向冲量 $(\lambda_u', \lambda_v')$。
   - 若 $\|\lambda_t'\|_2 \le \mu_s \lambda_n^{\text{max}}$（落入静摩擦圆锥内），完全钉死滑动（`StaticFrictionRatio = 1`）；一旦突破静摩擦锥，按动摩擦系数等比缩回圆锥表面：
     $$
     \lambda_t^{\text{clamped}} = \frac{\mu_d \lambda_n^{\text{max}}}{\|\lambda_t'\|_2}\, \lambda_t'
     $$
4. **Shock Propagation（冲击波传播，支撑百层稳定堆叠）**：
   - 构岛阶段按静态/运动学支撑面执行 BFS 计算每个刚体的**支撑层级 `Level`**（直接触地为 1，压在上面为 2，以此类推）。
   - 在位置/速度求解末轮按 `Level` 由底向上遍历，临时大幅缩小下层刚体的逆质量与逆惯量（趋近于无限重基座），彻底阻断高层重力抖动向下回传引发的“多米诺骨牌塌陷”。
5. **速度恢复与 `SolveVelocityAverage`**（`PBDCollisionSolver.cpp:100-182`）：
   - 位置迭代结束后导出隐式速度 $v = (P - X)/\Delta t$、$\omega = 2\text{Vec}(Q R^{-1})/\Delta t$；速度迭代先对所有活跃接触点的平均质心位置一次性求解弹性恢复与隐式推挤误差修正，再均摊回各接触点，消除方块平落地面时因 4 角依次求解导致的诡异侧翻旋转。
6. **与 `Rapier3D` TGS-Soft 求解器的算法对比**：
   - `new_rust_engine` 采用的 `Rapier3D 0.22` 使用 **TGS-Soft（Temporal Gauss-Seidel with Soft Constraints）**：同样在每子步内做小步长位置积分（类似 PBD），但约束直接采用 Erin Catto 2024 软约束弹簧-阻尼参数化（由自然频率 $f$ 与阻尼比 $\zeta$ 导出 $\text{biasRate} = \frac{2\pi f \zeta}{1 + 2\pi f \zeta \Delta t}$ 与软化质量因子），在单个速度求解框架内统一处理穿透修正与弹性，无需独立位置/速度两套迭代循环，刚性大质量比场景稳定性极佳，但目前在 `new_rust_engine` 中为单线程运行且未开启并行岛求解。

### D. 局部岛休眠、岛内着色/空间分区、破碎与角色地面约束

- **局部岛休眠（Partial Island Sleep）**：传统物理引擎必须整堆物体全部静止才能休眠（如一个角色轻轻碰触 500 个箱子堆的角落就会唤醒全部 500 个箱子）。Chaos 在活跃岛内单独检测静止粒子的速度与动量，满足阈值即局部置眠，仅当相邻碰撞冲量超唤醒阈值时沿约束边 `PropagatePartialIslandWake` 局部扩散唤醒。
- **岛内双并行算法 + Fused Waves**：
  - **贪心图着色（`FGreedyConstraintColoring`）**：为共享刚体的相邻约束分配不同颜色（64-bit 掩码），同色约束互不冲突可并行求解；
  - **确定性空间切片（`FSpatialRegionPartitioning`）**：沿岛最宽轴按约束权重切分为 $K$ 块空间带——Batch 0 并行求解 $K$ 块内部约束，Batch 1 串行求解跨块边界约束（对固定 $K$ 严格位确定）；
  - **Fused Waves**：所有 Worker 线程不退出任务图，直接通过原子递增计数器 `FusedClaimed/FusedDone` 自旋衔接各波次，将同步延迟压至亚微秒级。
- **刚体簇破碎（`FRigidClustering`）**：预碎块构成带连接边与应变阈值 `Strain` 的图；每次碰撞将冲量按距离衰减转化为局部应变，超过阈值的边断裂后对剩余子图运行连通分量搜索，动态劈出独立的子刚体簇继续模拟。
- **角色地面约束（`FCharacterGroundConstraint`）**：`ChaosMover` 将动态胶囊以“虚拟地面接触点”作为 PBD 约束接入求解器——法向施加限幅支撑冲量维持目标悬停高度与斜坡跟随，切向按角色期望速度施加限幅驱动力，并在接触运动学/动态平台时自动叠加上层平台线速度与角速度 $v_{\text{plat}} + \omega_{\text{plat}}\times r$，同时把反作用力真实回传给踩踏的动态物体！

---

## 2. `new_rust_engine`（`engine-physics` + `engine-mover`）源码现状

- **清晰简洁的异步线程底座**（[backend.rs](../../crates/engine-physics/src/backend.rs)、[rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs)、[thread.rs](../../crates/engine-physics/src/thread.rs)）：
  - 通过 `PhysicsBackend` 与 `PhysicsSceneQuery` Trait 封装 `rapier3d 0.22`（`simd-stable`），由独立 OS 线程 `"engine-physics-thread"` 经 `crossbeam_channel::bounded(2)` 与 Game Thread 双缓冲并发执行（Frame N 物理步进与渲染快照/RT/RHI/GPU 重叠）。
  - 支持 `Static`、`Kinematic`、`Dynamic`、`DynamicCharacter`（锁旋转胶囊）四类刚体、旋转平台 `TurntableRecord` 运动学驱动以及物理反馈向 UAF `PhysicsAnimFeedback` 的传导。
- **源码审计暴露的 6 项核心缺陷与差距**：
  1. **GT 无法访问 `QueryPipeline`，导致 Mover 碰撞裁决与脚部 IK 悬空**：`RapierBackend` 被移入 `PhysicsThread` 后不再向 GT 暴露任何只读查询快照，因此 [runtime.rs](../../crates/engine-runtime/src/runtime.rs) 调用 `npc.mover.simulate_step(&input, None, dt)` 时传入 `query = None`，`ground_height_offset` 恒为 `0.0`，胶囊扫掠与贴地射线在运行态实际被旁路；此外 `rapier_backend.rs:240` 在 `pipeline.step(..., Some(&mut self.query_pipeline), ...)` 后又多余执行了一次 `self.query_pipeline.update(&self.colliders)`。
  2. **`World` 流式标签未联动物理生命周期**：`World::update_streaming()` 会切换 `EntityTags::PHYSICS_ACTIVE`，`block_soa` 也存有 `PhysicsProxyAsset`，但 `runtime.rs` 并未监听区块进出 `ActiveSim` 自动生成或销毁刚体（`phys_in.remove_bodies` 从未被填充），所有刚体仅由场景初始化手动 `register_physics_body()` 并常驻至结束。
  3. **固定步长确定性破坏、局部接触点 Bug 与非脏全量回写**：
     - [thread.rs](../../crates/engine-physics/src/thread.rs) 当 `accumulator < fixed_dt` 时会执行可变回退步 `backend.step(dt.min(fixed_dt))` 且不扣减 `accumulator`，在高帧率（>60 FPS）下破坏严格固定步长确定性；
     - [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) 将 `pt.local_p1` 直接写入 `ContactEvent.point`（未变换至世界空间）；
     - `write_outputs()` 每帧回写所有动态刚体（含休眠体）并新分配 `PhysicsOutputBuffer`；所有动态刚体无条件开启 `ccd_enabled(true)`。
  4. **LWC 精度断层**：`RapierBackend` 直接将 `DVec3` 强转为 `f32`（无区块/浮动原点重定位），超过 ~4–8 km 世界坐标将出现显著精度抖动。
  5. **碰撞体、过滤与单线程限制**：`ColliderShape` 仅支持单形 `Box`/`Sphere`/`CapsuleY`（无凸包/三角网格/高度场/复合体、无碰撞层掩码）；`rapier3d` 未启用 `parallel` 特性，全单线程求解；`ImpulseJointSet` / `MultibodyJointSet` 与 `EntityTags::RAGDOLL` 尚未接入；弹簧板 `is_spring_pad` 硬编码在物理后端内。
  6. **角色系统二元割裂**：`is_dynamic_physics = true` 的动态角色完全绕过 `MoverComponent`，仅靠速度混合与高度启发式判地；而运动学 Mover 角色无法对动态物体施加真实双向碰撞冲量。

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`）Chaos 物理 | `new_rust_engine`（`engine-physics` + `engine-mover`） |
| :--- | :--- | :--- |
| **内存布局与精度** | 9 类分桶 `FPBDRigidsSOAs`、热标志紧凑打包、LWC 双精度 `X/P` + 单精度 `Q/PreV/PreW` | 世界端 64 KiB SoA（`DVec3`），但 `RapierBackend` 为 AoS + 双 `HashMap` 且直接 `as f32` 丢失 LWC 精度 |
| **线程同步与插值** | TaskGraph / 独立线程 + 无锁池化 `TSpscQueue` 脏代理增量同步 + 时间戳防覆盖 + 双通道异步 `Prev/Next/Alpha` 插值 | 独立 OS 线程 + `crossbeam_channel(2)`；每帧全量回写（含休眠体）+ 新分配输出缓冲；阻塞 `recv()` 无渲染插值 `alpha` |
| **宽相与场景查询** | 4 桶 `TSpatialAccelerationCollection` + 4-Wide Double SIMD `TAABBTree` + 分片异步重建 + **三缓冲无锁 `ExternalStructuresQueue` 供 GT 实时查询** | Rapier `DefaultBroadPhase` + `QueryPipeline`（且每步冗余更新）；**未双缓冲暴露给 GT**，导致 `MoverComponent` 收到 `query = None` |
| **形状与过滤** | 球/盒/胶囊/凸包/缩放实例化/三角网格/高度场/LevelSet/复合体 + 宽相 `PrePreFilter` 位掩码 | 仅单形 `Box`/`Sphere`/`CapsuleY`；无复合体/网格/高度场、无碰撞层掩码 |
| **求解器与并行度** | 持久 Midphase + SIMD GJK/EPA + PBD/XPBD（8p/2v/1proj，Shock Propagation/Split Impulse）+ **局部岛休眠** + 岛间/岛内着色与空间分区 + `ApplyConstraintsFusedWaves` | Rapier TGS-Soft（`simd-stable`）、标准整岛休眠、**全单线程求解**、全动态体无条件 CCD、`ContactEvent.point` 存局部坐标 |
| **破碎 / 布料 / 角色** | `FRigidClustering` 破碎、`Chaos::Softs` 布料、载具悬挂、PT 锁步 `ChaosMover` + `FCharacterGroundConstraintHandle` | 无破碎/布料/载具/关节；运动学 `MoverComponent` 与 `DynamicCharacter` 割裂；硬编码 `is_spring_pad` |
| **调试与回滚** | `ChaosVisualDebugger`（逐子步全量 Trace）+ `FRewindData` 气泡回滚 + 显式确定性模式 | 仅标量耗时/接触计数遥测；无可视化碰撞调试器、无回滚历史、可变 `dt` 回退破坏固定步长确定性 |

---

## 4. `new_rust_engine` 演进路线建议

1. **P0 — 打通 GT 场景查询、流式生命周期与固定步长正确性**：
   - 借鉴 `ExternalStructuresQueue` 在 `PhysicsOutputBuffer` 发布双缓冲只读 `Arc<SceneQuerySnapshot>`（并删除 `rapier_backend.rs:240` 冗余 `query_pipeline.update()`），立即恢复 `MoverComponent` 真实胶囊扫掠与 `FootIkTrait` 贴地高度偏移。
   - 监听 `World` 区块 `ActiveSim` 进出事件，按 `PhysicsProxyAsset` 与 `EntityTags` 自动驱动 `phys_in.spawn_bodies` / `remove_bodies`。
   - 将 `ContactEvent.point` 变换至世界坐标；仅输出非休眠及刚休眠刚体；移除 `thread.rs` 可变 `dt` 回退步改为向 GT 输出插值因子 `alpha = accumulator / fixed_dt`；回收复用输入/输出缓冲。
2. **P1 — LWC 浮动原点、丰富形状/过滤与并行求解**：
   - 在 `RapierBackend` 中按区块阈值维护量化 `physics_origin: DVec3`（浮动原点重定位，匹配渲染侧相机相对坐标），或按大世界需求评估 `rapier3d-f64`。
   - 扩展 `ColliderShape` 支持 `ConvexHull`、`TriMesh`、`HeightField` 与 `Compound`，加入 `CollisionGroups` 过滤掩码并将弹簧板迁移出物理后端改为通用触发器回调；开启 Rapier 并行岛求解并改为按速度阈值按需启用 CCD。
3. **P2 — 统一 `ChaosMover` 式角色地面约束、关节布娃娃与可视化调试**：
   - 在 PT 侧引入类似 `FCharacterGroundConstraint` 的动态角色地面/直立驱动控制器，统一 `MoverComponent` 与 `DynamicCharacter`；激活 `ImpulseJointSet`/`MultibodyJointSet` 与 `RAGDOLL`；在 `gpui` Studio 中增加轻量环形物理调试帧记录器（可视化碰撞体、接触法线与休眠岛），并基于 `enhanced-determinism` + `serde` 为未来联机准备环形回滚快照。
