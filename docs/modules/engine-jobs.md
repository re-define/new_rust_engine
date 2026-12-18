# engine-jobs · 并行工作池、无锁三缓冲与优先级异步 IO

[模块索引](../modules.md) · [包清单](../../crates/engine-jobs/Cargo.toml) · [引擎全景架构](../architecture.md) · [基础设施](../infrastructure.md)

## 1. 模块作用与定位

`engine-jobs` 提供引擎内所有显式多线程并发原语，解决三类截然不同的并发需求：
1. **帧内汇合型 CPU 并行（`WorkerPool`）**：在同一阶段内把大量独立工作（ECS 原型页、角色移动、UAF 姿态求值、Vulkan 二级命令缓冲录制）切分到固定工作线程并在阶段边界汇合。
2. **无锁最新态发布（`TripleBuffer`）**：让生产者（游戏线程）与消费者（GPUI 主线程）以各自频率读写共享快照，互不阻塞且零互斥锁。
3. **跨帧异步磁盘流送（`IoPool` / `IoLane`）**：在不阻塞游戏线程或渲染线程的前提下，按优先级老化、独立配额与文件句柄缓存异步读取 `.wcell` 分区、`.ndag` 几何页、`.vtex` 纹理块与 `static.rpack` 归档。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [pool.rs](../../crates/engine-jobs/src/pool.rs) | `WorkerPool`、`TaskContext` | 封装独立命名 `rayon::ThreadPool`，暴露稳定的 `worker_index`（供 Vulkan 线程局部命令池索引），内置 `parallel_for`、`count_chunks_mut`、`try_map_chunks`、`for_each_selected_mut` 并自动绑定 `engine-core::trace::TraceFrame` |
| [triple_buffer.rs](../../crates/engine-jobs/src/triple_buffer.rs) | `TripleBuffer<T>`、`TripleWriter<T>`、`TripleReader<T>` | 3 槽位 SPSC 无锁交换，使用单个 `AtomicU8`（低 2 位编码中转槽、最高位 bit 7 标记脏状态），`publish()` 与 `latest()` 均在 O(1) 原子指令内完成 |
| [io.rs](../../crates/engine-jobs/src/io.rs) & [io/worker.rs](../../crates/engine-jobs/src/io/worker.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoReceipt`、`IoTicket<T>`、`IoContext`、`IoStats` | 1..=32 条 `engine-io-{i}` 后台线程 + 256 槽有界优先级老化队列；按业务隔离 `IoLane` 并发数与预留字节配额；每线程缓存最多 16 个已打开文件句柄用于 `read_range` |

---

## 3. 运行时执行流程

```mermaid
flowchart LR
  subgraph Compute["帧内同步并行 (WorkerPool)"]
    GT["游戏线程 → engine-game-worker<br/>ECS / Mover / UAF PoseJob"]
    RT["渲染线程 → engine-render-worker<br/>Vulkan 二级命令缓冲并行录制"]
  end

  subgraph Bridge["无锁单写单读 (TripleBuffer)"]
    W["TripleWriter::write_slot + publish()<br/>AtomicU8 swap middle & dirty=1"] --> R["TripleReader::latest()<br/>dirty==1 时原子换入最新槽"]
  end

  subgraph DiskIO["跨帧异步流送 (IoPool)"]
    L1["IoLane: WorldCell (.wcell)"]
    L2["IoLane: Geometry (.ndag)"]
    L3["IoLane: SVT (.vtex)"]
    L4["IoLane: StaticArchive (.rpack)"]
    Q["256 槽有界优先队列<br/>effective_prio = priority + age × 1024"]
    WK["engine-io-{i} 线程<br/>16 槽 File 句柄 LRU + read_range"]
    TK["IoTicket<T><br/>poll() / promote() / Drop 自动取消并归还配额"]
    L1 & L2 & L3 & L4 --> Q --> WK --> TK
  end
```

### 关键运行细节
- **双工作池彻底隔离**：`engine-runtime` 创建两个独立的 `WorkerPool`（`engine-game-worker` 与 `engine-render-worker`），确保 Frame N+1 的游戏线程 UAF 动画求值绝不会阻塞 Frame N 渲染线程的 Vulkan 命令录制。
- **防饥饿老化与取消语义**：`IoPool` 每次弹出任务时按 `priority + age * 1024` 计算有效优先级，防止高优流送请求长期饿死远景预取；每个请求持有 `Permit`，在 `IoTicket<T>` 被提前 `Drop`（例如镜头快速移离区块或资产卸载）时通过 `Permit::settle()` 原子标记取消并立刻归还该 `IoLane` 的请求数与字节预算。
- **零重复打开文件**：每个 `engine-io` 线程维护 16 槽 `(PathBuf, generation, File)` 缓存，流送 `.ndag` / `.vtex` / `.rpack` 时直接 `seek + read_exact` 复用系统句柄。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)（仅用于 `Trace` / `TraceFrame`） |
| 外部依赖 | `anyhow`、`crossbeam-channel`、`rayon` |
| 上层使用者 | [engine-world](engine-world.md)、[engine-uaf](engine-uaf.md)、[engine-telemetry](engine-telemetry.md)（`bridge`）、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-jobs
```
重点验证 `io/tests.rs` 中的配额上限、跨车道隔离、Drop 自动取消、优先级提升（`promote`）与老化防饥饿，以及 `triple_buffer.rs` 的多线程并发一致性。
