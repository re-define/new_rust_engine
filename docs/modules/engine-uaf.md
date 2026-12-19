# engine-uaf · 对齐 UE6 的 UAF 动画运行时、抽象骨架、Pose Search 与 StateTree

[模块索引](../modules.md) · [包清单](../../crates/engine-uaf/Cargo.toml) · [UAF 完整技术专题](../uaf.md) · [UE6 源码对照](../unreal-animation.md) · [动画与物理同步](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-uaf` 是严格参照 **Unreal Engine 6（`ue6-main`）UAF** 架构构建的独立动画运行时，在生产构建中零依赖物理与移动引擎，承担从动画资产加载、模块事件调度、逻辑图求值、动作匹配到全身 IK 与 GPU 蒙皮矩阵烘焙的完整管线：
1. **模块事件与作用域变量（`module/*`）**：多阶段 `UafModule` / `UafModuleInstance`（`PrePhysics` / `StartPhysics` / `DuringPhysics` / `EndPhysics` / `PostPhysics` / 自定义定时事件），支持 `Input` / `Internal` / `Output` 作用域变量；运行时在派发姿态作业**之前**先后执行 `ExecuteBindings_GT` 与 `ExecuteBindings_WT`，使本帧输入变量零延迟生效。
2. **抽象骨架与骨架解耦（`abstract_skeleton/*` & `motion_bank.rs`）**：GUID 语义骨骼标签与拓扑集合、跨骨架自动重映射、`SkeletonBankBinding`（预计算模型空间绑定逆矩阵 `bind_model()` 避免每帧求逆）、自动父链推导 `infer_default_bone_parents`（涵盖 `Pelvis -> Spine -> Spine01..03 -> Chest -> Neck/Clavicles`）、多 LOD 烘焙 `AttributeSchema`、抽象混合遮罩与零分配 `MeshSpace` 旋转混合。
3. **加速 `PoseSearch` 与惯性化（`motion_bank/pose_search/*`、`traits/matching.rs`、`history.rs`）**：支持数学精确剪枝的 **PCA KD-Tree**、**VP-Tree** 与 **BruteForce** 检索、5 种 `PoseSearchInterruptMode`、禁止过渡/代价修改/事件标签注解、`WantedPlayRate`、`PoseHistory` 环形历史（含曲线捕获）与 `InteractionAlign`；`UafInstance::initialized` 与 `clip_time_s` 解耦，`InertializationTrait::cut` 完整兼容镜像、变速与循环片段回绕。
4. **共享求值图、层级 `StateTree`、多列 `Chooser` / `ProxyTable`、开放 `AnimState` 与并行 VM（`program/*`、`graph.rs`、`traits/*`）**：严格分离 `Update` 与 `Evaluate`，提供平滑档位切换的错峰 `PoseCadence`、单角色可控 Skeletal LOD（`JointPlan` + `PoseJob::force_full_skeleton`）、零分配并行 `EvaluationVm` 与全身 IK `FullBodyRig`。

---

## 2. 核心架构与文件布局

| 子模块 | 核心类型与职责 |
| --- | --- |
| [module/](../../crates/engine-uaf/src/module/)（`events.rs`、`variables.rs`、`scheduler.rs`） | `UafModule`、`UafModuleInstance`、`TickGroup`、`ScriptEventPhase`（`PreExecute` / `Execute`）、`TaskRunLocation`、`SystemDependency`、`EventDependencyOrdering`、`VariableScope`（`Input` / `Internal` / `Output`）、`ModuleVariableContainer`、`TraitEvent`、`ModuleActionEvent`、`schedule_module_waves` |
| [abstract_skeleton/](../../crates/engine-uaf/src/abstract_skeleton/)（`collections.rs`、`bindings.rs`、`schema.rs`、`space.rs`、`blend.rs`） | `AbstractSkeletonLabelCollection`（23 项 `STANDARD_BONE_LABELS`）、`AbstractSkeletonSetCollection`、`AbstractSkeletonLabelBinding`（`map_bones_from`）、`TranslationRetargetMode`、`AttributeSchema`、`AbstractBlendMask`、`WeightValueBundle`、`BlendProfileType`、`BlendRotationSpace`、`BoneSpace` |
| [motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs) & `motion_bank/{library,lod,search,pose_search/*}.rs` | `MotionBank`（`Asset`，`infer_default_bone_parents` 自动推导完整躯干/四肢拓扑父链）、`SkeletonBankBinding`（先精确骨名再语义标签映射 + 预计算 `bind_model()` + 2 级 `AttributeSchema` + 父闭 `JointPlan` LOD）、多库链接（支持 `retarget: true`）、传统 24D `PcaKdTree` 与新版 `PoseSearch`（`PcaKdTreeIndex` / `VpTreeIndex` / `BruteForce` + 注解 + 事件标签倒排索引） |
| [program.rs](../../crates/engine-uaf/src/program.rs) & `program/{compiler,link,update,vm,walk,branch,machine,condition,slot,dynamic,blend,transition,timeline,values,parameters,mover,operation,registry,interfaces,simulation}.rs` | 共享 `EvaluationGraph`、层级 `StateTree` / `StateMachine`（`SelectionBehavior`、`enter_conditions`、内置与自定义 `StateTreeTask`、重入计时 `time_ignoring_reentry_s`、UE6 条件集）、多列 `Chooser`（`EvaluationFrequency`、`LowestPoseCost` / `RandomWeighted`）、层级 `ProxyTable` + `proxy_player`、动态 `BlendStack`、`Live` / `Freeze` / `Inertial` / `DeadBlend` 捕获过渡、同步组时钟、`PoseValues` 通道、`TraitRegistry` 与并行零分配 `EvaluationVm` |
| [graph.rs](../../crates/engine-uaf/src/graph.rs)、[traversal.rs](../../crates/engine-uaf/src/traversal.rs) & [warping.rs](../../crates/engine-uaf/src/warping.rs) | 开放式 `AnimState(u32)`（内置 `IDLE=0 .. DASH=10` + 线程安全 `AnimState::from_name` 动态分配 `>= 1024` 自定义状态）、`AnimationGraph`（`TraversalMotion` 实现）、`GraphPlayer`、`MotionWarpingTrait`（`SkewWarp` / `ScaleWarp` / `DirectBlend`） |
| [history.rs](../../crates/engine-uaf/src/history.rs) & [full_body_ik.rs](../../crates/engine-uaf/src/full_body_ik.rs) | `PoseHistory`（2..=128 动态容量环形缓冲 + `sampling_interval_s` + `PoseValues` 浮点曲线历史 + `Evaluated` / `PostIk` / `Published` 阶段）、`FullBodyRig`（骨盆/脊柱迭代吸收 + 4 肢体解析 2-Bone IK + `lock_weight`） |
| [traits.rs](../../crates/engine-uaf/src/traits.rs) & `traits/{matching,modifiers,presentation}.rs` | `UafInstance`（`Send + Sync` ECS 组件，含独立 `initialized` 标志）、`UafEvalContext`、`CompactPose`、`TraitStack`、`MotionMatchingTrait`、`InertializationTrait`、`FootIkTrait`、`UpperBodyOverlayTrait`、`PoseCadence`、`PoseJob`（含 `force_full_skeleton` 与 `mover_active`）、`evaluate_pose_jobs` |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  GT["1. PrePhysics::PreExecute + Execute (绑定提交)<br/>UafModule 先跑 ExecuteBindings_GT 再跑 Initialize / ExecuteBindings_WT<br/>将本帧 Input 变量提交至 working，零 1 帧延迟"] --> JOB["2. 并行派发 evaluate_pose_jobs (WorkerPool)<br/>每线程独占 PoseWorker (复用 EvaluationVm / mesh_a·b / FK 缓冲)"]
  JOB --> UPD["3. EvaluationGraph::update (活跃角色必跑)<br/>自顶向下 Walk 权重传播 → StateTree/Chooser/ProxyPlayer/Traits → 立即应用 GraphEffects<br/>→ MotionMatching (PCA-KD/VP-Tree/Event-Tag) & InteractionAlign → 同步组时钟与通知"]
  UPD --> CAD{"4. PoseCadence 到期<br/>或状态/事件/混合强制刷新?"}
  CAD -->|是| VM["5. EvaluationVm::evaluate<br/>后序任务降级 → 采样 / Inertialization / MeshSpace 混合 / CapturePoseHistory"]
  CAD -->|否| INTERP["保留上一对姿态<br/>平滑档位切换维持 warm 插值连续性"]
  VM --> INTERP
  INTERP --> FK["6. 关节空间插值 → JointPlan LOD (或单角色 force_full_skeleton) FK<br/>→ FullBodyRig IK / 足锁 → 记录 PoseHistory → 烘焙 palette"]
  FK --> PP["7. PhysicalPose::prepare_targets (使用 bind_model()) → 物理提交"]
  PP --> POST["8. AnimationPostPhysics<br/>PhysicalPose::blend_physics → PoseStage::Published<br/>→ UafModule EndPhysics/PostPhysics/EndTick → flush_main_thread_actions"]
```

### 关键工程修正与不变量
- **初始化标志与片段时钟解耦**：`UafInstance::initialized: bool` 独立记录角色是否完成首帧样式分散初始化；`clip_time_s` 现可在循环片段回绕（`SelectionReason::Loop`）和 `InertializationTrait::cut` 切入新片段时正确重置为片段内相对时间，而不会误触发重复初始化。
- **精确惯性化速度捕获（`InertializationTrait::cut`）**：计算目标片段的进入角速度与髋速度时，同步应用 `inst.mirrored`（左右骨骼映射与 YZ 平面四元数/髋 X 镜像）、`effective_fps = bank.fps * inst.playback_speed.clamp(0.45, 1.85)` 以及循环片段末尾到 `clip.start` 的无缝回绕，消除镜像或变速切换时的过冲抖动。
- **平滑节拍档位切换与单角色 Skeletal LOD**：
  - `PoseCadence::tick` 在两个已预热的降频档位间切换（例如 `30 Hz ↔ 15 Hz`）时触发 `smooth_tier_shift`，仅收紧 `until_next` 而不把 `alpha` 硬切回 `1.0`，配合 `engine-runtime` 中的屏幕高度滞回阈值（`42/48 px`、`16/20 px`）彻底消除边界闪烁。
  - `PoseJob::force_full_skeleton` 允许绑定 `BoneCollider` 或 `AssemblyComponent` 的单个角色单独走完整骨架 FK，而不迫使共享同一 `SkeletonAsset` 的其余人群退出裁剪后的 `JointPlan` LOD；当休眠角色的需求扩展时，由 `UafInstance::complete_display` 基于原有插值端点补全省略骨骼，不推进时钟也不重跑 IK。
  - `PoseJob::mover_active` 让处于“仅动画域活跃、Mover 域休眠”圆环内的固定步角色自动回退到显示推进路径，避免画面冻结。
- **开放动画状态 ID**：`AnimState(pub u32)` 取代封闭枚举，保留 11 个内置常用运动状态常量（`0..11`），下游游戏和 JSON 规则可通过 `AnimState::from_name("climb_ladder")` 自动驻留 `>= 1024` 的自定义状态。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 生产直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 禁止生产依赖（CI 强制） | `engine-mover`、`engine-physics`、`engine-render-core`、`scene-*` |
| 仅测试期依赖 | [engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、`tempfile` |
| 上层使用者 | [engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
# 全量 UAF 单元与集成测试（覆盖 module、abstract_skeleton、uaf_ue6、lod、search、simulation、traversal 等）
cargo test --locked -p engine-uaf
# 运行时移动-动画固定步同步测试
cargo test --locked -p engine-runtime runtime::movement::animation::tests
```
