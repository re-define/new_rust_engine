# `engine-rdg` — 渲染依赖图的编译与同步

- **所属层级**　Layer 2
- **Crate 路径**　`crates/engine-rdg`
- **实现入口**　[builder.rs](../../crates/engine-rdg/src/builder.rs) · [plan.rs](../../crates/engine-rdg/src/plan.rs) · [batches.rs](../../crates/engine-rdg/src/batches.rs) · [transient.rs](../../crates/engine-rdg/src/transient.rs) · [lower.rs](../../crates/engine-rdg/src/lower.rs)

## 职责与边界

RDG 把渲染系统声明的资源访问转成确定的执行批次、屏障和内存复用计划。资源的业务含义由声明者负责，设备录制由 RHI 承担。

- **工作区依赖**　`engine-core`、`engine-rhi`（外部核心依赖 `anyhow`、`bytemuck`、`serde`；依赖与源码隔离边界见 [跨模块契约](../contracts-and-interfaces.md)）。

## 数据流与生命周期

各节点先声明子资源、阶段和读写范围。编译器按依赖排程，计算跨队列等待、活跃区间和别名安排，随后生成设备可消费的命令与诊断。持久历史由图外拥有者跨帧保存。

### 建图与设备录制

`engine-rdg` 是纯 CPU 的 GPU Pass 图编译器与瞬态显存规划器：

- **与 `engine-render-core` 的边界**　不感知相机、网格、材质或 Vulkan 分配器。仅接收不透明 `engine-rhi` 句柄、图像子资源范围 `(mip, layer, aspect, full_overwrite)`、Buffer 字节子区间 `(offset, size, full_overwrite)` 与交换律重叠语义（`ComputeAtomicOverlap` / `GraphicsAtomicOverlap` / `ComputeStorageOverlap`，`ImageSlotHistory` 精确追踪同槽重叠写者），经四阶段确定性编译产出纯数据 `RhiFramePacket`、`RdgCompileReport` 与瞬态 1D 装箱偏移表。
- **线性竞技场与跨帧复用**　`GpuSystemGraph` 将所有 Pass 的图像/缓冲访问列表与图像子资源追踪展平存于图级线性竞技场 `pass_images`、`pass_buffers` 与 `image_subresources`（每 Pass 与图像仅保存 `Range<u32>` 切片），并通过 `reset()` + `compile_in_place()` 跨帧复用底层容量。

### 四阶段确定性编译流水线与数学原理

#### 阶段 1：子资源/字节区间追踪与覆盖感知死 Pass 剔除（`src/plan.rs`）

- 图像按展开槽位 $s = \text{layer} \cdot N_{\text{mips}} + \text{mip}$ 追踪写者历史；Buffer 通过 `RangedBufferHistory` 维护整缓冲快路径与任意半开字节区间 $[o, o + \text{size})$ 写历史。
- 从带副作用（`has_side_effects`）或写入外部导出资源（Swapchain、跨帧历史等）的根 Pass 执行反向 BFS：活跃消费者读取槽 $s$ 时沿写链反向激活生产者，**遇 `full_overwrite == true` 写者立即截断更早的被覆盖写者**；未标记 `live` 的死 Pass 不进入后续下降阶段。`ImageSlotHistory` 追踪同槽重叠写者并激活全部关联生产者；跨队列尾声按字节子区间刷新局部写入缓冲。
- 光追构建命令 `GpuCommand::Acceleration` 与 `reads_tlas` 查询经独立 `AccessHistory` 建立执行依赖；绑定表、几何页和 GPU 变形数据由消费 Pass 声明读取。仅 CPU 写入且本帧 GPU 只读的 KHR 顶点、索引和表面数据由渲染核心通过 `ResourceAuditFrame` 逐帧登记一次；若改为 GPU 上传或计算写入，生产者和消费者均须在图中声明访问。
- `RdgBufferUsage` 为加速结构构建区分四种访问（均在 `ACCELERATION_STRUCTURE_BUILD` 阶段同步）：`AccelerationInput`（几何与已有结构）、`AccelerationIndirectInput`（`INDIRECT_COMMAND_READ`，命令记录与计数）、`AccelerationOutput`（`ACCELERATION_STRUCTURE_WRITE`，结果/地址/尺寸）与 `AccelerationScratch`（加速结构读写，保证连续复用同一临时区时插入读写屏障）。剔除与抓图仅将纯写用途视为无读取依赖，详见 [屏障回归测试](../../crates/engine-rdg/src/tests/barriers.rs)。

#### 阶段 2：双趟多波次 3 队列调度与 3D 向量时钟证明（`src/batches.rs`、`src/validation.rs`）

1. **双趟 Graphics 锚点窗口收紧**　记主轴 `Graphics` Pass 序号为 $0, 1, \dots, G - 1$。对每个异步 Pass $u \in \{\text{AsyncCompute}, \text{Transfer}\}$：
   $$\text{earliest}[u] = \max_{(p \to u)} \text{gfx\_anchor}(p), \qquad \text{latest}[u] = \min_{(u \to c)} \text{gfx\_anchor}(c)$$
2. **EDF 单调多波次切分**　按 $(\text{latest}[u], \text{earliest}[u], u)$ 排序，分别为 `AsyncCompute` 与 `Transfer` 维护独立单调游标 $(\text{cur\_fork}, \text{cur\_join})$（DMA 上传不阻塞或拉长异步计算波次），仅在 `raw_join >= last.join + 2` 或上一波次含加速结构构建且 `raw_join > last.join` 时切分新波次。仅满足真重叠不变量 $\text{fork} + 1 < \text{join}$ 时派发至异步队列，否则内联回 Graphics 队列。
3. **3D 向量时钟因果证明（`verify_waits`）**　为每个批次 $b$ 递推三维进度向量 $\mathbf{C}[b] \in \mathbb{N}^3$（对应 `[Graphics, AsyncCompute, Transfer]`）：
   $$\mathbf{C}[b][q] = \max\!\Big(\text{prev\_on\_same\_queue}[q],\ \max_{w \in \text{waits}(b)} \mathbf{C}[w.\text{source}][q]\Big)$$
   对任意跨队列依赖边 $(p \to c)$ 编译期断言 $\mathbf{C}[b_c][q_p] \ge \text{seq}(b_p)$，防止漏等信号量与跨队列环路死锁。

#### 阶段 3：组锚定生命周期与 1D 瞬态显存别名装箱（`src/transient.rs`）

- **组锚定逻辑刻度**　每个高层 `RenderSystem` 绑定固定 `group_ordinal`，子 Pass 刻度编码为 $\text{tick} = \text{group\_ordinal} \times 256 + \min(\text{sub\_pass}, 255)$。跨异步波次的资源拓宽生命周期以包络完整 Graphics $[\text{fork\_tick}, \text{join\_tick}]$ 窗口。`PlacedResourceCache<K, V>` 采用每键多槽位桶 `HashMap<K, Vec<(V, u64)>>`，避免共享同一物理偏移 `(extent, format, usage, heap_id, byte_start)` 的不交叠瞬态资源在 `repack()` 释放回缓存时互相覆写提前 `Drop`。
- **最大体积优先 1D 区间装箱（`pack_transient_intervals`）**　在同一内存类型桶内按 `(size_bytes DESC, effective_first_tick ASC, index ASC)` 排序，扫描时间相交的已放置字节区间 $\{[a_k, b_k)\}$，取首个满足 $\operatorname{align\_up}(\text{cursor}, \text{align}_i) + \text{size}_i \le a_k$ 的空隙落位，并由区间分裂追踪器 `AliasOccupant` 在交接处注入 Alias Handoff 屏障。

#### 阶段 4：Split-Barrier 提升、`MergeRenderPasses` 融合与尾声屏障（`src/lower/`）

- **Split-Barrier 自动提升**　同批内上次写入的图像需要布局转换且生产者 $p$ 与消费者 $c$ 间距 $c - p \ge 2$ 时，按 $(p, c)$ 分配事件并合并同点对的图像转换。每批最多 32 个事件（槽满后仍可追加至已有点对，新点对退回普通屏障），每个 Pass 用两个 32 位掩码记录 Set 与 Wait，提交前由 `RhiFramePacket::prepare_submission` 校验配对与顺序。
- **`MergeRenderPasses`**　相邻 `GraphicsSecondary` 共享渲染范围、附件视图与布局且后继 `LoadOp` 为 `Load | DontCare` 时，检查同步条件（仅图形次级命令收集读写句柄。除可消除的同布局附件屏障外，后继屏障涉及的资源只要被前缀读过或写过即禁止上提）。合并后将 Set 下沉至渲染范围末尾，遇 Wait 则结束合并并先发出待处理 Set。

#### 图抓取与生命周期分工

- [capture.rs](../../crates/engine-rdg/src/capture.rs) 直接读取 `ImageStateTrack.label` 与 `BufferStateTrack.label`（登记后、`capture(GraphSnapshot)` 前设置的标签均保留），活跃与裁除节点共享同一份资源信息。
- 图像名称携带图像编号和 Mip（多层图像附加 Layer），缓冲名称携带编号（如 `DiffuseExitance [B12]`）；测试应按用途名称和读写边匹配，不假设资源编号跨帧不变，见 [transient.rs 别名测试](../../crates/engine-rdg/src/tests/transient.rs)。
- `compile_in_place` 产出的 `RdgCompileReport.observed_lifetimes` 供渲染核心下一帧规划使用；关闭图快照和甘特图导出时仍正常推导依赖、生成屏障并采集瞬态堆用量与生命周期。

## 修改与扩展

新增访问模式时把显式资源、间接地址引用和队列阶段一起纳入冲突分析。加入一组必须同步和一组允许并行的反例，再修改编译与降级逻辑。

### 子系统布局

| 编译阶段 / 子系统 | 入口文件 | 核心职责 |
| :--- | :--- | :--- |
| **图构建与声明类型** | `src/lib.rs`、`src/builder.rs`、`src/types.rs`、`src/command.rs` | `GpuSystemGraph` 线性竞技场、命令构建器、`RdgImageAccess`/`RdgBufferRange`/`RdgBufferUsage` 与 `RdgCompileReport` |
| **阶段 1：依赖与剔除** | `src/plan.rs`、`src/plan/hazards.rs`、`src/plan/validate.rs` | 子资源槽与字节区间冲突追踪、覆盖感知死 Pass 剔除、编译前范围与别名冲突校验 |
| **阶段 2：多队列与因果证明** | `src/batches.rs`、`src/validation.rs` | 双趟窗口收紧 + EDF 3 队列 Fork/Join 调度、3D 向量时钟 `verify_waits` 与 `ResourceAuditFrame` 导出 |
| **阶段 3：瞬态装箱与缓存** | `src/transient.rs`、`src/transient/pack.rs`、`src/transient/cache.rs` | 组锚定生命周期、最大体积优先 1D 装箱 `pack_transient_intervals` 与多槽位 `PlacedResourceCache` |
| **阶段 4：屏障与指令下降** | `src/lower.rs`、`src/lower/split.rs`、`src/lower/finalize.rs`、`src/lower/epilogue.rs` | 子资源/字节区间屏障、别名交接 `AliasOccupant`、Split-Barrier 提升、`MergeRenderPasses` 融合与尾声刷新 |
| **诊断抓图** | `src/capture.rs` | `RenderGraphCapture`、`QueueBatch` 与 2D 显存别名甘特图导出 |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-rdg`。

排查读回错误时从生产者到消费者逐边核对写后读、跨队列等待与别名边界。相同输入应给出相同排序，互不重叠的字节范围应保留并行机会。

### 关联文档

- 底层提交包与无头测试桩：[engine-rhi.md](engine-rhi.md)
- 高层 `RenderSystemGraph` 与物理瞬态池宿主：[engine-render-core.md](engine-render-core.md)
