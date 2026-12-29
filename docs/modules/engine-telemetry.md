# `engine-telemetry` 模块技术文档

> **架构层级**：Layer 0 — GPU 剖析/显存遥测值类型与 UI ↔ 游戏线程无锁双向桥接契约层  
> **物理路径**：[`crates/engine-telemetry/`](../../crates/engine-telemetry/)

---

## 1. 模块定位与核心职责

`engine-telemetry` 按编译特性分离基础诊断、资产目录和工作台通信。

1. **默认无 Feature 模式（零外部依赖）**：供 `engine-rhi-vulkan`、`engine-render-core`、`render-post` 引入，定义开放式着色器可视化视图标识符 `DebugViewId(pub u32)` 与线程安全开放注册表 `DebugViewRegistry`（内置 `0..=7`，插件从 `>= 8` 动态注册）、多队列 GPU 时间戳剖析模型（`GpuQueue` / `GpuPass` / `GpuBatch` / `GpuFrame`）、14 类显存分类账本（`MemoryClass` / `GpuMemoryStats`）以及带迟滞环的双量表显存压力状态机（`MemoryPressure`）。
2. **`catalog` 特性**仅引入 `engine-core`，向 `engine-sim` 提供资产来源、分类、工程清单和预览数据。无需引入界面命令、帧时间线或通道。
3. **`bridge` 特性**：供 `engine-runtime` 与 `engine-ui` 启用（仅依赖 `engine-core`、`engine-jobs`、`crossbeam-channel`），提供主线程 Studio UI 与后台游戏线程之间的无锁双向通道 `UiBridge` / `EngineBridgeEnd`、类型擦除开放命令信封 `UiCommand`、开放遥测扩展表 `TelemetrySections` 以及 120 帧滚动卡顿与 RDG 甘特图历史 `FrameTimelineHistory`。

> **本地边界检查**（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）：`engine-telemetry` 严禁依赖任何 `render-*`、`engine-render-core`、`engine-world` 或 `gpui`，确保 `engine-ui` 仅需依赖 `engine-telemetry` 即可独立编译全部检视面板。

---

## 2. 依赖关系与真实源码布局

- **`Cargo.toml` 依赖**：`catalog = ["dep:engine-core"]`，`bridge = ["catalog", "dep:engine-jobs", "dep:crossbeam-channel"]`。

| 源码文件 | 核心公开类型 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-telemetry/src/lib.rs) | `DebugViewId`、`DebugViewDesc`、`DebugViewRegistry`、`debug_view_registry()`、`mib()` | 开放式可视化调试视图 ID（`#[repr(transparent)] struct DebugViewId(pub u32)`，内置 `0..=7`，插件 `>= 8` 动态注册）、CLI 解析、UI 色彩图例、快捷键循环与统一 MiB 换算辅助 |
| [`src/gpu.rs`](../../crates/engine-telemetry/src/gpu.rs) | `GpuQueue`、`GpuPassKind`、`GpuPass`、`GpuBatch`、`GpuProfileMode`、`GpuFrame` | Graphics / AsyncCompute / Transfer 三硬件队列剖析记录与 `Isolated` / `Overlap` 计时模式契约 |
| [`src/memory.rs`](../../crates/engine-telemetry/src/memory.rs) | `MemoryClass` (14 类)、`MemoryUsage`、`GpuMemoryStats`、`DeviceMemoryBudget`、`DeletionStats`、`MemoryPressure`、`RenderMemoryStats` | 14 类显存实时/峰值账本与防溢出整数迟滞压力评估器 |
| [`src/bridge.rs`](../../crates/engine-telemetry/src/bridge.rs) | `UiCommand`、`commands::*`、`TelemetrySections`（含零拷贝 `insert_arc`）、`TelemetrySnapshot`、`UiBridge`（含 `preview_rx`）、`EngineBridgeEnd`（含 `preview_tx`）、`create_ui_bridge` | `bridge` 特性提供开放命令总线、三缓冲遥测快照与子窗口资产预览帧三缓冲通道 |
| [`src/timeline.rs`](../../crates/engine-telemetry/src/timeline.rs) | `FrameTimingSample`、`RdgGanttEntry`、`RdgTelemetrySummary`、`FrameTimelineHistory` | `bridge` 特性提供 120 帧滚动时间轴、卡顿检测和 RDG 甘特图数据 |
| [`src/preview.rs`](../../crates/engine-telemetry/src/preview.rs) | `AssetPreviewMode`、`PreviewLightPreset`、`TextureChannelMode`、`MaterialShapeMode` | 无 Feature 零依赖资产预览模式单源枚举，由 `engine-assets`、`engine-telemetry` 与 `engine-ui` 直接共用 |
| [`src/assets.rs`](../../crates/engine-telemetry/src/assets.rs) | `AssetOriginKind`、`AssetCategory`、`SceneProjectEntry`、`SceneAssetSummary`、`SceneProjectSnapshot`、`SelectedEntityAssets`、`AssetPreviewRequest`、`AssetPreviewFrame` | `#[cfg(feature = "catalog")]`：场景工程目录、本地/外部/程序化资产清单与浮动资产预览子窗口纯数据 DTO 契约 |

---

## 3. 核心数据结构与内存布局

- **`DebugViewId`（`#[repr(transparent)] pub struct DebugViewId(pub u32)`）与 `DebugViewRegistry`**。内置常量 `LIT=0`、`CLUSTERS=1`、`CLOD=2`、`VOXELS=3`、`VIS_BUFFER=4`、`NORMALS=5`、`ROUGHNESS=6`、`MOTION_VECTORS=7` 与着色器 `DebugViewPush.mode` 一一对应。任意 `render-*` 特性包或插件可通过 `debug_view_registry().register(...)` 注册自定义可视化视图，自动分配 `>= 8` ID。Studio 面板与 `--debug-view` CLI 共用注册表中的名称、别名、标签与图例，特性包负责实际绘制。名称和别名忽略 ASCII 大小写且优先保留首次注册。以已有别名注册时返回原 ID，重名别名不会遮蔽已有视图。
- **`MemoryClass`（`#[repr(u8)]`，14 类）**：`Scene(0)`、`Geometry(1)`、`GeometryPool(2)`、`Texture(3)`、`TexturePool(4)`、`Shadow(5)`、`Visibility(6)`、`Frame(7)`、`Target(8)`、`Transient(9)`、`RayTracing(10)`、`Compute(11)`、`Upload(12)`、`Readback(13)`。`GpuMemoryStats` 内嵌定长 `[MemoryUsage; 14]`（528 B `Copy` 值类型，零堆分配）。
- **开放命令信封 `UiCommand`** 包含 `name: &'static str`、`project: Option<ProjectSessionId>` 和 `payload: Box<dyn Any + Send + Sync>`。插件或场景通过 `(*payload).type_id()` 分派自定义命令，`cmd.downcast::<MyCmd>()` 匹配失败时保留项目代次，允许继续链式匹配。`FrameTimelineHistory` 直接内嵌 `pub rdg: RdgTelemetrySummary`，`MemoryUsage::remove` 采用饱和减法防止无符号下溢。
- **开放遥测分段 `TelemetrySections`**：`HashMap<TypeId, Arc<dyn Any + Send + Sync>>`，允许任意子系统向 `TelemetrySnapshot` 注入自定义只读面板数据并由自定义 `StudioPanel` 读取。
- **双向无锁桥 `create_ui_bridge`**：
  - UI $\to$ GT 只用无界 `Sender<UiCommand>`。主视口原生输入由 [engine-input](engine-input.md) 单独传输。场景命令支持工程加载、新建、保存、资产引用管理、搜索根目录挂载及预览请求。`AddAssetReference { path, copy_into_project }` 只登记资产，不在场景中新增实例。预览的旋转、平移和缩放仅作用于预览相机。
  - GT $\to$ UI：`TripleWriter<TelemetrySnapshot>` $\leftrightarrow$ `TripleReader<TelemetrySnapshot>` + `TripleWriter<Option<Arc<AssetPreviewFrame>>>` $\leftrightarrow$ `TripleReader<Option<Arc<AssetPreviewFrame>>>`（Wait-Free 单字节原子交换）。

---

## 4. 关键接口契约

### 4.1 命令与快照的生命周期

- `UiBridge::is_connected` 通过 `Weak<()>` 观察游戏线程持有的 `EngineBridgeEnd` 生命周期，初始化阶段尚未发布首帧也能识别断开。两条三缓冲通道各自只保留最新已发布状态。必须有序执行的操作走 `cmd_tx` 和 `cmd_rx`。 在 Studio 里，游戏循环借用引擎端，释放运行时与 Vulkan 交换链后才断开。收到主窗关闭请求先发 `Shutdown`，窗口在桥断开后销毁。
- `SceneProjectSnapshot.session: ProjectSessionId` 标识一次场景与资产注册表的生命周期。项目命令由该快照的 `session.load_scene_folder(path)`、`session.add_asset_reference(path, copy_into_project)` 等方法创建，宿主使用 `UiCommand::project_session()` 拒绝过期命令。`revision` 随目录或状态更新而变化。若 `pending_switch` 带有目标路径，`commands::ResolveSceneSwitch { revision, choice }` 仅对同一代次、同一版本的请求生效，`choice` 取 `SwitchChoice` 的 `Save`、`Discard` 或 `Cancel`。
- `commands::SetPanel(Option<&'static str>)` 订阅一个检视器。默认 `None` 只留下视口和控制台。`chunks`、`controls`、`environment`、`gpu`、`timeline` 分别按需填充区块与选中详情、控制状态、环境参数、GPU 剖析和帧耗时与甘特图。`SceneProjectSnapshot` 持续由 `Arc` 共享，保证浮动预览在工程切换后能识别旧版本。区块摘要使用 `Arc<[ChunkSummaryItem]>`，未刷新时多个快照共用数组。
- `commands::SetHud` 包含 `visible`、`stats`、`crosshair`、`ecs` 和 `streaming` 五个 `Option<bool>`。每个 `None` 保留原值。`ToggleTour`、`TogglePause`、`Step` 和 `TestRumble` 由交互宿主接收。试振结果由 `controller_reply: Option<(u64, &'static str)>` 携带序号，避免同一条回复每帧重复输出。
- 即使未打开检视器，`TelemetrySnapshot` 仍提供 `total_entities`、`active_agents`、`total_agents`、三态区块计数、`pending_reads`、`pending_bytes`、`ready_bytes` 和 `deferred_transitions`。控制台的 `ecs.stats` 和 `stream.stats` 读取最近快照，无须遍历世界。渲染器内的 HUD 从本帧仿真结果取数，不依赖 GUI 或桥接通道。

### 4.2 GPU 与显存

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
\bar{t}, & N \ge 8
\end{cases}, \qquad
t_{\text{hitch}} = \max(20.0\text{ ms},\; 2.0 \cdot t_{\text{base}})
$$

当 `sample.frame_ms > t_hitch` 时标记 `hitch = true` 并累加 `hitch_count`。`hitch_threshold_ms` 保留判定本帧时使用的阈值，防止尖峰抬高用于解释自身的基线。推入后，P99 和基准报告的 P95 同样采用最近秩法。`select_nth_unstable_by` 直接选取从零开始的升序下标 $\lceil 99N / 100 \rceil - 1$，无需完整排序。窗口恰好有 100 帧时，P99 对应第 99 小的样本，单个最慢帧不影响该值。
