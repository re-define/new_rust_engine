---
description: NewRustEngine 的模块边界、扩展入口、全量迁移、测试、验证与交付规范
---

# NewRustEngine 工程约定

适用于仓库根目录及所有子目录。先确认用户要的是审查、方案还是实施：只审查时给出证据、影响与建议，不改源码与 Git 历史；实施任务按下列规范执行，并遵守用户对范围、提交、推送和清理的明确要求。

## 开始前

1. 运行 `git status --short --branch`、`git diff --stat` 与 `git diff --cached --stat`，记录起始提交与用户已有修改，保留无关工作。并行多代理协作时先划定互不重叠的写入范围，由主协调者统一负责共享接口、编译/测试验证（避免并发争抢 `target/` 锁）与交付。
2. 先读涉及的[模块手册](docs/README.md)、[架构](docs/architecture.md)与[接口契约](docs/contracts-and-interfaces.md)，再核对生产调用点。包清单以 [Cargo.toml](Cargo.toml) 和 `cargo metadata --no-deps --format-version 1 --offline --locked` 为准。增删模块时同步更新架构图、手册索引与边界测试，不在本文件重复维护包数、文件树、结构大小或帧率。
3. 明确本次要守住的不变量、复现方式与成功判定；性能或画质任务先保留可复跑的原版基线，优先小范围对照定位根因再定改动范围。

## 1. 沿完整数据流迁移接口

- 明确数据创建者、写权限、发布/失效时机与回收责任；跨线程或跨帧须写清单位、容量、顺序、代次、失败与取消语义。
- 按“定义 → 生产者 → 消费者 → 退役”全仓追踪 Rust 符号、序列化键、代码生成器、Slang 字段、位掩码、绑定槽与资源名，覆盖 `crates/`、`apps/`、`scenes/`、`shaders/`、资产清单、脚本、测试与文档。
- 同批迁移交互宿主、无界面构建、烘焙器、评测工具、各场景包、阴影、光追与回退路径。修改磁盘协议时显式处理版本、缓存键与旧资产迁移或拒绝方式，以真实读写链验证并反查旧名称。

## 2. 单独处理清理与行为变更

- 迁移完成后删除被替代的入口、兼容包装、旧分支、无用字段、废弃缓存、孤立文件与重复工具，优先使用标准库或现有实现。删减 ABI 字段前核实显式布局与对齐。
- 禁止用 `#[allow(dead_code)]` 掩盖遗留代码（平台条件编译、构建生成代码和 FFI 绑定除外），也避免用 `#[allow(clippy::too_many_arguments)]` 规避参数过长（应聚合为类型化参数结构）。
- 纯清理须保持外部行为、默认值、画面与数据格式完全不变；缺陷修复、功能增删与跨区格式化分开说明。不要借清理裁剪有效的低频扩展路径或顺手引入过度配置框架。

## 3. 守住六层依赖与扩展边界

[模块边界测试](crates/engine-runtime/tests/module_boundaries.rs)检查直接生产依赖（含可选）、工作区可达闭包与指定源文件；构建依赖、测试依赖与运行时依赖分开评估。引入外部库时用 `cargo tree -e features -p <包名>` 核查实际特性与传递依赖。变更边界须同步更新测试与接口手册，禁止通过排除目录或关闭整组断言放行例外。

| 层/域 | 必须保持的依赖方向 |
| --- | --- |
| 引擎、场景与宿主 | `engine-*`、`render-*` 不依赖场景或宿主；场景仅直接依赖 `engine-sim`、`engine-render-api`，场景与模拟闭包排除运行时、渲染内核、渲染特性、Vulkan 与 UI。 |
| 世界与模拟 | `engine-world` 不引入物理、移动、动画或渲染执行器；`engine-uaf` 不直连 `engine-mover`/`engine-physics`，经 `engine_core::motion` 协作；场景经 `engine_sim::authoring` 访问底层类型。 |
| 渲染接口与内核 | `engine-render-api` 零世界/内核/特性/Vulkan 依赖；`render-*` 仅依赖 `engine-render-core` 且互不依赖，内核不反向依赖特性；两者均排除 `engine-world`，内核另排除 `engine-vfx`，由 `engine-runtime` 组装。 |
| RHI 与 RDG | `engine-rdg` 只用抽象硬件契约，零 Vulkan 与渲染内核依赖；除 `render-ngx` 原生桥接外，渲染特性不得直连 `ash` 或 Vulkan 后端；内核资源、信号、黑板与重构接口保持后端无关。 |
| 输入、HUD 与工作台 | `engine-input` 无工作区依赖，`native` 仅由宿主可选启用；`engine-hud` 仅依赖 `engine-gpu-abi`；`engine-ui` 仅经 `engine-telemetry` 接入，后者仅直连核心与任务包，模拟不启用 `bridge`。 |
| 工具与测试 | `engine-baker` 保持纯 CPU 零 GPU/UI/视频依赖；`engine-harness` 经运行时与渲染接口采集，不直连 UI/UAF/资产/渲染内核；`engine-gpu-tests` 仅允许开发依赖且无 UI，其他包不得依赖它。 |

### 优先使用的扩展入口

| 需求 | 首选入口 |
| --- | --- |
| 实体分类、玩法语义、材质分桶 | `TagRegistry`、`GameplayTagRegistry`、`MaterialPassRegistry`（底层只维护通用契约）。 |
| 场景或插件提供新帧数据 | `WorldExtractor` 写入 `SnapshotExtensions`（缓存归 `engine-sim`，不可变快照归 `engine-render-api`，静态页归 `engine-assets::static_page`）。 |
| 新渲染阶段或外部重构 | `RenderSystem` 声明产品与依赖 + `BlackboardSlot` 帧内传递；外部重构接入 `ReconstructionProvider`，明确注册、切换、回退与退役责任。 |
| 场景 HUD 与视口输入 | 提取器按序组合 `HudFrame` 由 `render-post` 叠加；主视口键鼠/手柄/振动归 `engine-input`，GPUI 管控制台与面板。 |
| 工作台与插件 | `EnginePlugin`、`UiCommandRegistry`、`TelemetrySections`、`StudioPanel`；默认只开画面与控制台，面板按命令打开，资产预览仅动预览相机。 |

先复用既有入口，仅在需要独立生命周期、依赖隔离或稳定可复用契约时拆新包；新增跨模块抽象须在手册写明动机与真实调用点，并约定重复注册、合并顺序与禁用回收规则。

### Rust、Slang 与 RDG 检查点

- 改共享结构或布局常量须同步核对 [GPU ABI](crates/engine-gpu-abi/src/lib.rs)、[Slang 声明生成器](crates/engine-shader-build/src/structs.rs)、Rust 实体与全部消费端，校验 Scalar Layout、`size_of`、`offset_of!`、位宽、数组步长与推送常量；生成头文件由构建产出，禁止手写副本。
- **布局一致之外更须核对语义**：明确单位、有效区间、哨兵值、历史有效期与前后帧区别；生产、检查、重试阶段必须使用同一套容量上限。
- RDG 显式声明读写、阶段、队列与依赖（含经 BDA 间接访问的相机、蒙皮与页表），确保瞬态别名区间互斥；持久历史按视口隔离，共享资源不可变；资源替换检查代次，GPU 引用按已完成时间线退役。

## 4. 按职责拆分

生产文件接近 600–800 行、函数接近 120–150 行或职责混杂时，动笔前先评估拆分，优先沿数据所有权、准备/提交、调度/执行或算法/设备录制边界切分。紧耦合热循环或单一 ABI 表可保持连续，避免只为行数增加薄转发层。大型测试迁入同名 `tests.rs` 或 `tests/`；增删或拆分 `.rs` 文件时同步更新对应 `docs/modules/<crate>.md` 源码树。

## 5. 按功能组织着色器

`shaders/` 根目录不放 `.slang`，按用途放入既有功能子目录（`lighting/` 下细分 `direct/`、`world_cache/`、`radiance/`、`gi/`）。新增、移动或删除着色器时，同步核查 `import`、`#include`、各包 `build.rs` 的 `ShaderTarget`、构建依赖追踪、生成头、光学契约与文档，确认受影响目标实际重编并反查旧路径；公共头文件变更须覆盖全部引用管线。

## 6. 在边界校验，显式处理失败

- 在 CLI、配置、磁盘解码、外部 FFI、设备返回值与跨线程发布边界校验输入；热路径复用既定不变量，内部假设优先 `debug_assert!`；容量乘法与地址计算分配前检查溢出。
- I/O、上传、编译与 GPU 错误带上下文传播，禁止用 `let _ =`、`.ok()` 或 `unwrap_or_default()` 吞掉真实失败（明确允许丢失的遥测或关停通知除外）；降级路径须可观测且保证当帧输出完整。
- 异步结果发布前核验请求/场景/资产代次，覆盖取消、切场景、迟到回执、槽复用与同路径重载；票据与预算只归还一次，禁止在工作线程阻塞等待同一任务池。

## 7. 通过能力与类型化配置选择路径

依据设备能力、目标平台、`RenderConfig` 或显式 CLI 参数选择路径。禁止新增环境变量保留旧实现、切试验算法或掩盖错误，仅允许工具链与 SDK 定位类输入（如 `OUT_DIR`、`SLANGC`、`VULKAN_SDK`、`NGX_SDK_ROOT`、`NGX_RUNTIME_DIR` 与平台目录）。实验探针留在隔离副本，合并前移除。

## 8. 测试真实不变量、最小夹具与复用规则

1. **按最小成本分层落位，拒绝错位与超重夹具**：
   - 纯 CPU 逻辑（命令编码、帧包因果校验、时钟、调度、布局、状态机）只放纯 CPU 包的常规单测，禁止挂在 `engine-gpu-tests` 或无故创建 `VulkanDevice`。
   - 光学、材质、HUD、重构、DAG 等合成几何真机测试须使用轻量合成 `EngineRuntime`（仅装配必需大气/光源），**仅在真正验证城区流送、大世界光照/VSM 阴影、人群或 HLOD 过渡时才加载完整 `afterlight`/`meadow`**。
2. **复用重型设备与运行时，严控跨阶段状态隔离**：
   - 同主题的 Vulkan/GPU 用例优先合并为多阶段测试，复用 `VulkanDevice`、`EngineRuntime` 与测试着色器编译缓存（`OnceLock`）。多阶段复用既能大幅缩短真机耗时，也能顺带暴露单次冷启测不到的运行时配置热切、瞬态堆别名哈希遗漏与历史失效缺陷。
   - 合并阶段须在阶段间显式清理临时实体、恢复配置并按需标记切镜/历史重置；依赖冷启动的断言（如冷自动曝光）须置于首阶段。
3. **只测真实不变量，清理低信噪比用例**：
   - 修复缺陷先留可复现失败条件再验证修复；优先覆盖边界、确定性、并发、资源生命周期、跨语言 ABI 与真实生产路径。
   - 禁止编写或保留仅测零生产调用测试桩、透传默认常量、复制实现公式、纯访问器往返、空断言，或已被更强套件严格覆盖的窄子集用例；同步删除无用测试辅助函数，不得用 `#[allow(dead_code)]` 留存。
4. **严守门槛与门禁过滤契约**：
   - 优化前后保持相同输入与验收门槛，失败先查数据、预热、时钟、驻留与实际分支；禁止通过放宽阈值、关闭功能、加 `#[ignore]` 或缩减覆盖过关（预期行为确有变更时须留新旧对照与依据）。
   - 重命名、合并或删除用例前，先检索 [check.ps1](scripts/check.ps1)、[check-gpu.ps1](scripts/check-gpu.ps1) 的必跑过滤名清单与模块手册引用，避免 libtest 空过滤返回 0 造成假绿。
5. **隔离真机串行回归并如实统计**：
   - 依赖真实 GPU 且须串行（`--test-threads=1`）的端到端回归归入 `engine-gpu-tests` 与 `optical_shader_contracts` 并标 `#[ignore]`；常规 `cargo test --workspace` 尽量避免新增未忽略的真实 `VulkanDevice` 创建或重复拉起 `slangc`。
   - 报告结果分别列出通过、失败、跳过及原因，不把重叠运行的用例数相加。

## 9. 按改动选择验证

统一验证入口为 [check.ps1](scripts/check.ps1) 与 [pre-push](.githooks/pre-push)，详细项与失败定位见[自动化手册](docs/automation.md)。Windows 上始终通过 PowerShell 7 调用（如 `pwsh -NoProfile -File scripts/check.ps1 -Suite Workspace`），逐条检查 `$LASTEXITCODE`，失败即止。临时报告、抓帧与基准写入独占的 `target/tmp/<任务目录>/`。

- **日常开发**：`pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts`（快速校验架构边界与文档）、`-Suite Workspace`（格式、零警告 Clippy、无界面宿主、原生输入与全工作区单测）。
- **涉及渲染/GPU 或推送前**：`-Suite All`（存在 `NGX_SDK_ROOT` 或 `target/ngx-sdk` 时加 `-Dlss`），串行覆盖光学契约、真机 GPU 套件、Release 宿主、双场景基准/队列校验/画质门禁、日间 VSM 与 GPUI 窗口闭环。
- **纯文档改动**：跑 `cargo test --locked -p engine-runtime --test documentation`；改动画/移动手册补跑 `cargo test -p engine-uaf`，改 HUD 示例补跑 `cargo test -p engine-hud -p engine-sim --doc`。

### 按风险追加验证（超出默认门禁或重点核查项）

| 改动范围 | 追加验证与通过条件 |
| --- | --- |
| 宿主、窗口、输入 | 覆盖失焦、控制台切换、场景热切/重载与手柄断连；区分模拟事件、真实窗口与物理手柄结果。 |
| ECS、区块、流送 | 对照全量查询的实体、顺序与结果，查每帧预算、卸载、强制收敛、重访与在途取消；用 `partition_bench` 分开报告收敛、P95、卸载与查询耗时，不把局部查询加速换算为整帧收益。 |
| RHI、RDG、GPUScene、流送或着色器 | 核对资源释放 `live = 0`、`faults = 0`，正常负载 `overflow = 0`、`overflow_frames = 0`、实例丢弃为 0；故意超限测试另验隔离、重试与恢复。 |
| 阴影、光追、后端切换 | 按影响追加 `--ray-backend khr-tlas`、`--ray-backend khr`、`--rays screen`；容量/驻留/长时问题补跑 240 帧及以上路线。 |
| 画质、曝光、降噪、重构、HUD | 同机位静帧与关键帧查亮度、裂缝、遮挡、残影与 HUD 顺序；自定义对照用 `--flicker-audit` 分开比较 4 组抖动/运动；涉 NGX 时另验 `--features dlss` 与失败回退。 |

### 回归定位与性能测量

- 记录提交、资产/格式版本、设备、驱动、构建特性、分辨率、机位、时钟、预热、采样帧数与缓存状态；历史对比用匹配资产与 ABI，隔离副本每次只换一项，核对 Rust 传参、绑定与调度，不单按 `.slang` 筛嫌疑提交。
- 真机套件与基准严格串行，资源校验、GPU 时间戳、录制与正常吞吐分开测量；同路线交替跑新旧版本，报告多轮中位数、波动、尾部延迟与显存代价，分别解释游戏线程、渲染线程、帧槽等待与 GPU 时间（并发队列耗时不直接相加）。缺设备/SDK/资产时明确说明未验证路径，参照[实测记录](docs/validation.md)。

## 10. 同批更新相关文档

| 变更内容 | 须同步的文档 |
| --- | --- |
| 模块职责、公开接口、源码树、算法或测试 | [模块索引](docs/README.md)与对应 `docs/modules/<crate>.md`（增删包同步增删手册） |
| 分层、线程、帧流水线或 Pass 拓扑 | [系统架构](docs/architecture.md)、[项目入口](README.md)、[模块索引](docs/README.md) |
| 内存、归档版本、GPU 布局、位域或编码 | [数据结构与 ABI](docs/data-structures-and-abi.md)（注明旧格式与缓存处理） |
| Trait、ECS 钩子、消息、关系、插件、渲染图或边界 | [契约与接口](docs/contracts-and-interfaces.md)与守护测试 |
| 已登记问题、建议或对照实验 | [架构审计](docs/architecture-audit.md)、[逐模块审查](docs/module-review.md)、[实测记录](docs/validation.md) |

区分历史记录与当前行为：手册写稳定契约与验证法，实验记录留复现条件与实测值。提交前过一遍 `documentation` 测试，核查相对链接、路径大小写、源码树与过期名称。

## 11. 分批提交、核实远端、保护交付物

1. 实施完成后运行 `git status --short`、`git diff --stat`、`git diff --cached --stat` 与 `git diff --check`，逐文件核对未跟踪、已暂存与未暂存改动；仅用 `git add -- <具体路径>` 并复查 `git diff --cached --check`，禁止整仓暂存或提交缓存、原始 CSV、临时抓帧、个人路径与密钥。
2. 将可独立验证或撤回的改动拆为原子提交，锁步的生产者、消费端、回归测试与文档同批提交，确保每个提交独立可构建；提交说明写清行为、原因与验证依据。
3. 推送前运行 `git config --show-origin --get core.hooksPath` 核实本地钩子，保留既有检查。[pre-push](.githooks/pre-push) 要求工作树与待推 `HEAD^{tree}` 一致且无未跟踪构建/源码/文档文件，并在传输前自动执行 `-Suite All`（有 NGX SDK 时自动加 `-Dlss`）。主线执行 `git push origin main`，再用 `git ls-remote origin refs/heads/main` 核对 `git rev-parse HEAD`；遇到远端分叉先查明差异，禁止强推或覆盖用户工作。
4. 远端核实且确认无活跃构建/宿主后，保存交付证据并按目标目录、绝对路径与重解析点校验待删路径（拒绝越界、未知文件与链接），先 `cargo clean --profile dev --dry-run --verbose` 确认范围再执行。清理仅限 `target/debug`、`target/release/{deps,build,incremental,.fingerprint,examples}` 与本轮临时输出；**必须保留 `target/ngx-sdk`、`target/release/citadel-studio.exe`、`assets/baked_dag/` 及可复用资产缓存**，禁止整目录清理 `target` 或含交付二进制的 `release`，禁止清空回收站或删除其他任务产物。
5. 最后复核工作树、远端提交与保留文件，向用户如实汇报结果、影响、验证范围、未完成项与已知局限。
