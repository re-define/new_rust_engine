# `engine-physics` 模块深度架构文档

## 1. 模块定位与核心职责

`engine-physics` 位于 `NewRustEngine` 的**核心仿真层（Core Simulation Layer）**，向上为 `engine-mover` 和 `engine-runtime` 提供两套彻底读写解耦的物理服务：

1. **同步只读空间查询世界（`QueryWorld` + `QueryView`）**：运行在游戏主线程与受限并发工作线程上，基于静态/动态双分区 `Qbvh` 为角色运动控制（`engine-mover`）、攀爬/翻越几何探测与脚部支撑检测提供零锁竞争、确定性、且按固定子步插值的射线检测、胶囊体/球体扫掠（Sweep）和球体重叠查询。
2. **异步刚体与关节动力学求解器（`PhysicsThread` + `PhysicsBackend` / `RapierBackend`）**：在独立系统线程 `"engine-physics-thread"` 上运行基于 `rapier3d`（0.22）的确定性固定步长（$60\text{ Hz}$）刚体仿真，支持大世界双精度坐标（LWC）分块量化浮动原点重基、全几何形状库、对称碰撞组位掩码、同属角色骨骼自碰撞过滤、触发冲量区、球形关节角电机驱动、运动学父锚点投影与速度迟滞按需连续碰撞检测（CCD）。

**设计边界原则**：`engine-physics` 不持有 ECS `World`、不感知角色控制器或动画图状态，仅通过纯数据快照缓冲（`PhysicsInputBuffer` / `PhysicsOutputBuffer`）与只读接口 trait（`PhysicsSceneQuery`）与外界交互；游戏侧查询与后台求解器之间**唯一共享的内存对象是不可变的引用计数碰撞形状 `PhysicsShape(SharedShape)`**，从而从结构上根除并发锁竞争与状态撕裂。

---

## 2. 代码架构与真实文件布局

`crates/engine-physics` 当前重构后的完整文件布局如下（所有链接均对应当前磁盘真实文件）：

| 文件路径 | 核心职责与关键导出类型 |
| :--- | :--- |
| [Cargo.toml](../../crates/engine-physics/Cargo.toml) | Crate 清单：依赖 `anyhow`、`crossbeam-channel`、`engine-assets`、`engine-core`、`glam`、`rapier3d`、`serde` |
| [src/lib.rs](../../crates/engine-physics/src/lib.rs) | 公共门面导出：`PhysicsActivationConfig`、`PhysicsBackend`、`PhysicsSceneQuery`、`SubstepQuery`、`QueryWorld`、`QueryView`、`RapierBackend`、`PhysicsThread`、`PhysicsShape`、`PhysicsStamp` 等 |
| [src/activation.rs](../../crates/engine-physics/src/activation.rs) | 模块自治物理激活策略：`PhysicsActivationConfig`（动态刚体 `body: 128..144 m` 与静态查询 `query: 192..224 m` 双迟滞环），彻底脱离 `World::stream` 决策 |
| [src/backend.rs](../../crates/engine-physics/src/backend.rs) | 后端抽象与契约类型：`BodyKind`、`PhysicsBodySpawn`、`ContactEvent`、`StepImpulses`、`TriggerEvent`、`SweepHit`、`JointLink`、`JointDrive`、`PhysicsInputBuffer`、`PhysicsOutputBuffer`、`QueryFilter`、`PhysicsSceneQuery`、`SubstepQuery`、`PhysicsBackend` |
| [src/geometry.rs](../../crates/engine-physics/src/geometry.rs) | 不可变形状构建（`PhysicsShape` 覆盖 `Box`/`Sphere`/`CapsuleY`/`ConvexHull`/`TriMesh`/`HeightField`/`Compound`）、LWC 浮动原点量化（`next_origin`、`world_to_local`、`local_to_world`、`local_pose`）与子步刚体插值（`substep_pose`） |
| [src/query.rs](../../crates/engine-physics/src/query.rs) | 游戏侧同步空间查询引擎：`QueryWorld`、静态/动态双 `ProxyPartition`（双 `Qbvh<u32>`）、多子步运动学 Swept AABB、`QueryView<'a>`、`ResolvedFilter` 与 `PhysicsSceneQuery` 实现 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `QueryWorld` 单元测试：零步增删重基、多子步平台同步、同属骨骼排除与 `RapierBackend` 碰撞掩码一致性验证、静态分区零污染测试、阻塞求解器并发查询隔离测试 |
| [src/rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) | `RapierBackend` 核心求解循环：LWC 浮动原点重基、刚体/碰撞体生命周期、按需迟滞 CCD、`advance` 多子步运动学插值、运动学质心刷新与休眠刚体增量写回 |
| [src/rapier_backend/contacts.rs](../../crates/engine-physics/src/rapier_backend/contacts.rs) | 拆分的接触与触发子模块：`OwnerFilterHooks`（`PhysicsHooks` 同属骨骼过滤）、`Contacts`（`EventHandler` 求解中即时冲量提取）与 `process_post_step_contacts_and_triggers`（零冲量初始接触及通用触发冲量区） |
| [src/rapier_backend/joints.rs](../../crates/engine-physics/src/rapier_backend/joints.rs) | 拆分的关节子模块：`sync_joints`、球形关节创建与对称角限位、`apply_joint_drives`（四元数到 Rapier 0.22 角电机坐标映射）以及 `project_kinematic_anchors`（运动学父节点锚点硬投影） |
| [src/rapier_backend/tests.rs](../../crates/engine-physics/src/rapier_backend/tests.rs) | `RapierBackend` 单元测试：大距离平移与原点重基下的运动学关节速度稳定性、反弹前趋近速度与冲量精度、零刚度/阻尼自由摆动与负 $w$ 四元数驱动收敛、同属兄弟骨骼无自碰撞 |
| [src/thread.rs](../../crates/engine-physics/src/thread.rs) | 异步物理工作线程 `PhysicsThread`：容量为 1 的双有界通道（`crossbeam_channel::bounded(1)`）、输入/输出缓冲区容量复用（`take_recycled_input`/`recycle_output`）、`PhysicsStamp` 封签与集成测试 |

---

## 3. 核心算法原理与数学公式

### 3.1 大世界坐标（LWC）分块量化浮动原点重基

`NewRustEngine` 的世界坐标使用双精度浮点 `DVec3`（`f64`），而 `rapier3d` 与 `parry3d` 内部求解器及 BVH 使用单精度浮点 `f32`。在距离原点 $10^7\text{ m}$ 的开放世界位置，直接转换为 `f32` 会导致约 $1\text{ m}$ 的量化步长，使碰撞体抖动与接触穿透彻底失稳。

为此，[src/geometry.rs](../../crates/engine-physics/src/geometry.rs) 定义了水平量化步长 $Q = 128.0\text{ m}$（`LWC_ORIGIN_QUANT_M`）与重基迟滞阈值 $R = 256.0\text{ m}$（`LWC_REBASE_THRESHOLD_M`）。设当前物理局部原点为 $\mathbf{O} = (O_x, 0, O_z)^\top \in \mathbb{R}^3$，观察者（或仿真中心）世界坐标为 $\mathbf{v} = (v_x, v_y, v_z)^\top \in \mathbb{R}^3$，水平偏离距离为：

$$\Delta_{\text{horiz}}(\mathbf{O}, \mathbf{v}) = \sqrt{(v_x - O_x)^2 + (v_z - O_z)^2}$$

仅当 $\mathbf{v}$ 有限且 $\Delta_{\text{horiz}} > 256.0\text{ m}$ 时，`next_origin` 触发网格对齐的新原点计算（垂直轴 $Y$ 保持 $0$ 以避免重力与高度场基准频繁跳变）：

$$\mathbf{O}' = \begin{pmatrix} Q \cdot \mathrm{round}\!\left(\dfrac{v_x}{Q}\right) \\[6pt] 0 \\[6pt] Q \cdot \mathrm{round}\!\left(\dfrac{v_z}{Q}\right) \end{pmatrix}, \qquad Q = 128.0\text{ m}$$

世界坐标与求解器局部单精度坐标之间的双射变换（`world_to_local` / `local_to_world`）为：

$$\mathbf{p}_{\text{local}} = \mathrm{f32}(\mathbf{p}_{\text{world}} - \mathbf{O}), \qquad \mathbf{p}_{\text{world}} = \mathbf{O} + \mathrm{f64}(\mathbf{p}_{\text{local}})$$

当 `RapierBackend::maybe_rebase_origin` 检测到 $\|\mathrm{f32}(\mathbf{O} - \mathbf{O}')\|_2^2 \ge 10^{-4}$ 时，对所有现存刚体施加统一刚性平移而不唤醒休眠孤岛（`wake_up = false`）：

$$\mathbf{t}_i^{\text{new}} = \mathbf{t}_i^{\text{old}} + \mathrm{f32}(\mathbf{O} - \mathbf{O}'), \qquad \mathbf{O} \leftarrow \mathbf{O}'$$

**数值保障与精度分析**：由于重基后局部坐标满足 $\|\mathbf{p}_{\text{local}}\|_{xz} \le 256\text{ m}$，IEEE-754 `f32`（23 位尾数）的最坏分辨率被严格界定在 $256 \times 2^{-23} \approx 3.05 \times 10^{-5}\text{ m}$（$< 0.04\text{ mm}$），且 $R = 2Q$ 的迟滞带确保角色在 $128\text{ m}$ 网格边界往复穿越时不会发生高频抖动重基。`RapierBackend` 与 `QueryWorld` 共用同一 `next_origin` 函数，保证求解器与查询树的局部坐标系始终同步。

---

### 3.2 Rapier 固定步长半隐式欧拉积分、冲量约束与迟滞按需 CCD

#### 3.2.1 固定步长动力学积分与接触冲量约束

`PhysicsThread` 以全局固定步长 $\Delta t = \texttt{FIXED\_DT} = \frac{1}{60}\text{ s}$ 驱动 `RapierBackend::advance`，默认重力 $\mathbf{g} = (0, -9.81, 0)^\top\text{ m/s}^2$，动态刚体默认线性阻尼 $c_{\text{lin}} = 0.08$、角阻尼 $c_{\text{ang}} = 0.15$。每个子步在 `PhysicsPipeline::step` 内执行半隐式（辛）欧拉积分与投影高斯-赛德尔（PGS）序列化冲量约束求解：

$$\mathbf{v}_i^{k+\frac{1}{2}} = \frac{\mathbf{v}_i^k + \Delta t\,\mathbf{g} + m_i^{-1}\mathbf{J}_{\text{ext}}}{1 + c_{\text{lin}}\Delta t}, \qquad \boldsymbol{\omega}_i^{k+\frac{1}{2}} = \frac{\boldsymbol{\omega}_i^k + \mathbf{I}_i^{-1}\boldsymbol{\tau}_{\text{ext}}\Delta t}{1 + c_{\text{ang}}\Delta t}$$

对接触流形法向非穿透约束 $\mathbf{J}_n \mathbf{v} + b \ge 0$、库仑摩擦锥 $\|\boldsymbol{\lambda}_t\|_2 \le \mu \lambda_n$ 及球形关节双边约束求解冲量乘子 $\boldsymbol{\lambda}$ 后更新广义速度与位姿：

$$\mathbf{v}^{k+1} = \mathbf{v}^{k+\frac{1}{2}} + \mathbf{M}^{-1}\mathbf{J}^\top \boldsymbol{\lambda}, \qquad \mathbf{x}^{k+1} = \mathbf{x}^k + \Delta t\,\mathbf{v}^{k+1}$$

#### 3.2.2 速度迟滞按需 CCD（On-Demand Hysteresis CCD）

连续碰撞检测（CCD）需要扫掠计算碰撞时间（TOI），对静止或慢速刚体代价高昂。`RapierBackend::prepare_dynamic_bodies_for_step` 采用双阈值迟滞开关（`CCD_ENABLE_SPEED_SQ = 64.0` 对应 $8\text{ m/s}$，`CCD_DISABLE_SPEED_SQ = 25.0` 对应 $5\text{ m/s}$）：

$$\mathrm{CCD}_i^{k+1} = \begin{cases} \text{true}, & \|\mathbf{v}_i\|_2^2 > 64.0\text{ m}^2/\text{s}^2 \\[4pt] \text{false}, & \|\mathbf{v}_i\|_2^2 < 25.0\text{ m}^2/\text{s}^2 \\[4pt] \mathrm{CCD}_i^k, & 25.0 \le \|\mathbf{v}_i\|_2^2 \le 64.0 \end{cases}$$

同时在 `spawn_bodies` 阶段若初始线速度满足 $\|\mathbf{v}_0\|_2^2 > 64.0$ 即刻开启 CCD，避免高速投射物在首帧穿墙。

#### 3.2.3 多子步运动学插值与质心刷新

当一帧包含 $N > 1$ 个固定子步时（如低帧率或离线渲染），`RapierBackend::advance` 不允许运动学平台在第一个子步瞬移完整帧位移并在后续子步停滞，而是使用与 `QueryWorld` 共享的 `substep_pose` 对第 $i \in \{1,\dots,N\}$ 步做线性+球面线性插值（`try_lerp_slerp`，容差 $10^{-6}$）：

$$\mathbf{t}_i = \left(1 - \frac{i}{N}\right)\mathbf{t}_{\text{start}} + \frac{i}{N}\mathbf{t}_{\text{end}}, \qquad \mathbf{q}_i = \mathrm{slerp}\!\left(\mathbf{q}_{\text{start}}, \mathbf{q}_{\text{end}}, \frac{i}{N}\right)$$

若 $N = 0$（如编辑器暂停时拖拽平台），`advance` 直接将运动学刚体位姿置为目标位姿，避免恢复播放时因位移差产生虚假弹射速度。此外，针对 Rapier 0.22 在步末不自动刷新位置驱动运动学刚体世界质心的问题，`refresh_kinematic_mass_properties` 在每步检查：

$$\mathbf{c}_{\text{world}} = \mathbf{T}_{\text{body}} \cdot \mathbf{c}_{\text{local}} \neq \mathbf{c}_{\text{cached}} \implies \text{recompute\_mass\_properties\_from\_colliders}$$

防止陈旧质心在计算 $\mathbf{v}(\mathbf{p}) = \mathbf{v} + \boldsymbol{\omega}\times(\mathbf{p}-\mathbf{c})$ 时引入随平移距离增长的虚假力臂。

---

### 3.3 对称碰撞过滤、接触冲量观测与单步聚合

#### 3.3.1 跨后端一致的碰撞过滤规则

`RapierBackend`（[contacts.rs](../../crates/engine-physics/src/rapier_backend/contacts.rs) 的 `OwnerFilterHooks`）与 `QueryWorld`（[query.rs](../../crates/engine-physics/src/query.rs) 的 `ResolvedFilter`）强制执行完全一致的双重过滤条件：对于碰撞对 $(A, B)$，设其碰撞组成员掩码与接收掩码分别为 $(M_A, F_A)$、$(M_B, F_B)$，骨骼所属角色实体分别为 $o_A, o_B \in \mathrm{Option}\langle\texttt{EntityId}\rangle$，当且仅当满足下式时允许交互：

$$\bigl(o_A \neq B\bigr) \land \bigl(o_B \neq A\bigr) \land \bigl(o_A = \emptyset \lor o_A \neq o_B\bigr) \land \bigl((M_A \mathbin{\&} F_B) \neq 0\bigr) \land \bigl((M_B \mathbin{\&} F_A) \neq 0\bigr)$$

此规则屏蔽了角色胶囊与自身物理骨骼代理以及同属兄弟骨骼之间的自碰撞，同时完整保留跨角色肢体碰撞与图层掩码过滤。

#### 3.3.2 求解期接触点重建与反弹前趋近速度

接触反弹可能在窄相阶段结束前将物体分离，因此 `Contacts` 实现 `EventHandler::handle_contact_force_event` 在求解流形尚存时记录接触。在复合碰撞体（`Compound`）存在多个子流形点时，选取单点冲量最大者 $(m^*, p^*)$，计算世界空间接触中点：

$$\mathbf{p}_{\text{local}} = \bigl(\mathbf{T}_{\text{col1}} \cdot \mathbf{T}_{\text{sub1}}\bigr)\mathbf{p}_{\text{local1}} + \tfrac{1}{2} d\,\mathbf{n}, \qquad \mathbf{p}_{\text{world}} = \mathbf{O} + \mathrm{f64}(\mathbf{p}_{\text{local}})$$

由于求解完成后动态体速度已包含弹性恢复（restitution），`prepare_dynamic_bodies_for_step` 在每步求解前快照 `DynamicSample { pose, center, velocity }`。接触记录时对动态体取求解前快照计算接触点处入射速度，对运动学体取当前步解析速度：

$$\mathbf{v}_A(\mathbf{p}) = \mathbf{v}_{A,0} + \boldsymbol{\omega}_{A,0} \times (\mathbf{p}_{\text{local}} - \mathbf{c}_{A,0}), \qquad \mathbf{v}_B(\mathbf{p}) = \mathbf{v}_{B,0} + \boldsymbol{\omega}_{B,0} \times (\mathbf{p}_{\text{local}} - \mathbf{c}_{B,0})$$

$$v_{n,A} = \mathbf{v}_A(\mathbf{p}) \cdot \mathbf{n}, \qquad v_{n,B} = -\mathbf{v}_B(\mathbf{p}) \cdot \mathbf{n}, \qquad v_{\text{closing}} = v_{n,A} + v_{n,B}, \qquad J = F \cdot \Delta t$$

#### 3.3.3 `StepImpulses` 跨子步峰值统计与触发冲量区

为了避免 $30\text{ Hz}$ 下单帧运行 $N=2$ 个物理子步将持续接触力翻倍，`StepImpulses` 按单步编号 $k \in \{1,\dots,N\}$ 分别求和 $I_k = \sum_{c:\,\text{substep}=k} J_c$，并分离输出峰值与末步状态：

$$I_{\text{peak}} = \max_{1 \le k \le N} I_k, \qquad I_{\text{last}}(N) = \begin{cases} \text{None}, & N = 0 \\ \text{Some}(I_N), & \text{末步存在接触} \\ \text{Some}(0), & N > 0 \text{ 且末步无接触（已脱离）} \end{cases}$$

对于通用触发冲量区（`trigger_zones`，如弹跳板或加速带），`process_post_step_contacts_and_triggers` 对与之接触的动态刚体施加速度修正：竖直方向采用防重复叠加的 $0.6$ 阈值覆写（当 $I_y > 10^{-4}$ 且 $v_y < 0.6 I_y$ 时令 $v_y \leftarrow I_y$，向下同理），水平方向采用速度叠加 $(v_x, v_z) \leftarrow (v_x + I_x, v_z + I_z)$，并产生 `TriggerEvent`。

---

### 3.4 球形关节角电机映射与运动学父锚点投影

[src/rapier_backend/joints.rs](../../crates/engine-physics/src/rapier_backend/joints.rs) 负责角色物理骨骼链（Physical Animation / Ragdoll）所需的球形关节与 PD 伺服电机：

1. **球形关节与角限位**：为 `(parent, child)` 创建禁用彼此碰撞的 `SphericalJointBuilder`，可选将 `angular_limit` 钳位至 $[0, \pi]$ 施加到 `AngX/AngY/AngZ` 三轴的对称范围 $[-\theta_{\lim}, +\theta_{\lim}]$。
2. **四元数半球规整与 Rapier 0.22 电机角坐标**：对 `JointDrive` 的目标相对旋转 $\mathbf{q} = (q_x, q_y, q_z, q_w)$，先规整到正实部半球以走最短弧：

$$\tilde{\mathbf{q}} = \begin{cases} -\mathbf{q}, & q_w < 0 \\ \mathbf{q}, & q_w \ge 0 \end{cases}$$

随后按 Rapier 0.22 角位置电机内部误差坐标系计算三轴目标角：

$$\alpha_k = 2 \arcsin\bigl(\mathrm{clamp}(\tilde{q}_k, -1, 1)\bigr), \qquad k \in \{x, y, z\}$$

当 $k_p \le 0$ 且 $k_d \le 0$ 时彻底移除 `motor_axes` 并将最大力矩设为 $0$，保证无阻尼自由摆动；否则设刚度 $\max(k_p, 0)$、阻尼 $\max(k_d, 0)$ 并唤醒子刚体。
3. **运动学父锚点硬投影（`project_kinematic_anchors`）**：当父体是动画驱动的 `BodyKind::Kinematic` 而子体是 `BodyKind::Dynamic` 时，父体具有无穷大有效质量，不能分担迭代求解器的位置误差。每步在 CCD 与接触解算后，按 `entity.to_u64()` 确定性排序，计算世界局部锚点偏差与锚点速度偏差：

$$\mathbf{p}_{\text{fixed}} = \mathbf{T}_{\text{parent}}\mathbf{a}_1, \qquad \mathbf{p}_{\text{free}} = \mathbf{T}_{\text{child}}\mathbf{a}_2, \qquad \mathbf{e} = \mathbf{p}_{\text{fixed}} - \mathbf{p}_{\text{free}}$$

若 $\|\mathbf{e}\|_2^2 > 10^{-8}$，直接将位置与线速度投影回约束流形，同时完全保留子刚体的自由角旋转：

$$\mathbf{x}_{\text{child}} \leftarrow \mathbf{x}_{\text{child}} + \mathbf{e}, \qquad \mathbf{v}_{\text{child}} \leftarrow \mathbf{v}_{\text{child}} + \bigl(\mathbf{v}_{\text{parent}}(\mathbf{p}_{\text{fixed}}) - \mathbf{v}_{\text{child}}(\mathbf{p}_{\text{free}})\bigr)$$

---

### 3.5 双分区 `Qbvh` 空间查询与运动学多子步 Swept AABB

`QueryWorld`（[src/query.rs](../../crates/engine-physics/src/query.rs)）将碰撞代理严格划分为两棵独立的 4-叉 SIMD 层次包围盒树（`parry3d::partitioning::Qbvh<u32>`）：

- `statics: ProxyPartition`：仅存放 `BodyKind::Static`。动态刚体写回与角色移动**永远不会置脏静态树**，免除大规模静态地形/建筑几何的无效 refit 与重平衡。
- `dynamics: ProxyPartition`：存放 `BodyKind::Kinematic` 与 `BodyKind::Dynamic`。

**懒惰重拟合与摊还重平衡**：修改代理时仅标记 `dirty = true` 并累计 `edits_since_rebalance`；在编辑边界调用 `refit()` 时以膨胀裕度 $\epsilon_{\text{pad}} = 0.01\text{ m}$ 执行 `Qbvh::refit`。仅当发生结构性增删（`rebalance_needed = true`）或累计编辑次数达到阈值 `REBALANCE_EDIT_THRESHOLD = 64` 时才触发 `Qbvh::rebalance(0.01, ...)`。删除采用 `Vec::swap_remove` 保持 $O(1)$ 紧凑存储并同步更新 `by_entity` 哈希映射。

**多子步运动学 Swept AABB**：在含 $N > 1$ 个子步的帧内，`QueryWorld::sync_inputs` 为每个发生位姿变化的 `Kinematic` 代理预采样 $N-1$ 个中间位姿 $\mathbf{T}_m = \mathrm{substep\_pose}(\mathbf{T}_{\text{old}}, \mathbf{T}_{\text{new}}, m+1, N)$（$m = 0,\dots,N-2$）存入扁平缓冲 `samples`，并将其在 `Qbvh` 中的宽相包围盒取为全子步并集：

$$\mathrm{AABB}_{\text{swept}} = \mathrm{AABB}(\mathbf{T}_{\text{final}}) \cup \bigcup_{m=0}^{N-2} \mathrm{AABB}(\mathbf{T}_m)$$

执行具体查询时，`QueryView::at_substep(i)` 或 `SubstepQuery` 通过 `PartitionParts::map_typed_part_at` 在窄相阶段精确切出对应子步位姿 $\mathbf{T}_i$，使得角色在快速移动平台上进行多子步 Sweep-and-Slide 时，每一子步看到的平台位姿与 `RapierBackend::advance` 完全一致。

**四大空间查询原语与复杂度**（设静态树规模 $N_s$、动态树规模 $N_d$，平均复杂度 $O(\log N_s + \log N_d)$）：

1. **射线查询（`raycast_filtered`）**：先查静态分区，再将命中距离作为收紧上界 `limit = hit_toi` 查动态分区（`RayCompositeShapeToiAndNormalBestFirstVisitor`）。返回米制距离 `toi` 与双精度世界命中点 $\mathbf{p}_{\text{hit}} = \mathbf{o}_{\text{world}} + \hat{\mathbf{d}} \cdot \text{toi}$。
2. **胶囊体/球体扫掠（`sweep_capsule_filtered` / `sweep_sphere`）**：当位移长度 $\|\Delta \mathbf{p}\|_2 < 10^{-6}$ 时直接返回 `None`。调用 `TOICompositeShapeShapeBestFirstVisitor`（配置 `target_distance = 0.005 m`、`stop_at_penetration = false`、`compute_impact_geometry_on_penetration = true`），归一化返回比例碰撞时间：

$$\text{toi}_{\text{frac}} = \frac{t_{\text{hit}}}{\|\Delta \mathbf{p}\|_2} \in [0, 1], \qquad \mathbf{p}_{\text{hit}} = \mathbf{O} + \mathrm{f64}(\mathbf{w}_1)$$

3. **球体重叠查询（`overlap_sphere_filtered`）**：宽相使用 `BoundingVolumeIntersectionsVisitor` 深度遍历两分区，窄相调用精确 `intersection_test`，最后按 `EntityId::to_u64()` 排序保证结果完全确定。
4. **地面支撑查询（`PhysicsSceneQuery::support`）**：从脚底上方 $h_{\text{up}}$ 向下发射长度 $h_{\text{up}} + h_{\text{down}}$ 的射线，并按可行走坡度法线阈值过滤：

$$\mathbf{n} \cdot \mathbf{u}_y = n_y \ge 0.65 \iff \theta_{\text{slope}} \le \arccos(0.65) \approx 49.46^\circ$$

---

### 3.6 异步物理线程、`PhysicsStamp` / `QueryStamp` 隔离与展示插值

`PhysicsThread`（[src/thread.rs](../../crates/engine-physics/src/thread.rs)）采用单在途请求（`in_flight: bool`）+ 双有界通道（容量为 1）的流水线模型：

- **零分配缓冲回收**：后台线程计算完毕后清空 `PhysicsInputBuffer` 并随 `PhysicsOutputBuffer` 一并回传；主线程分别通过 `take_recycled_input()` 和 `recycle_output()` 复用已分配的 `Vec` 容量，消除稳态堆分配。
- **休眠刚体增量过滤**：`RapierBackend::write_outputs` 维护 `awake_last_step: HashSet<EntityId>`，先按 `entity.to_u64()` 排序动态实体；对处于休眠态的刚体，仅在其首次进入休眠的帧输出最后一次定态变换，此后跳过写出，大幅降低大场景静止刚体的写回开销。
- **展示插值 vs 权威仿真位姿**：`PhysicsOutputBuffer` 成对保存末子步前位姿 `previous_dynamic` 与当前权威位姿 `dynamic_transforms`，并附带时间戳 `PhysicsStamp { submission_frame, steps }`。
  - **渲染展示**调用 `PhysicsOutputBuffer::display_pose(i)` 使用 `alpha = stamp.steps.alpha.clamp(0.0, 1.0)` 插值：

$$\mathbf{p}_{\text{display}} = \mathrm{lerp}(\mathbf{p}_{\text{prev}}, \mathbf{p}_{\text{curr}}, \alpha), \qquad \mathbf{q}_{\text{display}} = \mathrm{slerp}(\mathbf{q}_{\text{prev}}, \mathbf{q}_{\text{curr}}, \alpha)$$

  - **玩法逻辑与 `QueryWorld::sync_dynamics`** 严禁写入插值展示位姿，始终消费未插值的权威仿真位姿 `dynamic_transforms`；瞬移（`teleports`）会清空 `rec.previous`，使插值立刻重置到瞬移落点。

---

## 4. 运行时逻辑与执行流程

### 4.1 单帧异步流水线与读写隔离时序

在 `engine-runtime` 的一帧调度中，`QueryWorld` 的同步写入边界由 Rust 借用检查与 `SceneQueries::writer()`（内部 `Arc::get_mut`）双重强制保护；后台 `PhysicsThread` 与下一帧的渲染提取/流式加载完全重叠执行：

```mermaid
sequenceDiagram
    participant RT as EngineRuntime (主线程)
    participant QW as QueryWorld (同步双分区 Qbvh)
    participant MV as Mover 与 UAF 工作线程池
    participant PT as PhysicsThread (RapierBackend)

    RT->>PT: collect_previous_output() 收割第 N-1 帧结果
    PT-->>RT: PhysicsOutputBuffer (PhysicsStamp = N-1) + 回收 InputBuffer
    RT->>QW: sync_dynamics(&out) 仅更新动态刚体分区
    RT->>RT: writeback_physics() 写入权威 Transform 与 display_pose(alpha)
    RT->>QW: sync_inputs(&frame.physics, steps) 应用流式增删与平台多子步插值
    Note over RT,QW: 生成 QueryStamp = N，Arc::clone 只读共享
    RT->>MV: 分发只读 QueryView 并发执行 NpcMover 与 UAF
    MV->>QW: at_substep(i) 并发 raycast / sweep_capsule / support
    MV-->>RT: 产出角色位姿、胶囊变更与骨骼目标写入 frame.physics
    Note over RT,QW: 所有只读 QueryView 已销毁，Arc 引用计数归 1
    RT->>QW: sync_query_edits() 发布角色与物理骨骼增量编辑
    RT->>PT: submit_step(frame.physics, FrameTime) 投递第 N 帧任务
    Note over PT: 后台线程与主线程渲染提取并行执行 N 个固定子步
```

### 4.2 `RapierBackend::step` 单子步内部流水线

```mermaid
flowchart TD
    A["sync_inputs (原点重基 / 增删刚体与关节 / 掩码 / 目标位姿)"] --> B{"steps 步数判断"}
    B -- "steps == 0" --> Z["运动学刚体直接对齐 next_position (防暂停后弹射)"]
    B -- "steps == 1" --> D["执行单步 step(FIXED_DT)"]
    B -- "steps > 1" --> C["按 i = 1..=steps 调用 substep_pose 插值运动学目标"]
    C --> D
    D --> E["prepare_dynamic_bodies_for_step (快照 DynamicSample & 迟滞 CCD 切换)"]
    E --> F["PhysicsPipeline::step (OwnerFilterHooks 过滤 & Contacts 实时冲量采集)"]
    F --> G["refresh_kinematic_mass_properties (刷新运动学世界质心)"]
    G --> H["process_post_step_contacts_and_triggers (零冲量接触补录 & 触发区速度修正)"]
    H --> I["project_kinematic_anchors (运动学父关节锚点位置与速度硬投影)"]
    I --> J{"是否完成全部 steps?"}
    J -- "否" --> C
    J -- "是" --> K["write_outputs (按 EntityId 排序, 过滤稳态休眠体, 写入 PhysicsOutputBuffer)"]
```

> **调试单步模式（`TimeMode::SingleStep`）**：当 `engine-runtime` 处于单步调试模式时，`submit_physics` 在投递后立即同步调用 `receive_physics` 与 `publish_feedback`，充当内存栅栏直接发布当帧动力学结果，并在下一帧通过 `single_step_consumed` 标记清零瞬态接触事件以防重复触发。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入与下游输出契约

| 方向 | 对接模块 | 契约类型 / 接口 | 语义与同步保证 |
| :--- | :--- | :--- | :--- |
| **上游输入** | `engine-core` | `EntityId`、`FIXED_DT`、`FrameTime`、`StepPlan`、`PhysicsStamp`、`QueryStamp` | 全局统一 $60\text{ Hz}$ 步进计划与双时间戳语义 |
| **上游输入** | `engine-assets` | `ColliderShape` | 不可变几何描述，在构建 `PhysicsShape(SharedShape)` 时一次性转换，供求解器与查询树零拷贝共享 |
| **上游输入** | `engine-runtime` | `PhysicsInputBuffer`、`SceneQueries` | `PhysicsBindings`、`NpcMover`、`PhysicalPose` 三个阶段向帧缓冲追加指令；`SceneQuery` / `CharacterQueries` / `BoneQueries` 阶段同步提交给 `QueryWorld` |
| **下游输出** | `engine-mover` | `PhysicsSceneQuery`、`SubstepQuery`、`SweepHit`、`BodyKind`、`QueryFilter` | `engine-mover` 仅依赖只读空间查询 trait 与结果结构，不直接接触 `RapierBackend` 或 `PhysicsThread` |
| **下游输出** | `engine-runtime` | `PhysicsOutputBuffer`、`ContactEvent`、`StepImpulses`、`TriggerEvent` | `PhysicsReceive` / `PhysicsFeedback` / `PhysicsWriteback` 消费动力学结果、筛选有效入射撞击（`MIN_APPROACH_MPS = 1.0`）喂给 `UafInstance`，并更新渲染展示位姿 |

### 5.2 编排顺序与 CI 架构依赖边界

在 `engine-runtime` 默认系统图（[builtin.rs](../../crates/engine-runtime/src/runtime/graph/builtin.rs)）中，物理相关节点的确定性拓扑链为：

`PhysicsReceive` $\rightarrow$ `PhysicsFeedback` / `PhysicsWriteback` $\rightarrow$ `WorldStreaming` $\rightarrow$ `PhysicsBindings` $\rightarrow$ `SceneQuery` $\rightarrow$ `NpcMover` $\rightarrow$ `CharacterQueries` $\rightarrow$ `EvaluateAnimation` $\rightarrow$ `PhysicalPose` $\rightarrow$ `BoneQueries` $\rightarrow$ `PhysicsSimulation` $\rightarrow$ `AnimationPostPhysics`。

根据 CI 边界守卫测试 [crates/engine-runtime/tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs)（测试函数 `feature_packages_do_not_import_their_consumers_or_peers`）：
- `engine-physics` **禁止**依赖任何 `scene-*` crate；
- `engine-world` **禁止**依赖 `engine-physics`（世界存储不得反向引入物理执行器）；
- `engine-uaf` 的生产 `[dependencies]` **禁止**依赖 `engine-physics`（动画求值必须通过 `engine-core` 运动契约与 `engine-runtime` 桥接解耦）；
- `engine-mover` 允许依赖 `engine-physics`，但仅限于消费 `PhysicsSceneQuery` / `SubstepQuery` / `BodyKind` / `SweepHit` 等查询侧契约。

---

## 6. 验证命令与测试覆盖

### 6.1 验证命令

```powershell
# 运行 engine-physics 全量单元测试与线程集成测试
cargo test -p engine-physics

# 单独验证 QueryWorld 双分区与碰撞过滤一致性
cargo test -p engine-physics query::tests

# 单独验证 RapierBackend 关节投影、反弹冲量与兄弟骨骼过滤
cargo test -p engine-physics rapier_backend::tests

# 单独验证 PhysicsThread 双缓冲、插值、触发区与 LWC 浮动原点
cargo test -p engine-physics thread::tests

# 运行工作区生产依赖边界 CI 检查
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 当前测试覆盖矩阵

| 测试文件 | 测试用例 | 验证核心不变量 |
| :--- | :--- | :--- |
| [src/activation.rs](../../crates/engine-physics/src/activation.rs) | `physics_activation_hysteresis_separates_body_and_query_bands` | 刚体（128–144 m）与静态查询（192–224 m）双迟滞带及多原点激活判定 |
| [src/backend.rs](../../crates/engine-physics/src/backend.rs) | `impact_is_peak_of_step_sums_and_a_zero_step_is_not_a_release` | `StepImpulses` 单步求和、跨步取峰值以及零步不误判释放 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `zero_step_spawn_move_resize_rebase_remove_and_reuse_slot` | 零步帧增删改形状、$8\times 10^6\text{ m}$ 级 LWC 重基与 `swap_remove` 槽位复用 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `platform_steps_match_the_solver_path_and_ignore_owned_bones` | 多子步平台轨迹与求解器一致、同属骨骼被查询排除 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `dynamics_only_import_the_completed_gameplay_pose` | `sync_dynamics` 仅导入已完成权威动态位姿，不覆盖静态/运动学或混入展示插值 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `a_blocked_solver_does_not_block_queries_or_new_edits` | 后台求解线程完全阻塞时，同步编辑与 4 线程并发 `QueryView` 零阻塞 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `rapier_and_query_world_agree_on_collision_filters_and_bone_owners` | `RapierBackend` 与 `QueryWorld` 对骨骼属主排除、跨角色碰撞和 `CollisionGroups` 掩码完全等价 |
| [src/query/tests.rs](../../crates/engine-physics/src/query/tests.rs) | `dynamic_updates_do_not_dirty_static_partition` | 动态刚体更新绝对不置脏静态 `Qbvh` 分区 |
| [src/rapier_backend/tests.rs](../../crates/engine-physics/src/rapier_backend/tests.rs) | `moving_joint_velocity_is_independent_of_distance_and_rebasing` | 长距离平移与反复原点重基下运动学锚点速度与子体追踪误差 $< 1\text{ mm}$ |
| [src/rapier_backend/tests.rs](../../crates/engine-physics/src/rapier_backend/tests.rs) | `rebound_reports_incoming_speed_and_solved_impulse` | 弹性反弹报告反弹前真实趋近速度（$3\text{ m/s}$）而非反弹后速度 |
| [src/rapier_backend/tests.rs](../../crates/engine-physics/src/rapier_backend/tests.rs) | `zero_stiffness_and_damping_drive_swings_freely_and_negative_w_converges` | 零刚度/阻尼完全释放电机；负 $w$ 目标四元数走最短弧收敛 |
| [src/rapier_backend/tests.rs](../../crates/engine-physics/src/rapier_backend/tests.rs) | `sibling_bones_do_not_self_collide` | 同属角色兄弟骨骼间不产生自碰撞接触 |
| [src/thread.rs](../../crates/engine-physics/src/thread.rs) | `interpolation_uses_final_substep_and_resets_on_teleport` | 双子步插值取末步起止对，瞬移与原点重基立刻复位插值 |
| [src/thread.rs](../../crates/engine-physics/src/thread.rs) | `rapier_double_buffered_fall_and_spring_bounce` | 异步线程自由落体、世界坐标接触、触发冲量区弹跳及零步帧不重放接触 |
| [src/thread.rs](../../crates/engine-physics/src/thread.rs) | `lwc_floating_origin_and_extended_shapes_work` | LWC 坐标下的 `HeightField` / `ConvexHull` / `TriMesh` / `Compound` 仿真与查询 |
