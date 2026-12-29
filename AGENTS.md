---
description: NewRustEngine 的模块边界、扩展入口、全量迁移、回归验证、文档与交付规范
---

# NewRustEngine 工程约定

适用于仓库根目录及所有子目录。先确认用户要的是审查、方案还是实施。只审查时给出证据、影响和建议，保持源码与 Git 历史不变。实施任务按下面十一项执行，遵守用户对范围、提交、推送和清理的明确要求。

## 开始前

1. 运行 `git status --short --branch`、`git diff --stat` 和 `git diff --cached --stat`。记录起始提交与用户已有修改，保留无关工作。已授权并行协作时，先分配互不重叠的写入范围，指定一人负责共享接口、合并、真机测试和交付。
2. 先读涉及的[模块手册](docs/README.md)、[架构](docs/architecture.md)与[接口契约](docs/contracts-and-interfaces.md)，再核对生产调用点。包清单以 [Cargo.toml](Cargo.toml) 和 `cargo metadata --no-deps --format-version 1 --offline --locked` 的输出为准。增删模块时更新架构图、手册索引和边界测试，避免在这里重复维护包数、文件树、结构大小或帧率。
3. 写出本次要守住的行为、如何复现问题、如何判定成功。性能或画质任务先保存可复跑的原版基线。优先从小范围对照定位原因，再决定改动范围。

## 1. 沿完整数据流迁移接口

- 先明确数据由谁创建、谁有写权限、何时发布、何时失效、谁负责回收。跨线程或跨帧还要写清单位、容量、顺序、代际、失败与取消语义。
- 按“定义 → 生产者 → 消费者 → 退役”追踪。全仓搜索 Rust 符号、序列化键、生成器、Slang 字段、位掩码、绑定槽与资源名。检索覆盖 `crates/`、`apps/`、`scenes/`、`shaders/`、资产清单和导出脚本、测试、示例与文档。
- 同批迁移交互宿主、无界面构建、烘焙器、评测工具、各场景包、阴影、光追与回退路径。修改磁盘协议时显式处理版本、缓存键、样例数据和旧资产的迁移或拒绝方式。用真实读写链验证，交付前反查旧名称和旧语义。

## 2. 单独处理清理与行为变更

- 迁移完成后删除被替代的入口、兼容包装、旧分支、无用字段、废弃缓存、孤立文件和重复工具。优先用标准库或现有实现。删除 ABI 字段前先核实显式布局与对齐。禁止用 `#[allow(dead_code)]` 掩盖遗留代码，平台条件编译、构建生成代码和 FFI 绑定除外。
- 纯清理保持外部行为、默认值、画面和数据格式不变。修复缺陷、增删功能、跨工作区格式化分别说明、分别审阅。不要借清理裁剪有效的低频路径或顺便引入一套可配置框架。

## 3. 守住六层依赖与扩展边界

[模块边界测试](crates/engine-runtime/tests/module_boundaries.rs)检查直接生产依赖、工作区可达依赖和指定源文件。可选生产依赖也在检查范围内。构建依赖、测试依赖与运行时依赖分开评估。引入外部库时用 `cargo tree -e features -p <包名>` 核查实际启用的特性和传递依赖。改变边界时同步修改测试与接口手册，禁止通过排除整个目录、关闭整组断言来放行单个例外。

| 模块 | 必须保持的方向 |
| --- | --- |
| 引擎、场景与宿主 | `engine-*`、`render-*` 不依赖场景或宿主。场景仅直接依赖工作区内的 `engine-sim`、`engine-render-api`。场景与模拟的依赖闭包排除运行时、渲染内核、渲染特性、Vulkan 和 UI。 |
| 世界与模拟 | `engine-world` 不引入物理、移动、动画或渲染执行器。`engine-uaf` 不直接依赖 `engine-mover` 或 `engine-physics`，通过 `engine_core::motion` 的 `MotionProgram`、`TraversalMotion` 协作。场景作者通过 `engine_sim::authoring` 使用底层类型。 |
| 渲染接口与内核 | `engine-render-api` 不依赖世界、渲染内核、特性包或 Vulkan。`render-*` 可依赖 `engine-render-core`，特性包之间保持独立，内核不反向依赖特性。两者均不得引入 `engine-world`，内核也不得引入 `engine-vfx`。由 `engine-runtime` 组装特性。 |
| RHI 与 RDG | `engine-rdg` 只使用抽象硬件契约，禁止 Vulkan 类型和渲染内核依赖。除 `render-ngx` 的原生句柄桥接外，渲染特性不得直接依赖 `ash` 或 Vulkan 后端。内核的资源、信号、黑板、重构接口保持后端无关。 |
| 输入、HUD 与工作台 | `engine-input` 无工作区依赖，原生输入仅由宿主可选启用。`engine-hud` 的工作区依赖仅限 `engine-gpu-abi`。`engine-ui` 仅通过 `engine-telemetry` 接入引擎，后者只直接依赖核心和任务包。模拟不启用遥测的 `bridge` 特性。 |
| 工具与测试 | `engine-baker` 保持纯 CPU，无 GPU、UI、视频依赖。`engine-harness` 通过运行时和渲染接口采集，禁止直连 UI、UAF、资产或渲染内核。`engine-gpu-tests` 只允许开发依赖，保持无 UI，其他包不得依赖它。 |

### 新功能放在哪里

| 需求 | 优先使用的入口 |
| --- | --- |
| 实体分类、玩法语义、材质分桶 | `TagRegistry`、`GameplayTagRegistry`、`MaterialPassRegistry`。底层只维护通用契约。 |
| 场景或插件提供新帧数据 | `WorldExtractor` 写入 `SnapshotExtensions`。提取缓存在 `engine-sim`，不可变快照归 `engine-render-api`，静态页描述归 `engine-assets::static_page`。 |
| 新渲染阶段或外部重构 | 通过 `RenderSystem` 声明产品与依赖，用 `BlackboardSlot` 传递帧内数据。外部重构接入 `ReconstructionProvider`。注册、切换、失败回退和退役都要有明确责任方。 |
| 场景 HUD、视口输入 | 提取器按注册顺序组合 `HudFrame`，由 `render-post` 的 `HudComposite` 叠加。主视口键鼠、手柄、振动和焦点释放归 `engine-input`。GPUI 处理控制台和面板。 |
| 工作台与插件 | 使用 `EnginePlugin`、`UiCommandRegistry`、`TelemetrySections` 和 `StudioPanel`。默认保留画面与控制台，面板按命令打开。资产预览只操作预览相机，保持场景实例布局只读。 |

先用现有入口实现具体需求。只有出现独立的生命周期、依赖隔离需求或可复用的稳定契约时才拆新包。新增跨模块抽象时，在相应手册里说明选择原因和一个真实调用点。给插件和快照扩展约定重复注册、多个生产者的合并顺序以及禁用后如何释放资源。

### Rust、Slang 与 RDG 的检查点

- 改共享结构或布局常量时同步核对 [GPU ABI](crates/engine-gpu-abi/src/lib.rs)、[Slang 声明生成器](crates/engine-shader-build/src/structs.rs)、Rust 实体与全部消费端。同步更新受影响定义，验证 Vulkan Scalar Layout、`size_of`、`offset_of!`、位宽、数组步长和推送常量。生成头文件由构建流程产生，禁止手工维护第二份。
- **布局一致还要检查含义。** 写清每个字段的单位、有效区间、哨兵、历史有效期、当前帧与上一帧的区别。生产、检查、重试必须使用同一套容量。VSM 检查阶段可以省略输出列表，仍须传入真实任务上限。
- RDG 显式声明读写、阶段、队列与依赖，包括通过设备地址间接访问的相机、蒙皮和页表。确认瞬态别名的使用区间互斥。持久历史按视口隔离，共享不可变资源。替换资源前检查资产代次，GPU 引用按已完成的提交时间线退役。

## 4. 按职责拆分

生产文件接近 600–800 行、函数接近 120–150 行或职责已经混杂时，动笔前先评估拆分。优先沿数据所有权、准备与提交、调度与执行、算法与设备录制的边界拆分。大型测试放进同名 `tests.rs` 或 `tests/`。紧耦合热循环、单一 ABI 声明表等有充分理由时可保持连续，避免只为行数增加转发层。

## 5. 按功能组织着色器

`shaders/` 根目录不放 `.slang`。按用途选择 `core/`、`sampling/`、`raytracing/`、`geometry/`、`material/`、`shadow/`、`lighting/`、`denoise/`、`effects/`、`post/`、`tests/`。直接光、世界缓存、辐射缓存和漫反射 GI 分别归 `lighting/{direct,world_cache,radiance,gi}/`。HUD 合成归 `post/`。

新增、移动或删除文件时，检查 `import`、`#include`、各包 `build.rs` 的 `ShaderTarget`、构建依赖追踪、生成头、光学契约、注释与手册。验证受影响入口实际重新编译，检索旧路径和旧模块名。公共文件变更要覆盖所有引用管线。

## 6. 在边界校验，显式处理失败

- 在 CLI、配置、磁盘解码、外部 FFI、设备返回值和跨线程发布边界校验数据。热路径复用已成立的不变量，内部假设优先用 `debug_assert!`。容量乘法和地址计算在分配前检查溢出。
- I/O、上传、编译和 GPU 错误要带上下文传播。禁止用 `let _ =`、`.ok()` 或 `unwrap_or_default()` 隐藏真实失败。明确允许丢失的遥测或关停通知要能说明理由。支持的降级路径应能观测并验证当帧输出完整。
- 异步结果发布前检查请求、场景或资产的代次。测试取消、切场景、迟到结果、槽位复用与同路径重载。票据和预算只能归还一次，禁止在工作线程阻塞等待同一任务池。

## 7. 通过能力与类型化配置选择路径

从设备能力、目标平台、`RenderConfig` 或显式 CLI 参数决定行为。禁止新增环境变量保留旧实现、切换试验算法或掩盖错误。仅允许构建系统、工具链和 SDK 路径定位等外部输入，例如 `OUT_DIR`、`SLANGC`、`VULKAN_SDK`、`NGX_SDK_ROOT`、`NGX_RUNTIME_DIR` 与平台目录。实验开关与探针留在隔离副本，合并前移除。

## 8. 测试真实不变量与失败路径

- 修复缺陷先保留可复现的失败条件，再验证修复。优先覆盖边界、确定性、并发、资源生命周期、跨语言 ABI 和真实生产路径。避免复制实现公式、自测常量、纯访问器往返、空断言、重复样例与绕开关键逻辑的模拟。
- 优化前后使用相同输入与验收标准。失败时先查数据、预热、时钟、资源驻留与实际执行分支。不得靠放宽阈值、关闭功能、改成 `#[ignore]` 或减少覆盖使回归通过。预期行为确实变化时，记录新旧对照与调整依据。
- 删除失效和孤立测试。显式依赖真机的 `engine-gpu-tests` 与 `optical_shader_contracts` 可标记忽略，按第 9 项另跑。报告通过、失败、跳过及原因，不把重叠运行的用例数相加。

## 9. 按改动选择验证

[本地检查脚本](scripts/check.ps1)与 [Git 推送钩子](.githooks/pre-push)是验证入口。执行步骤与适用条件见[自动化手册](docs/automation.md)。开发中可先运行 `.\scripts\check.ps1 -Suite Contracts`。推送前在本机运行全套检查，包含真实 GPU 和交互窗口。保留失败日志并定位原因，不能用跳过测试、放宽门槛或重写基线代替修复。

Windows 脚本和 Git 钩子统一使用 PowerShell 7（`pwsh`）。逐条检查原生程序的 `$LASTEXITCODE`，脚本失败时停止后续交付。临时基准、截图、视频、历史副本与日志写入本轮独占的 `target/tmp/<任务目录>/` 或会话临时目录。

### 所有代码改动的基础检查

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test -p engine-runtime --test module_boundaries --test documentation
# 先运行受影响包的单元及集成测试，再运行完整工作区
cargo test --workspace
```

纯文字调整检查路径、链接、命令和描述是否一致。凡文档参与编译或测试，实际运行引用它的测试。修改动画或移动手册要运行 `cargo test -p engine-uaf`，修改 HUD 示例要运行 `cargo test -p engine-hud -p engine-sim --doc`。

### 按风险追加检查

| 改动范围 | 追加验证与通过条件 |
| --- | --- |
| 宿主、窗口、输入 | `cargo clippy -p citadel-studio --no-default-features --all-targets -- -D warnings`、`cargo test -p citadel-studio --no-default-features`、`cargo test -p engine-input --features native`。检查失焦、控制台切换、场景重载和手柄断连。区分模拟事件、真实窗口与物理手柄验证。 |
| ECS、区块、流送 | 对照全量查询的实体、顺序和结果，检查每帧预算、卸载、强制收敛、重访及在途取消。用 `partition_bench` 分开报告收敛、P95、卸载和查询耗时。局部查询加速不能直接换算成整帧收益。 |
| RHI、RDG、GPUScene、流送或着色器 | 执行下方真机检查。资源释放后 `live = 0`、`faults = 0`，正常负载队列 `overflow = 0`、`overflow_frames = 0`、实例丢弃为 0。故意超限的测试另验隔离、重试与恢复。 |
| 阴影、光追、后端切换 | 补跑含体素投影的 Afterlight VSM，检查缓存命中、实际投影及丢弃。按影响覆盖 `--ray-backend khr-tlas`、`--ray-backend khr`、`--rays screen`。容量、驻留或长时运行问题追加 240 帧或更长路线。 |
| 画质、曝光、降噪、重构、HUD | 导出同机位静帧与关键帧，检查亮度、裂缝、遮挡、残影和 HUD 合成顺序。用 `--flicker-audit` 分开比较冻结无抖动、开启抖动、稳定抖动和真实运动。涉及 NGX 时在兼容设备另跑启用 `--features dlss` 的 GPU 套件和失败回退。 |

```powershell
cargo test --release -p engine-render-core optical_shader_contracts -- --ignored --test-threads=1
cargo test --release -p engine-gpu-tests -- --ignored --test-threads=1
cargo build --release -p citadel-studio
.\target\release\citadel-studio.exe --scene afterlight --validate-resources --benchmark 40 --check-queues standard
.\target\release\citadel-studio.exe --scene meadow --validate-resources --benchmark 60 --check-queues standard
# VSM 变更需要额外覆盖含体素投影的机位
.\target\release\citadel-studio.exe --scene afterlight --hour 13.5 --clouds clear --shadows vsm --validate-resources --benchmark 40 --check-queues vsm
.\target\release\citadel-studio.exe --scene afterlight --quality-gate target/tmp/afterlight
.\target\release\citadel-studio.exe --scene meadow --quality-gate target/tmp/meadow
```

### 回归定位和性能测量

- 记录提交、资产及格式版本、设备、驱动、构建特性、分辨率、机位、时钟、预热、采样帧数和缓存状态。历史版本使用匹配的资产与 ABI。在隔离副本中一次只替换一项，核对 Rust 传参、资源绑定与调度，不能仅按 `.slang` 文件变更筛选嫌疑提交。
- 真机套件和性能基准串行运行。资源校验、GPU 时间戳、录制与正常吞吐分别测量。相同路线交替运行新旧版本，报告多轮中位数、波动范围、尾部延迟和显存代价。分别解释游戏线程、渲染线程、帧槽等待及 GPU 时间。并发队列耗时不能简单求和。
- 缺少设备、SDK 或资产时，说明未验证路径和具体原因。参考[实测案例与复现条件](docs/validation.md)，其中数字只适用于报告记载的环境。

## 10. 同批更新相关文档

| 发生变化的内容 | 需要同步的资料 |
| --- | --- |
| 模块职责、公开接口、代码组织、算法或测试 | [模块索引](docs/README.md)与对应的 `docs/modules/<crate>.md`。新增或删除包时同步增删手册。 |
| 分层、线程、帧流水线或 Pass 拓扑 | [系统架构](docs/architecture.md)、[项目入口](README.md)、[文档导航](docs/README.md) |
| 内存、归档版本、GPU 布局、位域或编码 | [数据结构与 ABI](docs/data-structures-and-abi.md)，注明旧格式与缓存处理方式 |
| Trait、ECS 钩子、消息、关系、插件、渲染图或边界规则 | [契约与接口](docs/contracts-and-interfaces.md)及对应守护测试 |
| 已登记问题、改进建议或对照实验 | [架构审计](docs/architecture-audit.md)、[逐模块审查](docs/module-review.md)、[验证记录](docs/validation.md)中受影响的部分 |

区分历史结果与当前行为。手册说明稳定契约和如何验证，实验记录保存复现方法与测量结果。更新规则时检查引用它的导航和示例。提交前检查相对链接、路径大小写、示例与过期名称。

## 11. 分批提交、核实远端、保护交付物

1. 完成实施任务后运行 `git status --short`、`git diff --stat`、`git diff --cached --stat` 和 `git diff --check`。逐文件核查未跟踪、已暂存和未暂存内容。只用 `git add -- <具体路径>`，再用 `git diff --cached --check` 核对。禁止整体暂存、提交缓存、原始测试 CSV、临时抓帧、个人路径或密钥。
2. 将可独立验证或撤回的改动拆成原子提交。需要锁步的生产者、消费端、回归测试和文档一起交付，保持每个提交可构建。提交说明写清行为、原因和验证依据。
3. 按任务要求推送当前分支。运行 `git config --show-origin --get core.hooksPath` 核实本地钩子，保留已有的其他检查。本仓库的 [pre-push](.githooks/pre-push) 在发送代码前校验实际推送的树并运行 `-Suite All`。主线执行 `git push origin main`，再用 `git ls-remote origin refs/heads/main` 对比 `git rev-parse HEAD`。其他分支同步替换分支名。遇到远端分叉先查明差异，禁止强推或覆盖用户工作。
4. 远端核实成功后清理本轮无用构建缓存。先保存交付证据，确认没有活跃构建或宿主，检查 Cargo 的实际目标目录、绝对路径、重解析点和内容。交付材料另存并核对后，直接删除确认属于本轮的临时产物。清理前检查待删路径，拒绝越界路径、未知文件和链接。优先用 `cargo clean --profile dev --dry-run --verbose` 检查调试构建的范围，确认后才执行相应清理。
5. 清理范围包括 `target/debug`、`target/release/{deps,build,incremental,.fingerprint,examples}` 和本轮临时输出。**保留 `target/ngx-sdk`、`target/release/citadel-studio.exe`、`assets/baked_dag/` 与其他可复用资产缓存。** 不对整个 `target` 或含交付程序的 `release` 直接执行全量清理。不得清空回收站或删除其他任务的输出。
6. 最后复核工作树、远端提交和保留文件。向用户给出实际结果、影响、验证范围、未完成项和已知局限。
