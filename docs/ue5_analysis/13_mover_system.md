# 13. Unreal Engine 5.7+ Mover 2.0（含 ChaosMover）移动裁决、分层移动与回滚架构深度对比

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 设计目标与架构哲学：为什么 UE5 要用 Mover 2.0 取代 `UCharacterMovementComponent`？

传统 `UCharacterMovementComponent`（CMC）将输入读取、模式状态机、碰撞扫掠、网络预测与视觉平滑硬编码在单个 15,000+ 行的巨型类中，存在四大结构性瓶颈：
1. **不可组合**：冲刺、击退、攀爬、Root Motion 与常规行走混在同一个分支树中，任意叠加两种瞬时位移都需要修改核心模式代码；
2. **耦合游戏线程与不可变性缺失**：直接原地改写组件状态，难以与异步物理线程（Chaos PT）和网络回滚（Rollback / Resim）无缝协同；
3. **仅支持单一运动学胶囊体**：难以扩展为物理刚体耦合角色（踩箱子产生反作用力、动态载具平台角速度传递）；
4. **轨迹预测与动画系统割裂**：Motion Matching / UAF 需要的未来轨迹不得不写一套与真实移动逻辑脱节的近似公式。

**UE 5.7+ Mover 2.0**（位于 `Engine/Plugins/Experimental/Mover/` 与 `ChaosMover/`）用**纯函数式不可变状态流 + 子步时间退还 FSM + 优先级分层混合器 + 双后端（运动学网络预测 / Chaos 物理耦合）**彻底重构了角色移动系统。

```mermaid
flowchart TB
    subgraph Shell["一、组件外壳与线程边界 (UMoverComponent)"]
        GT["Game Thread 输入采集\nFCharacterDefaultInputs (1/100 量化)"] --> DB["FMoverDoubleBuffer<FMoverSyncState>\n+ 线程安全事件/指令队列"]
        DB --> Backend{"可插拔仿真后端"}
        Backend -->|"运动学"| NP["NetworkPrediction\n(UKinematicActorSimulation)"]
        Backend -->|"物理耦合"| CM["ChaosMover AsyncCallback\n(PT 并行 PhysicsParallelFor)"]
    end

    subgraph FSM["二、子步时间退还状态机 (UMovementModeStateMachine::OnSimulationTick)"]
        Drain["1. 排空队列: 标签取消 / LayeredMoves / Modifiers / InstantEffects"] --> Loop{"TotalUsedMs < StepMs ?"}
        Loop -->|"Yes (SubStepMs)"| MixL["2. 折叠全部 LayeredMoves + 提议型 Modifiers\nFMovementMixer (Priority -> 最早 StartTime)"]
        MixL --> Gen{"CombinedLayered == OverrideAll ?"}
        Gen -->|"No"| ModeGen["3. CurrentMode::GenerateMove (纯函数)\n斜坡投影 / TurningBoost / 阻力 / 重力"]
        Gen -->|"Yes (剪枝跳过)"| MixAll["4. MixProposedMoves + ResidualVelocity 钳制\n+ FinalizeMoveMix"]
        ModeGen --> MixAll
        MixAll --> Trans{"5. 前置评估 Transitions\n(Mode 自有 -> Global)"}
        Trans -->|"触发切换"| Refund["全额退还 SubStepMs\n切换模式并进入下一子步"]
        Trans -->|"保持模式"| Tick["6. CurrentMode::SimulationTick\n安全扫掠 / 爬坡 / 3 阶段 StepUp / 2 墙折缝滑行"]
        Tick --> CheckRem{"发生中途切态?\n(离地 / 着陆)"}
        CheckRem -->|"RemainingMs > 0"| Refund
        CheckRem -->|"耗尽时间步"| Done["产出 FMoverTickEndData\n(新 SyncState + FMovementRecord)"]
        Refund --> Loop
    end

    Backend --> Drain
    Done -->|"阴影槽预测"| Traj["GetPredictedTrajectory\n(复用真实 Mode::GenerateMove 馈给 UAF)"]
    Done -->|"双缓冲发布"| Vis["视觉平滑偏移插值 + 蒙太奇/UAF 同步"]
```

---

## 2. UE 5.7+ Mover 核心算法与状态机细节

### 2.1 不可变数据流与 `FMovementRecord` 速度保真机制

UE Mover 将单次仿真的全部状态拆分为三个明确边界的数据包：
- **输入包 `FMoverInputCmdContext`**：承载可扩展的 `FMoverDataCollection`（默认包含 `FCharacterDefaultInputs` 与 `FMoverAIInputs`）。输入在写入时即执行 **1/100 定点量化**（$\text{round}(100x)/100$），保证客户端预测与服务端权威使用比特完全一致的向量，杜绝浮点尾数漂移引发的误回滚。
- **同步状态 `FMoverSyncState`**：包含当前模式名、**内嵌的 `FLayeredMoveGroup` / `FLayeredMoveInstanceGroup`**、激活的 `FMovementModifierGroup`，以及 `FMoverDefaultSyncState`（世界位置、朝向、线速度、角速度、移动意图，以及**动态底座相对空间** `MovementBase + BoneName + BasePos + BaseQuat`，使角色站在旋转电梯或行驶船只上时可精确继承底座位移与偏航旋转）。
- **辅助状态 `FMoverAuxStateContext`**：低频变化参数（如最大移速倍率、重力缩放）。

**关键细节——`FMovementRecord` 相关性标记**：
传统角色移动如果直接用 $\Delta p / \Delta t$ 反推速度，会把“地面贴合微调（Floor Snap）”“初始穿透推出（MTD Depenetration）”“上台阶的纯竖直抬升段”错误算入角色物理速度，导致角色下台阶或脱困时突然向上飞起。UE Mover 的每一步子位移 `FMovementSubstep` 都携带布尔值 `bIsRelevant`（可通过 `LockRelevancy(false)` 作用域关闭），最终仅由相关子位移计算有效速度：
$$
v_{\text{relevant}} = \frac{\sum_{k:\ \text{relevant}(k)} \Delta p_k}{\Delta t_{\text{total}}}
$$

### 2.2 子步时间退还循环（Substep Time-Refund FSM）

在单帧固定步长 `StepMs`（如 `16.67 ms`）内，角色可能在 `6 ms` 时走下悬崖，剩余 `10.67 ms` 应当立即按重力下落，而不是等到下一帧才开始受重力影响：
1. **循环守卫**：维护 `TotalUsedMs < StepMs` 循环，并设立 `MaxConsecutiveFullRefundedSubsteps` 计数器防止两个模式在同一毫秒内互切导致死循环。
2. **前置转换评估**：`UBaseMovementModeTransition`（先查当前模式私有转换，再查全局转换）在 `SimulationTick` **之前**评估。若触发（如按下跳跃键），直接全额退还当前 `SubStepMs` 并切换至 `FallingMode`，让下落与起跳在**同一帧内**完成积分。
3. **中途部分退还**：在 `UWalkingMode::SimulationTick` 中，若前进 40% 距离后 `FindFloor` 判定失去可行走地面，立即设置 `NextModeName = Falling` 并退还 `RemainingMs = StepMs * (1 - PercentTimeAppliedSoFar)`；在 `UFallingMode::SimulationTick` 中，若下落 60% 时间后 `IsValidLandingSpot` 命中可行走地面，立即调用 `ProcessLanded` 切回 `Walking` 并退还剩余 40% 时间继续地面滑行。
4. **单帧分层移动保护**：如果当前子步发生了全额退还（`SubstepUsedMs == 0`），推迟清理 `DurationMs == 0` 的单帧分层移动（如跳跃冲量），确保新切换的模式能完整消费它。

### 2.3 核心移动模式动力学算法

| 模式 | 核心动力学与边界处理算法 |
| :--- | :--- |
| **`UWalkingMode`** | ① **斜坡切面投影**：将上一帧速度投影到缓存的 `LastFloorResult.ImpactNormal` 平面上保持恒定沿坡速率；<br>② **TurningBoost 横向转向加速**：`ComputeVelocity` 在有输入且急转弯时，将当前速度按转向系数 `TurningBoost` 无能量增益地旋转对齐到新意图方向，避免“冰面漂移”手感；<br>③ **分离刹车阻力**：无输入时启用独立的 `BrakingFriction * BrakingFrictionFactor + Deceleration` 二次阻尼急停；<br>④ **动态底座携带**：先应用 `ApplyMovementBaseChange`，离地时将底座瞬时速度并入角色速度；静止时按 `EStaticFloorCheckPolicy` 决定仅在动态底座上重测地面以省开销。 |
| **`UFallingMode`** | ① **空中水平限速与双段阻力**：平面速度低于 `TerminalMovementPlaneSpeed` 时用 `FallingDeceleration`，超速时切入更强的 `OverTerminalSpeedFallingDeceleration`；<br>② **不可行走陡墙输入截断**：若紧贴陡墙且输入指向墙内，提前投影削去穿墙分量防止贴墙减速异常；<br>③ **重力终端速度**：沿重力方向积分并钳制至 `TerminalVerticalSpeed`；<br>④ **着陆处理**：若 `bCancelVerticalSpeedOnLanding` 为真则清零竖直速度，否则将落地速度投影到地面法线平面并触发 `FLandedEventData`。 |
| **`UFlyingMode`** | 全三维自由加速度与三维阻尼（`ComputeControlledFreeMove`），支持可选 `bRespectDistanceOverWalkableSurfaces` 贴地悬停高度约束与 2-Wall 三维滑行。 |

### 2.4 分层移动（Layered Moves）与 `FMovementMixer` 仲裁逻辑

UE 5.7+ 引入了**逻辑/数据分离**的新版分层移动（无状态 `ULayeredMoveLogic` 注册在 Simulation 中，轻量化可序列化 `FLayeredMoveInstancedData` 随 `FMoverSyncState` 同步与回滚），同时保留多态 `FLayeredMoveBase` 兼容层。

**四态混合模式（`EMoveMixMode`）与确定性冲突裁决**：
1. `AdditiveVelocity`：仅在当前累计叠层**不是** `OverrideVelocity` 或 `OverrideAll` 时叠加线速度与角速度；
2. `OverrideVelocity`：覆盖线速度与角速度，保留底层模式的 `DirectionIntent` 等元信息；
3. `OverrideAll`：完全接管 `ProposedMove`（且若启用性能开关，可直接跳过底层模式的 `GenerateMove` 调用）；
4. `OverrideAllExceptVerticalVelocity`：覆盖水平位移与朝向，**保留沿 `UpDirection` 投影的竖直速度**（核心用途：当空中播放带 Root Motion 的翻越/攻击蒙太奇时，如果当前模式带有 `Mover_SkipVerticalAnimRootMotion` 标签如 `UFallingMode`，状态机会自动把 `OverrideAll` 降级为该模式，防止角色滞空不落！）。

**确定性仲裁规则（`FMovementMixer::CheckPriority`）**：
- 当多个 `Override` 类分层移动同时激活时，严格按 **(1) 更高 `Priority`（`uint8`）胜出 → (2) 同优先级下更早 `StartSimTimeMs` 胜出** 裁决，与数组存储顺序完全无关；
- 分层移动的 `PreferredMode` 仅在其激活首帧（`StartSimTimeMs == BaseSimTimeMs`）生效，且优先级低于 `FInstantMovementEffect`；
- 结束速度策略 `FLayeredMoveFinishVelocitySettings`：分层移动结束时可配置 `MaintainLastRootMotionVelocity`、`SetVelocity`（指定残余速度）或 `ClampVelocity`（防止冲刺结束瞬间继承过高惯性飞出地图）。

### 2.5 碰撞扫掠、2 墙折缝滑行、事务性 3 阶段 Step-Up 与平底地面查询

这是 Mover 2.0 手感最核心的几何鲁棒性层：

1. **初始穿透推出（MTD Depenetration，`TrySafeMoveUpdatedComponent`）**：
   - 若扫掠报告 `bStartPenetrating`，沿法线回退 $\text{MTD}_1 = n_1 (\text{depth} + 0.125\text{ cm})$ 并做 `0.1 cm` 膨胀重叠检测；
   - 若仍被卡住（双墙夹角），再求第二次穿透推出并执行**双 MTD 矢量合成** $\text{MTD}_1 + \text{MTD}_2$；脱困位移标记为 `bIsRelevant = false`，随后重跑原始扫掠。
2. **2 墙折缝滑行（`ComputeTwoWallAdjustedDelta`）**：
   - **不可行走陡墙水平钳制**：在地面滑行中，若撞击面不满足可行走坡度（$n \cdot \hat{u} < \cos\theta_{\max}$）且略微倾斜，强制将碰撞法线投影到水平面，杜绝角色“沿 70° 斜墙滑上去”；
   - 第一次滑行再遇第二面墙（法线 $n_2$）时：
     - **锐角/直角内折缝**（$n_1 \cdot n_2 \le 0$）：求两墙交线方向 $\hat{c} = \text{normalize}(n_2 \times n_1)$，沿交线投影剩余位移 $(1 - t_1)(\Delta \cdot \hat{c})\hat{c}$ 滑出墙角，彻底消除卡角抖动；
     - **钝角外转角**（$n_1 \cdot n_2 > 0$）：投影到第二面墙；若两法线几乎重合（$|n_1 \cdot n_2 - 1| < \varepsilon$），额外沿 $n_2$ 施加 `0.01 cm` 数值微推防止死循环。
3. **事务性 3 阶段上台阶（`TryMoveToStepUp` + `FScopedMovementUpdate`）**：
   - 仅当撞击点位于胶囊体下半球至 `MaxStepHeight` 区间内触发，并开启可回滚事务：
     1. **Step Up**：垂直上扫 `MaxStepHeight - FloorDist`（记为非相关位移）；
     2. **Step Forward**：向前扫掠剩余水平位移（受阻则尝试地面滑行，无进展即整事务回滚）；
     3. **Step Down**：向下扫掠 `MaxStepHeight + 2 * MAX_FLOOR_DIST`，严格校验总抬升高度 $\le \text{MaxStepHeight}$、落点法线可行走、边缘容差（`MAX_STEP_SIDE_DOT = 0.08`）与 `Perch` 支撑半径。任一校验失败则原子 `RevertMove()` 回退，由 `UWalkingMode` 无缝转入普通墙面滑行。
4. **平底双盒地面探测与悬浮带（`UFloorQueryUtils::FindFloor`）**：
   - 胶囊体底部维持 `[1.9 cm, 2.4 cm]` 悬浮带（微调至中点 `2.15 cm` 且不计入速度），避免底面擦地触发误碰撞；
   - `bUseFlatBaseForFloorChecks` 用**旋转 45° 与 0° 的双内接正方盒（半径 $0.707 R$）**近似八边形平底扫掠，防止圆底胶囊在台阶边缘打滑；
   - 配合收缩胶囊（`0.9×` → 穿透重试 `0.1×`）+ 边缘剔除（`R - 0.15 cm`）+ 中心射线回退 + `PerchRadius` 防悬空站立检查。

### 2.6 ChaosMover 物理耦合角色地面约束（`FCharacterGroundConstraint`）

在 `ChaosMover` 后端中，角色不再是运动学瞬移体，而是真正的 Chaos 刚体粒子（`FPBDRigidParticleHandle`）：
- **接触修改（`ModifyContacts`）**：在 Chaos 求解前屏蔽胶囊底部半球与低于 `MaxStepHeight` 的刚性接触点，防止底面摩擦卡死和上台阶受阻；
- **双体 PBD/XPBD 地面约束求解（`FCharacterGroundConstraintSolver`）**：
  - **质量比调理**：通过 `MaxCharacterGroundMassRatio` 限制角色与轻质物理箱子的有效质量比，避免踩小木箱数值爆炸；
  - **双体耦合反作用力**：同时计入角色和踩踏刚体的线惯性与角惯性（$(r \times n)^T I_g^{-1} (r \times n)$），通过 `MotionTargetMassBias` 将蹬地切向力按比例反施到动态平台/木箱上，同时自然继承平台的线位移与角旋转；
  - **竖直弹簧阻尼与坡度力限**：竖直方向以 `DampingFactor` 柔性维持 `TargetHeight`（天然实现柔和着陆与平滑上坡）；当坡度超过 `CosMaxWalkableSlopeAngle` 时，剥离上坡目标分量并将水平推力上限从 `RadialForceLimit` 降至 `FrictionForceLimit`；角向施加 `TwistTorqueLimit`（偏航转向）与 `SwingTorqueLimit`（自稳直立）。

### 2.7 模式驱动的轨迹预测与双后端确定性回滚

- **零污染阴影槽预测（`GetPredictedTrajectory`）**：在 `URollbackBlackboard` 的 `TRollbackCircularBuffer` 尾部预留 `+1` 个**阴影预测槽位**，预测时按 60 Hz 反复调用当前真实模式的 `GenerateMove` 积分未来位置、速度、加速度与角速度，再通过 `UMoverTrajectoryPredictor` 重采样为 UAF Pose Search 所需的 `FTransformTrajectory`——保证动画预测与实际角色动力学 100% 一致。
- **双后端回滚**：
  - 运动学 `NetworkPrediction`：基于 `ShouldReconcile`（底座 + 5 cm 误差阈值）触发 `RollbackToPriorState` 重放输入；
  - 物理 `ChaosMover`：挂接 Chaos `TSimCallbackObject`（支持 `PhysicsParallelFor` 多角色并行与 **Bubble Resim** 局部气泡重算），通过 `FMoverDataCollectionHistory` 与 `ProcessedEvents` 防止回滚重放时重复触发脚步声/着陆特效。

---

## 3. `new_rust_engine` Mover 现状与逐维度细节对比

`new_rust_engine` 的移动模块位于 [engine-mover](../../crates/engine-mover/src/lib.rs)（`mover.rs` / `modes.rs` / `layered.rs`），并与 [runtime.rs](../../crates/engine-runtime/src/runtime.rs)、[rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) 及 [engine-uaf](../../crates/engine-uaf/src/traits.rs) 联动。

| 对比维度 | UE 5.7+ Mover 2.0（+ ChaosMover） | `new_rust_engine` 当前实现 | 关键差距分析 |
| :--- | :--- | :--- | :--- |
| **状态流与不变性** | 纯函数 `TickStartData -> TickEndData`；`FMoverSyncState` 内嵌分层移动与底座相对空间；`FMovementRecord` 过滤非相关微调 | `MoverComponent::simulate_step(&mut self)` 原地可变更新；`MoverSyncState` 含 LWC `DVec3`，但 `layered_moves` 存在组件 `Vec<Box<dyn LayeredMove>>` 中 | 缺乏快照不可变性与 `FMovementRecord`，回滚无法序列化 `Box<dyn>` 分层移动 |
| **时间步与子步 FSM** | 固定步长 + `while (UsedMs < StepMs)` 子步时间退还；`Transitions` 在运动**之前**评估，同帧即时切态积分 | 游戏线程可变 `dt`（钳制 `[1e-4, 0.05]`）；无子步循环；模式切换在移动**之后**评估且零时间退还；起跳冲量硬编码在切态分支 | 离地/起跳滞后 1 帧；可变步长无法保证确定性回放 |
| **移动模式与动力学** | 可扩展模式注册 + `SharedSettings`；含斜坡切面投影、`TurningBoost`、分离刹车阻尼、空中双段阻力/终端速度、动态底座继承 | 固定枚举 `Walking / Falling / Vaulting`；平面 XZ 线性 `lerp` 加速、简单欧拉重力、无斜坡投影与终端速度、`Vaulting` 硬编码无碰撞抛物线 | 缺少 `Flying` / 通用参数配置 / 急转弯 `TurningBoost` / 坡度切面动力学 |
| **分层移动与混合仲裁** | 逻辑/数据分离；4 态 `EMoveMixMode`（含 `OverrideAllExceptVerticalVelocity`）；`Priority` → 最早 `StartSimTimeMs` 确定性仲裁；`FinishVelocitySettings` | 3 态 `MixMode::{Additive, Override, Blend(w)}`；提供 `Dash / Knockback / RootMotionWarp`；无优先级，到期 `swap_remove` 打乱顺序；忽略 `preferred_mode` | 多分层移动同时存在时混合顺序不稳定；空中 Root Motion 无法自动保留重力；无结束残余速度控制 |
| **碰撞扫掠与墙角滑行** | `TrySafeMoveUpdatedComponent` 双 MTD 穿透推出；2 墙 `ComputeTwoWallAdjustedDelta` 折缝交线滑行；陡墙法线水平投影防爬墙 | 基于无锁双缓冲 `Arc<RapierQuerySnapshot>` 执行单次 `cast_shape` 胶囊扫掠，算得 `safe + slide` 后**不再对 `slide` 做二次扫掠**；无 MTD 脱困 | 内凹墙角 `safe + slide` 会直接穿入第二面墙；无穿透脱困；贴 60° 斜墙可能微微爬升 |
| **上台阶与地面探测** | 事务性 3 阶段 `TryMoveToStepUp`（失败原子回退）；双 45°/0° 平底盒 + 收缩胶囊 + 中心射线 + `Perch` 支撑 + 悬浮带 + 坡度校验 | 单根中心 `raycast_down`（长 `0.65m`）无坡度限制；仅在 `sweep_capsule` 硬编码 `normal.y > 0.6`；无任何 Step-Up；硬编码 `pos.y > 0.08` 离地兜底 | 细射线易掉缝且崖边突跳；任意 5cm 台阶即卡死；负海拔区域 `y > 0.08` 兜底失效 |
| **物理刚体角色耦合** | `ChaosMover` 通过 `ModifyContacts` + 双体 PBD `FCharacterGroundConstraint` 耦合刚体平台与反作用力 | `BodyKind::DynamicCharacter` 完全绕过 `MoverComponent`，仅用简单速度比例混合 + `lane_origin.y` 高度判接地 | 物理驱动 NPC 与 Mover 系统割裂，无法踩动态物体传递反作用力或平滑上坡 |
| **轨迹预测与 UAF 联动** | 复用真实 `CurrentMode::GenerateMove` + 阴影黑板槽 60 Hz 积分并重采样给 UAF；`SimDriven` 蒙太奇在仿真线程权威驱动 | 线性 `lerp` 合成 `+0.2/+0.4/+0.6s` 三点（忽略模式/重力/分层移动）；GT 先跑 Mover 后跑 UAF，导致 Root Motion 经 `MoverInputCmd` 延迟 1 帧 | 跳跃/冲刺/翻越期间预测轨迹失真，削弱 UAF Motion Matching 动作匹配精度 |

---

## 4. `new_rust_engine` Mover 高 ROI 演进路线（P2）

1. **P2.1 — 多击 2 墙折缝滑行、MTD 脱困、平底地面扫掠与事务性 3 阶段 Step-Up（最优先）**
   - 扩展 `PhysicsSceneQuery` 支持胶囊重叠穿透查询（Parry Contact Query MTD）；
   - 将 `mover.rs` 单次 `safe + slide` 升级为 `MTD 脱困 → 首击扫掠 → 陡墙法线水平投影 → 二次扫掠 + ComputeTwoWallAdjustedDelta 折缝投影`；
   - 补齐 `try_move_to_step_up`（`MaxStepHeight` 校验 + 失败回滚）并将中心射线替换为平底胶囊/双盒扫掠 + `max_walk_slope_cos` 严格判定，移除 `y > 0.08` 零海拔假设。
2. **P2.2 — 纯函数式不可变子步时间退还 FSM 与 `InstantMovementEffect`**
   - 重构 `simulate_step(start, dt_ms, query) -> MoverTickEndData`，引入 `MovementRecord` 剥离地面微调与脱困位移对速度的污染；
   - 落地 `while used_ms < step_ms` 时间退还循环与前置 `ModeTransition` 评估，将起跳冲量/瞬移抽离为 `InstantMovementEffect`。
3. **P2.3 — 可序列化数据驱动分层移动与优先级混合器**
   - 用可 `Clone + Serialize` 的 `LayeredMoveInstance` + 无状态逻辑注册表替换 `Vec<Box<dyn LayeredMove>>` 并迁入 `MoverSyncState`；
   - 引入 `OverrideAllExceptVerticalVelocity`、`Priority + StartSimTimeMs` 确定性仲裁与 `FinishVelocitySettings`。
4. **P2.4 — 固定步长状态环形缓冲回滚与真实模式驱动轨迹预测**
   - 将 Mover 纳入固定 `1/60s` 步长并配备 `RollbackRingBuffer<T>`（2 次幂掩码 + 尾部阴影预测槽），`predict_trajectory` 直接驱动当前模式 `generate_move` 输出 60 Hz 轨迹馈给 UAF Pose Search。
5. **P2.5 — Rapier3D `PhysicsHooks` 物理耦合地面约束**
   - 在 `RapierBackend` 中通过 `PhysicsHooks::modify_solver_contacts` 屏蔽底半球接触并求解类 `FCharacterGroundConstraint` 双体弹簧阻尼与坡度力限约束，统一运动学与物理刚体角色管线。
