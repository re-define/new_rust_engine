# `engine-telemetry` — 控制台命令、只读快照与诊断采样

- **所属层级**　Layer 0
- **Crate 路径**　[`crates/engine-telemetry`](../../crates/engine-telemetry/Cargo.toml)
- **实现入口**　[bridge.rs](../../crates/engine-telemetry/src/bridge.rs) · [timeline.rs](../../crates/engine-telemetry/src/timeline.rs) · [memory.rs](../../crates/engine-telemetry/src/memory.rs)

## 职责与边界

这个包定义 UI 与引擎共享的值和命令。设备句柄、世界可变借用和 GPUI 控件都留在各自宿主。仿真可单独使用目录功能，避免引入交互桥。

## 数据流与生命周期

用户操作通过类型化命令送达拥有者。运行时把检查结果写入新快照，工作台只读取已发布的完整版本。切换项目时用会话代次拒绝过期资产引用。

`commands::Audio` 描述操作意图，不携带文件名或设备句柄。`console_reply` 为手柄和音频共用的最近回复，同一份遥测只保留最新回复，UI 按序号去重。 详见[音频手册](engine-audio.md)。

`TelemetrySnapshot` 将已解码远景代理的数量、几何容量、待取请求、累计逐出数和超预算字节独立发布给 `stream.stats`。未安装烘焙目录时这组计数为零。区块队列、显存与 CPU 几何分别计量。`FastGeoSlotStats` 记录平铺和装配体列的逻辑槽分布，单位是行，不含静态簇与显存。

### 内存布局与所有权

- **`DebugViewId`（`#[repr(transparent)] pub struct DebugViewId(pub u32)`）与 `DebugViewRegistry`**　内置常量 `LIT=0`、`CLUSTERS=1`、`CLOD=2`、`VOXELS=3`、`VIS_BUFFER=4`、`NORMALS=5`、`ROUGHNESS=6`、`MOTION_VECTORS=7` 与着色器 `DebugViewPush.mode` 一一对应。特性包或插件通过 `debug_view_registry().register(...)` 动态分配 `>= 8` 的 ID。Studio 面板与 `--debug-view` CLI 共用注册表中的名称、别名、标签与图例。名称与别名忽略 ASCII 大小写并优先保留首次注册，重复别名返回原 ID 且不遮蔽已有视图。
- **`MemoryClass`（`#[repr(u8)]`，14 类）**　`Scene(0)`、`Geometry(1)`、`GeometryPool(2)`、`Texture(3)`、`TexturePool(4)`、`Shadow(5)`、`Visibility(6)`、`Frame(7)`、`Target(8)`、`Transient(9)`、`RayTracing(10)`、`Compute(11)`、`Upload(12)`、`Readback(13)`。`GpuMemoryStats` 内嵌定长 `[MemoryUsage; 14]`（`Copy` 值类型，无堆分配），`MemoryUsage::remove` 使用饱和减法防下溢。
- **开放命令与遥测扩展**
  - `UiCommand` 封装 `name: &'static str`、`project: Option<ProjectSessionId>` 与 `payload: Box<dyn Any + Send + Sync>`；`cmd.downcast::<MyCmd>()` 匹配失败时保留项目代次供继续链式匹配。
  - `TelemetrySections` 以 `HashMap<TypeId, Arc<dyn Any + Send + Sync>>`（支持零拷贝 `insert_arc`）向 `TelemetrySnapshot` 注入自定义只读面板数据。
  - `FrameTimelineHistory` 内嵌 `pub rdg: RdgTelemetrySummary`。
- **双向无锁桥 `create_ui_bridge`**　UI $\to$ GT 为无界 `Sender<UiCommand>`（主视口原生输入由[engine-input](engine-input.md)独立传输）。GT $\to$ UI 为两条无等待三缓冲通道（`TelemetrySnapshot` 与 `Option<Arc<AssetPreviewFrame>>`）。

### 关键接口契约

#### 命令、会话代次与快照订阅

- **连接态与关闭顺序**　`UiBridge::is_connected` 通过 `Weak<()>` 观测游戏线程持有的 `EngineBridgeEnd` 生命周期（首帧发布前即可识别断开）。三缓冲仅保留最新已发布状态，需保序的操作走 `cmd_tx` / `cmd_rx`（Studio 关窗同步约定见[接口契约](../contracts-and-interfaces.md)）。
- **工程会话隔离**　`SceneProjectSnapshot.session: ProjectSessionId` 标识一次场景与资产注册表生命周期。工程加载、资产引用管理与目录切换命令由 `session.*` 构造，宿主按 `UiCommand::project_session()` 拒绝过期命令。`AddAssetReference { path, copy_into_project }` 只登记资产不新增场景实例，预览相机操作只作用于预览窗口。`pending_switch` 存在时，`commands::ResolveSceneSwitch { revision, choice }` 仅对同代次同版本生效（`SwitchChoice::{Save, Discard, Cancel}`）。
- **按需面板订阅与常驻摘要**　`commands::SetPanel(Option<&'static str>)` 默认 `None`（仅保留视口与控制台），`chunks`、`controls`、`environment`、`gpu`、`timeline` 按需填充对应数据。`SceneProjectSnapshot` 与区块摘要 `Arc<[ChunkSummaryItem]>` 跨快照共享 `Arc`。未订阅检视器时，`TelemetrySnapshot` 仍维护 `total_entities`、休眠总数、本帧存档与恢复数量、扫描时保留的动态行数、`active_agents`、`total_agents`、三态区块计数、`pending_reads`、`pending_bytes`、`ready_bytes` 与 `deferred_transitions` 供控制台查询（渲染器 HUD 直接读取当帧仿真结果，不依赖桥接通道）。
- **HUD 与手柄命令**　`commands::SetHud` 的五个 `Option<bool>`（`visible`、`stats`、`crosshair`、`ecs`、`streaming`）独立生效，`None` 保留原值。试振反馈 `console_reply: Option<(u64, Arc<str>)>` 带序号防重复输出。

#### GPU 与显存

1. **队列局部时钟契约（`GpuPass` / `GpuBatch`）**　`start_ms` 仅相对于本帧当前硬件队列的首个时间戳起点，不同队列时钟相互独立。批次内任一 Pass 时间戳未就绪（`None`）时，`GpuBatch::duration_ms()` 整体返回 `None`，不以 `0.0` 污染分位数统计。
2. **分配与回收**　[Vulkan 分配器](../../crates/engine-rhi-vulkan/src/memory.rs) 通过 `charge` 和 `release` 更新总账与分类账。累计分配字节数和次数包含已释放的资源，达到 `u64::MAX` 后保持饱和，后续分配和释放仍更新在用量与峰值。瞬态内存节省比例按节省量除以物理量与节省量之和计算，分母以 `u128` 相加，总量为零时显示 0%。
3. **显存压力（`MemoryPressure`）**　仅供遥测告警与报表展示，不反向影响流送决策、队列容量或渲染画质。

### 计算方法与适用条件

#### 双量表整数交叉乘法迟滞显存压力状态机（`MemoryPressure::next`）

同时独立评估两个可能重叠的物理量表（不相加）：
- 量表 1（驱动预算或物理堆）：若 `driver_budget_bytes > 0` 取 $(U_1, L_1) = (\text{driver\_usage}, \text{driver\_budget})$，否则取 $(\text{live\_local}, \text{heap\_bytes})$；
- 量表 2（引擎可选软上限）：$(U_2, L_2) = (\text{live\_local}, \text{target})$。

采用 `u128` 整数交叉乘法判定是否达到百分比阈值 $P\%$（无 `u64` 溢出与浮点舍入）：

$$
\text{at\_least}(P) \iff \exists i \in \{1, 2\}:\; L_i > 0 \;\land\; 100 \cdot U_i \ge P \cdot L_i
$$

带迟滞环的状态转移规则：
- **`Critical`**　当前已处 `Critical` 时维持阈值为 **$92\%$**，从低态进入阈值为 **$97\%$**。
- **`High`**（未达 `Critical` 时）：从 `Normal` 进入阈值为 **$90\%$**，当前已处 `High` 或从 `Critical` 回落时维持阈值为 **$85\%$**（降至 $<85\%$ 才恢复 `Normal`）。
- **`Normal`**　其余情况。

#### 120 帧滚动动态基线卡顿（Hitch）检测

当 [UI 桥已连接或 HUD 可见](../../crates/engine-runtime/src/runtime.rs) 时，[运行时](../../crates/engine-runtime/src/studio.rs) 每帧记录墙钟耗时，暂停仿真时也更新。订阅时间轴时，[快照提取](../../crates/engine-runtime/src/runtime/inspection.rs) 才把有界历史与当帧 RDG 甘特图一起发布给[时间轴面板](../../crates/engine-ui/src/studio/timeline.rs)。

`FrameTimelineHistory` 维护最近 $N \le 120$ 帧样本，推入新帧前根据当前滑动均值 $\bar{t}$ 计算自适应卡顿门限。

$$
t_{\text{base}} = \begin{cases}
16.67\text{ ms}, & N < 8 \\
\bar{t}, & N \ge 8
\end{cases}, \qquad
t_{\text{hitch}} = \max(20.0\text{ ms},\; 2.0 \cdot t_{\text{base}})
$$

当 `sample.frame_ms > t_hitch` 时标记 `hitch = true` 并累加 `hitch_count`。`hitch_threshold_ms` 保留判定本帧时使用的阈值，防止尖峰抬高用于解释自身的基线。

推入后，最近秩 P99 等于升序第 $\lceil 99N / 100 \rceil$ 个样本。窗口不足 100 帧时取最大值，100–120 帧时取第二大值，重复峰值分别计数。计算均值时按时间顺序扫描一次，同时保留这两个值。若将容量扩展到 200 帧或更多，须同步修改秩选择算法，编译期断言会提示此限制。

## 修改与扩展

新增可选诊断块优先用 `TelemetrySections`，明确订阅条件、采样周期与过期值处理。新增命令需同时覆盖构造、运行时分发、失败回报和 UI 展示。

### 源码布局

| 源码文件 | 核心公开类型 | 职责说明 |
| :--- | :--- | :--- |
| [`src/lib.rs`](../../crates/engine-telemetry/src/lib.rs) | `DebugViewId`、`DebugViewDesc`、`DebugViewRegistry`、`debug_view_registry()`、`mib()` | 开放调试视图注册表、CLI 解析、图例、快捷键循环与 MiB 换算 |
| [`src/gpu.rs`](../../crates/engine-telemetry/src/gpu.rs) | `GpuQueue`、`GpuPassKind`、`GpuPass`、`GpuBatch`、`GpuProfileMode`、`GpuFrame` | Graphics / AsyncCompute / Transfer 三队列剖析记录与 `Isolated` / `Overlap` 计时模式 |
| [`src/memory.rs`](../../crates/engine-telemetry/src/memory.rs) | `MemoryClass`、`MemoryUsage`、`GpuMemoryStats`、`DeviceMemoryBudget`、`DeletionStats`、`MemoryPressure`、`RenderMemoryStats` | 14 类显存实时/峰值账本与整数迟滞压力评估 |
| [`src/preview.rs`](../../crates/engine-telemetry/src/preview.rs) | `AssetPreviewMode`、`PreviewLightPreset`、`TextureChannelMode`、`MaterialShapeMode` | 无特性依赖的资产预览模式单源枚举（由 `engine-assets` 与 `engine-ui` 共用） |
| [`src/assets.rs`](../../crates/engine-telemetry/src/assets.rs) | `AssetOriginKind`、`AssetCategory`、`SceneProjectEntry`、`SceneAssetSummary`、`SceneProjectSnapshot`、`SelectedEntityAssets`、`AssetPreviewRequest`、`AssetPreviewFrame` | `catalog` 特性：工程目录、资产来源清单与预览子窗口 DTO |
| [`src/bridge.rs`](../../crates/engine-telemetry/src/bridge.rs) | `UiCommand`、`commands::*`、`TelemetrySections`、`TelemetrySnapshot`、`UiBridge`、`EngineBridgeEnd`、`create_ui_bridge` | `bridge` 特性：开放命令通道、三缓冲遥测快照与预览帧三缓冲通道 |
| [`src/timeline.rs`](../../crates/engine-telemetry/src/timeline.rs) | `FrameTimingSample`、`RdgGanttEntry`、`RdgTelemetrySummary`、`FrameTimelineHistory` | `bridge` 特性：120 帧滚动时间轴、卡顿检测与 RDG 甘特图摘要 |

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-telemetry --features bridge`。单测逐帧对照完整排序得到的 P99，覆盖 99 到 100 帧的切换、重复尖峰与旧帧逐出，同时验证累计流量饱和后的在用量和大字节数下的瞬态节省比例。

反馈丢失先核对命令是否被处理、快照是否发布、接收端是否已见过该序号。检查延迟统计时分清瞬时值和滚动窗口，避免在快照路径复制整个资产库。
