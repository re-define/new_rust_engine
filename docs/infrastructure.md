# 跨线程追踪、异步 IO 与 GPU 资源生命周期

[整帧架构](architecture.md) · [系统图](system-graphs.md) · [流式加载](streaming.md) · [内存报告](gpu-memory.md) · [验证数据](partition-validation.md)

当镜头越过山脊后某一帧变慢，可以从三个问题入手。哪一帧在等哪个线程？请求从入队到能用花了多久？录命令时引用的资源到执行时还有效吗？三个入口共用帧号，开启方式彼此独立，平时默认关闭详细追踪和资源校验。

## 一次可复现的采集

在仓库根目录运行。先生成二进制包，才能同时看到世界文件和聚合网格的实际读取。`--cook-cells` 要求目标目录尚不存在。示例把每次输出放进新的临时目录。

```powershell
cargo build --release --locked -p citadel-studio
$exe = '.\target\release\citadel-studio.exe'
$out = Join-Path $env:TEMP ("nre-" + [guid]::NewGuid())
New-Item -ItemType Directory -Path $out | Out-Null
& $exe --scene afterlight --cook-cells "$out\world"
& $exe --scene "$out\world" --shadows vsm --benchmark 240 --trace "$out\frame.json" --trace-stride 4 --resource-report "$out\resources.json" --gpu-profile "$out\passes.csv" --gpu-overlap --gpu-memory-report "$out\memory.csv" --stream-report "$out\coverage.csv"
& $exe --scene "$out\world" --shadows vsm --system-graphs "$out\graphs" --graph-frame 12
```

各输出使用独立文件名。`--trace-stride` 必须配合 `--trace` 且大于零。`--resource-report` 自动开启校验，单用 `--validate-resources` 则只输出校验统计。关掉所有采集再测吞吐，特别是 `--stream-report` 每帧会遍历一次逻辑放置表。

| 文件 | 主键和时间口径 | 适合回答 |
| --- | --- | --- |
| `frame.json` | `args.frame`，可带 `step`、`request`、来源或消费帧 | 工作在哪条线程开始，谁在等待，结果被哪帧使用 |
| `passes.csv` | Render 帧号、实际队列、GPU 时间戳区间 | 哪个 pass 慢，哪些工作放在 Graphics 或 Compute |
| `memory.csv` | Render 帧号和堆采样来源帧 | 哪类分配增长，分配器占用与驱动预算如何变化 |
| `coverage.csv` | 本次 World 更新的帧号 | 视野内新增、移除、替换或聚合回退 |
| `resources.json` | 每次创建的代次 ID、父级、时间线 | 哪一代句柄被谁使用、何时退休、退出后是否仍存活 |
| `graphs` | 单帧 World、Render、GPU 和 RHI 的结构 | 依赖是否真实存在，哪些系统被裁掉，哪些批次需要等待 |

## Trace 的读取顺序

[会话](../crates/engine-core/src/trace.rs)由 `EngineConfig` 传给世界、工作池、物理线程、Render 和 RHI。`Trace::default()` 为空，启用时 `Trace::capture(first, stride, events_per_lane)` 建立会话。同进程的多次运行彼此隔离。每条线程第一次写入时注册一条轨道，之后从线程局部的弱引用查找会话，单独锁定自己的事件缓冲。上限 256 条轨道，Studio 每条最多 262,144 条事件，超额计入 `dropped`。

1. 基准预热 10 帧，第一条正式帧是 11。步长 4 取 11、15、19 等帧。交互、录制和审计从帧 1 起。线程晚收到的反馈仍按生产帧标记。找不到后续事件时，先核对采样条件、队列是否排空和 `metadata.dropped`。
2. 在 Perfetto 的 Trace Viewer 中打开 [Chrome Trace JSON](../crates/engine-core/src/trace/export.rs)。在 `Engine CPU` 找 `Game`，展开 World 系统区间、并行任务和物理步骤。同步查询与异步模拟各自有来源帧，不能把收到结果的时刻当成模拟发生的时刻。
3. 沿 `DispatchRT`、`Render`、`WaitRTReply`、`WaitGPUSlot` 和 RHI 的 `WaitSlot` 查找等待。CPU 轨道共用单调时钟，内部单位 ns，JSON 的 `ts`、`dur` 单位 µs。作用域事件用 `X`，瞬时事件用 `i`。嵌套区间有包含关系，不能直接求和。
4. GPU 时间戳按帧槽完成后回收。查看 `pid=2` 的队列轨和 `queue_offset_ns`。`metadata.gpu_clock=frame_queue_relative` 表示每个帧和队列各有原点。导出器把这些区间排列在 CPU 区间之后，保留各自的相对间隔和持续时间。屏幕上的跨轨水平距离不能用来推算 CPU 与 GPU 的同步延迟或跨队列重叠。核实依赖用系统图的等待边。
5. 只启用 Trace 时保留 GPU 重叠调度。单独指定 `--gpu-profile` 默认隔离计时，`--gpu-overlap` 用于观察并发调度。两种口径要分开比较。详见[渲染测量](rendering.md)。

线程上新加一个固定工作区间时，传递原始帧号。步骤或异步操作再附上真实步号或请求号。动态字符串放到 `enabled()` 分支里，避免关闭追踪时构造名称。

```rust
let frame = trace.frame(frame_id).step(step_id);
let _scope = frame.span("Simulation", "SyncQueries");
frame.mark("Simulation", "QueryInputs", &[("source_frame", source_frame)]);
```

## 共用异步 IO

[调度器](../crates/engine-jobs/src/io.rs)和[工作线程](../crates/engine-jobs/src/io/worker.rs)提供一个运行时共用的阻塞 IO 线程池。场景的 `streaming.io_workers` 默认为 4，合法范围 1 至 32。World 单独用于测试时可以延迟创建自己的池。CPU 并行计算仍走任务工作池，GPU 页安装、实体发布和渲染提交分别回到原所属线程。

| 消费者 | 准入数量 | 估算字节额度 | 从工作线程回到所属系统的边界 |
| --- | ---: | ---: | --- |
| [WorldCell](../crates/engine-world/src/streaming/queue.rs) | 32 项待处理，通道多留 1 个替换名额 | 512 MiB | 读取文件目录或克隆蓝图，检查坐标、CRC、行，World 分批构建并整层发布 |
| [GeometryPage](../crates/engine-render-core/src/geometry_streaming/io.rs) | 128 项，另受安装队列和阴影限额约束 | 32 MiB | 工作线程验证和解码，Render 按资产代次、父页和时间线修补安装 |
| [RenderHlod](../crates/engine-render-core/src/static_scene/archive/streaming.rs) | 32 项 | 32 MiB，单块至多 8 MiB | 按 `static.rpack` 目录定位并校验网格，发布前继续显示完整原始集合 |
| [TextureTile](../crates/engine-render-core/src/virtual_texture/reads.rs#L79) | 48 个文件区间 | 8 MiB 文件数据，另限 8 MiB 解码结果 | 工作线程读取 VTEX 区间并逐块校验。渲染线程核对注册代次，拿到上传空间后再分配物理页 |

`IoRequest` 保存生产帧、来源代次、优先级和预计字节数。`IoLane::try_submit` 返回的 `Ok(Some(ticket))` 代表已受理，`Ok(None)` 表示临时满载，需求留在消费端下次再试。单个请求本来就超出通道上限时立即返回错误，避免永久重试。通道额度跨越排队、执行和未释放的结果。World 文件的预留按 64 KiB 估算，内存蓝图按描述行估算，不包含所有解码临时分配。预留值不能作为进程内存硬上限。

全局等待队列最多 256 项。每次出队选择 `priority + 1024 × 已等待的出队次数` 最大者，同分时先发先取。可见需求可以给已排队的预取提权。每个线程最多缓存 16 个按路径和代次区分的文件游标。页读取和 HLOD 分段读取可以复用游标，世界文件由自己的目录读取器处理。

`IoTicket::poll` 只消费一次。失去兴趣时释放票据，排队中的任务立即移除，已开始的读取可以协作取消。读取已经进入系统调用时，通道额度等工作线程退出后才会释放。完成、失败和取消互斥，丢弃已完成但未取走的结果只记 `Discard`。工作闭包 panic 会转成失败结果。停池唤醒线程并回收未执行请求，等待者可以看到执行器停止错误。

在 Trace 里按 `request` 过滤，先找到通道名，再观察 `Execute`、`ReadRange` 或 `ReadCellDirectory`、解码区间和 `Ready`。`CellReceived → CellPublished`、`PageReceived → PageInstalled`、`HlodInstalled` 标出消费位置。若 `Ready` 很早但安装很晚，先看实体构建预算、父页、上传环和在途时间线，再决定是否增加 IO 线程。

控制台的 `submitted`、`ready`、`failed`、`cancelled` 为累计任务数，`backpressure` 按尝试计数，`outstanding` 和 `reserved` 反映采样时仍占用的名额和估算字节。`bytes` 是累计登记的实际读取量。内存蓝图也可有大量成功任务而没有磁盘流量。

纹理受两个方向的压力。请求很密时，[批次生成](../crates/engine-render-core/src/virtual_texture/reads.rs#L230)只合并同一代、文件中连续且确有需求的块，每次至多 16 块、256 KiB，不跨空隙预读。GPU 上传跟不上时，在途和待上传结果合计按每帧上传额度的四倍准入，上限 256 块，同时检查解码后的字节数。一个批次里即使只有一块仍有需求，整个返回缓冲在消费前都占额度。连续 16 帧未续期的需求会进入过期检查。

排查时把 `TextureTile` 的 `ReadRange`、`DecodeTiles` 和 [上传](../crates/engine-render-core/src/virtual_texture/upload.rs#L139) 对起来看。`InvalidTile` 表示读到了坏块，可以继续用祖先 mip，同批其他正常块仍可用。`VTEX IO` 的 `startup` 还包含启动时同步读取的前缀，这部分没有经过后台通道。运行时生成的纹理和 VSM 仍由各自的生产者提供页。

## 资源校验如何拦住错误帧

[生命周期登记表](../crates/engine-rhi-vulkan/src/validation.rs)和[逐帧清单](../crates/engine-rhi-vulkan/src/validation/frame.rs)在启用后跟随设备。它们回答所有权与使用时序的问题。分配量、碎片、显存分类和驱动预算仍看[内存报告](gpu-memory.md)。

| 阶段 | 核对内容 | 典型错误 |
| --- | --- | --- |
| 创建与绑定 | 分配、缓冲、图像、默认视图、各 mip 视图、采样与存储槽位、TLAS 的 ID 和父子关系 | 资源没有有效的底层分配，旧槽位重复登记 |
| 导入图 | 固定当前 Vulkan 句柄的代次，图像别名范围与实际内存偏移和跨度对照 | 同名句柄已回收复用，临时图像绑定范围与声明不一致 |
| 生成执行计划 | [两条队列的依赖验证](../crates/engine-render-core/src/rdg/validation.rs)逐批传播已完成的生产批次，检查每个活跃系统的前驱 | 列表顺序正确但另一条队列缺了实际等待 |
| 补充隐式引用 | [GPU Scene](../crates/engine-render-core/src/gpu_scene.rs)保守声明着色器经设备地址、几何池、纹理表或加速结构访问的资源 | 图只登记描述表，底层缓冲提前退休 |
| RHI 预检 | 缓冲区间、间接参数、BDA、加速结构构建、附件，以及[图像拷贝范围](../crates/engine-rhi-vulkan/src/validation/images.rs) | 起始字节合法但整个 BC 块越界，引用了刚被替换的资源 |
| 提交与执行 | 所有检查通过才递增图形时间线。将读写点和信号写回整条父链，执行前再次检查保护范围 | 被拒的提交留下永远不会完成的信号，或者槽位在队列读取前失效 |
| 延迟销毁和退出 | 核对最后使用、计划退休和实际释放。运行时及设备持有者释放后调用 `finish` | 先释放父图像、重复退休、仍有活对象 |

例如，一个 8×8 的 BC5 区域需要 4 个 16 B 压缩块。1,024 B 的缓冲从偏移 976 开始只剩 48 B。预检会拒绝这次 64 B 上传，保留当前时间线值，并记录 `ImageCopy` 的错误。边缘 mip 允许最后一个块不足 4×4 个像素，拷贝尺寸仍按整块计算。验证器按当前 RHI 的紧密排列、单层拷贝语义核对格式。引入新格式或带显式行跨度的操作时需同步扩展该处。

### 读一条资源记录

先看 `faults` 和 `errors`。错误列表保留最先发生的 32 条。`live` 包含仍活跃的对象，`recent` 只保留最近销毁的 4,096 条记录。`next_id` 是累计创建的代次数。正常关闭后应看到 `live` 为空、`destroyed == next_id`、`faults == 0`。`checked_references` 统计每次提交触及的不同代次及其父级，不能解释成 draw 数。

用 `id` 和 `parent` 沿槽位 → 视图 → 图像 → 分配查询。`first_write`、`last_read` 和 `last_use` 给出系统、pass、队列、帧号与图形时间线信号。`retire_after` 是允许回收的完成值，`destroyed_at` 是实际销毁时取得的完成值。某个访问字段为空代表清单未记录到该类访问，启动期的同步上传也可能如此。资源表无法枚举着色器任意计算出的地址，间接访问依赖上层补全声明。

检查图像布局、执行屏障和 Vulkan API 约束时仍需 Khronos 验证层。建议单独在测试终端运行，避免基准误带验证开销。

```powershell
$env:VK_INSTANCE_LAYERS = 'VK_LAYER_KHRONOS_validation'
$env:VK_LAYER_VALIDATE_SYNC = '1'
cargo test --locked -p engine-rhi-vulkan -- --test-threads=1
cargo test --locked -p engine-render-core consumer_needs_a_real_cross_queue_path
cargo test --locked -p citadel-studio -- --ignored --test-threads=1 --nocapture
```

[负向用例](../crates/engine-rhi-vulkan/src/validation/tests.rs)刻意制造越界、重复退休和已销毁代次。单测打印的预期错误要与真实场景验证失败区分。回归时同时核对进程退出码、引擎报告以及验证层的 `VUID` 和 `SYNC-HAZARD`。

## 扩展时的边界

新增异步资产类型时，消费端负责定义完整键、代次、状态转换、就绪条件和回退。把读取、校验与解码放进有界通道，保留 `IoReceipt` 到实际发布点。新增 GPU 系统时同时补图访问、隐式资源声明和生命周期负例。排查慢帧先关联同一帧或同一请求，再分析各阶段各自的预算。

目前世界文件、几何页、纹理和光追模板仍有各自的缓存键与版本。`static.rpack` 会检查源网格和影响聚合资格的材质签名。覆盖所有产物的统一依赖清单、跨设备输入回放与校准过的 CPU/GPU 共同时轴仍是后续工作。当前可复现的场景、命令、测量范围和硬件条件见[分区验证](partition-validation.md)。
