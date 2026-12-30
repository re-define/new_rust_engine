# NewRustEngine

基于 **Rust 2024、Vulkan 1.4/1.3 与 Slang** 的实时渲染和大世界模拟引擎。工作区按六层无环架构组织，共 **37 个 Crate**。

## 核心能力

- **几何与虚拟纹理**：统一三角形 + `4×4×4` SGGX 稀疏体素 Cluster DAG（`.ndag` v13，含小网格共享 64 KiB `RootPage` 与远景 HLOD 代理统一入簇）、双遍 Reverse-Z Hi-Z 剔除、8 叉 64-lane 融合 BVH、硬件 Mesh Shader 三分箱 + 24.8 定点软件光栅、双路径 Nanite 曲面细分、64-bit `VisBuffer64`、16 B/px Slim GBuffer、8×8 Morton 7 分箱材质 VM、SVT（`.vtex` v5）与 3 层运行时地形虚拟纹理（RVT）。
- **光照、阴影与重构**：基于 `.ndag` 的 MegaGeometry 硬件光追（NV CLAS rev 4 + CLOD Cluster-BLAS + 统一变形池 + 128 m 空间分区 PTLAS，支持 `--ray-backend khr-tlas` 与 `--ray-backend khr` 回退）、双后端主阴影（`RayQuery` 圆盘软阴影 / 5 级联滚动双切片 VSM + SMRT）、Hillaire 物理天空、MegaLights 随机多光源、24 级联空间哈希 `WorldCache` + 波前方向缓存 + `Gi12` 二次弹射 GI、[屏幕优先硬件补查混合反射](docs/modules/render-effects.md)与可选 ReSTIR、Snell 电介质透射、GCS Catmull-Rom TAA 及可选原生 NVIDIA NGX DLAA / DLSS-SR / DLSS-RR。
- **大世界、物理、运动学、动画与特效**：64 KiB 空间 SoA + 32 KiB 分页/稀疏并行 ECS、三态 World Partition（`.wcell` v3）+ `FastGeo` + 5 帧双向预热 HLOD、同步双 `Qbvh` 无锁 `QueryWorld` + 异步 `Rapier3D` 物理、Mover 2.0 运动学与四阶段翻越、UE6 UAF 动画求值图（姿态搜索、多列 `ChooserTable`、`BlendStack`、全身接触 IK 与远景人群切片共享），以及 65K GPU Compute Niagara 粒子与 Catmull-Rom 刀光丝带。
- **渲染图、工具链与桌面工作台**：后端无关的四阶段多队列 RDG 编译器（`Graphics / AsyncCompute / Transfer`）、Sync2 全局单屏障折叠提交线程、纯 CPU 离线烘焙器（`--bake-dags` / `--cook-cells`）、无头评测与 MP4 录屏工具 `engine-harness`，以及可选 `ui` 特性的 GPUI 桌面工作台 `citadel-studio`（支持场景工程热切换与独立浮动窗口 3D/2D 资产预览）。

---

## 架构分层总览（6 Layers · 37 Crates）

| 层级 | 模块（Crates） | 说明 |
| :--- | :--- | :--- |
| **Layer 0 · 基础底座 (8)** | `engine-core` · `engine-gpu-abi` · `engine-jobs` · `engine-telemetry` · `engine-shader-build` · `engine-input` · `engine-audio` · `engine-hud` | 内存与代次句柄、GPU 布局常量、任务与 I/O 池、遥测协议、Slang 编译与布局校验、视口输入、音频事件和 HUD 绘制列表 |
| **Layer 1 · 资产与模拟 (7)** | `engine-assets` · `engine-procgen` · `engine-world` · `engine-physics` · `engine-mover` · `engine-uaf` · `engine-vfx` | 资产注册表与 `.ndag`/`.vtex` 烘焙、多尺度 `HiGen` 散布、三态流式世界 + `StaticScene`/`FastGeo` + 并行 ECS、双轨物理、Mover 2.0、UAF 动画 VM 与 Niagara 特效编译 |
| **Layer 2 · RHI 与渲染核心 (5)** | `engine-rhi` · `engine-rhi-vulkan` · `engine-rdg` · `engine-render-api` · `engine-render-core` | 后端无关 RHI 契约、Vulkan 1.4/1.3 Bindless + BDA + CLAS/PTLAS 后端、四阶段多队列 RDG 编译器、渲染公共快照/黑板契约、1024 m LWC `GPUScene`/MegaGeometry `RayScene` 与特性宿主 |
| **Layer 3 · 渲染特性包 (8)** | `render-geometry` · `render-material` · `render-shadow` · `render-lighting` · `render-denoise` · `render-effects` · `render-post` · `render-ngx` | 互不依赖的自治 `RenderSystem` 特性插件（7 个核心包无 Vulkan 后端依赖，`render-ngx` 承载原生 NGX C++17 桥接） |
| **Layer 4 · 仿真、运行时与工具 (6)** | `engine-sim` · `engine-baker` · `engine-harness` · `engine-ui` · `engine-runtime` · `engine-gpu-tests` | 纯 CPU 仿真与快照提取运行时、离线烘焙器、无头评测/录屏工具、遥测驱动 GPUI 工作台、四线程 GPU 总装运行时与真机 GPU 回归测试包 |
| **Layer 5 · 场景与应用 (3)** | `scene-afterlight` · `scene-meadow` · `citadel-studio` | 仅依赖 `engine-sim` 与 `engine-render-api` 的声明式场景包（都市/武术舞台、四季草甸）与 11 模式 CLI/Studio 宿主应用 |

---

## 快速构建、运行与验证

### 视口、控制台与 HUD

默认窗口仅显示 Vulkan 画面与底部命令行。点击命令行或按反引号键输入命令，回车执行，方向键上、下浏览历史，按 Esc 或点击视口将操作权交还画面。启动时可用 `--ui-tab assets` 额外打开指定面板，用 `--hud` 在窗口、截图或录屏中开启内置叠加。

| 操作 | 命令 |
| --- | --- |
| 查看帮助、查询面板、关闭侧栏 | `help`、`ui list`、`ui hide` |
| 打开资产、分区、控制、环境、GPU 或时间线面板 | `ui assets`、`ui chunks`、`ui controls`、`ui environment`、`ui gpu`、`ui timeline` |
| 控制内置叠加与分项开关 | `hud on`、`hud off`、`hud stats on`、`hud ecs on`、`hud stream on`、`hud crosshair off` |
| 单次查询帧、实体和流送统计 | `stats`、`ecs.stats`、`stream.stats` |
| 切换巡游、暂停、单步、视图与手柄试振 | `tour`、`pause`、`step`、`view lit`、`rumble` |

在场景清单的 `audio` 字段中注册文件和触发时刻，或用 `audio at 2.5 bell` 在游戏时间 2.5 秒播放已登记的 `bell`。参见[音频接入](docs/modules/engine-audio.md)。

Windows 视口的鼠标、键盘和 XInput 手柄由 [engine-input](docs/modules/engine-input.md) 处理，GPUI 负责控制台、工具面板及窗口布局。场景可通过 `engine_sim::HudFrame` 添加自定义叠加内容，见 [HUD 接入](docs/modules/engine-hud.md)。

### 分区与场景操作

- 运行 `cargo run --release -p engine-world --example partition_bench -- 100000 4 wcell mesh` 可对比逐实体判定与按页筛选在全激活/部分激活下的 ECS 查询耗时。
- 场景加载仅恢复清单声明的 `placements`；资产导入与预览不修改场景实例，且清单中仍在使用的资产引用受解除保护。

### 环境前置要求

- **Rust**：Rust 2024、Windows x64 MSVC，工具链版本由 [rust-toolchain.toml](rust-toolchain.toml) 固定，`rustup` 会在仓库目录自动选中。
- **Vulkan**：Vulkan 1.4/1.3 驱动与 SDK，以及可执行的 `slangc`（目标 SPIR-V 1.6），设备能力要求见 [Vulkan 后端手册](docs/modules/engine-rhi-vulkan.md)。
- **可选 NVIDIA NGX**：Win64 MSVC 下启用 `--features dlss`，默认从 `target/ngx-sdk` 或 `NGX_SDK_ROOT` 检测 SDK，条件见 [NGX 接入](docs/modules/render-ngx.md)。

### 常用命令（Windows PowerShell 7）

```powershell
# 1. 启动交互式 GPUI Studio 工作台（支持 afterlight / meadow / afterlight-combat / showcase）
cargo run --release -p citadel-studio
cargo run --release -p citadel-studio -- --scene showcase --ui-tab assets
cargo run --release -p citadel-studio -- --scene meadow --hud

# 2. 纯 CPU 无头预烘焙 .ndag v13 / .vtex v5 与 .wcell v3（支持 --no-default-features 无 UI 编译）
cargo run --release -p citadel-studio --no-default-features -- --bake-dags
cargo run --release -p citadel-studio --no-default-features -- --scene meadow --cook-cells target/cooked_meadow

# 3. 性能基准评测 + 全量资源审计（要求 faults: 0；可附加 --ray-backend khr-tlas|khr 验证回退路径）
cargo run --release -p citadel-studio -- --scene meadow --benchmark 120 --validate-resources
cargo run --release -p citadel-studio -- --scene afterlight --benchmark 120 --validate-resources

# 4. 导出收敛静帧、系统依赖图 (systems.html) 或录制 H.264 MP4 视频
cargo run --release -p citadel-studio -- --scene meadow --shots target/shots/meadow --at 0.06 --at 0.45 --at 0.76
cargo run --release -p citadel-studio -- --scene afterlight --system-graphs target/graphs
cargo run --release -p citadel-studio -- --scene afterlight-combat --record-video target/combat.mp4

# 5. 本地自动化检查与固定画质门禁
.\scripts\check.ps1 -Suite Contracts
.\scripts\check.ps1 -Suite All
.\scripts\check.ps1 -Suite All -Dlss
.\target\release\citadel-studio.exe --scene afterlight --quality-gate target/tmp/afterlight
.\target\release\citadel-studio.exe --scene meadow --quality-gate target/tmp/meadow
```

**推送前在本地验收**：新克隆核对已有 Git 钩子后执行 `git config --local core.hooksPath .githooks`，推送时自动运行完整检查，详见[本地自动化手册](docs/automation.md)。各场景实测吞吐、帧时间、显存峰值与画质基准见[真机验证与性能基线](docs/validation.md)。

---

## 文档导航

- [**工程与交付规范**](AGENTS.md)：扩展入口、迁移流程、测试约束、按风险验证与交付约定。
- [**技术文档总目录**](docs/README.md)：索引全部 37 个 Crate 的模块手册与顶层文档。
- [**系统架构全景**](docs/architecture.md)：六层依赖拓扑、五线程 + 双池并发模型与单帧数据流。
- [**数据结构与 GPU ABI**](docs/data-structures-and-abi.md)：内存池布局、三种磁盘归档格式与 31 个跨语言 GPU 结构体字节字典。
- [**跨模块契约与边界**](docs/contracts-and-interfaces.md)：核心 Trait、开放式扩展注册表与 `module_boundaries` 依赖规则。
- [**本地自动化手册**](docs/automation.md)：Git 钩子、工作区与 GPU 门禁及失败定位。
- [**真机验证与性能对照**](docs/validation.md)：吞吐、GPU 时间戳、显存与画质回归实测记录。
- [**逐模块审查**](docs/module-review.md) · [**架构审计摘要**](docs/architecture-audit.md)：各包现状审查、后续验证条件、当前架构不变量与已知演进权衡。
