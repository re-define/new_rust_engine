# `engine-jobs` 模块技术文档

> **架构层级**：Layer 0 — 多核工作窃取 DAG 作业系统、老化防饥饿异步 I/O 与无锁流送原语层  
> **物理路径**：[`crates/engine-jobs/`](../../crates/engine-jobs/)

---

## 1. 模块定位与核心职责

`engine-jobs` 基于 `crossbeam-deque` + `parking_lot` + `core_affinity` 构建引擎自研轻量级并发底座，承担四大核心职责：

1. **隔离式多优先级工作线程池（`WorkerPool`）**：提供 `High` / `Normal` / `Background` 三级调度、SMT 物理核散列亲和性绑定、严格独占的 `0..worker_count` 线程槽位契约（直接支撑 Vulkan 每线程无锁 `VkCommandPool` 二级命令并行录制）以及防死锁嵌套作用域并行。
2. **零全局屏障计数器驱动 DAG（`JobHandle<T>` & `ScopedJobGraph`）**：支持 `'static` 异构返回值异步任务链与借用栈内存的 `'scope` 声明式任务图，前驱归零瞬间即时解锁后继。
3. **配额隔离与老化防饥饿阻塞 I/O 池（`IoPool` / `IoLane`）**：按流送域（世界分区 `.wcell`、虚拟几何 `.ndag`、虚拟纹理 `.vtex`）独立限制并发请求数与预约字节，内置排队动态提权、`Drop` 即时取消与 16 槽 LRU 文件句柄缓存。
4. **世代守卫页流送状态机（`PageStreamer<K, P>`）与无等待三缓冲（`TripleBuffer<T>`）**：统一管理异步页在途去重、帧预算安装、双预算带 Pin 保护 LRU 驱逐，以及 GT $\to$ UI 零阻塞遥测快照投递。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：`anyhow`、`core_affinity`、`crossbeam-channel`、`crossbeam-deque`、`engine-core`、`parking_lot`。

| 源码文件 | 核心公开类型 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-jobs/src/lib.rs) | 顶层重导出 | 统一导出 `WorkerPool`、DAG、`IoPool`、`PageStreamer` 与 `TripleBuffer` |
| [`src/pool/`](../../crates/engine-jobs/src/pool/) (`mod.rs` / `worker.rs` / `parallel.rs` / `tests.rs`) | `JobPriority`、`CoreAffinityPolicy`、`PoolConfig`、`TaskContext`、`PoolStats`、`WorkerPool`、`JobScope` | 工作线程池生命周期与物理核亲和绑定 (`mod.rs`)、Chase-Lev 窃取循环与自适应自旋休眠 (`worker.rs`)、`ScopeLatch` / `JobScope` 及 `parallel_for` / `count_chunks_mut` / `try_map_*` (`parallel.rs`) |
| [`src/dag.rs`](../../crates/engine-jobs/src/dag.rs) | `JobDep`、`JobHandle<T>`、`JobNodeId`、`ScopedJobGraph` | 引用计数驱动的 `'static` 异步依赖句柄与 `'scope` 栈借用零屏障 DAG 执行器 |
| [`src/io.rs`](../../crates/engine-jobs/src/io.rs) + [`src/io/worker.rs`](../../crates/engine-jobs/src/io/worker.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoReceipt`、`IoTicket<T>`、`IoContext`、`IoStats` | 多车道预约配额、单次原子结算许可 `Permit`、线性老化优先队列与线程局部文件句柄缓存 |
| [`src/streamer.rs`](../../crates/engine-jobs/src/streamer.rs) + [`src/streamer/tests.rs`](../../crates/engine-jobs/src/streamer/tests.rs) | `PageStreamerConfig`、`PageStreamerStats`、`ReadyPage<K, P>`、`PageStreamer<K, P>` | 世代隔离异步流送队列、帧安装限流与页数/字节双上限 LRU 驱逐器 |
| [`src/triple_buffer.rs`](../../crates/engine-jobs/src/triple_buffer.rs) | `TripleBuffer`、`TripleWriter<T>`、`TripleReader<T>` | 单字节原子交换无锁 SPSC 最新快照通道 |

---

## 3. 核心数据结构与并发不变量

| 结构 | 内部状态与内存序不变量 |
| :--- | :--- |
| `CURRENT_WORKER` (`pool.rs`) | `thread_local! { Cell<Option<ActiveWorker>> }` + RAII `WorkerThreadGuard`：存储 `(pool_id, index, local: *const Worker<JobBox>)`，精确识别当前线程是否隶属目标 `WorkerPool` 并直接向本线程 Chase-Lev LIFO 队列推入 `High`/`Normal` 子任务与 `ScopedJobGraph` 解锁后继（`enqueue_local_or_global` / `enqueue_batch_local_or_global`），嵌套 `pop_for_nested` 优先弹本地 LIFO，空闲 Worker 经 `Stealer` 窃取（实测 `stolen_jobs > 0`）。 |
| `PendingJob` / `RuntimeNode` (`dag.rs`) | `pending_deps: AtomicU32` 初始化为 `1 + prerequisites.len()`（额外 `+1` 注册哨兵防止前置任务在依赖挂接循环尚未结束时提前减至 0 抢跑）；在 `ScopedJobGraph` 中每个节点持 `remaining_deps: AtomicU32` 与无锁 `UnsafeCell<Option<Task>>` 一次性取出槽（免除节点执行热路径 `Mutex` 开销），核心原子计数与槽位均以 64 B `CachePadded<T>` 隔离消除伪共享，最后完成的前驱 (`fetch_sub(1, AcqRel) == 1`) 直接批量投递解锁后继。 |
| `Permit` (`io.rs`) | `{ quota: Arc<Quota>, bytes: u64, settled: AtomicBool }`：`settle()` 通过 `!settled.swap(true, AcqRel)` 保证**正常完成 / 票据取消 (`IoTicket::drop`) / 池销毁**三路径至多一方计入终态统计；`outstanding` 与 `reserved_bytes` 严格延迟至 `Permit::drop`（即底层阻塞读真正返回且票据销毁后）才释放，杜绝取消瞬间内存配额超发。 |
| `TripleBuffer<T>` (`triple_buffer.rs`) | `slots: [UnsafeCell<T>; 3]` + `state: AtomicU8`（低 2 位 `0x03` 为居中交换槽索引 `0..=2`，最高位 `0x80` 为 `dirty` 标志）。Writer、Middle、Reader 恒为 `{0, 1, 2}` 的互不重叠全排列，无锁零阻塞。 |

---

## 4. 关键接口契约

1. **`TaskContext.worker_index` 严格独占契约**：
   - 池内任何任务拿到的 `ctx.worker_index` 恒满足 $0 \le \text{idx} < W$，且任意时刻无两线程共享同一 `worker_index`。
   - **外部主调线程不窃取契约**：当 GT 或 RT 主线程调用 `pool.scope(...)` 或 `handle.wait()` 时，外部线程**仅自旋/条件变量等待，绝不进池偷跑任务**（从而保证 `engine-render-worker` 池内所有二级 `VkCommandBuffer` 录制只发生在拥有合法 `0..W` 独立 `VkCommandPool` 的渲染 Worker 上）；而池内 Worker 发生嵌套 `scope` 等待时调用 `pop_for_nested(worker_index)` 以自身槽位继续泵送任务，单线程池嵌套亦不死锁。
2. **Panic 异常安全契约**：
   - 所有任务闭包均包裹在 `std::panic::catch_unwind` 内。若某子任务 Panic，`ScopeBarrierGuard::drop` / `DagWaitGuard::drop` **必须先阻塞排空全部在途兄弟任务**（确保被 `'scope` 借用的栈内存不被提前悬垂释放），随后在主调线程通过 `resume_unwind` 重抛首个捕获的 Panic，且 Worker 线程本身不退出。
3. **`IoLane::try_submit` 三态背压契约**：
   - `Err(_)`：单请求超出该车道永久配额上限（不可重试错误）；
   - `Ok(None)`：全局队列满（256）或当前车道 `outstanding` / `reserved_bytes` 触顶（临时背压，计入 `stats.rejected`，调用方留待下帧重试）；
   - `Ok(Some(IoTicket<T>))`：成功预约并入队，丢弃 `IoTicket` 即自动标记取消。

---

## 5. 核心算法与数学公式

### 5.1 SMT 物理核优先散列绑定（`CoreAffinityPolicy::SpreadPhysical`）

设系统逻辑核心数为 $n$。当 $n \ge 4 \land n \bmod 2 = 0$ 时，记物理核数 $P = n / 2$，对带物理核偏移 `phys_off` 的第 $\text{idx}$ 个 Worker 令 $s = \text{phys\_off} + \text{idx}$：

$$
\text{pass} = \left\lfloor \frac{s}{P} \right\rfloor \bmod 2, \qquad
\text{phys} = s \bmod P, \qquad
\text{core} = \text{cores}\bigl[(2 \cdot \text{phys} + \text{pass}) \bmod n\bigr]
$$

首轮（$\text{pass}=0$）将工作线程均匀铺满所有偶数编号独立物理核，仅当线程数超过 $P$ 时第二轮（$\text{pass}=1$）才落入奇数 SMT 超线程核；双池（GT WorkerPool 与 RT WorkerPool）通过错开 `phys_off` 避免争抢同一组物理核。

### 5.2 并行循环分块与自适应自旋休眠

- `parallel_for_with_priority` 分块粒度与零装箱窃取：在栈上分配共享 `AtomicUsize` 游标并仅派生 `W.min(chunk_count)` 个轻量任务闭包（消除 `4W` 次 `Vec<Range>` 与 `Box<dyn FnOnce>` 堆分配），每个 Worker 原子递增游标动态拉取未处理分块；`IoContext::read_range` 累计追踪总读取字节（`self.bytes.checked_add(len) <= self.permit.bytes`），杜绝多次分段调用绕过配额。

$$
C_{\text{target}} = \max(1,\; 4W), \qquad
G = \max\!\left(1,\; G_{\min},\; \left\lceil \frac{N}{C_{\text{target}}} \right\rceil\right)
$$

- **两段式自旋休眠**：空闲 Worker 先执行 `spin_iters`（默认 32）次 `spin_loop()`，每 8 次迭代重探一次任务队列；仍为空则在 `park_lock` 内执行 `sleeping.fetch_add(1, SeqCst)` 并二次校验 `!shutdown && !has_any_work()` 后挂起于 `Condvar`。入队端执行 `fence(SeqCst)` 后仅当 `sleeping.load(SeqCst) > 0` 时唤醒休眠线程。

### 5.3 `IoPool` 线性老化防饥饿打分方程

每次 I/O 线程取任务时，基于全局已派发序号 `dispatched` 与任务入队序号 `queued_at` 计算动态得分：

$$
\text{age} = \text{dispatched} - \text{queued\_at}, \qquad
\text{score} = \text{priority} + 1024 \cdot \text{age}
$$

由于静态优先级 `priority` 为 `u16`（上限 $65{,}535$），任何 `priority = 0` 的低优预取请求在等待 $\lceil 65536 / 1024 \rceil = 64$ 次派发后得分即达 $65{,}536 > 65{,}535$，数学上保证必能超越持续涌入的最高优请求流（同分按 `Reverse(receipt.id)` 严格保持 FIFO）。

### 5.4 `TripleBuffer` 单字节无锁状态机

- **写入端发布（`publish`）**：`prev = state.swap(write_idx | 0x80, AcqRel); write_idx = prev & 0x03;`
- **读取端拉取（`latest`）**：若 `(state.load(Acquire) & 0x80) != 0`，则执行 `prev = state.swap(read_idx, AcqRel); read_idx = prev & 0x03;` 原子换入最新槽并清零 `dirty` 位；否则直接零原子写复用当前 `read_idx` 槽位。
