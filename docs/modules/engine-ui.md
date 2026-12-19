# engine-ui · 非阻塞 GPUI Studio 调试界面与跨平台原生 Vulkan 视口宿主

[模块索引](../modules.md) · [包清单](../../crates/engine-ui/Cargo.toml) · [模块边界](../module-boundaries.md) · [Citadel Studio](citadel-studio.md)

## 1. 模块作用与定位

`engine-ui` 基于 **`gpui 0.2.2`** 构建交互式引擎调试宿主界面，坚持严格的**线程、平台与依赖隔离**：

1. **零渲染阻塞与开放命令/遥测契约**：UI 运行在主线程事件循环中，与游戏线程、渲染线程、RHI 线程完全解耦，仅经 `engine_telemetry::UiBridge` 收发无锁 `InputEvent`、基于类型擦除的开放 `UiCommand` 命令信封（`CommandSender`）并轮询三缓冲 `TelemetrySnapshot`（含可扩展 `TelemetrySections`）。
2. **跨平台 `raw-window-handle` 视口抽象（`ViewportSurface`）**：向宿主暴露平台无关的 `raw_window_handle()` 与 `raw_display_handle()`；在 Windows 上创建与 GPUI DirectComposition 窗口精准对齐的 `WS_POPUP` 原生子窗口承载 Vulkan Swapchain，在非 Windows 平台优雅回退至 `HeadlessViewport`，同时将键盘焦点稳定保留在 GPUI 主窗口。
3. **可扩展侧栏与精简控件**：内置 **World Chunks（2D 分区地图 + 实体检查器）**、**Controls（渲染/昼夜去重切换按钮与快捷键，与 `StudioControlState` 双向同步，零废弃遗留键码常量）** 与 **GPU Passes（硬件多队列 Pass 耗时与显存分类预算）** 三大标签页，并通过开放的 `PanelId` 与 `StudioPanel` trait 支持外部按需注册自定义调试面板。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [lib.rs](../../crates/engine-ui/src/lib.rs) | 顶层导出 | 暴露 `PanelId`、`StudioPanel`、`StudioView`、`launch_gpui_studio`、`ViewportSurface`、`create_viewport_surface` |
| [viewport.rs](../../crates/engine-ui/src/viewport.rs) | `ViewportSurface`、`create_viewport_surface`、`win32::Win32Viewport`、`HeadlessViewport` | 定义跨平台 `raw-window-handle` 视口契约（`raw_window_handle`、`raw_display_handle`、`extent`、`bind_pointer`、`cancel_drag`、`element`）；Windows 下创建 `WS_POPUP`（`WS_EX_NOACTIVATE \| WS_EX_TOOLWINDOW`）浮动窗口并按 GPUI 缩放因子同步 `ClientToScreen` + `SetWindowPos`，线程局部 `POINTERS` 处理左/右键旋转（`MouseDelta`）、中键平移（`Pan`）与滚轮（`Scroll`）；非 Windows 下提供 `HeadlessViewport` |
| [studio.rs](../../crates/engine-ui/src/studio.rs) | `PanelId`、`StudioPanel`、`StudioView`、`launch_gpui_studio` | 每帧通过 `window.on_next_frame` 轮询 `bridge.telemetry_rx.latest()`，从 `TelemetrySnapshot::sections` 读取 `StudioControlState` 保持开关一致；检测视口缩放发送 `UiCommand::set_viewport_extent`；以去重 `toggle_btn` 工厂渲染 Shadows/Denoiser/TAA/Day-Night 切换按钮；通过 `register_panel` 动态挂载 `StudioPanel`；`map_key_name` 仅映射 12 个活跃 `input_keys` 常量（零死常量），统一封装 `send_modifiers` 与滚轮捕获叠层，失焦发送 `InputEvent::Reset` + `cancel_drag`，`Drop` 时发送 `UiCommand::shutdown` |
| [studio/partition.rs](../../crates/engine-ui/src/studio/partition.rs) | `MapLayout`、`listed_chunks`、`render_chunk_visualizer`、`inspector` | World Partition 2D 网格地图（防溢出稀疏坐标映射）与按驻留过滤（`All`/`Act`/`Dorm`/`Prx`/`Persist`）的 Top-120 分区列表、区块实体列表及单实体详情检查器，交互操作派发 `UiCommand::inspect_chunk` / `inspect_persistent_layer` / `select_entity` |
| [studio/gpu.rs](../../crates/engine-ui/src/studio/gpu.rs) | `render_gpu_panel`、`memory_table` | 使用虚拟化 `uniform_list` 渲染 `GpuFrame` 硬件批次/Pass 列表、队列筛选卡片、`Isolated`/`Overlap` 计时切换、按耗时/提交序切换、`Freeze`/`Resume` 与按 `MemoryClass` 分组的显存预算表；仅在 `PanelId::GPU` 活跃且未冻结时下发 `UiCommand::set_gpu_profile(12, mode)` 避免常驻计时开销 |

---

## 3. 运行时交互流程

```mermaid
sequenceDiagram
  participant OS as 平台事件循环 / GPUI 帧回调
  participant UI as StudioView (engine-ui)
  participant VP as ViewportSurface (raw-window-handle)
  participant BR as UiBridge (engine-telemetry)
  participant GT as EngineRuntime (游戏线程)

  UI->>VP: create_viewport_surface(window) → 暴露 raw_window/display_handle
  OS->>VP: 鼠标拖动 / 中键平移 / 滚轮
  VP->>BR: input_tx.send(MouseDelta / Pan / Scroll)
  OS->>UI: KeyDown / KeyUp / ModifiersChanged / 面板点击
  UI->>BR: input_tx (KeyState/ToggleTour/Reset) & cmd_tx (开放 UiCommand 信封)
  OS->>UI: on_next_frame()
  UI->>BR: telemetry_rx.latest() (读取三缓冲 + TelemetrySections)
  UI->>VP: 同步画布物理尺寸 → 若变化发 UiCommand::set_viewport_extent
  GT->>BR: 每帧 drain_ui_commands_with() + publish_telemetry()
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 工作区直接依赖（CI 强制唯一） | [engine-telemetry](engine-telemetry.md)（`features = ["bridge"]`） |
| 外部依赖 | `anyhow`、`gpui (=0.2.2)`、`raw-window-handle`、`windows-sys`（仅 `cfg(windows)`） |
| 仅测试期依赖 | [engine-runtime](engine-runtime.md)（用于 `viewport.rs` 的指针拖拽与 `CameraController` 联动测试） |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
# 运行指针捕获/拖拽与分区地图布局/筛选单测（共 3 项）
cargo test --locked -p engine-ui
# 验证工作区正常依赖树仅包含 engine-telemetry
cargo tree --locked -p engine-ui -e normal --depth 1
```
