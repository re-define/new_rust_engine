# 物理仿真、大世界坐标重基与同步查询引擎（Physics Simulation & Synchronous Query）

> **关联模块文档**：[`engine-physics`](./modules/engine-physics.md) · [`engine-mover`](./modules/engine-mover.md) · [`engine-runtime`](./modules/engine-runtime.md)  
> **关联专题文档**：[引擎时钟与因果时间戳](./engine-time.md) · [角色移动控制器](./mover.md) · [动画与物理同步契约](./animation-physics-sync.md)

---

## 1. 模块角色与架构定位

[`crates/engine-physics/`](../crates/engine-physics/) 处于 `NewRustEngine` 的**核心仿真层（Core Simulation Layer）**，为上层角色控制器（`engine-mover`）与运行时编排器（`engine-runtime`）提供**彻底读写分离的两套物理服务**：

1. **同步只读空间查询引擎（`QueryWorld` + `QueryView`）**：归属游戏主线程（写入）与受限并发工作线程池（只读共享），维护**静态 / 动态双分区 4-叉 SIMD `Qbvh<u32>`**，为角色胶囊扫掠、攀爬翻越探测与地面支撑提供**当前帧 $N$ 零延迟、零锁竞争、且按固定子步精确插值**的空间查询；
2. **异步刚体与关节动力学求解器（`PhysicsThread` + `RapierBackend`）**：运行在独立操作系统线程 `"engine-physics-thread"` 上，基于 `rapier3d`（0.22）以全局 $60\text{ Hz}$ 固定步长执行确定性刚体动力学、库仑摩擦接触、速度迟滞按需 CCD、球形关节角电机伺服、运动学父锚点硬投影以及通用触发冲量区。

**核心隔离原则**：`engine-physics` 不持有 ECS `World`，不感知角色控制器或动画图状态；游戏侧 `QueryWorld` 与后台 `RapierBackend` 之间**唯一共享的内存对象是不可变引用计数的碰撞形状 `PhysicsShape(SharedShape)`**，其余状态全部经由容量复用的双缓冲值包（`PhysicsInputBuffer` / `PhysicsOutputBuffer`）交接，从结构上根除锁竞争与读写撕裂。

---

## 2. 核心文件布局与源码索引

| 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`crates/engine-physics/Cargo.toml`](../crates/engine-physics/Cargo.toml) | Crate 清单 | 仅依赖 `engine-core`、`engine-assets`、`glam`、`rapier3d`、`crossbeam-channel`、`anyhow` |
| [`crates/engine-physics/src/lib.rs`](../crates/engine-physics/src/lib.rs) | 公共门面导出 | 重导出 `PhysicsBackend`、`PhysicsSceneQuery`、`SubstepQuery`、`QueryWorld`、`QueryView`、`RapierBackend`、`PhysicsThread`、`PhysicsShape` |
| [`crates/engine-physics/src/backend.rs`](../crates/engine-physics/src/backend.rs) | `BodyKind`、`PhysicsBodySpawn`、`ContactEvent`、`StepImpulses`、`TriggerEvent`、`SweepHit`、`JointLink`、`JointDrive`、`PhysicsInputBuffer`、`PhysicsOutputBuffer`、`QueryFilter`、`PhysicsSceneQuery`、`SubstepQuery` | 物理仿真与查询侧完整值语义契约 |
| [`crates/engine-physics/src/geometry.rs`](../crates/engine-physics/src/geometry.rs) | `PhysicsShape`、`LWC_ORIGIN_QUANT_M(128.0)`、`LWC_REBASE_THRESHOLD_M(256.0)`、`next_origin`、`world_to_local`、`local_to_world`、`substep_pose` | 7 种碰撞形状构建、LWC 量化浮动原点与多子步位姿插值 |
| [`crates/engine-physics/src/query.rs`](../crates/engine-physics/src/query.rs)、[`query/tests.rs`](../crates/engine-physics/src/query/tests.rs) | `QueryWorld`、`ProxyPartition`、`QueryView<'a>`、`ResolvedFilter` | 静态/动态双 `Qbvh`、运动学多子步 Swept AABB 与对称过滤查询 |
| [`crates/engine-physics/src/rapier_backend.rs`](../crates/engine-physics/src/rapier_backend.rs)、[`rapier_backend/tests.rs`](../crates/engine-physics/src/rapier_backend/tests.rs) | `RapierBackend`、`CCD_ENABLE_SPEED_SQ(64.0)`、`CCD_DISABLE_SPEED_SQ(25.0)`、`maybe_rebase_origin`、`advance`、`refresh_kinematic_mass_properties` | LWC 重基、多子步插值、按需迟滞 CCD、运动学质心刷新与休眠体增量写回 |
| [`crates/engine-physics/src/rapier_backend/contacts.rs`](../crates/engine-physics/src/rapier_backend/contacts.rs) | `OwnerFilterHooks`、`Contacts`、`process_post_step_contacts_and_triggers` | 同属骨骼过滤、求解期反弹前趋近速度与冲量采集、触发冲量区 |
| [`crates/engine-physics/src/rapier_backend/joints.rs`](../crates/engine-physics/src/rapier_backend/joints.rs) | `sync_joints`、`apply_joint_links`、`apply_joint_drives`、`project_kinematic_anchors` | 球形关节限位、Rapier 0.22 角电机映射与运动学父锚点硬投影 |
| [`crates/engine-physics/src/thread.rs`](../crates/engine-physics/src/thread.rs) | `PhysicsThread`、`submit_step`、`collect_previous_output`、`take_recycled_input`、`recycle_output` | 容量为 1 的双有界异步通道、零稳态堆分配缓冲复用与 `PhysicsStamp` 封签 |

---

## 3. 核心算法原理与数学推导

### 3.1 大世界坐标（LWC）128 m 量化 / 256 m 迟滞浮动原点重基

世界位置使用 IEEE-754 双精度 `DVec3`，而 `rapier3d` / `parry3d` 内部求解器与 `Qbvh` 使用单精度 `f32`。在 [`geometry.rs`](../crates/engine-physics/src/geometry.rs) 中定义水平量化步长 $Q = 128.0\text{ m}$（`LWC_ORIGIN_QUANT_M`）与重基迟滞阈值 $R = 256.0\text{ m}$（`LWC_REBASE_THRESHOLD_M`）。

设当前物理局部原点为 $\mathbf{O} = (O_x, 0, O_z)^\top$，观察者世界坐标为 $\mathbf{v} = (v_x, v_y, v_z)^\top$，水平偏离距离为：

$$
\Delta_{\text{horiz}}(\mathbf{O}, \mathbf{v}) = \sqrt{(v_x - O_x)^2 + (v_z - O_z)^2}
$$

仅当 $\mathbf{v}$ 有限且 $\Delta_{\text{horiz}} > 256.0\text{ m}$ 时，`next_origin` 计算对齐至 $128\text{ m}$ 网格的新原点（$Y$ 轴固定为 $0$，保证重力与高度场基准稳定）：

$$
\mathbf{O}' = \begin{pmatrix} Q \cdot \operatorname{round}(v_x / Q) \\[4pt] 0 \\[4pt] Q \cdot \operatorname{round}(v_z / Q) \end{pmatrix}, \qquad Q = 128.0\text{ m}
$$

世界坐标与求解器局部坐标的双射转换及全刚体零唤醒平移（`wake_up = false`）为：

$$
\mathbf{p}_{\text{local}} = \operatorname{f32}(\mathbf{p}_{\text{world}} - \mathbf{O}), \qquad \mathbf{p}_{\text{world}} = \mathbf{O} + \operatorname{f64}(\mathbf{p}_{\text{local}}), \qquad \mathbf{t}_i^{\text{new}} = \mathbf{t}_i^{\text{old}} + \operatorname{f32}(\mathbf{O} - \mathbf{O}')
$$

**数值精度与稳定性分析**：
- 任意局部坐标满足 $\|\mathbf{p}_{\text{local}}\|_{xz} \le 256\text{ m}$，单精度 `f32`（23 位尾数）最坏分辨率被严格约束在 $256 \times 2^{-23} \approx 3.05 \times 10^{-5}\text{ m}$（$< 0.04\text{ mm}$）；
- $R = 2Q$ 形成宽度 $128\text{ m}$ 的迟滞带，杜绝角色在网格线往复移动引起的高频重基；
- `RapierBackend` 与 `QueryWorld` 共用同一个 `next_origin` 函数，确保求解器与查询树局部系完全同步。

### 3.2 Rapier 固定步长仿真、按需迟滞 CCD 与多子步运动学插值

1. **半隐式欧拉积分与 PGS 冲量求解**：`PhysicsThread` 以 $\Delta t = \texttt{FIXED\_DT} = \frac{1}{60}\text{ s}$ 驱动 `RapierBackend::advance`，默认重力 $\mathbf{g} = (0, -9.81, 0)^\top\text{ m/s}^2$，动态刚体线性阻尼 $c_{\text{lin}} = 0.08$、角阻尼 $c_{\text{ang}} = 0.15$：

$$
\mathbf{v}_i^{k+\frac{1}{2}} = \frac{\mathbf{v}_i^k + \Delta t\,\mathbf{g} + m_i^{-1}\mathbf{J}_{\text{ext}}}{1 + c_{\text{lin}}\Delta t}, \qquad \mathbf{v}^{k+1} = \mathbf{v}^{k+\frac{1}{2}} + \mathbf{M}^{-1}\mathbf{J}^\top \boldsymbol{\lambda}, \qquad \mathbf{x}^{k+1} = \mathbf{x}^k + \Delta t\,\mathbf{v}^{k+1}
$$

2. **速度迟滞按需 CCD**：在 `prepare_dynamic_bodies_for_step` 中按双阈值（`CCD_ENABLE_SPEED_SQ = 64.0` $\leftrightarrow 8\text{ m/s}$、`CCD_DISABLE_SPEED_SQ = 25.0` $\leftrightarrow 5\text{ m/s}$）自动切换连续碰撞检测，高速生成体首帧即启用 CCD 防穿墙：

$$
\operatorname{CCD}_i^{k+1} = \begin{cases}
\text{true}, & \|\mathbf{v}_i\|_2^2 > 64.0 \\
\text{false}, & \|\mathbf{v}_i\|_2^2 < 25.0 \\
\operatorname{CCD}_i^k, & 25.0 \le \|\mathbf{v}_i\|_2^2 \le 64.0
\end{cases}
$$

3. **多子步运动学插值与质心刷新**：一帧含 $N > 1$ 个子步时，第 $i \in \{1, \dots, N\}$ 步使用 `substep_pose`（`try_lerp_slerp`，容差 $10^{-6}$）：

$$
\mathbf{t}_i = \left(1 - \frac{i}{N}\right)\mathbf{t}_{\text{start}} + \frac{i}{N}\mathbf{t}_{\text{end}}, \qquad \mathbf{q}_i = \operatorname{slerp}\!\left(\mathbf{q}_{\text{start}}, \mathbf{q}_{\text{end}}, \frac{i}{N}\right)
$$

   当 $N = 0$（暂停拖拽平台）时直接对齐目标位姿避免恢复播放瞬弹；每步调用 `refresh_kinematic_mass_properties` 校验世界质心 $\mathbf{c}_{\text{world}} = \mathbf{T}_{\text{body}}\mathbf{c}_{\text{local}}$，防止陈旧质心在 $\mathbf{v}(\mathbf{p}) = \mathbf{v} + \boldsymbol{\omega}\times(\mathbf{p} - \mathbf{c})$ 中引入虚假长力臂。

### 3.3 `RapierBackend` 与 `QueryWorld` 的对称碰撞过滤规则

`RapierBackend` 的 `OwnerFilterHooks`（[`contacts.rs`](../crates/engine-physics/src/rapier_backend/contacts.rs)）与 `QueryWorld` 的 `ResolvedFilter`（[`query.rs`](../crates/engine-physics/src/query.rs)）执行**完全对称的双重过滤谓词**。设物体 $A, B$ 的碰撞组成员掩码与接收掩码分别为 $(M_A, F_A)$、$(M_B, F_B)$，物理骨骼所属角色实体为 $o_A, o_B \in \mathrm{Option}\langle\texttt{EntityId}\rangle$，允许交互当且仅当：

$$
\bigl(o_A \neq B\bigr) \land \bigl(o_B \neq A\bigr) \land \bigl(o_A = \emptyset \lor o_A \neq o_B\bigr) \land \bigl((M_A \mathbin{\&} F_B) \neq 0\bigr) \land \bigl((M_B \mathbin{\&} F_A) \neq 0\bigr)
$$

该规则同时屏蔽了角色胶囊与自身物理骨骼以及同角色兄弟骨骼间的自碰撞，又完整保留了跨角色肢体接触与自定义碰撞图层语义（由单元测试 `rapier_and_query_world_agree_on_collision_filters_and_bone_owners` 强制双向对齐验证）。

### 3.4 求解期反弹前趋近速度、单步聚合与触发冲量区

![垂直反弹的反弹前趋近速度与冲量，以及角色胶囊沿墙滑动投影](./figures/impact-slide.svg)

1. **反弹前趋近速度与世界接触点重建（[`contacts.rs`](../crates/engine-physics/src/rapier_backend/contacts.rs)）**：求解前对每个动态体快照 `DynamicSample { pose, center, velocity }`；在 `EventHandler::handle_contact_force_event` 中取多流形点内最大冲量点，利用求解前快照计算反弹前真实趋近速度，杜绝弹性恢复污染入射速度：

$$
\mathbf{p}_{\text{local}} = (\mathbf{T}_{\text{col1}}\mathbf{T}_{\text{sub1}})\mathbf{p}_{\text{local1}} + \tfrac{1}{2}d\,\mathbf{n}, \qquad \mathbf{v}_A(\mathbf{p}) = \mathbf{v}_{A,0} + \boldsymbol{\omega}_{A,0}\times(\mathbf{p}_{\text{local}} - \mathbf{c}_{A,0})
$$

$$
v_{n,A} = \mathbf{v}_A(\mathbf{p})\cdot\mathbf{n}, \qquad v_{n,B} = -\mathbf{v}_B(\mathbf{p})\cdot\mathbf{n}, \qquad v_{\text{closing}} = v_{n,A} + v_{n,B}, \qquad J = F \cdot \Delta t
$$

2. **`StepImpulses` 跨子步峰值统计**：按子步编号 $k \in \{1, \dots, N\}$ 分别求和 $I_k = \sum_{\text{substep}=k} J_c$，输出峰值 $I_{\text{peak}} = \max_{1 \le k \le N} I_k$ 与末步状态 $I_{\text{last}}(N)$（$N = 0$ 时返回 `None` 而非误判脱离），避免 30 Hz 双子步将持续接触力翻倍。
3. **触发冲量区（`trigger_zones`）**：对接触触发区的动态体，竖直方向采用 $0.6$ 防重复叠加覆写（$I_y > 10^{-4} \land v_y < 0.6 I_y \implies v_y \leftarrow I_y$），水平方向叠加 $(v_x, v_z) \leftarrow (v_x + I_x, v_z + I_z)$，并产出 `TriggerEvent`。

### 3.5 球形关节角电机映射与运动学父锚点硬投影

[`joints.rs`](../crates/engine-physics/src/rapier_backend/joints.rs) 面向物理骨骼动画与布娃娃（Ragdoll）：
- **球形关节与对称角限位**：为 `(parent, child)` 创建禁用彼此碰撞的 `SphericalJointBuilder`，可选对 `AngX / AngY / AngZ` 施加对称限位 $[-\theta_{\lim}, +\theta_{\lim}]$（$\theta_{\lim} \in [0, \pi]$）；
- **四元数半球规整与 Rapier 0.22 角电机坐标**：将目标相对四元数 $\mathbf{q}$ 规整至 $q_w \ge 0$ 半球 $\tilde{\mathbf{q}}$ 后映射为三轴电机角目标：

$$
\alpha_k = 2\arcsin\bigl(\operatorname{clamp}(\tilde{q}_k, -1, 1)\bigr), \qquad k \in \{x, y, z\}
$$

  当 $k_p \le 0 \land k_d \le 0$ 时移除全部 `motor_axes` 并设最大力矩为 $0$，保证零阻尼自由摆动；
- **运动学父锚点硬投影（`project_kinematic_anchors`）**：当父体为动画驱动的 `BodyKind::Kinematic` 而子体为 `BodyKind::Dynamic` 时，父体无穷大质量无法分担求解器位置误差。每步在 CCD 与接触解算后按 `entity.to_u64()` 确定性排序，若锚点误差 $\|\mathbf{e}\|_2^2 = \|\mathbf{T}_{\text{parent}}\mathbf{a}_1 - \mathbf{T}_{\text{child}}\mathbf{a}_2\|_2^2 > 10^{-8}$，直接投影子体位置与线速度而完整保留自由角旋转：

$$
\mathbf{x}_{\text{child}} \leftarrow \mathbf{x}_{\text{child}} + \mathbf{e}, \qquad \mathbf{v}_{\text{child}} \leftarrow \mathbf{v}_{\text{child}} + \bigl(\mathbf{v}_{\text{parent}}(\mathbf{p}_{\text{fixed}}) - \mathbf{v}_{\text{child}}(\mathbf{p}_{\text{free}})\bigr)
$$

### 3.6 双分区 `Qbvh` 空间查询与运动学多子步 Swept AABB

![移动平台在相邻固定子步间的精确位移与脚底支撑射线对齐](./figures/platform-query.svg)

`QueryWorld`（[`query.rs`](../crates/engine-physics/src/query.rs)）将代理严格拆分为两棵独立的 4-叉 SIMD `Qbvh<u32>`：
- `statics: ProxyPartition`：仅存 `BodyKind::Static`；动态体更新与角色移动**绝不置脏静态树**；
- `dynamics: ProxyPartition`：存放 `BodyKind::Kinematic` 与 `BodyKind::Dynamic`；编辑边界调用 `refit(0.01)`，仅在结构性增删或累计编辑达 `REBALANCE_EDIT_THRESHOLD = 64` 时摊还重平衡 `rebalance(0.01)`。

当帧含 $N > 1$ 子步时，`QueryWorld::sync_inputs` 为移动的 `Kinematic` 代理预采样 $N-1$ 个中间位姿存入 `samples`，宽相使用全子步并集包围盒 $\mathrm{AABB}_{\text{swept}} = \mathrm{AABB}(\mathbf{T}_{\text{final}}) \cup \bigcup_{m=0}^{N-2}\mathrm{AABB}(\mathbf{T}_m)$，窄相经 `QueryView::at_substep(i)` / `SubstepQuery` 精确切出第 $i$ 子步位姿，使角色移动控制器看到的平台轨迹与 `RapierBackend` 严丝合缝。四类查询原语平均复杂度均为 $O(\log N_s + \log N_d)$：
- `raycast_filtered`：先查静态树并以命中距离收紧动态树上界；
- `sweep_capsule_filtered` / `sweep_sphere`：使用 `target_distance = 0.005 m`、`stop_at_penetration = false`，返回归一化 $\text{toi}_{\text{frac}} = t_{\text{hit}} / \|\Delta\mathbf{p}\|_2 \in [0, 1]$；
- `overlap_sphere_filtered`：按 `EntityId::to_u64()` 确定性排序输出；
- `support`：向下射线检测并校验可行走坡度法线 $n_y \ge 0.65$（$\theta_{\text{slope}} \le \arccos(0.65) \approx 49.46^\circ$）。

---

## 4. 运行时执行流程与异步/同步隔离时序

### 4.1 主线程 `QueryWorld` 与后台 `PhysicsThread` 单帧重叠流水线

```mermaid
sequenceDiagram
    participant RT as EngineRuntime (主线程 GT)
    participant QW as QueryWorld (双分区 Qbvh)
    participant WP as WorkerPool (NpcMover 与 UAF)
    participant PT as PhysicsThread (RapierBackend)

    RT->>PT: "collect_previous_output() 收割第 N-1 帧结果"
    PT-->>RT: "PhysicsOutputBuffer (PhysicsStamp N-1) + 回收 InputBuffer"
    RT->>QW: "sync_dynamics(&out) 仅刷新动态分区 (不置脏静态树)"
    RT->>RT: "writeback_physics(): 写回权威位姿与 display_pose(alpha)"
    RT->>QW: "sync_inputs(&frame.physics, steps) (流式增删 + 平台多子步采样)"
    Note over RT,QW: "签发 QueryStamp(N), Arc::clone 只读分发"
    RT->>WP: "并发分发 QueryView (NpcMover Sweep / Traversal / UAF)"
    WP->>QW: "at_substep(i) 零锁只读查询"
    WP-->>RT: "提交角色胶囊变更与物理骨骼目标至 frame.physics"
    Note over RT,QW: "工作线程 Join 完成, Arc 独占计数归 1"
    RT->>QW: "sync_query_edits() (CharacterQueries + BoneQueries)"
    RT->>PT: "submit_step(frame.physics, FrameTime) 投递第 N 帧"
    Note over PT: "后台线程与主线程渲染提取并行求解 N 个固定子步 (SingleStep 时同步等待)"
```

### 4.2 `RapierBackend::advance` 内部求解流程图

```mermaid
flowchart TD
    In["sync_inputs (128/256m 原点重基 / 增删刚体与关节 / 掩码 / 目标位姿)"] --> Mode{"steps 子步数"}
    Mode -->|"steps == 0"| Zero["运动学体直接对齐 next_position (防暂停恢复瞬弹)"]
    Mode -->|"steps >= 1"| Loop["循环 i = 1..=steps: substep_pose 插值运动学目标"]
    Loop --> Prep["prepare_dynamic_bodies_for_step (快照 DynamicSample + 迟滞 CCD 切换)"]
    Prep --> Step["PhysicsPipeline::step (OwnerFilterHooks 对称过滤 + Contacts 即时冲量采集)"]
    Step --> Mass["refresh_kinematic_mass_properties (刷新运动学世界质心)"]
    Mass --> Post["process_post_step_contacts_and_triggers (零冲量接触补录 + 触发区速度修正)"]
    Post --> Proj["project_kinematic_anchors (运动学父锚点位置与速度硬投影)"]
    Proj --> More{"是否剩余子步?"}
    More -->|"是"| Loop
    More -->|"否"| Out["write_outputs (按 EntityId 排序 + 休眠体增量过滤 -> PhysicsOutputBuffer)"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

| 方向 | 对接模块 | 契约载体 | 同步与边界约束 |
| :--- | :--- | :--- | :--- |
| **上游输入** | [`engine-core`](./modules/engine-core.md) | `EntityId`、`FIXED_DT`、`FrameTime`、`QueryStamp`、`PhysicsStamp` | 全局统一 60 Hz 步长与双因果时间戳 |
| **上游输入** | [`engine-assets`](./modules/engine-assets.md) | `ColliderShape` | 一次性转为不可变 `PhysicsShape(SharedShape)` 供双端共享 |
| **上游输入** | [`engine-runtime`](./modules/engine-runtime.md) | `PhysicsInputBuffer`、`SceneQueries`、`BodyBindings` | 汇总 World 流式事件、`FastGeoPage` 静态代理键（`1 << 63`）、角色胶囊与物理骨骼目标 |
| **下游输出** | [`engine-mover`](./modules/engine-mover.md) | `PhysicsSceneQuery`、`SubstepQuery`、`SweepHit`、`BodyKind` | 仅消费只读查询 trait，不持有可变物理状态或接触 `RapierBackend` |
| **下游输出** | [`engine-runtime`](./modules/engine-runtime.md) $\to$ [`engine-uaf`](./modules/engine-uaf.md) | `PhysicsOutputBuffer`、`ContactEvent`、`StepImpulses`、`TriggerEvent` | 过滤有效撞击（`MIN_APPROACH_MPS = 1.0`）注入 `UafInstance`，驱动 `PhysicalPose` 骨骼混合 |

CI 边界守卫（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）：
- `engine-world` 严禁依赖 `engine-physics`；
- `engine-uaf` 生产依赖严禁依赖 `engine-physics`；
- `engine-physics` 严禁依赖任何 `scene-*` crate。

---

## 6. 验证命令

```powershell
# 运行 engine-physics 全量单元测试与多线程集成测试
cargo test -p engine-physics

# 定向验证双分区 QueryWorld 与 RapierBackend 碰撞过滤对称性
cargo test -p engine-physics query::tests

# 定向验证关节锚点硬投影、反弹前趋近速度与兄弟骨骼无自碰撞
cargo test -p engine-physics rapier_backend::tests

# 定向验证异步双缓冲、末子步展示插值、触发冲量区与 LWC 浮动原点
cargo test -p engine-physics thread::tests

# 验证 CI 模块依赖边界
cargo test -p engine-runtime --test module_boundaries
```
