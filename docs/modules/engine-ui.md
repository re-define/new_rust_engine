# engine-ui · 非阻塞 GPUI Studio 调试界面与原生 Vulkan 视口宿主

[模块索引](../modules.md) · [包清单](../../crates/engine-ui/Cargo.toml) · [模块边界](../module-boundaries.md) · [Citadel Studio](citadel-studio.md)

## 1. 模块作用与定位

`engine-ui` 基于 **`gpui 0.2.2`** 构建交互式引擎调试宿主界面，坚持严格的**线程与依赖隔离**：
1. **零渲染阻塞与零锁通信**：UI 运行在主线程事件循环中，与游戏线程、渲染线程、RHI 线程完全解耦，仅经 `engine_telemetry::UiBridge` 收发无锁输入事件/检查器命令并轮询三缓冲 `TelemetrySnapshot`。
2. **原生嵌入式 Vulkan 视口**：在 Windows 上创建与 GPUI DirectComposition 窗口精准对齐的 `WS_POPUP` 原生子窗口承载 Vulkan Swapchain，同时让键盘焦点与指针捕获体验保持丝滑。
3. **实时引擎可观测性**：内置 **World Chunks（2D 分区地图 + 实体检查器）**、**Controls（渲染/昼夜开关与快捷键）** 与 **GPU Passes（硬件多队列 Pass 耗时与显存分类预算）** 三大侧栏面板。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [lib.rs](../../crates/engine-ui/src/lib.rs) | 顶层导出 | 暴露 `StudioView`、`launch_gpui_studio`、`ViewportSurface`、`create_viewport_surface` |
| [viewport.rs](../../crates/engine-ui/src/viewport.rs) | `ViewportSurface`、`create_viewport_surface`、`win32` 子模块、`HeadlessViewport` | Windows 上创建 `WS_POPUP`（`WS_EX_NOACTIVATE \| WS_EX_TOOLWINDOW`）浮动 HWND 并按 GPUI 布局边界同步 `ClientToScreen` + `SetWindowPos`；线程局部 `POINTERS` 处理左/右键旋转（`MouseDelta`）、中键平移（`Pan`）与滚轮（`Scroll`），键盘焦点始终保留在 GPUI 主窗口 |
| [studio.rs](../../crates/engine-ui/src/studio.rs) | `StudioView`、`launch_gpui_studio` | 每帧通过 `window.on_next_frame` 轮询 `bridge.telemetry_rx.latest()`，检测视口缩放下发 `SetViewportExtent`，统一封装 `send_modifiers` 与键鼠路由，在失焦时发 `InputEvent::Reset` + `cancel_drag`，在 `Drop` 时发 `UiCommand::Shutdown` |
| [studio/partition.rs](../../crates/engine-ui/src/studio/partition.rs) | `MapLayout`、`render_chunk_visualizer`、`inspector` | World Partition 2D 网格地图（防溢出稀疏坐标映射）与按驻留过滤（`All`/`Act`/`Dorm`/`Prx`/`Persist`）的 Top-120 分区列表、区块实体列表及单实体详情检查器 |
| [studio/gpu.rs](../../crates/engine-ui/src/studio/gpu.rs) | `render_gpu_panel` | 使用虚拟化 `uniform_list` 渲染 `GpuFrame` 硬件批次/Pass 列表、队列筛选卡片、`Isolated`/`Overlap` 计时切换、`Freeze`/`Resume` 与按 `MemoryClass` 分组的显存预算表；仅在 GPU 面板打开且未冻结时激活 `SetGpuProfile(12, mode)` 避免常驻计时开销 |

---

## 3. 运行时交互流程

```mermaid
sequenceDiagram
  participant OS as Windows 消息 / GPUI 帧回调
  participant UI as StudioView (engine-ui)
  participant VP as ViewportSurface (HWND)
  participant BR as UiBridge (engine-telemetry)
  participant GT as EngineRuntime (游戏线程)

  OS->>VP: 鼠标拖动 / 中键平移 / 滚轮
  VP->>BR: input_tx.try_send(MouseDelta / Pan / Scroll)
  OS->>UI: KeyDown / KeyUp / ModifiersChanged / 面板点击
  UI->>BR: input_tx (KeyState/ToggleTour/Reset) & cmd_tx (InspectChunk/SetShadows/SetGpuProfile)
  OS->>UI: on_next_frame()
  UI->>BR: telemetry_rx.latest() (无锁读取三缓冲)
  UI->>VP: 同步画布几何尺寸 → 若变化发 SetViewportExtent
  GT->>BR: 每帧 drain_ui_commands() + publish_telemetry()
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 工作区直接依赖（CI 强制唯一） | [engine-telemetry](engine-telemetry.md)（`features = ["bridge"]`） |
| 外部依赖 | `anyhow`、`gpui (=0.2.2)`、`raw-window-handle`、`windows-sys`（Windows） |
| 仅测试期依赖 | [engine-runtime](engine-runtime.md)（仅用于 `viewport.rs` 的相机控制器测试） |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-ui
cargo tree --locked -p engine-ui -e normal --depth 1
```
核对分区 2D 地图布局与指针交互单测，并验证工作区正常依赖树仅包含 `engine-telemetry`。
