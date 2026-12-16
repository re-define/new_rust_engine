# engine-jobs · 工作线程与数据交接

[运行手册索引](../modules.md) · [包清单](../../crates/engine-jobs/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

运行时创建游戏工作池和渲染工作池。各池有独立 Rayon 注册表，任务可借用本帧数据。渲染命令池的线程索引必须来自对应的渲染工作池。

## 执行顺序

1. `WorkerPool::new` 设置线程名前缀和并发度。`total_slots` 供上层估计分块粒度，`set_frame_index` 把当前帧写进任务上下文。
2. `parallel_for` 处理可独立划分的范围。`count_chunks_mut` 从互不重叠的可变切片启动任务并汇总计数，类型化 ECS 调度器按原型页拆分不冲突的作业。具有工作池、批次数大于一且总行数达到 256 时启用页并行。各页写入独立命令缓冲，完成后按系统和页顺序合并。小批次走串行路径。
3. `try_map_chunks` 保持输入的逻辑次序。命令录制阶段即使晚提交的任务先完成，也要按原顺序组装。任一任务失败时返回错误，整批调用方中止后续提交。
4. `TripleBuffer::split` 创建单写端和单读端。写端填完当前槽再 `publish`，读端调用 `latest` 换入最新已发布槽。中间发布允许被跳过。`current()` 只借用读端持有的槽，便于一个面板中的多处绘制读取同一帧。读端换槽需要可变借用，在旧引用使用期间不能换槽。跨线程共享读端还要求载荷实现 `Sync`。

## 稀疏批次

`WorkerPool::for_each_selected_mut` 按递增的任务索引递归切分可变切片，左右子任务互不重叠。World 图在[实测并行收益](../system-graphs.md#何时并行运行场景任务)足够时用它分发同批独立任务。短任务可在游戏线程按原顺序运行。每个任务只写自身命令缓冲，结束后由游戏线程顺序提交。它与 `World::select_mut` 作用不同，后者按带代次的实体 ID 从多页选择组件行。

## 共用 IO 工作池

每个运行时有一个 [IoPool](../../crates/engine-jobs/src/io.rs)，与帧内 Rayon 工作池分开。World 分层、NDAG 页与 HLOD 网格分别从 `IoLane` 取得带类型的 `IoTicket`。提交先保留项数和估计字节，单项超限返回错误，暂时无位返回 `Ok(None)`，调用方保留需求并在后续帧重试。

[工作线程](../../crates/engine-jobs/src/io/worker.rs)按优先级、等待时长、提交顺序选择任务。可按文件路径与代次复用句柄，再由调用方闭包解码及校验。GT 或 RT 轮询并校验来源，在自己的发布点安装。请求升级沿用原票据。释放票据可取消未运行项，执行中取消等工作退出才归还配额。完成但无人领取的数据按丢弃处理，避免重复结算。停机停止接单、唤醒工作线程并等待退出。队列与 Trace 对照见[基础设施](../infrastructure.md#共用异步-io)。

## 选用并行入口

| 工作 | 输入应满足什么条件 | 结果如何交回 |
| --- | --- | --- |
| 计算每批角色意图 | 角色互不改写，共用只读查询，行为允许工作线程执行 | 工作池填本批结果，游戏线程统一写回 |
| 录制独立命令 | 每个任务可取得本池对应线程的命令池，任务有固定逻辑顺序 | `try_map_chunks` 保留顺序，失败交给上层终止该轮 |
| 执行一批场景系统 | 依赖图已确认独立，索引有序且没有重复 | `for_each_selected_mut` 分开借用，任务结束才应用结构命令 |
| 只需要最新观测值 | 允许跳过中间版本 | 单生产者和单消费者调用 [TripleBuffer](../../crates/engine-jobs/src/triple_buffer.rs) |
| 后台读取文件区间并验证 | 结果可以跨帧交付，持有独立数据和来源版本 | `IoLane::try_submit`，主循环轮询票据 |

创建、删除、按键边沿以及必须逐项确认的资源释放都需要可靠的消息或提交记录。把它们塞进只保留最新值的通道会丢掉中间事件。

[运行时](../../crates/engine-runtime/src/runtime.rs)默认按可用并行度选择游戏池大小，渲染池按配置限制到 2 至 6。定位并行负收益时记录任务数、最长任务、总任务耗时和从派发到收齐的墙钟时间。长尾单任务会限制并行收益。对照 `ordered_chunks_handle_errors_and_nested_use` 和 `panic_is_propagated_and_pool_is_reusable` 检查错误后的复用。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-telemetry](engine-telemetry.md)（bridge）、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md) |

[pool.rs](../../crates/engine-jobs/src/pool.rs) · [triple_buffer.rs](../../crates/engine-jobs/src/triple_buffer.rs)

## 排查和验证

需要每条都消费的物理命令和输入事件应走可靠队列。工作任务内部写共享全局状态会绕过切片的互斥保证，尤其要检查嵌套任务使用的上下文。

运行池测试中的嵌套调用、错误传播和顺序检查。再看 Afterlight 的 `CPU Agent controllers`，同时记录任务数和工作线程配置。

```powershell
cargo test --locked -p engine-jobs
```
