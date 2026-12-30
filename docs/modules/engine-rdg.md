# `engine-rdg` — 零后端依赖的多队列 Render Dependency Graph 编译器

- **所属层级**：Layer 2 — 渲染硬件接口与图编译层（Deterministic Multi-Queue Render Dependency Graph Compiler）
- **Crate 路径**：`crates/engine-rdg`
- **工作区依赖**：仅 `engine-core`、`engine-rhi`（及 `anyhow`、`bytemuck`、`serde`）；由本地测试 `module_boundaries.rs` 从 Cargo 依赖与 `src/**/*.rs` 源码文本双重强制保证**零 `engine-rhi-vulkan`、零 `ash::vk` 导入**。

---

## 1. 模块职责与边界划分

`engine-rdg` 是纯粹的底层 GPU Pass 图编译器与瞬态内存数学规划器：

- **与 `engine-render-core` 的精确边界**：`engine-rdg` 不感知相机、网格、材质或 Vulkan 分配器；它仅接收不透明 `engine-rhi` 句柄、图像二维子资源范围 `(mip, layer, aspect, full_overwrite)`、Buffer 字节子区间 `(offset, size, full_overwrite)`、满足交换律的原子/存储重叠语义（`ComputeAtomicOverlap` / `GraphicsAtomicOverlap` / `ComputeStorageOverlap`，其中图像/缓冲历史精确追踪 `ImageSlotHistory` 重叠写者集合防覆盖竞态），经四阶段确定性编译产出纯数据 `RhiFramePacket`、`RdgCompileReport` 与瞬态 1D 装箱偏移表。
- **线性存储与跨帧容量复用**：`GpuSystemGraph` 将所有 Pass 的图像/缓冲访问列表与图像子资源追踪表展平存储于图级线性竞技场 `pass_images: Vec<RdgImageAccess>`、`pass_buffers: Vec<RdgBufferRange>` 与 `image_subresources: Vec<SubresourceTrack>`（每个 `GpuSystem` 与 `ImageStateTrack` 仅保存 `Range<u32>` 切片，不必为每个 Pass 和图像分别分配访问列表），并通过 `reset()` + `compile_in_place()` 跨帧保留全部后端容量。

---

## 2. 真实源码目录结构

```text
crates/engine-rdg/src/
├── lib.rs          # GpuSystemGraph (线性竞技场 pass_images/pass_buffers/image_subresources + reset/compile_in_place) 与公开门面
├── builder.rs      # GpuSystemGraph 资源登记、外部输出声明与命令构建器 (add_system*/fill_buffer*/copy_*)
├── types.rs        # RdgImageAccess、RdgBufferRange、RdgBufferUsage 与 RdgDebugConfig 等声明式图类型
├── command.rs      # GpuCommand、ImageStateTrack、BufferStateTrack、ObservedPassLifetimes 与 RdgCompileReport
├── plan.rs         # 覆盖感知死 Pass 剔除、依赖图组装与组锚定生命周期采样
│   ├── hazards.rs  # 展开子资源槽 Slots、重叠写者追踪 ImageSlotHistory 与字节区间历史 RangedBufferHistory
│   └── validate.rs # 编译前访问/偏移/拷贝范围校验与图像/缓冲物理别名冲突检查
├── batches.rs      # 双趟窗口收紧 + EDF 单调多波次 3 队列 (Graphics/AsyncCompute/Transfer) Fork/Join 调度器
├── validation.rs   # 3D 向量时钟等待链因果证明器 verify_waits 与 ResourceAuditFrame 导出
├── transient.rs    # TransientInterval、TransientImageDesc、TransientBufferDesc、TransientLifetimePlan 与 RdgGanttBar
│   ├── pack.rs     # 1D 生命周期区间装箱器 pack_transient_intervals、IntervalPackSpec 与 PackedPlacement
│   └── cache.rs    # 多槽位 PlacedResourceCache 与帧代际垃圾回收
├── capture.rs      # RenderGraphCapture, QueueBatch 与 2D 显存别名甘特图诊断快照导出
├── lower.rs        # 屏障与指令下降主入口
│   ├── alias.rs    # 泛型 AliasOccupant<Id> 与物理别名交接屏障，统一维护图像与缓冲各自堆内的字节区间交接
│   ├── split.rs    # 每批的事件槽、生产者/消费者对、屏障计划和逐 Pass Set/Wait 位掩码
│   ├── images.rs   # 子资源级布局转换、物理别名交接屏障与调试 Quiet-NaN Clobber 注入
│   ├── buffers.rs  # 字节子区间级读写屏障、原子重叠免除 WAW 与 Buffer 别名交接
│   ├── finalize.rs # 指令下降、事件插槽拼接与 MergeRenderPasses 动态渲染融合
│   └── epilogue.rs # 跨队列尾声图像/局部缓冲刷新与帧尾外部输出最终布局转换
└── tests/          # 按主题拆分的图编译/多队列调度/渲染通道融合/别名装箱/诊断单元测试 (mod.rs, async_queues.rs, barriers.rs, culling.rs, render_pass_merge.rs, transient.rs)
```

---

## 3. 四阶段确定性编译流水线与数学原理

### 3.1 阶段 1：子资源/字节区间追踪与覆盖感知死 Pass 剔除（`plan.rs`）

- 图像按展开槽位 $s = \text{layer} \cdot N_{\text{mips}} + \text{mip}$ 独立追踪写者历史；Buffer 通过 `RangedBufferHistory` 维护整缓冲快路径与任意半开字节区间 $[o, o + \text{size})$ 写历史。
- 从带副作用（`has_side_effects`）或写入外部导出资源（如 Swapchain、跨帧历史缓冲）的根 Pass 出发执行反向 BFS：当活跃消费者读取槽 $s$ 时沿写链反向激活生产者，**一旦遇到 `full_overwrite == true` 的覆盖写者，立即截断更早的被覆盖写者**。
- 所有未标记为 `live` 的死 Pass 被彻底剥离，不会进入命令缓冲与物理屏障下降阶段，同时 `ImageSlotHistory` 追踪同槽位并发重叠写者并正确激活全部关联生产者；跨队列尾声自动按字节子区间刷新局部写入缓冲，杜绝异步队列局部写入遗漏同步。
- 光追构建命令 `GpuCommand::Acceleration` 与 `reads_tlas` 查询通过独立的 `AccessHistory` 建立执行依赖。绑定表、几何页和 GPU 变形数据仍由各消费 Pass 声明读取。对于仅由 CPU 写入且本帧在 GPU 上只读的 KHR 顶点、索引和表面数据，渲染核心通过 `ResourceAuditFrame` 逐帧登记一次，避免在每个表面查询 Pass 中复制完整句柄列表。若改为 GPU 上传或计算写入，生产者和消费者都必须在图中声明对应缓冲访问。
- `RdgBufferUsage` 为加速结构构建区分四种访问，均同步在 `ACCELERATION_STRUCTURE_BUILD` 阶段。`AccelerationInput` 读取几何和已有结构。`AccelerationIndirectInput` 以 `INDIRECT_COMMAND_READ` 读取命令记录与计数。`AccelerationOutput` 以 `ACCELERATION_STRUCTURE_WRITE` 写入结果、地址或尺寸。`AccelerationScratch` 声明临时区的加速结构读写，使连续构建复用同一临时区时生成读写屏障。剔除与抓图都只把纯写用途视为无读取依赖。[屏障回归测试](../../crates/engine-rdg/src/tests/barriers.rs) 覆盖从计算生成命令、两次构建直到计算读取地址的整条链。

### 3.2 阶段 2：双趟单调多波次 3 队列 Fork/Join 调度与 3D 向量时钟证明（`batches.rs`, `validation.rs`）

1. **双趟 Graphics 锚点窗口收紧**：记主轴 `Graphics` Pass 序号为 $0, 1, \dots, G - 1$。对每个异步 Pass $u \in \{\text{AsyncCompute}, \text{Transfer}\}$：
   $$\text{earliest}[u] = \max_{(p \to u)} \text{gfx\_anchor}(p), \qquad \text{latest}[u] = \min_{(u \to c)} \text{gfx\_anchor}(c)$$
2. **EDF 单调多波次切分**：按 $(\text{latest}[u], \text{earliest}[u], u)$ 排序，分别为 `AsyncCompute` 与 `Transfer` 维护**相互独立的单调不减游标** $(\text{cur\_fork}, \text{cur\_join})$（使 DMA 上传绝不阻塞或拉长异步计算波次），并仅在 `raw_join >= last.join + 2` 或上一波次含加速结构构建且 `raw_join > last.join` 时才切分新波次，避免将连续计算节点拆碎为微批次。仅当满足真重叠不变量 $\text{fork} + 1 < \text{join}$（中间至少夹有 1 个可并发执行的 Graphics Pass）时才派发至异步队列，否则自动内联回 Graphics 队列消除无效跨队列信号量开销。
3. **3D 向量时钟因果完备性验证（`verify_waits`）**：为每个批次 $b$ 递推三维已知进度向量 $\mathbf{C}[b] \in \mathbb{N}^3$（对应 `[Graphics, AsyncCompute, Transfer]`）：
   $$\mathbf{C}[b][q] = \max\!\Big(\text{prev\_on\_same\_queue}[q],\ \max_{w \in \text{waits}(b)} \mathbf{C}[w.\text{source}][q]\Big)$$
   对图中任意跨队列依赖边 $(p \to c)$，编译期断言 $\mathbf{C}[b_c][q_p] \ge \text{seq}(b_p)$，从数学上杜绝漏等信号量与跨队列环路死锁。

### 3.3 阶段 3：组锚定生命周期与双轨 1D 瞬态显存别名装箱（`transient.rs`）

- **抗漂移组锚定逻辑刻度**：每个高层 `RenderSystem` 绑定固定 `group_ordinal`，子 Pass 刻度编码为 $\text{tick} = \text{group\_ordinal} \times 256 + \min(\text{sub\_pass}, 255)$（系统级回退 `product_intervals` 同属 256-tick 坐标系 `[pos*256, pos*256+255]`）；跨异步波次的资源自动拓宽生命周期以包络完整 Graphics $[\text{fork\_tick}, \text{join\_tick}]$ 窗口。`PlacedResourceCache<K, V>` 采用每键多槽位桶 `HashMap<K, Vec<(V, u64)>>`，防止共享同一物理偏移 `(extent, format, usage, heap_id, byte_start)` 的多个不交叠瞬态资源在 `repack()` 释放回缓存时互相覆写触发提前 `Drop`。
- **最大体积优先 1D 区间装箱（`pack_transient_intervals`）**：在同一物理内存类型桶内按 `(size_bytes DESC, effective_first_tick ASC, index ASC)` 排序，扫描时间有交集的已放置字节区间 $\{[a_k, b_k)\}$，取首个满足 $\operatorname{align\_up}(\text{cursor}, \text{align}_i) + \text{size}_i \le a_k$ 的空隙落位，并在交接处由区间分裂追踪器 `AliasOccupant` 自动注入精确 Alias Handoff 屏障。

### 3.4 阶段 4：Split-Barrier 提升、`MergeRenderPasses` 融合与尾声屏障（`lower/split.rs`、`lower/finalize.rs`、`lower/epilogue.rs`）

- **Split-Barrier 自动提升**。同一批内，上次写入的图像需要布局转换且生产者 $p$ 与消费者 $c$ 间距 $c - p \ge 2$ 时，按 $(p,c)$ 分配事件。相同点对的所有图像转换追加到同一份 `BarrierPlan`。每批最多 32 个事件，槽满后仍可向已有点对追加，新点对使用普通屏障。每个 Pass 用两个 32 位掩码记录 Set 与 Wait。编译器为每个槽生成一次 Set 和一次后续 Wait，二者携带相同的屏障，提交前由 `RhiFramePacket::prepare_submission` 校验配对与顺序。
- **`MergeRenderPasses`**。相邻 `GraphicsSecondary` 共享渲染范围、附件视图和布局，且后继 `LoadOp` 为 `Load | DontCare` 时，编译器检查合并的同步条件。仅图形次级命令收集全部读写句柄。除可消除的同布局附件屏障外，后继屏障涉及的任何资源只要被前缀读过或写过，就禁止上提，避免将先读后写的依赖移到读取之前。合并后将 Set 下沉到渲染范围末尾，遇到 Wait 则结束合并并先发出待处理的 Set。

### 3.5 图抓取与生命周期的职责划分

- [capture.rs](../../crates/engine-rdg/src/capture.rs) 直接读取 `ImageStateTrack.label` 与 `BufferStateTrack.label`。在登记资源之后、调用 `capture(GraphSnapshot)` 之前设定的名称同样保留。编译时对活跃与被裁掉的节点使用同一份资源信息，不再维护独立的图像和缓冲名称映射。
- 图像名称携带图像编号和 Mip，多层图像再区分 Layer。缓冲名称携带编号，例如 `DiffuseExitance [B12]`。测试应按用途名称和实际读写边匹配，不假定资源编号跨帧不变。详见 [transient.rs 的别名测试](../../crates/engine-rdg/src/tests/transient.rs)。
- `compile_in_place` 的 `RdgCompileReport.observed_lifetimes` 供渲染内核下一帧规划使用。是否额外导出图快照或甘特图由宿主决定。关闭两者时仍会推导依赖、生成屏障、采集瞬态堆用量和生命周期。

---

## 4. 相关文档

- 底层提交包与无头测试桩：[engine-rhi.md](engine-rhi.md)
- 高层 `RenderSystemGraph` 与物理瞬态池宿主：[engine-render-core.md](engine-render-core.md)
