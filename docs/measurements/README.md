# 复测与数据

当前场景的运行步骤见 [Afterlight · 潮汐港](../afterlight.md)。[早期光照验收](afterlight-p7.csv)使用改造前的 `8164671` 和 P7。既有几何和队列记录基于 `b35c519`，其后 `460b0a9` 固定了烘焙时同权重关节和共享网格名称的顺序。各组独立运行，详见[实测与条件](../afterlight.md#高面数与-gpu-剔除)。

## CLOD 的性能和画面

[分簇、简化、误差与遍历](../clod.md)使用 `a8a2bae` 和 `de29356` 的 Release 构建。[逐轮记录](afterlight-clod.csv)在同一块 RTX 5070 上跑 Afterlight 默认巡游。每个版本依次测 720p 和 1080p 的计时运行，再测两种尺寸的无计时吞吐。三个来回的版本顺序分别为旧新、新旧、旧新。两个版本分别复制到同一测量程序路径运行，启动前逐字节确认程序版本。各自使用已烘焙资源，保持硬件光追、默认阴影、`--hour 20.65 --npcs 48` 不变。先依次对两版各预热一次，再启动独立进程测量。

`geo`、`gfx`、`geometry_io_bytes`、`unprofiled_fps` 与下方三模块实验口径相同。`raster` 只累加 `VisibilityGeometry`、`ClusterSoftRast` 和 `BrickSoftRast` 前缀。`nodes_per_frame`、`groups_per_frame` 和三角形数取整段 360 帧的引擎汇总。三角形数以百万计，体素砖另计。`scene_build_s` 为 `Scene built in`，`ndag_warmup_s` 是 `NDAG Cache` 的预热耗时，均不计入无计时吞吐。`geometry_live_mib` 和 `geometry_pool_live_mib` 分别取引擎账本的 `Geometry` 和 `GeometryPool` 存活分配，反映当次统计点的分配量，不能推导整段峰值或显卡实际物理驻留。`TaaResolvePass_mean_ms` 单列原生 TAA 的耗时，计入 `gfx`，不计入 `geo`。所有计时运行检查资源生命周期、队列溢出和读取失败。VSM 验证另跑，不计入默认阴影性能。

[逐机位记录](afterlight-clod-images.csv)每对相邻行表示同一机位的两个版本。每行都将本版默认值和本版主视图零误差参考比较。`camera` 是 `scenes/afterlight/cameras/` 下的文件名，`t` 是 `--at` 的路径进度。同一相机和光照设置的进度按表内顺序交给一次 `--shots`。固定 1280 × 720 和模拟状态，角色镜头使用 48 个 NPC，其余禁用 NPC。14 个夜景机位使用 `--hour 20.65` 和默认阴影。将其中的 4 个树冠和 2 个市场机位改用 `--hour 11.65 --shadows vsm` 复测，合计 20 组。两批都启用 `--rays hardware`。

为保持两边抖动相位一致，实验只对两版临时捕获构建做下面的改动。正式程序沿用原有的截图收敛条件。

1. 将 [settle_view](../../apps/citadel-studio/src/capture.rs) 的最少帧数从 40 提到 128。在 `shots` 打开 `engine.render_config.capture_visibility` 并与 PNG 同帧保存 `out.metrics.visibility`，每像素一个小端 `u64`。检查每张图的预热计数和收敛标志。
2. 先用默认精度，再只把 [GpuCamera 写入处](../../crates/engine-render-core/src/gpu_scene/systems.rs)的 `GeometryStreamingSystem::BASE_ERROR_PX * self.geometry_error_scale` 这一项换成 `0.0`。不改 CPU 预取、阴影精度、HLOD 和场景装载，不能把参考理解为所有原始三角形已强制驻留。
3. 把可见性高 32 位按 `f32` 解释为反向深度 `z`。`empty_coverage_diff_pct` 是一边为零、另一边有表面的比例。`depth_diff_gtN_pct` 统计 `abs(z1-z2)/max(z1,z2,1e-10)` 超过 N% 的像素，包含前一列的像素。`visible_bricks_pct` 表示非零深度且低字高两位为 1 的像素比例。所有分母均为整幅图像。
4. 对 8 位截图按 `0.2126R + 0.7152G + 0.0722B` 计算显示亮度。`luma_mae_255` 是亮度绝对差的全图平均，`luma_abs_gt16_pct` 统计差值超过 16 的比例。颜色包含光照和原生 TAA 的影响。需要评价几何时，优先看未经显示处理的深度和覆盖。

`baseline_taa_mae_255` 和 `baseline_taa_abs_gt16_pct` 把两边的原生 TAA 都固定为旧版，重复同样的比较。旧版行直接沿用原值。新版行用 `6335e20` 的隔离副本做对照，保留最终版的全部几何算法，将 `shaders/camera_response.slang`、`shaders/post_taa_aces.slang` 换回 `a8a2bae` 的版本，重新编译，分别拍默认和零误差两组。该副本与最终版在启动调度上也有差别，调度不改变着色器内容。比较同一机位的深度和颜色，有助于分辨几何变化和历史裁剪的影响。其他照明和时域滤波仍然参与成像。

[VSM 阴影几何](afterlight-clod-vsm.csv)补充三轮 720p 的计时实验，只增加 `--shadows vsm`。`shadow_cull` 累加 `ShadowInstanceSeed`、`ShadowBvh`、`ShadowCullClipmapsAndHorizon`、`ShadowCheck`、`ShadowRetryRootCut` 和 `IndexedShadowCull` 前缀。`shadow_bvh` 是其中遍历部分，不应重复相加。`shadow_depth` 合计 `VsmRasterDirtyPages` 与 `ShadowDepthPass_Far`，不含页分配、阴影解析或时域滤波。四列峰值对应引擎 `Shadow jobs` 记录的 VSM 砖、远处砖、VSM 三角簇、远处三角簇，取整次运行的峰值，各列高峰可能出现在不同帧。

[启动分段](afterlight-clod-startup.csv)额外保留了完成 CLOD 和原生 TAA 修改、尚未更换管线编译调度的 `6335e20`。三版按轮次轮换先后，每轮为每个版本各取尚未用过的可执行文件名，连续运行三次。`first`、`second`、`third` 仅代表次序，驱动缓存由系统管理，没有强制清除。第二、三次仍可能触发部分编译。

用同一段巡游的 720p 参数，改为 `--benchmark 9 --trace 记录路径.json`，不加逐帧计时、流送报告和资源校验。从 [Trace](../../crates/engine-core/src/trace/export.rs) 取 `cat=Startup`、`ph=X` 的完成区间，时长由微秒换算为毫秒。`LoadScene` 包含 `CreateRuntime` 与 `SceneBuilder`，`RenderPipelines` 又嵌在运行时创建的路径中，列之间不可直接相加。按 `tid` 累加每个工作线程的 `ComputePipeline` 时长，记下最短与最长两列。三版所有启动的程序名集合都相同，且每个名字只出现一次。

[烘焙与归档](afterlight-clod-bake.csv)在 Ryzen 7 9700X 上测三轮，在与巡游相同的程序路径上，每轮为每个版本新建一份只包含 `afterlight` 源资源的目录，连续调用两次 `--bake-dags`。`empty_bake_s` 第一次生成全部 374 个 NDAG 和 18 个 VTEX，`cached_bake_s` 第二次全部命中。计时来自 `Offline Bake Complete`，包含构建场景、模板和纹理等工作，不能当成单独的网格简化时间。这里的空缓存仅指没有派生文件，操作系统文件缓存和驱动缓存没有清理。`hlod_rejected` 为明确拒绝生成代理的模板数。对每个归档先验证元数据和所有页的 CRC，再读取每页的簇表，将非体素且几何误差为零的簇计入叶层。`leaf_vertices` 含相邻簇重复引用的顶点。`leaf_full_triangles` 表示恰有 128 个面的叶簇数量。用 `mesh_costs.csv` 对每次运行列出的归档求和，`matching_active_sha256` 记录文件与该版本巡游使用的归档具有相同 SHA-256 摘要的数量。文件总量包含元数据和依赖，不能直接用页数乘页大小求得。

[连续帧亮度](afterlight-clod-stability.csv)使用 `market.json` 轨迹、720p、固定 20.65 时、零 NPC 和同步流送，记录每条命令的全部九组结果。前五组对应[场景中的采样点](../../scenes/afterlight/src/sky.rs#L88)，先无抖动预热 8 帧，再开启抖动并推进模拟。其余四组回到第一处，预热 32 帧。`held_no_jitter` 始终关闭抖动，`held_jitter` 从测量开始才加入抖动，`steady_jitter` 在预热时已开启抖动。三者均冻结模拟。`steady_motion` 在持续抖动的同时推进模拟。每组连续取 16 帧，[逐像素计算](../../apps/citadel-studio/src/capture/audit.rs)三帧亮度之差发生反向时两次变化绝对值的较小者，再取整段最大值，分别统计超过 8 和 22 的像素数。`severe_class_changes` 只标记峰值时三帧之间可见性类别发生变化的严重像素，同类表面之间的切换不会被识别。`baseline_taa_gt22_pixels` 和 `baseline_taa_peak_255` 是将显示历史固定为旧版后重复实验的结果。

例如要复查售货机和红叶，可以在两个版本用相同的 `--camera scenes/afterlight/cameras/cross-city.json --shots 输出目录 --at 0.117 --at 0.19 --at 0.449 --at 0.62`，加上夜景参数和 `--npcs 0`。第二张图对应 `t=0.19`。未改动的正式程序可以直接查看构图与细节，若要重算表中的像素差，还需上面的临时捕获改动。

在两个版本分别执行下例。`$assets` 只用于隔离烘焙测量。巡游使用各版本在仓库默认位置生成的已有缓存，首次复测时先跑一次 `--bake-dags` 确保就绪。每轮单独保存输出。关闭额外校验层和其他 GPU 负载，按前述顺序重复三轮。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$out = Join-Path 'target' ("clod-" + [guid]::NewGuid().ToString('N'))
$assets = Join-Path $out 'assets'
New-Item -ItemType Directory -Path $assets -Force | Out-Null
Copy-Item -LiteralPath 'assets/afterlight' -Destination $assets -Recurse
$scene = @('--scene', 'afterlight', '--assets', $assets)
& $studio @scene --bake-dags
& $studio @scene --bake-dags
& $studio --scene afterlight --bake-dags
$view = @('--scene', 'afterlight', '--hour', '20.65', '--rays', 'hardware')
& $studio @view --npcs 48 --benchmark 9
& $studio @view --npcs 0 --camera scenes/afterlight/cameras/market.json --flicker-audit "$out/market"
foreach ($height in 720, 1080) {
    $width = [int]($height * 16 / 9)
    & $studio @view --npcs 48 --width $width --height $height --benchmark 360 `
        --gpu-profile "$out/gpu-$height.csv" --gpu-overlap --validate-resources `
        --stream-report "$out/pages-$height.csv"
}
foreach ($height in 720, 1080) {
    $width = [int]($height * 16 / 9)
    & $studio @view --npcs 48 --width $width --height $height --benchmark 600
}
```

## 几何、材质与贴图三轮对照

[几何、材质与贴图三轮对照](afterlight-surface.csv) 比较 `ebf9a6f` 和 `5339ca3`。Afterlight 默认巡游，RTX 5070，48 个 NPC，硬件光追，`--hour 20.65`。同一分辨率配对比较，新旧版本的运行顺序按轮交换。帧内统计来自 360 帧带计时和资源检查的运行，跳过前 30 帧，逐帧累加图形队列上属于该组的区间，再分别算均值、中位数和 P95。`geo` 包含剔除、遍历、两轮光栅与 Hi-Z，`mat` 是 `Material` 开头的区间，`gfx` 是整个图形队列的区间和。时间包含屏障，不能与异步队列时间直接相加。

`geometry_io_bytes` 和 `vtex_io_bytes` 是这次带计时运行中各读取通道登记的累计字节，可能命中操作系统文件缓存。`vtex_startup_bytes` 为贴图注册时读的归档前缀，旧版未单独统计的字段留空。`unprofiled_fps` 来自另一次关闭计时、报告和验证的 600 帧运行，不包含场景构建。命令与结果解释见[三模块对照](../geometry-material-texture.md)。

要重算 `geo`，在 `--gpu-profile` 的 CSV 里选 `queue=Graphics`，按 `frame` 分组，累加 `pass` 以 `GpuCull`、`ClusterInstances`、`ClusterBvh`、`ClusterOcclusion`、`VisibilityGeometry`、`ClusterSoftRast`、`BrickDepth`、`BrickSoftRast` 或 `HiZBuild` 开头的 `gpu_ms`。保留同一名称在帧内的每次出现。P95 取 330 个帧合计值从小到大排序后的第 314 项。对三轮的同一列取中位数，避免把三个运行窗口拼成一条新的时间线。

## 光照对照

下面的光照表保留各次实验的版本和条件，用来追溯结果。当前实现从[光照手册](../lighting/README.md)读起，逐项差异见[本引擎与虚幻的源码对照](../lighting/comparison.md)。需要在本机重复实验时，先核对[实际执行图](../lighting/passes.md)和[机位、时间及历史条件](../lighting/validation.md)。

| 记录 | 用途 |
| --- | --- |
| [光照整帧](lighting-wall.csv) | 历史交错测试和后端切换，旧版本未统计的列留空 |
| [光照工作量](lighting-counters.csv) | 相同巡游中各级探针、追踪、世界缓存、实际遮挡工作量，按计数器口径读取 |
| [光照 GPU 区间](lighting-gpu.csv) | 独立带时间戳运行，区分队列、出现帧数和各阶段耗时 |
| [地面霓虹反射](lighting-neon.csv) | 固定机位的蓝通道均值、像素时间标准差和超过阈值的反向跳变次数 |
| [模块重构吞吐](module-throughput.csv) | [原测量条件](https://github.com/re-define/new_rust_engine/blob/20be70851e8a8191fdd21369aaf960fa1d588fc1/docs/module-boundaries.md#6-如何复核本次改动)下的结构前后对照，按模式与轮次交错 |
| [模块重构图像](module-images.csv) | 改变光照算法前的图像误差与同版本重复运行波动 |
| [模块重构 GPU 分项](module-lighting-gpu.csv) | 相同着色器下各光照任务的计时和队列 |
| [光照开关基线](module-lighting-modes.csv) | 模块调整时的缓存、射线和整帧耗时。空白表示未执行或没有该计数 |
| [霓虹地砖](neon-floor.csv) | 早期固定镜头分区的逐像素统计与亮度反转次数。当前测区和时钟条件见[定位闪烁](../lighting/validation.md) |
| [公共采样与复用](sampling.csv) | [三路采样开关](../lighting/sampling.md)的历史对照。统计候选、获选、执行时间和显存，空白代表任务未执行 |
| [常规吞吐](sampling-throughput.csv) | 关闭 GPU 分项计时、流送审计和显存报告，默认和三路重采样交替运行六次，每次 1,200 帧 |
| [树冠遮挡](canopy-shadow.csv) | MegaLights 与硬件局部阴影，逐帧比较全图与 480×368 树冠区域。第 0 行记录切换前的基线，第 1 到 48 步是正反切换 |
| [面积光重建计时](area-shadow-profile.csv) | 同一程序交替运行原滤波和可见率滤波，每次 1,200 帧。`direct_sum_ms` 统计生成、遮挡、着色、投票和内置直接光滤波，RR 下最后两项内置滤波不执行 |
| [局部灯可见性](light-guide.csv) | 世界空间引导的哈希表、遮挡恢复和像素闪烁计数。提示怎样影响抽样见[局部光流程](../lighting/direct.md) |
| [图像重建](reconstruction.csv) | 既有 TAA、DLSS、DLAA 和 RR 录制条件下的计时与闪烁对照，供[回放页](../lighting/reconstruction.md#并排回放)读取标签 |
| [间接光与探针](indirect-lighting.csv) | 各次缓存和探针实验的 GPU 分项、哈希读写与闪烁计数。未采集的项目留空。读数含义见[交点求光](../lighting/hit-lighting.md) |
| [P7 光照对照](afterlight-p7.csv) | 10 个基准画面与 47 个变体。输入均为 8 位 RGB，分别列出两次独立进程的实际预热帧数 |
| [遮挡剔除](afterlight-culling.csv) | `--dag-hiz all/none`，每进程 1,200 帧。`_M` 表示每帧平均百万个三角形 |
| [分层遮挡](afterlight-layers.csv) | 保持路线、人数和时段不变，对六种设置各采两轮，体素砖在硬件和软件列中单独给出 |
| [阴影对照](afterlight-shadows.csv) | 同时段同分辨率交错运行，4K 未开诊断，时间戳留空 |
| [HLOD 固定机位](afterlight-hlod.csv) | 六个机位各往返一次。`previous` 是修复前的采样，`auto` 和 `off` 分别开启自动局部阴影和关闭局部阴影。`baseline`、`endpoint` 和 `peak_step` 分别为切换前、两端和逐帧峰值的差异像素数 |
| [六组性能和流送](afterlight-profiles.csv) | 各队列时间、分配峰值、灯光、页池和 IO。`_end` 和 `_outstanding` 是最后一次采样值 |
| [逐帧巡游](afterlight-film.csv) | `460b0a9` 重录，100 秒，30 FPS。`frame` 是引擎帧号，`video_frame` 从 0 起始，`pts_s` 是录像播放秒数 |
| [类型布局](type-sizes.csv) | [探针](type-sizes.rs)测量当前 Release 构建的内联大小与对齐 |

## 早期实验

> 旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。

[架构评审与结果](../ecs-review.md) · [内存布局](../memory-layout.md) · [如何读系统图](../system-graphs.md)

[平台查询](#实验五平台移开后角色何时发现失去支撑)和[接触反馈](#实验六持续接触会触发几次受击)共用一组命令，可以单独运行，不需要 GPU。前三组实验于 2026-12-14 完成，基于 [98c6028](https://github.com/re-define/new_rust_engine/commit/98c6028f945167be3584de9edcef9f6c86bec6eb)。环境为 Windows、`x86_64-pc-windows-msvc`、Rust 1.92.0、RTX 5070（12227 MiB）。使用本机已有的场景资源与缓存。复现前按[运行说明](../../README.md#在-windows-上运行)准备编译器、着色器和资产。前三组实验依次在仓库根目录的同一个 PowerShell 会话中执行。

```powershell
$ErrorActionPreference = 'Stop'
$lab = 'target/ecs-notes'
$studio = '.\target\release\citadel-studio.exe'
New-Item -ItemType Directory -Path $lab -Force | Out-Null
cargo build --release --locked -p citadel-studio
if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
```

## 世界分区与渲染表示

[逐轮性能](partition-p0-p4.csv)是两版、三组、五轮交错测量。`scene_build_s` 包含场景创建。`*_ms` 默认是 600 帧均值，名称含 `p95` 时取该轮 P95。`main_dag_mtris` 和 `shadow_dag_mtris` 是每帧百万个 DAG 三角形，普通索引网格与光追工作另计。`peak_*` 是该轮峰值。新版专有的静态块字段在基线留空。

[新版逐项对照](partition-variants.csv)合并了三轮性能中位数和另一轮可见性审计。[Highpass GPU 分项](partition-gpu.csv)每列是同名 Pass 在一轮中的每帧平均毫秒数，保留调度重叠。不能把这些时间相加当成总帧时。[误差预算](partition-errors.csv)把固定机位颜色差与 600 帧几何量列在一起，`lower320_above8` 统计画面底部 320 行的超限像素。

[覆盖记录](partition-coverage.csv)来自独立的逻辑放置审计。旧版驻留层变化和新版表示切换单独成列。距离列留空表示没有该类事件，未在该版本采集的计数也留空。复测命令、取样规则和局限见[分区验收](../partition-validation.md)。

[相邻帧静态页重放](partition-cuts.rs)使用场景真实选出的两组页，锁定视图和模拟时间测量图像变化。见[同机位重放](../partition-validation.md#同机位重放)。只有复测时才需编译这个探针，Studio 正常运行不链接它。

## 实验一，改变同一场景的角色数

每次新开一个进程，离屏 1280×720，预热 10 帧，再测量 1,200 帧，无图像回读。巡游按每帧 1/60 秒模拟，20 秒模拟时间可以在少于 20 秒的现实时间内完成。自动阴影在这台机器上选择了 MegaGeometry。复测先查启动输出中的 `[MegaGeometry]`、模板数量与 VSM 计数。若后端不同，应另列结果。

```powershell
foreach ($idx in 1..3) {
    $order = if ($idx -eq 2) { 384,36 } else { 36,384 }
    foreach ($n in $order) {
        & $studio --scene greenreach --shadows auto --npcs $n --width 1280 --height 720 --benchmark 1200 1> "$lab/run-$idx-$n.txt" 2> "$lab/run-$idx-$n.err"
        if ($LASTEXITCODE -ne 0) { throw "Run $idx, NPCs $n failed" }
    }
}
```

[frame-costs.csv](frame-costs.csv) 每行是一次完整进程的输出摘要。`sample` 为 1、2、3 的行用于 NPC 对照。标为 `memory` 的两行来自实验二，单独保留。

| 字段 | 日志来源与含义 |
| --- | --- |
| `start_entities`、`eval_per_frame` | 启动的实体总数及 UAF 每帧求值次数。角色可由多个实体组成，远处角色也可降频 |
| `wall_ms`、`gt_ms`、`rt_ms`、`rhi_ms`、`slot_wait_ms` | 墙钟吞吐折算的每帧时间，游戏线程、渲染线程、RHI 提交与 GPU 帧槽等待各自的报告值 |
| `peak_blocks`、`max_proxy_cells`、`peak_rows`、`peak_deferred` | 空间块使用峰值、代理驻留格数峰值、流送单帧行数峰值、延后工作计数峰值 |
| `migrations`、`contacts`、`shadow_overflow_frames` | 迁移、物理接触和阴影队列溢出帧的累计计数 |
| `static_reuse_per_frame`、`shared_pages_per_frame` | World 每帧复用静态项与 RenderWorld 每帧共享页 |
| `*_mean_ms`、`*_p95_ms` | 该历史版本的九行 CPU 计时。依次是领取物理、异步求解、异步发布查询、流送与绑定、命名场景系统、控制器、动画与蒙皮、迁移、提取快照。同步查询改造后的第三项见[实验七](#实验七同步查询的游戏线程开销) |

对每个 NPC 数、每个指标单独取三个报告值的中位数。P95 也是取三次 P95 的中位数，无法用汇总数据还原全部 3,600 帧的分布。用下列命令核对控制器一列。

```powershell
$runs = Import-Csv docs/measurements/frame-costs.csv | Where-Object { $_.sample -ne 'memory' }
foreach ($n in 36,384) {
    $costs = @($runs | Where-Object { $_.npcs -eq "$n" } | ForEach-Object { [double]$_.controllers_mean_ms } | Sort-Object)
    Write-Output "$n NPCs -> $($costs[1]) ms"
}
```

## 实验二，采样进程与 GPU 内存

这组运行会多出查询计数器的开销。需要 Windows 的 GPU 性能计数器。`ms` 是进程启动后采样循环的经过时间，未与帧号对齐。取点包括初始化和退出附近，无法把单个峰值直接对应到某帧的某个系统。

```powershell
$ErrorActionPreference="Stop"
foreach($case in @(@('highpass','vsm',36),@('greenreach','auto',384))){
  $scene,$shadows,$npcs=$case
  $proc=Start-Process -FilePath $studio -ArgumentList "--scene $scene --npcs $npcs --shadows $shadows --width 1280 --height 720 --benchmark 1200" -PassThru -WindowStyle Hidden -RedirectStandardOutput "$lab/$scene.txt" -RedirectStandardError "$lab/$scene.err"
  $timer=[System.Diagnostics.Stopwatch]::StartNew()
  $data=while(!$proc.HasExited){
    $proc.Refresh()
    $ws=$proc.WorkingSet64
    $priv=$proc.PrivateMemorySize64
    $gpu=@(Get-CimInstance -ClassName Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory -Filter "Name LIKE 'pid_$($proc.Id)_%'" | Where-Object {$_.Name.StartsWith("pid_$($proc.Id)_")})
    if(!$proc.HasExited -and $ws -gt 0) {
        [PSCustomObject]@{scene=$scene;ms=$timer.ElapsedMilliseconds;working_set_bytes=$ws;private_bytes=$priv;gpu_dedicated_bytes=($gpu|Measure-Object -Property DedicatedUsage -Sum).Sum;gpu_shared_bytes=($gpu|Measure-Object -Property SharedUsage -Sum).Sum}
    }
    Start-Sleep -Milliseconds 150
  }
  $proc.WaitForExit()
  $data|Export-Csv "$lab/$scene.csv" -NoTypeInformation -Encoding UTF8
  Write-Output "$scene exit=$($proc.ExitCode) $($data.Count) samples"
  Get-Content "$lab/$scene.err" -Tail 5
  Get-Content "$lab/$scene.txt" -Tail 3
}
```

[memory-samples.csv](memory-samples.csv) 将两份 CSV 按场景顺序合并，只保留一份表头。按场景分组，对每个非空字节列独立取最大值后除以 1,048,576。缺失读数保留为空。每个计数器的刷新频率、测量范围和可相加性见[内存口径](../memory-layout.md#先看运行时测量)。

## 实验三，检查第 12 帧的图

```powershell
foreach ($case in @(@('highpass','vsm',36),@('greenreach','auto',384))) {
    $scene,$shadows,$npcs = $case
    & $studio --scene $scene --shadows $shadows --npcs $npcs --width 1280 --height 720 --system-graphs "$lab/$scene-graph" --graph-frame 12
    if ($LASTEXITCODE -ne 0) { throw "Graph export failed for $scene" }
}
```

[graphs.csv](graphs.csv) 分别读取 `world.json` 根对象、`render.json` 内的 `systems` 和 `gpu`。按 `nodes` 和 `edges` 数组长度计数，额外统计 `next_frame` 边和 `skipped` 节点。后两列只数未跳过且 `queue` 为 `Graphics` 或 `AsyncCompute` 的节点。图节点数描述这一帧的调度形状。判断耗时需要 GPU 时间戳和实际队列等待。

## 实验四，核对类型尺寸

[探针](type-sizes.rs)用 `size_of` 和 `align_of` 测量 72 个公开类型。类型表已按分区与静态块重构后的 Release 版本复测，前三组保留原始基准。命令见[复测类型尺寸](../memory-layout.md#复测类型尺寸)。[结果](type-sizes.csv)的 `bytes` 和 `alignment` 单位均为字节，不含堆分配。

## 实验五，平台移开后角色何时发现失去支撑

[结果解读](../animation-physics-sync.md#实验平台从脚下移开) · [探针源码](platform-query.rs) · [逐帧 CSV](platform-query.csv)

2026-12-14 在 Windows、Rust 1.92.0 下使用同步查询与独立刚体线程版本复测。独立使用引擎的 `EngineClock`、`MoverComponent`、`PhysicsThread`、`RapierBackend` 和 `GraphPlayer`。本段命令同时复跑实验五和实验六，需要仓库里的 `assets/motion`。从仓库根目录执行以下 PowerShell 命令。使用 dev 配置，直接链接 Cargo 这次构建选出的库，避开 Release 的 ThinLTO 中间产物。

```powershell
$ErrorActionPreference = 'Stop'
$lab = 'target/ecs-notes'
New-Item -ItemType Directory -Path $lab -Force | Out-Null
$artifacts = cargo build --locked -p engine-uaf --message-format=json
if ($LASTEXITCODE) { throw 'Build failed' }
$libs = 'engine_core','engine_assets','engine_mover','engine_physics','engine_uaf','glam','anyhow'
$deps = foreach ($line in $artifacts) {
    $a = $line | ConvertFrom-Json
    if ($a.reason -eq 'compiler-artifact' -and $libs -contains $a.target.name) {
        foreach ($path in $a.filenames) {
            if ($path.EndsWith('.rlib')) {
                '--extern'
                "$($a.target.name)=$path"
            }
        }
    }
}
foreach ($case in 'platform-query','contact-feedback') {
    rustc --edition 2024 -L dependency=target/debug/deps @deps "docs/measurements/$case.rs" -o "$lab/$case.exe"
    if ($LASTEXITCODE) { throw "Probe build failed for $case" }
    & "$lab/$case.exe" | Set-Content -Encoding ascii "$lab/$case.csv"
    if ($LASTEXITCODE) { throw "Probe failed for $case" }
    Compare-Object (Get-Content "docs/measurements/$case.csv") (Get-Content "$lab/$case.csv") -SyncWindow 0
}
$rows = Import-Csv "$lab/platform-query.csv"
$rows | Where-Object { $_.old_hit -ne $_.new_hit -or ($_.fps -eq '120' -and [int]$_.frame -le 5) } | Format-Table
```

共 6 组、61 行数据，每组重置时钟、角色和物理世界。第 1 帧只注册两份查询世界中的运动学平台并收取初始求解结果，计入帧号但不写入 CSV。第 2 帧开始按输出频率推进，到第 12 个固定步结束为止。24 FPS 组最后一帧保留半步余量。`Compare-Object` 无输出表示逐行相同。

| 列 | 读法 |
| --- | --- |
| `fps`、`speed_mps` | 每秒提交次数和平台水平速度。速度为零的组仍使用运动学盒子 |
| `frame` | 包含预热的引擎帧号，每组重新计数 |
| `previous_step`、`end_step` | 上一次求解末步与当前末步。差值为本批的固定步数 |
| `old_hit`、`new_hit` | 在同一固定脚点用上一批平台位置和同步后的平台位置分别调用 `support` |
| `old_land`、`new_land` | 两个控制器本批有没有触发着地事件 |
| `old_state`、`new_state` | 由两份真实反馈独立推进的动作图状态 |

两个 `QueryWorld` 共用同一份平台输入。对照组在 Mover 运行后才写入本批目标，实验组在运行前写入并提供子步视图。两个控制器都以向下 0.6 m/s、脚底离平台 2 cm 的状态开始。物理线程只用来交叉检查提交帧和固定步，没有参与伪造旧位置。除静止组外，每组只在对照路径上触发一次落地。实验覆盖查询、控制器、状态图，不做姿态采样或图像测量。完整 World 的交接另见[集成测试](../../apps/citadel-studio/src/capture/tests.rs)。

## 实验六，持续接触会触发几次受击

[分析与原因](../animation-physics-sync.md#实验持续接触会不会重复触发受击) · [探针源码](contact-feedback.rs) · [逐次交付 CSV](contact-feedback.csv)

与[实验五](#实验五平台移开后角色何时发现失去支撑)使用同一版本、构建命令和动作库。运行上面的 PowerShell 后，用下面的命令按组统计。每组都收到第 6 个固定步的结果才停止，最后一行消费最后一批，不再提交。

```powershell
Import-Csv "$lab/contact-feedback.csv" | Group-Object -Property fps,mass_kg | ForEach-Object {
    [PSCustomObject]@{
        Case = $_.Name
        Hits = @($_.Group | Where-Object triggered -eq 'true').Count
    }
}
```

每组只有一个静止运动学盒子和一个动态球。球半径 0.4 m，球心初始高度 0.4 m，初速、恢复系数为 0。探针断言每个真实物理步报告一次接触，球心离初始高度不足 1 cm。把盒子收到的接触强度按[逐步归并规则](../../crates/engine-physics/src/backend.rs)送入一个固定在 `Idle` 的 `GraphPlayer`，省去角色移动、骨骼归属和来向筛选。它验证求解批次与动画阈值的关系。要验证场景里的普通支撑不会触发受击，运行 `cargo test --locked -p engine-runtime only_incoming_hits`。

- `anim_frame` 是消费输入的帧，`source_frame`、`source_steps`、`source_end` 是交付给它的上一批物理提交帧号、步数和末步。第 1 帧预热，动画从第 2 帧开始记录。
- `contacts` 是此批的接触记录数，`impact` 是各物理步强度之和的峰值。`hit_weight` 是图推进后的受击权重。浮点列保留三位小数，判定用原始值。跨工具链比较时先看命中次数和步号。
- `GraphPlayer::advance` 返回“状态变化或新受击”。探针先初始化为待机，随后每次都断言仍为 `Idle`，因此 `triggered` 在本实验中只表示新的受击边沿。

## 实验七，同步查询的游戏线程开销

[逐轮 CSV](query-timing.csv) · [查询索引与时间](../modules/engine-physics.md#查询索引与时间) · [文件分区回归](../traversal.md#文件分区测试看生命周期)

2026-12-14，Windows，RTX 5070。基线为 [a1eb1cf](https://github.com/re-define/new_rust_engine/commit/a1eb1cf9d4eb6551a9c90d4d4b7560c5f9553c37)，`sync-query` 为引入同步查询和训练场的本次改版。两版各自构建 Release，使用各自版本的动作资产、同一套场景和镜头。缓存预热后，每个场景各测四轮，奇数轮先基线，偶数轮先新版。每轮 600 帧，1280×720，默认渲染，关闭 GPU 时间戳和像素回读。共 16 次运行，以下取各轮均值的中位数。耗时单位为 ms/帧，原始 GT 输出精度为 0.01 ms。

| 场景 | 版本 | FPS | GT | 控制器 | 查询维护 | 异步求解 | GPU 槽等待 |
| --- | --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Highpass 36 人 | 基线 | 365.55 | 0.170 | 0.039 | 0.0065 后台 | 0.0390 | 2.040 |
| Highpass 36 人 | 本次 | 366.35 | 0.190 | 0.057 | 0.0090 GT | 0.0335 | 2.040 |
| Greenreach 384 人 | 基线 | 213.90 | 0.740 | 0.332 | 0.0645 后台 | 0.1555 | 3.020 |
| Greenreach 384 人 | 本次 | 213.95 | 0.875 | 0.3855 | 0.0770 GT | 0.1130 | 3.015 |

- **同步有成本。** 控制器读取本批几何，维护查询的工作也进入游戏线程。Highpass 的 GT 增加约 0.02 ms，Greenreach 增加约 0.14 ms。两组整帧吞吐差异都小于 0.3%，测量中 GPU 槽等待基本一致。当前结果没有证明吞吐提高，CPU 受限的场景也可能有更大影响。
- **统计口径变了。** 基线的 `Query clone (async)` 计入物理后台，包含旧查询副本的发布或增量维护。本次的 `Query sync (GT)` 包含动态导入、场景编辑和两次后续查询更新。控制器发起查询和选片耗时在 `Agent controllers` 内。空白 CSV 字段表示该版本没有这项计时。不同线程的时间有重叠，不能直接求和。
- **适用范围。** 本次改动还涉及移动、接触和骨骼混合。整帧差值包括所有改动，无法把 GT 增量全部归因于维护空间索引。四轮中位数用于检查回归，不能视为大规模人群或任意显卡的性能保证。

在两份源码各自的根目录构建和执行以下命令。对照时保持两边参数、显卡、驱动和电源设置一致，按上述顺序交替运行。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene highpass   --npcs 36  --width 1280 --height 720 --benchmark 600
& $studio --scene greenreach --npcs 384 --width 1280 --height 720 --benchmark 600
```

## UAF 和 NDAG 联合对照

[uaf-ndag.csv](uaf-ndag.csv) 每行代表一次 Highpass 或 Greenreach 的 Release 运行。命令、算法、基线提交和各组中位数见[剔除实测](../ndag-culling.md#旧场景的实测对照)。每个场景和阴影组合下有四轮普通运行和三轮独立 GPU 计时运行。每轮执行三个版本，NPC 数和分辨率在组内固定。`variant` 列的 `before` 是原始基线 [388c7d9](https://github.com/re-define/new_rust_engine/commit/388c7d96557d880c4d65e20db4db0bd77cb0bf02)，`features` 是完成 UAF 和 NDAG 功能的 [30f5e39](https://github.com/re-define/new_rust_engine/commit/30f5e397437e90ace6f955305ba05994aafed8c3)，`after` 是本次结构清理提交。基线使用自己的动作图，后两版共用更新后的配置。

按上述顺序将三个版本编号为 1、2、3。普通运行按 123、321、213、312 的顺序运行，让每对版本各自先跑两次。独立 GPU 计时按 123、231、312 轮转。每次都是独立进程，共 63 次、29,700 个计入统计的帧。

- `profile=off` 时读取 `wall_fps`、`wall_ms`、`animation_mean_ms` 和 `animation_p95_ms`。表中 p95 是各轮 p95 的中位数。`poses_per_frame` 是实际 VM 求值次数除以帧数，`notifications` 为累计事件数。
- `profile=isolated` 时，先按帧将同类 `gpu_ms` 相加，再对全部 300 帧求均值。`seed_ms` 匹配 `ClusterInstances`，`bvh_ms` 匹配 `ClusterBvh`，`cluster_ms` 匹配 `ClusterOcclusion`，`main_cull_ms` 为前三者之和。`shadow_cull_ms` 匹配 `ShadowInstance`、`ShadowBvh`、`ShadowCull`。`visibility_raster_ms` 匹配 `VisibilityGeometry`、`BrickSoftRast`、`ClusterSoftRast`。
- `shadow_overflow_frames` 为触发阴影回退的帧数。`main_queue_overflow` 和 `shadow_spill` 记录超出容量的工作数量。空字段表示该轮没有启用该项计时，或基线尚未提供对应计数。
- `main_mtris_per_frame` 和 `shadow_mtris_per_frame` 为每帧提交的 NDAG 三角形数量，单位为百万，基准输出保留两位小数。后者仅统计 VSM 和远景光栅阴影。`range_clusters`、`ranges`、`cell_frustum`、`cell_hiz`、`deferred`、`recovered` 和 `shadow_shared` 是整轮累计计数。簇和范围均包含恢复，遮挡恢复按实例或独立部件计数，统计含义见[剔除流程](../ndag-culling.md#从实例到候选范围)。

## 相邻帧静态页重放

在仓库根目录执行。构建脚本从 Cargo 的本轮输出挑选库，直接调用 `rustc` 时沿用 Release 的 ThinLTO。命令末尾是场景、NPC 数和一组帧号，帧号取 `--stream-report` 的 `frame` 列，范围 11 到 610。只适用于启用了独立表示树的场景，使用 VSM、1280×720、固定 600 帧。诊断文件放在 `target/partition-audit`。

```powershell
$ErrorActionPreference = 'Stop'
$lab = 'target/partition-audit'
New-Item -ItemType Directory -Path $lab -Force | Out-Null
$artifacts = cargo build --locked --release -p citadel-studio --message-format=json
if ($LASTEXITCODE) { throw 'Studio build failed' }
$libs = 'engine_world','engine_render_core','engine_runtime','scene_highpass','scene_greenreach','scene_traversal','scene_shared','glam','anyhow'
$deps = foreach ($line in $artifacts) {
    $a = $line | ConvertFrom-Json
    if ($a.reason -eq 'compiler-artifact' -and $libs -contains $a.target.name) {
        foreach ($file in $a.filenames) {
            if ($file.EndsWith('.rlib')) {
                '--extern'
                "$($a.target.name)=$file"
            }
        }
    }
}
$previousManifest = $env:CARGO_MANIFEST_DIR
try {
    $env:CARGO_MANIFEST_DIR = (Resolve-Path apps/citadel-studio).Path
    rustc --edition 2024 -Dwarnings -O -Clto=thin -L dependency=target/release/deps @deps docs/measurements/partition-cuts.rs -o "$lab/cuts.exe"
    if ($LASTEXITCODE) { throw 'Probe build failed' }
} finally {
    $env:CARGO_MANIFEST_DIR = $previousManifest
}
& "$lab/cuts.exe" greenreach 384 125 128 134 151 173 473 474 481 483 | Set-Content -Encoding ascii "$lab/greenreach.csv"
if ($LASTEXITCODE) { throw 'Greenreach replay failed' }
& "$lab/cuts.exe" highpass 240 334 483 527 | Set-Content -Encoding ascii "$lab/highpass.csv"
if ($LASTEXITCODE) { throw 'Highpass replay failed' }
Get-Content "$lab/greenreach.csv" -Tail 3
Get-Content "$lab/highpass.csv" -Tail 3
```

[汇总 CSV](partition-cuts.csv)又按 `scene` 与 `frame` 连接当时的流送报告，加入变化锚点数、有简化的锚点数和最近切换距离。`changed_pages` 是实际静态页编号集合的对称差，两端的完整页数见 `from_pages` 和 `to_pages`。各机位的前三次采样及时间冻结条件见[图像对照](../partition-validation.md#同机位重放)。GPU 工作顺序和时域滤波可能引起小幅波动。
