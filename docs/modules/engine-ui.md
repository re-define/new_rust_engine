# `engine-ui` 模块架构与核心技术文档

## 1. 模块定位与核心职责

`engine-ui` 是 `NewRustEngine` 位于 **交互呈现与工具层（UI / Studio Layer）** 的独立编辑器与可视化宿主 crate，基于 `gpui =0.2.2` 构建。它在架构设计上严格贯彻 **“UI 线程零阻塞引擎流水线”** 与 **“零后端反向耦合”** 原则：

- **非阻塞主线程事件循环**：UI 运行于操作系统主线程（`gpui::Application`），渲染引擎的游戏线程（GT）、渲染线程（RT）、RHI 线程与物理线程完全运行在后台独立线程中，两者仅通过 `engine-telemetry` 提供的无锁 `UiBridge` 交换数据，UI 布局重绘、滚动或窗口拖拽绝不会阻塞 Vulkan 帧提交。
- **跨平台抽象的原生 Vulkan 视口宿主**：通过 `ViewportSurface` trait 封装不同操作系统的嵌入式渲染表面（Windows 下为 `Win32Viewport` 独立 `WS_POPUP` 子视口，非 Windows 平台提供 `HeadlessViewport` 回退），在不抢占 GPUI 键盘焦点的前提下，为 Vulkan 交换链提供与像素对齐的零拷贝直出表面。
- **模块化五合一 Studio 检视器与插件扩展点**：内置 **Chunks（世界分区 2D 地图与实体检视）**、**Controls（相机与渲染特性开关）**、**Look-Dev（大气/曝光/风场/8 档调试视图/Shader 重载）**、**GPU（逐 Pass 硬件时间戳与 VRAM 分类明细）**、**Timeline（120 帧波形图、卡顿检测、RDG 瞬态显存复用与 Sync2 屏障折叠可视化）** 五大面板，并开放 `PanelId` 与 `StudioPanel` trait 支持外部动态注册自定义侧边栏面板。

---

## 2. 代码架构与真实文件布局

| 模块 / 文件路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [Cargo.toml](../../crates/engine-ui/Cargo.toml) | 依赖清单 | 生产依赖仅包含 `engine-telemetry (bridge)`、`gpui (=0.2.2)`、`raw-window-handle`、`anyhow` 与 Windows 下 `windows-sys`（`dev-dependencies` 含 `engine-runtime` 用于指针联调单测） |
| [src/lib.rs](../../crates/engine-ui/src/lib.rs) | 模块导出 | 导出 `StudioView`、`PanelId`、`StudioPanel`、`launch_gpui_studio`、`ViewportPlatform`、`ViewportSurface`、`create_viewport_surface` |
| [src/studio.rs](../../crates/engine-ui/src/studio.rs) | `StudioView`、`PanelId`、`StudioPanel`、`launch_gpui_studio`、`schedule_frame` | GPUI 主窗口（初始 `1560 × 756` 逻辑像素）、顶部 36 px 实时指标栏、364 px 标签页侧边栏、键盘/修饰键/滚轮事件映射与帧驱动轮询循环 |
| [src/viewport.rs](../../crates/engine-ui/src/viewport.rs) | `ViewportPlatform`、`ViewportSurface`、`Win32Viewport`、`viewport_proc`、`Pointer` | 原生 Vulkan 嵌入视口：Win32 `WS_POPUP` 像素对齐布局、DPI 归一化鼠标拖拽捕获、防重入焦点治理及失焦拖拽取消 |
| [src/studio/controls.rs](../../crates/engine-ui/src/studio/controls.rs) | `render_controls_panel` | SVT 瓦片/灯光/NPC/物理体/RDG Pass 汇总、自动巡游/自由飞行切换（快捷键 `F`）与控制提示、Shadows/ReLAX Denoiser/TAA+ACES/24h 昼夜开关 |
| [src/studio/environment.rs](../../crates/engine-ui/src/studio/environment.rs) | `render_environment_panel` | Look-Dev 交互调参（时间 + 4 预设、曝光 EV、雾密度、云覆盖、风强）、8 档 `DebugViewMode` 切换、实时 Shader 重载与视口宿主诊断 |
| [src/studio/gpu.rs](../../crates/engine-ui/src/studio/gpu.rs) | `gpu::Panel`、`update_gpu_sampling`、`render_gpu_panel`、`memory_table` | 按需启停 12 帧硬件时间戳采样、`Isolated/Overlap` 模式切换、队列过滤、Freeze 冻结、`uniform_list` 虚拟滚动 Pass 列表与 `MemoryClass::ALL` 显存表 |
| [src/studio/partition.rs](../../crates/engine-ui/src/studio/partition.rs) | `partition::Panel`、`MapLayout`、`listed_chunks`、`render_chunk_visualizer` | 稀疏负坐标安全 2D 世界分区投影地图（128 m 网格）、Top-120 分区列表、3 态驻留过滤（`Act / Load / Unl`）、`FastGeo` 集群与实例统计栏、Persistent 层检视、160 实体滚动列表与单实体属性卡片 |
| [src/studio/timeline.rs](../../crates/engine-ui/src/studio/timeline.rs) | `render_timeline_panel` | 120 帧滚动历史（视窗渲染最近 60 根柱状波形）、`> 2x avg` 卡顿告警横幅、图像+缓冲双瞬态堆显存复用条与 `PlacedResourceCache` 命中统计、**2D 瞬态堆生命周期甘特图（`RdgGanttEntry`）**、Sync2 屏障折叠 / `MergedRP`（含 Hoisted）/ 三队列波次 / `ParallelSecondary` 并行录制与 `BindDedup` 计数 |

---

## 3. 核心算法原理与数学公式

### 3.1 非阻塞 `gpui 0.2.2` 主线程事件循环与零锁 `UiBridge` 通信模型

UI 与引擎游戏线程之间由 [engine-telemetry/src/bridge.rs](../../crates/engine-telemetry/src/bridge.rs) 的 `create_ui_bridge()` 拆分为 `UiBridge`（UI 端）与 `EngineBridgeEnd`（GT 端），包含三条完全无互斥锁（Lock-Free / Wait-Free）的单向通道：

1. **输入通道 `input_tx -> input_rx`（无界 MPSC `crossbeam_channel::unbounded<InputEvent>`）**：承载 `KeyState`、`MouseDelta`、`Pan`、`Scroll`、`Reset`、`ToggleTour`。特意选用无界队列以确保在高频鼠标位移脉冲之后到达的按键抬起（`KeyUp`）与失焦重置（`Reset`）事件绝不会因有界背压被丢弃。
2. **指令通道 `cmd_tx -> cmd_rx`（无界 MPSC `crossbeam_channel::unbounded<UiCommand>`）**：`UiCommand` 采用类型擦除开放信封 `(TypeId, &'static str, Box<dyn Any + Send + Sync>)`，内置 `SelectEntity`、`InspectChunk`、`InspectPersistentLayer`、`SetViewportExtent`、`SetGpuProfile`、`SetShadowsEnabled`、`SetDenoiseEnabled`、`SetTaaEnabled`、`SetDayCycleEnabled`、`SetEnvironment`、`SetDebugView`、`ReloadShaders`、`Shutdown` 等 13 类指令，同时允许插件发送任意自定义结构体而不修改 `engine-telemetry`。
3. **遥测通道 `telemetry_tx -> telemetry_rx`（无等待三缓冲 `TripleBuffer<TelemetrySnapshot>`）**：GT 每帧尾部覆写私有写槽并原子交换就绪槽索引；UI 线程在 `window.on_next_frame` 回调中以单次原子 `Acquire` 调用 `telemetry_rx.latest()` 换入最新只读快照。大尺寸区块数组以 `Arc<[ChunkSummaryItem]>` 共享，GPU 性能帧以 `Option<Arc<GpuFrame>>` 共享，保证三缓冲翻页近零拷贝且任一端永不阻塞另一端。

### 3.2 Win32 `WS_POPUP` 视口像素对齐与 DPI 缩放换算

在 Windows 平台上，GPUI 通过 DirectComposition 合成界面。若创建普通 `WS_CHILD` 窗口，Vulkan 交换链输出容易与 DirectComposition 可视树产生 Z 序撕裂或闪烁；若创建普通顶层窗口，点击视口又会夺走 GPUI 的键盘焦点导致 `WASD` 失效。`Win32Viewport`（`src/viewport.rs`）通过以下组合策略根治上述问题：

- 以 GPUI 主窗口 `HWND` 为 `owner` 创建带 `WS_POPUP` 样式与 `WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW` 扩展样式的无边框归属弹出窗口；
- 窗口过程 `viewport_proc` 对 `WM_MOUSEACTIVATE` 恒返回 `MA_NOACTIVATE`，仅在主窗口未处前台时调用 `SetForegroundWindow(owner)`，使 **鼠标捕获（`SetCapture`）归属 Vulkan 视口、键盘焦点（`FocusHandle`）始终保留在 GPUI 主窗口**；
- 在 GPUI 每一帧 `canvas` 绘制回调中，获取当前逻辑布局矩形 $(x_{\log}, y_{\log}, w_{\log}, h_{\log})$ 与显示器的 DPI 缩放因子 $s = \text{window.scale\_factor()}$，四舍五入换算为物理像素坐标，再经 `ClientToScreen` 转换至桌面绝对坐标后执行 `SetWindowPos`（仅当矩形发生变化时触发，主窗口最小化或尺寸 $\le 0$ 时调用 `SW_HIDE`）：

$$
x_{\text{phys}} = \operatorname{round}\bigl(x_{\log} \cdot s\bigr), \quad
y_{\text{phys}} = \operatorname{round}\bigl(y_{\log} \cdot s\bigr), \quad
w_{\text{phys}} = \operatorname{round}\bigl(w_{\log} \cdot s\bigr), \quad
h_{\text{phys}} = \operatorname{round}\bigl(h_{\log} \cdot s\bigr)
$$

当物理尺寸 $[w_{\text{phys}}, h_{\text{phys}}]$ 与 `last_extent` 不等时，UI 在 `schedule_frame` 中下发 `UiCommand::set_viewport_extent`，经由 `RenderThread` 的 `AtomicU64` 实现零卡顿交换链重建。

对于指针事件，`WM_MOUSEMOVE` 的 `lparam` 拆包为有符号 16 位整型 $(x, y) = (\text{i16}(\text{lparam}),\; \text{i16}(\text{lparam} \gg 16))$ 以正确处理鼠标拖出客户区后的负坐标，再除以 DPI 因子 $s$ 归一化至逻辑像素位移（保证 100% 与 200% DPI 下相机旋转/平移灵敏度严格一致）：

$$
\Delta x = \frac{x - x_{\text{last}}}{s}, \qquad \Delta y = \frac{y - y_{\text{last}}}{s}
$$

滚轮增量统一映射为标准化步进值：Win32 `WM_MOUSEWHEEL` 路径为 $\Delta_{\text{wheel}} = \frac{\text{i16}(\text{wparam} \gg 16)}{120.0}$；GPUI 捕获层 `input_overlay`（解决 Windows 将滚轮发送给焦点窗口而非悬停弹出窗口的行为）对 `ScrollDelta::Lines(d)` 直接取 $d_y$，对触控板像素滚动 `ScrollDelta::Pixels(d)` 取 $d_y / 40.0$。同时，在调用 `SetCapture` / `ReleaseCapture` 前先从线程局部表 `POINTERS` 克隆 `Rc<Pointer>`，避免 Win32 同步重入 `WM_CAPTURECHANGED` 引发 `RefCell` 借用冲突。

### 3.3 稀疏负坐标安全的世界分区 2D 网格投影（`MapLayout`）

世界分区地图（`src/studio/partition.rs`）面对超大开放世界（如 Afterlight 2,390 个区块或极端稀疏测试世界）时，仅对实际存在的 `ChunkSummaryItem` 创建 UI 瓦片，绝不分配空网格。给定区块坐标集合 $\{(x_i, z_i)\}_{i=1}^M$，先求各轴极值 $x_{\min}, x_{\max}, z_{\min}, z_{\max}$。为杜绝两区块跨越有符号整型极限（例如 `[i32::MIN, i32::MAX]`）时发生 `i32` 减法溢出，跨度统一采用无符号绝对差 `i32::abs_diff`：

$$
S_x = |x_{\max} - x_{\min}|_{\text{u32}}, \qquad S_z = |z_{\max} - z_{\min}|_{\text{u32}}
$$

以最大画布边长 $L_{\max} = 324.0\text{ px}$ 与单格最大步距 $p_{\max} = 23.0\text{ px}$ 自适应求解格子步距 $p$、绘制边长 $a$、画布总尺寸 $(E_x, E_z)$ 及任意区块 $(x, z)$ 的左上角投影坐标 $(u, v)$：

$$
p = \min\!\left(\frac{324.0}{1 + \max(S_x, S_z)},\; 23.0\right), \qquad
a = \max\bigl(\max(p - 1.0,\; 0.8\,p),\; 1.0\bigr)
$$

$$
E_x = S_x \cdot p + a, \qquad E_z = S_z \cdot p + a, \qquad
\bigl(u(x, z),\, v(x, z)\bigr) = \bigl(|x - x_{\min}|_{\text{u32}} \cdot p,\; |z - z_{\min}|_{\text{u32}} \cdot p\bigr)
$$

每个瓦片的 GPUI 元素 ID 通过位拼接 $\text{chunk\_id}(x, z) = \bigl((x \text{ as u32 as u64}) \ll 32\bigr) \mid (z \text{ as u32 as u64})$ 构造，在全 $\mathbb{Z}_{32}^2$ 坐标空间上无碰撞。在列表视图（`listed_chunks`）中，面对数千区块采用快速选择 `select_nth_unstable_by_key` 在 $O(M)$ 期望时间内截断取前 `LIMIT = 120` 项再排序，排序键为 $\bigl(\text{Desc}(\text{residency}, \text{entity\_count}),\, (x, z)\bigr)$，确保高活跃、高实体密度区块恒居顶部。

### 3.4 Look-Dev 交互调参、8 档调试视图与 Shader 热重载

`studio/environment.rs` 提供面向美术与渲染工程师的实时 Look-Dev 参数面板，所有调节通过 `UiCommand::set_environment` 同步至 `EngineRuntime::drain_ui_commands_with`（`crates/engine-runtime/src/runtime/inspection.rs`）：

| Look-Dev 参数 | UI 步进与范围 | 预设 / 阈值与运行时物理映射 |
| :--- | :--- | :--- |
| **Time of Day** | $\pm 0.5\text{ h} \pmod{24}$ | 4 快捷预设：`Dawn (6.5h)` / `Noon (12.5h)` / `Golden (17.2h)` / `Night (22.5h)`；修改即自动暂停 `day_cycle_on` 并设置 `hour_override` |
| **Exposure EV** | $\pm 0.5\text{ EV} \in [-4.0, +4.0]$ | $|EV| < 10^{-3} \Rightarrow \text{CameraExposure::Auto}$，否则映射为 `CameraExposure::Fixed { gain_ev }` |
| **Fog Density** | $\pm 0.25\times \in [0.0, 3.0]$ | 运行时将指数高度雾密度系数映射为 $\sigma_{\text{fog}} = 0.00022 \cdot \operatorname{clamp}(d, 0, 4)$，以 $d > 0.01$ 开关 `FogMode::Scene / Off` |
| **Cloud Coverage** | $\pm 15\% \in [0\%, 100\%]$ | 写入 `atmosphere.cloud_layer[2]`，以 $c > 0.01$ 开关 `CloudMode::Scene / Clear` |
| **Wind Strength** | $\pm 0.25\times \in [0.0, 3.0]$ | 直接驱动植被 12 骨层次化风场采样振幅 |
| **Debug Visualization** | 8 档互斥开关 | `Lit`、`VisBuffer`、`Overdraw`、`WorldCache`、`VsmPages`、`MotionVectors`、`Roughness`、`Normals`（`DebugViewMode::ALL`） |
| **Live Shader Tools** | 单击触发 `ReloadShaders` | 递增 `shader_reload_count` 并置位 `render_config.capture_graph = true` 触发管线与 RDG 刷新 |

### 3.5 120 帧波形图、`> 2x avg` 卡顿检测与 RDG / Sync2 可视化

`FrameTimelineHistory`（`crates/engine-telemetry/src/bridge.rs`）维护容量 $C = 120$ 的滑动时间窗口。每推入新帧样本 $t_k$（壁钟帧耗时 `frame_ms`）时，卡顿判定基线 $B$ 与阈值 $T_{\text{hitch}}$ 定义为：

$$
B = \begin{cases} \max(\bar{t},\; 4.0\text{ ms}), & n \ge 8 \\ 16.67\text{ ms}, & n < 8 \end{cases}, \qquad
T_{\text{hitch}} = \max\bigl(2.0 \cdot B,\; 20.0\text{ ms}\bigr), \qquad
\text{hitch}_k \iff t_k > T_{\text{hitch}}
$$

引入 $4.0\text{ ms}$ 基线下限与 $20.0\text{ ms}$ 绝对下限，避免极高帧率（如 $> 150\text{ FPS}$）下 $1\text{–}2\text{ ms}$ 的正常系统抖动被误报为卡顿。随后重算窗口均值与 P99 分位数：

$$
\bar{t} = \frac{1}{n}\sum_{i=1}^n t_i, \qquad
t_{\text{P99}} = t_{\text{sorted}}\!\left[\min\!\left(\left\lfloor\frac{99n}{100}\right\rfloor,\; n - 1\right)\right]
$$

在 `studio/timeline.rs` 中，344 px 宽的波形容器取最近 60 帧绘制等宽柱状图，缩放上界 $t_{\max} = \max(20.0,\; \max_i t_i)$，单柱高度与着色规则为：

$$
h_i = \max\!\left(82.0 \cdot \operatorname{clamp}\!\left(\frac{t_i}{t_{\max}},\; 0.04,\; 1.0\right),\; 2.0\right)\text{ px}
$$

- 红色（`0xff6b6b`）：触发 `sample.hitch`；
- 琥珀色（`0xf5be69`）：超过 60 FPS 预算（$t_i > 16.67\text{ ms}$）；
- 薄荷绿（`0x5ee3b9`）：流畅帧（$t_i \le 16.67\text{ ms}$）。

RDG 瞬态显存别名复用率与 Vulkan Sync2 屏障折叠率由同一时间轴面板实时展示：

$$
\eta_{\text{alias}} = \frac{B_{\text{saved}}}{B_{\text{phys}} + B_{\text{saved}}} \times 100\%, \qquad
N_{\text{folded}} = \max(N_{\text{in}} - N_{\text{sub}}, 0), \qquad
\eta_{\text{sync2}} = \frac{N_{\text{folded}}}{N_{\text{in}}} \times 100\%
$$

其中物理显存条宽度占比 $\operatorname{clamp}(100 - \eta_{\text{alias}}, 5, 100) \times 3.2\text{ px}$、别名节省条宽度占比 $\operatorname{clamp}(\eta_{\text{alias}}, 0, 95) \times 3.2\text{ px}$。

在 **GPU 面板（`studio/gpu.rs`）** 中，采样器实行严格的按需开关控制：仅当用户切到 `PanelId::GPU` 且未冻结（`frozen.is_none()`）时下发 `SetGpuProfile(12, mode)`（每 12 帧采样一轮 GPU 时间戳），切换至任意其他标签或点击 `Freeze` 时立即下发 `window = 0` 关闭查询开销。单 Pass 耗时条宽度按当前过滤集最大耗时线性缩放 $w_i = 328.0 \cdot (t_i / \max(t_{\max}, 10^{-6}))$，并通过 GPUI `uniform_list` 虚拟化渲染保证上百 Pass 仍维持 60+ Hz UI 滚动流畅度。

---

## 4. 运行时逻辑与执行流程

### 4.1 非阻塞 UI 与引擎线程双环交互流

```mermaid
flowchart LR
    subgraph MainThread["操作系统主线程 (gpui 0.2.2)"]
        App["launch_gpui_studio / launch_gpui_studio_with_options (1560x756 Window)"]
        VP["Win32Viewport (WS_POPUP + MA_NOACTIVATE)"]
        SV["StudioView (Header + 5 Tabs + Custom Panels + StudioLaunchOptions)"]
        NF["schedule_frame (window.on_next_frame)"]
        App --> SV
        SV --> VP
        NF --> SV
    end

    subgraph Bridge["零锁通信桥 (engine-telemetry::UiBridge)"]
        IQ["input_tx / input_rx (Unbounded MPSC InputEvent)"]
        CQ["cmd_tx / cmd_rx (Unbounded MPSC UiCommand)"]
        TB["TripleBuffer (Wait-Free TelemetrySnapshot)"]
    end

    subgraph EngineThreads["后台引擎线程 (engine-runtime)"]
        GT["Game Thread (EngineRuntime::step_frame)"]
        RT["Render Thread + RhiThread (Vulkan Swapchain)"]
        GT --> RT
    end

    VP -- "MouseDelta / Pan / Wheel (DPI 归一化)" --> IQ
    SV -- "KeyState / ToggleTour / Reset" --> IQ
    SV -- "SetEnvironment / InspectChunk / SetViewportExtent / SetGpuProfile" --> CQ
    IQ --> GT
    CQ --> GT
    GT -- "publish_telemetry (每帧尾部翻转)" --> TB
    TB -- "telemetry_rx.latest (Acquire 无等待)" --> NF
    VP -. "RawWindowHandle (PreparedSurface 初始化移交)" .-> RT
```

### 4.2 Win32 视口拖拽捕获与焦点保护状态机

```mermaid
stateDiagram-v2
    [*] --> Idle: 初始化 WS_POPUP (WS_EX_NOACTIVATE)
    Idle --> Dragging: WM_L/R/MBUTTONDOWN -> SetCapture(hwnd), 记录起点
    Dragging --> Dragging: WM_MOUSEMOVE -> DPI 归一化派发 MouseDelta 或 Pan
    Dragging --> Idle: 对应 WM_*BUTTONUP -> ReleaseCapture()
    Dragging --> Idle: WM_CAPTURECHANGED / WM_CANCELMODE -> 清除 drag 状态
    Dragging --> Idle: GPUI 窗口失焦 / on_blur -> cancel_drag() + InputEvent Reset
    Idle --> Hidden: 主窗口最小化 (IsIconic) 或视口尺寸 <= 0 -> SW_HIDE
    Hidden --> Idle: 视口尺寸恢复 -> SetWindowPos(SWP_NOACTIVATE | SWP_SHOWWINDOW)
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 严格的依赖单向隔离（CI 守卫验证）

在 [crates/engine-runtime/tests/module_boundaries.rs](../../crates/engine-runtime/tests/module_boundaries.rs) 中，CI 规则显式校验：

```rust
"engine-ui" | "engine-telemetry" if to.starts_with("engine-") || to.starts_with("render-") => {
    let allowed = if name == "engine-ui" {
        to == "engine-telemetry"
    } else {
        matches!(to, "engine-core" | "engine-jobs")
    };
    assert!(allowed, "keep UI reports independent: {name} -> {to}");
}
```

- **`engine-ui` 唯一允许依赖的内部引擎 crate 是 `engine-telemetry`**：它不引入 `engine-world`、`engine-render-core`、`engine-rhi-vulkan` 或 `engine-runtime`（后者仅作为 `[dev-dependencies]` 用于单测验证指针到 `CameraController` 的闭环）。
- **无反向依赖**：任何底层 `engine-*`、`render-*` 或 `scene-*` crate 均不依赖 `engine-ui`；仅顶层应用 `apps/citadel-studio` 同时连接 `engine-ui` 与 `engine-runtime`。

### 5.2 上下游接口契约表

| 交互边界 | 方向 | 协议与约束 |
| :--- | :--- | :--- |
| **宿主初始化 (`citadel-studio` $\to$ `engine-ui`)** | 回调 | `launch_gpui_studio(bridge, on_viewport_ready)` 在主线程创建窗口和 `Win32Viewport` 后，将 `Rc<dyn ViewportSurface>` 传回宿主；宿主**必须在主线程**调用 `EngineRuntime::prepare_surface` 构造 `PreparedSurface`，再将其移交后台游戏线程。 |
| **自定义面板插件 (`citadel-studio` / 工具 $\to$ `engine-ui`)** | Trait | 实现 `StudioPanel` 并通过 `StudioView::register_panel` 注册；面板仅能读 `&TelemetrySnapshot`（含扩展 `sections`）并向 `&CommandSender` 发送自定义 `UiCommand`。 |
| **退出清理 (`engine-ui` $\to$ `engine-runtime`)** | Drop | `StudioView::drop` 自动向 `cmd_tx` 发送 `UiCommand::shutdown()`，通知 GT 优雅退出主循环并调用 `flush_gpu()` 释放 Vulkan 交换链。 |

---

## 6. 验证命令与实测基准数据

### 6.1 单元测试与依赖边界验证

```powershell
# 运行 engine-ui 单元测试（覆盖稀疏极端负坐标 MapLayout、Top-120 分区排序、Win32 捕获拖拽与失焦保护）
cargo test -p engine-ui

# 运行 engine-telemetry 桥接与 120 帧卡顿检测器单元测试
cargo test -p engine-telemetry --features bridge

# 校验 engine-ui 仅依赖 engine-telemetry 的 CI 边界测试
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 交互式 Studio 启动与实测性能背景（RTX 5070 · 1280×720）

```powershell
# 启动 Afterlight 交互式 GPUI Studio（内嵌 Vulkan 视口 + 5 大实时检视面板）
cargo run --release -p citadel-studio -- --scene scenes/afterlight

# 启动 Kovir 交互式 GPUI Studio
cargo run --release -p citadel-studio -- --scene scenes/kovir
```

在 **NVIDIA GeForce RTX 5070（1280×720、`--validate-resources`）** 实测环境中，后台引擎在零回读流水线下稳定维持：
- **Afterlight**：**92.2 FPS / 10.84 ms**，Timeline 面板实时上报 Sync2 屏障折叠 `386 -> 195`（49.5% 折叠率），资源故障 `faults: 0`；
- **Kovir**：**126.5 FPS / 7.90 ms**，Timeline 面板实时上报 Sync2 屏障折叠 `345 -> 181`（47.5% 折叠率），资源故障 `faults: 0`；

凭借全链路无锁 `UiBridge`，GPUI 侧边栏持续以显示刷新率重绘波形与 2D 分区图时对 GT / RT / RHI 零阻塞。
