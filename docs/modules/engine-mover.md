# `engine-mover` — Mover 2.0 角色运动学控制、分层运动与几何翻越

- **所属层级**：Layer 1 — 资产与模拟领域层（Character Kinematics, Layered Moves & Geometric Traversal Layer）
- **Crate 路径**：`crates/engine-mover`
- **工作区依赖**：仅 `engine-core`、`engine-physics`（及 `glam`、`serde`）；**零 `engine-uaf` 编译依赖**，通过 `engine_core::motion` 与 `StepGraph` 抽象契约实现零循环耦合。

---

## 1. 模块职责与系统定位

`engine-mover` 对标 Unreal Engine Mover 2.0 数据驱动运动架构，承担四项核心职责：

1. **纯值权威同步状态与开放式运动模式状态机（`MoverSyncState` & `MovementMode`）**：以纯数据 `MoverSyncState` 承载角色脚底大世界坐标、朝向、速度、接地法线与支撑实体，内置 `WalkingMode`、`FallingMode`、`SlidingMode`、`TraversalMode`，并支持通过 `ModeId(u32)`（自定义 `>= 1024`）注册任意扩展运动模式。
2. **可回滚分层运动合成（`LayeredMove`）**：支持带持续时长与语义标志位（`LayerFlags`）的瞬态叠加层（如冲刺 `DashMove`），按 `MixMode::{Additive, Override, Blend(w)}` 与基础模式合成提议速度 `ProposedMove`。
3. **确定性子步扫掠滑移、移动平台基底跟随、胶囊体地面支撑与四阶段几何翻越（`apply_support_carry` / `sweep_and_slide` / `resolve_ground_support` & `traversal`）**：基于无锁只读 `PhysicsSceneQuery`（及子步插值视图 `SubstepQuery`）在接地非翻越步首调用 `apply_support_carry` 继承移动/旋转平台的刚体位移（带顶棚防穿透垂直抬升 + 水平扫掠）与偏航增量（不污染角色自主速度 `velocity`）；随后对标 UE6 `UGroundMovementUtils` + `UFloorQueryUtils` + `FMovementRecord` 执行 4 次迭代胶囊体扫掠（分离 `total_delta` 与 `relevant_delta`）、斜坡切面偏转、兼容胶囊下半球边缘接触与扶手侧滑的接地自动跨阶（`TryMoveToStepUp` + 踏面法线探针 `probe_walkable_tread`）、带立面缩径防刮蹭与悬崖栖息半径（Perch Radius）判定的胶囊体向下地面支撑扫掠、滑铲缩高净空球检测、四阶段 Vault/Mantle 几何探测与全路径逐帧胶囊体无碰撞预演。
4. **轨迹预测与双模根运动桥接**：输出角色局部空间未来 `[0.2s, 0.4s, 0.6s]` 轨迹预测 `TrajectoryPrediction` 供 Motion Matching 消费，并同时支持无状态 `MotionProgram`（`mover_actions`）与有状态固定步 `StepGraph` 双阶段根运动握手及本地回滚快照 `MoverCheckpoint`。

---

## 2. 真实源码目录结构

```text
crates/engine-mover/src/
├── lib.rs              # 公共类型与 engine_core::motion::* 重导出
├── activation.rs       # MoverActivationConfig (默认 128 m / 144 m XZ 滞回激活带)
├── modes.rs            # ModeId(u32), MoveContext, MovementMode trait 及 Walking/Falling/Traversal/Sliding 实现
├── layered.rs          # SnapshotLayer, LayerFlags, LayeredMove trait 与内置 DashMove
├── traversal.rs        # can_stand 滑铲起身净空球检测, probe_traversal 四阶段探测, admissible 预演与差分根步进
└── mover.rs            # MoverSyncState, MoverInputCmd, MovementFrame, MoverComponent 主状态机与轨迹预测
    ├── playback.rs     # 固定步动作播放器 Player, StepReport, display_motion 插值与回滚快照 MoverCheckpoint
    └── simulation.rs   # MotionSources, GraphStep, ResolvedStep, GraphMove 与固定步动画图握手契约 StepGraph
```

---

## 3. 核心数据结构与状态布局

- **`MoverSyncState`（`Copy + Serialize + Deserialize` 权威状态）**：
  - `position: DVec3`：角色**脚底中心（Feet）**的双精度 LWC 世界坐标；物理胶囊体中心位于 $\mathbf{p}_{\text{feet}} + (h_{\text{cur}} + r)\hat{\mathbf{y}}$。
  - `orientation: Quat`, `velocity: Vec3`, `active_mode: ModeId`, `grounded: bool`, `ground_normal: Vec3`, `support: Option<EntityId>`, `mode_time: f32`, `jumps: u8`, `traversal: Option<TraversalPath>`, `dashing: bool`。
- **`MoverComponent` 与 `MovementFrame`**：
  - 默认站立胶囊体 `capsule_half_height = 0.55 m`、`capsule_radius = 0.30 m`（总高 `1.70 m`；滑铲时半高缩至 `0.20 m`），`max_step_height = 0.28 m`，`max_jumps = 2`，`jump_speed = 5.6 m/s`。
  - `MovementFrame` 维护跨 0 步高刷渲染帧的 3 位按键上升沿锁存器 `pending_buttons`（`jump | vault | slide`，确保高帧率下按键边沿绝不漏触发或重触发）、未消费外部根位移 `pending_root`、单步审计日志 `reports: Vec<StepReport>`、动作游标 `Player` 以及供渲染插值 `display_pose(alpha)` 使用的上一子步姿态 `previous`。
- **`MoverCheckpoint`**：深拷贝 `MoverComponent` 的全部同步状态、活跃 `LayeredMove` 快照与 `Player` 动画游标（零物理句柄持有），支持 `checkpoint()` / `restore()` 本地预测回滚重演。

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
3. **有状态固定步双阶段握手 `StepGraph`**：
   - 扫掠前调用 `propose(GraphStep)`：仅在无翻越、无分层技能、无 `MotionProgram` 抢占时（`can_drive == true`）允许 UAF 图提交 `GraphMove`；
   - 扫掠与接地裁决后调用 `resolve(ResolvedStep)`：将经碰撞裁剪后的真实位移 `report.accepted`、单步着地事件与轨迹预测回传 UAF 推进固定步姿态求值与 `PoseHistory` 写入。

---

## 5. 核心算法与数学公式

### 5.1 4 次迭代胶囊体 Sweep & Slide、下半球跨阶与胶囊体地面支撑（`mover.rs`）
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

### 5.3 未来轨迹预测（`predict`）
在 $t \in \{0.2, 0.4, 0.6\}\text{ s}$ 三个未来采样点，将当前水平碰撞后速度 $\mathbf{v}$ 向期望输入速度 $\mathbf{v}_{\text{desired}}$ 按权重 $w(t) = \min(2.5 t, 1.0)$ 线性混合，转换至角色局部水平坐标系输出 `TrajectoryPrediction`。

---

## 6. 相关文档

- 同步空间查询世界（`QueryWorld`）：[engine-physics.md](engine-physics.md)
- UAF 动画框架与 Motion Matching：[engine-uaf.md](engine-uaf.md)
- 跨模块运动桥接契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
