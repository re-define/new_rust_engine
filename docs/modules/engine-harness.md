# `engine-harness` 模块技术文档

> **架构层级**：Layer 4 — 无头（Headless）GPU/显存/流送剖析报表、交互式系统图 HTML 导出与原生 H.264 MP4 录制框架  
> **物理路径**：[`crates/engine-harness/`](../../crates/engine-harness/)

---

## 1. 模块定位与核心职责

`engine-harness` 位于 `engine-runtime`、`engine-render-api` 与 `engine-world` 之上，无 `engine-ui` 或 `gpui` 传递依赖，且不直接依赖 `engine-uaf`、`engine-assets` 或 `engine-render-core`，专职承载无窗口自动化评测、可复现诊断导出与 OpenH264 原生视频录制能力：

1. **多队列 GPU 时间戳剖析与分位数聚合（`gpu_report`）**：按硬件队列、命令族与帧内出现次序（1-based `occurrence`）聚合每个 GPU Pass 的均值 / P95 / 峰值耗时。
2. **88 列帧对齐显存与流送池追踪及堆布局快照（`memory_report`）**：统一输出驱动预算、14 类 `MemoryClass` 实时/峰值分配、RDG 瞬态别名节省及 NDAG/SVT/VSM 物理页池状态。
3. **零外链单文件交互式系统图与显存块检查器（`graphs` + `graphs.html`）**：生成带严格 CSP (`default-src 'none'`) 的离线 HTML，支持 World ECS、Render ECS、GPU RDG、RHI 硬件批与物理显存块五维交互检视。
4. **图像无关的逻辑静态放置流送与 HLOD 覆盖率审计（`stream_report`）**：在解析相机视锥内对 authored ECS 实体、`FastGeo` 页与 `StaticScene` HLOD 树割做跨帧对称差分，精准捕获流送漏载、表达跳变与最大可见像素误差。
5. **无头评测、抓帧和录屏**。提供基准测试、收敛静帧（`run_shots`）、闪烁诊断（`run_flicker_audit`）、画质门禁（`run_quality_gate`）和系统图冻结导出。`Mp4VideoRecorder` 从首帧开始逐帧编码，使用 `Mp4Writer<BufWriter<File>>` 写入原生 H.264 MP4。

> **本地边界检查**（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）：`engine-harness` 的依赖闭包排除 `engine-ui` 和 `gpui`，直接生产依赖排除 `engine-uaf`、`engine-assets` 与 `engine-render-core`，统一通过 `engine-runtime` 与零 Vulkan `engine-render-api` 门面采集指标。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：`anyhow`、`engine-core`、`engine-render-api`、`engine-runtime`、`engine-world`、`glam`、`image`、`mp4`、`openh264`、`serde_json`。

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-harness/src/lib.rs) | `ensure_parent_dir`、`mib`、`p95_index` | 顶层导出、字节转 MiB 与分位数下标计算 |
| [`src/camera.rs`](../../crates/engine-harness/src/camera.rs) | `scene_view`、`prime_view`、`jitter`、`make_camera` | 共享相机视口投影、TAA 抖动与初始流送预热辅助 |
| [`src/benchmark.rs`](../../crates/engine-harness/src/benchmark.rs) + [`benchmark/stats.rs`](../../crates/engine-harness/src/benchmark/stats.rs)（[`sim.rs`](../../crates/engine-harness/src/benchmark/stats/sim.rs)）+ [`benchmark/report.rs`](../../crates/engine-harness/src/benchmark/report.rs)（[`geometry.rs`](../../crates/engine-harness/src/benchmark/report/geometry.rs)、[`lighting.rs`](../../crates/engine-harness/src/benchmark/report/lighting.rs)） | `WARMUP_FRAMES`、`BenchmarkOptions`、`run_benchmark` | 预热 10 帧，分别汇总 GPU、仿真和区块队列，再按工作量、世界、帧耗时、几何、光照和驻留打印结果 |
| [`benchmark/queues.rs`](../../crates/engine-harness/src/benchmark/queues.rs) | `QueueCheck` | 对完整测量窗口的退休帧汇总检查丢弃、溢出与 VSM 实际工作量 |
| [`src/capture.rs`](../../crates/engine-harness/src/capture.rs) | `VideoTiming`、`settle_view`、`run_shots`、`run_video_capture` | 收敛静帧与离线 H.264 MP4 视频录制 |
| [`capture/flicker.rs`](../../crates/engine-harness/src/capture/flicker.rs)、[`audit.rs`](../../crates/engine-harness/src/capture/audit.rs)、[`quality.rs`](../../crates/engine-harness/src/capture/quality.rs) | `run_flicker_audit`、`oscillation`、`run_quality_gate` | 共享时域采集、每像素保留最强反转的三帧数据，按场景检查画面与时域稳定性 |
| [`src/gpu_report.rs`](../../crates/engine-harness/src/gpu_report.rs) | `gpu_report::Report`、`csv_writer` | 连续帧号校验、按 `(queue, family, kind, name, occurrence)` 建桶统计与 Top-15 GPU 耗时汇总 |
| [`src/memory_report.rs`](../../crates/engine-harness/src/memory_report.rs) | `memory_report::Report`、`summary`、`graph` | 88 列显存追踪器与帧末物理分配器内存块 JSON 导出 |
| [`src/graphs.rs`](../../crates/engine-harness/src/graphs.rs) + [`src/graphs.html`](../../crates/engine-harness/src/graphs.html) | `render_html`、`capture_system_graphs` | 冻结单帧并校验 RDG/RHI 队列一致性，生成防 `<` 注入的自包含 SVG DAG 与显存块前端 |
| [`src/stream_report.rs`](../../crates/engine-harness/src/stream_report.rs) + [`stream_report/catalog.rs`](../../crates/engine-harness/src/stream_report/catalog.rs) | `stream_report::Report`、`VideoSample` | 解析视锥球体表面距离裁剪、三源统一量化目录 `Catalog` 与跨帧对称差分 |
| [`src/video.rs`](../../crates/engine-harness/src/video.rs) | `Mp4VideoRecorder` | 偶数 16 位分辨率校验、OpenH264 软编码、解析 Annex-B，直接读取编码器 NAL 单元并逐帧写入 ISO-BMFF |

---

## 3. 核心数据结构与接口契约

1. **游戏线程与流送测量**。`run_benchmark` 要求至少一个测量帧。10 帧预热、GPU 清空和采样缓冲初始化完成后开始计时。在每次 `step_frame` 返回时，`CpuSimAccum` 从当前 `World::last_streaming_stats` 采样。`World cell IO` 单独输出 `peak_pending_read_bytes`（在途读取的预留字节峰值）和 `peak_ready_bytes`（排队待发布的解码载荷字节峰值）。两个峰值可能属于不同的帧，因此不能相加当作并发内存峰值。它们不包含预热期、解码临时缓冲、构建中的实体或 GPU 纹理流送池。原有摘要和 CSV 列保持不变。
2. **严格渲染帧连续性契约**：`gpu_report::Report::collect` 与 `memory_report::Report::record` 均维护单调期望帧号 `next: u64`，一旦检测到丢帧或乱序重复帧立即 `bail!`，并在 `finish()` 中校验采集总帧数与请求窗口完全一致。
3. **跨表达稳定逻辑放置键（`stream_report::Catalog`）**：
   - `Key = ([i64; 3], [i32; 9], AssetId, AssetId)`：将世界平移按厘米级量化 $\operatorname{round}(100\,\mathbf{p})$、$3\times 3$ 旋转缩放线性部按 $10^{-4}$ 量化 $\operatorname{round}(10^4\,\mathbf{M}_3)$，连同 `(mesh, material)` 构成唯一身份键。
   - 因此当同一静态建筑在 authored ECS 实体、`FastGeoStaticCluster` 与 `StaticScene` HLOD 聚合叶源之间切换底层宿主时，其逻辑身份键保持不变，审计器能精确区分“合法的 HLOD 表达切换”与“非预期的视锥内流送消失/弹出”。

---

### 3.1 对照测试

- 比较画面或帧耗时时应固定镜头、分辨率、时钟、光照和重建模式。静帧和录屏会包含自定义 HUD 与已启用的诊断图元。闪烁审计和像素差分时保持 `--hud` 关闭，避免变化的时间读数进入对比区域。
- `--stream-report` 会增加 CPU 侧覆盖率扫描成本。吞吐基准和诊断采集应分开执行。`--validate-resources` 检查资源生命周期，与队列计数和画质判定独立。
- `BenchmarkOptions::check_queues` 默认关闭。`--check-queues standard` 在排空并打印摘要后，要求有实例及实际主视图几何工作量、DAG 溢出帧数为零、阴影队列重试和丢弃为零、动态光追实例丢弃为零。`--check-queues vsm` 额外检查页请求、缓存命中、脏页更新、体素投影累计值均为正。刻意压限的实验使用普通基准模式。

### 3.2 原生 TAA 画质门禁

使用同一版 Release 宿主、默认场景资产和 1280×720 原生 TAA。分别启动新进程，给每次采集使用独立目录。自定义相机、时钟、HUD 和渲染路径的对照实验仍用 `--flicker-audit <dir>`，该命令报告指标，不按画质阈值返回失败。

```powershell
$run = "target/tmp/quality-$([guid]::NewGuid())"
foreach ($scene in 'afterlight', 'meadow') {
    .\target\release\citadel-studio.exe --scene $scene --quality-gate "$run/$scene"
    if ($LASTEXITCODE -ne 0) { throw "Quality gate failed for $scene" }
}
```

两种模式先按作者顺序跑完场景机位，每个机位预热 8 帧，再采 16 帧。随后回到首个机位，依次执行下表四组对照，各预热 32 帧、采集 16 帧。切镜重置显示历史，模拟时间按路线累积。冻结组的游戏时间步长为零，运动组以 30 FPS 推进模拟。采集检查同步回读帧号、历史起点、相机和时间步长。门禁还核对场景构建器、机位序列和各组样本数。

| 对照组 | 预热投影 | 采样投影 | 验收条件 |
| --- | --- | --- | --- |
| `held_no_jitter` | 固定 | 固定 | 不得有反转超过 8 的像素 |
| `held_jitter` | 固定 | 轮换 | 反转超过 8 的像素最多 4 个，超过 22 的为零 |
| `steady_jitter` | 轮换 | 轮换 | 同上，单独判定 |
| `steady_motion` | 轮换 | 轮换 | 每对相邻帧的全图亮度平均绝对差至少为 0.25，且至少是本轮 `steady_jitter` 相同采样区间的两倍。反转数只用于定位运动和遮挡 |

亮度按 RGBA8 的 RGB 通道用 Rec.709 权重计算，范围为 0 至 255。连续三帧中，只有两次亮度变化方向相反才记录反转，振幅取两次变化绝对值的较小者。每个像素只计最强一次。超过 8 和 22 的分档沿用[历史对照](../validation.md#交付版的固定机位复测)，限制 4 个中等反转为少量孤立波动留出余量。冻结组每帧还要检查平均亮度与标准差，防止黑屏、灰屏或整体曝光异常通过。

| 冻结机位 | 平均亮度 | 亮度标准差 |
| --- | ---: | ---: |
| Afterlight `market` | 48–72 | 45–70 |
| Meadow `summer_hero` | 148–172 | 55–78 |

运动组及场景作者机位使用宽范围检查，平均亮度为 10–245，标准差为 15–128。所有组每帧至少 10% 的像素须有几何深度。固定投影和轮换投影分别要求 0 和 8 个不同的非零采样偏移。为确认抖动到达 GPU，还比较冻结组相邻帧的 reverse-Z。固定投影发生深度变化的像素占比须低于 1%，轮换投影须达到 1%。`depth_bit_change_fraction` 保留原始位变化比例。`depth_change_fraction` 用于判定，忽略相邻正深度间仅 1 ULP 的舍入差异。几何与零深度背景之间的变化始终计入，绘制槽编号重排不计入。

`held_jitter` 和 `steady_jitter` 还要求每对相邻颜色帧的亮度平均绝对差大于零，避免深度更新掩盖颜色回读停滞。静止场景仅靠抖动就可能超过运动组的绝对下限，因此 `steady_motion` 还与同轮预热完毕的静止组逐对比较，避免一次闪光掩盖其余帧静止。

`quality.json` 中的 `passed` 和 `failures` 给出结论与原因，`limits` 记录阈值。`cases` 按机位名索引，包含首个渲染帧号、逐帧亮度和深度统计、反转计数、峰值像素与三帧片段的末帧序号。采样序号从 0 开始。可对照 `frame8_*.png`、`frame9_*.png`、`heatmap_*.png` 和 `visibility_*.csv` 定位。门禁在判定画质失败前写出报告和证据。采集异常会保留已完成的组并返回失败。运行脚本须检查退出码，缺失或损坏的报告不能作为通过凭据。

用 `cargo test -p engine-harness capture::quality` 可在 CPU 上验证单像素反转、黑屏、空深度、深度舍入、固定投影伪装成抖动、重复颜色帧、仅有抖动的运动组和遗漏对照组等失败条件。GPU 真机路线另跑。此门禁覆盖参考机位的时域稳定性和整体亮度，局部遮挡、拖影与材质正确性仍由专项测试和关键帧对照验证。

## 4. 核心算法与数学公式

### 4.1 解析视锥球面距离与可见有损 HLOD 像素误差（`stream_report.rs`）

设相机视点为 $\mathbf{e}$，正交标架为 $(\mathbf{R}, \mathbf{U}, \mathbf{F})$（其中 $\mathbf{F} = \operatorname{normalize\_or}(\mathbf{t} - \mathbf{e},\ -\hat{\mathbf{z}})$；当 $|F_y| > 0.999$ 垂直俯视/仰视时自动将参考上向量从 $+\hat{\mathbf{y}}$ 切换为 $+\hat{\mathbf{z}}$，彻底消除极点叉乘 `NaN` 奇点），半视场切线 $t_y = \tan(\text{fov}_y / 2)$、$t_x = t_y \cdot \text{aspect}$，像素焦距 $f_{\text{px}} = \frac{H}{2 t_y}$。对包围球 $(\mathbf{c}, r)$，记 $\boldsymbol{\Delta} = \mathbf{c} - \mathbf{e}$、轴向深度 $z = \boldsymbol{\Delta}\cdot\mathbf{F}$，保守球-视锥相交判据为：

$$
z + r \ge z_{\text{near}} \;\land\; |\boldsymbol{\Delta}\cdot\mathbf{R}| \le z t_x + r\sqrt{1 + t_x^2} \;\land\; |\boldsymbol{\Delta}\cdot\mathbf{U}| \le z t_y + r\sqrt{1 + t_y^2}
$$

命中时取最近球面距离 $d_{\text{surf}} = \max(0, \|\boldsymbol{\Delta}\|_2 - r)$（避免高塔轴心在画面外而塔身在画面内时的漏检）。跨帧比较 `(current, previous)` 与 `(previous, current)` **统一使用当前帧视锥 `view`**，从而排除正常相机平移将物体移出屏幕的干扰，仅捕获真实视锥内增删异常。对处于有损简化 HLOD 聚合节点（AABB $[\mathbf{b}_{\min}, \mathbf{b}_{\max}]$，几何误差 $e$ 米）的可见放置，计算最大屏幕像素误差：

$$
d_{\min} = \bigl\|\mathbf{e} - \operatorname{clamp}(\mathbf{e}, \mathbf{b}_{\min}, \mathbf{b}_{\max})\bigr\|_2, \qquad
\varepsilon_{\text{px},\max} = \max \frac{e \cdot f_{\text{px}}}{\max(d_{\min}, \varepsilon)}
$$

### 4.2 系统图停用节点穿透投影与传递约简（`graphs.html`）

当用户在可视化前端隐藏本帧被跳过的系统节点（`skipped == true`）时，`project(g, ids)` 沿帧内边（`!e.next_frame`）执行反向 DFS 穿透所有非活跃中间节点，搜集每个活跃节点的最近活跃前驱集合 `sources`（保持因果连通性不断链），随后基于记忆化可达集 `ancestors(q)` 删去满足 $\exists q \in \text{sources}: u \in \text{ancestors}(q)$ 的冗余传递边（Transitive Reduction），使简化后的 DAG 清晰可读。

### 4.3 OpenH264 NAL 单元与流式 AVCC MP4 封装（`video.rs`）

录屏逐个读取 OpenH264 返回的图层与 `nal_unit` 切片，去掉 3 或 4 字节 Annex-B 起始码。SPS 和 PPS 进入 `avcC`，AUD 跳过，IDR 标记同步样本。图像单元前置 4 字节大端长度再写入样本。收到参数集之前暂存的样本与之后的实时样本共用 `write_frame`，轨道时基为 `fps × 1000`，每帧时长为 1000。`finish` 写入 `moov` 并显式刷新缓冲区，向调用方传播最终写盘错误。回归测试通过 MP4 读取器核对样本计数、时间戳、首帧同步标志和 AVCC 图像单元。
