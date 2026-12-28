# `citadel-studio` — 交互式编辑器宿主、离线烘焙打包与无头基准/闪烁审计 CLI

- **所属层级**：Layer 5 — 场景包与宿主应用层（Top-Level Executable Application & 10-Mode CLI Toolchain Entry）
- **Crate 路径**：`apps/citadel-studio`
- **编译特性**：`default = ["ui"]`、`ui = ["dep:engine-ui", "dep:crossbeam-channel"]`（`--no-default-features` 可编译零 `gpui` 纯无头 CLI）、`dlss = ["render-ngx/sdk"]`
- **工作区依赖**：生产依赖仅组装 `engine-world`、`engine-render-api`、`engine-runtime`、`engine-ui`（可选）、`engine-baker`、`engine-harness`、`render-ngx` 以及内置场景包 `scene-afterlight`、`scene-meadow`；`[dev-dependencies]` 保持为空（全部 GPU 集成测试已独立迁至 [`engine-gpu-tests`](engine-gpu-tests.md)）。

---

## 1. 模块职责与双线程交互架构

`citadel-studio` 是全工作区唯一的薄外壳可执行二进制入口，将全部无头评测/抓帧/系统图/录屏核心委托给 `engine-harness`，将离线烘焙委托给 `engine-baker`，并支持可选交互工作台：

- **纯 CPU 零 Vulkan 离线模式（`--bake-dags` / `--cook-cells`）**：直接经 `ScenePackage::build_cpu` 构建纯 CPU `CpuSceneContext`，无需 Vulkan 设备、驱动或渲染线程即可在无 GPU CI 容器中秒级完成 `.ndag`/`.vtex` 烘焙与 `.wcell`/`static.rpack` 打包。
- **可选交互模式双线程架构（`#[cfg(feature = "ui")] interactive.rs` + `studio_session.rs`）**：主线程启动 `engine_ui::launch_gpui_studio_with_options` 驱动 GPUI 桌面外壳、场景/资产管理面板、浮动资产预览子窗口与 Win32 Owned Popup 原生视口；原生句柄就绪后通过 `bounded(1)` 通道将 `PreparedSurface` 移交专职 `"engine-game-thread"`，使窗口消息泵与四线程引擎帧流水线完全解耦；`StudioSession` 支持在不关闭窗口、零显存泄漏的前提下通过 `EngineRuntime::into_prepared_surface` 复用同一 Vulkan Swapchain 实时热切换任意场景工程文件夹，并由独立非阻塞 `"studio-asset-preview"` 后台线程响应子窗口交互式 3D/2D 资产预览请求。
- **确定性收敛与回归审计**：所有基准、收敛静帧（`settle_view`）、系统图捕获、16 帧亮度反转闪烁审计与 22 Mbps 流式 MP4 录制均调用 `engine_harness::*`；`citadel-studio` 自身仅保留纯 CPU CLI 参数解析与清单加载单元测试，全部 GPU 端到端集成测试由独立包 `engine-gpu-tests` 托管。

---

## 2. 真实源码目录结构

```text
apps/citadel-studio/
├── build.rs                 # Windows MSVC 目标自动嵌入 DPI 感知 windows.manifest
├── windows.manifest         # PerMonitorV2 高分屏 DPI 声明
└── src/
    ├── main.rs              # 10 种 CLI 模式顶层分发器（委托 engine-harness / engine-baker / interactive）
    ├── cli.rs               # 零第三方依赖参数解析、UiLaunchConfig、重构组合校验与输出路径防冲突检查
    ├── packages.rs          # 内置场景包注册 (project 数据驱动工程构建器, afterlight, afterlight-combat, meadow) 与离屏运行时引导
    ├── interactive.rs       # #[cfg(feature = "ui")] GPUI 主线程 <-> engine-game-thread 双线程交互启动器与活体交换链热切换循环
    ├── preview_worker.rs    # #[cfg(feature = "ui")] 非阻塞后台 studio-asset-preview 线程与轨道交互请求合并
    ├── studio_session.rs    # #[cfg(feature = "ui")] StudioSession 场景工程管理、本地/外部资产引用与实例放置
    └── bake.rs              # --bake-dags 纯 CPU 零 Vulkan 虚拟几何(.ndag v13)与虚拟纹理(.vtex v5)烘焙驱动
```

---

## 3. 全部 10 种 CLI 运行模式速查表

| 模式 | CLI 参数 | 功能与验收契约 |
| :--- | :--- | :--- |
| **交互工作台** | 默认无模式（可选 `--scene <name|folder|scene.json>` `--ui-tab assets|chunks|controls|environment|gpu|timeline` `--ui-frames <n>`） | 启动 GPUI 6 面板工作台（含场景工程文件夹加载、本地/外部资产管理、浮动子窗口 3D/2D 资产预览）与实时 Vulkan 1.3 视口 |
| **CLI 帮助** | `--help` / `-h` | 打印全部命令行开关与重构/调优参数说明 |
| **场景清单** | `--list-scenes` | 无需 GPU，扫描 `scenes/*/scene.json` 列出可用场景与默认 NPC 规模 |
| **离线资产烘焙** | `--bake-dags [--scene <name>]` | **纯 CPU 零 Vulkan** 烘焙 `.ndag` v13 分页几何与 `.vtex` v5 BC5/BC7 虚拟纹理 |
| **世界区块打包** | `--cook-cells <out_dir>` | **纯 CPU 零 Vulkan** 导出二进制 `cell_x_z.wcell`、静态渲染归档 `static.rpack` 与发布版 `scene.json` |
| **性能基准评测** | `--benchmark <frames> [--validate-resources]` | 预热 10 帧 + `flush_gpu()` 后零回读测量 GT/PT/RT/RHI/GPU 吞吐；支持 `--gpu-profile`、`--stream-report`、`--gpu-memory-report` |
| **系统图导出** | `--system-graphs <dir> [--graph-frame <n>]` | 校验 RDG 计划批次与实际队列提交/等待边 100% 一致，导出 `world.json`、`render.json`、`systems.html` |
| **收敛静帧抓取** | `--shots <dir> [--at <0..1>]...` | 在每个归一化进度执行 `settle_view` 收敛后回读保存无流式残影的 PNG |
| **时域闪烁审计** | `--flicker-audit <dir>` | 在 4 组对照抖动/运动模式下连续回读 16 帧 RGBA8 + `VisBuffer64`，定位单帧亮度尖峰并生成热力图 |
| **离线视频录制** | `--record-video <out.mp4>` | 固定离线步长推进仿真，实时监控帧间亮度突变告警并编码 22 Mbps OpenH264 MP4 |

- **通用修饰开关**：`--aa taa|dlaa|dlss`、`--dlss-quality <tier>`、`--denoise default|rr`、`--ray-backend auto|khr-tlas|khr`、`--npcs <count>`、`--validate-resources`（开启代际资源/别名/BC 块全量审计，验收标准 `faults: 0`）。

---

## 4. 相关文档

- 无头遥测/视频/HTML 图表基础设施：[engine-harness.md](engine-harness.md)
- 纯 CPU 离线烘焙核心：[engine-baker.md](engine-baker.md)
- GPUI 编辑器外壳：[engine-ui.md](engine-ui.md)
- 独立 GPU 集成与物理光学测试包：[engine-gpu-tests.md](engine-gpu-tests.md)
