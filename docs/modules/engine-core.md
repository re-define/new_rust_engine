# `engine-core` 模块技术文档

> **架构层级**为 Layer 0，提供与平台和图形后端解耦的核心原语。
> **物理路径**：[`crates/engine-core/`](../../crates/engine-core/)

---

## 1. 模块定位与核心职责

`engine-core` 是全工作区最底层的纯计算与类型契约底座（不依赖任何 OS 线程库、文件系统或图形 API），为上层仿真、资产、并发、RDG 与渲染模块提供七项核心基础设施：

1. **确定性 64 KiB 块内存池（`WorldMemoryArena`）**在初始化时预分配。单块借出与归还均为 $O(1)$，归还 $k$ 块为 $O(k)$。这些成本仅描述空间块池，区块的实体通知和组件回收另计。
2. **跨子系统代次与哈希句柄（`EntityId`、`AssetId`、`AssetHandle<T>`）**：保证实体跨 Chunk 迁移、卸载与槽位复用后外部引用不悬挂。
3. **双层实体标签体系**：高频热路径 128 位掩码 `EntityTags`（前 40 位引擎保留 + 后 88 位 `TagRegistry` 动态分配）与无上限层级化点分语义标签 `GameplayTag(u32)`（`GameplayTagRegistry` + `GameplayTagContainer`）。
4. **60 Hz 双精度防漂移固定步长时钟（`EngineClock` / `FrameTime` / `StepPlan`）**：统一协调世界仿真、物理查询戳 `QueryStamp`、异步物理戳 `PhysicsStamp` 与渲染插值因子 `alpha`。
5. **声明式系统依赖图编译器（`SystemGraph<T>`）**：供 World ECS 系统、组件批调度与 `RenderSystemGraph` 共用的确定性拓扑排序、读写 Hazard 自动定向、并行波次分层与增量前缀锁定引擎。
6. **移动与动画解耦契约（`engine_core::motion`）**：定义 `TraversalMotion` 与 `MotionProgram` 只读 `Sync` 特征，彻底切断 `engine-mover` 与 `engine-uaf` 之间的编译期耦合。
7. **有界会话级追踪器（`Trace`）**：帧号随任务显式传递的 CPU/GPU 区间采样与防伪重叠 Chrome Trace (`traceEvents` JSON) 导出器。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：`anyhow`、`bytemuck`、`glam`、`serde`、`serde_json`。

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-core/src/lib.rs) | `splitmix64`、`smoothstep`、`smoothstep_range`、`ActivationBand` | 顶层导出、SplitMix64 混洗、共享 Hermite 平滑插值与多观察点水平迟滞激活带 |
| [`src/arena.rs`](../../crates/engine-core/src/arena.rs) | `CHUNK_BLOCK_BYTES (65536)`、`CHUNK_BLOCK_HEADER_BYTES (64)`、`CHUNK_BLOCK_PAYLOAD_BYTES (65472)`、`CHUNK_BLOCK_ALIGN (64)`、`BlockId`、`BlockHeader`、`WorldMemoryArena` | 64B 缓存行对齐块头、位图防双重释放与安全载荷视图的连续预分配 64 KiB 块池 |
| [`src/handles.rs`](../../crates/engine-core/src/handles.rs) | `EntityId`、`AssetId`、`AssetHandle<T>`、`Transform`、`fnv1a_64`、`fnv1a_64_extend` | 代次句柄、64 位 FNV-1a 确定性哈希、协变强类型资产句柄与 40B 零填充 Pod `Transform` |
| [`src/tags.rs`](../../crates/engine-core/src/tags.rs) | `EntityTags`、`TagRegistry`、`tag_registry()` | 128 位实体位掩码与进程级线程安全自定义位分配器 |
| [`src/gameplay_tags.rs`](../../crates/engine-core/src/gameplay_tags.rs) | `GameplayTag`、`GameplayTagRegistry`、`GameplayTagContainer` | 开放式点分层级语义标签驻留表与二分有序标签容器 |
| [`src/motion.rs`](../../crates/engine-core/src/motion.rs) + [`src/motion/program.rs`](../../crates/engine-core/src/motion/program.rs) | `RootMotionDelta`、`TrajectoryPoint`、`TrajectoryAnalysis`、`TrajectoryPrediction`（含过去/未来各 3 采样点与启停/急转/贴墙分析）、`TraversalProbe`、`TraversalPath`、`TraversalMotion`、`Playback`、`MotionStep`、`MotionProposal`、`MotionProgram` | 角色固定步长根运动、过去+未来轨迹预测与四阶段翻越抽象协议 |
| [`src/system_graph.rs`](../../crates/engine-core/src/system_graph.rs) + [`src/system_graph/tests.rs`](../../crates/engine-core/src/system_graph/tests.rs) | `Dependencies`、`AccessHistory`、`GraphProduct`、`product<P>()`、`GraphSystem`、`system<S>()`、`SystemSpec`、`SystemPlan`、`SystemGraph<T>`、`GraphSnapshot` | 最小堆 Kahn 拓扑排序、两阶段读写 Hazard 推导、环最小路径诊断与前缀锁定 |
| [`src/time.rs`](../../crates/engine-core/src/time.rs) | `FIXED_HZ (60)`、`FIXED_DT`、`TimeMode`、`FrameInput`、`StepPlan`、`QueryStamp`、`PhysicsStamp`、`FrameTime`、`EngineClock` | 交互/暂停/单步/离线四态帧时钟与固定步长累加器 |
| [`src/trace.rs`](../../crates/engine-core/src/trace.rs) + [`src/trace/export.rs`](../../crates/engine-core/src/trace/export.rs) | `Trace`、`TraceFrame`、`Span`、`TraceSummary` | 弱引用 TLS 车道缓存采样与双进程轨（CPU `pid=1` / GPU `pid=2`）Chrome Trace JSON 流式导出 |

---

## 3. 核心数据结构与内存布局

| 类型 | 布局 / 大小 | 字段偏移、位级编码与内存不变量 |
| :--- | :---: | :--- |
| `BlockHeader` | `#[repr(C, align(64))]` · **64 B** | 驻留于每个 64 KiB 块首条缓存行（`0..64`）：`block_id: BlockId` (`+0`, 4B)、`chunk_slot: u32` (`+4`, 4B)、`archetype_id: u32` (`+8`, 4B)、`count: u16` (`+12`, 2B)、`capacity: u16` (`+14`, 2B)、`version: u64` (`+16`, 8B)、`_reserved: [u64; 5]` (`+24..64`, 40B) |
| `WorldMemoryArena` | 宿主独占连续堆 | `alloc_zeroed` 一次性分配 `total_blocks * 65536` 字节（64B 对齐）；`free_list` 逆序填入 `(0..total_blocks).rev()`，并维护 `allocated_bitmap: Vec<u64>`（每块 1 bit）在 `free_block` 强断言防双重释放、释放时递增 `header.version`，在访问器上做 `debug_assert!(is_allocated(id))` |
| `EntityId` | `#[repr(C)]` · **8 B** | `index: u32` (`+0`)、`generation: u32` (`+4`)；`INVALID = { index: u32::MAX, generation: 0 }`；`to_u64() = (generation << 32) \| index` |
| `AssetHandle<T>` | `#[repr(transparent)]` · **8 B** | 封装 `AssetId(u64)`（`INVALID = 0`）+ `PhantomData<fn() -> T>`，无需 `T: Clone + Copy + Send + Sync` 即可自由复制与跨线程传递 |
| `Transform` | `#[repr(C)]` · **40 B** | `position: [f32; 3]` (`0..12`)、`rotation: [f32; 4]` (`12..28`, 归一化 `xyzw` 四元数)、`scale: [f32; 3]` (`28..40`)，零隐式/显式填充 |
| `EntityTags` | `#[repr(transparent)]` · **16 B** | `u128` 位图：位 `0..7` 空间流送（`MOVABLE=0`, `SPATIALLY_LOADED=1`, `PERSISTENT=3`）；位 `8..15` 物理（`PHYSICS_CAPABLE=8`, `PHYSICS_ACTIVE=9`, `KINEMATIC=10`, `DYNAMIC_BODY=11`, `STATIC_COLLIDER=12`）；位 `16..23` 动画移动（`HAS_SKELETON=16`, `UAF_ACTIVE=17`, `MOVER_ENABLED=18`）；位 `24..39` 渲染光照（`VISIBLE=24`, `CAST_SHADOW=25`, `TRADITIONAL_MESH=26`, `CLUSTER_LOD=27`, `VOXEL_FOLIAGE=28`, `LIGHT=29`, `WIND_ANIMATED=35`）；位 `40..128` 共 88 位由 `TagRegistry` 动态分配 |
| `GameplayTag` | Newtype · **4 B** | `u32` 驻留句柄（`INVALID = u32::MAX`）；内部 `TagEntry` 预存 `ancestors: Vec<GameplayTag>`（`[self, parent, ...]`）实现零字符串切分层级匹配 |

---

## 4. 关键接口契约

1. **`WorldMemoryArena` 容量与块版本契约**
   - `with_megabytes` 将容量下限设为 1 MiB，按块大小计算块数。块数超过 `u32` 时返回错误，避免 Release 构建中容量回绕。
   - `alloc_block` 与 `free_block` 均在历史 `header.version` 上 `wrapping_add(1)`，保持跨回收周期单调递增，避免提取缓存 ABA 误命中；`free_block` 依据 `allocated_bitmap` 对越界或双重释放直接 `panic!`。
   - 修改行身份、变换或影响渲染的标签时使用 `block_bytes_mut`。只需载荷时，`block_payload_mut` 从同一可变视图截取末尾 65,472 B，保留块头。两个入口每次借用都只递增一次 `header.version`。仅修改模拟活动元数据时可用 `block_metadata_mut` 跳过渲染失效。
2. **`TraversalMotion` 与 `MotionProgram` 无状态共享契约**：
   - 两者均要求 `Sync`，动画图与运动库作为只读共享资产被多线程并发读取；帧游标 `frame: f64` 与请求序号 `Playback.serial: u64` 完全存放在角色实例上。
   - `TraversalMotion::choose(&self, probe, admissible)` 通过注入的闭包回调让 `Mover` 在不向动画层暴露物理世界的前提下执行胶囊扫掠净空筛选；`sample` 返回自动作起点的**累积世界位移与偏航角**，允许固定步横跨 Warp 区间。
3. **`GraphProduct` 编译期产品命名契约**：
   - 通过 `pub trait GraphProduct { const NAME: &'static str; const ASYNC_COMPUTE: bool = false; }` 与 `const fn product<P>()` 统一声明跨系统资源键，杜绝手写字符串拼写不一致。

---

## 5. 核心算法与数学公式

### 5.1 64 位 FNV-1a、SplitMix64 与水平迟滞激活带（`ActivationBand`）

- **FNV-1a 64**：基值 $\text{OFFSET} = \text{0xcbf29ce484222325}$，质数 $\text{PRIME} = \text{0x00000100000001b3}$；`AssetId::from_path` 取 `fnv1a_64(bytes).max(1)` 保证非零有效。
- **SplitMix64**：

$$
z_1 = z_0 + \text{0x9E3779B97F4A7C15},\quad z_2 = (z_1 \oplus (z_1 \gg 30))\cdot\text{0xBF58476D1CE4E5B9},\quad z_3 = (z_2 \oplus (z_2 \gg 27))\cdot\text{0x94D049BB133111EB},\quad \text{out} = z_3 \oplus (z_3 \gg 31)
$$

- **多观察点水平迟滞激活带（含水平包围半径扩展 `contains_xz_with_radius`）**：要求 $0 \le r_{\text{enter}} \le r_{\text{exit}} < \infty$，对主观察点与附加观察点集合 $O$ 计算最近水平平方距离 $d_{\min}^2 = \min_{\mathbf{o}\in O}\bigl((p_x - o_x)^2 + (p_z - o_z)^2\bigr)$，对水平覆盖半径为 $R_{\text{ext}} \ge 0$ 的实体（点实体 $R_{\text{ext}} = 0$，大型静态地面/街区碰撞体传入自身 XZ 包围半径），状态更新为：

$$
\text{active}' = \begin{cases}
d_{\min}^2 \le (r_{\text{exit}} + R_{\text{ext}})^2, & \text{was\_active} = \text{true} \\
d_{\min}^2 \le (r_{\text{enter}} + R_{\text{ext}})^2, & \text{was\_active} = \text{false}
\end{cases}
$$

实现先判断主观察点，命中即可返回。未命中时依次判断附加观察点，在首个命中处结束，无需遍历剩余观察点。

### 5.2 `EngineClock` 固定步长累加与单步恢复防倒退规则

常量 `FIXED_HZ = 60`（$\Delta t_{\text{fixed}} = \frac{1}{60}\text{ s}$），交互模式单帧最大推进限幅 `REALTIME_LIMIT = 0.05 s`（超出部分记入 `dropped_s`，暂停态 `game_s = 0` 不欠账但保留 `view_dt` 供自由镜头平滑移动；`Offline` 录屏模式不截断）：

$$
\text{ticks} = \text{fraction} + 60 \cdot \text{game\_s}, \qquad
\text{count} = \lfloor \text{ticks} + 10^{-12} \rfloor, \qquad
\text{fraction}' = \max(0,\; \text{ticks} - \text{count})
$$

其中 $+10^{-12}$ 边界吸附消除 144 Hz 等刷新率下浮点尾数累积不足 1 步导致的周期性漏步。展示插值系数 $\alpha$ 遵循防回退锁定：当处于 `SingleStep`，或刚从 `self.current.steps.alpha == 1.0` 恢复播放且首帧 `count == 0` 时，强制 $\alpha = 1.0$ 防止姿态倒退回上一固定步起点；其余情况 $\alpha = \text{fraction}'$。

### 5.3 `SystemGraph<T>` 最小堆 Kahn 拓扑编译、两阶段 Hazard 定向与前缀保护

1. **保声明序拓扑排序（`Dependencies::order`）**：使用最小堆 `BinaryHeap<Reverse<usize>>` 维护所有入度为 0 的节点，每次弹出注册序号最小的节点，在无依赖约束处严格保留注册顺序，复杂度 $O((V + E)\log V)$。若存在环（`order.len() < V`），从任一残余入度非零节点沿未消解前驱逆向追踪至首次重访顶点，截断前置支路仅输出极小纯环路径。
2. **两阶段读写 Hazard 推导（`AccessHistory::access`）**：先由显式 `before` / `after` / `constrain` 算出拓扑序 `order`，再按 `order` 扫描每个系统的 `reads` 与 `writes`：
   - 存在前序 `writer != sys` 时补 `writer -> sys`（RAW / WAW）；
   - 当前为 `write` 时排空 `readers`，对所有 `reader != sys` 补 `reader -> sys`（WAR），并令 `writer = Some(sys)`；
   - 当前为 `read` 且 `writer != Some(sys)` 时加入 `readers`（支持多 Reader 同波次并发，且同一系统读写同一产品不产生自环）。
3. **最早并行波次分层与前缀锁定**：沿 `order` 正向动态规划 $\text{level}[v] = \max_{(u,v)\in E}(\text{level}[u] + 1)$；调用 `preserve_dependencies()` 可固化已有 `SystemPlan` 边集，防止后续动态追加带 `.before(...)` 的扩展系统在重编译时翻转既有读写因果。

### 5.4 `Trace` 弱引用车道采样与双轨导出（支持硬件校准与相对回退）

每个宿主线程通过 `thread_local! { CACHE: RefCell<(u64, Weak<Lane>)> }` 缓存当前会话车道（`Weak` 确保会话结束后长驻工作线程不泄漏内存，上限 `MAX_LANES = 256`）。`Trace::export` 将 CPU 事件按 `(start, Reverse(duration))` 排入 `pid = 1`；GPU 队列事件排入 `pid = 2`：当所有 GPU 事件通过 `gpu_pass_calibrated`（经 `VK_KHR_calibrated_timestamps` / `EXT` 与 `Trace::elapsed_ns` 锚定）记录时，直接按共享 CPU 单调时钟原位输出并标记 `"gpu_clock": "calibrated"`，真实呈现 CPU↔GPU 及多队列并行重叠；若仅含相对队列时间戳（回退路径），则按 `(frame, queue)` 分组排在全部 CPU 最大结束时刻 `epoch + 100 us` 之后顺序平铺（`"gpu_clock": "frame_queue_relative"`），从根源上防止未校准硬件时钟造成虚假重叠。
