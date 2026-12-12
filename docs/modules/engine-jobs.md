# engine-jobs · 工作线程与数据交接

[运行手册索引](../modules.md) · [包清单](../../crates/engine-jobs/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

运行时创建游戏工作池和渲染工作池。各池有独立 Rayon 注册表，任务可借用本帧数据。渲染命令池的线程索引必须来自对应的渲染工作池。

## 执行顺序

1. `WorkerPool::new` 设置线程名前缀和并发度。`total_slots` 供上层估计分块粒度，`set_frame_index` 把当前帧写进任务上下文。
2. `parallel_for` 处理可独立划分的范围。`count_chunks_mut` 从互不重叠的可变切片启动任务并汇总计数，ECS 调度器在无冲突系统之间分发任务，也按 256 行把单表的对齐切片分发给工作线程。各分块写入自己的命令缓冲，完成后按原行序合并。小批次走串行路径。
3. `try_map_chunks` 保持输入的逻辑次序。命令录制阶段即使晚提交的任务先完成，也要按原顺序组装。任一任务失败时返回错误，整批调用方中止后续提交。
4. `TripleBuffer::split` 创建单写端和单读端。写端填完当前槽再 `publish`，读端调用 `latest` 换入最新已发布槽。中间发布允许被跳过。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | 无工作区内直接依赖 |
| 上层使用者 | [engine-world](engine-world.md)、[engine-uaf](engine-uaf.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md) |

[pool.rs](../../crates/engine-jobs/src/pool.rs) · [triple_buffer.rs](../../crates/engine-jobs/src/triple_buffer.rs)

## 排查和验证

需要每条都消费的物理命令和输入事件应走可靠队列。工作任务内部写共享全局状态会绕过切片的互斥保证，尤其要检查嵌套任务使用的上下文。

运行池测试中的嵌套调用、错误传播和顺序检查。再看 Highpass 的 `CPU Agent controllers`，同时记录任务数和工作线程配置。

```powershell
cargo test --locked -p engine-jobs
```
