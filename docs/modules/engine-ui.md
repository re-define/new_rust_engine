# `engine-ui` — 纯遥测驱动的 GPUI Studio 外壳与零闪烁原生 Vulkan 视口

- **所属层级**：Layer 4 — 运行时组装、编辑器与工具链层（Zero-Renderer-Coupled GPUI Editor Shell & Native Viewport Compositor）
- **Crate 路径**：`crates/engine-ui`
- **工作区依赖**：生产依赖**仅 `engine-telemetry`**（外部依赖 `gpui =0.2.2`、`raw-window-handle`、Windows `windows-sys`；`[dev-dependencies]` 仅依赖纯 CPU `engine-sim`），由 CI `module_boundaries.rs` 强制保证**零 `engine-runtime`、零 `engine-world`、零 `engine-render-core`、零 `ash` 生产依赖**。`StudioRoot` 仅在遥测快照实际变更时触发 `cx.notify()`，`FrameTimelineHistory` 采样滑窗改用 `VecDeque` + 栈上 p99 排序零热路径堆分配。

---

## 1. 模块职责与完全解耦架构

`engine-ui` 通过 `engine-telemetry` 的无锁 `UiBridge` 与引擎核心彻底物理隔离（独立编译、可在无引擎实例下单独测试 UI 面板）：

1. **三通道无锁双向桥接**：
   - **上行高频输入**：`InputRingBuffer` 传输键鼠状态、视角增量 `MouseDelta`、中键平移 `Pan`、滚轮调速与窗口失焦 `FocusLost`；
   - **上行低频控制**：`CommandSender` 发送开放式 `UiCommand`（13 类内置光照/大气/相机/调试视图/热重载/检查命令 + `TypeId` 自定义插件命令）；
   - **下行只读遥测**：三缓冲 `TelemetrySnapshot` + 类型擦除 `TelemetrySections` 驱动所有编辑器面板刷新。
2. **Win32 零闪烁双窗口原生合成（`viewport.rs`）**：在 Windows 下创建隶属于 GPUI 主窗口的 `WS_POPUP`（`WS_EX_NOACTIVATE | WS_EX_TOOLWINDOW`）原生子表面悬浮在 GPUI DirectComposition 层之上，交由 Vulkan Swapchain 直接翻转呈现（零 CPU/GPU 跨 API 纹理拷贝），同时将键盘焦点保留在 GPUI 主窗口并在失焦/`WM_CAPTURECHANGED` 时自动排空输入防按键粘连。
3. **开放式面板插件系统（`StudioPanel`）与按需零开销 GPU 剖析**：内置 5 个工作台面板，且**仅当用户切入 `GPU` 标签页且未冻结时才自动发送 `SetGpuProfilingEnabled(true)`** 开启 1/12 抽样硬件时间戳采集，切离标签页立即关闭（常规游玩零 Query 开销）。

---

## 2. 真实源码目录结构

```text
crates/engine-ui/src/
├── lib.rs                 # PanelId, StudioPanel trait, StudioLaunchOptions 与 launch_gpui_studio_with_options 入口
├── viewport.rs            # ViewportSurface, ViewportPlatform::{Win32Popup, HeadlessFallback} 与 Win32 Owned WS_POPUP 零闪烁原生 Vulkan 视口合成/输入捕获
└── studio.rs              # StudioRoot 主工作台布局、顶栏指标与面板标签切换器
    ├── partition.rs       # Chunks 面板：2D 世界区块三态驻留热力网格、区块详情与实体组件检查器
    ├── environment.rs     # Environment 面板：时间/昼夜循环、曝光、云量、风力、太阳强度与 8 档调试视图
    ├── gpu.rs             # GPU 面板：三队列校准 Pass 耗时榜、按需时间戳开关与显存 MemoryClass 预算账单
    ├── timeline.rs        # Timeline 面板：120 帧卡顿尖峰定位器与 2D RDG 瞬态显存别名(Offset x Tick)甘特图
    └── controls.rs        # Controls 面板：飞行速度、漫游开关、着色器热重载与快捷键速查
```

---

## 3. 开放式面板扩展契约

宿主应用或外部工具可通过 `StudioView::register_panel` 注入任意自定义面板而无需修改 `engine-ui`：

```rust
pub trait StudioPanel: 'static {
    fn id(&self) -> PanelId;
    fn title(&self) -> &'static str;
    fn render(&mut self, snap: &TelemetrySnapshot, cmd_tx: &CommandSender) -> AnyElement;
}
```

---

## 4. 相关文档

- 无锁 `UiBridge`、输入环与三缓冲遥测协议：[engine-telemetry.md](engine-telemetry.md)
- 宿主交互模式启动流程：[citadel-studio.md](citadel-studio.md)
