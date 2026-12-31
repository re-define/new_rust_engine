# `engine-rdg` — 渲染依赖图的编译与同步

- **所属层级**　Layer 2
- **Crate 路径**　[`crates/engine-rdg`](../../crates/engine-rdg/Cargo.toml)
- **实现入口**　[builder.rs](../../crates/engine-rdg/src/builder.rs) · [plan.rs](../../crates/engine-rdg/src/plan.rs) · [batches.rs](../../crates/engine-rdg/src/batches.rs) · [transient.rs](../../crates/engine-rdg/src/transient.rs) · [lower.rs](../../crates/engine-rdg/src/lower.rs)

## 职责与边界

RDG 把渲染系统声明的资源访问转成确定的执行批次、屏障和内存复用计划。资源的业务含义由声明者负责，设备录制由 RHI 承担。

## 数据流与生命周期

### 建图与设备录制

[RenderSystemGraph::record_viewport](../../crates/engine-render-core/src/systems/record.rs) 依次执行特性、声明输出、调用 `GpuSystemGraph::compile_in_place`。RDG 在 CPU 上生成 `RhiFramePacket` 和 `RdgCompileReport`。渲染核心保存持久资源与每个视口的瞬态池，RHI 负责设备录制和提交。

`GpuSystemGraph` 通过 `pass_images`、`pass_buffers` 和 `image_subresources` 三个连续数组保存访问声明与图像状态。每个 Pass 或图像持有对应的 `Range<u32>`。`reset()` 清除该帧的资源、导出标记和抓图状态，保留底层容量。新一帧需重新登记句柄与初始状态。

### 四阶段编译

#### 阶段 1　剔除无用 Pass 并收集依赖

- 编译器以外部输出为初始需求，按声明逆序扫描一次，保留 `pinned` 或写入活跃资源的 Pass。先清除纯覆盖写满足的需求，再登记该 Pass 的读和部分写。图像按层和 mip 分槽，缓冲剔除按整个缓冲追踪，局部覆盖不能截断其他字节的生产者。编译器先在同一工作区标记保留项，随后按原序移出命令。全部保留时整批移动，抓图时仍按原序保存被剔除的 Pass。
- `ImageStateTrack::access_slots` 直接使用登记时分配的子资源范围，剔除、依赖和屏障共享偏移。`ImageSlotHistory` 收集同槽的 `ComputeStorageOverlap` 写者。`RangedBufferHistory` 对整缓冲采用快速路径，局部访问按半开字节区间检查冲突，允许 `ComputeAtomicOverlap` 和 `GraphicsAtomicOverlap` 之间的可交换写并行。历史记录借用图内声明，连续的读或可交换原子写只跳过同类尾段，不能跨过清零或其他冲突写。
- `DispatchSize::Indirect` 从 `args_offset` 读取三个 32 位组数。编译前检查 4 字节对齐和 12 字节范围溢出。同一缓冲另有着色器访问时，只有完整覆盖参数的声明才能代替独立的间接读。局部相交的声明保留间接读取阶段，缺少完整覆盖时补入精确参数范围。缓冲实际容量由[设备资源审计](../../crates/engine-rhi-vulkan/src/validation/audit.rs)核对。
- 光追构建命令 `GpuCommand::Acceleration` 与 `reads_tlas` 查询经独立 `AccessHistory` 建立执行依赖；绑定表、几何页和 GPU 变形数据由消费 Pass 声明读取。仅 CPU 写入且本帧 GPU 只读的 KHR 顶点、索引和表面数据由渲染核心通过 `ResourceAuditFrame` 逐帧登记一次；若改为 GPU 上传或计算写入，生产者和消费者均须在图中声明访问。
- `RdgBufferUsage` 为加速结构构建区分四种访问（均在 `ACCELERATION_STRUCTURE_BUILD` 阶段同步）：`AccelerationInput`（几何与已有结构）、`AccelerationIndirectInput`（`INDIRECT_COMMAND_READ`，命令记录与计数）、`AccelerationOutput`（`ACCELERATION_STRUCTURE_WRITE`，结果/地址/尺寸）与 `AccelerationScratch`（加速结构读写，保证连续复用同一临时区时插入读写屏障）。剔除与抓图仅将纯写用途视为无读取依赖，详见 [屏障回归测试](../../crates/engine-rdg/src/tests/barriers.rs)。

#### 阶段 2　多队列调度与等待校验

当可重叠的图形工作仅为一个工作组的纯缓冲初始化时，候选工作留在图形队列，避免为重置间接头单独拆批。判据只看派发尺寸、写访问、图像、光追依赖和固定执行标记。间接派发、图像处理、有输入的计算和更大的窗口仍按原调度器评估，回退后重新计算窗口。

1. 沿 DAG 正向取最晚的图形生产者，反向取最早的图形消费者。没有图形消费者的异步读回也要在最终图形批次汇合。只有 `fork + 1 < join` 才存在可重叠的图形工作，否则将该任务放回图形队列，重新计算窗口。
2. 按 `(latest, earliest, pass_index)` 排序候选任务。计算与传输队列分别维护上一个波次，按图形分叉点和波次创建顺序提交。计算波次分叉推迟、汇合点相隔至少两个图形 Pass，或前一波包含加速结构构建且汇合点变晚时，另开计算波次。
3. 按已排程的前驱找到另一异步队列的生产波次，合并同源等待。新任务不能合入早于其生产者的批次，也不能把已有生产者的分叉点推迟到其最早消费者之后。例如上传、计算、读回三段相依时，两段传输必须分开。独立的读回仍可合批。
4. 启用 `ResourceAuditFrame` 或实际同时使用异步计算和传输队列时，`verify_waits` 按批次递推三维向量时钟。每个队列只继承本队列先前进度和显式等待的信号。生产者尚未提交、缺少等待或引用无效信号都会使编译失败。最终图形批次汇合只保证帧末完成，无法补救中途的错序。

#### 阶段 3　观测寿命并规划下次瞬态分配

- **计时基准**　按 `group_ordinal × 256 + min(sub_pass, 255)` 将声明位置映射到逻辑刻度。`PassSpan` 记录首次和末次访问。对异步资源，保留与声明区间相交的保守窗口，并从实际批次收集完整的分叉到汇合区间。这也覆盖了[输出系统](../../crates/engine-render-core/src/systems/output.rs)在帧尾声明、提前提交的读回。
- **偏移选择**　[pack_transient_intervals](../../crates/engine-rdg/src/transient/pack.rs) 按输入顺序选择首个内存类型兼容的堆，在每个堆内按体积降序、有效起点升序、原下标升序放置。已放置资源的索引按字节偏移维护，扫描时忽略寿命不相交的项目，选最低可用对齐偏移。寿命两端均包含，外部输出保留到帧末。`AliasOccupant` 在交接处生成别名屏障。
- **退役**　[图像池](../../crates/engine-render-core/src/gpu_scene/transient_pools/images.rs)和[缓冲池](../../crates/engine-render-core/src/gpu_scene/transient_pools/buffers.rs)收到观测结果后，在后续重新绑定前重排。`PlacedResourceCache` 为同一放置键保存多个对象，按重排代次清理过期项。超限时临时建立按代次、桶遍历次序和当前槽位排序的最小堆。淘汰对象交回池所有者，按 GPU 退役时间线延迟释放。

#### 阶段 4　屏障、渲染范围合并与尾声转换

- **缓冲区间同步**　同一队列上，连续读取已可见的数据或声明可并发的原子写入可以省去中间屏障。相同区间的新记录替换旧记录，或局部记录收拢为整缓冲记录时，[缓冲屏障生成](../../crates/engine-rdg/src/lower/buffers.rs)保留所有尚未同步的源阶段与访问掩码，后续冲突必须等到这些访问结束。
- **Split-Barrier 自动提升**　同批内上次写入的图像需要布局转换且生产者 $p$ 与消费者 $c$ 间距 $c - p \ge 2$ 时，按 $(p, c)$ 分配事件并合并同点对的图像转换。每批最多 32 个事件（槽满后仍可追加至已有点对，新点对退回普通屏障），每个 Pass 用两个 32 位掩码记录 Set 与 Wait，提交前由 `RhiFramePacket::prepare_submission` 校验配对与顺序。
- **`MergeRenderPasses`**　相邻 `GraphicsSecondary` 共享渲染范围、附件视图与布局且后继 `LoadOp` 为 `Load | DontCare` 时，检查同步条件（仅图形次级命令收集读写句柄。除可消除的同布局附件屏障外，后继屏障涉及的资源只要被前缀读过或写过即禁止上提）。合并后将 Set 下沉至渲染范围末尾，遇 Wait 则结束合并并先发出待处理 Set。

#### 图抓取与生命周期分工

- [capture.rs](../../crates/engine-rdg/src/capture.rs) 直接读取 `ImageStateTrack.label` 与 `BufferStateTrack.label`（登记后、`capture(GraphSnapshot)` 前设置的标签均保留），活跃与裁除节点共享同一份资源信息。
- 图像名称携带图像编号和 Mip（多层图像附加 Layer），缓冲名称携带编号（如 `DiffuseExitance [B12]`）；测试应按用途名称和读写边匹配，不假设资源编号跨帧不变，见 [transient.rs 别名测试](../../crates/engine-rdg/src/tests/transient.rs)。
- `compile_in_place` 产出的 `RdgCompileReport.observed_lifetimes` 供渲染核心下一帧规划使用；关闭图快照和甘特图导出时仍正常推导依赖、生成屏障并采集瞬态堆用量与生命周期。

## 修改与扩展

图形队列上的通用着色器采样、图形存储读取覆盖光栅化前和片元着色阶段。前者还覆盖计算着色。异步计算的等待和屏障不带图形阶段。例如 RVT 计算烘焙到网格着色器采样时，图集和页表都须可见。[屏障回归](../../crates/engine-rdg/src/tests/barriers.rs)检查编译后的两类资源。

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

在仓库根目录运行 `cargo test --locked -p engine-rdg`，以下 CPU 回归均应通过。

- [队列测试](../../crates/engine-rdg/src/tests/async_queues.rs)检查上传、计算与读回链上的两次等待，并用固定种子的两队列和三队列 DAG 逐边核对可见性。读回异常时先查生产批次、等待源与阶段，再查图形汇合点。
- [跨队列别名测试](../../crates/engine-rdg/src/tests/alias_handoffs.rs)覆盖不同资源标识的物理重叠、稍后批次中的复制、首次图像布局转换与毒化。按实际归队补足已有等待的消费阶段，跨队列图像重绑定的首次布局转换也必须与等待衔接。
- [瞬态测试](../../crates/engine-rdg/src/tests/transient.rs)切换传输队列并复用图，检查提前执行的读回不会与并发图形任务复用同一段内存。装箱测试逐个枚举对齐位置，缓存测试核对同代顺序和每个对象只退役一次。
- 这些测试检查编译结果与模拟资源审计。设备屏障与实际队列重叠需用[真机回归](engine-gpu-tests.md)和[队列评测](engine-harness.md)另行验证。

### 关联文档

- 底层提交包与无头测试桩：[engine-rhi.md](engine-rhi.md)
- 高层 `RenderSystemGraph` 与物理瞬态池宿主：[engine-render-core.md](engine-render-core.md)
