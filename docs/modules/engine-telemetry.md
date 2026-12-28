# `engine-telemetry` 模块技术文档

> **架构层级**：Layer 0 — GPU 剖析/显存遥测值类型与 UI ↔ 游戏线程无锁双向桥接契约层  
> **物理路径**：[`crates/engine-telemetry/`](../../crates/engine-telemetry/)

---

## 1. 模块定位与核心职责

`engine-telemetry` 采用**双模态编译特征**设计，将底层渲染器诊断数据与顶层 `gpui` 工作台彻底解耦：

1. **默认无 Feature 模式（零外部依赖）**：供 `engine-rhi-vulkan`、`engine-render-core`、`render-post` 引入，定义开放式着色器可视化视图标识符 `DebugViewId(pub u32)` 与线程安全开放注册表 `DebugViewRegistry`（内置 `0..=7`，插件从 `>= 8` 动态注册）、多队列 GPU 时间戳剖析模型（`GpuQueue` / `GpuPass` / `GpuBatch` / `GpuFrame`）、14 类显存分类账本（`MemoryClass` / `GpuMemoryStats`）以及带迟滞环的双量表显存压力状态机（`MemoryPressure`）。
2. **`bridge` Feature 模式**：供 `engine-runtime` 与 `engine-ui` 启用（仅依赖 `engine-core`、`engine-jobs`、`crossbeam-channel`），提供主线程 Studio UI 与后台游戏线程之间的无锁双向通道 `UiBridge` / `EngineBridgeEnd`、类型擦除开放命令信封 `UiCommand`、开放遥测扩展表 `TelemetrySections` 以及 120 帧滚动卡顿与 RDG 甘特图历史 `FrameTimelineHistory`。

> **CI 边界红线**（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）：`engine-telemetry` 严禁依赖任何 `render-*`、`engine-render-core`、`engine-world` 或 `gpui`，确保 `engine-ui` 仅需依赖 `engine-telemetry` 即可独立编译全部检视面板。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 依赖**：可选 `bridge = ["dep:engine-core", "dep:engine-jobs", "dep:crossbeam-channel"]`。

| 源码文件 | 核心公开类型 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-telemetry/src/lib.rs) | `DebugViewId`、`DebugViewDesc`、`DebugViewRegistry`、`debug_view_registry()`、`mib()` | 开放式可视化调试视图 ID（`#[repr(transparent)] struct DebugViewId(pub u32)`，内置 `0..=7`，插件 `>= 8` 动态注册）、CLI 解析、UI 色彩图例、快捷键循环与统一 MiB 换算辅助 |
| [`src/gpu.rs`](../../crates/engine-telemetry/src/gpu.rs) | `GpuQueue`、`GpuPassKind`、`GpuPass`、`GpuBatch`、`GpuProfileMode`、`GpuFrame` | Graphics / AsyncCompute / Transfer 三硬件队列剖析记录与 `Isolated` / `Overlap` 计时模式契约 |
| [`src/memory.rs`](../../crates/engine-telemetry/src/memory.rs) | `MemoryClass` (14 类)、`MemoryUsage`、`GpuMemoryStats`、`DeviceMemoryBudget`、`DeletionStats`、`MemoryPressure`、`RenderMemoryStats` | 14 类显存实时/峰值账本与防溢出整数迟滞压力评估器 |
| [`src/bridge.rs`](../../crates/engine-telemetry/src/bridge.rs) | `InputEvent`、`UiCommand`、`commands::*`、`RdgGanttEntry`、`RdgTelemetrySummary`、`FrameTimelineHistory`、`TelemetrySections`（含零拷贝 `insert_arc`）、`TelemetrySnapshot`、`UiBridge`（含 `preview_rx`）、`EngineBridgeEnd`（含 `preview_tx`）、`create_ui_bridge` | `#[cfg(feature = "bridge")]`：输入流、开放命令总线、120 帧滚动时间轴、三缓冲遥测快照与子窗口资产预览帧三缓冲通道 |
| [`src/preview.rs`](../../crates/engine-telemetry/src/preview.rs) | `AssetPreviewMode`、`PreviewLightPreset`、`TextureChannelMode`、`MaterialShapeMode` | 无 Feature 零依赖资产预览模式单源枚举，由 `engine-assets`、`engine-telemetry` 与 `engine-ui` 直接共用 |
| [`src/assets.rs`](../../crates/engine-telemetry/src/assets.rs) | `AssetOriginKind`、`AssetCategory`、`SceneProjectEntry`、`SceneAssetSummary`、`SceneProjectSnapshot`、`SelectedEntityAssets`、`AssetPreviewRequest`、`AssetPreviewFrame` | `#[cfg(feature = "bridge")]`：场景工程目录、本地/外部/程序化资产清单与浮动资产预览子窗口纯数据 DTO 契约 |

---

## 3. 核心数据结构与内存布局

- **`DebugViewId`（`#[repr(transparent)] pub struct DebugViewId(pub u32)`）与 `DebugViewRegistry`**：内置常量 `LIT=0`、`CLUSTERS=1`、`CLOD=2`、`VOXELS=3`、`VIS_BUFFER=4`、`NORMALS=5`、`ROUGHNESS=6`、`MOTION_VECTORS=7` 与着色器 `DebugViewPush.mode` 一一对应；任意 `render-*` 特性包或插件可通过 `debug_view_registry().register(...)` 注册自定义可视化视图（自动分配 `>= 8` ID），Studio UI 环境面板与 `--debug-view` CLI 自动发现并渲染全部已注册视图。
- **`MemoryClass`（`#[repr(u8)]`，14 类）**：`Scene(0)`、`Geometry(1)`、`GeometryPool(2)`、`Texture(3)`、`TexturePool(4)`、`Shadow(5)`、`Visibility(6)`、`Frame(7)`、`Target(8)`、`Transient(9)`、`RayTracing(10)`、`Compute(11)`、`Upload(12)`、`Readback(13)`。`GpuMemoryStats` 内嵌定长 `[MemoryUsage; 14]`（528 B `Copy` 值类型，零堆分配）。
- **开放命令信封 `UiCommand`**：`{ name: &'static str, payload: Box<dyn Any + Send + Sync> }`（通过 `(*payload).type_id()` 实现零冗余字段类型分发），支持任意插件或场景定义自有命令结构体并通过 `cmd.downcast::<MyCmd>()` 链式匹配消费，无需修改核心枚举；`FrameTimelineHistory` 直接内嵌 `pub rdg: RdgTelemetrySummary` 消除 17 项平行扁平字段，`MemoryUsage::remove` 采用饱和减法防止无符号下溢。
- **开放遥测分段 `TelemetrySections`**：`HashMap<TypeId, Arc<dyn Any + Send + Sync>>`，允许任意子系统向 `TelemetrySnapshot` 注入自定义只读面板数据并由自定义 `StudioPanel` 读取。
- **双向无锁桥 `create_ui_bridge`**：
  - UI $\to$ GT：`Sender<InputEvent>` + `Sender<UiCommand>`（内置含场景工程加载/新建/保存、本地导入/外部引用/搜索根目录挂载、场景放置及资产预览请求等 23 类开放命令）；
  - GT $\to$ UI：`TripleWriter<TelemetrySnapshot>` $\leftrightarrow$ `TripleReader<TelemetrySnapshot>` + `TripleWriter<Option<Arc<AssetPreviewFrame>>>` $\leftrightarrow$ `TripleReader<Option<Arc<AssetPreviewFrame>>>`（Wait-Free 单字节原子交换）。

---

## 4. 关键接口契约

1. **队列局部时钟契约（`GpuPass` / `GpuBatch`）**：`start_ms` 仅相对于本帧当前硬件队列的首个时间戳起点；不同队列（如 `Graphics` 与 `AsyncCompute`）时钟相互独立。若批次内任一 Pass 时间戳未就绪（`None`），`GpuBatch::duration_ms()` 整体返回 `None`，绝不以 `0.0` 污染分位数统计。
2. **纯观测非侵入契约（`MemoryPressure`）**：`MemoryPressure` 仅供遥测告警与报表展示，**严禁**反向篡改流送页决策、队列容量或渲染画质，保证带剖析与不带剖析运行时画面与帧行为严格一致。

---

## 5. 核心算法与数学公式

### 5.1 双量表整数交叉乘法迟滞显存压力状态机（`MemoryPressure::next`）

同时独立评估两个存在重叠关系的物理量表（严禁相加）：
- 量表 1（驱动预算或物理堆）：若 `driver_budget_bytes > 0` 取 $(U_1, L_1) = (\text{driver\_usage}, \text{driver\_budget})$，否则取 $(\text{live\_local}, \text{heap\_bytes})$；
- 量表 2（引擎可选软上限）：$(U_2, L_2) = (\text{live\_local}, \text{target})$。

采用 `u128` 整数交叉乘法判定是否达到百分比阈值 $P\%$（零 `u64` 乘法溢出、零浮点舍入）：

$$
\text{at\_least}(P) \iff \exists i \in \{1, 2\}:\; L_i > 0 \;\land\; 100 \cdot U_i \ge P \cdot L_i
$$

带迟滞环（Hysteresis）的状态转移规则：
- **`Critical`**：当前已处 `Critical` 时维持阈值为 **$92\%$**，从低态进入阈值为 **$97\%$**；
- **`High`**（未达 `Critical` 时）：从 `Normal` 进入阈值为 **$90\%$**，当前已处 `High` 或从 `Critical` 回落时维持阈值为 **$85\%$**（即必须降至 $<85\%$ 才恢复 `Normal`）；
- **`Normal`**：其余情况。

### 5.2 120 帧滚动动态基线卡顿（Hitch）检测

`FrameTimelineHistory` 维护最近 $N \le 120$ 帧样本，推入新帧前根据当前滑动均值 $\bar{t}$ 计算自适应卡顿门限：

$$
t_{\text{base}} = \begin{cases}
16.67\text{ ms}, & N < 8 \\
\max(4.0,\; \bar{t}), & N \ge 8
\end{cases}, \qquad
t_{\text{hitch}} = \max(20.0\text{ ms},\; 2.0 \cdot t_{\text{base}})
$$

当 `sample.frame_ms > t_hitch` 时标记 `hitch = true` 并累加 `hitch_count`；P99 帧耗时取升序样本下标 $\min(N - 1, \lfloor 99N / 100 \rfloor)$。
