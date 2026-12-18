# engine-world · 双索引世界存储、分页原型 ECS、并行调度与分区流送

[模块索引](../modules.md) · [包清单](../../crates/engine-world/Cargo.toml) · [World ECS 专题](../world-ecs.md) · [分区与 HLOD 流送](../streaming.md) · [内存布局](../memory-layout.md)

## 1. 模块作用与定位

`engine-world` 是游戏世界的权威数据所有者，同时承担三大核心职责且**不依赖物理、移动、动画或渲染执行器**：
1. **双索引高性能存储**：将实体的**空间高频列**（区块局部变换、实体标签、包围球）存放在 64 KiB `WorldMemoryArena` 空间块中，同时将**可选组件**存放在按原型（Archetype）组织的 32 KiB 连续页中；角色跨区块移动时仅搬迁空间行，组件页与实体句柄保持原位不动。
2. **十相位并行 ECS 调度（`Schedule`）**：基于 `engine-core::SystemGraph` 自动推导系统间读写依赖，按 `SimulationDomain` 位掩码跳过休眠实体，并在 `WorkerPool` 上对互不重叠的组件页并行执行，在相位屏障处确定性合入延迟 `Commands`。
3. **World Partition 异步流送与 HLOD 表示选择**：独立管理模拟原点唤醒域、视锥/预测视锥流送计划、`.wcell` v2 三层（共享/代理/细节）分帧提交，以及 `RepresentationIndex` 远程聚合成组（HLOD）可见切面。

---

## 2. 核心架构与文件布局

| 模块 / 文件 | 核心类型 | 设计要点 |
| --- | --- | --- |
| [block_soa.rs](../../crates/engine-world/src/block_soa.rs) | `BLOCK_ENTITY_CAPACITY`(736)、`EntityRowData` | 64 KiB 块内 64 字节对齐的 SoA 列布局：`BlockHeader(64B) | ids | tags | transforms | bounds`；单次可变借用 `ids_and_tags_mut` 支持零拷贝单趟更新 |
| [world.rs](../../crates/engine-world/src/world.rs) & `world/{registry,spatial,partition,partition/build}.rs` | `World`、`SpatialChunk`、`EntityLocation`、`EntityRegistry`、`ChunkBlueprint` | `EntityRegistry` 以 O(1) 映射每个 `EntityId` 到 `(空间块+行, 原型表+页+行)`；区分 `AUTHORED`（随区块卸载）与 `SHARED`（跨区迁移晋升的 `PromotedActor` 与持久实体）；`persistent_positions` 保存双精度 `DVec3` |
| [ecs.rs](../../crates/engine-world/src/ecs.rs) & `ecs/{archetype,pages,bundle,changes,presentation,select,schedule}.rs` | `Component`、`Bundle`、`Commands`、`Schedule`、`Phase`(10 相位)、`ComponentTicks`、`MeshComponent`、`SkinComponent`、`MaterialComponent`、`DrawDistance` 等 | 每张原型页 ≤32 KiB / ≤512 行；每列自带 `ComponentTicks` 与 `RowMask` 脏位集 + 4096 项移除日志（`removed_since`）；提供稀疏工作集选择器 `select_mut` / `select_pair_mut` 与列缓存 `column_reader` |
| [streaming.rs](../../crates/engine-world/src/streaming.rs) & `streaming/{activation,cell,index,queue,view}.rs` | `ChunkResidency`、`StreamingConfig`、`StreamView`、`StreamPlan`、`StreamSources`、`SimulationDomain`、`SystemActivity`、`StreamingStats` | 4 级驻留态（`Unloaded`/`ProxyOnly`/`LoadedDormant`/`ActiveSim`）；Z/X 排序 `StreamIndex`；支持 `.wcell` v2（CRC32 + postcard 三层二进制分区）与 JSON 回退；受 `max_spawns_per_frame` 与 `commit_budget_ms` 约束的渐进式 `Build` 提交 |
| [representation.rs](../../crates/engine-world/src/representation.rs) & `representation/roots.rs` | `RepresentationConfig`、`RepresentationNode`、`RepresentationIndex`、`RepresentationSelection` | 基于视点高度、屏幕投影误差与滞回迟滞计算 HLOD 节点切面与预热集合，供 `engine-render-core::StaticScene` 无缝切换原始页与聚合页 |
| [light.rs](../../crates/engine-world/src/light.rs) & [scene_graph.rs](../../crates/engine-world/src/scene_graph.rs) | `LightComponent`、`LightKind`、`BoneSocketAttachment`、`SceneGraph` | 光源组件（方向/点/聚光/矩形面光）、骨骼挂点描述符与层次父子变换传播 |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  V["StreamView<br/>当前视点 + 预测视点 + 模拟原点"] --> PLAN["StreamPlan 评估<br/>独立计算驻留态 / 4 个 SimulationDomain / HLOD 切面"]
  PLAN --> IO["IoPool 异步读取 .wcell v2<br/>(Proxy / Shared / Detail 三层)"]
  IO --> BLD["渐进式 Build 缓冲<br/>按 max_spawns_per_frame 落入 64KiB 块与 32KiB 原型页"]
  BLD --> ACT["set_residency 单趟更新<br/>激活组件页 RowMask 并记录 physics 进入/退出队列"]
  ACT --> SCH["Schedule::run_phase<br/>按 Phase 并发派发不冲突原型页 → 合并 Commands"]
  SCH --> MIG["migrate_dirty<br/>越界实体仅搬迁空间行并晋升 PromotedActor"]
  MIG --> OUT["变更刻 / 移除日志 / 块头版本号 / RepresentationSelection<br/>供 Physics / Animation / ExtractionCache 增量读取"]
```

### 关键运行时不变量
- **迁移不破坏组件地址**：动态角色走出当前 128 m 空间块时，`migrate_dirty` 仅将空间 SoA 行从旧块搬到新块（必要时标记为 `PromotedActor` 防止原区块重载产生重复副本），组件页索引完全不变。
- **域隔离激活**：每个区块可独立开关 `Physics`、`Movement`、`Animation`、`Ai` 四个 `SimulationDomain`；远处建筑拥有渲染可见壳并不代表其脚下碰撞或周边 AI 被激活。
- **变更与删除精确追踪**：下游系统记录自己的 `last_tick`，每帧只需遍历 `query_changed::<T>(since)`、`query_added::<T>(since)` 与 `removed_since::<T>(since)`，避免全表扫描。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 外部依赖 | `anyhow`、`bytemuck`、`crc32fast`、`glam`、`postcard`、`serde`、`serde_json` |
| 禁止依赖（CI 强制） | `engine-physics`、`engine-uaf`、`engine-mover`、`engine-render-core`、`scene-*` |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-world
cargo run --release --locked -p engine-world --example partition_bench
```
覆盖双索引迁移与晋升、原型页变更/删除日志、10 相位并行 `Schedule`、`.wcell` v2 流送与 `RepresentationIndex` HLOD 切面。
