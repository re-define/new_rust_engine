# `engine-ui` 视口、控制台与按需检视器

`crates/engine-ui` 位于第 4 层。工作区内只依赖启用 `bridge` 的 `engine-telemetry`。工作台使用同版的 `gpui` 和 `gpui_platform`，版本由[工作区清单](../../Cargo.toml)锁定。其他依赖为 `image`、`raw-window-handle`、`anyhow` 和 Windows 上的 `windows-sys`。渲染器、场景、模拟器和原生输入后端由宿主组装。`module_boundaries.rs` 检查这条边界。

## 1. 进入工作台

启动时，Vulkan 视口占据控制台上方的全部可用区域。`StudioLaunchOptions::default()` 将 `initial_tab` 设为 `None`，主窗口没有固定工具栏、状态栏或侧栏。窗口标题先显示 `Citadel Studio`，收到场景工程快照后附加当前场景名称，切换时同步更新。显式传入 `--ui-tab assets` 等参数可在启动时打开一个检视器。命令 `ui hide` 和面板右上角的 **Hide** 都会恢复默认布局。

单击底部控制台或按反引号键进入编辑。按 Enter 执行一条命令，按 Esc、再次按反引号或单击原生视口可将输入交还给场景。上下键浏览历史，返回最新位置时恢复输入到一半的草稿和光标。左右键、Home、End、Backspace 和 Delete 按 Unicode 标量移动及编辑。Ctrl+U 清空输入，Ctrl+L 清除输出。Ctrl+V 仅读取剪贴板首行，粘贴不会执行命令。

命令关键字使用 ASCII，忽略大小写和连续空白。GPUI 读取按键产生的字符，支持 Unicode 文本粘贴，没有单独的输入法组合候选框。单条命令上限为 1,024 字节，最多保留 64 条历史命令和 128 条输出。新消息到达时滚动到底部。控制台只分派显式注册的界面操作和类型化命令，不执行系统 Shell 指令。

| 命令 | 作用 |
| --- | --- |
| `help`、`clear` | 显示常用指令或清除输出 |
| `ui list`、`ui` | 列出内置和已注册的插件面板 |
| `ui assets` | 场景工程、资产目录、引用管理与独立预览 |
| `ui chunks` | 世界区块、实体组件和关联资产检视 |
| `ui controls` | 相机、模拟数据、手柄速查和渲染开关 |
| `ui environment` | 时间、曝光、云、风、调试视图与着色器重载 |
| `ui gpu` | GPU 队列耗时、冻结采样和显存预算 |
| `ui timeline` | 帧耗时、卡顿统计和瞬态资源甘特图 |
| `ui hide` | 关闭侧面检视器 |
| `hud on`、`hud off` | 打开或关闭由渲染器合成的诊断 HUD |
| `hud stats on`、`hud ecs on`、`hud stream on`、`hud crosshair on` | 分别显示帧统计、ECS、流送和准星。将 `on` 换为 `off` 可单独关闭对应项目 |
| `stats`、`ecs.stats`、`stream.stats` | 打印最新帧耗时、实体、全速角色与名册人数、区块驻留及 I/O 待处理量 |
| `tour`、`pause`、`step` | 切换漫游、暂停或单步 |
| `rumble` | 请求手柄短振动并通过遥测接收执行结果 |
| `view lit`、`view normals`、`view <name>` | 按开放式 `DebugViewRegistry` 的名称或别名切换调试视图 |
| `reload` | 请求重载着色器 |

`hud ecs on` 等单项开启命令也会打开诊断 HUD。关闭单项不会改动其他项目或总开关。`hud off` 保留各项配置。HUD 绘制路径见 [engine-hud](engine-hud.md) 与 [render-post](render-post.md)。

## 2. 窗口、输入与线程

- GPUI 0.3 由 `gpui_platform::application()` 创建平台实例。`App::open_window` 异步创建隐藏外壳。创建原生视口成功后才安装 `StudioView` 并显示主窗口。`launch_gpui_studio_with_options` 通过 `Result<Rc<dyn ViewportSurface>>` 把开窗或创建视口的结果交给宿主。图形版的 PerMonitorV2 和 Common Controls 清单由 GPUI 平台依赖提供。
- `ViewportSurface` 公开原生窗口和显示句柄、实际像素尺寸、平台信息及布局元素。Windows 下的 `WS_POPUP` 由主窗口持有，带 `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`。Vulkan 交换链直接呈现到该窗口。布局、移动及缩放时以 GPUI 逻辑边界乘缩放率，先分别舍入四条边，再计算宽高。这样在非整数 DPI 下也能与相邻的控制台和检视器共享边界。最小化或布局为空时隐藏视口。
- 宿主在 `launch_gpui_studio_with_options` 的回调中将原生句柄交给 [engine-input](engine-input.md)。主视口的键盘、鼠标、滚轮、捕获与手柄都由原生后端处理，无需通过 GPUI 或 `UiBridge` 转发。宿主和 `StudioLaunchOptions.console_focus` 共享一个 `Arc<AtomicBool>`。值为 `true` 时控制台接收文本编辑操作，原生后端暂停游戏输入。浮动资产预览的交互只改变预览相机。
- `UiBridge.cmd_tx` 发送类型化 `UiCommand`，包括面板订阅 `commands::SetPanel(Option<&'static str>)` 与 `commands::SetHud` 补丁。`SetPanel` 在启动、打开、切换和关闭面板时发送。`GPU` 面板在可见且未冻结时请求每 12 帧采样一次，冻结或离开时关闭硬件时间戳采集。
- `telemetry_rx` 和 `preview_rx` 分别读取三缓冲快照和 BGRA8 预览帧。关闭检视器时，普通帧计数变化不会触发静态控制台重绘。场景操作的成功或失败消息按 `SceneProjectSnapshot.revision` 更新，手柄反馈按 `controller_reply` 序号去重。引擎端断开时 `UiBridge::is_connected` 使主窗口退出，关闭主窗口时同步收起浮动预览。
- 主线程通过 GPUI 的前台异步任务约每 16 ms 检查连接、遥测和预览。该任务不依赖绘制回调，主窗口最小化时仍能结束会话、接收预览结果。它不限制 Vulkan 的渲染帧率。
- 点击关闭或达到自动验证帧数时，主窗口只发一次 `UiCommand::shutdown()`，关闭预览、停止发新帧命令并继续处理系统消息。游戏线程排空并释放 Vulkan 交换链后才丢弃 `EngineBridgeEnd`。主窗口观察到断开再销毁原生视口，避免最后一帧遇到 `ERROR_SURFACE_LOST_KHR`。
- `auto_close_after_frames` 用于交互模式真机检查。满足目标引擎帧号且 GPUI 已绘制至少四帧后，输出当前面板、视口像素尺寸和渲染统计，再退出。面板关闭时日志显示 `tab=none`。

## 3. 场景与资产

`ui assets` 可通过系统文件对话框打开工程目录或 `scene.json`，新建工程、切换已发现的场景、挂载搜索目录、导入本地副本或链接外部资源。目录单次遍历统计筛选结果。预览按钮持有同一份目录快照与索引，点击后才复制选中的概要。

修改清单后，打开另一场景、重载当前工程或新建工程都会先在面板内显示目标路径和三个选项。**Save & switch** 先保存，写入失败可重试。**Discard & switch** 放弃原清单中未保存的修改，保留已经导入磁盘的文件。**Cancel** 回到当前工程继续编辑。隐藏面板后可用 `ui assets` 返回并做出选择。

目录行、系统文件选择器和浮动预览窗口都保留发起操作时的 `SceneProjectSnapshot.session`。收到新代次时，主窗口关闭旧预览并解除 GPU 面板冻结。同路径重新加载和失败回滚也会更换代次，旧选择器的回调不会写入新项目。

`Preview` 在关闭、开窗中和可见之间切换。等待开窗时多次点击只保留最后选择，回执必须匹配当前项目和存活的主窗口才会提交预览。迟到的预览窗口会被收回。缩放由 GPUI 的 `ScrollEvent` 驱动，作用域限于预览窗口。

导入、链接和预览都不会摆放实例或修改场景中物体的位置。场景加载仍保留清单已有的 `placements`。点击资产或 `ui chunks` 中的网格、材质预览按钮可打开浮动窗口，查看网格、材质球、纹理通道与骨骼层级。切换场景时关闭过期预览，预览按请求序号与资产身份拒收延迟到达的旧帧。

## 4. 源码与扩展

```text
crates/engine-ui/src/
├── lib.rs
├── viewport.rs                     原生表面与布局
├── studio.rs                       主窗口、面板注册、遥测轮询与生命周期
└── studio/
    ├── widgets.rs                  共享卡片、徽章、滚动容器与色板
    ├── console/
    │   ├── mod.rs                  焦点、快捷键、输出与界面
    │   ├── command.rs              命令解析、类型化分派与统计格式
    │   └── editor.rs               单行编辑、历史和草稿
    ├── scenes_assets/
    │   ├── mod.rs                  文件对话框和工程操作
    │   ├── project.rs              工程信息、切换确认与发现场景列表
    │   └── catalog.rs              资产筛选、统计与目录行
    ├── preview.rs                  异步开窗、项目代次与回执
    ├── preview_window/
    │   ├── mod.rs                  预览相机、交互输入与帧同步
    │   └── render.rs               标题栏、工具条、画布与元数据页脚
    ├── partition/
    │   ├── mod.rs                  筛选栏、模式切换与面板组装
    │   ├── map.rs                  二维分区地图与列表视图
    │   └── inspector.rs            区块实体检视与选中资产入口
    ├── controls.rs                 状态与控制
    ├── environment.rs              环境和调试视图
    ├── gpu.rs                      GPU 采样与显存
    └── timeline.rs                 帧历史与瞬态资源
```

`PanelId::parse` 供宿主解析内置面板名。插件调用 `StudioView::register_panel` 注册具有稳定标识的 `StudioPanel` 后，`ui list` 和 `ui <id>` 即可发现并打开该面板。标识使用单个无空白的名称，避免占用 `hide` 和 `list`。面板可通过 `TelemetrySections` 读取额外的只读数据，通过 `CommandSender` 发送自定义命令。

```rust
pub trait StudioPanel: 'static {
    fn id(&self) -> PanelId;
    fn title(&self) -> &'static str;
    fn render(&mut self, snapshot: &TelemetrySnapshot, cmd_tx: &CommandSender) -> AnyElement;
}
```

交互入口见 [citadel-studio](citadel-studio.md)，命令和遥测契约见 [engine-telemetry](engine-telemetry.md)。
