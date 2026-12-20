# 统一 BVH8 / 簇 / 体素砖遍历状态机（Unified Traversal Engine）

> **覆盖层级**：[`engine-render-core`](./modules/engine-render-core.md)（`BvhPass` 调度、880 B `cluster_args` 与 `SharedGpuScratch` 复用）$\to$ [`render-geometry`](./modules/render-geometry.md)（主视锥 `Main`/`Recovery` 遍历）& [`render-shadow`](./modules/render-shadow.md)（6 视图共享阴影遍历与溢出自愈）  
> **关联专题**：[NDAG 裁剪与光栅化](./ndag-culling.md) · [连续 LOD（CLOD）](./clod.md) · [GPU 显存与瞬态别名](./gpu-memory.md)

`NewRustEngine` 将主相机两趟遍历（`BvhPass::Main`、`BvhPass::Recovery`）与 5 级 VSM + 远景级联阴影遍历（`BvhPass::Shadow`）全部统一在同一套 **8-Way BVH 间接队列、880 B `cluster_args` 间接分派表与波前聚合压紧原语（[`shaders/ndag.slang`](../shaders/ndag.slang)）** 之上。主视图与阴影视图共享全部纯 GPU-Only 乒乓节点缓冲与范围缓冲，避免任何冗余显存分配，同时在阴影通道构建了零缓存污染的**队列溢出检测 $\to$ 静态标签失效 $\to$ 根切面回退自愈状态机**。

---

## 1. 统一遍历架构与物理缓冲复接契约

| 组件 / 文件 | 职责与核心符号 |
| :--- | :--- |
| [`crates/engine-render-core/src/gpu_scene/traversal.rs`](../crates/engine-render-core/src/gpu_scene/traversal.rs) | `BvhPass::{Main, Recovery, Shadow}` 与 `BvhPass::levels(fb, depth)`：零堆分配生成静态标签与乒乓缓冲绑定序列（深度 $1 \dots 8$） |
| [`crates/engine-render-core/src/layout.rs`](../crates/engine-render-core/src/layout.rs) | `cluster_args`（880 B = 220 个 `u32` 字）单一真源间接参数/统计布局、`BVH_LEVELS = 8`、`DAG_CELL_WIDTH = 32`、`DAG_RANGE_WIDTH = 4` |
| [`crates/engine-render-core/src/gpu_scene/frame_buffers.rs`](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) | `SharedGpuScratch` 共享队列缓冲及 `shadow_triangle_queues()` 生命周期交接（阴影复借已死亡的 `cluster_deferred_buf` 与 `brick_soft_unsorted_buf`） |
| [`shaders/ndag.slang`](../shaders/ndag.slang) | 统一遍历内核：`dagNodeSlot`、`dagFrontier`、`openRange`、`reserveDag`、`queueNode`、`queueRange`、`queueRoot`、`nodeBounds`、`clusterBounds` |
| [`shaders/cluster_bvh.slang`](../shaders/cluster_bvh.slang) | 主相机 Pass 1/2 8-Way BVH 遍历（单/双层自适应融合 + 节点级 Hi-Z 推迟 + 延迟根实例重测） |
| [`shaders/shadow_nodes.slang`](../shaders/shadow_nodes.slang) | 6 视图共享阴影 BVH 遍历（`cs_seed` + `cs_nodes`，高 16 位携带 6-bit 视图位掩码） |
| [`shaders/cluster_shadow_cull.slang`](../shaders/cluster_shadow_cull.slang) | 阴影簇发射（`cs_main`）、4 队列溢出检查与标签失效（`cs_check`）及无队列依赖安全根切面重试（`cs_retry`） |

### 1.1 `BvhPass` 三模式乒乓缓冲复用表

[`BvhPass::levels`](../crates/engine-render-core/src/gpu_scene/traversal.rs) 对最多 `BVH_LEVELS = 8` 层级精确分配读写缓冲，绝不在末层之后写出无效数据：

| 模式 (`BvhPass`) | Level 0 输入缓冲 | Level $i \ge 1$ 输入缓冲 | 间接参数偏移表 | 生命周期衔接关系 |
| :--- | :--- | :--- | :--- | :--- |
| **`Main`** | `bvh_nodes_a_buf`（由 `ClusterSeed` 播种） | `queues[i % 2]`（`A <-> B` 乒乓） | `BVH_MAIN[0..8]` | Pass 1 推迟节点落入 `bvh_deferred_buf`，候选簇落入 `cluster_candidates_buf` |
| **`Recovery`** | `bvh_deferred_buf`（直接消费 Pass 1 延迟队列） | `queues[(i - 1) % 2]`（立即可复用 `A`） | `BVH_RECOVERY[0..8]` | 结束后 `bvh_nodes_a/b` 释放给阴影；`cluster_deferred_buf` 在 Pass 2 重测后死亡 |
| **`Shadow`** | `bvh_nodes_a_buf`（由 `shadow_nodes::cs_seed` 播种） | `queues[i % 2]`（`A <-> B` 乒乓） | `DAG_SHADOW_NODES + 4i` | 在 `HiZFinal` 之后复用全套节点/范围队列；阴影近/远三角队列复借已死亡的 `cluster_deferred_buf` 与 `brick_soft_unsorted_buf`（RDG 显式跟踪最后读 $\to$ 新写） |

---

## 2. 统一遍历状态机与自适应双层融合算法

```mermaid
stateDiagram-v2
    [*] --> Seed: "ClusterSeed (32-lane 莫顿波前) / ShadowSeed (6-bit 视图掩码)"
    Seed --> RootFastPath: "满足 rootCut 误差阈值 -> queueRoot 直接提交"
    Seed --> DeferredNode: "Main 上帧 Hi-Z 整波/实例被遮挡 -> bvh_deferred (DAG_RETEST_INSTANCE)"
    Seed --> LevelLoop: "进入 Level 0 (bvh_nodes_a_buf)"

    state LevelLoop {
        [*] --> DispatchDecode: "dagNodeSlot: 判断 Fused 64-lane (2层) vs Wide 8-lane (1层)"
        DispatchDecode --> RetestRoot: "若带 DAG_RETEST_INSTANCE -> 本帧 HiZMid 重测"
        RetestRoot --> RootFastPath2: "通过重测且满足 rootCut -> queueRoot"
        RetestRoot --> Frontier: "通过重测需细化"
        DispatchDecode --> Frontier: "常规内部节点"
        Frontier --> PruneTest: "dagFrontier 解包 4B frontier 掩码 -> 误差/视锥/Hi-Z/视图掩码剪枝"
        PruneTest --> NextLevel: "内部节点 (child_count > 0) -> reserveDag 写入下一级乒乓缓冲"
        PruneTest --> CandidateEmit: "驻留叶组 (child_count == 0) -> queueRange 按 4 簇压紧输出"
        PruneTest --> DeferredSlice: "Main 节点级 Hi-Z 被遮挡 -> 仅推迟当前节点至 bvh_deferred"
    }

    RootFastPath --> ClusterCull: "ClusterOcclusion (主) / ShadowCull (阴影)"
    LevelLoop --> ClusterCull
    ClusterCull --> HardwareOrSoftware: "主视锥: HW Mesh (不透明/覆盖) / SW 24.8 / 64桶分桶砖"
    ClusterCull --> ShadowCheck: "阴影: cs_check 校验 4 条阴影队列 + SHADOW_SPILL"
    ShadowCheck --> ShadowRaster: "无溢出 -> VsmRasterNear / VsmRasterFar"
    ShadowCheck --> ShadowRetry: "检测到溢出 -> 作废受影响 VSM 静态标签 -> cs_retry 根切面回退"
    ShadowRetry --> ShadowCheck2: "复核根切面队列 (若仍溢则清空对应视图并记 FB_SHADOW_DROPPED)"
    ShadowCheck2 --> ShadowRaster
```

### 2.1 自适应单层/双层融合分发方程（`dagNodeSlot`）

传统逐层 BVH 遍历在浅层（节点数 $N$ 极少）会发射大量闲置线程并产生多次不必要的全局显存同步。[`shaders/ndag.slang`](../shaders/ndag.slang) 的 `dagNodeSlot` 在 64 线程工作组（单层宽模式每组处理 `BVH_NODES_PER_WG = 64 / 8 = 8` 个父节点）上动态混合两种模式：

给定当前层级节点数 $N$ 与可配置扩展工作组预算 $E = \texttt{cam.expansion\_groups}$（默认 `256`，可通过 `--dag-expand 0..32768` 调节）：

$$
B = \min(N,\; E), \qquad C = 8 B, \qquad
F = \left\lfloor \frac{C - \min(N,\; C)}{7} \right\rfloor
$$

- **前 $F$ 个工作组（`group < F`，双层融合模式 `deep = true`）**：每个工作组仅消费 **1 个父节点**（消耗 7 个空余槽换取 1 次双层升级，保持间接工作组总数 $G = \operatorname{clamp}(E, \lceil N/8 \rceil, N)$ 严格单调），用全部 64 条通道直接展开该父节点的最多 $8\times 8 = 64$ 个孙节点，**零中间节点落盘、省去一整层显存读写与同步**；
- **其余工作组（`group >= F`，宽模式 `deep = false`）**：按常规每组消费 8 个父节点，每 8 条通道负责 1 个父节点的 8 个直属子节点：

$$
\text{slot}(\text{group}, \text{ordinal}) = \begin{cases}
\text{group}, & \text{group} < F \\
F + (\text{group} - F)\cdot 8 + \lfloor \text{ordinal} / 8 \rfloor, & \text{group} \ge F
\end{cases}
$$

### 2.2 4 字节烘焙 `frontier` 位掩码稀疏子树填充（`dagFrontier`）

即使处于宽模式（每输入节点分配 8 条通道），不平衡子树或少于 8 子节点的父节点仍会造成通道闲置。离线烘焙阶段在 80 B `GpuBvhNode.frontier` 中预先编码 4 个 8 位掩码 `[31:24] active | [23:16] expand | [15:8] valid_lanes | [7:0] starts`：
- 在 `deep` 模式下，依据 `active`（bits `24..31`）标记哪些子节点是内部节点，叶子节点仅在 `sub == 0` 活跃，杜绝重复访问；
- 在宽模式（`adaptive && (map & 0x00FF0000) != 0`）下，将小内部子节点直接展开进同父节点空余的 8 条通道中，通过 `lane = countbits(starts) - 1` 与 `sub -= firstbithigh(starts)` 单周期解码出无重叠的前沿子树切片，使 8-lane SIMD 利用率拉满。

---

## 3. 波前队列压紧与 2D 间接分派折叠

1. **波前聚合零冲突发布（`reserveDag`）**：在节点入队（`queueNode`）与簇范围入队（`queueRange`）时，所有活跃通道先通过波内规约计算总需求与前缀偏移，仅由首通道发起 **1 次 `InterlockedAdd`**，将全局原子争用降低 32–64 倍：

$$
T = \operatorname{WaveActiveSum}(c_i), \qquad P_i = \operatorname{WavePrefixSum}(c_i), \qquad
\text{slot}_i = \operatorname{WaveReadLaneFirst}(\text{base}) + P_i
$$

2. **4 簇紧凑范围打包（`DAG_RANGE_WIDTH = 4`）**：叶组可能包含 $1 \dots 16$ 个连续局部簇；`queueRange` 按每条范围记录最多 4 个连续簇切分（`slots = ceil(count / 4)`），下游 `cluster_occlusion` / `cluster_shadow_cull` 以每 64 线程工作组处理 $64/4 = 16$ 条范围记录，显著压缩队列体积与原子写入次数。
3. **2D 65535 间接分派折叠（`publishGridIndirect`）**：Vulkan 规范仅保证单轴 `maxComputeWorkGroupCount.x >= 65535`，而 `MAX_BVH_QUEUE = 524,288`、`MAX_CLUSTERS = 2,097,152`。`publishGridIndirect` 自动按行宽 `MESH_ROW_GROUPS = 65535` 原子刷新 `(groups_x, groups_y, 1)`，同时在每条间接记录第 4 字（`args[word + 3]`）保留**未截断的真实需求总数**供溢出审计。

---

## 4. 阴影 6 视图共享遍历与溢出自愈恢复机制

### 4.1 单次遍历服务 6 视图（5 级 VSM + 远景级联）

[`shaders/shadow_nodes.slang`](../shaders/shadow_nodes.slang) 将 5 个相机中心 VSM Clipmap（bits `0..4`）与 1 个 $\pm 720\text{ m}$ 远景地平线级联（bit `5`）编码为 6-bit 视图位掩码，打入 `job.w` 高 16 位随节点一起沿 BVH 向下传递：
- `visibleViews` 结合 30 字 `mapping_bda` 物理页足迹掩码与 $128\times 128$ 远景接收掩码，逐层收窄活跃视图位掩码 `active`——只要某建筑同时覆盖多层 Clipmap，仅需遍历一次 BVH（通过 `CARGS_STAT_SHADOW_SHARED` 统计共享收益）；
- 每层拥有独立正交世界空间误差阈值（[`shaders/shadow_views.slang`](../shaders/shadow_views.slang)）：

$$
\varepsilon_{\text{thresh}}(l) = \begin{cases} \varepsilon_{\text{near}} \cdot \dfrac{w_l}{w_0}, & 0 \le l < 5\;\;(w_l \in \{8, 16, 32, 64, 128\}\text{ m}) \\ \varepsilon_{\text{far}}, & l = 5 \end{cases}
$$

- 当叶组对部分精细视图过粗（`group.geometric_error * d.lodScale > shadowThreshold(l)`）且不存在未驻留后备子页时，仅清除过粗视图的对应比特（`active &= ~tooCoarse`），不影响同叶组对更粗级联的合法输出。
- 在 `cluster_shadow_cull.slang` 中，刚体三角簇将局部 OBB 投影到正交光轴 $(\mathbf{s}, \mathbf{t})$ 缩小包围足迹，经 `coversShadowSample`（保留 $\frac{1}{16}$ 纹素保护带）剔除缝隙微簇，体素砖按 `SHADOW_BRICKS_PER_JOB = 16` 合并为硬件 Mesh 工作组。

### 4.2 溢出检测、静态缓存保护与根切面自愈（`cs_check -> cs_retry -> cs_check`）

若高密度场景下阴影遍历溢出（`CARGS_STAT_SHADOW_SPILL != 0`）或 4 条阴影光栅队列（近/远三角、近/远体素砖）中任意一条超出容量上限（可通过 `--shadow-job-limit` 人工压测），截断的几何绝不允许进入持久化的 VSM 静态页缓存：

1. **首次 `cs_check`（`retry == 0`）**：检测近/远两视图各自的溢出位 `overflow ∈ {0..3}`；若非零，立即清零受影响视图的全部间接绘制命令与统计，同时将受影响且本帧写入静态切片的 VSM 物理槽标签置零（`tags[slot].z = 0`）使其不污染持久缓存，并填入 `CARGS_SHADOW_RETRY` 触发 `cs_retry`；
2. **`cs_retry` 无队列依赖回退**：绕过全部可能已溢出的中间节点/范围队列，直接遍历 `dag_indices_buf` 中的阴影投影实例，以 `threshold = 1e25` 强行选取全部资产的常驻**根切面组（`root_group_start..+count`）**重发完整但粗粒度的阴影几何；
3. **二次 `cs_check`（`retry == 1`）**：复核根切面队列；仅当连根切面都超限时才清零对应 `mapping[id] = 0`（使着色端优雅降级至更粗级联或远景）并记录 `FB_SHADOW_DROPPED`。

---

## 5. 验证命令

```powershell
# 1. 验证 BvhPass 乒乓层级计划与 880 B cluster_args 布局常量单元测试
cargo test -p engine-render-core traversal --offline --locked

# 2. 在 Afterlight 压测中观测双层融合工作组、队列峰值与零溢出统计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 120 --dag-expand 256

# 3. 压测 VSM 阴影队列溢出自愈状态机（人为收紧 --shadow-job-limit 触发 cs_retry 验证零崩溃/零脏缓存）
cargo run --release -p citadel-studio -- --scene scenes/afterlight --shadows vsm --benchmark 60 --shadow-job-limit 4096 --validate-resources
```
