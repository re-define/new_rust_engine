# `engine-world` — 三态世界分区、分页/稀疏并行 ECS 与状态同步

- **所属层级**：Layer 1 — 资产与模拟领域层（World Partition, Paged/Sparse ECS & State Synchronization Layer）
- **Crate 路径**：`crates/engine-world`
- **工作区依赖**：仅 `engine-core`、`engine-gpu-abi`、`engine-jobs`、`engine-assets`（及 `glam`、`bytemuck`、`postcard`、`serde`、`serde_json`、`tempfile`，复用 `engine_assets::crc32` 零重复 `crc32fast` 依赖）；由 CI `module_boundaries.rs` 强制保证**零 `engine-physics`、`engine-mover`、`engine-uaf`、`engine-render-core`、`engine-rhi-vulkan` 依赖**。

---

## 1. 模块职责与系统定位

`engine-world` 是引擎的世界状态真相源（Single Source of Truth），集成四大核心子系统：

1. **64 KiB 空间 SoA 内存池与 32 KiB 分页 ECS 双轨存储**：将高频空间变换/包围球/标签存放在 `WorldMemoryArena` 的 64 KiB 缓存行对齐 SoA 块（`block_soa`）中，将可选组件存放在按流式区块与运行时池物理隔离的 32 KiB `Archetype` 页（或零迁移 `SparseSet<T>`）中——实体跨区块移动仅搬移 64 KiB 空间行，ECS 组件页地址保持稳定，区块卸载直接整页 O(1) 回收。
2. **UE 风格三态 World Partition 与统一 `FastGeo` / `StaticScene` HLOD 流式引擎**：维护 `Unloaded / Loaded / Activated` 三态状态机、`.wcell` v3 分层二进制区块按需解码、多帧不可见暂存构建（`Build`）、零实体静态几何簇 `FastGeoPage` / `FastGeoStaticCluster`（含 $O(1)$ `wind_pages` 风场计数与 `has_wind()`）、统一托管在同一世界层的不可变远景 HLOD 静态页与归档流送（`static_scene`：`StaticScene` / `StaticPage` / `StaticFrame` / `ReductionCache` / `archive` v5 / `0.15 s` 可逆 `handoff`）、运行时叠加层 `DataLayerManager`、差分持久化 `WorldPersistenceStore`、松散层级网格 `LooseHierarchicalGrid` 以及带正交 `cold_archive_pages` 与 5 帧双向 GPU 驻留预热门控的后序 HLOD 树 `RepresentationIndex`。
3. **现代元数据驱动 ECS 与无波次屏障（Wave-Free）并行 `Schedule`**：支持 `StoragePolicy`、传递防环 `requires`、只读延迟生命周期钩子 `HookQueue`、泛型双向关系（`Relationship` + `CASCADE_DESPAWN` + `ACYCLIC`）、统一结构事件总线 `StructuralEventBus`、多消费者双 Epoch 消息通道 `MessageCursor<M>`、响应式观察者 `ObserverRegistry`、资源变更刻度 `ResMut<R>`，以及基于 `ScopedJobGraph` 原子前驱计数器的 10 阶段并行系统 DAG 调度器。
4. **大规模仿真 LOD 与空间索引**：提供 250 桶硬配额 + $\pm 10\%$ 抖动错峰 Tick 控制器 `LodBucketScheduler`、2D/3D `SpatialHashGrid` 与拓扑深度有序 `SceneGraph`（跨固定步长展示插值由 `PreviousTransform` / Mover / UAF 原生承担，旧 `StateStream` 孤立通道已在 P3 删除）。
5. **零迁移可见性切换（P3）**：`World::set_visible(id, visible) -> bool` / `World::is_visible(id)` 直接读写 `VisibilityComponent`；状态未变时提前返回不污染 ECS 变更刻度，渲染提取据此剔除实体，取代“平移至地下 + 缩放 0.001”的伪隐藏。

---

## 2. 真实源码目录结构

```text
crates/engine-world/src/
├── lib.rs                      # 顶层公共符号导出
├── block_soa.rs                # 64 KiB SpatialBlock 内 64B 对齐 SoA 列布局 (816 实体/块, 99.7% 利用率)
├── fast_geo.rs & fast_geo/     # FastGeoStaticCluster (Auto FP32/FP64 压缩), FastGeoCollider, registry.rs (FastGeoRegistry/Delta) 与 tests.rs
├── representation.rs           # RepresentationIndex 后序 HLOD 树、像素误差裁剪与 5 帧双向 GPU 预热门控
│   ├── roots.rs                # KD 分组 HLOD 根节点空间索引
│   └── tests.rs                # 5 帧双向预热门控与 HLOD 切换单元测试
├── data_layers.rs              # DataLayerManager 3 态运行时动态内容叠加层 (page_tag 0x4000_0000+)
├── persistence.rs              # WorldPersistenceStore 基于 (AuthoredLayerKind, slot) 的区块差分存档
├── lh_grid.rs                  # LooseHierarchicalGrid 0.25 悬挑容差多级松散层级网格
├── lod_buckets.rs & lod_buckets/ # LodBucketScheduler O(N) 250 桶硬数量封顶与 ±10% 错峰变步长仿真 LOD (含 tests.rs)
├── spatial_hash.rs             # SpatialHashGrid 2D XZ / 3D 均匀空间哈希与 SpatialIndexed 自动钩子
├── static_scene.rs & static_scene/ # 统一纯 CPU 不可变静态页 StaticScene (含 StaticScene::snapshot 构建 engine-assets::StaticFrame)、统一 Cluster-LOD HLOD 归并 (上限 32,768 三角) / 磁盘烘焙缓存 (archive v5，PROXY_HLOD | DAG_ELIGIBLE) 与 0.15s 可逆 Handoffs（纯数据 DTO 由 engine-assets::static_page 定义并重导出）
├── scene_graph.rs              # 双链表兄弟 O(1) 摘除与拓扑深度维护的 SceneGraph
├── light.rs                    # 7 类光源 LightKind 与 LightComponent
├── world.rs                    # World 主门面与核心构造/状态访问
│   ├── entity_ops.rs           # spawn/despawn/retire_entity、世界变换、可见性 set_visible/is_visible、仿真域活跃与标签写入
│   ├── registry.rs             # 32B 缓存行对齐 EntityLocation (半缓存行零分裂) 与代际 EntityRegistry
│   ├── spatial.rs              # SpatialStore 64 KiB 块分配、滞回跨块迁移与 PromotedActor 晋升
│   ├── hierarchy.rs            # ChildOf / BoneSocketAttachment 挂载与单趟拓扑深度变换传播
│   ├── inspect.rs              # 块/实体零分配遍历器与 Studio UI 区块网格摘要
│   └── partition.rs & partition/ # WorldPartition 3 态流式引擎 (build.rs 多帧不可见构建器、stream.rs 主流式循环与 HLOD 交接)
├── streaming.rs & streaming/   # 流式配置与源定义 (含 tests.rs)
│   ├── activation.rs           # SimulationDomain 与 SystemActivity 独立仿真域激活掩码
│   ├── cell.rs                 # .wcell v1-v3 二进制分层编码、CRC32 校验与按需冷加载
│   ├── index.rs                # Z/X 二分排序索引 + LooseHierarchicalGrid 联合候选集 StreamIndex
│   ├── queue.rs                # StreamQueue 异步 IoPool 读取队列 (MAX_PENDING=32，支持提权与抢占取消)
│   └── view.rs & view/         # StreamView 俯仰极点平滑扇形增益、速度调制优先级与量化位姿哈希 (含 tests.rs)
└── ecs.rs                      # ECS 核心容器与 16B 对齐线性字节带 Commands (零 Box 堆分配、跨帧容量复用、异常/Drop 零泄漏；测试拆至 ecs/tests.rs)
    ├── archetype.rs & archetype/ # Column, Packed(512位脏掩码+last_added+ComponentTicks), PageContentionMask, Table (world_ops.rs 承载 World 组件增删查改, tests.rs)
    ├── pages.rs                # 32 KiB 分页 Archetype (流式 Cell 页与 Runtime 页物理隔离, ActivityMasks, RowMask 交集运算)
    ├── presentation.rs         # 内置组件与 7-bit 组合签名 O(1) 预建表缓存 (spawn_tables: [usize; 128])
    ├── bundle.rs               # 1..=6 元组 Bundle 单次迁移写入
    ├── changes.rs              # 全局单调 change_tick 与每组件 4,096 容量移除环形日志 Removed
    ├── sparse.rs               # 二级 256 槽分页 SparseSet<T> / SparseStorage 零原型迁移存储
    ├── metadata.rs             # StoragePolicy, 传递防环 requires, 严格延迟 HookQueue 与 ComponentRegistry
    ├── relationship.rs         # Relationship / RelationshipTarget, ForeignRelationshipSpec 与内置层级/插槽关系
    ├── events.rs               # StructuralEvent 与 8,192 容量统一出口 StructuralEventBus
    ├── messages.rs             # MessageBus / MessageCursor<M> 双 Epoch 消息通道与 ObserverRegistry
    ├── resources.rs            # 单例资源 Resources 与惰性写刻度守卫 ResMut<R>
    ├── query_typed.rs          # Added<T>, Changed<T>, With<T>, Without<T>, ComponentDelta<T>
    ├── select.rs & select/     # 别名安全稀疏批量可变借用 select_mut / select_pair_mut / select_pair_with_mut 与 column_reader (全对称支持 Table 与 Sparse；测试拆至 tests.rs)
    └── schedule.rs             # 10 阶段 Phase, SystemSet, 自适应 WaveCost 并行门控与读写冒险图编译
        ├── query.rs            # QueryBuilder 与页视图 PageView (含精确行级 matching_indices / contention_words)
        └── execute.rs & execute/ # 基于 ScopedJobGraph 的无波次屏障并行 DAG 执行器 (测试拆至 tests.rs)
```

---

## 3. 核心数据结构与内存布局

### 3.1 64 KiB `SpatialBlock` 缓存行对齐 SoA 布局（`block_soa.rs`）

每个 `WorldMemoryArena` 物理块固定 `65,536 B`（64 B 对齐），容纳 **`BLOCK_ENTITY_CAPACITY = 816`** 行（利用率 99.7%），所有列起始偏移严格 64-byte Cache Line 对齐：

| 字节区间 | 偏移常量 | 大小 | 列类型 | 语义说明 |
| :--- | :---: | :---: | :--- | :--- |
| `[0 .. 64)` | `0` | **64 B** | `BlockHeader` | `block_id`, `chunk_slot`, `archetype_id` (`0`=动态/晋升, `1`=`AUTHORED`, `2`=`SHARED`), `count`, `capacity`, `version: u64` |
| `[64 .. 6,592)` | `OFF_IDS` | **6,528 B** | `EntityId × 816` (8 B) | 稠密实体代际 ID，删除时 `swap_remove_row` |
| `[6,592 .. 19,648)` | `OFF_TAGS` | **13,056 B** | `EntityTags × 816` (16 B) | `u128` 空间与仿真活跃标签（`block_metadata_mut` 修改仿真活跃位不递增渲染块 `version`） |
| `[19,648 .. 52,288)` | `OFF_TRANSFORMS` | **32,640 B** | `Transform × 816` (40 B) | 相对所属 Chunk 原点的局部 FP32 TRS (`pos`, `rot`, `scale`，零填充) |
| `[52,288 .. 65,344)` | `OFF_BOUNDS` | **13,056 B** | `[f32; 4] × 816` (16 B) | `[local_center_xyz, bounds_radius]` |
| `[65,344 .. 65,536)` | `TOTAL_USED` | **192 B** | 尾部对齐留白 | 确保全部列首地址 64 B 对齐 |

### 3.2 32 KiB `Archetype` 页、`.wcell` v3 与 `FastGeo`

- **32 KiB `Archetype` 页容量公式**：设单行字节数 $B_{\text{row}} = 8 + \sum_k (\operatorname{sizeof}(T_k) + 16)$，每页行数取不超过 32 KiB 的最大 2 的幂：
  $$N_{\text{raw}} = \operatorname{clamp}\!\left(\left\lfloor \frac{32768}{B_{\text{row}}} \right\rfloor,\ 1,\ 512\right), \qquad \text{capacity} = 2^{\lfloor \log_2 N_{\text{raw}} \rfloor}$$
  流式区块页存于 `cells: HashMap<IVec3, Owner>`，动态实体存于 `runtime: Owner`；区块卸载调用 `retire_cell(coord)` 整页回收，零跨页搬移。
- **`.wcell` v3 二进制格式（`streaming/cell.rs`）**：
  - 24 B 头部（`*b"NRECell\0"` + `version = 3` + `coord: [i32; 3]`）+ `4 × 12 B` 层目录（`{ len: u64, crc32: u32 }` 对应 `[0=shared, 1=proxy, 2=detail, 3=fast_geo]`）= **72 B 总头长**。v3 冷加载仅按偏移读取并校验槽 `0`、`2`、`3`，完全跳过历史槽 `1`。
- **`FastGeoStaticCluster` 自适应变换压缩（`fast_geo.rs`）**：
  - 零 ECS 实体开销聚合静态网格实例与代理碰撞体（`surrogate_key` 置最高位 `1u64 << 63` 与 `EntityId` 隔离）。
  - `FastGeoTransformMode::Auto` 优先尝试相对于区块水平中心的 **44 B** FP32 `FastGeoCompressedInstance`，逐实例验证位置往返误差 $\le 0.05\text{ cm}$；超限簇自动升级为 **64 B** FP64 `FastGeoUncompressedInstance`。

---

## 4. 公共接口契约

- **三态流式驻留契约（`ChunkResidency`）**：
  - `Unloaded (0)` $\leftrightarrow$ `Loaded (1)`（完成异步读取与多帧不可见 `Build`，占内存但对渲染与所有仿真系统隐藏，不发 `ResidencyEvent`）$\leftrightarrow$ `Activated (2)`（O(1) 零 I/O 切换可见性、挂载 `FastGeoPage` 并广播 `ResidencyEvent`，各仿真执行器按自身距离滞回带独立管理 `SystemActivity`）。
- **差分持久化完整闭环（`WorldPersistenceStore`）**：区块在同步 `publish_rows` 与多帧不可见暂存 `Build` 加载时，除应用 `destroyed_slots` 与 `mutated_slots` 外，自动恢复 `ChunkDelta::runtime_entities`（分配独立 `RUNTIME_PERSISTED_SOURCE_LAYER = 4` 与 `persisted_custom_state` 查询支持，卸载时随 `AUTHORED` 块干净回收且不与 authored 槽 0 冲突）。
- **零分配量化位姿早退哈希与排序二分 HLOD 交接（`StreamPlan::quantized_hash` & `partition.rs`）**：`quantized_hash` 零拷贝接收基础/瞬态流式源，使静止帧在 `can_skip` 早退前实现 0 堆分配（并纳入量化 `forward` 航向/俯仰与 `sector_half_angle_rad`）；HLOD 未就绪区块查询改用可复用排序 `unready_scratch: Vec<(i32, i32)>` + `partition_point` 二分扫描，杜绝相距数公里孤岛触发稠密 `w * h` 网格分配。
- **只读延迟钩子契约（`HookQueue`）**：
  - `OnAdd / OnInsert / OnReplace / OnRemove` 钩子签名固定为 `Fn(&World, HookContext, &mut HookQueue)`——物理上无法在原型迁移中途重入获取 `&mut World`；所有级联结构操作排入 `HookQueue`，在最外层结构作用域退出（`flush_depth == 0`）时 FIFO 统一冲刷。
- **多消费者消息契约（`MessageCursor<M>`）与自适应并行门控（`WaveCost`）**：
  - 发送方写入 `world.send_message(msg)`；任意数量独立子系统各自持有 `MessageCursor<M>` 非破坏性读取并可调用 `world.messages_missed(&cursor)` 检测环形纪元溢出。
  - `engine_world::WaveCost` 为 `Schedule::run_typed_region`（以及 `engine-runtime` 的 `WorldSystemGraph`）提供统一的 EMA 自适应多线程分派门控：仅当历史平滑耗时超过阈值时才将类型化区间送入 `WorkerPool` 并行执行，消除微任务调度开销。

---

## 5. 核心算法与数学公式

### 5.1 俯仰极点平滑扇形流式增益与速度-视角调制优先级（`streaming/view.rs`）
- **极点连续过渡**：将垂直半视场投影到水平面 $\text{front} = \|\mathbf{d}_{xz}\| - |d_y|\tan(\frac{\text{fov}_y}{2})$，通过 $t = \operatorname{clamp}(6\cdot\text{front}, 0, 1)$ 的平滑阶跃 $g_{\text{omni}} = 1 - t^2(3 - 2t)$ 在俯视/仰视极点无突变地展开为全向圆盘覆盖，消除俯视相机视锥退化漏块。
- **紧急度排序键**：设合成运动轴 $\hat{\mathbf{m}} = \operatorname{normalize}(\hat{\mathbf{f}}_{xz} + \widehat{\mathbf{v}_{xz}})$，区块最近点到源向量为 $\mathbf{u}$：
  $$r_d = \operatorname{clamp}\!\left(\frac{\|\mathbf{u}\|^2}{R_{\text{shape}}^2},\ 0,\ 1\right), \quad r_\theta = \frac{1}{2}(\hat{\mathbf{m}}\cdot\hat{\mathbf{u}}) + \frac{1}{2}, \quad P_{\text{sort}} = r_d \cdot r_\theta$$
  正前方来向区块（$\hat{\mathbf{u}} = -\hat{\mathbf{m}} \Rightarrow P_{\text{sort}} = 0$）获得最高 I/O 调度优先级。

### 5.2 HLOD 像素误差裁剪与 5 帧双向 GPU 预热门控（`representation.rs`）
- 层级 $L$、几何误差 $e_m$ 的 HLOD 节点合并距离阈值为（焦距像素因子 $f_{\text{px}} = \frac{H_{\text{px}}}{2\tan(\text{fov}_y/2)}$）：
  $$D_{\text{cutoff}} = \max\!\left(D_{\text{aggregate}}\cdot 2^L,\ e_m \cdot \frac{f_{\text{px}}}{E_{\max\_\text{px}}}\right)$$
- **双重防破洞门控**：① 若细化目标所覆盖的任一 128 m 世界区块尚未 `Activated`，强制锁定父级 HLOD；② 若目标切口对应的 GPU 网格/贴图页尚未全部驻留，维持旧切口倒计时最多 `warmup_frames = 5` 帧，同时提前向 `.ndag` 与 SVT 注入预热屏幕像素需求 $\text{ScreenSize} = \operatorname{clamp}(\frac{2r}{d}f_{\text{px}}, 1, 2048)$。

### 5.3 O(N) 250 桶硬配额仿真 LOD 与错峰变步长调度（`lod_buckets.rs`）
- Pass 1 按距离将实体统计进可见直方图 `visible_buckets[3][250]` 与视锥外直方图 `off_frustum_buckets[3][250]`；在每档 `lod_max_count[tier]` 配额下优先满足视锥内由近及远的实体，一旦超额立即收缩该层截止半径并将视锥外配额压零。
- Pass 2 施加向内晋升滞回因子 $1 - \frac{\text{hysteresis\_pct}}{100}$；新入场实体按 `splitmix64(entity_id)` 均匀打散初始相位，每次 Tick 后下一周期取 $T_{\text{tier}}(1 + \text{jitter})$（$\text{jitter} \in [-10\%, +10\%]$），消除整块激活时的同帧算力共振。

---

## 6. 相关文档

- 64 KiB `WorldMemoryArena` 与基础类型：[engine-core.md](engine-core.md)
- 无波次屏障 DAG 任务系统：[engine-jobs.md](engine-jobs.md)
- 跨模块接口与 ECS 契约总表：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
- 渲染快照与静态 HLOD 交接：[engine-render-core.md](engine-render-core.md)
