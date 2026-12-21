# `engine-mover` 模块深度架构文档

## 1. 模块定位与核心职责

`engine-mover` 位于 `NewRustEngine` 的**角色运动仿真层（Character Locomotion Layer）**，架构灵感源自 Unreal Engine Mover 2.0，负责为玩家角色与所有可移动 NPC 提供确定性、可回滚、帧率无关的固定步长（$60\text{ Hz}$）运动控制与碰撞裁决：

1. **纯数据可回滚状态模型（`MoverSyncState` / `MoverCheckpoint`）**：将位置（`DVec3` LWC）、朝向、速度、当前模式、支撑面、多段跳计数、活跃攀爬路径等完整打包，支持本地检查点快照与无损恢复（含未消费按键边沿、活跃叠加层定时器及动画游标）。
2. **互斥基础运动模式（`MovementMode` + 开放 `ModeId`）**：内置 `WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode`（覆盖 `VAULTING` / `MANTLING`），并通过开放 ID 空间（$\ge 1024$）与 `register_mode` 支持游戏/插件扩展任意自定义模式（游泳、飞行、攀爬、载具等）。
3. **可堆叠限时叠加层（`LayeredMove`）与三态混合代数（`MixMode`）**：在基础模式之上叠加 `DashMove`、击退、风场推力等临时运动效果，并在到期后自动退栈。
4. **权威碰撞裁决与攀爬探测**：通过 `engine-physics` 暴露的只读 `PhysicsSceneQuery`（及按子步绑定的 `SubstepQuery`）执行迭代胶囊 Sweep-and-Slide、坡度可行走判定、台阶吸附（Step-Up / Step-Down）、弹簧表面冲量触发、滑铲头顶净空校验以及四阶段翻越/攀爬几何探测（`probe_traversal`）。
5. **与动画解耦的双向契约**：通过 `engine-core::motion` 的抽象 trait（`TraversalMotion`、`MotionProgram`）与 actor 局部借用钩子 `StepGraph`，在**零依赖 `engine-uaf`**的前提下支持根运动驱动与碰撞回执，并输出角色局部空间未来轨迹预测（`TrajectoryPrediction`）供 UAF Pose Search 消费。

---

## 2. 代码架构与真实文件布局

`crates/engine-mover` 经过清理重构后的真实文件结构及核心共享契约如下：

| 文件路径 | 核心职责与关键导出类型 |
| :--- | :--- |
| [Cargo.toml](../../crates/engine-mover/Cargo.toml) | Crate 清单：仅依赖 `anyhow`、`engine-core`、`engine-physics`、`glam`、`serde`（不依赖 `engine-uaf` 或 `engine-world`） |
| [src/lib.rs](../../crates/engine-mover/src/lib.rs) | 公共门面导出：重导出 `engine_core::motion` 共享运动契约、`MoverActivationConfig` 及本 crate 全部核心类型 |
| [src/activation.rs](../../crates/engine-mover/src/activation.rs) | 模块自治移动激活策略：`MoverActivationConfig`（`active: 128..144 m` 迟滞环），彻底脱离 `World::stream` 决策 |
| [src/modes.rs](../../crates/engine-mover/src/modes.rs) | 开放 `ModeId`（内置 `0..4` + `FIRST_CUSTOM = 1024` + FNV-1a 哈希）、`MoveContext`、`MovementMode` trait 与四种内置模式（`WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode`） |
| [src/layered.rs](../../crates/engine-mover/src/layered.rs) | 叠加运动层：`MixMode`（重导出 `MotionMix`）、`SnapshotLayer`（克隆回滚支持）、`LayerFlags`、`LayeredMove` trait 与内置 `DashMove` |
| [src/mover.rs](../../crates/engine-mover/src/mover.rs) | 核心控制器 `MoverComponent`、`MoverSyncState`、`MoverInputCmd`、`ProposedMove`、`MovementEvents`；固定步长驱动、边沿锁存、`integrate` 主循环、多段跳、迭代 `sweep_and_slide`、地面支撑解析、平滑转向与 `TrajectoryPrediction` 预测 |
| [src/mover/playback.rs](../../crates/engine-mover/src/mover/playback.rs) | 固定步长动作播放器（`Player`、`StepReport`、`MoverCheckpoint`）、`ProposedMove::mix` 混合代数、`MotionProgram` 步进接入与展示期 `display_motion(alpha)` 插值 |
| [src/mover/simulation.rs](../../crates/engine-mover/src/mover/simulation.rs) | Actor 局部图协作契约：`MotionSources`、`StepGraph` trait（`propose` / `resolve`）、`GraphStep`、`ResolvedStep`、`GraphMove`、`ProposedMove::apply_graph` 安全校验与多子步事件聚合 |
| [src/traversal.rs](../../crates/engine-mover/src/traversal.rs) | 滑铲胶囊高度与起立头顶净空校验（`can_stand`）、四阶段攀爬/翻越几何探测（`probe_traversal` / `probe_obstacle_top` / `measure_top_thickness` / `classify_landing` / `probe_contacts`）、全路径无碰撞预检（`admissible`）与无漂移根位移采样（`traversal_step`） |
| [engine-core/src/motion.rs](../../crates/engine-core/src/motion.rs) | 上游共享纯数据契约：`RootMotionDelta`、`TrajectoryPoint`、`TrajectoryPrediction`、`TraversalKind`、`TraversalProbe`、`TraversalPath`、`TraversalMotion` |
| [engine-core/src/motion/program.rs](../../crates/engine-core/src/motion/program.rs) | 上游固定步长动作契约：`MotionAction`、`Playback`、`MotionCommand`、`MotionMix`、`MotionStep`、`MotionProposal`、`MotionSample`、`MotionProgram` |

---

## 3. 核心算法原理与数学公式

### 3.1 开放模式标识、边沿锁存与固定步长帧率无关调度

#### 3.1.1 `ModeId` 开放编码空间

Built-in 常量占用 `0..4`（`WALKING = 0`、`FALLING = 1`、`VAULTING = 2`、`MANTLING = 3`、`SLIDING = 4`），自定义模式占用 `[1024, 2^{32}-1]`。`ModeId::from_name` 在编译期（`const fn`）使用 32 位 FNV-1a 将字符串确定性映射到自定义空间：

$$h_0 = \texttt{0x811c\_9dc5}, \quad h_{k+1} = (h_k \oplus b_k) \cdot \texttt{0x0100\_0193} \pmod{2^{32}}$$

$$\mathrm{ModeId}(\text{name}) = 1024 + \bigl(h_L \bmod (2^{32} - 1 - 1024)\bigr)$$

#### 3.1.2 步数去重、短按边沿锁存与根运动守恒

`MoverComponent::simulate` 接收 `engine_core::time::StepPlan { last_step, count, alpha }`，仅接纳严格递增的新步编号：

$$S = \min\bigl(\text{plan.count},\; \max(0,\; \text{plan.last\_step} - \text{last\_step})\bigr)$$

在高帧率（如 $120\text{ Hz}$ / $144\text{ Hz}$）出现 $S = 0$ 的展示帧时，为了防止短按跳跃/翻越/滑铲被丢弃，同时防止长按在多子步帧（如 $10\text{ Hz}$，$S = 6$）里重复触发，`MovementFrame` 对 3 比特按钮掩码（bit 0 = jump，bit 1 = vault，bit 2 = slide）执行上升沿锁存：

$$B_{\text{pending}} \leftarrow B_{\text{pending}} \mathbin{|} \bigl(B_{\text{now}} \mathbin{\&} \neg B_{\text{last}}\bigr), \qquad B_{\text{last}} \leftarrow B_{\text{now}}$$

锁存位在首个接纳的固定子步消费后立即清零（`pending_buttons = 0`）。外部输入的 `warped_root_motion` 在 $S = 0$ 帧中累加至 `pending_root`，在 $S > 0$ 时按步数均分 $\Delta \mathbf{r}_{\text{step}} = \Delta \mathbf{r}_{\text{pending}} / S$，确保不同渲染帧率下位移总量严格守恒（单元测试验证 $30/60/144\text{ FPS}$ 终态位置偏差 $< 10^{-5}\text{ m}$）。

---

### 3.2 各互斥运动模式速度积分公式

每个固定子步将 $\Delta t$ 钳位至 $[10^{-4}, 0.05]\text{ s}$（常规为 $\texttt{FIXED\_DT} = \frac{1}{60}\text{ s}$），设水平单位意图 $\mathbf{i}_{xz} = \mathrm{clamp\_len}(\mathbf{m}_{xz}, 1)$：

1. **地面行走模式（`WalkingMode`）**：默认步行速度 $v_{\text{walk}} = 3.4\text{ m/s}$、冲刺速度 $v_{\text{sprint}} = 6.2\text{ m/s}$、响应系数 $a = 16.0\text{ s}^{-1}$：

$$\mathbf{v}_{\text{des}} = \mathbf{i}_{xz} \cdot v_{\max}, \qquad \mathbf{v}_{xz}^{k+1} = \mathrm{lerp}\!\left(\mathbf{v}_{xz}^k,\; \mathbf{v}_{\text{des}},\; \min(a\,\Delta t,\, 1)\right), \qquad v_y^{k+1} = 0$$

当 `grounded == false` 时切入 `ModeId::FALLING`。

2. **空中下落模式（`FallingMode`）**：默认重力 $g = -16.0\text{ m/s}^2$、空中操控加速度 $a_{\text{air}} = 5.0\text{ m/s}^2$。当 $\|\mathbf{i}_{xz}\|_2^2 > 10^{-6}$ 时施加限幅水平空中修正并积分重力：

$$\mathbf{v}_{xz}^{k+1} = \mathbf{v}_{xz}^k + \mathrm{clamp\_len}\!\left(\mathbf{i}_{xz} v_{\max} - \mathbf{v}_{xz}^k,\; a_{\text{air}}\Delta t\right), \qquad v_y^{k+1} = v_y^k + g\,\Delta t$$

当 `grounded && velocity.y <= 0.05` 时切回 `ModeId::WALKING`。

3. **滑铲与低矮匍匐模式（`SlidingMode`）**：默认持续时间 $T_{\text{slide}} = 0.75\text{ s}$、入场初速 $v_{\text{entry}} = 7.2\text{ m/s}$、线性摩擦减速度 $d = 5.8\text{ m/s}^2$、低矮匍匐速度 $v_{\text{crawl}} = 1.65\text{ m/s}$、滑铲胶囊半高 $h_{\text{slide}} = 0.20\text{ m}$（站立默认 $h_{\text{stand}} = 0.55\text{ m}$，半径 $r = 0.30\text{ m}$）。进入时将水平速率提至 $\max(v_{\text{entry}}, \|\mathbf{v}_{xz}\|_2)$；滑铲期内按恒定减速度减速，超时但头顶被矮梁遮挡时平滑转入可控低矮匍匐：

$$\mathbf{v}_{xz}^{k+1} = \begin{cases} \hat{\mathbf{v}}_{xz}^k \max\!\left(\|\mathbf{v}_{xz}^k\|_2 - d\,\Delta t,\; 0\right), & t_{\text{mode}} < T_{\text{slide}} \\[4pt] \mathrm{lerp}\!\left(\mathbf{v}_{xz}^k,\; \mathbf{i}_{xz} v_{\text{crawl}},\; \min(18\,\Delta t,\, 1)\right), & t_{\text{mode}} \ge T_{\text{slide}} \end{cases}$$

若滑铲离地则叠加重力 $v_y^{k+1} = v_y^k + g\Delta t$。起立净空检测（`can_stand`）固定底部半球位置，仅将当前顶部半球自 $\mathbf{p}_{\text{feet}} + (0,\, 2h_{\text{cur}} + r + 0.01,\, 0)$ 向上做半径 $r$、距离 $\Delta h = 2(h_{\text{stand}} - h_{\text{cur}})$ 的球体扫掠，精确覆盖斜顶与偏心横梁。

4. **翻越/攀爬模式（`TraversalMode`）**：每步调用 `traversal_step` 从共享 `TraversalMotion::sample(path, phase)` 获取**相对于起点 `path.probe.start` 的累积扭曲位移**，以当前已消费位置作差生成本步增量（彻底消除多步浮点累积漂移）：

$$\phi = \min\!\left(\frac{t_{\text{mode}} + \Delta t}{T_{\text{path}}},\, 1\right), \qquad \Delta\mathbf{p} = \mathbf{r}_{\text{sample}}(\phi) - \mathrm{f32}(\mathbf{p}_{\text{cur}} - \mathbf{p}_{\text{start}})$$

$$\delta = \psi_{\text{start}} + \psi_{\text{sample}}(\phi) - \mathrm{atan2}(f_x, f_z), \qquad \Delta\psi = \mathrm{atan2}(\sin\delta, \cos\delta), \qquad \mathbf{v}_{\text{proposed}} = \frac{\Delta\mathbf{p}}{\Delta t}$$

---

### 3.3 多层叠加运动混合代数（`MixMode`）与提议优先级

在 `propose_move` 中，每个 `LayeredMove` 或动画图提议都通过 `ProposedMove::mix` 按 `MixMode`（即 `engine_core::motion::MotionMix`）与当前速度/偏航提案融合：

$$(\mathbf{v}', \Delta\psi') = \begin{cases} (\mathbf{v} + \mathbf{v}_{\text{next}},\; \Delta\psi + \Delta\psi_{\text{next}}), & \texttt{MixMode::Additive} \\[4pt] (\mathbf{v}_{\text{next}},\; \Delta\psi_{\text{next}}), & \texttt{MixMode::Override} \\[4pt] \bigl(\mathrm{lerp}(\mathbf{v}, \mathbf{v}_{\text{next}}, w),\; \Delta\psi + w(\Delta\psi_{\text{next}} - \Delta\psi)\bigr), & \texttt{MixMode::Blend}(w),\; w \in [0, 1] \end{cases}$$

当存在多个提议源时，权威覆盖优先级从高到低依次为：
1. **活跃翻越/攀爬（`Traversal`）**：独占轨迹，抑制叠加层与动作图覆盖；
2. **显式外部 `warped_root_motion` 与活跃 `LayeredMove`（如 `DashMove`）**；
3. **固定步长动作程序 `MotionProgram`（`graph_step`）**；
4. **Actor 局部驱动图 `StepGraph::propose`**：仅在 `can_drive == true`（无翻越、无叠加层、无动作程序、无外部根运动）时允许驱动，且通过 `apply_graph` 严格过滤 `NaN`/无穷大及越界 `Blend(w)`，并支持 `preserve_vertical = true` 保留重力/跳跃竖直速度。

---

### 3.4 迭代胶囊 Sweep-and-Slide 碰撞投影

`MoverComponent::sweep_and_slide`（[src/mover.rs](../../crates/engine-mover/src/mover.rs)）将提议位移 $\Delta\mathbf{p}_0 = \mathbf{v}_{\text{proposed}} \cdot \Delta t$ 投射到无穿透可行流形上。角色状态位置 $\mathbf{p}_{\text{feet}}$ 定义在脚底，胶囊体中心相对偏移为 $\mathbf{o}_{\text{body}} = (0,\, h_{\text{cur}} + r,\, 0)$，扫掠起点额外抬高 $0.01\text{ m}$ 防止与支撑地面的数值贴合触发误碰撞：

$$\mathbf{o}_0 = \mathbf{p}_{\text{feet}} + (0,\; h_{\text{cur}} + r + 0.01,\; 0)$$

迭代循环最多执行 $K = 3$ 次（每次使用与当前固定子步对齐的 `SubstepQuery`），当剩余位移 $\|\mathbf{r}\|_2^2 < 10^{-10}$ 或扫掠无命中时提前终止：

1. **安全前移（含 $1\text{ mm}$ 皮肤回退）**：命中归一化时间 $\text{toi} \in [0, 1]$ 与表面法线 $\mathbf{n}$ 时：

$$\mathbf{d}_{\text{safe}} = \mathbf{r} \cdot \mathrm{clamp}\!\left(\text{toi} - \frac{0.001}{\|\mathbf{r}\|_2},\; 0,\; 1\right)$$

$$\Delta\mathbf{p} \leftarrow \Delta\mathbf{p} + \mathbf{d}_{\text{safe}}, \qquad \mathbf{o} \leftarrow \mathbf{o} + \mathbf{d}_{\text{safe}}, \qquad \mathbf{r} \leftarrow \mathbf{r} - \mathbf{d}_{\text{safe}}$$

2. **掠切防漏与向内法向分量投影**：计算剩余位移在法线上的内向分量 $c = \mathbf{r} \cdot \mathbf{n}$：
   - 若 $c \ge -10^{-6}$（贴墙平行滑行或背离法线），不消除位移，而是沿 $\mathbf{n}$ 轻推起点（若 $\|\mathbf{d}_{\text{safe}}\|_2^2 < 10^{-12}$ 则推 $0.002\text{ m}$，否则推 $0.001\text{ m}$）后继续扫掠，确保不会因贴墙擦碰而跳过路径前方真正的阻挡物；
   - 若 $c < -10^{-6}$（向障碍内部侵入），仅投影消去内向法向分量，保留切向滑行速度：

$$\mathbf{r}' = \mathbf{r} - (\mathbf{r} \cdot \mathbf{n})\mathbf{n}$$

3. **翻越碰撞熔断**：若角色处于翻越/攀爬态且命中陡峭不可行走障碍（$n_y < 0.65$），立即调用 `cancel_traversal()` 切入 `FALLING` 并截断向上速度 $v_y \leftarrow \min(v_y, 0)$。
4. **权威速度回算**：碰撞结束后以实际接受位移反推速度 $\mathbf{v}_{\text{accepted}} = \Delta\mathbf{p} / \Delta t$，消除穿墙残余动能。

---

### 3.5 坡度可行走判定、台阶吸附、多段跳与平滑朝向

1. **坡度可行走判定与自动上/下台阶（`resolve_ground_support`）**：当 $v_{y,\text{proposed}} \le 0.01$ 且（非攀爬中或到达攀爬末步）时，调用 `PhysicsSceneQuery::support(feet, h_up, h_down, entity)`，参数为：

$$h_{\text{up}} = 0.20\text{ m}, \qquad h_{\text{down}} = \begin{cases} 0.22\text{ m}, & \text{was\_grounded} \\ 0.04\text{ m}, & \neg\text{was\_grounded} \end{cases}$$

表面必须满足可行走坡度法线约束（定义于 `PhysicsSceneQuery::support`）：

$$\mathbf{n} \cdot \mathbf{u}_y \ge \cos\theta_{\max} = 0.65 \iff \theta_{\max} = \arccos(0.65) \approx 49.46^\circ$$

命中后自动将脚底吸附至支撑高度 $p_y \leftarrow p_{\text{hit}, y}$（实现 $\le 0.20\text{ m}$ 台阶自动上踏与 $\le 0.22\text{ m}$ 下坡贴地），清零 $v_y$ 与 `jumps`，在由空转地边沿记录 `events.landed = true` 及 `landing_speed = max(-v_{y,\text{proposed}}, 0)`。若命中表面携带 `surface_impulse(e)` 且 $k_y > 0$（如弹簧踏板），则立刻清零 $v_y$、叠加冲量 $\mathbf{v} \leftarrow \mathbf{v} + \mathbf{k}$ 并以 `jumps = 1` 弹射入 `FALLING`。

2. **多段跳与离台语义（`try_consume_jump`）**：默认 `max_jumps = 2`、`jump_speed = 5.6 m/s`。仅在 `WALKING` / `FALLING` 模式响应上升沿 `jump_pressed`；走出悬崖边缘会消耗地面第一跳机会（不设额外延时土狼窗口，但保留二段空跳）：

$$j_{\text{used}} = \begin{cases} 0, & \text{was\_grounded} \\ \max(j_{\text{cur}}, 1), & \neg\text{was\_grounded} \end{cases}$$

当 $j_{\text{used}} < j_{\max}$ 时更新 $j_{\text{cur}} = j_{\text{used}} + 1$、$v_y = v_{\text{jump}}$、切入 `FALLING` 并广播 `events.jump`。

3. **朝向更新（`update_orientation`）**：若本步受翻越、根运动驱动或 $|\Delta\psi| > 10^{-5}$，则精确施加偏航旋转 $\mathbf{q} \leftarrow \mathrm{normalize}(\mathbf{q}_y(\Delta\psi) \otimes \mathbf{q})$；否则优先朝向水平 `look_dir`（$\|\mathbf{l}_{xz}\|_2^2 > 0.01$，自然保留横移与后退扫射姿态），其次朝向水平速度方向（$\|\mathbf{v}_{xz}\|_2^2 > 0.04$），以球面线性插值平滑转向：

$$\mathbf{q}^{k+1} = \mathrm{slerp}\!\left(\mathbf{q}^k,\; \mathbf{q}_y\bigl(\mathrm{atan2}(d_x, d_z)\bigr),\; \min(10\,\Delta t,\, 1)\right)$$

---

### 3.6 翻越/攀爬几何探测（`probe_traversal`）与全轨迹预检

[src/traversal.rs](../../crates/engine-mover/src/traversal.rs) 实现完全基于实时碰撞几何（无需场景手工放置标记点）的四阶段探测与安全验证：

1. **障碍正面与顶部检测（`probe_obstacle_top`）**：沿水平探测方向 $\hat{\mathbf{f}}$ 向前扫掠站立胶囊（手动按键探测距离 $1.55\text{ m}$，自动接近探测距离 $1.15\text{ m}$）。要求命中非动态刚体且迎面夹角满足 $\mathbf{n} \cdot \hat{\mathbf{f}} \le -0.55$；随后在膝高 $y = r + 0.04\text{ m}$ 处向前做球体扫掠以排除底部可滑铲通过的悬空门梁；再在前沿内侧 `face + 0.08 m` 处调用 `support(lip, 1.85, 0.0)` 探测顶部支撑，校验高度 $H = y_{\text{top}} - y_{\text{start}} \in [0.25, 1.60]\text{ m}$ 且顶部非动态体。
2. **顶部连续厚度二分搜索（`measure_top_thickness`）**：沿 $\hat{\mathbf{f}}$ 从 $T = 0.08\text{ m}$ 起以分段步长（$T < 1\text{ m}$ 取 $0.10\text{ m}$，否则取 $0.24\text{ m}$，探测视野上限 $4.8\text{ m}$）前探非动态连续顶面；首次跌出顶面后对区间 $[T, T_{\text{next}}]$ 执行 **6 次二分迭代**，将背缘厚度定位误差压缩至 $\le 0.24 / 2^6 = 3.75\text{ mm}$（窄障碍 $\le 1.56\text{ mm}$）。由于以表面高度连续性而非碰撞体句柄相等性判别，天然兼容复合碰撞体与跨流式分块拼接平台。
3. **落点类型判别与四向足印校验（`classify_landing`）**：
   - 若 $T \ge 2r + 0.08\text{ m}$，在深度 $d_{\text{land}} = \max\!\bigl(r,\, \min(2r + 0.08,\, \max(T - r,\, r))\bigr)$ 检测顶部落点，有效则判定为 `TraversalKind::Mantle`（消除宽窄障碍间的死区）；
   - 否则当 $H \le 1.25\text{ m}$ 时，在障碍背侧 $d_{\text{exit}} = d_{\text{face}} + T + 1.30\text{ m}$ 探测远端地面（`step_up = 0.35`, `step_down = 0.45`）并校验落差 $y_{\text{top}} - y_{\text{floor}} \ge 0.20\text{ m}$，判定为 `TraversalKind::Vault`；
   - 对落点周围 4 个方向 $\{\pm\hat{\mathbf{s}}, \pm\hat{\mathbf{f}}\}$ 偏移半径 $r$ 全部执行非动态支撑校验，确保角色站立足印不悬空。
4. **接触点采样与整段无碰撞预检（`probe_contacts` + `admissible`）**：采样相对起点的 4 个接触目标（右掌、左掌在深度 $\min(0.5T, 0.115)\text{ m}$、侧偏 $\pm 0.20\text{ m}$；右脚、左脚侧偏 $\pm 0.13\text{ m}$）封装为 `TraversalProbe`。回调 `TraversalMotion::choose` 选择候选片段时，`admissible` 按固定步长 $N = \lceil T_{\text{path}} / \Delta t \rceil \in [1, 240]$ 逐步模拟全路径胶囊扫掠，要求每步无碰撞且末步终点误差 $\|\mathbf{p}_N - \mathbf{p}_{\text{end}}\|_2 < 0.001\text{ m}$ 才正式批准进入 `VAULTING`/`MANTLING`。执行期间每步复核起点与终点支撑（容差 $|y_{\text{hit}} - y_{\text{at}}| < 0.035\text{ m}$），若平台移动或卸载立即安全中止。

---

### 3.7 局部未来轨迹预测（`TrajectoryPrediction`）

每步碰撞与转向落定后，`MoverComponent::predict` 在角色局部坐标系下为 $t \in \{0.2, 0.4, 0.6\}\text{ s}$ 三个时间地平线生成预测点，直接供 `engine-uaf` 的 Pose Search 特征通道使用：

$$\mathbf{v}_{\text{des}} = \mathbf{m}_{xz} \cdot v_{\max}, \qquad \mathbf{v}_{\text{pred}}(t) = \mathrm{lerp}\!\left(\mathbf{v}_{\text{cur}},\; \mathbf{v}_{\text{des}},\; \min(2.5\,t,\, 1)\right)$$

$$\mathbf{o}_{\text{local}}(t) = \mathbf{q}_{\text{actor}}^{-1} \bigl(\mathbf{v}_{\text{pred}, xz}(t) \cdot t\bigr), \qquad \hat{\mathbf{f}}_{\text{local}}(t) = \mathrm{normalize}\!\left(\mathbf{q}_{\text{actor}}^{-1} \hat{\mathbf{f}}_{\text{world}}\right)$$

其中 $\hat{\mathbf{f}}_{\text{world}}$ 在 $\|\mathbf{v}_{\text{des}}\|_2^2 > 0.01$ 时取 $\hat{\mathbf{v}}_{\text{des}}$，否则保持角色当前正前方向 $\mathbf{q}_{\text{actor}}\mathbf{u}_z$，同时输出 `desired_speed` $= \|\mathbf{v}_{\text{des}}\|_2$。

---

## 4. 运行时逻辑与执行流程

### 4.1 运动模式状态机转换图

```mermaid
stateDiagram-v2
    [*] --> Walking
    Walking --> Falling : 离地 (!grounded) / 跳跃 / 弹簧表面冲量
    Walking --> Sliding : slide_pressed 且 grounded 且无叠加层
    Walking --> Vaulting : probe_traversal 判定 Vault 且 admissible 通过
    Walking --> Mantling : probe_traversal 判定 Mantle 且 admissible 通过
    Falling --> Walking : grounded 且 velocity.y <= 0.05
    Sliding --> Walking : 离地/跳跃/超时 且 can_stand() 通过 (grounded)
    Sliding --> Falling : 离地/跳跃/超时 且 can_stand() 通过 (!grounded)
    Vaulting --> Walking : mode_time >= duration_s 且 grounded
    Vaulting --> Falling : mode_time >= duration_s (!grounded) 或碰撞/支撑失效 cancel_traversal
    Mantling --> Walking : mode_time >= duration_s 且 grounded
    Mantling --> Falling : mode_time >= duration_s (!grounded) 或碰撞/支撑失效 cancel_traversal
    Walking --> Custom : set_active_mode(ModeId::custom / from_name)
    Custom --> Walking : 自定义 evaluate_transition 返回 ModeId::WALKING
```

### 4.2 单步固定集成循环（`MoverComponent::simulate` $\rightarrow$ `integrate`）

```mermaid
flowchart TD
    A["simulate(input, query, plan, sources)"] --> B["边沿锁存 pending_buttons & 累加 pending_root"]
    B --> C{"新接纳步数 steps > 0?"}
    C -- "否 (0 步展示帧)" --> Z["返回缓存的 TrajectoryPrediction"]
    C -- "是" --> D["循环每一新 step_id, 构造 SubstepQuery(query, index)"]
    D --> E["update_traversal (校验活体支撑 / 处理滑铲起立 / 执行 probe_traversal)"]
    E --> F["若在攀爬: traversal_step 采样无漂移累积根增量"]
    F --> G["try_consume_jump (上升沿消耗并校验多段跳)"]
    G --> H["propose_move (Base Mode -> LayeredMoves -> warped_root -> MotionProgram -> StepGraph::propose)"]
    H --> I["sweep_and_slide (最多 3 轮胶囊扫掠与切向投影)"]
    I --> J["回算权威速度 v = delta / dt; resolve_ground_support (坡度 >= 0.65 / Step-Up / 弹簧表面)"]
    J --> K["update_orientation & record_step_report (写入 accepted / proposed)"]
    K --> L["evaluate_mode_transition & predict (生成 0.2/0.4/0.6s 局部轨迹)"]
    L --> M["若存在 StepGraph: 回调 graph.resolve(ResolvedStep)"]
    M --> N{"还有剩余子步?"}
    N -- "是" --> D
    N -- "否" --> Z
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 跨模块数据流与所有权边界

| 方向 | 对接模块 | 契约类型 / 接口 | 职责划分与同步边界 |
| :--- | :--- | :--- | :--- |
| **上游依赖** | `engine-core` | `EntityId`、`FIXED_DT`、`StepPlan`、`engine_core::motion::*` | 统一时间步进计划与运动/翻越/动作程序纯数据契约 |
| **上游依赖** | `engine-physics` | `PhysicsSceneQuery`、`SubstepQuery`、`SweepHit`、`BodyKind` | 仅消费只读空间查询视图；按子步索引读取移动平台插值位姿，不持有可变物理状态 |
| **协作注入（零编译耦合）** | `engine-uaf`（经由 `engine-runtime`） | `MotionSources { traversal, actions, graph }` | `engine-mover` 绝不导入 `engine-uaf`；运行时由 `engine-runtime` 将 `MotionBank::graph` 作为 `&dyn TraversalMotion`、`MotionBank` 作为 `&dyn MotionProgram`、以及 `runtime/movement/animation.rs` 中的 `Driver` 作为 `&mut dyn StepGraph` 在调用期间短暂借入 |
| **下游消费** | `engine-runtime` | `MoverSyncState`、`MovementEvents`、`TrajectoryPrediction`、`StepReport`、`display_pose(alpha)`、`display_motion(alpha)` | `NpcMover` 阶段在 `WorkerPool` 上并发执行全部角色 `ControllerJob`；写回 `World` 变换、向 `PhysicsInputBuffer` 提交胶囊 `pose_targets` / 滑铲 `shape_changes` / `teleports`，并将 `PhysicsAnimFeedback` + `TrajectoryPrediction` 喂给 `EvaluateAnimation` |

### 5.2 CI 依赖边界守卫

依据 [crates/engine-runtime/tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) 的编译期元数据检查：
- `engine-mover` 严禁依赖任何 `scene-*` crate；
- `engine-world` 严禁依赖 `engine-mover`；
- `engine-uaf` 生产依赖严禁依赖 `engine-mover`（仅在 `engine-uaf` 的 `[dev-dependencies]` 中引入 `engine-mover` 与 `engine-physics`，用于端到端攀爬与回滚集成测试 [crates/engine-uaf/tests/traversal.rs](../../crates/engine-uaf/tests/traversal.rs)）。

### 5.3 固定步动作程序 JSON 示例（`mover_actions` + `op: "mover"`）

```json
{
  "root":"body",
  "mover_actions":{
    "sidestep":{"clip":"strafe-left_41","rate":1.0,"mix":"override"},
    "assist":{"clip":"walk_41","mix":{"blend":0.5},"drive_facing":true}
  },
  "nodes":[
    {"id":"stride","op":"motion_match"},
    {"id":"body","op":"mover","input":"stride"}
  ]
}
```

---

## 6. 验证命令与测试覆盖

### 6.1 验证命令

```powershell
# 运行 engine-mover 全量单元测试
cargo test -p engine-mover

# 运行与 QueryWorld + UAF 联动的 15 项端到端攀爬、滑铲与固定步回滚集成测试
cargo test -p engine-uaf --test traversal

# 验证工作区生产依赖边界
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 测试覆盖清单

#### `engine-mover` 单元测试（7 项）

| 测试文件 | 测试用例 | 验证要点 |
| :--- | :--- | :--- |
| [src/activation.rs](../../crates/engine-mover/src/activation.rs) | `mover_activation_respects_enter_exit_hysteresis` | `MoverActivationConfig` 128–144 m 进入/退出迟滞环判定 |
| [src/layered.rs](../../crates/engine-mover/src/layered.rs) | `mover_modes_layered_dash_and_trajectory` | 冲刺行走速度、未来轨迹预测与 `DashMove` `Override` 叠加层自动到期 |
| [src/mover.rs](../../crates/engine-mover/src/mover.rs) | `fixed_movement_preserves_short_press_and_frame_rate_independent_travel` | $30 / 60 / 144\text{ FPS}$ 下单帧短按起跳与总水平/竖直位移误差 $< 10^{-5}\text{ m}$ |
| [src/mover.rs](../../crates/engine-mover/src/mover.rs) | `edge_survives_a_zero_step_and_is_consumed_once_across_six_steps` | 零步帧锁存按键边沿，跨 6 子步帧仅触发一次跳跃并保留插值起止对 |
| [src/mover.rs](../../crates/engine-mover/src/mover.rs) | `a_hold_cannot_consume_the_second_jump_and_landing_rearms_both` | 长按跳跃键不连发二段跳、松开再按触发二段跳、落地重置双跳次数 |
| [src/mover/simulation.rs](../../crates/engine-mover/src/mover/simulation.rs) | `one_receipt_per_new_step_keeps_frame_edges_and_ignores_invalid_samples` | `StepGraph` 严格每新步回执一次、过滤重复 `StepPlan` 与 `NaN` 根位移提案 |
| [src/mover/simulation.rs](../../crates/engine-mover/src/mover/simulation.rs) | `graph_cannot_replace_dash_or_explicit_displacement_even_if_it_submits_a_move` | `DashMove` 与显式 `warped_root_motion` 优先级高于 `StepGraph` 提案 |

#### 跨模块联调集成测试（[crates/engine-uaf/tests/traversal.rs](../../crates/engine-uaf/tests/traversal.rs) 与 [fixed_step.rs](../../crates/engine-uaf/tests/traversal/fixed_step.rs)，15 项）

完整覆盖自动翻越探测、宽平台攀爬分类、原地起跳翻越、障碍卸载/中途插入阻挡熔断、滑铲钻矮梁净空校验、复合碰撞体与拼接甲板识别、动作请求序列号重触发、重叠 `StepPlan` 去重、以及 `MoverCheckpoint` 全状态回滚恢复。
