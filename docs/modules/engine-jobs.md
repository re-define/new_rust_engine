# engine-jobs · 并行工作池、无锁三缓冲与优先级异步 IO

[模块索引](../modules.md) · [包清单](../../crates/engine-jobs/Cargo.toml) · [引擎全景架构](../architecture.md) · [基础设施](../infrastructure.md)

## 1. 模块作用与定位

`engine-jobs` 提供引擎内所有显式多线程并发原语，解决三类截然不同的并发需求：
1. **帧内汇合型 CPU 并行（`WorkerPool`）**：在同一阶段内把大量独立计算（ECS 原型页批处理、角色移动、UAF 姿态求值、二级命令缓冲录制）切分到固定工作线程，并在阶段边界确定性汇合。
2. **无锁最新态发布（`TripleBuffer`）**：让单生产者（游戏线程）与单消费者（UI 主线程）以各自频率交换共享快照，互不阻塞且零互斥锁。
3. **跨帧异步磁盘流送（`IoPool` / `IoLane`）**：在不阻塞游戏线程与渲染线程的前提下，按优先级老化、独立车道配额与线程局部句柄缓存异步读取 `.wcell` 分区、`.ndag` 几何页、`.vtex` 纹理块与静态归档。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [pool.rs](../../crates/engine-jobs/src/pool.rs) | `WorkerPool`、`TaskContext` | 封装独立命名的 `rayon::ThreadPool`，通过 `TaskContext` 暴露稳定 `worker_index` / `worker_count` / `frame_index`；提供 `parallel_for`、`for_each_selected_mut`（按严格递增索引切分非重叠可变切片）、`count_chunks_mut`、`try_map_chunks`（保序且任一块失败即整体报错），并自动挂载 `engine_core::trace::Trace` |
| [triple_buffer.rs](../../crates/engine-jobs/src/triple_buffer.rs) | `TripleBuffer`、`TripleWriter<T>`、`TripleReader<T>` | 3 槽位无等待 SPSC 交换，使用单个 `AtomicU8`（低 2 位编码中转槽 `0..=2`，最高位 `0x80` 标记脏态）；`write_slot_mut()` / `publish()` 与 `latest()` / `current()` 均为 O(1) 原子操作 |
| [io.rs](../../crates/engine-jobs/src/io.rs) & [io/worker.rs](../../crates/engine-jobs/src/io/worker.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoReceipt`、`IoTicket<T>`、`IoContext`、`IoStats` | `1..=32` 条 `engine-io-{i}` 后台线程 + 256 槽有界优先级老化队列；按业务车道隔离并发请求数 `max_requests` 与预留字节配额 `max_bytes`；每条 IO 线程缓存最多 16 个 `(PathBuf, generation, File)` 独立句柄用于 `read_range` |

---

## 3. 运行时执行流程

```mermaid
flowchart LR
  subgraph Compute["帧内同步并行 (WorkerPool)"]
    GT["游戏线程 → engine-game-worker<br/>ECS / Mover / UAF PoseJob"]
    RT["渲染线程 → engine-render-worker<br/>二级命令缓冲并行录制"]
  end

  subgraph Bridge["无锁单写单读 (TripleBuffer)"]
    W["TripleWriter::write_slot_mut + publish()<br/>AtomicU8 swap middle & dirty=0x80"] --> R["TripleReader::latest()<br/>dirty!=0 时原子换入最新槽"]
  end

  subgraph DiskIO["跨帧异步流送 (IoPool)"]
    L1["IoLane: WorldCell (.wcell)"]
    L2["IoLane: Geometry (.ndag)"]
    L3["IoLane: SVT (.vtex)"]
    L4["IoLane: StaticArchive (.rpack)"]
    Q["256 槽有界优先队列<br/>score = priority + age × 1024"]
    WK["engine-io-{i} 线程<br/>16 槽 File 句柄缓存 + read_range"]
    TK["IoTicket<T><br/>poll() / promote() / Drop 自动取消并归还配额"]
    L1 & L2 & L3 & L4 --> Q --> WK --> TK
  end
```

### 关键运行细节
- **双工作池彻底隔离**：`engine-runtime` 为游戏线程与渲染线程分别创建独立的 `WorkerPool`，确保 Frame N+1 的游戏线程 UAF/Mover 并行计算绝不会与 Frame N 渲染线程的命令录制争抢 Rayon 线程槽位，且 `TaskContext::worker_index` 与线程局部命令池严格一一对应。
- **防饥饿老化与背压控制**：
  - `IoLane::try_submit` 对单次超出车道上限的请求同步返回 `Err`；若全局队列已满（256 槽）或车道当前在途数/预留字节达上限，则返回 `Ok(None)` 通知调用方保留需求待下帧重试，绝不阻塞生产者。
  - 每次弹出任务时按 `score = priority + age * 1024`（并按 `Reverse(receipt.id)` 打破平局）扫描最高分任务，支持 O(n) 就地取消与 `IoTicket::promote(priority)` 提升优先级，且无堆过期墓碑。
- **单次终态与自动取消**：`Permit` 使用 `AtomicBool::swap(true, AcqRel)` 在工作线程完成、线程池关闭与 `IoTicket::drop` 三者间竞争唯一终态；提前丢弃未消费的票据会自动从待执行队列移除任务、标记取消并在 `Permit::drop` 中立即归还车道配额。工作线程闭包受 `catch_unwind` 保护，防止单次 IO 异常导致消费者永久挂起。
- **按代次隔离的文件句柄缓存**：每条 `engine-io-{i}` 线程维护最多 16 个 `(PathBuf, generation, File)` 缓存项，同一路径在资产热替换递增 `generation` 时会重新打开文件，正常流送则直接 `seek + read_exact` 复用句柄并校验 `len <= permit.bytes`。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)（仅用于 `Trace` / `TraceFrame`） |
| 外部依赖 | `anyhow`、`crossbeam-channel`、`rayon` |
| 上层使用者 | [engine-world](engine-world.md)、[engine-uaf](engine-uaf.md)、[engine-telemetry](engine-telemetry.md)（`bridge` 特性）、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-jobs
```

重点覆盖 `pool.rs` 稀疏波次/错误传播/panic 恢复、`triple_buffer.rs` 无锁交接一致性，以及 `io/tests.rs` 车道配额隔离、背压、Drop 取消、`promote` 提权与老化防饥饿。
