# `engine-harness` — 无界面评测、质量门禁与采集

- **Crate 路径**　[`crates/engine-harness`](../../crates/engine-harness/Cargo.toml)
- **实现入口**　[benchmark.rs](../../crates/engine-harness/src/benchmark.rs) · [capture.rs](../../crates/engine-harness/src/capture.rs) · [gpu_report.rs](../../crates/engine-harness/src/gpu_report.rs) · [video.rs](../../crates/engine-harness/src/video.rs)

## 职责与边界

`World layer peaks` 报告测量区间内分帧准备、发布、激活切换与退役各自的单帧耗时峰值，以及后三项的实体数峰值。各项可能来自不同帧，不能相加估算帧耗时。`blocking_flushes` 是区间内强制刷新的累计次数。

评测框架控制相机路线、预热、时钟与输出文件。运行时负责执行帧，采集端负责把读回数据与正确的帧号配对，并把失败条件返回给调用方。

## 数据流与生命周期

[巡游采样](../../crates/engine-harness/src/lib.rs)在更新日照后读取场景相机并施加同一抖动序列。视频包含路线终点，基准最后一帧停在循环回到起点之前。预热和排空的时间不计入吞吐。

启动时固定输入和采样模式，预热后按场景时钟采样。图像、计时与队列数据在相应帧完成后归档。结束需排空待回读帧，核对连续性再写最终报告。

### 采集不变量、队列验收与画质门禁

#### 帧连续性与目录身份键

- **游戏线程与区块 I/O 峰值统计**　`run_benchmark` 要求至少 1 个测量帧，在 10 帧预热、GPU 清空与缓冲初始化后开始计时。每次 `step_frame` 返回时 `CpuSimAccum` 采样 `World::last_streaming_stats`。`World cell IO` 分别报告 `peak_pending_read_bytes`（在途读取预留峰值）与 `peak_ready_bytes`（排队待发布解码载荷峰值）。两者可能取自不同帧，不可相加视作并发峰值，且不包含预热期、解码临时缓冲、构建中实体与 GPU 纹理池。
- **渲染帧号严格连续**　`gpu_report::Report::collect` 与 `memory_report::Report::record` 均维护单调期望帧号 `next: u64`，出现丢帧、乱序或窗口帧数不符立即报错。
- **输出路径**　[采集计划](../../crates/engine-harness/src/capture/outputs.rs)由预检和写入端共用。`shot_paths` 生成从零开始的静帧名。`keyframe_paths` 按视频总帧数除以六、至少一步的间隔取样，并且只包含一次末帧。`audit_paths` 先校验路线，再列出场景和四组对照各自的两张静帧、热图、可见性表，以及门禁独有的报告。[系统图](../../crates/engine-harness/src/graphs.rs)的 `output_paths` 列出两个 JSON 文件与独立 HTML。生成清单不创建文件。
- **静帧与视频预热**　[取景收敛](../../crates/engine-harness/src/capture.rs)以 RT 回执帧号记录连续静止帧。几何和虚拟纹理无新上传、无待处理 I/O，且 HLOD 无过渡行，才计入连续的 8 帧。至少预热 40 帧并等到抖动周期边界。仅在候选帧按需排空，读图时先收前一帧，不读图时收至当前帧。重复回执不累加，缺帧报错。到 304 帧仍未收敛时保留 `capped` 结果。录制每帧都核对同步读回与仿真帧号，无需启用流送 CSV。
- **跨表达逻辑放置键（`stream_report::Catalog`）**　以 `Key = ([i64; 3], [i32; 9], AssetId, AssetId)` 量化平移 $\operatorname{round}(100\,\mathbf{p})$（厘米级）与 $3\times 3$ 线性部 $\operatorname{round}(10^4\,\mathbf{M}_3)$，连同 `(mesh, material)` 唯一标识静态放置。同一物体在 authored ECS、`FastGeoStaticCluster` 与 `StaticScene` HLOD 间切换底层表达时身份键不变，从而区分合法 HLOD 切换与异常视锥内消失/弹出。

#### 对照实验与队列验收（`QueueCheck`）

- 对比画面或耗时须固定机位、分辨率、时钟、光照与重建模式；闪烁审计与像素差分保持 `--hud` 关闭。`--stream-report` 会增加 CPU 扫描开销，应与纯吞吐基准分开执行；`--validate-resources` 独立检查资源生命周期。
- `BenchmarkOptions::check_queues` 默认关闭：
  - `--check-queues standard`：排空并输出摘要后，要求测量窗口存在有效实例与主视图几何工作量、DAG 遍历溢出帧数为 0、阴影队列重试与丢弃为 0、动态光追实例丢弃为 0；
  - `--check-queues vsm`：在 `standard` 基础上额外要求 VSM 页请求、缓存命中、脏页更新与体素投影累计值均为正。刻意压低队列容量的降级实验使用普通基准模式。

[队列检查](../../crates/engine-harness/src/benchmark/queues.rs)区分同一 RT 回执中的两个帧号。实例、动态光追提交和流送工作量取当前渲染帧，DAG、VSM、光照与材质分箱取 [GPU 槽反馈](../../crates/engine-render-core/src/systems/stats.rs) 的 `feedback_frame_id`。用最后一帧预热回执确定两者间隔，随后的回执须逐帧连续且间隔不变。迟到的预热几何与缓存命中不能证明测量窗口有工作，预热尾部的遍历溢出、阴影重试和丢弃仍会使检查失败。

仅启用队列检查时，[基准入口](../../crates/engine-harness/src/benchmark.rs)在计时、重建计数、GPU 时间戳与各 CSV 结束后冻结末相机和游戏时钟，复用槽位收齐最后的反馈，当前双槽需要两次额外提交。单帧窗口也须拿到自己的 GPU 反馈。额外提交接受资源校验，完整跟踪会以 `FeedbackDrain` 标注，不进入测量汇总。普通吞吐模式保留原有流水线，不补帧，GPU 计数反映测量期间收到的历史槽样本。

#### 原生 TAA 画质门禁（`--quality-gate`）

[Studio 装配层](../../apps/citadel-studio/src/packages.rs)传入独立的 `QualityProfile` 数组，校验器拒绝未知或顺序改变的机位。门禁针对默认 `afterlight` / `meadow` 资产与 1280×720 原生 TAA（完整自动化调用见 [自动化手册](../automation.md)）。自定义相机、时钟、HUD 或渲染路径的对照实验使用 `--flicker-audit <dir>`，只报告指标，不按门禁阈值报错。

两种入口都在采集前[验证路线](../../crates/engine-harness/src/capture/flicker.rs)。路线至少有一个机位，进度在 0 到 1 之间。机位名同时用作 JSON 键与文件名的一部分，不能留空、包含路径分隔符或 Windows 非法字符，也不能与其他机位或四个对照组同名，比较时忽略大小写。[可见性审计](../../crates/engine-harness/src/capture/audit.rs)要求每个采样的 reverse-Z 为正零或不超过 1 的正有限数，非法深度直接报告样本号和可见性像素下标。

两种模式均先按作者顺序遍历场景机位（每机位预热 8 帧、采 16 帧），随后回到首机位依次执行 4 组对照（各预热 32 帧、采 16 帧）。切镜重置显示历史，模拟时间沿路线累积；冻结组时间步长为 0，运动组按 30 FPS 推进。门禁校验场景构建器、机位序列、同步回读帧号、历史起点、相机与样本数：

| 对照组 | 预热投影 | 采样投影 | 验收条件 |
| :--- | --- | --- | --- |
| `held_no_jitter` | 固定 | 固定 | 亮度反转 $> 8$ 的像素数为 0 |
| `held_jitter` | 固定 | 轮换 | 反转 $> 8$ 的像素 $\le 4$，反转 $> 22$ 的为 0 |
| `steady_jitter` | 轮换 | 轮换 | 同上，独立判定 |
| `steady_motion` | 轮换 | 轮换 | 每对相邻帧全图亮度平均绝对差 $\ge 0.25$ 且 $\ge 2\times$ 本轮同相位 `steady_jitter`；反转计数仅用于定位运动与遮挡 |

- **亮度与反转定义**　按 RGBA8 的 RGB 通道计算 Rec.709 亮度（0–255）。连续 3 帧中仅两次变化方向相反时计入反转，振幅取两次变化绝对值的较小者，每像素取最强一次（8 / 22 分档依据见 [验证记录](../validation.md)）。
- **曝光、对比度与几何覆盖**　所有组每帧须至少 10% 像素具有有效几何深度。冻结组须满足参考机位均值与标准差。运动组与作者机位采用宽范围（均值 10–245，标准差 15–128）：

| 冻结参考机位 | 平均亮度 | 亮度标准差 |
| :--- | ---: | ---: |
| Afterlight `market` | 48–72 | 45–70 |
| Meadow `summer_hero` | 148–172 | 55–78 |

- **相机与游戏时间**　`progress` 只控制轨迹机位。`quality.json` 的 `sample_game_s` 为首末采样帧的实际游戏结束时间（秒）。16 个样本跨 15 个间隔，冻结组必须保持时钟，动态组按 30 Hz 推进 0.5 秒。Meadow 的 `summer_hero`、`autumn_hero` 和 `winter_hero` 沿用相机轨迹的机位名，短序列不会经历完整换季。变色、积雪和夏季恢复另用[游戏时钟驱动的 GPU 回归](engine-gpu-tests.md)验收。
- **投影抖动与防停帧验证**　固定投影与轮换投影分别要求 0 个和 8 个不同非零采样偏移。冻结组比较相邻帧 reverse-Z 深度变化比例 `depth_change_fraction`（忽略相邻正深度仅 1 ULP 的舍入差异，保留零深度与几何间变化，不计绘制槽重排。原始位变化记录于 `depth_bit_change_fraction`）：固定投影须 $< 1\%$，轮换投影须 $\ge 1\%$。`held_jitter` 与 `steady_jitter` 同时要求每对相邻颜色帧亮度平均绝对差 $> 0$，防止颜色回读停滞。
- **报告与纯 CPU 负例验证**　门禁在判定失败前写出 `quality.json`（含 `passed`、`failures`、`limits` 与按机位索引的 `cases`）及 `frame8_*.png`、`frame9_*.png`、`heatmap_*.png`、`visibility_*.csv`。`cargo test -p engine-harness capture::quality` 在纯 CPU 上验证单像素反转、黑屏、空深度、深度舍入、伪抖动、重复帧、静止运动组与遗漏对照组等失败条件。

### 读懂诊断结果

- [流送报告](../../crates/engine-harness/src/stream_report.rs)分别记录中心和包围球与视锥相交的物体。高楼或悬挑物中心可能在画外，球相交只代表可能覆盖。[可见简化误差](../../crates/engine-harness/src/stream_report/catalog.rs)按几何误差乘像素焦距、除以相机到 AABB 的最近距离取最大值，分母有正下限。不得把异步旧帧的统计配给当前镜头。
- [系统图](../../crates/engine-harness/src/graphs.html)隐藏停用节点时，沿本帧依赖查找最近活跃前驱并删除可传递推导的边，跨帧边单列。
- [视频封装](../../crates/engine-harness/src/video.rs)将 OpenH264 的参数集写入 `avcC`，用 IDR 标记同步样本。轨道时基为 `fps × 1000`，单帧 1000 个刻度。必须调用 `finish` 完成索引并检查最后一次刷盘。
## 修改与扩展

新增指标时写清采样端、单位、预热剔除规则与缺样处理。新增质量阈值需先保留可复跑的正反例，再把失败信息写入机器可读报告，避免只输出日志。

从[帧号与队列](../../crates/engine-harness/src/benchmark/queues.rs)、[闪烁审计](../../crates/engine-harness/src/capture/flicker.rs)、[GPU 统计](../../crates/engine-harness/src/gpu_report.rs)或[内存报告](../../crates/engine-harness/src/memory_report.rs)定位采集方。
## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-harness`。

排查帧归属时先看 `benchmark::queues` 的单帧窗口、尾帧溢出、重复与缺失回执测试，以及 `capture::tests` 的候选帧前上传用例。真机可在已构建的 Studio 上用 `--scene afterlight --benchmark 1 --check-queues standard --validate-resources` 验证短窗口，核对 `GPU feedback` 行的末帧号和额外提交数。

运行 CPU 测试后用 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu` 核对报告中的场景、分辨率和失败项。吞吐、校验、录制和 GPU 时间戳分次采集。

参阅 [citadel-studio](citadel-studio.md)。
