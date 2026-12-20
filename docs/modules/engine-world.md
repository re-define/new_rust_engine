# `engine-world` — 分页原型 ECS、World Partition 流式分区、空间索引与状态流

## 1. 模块定位与核心职责

`engine-world` 位于引擎世界存储与空间编排层（World Storage & Partitioning Layer），位于 `engine-core` 与 `engine-jobs` 之上，严禁依赖任何物理、动画、移动或渲染执行器（由 `module_boundaries.rs` 在 CI 中硬性强制）。它管理开放世界的全部实体存储、空间流式分区、零实体静态批次、层次变换、空间索引与游戏线程到渲染线程（GT $\to$ RT）的状态同步契约。

其七大核心职责为：
1. **双域解耦存储（64 KiB 空间 SoA 块 + 32 KiB 分页原型 ECS + 零迁移稀疏集）**：将高频空间变换/标签/包围球保存在 `WorldMemoryArena` 的 64 KiB 缓存行对齐 SoA 块（`block_soa.rs`），将可选类型化组件保存在 32 KiB 幂次分页原型表（`ecs/pages.rs`、`ecs/archetype.rs`），并将瞬态状态标签存放在零迁移 `SparseSet<T>`（`ecs/sparse.rs`）。实体跨区块迁移仅搬移空间行，ECS 列与外部 `EntityId` 句柄保持 100% 稳定。
2. **变更刻（`ChangeTick`）增量追踪与多线程并行调度器（`ecs/changes.rs`、`ecs/schedule/`）**：以每列每行 `ComponentTicks` + 512 位快速脏位掩码 + 4096 槽有界移除日志提供 `query_changed` / `query_added` / `removed_since` / `has_removed_since`；10 阶段 DAG `Schedule` 自动推导读写冒险并在 `WorkerPool` 上对不相交列并发派发。
3. **World Partition 四态流式分区、多视图视锥优先级与 `.wcell` v3（`streaming/`、`world/partition/`、`persistence.rs`）**：实现 `Unloaded / ProxyOnly / LoadedDormant / ActiveSim` 迟滞状态机、4 域独立模拟激活带（Physics/Animation/Mover/AI）、视锥前向覆盖扩展、多视口联合计划（`MultiViewStreamPlan`）、加权多锚点（`StreamingSource`）、慢流式碰撞保护（`SlowStreamingPolicy`）及不可变蓝图上的持久化增量层（`WorldPersistenceStore`）。
4. **双空间查询结构（`lh_grid.rs`、`spatial_hash.rs`）**：提供支持自动地标提升与可选 3D 垂直分区的松散层次网格 `LooseHierarchicalGrid`，以及面向 AI 感知/群体避障的 2D XZ / 3D 均匀空间哈希网格 `SpatialHashGrid`。
5. **零 ECS 静态几何通道（`fast_geo.rs`）与动态数据层（`data_layers.rs`）**：`FastGeoPage` 以不可变 `Arc` 批直接流式挂载静态实例与代理碰撞体（零 `EntityId`、零 64 KiB 块分配）；`DataLayerManager` 管理 `Unloaded / Loaded / Activated` 三态运行时内容叠加层。
6. **层次场景图与骨骼插槽（`scene_graph.rs`、`world/hierarchy.rs`）与渲染表示索引（`representation.rs`）**：按拓扑深度升序单遍传播 `LocalTransform`；`RepresentationIndex` 独立驱动 HLOD 树形切面选择与 GPU 驻留预热闸门。
7. **$O(N)$ 分桶降频 LOD 调度器（`lod_buckets.rs`）与 CoW 状态流（`state_stream.rs`）**：无需排序的 250 桶硬上限 LOD 计算器配 $\pm 10\%$ 交错变帧率更新；基于永不重分配的 `Pow2ChunkedStorage` 与不可变 `Arc<TickSnapshot<S>>` 实现 GT $\to$ RT 零锁插值与非阻塞 GC。

---

## 2. 代码架构与真实文件布局

```text
crates/engine-world/
├── Cargo.toml
├── examples/
│   └── partition_bench.rs      # World Partition 规模基准示例
└── src/
    ├── lib.rs                  # 顶层重导出
    ├── block_soa.rs            # 64 KiB 缓存行对齐 SoA 块布局（容量 736 实体/块）
    ├── world.rs                # World 核心结构、spawn/despawn、活动统计与持久化钩子
    ├── world/
    │   ├── registry.rs         # EntityRegistry / EntityLocation (O(1) 代际间接表)
    │   ├── spatial.rs          # SpatialStore 64 KiB 块分配与延迟跨区块迁移 flush_migrations
    │   ├── partition.rs        # WorldPartition 流式编排、多源调度与卸载回收
    │   ├── partition/
    │   │   └── build.rs        # 分帧增量构建未发布区块层 Build (预算限流 + 可取消)
    │   ├── hierarchy.rs        # 父子变换拓扑传播与 BoneSocketAttachment
    │   ├── inspect.rs          # for_each_block / chunk_grid_summary / inspect_chunk_entities
    │   └── tests.rs            # 迁移、四态流式、文件流式取消、拓扑传播等集成测试
    ├── ecs.rs                  # Component trait / Resources / Commands / SystemContext / 单元测试
    ├── ecs/
    │   ├── archetype.rs        # Components / Table / Packed 列存储与查询计划缓存
    │   ├── pages.rs            # 32 KiB 幂次分页 Archetype、5 域 RowMask 与整页回收
    │   ├── changes.rs          # ComponentTicks / Changes 变更刻与 4096 槽移除日志 (has_removed_since)
    │   ├── bundle.rs           # Bundle 静态多组件批量插入
    │   ├── sparse.rs           # SparseSet<T> / SparseStorage 零迁移稀疏组件存储
    │   ├── presentation.rs     # 渲染/阴影/几何模式/材质/蒙皮等内建表现组件
    │   ├── select.rs           # 稀疏工作行选择辅助
    │   ├── schedule.rs         # 10 阶段 Schedule DAG 编译、互斥围栏与系统注册
    │   └── schedule/
    │       ├── query.rs        # QueryBuilder / Access / PageView 列级借用视图
    │       └── execute.rs      # 并行波次分发、页级竞争掩码与命令有序归并
    ├── streaming.rs            # StreamingConfig / ChunkResidency / SlowStreamingPolicy / StreamingSource
    ├── streaming/
    │   ├── activation.rs       # ActivationBand / SimulationRanges / SystemActivity (4 域独立激活)
    │   ├── view.rs             # StreamView / StreamPlan / MultiViewStreamPlan / Retention
    │   ├── index.rs            # StreamIndex 排序坐标索引与 Transition 优先级公式
    │   ├── queue.rs            # StreamQueue 基于 IoPool("WorldCell") 的有界异步读写与抢占
    │   └── cell.rs             # .wcell v1/v2/v3 四层二进制目录（postcard + CRC32）
    ├── lh_grid.rs              # LooseHierarchicalGrid 松散层次空间网格（可选 3D）
    ├── spatial_hash.rs         # SpatialHashGrid 2D XZ / 3D 均匀哈希网格与 K 近邻
    ├── fast_geo.rs             # FastGeoPage / FastGeoInstance / FastGeoCollider / FastGeoRegistry
    ├── data_layers.rs          # DataLayerManager / DataLayerState 三态运行时叠加层
    ├── persistence.rs          # WorldPersistenceStore / ChunkDelta 不可变区块持久化增量
    ├── representation.rs       # RepresentationIndex HLOD 树形选择与 GPU 驻留预热闸门
    ├── representation/
    │   └── roots.rs            # 稀疏表示树根空间索引
    ├── scene_graph.rs          # SceneGraph O(1) 双向兄弟链与拓扑深度维护
    ├── light.rs                # LightComponent / LightKind（7 种光源，无限光源归入持久层）
    ├── lod_buckets.rs          # LodBucketScheduler 250 桶硬上限 LOD + ±10% 交错变帧率
    └── state_stream.rs         # Pow2ChunkedStorage / StateStream / StateStreamConsumer CoW 插值流
```

| 关键源文件 | 核心类型 / 函数 | 职责摘要 |
| --- | --- | --- |
| [`crates/engine-world/Cargo.toml`](../../crates/engine-world/Cargo.toml) | crate 清单 | 仅依赖 `engine-core`、`engine-jobs`、`glam`、`bytemuck`、`crc32fast`、`postcard`、`serde`、`serde_json`、`anyhow` |
| [`crates/engine-world/src/block_soa.rs`](../../crates/engine-world/src/block_soa.rs) | `BLOCK_ENTITY_CAPACITY(736)`、`EntityRowData`、`push_row`、`swap_remove_row` | 64 KiB 块内 64 B 对齐 4 列 SoA 读写与无空洞尾交换删除 |
| [`crates/engine-world/src/ecs/pages.rs`](../../crates/engine-world/src/ecs/pages.rs) | `Archetype`、`RowMask`、`ActivityMasks`、`PageStats` | 32 KiB 幂次容量分页、静态单元格独立页池、整页 `retire` 与 8 页热缓存 |
| [`crates/engine-world/src/ecs/changes.rs`](../../crates/engine-world/src/ecs/changes.rs) | `ComponentTicks`、`Changes`、`query_changed`、`removed_since`、`has_removed_since` | 增量脏过滤与原子刻溢出的 4096 槽移除历史 |
| [`crates/engine-world/src/ecs/schedule/query.rs`](../../crates/engine-world/src/ecs/schedule/query.rs) | `QueryBuilder`、`Access`、`PageView<'a>` | 任意元数组件/资源/稀疏集声明与零别名列切片借用 |
| [`crates/engine-world/src/ecs/schedule/execute.rs`](../../crates/engine-world/src/ecs/schedule/execute.rs) | `Schedule::run_parallel`、`run_wave` | 波次并行分发（$\ge 256$ 行阈值）、页级竞争位掩码与有序命令提交 |
| [`crates/engine-world/src/streaming/view.rs`](../../crates/engine-world/src/streaming/view.rs) | `StreamView`、`StreamPlan`、`MultiViewStreamPlan`、`ViewCoverage` | 视锥投影极点连续展宽、保守 AABB 对齐上界、多源权重与时间滞留 |
| [`crates/engine-world/src/streaming/index.rs`](../../crates/engine-world/src/streaming/index.rs) | `StreamIndex`、`Transition::new` | 排序坐标稀疏窗口检索与分级优先级/加权有效距离计算 |
| [`crates/engine-world/src/lh_grid.rs`](../../crates/engine-world/src/lh_grid.rs) | `LooseHierarchicalGrid<T>`、`LhGridConfig`、`LhCellId` | $S_\ell = S_0 2^\ell$ 幂次层级与松散外伸容忍自动提升 |
| [`crates/engine-world/src/spatial_hash.rs`](../../crates/engine-world/src/spatial_hash.rs) | `SpatialHashGrid`、`SpatialGridMode`、`SpatialEntry` | 2D XZ / 3D 零分配半径遍历与排序 K 近邻查询 |
| [`crates/engine-world/src/fast_geo.rs`](../../crates/engine-world/src/fast_geo.rs) | `FastGeoPage`、`FastGeoCollider`、`FastGeoRegistry`、`FAST_GEO_SURROGATE_BIT` | 零 ECS 实体静态视觉/碰撞批次与高位隔离代理键 |
| [`crates/engine-world/src/data_layers.rs`](../../crates/engine-world/src/data_layers.rs) | `DataLayerManager`、`DataLayerId`、`DataLayerState` | `Unloaded / Loaded / Activated` 运行时世界叠加层切换 |
| [`crates/engine-world/src/lod_buckets.rs`](../../crates/engine-world/src/lod_buckets.rs) | `LodBucketScheduler`、`LodTier`、`MAX_BUCKETS_PER_LOD(250)` | 线性时间 250 桶硬数量封顶 LOD 与 $\pm 10\%$ 交错变帧率控制器 |
| [`crates/engine-world/src/state_stream.rs`](../../crates/engine-world/src/state_stream.rs) | `Pow2ChunkedStorage<T>`、`StateStream<S>`、`StateStreamConsumer<S>`、`TransformState` | 几何扩容无搬迁槽存储、CoW 快照队列、原子水位 GC 与线性/Slerp 插值 |

### 64 KiB 空间 SoA 块与 32 KiB 原型页精确内存布局

| 存储域 | 关键常量 / 偏移 | 字节布局与编译期断言 |
| --- | --- | --- |
| 64 KiB `block_soa` | `BLOCK_ENTITY_CAPACITY = 736` | `Header` (`0..64`, 64 B) $\to$ `EntityId[736]` (`64..5952`, 8 B/项) $\to$ `EntityTags[736]` (`5952..17728`, 16 B/项) $\to$ `Transform[736]` (`17728..53056`, 48 B/项) $\to$ `Bounds[736]` (`53056..64832`, 16 B/项)；全部偏移均为 64 B 缓存行对齐，总计 `64,832 <= 65,536` B |
| 32 KiB `ecs::pages` | `PAGE_BYTES = 32768`，`MAX_ROWS = 512` | 单页行容量 $C = 2^{\lfloor \log_2(\operatorname{clamp}(32768 / b_{\text{row}}, 1, 512)) \rfloor}$，其中 $b_{\text{row}} = 8 + \sum_k (\text{size}(T_k) + 16)$；每页携带 5 个 512 位 `RowMask([u64; 8])`（各 64 B）与 1 个 `AtomicU64 contention_mask` |
| `FastGeoPage::page_tag` | 32 位标签分区 | `0`: `.wcell` v3 主静态页；`0x2000_0000..=0x3FFF_FFFF`: `HiGen` PCG 覆盖层；`0x4000_0000..=0x7FFF_FFFF`: `DataLayer` 覆盖层 |

---

## 3. 核心算法原理与数学公式

### 3.1 分页原型 SoA 存储、$O(1)$ Swap-Remove 与变更刻增量脏追踪

1. **双层 $O(1)$ 间接寻址与无空洞删除**（[`registry.rs`](../../crates/engine-world/src/world/registry.rs)、[`block_soa.rs`](../../crates/engine-world/src/block_soa.rs)、[`archetype.rs`](../../crates/engine-world/src/ecs/archetype.rs)）：
   每个实体在 `EntityRegistry::locations[id.index]` 拥有唯一的 `EntityLocation`，同时记录两套互相独立的位置坐标：
   - 空间位置：`(chunk_coord, block_id, row_index)`；
   - 组件原型位置：`(table, page, table_row)`。

   删除实体或迁移区块时，在目标 64 KiB 块或 32 KiB 页内执行 $O(1)$ `swap_remove`：将尾部行 $n-1$ 覆盖写入待删槽位 $r$，并同步修补尾部实体在 `EntityRegistry` 中对应的 `row_index` 或 `table_row`。因为空间列与 ECS 可选列分离，跨区块迁移只需搬移 88 字节空间行，不触动任何 ECS 原型页，复杂度严格 $O(1)$。

2. **分层变更刻（`ChangeTick`）增量过滤与 `has_removed_since`**（[`changes.rs`](../../crates/engine-world/src/ecs/changes.rs)、[`archetype.rs`](../../crates/engine-world/src/ecs/archetype.rs)）：
   每次结构变更或可变借用递增全局单调刻 $t \in \mathbb{N}$。每个原型列 `Packed` 同时维护逐行时间戳 `(added, changed)`、列最后写入刻 `last` 以及 512 位快速脏掩码 `dirty: RowMask`（窗口基准 `since`）。当 $t - \text{since} > 512$ 时自动滚动重置掩码；查询 `query_changed<T>(cursor)` 采用四级短路拒绝：

$$
\underbrace{\text{written}[T] > c \;\lor\; \text{table.entered} > c}_{\text{原型表级拒绝}}
\;\longrightarrow\;
\underbrace{\text{col.last} > c}_{\text{页级拒绝}}
\;\longrightarrow\;
\underbrace{\text{dirty.indices}(n,\; c < \text{col.since})}_{\text{64位位扫描跳过未脏行}}
\;\longrightarrow\;
\underbrace{\text{ticks}[i].\text{changed} > c}_{\text{行级精确裁决}}
$$

   对于组件移除，按组件类型维护容量上限 $L = 4096$ 的单调环形日志 `VecDeque<(tick, EntityId)>` 与丢弃水位 `lost_through`。若整页卸载导致同一刻内超出 $L$，则清空日志并令 `lost_through = tick`，确保不会返回残缺的半刻增量。下游系统可在 $O(1)$ 时间内调用 `World::has_removed_since<T>(cursor)` 判定是否发生移除或溢出：

$$
\operatorname{has\_removed\_since}_T(c) \iff \bigl(c < \text{lost\_through}_T\bigr) \;\lor\; \bigl(\exists (t_{\text{back}}, \_) \in \text{entries}_T,\; t_{\text{back}} > c\bigr)
$$

   需要精确列表时调用 `removed_since<T>(c)`：若 $c < \text{lost\_through}_T$ 返回 `None` 触发全量重建，否则在 $O(\log |\text{entries}|)$ 内二分定位首个 $t > c$ 的切片。

### 3.2 World Partition 单元坐标、迟滞四态机与多视图视锥加权优先级

1. **双精度 LWC 单元坐标与相对变换**（[`streaming.rs`](../../crates/engine-world/src/streaming.rs)、[`world.rs`](../../crates/engine-world/src/world.rs)）：
   设块宽 $S = \text{chunk\_size\_m}$（默认 $128\text{ m}$），世界双精度坐标 $\mathbf{p} \in \mathbb{R}^3$ 映射到空间单元坐标及块内局部坐标：

$$
\mathbf{c}(\mathbf{p}) = \left(\left\lfloor \frac{p_x}{S} \right\rfloor,\; 0,\; \left\lfloor \frac{p_z}{S} \right\rfloor\right), \qquad \mathbf{o}(\mathbf{c}) = (c_x S,\; 0,\; c_z S), \qquad \mathbf{p}_{\text{local}} = \operatorname{f32}\bigl(\mathbf{p} - \mathbf{o}(\mathbf{c})\bigr)
$$

   可移动实体越过边界时仅当局部坐标超出带迟滞缓冲区 $[-h_{\text{mig}},\, S + h_{\text{mig}})$（默认 $h_{\text{mig}} = 1.0\text{ m}$）才生成 `MigrationRequest`，彻底消除在区块接缝处往返震荡。

2. **四态迟滞环与独立四域激活**（[`activation.rs`](../../crates/engine-world/src/streaming/activation.rs)、[`view.rs`](../../crates/engine-world/src/streaming/view.rs)）：
   每个模拟域 $d \in \{\text{Physics}, \text{Animation}, \text{Mover}, \text{Ai}\}$ 拥有独立的进入/退出迟滞半径 $(r_{\text{enter}, d}, r_{\text{exit}, d})$（其中 Mover 使用到单元边缘的最短距离以保留角色脚下相邻格的静态碰撞，其余域使用到单元中心距离）：

$$
a_d' = \begin{cases}
d_{\text{sim}}^2 \le r_{\text{exit}, d}^2, & a_d = \text{true} \\
d_{\text{sim}}^2 \le r_{\text{enter}, d}^2, & a_d = \text{false}
\end{cases}
$$

   只要任一模拟域活跃（$\bigvee_d a_d'$），单元目标即为 `ActiveSim`；否则依据视觉源（含预测位置 `predicted`）到单元 AABB 的最短距离 $d_{\text{edge}}$ 与环迟滞 $h_{\text{ring}}$（默认 $28\text{ m}$）及前向视锥增益 $g \in [0, 1]$ 判定：

$$
R_{\text{detail}} = R_{\text{prefetch}} + h_{\text{ring}}\cdot\mathbb{I}[\text{cur} \ge \text{LoadedDormant}] + \Delta_{\text{detail}}\cdot g
$$

$$
R_{\text{proxy}} = \min\!\Bigl(R_{\text{proxy,eff}} + h_{\text{ring}}\cdot\mathbb{I}[\text{cur} \ge \text{ProxyOnly}] + \Delta_{\text{proxy}}\cdot g,\; R_{\max} + h_{\text{ring}}\cdot\mathbb{I}[\text{cur} \ge \text{ProxyOnly}]\Bigr)
$$

   若启用了高空视界扩展（`ElevatedHorizon`），有效代理半径按相机高度线性抬升：

$$
R_{\text{proxy,eff}} = \min\!\Bigl(R_{\text{proxy,base}} + \max(y_{\max} - y_{\text{start}}, 0)\cdot k_{\text{elev}},\; R_{\text{elev,max}}\Bigr)
$$

3. **视锥投影增益、极点连续展宽与多源加权优先级**（[`view.rs`](../../crates/engine-world/src/streaming/view.rs)、[`index.rs`](../../crates/engine-world/src/streaming/index.rs)）：
   对视线单位向量 $\hat{\mathbf{d}}$、垂直视场 $\text{fov}_y$ 与宽高比 $\text{aspect}$，设 $t_v = \tan(\text{fov}_y/2)$、水平投影长度 $\text{front} = \|\hat{\mathbf{d}}_{xz}\| - |\hat{d}_y|\,t_v$，水平等效半角 $\theta_{\text{half}} = \operatorname{atan2}(t_v\cdot\text{aspect},\; \max(\text{front}, 0))$。俯仰趋近垂直极点时，通过三次平滑步 $\text{omni} = 1 - \operatorname{smoothstep}(6\cdot\text{front})$ 平滑展宽至全向，消除俯视时极点跳变。对中心偏移 $\boldsymbol{\Delta}$、半宽 $\mathbf{h}$ 的任意单元（或宽 HLOD 父节点），取单调保守对齐上界：

$$
\text{dot}_{\max} = \hat{\mathbf{f}}\cdot\boldsymbol{\Delta} + |\hat{\mathbf{f}}|\cdot\mathbf{h}, \qquad
\text{align} = \begin{cases}
\dfrac{\text{dot}_{\max}}{d_{\text{edge}}}, & \text{dot}_{\max} \ge 0 \\
\dfrac{\text{dot}_{\max}}{\|\,|\boldsymbol{\Delta}| + \mathbf{h}\,\|}, & \text{dot}_{\max} < 0
\end{cases}
$$

   在 $[\cos(\theta_{\text{half}} + 45^\circ),\; \cos(\theta_{\text{half}} + 12^\circ)]$ 区间做平滑步插值并与 $\text{omni}$ 合成增益 $g \in [0, 1]$。对多视口 `MultiViewStreamPlan` 取并集 $\max_v \text{target}_v$；对附加 `StreamingSource` 按优先级字节 $p_i \in [0, 255]$ 赋予权重 $w_i = 1 - p_i / 255$。进入 `StreamQueue` 的每个转换按分级基准优先级与加权有效距离排序：

$$
\text{priority} = \text{base\_priority}(\text{cur} \to \text{des},\; g) + \lfloor 2000 \cdot w \rfloor \cdot \mathbb{I}[\text{非最高级且非卸载}]
$$

$$
d_{\text{eff}}^2 = d^2 \cdot (1 - 0.65\, g) \cdot (1.5 - 0.5\, w)
$$

   确保碰撞关键的 `ActiveSim`（`65535`）与正前向空洞填补（`57000` / `52000`）永远优先于背向预取与淘汰卸载（`1000`）。

### 3.3 松散分层网格（`LooseHierarchicalGrid`）与 2D/3D 空间哈希

1. **松散层次网格**（[`lh_grid.rs`](../../crates/engine-world/src/lh_grid.rs)）：层级 $\ell \in \{0, \dots, L_{\max}-1\}$（$L_{\max} \in [1, 12]$，默认 $6$）的单元格宽度按 2 的幂几何增长，每边附带外伸容忍 $\text{pad}_\ell = \rho S_\ell$（$\rho = \text{overhang\_ratio} \in [0, 0.5]$，默认 $\rho = 0.25$ 对应 UE 5.10 的 $1/4$ 单元外伸；取上限 $\rho = 0.5$ 时即经典 2 倍松散因子）：

$$
S_\ell = S_0 \cdot 2^\ell, \qquad W_{\text{loose}, \ell} = (1 + 2\rho) S_\ell \in [S_\ell,\; 2 S_\ell]
$$

   给定物体包围盒 $[\mathbf{b}_{\min}, \mathbf{b}_{\max}]$ 及中心 $\mathbf{c} = \frac{1}{2}(\mathbf{b}_{\min} + \mathbf{b}_{\max})$，从 $\ell = 0$ 向上寻找首个满足其松散盒完全包含物体的层级（自动将超大跨度地标提升至更粗层）：

$$
\mathbf{o}_\ell = \left\lfloor \frac{\mathbf{c}}{S_\ell} \right\rfloor S_\ell, \qquad \mathbf{b}_{\min} \ge \mathbf{o}_\ell - \rho S_\ell \;\land\; \mathbf{b}_{\max} \le \mathbf{o}_\ell + (1 + \rho) S_\ell
$$

   范围查询 `query_aabb` / `query_sphere` 仅遍历非空层级（`level_counts[l] > 0`），将查询盒向两侧各扩展 $\rho S_\ell$ 后扫描落入的整数单元，以严格 $O(1)$ 单元定位保证跨界外伸物体与高层大地标零漏检；当 `enable_vertical = true` 时同步对 $Y$ 轴分层。

2. **2D / 3D 均匀空间哈希网格**（[`spatial_hash.rs`](../../crates/engine-world/src/spatial_hash.rs)）：支持 `Grid2DXz`（$c_y = 0$）与 `Grid3D`（$c_y = \lfloor y / S \rfloor$）。通过维护全表最大物体半径 $r_{\max}$，半径查询自动将扫描窗口扩展为 $R_{\text{search}} = R + r_{\max}$，逐条目校验 $\|\mathbf{p}_j - \mathbf{p}_q\|^2 \le (R + r_j)^2$ 与位掩码 `(entry.mask & mask) != 0`；`query_nearest_k` 进一步按 `(distance ASC, EntityId::to_u64 ASC)` 确定性截断前 $K$ 个邻居。

### 3.4 `FastGeo` 零 ECS 静态页与 `DataLayer` 状态机

- **`FastGeoCollider` 无冲突代理键**（[`fast_geo.rs`](../../crates/engine-world/src/fast_geo.rs)）：为绕过 `EntityId` 分配并让物理层直接索引静态碰撞体，采用 `engine_core::splitmix64` 混合 `(coord, page_tag, index)` 并强制置位最高位 `FAST_GEO_SURROGATE_BIT = 1 << 63`：

$$
\text{surrogate\_key} = \operatorname{splitmix64}\!\Bigl((c_x \mathbin{\&} \text{0xFFFF\_FFFF}) \oplus ((c_z \mathbin{\&} \text{0xFFFF\_FFFF}) \ll 32) \oplus (c_y \cdot \gamma) \oplus ((\text{tag} \ll 32) \mid \text{idx})\Bigr) \;\Big|\; 2^{63}
$$

- **`DataLayer` 三态隔离**（[`data_layers.rs`](../../crates/engine-world/src/data_layers.rs)）：每个非零 `DataLayerId(k)` 分配专属标签 $\text{page\_tag} = \text{0x4000\_0000} \mid (k \mathbin{\&} \text{0x3FFF\_FFFF})$。进入 `Activated` 时对其携带的 `FastGeoPage` 重新加盐重算全部碰撞代理键并挂载、生成动态实体；退出 `Activated` 时精确卸载对应 `page_tag` 与实体，绝不干扰基础世界或其他活跃层。

### 3.5 250 桶硬上限 LOD 调度器与 `StateStream` 线性/Slerp 插值

1. **线性 $O(N)$ 250 桶硬上限 LOD 截断与 $\pm 10\%$ 交错变帧率**（[`lod_buckets.rs`](../../crates/engine-world/src/lod_buckets.rs)）：
   - **Pass 1（直方图分桶）**：对每个实体计算到所有视点的最小距离 $d$ 及保守视锥可见性（$\hat{\mathbf{u}}\cdot\hat{\mathbf{f}} + \min(\frac{r + \text{pad}}{d}, 1) \ge \cos\theta_{\text{fov}}$），将可见与视锥外实体分别映射入对应档位 $i \in \{0, 1, 2\}$ 的 $B = 250$ 个等宽桶 $b = \lfloor \operatorname{clamp}(\frac{d - D_i}{D_{i+1} - D_i}, 0, 1 - \epsilon) \cdot 250 \rfloor$。
   - **动态截断距离求解**：每档先累加可见桶、再累加视锥外桶；一旦累计人数超过硬上限 $M_i = \text{lod\_max\_count}[i]$，即在桶 $b$ 处收缩有效截断距离：

$$
D_{i+1}^{\text{eff}} = D_i + (D_{i+1} - D_i)\cdot\frac{b}{250}
$$

   - **Pass 2（向内迟滞提升 + 连续显著度 + 交错倒计时）**：当实体从粗档向细档提升（$i < \text{prev\_tier}$）时，必须跨过向内迟滞边界 $D_{i+1}^{\text{eff}} \cdot (1 - h_{\text{pct}}/100)$（默认收缩 $10\%$）；连续显著度定义为 $S = (3 - i) - \operatorname{clamp}(\frac{d - D_i^{\text{eff}}}{D_{i+1}^{\text{eff}} - D_i^{\text{eff}}}, 0, 1) \in [0, 3]$。每次执行更新后，利用 `splitmix64(entity, epoch)` 产生 $u \in [0, 1)$，设置下一次抖动倒计时（新实体首帧在 $[0, \Delta t_i)$ 均匀分散相位，防流式突发尖峰）：

$$
\Delta t_{\text{next}} = \max\!\Bigl(\Delta t_i \cdot \bigl(1 + (2u - 1)\,j\bigr),\; 0.001\Bigr), \qquad j = \text{tick\_jitter\_fraction} = 0.10
$$

2. **`StateStream` 几何分桶定位与关键帧插值**（[`state_stream.rs`](../../crates/engine-world/src/state_stream.rs)）：
   - **`Pow2ChunkedStorage<T>` 无搬迁寻址**：桶容量序列为 $64, 64, 128, 256, 512, \dots$（$C_0 = 64$，桶 $b \ge 1$ 容量 $64 \cdot 2^{b-1}$）。给定句柄索引 $i$，当 $i < 64$ 时位于 $(0, i)$；否则仅需一次硬件前导零指令（`leading_zeros`）即可 $O(1)$ 定位：

$$
b = W_{\text{bits}} - \operatorname{clz}\!\left(\left\lfloor \frac{i}{64} \right\rfloor\right), \qquad \text{offset} = i - 64 \cdot 2^{b-1}
$$

   - **RT 侧时间轴插值**：`StateStreamConsumer` 拉取 GT 发布的不可变 `Arc<TickSnapshot<S>>` 维护每句柄的 `(prev, curr)` 关键帧对，并通过 `rt_consumed_tick.fetch_max(tick_id, Release)` 驱动 GT 侧非阻塞回收旧快照（始终保留 $\ge 2$ 帧用于时间夹逼）。在任意显示时刻 $t_{\text{render}}$，插值系数与 `TransformState` 合成公式为：

$$
\alpha = \operatorname{clamp}\!\left(\frac{t_{\text{render}} - t_{\text{prev}}}{t_{\text{curr}} - t_{\text{prev}}},\; 0,\; 1\right)
$$

$$
\mathbf{p}(\alpha) = (1-\alpha)\mathbf{p}_a + \alpha\mathbf{p}_b \;\;(\text{f64 LWC}), \qquad
\mathbf{q}(\alpha) = \operatorname{Slerp}(\mathbf{q}_a, \mathbf{q}_b, \alpha), \qquad
\mathbf{s}(\alpha) = (1-\alpha)\mathbf{s}_a + \alpha\mathbf{s}_b
$$

---

## 4. 运行时逻辑与执行流程

### 4.1 World Partition 四态流式与增量构建状态机

```mermaid
stateDiagram-v2
    [*] --> Unloaded
    Unloaded --> ProxyOnly: "进入 proxy_radius (冷加载 shared + proxy + fast_geo)"
    Unloaded --> LoadedDormant: "进入 prefetch_radius (冷加载 shared + detail + fast_geo)"
    Unloaded --> ActiveSim: "进入 simulation 任一域 enter_m (优先级 65535)"
    ProxyOnly --> LoadedDormant: "进入 prefetch_radius (仅替换 overlay, 保留 shared/fast_geo)"
    ProxyOnly --> ActiveSim: "进入 simulation 域 (替换 detail 并按域置位 ActivityMasks)"
    LoadedDormant --> ActiveSim: "零 IO 切换: 更新 SystemActivity 掩码与 PHYSICS/UAF 标签"
    ActiveSim --> LoadedDormant: "退出全部模拟域 exit_m (保留实体休眠)"
    LoadedDormant --> ProxyOnly: "超出 prefetch + ring_hysteresis 且 Retention 到期"
    ProxyOnly --> Unloaded: "超出 proxy + ring_hysteresis (整页 retire ECS + 归还 64 KiB 块 + 卸载 FastGeo)"
    LoadedDormant --> Unloaded: "传送远距离淘汰"
    ActiveSim --> Unloaded: "传送远距离淘汰 (同步发出 exited_active_physics)"
```

### 4.2 10 阶段 ECS `Schedule` 并行波次与延迟命令提交流

```mermaid
flowchart TD
    Phases["Phase::ALL (PostPhysics -> PreStreaming -> StreamingCommit -> PreSimulation -> FixedSimulation -> PreMovement -> Animation -> LateTransform -> RenderExtraction -> EndFrame)"]
    Phases --> WaveLoop["按拓扑分层逐 Wave 执行"]
    WaveLoop --> CheckEx{"是否 Exclusive 系统?"}
    CheckEx -->|"是"| RunEx["主线程独占调用 FnMut(&mut World, SystemContext, &mut Commands)"]
    CheckEx -->|"否"| Borrow["run_wave(): 对匹配原型页执行列级不相交借用 (&dyn Column / &mut dyn Column) + 绑定 Resources / SparseSets"]
    Borrow --> ParCheck{"存在 WorkerPool 且 batches > 1 且 total_rows >= 256 ?"}
    ParCheck -->|"是"| ParExec["WorkerPool::count_chunks_mut 并行执行 PageView 内核 (更新页 contention_mask)"]
    ParCheck -->|"否"| SeqExec["当前线程顺序执行 PageView 内核"]
    ParExec --> MergeCmd["按原始系统/页顺序合并各任务 Commands 缓冲"]
    SeqExec --> MergeCmd
    RunEx --> NextWave["下一 Wave"]
    MergeCmd --> NextWave
    NextWave --> Barrier["Phase 结束屏障: 按序执行 Commands::apply(world)"]
```

### 4.3 异步区块流式与分帧构建管线

- **IO 阶段（后台 `IoPool`）**：`StreamQueue` 复用共享 `IoPool` 的 `"WorldCell"` 车道（并发上限 `MAX_PENDING = 32`，预留上限 512 MiB），动态支持高优抢占低优未请求条目及 `ticket.promote(priority)`。
- **分帧装配阶段（GT `Build::step`）**：将解码后的 `CellRows` 按 `max_spawns_per_frame`（默认 2048）与 `commit_budget_ms`（默认 1.5 ms，每 32 行检时）分帧写入保留槽位与独立暂存组件表；未发布前对所有外部查询完全不可见，若需求反转调用 `Build::cancel` 零泄漏撤销；全部装填完成后在单帧原子发布并替换旧覆盖层。
- **慢流式碰撞保护**：当 `ActiveSim` 目标单元在 `block_ratio * active_radius`（默认 $25\%$）内尚未就绪时，`slow_streaming_state` 置为 `Blocking`；若启用 `block_on_collision_miss`（`SlowStreamingPolicy::strict()`），同步冲刷完该碰撞关键单元后才返回，杜绝角色穿地。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 上游输入与下游消费者

- **上游依赖**：仅依赖 `engine-core`（`EntityId`、`EntityTags`、`Transform`、`AssetId`、`BlockId`、`WorldMemoryArena`、`splitmix64`、`system_graph`、`time`）与 `engine-jobs`（`WorkerPool`、`IoPool`/`IoLane`/`IoTicket`/`IoContext`）；外部库为 `anyhow`、`bytemuck`、`crc32fast`、`glam`、`postcard`、`serde`、`serde_json`。
- **下游消费矩阵**：
  - `engine-render-core`：遍历 `World::for_each_block`、读取 `block_soa` 切片与 `FastGeoRegistry`、消费 `RepresentationSelection` 及 ECS 表现组件（`MeshComponent`、`MaterialComponent`、`LightComponent` 等）构建渲染快照。
  - `engine-runtime`：驱动每帧 `World::stream_frame_view` / `migrate_dirty` / `propagate_hierarchy_transforms`，排空 `take_streaming_physics_events()`、`drain_physics_poses()` 与 `drain_fast_geo_deltas()` 同步至 `engine-physics`、`engine-mover` 与 `engine-uaf`，并驱动 10 阶段 `Schedule`。
  - `scene-afterlight`、`scene-kovir`、`citadel-studio`：注册 `ChunkBlueprint` / `.wcell` 源、配置 `StreamingConfig`、`DataLayer` 与生成场景实体。

### 线程归属与同步边界

| 子系统 | 线程归属 | 同步契约 |
| --- | --- | --- |
| `World` 写操作 / `Commands::apply` / `Build::step` | 游戏主线程（GT）独占 `&mut World` | 仅在阶段屏障与流式提交点修改结构，绝不在并行核中持有 `&mut World` |
| `Schedule` Typed 波次 | GT 借用分发 $\to$ `WorkerPool` 并行执行 | 编译期 DAG 保证同波次对同一 `(AccessDomain, TypeId)` 至多 1 个写者；命令缓冲按注册序归并 |
| `StreamQueue` 读解码 | `IoPool` 阻塞工作线程 | 仅产出值类型 `CellRows`，由 GT 轮询 `drain()` 接收 |
| `StateStream` / `StateStreamConsumer` | GT 发布 / RT 独立拉取插值 | `Arc<TickSnapshot<S>>` 不可变共享 + `rt_consumed_tick: AtomicU64 (Acquire/Release)` 非阻塞 GC |

### CI 依赖边界（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

`module_boundaries.rs` 显式对 `engine-world` 强制执行核心架构红线：
- **禁止拉入任何执行器**：`engine-world` 严禁依赖 `engine-physics`、`engine-uaf`、`engine-mover` 或 `engine-render-core`（报错提示 `"world storage should not pull in executors"`）。
- **禁止依赖场景层**：严禁依赖任何 `scene-*`。
- 所有与物理、渲染的联动必须通过值语义事件通道（`take_streaming_physics_events`、`drain_physics_poses`、`drain_fast_geo_deltas`）与纯数据句柄（`AssetId`、`EntityId`、`surrogate_key`）由 `engine-runtime` 在上层编排。

---

## 6. 验证命令与测试覆盖

### 验证命令

```powershell
# 运行 engine-world 全部单元测试（涵盖 ECS、变更刻、稀疏集、调度器、World Partition、LHGrid、FastGeo、DataLayers、LOD 桶与 StateStream）
cargo test -p engine-world

# 运行 World Partition 分区基准示例
cargo run -p engine-world --example partition_bench

# 验证 CI 依赖边界（确保 engine-world 未引入任何执行器）
cargo test -p engine-runtime --test module_boundaries
```

### 单元测试覆盖清单

| 测试模块 | 代表性测试用例 | 验证目标 |
| --- | --- | --- |
| [`ecs.rs`](../../crates/engine-world/src/ecs.rs) | `bundle_locations_and_change_cursors_survive_moves`、`multi_component_parallel_queries_filters_sparse_and_page_fragments`、`sparse_storage_never_migrates_archetypes_and_cleans_up_on_despawn_and_unload`、`unloading_pages_drops_values_and_preserves_neighbors_and_dynamic_addresses` | 分页原型、多组件并行查询 + `without` + `ChunkFragment` + 稀疏集零迁移 + 卸载整页释放与热页复用 |
| [`ecs/changes.rs`](../../crates/engine-world/src/ecs/changes.rs) | `removal_pages_keep_whole_deltas_after_overflow` | 4096 槽移除日志原子刻溢出处理、`removed_since` 重建信号与 $O(1)$ `has_removed_since` |
| [`ecs/archetype.rs`](../../crates/engine-world/src/ecs/archetype.rs) | `wide_pages_share_one_directory_and_preserve_columns_across_transitions` | 18 列宽原型共享 `Arc<[TypeId]>` 目录及增删列保持数据一致 |
| [`streaming.rs`](../../crates/engine-world/src/streaming.rs) | `altitude_expands_only_proxy_demand_and_preserves_hysteresis`、`slow_streaming_guard_detects_warning_and_flushes_blocking_collision_cells`、`weighted_streaming_sources_drive_multi_anchor_residency_and_priority` | 高空代理视界扩展、慢流式碰撞同步冲刷与多锚点权重优先级 |
| [`streaming/activation.rs`](../../crates/engine-world/src/streaming/activation.rs) | `each_page_mask_survives_relocation_swap_remove_and_column_writes`、`mover_queries_keep_ground_while_dynamics_sleep_and_pose_work_continues` | 5 域页位掩码与 Mover/Physics/Animation 独立激活带 |
| [`streaming/view.rs`](../../crates/engine-world/src/streaming/view.rs) | `overhead_view_covers_all_azimuths_without_expanding_simulation`、`a_short_turn_keeps_detail_but_never_keeps_simulation_or_survives_a_cut`、`multi_view_stream_plan_takes_union_across_split_screen_cameras` | 极点连续展宽、短暂转身时间滞留、镜头切换立即失效与多视口并集 |
| [`world/tests.rs`](../../crates/engine-world/src/world/tests.rs) | `chunk_migration_and_zero_fragmentation_unload`、`four_state_streaming_transitions`、`file_streaming_is_bounded_cancellable_and_keeps_proxy_until_ready`、`hierarchy_propagates_deep_transforms_in_topological_depth_order` | 跨块迁移零碎片回收、四态转换、`.wcell` 异步取消保护与深层父子拓扑传播 |
| [`lh_grid.rs`](../../crates/engine-world/src/lh_grid.rs) | `loose_grid_tolerates_quarter_cell_overhang_and_promotes_large_landmarks`、`vertical_3d_mode_separates_multi_story_levels` | $1/4$ 单元松散外伸保留、大地标自动晋升及 3D 垂直分层隔离 |
| [`spatial_hash.rs`](../../crates/engine-world/src/spatial_hash.rs) | `spatial_hash_2d_and_3d_queries_moves_and_nearest_k` | 2D/3D 跨桶移动更新、半径查询与 K 近邻排序 |
| [`fast_geo.rs`](../../crates/engine-world/src/fast_geo.rs) | `fast_geo_streams_without_entities_or_arena_blocks_and_survives_proxy_detail_swaps` | 零实体/零 64 KiB 块静态页装卸与 Proxy $\leftrightarrow$ Detail 无抖动保持 |
| [`data_layers.rs`](../../crates/engine-world/src/data_layers.rs) | `data_layers_toggle_fast_geo_and_entities_without_touching_base_world` | `Loaded`/`Activated`/`Unloaded` 叠加层无损切换 |
| [`lod_buckets.rs`](../../crates/engine-world/src/lod_buckets.rs) | `bucket_scheduler_enforces_strict_tier_caps_and_visible_priority`、`hysteresis_prevents_boundary_oscillation_and_staggering_spreads_ticks` | 250 桶硬上限、可见优先于视锥外、10% 向内迟滞与 $\pm 10\%$ 交错变帧率 |
| [`state_stream.rs`](../../crates/engine-world/src/state_stream.rs) | `pow2_chunked_storage_grows_geometrically_and_recycles_handles`、`state_stream_cow_publication_interpolates_and_reclaims_old_ticks` | 几何分桶无搬迁扩容、`TransformState` 线性/Slerp 精确中点插值与非阻塞快照回收 |
