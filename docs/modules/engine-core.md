# `engine-core` — 引擎底层原语、内存池、确定性时钟与系统拓扑图

## 1. 模块定位与核心职责

`engine-core` 位于 `NewRustEngine` 架构的最底层（Foundation Layer），不依赖工作空间内的任何其他 crate，仅依赖 `anyhow`、`bytemuck`、`glam`、`serde` 与 `serde_json`。它为整个引擎提供跨子系统共享的 POD 契约类型、确定性哈希原语、零运行时堆分配的 64 KiB 块内存池、固定步长时钟、有向无环图（DAG）系统调度拓扑，以及解耦角色运动与动画的跨模块接口。

其六大核心职责为：
1. **稳定句柄与确定性哈希**（`handles.rs`、`lib.rs`）：提供 64 位代际实体句柄 `EntityId`、强类型零开销资产句柄 `AssetHandle<T>`、类型擦除资产引用 `UntypedAssetRef`、48 字节 `Transform`，以及跨平台确定性 64 位哈希函数 `fnv1a_64` / `fnv1a_64_extend` 与 `splitmix64`。
2. **128 位可扩展实体标签**（`tags.rs`）：通过 `EntityTags(u128)` 承载 40 位引擎内建位域与 88 个动态注册的自定义位槽（`TagRegistry`），避免游戏逻辑与插件层之间的静默位冲突。
3. **预分配 64 KiB SoA 块内存池**（`arena.rs`）：`WorldMemoryArena` 一次性向操作系统申请连续内存并按 64 字节缓存行对齐划分为统一 64 KiB 块，以 $O(1)$ 时间分配与整块回收，支撑流式分块零碎片运行。
4. **全局统一固定步长帧时钟**（`time.rs`）：`EngineClock` 以双精度小数步长累积器驱动 $60\text{ Hz}$ 固定物理/逻辑步进（`FIXED_HZ = 60`），兼顾交互式限幅、离线精确守恒、暂停/单步调试与镜头切换历史重置（`history_epoch`）。
5. **通用 DAG 系统调度图**（`system_graph.rs`）：`SystemGraph<T>` 与 `SystemPlan` 提供保序 Kahn 拓扑排序、最小环提取、基于资源读写历史的数据冒险推导（RAW/WAW/WAR）与最长路径并行波次分层（`levels`），供世界模拟系统与渲染系统共享。
6. **运动/动画解耦契约与有界性能追踪**（`motion.rs`、`motion/program.rs`、`trace.rs`、`trace/export.rs`）：定义双精度世界坐标（`DVec3`）下的 `TraversalMotion` 与 `MotionProgram` 契约，避免 `engine-uaf` 直接依赖 `engine-mover` / `engine-physics`；提供无全局帧状态、每线程有界的 Chrome Trace（JSON）采集与导出。

---

## 2. 代码架构与真实文件布局

```text
crates/engine-core/
├── Cargo.toml
└── src/
    ├── lib.rs              # 模块根导出与 const fn splitmix64
    ├── handles.rs          # EntityId / AssetId / AssetHandle<T> / Transform / FNV-1a
    ├── tags.rs             # EntityTags(u128) 与全局线程安全 TagRegistry
    ├── arena.rs            # WorldMemoryArena / BlockHeader / BlockId (64 KiB 块池)
    ├── time.rs             # EngineClock / FrameInput / FrameTime / StepPlan / TimeMode
    ├── system_graph.rs     # SystemGraph<T> / SystemPlan / Dependencies / AccessHistory / GraphSnapshot
    ├── motion.rs           # RootMotionDelta / TrajectoryPrediction / TraversalProbe / TraversalMotion
    ├── motion/
    │   └── program.rs      # MotionAction / Playback / MotionStep / MotionProposal / MotionProgram
    ├── trace.rs            # Trace / TraceFrame / Span (按帧步长采样的有界追踪)
    └── trace/
        └── export.rs       # Trace::export() Chrome Trace JSON 流式导出与 TraceSummary
```

| 源文件 | 核心类型 / 函数 | 职责摘要 |
| --- | --- | --- |
| [`crates/engine-core/Cargo.toml`](../../crates/engine-core/Cargo.toml) | crate 清单 | 无内部 workspace 依赖，作为全局最底层根 crate |
| [`crates/engine-core/src/lib.rs`](../../crates/engine-core/src/lib.rs) | `splitmix64`、顶层 `pub use` | 重导出高频原语，提供 `const fn splitmix64(u64) -> u64` |
| [`crates/engine-core/src/handles.rs`](../../crates/engine-core/src/handles.rs) | `EntityId`、`AssetId`、`AssetHandle<T>`、`UntypedAssetRef`、`Transform`、`fnv1a_64` | 稳定代际句柄、资产 ID、POD 变换与确定性 FNV-1a 哈希 |
| [`crates/engine-core/src/tags.rs`](../../crates/engine-core/src/tags.rs) | `EntityTags`、`TagRegistry`、`tag_registry()` | 128 位位掩码及基于 `OnceLock<TagRegistry>` + `RwLock` 的自定义位分配器 |
| [`crates/engine-core/src/arena.rs`](../../crates/engine-core/src/arena.rs) | `WorldMemoryArena`、`BlockHeader`、`BlockId` | 预分配 64 KiB 块池、版本号失效跟踪、双块 disjoint 借用 |
| [`crates/engine-core/src/time.rs`](../../crates/engine-core/src/time.rs) | `EngineClock`、`FrameInput`、`FrameTime`、`StepPlan`、`QueryStamp`、`PhysicsStamp` | 60 Hz 双精度累积步长规划与多时间模式控制 |
| [`crates/engine-core/src/system_graph.rs`](../../crates/engine-core/src/system_graph.rs) | `SystemGraph<T>`、`SystemPlan`、`Dependencies`、`AccessHistory`、`GraphSnapshot` | DAG 拓扑排序、最小环诊断、读写冒险边推导与增量前缀锁定 |
| [`crates/engine-core/src/motion.rs`](../../crates/engine-core/src/motion.rs) | `RootMotionDelta`、`TrajectoryPrediction`、`TraversalProbe`、`TraversalPath`、`TraversalMotion` | 翻越/攀爬探针（`DVec3` 世界坐标）与运动匹配轨迹预测契约 |
| [`crates/engine-core/src/motion/program.rs`](../../crates/engine-core/src/motion/program.rs) | `MotionAction`、`Playback`、`MotionCommand`、`MotionMix`、`MotionStep`、`MotionProposal`、`MotionProgram` | 固定步长动画驱动角色位移的请求-提议协议 |
| [`crates/engine-core/src/trace.rs`](../../crates/engine-core/src/trace.rs) | `Trace`、`TraceFrame`、`Span` | 显式上下文传递的线程本地 `Weak<Lane>` 缓存有界事件采集 |
| [`crates/engine-core/src/trace/export.rs`](../../crates/engine-core/src/trace/export.rs) | `Trace::export`、`TraceSummary` | 流式写出 Chrome Trace JSON（CPU `pid=1` 与队列相对 GPU `pid=2` 分离） |

### 关键 POD 结构体内存布局与字节大小

| 结构体 | 内存布局修饰 | 大小（字节） | 对齐（字节） | 位域 / 字段布局说明 |
| --- | --- | ---: | ---: | --- |
| `EntityId` | `#[repr(C)]` | 8 | 4 | `index: u32`（低 32 位）+ `generation: u32`（高 32 位）；`INVALID = { u32::MAX, 0 }` |
| `AssetId` | `#[repr(transparent)]` | 8 | 8 | `pub u64`；`INVALID = AssetId(0)`，`from_path` 保证值 $\ge 1$ |
| `AssetHandle<T>` | `#[repr(transparent)]` | 8 | 8 | `id: AssetId` + 零大小 `PhantomData<fn() -> T>` |
| `Transform` | `#[repr(C)]` | 48 | 4 | `position: [f32; 3]` + `_pad0: f32` + `rotation: [f32; 4]`（xyzw）+ `scale: [f32; 3]` + `_pad1: f32` |
| `EntityTags` | `#[repr(transparent)]` | 16 | 16 | `u128`：位 `0..7` 空间流式、位 `8..15` 物理、位 `16..23` 动画/移动、位 `24..39` 渲染光照、位 `40..127` 动态自定义 |
| `BlockId` | `#[repr(transparent)]` | 4 | 4 | `pub u32`；`INVALID = BlockId(u32::MAX)` |
| `BlockHeader` | `#[repr(C, align(64))]` | 64 | 64 | 编译期静态断言 `size_of == 64`：`block_id(4)` + `chunk_slot(4)` + `archetype_id(4)` + `count(2)` + `capacity(2)` + `next_block(4)` + `_pad0(4)` + `version(8)` + `_reserved([u64; 4], 32)` |

---

## 3. 核心算法原理与数学公式

### 3.1 代际句柄 `EntityId` 位打包

`EntityId` 隔离了逻辑身份与物理存储位置，外部系统禁止持有指向 SoA 块的裸指针，仅保存 64 位句柄，从而在实体跨区块迁移或 swap-remove 时保持引用不失效。其 64 位整型打包与解包定义如下（[`handles.rs`](../../crates/engine-core/src/handles.rs)）：

$$
\text{bits}(e) = (\text{generation} \ll 32) \mid \text{index}, \qquad \text{index} \in [0, 2^{32}-1], \quad \text{generation} \in [0, 2^{32}-1]
$$

解码为其逆映射：$\text{index} = \text{bits} \bmod 2^{32}$，$\text{generation} = \lfloor \text{bits} / 2^{32} \rfloor$。槽位回收时递增 `generation`，旧句柄在 $O(1)$ 查表比对代数时即被安全拒绝，ABA 冲突周期达到 $2^{32}$ 次重用。

### 3.2 确定性 64 位 FNV-1a 与 SplitMix64 哈希混合

Rust 标准库默认 `HashMap` 使用随机种子 SipHash，跨进程不具备确定性。`engine-core` 提供两个全平台 `const fn` 确定性哈希原语：

1. **64 位 FNV-1a**（[`handles.rs`](../../crates/engine-core/src/handles.rs)）：用于路径到 `AssetId` 映射及字节流增量哈希。设偏移基数 $H_0 = \text{0xcbf29ce484222325}$、素数 $P = \text{0x00000100000001b3} = 2^{40} + 2^8 + \text{0xb3}$，对输入字节序列 $b_0, b_1, \dots, b_{n-1}$ 递推计算（在 $\mathbb{Z}_{2^{64}}$ 上环绕乘）：

$$
H_{i+1} = \bigl((H_i \oplus b_i) \cdot P\bigr) \bmod 2^{64}, \qquad \text{AssetId}(\text{path}) = \max(H_n, 1)
$$

通过 $\max(H_n, 1)$ 保留 $0$ 作为 `AssetId::INVALID` 哨兵值。

2. **SplitMix64 雪崩混合器**（[`lib.rs`](../../crates/engine-core/src/lib.rs)）：用于种子派生、空间细胞坐标混合与伪随机状态推进。令黄金比例奇数常量 $\gamma = \text{0x9E3779B97F4A7C15}$，双射乘法常量 $C_1 = \text{0xBF58476D1CE4E5B9}$、$C_2 = \text{0x94D049BB133111EB}$，变换由一次模加与三步 xorshift-multiply 双射组成：

$$
\begin{aligned}
z_1 &= (z_0 + \gamma) \bmod 2^{64}, \\
z_2 &= \bigl((z_1 \oplus (z_1 \gg 30)) \cdot C_1\bigr) \bmod 2^{64}, \\
z_3 &= \bigl((z_2 \oplus (z_2 \gg 27)) \cdot C_2\bigr) \bmod 2^{64}, \\
\operatorname{splitmix64}(z_0) &= z_3 \oplus (z_3 \gg 31).
\end{aligned}
$$

由于每个奇数乘法和 $x \mapsto x \oplus (x \gg k)$ 在 $\mathbb{Z}_{2^{64}}$ 上均为严格双射，`splitmix64` 是全周期无碰撞置换，具备接近理想的 $50\%$ 位翻转雪崩特性，时间复杂度 $O(1)$。

### 3.3 64 位双精度世界坐标与相对化精度界

在超大开放世界（Large World Coordinates, LWC）中，`engine-core` 在跨子系统运动契约（`TraversalProbe::{start, support, end}` 与 `MotionStep::position`，见 [`motion.rs`](../../crates/engine-core/src/motion.rs) 与 [`motion/program.rs`](../../crates/engine-core/src/motion/program.rs)）中采用 IEEE-754 双精度 `DVec3`（53 位有效尾数），而在紧致 SoA 区块局部存储 `Transform` 与渲染快照中则使用相对化后的单精度 `Vec3`（24 位有效尾数）。

在距世界原点距离 $R$ 处，IEEE-754 浮点数的单位末位精度（ULP）上界为：

$$
\varepsilon_{\text{f32}}(R) \approx R \cdot 2^{-23}, \qquad \varepsilon_{\text{f64}}(R) \approx R \cdot 2^{-52}
$$

当玩家处于 $R = 10^4\text{ m}$（10 km）处时：
- 直接使用 `f32` 全局坐标的量化抖动达到 $\varepsilon_{\text{f32}}(10^4) \approx 1.19\text{ mm}$，在接触解算与微距相机中产生可见闪烁；
- 使用 `f64` 世界坐标时，$\varepsilon_{\text{f64}}(10^4) \approx 2.22 \times 10^{-12}\text{ m}$（皮米级）；
- 在渲染/区块局部空间通过相对坐标偏移 $\mathbf{p}_{\text{rel}} = \operatorname{f32}(\mathbf{p}_{\text{world}} - \mathbf{o}_{\text{origin}})$ 转换后，当局部范围 $|\mathbf{p}_{\text{rel}}| \le 128\text{ m}$ 时，精度重新收缩回 $\varepsilon_{\text{f32}}(128) \approx 1.53 \times 10^{-5}\text{ m}$（15 微米级）。`engine-world` 进一步基于该契约提供完整 64 位 LWC 世界位置组件与原点重定位逻辑。

### 3.4 64 KiB 块池对齐与版本号失效机制

`WorldMemoryArena`（[`arena.rs`](../../crates/engine-core/src/arena.rs)）将总容量 $N \times 64\text{ KiB}$ 一次性通过 `alloc_zeroed` 申请为连续内存块，基址对齐到 `CHUNK_BLOCK_ALIGN = 64` 字节（CPU 缓存行边界），每个块 $b \in [0, N)$ 的物理起始地址满足：

$$
\text{addr}(b) = \text{base} + b \cdot 65536, \qquad \text{addr}(b) \equiv 0 \pmod{64}
$$

偏移 `0..64` 固定存放 64 字节 `#[repr(C, align(64))]` 的 `BlockHeader`，负载数据紧随其后（`64..65536`，可用 65,472 字节）。

- **分配与回收**：空闲链表 `free_list` 初始化为逆序 `[N-1, ..., 0]`，使首次分配自索引 `0` 顺序弹出，最大化物理页顺序局部性；分配与单块释放均为 $O(1)$，卸载整个空间分块的 $k$ 个块为 $O(k)$ 且零 OS 堆交互。
- **派生缓存版本递增**：任何经由 `block_bytes_mut` 或 `block_bytes_pair_mut`（要求 $a \neq b$ 从而保证两块 64 KiB 区域完全不相交，实现跨块实体迁移零额外分配）的写借用均会自动递增 `header.version`（`wrapping_add(1)`），下游渲染快照构建器可借此实现脏块增量同步；仅纯非渲染模拟元数据允许调用不递增版本的 `block_metadata_mut`。

### 3.5 固定步长累积器与防漂移/防回退规则

`EngineClock`（[`time.rs`](../../crates/engine-core/src/time.rs)）驱动全局共享的 $f_{\text{fixed}} = 60\text{ Hz}$ 模拟节拍（$\Delta t_{\text{fixed}} = 1/60\text{ s}$）。

1. **实时输入限幅与时间缩放**：在 `FrameInput::interactive(real_s, scale)` 中，对非有限或非正输入安全归零（若 `scale <= 0` 或非有限则进入 `TimeMode::Paused` 且不累积欠账）；对有效缩放时间施加实时上限 $T_{\max} = \text{REALTIME\_LIMIT} = 0.05\text{ s}$（至多 3 个 60 Hz 步长，防止死亡螺旋）：

$$
\Delta t_{\text{game}} = \min\bigl(\max(\Delta t_{\text{real}}, 0) \cdot s,\; 0.05\bigr), \qquad \Delta t_{\text{dropped}} = \Delta t_{\text{real}} \cdot s - \Delta t_{\text{game}}
$$

自由观察相机使用 `view_dt()`，在 `Interactive` 与 `Paused` 模式下均直接取 $\min(\Delta t_{\text{real}}, 0.05)$，实现暂停时相机仍可顺畅漫游。

2. **双精度小数步长累积与边界吸附**：以步数分数 $r_{k-1} \in [0, 1)$（`self.fraction: f64`）记录上一帧余量，第 $k$ 帧推进公式为：

$$
\tau_k = r_{k-1} + \Delta t_{\text{game}, k} \cdot f_{\text{fixed}}
$$

$$
c_k = \left\lfloor \tau_k + 10^{-12} \right\rfloor, \qquad r_k = \max(\tau_k - c_k,\; 0)
$$

数值保障项 $+10^{-12}$ 消除了 IEEE-754 浮点除法误差（例如 $144\text{ Hz}$ 离线录制经过 144 帧后，$\sum 60/144$ 可能得到 $59.99999999999999$，吸附后精确完成 60 步且 10 秒内绝对时间误差 $< 10^{-10}\text{ s}$）。

3. **插值权重 $\alpha$ 与单步防回退**：逻辑上 $\alpha = \text{accum} / \Delta t_{\text{fixed}} = r_k$，但为防止单步调试（`TimeMode::SingleStep`）观察最新模拟态后，在恢复高刷帧且尚未跨过下一个整步（$c_k = 0$）时姿态回退到旧状态，`EngineClock::advance` 定义：

$$
\alpha_k = \begin{cases}
1.0, & \text{若 } \text{mode} = \text{SingleStep} \;\lor\; (c_k = 0 \land \alpha_{k-1} = 1.0), \\
\operatorname{f32}(r_k), & \text{其他情况}
\end{cases}
$$

本帧总推进游戏时间精确守恒为：

$$
t_{\text{end}, k} = \frac{\text{last\_step}_k + r_k}{f_{\text{fixed}}}, \qquad \text{last\_step}_k = \text{last\_step}_{k-1} + c_k
$$

### 3.6 DAG 系统图拓扑排序、冒险推导与并行分层

`SystemPlan::compile`（[`system_graph.rs`](../../crates/engine-core/src/system_graph.rs)）将一组声明式 `SystemSpec`（包含 `after` / `before` 显式边及 `reads` / `writes` 资源集）编译为确定性执行计划：

1. **显式边构建与保序 Kahn 拓扑排序**：以稠密声明索引 $i \in \{0, \dots, n-1\}$ 建图，维护各节点入度 $\deg^-(i)$，将所有 $\deg^-(i)=0$ 的节点放入最小堆 `BinaryHeap<Reverse<usize>>`。每步弹出最小声明索引节点，使其在所有满足偏序约束的合法拓扑序列中字典序最小（最大限度保持声明顺序），时间复杂度 $O((V+E)\log V)$。
2. **最小有向环提取**：若输出序列长度 $< V$，图存在环。算法从任意剩余入度非零节点出发，沿入度非零的前驱逆向回溯直至首次重复访问节点 $v$，截取路径切片并反转，精确报告纯环路（排除挂在环下游的非环节点）。
3. **基于显式序的数据冒险定向**：按拓扑序遍历每个系统的 `reads` 与 `writes`，通过每资源状态机 `AccessHistory { writer, readers }` 自动注入三类数据依赖边（同时过滤自环且允许多个只读系统并发重叠）：
   - **RAW（写后读）**：若存在前驱 `writer` $w \neq s$，加入边 $w \to s$；
   - **WAW（写后写）**：当前访问为写且存在前驱 `writer` $w \neq s$，加入边 $w \to s$；
   - **WAR（读后写）**：当前访问为写时，清空活跃读集合 `readers`，对每个 $r \neq s$ 加入边 $r \to s$，并更新 `writer = Some(s)`。
4. **并行波次分层（Longest Path Leveling）**：按拓扑序对每条有向边 $(u, v)$ 执行动态规划松弛：

$$
L(v) = \max\bigl(L(v),\; L(u) + 1\bigr), \qquad L_{\text{init}}(v) = 0
$$

同层 $L(u) = L(v)$ 的系统不存在直接或间接数据/顺序依赖，可安全并行派发。此外，`SystemGraph::preserve_dependencies()` 会冻结已编译前缀依赖图（`base: Option<Arc<SystemPlan>>`），确保后续场景插件通过 `before` 注入钩子时不会意外反转基础系统间已推导的读写方向。

---

## 4. 运行时逻辑与执行流程

### 4.1 帧时钟推进与多子系统同步流

每帧在应用/运行时边界构造唯一的 `FrameInput`，经由 `EngineClock::advance` 生成不可变 `FrameTime`，分别携带 `StepPlan`（60 Hz 步长与 $\alpha$）、`history_epoch`（时间抗锯齿/重投影历史代）与 `game_end_s` 分发给世界、物理与渲染子系统：

```mermaid
flowchart LR
    App["App / Runtime 边界"] -->|"构造 FrameInput (Interactive / Offline / Paused / SingleStep)"| Clock["EngineClock::advance()"]
    Clock -->|"产出 FrameTime (frame_id, history_epoch, StepPlan)"| World["engine-world (ECS 逻辑与插值)"]
    Clock -->|"StepPlan::ids() 步进序列"| Physics["engine-physics / engine-mover (60 Hz 固定步)"]
    Clock -->|"alpha 与 resets_history()"| Render["engine-render-core (插值渲染与 TAA 历史重置)"]
    Clock -->|"frame_id 绑定上下文"| Trace["Trace::frame(frame_id) (按步长过滤采样)"]
```

### 4.2 `SystemGraph` 懒编译与前缀锁定生命周期

`SystemGraph<T>` 使用 `OnceLock<Result<Arc<SystemPlan>, String>>` 缓存编译结果，任何结构变更（`add` / `constrain`）均通过 `compiled.take()` 触发失效，而热路径通过 `plan()` 零锁获取不可变 `Arc<SystemPlan>`：

```mermaid
stateDiagram-v2
    [*] --> Building: "SystemGraph::default()"
    Building --> Building: "add(spec, task) / constrain(a, b)"
    Building --> Compiled: "plan() 首次编译 (OnceLock::get_or_init)"
    Compiled --> Compiled: "热路径 plan() / tasks_mut() (零重建)"
    Compiled --> PinnedBase: "preserve_dependencies() 锁定前缀依赖"
    PinnedBase --> Building: "场景插件 add(hook) (compiled.take())"
    Building --> CompileError: "plan() 检测到重名 / 缺失引用 / 有向环"
```

### 4.3 `Trace` 有界采集与导出线程模型

- **无全局当前帧**：`TraceFrame<'a>` 携带 `frame`、`step`、`request` 显式随任务闭包传播，彻底规避跨线程或异步任务串帧。
- **线程本地弱引用缓存**：每个工作线程在 `thread_local! CACHE` 中缓存 `(session_id, Weak<Lane>)`，长生命周期线程池不会反向持有并泄漏旧捕获会话的 `Arc<Session>`。单会话最多允许 `MAX_LANES = 256` 条线程通道，每条通道超出 `events_per_lane` 上限时静默丢弃并原子递增 `dropped` 计数。
- **安全 GPU 时间轴分离**：`Trace::export` 将 CPU 事件写入 `pid = 1`，将 GPU Pass 按 `(frame, queue)` 聚合并在 CPU 最大时间点之后以 $+100\text{ }\mu\text{s}$（`100_000` ns）间隔顺序排布到 `pid = 2`，绝不伪造未经硬件校准的 CPU/GPU 绝对时钟对齐。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 上游输入与下游消费者

- **上游依赖**：无任何 workspace 内部 crate；外部仅依赖 `anyhow`、`bytemuck`、`glam`、`serde`、`serde_json`。
- **下游消费矩阵**：几乎被所有上层 crate 直接依赖：
  - `engine-jobs`、`engine-assets`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`
  - `engine-telemetry`（启用 `bridge` feature 时可选依赖）
  - `engine-rhi-vulkan`、`engine-render-core`、`engine-runtime`
  - `scene-afterlight`、`scene-kovir`、`citadel-studio`

### 关键跨模块契约与线程归属

| 契约类型 | 生产者 | 消费者 | 线程归属与同步约束 |
| --- | --- | --- | --- |
| `EntityId` / `EntityTags` | `engine-world` | 全引擎子系统 | 纯值类型（`Copy + Send + Sync + Pod`），跨块迁移保持稳定 |
| `WorldMemoryArena` | `engine-world` 独占持有 | 区块 SoA 存储 | `Send + Sync`，通过 `&self` / `&mut self` 借用检查保障无数据竞争 |
| `TagRegistry` | 全局 `OnceLock` 单例 | 引擎/场景/插件 | 内部 `RwLock`，读查询无写锁竞争，注册幂等且单调递增位号 `40..128` |
| `TraversalMotion` / `MotionProgram` | `engine-uaf` 实现 trait | `engine-mover` 固定步调用 | 要求 `Sync`，只读共享动画数据，步进游标归属各角色实例 |
| `Trace` / `TraceFrame` | `engine-runtime` 创建并分发 | 工作线程 / IO / 渲染提交线程 | `Trace` 可廉价克隆（`Option<Arc<Session>>`）；`export()` 需在刷新所有生产者后的同步点调用 |

### CI 依赖边界（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

`crates/engine-runtime/tests/module_boundaries.rs` 在测试期通过 `cargo metadata --no-deps --offline --locked` 强校验工作空间依赖图：
- **禁止反向依赖场景**：任何 `engine-*`（包括 `engine-core`）不得依赖 `scene-*`。
- **运动契约解耦**：`engine-uaf` 严禁依赖 `engine-mover` 或 `engine-physics`，二者必须通过 `engine-core::motion`（`TraversalMotion`、`MotionProgram`、`RootMotionDelta`）交互。
- **遥测与 UI 隔离**：`engine-telemetry` 仅允许依赖 `engine-core` 与 `engine-jobs`，确保监控数据契约保持轻量化。

---

## 6. 验证命令与测试覆盖

### 验证命令

```powershell
# 运行 engine-core 全部单元测试
cargo test -p engine-core

# 检查全工作空间模块依赖边界（含 motion 契约隔离规则）
cargo test -p engine-runtime --test module_boundaries
```

### 单元测试覆盖清单

| 测试模块 | 测试用例 | 验证目标 |
| --- | --- | --- |
| [`arena.rs`](../../crates/engine-core/src/arena.rs) | `arena_alloc_pair_and_free` | 64 KiB 块分配、双块互斥借用零拷贝迁移与整批归还计数 |
| [`tags.rs`](../../crates/engine-core/src/tags.rs) | `custom_tags_allocate_unique_non_colliding_bits` | 自定义标签在 `40..128` 槽位唯一分配、幂等重注册与位名描述 |
| [`time.rs`](../../crates/engine-core/src/time.rs) | `offline_samples_conserve_steps_and_time` | 1/10/24/30/59/60/120/144/240 FPS 离线 10 秒精确守恒 600 步与零 fps 错误校验 |
| [`time.rs`](../../crates/engine-core/src/time.rs) | `pause_and_single_step_preserve_fraction_without_catch_up` | 暂停零欠账、单步 $\alpha=1.0$ 与恢复短帧防回退 |
| [`time.rs`](../../crates/engine-core/src/time.rs) | `only_realtime_discards_excess_scaled_time` | 异常浮点清洗、实时 50 ms 上限丢弃统计与慢动作 `view_dt` 解耦 |
| [`system_graph.rs`](../../crates/engine-core/src/system_graph.rs) | `extending_a_group_keeps_data_and_order_edges_without_serializing_it` | `preserve_dependencies()` 保留已有拓扑及并发度，并在新成环时准确报错 |
| [`system_graph.rs`](../../crates/engine-core/src/system_graph.rs) | `insert_between_declared_systems_and_find_hazards` | 中间插入系统时的显式排序、读写冒险推导与 `GraphSnapshot` 边标签 |
| [`system_graph.rs`](../../crates/engine-core/src/system_graph.rs) | `diagnose_only_the_cycle` | 重名检测、缺失依赖报错、最小环精确隔离（排除无关下游节点）与自环检测 |
| [`system_graph.rs`](../../crates/engine-core/src/system_graph.rs) | `read_read_can_overlap_and_in_place_access_does_not_cycle` | R-R 并行重叠与单系统原位读改写不产生自环 |
| [`trace/export.rs`](../../crates/engine-core/src/trace/export.rs) | `startup_survives_benchmark_warmup_without_tracing_frame_zero` | 启动追踪独立于步长过滤并记录为 `frame: 0` |
| [`trace/export.rs`](../../crates/engine-core/src/trace/export.rs) | `sampling_limits_and_independent_sessions` | 步长过滤、事件上限丢弃计数、多会话隔离、跨线程 GPU Pass 偏移与排布 |
