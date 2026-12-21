# `Mover 2.0`, `ChaosMover` & `MoverAnimNext` — 确定性状态机移动、异步物理耦合与 PT 内联 UAF 闭环

[审计总览](../README.md) · [UE6 全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 Crate 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相邻：`Chaos` 刚体物理](./chaos-physics.md) · [相邻：`UAF` 动画运行时](./uaf-runtime.md) · [相邻：`PoseSearch` 动作匹配](./pose-search.md) · [对标 NRE：`engine-mover`](../../modules/engine-mover.md)

> **源码基线**：本文所有类/结构体名、混合优先级规则、扫掠常量、CVar 默认值与跨线程同步边界均核实自本地只读源码树 `` `[UE5.10] Engine/Plugins/Experimental/Mover/` ``、`ChaosMover/`、`MoverAnimNext/` 及 `Engine/Public/Physics/NetworkPhysicsComponent.h`（提交 `e9e1a53c0`）。注：本地 UE 6.0 专精渲染分支不含 Mover 插件，UE 5.10 即最新移动框架主线。

---

## 1. 模块定位与核心职责

`Mover 2.0`、`ChaosMover` 与 `MoverAnimNext` 共同构成 UE 5.10/6.0 **Layer 2A 的下一代多人确定性角色移动体系**，彻底替代传统的单体紧耦合 `UCharacterMovementComponent`（CMC）。其核心工程设计围绕三大解耦展开：

1. **`Mover 2.0`（数据与逻辑解耦的通用移动内核）**：将帧输入（`FMoverInputCmdContext`）、高频演化同步态（`FMoverSyncState`）与低频配置辅助态（`FMoverAuxStateContext`）抽象为可流式网络序列化、可精确比对回滚（`ShouldReconcile`）且可平滑插值（`Interpolate`）的纯结构体集合；通过可组合的移动模式（`UBaseMovementMode`）、分层动作（`FLayeredMoveBase` / `FLayeredMoveInstance` + `ULayeredMoveLogic`）、修改器（`FMovementModifierBase`）与残余时间子步状态机（`UMovementModeStateMachine`）实现高度模块化移动逻辑。
2. **`ChaosMover`（异步物理线程刚体驱动后端）**：突破传统运动学胶囊扫掠“无法与动态刚体双向真实受力”的局限，将整个 `UChaosMoverSimulation` 下沉至 **Chaos 异步物理线程（PT）**，结合 `UNetworkPhysicsSystem` / `UNetworkPhysicsComponent` 的固定步长环形历史缓冲与 `Chaos::FCharacterGroundConstraint` / 驱动关节约束，使角色推箱、踏上动态载具/浮桥与多人预测回滚在同一物理步内闭环。
3. **`MoverAnimNext`（物理线程内联 UAF 确定性闭环）**：打破传统游戏“动画滞后物理一帧、根运动无法参与确定性网络回滚”的架构枷锁，通过 `IUAFMoverSimulationHost`（`FUAFMoverChaosHost` / `FUAFMoverKinematicHost`）在每个固定模拟步内联运行 UAF 步进图（`RunGraphStepOnce`），将动画根运动即时回馈给 `FUAFMoverMixer`，并支持把确定性 UAF 快照直接内嵌进 `FMoverSyncState` 随网络帧复制与零漂移重演。

---

## 2. 代码架构与真实文件布局

### 2.1 目录树（`[UE5.10]`）

```text
Engine/Plugins/Experimental/Mover/Source/Mover/
├── Mover.Build.cs
├── Public/
│   ├── MoverComponent.h                    # UMoverComponent: 移动组件主入口与外部 API
│   ├── MoverSimulation.h / MoverSimulationTypes.h / MoverTypes.h
│   ├── MoverSyncState.h / MoverInputCmdContext.h / MoverDataCollection.h
│   ├── MovementMode.h / MovementModeTransition.h / MovementModeStateMachine.h
│   ├── LayeredMove.h / LayeredMoveBase.h / LayeredMoveGroup.h
│   ├── MovementModifier.h / MovementModifierLogic.h / InstantMovementEffect.h
│   ├── MoverDeveloperSettings.h            # UMoverDeveloperSettings (MaxTimesToRefundSubstep=10)
│   ├── Backends/
│   │   ├── MoverBackendLiaison.h           # IMoverBackendLiaisonInterface 后端抽象契约
│   │   ├── MoverNetworkPredictionLiaison.h # 运动学 NetworkPrediction 后端
│   │   └── MoverStandaloneLiaison.h        # 单机轻量后端
│   ├── DefaultMovementSet/Modes/
│   │   ├── WalkingMode.h / FallingMode.h / FlyingMode.h / SwimmingMode.h / NavWalkingMode.h
│   │   └── AsyncWalkingMode.h / AsyncFallingMode.h / AsyncFlyingMode.h / AsyncNavWalkingMode.h
│   └── MoveLibrary/
│       ├── MovementMixer.h / MovementUtils.h / MovementUtilsTypes.h
│       ├── FloorQueryUtils.h / GroundMovementUtils.h / AirMovementUtils.h
│       └── MoverBlackboard.h / RollbackBlackboard.h / RollbackCircularBuffer.h
└── Private/
    ├── MovementModeStateMachine.cpp / MoverComponent.cpp / MoverDeveloperSettings.cpp
    └── MoveLibrary/{MovementMixer.cpp, FloorQueryUtils.cpp, GroundMovementUtils.cpp, MovementUtils.cpp}

Engine/Plugins/Experimental/ChaosMover/Source/ChaosMover/
├── ChaosMover.Build.cs
├── Public/ChaosMover/
│   ├── ChaosMoverSimulation.h              # UChaosMoverSimulation (PT 模拟体 + ActionHandler)
│   ├── ChaosMoverStateMachine.h / ChaosMoverActionTypes.h / ChaosMoverConsoleVariables.h
│   ├── Backends/{ChaosMoverBackend.h, ChaosMoverBackendComponent.h}
│   ├── Character/{ChaosCharacterMoverComponent.h, Modes/, Transitions/, Modifiers/, Executors/}
│   └── Utilities/{ChaosGroundMovementUtils.h, ChaosMoverQueryUtils.h}
└── Private/{ChaosMoverSimulation.cpp, ChaosMoverConsoleVariables.cpp, Backends/ChaosMoverBackend.cpp}

Engine/Plugins/Experimental/MoverAnimNext/Source/MoverAnimNext/
├── MoverAnimNext.Build.cs
├── Public/
│   ├── UAFMoverSimulationHost.h            # IUAFMoverSimulationHost 宿主注册与抽象
│   ├── UAFMoverGraphStep.h                 # RunGraphStepOnce 步内确定性求值入口
│   ├── UAFMoverTypes.h                     # FUAFMoverGraphSnapshot / TrajectoryHistory / Results
│   ├── UAFMoverSnapshotSyncExtension.h / UAFMoverSyncStateSyncExtension.h
│   ├── UAFMoverMixer.h / UAFMoverMixerProvider.h
│   ├── UAFMoverOutputCache.h / UAFMoverInterpolatedPoseNode.h
│   └── RigUnit_UAFMoverStep.h / RigUnit_UAFMoverRunAnimNode.h
└── Private/
    ├── UAFMoverChaosHost.{h,cpp}           # FUAFMoverChaosHost (挂载至 UChaosMoverSimulation)
    ├── UAFMoverKinematicHost.{h,cpp}       # FUAFMoverKinematicHost (挂载至运动学 Mover)
    ├── UAFMoverGraphStep.cpp / UAFMoverTypes.cpp / UAFMoverOutputCache.cpp
    └── Module/RigVMTrait_ModuleEventDependency_MoverComponentTickFunctions.{h,cpp}
```

### 2.2 核心源文件职责矩阵

| 模块 / 源文件（`[UE5.10]`） | 核心类 / 函数 | 工程职责 |
| :--- | :--- | :--- |
| `Mover/Public/MoverSyncState.h` & `MoverSimulationTypes.h` | `FMoverTickStartData`, `FMoverSyncState`, `FMoverDefaultSyncState`, `FMoverAuxStateContext`, `FMoverTimeStep` | 完整帧输入/同步态/辅助态容器，绕过 UPROPERTY 反射的定制 `NetSerialize`、一致性比对与插值 |
| `Mover/Public/MovementMode.h` & `DefaultMovementSet/Modes/*.h` | `UBaseMovementMode`, `UWalkingMode`, `UFallingMode`, `UFlyingMode`, `UAsync*Mode` | 提供 `GenerateMove`（意图转提议运动）与 `SimulationTick`（执行扫掠/物理推进与剩余时间结算）接口 |
| `Mover/Private/MovementModeStateMachine.cpp` | `UMovementModeStateMachine::OnSimulationTick`, `ExcludeVerticalFromAnimRootMotionOverride` | 残余时间驱动的子步状态机、Transition 全额退还与防死循环护栏、权威回滚恢复 |
| `Mover/Private/MoveLibrary/MovementMixer.cpp` | `FMovementMixer::CheckPriority`, `MixLayeredMove`, `MixProposedMoves` | 按 `Priority` 与 `StartSimTimeMs` 仲裁多层动作，并执行 4 种 `EMoveMixMode` 速度混合 |
| `Mover/Private/MoveLibrary/{FloorQueryUtils,GroundMovementUtils,MovementUtils}.cpp` | `ComputeFloorDist`, `TryMoveToStepUp`, `ComputeSlideDelta`, `ComputeTwoWallAdjustedDelta`, `ComputeVelocity` | 收缩胶囊/平底盒/栖息半径地板检测、三段可逆台阶攀爬、双墙折缝滑动与 TurningBoost 转向刹车 |
| `ChaosMover/Public/ChaosMover/Backends/ChaosMoverBackend.h` | `UChaosMoverBackend`, `WireNetworkPhysicsComponent` | 桥接 `UMoverComponent`、`UChaosMoverSubsystem` 与 `UNetworkPhysicsComponent`（环形历史缓冲与 SimActions） |
| `ChaosMover/Public/ChaosMover/ChaosMoverSimulation.h` | `UChaosMoverSimulation`, `FChaosMoverPredictionStateBackup` | 在 Chaos PT 中驱动状态机、将目标写入 `FCharacterGroundConstraintHandle` / `FPBDJointConstraintHandle` 与修改碰撞接触 |
| `MoverAnimNext/Private/UAFMoverChaosHost.cpp` & `UAFMoverGraphStep.cpp` | `FUAFMoverChaosHost`, `UE::UAF::Mover::RunGraphStepOnce` | 在 PT 模拟步内恢复确定性快照、执行 UAF 步进图、采集轨迹历史与回馈步内根运动 |
| `MoverAnimNext/Public/{UAFMoverOutputCache.h, UAFMoverInterpolatedPoseNode.h}` | `FUAFMoverOutputCacheComponent`, `UAFMoverInterpolatedPoseNode` | 缓存 PT 固定步长产出的骨骼姿态并在下游 WT 渲染帧率时间戳间执行平滑插值 |

### 2.3 关键数据结构与状态契约布局

| 结构体与源码锚点 | 关键成员与精确布局 | 序列化 / 并发 / 回滚特性 | 设计意图 |
| :--- | :--- | :--- | :--- |
| **`FMoverTickStartData`** (`MoverSimulationTypes.h`) | `{ FMoverInputCmdContext InputCmd; FMoverSyncState SyncState; FMoverAuxStateContext AuxState; }` | 只读值快照 | 保证 `GenerateMove` / `SimulationTick` 为纯确定性函数，相同初态+输入必产相同终态 |
| **`FMoverSyncState`** (`MoverSyncState.h:40-125`) | `FName MovementMode`, `FLayeredMoveGroup LayeredMoves`, `FLayeredMoveInstanceGroup LayeredMoveInstances`, `FMovementModifierGroup MovementModifiers`, `FMovementModifierInstanceGroup InstancedMovementModifiers`, `FMoverDataCollection SyncStateCollection`（必含 `FMoverDefaultSyncState`: `Location, Orientation, Velocity, MoveDirectionIntent, MovementBase`） | `TStructOpsTypeTraits::WithNetSerializer = true`（跳过 UPROPERTY 反射流式编码）；支持 `ShouldReconcile` 与 `Interpolate` | 作为网络权威同步与客户端预测回滚的唯一状态载体；可承载扩展数据（如 `FUAFMoverGraphSnapshot`） |
| **`FProposedMove`** (`MovementUtilsTypes.h:35-69`) | `FName PreferredMode`, `FVector DirectionIntent`, `FVector LinearVelocity`, `FVector AngularVelocityDegrees`, `uint8 bHasDirIntent : 1`, `EMoveMixMode MixMode`（`uint8` 枚举 0..3） | 栈上临时提议结构 | 解耦“意图/速度提议”与“实际物理/扫掠执行”，供模式与分层动作统一混合 |
| **`FLayeredMoveInstancedData`** (`LayeredMoveBase.h:49-111`) | `double DurationMs = -1.0`（`>0` 定时、`0` 单帧、`<0` 手动结束）、`double StartSimTimeMs = -UE_BIG_NUMBER`；虚接口 `Clone`, `Equals`, `IsNearlyEqualTo`, `NetSerialize` | 与无状态 `ULayeredMoveLogic` 分离；支持 ChaosMover Proposed 容差比对 | 解决旧 `FLayeredMoveBase` 蓝图扩展困难，将极轻数据放进 `FMoverSyncState` 复制 |
| **`FMoverTimeStep`** (`MoverTypes.h`) | `{ int32 ServerFrame; double BaseSimTimeMs; float StepMs; bool bIsResimulating; bool bIsFirstResimFrame; }` | 跨线程按值传递 | 驱动确定性时间轴与区分首帧推进 vs 回滚重演 |
| **`FChaosMoverPredictionStateBackup`** (`ChaosMoverSimulation.h:31-36`) | `TOptional<FFloorCheckResult>`, `TOptional<FWaterCheckResult>`, `TOptional<FGroundDynamicsInfo>` | 按帧存入 Blackboard 环形缓冲 | 网络回滚时恢复不进网络复制的非同步黑板缓存，防止重演产生隐性分歧 |
| **`FUAFMoverGraphSnapshot`** (`UAFMoverTypes.h`) | `TArray<FUAFMoverGraphSnapshotEntry> Entries`（每项含 `GraphId`, `Snapshot` 字节块, `CapturedFrame`） | 可嵌入 `FMoverSyncState::SyncStateCollection`（受 `UAFMover.SnapshotInSyncState` 控制） | 逐字节比对客户端与服务端动画状态快照，支持 `UAFMover.ReconcileOnSnapshotDivergence` 触发精确回滚 |

---

## 3. 核心算法原理与数学公式

### 3.1 `FLayeredMove` 优先级仲裁与 4 种 `EMoveMixMode` 混合数学

源码：`LayeredMoveBase.h`、`MovementUtilsTypes.h:18-30`、`Private/MoveLibrary/MovementMixer.cpp`、`Private/MovementModeStateMachine.cpp:38-47`。

1. **优先级仲裁（`FMovementMixer::CheckPriority`）**：当多个活动分层动作同时存在非叠加模式时，按字典序判定胜出者——`Priority`（`uint8`）数值越大越优先；若 `Priority` 相同，则**更早启动者**胜出：

$$\text{Wins}(A, B) \iff (P_A > P_B) \;\lor\; \left(P_A = P_B \;\land\; t_{\text{start},A} < t_{\text{start},B}\right)$$

2. **四种 `EMoveMixMode` 语义与正交竖直分解**：
   - **`AdditiveVelocity`（0）**：累加线速度与角速度至分层输出；但若本步已有高优先级 `OverrideVelocity` 或 `OverrideAll` 赢得仲裁，则分层内的叠加项被抑制，而仅在 `MixProposedMoves` 中叠加到基础移动模式的 `FProposedMove` 上。
   - **`OverrideVelocity`（1）**：覆写线速度与角速度，保留基础模式的 `PreferredMode` 与 `DirectionIntent`。
   - **`OverrideAll`（2）**：完全替换整个 `FProposedMove`（启用 `mover.perf.SkipGenerateMoveIfOverridden = 1` 或 `ChaosMover.Perf.SkipGenerateMoveIfOverridden = 1` 时可直接跳过基础模式的 `GenerateMove` 调用以节省 CPU）。
   - **`OverrideAllExceptVerticalVelocity`（3）**：覆写模式、意图与水平速度，但保留沿世界向上单位轴 $\hat{\mathbf{u}}$ 的既有竖直速度分量：

$$\mathbf{v}_{\text{out}} = \left(\mathbf{v}_{\text{in}} - (\mathbf{v}_{\text{in}}\cdot\hat{\mathbf{u}})\hat{\mathbf{u}}\right) + (\mathbf{v}_{\text{existing}}\cdot\hat{\mathbf{u}})\hat{\mathbf{u}}$$

   - **动画根运动自动降级（`ExcludeVerticalFromAnimRootMotionOverride`）**：当某分层动作/修改器带有 `Mover_AnimRootMotion` 标签，且当前模式或同步态带有 `Mover_SkipVerticalAnimRootMotion` 标签（如 `UFallingMode`）时，状态机自动将 `OverrideAll` 降级为 `OverrideAllExceptVerticalVelocity`，确保重力加速度不被水平根运动抹平。
   - **结束速度策略（`FLayeredMoveFinishVelocitySettings`）**：动作结束时支持 `MaintainLastRootMotionVelocity`、`SetVelocity` 与 `ClampVelocity`（`ClampVelocity` 仅钳制水平速度与向上正 $Z$ 速度，**绝不截断向下负 $Z$ 自由落体速度**）。

### 3.2 地板检测、可逆台阶攀爬、双墙折缝滑动与转向刹车数学

源码：`Private/MoveLibrary/{FloorQueryUtils.cpp, GroundMovementUtils.cpp, MovementUtils.cpp}`。

关键硬编码工程阈值：
- 悬浮走廊：`MIN_FLOOR_DIST = 1.9 cm`、`MAX_FLOOR_DIST = 2.4 cm`（目标平衡高度 `AvgFloorDist = 2.15 cm`）
- 边缘与坡度容差：`SWEEP_EDGE_REJECT_DISTANCE = 0.15 cm`、`MAX_STEP_SIDE_DOT = 0.08`、`VERTICAL_SLOPE_NORMAL_MAX_DOT = 0.001`、`SMALL_MOVE_DISTANCE = 1e-3 cm`

1. **地板扫描（`ComputeFloorDist`）**：
   - 以收缩胶囊体（`ShrinkScale = 0.9`，高度收缩 $\Delta H = 0.1(H - R)$，扫掠总长 $L_{\text{trace}} = L_{\text{floor}} + \Delta H$）向下扫掠；若初始重叠或命中点超出边缘有效半径 $r_{\text{eff}} = R - 0.15$，退回更激进收缩（`ShrinkScaleOverlap = 0.1`）重试；
   - **可行走判据**：$\hat{\mathbf{n}}_{\text{impact}}\cdot\hat{\mathbf{u}} \ge \cos\theta_{\text{walk}}$（尊重表面 `FWalkableSlopeOverride`）；
   - **平底盒（Flat-Base）与栖息半径（Perch）**：开启平底模式时以内接正方形盒（半宽 $w_{\text{box}} = 0.707\,r_{\text{eff}}$）分别在 $45^\circ$ 与 $0^\circ$ 朝向扫掠；边缘栖息检查强制要求支撑点落在半径 $r_{\text{perch}} = \operatorname{clamp}(R - R_{\text{thresh}}, 0.1, R)$ 内，防止角色脚尖悬停在极窄棱角上；均失败时退化为中心射线检测。

2. **三段原子可逆台阶攀爬（`TryMoveToStepUp`）**：
   包裹于 `FScopedMovementUpdate` 事务块内依次执行：① 向上扫掠 $H_{\text{step},\max} - d_{\text{floor}}$；② 向前扫掠 $\boldsymbol{\Delta}_{\text{move}}$（遇阻调用 `TryWalkToSlideAlongSurface`）；③ 向下扫掠 $H_{\text{step},\max} + 2\cdot\text{MAX\_FLOOR\_DIST}$ 落回新表面。仅当净抬升高度 $\le H_{\text{step},\max}$、落面可行走且通过边缘与栖息半径校验时提交，否则调用 `RevertMove()` 零副作用回滚。

3. **单墙滑行与双墙折缝解析（`ComputeSlideDelta`, `ComputeTwoWallAdjustedDelta`）**：
   - **单墙滑动**（撞击法线 $\hat{\mathbf{n}}_1$，时间占比 $t_1 \in [0, 1]$）：

$$\boldsymbol{\Delta}_1 = \left(\boldsymbol{\Delta} - (\boldsymbol{\Delta}\cdot\hat{\mathbf{n}}_1)\hat{\mathbf{n}}_1\right)(1 - t_1)$$

   - **双墙折缝滑动**（滑行中撞击第二面墙 $\hat{\mathbf{n}}_2$，时间占比 $t_2$）：当两墙构成直角或锐角夹角（$\hat{\mathbf{n}}_1\cdot\hat{\mathbf{n}}_2 \le 0$）时，沿两平面交线折缝向量投影剩余位移：

$$\hat{\mathbf{d}}_{\text{crease}} = \operatorname{normalize}(\hat{\mathbf{n}}_2 \times \hat{\mathbf{n}}_1), \qquad \boldsymbol{\Delta}_2 = (\boldsymbol{\Delta}_1 \cdot \hat{\mathbf{d}}_{\text{crease}})(1 - t_2)\,\hat{\mathbf{d}}_{\text{crease}}$$

   若 $\boldsymbol{\Delta}_2\cdot\boldsymbol{\Delta}_{\text{orig}} \le 0$ 则抑制反向反弹归零；当两墙近乎共面（$\hat{\mathbf{n}}_1\cdot\hat{\mathbf{n}}_2 \approx 1$）时额外注入 $+0.01\,\hat{\mathbf{n}}_2$ 法向微偏防止连续穿墙死锁。

4. **地面转向助推与刹车衰减（`ComputeVelocity`）**：
   - **TurningBoost（无增速快速变向）**：不提高当前速率 $\|\mathbf{v}\|$，仅将速度矢量迅速偏转至输入加速度单位方向 $\hat{\mathbf{a}}_{\text{ctrl}}$ 以消除冰面侧滑感：

$$\mathbf{v} \leftarrow \mathbf{v} + \left(\hat{\mathbf{a}}_{\text{ctrl}}\|\mathbf{v}\| - \mathbf{v}\right)\min\!\left(\operatorname{clamp}(\Delta t\cdot\text{TurningBoost},\; 0,\; 1)\cdot\text{Friction},\; 1\right)$$

   - **无输入/超速联合刹车**：

$$\|\mathbf{v}\| \leftarrow \max\!\left(\|\mathbf{v}\| - \left|\text{Friction}\cdot\|\mathbf{v}\| + \text{Decel}\right|\Delta t,\; 0\right)$$

   （在 `UFallingMode` 中，水平平面速度独立受 `FallingLateralFriction` 与 `FallingDeceleration` / `OverTerminalSpeedFallingDeceleration` 控制，竖直速度则由 `bShouldClampTerminalVerticalSpeed` 或 `VerticalFallingDeceleration` 收敛至 `TerminalVerticalSpeed`。）

---

## 4. 运行逻辑与执行流

### 4.1 残余时间子步状态机与防死循环护栏

`UMovementModeStateMachine::OnSimulationTick`（`MovementModeStateMachine.cpp:315-810`）通过 `while (SubTimeStep.StepMs > 0)` 驱动单帧内的原子跨模式迁移（例如同一步内：行走 8 ms → 越过悬崖触发 Transition 全额退还剩余时间 → 立即以剩余 8.6 ms 执行 `UFallingMode`）：

```mermaid
flowchart TD
  L0["进入子步循环 (SubTimeStep.StepMs > 0)"] --> L1["1. 清理取消项 / 淘汰到期 Modifier (仅上子步消耗 > 0ms) / 激活与 OnPreMovement"]
  L1 --> L2["2. 应用排队 InstantMovementEffects (若触发模式切换则立即更新 CurrentMode)"]
  L2 --> L3["3. FMovementMixer 混合 LayeredMoveInstances + Legacy LayeredMoves"]
  L3 --> L4["4. CurrentMode->GenerateMove (可 SkipGenerateMoveIfOverridden) -> MixProposedMoves"]
  L4 --> L5{"5. 评估 CurrentMode->Transitions 与 GlobalTransitions"}
  L5 -- "触发转换" --> L5A["写 NextModeName / 全额退还 RemainingMs = StepMs / 计数 NumConsecutiveFullRefundedSubsteps"]
  L5A --> L5C{"连续退还 >= MaxTimesToRefundSubstep (默认 10)?"}
  L5C -- "是 (防乒乓死循环)" --> DONE["中止子步循环并保留当前状态"]
  L5C -- "否" --> L6
  L5 -- "未触发" --> L5B["执行 CurrentMode->SimulationTick -> 扫掠/物理推进并输出 RemainingMs"]
  L5B --> L6["6. 后置 InstantEffects -> 推进 BaseSimTimeMs -> AdvanceToNextMode -> OnPostMovement"]
  L6 --> L7{"RemainingMs > 0?"}
  L7 -- "是" --> L0
  L7 -- "否" --> DONE
```

回滚期间（`OnSimulationPreRollback` / `OnSimulationRollback`），状态机直接恢复至权威 `MovementMode` 且**不重新调用 `OnEnter`/`Activate`**（杜绝重演重复触发音效/VFX/技能副作用），并裁剪所有晚于 `NewBaseTimeStep` 的排队分层动作与瞬时效果。

### 4.2 `ChaosMover` + `MoverAnimNext` 在 PT 内联执行 UAF 的确定性闭环

```mermaid
sequenceDiagram
  autonumber
  participant GT as Game Thread (UMoverComponent / UChaosMoverBackend)
  participant NP as UNetworkPhysicsComponent (FAsyncNetworkPhysicsComponent)
  participant PT as Async Physics Thread (UChaosMoverSimulation)
  participant UAF_PT as FUAFMoverChaosHost (PT 内联 UAF)
  participant CHAOS as Chaos Solver (FCharacterGroundConstraint)
  participant WT as Worker Thread (UAF Render Graph)

  GT->>NP: ProduceInput -> FMoverInputCmdContext + Scheduled SimActions (Proposed 风格)
  NP->>PT: 按固定步 ServerFrame 投递输入 (若网络纠偏则触发 Rewind + Blackboard RestoreState)
  loop 每个固定物理步 AsyncDt
    PT->>PT: UChaosMoverSimulation::SimulationTick (运行残余子步状态机)
    PT->>UAF_PT: UE::UAF::Mover::RunGraphStepOnce (Pin UUAFComponent)
    UAF_PT->>UAF_PT: 恢复 FUAFMoverGraphSnapshot (本地槽或 SyncState) + 记录 TrajectoryHistory
    UAF_PT->>UAF_PT: 运行步进 RigVM (GetFloorResult / GetMotionMatchingTrajectory / SetStepRootMotion / SetStepPose)
    UAF_PT-->>PT: 根运动回馈 FUAFMoverMixer; 捕获新 Snapshot 写入 SyncState; 步姿态写入 OutputCache
    PT->>CHAOS: 写入 FCharacterGroundConstraintDynamicData (目标水平位移/朝向/地面法线/距离)
    CHAOS->>CHAOS: FPBDRigidsEvolutionGBF 求解角色与动态世界双向碰撞/受力
    PT-->>NP: BuildNetStateData (打包 FMoverSyncState + 可选 UAF Snapshot 存入历史环形缓冲)
  end
  PT-->>GT: ConsumeOutputData -> FinalizeFrame (按 2-step ResultsTimeInMs 插值驱动视觉组件)
  UAF_PT-->>WT: FUAFMoverOutputCacheComponent -> UAFMoverInterpolatedPoseNode 插值姿态给渲染期全身 UAF/ControlRig/布料
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 模块依赖

核实自 `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Mover.Build.cs` ``、`ChaosMover.Build.cs` 与 `MoverAnimNext.Build.cs`：

| 模块 | 依赖类别 | 依赖模块列表 | 核心作用 |
| :--- | :--- | :--- | :--- |
| **`Mover`** | `PublicDependencyModuleNames` | `Core`, `NetCore`, `InputCore`, `NetworkPrediction`, `AnimGraphRuntime`, `MotionWarping`, `Water`, `GameplayTags`, `NavigationSystem`（支持 CVD 时附加 `MoverCVDData`） | 运动学网络预测后端、运动扭曲适配、水体游泳、GameplayTags 与导航移动 |
| **`Mover`** | `PrivateDependencyModuleNames` | `Chaos`, `CoreUObject`, `Engine`, `PhysicsCore`, `DeveloperSettings`, `PoseSearch` | 场景扫掠查询、开发者配置与 PoseSearch 轨迹预测器（`MoverPoseSearchTrajectoryPredictor`） |
| **`ChaosMover`** | `PublicDependencyModuleNames` | `Core`, `GameplayTags`, `InputCore`, `NetCore`, `Mover`, `Water` | 扩展 `Mover` 模拟基类并在 PT 复用移动模式与水体检测 |
| **`ChaosMover`** | `PrivateDependencyModuleNames` | `CoreUObject`, `DeveloperSettings`, `Engine`, `MotionWarping`（开启 `SetupModulePhysicsSupport` 与 `SetupIrisSupport`） | 接入 `UNetworkPhysicsComponent`、Chaos 地面/关节约束与 Iris 复制支持 |
| **`MoverAnimNext`** | `PublicDependencyModuleNames` | `Core`, `Mover`, `UAF`, `UAFAnimNode`, `PoseSearch` | 连接 Mover 状态机、UAF 模块与 Motion Matching 轨迹数据 |
| **`MoverAnimNext`** | `PrivateDependencyModuleNames` | `CoreUObject`, `RigVM`, `Engine`, `Chaos`, `PhysicsCore`, `DeveloperSettings`, `AnimationCore`, `ChaosMover`, `GameplayTags`, `UAFAnimGraph`（Editor 附加 `RigVMDeveloper`） | `FUAFMoverChaosHost` 注册、步进 RigVM 节点（`RigUnit_UAFMoverStep`）与插值姿态节点 |

### 5.2 双后端对比与跨线程边界契约

| 维度 | 运动学 `NetworkPrediction` 后端 (`UMoverNetworkPredictionLiaisonComponent`) | 异步物理 `ChaosMover` 后端 (`UChaosMoverBackend` + `UChaosMoverSimulation`) |
| :--- | :--- | :--- |
| **执行线程与步长** | GT 或独立同步步（依赖 `UNetworkPredictionComponent` 模板 `TNetworkPredictionStateTypes`） | 严格运行于 **Chaos Async Physics Thread（PT）**，固定步长 `AsyncDt` |
| **网络历史与回滚** | `NetworkPrediction` 帧缓冲（`ProduceInput` / `SimulationTick` / `ShouldReconcile` / `RestoreFrame`） | `UNetworkPhysicsSystem` / `UNetworkPhysicsComponent` (`FAsyncNetworkPhysicsComponent`) 环形历史缓冲 + Proposed 风格 SimActions |
| **物理交互能力** | 单向运动学胶囊扫掠（无法自然推动堆叠物理刚体或承受动态反作用力矩） | 直接写入 `Chaos::FCharacterGroundConstraint` 与驱动关节 `FPBDJointConstraint`，与世界刚体双向全耦合 |
| **UAF 宿主桥接** | `FUAFMoverKinematicHost`（本地状态位于运动学模拟体） | `FUAFMoverChaosHost`（本地状态位于 `UChaosMoverSimulation::LocalSimState`，零锁内联于 PT） |

- **Tick 依赖锚定**：外层渲染期 UAF 模块通过 `FRigVMTrait_ModuleEventDependency_MoverComponentTickFunctions` 精确挂接至 `EMoverTickPhase::{ProduceInput, SimulateMovement, ApplyState}`；注意在 `ChaosMover` 异步模式下，`UChaosMoverBackend::FindTickFunction` 返回的是全局 `UChaosMoverSubsystem` 的 `ProduceInput` 与 `Finalize` 锚点，而 `SimulateMovement` 因在 PT 异步运行故无 GT Tick 函数（`ChaosMoverBackend.h:48-52`）。
- **GC 线程安全守卫**：在 PT 内联调用 `RunGraphStepOnce` 期间，`Request.Binding->Component` 通过 `TStrongObjectPtr<UUAFComponent>` 临时钉住（`UAFMoverGraphStep.cpp:79`），防止并发垃圾回收释放动画组件。

> **对标 NewRustEngine**：本模块直接对应本引擎 [`engine-mover`](../../modules/engine-mover.md)（见 [25 Crate 差距与路线图](../05-engine-gap-analysis-and-roadmap.md) 中对双墙折缝滑动、三段可逆台阶、残余时间防死循环状态机及固定步长 PT 耦合的对齐路线）。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 与配置默认值（源码核实）

| CVar / 配置名称 | 默认值 | 定义锚点（`[UE5.10]`） | 作用说明 |
| :--- | :--- | :--- | :--- |
| `UMoverDeveloperSettings::MaxTimesToRefundSubstep` | `10` | `MoverDeveloperSettings.cpp:9` | 单帧内允许连续全额退还时间片的最大次数（防止模式乒乓死循环） |
| `mover.perf.SkipGenerateMoveIfOverridden` | `1` | `MovementModeStateMachine.cpp:23-28` | 当存在完全覆写型分层动作时跳过当前模式的 `GenerateMove` 调用 |
| `ChaosMover.Perf.SkipGenerateMoveIfOverridden` | `true` | `ChaosMoverConsoleVariables.cpp:35-37` | `ChaosMover` 侧的同功能覆写早退开关 |
| `ChaosMover.ForceSingleThreadedGT` / `ForceSingleThreadedPT` | `true` / `true` | `ChaosMoverConsoleVariables.cpp:19-25` | 控制 ChaosMover 在 GT / PT 侧是否强制串行更新 |
| `ChaosMover.Networking.NetworkMovesWithSimActions` | `true` | `ChaosMoverConsoleVariables.cpp:78-83` | `true`: 分层动作走 Proposed 风格 SimActions 复制；`false`: 嵌入 InputCmd |
| `ChaosMover.Networking.NetworkInstantMovementEffectsWithSimActions` | `true` | `ChaosMoverConsoleVariables.cpp:71-76` | `true`: 瞬时移动效果走 SimActions 复制，规避重复触发 |
| `ChaosMover.Networking.{InstantMovementEffect,LayeredMove}IDHistorySize` | `30` / `30` | `ChaosMoverConsoleVariables.cpp:43-49` | 网络重复输入去重的历史 ID 窗口帧数 |
| `ChaosMover.LocalSimStateHistorySize` | `0` | `ChaosMoverConsoleVariables.cpp:51-53` | 局部模拟态回滚缓冲帧数（`0` 跟随物理求解器 Rewind 容量） |
| `ChaosMover.FallingCheckRelativeSpeedLimit` | `60.0` (cm/s) | `ChaosMoverConsoleVariables.cpp:59-61` | 超过该相对竖直速度即判定角色脱离支撑面进入坠落 |
| `ChaosMover.EnablePreSimGroundCheck` | `false` | `ChaosMoverConsoleVariables.cpp:63-65` | 是否在预模拟阶段提前执行地面检测 |
| `UAFMover.SnapshotInSyncState` | `false` | `UAFMoverGraphStep.cpp:30-37` | 将 UAF 步进快照直接内嵌进 `FMoverSyncState` 复制与回滚（**服务端与客户端必须一致**） |
| `UAFMover.ReconcileOnSnapshotDivergence` | `true` | `UAFMoverTypes.cpp:16-21` | 开启 `SnapshotInSyncState` 后，快照任意字节差异即触发确定性重演 |
| `UAFMover.Debug.CVDTracePose` | `false` | `UAFMoverGraphStep.cpp:24-28` | 逐物理帧将 PT 内联步姿态输出至 Chaos Visual Debugger（红=权威、蓝=客户端） |

### 6.2 关键源码核实索引

- `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Mover.Build.cs` ``
- `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Public/MoverSyncState.h` `` & `` `MovementMode.h` `` & `` `LayeredMoveBase.h` ``
- `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Public/MoveLibrary/MovementUtilsTypes.h` ``
- `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Public/DefaultMovementSet/Modes/{WalkingMode,FallingMode,FlyingMode}.h` ``
- `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Private/MovementModeStateMachine.cpp` `` & `` `MoverDeveloperSettings.cpp` ``
- `` `[UE5.10] Engine/Plugins/Experimental/Mover/Source/Mover/Private/MoveLibrary/{MovementMixer,FloorQueryUtils,GroundMovementUtils,MovementUtils}.cpp` ``
- `` `[UE5.10] Engine/Plugins/Experimental/ChaosMover/Source/ChaosMover/ChaosMover.Build.cs` ``
- `` `[UE5.10] Engine/Plugins/Experimental/ChaosMover/Source/ChaosMover/Public/ChaosMover/Backends/ChaosMoverBackend.h` `` & `` `ChaosMoverSimulation.h` ``
- `` `[UE5.10] Engine/Plugins/Experimental/ChaosMover/Source/ChaosMover/Private/ChaosMoverConsoleVariables.cpp` ``
- `` `[UE5.10] Engine/Source/Runtime/Engine/Public/Physics/NetworkPhysicsComponent.h` `` (`UNetworkPhysicsSystem`, `UNetworkPhysicsComponent`, `FAsyncNetworkPhysicsComponent`)
- `` `[UE5.10] Engine/Plugins/Experimental/MoverAnimNext/Source/MoverAnimNext/MoverAnimNext.Build.cs` ``
- `` `[UE5.10] Engine/Plugins/Experimental/MoverAnimNext/Source/MoverAnimNext/Private/{UAFMoverChaosHost,UAFMoverGraphStep,UAFMoverTypes}.cpp` ``
