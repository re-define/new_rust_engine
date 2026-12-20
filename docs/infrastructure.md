# 引擎基础设施深度解析：`engine-core` · `engine-jobs` · `engine-telemetry` · `engine-shader-build` · `engine-ui`

> 本文档系统性阐述支撑 `NewRustEngine` 全部上层仿真与渲染子系统的五大基础设施与交互底座 Crate，涵盖其**内存布局、核心数学推导、无锁并发正确性证明、防饥饿调度上界、构建期 SPIR-V 字节码修补**以及**非阻塞 `gpui` Studio 通信协议**。

[返回文档中心](./README.md) · [引擎全景架构](./architecture.md) · [26 个模块总索引](./modules.md) · [模块边界与 CI 守卫](./module-boundaries.md)

各独立模块详尽参考手册：[`engine-core`](./modules/engine-core.md) · [`engine-jobs`](./modules/engine-jobs.md) · [`engine-telemetry`](./modules/engine-telemetry.md) · [`engine-shader-build`](./modules/engine-shader-build.md) · [`engine-ui`](./modules/engine-ui.md)

---

## 1. 五大基础设施模块的协同全景

这五个模块构成了引擎的“执行与观测脊柱”：
- **`engine-core`**（Layer 0，零内部依赖）：确立全引擎共享的 POD 句柄、64 KiB 块池、60 Hz 确定性时钟、DAG 拓扑调度器、运动契约与有界性能追踪；
- **`engine-jobs`**（Layer 0，仅依赖 `engine-core`）：提供物理隔离的 Rayon 工作窃取池、Wait-Free 单字节三缓冲与多车道防饥饿阻塞 IO 池；
- **`engine-telemetry`**（Layer 0，默认零依赖；`bridge` 特性引入 `engine-core` + `engine-jobs`）：作为 GPU/显存统计的轻量契约，也是 `engine-runtime` 与 `engine-ui` 之间**唯一合法的无锁通信桥**；
- **`engine-shader-build`**（Layer 0，零第三方依赖，仅构建期 `build-dependencies`）：驱动全部 8 个渲染包去中心化编译 143 个 Slang→SPIR-V 1.6 着色器并自动修补 Mesh/Fragment `PerPrimitiveEXT`；
- **`engine-ui`**（Layer 4，生产仅依赖 `engine-telemetry`）：运行于操作系统主线程的 `gpui 0.2.2` 非阻塞 Studio 界面与原生 Vulkan 视口宿主。

```mermaid
flowchart LR
    subgraph L0["Layer 0 · 基础运行与构建设施"]
        Core["engine-core (EntityId / Arena / EngineClock / SystemGraph / Motion / Trace)"]
        Jobs["engine-jobs (WorkerPool / TripleBuffer / IoPool)"]
        Tel["engine-telemetry (GpuFrame / MemoryPressure / UiBridge / FrameTimelineHistory)"]
        SB["engine-shader-build (engine_layout.slang / DFS Watch / slangc / PerPrimitiveEXT)"]
    end

    subgraph RuntimeAndRender["中层引擎运行时与渲染管线"]
        RT["engine-runtime (GT / RT / Physics 编排)"]
        Render["engine-render-core + 7 render-* (build.rs 编译 143 SPIR-V)"]
    end

    subgraph UIHost["OS 主线程非阻塞界面"]
        UI["engine-ui (gpui 0.2.2 · Win32Viewport · 5 检视面板 · StudioPanel)"]
    end

    Core --> Jobs
    Core -. "bridge feature" .-> Tel
    Jobs -. "bridge feature" .-> Tel
    Core --> RT
    Jobs --> RT
    Tel --> RT
    SB -. "build-dependencies" .-> Render
    Render --> RT
    UI -- "Unbounded MPSC: InputEvent / UiCommand" --> Tel
    Tel -- "Wait-Free TripleBuffer: TelemetrySnapshot" --> UI
```

---

## 2. `engine-core`：零碎片块池、确定性时钟与通用 DAG 系统图

核心源码位于 [`crates/engine-core/src/`](../crates/engine-core/src/lib.rs)。

### 2.1 POD 内存契约与确定性哈希双射

| 结构体 | 源文件 | 内存布局 | 字节 / 对齐 | 核心设计不变量 |
| :--- | :--- | :--- | :---: | :--- |
| `EntityId` | [`handles.rs`](../crates/engine-core/src/handles.rs) | `#[repr(C)]` | `8 B / 4 B` | $\text{bits} = (\text{generation} \ll 32) \mid \text{index}$，槽位复用递增代数，ABA 周期 $2^{32}$ |
| `AssetId` / `AssetHandle<T>` | [`handles.rs`](../crates/engine-core/src/handles.rs) | `#[repr(transparent)]` | `8 B / 8 B` | `INVALID = 0`；`from_path` 以 $\max(\text{fnv1a\_64}, 1)$ 保留 0 哨兵 |
| `Transform` | [`handles.rs`](../crates/engine-core/src/handles.rs) | `#[repr(C)]` | `48 B / 4 B` | `pos[3]+pad + rot[4](xyzw) + scale[3]+pad`，直接匹配 64 KiB SoA 块 |
| `EntityTags` | [`tags.rs`](../crates/engine-core/src/tags.rs) | `#[repr(transparent)]` | `16 B / 16 B` | 位 `0..39` 引擎内建，位 `40..127`（88 槽）由 `OnceLock<TagRegistry>` 动态幂等分配 |
| `BlockHeader` | [`arena.rs`](../crates/engine-core/src/arena.rs) | `#[repr(C, align(64))]` | `64 B / 64 B` | 编译期断言 `size_of == 64`；携带单调递增 `version: u64` 驱动增量快照失效 |

- **确定性 64 位 FNV-1a 与 `splitmix64`**：均实现为跨平台 `const fn`。`fnv1a_64` 以偏移基数 `0xcbf2_9ce4_8422_2325` 与素数 `0x0000_0100_0000_01b3` 递推 $H_{i+1} = ((H_i \oplus b_i)\cdot P) \bmod 2^{64}$；`splitmix64` 由一次奇数加（$\gamma = \text{0x9E3779B97F4A7C15}$）与三步 xorshift-multiply 双射组成，全周期无碰撞且具 $\approx 50\%$ 雪崩位翻转率。
- **LWC 精度界与 `WorldMemoryArena`**：跨子系统运动契约（[`motion.rs`](../crates/engine-core/src/motion.rs)、[`motion/program.rs`](../crates/engine-core/src/motion/program.rs)）采用 `DVec3`（$10\text{ km}$ 处 $\varepsilon_{\text{f64}} \approx 2.22 \times 10^{-12}\text{ m}$，对比直接 `f32` 的 $1.19\text{ mm}$）；`WorldMemoryArena` 一次性 `alloc_zeroed` 申请 $N \times 64\text{ KiB}$（64 字节对齐），逆序初始化 `free_list` 保障物理顺序局部性，提供 $O(1)$ 分配/释放与不相交双块借用 `block_bytes_pair_mut(a, b)`（$a \neq b$），任意数据写借用均递增 `header.version` 以驱动下游脏块缓存同步。

### 2.2 `EngineClock`：60 Hz 防漂移步长累积器与防回退插值

[`crates/engine-core/src/time.rs`](../crates/engine-core/src/time.rs) 以 `FIXED_HZ = 60`（$\Delta t_{\text{fixed}} = 1/60\text{ s}$）为唯一全局仿真时间基，交互模式对缩放后输入施加实时上限 $T_{\max} = \text{REALTIME\_LIMIT} = 0.05\text{ s}$（单帧至多 3 步防死亡螺旋；`scale <= 0` 或非有限值转入 `Paused` 且不累积欠账），而自由相机经 `view_dt()` 始终可平滑漫游。

双精度小数步长累积器以 $r_{k-1} \in [0, 1)$ 推进：

$$
\tau_k = r_{k-1} + \Delta t_{\text{game}, k} \cdot 60, \qquad
c_k = \left\lfloor \tau_k + 10^{-12} \right\rfloor, \qquad
r_k = \max(\tau_k - c_k,\; 0)
$$

其中 $+10^{-12}$ 边界吸附消除浮点除法累积误差（例如 144 Hz 离线录制 144 帧严格守恒 60 步，10 秒绝对时间误差 $< 10^{-10}\text{ s}$）。插值系数 $\alpha_k$ 对单步调试（`SingleStep`）后的零步恢复帧实施防回退保护：

$$
\alpha_k = \begin{cases}
1.0, & \text{mode} = \text{SingleStep} \;\lor\; (c_k = 0 \land \alpha_{k-1} = 1.0) \\
\operatorname{f32}(r_k), & \text{其他情况}
\end{cases}
$$

### 2.3 `SystemGraph<T>`：保序拓扑、冒险定向与前缀锁定

[`crates/engine-core/src/system_graph.rs`](../crates/engine-core/src/system_graph.rs) 统一服务于 `WorldSystemGraph` 与 `RenderSystemGraph`：
1. **保序 Kahn 拓扑排序**：用最小堆 `BinaryHeap<Reverse<usize>>` 弹出最小声明索引节点，在所有合法拓扑序中产出字典序最小序列，复杂度 $O((V + E)\log V)$；
2. **最小环精确提取**：若成环，从任意残余入度非零节点沿非零前驱逆向追踪至首个重复节点并反转切片，精准隔离纯环路；
3. **RAW / WAW / WAR 冒险推导**：按显式拓扑序扫过资源集，经 `AccessHistory { writer, readers }` 注入全部写后读、写后写、读后写依赖（过滤自环并允许读-读并行重叠）；
4. **并行波次分层与前缀锁定**：按 $L(v) = \max(L(v), L(u) + 1)$ 计算并行层；`preserve_dependencies()` 冻结基础子图 `base: Option<Arc<SystemPlan>>`，防止后续场景通过 `before` 挂钩意外反转基础系统的读写方向；热路径通过 `OnceLock<Result<Arc<SystemPlan>, String>>` 零锁复用编译计划。

### 2.4 `Trace`：无全局帧上下文与安全 GPU 时间轴分离

[`crates/engine-core/src/trace.rs`](../crates/engine-core/src/trace.rs) 与 [`trace/export.rs`](../crates/engine-core/src/trace/export.rs) 禁止任何全局“当前帧”变量，`TraceFrame<'a>` 携带 `(frame, step, request)` 显式随任务传播；工作线程在 `thread_local! CACHE` 仅缓存 `(session_id, Weak<Lane>)`，避免长生命周期线程池泄漏旧会话内存；单会话最多 `MAX_LANES = 256` 条通道、每通道有界 `events_per_lane`。导出 Chrome Trace JSON 时，CPU 事件写入 `pid = 1`，GPU Pass 按 `(frame, queue)` 聚合后以 $+100\text{ }\mu\text{s}$ 间距顺序排布于 CPU 最大时间点之后的 `pid = 2`，绝不伪造跨时钟域的虚假重叠。

---

## 3. `engine-jobs`：隔离工作窃取、无锁三缓冲证明与防饥饿 IO 池

核心源码位于 [`crates/engine-jobs/src/`](../crates/engine-jobs/src/lib.rs)。

### 3.1 隔离 `WorkerPool` 与零分配稀疏并行划分

[`pool.rs`](../crates/engine-jobs/src/pool.rs) 封装独立 Rayon `ThreadPool`（游戏池 `engine-game-worker` 与渲染池 `engine-render-worker` 物理隔离），保证 `TaskContext::worker_index < worker_count` 稳定映射至每线程渲染 CommandPool：
- `try_map_chunks` 按块大小 $g = \max(\lceil N / W \rceil, 1)$ 保序映射并在任一块失败时整体短路，避免残缺绘制列表流入 GPU；
- `for_each_selected_mut(items, indices, f)` 对严格递增索引切片 `indices`（长度 $k$）在局部偏移 $\Delta = i_m - b$ 处递归调用 `values.split_at_mut(Δ)` + `rayon::join`，以总工作量 $T_1 = O(k)$、关键路径深度 $T_\infty = O(\log_2 k)$ 与**严格零堆分配**并行执行稀疏 ECS 波次。

### 3.2 `TripleBuffer` Wait-Free 状态机与内存序形式化证明

[`triple_buffer.rs`](../crates/engine-jobs/src/triple_buffer.rs) 仅用 3 个 `UnsafeCell<T>` 槽位 $\{0, 1, 2\}$ 与单个原子字节 `state: AtomicU8` 实现单生产者/单消费者最新值交接：

- **位编码与初始状态**：$S = (d \ll 7) \mid m$（$d \in \{0, 1\}$ 为脏位，$m \in \{0, 1, 2\}$ 为共享中间槽）；初始 $(w_0, m_0, r_0) = (0, 1, 2)$、$\text{state}_0 = 1$（$d=0$）。
- **生产者 `publish()`**：
  $$
  S_{\text{prev}} = \operatorname{swap}_{\text{AcqRel}}\bigl(\text{state},\; (1 \ll 7) \mid w\bigr), \qquad w' = S_{\text{prev}} \mathbin{\&} \text{0x03}
  $$
- **消费者 `latest()`**：先执行 $S = \operatorname{load}_{\text{Acquire}}(\text{state})$；仅当 $(S \mathbin{\&} \text{0x80}) \neq 0$ 时执行：
  $$
  S_{\text{prev}} = \operatorname{swap}_{\text{AcqRel}}\bigl(\text{state},\; r\bigr), \qquad r' = S_{\text{prev}} \mathbin{\&} \text{0x03}
  $$

**形式化正确性证明**：
1. **三槽互斥双射不变式（No Data Race）**：归纳基 $\{w_0, m_0, r_0\} = \{0, 1, 2\}$。写者 `publish` 对共享原子量执行不可分割的 RMW 交换，仅对换 $(w, m)$；读者 `latest` 仅对换 $(r, m)$。在原子变量的全局修改序（Modification Order）上，每一步操作都是集合 $\{0, 1, 2\}$ 上的一个对换（Transposition），因此对任意时刻恒有 $\{w, m, r\} = \{0, 1, 2\}$ 且 $w \neq r$，写者与读者永远不可能并发访问同一槽位。
2. **双向 Happens-Before 同步链（Memory Visibility）**：
   - **写 $\to$ 读可见性**：写者完成槽 $k$ 的写入后，经 `swap(AcqRel)` 的 **Release** 语义将 $k$ 写入 `state`；读者随后经 `swap(AcqRel)`（或前置 `load(Acquire)`）的 **Acquire** 语义读出该 $k$，由 C++11/Rust 内存模型构成严格的 `Synchronizes-With` $\implies$ 写者对槽 $k$ 的全部写入 Happens-Before 读者对槽 $k$ 的任何读取。
   - **读 $\to$ 写安全回收**：读者完成旧槽 $j$ 的读取后，经 `swap(AcqRel)` 的 **Release** 语义将 $j$ 交回 `state`；写者在下一次 `publish()` 中经 `swap(AcqRel)` 的 **Acquire** 语义取回 $j$，构成反向 `Synchronizes-With` $\implies$ 读者对旧槽 $j$ 的全部读取 Happens-Before 写者后续覆写槽 $j$。
3. **Wait-Free 界与 `Sync` 边界**：两个操作均不含 CAS 自旋循环，最坏情况严格 $O(1)$ 步完成；`TripleReader<T>` 通过 `PhantomData<T>` 约束仅在 `T: Sync` 时自动实现 `Sync`，防止 `!Sync` 类型通过 `current(&self) -> &T` 跨线程共享。

### 3.3 多车道 `IoPool` 配额控制与无饥饿上界证明

[`io.rs`](../crates/engine-jobs/src/io.rs) 与 [`io/worker.rs`](../crates/engine-jobs/src/io/worker.rs) 为 `.wcell`、`GeometryStreaming`（`.ndag`）与 `VirtualTexture`（`.vtex`）提供共享有界阻塞 IO 池（1–32 独立 OS 线程，不阻塞计算 Rayon 池）：

- **二级准入控制**：每条 `IoLane` 独占限额 $(R_{\max}, B_{\max})$，全局队列上限 $|Q| \le 256$。不可行请求（$R_{\max}=0 \lor b_{\text{est}} > B_{\max}$）同步返回 `Err`；临时满载（$|Q| \ge 256 \lor N_{\text{out}} \ge R_{\max} \lor b_{\text{est}} > B_{\max} - B_{\text{res}}$）返回 `Ok(None)`（背压重试，`rejected += 1`）。
- **老化优先级得分与无饥饿定理**：记当前已派发计数为 $D$，任务 $j$ 入队时刻为 $q_j$、基础优先级 $p_j \in [0, 65535]$、单调回执号 $\text{id}_j$，出队线性扫描最大化：
  $$
  \text{age}_j = \max(D - q_j,\; 0), \qquad \text{score}_j = p_j + 1024 \cdot \text{age}_j, \qquad j^* = \arg\max_{j \in Q}\bigl(\text{score}_j,\; -\text{id}_j\bigr)
  $$
  **定理（无饥饿严格上界）**：即便系统以最高基础优先级 $p_{\max} = 65535$ 持续注入新请求（$\text{age} = 0$），任意最低优先级 $p_0 = 0$ 的在队任务在经历至多
  $$
  \Delta D_{\max} = \left\lceil \frac{65535}{1024} \right\rceil = 64
  $$
  次派发后，其老化得分达到 $1024 \times 64 = 65536 > 65535$，必然严格胜出并获调度。同时，小规模数组配合 `swap_remove` 原生支持 $O(n)$ 原地取消与 `IoTicket::promote(new_prio)`，无二叉堆墓碑膨胀。
- **单次终态结算与每线程代次文件缓存**：`Permit::settle()` 以 `!settled.swap(true, AcqRel)` 在工作线程完成、消费者 `drop(ticket)` 取消与池析构关停三方间裁决唯一终态；`Permit::drop` 在工作线程与票据**全部**释放 `Arc<Permit>` 后才归还配额，防止中途取消的在途读取突破内存预算；每个工作线程维护 16 槽 `(PathBuf, generation, File)` LRU 缓存，文件原地替换递增 `generation` 自动重开句柄。

---

## 4. `engine-telemetry`：无锁 UI 桥、卡顿检测与滞回显存压力机

核心源码位于 [`crates/engine-telemetry/src/`](../crates/engine-telemetry/src/lib.rs)。

### 4.1 双构建形态与零锁 `UiBridge`

- **默认构建（零依赖）**：仅编译 [`gpu.rs`](../crates/engine-telemetry/src/gpu.rs)（`GpuQueue` 3 队列、`GpuPassKind` 13 类、`GpuProfileMode::{Isolated, Overlap}`、`GpuFrame`）与 [`memory.rs`](../crates/engine-telemetry/src/memory.rs)（14 类 `MemoryClass`、`GpuMemoryStats`、`DeviceMemoryBudget`、`MemoryPressure`、`RenderMemoryStats`），供 `engine-rhi-vulkan` 与 `engine-render-core` 零负担使用。
- **`bridge` 特性构建**：启用 [`bridge.rs`](../crates/engine-telemetry/src/bridge.rs)，`create_ui_bridge()` 拆分出三条无锁通道：
  1. `input_tx -> input_rx`：无界 MPSC `InputEvent`（确保高轮询率鼠标事件突发不丢弃 `KeyUp` 与失焦 `Reset`）；
  2. `cmd_tx -> cmd_rx`：无界 MPSC 开放类型擦除信封 `UiCommand(TypeId, &'static str, Box<dyn Any + Send + Sync>)`（内置 13 类 Studio 控制命令，支持任意游戏自定义命令）；
  3. `telemetry_tx -> telemetry_rx`：复用 `engine-jobs::TripleBuffer<TelemetrySnapshot>`，其中大型分区表 `Arc<[ChunkSummaryItem]>`、剖析帧 `Option<Arc<GpuFrame>>` 与开放式 `TelemetrySections`（`HashMap<TypeId, Arc<dyn Any + Send + Sync>>`）全以引用计数共享，零每帧深拷贝。

### 4.2 120 帧滚动时间线、卡顿判定与 GPU 时间戳换算契约

1. **`FrameTimelineHistory`（容量 $W = 120$）**：推入新帧耗时 $t_{\text{new}}$ 前按冷启动与高刷下限计算自适应卡顿阈值，并以全序排序（`f32::total_cmp`）计算 `P99`、RDG 瞬态复用率与 Sync2 折叠量：
   $$
   b = \begin{cases} \max(\bar{t}_{\text{prev}}, 4.0), & N_{\text{prev}} \ge 8 \\ 16.67, & N_{\text{prev}} < 8 \end{cases}, \qquad
   \theta_{\text{hitch}} = \max(2.0\,b,\; 20.0)\text{ ms}, \qquad
   k_{99} = \min\!\left(\left\lfloor \frac{99 N}{100} \right\rfloor,\; N - 1\right)
   $$
   $$
   \eta_{\text{saved}} = \frac{B_{\text{saved}}}{B_{\text{phys}} + B_{\text{saved}}} \times 100\%, \qquad N_{\text{folded}} = \max(N_{\text{barriers,in}} - N_{\text{barriers,sub}},\; 0)
   $$
2. **多硬件队列抗回绕时间戳换算**：每个硬件队列族 $q$ 拥有独立位宽 $b_q = \text{valid\_bits}$ 与帧首原点刻 $T_{0,q}$，禁止跨队列相减；掩码 $M_q = \texttt{u64::MAX} \gg (64 - b_q)$，时间差为 $\Delta t_{\text{ms}}(a, c) = ((c \mathbin{\ominus_{64}} a) \mathbin{\&} M_q) \cdot \tau_{\text{ns}} \cdot 10^{-6}$。

### 4.3 无溢出双仪表滞回显存压力状态机（`MemoryPressure`）

[`memory.rs`](../crates/engine-telemetry/src/memory.rs) 将可能重叠的驱动预算仪表（`VK_EXT_memory_budget`，不可用时回退物理堆 `heap_bytes`）与引擎本地目标预算仪表**独立比较**（绝不相加造成重复计数），在 `u128` 上精确判定百分比谓词 $P(p) \iff \exists k \in \{1, 2\}: L_k > 0 \land 100\,U_k \ge p\,L_k$，消除 `u64::MAX` 乘法溢出，并以不对称滞回带消除告警抖动：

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

> `MemoryPressure` 严格限定为纯诊断信号，绝不隐式改变缓存淘汰或渲染管线行为。

---

## 5. `engine-shader-build`：去中心化 Slang 编译与 SPIR-V 二进制修补

核心源码位于 [`crates/engine-shader-build/src/lib.rs`](../crates/engine-shader-build/src/lib.rs)（零外部依赖，仅由 8 个渲染包作为 `[build-dependencies]` 调用，覆盖全部 **143 个 SPIR-V 1.6 目标**）。

### 5.1 单一真源 ABI 生成与传递依赖 DFS 监听

1. **`engine_layout.slang` 同构生成**：通过 `#[path = "../../engine-render-core/src/layout.rs"]` 直接复用 Rust 常量表及其传递引用的 [`engine-assets/src/dag_bvh/limits.rs`](../crates/engine-assets/src/dag_bvh/limits.rs)，配合 Rust 编译期 `const _: () = assert!(...)` 断言，将 32 项核心常量与 6 组 `shared_constants!` 宏表（`CARGS`、`FB`、`DAG_CULL`、`draw_flags`、`SVT`、`STRIDE`）导出至 `OUT_DIR/engine_layout.slang`。
2. **环路免疫传递监听闭集**：从各 Crate 声明的 `ShaderTarget` 根集 $R_c$ 出发，以显式栈 + `HashSet` 执行 DFS 解析 `#include "..."`（优先目录局部、回退 `shaders/`）与 `import <module>;`，并在 Windows 下剥离 `canonicalize()` 产生的 `\\?\` 逐字前缀，输出精确 `cargo:rerun-if-changed` 闭集 $W_c = \operatorname{Reach}_G(R_c) \cup \{\texttt{build.rs}, \texttt{layout.rs}, \texttt{limits.rs}\}$，避免单个 `.slang` 改动触发无关渲染包级联重编。
3. **跨步并发 `slangc` 调度**：校验输出文件名与符号名唯一性后，以线程数 $W = \operatorname{clamp}(\texttt{NUM\_JOBS} \text{ or } 1, 1, 6)$ 采用跨步交错划分 $\mathcal{T}_k = \{t_j \mid j \equiv k \pmod W\}$ 打散连续重型光追着色器负载，锁定统一 ABI 参数 `-target spirv -profile spirv_1_6 -matrix-layout-column-major -fvk-use-scalar-layout`（微三角软件光栅额外启用 `-fp-mode precise` 保边缘水密）。

### 5.2 双趟 $O(M)$ SPIR-V 二进制 `PerPrimitiveEXT` 注入器

针对 Slang 编译与 `out primitives` Mesh Shader 配对的 Fragment Shader 时缺少 `PerPrimitiveEXT` 装饰的规范缺口，`inject_per_primitive_ext` 直接在 32-bit 小端字流 $W[0..M]$（校验 `len >= 20 && len % 4 == 0 && W[0] == 0x0723_0203`）上执行双趟幂等重写：
- **第一趟扫描**：提取已有 `OpCapability MeshShadingEXT(5283)`、`OpExtension "SPV_EXT_mesh_shader"`、`StorageClass::Input(1)` 变量集、各变量 `Location(30)` 与已有 `PerPrimitiveEXT(5271)` 装饰，升序排序得出待修补集合 $V_{\text{patch}}$（空集直接原样返回，严格幂等）；
- **第二趟严格按 SPIR-V §2.4 逻辑分节顺序注入**：在首条非 `OpCapability` 指令前插入 2 字能力声明，在首条 `OpExtInstImport(11)` / `OpMemoryModel(14)` 前插入 6 字扩展声明，在首条 `OpDecorate(71)` 前为每个 $id \in V_{\text{patch}}$ 插入 3 字装饰指令 `[(3 << 16) | 71, id, 5271]`。全过程不修改任何 SSA `%id` 或 `Bound`，直接通过 Vulkan `spirv-val` 检验（当前覆盖 7 个 Mesh/Fragment 配对着色器）。

---

## 6. `engine-ui`：非阻塞 `gpui` 主线程与零抢焦 Vulkan 视口

核心源码位于 [`crates/engine-ui/src/`](../crates/engine-ui/src/lib.rs)，在 CI 守卫中严格限定**唯一内部生产依赖为 `engine-telemetry`**。

### 6.1 Win32 `WS_POPUP` 零抢焦视口与 DPI 归一化指针捕获

[`viewport.rs`](../crates/engine-ui/src/viewport.rs) 解决了 Windows 下 `gpui` DirectComposition 合成层与原生 Vulkan 交换链的 Z 序撕裂及焦点冲突：
- 以 GPUI 主窗口 `HWND` 为 `owner` 创建带 `WS_POPUP` + `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` 样式的独立归属弹出视口；窗口过程 `viewport_proc` 对 `WM_MOUSEACTIVATE` 恒返回 `MA_NOACTIVATE`，点击视口时将 `SetCapture` 归属视口同时保证键盘焦点（`FocusHandle`）留在 GPUI 主窗口；调用 `SetCapture` / `ReleaseCapture` 前从 `thread_local! POINTERS` 克隆 `Rc<Pointer>` 防 Win32 同步重入 `WM_CAPTURECHANGED` 引发 `RefCell` 借用冲突。
- 每帧布局回调将逻辑像素矩形乘以 DPI 因子 $s = \text{window.scale\_factor()}$ 四舍五入并经 `ClientToScreen` 同步至 `SetWindowPos`（最小化时 `SW_HIDE`）；指针位移将有符号 16 位客户区坐标（支持拖出负坐标）除以 $s$ 归一化（$\Delta x = (x - x_{\text{last}})/s$），滚轮由 `WM_MOUSEWHEEL`（$/120.0$）与 GPUI 捕获层 `input_overlay`（像素滚动 $/40.0$）双路覆盖；尺寸变化经 `UiCommand::set_viewport_extent` 写入 `RhiThread` 的 Wait-Free `AtomicU64` 合并槽。

### 6.2 五大内置检视面板与开放 `StudioPanel` 扩展

[`studio.rs`](../crates/engine-ui/src/studio.rs) 通过 `window.on_next_frame` 轮询 `telemetry_rx.latest()` 驱动顶部 36 px 实时状态栏与右侧 364 px 标签侧边栏，并允许外部经 `StudioView::register_panel(Box<dyn StudioPanel>)` 动态扩展标签页：

| 内置面板 | 源文件 | 核心算法与交互亮点 |
| :--- | :--- | :--- |
| **Chunks** | [`studio/partition.rs`](../crates/engine-ui/src/studio/partition.rs) | 仅对存在区块创建元素；用无符号 `i32::abs_diff` 杜绝极端负坐标跨度溢出，按 $p = \min(324/(1+\max(S_x, S_z)), 23)$ 投影 2D 地图；列表视图用 $O(M)$ `select_nth_unstable_by_key` 截断 Top-120；支持 4 态过滤、Persistent 层与单实体属性检视。 |
| **Controls** | [`studio/controls.rs`](../crates/engine-ui/src/studio/controls.rs) | SVT/光源/NPC/物理体/RDG Pass 实时汇总、`F` 巡游/自由相机切换与 Shadows / ReLAX Denoiser / TAA+ACES / 24h 昼夜开关。 |
| **Look-Dev** | [`studio/environment.rs`](../crates/engine-ui/src/studio/environment.rs) | 时间（含 Dawn/Noon/Golden/Night 4 预设）、曝光 EV（$[-4, +4]$）、雾密度、云覆盖、风强步进调参，8 档 `DebugViewMode` 切换与 Live Shader Reload 触发。 |
| **GPU** | [`studio/gpu.rs`](../crates/engine-ui/src/studio/gpu.rs) | 严格按需采样：仅切至 GPU 页且未 Freeze 时下发 `SetGpuProfile(12, mode)`，切离或冻结即发 `window = 0` 归零查询开销；支持 `Isolated`/`Overlap` 切换、三队列过滤、`uniform_list` 虚拟滚动 Pass 表与 `MemoryClass::ALL` 14 类显存详表。 |
| **Timeline** | [`studio/timeline.rs`](../crates/engine-ui/src/studio/timeline.rs) | 展示 120 帧历史最近 60 根三色波形（红 Hitch / 琥珀 $>16.67\text{ ms}$ / 绿流畅）、`Avg`/`P99`、RDG 瞬态显存物理/别名节省占比双色条与 Sync2 屏障折叠率。 |

---

## 7. 验证命令与测试覆盖

```powershell
# 运行五大基础设施与 UI Crate 全部单元测试（含并发三缓冲、防饥饿 IO、滞回显存压力、稀疏地图与指针捕获）
cargo test --locked -p engine-core
cargo test --locked -p engine-jobs
cargo test --locked -p engine-telemetry
cargo test --locked -p engine-telemetry --features bridge
cargo check --locked -p engine-shader-build
cargo test --locked -p engine-ui

# 校验基础设施与 UI/遥测白名单 CI 依赖边界
cargo test --locked -p engine-runtime --test module_boundaries
```
