# `engine-uaf` 模块深度架构文档

## 1. 模块定位与核心职责

`engine-uaf` 是 `NewRustEngine` 的**统一动画框架层（Unified Animation Framework Layer，对标 UE6 UAF / AnimNext）**，以"共享不可变资产图 + Actor 局部状态 + 线程局部只读字节码虚拟机"三层分离为核心架构，承担全部骨骼动画、运动匹配、状态机/状态树、模块化调度与全身逆运动学计算：

1. **抽象骨架解耦（`abstract_skeleton`）**：通过语义标签集合（`AbstractSkeletonLabelCollection`）、层级命名集合（`AbstractSkeletonSetCollection`）、多 LOD 烘焙属性模式（`AttributeSchema` / `TypedSetSchema`）、骨架无关混合遮罩（`AbstractBlendMask`）与 `BoneSpace`（局部/网格旋转空间转换），让动画图、MotionBank 与混合遮罩跨骨架复用。
2. **UAF 模块事件调度与作用域变量（`module`）**：建模 `ExecuteBindings_GT` / `Initialize` / `ExecuteBindings_WT` / 用户事件（`PrePhysics`/`PostPhysics` 等）线性化编译、`ModuleVariableContainer` 三缓冲区隔离（`proxy_snapshot` $\rightarrow$ `working` $\rightarrow$ `published`）、生命周期 `TraitEvent` 与跨 Actor 拓扑波次调度（`schedule_module_waves`）。
3. **多通道 Motion Matching 与混合空间检索（`motion_bank`）**：支持可配置多通道特征提取（轨迹、双脚历史、6D 骨骼旋转、骨骼链位置、运行时浮点/布尔变量、相位、速率）、通道共享方差归一化、以及每数据库可选的精确分支定界索引（`PcaKdTree` / `VpTree` / `BruteForce`）、中断策略、跃迁封锁窗口、代价修正器与事件标签查询。
4. **可编译求值图、StateTree / Chooser / ProxyPlayer 与字节码 VM（`program`）**：将声明式 JSON 动画图（含可复用 `Subgraph` 模板展开）编译为密集字节码表；严格分离 `Update`（确定性单次推进时钟、状态树、同步组与 `AnimationNotify`）与 `Evaluate`（线程局部 `EvaluationVm` 无副作用执行栈式混合、按需捕获过渡与动态 `BlendStack` 子图）。
5. **速度连续惯性化、运动扭曲、全身接触 IK 与群体降频 LOD（`traits` / `warping` / `traversal` / `full_body_ik` / `history`）**：涵盖三次 Hermite 惯性混合、指数衰减 Dead Blending、`SkewWarp` 与三段翻越根扭曲、两骨解析腿部 IK、8 轮骨盆/脊柱+四肢精确两连杆接触 IK、LWC 脚部锚点锁定、祖先闭包骨骼 LOD（`JointPlan`）以及黄金比例错峰降频（`PoseCadence`）。

---

## 2. 代码架构与真实文件布局

`crates/engine-uaf` 当前重构后的完整文件布局如下（所有链接均经磁盘核实）：

| 文件 / 子模块路径 | 核心职责与关键类型 |
| :--- | :--- |
| [Cargo.toml](../../crates/engine-uaf/Cargo.toml) | Crate 清单：生产依赖仅含 `anyhow`、`engine-assets`、`engine-core`、`engine-jobs`、`glam`、`serde`、`serde_json`；`engine-mover` 与 `engine-physics` 仅存在于 `[dev-dependencies]` |
| [src/lib.rs](../../crates/engine-uaf/src/lib.rs) | 公共门面导出（含 `UafActivationConfig`）及公共数学辅助（`smoothstep`、`shortest_yaw_delta`） |
| [src/activation.rs](../../crates/engine-uaf/src/activation.rs) | 模块自治动画激活策略：`UafActivationConfig`（`active: 128..144 m` 迟滞环与 `reduced_rate_m: 64 m` 远景降频阈值），彻底脱离 `World::stream` 决策 |
| **抽象骨架子系统** | [src/abstract_skeleton.rs](../../crates/engine-uaf/src/abstract_skeleton.rs)（门面） |
| ├── [collections.rs](../../crates/engine-uaf/src/abstract_skeleton/collections.rs) | 128 位 FNV-1a `LabelGuid` / `SetGuid`、`AttributeType`、`AbstractSkeletonLabelCollection`、`AbstractSkeletonSetCollection` |
| ├── [bindings.rs](../../crates/engine-uaf/src/abstract_skeleton/bindings.rs) | `TranslationRetargetMode`、`AbstractSkeletonLabelBinding`、`AbstractSkeletonSetBinding`、`STANDARD_BONE_LABELS`、`create_default_bindings` |
| ├── [schema.rs](../../crates/engine-uaf/src/abstract_skeleton/schema.rs) | 多 LOD 烘焙表：`AttributeSchema`、`NamedSetSchema`、`TypedSetSchema`、`AttributeSetIndex`、`AttributeBindingIndex` |
| ├── [blend.rs](../../crates/engine-uaf/src/abstract_skeleton/blend.rs) | `AbstractBlendMask`、`WeightValueBundle`、`NamedSetWeight`、`BlendProfileType`（`TimeFactor` / `WeightFactor`） |
| ├── [space.rs](../../crates/engine-uaf/src/abstract_skeleton/space.rs) | `BlendRotationSpace`（`Local` / `MeshSpace`）与 `BoneSpace` 无状态局部 $\leftrightarrow$ 网格旋转转换 |
| └── [tests.rs](../../crates/engine-uaf/src/abstract_skeleton/tests.rs) | 跨骨架映射、多 LOD 重定向、网格空间往返精度与抽象遮罩单元测试 |
| **UAF 模块调度子系统** | [src/module.rs](../../crates/engine-uaf/src/module.rs)（门面） |
| ├── [definition.rs](../../crates/engine-uaf/src/module/definition.rs) | `UafModule`、`UafModuleSpec`、`UserEventSpec`、`CompiledModuleEvent`、优先级 Kahn 事件线性化与 `default_character()` |
| ├── [events.rs](../../crates/engine-uaf/src/module/events.rs) | `ScriptEventPhase`、`TickGroup`、`TaskRunLocation`、`SystemDependency`、`EventDependencyOrdering`、`ModuleEventKind`、`TraitEvent`、`ModuleActionEvent` |
| ├── [instance.rs](../../crates/engine-uaf/src/module/instance.rs) | Per-actor `UafModuleInstance`、`ModuleEventTickFunction`、`ModuleTaskContext`、`CrossModuleDependency`、`end_tick` 与主线程动作刷新 |
| ├── [variables.rs](../../crates/engine-uaf/src/module/variables.rs) | `VariableScope`（`Input`/`Internal`/`Output`）、`ModuleVariableLayout`、`ModuleVariableContainer` 三缓冲隔离与 `publish_outputs` |
| ├── [waves.rs](../../crates/engine-uaf/src/module/waves.rs) | 跨 Actor 拓扑波次调度器 `schedule_module_waves` 与 `ScheduledModuleEvent` |
| └── [tests.rs](../../crates/engine-uaf/src/module/tests.rs) | 模块编译线性化、初始化暂停、波次依赖/环检测与事件动作测试 |
| **运动库与 Pose Search 子系统** | [src/motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs)（`MotionBank`、`SkeletonBankBinding`、`BoneMask`、`MirrorBoneTable`、`MotionPose`） |
| ├── [library.rs](../../crates/engine-uaf/src/motion_bank/library.rs) | `bank.json` / `poses.bin` 解析、跨命名空间库链接与抽象骨架重定向导入 |
| ├── [lod.rs](../../crates/engine-uaf/src/motion_bank/lod.rs) | 祖先闭包骨骼 LOD 计划 `JointPlan`（`set_required_joints` / `with_required_joints`） |
| ├── [search.rs](../../crates/engine-uaf/src/motion_bank/search.rs) + [validation.rs](../../crates/engine-uaf/src/motion_bank/search/validation.rs) | 离线 24D $\rightarrow$ 6D `PcaKdTree`、`SearchHit`、`KdQueryFilter` 与导入期正交性/包围盒守恒校验 |
| └── [pose_search.rs](../../crates/engine-uaf/src/motion_bank/pose_search.rs) + [features.rs](../../crates/engine-uaf/src/motion_bank/pose_search/features.rs) + [database.rs](../../crates/engine-uaf/src/motion_bank/pose_search/database.rs) + [index.rs](../../crates/engine-uaf/src/motion_bank/pose_search/index.rs) | 可配置 Pose Search：`PoseQuery`、`PoseSearchInterruptMode`、多通道特征 `Schema`、数据库注释（`BlockTransition` / `CostModifier` / `EventTag`）、`PcaKdTreeIndex` 与 `VpTreeIndex` |
| **图程序与求值虚拟机子系统** | [src/program.rs](../../crates/engine-uaf/src/program.rs)（`EvaluationGraph`、`Op`、`UpdateStats`、`EvaluationStats`） |
| ├── [compiler.rs](../../crates/engine-uaf/src/program/compiler.rs) + [spec.rs](../../crates/engine-uaf/src/program/compiler/spec.rs) + [node.rs](../../crates/engine-uaf/src/program/compiler/node.rs) + [link.rs](../../crates/engine-uaf/src/program/compiler/link.rs) | 拆分后的图编译器：`Subgraph` 模板展开、JSON 定义 Schema、`GraphBuilder` 节点降级、遮罩烘焙、显式 DFS 拓扑排序与共享节点缓存槽分配 |
| ├── [vm.rs](../../crates/engine-uaf/src/program/vm.rs) + [walk.rs](../../crates/engine-uaf/src/program/walk.rs) + [update.rs](../../crates/engine-uaf/src/program/update.rs) | 活跃边权重快照 `Walk` / `NodeSet`、`EvaluationGraph::update` 与线程局部字节码虚拟机 `EvaluationVm` / `BlendCtx` |
| ├── [machine.rs](../../crates/engine-uaf/src/program/machine.rs) + [condition.rs](../../crates/engine-uaf/src/program/machine/condition.rs) | 层级 StateTree / StateMachine（进入条件、子状态选择、任务、重入计时、16 种 UE6 条件） |
| ├── [slot.rs](../../crates/engine-uaf/src/program/slot.rs) + [branch.rs](../../crates/engine-uaf/src/program/branch.rs) + [dynamic.rs](../../crates/engine-uaf/src/program/dynamic.rs) | `Slot`、多列 `Chooser`、`ProxyPlayer` / `ProxyTable`、通用分支路由 `Route` 与动态 `BlendStack` 子图 |
| ├── [transition.rs](../../crates/engine-uaf/src/program/transition.rs) + [blend.rs](../../crates/engine-uaf/src/program/blend.rs) | 按需源姿态捕获（`BlendMethod::{Live, Freeze, Inertial, DeadBlend}`）与 `BlendCurve` / 按骨骼时间/权重配置 `Profile` |
| ├── [timeline.rs](../../crates/engine-uaf/src/program/timeline.rs) + [values.rs](../../crates/engine-uaf/src/program/values.rs) + [parameters.rs](../../crates/engine-uaf/src/program/parameters.rs) | 同步组标记分段线性映射、`AnimationNotify` 投递、类型化曲线通道 `PoseValues` 与图参数/脉冲 `GraphInputs` |
| ├── [mover.rs](../../crates/engine-uaf/src/program/mover.rs) + [simulation.rs](../../crates/engine-uaf/src/program/simulation.rs) + [operation.rs](../../crates/engine-uaf/src/program/operation.rs) + [interfaces.rs](../../crates/engine-uaf/src/program/interfaces.rs) + [registry.rs](../../crates/engine-uaf/src/program/registry.rs) | `MotionBank` 实现 `MotionProgram`、固定步长所有者 `SimulationState`（`GraphDrive`）、扩展 `AnimOp` / `AnimationTrait` / `PoseTrait` / `StateTreeTask` 与 `TraitRegistry` |
| └── [tests.rs](../../crates/engine-uaf/src/program/tests.rs) + `program/tests/{dynamic,interfaces,link,lod,machine,playback,search,simulation,uaf_ue6,values}.rs` | 10 个专项测试子模块覆盖图程序全特性 |
| **动作状态机、历史、扭曲与 IK** | |
| ├── [src/graph.rs](../../crates/engine-uaf/src/graph.rs) + [state.rs](../../crates/engine-uaf/src/graph/state.rs) + [clip.rs](../../crates/engine-uaf/src/graph/clip.rs) + [tests.rs](../../crates/engine-uaf/src/graph/tests.rs) | 拆分后的 `AnimationGraph` / `GraphPlayer`、开放 `AnimState`（11 种内置 + 驻留自定义状态）与相位采样 `Clip` |
| ├── [src/history.rs](../../crates/engine-uaf/src/history.rs) | 可配置环形姿态与曲线历史 `PoseHistory`（`Disabled`/`Feet`/`Full`，`Evaluated`/`PostIk`/`Published`） |
| ├── [src/traversal.rs](../../crates/engine-uaf/src/traversal.rs) | `AnimationGraph` 实现 `TraversalMotion`：选曲代价、三段根运动扭曲与接触窗权重 |
| ├── [src/warping.rs](../../crates/engine-uaf/src/warping.rs) | `MotionWarpingTrait`、`WarpTarget`、`WarpWindow` 与 `WarpMode::SkewWarp` |
| ├── [src/full_body_ik.rs](../../crates/engine-uaf/src/full_body_ik.rs) | `FullBodyRig`：8 轮骨盆+脊柱误差分担、两连杆解析四肢 IK 与 LWC 脚部锚点锁定 `plant_feet` |
| ├── [src/traits.rs](../../crates/engine-uaf/src/traits.rs) + [matching.rs](../../crates/engine-uaf/src/traits/matching.rs) + [modifiers.rs](../../crates/engine-uaf/src/traits/modifiers.rs) + [presentation.rs](../../crates/engine-uaf/src/traits/presentation.rs) + [tests.rs](../../crates/engine-uaf/src/traits/tests.rs) | `UafInstance`、`TraitStack`、`MotionMatchingTrait`、`InertializationTrait`、`FootIkTrait`、`UpperBodyOverlayTrait`、`PoseCadence` 与并行 `evaluate_pose_jobs` |
| **跨模块集成测试** | [tests/traversal.rs](../../crates/engine-uaf/tests/traversal.rs)、[tests/traversal/fixed_step.rs](../../crates/engine-uaf/tests/traversal/fixed_step.rs)、[tests/support/motion.rs](../../crates/engine-uaf/tests/support/motion.rs) |

---

## 3. 核心算法原理与数学公式

### 3.1 抽象骨架解耦、平移重定向与旋转空间变换

#### 3.1.1 语义 GUID、集合层级与骨骼平移重定向

`AbstractSkeletonLabelCollection` 与 `AbstractSkeletonSetCollection` 使用域分离的 128 位 FNV-1a 为标签（前缀 `"uaf.label:"`）和集合（前缀 `"uaf.set:"`）生成确定性 `LabelGuid` / `SetGuid`（零值映射为 `1`）。集合树严格维持父先于子的拓扑顺序，支持 `AbstractBlendMask` 在烘焙至 `AttributeSchema` 时由父集合向未覆写子集合传递权重；跨骨架映射（`AbstractSkeletonLabelBinding::map_bones_from`）先按精确骨骼名匹配，失败后自动回退至共享 `LabelGuid` 完成跨命名规范（Kimodo-SOMA / Mixamo / UE Mannequin 等）无损绑定。

`TranslationRetargetMode::apply`（[abstract_skeleton/bindings.rs](../../crates/engine-uaf/src/abstract_skeleton/bindings.rs)）给定动画作者平移 $\mathbf{t}_a$、源绑定平移 $\mathbf{t}_s$ 与目标绑定平移 $\mathbf{t}_t$：

$$\mathbf{t}_{\text{out}} = \begin{cases} \mathbf{t}_a, & \texttt{Animation} \\[4pt] \mathbf{t}_t, & \texttt{Skeleton} \\[4pt] \mathbf{t}_a \cdot \dfrac{\|\mathbf{t}_t\|_2}{\|\mathbf{t}_s\|_2}, & \texttt{AnimationScaled}\;\;(\|\mathbf{t}_s\|_2 > 10^{-5}) \\[6pt] \mathbf{t}_t + (\mathbf{t}_a - \mathbf{t}_s), & \texttt{AnimationRelative} \\[4pt] \bigl(\mathbf{q}_{\text{arc}}(\hat{\mathbf{t}}_s, \hat{\mathbf{t}}_t)\,\mathbf{t}_a\bigr)\cdot \dfrac{\|\mathbf{t}_t\|_2}{\|\mathbf{t}_s\|_2}, & \texttt{OrientAndScale}\;\;(\|\mathbf{t}_s\|_2, \|\mathbf{t}_t\|_2 > 10^{-5}) \end{cases}$$

#### 3.1.2 网格空间旋转混合（`BoneSpace`）与混合配置文件（`Profile`）

在局部空间对上半身做分层叠加混合时，父级脊柱旋转的扭转误差会沿链条泄漏。当混合节点启用 `BlendRotationSpace::MeshSpace`（非叠加模式）时，[space.rs](../../crates/engine-uaf/src/abstract_skeleton/space.rs) 利用拓扑有序父索引（$p(i) < i$）先正向提升至网格旋转空间执行球面插值，再逆向还原至父局部空间：

$$\mathbf{q}_i^{\text{mesh}} = \mathrm{normalize}\!\left(\mathbf{q}_{p(i)}^{\text{mesh}} \otimes \mathbf{q}_i^{\text{local}}\right), \qquad \mathbf{q}_i^{\text{blend,mesh}} = \mathrm{slerp}\!\left(\mathbf{q}_{i,A}^{\text{mesh}},\; \mathbf{q}_{i,B}^{\text{mesh}},\; \alpha_i\right)$$

$$\mathbf{q}_i^{\text{blend,local}} = \mathrm{normalize}\!\left(\bigl(\mathbf{q}_{p(i)}^{\text{blend,mesh}}\bigr)^* \otimes \mathbf{q}_i^{\text{blend,mesh}}\right)$$

逐骨骼混合曲线 `Profile::alpha` 支持两种 UE6 `BlendProfileType`（记入/出归一化时间为 $\tau_{\text{in}}, \tau_{\text{out}}$，骨骼因子为 $f_i > 0$，缓动曲线为 $C(\cdot)$）：

$$\alpha_i = \begin{cases} C\!\left(\dfrac{\tau_{\text{in}}}{f_i}\right)\!\cdot\!\left(1 - C\!\left(\dfrac{\tau_{\text{out}}}{f_i}\right)\right), & \texttt{TimeFactor} \\[8pt] \mathrm{clamp}\!\bigl(C(\tau_{\text{in}}) f_i,\, 0,\, 1\bigr)\!\cdot\!\Bigl(1 - \mathrm{clamp}\!\bigl(C(\tau_{\text{out}}) f_i,\, 0,\, 1\bigr)\Bigr), & \texttt{WeightFactor} \end{cases}$$

---

### 3.2 UAF 模块事件拓扑线性化与跨 Actor 波次调度

1. **单模块事件编译（[module/definition.rs](../../crates/engine-uaf/src/module/definition.rs)）**：当存在输入变量或显式绑定标记时自动注入合成事件 `ExecuteBindings_GT`（游戏线程）与 `ExecuteBindings_WT`（工作线程，挂载于首个用户事件前）；对全部事件及模块内 `Before`/`After` 依赖执行**优先级 Kahn 拓扑排序**，就绪队列按字典序四元组排序：

$$\mathrm{key}(e) = \bigl(\texttt{ScriptEventPhase},\; \texttt{TickGroup},\; \texttt{sort\_order},\; \texttt{decl\_index}\bigr)$$

若输出数小于事件总数则报循环依赖错误；同时标记 `first_user_event`（执行一次性 `Initialize` 与 `apply_staged_bindings`）和 `last_user_event`（触发 `end_tick`）。
2. **三缓冲变量容器（[module/variables.rs](../../crates/engine-uaf/src/module/variables.rs)）**：每个 `UafModuleInstance` 维护 `proxy_snapshot`（GT 写暂存）、`working`（WT 计算态）与 `published`（外部只读发布态），经 `ExecuteBindings_GT` 写入暂存 $\rightarrow$ `ExecuteBindings_WT` 原子迁入工作区 $\rightarrow$ `EndTick` 拷贝 `Output` 变量并递增 `output_revision`，彻底消除跨线程读写撕裂。
3. **跨 Actor 拓扑波次调度（[module/waves.rs](../../crates/engine-uaf/src/module/waves.rs)）**：`schedule_module_waves` 将同一 `TickGroup` 内全部启用的实例事件作为顶点，加入三类有向边（模块内线性链、运行时 `CrossModuleDependency` 的 `Prerequisite`/`Subsequent`、静态跨实体 `ModuleEventDependency`），按层级 Kahn 算法提取确定性并行波次 $W_0, W_1, \dots, W_{m-1}$（波内按 `(entity.index, entity.generation, event_idx)` 排序），同一波次内的所有事件无数据依赖可直接并行分发。

---

### 3.3 Motion Matching / Pose Search：特征构建、PCA KD-Tree 与 VP-Tree 精确检索

#### 3.3.1 多通道特征编码与通道共享方差归一化

可配置 `pose-search.json` 支持最多 `MAX_DIMS = 256` 维特征（[pose_search/features.rs](../../crates/engine-uaf/src/motion_bank/pose_search/features.rs)），包括：未来轨迹位置/朝向/速度（在 $t \in [0, 0.6]\text{ s}$ 上线性插值）、双脚位置/速度（优先取 `PoseHistory::foot_features` 实时渲染历史，否则取样本静态值）、骨盆位置、**6D 正交基骨骼旋转**（存储 $[\mathbf{q}\mathbf{e}_x,\; \mathbf{q}\mathbf{e}_y] \in \mathbb{R}^6$，消除四元数 $\mathbf{q}$ 与 $-\mathbf{q}$ 的对跖符号跳变）、骨骼链位置、实时变量通道（`VariableFloat` / `VariableBool`）、循环相位 $(\sin 2\pi\phi, \cos 2\pi\phi)$ 与速率。

当启用 `normalize: true` 时，使用 Welford 在线算法在 `f64` 下累计各维度离差平方和 $\text{SS}_j = \sum_{i=1}^N (x_{ij} - \mu_j)^2$；为保持同一矢量通道各轴的各向同性，对覆盖 $d_c$ 维的通道 $c$ 计算**通道共享方差**与缩放增益 $g_c$：

$$\sigma_c^2 = \frac{1}{N \cdot d_c} \sum_{j \in c} \text{SS}_j, \qquad \tilde{\sigma}_c^2 = \begin{cases} \sigma_c^2, & \text{normalize} \land \sigma_c^2 > 10^{-8} \\ 1, & \text{otherwise} \end{cases}, \qquad g_c = \sqrt{\frac{w_c}{d_c \cdot \tilde{\sigma}_c^2}}$$

矩阵中每个样本行与在线查询向量均逐维乘以对应 $g_c$，由此加权特征平方距离化归为标准欧氏距离平方 $d_F^2(\mathbf{q}, \mathbf{x}_i) = \sum_{j=1}^D (q_j - x_{ij})^2$。

#### 3.3.2 精确分支定界空间索引（PCA KD-Tree 与 VP-Tree）

每个 Pose Search 数据库独立构建 `DatabaseIndex`（[pose_search/index.rs](../../crates/engine-uaf/src/motion_bank/pose_search/index.rs)），当样本数 $\le 16$（`LEAF_SIZE`）时退化为 `BruteForce`：

1. **PCA KD-Tree（`PcaKdTreeIndex`，主成分维度 $K = \min(D, 8)$）**：
   - 在 `f64` 下计算均值 $\boldsymbol{\mu} = \frac{1}{N}\sum_{i=1}^N \mathbf{x}_i$ 与对称协方差矩阵 $\mathbf{C} = \frac{1}{N}\sum_{i=1}^N (\mathbf{x}_i - \boldsymbol{\mu})(\mathbf{x}_i - \boldsymbol{\mu})^\top$；
   - 通过 **24 轮幂迭代 + Gram-Schmidt 正交化 + Hotelling 紧缩**（$\mathbf{C} \leftarrow \mathbf{C} - \lambda_a \mathbf{v}_a \mathbf{v}_a^\top$，其中 $\lambda_a = \mathbf{v}_a^\top \mathbf{C} \mathbf{v}_a$）提取前 $K$ 个严格标准正交主成分行向量 $\mathbf{P} = [\mathbf{v}_1,\dots,\mathbf{v}_K]^\top \in \mathbb{R}^{K\times D}$；
   - 投影低维坐标 $\mathbf{z} = \mathbf{P}(\mathbf{x} - \boldsymbol{\mu}) \in \mathbb{R}^K$，沿最大跨度轴做中位数切分建树。
   - **精确 Parseval 剪枝下界**：由于 $\mathbf{P}\mathbf{P}^\top = \mathbf{I}_K$，投影绝不放大欧氏距离；对任意落于子树 $K$-维包围盒 $[\mathbf{l}, \mathbf{h}]$ 的样本 $\mathbf{x}$，有严格数学下界：

$$\|\mathbf{q} - \mathbf{x}\|_2^2 \ge \|\mathbf{P}(\mathbf{q} - \boldsymbol{\mu}) - \mathbf{P}(\mathbf{x} - \boldsymbol{\mu})\|_2^2 \ge \mathrm{LB}_{\text{AABB}}(\mathbf{p}) = \sum_{a=1}^{K} \max\!\bigl(0,\; l_a - p_a,\; p_a - h_a\bigr)^2$$

   - 设该数据库所有样本可能获得的最小附加偏置下界为 $b_{\min} = b_{\text{db}} + \min_s b_{\text{mod}}(s) - \max(b_{\text{cont}}, 0)$，当满足下式时安全剪枝（$\epsilon = 10^{-4}$ 为 `f32` 舍入保守护栏）：

$$\mathrm{LB}_{\text{AABB}}(\mathbf{p}) + b_{\min} > s_{\text{best}} + \epsilon$$

   （注：兼容离线 `search.json` 的旧版 24D $\rightarrow$ 6D `PcaKdTree` 位于 [search.rs](../../crates/engine-uaf/src/motion_bank/search.rs)，导入时由 [search/validation.rs](../../crates/engine-uaf/src/motion_bank/search/validation.rs) 强制校验 $|\mathbf{v}_i\cdot\mathbf{v}_j - \delta_{ij}| < 10^{-3}$ 及父子包围盒嵌套守恒。）

2. **Vantage-Point Tree（`VpTreeIndex`）**：
   - 每次选中点样本作为优势点（vantage point）$\mathbf{v}$，按到 $\mathbf{v}$ 的欧氏距离中位数划分为内球（半径上界 $r_{\text{in}}$）与外域（半径下界 $r_{\text{out}}$）。
   - 查询时先评估 $\mathbf{v}$ 更新 $s_{\text{best}}$，计算当前可用欧氏搜索半径 $r = \sqrt{\max(0, s_{\text{best}} - b_{\min})} + 10^{-4}$；由度量空间三角不等式 $|d(\mathbf{q}, \mathbf{x}) - d(\mathbf{v}, \mathbf{x})| \le d(\mathbf{q}, \mathbf{v})$ 得精确剪枝条件：

$$\text{遍历内子树} \iff d(\mathbf{q}, \mathbf{v}) - r \le r_{\text{in}}, \qquad \text{遍历外子树} \iff d(\mathbf{q}, \mathbf{v}) + r \ge r_{\text{out}}$$

#### 3.3.3 综合代价函数、持续性偏置与镜像对称（`MirrorBoneTable`）

检索入口在遍历索引前**先对当前持续姿态（Continuing Pose）估值播种**，使根节点一出发即拥有紧致上界 $s_{\text{best}}$。候选样本 $i$ 的总代价为：

$$S(i) = \|\mathbf{q} - \mathbf{x}_i\|_2^2 + b_{\text{db}} + b_{\text{mod}}(i) + p_{\text{policy}}(i)$$

其中 $b_{\text{db}}$ 为数据库偏置，$b_{\text{mod}}(i)$ 为 `CostModifier` 窗口偏置，策略惩罚 $p_{\text{policy}}(i)$ 为：

$$p_{\text{policy}}(i) = \begin{cases} -b_{\text{cont}}, & i = i_{\text{cur}} \land \neg\text{invalidate}\;\;(\text{默认 } b_{\text{cont}} = 1.25) \\ +1.5, & \exists h \in \text{reselect\_history}[8]:\; |i - h| \le 10 \text{ 且同片段} \\ 0, & \text{其他有效样本} \end{cases}$$

若样本位于非循环片段末尾不足 36 帧（`!valid_runway[i]`）、落入 `BlockTransition` 窗口（且非当前持续样本）、或距 `exclude_near` 在同片段 28 帧以内则直接剔除。

镜像对称表 `MirrorBoneTable` 自动配对左右对称骨骼名（`left`/`right`、`_l`/`_r`、`l_`/`r_`），在采样时交换左右骨骼源索引并沿 $YZ$ 对称平面反射骨盆与四元数（[motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs)）：

$$\mathrm{mirror}(\mathbf{h}) = (-h_x,\; h_y,\; h_z)^\top, \qquad \mathrm{mirror}(q_x, q_y, q_z, q_w) = \mathrm{normalize}(q_x,\; -q_y,\; -q_z,\; q_w)$$

---

### 3.4 速度连续惯性混合（Cubic Hermite）与 Dead Blending 推导

本引擎在两处精确实现了无历史姿态回溯的惯性过渡：

#### 3.4.1 Motion Matching 切点三次 Hermite 惯性化（`InertializationTrait`，[traits/matching.rs](../../crates/engine-uaf/src/traits/matching.rs)）

当 Motion Matching 跳转至新片段时，以 $d = \mathrm{clamp}(d_{\text{default}}, 0.08, 0.45)$（默认 $0.22\text{ s}$）捕获当前姿态与目标姿态间的位移/轴角残差及有限差分相对速度（四元数差取 $q_w \ge 0$ 最短弧 $\boldsymbol{\theta}_0 = \mathrm{Log}(\mathbf{q}_{\text{cur}} \otimes \mathbf{q}_{\text{dst}}^*)$）：

$$\mathbf{v}_{\text{rot},0} = \mathrm{clamp\_len}\!\left(\mathbf{v}_{\text{src}} - \mathbf{v}_{\text{dst}},\; \max\!\left(\frac{2.5\|\boldsymbol{\theta}_0\|_2}{d},\; 1.5\right)\right)$$

$$\mathbf{v}_{\text{hip},0} = \mathrm{clamp\_len}\!\left(\mathbf{v}_{\text{hip,src}} - \mathbf{v}_{\text{hip,dst}},\; \max\!\left(\frac{2.5\|\mathbf{x}_0\|_2}{d},\; 0.8\right)\right)$$

该速度限幅有效避免跨不同步速片段切换时的过冲震荡。求值时取归一化进度 $u = \mathrm{clamp}(t / \max(d, 0.02), 0, 1)$，使用满足边界条件 $f(0)=\mathbf{x}_0,\; f'(0)=\mathbf{v}_0,\; f(d)=\mathbf{0},\; f'(d)=\mathbf{0}$ 的**三次 Hermite 基函数**：

$$h_{00}(u) = 2u^3 - 3u^2 + 1, \qquad h_{10}(u) = (u^3 - 2u^2 + u)\,d$$

$$\mathbf{h}_{\text{out}}(t) = \mathbf{h}_{\text{dst}}(t) + \mathbf{x}_0\, h_{00}(u) + \mathbf{v}_{\text{hip},0}\, h_{10}(u)$$

$$\mathbf{q}_{i,\text{out}}(t) = \mathrm{normalize}\!\left(\exp\!\left(\tfrac{1}{2}\bigl(\boldsymbol{\theta}_{i,0}\, h_{00}(u) + \mathbf{v}_{\text{rot},i,0}\, h_{10}(u)\bigr)\right) \otimes \mathbf{q}_{i,\text{dst}}(t)\right)$$

#### 3.4.2 分支与动态层替换的按需捕获过渡（`Capture`，[program/transition.rs](../../crates/engine-uaf/src/program/transition.rs)）

对于 StateTree / Chooser / ProxyPlayer / BlendStack 的 `BlendMethod::{Freeze, Inertial, DeadBlend}`，VM 在两次不同评估时刻捕获合成源姿态与速度，捕获就绪后**立即剪除旧分支子树**（零持续求值开销）。设骨骼时间缩放因子为 $s_i$、捕获时刻归一化时间为 $\tau_0$、当前归一化时间为 $\tau$、总过渡时长为 $D$，记局部归一化进度 $t = \mathrm{clamp}((\tau - \tau_0)/(s_i - \tau_0), 0, 1)$、已过物理时间 $\Delta t = \max(0, \tau - \tau_0) \cdot D$：

1. **`BlendMethod::Inertial`（推广至按骨骼 `Profile` 的相对速度 Hermite 残差）**：

$$w(t) = 3t^2 - 2t^3, \qquad s(\Delta t, t) = \Delta t\,(1 - t)^2$$

$$\mathbf{p}_{\text{out}} = \mathbf{p}_{\text{dst}} + \mathbf{x}_0\bigl(1 - w(t)\bigr) + \mathbf{v}_{\text{rel}}\, s(\Delta t, t)$$

（当 $s_i = 1, \tau_0 = 0$ 时 $\Delta t = tD$，故 $s(\Delta t, t) = D(t^3 - 2t^2 + t) = h_{10}(t)$，严格退化为标准三次 Hermite。）

2. **`BlendMethod::DeadBlend`（指数衰减速度外推 + 条件曲线融合）**：
   假设源速度按特征时间常数 $\tau_d = \mathrm{clamp}(0.25\,D s_i,\; 0.015,\; 0.2)$ 指数衰减 $\mathbf{v}(u) = \mathbf{v}_{\text{src}} e^{-u/\tau_d}$，对其积分得到闭合外推系数（代码采用数值稳定的 `exp_m1`）：

$$s(\Delta t) = \int_0^{\Delta t} e^{-u/\tau_d}\,du = -\tau_d\,\mathrm{expm1}\!\left(-\frac{\Delta t}{\tau_d}\right) = \tau_d\bigl(1 - e^{-\Delta t/\tau_d}\bigr)$$

$$\mathbf{p}_{\text{extrap}} = \mathbf{p}_{\text{cap}} + \mathbf{v}_{\text{src}}\, s(\Delta t), \qquad \mathbf{q}_{\text{extrap}} = \exp\!\left(\tfrac{1}{2}\boldsymbol{\omega}_{\text{src}}\, s(\Delta t)\right) \otimes \mathbf{q}_{\text{cap}}$$

再以条件归一化曲线权重 $w = \mathrm{clamp}\!\left(\dfrac{C(\tau/s_i) - C(\tau_0/s_i)}{1 - C(\tau_0/s_i)},\, 0,\, 1\right)$ 将外推源姿态向运动中的目标姿态做 `lerp` / `slerp`。

3. **状态切换最大骨盆速度护栏（`GraphPlayer::fit_transition`）**：由于 smoothstep $3u^2 - 2u^3$ 的峰值导数为 $1.5$（出现在 $u = 0.5$），切换边沿自动拉长过渡时长以满足骨盆上限速率 $v_{\max,\text{hip}}$（默认 $6.0\text{ m/s}$）：

$$T_{\text{blend}} \leftarrow \max\!\left(T_{\text{blend}},\; \frac{1.5\,\|\mathbf{h}_{\text{prev}} - \mathbf{h}_{\text{target}}\|_2}{v_{\max,\text{hip}}}\right)$$

---

### 3.5 Motion Warping（`SkewWarp` 与三段翻越扭曲）

#### 3.5.1 倾斜扭曲（`WarpMode::SkewWarp`，[warping.rs](../../crates/engine-uaf/src/warping.rs)）

在活跃窗口 $[t_{\text{start}}, t_{\text{end}}]$ 内，利用预计算的 `cumulative_root_xz` 表精确查得窗口剩余时间 $t_{\text{rem}} = \max(t_{\text{end}} - t_{\text{clip}}, \Delta t)$ 内的作者原定世界位移 $\mathbf{e}_{\text{pred}}$，令时间占比 $f = \mathrm{clamp}(\Delta t / t_{\text{rem}}, 0, 1)$、到目标剩余世界向量 $\mathbf{r}_w = \mathrm{f32}(\mathbf{p}_{\text{target}} - \mathbf{p}_{\text{world}})$。当 $\|\mathbf{e}_{\text{pred}}\|_2 > 0.05\text{ m}$ 时，沿同步主轴 $\hat{\mathbf{a}} = \mathbf{e}_{\text{pred}} / \|\mathbf{e}_{\text{pred}}\|_2$ 正交分解本步作者位移 $\Delta\mathbf{p}_a$ 与目标剩余位移 $\mathbf{r}_w$：

$$p_\parallel = \Delta\mathbf{p}_a \cdot \hat{\mathbf{a}}, \quad \mathbf{p}_\perp = \Delta\mathbf{p}_a - p_\parallel \hat{\mathbf{a}}, \quad t_\parallel = \mathbf{r}_w \cdot \hat{\mathbf{a}}, \quad \mathbf{t}_\perp = \mathbf{r}_w - t_\parallel \hat{\mathbf{a}}$$

沿主轴按倍率缩放以完整保留原片加减速节奏，沿垂直轴按本步进度剪切修正侧向偏差：

$$s_\parallel = \mathrm{clamp}\!\left(\frac{t_\parallel}{\|\mathbf{e}_{\text{pred}}\|_2},\; 0.25,\; 3.25\right), \qquad \gamma = \mathrm{clamp}\!\left(\frac{|p_\parallel|}{\|\mathbf{e}_{\text{pred}}\|_2},\; 0.45 f,\; \min(1.65 f, 1)\right)$$

$$\Delta\mathbf{p}_{\text{out}} = (p_\parallel s_\parallel)\hat{\mathbf{a}} + \mathbf{p}_\perp + \gamma \mathbf{t}_\perp, \qquad \Delta\psi_{\text{out}} = \mathrm{shortest\_yaw}(\mathbf{q}_{\text{world}}, \mathbf{q}_{\text{target}}) \cdot f$$

若 $\|\mathbf{e}_{\text{pred}}\|_2 \le 0.05\text{ m}$ 则退化为线性逼近 $\Delta\mathbf{p}_{\text{out}} = \mathbf{r}_w \cdot f$。

#### 3.5.2 翻越/攀爬选曲代价与三段同步扭曲（[traversal.rs](../../crates/engine-uaf/src/traversal.rs)）

面对 `engine-mover` 传入的 `TraversalProbe`，`Variant::cost` 按几何与入场速率计算归一化加权平方代价，依次将最低代价候选提交给 `admissible` 碰撞预检：

$$J = \left(\frac{H - H_m}{0.18}\right)^2 + \left(\frac{T - T_m}{\sigma_T}\right)^2 + \left(\frac{v_{\text{in}} - v_m}{2.5}\right)^2 + \left(\frac{D - D_{\text{auth}}}{1.5}\right)^2, \qquad \sigma_T = \begin{cases} 0.22, & \texttt{Vault} \\ 1.5, & \texttt{Mantle} \end{cases}$$

`Variant::warping` 按同步标记 $[0, a, b, 1]$ 将相位切分为起跳段、越障段、落地段 $s \in \{0, 1, 2\}$，前向按原片前向进度 $u_z = (r_z - k_{s,z}) / (k_{s+1,z} - k_{s,z})$ 映射至物理起止节点 $z_s \to z_{s+1}$，竖直方向在保留原片腾空弧线的同时以 $u_y$ 分摊端点高度差，四肢接触权重通过平滑梯形窗生成：

$$w_k(\phi) = \mathrm{smoothstep}\!\left(\min\!\left(\frac{\phi - t_{\text{start}}}{t_{\text{plant}} - t_{\text{start}}},\; \frac{t_{\text{end}} - \phi}{t_{\text{end}} - t_{\text{rel}}}\right)\right)$$

---

### 3.6 两骨解析 IK、全身接触 IK、脚部锁定与骨骼 LOD / 降频

#### 3.6.1 地形与受击压缩的两骨解析腿部 IK（[traits/modifiers.rs](../../crates/engine-uaf/src/traits/modifiers.rs)）

`FootIkTrait::solve_two_bone_knee_delta` 基于 `SkeletonBankBinding` 从绑定姿势提取的真实大腿/小腿骨长 $(L_1, L_2)$，取参考伸展距离 $L_{\text{rest}} = 0.96(L_1 + L_2)$ 与目标距离 $L_{\text{tgt}} = \mathrm{clamp}(L_{\text{rest}} - \Delta h,\, 0.25,\, L_1 + L_2 - 0.01)$，由余弦定理直接解析屈膝角增量：

$$\theta_{\text{knee}}(L) = \pi - \arccos\!\left(\mathrm{clamp}\!\left(\frac{L_1^2 + L_2^2 - L^2}{2 L_1 L_2},\; -1,\; 1\right)\right)$$

$$\Delta\theta_{\text{knee}} = \mathrm{clamp}\!\bigl(\theta_{\text{knee}}(L_{\text{tgt}}) - \theta_{\text{knee}}(L_{\text{rest}}),\; -0.42,\; 0.55\bigr), \qquad \Delta\theta_{\text{thigh}} = -0.52\,\Delta\theta_{\text{knee}}$$

#### 3.6.2 全身多目标接触 IK 与 LWC 脚部锁定（[full_body_ik.rs](../../crates/engine-uaf/src/full_body_ik.rs)）

`FullBodyRig::solve` 在网格空间执行两阶段无伸缩求解：

1. **8 轮骨盆/脊柱联合误差分担**：对每个超程肢体目标 $\mathbf{g}_i$（$\|\mathbf{g}_i - \mathbf{b}_i\|_2 > L_{\text{reach}} - 0.002$），计算加权超程向量 $\mathbf{e}_i = (\boldsymbol{\delta}_i - \mathrm{clamp\_len}(\boldsymbol{\delta}_i, L_{\text{slack}}))\, w_i$；对手臂目标额外累计作用在脊柱枢轴的角力矩：

$$\boldsymbol{\tau}_{\text{spine}} = \sum_{i \in \{0, 1\}} \frac{(\mathbf{b}_i - \mathbf{p}_{\text{spine}}) \times \mathbf{e}_i}{\|\mathbf{b}_i - \mathbf{p}_{\text{spine}}\|_2^2 + 0.04}$$

每轮施加限幅脊柱旋转（单轮 $\le 0.14\text{ rad}$，累计 $\le 0.50 s\text{ rad}$）与骨盆平移（累计偏移 $\le 0.44 s\text{ m}$），从而让手臂探向远端支点时不会破坏已落稳的双脚。
2. **刚性两连杆解析求解（`Limb::solve`）**：将距离钳位至 $[|L_1 - L_2| + 10^{-4},\; L_1 + L_2 - 10^{-4}]$，将原弯曲平面与极向量（pole）融合消除直臂奇点，解析肘/膝三维坐标并应用最短弧旋转：

$$a = \frac{L_1^2 - L_2^2 + d^2}{2d}, \qquad \mathbf{p}_{\text{elbow}} = \mathbf{p}_{\text{base}} + a\,\hat{\mathbf{u}} + \sqrt{\max(0, L_1^2 - a^2)}\,\hat{\mathbf{b}}$$

3. **大世界坐标脚部锁定（`FullBodyRig::plant_feet`）**：以双精度 `DVec3` 记录支撑期脚踝世界锚点，仅修正水平滑步漂移 $\Delta\mathbf{d}_{xz}$；当大转向或瞬移导致漂移比 $\rho = \|\Delta\mathbf{d}_{xz}\|_2 / (L_1 + L_2)$ 过大时按平滑渐变因子自动释放锚点避免肢体撕裂：

$$w_{\text{eff}} = w \cdot \mathrm{clamp}(2 - 8\rho,\; 0,\; 1)$$

#### 3.6.3 骨骼 LOD 祖先闭包裁剪与群体错峰降频（[lod.rs](../../crates/engine-uaf/src/motion_bank/lod.rs)、[presentation.rs](../../crates/engine-uaf/src/traits/presentation.rs)）

- **骨骼 LOD（`JointPlan`）**：从全部消费者（网格蒙皮权重、挂件 Socket、玩法查询）需求关节出发，自动并入骨盆、双踝与 `FullBodyRig` 关键关节并逆序求祖先闭包。FK 仅计算保留集合 `lod.joints`，省略骨骼的蒙皮矩阵直接复用其最近保留祖先的蒙皮矩阵：

$$\mathbf{M}_{\text{skin}}[j] = \mathbf{M}_{\text{skin}}[\text{anc}(j)] \quad (\forall j \notin \text{lod.joints})$$

这在数学上严格等价于省略子链随保留祖先作绑定相对刚性运动；当休眠角色挂接新 Socket 或切换满骨骼时，`complete_display` 从原插值端点就地补算缺失骨骼，绝不触发时间推进或重复 IK。
- **群体错峰降频（`PoseCadence`）**：远距离角色允许以低于渲染帧率的间隔 $T_{\text{interval}}$ 求值图程序，但每次刷新仍推进真实经过时间并在关节空间对 `(prev_pose, current_pose)` 做线性/四元数插值再执行 FK。重置时采用 32 位黄金比例乘法散列将同批生成角色均匀分散至整个周期：

$$\text{bin} = \bigl(\text{entity.index} \cdot \texttt{0x9e37\_79b1}\bigr) \gg 16, \qquad t_{\text{until\_next}} = T_{\text{interval}} \cdot \frac{\text{bin} + 0.5}{65536}$$

并在状态切换、受击/落地、活跃过渡或低帧率下自动强制全速求值，跨降频档位（如 $30\text{ Hz} \leftrightarrow 15\text{ Hz}$）平滑衔接避免视觉跳变。

---

## 4. 运行时逻辑与执行流程

### 4.1 声明式图编译与 Update / Evaluate 读写分离流程

```mermaid
flowchart TD
    A["JSON 动画图 (evaluation.json + Subgraphs)"] --> B["link::expand (展开子图模板 & 检测递归)"]
    B --> C["compile_masks & Layout::compile (烘焙抽象遮罩/参数/序列)"]
    C --> D["GraphBuilder::compile_node (降级 22 种节点至密集表)"]
    D --> E["topological_order_and_caches (显式 DFS 拓扑序 & 分配共享 Cache 槽)"]
    E --> F["不可变 EvaluationGraph (跨全部 Actor 共享)"]

    F --> G["Update 阶段 (主线程/固定步长: 有状态)"]
    G --> G1["resolve_walk (父先于子解析权重快照 Walk & NodeSet)"]
    G1 --> G2["驱动 StateTree / Chooser / ProxyPlayer / SyncGroup / MotionMatching / Notifies"]
    G2 --> G3["输出冻结的 Walk 边集 + Signals + last_root_motion"]

    G3 --> H["Evaluate 阶段 (WorkerPool 线程局部 EvaluationVm: 无副作用)"]
    H --> H1["lower() 将活跃 DAG 降级为扁平 Task 字节码列表"]
    H1 --> H2["顺序执行 Push / Blend(BlendCtx) / Cache / Restore / BranchCapture / Layers"]
    H2 --> H3["display_pose 关节空间插值 -> FK -> FullBodyRig IK / plant_feet -> skin_palette"]
```

### 4.2 UAF 模块在单帧多阶段（PrePhysics / PostPhysics）中的执行时序

```mermaid
sequenceDiagram
    participant RT as EngineRuntime
    participant MOD as UafModuleInstance
    participant VM as WorkerPool (EvaluationVm + PoseWorker)
    participant PH as PhysicsSimulation / PhysicalPose

    RT->>MOD: begin_frame() 与 PrePhysics / PreExecute (ExecuteBindings_GT)
    Note over MOD: 将外部输入写入 proxy_snapshot
    RT->>MOD: PrePhysics / Execute (Initialize + ExecuteBindings_WT)
    Note over MOD: apply_staged_bindings() 迁入 working 缓冲
    RT->>VM: evaluate_pose_jobs(&workers, &mut jobs)
    VM->>VM: 线程局部 WORKER: update / cadence / VM / FK / IK / skin_palette
    VM-->>RT: 产出骨骼蒙皮矩阵与排序后的 AnimationEvents
    RT->>PH: publish_poses() 拷贝调色板并生成运动学骨骼目标与 JointDrive 电机
    RT->>PH: submit_physics() 投递异步物理求解
    RT->>RT: finalize_post_physics_animation() 混合回写物理骨骼姿势
    RT->>RT: PoseStage::Published 更新 inst.history.publish(&binding, palette)
    RT->>MOD: run_tick_group(EndPhysics / PostPhysics) 触发 EndTick
    Note over MOD: 衰减 TraitEvent，publish_outputs()，执行线程安全 Action
    RT->>MOD: flush_main_thread_actions() 在主线程冲刷非线程安全动作
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 跨模块数据契约与职责边界

| 方向 | 对接模块 | 契约类型 / 接口 | 交互语义 |
| :--- | :--- | :--- | :--- |
| **上游输入** | `engine-core` | `EntityId`、`FIXED_DT`、`fnv1a_64`、`engine_core::motion::*` | 唯一运动抽象契约层：`RootMotionDelta`、`TrajectoryPrediction`、`TraversalMotion`、`MotionProgram`、`MotionMix` |
| **上游输入** | `engine-assets` | `Asset`、`SkeletonAsset` | 提供骨骼拓扑（`joint_names`、`parents`、`bind_local_transforms`、`inverse_bind_matrices`） |
| **上游输入** | `engine-jobs` | `WorkerPool` | `evaluate_pose_jobs` 通过 `count_chunks_mut` 按自适应粒度分发 `PoseJob` 并使用线程局部 `RefCell<PoseWorker>` 零锁复用演算草稿 |
| **运行时桥接** | `engine-runtime` | `Driver` (`runtime/movement/animation.rs`)、`PhysicsAnimFeedback`、`PoseJob`、`RigCache` | `engine-runtime` 在 `NpcMover` 中通过 `Driver`（实现 `engine_mover::StepGraph`）与 `UafInstance::enable_simulation(GraphDrive)` 双向衔接固定步长根运动；在 `EvaluateAnimation` 阶段驱动 `UafModuleInstance` 并行求值并提交蒙皮调色板至渲染快照 |
| **物理协同** | `engine-runtime` (`physical.rs`) | `FullBodyRig::lock_weight`、`PoseHistory::publish`、`PoseStage::Published` | 物理骨骼混合尊重高优先级手脚接触锁权重，并将最终呈现姿态覆写回 `Published` 历史供下一帧 Motion Matching 读取 |

### 5.2 CI 生产依赖边界强制约束

依据 [crates/engine-runtime/tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs)（`feature_packages_do_not_import_their_consumers_or_peers`）与 [crates/engine-uaf/Cargo.toml](../../crates/engine-uaf/Cargo.toml)：
- **`engine-uaf` 生产依赖严禁引入 `engine-mover` 或 `engine-physics`**（CI 断言消息：`"use motion contracts: engine-uaf -> ..."`）。所有与运动/碰撞交互的类型全部抽象至 `engine-core::motion`，由顶层编排者 `engine-runtime` 在运行时组装；
- `engine-uaf` 仅在 `[dev-dependencies]` 中引入 `engine-mover` 和 `engine-physics`，用于端到端攀爬与固定步回滚集成测试；
- `engine-world` 严禁依赖 `engine-uaf`，`engine-uaf` 亦严禁依赖任何 `scene-*` crate。

---

## 6. 验证命令与测试覆盖

### 6.1 验证命令

```powershell
# 运行 engine-uaf 全部 90 项单元测试 + 15 项端到端攀爬/固定步集成测试（共 105 项）
cargo test -p engine-uaf

# 按子系统定向回归
cargo test -p engine-uaf abstract_skeleton::tests
cargo test -p engine-uaf module::tests
cargo test -p engine-uaf program::tests::uaf_ue6
cargo test -p engine-uaf program::transition::tests
cargo test -p engine-uaf full_body_ik::tests
cargo test -p engine-uaf traits::tests

# 单独运行与 engine-mover / engine-physics 联调的集成测试套件
cargo test -p engine-uaf --test traversal

# 验证 CI 模块生产依赖边界（确保 engine-uaf 不依赖 engine-mover / engine-physics）
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 测试覆盖全景（共 105 项测试）

| 测试模块 | 数量 | 核心覆盖范围 |
| :--- | :---: | :--- |
| `activation::tests` | 1 | `UafActivationConfig` 128–144 m 动画激活迟滞环与 64 m 远景降频判定 |
| `abstract_skeleton::tests` | 4 | 双不同命名规范骨架解耦、多 LOD `AttributeSchema` 与 5 种平移重定向、`BoneSpace` 网格旋转往返精度、图抽象遮罩与 `MeshSpace` 混合 |
| `module::tests` | 4 | 默认角色模块 `GT`/`Init`/`WT`/`PrePhysics`/`PostPhysics` 线性化、`InitializeAndPause`、环检测、任务/事件生命周期/动作分流/发布态输出、跨 Actor 拓扑波次调度 |
| `motion_bank::search::tests` | 1 | 离线 24D/6D `PcaKdTree` 持续性偏置、重选历史惩罚、邻近排除、有效跑道与平局顺序验证 |
| `program::transition::tests` | 2 | `BlendMethod::Inertial` 相对速度连续收敛至移动目标、`BlendMethod::DeadBlend` 指数衰减外推与零间隔防误播种 |
| `program::tests`（含 10 个子模块） | 62 | 子图展开与作用域隔离、StateTree 进入条件/任务/重入计时/16 种条件、多列 Chooser & ProxyTable、可配置 `PcaKdTreeIndex` 与 `VpTreeIndex` 同 `BruteForce` 精确一致、同步组标记映射与跨循环通知窗口、`BlendStack` 动态替换、CoW 类型化通道、`SimulationState` 固定步长与回滚、骨骼 LOD 裁剪与补全 |
| `graph::tests` & `history::tests` | 8（5 + 3） | 开放 `AnimState` 驻留反序列化、无解算步接触保持、骨盆限速过渡拉伸、紧凑/全量历史与曲线采样间隔 |
| `full_body_ik::tests` & `traits::tests` | 8（2 + 6） | LWC $5\times 10^7\text{ m}$ 脚踝锚点追踪与瞬移释放、缺链/超程无骨骼拉伸、Cubic Hermite + `SkewWarp` + 两骨 IK 综合回归、镜像对称、群体黄金比例错峰降频与变帧率误差结转 |
| `tests/traversal.rs` & `fixed_step.rs` | 15 | 与 `engine-mover` / `QueryWorld` 端到端联调：自动翻越、宽台攀爬、矮梁滑铲、碰撞熔断与检查点回滚 |
