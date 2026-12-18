# engine-mover · Mover 2.0 确定性 60 Hz 角色移动、翻越与轨迹预测

[模块索引](../modules.md) · [包清单](../../crates/engine-mover/Cargo.toml) · [角色移动专题](../mover.md) · [动画与物理同步](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-mover` 借鉴 Unreal Engine **Mover 2.0** 架构，实现纯数据状态与模式/分层解耦的确定性角色移动系统：
1. **状态可回滚与插值**：所有模拟状态集中在可序列化、可拷贝的 `MoverSyncState` 中，配合 `MoverCheckpoint` 支持精确步级回放与前后两步显示插值（`display_pose(alpha)`）。
2. **互斥移动模式 + 叠加分层移动**：通过 `MovementMode`（行走、下落、翻越/攀上、滑铲）与 `LayeredMove`（如冲刺 `DashMove`）分离基础移动规则与临时爆发位移。
3. **无耦合翻越与固定步动画桥接**：通过 `engine-core::motion` 的 `TraversalMotion` 与 `MotionProgram` 契约以及 `StepGraph` 回调，在不依赖 `engine-uaf` 的前提下完成障碍测量、选片路径碰撞预检、根运动混合与未来 0.2/0.4/0.6 s 轨迹预测。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [mover.rs](../../crates/engine-mover/src/mover.rs) | `MoverComponent`、`MoverSyncState`、`MoverInputCmd`、`ProposedMove`、`MovementEvents` | 角色移动主状态机：按键上升沿锁存、按 `StepPlan` 去重固定步推进（`simulate` / `integrate`）、3 次迭代胶囊扫掠滑行（Sweep & Slide）、贴地吸附与弹簧地面脉冲、转向平滑及 3 节点预测轨迹生成 |
| [modes.rs](../../crates/engine-mover/src/modes.rs) | `ModeId`、`MovementMode`、`WalkingMode`、`FallingMode`、`TraversalMode`、`SlidingMode` | 互斥运动模式接口与内置实现：根据输入意图、最大速度、加减速度、重力与支撑法线生成本步提议速度 |
| [layered.rs](../../crates/engine-mover/src/layered.rs) | `MixMode`、`SnapshotLayer`、`LayeredMove`、`DashMove` | 可克隆、有时间寿命的叠加位移层（支持 `Additive` 与 `Override` 混合，翻越期间自动暂停叠加） |
| [traversal.rs](../../crates/engine-mover/src/traversal.rs) | `probe_traversal`、`admissible`、`update_traversal`、`traversal_step` | 障碍正面/顶面/厚度二分探测与 4 肢体接触点计算（区分 `Vault` 翻越与 `Mantle` 攀上）、整条候选根轨迹的分段胶囊无碰撞准入验证、以及滑铲低姿胶囊高度与起身净空检查 |
| [mover/playback.rs](../../crates/engine-mover/src/mover/playback.rs) | `StepReport`、`MoverCheckpoint`、`Player` | 驱动 `MotionProgram` 的固定步动作游标与每步回执记录，提供检查点快照与恢复 |
| [mover/simulation.rs](../../crates/engine-mover/src/mover/simulation.rs) | `MotionSources`、`GraphStep`、`ResolvedStep`、`GraphMove`、`StepGraph` | 供固定步动画图（如 `engine-runtime` 中的 UAF 适配器）挂载的 `propose()`（碰撞前提交根位移）与 `resolve()`（碰撞后提交实际位移与事件）双向回调契约 |

---

## 3. 运行时执行流程（单步 60 Hz `integrate`）

```mermaid
flowchart TD
  IN["MoverInputCmd + StepPlan + QueryView"] --> LAT["锁存上升沿 (jump/vault/slide)<br/>合并零步帧遗留 warped_root_motion"]
  LAT --> LOOP["遍历 StepPlan 新增固定步 (FIXED_DT = 1/60s)<br/>取 query.at_substep(i)"]
  LOOP --> TRV["1. update_traversal<br/>校验当前翻越 / 滑铲起身净空 / probe_traversal + TraversalMotion 选片预检"]
  TRV --> JMP["2. 消费跳跃 (支持多段跳 max_jumps)"]
  JMP --> MODE["3. MovementMode::generate_move + LayeredMove 混合"]
  MODE --> ROOT["4. 叠加 warped_root_motion / MotionProgram / StepGraph::propose"]
  ROOT --> SWP["5. 3 次迭代胶囊 Sweep & Slide + 贴地吸附 + 弹簧地面冲量"]
  SWP --> RES["6. 更新朝向 / 计算实际接受 RootMotionDelta / 回调 StepGraph::resolve"]
  RES --> TRN["7. 评估模式切换 (Walking ↔ Falling ↔ Sliding ↔ Traversal)<br/>更新 0.2/0.4/0.6s TrajectoryPrediction"]
  TRN --> DSP["显示阶段: display_pose(alpha) / display_motion(alpha)"]
```

- **帧率无关性**：即使显示帧率在 30 / 60 / 120 FPS 间波动，`simulate` 始终仅对 `StepPlan` 新接纳的整数步号以严格 `FIXED_DT` 执行 `integrate`，并在零步帧保留按键上升沿脉冲与根运动增量，避免漏跳或步长漂移。
- **并行确定性**：`engine-runtime` 在 `NpcMover` 阶段并行驱动多个角色时，所有角色共享同一份不可变 `QueryView`，新胶囊位姿在整批结束后由 `CharacterQueries` 统一发布。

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
覆盖行走/下落/冲刺/轨迹预测、障碍探测与翻越路径准入、固定步检查点回放与多帧率一致性。
