# `ChaosCloth` & `ChaosFlesh` — XPBD 织物动力学、气动自碰撞与四面体超弹性肌肉仿真

[审计总览](../README.md) · [UE6 全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 Crate 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相邻：`Chaos` 刚体物理](./chaos-physics.md) · [相邻：`UAF` 动画运行时](./uaf-runtime.md) · [相邻：`ControlRig`/`MLDeformer`](./controlrig-mldeformer-physicscontrol.md) · [对标 NRE：`engine-physics`](../../modules/engine-physics.md)

> **源码基线**：本文所有约束方程、ISPC 向量化策略、内存布局、CVar 默认值与模块依赖均核实自本地只读源码树 `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/{Public,Private}/Chaos/` ``、`Engine/Plugins/ChaosCloth/` 与 `Engine/Plugins/Experimental/ChaosFlesh/`（提交 `e9e1a53c0`）。注：本地 UE 6.0 专精渲染分支不含物理插件源码，UE 5.10 即最新软体/布料主线。

---

## 1. 模块定位与核心职责

`ChaosCloth` 与 `ChaosFlesh` 共同构成 UE 5.10 **Layer 2A 的可变形软体动力学子系统**，底层共享 `Chaos` 提供的 `FSolverParticles` / `FSolverParticlesRange` SoA 粒子存储、`FGraphColoring` 图着色并发引擎、`FPBDEvolution` 演化循环与 Intel ISPC SIMD 向量内核：

1. **`ChaosCloth`（织物与薄壳动力学）**：面向角色服饰、披风、旗帜与多层织物的高频子步 XPBD 仿真。UE 5.10 同时维护传统 `FPBDEvolution` 与新一代与 `ChaosClothAsset` 共享的 `Softs::FEvolution`（可通过 `p.ChaosCloth.UseLegacyEvolution` 切换），完整覆盖拉伸/各向异性偏置/二面角屈曲/面积轴向弹簧、长程锚绳（Tether）、层流-湍流气动升阻力、胶囊/锥形胶囊/Skinned SDF/`FMLLevelSet` 碰撞、基于层次空间哈希与全局交线分析（GIA）的自碰撞解缠、Backstop 限位球与 AnimDrive 动画驱动。
2. **`ChaosFlesh`（四面体有限元软组织与肌肉仿真）**：面向高精度角色肌肉隆起、脂肪晃动与生物软组织体积形变，同时提供 **XPBD 约束投影** 与 **Newton-SOR 块对角海森 Gauss-Seidel（`FGaussSeidelMainConstraints`）** 两套求解路径。经全量源码核实，**UE 5.10 刻意摒弃易在大压缩翻转区发散的裸 StVK 本构**，全面采用抗翻转的 **Stable Neo-Hookean**、**Fixed Corotated** 与 **Blemker 2005 各向异性肌纤维 + 起止点长度激活** 三大生物力学模型，并通过 **Dataflow 节点图** 实现从四面体网格生成、骨骼绑定到 GPU DeformerGraph（`DIFleshDeformer`）的端到端管线。

---

## 2. 代码架构与真实文件布局

### 2.1 目录树（`[UE5.10]`）

```text
Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/
├── PBDEvolution.h / SoftsEvolution.h       # 软体子步演化器 (PBD 与新一代 Softs::FEvolution)
├── PBDSoftsSolverParticles.h / SoftsSolverParticlesRange.h  # SoA 软体粒子与范围视图
├── SoftsSpring.h / XPBDSpringConstraints.h # XPBD 拉伸弹簧 (双程分离阻尼)
├── XPBDBendingConstraints.h                # XPBD 二面角弯曲与双相屈曲
├── XPBDAxialSpringConstraints.h            # XPBD 面积/轴向三顶点弹簧
├── XPBDAnisotropicSpringConstraints.h / XPBDStretchBiasElementConstraints.h
├── XPBDLongRangeConstraints.h              # XPBD 长程锚绳 (Tether)
├── PBDSphericalConstraint.h                # MaxDistance 球限位 & Backstop 背挡球
├── PBDAnimDriveConstraint.h                # 动画目标位置/速度阻尼驱动
├── VelocityField.h                         # 气动阻力/升力/气压场
├── PBDSoftBodyCollisionConstraint.h        # 胶囊/锥形胶囊/LevelSet/FMLLevelSet 碰撞+摩擦
├── HierarchicalSpatialHash.h               # 多 LOD 无锁 CAS 层次空间哈希 (自碰撞宽相)
├── PBDTriangleMeshCollisions.h / PBDCollisionSpringConstraints.h / PBDTriangleMeshIntersections.h
├── PBDTetConstraints.h / XPBDVolumeConstraints.h / XPBDWeakConstraints.h
├── NeohookeanModel.h / NewtonCorotatedCache.h
├── XPBDCorotatedConstraints.h / XPBDCorotatedFiberConstraints.h
└── Deformable/
    ├── ChaosDeformableSolver.h             # FDeformableSolver (GT/PT 双通道包调度)
    ├── GaussSeidelMainConstraint.h         # 逐节点 3x3 海森 Newton-SOR 主求解器
    ├── GaussSeidelNeohookeanConstraints.h / GaussSeidelCorotatedConstraints.h
    ├── GaussSeidelWeakConstraints.h / GaussSeidelDynamicWeakConstraints.h
    └── MuscleActivationConstraints.h       # FMuscleActivationTetrahedralConstraints 肌肉激活

Engine/Plugins/ChaosCloth/Source/ChaosCloth/
├── ChaosCloth.Build.cs
├── Public/ChaosCloth/
│   ├── ChaosClothConfig.h                  # UChaosClothConfig (质量模式/刚度/阻力/碰撞参数)
│   ├── ChaosClothConstraints.h             # FClothConstraints (聚合 20+ 类软体约束实例)
│   ├── ChaosClothingSimulation.h / ChaosClothingSimulationSolver.h
│   ├── ChaosClothingSimulationCloth.h / ChaosClothingSimulationCollider.h
│   └── ChaosClothComplexColliders.h        # Skinned Lattice SDF / FMLLevelSet 封装
└── Private/ChaosCloth/
    ├── ChaosClothingSimulationSolver.cpp / ChaosClothingSimulationSolver.ispc
    ├── ChaosClothingSimulation.cpp / ChaosClothingSimulation.ispc
    └── ChaosClothConstraints.cpp

Engine/Plugins/Experimental/ChaosFlesh/Source/
├── ChaosFlesh/                             # 核心数据结构: FFleshCollection / FTetrahedralCollection
├── ChaosFleshEngine/                       # 运行时组件: UFleshComponent / FDeformableSolver / DIFleshDeformer
├── ChaosFleshNodes/                        # 30+ Dataflow 节点 (纤维场/肌肉激活/骨骼绑定/表面绑定)
└── ChaosFleshEditor/                       # 编辑器资产与工具
```

### 2.2 核心源文件职责矩阵

| 模块 / 源文件（`[UE5.10]`） | 核心类 / 函数 | 工程职责 |
| :--- | :--- | :--- |
| `Chaos/Private/Chaos/PBDEvolution.cpp` | `FPBDEvolution::AdvanceOneTimeStep`, `PreIterationUpdate` | 软体单子步外力/风场/阻尼积分、运动学碰撞体更新、约束初始化、$N_{\text{iter}}$ 迭代循环与 ISPC 步后速度反推 |
| `Chaos/Private/Chaos/XPBDSpringConstraints.cpp` | `FXPBDSpringConstraints` (`EXPBDSplitDampingMode::TwoPassBefore`) | 图着色 + ISPC 向量化 XPBD 边拉伸与双程分离阻尼求解 |
| `Chaos/Private/Chaos/XPBDBendingConstraints.cpp` | `FXPBDBendingConstraints` | 四顶点二面角弯曲约束、屈曲角双相刚度与可选分离阻尼 |
| `Chaos/Public/Chaos/XPBDAxialSpringConstraints.h` | `FXPBDAxialSpringConstraints` (`FXPBDAreaSpringConstraints`) | 三角形顶点到对边重心投影点的轴向/面积保持 XPBD 约束 |
| `Chaos/Public/Chaos/XPBDLongRangeConstraints.h` | `FXPBDLongRangeConstraints` | 动态粒子到最近运动学锚点的单边超长锚绳约束（支持欧氏与测地距离） |
| `Chaos/Public/Chaos/PBDSphericalConstraint.h` & `PBDAnimDriveConstraint.cpp` | `FPBDSphericalConstraint`, `FPBDSphericalBackstopConstraint`, `FPBDAnimDriveConstraint` | 动画蒙皮球限位（MaxDistance）、背挡球（Backstop）与逐顶点权重动画位置/速度跟踪 |
| `Chaos/Public/Chaos/VelocityField.h` | `FVelocityAndPressureField` | 逐三角形迎风/背风双侧阻力与升力、层流-湍流混合及法向气压积分 |
| `Chaos/Public/Chaos/HierarchicalSpatialHash.h` & `PBDTriangleMeshCollisions.h` | `TSpatialHashGridBase`, `FPBDTriangleMeshCollisions`, `FGIAColor` | 多 LOD 无锁 CAS 空间哈希自碰撞检测 + 64-bit 轮廓着色全局交线分析（GIA）解缠 |
| `Chaos/Private/Chaos/NeohookeanModel.cpp` & `NewtonCorotatedCache.cpp` | Stable Neo-Hookean / Fixed Corotated 能量与第一 PK 应力核 | 计算 $\Psi(\mathbf{F}), \mathbf{P}(\mathbf{F})$ 及极分解 $\mathbf{F}=\mathbf{R}\mathbf{S}$ 与解析海森块 |
| `Chaos/Public/Chaos/XPBDCorotatedFiberConstraints.h` & `Deformable/MuscleActivationConstraints.h` | `FXPBDCorotatedFiberConstraints`, `FMuscleActivationTetrahedralConstraints` | Blemker 2005 肌纤维主被动势能 + 起止点肌长曲线驱动参考形态缩放与体积膨胀 |
| `Chaos/Public/Chaos/Deformable/GaussSeidelMainConstraint.h` & `ChaosDeformableSolver.h` | `FGaussSeidelMainConstraints`, `FDeformableSolver` | 逐节点 $3\times 3$ 块对角海森 Newton-SOR（默认 $\omega_{\text{SOR}}=1.6$）、CG 求解及 GT↔PT 异步包调度 |
| `ChaosFleshNodes/Public/Dataflow/*.h` | `FComputeFiberFieldDataflowNode`, `FComputeMuscleActivationDataflowNode`, `FGenerateSurfaceBindingsDataflowNode` 等 | 程序化生成四面体网格、纤维方向场、肌肉激活映射、运动学骨骼约束与渲染表面重心绑定 |

### 2.3 关键数据结构与内存/位域布局

| 结构体与源码锚点 | 关键成员与精确布局 | 并发 / 内存特性 | 设计意图 |
| :--- | :--- | :--- | :--- |
| **`FSolverParticles` / `FSolverParticlesRange`** (`PBDSoftsSolverParticles.h`) | SoA 分离数组：`XArray()`（步初位置）、`GetPAndInvM()`（打包 `FVector4f`：`(Px, Py, Pz, InvM)`，16 B 对齐）、`GetV()`（速度）、`MParticleGroupIds` | 16 B SIMD 对齐（`static_assert(sizeof(ispc::FVector3f) == sizeof(FSolverVec3))`） | `P` 与 `InvM` 打包进单个 `FVector4f`，供 ISPC 宽向量内核单指令加载位置与逆质量（固定点 `InvM == 0`） |
| **`TSpatialHashGridBase::FHashIndex`** (`HierarchicalSpatialHash.h:25-61`) | `VectorRegister4Int VectorIndex` = `(CellX, CellY, CellZ, Lod)`；哈希乘数 `(73856093, 19349663, 83492791, 67867979)` 向量乘后异或 | 16 B SIMD 整型键 + 无锁 CAS 链式哈希桶 `TArray<std::atomic<int32>> Hash` | `ConcurrentAddElementRange` 利用 `fetch_add` + `compare_exchange_weak` 多线程并发建表（单图元最多跨越 8 格） |
| **`FPBDTriangleMeshCollisions::FGIAColor`** (`PBDTriangleMeshCollisions.h:42-101`) | `int32 ContourIndexBits`（32-bit 轮廓掩码，bit 0 保留给 Loop/Boundary，bits 1..31 支持 31 组独立交线轮廓）+ `int32 ColorBits`（32-bit 双色位） | **8 字节纯位域** | `ShouldFlipNormal` 仅用 3 条位指令 `((C0.Color ^ C1.Color) & (C0.Idx & C1.Idx & ~1))` 判定是否需翻转排斥法线来自动解开布料互穿 |
| **`FMuscleActivationTetrahedralConstraints`** (`MuscleActivationConstraints.h:64-76`) | `OriginInsertionPair`（起止点顶点对）、`MuscleRestLength`、`MuscleActivation`（$[0,1]$）、`FiberDirectionMatrix`（$3\times 3$）、`ContractionVolumeScale`、`InflationVolumeScale`、`LengthActivationCurves` | 按肌肉分组的 SoA 数组 | 根据骨骼牵引导致的起止点实时长度动态查曲线计算激活度，并调制四面体参考逆边矩阵 $\mathbf{D}_m^{-1}$ |
| **`FFleshCollection`** (`FleshCollection.h:18-49`) | 继承 `FTetrahedralCollection : FGeometryCollection`，`TManagedArray<float> Mass`、四面体索引 `FIntVector4`、表面三角形 `FIntVector3`、绑定权重与纤维场属性组 | 基于 `FManagedArrayCollection` 列式属性库 | 与 Dataflow 图无缝对接，支持序列化进 `UFleshAsset` 与 USD 缓存 |

---

## 3. 核心算法原理与数学公式

### 3.1 `ChaosCloth`：XPBD 弹性/双程分离阻尼、二面角屈曲、轴向面积与长程锚绳

1. **XPBD 拉伸弹簧与双程分离阻尼（`SoftsSpring.h`, `XPBDSpringConstraints.cpp`）**：
   对连接粒子 $1, 2$、静长 $L_0$ 的边，令 $d = \|\mathbf{p}_1 - \mathbf{p}_2\|$，$\hat{\mathbf{d}} = (\mathbf{p}_1 - \mathbf{p}_2)/d$，有效逆质量 $w = w_1 + w_2$，逆柔顺度 $\tilde{\alpha}^{-1} = k\Delta t^2$，临界阻尼与无量纲阻尼项为：

$$c = 2\zeta\sqrt{\frac{k}{w}}\cdot\frac{1}{L_0}, \qquad \beta\Delta t = c\Delta t, \qquad \Delta\mathbf{v}\Delta t = (\mathbf{p}_1 - \mathbf{x}_1) - (\mathbf{p}_2 - \mathbf{x}_2)$$

   若采用传统单乘子合并更新，大阻尼 $\beta\Delta t$ 会放大联合分母 $(\tilde{\alpha}^{-1} + \beta\Delta t)w + 1$ 从而**人为软化布料拉伸刚度**。因此 UE 5.10 默认启用 **`EXPBDSplitDampingMode::TwoPassBefore`**（`p.Chaos.XPBDSpring.SplitDamping = 4`），为每条边分离维护阻尼乘子 $\lambda_d$ 与弹性乘子 $\lambda$：
   - **独立阻尼程（Pass 1）**：

$$\Delta\lambda_d = \frac{-\beta\Delta t\left(\hat{\mathbf{d}}\cdot\Delta\mathbf{v}\Delta t\right) - \lambda_d}{\beta\Delta t\,w + 1}$$

   - **纯弹性程（Pass 2）**：

$$\Delta\lambda = \frac{-\tilde{\alpha}^{-1}(d - L_0) - \lambda}{\tilde{\alpha}^{-1} w + 1}, \qquad \Delta\mathbf{p}_1 = +w_1\Delta\lambda\hat{\mathbf{d}}, \qquad \Delta\mathbf{p}_2 = -w_2\Delta\lambda\hat{\mathbf{d}}$$

2. **XPBD 二面角弯曲与双相屈曲（`XPBDBendingConstraints.cpp:238`）**：
   对共享内部边的四顶点模板 $(p_1, p_2, p_3, p_4)$，二面角约束 $C = \theta - \theta_0$ 引入**双相屈曲刚度**以还原真实面料大折角起皱软化：

$$k_{\text{eff}} = \begin{cases} k_{\text{buckle}}, & \text{IsBuckled（超过屈曲角阈值）} \\ k, & \text{否则} \end{cases}, \qquad c = 2\zeta\sqrt{\frac{k_{\text{eff}}}{\sum_{i=1}^4 w_i}}$$

$$\Delta\lambda = \frac{-\tilde{\alpha}^{-1}(\theta - \theta_0) - \beta\Delta t \sum_{i=1}^4 (\mathbf{p}_i - \mathbf{x}_i)\cdot\nabla_i\theta - \lambda}{(\tilde{\alpha}^{-1} + \beta\Delta t)\sum_{i=1}^4 w_i \|\nabla_i\theta\|^2 + 1}, \qquad \Delta\mathbf{p}_i = \Delta\lambda\, w_i \nabla_i\theta$$

   同样支持 `p.Chaos.XPBDBending.SplitLambdaDamping` 切换为双程分离阻尼。

3. **XPBD 面积/轴向弹簧（`XPBDAxialSpringConstraints.h:80-160`）**：
   针对每个三角形 $(i_1, i_2, i_3)$，记录 $i_1$ 在对边 $(i_2, i_3)$ 上的静息投影重心坐标 $b = \text{Barys}[e]$ 与静距 $d_0 = \text{Dists}[e]$。当前对边投影点 $\mathbf{p} = b\mathbf{p}_2 + (1 - b)\mathbf{p}_3$，等效逆质量 $w_p = b w_2 + (1 - b) w_3$，距离约束 $C = \|\mathbf{p}_1 - \mathbf{p}\| - d_0$。引入几何归一化倍率 $M = \frac{2}{\max(b, 1 - b) + 1}$（刚度范围 $[10^{-4}, 10^7]\text{ kg/s}^2$），按重心权重更新三顶点位置以防止三角形面积坍缩：

$$\mathbf{p}_1 \leftarrow \mathbf{p}_1 - M w_1\boldsymbol{\Delta}, \qquad \mathbf{p}_2 \leftarrow \mathbf{p}_2 + M w_2 b\boldsymbol{\Delta}, \qquad \mathbf{p}_3 \leftarrow \mathbf{p}_3 + M w_3(1 - b)\boldsymbol{\Delta}$$

4. **XPBD 长程锚绳（Tether，`XPBDLongRangeConstraints.h:223`）**：
   将动态粒子单边系于最近运动学顶点（支持测地距离 `bUseGeodesicDistance` 防止跨越肢体抄近道），柔顺度 $\tilde{\alpha} = 1/(k\Delta t^2)$（$k \in [10^{-1}, 10^7]$），仅在超长时返回正向 `Offset` 与拉回方向 $\hat{\mathbf{d}}$：

$$\Delta\lambda = \frac{\text{Offset} - \tilde{\alpha}\lambda}{1 + \tilde{\alpha}}, \qquad \mathbf{p}_{\text{end}} \leftarrow \mathbf{p}_{\text{end}} + \Delta\lambda\,\hat{\mathbf{d}}$$

### 3.2 `ChaosCloth`：气动阻力/升力/气压、碰撞投影、Backstop 与 AnimDrive

1. **气动阻力、升力与气压场（`VelocityField.h:245`）**：
   对面积 $A = \frac{1}{2}\|\mathbf{e}_2 \times \mathbf{e}_1\|$、单位法线 $\hat{\mathbf{n}}$ 的三角形，取质心相对风速 $\mathbf{v} = \mathbf{v}_{\text{wind}} - \frac{1}{3}(\mathbf{v}_0 + \mathbf{v}_1 + \mathbf{v}_2)$（默认空气密度 $\rho = 1.225$、$C_d = 0.5$、$C_l = 0.1$）。引入**层流（一次）与湍流（二次）混合因子** $T_f$，并区分迎风内面 $(C_{dI}, C_{lI})$ 与外面 $(C_{dO}, C_{lO})$：

$$T_f = \frac{1 - T_r}{\|\mathbf{v}\|} + T_r$$

$$\mathbf{F}_{\text{tri}} = \frac{1}{2}\rho A T_f \begin{cases} (C_{dI} - C_{lI})(\mathbf{v}\cdot\hat{\mathbf{n}})\mathbf{v} + C_{lI}\|\mathbf{v}\|^2\hat{\mathbf{n}}, & \mathbf{v}\cdot\hat{\mathbf{n}} \ge 0 \\[6pt] (C_{lO} - C_{dO})(\mathbf{v}\cdot\hat{\mathbf{n}})\mathbf{v} - C_{lO}\|\mathbf{v}\|^2\hat{\mathbf{n}}, & \mathbf{v}\cdot\hat{\mathbf{n}} < 0 \end{cases} + A C_p \hat{\mathbf{n}}$$

   合力按 $\frac{1}{3}$ 均摊至三个顶点参与外力积分。

2. **碰撞投影与切向库仑摩擦（`PBDSoftBodyCollisionConstraint.cpp`）**：
   统一支持球体、胶囊、锥形胶囊、凸包以及 `TWeightedLatticeImplicitObject<FLevelSet>` / `FMLLevelSet`（神经网络预测 SDF）。查询 $(\phi, \hat{\mathbf{n}}) = \text{PhiWithNormal}(\mathbf{p})$，当穿透 $\delta = t_{\text{cloth}}(i) + t_{\text{col}} - \phi > 0$ 时沿法线推出 $\mathbf{p} \leftarrow \mathbf{p} + \delta\hat{\mathbf{n}}_{\text{world}}$（CCD 模式基于上一子步碰撞体变换 `MCollisionTransforms` 求最近交点）。随后计入碰撞体表面速度 $\mathbf{v}_c = \mathbf{v}_{\text{col}} + \boldsymbol{\omega}_{\text{col}} \times (\mathbf{p} - \mathbf{x}_{\text{col}})$ 施加位置基库仑摩擦：

$$\Delta\mathbf{x}_{\text{rel}} = (\mathbf{p} - \mathbf{x}) - \mathbf{v}_c\Delta t, \qquad \Delta\mathbf{x}_T = \Delta\mathbf{x}_{\text{rel}} - (\Delta\mathbf{x}_{\text{rel}}\cdot\hat{\mathbf{n}})\hat{\mathbf{n}}$$

$$\mathbf{p} \leftarrow \mathbf{p} - \min\!\left(\mu\delta,\; \|\Delta\mathbf{x}_T\|\right)\frac{\Delta\mathbf{x}_T}{\|\Delta\mathbf{x}_T\|}$$

3. **Backstop 背挡球、MaxDistance 与 AnimDrive（`PBDSphericalConstraint.h:124-404`, `PBDAnimDriveConstraint.cpp:129-146`）**：
   - **MaxDistance 球限位**：动态粒子被钳制于以蒙皮动画位置 $\mathbf{p}_{\text{anim}}$ 为球心、半径 $R_{\max}$ 的球内：$\|\mathbf{p} - \mathbf{p}_{\text{anim}}\| \le R_{\max}$。
   - **Backstop 背挡球**：标准模式（非 Legacy）将球心置于动画表面法线后方 $\mathbf{c} = \mathbf{p}_{\text{anim}} - (R_{\text{back}} + d_{\text{off}})\hat{\mathbf{n}}_{\text{anim}}$；若粒子落入球内（$\|\mathbf{p} - \mathbf{c}\|^2 < R_{\text{back}}^2$），立即径向投影至球面 $\mathbf{p} \leftarrow \mathbf{c} + R_{\text{back}}\frac{\mathbf{p} - \mathbf{c}}{\|\mathbf{p} - \mathbf{c}\|}$（死区内退化至 $\mathbf{p}_{\text{anim}} - d_{\text{off}}\hat{\mathbf{n}}_{\text{anim}}$），彻底阻断布料向角色躯干内侧穿模。
   - **AnimDrive（位置 + 速度阻尼双项）**：基于 `FPBDStiffness`（经子步与迭代数幂次校正的刚度 $k_a$ 与阻尼 $d_a$）两步拉向动画姿态并抑制相对振荡：

$$\mathbf{p} \leftarrow \mathbf{p} - k_a\left(\mathbf{p} - \mathbf{p}_{\text{anim}}\right), \qquad \mathbf{p} \leftarrow \mathbf{p} - d_a\left((\mathbf{p} - \mathbf{x}) - \mathbf{v}_{\text{anim}}\Delta t\right)$$

### 3.3 `ChaosFlesh`：四面体超弹性本构、体积保持与各向异性肌纤维

对四面体 $(\mathbf{x}_0, \mathbf{x}_1, \mathbf{x}_2, \mathbf{x}_3)$，预存参考边矩阵逆 $\mathbf{D}_m^{-1} = [\mathbf{x}_1 - \mathbf{x}_0,\; \mathbf{x}_2 - \mathbf{x}_0,\; \mathbf{x}_3 - \mathbf{x}_0]^{-1}$ 与静体积 $V_0 = \frac{1}{6}|\det\mathbf{D}_m|$。当前形变梯度 $\mathbf{F} = \mathbf{D}_s\mathbf{D}_m^{-1}$，体积比 $J = \det\mathbf{F}$，Lamé 常数由杨氏模量 $E$ 与泊松比 $\nu$ 给出：

$$\mu = \frac{E}{2(1 + \nu)}, \qquad \lambda = \frac{E\nu}{(1 + \nu)(1 - 2\nu)}$$

1. **Stable Neo-Hookean 本构（`NeohookeanModel.cpp:12,23` & `GaussSeidelNeohookeanConstraints.cpp`）**：
   令修正 Lamé 参数 $\hat{\lambda} = \mu + \lambda$，无应力参考偏移 $\gamma = 1 + \frac{\mu}{\hat{\lambda}}$（严格保证 $\mathbf{P}_{\text{NH}}(\mathbf{I}) = \mathbf{0}$ 且在 $J \le 0$ 翻转区仍保持凸性恢复力）：

$$\Psi_{\text{NH}}(\mathbf{F}) = \frac{\mu}{2}\left(\mathrm{tr}(\mathbf{F}\mathbf{F}^\top) - 3\right) + \frac{\hat{\lambda}}{2}(J - \gamma)^2, \qquad \mathbf{P}_{\text{NH}}(\mathbf{F}) = \frac{\partial\Psi_{\text{NH}}}{\partial\mathbf{F}} = \mu\mathbf{F} + \hat{\lambda}(J - \gamma)J\mathbf{F}^{-\top}$$

   在 **`FGaussSeidelMainConstraints` + `FGaussSeidelNeohookeanTetrahedralConstraints`** 路径下，对每个节点解析组装 $3\times 3$ 块对角海森矩阵 $\mathbf{H}_{ii} = c\mu\|\mathbf{g}_i\|^2\mathbf{I}_3 + c\hat{\lambda}\,\mathbf{l}\,\mathbf{l}^\top$，按图着色并发执行带超松弛因子 $\omega_{\text{SOR}} = 1.6$（`DefaultOmegaSOR`）的逐节点 Newton-SOR 迭代（步长受 `p.Chaos.Deformable.GSMaxDxRatio = 1.0` 防爆限幅），大变形软组织收敛速度显著优于一阶 XPBD。

2. **Fixed Corotated 本构与 XPBD 偏应力/静水压解耦（`NewtonCorotatedCache.cpp`, `XPBDCorotatedConstraints.cpp`）**：
   经 `Chaos::PolarDecomposition` 分解 $\mathbf{F} = \mathbf{R}\mathbf{S}$（$\mathbf{R}\in\mathrm{SO}(3)$）：

$$\Psi_{\text{CR}}(\mathbf{F}) = \mu\|\mathbf{F} - \mathbf{R}\|_F^2 + \frac{\lambda}{2}(J - 1)^2, \qquad \mathbf{P}_{\text{CR}}(\mathbf{F}) = 2\mu(\mathbf{F} - \mathbf{R}) + \lambda(J - 1)J\mathbf{F}^{-\top}$$

   在 `FXPBDCorotatedTetrahedralConstraints` 中将本构拆分为两个独立的 XPBD 约束投影（目标体积缩放 $\alpha_J$ 支持由肌肉膨胀动态调制）：
   - **偏应力约束（Deviatoric，抵抗剪切/拉伸畸变）**：

$$C_1 = \left\|\mathbf{F} - \alpha_J^{1/3}\mathbf{R}\right\|_F, \qquad \tilde{\alpha}_1 = \frac{1}{\Delta t^2\mu V_0}, \qquad \Delta\lambda_1 = \frac{-C_1 - \tilde{\alpha}_1\lambda_1}{\tilde{\alpha}_1 + \sum_{k=0}^3 w_k\|\nabla_k C_1\|^2}$$

   - **静水压体积保持约束（Hydrostatic，当 $J - \alpha_J \ge \text{Tol}$ 激活）**：

$$C_2 = J - \alpha_J, \qquad \tilde{\alpha}_2 = \frac{2}{\Delta t^2\lambda V_0}, \qquad \Delta\lambda_2 = \frac{(\alpha_J - J) - \tilde{\alpha}_2\lambda_2}{\tilde{\alpha}_2 + \sum_{k=0}^3 w_k\|\nabla_k C_2\|^2}$$

   此外，`FXPBDVolumeConstraints` 与 `FPBDTetConstraints` 亦提供直接基于四面体有符号体积 $V = \frac{1}{6}((\mathbf{p}_2 - \mathbf{p}_1)\times(\mathbf{p}_3 - \mathbf{p}_1))\cdot(\mathbf{p}_4 - \mathbf{p}_1)$ 的独立纯体积保持约束。

3. **各向异性肌纤维主动收缩与长度激活（`XPBDCorotatedFiberConstraints.h` & `MuscleActivationConstraints.h`）**：
   - **Blemker 2005 肌纤维 XPBD 约束**：沿局部纤维方向 $\mathbf{v}_{\text{fiber}}$ 定义拉伸比 $L = \|\mathbf{F}^\top \mathbf{v}_{\text{fiber}}\|$，组合被动弹性势能 $F_p^{\text{int}}(L)$ 与激活度 $\alpha_{\text{act}} \in [0, 1]$ 调制的主动收缩势能 $F_a^{\text{int}}(L)$：

$$C_3(\mathbf{F}) = \sqrt{F_p^{\text{int}}(L) + \alpha_{\text{act}} F_a^{\text{int}}(L)}, \qquad \tilde{\alpha}_3 = \frac{\lambda_{\text{OFL}}}{\sigma_{\max}\Delta t^2 V_0}$$

     源码默认生物力学常量：最佳纤维长度比 $\lambda_{\text{OFL}} = 1.4$、被动指数系数 $P_1 = 0.05, P_2 = 6.6$、峰值等长应力 $\sigma_{\max} = 3\times 10^5$。
   - **起止点肌长激活（`FMuscleActivationTetrahedralConstraints`）**：实时计算骨骼驱动的起止点距离比 $r_L = \|\mathbf{p}_{\text{ins}} - \mathbf{p}_{\text{orig}}\| / L_{\text{rest}}$，经 `LengthActivationCurves` 映射为激活度 $\alpha_{\text{act}}$，通过 `ApplyMuscleActivation` 沿纤维主轴动态缩放四面体参考矩阵 $\mathbf{D}_m^{-1}$（实现沿纤维方向主动缩短、横截面等体积隆起），再经 `ApplyInflationVolumeScale` 调节局部体积膨胀率。

4. **运动学锚定与弱附着约束（`XPBDWeakConstraints.h`, `GaussSeidelWeakConstraints.h`）**：
   运动学骨骼绑定顶点将 `InvM` 置 $0$ 直接随蒙皮插值驱动；软附着（如表皮附着肌肉、肌肉跨体耦合）使用 `FXPBDWeightedSpringConstraints`（当刚度 $> \text{SoftMaxStiffness} = 10^{14}$ 时自动切换硬 PBD 投影）或 `FGaussSeidelWeakConstraints` 将重心加权顶点组拉向目标位置并贡献对应的对角海森块。

---

## 4. 运行逻辑与执行流

### 4.1 `ChaosCloth` 子步演化与约束求解顺序

在 `FClothingSimulationSolver::Update` → `FPBDEvolution::AdvanceOneTimeStep(Dt)`（`PBDEvolution.cpp:470-718`）中，每个子步按严格序贯阶段执行，并通过图着色与 ISPC 实现桶内无锁宽向量并发：

```mermaid
flowchart TD
  C0["子步前: 蒙皮网格与碰撞体变换线性插值 (ISPC PreSubstepInterpolation)"] --> C1["1. PreIterationUpdate: 外力/重力 + 气动阻力/升力/气压 + 局部/全局阻尼 + 欧拉预测 P"]
  C1 --> C2["2. CollisionKinematicUpdate: 缓存上子步变换 MCollisionTransforms (供 CCD) 并推进碰撞体"]
  C2 --> C3["3. MConstraintInits: 清零 XPBD Lambdas + 构建 HierarchicalSpatialHash 与 GIA 自碰撞轮廓"]
  C3 --> C4["4. 迭代循环 (Iter = 0 .. MNumIterations - 1)"]
  C4 --> C4A["4a. MConstraintRules: Stretch(双程阻尼) -> Bend(屈曲) -> Area/Axial -> Tether -> SelfCollision -> AnimDrive"]
  C4A --> C4B["4b. CollisionRule / CCDCollisionRule: 胶囊/锥形胶囊/SDF/MLLevelSet 投影 + 切向库仑摩擦"]
  C4B --> C4C["4c. MPostCollisionConstraintRules: MaxDistance 与 Backstop 背挡球 (可经 SwapBackstopAnimDriveApply 调序)"]
  C4C --> C4D{"Iter 结束?"}
  C4D -- "否" --> C4A
  C4D -- "是" --> C5["5. MConstraintPostprocessings: 自穿插轮廓解缠 / 极端形变检测"]
  C5 --> C6["6. PostIterationUpdates (ISPC): V = (P - X) / Dt, X = P"]
```

### 4.2 `ChaosFlesh` Dataflow 资产构建到运行时 Deformable 求解全链路

```mermaid
sequenceDiagram
  autonumber
  participant DF as Dataflow Graph (ChaosFleshNodes)
  participant GT as Game Thread (UFleshComponent / UDeformableSolverComponent)
  participant PT as Deformable Thread (FDeformableSolver)
  participant RT as Render Thread / GPU (DIFleshDeformer / Optimus)

  DF->>GT: 烘焙 UFleshAsset (FFleshCollection: 四面体网格/纤维场/起止点/骨骼与表面重心绑定)
  GT->>GT: 骨骼动画完成 -> 更新运动学骨骼锚点与刚体碰撞体快照
  GT->>PT: FGameThreadAccess::PushInputPackage (帧号 + FDeformableDataMap)
  PT->>PT: FPhysicsThreadAccess::UpdateProxyInputPackages -> 更新运动学位置与起止点肌长激活
  loop 子步固定推进 AdvanceDt
    PT->>PT: FMuscleActivationTetrahedralConstraints::ApplyMuscleActivation (缩放 Dm^-1)
    PT->>PT: FPBDEvolution::AdvanceOneTimeStep (XPBD Corotated/Fiber 或 GaussSeidelMainConstraints Newton-SOR)
    PT->>PT: 更新弱附着约束 (GaussSeidelWeakConstraints) 与碰撞体排斥
  end
  PT->>GT: FPhysicsThreadAccess::PushOutputPackage (活跃四面体顶点位置快照)
  GT->>RT: FChaosFleshDeformerBufferManager 上传顶点位移至 GPU Buffer
  RT->>RT: DIFleshDeformer (Optimus DeformerGraph) 通过四面体重心绑定插值驱动高模表面蒙皮渲染
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖

核实自 `` `[UE5.10] Engine/Plugins/ChaosCloth/Source/ChaosCloth/ChaosCloth.Build.cs` ``、`` `ChaosFlesh/Source/ChaosFlesh/ChaosFlesh.Build.cs` `` 与 `` `ChaosFlesh/Source/ChaosFleshEngine/ChaosFleshEngine.Build.cs` ``：

| 模块 | 依赖类别 | 依赖模块列表 | 核心作用 |
| :--- | :--- | :--- | :--- |
| **`ChaosCloth`** | `PublicDependencyModuleNames` | `Core`, `CoreUObject`, `ClothingSystemRuntimeCommon`, `ClothingSystemRuntimeInterface`, `Engine`, `Chaos`, `ChaosCaching`, `Buoyancy`, `Water` | 接入骨骼网格布料抽象接口、Chaos 软体求解核、布料缓存与水体浮力阻力场 |
| **`ChaosFlesh`** | `PublicDependencyModuleNames` | `Core`, `CoreUObject`, `Chaos`, `InputCore` | 轻量纯数据层（`FFleshCollection`、`FTetrahedralCollection` 与径向四面体网格化） |
| **`ChaosFleshEngine`** | `PublicDependencyModuleNames` | `Core`, `ProceduralMeshComponent`, `DataflowCore`, `DataflowEngine`, `DataflowSimulation` | Dataflow 运行时求值与程序化网格组件接口 |
| **`ChaosFleshEngine`** | `PrivateDependencyModuleNames` | `ClothingSystemRuntimeCommon`, `ComputeFramework`, `CoreUObject`, `Chaos`, `ChaosCaching`, `ChaosFlesh`, `DataflowCore`, `DataflowEngine`, `DataflowSimulation`, `Engine`, `FieldSystemEngine`, `GeometryCollectionEngine`, `GeometryCore`, `MeshConversion`, `MeshDescription`, `NetCore`, `OptimusCore`, `Projects`, `RenderCore`, `RHI`, `Renderer`（Win64 附加 `ChaosCachingUSD`/`USD*`） | 桥接 `FDeformableSolver`、`Optimus` GPU DeformerGraph（`DIFleshDeformer`）、物理场与渲染资源 |

### 5.2 跨线程边界与模块协作契约

| 边界方向 | 上游 / 下游 | 数据载体与同步原语 | 工程契约 |
| :--- | :--- | :--- | :--- |
| **骨骼求值 WT → 布料/软体 WT** | `UAF` / `USkeletalMeshComponent` → `FClothingSimulation` / `UDeformableSolverComponent` | 运动学蒙皮顶点快照、局部空间变换矩阵、`FDeformablePackage` 队列 | 软体仿真严格以骨骼求值为 Tick 前置依赖；布料默认在参考空间（Reference Space）模拟以抑制角色高速位移带来的数值抖动 |
| **软体求解内部并发** | `FXPBDSpringConstraints` / `FGaussSeidelMainConstraints` / `TSpatialHashGridBase` → Worker Threads | `FGraphColoring` 无冲突颜色桶、`PhysicsParallelFor`、ISPC AVX2/NEON 内核、无锁 CAS 空间哈希表 | 同颜色桶内约束绝不共享动态顶点，实现零锁并行写回 `Particles.P()` |
| **刚体 Chaos ↔ 软体隔离** | 主刚体世界 `FPBDRigidsEvolutionGBF` ↔ `ChaosCloth` / `FDeformableSolver` | 单向拷贝的运动学碰撞体快照（胶囊/凸包/LevelSet/`FCollisionManagerProxy`） | 主刚体与高频软体解算互不抢锁，避免布料 8 子步拖慢刚体岛；`ChaosCloth` 额外关闭 AutoRTFM 插桩（`bDisableAutoRTFMInstrumentation = true`）以保证热循环零额外分支 |
| **软体 WT/GT → GPU RT** | `FClothingSimulationOutputData` / `FChaosFleshDeformerBufferManager` → Render Thread / DeformerGraph | 双缓冲顶点位置/法线/切线 GPU 缓冲区、`DIFleshDeformer` | Render Thread 只读当帧不可变缓冲，通过 `Optimus` DeformerGraph 与 `MLDeformer` 协同叠加到最终蒙皮网格 |

> **对标 NewRustEngine**：本模块对应本引擎 [`engine-physics`](../../modules/engine-physics.md) 软体/布料扩展路线（见 [25 Crate 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) 中对 XPBD 双程分离阻尼布料与 Stable Neo-Hookean 四面体软体的演进规划）。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 与默认值（源码核实）

| CVar 名称 | 默认值 | 定义锚点（`[UE5.10]`） | 作用说明 |
| :--- | :--- | :--- | :--- |
| `p.Chaos.PBDEvolution.UseNestedParallelFor` | `true` | `PBDEvolution.cpp:36` | 允许 `RangeFor` 内部开启嵌套并行批处理 |
| `p.Chaos.PBDEvolution.FastPositionBasedFriction` | `true` | `PBDEvolution.cpp:37` | 在碰撞投影时直接执行位置基库仑摩擦（关闭则退回独立步后摩擦程） |
| `p.Chaos.PBDEvolution.MinParallelBatchSize` | `300` | `PBDEvolution.cpp:39` | 粒子并行循环的最小分块阈值 |
| `p.Chaos.XPBDSpring.SplitDamping` | `4` (`TwoPassBefore`) | `XPBDSpringConstraints.cpp:37` | `0`: 单乘子；`4`: 双程分离先阻尼后弹性（默认，避免阻尼软化弹性） |
| `p.Chaos.XPBDSpring.ISPC` / `p.Chaos.XPBDBending.ISPC` | 启用 (`INTEL_ISPC`) | `XPBDSpringConstraints.cpp:26`, `XPBDBendingConstraints.cpp:15` | 启用拉伸/弯曲 XPBD 的 ISPC 宽向量内核 |
| `p.Chaos.XPBDBending.SplitLambdaDamping` | 可切换 | `XPBDBendingConstraints.cpp:30` | 启用二面角弯曲的双程分离阻尼 |
| `p.Chaos.SoftBodyCollision.ISPC` | 启用 (`INTEL_ISPC`) | `PBDSoftBodyCollisionConstraint.cpp:28` | 启用软体粒子碰撞检测与摩擦的 ISPC 内核 |
| `p.Chaos.Cloth.EnableBuoyancy` | `false` | `ChaosClothConstraints.cpp:61` | 启用水体插件对布料的浮力与流体阻力查询 |
| `p.Chaos.Cloth.SwapBackstopAnimDriveApply` | `false` | `ChaosClothConstraints.cpp:63` | 交换 Backstop 与 AnimDrive 顺序使 Backstop 最后强投影 |
| `p.ChaosCloth.UseLegacyEvolution` | 切换开关 | `ChaosClothingSimulation.cpp:71` | 在传统 `FPBDEvolution` 与新一代 `Softs::FEvolution` 之间切换 |
| `p.ChaosCloth.UseTimeStepSmoothing` | 启用 | `ChaosClothingSimulation.cpp:68` | 平滑突变帧间隔以防布料卡顿爆冲 |
| `p.ChaosCloth.Solver.EnableResetIfExtremeEdgeDeformation` | 启用 | `ChaosClothingSimulationSolver.cpp:94` | 边发生极端形变时自动重置回动画姿态防穿爆 |
| `p.Chaos.Deformable.XPBDBatchSize` / `XPBDBatchThreshold` | `5` / `5` | `ChaosDeformableSolver.cpp:99-100` | 四面体 XPBD Corotated 并行批大小与触发阈值 |
| `p.Chaos.Deformable.GSParallelMax` | `100` | `ChaosDeformableSolver.cpp:111` | `FGaussSeidelMainConstraints` 触发并行节点求解的最小粒子数 |
| `p.Chaos.Deformable.GSMaxDxRatio` | `1.0` | `ChaosDeformableSolver.cpp:114` | Gauss-Seidel Newton-SOR 单次迭代最大位移比例上限（防爆护栏） |

### 6.2 资产默认物理参数与编译宏

- **`UChaosClothConfig` 默认值**（`ChaosClothConfig.h:100-322`）：`MassMode = Density`（默认密度 `0.35`）、`MinPerParticleMass = 0.0001`、`CollisionThickness = 1.0 cm`、`FrictionCoefficient = 0.8`、`SelfCollisionThickness = 2.0 cm`、`DampingCoefficient = 0.01`、`Drag = {0.035, 1.0}`。
- **`FGaussSeidelMainConstraints` 默认值**（`GaussSeidelMainConstraint.h:147-149`）：`DefaultAccelerateSolverUsingSOR = true`、`DefaultOmegaSOR = 1.6`。
- **关键编译宏**：`INTEL_ISPC` + `CHAOS_SPHERICAL_ISPC_ENABLED_DEFAULT=1` + `CHAOS_POST_ITERATION_UPDATES_ISPC_ENABLED`（启用全链路 ISPC 向量内核）；`CHAOS_INCLUDE_LEVEL_1=1`；`DO_USD_CACHING`（Win64 Editor 下启用 ChaosFlesh USD 缓存）。

### 6.3 关键源码核实索引

- `` `[UE5.10] Engine/Plugins/ChaosCloth/Source/ChaosCloth/ChaosCloth.Build.cs` ``
- `` `[UE5.10] Engine/Plugins/ChaosCloth/Source/ChaosCloth/Public/ChaosCloth/ChaosClothConstraints.h` `` & `` `ChaosClothConfig.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/PBDEvolution.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/XPBDSpringConstraints.cpp` `` & `` `XPBDBendingConstraints.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/XPBDAxialSpringConstraints.h` `` & `` `XPBDLongRangeConstraints.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/PBDSphericalConstraint.h` `` & `` `Private/Chaos/PBDAnimDriveConstraint.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/VelocityField.h` `` & `` `PBDSoftBodyCollisionConstraint.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/HierarchicalSpatialHash.h` `` & `` `PBDTriangleMeshCollisions.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Private/Chaos/NeohookeanModel.cpp` `` & `` `NewtonCorotatedCache.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/XPBDCorotatedConstraints.h` `` & `` `XPBDCorotatedFiberConstraints.h` `` & `` `XPBDVolumeConstraints.h` `` & `` `XPBDWeakConstraints.h` ``
- `` `[UE5.10] Engine/Source/Runtime/Experimental/Chaos/Public/Chaos/Deformable/GaussSeidelMainConstraint.h` `` & `` `MuscleActivationConstraints.h` `` & `` `ChaosDeformableSolver.h` ``
- `` `[UE5.10] Engine/Plugins/Experimental/ChaosFlesh/Source/ChaosFlesh/Public/ChaosFlesh/FleshCollection.h` `` & `` `ChaosFleshEngine/ChaosFleshEngine.Build.cs` ``
