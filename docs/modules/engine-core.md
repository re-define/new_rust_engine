# engine-core · 核心身份、块内存、统一时钟与系统图内核

[模块索引](../modules.md) · [包清单](../../crates/engine-core/Cargo.toml) · [引擎全景架构](../architecture.md) · [模块边界](../module-boundaries.md) · [系统图](../system-graphs.md)

## 1. 模块作用与定位

`engine-core` 是整个工作区的最底层根包（不依赖任何其他工作区 Crate）。在跨线程流水线（游戏线程、后台物理、渲染线程、RHI 线程、异步 IO 池）并发运转时，所有模块必须对四个基础问题达成一致：
1. **身份有效性**：结果属于哪个实体、哪份资产、哪块内存，槽位复用后如何拒绝陈旧数据；
2. **时间与步号**：每一帧包含多少个 60 Hz 固定模拟步、显示插值进度是多少、相机历史是否发生硬切；
3. **依赖编排**：给定一组带读写声明与显式先后约束的系统，合法的拓扑顺序与并行波次是什么；
4. **领域倒置与追踪**：如何让 `engine-mover` 与 `engine-uaf` 零互相依赖地交换根运动与翻越轨迹，并跨线程记录 Chrome Trace。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与接口 | 设计职责 |
| --- | --- | --- |
| [handles.rs](../../crates/engine-core/src/handles.rs) | `EntityId`、`AssetId`、`AssetHandle<T>`、`UntypedAssetRef`、`Transform` | 64-bit 代次实体句柄（32-bit index + 32-bit generation）；64-bit FNV-1a 确定性资产标识；`#[repr(C)]` `Pod` 局部变换（位置、旋转、缩放） |
| [arena.rs](../../crates/engine-core/src/arena.rs) | `CHUNK_BLOCK_BYTES`(64 KiB)、`CHUNK_BLOCK_ALIGN`(64 B)、`BlockId`、`BlockHeader`(64 B)、`WorldMemoryArena` | 一次性预分配 64 字节对齐连续大内存池 + O(1) 空闲栈；区分会递增版本号的 `block_bytes_mut`（触发渲染增量提取）与不递增版本号的 `block_metadata_mut` |
| [tags.rs](../../crates/engine-core/src/tags.rs) | `EntityTags(u128)` | 128-bit 实体位掩码（可见性、代理层、动态刚体、物理/移动/动画/AI 活动域、光源、CLOD、风动植被等） |
| [time.rs](../../crates/engine-core/src/time.rs) | `FIXED_HZ`(60)、`FIXED_DT`、`TimeMode`、`FrameInput`、`StepPlan`、`QueryStamp`、`PhysicsStamp`、`FrameTime`、`EngineClock` | 基于 `f64` 累加器的 60 Hz 固定步时钟，带 50 ms 交互帧上限保护、暂停/单步状态机与 `history_epoch` 切镜代次 |
| [system_graph.rs](../../crates/engine-core/src/system_graph.rs) | `Dependencies`、`AccessHistory`、`SystemSpec`、`SystemPlan`、`SystemGraph<T>`、`GraphSnapshot` | 通用有向无环图编译器：检查重名/缺失/环路、按资源读写冲突自动补齐 RAW/WAR/WAW 边、生成并行波次并 `OnceLock` 缓存 |
| [motion.rs](../../crates/engine-core/src/motion.rs) & [motion/program.rs](../../crates/engine-core/src/motion/program.rs) | `RootMotionDelta`、`TrajectoryPrediction`、`TraversalProbe`、`TraversalPath`、`TraversalMotion`、`MotionProgram`、`MotionStep`、`MotionProposal` | 移动与动画之间的无耦合抽象契约：障碍翻越选片与采样、固定步动作程序驱动 |
| [trace.rs](../../crates/engine-core/src/trace.rs) & [trace/export.rs](../../crates/engine-core/src/trace/export.rs) | `Trace`、`TraceFrame`、`Span`、`TraceSummary` | 线程局部缓存、有界通道跨线程性能追踪（最多 256 条 Lane），支持导出含 CPU 与 GPU 队列的 Chrome Trace JSON |

---

## 3. 运行时执行流程

```mermaid
flowchart LR
  IN["FrameInput<br/>wall_dt / TimeMode / cut"] --> CLK["EngineClock::advance<br/>生成 FrameTime + StepPlan + history_epoch"]
  CLK --> SG["SystemGraph::compile<br/>显式边 + AccessHistory 资源冲突 → 并行波次"]
  SG --> AR["WorldMemoryArena<br/>64KiB 块借出 / 写变更递增 BlockHeader.version"]
  SG --> TR["Trace::frame<br/>线程局部 Span 采集 → export() Chrome JSON"]
```

1. **每帧步进时钟**：游戏线程调用 `EngineClock::advance(input)`：
   - `Realtime` 模式将本帧游戏时间钳制在 50 ms 内，累加至 `f64` 固定步余量，产出整数区间 `StepPlan::ids()` 与插值系数 `alpha`。
   - `Paused` 模式产出零步并保留自由相机的 `view_dt_s`；`SingleStep` 推进恰好 1 步并将 `alpha` 锁定在 `1.0`（在随后的零步暂停帧维持不变，避免画面倒退）。
   - 镜头切换或首帧递增 `history_epoch`，通知渲染端所有时域历史失效。
2. **系统图惰性编译与缓存**：`engine-world`（ECS 调度）、`engine-runtime`（游戏帧主图）与 `engine-render-core`（逻辑渲染图与 RDG）共享 `SystemGraph<T>`：
   - 首帧（或增删系统/约束后）构建显式先后边并检验环路（出错时直接打印完整环路径）。
   - 按拓扑顺序经 `AccessHistory` 为每个逻辑资源追加读-写、写-读与写-写冲突边。
   - 调用 `preserve_dependencies()` 固定基线图的生产顺序，确保外部插件系统不会倒置既有生产者与消费者。
3. **跨线程追踪**：`Trace::frame` 按起始帧和采样间隔决定是否激活记录；所有工作线程经 thread-local `Weak<Lane>` 无锁写入 `Span`，退出时 `export()` 将 CPU 线程（PID 1）与 GPU 队列（PID 2）对齐时间基准输出为 `chrome://tracing` / Perfetto 可读 JSON。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 工作区依赖 | 无（根包） |
| 外部依赖 | `anyhow`、`bytemuck`、`glam`、`serde`、`serde_json` |
| 上层使用者 | 除 `engine-procgen`、`engine-ui` 和 `render-*`（经由核心间接使用）外几乎全部核心与宿主包 |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-core
```
重点覆盖：`system_graph.rs` 显式边与环路检测、`time.rs` 暂停/单步/余量累积与 `history_epoch`、`arena.rs` 64 KiB 块分配回收与版本号递增、`trace.rs` 跨线程导出。
