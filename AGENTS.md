---
description: NewRustEngine 的人工工程判断、扩展入口、迁移、测试与交付规范（机械约束由自动化门禁守护）
---

# NewRustEngine 工程约定

适用于仓库根目录及所有子目录。先确认用户要的是审查、方案还是实施：只审查时给出证据、影响与建议，不改源码与 Git 历史；实施任务遵守本规范及用户对范围、提交和推送的明确要求。

> **机械规则已全量自动化**：六层依赖与源码泄漏（[module_boundaries.rs](crates/engine-runtime/tests/module_boundaries.rs)）、手册链接与源码树（[documentation.rs](crates/engine-runtime/tests/documentation.rs)）、禁用 `#[allow]` / 环境变量白名单 / 着色器目录与孤立检测 / 文件行数上限 / `#[ignore]` 与 `VulkanDevice` 隔离 / 门禁过滤名（[repo_hygiene.rs](crates/engine-runtime/tests/repo_hygiene.rs)）、全量真机验收（[check.ps1](scripts/check.ps1) 与 [pre-push](.githooks/pre-push)）以及安全缓存清理（[clean-cache.ps1](scripts/clean-cache.ps1)）均由工具链强制执行，本文件仅保留自动化无法替代的设计与工程判断规则。

## 开始前

1. 运行 `git status --short --branch`、`git diff --stat` 与 `git diff --cached --stat`，记录起始提交并保留用户已有修改。并行多代理协作须先划定互不重叠的写入范围，由主协调者统一负责共享接口、`cargo` 验证（避免争抢 `target/` 锁）与交付。
2. 先读涉及的[模块索引](docs/README.md)、[架构](docs/architecture.md)与[接口契约](docs/contracts-and-interfaces.md)，再核对生产调用点；包清单以 [Cargo.toml](Cargo.toml) 和 `cargo metadata --no-deps --format-version 1 --offline --locked` 为准。
3. 明确本次要守住的不变量、复现方式与验收标准；性能或画质任务先保留可复跑基线，优先小范围对照定位根因。

## 1. 沿完整数据流迁移并分离清理

- 明确数据创建者、写权限、发布/失效时机与回收责任；跨线程或跨帧写清单位、容量、顺序、代次、失败与取消语义。
- 按“定义 → 生产者 → 消费者 → 退役”全仓迁移 Rust 符号、序列化键、代码生成器、Slang 字段、位掩码、绑定槽与资源名，同批覆盖交互宿主、无界面构建、烘焙器、评测工具、各场景包、阴影、光追与回退路径；磁盘协议变更须显式处理版本、缓存键与旧资产迁移或拒绝。
- 迁移后彻底删除被替代入口、兼容包装、旧分支、无用字段、废弃缓存与重复工具（删 ABI 字段前核实布局与对齐）。纯清理必须保持行为、默认值、画面与数据格式完全不变，勿顺手裁剪低频扩展路径或引入过度配置框架；缺陷修复、功能增删与跨区格式化分开说明。

## 2. 扩展入口与跨语言语义边界

变更模块分层或依赖策略时同步更新 [module_boundaries.rs](crates/engine-runtime/tests/module_boundaries.rs) 与[接口契约](docs/contracts-and-interfaces.md)，禁止通过排除目录或关闭整组断言放行例外。新增能力优先复用下列入口，仅在需要独立生命周期、依赖隔离或稳定可复用契约时拆新包（并在手册写明动机、真实调用点及重复注册/合并/禁用回收规则）：

| 需求 | 首选入口 |
| --- | --- |
| 实体分类、玩法语义、材质分桶 | `TagRegistry`、`GameplayTagRegistry`、`MaterialPassRegistry` |
| 场景或插件提供新帧数据 | `WorldExtractor` → `SnapshotExtensions`（缓存归 `engine-sim`，快照归 `engine-render-api`，静态页归 `engine-assets::static_page`） |
| 新渲染阶段或外部重构 | `RenderSystem` + `BlackboardSlot`；外部重构接入 `ReconstructionProvider` 并明确回退与退役责任 |
| 独立游戏与发布 | [GameProject](docs/game-projects.md) 注册场景和系统，项目库拥有玩法。`engine-player` 只装配窗口、设备、时钟与发布目录，发布包入口不写样例分支 |
| 场景 HUD 与视口输入 | 提取器按序组合 `HudFrame` 由 `render-post` 叠加；主视口输入/振动归 `engine-input`，GPUI 管控制台与面板 |
| 工作台与插件 | `EnginePlugin`、`UiCommandRegistry`、`TelemetrySections`、`StudioPanel`（默认只开画面与控制台，资产预览只动预览相机） |

- **Rust / Slang / RDG 语义契约**：改共享结构同步核对 [GPU ABI](crates/engine-gpu-abi/src/lib.rs)、[Slang 生成器](crates/engine-shader-build/src/structs.rs)与全部消费端（Scalar Layout、`size_of`、`offset_of!`、推送常量，禁止手写生成头副本）；**布局之外更须核对语义**（单位、区间、哨兵、历史有效期、前后帧区别，且生产/检查/重试共用同一容量上限）。改公共着色器头文件时覆盖全部引用管线。RDG 显式声明读写/阶段/队列与 BDA 间接依赖，确保瞬态别名互斥、持久历史按视口隔离、GPU 引用按已完成时间线退役。
- **按职责拆分**：函数接近 120–150 行或职责混杂时，沿数据所有权、准备/提交、调度/执行或算法/设备录制边界切分；紧耦合热循环或单一 ABI 表可保持连续，避免只为行数增加薄转发层。

## 3. 边界校验、显式错误处理与类型化配置

- 在 CLI、配置、磁盘解码、外部 FFI、设备返回值与跨线程发布边界校验输入，分配前检查容量与地址溢出；热路径复用既定不变量，内部假设用 `debug_assert!`。
- I/O、上传、编译与 GPU 错误带上下文传播，禁止用 `let _ =`、`.ok()` 或 `unwrap_or_default()` 吞掉真实失败（明确允许丢失的遥测或关停通知除外）；降级路径须可观测且保证当帧输出完整。
- 异步结果发布前校验请求/场景/资产代次（覆盖取消、切场景、迟到回执、槽复用与同路径重载）；票据与预算只归还一次，禁止在工作线程阻塞等待同一任务池。
- 依据设备能力、目标平台、`RenderConfig` 或显式 CLI 参数选择路径；实验探针留在隔离副本，合并前移除。

## 4. 测试设计与夹具规范

- **最小成本分层与合成夹具**：纯 CPU 逻辑（命令编码、因果校验、时钟、调度、布局、状态机）只放纯 CPU 包常规单测；光学、材质、HUD、重构、DAG 等合成几何真机测试须用轻量合成 `EngineRuntime`（仅装配必需大气/光源），**仅在验证城区流送、大世界光照/VSM、人群或 HLOD 过渡时才加载完整 `afterlight`/`meadow`**。
- **多阶段复用与跨阶段隔离**：同主题 Vulkan/GPU 用例优先合并为多阶段测试以复用设备、`EngineRuntime` 与 `OnceLock` 着色器编译缓存（兼测配置热切与瞬态堆复用）；阶段间须显式清理临时实体、恢复配置并按需切镜/重置历史，冷启动断言（如冷自动曝光）置于首阶段。
- **只测真实不变量**：修复缺陷先留可复现失败条件再验证修复；禁止编写或保留仅测零生产调用测试桩、透传默认常量、复制实现公式、纯访问器往返、空断言，或已被更强套件严格覆盖的窄子集用例。优化前后保持相同输入与门槛，禁止通过放宽阈值、关闭功能或缩减覆盖过关（预期变化须留新旧对照与依据）。汇报结果分开列出通过、失败、跳过及原因，不把重叠运行用例相加。

## 5. 验证入口与性能定位

Windows 上统一用 PowerShell 7 调用 [check.ps1](scripts/check.ps1)（如 `pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts|Workspace|All [-Dlss]`），逐条检查 `$LASTEXITCODE`，详细项见[自动化手册](docs/automation.md)。纯文档改动跑 `-Suite Contracts`（改动画/移动手册补跑 `cargo test -p engine-uaf`，改 HUD 示例补跑 `cargo test -p engine-hud -p engine-sim --doc`）。临时输出写入独占 `target/tmp/<任务目录>/`。

### 超出默认门禁的按风险追加验证

| 改动范围 | 追加验证与通过条件 |
| --- | --- |
| 项目、游戏宿主、资产闭包和导出 | 在仓库外的新目录发布 Release，从该目录执行 `--verify` 和[窗口路线](docs/game-validation.md)。核对脱离开发路径、缺失和改写拒绝、缓存分离、重访与退出。分别记录逻辑回放和真实设备输入 |
| 宿主、窗口、输入 | 覆盖失焦、控制台切换、场景热切/重载与手柄断连；区分模拟事件、真实窗口与物理手柄。 |
| ECS、区块、流送 | 对照全量查询实体/顺序/结果，查预算、卸载、收敛、重访与取消；用 `partition_bench` 分开报告收敛/P95/卸载/查询，不把局部加速换算为整帧收益。 |
| RHI、RDG、GPUScene、流送或着色器 | 核对 `live = 0`、`faults = 0`，正常负载 `overflow = 0`、`overflow_frames = 0`、实例丢弃为 0；超限实验另验隔离、重试与恢复。 |
| 阴影、光追、后端切换 | 按影响追加 `--ray-backend khr-tlas`、`--ray-backend khr`、`--rays screen`；容量/驻留/长时问题补跑 240 帧以上路线。 |
| 画质、曝光、降噪、重构、HUD | 同机位静帧与关键帧查亮度/裂缝/遮挡/残影/HUD 顺序；自定义对照用 `--flicker-audit` 比较 4 组抖动/运动；涉 NGX 另验 `--features dlss` 与失败回退。 |

- **回归与性能测量**：记录提交、资产/格式版本、设备/驱动、特性、分辨率、机位、时钟、预热、采样帧数与缓存状态；隔离副本每次只换一项，核对 Rust 传参、绑定与调度（不单按 `.slang` 筛嫌疑提交）。真机与基准严格串行，校验/时间戳/录制与吞吐分开测量；同路线交替跑新旧版本，报告中位数、波动、尾部延迟与显存代价，分别解释游戏/渲染线程、帧槽等待与 GPU 时间（并发队列不相加）；缺设备/SDK/资产时如实说明，参照[实测记录](docs/validation.md)。

## 6. 文档同步、提交与交付

- **同批同步文档**：按影响更新 `docs/modules/<crate>.md`、[模块索引](docs/README.md)、[系统架构](docs/architecture.md)、[项目入口](README.md)、[数据结构与 ABI](docs/data-structures-and-abi.md)、[契约与接口](docs/contracts-and-interfaces.md)及审计/实测记录；区分历史记录与当前行为。
- **原子提交与推送**：仅用 `git add -- <具体路径>` 并复核 `git diff --cached --check`，禁止提交缓存、原始 CSV、临时抓帧、个人路径与密钥。拆为可独立构建与撤回的原子提交（生产者、消费端、测试与文档锁步）。推送前核实 `git config --show-origin --get core.hooksPath`，主线执行 `git push origin main`（触发 [pre-push](.githooks/pre-push)）并用 `git ls-remote origin refs/heads/main` 核对 `git rev-parse HEAD`；遇到分叉先查差异，禁止强推。
- **清理缓存与复核交付**：远端核实后运行 `pwsh -NoProfile -File scripts/clean-cache.ps1 -Apply`（默认无参为 dry-run），最后复核工作树、远端提交与保留交付物，如实汇报结果、验证范围与已知局限。
