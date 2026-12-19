# engine-telemetry · GPU/显存遥测、开放式 UI 命令与无锁通信桥

[模块索引](../modules.md) · [包清单](../../crates/engine-telemetry/Cargo.toml) · [模块边界](../module-boundaries.md) · [GPU 显存管理](../gpu-memory.md)

## 1. 模块作用与定位

`engine-telemetry` 是连接底层 RHI/渲染核心、游戏运行时与顶层 Studio 界面的**纯数据契约与无锁通信层**：
1. **默认特性下零外部依赖**：供 `engine-rhi-vulkan` 与 `engine-render-core` 直接引入，定义跨硬件队列的 GPU Pass 时间戳观测模型（`GpuFrame`）以及按 14 类用途划分的显存记账与双指标滞回压力状态机（`RenderMemoryStats` / `MemoryPressure`）。
2. **可选 `bridge` 特性**：将 `engine-ui` 与 `engine-runtime` / `engine-world` 彻底解耦——UI 线程只依赖 `engine-telemetry`（启用 `bridge`），经由**开放类型化命令信封（`UiCommand`）**向游戏线程异步发送控制指令，并经由无锁三缓冲读取包含**可扩展遥测分区（`TelemetrySections`）**的 `TelemetrySnapshot`。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与模块 | 设计职责 |
| --- | --- | --- |
| [gpu.rs](../../crates/engine-telemetry/src/gpu.rs) | `GpuQueue`（`Graphics` / `AsyncCompute` / `Transfer`）、`GpuPassKind`（13 类）、`GpuPass`、`GpuBatch`、`GpuProfileMode`（`Isolated` / `Overlap`）、`GpuFrame` | 描述单帧在各硬件队列上执行的 RDG 批次与 Pass 起止时间与耗时；始终携带原始提交帧号 `frame_index` 供延迟回读归因 |
| [memory.rs](../../crates/engine-telemetry/src/memory.rs) | `MemoryClass`（14 类）、`MemoryUsage`、`GpuMemoryStats`、`DeviceMemoryBudget`、`DeletionStats`、`MemoryPressure`、`RenderMemoryStats` | 按用途追踪活跃/设备本地/峰值字节与分配次数；结合驱动堆预算与目标预算，经双指标独立滞回判定 `Normal` / `High`（90%/85%） / `Critical`（97%/92%）压力状态（纯诊断用途，不干涉页策略或渲染行为） |
| [bridge.rs](../../crates/engine-telemetry/src/bridge.rs)（`feature = "bridge"`） | `input_keys`、`InputEvent`、`UiCommand`、`commands::*`、`CommandSender`、`StudioControlState`、`TelemetrySections`、`ChunkSummaryItem`、`ChunkEntityEntry`、`ChunkInspectorSnapshot`、`TelemetrySnapshot`、`UiBridge`、`EngineBridgeEnd`、`create_ui_bridge` | 双向无锁桥：UI→GT 采用 `crossbeam_channel::unbounded` 承载 `InputEvent` 与开放式 `UiCommand`；GT→UI 采用 `engine_jobs::TripleBuffer<TelemetrySnapshot>` 发布只读遥测快照与 `Arc<[ChunkSummaryItem]>` 分区网格摘要 |

---

## 3. 开放命令派发与运行时数据流

```mermaid
flowchart LR
  RHI["engine-rhi-vulkan<br/>GpuProfiler + 分配器记账"] -->|"GpuFrame + GpuMemoryStats"| RC["engine-render-core<br/>聚合设备预算 + MemoryPressure 状态机"]
  RC -->|"RenderMemoryStats + GpuFrame"| GT["engine-runtime (游戏线程)<br/>drain_ui_commands_with() + publish_telemetry()"]
  GT -- "TripleWriter<TelemetrySnapshot><br/>无锁发布 (含 Arc 分区摘要 + TelemetrySections)" --> UI["engine-ui (gpui 主线程)<br/>TripleReader::latest()"]
  UI -- "unbounded Sender<InputEvent / UiCommand><br/>内置 commands::* + 插件自定义类型 T" --> GT
```

### 关键扩展性与运行细节
- **开放式 `UiCommand` 动态命令信封（非封闭枚举）**：
  - `UiCommand` 内部以 `(TypeId, &'static str, Box<dyn Any + Send + Sync>)` 封装任意 `Send + Sync + 'static` 载荷，提供 `UiCommand::new<T>`、`is<T>`、`downcast_ref<T>` 与 `downcast<T>`。
  - 引擎与 Studio 内置命令以独立结构体定义在 `commands` 子模块（`SelectEntity`、`InspectChunk`、`InspectPersistentLayer`、`SetViewportExtent`、`SetGpuProfile`、`SetShadowsEnabled`、`SetDenoiseEnabled`、`SetTaaEnabled`、`SetDayCycleEnabled`、`Shutdown`），并保留便捷构造方法。
  - 下游游戏或自定义编辑器面板可直接 `cmd_tx.send(UiCommand::new(MyCustomCmd { ... }))`，在游戏线程通过 `EngineRuntime::drain_ui_commands_with(bridge, custom_handler)` 消费，无需修改 `engine-telemetry`。
- **可扩展遥测分区（`TelemetrySections`）**：`TelemetrySnapshot::sections` 以 `HashMap<TypeId, Arc<dyn Any + Send + Sync>>` 挂载任意子系统/游戏只读快照（如 `StudioControlState` 同步阴影/降噪/TAA/昼夜开关），避免不断膨胀顶层快照字段。
- **零热路径冗余拷贝**：分区网格摘要 `chunks` 以 `Arc<[ChunkSummaryItem]>` 跨帧共享，仅每 4 帧或区块装卸时重建；无头基准与抓帧模式不持有 `EngineBridgeEnd`，零构造开销。
- **独立双指标显存压力滞回**：`MemoryPressure::next` 将驱动堆占用比（`driver_usage / driver_budget`，无扩展时回退 `live_local / heap_bytes`）与引擎本地目标比（`live_local / target`）分别比较（永不相加），在 90%/85%（`High`）与 97%/92%（`Critical`）处应用滞回防抖。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 默认特性直接依赖 | 无（零依赖） |
| `bridge` 特性直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、`crossbeam-channel` |
| 边界约束（CI 强制） | 仅允许依赖 `engine-core` 与 `engine-jobs`（[module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) 校验） |
| 上层使用者 | [engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-ui](engine-ui.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-telemetry --all-features
```

验证 `MemoryPressure` 双指标独立比较与滞回转换、无预算扩展回退防溢出，以及 `bridge` 特性编译与通道类型契约。
