# GPU 内存的分配、瞬态别名与诊断

[内存分布](memory-layout.md) · [系统图](system-graphs.md) · [渲染架构](rendering.md) · [流式加载](streaming.md) · [基础设施建设顺序](infrastructure.md)

**先看分配归属，再看驻留与别名节省，最后看驱动预算。** `engine-rhi-vulkan` 统一管理所有物理分配、分类账本与时间线延迟回收；`engine-render-core` 统一做帧末采样、动态 1D 区间瞬态堆装箱与压力监测；几何、纹理、阴影与光追系统各自决定驻留策略。压力状态仅用于诊断告警，不会擅自修改容量、页面安装数、画质或渲染路径。

## 关键显存架构优化一览

当前引擎在三处高占比显存域实现了结构化压缩，均可直接通过 `--gpu-memory-report` 与 `--system-graphs` 观测验证：

| 显存域 | 核心机制 | 源码入口 | 实测收益（Afterlight） |
| --- | --- | --- | --- |
| **RDG 瞬态渲染目标** | **动态 1D 生命周期区间装箱**：按编译后 `RenderSystemGraph` 逻辑读写区间自动计算冲突图，按 `memory_type_bits` 分桶并降序首次适应打包至统一 `TransientMemoryHeap` 池（`RdgDynamicTransientHeap_{i}`），支持插件经 `declare_transient_image` 自由接入 | [rdg/transient.rs](../crates/engine-render-core/src/rdg/transient.rs)、[targets.rs](../crates/engine-render-core/src/gpu_scene/targets.rs) | 节省约 **42 MiB** 瞬态显存（`transient_heap_saved_bytes` 直接可见） |
| **惰性功能资源（VSM）** | `VsmShadowState` 下沉至 `render-shadow` 并存放于 `FeatureStorage`；硬件光追主光阴影激活时永不初始化 `VsmStaticDynamicDepth`、`VsmPhysicalPool`、`ShadowMap_Far` 及阴影队列 | [vsm_state.rs](../crates/render-shadow/src/vsm_state.rs)、[pipeline_registry.rs](../crates/engine-render-core/src/pipeline_registry.rs) | 启用光追主光阴影时直接省约 **118 MiB** 显存 |
| **跨帧槽共享纯 GPU Scratch** | `DynamicFrameBuffers::new_pair` 通过 `SharedGpuScratch` 在 `MAX_FRAMES_IN_FLIGHT = 2` 槽间共享纯 `GpuOnly` 可见性、BVH/簇队列与灯光网格（由 RHI 时间线串行化跨帧 GPU 执行） | [frame_buffers.rs](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) | 避免双份冗余分配，省约 **386 MiB** 显存 |
| **Mega Geometry 共享风动模板** | `SharedWindAsset` + `SharedClusterTemplate` 按 `AssetId` 全局编译一次并跨姿态与双帧槽共享，`[ClusterRange; C] ++ [Attribute; V]` 拓扑复用，槽级 `SharedScratchPool` 与单调容量桶 | [ray_scene/wind.rs](../crates/engine-render-core/src/ray_scene/wind.rs)、[mega.rs](../crates/engine-rhi-vulkan/src/mega.rs) | RT 分配数 **-48.6%**，RT 显存 **-71.5 MiB** |

此外，潮汐港离线烘焙产生 1,109 个 NDAG 根页与 2,004 个流送页（全满约 319.81 MiB），巡游时两个几何页池合计申请 352 MiB（根页按需分组扩充）。卸载页面会将逻辑槽交还流送器，只有销毁缓冲并释放物理分配才会降低 `live_bytes`。

## 如何观测一次运行

在仓库根目录执行以下命令，生成的 CSV、JSON 和离线网页输出到 `target/memory-lab`：

```powershell
cargo build --locked --release -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$out = 'target/memory-lab'
$sceneArgs = @('--scene', 'afterlight', '--npcs', '48', '--width', '1280', '--height', '720')

& $studio @sceneArgs --shadows auto --benchmark 300 --gpu-memory-report "$out/memory.csv"
& $studio @sceneArgs --shadows vsm --benchmark 300 --gpu-memory-report "$out/vsm.csv" --gpu-profile "$out/passes.csv" --gpu-overlap
& $studio @sceneArgs --shadows vsm --system-graphs "$out/graph" --graph-frame 12
```

- **交互检查**：在 Studio 的 `GPU Passes` 面板点击 `Memory` 横条展开 14 类分配数、当前申请量、本地申请量与峰值；`Freeze` 可冻结当前显存与计时快照。
- **批量检查**：`--gpu-memory-report` 每正式渲染帧写一行，单独启用不打开 GPU 时间戳；与 `--gpu-profile` 配合时按 `frame` 列关联，不要按行号关联。测量纯吞吐时请关闭 CSV 与时间戳导出。
- **检查具名块与动态瞬态堆**：打开 `graph/systems.html`，取消节点选择即可查看 `memory.classes` 与 `memory.after_flush.blocks[].chunks[]`（可见 `RdgDynamicTransientHeap_0` 等动态别名堆）。
- **检查预算告警**：附加 `--gpu-budget-mib 1` 可在不模拟真实 OOM 的前提下验证 `Critical` 压力状态；默认 `RenderConfig.gpu_memory_budget_bytes = 0` 关闭自定义阈值。

```powershell
$last = Import-Csv "$out/memory.csv" | Select-Object -Last 1
$last | Select-Object frame, feedback_frame, rhi_sample_frame, heap_sample_frame, pressure, transient_heap_saved_bytes
$last | Select-Object live_bytes, local_bytes, GeometryPool_bytes, geom_resident_bytes, RayTracing_bytes, Shadow_bytes
$graph = Get-Content "$out/graph/render.json" -Raw | ConvertFrom-Json
$graph.memory.after_flush.blocks.chunks | Sort-Object occupied_bytes -Descending |
    Select-Object -First 10 name, offset, occupied_bytes
```

## 数据经过哪些层

```mermaid
flowchart TD
    Feature["渲染模块声明 MemoryClass / TransientImageDesc"] --> Resource["GpuBuffer / GpuImage / TransientTargetPool (1D 区间装箱)"]
    Resource --> Device["VulkanDevice 分配与绑定 (gpu-allocator)"]
    Device --> Ledger["每设备一份原子分类账本 (DeviceMemory)"]
    Resource --> Queue["仍在途资源按时间线进入 DeferredDeletionQueue"]
    Queue --> Drop["RHI 线程解锁后先毁句柄再释放内存"]
    Drop --> Ledger
    Driver["Vulkan 本地堆与 VK_EXT_memory_budget"] --> Monitor["Render Core 帧末采样 (MemoryMonitor)"]
    Ledger --> Monitor
    Pools["驻留页与暂存上传环"] --> Monitor
    Monitor --> Metrics["RenderThreadMetrics"]
    Metrics --> UI["Studio GPU 面板 (TelemetrySnapshot)"]
    Metrics --> CSV["逐帧 CSV 与系统图 JSON"]
    Ledger --> Inventory["按需核对具名分配清单 (allocation_report)"]
    Inventory --> CSV
```

1. [设备初始化](../crates/engine-rhi-vulkan/src/device.rs)创建私有的 [DeviceMemory](../crates/engine-rhi-vulkan/src/memory.rs)（底层封装 `gpu-allocator`），上层模块不直接操作裸分配器。
2. [缓冲](../crates/engine-rhi-vulkan/src/resources.rs)与[图像](../crates/engine-rhi-vulkan/src/resources/images.rs)创建句柄、查询内存需求后，以 `MemoryClass` 与 `engine_rhi::MemoryLocation` 调用 `VulkanDevice::allocate`，按实际 `Allocation::size()` 与 `DEVICE_LOCAL` 属性记账。
3. 动态瞬态图像由 `TransientTargetPool::allocate` 统一创建 `VK_IMAGE_CREATE_ALIAS_BIT` 图像、执行 `pack_transient_intervals` 算出对齐字节偏移，再通过 `TransientImage::at_offset` 与 `TransientImage::bind_vec` 绑定到共享 `TransientMemoryHeap`。整堆只在 `MemoryClass::Transient` 下计一次，最后一个持有图像销毁时自动释放。
4. 跨帧淘汰资源（包括视口缩放退役的 `FeatureStorage` 项、重排退役的旧 `TransientTargetPool`、淘汰的 `RayScene` 网格与 `SharedWindAsset`）通过 `DeferredDeletionQueue::push` 绑定保护时间线值，由 [RHI 线程](../crates/engine-rhi-vulkan/src/rhi_thread.rs) 在 GPU 完成后摘出并在锁外析构。
5. [RenderSystemGraph::record](../crates/engine-render-core/src/systems.rs#L557) 编译完成后调用 [record_memory](../crates/engine-render-core/src/gpu_scene/memory.rs#L18) 零等待读取分类账本与暂存环；驱动预算每 30 帧查询一次（帧号回退时立即刷新）。需要逐块对账时调用 `VulkanDevice::allocation_report()`。

## 四种字节读数

| 观测范围 | 接口或字段 | 读法 |
| --- | --- | --- |
| 资源要求 | `live_bytes`、`local_bytes` | 所有存活分配的大小及其中具 `DEVICE_LOCAL` 属性的子集 |
| 已占用子块 | `after_flush.occupied_bytes` | 同一时点的 `live_bytes + padding_bytes`，包含相邻分配间的对齐填充空隙 |
| 分配器整块 | `block_capacity_bytes` | `occupied_bytes + unused_block_bytes`，覆盖全部内存类型；空隙受类型、连续性与对齐限制 |
| 驱动本地堆 | `driver_usage_bytes`、`driver_budget_bytes`、`heap_bytes` | 驱动估算的进程本地堆用量、当前预算与物理堆大小，包含交换链与驱动内部开销 |

按 `1 MiB = 1,048,576 B` 换算。对齐填充示例验证见[真实分配测试](../crates/engine-rhi-vulkan/src/memory/tests.rs)；具名块范围与重叠校验见 [inventory.rs](../crates/engine-rhi-vulkan/src/memory/inventory.rs)。

## 按 `MemoryClass` 用途查找资源

| `MemoryClass` | 典型资源 | 对应入口 |
| --- | --- | --- |
| `Scene` | 实例表、网格表、材质表、装配变换表 | [GPU 场景](../crates/engine-render-core/src/gpu_scene.rs) |
| `Geometry` | 传统顶点/索引/骨骼流，按资产保存的 NDAG 元数据 | [几何注册](../crates/engine-render-core/src/geometry_streaming.rs) |
| `GeometryPool` | 64 KiB 根页与 128 KiB 流送页缓冲池 | [几何页池](../crates/engine-render-core/src/geometry_streaming.rs) |
| `Texture` | 材质纹理、STBN/光照 LUT、虚拟纹理描述符 | [纹理资源](../crates/engine-render-core/src/virtual_texture.rs) |
| `TexturePool` | 虚拟纹理物理图集与页表 | [纹理页池](../crates/engine-render-core/src/virtual_texture.rs) |
| `Shadow` | 惰性 `VsmShadowState`（VSM 深度、采样图集、远阴影图、砖块与页元数据；光追主光阴影开启时不分配） | [vsm_state.rs](../crates/render-shadow/src/vsm_state.rs) 与 [frame_buffers.rs](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) |
| `Visibility` | `VisBuffer64`、`HiZPyramidBuf`、跨槽共享 `SharedGpuScratch` 簇/体素工作队列 | [targets.rs](../crates/engine-render-core/src/gpu_scene/targets.rs) 与 [frame_buffers.rs](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) |
| `Frame` | 帧槽相机、蒙皮矩阵、灯表、材质分桶元数据、反馈写入 | [帧槽缓冲](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) |
| `Target` | 常驻 `GBuf_Normal`、`Depth_ReverseZ`、`MotionVectors`、`TaaHistory` 与天空/引导目标 | [渲染目标](../crates/engine-render-core/src/gpu_scene/targets.rs) |
| `Transient` | 动态 1D 区间装箱的 `RdgDynamicTransientHeap_{i}` 物理共享堆 | [rdg/transient.rs](../crates/engine-render-core/src/rdg/transient.rs) 与 [images.rs](../crates/engine-rhi-vulkan/src/resources/images.rs) |
| `RayTracing` | 静态/蒙皮簇、`SharedWindAsset` 共享风动模板、`SharedScratchPool`、TLAS/BLAS 与构建控制缓冲 | [ray_scene.rs](../crates/engine-render-core/src/ray_scene.rs)、[wind.rs](../crates/engine-render-core/src/ray_scene/wind.rs)、[mega.rs](../crates/engine-rhi-vulkan/src/mega.rs) |
| `Compute` | 计算阶段按名称复用的缓冲与 `FeatureStorage` 扩展工作缓冲 | [context.rs](../crates/engine-render-core/src/context.rs) 与 [pipeline_registry.rs](../crates/engine-render-core/src/pipeline_registry.rs) |
| `Upload` | `StagingRingBuffer` 持久映射传输环与临时上传缓冲 | [resources.rs](../crates/engine-rhi-vulkan/src/resources.rs) |
| `Readback` | GPU 反馈镜像、RGBA8 静帧、可见性诊断与查询读回缓冲 | [output.rs](../crates/engine-render-core/src/systems/output.rs) |

一个物理分配只归属唯一用途，不按使用它的 Pass 重复累加。

## 帧号和计数口径

| CSV 或 `render.json` 字段 | 语义与采样时点 |
| --- | --- |
| `frame` | 渲染结果与显存快照的生产帧号，可与 `--gpu-profile` 按此列关联 |
| `feedback_frame` | 当前读回槽的生产帧号（双槽稳态下通常为 `frame - 2`），反映 `vsm_admitted` 等 GPU 反馈归属 |
| `rhi_sample_frame` | 读取 `RhiStats` 时最近完成 CPU 提交处理的帧号，不代表 GPU 已执行完毕 |
| `heap_sample_frame` | 最近一次查询物理堆/驱动预算的帧号（第 1、31、61… 帧） |
| `*_bytes`、`*_local_bytes`、`*_peak_bytes`、`*_allocations` | 14 类用途的当前量、本地子集、独立峰值与当前分配数（各类峰值出现时刻不同，不可直接相加） |
| `allocated_bytes_total`、`allocations_total` | 自设备初始化以来的累计申请字节与次数，相邻样本求差可定位高频反复申请/释放抖动 |
| `allocation_failures`、`release_failures` | 分配器累计错误计数 |
| `deletions_pending`、`deletions_drained_total` | 延迟回收队列当前待摘出条目数与累计已摘出条目数 |
| `staging_used_bytes`、`staging_capacity_bytes` | 暂存环当前已占字节（含未退役租约与对齐/回绕空隙）与总容量 |
| `geom_resident_bytes`、`geom_roots`、`geom_pages`、`svt_tiles` | 逻辑驻留统计，对照各自池容量，不可与 `live_bytes` 叠加 |
| `transient_heap_saved_bytes` | 动态 1D 区间瞬态堆别名相对全独立分配节省的字节数（账本已按共享堆实际体积记账） |

## 压力判断

当 `VK_EXT_memory_budget` 可用且所有本地堆返回有效预算时，按驱动用量/预算比值评估；缺扩展时回退为 `local_bytes / heap_bytes`。若设置了 `--gpu-budget-mib`，取两者中较高压力等级：

| 当前状态 | 上升条件 | 下降条件 |
| --- | --- | --- |
| `Normal` | `>= 90%` 进入 `High`，`>= 97%` 直接进入 `Critical` | 保持 |
| `High` | `>= 97%` 进入 `Critical` | `< 85%` 回到 `Normal` |
| `Critical` | 保持 | `< 92%` 降为 `High`，`< 85%` 直接回到 `Normal` |

## 接入新的资源与瞬态图像

`engine-rhi-vulkan` 已隐藏 `ash::vk`，统一使用后端无关的 `engine-rhi` 标志（已由 `engine-rhi-vulkan` re-export）：

```rust
use engine_rhi_vulkan::{BufferUsage, GpuBuffer, MemoryClass, MemoryLocation, VulkanDevice};
use std::sync::Arc;

fn create_work_buffer(device: &Arc<VulkanDevice>, bytes: u64) -> anyhow::Result<GpuBuffer> {
    GpuBuffer::new(
        Arc::clone(device),
        MemoryClass::Compute,
        "ExampleWork",
        bytes,
        BufferUsage::STORAGE_BUFFER,
        MemoryLocation::GpuOnly,
    )
}
```

- **持久或分辨率相关功能资源**：优先放入 `env.gpu_scene.features`（[FeatureStorage](../crates/engine-render-core/src/pipeline_registry.rs#L156)），`get_or_init` 跨视口常驻，`get_or_init_extent` 在视口缩放时自动经 `DeferredDeletionQueue` 安全退役。
- **新增 RDG 瞬态图像**：在 `RenderSystemGraph` 构建阶段调用 `graph.declare_transient_image(TransientImageDesc::color_2d(...))`，底层自动经 `pack_transient_intervals`、`TransientImage::at_offset` 与 `TransientImage::bind_vec` 打包进 `RdgDynamicTransientHeap_{i}` 并自动生成同步屏障；不要手动管理固定别名堆或裸图像绑定。
- **维护用途分类与报告**：若新增 `MemoryClass` 变体，需同步更新 `ALL` 顺序、单测以及 Studio 的 [memory_report.rs](../apps/citadel-studio/src/memory_report.rs)。
- **避免逐帧扫描清单**：`allocation_report()` 仅在诊断清空或导出系统图时调用，不在稳态渲染循环中逐帧调用。

## 回归与验证命令

```powershell
# 1. 验证共享堆单次记账、分配失败、延迟销毁、对齐空隙与预算告警
cargo test --locked -p engine-rhi-vulkan memory:: -- --test-threads=1
# 2. 验证动态 1D 区间瞬态堆装箱、外部输出保护与多内存类型分桶
cargo test --locked -p engine-render-core rdg::transient
# 3. 验证 Studio 显存遥测端到端追踪（需 GPU）
cargo test --locked -p citadel-studio memory_telemetry_tracks -- --ignored --test-threads=1
```
