# `engine-jobs` 模块技术文档

> **架构层级**：Layer 0 — 多核工作窃取 DAG 作业系统、老化防饥饿异步 I/O 与无锁流送原语层  
> **物理路径**：[`crates/engine-jobs/`](../../crates/engine-jobs/)

---

## 1. 模块定位与核心职责

`engine-jobs` 基于 `crossbeam-deque` + `parking_lot` + `core_affinity` 构建引擎自研轻量级并发底座，承担四大核心职责：

1. **隔离式多优先级工作线程池（`WorkerPool`）**：提供 `High` / `Normal` / `Background` 三级调度、SMT 物理核散列亲和性绑定、严格独占的 `0..worker_count` 线程槽位契约（直接支撑 Vulkan 每线程无锁 `VkCommandPool` 二级命令并行录制）以及防死锁嵌套作用域并行。
2. **零全局屏障计数器驱动 DAG（`JobHandle<T>` & `ScopedJobGraph`）**：支持 `'static` 异构返回值异步任务链与借用栈内存的 `'scope` 声明式任务图，前驱归零瞬间即时解锁后继。
3. **配额隔离与老化防饥饿阻塞 I/O 池（`IoPool` / `IoLane`）**：按流送域（世界分区 `.wcell`、虚拟几何 `.ndag`、虚拟纹理 `.vtex`）独立限制并发请求数与预约字节，内置排队动态提权、丢弃票据取消排队任务并通知在途读取与 16 槽 LRU 文件句柄缓存。
4. **世代守卫页流送状态机（`PageStreamer<K, P>`）与无等待三缓冲（`TripleBuffer<T>`）**：统一管理异步页在途去重、帧预算安装、双预算带 Pin 保护 LRU 驱逐，以及 GT $\to$ UI 零阻塞遥测快照投递。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：`anyhow`、`core_affinity`、`crossbeam-channel`、`crossbeam-deque`、`engine-core`、`parking_lot`。

| 源码文件 | 核心公开类型 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-jobs/src/lib.rs) | 顶层重导出 | 统一导出 `WorkerPool`、DAG、`IoPool`、`PageStreamer` 与 `TripleBuffer` |
| [`src/pool/`](../../crates/engine-jobs/src/pool/) (`mod.rs` / `worker.rs` / `parallel.rs` / `tests.rs`) | `JobPriority`、`CoreAffinityPolicy`、`PoolConfig`、`TaskContext`、`PoolStats`、`WorkerPool`、`JobScope` | 工作线程池生命周期与物理核亲和绑定 (`mod.rs`)、Chase-Lev 窃取循环与自适应自旋休眠 (`worker.rs`)、`ScopeLatch` / `JobScope` 及 `parallel_for` / `count_chunks_mut` / `try_map_*` (`parallel.rs`) |
| [`src/dag.rs`](../../crates/engine-jobs/src/dag.rs) + [`src/dag/scoped.rs`](../../crates/engine-jobs/src/dag/scoped.rs) + [`src/dag/tests.rs`](../../crates/engine-jobs/src/dag/tests.rs) | `JobDep`、`JobHandle<T>`、`JobNodeId`、`ScopedJobGraph` | 引用计数驱动的 `'static` 异步依赖句柄 (`src/dag.rs`) 与 `'scope` 栈借用零屏障 DAG 执行器 (`src/dag/scoped.rs`) |
| [`src/io.rs`](../../crates/engine-jobs/src/io.rs) + [`src/io/worker.rs`](../../crates/engine-jobs/src/io/worker.rs) + [`src/io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoReceipt`、`IoTicket<T>`、`IoContext`、`IoStats` | 多车道预约配额、单次原子结算许可 `Permit`、线性老化优先队列与线程局部文件句柄缓存 |
| [`src/streamer.rs`](../../crates/engine-jobs/src/streamer.rs) + [`src/streamer/tests.rs`](../../crates/engine-jobs/src/streamer/tests.rs) | `PageStreamerConfig`、`PageStreamerStats`、`ReadyPage<K, P>`、`PageStreamer<K, P>` | 世代隔离异步流送队列、帧安装限流与页数/字节双上限 LRU 驱逐器 |
| [`src/triple_buffer.rs`](../../crates/engine-jobs/src/triple_buffer.rs) | `TripleBuffer`、`TripleWriter<T>`、`TripleReader<T>` | 单字节原子交换无锁 SPSC 最新快照通道 |

---

## 3. 核心数据结构与并发不变量

| 结构 | 内部状态与内存序不变量 |
| :--- | :--- |
| `CURRENT_WORKER` (`pool/worker.rs`) | `thread_local! { Cell<Option<ActiveWorker>> }` + RAII `WorkerThreadGuard`：存储 `(pool_id, index, local: *const Worker<JobBox>)`，精确识别当前线程是否隶属目标 `WorkerPool` 并直接向本线程 Chase-Lev LIFO 队列推入 `High`/`Normal` 子任务与 `ScopedJobGraph` 解锁后继（`enqueue_local_or_global` / `enqueue_batch_local_or_global`），嵌套 `pop_for_nested` 优先弹本地 LIFO，空闲 Worker 经 `Stealer` 窃取（实测 `stolen_jobs > 0`）。 |
| `PendingJob` (`src/dag.rs`) / `RuntimeNode` (`src/dag/scoped.rs`) | `pending_deps: AtomicU32` 初始化为 `1 + prerequisites.len()`（额外 `+1` 注册哨兵防止前置任务在依赖挂接循环尚未结束时提前减至 0 抢跑）；在 `ScopedJobGraph` 中每个节点持 `remaining_deps: AtomicU32` 与无锁 `UnsafeCell<Option<JobFn>>` 一次性取出槽（免除节点执行热路径 `Mutex` 开销），最后完成的前驱 (`fetch_sub(1, AcqRel) == 1`) 直接批量投递解锁后继（线程池热原子计数器以 64 B `CachePadded<T>` 隔离消除伪共享）。 |
| `Permit` (`io.rs`) | 工作线程与票据各持一份 `Arc<Permit>`。`settle()` 通过 `!settled.swap(true, AcqRel)` 保证完成、消费端取消、池关闭仅一方结算。票据在收到结果、进入同步等待或被丢弃时释放其引用。最后一份引用释放后才退还 `outstanding` 和 `reserved_bytes`，运行中取消不会提前释放额度。 |
| `TripleBuffer<T>` (`triple_buffer.rs`) | `slots: [UnsafeCell<T>; 3]` + `state: AtomicU8`（低 2 位 `0x03` 为居中交换槽索引 `0..=2`，最高位 `0x80` 为 `dirty` 标志）。Writer、Middle、Reader 恒为 `{0, 1, 2}` 的互不重叠全排列，无锁零阻塞。 |

---

## 4. 关键接口契约

1. **`TaskContext.worker_index` 严格独占契约**：
   - 池内任何任务拿到的 `ctx.worker_index` 恒满足 $0 \le \text{idx} < W$，且任意时刻无两线程共享同一 `worker_index`。
   - **外部主调线程不窃取契约**：当 GT 或 RT 主线程调用 `pool.scope(...)` 或 `handle.wait()` 时，外部线程**仅自旋/条件变量等待，绝不进池偷跑任务**（从而保证 `engine-render-worker` 池内所有二级 `VkCommandBuffer` 录制只发生在拥有合法 `0..W` 独立 `VkCommandPool` 的渲染 Worker 上）；而池内 Worker 发生嵌套 `scope` 等待时调用 `pop_for_nested(worker_index)` 以自身槽位继续泵送任务，单线程池嵌套亦不死锁。
2. **Panic 异常安全契约**：
   - 所有任务闭包均包裹在 `std::panic::catch_unwind` 内。若某子任务 Panic，`ScopeBarrierGuard::drop`（`scope` 与 `ScopedJobGraph` 共用）**必须先阻塞排空全部在途兄弟任务**（确保被 `'scope` 借用的栈内存不被提前悬垂释放），随后在主调线程通过 `resume_unwind` 重抛首个捕获的 Panic，且 Worker 线程本身不退出。
3. **`IoLane::try_submit` 三态背压契约**：
   - `Err(_)`：单请求超出该车道永久配额上限（不可重试错误）；
   - `Ok(None)`：全局队列满（256）或当前车道 `outstanding` / `reserved_bytes` 触顶（临时背压，计入 `stats.rejected`，调用方留待下帧重试）；
   - `Ok(Some(IoTicket<T>))` 表示已预约并入队。丢弃尚未结算的票据会触发取消，丢弃已经完成的结果不会重复记为取消。
4. **票据的一次性消费**。普通帧用 `poll(&mut self)`，显式同步屏障可用 `wait(self) -> Result<T>` 复用同一个读取请求。读失败与线程池关闭均向调用方返回错误。已消费的票据仍可读取 `receipt()`，再次轮询返回 `None`，重复等待返回错误。I/O 工作线程调用 `wait` 会立即返回错误，防止嵌套等待耗尽线程池。解码结果移交后，由消费模块对等待发布的内存单独计费。以 [世界区块队列](engine-world.md) 为例，工作线程回传 `(CellRows, u64)`，后者为已解码逻辑载荷大小。游戏线程对已就绪且尚未提交的行继续记账。
5. **页安装时序**。`PageStreamer` 轮询时原地移除已完成项，避免分配临时完成列表和再次查表。`bump_generation` 独占清空在途与就绪项。同步调用 `insert_resident` 会先取消同键请求并清除未发布旧页，防止后续按帧安装覆盖新内容。

---

## 5. 核心算法与数学公式

### 5.1 SMT 物理核优先散列绑定（`CoreAffinityPolicy::SpreadPhysical`）

设系统逻辑核心数为 $n$。当 $n \ge 4 \land n \bmod 2 = 0$ 时，记物理核数 $P = n / 2$，对带物理核偏移 `phys_off` 的第 $\text{idx}$ 个 Worker 令 $s = \text{phys\_off} + \text{idx}$：

$$
\text{pass} = \left\lfloor \frac{s}{P} \right\rfloor \bmod 2, \qquad
\text{phys} = s \bmod P, \qquad
\text{core} = \text{cores}\bigl[(2 \cdot \text{phys} + \text{pass}) \bmod n\bigr]
$$

当 `phys_off = 0` 时，首轮优先选择偶数槽，随后选择奇数槽。这种排布假定相邻逻辑核属于同一物理核，具体映射取决于操作系统。`engine_sim::create_default_pools` 在可用并行度达到 `2 * (worker_threads + 2)` 时使用 `SpreadPhysical(2)`，否则不设置亲和性。`EngineRuntime` 只创建一个共享的 `WorkerPool` 供仿真与渲染线程使用，另外创建 `IoPool` 处理阻塞读取。

### 5.2 并行循环分块与自适应自旋休眠

- `parallel_for_with_priority` 分块粒度与零装箱窃取：在栈上分配共享 `AtomicUsize` 游标并仅派生 `W.min(chunk_count)` 个轻量任务闭包（消除 `4W` 次 `Vec<Range>` 与 `Box<dyn FnOnce>` 堆分配），每个 Worker 原子递增游标动态拉取未处理分块；`IoContext::read_range` 累计追踪总读取字节（`self.bytes.checked_add(len) <= self.permit.bytes`），杜绝多次分段调用绕过配额。

$$
C_{\text{target}} = \max(1,\; 4W), \qquad
G = \max\!\left(1,\; G_{\min},\; \left\lceil \frac{N}{C_{\text{target}}} \right\rceil\right)
$$

- **两段式自旋休眠**：空闲 Worker 先执行 `spin_iters`（默认 32）次 `spin_loop()`，每 8 次迭代重探一次任务队列；仍为空则在 `park_lock` 内执行 `sleeping.fetch_add(1, SeqCst)` 并二次校验 `!shutdown && !has_any_work()` 后挂起于 `Condvar`。入队端执行 `fence(SeqCst)` 后仅当 `sleeping.load(Relaxed) > 0` 时唤醒休眠线程。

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
