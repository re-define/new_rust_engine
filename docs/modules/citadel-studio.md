# `citadel-studio` — 交互式编辑器宿主、离线烘焙打包与无头基准/闪烁审计 CLI

- **所属层级** 为 Layer 5，负责宿主入口和命令行分发。
- **Crate 路径**：`apps/citadel-studio`
- **编译特性**：`default = ["ui"]`、`ui = ["dep:engine-input", "dep:engine-ui", "dep:crossbeam-channel"]`（`--no-default-features` 可编译零 `gpui` 纯无头 CLI）、`dlss = ["render-ngx/sdk"]`
- **工作区依赖**：生产依赖仅组装 `engine-world`、`engine-render-api`、`engine-runtime`、`engine-input`（可选，启用 `native`）、`engine-ui`（可选）、`engine-baker`、`engine-harness`、`render-ngx` 以及内置场景包 `scene-afterlight`、`scene-meadow`；`[dev-dependencies]` 保持为空（全部 GPU 集成测试已独立迁至 [`engine-gpu-tests`](engine-gpu-tests.md)）。

---

## 1. 模块职责与双线程交互架构

`citadel-studio` 是全工作区唯一的薄外壳可执行二进制入口，将全部无头评测/抓帧/系统图/录屏核心委托给 `engine-harness`，将离线烘焙委托给 `engine-baker`，并支持可选交互工作台：

- **纯 CPU 零 Vulkan 离线模式（`--bake-dags` / `--cook-cells`）**：直接经 `ScenePackage::build_cpu` 构建纯 CPU `CpuSceneContext`，无需 Vulkan 设备、驱动或渲染线程即可在无 GPU 环境中秒级完成 `.ndag`/`.vtex` 烘焙与 `.wcell`/`static.rpack` 打包。
- **交互启动与帧循环**。主线程创建 GPUI 窗口和 Win32 原生视口，在窗口线程安装 `InputHost`，将 `PreparedSurface` 经单槽通道交给 `engine-game-thread`。`game_loop` 处理会话命令和预览回执，`LiveScene::frame` 负责计时、相机、昼夜和帧提交。正常退出及帧执行失败都会调用 `flush_gpu`，排空错误和帧错误一并传回宿主。
- **窗口生命周期**。GPUI 异步开窗失败时，宿主把原始错误发到表面通道，游戏线程优先接收它。`game_loop` 只借用通道，返回前释放引擎与交换链。主窗口收到桥断开通知后才销毁原生视口。
- **切换前的清单处理**。`StudioSession::route` 校验命令的 `ProjectSessionId`。当前清单有未保存的修改时，打开和新建请求先记入 `pending_switch`，等待用户在 `ui assets` 选择保存、放弃或取消。保存失败会保留请求供重试。放弃只在目标场景成功接管时生效，打开失败或回滚时仍保留原有修改。取消不会创建目标目录。
- **热切换与回滚**。目标清单解析成功后立即推进会话代次，丢弃同一批次后续的旧项目操作以及迟到的文件选择结果。`LiveScene::switch` 移交原交换链，`LiveScene::open` 使用当前视口尺寸初始化目标场景。构建、系统验证或视图预热失败时，`EngineRuntime::recover_scene_switch` 尝试收回交换链。回滚会从原内存清单重新构建世界，保留原 NPC 数量与暂停状态，重置帧计时。切换前后分别调用 `ViewportControls::reset_for_switch`，停止振动并清除加载期间积压的按键。切换成功或回滚后保留当前面板、HUD 配置和最后一条手柄回执。交换链回收或回滚失败时，宿主报告完整错误链。
- **资产引用与只读预览**。`StudioSession` 负责工程发现、导入、引用解除和清单写回。预览窗口的旋转、平移和缩放仅影响预览相机。导入不会生成场景实例，仍被清单使用的引用不可解除。`studio-asset-preview` 合并尚未开始的请求。关闭预览、切换场景或回滚时推进代次，旧代次的回执不会覆盖当前画面。
- **确定性收敛与回归审计**：所有基准、收敛静帧（`settle_view`）、系统图捕获、16 帧亮度反转闪烁审计与 22 Mbps 流式 MP4 录制均调用 `engine_harness::*`；宿主单元测试覆盖 CLI 和场景清单加载，全部 GPU 端到端集成测试由独立包 `engine-gpu-tests` 托管。

---

## 2. 真实源码目录结构

```text
apps/citadel-studio/
├── build.rs                 # 只为无 UI 的 MSVC 宿主注入本地清单，图形版使用 GPUI 平台清单
├── windows.manifest         # 无界面版的 Common Controls v6 声明
└── src/
    ├── main.rs              # CLI 分发、加载内置画质路线和资源校验
    ├── cli/                 # 手写命令行参数定义、解析与组合校验
    │   ├── mod.rs           # HELP、Mode、Options 与内部解析状态
    │   ├── parse.rs & render.rs # 参数值读取、模式/基准分派与渲染开关解析
    │   ├── validate.rs      # 跨模式约束、输出路径防冲突与重构组合校验
    │   └── tests.rs         # 模式、参数组合和无效输入验证
    ├── packages.rs          # 内置场景包注册 (project 数据驱动工程构建器, afterlight, afterlight-combat, meadow)、UiLaunchConfig、StudioRun 与离屏运行时引导
    ├── interactive.rs       # #[cfg(feature = "ui")] GPUI 主线程 <-> engine-game-thread 双线程交互启动器与活体交换链热切换循环
    ├── interactive/controls.rs # 原生设备与控制台动作的帧边界、相机与手柄输出
    ├── preview_worker.rs    # #[cfg(feature = "ui")] 非阻塞后台 studio-asset-preview 线程与轨道交互请求合并、过期回执过滤
    ├── studio_session.rs    # #[cfg(feature = "ui")] StudioSession 场景工程管理、本地/外部资产引用与清单写回
    ├── studio_session/tests.rs # 项目命令代次、切换决策、清单保存失败与同路径重载
    └── bake.rs              # --bake-dags 纯 CPU 零 Vulkan 虚拟几何(.ndag v13)与虚拟纹理(.vtex v5)烘焙驱动
```

---

## 3. CLI 运行模式速查表

| 模式 | CLI 参数 | 功能与验收契约 |
| :--- | :--- | :--- |
| **交互工作台** | 默认无模式（可选 `--scene <name\|folder\|scene.json>` `--ui-tab assets\|chunks\|controls\|environment\|gpu\|timeline` `--ui-frames <n>`） | 默认显示 Vulkan 1.3 视口和底部控制台。输入 `ui list` 查看检视器，`ui assets` 打开工程与资产，`ui hide` 恢复默认布局 |
| **CLI 帮助** | `--help` / `-h` | 打印全部命令行开关与重构/调优参数说明 |
| **场景清单** | `--list-scenes` | 无需 GPU，扫描 `scenes/*/scene.json` 列出可用场景与默认 NPC 规模 |
| **离线资产烘焙** | `--bake-dags [--scene <name>]` | **纯 CPU 零 Vulkan** 烘焙 `.ndag` v13 分页几何与 `.vtex` v5 BC5/BC7 虚拟纹理 |
| **世界区块打包** | `--cook-cells <out_dir>` | **纯 CPU 零 Vulkan** 导出 `cell_x_z.wcell`（非零高度为 `cell_x_y_z.wcell`）、可选的静态渲染归档 `static.rpack` 和包含区块目录信息的 `scene.json` |
| **性能基准评测** | `--benchmark <frames> [--validate-resources]` | 预热 10 帧后排空并计时。支持 `--gpu-profile`、`--stream-report`、`--gpu-memory-report`。附加 `--check-queues standard` 检查测量窗口的队列损失。`--check-queues vsm` 还要求 `--shadows vsm` 并验证阴影页命中和体素投影。 |
| **系统图导出** | `--system-graphs <dir> [--graph-frame <n>]` | 校验 RDG 计划批次与实际队列提交/等待边 100% 一致，导出 `world.json`、`render.json`、`systems.html` |
| **收敛静帧抓取** | `--shots <dir> [--at <0..1>]...` | 在每个归一化进度执行 `settle_view` 收敛后回读保存无流式残影的 PNG |
| **时域闪烁审计** | `--flicker-audit <dir>` | 在 4 组对照抖动/运动模式下连续回读 16 帧 RGBA8 + `VisBuffer64`，定位单帧亮度尖峰并生成热力图 |
| **画质回归** | `--quality-gate <dir>` | 强制资源校验。仅允许 `--scene afterlight`（默认）或 `--scene meadow` 和 `--validate-resources`。按内置目录加载并核对构建器，拒绝自定义相机、时钟、分辨率和其他覆盖。详见[采集手册](engine-harness.md)。 |
| **离线视频录制** | `--record-video <out.mp4>` | 固定离线步长推进仿真，实时监控帧间亮度突变告警并编码 22 Mbps OpenH264 MP4 |

- **通用修饰开关**：`--aa taa|dlaa|dlss`、`--dlss-quality <tier>`、`--denoise temporal|off|rr`、`--ray-backend auto|khr-tlas|khr`、`--npcs <count>`、`--validate-resources`（开启代际资源/别名/BC 块全量审计，验收标准 `faults: 0`）。

---

## 4. 视口输入、诊断与启动参数

- `run_interactive_studio` 创建共享的控制台焦点标志，把 `InputReceiver` 交给游戏线程。`UiBridge` 负责类型化界面命令和遥测，鼠标、键盘和 XInput 事件由原生后端独立处理。按反引号或单击控制台输入 `help`，按 Esc 或单击视口恢复游戏输入。
- `EngineRuntime::drain_ui_commands_with` 先分派运行时命令。`ViewportControls` 消费 `tour`、`pause`、`step`、`rumble`，其余命令交给场景会话。每帧先执行排队的相机与模拟动作，再采样原生设备并沿相同路径分派。暂停时仍可移动自由相机。手柄试振向低频、高频电机分别发送 0.36 和 0.18，时长 180 ms。结果通过 `controller_reply` 发回控制台。
- 默认关闭诊断 HUD。交互窗口中输入 `hud on` 可查看帧率、帧时间和准星，`hud ecs on`、`hud stream on` 再显示角色和流送数据。`--hud` 可以在交互或离屏启动时打开诊断层，抓帧和录屏会记录该层。视觉对比和基准测试应固定 HUD 状态。
- `StudioRun::set_clock` 在场景加载后应用 `--hour`、`--debug-view`、`--hud` 和显式指定的 `--clouds`、`--particles`、`--pcg`。省略后三项时保留场景作者的设置。编译时指定 `cargo build -p citadel-studio --no-default-features` 可移除交互宿主及原生设备接入，无头模式仍可渲染 HUD。

## 5. 相关文档

- 无头遥测/视频/HTML 图表基础设施：[engine-harness.md](engine-harness.md)
- 纯 CPU 离线烘焙核心：[engine-baker.md](engine-baker.md)
- [原生输入与手柄输出](engine-input.md)、[画面叠加层](engine-hud.md)
- GPUI 编辑器外壳：[engine-ui.md](engine-ui.md)
- 独立 GPU 集成与物理光学测试包：[engine-gpu-tests.md](engine-gpu-tests.md)
