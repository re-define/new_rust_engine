# `ControlRig`, `MLDeformer` & `PhysicsControl` — 程序化全身 IK、神经形变蒙皮与主动布娃娃物理控制

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [UAF 核心运行时](./uaf-runtime.md) · [Chaos 物理](./chaos-physics.md) · [NRE 对标：`engine-uaf`](../../modules/engine-uaf.md) · [NRE 对标：`engine-physics`](../../modules/engine-physics.md)

---

## 1. 模块定位与核心职责

在动画求值管线的末端（核心动画图 / Motion Matching / 根扭曲之后、最终 GPU 蒙皮渲染之前），`ControlRig`（含 `RigVM`、`PBIK`、`UAFControlRig`）、`MLDeformer`（含 `NNE` / `NNERuntimeBasicCpu`）与 `PhysicsControl` 承担**程序化骨架精修、次级肌肉/布料神经形变还原、以及物理驱动主动布娃娃耦合**三大后置解算任务：

1. **`ControlRig` & `RigVM`（`[UE5.10] Engine/Plugins/Runtime/RigVM/` + `Engine/Plugins/Animation/ControlRig/` + `Experimental/FullBodyIK/` + `UAFControlRig`）**：
   - `RigVM` 是统一驱动 ControlRig、UAF 模块图与 Dataflow 的通用寄存器字节码虚拟机，支持三区内存分离与基于 `CanonicalVMHash` 的 C++ 原生化（Nativization）；
   - `ControlRig` 基于动态层级 `URigHierarchy` 与模块化拼装框架 `UModularRig`，提供解析两骨 IK（`TwoBoneIK`）、XPBD 全身逆运动学（`PBIK`）、瞄准/脊柱曲线拟合/脚部锁定等程序化 FK/IK 求解；`UAFControlRig` 将其无缝封装为 `FEvaluationVM` 的线程安全任务 `FAnimNextControlRigTask`。
2. **`MLDeformer` & `NNE`（`[UE5.10] Engine/Plugins/Animation/MLDeformer/` + `Source/Runtime/NNE/` + `Experimental/NNERuntimeBasicCpu/`）**：
   - 通过 `NNE`（Neural Network Engine）跨硬件后端接口（CPU / GPU / RDG / NPU）及轻量 ISPC CPU 运行时 `NNERuntimeBasicCpu`，在实时帧内将父相对骨骼 6D 连续旋转映射为高维蒙皮残差变形权重或 PCA 系数，通过 Optimus DeformerGraph 在 GPU 蒙皮阶段以极低带宽还原离线有限元肌肉滑动与服装褶皱。
3. **`PhysicsControl`（`[UE5.10] Engine/Plugins/Animation/PhysicsControl/`）**：
   - 为主动布娃娃（Active Ragdoll）、物理受击与肢体交互提供与质量/惯量解耦的**固有频率-阻尼比 PD 弹簧马达层**，同时支持耦合主物理世界的 `UPhysicsControlComponent` 与动画工作线程隔离求解的即时模式节点 `AnimNode_RigidBodyWithControl`（RBWC / RBAN）。

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核实自 `[UE5.10]` 本地源码）

```text
Engine/Plugins/Runtime/RigVM/Source/RigVM/
├── RigVM.Build.cs
└── Public/RigVMCore/
    ├── RigVM.h / RigVMByteCode.h                       # URigVM、FRigVMByteCode、ERigVMOpCode 指令集
    ├── RigVMMemoryStorage.h / RigVMExecuteContext.h    # 三区分离寄存器存储与扩展执行上下文
    └── RigVMNativized.h                                # C++ 原生化跳过解释器分发基类

Engine/Plugins/Animation/ControlRig/Source/ControlRig/
├── ControlRig.Build.cs
└── Public/
    ├── ControlRig.h / Rigs/RigHierarchy.h              # UControlRig (: URigVMHost)、URigHierarchy 动态层级
    ├── ModularRig.h / ModularRigModel.h / ModularRigRuleManager.h # UModularRig 模块化绑定拼装
    └── Units/Highlevel/Hierarchy/
        ├── RigUnit_TwoBoneIKSimple.h                   # 解析两骨 IK (封装 AnimationCore::SolveTwoBoneIK)
        ├── RigUnit_AimBone.h / RigUnit_FABRIK.h / RigUnit_MultiFABRIK.h / RigUnit_FitChainToCurve.h
        └── RigUnit_DistributeRotation.h / RigUnit_SpringIK.h / RigUnit_TwistBones.h

Engine/Plugins/Experimental/FullBodyIK/Source/
├── PBIK/                                               # Position-Based / XPBD 全身 IK 求解器 (主用)
│   ├── PBIK.Build.cs
│   ├── Public/Core/{PBIKSolver.h, PBIKBody.h, PBIKConstraint.h}
│   └── Private/Core/{PBIKSolver.cpp, PBIKBody.cpp, PBIKConstraint.cpp}
└── FullBodyIK/                                         # 雅可比矩阵 FBIK 求解器 (JacobianSolver)

Engine/Plugins/Experimental/UAF/UAFControlRig/Source/UAFControlRig/
├── UAFControlRig.Build.cs
└── Private/{ControlRigTrait.cpp, ControlRigTask.cpp}   # FAnimNextControlRigTask (EvaluateMutex + Evaluate_AnyThread)

Engine/Source/Runtime/NNE/Public/                       # 神经推理抽象层
└── {NNE.h, NNEModelData.h, NNERuntimeCPU.h, NNERuntimeGPU.h, NNERuntimeRDG.h, NNERuntimeNPU.h}

Engine/Plugins/Experimental/NNERuntimeBasicCpu/Source/NNERuntimeBasicCpu/
├── NNERuntimeBasicCpu.Build.cs
└── Private/{NNERuntimeBasicCpuModel.cpp, NNERuntimeBasicCpu.ispc} # 64B 对齐 .ubnne 与 ISPC 算子内核

Engine/Plugins/Animation/MLDeformer/
├── MLDeformerFramework/                                # UMLDeformerModel / Component / InputInfo (6D 编码)
├── NeuralMorphModel/                                   # Global / Local 块对角 MLP -> FExternalMorphSet
├── NearestNeighborModel/                               # NNE 预测 PCA 系数 + 邻居库 L2 检索 + FastExpM1 平滑
└── VertexDeltaModel/                                   # Shaders/Private/VertexDeltaModel.ush 直接顶点增量

Engine/Plugins/Animation/PhysicsControl/Source/PhysicsControl/
├── PhysicsControl.Build.cs
├── Public/{PhysicsControlComponent.h, AnimNode_RigidBodyWithControl.h, PhysicsControlData.h, PhysicsControlHelpers.h}
└── Private/{PhysicsControlComponentImpl.cpp, AnimNode_RigidBodyWithControl.cpp, PhysicsControlHelpers.cpp}
```

### 2.2 关键数据结构、内存分层与位布局

#### 1. `RigVM` 三区内存分离与字节码指令集（`RigVMByteCode.h:251-361`）

| 存储区 / 组件 | 作用域与生命周期 | 关键职责与优化 |
| :--- | :--- | :--- |
| **`LiteralMemoryStorage`** | 资产级全局只读常量池 | 跨所有实例共享字面量与静态曲线/偏移常量 |
| **`DefaultWorkMemoryStorage`** | CDO 模板默认内存镜像 | 实例初始化时整块 `Memcpy` 克隆模板初值 |
| **`FRigVMExtendedExecuteContext::WorkMemoryStorage`** | 每角色实例私有扁平连续寄存器块 | 运行时零堆分配、多工作线程天然无锁隔离 |
| **`FRigVMByteCode` (`ERigVMOpCode : uint8`)** | 扁平紧凑指令流 | 核心现行指令：`Execute`（统一替代旧版 `Execute_0..64_Operands`）、`Copy`、`Zero`、`JumpAbsolute/Forward/Backward[If]`、`BeginBlock`/`EndBlock`、`InvokeEntry`、`JumpToBranch`、`RunInstructions`（惰性分支求值）、`SetupTraits`、`InvokeCallable` |
| **`URigVMNativized`** | 编译期生成 C++ 子类 | 通过比对 `CanonicalVMHash` 直接调用原生编译 C++ 函数，彻底消除字节码 switch-case 分发开销 |

#### 2. `NNERuntimeBasicCpu` `.ubnne` 内存对齐与 `FPhysicsControlModifierSparseData` 位域

| 结构 | 内存 / 位域布局 | 工程作用 |
| :--- | :--- | :--- |
| **`.ubnne` 张量缓冲** (`NNERuntimeBasicCpuModel.cpp`) | 全部权重（FP32 / `uint16` 量化）、偏置与激活工作区按 **64 字节（Cache Line / AVX-512）对齐** | 消除 SIMD 跨缓存行加载惩罚，直接喂给 `NNERuntimeBasicCpu.ispc` |
| **`FPhysicsControlSparseData` / `FPhysicsControlModifierSparseData`** (`PhysicsControlData.h:137-223`) | 每个控制参数与修改器字段（`MovementType`, `CollisionType`, `GravityMultiplier`, `PhysicsBlendWeight`, `KinematicTargetSpace`, `bUpdateKinematicFromSimulation : 1`, `bEnableCCD : 1`, `bUseAccelerationDriveMode : 1` 等）均配对 **1-bit `bEnable* : 1` 稀疏覆写掩码** | 运行时可按肢体集合（`LimbData`）仅覆写局部刚度或重力倍率，保留未置位字段的既有配置 |
| **`EPhysicsControlKinematicTargetSpace`** (`uint8`) | 6 种运动学目标空间：`World`, `Component`, `OffsetInBoneSpace`, `OffsetInWorldSpace`, `OffsetInComponentSpace`, `IgnoreTarget` | 灵活切换物理与动画根空间耦合模式 |

---

## 3. 核心算法原理与数学公式

### 3.1 `ControlRig` 核心 IK 求解器数学

#### 1. `PBIK` 全身逆运动学 XPBD 位置/角约束（`PBIKBody.cpp:72-165`, `PBIKConstraint.cpp:29-241`）

`PBIK`（Position-Based IK）将人体骨架建模为由质心刚体 `FRigidBody` 与球/铰链/固定关节 `FJointConstraint` 组成的力学多体树，以多轮 Gauss-Seidel 位置投影迭代求解全身平衡、重心偏移与多端效应器（双手、双脚、骨盆、头部）协同约束：

1. **骨体质量与质心初始化**：每根刚体以其自身及所有子骨起点均值作为质心，质量为所连子骨长度之和，逆质量设安全下限 `MinMass = 0.5f`：

$$m_i = \sum_{c \in \text{Children}(i)} \|\mathbf{p}_i - \mathbf{p}_c\|_2, \qquad w_i = \frac{1}{\max\!\left(0.5,\; m_i \cdot M_{\text{mult}} \cdot U_{\text{global}}\right)}$$

2. **关节位置约束投影与 XPBD 角增量（直接实现 Müller 2020 XPBD Eq. 8）**：对连接刚体 $A, B$ 的关节锚点偏差 $\mathbf{c} = \mathbf{p}_{\text{pin},B} - \mathbf{p}_{\text{pin},A} = C\,\hat{\mathbf{n}}$，按逆质量和 $W = w_A + w_B$ 分配位移修正量 $\Delta\mathbf{p}_A = \frac{w_A}{W}\mathbf{c}$、$\Delta\mathbf{p}_B = -\frac{w_B}{W}\mathbf{c}$。在力臂 $\mathbf{r}_A, \mathbf{r}_B$ 上产生的一阶无穷小四元数旋转修正为（受刚度 $s_{\text{rot}} \in [0, 1]$、超松弛 $\omega_{\text{OR}}$ 与单步最大转角 $\phi_{\max}$ 钳制）：

$$\boldsymbol{\Omega}_i = w_i (1 - s_{\text{rot},i})\,\omega_{\text{OR}}\,\left(\mathbf{r}_i \times \Delta\mathbf{p}_i\right), \qquad \Delta\tilde{q}_i = \operatorname{clamp}_{\|\cdot\|\le\phi_{\max}}\!\left(\left(\Omega_{i,x}, \Omega_{i,y}, \Omega_{i,z}, 0\right)\right)$$

$$q_i \leftarrow \operatorname{normalize}\!\left(q_i + \frac{1}{2}\Delta\tilde{q}_i \cdot q_i\right), \qquad \mathbf{p}_i \leftarrow \mathbf{p}_i + (1 - s_{\text{pos},i})\,\omega_{\text{OR}}\,\Delta\mathbf{p}_i$$

3. **3-DOF 关节限位自动分类与压缩偏好角（`UpdateJointLimits` & `ApplyPreferredAngles`）**：
   - 将跨度小于 `LockThresholdAngle = 2.0 deg` 的受限轴视同锁死：3 轴全锁退化为固定刚体约束、2 轴锁死退化为单轴铰链对齐（`RotateToAlignAxes` 沿 $\mathbf{a}_A \times \mathbf{a}_B$ 施加力矩）、其余自由轴通过 `DecomposeRotationAngles` 分解后由 `RotateWithinLimits` 钳制至 $[\theta_{\min}, \theta_{\max}]$。
   - **肢体压缩偏好角**：当效应器距链根距离 $d_{\text{cur}} < d_{\text{init}}$ 时，计算压缩比并通过圆弧缓出（`CircularEaseOut`）施加膝/肘首选弯曲角，避免完全伸直奇异态下的关节反折：

$$p_{\text{squash}} = \operatorname{CircularEaseOut}\!\left(\frac{d_{\text{init}} - d_{\text{cur}}}{d_{\text{init}}}\right), \qquad \boldsymbol{\theta}_{\text{pref}} = p_{\text{squash}}\,\boldsymbol{\theta}_{\text{user}}$$

#### 2. 两骨解析 IK 余弦定理与平滑拉伸（`AnimationCore/Private/TwoBoneIK.cpp:71-186`）

给定根位置 $\mathbf{p}_0$、上骨长 $L_1$、下骨长 $L_2$、目标位置 $\mathbf{p}_e$（距离 $d = \|\mathbf{p}_e - \mathbf{p}_0\|_2$，单位方向 $\hat{\mathbf{d}}$）与极向量 $\mathbf{p}_{\text{pole}}$：
1. **极向量平面正交化**：剥离 $\mathbf{p}_{\text{pole}} - \mathbf{p}_0$ 沿 $\hat{\mathbf{d}}$ 的投影得单位弯曲方向 $\hat{\mathbf{b}} = \operatorname{normalize}((\mathbf{p}_{\text{pole}} - \mathbf{p}_0) - ((\mathbf{p}_{\text{pole}} - \mathbf{p}_0)\cdot\hat{\mathbf{d}})\hat{\mathbf{d}})$；
2. **软拉伸缩放**：开启 `bAllowStretching` 且触达比 $r = d / (L_1 + L_2)$ 超过 $r_{\text{start}}$ 时，在 $[r_{\text{start}}, s_{\max}]$ 内线性放大两骨长度：

$$f_{\text{scale}} = (s_{\max} - 1)\,\operatorname{clamp}\!\left(\frac{r - r_{\text{start}}}{s_{\max} - r_{\text{start}}},\; 0,\; 1\right), \qquad L_k \leftarrow L_k(1 + f_{\text{scale}})$$

3. **余弦定理闭合解析解**：当 $d < L_1 + L_2$ 时，求上骨与 $\hat{\mathbf{d}}$ 的夹角 $\alpha$ 与中间关节精确坐标：

$$\cos\alpha = \frac{L_1^2 + d^2 - L_2^2}{2 L_1 d}, \qquad \mathbf{p}_{\text{joint}} = \mathbf{p}_0 + (L_1 \cos\alpha)\,\hat{\mathbf{d}} + (L_1 \sin\alpha)\,\hat{\mathbf{b}}$$

再以 `FQuat::FindBetweenNormals` 分别将上下骨从旧朝向旋转至新朝向（单次 $O(1)$ 零迭代，无奇异抖动）。

---

### 3.2 `MLDeformer` 6D 编码、`NNERuntimeBasicCpu` 量化推理与神经变形还原

#### 1. 6D 连续旋转编码与 Z-Score 输入标准化

为规避欧拉角万向锁与四元数 $q \equiv -q$ 双倍覆盖不连续性，`UMLDeformerInputInfo::RotationToTwoVectorsAsSixFloats` 将父相对骨骼旋转四元数 $q = (x, y, z, w)$ 编码为对应旋转矩阵的前两列正交单位向量（6 个连续浮点数）：

$$\mathbf{r}_X = \begin{pmatrix} 1 - 2(y^2 + z^2) \\ 2(xy - wz) \\ 2(xz + wy) \end{pmatrix}, \qquad \mathbf{r}_Y = \begin{pmatrix} 2(xy + wz) \\ 1 - 2(x^2 + z^2) \\ 2(yz - wx) \end{pmatrix}$$

随后在 `UNeuralMorphModelInstance::FillNetworkInputs` 中按训练集均值与标准差做 Z-Score 标准化 $\hat{x}_i = (x_i - \mu_i)/\sigma_i$（`Local` 模式下曲线输入零填充至 6 个 float 与骨骼块对齐）。

#### 2. `NNERuntimeBasicCpu` 四大 ISPC SIMD 推理算子（`NNERuntimeBasicCpuModel.cpp:611-834`）

| 算子层 | 数学公式 | 性能与带宽优化机制 |
| :--- | :--- | :--- |
| **`Linear`** | $y_j = b_j + \sum_i x_i W_{ij}$ | 按输入行循环且跳过 $x_i = 0$，ISPC AVX2/AVX-512 向量化累加 |
| **`CompressedLinear`** (`uint16`) | $y_j = b_j + \sum_i \bigl((x_i s_i)\,W_{ij}^{(\text{u16})} + x_i o_i\bigr)$ | 逐输入行 `uint16` 仿射量化（存储 `WeightScales` $s_i$、`WeightOffsets` $o_i$），先将标量乘子融进 $x_i$ 再做 FMA，**显存/L2 带宽减半** |
| **`MultiLinear`** | $y_{b,j} = b_{b,j} + \sum_i x_{b,i} W_{b,i,j}$ | 专为 `NeuralMorphModel` `Local` 模式设计的 $B$ 组独立块对角小型 MLP，大幅削减参数量 |
| **`ELU` 激活** | $\sigma(z) = \begin{cases} z, & z > 0 \\ \operatorname{InvExpApprox}(-z) - 1, & z \le 0 \end{cases}$ | 采用快速倒数指数多项式近似 `FMath::InvExpApprox`，避免标量高精度 `expf` 瓶颈 |

#### 3. 三类 `UMLDeformerModel` 顶点残差重建与最近邻指数平滑

- **`NeuralMorphModel`**（主流生产模型）：网络输出 $M$ 个变形基权重，第 0 号固定为均值残差权重 $w_0 = w_{\text{model}}$，其余 $w_{k+1} = y_k \cdot w_{\text{model}}$（可选钳制至训练极值区间），在 GPU 蒙皮阶段经 `FExternalMorphSet` / Optimus DeformerGraph 叠加：

$$\Delta\mathbf{v}_i = w_0 \bar{\boldsymbol{\delta}}_i + \sum_{k=1}^{M} w_k \boldsymbol{\delta}_{k,i}$$

- **`VertexDeltaModel`**（`VertexDeltaModel.ush`）：网络输出直接映射至压缩顶点位置缓冲，GPU Compute Shader 按映射表累加 `PositionDeltaBuffer[VertexMap[v] * 3] * Weight`。
- **`NearestNeighborModel`**：NNE 先预测低维 PCA 残差系数 $\mathbf{c}$，再对各身体分片检索离线邻居库中平方 L2 距离最小的细节形态 $n^* = \arg\min_n \|\mathbf{c} - \mathbf{c}_n\|_2^2$；为消除帧间邻居切换跳变，应用帧率无关指数衰减平滑（基准步长 $\Delta_0 = 1/30\text{ s}$，`FastExpM1` 为三次泰勒近似）：

$$w_t = (1 - \alpha_{\text{decay}})\,w_{\text{new}} + \alpha_{\text{decay}}\,w_{t-1}, \qquad \alpha_{\text{decay}} = \frac{\operatorname{FastExpM1}\!\left(\max\!\left((f_{\text{decay}} - 1)\Delta t + \Delta_0,\; 0\right)\right)}{\operatorname{FastExpM1}(\Delta_0)}$$

---

### 3.3 `PhysicsControl` 固有频率-阻尼比 PD 弹簧马达与速度前馈

在 `PhysicsControlHelpers.h:45-101` 中，UE 5.10 将难以跨刚体质量泛化的原始劲度/阻尼系数重新参数化为物理直觉清晰的**固有频率（`Strength` $S \ge 0$，单位 Hz）**、**无量纲阻尼比（`DampingRatio` $\zeta$）**与附加阻尼 $c_{\text{extra}}$：

$$\omega = 2\pi S, \qquad k_p = \omega^2, \qquad k_d = c_{\text{extra}} + 2\zeta\omega$$

- $\zeta = 1$ 对应临界阻尼（最快无过冲收敛），$\zeta < 1$ 呈欠阻尼弹性震荡，$\zeta > 1$ 呈过阻尼粘滞追踪；
- 双向可逆换算（`ConvertSpringToStrengthParams`）允许从旧 `FConstraintProfileProperties` 自动提取 $S = \sqrt{k_p}/(2\pi)$ 并优先将阻尼归入 $\zeta \le 1$，超出部分归入 $c_{\text{extra}}$。
- **质量无关加速度驱动与动画速度前馈**：参数写入 Chaos 6-DOF `FConstraintInstance`（角向采用 `EAngularDriveMode::SLERP`），默认开启 **`bUseAccelerationDriveMode = true`**，使底层 Chaos XPBD 关节求解器按刚体广义有效质量/惯量自动缩放（等效 $m_{\text{scale}} = 1/w$），驱动力矩/加速度与动画前馈速度 $\boldsymbol{\omega}_{\text{target}} = \log(q_t q_{t-1}^{-1})/\Delta t$、$\mathbf{v}_{\text{target}} = (\mathbf{p}_t - \mathbf{p}_{t-1})/\Delta t$ 耦合为：

$$\boldsymbol{\alpha}_{\text{ang}} = k_p\,\Delta\boldsymbol{\theta} - k_d\!\left(\boldsymbol{\omega} - \beta_v \boldsymbol{\omega}_{\text{target}}\right), \qquad \mathbf{a}_{\text{lin}} = k_{p,\text{lin}}\,\Delta\mathbf{x} - k_{d,\text{lin}}\!\left(\mathbf{v} - \beta_v \mathbf{v}_{\text{target}}\right)$$

其中 $\beta_v = \text{TargetVelocityMultiplier}$ 消除高速挥动动作时的相位延迟。
- **两种控制空间**：`WorldSpace` 控制将刚体直接锚定至世界空间动画目标（赋予角色抗外力站立平衡与受击复位感）；`ParentSpace` 控制将子骨相对父骨姿态驱动至目标局部变换（模拟肌肉发力保持肢体弯曲形状，即使全身腾空倒地仍维持肌肉张力）。

---

## 4. 运行逻辑与执行流

### 4.1 动画末端后处理全景管线（`UAFControlRig → PhysicsControl → MLDeformer → GPU Skinning`）

```mermaid
flowchart TD
    IN["上游姿态输入: UAF EvaluationVM 栈顶 FLODPose (来自 PoseSearch / Warping / DeadBlending)"] --> CR_LOCK["FAnimNextControlRigTask: 加锁 ControlRig->GetEvaluateMutex()"]
    CR_LOCK --> CR_MAP["检查 LOD / SerialNumber -> 映射 FLODPose 至 URigHierarchy & FMeshAttributeContainer"]
    CR_MAP --> CR_EXEC["ControlRig->Evaluate_AnyThread() (RigVM 字节码或 Nativized C++: TwoBoneIK / PBIK / FootLock)"]
    CR_EXEC --> PC_DEC{"物理驱动模式?"}
    PC_DEC -- "即时模式 (RBWC / WT)" --> RBWC["AnimNode_RigidBodyWithControl: WT 隔离 FImmediatePhysicsSimulation"]
    PC_DEC -- "世界耦合 (UPhysicsControlComponent)" --> PCC["更新 FConstraintInstance SLERP/Linear PD 目标 + 速度前馈 -> PushPhysicsState 至 Chaos PT"]
    RBWC --> MLD["UMLDeformerComponent (WT / Post-Anim): 提取父相对 6D 骨骼旋转 -> Z-Score 标准化"]
    PCC --> MLD
    MLD --> NNE["NNE / NNERuntimeBasicCpu (64B 对齐 .ubnne + ISPC Linear/CompressedLinear/MultiLinear/ELU)"]
    NNE --> OUT_RT["输出 FExternalMorphSetWeights + 最终骨骼矩阵 -> Render Thread"]
    OUT_RT --> GPU["Optimus DeformerGraph / GPU Skinning: 线性基叠加 / VertexDelta + LBS/DQS 蒙皮"]
```

### 4.2 `UControlRig` 四类图执行相位状态机

```mermaid
stateDiagram-v2
    [*] --> PrepareForExecution: Construction Event (动态增删骨骼、控制器与 ModularRig 拼装)
    PrepareForExecution --> ForwardsSolve: FRigUnit_BeginExecution (运行时前向 IK/FK/PBIK 求解)
    ForwardsSolve --> ForwardsSolve: 每帧 Evaluate_AnyThread()
    PrepareForExecution --> BackwardsSolve: 烘焙与编辑期从骨骼动画反推控制器曲线
    BackwardsSolve --> InvertInputPose: 叠加层反演 (Additive Control Rig 反算)
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖表（核实自 `[UE5.10]`）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames`（Runtime） | 编辑器依赖 |
| :--- | :--- | :--- | :--- |
| **`RigVM`** | `AnimGraphRuntime`, `AnimationCore`, `Core`, `CoreUObject`, `DeveloperSettings`, `Engine`, `Projects`, `TraceLog`, `RewindDebuggerRuntimeInterface` | *(核心全在 Public)* | `UnrealEd`, `BlueprintGraph`, `StructUtilsEditor`, `AssetTools` |
| **`ControlRig`** | `AnimationCore`, `LevelSequence`, `RigVM`, `RHI`, `Constraints` | `Core`, `CoreUObject`, `Engine`, `AnimGraphRuntime`, `MovieScene`, `MovieSceneTracks`, `PropertyPath`, `TimeManagement`, `DeveloperSettings`, `SlateCore` | `RigVMDeveloper`, `AnimGraph`, `EditorFramework`, `UnrealEd`, `BlueprintGraph`, `PropertyEditor` |
| **`PBIK`** | `Core`, `RigVM`, `ControlRig` | `CoreUObject` | `ControlRigDeveloper`, `ControlRigEditor`, `RigVMDeveloper`, `UnrealEd`, `AssetTools` |
| **`UAFControlRig`** | `CoreUObject`, `Engine`, `Core`, `ControlRig`, `RigVM`, `UAF`, `UAFAnimGraph`, `UAFAnimNode` | `AnimationCore` | `ControlRigDeveloper`, `WorkspaceEditor`, `Slate`, `UAFUncookedOnly`, `RigVMDeveloper` |
| **`MLDeformerFramework`** | `Core` | `CoreUObject`, `Engine`, `RenderCore`, `RHI`, `GeometryCache`, `OptimusCore`, `ComputeFramework`, `Projects`, `MeshDescription`, `SkeletalMeshDescription` | *(独立 Editor 模块)* |
| **`NeuralMorphModel`** | `Core` | `ComputeFramework`, `CoreUObject`, `Engine`, `GeometryCache`, `OptimusCore`, `Projects`, `RenderCore`, `RHI`, `MLDeformerFramework`, `NNE`, `NNERuntimeBasicCpu` | *(独立 Editor 模块)* |
| **`NNERuntimeBasicCpu`** | `Core`, `Engine`, `NNE` | `CoreUObject` | *(无)* |
| **`PhysicsControl`** | `Core` | `AnimationCore`, `AnimGraphRuntime`, `Core`, `CoreUObject`, `Engine` | *(独立 Editor 模块)* |

### 5.2 跨线程边界与安全护栏

| 同步边界 | 机制与同步原语 | 工程约束 |
| :--- | :--- | :--- |
| **`UAF` WT ↔ `ControlRig`** | `UE::TScopeLock LockRig(ControlRig->GetEvaluateMutex())` + 私有 `WorkMemoryStorage` | 多角色 `UControlRig` 实例在 WT 完全并发执行；同实例跨事件访问由 `EvaluateMutex` 防止重入污染 `URigHierarchy` |
| **GT/WT ↔ `PhysicsControl` ↔ Chaos PT** | 世界模式经 `FConstraintInstance` 代理走 Chaos `PushPhysicsState` 单向入队至 PT；即时模式 `AnimNode_RigidBodyWithControl` 在 WT 内自持独立 `FImmediatePhysicsSimulation` | 世界模式可与场景刚体双向碰撞，但受限于 PT 固定步长与 2-step 滞后；即时模式零主物理世界锁竞争，适合衣摆/肢体二级物理与高性能受击反应 |
| **WT (`MLDeformer` NNE) → RT/GPU (`Optimus` / RDG)** | WT 运行纯 CPU ISPC `NNERuntimeBasicCpu` 推理产出标量权重 `FExternalMorphSetWeights`（或走 `INNERuntimeRDG` 直接派发 RDG Compute Pass），帧末提交不可变权重快照给 RT | RT 仅只读消费权重缓冲与 GPU 压缩 `FMorphTargetVertexInfoBuffers`，与 ChaosCloth/ChaosFlesh 顶点缓冲在 DeformerGraph 内零回读协同叠加 |

### 5.3 `NewRustEngine` 对应模块对照

对应本引擎的 [`engine-uaf`](../../modules/engine-uaf.md) 与 [`engine-physics`](../../modules/engine-physics.md)：
- **ControlRig / IK 对照**：`engine-uaf` 的 `src/full_body_ik.rs`（`FullBodyRig`）已实现 8 轮骨盆/脊柱误差分担 + 两连杆解析四肢 IK + LWC 脚部锚点锁定 `plant_feet`，但尚未引入通用的可编译字节码 VM（类似 `RigVM`）、通用 XPBD 多体全身约束器 `PBIK` 及模块化绑定 `UModularRig`；
- **MLDeformer & PhysicsControl 对照**：本引擎当前在 `engine-uaf` 与 `engine-physics` 中尚无 NNE 神经蒙皮推理（6D 旋转 + 量化 MLP + GPU Morph Target Deformer）以及按频率-阻尼比参数化的 `PhysicsControl` 主动布娃娃约束层（详见 [25 模块差距与路线图](../05-engine-gap-analysis-and-roadmap.md)）。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 关键 CVar 与默认值（源码核实）

| CVar 名称 | 默认值 | 源码位置（`[UE5.10]`） | 作用说明 |
| :--- | :--- | :--- | :--- |
| `ControlRig.DisableExecutionInAnimNode` | `0` | `ControlRig/Private/AnimNode_ControlRigBase.cpp:34` | 非零时跳过 AnimBP 节点内所有 ControlRig 求值（性能定位基准） |
| `ControlRig.DisableExecutionInAnimNext` | `0` | `UAFControlRig/Private/ControlRigTask.cpp:22` | 非零时跳过 UAF Trait 内的 ControlRig 任务执行 |
| `ControlRig.Overrides` | `false` | `ControlRig/Private/ControlRigOverride.cpp:99` | 启用 ControlRig 参数覆写机制 |
| `a.AnimNode.ControlRig.Debug` | `0` | `ControlRig/Private/AnimNode_ControlRigBase.cpp:30` | 开启 ControlRig 动画节点调试绘制 |
| `p.RigidBodyNodeWithControl` | `1` | `PhysicsControl/Private/AnimNode_RigidBodyWithControl.cpp:63` | 全局开关 RBWC 节点（设 `0` 在低端平台零分配零开销关闭） |
| `p.RigidBodyNodeWithControl.EnableSimulation` | `1` | `PhysicsControl/Private/AnimNode_RigidBodyWithControl.cpp:64` | 运行时暂停/恢复 RBWC 模拟（保留初始化刚体与约束） |
| `p.RigidBodyWithControlLODThreshold` | `-1`（无覆写） | `PhysicsControl/Private/AnimNode_RigidBodyWithControl.cpp:66` | 全局覆写 RBWC 允许运行的最高骨架 LOD 阈值 |
| `p.RigidBodyNodeWithControl.MaxSubSteps` | （子步上限） | `PhysicsControl/Private/AnimNode_RigidBodyWithControl.cpp:72` | 限制单帧 RBWC 即时物理求解的最大子步数 |
| `p.RigidBodyNodeWithControl.IncludeClothColliders` | （布尔开关） | `PhysicsControl/Private/AnimNode_RigidBodyWithControl.cpp:78` | 将布料碰撞体作为运动学刚体纳入即时物理模拟 |

### 6.2 关键编译宏与工程常量

- **`NNE_RUNTIME_BASIC_ENABLE_ISPC`**：启用 `NNERuntimeBasicCpu.ispc` SIMD 向量化矩阵乘/量化乘/激活核；`.ubnne` 张量缓冲强制 **64 字节对齐**。
- **`PBIK` 核心常量**：`FRigidBody::MinMass = 0.5f`、`FJointConstraint::LockThresholdAngle = 2.0f` deg。
- **`NearestNeighborModel` 平滑基准**：帧率无关衰减参考间隔 $\Delta_0 = 1/30\text{ s}$。

### 6.3 源码核实索引

- `[UE5.10] Engine/Plugins/Runtime/RigVM/Source/RigVM/Public/RigVMCore/{RigVMByteCode.h, RigVMMemoryStorage.h, RigVMNativized.h}`
- `[UE5.10] Engine/Plugins/Animation/ControlRig/Source/ControlRig/Public/{ControlRig.h, ModularRig.h, Units/Highlevel/Hierarchy/RigUnit_TwoBoneIKSimple.h}`
- `[UE5.10] Engine/Source/Runtime/AnimationCore/Private/TwoBoneIK.cpp`（L9-186）
- `[UE5.10] Engine/Plugins/Experimental/FullBodyIK/Source/PBIK/Private/Core/{PBIKBody.cpp, PBIKConstraint.cpp, PBIKSolver.cpp}`
- `[UE5.10] Engine/Plugins/Experimental/UAF/UAFControlRig/Source/UAFControlRig/Private/ControlRigTask.cpp`（L22-150）
- `[UE5.10] Engine/Source/Runtime/NNE/Public/{NNERuntimeCPU.h, NNERuntimeGPU.h, NNERuntimeRDG.h, NNERuntimeNPU.h}`
- `[UE5.10] Engine/Plugins/Experimental/NNERuntimeBasicCpu/Source/NNERuntimeBasicCpu/Private/NNERuntimeBasicCpuModel.cpp`（L611-834）
- `[UE5.10] Engine/Plugins/Animation/MLDeformer/{MLDeformerFramework, NeuralMorphModel, NearestNeighborModel, VertexDeltaModel}`
- `[UE5.10] Engine/Plugins/Animation/PhysicsControl/Source/PhysicsControl/Public/{PhysicsControlData.h, PhysicsControlHelpers.h}` & `Private/AnimNode_RigidBodyWithControl.cpp`
