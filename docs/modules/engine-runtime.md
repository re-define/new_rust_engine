# `engine-runtime` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`engine-runtime` 是 `NewRustEngine` 位于 **编排与集成层（Orchestration Layer）** 的中枢 crate。它是全引擎中唯一同时汇总底层基础服务（`engine-core` / `engine-jobs` / `engine-assets`）、仿真执行器（`engine-world` / `engine-physics` / `engine-mover` / `engine-uaf`）以及八大渲染功能包（`engine-render-core` + `engine-rhi-vulkan` + `render-geometry` / `render-material` / `render-shadow` / `render-lighting` / `render-denoise` / `render-effects` / `render-post`）的装配中枢，向上为场景包（`scene-*`）与应用宿主（`citadel-studio`）暴露统一、线程隔离且确定性的运行时契约。

其核心职责划分为六大支柱：

1. **三线程 + 辅助线程池帧流水线编排**：以主游戏线程（GT）、独立渲染线程（RT：`RenderThread`）、专用 RHI 提交线程（RHI：`RhiThread`）、异步物理求解线程（`PhysicsThread`）与异步 I/O 池（`IoPool`），外加两个互不交叉窃取的工作线程池（`engine-game-worker` 与 `engine-render-worker`），实现 $GT(N+1) \parallel RT(N) \parallel RHI(N) \parallel GPU(N-1)$ 与物理异步求解的零阻塞重叠执行。
2. **固定步长时钟与因果时间契约**：驱动 60 Hz 固定步长仿真（`EngineClock` / `StepPlan`），分离同步查询时间戳（`QueryStamp`）与异步物理完成时间戳（`PhysicsStamp`），并为展示变换与骨骼动画提供无抖动插值因子 $\alpha$。
3. **声明式世界执行图（`WorldSystemGraph`）**：将 25 个内置引擎任务/ECS 阶段及任意场景自定义系统、UE6 风格 `UafModule` 事件节点统一编译为拓扑依赖波次（Wave），具备自适应并行准入控制（`WaveCost`）与声明序确定性提交。
4. **四级活动集、远距降频与物理骨骼混合**：通过稀疏睡眠网格 + 250 桶 MassLOD 调度管理 `active / reduced / background / dormant` 四级人群状态；结合屏幕投影高度双滞回阈值实现 `Full / 30 Hz / 15 Hz` 远距动画降频、需求驱动骨骼 LOD（`RigConsumers`）及无拖拽异步物理骨骼混合（`PhysicalPose`）。
5. **增量渲染快照提取与稳定调色板复用**：以 `PosePublication` 在回收缓冲上保持静止/休眠角色的零拷贝槽位复用，结合相机世界平移补偿计算精确未抖动历史视图投影矩阵，确保 TAA/运动向量历史严密对齐。
6. **场景包装配与遥测闭环**：提供 `SceneRegistry<S>` / `ScenePackage<S>` / `SceneBuilder` 完成场景清单校验、`.wcell` + `static.rpack` 烘焙与加载，提供无过冲 Hermite 巡游与阻尼自由飞行的 `CameraController` / `SceneControls`，并通过 `UiBridge` 无锁消费编辑器指令并发布只读遥测快照。

---

## 2. 代码架构与真实文件布局

> **精简说明**：当前重构后的 `engine-runtime` 已将业务驱动型旋转器与重生策略完全剥离至具体场景包内部（旧版 `RotationMotor` 与 `RespawnPolicy` 已从运行时移除），确保运行时内核只保留通用、正交的机制原语。

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../crates/engine-runtime/Cargo.toml) | 依赖清单 | 汇总全部 `engine-*` 与 `render-*` 包（`engine-telemetry` 启用 `bridge` 特性） |
| [src/lib.rs](../../crates/engine-runtime/src/lib.rs) | 公共门面重导出 | 导出 `EngineRuntime`、`RenderThread`、`WorldSystemGraph`、`SceneControls`、`BoneCollider`、`AgentActivity`、`AgentPolicy` 等 |
| [src/runtime.rs](../../crates/engine-runtime/src/runtime.rs) | `EngineRuntime`、`step_frame`、`prepare_surface` | 运行时顶层状态机、设备/重建会话初始化、双线程池构建、单帧编排入口 |
| [src/runtime/types.rs](../../crates/engine-runtime/src/runtime/types.rs) | `EngineConfig`、`NpcAgent`、`AgentController`、`AgentCheckpoint`、`AgentBehavior`、`NpcMoverSystem`、`pose_interval`、`FrameTimings`、`FrameOutcome`、`PreparedSurface` | 核心数据结构、远距姿态降频滞回函数、动静分离并行移动分发器 |
| [src/runtime/frame.rs](../../crates/engine-runtime/src/runtime/frame.rs) | `Frame`、`stream_world`、`migrate`、`extract_render_snapshot` | 单帧暂态上下文、视点前瞻流式加载、层级传播迁移、渲染快照与历史矩阵提取 |
| [src/runtime/graph.rs](../../crates/engine-runtime/src/runtime/graph.rs) | `WorldSystemGraph`、`WaveCost`、`add_uaf_module_event`、`run_world`、`describe` | 声明式世界 DAG 调度、并行波次合并、自适应并行准入控制与图快照导出 |
| [src/runtime/graph/builtin.rs](../../crates/engine-runtime/src/runtime/graph/builtin.rs) | `WorldSystemGraph::default()` | 注册 25 个内置引擎与 ECS 阶段节点及其硬依赖边 |
| [src/runtime/physics.rs](../../crates/engine-runtime/src/runtime/physics.rs) | `SceneQueries`、`PhysicsFeedback`、`QueryCursor`、`collect_impacts`、`receive_physics`、`sync_queries`、`submit_physics` | 物理异步回读、骨碰撞来袭冲量过滤、同步查询树三段增量更新与 `SingleStep` 同步栅栏 |
| [src/runtime/movement.rs](../../crates/engine-runtime/src/runtime/movement.rs) | `ControllerJob`、`refresh_agents`、`move_agents` | 活动集刷新、玩家/AI 移动步进、展示插值覆盖写入与运动参数打包 |
| [src/runtime/movement/animation.rs](../../crates/engine-runtime/src/runtime/movement/animation.rs) | `AgentGraphStep`、`FixedJob`、`Driver` | 固定步长 `StepGraph` 桥接器：在 Mover 碰撞求解前后双向驱动 UAF 根运动与状态解析 |
| [src/runtime/animation.rs](../../crates/engine-runtime/src/runtime/animation.rs) | `RigCache`、`set_gait`、`evaluate_animation`、`publish_poses`、`finalize_post_physics_animation`、`attach_sockets` | UAF 骨骼评估、风动植被双帧调色板、Pre/PostPhysics 模块事件、骨骼挂点更新 |
| [src/runtime/animation/demand.rs](../../crates/engine-runtime/src/runtime/animation/demand.rs) | `RigConsumers`、`influences` | 收集全场景蒙皮网格、骨骼挂点与骨碰撞体需求，动态裁剪非必需骨骼以实现 Skeletal LOD |
| [src/runtime/animation/publication.rs](../../crates/engine-runtime/src/runtime/animation/publication.rs) | `PosePublication`、`PosePublicationStats`、`prepare_palettes` | 稳定调色板槽位布局、双代回收缓冲验证、休眠姿态零拷贝复用与运动向量历史切片维护 |
| [src/runtime/inspection.rs](../../crates/engine-runtime/src/runtime/inspection.rs) | `drain_ui_commands_with`、`publish_telemetry` | 无锁消费 `UiCommand`、Look-Dev 环境覆盖映射、120 帧时间轴采样与 Chunk 检视快照生成 |
| [src/render_thread.rs](../../crates/engine-runtime/src/render_thread.rs) | `RenderThread`、`RenderWorker`、`RenderThreadMetrics` | 专用渲染线程、`bounded(1)` 背压队列、Wait-Free `AtomicU64` 交换链缩放与按帧槽位等待 |
| [src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) | `default_render_systems` | 依生产者/消费者契约组装全部 8 个渲染特征包构成内置 `RenderSystemGraph` |
| [src/simulation.rs](../../crates/engine-runtime/src/simulation.rs) | `AgentPolicy`、`AgentActivity`、`AgentPart`、`NpcAgent::install/enqueue` | 代理生命周期安装、附属组件回收策略与最大姿态频率策略 |
| [src/simulation/agents.rs](../../crates/engine-runtime/src/simulation/agents.rs) | `AgentSets`、`AgentCounts` | 稀疏睡眠空间索引、多仿真原点滞回唤醒与 250 桶 MassLOD 错峰背景更新 |
| [src/simulation/bodies.rs](../../crates/engine-runtime/src/simulation/bodies.rs) | `BodyBindings`、`BodyRecipe`、`sync_fast_geo` | 刚体/代理/关节约束/零实体 `FastGeoPage` 静态碰撞体的增量同步与休眠速度冻结恢复 |
| [src/physical.rs](../../crates/engine-runtime/src/physical.rs) | `BoneCollider`、`PhysicalPose`、`safe_decompose`、`fill_topological_order` | 运动学骨目标与动态关节马达提交、1 帧异步求解根变换补偿及父子拓扑安全 Slerp 混合 |
| [src/scene.rs](../../crates/engine-runtime/src/scene.rs) | `SceneRegistry<S>`、`ScenePackage<S>`、`SceneBuilder`、`CellBatch` | 场景清单解析校验、源单元格去重安装、`static.rpack` + `.wcell` 离线烘焙与加载 |
| [src/scene/clock.rs](../../crates/engine-runtime/src/scene/clock.rs) | `SceneClock`、`CelestialFrame`、`AuditShot` | 场景昼夜时钟推进（与仿真同源 `FrameInput`）及天体光照资源发布 |
| [src/camera.rs](../../crates/engine-runtime/src/camera.rs) | `CameraPath`、`CameraController` | 保形三次 Hermite 镜头样条、指数解析阻尼自由飞行、模式切换平滑过渡与输入路由 |
| [src/controls.rs](../../crates/engine-runtime/src/controls.rs) | `PlayerInput`、`SceneControls` | 按键沿触发/长按位掩码、暂停期间短按保留与相机前向基准投影 |
| 单元测试与契约守卫 | [runtime/tests.rs](../../crates/engine-runtime/src/runtime/tests.rs)、[runtime/graph/tests.rs](../../crates/engine-runtime/src/runtime/graph/tests.rs)、[runtime/animation/demand/tests.rs](../../crates/engine-runtime/src/runtime/animation/demand/tests.rs)、[runtime/animation/publication/tests.rs](../../crates/engine-runtime/src/runtime/animation/publication/tests.rs)、[runtime/movement/animation/tests.rs](../../crates/engine-runtime/src/runtime/movement/animation/tests.rs)、[simulation/tests.rs](../../crates/engine-runtime/src/simulation/tests.rs)、[render_systems/tests.rs](../../crates/engine-runtime/src/render_systems/tests.rs)、[tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) | 覆盖检查点原子回滚、并行波次准入、骨骼裁剪、休眠槽位复用、四级滞回、渲染图校验与 CI 依赖边界 |

---

## 3. 核心算法原理与数学公式

### 3.1 三线程 + 辅助线程帧重叠与有界背压模型

`EngineRuntime` 与 `RenderThread`、`RhiThread`、`PhysicsThread`、`IoPool` 构成多级有界流水线。关键边界参数如下（见 `crates/engine-rhi-vulkan/src/device.rs` 与 `crates/engine-runtime/src/render_thread.rs`）：

- 并发在途帧槽数：$M = \text{MAX\_FRAMES\_IN\_FLIGHT} = 2$，帧槽索引 $s(N) = N \bmod M$。
- `GT -> RT` 请求通道与 `RT -> GT` 应答通道容量均为 `bounded(1)`；`RT -> RHI` 通道容量为 `MAX_FRAMES_IN_FLIGHT + 4 = 6`。
- 渲染线程中 `slot_in_flight_tl[s(N)]` 仅记录该槽位上一次异步提交（即帧 $N - M$）的 Vulkan Timeline Semaphore 目标值 $T_{N-M}$。执行帧 $N$ 时仅等待：

$$
\text{WaitSemaphore}\bigl(T_{N-M}\bigr), \quad M = 2
$$

而**绝不**等待正在 GPU 上执行的帧 $N-1$。与此同时，GT 在 `render_frame`（当 `readback_rgba == false && !config.capture_graph`）先通过 `collect_pending()` 回收帧 $N-1$ 的 `RenderThreadMetrics` 与 `SnapshotBuffers`（内存复用于帧 $N+1$），随后异步投递帧 $N$ 即刻返回。因此稳态下各线程满足四级重叠：

$$
\text{GT}(N+1) \;\parallel\; \text{RT}(N) \;\parallel\; \text{RHI}(N) \;\parallel\; \text{GPU}(N-1), \qquad \text{PhysicsThread}(\text{Frame } N) \;\parallel\; \text{GT}_{\text{post-submit}}(N) \cup \text{GT}_{\text{early}}(N+1)
$$

当处于离线回读模式（`readback_rgba == true`）时，RT 调用 `rhi.submit_and_wait(packet)` 并同步清零 `slot_in_flight_tl[s(N)]`，GT 立即调用 `collect_pending()` 拿到确定性 RGBA8 与可见性缓冲区。此外，`EngineRuntime` 显式分离两个 `WorkerPool`：
- `engine-game-worker`：线程数 $W_{\text{game}} = \text{clamp}(\text{available\_parallelism}, 2, 8)$，负责角色控制器、UAF 姿态评估与场景系统波次；
- `engine-render-worker`：线程数 $W_{\text{render}} = \text{clamp}(W_{\text{game}}, 2, 6)$，专供 `WorkerCommandPools` 录制二级命令缓冲。

物理隔离工作池从根本上杜绝了 $GT(N+1)$ 的 UAF 任务窃取到 $RT(N)$ 的 Vulkan CommandPool 槽位。

### 3.2 固定步长时钟推进与展示插值因子 $\alpha$

`EngineClock`（`crates/engine-core/src/time.rs`）以 $f_{\text{fix}} = \text{FIXED\_HZ} = 60\text{ Hz}$（$\Delta t_{\text{fix}} = \frac{1}{60}\text{ s}$）为唯一仿真时间基准。对实时交互输入 `FrameInput::interactive(real_s, scale)`，先执行防死亡螺旋上限裁剪（$L_{\text{rt}} = 0.05\text{ s}$，最多单帧 3 步）：

$$
\Delta t_{\text{game}} = \min\bigl(\max(\Delta t_{\text{real}}, 0) \cdot \text{scale},\; 0.05\bigr), \qquad \Delta t_{\text{dropped}} = \Delta t_{\text{real}} \cdot \text{scale} - \Delta t_{\text{game}}
$$

在双精度 `f64` 下累计步长分数 $r_k \in [0, 1)$，并引入 $\epsilon = 10^{-12}$ 边界对齐以保证诸如 144 Hz 下 144 帧恰好严格完成 60 步：

$$
\tau_N = r_{N-1} + \Delta t_{\text{game}} \cdot f_{\text{fix}}, \qquad c_N = \left\lfloor \tau_N + 10^{-12} \right\rfloor, \qquad r_N = \max\bigl(\tau_N - c_N,\; 0\bigr)
$$

$$
k_{\text{last}}(N) = k_{\text{last}}(N-1) + c_N, \qquad t_{\text{end}}(N) = \frac{k_{\text{last}}(N) + r_N}{f_{\text{fix}}}
$$

展示插值因子 $\alpha_N$ 在单步调试模式（`TimeMode::SingleStep`）或刚结束单步后的零步恢复帧保持为 $1.0$，防止视觉位置回跳：

$$
\alpha_N = \begin{cases} 1.0, & \text{mode} = \text{SingleStep} \;\lor\; \bigl(c_N = 0 \land \alpha_{N-1} = 1.0\bigr) \\ r_N, & \text{其他情况} \end{cases}
$$

对于启用 `MoverComponent` 的角色，展示位姿由上一固定步与当前固定步权威位姿 $(\mathbf{p}_{k-1}, \mathbf{q}_{k-1})$、$(\mathbf{p}_k, \mathbf{q}_k)$ 经线性/球面线性插值写入瞬态覆写表 `extraction_cache.display`（绝不污染权威仿真坐标）：

$$
\mathbf{p}_{\text{disp}} = (1 - \alpha_N)\mathbf{p}_{k-1} + \alpha_N \mathbf{p}_k, \qquad \mathbf{q}_{\text{disp}} = \operatorname{Slerp}\bigl(\mathbf{q}_{k-1}, \mathbf{q}_k, \alpha_N\bigr)
$$

攀爬/跨越（Traversal）动画时钟亦同步回溯对齐至同一展示时刻：当 $t_{\text{mode}} \ge \Delta t_{\text{fix}}$ 时，

$$
t_{\text{interp}} = \operatorname{clamp}\!\Bigl(t_{\text{mode}} - \Delta t_{\text{fix}}\bigl(1 - \operatorname{clamp}(\alpha_N, 0, 1)\bigr),\; 0,\; T_{\text{path}}\Bigr)
$$

### 3.3 `WorldSystemGraph` 依赖编排与自适应波次准入（`WaveCost`）

`WorldSystemGraph` 将所有引擎内置任务、ECS `Phase` 屏障、场景自定义 `SceneJob` 及 `UafModule` 事件节点统一建模为有向无环图 $G = (V, E)$。所有场景系统自动受限于约束边 `PhysicsReceive -> S -> ExtractSnapshot`；无读写声明的节点及引擎任务作为硬栅栏（Fence），其余声明了逻辑 `reads` / `writes` 的连续场景系统按最早合法波次分配层号：

$$
\text{wave}(i) = \max\Bigl(\text{fence\_floor},\; \max_{p \in \text{Pred}(i)} \bigl(\text{wave}(p) + 1\bigr)\Bigr)
$$

同一波次内多个独立 `SceneJob` 共享只读 `&World` 并发记录各自的 `Commands`，完成后**严格按声明序**串行 `commands.apply(world)` 以保证跨核数完全确定性。

为避免极轻量波次派发线程池反而引入调度开销，`WaveCost` 对每个多任务波次在线估计并行收益与调度损耗。设波次内第 $j$ 个任务耗时 $t_j$，总工作量 $T_{\text{tot}} = \sum_j t_j$，最长任务 $T_{\max} = \max_j t_j$，工作线程槽数 $S$，理论最小并行跨度（Span）与可节省时间（Gain）为：

$$
T_{\text{span}} = \max\!\left(T_{\max},\; \frac{T_{\text{tot}}}{\max(S, 1)}\right), \qquad g = \max\bigl(T_{\text{tot}} - T_{\text{span}},\; 0\bigr)
$$

采用指数移动平均更新 $\hat{g}$ 与实测并行额外开销 $\hat{o}$（其中 $o = \max(T_{\text{wall}} - T_{\text{span}}, 0)$，并在 $o < \hat{o}$ 时快速下修以迅速从线程冷启动毛刺恢复）：

$$
\hat{g}_n = 0.75\,\hat{g}_{n-1} + 0.25\,g_n, \qquad \hat{o}_n = \begin{cases} o_n, & n = 0 \lor o_n < \hat{o}_{n-1} \\ 0.75\,\hat{o}_{n-1} + 0.25\,o_n, & \text{其他情况} \end{cases}
$$

仅当 $S \ge 2$ 且满足前 3 次预热采样、每 64 帧周期重采样，或滞回准入不等式时才派发到 `WorkerPool`：

$$
\hat{g} > m \cdot \hat{o}, \qquad m = \begin{cases} 0.8, & \text{上一帧为并行（防抖保持）} \\ 1.2, & \text{上一帧为内联（提高再进入门槛）} \end{cases}
$$

### 3.4 四级活动集合、滞回进出半径与 250 桶 MassLOD 调度

每个代理的 4 个仿真子域 $\mathcal{D} = \{\text{physics}, \text{animation}, \text{mover}, \text{ai}\}$ 均绑定独立的 `ActivationBand` 进出半径 $(R_{\text{enter}}^{(d)}, R_{\text{exit}}^{(d)})$（默认回退为 $R_{\text{enter}} = R_{\text{active}}$、$R_{\text{exit}} = R_{\text{active}} + R_{\text{hyst}}$，外环背景 AI 半径为 $R_{\text{bg}}$）。给定多仿真原点集合 $\mathcal{O} = \{\mathbf{o}_0, \mathbf{o}_1, \dots\}$ 与代理水平距离平方 $d_{\parallel}^2(\mathbf{p}, \mathbf{o}) = (p_x - o_x)^2 + (p_z - o_z)^2$，单域激活判定采用滞回开关：

$$
a_d(N) = \exists\,\mathbf{o} \in \mathcal{O} \;\text{s.t.}\; d_{\parallel}^2(\mathbf{p}, \mathbf{o}) \le \begin{cases} \bigl(R_{\text{exit}}^{(d)}\bigr)^2, & a_d(N-1) = 1 \\ \bigl(R_{\text{enter}}^{(d)}\bigr)^2, & a_d(N-1) = 0 \end{cases}
$$

结合远距姿态降频，全场景代理实时划分为四级活动集合（统计输出于 `AgentCounts`）：

| 活动层级 | 判定条件 | 执行开销与行为 |
| :--- | :--- | :--- |
| **`active`（Full）** | $\exists\,d \in \mathcal{D},\; a_d = 1$ 且姿态降频间隔 `interval == 0` | 全速运行对应激活子域（Mover 60 Hz、UAF 全帧评估、Rapier 物理体活跃） |
| **`reduced`** | 已激活且 `pose_interval > 0`（从 `active` 扣减计入 `reduced`） | Mover 正常推进，但 UAF 骨骼按 30 Hz 或 15 Hz 降频评估与插值复用 |
| **`background`** | $\forall d,\; a_d = 0$ 但 $\exists\,\mathbf{o} \in \mathcal{O},\; d_{\parallel}^2(\mathbf{p}, \mathbf{o}) \le R_{\text{bg}}^2$ | 不进入物理求解与移动器；由 250 桶 `LodBucketScheduler`（最慢间隔封顶 0.25 s、$\pm 10\%$ 错峰抖动，单实体时退化为 4 Hz 累加器）调用只读 `behavior.background()` |
| **`dormant`** | 超出 $R_{\text{bg}}$ 或 `AgentPolicy.enabled == false` | 零每帧 ECS 遍历，仅驻留于稀疏睡眠哈希网格 `BTreeMap<z, BTreeMap<x, BTreeSet<slot>>>`，仅当原点跨越邻近单元格边界时才做唤醒筛选 |

### 3.5 远距姿态降频滞回与需求驱动骨骼 LOD

在 `move_agents` 中，首先以相机垂直视场角 $\theta_{\text{fov}}$、视口像素高度 $H$ 与角色到相机的欧氏距离 $D = \max(\|\mathbf{p} - \mathbf{c}\|_2, 0.1)$ 计算单位高度的屏幕投影像素尺度：

$$
h_{\text{proj}} = \frac{H}{\tan(\theta_{\text{fov}} / 2) \cdot D}
$$

随后 `pose_interval(h_proj, critical, prev_interval)` 采用双滞回阈值确定基础姿态更新间隔 $\Delta t_{\text{base}}$，彻底消除角色在像素阈值边界徘徊时的单帧频闪：

$$
\theta_{\text{full}} = \begin{cases} 42.0\text{ px}, & \Delta t_{\text{prev}} = 0 \\ 48.0\text{ px}, & \Delta t_{\text{prev}} > 0 \end{cases}, \qquad
\theta_{\text{mid}} = \begin{cases} 16.0\text{ px}, & \Delta t_{\text{prev}} \le \frac{1}{30} + 10^{-4} \\ 20.0\text{ px}, & \Delta t_{\text{prev}} > \frac{1}{30} + 10^{-4} \end{cases}
$$

$$
\Delta t_{\text{base}} = \begin{cases} 0\text{ s}\;(\text{Full Rate}), & \text{critical} = \text{true} \;\lor\; h_{\text{proj}} > \theta_{\text{full}} \\ \frac{1}{30}\text{ s}\;(30\text{ Hz}), & \theta_{\text{mid}} < h_{\text{proj}} \le \theta_{\text{full}} \\ \frac{1}{15}\text{ s}\;(15\text{ Hz}), & h_{\text{proj}} \le \theta_{\text{mid}} \end{cases}
$$

若角色附带 `AgentPolicy.max_pose_hz > 0`（且非关键态），则最终间隔进一步下界钳制为 $\Delta t_{\text{pose}} = \max\!\left(\Delta t_{\text{base}},\; \frac{1}{\operatorname{clamp}(f_{\max}, 1, 240)}\right)$。当满足任意关键状态 `critical`（固定步长图模拟、被编辑器选中、存在 Warp 目标、离地/空中、滑铲、根运动驱动、冲刺或遭受冲量 `impact_now > 2.0`）时，立即强制 $\Delta t_{\text{pose}} = 0$ 瞬时唤醒至全帧率。

在骨骼空间维度上，`RigConsumers` 遍历共享同一 `SkeletonAsset` 的全部网格（含阴影/光追可见网格）蒙皮权重非零关节集 $\mathcal{J}_{\text{mesh}}$ 与 `BoneSocketAttachment` 挂点关节集 $\mathcal{J}_{\text{socket}}$，将其祖先闭包提交给 `SkeletonBankBinding::set_required_joints`，使得无额外约束的骨骼跳过 FK 求解（统计为 `PosePublicationStats::{solved_joints, total_joints}`）。仅对带有 `BoneCollider` 或 `AssemblyComponent` 的特定实体（`full_skeleton_actors`）保留全骨架求值，不影响同骨架兄弟实体的裁剪收益。

### 3.6 物理查询同步化 vs 物理模拟异步解耦的因果时间戳与骨骼物理混合

引擎严格区分两套因果时间戳（定义于 `engine-core/src/time.rs`，由 `runtime/physics.rs` 发布）：

1. **同步查询戳 `QueryStamp { frame_id: N, steps: StepPlan(N) }`**：游戏线程自有本地 `QueryWorld`（`SceneQueries`）。在每帧内经三次增量同步——`SceneQuery`（`sync_inputs` 吸收刚体增删与初始位姿）、`CharacterQueries`（`sync_query_edits` 增量同步角色胶囊移动/传送/滑铲形变）、`BoneQueries`（增量同步运动学骨碰撞体位姿）——均通过 `QueryCursor` 切片仅同步新增区间，保证角色移动、扫掠检测与动画感知永远读到**当前帧 $N$ 零延迟的权威碰撞世界**。
2. **异步求解戳 `PhysicsStamp { submission_frame: N-1, steps: StepPlan(N-1) }`**：重负载的 Rapier 动力学/碰撞/约束求解在独立 `PhysicsThread` 上于帧 $N-1$ 的 `PhysicsSimulation` 节点提交，与帧 $N-1$ 后半段和帧 $N$ 前半段并行运行，在帧 $N$ 首个节点 `PhysicsReceive` 回收（`SingleStep` 调试模式下则退化为同步栅栏并在当帧立即写回，同时设置 `single_step_consumed = true` 防止下一帧重放接触事件）。

对于挂接 `BoneCollider` 的物理骨骼，`PhysicalPose` 解决了异步 1 帧管线在角色高速转身时的旋转拖影难题：
- **PrePhysics（`prepare_targets`）**：记录当前帧提交的角色根变换 $\mathcal{R}_N = (\mathbf{o}_N, \mathbf{q}_N, \mathbf{s}_N)$ 并将上一帧提交的根变换移入 $\mathcal{R}_{N-1}$；利用预计算绑定矩阵避免逐帧求逆，直接计算源模型空间骨骼矩阵 $\mathbf{M}^{\text{src}}_i = \mathbf{S}_i \mathbf{B}_i$；对运动学骨提交世界目标，对动态子骨提交规范化半球（$w \ge 0$）相对关节马达目标 $\mathbf{q}_{\text{rel}} = \operatorname{canon}(\mathbf{q}_{p}^{-1}\mathbf{q}_i)$。
- **PostPhysics（`blend_physics`）**：按预计算父先于子拓扑序重建展示层级 $\mathbf{M}^{\text{out}}_i = \mathbf{M}^{\text{disp}}_{p(i)} (\mathbf{M}^{\text{src}}_{p(i)})^{-1} \mathbf{M}^{\text{src}}_i$。取对应物理帧根变换 $\mathcal{R}_{\text{phys}}$（同步单步取 $\mathcal{R}_N$，正常异步帧取 $\mathcal{R}_{N-1}$），将动力学刚体世界位姿 $(\mathbf{p}_w, \mathbf{q}_w)$ 精确还原至角色局部空间：

$$
\mathbf{p}_{\text{loc}} = \frac{\mathbf{q}_{\text{phys}}^{-1} \bigl(\mathbf{p}_w - \mathbf{o}_{\text{phys}}\bigr)}{\mathbf{s}_{\text{phys}}}, \qquad
\mathbf{q}_{\text{loc}} = \operatorname{align}\!\Bigl(\mathbf{r}_i,\; \operatorname{normalize}\bigl(\mathbf{q}_{\text{phys}}^{-1}\mathbf{q}_w\bigr)\Bigr)
$$

结合足部/接触锁定权重 $w_{\text{lock}} \in [0, 1]$，计算最终混合权重 $w_{\text{eff}} = \operatorname{clamp}(w_{\text{bind}}, 0, 1)(1 - w_{\text{lock}})$：对铰接子骨仅执行旋转球面插值 $\operatorname{Slerp}(\mathbf{r}_i, \mathbf{q}_{\text{loc}}, w_{\text{eff}})$ 保持父节点枢轴绝不脱节；对自由动态骨同时执行位置 $\operatorname{Lerp}(\mathbf{p}_i, \mathbf{p}_{\text{loc}}, w_{\text{eff}})$，最后右乘逆绑定矩阵 $\mathbf{S}'_i = \mathbf{M}^{\text{disp}}_i \mathbf{B}_i^{-1}$。

碰撞来袭冲量过滤（`collect_impacts`）设定最小闭合速度阈值 $v_{\min} = 1.0\text{ m/s}$，要求单次接触满足 $J > 0 \land v_a + v_b \ge v_{\min}$ 且来袭方自身法向速度 $v_{\text{in}} \ge v_{\min}$，并自动排除同一角色自碰撞及当前脚下支撑物（`mover.state.support`），防止重力静压误触发受击反应。

### 3.7 增量快照提取、稳定调色板复用与运动向量历史对齐

1. **稳定调色板布局与零拷贝复用（`PosePublication`）**：`frame.skins` 缓冲前部固定存放风动植被当前/上一帧双调色板，后部为每个角色分配稳定切片 `Slot(start, count)`。当从 `RenderThread` 回收的 `SnapshotBuffers` 满足来源帧在最近两代合法帧 `frames: [Option<u64>; 2]` 内且容量充足时，仅对本帧活跃角色覆盖写入其槽位并追加其上一帧展示调色板至尾部历史区；对保持休眠的角色完全不发生内存拷贝（直接复用回收缓冲中残留数据，`stats.reused`），且使其 `previous` 切片直接指向 `current` 槽位（零运动向量）。当出现活跃集退回休眠时，仅针对刚停更的差集角色做单次 `restore`。
2. **相机相对世界坐标（Camera-Relative）历史视图投影矩阵对齐**：在 `extract_render_snapshot` 中，为彻底消除大世界坐标下的 `f32` 抖动，渲染器在以当前帧相机世界坐标 $\mathbf{c}_N$ 为原点的局部坐标系中计算顶点运动向量。未抖动当前视图投影矩阵为 $\mathbf{V}_N\mathbf{P}_N^{\text{unjit}}$；当未发生镜头切换（`!time.resets_history()`）时，将上一帧保存的未抖动矩阵 $\mathbf{M}_{\text{prev}} = \mathbf{V}_{N-1}\mathbf{P}_{N-1}^{\text{unjit}}$ 沿双精度相机位移差 $\Delta\mathbf{c} = (\mathbf{c}_N - \mathbf{c}_{N-1})_{\text{f32}}$ 平移至当前帧局部原点：

$$
\mathbf{M}_{\text{vp}}^{\text{prev}} = \begin{cases} \mathbf{P}_N^{\text{unjit}}\mathbf{V}_N, & \text{resets\_history()} = \text{true} \\ \mathbf{M}_{\text{prev}} \cdot \mathbf{T}(\Delta\mathbf{c}), & \text{其他情况} \end{cases}
$$

其中 $\mathbf{T}(\Delta\mathbf{c})$ 为平移矩阵。该变换在 `f64` 中先相减后降精度至 `f32`，使静止几何体在任意远距世界坐标下都能产生精确到亚像素级的零重投影误差。

### 3.8 视点流式前瞻与相机轨迹/阻尼解析积分

1. **流式视点前瞻（`stream_world`）**：当帧连续且帧间相机位移 $\|\Delta\mathbf{c}\|_2 < L_{\text{chunk}}$ 时，沿速度方向按配置前瞻时间 $T_{\text{look}}$ 预测加载点并限幅：

$$
\mathbf{p}_{\text{pred}} = \mathbf{c}_N + \operatorname{clamp\_len}\!\left(\Delta\mathbf{c} \cdot \frac{T_{\text{look}}}{\max(\Delta t_{\text{view}}, 0.001)},\; R_{\text{pred\_max}}\right)
$$

2. **保形三次 Hermite 巡游样条（`CameraPath::sample`）**：在非均匀关键帧区间 $[t_1, t_2]$（跨度 $h_1 = t_2 - t_1$，归一化参数 $u = (t - t_1)/h_1$，互补 $v = 1 - u$）上，分别对眼点三分量、最短角差展开后的偏航角（`wrap(yaw)`）、俯仰角与焦距独立插值。节点切线采用 Fritsch-Carlson 加权调和均值，遇转折点（$\Delta_0 \Delta_1 \le 0$）自动归零，彻底消除穿墙过冲：

$$
m = \begin{cases} 0, & h_0 \le 0 \lor h_1 \le 0 \lor \Delta_0 \Delta_1 \le 0 \\ \dfrac{w_0 + w_1}{\dfrac{w_0 h_0}{\Delta_0} + \dfrac{w_1 h_1}{\Delta_1}}, & \text{其他，其中 } w_0 = 2h_1 + h_0,\; w_1 = h_1 + 2h_0 \end{cases}
$$

$$
p(u) = b + (c - b)\bigl(3u^2 - 2u^3\bigr) + h_1\,u\,v\bigl(v\,m_{\text{start}} - u\,m_{\text{end}}\bigr)
$$

开放路径巡游使用三角波相位折返 $s(\phi) = 1 - |\phi - 1|$（$\phi \in [0, 2)$），从自由视角回归巡游时执行 $0.65\text{ s}$ Smoothstep 混合。
3. **帧率无关自由相机指数阻尼解析解（`CameraController::step`）**：求解一阶线性微分方程 $\frac{d\mathbf{v}}{dt} = \frac{\mathbf{v}_{\text{des}} - \mathbf{v}}{\tau}$（加速 $\tau = 0.075\text{ s}$，刹车 $\tau = 0.038\text{ s}$）及其精确位置积分，令 $e = e^{-\Delta t / \tau}$、$\boldsymbol{\delta} = \mathbf{v}_0 - \mathbf{v}_{\text{des}}$：

$$
\mathbf{p}(t + \Delta t) = \mathbf{p}(t) + \mathbf{v}_{\text{des}}\,\Delta t + \boldsymbol{\delta}\,\tau(1 - e), \qquad
\mathbf{v}(t + \Delta t) = \mathbf{v}_{\text{des}} + \boldsymbol{\delta}\,e
$$

该解析解在 30 Hz 与 144 Hz 下给出位移误差 $< 10^{-5}\text{ m}$ 的完全帧率无关手感。

---

## 4. 运行时逻辑与执行流程

### 4.1 `WorldSystemGraph` 单帧 25 节点执行管线

```mermaid
flowchart TD
    PR["PhysicsReceive (回读 Frame N-1 求解)"] --> PF["PhysicsFeedback (收集来袭冲量 & 同步动态体到 QueryWorld)"]
    PR --> PW["PhysicsWriteback (写入动态刚体变换与展示覆盖)"]
    PF --> PP["PostPhysics (ECS Phase)"]
    PW --> PP
    PP --> PreS["PreStreaming (ECS Phase)"]
    PreS --> WS["WorldStreaming (视点前瞻与块流式调度)"]
    WS --> SC["StreamingCommit (ECS Phase)"]
    SC --> AA["AgentActivity (四级滞回活动集 + 250 桶 MassLOD 背景更新)"]
    AA --> PreSim["PreSimulation (ECS Phase)"]
    PreSim --> FixSim["FixedSimulation (按 StepPlan 固定步迭代)"]
    FixSim --> PB["PhysicsBindings (增删刚体/代理/关节/FastGeo 静态体)"]
    PB --> SQ["SceneQuery (同步增量写入 QueryWorld, 签发 QueryStamp)"]
    SQ --> PreM["PreMovement (ECS Phase)"]
    PreM --> Mover["NpcMover (双轨并行控制器 + 60 Hz Mover + 降频滞回计算)"]
    Mover --> CQ["CharacterQueries (增量同步角色胶囊位姿与滑铲形变)"]
    CQ --> AnimP["Animation (ECS Phase)"]
    AnimP --> EvalA["EvaluateAnimation (RigConsumers 裁剪 + 植被风动 + 并行 UAF 评估)"]
    EvalA --> PhysP["PhysicalPose (稳定槽位发布 + 提交运动学骨目标与动态关节马达)"]
    PhysP --> BQ["BoneQueries (增量同步骨碰撞体至 QueryWorld)"]
    BQ --> PSim["PhysicsSimulation (异步投递 Frame N 给 PhysicsThread; SingleStep 则同步阻塞)"]
    PhysP --> PostA["AnimationPostPhysics (异步根补偿物理骨混合 + End/PostPhysics UAF 事件)"]
    PSim --> PostA
    PostA --> BS["BoneSockets (骨骼挂点变换 + 非骨骼层级传播)"]
    BS --> LT["LateTransform (ECS Phase, 含跟随相机更新)"]
    LT --> Mig["Migration (层级传播与跨块实体迁移)"]
    Mig --> RE["RenderExtraction (ECS Phase)"]
    PSim --> RE
    RE --> ES["ExtractSnapshot (相机相对历史 VP 对齐 + 生成不可变 RenderSnapshot)"]
    ES --> EF["EndFrame (ECS Phase)"]
    PSim -. "PhysicsOutput (Next Frame N+1)" .-> PR
```

### 4.2 多线程帧重叠与交互时序

```mermaid
sequenceDiagram
    participant UI as UI 主线程 (engine-ui / GPUI)
    participant GT as 游戏线程 (EngineRuntime)
    participant GW as 游戏工作池 (engine-game-worker)
    participant PT as 物理线程 (PhysicsThread)
    participant RT as 渲染线程 (RenderThread)
    participant RW as 渲染工作池 (engine-render-worker)
    participant RHI as RHI 线程 (RhiThread / GPU)

    UI->>GT: UiCommand / InputEvent (MPSC 无锁队列)
    GT->>PT: collect_previous_output (回收 Frame N-1 物理输出)
    PT-->>GT: PhysicsOutputBuffer (PhysicsStamp N-1)
    GT->>GW: 并行调度 SceneJob 波次 / NpcMover / UAF PoseJob
    GW-->>GT: 返回评估结果与稳定序 AnimationEvents
    GT->>PT: submit_step (异步投递 Frame N 物理输入)
    Note over PT: 与 GT 后半段及 Frame N+1 重叠执行 Rapier 求解
    GT->>RT: collect_pending (回收 Frame N-1 指标与 SnapshotBuffers)
    RT-->>GT: RenderThreadMetrics + Retired SnapshotBuffers
    GT->>RT: send RenderFrame (Frame N 不可变 RenderSnapshot)
    GT->>UI: TripleBuffer publish (TelemetrySnapshot)
    Note over GT: GT 立即开始 Frame N+1
    RT->>RHI: wait_frame (仅等待 Frame N-2 槽位 Timeline)
    RT->>RW: 并行录制二级命令缓冲 (WorkerCommandPools)
    RW-->>RT: Secondary CommandBuffers
    RT->>RHI: submit_async (投递 RhiFramePacket N)
    Note over RHI: RHI 提交并由 GPU 执行 Frame N
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入、下游输出与同步契约

| 方向 / 交互对象 | 数据载体与接口 | 线程与同步契约 |
| :--- | :--- | :--- |
| **上游：场景包 (`scene-*`) 与宿主 (`citadel-studio`)** | `ScenePackage::load`、`SceneBuilder`、`NpcAgent`、`AgentBehavior`、`WorldSystemGraph::add`、`FrameInput`、`CameraSnapshot` | 场景构建与注册仅在 GT 执行；渲染线程、物理线程与工作池对场景包严格私有；自定义系统必须声明 `reads/writes` 才可并行波次执行。 |
| **上游：UI 主线程 (`engine-ui` via `engine-telemetry`)** | `EngineBridgeEnd::{cmd_rx, input_rx}`、`PreparedSurface` | 命令与输入经无锁有界 MPSC 通道单向流入 GT；`PreparedSurface` 在窗口拥有线程完成创建后以 `Send` 方式移交 GT，避免跨线程传递 `!Send` 原始窗口句柄。 |
| **下游：渲染与 RHI 层 (`engine-render-core` / `render-*` / `engine-rhi-vulkan`)** | `RenderSnapshot`、`RenderConfig`、`RenderThreadMetrics`、`SnapshotBuffers`、`AtomicU64` 视口尺寸 | GT 与 RT 间仅通过不可变 `RenderSnapshot` 通信，严禁共享 `&World`；交换链缩放通过 `Release/Acquire` 原子打包高宽实现 Wait-Free 合并；`SnapshotBuffers` 经由应答通道归还复用，避免每帧巨型堆分配。 |
| **下游：物理求解 (`engine-physics`)** | `PhysicsInputBuffer`、`PhysicsOutputBuffer`、`QueryWorld` | 模拟缓冲双端循环回收（`take_recycled_input` / `recycle_output`）；本地 `SceneQueries` 通过 `Arc::get_mut` 在写边界做运行时排他校验，确保所有控制器工作线程已 Join 后方可执行查询树更新。 |
| **下游：UI 遥测 (`engine-telemetry`)** | `EngineBridgeEnd::telemetry_tx`（`TripleBuffer<TelemetrySnapshot>`） | GT 帧尾就地覆写背槽并原子翻转发布；世界分区网格汇总每 4 帧或仅在区块加载/卸载事件时刷新以零拷贝 `Arc<[ChunkSummaryItem]>` 共享。 |

### 5.2 CI 强制依赖边界（`tests/module_boundaries.rs`）

[tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) 在 CI 阶段通过 `cargo metadata --no-deps --format-version=1 --offline --locked` 静态审计全工作区生产依赖图，对 `engine-runtime` 及其上下游强制施加以下不可违背规则：

1. **禁止场景所有权倒置**：任何 `engine-*` 或 `render-*` 包（包括 `engine-runtime`）严禁依赖任何 `scene-*` 包（`!to.starts_with("scene-")`）。
2. **禁止渲染特性包互相耦合**：任何 `render-*` 包与 `engine-render-core` 均不得依赖其他 `render-*` 包——所有渲染特征包的装配**只能**在 `engine-runtime` 的 `default_render_systems()` 中完成。
3. **底层存储与执行器隔离**：`engine-world` 严禁依赖 `engine-physics`、`engine-uaf`、`engine-mover` 或 `engine-render-core`；`engine-uaf` 严禁依赖 `engine-mover` 或 `engine-physics`——跨领域桥接（如 `Driver` 联结 Mover 与 UAF、`PhysicalPose` 联结 UAF 与 Physics）全部收口于 `engine-runtime`。
4. **UI 独立性**：`engine-ui` 对引擎内部唯一允许的依赖是 `engine-telemetry`。

---

## 6. 验证命令与实测基准数据

### 6.1 单元测试与架构边界守卫

```powershell
# 运行 engine-runtime 全部单元测试（覆盖时钟、相机、图波次、骨骼需求、调色板复用、活动集与物理混合）
cargo test -p engine-runtime --lib

# 运行工作区生产依赖边界 CI 守卫测试
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 端到端流水线性能与资源验证实测（RTX 5070 · 1280×720）

以下为当前重构分支在 **NVIDIA GeForce RTX 5070**、1280×720 分辨率下启用 `--validate-resources` 完整 Vulkan 资源与屏障审计后的实测零回读基准结果：

```powershell
# Afterlight 赛博港湾全量管线基准测试与资源合法性验证
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources

# Kovir 北欧峡湾全量管线基准测试与资源合法性验证
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources
```

| 基准场景 | 实测帧率 | 平均帧耗时 | Sync2 屏障折叠（输入 $\to$ 提交） | 资源/屏障故障 (`faults`) |
| :--- | :---: | :---: | :---: | :---: |
| **Afterlight（Port Meridian）** | **92.2 FPS** | **10.84 ms** | `386 -> 195`（折叠率 49.5%） | `0` |
| **Kovir（Valdrest Fjord）** | **126.5 FPS** | **7.90 ms** | `345 -> 181`（折叠率 47.5%） | `0` |
