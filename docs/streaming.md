# 开放世界流式分区与多级资源流送协调（World Partition & Streaming）

> **关联模块文档**：[`engine-world`](./modules/engine-world.md) · [`engine-jobs`](./modules/engine-jobs.md) · [`engine-assets`](./modules/engine-assets.md) · [`engine-render-core`](./modules/engine-render-core.md) · [`engine-procgen`](./modules/engine-procgen.md)  
> **关联专题文档**：[世界存储与双域 ECS](./world-ecs.md) · [内存布局与对齐](./memory-layout.md) · [引擎时钟与因果时间戳](./engine-time.md)

---

## 1. 模块角色与架构定位

`NewRustEngine` 的开放世界流式体系横跨**世界存储层（`engine-world`）**、**并发 I/O 基础设施层（`engine-jobs`）**、**离线/按需资产格式层（`engine-assets`）**与**渲染内核层（`engine-render-core`）**，通过统一的共享 `IoPool` 多车道隔离机制，在无需全局锁或主线程卡顿的前提下协同四大流送管线：

1. **World Partition 三态空间单元流式（`engine-world`）**：完全对齐 UE 5.10 `EWorldPartitionRuntimeCellState` 三态驻留（`Unloaded / Loaded / Activated`）、全引擎统一 **128 m** 默认区块网格、量化位姿哈希跳过（`4 m / 10°`）、速度+视线复合权重（$r_d \cdot r_\theta$）、`LooseHierarchicalGrid` 1/4 单元外伸自动晋升、零 I/O 的 $O(1)$ `Loaded <-> Activated` 切换、慢流式碰撞保护与持久化增量层（`WorldPersistenceStore`）；物理/动画/移动/AI 的激活完全解耦并归属各自模块独立决策；
2. **UE 5.10 `FastGeo` 静态合并加速与 HLOD 远景/5 帧 GPU 预热（`engine-world::fast_geo` / `representation` + `engine-render-core::static_scene`）**：静态世界物件统一经 `FastGeoCellTransformer` 按 `(mesh, material, assembly, tint, tags, max_draw_distance)` 聚合为 `FastGeoStaticCluster` 并启用 UE `Auto` FP32/FP64 自适应变换压缩（$\varepsilon_p=5\times10^{-4}\text{ m}, \varepsilon_r=10^{-4}, \varepsilon_s=10^{-4}$）；HLOD 消除 $129\text{–}16,384$ 三角简化死区并区分 `HlodLayerType::{Instancing, MergedMesh, SimplifiedMesh}`，全实机场景默认激活 GT $\leftrightarrow$ RT 双向 5 帧 GPU 驻留预热闸门（含中断自动重置与 UE `ScreenPixels` / `VTRequestedPixels` 预取 sizing）；
3. **`.ndag` v12 虚拟几何流送（`engine-assets::dag_paging` + `engine-render-core::geometry_streaming`）**：常驻 64 KiB 根页池 + 256 MiB（2048 × 128 KiB）流送页池，通过投影像素误差领先 20% 预取、GPU Feedback 优先级驱动、无环父链保护与 `FixupChunk` 同批原子装卸保证 100% 水密；
4. **`.vtex` v5 稀疏虚拟纹理（SVT）与运行时虚拟纹理（RVT）（`engine-assets::bcn` + `engine-render-core::virtual_texture`）**：3 组 $28\times 28$ 物理瓦片图集池（每瓦片含 4 px 边界共 $136\times 136$ px）、65,536 项无冲突线性页表、8 步精细化淡入与世界空间脏区多 Mip 失效重烘。

---

## 2. 核心文件布局与源码索引

| 所属管线 | 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- | :--- |
| **共享异步 I/O 池** | [`crates/engine-jobs/src/io.rs`](../crates/engine-jobs/src/io.rs)、[`worker.rs`](../crates/engine-jobs/src/io/worker.rs) | `IoPool`、`IoLane`、`IoRequest`、`IoTicket<T>`、`IoContext` | 1–32 阻塞线程、按车道独立请求数/字节配额、防饥饿老化调度与每线程 16 槽文件句柄 LRU |
| **分区配置与核心状态** | [`crates/engine-world/src/streaming.rs`](../crates/engine-world/src/streaming.rs) | `ChunkResidency`、`StreamingConfig`、`ElevatedHorizon`、`SlowStreamingPolicy`、`StreamingSource`、`ChunkBlueprint` | 三态枚举（`Unloaded / Loaded / Activated`）、128 m 默认网格、4 m/10° 量化哈希早退、高空视界抬升与慢流式碰撞保护 |
| **活动域契约与模块自治激活** | [`crates/engine-world/src/streaming/activation.rs`](../crates/engine-world/src/streaming/activation.rs)、[`engine-physics/src/activation.rs`](../crates/engine-physics/src/activation.rs)、[`engine-uaf/src/activation.rs`](../crates/engine-uaf/src/activation.rs)、[`engine-mover/src/activation.rs`](../crates/engine-mover/src/activation.rs) | `ActivationBand`（`engine-core`）、`SimulationDomain`、`SystemActivity`、`PhysicsActivationConfig`、`UafActivationConfig`、`MoverActivationConfig` | `World::stream` 永不修改模拟标签；各模块消费 `drain_residency_changes()` 按独立迟滞环自主激活/休眠 |
| **视锥覆盖与多视图计划** | [`crates/engine-world/src/streaming/view.rs`](../crates/engine-world/src/streaming/view.rs) | `ViewCoverage`、`StreamView`、`StreamPlan`、`MultiViewStreamPlan`、`Retention` | 极点连续展宽视锥增益、保守 AABB 对齐上界、速度+视线 $r_d \cdot r_\theta$ 优先级、分屏多视口并集与时间滞留 |
| **稀疏索引与 `LHGrid` 晋升** | [`crates/engine-world/src/streaming/index.rs`](../crates/engine-world/src/streaming/index.rs) | `StreamIndex`、`Transition::new`、`LooseHierarchicalGrid` | 排序 Z/X 窗口检索 + 超大 `content_bounds` 自动 `LHGrid`（1/4 单元外伸）晋升与分级优先级 |
| **世界单元异步读写与 O(1) 切换** | [`crates/engine-world/src/streaming/queue.rs`](../crates/engine-world/src/streaming/queue.rs)、[`cell.rs`](../crates/engine-world/src/streaming/cell.rs)、[`world/partition.rs`](../crates/engine-world/src/world/partition.rs)、[`partition/build.rs`](../crates/engine-world/src/world/partition/build.rs) | `StreamQueue`、`.wcell` v1–v3 统一解码、`WorldPartition`、`Build::step` / `toggle_residency` | `"WorldCell"` 车道（上限 32）、CRC32 校验、1.5 ms / 2048 行分帧构建与零 I/O `Loaded <-> Activated` 切换 |
| **持久化增量层** | [`crates/engine-world/src/persistence.rs`](../crates/engine-world/src/persistence.rs) | `WorldPersistenceStore`、`ChunkDelta`、`AuthoredSlotKey`、`PersistedEntityState` | 不可变 `.wcell` 之上的销毁/变更/动态实体 SaveGame 增量层（`postcard` + JSON） |
| **`FastGeo` 静态合并加速** | [`crates/engine-world/src/fast_geo.rs`](../crates/engine-world/src/fast_geo.rs)、[`crates/engine-render-core/src/static_scene.rs`](../crates/engine-render-core/src/static_scene.rs) | `FastGeoStaticCluster`、`FastGeoTransformMode`、`FastGeoCellTransformer`、`FastGeoPage` | 零实体静态视觉/碰撞合批、UE `Auto` FP32/FP64 压缩与 `HiGen` 128 m/64 m 统一接入 |
| **HLOD 远景构建与 5 帧预热** | [`crates/engine-world/src/representation.rs`](../crates/engine-world/src/representation.rs)、[`crates/engine-render-core/src/static_scene/aggregate.rs`](../crates/engine-render-core/src/static_scene/aggregate.rs)、[`handoff.rs`](../crates/engine-render-core/src/static_scene/handoff.rs) | `RepresentationIndex`、`PrewarmRequest`、`HlodLayerType`、`Handoffs` | 128 m L0 远景、`HC03` 无死区 QEM 简化、双向 GT↔RT 5 帧 GPU 驻留闸门与 0.15 s 屏幕门淡入 |
| **`.ndag` v12 虚拟几何流送** | [`crates/engine-assets/src/dag_paging.rs`](../crates/engine-assets/src/dag_paging.rs)、[`crates/engine-render-core/src/geometry_streaming.rs`](../crates/engine-render-core/src/geometry_streaming.rs) | `PagedDagMetadata`、`FixupChunk`、`GeometryStreamingSystem`、`ViewHints` | 64 KiB 根页 + 128 KiB 流送页池、领先 20% 投影预取、CRC32 与同批原子切页 |
| **`.vtex` v5 SVT / RVT 流送** | [`crates/engine-assets/src/bcn/archive.rs`](../crates/engine-assets/src/bcn/archive.rs)、[`crates/engine-render-core/src/virtual_texture.rs`](../crates/engine-render-core/src/virtual_texture.rs)、[`rvt.rs`](../crates/engine-render-core/src/virtual_texture/rvt.rs) | `VirtualTextureSystem`、`advance_refinement`、`RuntimeVirtualTexture`、`RvtDirtyRect` | 3 物理图集池、8 步精细化淡入、自适应 Mip 偏置与世界脏区多 Mip 失效 |
| **多尺度 `HiGen` PCG 覆盖层** | [`crates/engine-procgen/src/higen.rs`](../crates/engine-procgen/src/higen.rs) | `HiGenScheduler`、`HiGenCellKey`、`HiGenDelta` | 相机朝向加权多尺度生成与 `0x2000_0000..=0x3FFF_FFFF` `FastGeoPage` 挂载 |

---

## 3. 核心算法原理与数学推导

### 3.1 UE 5.10 三态驻留状态机、量化哈希跳过与模块自治模拟激活

空间区块宽统一默认 $S = \text{chunk\_size\_m} = 128.0\text{ m}$，世界双精度坐标 $\mathbf{p} \in \mathbb{R}^3$ 映射到整数格坐标与单元格中心：

$$
\mathbf{c}(\mathbf{p}) = \left(\left\lfloor \frac{p_x}{S} \right\rfloor,\; 0,\; \left\lfloor \frac{p_z}{S} \right\rfloor\right), \qquad \mathbf{m}(\mathbf{c}) = \bigl((c_x + 0.5)S,\; (c_z + 0.5)S\bigr)
$$

#### 1. 三态驻留模型与零 I/O $O(1)$ 激活切换（[`streaming.rs`](../crates/engine-world/src/streaming.rs)、[`world/partition.rs`](../crates/engine-world/src/world/partition.rs)）
`ChunkResidency` 严格收敛为与 UE 5.10 `EWorldPartitionRuntimeCellState` 一致的三态：
- `Unloaded (0)`：未在内存中，远景由独立 `RepresentationIndex` + `StaticScene` HLOD 覆盖；
- `Loaded (1)`：冷数据已解码并暂存进 64 KiB 块与 `SpatialChunk::staged_fast_geo`，对渲染提取与全部模拟系统**不可见**（`World::is_entity_activated(id) == false`）；
- `Activated (2)`：单元格及 `FastGeoPage` 挂载就绪，向渲染快照与各模拟模块开放。

从 `Loaded` 晋升至 `Activated` 或回退至 `Loaded` 通过 `toggle_residency` 在 **$O(1)$ 时间内原地翻转枚举并装卸 `staged_fast_geo`**，零磁盘 I/O、零实体重建，并向纯值通道记录 `(residency_entered, residency_exited)`。

#### 2. 量化位姿哈希早退（对标 UE `ComputeUpdateStreamingHash`）
在每帧无待处理 I/O、无在建区块、无滞留计时、无未完成 HLOD 预热时，将全部流式源坐标按 $q_p = \text{location\_quantization\_m}$（默认 $4.0\text{ m}$）量化、视线朝向按 $q_\theta = \text{rotation\_quantization\_deg}$（默认 $10.0^\circ$）量化并计算 64-bit FNV-1a 哈希；若与上帧哈希一致则整帧跳过单元格扫描与重排序（`skipped_updates += 1`）。

#### 3. 彻底解耦的模块自治激活（Physics / UAF / Mover / AI）
`World::stream` **绝不**修改 `PHYSICS_ACTIVE` 或 `UAF_ACTIVE` 标签。每帧由 `engine-runtime` 单次排空 `world.drain_residency_changes()` 并广播给各自模块：
- **`engine-physics`（`PhysicsActivationConfig`）**：独立管理刚体 `body` 迟滞环（默认 `128..144 m`）与静态查询 `query` 迟滞环（默认 `192..224 m`），通过 `BodyBindings::refresh_activity` 与 `World::set_entity_domain_active` 自主开关 `PHYSICS_ACTIVE`；
- **`engine-uaf`（`UafActivationConfig`）**：独立管理 `active` 迟滞环（默认 `128..144 m`）与远景降频阈值 `reduced_rate_m`（默认 `64 m`）；
- **`engine-mover`（`MoverActivationConfig`）**：独立管理 `active` 迟滞环（默认 `128..144 m`）；
- **静态渲染缓存零抖动**：`World::set_entity_activity` 经由 `block_metadata_mut` 原地改写模拟位，**绝不递增 64 KiB 块版本号**，避免物理/动画激活翻转导致 `RenderWorld` 静态渲染页无效重建。

#### 4. 双环迟滞、高空视界抬升与前向视锥展宽（[`view.rs`](../crates/engine-world/src/streaming/view.rs)）
基于加载半径 $R_{\text{load}}$（默认 $256\text{ m}$）、预加载外环 $R_{\text{preload}} = R_{\text{load}} + M_{\text{preload}}$（默认 $+128\text{ m}$）、环迟滞 $h_{\text{ring}}$（默认 $28.0\text{ m}$）与高空 HLOD 视界抬升（`ElevatedHorizon`）：

$$
R_{\text{hlod,eff}} = \min\!\Bigl(R_{\text{hlod,base}} + \max\!\bigl(\max(y_{\text{view}}, y_{\text{pred}}) - y_{\text{start}},\; 0\bigr)\cdot k_{\text{elev}},\; R_{\text{elev,max}}\Bigr)
$$

对视线单位向量 $\hat{\mathbf{d}}$、垂直视场角 $\text{fov}_y$ 与宽高比 $\text{aspect}$，设 $t_v = \tan(\text{fov}_y / 2)$、前向投影分量 $\text{front} = \|\hat{\mathbf{d}}_{xz}\| - |\hat{d}_y|\,t_v$、水平等效半角 $\theta_{\text{half}} = \operatorname{atan2}(t_v\cdot\text{aspect},\, \max(\text{front}, 0))$。在俯仰逼近垂直极点时引入全向平滑增益 $\text{omni} = 1 - \operatorname{smoothstep}(6\cdot\text{front})$；对任意中心偏移 $\boldsymbol{\Delta}$、半宽 $\mathbf{h}$ 的单元或 HLOD 父节点，取保守对齐上界：

$$
\text{dot}_{\max} = \hat{\mathbf{f}}\cdot\boldsymbol{\Delta} + |\hat{\mathbf{f}}|\cdot\mathbf{h}, \qquad
\text{align} = \begin{cases}
\dfrac{\text{dot}_{\max}}{d_{\text{edge}}}, & \text{dot}_{\max} \ge 0 \\[6pt]
\dfrac{\text{dot}_{\max}}{\|\,|\boldsymbol{\Delta}| + \mathbf{h}\,\|}, & \text{dot}_{\max} < 0
\end{cases}
$$

在 $[\cos(\theta_{\text{half}} + 45^\circ),\; \cos(\theta_{\text{half}} + 12^\circ)]$ 区间经三次平滑步插值并混合 $\text{omni}$ 得前向增益 $g \in [0, 1]$，激活与预加载有效半径分别为：

$$
R_{\text{act}} = R_{\text{load}} + h_{\text{ring}}\cdot\mathbb{I}[\text{cur} \ge \text{Activated}] + \Delta_{\text{act}}\cdot g
$$

$$
R_{\text{load,eff}} = R_{\text{load}} + M_{\text{preload}} + h_{\text{ring}}\cdot\mathbb{I}[\text{cur} \ge \text{Loaded}] + \Delta_{\text{load}}\cdot g
$$

同时 `Retention` 计时器在角色短暂转身时保持已激活单元格不立刻回退，但在镜头切换（`dt == None`）时立即失效。

### 3.2 `MultiViewStreamPlan`、UE `RuntimeHashSet` 复合优先级与 `LHGrid` 晋升

1. **多视口并集（`MultiViewStreamPlan`，[`view.rs`](../crates/engine-world/src/streaming/view.rs)）**：面向分屏多人、画中画与传送门，对 $V$ 个活跃 `(StreamSources, StreamView)` 独立构造 `StreamPlan` 并取严格并集：

$$
\text{target}_{\text{multi}}(\mathbf{c}) = \max_{1 \le v \le V} \text{target}_v(\mathbf{c}), \qquad \text{reach}_{\text{multi}} = \max_{1 \le v \le V} \text{reach}_v
$$

2. **UE `RuntimeHashSet` 速度+视线复合权重（$r_d \cdot r_\theta$）与分级转换优先级（[`view.rs`](../crates/engine-world/src/streaming/view.rs)、[`index.rs`](../crates/engine-world/src/streaming/index.rs)）**：每个 `StreamingSource` 携带优先级字节 $p_i \in [0, 255]$（权重 $w_i = 1 - p_i / 255$）、`target_state`（`Loaded` 或 `Activated`）、速度矢量与视线方向，计算归一化距离比 $r_d = \operatorname{clamp}(d_{\text{edge}} / R_{\text{load}}, 0, 1)$ 与视线/速度夹角因子 $r_\theta$ 构成复合排序分 `sort_priority` $= r_d \cdot r_\theta$。分级转换基准优先级与有效距离为：

$$
\text{priority} = \operatorname{sat\_add}\Bigl(\text{base}(\text{cur} \to \text{des},\; g),\; \lfloor 2000 \cdot w \rfloor \cdot \mathbb{I}[\text{base} < 63000 \land \text{des} \neq \text{Unloaded}]\Bigr)
$$

$$
d_{\text{eff}}^2 = d^2 \cdot (1 - 0.65\, g) \cdot (1.5 - 0.5\, w)
$$

基准优先级阶梯如下：

| 状态跃迁 | 基准优先级 | 设计意图 |
| :--- | ---: | :--- |
| `Loaded -> Activated` | `65535` (`u16::MAX`) | 零 I/O $O(1)$ 原地激活已预热单元格，最高优先级 |
| `Unloaded -> Activated` | `63000` | 冷加载高优激活单元格（含碰撞关键保护） |
| `Activated -> Loaded` | `56000` | 及时退出激活态并释放渲染可见性与模块模拟占用 |
| `Unloaded -> Loaded`（$g > 0.5$） | `50000` | 正前向 128 m 单元格冷预加载 |
| `Unloaded -> Loaded` | `42000` | 侧向/背向 128 m 单元格后台预加载 |
| `* -> Unloaded` | `1000` | 远距离整页淘汰卸载 |

3. **`LooseHierarchicalGrid` 超大单元格自动晋升（[`index.rs`](../crates/engine-world/src/streaming/index.rs)）**：普通 128 m 单元格走缓存友好的排序 Z/X 二分窗口扫描；携带超大 `ChunkBlueprint::content_bounds` 的地标单元格自动注册至 `LooseHierarchicalGrid<IVec3>`（默认 1/4 单元外伸容忍 $\rho = 0.25$），确保跨格地标零漏检流式加载。

### 3.3 `IoPool` 多车道配额隔离与防饥饿老化调度

共享 `IoPool`（[`crates/engine-jobs/src/io.rs`](../crates/engine-jobs/src/io.rs)）使用 1–32 条独立阻塞 OS 线程（默认 `io_workers = 4`），避免磁盘 I/O 阻塞 Rayon 计算池。全局等待队列上限 $|Q| \le 256$，不同子系统注册独立 `IoLane` 实现双维度背压隔离（请求数 $R_{\max}$ 与预估字节数 $B_{\max}$），其中 `StreamQueue` 申请 `"WorldCell"` 车道（上限 `MAX_PENDING + 1 = 33` 请求、$512\text{ MiB}$ 预算）。

每次工作线程出队时计算老化优先级得分，杜绝持续高优请求饿死低优背景单元：

$$
\text{age}_j = \max(D - q_j,\; 0), \qquad \text{score}_j = p_j + 1024 \cdot \text{age}_j, \qquad j^* = \arg\max_{j \in Q} \bigl(\text{score}_j,\; -\text{id}_j\bigr)
$$

即便不断注入 $p_{\max} = 65535$ 的最高优任务，最低优先级任务（$p_0 = 0$）在最多 $\lceil 65535 / 1024 \rceil = 64$ 次派发后得分即达到 $65536 > 65535$ 而必然出队。每个工作线程本地维护 16 槽 `(PathBuf, generation, File)` LRU 文件句柄缓存，并经由 `Permit::settle()` 原子位实现 `completed / failed / cancelled` 单次终态结算，被 `drop(ticket)` 取消且正在执行的任务仍保留配额直到读取退出，绝不突破内存预算。

### 3.4 `.wcell` v3 四层目录、分帧增量构建与 `WorldPersistenceStore`

1. **`.wcell` v1–v3 统一冷加载与 `FastGeoCellTransformer`（[`cell.rs`](../crates/engine-world/src/streaming/cell.rs)、[`fast_geo.rs`](../crates/engine-world/src/fast_geo.rs)）**：文件头 72 B 包含魔数 `"NRECell\0"`（8 B）、版本 `3`（4 B）、单元坐标 `IVec3`（12 B）以及 4 条 12 B 层目录项（`len: u64` + `crc32: u32`，向后兼容 v1/v2）。三态模型下冷加载一次读取单元格完整内容（`shared + detail + fast_geo`），由 `FastGeoCellTransformer` 将静态细节几何与静态碰撞体打包为同质 `FastGeoStaticCluster`（支持 UE 5.10 `Auto` 相对单元原点 FP32 压缩，逐实例校验 $\varepsilon_p \le 5\times10^{-4}\text{ m}, \varepsilon_r \le 10^{-4}, \varepsilon_s \le 10^{-4}$，超限自动退回 FP64）与无 ECS 碰撞代理 `FastGeoCollider`。
2. **分帧增量装配与慢流式碰撞保护（[`partition/build.rs`](../crates/engine-world/src/world/partition/build.rs)、[`streaming.rs`](../crates/engine-world/src/streaming.rs)）**：解码得到的 `CellRows` 在主线程经 `Build::step` 受限于 `max_spawns_per_frame = 2048` 与 `commit_budget_ms = 1.5 ms`（每 32 行检测耗时）逐步装入预留槽位与暂存组件表；发布为 `Loaded` 时保持隐藏，`Loaded <-> Activated` 原地 $O(1)$ 切换。若目标 `Activated` 单元在 `warning_ratio * loading_range`（$50\%$）内未就绪则置 `SlowStreamingState::Warning`，进入 `block_ratio * loading_range`（$25\%$）则置 `Blocking`；当启用 `SlowStreamingPolicy::strict()`（`block_on_collision_miss = true`）时同步冲刷碰撞关键单元后才返回，杜绝穿地。
3. **不可变蓝图上的持久化增量层（[`persistence.rs`](../crates/engine-world/src/persistence.rs)）**：每实体通过 `AuthoredSlotKey { layer: AuthoredLayerKind, index: u32 }` 绑定唯一作者身份。`WorldPersistenceStore` 按区块坐标记录 `ChunkDelta { destroyed_slots, mutated_slots, runtime_entities }`。区块卸载重装时，`World::prepare_row` 自动跳过 `destroyed_slots`、覆写 `mutated_slots` 的变换/标签/自定义字节，并支持完整 SaveGame 二进制（`postcard`）与 JSON 往返序列化。

### 3.5 与 `.ndag` v12 虚拟几何、`.vtex` SVT / RVT 的跨层流送协调

当空间区块装入并提取至渲染快照后，GPU 侧两套虚拟分页引擎通过同一共享 `IoPool` 接力完成几何与纹理的亚像素级按需流送：

1. **`.ndag` v12 虚拟几何流送（[`geometry_streaming.rs`](../crates/engine-render-core/src/geometry_streaming.rs)）**：
   - 物理显存池分为永不淘汰的 **64 KiB 根页池**（按 32 MiB / 512 页扩展，最多 16 Bank = 8,192 页）与 **256 MiB（2048 × 128 KiB）流送页池**（在途挂起上限 128 页 = 16 MiB 主机内存）。
   - 资产注册时将各页父割误差 $e_{\text{parent}}(p)$ 沿无环依赖拓扑（满足 $\text{page}(\text{parent}) \le \text{page}(\text{child})$）反向传播至全部祖先页。每帧取可见实例最大投影缩放 $\text{ppu}_{\max} = \max_k \frac{f_{\text{px}} s_k}{\max(\|\mathbf{c}_k - \mathbf{p}_{\text{cam}}\|_2 - R_k,\; 0.25)}$，领先 GPU 裁剪阈值（`BASE_ERROR_PX = 0.375 px`）20% 触发预读：

$$
e_{\text{proj}}(p) = e_{\text{parent}}(p) \cdot \text{ppu}_{\max} \ge \theta_{\text{prefetch}} = \frac{0.375}{1.2} = 0.3125\text{ px}
$$

   - 后台读取经 CRC32 校验与局部索引零填充逆向解压后，预估对齐上传成本 $\text{upload\_cost}(p) = |\text{payload}| + 16 + 16(|\text{part\_fixups}| + |\text{parent\_fixups}|)$，在**同一帧 Transfer 批**内先上传 128 KiB 页、再写入 `GpuPagedClusterGroup.resident_page_cluster` 并翻转父簇 `MESHLET_FLAG_STREAMING_LEAF` 位；常驻父页受 `child_resident_count` 引用计数保护禁止 LRU 驱逐，保证任意驻留子集下 DAG 切面 100% 水密。

2. **`.vtex` v5 SVT 与 RVT 虚拟纹理流送（[`virtual_texture.rs`](../crates/engine-render-core/src/virtual_texture.rs)、[`rvt.rs`](../crates/engine-render-core/src/virtual_texture/rvt.rs)）**：
   - `VirtualTextureSystem` 维护 3 组 $28\times 28$ 物理瓦片图集池（BC7_sRGB / BC5 / BC7_Unorm，每瓦片 $128\text{ px} + 2\times 4\text{ px} = 136\times 136\text{ px}$）与 65,536 项无冲突线性页表；启动仅常驻根瓦片，按 GPU 32-bit 反馈键 $\text{key}(v, m, x, y) = ((v \ll 18) \mid (m \ll 14) \mid (y \ll 7) \mid x) + 1$ 经 `TileReads` 合并范围读取 LZ4 压缩瓦片；页表高位编码 `prior_mip` 与 8 步淡入计数（`advance_refinement`），配合热瓦片占用率动态调节全局采样 `residency_mip_bias`；
   - `RuntimeVirtualTexture` 复用相同 $136\times 136$ 瓦片格式与祖先回退页表（$\text{PT}[m, t_x, t_y] \leftarrow \text{PT}[m+1, t_x \gg 1, t_y \gg 1]$），当地形/道路/脚印产生世界空间脏矩形 `RvtDirtyRect` 时同步失效所有重叠 Mip 级瓦片并按“脏重烘优先 $\to$ 粗 Mip 优先 $\to$ 反馈权重降序”在 `max_bakes_per_frame`（默认 8）预算内重烘。

3. **UE 5.10 HLOD 远景构建、5 帧双向 GPU 预热闸门与 0.15 s 屏幕门交接（[`representation.rs`](../crates/engine-world/src/representation.rs)、[`aggregate.rs`](../crates/engine-render-core/src/static_scene/aggregate.rs)、[`handoff.rs`](../crates/engine-render-core/src/static_scene/handoff.rs)）**：
   - **远景构建无死区**：静态 HLOD 按 128 m L0 划分并标注 `HlodLayerType::{Instancing, MergedMesh, SimplifiedMesh}`；修复了原先 $129\text{–}16,384$ 三角形的简化死区（`MIN_SIMPLIFY_TRIANGLES = 256`，$< 256$ 直接合并，$\ge 256$ 运行按比例目标 `(tris/3).clamp(64, 1400)` 的 QEM 简化并缓存为 `HC03`）。
   - **未就绪单元格防空洞与 5 帧中断自复位预热闸门**：`World::stream` 在单元格状态转换完成后再执行 `resolve_with_cells`，任何仍处于 `Unloaded`/`Loaded` 的 128 m 蓝图单元格自动保持重叠 HLOD 聚集页可见（零地平线空洞）。进入 `prewarm_m` 预热区后按 UE 5.10 公式生成 `PrewarmRequest`：
     $$
     S_{\text{px}} = \min\!\bigl(\text{ScreenSize} \times 2.0,\; 2048\bigr), \qquad
     V_{\text{px}} = \min\!\bigl(S_{\text{px}} \times 2.0,\; 2048\bigr)
     $$
     分别驱动 `GeometryStreamingSystem::hint_view` 与 `VirtualTextureSystem::prefetch_for_pixels`。全实机场景默认开启 GT $\leftrightarrow$ RT 回环（`GpuSceneCache::resident_static_pages` $\to$ `RenderThreadMetrics` $\to$ `RepresentationIndex::report_pages_resident`），连续未确认时最多保持旧切面 `warmup_frames = 5` 帧（若连续帧中断自动按 UE `FWorldPartitionHLODWarmupState` 重置计数，镜头切换 `dt == None` 立即切换）；切换后由 `Handoffs` 在 $0.15\text{ s}$ 窗口内以三次 Hermite 阈值 $\operatorname{round}(\operatorname{clamp}(128(3x^2 - 2x^3), 1, 127))$ 执行双面屏幕门平滑交接。

---

## 4. 运行时执行流程与线程所有权

### 4.1 World Partition 三态跃迁状态机（对齐 UE 5.10）

```mermaid
stateDiagram-v2
    [*] --> Unloaded
    Unloaded --> Loaded: "进入 loading_range + preload_margin (冷读 .wcell / FastGeo 暂存, 渲染与模拟不可见)"
    Unloaded --> Activated: "直接进入 loading_range (冷读并挂载 FastGeo + 发出 residency_entered)"
    Loaded --> Activated: "O(1) 零 I/O 切换 (toggle_residency 挂载 staged_fast_geo + 发出 residency_entered)"
    Activated --> Loaded: "超出 loading_range + ring_hysteresis 且 Retention 到期 (O(1) 卸载 staged_fast_geo + residency_exited)"
    Loaded --> Unloaded: "超出 preload_radius + ring_hysteresis (整页 retire ECS + 归还 64 KiB 块)"
    Activated --> Unloaded: "远距传送淘汰 (同步发出 residency_exited 与 exited_active_physics)"
```

### 4.2 跨子系统多车道共享 `IoPool` 协同流

```mermaid
flowchart TD
    Cam["视点与预测视点 (StreamSources + MultiViewStreamPlan + StreamingSource)"] --> WP["engine-world::WorldPartition (StreamIndex + StreamQueue)"]
    Cam --> Rep["engine-world::RepresentationIndex (HLOD 树割 + 5 帧预热闸门)"]
    Cam --> HG["engine-procgen::HiGenScheduler (朝向加权多尺度 PCG)"]

    WP -->|"IoLane: WorldCell (<=33 请求, 512 MiB)"| IO["engine-jobs::IoPool (1-32 阻塞线程, 防饥饿老化得分 p + 1024*age)"]
    GS["engine-render-core::GeometryStreamingSystem (.ndag v12 128 KiB 流送页)"] -->|"IoLane: GeometryPage"| IO
    VT["engine-render-core::VirtualTextureSystem (.vtex v5 136x136 瓦片)"] -->|"IoLane: VirtualTexture"| IO

    IO -->|"CellRows (CRC32 + postcard)"| Build["GT Build::step (<=2048 行, <=1.5 ms) + WorldPersistenceStore 增量修补"]
    Build --> World["World 64 KiB block_soa + 32 KiB Archetype + FastGeoRegistry"]
    HG -->|"page_tag in 0x2000_0000..0x3FFF_FFFF"| World
    World -->|"Immutable RenderSnapshot"| RT["RenderThread"]
    Rep -->|"RepresentationSelection"| RT
    RT --> GS
    RT --> VT
    RT --> RVT["RuntimeVirtualTexture (脏区多 Mip 失效 + 限额重烘)"]
    GS -->|"同批 Transfer: Page + FixupChunk"| GPU["Vulkan GPU Scene & VisBuffer"]
    VT -->|"同批 Transfer: Atlas + PageTable + 8 步淡入"| GPU
    RVT -->|"祖先回退页表"| GPU
```

---

## 5. 跨模块交互契约与 CI 依赖边界

| 方向 / 接口 | 生产者 | 消费者 | 同步与边界约束 |
| :--- | :--- | :--- | :--- |
| **物理流式事件通道** | `engine-world` (`take_streaming_physics_events`, `drain_fast_geo_deltas`) | `engine-runtime` (`PhysicsBindings`) $\to$ `engine-physics` | 纯 `EntityId` / `FastGeoDelta` 值通道，满足 `engine-world` 零依赖 `engine-physics` 的 CI 红线 |
| **渲染提取与 HLOD 预热回环** | `engine-world` (`RepresentationSelection`) / `engine-render-core` (`StaticScene`) | 双向经 `engine-runtime` 桥接 | `StaticScene` 将 GPU 已驻留页号回报 `RepresentationIndex::report_pages_resident`，避免切面闪烁 |
| **资产注册表增量日志** | `engine-assets` (`AssetRegistry::changes_since`) | `engine-render-core` (`GeometryStreamingSystem`, `VirtualTextureSystem`) | 4096 槽有界修订日志 + `Acquire/Release` 版本号，多观察者互不干扰 |
| **共享 I/O 池车道隔离** | `engine-runtime` 创建 `IoPool` | `World::set_io_pool`、`GeometryStreamingSystem`、`VirtualTextureSystem` | 各车道独立 `Quota` 配额隔离，防止纹理爆发读操作饿死高优先碰撞 `.wcell` 单元 |

CI 边界守卫（[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs)）硬性校验：
- `engine-world` 严禁依赖 `engine-physics`、`engine-uaf`、`engine-mover`、`engine-render-core` 或任何 `scene-*`；
- `engine-assets` 与 `engine-procgen` 严禁依赖 `engine-world`、`engine-render-core` 或任何 `scene-*`；
- 所有跨层流送编排统一在 `engine-runtime` 收口。

---

## 6. 验证命令

```powershell
# 验证 World Partition 四态流式、4 域激活、多视口、慢流式碰撞保护、.wcell v3 与持久化增量层
cargo test -p engine-world streaming
cargo test -p engine-world persistence
cargo test -p engine-world representation

# 验证共享 IoPool 多车道隔离与防饥饿老化调度
cargo test -p engine-jobs io::tests

# 验证 .ndag v12 虚拟几何与 .vtex v5 SVT / RVT 流送引擎
cargo test -p engine-assets dag_paging
cargo test -p engine-assets bcn
cargo test -p engine-render-core geometry_streaming::tests
cargo test -p engine-render-core virtual_texture

# 验证多尺度 HiGen 调度与工作空间 CI 边界
cargo test -p engine-procgen higen
cargo test -p engine-runtime --test module_boundaries
```
