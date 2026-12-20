# 双层系统图与 RDG 编译架构（System Graphs & RDG Compiler）

> **覆盖层级**：[`engine-core`](./modules/engine-core.md)（通用 DAG 调度原语）$\to$ [`engine-runtime`](./modules/engine-runtime.md)（`WorldSystemGraph` 25 节点 GT 编排）$\to$ [`engine-render-core`](./modules/engine-render-core.md)（`RenderSystemGraph` + `GpuSystemGraph` 四阶段 RDG 编译器）$\to$ [`engine-rhi-vulkan`](./modules/engine-rhi-vulkan.md)（Sync2 屏障折叠与三队列提交）  
> **关联专题**：[渲染管线全景](./rendering.md) · [GPU 显存与瞬态别名](./gpu-memory.md) · [运维与诊断手册](./operations.md)

`NewRustEngine` 将引擎的全部 CPU 世界模拟阶段、渲染线程准备阶段与 GPU 物理命令流统一构建在**双层声明式系统图（Dual-Layer System Graph）**之上：顶层逻辑调度图基于 `engine-core::SystemGraph<T>` 自动推导数据冒险并生成确定性执行计划，底层 GPU 物理图由 `engine-render-core::GpuSystemGraph`（RDG 编译器）逐帧编译为多队列同步批次、自动瞬态别名偏移与折叠后的 Vulkan Synchronization2 屏障，并支持通过 `--system-graphs` 冻结导出全链路可视化的 `world.json`、`render.json` 与自包含交互网页 `systems.html`。

---

## 1. 架构分层与真实文件布局

| 系统图层级 | 核心类型 | 职责范围 | 源码入口 |
| :--- | :--- | :--- | :--- |
| **抽象基元层** | `SystemGraph<T>`、`SystemPlan`、`SystemSpec`、`Dependencies`、`AccessHistory`、`GraphSnapshot` | 保序 Kahn 拓扑排序、最小有向环提取、RAW/WAW/WAR 数据冒险推导、最长路径并行分层与 `preserve_dependencies()` 前缀锁定 | [`crates/engine-core/src/system_graph.rs`](../crates/engine-core/src/system_graph.rs) |
| **GT 世界执行图** | `WorldSystemGraph`、`WaveCost`、`SceneJob` | 编排游戏线程 25 个内置引擎/ECS 阶段、场景自定义任务与 `UafModule` 事件节点；按 `WaveCost` 自适应并行派发并严格按声明序提交 `Commands` | [`crates/engine-runtime/src/runtime/graph.rs`](../crates/engine-runtime/src/runtime/graph.rs)、[`graph/builtin.rs`](../crates/engine-runtime/src/runtime/graph/builtin.rs) |
| **RT 渲染逻辑图** | `RenderSystemGraph`、`RenderSystem`、`RenderBlackboard`、`RenderRequests` | 编排渲染线程 16 个内建核心系统 + 8 个 `render-*` 插件注册的数十个逻辑特性系统；编译期自动推导全局 `TransientLifetimePlan` | [`crates/engine-render-core/src/systems.rs`](../crates/engine-render-core/src/systems.rs)、[`crates/engine-runtime/src/render_systems.rs`](../crates/engine-runtime/src/render_systems.rs) |
| **GPU 物理 RDG 编译器** | `GpuSystemGraph`、`RdgCompileReport`、`TransientTargetPool`、`CrossQueueFencePlan` | 四阶段编译：子资源级死 Pass 裁剪 $\to$ 两趟跨队列 Fork/Join 调度 $\to$ 双管线 1D 瞬态堆装箱别名 $\to$ 同步与 `MergeRenderPasses` 降低 | [`crates/engine-render-core/src/rdg.rs`](../crates/engine-render-core/src/rdg.rs)、[`rdg/plan.rs`](../crates/engine-render-core/src/rdg/plan.rs)、[`rdg/batches.rs`](../crates/engine-render-core/src/rdg/batches.rs)、[`rdg/transient.rs`](../crates/engine-render-core/src/rdg/transient.rs)、[`rdg/validation.rs`](../crates/engine-render-core/src/rdg/validation.rs)、[`rdg/lower/images.rs`](../crates/engine-render-core/src/rdg/lower/images.rs)、[`rdg/lower/buffers.rs`](../crates/engine-render-core/src/rdg/lower/buffers.rs)、[`rdg/lower/finalize.rs`](../crates/engine-render-core/src/rdg/lower/finalize.rs) |
| **后端 Sync2 折叠与验证** | `build_vk_barriers_with_stats`、`RhiFramePacket::prepare_submission` | 将全局内存、同布局图像与无 QFOT 缓冲屏障位或折叠为单条 `VkMemoryBarrier2`；提交前验证跨队列偏序与 Split Event 完整性 | [`crates/engine-rhi-vulkan/src/convert/barriers.rs`](../crates/engine-rhi-vulkan/src/convert/barriers.rs)、[`commands/packet.rs`](../crates/engine-rhi-vulkan/src/commands/packet.rs) |
| **系统图冻结导出器** | `graphs::run`、`systems.html` | 在目标帧（默认第 12 帧）同步冻结 GT、RT、RDG、VRAM 分配块与 RHI 提交批次并校验逐批一致性，输出 JSON 与交互网页 | [`apps/citadel-studio/src/graphs.rs`](../apps/citadel-studio/src/graphs.rs)、[`apps/citadel-studio/src/graphs.html`](../apps/citadel-studio/src/graphs.html) |

---

## 2. Layer 0：`engine-core::SystemGraph<T>` 拓扑编译算法

[`crates/engine-core/src/system_graph.rs`](../crates/engine-core/src/system_graph.rs) 为世界图与渲染逻辑图提供同一套确定性图编译内核，通过 `OnceLock<Result<Arc<SystemPlan>, String>>` 惰性缓存编译产物（任何 `add`/`constrain` 调用通过 `compiled.take()` 使缓存失效）：

1. **保序 Kahn 拓扑排序**：在显式 `after`/`before` 约束边上维护入度数组 $\deg^-(i)$ 与最小堆 `BinaryHeap<Reverse<usize>>`。每步弹出最小声明索引节点，在全部合法拓扑序中取字典序最小解，最大化保留作者声明顺序，复杂度 $O((V + E)\log V)$。
2. **最小有向环提取**：若拓扑输出长度 $< V$，从任意剩余入度非零节点沿入度非零前驱逆向回溯至首次重复顶点，精确截取出纯环路而非带尾挂节点的杂乱集合。
3. **三类数据冒险自动定向（`AccessHistory`）**：按拓扑序扫描各节点声明的 `reads`/`writes` 逻辑产品集，对每个资源维护状态 `(writer: Option<usize>, readers: Vec<usize>)`：
   - **RAW（写后读）**：若 `writer = Some(w)` 且 $w \neq s$，插入边 $w \to s$；
   - **WAW（写后写）**：写节点遇前驱 `writer = Some(w)`（$w \neq s$），插入边 $w \to s$；
   - **WAR（读后写）**：写节点清空当前活跃 `readers`，对每个 $r \neq s$ 插入边 $r \to s$，并更新 `writer = Some(s)`；
   - 多只读系统共享活跃 `readers` 集合，不相互插入边以最大化并发。
4. **最长路径并行分层与前缀锁定**：

$$
L(v) = \max\bigl(L(v),\; L(u) + 1\bigr), \qquad L_{\text{init}}(v) = 0
$$

同层 $L(u) = L(v)$ 节点严格无依赖。调用 `preserve_dependencies()` 冻结内建图前缀依赖 `base: Option<Arc<SystemPlan>>`，保证后续场景插件通过 `before` 注入自定义系统时不会意外反转基础系统间已确立的读写方向。

---

## 3. Layer 1：`WorldSystemGraph` 25 节点 GT 编排与自适应波次

[`crates/engine-runtime/src/runtime/graph/builtin.rs`](../crates/engine-runtime/src/runtime/graph/builtin.rs) 在游戏线程注册 **25 个内置节点**（串联 ECS `Phase` 屏障、异步物理回读/投递、三段同步 `QueryWorld` 更新、流式分区、四级人群活动集、60 Hz `NpcMover`、UAF 姿态与物理骨骼混合及快照提取），并约束所有场景自定义 `SceneJob` 自动落在 `PhysicsReceive -> S -> ExtractSnapshot` 区间内：

```mermaid
flowchart LR
    PR["1. PhysicsReceive"] --> PF["2. PhysicsFeedback"]
    PR --> PW["3. PhysicsWriteback"]
    PF --> PP["4. PostPhysics"]
    PW --> PP
    PP --> PreS["5. PreStreaming"] --> WS["6. WorldStreaming"] --> SC["7. StreamingCommit"]
    SC --> AA["8. AgentActivity"] --> PreSim["9. PreSimulation"] --> FixSim["10. FixedSimulation"]
    FixSim --> PB["11. PhysicsBindings"] --> SQ["12. SceneQuery"] --> PreM["13. PreMovement"]
    PreM --> Mover["14. NpcMover"] --> CQ["15. CharacterQueries"] --> AnimP["16. Animation"]
    AnimP --> EvalA["17. EvaluateAnimation"] --> PhysP["18. PhysicalPose"] --> BQ["19. BoneQueries"]
    BQ --> PSim["20. PhysicsSimulation"]
    PhysP --> PostA["21. AnimationPostPhysics"]
    PSim --> PostA
    PostA --> BS["22. BoneSockets"] --> LT["23. LateTransform"] --> Mig["24. Migration"]
    Mig --> RE["25a. RenderExtraction"] --> ES["25b. ExtractSnapshot"] --> EF["25c. EndFrame"]
    PSim --> RE
```

> 注：内置图节点包含上述 25 个核心调度阶段（含 `PhysicsReceive` 至 `EndFrame` 的完整引擎任务与 ECS 阶段边界；例如场景系统 `AfterlightTransit` 与 `AfterlightSky` 因读写集不相交，自动落入 `StreamingCommit` 与 `PreSimulation` 之间的同一并发波次）。

### 自适应并行准入模型（`WaveCost`）

对同一波次内多个只读 `&World` 并发生成 `Commands` 的场景系统（提交时**严格按声明序**串行 `apply`），[`graph.rs`](../crates/engine-runtime/src/runtime/graph.rs) 通过在线 EMA 成本模型决定派发到 `engine-game-worker` 还是主线程内联执行。设波次内各任务耗时 $t_j$、总工作量 $T_{\text{tot}} = \sum_j t_j$、最长任务 $T_{\max} = \max_j t_j$、线程槽数 $S$：

$$
T_{\text{span}} = \max\!\left(T_{\max},\; \frac{T_{\text{tot}}}{\max(S, 1)}\right), \qquad
g = \max\bigl(T_{\text{tot}} - T_{\text{span}},\; 0\bigr), \qquad
o = \max\bigl(T_{\text{wall}} - T_{\text{span}},\; 0\bigr)
$$

$$
\hat{g}_n = 0.75\,\hat{g}_{n-1} + 0.25\,g_n, \qquad
\hat{o}_n = \begin{cases} o_n, & n = 0 \lor o_n < \hat{o}_{n-1} \\ 0.75\,\hat{o}_{n-1} + 0.25\,o_n, & \text{其他} \end{cases}
$$

仅当 $S \ge 2$ 且满足前 3 次预热采样、每 64 帧重采样或滞回不等式 $\hat{g} > m \cdot \hat{o}$（维持并行 $m = 0.8$，从内联切入并行 $m = 1.2$）时派发线程池，避免微任务调度反劣化。

---

## 4. Layer 2：`RenderSystemGraph` 与 `GpuSystemGraph` 四阶段 RDG 编译器

在渲染线程上，[`RenderSystemGraph`](../crates/engine-render-core/src/systems.rs) 首先按拓扑序运行 16 个内建帧系统（`FeedbackReceive` $\to$ `AssetChanges` $\to$ `GeometryPool` $\to$ `SurfacePool` $\to$ `SkinUpload` / `LightUpload` $\to$ `InstanceSync` $\to$ `GeometryPrefetch` $\to$ `ViewUniforms` $\to$ `SceneTransfer` $\to$ `TextureStreaming` / `GeometryStreaming` $\to$ `StreamingStats` / `RayScene` $\to$ `BindTargets` $\to$ 插件系统 $\to$ `FrameOutput`），所有启用的特性 Pass 将具体 GPU 命令与资源读写声明录制进瞬态 `GpuSystemGraph`，随后调用 `GpuSystemGraph::compile()` 执行四阶段物理编译：

```mermaid
flowchart TD
    In["RenderSystemGraph 录制全部活跃 Pass 与图像/缓冲访问声明"] --> S1["阶段 1: 子资源粒度反向可达死 Pass 裁剪 (rdg/plan.rs)"]
    S1 --> S2["阶段 2: 两趟跨队列 Fork/Join 围栏调度 + 二维向量时钟验证 (rdg/batches.rs & validation.rs)"]
    S2 --> S3["阶段 3: 双管线安全 1D 区间瞬态堆装箱别名与交接屏障 (rdg/transient.rs & lower/images.rs)"]
    S3 --> S4["阶段 4: 降低优化 — R->R消除 / AtomicOverlap / Split Barriers / MergeRenderPasses (rdg/lower/*.rs)"]
    S4 --> S5["后端最终优化: engine-rhi-vulkan Sync2 全局内存屏障折叠 (386->195 / 345->181)"]
    S5 --> Out["RhiFramePacket -> RhiThread (QX Transfer + QG Graphics + QC AsyncCompute)"]
```

### 4.1 阶段 1：子资源粒度反向可达死 Pass 裁剪（`rdg/plan.rs`）

将所有注册图像按 Mip 展开为连续槽位索引 $S_{\text{img}}(i, m)$ 并衔接全部缓冲槽位 $S_{\text{buf}}(b)$。以 `external_outputs`（如 `LdrOutput`、跨帧持久化历史图、VSM 池、天空 LUT）与 `external_buffer_outputs`（如 `instances_gpu_buf`、`hiz_pyramid_buf`、`ExposureState`）初始化根集布尔向量 $\text{live}$。逆序扫描 Pass 索引 $p = N-1 \dots 0$：

$$
\text{keep}(p) \iff p.\text{pinned} \;\lor\; \exists\,w \in \operatorname{Writes}(p),\; \text{live}[w] = \text{true}
$$

若 $\text{keep}(p)$ 成立，则将 $\forall r \in \operatorname{Reads}(p) \cup \operatorname{Writes}(p)$ 标记为存活（保留写目标此前生产者以保障部分写/原子写语义，同时精确剔除同金字塔中未消费 Mip 的死 Pass），复杂度 $O(P + A)$。

### 4.2 阶段 2：正反两趟跨队列 Fork/Join 围栏调度与向量时钟校验（`rdg/batches.rs`）

在构造含图像、缓冲、加速结构及瞬态别名跨图像依赖的完整 DAG `deps` 后，筛选所有异步计算候选 Pass（满足 `queue == RdgQueue::AsyncCompute && !reads_tlas`，如 `SkyLut`、`Gtao`、`LightGrid`）执行定点迭代双趟 DP：

设当前图形 Pass 序列为 $G = [g_0, \dots, g_{M-1}]$，图形节点赋予序号 $\text{ord}(g_k) = k$：
- **正向趟（最早可分叉点）**：

$$
P_{\text{fork}}(i) = \max\Bigl(\{0\} \cup \bigl\{\, P_{\text{fork}}(p) \;\big|\; p \in \operatorname{pred}(i) \,\bigr\}\Bigr)
$$

- **反向趟（最晚须汇合点）**：

$$
P_{\text{join}}(i) = \min\Bigl(\{N\} \cup \bigl\{\, P_{\text{join}}(s) \;\big|\; s \in \operatorname{succ}(i) \,\bigr\}\Bigr)
$$

按 $(P_{\text{join}}(i), i)$ 升序将候选归并入互不交叉的异步波（`Wave`），每波必须满足**真并发充要条件**：

$$
P_{\text{fork}} + 1 < P_{\text{join}} < |G|
$$

即在 Fork 批（发出 `fork_timeline` $T_F$）与 Join 批（等待 `compute_timeline` $T_C$）之间至少夹有一段独立图形工作可与异步计算重叠；若某候选不满足该窗口，则降级回 `Graphics` 队列并重新计算全部序号（单调递减，必在有限步内收敛）。在降低前，[`rdg/validation.rs`](../crates/engine-render-core/src/rdg/validation.rs) 沿批次顺序推进二维向量时钟 $C_b = [c_G, c_C]$，断言每条依赖边 $(u \to v)$ 均满足同批或 $C_v[q_u] \ge \text{batch}(u) + 1$，从数学上杜绝遗漏跨队列信号量。

### 4.3 阶段 3：双管线安全 1D 区间瞬态堆别名（`rdg/transient.rs`）

由编译后的 `RenderSystemGraph` 逻辑读写区间与可选 `AsyncCompute` 窗口共同定义每个瞬态图像的 `TransientInterval`：

$$
e_{\text{first}} = \min(f_{\text{gfx}},\; f_{\text{async}}), \qquad
e_{\text{last}} = \begin{cases}
\texttt{usize::MAX}, & \text{if } \text{external\_output} \\
\max(l_{\text{gfx}},\; l_{\text{async}}), & \text{otherwise}
\end{cases}
$$

两图像 $A, B$ 的双管线冲突谓词为：

$$
\text{conflicts}(A, B) \iff \bigl(e_{\text{first}}^A \le e_{\text{last}}^B \land e_{\text{first}}^B \le e_{\text{last}}^A\bigr) \;\lor\; \bigl(f_{\text{async}}^A \le l_{\text{async}}^B \land f_{\text{async}}^B \le l_{\text{async}}^A\bigr)
$$

`pack_transient_intervals` 按 `memory_type_bits` 非零交集分桶，桶内按字节数降序首次适应放置于最小对齐偏移。当不同图像在同一物理字节区间交接时，[`rdg/lower/images.rs`](../crates/engine-render-core/src/rdg/lower/images.rs) 自动插入 `MemoryBarrierDesc` 并用 `release_region` 精确分裂剩余占用区间。在 1280×720 实测下，13 个内置瞬态目标被压缩至 **1 个 30.00 MiB 的 `RdgDynamicTransientHeap_0`**，实测节省 **42.09 MiB（44,129,792 B）** 显存。

### 4.4 阶段 4：四项降低微优化与 Sync2 全局内存屏障折叠

1. **Read $\to$ Read 缓存域消除**：同布局图像或缓冲满足 `!last_was_write && !is_write` 且目标 `(dst_stage, dst_access)` 已被 `visible_stages / visible_accesses` 覆盖时零屏障跳过（Kovir 实测单帧消除 **411 次**冗余 R$\to$R 屏障）。
2. **`ComputeAtomicOverlap`（UE 5.7 `BeginUAVOverlap`）**：同队列连续原子写（如 `SoftTriangles || SoftBricks` 写入 `vis64_buf`、7 个 `MaterialShadeBin_*` 写入 `svt_feedback_buf`）跳过 WAW Flush，实现 SM 级重叠。
3. **Split Barriers（`MAX_SPLIT_BARRIER_EVENTS = 32`）**：对同批内距离 $\ge 2$ 且 `old_layout != Undefined` 的 RAW 图像屏障，按 `(prod_pos, local_pos)` 归并到 `DEVICE_ONLY` `VkEvent`，在生产者尾发射 `SetSplitEvent`、消费者头发射 `WaitSplitEvent`，隐藏长流水线停顿（Kovir 实测活跃 `SplitEvents = 6`）。
4. **相邻 `RenderPass` 自动合并（`MergeRenderPasses`）**：在 [`rdg/lower/finalize.rs`](../crates/engine-render-core/src/rdg/lower/finalize.rs) 中，若连续两个 `GraphicsSecondary` 之间屏障为空、渲染矩形及全部颜色/深度附件视图布局一致且后者 `load_op ∈ {Load, DontCare}`，合并二者二级命令缓冲至单次 `vkCmdBeginRendering` 并继承后者 `store_op`。
5. **跨队列尾声过渡（`emit_cross_queue_epilogue`）**：在 Fork/Join 信号量发信前，由生产者队列预先将跨队列读取图像切至 `ShaderReadOnlyOptimal` 并刷新写缓冲缓存，确保并发队列安全只读。
6. **Vulkan Sync2 全局内存屏障折叠（[`convert/barriers.rs`](../crates/engine-rhi-vulkan/src/convert/barriers.rs)）**：将每批次的全局内存屏障、无 QFOT 缓冲屏障与同布局图像屏障 $\mathcal{F} = \mathcal{M} \cup \mathcal{B} \cup \mathcal{I}_=$ 按并半格位或归并为 **1 条 `VkMemoryBarrier2`**，仅对真实布局切换的 $\mathcal{I}_{\neq}$ 发射 `VkImageMemoryBarrier2`：

$$
S_{\text{src}}^{*} = \bigvee_{b \in \mathcal{F}} S_{\text{src}}(b), \quad
A_{\text{src}}^{*} = \bigvee_{b \in \mathcal{F}} A_{\text{src}}(b), \quad
S_{\text{dst}}^{*} = \bigvee_{b \in \mathcal{F}} S_{\text{dst}}(b), \quad
A_{\text{dst}}^{*} = \bigvee_{b \in \mathcal{F}} A_{\text{dst}}(b), \qquad
N_{\text{out}} = \mathbb{I}[\mathcal{F} \neq \varnothing] + |\mathcal{I}_{\neq}|
$$

**RTX 5070 实测折叠收益**：

| 场景 | 折叠前逻辑屏障 $N_{\text{in}}$ | 折叠后物理屏障 $N_{\text{out}}$ | 节省条数 | 降幅 |
| :--- | :---: | :---: | :---: | :---: |
| **Afterlight（Port Meridian）** | **386** | **195** | 191 | **49.5%** |
| **Kovir（Valdrest Fjord）** | **345** | **181** | 164 | **47.5%** |

---

## 5. `--system-graphs` 冻结导出与验证命令

[`apps/citadel-studio/src/graphs.rs`](../apps/citadel-studio/src/graphs.rs) 支持在任意帧（默认 `--graph-frame 12`）执行 `flush_gpu()` 后开启 `capture_graph = true` 与 `GpuProfileMode::Overlap`，并强断言 `render.frame_index == world_frame == metrics.frame_id == gpu_memory.frame_id` 及 RDG 批次队列/等待边与实际 RHI 提交批次 100% 一致，导出：
- `world.json`：GT 25+ 节点 `WorldSystemGraph` 拓扑、波次分组与读写依赖边；
- `render.json`：RT `RenderSystemGraph` 拓扑、RDG 物理 Pass/屏障/SplitEvent/CrossQueueFence 详情、`memory.classes` 14 类账本及 `memory.after_flush.blocks[].chunks[]` 具名物理块切片；
- `systems.html`：零外部依赖、XSS 安全转义（`< -> \u003c`）的自包含交互式 DAG 与显存堆浏览器。

```powershell
# 1. 运行通用 DAG、GT 波次准入、RDG 瞬态别名/验证及 Sync2 屏障折叠单元测试
cargo test -p engine-core system_graph --offline --locked
cargo test -p engine-runtime graph --offline --locked
cargo test -p engine-render-core rdg --offline --locked
cargo test -p engine-rhi-vulkan sync2_folds_buffers_and_same_layout_images_into_single_memory_barrier --offline --locked

# 2. 冻结第 12 帧导出全链路系统图与交互式 systems.html
cargo run --release -p citadel-studio -- --scene scenes/afterlight --system-graphs target/graphs/afterlight --graph-frame 12
cargo run --release -p citadel-studio -- --scene scenes/kovir --system-graphs target/graphs/kovir --graph-frame 12
```
