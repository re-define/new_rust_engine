# 统一动画框架 UAF（Unified Animation Framework）

> **关联模块文档**：[`engine-uaf`](./modules/engine-uaf.md) · [`engine-core`](./modules/engine-core.md) · [`engine-mover`](./modules/engine-mover.md) · [`engine-runtime`](./modules/engine-runtime.md)  
> **关联专题文档**：[动画运行时编排](./animation-runtime.md) · [动画与物理同步契约](./animation-physics-sync.md) · [角色移动控制器](./mover.md)

---

## 1. 模块角色与架构定位

[`crates/engine-uaf/`](../crates/engine-uaf/) 是 `NewRustEngine` 对标 UE6 UAF / AnimNext 设计的**统一动画框架层**。其核心设计范式为**“共享不可变编译资产 + Actor 局部状态实例 + 线程局部无副作用求值虚拟机”**的三层解耦，严格分离数据定义、有状态时序推进与无锁多核并发求值：

1. **抽象骨架解耦（`abstract_skeleton`）**：通过语义标签集合（`AbstractSkeletonLabelCollection`）、层级命名集合（`AbstractSkeletonSetCollection`）、多 LOD 烘焙属性表（`AttributeSchema`）、抽象混合遮罩（`AbstractBlendMask`）与 `BoneSpace`（局部/网格空间转换），让动画图、MotionBank 与混合遮罩跨骨架（Kimodo-SOMA / Mixamo / UE Mannequin 等）无损复用；
2. **UAF 模块事件 DAG 与跨 Actor 波次调度（`module`）**：将 `ExecuteBindings_GT`、`Initialize`、`ExecuteBindings_WT`、`PrePhysics`、`PostPhysics` 与任意用户事件线性化编译，通过三缓冲作用域变量容器（`proxy_snapshot` $\to$ `working` $\to$ `published`）与跨 Actor 波次调度器（`schedule_module_waves`）实现零数据竞争并发；
3. **可配置多通道 Pose Search（`motion_bank/pose_search`）**：支持最高 256 维多通道特征、Welford 通道共享方差 Z-score 归一化、精确分支定界空间索引（`PcaKdTreeIndex` / `VpTreeIndex` / `BruteForce`）、持续性偏置与镜像对称（`MirrorBoneTable`）；
4. **声明式求值图、StateTree / Chooser 与字节码 VM（`program`）**：将含 `Subgraph` 模板的 JSON 动画图编译为密集字节码表；在 `Update` 阶段确定性推进状态树、多列 Chooser、ProxyPlayer、同步组与通知，在 `Evaluate` 阶段由线程局部 `EvaluationVm` 无副作用执行栈式混合与按需捕获过渡（`Live / Freeze / Inertial / DeadBlend`）；
5. **惯性混合、运动扭曲、全身接触 IK 与骨骼 LOD / 降频（`traits` / `warping` / `traversal` / `full_body_ik`）**：涵盖三次 Hermite 惯性化、指数衰减 Dead Blending、`SkewWarp` 与三段翻越扭曲、解析两骨腿部 IK、8 轮骨盆/脊柱 + 两连杆四肢接触 IK、LWC 脚部锚点锁定、祖先闭包骨骼 LOD（`JointPlan`）与黄金比例错峰降频（`PoseCadence`）。

---

## 2. 核心文件布局与源码索引

| 子系统 | 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- | :--- |
| **抽象骨架子系统** | [`crates/engine-uaf/src/abstract_skeleton/`](../crates/engine-uaf/src/abstract_skeleton.rs)（`collections.rs` / `bindings.rs` / `schema.rs` / `blend.rs` / `space.rs`） | `LabelGuid`、`SetGuid`、`AbstractSkeletonLabelBinding`、`TranslationRetargetMode`、`AttributeSchema`、`AbstractBlendMask`、`BoneSpace` | 128 位 FNV-1a 语义绑定、5 种平移重定向、多 LOD 属性烘焙与局部 $\leftrightarrow$ 网格旋转空间转换 |
| **UAF 模块调度** | [`crates/engine-uaf/src/module/`](../crates/engine-uaf/src/module.rs)（`definition.rs` / `events.rs` / `instance.rs` / `variables.rs` / `waves.rs`） | `UafModule`、`UafModuleSpec`、`UafModuleInstance`、`ModuleVariableContainer`、`schedule_module_waves` | 优先级 Kahn 事件线性化、三缓冲作用域变量与跨 Actor 拓扑波次调度 |
| **运动库与 Pose Search** | [`crates/engine-uaf/src/motion_bank.rs`](../crates/engine-uaf/src/motion_bank.rs)、[`lod.rs`](../crates/engine-uaf/src/motion_bank/lod.rs)、[`search.rs`](../crates/engine-uaf/src/motion_bank/search.rs)、[`pose_search/`](../crates/engine-uaf/src/motion_bank/pose_search.rs)（`features.rs` / `database.rs` / `index.rs`） | `MotionBank`、`SkeletonBankBinding`、`MirrorBoneTable`、`JointPlan`、`PcaKdTreeIndex`、`VpTreeIndex`、`PoseQuery` | 多通道特征与共享方差归一化、精确分支定界 PCA KD-Tree / VP-Tree、镜像对称与骨骼 LOD |
| **图编译器与字节码 VM** | [`crates/engine-uaf/src/program.rs`](../crates/engine-uaf/src/program.rs)、[`compiler/`](../crates/engine-uaf/src/program/compiler.rs)、[`vm.rs`](../crates/engine-uaf/src/program/vm.rs)、[`walk.rs`](../crates/engine-uaf/src/program/walk.rs)、[`update.rs`](../crates/engine-uaf/src/program/update.rs) | `EvaluationGraph`、`EvaluationVm`、`Walk`、`Op`、`BlendCtx` | 子图展开、拓扑排序与共享缓存槽分配；Update 冻结活跃边集与线程局部无副作用求值 |
| **StateTree / Chooser / 过渡** | [`crates/engine-uaf/src/program/machine.rs`](../crates/engine-uaf/src/program/machine.rs)、[`slot.rs`](../crates/engine-uaf/src/program/slot.rs)、[`dynamic.rs`](../crates/engine-uaf/src/program/dynamic.rs)、[`transition.rs`](../crates/engine-uaf/src/program/transition.rs)、[`blend.rs`](../crates/engine-uaf/src/program/blend.rs)、[`timeline.rs`](../crates/engine-uaf/src/program/timeline.rs) | `StateTree`、`Chooser`、`ProxyPlayer`、`BlendStack`、`BlendMethod`、`Capture`、`Profile` | 16 种 UE6 条件状态树、多列 Chooser、同步组标记映射与按需源姿态捕获 |
| **固定步长与运动契约** | [`crates/engine-uaf/src/program/mover.rs`](../crates/engine-uaf/src/program/mover.rs)、[`simulation.rs`](../crates/engine-uaf/src/program/simulation.rs)、[`traversal.rs`](../crates/engine-uaf/src/traversal.rs)、[`warping.rs`](../crates/engine-uaf/src/warping.rs) | `SimulationState`、`GraphDrive`、`MotionWarpingTrait`、`WarpMode::SkewWarp` | 实现 `engine-core::motion::{MotionProgram, TraversalMotion}`，支持 `SkewWarp` 与三段翻越扭曲 |
| **IK、历史与并行表现** | [`crates/engine-uaf/src/full_body_ik.rs`](../crates/engine-uaf/src/full_body_ik.rs)、[`history.rs`](../crates/engine-uaf/src/history.rs)、[`traits/`](../crates/engine-uaf/src/traits.rs)（`matching.rs` / `modifiers.rs` / `presentation.rs`） | `FullBodyRig`、`PoseHistory`、`UafInstance`、`InertializationTrait`、`FootIkTrait`、`PoseCadence`、`evaluate_pose_jobs` | 8 轮骨盆/脊柱 + 两连杆接触 IK、LWC 脚部锁定、环形历史与群体错峰降频并行求值 |

---

## 3. 核心算法原理与数学推导

### 3.1 `AbstractSkeleton` 解耦、平移重定向与网格空间混合

1. **语义 GUID 与 5 种平移重定向（[`bindings.rs`](../crates/engine-uaf/src/abstract_skeleton/bindings.rs)）**：标签（前缀 `"uaf.label:"`）与集合（前缀 `"uaf.set:"`）经域分离 128 位 FNV-1a 生成 `LabelGuid` / `SetGuid`。给定动画平移 $\mathbf{t}_a$、源绑定平移 $\mathbf{t}_s$、目标绑定平移 $\mathbf{t}_t$，`TranslationRetargetMode::apply` 计算：

$$
\mathbf{t}_{\text{out}} = \begin{cases}
\mathbf{t}_a, & \texttt{Animation} \\
\mathbf{t}_t, & \texttt{Skeleton} \\
\mathbf{t}_a \cdot \dfrac{\|\mathbf{t}_t\|_2}{\|\mathbf{t}_s\|_2}, & \texttt{AnimationScaled}\;(\|\mathbf{t}_s\|_2 > 10^{-5}) \\[6pt]
\mathbf{t}_t + (\mathbf{t}_a - \mathbf{t}_s), & \texttt{AnimationRelative} \\
\bigl(\mathbf{q}_{\text{arc}}(\hat{\mathbf{t}}_s, \hat{\mathbf{t}}_t)\,\mathbf{t}_a\bigr)\cdot\dfrac{\|\mathbf{t}_t\|_2}{\|\mathbf{t}_s\|_2}, & \texttt{OrientAndScale}\;(\|\mathbf{t}_s\|_2, \|\mathbf{t}_t\|_2 > 10^{-5})
\end{cases}
$$

2. **`BoneSpace` 网格空间旋转混合（[`space.rs`](../crates/engine-uaf/src/abstract_skeleton/space.rs)）**：对分层上半身混合，为阻止父级脊柱扭转泄漏至上肢，利用拓扑有序父索引（$p(i) < i$）先升至网格旋转空间执行 Slerp，再投影回局部空间：

$$
\mathbf{q}_i^{\text{mesh}} = \operatorname{normalize}\bigl(\mathbf{q}_{p(i)}^{\text{mesh}} \otimes \mathbf{q}_i^{\text{local}}\bigr), \qquad
\mathbf{q}_i^{\text{blend,local}} = \operatorname{normalize}\!\Bigl(\bigl(\mathbf{q}_{p(i)}^{\text{blend,mesh}}\bigr)^* \otimes \operatorname{slerp}\bigl(\mathbf{q}_{i,A}^{\text{mesh}}, \mathbf{q}_{i,B}^{\text{mesh}}, \alpha_i\bigr)\Bigr)
$$

3. **逐骨骼 `Profile::alpha`（`TimeFactor` / `WeightFactor`）**：记入/出归一化时间 $(\tau_{\text{in}}, \tau_{\text{out}})$、骨骼因子 $f_i > 0$ 与缓动曲线 $C(\cdot)$：

$$
\alpha_i = \begin{cases}
C(\tau_{\text{in}} / f_i)\cdot\bigl(1 - C(\tau_{\text{out}} / f_i)\bigr), & \texttt{TimeFactor} \\[4pt]
\operatorname{clamp}\bigl(C(\tau_{\text{in}})f_i, 0, 1\bigr)\cdot\Bigl(1 - \operatorname{clamp}\bigl(C(\tau_{\text{out}})f_i, 0, 1\bigr)\Bigr), & \texttt{WeightFactor}
\end{cases}
$$

### 3.2 UAF 模块事件 DAG 线性化与跨 Actor 波次调度

- **单模块编译（[`module/definition.rs`](../crates/engine-uaf/src/module/definition.rs)）**：按需注入 `ExecuteBindings_GT` 与 `ExecuteBindings_WT`，以四元组键 $(\texttt{ScriptEventPhase},\; \texttt{TickGroup},\; \text{sort\_order},\; \text{decl\_index})$ 执行优先级 Kahn 拓扑排序（环检报错），并标记 `first_user_event`（执行一次性 `Initialize` + `apply_staged_bindings`）与 `last_user_event`（执行 `end_tick` 拷贝输出并递增 `output_revision`）。
- **三缓冲变量隔离（[`module/variables.rs`](../crates/engine-uaf/src/module/variables.rs)）**：`proxy_snapshot`（GT 写）$\xrightarrow{\text{ExecuteBindings\_WT}}$ `working`（WT 读写）$\xrightarrow{\text{EndTick}}$ `published`（外部只读），彻底杜绝跨线程撕裂。
- **跨 Actor 波次调度（[`module/waves.rs`](../crates/engine-uaf/src/module/waves.rs)）**：`schedule_module_waves` 合并模块内线性链、运行时 `CrossModuleDependency`（`Prerequisite`/`Subsequent`）与静态跨实体依赖，经层级 Kahn 分出确定性并行波次 $W_0, W_1, \dots, W_{m-1}$（波内按 `(entity.index, entity.generation, event_idx)` 排序）。

### 3.3 Pose Search：通道共享方差 Z-score、PCA KD-Tree / VP-Tree 与 `MirrorBoneTable`

1. **多通道特征与共享方差 Z-score 归一化（[`pose_search/features.rs`](../crates/engine-uaf/src/motion_bank/pose_search/features.rs)）**：支持至多 `MAX_DIMS = 256` 维（未来轨迹、双脚位置/速度、骨盆、6D 正交基骨骼旋转 $[\mathbf{q}\mathbf{e}_x, \mathbf{q}\mathbf{e}_y] \in \mathbb{R}^6$ 消除 $\pm\mathbf{q}$ 符号跳变、骨骼链、变量通道、相位 $(\sin 2\pi\phi, \cos 2\pi\phi)$ 与速率）。通过双精度 Welford 算法累计离差平方和 $\text{SS}_j$，对涵盖 $d_c$ 维的通道 $c$ 计算各向同性共享方差与缩放因子 $g_c$：

$$
\sigma_c^2 = \frac{1}{N \cdot d_c}\sum_{j \in c}\text{SS}_j, \qquad
\tilde{\sigma}_c^2 = \begin{cases} \sigma_c^2, & \text{normalize} \land \sigma_c^2 > 10^{-8} \\ 1, & \text{otherwise} \end{cases}, \qquad
g_c = \sqrt{\frac{w_c}{d_c \cdot \tilde{\sigma}_c^2}}
$$

   归一化后所有样本与查询向量逐维乘以 $g_c$，加权特征代价化归为标准欧氏距离平方 $\|\mathbf{q} - \mathbf{x}_i\|_2^2$。

2. **精确分支定界索引（[`pose_search/index.rs`](../crates/engine-uaf/src/motion_bank/pose_search/index.rs)）**：样本数 $\le \texttt{LEAF\_SIZE}(16)$ 退化为 `BruteForce`，否则可选：
   - **`PcaKdTreeIndex`**（$K = \min(D, 8)$）：经 24 轮幂迭代 + Gram-Schmidt + Hotelling 紧缩提取标准正交主成分基 $\mathbf{P} \in \mathbb{R}^{K\times D}$（$\mathbf{P}\mathbf{P}^\top = \mathbf{I}_K$）。由 Parseval 不等式，子树 $K$-维 AABB $[\mathbf{l}, \mathbf{h}]$ 提供无误差下界，当超过当前最优代价 $s_{\text{best}}$ 时安全剪枝：

$$
\|\mathbf{q} - \mathbf{x}\|_2^2 \ge \mathrm{LB}_{\text{AABB}}(\mathbf{p}) = \sum_{a=1}^{K}\max(0, l_a - p_a, p_a - h_a)^2, \qquad \mathrm{LB}_{\text{AABB}}(\mathbf{p}) + b_{\min} > s_{\text{best}} + 10^{-4}
$$

   - **`VpTreeIndex`**：以优势点 $\mathbf{v}$ 距离中位数切分内球（上界 $r_{\text{in}}$）与外域（下界 $r_{\text{out}}$）。令搜索半径 $r = \sqrt{\max(0, s_{\text{best}} - b_{\min})} + 10^{-4}$，由度量空间三角不等式精确判定：

$$
\text{访问内子树} \iff d(\mathbf{q}, \mathbf{v}) - r \le r_{\text{in}}, \qquad \text{访问外子树} \iff d(\mathbf{q}, \mathbf{v}) + r \ge r_{\text{out}}
$$

3. **综合代价与 `MirrorBoneTable`**：检索前先对当前持续姿态估值播种紧上界，总代价 $S(i) = \|\mathbf{q} - \mathbf{x}_i\|_2^2 + b_{\text{db}} + b_{\text{mod}}(i) + p_{\text{policy}}(i)$（持续样本获 $-b_{\text{cont}}$ 默认 $-1.25$ 奖励，近 8 次重选历史 $\pm 10$ 帧内加 $+1.5$ 惩罚，非循环末端 $< 36$ 帧或 `BlockTransition` 窗口直接剔除）。`MirrorBoneTable` 交换左右对称骨骼索引并沿 $YZ$ 平面反射：

$$
\operatorname{mirror}(\mathbf{h}) = (-h_x, h_y, h_z)^\top, \qquad \operatorname{mirror}(q_x, q_y, q_z, q_w) = \operatorname{normalize}(q_x, -q_y, -q_z, q_w)
$$

### 3.4 三次 Hermite 惯性化与指数衰减 Dead Blending

1. **Motion Matching 切点三次 Hermite 惯性化（[`traits/matching.rs`](../crates/engine-uaf/src/traits/matching.rs)）**：捕获残差 $(\mathbf{x}_0, \boldsymbol{\theta}_0)$ 与限幅相对速度 $(\mathbf{v}_{\text{hip}, 0}, \mathbf{v}_{\text{rot}, 0})$，在时长 $d \in [0.08, 0.45]\text{ s}$（默认 $0.22\text{ s}$）内以 $u = \operatorname{clamp}(t / \max(d, 0.02), 0, 1)$ 与三次 Hermite 基函数衰减归零：

$$
h_{00}(u) = 2u^3 - 3u^2 + 1, \qquad h_{10}(u) = (u^3 - 2u^2 + u)\,d
$$

$$
\mathbf{h}_{\text{out}}(t) = \mathbf{h}_{\text{dst}}(t) + \mathbf{x}_0\,h_{00}(u) + \mathbf{v}_{\text{hip}, 0}\,h_{10}(u), \qquad
\mathbf{q}_{i,\text{out}}(t) = \operatorname{normalize}\!\Bigl(\exp\bigl(\tfrac{1}{2}(\boldsymbol{\theta}_{i,0}\,h_{00}(u) + \mathbf{v}_{\text{rot}, i, 0}\,h_{10}(u))\bigr)\otimes\mathbf{q}_{i,\text{dst}}(t)\Bigr)
$$

2. **按需捕获分支过渡：`BlendMethod::Inertial` 与 `DeadBlend`（[`program/transition.rs`](../crates/engine-uaf/src/program/transition.rs)）**：VM 在两个不同求值时刻捕获合成源姿态与速度后**立即剪除旧分支子树**。
   - `Inertial`（带骨骼时间因子 $s_i$、捕获时刻 $\tau_0$、局部进度 $t = \operatorname{clamp}((\tau - \tau_0)/(s_i - \tau_0), 0, 1)$ 与已过时间 $\Delta t = (\tau - \tau_0)D$）：

$$
w(t) = 3t^2 - 2t^3, \qquad \mathbf{p}_{\text{out}} = \mathbf{p}_{\text{dst}} + \mathbf{x}_0(1 - w(t)) + \mathbf{v}_{\text{rel}}\cdot\Delta t\,(1 - t)^2
$$

   - `DeadBlend`：以衰减常数 $\tau_d = \operatorname{clamp}(0.25\,D s_i, 0.015, 0.2)$ 对指数衰减速度 $\mathbf{v}_{\text{src}} e^{-u/\tau_d}$ 闭合积分外推源姿态，再以条件曲线权重 $w$ 融合至目标姿态：

$$
s(\Delta t) = -\tau_d\,\operatorname{expm1}\!\left(-\frac{\Delta t}{\tau_d}\right), \qquad \mathbf{p}_{\text{extrap}} = \mathbf{p}_{\text{cap}} + \mathbf{v}_{\text{src}}\,s(\Delta t), \qquad \mathbf{q}_{\text{extrap}} = \exp\!\left(\tfrac{1}{2}\boldsymbol{\omega}_{\text{src}}\,s(\Delta t)\right)\otimes\mathbf{q}_{\text{cap}}
$$

   - **骨盆最大速度护栏**：利用 smoothstep 峰值导数 $1.5$，状态切换自动拉长过渡时长 $T_{\text{blend}} \leftarrow \max\bigl(T_{\text{blend}},\; 1.5\|\mathbf{h}_{\text{prev}} - \mathbf{h}_{\text{target}}\|_2 / v_{\max,\text{hip}}\bigr)$（默认 $v_{\max,\text{hip}} = 6.0\text{ m/s}$）。

### 3.5 Motion Warping、全身接触 IK 与骨骼 LOD / 错峰降频

1. **`SkewWarp` 倾斜扭曲（[`warping.rs`](../crates/engine-uaf/src/warping.rs)）**：在窗口剩余时间 $t_{\text{rem}}$ 查预计算表得作者预测位移 $\mathbf{e}_{\text{pred}}$，沿主轴 $\hat{\mathbf{a}} = \mathbf{e}_{\text{pred}} / \|\mathbf{e}_{\text{pred}}\|_2$ 正交分解本步作者位移 $\Delta\mathbf{p}_a$ 与目标剩余位移 $\mathbf{r}_w$，沿主轴缩放保留加减速节奏、沿法向按步进度剪切修正侧偏：

$$
s_\parallel = \operatorname{clamp}\!\left(\frac{\mathbf{r}_w\cdot\hat{\mathbf{a}}}{\|\mathbf{e}_{\text{pred}}\|_2}, 0.25, 3.25\right), \qquad
\gamma = \operatorname{clamp}\!\left(\frac{|p_\parallel|}{\|\mathbf{e}_{\text{pred}}\|_2}, 0.45 f, \min(1.65 f, 1)\right), \qquad
\Delta\mathbf{p}_{\text{out}} = (p_\parallel s_\parallel)\hat{\mathbf{a}} + \mathbf{p}_\perp + \gamma\,\mathbf{t}_\perp
$$

2. **三段翻越选曲与同步扭曲（[`traversal.rs`](../crates/engine-uaf/src/traversal.rs)）**：按归一化加权平方代价 $J = \bigl(\frac{H-H_m}{0.18}\bigr)^2 + \bigl(\frac{T-T_m}{\sigma_T}\bigr)^2 + \bigl(\frac{v_{\text{in}}-v_m}{2.5}\bigr)^2 + \bigl(\frac{D-D_{\text{auth}}}{1.5}\bigr)^2$ 选择最低代价候选送交 `Mover` 碰撞预检，并按 $[0, a, b, 1]$ 三段同步锚点扭曲起跳、越障与落地。
3. **两骨解析 IK 与 8 轮全身接触 IK（[`modifiers.rs`](../crates/engine-uaf/src/traits/modifiers.rs)、[`full_body_ik.rs`](../crates/engine-uaf/src/full_body_ik.rs)）**：
   - 腿部地形压缩由余弦定理 $\theta_{\text{knee}}(L) = \pi - \arccos\bigl(\frac{L_1^2+L_2^2-L^2}{2L_1L_2}\bigr)$ 直接解析屈膝角增量 $\Delta\theta_{\text{knee}} \in [-0.42, 0.55]$ 与 $\Delta\theta_{\text{thigh}} = -0.52\,\Delta\theta_{\text{knee}}$；
   - `FullBodyRig::solve` 先做 **8 轮骨盆平移 + 脊柱力矩旋转误差分担**（脊柱角矩 $\boldsymbol{\tau}_{\text{spine}} = \sum \frac{(\mathbf{b}_i - \mathbf{p}_{\text{spine}})\times\mathbf{e}_i}{\|\mathbf{b}_i-\mathbf{p}_{\text{spine}}\|_2^2 + 0.04}$），再以刚性两连杆解析求解四肢肘/膝坐标 $a = \frac{L_1^2 - L_2^2 + d^2}{2d}$；
   - `plant_feet` 在双精度 `DVec3` 下锁定支撑期脚踝锚点，按漂移比 $\rho = \|\Delta\mathbf{d}_{xz}\|_2 / (L_1 + L_2)$ 平滑衰减释放 $w_{\text{eff}} = w\cdot\operatorname{clamp}(2 - 8\rho, 0, 1)$ 防止瞬移/大转向撕裂。
4. **祖先闭包骨骼 LOD（`JointPlan`）与黄金比例错峰降频（`PoseCadence`）**：FK 仅求解活跃消费关节的祖先闭包 `lod.joints`，省略子链蒙皮矩阵严格等于其最近保留祖先的蒙皮矩阵 $\mathbf{M}_{\text{skin}}[j] = \mathbf{M}_{\text{skin}}[\text{anc}(j)]$；群体降频经 $\text{bin} = (\text{id}\cdot\text{0x9e37\_79b1})\gg 16$ 均匀散布相位并在关节空间逐帧插值。

---

## 4. 运行时逻辑与执行管线

```mermaid
flowchart TD
    Spec["JSON 动画图 (evaluation.json + Subgraphs)"] --> Link["link::expand (模板展开 & 递归环检)"]
    Link --> Bake["compile_masks + Layout::compile (烘焙抽象遮罩/参数/曲线)"]
    Bake --> Lower["GraphBuilder -> topological_order_and_caches (共享 Cache 槽分配)"]
    Lower --> Asset["不可变共享 EvaluationGraph (跨全部同骨架 Actor 复用)"]

    Asset --> Upd["Update 阶段 (有状态单次推进)"]
    Upd --> U1["resolve_walk (父先于子冻结活跃边权 Walk & NodeSet)"]
    U1 --> U2["驱动 StateTree / Chooser / ProxyPlayer / SyncGroup / PoseSearch / Notifies"]
    U2 --> Eval["Evaluate 阶段 (WorkerPool 线程局部 EvaluationVm: 无副作用)"]
    Eval --> E1["lower() 降级为扁平 Task 字节码指令序列"]
    E1 --> E2["顺序执行 Push / Blend(Local|MeshSpace) / Cache / BranchCapture(Inertial|DeadBlend) / Layers"]
    E2 --> E3["关节空间插值 display_pose -> JointPlan 裁剪 FK -> FullBodyRig IK / plant_feet -> skin_palette"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

| 方向 | 对接模块 | 契约载体 | 隔离说明 |
| :--- | :--- | :--- | :--- |
| **上游输入** | [`engine-core`](./modules/engine-core.md) | `EntityId`、`FIXED_DT`、`engine_core::motion::*` | 唯一运动与翻越抽象契约层 |
| **上游输入** | [`engine-assets`](./modules/engine-assets.md) | `SkeletonAsset` | 提供骨骼父子拓扑、绑定局部变换与逆绑定矩阵 |
| **上游输入** | [`engine-jobs`](./modules/engine-jobs.md) | `WorkerPool` | `evaluate_pose_jobs` 结合线程局部 `RefCell<PoseWorker>` 零锁并行求值 |
| **运行时装配** | [`engine-runtime`](./modules/engine-runtime.md) | `Driver`、`RigCache`、`PoseJob`、`PhysicalPose` | 桥接 `Mover` 固定步长根运动、多阶段 `UafModule` 事件与物理骨骼混合 |

CI 边界守卫（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）：
- **`engine-uaf` 生产依赖严禁引入 `engine-mover` 或 `engine-physics`**（断言：`"use motion contracts: engine-uaf -> ..."`），仅允许在 `[dev-dependencies]` 中引入用于端到端联调测试；
- `engine-world` 严禁依赖 `engine-uaf`，`engine-uaf` 严禁依赖任何 `scene-*`。

---

## 6. 可执行 JSON 图示例（由单元测试自动验证）

以下 5 份 JSON 图由 `crates/engine-uaf/src/program/tests*` 通过 `include_str!` 直接加载并执行回归断言：

### 可直接使用的分层图

```json
{
  "root": "layer",
  "nodes": [
    { "id": "stride", "op": "motion_match" },
    { "id": "ground", "op": "foot_ik", "input": "stride" },
    { "id": "arms", "op": "sequence", "clip": "walk_41", "rate": 1.0 },
    { "id": "layer", "op": "blend", "a": "ground", "b": "arms", "weight": "overlay", "mask": "upper_body" }
  ]
}
```

### 步态同步、分层和通知

```json
{
  "root": "mix",
  "history": "post_ik",
  "masks": {"neck": {"default": 0.0, "hip": 0.0, "bones": {"Neck_07": 0.6}}},
  "nodes": [
    {"id":"walk","op":"sequence","clip":"walk_41","timeline":{
      "group":"stride","priority":1,
      "markers":[{"name":"L","phase":0.0},{"name":"R","phase":0.5}],
      "notifies":[{"name":"left","phase":0.0},{"name":"support","phase":0.5,"end":0.8}]
    }},
    {"id":"run","op":"sequence","clip":"run_41","timeline":{
      "group":"stride",
      "markers":[{"name":"L","phase":0.0},{"name":"R","phase":0.4}]
    }},
    {"id":"neutral","op":"reference"},
    {"id":"mix","op":"blend_stack","base":"walk","layers":[
      {"input":"run","weight":0.35},
      {"input":"neutral","weight":0.5,"mask":"neck"}
    ]}
  ]
}
```

### 场景自定义状态机

```json
{
  "root":"behaviour",
  "parameters":{"armed":false},
  "nodes":[
    {"id":"locomotion","op":"motion_match"},
    {"id":"look","op":"sequence","clip":"walk_41"},
    {"id":"behaviour","op":"state_machine","entry":"normal",
     "states":[
       {"name":"normal","initial":"patrol"},
       {"name":"patrol","parent":"normal","input":"locomotion"},
       {"name":"alert","input":"look"}
     ],
     "transitions":[
       {"from":"normal","to":"alert","blend_s":0.12,
        "when":{"all":[{"event":"noise"},{"parameter":{"name":"armed","value":true}}]}},
       {"from":"alert","to":"normal","blend_s":0.18,
        "when":{"any":[{"after":0.8},{"signal":"airborne"}]}}
     ]}
  ]
}
```

### 可复用子图、动作槽与 Chooser

```json
{
  "root":"hands",
  "parameters":{"strength":1.0},
  "subgraphs":{"hold":{"root":"layer","nodes":[
    {"id":"body","op":"graph_input","name":"base"},
    {"id":"arms","op":"sequence","clip":"walk_41","timeline":{
      "group":"action","notifies":[{"name":"grip","phase":0.0,"end":0.75}]}},
    {"id":"layer","op":"blend","a":"body","b":"arms","mask":"upper_body",
     "weight":{"parameter":"strength"}}
  ]}},
  "nodes":[
    {"id":"move","op":"motion_match"},
    {"id":"left","op":"subgraph","graph":"hold","inputs":{"base":"move"}},
    {"id":"right","op":"subgraph","graph":"hold","inputs":{"base":"move"}},
    {"id":"hands","op":"slot","fallback":"move","options":{"L":"left","R":"right"}}
  ]
}
```

### 动画 VM 的姿态包与算子

```json
{
  "root":"reach",
  "channels":{
    "grip":{"default":1.0,"bone":"wrist_r","role":"right_hand"},
    "offset":{"default":[0,0,0],"bone":"wrist_r","role":"translation"},
    "closed":{"default":false}
  },
  "nodes":[{"id":"reach","op":"sequence","clip":"walk_41","tracks":{
    "grip":[[0.0,0.0],[0.4,1.0],[0.8,1.0],[1.0,0.0]],
    "offset":[[0.0,[0,0,0]],[0.4,[0,0.03,0]],[1.0,[0,0,0]]],
    "closed":[[0.0,false],[0.4,true],[0.8,false]]
  }}]
}
```

---

## 7. 验证命令

```powershell
# 运行 engine-uaf 全部 104 项测试（89 单元测试 + 15 端到端攀爬/固定步集成测试）
cargo test -p engine-uaf

# 分模块回归验证
cargo test -p engine-uaf abstract_skeleton::tests
cargo test -p engine-uaf module::tests
cargo test -p engine-uaf program::transition::tests
cargo test -p engine-uaf full_body_ik::tests
cargo test -p engine-uaf --test traversal

# 验证 CI 模块生产依赖边界
cargo test -p engine-runtime --test module_boundaries
```
