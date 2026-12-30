# 从本地复现到推送前验收

所有检查先在本地运行。[pre-push 钩子](../.githooks/pre-push) 在传输对象前调用 [PowerShell 7 脚本](../scripts/check.ps1)，任何阶段失败都会中止本次推送。先用最小套件定位问题，再执行与交付范围一致的完整检查。

| 当前改动 | 首次运行 | 如何判断下一步 |
| --- | --- | --- |
| 文档、依赖或目录 | `pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts` | 查看包名、层级、链接和手册结构。改示例还需运行对应包测试 |
| 流送与跨区 | `cargo test --locked -p engine-world -p engine-sim` | 核对取消、重访、顺序和容量，再按[实测方法](validation.md)运行两种基准 |
| 独立游戏与发布 | `cargo test --locked -p engine-player -p game-skyway --lib` | 完成[发布](game-projects.md)后从游戏目录执行[窗口路线验收](game-validation.md)。工作区单测不包含此独立步骤 |
| 场景音频 | `cargo test --locked -p engine-audio --features native` | 采样验证使用内存后端。真实设备用[播放探针](modules/engine-audio.md)单独验证 |
| 图形与窗口 | `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu` | 读取每个场景的资源、队列、画质和窗口日志，缺设备时记录未覆盖项 |
| 准备交付 | `pwsh -NoProfile -File scripts/check.ps1 -Suite All` | 确认真机套件实际运行，带 SDK 时加 `-Dlss` |

## 环境前提与钩子启用

本机需配备 Git for Windows、PowerShell 7（`pwsh`）、MSVC、rustup（由[工具链文件](../rust-toolchain.toml)锁定编译器、Clippy 与 rustfmt）及 `SLANGC`（环境变量或 PATH）；完整验证另需场景资产、Vulkan 设备/驱动与可开窗的 Windows 桌面，详见[运行要求](../README.md)与[可选 NGX 依赖](modules/render-ngx.md)。

新克隆先核对是否已有自定义钩子（若有则串接保留），再在仓库根目录一次性启用：

```powershell
git config --show-origin --get core.hooksPath
git config --local core.hooksPath .githooks
git rev-parse --git-path hooks/pre-push
```

钩子仅对含待推送内容的引用运行（纯删除跳过 GPU）。推送目标树必须与当前检出树一致；验证前后均核对已跟踪文件，并拒绝源码、脚本、资产、文档与着色器目录存在未跟踪且未忽略的输入文件。不同分支须分别检出验证。

## 手动执行与检查套件

在仓库根目录用 PowerShell 7（钩子以 `pwsh -NoProfile -NonInteractive` 调用，可用 `pwsh --version` 确认）执行：

```powershell
.\scripts\check.ps1 -Suite Contracts
.\scripts\check.ps1 -Suite Workspace
.\scripts\check.ps1 -Suite Gpu
.\scripts\check.ps1 -Suite All -Dlss
```

| 套件 | 执行内容 |
| --- | --- |
| `Contracts` | 依赖边界（`module_boundaries`）、文档一致性（`documentation`）与仓库卫生（`repo_hygiene`），不创建 GPU 设备。 |
| `Workspace`（默认） | `cargo fmt --check`、全工作区 Clippy 零警告、`Contracts`、无界面 `citadel-studio`（`--no-default-features`）Clippy/单测、`engine-input --features native`、`engine-audio --features native`（采样验证使用内存输出）及全工作区单测（含少量低层 Vulkan 单测）。 |
| `Gpu` | 串行执行 `optical_shader_contracts`、`engine-gpu-tests`、Release 宿主构建、双场景基准与画质门禁、日间 VSM 及两项 GPUI 窗口开关验收。 |
| `All`（推送默认） | 依次执行 `Workspace` 与 `Gpu`；检测到 `NGX_SDK_ROOT` 或 `target/ngx-sdk` 时，钩子自动附加 `-Dlss`（追加 `dlss` 特性 Clippy 与全套 GPU 测试）。 |

每轮输出写入独占目录 `target/tmp/checks/<时间>/`（`-ReportName` 可自定义新名，禁止复用旧目录）。窗口验证会短暂弹出 Studio 并自动关闭，期间保持桌面可用且勿手动提前关闭；脚本直接启动 Cargo JSON 返回的本次构建产物，校验时的 FPS 不作性能对照。

[仓库卫生测试](../crates/engine-runtime/tests/repo_hygiene.rs)在同一进程内按路径排序读取一次 `crates`、`apps`、`scenes`、`games` 的 Rust 源码。各规则独立报告错误，读文件失败会带出路径。运行中改动源码后要重新执行检查。

## 根据失败日志定位责任包

- **[架构边界](../crates/engine-runtime/tests/module_boundaries.rs)**：基于离线锁定 Cargo 元数据校验六层拓扑、直接与传递依赖、可选特性转发及后端泄漏，先查报错依赖链再对照[接口契约](contracts-and-interfaces.md)。
- **[文档一致性](../crates/engine-runtime/tests/documentation.rs)**：按 Cargo 元数据核对每个包的手册、分层表与架构图，检查本地链接、源码树和大小写。[结构检查](../crates/engine-runtime/tests/documentation/maintenance.rs)按[文档规范](writing-guide.md)要求四个有正文的章节、本包实现入口及验证命令。外链、锚点与自然语言仍需人工复核。UAF 动画图示例由 `engine-uaf` 测试验证。
- **[仓库卫生](../crates/engine-runtime/tests/repo_hygiene.rs)**：扫描 `crates/`、`apps/`、`scenes/` 与 `shaders/`，禁止 `#[allow(dead_code/too_many_arguments/warnings)]`，限制 `env::var*` / `env!` 为工具链与 SDK 白名单字面量，校验 `.slang` 位于规范子目录且零孤立，强制生产文件 `<= 700` 行 / 测试文件 `<= 800` 行，强制 `engine-gpu-tests` 全量 `#[ignore]` 并禁止非 GPU 单测滥用 `#[ignore]` 或新增 `VulkanDevice::new`，同时验证 `scripts/check.ps1` 与 `scripts/check-gpu.ps1` 必跑测试名存在。
- **[安全缓存清理](../scripts/clean-cache.ps1)**：推送核实后运行，默认 dry-run，`-Apply` 执行（`-KeepChecks` 保留报告）。存在活跃 `cargo`/`rustc`/`citadel-studio` 进程或越界/重解析点路径时拒绝执行，仅清理 `target/debug`、`target/release/{deps,build,incremental,.fingerprint,examples}` 与 `target/tmp/checks/*`，并核验 `target/ngx-sdk`、`target/release/citadel-studio.exe` 与 `assets/baked_dag` 完好。
- **[GPU 验收脚本](../scripts/check-gpu.ps1)**：基准同时启用 `--validate-resources` 与 `--check-queues standard`，要求 `live = 0, faults = 0` 且零溢出/丢弃；晴天 13.5 时 VSM 路线额外核对阴影页命中与体素投影，独立[日间对照](../crates/engine-gpu-tests/tests/gpu_suite/optics/daylight.rs)验证同机位开关与恢复前后的受光差异。
- **画质门禁（`--quality-gate`）**：固定原生 1280×720 TAA，校验亮度、对比度、几何覆盖、深度变化（含原始与排除 1 ULP 舍入）、抖动相位、运动与三帧反转。排查先看 `quality.json` 的 `failures` / `limits` / `cases`，再查 PNG、热力图与可见性 CSV；阈值详见[采集手册](modules/engine-harness.md)。
- **GPUI 窗口验收**：校验主窗口有效视口、默认无面板、`--ui-tab assets` 显示资产面板及退出零残留资源；单进程超 5 分钟自动终止并判失败，结合 stdout/stderr 日志定位。

## 单独复测 GPU 与阈值维护

```powershell
cargo build --release --locked -p citadel-studio
.\target\release\citadel-studio.exe --scene afterlight --quality-gate target/tmp/afterlight
.\target\release\citadel-studio.exe --scene meadow --quality-gate target/tmp/meadow
.\target\release\citadel-studio.exe --scene afterlight --hour 13.5 --clouds clear --shadows vsm --validate-resources --benchmark 40 --check-queues vsm
```

`--quality-gate` 仅接受内置路线（默认 Afterlight）；自定义时钟、机位、分辨率或 HUD 排查使用 `--flicker-audit`，队列超限负例沿用原基准模式单独验证降级与恢复。有意调整美术或采样策略时，须同设备多轮对照基线静帧与运动片段并记录依据，再同步更新[画质判定](../crates/engine-harness/src/capture/quality.rs)、负例与[验证记录](validation.md)；禁止自动用失败结果放宽阈值，生成的证据不得纳入 Git。
