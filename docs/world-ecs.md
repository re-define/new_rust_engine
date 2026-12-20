# 世界存储与双域 ECS 架构（World Storage & Dual-Domain ECS）

> **关联模块文档**：[`engine-core`](./modules/engine-core.md) · [`engine-world`](./modules/engine-world.md) · [`engine-jobs`](./modules/engine-jobs.md) · [`engine-runtime`](./modules/engine-runtime.md)  
> **关联专题文档**：[开放世界流式分区](./streaming.md) · [引擎时钟与因果时间戳](./engine-time.md) · [内存布局与对齐](./memory-layout.md)

---

## 1. 模块角色与架构定位

在 `NewRustEngine` 的五层引擎架构中，世界存储层由 [`crates/engine-world/`](../crates/engine-world/) 承担，构筑于基础原语层 [`crates/engine-core/`](../crates/engine-core/) 与并发作业层 [`crates/engine-jobs/`](../crates/engine-jobs/) 之上。它不持有任何物理求解器、动画求值器或 Vulkan 渲染资源，专门负责**高密度开放世界实体的无碎片存储、增量变更追踪、多核列级并行调度、多尺度空间查询，以及游戏线程到渲染线程（GT $\to$ RT）的状态流契约**。

传统单一原型（Archetype）ECS 在大型流式开放世界中面临三大结构性冲突：
1. **跨区块迁移引发全列搬迁**：若空间变换与可选业务组件共处同一原型表，实体越过 $128\text{ m}$ 区块边界时被迫连带搬移数十个组件列；
2. **瞬态状态标签触发原型碎片化**：为实体频繁挂载/卸载 `Burning`、`Selected`、`Alerted` 等瞬态标记会造成大量原型跃迁与表碎片；
3. **海量静态道具挤爆实体表**：上十万块岩石、灌木与建筑构件若逐一分配 `EntityId` 与原型行，将在流式装卸与渲染提取中付出不成比例的间接寻址成本。

`engine-world` 通过**三轨解耦存储架构**彻底化解上述冲突：
- **空间存储域（64 KiB `block_soa`）**：所有实体的高频空间四列（`EntityId`、`EntityTags`、`Transform`、`bounds`）驻留在 `WorldMemoryArena` 预分配的 64 KiB 缓存行对齐 SoA 块中，跨区块迁移仅搬移 88 字节空间行；
- **组件存储域（32 KiB 分页 `Archetype` + 零迁移 `SparseSet`）**：持久/结构化可选组件按签名存放在 32 KiB 幂次分页原型表中，瞬态组件/标签存放在零迁移 `SparseSet<T>` 中，两者均不受空间跨块迁移影响；
- **零实体静态通道（`FastGeo`）与动态内容层（`DataLayers`）**：静态视觉与静态碰撞体以不可变 `Arc<FastGeoPage>` 批次直接装卸，零 `EntityId`、零 64 KiB 块消耗。

---

## 2. 核心文件布局与源码索引

| 子系统 | 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- | :--- |
| **底层内存池与句柄** | [`crates/engine-core/src/arena.rs`](../crates/engine-core/src/arena.rs) | `WorldMemoryArena`、`BlockHeader`、`BlockId`、`CHUNK_BLOCK_BYTES` | 一次性预分配连续 64 KiB 块池（64 B 对齐）、$O(1)$ 整块回收与脏版本号递进 |
| **代际句柄与标签** | [`crates/engine-core/src/handles.rs`](../crates/engine-core/src/handles.rs)、[`crates/engine-core/src/tags.rs`](../crates/engine-core/src/tags.rs) | `EntityId`、`Transform`、`EntityTags(u128)`、`TagRegistry` | 64 位代际句柄、48 B 紧凑变换、40 位内建 + 88 位动态注册标签 |
| **空间 SoA 块** | [`crates/engine-world/src/block_soa.rs`](../crates/engine-world/src/block_soa.rs) | `BLOCK_ENTITY_CAPACITY(736)`、`EntityRowData`、`push_row`、`swap_remove_row` | 64 KiB 块内 64 B 缓存行对齐 4 列读写与无空洞尾交换删除 |
| **代际间接表与空间迁移** | [`crates/engine-world/src/world/registry.rs`](../crates/engine-world/src/world/registry.rs)、[`crates/engine-world/src/world/spatial.rs`](../crates/engine-world/src/world/spatial.rs) | `EntityRegistry`、`EntityLocation`、`SpatialStore`、`collect_migrations`、`migrate_dirty` | 双域 $O(1)$ 寻址、隐藏槽位预留（`reserve`）与延迟迟滞跨块迁移 |
| **分页原型 ECS** | [`crates/engine-world/src/ecs/pages.rs`](../crates/engine-world/src/ecs/pages.rs)、[`crates/engine-world/src/ecs/archetype.rs`](../crates/engine-world/src/ecs/archetype.rs)、[`crates/engine-world/src/ecs/bundle.rs`](../crates/engine-world/src/ecs/bundle.rs) | `Archetype`、`Table`、`Packed`、`Columns`、`RowMask`、`ActivityMasks`、`Bundle` | 32 KiB 幂次分页、静态单元格独立页池、整页 `retire` 与 8 页热缓存 |
| **变更刻与移除日志** | [`crates/engine-world/src/ecs/changes.rs`](../crates/engine-world/src/ecs/changes.rs) | `ComponentTicks`、`Changes`、`query_changed`、`query_added`、`removed_since`、`has_removed_since` | 四级短路脏过滤与 4096 槽原子刻溢出安全移除日志 |
| **零迁移稀疏集** | [`crates/engine-world/src/ecs/sparse.rs`](../crates/engine-world/src/ecs/sparse.rs) | `SparseSet<T>`、`SparseStorage`、`insert_sparse`、`query_sparse` | 代际校验稠密稀疏集与每实体 `attached_counts` $O(1)$ 销毁快路径 |
| **10 阶段 DAG 调度器** | [`crates/engine-world/src/ecs/schedule.rs`](../crates/engine-world/src/ecs/schedule.rs)、[`query.rs`](../crates/engine-world/src/ecs/schedule/query.rs)、[`execute.rs`](../crates/engine-world/src/ecs/schedule/execute.rs) | `Phase`（10 阶段）、`Schedule`、`QueryBuilder`、`PageView`、`run_parallel` | 读写冒险自动推导、列级不相交借用、`WorkerPool` 波次并发与保序 `Commands` |
| **零实体静态几何与数据层** | [`crates/engine-world/src/fast_geo.rs`](../crates/engine-world/src/fast_geo.rs)、[`crates/engine-world/src/data_layers.rs`](../crates/engine-world/src/data_layers.rs) | `FastGeoPage`、`FastGeoCollider`、`FastGeoRegistry`、`DataLayerManager`、`DataLayerState` | 高位隔离碰撞代理键（`1 << 63`）与 `Unloaded/Loaded/Activated` 运行时叠加层 |
| **层次场景图与空间索引** | [`crates/engine-world/src/scene_graph.rs`](../crates/engine-world/src/scene_graph.rs)、[`lh_grid.rs`](../crates/engine-world/src/lh_grid.rs)、[`spatial_hash.rs`](../crates/engine-world/src/spatial_hash.rs) | `SceneGraph`、`LocalTransform`、`LooseHierarchicalGrid<T>`、`SpatialHashGrid` | $O(1)$ 双向兄弟链拓扑深度传播、$1/4$ 外伸松散层次网格与 2D/3D 空间哈希 |
| **群体 LOD 桶与 CoW 状态流** | [`crates/engine-world/src/lod_buckets.rs`](../crates/engine-world/src/lod_buckets.rs)、[`crates/engine-world/src/state_stream.rs`](../crates/engine-world/src/state_stream.rs) | `LodBucketScheduler`、`Pow2ChunkedStorage<T>`、`StateStream<S>`、`StateStreamConsumer<S>` | $O(N)$ 250 桶硬上限 LOD + $\pm 10\%$ 交错变帧率；无搬迁分桶与 GT $\to$ RT 插值流 |

---

## 3. 核心算法原理与数学推导

### 3.1 双域 $O(1)$ 寻址、64 KiB `block_soa` 与 32 KiB 分页 `Archetype`

每个存活实体由 64 位代际句柄 `EntityId { index: u32, generation: u32 }` 唯一标识（[`handles.rs`](../crates/engine-core/src/handles.rs)），在 `EntityRegistry::locations[id.index]` 中维护独立的双域坐标（[`registry.rs`](../crates/engine-world/src/world/registry.rs)）：

$$
\mathrm{Loc}(e) = \Bigl(\underbrace{\text{chunk\_coord},\; \text{block\_id},\; \text{row\_index}}_{\text{64 KiB 空间 SoA 块坐标}},\;\; \underbrace{\text{table},\; \text{page},\; \text{table\_row}}_{\text{32 KiB 原型页坐标}},\;\; \text{activity}\Bigr)
$$

#### 1. 64 KiB 空间 SoA 块（[`block_soa.rs`](../crates/engine-world/src/block_soa.rs)）
每个块严格占用 $65{,}536\text{ B}$，基址与所有 4 个内部列偏移均按 64 字节 CPU 缓存行对齐，单块容量由编译期静态断言锁定为 $N_{\text{blk}} = \texttt{BLOCK\_ENTITY\_CAPACITY} = 736$：

$$
\begin{aligned}
\text{OFF\_IDS} &= 64, & \text{大小} &= 736 \times 8 = 5{,}888\text{ B} \\
\text{OFF\_TAGS} &= 5{,}952, & \text{大小} &= 736 \times 16 = 11{,}776\text{ B} \\
\text{OFF\_TRANSFORMS} &= 17{,}728, & \text{大小} &= 736 \times 48 = 35{,}328\text{ B} \\
\text{OFF\_BOUNDS} &= 53{,}056, & \text{大小} &= 736 \times 16 = 11{,}776\text{ B}
\end{aligned}
$$

总计使用 $64{,}832\text{ B} \le 65{,}536\text{ B}$（填充率 $98.93\%$，尾部保留 $704\text{ B}$）。可移动实体仅当块内局部坐标越出迟滞边界 $[-h_{\text{mig}},\, S + h_{\text{mig}})$（默认 $S = 128\text{ m},\; h_{\text{mig}} = 1.0\text{ m}$）时触发 `MigrationRequest`：在旧块与新块间利用 `WorldMemoryArena::block_bytes_pair_mut` 零分配搬移单行 $88\text{ B}$ 数据，并对旧块尾部执行 $O(1)$ `swap_remove_row`；**全程不触碰任何 ECS 原型页，且 `EntityId` 与 `(table, page, table_row)` 保持 100% 不变**。

#### 2. 32 KiB 幂次分页原型表（[`ecs/pages.rs`](../crates/engine-world/src/ecs/pages.rs)）
为避免静态流式单元卸载时逐行触发昂贵的原型 `swap_remove`，`Archetype` 将属于同一组件签名（`Arc<[TypeId]>`）的实体进一步按归属隔离为**静态单元专属页池（`cells: HashMap<IVec3, Owner>`）**与**动态实体共享页池（`runtime: Owner`）**。给定列布局 $\{(T_1, \dots, T_m)\}$，每行总字节开销为：

$$
b_{\text{row}} = \operatorname{sizeof}(\texttt{EntityId}) + \sum_{k=1}^{m} \bigl(\operatorname{sizeof}(T_k) + \operatorname{sizeof}(\texttt{ComponentTicks})\bigr) = 8 + \sum_{k=1}^{m}\bigl(\operatorname{sizeof}(T_k) + 16\bigr)
$$

单页容量取不超过 `PAGE_BYTES = 32768` 且不超过 `MAX_ROWS = 512` 的最大 2 的幂：

$$
C_{\text{page}} = 2^{\left\lfloor \log_2 \operatorname{clamp}\!\left(\lfloor 32768 / b_{\text{row}} \rfloor,\; 1,\; 512\right) \right\rfloor}
$$

- **懒惰首页与整页卸载**：稀疏单元格的第一个页初始保留容量 `reserve = 0`（避免只有 1 个实体的冷单元预分配 32 KiB），从第二页起一次性 `with_capacity(C_page)`。卸载空间区块时，`Archetype::retire(cell)` 无需逐行交换，直接整页批量登记移除日志并回收页槽（每原型保留最多 `KEEP_EMPTY = 8` 张热页缓冲避免反复向 OS 申请/释放堆内存）。
- **5 域 512 位行掩码（`ActivityMasks`）**：每张页内嵌 `[RowMask; 5]`，其中每个 `RowMask([u64; 8])` 精确覆盖最多 512 行（各占 64 B），分别编码 `SimulationDomain::{Any, Physics, Animation, Mover, Ai}` 的活跃行位图，通过 CPU `trailing_zeros` 与 `bits &= bits - 1` 实现 $O(\text{popcount})$ 稀疏活跃行迭代。

### 3.2 `ChangeTick` 四级短路增量过滤与 `has_removed_since`

全局 `Changes` 维护单调递增刻 $t \in \mathbb{N}$。每列 `Packed` 记录逐行 `ComponentTicks { added, changed }`、列最近写入刻 `last`，以及带窗口基准 `since` 的 512 位快速脏掩码 `dirty: RowMask`。当 $t - \text{since} > 512$ 时自动滚动清空 `dirty` 并令 $\text{since} \leftarrow t - 1$。调用 `World::query_changed<T>(c)` 时按四级层次短路拒绝（[`ecs/changes.rs`](../crates/engine-world/src/ecs/changes.rs)）：

$$
\underbrace{\bigl(\text{written}[T] > c \;\lor\; \text{table.entered} > c\bigr)}_{\text{L1: 原型表级短路}}
\;\longrightarrow\;
\underbrace{\bigl(\text{col.last} > c\bigr)}_{\text{L2: 32 KiB 页级短路}}
\;\longrightarrow\;
\underbrace{\text{dirty.indices}\bigl(n,\; c < \text{col.since}\bigr)}_{\text{L3: 64 位位扫描跳过未脏行}}
\;\longrightarrow\;
\underbrace{\bigl(\text{ticks}[i].\text{changed} > c\bigr)}_{\text{L4: 行级精确裁决}}
$$

对于移除追踪，每种组件类型 $T$ 维护容量上限 $L = 4096$ 的单调环形队列 `entries: VecDeque<(u64, EntityId)>` 与丢失水位 `lost_through: u64`。由于整页卸载在同一刻 $t$ 批量注入大量实体，若新增批次导致超出 $L$ 且溢出处恰好落在当前刻 $t$（或单批 $> L$），`remove_batch` 严禁截断半刻数据，而是原子清空队列并置 $\text{lost\_through} \leftarrow t$，随后在下一刻 $t+1$ 恢复精确增量：

$$
\operatorname{has\_removed\_since}_T(c) \iff \bigl(c < \text{lost\_through}_T\bigr) \;\lor\; \bigl(\exists\,(t_{\text{back}}, \_) \in \text{entries}_T,\; t_{\text{back}} > c\bigr)
$$

- `World::has_removed_since<T>(c)` 复杂度严格 $O(1)$，供物理/动画缓存快速判定是否需要检查移除；
- `World::removed_since<T>(c)` 在 $c < \text{lost\_through}_T$ 时返回 `None` 显式要求观察者全量重建，否则经二分 `partition_point(|&(t, _)| t <= c)` 在 $O(\log |\text{entries}| + k)$ 内产出精确移除切片。

### 3.3 零迁移 `SparseSet<T>` 与 $O(1)$ 销毁快路径

[`ecs/sparse.rs`](../crates/engine-world/src/ecs/sparse.rs) 实现基于代际校验的稠密稀疏集 `SparseSet<T>`：
- `sparse: Vec<u32>` 以 `id.index` 为下标存储稠密槽位（空槽哨兵 `EMPTY_SLOT = u32::MAX`）；
- `ids: Vec<EntityId>` 与 `values: Vec<T>` 紧密并行排列，读写前核对 `self.ids[dense] == id` 防陈旧代际碰撞；
- 删除采用 `swap_remove` 并回修尾部实体的 `sparse[moved.index] = dense`，保持 $O(1)$ 插入/删除/查找与顺序缓存遍历，**绝不触发实体在 `Archetype` 或 64 KiB 块间的任何搬迁**。
- `SparseStorage` 额外维护 `attached_counts: Vec<u16>`；当普通无稀疏组件实体被销毁或卸载时，`clear_entity(id)` 仅需检查 `attached_counts[id.index] == 0` 即可 $O(1)$ 返回，避免遍历全部稀疏集哈希表。

### 3.4 10 阶段 `Schedule` 读写冒险推导与波次并行

[`ecs/schedule.rs`](../crates/engine-world/src/ecs/schedule.rs) 将帧内 ECS 系统划分为严格有序的 10 个阶段（`Phase::ALL`），并为每个阶段赋予默认行过滤域：

| 序号 | `Phase` 阶段 | 默认行过滤域（`PhaseDefault`） | 典型职责 |
| :---: | :--- | :--- | :--- |
| 0 | `PostPhysics` | 全部驻留行（`Resident`） | 消费异步物理结果、冲量与接触反馈 |
| 1 | `PreStreaming` | `Resident` | 更新流式锚点与数据层请求 |
| 2 | `StreamingCommit` | `Resident` | 新装入实体的初始化钩子 |
| 3 | `PreSimulation` | `SimulationDomain::Any` | 活动域 AI 感知与策略决策 |
| 4 | `FixedSimulation` | `SimulationDomain::Any` | 按 `StepPlan` 推进的固定步长游戏逻辑 |
| 5 | `PreMovement` | `SimulationDomain::Mover` | 写入角色移动意图（同步碰撞编辑已可见） |
| 6 | `Animation` | `SimulationDomain::Animation` | 更新动画图参数与脉冲信号 |
| 7 | `LateTransform` | `Resident` | 跟随相机、挂点修正与晚变换写回 |
| 8 | `RenderExtraction` | `Resident` | 表现层状态整理与快照提取前准备 |
| 9 | `EndFrame` | `Resident` | 瞬态事件清理与帧尾统计 |

编译期 `Schedule::compile` 复用 `engine_core::system_graph::{Dependencies, AccessHistory}`：
1. **显式与排他围栏边**：检查跨阶段依赖非法性；同一阶段内，`Exclusive` 全世界系统作为读写围栏串行化前后所有系统；
2. **三类数据冒险自动定向**：对每个 `Typed` 系统的 `(phase, AccessDomain::{Component, Resource, Sparse}, TypeId, is_write)` 依次注入 RAW（写后读）、WAW（写后写）、WAR（读后写）依赖边，允许多个只读系统与作用于**同一原型页不同组件列**的系统并行重叠；
3. **最长路径并行波次（Leveling）**：经 Kahn 拓扑排序（成环时精确报告最小环名称链）后，计算 $L(v) = \max_{u \to v}(L(u) + 1)$ 生成每个阶段的并行 `Waves`；
4. **波次执行与页级竞争追踪（[`execute.rs`](../crates/engine-world/src/ecs/schedule/execute.rs)）**：波次推进一次 `ChangeTick`，在每个匹配页上执行列级不相交借用（`&dyn Column` / `&mut dyn Column`）封装为 `PageView<'a>`。仅当存在 `WorkerPool` 且批次数 $> 1$ 且总行数 $\ge 256$ 时，以粒度 $g = \max(\lceil \text{count} / (4 W) \rceil, 1)$ 派发至 `WorkerPool::count_chunks_mut` 并通过每页原子 `contention_mask: AtomicU64` 记录并发槽位掩码；执行完毕后**严格按原始系统与页顺序**合并各自 `Commands`，在阶段末尾屏障统一 `Commands::apply(world)`，保证跨核数完全确定性。

### 3.5 `FastGeo` 零 ECS 通道与 `DataLayers` 标签命名空间

- **确定性无冲突代理键（[`fast_geo.rs`](../crates/engine-world/src/fast_geo.rs)）**：`FastGeoPage` 以 `Arc` 形式挂载静态视觉实例（`FastGeoInstance`）与静态碰撞体（`FastGeoCollider`），不分配 `EntityId` 与 64 KiB 块。碰撞体键通过 `splitmix64` 混合 `(coord, page_tag, index)` 并强制置位最高位 `FAST_GEO_SURROGATE_BIT = 1 << 63`，与常规 `EntityId` 索引空间严格不相交：

$$
\text{surrogate\_key} = \operatorname{splitmix64}\!\Bigl((c_x \mathbin{\&} \text{0xFFFF\_FFFF}) \oplus ((c_z \mathbin{\&} \text{0xFFFF\_FFFF}) \ll 32) \oplus (c_y \cdot \gamma) \oplus ((\text{tag} \ll 32) \mid \text{idx})\Bigr) \;\Big|\; 2^{63}
$$

  其中 $\gamma = \text{0x9e37\_79b9\_7f4a\_7c15}$。
- **32 位 `page_tag` 分区与 `DataLayerManager`（[`data_layers.rs`](../crates/engine-world/src/data_layers.rs)）**：
  - `page_tag = 0`：`.wcell` v3 区块主静态页；
  - `page_tag ∈ [0x2000_0000, 0x3FFF_FFFF]`：`engine-procgen` `HiGen` 多尺度程序化覆盖层；
  - `page_tag ∈ [0x4000_0000, 0x7FFF_FFFF]`：`DataLayer` 运行时内容层（$\text{tag} = \text{0x4000\_0000} \mid (k \mathbin{\&} \text{0x3FFF\_FFFF})$）。
  
  `DataLayerManager` 驱动 `Unloaded` $\leftrightarrow$ `Loaded` $\leftrightarrow$ `Activated` 三态切换：激活时重算带专属 `page_tag` 的 `FastGeoPage` 代理键并挂载、生成动态实体；反激活时精准摘除对应标签与实体，对基础世界与其他叠加层零干扰。

### 3.6 双空间索引：`LooseHierarchicalGrid` 与 `SpatialHashGrid`

1. **松散层次网格（[`lh_grid.rs`](../crates/engine-world/src/lh_grid.rs)）**：层级 $\ell \in \{0, \dots, L_{\max}-1\}$（$L_{\max} \in [1, 12]$，默认 $6$；$S_0 = 128\text{ m}$）的单元宽度几何倍增，每侧允许松散外伸 $\rho S_\ell$（$\rho = \text{overhang\_ratio} \in [0, 0.5]$，默认 $\rho = 0.25$ 对应 $1/4$ 单元宽）：

$$
S_\ell = S_0 \cdot 2^\ell, \qquad W_{\text{loose}, \ell} = (1 + 2\rho)\,S_\ell
$$

   对包围盒 $[\mathbf{b}_{\min}, \mathbf{b}_{\max}]$ 与中心 $\mathbf{c} = \frac{1}{2}(\mathbf{b}_{\min}+\mathbf{b}_{\max})$，自 $\ell=0$ 起取首个完全容纳它的松散单元：

$$
\mathbf{o}_\ell = \left\lfloor \frac{\mathbf{c}}{S_\ell} \right\rfloor S_\ell, \qquad \mathbf{b}_{\min} \ge \mathbf{o}_\ell - \rho S_\ell \;\land\; \mathbf{b}_{\max} \le \mathbf{o}_\ell + (1 + \rho) S_\ell
$$

   范围查询仅访问 `level_counts[l] > 0` 的非空层级并将查询盒向两侧各扩展 $\rho S_\ell$，保证小跨界物体不早晋升、巨型地标自动晋升、查询零漏检；当 `enable_vertical = true` 时同步对 $Y$ 轴分层。

2. **2D XZ / 3D 均匀空间哈希网格（[`spatial_hash.rs`](../crates/engine-world/src/spatial_hash.rs)）**：支持 `SpatialGridMode::{Grid2DXz, Grid3D}`，面向 AI 感知与人群避障。内部维护全局最大半径 $r_{\max}$，半径查询自动将扫描范围扩张至 $R_{\text{scan}} = R + r_{\max}$，逐条目校验距离平方 $\|\mathbf{p}_j - \mathbf{p}_q\|^2 \le (R + r_j)^2$ 与位掩码 `(entry.mask & mask) != 0`；`query_nearest_k` 按 `(dist ASC, EntityId::to_u64 ASC)` 输出确定性 K 近邻。

### 3.7 $O(N)$ 250 桶 `LodBucketScheduler` 与 CoW `StateStream`

1. **250 桶硬上限 LOD 与 $\pm 10\%$ 交错变帧率（[`lod_buckets.rs`](../crates/engine-world/src/lod_buckets.rs)）**：
   - **Pass 1（直方图计数）**：在 $O(N)$ 内不排序，按最近视点距离 $d$ 与保守视锥判定（$\hat{\mathbf{u}}\cdot\hat{\mathbf{f}} + \min(\frac{r + h_{\text{frust}}}{d}, 1) \ge \cos\theta_{\text{fov}}$），将实体分别投入可见与视锥外 3 档 × $B = 250$ 个等宽距离桶；
   - **动态截断距离求解**：每档先扫可见桶再扫视锥外桶，当累计人数触达硬上限 $M_i = \text{lod\_max\_count}[i]$（默认 `[32, 96, 256, u32::MAX]`）时在桶 $b$ 处立即截断：

$$
D_{i+1}^{\text{eff}} = D_i + (D_{i+1} - D_i)\cdot\frac{b}{250}
$$

   - **Pass 2（向内迟滞 + 连续显著度 + 交错倒计时）**：粗档向细档晋升须越过内缩边界 $D_{i+1}^{\text{eff}}(1 - h_{\text{pct}}/100)$（默认 $h_{\text{pct}} = 10\%$）；连续显著度 $S \in [0, 3]$；每次执行更新后由 `splitmix64(entity, epoch)` 生成 $u \in [0, 1)$，刷新下一次交错倒计时（新实体首帧在 $[0, \Delta t_i)$ 均匀分散相位）：

$$
\Delta t_{\text{next}} = \max\!\Bigl(\Delta t_i \cdot \bigl(1 + (2u - 1)\,j\bigr),\; 0.001\Bigr), \qquad j = 0.10
$$

2. **无搬迁几何分桶与 GT $\to$ RT CoW 状态流（[`state_stream.rs`](../crates/engine-world/src/state_stream.rs)）**：
   - **`Pow2ChunkedStorage<T>`**：桶容量序列为 $64, 64, 128, 256, \dots$（$C_0 = 64$，桶 $b \ge 1$ 容量 $64 \cdot 2^{b-1}$），新增桶永不移动旧桶内存。给定索引 $i \ge 64$，借助单条硬件 `leading_zeros` 指令在 $O(1)$ 完成定位：

$$
b = W_{\text{bits}} - \operatorname{clz}\!\left(\left\lfloor \frac{i}{64} \right\rfloor\right), \qquad \text{offset} = i - 64 \cdot 2^{b-1}
$$

   - **不可变快照发布与非阻塞回收**：GT 每次 `end_tick()` 产出不可变 `Arc<TickSnapshot<S>>`（携带稀疏 `created`/`updated`/`destroyed` 增量与 `sim_time_s`）；RT 侧 `StateStreamConsumer<S>` 无阻塞拉取，维护每句柄 `(prev, curr)` 关键帧并以 `rt_consumed_tick.fetch_max(tick_id, Release)` 驱动 GT 非阻塞 GC（始终保留 $\ge 2$ 帧用于时间夹逼）。在任意显示时刻 $t_{\text{render}}$ 对 `TransformState` 插值：

$$
\alpha = \operatorname{clamp}\!\left(\frac{t_{\text{render}} - t_{\text{prev}}}{t_{\text{curr}} - t_{\text{prev}}},\; 0,\; 1\right)
$$

$$
\mathbf{p}(\alpha) = (1 - \alpha)\mathbf{p}_a + \alpha\mathbf{p}_b \;(\texttt{DVec3}), \qquad \mathbf{q}(\alpha) = \operatorname{Slerp}(\mathbf{q}_a, \mathbf{q}_b, \alpha), \qquad \mathbf{s}(\alpha) = (1 - \alpha)\mathbf{s}_a + \alpha\mathbf{s}_b
$$

---

## 4. 运行时执行流程与线程所有权

### 4.1 双域存储寻址与跨块零 ECS 迁移流

```mermaid
flowchart LR
    ID["EntityId (index: u32, generation: u32)"] --> Reg["EntityRegistry::locations[index] (O(1) 代际校验)"]
    Reg -->|"chunk_coord + block_id + row_index"| Spatial["64 KiB block_soa (WorldMemoryArena: IDs/Tags/Transforms/Bounds)"]
    Reg -->|"table + page + table_row"| Arch["32 KiB 分页 Archetype (静态 Cell 页池 / 动态 Runtime 页池 + 5 域 RowMask)"]
    ID -->|"id.index -> sparse[idx]"| Sparse["SparseStorage (零迁移瞬态组件与标签)"]
    Spatial -.->|"局部坐标越出 [-1m, 129m) 仅搬移 88 B 空间行"| Spatial2["目标区块 64 KiB block_soa (ECS 列与 EntityId 保持不动)"]
```

### 4.2 10 阶段 `Schedule` 并行波次与延迟命令提交

```mermaid
flowchart TD
    Start["Phase::ALL 顺序推进 (PostPhysics -> ... -> EndFrame)"] --> Wave["当前阶段按拓扑层号逐 Wave 执行"]
    Wave --> ExCheck{"是否 Exclusive 系统?"}
    ExCheck -->|"是"| RunEx["主线程独占调用 FnMut(&mut World, SystemContext, &mut Commands)"]
    ExCheck -->|"否"| Borrow["run_wave(): 推进 ChangeTick -> 匹配原型页列级不相交借用 (&dyn Column / &mut dyn Column)"]
    Borrow --> ParGate{"存在 WorkerPool 且 batches > 1 且 total_rows >= 256 ?"}
    ParGate -->|"是"| Par["WorkerPool::count_chunks_mut 并行执行 PageView (维护页 contention_mask)"]
    ParGate -->|"否"| Seq["主线程内联顺序执行 PageView"]
    Par --> Merge["按原始系统与页序合并各任务 Commands 缓冲"]
    Seq --> Merge
    RunEx --> NextWave["下一 Wave"]
    Merge --> NextWave
    NextWave --> PhaseEnd["Phase 结束屏障: 串行 Commands::apply(world)"]
```

### 4.3 线程归属与同步契约

| 组件 / 操作 | 线程归属 | 并发与同步保证 |
| :--- | :--- | :--- |
| `World` 结构变更 / `Commands::apply` / `migrate_dirty` / `propagate_hierarchy_transforms` | 游戏主线程（GT）独占 `&mut World` | 仅在阶段屏障或流式提交点修改结构，绝不在并行核中持有 `&mut World` |
| `Schedule` Typed 并行波次 | GT 借用分发 $\to$ `WorkerPool` 并行执行 | 编译期 DAG 保证同波次对同一 `(AccessDomain, TypeId)` 至多 1 个写者；页级 `AtomicU64` 追踪并发槽位；命令按注册序确定性归并 |
| `SceneGraph` 层次变换传播 | GT（`LateTransform` / `Migration` 阶段） | 按拓扑深度 `depth` 升序单遍传播，避免多次递归与循环引用（`attach` 祖先环检） |
| `StateStream` / `StateStreamConsumer` | GT 发布 / RT 拉取插值 | 不可变 `Arc<TickSnapshot<S>>` + `AtomicU64 (Acquire/Release)` 水位非阻塞 GC |

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入与下游输出矩阵

| 方向 | 对接模块 | 核心接口与数据载体 | 交互语义 |
| :--- | :--- | :--- | :--- |
| **上游输入** | [`engine-core`](./modules/engine-core.md) | `EntityId`、`EntityTags`、`Transform`、`WorldMemoryArena`、`SystemGraph`、`splitmix64` | 提供基础 POD 类型、64 KiB 块池与通用 DAG 冒险编译引擎 |
| **上游输入** | [`engine-jobs`](./modules/engine-jobs.md) | `WorkerPool`、`IoPool` / `IoLane` / `IoTicket` | 提供多核波次并发执行与后台阻塞单元格读写车道 |
| **下游消费** | [`engine-runtime`](./modules/engine-runtime.md) | `Schedule::run_phase`、`take_streaming_physics_events()`、`drain_physics_poses()`、`drain_fast_geo_deltas()`、`LodBucketScheduler` | 在 `WorldSystemGraph` 的 25 节点管线中串联 10 个 ECS 阶段，通过值语义事件通道桥接物理、移动与动画执行器 |
| **下游消费** | [`engine-render-core`](./modules/engine-render-core.md) | `World::for_each_block`、`block_soa` 列切片、`FastGeoRegistry`、`RepresentationSelection`、表现组件 | 基于 `BlockHeader.version` 与不可变 `Arc<FastGeoPage>` 实现增量快照提取 |
| **下游消费** | `scene-afterlight` / `scene-kovir` / `citadel-studio` | `ChunkBlueprint`、`DataLayerManager`、`WorldPersistenceStore`、`SceneGraph` | 场景资产安装、运行时内容层切换、存档增量读写与编辑器实体检视 |

### 5.2 CI 强制依赖边界（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）

CI 通过 `cargo metadata --no-deps --offline --locked` 对 `engine-world` 强制执行不可违背的架构隔离红线：
- **禁止拉入任何执行器**：`engine-world` 严禁依赖 `engine-physics`、`engine-uaf`、`engine-mover` 或 `engine-render-core`（断言消息：`"world storage should not pull in executors"`）；
- **禁止反向依赖场景层**：`engine-world` 严禁依赖任何 `scene-*` crate；
- 所有世界状态与物理/动画/渲染的同步必须通过纯数据句柄（`EntityId`、`AssetId`、`surrogate_key`）和显式事件队列在 `engine-runtime` 层完成装配。

---

## 6. 验证命令

```powershell
# 运行 engine-world 全部单元测试（双域 ECS、变更刻、稀疏集、调度器、LHGrid、FastGeo、DataLayers、LOD 桶、StateStream）
cargo test -p engine-world

# 运行 World Partition 与双域 ECS 规模基准示例
cargo run -p engine-world --example partition_bench

# 验证全工作空间 CI 模块依赖边界（确认 engine-world 未引入任何执行器）
cargo test -p engine-runtime --test module_boundaries
```
