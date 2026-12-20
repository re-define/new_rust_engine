# 引擎时钟、固定步长累积与因果时间戳（Engine Time & Causal Clocks）

> **关联模块文档**：[`engine-core`](./modules/engine-core.md) · [`engine-physics`](./modules/engine-physics.md) · [`engine-mover`](./modules/engine-mover.md) · [`engine-uaf`](./modules/engine-uaf.md) · [`engine-runtime`](./modules/engine-runtime.md)  
> **关联专题文档**：[物理仿真与同步查询](./physics.md) · [角色移动控制器](./mover.md) · [动画运行时编排](./animation-runtime.md) · [动画与物理同步契约](./animation-physics-sync.md)

---

## 1. 模块角色与架构定位

在现代高刷渲染（120/144/240 FPS）、离线视频录制、低帧率尖刺、暂停自由观察相机与单步调试并存的引擎运行时中，**若每个子系统各自读取系统挂钟或直接使用可变帧长 $\Delta t$**，将立刻导致物理跳高随帧率变化、根运动位移漂移、短按输入在零步帧丢失、暂停后暴走追赶（死亡螺旋）以及 TAA/运动向量重投影撕裂。

`NewRustEngine` 在架构最底层 [`crates/engine-core/src/time.rs`](../crates/engine-core/src/time.rs) 建立**全引擎唯一权威帧时间决策中心（`EngineClock`）**：
1. **单点构造，全域共享**：每帧在应用/宿主边界仅构造一次 `FrameInput`，经 `EngineClock::advance(input)` 密封为不可变 `FrameTime`，统一分发给 `World`、`SceneClock`、`MoverComponent`、`PhysicsThread`、`UafInstance`、`RenderSnapshot` 与 `Trace`；
2. **明确隔离非玩法时钟**：资源延迟回收（`DeferredDeletionQueue`）、性能剖析器（`Trace`）与流式提交预算（`commit_budget_ms`）各自使用独立的操作系统单调时钟（`std::time::Instant`），不受游戏暂停、慢动作或离线帧率影响；
3. **分离仿真步进与展示插值**：以全局 $60\text{ Hz}$ 固定步长推进权威仿真，输出精确展示权重 $\alpha \in [0, 1]$，并通过两枚因果时间戳 `QueryStamp`（同步查询）与 `PhysicsStamp`（异步求解）显式刻画同步与异步管线的因果关系。

---

## 2. 核心文件布局与源码索引

| 所属层级 | 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- | :--- |
| **权威帧时钟内核** | [`crates/engine-core/src/time.rs`](../crates/engine-core/src/time.rs) | `FIXED_HZ(60)`、`FIXED_DT`、`TimeMode`、`FrameInput`、`StepPlan`、`QueryStamp`、`PhysicsStamp`、`FrameTime`、`EngineClock` | 60 Hz 双精度步长累积器、防死亡螺旋限幅、单步防回退与因果戳定义 |
| **场景昼夜时钟** | [`crates/engine-runtime/src/scene/clock.rs`](../crates/engine-runtime/src/scene/clock.rs) | `SceneClock`、`CelestialFrame`、`publish_daylight` | 消费同一 `FrameInput::game_s()` 推进昼夜循环并发布天体光照资源 |
| **异步物理因果封签** | [`crates/engine-physics/src/thread.rs`](../crates/engine-physics/src/thread.rs)、[`crates/engine-runtime/src/runtime/physics.rs`](../crates/engine-runtime/src/runtime/physics.rs) | `PhysicsThread::submit_step`、`SceneQueries::stamp`、`PhysicsOutputBuffer::display_pose` | 签发 `QueryStamp(N)` 与 `PhysicsStamp(N-1)`，并在 `SingleStep` 下转为同步栅栏 |
| **固定步长角色运动** | [`crates/engine-mover/src/mover.rs`](../crates/engine-mover/src/mover.rs)、[`playback.rs`](../crates/engine-mover/src/mover/playback.rs) | `MoverComponent::simulate`、`display_pose(alpha)`、`display_motion(alpha)` | 步编号去重、零步帧按键上升沿锁存、根运动均分守恒与展示期插值 |
| **多速率动画降频** | [`crates/engine-uaf/src/traits/presentation.rs`](../crates/engine-uaf/src/traits/presentation.rs)、[`crates/engine-runtime/src/runtime/types.rs`](../crates/engine-runtime/src/runtime/types.rs) | `PoseCadence`、`pose_interval` | 黄金比例错峰降频、变帧率余量结转、平滑换档与关节空间插值 |
| **群体变帧率分桶** | [`crates/engine-world/src/lod_buckets.rs`](../crates/engine-world/src/lod_buckets.rs)、[`crates/engine-runtime/src/simulation/agents.rs`](../crates/engine-runtime/src/simulation/agents.rs) | `LodBucketScheduler`、`AgentSets` | 背景 AI 250 桶 $\pm 10\%$ 交错变帧率与 `accumulated_dt` 精确积分 |
| **静态交接与历史重置** | [`crates/engine-render-core/src/static_scene/handoff.rs`](../crates/engine-render-core/src/static_scene/handoff.rs)、[`crates/engine-runtime/src/runtime/frame.rs`](../crates/engine-runtime/src/runtime/frame.rs) | `FrameTime::resets_history`、`history_epoch` | 镜头切换与首帧历史代递增，驱动 TAA/运动向量与 HLOD 交接即时重置 |

---

## 3. 核心算法原理与数学推导

### 3.1 六态 `TimeMode` 与 `FrameInput` 准入清洗

当前代码库中 [`TimeMode`](../crates/engine-core/src/time.rs) 定义了 **6 种精确运行模式**（默认 `Warmup`），由 `FrameInput` 构造函数在应用入口唯一决定：

| `TimeMode` 变体 | 构造方式 | `game_s` 行为 | `view_dt()` 行为 | 典型语义 |
| :--- | :--- | :--- | :--- | :--- |
| `Interactive` | `FrameInput::interactive(real_s, scale)`（`scale > 0`） | $\min(\max(\text{real\_s}, 0)\cdot\text{scale},\; 0.05)$ | $\min(\text{real\_s},\; 0.05)$ | 实时交互（含慢动作/加速），自由相机独立于游戏缩放 |
| `Paused` | `FrameInput::interactive(real_s, scale)`（`scale <= 0` 或非有限） | $0.0$（不累积欠账） | $\min(\text{real\_s},\; 0.05)$ | 冻结仿真与昼夜，但允许自由相机顺畅漫游检查场景 |
| `SingleStep` | `FrameInput::SINGLE_STEP` | $1 / 60\text{ s}$ | $1 / 60\text{ s}$ | 单步调试：推进恰好 1 步、强制 $\alpha = 1.0$、物理转为当帧同步栅栏 |
| `Benchmark` | `FrameInput::BENCHMARK` | $1 / 60\text{ s}$ | $1 / 60\text{ s}$ | 固定 60 Hz 确定性性能压测 |
| `Offline` | `FrameInput::offline(fps)`（`fps > 0`） | $1 / \text{fps}\text{ s}$（**不施加 50 ms 上限**） | $1 / \text{fps}\text{ s}$ | 离线精确帧率录制（支持 1/10/24/30/59/60/120/144/240 FPS） |
| `Warmup`（默认） | `FrameInput::WARMUP` | $0.0$ | $0.0$ | 首帧/管线预热，不推进游戏时间与 HLOD 淡入 |

在实时 `Interactive` 模式下，为防止单帧长卡顿（如着色器编译或切屏返回）触发无止境多步追赶的"死亡螺旋"，输入层先清洗非有限浮点（`NaN`/`±Inf`/负数归零），再对缩放后时间施加 `REALTIME_LIMIT = 0.05 s` 硬上限（至多单帧 3 个 $60\text{ Hz}$ 步长），显式记录被丢弃时间：

$$
\Delta t_{\text{game}} = \min\!\Bigl(\max(\Delta t_{\text{real}}, 0) \cdot s,\; 0.05\Bigr), \qquad \Delta t_{\text{dropped}} = \Delta t_{\text{real}} \cdot s - \Delta t_{\text{game}}
$$

### 3.2 60 Hz 双精度小数步长累积器与展示插值权重 $\alpha$

`EngineClock` 以固定频率 $f_{\text{fixed}} = \texttt{FIXED\_HZ} = 60\text{ Hz}$（$\Delta t_{\text{fixed}} = 1/60\text{ s}$）在双精度 `f64` 下维护步数分数余量 $r_{k-1} \in [0, 1)$（`self.fraction`）。第 $k$ 帧推进方程为（[`time.rs`](../crates/engine-core/src/time.rs)）：

$$
\tau_k = r_{k-1} + \Delta t_{\text{game}, k} \cdot f_{\text{fixed}}
$$

$$
c_k = \left\lfloor \tau_k + 10^{-12} \right\rfloor, \qquad r_k = \max\bigl(\tau_k - c_k,\; 0\bigr)
$$

$$
\text{last\_step}_k = \text{last\_step}_{k-1} + c_k, \qquad t_{\text{end}, k} = \frac{\text{last\_step}_k + r_k}{f_{\text{fixed}}}, \qquad t_{\text{start}, k} = t_{\text{end}, k} - \Delta t_{\text{game}, k}
$$

**关键数值与工程保障**：
1. **$10^{-12}$ 边界吸附**：消除 IEEE-754 除法累积舍入误差。例如在 $144\text{ Hz}$ 离线录制下经过 1440 帧（10 秒），$\sum 60/144$ 可能得到 $599.9999999999999$，边界吸附确保严格完成恰好 600 步且每帧起点时间误差 $< 10^{-10}\text{ s}$；
2. **连续步编号区间**：`StepPlan::ids()` 生成闭区间 $(\text{last\_step}_k - c_k + 1)\dots=\text{last\_step}_k$（当 $c_k = 0$ 时区间为空），供 `MoverComponent` 与 `FixedSimulation` 执行幂等去重；
3. **单步调试防回退规则（Anti-Rewind）**：常规播放下展示权重 $\alpha_k = \operatorname{f32}(r_k)$，用于在上一固定步状态 $S_{k-1}$ 与最新固定步状态 $S_k$ 间做线性/Slerp 插值。但在 `TimeMode::SingleStep` 调试时，开发者需要观察刚刚步进完成的最新权威态（$\alpha = 1.0$）；随后如果切回 240 Hz 实时播放且首帧未跨过下一个整步（$c_k = 0$），若直接回退到 $r_k \approx 0.25$ 将导致画面倒退。因此 `EngineClock::advance` 定义：

$$
\alpha_k = \begin{cases}
1.0, & \text{mode} = \texttt{SingleStep} \;\lor\; \bigl(c_k = 0 \land \alpha_{k-1} = 1.0\bigr) \\[4pt]
\operatorname{f32}(r_k), & \text{其他情况}
\end{cases}
$$

4. **表现历史纪元（`history_epoch`）**：当 `frame_id == 1` 或 `FrameInput::with_camera_cut()` 标记镜头切换时，`history_epoch = frame_id`（`resets_history() == true`），在不倒回游戏时钟或 GPU 帧号的前提下通知渲染器重置 TAA、运动向量历史矩阵、流式滞留计时器与 HLOD 交接。

### 3.3 双因果时钟契约：`QueryStamp` vs `PhysicsStamp`

由于游戏侧空间查询需要当前帧零延迟权威几何，而重负载 Rapier 动力学求解在后台 `PhysicsThread` 异步重叠执行，`engine-core::time` 显式用两套不可混淆的时间戳描述物理世界因果态：

| 时间戳结构体 | 字段定义 | 签发者与时机 | 因果语义 |
| :--- | :--- | :--- | :--- |
| **`QueryStamp`** | `{ frame_id: u64, steps: StepPlan }` | `SceneQueries`（`SceneQuery` / `CharacterQueries` / `BoneQueries` 三段同步后） | 表征 `QueryWorld` 已吸收**当前帧 $N$** 全部流式增删、运动学平台多子步插值与角色胶囊编辑，供 `NpcMover` 扫掠探测实现零延迟精确裁决 |
| **`PhysicsStamp`** | `{ submission_frame: u64, steps: StepPlan }` | `PhysicsThread`（完成提交任务并打包 `PhysicsOutputBuffer` 时） | 表征异步刚体动力学结果对应的是**上一帧 $N-1$**（或 `SingleStep` 模式下同步阻塞完成的**当前帧 $N$**）所提交的 `StepPlan` |

两枚时间戳直接驱动两项关键精确对齐：
- **动态刚体展示插值**：`PhysicsOutputBuffer::display_pose(i)` 使用 `stamp.steps.alpha` 在末子步起止位姿 $(\mathbf{p}_{\text{prev}}, \mathbf{q}_{\text{prev}})$ 与 $(\mathbf{p}_{\text{curr}}, \mathbf{q}_{\text{curr}})$ 间插值，而玩法逻辑与 `QueryWorld::sync_dynamics` 始终只消费未插值的权威位姿 `dynamic_transforms`；
- **物理骨骼根补偿（`PhysicalPose`）**：当 `mode == SingleStep` 时取当前帧根变换 $\mathcal{R}_N$，在正常异步帧取 `PhysicsStamp` 对应的上一帧根变换 $\mathcal{R}_{N-1}$，彻底消除 1 帧管线延迟引起的转身拖影（详见 [动画与物理同步契约](./animation-physics-sync.md)）。

### 3.4 多速率执行兼容：60 Hz Mover、降频 `PoseCadence` 与 250 桶背景 AI

在统一 `EngineClock` 之下，引擎允许不同精度层级的角色与子系统以各自最优速率运行，同时保持数学上的时间守恒与帧率无关性：

1. **60 Hz 固定步长 `MoverComponent` 与零步帧边沿锁存（[`mover.rs`](../crates/engine-mover/src/mover.rs)）**：
   - 仅接纳严格递增的新步数 $S = \min(\text{plan.count},\; \max(0, \text{plan.last\_step} - \text{last\_step}))$；
   - 在高刷零步帧（$S = 0$）中，按键上升沿经 $B_{\text{pending}} \leftarrow B_{\text{pending}} \mid (B_{\text{now}} \mathbin{\&} \neg B_{\text{last}})$ 锁存，外部根运动累加至 `pending_root`，在下一有步帧按步数均分 $\Delta\mathbf{r}_{\text{step}} = \Delta\mathbf{r}_{\text{pending}} / S$，实现 $30 / 60 / 144\text{ FPS}$ 下位移误差 $< 10^{-5}\text{ m}$；
   - 展示期以 $\alpha_k$ 对 `(prev_pose, curr_pose)` 做 Lerp/Slerp，攀爬动画时间同步回溯至 $t_{\text{interp}} = \operatorname{clamp}(t_{\text{mode}} - \Delta t_{\text{fixed}}(1 - \alpha_k), 0, T_{\text{path}})$。

2. **远距降频 `PoseCadence`（Full / 30 Hz / 15 Hz，[`presentation.rs`](../crates/engine-uaf/src/traits/presentation.rs)）**：
   - 以屏幕投影高度双滞回阈值（$42/48\text{ px}$ 与 $16/20\text{ px}$）选定目标间隔 $T_{\text{interval}} \in \{0,\; 1/30,\; 1/15\}\text{ s}$；
   - 每次跳过图求值时继续累积真实经过时间 `elapsed += dt`，刷新时一次性推进真实增量 `delta = take(&mut elapsed)`，并以 `until_next += interval` 结转非整数倍刷新率（如 144 Hz 下跑 30 Hz）的小数超调误差；
   - 重置时用黄金比例乘法散列分散群体相位：$\text{bin} = (\text{id} \cdot \text{0x9e37\_79b1}) \gg 16$，$t_{\text{until\_next}} = T_{\text{interval}} \cdot \frac{\text{bin} + 0.5}{65536}$；
   - 两次图采样之间仍在关节空间以 $\alpha_{\text{pose}} = \operatorname{clamp}(\text{elapsed} / \text{span}, 0, 1)$ 逐帧插值并执行 FK（避免远景动画抽帧卡顿）。

3. **背景 AI 交错变帧率（`LodBucketScheduler` / `AgentSets`）**：
   - 背景环代理以 250 桶硬上限与 $\pm 10\%$ 抖动倒计时（最慢封顶 $0.25\text{ s}$ / 4 Hz）稀疏触发 `behavior.background(tick_dt)`，每次传入该实体自上次更新以来的真实累积增量 `accumulated_dt`，保证远景巡逻路径速度完全守恒。

4. **场景昼夜时钟（`SceneClock`，[`scene/clock.rs`](../crates/engine-runtime/src/scene/clock.rs)）**：
   - 直接消费 `input.game_s()` 按 $h' = (h + 24 \cdot \Delta t_{\text{game}} / T_{\text{cycle}}) \bmod 24$ 推进，天然继承暂停、慢动作、离线录制与单步调试语义。

---

## 4. 运行时时间流与多速率同步时序

```mermaid
flowchart LR
    Host["应用边界 (citadel-studio / 离线录制 / 基准测试)"] -->|"构造唯一 FrameInput"| Clock["EngineClock::advance()"]
    Clock -->|"FrameTime (frame_id, history_epoch, game_end_s, StepPlan)"| SceneClk["SceneClock::publish_daylight (game_s)"]
    Clock -->|"StepPlan (last_step, count, alpha)"| Fixed["60 Hz 固定步层 (FixedSimulation / MoverComponent / PhysicsThread)"]
    Clock -->|"dt + view_dt + alpha"| Cadence["变速率展示层 (PoseCadence 30/15Hz / CameraController / LodBucketScheduler)"]
    Clock -->|"alpha + resets_history()"| Render["渲染提取与展示层 (Display Lerp/Slerp / TAA 历史矩阵 / HLOD Handoffs)"]
    Fixed -->|"QueryStamp(N) 同步可见"| Fixed
    Fixed -.->|"PhysicsStamp(N-1) 异步回读 (SingleStep 则同步)" .-> Render
```

### 高刷 144 Hz 与低刷 30 Hz 下的步进对比（同一 60 Hz 仿真基准）

```mermaid
sequenceDiagram
    participant CLK as EngineClock (60 Hz 基准)
    participant MOV as MoverComponent (固定步 + 边沿锁存)
    participant POS as PoseCadence (15 Hz 远距角色)
    participant RND as RenderSnapshot (展示插值)

    Note over CLK,RND: 场景 A — 120 Hz 显示帧 (dt = 1/120 s, 每帧 0.5 步)
    CLK->>MOV: Frame 1: count=0, alpha=0.5 (玩家短按 Jump)
    Note over MOV: 锁存 pending_buttons |= JUMP, 零步不丢输入
    MOV->>RND: display_pose(0.5) 平滑插值
    CLK->>MOV: Frame 2: count=1 (step 1), alpha=0.0
    Note over MOV: 消费锁存 JUMP, 执行 step 1 积分
    MOV->>RND: display_pose(0.0) 对齐上一完整步起点

    Note over CLK,RND: 场景 B — 60 Hz 显示帧下 15 Hz 降频角色 (见 figures/pose-cadence.svg)
    CLK->>POS: Frame 0: 触发新图采样 -> 求得姿态 B, 显示 A
    CLK->>POS: Frame 1..3: 跳过图采样, 关节空间按 25%/50%/75% 插值 A->B + 逐帧 FK
    CLK->>POS: Frame 4: 触发新图采样 -> 求得姿态 C, 显示 B
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **单一真源原则**：`EngineClock`、`FrameInput`、`FrameTime`、`StepPlan`、`QueryStamp`、`PhysicsStamp`、`TimeMode` 全部定义于最底层 [`engine-core`](./modules/engine-core.md)，被 `engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-render-core`、`engine-telemetry`、`engine-runtime` 与 `engine-ui` 共同引用，无任何重复定义或循环依赖。
- **跨线程只读传递**：`FrameTime`、`StepPlan`、`QueryStamp`、`PhysicsStamp` 均为 `Copy + Send + Sync` 值类型，可在游戏线程、物理线程、渲染线程与工作线程池间零锁按值拷贝。
- **CI 依赖边界**：[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) 确保 `engine-telemetry` 仅依赖 `engine-core` 与 `engine-jobs`，`engine-ui` 仅依赖 `engine-telemetry`（通过遥测重导出读取 `TimeMode` 与 `FrameTime` 展示暂停/单步状态），不破坏分层隔离。

---

## 6. 验证命令

```powershell
# 验证 EngineClock 离线 1..240 FPS 步数/时间守恒、暂停/单步防回退与实时 50 ms 限幅
cargo test -p engine-core time::tests

# 验证 30/60/144 FPS 角色位移帧率无关性、零步边沿锁存与跨 6 子步单次消费
cargo test -p engine-mover

# 验证异步物理双子步末步插值、瞬移重置与零步不重放接触
cargo test -p engine-physics thread::tests

# 验证群体黄金比例错峰降频、平滑换档与变帧率余量结转
cargo test -p engine-uaf traits::tests

# 验证自由相机 30/144 Hz 解析指数阻尼帧率无关性
cargo test -p engine-runtime --lib camera
```
