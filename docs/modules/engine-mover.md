# `engine-mover` — Mover 2.0 角色运动学控制、分层运动与几何翻越

- **所属层级**：Layer 1 — 资产与模拟领域层（Character Kinematics, Layered Moves & Geometric Traversal Layer）
- **Crate 路径**：`crates/engine-mover`
- **工作区依赖**：仅 `engine-core`、`engine-physics`（及 `glam`、`serde`）；**零 `engine-uaf` 编译依赖**，通过 `engine_core::motion` 与 `StepGraph` 抽象契约实现零循环耦合。

---

## 1. 模块职责与系统定位

`engine-mover` 对标 Unreal Engine Mover 2.0 数据驱动运动架构，承担四项核心职责：

1. **纯值权威同步状态、开放式运动模式状态机、可插拔转换与子步时间退还（`MoverSyncState` / `MovementMode` / `MovementTransition` / `RemainingMs`）**：以纯数据 `MoverSyncState` 承载角色脚底大世界坐标、朝向、速度、接地法线与支撑实体，内置 `WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode` 并支持开放 `ModeId(u32)`（`>= 1024`）；提供全局与按模式可插拔 `MovementTransition` 管线与 `RemainingMs` 步内时间退还循环（每固定步最多 `MAX_SUBSTEP_REFUNDS = 3` 次模式交接，严格守恒单步总时长 `FIXED_DT` 且每固定步至多触发一次 `StepGraph` 握手）。
2. **即时效应、持久化修改器、回滚安全黑板与可回滚分层运动（`InstantMovementEffect` / `MovementModifier` / `SimBlackboard` / `LayeredMove`）**：提供步前原子执行的 `InstantMovementEffect`（内置 `JumpImpulseEffect`、`KnockbackImpulseEffect`）、支持基于 `GameplayTagRegistry` 精确/层级取消的持久或定时 `MovementModifier`（内置统一姿态缩高与速度缩放的 `StanceModifier`）、可随 `MoverCheckpoint` 原子回滚的 `SimBlackboard`（缓存 `RelativeBaseAnchor`、`active_tags`、`speed_scale`、`capsule_half_height_override` 与确定性哈希标量表），以及按 `MixMode::{Additive, Override, Blend(w)}` 叠加的 `LayeredMove`（`DashMove`）。
3. **确定性子步扫掠滑移、移动平台离地动量继承、动态刚体反作用力与四阶段几何翻越（`apply_support_carry` / `sweep_and_slide` / `resolve_ground_support` / `GroundReactionConfig` & `traversal`）**：基于无锁只读 `PhysicsSceneQuery`（及 `SubstepQuery`）在接地步首调用 `apply_support_carry` 继承移动/旋转平台的刚体位移与偏航增量并记录 `RelativeBaseAnchor`，起跳或走出平台边缘时按 `inherit_moving_base_velocity` 自动继承切向线速度与向上抬升速度（对标 UE6 `BasedMovementUtils`）；随后对标 UE6 `UGroundMovementUtils` + `UFloorQueryUtils` + `FMovementRecord` 执行 4 次迭代胶囊体扫掠（分离 `total_delta` 与 `relevant_delta`）、斜坡切面偏转、接地自动跨阶与踏面法线探针、立面缩径防刮蹭与悬崖栖息半径判定、滑铲与 `StanceModifier` 净空球检测、四阶段 Vault/Mantle 探测与全路径胶囊体预演，并支持可选 `GroundReactionConfig`（对标 UE6 `ChaosMover`）向所站立或顶推的 `BodyKind::Dynamic` 刚体发射受 `radial_force_limit` 限幅的双向重力/水平反作用冲量。
4. **2.0 秒回滚安全轨迹历史、模式推演未来预测与双模根运动桥接**：维护 120 帧（`2.0 s`）回滚安全 `TrajectoryHistory` 环形缓冲，利用当前活跃 `MovementMode::generate_move` 执行 36 步（`0.6 s`）前向推演与可选贴墙偏转预判（`predict_wall_deflection`），输出包含过去 `[-0.6, -0.4, -0.2] s`、未来 `[+0.2, +0.4, +0.6] s` 与 `TrajectoryAnalysis`（`is_stopping` / `is_pivoting > 110°` / `projected_stop_offset` / `wall_deflected`）的完整 `TrajectoryPrediction`，同时支持无状态 `MotionProgram`（`mover_actions`）、有状态固定步 `StepGraph` 与零堆稳态 `ReportStorage`。

---

## 2. 真实源码目录结构

```text
crates/engine-mover/src/
├── lib.rs              # 公共类型与 engine_core::motion::* 重导出
├── activation.rs       # MoverActivationConfig (默认 128 m / 144 m XZ 滞回激活带)
├── modes.rs            # ModeId(u32), MoveContext, MovementMode trait 及 Walking/Falling/Traversal/Sliding 实现
├── transitions.rs      # MAX_SUBSTEP_REFUNDS(3), TransitionEvalResult, 可插拔 MovementTransition trait
├── modifiers.rs        # RelativeBaseAnchor, SimBlackboard, InstantMovementEffect, MovementModifier 与 StanceModifier
├── trajectory.rs       # 2.0 s TrajectoryHistory 环形缓冲, 36 步模式推演 predict_with_query, 贴墙预判与 TrajectoryAnalysis
├── layered.rs          # SnapshotLayer, LayerFlags, LayeredMove trait 与内置 DashMove
├── traversal.rs        # can_stand 滑铲/Stance 起身净空球检测, probe_traversal 四阶段探测, admissible 预演与差分根步进
└── mover.rs            # MovementFrame 与 MoverComponent 公开状态机门面、修饰器管理与帧模拟调度
    ├── state.rs        # MoverSyncState, MoverInputCmd, ProposedMove, MovementEvents, GroundReactionConfig 与朝向辅助
    ├── step.rs         # 固定步 integrate 循环、RemainingMs 时间退还、移动平台跟随、可插拔转换、分层混合与步报告记录
    ├── sweep.rs        # 4 次迭代胶囊体 Sweep & Slide、斜坡切面偏转、自动跨阶与动态推力反作用
    ├── ground.rs       # 胶囊体地面支撑 find_floor_support、踏面法线探针、栖息半径判定与 resolve_ground_support
    ├── playback.rs     # 稳态零堆内联 ReportStorage, 动作播放器 Player, StepReport, display_motion 插值与 MoverCheckpoint
    ├── simulation.rs   # MotionSources, GraphStep, ResolvedStep, GraphMove 与固定步动画图握手契约 StepGraph
    └── tests/          # 按主题拆分的运动学单元测试 (mod.rs, modifiers_trajectory.rs, platforms.rs, simulation.rs, sweep_steps.rs)
```

---

## 3. 核心数据结构与状态布局

- **`MoverSyncState`（`Copy + Serialize + Deserialize` 权威状态）**：
  - `position: DVec3`：角色**脚底中心（Feet）**的双精度 LWC 世界坐标；物理胶囊体中心位于 $\mathbf{p}_{\text{feet}} + (h_{\text{cur}} + r)\hat{\mathbf{y}}$。
  - `orientation: Quat`, `velocity: Vec3`, `active_mode: ModeId`, `grounded: bool`, `ground_normal: Vec3`, `support: Option<EntityId>`, `mode_time: f32`, `jumps: u8`, `traversal: Option<TraversalPath>`, `dashing: bool`。
- **`MoverComponent` 与 `MovementFrame`**：
  - 默认站立胶囊体 `capsule_half_height = 0.55 m`、`capsule_radius = 0.30 m`（总高 `1.70 m`；滑铲时半高缩至 `0.20 m`），`max_step_height = 0.28 m`，`max_jumps = 2`，`jump_speed = 5.6 m/s`。
  - `MovementFrame` 维护跨 0 步高刷渲染帧的 3 位按键上升沿锁存器 `pending_buttons`（`jump | vault | slide`，确保高帧率下按键边沿绝不漏触发或重触发）、未消费外部根位移 `pending_root`、稳态 `>= 60 FPS` 零堆内联存储 + 溢出复用的 `ReportStorage`、动作游标 `Player` 以及供渲染插值 `display_pose(alpha)` 使用的上一子步姿态 `previous`。
- **`SimBlackboard`、`GroundReactionConfig` 与 `MoverCheckpoint`**：
  - `SimBlackboard` 集中存储移动平台锚点 `RelativeBaseAnchor`、聚合标签 `active_tags: GameplayTagContainer`、`speed_scale`、`capsule_half_height_override` 与确定性哈希标量表；
  - `GroundReactionConfig`（默认关闭，`character_mass_kg = 75.0`、`fractional_ground_reaction = 0.85`、`radial_force_limit = 400.0 N`）控制向 `BodyKind::Dynamic` 支撑面与顶推刚体发射受限幅的反作用冲量。Mover 按实体合并冲量，`engine-sim` 通过 `drain_reactions()` 收集并写入 `PhysicsInputBuffer::impulses`。
  - `MoverCheckpoint` 深拷贝 `MoverSyncState`、`SimBlackboard`、2.0 s `TrajectoryHistory`、活跃 `LayeredMove`、队列中的 `InstantMovementEffect`、全部 `MovementModifier` 与 `Player` 动画游标（零物理句柄持有），支持本地预测回滚完全重演。

---

## 4. 公共接口与零循环根运动契约

`engine-mover` 通过三个窄接口在不依赖 `engine-uaf` 的前提下完成双向运动学协同：

1. **声明式 `mover_actions` 与无状态 `MotionProgram`**：动画求值图可通过 `mover` 节点与 `mover_actions` 表将指定片段暴露给 `MoverComponent::Player` 驱动步进与回滚（由编译期测试直接校验以下图规范）：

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

2. **只读几何翻越接口 `TraversalMotion`**：`Mover` 独立探测出 `TraversalProbe`，交由 `TraversalMotion::choose` 挑选代价最低且通过 `Mover::admissible` 逐帧胶囊体碰撞校验的翻越轨迹，碰撞权威始终归属 `Mover`。
3. **有状态固定步双阶段握手 `StepGraph`** 由 `engine-sim` 的 `movement/animation.rs` 中的 `Driver` 对接 UAF。
   - 扫掠前调用 `propose(GraphStep)`。仅在无翻越、无分层技能、无 `MotionProgram` 位移和显式 `warped_root_motion` 时，Mover 才接受 UAF 图返回的 `GraphMove`。在当前子步结束的技能仍参与本次混合，并阻止图接管位移。
   - 扫掠与接地裁决后调用 `resolve(ResolvedStep)`：将经碰撞裁剪后的真实位移 `report.accepted`、单步着地事件与轨迹预测回传 UAF 推进固定步姿态求值与 `PoseHistory` 写入。

---

## 5. 核心算法与数学公式

### 5.1 4 次迭代胶囊体 Sweep & Slide、下半球跨阶与胶囊体地面支撑（`mover/sweep.rs`、`mover/ground.rs`）
- **扫掠起点与双账本位移记录（对标 UE6 `FMovementRecord`）**：以 $\mathbf{O} = \mathbf{p}_{\text{feet}} + (h + r + 0.01)\hat{\mathbf{y}}$ 为起点最多迭代 4 次，同时累积更新位置的 `total_delta` 与更新自主速度的 `relevant_delta`（离散跨阶抬升与皮肤退穿仅计入 `total_delta`，绝不向 `velocity.y` 注入伪垂直速度尖峰）。命中 `toi > 0` 时留出 `1 mm` 安全裕量：
  $$\Delta\mathbf{p}_{\text{safe}} = \mathbf{d}_{\text{rem}} \cdot \operatorname{clamp}\!\left(\text{toi} - \frac{0.001}{\|\mathbf{d}_{\text{rem}}\|},\ 0,\ 1\right)$$
- **斜坡切面偏转（`ComputeDeflectedMoveOntoRamp`）**：接地且 `toi > 0`、`n_y >= 0.65` 时先推进 $\Delta\mathbf{p}_{\text{safe}}$，再将剩余水平位移 $\Delta\mathbf{h} = (d_x, 0, d_z)$ 保持水平分量投影至斜坡切平面 $\Delta y = -(n_x d_x + n_z d_z)/n_y$（并对 $H_{\text{step}}$ 限幅）。
- **接地自动跨阶与踏面法线探针（`TryMoveToStepUp` + `probe_walkable_tread`）**：当胶囊体下半球撞击高度 $H \le r$ 的路肩或窄踏步台阶棱边时，球面径向法线 $n_y = (Y_{\text{bot}} - H)/r_{\text{eff}}$ 可落在 $(0, 0.65)$ 甚至更高。凡接地受阻（$n_y < 0.65$ 或 $\text{toi} = 0$）且接触点高度位于 $(y_{\text{feet}} + 0.002,\ y_{\text{feet}} + r + 2h]$ 内，先推进 $\Delta\mathbf{p}_{\text{safe}}$ 贴近阶面，再依次执行：① 向上扫掠 $H_{\text{step}}$ 得净空 $L$；② 沿水平剩余位移前探（若撞击楼梯侧墙/扶手则按水平投影法线在抬升态侧滑推进）；③ 向下扫掠 $L + 0.03$，并通过 `probe_walkable_tread` 向接触棱边内侧推进 `1.5 cm` 垂直采样真实踏面法线（确认 $n_{\text{tread},y} \ge 0.65$ 且抬升高度 $\le H_{\text{step}}$，严格区分平坦阶面、不可走陡坡与薄立板），以精确切点高度 $y_{\text{new}} = y_{\text{bot}} - (r + 0.005)$ 平滑攀升。
- **不可走立面水平投影滑移与 `5 mm` 皮肤退穿（`TryWalkToSlideAlongSurface`）**：跨阶被拒的高墙或陡坡若满足 $0 < n_y < 0.65$，将滑移法线水平投影并归一化，防止将角色推上陡壁后再被地面支撑拉回；当起始处于 Parry `target_distance = 0.005 m` 皮肤带内（$\text{toi} = 0$ 且 $\mathbf{d}_{\text{rem}}\cdot\hat{\mathbf{n}}_{\text{slide}} \ge -10^{-6}$）时，同步向 `origin` 与 `total_delta` 施加 `5.5 mm` 退穿微推，彻底消除零 `toi` 死区。
- **胶囊体向下地面扫掠、立面缩径回退与悬崖栖息判定（`resolve_ground_support`）**：取代易在窄踏步（踏深 $D < r$）上悬挑穿模的中心零半径射线，以完整胶囊体向下扫掠 `down + 0.015`（接地时 $\text{down} = \max(H_{\text{step}}, 0.22) + 0.02$ 实现上下楼梯对称吸附）：① 若外缘接触点超出内栖息半径 $r_{\text{perch}} = \operatorname{clamp}(0.60 r, 0.08, r)$，追加 $r_{\text{perch}}$ 内核向下扫掠验证下方 `max_step_height` 内存在下级踏面（跨阶过渡保持接地，走出高崖外缘则准时脱离进入 `FALLING`）；② 若完整胶囊体刮蹭相邻垂直墙面导致踏面校验失败，自动缩径 $r - 0.04\text{ m}$ 重试一次（对标 UE6 `SWEEP_EDGE_REJECT_DISTANCE`）。

### 5.2 四阶段几何翻越探测与无漂移差分步进（`traversal.rs`）
1. **Stage 1（迎面与吊顶过滤）**：前向胶囊体扫掠命中迎面墙体（$\hat{\mathbf{n}}\cdot\hat{\mathbf{f}} \le -0.55$）后，在膝盖高度 $y = r + 0.04$ 追加球扫掠排除下方可滑铲穿过的悬空梁，再向下射线确认顶面高度 $H \in [0.25, 1.60]\text{ m}$。
2. **Stage 2（顶面厚度 + 6 次二分精化）**：向障碍深处粗步进探测后缘断崖，再用 6 次二分搜索将厚度定位精度收敛至 $\sim 1.5\text{ mm}$。
3. **Stage 3（Mantle / Vault 分类与四向足印校验）**：厚度 $\ge 2r + 0.08$ 且台面可站立时归类为 `Mantle`，否则在 $H \le 1.25\text{ m}$ 且背面落差 $\ge 0.20\text{ m}$ 时归类为 `Vault`，并对落点四周 $\pm r$ 四个胶囊体边缘点逐一验证静态/运动学支撑存在。
4. **Stage 4（四肢接触采样与无漂移差分根步进）**：采样 `[右掌, 左掌, 右足, 左足]` 四个接触偏移供全身 IK 吸附；每子步按当前实际已消费位移作差分：
   $$\Delta\mathbf{p} = \mathbf{T}_{\text{anim}}(\phi_{\text{next}}) - (\mathbf{p}_{\text{current}} - \mathbf{p}_{\text{start}})$$
   从数学上消除多子步浮点累加漂移。

### 5.3 固定步、时间退还与轨迹推演（`mover/step.rs`、`mover.rs`、`trajectory.rs`）
- **效果与修饰器**。每个固定步按入队顺序消费一次性效果并复用队列容量。批量取消和计时到期共用有序的原地筛选，每个移除项调用一次 `on_end`，再按保留顺序重建黑板聚合。分层动作也按原顺序混合并原地移除已结束项，避免多项同时结束时反复搬移后续元素。
- **转换优先级**。每次评估先按注册顺序检查全局转换，再检查当前模式的局部转换。首个指向其他模式的结果触发 `on_trigger` 并切换模式。扫掠后的评估若未命中，才检查模式自身的 `evaluate_transition`。
- **步内时间退还（`RemainingMs`）**。空中角色在 $\text{toi} \in (0.05, 0.95)$ 触地时可仅消费 $\Delta t_{\text{used}} = \max(\Delta t \cdot \text{toi},\ 10^{-4})$。若转换允许退还，或未发生转换且已接地，且剩余时长大于 $10^{-4}$ 秒，则继续积分。`refund_time = true` 本身不会产生额外时间。每个固定步最多退还 `MAX_SUBSTEP_REFUNDS = 3` 次，`StepGraph::propose` 仅在首个子片调用。
- **过去 + 未来模式推演与运动意图分类（`predict_with_query`）**：
  - 过去轨：`TrajectoryHistory`（120 帧 = `2.0 s` 环形缓冲）按历史步时回溯线性插值出 `[-0.6, -0.4, -0.2] s` 三个角色局部样本 `past_points`；
  - 未来轨：复制当前 `MoverSyncState`，调用当前活跃 `MovementMode::generate_move` 与 `blackboard.speed_scale` 以 `FIXED_DT` 前向滚动 36 步（`0.6 s`），采样 `[+0.2, +0.4, +0.6] s` 的 `points`；开启 `predict_wall_deflection` 时每 4 步执行一次前向球体扫掠，遇阻时将预测速度切向投影并标记 `wall_deflected = true`；
  - 运动意图分析（`TrajectoryAnalysis`）：在当前水平速度 $> 0.5\text{ m/s}$ 且期望速度 $< 0.15\text{ m/s}$ 时标记 `is_stopping` 并记录 `time_to_stop_s` 与局部急停落点 `projected_stop_offset`；当期望水平方向与当前速度夹角 $|\theta| > 110^\circ$ 时标记 `is_pivoting` 并输出带符号转角 `pivot_angle_rad`。

---

## 6. 相关文档

- 同步空间查询世界（`QueryWorld`）：[engine-physics.md](engine-physics.md)
- UAF 动画框架与 Motion Matching：[engine-uaf.md](engine-uaf.md)
- 跨模块运动桥接契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
