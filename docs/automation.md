# 推送前的本地检查

所有检查在开发机运行。Git 的 [pre-push 钩子](../.githooks/pre-push)在传输 Git 对象之前调用[统一脚本](../scripts/check.ps1)。任一步失败都会阻止这次推送。无需 GitHub Actions、远程执行器或仓库密钥。

## 当前仓库与新克隆

本机使用 Git for Windows、PowerShell 7（`pwsh`）、MSVC 和 rustup。[项目工具链](../rust-toolchain.toml)锁定编译器、Clippy 和 rustfmt。构建用的 Slang 编译器从已有的 `SLANGC` 或 PATH 获取。完整检查还需要场景资产、可用的 Vulkan 设备、驱动和可打开交互窗口的 Windows 桌面。先看[运行要求](../README.md)和[可选 NGX 依赖](modules/render-ngx.md)。

Git 不会复制开发机的本地配置。新克隆先检查现有钩子路径。若已有自定义钩子，保留并串接原检查。新仓库可在根目录一次性启用。

```powershell
git config --show-origin --get core.hooksPath
git config --local core.hooksPath .githooks
git rev-parse --git-path hooks/pre-push
```

正常提交后执行 `git push` 即可。钩子只对有内容要推送的引用运行，纯删除不启动 GPU。推送目标必须与当前检出的 Git 树相同。开始和结束时都核对已跟踪文件，并检查脚本、源码、资产、文档及着色器目录中未跟踪且未被忽略的输入。这样测试不会因本机额外存在一个源文件而误通过。推送不同内容的分支时分别检出和验证。失败后修正原因、提交并重试。

## 手动复现

在仓库根目录的 PowerShell 7 中运行下列任一命令。Git 钩子调用 PATH 中的 `pwsh -NoProfile -NonInteractive`，保留本机执行策略。可用 `pwsh --version` 确认入口。

```powershell
.\scripts\check.ps1 -Suite Contracts
.\scripts\check.ps1 -Suite Workspace
.\scripts\check.ps1 -Suite Gpu
.\scripts\check.ps1 -Suite All -Dlss
```

| 范围 | 实际执行内容 |
| --- | --- |
| `Contracts` | 三组自动测试分别检查架构边界（`module_boundaries`）、文档一致性（`documentation`）与仓库卫生（`repo_hygiene`：禁用 `#[allow(dead_code/too_many_arguments/warnings)]`、环境变量白名单、着色器目录与零孤立、源码行数上限、测试 `#[ignore]`/`VulkanDevice` 隔离及门禁过滤名）。无需创建 GPU 设备。 |
| `Workspace`（手动默认） | 格式、工作区 Clippy 零警告、三组契约、无界面宿主检查和测试、原生输入、完整工作区测试。部分常规单元测试也会创建 Vulkan 设备。 |
| `Gpu` | 串行执行光学着色器、独立 GPU 套件、Release 宿主构建、双场景基准和画质对照、日间 VSM、两个 GPUI 窗口的开关验证。 |
| `All`（推送时） | 先执行 `Workspace`，再执行 `Gpu`。设置了 `NGX_SDK_ROOT` 或已有 `target/ngx-sdk` 时，钩子同时加入 `-Dlss`，额外执行带 NGX 的 Clippy 和全套 GPU 测试。 |

每轮自动生成独立的 `target/tmp/checks/<时间>/`。可传 `-ReportName` 指定新目录名。重复名称会报错，避免拿到旧报告。窗口检查会短暂打开 Studio 并自动关闭，提前手动关闭会导致验收失败。测试期间保持桌面可用。真机任务串行运行。脚本读取 Cargo 本次构建返回的可执行文件路径，避免误用其他目标目录中的旧版本。校验时的 FPS 不用于性能比较。

## 如何定位失败

- [架构测试](../crates/engine-runtime/tests/module_boundaries.rs)根据离线锁定的 Cargo 清单核对分层、生产依赖、可选依赖、特性转发和后端访问。先看报错的依赖路径与特性来源，再查[接口约定](contracts-and-interfaces.md)。新增模块须声明所在层和允许的依赖方向。
- [文档测试](../crates/engine-runtime/tests/documentation.rs)比对模块手册、分层清单、架构图以及目录和文件引用。路径区分大小写，诊断给出文档位置。外部网页、链接锚点和自然语言算法描述仍需人工复核。动画图示例继续由 `engine-uaf` 的测试读取。
- [卫生测试](../crates/engine-runtime/tests/repo_hygiene.rs)扫描 `crates/`、`apps/`、`scenes/` 与 `shaders/`：拒绝代码中的 `#[allow(dead_code)]` / `#[allow(clippy::too_many_arguments)]` / `#[allow(warnings)]`，限制 `env::var*`/`env!` 为工具链与 SDK 白名单字面量，校验 `.slang` 均位于规范功能子目录且零孤立引用，强制生产文件 `<= 700` 行 / 测试文件 `<= 800` 行，强制 `engine-gpu-tests` 全量 `#[ignore]` 且禁止非 GPU 常规单测滥用 `#[ignore]` 或新增 `VulkanDevice::new`，并静态校验 `check.ps1`/`check-gpu.ps1` 必跑测试名存在。
- [缓存清理脚本](../scripts/clean-cache.ps1)在推送核实后替代手工清理：默认 dry-run 预览，加 `-Apply` 执行清理。脚本拒绝存在活跃 `cargo`/`rustc`/`citadel-studio` 进程或越界/重解析点路径，仅清理 `target/debug`、`target/release/{deps,build,incremental,.fingerprint,examples}` 与 `target/tmp/checks/*`，并核验 `target/ngx-sdk`、`target/release/citadel-studio.exe` 与 `assets/baked_dag` 完好。
- [GPU 脚本](../scripts/check-gpu.ps1)核对关键测试确实执行。基准开启资源校验和 `--check-queues standard`，拒绝空画面计数、DAG 溢出、阴影重试或丢弃、动态光追实例丢弃。Afterlight 的晴天 13.5 时 VSM 路线还需实际请求、命中、更新阴影页并投射体素。独立的[画面对照](../crates/engine-gpu-tests/tests/gpu_suite/optics/daylight.rs)在同一机位关闭再恢复阴影，比较树冠、路缘和受光路面的变化。
- 两套 `--quality-gate` 固定原生 1280×720 TAA，校验亮度、对比度、几何覆盖、深度变化、抖动相位、运动及闪烁。报告同时记录原始深度变化和排除 1 ULP 舍入后的变化。轮换投影不能复用上帧颜色，运动组须逐帧超过静止抖动的影响。先看每个场景的 `quality.json` 中的 `failures`、`limits`、`cases`，再看对应 PNG、热力图和可见性 CSV。脚本还检查证据文件、资源释放和进程退出码。单项 `passed` 仅表示画质判定。详细分组、阈值与单位见[采集手册](modules/engine-harness.md)。
- GPUI 测试要求主窗口完成渲染、默认无面板、显式资产面板可见，且关闭时释放所有受跟踪资源。每个 Studio 进程五分钟未退出时，脚本只终止该次启动的进程并判失败。结合该项的标准输出与错误日志定位。

## 单独复测 GPU

```powershell
cargo build --release --locked -p citadel-studio
.\target\release\citadel-studio.exe --scene afterlight --quality-gate target/tmp/afterlight
.\target\release\citadel-studio.exe --scene meadow --quality-gate target/tmp/meadow
.\target\release\citadel-studio.exe --scene afterlight --hour 13.5 --clouds clear --shadows vsm --validate-resources --benchmark 40 --check-queues vsm
```

画质门禁仅接受内置路线，默认 Afterlight。需要自定义时间、相机、输出尺寸或 HUD 时使用 `--flicker-audit` 诊断。故意压低队列容量的专项实验保留原来的基准模式，单独验证降级与恢复。

有意改变美术或采样策略时，保留原始基线，用相同设备、驱动、资产、场景和时钟多轮采集新旧结果。检查静帧和运动片段，记录改变原因与可接受波动，再同步更新[判定代码](../crates/engine-harness/src/capture/quality.rs)、负例和[验证记录](validation.md)。保留失败图像用于定位，禁止自动用失败结果重设阈值。生成的证据不纳入 Git。
