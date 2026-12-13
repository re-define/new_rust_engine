# engine-rhi-vulkan · Vulkan 设备、队列执行与计时

[运行手册索引](../modules.md) · [包清单](../../crates/engine-rhi-vulkan/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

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

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | 无工作区内直接依赖 |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |

[device.rs](../../crates/engine-rhi-vulkan/src/device.rs) · [resources.rs](../../crates/engine-rhi-vulkan/src/resources.rs) · [commands.rs](../../crates/engine-rhi-vulkan/src/commands.rs) · [batch_pool.rs](../../crates/engine-rhi-vulkan/src/batch_pool.rs) · [rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs) · [profiler.rs](../../crates/engine-rhi-vulkan/src/profiler.rs) · [mega.rs](../../crates/engine-rhi-vulkan/src/mega.rs) · [swapchain.rs](../../crates/engine-rhi-vulkan/src/swapchain.rs)

## 排查和验证

GPU 百分位受剖析模式影响。重叠模式下，同一时间段可能同时计入图形和计算。先检查实际队列族与索引，再看每个 Pass 的活动帧数和等待关系。

运行 `--benchmark 300 --gpu-profile target/passes.csv --gpu-overlap`，核对图形、计算、传输列与设备实际映射。配合 Vulkan 同步验证检查对象生命周期和跨队列屏障。

```powershell
cargo test --locked -p engine-rhi-vulkan
```
