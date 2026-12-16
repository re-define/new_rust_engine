# GPU 内存的分配、计量与诊断

[内存分布](memory-layout.md) · [系统图](system-graphs.md) · [流式加载](streaming.md) · [基础设施建设顺序](infrastructure.md)

潮汐港烘焙出 1,109 个根页和 2,004 个流送页，全部占槽时约 319.81 MiB。巡游时两个池合计申请 352 MiB，根页按需分组扩充。卸载一页会把槽交还给流送器，只有销毁缓冲并释放分配才会改变这一项的申请量。即使分配归零，分配器仍可能留下可供下次申请的内存块。

**先看分配归属，再看驻留，最后看驱动。** RHI 统一分配、所有权、分类和回收记录。Render Core 统一采样和压力判断。几何、纹理和阴影系统各自决定要保留哪些内容。压力状态只用于诊断，不调整容量、页面安装数、缓存寿命、画质或渲染路径。

## 如何看一次运行

在仓库根目录的 PowerShell 中运行以下命令。生成的 CSV、JSON 和离线网页都放在 `target` 下。

```powershell
cargo build --locked --release -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$out = 'target/memory-lab'
$sceneArgs = @('--scene', 'afterlight', '--npcs', '48', '--width', '1280', '--height', '720')

& $studio @sceneArgs --shadows auto --benchmark 300 --gpu-memory-report "$out/memory.csv"
& $studio @sceneArgs --shadows vsm --benchmark 300 --gpu-memory-report "$out/vsm.csv" --gpu-profile "$out/passes.csv" --gpu-overlap
& $studio @sceneArgs --shadows vsm --system-graphs "$out/graph" --graph-frame 12
```

- **交互检查**。在 Studio 的 `GPU Passes` 页点击 `Memory` 横条，展开每类的分配数、当前申请量、本地申请量和峰值。`Freeze` 固定当前看到的显存与计时快照。两者各有帧号，GPU 时间戳可能晚到。
- **批量检查**。`--benchmark` 在最后打印摘要。`--gpu-memory-report` 每个正式渲染帧写一行，单独使用时不会开启 GPU 时间戳。`--gpu-profile` 按命令写多行，两份报告使用不同文件名。按 `frame` 关联，不能按行号关联。记录报告和启用时间戳都有开销，测吞吐时另跑一轮关闭导出的基准。
- **检查具体资源**。打开 `graph/systems.html`，在“渲染 ECS”或“GPU 系统”页取消节点选择，展开右侧用途表和 GPU 完成后的内存块。`render.json` 的 `memory.classes` 是录帧时的分类，`memory.after_flush.blocks[].chunks[]` 按块内偏移列出名称、偏移和含填充大小。前后两份快照之间可能已经释放了资源。
- **检查预算告警**。在基准命令中加 `--gpu-budget-mib 1`，可以在正常场景下验证 `Critical`。该参数只设定观测阈值，不能模拟真实分配失败。命令行显式值须为正整数。省略时，`RenderConfig.gpu_memory_budget_bytes` 默认为 0，关闭自定义阈值。

```powershell
$last = Import-Csv "$out/memory.csv" | Select-Object -Last 1
$last | Select-Object frame, feedback_frame, rhi_sample_frame, heap_sample_frame, pressure
$last | Select-Object live_bytes, local_bytes, GeometryPool_bytes, geom_resident_bytes
$graph = Get-Content "$out/graph/render.json" -Raw | ConvertFrom-Json
$graph.memory.after_flush.blocks.chunks | Sort-Object occupied_bytes -Descending |
    Select-Object -First 10 name, offset, occupied_bytes
```

## 数据经过哪些层

```mermaid
flowchart TD
    Feature[渲染模块声明 MemoryClass] --> Resource[Buffer / Image / 瞬时图像组]
    Resource --> Device[VulkanDevice 分配与绑定]
    Device --> Ledger[每个设备一份分类账本]
    Resource --> Queue[仍在使用的资源按时间线延迟销毁]
    Queue --> Drop[先销毁句柄，再释放内存]
    Drop --> Ledger
    Driver[Vulkan 本地堆与驱动预算] --> Monitor[Render Core 帧末采样]
    Ledger --> Monitor
    Pools[驻留页与上传环] --> Monitor
    Monitor --> Metrics[RenderThreadMetrics]
    Metrics --> UI[Studio GPU 面板]
    Metrics --> CSV[逐帧 CSV 与系统图]
    Ledger --> Inventory[按需核对内存块和具名分配]
    Inventory --> CSV
```

1. [设备初始化](../crates/engine-rhi-vulkan/src/device.rs)创建一个私有的 [DeviceMemory](../crates/engine-rhi-vulkan/src/memory.rs)。底层继续使用 `gpu-allocator`。外层模块不持有可写分配器，也不需要依赖其分配接口。
2. [缓冲](../crates/engine-rhi-vulkan/src/resources.rs)和[图像](../crates/engine-rhi-vulkan/src/resources/images.rs)先创建 Vulkan 句柄、查询内存要求，随后用 `VulkanDevice::allocate` 获取拥有所有权的分配。`MemoryLocation` 表示希望放在哪里，`MemoryClass` 表示为什么分配。设备按实际的 `Allocation::size()` 和 `DEVICE_LOCAL` 属性记账。带映射的上传缓冲也可能落在设备本地内存。
3. 申请成功才记入存量。绑定或创建视图失败时，已创建的句柄和内存沿相同的析构顺序释放。共享图像通过 `TransientImage::bind` 在一个兼容堆上绑定。多个图像可别名，也可按 `after` 排到不重叠的范围。整堆只计一次，最后一个持有者释放它。
4. 已经进入 GPU 工作的对象仍由调用者负责选择安全的销毁时点。跨帧释放通过 `DeferredDeletionQueue::push` 传入保护它的时间线值。[RHI 线程](../crates/engine-rhi-vulkan/src/rhi_thread.rs)摘下已完成的记录，退出队列锁后执行析构。回收记录可以包含一组资源。只有分配器真正释放成功，账本才扣减字节。
5. [渲染图](../crates/engine-render-core/src/systems.rs)编译成功后，[帧末监测](../crates/engine-render-core/src/gpu_scene/memory.rs)读取账本、回收记录和暂存环。常规读取复制固定大小计数器并遍历现有块计算容量，不扫描分配清单，不增加 GPU 等待。驱动堆查询在首次记录及以后每 30 次记录执行一次，帧号倒退时重新采样。
6. [渲染线程](../crates/engine-runtime/src/render_thread.rs)把显存快照和流送统计一起交给调用者。采样不改 GPU 命令。需要遍历全部对象时调用 `allocation_report()`。指定显存 CSV 的基准在计时结束、GPU 清空后核对一次，系统图导出也会生成这份清单。

## 四种字节读数

| 观测范围 | 接口或字段 | 读法 |
| --- | --- | --- |
| 资源要求 | `live_bytes`、`local_bytes` | 所有存活分配的大小，以及其中具有设备本地属性的部分。包含 Vulkan 对资源本身的尺寸要求 |
| 已占用子块 | `after_flush.occupied_bytes` | 在同一时点的 `live_bytes + padding_bytes`。这里计入相邻分配之间由分配器归入子块的对齐空隙 |
| 分配器整块 | `block_capacity_bytes` | 同一时点的已占用子块加 `unused_block_bytes`，覆盖所有内存类型。块内空闲受类型、连续空间和对齐限制 |
| 驱动本地堆 | `driver_usage_bytes`、`driver_budget_bytes`、`heap_bytes` | 驱动给本进程估算的本地堆用量、当前预算和物理堆大小。可能包含交换链、驱动内部开销和分配器整块，与前三行重叠 |

按 `1 MiB = 1,048,576 B` 换算。第一次分配 7 B，第二次也分配 7 B，但第二次要求 4096 B 对齐。若两次连续放入一个空块，资源合计 14 B，填充 4089 B，已占用 4103 B。这个例子有[真实分配测试](../crates/engine-rhi-vulkan/src/memory/tests.rs)。块内空隙不能从 `block_capacity_bytes - live_bytes` 直接推断为可复用空间。

`VulkanDevice::allocation_report()` 在同一个分配器锁内取出两份数据，退出锁后校验分类字节、设备本地字节、分配数量、总容量和大小关系。[具名清单](../crates/engine-rhi-vulkan/src/memory/inventory.rs)还会检查块内范围、重叠和遗漏。释放过程中不会取到半份更新。延迟回收队列、驱动和 GPU 反馈各有自己的采样时点，整份遥测不提供跨线程原子快照。

## 按用途查找资源

| `MemoryClass` | 典型资源 | 对应入口 |
| --- | --- | --- |
| `Scene` | 实例、网格和材质表，装配变换 | [GPU 场景](../crates/engine-render-core/src/gpu_scene.rs) |
| `Geometry` | 常规顶点、索引、骨骼流，按资产保存的 NDAG 元数据 | [几何注册](../crates/engine-render-core/src/geometry_streaming.rs) |
| `GeometryPool` | 根页和流送页缓冲 | [几何页池](../crates/engine-render-core/src/geometry_streaming.rs) |
| `Texture` | 材质纹理、光照 LUT、虚拟纹理描述 | [纹理资源](../crates/engine-render-core/src/virtual_texture.rs) |
| `TexturePool` | 虚拟纹理物理图集和页表 | [纹理页池](../crates/engine-render-core/src/virtual_texture.rs) |
| `Shadow` | VSM 深度、采样图集、远阴影、体素砖队列和页元数据。三角形队列复用两块遍历节点内存，统计时只计一次 | [投影数据](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) |
| `Visibility` | 可见性缓冲、Hi-Z、簇和体素工作队列 | [剔除工作区](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) |
| `Frame` | 帧槽相机、蒙皮矩阵、灯表、材质分桶、反馈写入 | [帧槽](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) |
| `Target` | 常驻 GBuffer、深度、运动向量、历史和天空目标 | [渲染目标](../crates/engine-render-core/src/gpu_scene/targets.rs) |
| `Transient` | 多张图像共享的物理堆 | [瞬时图像](../crates/engine-rhi-vulkan/src/resources/images.rs) |
| `RayTracing` | 光追簇、加速结构、实例和构建工作区 | [光追场景](../crates/engine-render-core/src/ray_scene.rs)与 [MegaGeometry](../crates/engine-rhi-vulkan/src/mega.rs) |
| `Compute` | 多个计算阶段按名字复用的缓冲 | [RenderContext](../crates/engine-render-core/src/context.rs) |
| `Upload` | 传输环和临时上传缓冲 | [暂存环](../crates/engine-rhi-vulkan/src/resources.rs) |
| `Readback` | GPU 反馈镜像、颜色、可见性和查询读回 | [输出系统](../crates/engine-render-core/src/systems/output.rs) |

一个物理分配只有一个用途。共享阴影遮罩随整个堆归入 `Transient`，从光追读取到 CPU 的检测结果归入 `Readback`。条目不会按使用它的 Pass 重复累计。`RayTracing` 统计使用 RHI 分配的支撑缓冲，驱动自行管理的数据没有逐项归因。

## 帧号和计数口径

假设正式帧从 11 开始，游戏线程正在准备第 12 帧。异步路径拿到的最近渲染结果通常来自第 11 帧。该结果中的 GPU 反馈来自上次写入同一帧槽的包。驱动预算的采样间隔更长。

| CSV 或 `render.json` 字段 | 谁在什么时候写入 |
| --- | --- |
| `frame` | 渲染结果与显存快照的生产帧。在同一次基准中可与 GPU Pass CSV 按此列关联 |
| `feedback_frame` | 当前读回槽的生产帧。连续两槽运行中往往为第 9 帧，取自实际槽记录。`vsm_admitted` 等反馈计数反映该帧。首次没有回读时导出 0 |
| `rhi_sample_frame` | 读取 `RhiStats` 时最近完成 CPU 提交处理的包。异步情况下可能是第 10 或第 9 帧。该字段不代表 GPU 已执行完成 |
| `heap_sample_frame` | 最近一次查询物理堆的帧号。连续从第 1 帧开始时，依次为 1、31、61 等 |
| `*_bytes`、`*_local_bytes`、`*_peak_bytes`、`*_allocations` | 各用途当前要求、本地子集、独立高水位和当前数量。每类峰值可能在不同时间出现，不应相加 |
| `allocated_bytes_total`、`allocations_total` | 自设备创建以来申请成功的累计字节和次数。相邻样本相减，可定位当前量平稳但不停申请释放的情况 |
| `allocation_failures`、`release_failures` | 分配器的累计申请、归还错误。句柄创建、绑定或视图创建错误通过原始调用的 `Result` 返回 |
| `deletions_pending`、`deletions_drained_total` | 尚在排队的记录数和累计摘出的记录数。单个记录可能拥有多个缓冲。析构在队列解锁后执行 |
| `staging_used_bytes`、`staging_capacity_bytes` | 暂存环当前占用和上限。占用包含未退役副本与对齐、回绕空隙，不等同于当帧上传流量 |
| `geom_resident_bytes`、`geom_roots`、`geom_pages`、`svt_tiles` | 当前几何槽、纹理槽的逻辑驻留，单独对照各自容量。不能再加到分配量中 |
| `transient_heap_saved_bytes` | 如果所有瞬时图像独立放置，相对实际共享堆多出来的容量。账本已经按共享堆实计 |

[基准程序](../apps/citadel-studio/src/benchmark.rs)先运行 10 帧预热。异步循环第一次返回的旧结果跳过，最后一次通过 `flush_gpu()` 后的 `latest_metrics()` 补齐。正式帧数为 1 时也要写出一行。峰值和累计量保留设备初始化与预热阶段的历史。`RhiStats` 是最近一次发布的样本，查看 GPU 命令耗时请读取按帧匹配的时间戳报告。RHI 的 CPU 提交用时和 GPU 执行时长含义不同。

## 压力判断

`VK_EXT_memory_budget` 可用且每个本地堆都返回有效预算时，比较各本地堆的用量之和与预算之和。缺少扩展或报告不完整时，驱动两列为 0，改用设备本地申请量与本地物理堆总量的比值。可选的本地目标始终只与本地申请量比较。两项指标取压力较高者，分母为 0 的指标跳过。

| 当前状态 | 上升条件 | 下降条件 |
| --- | --- | --- |
| `Normal` | 达到 90% 进入 `High`，达到 97% 直接进入 `Critical` | 保持 |
| `High` | 达到 97% 进入 `Critical` | 低于 85% 回到 `Normal` |
| `Critical` | 保持 | 低于 92% 降为 `High`，低于 85% 直接回到 `Normal` |

这些阈值是监测默认值。一个独立小堆可能先耗尽，聚合比例无法保证下一次申请成功。驱动预算随其他进程和系统调度变化，缺扩展时的物理容量也不能当作承诺额度。判断故障时要结合具体申请错误和时间线。

## 接入新的资源

```rust
use engine_rhi_vulkan::{GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice, vk};
use std::sync::Arc;

fn create_work_buffer(device: &Arc<VulkanDevice>, bytes: u64) -> anyhow::Result<GpuBuffer> {
    GpuBuffer::new(
        Arc::clone(device),
        MemoryClass::Compute,
        "ExampleWork",
        bytes,
        vk::BufferUsageFlags::STORAGE_BUFFER,
        MemoryLocation::GpuOnly,
    )
}
```

- `GpuBuffer::new` 和 `GpuImage::new_2d` 在设备参数后接收必填的 `MemoryClass`。调用者从 RHI 导入 `MemoryLocation`。现有的渲染代码已经迁移。
- 普通图像和瞬时堆共用绑定与错误清理流程。自行拼接裸图像和内存的旧入口已收回。用 `TransientImage::color_2d`、`after` 和 `bind` 描述共享关系。`memory_class()` 和 `transient_heap()` 提供只读查询。
- 新增用途时维护 `MemoryClass` 与 `ALL` 的顺序。补充分配和释放测试。Studio 的[表格与报告](../apps/citadel-studio/src/memory_report.rs)遍历同一组用途。流送器继续单独上报槽数和有效负载。
- 不要在每帧调用 `allocation_report()`。要临时核对一个帧包是否还占用旧资源，可以在提交后、清空前后各取一次报告，再对照时间线和 `deletions_pending`。基准里的完整清单仅在启用显存导出时检查。

## 早期 GPU 账本验证记录

以下为更换场景和扩大几何、纹理与照明容量前的记录。原场景可从 `15b50f0` 读取。当前配置参考 [Afterlight](afterlight.md) 和[各池布局](memory-layout.md#gpu-大块预算)。

在 Windows 的 GeForce RTX 5070 上使用 1280×720、同一套资产与两帧槽。下面是开启 Vulkan 同步验证的 Release 单次运行。Highpass 正式采集 90 帧，Greenreach 60 帧。预热 10 帧。单位是 MiB，驱动预算均为 11,175 MiB，物理本地堆为 11,943 MiB。

| 场景与路径 | 正式末帧 | 所有申请 | 其中本地 | 整块预留 | 分配数 | 驱动读数与采样帧 |
| --- | ---: | ---: | ---: | ---: | ---: | --- |
| Highpass，240 NPC，自动选中 MegaGeometry | 100 | 1,800.99 | 1,797.35 | 2,112 | 240 | 2,172.77，帧 91 |
| Highpass，240 NPC，VSM | 100 | 1,403.38 | 1,399.74 | 1,728 | 211 | 1,705.15，帧 91 |
| Greenreach，384 NPC，VSM | 70 | 1,408.65 | 1,405.01 | 1,728 | 309 | 1,705.15，帧 61 |

Highpass 自动路径的 `RayTracing` 为 397.61 MiB。两条 Highpass 路径都保留约 130.36 MiB 的 `Shadow` 资源。主视图的可见性工作区约 660.96 MiB，几何页池 288 MiB。这些数字用于定位当时的分配归属。自动路径没有因为本次接入移除 VSM，VSM 也没有因为测试设置 1 MiB 诊断阈值缩小池。

以自动路径结束后的具名清单核账，资源要求为 1,888,479,328 B，加 3,472 B 填充，得到 1,888,482,800 B 的子块占用。再加 326,109,712 B 的块内未用空间，正好是 2,214,592,512 B，即 2,112 MiB。与驱动读数仍有差异，且驱动列早于清单 9 个渲染帧。

另用只读探针抽查设备初始化、空场景、销毁与三条场景路径，共 21 个采样点。与改动前逐点比较，活跃分配数、块容量、含对齐占用的 MiB 读数及抽查的 1 MiB 以上分配清单一致。几何驻留页数一致，预热第 10 帧的纹理驻留曾相差 1 至 2 个瓦片，重复采集中旧版自身也有波动。第 40、80、120、130 帧的采样收敛。空场景销毁后，活跃分配归零，分配器仍保留 384 MiB 的块。

### 吞吐与图像

以改动前的 `b9d972fa3` 为基线。同机、同资产、同分辨率，关闭 CSV、GPU 时间戳和验证层，每个组合交替运行新旧版本各 6 次，每次 600 个正式帧。表内为每个版本的 Wall Throughput 中位数，变化由两列中位数计算。

| 场景 | 基线 FPS | 接入后 FPS | 变化 |
| --- | ---: | ---: | ---: |
| Highpass，240 NPC，自动 | 327.35 | 323.50 | −1.18% |
| Highpass，240 NPC，VSM | 223.15 | 222.55 | −0.27% |
| Greenreach，384 NPC，VSM | 167.35 | 165.70 | −0.99% |

这轮中位数均略有下降。以 Highpass 自动路径为例，旧版跨轮为 317.0 至 333.7 FPS，新版为 302.2 至 333.0 FPS。单机的时间分布有重叠，不能将差异全部归因于账本。对照时使用墙钟吞吐，旧版部分渲染均值采样区间包含最后一个预热回复，和新版不同。

对 Highpass 的自动和 VSM 各运行 `--flicker-audit`，每个版本 4 次。取每次 5 个镜头各自的第 8、9 帧，排除诊断热图。每对运行取 10 张图的 RGB 平均绝对差，通道取值 0 至 255。自动路径跨版本 16 对的中位数为 0.0172，同版本旧版 6 对为 0.0168。VSM 分别为 0.0107 与 0.0322。跨版本最大值分别约 0.0204、0.0567，略高于旧版重复最大值 0.0191、0.0553。结果支持差异量级很小，不能承诺逐像素一致。

### 如何复查

- 运行 `cargo test --locked -p engine-rhi-vulkan memory:: -- --test-threads=1`，验证共享堆只计一次、分配失败、延迟销毁、对齐空隙和不完整预算报告。
- 运行 `cargo test --locked -p citadel-studio memory_telemetry_tracks -- --ignored --test-threads=1`，验证可见性回读缓冲的增减、分类峰值、帧号、采样间隔和极小诊断阈值。
- 按[验证层步骤](../CONTRIBUTING.md)运行场景测试。本次额外检查 16×16、641×359、单帧、受限阴影任务和两条正常阴影路径。7 组 CSV 共 319 帧，14 类字节和数量都可相加还原总量。同步采集命令时间戳的 4 组共 198 帧，正式帧集合一致。
- 把 `--shadow-job-limit 1024` 与 `--gpu-budget-mib 1` 分开测。前者改变真实阴影任务上限，会触发重试和过载保护。后者只验证观测路径。没有在其他 GPU 或真正的显存耗尽环境做实机验证。
