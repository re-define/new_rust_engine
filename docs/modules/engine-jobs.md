# `engine-jobs` — 计算调度、异步读取与三缓冲

- **Crate 路径**　[`crates/engine-jobs`](../../crates/engine-jobs/Cargo.toml)
- **实现入口**　[dag.rs](../../crates/engine-jobs/src/dag.rs) · [io.rs](../../crates/engine-jobs/src/io.rs) · [triple_buffer.rs](../../crates/engine-jobs/src/triple_buffer.rs)

## 职责与边界

计算池承担有依赖的并行工作，I/O 池管理可排队和取消的读取。请求是否仍符合场景代次由发布者判断，任务池只保证执行、结果和票据的生命周期。

## 数据流与生命周期

提交方先预留任务槽和字节，再把工作交给对应池。计算任务完成后解锁下游节点。I/O 结果由持票方轮询，未使用的结果也需完成或取消，避免额度跨帧占用。

### 并发不变量

| 结构 | 内部状态与内存序不变量 |
| :--- | :--- |
| `CURRENT_WORKER` (`pool/worker.rs`) | `thread_local! { Cell<Option<ActiveWorker>> }` + RAII `WorkerThreadGuard`：存储 `(pool_id, index, local: *const Worker<JobBox>)`，识别当前线程是否隶属目标 `WorkerPool` 并向本线程 Chase-Lev LIFO 队列推入 `High`/`Normal` 子任务与 `ScopedJobGraph` 解锁后继（`enqueue_local_or_global` / `enqueue_batch_local_or_global`）；嵌套 `pop_for_nested` 优先弹本地 LIFO，空闲 Worker 经 `Stealer` 窃取。 |
| `PendingJob` (`src/dag.rs`) / `RuntimeNode` (`src/dag/scoped.rs`) | `pending_deps: AtomicU32` 初始化为 `1 + prerequisites.len()`（额外 `+1` 注册哨兵防止前置任务在依赖挂接循环结束前提前减至 0 抢跑）；`ScopedJobGraph` 节点持 `remaining_deps: AtomicU32` 与无锁 `UnsafeCell<Option<JobFn>>` 一次性取出槽，最后完成的前驱（`fetch_sub(1, AcqRel) == 1`）直接批量投递解锁后继；线程池热原子计数器以 64 B `CachePadded<T>` 隔离避免伪共享。 |
| `Permit` (`io.rs`) | 工作线程与票据各持一份 `Arc<Permit>`。`settle()` 通过 `!settled.swap(true, AcqRel)` 保证完成、消费端取消、池关闭仅一方结算。票据在收到结果、进入同步等待或被丢弃时释放其引用；最后一份引用释放后才退还 `outstanding` 与 `reserved_bytes`，运行中取消不会提前释放额度。 |
| `TripleBuffer<T>` (`triple_buffer.rs`) | `slots: [UnsafeCell<T>; 3]` + `state: AtomicU8`（低 2 位 `0x03` 为居中交换槽索引 `0..=2`，最高位 `0x80` 为 `dirty` 标志）。Writer、Middle、Reader 恒为 `{0, 1, 2}` 的互不重叠全排列，无锁无阻塞。 |

### 关键接口契约

1. **`TaskContext.worker_index` 严格独占契约**
   - 池内任何任务拿到的 `ctx.worker_index` 恒满足 $0 \le \text{idx} < W$，任意时刻无两线程共享同一 `worker_index`。
   - **外部主调线程不窃取契约**　当 GT 或 RT 主线程调用 `pool.scope(...)` 或 `handle.wait()` 时，外部线程仅自旋/条件变量等待，不进池窃取任务（保证渲染二级 `VkCommandBuffer` 录制只发生在拥有独立 `0..W` `VkCommandPool` 的渲染 Worker 上）；池内 Worker 嵌套 `scope` 等待时调用 `pop_for_nested(worker_index)` 以自身槽位继续泵送任务，单线程池嵌套亦不死锁。
2. **Panic 异常安全契约**
   - 子任务发生 panic 时，`scope` 与 `ScopedJobGraph` 共用的 `ScopeBarrierGuard` 先等在途任务全部完成，再由调用线程重抛首个捕获的异常。任务完成前，借用的栈内存一直有效。
   - [批量派发](../../crates/engine-jobs/src/pool/parallel.rs)在入队前检查等待计数能否容纳整批。`spawn_n_with_priority` 的生成函数若在中途发生 panic，只撤销尚未生成的任务计数，唤醒工作线程处理已入队的部分，再继续传播原异常。即使首项就失败，作用域退出也不会等一个从未入队的任务。
3. **`IoLane::try_submit` 三态背压与配额契约**
   - `Err(_)`：单请求超出该车道永久配额上限（不可重试）；
   - `Ok(None)`：全局队列满（256）或当前车道 `outstanding` / `reserved_bytes` 触顶（临时背压，计入 `stats.rejected`，调用方留待下帧重试）；
   - 返回 `Ok(Some(IoTicket<T>))` 表示已预约并入队。丢弃尚未结算的票据触发取消，丢弃已完成结果不重复记为取消。
   - [分段读取](../../crates/engine-jobs/src/io/worker.rs)供几何页、虚拟纹理和 HLOD 归档共用。工作线程按路径和注册代次缓存句柄及文件长度，同路径替换文件必须换代。`read_range` 在分配前校验累计读取额度、区间加法与文件末尾，越界错误保留路径和范围。跨请求遥测 `bytes_read` 到达 `u64::MAX` 后饱和，每个请求的预约与归还仍按实际额度计算。
4. **票据一次性消费**　普通帧用 `poll(&mut self)`，显式同步屏障用 `wait(self) -> Result<T>` 复用同一读取请求；读失败与池关闭均返回错误。已消费票据仍可读 `receipt()`，再次 `poll` 返回 `None`，重复 `wait` 返回错误。I/O 工作线程调用 `wait` 立即返回错误以防耗尽线程池。解码结果移交后由消费方对等待发布的内存单独计费（如[世界区块队列](engine-world.md)回传 `(CellRows, u64)` 逻辑载荷字节）。
5. **页安装时序**　`PageStreamer` 轮询时原地移除已完成项；`bump_generation` 独占清空在途与就绪项；同步 `insert_resident` 会先取消同键请求并清除未发布旧页，防止后续按帧安装覆盖新内容。

### 计算方法与适用条件

#### 跨池前置任务与关停

[`launch_after`](../../crates/engine-jobs/src/dag.rs) 按前置句柄的来源池登记依赖。只有实际挂接到未完成外池任务的后继需要延长目标池寿命。注册哨兵释放前，后继执行闭包取得一份工作线程使用权，写入结果并通知所有下游后归还。前置任务 panic 也会通知下游，读取其 `JobHandle::wait` 时仍会重抛异常。

[目标池](../../crates/engine-jobs/src/pool/mod.rs)先销毁时，若外池前置仍可能唤醒后继，销毁方立即返回，避免阻塞前置任务的完成。最后一份使用权释放时通知全部工作线程排空并退出，不在工作线程上等待自己或其他线程。使用权只弱引用调度器，保留 `JobDep` 不会延长线程寿命。普通同池任务仍走原来的关停等待。跨池依赖必须能最终完成，循环等待不会被自动解除。

#### SMT 物理核优先散列绑定（`CoreAffinityPolicy::SpreadPhysical`）

设系统逻辑核心数为 $n$。当 $n \ge 4 \land n \bmod 2 = 0$ 时，记物理核数 $P = n / 2$，对带物理核偏移 `phys_off` 的第 $\text{idx}$ 个 Worker 令 $s = \text{phys\_off} + \text{idx}$：

$$
\text{pass} = \left\lfloor \frac{s}{P} \right\rfloor \bmod 2, \qquad
\text{phys} = s \bmod P, \qquad
\text{core} = \text{cores}\bigl[(2 \cdot \text{phys} + \text{pass}) \bmod n\bigr]
$$

当 `phys_off = 0` 时，首轮优先选择偶数槽，随后选择奇数槽（假定相邻逻辑核属于同一物理核，具体映射取决于操作系统）。`engine_sim::create_default_pools` 在可用并行度达到 `2 * (worker_threads + 2)` 时使用 `SpreadPhysical(2)`，否则不设置亲和性。`EngineRuntime` 创建单个共享 `WorkerPool` 供仿真与渲染线程使用，并另建 `IoPool` 处理阻塞读取。

#### 并行循环分块与自适应自旋休眠

- `parallel_for_with_priority` 在栈上分配共享 `AtomicUsize` 游标并派生 `W.min(chunk_count)` 个任务闭包，各 Worker 原子递增游标动态拉取未处理分块：

$$
C_{\text{target}} = \max(1,\; 4W), \qquad
G = \max\!\left(1,\; G_{\min},\; \left\lceil \frac{N}{C_{\text{target}}} \right\rceil\right)
$$

- **两段式自旋休眠**　空闲 Worker 先执行 `spin_iters`（默认 32）次 `spin_loop()`，每 8 次重探任务队列。仍为空则在 `park_lock` 内执行 `sleeping.fetch_add(1, SeqCst)` 并二次校验 `!shutdown && !has_any_work()` 后挂起于 `Condvar`。入队端执行 `fence(SeqCst)` 后仅当 `sleeping.load(Relaxed) > 0` 时唤醒休眠线程。

#### `IoPool` 线性老化防饥饿打分方程

每次 I/O 线程取任务时，基于全局已派发序号 `dispatched` 与任务入队序号 `queued_at` 计算动态得分：

$$
\text{age} = \text{dispatched} - \text{queued\_at}, \qquad
\text{score} = \text{priority} + 1024 \cdot \text{age}
$$

由于静态优先级 `priority` 为 `u16`（上限 $65{,}535$），任意 `priority = 0` 的低优预取请求在等待 $\lceil 65536 / 1024 \rceil = 64$ 次派发后得分即达 $65{,}536 > 65{,}535$，保证超越持续涌入的高优请求流（同分按 `Reverse(receipt.id)` 保持 FIFO）。

#### `TripleBuffer` 单字节无锁状态机

- **写入端发布（`publish`）**　`prev = state.swap(write_idx | 0x80, AcqRel); write_idx = prev & 0x03;`
- **读取端拉取（`latest`）**　若 `(state.load(Acquire) & 0x80) != 0`，则执行 `prev = state.swap(read_idx, AcqRel); read_idx = prev & 0x03;` 原子换入最新槽并清零 `dirty` 位。否则直接复用当前 `read_idx` 槽位。

## 修改与扩展

给新流送来源建立独立通道，定义计量单位和优先级。把等待依赖表示为图边，避免工作线程同步等待同一池中的后继工作。更换队列策略时保持取消和回执互斥。

### 源码布局

| 源码文件 | 核心公开类型 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-jobs/src/lib.rs) | 顶层重导出 | 导出 `WorkerPool`、DAG、`IoPool`、`PageStreamer` 与 `TripleBuffer` |
| [`src/pool/`](../../crates/engine-jobs/src/pool/) (`mod.rs` / `worker.rs` / `parallel.rs` / `tests.rs`) | `JobPriority`、`CoreAffinityPolicy`、`PoolConfig`、`TaskContext`、`PoolStats`、`WorkerPool`、`JobScope` | 线程池生命周期与物理核亲和绑定 (`mod.rs`)、Chase-Lev 窃取循环与自适应自旋休眠 (`worker.rs`)、`ScopeLatch` / `JobScope` 及 `parallel_for` / `count_chunks_mut` / `try_map_*` (`parallel.rs`) |
| [`src/dag.rs`](../../crates/engine-jobs/src/dag.rs) + [`src/dag/scoped.rs`](../../crates/engine-jobs/src/dag/scoped.rs) + [`src/dag/tests.rs`](../../crates/engine-jobs/src/dag/tests.rs) | `JobDep`、`JobHandle<T>`、`JobNodeId`、`ScopedJobGraph` | 引用计数驱动的 `'static` 异步依赖句柄与 `'scope` 栈借用无屏障 DAG 执行器 |
| [`src/io.rs`](../../crates/engine-jobs/src/io.rs) + [`src/io/worker.rs`](../../crates/engine-jobs/src/io/worker.rs) + [`src/io/tests.rs`](../../crates/engine-jobs/src/io/tests.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoReceipt`、`IoTicket<T>`、`IoContext`、`IoStats` | 多车道预约配额、单次原子结算许可 `Permit`、线性老化优先队列与线程局部 16 槽 LRU 文件句柄缓存 |
| [`src/streamer.rs`](../../crates/engine-jobs/src/streamer.rs) + [`src/streamer/tests.rs`](../../crates/engine-jobs/src/streamer/tests.rs) | `PageStreamerConfig`、`PageStreamerStats`、`ReadyPage<K, P>`、`PageStreamer<K, P>` | 世代隔离异步流送队列、帧安装限流与页数/字节双上限带 Pin 保护 LRU 驱逐器 |
| [`src/triple_buffer.rs`](../../crates/engine-jobs/src/triple_buffer.rs) | `TripleBuffer`、`TripleWriter<T>`、`TripleReader<T>` | 单字节原子交换无锁 SPSC 最新快照通道 |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-jobs`。

单线程回归 `panicking_factory_drains_the_published_prefix_and_propagates` 检查首项及中途失败、已入队任务完成、原异常传递与线程复用。`range_checks_precede_allocation_and_byte_telemetry_cannot_kill_the_worker` 检查越界拒绝后仍能读取有效区间，预约归零且下一请求能完成。

跨池回归 `late_foreign_dependencies_keep_the_target_alive_until_the_last_job_finishes` 检查目标池先销毁、两次迟到派发、同池后继与最终释放。`mixed_pool_prerequisites_forward_panics_and_retire_both_pools` 检查两个池相互派发的无环依赖、重复前置与异常传递。

多线程遍历按索引验证恰好一次，覆盖空区间、整块和尾块。单线程嵌套另验进展和线程上下文。队列长期不动时按请求 ID 核对预留、提升、执行、领取与取消。用单工作线程重跑依赖链，验证空图、失败路径及关停都能结束。
