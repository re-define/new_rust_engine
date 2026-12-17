# engine-jobs · 并行任务、异步读盘和快照交接

[模块索引](../modules.md) · [包清单](../../crates/engine-jobs/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [追踪与 IO](../infrastructure.md)

相机转过街角时，三个消费者在等结果。剔除必须拿到本帧要画的实例，远楼细节暂时没读完可以先用父级，性能面板只关心最近一次完整快照。它们分别对应同步汇合的工作池、可稍后取结果的 IO 请求，以及允许跳过中间值的三缓冲。

## 帧内任务什么时候结束

[WorkerPool](../../crates/engine-jobs/src/pool.rs#L24)持有自己的 Rayon 线程池。调用方把工作放进这个池，等这批工作结束才从接口返回，因此任务能借用这一帧的数据。上下文里的工作线程索引属于**当前池**，不能拿游戏池的下标访问渲染池的命令资源。帧号来自上层设置的标记，便于对齐 Trace。

| 要分的工作 | 接口 | 汇合时得到什么 |
| --- | --- | --- |
| 一段互相独立的编号 | [parallel_for](../../crates/engine-jobs/src/pool.rs#L57) | 每项处理完毕，不保证执行先后 |
| 修改互不重叠的行并统计 | [count_chunks_mut](../../crates/engine-jobs/src/pool.rs#L105) | 各片计数之和 |
| 只运行本轮可并行的几项 | [for_each_selected_mut](../../crates/engine-jobs/src/pool.rs#L77) | 选中任务的局部结果，未选中项保持原状 |
| 批量生成可能失败的结果 | [try_map_chunks](../../crates/engine-jobs/src/pool.rs#L125) | 成功时按输入切片顺序收集，失败时返回错误 |

[World 批次](../../crates/engine-runtime/src/runtime/graph.rs#L408)可能只选出任务表里分散的几个系统。稀疏入口要求索引严格递增且不越界。它在任务索引中间切开，再用右半第一个索引切分可变数据。两边得到不重叠的切片，递归到单个任务才执行。**切片互斥只保护切片里的值**，任务引用同一份外部可写资源时，调度器仍要依据读写声明隔开它们。

[渲染批次](../../crates/engine-render-core/src/context.rs#L228)有另一种要求。后半段命令可以先录完，但合成最终列表时要保持原分段顺序。若某一段失败，上层收到错误后不应提交残缺的列表。此前发生的外部副作用不会自动撤回。

## 共用 IO 工作池

[运行时](../../crates/engine-runtime/src/runtime.rs#L475)单独创建阻塞 IO 工作者。[世界分区](../../crates/engine-world/src/streaming/queue.rs#L28)与[几何页](../../crates/engine-render-core/src/geometry_streaming.rs#L325)等消费者共享线程，各自有条数和预计字节额度。这样能限制未处理数据的积压，磁盘与总队列仍会被不同来源共同占用。

### 从提出需求到安装

1. [try_submit](../../crates/engine-jobs/src/io.rs#L271)先判定单项是否可能容纳。永远放不下时立刻返回错误。若只是全局队列或本通道暂时没有余量，返回 `Ok(None)`，消费者保留需求，之后再试。接受请求才预留额度并交出带类型的 `IoTicket`。
2. [挑选工作](../../crates/engine-jobs/src/io.rs#L50)将优先级与排队以来已经发出的任务数合在一起。等待越久，得分越高。同分时旧请求优先。镜头靠近时可用 `promote` 提升仍在等待的请求，无需再提交一份。
3. [工作线程](../../crates/engine-jobs/src/io/worker.rs#L13)取出任务再执行。[范围读取](../../crates/engine-jobs/src/io/worker.rs#L60)按路径和注册代次复用每个工作者自己的文件句柄。相同路径换过文件时，调用方必须同步更新代次，才能避免沿用旧文件。预留量和实读字节分别统计。
4. [poll](../../crates/engine-jobs/src/io.rs#L217)非阻塞领取一次结果。尚未完成时继续做别的工作。读盘失败、操作异常或执行器断开都会作为错误送回。已经取过后再次轮询也会得到空值，消费方应及时移走完成的票据。
5. 完成 IO 只表示数据到了。消费者还要核对资源身份、解码内容、确认需求仍在并安全安装。[IoReceipt](../../crates/engine-jobs/src/io.rs#L190)可以跟着结果继续走，最终把请求来源和安装时刻联系起来。

### 取消后为什么暂时还申请不到新页

若镜头突然掉头，丢弃[票据](../../crates/engine-jobs/src/io.rs#L243)会尝试撤销需求。仍在队列里时可直接移除。若工作线程已经开始读，取消只能使之后的结果失去接收者，正在进行的工作仍可能用到缓冲。[Permit](../../crates/engine-jobs/src/io.rs#L167)在最后一份引用释放时才归还实际预留额度。即使任务成功完成，未释放的票据也会占着额度。

因此要把“已经得出执行结果”和“可以把额度交给下一个请求”分开观察。完成与取消通过一次终态判断竞争，已完成但没有被使用的结果可以被丢弃，不能再记一次取消。

## 哪种数据允许跳过

[TripleBuffer::split](../../crates/engine-jobs/src/triple_buffer.rs#L22)分出唯一写端和读端。两端各持有一槽，第三槽负责交换。写端填好数据后调用 `publish`。读端调用 `latest` 时若有更新，原子换入最近发布的槽。随后可多次用 `current` 读取同一版，直到主动换入下一版。

若写端连续发布三次，读端只刷新一次，就可能直接看到第三份。[性能面板](../../crates/engine-telemetry/src/bridge.rs#L158)可以接受。创建与销毁实体、按键边沿、必须执行的释放动作应使用能逐项交付的通道。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-telemetry](engine-telemetry.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md) |

## 验证

[嵌套与错误传播](../../crates/engine-jobs/src/pool.rs#L174)验证分片结果的顺序。[取消中的配额](../../crates/engine-jobs/src/io/tests.rs#L163)刻意让读者停在执行途中，[老请求提权](../../crates/engine-jobs/src/io/tests.rs#L90)检查持续高优先级输入下旧需求仍能被选中。

```powershell
cargo test --locked -p engine-jobs
```
