# engine-telemetry · 跨线程 GPU/显存遥测与 UI 无锁通信桥

[模块索引](../modules.md) · [包清单](../../crates/engine-telemetry/Cargo.toml) · [模块边界](../module-boundaries.md) · [GPU 显存管理](../gpu-memory.md)

## 1. 模块作用与定位

`engine-telemetry` 是连接底层渲染/RHI、游戏运行时与顶层 `gpui` Studio 界面的**纯数据契约与无锁通道层**：
1. **默认特性下零外部依赖**：供 `engine-rhi-vulkan` 与 `engine-render-core` 直接引入，定义 GPU 队列/Pass 时间戳记录（`GpuFrame`）以及按 14 类显存用途划分的预算与压力状态机（`RenderMemoryStats` / `MemoryPressure`）。
2. **可选 `bridge` 特性**：把 `engine-ui` 与 `engine-runtime` / `engine-world` 彻底解耦——UI 线程只依赖 `engine-telemetry`（启用 `bridge`），通过无锁通道下发输入与检查器命令，并从三缓冲原子快照读取每帧遥测。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型 | 设计职责 |
| --- | --- | --- |
| [gpu.rs](../../crates/engine-telemetry/src/gpu.rs) | `GpuQueue`、`GpuPassKind`、`GpuPass`、`GpuBatch`、`GpuProfileMode`（`Isolated`/`Overlap`）、`GpuFrame` | 描述单帧在 Transfer / AsyncCompute / Graphics 队列上执行的每个硬件批次与着色器 Pass 的起止时间与耗时，保留原始提交帧号 |
| [memory.rs](../../crates/engine-telemetry/src/memory.rs) | `MemoryClass`(14 类)、`MemoryUsage`、`GpuMemoryStats`、`DeviceMemoryBudget`、`DeletionStats`、`MemoryPressure`、`RenderMemoryStats` | 按资源类别追踪分配字节与对象数；结合 Vulkan 设备堆预算与延迟删除积压，以双指标滞回状态机判定 `Normal` / `High`(90%/85%) / `Critical`(97%/92%) 压力等级 |
| [bridge.rs](../../crates/engine-telemetry/src/bridge.rs) (`feature = "bridge"`) | `input_keys`、`InputEvent`、`UiCommand`、`ChunkSummaryItem`、`ChunkEntityEntry`、`ChunkInspectorSnapshot`、`TelemetrySnapshot`、`UiBridge`、`EngineBridgeEnd`、`create_ui_bridge` | 双向无锁桥：UI→GT 使用 `crossbeam_channel::unbounded` 承载 `InputEvent` 与 `UiCommand`；GT→UI 使用 `engine_jobs::TripleBuffer<TelemetrySnapshot>` 发布只读遥测（含 `Arc<[ChunkSummaryItem]>` 共享网格摘要） |

---

## 3. 运行时数据流

```mermaid
flowchart LR
  RHI["engine-rhi-vulkan<br/>GpuProfiler + 分配器记账"] -->|"GpuFrame + GpuMemoryStats"| RC["engine-render-core<br/>聚合设备预算 + MemoryPressure 状态机"]
  RC -->|"RenderMemoryStats + GpuFrame"| GT["engine-runtime (游戏线程)<br/>drain_ui_commands() + publish_telemetry()"]
  GT -- "TripleWriter<TelemetrySnapshot><br/>无锁发布 (含 Arc 共享分区摘要)" --> UI["engine-ui (gpui 主线程)<br/>TripleReader::latest()"]
  UI -- "unbounded Sender<InputEvent / UiCommand>" --> GT
```

- **零热路径冗余拷贝**：分区列表 `chunks` 以 `Arc<[ChunkSummaryItem]>` 共享，每 4 帧或发生区块装卸时才刷新；单帧仅在交互模式存在 `EngineBridgeEnd` 时构造并发布 `TelemetrySnapshot`，无头基准与抓帧模式零开销。
- **异步计时归属**：GPU 时间戳滞后于提交帧（受 `MAX_FRAMES_IN_FLIGHT` 影响），`GpuFrame` 始终携带原始 `frame_index`，确保 UI 与 `--gpu-profile` 报告不会把旧帧耗时错配到当前游戏帧。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 默认特性直接依赖 | 无（零依赖） |
| `bridge` 特性直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、`crossbeam-channel` |
| 边界约束（CI 强制） | 仅允许依赖 `engine-core` 与 `engine-jobs` |
| 上层使用者 | [engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-ui](engine-ui.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-telemetry --all-features
```
验证 `MemoryPressure` 滞回阈值转换、`GpuMemoryStats` 分类加减与无锁 `UiBridge` 收发。
