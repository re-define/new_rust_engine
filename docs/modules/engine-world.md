# `engine-world` — 流式世界、组件存储与跨区迁移

- **Crate 路径**　[`crates/engine-world`](../../crates/engine-world/Cargo.toml)
- **实现入口**　[world/partition/stream.rs](../../crates/engine-world/src/world/partition/stream.rs) · [world/partition/build.rs](../../crates/engine-world/src/world/partition/build.rs) · [world/spatial.rs](../../crates/engine-world/src/world/spatial.rs) · [ecs/pages.rs](../../crates/engine-world/src/ecs/pages.rs) · [ecs/archetype/world_ops.rs](../../crates/engine-world/src/ecs/archetype/world_ops.rs)

## 职责与边界

世界持有实体、组件、空间块和驻留状态。仿真系统读写这些数据，提取器只读取已发布的行。空间块负责位置和回收归属，原型页负责连续访问可选组件，两套索引各有用途。

## 数据流与生命周期

[prepare_for_bake](../../crates/engine-world/src/static_scene/archive/streaming.rs)只用于离线校验与烘焙。它主动读取所有冷聚合网格，复用按需路径的长度、CRC 和几何检查，并发布到 CPU 资产注册表。实时帧仍根据可见和预热需求调用 `prepare`，不会为导出而改变驻留预算。

从候选区块申请读取，分批把行写入隐藏块与列页，再原子发布句柄和驻留事件。卸载时先处理删除钩子和关系，再释放行、页与块。正在移动的实体先写姿态，在迁移屏障统一决定是否更换空间归属。

### 内存布局与所有权

#### 64 KiB `SpatialBlock` SoA 布局（`block_soa.rs`）

每个 `WorldMemoryArena` 物理块固定 `65,536 B`，最多容纳 **`BLOCK_ENTITY_CAPACITY = 816`** 行，所有 SoA 列首地址按 64 B 缓存行对齐（完整字节偏移表见[数据结构与 ABI](../data-structures-and-abi.md)）。`BlockHeader.archetype_id` 区分 `0`（动态/晋升）、`1`（`AUTHORED`）与 `2`（`SHARED`）；删除行采用 `swap_remove_row` 保持稠密排列，修改仿真活跃位通过 `block_metadata_mut` 避免触发渲染块 `version` 递增。

#### 32 KiB `Archetype` 页、`.wcell` v4 与 `FastGeo`

- **32 KiB `Archetype` 页容量公式**　设单行字节数 $B_{\text{row}} = 8 + \sum_k (\operatorname{sizeof}(T_k) + 16)$，每页行数取不超过 32 KiB 的最大 2 的幂：
  $$N_{\text{raw}} = \operatorname{clamp}\!\left(\left\lfloor \frac{32768}{B_{\text{row}}} \right\rfloor,\ 1,\ 512\right), \qquad \text{capacity} = 2^{\lfloor \log_2 N_{\text{raw}} \rfloor}$$
  流式区块页存于 `cells: HashMap<IVec3, Owner>`，动态实体存于 `runtime: Owner`；区块卸载调用 `retire_cell(coord)` 整页回收。
- **`.wcell` v4 二进制格式（`streaming/cell.rs`）**　72 B 头部（24 B 文件头 + 4 槽层目录 `[shared, legacy_proxy, detail, fast_geo]`，详见[数据结构与 ABI](../data-structures-and-abi.md)）。v4 冷加载仅按偏移读取并校验槽 `0`、`2`、`3`，跳过保留槽 `1`。
- **`FastGeoStaticCluster`（`fast_geo.rs`）**　零 ECS 实体聚合静态网格实例与代理碰撞体。物理句柄只在挂载同步时分配，v3 文件中的旧编号读取后丢弃。`FastGeoTransformMode::Auto` 优先使用相对区块水平中心的 44 B FP32 实例，逐实例校验往返误差 $\le 0.05\text{ cm}$，超限簇升级为 64 B FP64（布局见[数据结构与 ABI](../data-structures-and-abi.md)）。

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

`ecs.stats` 输出休眠总数、本帧存入与恢复数、本次扫描因依赖保留的数量。最后一项随本次扫描更新。用[往返、静止视图与满池测试](../../crates/engine-world/src/world/partition/actors/tests.rs)复现。

#### 查询与回收

`query_activated_batches<T>` 仅返回表列的连续实体与值切片，在单次只读遍历中复用相邻同坐标页的驻留判定。需要兼容稀疏组件时使用 `query_activated<T>`。构建阶段按内置签名把列写入私有页，发布才赋变更刻度和位置索引。取消与卸载都会释放组件值，每种签名最多缓存 8 个清空的载荷页，单行页不缓存。`PageStats.page_slots` 包含保留稳定行址的目录空洞。稀疏叶最后一个槽清空即释放，目录收回空尾。详见[实测与限制](../validation.md)。

ECS 存储策略、关系、钩子与多消费者消息的跨模块协议总览见[接口契约](../contracts-and-interfaces.md)；本模块关键运行不变量如下：

- **实体空间迁移与原位可见性**　流式行首次跨区块时经 `PromotedActor` 转入运行时组件页，后续迁移只搬移空间行（启用 `chunk_height_m` 时 Y 轴同样按迁移滞回距离判断越界）。`World::set_visible(id, visible) -> bool` 与 `World::is_visible(id)` 直接读写 `VisibilityComponent`，状态未变时提前返回不触发 ECS 变更刻度，渲染提取据此剔除实体。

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
- **帧提交与同步刷新**　每帧依次收集候选、调整优先级并按预算提交（多层世界按内容包围盒算距离）。`Build::step` 将新实体留在未发布块与页内，每 32 个源行检查一次时间，达到 `max_spawns_per_frame` 或 `commit_budget_ms` 后转入后续帧，`Build::publish` 一次性完成句柄发布、页挂接与通知。同步刷新复用在途请求与部分构建结果，碰撞阻塞加载会越过普通帧预算。
- **稳定视角早退与计数语义**　跳过候选重算需同时满足连续预算帧、无延迟转换、无在途/待提交请求、无暂存构建、无保留倒计时与无待推进 HLOD 交接。进入重算即清除旧视角缓存，本轮正常返回前才记录新视角。若传送途中已卸载原区、新区读取失败，返回原区时会重新申请缺失的内容。`StreamIndex::visit` 归并 `retention_active`，仅当计时器抬高需求驻留等级时继续推进。`SpatialStore` 增量维护 `activated` 与 `loaded`（含纯运行时区块），`StreamIndex::unloaded` 为蓝图总数减已驻留蓝图数，三项之和未必等于蓝图总数。

### 计算方法与适用条件

#### 俯仰极点平滑扇形流式增益与速度-视角调制优先级（`streaming/view.rs`）
- **极点连续过渡**　将垂直半视场投影到水平面 $\text{front} = \|\mathbf{d}_{xz}\| - |d_y|\tan(\frac{\text{fov}_y}{2})$，通过 $t = \operatorname{clamp}(6\cdot\text{front}, 0, 1)$ 的平滑阶跃 $g_{\text{omni}} = 1 - t^2(3 - 2t)$ 在俯视/仰视极点无突变展开为全向圆盘覆盖，避免俯视相机视锥退化漏块。
- **紧急度排序键**　设合成运动轴 $\hat{\mathbf{m}} = \operatorname{normalize}(\hat{\mathbf{f}}_{xz} + \widehat{\mathbf{v}_{xz}})$，区块最近点到源向量为 $\mathbf{u}$：
  $$r_d = \operatorname{clamp}\!\left(\frac{\|\mathbf{u}\|^2}{R_{\text{shape}}^2},\ 0,\ 1\right), \quad r_\theta = \frac{1}{2}(\hat{\mathbf{m}}\cdot\hat{\mathbf{u}}) + \frac{1}{2}, \quad P_{\text{sort}} = r_d \cdot r_\theta$$
  正前方来向区块（$\hat{\mathbf{u}} = -\hat{\mathbf{m}} \Rightarrow P_{\text{sort}} = 0$）获得最高 I/O 调度优先级。

#### HLOD 像素误差裁剪与 5 帧双向 GPU 预热门控（`representation.rs`）
- 层级 $L$、几何误差 $e_m$ 的 HLOD 节点合并距离阈值为（焦距像素因子 $f_{\text{px}} = \frac{H_{\text{px}}}{2\tan(\text{fov}_y/2)}$）：
  $$D_{\text{cutoff}} = \max\!\left(D_{\text{aggregate}}\cdot 2^L,\ e_m \cdot \frac{f_{\text{px}}}{E_{\max\_\text{px}}}\right)$$
- **双重防破洞门控**　① 细化目标覆盖的任一 128 m 世界区块尚未 `Activated` 时锁定父级 HLOD。② 目标切口对应的 GPU 网格/贴图页尚未全部驻留时，维持旧切口倒计时最多 `warmup_frames = 5` 帧，同时向 `.ndag` 与 SVT 注入预热屏幕像素需求 $\text{ScreenSize} = \operatorname{clamp}(\frac{2r}{d}f_{\text{px}}, 1, 2048)$。

**烘焙远景代理的 CPU 预算**　`StreamingConfig.hlod_cache_bytes` 默认为 128 MiB，`hlod_cache_idle_frames` 默认为 120，两个值均可为 0。缓存只计 `static.rpack` 已解码网格的几何数组容量，同一网格供多页使用只计一次。先按最后离开需求集的顺序淘汰，低于预算时仍会回收达到闲置窗口的项。正在显示、预热、淡出或随快照提交的网格保持可用，超额会在后续帧重试。可从 `StaticScene::archive_stats` 和控制台 `stream.stats` 查看驻留与超额。仅在离线校验和烘焙时用 `prepare_for_bake` 要求全量驻留。

目录安装时构建网格到页号的反向索引。运行中重装选择索引会核对页数并恢复全部冷热位，清除上个索引的完成标记。显卡只发送增减量，所以同一目录沿用 GPU 已驻留集合，替换整个目录时重新确认。冷标记与 GPU 驻留分开。安装或逐出代理仅修改对应页，稳定视角直接复用已完成的需求集，未完成请求、闲置计时仍推进。冷页先显示原始覆盖，重访按保留的归档偏移重新校验并解码。元数据、原始行、异步通道和显存单独管理。未烘焙的内存场景没有重读来源，不用这个预算逐出原始几何。

#### O(N) 250 桶硬配额仿真 LOD 与错峰变步长调度（`lod_buckets.rs`）
- Pass 1 按距离将实体统计进可见直方图 `visible_buckets[3][250]` 与视锥外直方图 `off_frustum_buckets[3][250]`；在每档 `lod_max_count[tier]` 配额下优先满足视锥内由近及远的实体，超额时收缩该层截止半径并将视锥外配额压零。
- Pass 2 施加向内晋升滞回因子 $1 - \frac{\text{hysteresis\_pct}}{100}$；新入场实体按 `splitmix64(entity_id)` 打散初始相位，每次 Tick 后下一周期取 $T_{\text{tier}}(1 + \text{jitter})$（$\text{jitter} \in [-10\%, +10\%]$），避免整块激活时同帧算力共振。

## 修改与扩展

稳定且高频扫描的组件放表列，频繁增删且只附着少量实体的组件可用稀疏存储。只读批处理首选 `query_activated_batches`，需要兼容稀疏列时用 `query_activated`。改迁移先核对源槽、晋升标记、尾行回填、块版本和被回填实体的位置索引。不要按物理行号保存跨帧身份。

### 源码导览

```text
crates/engine-world/src/
├── lib.rs                      # 顶层公共符号导出
├── block_soa.rs                # 64 KiB SpatialBlock 内 64 B 对齐 SoA 列布局 (最多 816 实体/块)
├── fast_geo.rs & fast_geo/     # FastGeoStaticCluster (Auto FP32/FP64), FastGeoCollider, registry.rs, transform.rs 与 tests.rs
├── representation.rs           # RepresentationIndex 后序 HLOD 树、配置校验与 GPU/归档驻留状态
│   ├── roots.rs                # KD 分组 HLOD 根节点空间索引
│   ├── visitor.rs              # 后序像素误差裁剪、预热尺寸计算与 5 帧双向 GPU 预热门控遍历器
│   └── tests.rs                # 5 帧双向预热门控与 HLOD 切换单元测试
├── data_layers.rs              # DataLayerManager 3 态运行时内容叠加层 (page_tag 0x4000_0000+)
├── persistence.rs & persistence/ # WorldPersistenceStore 区块增量、dormant.rs 休眠记录及 tests.rs
├── lh_grid.rs                  # LooseHierarchicalGrid 0.25 悬挑容差多级松散层级网格
├── lod_buckets.rs & lod_buckets/ # LodBucketScheduler O(N) 250 桶硬封顶与 ±10% 错峰变步长仿真 LOD (含 tests.rs)
├── spatial_hash.rs             # SpatialHashGrid 2D XZ / 3D 空间哈希与 SpatialIndexed 自动钩子
├── static_scene.rs & static_scene/ # 不可变静态页 StaticScene、Cluster-LOD HLOD 归并 (上限 32,768 三角) / archive v5 缓存与 0.15s 可逆 Handoffs
│   ├── build.rs                # 源区块分流、静态原始页构建
│   ├── aggregate.rs & aggregate/cache.rs # HLOD 归并与简化结果缓存
│   ├── archive.rs & archive/    # 磁盘目录、静态页 streaming.rs 与 tests.rs
│   └── handoff.rs & handoff/    # 过渡权重与交接 tests.rs
├── scene_graph.rs              # 双链表兄弟 O(1) 摘除与拓扑深度维护的 SceneGraph
├── light.rs                    # 7 类光源 LightKind 与 LightComponent
├── world.rs                    # World 主门面与核心构造/状态访问
│   ├── dynamic.rs              # 动态描述符、组件编解码、快照与句柄再绑定
│   ├── entity_ops.rs           # spawn/despawn/retire_entity、世界变换、可见性 set_visible/is_visible、仿真域活跃与标签写入
│   ├── registry.rs             # 32 B EntityLocation 与代际 EntityRegistry
│   ├── spatial.rs & spatial/   # SpatialStore 增量驻留计数、64 KiB 块分配、滞回迁移与 PromotedActor 晋升
│   ├── hierarchy.rs            # ChildOf / BoneSocketAttachment 挂载与单趟拓扑深度变换传播
│   ├── inspect.rs              # 块/实体遍历器与 Studio UI 区块网格摘要
│   └── partition.rs & partition/ # WorldPartition、SourceRows、build.rs 多帧暂存、actors.rs 动态休眠与恢复、stream.rs 驻留状态与 HLOD 交接
├── streaming.rs & streaming/   # 流式配置与源定义 (含 tests.rs)
│   ├── activation.rs           # SimulationDomain 与 SystemActivity 独立仿真域激活掩码
│   ├── cell.rs                 # .wcell v1-v4 二进制分层编码、CRC32 校验与按需冷加载
│   ├── source.rs               # 区块目录、内容边界校验与解码载荷估算
│   ├── index.rs                # StreamIndex 的 Z/X/Y 排序索引、LooseHierarchicalGrid 联合候选集与驻留保留计时
│   ├── queue.rs                # StreamQueue 异步 IoPool 读取队列 (MAX_PENDING=32，支持提权与抢占取消)
│   └── view.rs & view/         # StreamView 俯仰极点平滑扇形增益、量化位姿哈希与滞留计时
│       └── demand.rs & tests.rs # 三态驻留需求评估、速度调制优先级与视图覆盖单元测试
└── ecs.rs                      # ECS 核心容器与 16 B 对齐线性字节带 Commands（跨帧容量复用）
    ├── archetype.rs & archetype/ # Column, Packed(512位脏掩码+last_added+ComponentTicks), PageContentionMask, Table (world_ops.rs, tests.rs)
    ├── pages.rs                # 32 KiB 分页 Archetype (流式 Cell 页与 Runtime 页隔离, ActivityMasks, RowMask)
    ├── presentation.rs         # 内置组件与 7-bit 组合签名 O(1) 预建表缓存 (spawn_tables: [usize; 128])
    ├── bundle.rs               # 1..=6 元组 Bundle 单次迁移写入
    ├── changes.rs              # 全局单调 change_tick 与每组件 4,096 容量移除环形日志 Removed
    ├── sparse.rs & sparse/     # 二级 256 槽分页 SparseSet<T> 零原型迁移存储
    │   └── world_ops.rs        # SparseStorage 容器与 World 稀疏组件增删查改接口
    ├── metadata.rs             # StoragePolicy, 传递防环 requires, 延迟 HookQueue 与 ComponentRegistry
    ├── relationship.rs         # Relationship / RelationshipTarget、内置逆向边索引、ForeignRelationshipSpec
    ├── events.rs               # StructuralEvent 与 8,192 容量统一出口 StructuralEventBus
    ├── messages.rs             # MessageBus / MessageCursor<M> 双 Epoch 消息通道与 ObserverRegistry
    ├── resources.rs            # 单例资源 Resources 与惰性写刻度守卫 ResMut<R>
    ├── query_typed.rs & query_typed/ # Added<T>, Changed<T>, With<T>, Without<T>, WorldFilter 与 WorldFetch 组合查询
    │   └── delta.rs            # RemovedEvents、ComponentDelta<T> 与 World 过滤查询执行入口
    ├── select.rs & select/     # 别名安全稀疏批量可变借用 select_mut / select_pair_mut / select_pair_with_mut 与 column_reader (支持 Table 与 Sparse)
    └── schedule.rs             # 10 阶段 Phase, SystemSet, 自适应 WaveCost 并行门控与读写冒险图编译
        ├── query.rs            # QueryBuilder 与页视图 PageView (含行级 matching_indices / contention_words)
        └── execute.rs & execute/ # 基于 ScopedJobGraph 的无波次屏障并行 DAG 执行器
            └── views.rs & tests.rs # 按页不交 PageView 组装、行级刻度/稀疏过滤与调度执行单元测试
```

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-world`。

重复取消、重载、边缘抖动与满池跨区，核对旧代次失效、关系保留、已发布行数、空闲块和缓存页上限。运行 `cargo run --release --locked -p engine-world --example migration_bench`，并用 [分区基准](../validation.md) 分开量收敛、提交 P95、卸载与查询。

[灯光提取](../../crates/engine-sim/src/extract/lights.rs)和[物理激活](../../crates/engine-sim/src/simulation/bodies/activity.rs)调用 `query_activated<T>`。稠密组件可以按整页跳过未激活区块，稀疏组件仍需逐行过滤。基准先核对实体与顺序，再比较 `page_us` 与 `row_us`。FastGeo 不计入 ECS 行。

`pending_read_bytes` 积压时查 I/O 和解码。`ready_bytes`、`pending_builds` 或 `deferred_transitions` 上升时看提交预算、钩子与整区发布。另查 `blocking_flushes`，单次加载收敛不代表重复进入时的等待上界。

### 关联文档

- 64 KiB `WorldMemoryArena` 与基础类型：[engine-core.md](engine-core.md)
- 无波次屏障 DAG 任务系统：[engine-jobs.md](engine-jobs.md)
- 跨模块接口与 ECS 契约总表：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
- 渲染快照与静态 HLOD 交接：[engine-render-core.md](engine-render-core.md)
