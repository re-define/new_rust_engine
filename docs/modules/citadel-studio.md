# `citadel-studio` — 交互宿主、无界面评测与离线工具

- **所属层级**　Layer 5
- **Crate 路径**　`apps/citadel-studio`
- **实现入口**　[main.rs](../../apps/citadel-studio/src/main.rs) · [packages.rs](../../apps/citadel-studio/src/packages.rs) · [interactive.rs](../../apps/citadel-studio/src/interactive.rs) · [interactive/audio.rs](../../apps/citadel-studio/src/interactive/audio.rs) · [studio_session.rs](../../apps/citadel-studio/src/studio_session.rs)

## 职责与边界

这是应用装配入口。它按命令行选择交互、评测或烘焙，组装场景目录、资源根和特性。GPUI 只负责工作台，原生视口设备和音频输出由宿主管理。

- **编译特性**　`default = ["ui"]`、`ui = ["dep:engine-audio", "dep:engine-input", "dep:engine-ui", "dep:crossbeam-channel"]`（`--no-default-features` 编译无界面纯 CLI 宿主）、`dlss = ["render-ngx/sdk"]`

- **工作区依赖**　组装 `engine-world`、`engine-render-api`、`engine-runtime`、`engine-input` 与 `engine-audio`（可选，`native`）、`engine-ui`（可选）、`engine-baker`、`engine-harness`、`render-ngx` 及内置场景包 `scene-afterlight`、`scene-meadow`；`[dev-dependencies]` 为空，端到端 GPU 集成测试由 [`engine-gpu-tests`](engine-gpu-tests.md) 承载。

### CLI 运行模式与核心参数

| 模式 | CLI 参数 | 功能与验收契约 |
| :--- | :--- | :--- |
| **交互工作台** | 默认无模式（可选 `--scene <name\|folder\|scene.json>`、`--ui-tab assets\|chunks\|controls\|environment\|gpu\|timeline`、`--ui-frames <n>`） | 打开 Vulkan 1.3 视口与底部控制台（控制台命令见 [engine-ui.md](engine-ui.md)） |
| **帮助与场景列表** | `--help` / `-h`、`--list-scenes` | 打印完整开关说明，或无 GPU 扫描 `scenes/*/scene.json` 列出内置场景与默认 NPC 规模 |
| **离线资产烘焙** | `--bake-dags [--scene <name>]` | 纯 CPU 烘焙 `.ndag` v13 分页几何与 `.vtex` v5 BC5/BC7 虚拟纹理（未指定 `--scene` 时烘焙全部场景） |
| **世界区块打包** | `--cook-cells <new directory>` | 纯 CPU 导出 `cell_x_z.wcell`（非零高度 `cell_x_y_z.wcell`）、可选 `static.rpack` 与含区块目录的 `scene.json` |
| **性能基准评测** | `--benchmark <frames>` | 预热 10 帧后排空计时；支持 `--gpu-profile <csv> [--gpu-overlap]`、`--shadow-job-limit <count>`、`--check-queues standard\|vsm`、`--stream-report <csv>`、`--gpu-memory-report <csv>`、`--gpu-budget-mib <MiB>` 及 `--dag-*` / `--sw-*` / `--raster-audit` 几何调优（`--check-queues vsm` 需配合 `--shadows vsm`） |
| **系统图导出** | `--system-graphs <dir> [--graph-frame <n>]` | 默认在第 12 帧校验 RDG 计划批次与 RHI 队列提交/等待边一致，导出 `world.json`、`render.json`、`systems.html` |
| **收敛静帧抓取** | `--shots <dir> [--at <0..1>]...` | 在归一化进度执行 `settle_view` 收敛后回读保存 PNG |
| **时域闪烁审计** | `--flicker-audit <dir>` | 4 组抖动/运动对照连续回读 16 帧 RGBA8 + `VisBuffer64`，输出指标与热力图（不按门禁阈值报错） |
| **画质门禁** | `--quality-gate <dir>` | 自动启用资源校验，仅允许 `--scene afterlight`（默认）或 `--scene meadow` 与 `--validate-resources`，拒绝任何自定义相机/时钟/尺寸/渲染覆写（阈值见 [engine-harness.md](engine-harness.md)） |
| **离线视频录制** | `--record-video <out.mp4>` | 支持 `--keyframes-dir <dir>`、`--fps <rate>`、`--seconds <duration>`、`--stream-report <csv>`；固定步长推进并编码 22 Mbps OpenH264 MP4 |

- **常用运行时修饰开关**（完整枚举见 `--help`）：
  - **场景与相机**　`--scene`、`--assets <dir>`、`--npcs <count>`、`--camera <path.json>`、`--width` / `--height`（默认 `1280x720`）、`--hour <0..24>`；
  - **渲染与重构**　`--clouds`、`--exposure`、`--shadows`、`--local-shadows`、`--rays`、`--direct`、`--light-samples`、`--gi`、`--denoise temporal|off|rr`、`--aa taa|dlaa|dlss`、`--dlss-quality`、`--ray-wind near|static`、`--ray-backend auto|khr-tlas|khr`、`--radiance-cache`、`--reflection-cache`、`--reflections`、`--transmission`、`--reflection-resampling`、`--particles`、`--pcg`、`--hud`、`--debug-view`；
  - **诊断与校验**　`--validate-resources`、`--resource-report <json>`、`--trace <trace.json> [--trace-stride <n>]` 及 `--rdg-clobber` / `--rdg-extend-lifetimes` / `--rdg-no-{async,parallel,transfer,merge}`。

## 数据流与生命周期

交互模式建立窗口和表面后装载场景。游戏线程消费命令与输入，推进一帧，再提交对应的音频事件。热切先结束旧场景的音频和输入状态，再移交表面。加载失败时使用回收的表面重建原场景。

在 [`interactive/audio.rs`](../../apps/citadel-studio/src/interactive/audio.rs) 按场景建立独立消息游标，切换时先销毁旧输出，回滚也会重建时间线。`audio status` 可查游戏秒、工作线程的游戏暂停状态、声部数、启动数与错误。详见[音频手册](engine-audio.md)。

### CLI 文件边界与失败诊断

[路径预检](../../apps/citadel-studio/src/cli/outputs.rs)保护本次启动的场景清单和相机轨迹。诊断、系统图、视频、关键帧与静帧各自独占文件名，可以共用目录。未来文件从最近的现有祖先解析目录别名，在 Windows 上忽略 ASCII 大小写。路径按组成部分排序后检查重名和文件占用父目录的冲突。预检不创建文件或目录，也不锁定校验后的文件系统。

只有输出文件已存在时，宿主才进一步检查[场景包](../../crates/engine-sim/src/scene/registry.rs)的区块、静态归档、音频和[搜索顺序](../../crates/engine-sim/src/scene/project.rs)实际选中的模型与贴图。先用长度排除不同的文件，再通过 `same-file` 逐个比较候选输入与输出句柄。若输出位于模型目录树内或具有多个硬链接，还会解析 [glTF 外部依赖](../../crates/engine-assets/src/gltf_loader.rs)。在 Windows 上用 `winapi-util` 读取硬链接数。预检覆盖启动场景和可解析的引用，无法识别构建器自行读取的文件、落在模型目录外的间接符号链接目标，或运行中替换的文件。报告宜写入独立的新目录。

文件名与[评测工具](engine-harness.md)共用生成规则。系统图、显式 `--at` 静帧和视频关键帧在参数解析阶段可确定。使用场景默认静帧、闪烁审计或画质门禁时，`dispatch_capture` 在取得 `SceneClock.audit_shots` 后补查所有生成文件。此时若运行时初始化失败或路径冲突，会保留原始错误，并列出因无法完成预检而跳过的诊断文件。运行时释放后仍执行已启用的资源审计。场景没有默认机位时，单独指定 `--shots` 会报错。可用 `--shots <目录> --at 0.5` 选取相机路线中点。

`finish_diagnostics` 依次尝试跟踪和资源报告。某份报告写出失败时仍尝试另一份。诊断错误包含输出路径，运行失败原因保留在错误链中。

### 视口输入、覆写优先级与无界面构建

- **原生输入与动作汇合**　`run_interactive_studio` 共享控制台焦点标志并将 `InputReceiver` 交予游戏线程。`EngineRuntime::drain_ui_commands_with` 优先分派运行时命令，`ViewportControls` 消费 `tour`、`pause`、`step`、`rumble`，其余转交 `StudioSession`。每帧先执行排队控制台动作再采样原生设备并沿同一路径分派（暂停时仍可移动自由相机）。手柄试振向低频/高频马达分别发送 `0.36` 与 `0.18`（持续 `180 ms`），经 `console_reply` 回报控制台。
- **场景覆写与 HUD**　`StudioRun::set_clock` 在场景加载后应用 `--hour`、`--debug-view`、`--hud` 及显式指定的 `--clouds`、`--particles`、`--pcg`（省略后三项时保留场景作者默认值）。诊断 HUD 默认关闭。`--hud` 可在交互或离屏模式启用并进入抓帧/录屏，视觉对比与吞吐基准应固定 HUD 状态。
- **纯无头裁剪**　`cargo build -p citadel-studio --no-default-features` 移除 `engine-ui` 与原生输入依赖，保留全部离线烘焙、评测、录制与无头 HUD 合成能力。

## 修改与扩展

新增启动选项从参数校验、互斥组合和帮助开始，再接入对应运行模式。新增场景应在目录中注册构建器，并验证按名称与按路径打开。设备依赖必须由 `ui` 特性隔离。

### 启动与任务分派

`citadel-studio` 装配内置场景和画质基准，将无头评测与录屏委托给 `engine-harness`，将离线资产烘焙委托给 `engine-baker`。独立游戏走[另一条装配路径](engine-player.md)。

- **纯 CPU 离线模式（`--bake-dags` / `--cook-cells`）**　经 `ScenePackage::build_cpu` 构建 `CpuSceneContext`，无需 Vulkan 设备或渲染线程即可完成 `.ndag`/`.vtex` 烘焙与 `.wcell`/`static.rpack` 打包。
- **交互线程与安全关闭**　主线程创建 GPUI 窗口、Win32 原生视口并安装 `InputHost`，通过单槽通道将 `PreparedSurface` 或开窗错误送交 `engine-game-thread`。`game_loop` 借用通道运行 `LiveScene::frame`。正常退出、渲染错误或热切前后输入重置失败都经 `flush_gpu` 收尾。排空也失败时保留两处错误。主窗口观察到 `EngineBridgeEnd` 断开后再销毁原生视口。
- **未保存清单拦截与热切换回滚**　`StudioSession::route` 校验命令的 `ProjectSessionId`。当前清单有未保存改动时，打开/新建请求先挂起至 `pending_switch` 供用户在 `ui assets` 选择保存、放弃或取消（保存失败保留挂起请求，放弃仅在目标接管后生效，取消不创建目录）。目标清单解析成功后立即推进会话代次并丢弃旧代次操作与迟到回调；`LiveScene::switch` 移交原交换链、`LiveScene::open` 按当前视口尺寸初始化目标场景。构造、系统校验或首帧预热失败时，经 `EngineRuntime::recover_scene_switch` 回收交换链并从原内存清单回滚重建（保留原 NPC 数、暂停状态、当前面板、HUD 配置与末条手柄回执）。切换前后均调用 `ViewportControls::reset_for_switch` 停振并清空积压按键；回收或回滚失败时上报完整错误链。
- **只读资产预览与请求合并**　`StudioSession` 管理工程发现、导入、引用和清单写回。[预览线程](../../apps/citadel-studio/src/preview_worker.rs)的每个请求持有发起时的资产注册表。待执行请求和待发布结果各保留最新一项。关闭预览、切换或回滚会推进代次并清空待执行请求，已开始的计算可以完成，旧代次结果不得发布。工作线程意外退出时，游戏线程在发布点报告错误并进入设备收尾流程。

### 源码导览

```text
apps/citadel-studio/
├── build.rs                 # 为无 UI 的 MSVC 宿主注入本地清单（图形版使用 GPUI 平台清单）
├── windows.manifest         # 无界面版 Common Controls v6 清单
└── src/
    ├── main.rs              # CLI 分发、内置画质路线加载与资源校验
    ├── cli/                 # 命令行参数定义、解析与跨选项约束校验
    │   ├── mod.rs           # HELP、Mode、Options 与解析状态
    │   ├── parse.rs & render.rs # 参数读取、模式/基准分派与渲染选项解析
    │   ├── validate.rs      # 跨模式约束与重构组合校验
    │   └── outputs.rs       # 场景输入、显式输出与采集文件名冲突检查
    ├── packages.rs          # 内置场景包注册 (project, afterlight, afterlight-combat, meadow)、UiLaunchConfig 与 StudioRun
    ├── interactive.rs       # #[cfg(feature = "ui")] GPUI 主线程 <-> engine-game-thread 启动器与活体交换链热切换循环
    ├── interactive/audio.rs    # 世界消息消费、音频控制与场景切换回收
    ├── interactive/controls.rs # 原生设备与控制台动作帧边界、相机与手柄振动
    ├── preview_worker.rs    # #[cfg(feature = "ui")] 非阻塞 studio-asset-preview 线程、请求合并与过期回执过滤
    ├── studio_session.rs    # #[cfg(feature = "ui")] StudioSession 工程管理、本地/外部资产引用与清单写回
    └── bake.rs              # --bake-dags 纯 CPU 离线 .ndag v13 / .vtex v5 烘焙驱动
```

## 验证与排障

在仓库根目录运行 `cargo test --locked -p citadel-studio`。

同时运行 `cargo test --locked -p citadel-studio --no-default-features`。窗口验证覆盖面板切换、失焦、重载和故障回滚。使用 `audio status` 核对游戏时间与播放回收，避免把模拟输入当作实体手柄结果。

两种构建都检查硬链接、相机或清单与报告同路径、系统图和采集结果冲突、同目录独立输出及诊断写入失败。默认构建另测预览请求合并、旧回执丢弃以及工作线程断开。实际窗口需在预览旋转时切换场景，并确认退出后释放交换链。

### 关联文档

- 无头评测、画质门禁与视频录制：[engine-harness.md](engine-harness.md)
- 纯 CPU 离线资产烘焙：[engine-baker.md](engine-baker.md)
- GPUI 工作台、原生输入与 HUD：[engine-ui.md](engine-ui.md)、[engine-input.md](engine-input.md)、[engine-hud.md](engine-hud.md)
- 独立 GPU 集成与光学测试包：[engine-gpu-tests.md](engine-gpu-tests.md)
