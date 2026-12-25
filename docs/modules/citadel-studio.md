# `citadel-studio` — 交互式编辑器宿主、离线烘焙打包与无头基准/闪烁审计 CLI

- **所属层级**：Layer 5 — 场景包与宿主应用层（Top-Level Executable Application & 10-Mode CLI Toolchain Entry）
- **Crate 路径**：`apps/citadel-studio`
- **编译特性**：`dlss = ["render-ngx/sdk"]`
- **工作区依赖**：组装 `engine-core`、`engine-assets`、`engine-world`、`engine-uaf`、`engine-render-core`、`engine-runtime`、`engine-ui`、`engine-baker`、`engine-harness`、`render-ngx` 以及内置场景包 `scene-afterlight`、`scene-meadow`。

---

## 1. 模块职责与双线程交互架构

`citadel-studio` 是全工作区唯一的可执行二进制入口，集交互式开发工作台与完整自动化工程流水线于一体：

- **交互模式双线程架构（`interactive.rs`）**：主线程启动 `engine_ui::launch_gpui_studio_with_options` 驱动 GPUI 桌面外壳与 Win32 Owned Popup 原生视口；原生句柄就绪后通过 `bounded(1)` 通道将 `SurfaceSetup` 移交专职 `"engine-game-thread"`，使窗口消息泵与四线程引擎帧流水线完全解耦、拖动缩放零卡死。
- **确定性收敛与回归审计**：内置 `settle_view`（跑满完整 TAA/DLSS 亚像素抖动周期并确认连续 8 帧无 `.ndag`/SVT 异步 I/O 与 HLOD 过渡）及 O(1)/px 峰值三元组单帧亮度反转闪烁检测器（`capture/audit.rs`），支撑 12 组 GPU 几何连续性与物理光学契约集成测试。

---

## 2. 真实源码目录结构

```text
apps/citadel-studio/
├── build.rs                 # Windows MSVC 目标自动嵌入 DPI 感知 windows.manifest
├── windows.manifest         # PerMonitorV2 高分屏 DPI 声明
└── src/
    ├── main.rs              # 10 种 CLI 模式顶层分发器
    ├── cli.rs               # 零第三方依赖参数解析、重构组合校验与输出路径防冲突检查
    ├── packages.rs          # 内置场景包注册 (afterlight, afterlight-combat, meadow) 与离屏运行时引导
    ├── interactive.rs       # GPUI 主线程 <-> engine-game-thread 双线程交互启动器
    ├── bake.rs              # --bake-dags 离线虚拟几何(.ndag v12)、RT 模板与虚拟纹理(.vtex v5)烘焙驱动
    ├── graphs.rs            # --system-graphs RDG 计划与 RHI 实际提交一致性校验及交互式 systems.html 导出
    ├── camera.rs            # 镜头关键帧采样辅助
    ├── benchmark.rs         # --benchmark 零回读真实帧率评测主循环 (含 report.rs & stats.rs)
    └── capture.rs           # --shots 静帧收敛抓取、--record-video 22Mbps H.264 录制与 audit.rs 闪烁审计
        └── tests/           # 12 个 GPU 集成与光学/采样/深度/连续性/NDAG 契约测试子模块
```

---

## 3. 全部 10 种 CLI 运行模式速查表

| 模式 | CLI 参数 | 功能与验收契约 |
| :--- | :--- | :--- |
| **交互工作台** | 默认无模式（可选 `--scene <name>` `--ui-tab <id>` `--ui-frames <n>`） | 启动 GPUI 5 面板工作台与实时 Vulkan 1.3 视口 |
| **CLI 帮助** | `--help` / `-h` | 打印全部命令行开关与重构/调优参数说明 |
| **场景清单** | `--list-scenes` | 无需 GPU，扫描 `scenes/*/scene.json` 列出可用场景与默认 NPC 规模 |
| **离线资产烘焙** | `--bake-dags [--scene <name>]` | 烘焙 `.ndag` v12 分页几何、RT 集群模板与 `.vtex` v5 BC5/BC7 虚拟纹理 |
| **世界区块打包** | `--cook-cells <out_dir>` | 导出二进制 `cell_x_z.wcell`、静态渲染归档 `static.rpack` 与发布版 `scene.json` |
| **性能基准评测** | `--benchmark <frames> [--validate-resources]` | 预热 10 帧 + `flush_gpu()` 后零回读测量 GT/PT/RT/RHI/GPU 吞吐；支持 `--gpu-profile`、`--stream-report`、`--gpu-memory-report` |
| **系统图导出** | `--system-graphs <dir> [--graph-frame <n>]` | 校验 RDG 计划批次与实际队列提交/等待边 100% 一致，导出 `world.json`、`render.json`、`systems.html` |
| **收敛静帧抓取** | `--shots <dir> [--at <0..1>]...` | 在每个归一化进度执行 `settle_view` 收敛后回读保存无流式残影的 PNG |
| **时域闪烁审计** | `--flicker-audit <dir>` | 在 4 组对照抖动/运动模式下连续回读 16 帧 RGBA8 + `VisBuffer64`，定位单帧亮度尖峰并生成热力图 |
| **离线视频录制** | `--record-video <out.mp4>` | 固定离线步长推进仿真，实时监控帧间亮度突变告警并编码 22 Mbps OpenH264 MP4 |

- **通用修饰开关**：`--aa taa|dlaa|dlss`、`--dlss-quality <tier>`、`--denoise default|rr`、`--npcs <count>`、`--validate-resources`（开启代际资源/别名/BC 块全量审计，验收标准 `faults: 0`）。

---

## 4. 相关文档

- 无头遥测/视频/HTML 图表基础设施：[engine-harness.md](engine-harness.md)
- 纯 CPU 离线烘焙核心：[engine-baker.md](engine-baker.md)
- GPUI 编辑器外壳：[engine-ui.md](engine-ui.md)
