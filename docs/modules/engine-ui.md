# `engine-ui` — 工作台、控制台与只读预览

- **所属层级**　Layer 4
- **Crate 路径**　[`crates/engine-ui`](../../crates/engine-ui/Cargo.toml)
- **实现入口**　[studio.rs](../../crates/engine-ui/src/studio.rs) · [studio/console/command.rs](../../crates/engine-ui/src/studio/console/command.rs) · [viewport.rs](../../crates/engine-ui/src/viewport.rs)

## 职责与边界

默认窗口展示渲染画面和控制台，其他面板由命令按需打开。GPUI 处理工作台交互，主视口玩法输入归原生输入模块。资产预览仅改变预览相机。

### 工作台布局与控制台命令

启动时 Vulkan 视口占据控制台上方全部可用区域，`StudioLaunchOptions::default()` 将 `initial_tab` 设为 `None`（默认无固定工具栏、状态栏或侧栏）。窗口标题初始为 `Citadel Studio`，收到场景工程快照后附加场景名并随切换更新。传入 `--ui-tab <panel>` 可在启动时打开指定检视器；`ui hide` 或面板右上角 **Hide** 恢复默认布局。

单击底部控制台或按反引号键进入编辑：Enter 执行，Esc、再次按反引号或单击原生视口将输入交还场景；上下键翻阅历史并在最新位置恢复未提交草稿与光标；左右键、Home、End、Backspace、Delete 按 Unicode 标量编辑；Ctrl+U 清空输入，Ctrl+L 清空输出，Ctrl+V 仅粘贴剪贴板首行且不自动执行。命令关键字为不区分大小写的 ASCII（支持 Unicode 粘贴，无独立 IME 候选框），上限 1,024 字节，保留 64 条历史与 128 条输出，仅分派显式注册的界面操作与类型化命令，不执行系统 Shell。

| 命令 | 作用 |
| :--- | :--- |
| `help`、`clear` | 显示常用指令或清除输出 |
| `ui list`、`ui` | 列出内置与已注册插件面板 |
| `ui assets` | 场景工程、资产目录、引用管理与独立预览 |
| `ui chunks` | 世界区块、实体组件与关联资产检视 |
| `ui controls` | 相机、模拟数据、手柄速查与渲染开关 |
| `ui environment` | 时间、曝光、云、风、调试视图与着色器重载 |
| `ui gpu` | GPU 队列耗时、冻结采样与显存预算 |
| `ui timeline` | 帧耗时、卡顿统计与瞬态资源甘特图 |
| `ui hide` | 关闭侧面检视器 |
| `hud on`、`hud off` | 开关渲染器合成的诊断 HUD（`hud off` 保留各项配置） |
| `hud stats\|ecs\|stream\|crosshair on\|off` | 单独开关帧统计、ECS、流送或准星（单项 `on` 同时打开总开关，单项 `off` 不影响其余项） |
| `stats`、`ecs.stats`、`stream.stats` | 打印帧耗时、实体与角色人数、动态休眠和恢复计数、区块驻留、I/O 待处理量、HLOD CPU 解码缓存和 FastGeo 列槽占用、空洞与合并次数 |
| `tour`、`pause`、`step` | 切换漫游、暂停或单步 |
| `rumble` | 请求手柄短振动并通过遥测回报结果 |
| `view lit`、`view normals`、`view <name>` | 按开放式 `DebugViewRegistry` 名称或别名切换调试视图 |
| `reload` | 请求着色器热重载 |

HUD 合成路径见 [engine-hud](engine-hud.md) 与 [render-post](render-post.md)。

## 数据流与生命周期

解析器把一行文本变成面板动作、查询或类型化命令。游戏线程处理状态变化并发布只读遥测。隐藏侧栏时解除面板订阅，已打开的独立预览窗口可以继续使用。

控制台支持 `audio list` 和 `audio status` 查询当前场景，`audio at 2.5 bell` 按绝对游戏时间请求播放。界面只构造 `commands::Audio`，除数值校验外，资源和设备检查由 Studio 完成。详见[音频手册](engine-audio.md)。

### 窗口、输入隔离与线程生命周期

- **异步开窗与原生视口**　GPUI 经 `gpui_platform::application()` 创建平台实例，`App::open_window` 先建隐藏外壳，待原生视口创建成功再安装 `StudioView` 并显示主窗口，`launch_gpui_studio_with_options` 将 `Result<Rc<dyn ViewportSurface>>` 交回宿主（图形版 PerMonitorV2 与 Common Controls 清单由 `gpui_platform` 提供）。
- **像素对齐的原生子窗口**　`ViewportSurface` 暴露原生窗口/显示句柄、像素尺寸与布局元素。Windows 下使用主窗口持有的 `WS_POPUP`（`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`）供 Vulkan 交换链直接呈现。布局与缩放时将 GPUI 逻辑四边乘缩放率后分别舍入再算宽高，避免非整数 DPI 与相邻控件出现缝隙。最小化或布局为空时隐藏视口。
- **输入直连与焦点互斥**　宿主将原生句柄交予 [engine-input](engine-input.md)，主视口键鼠、滚轮、捕获与手柄均由原生后端直连处理，不经 GPUI 或 `UiBridge` 转发。宿主与 `StudioLaunchOptions.console_focus` 共享 `Arc<AtomicBool>`：为 `true` 时控制台独占文本编辑、原生后端暂停游戏输入。浮动预览窗口交互仅控制预览相机。
- **桥接通道与按需轮询**　`UiBridge.cmd_tx` 发送 `SetPanel(Option<&'static str>)`、`SetHud` 等类型化命令。`GPU` 面板仅在可见且未冻结时每 12 帧请求一次硬件时间戳采样。主线程约每 16 ms 轮询连接、三缓冲快照与可见预览的 BGRA8 帧。轮询独立于绘制回调和 Vulkan 呈现，最小化时仍可收帧与退出。
- **刷新条件**　内置资产面板按 `SceneProjectSnapshot` 的会话与修订号刷新。仅帧号递增时跳过资产目录及静态控制台重建，其他检视器和插件仍可逐帧读取遥测。焦点、命令、布局与本地筛选独立触发刷新。控制台回复按 `console_reply` 序号去重。
- **无损关闭握手与自动验收**　关闭主窗口或达到 `auto_close_after_frames`（需引擎帧号达标且 GPUI 至少绘制 4 帧，无面板时输出 `tab=none`）时，主窗口仅发送一次 `UiCommand::shutdown()`、关闭预览并保持消息泵运行。待游戏线程排空并释放交换链后丢弃 `EngineBridgeEnd`，主窗口检测到断开再销毁原生视口，防止末帧 `ERROR_SURFACE_LOST_KHR`。

### 场景工程、会话代次与只读资产预览

- **工程与资产管理（`ui assets`）**　支持打开工程目录/`scene.json`、新建工程、切换已发现场景、挂载搜索目录、导入本地副本或链接外部资产。目录单次遍历筛选，点击预览时才复制选中项概要。导入、链接与预览均不摆放或修改场景物体，清单已有 `placements` 仅在加载场景时生效。
- **未保存清单切换确认**　修改清单后切换/重载/新建工程会在面板内提示 **Save & switch**（保存失败可重试）、**Discard & switch**（丢弃未保存清单改动，保留已导入磁盘文件）或 **Cancel**。
- **会话代次隔离**　目录行、文件选择器与浮动预览窗口均捕获发起时的 `SceneProjectSnapshot.session`。切换、同路径重载或失败回滚均推进代次，即使修订号重复，也会拒绝旧回调与迟到窗口，关闭旧预览并解除 GPU 面板冻结。
- **预览帧交接**　[窗口管理](../../crates/engine-ui/src/studio/preview.rs)在关闭、开窗中与可见间切换，等待期间多次点击仅保留末次选择。滚轮缩放只作用于预览相机。[预览视图](../../crates/engine-ui/src/studio/preview_window/mod.rs)核对请求序号、资产 ID 和类别。复制像素前核对请求尺寸与 BGRA8 字节数。零尺寸空帧表示资产不可预览，异常帧在窗口中报告错误。

## 修改与扩展

新增面板注册 `StudioPanel` 并定义订阅和关闭时机。新增控制台命令同步更新帮助、解析、命令协议和宿主回执。禁止在 UI 层直接持有可写世界或设备句柄。

### 模块布局与插件扩展

核心模块位于 `crates/engine-ui/src/`：
- `src/viewport.rs`：原生表面句柄封装、Win32 `WS_POPUP` 子窗口与 DPI 四边舍入布局。
- `src/studio.rs`：主窗口容器、面板注册、16 ms 遥测/预览轮询与关闭握手。
- `src/studio/console/`（`mod.rs`、`command.rs`、`editor.rs`）：控制台焦点、快捷键、命令解析、统计格式与单行编辑/历史草稿。
- `src/studio/scenes_assets/`、`src/studio/preview.rs`、`src/studio/preview_window/`：工程与资产目录、切换确认、异步开窗与独立预览相机。
- `src/studio/partition/` 与 `src/studio/{controls.rs,environment.rs,gpu.rs,timeline.rs,widgets.rs}`：二维分区地图/实体检视器、其余内置按需面板与共享控件。

`PanelId::parse` 供宿主解析内置面板名；插件通过 `StudioView::register_panel` 注册具备唯一无空白标识（避开 `hide`/`list`）的 `StudioPanel` 后，`ui list` 与 `ui <id>` 自动可发现并打开该面板，经 `TelemetrySections` 读取扩展遥测并经 `CommandSender` 发送自定义命令：

```rust
pub trait StudioPanel: 'static {
    fn id(&self) -> PanelId;
    fn title(&self) -> &'static str;
    fn render(&mut self, snapshot: &TelemetrySnapshot, cmd_tx: &CommandSender) -> AnyElement;
}
```

交互宿主入口见 [citadel-studio](citadel-studio.md)，命令与遥测协议见 [engine-telemetry](engine-telemetry.md)。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-ui`。

单测覆盖命令解析、同序号回复去重、面板刷新条件和预览像素校验。真实窗口另测面板显隐、焦点切换、快速切换预览、同路径重载与最小化退出。检查旧预览不再显示，控制台抢焦时不会触发角色移动。
