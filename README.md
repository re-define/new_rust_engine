# NewRustEngine

NewRustEngine 是一个用 Rust 2024、Vulkan 与 Slang 构建的实时大世界引擎。可以在 Studio 中游览城区和草甸，或用同一套场景在无界面模式下烘焙资源、采样帧时间和检查画质。

## 启动一个场景

在 Windows x64 的 PowerShell 7 中进入仓库根目录。需要 MSVC、[指定的 Rust 工具链](rust-toolchain.toml)、Vulkan SDK、兼容驱动和可执行的 `slangc`。设备能力见 [Vulkan 后端](docs/modules/engine-rhi-vulkan.md)。DLSS 的 SDK 是可选项，见 [NGX 接入](docs/modules/render-ngx.md)。

```powershell
cargo run --release --locked -p citadel-studio -- --scene afterlight
```

启动后应看到 Vulkan 画面和底部控制台。`meadow` 用于观察植被和地形，`afterlight-combat` 展示战斗变体，`showcase` 用于浏览资产引用。也可传入场景目录或清单路径。`--ui-tab assets` 打开资产面板，`--hud` 开启内置叠加。

### 使用控制台

点击命令行或按反引号键输入，回车执行，上下方向键浏览历史。按 Esc 或点击视口后，键鼠和 XInput 手柄由[视口输入模块](docs/modules/engine-input.md)处理。GPUI 负责工作台。资产预览只移动预览相机。

| 操作 | 命令 |
| --- | --- |
| 查看帮助、查询面板、关闭侧栏 | `help`、`ui list`、`ui hide` |
| 打开资产、分区、控制、环境、GPU 或时间线面板 | `ui assets`、`ui chunks`、`ui controls`、`ui environment`、`ui gpu`、`ui timeline` |
| 控制内置叠加与分项开关 | `hud on`、`hud off`、`hud stats on`、`hud ecs on`、`hud stream on`、`hud crosshair off` |
| 单次查询帧、实体和流送统计 | `stats`、`ecs.stats`、`stream.stats` |
| 切换巡游、暂停、单步、视图与手柄试振 | `tour`、`pause`、`step`、`view lit`、`rumble` |
| 查看音频片段、状态和定时播放 | `audio list`、`audio status`、`audio at 2.5 bell` |

音频命令中的 `bell` 必须先在场景清单中登记，时间单位为场景开始后的游戏秒。例子见[音频接入](docs/modules/engine-audio.md)。添加血条、准星等叠加见[场景 HUD](docs/modules/engine-hud.md)。

## 按任务选择工具

以下命令分别执行离线烘焙、导出新区块包、固定帧数的资源验证与图像采集。烘焙输出目录需要是新目录。可在 [Studio 手册](docs/modules/citadel-studio.md) 查参数组合，在[采集手册](docs/modules/engine-harness.md)查时钟和输出约束。

```powershell
cargo run --release --locked -p citadel-studio --no-default-features -- --bake-dags
cargo run --release --locked -p citadel-studio --no-default-features -- --scene meadow --cook-cells target/tmp/meadow-cooked
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --validate-resources
cargo run --release --locked -p citadel-studio -- --scene meadow --shots target/tmp/meadow-shots --at 0.06 --at 0.45 --at 0.76
cargo run --release --locked -p citadel-studio -- --scene afterlight --system-graphs target/tmp/graphs
cargo run --release --locked -p citadel-studio -- --scene afterlight-combat --record-video target/tmp/combat.mp4
```

### 流送与迁移对照

[世界模块](docs/modules/engine-world.md) 将 64 KiB 空间块与分页组件分开。第一个命令比较流送、卸载和按页查询，第二个反复搬移 19,560 个角色并检查位置、行址与块占用。测量条件和局限见[验证记录](docs/validation.md)。

```powershell
cargo run --release --locked -p engine-world --example partition_bench -- 100000 4 wcell mesh
cargo run --release --locked -p engine-world --example migration_bench
```

## 架构分层

工作区共有 **37 个 Crate**。游戏线程把已发布的 ECS 数据提取成只读快照，渲染系统通过 RDG 组织几何、材质、阴影、光照、反射、降噪和后处理。默认[反射](docs/modules/render-effects.md)优先查屏幕空间。可用的硬件射线负责补查。设备、队列和历史的交接见[系统架构](docs/architecture.md)。

| 层级 | 模块（Crates） | 说明 |
| :--- | :--- | :--- |
| **Layer 0 · 基础底座 (8)** | `engine-core` · `engine-gpu-abi` · `engine-jobs` · `engine-telemetry` · `engine-shader-build` · `engine-input` · `engine-audio` · `engine-hud` | 内存与代次句柄、GPU 布局常量、任务与 I/O 池、遥测协议、Slang 编译与布局校验、视口输入、音频事件和 HUD 绘制列表 |
| **Layer 1 · 资产与模拟 (7)** | `engine-assets` · `engine-procgen` · `engine-world` · `engine-physics` · `engine-mover` · `engine-uaf` · `engine-vfx` | 资产注册表与 `.ndag`/`.vtex` 烘焙、多尺度 `HiGen` 散布、三态流式世界 + `StaticScene`/`FastGeo` + 并行 ECS、双轨物理、Mover 2.0、UAF 动画 VM 与 Niagara 特效编译 |
| **Layer 2 · RHI 与渲染核心 (5)** | `engine-rhi` · `engine-rhi-vulkan` · `engine-rdg` · `engine-render-api` · `engine-render-core` | 后端无关 RHI 契约、Vulkan 1.4/1.3 Bindless + BDA + CLAS/PTLAS 后端、四阶段多队列 RDG 编译器、渲染公共快照/黑板契约、1024 m LWC `GPUScene`/MegaGeometry `RayScene` 与特性宿主 |
| **Layer 3 · 渲染特性包 (8)** | `render-geometry` · `render-material` · `render-shadow` · `render-lighting` · `render-denoise` · `render-effects` · `render-post` · `render-ngx` | 互不依赖的自治 `RenderSystem` 特性插件（7 个核心包无 Vulkan 后端依赖，`render-ngx` 承载原生 NGX C++17 桥接） |
| **Layer 4 · 仿真、运行时与工具 (6)** | `engine-sim` · `engine-baker` · `engine-harness` · `engine-ui` · `engine-runtime` · `engine-gpu-tests` | 纯 CPU 仿真与快照提取运行时、离线烘焙器、无头评测/录屏工具、遥测驱动 GPUI 工作台、四线程 GPU 总装运行时与真机 GPU 回归测试包 |
| **Layer 5 · 场景与应用 (3)** | `scene-afterlight` · `scene-meadow` · `citadel-studio` | 仅依赖 `engine-sim` 与 `engine-render-api` 的声明式场景包（都市/武术舞台、四季草甸）与 11 模式 CLI/Studio 宿主应用 |

## 修改与验证

从[模块索引](docs/README.md)找到责任包，先看[接口契约](docs/contracts-and-interfaces.md)和[数据布局](docs/data-structures-and-abi.md)。改动后按[文档规范](docs/writing-guide.md)同步手册。高风险场景的追加要求见[工程约定](AGENTS.md)。

```powershell
pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts
pwsh -NoProfile -File scripts/check.ps1 -Suite All
```

推送前的完整检查在本机执行。新克隆先核对已有钩子，再用 `git config --local core.hooksPath .githooks` 接入。带 SDK 的检查、日志位置与失败处理见[本地自动化手册](docs/automation.md)。
