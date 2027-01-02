# `engine-world` — 流式世界、组件存储与跨区迁移

- **Crate 路径**　[`crates/engine-world`](../../crates/engine-world/Cargo.toml)
- **实现入口**　[world/partition/stream.rs](../../crates/engine-world/src/world/partition/stream.rs) · [world/partition/build.rs](../../crates/engine-world/src/world/partition/build.rs) · [world/spatial.rs](../../crates/engine-world/src/world/spatial.rs) · [ecs/pages.rs](../../crates/engine-world/src/ecs/pages.rs) · [ecs/archetype/world_ops.rs](../../crates/engine-world/src/ecs/archetype/world_ops.rs)

## 职责与边界

世界持有实体、组件、空间块和驻留状态。仿真系统读写这些数据，提取器只读取已发布的行。空间块负责位置和回收归属，原型页负责连续访问可选组件，两套索引各有用途。

## 数据流与生命周期

[空间哈希](../../crates/engine-world/src/spatial_hash.rs)将查询维度和分桶方式分开处理。XZ 半径忽略高度，在三维网格上覆盖同一水平范围的全部已占用楼层。球形查询即使用平面分桶也要核对每个实体的高度差。

[prepare_for_bake](../../crates/engine-world/src/static_scene/archive/streaming.rs)只用于离线校验与烘焙。它主动读取所有冷聚合网格，复用按需路径的长度、CRC 和几何检查，并发布到 CPU 资产注册表。实时帧仍根据可见和预热需求调用 `prepare`，不会为导出而改变驻留预算。

从候选区块申请读取，分批把行写入隐藏块与列页，再原子发布句柄和驻留事件。卸载时先处理删除钩子和关系，再释放行、页与块。正在移动的实体先写姿态，在迁移屏障统一决定是否更换空间归属。

### 内存布局与所有权

[空间块](../../crates/engine-world/src/block_soa.rs)按区块和来源分组，存放变换、边界和定位信息。原型页按组件集和归属分组。迁移可改变空间行号，不能让旧地址继续代表原实体。64 KiB 空间块、32 KiB 目标列页和磁盘层目录的大小、对齐、精度见[布局与版本](../data-structures-and-abi.md)。

[FastGeo](../../crates/engine-world/src/fast_geo.rs)批量发布不可变几何和碰撞数据，[HLOD](../../crates/engine-world/src/representation.rs)按镜头选择原始或代理页。两者都不按可交互物体创建 ECS 实体。需要可独立运动、交互或存档的对象应走实体路径。

[混合列选择](../../crates/engine-world/src/ecs/select.rs)用 `select_mut_with_ref::<A, B>` 获取可写 A 与只读 B。只有两列齐全的当前代次行会标记 A 已修改，B 的读游标不失效。两列可独立使用表或稀疏存储。重复活实体与同型读写在借用前报错，已卸载的行原位返回 `None`。

### 流式驻留与结构变更

#### 高频跨区的处理顺序

1. 写坐标时在两级位图标记实体槽。相同实体在屏障前写多次只检查最后位置。`migrate_dirty` 按槽号升序枚举，跳过空的 4,096 槽组，复用请求数组。销毁时先清位再归还槽。
2. 在 X/Z 和可选 Y 上保留滞回区间。外部若拆用 `collect_migrations` 和 `flush_migrations`，提交时会重验代次、来源、目标和局部坐标，无法覆盖后写入的姿态。
3. 首次晋升离开源区块组件页。随后跨区保留组件页位置与实体关系，运行时块的空位由同区块同归属尾行补齐，修正被移动行的位置索引，归还空块。蓝图层、共享层与常驻层互不借行。同一批迁移用 32 个栈上槽记录未满的运行时尾块。源和目标分别匹配完整区块坐标，槽冲突即回到区块表。每行仍读取最新实体位置，尾块释放、写满或整块搬走时失效，多区交换或容量恢复时清空所有槽。蓝图晋升不从表中获取源行。
4. 空目标与源均无蓝图、源只有一个运行时实体时，直接重定位整块并推进版本。其余情况先获得目标行才删除源行。容量不足或坐标越界时保留失败行，重试时跳过已到达的实体。只要本批迁移过实体，即使后续请求报错也会使流送缓存失效。这样在修正失败行后，静止相机仍会检查已迁出实体是否需要休眠。
5. 整池和目标运行时块都满时，才按区块对建立本批索引。按请求顺序广度优先查找到源区块的环，或到现有空行的路径。先校验沿途每个运行时实体的代次、来源和当前姿态，再从末端向起点写入新局部坐标、块版本和位置索引。闭环包括两块对换、多块轮转。开链额外回填起点空位。一次只提交一条可行路径，不保证整批原子完成，也不跨蓝图晋升借行。
6. 实体区块索引每轴范围为 −32,768 到 32,767。直接生成、流送非空实体层和迁移共用范围校验，越界返回错误。迁移失败时原有实体仍可写入合法位置重试。

[区块槽管理](../../crates/engine-world/src/world/spatial/slots.rs)只在所有空间块退役后归还槽号。仅替换蓝图且仍有运行时行时保留原槽。清空的块号数组最多复用 32 个，每个容量上限 64 个块号。提取缓存以物理块、槽号和块版本共同校验。`slot_id` 只在当前驻留期有效，不能作为跨帧实体身份。

[迁移基准](../../crates/engine-world/examples/migration_bench.rs)故意在每块留下一个实体，检验回填效果与组件位置。块内物理行序可能变化，长期引用请保存代次句柄。

用 `cargo run --release --locked -p engine-world --example migration_bench -- 240` 测集中迁移，在命令末尾追加 `interleaved` 测交替目的地，或 `disjoint` 测 12 对独立起终点轮流迁移。三种输入分别比较屏障中位数、P95、含变换写入的耗时和占用块峰值。默认采样 40 轮，长时间复用测试可把轮数改为 `8192`。混合晋升、尾块换属、满池轮转、空行路径与非法重放见[迁移测试](../../crates/engine-world/src/world/spatial/tests.rs)和[路径查找与提交](../../crates/engine-world/src/world/spatial/exchange.rs)。

#### 远距离动态实体

[流送入口](../../crates/engine-world/src/world/partition/actors.rs)按当前空间块计算需求。相机、预测点、权威位置、模拟原点、带权源和多视口共用空间搜索窗。实体只在离开预加载带、滞回带和滞留期后休眠。蓝图包围盒不代替动态实体的当前位置。重访达到 `Activated` 才唤醒，单独预载不会提前生成可见对象。

| 情形 | 行为 |
| --- | --- |
| 直接生成、离开原区后晋升，或在原区写过变换的动态行 | `SPATIALLY_LOADED` 且包含 `MOVABLE`、`DYNAMIC_BODY` 或 `KINEMATIC` 时进入候选。普通静态蓝图继续整页退役。 |
| 仅原区卸载 | 仍在范围内的晋升实体保留原句柄。当前区也离开后，[快照](../../crates/engine-world/src/world/dynamic.rs)编码成功才移除活行。按正常生命周期发退场消息，释放组件、空间索引、块与空槽。 |
| 目的区没有蓝图 | [休眠索引](../../crates/engine-world/src/persistence/dormant.rs)按实际目的区查询。原区块、层、槽三元组屏蔽蓝图的对应行，重访时原子交给新的晋升句柄。旧 `EntityId` 失效。 |
| 外部长期持有句柄或存在引用关系 | 外部控制器给直接生成的对象插入稀疏 `KeepResident`，解除时移除。父子、跨实体蒙皮、页片段、未登记组件或描述符无法无损重建的列同样阻止动态行休眠。常驻层保持不变。 |
| 保存和恢复 | 变换、边界、资源、光源、渲染标志、玩法标签名和登记过的组件进入快照。仿真域在唤醒后由各系统重新激活。原来的 `custom_state` 仍归原槽。 |
| 分帧和失败 | 创建与存档分别受 `max_spawns_per_frame` 限制，和蓝图共用过渡数及提交时间预算。满池先交换，再尝试直接存到不需要驻留的目的区。额度用尽保留脏行到下一帧。恢复前检查解码器和可用块。失败保留原记录，修复后可重试。 |

对可独立重建的表列和稀疏列，先设存储策略，再用 `world.register_streamed_component::<T>("game.health.v1")?` 登记实现 Serde 的类型。重复登记相同名称与类型是幂等操作，重名或同类型改名返回错误。名称包含结构版本，值不得含跨世界句柄。需要长期持有的对象自行管理生命周期。层级、插件私有对象和运行时闭包没有通用存档语义。

`world.persistence()` 给出已经保存的差分和休眠记录。游戏需要在活跃区保存进度时使用 `world.snapshot_persistence()?.to_bytes()?`，它还会收集可休眠的活动行。加载时先初始化相同资源与组件规则，再调用 `world.load_persistence(WorldPersistenceStore::from_bytes(&bytes)?)?`，随后加载区块。已有动态行或冲突源层会使动态存档安装失败。磁盘保存时机和落盘位置由游戏决定。显式 `despawn`、`unload_chunk` 和替换蓝图与自动远离有不同语义。永久销毁蓝图行使用 `record_authored_destroyed`。

`world.persistence_mut()` 返回受世界约束的 `PersistenceEditor`。追加运行时行或记录变更沿用原方法，`mark_destroyed`、`clear_chunk` 和 `clear_all` 需要用 `?` 处理冲突。销毁活跃蓝图行用 `record_authored_destroyed(id)`。清空运行时槽前要让该层的驻留行和已跨区的晋升行退役。全量清空会先核对所有相关区，再统一修改。要替换完整存档请走 `load_persistence`，它会先检查新存档中的销毁标记和运行时槽是否与现存实体冲突。独立的 `WorldPersistenceStore` 可以在安装前离线编辑。

#### 跨区软引用

[身份解析](../../crates/engine-world/src/world/identity.rs)适用于同一项目存档及其匹配的蓝图目录。对来自蓝图或存档槽的实体，`World::persistent_id` 取原区、层、槽与代次，晋升和跨区不改身份。直接生成的可流送动态实体默认不分配键。项目可以用 `bind_actor_identity(entity, namespace, object)` 绑定存档内唯一的键，重绑同一键幂等，其他活跃或休眠对象占用时返回错误。永久删除后，项目应避免把旧引用持有的键分给新对象。

长期引用用 `EntityRef::from(key)` 构建，`resolve(&world)` 先复核世界和活实体代次。未命中时查晋升表、休眠索引或原区的对应层。返回 `Resident(id)` 时仍需核对 `is_entity_activated`。其余状态为休眠及目的地、原区未发布、永久销毁或无匹配身份。软引用不会触发读盘、阻止休眠或取代关系约束。存档只写身份，运行时句柄不落盘。

[差分存档](../../crates/engine-world/src/persistence.rs)写版本 2，兼容读取版本 1 和旧单表，旧数据的代次从零开始。重装同坐标蓝图会推进该区的原始层和存档运行时层代次，清空含运行时槽的差分只推进后者。删除钩子读取旧代次，延迟命令等新来源和索引安装后再运行。代次随存档保存，`clear_chunk` 与 `clear_all` 清理内容时保留代次，防止同槽复用使旧引用复活。活动来源冲突时安装失败。直接绑定的键保存在休眠记录的保留组件 `world.actor-identity.v1` 中，加载时重建反向索引。

`ecs.stats` 输出休眠总数、本帧存入与恢复数、本次扫描因依赖保留的数量。最后一项随本次扫描更新。用[往返、静止视图与满池测试](../../crates/engine-world/src/world/partition/actors/tests.rs)复现。

#### 查询与回收

`query_activated_batches<T>` 仅返回表列的连续实体与值切片，在单次只读遍历中复用相邻同坐标页的驻留判定。需要兼容稀疏组件时使用 `query_activated<T>`，还需变换和边界时使用 `query_activated_spatial<T>`，按实际空间块复用区块原点。构建阶段按内置签名把列写入私有页，预填位置但不开放句柄，发布才赋变更刻度并允许按代次查询。取消与卸载都会释放组件值，每种签名最多缓存 8 个清空的载荷页，单行页不缓存。`PageStats.page_slots` 包含保留稳定行址的目录空洞。稀疏叶最后一个槽清空即释放，目录收回空尾。详见[实测与限制](../validation.md)。

ECS 存储策略、关系、钩子与多消费者消息的跨模块协议总览见[接口契约](../contracts-and-interfaces.md)；本模块关键运行不变量如下：

- **三态流式驻留与查询语义（`ChunkResidency`）**
  - `Unloaded` 区块尚未发布；`Loaded` 已发布实体与组件，常规查询可读，渲染和模拟需遵守驻留状态；`Activated` 挂载 `FastGeoPage`（主区块用标签 `0`，叠加层用独立非零标签）并广播 `ResidencyEvent`。后两态切换无需读盘或重建实体，但收集通知与撤销活动仍有逐实体成本。
  - `World::query_activated<T>` 对表列按页所属区块筛选（运行时页直接参与），稀疏列按实体驻留检查；`query_active` 使用独立仿真域掩码 `SystemActivity`。可用 `cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell mesh` 验证两种驻留查询实体顺序与中位耗时。
  - `World::spatial_sample` 通过单次代次检查只读返回位置、旋转、边界半径、标签和仿真域（常驻实体保留双精度坐标，常规区块由局部变换恢复）。
- **静态聚合网格绕序（[`src/static_scene/aggregate.rs`](../../crates/engine-world/src/static_scene/aggregate.rs)）**　按完整三角形读取索引并统一加目标顶点基址，镜像变换按行列式符号反转绕序。每个源网格独立处理，尾部不足三项的索引不与其他网格拼接成面。
- **差分持久化与暂存续建**
  - 同步发布与分帧构建共用 `SourceRows` 和 `prepare_row`。原始明细、共享行和运行时存档行使用独立槽号空间（`2`、`3`、`4`），`Layer::Runtime` 复用明细空间块。晋升实体保留原区块与槽位，原区块重载时跳过仍在场或已休眠的晋升实体；`persisted_custom_state` 按原槽读取，`record_authored_state` 从当前可见性、阴影与几何模式组件还原存档标签。
  - `WorldPersistenceStore` 按坐标保存 `Arc<ChunkDelta>`。同步发布期间只共享当前区块的存档。分帧 `Build` 在帧间仅保留弱引用和运行时行号范围，实际消费时才复制单行描述，避免全量复制名称。每批新构建校验一次[存档差分](../../crates/engine-world/src/persistence.rs)，无效坐标、姿态、常驻标签或无限光源在分配目标块和替换旧层前被拒绝。`Arc::make_mut` 修改、删除或新增存档均使弱引用失效，即使剩余行数相同也会取消隐藏构建并重读（其他区块的变更不中断本次加载）。
- **静止视图早退与 HLOD 索引**　`StreamPlan::quantized_hash` 包含视口高、宽高比、视场角焦距、相机方向与其他流式源（关闭方向量化时用归一化方向三轴位值）。HLOD 直接查询按 `(z, x, y)` 排序的 `StreamIndex`，对小范围逐行二分定位。
- **组件注册、只读延迟钩子与逆向索引**
  - 声明 `require` 时检查直接和传递环；生成描述符的内置列固定使用表存储，首次写表或分配稀疏池后禁止更换存储策略（`insert_sparse` / `register_sparse` 同步选用稀疏存储）。`query_filtered` 按最小必选稀疏池切片遍历，无必选列时从已发布空间块枚举。
  - 单实体销毁与整区回收均在移除空间行和组件页前调用 `OnRemove`。`collect_cell_remove_hooks` 按原型签名筛出带移除钩子的列（区分自有页与共享运行时页），稀疏组件仅检查非空且带钩子集合；两类存储均无候选时整块跳过预扫描，命中时保持块与行顺序（每行先原型列后稀疏组件）。重载蓝图仅回收原始空间块，已迁出进入运行时页的实体按当前空间位置卸载。
  - 最外层结构作用域退出后先按 FIFO 排空 `HookQueue` 再排空观察者直至双方清空（每轮冻结起点队列长度，超过 `65,536` 轮显式报错，同批合法关系退役可超 `65,536` 条）。常用的父子边移除、场景图同步与单实体操作直接放入同一队列，与自定义闭包交错执行。常规调用复用空队列，排空后超过 8,192 项容量的缓冲直接释放。
  - `Children`、`BoneSocketChildren`、`SkinChildren` 32 项以内用短向量查重，第 33 项起建立带完整 `EntityId` 的槽位索引，缩至 16 项释放（`World::children` 仍按 `SceneGraph` 双向兄弟链遍历）。
- **多消费者消息与自适应并行门控（`WaveCost`）**　`MessageCursor<M>` 支持多消费者独立推进与 `messages_missed` 溢出检测。`WaveCost` 为 `Schedule::run_typed_region`（及 `engine-sim` 的 `WorldSystemGraph`）提供 EMA 并行门控，少于两个工作槽时就地执行，前 3 次及此后每 64 次采样探测并行成本，其余轮次按估计收益与派发开销决策。

#### 流送成本与预算边界

`cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell linked` 将十万实体挂至同一常驻父级后逐块回收并校验子链，与同参数 `mesh` 对照 `retirement_ms` 与 `slowest_cell_ms` 可分离密集关系的退场成本。

- **异步读队列与载荷计量（`StreamQueue`）**　`World::register_chunk_file(coord, file, info)` 接收可选 `CellFileInfo`。异步队列仅服务冷来源，上限 32 项、预留 512 MiB（单项超限拒绝异步调度），文件按 `max(file_bytes, decoded_bytes)` 预留（无 `chunks[].info` 时回退文件长度）。每轮先重置在途和已就绪项的需求标记，即使上轮部分入队后失败也不会挤占本轮名额。入队前按总预留和数量优先取消本轮未申请且优先级更低的任务。I/O 工作线程解码后通过 `IoTicket<(CellRows, u64)>` 回传实际逻辑载荷字节（内存蓝图仅计复制行与名称，共享几何不重复计费），游戏线程分别在 `pending_read_bytes` 和 `ready_bytes` 记账。已进入 `Build` 的原始载荷继续计入 `ready_bytes` 与新请求准入预算，发布或取消才释放。32 项限制针对待取的异步队列，另有至多一个分帧构建。无精确元数据时，解码后修正估算，超出单项上限返回错误。分配器余量、临时缓冲和目标列页另计。
- **帧提交与同步刷新**　每帧依次收集候选、调整优先级并按预算提交（多层世界按内容包围盒算距离）。`Build::step` 在隐藏块、列页和未存活的位置项中准备数据。发布和取消共用块内的实体列。每 32 个源行检查一次时间，达到 `max_spawns_per_frame` 或 `commit_budget_ms` 后转入后续帧。即使已经准备完全部行，时间不足时也可延后整层发布。`Build::publish` 一次性完成句柄发布、页挂接与通知。同步刷新复用在途请求与部分构建结果，碰撞阻塞加载会越过普通帧预算。
- **大层退役**　普通预算帧将整层发布、开关与回收的总行数另计，以 `max_spawns_per_frame` 为软上限。每轮允许首个超大层完整提交，单次钩子和整层发布仍可能超时。超大活跃层远离时先降到 `Loaded`，后续帧复核需求才回收。回头可复用同一批句柄。迟到的激活写入不能让预载层参与模拟。直接生成和已晋升的运行时行不受原区开关影响。满池、需要立即为新层腾出空间的压力路径和显式卸载直接回收。
- **稳定视角早退与计数语义**　跳过候选重算需同时满足连续预算帧、无延迟转换、无在途/待提交请求、无暂存构建、无保留倒计时与无待推进 HLOD 交接。进入重算即清除旧视角缓存，本轮正常返回前才记录新视角。若传送途中已卸载原区、新区读取失败，返回原区时会重新申请缺失的内容。`StreamIndex::visit` 归并 `retention_active`，仅当计时器抬高需求驻留等级时继续推进。`SpatialStore` 增量维护 `activated` 与 `loaded`（含纯运行时区块），`StreamIndex::unloaded` 为蓝图总数减已驻留蓝图数，三项之和未必等于蓝图总数。

### 视角、切换与预热

[视野规划](../../crates/engine-world/src/streaming/view.rs)在接近俯视或仰视时逐渐收缩朝向影响，结合速度和视角预测调整加载优先级。变焦、反向移动、附加来源与滞留到期都可能让静止位置需要重新计算。

`stream_multi_view` 逐视口接收位置、权威点、预测点和镜头。合并驻留需求时取最高状态，碰撞保护检查各权威点。[HLOD 根节点](../../crates/engine-world/src/representation/roots.rs)按各视口的范围剔除，两个远距视口间的空白区域无需扫描。共享切面须满足各自的投影误差，预热取最大投影尺寸。

[预测提前量](../../crates/engine-world/src/world/partition/timing.rs)只采样成功异步发布到 `Activated` 的冷层，使用最近 32 个连续视图帧内的请求时间计算延迟，最多保留 32 个样本。至少 4 个样本时取 P95，下限为 `lookahead_s`，上限为其两倍，距离仍受相机预测上限约束。零值关闭预测。切镜、帧号跳变、同步加载和连续两秒没有新样本会清空历史。阻塞刷新和单纯预载不入样。

[选择器](../../crates/engine-world/src/representation/visitor.rs)同时检查距离与投影像素误差。细化前核对目标区域是否已激活，以及选择的几何能否覆盖原切面。GPU 未就绪时短暂保留旧侧并预热新侧，超时策略由 `warmup_frames` 指定。镜头切换与视角变化也要重算待退场的子树。

**烘焙远景代理的 CPU 预算**　`StreamingConfig.hlod_cache_bytes` 默认为 128 MiB，`hlod_cache_idle_frames` 默认为 120，两个值均可为 0。缓存只计 `static.rpack` 已解码网格的几何数组容量，同一网格供多页使用只计一次。先按最后离开需求集的顺序淘汰，低于预算时仍会回收达到闲置窗口的项。正在显示、预热、淡出或随快照提交的网格保持可用，超额会在后续帧重试。可从 `StaticScene::archive_stats` 和控制台 `stream.stats` 查看驻留与超额。仅在离线校验和烘焙时用 `prepare_for_bake` 要求全量驻留。

目录安装时构建网格到页号的反向索引。运行中重装选择索引会核对页数并恢复全部冷热位，清除上个索引的完成标记。显卡只发送增减量，所以同一目录沿用 GPU 已驻留集合，替换整个目录时重新确认。冷标记与 GPU 驻留分开。安装或逐出代理仅修改对应页，稳定视角直接复用已完成的需求集，未完成请求、闲置计时仍推进。冷页先显示原始覆盖，重访按保留的归档偏移重新校验并解码。元数据、原始行、异步通道和显存单独管理。未烘焙的内存场景没有重读来源，不用这个预算逐出原始几何。

[仿真 LOD](../../crates/engine-world/src/lod_buckets.rs)按可见性和距离分桶，执行分层硬配额、晋升滞回与更新错峰。它独立于渲染代理的选择。

## 修改与扩展

稳定且高频扫描的组件放表列，频繁增删且只附着少量实体的组件可用稀疏存储。只读批处理首选 `query_activated_batches`，需要兼容稀疏列时用 `query_activated`。改迁移先核对源槽、晋升标记、尾行回填、块版本和被回填实体的位置索引。不要按物理行号保存跨帧身份。

| 症状 | 先沿哪条路径检查 |
| --- | --- |
| 跨区后找不到实体或重复 | [空间迁移](../../crates/engine-world/src/world/spatial.rs) → [激活与休眠](../../crates/engine-world/src/world/partition/actors.rs) → [持久索引](../../crates/engine-world/src/persistence/dormant.rs) |
| 读到半个区块或撤销后不回收 | [分帧构建](../../crates/engine-world/src/world/partition/build.rs) → [发布与退役](../../crates/engine-world/src/world/partition/stream.rs) |
| 查到旧行或写入冲突 | [类型化过滤](../../crates/engine-world/src/ecs/query_typed.rs) → [按行借用](../../crates/engine-world/src/ecs/select.rs) → [调度读写声明](../../crates/engine-world/src/ecs/schedule.rs) |
| 远景空洞或代理不退役 | [代理载入](../../crates/engine-world/src/static_scene/archive.rs) → [表示选择](../../crates/engine-world/src/representation.rs) → [交接权重](../../crates/engine-world/src/static_scene/handoff.rs) |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-world`。

重复取消、重载、边缘抖动与满池跨区，核对旧代次失效、关系保留、已发布行数、空闲块和缓存页上限。运行 `cargo run --release --locked -p engine-world --example migration_bench`，并用 [分区基准](../validation.md) 分开量收敛、提交 P95、卸载与查询。

[灯光提取](../../crates/engine-sim/src/extract/lights.rs)使用 `query_activated_spatial<T>` 联合读取空间数据，[物理激活](../../crates/engine-sim/src/simulation/bodies/activity.rs)调用 `query_activated<T>`。稠密组件可以按整页跳过未激活区块，稀疏组件仍需逐行过滤。基准先核对实体与顺序，再比较 `page_us` 与 `row_us`。FastGeo 不计入 ECS 行。

`pending_read_bytes` 积压时查 I/O 和解码。`ready_bytes`、`pending_builds` 或 `deferred_transitions` 上升时看提交预算、钩子与整区发布。另查 `blocking_flushes`，单次加载收敛不代表重复进入时的等待上界。

`StreamingStats` 分别报告隐藏构建、发布、开关、回收的 `stage_ms`、`publish_ms`、`toggle_ms`、`retire_ms`。对照 `staged_entities`、`published_entities`、`toggled_entities`、`retired_entities` 定位峰值。分帧构建行和最终发布行可能属于同一实体，不能累加成独立实体总数。

参阅 [engine-core](engine-core.md) · [engine-jobs](engine-jobs.md) · [engine-render-core](engine-render-core.md)。
