# 渲染、流送与 GPU 分析

[首页](../README.md) · [模块索引](modules.md) · [验证命令](../CONTRIBUTING.md)

## 一帧如何到达 GPU

1. [快照提取](../crates/engine-render-core/src/snapshot/extract.rs) 从世界提取相机、实例、光源、蒙皮矩阵与选择状态。`ExtractionCache` 的 `RenderWorld` 根据 ECS 变更游标和空间块版本维护静态页。快照持有只读页引用，渲染端按相机或场景原点换算坐标。可查阅[页生命周期](modules/engine-render-core.md)。检查实体变换、资源版本、块复用和相机相对坐标时，应同时检查缓存失效条件。
2. [渲染线程](../crates/engine-runtime/src/render_thread.rs) 等待即将复用的帧槽，处理已完成的反馈，更新 GPU 场景并构建渲染图。交互和基准允许上一帧异步返回，视频与闪烁检查等待当前帧像素。
3. [模块管线](../crates/engine-render-core/src/modules.rs) 建立几何可见性、材质、阴影、光照、降噪、天空与后处理工作。主几何通道写入可见性缓冲，构建 Hi-Z 后再检查先前被遮挡的对象。恢复阶段保留先前深度，随后更新下一帧使用的 Hi-Z。
4. [RDG](../crates/engine-render-core/src/rdg.rs) 根据图像、mip 和缓冲访问生成同步与队列依赖。可并行的光照预计算可以与阴影并发。实际队列受设备队列族和调度结果影响。
5. [RHI](../crates/engine-rhi-vulkan/src/rhi_thread.rs) 处理上传、主命令录制、队列提交与呈现。每个队列的每个帧槽按需分配独立批次资源，等待时间线后再复用。次级命令由独立工作线程录制，失败会传回整帧。

当前间接参数表支持最多 8 层 BVH，节点级遮挡只在恢复队列能遍历到底的层级启用。若导入数据超出层数，构图会报错。扩容时需要同时更新 [间接参数布局](../crates/engine-render-core/src/snapshot.rs)、着色器中的字偏移和 Pass 名称，并验证各段不重叠。

## 切换光照、阴影、粒子和 PCG

这些开关可用于交互、录制、闪烁检查和基准。下表第一项为默认值。

| 选项 | 可选值 | 影响范围 |
| --- | --- | --- |
| `--direct` | `mega`、`clustered` | 局部光按重要性选样或逐灯累加。方向光和天空光走单独的全局列表。 |
| `--gi` | `gi12`、`ibl` | 在环境光基础上追加漫反射多次反弹，或只保留原有天空光、GTAO 与 IBL。 |
| `--shadows` | `auto`、`mega`、`vsm` | 自动选路、强制 NV 簇光追或强制虚拟阴影页。运行中还可用控制台 `shadows off` 关闭。 |
| `--particles` | `fireflies`、`snow`、`off` | 萤火虫、降雪或关闭。粒子参与 HDR 后处理。 |
| `--pcg` | `scatter`、`grid`、`off` | GPU 世界空间点分布和 Highpass 建场时的生态散布。关闭后，仍开启的粒子使用一个邻近发射器。 |

### 光照估计

[直接光着色器](../shaders/lighting_direct.slang) 借鉴 [Epic MegaLights](https://dev.epicgames.com/documentation/en-us/unreal-engine/megalights-in-unreal-engine) 的固定采样预算。光源网格按最多 512 个场景光源分配空间。在每个像素，超过 4 个局部候选时，按能量、距离、朝向和前一帧同一 8×8 区域里可见的光源建立累积分布，分层抽取 4 个样本并用采样概率补偿。筛选仍需遍历候选列表。标记 `casts_shadows` 的局部光在 `mega` 直接光模式下使用到光源的射线，VSM 路径改用短距离屏幕空间接触阴影。`clustered` 保留原有逐灯求值。

[GI 探针](../shaders/gi.slang) 参考 [AMD GI-1.2](https://gpuopen.com/learn/gi-1-2-multibounce-indirect-rendering/) 的屏幕探针和两级世界空间辐射缓存。每个 8×8 区域从中心的漫反射表面发出 4 条余弦加权射线，按投影圆盘面积分层采样。第二级记录第二个交点的直接光，第一级记录首个交点的直接光及第二级贡献。两个层级各有 131072 个单元，按世界位置和法线散列。前后帧独立存储，冲突时只允许一个写入者。

这两条路径是引擎内的独立实现。直接光保留高光细节，合成后参与 TAA。间接光复用屏幕可见交点的 GBuffer 和直接光，屏幕外的硬件射线命中采用朝向入射方向的灰色漫反射近似，仅计算主方向光。屏幕空间路径无法恢复画面外的遮挡物。极亮光源、细薄几何和新显露区域仍可能有噪点或漏光。

### GI 降噪与运动向量

[Gi12 调度](../crates/render-lighting/src/gi.rs) 在漫反射颜色调制前处理多次反弹的辐照度。默认的 `denoise relax` 模式按以下顺序运行。

1. `Gi12TraceProbes` 记录相机相对位置、表面标识、法线、视深、平均辐照度和亮度二阶矩。`Gi12Filter1` 和 `Gi12Filter2` 以 1、2 个探针为步长做 3×3 à-trous 滤波，按表面归属、法线与平面距离限制邻域，第二级用方差估计区分光照突变和采样噪声。
2. `Gi12Resolve` 按像素重建辐照度，使用运动向量和两帧的投影抖动定位上一帧。双线性采样的四个历史像素分别通过表面标识、预期深度和法线检查后才参与混合。按亮度方差裁剪历史，静止时最多积累 24 帧，快速运动时缩短到 8 帧。镜头切换、帧号不连续、光追模式或降噪开关变化会使旧历史失效。
3. [最终合成](../shaders/denoise_atrous.slang) 对含环境光的间接光做一次保边滤波，随后叠加直接光。`denoise off` 旁路探针滤波、历史复用和最终滤波。`--gi ibl` 跳过整个 Gi12 路径。Gi12 的全分辨率历史按需分配两份，每份 16 字节/像素，1280×720 共约 28.1 MiB。关闭降噪后已分配的缓冲仍保留到渲染目标重建。

[材质解析](../shaders/material_resolve.slang) 写入 RGBA16F 运动缓冲。RG 是去抖动的当前 UV 减上一帧 UV，B 是同一表面上一帧的线性视深，0 表示不可重投影。A 是实体、组合件局部序号和材质的 11 位散列加 1，天空保留 0。散列可能冲突，因此仍需检查深度和法线。

普通三角形和 Nanite 硬件、软件光栅化的分页三角簇共用当前可见点的透视校正重心坐标。上一帧位置取自上次显示的骨骼矩阵、组合件父骨骼和实例变换。体素砖从当前命中点反算局部坐标，再应用前一帧变换。动画图切换保留旧姿态，瞬移或缺少匹配的骨骼矩阵时拒绝历史。TAA 对天空只计算相机旋转。

在有 Vulkan 和场景资源的机器上运行 `cargo test --locked -p citadel-studio gi_history -- --ignored --nocapture`。测试固定相机、灯光和姿态，关闭粒子、TAA 与投影抖动，交替切换两次降噪，比较每轮预热后相邻帧的 RGB 平均绝对差。

### 簇模板与阴影

`--bake-dags` 同时在 `assets/baked_dag` 写入 [`.rtpl` 拓扑模板](../crates/engine-render-core/src/cluster_templates.rs)。模板包含顶点重映射和局部 8 位索引，每簇至多 128 个三角形、128 个顶点。加载时校验版本、CRC 和范围，缺失或损坏时从原始网格重建。驱动相关的模板在首次使用时通过 [Vulkan NV 簇加速结构](https://docs.vulkan.org/features/latest/features/proposals/VK_NV_cluster_acceleration_structure.html) 在 GPU 编译。

[光追场景](../crates/engine-render-core/src/ray_scene.rs) 从投影实体创建相机相对的 TLAS。静态实例共享网格 BLAS，组合件按零件及骨骼变换放置。蒙皮角色按帧槽保留模板、地址及工作区，网格序列不变时只更新姿态，重新实例化 CLAS 并构建 BLAS。主方向光和体积雾使用同一 TLAS。启用光追时，VSM 页生成与阴影几何反馈停用。`auto` 遇到不支持的设备或 `--shadow-job-limit` 压测时选择 VSM。强制 `mega` 要求 `VK_NV_cluster_acceleration_structure`、`VK_KHR_acceleration_structure` 和 `VK_KHR_ray_query`，缺失时返回错误。

光追按原网格重新分簇，与光栅当前的 DAG 细节层级独立。静态 BLAS 随场景缓存驻留，尚无按页淘汰。风动画植被的非组合网格使用静态姿态，三角形按不透明处理，镂空叶片、风摆和体素代理周边可能与光栅轮廓不一致。比较两条路径时应同时记录显存和 GPU 时间。

### 增加或替换模块

`EngineConfig.pipeline` 接收返回 `ModularRenderPipeline` 的工厂函数。可从 [默认工厂](../crates/engine-runtime/src/render_thread.rs) 取得管线，替换 `shadow_algorithms`、`lighting_algorithms` 或 `effect_modules` 中的实现。光照先写入直接光和环境光，随后 `Gi12` 叠加多次反弹，降噪完成后再合成天空、雾和粒子。自定义阴影模块需要光追场景时应让 `uses_ray_scene()` 返回 `true`。只使用传统几何时选择 `ShadowMode::Vsm`。

[WorldScatter 和 ParticleSystem](../crates/render-effects/src/particles.rs) 通过 `RenderBlackboard` 的 `PcgPoints` 交换点集。每点为 12 字节世界坐标和 4 字节种子，默认覆盖相机附近 13³ 个边长 4 米的单元。点由单元坐标确定，移动相机时重叠单元保持稳定。替换点源时在粒子模块前写入同类型数据。粒子按时间解析求值，通过可见性缓冲做深度测试，定点原子累加后写回 HDR。没有消费者的点生成会由 RDG 裁剪。场景内地形散布可单独实现 [PointPattern](../crates/engine-procgen/src/biome.rs)，复用高度、坡度、海岸距离和间距筛选。

在 CSV 中查找 `MegaGeometryCompileTemplates`、`MegaGeometryInstantiateCLAS`、`MegaGeometryBuildBLAS`、`MegaGeometryBuildTLAS`、`MegaGeometryRayShadows`、`MegaLightsDirect`、`Gi12TraceProbes`、`Gi12Filter1`、`Gi12Filter2`、`Gi12Resolve` 和 `ParticleComposite`。基准预热期间完成的首次编译可能不在统计区间内。固定相机检查光照噪声时先指定 `--particles off`，避免粒子的实际运动影响像素差。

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
& $studio --scene highpass --benchmark 360 --gpu-profile target/measurements/isolated.csv
& $studio --scene highpass --benchmark 360 --gpu-profile target/measurements/overlap.csv --gpu-overlap
& $studio --scene highpass --benchmark 360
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
