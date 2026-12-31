# `engine-runtime` — 运行时总装、线程交接与插件

- **所属层级**　Layer 4
- **Crate 路径**　`crates/engine-runtime`
- **实现入口**　[runtime/inspection.rs](../../crates/engine-runtime/src/runtime/inspection.rs) · [runtime.rs](../../crates/engine-runtime/src/runtime.rs) · [plugin.rs](../../crates/engine-runtime/src/plugin.rs) · [render_thread.rs](../../crates/engine-runtime/src/render_thread.rs)

## 职责与边界

运行时把仿真、渲染、物理与遥测接到同一帧协议。场景代码通过构建接口进入，窗口和播放设备由交互宿主管理。插件通过注册点接入已有生命周期。

- **工作区依赖**　汇聚纯 CPU 仿真运行时 `engine-sim` 与 `engine-core`、`engine-hud`、`engine-jobs`、`engine-assets`、`engine-world`、`engine-physics`、`engine-uaf`、`engine-telemetry`（`bridge`）、`engine-rhi-vulkan`、`engine-render-core` 及 7 个核心 `render-*` 特性包（`render-ngx` 经 `EngineConfig::reconstruction_factory` 动态注入；依赖边界见 [契约与接口](../contracts-and-interfaces.md)）。

## 数据流与生命周期

[EngineConfig](../../crates/engine-runtime/src/runtime/types.rs) 的 `dag_dirs` 传给渲染线程，仿真只接收其中的可写目录用于静态合并缓存。原有宿主的单目录设置使用 `engine_runtime::assets::ArchiveDirs::cache(path)`。独立宿主可以同时提供已安装目录，或只读运行。

[独立游戏宿主](engine-player.md)和 [Studio](citadel-studio.md) 复用带表面的场景装载、`step_frame` 和设备排空。独立游戏禁用诊断 HUD 与遥测桥，保留场景自己的 `HudFrame` 和跟随相机。场景后期切镜使用仿真回复中的最终历史代次。

[表面创建](../../crates/engine-runtime/src/runtime.rs)分两步。窗口所有者线程调用 `EngineRuntime::prepare_surface`，只把可转移的 `PreparedSurface` 交给游戏线程。加载器调用 `new_with_prepared_surface` 创建运行时。不要跨线程传递数字化的 HWND，也不要在图形队列排空前销毁窗口。

Studio 从当帧流送统计发布动态休眠与重建计数，入口为 `ecs.stats`。渲染线程发布 GPU 工作和带帧身份的结果。视口重建或场景切换时要分清可移交的表面与应销毁的场景资源。

[渲染工作线程](../../crates/engine-runtime/src/render_thread/worker.rs)在新帧录制前处理重载和改尺寸。先前视口与管线按最后一次已预留的图形提交退役。关停先等待 RHI 排空，然后销毁 GPU 场景并清空剩余删除队列和描述符退役表。

`StudioState::reply` 将音频或手柄的控制台回复写入带序号的遥测快照。运行时保持音频设备无关，原生播放交给交互宿主。 详见[音频手册](engine-audio.md)。

### 线程与总装关系

`engine-runtime` 是引擎所有领域层与去中心化渲染特性包的唯一组装根（Composition Root）：

1. **四主线程 + 共享 `WorkerPool` + 异步 `IoPool` 拓扑**
   - `Game Thread`（执行 `WorldSystemGraph` 与 `engine_world::Schedule`）与 `Render Thread`（消费不可变 `RenderSnapshot`，编译 `RenderSystemGraph` + `engine-rdg` 并行录制次级命令缓冲）共享同一 Chase-Lev `WorkerPool`，避免双池线程超配；
   - `Physics Thread` 异步推进 `RapierBackend` 固定步刚体与关节（单步在途 `bounded(1)`）；
   - `Rhi Thread` 独占 Vulkan 三队列 `vkQueueSubmit2`、`vkQueuePresentKHR` 与时间线延迟回收；
   - `IoPool` 后台异步加载 `.wcell`、`.ndag` 流送页与 `.vtex` 瓦片。
2. **组合式 `EngineRuntime` 与活体交换链热切换**
   - 全部纯 CPU 仿真、物理回传、Mover/UAF 握手与快照提取委托给内嵌 `pub sim: engine_sim::SimRuntime`（实现 `Deref<Target = SimRuntime>` 与 `SceneHost` 转发）；
   - 编辑器交互状态（选中实体、区块检视目标、`scene_project` 资产清单、昼夜覆写、视口尺寸、环境控制与帧时间线历史）独立收纳于 `pub studio: StudioState`；
   - `EngineRuntime` 负责 Vulkan 设备/交换链、`RenderThread` 异步派发、HLOD GPU 驻留差集反馈闭环与遥测发布（含 `SelectedEntityAssets`），并通过 `into_prepared_surface` + `RenderThread::into_swapchain` 在排空销毁旧场景显存后原样交回活体 `VulkanDevice` / `VulkanSwapchain` / `Reconstruction` 以支持场景热切换。
3. **全生命周期插件与 UI 命令总线（`EnginePlugin` / `PluginApp` / `UiCommandRegistry`）**　`EnginePlugin` 提供渲染线程前置钩子 `build_render(&mut RenderSystemGraph)`（经 `EngineConfig::with_plugin` 在瞬态生命周期打包前注册自定义 `RenderSystem` 与 `declare_transient_image`）及游戏线程钩子 `build(&mut PluginApp)`（注册 ECS 系统、`WorldSystemGraph` 节点、`WorldExtractor` 与 `TypeId` 开放 `UiCommand` 处理器）。

### 单帧执行拓扑与运行时契约

#### `WorldSystemGraph` 端到端单帧数据流

[仿真图](../../crates/engine-sim/src/graph/builtin.rs)负责物理回收、分区流送、激活与固定步系统，再推进角色、动画和异步物理，最后处理晚期变换、迁移与提取。具体系统与并行门控见[仿真手册](engine-sim.md)和[架构](../architecture.md)。玩法放在项目注册的系统中。

游戏线程在 [`EngineRuntime::step_frame`](../../crates/engine-runtime/src/runtime.rs) 取回已退役的 CPU 缓冲，不等待上一帧。仿真生成快照后追加诊断 HUD，按视图和面板状态生成本帧配置。派发新快照前，游戏线程取回任何在途的渲染结果。渲染线程结束对快照的读取后，`RenderSnapshot::into_buffers` 释放共享页引用并归还瞬态列。游戏线程核对指标帧号与 `SnapshotBuffers.skin_frame` 后才接纳回执。普通流水线通常在第 N 帧复用第 N−2 帧的 CPU 缓冲。

[提交槽](../../crates/engine-runtime/src/render_thread/worker.rs)按 RHI 的提交次序轮转，同一游戏帧的多个视口可以占用不同槽。先等待选中槽的旧时间线，再录制。等待、录制或入队失败时保留原槽和等待值。异步入队成功立即登记新时间线，同步提交完成后登记零。两者都在读回像素前推进序号，后续回读或异步执行出错不会撤销提交。排空成功只清空等待值，保留轮转位置。

#### 渲染回执、热切换回滚与工作台按需订阅

- **回执顺序与可见性回读**　普通异步帧消费上一帧指标并派发当前帧。切至 RGBA 回读或图捕获时，`finish_async_feedback` 先处理在途旧帧再按提交顺序应用当前帧 HLOD 驻留差集，`flush_gpu` 同样消费尾帧且重复排空不重放缓存指标。渲染线程回读 `VisBuffer64` 时按完整 8 字节原生端序还原 `u64`（高 32 位反向深度、低 32 位可见性标识），供画质检查区分投影变化与临时绘制编号变化。
- **指标归属**　`latest_metrics()` 保存最近一次 RT 回执。`flush_gpu` 等待设备排空，不会把历史 RHI 统计和 GPU 页反馈改写为尾帧数据。检查 `frame_id`、`rhi.frame_index` 与 `gpu_stream.feedback_frame_id` 各自的来源。队列检查的尾帧处理见[评测工具](engine-harness.md)。
- **退出和移交**　[线程连接](../../crates/engine-runtime/src/render_thread/connection.rs)为帧回执与排空回执各复用一条容量为 1 的通道。发送端仅由渲染线程持有，待执行命令不持有发送端。调用方在启动失败或断开时先关闭连接再等待线程结束，保留错误原因。正常关停先排空，移交时通过线程退出结果取回交换链。异常展开时也先等待 RHI 退出，再释放命令池、场景和上传缓冲。
- **热重载与热切换**　渲染线程在录制前应用着色器热重载与窗口缩放。常规加载和热切换均经 `build_scene` 构建并校验系统图。运行时已建立后，构建、校验或首帧视图预热失败时可调用 `EngineRuntime::recover_scene_switch` 回收交换链。回收失败会同时保留原始错误和回收原因。运行时创建本身失败时，`SceneSwitchError.surface` 为空。
- **按需遥测订阅与命令路由**　`StudioState.panel` 默认为 `None`，经 `SetPanel` 切换订阅，离开 `chunks` 时清空目标、选中项与摘要缓存。区块摘要仅在订阅期间按首次读取、每 4 帧或加载/卸载时刷新并经 `Arc` 共享；实体详情与 `SelectedEntityAssets` 共用单次网格/材质查询，单区块最多列 160 个实体。`timeline` 订阅将当帧 `RenderConfig.capture_timeline` 置 `true`（仅订阅或图捕获时组装甘特遥测）；`Arc<SceneProjectSnapshot>` 始终发布以供独立预览检测过期会话。[原生输入](engine-input.md) 由宿主接入，`drain_ui_commands_with` 将未消费命令转交宿主处理。

#### 诊断 HUD 与平滑帧间隔

- 场景或插件通过 `SceneBuilder::add_extractor` / `PluginApp::add_extractor` 发布 `HudFrame`。`EngineRuntime::step_frame` 在提取完成后、派发前按 `StudioState.hud.visible` 追加诊断；`SetHud` 仅更新指定项，关闭诊断仍保留自定义图元。
- `compose_hud` 取出已有 `Arc<HudFrame>` 并以 `Arc::make_mut` 追加，按 `reconstruction.output` 输出尺寸布局，非空帧放回 `SnapshotExtensions` 交由 [render-post](render-post.md) 在 `DebugViewPass` 后合成（覆盖交互呈现、离屏回读与录制）。
- 存在 UI 桥或开启诊断时，`sample_wall_time` 以单调时钟记录帧间隔（初值 `16.6 ms`，钳位 `[0.5, 250] ms`，平滑系数 `0.15`，显示帧率 `1000 / smoothed_wall_ms`），暂停期间仍持续推进；实际 GPU 执行耗时由 GPU 剖析器单独提供。

## 修改与扩展

新增插件需列出注册顺序、同名冲突、启用、禁用和退役规则。修改帧产物先核对无界面、交互与评测三个调用点，再检查队列容量、帧槽复用和错误传播。

### 源码导览

```text
crates/engine-runtime/
├── src/
│   ├── lib.rs                      # 公共运行时类型、仿真门面与 GpuStreamStats 重导出
│   ├── plugin.rs                   # EnginePlugin (build_render + build)、PluginApp 与 UiCommandRegistry
│   ├── studio.rs                   # StudioState（选中、区块检视、scene_project 清单、环境与帧时间线）
│   ├── render_systems.rs           # default_render_systems() 组装 7 个核心 render-* 特性包
│   ├── render_thread.rs            # 异步快照派发、回执核对与 CPU 缓冲复用
│   │   ├── connection.rs           # 线程启动、回执通道、异常退出和交换链移交
│   │   └── worker.rs               # 热重载、帧槽轮转、录制提交与显存回收
│   └── runtime.rs                  # EngineRuntime (sim + render_thread + reconstruction + studio) 与单帧推进
│       ├── types.rs                # EngineConfig、FrameOutcome、PreparedSurface
│       ├── scene_loader.rs         # SceneHost 转发、场景热切换与 recover_scene_switch 事务回滚
│       └── inspection.rs           # Studio UI 命令分派与区块/实体实时检查遥测发布
└── tests/
    ├── module_boundaries.rs        # 六层依赖方向、特性转发与源码泄漏检查
    ├── documentation.rs            # 模块手册、分层索引、架构图与本地路径引用检查
    └── repo_hygiene.rs             # #[allow] 禁令、环境变量白名单、着色器孤立、行数上限与测试隔离检查
```

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-runtime`。

`cargo test --locked -p engine-runtime --lib render_thread` 用 CPU 夹具覆盖提交失败重试、排空后轮转、反复排空、未消费回执、异常退出与交换链移交失败。边界与文档执行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts`。线程或设备改动需另测真实窗口、GPU 回执和关停，检查是否有迟到回调访问旧场景。

### 仓库契约测试套件

本包 `tests/` 托管全仓库三组纯 CPU 自动化契约测试（统一编排与详细检查项见 [自动化手册](../automation.md) 与 [契约与接口](../contracts-and-interfaces.md)）：

- [`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)：基于离线 Cargo 元数据与共享 [分层表](../../crates/engine-runtime/tests/module_boundaries/layers.rs) 校验六层依赖方向、特性转发与源码隔离（`cargo test -p engine-runtime --test module_boundaries`）。
- [`documentation.rs`](../../crates/engine-runtime/tests/documentation.rs)：核对模块手册、分层清单、架构图、源码树、Markdown 标题锚点、命令中的包名与脚本路径、区分大小写的本地文件引用（`cargo test -p engine-runtime --test documentation`）。
- [`repo_hygiene.rs`](../../crates/engine-runtime/tests/repo_hygiene.rs)：校验 `#[allow]` 禁令、环境变量白名单、着色器入口与传递依赖可达性、文件行数上限、GPU `#[ignore]` 隔离及门禁过滤名（`cargo test -p engine-runtime --test repo_hygiene`）。

### 关联文档

- 纯 CPU 仿真层与场景构建 API：[engine-sim.md](engine-sim.md)
- 全引擎架构与四线程并发：[../architecture.md](../architecture.md)
- 跨模块契约与边界规则：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
- 下游宿主与 CLI 入口：[citadel-studio.md](citadel-studio.md)
