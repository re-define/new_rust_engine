# engine-world · 世界分区、原型表与系统调度

[运行手册索引](../modules.md) · [包清单](../../crates/engine-world/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

World 在游戏线程管理空间块、注册表、挂接关系和可选组件。分区准备可在后台执行，所有结构变化在明确的游戏线程阶段提交。详细示例见[世界分区与 ECS](../world-ecs.md)。

## 执行顺序

1. `register_chunk_blueprint` 或 `register_chunk_file` 登记来源。`StreamIndex` 在大地图上按 Z 和 X 排序，查询视点、预测点和各模拟中心附近的窗口，同时保留旧驻留分区用于降级。
2. `stream_frame` 调度异步读取，按票号剔除过期结果，根据预算提交完整分区。`stream_sync` 用于要求本次完成的调用。投放实体时先申请带代次身份，再写空间行和反向定位。
3. `EntityRegistry` 统一记录空间行和原型表行。`insert_bundle_batch` 按源表规划迁移，`Components` 缓存匹配表。变更追踪随列迁移，`Schedule` 按阶段与读写依赖分发任务，在阶段末提交命令。
4. `migrate_dirty` 只处理进入脏集合的可移动实体。蓝图对象移出来源后保留来源行身份，原区重载跳过已提升的对象。最终销毁清除可选组件、挂接和物理活动记录。

## 数据所有权和失效规则

`SpatialStore` 管理块、常驻位置和脏迁移。`WorldPartition` 管理分区来源、空间索引、准备票号和已提升对象。`Relations` 维护层级与挂点，`Activity` 收集进入和退出物理的事件。外部代码通过只读访问器检查原始数据，通过 World 方法更新变换、标签和关系。空间写入推动块版本，可选组件写入推动独立时钟。

新增签名会清空查询计划。末行补位只更新被移动实体的行号。移动共有列保留原添加和修改时间。`removed_since` 的记录数上限为每类型 4096，溢出时返回 `None`。消费者应重建投影，同时校验世界编号。详见[游标与分块示例](../world-ecs.md)。

## 从文件到可见分区

读取阶段与当前驻留质量分别跟踪。主线程按卸载、活动模拟、休眠细节和代理层的顺序处理需求，同档优先近处。工作线程通过[读取器](../../crates/engine-world/src/streaming/cell.rs) 解析所需层，完成顺序不决定发布顺序。取消会使票号过期。文件损坏会在退役旧层前返回错误。

[隐藏构建](../../crates/engine-world/src/world/partition/build.rs) 优先预留世界中空闲的块。若要回收旧层才能容纳全部数据，差额先放临时块，发布时只复制这部分。预留 ID 在注册表中不可见。名称、组合体、灯光和物理进入事件延迟到发布时写入。需求撤销、切换质量、替换来源及改用同步加载时清理未完成的构建。可用容量加旧层容量仍然不足时，异步请求继续等待，旧层保持可见。同步调用返回空间不足。

用 `cargo run --release --locked -p engine-world --example partition_bench -- 100000 4 wcell` 验证 16 个文件的分批发布。最后一个参数支持 `json` 或 `wcell`，第二个参数是线程数。详见[场景导出](../scenes.md)和[性能报告](../highpass-p45.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-shared](scene-shared.md)、[scene-highpass](scene-highpass.md) |

[world.rs](../../crates/engine-world/src/world.rs) · [world/registry.rs](../../crates/engine-world/src/world/registry.rs) · [world/partition.rs](../../crates/engine-world/src/world/partition.rs) · [streaming.rs](../../crates/engine-world/src/streaming.rs) · [block_soa.rs](../../crates/engine-world/src/block_soa.rs) · [ecs.rs](../../crates/engine-world/src/ecs.rs) · [ecs/archetype.rs](../../crates/engine-world/src/ecs/archetype.rs) · [ecs/schedule.rs](../../crates/engine-world/src/ecs/schedule.rs) · [world/spatial.rs](../../crates/engine-world/src/world/spatial.rs) · [ecs/bundle.rs](../../crates/engine-world/src/ecs/bundle.rs) · [ecs/changes.rs](../../crates/engine-world/src/ecs/changes.rs) · [scene_graph.rs](../../crates/engine-world/src/scene_graph.rs) · [light.rs](../../crates/engine-world/src/light.rs)

## 排查和验证

实体代次、块索引、原型表索引、分区票号各自处理不同的复用风险。移除组件会改写行顺序。跨帧引用只保留完整 ID。异步路径对构建行数设硬上限，时间为软目标。超大分区分批构建，最终可见性与碰撞状态统一切换。

先运行 `cargo test --locked -p engine-world`，覆盖分块资源依赖、环检测、批量迁移和超出移除历史的游标。检查 `indexed_candidates_match_full_scan`、`archetypes_move_noncopy_rows`、`concurrent_shared_readers` 三组测试。另用 Highpass 观察重复进入同一路段是否产生重复角色和悬空碰撞体。

```powershell
cargo test --locked -p engine-world
```
