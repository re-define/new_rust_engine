# engine-core · 核心身份、开放标签、块内存、统一时钟与系统图内核

[模块索引](../modules.md) · [包清单](../../crates/engine-core/Cargo.toml) · [引擎全景架构](../architecture.md) · [模块边界](../module-boundaries.md) · [系统图](../system-graphs.md)

## 1. 模块作用与定位

`engine-core` 是整个工作区的最底层根包（不依赖任何其他工作区 Crate）。在跨线程流水线（游戏线程、后台物理线程、渲染线程、RHI 线程、异步 IO 池）并发运转时，所有模块必须对五个基础问题达成一致：
1. **身份与哈希确定性**：结果属于哪个实体、哪份资产、哪块内存，槽位复用后如何拒绝陈旧数据，以及跨平台如何得到一致的 64-bit FNV-1a 哈希；
2. **开放语义标签**：如何在 128-bit 高频位掩码中兼顾引擎内置热路径标记与游戏/插件动态注册的自定义标签，避免静默位冲突；
3. **时间与步号**：每一帧包含多少个 60 Hz 固定模拟步、显示插值权重 `alpha` 是多少、相机历史是否发生硬切；
4. **依赖编排**：给定一组带读写声明与显式先后约束的系统，合法的拓扑顺序与并行波次是什么；
5. **领域倒置与追踪**：如何让 `engine-mover` 与 `engine-uaf` 零互相依赖地交换根运动与翻越轨迹，并跨线程记录 Chrome Trace。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与接口 | 设计职责 |
| --- | --- | --- |
| [handles.rs](../../crates/engine-core/src/handles.rs) | `EntityId`、`AssetId`、`AssetHandle<T>`、`UntypedAssetRef`、`Transform`、`FNV1A_64_OFFSET`、`FNV1A_64_PRIME`、`fnv1a_64`、`fnv1a_64_extend` | 64-bit 代次实体句柄（32-bit `index` + 32-bit `generation`）；全局复用的 `const fn` 64-bit FNV-1a 确定性哈希原语；`#[repr(C)]` `Pod` 局部变换（位置、四元数旋转、缩放） |
| [tags.rs](../../crates/engine-core/src/tags.rs) | `EntityTags(u128)`、`TagRegistry`、`tag_registry()` | 开放式 128-bit 实体位掩码：低 `0..40` 位保留给 20 项引擎核心标记（已清理未使用的历史标志）；高 `40..128` 共 88 个槽位（`CUSTOM_BIT_START = 40`）由线程安全 `TagRegistry` 动态分配（`EntityTags::register_custom` / `by_name` / `describe`） |
| [arena.rs](../../crates/engine-core/src/arena.rs) | `CHUNK_BLOCK_BYTES`（64 KiB）、`CHUNK_BLOCK_ALIGN`（64 B）、`BlockId`、`BlockHeader`（64 B）、`WorldMemoryArena` | 一次性预分配 64 字节对齐连续大内存池 + O(1) 空闲栈；区分会递增版本号的 `block_bytes_mut` / `block_bytes_pair_mut`（触发渲染增量提取与零分配跨区迁移）与不递增版本号的 `block_metadata_mut` |
| [time.rs](../../crates/engine-core/src/time.rs) | `FIXED_HZ`（60）、`FIXED_DT`、`TimeMode`（`Interactive` / `Benchmark` / `Offline` / `Warmup` / `Paused` / `SingleStep`）、`FrameInput`、`StepPlan`、`QueryStamp`、`PhysicsStamp`、`FrameTime`、`EngineClock` | 基于 `f64` 小数步余量累加器的 60 Hz 固定步时钟，带 50 ms 交互帧上限保护（`REALTIME_LIMIT`）、暂停/单步状态机与 `history_epoch` 切镜代次 |
| [system_graph.rs](../../crates/engine-core/src/system_graph.rs) | `Dependencies`、`AccessHistory`、`SystemSpec`、`SystemPlan`、`SystemGraph<T>`、`GraphSnapshot`、`GraphNode`、`GraphEdge` | 通用 DAG 编译器：检查重名/缺失/环路（报错直接输出精确环路径）、按资源读写冲突自动补齐 RAW/WAR/WAW 边、生成并行波次并通过 `OnceLock` 缓存 |
| [motion.rs](../../crates/engine-core/src/motion.rs) & [motion/program.rs](../../crates/engine-core/src/motion/program.rs) | `RootMotionDelta`、`TrajectoryPoint`、`TrajectoryPrediction`、`TraversalKind`、`TraversalProbe`、`TraversalPath`、`TraversalMotion`、`MotionAction`、`Playback`、`MotionCommand`、`MotionMix`、`MotionStep`、`MotionProposal`、`MotionSample`、`MotionProgram` | 移动与动画之间的无耦合抽象契约：障碍翻越选片与采样、固定步动作程序驱动与根运动混合语义 |
| [trace.rs](../../crates/engine-core/src/trace.rs) & [trace/export.rs](../../crates/engine-core/src/trace/export.rs) | `Trace`、`TraceFrame`、`Span`、`TraceSummary` | 线程局部 `Weak<Lane>` 缓存、有界跨线程性能追踪（最多 256 条 Lane），导出含 CPU（PID 1）与 GPU 队列（PID 2）的 Chrome Trace JSON |

---

## 3. 运行时执行流程

```mermaid
flowchart LR
  IN["FrameInput (real_s / scale / TimeMode / cut)"] --> CLK["EngineClock::advance<br/>生成 FrameTime + StepPlan + alpha + history_epoch"]
  CLK --> SG["SystemGraph::plan<br/>显式边 + AccessHistory 资源冲突 → 并行波次"]
  SG --> AR["WorldMemoryArena<br/>64 KiB 块借出 / 写变更递增 BlockHeader.version"]
  SG --> TG["TagRegistry<br/>内置 0..40 位 + 自定义 40..128 位动态分配"]
  SG --> TR["Trace::frame<br/>线程局部 Span 采集 → export() Chrome JSON"]
```

1. **统一 60 Hz 时钟推进**：游戏线程每帧调用一次 `EngineClock::advance(input)`：
   - `TimeMode::Interactive` 将缩放后的游戏时间钳制在 `50 ms` 以内（超额记入 `dropped_s()`），以 `f64` 累加至固定步余量，产出整数区间 `StepPlan::ids()` 与显示插值权重 `alpha`。
   - `TimeMode::Paused`（`interactive(real_s, 0.0)`）推进零步且不累积补步债务，同时通过 `view_dt()` 保留自由相机与流送预测的墙钟增量（上限 50 ms）。
   - `TimeMode::SingleStep` 追加恰好 1 个完整固定步、保留原小数余量，并将 `alpha` 锁定在 `1.0`（在随后的零步暂停或短帧恢复中保持 `1.0`，避免已检查的步末姿态倒退）。
   - `TimeMode::Benchmark`、`TimeMode::Offline` 与 `TimeMode::Warmup` 分别提供确定性 `1/60 s`、离线 `1/fps` 与零游戏时间预热。
   - 首帧或调用 `FrameInput::with_camera_cut()` 时，将 `history_epoch` 更新为当前 `frame_id`（`resets_history() == true`），通知渲染与动画重置时域历史。
2. **开放标签与确定性哈希**：
   - `EntityTags` 仅内置 20 个真实使用的空间、物理、动画、移动与渲染核心位；游戏和插件通过 `EntityTags::register_custom("GAME_...")` 在全局 `TagRegistry` 中幂等分配互不冲突的高位，并通过 `describe()` 生成可读诊断名称。
   - `fnv1a_64` 与 `fnv1a_64_extend` 作为统一 `const fn` 哈希原语供资产 ID、材质/着色器缓存键与子系统标识共享，消除各包重复实现。
3. **系统图惰性编译与缓存**：`engine-world`（ECS 调度）、`engine-runtime`（世界主图）与 `engine-render-core`（逻辑渲染图与 RDG）共用 `SystemGraph<T>`：
   - 校验名称非空/不重复、引用存在且无环，随后按拓扑顺序经 `AccessHistory` 为逻辑资源追加 RAW/WAR/WAW 冲突边并计算并行层级 `levels`。
   - 调用 `preserve_dependencies()` 固定既有基线图的生产消费顺序，使外部场景或插件系统可以安全插入而不反转核心数据流。
4. **跨线程追踪**：`Trace::startup()` 捕获启动阶段，`Trace::frame(frame_id)` 按起始帧与步长决定是否采样；各工作线程经 `thread_local!` 缓存的 `Weak<Lane>` 记录 `Span` 与即时 `mark`，结束时由 `export()` 对齐 CPU 与 GPU 队列时间戳。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 工作区依赖 | 无（根包） |
| 外部依赖 | `anyhow`、`bytemuck`、`glam`、`serde`、`serde_json` |
| 直接上层使用者 | [engine-jobs](engine-jobs.md)、[engine-telemetry](engine-telemetry.md)（`bridge`）、[engine-assets](engine-assets.md)、[engine-world](engine-world.md)、[engine-physics](engine-physics.md)、[engine-mover](engine-mover.md)、[engine-uaf](engine-uaf.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-core
```

重点覆盖：`time.rs` 暂停/单步/离线多帧率步数守恒与 `history_epoch`、`tags.rs` 动态自定义标签无冲突分配与描述、`system_graph.rs` 显式边/资源冲突与环路诊断、`arena.rs` 64 KiB 块分配回收与版本号递增，以及 `trace.rs` 跨线程导出。
