# engine-core · 公共系统图、身份与块内存

[运行手册索引](../modules.md) · [包清单](../../crates/engine-core/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

World 创建时按容量预留块。实体编号、资源编号和块编号分属不同空间，调用者要带着各自的类型传递。这个包的代码在使用者所在线程执行。

[motion.rs](../../crates/engine-core/src/motion.rs) 存放角色移动和动画都要用的根位移、局部轨迹、障碍探测结果、翻越路径和 `TraversalMotion` 接口。它只引用数学类型、序列化和实体编号。碰撞查询与动作采样各留在对应模块中。

## 执行顺序

1. `EntityId` 把索引和 generation 合成一个可哈希的身份。`to_u64` 用于跨边界传输，例如碰撞体的 user_data。收到旧帧结果时，World 会对照当前代次决定能否写回。
2. `AssetId::from_path` 由资源键建立标识。`AssetHandle<T>` 在编译期约束资源类型，真正的加载状态由注册表维护。没有绑定资源时使用无效标识。
3. `WorldMemoryArena` 以 64 KiB 为分配单位。分配取得空闲块，World 的 SoA 代码按固定偏移访问列，回收后块号可能立即复用。`BlockHeader` 中的版本和槽位用于识别变化。
4. `Transform` 保存平移、四元数和缩放。构造变换时规范化旋转。跨大距离相减先使用双精度，再将局部或相机相对坐标转为单精度矩阵。

## 时间规划

[time.rs](../../crates/engine-core/src/time.rs) 定义 `FrameInput`、`EngineClock`、`FrameTime` 和 `StepPlan`。输入指定交互、录像、预热或调试策略。每个运行时持有一个累计器，输出可复制的帧时间和连续步号。这里只处理时间，不执行 World 作业、求解或 GPU 同步。见[统一时钟与时序测试](../engine-time.md)。

## 跨线程事件

[Trace](../../crates/engine-core/src/trace.rs) 由运行时持有，默认关闭。`TraceFrame` 随帧快照、请求和作业传播，`step` 区分同一帧的固定步，`request` 关联 IO，`span` 在作用域结束时记录耗时。线程在首次写入时登记有界分区，TLS 用弱引用和会话号避免把事件写进后开的捕获。达到容量后计入 `dropped`。

[导出](../../crates/engine-core/src/trace/export.rs)取走已完成事件并写出 Chrome Trace JSON。CPU 线程使用同一单调时钟。GPU 时间戳按帧和队列分开，对照依赖和帧号解释。采样、字段与时钟边界见[基础设施](../infrastructure.md)。

## 公共系统图

`SystemGraph<T>` 把系统约定和具体任务分开存放。添加声明或硬边界后，首次请求 `plan()` 重新编译，计划只包含节点下标、拓扑序、依赖和层级。修改执行状态可以保留计划。World 与渲染端各自拥有任务、执行器和帧状态。

`SystemPlan::compile` 先验证名称、显式前后关系和环，再按稳定顺序跟踪资源历史。`AccessHistory` 记录上一次写及后继读者。读等待写，写等待前写及中间所有读。`Dependencies` 去掉重复边，按可就绪节点的编号打破平局。类型化 ECS 作业与每帧 GPU 子资源也使用这些基础结构。

导出时 `GraphSnapshot` 保存节点名、读写、依赖标签、层级、批次和跳过状态。`next_frame` 反馈不参与帧内排序。各执行器提供队列及时间信息，公共层不拥有线程、物理对象或 Vulkan 资源。见[系统图说明](../system-graphs.md)。

## 追踪一次过期写入

设物理线程正在求解角色 A，World 已经卸载 A 并把同一索引分给 B。此时用索引查到的行确实存在，但只有完整的 `EntityId` 才能说明归属。先在 [handles.rs](../../crates/engine-core/src/handles.rs) 核对传递前后的身份，再查 [World 注册表](../../crates/engine-world/src/world/registry.rs) 是否仍指向同一代。空间块号、页内行号和渲染槽只能在各自有效区间内使用。

在大世界中记录问题时同时保存世界坐标和参考原点。例如相机移动后静止物体出现速度，先检查上帧位置是否也换算到本帧参考系。直接把两个很大的单精度位置相减，已经丢失的低位无法靠后续插值恢复。

## 给系统加一条依赖

假设 A 写 `Pose`，B 和 C 分别读 `Pose`，D 再写 `Pose`。在同一合法顺序内，B 与 C 都依赖 A，D 需等两个读者结束。若 B 还要消费 C 生成的另一项结果，应声明那项实际资源或显式顺序。漏掉访问的任务可能被提前执行，资源名写成两个不同字符串也会漏边。用 `insert_between_declared_systems_and_find_hazards` 检查插入节点，用 `diagnose_only_the_cycle` 检查环的诊断。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | 无工作区内直接依赖 |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-assets](engine-assets.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-runtime](engine-runtime.md)、[engine-telemetry](engine-telemetry.md)（bridge）、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[scene-afterlight](scene-afterlight.md) |

[system_graph.rs](../../crates/engine-core/src/system_graph.rs) · [handles.rs](../../crates/engine-core/src/handles.rs) · [arena.rs](../../crates/engine-core/src/arena.rs) · [tags.rs](../../crates/engine-core/src/tags.rs)

## 排查和验证

块剩余数降到零时先检查未被释放的分区和常驻实体。空间耗尽时应把错误返回给调用方。裸块号和行号都不能跨迁移长期保存。

在 arena 测试后再运行 `cargo test --locked -p engine-world failed_deferred_spawn`。关注失败后能否利用空闲槽位继续生成实体。

```powershell
cargo test --locked -p engine-core
```
