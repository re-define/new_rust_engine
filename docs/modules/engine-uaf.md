# engine-uaf · 对齐 UE6 的 UAF 动画运行时、抽象骨架、Pose Search 与 StateTree

[模块索引](../modules.md) · [包清单](../../crates/engine-uaf/Cargo.toml) · [UAF 完整技术专题](../uaf.md) · [UE6 源码对照](../unreal-animation.md) · [动画与物理同步](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-uaf` 是本引擎严格参照 **Unreal Engine 6（`ue6-main`）UAF** 架构重构的独立动画运行时，在生产构建中零依赖物理与移动引擎，承担从动画资产加载、模块事件调度、逻辑图求值、动作匹配到全身 IK 与 GPU 蒙皮矩阵烘焙的完整管线：
1. **模块事件与依赖编排（`module/*`）**：多阶段事件图（`PrePhysics`/`DuringPhysics`/`EndPhysics`/`PostPhysics`）、GT/WT 分离绑定、作用域变量原子发布、延迟主线程动作与跨角色并行波次调度。
2. **抽象骨架与骨架解耦（`abstract_skeleton/*`）**：GUID 语义骨骼标签/集合、跨骨架自动重映射（Mixamo ↔ Mannequin ↔ Kimodo）、多 LOD 烘焙 `AttributeSchema`、集合级 `AbstractBlendMask`、`BlendProfileType`（时间/权重因子）、平移重定向模式与零分配 `MeshSpace` 旋转混合。
3. **Motion Matching（`motion_bank/pose_search/*` & `history.rs`）**：支持精确剪枝的 **PCA KD-Tree**、**VP-Tree** 与 **BruteForce** 检索、5 种 `PoseSearchInterruptMode`、禁止过渡/代价修改/事件标签注解、变量特征通道、`WantedPlayRate`、图内可放置 `pose_history`（含曲线捕获）与 `interaction_align`。
4. **共享求值图、层级 `StateTree`、多列 `Chooser` / `ProxyTable` 与无锁并行 VM（`program/*` & `traits/*`）**：严格区分 `Update`（逻辑/时钟/状态/通知）与 `Evaluate`（按需骨骼采样与栈式 VM）、错峰降频 `PoseCadence`、骨架需求并集 `JointPlan` LOD、全身 IK 与固定步回放模式。

---

## 2. 核心架构与文件布局

| 子模块 | 核心类型与职责 |
| --- | --- |
| [module/](../../crates/engine-uaf/src/module/)（`events.rs`、`variables.rs`、`scheduler.rs`） | `UafModule`、`UafModuleInstance`、`TickGroup`、`ScriptEventPhase`、`TaskRunLocation`、`SystemDependency`、`VariableScope`、`ModuleVariableContainer`、`TraitEvent`、`ModuleActionEvent`、`schedule_module_waves` |
| [abstract_skeleton/](../../crates/engine-uaf/src/abstract_skeleton/)（`collections.rs`、`bindings.rs`、`schema.rs`、`space.rs`、`blend.rs`） | `AbstractSkeletonLabelCollection`（23 项标准人形标签）、`AbstractSkeletonSetCollection`、`AbstractSkeletonLabelBinding`（`map_bones_from`）、`TranslationRetargetMode`、`AttributeSchema`、`AbstractBlendMask`、`WeightValueBundle`、`BlendProfileType`、`BlendRotationSpace`、`BoneSpace` |
| [motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs) & `motion_bank/{library,lod,search,pose_search/*}.rs` | `MotionBank`（`Asset`，自动推导 `bone_parents`）、`SkeletonBankBinding`（先精确骨名再语义标签映射 + 2 级 `AttributeSchema` + 父闭 `JointPlan` LOD）、支持 `retarget: true` 的多动作库链接、传统 24D `PcaKdTree` 与新版可配置 `PoseSearch`（`PcaKdTreeIndex`/`VpTreeIndex`/`BruteForce` + 注解 + 事件标签索引） |
| [program.rs](../../crates/engine-uaf/src/program.rs) & `program/{compiler,link,update,vm,walk,branch,machine,condition,slot,dynamic,blend,transition,timeline,values,parameters,mover,operation,registry,interfaces,simulation}.rs` | 共享 `EvaluationGraph`（模板展开、菱形缓存、64+ 节点动态位集 `NodeSet`）、层级 `StateTree` / `StateMachine`（`SelectionBehavior`、`enter_conditions`、`SetVariable`/`EmitEvent`/`EmitNotify`/自定义 `StateTreeTask`、重入与 `time_ignoring_reentry_s`、UE6 全套条件）、多列 `Chooser`（`EvaluationFrequency`、`LowestPoseCost`/`RandomWeighted`、`play_rate`/`mirrored`/`outputs`）、层级 `ProxyTable` + `proxy_player`、动态 `BlendStack`、`Live`/`Freeze`/`Inertial`/`DeadBlend` 捕获过渡、同步组 `Clocks`、`PoseValues` 通道、`TraitRegistry` 与零分配 `EvaluationVm` |
| [graph.rs](../../crates/engine-uaf/src/graph.rs) & [traversal.rs](../../crates/engine-uaf/src/traversal.rs) & [warping.rs](../../crates/engine-uaf/src/warping.rs) | `AnimationGraph`（11 状态默认规则 + 二进制翻越库 + `TraversalMotion` 实现）、`GraphPlayer`、`MotionWarpingTrait`（`SkewWarp` / `ScaleWarp` / `DirectBlend`） |
| [history.rs](../../crates/engine-uaf/src/history.rs) & [full_body_ik.rs](../../crates/engine-uaf/src/full_body_ik.rs) | `PoseHistory`（动态容量环形缓冲 + `sampling_interval_s` + `PoseValues` 浮点曲线历史 + `Evaluated`/`PostIk`/`Published` 阶段）、`FullBodyRig`（骨盆/脊柱迭代吸收 + 4 肢体解析 2-Bone IK + 锁定权重 `lock_weight`） |
| [traits.rs](../../crates/engine-uaf/src/traits.rs) & `traits/{matching,modifiers,presentation}.rs` | `UafInstance`（`Send + Sync` ECS 组件）、`UafEvalContext`、`CompactPose`、`TraitStack`、`MotionMatchingTrait`、`InertializationTrait`、`FootIkTrait`、`PoseCadence`、`PoseJob`、`evaluate_pose_jobs` |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  GT["1. PrePhysics::PreExecute (主线程)<br/>UafModule 拷贝游戏输入代理变量 (ExecuteBindings_GT)"] --> JOB["2. 并行派发 evaluate_pose_jobs (WorkerPool)<br/>每线程独占 PoseWorker (复用的 EvaluationVm / mesh_a·b / FK 缓冲)"]
  JOB --> UPD["3. EvaluationGraph::update (每活跃角色必跑)<br/>自顶向下 Walk 权重传播 → StateTree/Chooser/ProxyPlayer/Traits → 立即应用 GraphEffects<br/>→ MotionMatching (PCA-KD / VP-Tree / Event-Tag) & InteractionAlign → 同步组时钟与通知"]
  UPD --> CAD{"4. PoseCadence 到期<br/>或状态/事件强制刷新?"}
  CAD -->|是| VM["5. EvaluationVm::evaluate<br/>后序任务降级 → 采样 / 捕获过渡 (Freeze·Inertial·DeadBlend) / MeshSpace 混合 / CapturePoseHistory"]
  CAD -->|否| INTERP["保留上一对姿态<br/>跳过昂贵骨骼采样"]
  VM --> INTERP
  INTERP --> FK["6. 关节空间显示插值 → JointPlan LOD FK → FullBodyRig IK / 足锁 → 记录 PoseHistory → 烘焙 palette"]
  FK --> WT["7. PrePhysics::Execute → PhysicalPose::prepare_targets → 物理提交"]
  WT --> POST["8. AnimationPostPhysics<br/>PhysicalPose::blend_physics → PoseStage::Published → UafModule EndPhysics/PostPhysics/EndTick → flush_main_thread_actions"]
```

### 两条时钟路径
- **默认显示频率模式（`simulation == None`）**：每帧必跑 `Update` 以确保状态机、同步组、通知和事件零遗漏，同时通过按屏幕投影高度分档的错峰 `PoseCadence`（60 / 30 / 15 Hz）与跨角色合并的 `JointPlan` 骨骼 LOD 控制大群 NPC 开销。
- **固定步模拟模式（`simulation == Some(SimulationState)`）**：由 `NpcMover` 通过 `StepGraph` 在每个 60 Hz 步内调用 `update_step` 与 `evaluate_step`，确保根运动、碰撞回执、通知 `step_id` 与检查点回放完全独立于显示帧率。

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
# 全量 88+ 项 UAF 单元与集成测试（覆盖模块事件、AbstractSkeleton、PoseSearch 索引等价、StateTree、Chooser/ProxyTable、LOD、固定步回放）
cargo test --locked -p engine-uaf
# 跨包验证与 Mover/Physics 同步
cargo test --locked -p engine-runtime runtime::movement::animation::tests
```
