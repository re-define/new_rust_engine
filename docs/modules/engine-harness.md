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
5. **完整无头评测/抓帧/闪烁审计/录屏执行器（`benchmark`、`capture`、`camera`、`graphs::capture_system_graphs`、`video`）**：承接无头基准测试主循环、收敛静帧抓取（`run_shots`）、4 组对照 16 帧亮度反转闪烁审计（`run_flicker_audit`）、系统图帧冻结导出以及 **逐帧编码与流式落盘**的原生 H.264 MP4 录制（`Mp4VideoRecorder` 首帧延迟开启 `Mp4Writer<BufWriter<File>>` 逐帧直接写盘，无需 `ffmpeg` 或 `libclang`）。

> **CI 边界红线**（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）：`engine-harness` 的依赖闭包排除 `engine-ui` 和 `gpui`，直接生产依赖排除 `engine-uaf`、`engine-assets` 与 `engine-render-core`，统一通过 `engine-runtime` 与零 Vulkan `engine-render-api` 门面采集指标。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 生产依赖**：`anyhow`、`engine-core`、`engine-render-api`、`engine-runtime`、`engine-world`、`glam`、`image`、`mp4`、`openh264`、`serde_json`。

| 源码文件 | 核心公开类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-harness/src/lib.rs) | `ensure_parent_dir`、`mib`、`p95_index` | 顶层导出、字节转 MiB 与分位数下标计算 |
| [`src/camera.rs`](../../crates/engine-harness/src/camera.rs) | `scene_view`、`prime_view`、`jitter`、`make_camera` | 共享相机视口投影、TAA 抖动与初始流送预热辅助 |
| [`src/benchmark.rs`](../../crates/engine-harness/src/benchmark.rs) + [`benchmark/{stats,report}.rs`](../../crates/engine-harness/src/benchmark/) | `WARMUP_FRAMES`、`BenchmarkOptions`、`run_benchmark` | 预热 10 帧，分别汇总 GPU、仿真和区块队列，再按工作量、世界、帧耗时、几何、光照和驻留打印结果 |
| [`src/capture.rs`](../../crates/engine-harness/src/capture.rs) + [`capture/audit.rs`](../../crates/engine-harness/src/capture/audit.rs) | `VideoTiming`、`settle_view`、`oscillation`、`run_shots`、`run_flicker_audit`、`run_video_capture` | 收敛静帧抓取、O(1)/px 三元组亮度反转闪烁审计与离线 H.264 MP4 视频录制 |
| [`src/gpu_report.rs`](../../crates/engine-harness/src/gpu_report.rs) | `gpu_report::Report`、`csv_writer` | 连续帧号校验、按 `(queue, family, kind, name, occurrence)` 建桶统计与 Top-15 GPU 耗时汇总 |
| [`src/memory_report.rs`](../../crates/engine-harness/src/memory_report.rs) | `memory_report::Report`、`summary`、`graph` | 88 列显存追踪器与帧末物理分配器内存块 JSON 导出 |
| [`src/graphs.rs`](../../crates/engine-harness/src/graphs.rs) + [`src/graphs.html`](../../crates/engine-harness/src/graphs.html) | `render_html`、`capture_system_graphs` | 冻结单帧并校验 RDG/RHI 队列一致性，生成防 `<` 注入的自包含 SVG DAG 与显存块前端 |
| [`src/stream_report.rs`](../../crates/engine-harness/src/stream_report.rs) | `stream_report::Report`、`VideoSample` | 解析视锥球体表面距离裁剪、三源统一量化目录 `Catalog` 与跨帧对称差分 |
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
- `--stream-report` 会增加 CPU 侧覆盖率扫描成本。吞吐基准和诊断采集应分开执行。`--validate-resources` 的引用与溢出计数用于检查资源生命周期，光照正确性还需结合静帧、连续帧和 GPU 场景测试判断。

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
