# engine-rhi-vulkan · Vulkan 设备、队列执行与计时

[运行手册索引](../modules.md) · [包清单](../../crates/engine-rhi-vulkan/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

输入为渲染线程生成的帧包和已录制的二级命令。Vulkan 设备初始化决定图形、异步计算和传输队列映射，并决定是否可启用簇级光追路径。交互路径带交换链，离屏路径支持像素回读。

## 执行顺序

1. 设备和资源层建立缓冲、图像、视图、描述符与设备地址。工作线程按帧槽和线程索引取得二级命令池，主命令池按队列和帧槽组织。复用前要确认上次提交已经完成。
2. RHI 检查批次依赖，组织上传、屏障、动态渲染和二级命令执行。跨队列通过等待与信号传递可见性，合并提交时保留实际执行的 Pass 名称。异步计算尾部结果也须纳入帧完成条件。
3. 时间戳查询围绕实际执行的批次边界记录。`GpuProfiler` 在查询可读后解析为 `GpuFrame`、`GpuBatch` 和 `GpuPass`。同一队列相邻边界可以求差，不同硬件队列的时钟不能直接相减。
4. 窗口路径完成 present，离屏按请求复制 RGBA。簇光追使用设备支持的扩展和预计算拓扑模板，相关内存和加速结构的寿命要覆盖所有引用它们的提交。

## 从 GPU 系统到队列

[批次计划](../../crates/engine-render-core/src/rdg/batches.rs)根据资源依赖、别名和队列能力计算可行分组。同队列用命令顺序与屏障，跨队列提交使用时间线，等待阶段按消费者访问确定。传输上传有独立的提交边界。编译图上的 GPU 系统和计时器记录的区域数量可能不同，屏障与附加命令也占用时间。

导出[系统图](../system-graphs.md)后，`render.json` 的 `gpu` 表示裁剪后的执行状态，`batches` 表示计划，`rhi` 提供实际队列、族号、批次等待和计时。比较同一帧的记录。独立的 GPU 区间可重叠，批次时间之和不能作为总帧时长。

## 检查一次 GPU 交接

以 Afterlight 的天空查表和直接光为例。天空节点在这台设备的异步计算队列上更新资源，直接光在图形队列读取。先在 `render.json` 中查生产者和消费者所属批次，再核对消费者的 `waits`，最后看 RHI 记录中的队列族和时间。命令是 Dispatch 并不能说明它运行在异步计算队列上。

| 观察 | 解释和下一步 |
| --- | --- |
| 当前批次没有 `waits` | 先看同一队列的前序工作，再查是否确实跨队列消费。没有显式跨队列等待也可能受同队列顺序约束 |
| 帧结束时异步计算仍有任务 | 复用帧槽前必须覆盖尾批。检查 `compute_tail_is_joined_once` 和 [RHI 提交](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) |
| CSV 少了样本 | 检查队列是否支持有效时间戳、本次捕获帧范围和最后是否排空。无读数不能填成 0 |
| 单帧耗时异常大 | 先看 `timestamp_valid_bits` 和回绕，再比较隔离与重叠模式，排查等待是否落到后续工作区间 |

[计时器](../../crates/engine-rhi-vulkan/src/profiler.rs)按捕获会话归档。重复导出时用 `late_results_do_not_leak_into_new_captures` 检查迟到结果，用 `wraps_valid_bits_and_keeps_queue_origins_independent` 验证回绕。设备队列族编号、时间戳位数和可用扩展随驱动与硬件改变，应把本机条件和结果一起保存。

## 资源所有权和命令录制

[设备分配入口](../../crates/engine-rhi-vulkan/src/memory.rs)封装每个设备唯一的分配器。创建缓冲和普通图像时，在设备后传 `MemoryClass`。上传或回读的放置偏好用 RHI 导出的 `MemoryLocation`。`memory_stats()` 返回实时计数，`memory_budget()` 查询物理堆，`allocation_report()` 按需核对具名子块。`DeferredDeletionQueue::stats()` 统计记录数，等待时间线完成的资源继续计入申请量。详见[GPU 内存与生命周期](../gpu-memory.md)。

[GpuBuffer::read_mapped](../../crates/engine-rhi-vulkan/src/resources.rs) 只返回 Vulkan 缓冲区声明的范围，分配器给出的尾部对齐字节不能当作有效数据。以 641×359 的 Vis64 为例，恰好应读到 230,119 个 `u64`。验证命令见 [NDAG 测试](../ndag-culling.md)。

[PipelinePool](../../crates/engine-rhi-vulkan/src/pipelines.rs) 持有设备引用和已经创建的管线。临时着色器模块在一次创建调用结束后释放。建到中途失败时，池也接管 Vulkan 随错误返回的有效管线。顶点管线提供顶点输入和图元装配状态，网格着色器直接输出图元。VSM 图集写入使用未指定深度附件的变体。

[图像和瞬时堆](../../crates/engine-rhi-vulkan/src/resources/images.rs)将创建图像、查询内存要求、绑定和建立视图分开。`TransientImage` 在绑定前持有图像，`bind` 校验设备身份并为一组图像分配共享内存。可用内存类型取交集，堆大小取各个对齐区间末端的最大值，未复用时的大小按图像要求求和。`GpuImage` 析构时先销毁视图与图像，最后一个堆引用释放后才回收共享分配。

[上传](../../crates/engine-rhi-vulkan/src/rhi_thread/uploads.rs)根据旧布局区分两条路径。新图像由传输队列写入，图形队列等待传输时间线后切到采样布局。已驻留图集在图形队列等待此前的采样阶段，完成复制后用 `COPY / TRANSFER_WRITE` 到着色器采样的屏障恢复读取。`fresh_and_resident_uploads_keep_distinct_queue_dependencies` 覆盖两条路径的阶段、访问位和 mip 范围。

[命令录制](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs)处理一个编译后的 Pass，共用同一套屏障转换处理直接屏障、设置事件和等待事件。[RHI 线程](../../crates/engine-rhi-vulkan/src/rhi_thread.rs)负责批次、时间线与提交。排查跨队列等待时先看批次计划，排查单个 Pass 内的访问冲突时再看录制代码。

## 录制外部计算

[ExtensionRequest](../../crates/engine-rhi-vulkan/src/device.rs) 在实例和逻辑设备创建前提供扩展名。RHI 检查必需项、去重并保留名称的所有权。没有提供者时沿用原初始化路径。

[ExternalDispatch](../../crates/engine-rhi-vulkan/src/commands.rs) 带录制对象和一个可重写整个输出的备用计算管线。图中的图像、队列、屏障和时间戳仍归引擎管理。提交前检查队列、声明的写目标、备用管线和分派范围。RHI 在 Graphics 主命令缓冲区先录制依赖，再执行提供者，后续计算重新绑定自己的管线与描述符。若提供者返回错误，先等待它可能写入的内容，再用备用计算覆盖整张输出。每个外部调用只有一个 `External` 计时区间，无法据此拆出第三方内部各次 dispatch 的时间。示例见 [NGX](render-ngx.md)。

`RhiStats::present_source` 只在交换链接受提交时记录本次复制的源尺寸。离屏模式、跳过获取或提交失败时为空。开启超分后应等于显示图像尺寸。可用 [Win32 交换链测试](../../apps/citadel-studio/src/capture/tests/optics/reconstruction/present.rs)同时覆盖异步呈现和带回读呈现。

## 可选的生命周期检查

[资源账本](../../crates/engine-rhi-vulkan/src/validation.rs)区分 Vulkan 句柄与资源代次，记录分配、视图、绑定槽、加速结构与父资源。图编译验证访问声明和跨队列等待，RHI 在预留时间线前检查句柄、读写范围、间接命令及图像复制，执行前再检查有效性。推迟释放时跟踪最后使用与销毁时间。`--resource-report` 在释放拥有者后导出，检查 `faults`、`live` 及 `destroyed`。动态生成的地址不能完全靠 CPU 证明，仍需 Vulkan 同步验证。

启用 `--trace` 时采集队列提交、等待和可用的 GPU 时间戳。即使同时输出 GPU CSV 也共用查询结果。GPU 时间在各队列内解释，排查步骤见[基础设施](../infrastructure.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)（仅测试）、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-ngx](render-ngx.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |

[device.rs](../../crates/engine-rhi-vulkan/src/device.rs) · [resources.rs](../../crates/engine-rhi-vulkan/src/resources.rs) · [commands.rs](../../crates/engine-rhi-vulkan/src/commands.rs) · [batch_pool.rs](../../crates/engine-rhi-vulkan/src/batch_pool.rs) · [rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) · [profiler.rs](../../crates/engine-rhi-vulkan/src/profiler.rs) · [mega.rs](../../crates/engine-rhi-vulkan/src/mega.rs) · [swapchain.rs](../../crates/engine-rhi-vulkan/src/swapchain.rs)

## 排查和验证

GPU 百分位受剖析模式影响。重叠模式下，同一时间段可能同时计入图形和计算。先检查实际队列族与索引，再看每个 Pass 的活动帧数和等待关系。

运行 `--benchmark 300 --gpu-profile target/passes.csv --gpu-overlap`，核对图形、计算、传输列与设备实际映射。配合 Vulkan 同步验证检查对象生命周期和跨队列屏障。

```powershell
cargo test --locked -p engine-rhi-vulkan
```
