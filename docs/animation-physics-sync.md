# 动画、角色移动与物理仿真同步契约（Animation-Physics Synchronization）

> **关联模块文档**：[`engine-core`](./modules/engine-core.md) · [`engine-physics`](./modules/engine-physics.md) · [`engine-mover`](./modules/engine-mover.md) · [`engine-uaf`](./modules/engine-uaf.md) · [`engine-runtime`](./modules/engine-runtime.md)  
> **关联专题文档**：[引擎时钟与因果时间戳](./engine-time.md) · [物理仿真与同步查询](./physics.md) · [角色移动控制器](./mover.md) · [动画运行时编排](./animation-runtime.md)

---

## 1. 模块角色与核心同步问题

在高性能多核引擎中，**角色控制（Mover）、骨骼动画（UAF）与刚体物理（Rapier）**存在天然的因果与并行张力：
- 角色控制器与翻越探测需要读取**当前帧 $N$ 零延迟的碰撞世界**（包括刚刚流式加载的地形、移动平台的逐子步轨迹以及滑铲胶囊形变），不能等待异步物理线程返回；
- 刚体动力学、布娃娃关节与触发冲量区计算繁重，必须在独立 `PhysicsThread` 上与主线程渲染提取**跨帧异步重叠执行**；
- 挂接物理骨骼（`BoneCollider`）的角色在高速旋转或瞬移时，若将上一帧 $N-1$ 求解出的世界空间动态骨位姿直接投回当前帧 $N$ 的角色根坐标系，会产生肉眼可见的 **1 帧旋转拖拽与关节脱节**；
- 启用根运动驱动的固定步长动画图（`SimulationState`）需要在每个 $60\text{ Hz}$ 子步内先向 Mover 提出位移建议、再接收碰撞裁决后的实际接受位移，最后在任意高刷显示帧以统一权重 $\alpha$ 平滑呈现。

`NewRustEngine` 在 [`crates/engine-runtime/`](../crates/engine-runtime/) 中通过**四项显式同步契约**彻底理清上述时序，不靠隐式猜帧，不留任何数据竞争。

---

## 2. 核心文件布局与源码索引

| 同步契约 | 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- | :--- |
| **双因果时钟** | [`crates/engine-core/src/time.rs`](../crates/engine-core/src/time.rs) | `StepPlan`、`QueryStamp`、`PhysicsStamp`、`TimeMode::SingleStep` | 显式区分当前帧同步查询戳与上一帧异步求解戳 |
| **25 节点世界拓扑图** | [`crates/engine-runtime/src/runtime/graph/builtin.rs`](../crates/engine-runtime/src/runtime/graph/builtin.rs) | `WorldSystemGraph::default()` | 硬编码锁定 `PhysicsReceive -> ... -> NpcMover -> CharacterQueries -> EvaluateAnimation -> PhysicalPose -> BoneQueries -> PhysicsSimulation -> AnimationPostPhysics -> BoneSockets` |
| **三段查询同步与撞击过滤** | [`crates/engine-runtime/src/runtime/physics.rs`](../crates/engine-runtime/src/runtime/physics.rs) | `SceneQueries`、`QueryCursor`、`PhysicsFeedback`、`collect_impacts`、`sync_queries`、`sync_query_edits`、`submit_physics` | `Arc::get_mut` 独占写守卫、三段增量 `QueryWorld` 同步、来袭冲量过滤与 `SingleStep` 同步栅栏 |
| **固定步长 Mover $\leftrightarrow$ UAF 桥接** | [`crates/engine-runtime/src/runtime/movement/animation.rs`](../crates/engine-runtime/src/runtime/movement/animation.rs)、[`crates/engine-mover/src/mover/simulation.rs`](../crates/engine-mover/src/mover/simulation.rs) | `FixedJob`、`Driver`、`StepGraph::{propose, resolve}`、`GraphStep`、`ResolvedStep` | 在每个 60 Hz 子步碰撞求解前后双向同步 UAF 根运动与实际接受位移 |
| **物理骨骼异步根补偿混合** | [`crates/engine-runtime/src/physical.rs`](../crates/engine-runtime/src/physical.rs) | `BoneCollider`、`PhysicalPose`、`prepare_targets`、`blend_physics`、`PoseConstraints` | 记录每帧提交根变换 $\mathcal{R}_N / \mathcal{R}_{N-1}$、无拖影局部坐标还原与接触锁衰减混合 |
| **展示期插值与挂件对齐** | [`crates/engine-runtime/src/runtime/movement.rs`](../crates/engine-runtime/src/runtime/movement.rs)、[`animation.rs`](../crates/engine-runtime/src/runtime/animation.rs) | `display_pose(alpha)`、`display_motion(alpha)`、`attach_sockets`、`extraction_cache.display` | 统一 $\alpha$ 驱动动态刚体、Mover 角色、攀爬时钟、骨骼插值与挂件展示同步 |

---

## 3. 核心同步算法与数学推导

### 3.1 同步查询（`QueryStamp`）vs 异步模拟（`PhysicsStamp`）三段增量契约

![移动平台在相邻固定子步间的精确位移与脚底支撑射线对齐](./figures/platform-query.svg)

一帧 $N$ 内，`SceneQueries` 持有 `Arc<QueryWorld>`，所有写入口均经 `Arc::get_mut(&mut self.spatial)` 运行时断言保证**全部并发只读工作线程均已 Join 完成**。通过增量游标 `QueryCursor { targets, teleports, shapes }`（[`runtime/physics.rs`](../crates/engine-runtime/src/runtime/physics.rs)），每帧将 `PhysicsInputBuffer` 的增量精确同步至 `QueryWorld` 三次：

1. **段 0（`PhysicsFeedback`）**：收割异步 `PhysicsThread` 完成的 `PhysicsOutputBuffer`（携带 `PhysicsStamp(N-1)`），调用 `QueryWorld::sync_dynamics(&out)` **仅刷新动态分区**（绝不置脏静态 `Qbvh` 树），并经 `collect_impacts` 筛选有效来袭撞击：

$$
\text{accept}(c) \iff (J > 0) \;\land\; (v_a + v_b \ge 1.0\text{ m/s}) \;\land\; (v_{\text{in}} \ge 1.0\text{ m/s}) \;\land\; (o_a \neq o_b) \;\land\; (\text{source} \neq \text{mover.support})
$$

   其中 `MIN_APPROACH_MPS = 1.0 m/s` 过滤静止重力静压，排斥同角色骨骼自撞与当前脚下支撑物（如踩在上升平台上），避免误触发受击硬直。
2. **段 1（`SceneQuery`）**：`PhysicsBindings` 完成流式刚体增删与 `FastGeoPage` 静态体同步后，调用 `QueryWorld::sync_inputs(&frame.physics, steps.count)` 并预采样运动学平台多子步 Swept AABB，签发 **`QueryStamp { frame_id: N, steps: StepPlan(N) }`**。此时开始 `NpcMover` 并发只读查询，看到的每一子步平台位姿与后台 `RapierBackend` 数学一致。
3. **段 2（`CharacterQueries`）**：`NpcMover` 结束后，切片增量 `sync_edits` 仅提交角色新生成的胶囊位姿、瞬移与滑铲形变，使后续 `Animation` 阶段及场景查询立即可见最新角色体积。
4. **段 3（`BoneQueries`）**：`PhysicalPose::prepare_targets` 提交运动学骨骼目标后，再次增量 `sync_edits` 刷新骨骼代理位置，随后在 `PhysicsSimulation` 节点将整份 `frame.physics` 投递给 `PhysicsThread` 异步执行。
   - **单步调试特例（`TimeMode::SingleStep`）**：`submit_physics` 退化为同步栅栏——投递后立即阻塞调用 `receive_physics` + `publish_feedback` 并直接覆写最新权威位姿，同时置位 `single_step_consumed = true` 确保下一帧不会重复回放瞬态接触与触发区事件。

### 3.2 `PhysicalPose` 异步根补偿变换与父子拓扑混合公式

当角色挂接 `BoneCollider` 时，[`crates/engine-runtime/src/physical.rs`](../crates/engine-runtime/src/physical.rs) 严格隔离**动画权威源姿态（UAF `palette`）**与**物理混合展示姿态（`frame.skins`）**——物理仿真绝不写回 Mover 根节点或污染 UAF 源姿态。

#### 1. PrePhysics 阶段（`prepare_targets`）
在提交第 $N$ 帧物理输入前，按滚动窗口记录角色权威根变换 $\mathcal{R}_N = (\mathbf{o}_N, \mathbf{q}_N, \mathbf{s}_N)$：

$$
\mathcal{R}_{\text{prev}} \leftarrow \begin{cases} \mathcal{R}_N, & \text{reset} = \text{true} \\ \mathcal{R}_{\text{submitted}} \text{（若存在，否则 }\mathcal{R}_N\text{）}, & \text{其他情况} \end{cases}, \qquad \mathcal{R}_{\text{submitted}} \leftarrow \mathcal{R}_N
$$

利用预计算的模型空间绑定矩阵 $\mathbf{B}_i$（避免每帧求逆）恢复源模型骨骼矩阵 $\mathbf{M}^{\text{src}}_i = \mathbf{S}_i \mathbf{B}_i$，经 `safe_decompose`（校验 $|\det| \ge 10^{-10}$ 且轴长 $\ge 10^{-6}$ 防奇异矩阵崩溃）提取 $(\mathbf{q}_i, \mathbf{t}_i)$：
- **运动学骨骼（`KINEMATIC`）**：提交世界位姿目标 $\mathbf{p}_{w,i} = \mathbf{o}_N + \mathbf{q}_N(\mathbf{s}_N \odot \mathbf{t}_i)$ 与 $\mathbf{q}_{w,i} = \operatorname{normalize}(\mathbf{q}_N \mathbf{q}_i)$；
- **动态关节子骨（`DYNAMIC_BODY` + `JointLink`）**：计算相对父骨骼的四元数并规整至 $w \ge 0$ 半球，提交 `JointDrive` 伺服目标 $\mathbf{q}_{\text{rel}} = \operatorname{canon}(\mathbf{q}_{\text{parent}}^{-1}\mathbf{q}_i)$。

#### 2. PostPhysics 阶段（`blend_physics`）
按 `fill_topological_order` 预计算的父先于子顺序（兼容非拓扑排序的 glTF 骨骼）逐关节重建展示矩阵，确保父骨旋转自动传递至未物理化的子链：

$$
\mathbf{M}^{\text{base}}_i = \begin{cases}
\mathbf{M}^{\text{disp}}_{p(i)} \bigl(\mathbf{M}^{\text{src}}_{p(i)}\bigr)^{-1} \mathbf{M}^{\text{src}}_i, & \text{存在父骨 } p(i) \\
\mathbf{M}^{\text{src}}_i, & \text{根骨}
\end{cases}
$$

随后选取与当前 `World` 中动态刚体世界位姿严格匹配的根坐标系：

$$
\mathcal{R}_{\text{phys}} = (\mathbf{o}_{\text{phys}}, \mathbf{q}_{\text{phys}}, \mathbf{s}_{\text{phys}}) = \begin{cases}
\mathcal{R}_N, & \text{sync\_step} = \text{true}\;(\texttt{TimeMode::SingleStep}) \\
\mathcal{R}_{\text{prev}}, & \text{正常异步帧（对应 Frame } N-1 \text{ 求解）}
\end{cases}
$$

将物理刚体世界位姿 $(\mathbf{p}_w, \mathbf{q}_w)$ 转换回**与它同一物理帧对应的角色局部空间**，彻底消除角色快速转身造成的 1 帧旋转拖拽：

$$
\mathbf{p}_{\text{loc}} = \frac{\mathbf{q}_{\text{phys}}^{-1}\bigl(\mathbf{p}_w - \mathbf{o}_{\text{phys}}\bigr)}{\mathbf{s}_{\text{phys}}}, \qquad
\mathbf{q}_{\text{loc}} = \operatorname{align}\!\Bigl(\mathbf{r}_i,\; \operatorname{normalize}\bigl(\mathbf{q}_{\text{phys}}^{-1}\mathbf{q}_w\bigr)\Bigr)
$$

其中 $\operatorname{align}(\mathbf{r}, \mathbf{q})$ 在 $\mathbf{r}\cdot\mathbf{q} < 0$ 时取 $-\mathbf{q}$ 保证最短弧。结合 `FullBodyRig::lock_weight` 的手脚接触锁权重 $w_{\text{lock}} \in [0, 1]$ 计算有效物理权重：

$$
w_{\text{eff}} = \begin{cases} 0, & \text{reset} = \text{true} \\ \operatorname{clamp}(w_{\text{bind}}, 0, 1)\cdot(1 - w_{\text{lock}}), & \text{其他情况} \end{cases}
$$

- **铰接子骨（`linked == true`）**：仅对旋转做球面插值 $\mathbf{r}' = \operatorname{Slerp}(\mathbf{r}_i, \mathbf{q}_{\text{loc}}, w_{\text{eff}})$，**位置严格保留由当前父骨推导的 $\mathbf{p}_i$**，杜绝快速转身时关节枢轴脱节；
- **自由动态骨（`linked == false`）**：同时插值旋转 $\operatorname{Slerp}(\mathbf{r}_i, \mathbf{q}_{\text{loc}}, w_{\text{eff}})$ 与位置 $\operatorname{Lerp}(\mathbf{p}_i, \mathbf{p}_{\text{loc}}, w_{\text{eff}})$；
- 最终计算蒙皮矩阵 $\mathbf{S}'_i = \mathbf{M}^{\text{disp}}_i \mathbf{B}_i^{-1}$ 并快照至 `PhysicalPose::previous`；若图配置了 `PoseStage::Published`，同步回写 `UafInstance::history.publish(&binding, palette)` 使下一帧 Motion Matching 感知真实物理偏移后的肢体状态。

### 3.3 固定步长 Mover + UAF 双向求值序与统一显示期 $\alpha$ 插值

1. **单固定子步内 Mover $\leftrightarrow$ UAF 双向协议（[`movement/animation.rs`](../crates/engine-runtime/src/runtime/movement/animation.rs)）**：
   对于启用固定步长模拟（`UafInstance::enable_simulation(GraphDrive)`）的角色，[`Driver`](../crates/engine-runtime/src/runtime/movement/animation.rs) 实现 `engine_mover::StepGraph`，在每个 $60\text{ Hz}$ 子步严格按两段回调执行：
   - **碰撞前 `Driver::propose(GraphStep)`**：调用 `set_gait` 与场景钩子 `behavior.animation_step(...)`；当处于 `GraphDrive::RootMotion` 且 `can_drive && WALKING && grounded` 时，提前调用 `TraitStack::update_step` 获取根运动增量并包装为 `GraphMove { delta, mix, drive_facing, preserve_vertical: true }`（保留重力/跳跃竖直速度），设置 `pending = true`；
   - **碰撞后 `Driver::resolve(ResolvedStep)`**：接收 Mover 经过 `sweep_and_slide` 与地面吸附裁决后的实际接受位移 `s.report.accepted`、着陆速度、滑铲相位与攀爬状态；若碰撞前未运行 `update_step` 则补跑，再调用 `TraitStack::evaluate_step(..., s.report.accepted)` 完成该固定步的骨骼姿态端点记录（`prev_pose` / `curr_pose`）并清零 `pending`。
2. **统一显示期 $\alpha$ 插值对齐**：在同一帧渲染提取前，全引擎四个表现通道严格共享来自 `EngineClock` 的同一权重 $\alpha \in [0, 1]$（`SingleStep` 下强制 $\alpha = 1.0$）：
   - **动态刚体**：`PhysicsOutputBuffer::display_pose(i)` 以 `PhysicsStamp.steps.alpha` 插值末子步起止位姿写入 `extraction_cache.display`（不污染权威 `World` 坐标）；
   - **Mover 角色根**：`mover.display_pose(alpha)` 在上一固定步与当前固定步间 Lerp/Slerp 写入 `extraction_cache.display`；
   - **固定步长 UAF 与攀爬时钟**：`UafInstance::begin_simulation_frame(alpha, reset)` 在关节空间以 $\alpha$ 插值最近两个固定步端点后再执行 FK；攀爬采样时间对齐至 $t_{\text{interp}} = \operatorname{clamp}(t_{\text{mode}} - \Delta t_{\text{fixed}}(1 - \alpha), 0, T_{\text{path}})$；
   - **骨骼挂件（`attach_sockets`）**：同时写入权威世界变换，并将父体权威旋转到展示旋转的差值 $\Delta\mathbf{q} = \mathbf{q}_{\text{disp}} \mathbf{q}_{\text{auth}}^{-1}$ 施加到挂件相对偏移 $\mathbf{p}_{\text{child,disp}} = \mathbf{p}_{\text{parent,disp}} + \Delta\mathbf{q}\,\mathbf{o}_{\text{rel}}$，消除高速运动中手持武器相对手掌的半帧漂移。

---

## 4. 单帧确定性拓扑序与双帧同步时序

### 4.1 单帧 25 节点世界图中物理、移动与动画的确定性顺序

```mermaid
flowchart LR
    PR["PhysicsReceive (收割 Frame N-1 异步结果)"] --> PF["PhysicsFeedback (collect_impacts + QueryWorld::sync_dynamics)"]
    PR --> PW["PhysicsWriteback (权威写回 + display_pose(alpha))"]
    PF --> PB["... -> PhysicsBindings (刚体/关节/FastGeo 增量)"]
    PW --> PB
    PB --> SQ["SceneQuery (段 1 同步 -> 签发 QueryStamp N)"]
    SQ --> MV["NpcMover (60 Hz 固定步: Driver::propose -> sweep_and_slide -> Driver::resolve)"]
    MV --> CQ["CharacterQueries (段 2 增量同步角色胶囊/滑铲)"]
    CQ --> EA["EvaluateAnimation (PrePhysics 模块事件 + 并行 UAF 求值)"]
    EA --> PP["PhysicalPose (稳定槽发布 + prepare_targets 记录 R_N 提交骨目标/马达)"]
    PP --> BQ["BoneQueries (段 3 增量同步运动学骨碰撞体)"]
    BQ --> PSim["PhysicsSimulation (投递 Frame N 给 PhysicsThread; SingleStep 同步等待)"]
    PSim --> PostA["AnimationPostPhysics (按 R_{N-1} 或 R_N 根补偿 blend_physics + Published 历史 + PostPhysics 模块)"]
    PostA --> BS["BoneSockets (挂件权威与展示同步对齐)"]
```

### 4.2 异步帧（常规模式）vs 同步栅栏帧（`TimeMode::SingleStep`）交互时序

```mermaid
sequenceDiagram
    participant GT as GameThread (Frame N)
    participant QW as QueryWorld (QueryStamp N)
    participant UAF as UAF & PhysicalPose
    participant PT as PhysicsThread (RapierBackend)

    GT->>PT: "collect_previous_output() 收割 Frame N-1 (PhysicsStamp N-1)"
    PT-->>GT: "PhysicsOutputBuffer(N-1)"
    GT->>QW: "sync_dynamics(N-1) + sync_inputs(N) [段 0 & 段 1]"
    Note over GT,QW: "NpcMover 并发查询 QueryStamp(N) 并通过 Driver 双向步进 UAF"
    GT->>QW: "sync_query_edits() [段 2: CharacterQueries]"
    GT->>UAF: "EvaluateAnimation -> PhysicalPose::prepare_targets (记录 R_N, R_prev = R_{N-1})"
    GT->>QW: "sync_query_edits() [段 3: BoneQueries]"
    GT->>PT: "submit_step(Frame N)"
    alt "常规异步帧 (Interactive / Benchmark / Offline)"
        Note over PT: "后台并行求解 Frame N"
        GT->>UAF: "blend_physics(sync_step = false -> 用 R_{N-1} 转换 Frame N-1 物理骨)"
    else "调试单步帧 (TimeMode::SingleStep)"
        PT-->>GT: "立即阻塞回读 Frame N 并写回 World (single_step_consumed = true)"
        GT->>UAF: "blend_physics(sync_step = true -> 用 R_N 转换当帧物理骨, alpha = 1.0)"
    end
    GT->>GT: "BoneSockets -> ExtractSnapshot (所有通道统一对齐展示 alpha)"
```

---

## 5. 跨模块交互契约与 CI 依赖边界

| 同步边界 | 强制不变量 | 违背时的防护机制 |
| :--- | :--- | :--- |
| **`SceneQueries` 读写互斥** | 所有并行控制器与 UAF 工作线程必须完全退出后才允许编辑 `QueryWorld` | `SceneQueries::writer()` 通过 `Arc::get_mut` 运行时强校验引用计数为 1 |
| **展示插值不污染权威仿真** | 渲染展示插值仅写入瞬态表 `extraction_cache.display`，严禁回写 `World` 或 `QueryWorld` 权威位姿 | `writeback_physics` 与 `move_agents` 分别独立写入权威变换与 `display` 覆写表 |
| **物理骨骼不反向覆写根节点** | `PhysicalPose` 仅修改 `frame.skins` 展示调色板，不写回 `MoverSyncState` 或 UAF 源 `palette` | 仅在 `PostPhysics` 对副本 `palette` 混合并独立缓存于 `PhysicalPose::previous` |
| **零循环依赖解耦** | `engine-uaf` 零依赖 `engine-mover` / `engine-physics`；`engine-world` 零依赖全部执行器 | [`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) CI 静态元数据守卫 |

---

## 6. 验证命令

```powershell
# 验证同步物理撞击过滤、SingleStep 栅栏、Mover-UAF 固定步桥接与检查点回滚
cargo test -p engine-runtime --lib physics
cargo test -p engine-runtime --lib movement::animation::tests
cargo test -p engine-runtime --lib runtime::tests

# 验证异步物理线程、多子步平台同步查询与运动学关节锚点投影
cargo test -p engine-physics

# 验证端到端 Mover + QueryWorld + UAF 攀爬与固定步回滚
cargo test -p engine-uaf --test traversal

# 验证全工作空间 CI 模块依赖边界
cargo test -p engine-runtime --test module_boundaries
```
