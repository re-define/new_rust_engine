# `engine-jobs` — 作用域工作窃取池、无锁三缓冲与多车道异步 IO 调度器

## 1. 模块定位与核心职责

`engine-jobs` 处于引擎基础执行层（Core Concurrency & IO Layer），位于 `engine-core` 之上，向上为世界模拟（`engine-world`）、动画求解（`engine-uaf`）、渲染记录（`engine-render-core`）、遥测桥接（`engine-telemetry`）与主运行时（`engine-runtime`）提供确定性的多核并行、跨线程零阻塞快照传递与有界阻塞 IO 调度原语。

其三大核心职责为：
1. **隔离作用域工作窃取池（`WorkerPool`）**：封装独立的 Rayon `ThreadPool` 实例，使游戏线程（GT）与渲染线程（RT）拥有各自隔离的线程索引空间（`TaskContext::worker_index`），保障渲染侧每线程命令池（Command Pool）索引一对一稳定映射；同时提供零临时分配的稀疏子集并行分发与保序可失败分块映射。
2. **Wait-Free 单生产者单消费者三缓冲（`TripleBuffer`）**：基于单个 `AtomicU8` 状态字实现三槽无锁最新值交接（`TripleWriter` / `TripleReader`），用于 GT 到 `gpui` UI 线程的 `TelemetrySnapshot` 等高频状态发布，读写双方永不相互阻塞。
3. **多车道配额隔离与防饥饿阻塞 IO 池（`IoPool` / `IoLane`）**：提供有界工作线程池（1–32 线程）、按消费者隔离的请求数/预估字节预算控制（`Quota`）、基于老化得分的优先级队列（支持 $O(n)$ 原地取消与优先级提升）、单次终态结算的 `Permit` 凭证，以及每工作线程 16 槽的代数感知文件句柄缓存。

---

## 2. 代码架构与真实文件布局

```text
crates/engine-jobs/
├── Cargo.toml
└── src/
    ├── lib.rs              # 模块导出（pool / triple_buffer / io）
    ├── pool.rs             # WorkerPool / TaskContext 作用域工作窃取并行原语
    ├── triple_buffer.rs    # TripleBuffer / TripleWriter / TripleReader 无锁三缓冲
    ├── io.rs               # IoPool / IoLane / IoRequest / IoReceipt / IoTicket / IoStats
    └── io/
        ├── worker.rs       # 阻塞 IO 工作循环、IoContext 与每线程文件句柄 LRU 缓存
        └── tests.rs        # 配额隔离、优先级老化、取消、故障恢复单元测试
```

| 源文件 | 核心类型 / 函数 | 职责摘要 |
| --- | --- | --- |
| [`crates/engine-jobs/Cargo.toml`](../../crates/engine-jobs/Cargo.toml) | crate 清单 | 依赖 `engine-core`、`rayon`、`crossbeam-channel`、`anyhow` |
| [`crates/engine-jobs/src/lib.rs`](../../crates/engine-jobs/src/lib.rs) | 顶层重导出 | 公开 `TaskContext`、`WorkerPool`、`TripleBuffer`、`TripleReader`、`TripleWriter` 及 `io` 模块 |
| [`crates/engine-jobs/src/pool.rs`](../../crates/engine-jobs/src/pool.rs) | `WorkerPool`、`TaskContext` | `parallel_for`、`for_each_selected_mut`、`count_chunks_mut`、`try_map_chunks` 与自动 Trace Span 埋点 |
| [`crates/engine-jobs/src/triple_buffer.rs`](../../crates/engine-jobs/src/triple_buffer.rs) | `TripleBuffer`、`TripleWriter<T>`、`TripleReader<T>` | 3 槽 `UnsafeCell<T>` + `AtomicU8` 状态字的 Wait-Free SPSC 最新值交接 |
| [`crates/engine-jobs/src/io.rs`](../../crates/engine-jobs/src/io.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoReceipt`、`IoTicket<T>`、`IoStats` | 多车道预算准入、老化优先级调度、单次终态结算与 `Drop` 自动取消 |
| [`crates/engine-jobs/src/io/worker.rs`](../../crates/engine-jobs/src/io/worker.rs) | `IoContext<'a>`、`run()` | 条件变量睡眠唤醒、16 槽 `(PathBuf, generation, File)` 缓存、`read_range` 与结果记账 |
| [`crates/engine-jobs/src/io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | 6 个并发集成测试 | 覆盖背压隔离、优先级提升/老化、中途取消、panic 隔离与未读丢弃记账 |

### 关键并发结构体与状态字布局

| 结构体 | 关键字段与同步原语 | 说明 |
| --- | --- | --- |
| `TaskContext` | `worker_index: usize`、`worker_count: usize`、`frame_index: u64`（24 字节，`Copy`） | 每次派发传入任务闭包，`worker_index` 严格落在 `[0, worker_count)` |
| `triple_buffer::Inner<T>` | `slots: [UnsafeCell<T>; 3]` + `state: AtomicU8` | `state` 低 2 位为中间槽索引 $m \in \{0,1,2\}$，最高位（Bit 7, `0x80`）为脏标志 |
| `IoRequest` | `frame: u64`、`generation: u64`、`priority: u16`、`estimated_bytes: u64`（`Copy`） | 携带帧号、资源代号、基础优先级与字节预留估值 |
| `IoStats` | `outstanding`, `reserved_bytes`, `submitted`, `rejected`, `cancelled`, `failed`, `completed`, `bytes_read` | 按车道独立统计；按需拉取（`IoPool::stats()`），不做每帧汇总开销 |
| `Permit` | `quota: Arc<Quota>`、`bytes: u64`、`settled: AtomicBool` | 由 `Job` 与 `IoTicket<T>` 共同持有 `Arc<Permit>`，仅在双方均释放后归还配额 |

---

## 3. 核心算法原理与数学公式

### 3.1 作用域工作窃取负载均衡与零分配稀疏并行划分

`WorkerPool`（[`pool.rs`](../../crates/engine-jobs/src/pool.rs)）基于独立 Rayon `ThreadPool` 的双端工作窃取队列（Chase-Lev Work-Stealing Deque），结合显式粒度控制实现负载均衡：

1. **固定粒度与自适应分块**：
   - `parallel_for(len, min_chunk, f)` 通过 `with_min_len(max(min_chunk, 1))` 限制最小切分长度，控制窃取同步开销。
   - `try_map_chunks(items, f)` 将长度为 $N$ 的输入切分为每块大小

$$
g = \max\left(\left\lceil \frac{N}{W} \right\rceil,\; 1\right)
$$

   其中 $W = \text{total\_slots()}$ 为线程池线程数。各块并行计算并按输入索引保序收集为 `Result<Vec<R>, E>`，任一块失败立即令整批返回 `Err(E)`，防止残缺绘制列表流入 GPU。

2. **零临时分配的稀疏索引二分分治**（`for_each_selected_mut`）：给定长度 $N$ 的可变切片 `items: &mut [T]` 与严格递增索引切片 `indices = [i_0, i_1, ..., i_{k-1}]`（满足 $0 \le i_0 < i_1 < \dots < i_{k-1} < N$），常规做法需要收集 `Vec<&mut T>`；`WorkerPool` 通过切片二分原位拆分绕过堆分配：
   设当前切片对应全局基准偏移 $b$，将 `indices` 从中点 $m = \lfloor k/2 \rfloor$ 切分为左半 $L$ 与右半 $R$（其首元素为 $i_m$），在局部偏移 $\Delta = i_m - b$ 处调用 `values.split_at_mut(Δ)` 得到完全不相交的两段可变切片：

$$
\text{lo} \leftrightarrow [b,\, i_m), \qquad \text{hi} \leftrightarrow [i_m,\, \text{end})
$$

   随后通过 `rayon::join` 递归派发左右两支。对 $k$ 个选中槽位，总工作量 $T_1 = O(k)$，并行关键路径深度（Span）仅为

$$
T_\infty = O(\log_2 k)
$$

   且全程零堆内存分配，完美适配 ECS 调度器中单个并行波次的离散系统集合执行。

### 3.2 `TripleBuffer` 三槽无锁状态机与 Acquire/Release 内存序证明

`TripleBuffer`（[`triple_buffer.rs`](../../crates/engine-jobs/src/triple_buffer.rs)）维护三个槽位 $\{0, 1, 2\}$，分别由写者持有 $w$、共享原子态持有中间槽 $m$、读者持有 $r$。初始配置为：

$$
(w_0,\; m_0,\; r_0) = (0,\; 1,\; 2), \qquad \text{state}_0 = 1 \;\;(\text{dirty} = 0)
$$

单个字节状态字 $S \in [0, 255]$ 的位编码为：

$$
S = (d \ll 7) \mid m, \qquad d \in \{0, 1\},\; m \in \{0, 1, 2\}
$$

两个原子跃迁操作定义如下：
- **写者发布**（`TripleWriter::publish`）：写完槽位 $w$ 后执行原子交换

$$
S_{\text{prev}} = \operatorname{swap}_{\text{AcqRel}}\bigl(\text{state},\; (1 \ll 7) \mid w\bigr), \qquad w' = S_{\text{prev}} \mathbin{\&} \text{0x03}
$$

- **读者拉取最新快照**（`TripleReader::latest`）：先以 `Acquire` 序读入 $S = \operatorname{load}_{\text{Acquire}}(\text{state})$；仅当脏位 $(S \mathbin{\&} \text{0x80}) \neq 0$ 时执行原子交换

$$
S_{\text{prev}} = \operatorname{swap}_{\text{AcqRel}}\bigl(\text{state},\; (0 \ll 7) \mid r\bigr), \qquad r' = S_{\text{prev}} \mathbin{\&} \text{0x03}
$$

**不变式与内存序正确性**：
1. **三槽互斥双射不变式**：任意时刻 $\{w, m, r\} = \{0, 1, 2\}$。写者 `publish` 仅交换 $(w, m)$，读者 `latest` 仅交换 $(r, m)$；因为两者只对单个原子变量执行不可分割的 RMW `swap`，状态转换构成三元集合上的置换群，写者与读者永远不可能同时持有同一槽位。
2. **双向 Happens-Before 链**：
   - 写者 `publish` 的 `Release` 语义与读者 `latest` 的 `Acquire` 语义配对，确保写者对新快照的所有内存写入对读者可见；
   - 读者 `latest` 交还旧槽位 $r$ 时的 `Release` 语义与写者下一次 `publish` 取回该槽位时的 `Acquire` 语义配对，确保读者对旧槽位的全部读取在写者覆写之前完成。
3. **Wait-Free 复杂度**：每次 `publish` 与 `latest` 均无 CAS 重试循环，严格 $O(1)$ 常数步完成。同时，`TripleReader<T>` 通过 `PhantomData<T>` 约束其仅在 `T: Sync` 时实现 `Sync`，防止非线程安全类型经 `current(&self) -> &T` 并发共享。

### 3.3 多车道 `IoPool` 配额控制与防饥饿老化调度公式

`IoPool`（[`io.rs`](../../crates/engine-jobs/src/io.rs)）采用“共享有界全局队列（上限 256）+ 按车道独立双维度预算（请求数与预估字节数）”的二级准入架构。

1. **同步校验与背压准入条件**：对车道 $L$（限额 $R_{\max}, B_{\max}$）提交预估字节 $b_{\text{est}}$ 的请求：
   - **不可行快速失败**（返回 `Err`，不消费预算）：$R_{\max} = 0 \;\lor\; b_{\text{est}} > B_{\max}$；
   - **临时背压拒绝**（返回 `Ok(None)`，`rejected += 1`，调用方保留需求下一帧重试）：

$$
|Q| \ge 256 \;\lor\; N_{\text{out}}(L) \ge R_{\max} \;\lor\; b_{\text{est}} > B_{\max} - B_{\text{res}}(L)
$$

   其中 $N_{\text{out}}(L)$ 含已完成但尚未被调用方 `poll()` 或释放 `IoTicket` 的在途条目，防止慢消费者无限堆积未消费内存。

2. **防饥饿优先级老化公式**（`Queue::pop`）：记当前队列已派发总任务计数为 $D$（`dispatched`），任务 $j$ 入队时的派发计数为 $q_j$（`queued_at`），基础优先级为 $p_j \in [0, 65535]$，单调递增回执号为 $\text{id}_j$。每次出队在线性扫描（$|Q| \le 256$）中最大化二元组键：

$$
\text{age}_j = \max(D - q_j,\; 0), \qquad \text{score}_j = p_j + 1024 \cdot \text{age}_j
$$

$$
j^* = \arg\max_{j \in Q} \bigl(\text{score}_j,\; -\text{id}_j\bigr)
$$

   采用线性扫描配合 `swap_remove` 的工程优势在于：在 $|Q| \le 256$ 的极小队列上单次扫描完全命中 L1 缓存，同时原生支持 $O(n)$ 原地取消与 `IoTicket::promote(new_prio)`（取 $\max(p_j, p_{\text{new}})$），无二叉堆墓碑（tombstone）膨胀问题。

   **无饥饿上界证明**：即使外部持续以最高基础优先级 $p_{\max} = 2^{16} - 1 = 65535$ 注入新任务（$\text{age}=0$），一个最低优先级 $p_0 = 0$ 的旧任务在最多经历

$$
\Delta D_{\max} = \left\lceil \frac{65535}{1024} \right\rceil = 64
$$

   次派发后，其得分达到 $1024 \times 64 = 65536 > 65535$，必然胜出并被调度，杜绝了后台低优任务（如远景流式单元）永久饿死。

3. **单次终态结算与配额安全滞留**：`Permit::settle()` 执行 `!settled.swap(true, Ordering::AcqRel)`。工作线程结束回调、池析构关停、消费者丢弃 `IoTicket` 三方竞争同一原子位，保证每笔请求精确计入 `completed` / `failed` / `cancelled` 三者之一。若任务已在工作线程中执行时被 `drop(ticket)` 取消，工作线程可通过 `IoContext::cancelled()` 提前中止，而 `Quota` 仅在 `Job` 与 `IoTicket` 所持有的所有 `Arc<Permit>` 均释放后才在 `Permit::drop` 中扣减，防止取消后的残留读操作突破内存预算。

---

## 4. 运行时逻辑与执行流程

### 4.1 异步 IO 请求全生命周期与取消/结算时序

```mermaid
sequenceDiagram
    participant Caller as "消费者 (Streaming / Render)"
    participant Lane as "IoLane (Quota)"
    participant Queue as "Dispatcher Queue (<=256)"
    participant Worker as "engine-io-i 工作线程"

    Caller->>Lane: "try_submit(IoRequest, read_fn)"
    alt "超过车道 max_bytes 或 max_requests==0"
        Lane-->>Caller: "Err(cannot fit lane limits)"
    else "全局队列满或配额不足"
        Lane-->>Caller: "Ok(None) (rejected += 1)"
    else "准入通过"
        Lane->>Queue: "扣减配额 + push(Job) + wake.notify_one()"
        Lane-->>Caller: "Ok(Some(IoTicket<T>))"
    end

    opt "调用方动态调整优先级"
        Caller->>Queue: "ticket.promote(higher_priority)"
    end

    Worker->>Queue: "Condvar::wait_while -> pop(max score)"
    Worker->>Worker: "catch_unwind(read_fn(&mut IoContext))"
    Note over Worker: "每线程 16 槽 (Path, generation, File) LRU 缓存"
    Worker->>Lane: "permit.settle() 原子竞争终态"
    alt "首次结算且未取消"
        Worker-->>Caller: "bounded(1) 通道发送 Ok(T)/Err"
        Caller->>Caller: "ticket.poll() -> Some(Result<T>)"
    else "已被 ticket.drop() 抢先结算为 Cancel"
        Worker->>Worker: "标记 Discard 并丢弃结果"
    end
    Note over Lane: "Job 与 IoTicket 均 Drop 后 Permit::drop 归还 outstanding 与 reserved_bytes"
```

### 4.2 `TripleBuffer` 跨线程零阻塞状态转换

```mermaid
flowchart LR
    subgraph GT["生产者线程 (GT / Runtime)"]
        W1["write_slot_mut() 覆写槽位 w"] --> W2["publish(): state.swap(w | 0x80, AcqRel)"]
        W2 --> W3["获得旧中间槽作为新 w"]
    end

    S["共享 AtomicU8 state = (dirty << 7) | m"]

    subgraph UI["消费者线程 (gpui UI)"]
        R1["latest(): state.load(Acquire)"] --> R2{"dirty == 1 ?"}
        R2 -->|"否"| R4["current() 继续读取原槽 r"]
        R2 -->|"是"| R3["state.swap(r, AcqRel) 交换最新槽为新 r"]
        R3 --> R4
    end

    W2 -.->|"Release 写发布"| S
    S -.->|"Acquire 读获取"| R1
    R3 -.->|"Release 归还旧读槽"| S
```

### 4.3 线程归属与隔离策略

- **`WorkerPool`**：每个实例独占 Rayon `ThreadPool`（线程命名为 `{prefix}-{i}`），禁止跨池共享 `worker_index`；支持在任务内合法嵌套调用同一池的 `parallel_for`，并在任务闭包 panic 时由 Rayon 将 panic 传播回调用方，池本身保持健康可复用。
- **`IoPool`**：独立操作系统阻塞线程（`engine-io-{i}`），与计算密集型 Rayon 池完全解耦，避免磁盘阻塞拖垮 CPU 帧模拟；每个工作线程独占自己的 `FileCache`（16 槽 LRU，避免文件句柄 seek 游标跨线程争用）；`Owner::drop` 时先排空队列、唤醒所有线程并安全跳过“最后引用在工作线程自身析构”时的自 `join` 死锁。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 上游输入与下游消费者

- **上游依赖**：`engine-core`（仅使用 `engine_core::trace::{Trace, TraceFrame}`）；外部依赖 `rayon`、`crossbeam-channel`、`anyhow`。
- **下游消费矩阵**：
  - `engine-world`：ECS 调度并行波次执行（`WorkerPool::for_each_selected_mut`、`count_chunks_mut`）。
  - `engine-uaf`：多角色动画并行求值。
  - `engine-telemetry`（启用 `bridge` feature 时）：使用 `TripleBuffer` 向 `engine-ui` 发布 `TelemetrySnapshot`。
  - `engine-render-core`：多线程命令缓冲区并行录制（依赖 `WorkerPool::try_map_chunks` 与 `TaskContext::worker_index`）及流式页面/纹理异步加载（`IoPool` / `IoLane`）。
  - `engine-runtime`：创建并装配全局计算线程池、渲染线程池与共享 `IoPool`。

### CI 依赖边界（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

- `engine-jobs` 严禁依赖任何 `scene-*` 或高层子系统（物理、渲染、世界存储），保持纯基础设施定位。
- `engine-telemetry` 在边界检查中被白名单允许依赖 `engine-core` 与 `engine-jobs`（用于 `TripleBuffer`），但 `engine-ui` 不可直接依赖 `engine-jobs`，必须经由 `engine-telemetry` 的 `UiBridge` 通信。

---

## 6. 验证命令与测试覆盖

### 验证命令

```powershell
# 运行 engine-jobs 全部单元测试（含 pool / triple_buffer / io 并发测试）
cargo test -p engine-jobs

# 验证工作空间依赖边界
cargo test -p engine-runtime --test module_boundaries
```

### 单元测试覆盖清单

| 测试模块 | 测试用例 | 验证目标 |
| --- | --- | --- |
| [`pool.rs`](../../crates/engine-jobs/src/pool.rs) | `sparse_wave_visits_exactly_the_requested_slots` | 空集、单元素与稀疏递增索引切片的精确原位访问 |
| [`pool.rs`](../../crates/engine-jobs/src/pool.rs) | `parallel_for_sums_correctly` | 10,000 任务并行求和与 `worker_index < worker_count` 不变式 |
| [`pool.rs`](../../crates/engine-jobs/src/pool.rs) | `ordered_chunks_handle_errors_and_nested_use` | `try_map_chunks` 保序收集、错误短路及 `count_chunks_mut` 内嵌套 `parallel_for` |
| [`pool.rs`](../../crates/engine-jobs/src/pool.rs) | `panic_is_propagated_and_pool_is_reusable` | 任务 panic 正确传播回调用线程且线程池后续仍可复用 |
| [`triple_buffer.rs`](../../crates/engine-jobs/src/triple_buffer.rs) | `triple_buffer_handoff` | 连续多次写覆盖下读者 `current()` 稳定不变与 `latest()` 跳跃获取最新值 |
| [`io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `bounds_promotion_cancellation_and_lane_isolation` | 双车道配额独立背压、取消释放、优先级提升与实际执行序 `[1, 3, 2]` |
| [`io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `failure_and_worker_panic_are_delivered_without_losing_the_worker` | 越界读错误与闭包 panic 隔离交付，工作线程不崩溃且继续服务后续读请求 |
| [`io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `age_eventually_beats_a_continuous_urgent_stream` | 持续注入 `u16::MAX` 优先级流时，优先级 0 任务在 $\le 65$ 次派发内必被执行 |
| [`io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `impossible_request_fails_without_reserving_or_retrying` | 超过车道上限或零请求限额时同步返回 `Err` 且不污染统计计数 |
| [`io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `discarding_an_unread_result_is_not_a_second_terminal_outcome` | 已完成/已失败结果未 `poll` 即被 `drop` 时不重复计为 `cancelled` |
| [`io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `cancellation_after_dispatch_holds_quota_until_the_reader_leaves` | 已派发任务取消后配额维持锁定直至工作线程真正退出读操作 |
