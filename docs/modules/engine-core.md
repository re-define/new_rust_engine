# `engine-core` — 实体句柄、内存池与帧时钟

- **Crate 路径**　[`crates/engine-core`](../../crates/engine-core/Cargo.toml)
- **实现入口**　[arena.rs](../../crates/engine-core/src/arena.rs) · [handles.rs](../../crates/engine-core/src/handles.rs) · [system_graph.rs](../../crates/engine-core/src/system_graph.rs) · [time.rs](../../crates/engine-core/src/time.rs)

## 职责与边界

世界、仿真和工具在这里约定句柄、时钟、标签与系统依赖。实体存活由世界注册表决定，GPU 资源生存期由渲染后端决定，基础类型不持有这两类对象。

## 数据流与生命周期

[EngineClock::cut_camera_now](../../crates/engine-core/src/time.rs)只在已推进的本帧标记切镜。晚于时钟计划的跟随相机可以在提取前使用它，时钟与快照都以当前帧号作为新历史起点，既有步数和游戏时间不变。同帧重复请求结果相同。

一次变换写入先用实体索引和代次找到行，再访问所在块。块池只发放已初始化的物理块，归还时核对分配位。帧开始时由 `EngineClock` 统一给出游戏增量与固定步范围，消费端共享同一个决定。

### 内存布局与所有权

`EntityId`（8 B，`INVALID = { u32::MAX, 0 }`、`to_u64() = (generation << 32) | index`）、`AssetHandle<T>`（8 B，`PhantomData<fn() -> T>` 无需 `T: Copy + Send + Sync`）与 `Transform`（40 B 无填充）的跨模块布局见[数据结构与 ABI](../data-structures-and-abi.md)。代次最高位为零的槽归 ECS，达到 `0x7fff_ffff` 后退役。代次最高两位为 `10` 的句柄用于 FastGeo 视觉列，为 `11` 的句柄用于静态碰撞。后两种均不占用实体槽。

| 类型 | 布局 / 大小 | 字段偏移、位级编码与内存不变量 |
| :--- | :---: | :--- |
| `BlockHeader` | `#[repr(C, align(64))]` · **64 B** | 位于每个 64 KiB 块首条缓存行（`0..64`）：`block_id: BlockId` (`+0`, 4 B)、`chunk_slot: u32` (`+4`, 4 B)、`archetype_id: u32` (`+8`, 4 B)、`count: u16` (`+12`, 2 B)、`capacity: u16` (`+14`, 2 B)、`version: u64` (`+16`, 8 B)、`_reserved: [u64; 5]` (`+24..64`, 40 B) |
| `WorldMemoryArena` | 宿主独占连续堆 | `alloc_zeroed` 一次性分配 `total_blocks * 65536` B（64 B 对齐）；单块借出与归还均为 $O(1)$，归还 $k$ 块为 $O(k)$（仅计块池，实体通知与组件回收另计）；`free_list` 逆序填入 `(0..total_blocks).rev()`，`allocated_bitmap: Vec<u64>`（每块 1 bit）在 `free_block` 强断言防双重释放，访问器做 `debug_assert!(is_allocated(id))` |
| `EntityTags` | `#[repr(transparent)]` · **16 B** | `u128` 位图：位 `0..7` 空间流送（`MOVABLE=0`, `SPATIALLY_LOADED=1`, `PERSISTENT=3`）；位 `8..15` 物理（`PHYSICS_CAPABLE=8`, `PHYSICS_ACTIVE=9`, `KINEMATIC=10`, `DYNAMIC_BODY=11`, `STATIC_COLLIDER=12`）；位 `16..23` 动画移动（`HAS_SKELETON=16`, `UAF_ACTIVE=17`, `MOVER_ENABLED=18`）；位 `24..39` 渲染光照（`VISIBLE=24`, `CAST_SHADOW=25`, `TRADITIONAL_MESH=26`, `CLUSTER_LOD=27`, `VOXEL_FOLIAGE=28`, `LIGHT=29`, `WIND_ANIMATED=35`）；位 `40..128` 共 88 位由 `TagRegistry` 动态分配 |
| `GameplayTag` | Newtype · **4 B** | 注册表内的 `u32` 编号，保留 `u32::MAX` 为无效值。每个条目只存直接父标签，同次注册新增的前缀共享完整名称的字符存储 |

### 玩法标签的注册与恢复

[世界](../../crates/engine-world/src/world.rs)为每个实例创建独立的 `GameplayTagRegistry`，把实体标签集作为稀疏组件挂接。[动态实体休眠](../../crates/engine-world/src/world/dynamic.rs)时按名称保存，重访时在目标世界重新注册。同一数字在两个世界可能代表不同名称，跨世界传递必须先解析名称。

[注册表](../../crates/engine-core/src/gameplay_tags.rs)从叶子向上查找已登记的前缀，随后按父先子后的顺序迭代分配编号。单条新路径的名称与父链存储量随名称字节数和层数线性增长。层级匹配先拒绝越界编号，再沿父链回溯，最多访问一条祖先链。[移动修改器](../../crates/engine-mover/src/modifiers.rs)和[动画选择器](../../crates/engine-uaf/src/chooser.rs)共用这个判断。

`GameplayTagContainer` 保持原有 `tags` 数组格式。反序列化时先排序、去重并拒绝无效哨兵，使二分查找和删除与逐个 `add` 得到的集合一致。容器自身无法确认编号属于哪个世界。

### 关键接口契约

1. **`WorldMemoryArena` 容量与块版本契约**
   - `with_megabytes` 容量下限为 1 MiB，按块大小计算块数，超过 `u32` 时返回错误。
   - `alloc_block` 与 `free_block` 均在既有 `header.version` 上 `wrapping_add(1)`，保持跨回收周期单调递增以防提取缓存 ABA 误命中；`free_block` 依据 `allocated_bitmap` 对越界或双重释放直接 `panic!`。
   - 修改行身份、变换或影响渲染的标签时使用 `block_bytes_mut`；仅修改载荷时可用 `block_payload_mut`（截取末尾 65,472 B，保留块头），两个入口每次借用均递增一次 `header.version`。仅修改仿真活跃元数据时可用 `block_metadata_mut` 跳过渲染失效。
2. **`TraversalMotion` 与 `MotionProgram` 无状态共享契约**
   - 两者均要求 `Sync`，动画图与运动库作为只读共享资产并发读取；帧游标 `frame: f64` 与请求序号 `Playback.serial: u64` 存放在角色实例上。
   - `TraversalMotion::choose(&self, probe, admissible)` 通过注入的闭包回调让 `Mover` 在不向动画层暴露物理世界的前提下执行胶囊扫掠净空筛选；`sample` 返回自动作起点的**累积世界位移与偏航角**，允许固定步横跨 Warp 区间。
3. **`GraphProduct` 编译期产品命名契约**
   - 通过 `pub trait GraphProduct { const NAME: &'static str; const ASYNC_COMPUTE: bool = false; }` 与 `const fn product<P>()` 统一声明跨系统资源键，避免手写字符串拼写不一致。

### 确定性、距离与固定步

- [基础算法](../../crates/engine-core/src/lib.rs)的 FNV-1a 和 SplitMix64 参与稳定键或种子。调整常量、字节序或输入顺序时核查所有派生数据。它们不提供安全校验。
- 多观察点激活对水平距离做带半径的比较。未激活对象使用进入半径，已激活对象使用退出半径，任一观察点命中即保留。大型物体要加自身半径。
- [时钟](../../crates/engine-core/src/time.rs)固定步 60 Hz，交互帧最多推进 0.05 秒，超出部分进入 `dropped_s`。离线模式不截断。暂停时保留相机的 `view_dt`。浮点边界吸附防止高刷新率漏步，单步后恢复的零步帧须保持显示插值到终点，避免倒退。

### 依赖与波次

[系统图](../../crates/engine-core/src/system_graph.rs)用声明序打破就绪节点之间的平局。读等前一个写，写等前一写和未完成的读，同系统内部不加自环。`preserve_dependencies()` 固化已装配阶段的边，追加插件后仍要重新检查冲突和环。

#### `Trace` 弱引用车道采样与双轨导出

每个宿主线程通过 `thread_local! { CACHE: RefCell<(u64, Weak<Lane>)> }` 缓存当前会话车道（`Weak` 避免会话结束后长驻线程泄漏内存，上限 `MAX_LANES = 256`）。`Trace::export` 将 CPU 事件按 `(start, Reverse(duration))` 排入 `pid = 1`；GPU 队列事件排入 `pid = 2`：当全部 GPU 事件经 `gpu_pass_calibrated`（基于 `VK_KHR_calibrated_timestamps` / `EXT` 与 `Trace::elapsed_ns` 锚定）记录时，按共享 CPU 单调时钟原位输出并标记 `"gpu_clock": "calibrated"`，反映真实 CPU↔GPU 及多队列并行重叠；若仅含相对队列时间戳，则按 `(frame, queue)` 分组排在全部 CPU 最大结束时刻 `epoch + 100 us` 之后顺序平铺（`"gpu_clock": "frame_queue_relative"`），避免未校准硬件时钟造成虚假重叠。

## 修改与扩展

新增时间模式时同时列出真实秒、游戏秒和固定步的推进条件，核对暂停、单步、离线录制与切镜。调整块头时先核对对齐，再更新空间列偏移和提取缓存失效条件。

句柄回收查[代次](../../crates/engine-core/src/handles.rs)。新空间标签和玩法标签分别走[固定标记](../../crates/engine-core/src/tags.rs)与[分层注册表](../../crates/engine-core/src/gameplay_tags.rs)。改变块大小、局部坐标或对齐时，同时复核[内存池](../../crates/engine-core/src/arena.rs)与[存储布局](../data-structures-and-abi.md)。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-core`。

标签回归 `deep_tags_reuse_prefixes_and_only_registered_handles_match` 检查深层中文分支、父子匹配与越界编号。`deserialized_tags_obey_the_same_set_invariants_as_insertions` 检查乱序和重复输入的查找、增删、再编码及无效哨兵拒绝。

若出现旧实体复活，记录索引与代次并对照槽的释放顺序。若固定步数异常，先比对同帧的 `StepPlan` 和丢弃时间，再排查具体系统。
