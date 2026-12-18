# citadel-studio · 独立引擎宿主、离线烘焙、基准测试与全链路诊断工具

[模块索引](../modules.md) · [包清单](../../apps/citadel-studio/Cargo.toml) · [故障排查](../operations.md) · [系统图](../system-graphs.md)

## 1. 模块作用与定位

`citadel-studio` 是工作区唯一的独立可执行宿主程序，也是全引擎的**顶层组合根（Composition Root）**：
1. **统一链接场景包与可选重建后端**：仅通过 [packages.rs](../../apps/citadel-studio/src/packages.rs) 注册内置场景（`scene_afterlight::register`）和可选 NVIDIA NGX 提供者（`render_ngx::create`，启用 `--features dlss` 时激活 `render-ngx/sdk`）。
2. **10 种工程运行模式**：一套二进制覆盖交互式视口、场景枚举、离线 `.ndag`/`.vtex` 烘焙、二进制世界分区打包（`.wcell` + `static.rpack`）、无头性能基准、单帧全链路系统图导出、静帧抓取、三帧时域闪烁审计以及原生 H.264 MP4 录像。
3. **全方位可复现指标报告**：同步导出 GPU Pass 时间戳 CSV、显存分类预算 CSV、独立于画面的逻辑实体与 HLOD 切换审计 CSV、Chrome Trace JSON 以及 RHI 资源生命周期验证报告。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心职责 |
| --- | --- |
| [main.rs](../../apps/citadel-studio/src/main.rs) | 程序入口：解析 `Options`、装配场景目录、挂载可选 `Trace` 与 `ResourceValidation`、派发 10 种 `Mode`，退出时安全创建输出目录并导出追踪与验证报告 |
| [cli.rs](../../apps/citadel-studio/src/cli.rs) | 纯 Rust 参数解析与互斥校验（`Options`、`Mode`、`BenchmarkOptions`、`Timing`），覆盖阴影/直接光/GI/反射/降噪/重建/粒子/PCG/NDAG Hi-Z 等全部开关 |
| [packages.rs](../../apps/citadel-studio/src/packages.rs) | 组合根（`StudioScene`、`StudioRun`、`catalog()`、`config()`、`load_offscreen()`）：将运行参数组装为 `EngineConfig`，注入 `render_ngx::create` 与烘焙目录 |
| [camera.rs](../../apps/citadel-studio/src/camera.rs) | 共享相机工具：`prime_view`（同步预热首帧流送）、`jitter`（Halton/TAA 相位抖动）、`make_camera`（构造 `CameraSnapshot`） |
| [interactive.rs](../../apps/citadel-studio/src/interactive.rs) | 交互视口宿主：启动 `engine-game-thread`，接收 `engine_ui::launch_gpui_studio` 创建的原生 HWND，驱动 `CameraController` 与暂停/单步快捷键 |
| [bake.rs](../../apps/citadel-studio/src/bake.rs) | `--bake-dags` 离线烘焙：构建 `ClusterTemplate`/刚体关节部件，并行烘焙带 CRC32 校验的 `.ndag` v12 与 `.vtex` v5 缓存，生成 `baked_dag/mesh_costs.csv` 与磁盘体积统计 |
| [benchmark.rs](../../apps/citadel-studio/src/benchmark.rs) | `--benchmark <frames>` 无头吞吐基准：10 帧预热 + 零回读流水线计时循环，输出 GT/RT/RHI/GPU/NDAG/VSM/UAF/光照/显存全景统计与可选 CSV |
| [capture.rs](../../apps/citadel-studio/src/capture.rs) & [capture/audit.rs](../../apps/citadel-studio/src/capture/audit.rs) & [video.rs](../../apps/citadel-studio/src/video.rs) | `--shots`（收敛静帧 PNG）、`--flicker-audit`（连续 3 帧亮度反转检测 + 可见性分类热图与 CSV）、`--record-video`（基于 `openh264` + `mp4` 的原生 Annex-B→AVCC H.264 MP4 编码与关键帧导出） |
| [graphs.rs](../../apps/citadel-studio/src/graphs.rs) & [graphs.html](../../apps/citadel-studio/src/graphs.html) | `--system-graphs` 冻结单帧导出 `world.json`、`render.json`（含 RDG、RHI 队列耗时、显存快照）及独立自包含交互页面 `systems.html` |
| [gpu_report.rs](../../apps/citadel-studio/src/gpu_report.rs) & [memory_report.rs](../../apps/citadel-studio/src/memory_report.rs) & [stream_report.rs](../../apps/citadel-studio/src/stream_report.rs) | 共享 `csv_writer`（自动兼容裸相对文件名与嵌套父目录创建）、逐 Pass GPU 计时 CSV、显存堆/分类 CSV、以及基于 `World` 逻辑实体目录的 HLOD/流送差异审计 CSV |
| `src/capture/tests/**` | 57 项 `#[ignore]` Vulkan/Afterlight 端到端集成测试，覆盖显存遥测、VSM、Render ECS 静态块、HLOD 连续性、NPC 派送、NDAG 与光学/重建正确性 |

---

## 3. 运行模式总览

```mermaid
flowchart LR
  CLI["cli::Options::parse"] --> M1["Interactive<br/>GPUI + Vulkan Swapchain"]
  CLI --> M2["Benchmark / Graphs<br/>无头吞吐基准 / 单帧依赖图"]
  CLI --> M3["Shots / Audit / Record<br/>静帧 / 闪烁审计 / H.264 MP4"]
  CLI --> M4["Bake / CookCells<br/>离线 .ndag+.vtex / .wcell+.rpack"]
  M1 & M2 & M3 --> RT["engine_runtime::EngineRuntime<br/>clock → make_camera → step_frame"]
  RT --> EXP["导出 Trace / ResourceValidation / CSV / HTML"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | `engine-assets`、`engine-core`、`engine-render-core`、`engine-runtime`、`engine-uaf`、`engine-ui`、`engine-world`、`render-ngx`、`scene-afterlight` |
| 特性开关 | `dlss = ["render-ngx/sdk"]` |
| 渲染特征隔离 | 不直接依赖 7 个核心 `render-*` 功能包（由 `engine-runtime` 统一装配） |

---

## 5. 常用验证与诊断命令

```powershell
# CLI 解析与非 GPU 单测
cargo test --locked -p citadel-studio
# 列出可用场景
cargo run --release --locked -p citadel-studio -- --list-scenes
# 导出单帧完整 World + Render + RDG + RHI 系统图
cargo run --release --locked -p citadel-studio -- --scene afterlight --system-graphs target/graphs --graph-frame 12
# 在有 Vulkan GPU 与 Afterlight 资产的环境中运行光学集成测试
cargo test --release --locked -p citadel-studio independent_cache_consumers -- --ignored --test-threads=1
```
