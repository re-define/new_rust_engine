# engine-mover · Mover 2.0 确定性 60 Hz 角色移动、开放模式、翻越与轨迹预测

[模块索引](../modules.md) · [包清单](../../crates/engine-mover/Cargo.toml) · [角色移动专题](../mover.md) · [动画与物理同步](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-mover` 借鉴 Unreal Engine **Mover 2.0** 架构，实现纯数据状态与模式/分层解耦的确定性 60 Hz 角色移动框架：
1. **可回滚与平滑插值的纯数据状态**：核心模拟状态集中在可序列化、可拷贝的 `MoverSyncState` 中，配合 `MoverCheckpoint` 支持精确步级回放，并通过 `display_pose(alpha)` / `display_motion(alpha)` 对最后两步执行渲染显示插值。
2. **开放式互斥移动模式 + 可扩展叠加分层移动**：使用开放数值空间的 `ModeId(u32)`（内置 `0..1024` + 自定义 `>= 1024`，每实例通过 `MoverComponent::register_mode` 挂载自定义 `MovementMode`）与带语义位标 `LayerFlags` 的 `LayeredMove`（如 `DashMove`），彻底分离基础移动规则与临时爆发位移。
3. **防穿墙 Sweep & Slide 与连续厚度覆盖的障碍翻越**：通过 `engine-core::motion` 的 `TraversalMotion` / `MotionProgram` 与 `StepGraph` 契约，在不依赖 `engine-uaf` 的前提下完成障碍测量、全路径 60 Hz 胶囊无碰撞预检、防擦壁穿隧微推、翻越撞墙即刻中止与未来 `0.2 / 0.4 / 0.6 s` 轨迹预测。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [mover.rs](../../crates/engine-mover/src/mover.rs) | `MoverComponent`、`MoverSyncState`、`MoverInputCmd`、`ProposedMove`、`MovementEvents` | 角色移动主状态机：按键上升沿锁存、按 `StepPlan` 去重固定步推进（`simulate` / `integrate`）、3 次迭代胶囊 Sweep & Slide（含擦壁/穿透防穿隧外推与翻越撞墙取消）、贴地吸附与弹簧地面脉冲、转向平滑及 3 节点预测轨迹生成 |
| [modes.rs](../../crates/engine-mover/src/modes.rs) | `ModeId(u32)`、`MoveContext`、`MovementMode`、`WalkingMode`、`FallingMode`、`TraversalMode`、`SlidingMode` | 开放 `ModeId`（内置 `WALKING=0`、`FALLING=1`、`VAULTING=2`、`MANTLING=3`、`SLIDING=4`；自定义 `FIRST_CUSTOM=1024` 与确定性 FNV-1a `ModeId::from_name`）及内置互斥模式实现 |
| [layered.rs](../../crates/engine-mover/src/layered.rs) | `MixMode`、`LayerFlags`、`SnapshotLayer`、`LayeredMove`、`DashMove` | 可克隆、有时间寿命的叠加位移层（支持 `Additive`/`Override`/`Blend(w)` 混合与 `LayerFlags::DASH` 语义标志，翻越期间自动跳过叠加） |
| [traversal.rs](../../crates/engine-mover/src/traversal.rs) | `probe_traversal`、`admissible`、`update_traversal`、`traversal_step`、`cancel_traversal`、`can_stand` | 静止按翻越时回退角色朝向探测、正面/膝盖/顶面/厚度二分扫描、消除死区的连续厚度 Vault/Mantle 判定、去重共用落点探测闭包 `probe_vault_floor`、4 肢体接触点计算、全路径 60 Hz 胶囊准入校验及滑铲低姿/起身净空检查 |
| [mover/playback.rs](../../crates/engine-mover/src/mover/playback.rs) | `StepReport`、`MoverCheckpoint`、`Player` | 驱动 `MotionProgram` 的固定步动作游标与每步回执记录，`display_motion(alpha)` 仅在同动作/同序列号/同镜像时插值，提供 `checkpoint()` / `restore()` |
| [mover/simulation.rs](../../crates/engine-mover/src/mover/simulation.rs) | `MotionSources`、`GraphStep`、`ResolvedStep`、`GraphMove`、`StepGraph` | 供固定步动画图（如 `engine-runtime` 中的 UAF 适配器）挂载的 `propose()`（碰撞前提交根位移）与 `resolve()`（碰撞后提交真实位移、事件与支撑）双向回调契约 |

---

## 3. 运行时执行流程（单步 60 Hz `integrate`）

```mermaid
flowchart TD
  IN["MoverInputCmd + StepPlan + QueryView"] --> LAT["锁存上升沿 (jump / vault / slide)<br/>累积零步帧 warped_root_motion 并按步均分"]
  LAT --> LOOP["遍历 StepPlan 新增固定步 (FIXED_DT = 1/60 s)<br/>绑定 SubstepQuery::new(q, index)"]
  LOOP --> TRV["1. update_traversal<br/>复查翻越支撑 / 滑铲起身 can_stand / probe_traversal + TraversalMotion::choose 预检"]
  TRV --> JMP["2. 消费跳跃 (支持多段跳 max_jumps)"]
  JMP --> MODE["3. MovementMode::generate_move + LayeredMove 混合"]
  MODE --> ROOT["4. 叠加 warped_root_motion / MotionProgram / StepGraph::propose"]
  ROOT --> SWP["5. 3 次迭代胶囊 Sweep & Slide<br/>擦壁/穿透沿法线微推 1–2 mm 防穿隧 · 翻越撞墙即 cancel_traversal<br/>+ 贴地吸附 + 弹簧地面冲量"]
  SWP --> RES["6. 更新朝向 / 计算实际接受 RootMotionDelta / 记录 StepReport / 回调 StepGraph::resolve"]
  RES --> TRN["7. evaluate_transition 模式切换<br/>生成 0.2 / 0.4 / 0.6 s TrajectoryPrediction"]
  TRN --> DSP["显示阶段: display_pose(alpha) / display_motion(alpha)"]
```

### 关键防错与鲁棒性机制
- **开放模式注册**：除 5 个内置模式常量外，游戏可通过 `ModeId::from_name("Swimming")` 或 `ModeId::custom(0)` 定义新模式 ID，并通过 `mover.register_mode(id, Arc::new(MyMode))` 与 `mover.set_active_mode(id)` 热注册和切换，无需修改 `engine-mover`。
- **擦壁/微穿透防穿隧与翻越撞墙取消**：在 3 次迭代胶囊扫掠中，当接触平行壁面或处于轻微穿透态（`inward >= -1e-6`）时，不再丢弃剩余位移或直接跳出，而是沿命中法线微推 `0.002 m`（零安全前移时）或 `0.001 m` 后继续扫掠剩余向量，确保沿墙滑行不会跳过前方的转角障碍；若处于翻越/攀上期间撞到陡立墙面（`hit.normal.y < 0.65`），立刻调用 `cancel_traversal()` 切回 `FALLING` 防止卡墙或穿模。
- **连续厚度覆盖与静止朝向探测**：
  - 显式按下 `vault_pressed` 而摇杆/方向键静止（`intent.length_squared() < 1e-4`）时，自动以当前角色朝向 `self.state.orientation * Vec3::Z` 作为探测方向。
  - 障碍厚度满足 `thickness >= 2r + 0.08` 时，通过 `land_depth = (2r + 0.08).min((thickness - r).max(r)).max(r)` 同时覆盖宽平台（`>= 3r + 0.08`）与中等厚度墙体（`2r + 0.08 .. 3r + 0.08`），彻底消除 Vault/Mantle 之间的厚度死区；若顶面不可站立或厚度更薄，统一回落至去重后的 `probe_vault_floor` 检查越障落点（高度 ≤ 1.25 m、落差 ≥ 0.20 m）。
- **帧率无关性与并行确定性**：`simulate` 仅对 `StepPlan` 中大于 `frame.last_step` 的新步号按严格 `FIXED_DT` 积分，零步短帧保留按键边沿与根位移请求；多线程并行驱动角色时所有任务共享不可变 `QueryView`，胶囊新位姿在批末由 `CharacterQueries` 统一发布。

### 固定步动作程序示例（`mover_actions` + `op: "mover"`）

在动画图中声明 `mover_actions` 后，Mover 会在每个 60 Hz 步内独立提取动作根位移并做碰撞扫掠，随后由 `op: "mover"` 按实际执行游标采样骨骼姿态：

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

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-physics](engine-physics.md) |
| 外部依赖 | `glam`、`serde` |
| 禁止依赖 | `engine-uaf`（通过 `engine-core::motion` 契约完全解耦） |
| 上层使用者 | [engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)（测试期亦被 `engine-uaf`、`citadel-studio` 使用） |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-mover
cargo test --locked -p engine-uaf --test traversal
```

覆盖行走/下落/冲刺/自定义模式注册、多帧率步数一致性与零步边沿锁存、防穿隧擦壁滑行、障碍连续厚度探测与翻越路径准入，以及固定步 `StepGraph` 检查点回放。
