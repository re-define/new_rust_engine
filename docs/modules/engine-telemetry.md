# `engine-telemetry` — 后端无关 GPU/显存遥测、卡顿检测与无锁 UI 桥接

## 1. 模块定位与核心职责

`engine-telemetry` 位于引擎可观测性与 UI 解耦契约层（Observability & Studio Handoff Layer），采用双构建形态设计：
- **默认零依赖形态（`default`）**：仅包含纯数据结构与算术逻辑（`gpu.rs`、`memory.rs`），不依赖任何 workspace crate 或第三方库，供 `engine-rhi-vulkan` 与 `engine-render-core` 直接记录 GPU 队列耗时与 14 类显存账本。
- **桥接形态（`feature = "bridge"`）**：按需引入 `engine-core`、`engine-jobs` 与 `crossbeam-channel`，启用 `bridge.rs`，作为 `engine-runtime`（游戏/渲染后端）与 `engine-ui`（`gpui` 编辑器界面）之间的唯一通讯契约，彻底切断 UI 层对引擎内部子系统的编译耦合。

其四大核心职责为：
1. **无锁双向 `UiBridge` 通信桥（`bridge.rs`）**：通过两条无界 MPSC 通道（`InputEvent`、`UiCommand` 开放型 `TypeId + Any` 信封）将 UI/OS 线程输入与命令异步送达游戏线程，并通过 `engine-jobs::TripleBuffer` 以 Wait-Free 方式向 UI 线程发布只读 `TelemetrySnapshot` 及开放扩展区 `TelemetrySections`。
2. **120 帧滚动性能时间线与卡顿检测器（`FrameTimelineHistory`）**：维护固定容量 120 帧的阶段耗时样本（GT / RT / RHI / GPU / Physics / Total），动态计算滚动均值、`P99` 分位数、$> 2\times\text{avg}$ 卡顿阈值，以及 RDG 瞬态显存别名节省率与 Sync2 屏障折叠统计。
3. **多硬件队列 GPU 剖析数据模型（`gpu.rs`）**：以队列无关的纯值结构 `GpuFrame` / `GpuBatch` / `GpuPass` 表达 `Graphics` / `AsyncCompute` / `Transfer` 三条硬件队列的 13 类 Pass 耗时与 `Isolated` / `Overlap` 两种采样语义。
4. **14 类显存分类账本与滞回显存压力状态机（`memory.rs`）**：追踪分配器实占字节、设备本地峰值与驱动预算（`VK_EXT_memory_budget`），通过无溢出 `u128` 交叉乘法独立评估双重叠仪表，驱动 `Normal / High / Critical` 三态滞回显存压力诊断。

---

## 2. 代码架构与真实文件布局

```text
crates/engine-telemetry/
├── Cargo.toml
└── src/
    ├── lib.rs      # 条件编译根导出（默认 gpu+memory；bridge feature 增加 bridge + FrameTime/TimeMode）
    ├── gpu.rs      # GpuQueue / GpuPassKind / GpuPass / GpuBatch / GpuProfileMode / GpuFrame
    ├── memory.rs   # MemoryClass(14类) / MemoryUsage / GpuMemoryStats / DeviceMemoryBudget / MemoryPressure / RenderMemoryStats
    └── bridge.rs   # UiBridge / EngineBridgeEnd / InputEvent / UiCommand / TelemetrySnapshot / TelemetrySections / FrameTimelineHistory
```

| 源文件 | 核心类型 / 函数 | 职责摘要 |
| --- | --- | --- |
| [`crates/engine-telemetry/Cargo.toml`](../../crates/engine-telemetry/Cargo.toml) | crate 清单与 `bridge` feature | 默认零依赖；启用 `bridge` 时引入可选 `engine-core`、`engine-jobs`、`crossbeam-channel` |
| [`crates/engine-telemetry/src/lib.rs`](../../crates/engine-telemetry/src/lib.rs) | 顶层重导出 | 始终导出 `gpu::*` 与 `memory::*`；`bridge` feature 下重导出 `bridge::*` 及 `FrameTime`/`TimeMode` |
| [`crates/engine-telemetry/src/gpu.rs`](../../crates/engine-telemetry/src/gpu.rs) | `GpuQueue`、`GpuPassKind`、`GpuPass`、`GpuBatch`、`GpuProfileMode`、`GpuFrame` | 多队列 GPU Pass 计时与批依赖描述（不含任何 Vulkan 句柄或查询池） |
| [`crates/engine-telemetry/src/memory.rs`](../../crates/engine-telemetry/src/memory.rs) | `MemoryClass`、`MemoryUsage`、`GpuMemoryStats`、`DeviceMemoryBudget`、`DeletionStats`、`MemoryPressure`、`RenderMemoryStats` | 14 类显存分类统计、延迟销毁统计与滞回显存压力状态机 |
| [`crates/engine-telemetry/src/bridge.rs`](../../crates/engine-telemetry/src/bridge.rs) | `UiBridge`、`EngineBridgeEnd`、`create_ui_bridge`、`InputEvent`、`UiCommand`、`TelemetrySnapshot`、`TelemetrySections`、`FrameTimelineHistory` | 无锁 MPSC 命令/输入通道、三缓冲遥测快照、Look-Dev 控制与 120 帧卡顿统计 |

### 关键遥测结构体与分类枚举摘要

| 类型 | 关键字段 / 变体 | 说明 |
| --- | --- | --- |
| `MemoryClass`（`#[repr(u8)]`） | 14 类：`Scene`, `Geometry`, `GeometryPool`, `Texture`, `TexturePool`, `Shadow`, `Visibility`, `Frame`, `Target`, `Transient`, `RayTracing`, `Compute`, `Upload`, `Readback` | 语义用途独立于物理内存堆位置（例如 Upload 也可位于 Device-Local 堆） |
| `GpuQueue` | `Graphics`, `AsyncCompute`, `Transfer` | 三条独立硬件队列时间基，彼此不共享零点 |
| `GpuPassKind` | 13 类（10 类写数据：`Acceleration`/`Draw`/`Dispatch`/`External`/`Indirect`/`Readback`/`Copy`/`Fill`/`Blit` + 3 类同步：`Barrier`/`SetEvent`/`WaitEvent`/`ResetEvent`） | `writes_data()` 供 `Isolated` 模式决定是否插槽围栏隔离 |
| `DebugViewMode` | 8 种 Look-Dev 视图：`Lit`, `VisBuffer`, `Overdraw`, `WorldCache`, `VsmPages`, `MotionVectors`, `Roughness`, `Normals` | 通过 `UiCommand::set_debug_view` 无锁下发至运行时 |
| `UiCommand` | `type_id: TypeId`, `name: &'static str`, `payload: Box<dyn Any + Send + Sync>` | 内置 13 种 Studio 命令（`commands::*`），同时支持任意游戏自定义命令结构体 |
| `TelemetrySections` | `HashMap<TypeId, Arc<dyn Any + Send + Sync>>` | 开放式只读 TypeMap，子系统与插件无需修改 `TelemetrySnapshot` 字段即可发布自定义遥测 |

---

## 3. 核心算法原理与数学公式

### 3.1 无锁 `UiBridge` 双向解耦模型

`create_ui_bridge()`（[`bridge.rs`](../../crates/engine-telemetry/src/bridge.rs)）将跨线程通信拆分为三个正交无锁通道：
1. **UI $\to$ GT 输入流（`crossbeam_channel::unbounded<InputEvent>`）**：采用无界 MPSC 通道而非有界丢弃队列，保证高轮询率鼠标事件突发时，关键的按键释放（`KeyState { pressed: false }`）与焦点丢失 `Reset` 事件绝不丢失。
2. **UI $\to$ GT 开放命令流（`crossbeam_channel::unbounded<UiCommand>`）**：基于 `TypeId` 实现类型安全向下转型（`downcast<T>` / `downcast_ref<T>`），允许下游场景与工具面板自由扩展控制命令。
3. **GT $\to$ UI 遥测快照（`TripleBuffer<TelemetrySnapshot>`）**：复用 `engine-jobs::TripleBuffer` 单字节 `AtomicU8 (AcqRel)` 三槽无锁交换，GT 写入 `write_slot_mut()` 后 `publish()`，UI 渲染回调以 `latest()` 零等待取得最新快照；大型只读切片（`chunks: Arc<[ChunkSummaryItem]>`、`gpu_profile: Option<Arc<GpuFrame>>`、`sections: TelemetrySections` 中的 `Arc<dyn Any>`）通过引用计数结构共享，避免每帧深拷贝。

### 3.2 120 帧滚动 `FrameTimelineHistory`、P99 与卡顿检测公式

`FrameTimelineHistory`（[`bridge.rs`](../../crates/engine-telemetry/src/bridge.rs)）维护容量上限 $W = \text{CAPACITY} = 120$ 的滑动窗口样本序列 $t_1, t_2, \dots, t_N$（$N \le 120$）。

1. **自适应卡顿（Hitch）判定**：在新样本 $t_{\text{new}}$ 入队前，取当前历史基线均值（冷启动前 8 帧采用 $60\text{ FPS}$ 标称帧时 $16.67\text{ ms}$，预热后对极高速帧设下限 $4.0\text{ ms}$ 避免高帧率误报）：

$$
b = \begin{cases}
\max(\bar{t}_{\text{prev}},\; 4.0), & N_{\text{prev}} \ge 8, \\
16.67, & N_{\text{prev}} < 8
\end{cases}
$$

$$
\theta_{\text{hitch}} = \max(2.0\, b,\; 20.0)\text{ ms}, \qquad \text{hitch} \iff t_{\text{new}} > \theta_{\text{hitch}}
$$

2. **滚动均值与 `P99` 分位数**：窗口溢出时移除队首旧样本，随后按全序浮点排序（`f32::total_cmp` 防止 NaN panic）得有序序列 $t_{(0)} \le t_{(1)} \le \dots \le t_{(N-1)}$：

$$
\bar{t} = \frac{1}{N}\sum_{i=0}^{N-1} t_i, \qquad k_{99} = \min\!\left(\left\lfloor \frac{99 N}{100} \right\rfloor,\; N - 1\right), \qquad t_{\text{P99}} = t_{(k_{99})}
$$

   对于满窗口 $N = 120$，$k_{99} = \lfloor 11880 / 100 \rfloor = 118$（即 120 帧中的次高耗时帧）。

3. **RDG 瞬态内存复用率与 Sync2 屏障折叠量**：

$$
\eta_{\text{saved}} = \frac{B_{\text{saved}}}{B_{\text{phys}} + B_{\text{saved}}} \times 100\%, \qquad N_{\text{folded}} = \max(N_{\text{barriers,in}} - N_{\text{barriers,sub}},\; 0)
$$

### 3.3 多队列 GPU 硬件时间戳换算契约

`gpu.rs` 定义了与 Vulkan 后端（[`crates/engine-rhi-vulkan/src/profiler.rs`](../../crates/engine-rhi-vulkan/src/profiler.rs)）之间的严格数学换算契约：
- 每个硬件队列族 $q \in \{\text{Graphics}, \text{AsyncCompute}, \text{Transfer}\}$ 拥有各自独立的有效时间戳位宽 $b_q = \text{valid\_bits} \in [0, 64]$ 与首边界原点刻 $T_{0, q}$（不同队列之间不共享时钟原点，禁止直接相减）。
- 若 $b_q = 0$，该队列不支持硬件时间戳，对应 Pass 的 `start_ms` 与 `gpu_ms` 为 `None`，`GpuBatch::duration_ms()` 经 `Option<f64>` 累加安全返回 `None`。
- 若 $b_q > 0$，给定设备周期 $\tau_{\text{ns}} = \text{timestamp\_period}$（纳秒/tick）与模 $2^{b_q}$ 掩码 $M_q = (1 \ll b_q) - 1 = \text{u64::MAX} \gg (64 - b_q)$，任意两硬件刻 $(a, c)$ 的抗回绕毫秒差为：

$$
\Delta t_{\text{ms}}(a, c) = \bigl((c - a) \bmod 2^{b_q}\bigr) \cdot \tau_{\text{ns}} \cdot 10^{-6} = \bigl((c \mathbin{\text{wrapping\_sub}} a) \mathbin{\&} M_q\bigr) \cdot \tau_{\text{ns}} \cdot 10^{-6}
$$

第 $i$ 个 Pass 的相对起始时间与执行耗时（含前导屏障的完成到完成区间）分别为：

$$
\text{start\_ms}_i = \Delta t_{\text{ms}}(T_{0, q},\; T_i), \qquad \text{gpu\_ms}_i = \Delta t_{\text{ms}}(T_i,\; T_{i+1}), \qquad \text{batch\_ms} = \sum_{i} \text{gpu\_ms}_i
$$

- **剖析模式权衡（`GpuProfileMode`）**：`Isolated` 在采样队列的写数据 Pass 间插入围栏以获得精确归因；`Overlap` 完整保留 RDG 原生屏障以观察真实异步重叠，但允许重叠耗时归属到下游消费者。

### 3.4 双仪表显存压力滞回状态机

`MemoryPressure::next(self, heaps, live_local, target)`（[`memory.rs`](../../crates/engine-telemetry/src/memory.rs)）将两个可能存在重叠的显存观测仪表**独立比较**（严禁相加导致重复计数）：
- **仪表 1（驱动预算 / 物理堆）**：若驱动上报有效预算（$B_{\text{drv}} > 0$），取 $(U_1, L_1) = (U_{\text{drv}}, B_{\text{drv}})$；否则安全回退到物理设备堆 $(U_1, L_1) = (U_{\text{local}}, B_{\text{heap}})$。
- **仪表 2（引擎本地预算目标）**：$(U_2, L_2) = (U_{\text{local}}, B_{\text{target}})$。

定义无整数溢出的 `u128` 百分比断言（自动忽略 $L_k = 0$ 的不可用限额）：

$$
P(p) \iff \exists k \in \{1, 2\}:\; L_k > 0 \;\land\; 100 \cdot U_k \ge p \cdot L_k \quad (\text{在 } \mathbb{Z}_{2^{128}} \text{ 上精确计算})
$$

状态转移引入不对称滞回带（$97\% / 92\%$ 与 $90\% / 85\%$），防止显存在临界线抖动造成 UI 告警闪烁：

$$
S_{\text{next}} = \begin{cases}
\text{Critical}, & (S = \text{Critical} \land P(92)) \;\lor\; (S \neq \text{Critical} \land P(97)), \\
\text{High}, & \text{非 Critical 且 } \bigl((S = \text{Normal} \land P(90)) \;\lor\; (S \neq \text{Normal} \land P(85))\bigr), \\
\text{Normal}, & \text{其他情况}
\end{cases}
$$

该状态严格限定为纯诊断信号（Diagnostic-Only），绝不隐式修改页面淘汰策略、队列容量或渲染管线行为。

---

## 4. 运行时逻辑与执行流程

### 4.1 显存压力三态滞回状态机

```mermaid
stateDiagram-v2
    [*] --> Normal
    Normal --> High: "P(90%) 且 !P(97%)"
    Normal --> Critical: "P(97%)"
    High --> Critical: "P(97%)"
    High --> Normal: "!P(85%)"
    Critical --> High: "!P(92%) 且 P(85%)"
    Critical --> Normal: "!P(85%)"
```

### 4.2 GT / RT / RHI 到 `gpui` UI 的无锁遥测发布与命令回路

```mermaid
sequenceDiagram
    participant UI as "engine-ui (gpui 主线程)"
    participant Bridge as "UiBridge / EngineBridgeEnd"
    participant GT as "engine-runtime (Game Thread)"
    participant RHI as "engine-rhi-vulkan (RHI 线程)"

    UI->>Bridge: "input_tx.send(InputEvent) / cmd_tx.send(UiCommand)"
    GT->>Bridge: "try_iter() 排空 input_rx 与 cmd_rx"
    GT->>GT: "更新相机/环境/DebugViewMode/SetGpuProfile"
    RHI-->>GT: "回传 Arc<GpuFrame> 与 RenderMemoryStats (含 MemoryPressure)"
    GT->>GT: "FrameTimelineHistory::push() 更新 avg / P99 / hitch"
    GT->>Bridge: "写入 telemetry_tx.write_slot_mut() + publish() (Wait-Free)"
    UI->>Bridge: "telemetry_rx.latest() 无锁交换获取最新 TelemetrySnapshot"
    UI->>UI: "渲染 HUD / 120 帧时间线 / Chunk Map / 显存压力 / 自定义 TelemetrySections"
```

### 4.3 线程归属与无锁同步保障

- **`UiBridge`（归属 `gpui` UI 线程）**：持有 `input_tx`、`cmd_tx` 与 `TripleReader<TelemetrySnapshot>`，单线程轮询 `latest()`，绝不获取任何引擎模拟锁或 Vulkan 锁。
- **`EngineBridgeEnd`（归属 GT）**：持有 `input_rx`、`cmd_rx` 与 `TripleWriter<TelemetrySnapshot>`，每帧固定位置排空输入/命令并发布一次完整快照。
- **`GpuMemoryStats` 与 `GpuFrame`（由 `engine-rhi-vulkan` / `engine-render-core` 生产）**：后端在独立 RHI/RT 线程记录 `charge()`/`release()` 与硬件时间戳解码，最终封装为不可变值或 `Arc<GpuFrame>` 上报至 GT 汇总，UI 侧完全零后端依赖。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 上游输入与下游消费者

- **上游依赖**：
  - 默认构建：无任何上游依赖（zero dependencies）。
  - `bridge` feature：`engine-core`（`EntityId`、`FrameTime`、`TimeMode`、`QueryStamp`、`PhysicsStamp`）、`engine-jobs`（`TripleBuffer`、`TripleReader`、`TripleWriter`）、`crossbeam-channel`。
- **下游消费矩阵**：
  - `engine-rhi-vulkan`（默认 feature）：生产 `GpuFrame` / `GpuBatch` / `GpuPass`、`GpuMemoryStats`、`DeviceMemoryBudget` 与 `MemoryPressure`。
  - `engine-render-core`（默认 feature）：汇总 `RenderMemoryStats` 与 `GpuProfileMode` 控制。
  - `engine-runtime`（`bridge` feature）：持有 `EngineBridgeEnd`，驱动 `FrameTimelineHistory`、填充 `TelemetrySnapshot` 与分发 `UiCommand`。
  - `engine-ui`（`bridge` feature）：持有 `UiBridge`，作为 `engine-ui` 在 workspace 中的**唯一**生产依赖。

### CI 依赖边界（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

`module_boundaries.rs` 对 `engine-telemetry` 与 `engine-ui` 施加了全工作空间最严格的隔离白名单（`"keep UI reports independent"`）：
- **`engine-telemetry` 白名单**：在所有 `engine-*` / `render-*` crate 中，仅允许依赖 `engine-core` 与 `engine-jobs`，禁止反向引入 `engine-world`、`engine-assets`、`engine-rhi*`、`engine-render-core`、`engine-runtime` 或任何 `render-*` / `scene-*`。
- **`engine-ui` 白名单**：在所有 `engine-*` / `render-*` 生产依赖中，仅允许依赖 `engine-telemetry`；任何 Studio 面板需要的新数据必须通过 `TelemetrySections` 或 `UiCommand` 开放契约传递。

---

## 6. 验证命令与测试覆盖

### 验证命令

```powershell
# 测试默认零依赖构建（仅 gpu + memory 模块）
cargo test -p engine-telemetry

# 测试完整 bridge feature（含 FrameTimelineHistory、UiBridge 与 TripleBuffer 集成）
cargo test -p engine-telemetry --features bridge

# 检查工作空间依赖边界（强校验 engine-telemetry 与 engine-ui 白名单规则）
cargo test -p engine-runtime --test module_boundaries
```

### 单元测试覆盖清单

| 测试模块 | 测试用例 | 验证目标 |
| --- | --- | --- |
| [`memory.rs`](../../crates/engine-telemetry/src/memory.rs) | `overlapping_gauges_are_independent_and_hysteretic` | 双重叠仪表独立判定，精确验证 `90%/85%`（High）与 `97%/92%`（Critical）滞回边界 |
| [`memory.rs`](../../crates/engine-telemetry/src/memory.rs) | `unavailable_budget_falls_back_without_overflow` | 驱动预算为 0 时回退至 `heap_bytes`、限额为 0 忽略及 `u64::MAX` 经 `u128` 计算零溢出 |
| [`bridge.rs`](../../crates/engine-telemetry/src/bridge.rs) | `timeline_history_bounds_capacity_and_flags_hitches` | 130 帧推入截断至 120 帧容量、42 ms 尖刺卡顿精确标记、`P99` 统计、50% 瞬态内存节省率与 262 次 Sync2 屏障折叠计算 |
