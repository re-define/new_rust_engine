# 渲染、流送与 GPU 分析

[首页](../README.md) · [模块索引](modules.md) · [验证命令](../CONTRIBUTING.md)

## 一帧如何到达 GPU

1. [快照提取](../crates/engine-render-core/src/snapshot.rs) 从世界提取相机、实例、光源、蒙皮矩阵与选择状态。`ExtractionCache` 复用未变块的结果。检查实体变换、资源版本、块复用和相机相对坐标时，应同时检查缓存失效条件。
2. [渲染线程](../crates/engine-runtime/src/render_thread.rs) 等待即将复用的帧槽，处理已完成的反馈，更新 GPU 场景并构建渲染图。交互和基准允许上一帧异步返回，视频与闪烁检查等待当前帧像素。
3. [模块管线](../crates/engine-render-core/src/modules.rs) 建立几何可见性、材质、阴影、光照、降噪、天空与后处理工作。主几何通道写入可见性缓冲，构建 Hi-Z 后再检查先前被遮挡的对象。恢复阶段保留先前深度，随后更新下一帧使用的 Hi-Z。
4. [RDG](../crates/engine-render-core/src/rdg.rs) 根据图像、mip 和缓冲访问生成同步与队列依赖。可并行的光照预计算可以与阴影并发。实际队列受设备队列族和调度结果影响。
5. [RHI](../crates/engine-rhi-vulkan/src/rhi_thread.rs) 处理上传、主命令录制、队列提交与呈现。每个队列的每个帧槽按需分配独立批次资源，等待时间线后再复用。次级命令由独立工作线程录制，失败会传回整帧。

当前间接参数表支持最多 8 层 BVH，节点级遮挡只在恢复队列能遍历到底的层级启用。若导入数据超出层数，构图会报错。扩容时需要同时更新 [间接参数布局](../crates/engine-render-core/src/snapshot.rs)、着色器中的字偏移和 Pass 名称，并验证各段不重叠。

## 三类页分别跟踪什么

| 数据 | 请求和回退 | 预算 |
| --- | --- | --- |
| [几何 DAG](../crates/engine-render-core/src/geometry_streaming.rs) | 主视图和阴影视图共享几何页池。根页固定驻留，细节页先满足父级依赖，再发布映射和修补信息。 | 默认每帧安装 24 个流送页，其中纯阴影来源最多 6 个。 |
| [虚拟纹理](../crates/engine-render-core/src/virtual_texture.rs) | 从 GPU 反馈解码纹理、层级与瓦片，分格式存入物理图集。缺失细节时向父级查找。 | 默认每帧 64 个纹理上传，运行时纹理另有 8 个的限制。 |
| [虚拟阴影](../crates/render-shadow/src/lib.rs) | GPU 按光空间标记、分配和失效深度页。近景覆盖多个裁剪层，远景使用单独的阴影路径。深度更新和投影几何的细化分别调度。 | 默认每帧更新上限 160 页，还受池容量限制。投影任务按近远景与三角形、体素分别计数。 |

几何和纹理共用 [PageBudgets、反馈解析和 LRU](../crates/engine-render-core/src/paging.rs)。GPU 反馈表有 4096 个请求槽。淘汰要考虑时间线和各自的依赖。阴影深度页由 GPU 管理，没有磁盘几何页号。增加纹理上传预算不会增加阴影绘制队列容量。

阴影裁剪生成四类间接任务。触发上限时尝试使用较粗的根层重新裁剪。基准中的 `overflow_frames` 统计触发重试的帧，`dropped` 反映剩余丢弃。两者需要分别检查。`ShadowRetryRootCut` 是间接命令，出现在采样表中本身不能证明发生了溢出。

## 查看某个 Pass 跑在哪个队列

打开 Studio 的 **GPU Passes**，选队列并用 **Freeze** 固定样本，用 **Show order** 回到执行顺序，**Resume** 继续刷新。批量分析在仓库根目录执行以下命令。

```powershell
$studio = '.\target\release\citadel-studio.exe'
New-Item -ItemType Directory -Force -Path target/measurements
& $studio --scene kovir --benchmark 360 --gpu-profile target/measurements/isolated.csv
& $studio --scene kovir --benchmark 360 --gpu-profile target/measurements/overlap.csv --gpu-overlap
& $studio --scene kovir --benchmark 360
Import-Csv target/measurements/isolated.csv |
    Where-Object { $_.pass -eq 'ShadowCullClipmapsAndHorizon' } |
    Select-Object -First 5 frame,queue,family,queue_index,batch,wait_batches,gpu_ms
```

[基准程序](../apps/citadel-studio/src/benchmark.rs) 先预热 10 帧，排空后开始记录。控制台报告均值、P95、最大值及有效样本数量。完整的逐帧数据由 [gpu_report](../apps/citadel-studio/src/gpu_report.rs) 写入 CSV。

| 字段 | 读法 |
| --- | --- |
| `queue`、`family`、`queue_index` | 实际执行队列、队列族及族内编号。Compute Dispatch 可在 Graphics 上运行。 |
| `batch`、`wait_batches` | 当前提交批次和等待的前置批次。DMA 代表上传工作。 |
| `kind`、`pass`、`occurrence`、`pass_index` | 工作类型、名称、同名序号及顺序。比较样本时要区分同名项。 |
| `queue_start_ms`、`gpu_ms` | 队列内相对起点与区间耗时。区间包含同步成本。各队列时间轴独立，重叠区间不能相加当作整帧时长。 |
| `timestamp_valid_bits`、`mode` | 该队列时间戳的有效位宽与测量模式。无效采样不能按零耗时处理。 |

[计时器](../crates/engine-rhi-vulkan/src/profiler.rs) 在批次开始和工作完成处写入时间戳。默认 `Isolated` 在测量边界插入写到读的全命令阶段屏障，便于把成本归给生产者，也会改变重叠。`Overlap` 保留正常调度，耗时可能落在后续等待者上。评估最终吞吐应再跑一遍关闭采样的相同路线。

## 定位闪烁

- 先固定场景、镜头、尺寸、人数和光照，运行 `--flicker-audit <目录>`。查看 `frame8_*`、`frame9_*` 和 `heatmap_*`。连续两次亮度变化方向相反时，取两次变化绝对值的较小值，再对每个像素取时间峰值。输出统计超过 8/255 和 22/255 的比例。风动、角色运动、光照变化与 TAA 也会贡献这些像素。
- 整块内容变化时查分区驻留和异步提交积压。只有轮廓跳变时查几何请求、父页依赖、Hi-Z 恢复和遮挡结果。表面细节变化时查纹理页反馈冲突和 mip 偏置。
- 仅投影异常时，联合检查阴影任务重试、丢弃、VSM 请求与脏页更新。缩小 `--shadow-job-limit` 可触发压力路径，测完恢复默认值。
