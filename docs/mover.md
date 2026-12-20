# 角色运动控制系统（Character Locomotion & Mover）

> **关联模块文档**：[`engine-mover`](./modules/engine-mover.md) · [`engine-physics`](./modules/engine-physics.md) · [`engine-uaf`](./modules/engine-uaf.md) · [`engine-runtime`](./modules/engine-runtime.md)  
> **关联专题文档**：[引擎时钟与因果时间戳](./engine-time.md) · [物理仿真与同步查询](./physics.md) · [统一动画框架 UAF](./uaf.md) · [动画与物理同步契约](./animation-physics-sync.md)

---

## 1. 模块角色与架构定位

[`crates/engine-mover/`](../crates/engine-mover/) 位于 `NewRustEngine` 的**角色运动仿真层（Character Locomotion Layer）**，架构对标 Unreal Engine Mover 2.0，为玩家与所有活跃 NPC 提供**确定性、可回滚、帧率无关的 $60\text{ Hz}$ 固定步长运动控制与碰撞裁决**：

1. **纯数据状态机与完整检查点回滚（`MoverSyncState` / `MoverCheckpoint`）**：双精度 LWC 位置（`DVec3`）、朝向、速度、当前模式、地面支撑、多段跳计数、活跃攀爬路径、未消费按键边沿、叠加层定时器与动作游标全部支持快照与无损恢复；
2. **互斥基础模式（`MovementMode`）与开放 `ModeId`**：内置 `WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode`（`VAULTING` / `MANTLING`），并在 `FIRST_CUSTOM = 1024` 之上提供编译期 FNV-1a 开放命名空间扩展游泳、飞行、载具、攀爬等自定义模式；
3. **限时可堆叠叠加层（`LayeredMove`）与三态混合代数（`MixMode`）**：在基础模式之上以 `Additive / Override / Blend(w)` 叠加冲刺（`DashMove`）、击退、风场推力等临时效果，到期自动退栈；
4. **权威胶囊碰撞裁决与实时几何攀爬探测**：消费 `engine-physics` 只读 `PhysicsSceneQuery`（按子步绑定 `SubstepQuery`）执行最多 3 轮迭代 `sweep_and_slide`、坡度/台阶自动吸附、弹簧表面冲量、滑铲头顶净空校验与四阶段二分法翻越/攀爬探测（`probe_traversal`）；
5. **零编译耦合的动画协作契约**：通过 `engine-core::motion` 的抽象 trait（`TraversalMotion`、`MotionProgram`）与 actor 局部钩子 `StepGraph`，在**零依赖 `engine-uaf`** 的前提下消费根运动、回调碰撞回执并输出局部未来轨迹预测（`TrajectoryPrediction`）。

---

## 2. 核心文件布局与源码索引

| 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`crates/engine-mover/Cargo.toml`](../crates/engine-mover/Cargo.toml) | Crate 清单 | 仅依赖 `engine-core`、`engine-physics`、`glam`、`serde`（零依赖 `engine-uaf` / `engine-world`） |
| [`crates/engine-mover/src/lib.rs`](../crates/engine-mover/src/lib.rs) | 公共门面导出 | 重导出 `engine_core::motion::*` 共享契约及本 crate 全部核心类型 |
| [`crates/engine-mover/src/modes.rs`](../crates/engine-mover/src/modes.rs) | `ModeId`、`MoveContext`、`MovementMode`、`WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode` | 开放 `ModeId`（`0..4` 内置 + `>= 1024` 自定义）与四大内置运动模式积分规则 |
| [`crates/engine-mover/src/layered.rs`](../crates/engine-mover/src/layered.rs) | `MixMode`（`MotionMix`）、`SnapshotLayer`、`LayerFlags`、`LayeredMove`、`DashMove` | 限时叠加层抽象、可回滚克隆接口与内置冲刺叠加层 |
| [`crates/engine-mover/src/mover.rs`](../crates/engine-mover/src/mover.rs) | `MoverComponent`、`MoverSyncState`、`MoverInputCmd`、`ProposedMove`、`MovementEvents`、`simulate`、`sweep_and_slide`、`resolve_ground_support`、`predict` | 固定步长主循环、按键边沿锁存、迭代胶囊滑行、坡度/台阶吸附与轨迹预测 |
| [`crates/engine-mover/src/mover/playback.rs`](../crates/engine-mover/src/mover/playback.rs) | `Player`、`StepReport`、`MoverCheckpoint`、`ProposedMove::mix`、`display_pose`、`display_motion` | 混合代数、动作程序步进播放、检查点回滚与展示插值 |
| [`crates/engine-mover/src/mover/simulation.rs`](../crates/engine-mover/src/mover/simulation.rs) | `MotionSources`、`StepGraph`、`GraphStep`、`ResolvedStep`、`GraphMove`、`ProposedMove::apply_graph` | 固定步长 Actor 局部动画图双向驱动与异常值安全过滤 |
| [`crates/engine-mover/src/traversal.rs`](../crates/engine-mover/src/traversal.rs) | `can_stand`、`probe_traversal`、`probe_obstacle_top`、`measure_top_thickness`、`classify_landing`、`probe_contacts`、`admissible`、`traversal_step` | 滑铲头顶球体扫掠、四阶段翻越/攀爬几何探测、6 轮二分测厚与无漂移累积根采样 |
| [`crates/engine-core/src/motion.rs`](../crates/engine-core/src/motion.rs)、[`program.rs`](../crates/engine-core/src/motion/program.rs) | `RootMotionDelta`、`TrajectoryPrediction`、`TraversalProbe`、`TraversalMotion`、`MotionProgram` | `engine-mover` 与 `engine-uaf` 之间的零耦合共享契约 |

---

## 3. 核心算法原理与数学推导

### 3.1 开放 `ModeId` 编码、步数去重与按键边沿锁存

1. **开放 `ModeId` 命名空间（[`modes.rs`](../crates/engine-mover/src/modes.rs)）**：内置模式占用 `0..4`（`WALKING=0, FALLING=1, VAULTING=2, MANTLING=3, SLIDING=4`），自定义模式占用 `[1024, 2^{32}-1]`。`ModeId::from_name` 在编译期（`const fn`）以 32 位 FNV-1a 确定性映射：

$$
h_0 = \text{0x811c\_9dc5}, \quad h_{k+1} = (h_k \oplus b_k)\cdot\text{0x0100\_0193} \pmod{2^{32}}, \qquad \mathrm{ModeId}(\text{name}) = 1024 + \bigl(h_L \bmod (2^{32} - 1025)\bigr)
$$

2. **步数去重与零步帧输入锁存（[`mover.rs`](../crates/engine-mover/src/mover.rs)）**：接收 `StepPlan` 后仅接纳严格递增步数 $S = \min(\text{plan.count},\; \max(0, \text{plan.last\_step} - \text{last\_step}))$。高刷零步帧（$S = 0$）通过 3 比特边沿锁存保留短按跳跃/翻越/滑铲，并累加外部根运动至下一有步帧按 $S$ 均分：

$$
B_{\text{pending}} \leftarrow B_{\text{pending}} \mathbin{|} \bigl(B_{\text{now}} \mathbin{\&} \neg B_{\text{last}}\bigr), \qquad B_{\text{last}} \leftarrow B_{\text{now}}, \qquad \Delta\mathbf{r}_{\text{step}} = \frac{\Delta\mathbf{r}_{\text{pending}}}{S}
$$

### 3.2 四大基础运动模式速度积分方程

设水平归一化移动意图 $\mathbf{i}_{xz} = \operatorname{clamp\_len}(\mathbf{m}_{xz}, 1)$，单步时长 $\Delta t = \operatorname{clamp}(\Delta t_{\text{raw}}, 10^{-4}, 0.05)$（常规为 $\frac{1}{60}\text{ s}$）：

1. **`WalkingMode`**：默认步行 $v_{\text{walk}} = 3.4\text{ m/s}$、冲刺 $v_{\text{sprint}} = 6.2\text{ m/s}$、加速响应 $a = 16.0\text{ s}^{-1}$：

$$
\mathbf{v}_{xz}^{k+1} = \operatorname{lerp}\!\bigl(\mathbf{v}_{xz}^k,\; \mathbf{i}_{xz}\,v_{\max},\; \min(a\,\Delta t,\, 1)\bigr), \qquad v_y^{k+1} = 0
$$

2. **`FallingMode`**：默认重力 $g = -16.0\text{ m/s}^2$、空中控制加速度 $a_{\text{air}} = 5.0\text{ m/s}^2$：

$$
\mathbf{v}_{xz}^{k+1} = \mathbf{v}_{xz}^k + \operatorname{clamp\_len}\!\bigl(\mathbf{i}_{xz}\,v_{\max} - \mathbf{v}_{xz}^k,\; a_{\text{air}}\Delta t\bigr), \qquad v_y^{k+1} = v_y^k + g\,\Delta t
$$

3. **`SlidingMode`**：持续 $T_{\text{slide}} = 0.75\text{ s}$、初速 $v_{\text{entry}} = 7.2\text{ m/s}$、减速度 $d = 5.8\text{ m/s}^2$、低矮匍匐速度 $v_{\text{crawl}} = 1.65\text{ m/s}$、滑铲半高 $h_{\text{slide}} = 0.20\text{ m}$（站立默认 $h_{\text{stand}} = 0.55\text{ m}$，半径 $r = 0.30\text{ m}$）：

$$
\mathbf{v}_{xz}^{k+1} = \begin{cases}
\hat{\mathbf{v}}_{xz}^k \max\!\bigl(\|\mathbf{v}_{xz}^k\|_2 - d\,\Delta t,\; 0\bigr), & t_{\text{mode}} < T_{\text{slide}} \\[4pt]
\operatorname{lerp}\!\bigl(\mathbf{v}_{xz}^k,\; \mathbf{i}_{xz}\,v_{\text{crawl}},\; \min(18\,\Delta t,\, 1)\bigr), & t_{\text{mode}} \ge T_{\text{slide}}
\end{cases}
$$

   起立净空校验 `can_stand` 固定底部半球，仅将顶部半球自 $\mathbf{p}_{\text{feet}} + (0,\, 2 h_{\text{cur}} + r + 0.01,\, 0)$ 向上以半径 $r$ 扫掠距离 $\Delta h = 2(h_{\text{stand}} - h_{\text{cur}})$，精确覆盖斜顶与偏心矮梁。

4. **`TraversalMode`**：`traversal_step` 从共享 `TraversalMotion::sample(path, phase)` 采样**相对起点 `path.probe.start` 的累积根位移**并与已消费位置作差，从根本上消除多步累积漂移：

$$
\phi = \min\!\left(\frac{t_{\text{mode}} + \Delta t}{T_{\text{path}}},\, 1\right), \qquad \Delta\mathbf{p} = \mathbf{r}_{\text{sample}}(\phi) - \operatorname{f32}(\mathbf{p}_{\text{cur}} - \mathbf{p}_{\text{start}}), \qquad \mathbf{v}_{\text{proposed}} = \frac{\Delta\mathbf{p}}{\Delta t}
$$

### 3.3 `LayeredMove` 混合代数（`MixMode`）与提议优先级

在 `propose_move` 中，每个 `LayeredMove`（如 `DashMove`）或动作程序提议均按 `MixMode`（即 `MotionMix`）经 `ProposedMove::mix` 合成：

$$
(\mathbf{v}', \Delta\psi') = \begin{cases}
(\mathbf{v} + \mathbf{v}_{\text{next}},\; \Delta\psi + \Delta\psi_{\text{next}}), & \texttt{MixMode::Additive} \\[4pt]
(\mathbf{v}_{\text{next}},\; \Delta\psi_{\text{next}}), & \texttt{MixMode::Override} \\[4pt]
\bigl(\operatorname{lerp}(\mathbf{v}, \mathbf{v}_{\text{next}}, w),\; \Delta\psi + w(\Delta\psi_{\text{next}} - \Delta\psi)\bigr), & \texttt{MixMode::Blend}(w),\; w \in [0, 1]
\end{cases}
$$

提议源权威优先级从高到低严格分层：**活跃翻越/攀爬** $>$ **显式 `warped_root_motion` 与活跃 `LayeredMove`** $>$ **固定步长 `MotionProgram`** $>$ **`StepGraph::propose`**（仅当 `can_drive == true` 时允许驱动，且 `apply_graph` 拦截非有限浮点并可选 `preserve_vertical = true` 保留重力/跳跃竖直分量）。

### 3.4 迭代胶囊 Sweep-and-Slide 碰撞投影

![角色胶囊撞墙首次命中与法向投影后沿切线滑行](./figures/impact-slide.svg)

角色状态位置 $\mathbf{p}_{\text{feet}}$ 位于脚底，胶囊中心扫掠起点抬升 $0.01\text{ m}$ 避免地面数值贴合误触发：$\mathbf{o}_0 = \mathbf{p}_{\text{feet}} + (0,\, h_{\text{cur}} + r + 0.01,\, 0)$。`sweep_and_slide`（[`mover.rs`](../crates/engine-mover/src/mover.rs)）对初始提议位移 $\mathbf{r}_0 = \mathbf{v}_{\text{proposed}}\,\Delta t$ 执行至多 $K = 3$ 轮子步同步扫掠：

1. **含 $1\text{ mm}$ 皮肤回退的安全前移**：命中 $(\text{toi}, \mathbf{n})$ 时：

$$
\mathbf{d}_{\text{safe}} = \mathbf{r} \cdot \operatorname{clamp}\!\left(\text{toi} - \frac{0.001}{\|\mathbf{r}\|_2},\; 0,\; 1\right), \qquad \Delta\mathbf{p} \leftarrow \Delta\mathbf{p} + \mathbf{d}_{\text{safe}}, \qquad \mathbf{r} \leftarrow \mathbf{r} - \mathbf{d}_{\text{safe}}
$$

2. **贴墙掠切防漏与内向法向投影**：设 $c = \mathbf{r}\cdot\mathbf{n}$：
   - 若 $c \ge -10^{-6}$（平行贴墙或背离），沿 $\mathbf{n}$ 轻推起点 $0.002\text{ m}$（零推进时）或 $0.001\text{ m}$ 后继续扫掠，确保不跳过前方真正阻挡物；
   - 若 $c < -10^{-6}$（向内侵入），消去法向侵入分量保留切向滑动：

$$
\mathbf{r}' = \mathbf{r} - (\mathbf{r}\cdot\mathbf{n})\mathbf{n}
$$

3. **攀爬碰撞熔断与速度回算**：翻越/攀爬态命中陡壁（$n_y < 0.65$）立即调用 `cancel_traversal()` 切入 `FALLING` 并令 $v_y \leftarrow \min(v_y, 0)$；碰撞结束后以实际接受位移回算权威速度 $\mathbf{v}_{\text{accepted}} = \Delta\mathbf{p} / \Delta t$。

### 3.5 坡度可行走判定、台阶吸附（Step-Up/Down）与多段跳

在 `resolve_ground_support` 中，当 $v_{y,\text{proposed}} \le 0.01$ 且非攀爬中途时，调用 `PhysicsSceneQuery::support(feet, h_up, h_down, entity)`：

$$
h_{\text{up}} = 0.20\text{ m}, \qquad h_{\text{down}} = \begin{cases} 0.22\text{ m}, & \text{was\_grounded} \\ 0.04\text{ m}, & \neg\text{was\_grounded} \end{cases}, \qquad \mathbf{n}\cdot\mathbf{u}_y \ge 0.65 \iff \theta_{\text{slope}} \le 49.46^\circ
$$

命中后自动吸附 $p_y \leftarrow p_{\text{hit}, y}$（完成 $\le 0.20\text{ m}$ 自动上台阶与 $\le 0.22\text{ m}$ 下坡贴地），清零 $v_y$ 与 `jumps`，在着陆边沿记录 `landing_speed = max(-v_{y,\text{proposed}}, 0)`；若命中表面存在 `surface_impulse(e)` 且 $k_y > 0$（弹簧板），立刻清零 $v_y$ 并叠加 $\mathbf{v} \leftarrow \mathbf{v} + \mathbf{k}$ 弹射入 `FALLING`。多段跳（默认 `max_jumps = 2`，`jump_speed = 5.6 m/s`）在离台后计入已消耗第 1 跳（$j_{\text{used}} = \max(j_{\text{cur}}, 1)$），保留空中二段跳；朝向优先平滑 Slerp 对齐 `look_dir`（自然支持横移/后退），其次对齐水平速度。

### 3.6 四阶段 `probe_traversal` 二分测厚与全路径预检

[`traversal.rs`](../crates/engine-mover/src/traversal.rs) 完全基于实时碰撞几何执行无标记攀爬探测：
1. **障碍正面与顶部检测（`probe_obstacle_top`）**：向前扫掠胶囊（手动按翻越键 $1.55\text{ m}$，自动接近 $1.15\text{ m}$），要求非动态刚体且迎面点积 $\mathbf{n}\cdot\hat{\mathbf{f}} \le -0.55$；膝高 $y = r + 0.04\text{ m}$ 球体扫掠排除可滑铲矮梁；沿前沿内侧 `+0.08 m` 探测顶面并校验高度 $H \in [0.25, 1.60]\text{ m}$；
2. **顶部连续厚度 6 轮二分搜索（`measure_top_thickness`）**：从 $T = 0.08\text{ m}$ 起以分段步长（$T < 1\text{ m}$ 步进 $0.10\text{ m}$，否则 $0.24\text{ m}$，上限 $4.8\text{ m}$）探测连续非动态顶面，首次跌落后对区间 $[T, T_{\text{next}}]$ 执行 **6 次二分迭代**，将厚度精度锁定至：

$$
\varepsilon_T \le \frac{\Delta_{\text{step}}}{2^6} = \begin{cases} 1.56\text{ mm}, & T < 1\text{ m} \\ 3.75\text{ mm}, & T \ge 1\text{ m} \end{cases}
$$

   以表面高度连续性而非碰撞体句柄判别，天然兼容复合体与跨分块拼接平台；
3. **落点分类与四向足印校验（`classify_landing`）**：厚度 $T \ge 2r + 0.08\text{ m}$ 且顶面有站立空间时判为 `TraversalKind::Mantle`；否则 $H \le 1.25\text{ m}$ 且背侧 $d_{\text{face}} + T + 1.30\text{ m}$ 存在低 $\ge 0.20\text{ m}$ 的远端地面时判为 `TraversalKind::Vault`；四方向 $\{\pm\hat{\mathbf{s}}, \pm\hat{\mathbf{f}}\}$ 偏移半径 $r$ 全部校验非动态支撑；
4. **全轨迹逐步无碰撞预检（`admissible`）**：采样手脚 4 个接触点封装为 `TraversalProbe`，交由 `TraversalMotion::choose` 选曲时，`admissible` 按固定步长 $N = \lceil T_{\text{path}} / \Delta t \rceil \in [1, 240]$ 逐步扫掠验证零碰撞且终点误差 $\|\mathbf{p}_N - \mathbf{p}_{\text{end}}\|_2 < 0.001\text{ m}$ 才批准入态；执行期间每步复核起终点支撑（容差 $0.035\text{ m}$），平台移走或卸载立刻安全中止。

### 3.7 角色局部未来轨迹预测（`TrajectoryPrediction`）

每步结束后，`MoverComponent::predict` 在角色局部空间为 $t \in \{0.2, 0.4, 0.6\}\text{ s}$ 生成 3 个预测点供 UAF Pose Search 消费：

$$
\mathbf{v}_{\text{pred}}(t) = \operatorname{lerp}\!\bigl(\mathbf{v}_{\text{cur}},\; \mathbf{v}_{\text{des}},\; \min(2.5\,t,\, 1)\bigr)
$$

$$
\mathbf{o}_{\text{local}}(t) = \mathbf{q}_{\text{actor}}^{-1}\bigl(\mathbf{v}_{\text{pred}, xz}(t)\cdot t\bigr), \qquad \hat{\mathbf{f}}_{\text{local}}(t) = \operatorname{normalize}\!\bigl(\mathbf{q}_{\text{actor}}^{-1}\hat{\mathbf{f}}_{\text{world}}\bigr)
$$

---

## 4. 运行时执行流程与状态机

### 4.1 互斥运动模式状态机

```mermaid
stateDiagram-v2
    [*] --> Walking
    Walking --> Falling: "离地 (!grounded) / 跳跃 / 弹簧表面冲量"
    Walking --> Sliding: "slide_pressed 且 grounded 且无叠加层"
    Walking --> Vaulting: "probe_traversal 判为 Vault 且 admissible 通过"
    Walking --> Mantling: "probe_traversal 判为 Mantle 且 admissible 通过"
    Falling --> Walking: "grounded 且 velocity.y <= 0.05"
    Sliding --> Walking: "超时/跳跃 且 can_stand() 通过 (grounded)"
    Sliding --> Falling: "离地/跳跃/超时 且 can_stand() 通过 (!grounded)"
    Vaulting --> Walking: "mode_time >= duration_s 且 grounded"
    Vaulting --> Falling: "离地完成 或 陡壁碰撞/支撑失效 cancel_traversal"
    Mantling --> Walking: "mode_time >= duration_s 且 grounded"
    Mantling --> Falling: "离地完成 或 陡壁碰撞/支撑失效 cancel_traversal"
    Walking --> Custom: "set_active_mode(ModeId::custom / from_name)"
    Custom --> Walking: "自定义 evaluate_transition 返回 ModeId::WALKING"
```

### 4.2 固定步长主循环与 `StepGraph` 双向桥接流

```mermaid
flowchart TD
    In["MoverComponent::simulate(input, query, plan, sources)"] --> Latch["边沿锁存 pending_buttons + 累加 pending_root"]
    Latch --> HasSteps{"新接纳步数 S > 0 ?"}
    HasSteps -->|"否 (0 步展示帧)"| End["返回缓存 TrajectoryPrediction"]
    HasSteps -->|"是"| Sub["循环每步 step_id: 构造 SubstepQuery(query, idx)"]
    Sub --> Trav["update_traversal (复核攀爬支撑 / 滑铲起立 / probe_traversal)"]
    Trav --> Jump["try_consume_jump (多段跳消耗)"]
    Jump --> Prop["propose_move (Base Mode -> LayeredMoves -> warped_root -> MotionProgram -> StepGraph::propose)"]
    Prop --> Sweep["sweep_and_slide (至多 3 轮胶囊扫掠与切向滑行投影)"]
    Sweep --> Ground["回算权威速度 v = delta/dt + resolve_ground_support (坡度/台阶/弹簧)"]
    Ground --> Orient["update_orientation + record_step_report + evaluate_mode_transition + predict"]
    Orient --> Resolve["StepGraph::resolve(ResolvedStep) 回调碰撞回执与实际接受位移"]
    Resolve --> Next{"是否还有剩余子步?"}
    Next -->|"是"| Sub
    Next -->|"否"| End
```

---

## 5. 跨模块交互契约与 CI 依赖边界

| 方向 | 对接模块 | 契约接口 | 职责与同步边界 |
| :--- | :--- | :--- | :--- |
| **上游输入** | [`engine-core`](./modules/engine-core.md) | `StepPlan`、`FIXED_DT`、`engine_core::motion::*` | 唯一时间计划与运动/翻越抽象契约 |
| **上游输入** | [`engine-physics`](./modules/engine-physics.md) | `PhysicsSceneQuery`、`SubstepQuery`、`SweepHit` | 仅消费只读同步查询视图（`QueryStamp(N)`），绝不持有物理写状态 |
| **运行期零耦合协作** | [`engine-uaf`](./modules/engine-uaf.md)（经 `engine-runtime`） | `MotionSources { traversal, actions, graph }` | `engine-mover` 绝不导入 `engine-uaf`；由 `engine-runtime` 将 `MotionBank` 与 `Driver` 短暂借入 |
| **下游消费** | [`engine-runtime`](./modules/engine-runtime.md) | `MoverSyncState`、`MovementEvents`、`TrajectoryPrediction`、`display_pose(alpha)`、`display_motion(alpha)` | 在 `NpcMover` 阶段经 `WorkerPool` 并发步进全部角色，将权威变换与滑铲形变提交 `CharacterQueries`，并将轨迹/事件喂给 `EvaluateAnimation` |

CI 边界守卫（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）：
- `engine-uaf` 生产依赖严禁依赖 `engine-mover`（仅在 `[dev-dependencies]` 用于端到端集成测试 [`crates/engine-uaf/tests/traversal.rs`](../crates/engine-uaf/tests/traversal.rs)）；
- `engine-world` 严禁依赖 `engine-mover`；`engine-mover` 严禁依赖任何 `scene-*`。

---

## 6. 验证命令

```powershell
# 运行 engine-mover 全量单元测试（模式、叠加层、30/60/144 FPS 守恒、零步边沿锁存、StepGraph 优先级）
cargo test -p engine-mover

# 运行与 QueryWorld + UAF 联调的 15 项端到端攀爬、滑铲与检查点回滚集成测试
cargo test -p engine-uaf --test traversal

# 验证 CI 模块生产依赖边界
cargo test -p engine-runtime --test module_boundaries
```
