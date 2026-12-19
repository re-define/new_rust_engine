# engine-world · 双索引世界存储、分页原型 ECS、并行调度与分区流送

[模块索引](../modules.md) · [包清单](../../crates/engine-world/Cargo.toml) · [World ECS 专题](../world-ecs.md) · [分区与 HLOD 流送](../streaming.md) · [内存布局](../memory-layout.md)

## 1. 模块作用与定位

`engine-world` 是游戏世界的权威数据所有者，承担三大核心职责且**在生产构建中严禁依赖物理、移动、动画或渲染执行器**：
1. **双索引高性能与大世界（LWC）存储**：将实体的**空间高频列**（区块局部 `f32` 变换、128-bit `EntityTags`、包围球）存放在 64 KiB `WorldMemoryArena` 空间 SoA 块（每块 736 实体）中，同时将**可选组件**存放在按原型（Archetype）与区块归属组织的 32 KiB 连续页（每页 ≤512 行）中；世界坐标以双精度 `DVec3` 表达（持久化实体另存于 `persistent_positions`）。角色跨区块移动时仅搬迁空间行，组件页与实体句柄保持原位不动。
2. **十相位域隔离并行 ECS 调度（`Schedule`）**：基于 `engine-core::system_graph` 自动推导组件与资源的读写冲突依赖，按 `SimulationDomain` 位掩码在页级跳过休眠实体，并在 `WorkerPool` 上对互不重叠的原型页并行执行，在相位屏障处按确定性顺序合入延迟 `Commands`。
3. **World Partition `.wcell` v2 流送与 `RepresentationIndex` HLOD 表示选择**：独立管理多模拟原点唤醒域、视锥与预测视锥流送计划、`.wcell` v2（共享/代理/细节三层）分帧渐进提交，以及按屏幕像素误差与滞回迟滞计算的远程聚合（HLOD）可见切面与预热集合。

---

## 2. 核心架构与文件布局

| 模块 / 文件 | 核心类型 | 设计要点 |
| --- | --- | --- |
| [block_soa.rs](../../crates/engine-world/src/block_soa.rs) | `BLOCK_ENTITY_CAPACITY`（736）、`EntityRowData`、`ids_and_tags_mut`、`push_row`、`swap_remove_row` | 64 KiB 块内 64 字节对齐 SoA 列布局：`BlockHeader(64 B) \| ids \| tags \| transforms \| bounds`；插入与 swap-remove 保持零空洞稠密排列并递增 `BlockHeader.version` |
| [world.rs](../../crates/engine-world/src/world.rs) & `world/{registry,spatial,partition,partition/build}.rs` | `World`、`SpatialChunk`、`EntityLocation`、`EntityRegistry`、`EntitySpawnDesc`、`MigrationRequest` | `EntityRegistry` 以 O(1) 映射 `EntityId` 到 `(空间块+行, 原型表+页+行)` 与活动掩码；区分 `AUTHORED`（随区块卸载）与 `SHARED`（跨区迁移晋升的 `PromotedActor` 与持久层 `PERSISTENT_CHUNK_SLOT`）；追踪碰撞姿态变更队列供物理绑定消费 |
| [ecs.rs](../../crates/engine-world/src/ecs.rs) & `ecs/{archetype,pages,bundle,changes,presentation,select,schedule}.rs` | `Component`、`Bundle`、`Commands`、`Schedule`、`Phase`（10 相位）、`SystemId`、`SystemContext`、`ComponentTicks`、`PageStats`、`MeshComponent`、`SkinComponent`、`MaterialComponent`、`PhysicsProxyComponent`、`DrawDistance` 等 | 每张原型页 ≤32 KiB / ≤512 行且按区块与运行时池隔离（绝不混放）；每页内嵌 5 组 `RowMask`（`ActivityMasks`）；每列自带 `ComponentTicks` 与 4096 项移除日志（`removed_since`）；支持稀疏工作集选择器 `select_mut` / `select_pair_mut` / `select_pair_with_mut` 与缓存列读器 `column_reader` |
| [streaming.rs](../../crates/engine-world/src/streaming.rs) & `streaming/{activation,cell,index,queue,view}.rs` | `ChunkResidency`、`StreamingConfig`、`ElevatedHorizon`、`StreamView`、`ViewCoverage`、`StreamPlan`、`StreamSources`、`ActivationBand`、`SimulationRanges`、`SimulationDomain`（`Any`/`Physics`/`Animation`/`Mover`/`Ai`）、`SystemActivity`、`ChunkBlueprint`、`ChunkSource`、`StreamingStats` | 4 级驻留态（`Unloaded`/`ProxyOnly`/`LoadedDormant`/`ActiveSim`）；`.wcell` v2（CRC32 + postcard 三层二进制分区）与 JSON 回退；支持按海拔动态扩展远景地平线（`ElevatedHorizon`）；受 `max_transitions_per_frame`、`max_spawns_per_frame` 与 `commit_budget_ms` 约束的渐进式 `Build` 分帧提交 |
| [representation.rs](../../crates/engine-world/src/representation.rs) & `representation/roots.rs` | `RepresentationConfig`、`RepresentationNode`、`RepresentationIndex`、`RepresentationSelection`、`RepresentationStats` | 后序独占子树切面选择：结合距离阈值 `aggregate_m * 2^level` 与屏幕投影误差 `error_m * focal_px / max_error_px`，带滞回迟滞 `hysteresis_m`、预警预热区 `prewarm_m` 与视野退出保留计时 `retention_s` |
| [light.rs](../../crates/engine-world/src/light.rs) & [scene_graph.rs](../../crates/engine-world/src/scene_graph.rs) | `LightComponent`、`LightKind`、`BoneSocketAttachment`、`SceneGraph` | 光源组件（方向/点/聚光/面光）、骨骼挂点描述符与层次父子关系管理 |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  V["StreamSources + StreamView<br/>模拟原点 / 当前视点 / 预测视点 / 镜头焦距"] --> PLAN["StreamPlan 评估<br/>独立计算驻留态 / 4 个 SimulationDomain / RepresentationIndex HLOD 切面"]
  PLAN --> IO["IoPool 异步读取 .wcell v2<br/>(Proxy / Shared / Detail 三层)"]
  IO --> BLD["渐进式 Build 缓冲<br/>按 max_spawns_per_frame & commit_budget_ms 落入 64 KiB 块与 32 KiB 原型页"]
  BLD --> ACT["set_residency / SystemActivity::apply<br/>更新页级 RowMask 并记录物理进入/退出事件"]
  ACT --> SCH["Schedule::run_phase (10 相位)<br/>按 Phase 并发派发不冲突原型页 (≥256 行走 WorkerPool) → 合并 Commands"]
  SCH --> MIG["migrate_dirty<br/>越界实体仅搬迁 64 KiB 空间行并晋升 PromotedActor"]
  MIG --> OUT["变更刻 / 移除日志 / BlockHeader.version / RepresentationSelection<br/>供 Physics / Animation / ExtractionCache 增量读取"]
```

### 关键运行时不变量
- **10 相位固定管线**：`PostPhysics` → `PreStreaming` → `StreamingCommit` → `PreSimulation` → `FixedSimulation` → `PreMovement` → `Animation` → `LateTransform` → `RenderExtraction` → `EndFrame`。各相位默认过滤不同域：`PreMovement` 默认只遍历 `Mover` 域活跃行，`Animation` 默认只遍历 `Animation` 域，`PreSimulation` / `FixedSimulation` 默认遍历 `Any` 域，其余驻留/渲染相位遍历全部常驻行。
- **域隔离与静体保活**：每个区块与非流送受管实体独立计算 `Physics`、`Animation`、`Mover`、`Ai` 四个 `ActivationBand`。特别地，当某区块的 `physics` 域已休眠但 `mover` 域仍活跃时，`SystemActivity::apply` 会为带 `STATIC_COLLIDER | PHYSICS_CAPABLE` 的静态碰撞体保留 `PHYSICS_ACTIVE`，确保边缘角色同步扫掠永不掉穿地面。
- **迁移不破坏组件地址**：动态角色越过默认 128 m 空间块边界时，`migrate_dirty` 仅通过 `WorldMemoryArena::block_bytes_pair_mut` 搬迁空间 SoA 行并标记 `PromotedActor`（防止原区块重载产生重复副本），其 32 KiB 组件页地址与 `EntityId` 保持不变。
- **变更与移除精确追踪**：下游系统各自记录 `last_tick`，每帧只需消费 `query_changed::<T>(since)`、`query_added::<T>(since)` 与 `removed_since::<T>(since)`，避免全表扫描。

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

覆盖双索引 LWC 迁移与 `PromotedActor` 晋升、32 KiB 原型页变更/移除日志与 `SimulationDomain` 掩码、10 相位并行 `Schedule`、`.wcell` v2 流送与 `ElevatedHorizon`，以及 `RepresentationIndex` HLOD 切面切换与屏幕误差约束。
