# `engine-core` — 实体句柄、内存池与帧时钟

- **所属层级**　Layer 0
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

### 计算方法与适用条件

#### 64 位 FNV-1a、SplitMix64 与水平迟滞激活带（`ActivationBand`）

- **FNV-1a 64**　基值 $\text{OFFSET} = \text{0xcbf29ce484222325}$，质数 $\text{PRIME} = \text{0x00000100000001b3}$。`AssetId::from_path` 取 `fnv1a_64(bytes).max(1)` 保证非零有效。
- **SplitMix64**

$$
z_1 = z_0 + \text{0x9E3779B97F4A7C15},\quad z_2 = (z_1 \oplus (z_1 \gg 30))\cdot\text{0xBF58476D1CE4E5B9},\quad z_3 = (z_2 \oplus (z_2 \gg 27))\cdot\text{0x94D049BB133111EB},\quad \text{out} = z_3 \oplus (z_3 \gg 31)
$$

- **多观察点水平迟滞激活带（`contains_xz_with_radius`）**　要求 $0 \le r_{\text{enter}} \le r_{\text{exit}} < \infty$，对主观察点与附加观察点集合 $O$ 计算最近水平平方距离 $d_{\min}^2 = \min_{\mathbf{o}\in O}\bigl((p_x - o_x)^2 + (p_z - o_z)^2\bigr)$，对水平覆盖半径为 $R_{\text{ext}} \ge 0$ 的实体（点实体 $R_{\text{ext}} = 0$，大型静态碰撞体传入自身 XZ 包围半径），状态更新为：

$$
\text{active}' = \begin{cases}
d_{\min}^2 \le (r_{\text{exit}} + R_{\text{ext}})^2, & \text{was\_active} = \text{true} \\
d_{\min}^2 \le (r_{\text{enter}} + R_{\text{ext}})^2, & \text{was\_active} = \text{false}
\end{cases}
$$

实现先判断主观察点，未命中时再依次检查附加观察点并在首个命中处短路返回。

#### `EngineClock` 固定步长累加与单步恢复防倒退规则

常量 `FIXED_HZ = 60`（$\Delta t_{\text{fixed}} = \frac{1}{60}\text{ s}$），交互模式单帧最大推进限幅 `REALTIME_LIMIT = 0.05 s`（超出部分记入 `dropped_s`；暂停态 `game_s = 0` 但保留 `view_dt` 供自由镜头移动；`Offline` 录屏模式不截断）：

$$
\text{ticks} = \text{fraction} + 60 \cdot \text{game\_s}, \qquad
\text{count} = \lfloor \text{ticks} + 10^{-12} \rfloor, \qquad
\text{fraction}' = \max(0,\; \text{ticks} - \text{count})
$$

其中 $+10^{-12}$ 边界吸附避免 144 Hz 等刷新率下浮点尾数累积不足 1 步导致的周期性漏步。展示插值系数 $\alpha$ 遵循防回退锁定：当处于 `SingleStep`，或从 `self.current.steps.alpha == 1.0` 恢复播放且首帧 `count == 0` 时，强制 $\alpha = 1.0$ 防止姿态倒退回上一固定步起点；其余情况 $\alpha = \text{fraction}'$。

#### `SystemGraph<T>` 最小堆 Kahn 拓扑编译、两阶段 Hazard 定向与前缀保护

1. **保声明序拓扑排序（`Dependencies::order`）**　使用最小堆 `BinaryHeap<Reverse<usize>>` 维护所有入度为 0 的节点，每次弹出注册序号最小的节点，在无依赖约束处保留注册顺序，复杂度 $O((V + E)\log V)$。存在环（`order.len() < V`）时，从任一残余入度非零节点沿未消解前驱逆向追踪至首次重访顶点，截断前置支路输出极小纯环路径。
2. **两阶段读写 Hazard 推导（`AccessHistory::access`）**　先由显式 `before` / `after` / `constrain` 算出拓扑序 `order`，再按 `order` 扫描各系统的 `reads` 与 `writes`：
   - 存在前序 `writer != sys` 时补 `writer -> sys`（RAW / WAW）；
   - 当前为 `write` 时排空 `readers`，对所有 `reader != sys` 补 `reader -> sys`（WAR），并令 `writer = Some(sys)`；
   - 当前为 `read` 且 `writer != Some(sys)` 时加入 `readers`（支持多 Reader 同波次并发，且同一系统读写同一产品不产生自环）。
3. **最早并行波次分层与前缀锁定**　沿 `order` 正向动态规划 $\text{level}[v] = \max_{(u,v)\in E}(\text{level}[u] + 1)$；调用 `preserve_dependencies()` 固化已有 `SystemPlan` 边集，防止后续追加带 `.before(...)` 的扩展系统在重编译时翻转既有读写因果。

#### `Trace` 弱引用车道采样与双轨导出

每个宿主线程通过 `thread_local! { CACHE: RefCell<(u64, Weak<Lane>)> }` 缓存当前会话车道（`Weak` 避免会话结束后长驻线程泄漏内存，上限 `MAX_LANES = 256`）。`Trace::export` 将 CPU 事件按 `(start, Reverse(duration))` 排入 `pid = 1`；GPU 队列事件排入 `pid = 2`：当全部 GPU 事件经 `gpu_pass_calibrated`（基于 `VK_KHR_calibrated_timestamps` / `EXT` 与 `Trace::elapsed_ns` 锚定）记录时，按共享 CPU 单调时钟原位输出并标记 `"gpu_clock": "calibrated"`，反映真实 CPU↔GPU 及多队列并行重叠；若仅含相对队列时间戳，则按 `(frame, queue)` 分组排在全部 CPU 最大结束时刻 `epoch + 100 us` 之后顺序平铺（`"gpu_clock": "frame_queue_relative"`），避免未校准硬件时钟造成虚假重叠。

## 修改与扩展

新增时间模式时同时列出真实秒、游戏秒和固定步的推进条件，核对暂停、单步、离线录制与切镜。调整块头时先核对对齐，再更新空间列偏移和提取缓存失效条件。

### 源码布局

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-core/src/lib.rs) | `splitmix64`、`smoothstep`、`smoothstep_range`、`ActivationBand` | 顶层导出、SplitMix64 混洗、Hermite 平滑插值与多观察点水平迟滞激活带 |
| [`src/arena.rs`](../../crates/engine-core/src/arena.rs) | `CHUNK_BLOCK_BYTES (65536)`、`CHUNK_BLOCK_HEADER_BYTES (64)`、`CHUNK_BLOCK_PAYLOAD_BYTES (65472)`、`CHUNK_BLOCK_ALIGN (64)`、`BlockId`、`BlockHeader`、`WorldMemoryArena` | 64 B 缓存行对齐块头、位图双重释放保护与连续预分配 64 KiB 块池 |
| [`src/handles.rs`](../../crates/engine-core/src/handles.rs) | `EntityId`、`AssetId`、`AssetHandle<T>`、`Transform`、`fnv1a_64`、`fnv1a_64_extend` | 代次句柄、64 位 FNV-1a 哈希、协变强类型资产句柄与 40 B `Transform` |
| [`src/tags.rs`](../../crates/engine-core/src/tags.rs) | `EntityTags`、`TagRegistry`、`tag_registry()` | 128 位实体位掩码与线程安全自定义位分配器 |
| [`src/gameplay_tags.rs`](../../crates/engine-core/src/gameplay_tags.rs) | `GameplayTag`、`GameplayTagRegistry`、`GameplayTagContainer` | 点分层级语义标签驻留表与二分有序标签容器 |
| [`src/motion.rs`](../../crates/engine-core/src/motion.rs) + [`src/motion/program.rs`](../../crates/engine-core/src/motion/program.rs) | `RootMotionDelta`、`TrajectoryPoint`、`TrajectoryAnalysis`、`TrajectoryPrediction`（过去/未来各 3 采样点与启停/急转/贴墙分析）、`TraversalProbe`、`TraversalPath`、`TraversalMotion`、`Playback`、`MotionStep`、`MotionProposal`、`MotionProgram` | 角色固定步长根运动、轨迹预测与四阶段翻越抽象协议（解耦 `engine-mover` 与 `engine-uaf`） |
| [`src/system_graph.rs`](../../crates/engine-core/src/system_graph.rs) + [`src/system_graph/tests.rs`](../../crates/engine-core/src/system_graph/tests.rs) | `Dependencies`、`AccessHistory`、`GraphProduct`、`product<P>()`、`GraphSystem`、`system<S>()`、`SystemSpec`、`SystemPlan`、`SystemGraph<T>`、`GraphSnapshot` | 最小堆 Kahn 拓扑排序、两阶段读写 Hazard 推导、环最小路径诊断与前缀锁定 |
| [`src/time.rs`](../../crates/engine-core/src/time.rs) | `FIXED_HZ (60)`、`FIXED_DT`、`TimeMode`、`FrameInput`、`StepPlan`、`QueryStamp`、`PhysicsStamp`、`FrameTime`、`EngineClock` | 交互/暂停/单步/离线四态帧时钟与固定步长累加器 |
| [`src/trace.rs`](../../crates/engine-core/src/trace.rs) + [`src/trace/export.rs`](../../crates/engine-core/src/trace/export.rs) | `Trace`、`TraceFrame`、`Span`、`TraceSummary` | 弱引用 TLS 车道缓存采样与双进程轨（CPU `pid=1` / GPU `pid=2`）Chrome Trace JSON 流式导出 |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-core`。

标签回归 `deep_tags_reuse_prefixes_and_only_registered_handles_match` 检查深层中文分支、父子匹配与越界编号。`deserialized_tags_obey_the_same_set_invariants_as_insertions` 检查乱序和重复输入的查找、增删、再编码及无效哨兵拒绝。

若出现旧实体复活，记录索引与代次并对照槽的释放顺序。若固定步数异常，先比对同帧的 `StepPlan` 和丢弃时间，再排查具体系统。
