# `engine-mover` — 角色移动、分层运动与翻越

- **所属层级**　Layer 1
- **Crate 路径**　`crates/engine-mover`
- **实现入口**　[mover.rs](../../crates/engine-mover/src/mover.rs) · [modes.rs](../../crates/engine-mover/src/modes.rs) · [layered.rs](../../crates/engine-mover/src/layered.rs) · [trajectory.rs](../../crates/engine-mover/src/trajectory.rs) · [traversal.rs](../../crates/engine-mover/src/traversal.rs)

## 职责与边界

移动器把输入、当前状态和碰撞查询变成角色的新姿态及预测轨迹。姿态求值和刚体求解各自由动画与物理系统负责，运动协作通过公共数据约定。

- **工作区依赖**　`engine-core`、`engine-physics`（外部核心依赖 `glam`、`serde`；与 `engine-uaf` 的无循环契约见 [跨模块契约](../contracts-and-interfaces.md)）。

## 数据流与生命周期

固定步开始时读取命令和当前移动模式，应用分层运动与约束，扫掠后消耗本步时间。模式变化需处理剩余时间。结果回写角色状态，后续动画从同一轨迹采样。

### 协作模块与运行条件

`engine-mover` 采用 Mover 2.0 数据驱动运动架构，承担四项核心职责：

1. **开放式运动模式与子步时间退还（`src/modes.rs`、`src/transitions.rs`）**　以纯值 `MoverSyncState` 承载脚底坐标、朝向、速度、接地法线与支撑实体；内置 `WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode` 并支持开放 `ModeId(u32)`（`>= 1024`）；提供全局/局部可插拔 `MovementTransition` 管线与 `RemainingMs` 步内时间退还循环（每固定步最多 `MAX_SUBSTEP_REFUNDS = 3` 次模式交接，守恒单步总时长 `FIXED_DT`）。
2. **即时效应、持久化修改器、回滚黑板与分层运动（`src/modifiers.rs`、`src/layered.rs`）**　支持步前原子 `InstantMovementEffect`（`JumpImpulseEffect`、`KnockbackImpulseEffect`）、基于 `GameplayTagRegistry` 精确/层级取消的 `MovementModifier`（如 `StanceModifier`）、可随 `MoverCheckpoint` 原子回滚的 `SimBlackboard`，以及按 `MixMode::{Additive, Override, Blend(w)}` 叠加的 `LayeredMove`（`DashMove`）。
3. **子步扫掠滑移、平台随行、动态反作用与几何翻越（`src/mover/sweep.rs`、`src/mover/ground.rs`、`src/traversal.rs`）**　通过无锁只读 `PhysicsSceneQuery`（及 `SubstepQuery`）在接地步首调用 `apply_support_carry` 继承移动/旋转平台位移与偏航增量，离地时按 `inherit_moving_base_velocity` 继承切向线速度与抬升速度；执行 4 次迭代胶囊体扫掠、斜坡偏转、自动跨阶、栖息半径地面判定、净空球检测与四阶段 Vault/Mantle 探测，并按 `GroundReactionConfig` 向 `BodyKind::Dynamic` 刚体施加限幅反作用冲量。
4. **轨迹预测与双模根运动桥接（`src/trajectory.rs`、`src/mover/simulation.rs`）**　维护 `2.0 s` 回滚安全 `TrajectoryHistory` 并用当前 `MovementMode` 前向推演 `0.6 s` 未来轨迹与启停/急转意图，同时支持无状态 `MotionProgram` 与有状态固定步 `StepGraph` 握手。

### 状态布局

- **`MoverSyncState`（`Copy + Serialize + Deserialize`）**
  - `position: DVec3`：角色**脚底中心（Feet）**的双精度 LWC 世界坐标；物理胶囊体中心位于 $\mathbf{p}_{\text{feet}} + (h_{\text{cur}} + r)\hat{\mathbf{y}}$。
  - `orientation: Quat`、`velocity: Vec3`、`active_mode: ModeId`、`grounded: bool`、`ground_normal: Vec3`、`support: Option<EntityId>`、`mode_time: f32`、`jumps: u8`、`traversal: Option<TraversalPath>`、`dashing: bool`。
- **`MoverComponent` 与 `MovementFrame`**
  - 默认站立胶囊体 `capsule_half_height = 0.55 m`、`capsule_radius = 0.30 m`（总高 `1.70 m`；滑铲半高 `0.20 m`），`max_step_height = 0.28 m`，`max_jumps = 2`，`jump_speed = 5.6 m/s`；激活带 `MoverActivationConfig` 默认 `128 m / 144 m` XZ 滞回。
  - `MovementFrame` 维护跨 0 步高刷渲染帧的 3 位按键上升沿锁存器 `pending_buttons`（`jump | vault | slide`）、32 位项目边缘 `pending_actions`、未消费外部根位移 `pending_root`、稳态 `>= 60 FPS` 内联存储 + 溢出复用的 `ReportStorage`、动作游标 `Player` 及供渲染插值 `display_pose(alpha)` 使用的上一子步姿态 `previous`。
  - `teleport(feet)` 立即更新脚底位置，清除旧插值、支撑和分层运动，通知项目策略复位。多次传送合并到最后一次。`reset_frame` 清空固定步历史，保留尚待发布的传送。宿主用 `has_pending_teleport` 选取待同步项，在积分前调用 `take_teleport` 消费一次。该标志与其他移动状态一起进入检查点。
- **`SimBlackboard`、`GroundReactionConfig` 与 `MoverCheckpoint`**
  - `SimBlackboard` 集中存储移动平台锚点 `RelativeBaseAnchor`、聚合标签 `active_tags: GameplayTagContainer`、`speed_scale`、`capsule_half_height_override` 与确定性哈希标量表。
  - `GroundReactionConfig`（默认关闭，`character_mass_kg = 75.0`、`fractional_ground_reaction = 0.85`、`radial_force_limit = 400.0 N`）控制向 `BodyKind::Dynamic` 支撑面与顶推刚体发射限幅反作用冲量；Mover 按实体合并冲量，`engine-sim` 通过 `drain_reactions()` 写入 `PhysicsInputBuffer::impulses`。
  - `MoverCheckpoint` 深拷贝 `MoverSyncState`、`SimBlackboard`、`TrajectoryHistory`、活跃 `LayeredMove`、队列中的 `InstantMovementEffect`、全部 `MovementModifier`、项目策略、输入边缘与 `Player` 游标（不持有物理句柄），支持预测回滚完整重演。

### 根运动与动画协同契约

完整跨模块三方协议见 [跨模块契约](../contracts-and-interfaces.md)，本包侧三个窄接口规则如下：

1. **声明式 `mover_actions` 与无状态 `MotionProgram`**　动画求值图通过 `mover` 节点与 `mover_actions` 表将片段暴露给 `MoverComponent::Player` 驱动步进与回滚（由单元测试直接校验以下示例）：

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

2. **只读几何翻越接口 `TraversalMotion`**　`Mover` 独立探测出 `TraversalProbe`，交由 `TraversalMotion::choose` 挑选代价最低且通过 `Mover::admissible` 逐帧胶囊体碰撞校验的翻越轨迹，碰撞权威归 `Mover`。
3. **有状态固定步双阶段握手 `StepGraph`**（由 `crates/engine-sim/src/sim_runtime/movement/animation.rs` 中的 `Driver` 对接 UAF）：
   - 扫掠前调用 `propose(GraphStep)`：仅在无翻越、无分层技能、无 `MotionProgram` 位移且无显式 `warped_root_motion` 时接受 UAF 图返回的 `GraphMove`；在当前子步结束的技能仍参与本次混合并阻止图接管位移。
   - 扫掠与接地裁决后调用 `resolve(ResolvedStep)`：将碰撞裁剪后的真实位移 `report.accepted`、单步着地事件与轨迹预测回传 UAF 推进固定步姿态求值与 `PoseHistory` 写入。

### 计算方法与适用条件

#### 4 次迭代胶囊体 Sweep & Slide、自动跨阶与地面支撑（`src/mover/sweep.rs`、`src/mover/ground.rs`）
- **扫掠起点与双账本位移记录**　以 $\mathbf{O} = \mathbf{p}_{\text{feet}} + (h + r + 0.01)\hat{\mathbf{y}}$ 为起点最多迭代 4 次，分离累积更新位置的 `total_delta` 与更新自主速度的 `relevant_delta`（离散跨阶抬升与皮肤退穿仅计入 `total_delta`，避免向 `velocity.y` 注入伪垂直速度尖峰）。命中 `toi > 0` 时留出 `1 mm` 安全裕量：
  $$\Delta\mathbf{p}_{\text{safe}} = \mathbf{d}_{\text{rem}} \cdot \operatorname{clamp}\!\left(\text{toi} - \frac{0.001}{\|\mathbf{d}_{\text{rem}}\|},\ 0,\ 1\right)$$
- **斜坡切面偏转（`ComputeDeflectedMoveOntoRamp`）**　接地且 `toi > 0`、`n_y >= 0.65` 时先推进 $\Delta\mathbf{p}_{\text{safe}}$，再将剩余水平位移 $\Delta\mathbf{h} = (d_x, 0, d_z)$ 投影至斜坡切平面 $\Delta y = -(n_x d_x + n_z d_z)/n_y$（对 $H_{\text{step}}$ 限幅）。
- **接地自动跨阶与踏面法线探针（`TryMoveToStepUp` + `probe_walkable_tread`）**　凡接地受阻（$n_y < 0.65$ 或 $\text{toi} = 0$）且接触点高度位于 $(y_{\text{feet}} + 0.002,\ y_{\text{feet}} + r + 2h]$ 内，先推进 $\Delta\mathbf{p}_{\text{safe}}$ 贴近阶面，再依次执行：① 向上扫掠 $H_{\text{step}}$ 得净空 $L$；② 沿水平剩余位移前探（撞击侧墙/扶手时按水平投影法线在抬升态侧滑推进）；③ 向下扫掠 $L + 0.03$，并通过 `probe_walkable_tread` 向接触棱边内侧推进 `1.5 cm` 垂直采样真实踏面法线（确认 $n_{\text{tread},y} \ge 0.65$ 且抬升高度 $\le H_{\text{step}}$），以精确切点高度 $y_{\text{new}} = y_{\text{bot}} - (r + 0.005)$ 攀升。
- **不可走立面滑移与 `5 mm` 皮肤退穿（`TryWalkToSlideAlongSurface`）**　跨阶被拒的高墙或陡坡若满足 $0 < n_y < 0.65$，将滑移法线水平投影并归一化。起始处于 Parry `target_distance = 0.005 m` 皮肤带内（$\text{toi} = 0$ 且 $\mathbf{d}_{\text{rem}}\cdot\hat{\mathbf{n}}_{\text{slide}} \ge -10^{-6}$）时，同步向 `origin` 与 `total_delta` 施加 `5.5 mm` 退穿微推。
- **地面支撑与边缘判定**　[地面查询](../../crates/engine-mover/src/mover/ground.rs)用 `walkable_only()` 排除邻居角色和骨骼。胶囊体向下扫掠 `down + 0.015 m`，已接地时 `down = max(max_step_height, 0.22) + 0.02 m`。
  - 边缘接触点超出支撑半径 `min(r, max(0.60 × r, 0.08 m))` 时，再向下扫掠内圈确认有下级踏面。没有踏面就进入 `FALLING`。半径不足 8 厘米的胶囊直接使用自身半径。
  - 胶囊擦到相邻墙面时，尝试缩小 4 厘米重试。缩径后至少保留 8 厘米，无法缩小或仍未找到踏面时改用中心射线。`try_step_up` 跳过禁止踩踏的实体。

#### 四阶段几何翻越探测与无漂移差分步进（`src/traversal.rs`）
1. **Stage 1（迎面与吊顶过滤）**　前向胶囊体扫掠命中迎面墙体（$\hat{\mathbf{n}}\cdot\hat{\mathbf{f}} \le -0.55$）后，在膝盖高度 $y = r + 0.04$ 追加球扫掠排除下方可滑铲穿过的悬空梁，再向下射线确认顶面高度 $H \in [0.25, 1.60]\text{ m}$。
2. **Stage 2（顶面厚度 + 6 次二分精化）**　向障碍深处粗步进探测后缘断崖，再用 6 次二分搜索将厚度定位精度收敛至 $\sim 1.5\text{ mm}$。
3. **Stage 3（Mantle / Vault 分类与四向足印校验）**　厚度 $\ge 2r + 0.08$ 且台面可站立时归类为 `Mantle`，否则在 $H \le 1.25\text{ m}$ 且背面落差 $\ge 0.20\text{ m}$ 时归类为 `Vault`，并对落点四周 $\pm r$ 四个胶囊体边缘点逐一验证静态/运动学支撑存在。
4. **Stage 4（四肢接触采样与差分根步进）**　采样 `[右掌, 左掌, 右足, 左足]` 四个接触偏移供全身 IK 吸附；每子步按当前实际已消费位移作差分，消除多子步浮点累加漂移：
   $$\Delta\mathbf{p} = \mathbf{T}_{\text{anim}}(\phi_{\text{next}}) - (\mathbf{p}_{\text{current}} - \mathbf{p}_{\text{start}})$$

#### 固定步、时间退还与轨迹推演（`src/mover/step.rs`、`src/mover.rs`、`src/trajectory.rs`）
- **效果、修饰器与分层混合**　每固定步按入队顺序消费一次性效果并复用队列容量；批量取消与计时到期共用有序原地筛选，每个移除项调用一次 `on_end`，再按保留顺序重建黑板聚合；分层动作按原顺序混合并原地移除已结束项。
- **转换优先级**　先按注册顺序检查全局转换，再检查当前模式局部转换；首个指向其他模式的结果触发 `on_trigger` 并切换模式；扫掠后未命中时才检查模式自身的 `evaluate_transition`。
- **步内时间退还（`RemainingMs`）**　空中角色在 $\text{toi} \in (0.05, 0.95)$ 触地时可仅消费 $\Delta t_{\text{used}} = \max(\Delta t \cdot \text{toi},\ 10^{-4})$。若转换允许退还，或未发生转换且已接地，且剩余时长 $> 10^{-4}\text{ s}$，则继续积分。`refund_time = true` 本身不产生额外时间。每固定步最多退还 `MAX_SUBSTEP_REFUNDS = 3` 次，`StepGraph::propose` 仅在首个子片调用。
- **过去 + 未来模式推演与运动意图分析（`predict_with_query`）**
  - [历史轨迹](../../crates/engine-mover/src/trajectory.rs)保留最近 120 个固定步。以写入位置为界，倒序遍历两段连续样本，按时间插值位置、速度和朝向。超出历史范围时取最旧样本。动画使用 `[-0.6, -0.4, -0.2] s` 三个局部样本 `past_points`。
  - 未来轨：复制当前 `MoverSyncState`，调用当前 `MovementMode::generate_move` 与 `blackboard.speed_scale` 以 `FIXED_DT` 前向滚动 36 步（`0.6 s`），采样 `[+0.2, +0.4, +0.6] s` 的 `points`；开启 `predict_wall_deflection` 时每 4 步执行前向球体扫掠，遇阻将预测速度切向投影并标记 `wall_deflected = true`；
  - 意图分析（`TrajectoryAnalysis`）：水平速度 $> 0.5\text{ m/s}$ 且期望速度 $< 0.15\text{ m/s}$ 时标记 `is_stopping` 并记录 `time_to_stop_s` 与局部急停落点 `projected_stop_offset`；期望水平方向与当前速度夹角 $|\theta| > 110^\circ$ 时标记 `is_pivoting` 并输出带符号转角 `pivot_angle_rad`。

### 项目移动策略

角色可用 `set_policy` 安装一个可克隆的 [MovementPolicy](../../crates/engine-mover/src/mover/policy.rs)。无策略沿用默认模式。每个角色独占计时器和状态，`policy::<T>()` 只读。按角色安装一次，替换或移除时丢弃旧策略和待消费的按键。回滚用 `MoverCheckpoint` 恢复完整策略，仅序列化 `MoverSyncState` 不含这份状态。

1. `ActionButtons` 的 32 个槽位由项目定义。按住取本帧值，按下按位合并。没有固定步时保留，同一动作的多次短按折叠为一次，首次获准的步消费后清零。失焦或暂停可调用 `clear_input` 清除边缘和待组合手势。传送还调用 `teleport` 重置已接受的运动。
2. [步进器](../../crates/engine-mover/src/mover/step.rs)在支撑面带动后用 `ControlStep` 提供当前位置、只读查询和起身净空。`plan` 每固定步执行一次，可改写该步命令。普通跳跃仍受 `max_jumps` 限制。项目额外起跳用 `Launch` 提供有限世界速度（米/秒）和从 1 开始的动画序号，项目自行限制次数。
3. `low = Some(true)` 申请缩短胶囊，`Some(false)` 请求起身，仍须通过顶部球扫掠。`None` 保留内置定时滑行。地面或空中可请求攀上可站立台面，仍须通过 [UAF 路径和胶囊准入](../../crates/engine-mover/src/traversal.rs)，失去支撑时取消。
4. `velocity` 在默认模式之后、修改器与分层运动之前给出速度，可因落地退还余时而重复调用。此处不能扣体力或推进计时。已接管速度的步不接受动画图替换位移，仍向图回报扫掠后的结果。项目实例见[移动与体力](game-skyway.md#移动与体力)。

## 修改与扩展

引入新移动模式时先定义进入、退出、抢占与时间退还，再处理斜坡、台阶和悬空边界。若动作由动画驱动，明确根位移由谁消费以及中途取消怎样恢复。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-mover`。

同一条输入分别用不同帧率与暂停单步重放。核对水平位移、落脚点、翻越失败回退和步号。出现抖动时联合检查 [动画](engine-uaf.md) 的根运动与 [仿真](engine-sim.md) 的插值。

### 关联文档

- 同步空间查询世界（`QueryWorld`）：[engine-physics.md](engine-physics.md)
- UAF 动画框架与 Motion Matching：[engine-uaf.md](engine-uaf.md)
- 跨模块运动桥接契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
