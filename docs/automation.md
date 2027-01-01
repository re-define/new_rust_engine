# 从本地复现到推送前验收

所有检查先在本地运行。[pre-push 钩子](../.githooks/pre-push) 在传输对象前调用 [PowerShell 7 脚本](../scripts/check.ps1)，任何阶段失败都会中止本次推送。先用最小套件定位问题，再执行与交付范围一致的完整检查。

| 当前改动 | 首次运行 | 如何判断下一步 |
| --- | --- | --- |
| 文档、依赖或目录 | `pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts` | 查手册、边界、脚本和可执行示例。外链和说明是否符合行为仍需人工核对 |
| 流送与跨区 | `pwsh -NoProfile -File scripts/check.ps1 -Suite Streaming` | 对照收敛、P95、卸载、激活查询和迁移，再核对[流送实测](validation.md)条件 |
| 独立游戏与发布 | `pwsh -NoProfile -File scripts/check.ps1 -Suite Game` | 查[发布](game-projects.md)完整性与[两条窗口路线](game-validation.md)，物理输入单列 |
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

钩子跳过纯删除。非删除引用要求目标树与当前 HEAD 相同，已有远端引用还要通过 `git diff --check`。核对实际工作树和待推送对象，验证前后都拒绝未提交修改及输入目录内未跟踪且未忽略的文件，包括 `games/`。不同版本分别检出验证。

## 手动执行与检查套件

在仓库根目录用 PowerShell 7 运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite <套件>`。脚本校验每步退出码。关键用例改名时只改测试和[必跑清单](../scripts/required-tests.json)。[仓库检查](../crates/engine-runtime/tests/repo_hygiene.rs)独立校验分组、来源、唯一性与忽略标记。[执行检查](../scripts/test-gates.ps1)要求每组实际通过且逐项出现成功记录，拒绝整组漏跑、重复、零匹配和 GPU 套件过滤。DLSS 须同时通过基础 GPU 项和特性项。

| 套件 | 执行内容 |
| --- | --- |
| `Contracts` | 解析 PowerShell 文件，检查架构、文档与仓库规则。单独执行时追加 UAF、音频场景烘焙及 HUD 和仿真文档测试。无需创建 GPU 设备 |
| `Workspace`（默认） | 格式、所有目标 Clippy 零警告、三组契约、无界面 Studio、原生输入与内存音频、全工作区测试。工作区覆盖上述示例，全套用 `--test-threads=1` 串行，避免底层 Vulkan 设备测试互相争用 |
| `Streaming` | Release 下先用 `query_bench` 核对 10 万行的三种活跃分布，再用 `projection_bench lights` 在持有旧快照时交替修改与复用共享页。对 10 万行 mesh 和 linked 区块运行 `partition_bench`，对集中、交错和独立区块对各运行 240 轮 `migration_bench`。校验写入范围、旧帧内容、页数、顺序、容量与句柄，耗时只记录，不以单次波动判退化 |
| `Gpu` | 串行运行光学与 GPU 测试、Release 宿主、双场景队列与画质门禁、日间 VSM、真实季节循环、两项 GPUI 窗口验收 |
| `Game` | [临时发布脚本](../games/skyway/check-export.ps1)新建仓库外的 Windows x64 Release 目录，校验原包、缺文件、等长改写与恢复。关闭标准输出管道核对四帧窗口退役与报告。隔离搜索路径，分开执行两条路线的资源校验和抓图，覆盖冷缓存、热缓存、禁写缓存。报告保留在仓库，结束时清理本轮临时包 |
| `All` | 按顺序执行 `Workspace`、`Streaming`、`Gpu` 和 `Game`。推送前钩子在本地执行全套，检测到 `NGX_SDK_ROOT` 或 `target/ngx-sdk` 时追加 `-Dlss` 的特性检查及 GPU 测试 |

每轮输出写入独占目录 `target/tmp/checks/<时间>/`（`-ReportName` 可自定义新名，禁止复用旧目录）。窗口验证会短暂弹出 Studio 并自动关闭，期间保持桌面可用且勿手动提前关闭；脚本直接启动 Cargo JSON 返回的本次构建产物，校验时的 FPS 不作性能对照。

启用 `--check-queues` 时按[反馈帧号](modules/engine-harness.md)验收。以 `--benchmark 240` 为例，当前双槽下有 10 帧预热、240 帧测量和 2 帧排空，共 252 次提交。额外提交不计入吞吐、时间戳和 CSV。未开启队列检查的普通基准没有排空帧。

### 何时还要做对照

- **交互与设备**。逻辑回放能验证调度和渲染。改宿主与输入时另查失焦、控制台切换、场景热切、重载、手柄断连，分别记录模拟事件、窗口操作和物理设备。
- **流送与内存**。用全量查询对照结果与顺序，覆盖限额、取消、收敛、卸载和重访。驻留问题追加至少 240 帧路线。区分活跃字节、池保留、容量高水位和进程内存，局部测速不能换算成整帧收益。
- **GPU 与光照**。核对 `live = 0`、`faults = 0`，正常负载零溢出帧、零队列溢出和实例丢弃。超限另验回退、重试和恢复。改阴影或光追时按设备选 `--ray-backend khr-tlas`、`--ray-backend khr`、`--rays screen` 并核对实际后端。涉及 NGX 时另验初始化与运行中失败回退。
- **画质与性能**。同机位检查亮度、裂缝、遮挡、残影和 HUD 顺序。记录版本、资产格式、设备驱动、特性、分辨率、机位、时钟、缓存、预热与样本。一次只改一项，同路线交替新旧，报告中位数、波动、尾部与显存。区分游戏线程、渲染线程、帧槽等待和 GPU 时间，不能累加并发队列。详见[实测方法](validation.md)。

## 根据失败日志定位责任包

- **[架构边界](../crates/engine-runtime/tests/module_boundaries.rs)**：基于离线锁定 Cargo 元数据校验六层拓扑、直接与传递依赖、可选特性转发及后端泄漏，先查报错依赖链再对照[接口契约](contracts-and-interfaces.md)。
- **[文档一致性](../crates/engine-runtime/tests/documentation.rs)** 根据 Cargo 元数据检查手册、生成目录、源码树、相对链接的实际大小写及 Markdown 锚点。检查直接写出的 Cargo 包名和 PowerShell 脚本路径，不执行文档里的任意命令。[编写规范](writing-guide.md)区分已执行示例与需人工核实的说明。
- **[仓库卫生](../crates/engine-runtime/tests/repo_hygiene.rs)** 一次读取 `crates/`、`apps/`、`scenes/` 和 `games/` 的 Rust 文件。按词法单元检查直接和条件 `allow`、环境变量字面量白名单、测试忽略属性、测试设备创建与固定用例名。生产文件上限 700 行，测试文件 800 行。着色器由编译目标和设备测试入口沿 [Slang 依赖](modules/engine-shader-build.md)检查可达性。宏展开、别名和运行时行为仍须结合编译与实测。
- **[缓存清理](../scripts/clean-cache.ps1)** 默认预演，`-Apply` 执行，`-KeepChecks` 保留报告。先检查构建与 Studio 进程、目标及其父目录和子树的重解析点。只清理本仓库 `target/debug`、`target/tmp/checks/*` 以及 `target/release` 和 `target/x86_64-pc-windows-msvc/release` 下的 `deps`、`build`、`incremental`、`.fingerprint` 与 `examples`，不跟随自定义 Cargo 输出目录。核对 NGX SDK、Release 可执行文件及烘焙资产仍在。
- **[GPU 验收脚本](../scripts/check-gpu.ps1)**：基准同时启用 `--validate-resources` 与 `--check-queues standard`，要求 `live = 0, faults = 0` 且零溢出/丢弃；晴天 13.5 时 VSM 路线额外核对阴影页命中与体素投影，独立[日间对照](../crates/engine-gpu-tests/tests/gpu_suite/optics/daylight.rs)验证同机位开关与恢复前后的受光差异。
- **画质门禁（`--quality-gate`）**：固定原生 1280×720 TAA，校验亮度、对比度、几何覆盖、深度变化（含原始与排除 1 ULP 舍入）、抖动相位、运动与三帧反转。所有抖动采样均检查相邻色帧不得重复、反向深度显著变化比例至少为 1%，包括场景预设机位和运动组。反转像素上限只对冻结组生效。排查先看 `quality.json` 的 `failures` / `limits` / `cases`，再查 PNG、热力图与可见性 CSV；阈值详见[采集手册](modules/engine-harness.md)。
- **GPUI 窗口验收**：校验主窗口有效视口、默认无面板、`--ui-tab assets` 显示资产面板及退出零残留资源；单进程超 5 分钟自动终止并判失败，结合 stdout/stderr 日志定位。

## 单独复测 GPU 与阈值维护

从仓库根运行下面的命令。[构建助手](../scripts/release-binary.ps1)按 Cargo 本次返回的产物启动，兼容自定义目标目录。

```powershell
. ./scripts/release-binary.ps1
$studio = Build-ReleaseBinary -Name citadel-studio
$run = Join-Path 'target/tmp' ("quality-" + [guid]::NewGuid().ToString('N'))
foreach ($scene in 'afterlight','meadow') {
    & $studio --scene $scene --quality-gate (Join-Path $run $scene) | Out-Host
    if ($LASTEXITCODE -ne 0) { throw "Quality gate failed for $scene" }
}
& $studio --scene afterlight --hour 13.5 --clouds clear --shadows vsm --validate-resources --benchmark 40 --check-queues vsm | Out-Host
if ($LASTEXITCODE -ne 0) { throw 'VSM check failed' }
```

`--quality-gate` 仅接受内置路线（默认 Afterlight）；自定义时钟、机位、分辨率或 HUD 排查使用 `--flicker-audit`，队列超限负例沿用原基准模式单独验证降级与恢复。有意调整美术或采样策略时，须同设备多轮对照基线静帧与运动片段并记录依据，再同步更新[画质判定](../crates/engine-harness/src/capture/quality.rs)、负例与[验证记录](validation.md)；禁止自动用失败结果放宽阈值，生成的证据不得纳入 Git。
