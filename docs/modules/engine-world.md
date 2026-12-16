# engine-world · 世界分区、分页组件与系统调度

[运行手册索引](../modules.md) · [包清单](../../crates/engine-world/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

[分区流送与迁移](../streaming.md) · [空间行与组件页布局](../memory-layout.md) · [调度评审](../ecs-review.md)

## 输入与输出

World 在游戏线程管理空间块、注册表、挂接关系和可选组件。分区准备可在后台执行，所有结构变化在明确的游戏线程阶段提交。详细示例见[世界分区与 ECS](../world-ecs.md)。

## 执行顺序

1. `register_chunk_blueprint` 或 `register_chunk_file` 登记来源。`StreamIndex` 在大地图上按 Z 和 X 排序，查询视点、预测点和各模拟中心附近的窗口，同时保留旧驻留分区用于降级。
2. [视图计划](../../crates/engine-world/src/streaming/view.rs)由 `stream_frame_view` 接收镜头、预测和模拟中心。实体格、[域掩码](../../crates/engine-world/src/streaming/activation.rs)与[渲染表示索引](../../crates/engine-world/src/representation.rs)分别求解。`stream_sync_view` 适用于同步定位。World 只持有表示页编号与空间误差，网格和 GPU 资源由渲染端管理。
3. `EntityRegistry` 统一记录空间行以及原型、页和组件行。`insert_bundle_batch` 按源表规划迁移，`Components` 缓存匹配表。变更追踪随列迁移，`Schedule` 按阶段与读写依赖分发任务，在阶段末提交命令。
4. `migrate_dirty` 只处理进入脏集合的可移动实体。蓝图对象移出来源后保留来源行身份，原区重载跳过已提升的对象。最终销毁清除可选组件、挂接和物理活动记录。

## 数据所有权和失效规则

`SpatialStore` 管理块、常驻位置和脏迁移。`WorldPartition` 管理分区来源、空间索引、准备票号和已提升对象。`SceneGraph` 维护父子关系及双向兄弟链，`BoneSocketAttachment` 保存骨骼挂点，`Activity` 收集进入和退出物理的事件。外部代码通过只读访问器检查原始数据，通过 World 方法更新变换、标签和关系。空间写入推动块版本，可选组件写入推动独立时钟。

每个实体的 `SystemActivity` 随空间与组件迁移维护。组件页保存活动并集以及物理、动画、Mover 和 AI 掩码。`query_domain` 与 `Schedule::set_domain` 可只读指定域，单独改模拟位不改变静态显示版本。共享层在附加层替换时保持身份。详见[分区三条路径](../streaming.md)。
新增签名会清空查询计划。末行补位只更新被移动实体的行号。移动共有列保留原添加和修改时间。`removed_since` 的记录数上限为每类型 4096，溢出时返回 `None`。消费者应重建投影，同时校验世界编号。详见[游标与分块示例](../world-ecs.md)。

## 从文件到可见分区

[分层读取器](../../crates/engine-world/src/streaming/cell.rs)通过共享 IO 池读取冷载所需的共享层和目标附加层。后续仅替换附加层。模拟进出、视野缺口、常规升级与推测预取分开排序。主线程按预算发布，取消后忽略旧票据，损坏在退役旧层前报告。

[隐藏构建](../../crates/engine-world/src/world/partition/build.rs) 优先预留世界中空闲的块。若要回收旧层才能容纳全部数据，差额先放临时块，发布时只复制这部分。预留 ID 在注册表中不可见。暂存层持有名称、装配件、灯光等组件页。发布时转交这些页，绑定实体位置，重置列时间戳并交付物理进入事件。需求撤销、切换质量、替换来源及改用同步加载时清理未完成的构建。可用容量加旧层容量仍然不足时，异步请求继续等待，旧层保持可见。同步调用返回空间不足。

用 `cargo run --release --locked -p engine-world --example partition_bench -- 100000 4 wcell` 验证 16 个文件的分批发布。第二个参数为线程数，第三个参数为 `json` 或 `wcell`，第四个可选 `spatial`、`mesh` 或 `linked`。详见[场景导出](../scenes.md)和[性能报告](../dual-ecs-benchmark.md)。

## 页和作业

每 64 KiB 空间块最多容纳 736 行。可选组件按签名另存为连续列。静态来源按分区拥有完整页，可移动的运行时对象在同一签名下共享页。同一签名共享按类型排序的目录，列元数据保存在紧凑数组。某一类型的数据在本页可按行遍历，跨页不要求物理连续。`column_reader` 为只读工作表复用最近的页切片。活跃掩码让模拟任务跳过休眠行，渲染和全量查询仍可读取它们。`select_pair_mut` 先按物理位置划分不重叠的行，再恢复调用者顺序，重复 ID 会被拒绝。

类型化系统按组件与资源的类型、读写模式、显式依赖及独占边界分批。作业内对已有列的写入在下一波可见，创建或删除等命令到阶段末才生效。大范围退役按页记录删除，消费者发现游标失效时重建。父子关系独立于物理页，拆除子节点会同时修正左右兄弟，父节点退役只解除直接子节点的挂接。

## 两种行位置与三种修改

| 操作 | 空间块 | 原型页 | 读者注意事项 |
| --- | --- | --- | --- |
| 角色从 A 区走到 B 区 | `migrate_dirty` 更新空间位置 | 运行时角色的组件组合不变时可以留在原页 | 下一批通过实体 ID 重新定位 |
| 增加一个组件 | 位置可保持 | 移至新组合对应的原型，原页可能用尾行补洞 | 先结束页借用再提交结构变更 |
| 一整个分区退役 | 释放对应块 | 分区独占页可以整页回收 | 删除游标和快照失效仍需处理 |

[空间块](../../crates/engine-world/src/block_soa.rs)的容量为 736 行。[原型页](../../crates/engine-world/src/ecs/pages.rs)按实体 ID、各列元素及变更标记的估算大小，把 32 KiB 目标换算为 1 至 512 行，再向下取二的幂。它是列容量估算，堆外数据及向量自身开销另计。高频系统遍历所需列，大型共享资源用句柄间接引用。少量可选组件的组合过多时，先看实际页占用再决定是否合并。

## 建立一个增量读者

1. 首次读取时记住 `world_id()`，构建全量索引，保存 `change_tick()`。两个消费者应各自保存游标。
2. 下一轮从相同游标读取 `query_changed` 与 `removed_since`。同一个 ID 在窗口内可能经历移除和重新添加，最终以当前组件是否存在为准。
3. [删除记录](../../crates/engine-world/src/ecs/changes.rs)按组件类型保存，容量上限是 4,096 项，溢出按整批处理。`None` 表示已漏掉记录，空迭代器才表示没有删除。世界身份变化或记录丢失时重建索引，成功后再推进游标。
4. 退役、外部读取失败、取消后迟到的结果和实体槽复用应分别测试。大型分区可在 [build.rs](../../crates/engine-world/src/world/partition/build.rs) 追踪尚未发布的构建，检查正式发布前查询和物理绑定是否仍指向旧层。

实操见[流送排查](../operations.md#流送和资源)与[批量组件示例](../world-ecs.md#批量操作和变更游标)。

分区检查器用 `chunk_grid_summary` 先枚举驻留区块，再补尚未驻留的蓝图，按 `(z, x)` 排序。相同坐标只保留驻留数据。UI 直接使用这份数组定位实际区块，避免两端各自构造映射表。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md) |

[world.rs](../../crates/engine-world/src/world.rs) · [world/registry.rs](../../crates/engine-world/src/world/registry.rs) · [world/partition.rs](../../crates/engine-world/src/world/partition.rs) · [world/partition/build.rs](../../crates/engine-world/src/world/partition/build.rs) · [streaming.rs](../../crates/engine-world/src/streaming.rs) · [block_soa.rs](../../crates/engine-world/src/block_soa.rs) · [ecs.rs](../../crates/engine-world/src/ecs.rs) · [ecs/archetype.rs](../../crates/engine-world/src/ecs/archetype.rs) · [ecs/pages.rs](../../crates/engine-world/src/ecs/pages.rs) · [ecs/presentation.rs](../../crates/engine-world/src/ecs/presentation.rs) · [ecs/schedule.rs](../../crates/engine-world/src/ecs/schedule.rs) · [ecs/select.rs](../../crates/engine-world/src/ecs/select.rs) · [world/spatial.rs](../../crates/engine-world/src/world/spatial.rs) · [ecs/bundle.rs](../../crates/engine-world/src/ecs/bundle.rs) · [ecs/changes.rs](../../crates/engine-world/src/ecs/changes.rs) · [scene_graph.rs](../../crates/engine-world/src/scene_graph.rs) · [light.rs](../../crates/engine-world/src/light.rs)

## 排查和验证

实体代次、块索引、原型表索引、分区票号各自处理不同的复用风险。移除组件会改写行顺序。跨帧引用只保留完整 ID。异步路径对构建行数设硬上限，时间为软目标。超大分区分批构建，最终可见性与碰撞状态统一切换。

先运行 `cargo test --locked -p engine-world`，覆盖分块资源依赖、环检测、批量迁移和超出移除历史的游标。检查 `indexed_candidates_match_full_scan`、`archetypes_move_noncopy_rows`、`concurrent_shared_readers` 三组测试。另用 `afterlight_cooked_cells_retire_and_recreate_the_same_street_lights` 验证重复进入路段时灯光实体的回收和重建。

```powershell
cargo test --locked -p engine-world
```
