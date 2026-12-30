# `engine-world` — 三态世界分区、分页/稀疏并行 ECS 与状态同步

- **所属层级**：Layer 1 — 资产与模拟领域层（World Partition, Paged/Sparse ECS & State Synchronization Layer）
- **Crate 路径**：`crates/engine-world`
- **工作区依赖**：仅 `engine-core`、`engine-gpu-abi`、`engine-jobs`、`engine-assets`（及 `glam`、`bytemuck`、`postcard`、`serde`、`serde_json`、`tempfile`，复用 `engine_assets::crc32` 零重复 `crc32fast` 依赖）；由本地测试 `module_boundaries.rs` 强制保证**零 `engine-physics`、`engine-mover`、`engine-uaf`、`engine-render-core`、`engine-rhi-vulkan` 依赖**。

[静态聚合网格](../../crates/engine-world/src/static_scene/aggregate.rs)按完整三角形读取索引，统一加目标顶点基址。镜像变换仍按行列式符号反转绕序。每个源网格单独处理，尾部索引不会与其他网格拼接成面。

---

## 1. 模块职责与系统定位

`engine-world` 管理世界状态，提供以下五类能力。

1. **空间 SoA 和分页 ECS** 使用 `WorldMemoryArena` 的 64 KiB 块存储变换、包围球与标签，可选组件使用目标大小 32 KiB 的 `Archetype` 页或 `SparseSet<T>`。流式行首次跨区块时通过 `PromotedActor` 转入运行时组件页，后续空间迁移只搬移空间行。启用 `chunk_height_m` 时，Y 轴也按迁移滞回距离判断越界。区块整体回收组件页，但钩子、移除日志和句柄回收仍需处理区块中的实体。
2. **UE 风格三态 World Partition 与统一 `FastGeo` / `StaticScene` HLOD 流式引擎**：维护 `Unloaded / Loaded / Activated` 三态状态机、`.wcell` v3 分层二进制区块按需解码、多帧不可见暂存构建（`Build`）、零实体静态几何簇 `FastGeoPage` / `FastGeoStaticCluster`（含 $O(1)$ `wind_pages` 风场计数与 `has_wind()`）、统一托管在同一世界层的不可变远景 HLOD 静态页与归档流送（`static_scene`：`StaticScene` / `StaticPage` / `StaticFrame` / `ReductionCache` / `archive` v5 / `0.15 s` 可逆 `handoff`）、运行时叠加层 `DataLayerManager`、差分持久化 `WorldPersistenceStore`、松散层级网格 `LooseHierarchicalGrid` 以及带正交 `cold_archive_pages` 与 5 帧双向 GPU 驻留预热门控的后序 HLOD 树 `RepresentationIndex`。
3. **现代元数据驱动 ECS 与无波次屏障（Wave-Free）并行 `Schedule`**：支持 `StoragePolicy`、传递防环 `requires`、只读延迟生命周期钩子 `HookQueue`、泛型双向关系（`Relationship` + `CASCADE_DESPAWN` + `ACYCLIC`）、统一结构事件总线 `StructuralEventBus`、多消费者双 Epoch 消息通道 `MessageCursor<M>`、响应式观察者 `ObserverRegistry`、资源变更刻度 `ResMut<R>`，以及基于 `ScopedJobGraph` 原子前驱计数器的 10 阶段并行系统 DAG 调度器。
4. **大规模仿真 LOD 与空间索引**：提供 250 桶硬配额 + $\pm 10\%$ 抖动错峰 Tick 控制器 `LodBucketScheduler`、2D/3D `SpatialHashGrid` 与拓扑深度有序 `SceneGraph`。跨固定步展示插值由 Mover 与 UAF 管理。
5. **零迁移可见性切换（P3）**：`World::set_visible(id, visible) -> bool` / `World::is_visible(id)` 直接读写 `VisibilityComponent`；状态未变时提前返回不污染 ECS 变更刻度，渲染提取据此剔除实体，取代“平移至地下 + 缩放 0.001”的伪隐藏。

---

## 2. 真实源码目录结构

```text
crates/engine-world/src/
├── lib.rs                      # 顶层公共符号导出
├── block_soa.rs                # 64 KiB SpatialBlock 内 64B 对齐 SoA 列布局 (最多 816 实体/块)
├── fast_geo.rs & fast_geo/     # FastGeoStaticCluster (Auto FP32/FP64 压缩), FastGeoCollider, registry.rs (FastGeoRegistry/Delta), transform.rs (FastGeoCellTransformer) 与 tests.rs
├── representation.rs           # RepresentationIndex 后序 HLOD 树、配置校验与 GPU/归档驻留状态
│   ├── roots.rs                # KD 分组 HLOD 根节点空间索引
│   ├── visitor.rs              # 后序像素误差裁剪、预热尺寸计算与 5 帧双向 GPU 预热门控遍历器
│   └── tests.rs                # 5 帧双向预热门控与 HLOD 切换单元测试
├── data_layers.rs              # DataLayerManager 3 态运行时动态内容叠加层 (page_tag 0x4000_0000+)
├── persistence.rs & persistence/ # WorldPersistenceStore 管理区块原始槽位的增量存档与运行时实体 (含 tests.rs)
├── lh_grid.rs                  # LooseHierarchicalGrid 0.25 悬挑容差多级松散层级网格
├── lod_buckets.rs & lod_buckets/ # LodBucketScheduler O(N) 250 桶硬数量封顶与 ±10% 错峰变步长仿真 LOD (含 tests.rs)
├── spatial_hash.rs             # SpatialHashGrid 2D XZ / 3D 均匀空间哈希与 SpatialIndexed 自动钩子
├── static_scene.rs & static_scene/ # 统一纯 CPU 不可变静态页 StaticScene (含 StaticScene::snapshot 构建 engine-assets::StaticFrame)、统一 Cluster-LOD HLOD 归并 (上限 32,768 三角) / 磁盘烘焙缓存 (archive v5，PROXY_HLOD | DAG_ELIGIBLE) 与 0.15s 可逆 Handoffs（纯数据 DTO 由 engine-assets::static_page 定义并重导出）
│   ├── build.rs                # 源区块分流、静态原始页构建
│   ├── aggregate.rs & aggregate/cache.rs # HLOD 归并和简化结果缓存
│   ├── archive.rs & archive/    # 磁盘目录、静态页 streaming.rs 与 tests.rs
│   └── handoff.rs & handoff/    # 过渡权重与交接 tests.rs
├── scene_graph.rs              # 双链表兄弟 O(1) 摘除与拓扑深度维护的 SceneGraph
├── light.rs                    # 7 类光源 LightKind 与 LightComponent
├── world.rs                    # World 主门面与核心构造/状态访问
│   ├── entity_ops.rs           # spawn/despawn/retire_entity、世界变换、可见性 set_visible/is_visible、仿真域活跃与标签写入
│   ├── registry.rs             # 32B 缓存行对齐 EntityLocation (半缓存行零分裂) 与代际 EntityRegistry
│   ├── spatial.rs              # SpatialStore 增量驻留计数、64 KiB 块分配、滞回迁移与 PromotedActor 晋升
│   ├── hierarchy.rs            # ChildOf / BoneSocketAttachment 挂载与单趟拓扑深度变换传播
│   ├── inspect.rs              # 块/实体零分配遍历器与 Studio UI 区块网格摘要
│   └── partition.rs & partition/ # WorldPartition、SourceRows、build.rs (含 build/tests.rs) 多帧暂存、stream.rs 驻留状态与 HLOD 交接
├── streaming.rs & streaming/   # 流式配置与源定义 (含 tests.rs)
│   ├── activation.rs           # SimulationDomain 与 SystemActivity 独立仿真域激活掩码
│   ├── cell.rs                 # .wcell v1-v3 二进制分层编码、CRC32 校验与按需冷加载
│   ├── source.rs               # 区块目录、内容边界校验与解码载荷估算
│   ├── index.rs                # StreamIndex 的 Z/X/Y 排序索引、LooseHierarchicalGrid 联合候选集和驻留保留计时
│   ├── queue.rs                # StreamQueue 异步 IoPool 读取队列 (MAX_PENDING=32，支持提权与抢占取消)
│   └── view.rs & view/         # StreamView 俯仰极点平滑扇形增益、量化位姿哈希与滞留计时
│       └── demand.rs & tests.rs # 三态驻留需求评估、速度调制优先级与视图覆盖单元测试
└── ecs.rs                      # ECS 核心容器与 16B 对齐线性字节带 Commands (零 Box 堆分配、跨帧容量复用、异常/Drop 零泄漏；测试见 ecs/tests.rs、ecs/tests_architecture.rs)
    ├── archetype.rs & archetype/ # Column, Packed(512位脏掩码+last_added+ComponentTicks), PageContentionMask, Table (world_ops.rs 承载 World 组件增删查改, tests.rs)
    ├── pages.rs                # 32 KiB 分页 Archetype (流式 Cell 页与 Runtime 页物理隔离, ActivityMasks, RowMask 行级位掩码)
    ├── presentation.rs         # 内置组件与 7-bit 组合签名 O(1) 预建表缓存 (spawn_tables: [usize; 128])
    ├── bundle.rs               # 1..=6 元组 Bundle 单次迁移写入
    ├── changes.rs              # 全局单调 change_tick 与每组件 4,096 容量移除环形日志 Removed
    ├── sparse.rs & sparse/     # 二级 256 槽分页 SparseSet<T> 零原型迁移存储
    │   └── world_ops.rs        # SparseStorage 容器与 World 稀疏组件增删查改接口
    ├── metadata.rs             # StoragePolicy, 传递防环 requires, 严格延迟 HookQueue 与 ComponentRegistry
    ├── relationship.rs         # Relationship / RelationshipTarget、内置逆向边索引、ForeignRelationshipSpec
    ├── events.rs               # StructuralEvent 与 8,192 容量统一出口 StructuralEventBus
    ├── messages.rs             # MessageBus / MessageCursor<M> 双 Epoch 消息通道与 ObserverRegistry
    ├── resources.rs            # 单例资源 Resources 与惰性写刻度守卫 ResMut<R>
    ├── query_typed.rs & query_typed/ # Added<T>, Changed<T>, With<T>, Without<T>, WorldFilter 与 WorldFetch 组合查询
    │   └── delta.rs            # RemovedEvents、ComponentDelta<T> 与 World 过滤查询执行入口
    ├── select.rs & select/     # 别名安全稀疏批量可变借用 select_mut / select_pair_mut / select_pair_with_mut 与 column_reader (全对称支持 Table 与 Sparse；测试拆至 tests.rs)
    └── schedule.rs             # 10 阶段 Phase, SystemSet, 自适应 WaveCost 并行门控与读写冒险图编译
        ├── query.rs            # QueryBuilder 与页视图 PageView (含精确行级 matching_indices / contention_words)
        └── execute.rs & execute/ # 基于 ScopedJobGraph 的无波次屏障并行 DAG 执行器
            └── views.rs & tests.rs # 按页不交 PageView 组装、行级刻度/稀疏过滤与调度执行单元测试
```

---

## 3. 核心数据结构与内存布局

### 3.1 64 KiB `SpatialBlock` 缓存行对齐 SoA 布局（`block_soa.rs`）

每个 `WorldMemoryArena` 物理块固定 `65,536 B`，最多容纳 **`BLOCK_ENTITY_CAPACITY = 816`** 行。块头与预留列共占块容量的 99.7%，实际行槽使用率取决于场景密度。所有列起始偏移均为 64 字节的整数倍。

| 字节区间 | 偏移常量 | 大小 | 列类型 | 语义说明 |
| :--- | :---: | :---: | :--- | :--- |
| `[0 .. 64)` | `0` | **64 B** | `BlockHeader` | `block_id`, `chunk_slot`, `archetype_id` (`0`=动态/晋升, `1`=`AUTHORED`, `2`=`SHARED`), `count`, `capacity`, `version: u64` |
| `[64 .. 6,592)` | `OFF_IDS` | **6,528 B** | `EntityId × 816` (8 B) | 稠密实体代际 ID，删除时 `swap_remove_row` |
| `[6,592 .. 19,648)` | `OFF_TAGS` | **13,056 B** | `EntityTags × 816` (16 B) | `u128` 空间与仿真活跃标签（`block_metadata_mut` 修改仿真活跃位不递增渲染块 `version`） |
| `[19,648 .. 52,288)` | `OFF_TRANSFORMS` | **32,640 B** | `Transform × 816` (40 B) | 相对所属 Chunk 原点的局部 FP32 TRS (`pos`, `rot`, `scale`，零填充) |
| `[52,288 .. 65,344)` | `OFF_BOUNDS` | **13,056 B** | `[f32; 4] × 816` (16 B) | `[local_center_xyz, bounds_radius]` |
| `[65,344 .. 65,536)` | `TOTAL_USED` | **192 B** | 尾部对齐留白 | 确保全部列首地址 64 B 对齐 |

### 3.2 32 KiB `Archetype` 页、`.wcell` v3 与 `FastGeo`
- `World::query_activated<T>` 对表列按页所属区块筛选，运行时页直接参与，稀疏列按实体驻留检查。`query_active` 使用独立的仿真域掩码。可用 `cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell mesh` 验证两种驻留查询的实体顺序，分全激活和部分预载两轮，交替执行 31 次并报告每条路径的中位微秒数。
- `World::spatial_sample` 通过一次代次检查取得位置、旋转、边界半径、标签和仿真域。常驻实体保留双精度世界坐标，常规区块从局部变换恢复坐标。此结构只用于读取，不改变物理块和 GPU 布局。
- `World::register_chunk_file(coord, file, info)` 接受场景目录内的可选 `CellFileInfo`。异步队列最多 32 项，预留 512 MiB，文件按文件大小与解码估计值的较大者记账。内存蓝图复用登记时计算的 `row_bytes`，只计复制行和名称，共享几何不重复计费。文件来源由 I/O 工作线程在解码后计算实际逻辑载荷，`IoTicket<(CellRows, u64)>` 同时交回数据和字节数。游戏线程直接读取计量结果，`pending_read_bytes` 和 `ready_bytes` 分别报告在途和待发布部分。这个预算不包括分配器余量、临时解码缓冲或已进入构建阶段的数据。
- 每帧依次收集候选、调整读取优先级并完成限额内的提交。同步刷新复用在途请求和部分构建结果，碰撞阻塞选项会越过普通帧预算。多层世界使用区块内容包围盒计算距离。主区块保留 FastGeo 标签 0，各叠加层用独立非零标签。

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
  - `Unloaded` 区块尚未发布。`Loaded` 已发布实体与组件，常规查询可以读到，渲染和模拟需遵守驻留状态。`Activated` 挂载 `FastGeoPage` 并广播 `ResidencyEvent`。后两态之间转换无需读盘或重新生成实体，收集通知与撤销活动仍有逐实体成本。仿真执行器独立管理 `SystemActivity`。
- **差分持久化** 的同步发布与分帧构建共用 `SourceRows` 和 `prepare_row`。原始明细、共享行和运行时存档行使用独立槽号空间（分别为 2、3、4），其中 `Layer::Runtime` 复用明细空间块。晋升实体保留原区块与槽位，原区块重载时跳过仍在场的晋升实体。`persisted_custom_state` 按原槽读取，`record_authored_state` 从当前可见性、阴影、几何模式组件还原存档标签。
- **暂存续建** 同时检查区块存档和应生成的行数。`WorldPersistenceStore` 按坐标保存 `Arc<ChunkDelta>`，`Build` 只保留本区块的弱引用。`Arc::make_mut` 在修改时使旧引用失效，删除、替换和从无到有也能识别。即使新旧存档剩余行数相同，涉及已暂存行的变更仍会取消隐藏构建并重新读取；其他区块的存档变化不会中断本次加载。弱引用不延长旧载荷寿命，存档仍按原 `ChunkDelta` 内容序列化。
- **静止视图早退** 的 `StreamPlan::quantized_hash` 包含视口高、宽高比、视场角对应焦距、相机方向与其他流式源。关闭方向量化时使用归一化方向的三轴位值。HLOD 直接查询按 `(z, x, y)` 排序的 `StreamIndex`，对小范围逐行二分定位，无需全表重建未就绪列表。
- **组件注册与查询** 在声明 `require` 时检查直接和传递循环。生成描述符的内置列固定使用表存储。首次写表或分配稀疏池后禁止更换存储策略，直接 `insert_sparse` 和 `register_sparse` 同步选用稀疏存储。`query_filtered` 按最小必选稀疏池的借用切片遍历，没有必选列时从已发布的空间块枚举实体。
- **只读延迟钩子契约（`HookQueue`）**：
  - 单实体销毁和整区回收都在删除空间行和组件页之前调用 `OnRemove`。区块内的钩子读取同一批次的完整旧数据，排队的关系解绑和级联删除在整批退役后执行。
  - `collect_cell_remove_hooks` 在区块退役前按原型签名筛出已注册移除钩子的列，区分该区块的自有页与跨区块共享的运行时页。稀疏组件仅检查非空且带钩子的集合，再按实体挂接计数和代际句柄确认成员。两类存储都无候选时，整块跳过钩子预扫描。命中时保持空间块和行的原顺序，每行先处理原型列再处理稀疏组件。重载蓝图仅回收原始空间块，迁出后进入运行时页的实体仍按当前空间位置卸载。
  - `OnAdd / OnInsert / OnReplace / OnRemove` 钩子签名为 `Fn(&World, HookContext, &mut HookQueue)`。最外层结构作用域退出后先按 FIFO 排空钩子，再按 FIFO 排空观察者，直到两边都没有待办事项。每轮只处理本轮开始时已排队的工作，递归生成的下一批另计一轮。超过 65,536 轮显式报错，以识别反复触发的钩子或观察者。同批删除的合法关系数可超过 65,536 条。
- **内置反向索引** 通过 `RelationshipTarget::sources()` 借用 `Children`、`BoneSocketChildren`、`SkinChildren` 的连续实体切片。32 项以内使用短向量查重，第 33 项起再以完整 `EntityId` 建立槽位表，插入和删除平均为常数时间。删除时以末项填洞并修正该项槽位，缩至 16 项释放索引。外部读取顺序保持追加和交换移除的语义，`World::children` 仍按场景图双向兄弟链遍历。自定义 `RelationshipTarget` 或 `InverseLinkList` 继续自行决定存储策略。
- **多消费者消息契约（`MessageCursor<M>`）与自适应并行门控（`WaveCost`）**：
  - 发送方写入 `world.send_message(msg)`；任意数量独立子系统各自持有 `MessageCursor<M>` 非破坏性读取并可调用 `world.messages_missed(&cursor)` 检测环形纪元溢出。
  - `engine_world::WaveCost` 为 `Schedule::run_typed_region`（以及 `engine-sim` 的 `WorldSystemGraph`）提供统一的 EMA 自适应多线程分派门控：少于两个工作槽时就地执行，前三次样本和之后每 64 次采样探测并行成本。其余轮次比较估计节省与派发开销，减少微任务派发。

---

### 4.1 流送成本与预算边界

`cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell linked` 会把十万个实体挂到同一常驻父级，再逐块回收并校验父节点的子链。与同参数的 `mesh` 比较 `retirement_ms` 和 `slowest_cell_ms` 可分离密集关系的退场成本。二者不含建立关系所用时间。

- `StreamQueue` 只为冷来源发起读请求。单个来源的预留量超过 512 MiB 时拒绝异步调度。队列在新请求加入前检查总预留和数量，优先取消本轮未申请且优先级更低的任务。已完成读取但尚未发布的载荷仍计入队列，逻辑大小可能与预估不同。没有 `chunks[].info` 的旧清单使用文件长度估算，无法保证解码后仍低于预留值。
- `Build::step` 将新实体保留在未发布的块和组件页内，达到 `max_spawns_per_frame` 或计时门槛后，余下工作转到后续帧。构建期间每 32 个源行检查一次时间。`Build::publish` 最终还需一次性完成句柄发布、组件页挂接和驻留通知。`commit_budget_ms` 约束增量工作，整块提交和阻塞碰撞加载仍可能增加单帧耗时。
- 稳定视角跳过候选计算的条件还包括连续的预算帧、无延迟转换、无在途或待提交请求、无暂存构建、无保留倒计时和无待推进 HLOD 交接。`StreamIndex::visit` 在评估每个候选时归并 `retention_active`。只有计时器实际抬高需求的驻留等级时才继续推进。`SpatialStore` 在区块创建、驻留变更和移除时增减 `activated` 与 `loaded` 计数，包含仅有运行时实体的空间区块。`StreamIndex::unloaded` 以蓝图数减已驻留蓝图数计算。稳定视角读取计数无需二次扫描全部区块。三项相加未必等于蓝图总数。
- 评估流送成本时应分别测量静止、越界和瞬移。`partition_bench` 的页过滤耗时只代表查询环节。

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
