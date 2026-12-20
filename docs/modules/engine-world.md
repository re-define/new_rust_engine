# engine-world · 双索引世界存储、分页原型 ECS、零实体 FastGeo、MassLOD 与分区流送

[模块索引](../modules.md) · [包清单](../../crates/engine-world/Cargo.toml) · [World ECS 专题](../world-ecs.md) · [分区与 HLOD 流送](../streaming.md) · [内存布局](../memory-layout.md)

## 1. 模块作用与定位

`engine-world` 是游戏世界的权威数据所有者，承担四大核心职责且**在生产构建中严禁依赖物理、移动、动画或渲染执行器**：
1. **双索引 LWC 存储 + 零迁移稀疏存储 + 通用空间查询**：将实体的**空间高频列**（区块局部 `f32` 变换、128-bit `EntityTags`、包围球）存放在 64 KiB `WorldMemoryArena` 空间 SoA 块（每块 736 实体）中，将**可选组件**存放在按原型（Archetype）与区块归属组织的 32 KiB 连续页（每页 ≤512 行，附带每页共享 `ChunkFragment` 与原子 `PageContentionMask`）中，并通过 `SparseStorage`/`SparseSet<T>` 为高频瞬态状态和零字节标签提供**零原型迁移**挂载；世界坐标以双精度 `DVec3` 表达，内置通用 2D/3D `SpatialHashGrid` 与可按拓扑深度单趟传播的 `SceneGraph`。
2. **多组件元组并行 ECS 调度（`Schedule`）与 250-Bucket `MassLOD`**：支持任意多读/多写组件、多资源、稀疏集及 `With`/`Without` 过滤的并行 `QueryBuilder` / `PageView` 内核，按 `SimulationDomain` 位掩码在页级跳过休眠实体并在 `WorkerPool` 上并发执行；内置对标 UE 5.10 的 `LodBucketScheduler`（250 桶定额限流、可见优先、10% 内缩滞回与 ±10% 错峰变帧率）。
3. **World Partition `.wcell` v3、零实体 `FastGeoPage`、HLOD 5 帧驻留门控与慢流碰撞保护**：支持 `.wcell` v3（四层：共享 / 代理 / 细节 / `fast_geo` 零实体静态批次，完全向后兼容 v1/v2）、加权多源流送（`StreamingSource` 0–255 优先级与扇区方向调制）、`SlowStreamingPolicy` 碰撞临界同步保底、多视口 `MultiViewStreamPlan`、`RepresentationIndex` 5 帧 GPU 驻留预热防弹窗门控，以及动态实体持久化 Delta 层（`WorldPersistenceStore` SaveGame 序列化）。
4. **松散层次分区网格、运行时 DataLayer 与 CoW `StateStream`**：提供对标 UE 5.10 的 `LooseHierarchicalGrid`（$2^L$ 层级、1/4 格宽松边界容忍与可选 3D 垂直分格）、`DataLayerManager` 运行时动态图层切换（`Unloaded`/`Loaded`/`Activated`），以及锁无关友好 CoW `StateStream`（`Pow2ChunkedStorage` 几何分桶、不可变 `Arc<TickSnapshot>`、RT `consume_interpolated` 时间插值与非阻塞 GC）。

---

## 2. 核心架构与文件布局

| 模块 / 文件 | 核心类型 | 设计要点 |
| --- | --- | --- |
| [block_soa.rs](../../crates/engine-world/src/block_soa.rs) | `BLOCK_ENTITY_CAPACITY`（736）、`EntityRowData`、`ids_and_tags_mut`、`push_row`、`swap_remove_row` | 64 KiB 块内 64 字节对齐 SoA 列布局：`BlockHeader(64 B) \| ids \| tags \| transforms \| bounds`；插入与 swap-remove 保持零空洞稠密排列并递增 `BlockHeader.version` |
| [world.rs](../../crates/engine-world/src/world.rs) & `world/{registry,spatial,partition,partition/build}.rs` | `World`、`SpatialChunk`、`EntityLocation`、`EntityRegistry`、`EntitySpawnDesc`、`MigrationRequest` | `EntityRegistry` O(1) 映射 `EntityId` 到 `(空间块+行, 原型表+页+行, source_layer/source_row)`；区分 `AUTHORED` / `SHARED` / `PromotedActor` 与持久层；托管 `FastGeoRegistry`、`SpatialHashGrid`、`WorldPersistenceStore` 与 `DataLayerManager` |
| [ecs.rs](../../crates/engine-world/src/ecs.rs) & `ecs/{archetype,pages,bundle,changes,presentation,select,schedule,sparse}.rs` | `Component`、`Bundle`、`Commands`、`Schedule`、`QueryBuilder`、`PageView`、`Access`、`Phase`（10 相位）、`SparseSet<T>`、`PageStats`、`ComponentTicks` | 32 KiB 原型页（≤512 行）支持每页 `ChunkFragment` 元数据与原子 `AtomicU64` `contention_mask`；`Schedule` 支持 `add_read2`/`add_read3`/`add_write2`/`add_write_with2`/`add_write2_with`/`add_with_sparse`/`add_sparse_write`/`add_page_query` 多组件并发；`SparseStorage` 零原型迁移挂载并在 `despawn`/区块卸载时自动 O(1) 清理 |
| [lod_buckets.rs](../../crates/engine-world/src/lod_buckets.rs) | `MAX_BUCKETS_PER_LOD`（250）、`LodTier`、`LodBucketConfig`、`LodViewer`、`LodEntityInput`、`LodEntityState`、`LodBucketScheduler`、`LodBucketStats` | O(N) 两趟 250 桶计数封顶 LOD（视锥可见优先于视锥外）、10% 内缩滞回防抖、连续显著度 `[0, 3]` 及 ±10% 确定性错峰变帧率控制器 |
| [fast_geo.rs](../../crates/engine-world/src/fast_geo.rs) | `FAST_GEO_SURROGATE_BIT`、`FastGeoShape`、`FastGeoInstance`、`FastGeoCollider`、`FastGeoPage`、`FastGeoPageKey`、`FastGeoDelta`、`FastGeoRegistry` | 零实体、零 64 KiB 块、零 ECS 列的不可变静态视觉/静态碰撞通道；高位代理键 `surrogate_key` 直通 `QueryWorld`/`RapierBackend` 与 `ExtractionCache` |
| [streaming.rs](../../crates/engine-world/src/streaming.rs) & `streaming/{activation,cell,index,queue,view}.rs` | `ChunkResidency`、`StreamingConfig`、`StreamingSource`、`SlowStreamingPolicy`、`SlowStreamingState`、`MultiViewStreamPlan`、`StreamView`、`ViewCoverage`、`ElevatedHorizon`、`ChunkBlueprint`、`StreamingStats` | 4 级驻留态；`.wcell` v3（`shared`/`proxy`/`detail`/`fast_geo` 四层 CRC32 + postcard，兼容 v1/v2）；加权多源 0–255 优先级与扇区方向调制；`SlowStreamingPolicy` 预警/阻塞状态检测与碰撞临界同步刷新；多视口并集规划 `MultiViewStreamPlan` |
| [representation.rs](../../crates/engine-world/src/representation.rs) & `representation/roots.rs` | `RepresentationConfig`（含 `warmup_frames: u8` 默认 5）、`RepresentationNode`、`RepresentationIndex`、`RepresentationSelection`、`RepresentationStats` | 后序独占子树 HLOD 切面选择：距离阈值 + 屏幕投影误差 + 滞回/预热/退场保留 + `report_pages_resident` GPU 驻留确认 5 帧预热门控（切镜 `dt == None` 立即切换） |
| [spatial_hash.rs](../../crates/engine-world/src/spatial_hash.rs) | `SpatialHashGrid`、`SpatialGridMode`（`Grid2DXz`/`Grid3D`）、`SpatialEntry` | O(1) 均摊 `upsert`/`remove`、零分配 `for_each_in_radius_xz/3d` 及 `query_nearest_k`，供 AI 感知与人群避让直接查询 |
| [persistence.rs](../../crates/engine-world/src/persistence.rs) | `WorldPersistenceStore`、`ChunkDelta`、`AuthoredLayerKind`、`AuthoredSlotKey`、`PersistedEntityState` | 按稳定 authored slot 记录摧毁/状态变更/自定义字节并集成至 `prepare_row` 与 `spawn_count`，支持 `postcard` 与 JSON 存档往返 |
| [scene_graph.rs](../../crates/engine-world/src/scene_graph.rs) & [light.rs](../../crates/engine-world/src/light.rs) | `SceneGraph`、`LocalTransform`、`BoneSocketAttachment`、`LightComponent` | 维护每节点拓扑深度 `depth: u16` 与脏集合，支持 `World::propagate_hierarchy_transforms()` 按升序深度单趟传播任意多层嵌套父子变换 |
| [lh_grid.rs](../../crates/engine-world/src/lh_grid.rs) | `LooseHierarchicalGrid<T>`、`LhGridConfig`、`LhCellId`、`LhGridItem<T>` | $S_L = S_0 \cdot 2^L$ 多层松散网格（1/4 格宽松外溢容忍、大型地标自动晋升粗层、可选 3D `enable_vertical`） |
| [data_layers.rs](../../crates/engine-world/src/data_layers.rs) | `DataLayerId`、`DataLayerState`、`DataLayerEntry`、`DataLayerManager`、`DataLayerTransitionStats` | 运行时无损切换剧情/季节/昼夜图层（自动挂载/卸载带独立 `page_tag` 的 `FastGeoPage` 与动态实体） |
| [state_stream.rs](../../crates/engine-world/src/state_stream.rs) | `Pow2ChunkedStorage<T>`、`StateHandle`、`Interpolatable`、`TransformState`、`TickSnapshot<S>`、`StateStream<S>`、`StateStreamConsumer<S>` | 几何幂次分桶（永不搬迁旧桶地址）、GT CoW 增量快照发布、RT `sample_interpolated(render_time_s)` 平滑插值与基于原子消费水位的非阻塞 GC |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  V["StreamSources + StreamingSource[] + StreamView / MultiViewStreamPlan"] --> PLAN["StreamPlan 评估<br/>4 级驻留态 / 4 个 SimulationDomain / RepresentationIndex 5 帧 GPU 驻留门控"]
  PLAN --> IO["IoPool 异步读取 .wcell v3<br/>(Shared / Proxy / Detail / FastGeo 四层, 兼容 v1/v2)"]
  IO --> BLD["渐进 Build + WorldPersistenceStore Delta 过滤/回填<br/>+ SlowStreamingPolicy 碰撞临界同步保底"]
  BLD --> FG["FastGeoRegistry 零实体直通<br/>drain_fast_geo_deltas() → QueryWorld/Rapier + ExtractionCache"]
  BLD --> ACT["set_residency / SystemActivity::apply<br/>更新页级 RowMask + DataLayerManager 覆写"]
  ACT --> SCH["Schedule::run_phase (10 相位)<br/>多组件元组 PageView + SparseStorage + PageContentionMask → 合并 Commands"]
  SCH --> HIER["propagate_hierarchy_transforms() (升序拓扑深度)<br/>+ migrate_dirty() (跨块仅搬迁空间行)"]
  HIER --> OUT["变更刻 / 移除日志 / FastGeoDelta / RepresentationSelection / StateStream CoW"]
```

### 关键运行时不变量
- **10 相位与多组件并行安全**：`Schedule::compile` 在 `Component` / `Resource` / `Sparse` 三个独立域内推导全部读写冲突；同一波次内访问互不重叠列的多个系统可在 `WorkerPool` 上并发访问同一原型页，并通过每页 `AtomicU64` `contention_mask` 统计并发页重叠。
- **零实体 `FastGeoPage` 生命周期**：主区块 `page_tag == 0` 在冷加载时随 `.wcell` v3 挂载、跨 Proxy↔Detail 切换保持常驻零抖动、随区块卸载自动撤除；`DataLayer`（`0x4000_0000+`）与 `HiGen`（`0x2000_0000..0x3fff_ffff`）使用互不冲突的 `page_tag` 叠加共存。
- **域隔离、慢流保底与静体保活**：当区块 `physics` 休眠但 `mover` 活跃时静态碰撞体保持 `PHYSICS_ACTIVE`；开启 `SlowStreamingPolicy::strict()` 时，进入高优先级源 `block_ratio`（默认 25%）内的未就绪 `ActiveSim` 单元会被同步冲刷，杜绝掉穿地面。
- **持久化 Delta 与变换传播**：`WorldPersistenceStore` 在 `prepare_row` 与 `spawn_count` 阶段精准跳过已摧毁 authored slot 并恢复位置/标签/自定义字节；`World::propagate_hierarchy_transforms()` 在无脏节点时 O(1) 零成本返回，有脏子树时按拓扑深度 `1..=max_depth` 单趟收敛。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 外部依赖 | `anyhow`、`bytemuck`、`crc32fast`、`glam`、`postcard`、`serde`、`serde_json` |
| 禁止依赖（CI 强制） | `engine-physics`、`engine-uaf`、`engine-mover`、`engine-render-core`、`scene-*` |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)、[scene-kovir](scene-kovir.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-world
cargo run --release --locked -p engine-world --example partition_bench
```

全部 **66 项单元测试** 覆盖多组件并行 `Schedule`、`SparseStorage` 零迁移与自动回收、250-Bucket `LodBucketScheduler`、`FastGeoPage` + `.wcell` v1/v2/v3 兼容性、`RepresentationIndex` 5 帧 GPU 驻留门控、加权多源与 `SlowStreamingPolicy`、`SpatialHashGrid` 2D/3D 查询、`WorldPersistenceStore` SaveGame 往返、`SceneGraph` 深度变换传播、`LooseHierarchicalGrid` 2D/3D、`DataLayerManager`、`StateStream` CoW 插值与非阻塞 GC 及 `MultiViewStreamPlan`。
