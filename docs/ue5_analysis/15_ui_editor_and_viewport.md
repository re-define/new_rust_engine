# 15. Unreal Engine 5.7+ 编辑器 UI（Slate）、视口嵌入与 World Partition 可视化深度对比

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 编辑器 UI 范式与渲染线程架构的根本分野

游戏引擎编辑器 UI 面临一对经典的架构矛盾：**交互响应零卡顿（线程解耦）** vs **与 3D 渲染管线无缝叠层合成（同 RHI 共享）**。UE 5.7+（Slate）与 `new_rust_engine`（`gpui` Studio）恰好站在这一权衡谱系的两端，各具鲜明优势与代价：

```mermaid
flowchart TB
    subgraph UE5["UE 5.7+ Slate 架构 (同 RHI 统一合成 / GT 耦合)"]
        GT_U["GameThread: SlateApplication::Tick\n直接读取 UWorld / UObject / EditorHash"] --> Paint_U["Retained SWidget 树 + FastPath 顶点缓存\n-> 3 槽 FSlateDrawBuffer"]
        Paint_U --> RT_U["RenderThread: SlateRHIRenderer\n复用引擎同一 RHI 与 FRDGBuilder"]
        RT_U --> Comp_U["FSceneViewport 离屏渲染目标\n作为纹理直接绘入 SViewport 底层\n上层 SOverlay / 下拉菜单零 OS 裁切"]
    end

    subgraph NRE["new_rust_engine gpui Studio 架构 (严格线程隔离 / 双 GPU 表面)"]
        UI_R["OS Main/UI Thread: gpui 0.2.2\n(独立 DirectComposition GPU 后端)\nEntity<StudioView> 声明式重建"] <-->|"无锁 TripleBuffer<TelemetrySnapshot>\n+ bounded(512) Input + unbounded UiCmd"| GT_R["engine-game-thread\nWorld / UAF / Mover / Physics"]
        GT_R --> RT_R["engine-render-thread -> engine-rhi-thread\n独立 Vulkan 1.3 设备"]
        RT_R --> Popup["owned WS_POPUP Win32 HWND\n(HTTRANSPARENT 穿透输入 + AtomicU64 合并缩放)\nLinear Blit -> Swapchain (MAILBOX)"]
        UI_R -.->|"ClientToScreen + SetWindowPos 同步矩形"| Popup
    end
```

---

## 2. UE 5.7+ Slate、视口与 World Partition 编辑器核心机制

### 2.1 保留模式快路径缓存与统一 RDG 批绘制
1. **声明式响应式属性与脏标记失效**：`SWidget` 树通过 `TAttribute` / 成员注册 `TSlateAttribute` 追踪数据变化，仅触发细粒度 `EInvalidateWidgetReason`（布局 / 绘制 / 易变），未变更子树直接复用 `FSlateCachedFastPathRenderingData` 中的顶点/索引缓存，且空闲时自动休眠（`AllowSlateToSleep` + `ActiveTimer` 门控），CPU 开销极低；
2. **共享引擎 RHI / RDG 合成**：`FSlateRHIRenderer` 把全部 UI 元素合批上传至 RDG 易失缓冲，在 **RenderThread 同一 `FRDGBuilder`（开启 `ParallelSetup | ParallelExecute`）** 中与 3D 视口纹理一起绘制，天然支持任意半透明悬浮 HUD、弹出菜单、工具提示叠在 3D 画面之上，且支持 HDR UI 合成。

### 2.2 离屏视口嵌入与同步缩放
- 编辑器视口（`SAssetEditorViewport` → `SEditorViewport` → `SViewport` + `FSceneViewport`）将 3D 场景渲染至独立 `RenderTargetTextureRHI`，再通过 `FSlateDrawElement::MakeViewport` 作为普通纹理贴片画入 Slate；
- 拖拽缩放窗口时，UE 走**同步管线冲洗策略**（`FlushRenderingCommands()` → 重建离屏 RT 与 Swapchain → `FRenderCommandFence::Wait()`），优点是缩放瞬间保持 1:1 原生像素锐利，代价是快速拖拽窗口边缘时 GT/RT 容易出现短暂帧顿挫。

### 2.3 `SWorldPartitionEditorGrid2D` 交互式大世界画布与反射检视器
- **无限 2D 变换画布**：维护 `FTransform2d (WorldToScreen / ScreenToWorld)`，支持右键拖拽平移、光标锚定滚轮缩放（`1e-8..10.0`）、左键吸附框选区域、中键测距尺、多级 LOD 淡入网格线、烘焙 `WorldMiniMapBrush` 俯视底图、相机朝向箭头以及右键上下文操作（加载/卸载选中区域、构建 HLOD、传送相机）；
- **轻量描述符预览**：查询 `EditorHash->ForEachIntersectingActor(ViewRectWorld)` 遍历离线 `FWorldPartitionActorDescInstance`（无需加载真实 Actor `UObject`），并实时叠加脏对象与选中高亮；
- **通用反射检视（`SSceneOutliner` + `SDetailsView`）**：借助 `UClass`/`FProperty` 反射系统把任意 `UObject` 展开为可编辑、支持多选与 Undo/Redo 事务的树状属性面板；
- **多维调试开关与线程安全 CVar**：每视口独立 `FEngineShowFlags`（覆盖 Nanite/Lumen/VSM/MegaLights/线框等上百种视图模式）；全局 `TConsoleVariableData<T>` 采用 `ShadowedValue[2]`（GT/RT 双影子槽）实现无锁跨线程 CVar 读取；`FStatUnitData` 保存 200 帧环形历史绘制实时帧时曲线。

---

## 3. `new_rust_engine`（`engine-ui` + `citadel-studio`）现状与逐维度细节对比

`new_rust_engine` 的编辑器前端位于 [crates/engine-ui](../../crates/engine-ui/src/studio.rs)（`studio.rs` / `viewport.rs`）与 [telemetry.rs](../../crates/engine-runtime/src/telemetry.rs) / [main.rs](../../apps/citadel-studio/src/main.rs)：

| 对比维度 | UE 5.7+ (Slate / UnrealEd) | `new_rust_engine` (`gpui 0.2.2` Studio) | 优势与真实短板 |
| :--- | :--- | :--- | :--- |
| **UI 线程隔离** | Slate 运行在 GameThread，直接解引用 `UWorld`/`UObject`；GT 重负载会卡 UI | **`engine-ui` 与核心引擎零编译依赖、彻底线程隔离**：UI 跑在 OS 主线程，GT/RT/RHI 独立运行，跨线程仅通过无锁 **`TripleBuffer<TelemetrySnapshot>`** + `crossbeam_channel` 通信 | **亮点**：就算 GT 正在进行重流式/物理突刺，UI 侧面板、按钮与滚动依然丝滑不卡顿；零跨线程对象悬空风险 |
| **视口嵌入与窗口缩放** | 离屏 RHI 纹理直接绘入 Slate 同 RDG 合成；缩放执行 `FlushRenderingCommands()` 1:1 重建 | Windows 下由于 `gpui` DirectComposition 会盖住 `WS_CHILD`，采用**附属无焦点 `WS_POPUP`（`HTTRANSPARENT` 透传输入）**紧贴跟随；缩放通过 **`AtomicU64` 合并目标尺寸** + **100 ms 超时 `acquire_next_image`** + 后台 `Linear Blit` | **亮点**：彻底根治拖拽缩放死锁与卡顿！<br>**短板**：① `WS_POPUP` 浮在 `gpui` 表面之上，若未来添加下拉菜单/悬浮气泡覆盖视口区会被遮挡；② 内部 `FrameRenderTargets` 固定分辨率靠线性 Blit 拉伸，拉大窗口会略微发软 |
| **World Partition 可视化** | 无限缩放平移 2D `FTransform2d` 画布 + 俯视底图 + 框选加载/卸载 + 朝向箭头（需进编辑器或调试命令看运行时流式） | **开箱即用的实时 4 态流式可视化**：`Map`（自适应色彩方格，标出相机块与选中块）+ `List`（按驻留等级/实体数排序）+ 过滤胶囊（`All/Act/Dorm/Prx/Persist`），**实时展示 64 KiB SoA 块占用数**，点击任意区块或 Persistent 层实时下钻至内部 Entity 列表（含标签徽章）与详情检视 | 运行时 4 态驻留与内存块占用透明度极高；短板是 2D Map 用 Flexbox `div` 排布，暂不支持画布平移缩放、距离环圆圈、搜索过滤与手动钉选/传送 |
| **实体检视与 3D 拾取** | `SDetailsView` 反射双向编辑 + Undo/Redo；3D 视口靠独立 HitProxy Pass + 同步回读拾取 | 侧边栏选中实体展示格式化只读文本（ID/代纪/世界坐标/所在 Chunk·Block·Row/标签/资产句柄）；`RenderSnapshot::selected_entity` 已提取但尚未驱动高亮与 3D 点击拾取 | 尚缺属性反向编辑命令与视口 3D 拾取（但我们的规范 64-bit **`vis64_buf` 天然包含全部 4 类几何实例 ID**，实现零额外 Pass 拾取成本极低！） |
| **运行开关、CVar 与性能剖析** | `FEngineShowFlags` + 双影无锁 `IConsoleVariable` + `FStatUnitData` 200 帧曲线 + Unreal Insights | `RenderConfig` 5 项实时开关（巡游/自由飞行、阴影、降噪、TAA+ACES、24h 昼夜）+ 实时标量遥测（FPS/GT/RT/RHI/页池/RDG 执行数）；`UiCommand` 已预留控制台协议但尚未挂 UI 抽屉；`schedule_frame` 每 UI 帧主动 `notify` 无空闲休眠 | 缺少 CVar 控制台抽屉、多视图调试模式（Vis64/Meshlet/VSM/Hi-Z 可视化）与 200 帧历史折线/Pass 级 GPU 耗时条形图 |

---

## 4. `new_rust_engine` 编辑器 UI 高 ROI 演进路线（P2）

1. **P2.1 — Vulkan / DXGI 共享纹理零弹窗嵌入（淘汰 `WS_POPUP` 遮挡）**
   - 启用 `VK_KHR_external_memory_win32` + `VK_KHR_external_semaphore_win32`，将双缓冲 `ldr_output` 经 NT Handle 导出至 DXGI 共享纹理并直接绘入 `gpui` GPU 画布，彻底消除浮窗层级遮挡；配套防抖（150 ms）内部 RenderTarget 动态分辨率重建，兼顾拖拽丝滑与 1:1 锐利画质。
2. **P2.2 — 基于 `vis64_buf` 的零额外 Pass 3D 视口拾取与选框高亮**
   - 复用现有 `vis64_buf` + `decodeInstanceFromVis`，新增仅 1 个线程的 `pick_vis64.slang` 读取鼠标点击像素对应的 `(inst_idx, depth)`，借用现成的 `N-2` 零停顿回读通道回传 `EntityId`，并叠加选中轮廓高亮、`F` 键聚焦与 `Alt+左键` 轨道相机。
3. **P2.3 — 双影无锁 `CVarRegistry`、调试视图模式与可编辑属性面板**
   - 参照 UE `TConsoleVariableData` 落地 CVar 注册表与折叠控制台抽屉，一键切换 `Lit / Vis64 / Meshlets / VoxelBricks / VSM / MotionVectors / Hi-Z` 诊断视图；将只读详情升级为类型化可编辑属性（变换 / 标签 / 光源 / 材质参数）经 `UiCommand::MutateEntityProperty` 写回 GT。
4. **P2.4 — `VkQueryPool` GPU Pass 剖析图与 `gpui::canvas` 交互式大世界地图**
   - 在 `RhiThread` 增加零停顿 `N-2` 时间戳查询池，于 `studio.rs` 用 `gpui::canvas` 绘制 200 帧耗时折线与 RDG Pass 甘特条；同步将 World Partition 2D 网格迁至支持平移/缩放/距离环圆/相机视锥扇形与一键传送的 `gpui::canvas`。
