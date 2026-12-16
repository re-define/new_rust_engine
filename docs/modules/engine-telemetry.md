# engine-telemetry · GPU 报表、输入和只读快照

[运行手册索引](../modules.md) · [包清单](../../crates/engine-telemetry/Cargo.toml) · [模块边界](../module-boundaries.md) · [GPU 内存](../gpu-memory.md)

## 一次点击怎样到达引擎

点击窗口里的降噪按钮，[Studio](../../crates/engine-ui/src/studio.rs)发送 `UiCommand::SetDenoiseEnabled(bool)`。游戏线程在[处理命令](../../crates/engine-runtime/src/runtime/inspection.rs)时把它转换为当前支持的降噪模式。渲染线程依据生效的配置分配历史和执行任务。例如由联合光线重建处理像素历史时，打开降噪也不会重复运行原生像素滤波。界面负责表达控制意图，不会直接修改渲染图。

`[features]` 中的 `bridge` 用于需要输入或检查器的程序。默认配置只导出 [GPU 帧](../../crates/engine-telemetry/src/gpu.rs)与[内存记录](../../crates/engine-telemetry/src/memory.rs)，没有 Cargo 依赖。Vulkan 后端只请求默认配置。Runtime 和 UI 都启用 `bridge`，引入核心时间类型、Jobs 三缓冲和 crossbeam-channel。同一工作区构建会合并 Cargo 特性。

## 三条通道的不同保证

[create_ui_bridge](../../crates/engine-telemetry/src/bridge.rs)创建一对端点。工作区里可以使用 `engine_telemetry`，Runtime 也保留 `engine_runtime::telemetry` 入口。

| 流向 | 内容 | 交付方式 |
| --- | --- | --- |
| UI → 游戏 | `InputEvent`，含按键状态、相对位移、滚轮和输入重置 | 单独的无界通道，按发送顺序消费，避免拖动时丢掉松键事件 |
| UI → 游戏 | `UiCommand`，含检查分区、暂停分析采样、修改视口等请求 | 独立的无界通道，同一通道有序，两条通道之间没有统一顺序 |
| 游戏 → UI | `TelemetrySnapshot`，含时间、相机、区块、实体摘要、GPU 统计与控制台输出 | [三缓冲](../../crates/engine-jobs/src/triple_buffer.rs)发布完整快照，读者可跳过旧帧，慢界面不会要求写者保留整个历史 |

界面不持有 World、场景查询树或命令缓冲。区块目录用 `Arc<[ChunkSummaryItem]>` 共享，刷新时才替换，单个区块的实体列表按检查请求生成。需要逐帧重放请用 Trace、基准报表或固定帧系统图，界面的最新快照不能复原已经跳过的帧。

## 帧号怎样对齐

- `time.frame_id` 是产生这份遥测的游戏帧。[QueryStamp 和 PhysicsStamp](../../crates/engine-core/src/time.rs)各自附带 `StepPlan`，前者标识本次同步查询看到了哪一帧的改动，后者标识已完成的求解结果在哪一帧提交。比较 `last_step` 前还要看 `count`，暂停时可以没有新物理步。
- `gpu_profile.frame_index` 是时间戳所属的 GPU 提交帧。每个批次保留队列、队列族、等待的批次、有效时钟位数和任务。`start_ms` 从该硬件队列在本帧的第一个有效边界算起。`gpu_ms` 表示相邻完成边界的间隔，可能包含屏障。缺失时间戳保留 `None`。查询池和查询索引只由 [RHI](../../crates/engine-rhi-vulkan/src/profiler.rs) 维护。
- `gpu_memory.frame_id` 是渲染线程汇总用量时的帧。`heaps_frame_id` 是驱动预算采样帧，常规间隔 30 帧。分配计数与驱动堆用量会重叠，不能相加。[压力判断](../../crates/engine-telemetry/src/memory.rs)分别计算两项，并在下降时使用较低阈值防止频繁切换。它只报告压力。
- 冻结 [GPU 面板](../../crates/engine-ui/src/studio/gpu.rs)保留当时拿到的两份记录。比如界面在第 100 帧读到第 97 帧 GPU 计时和第 99 帧内存，两者仍分别标识 97 和 99。做同帧归因时用帧号连接 CSV。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)（bridge）、[engine-jobs](engine-jobs.md)（bridge） |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-runtime](engine-runtime.md)、[engine-ui](engine-ui.md) |

## 验证

```powershell
cargo tree --locked -p engine-telemetry --no-default-features --depth 1
cargo tree --locked -p engine-ui -e normal --prefix none | Select-String '^engine-|^render-'
cargo test --locked -p engine-telemetry --no-default-features
cargo test --locked -p engine-rhi-vulkan wraps_valid_bits
cargo test --locked -p engine-ui captured_drag
cargo test --locked -p engine-runtime --test module_boundaries
```

UI 的 Win32 拖动测试使用实际相机控制器，因而测试构建依赖 Runtime。检查发布依赖时只统计普通依赖。若 UI 恢复对渲染算法包的直接引用，[边界测试](../../crates/engine-runtime/tests/module_boundaries.rs)会指出引入依赖的包。
