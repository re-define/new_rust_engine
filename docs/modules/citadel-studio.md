# `citadel-studio` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`citadel-studio`（仓库路径 `apps/citadel-studio/`）是 `NewRustEngine` 整个工作区**唯一的顶层可执行二进制组装入口（Composition Root）**。它是全工程中唯一同时链接引擎运行时（`engine-runtime`）、交互式界面（`engine-ui`）、硬件超分重建插件（`render-ngx`，通过可选 feature `dlss = ["render-ngx/sdk"]` 启用）以及全部内置场景包（`scene-afterlight`、`scene-kovir`）的终端应用。

通过统一的强校验 CLI 调度器，`citadel-studio` 承担八大运行与工程管线职责：

1. **统一 CLI 参数解析与前置校验**：借助表驱动 `enum_arg` 与顺序无关重建选项解析，在初始化 Vulkan 设备或加载任何场景之前拦截全部冲突参数、非法尺寸与重复输出路径。
2. **交互式 GPUI Studio 宿主（默认模式）**：在 OS 主线程启动 `engine-ui::launch_gpui_studio` 并安全构造 `PreparedSurface`，将其移交后台 `engine-game-thread` 驱动零阻塞实时 Vulkan 1.3 呈现，支持 `F` 切换巡游/自由相机、`P` 暂停与 `N` 确定性单步调试。
3. **零回读多帧流水线基准测试（`--benchmark <frames>`）**：10 帧预热后剥离一切 GPU $\to$ CPU 像素回读，以严格对齐帧号的流水线统计器量化墙钟吞吐、9 阶段 CPU 均值/P95、Hi-Z / NDAG / VSM / MegaLights / GI / SVT / Sync2 屏障折叠，并可选导出逐帧 GPU 时间戳、VRAM 内存与视锥覆盖 CSV。
4. **多机位静帧截图与视觉闪烁回归审计（`--shots` / `--flicker-audit`）**：基于流式收敛预热与 Rec.709 相对亮度公式实现像素级三帧振荡反转检测，关联反 Z 深度与几何类别生成热力图与 CSV 诊断。
5. **零外部依赖原生 H.264 MP4 视频录制（`--record-video`）**：内嵌 `openh264` 编码器与纯 Rust `mp4` ISO-BMFF 封装器，直接将 GPU 回读 RGBA8 编码为标准 `.mp4` 并实时监控帧间亮度/暗区跳变。
6. **CPU + GPU + RHI 全系统图冻结导出（`--system-graphs`）**：在指定帧同时冻结 `WorldSystemGraph`、`RenderSystemGraph`、RDG 物理内存报告与实际 RHI 队列提交记录，输出 `world.json`、`render.json` 与自包含交互式 `systems.html`。
7. **离线 `.ndag` 与 `.vtex` 资产烘焙（`--bake-dags`）**：按内容哈希跨场景去重，多核并行烘焙 CRC32 校验的 NDAG v12 簇/体素几何缓存与 7 槽位压缩虚拟纹理，并输出 `mesh_costs.csv`。
8. **二进制场景分块包导出与全局追踪/资源验证**：支持 `--cook-cells` 导出 `static.rpack` + `.wcell` 二进制包，并横跨所有运行时模式统一接入 Chrome Trace（`--trace`）与 Vulkan 资源/屏障生命周期审计（`--validate-resources` / `--resource-report`）。

---

## 2. 代码架构与真实文件布局

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../apps/citadel-studio/Cargo.toml) | 应用清单与 `dlss` 特性 | 唯一同时链接 `engine-runtime`、`engine-ui`、`render-ngx`、`scene-afterlight`、`scene-kovir`、`openh264`、`mp4`、`image` 的顶层二进制 |
| [build.rs](../../apps/citadel-studio/build.rs) / [windows.manifest](../../apps/citadel-studio/windows.manifest) | MSVC 构建脚本与清单 | 在 Windows MSVC 目标嵌入 Common-Controls v6 清单 |
| [src/main.rs](../../apps/citadel-studio/src/main.rs) | `main`、`p95_index`、`mib`、`ensure_parent_dir` | 顶层入口：解析 `Options`、构建 `SceneRegistry`、配置 `Trace`/`ResourceValidation`、分发 10 种 `Mode` 并在收尾导出追踪与资源验证报告 |
| [src/cli.rs](../../apps/citadel-studio/src/cli.rs) | `Options`、`Mode`、`BenchmarkOptions`、`Timing`、`enum_arg`、`validate_and_finalize`、`finalize_reconstruction` | 统一 CLI 解析器、枚举表匹配、互斥模式校验、输出路径去重与 DLSS/DLAA/RR 组合合法化 |
| [src/cli/tests.rs](../../apps/citadel-studio/src/cli/tests.rs) | CLI 完整单测套件 | 覆盖 50+ 非法参数拦截、输出路径冲突检测、顺序无关重建选项与独立渲染后端组合 |
| [src/packages.rs](../../apps/citadel-studio/src/packages.rs) | `StudioScene`、`StudioRun`、`catalog`、`resolve_root`、`resolve_scene`、`load_offscreen` | 场景装配根（注册 `afterlight` 与 `kovir`）、路径解析、`EngineConfig` 组装（挂接 `render_ngx::create` 与 `assets/baked_dag`） |
| [src/camera.rs](../../apps/citadel-studio/src/camera.rs) | `prime_view`、`jitter`、`make_camera` | 初始流式视锥预热、Halton/TAA 抖动相位生成与 `CameraSnapshot` 构造 |
| [src/interactive.rs](../../apps/citadel-studio/src/interactive.rs) | `run_interactive_studio` | 交互式宿主：创建 `UiBridge`、主线程 `prepare_surface` 移交后台 `engine-game-thread`、处理 `P`/`N` 暂停单步与相机输入路由 |
| [src/benchmark.rs](../../apps/citadel-studio/src/benchmark.rs) | `run_benchmark`、`WARMUP_FRAMES` | 10 帧预热 + 零回读多帧流水线压测主循环、重建评估完整性断言与多报告联采 |
| [src/benchmark/stats.rs](../../apps/citadel-studio/src/benchmark/stats.rs) | `RenderAccum`、`CpuSimAccum` | 严格校验帧号连续性的 GPU/RDG/Hi-Z/NDAG/VSM/MegaLights/GI 渲染累加器与 9 阶段 CPU/UAF/流式统计累加器 |
| [src/benchmark/report.rs](../../apps/citadel-studio/src/benchmark/report.rs) | `print_header`、`print_summary`、`print_lighting_summary` | 输出墙钟 FPS、均值/P95 分阶段耗时、Sync2 屏障折叠、Hi-Z 剔除率、VSM 命中率、光照与显存全景汇总 |
| [src/capture.rs](../../apps/citadel-studio/src/capture.rs) | `luma`、`settle_view`、`shots`、`run_flicker_audit`、`run_video_capture` | 流式收敛预热、静帧 PNG 导出、16 帧闪烁回归审计与带时域亮度监控的视频录制 |
| [src/capture/audit.rs](../../apps/citadel-studio/src/capture/audit.rs) | `Audit`、`Track`、`Sample`、`Kind`、`input_pixel` | 逐像素恒定内存三帧亮度反转检测、超分输入输出像素对齐、反 Z 深度解码与热力图/CSV 导出 |
| [src/video.rs](../../apps/citadel-studio/src/video.rs) | `Mp4VideoRecorder`、`split_annex_b_nals`、`validate_format` | OpenH264 编码、Annex-B 到 AVCC 转换（提取 SPS/PPS、标记 IDR 同步帧）与 ISO-BMFF `.mp4` 封装 |
| [src/bake.rs](../../apps/citadel-studio/src/bake.rs) | `run_bake_dags`、`bake_mesh` | 跨场景内容哈希去重、多核并行烘焙 `.ndag` v12 与 7 槽位 `.vtex` 虚拟纹理、导出 `mesh_costs.csv` |
| [src/graphs.rs](../../apps/citadel-studio/src/graphs.rs) / [src/graphs.html](../../apps/citadel-studio/src/graphs.html) | `graphs::run`、`html` | 冻结单帧导出 `world.json`、`render.json` 与 XSS 安全转义的交互式 `systems.html` |
| [src/gpu_report.rs](../../apps/citadel-studio/src/gpu_report.rs) | `gpu_report::Report`、`Samples` | 逐帧逐队列逐 Pass GPU 硬件时间戳 CSV 导出与 Top-15 Pass 均值/P95/Max 汇总 |
| [src/memory_report.rs](../../apps/citadel-studio/src/memory_report.rs) | `memory_report::Report`、`summary`、`graph` | 统一 Schema 的全 `MemoryClass::ALL` VRAM 逐帧 CSV、堆预算压力摘要与分配块清点 JSON |
| [src/stream_report.rs](../../apps/citadel-studio/src/stream_report.rs) | `stream_report::Report`、`View`、`Catalog` | 图像无关的视锥逻辑放置覆盖审计（检测 HLOD 替换、未就绪页与视频帧覆盖对齐） |
| 集成测试套件 | [src/capture/tests.rs](../../apps/citadel-studio/src/capture/tests.rs) 及 `src/capture/tests/{blocks,continuity,dispatch,ndag,optics*}.rs` | 端到端 GPU 回归测试：覆盖静态分块、连续性、Pico 角色调度、NDAG 光栅与多类光学/重构验证 |

---

## 3. 核心算法原理与数学公式

### 3.1 统一 CLI 解析（`enum_arg`）与顺序无关重建决策

`cli.rs` 采用零宏泛型辅助函数 `enum_arg<T: Copy>(args, flag, choices)` 将所有枚举参数（云、雾、阴影、直接光、GI、降噪、抗锯齿、反射/透射、Hi-Z 层级等）集中映射至 `(str, T)` 静态切片，拒绝以 `--` 开头的值错位，并在错误时自动拼接全部合法候选值。

对于抗锯齿与硬件重建（`--aa taa|dlaa|dlss`、`--dlss-quality`、`--denoise temporal|off|rr`），`finalize_reconstruction` 按顺序无关矩阵求解最终 `ReconstructionRequest { mode, quality }`：
- 显式 `--aa taa` 与 `--denoise rr` 或 `--dlss-quality` 互斥；`--aa dlaa` 锁定原生分辨率禁止指定 `--dlss-quality`；
- 当存在 `rr` 标志时 `mode = RayReconstruction`；否则若开启上采样或 `dlaa` 则 `mode = SuperResolution`，其余为 `Native`。

所有输出文件（视频、GPU profile、内存报告、流式报告、Trace、资源报告）在 `validate_distinct_outputs` 中统一做 `canonicalize`（Windows 下转 ASCII 小写）去重，杜绝多报告覆写同一文件。

### 3.2 零回读流水线基准统计与 P95 / 吞吐效率公式（`benchmark/{stats,report}.rs`）

基准测试在完成 `WARMUP_FRAMES = 10` 帧预热并调用 `engine.flush_gpu()` 排空 GPU 队列后启动高精度计时器 `t0`，随后连续推进 $N$ 帧无回读渲染（`readback_rgba = false`），最后再次调用 `engine.flush_gpu()` 确保所有在途帧在 GPU 全部落盘后再停止计时得到墙钟耗时 $T_{\text{wall}}$。

由于 GT 与 RT 存在 1 帧流水线重叠，`step_frame` 在第 $f$ 次迭代返回的是帧 $f-1$ 的 `RenderThreadMetrics`；因此主循环在 $f > 0$ 时记录索引 $f - 1$，并在最终 `flush_gpu()` 后补录 `render_thread.latest_metrics()` 作为索引 $N - 1$，同时强制断言每一帧都满足 `metrics.frame_id == first_frame + index && metrics.gpu_memory.frame_id == expected`，从根源上杜绝混入预热帧或漏记尾帧。

核心统计指标公式如下：

1. **墙钟吞吐与平均帧耗时**：

$$
\text{FPS}_{\text{wall}} = \frac{N}{T_{\text{wall}}}, \qquad \overline{t}_{\text{frame}} = \frac{1000 \cdot T_{\text{wall}}}{N}\text{ ms}
$$

2. **上取整 P95 分位数索引（`main.rs::p95_index`）**：对升序排列的长度 $n$ 样本序列（用于 9 个 CPU 阶段、UAF 评估计数及 GPU 队列/Pass 耗时）：

$$
i_{\text{P95}}(n) = \max\!\left(\left\lceil \frac{95\,n}{100} \right\rceil - 1,\; 0\right)
$$

3. **关键管线效率比率（`benchmark/report.rs`）**：

$$
\eta_{\text{HiZ}} = \frac{\max(C_{\text{p1}} - R_{\text{p2}},\, 0)}{V_{\text{frustum}}} \times 100\%, \qquad
\eta_{\text{cl-HiZ}} = \frac{\max(C_{\text{cl}} - R_{\text{cl}},\, 0)}{P_{\text{p1}} + C_{\text{cl}}} \times 100\%
$$

$$
\eta_{\text{VSM}} = \frac{H_{\text{VSM}}}{Q_{\text{VSM}}} \times 100\%, \qquad
\eta_{\text{swZ}} = \frac{E_{\text{rej}}}{E_{\text{rej}} + T_{\text{traced}}} \times 100\%, \qquad
\eta_{\text{wc}} = \frac{H_{\text{wc}}}{\max(L_{\text{wc}}, 1)} \times 100\%
$$

### 3.3 Rec.709 亮度公式、流式收敛预热与三帧振荡闪烁检测（`capture.rs` & `capture/audit.rs`）

1. **Rec.709 相对亮度公式（`0..=255` 标度）**：视频时域监控与逐像素闪烁审计统一以 ITU-R BT.709 亮度权重计算像素明度：

$$
Y = 0.2126\,R + 0.7152\,G + 0.0722\,B
$$

2. **流式收敛预热（`settle_view`）**：在拍摄静帧或启动视频录制前，于零仿真步进模式（`FrameInput::WARMUP`，首帧附带 `.with_camera_cut()`）下循环推进 $f \in [1, 304]$，仅当几何页上传、几何 I/O 在途、SVT 瓦片上传、SVT I/O 在途及静态块过渡行全为零的静默计数达到 `QUIET = 8` 帧、且 $f \ge 40$ 恰好对齐抖动周期 `jitter_phases()` 时才触发最终回读，确保资产池彻底稳定后再采样。

3. **恒定空间三帧亮度反转闪烁检测器（`Audit` / `Track`）**：`--flicker-audit` 对场景所有 `audit_shots` 以及 4 组基准对照（`held_no_jitter`、`held_jitter`、`steady_jitter`、`steady_motion`）连续录制 16 帧 RGBA8 + 64 位可见性缓冲。每个输出像素维护仅占常量空间的滑窗状态 `Track`，对任意连续三帧亮度 $(Y_{f-2}, Y_{f-1}, Y_f)$ 计算左右一阶差分：

$$
\Delta_L = Y_{f-1} - Y_{f-2}, \qquad \Delta_R = Y_f - Y_{f-1}
$$

仅当出现符号反转（$\Delta_L \cdot \Delta_R < 0$，即真实来回闪烁而非单调亮暗过渡）时判定为一次振荡，定义振荡幅值并记录全局峰值及对应三帧可见性三元组：

$$
A_f = \min\bigl(|\Delta_L|,\; |\Delta_R|\bigr), \qquad
A_{\max} = \max_{\substack{f \ge 2 \\ \Delta_L \cdot \Delta_R < 0}} A_f
$$

当启用超分导致输出分辨率 $(W_{\text{out}}, H_{\text{out}})$ 大于可见性缓冲输入分辨率 $(W_{\text{in}}, H_{\text{in}})$ 时，`input_pixel` 按像素中心对齐公式映射至最近输入纹素，并由高 32 位反 Z 位模式 $z_{\text{rev}}$ 解码视图深度与低 32 位高两位解码几何类型（`0=Cluster, 1=Brick, 2/3=Mesh`，当 $z_{\text{rev}} \le 0$ 时为 `Sky`）：

$$
u(v) = \left\lfloor \frac{(2v + 1)\,N_{\text{in}}}{2\,N_{\text{out}}} \right\rfloor, \qquad
d_{\text{view}} = \begin{cases} \dfrac{z_{\text{near}}}{z_{\text{rev}}}, & z_{\text{rev}} > 0 \\ +\infty, & z_{\text{rev}} \le 0 \end{cases}
$$

输出报告以 $A_{\max} > 8/255$ 统计振荡像素占比、$A_{\max} > 22/255$ 统计严重闪烁像素占比并核查其中几何类别切换数（`crossed`），同时导出 `visibility_<label>.csv`、热力图 `heatmap_<label>.png`（$A_{\max} > 6$ 着红橙警示色）及第 8/9 帧对照 PNG。

4. **视频录制时域跳变监测（`run_video_capture`）**：每帧按步长 17 抽取像素计算全屏平均亮度 $\bar{Y}_f$ 与暗像素占比 $D_f = \frac{100}{M}\sum_{i=1}^M \mathbb{I}(Y_i < 64)$，当相邻帧满足 $|\bar{Y}_f - \bar{Y}_{f-1}| > 2.5$ 或 $|D_f - D_{f-1}| > 1.8\%$ 时即时打印 `[TEMPORAL WARN]` 告警并记入 `luma_spikes`。

### 3.4 零外部依赖 OpenH264 + ISO-BMFF MP4 编码流水线（`video.rs`）

`Mp4VideoRecorder` 消除一切外部 `ffmpeg` 与 `libclang` 依赖：
- 格式预校验要求宽高为正偶数且落入 16 位无符号范围、`fps * 1000` 不溢出；
- `OpenH264` 配置为 `RateControlMode::Quality`、目标码率 $\max(\text{bitrate}, 16\text{ Mbps})$（默认 `22_000_000 bps`）、禁用跳帧（`skip_frames(false)`）；
- 逐帧将 RGBA8 通过 `YUVBuffer::from_rgb_source` 转为 YUV420 并编码为 H.264 Annex-B 码流；
- `split_annex_b_nals` 扫描 3/4 字节起始码（`00 00 01` / `00 00 00 01`），按 `nal[0] & 0x1F` 分类提取 `SPS (7)` 与 `PPS (8)` 写入 `AvcConfig`，剔除 `AUD (9)`，标记 `IDR (5)` 为关键同步帧（`is_sync = true`），并将其余 NALU 重封装为 4 字节大端长度前缀的 AVCC 样本，以轨道时间基 `track_timescale = fps * 1000`、单帧时长 `1000` 写入兼容 `isom / iso2 / avc1 / mp41` 的标准 `.mp4` 文件。

### 3.5 RDG + World 系统图同步导出与离线 `.ndag`/`.vtex` 资产烘焙

- **系统图冻结导出（`graphs.rs`）**：推进至目标帧（默认第 12 帧）前执行 `flush_gpu()`，开启 `capture_graph = true` 与 `GpuProfileMode::Overlap`。捕获后强断言 `render.frame_index == world_frame == metrics.frame_id == gpu_memory.frame_id`，并逐批验证 RDG 规划队列与跨队列信号量等待列表与实际 RHI 提交批次严格一致；最终导出 `world.json`、`render.json`（含 `memory.after_flush` 物理分配块布局）及经 `< -> \u003c` 转义的独立交互式网页 `systems.html`。
- **离线资产烘焙（`bake.rs`）**：对选定场景按名称排序遍历全部 `MeshAsset`，先生成刚性/关节局部 `ClusterTemplate`，再以 `compute_paged_dag_hash(&mesh, allow_vox)` 跨场景去重，通过 `engine.workers.parallel_for` 并行调用 `load_or_bake_paged_dag_metadata` 生成带 CRC32 校验的 `.ndag` v12 归档并写出 18 列成本清点表 `assets/baked_dag/mesh_costs.csv`；随后遍历所有 `MaterialAsset` 的 7 个纹理槽位（`albedo` / `uv_lut` / `normal` / `orm` / `detail_{a,b,c}`），按 `(AssetId, TextureUsage)` 去重并烘焙压缩虚拟纹理 `.vtex` 至 `assets/baked_vtex/`。

---

## 4. 运行时逻辑与执行流程

### 4.1 顶层 CLI 模式分发流

```mermaid
flowchart TD
    Args["std::env::args -> Options::parse"] --> Val["validate_and_finalize (互斥模式 / 路径去重 / 重建组合检查)"]
    Val --> Cat["packages::catalog (注册 scene-afterlight + scene-kovir)"]
    Cat --> Switch{"args.mode 分发"}
    Switch -- "Interactive (默认)" --> Inter["interactive::run_interactive_studio (主线程 GPUI + 后台 GT)"]
    Switch -- "Benchmark(N)" --> Bench["benchmark::run_benchmark (10 帧预热 -> N 帧零回读 -> flush -> 汇总/CSV)"]
    Switch -- "Shots(dir)" --> Shots["capture::shots (settle_view 收敛 -> RGBA8 PNG)"]
    Switch -- "Audit(dir)" --> Audit["capture::run_flicker_audit (16 帧 RGBA8+Vis -> 三帧反转检测 -> 热力图/CSV)"]
    Switch -- "Record(mp4)" --> Vid["capture::run_video_capture (settle_view -> OpenH264 AVCC -> MP4 + 时域监控)"]
    Switch -- "Graphs(dir)" --> Graph["graphs::run (冻结帧 -> world.json + render.json + systems.html)"]
    Switch -- "Bake" --> Bake["bake::run_bake_dags (哈希去重并行烘焙 .ndag v12 + .vtex + mesh_costs.csv)"]
    Switch -- "CookCells(dir)" --> Cook["scene.cook_cells (导出 static.rpack + cell_*.wcell + scene.json)"]
    Inter & Bench & Shots & Audit & Vid & Graph --> Post["收尾: 导出 --trace JSON & 执行 --validate-resources 故障断言"]
```

### 4.2 交互模式 `PreparedSurface` 跨线程安全移交时序

```mermaid
sequenceDiagram
    participant Main as OS 主线程 (interactive.rs + engine-ui)
    participant GT as 后台游戏线程 (engine-game-thread)
    participant RT as 渲染线程 + RHI 线程

    Main->>Main: create_ui_bridge() 创建无锁 UiBridge / EngineBridgeEnd
    Main->>GT: spawn engine-game-thread (阻塞等待 surf_rx 或 stop)
    Main->>Main: launch_gpui_studio -> 创建 GPUI 窗口与 Win32Viewport
    Main->>Main: on_viewport_ready -> prepare_surface (主线程建 Swapchain)
    Main->>GT: surf_tx.send(Ok(PreparedSurface)) (安全 Send 移交)
    GT->>GT: scene.load -> EngineRuntime new_with_prepared_surface
    GT->>RT: spawn RenderThread + RhiThread (接管 VulkanSwapchain)
    GT->>GT: prime_view 预热初始流式区块
    loop 每帧渲染循环
        Main->>GT: InputEvent / UiCommand (MPSC)
        GT->>GT: 处理 P 暂停 / N 单步 / CameraController route_input
        GT->>RT: EngineRuntime step_frame (零回读流水线)
        GT->>Main: TripleBuffer 发布 TelemetrySnapshot
    end
    Main->>GT: 窗口关闭 -> UiCommand Shutdown + stop 信号
    GT->>RT: engine.flush_gpu() 排空并销毁交换链
    Main->>GT: game.join() 等待后台线程安全退出
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **唯一顶层组装根（Composition Root）**：全工作区仅 [apps/citadel-studio/src/packages.rs](../../apps/citadel-studio/src/packages.rs) 同时引入 `scene-afterlight` 与 `scene-kovir`，并把 `render_ngx::create` 注入 `EngineConfig::reconstruction_factory`。其他所有库 crate 均对场景实现和宿主形态完全无知。
- **反方向绝对隔离**：`citadel-studio` 是二进制应用包（`src/main.rs`），不被任何库 crate 依赖；`engine-ui` 与 `engine-runtime` 之间通过 `engine-telemetry::UiBridge` 解耦，只在 `interactive.rs` 中装配对接。
- **诊断零侵入契约**：`gpu_report.rs`、`memory_report.rs`、`stream_report.rs`、`graphs.rs`、`capture/audit.rs` 均驻留在应用层，确保 `engine-rhi-vulkan` 与 `engine-runtime` 不承担 CSV/HTML/PNG/MP4 格式依赖。

---

## 6. 验证命令与实测基准数据

### 6.1 常用工程与测试命令

```powershell
# 1. 运行 citadel-studio 单元测试（CLI 参数校验、场景清单发现、GPU/内存/闪烁审计单测）
cargo test -p citadel-studio --lib

# 2. 列出所有已发现的场景包
cargo run --release -p citadel-studio -- --list-scenes

# 3. 离线并行烘焙全部场景的 .ndag v12 簇几何与 .vtex 压缩虚拟纹理
cargo run --release -p citadel-studio -- --bake-dags

# 4. 零回读 240 帧基准压测 + Vulkan 资源与 Sync2 屏障合法性校验
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources

# 5. 基准压测叠加逐帧 GPU 时间戳、VRAM 报告、流式覆盖审计与 Chrome Trace 导出
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --gpu-profile target/gpu.csv --gpu-memory-report target/mem.csv --stream-report target/stream.csv --trace target/trace.json --validate-resources

# 6. 冻结第 12 帧导出 World/Render/GPU/RHI 系统图与交互式 systems.html
cargo run --release -p citadel-studio -- --scene scenes/afterlight --system-graphs target/graphs/afterlight --graph-frame 12

# 7. 导出场景默认审计机位静帧 PNG 与 16 帧视觉闪烁回归审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --shots target/shots/afterlight
cargo run --release -p citadel-studio -- --scene scenes/afterlight --flicker-audit target/audit/afterlight

# 8. 录制 1280x720 60fps OpenH264 MP4 视频并输出代表关键帧 PNG
cargo run --release -p citadel-studio -- --scene scenes/kovir --record-video target/kovir.mp4 --keyframes-dir target/kovir_kf --fps 60 --seconds 20

# 9. 启动交互式 GPUI Studio
cargo run --release -p citadel-studio -- --scene scenes/afterlight
```

### 6.2 实测基准数据（RTX 5070 · 1280×720 · `--validate-resources`）

| 场景 (`--scene`) | 基准命令 | 实测帧率 | 平均帧耗时 | Sync2 屏障折叠 (`in -> sub`) | 资源/屏障故障 (`faults`) |
| :--- | :--- | :---: | :---: | :---: | :---: |
| **Afterlight（Port Meridian）** | `--scene scenes/afterlight --benchmark 240 --validate-resources` | **92.2 FPS** | **10.84 ms** | `386 -> 195`（49.5%） | **`0`** |
| **Kovir（Valdrest Fjord）** | `--scene scenes/kovir --benchmark 240 --validate-resources` | **126.5 FPS** | **7.90 ms** | `345 -> 181`（47.5%） | **`0`** |
