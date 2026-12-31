# 跨模块接口与失效规则

改接口时先确定唯一写入者，再从调用端追踪返回值何时失效。下表给出最常见的交接，后文细化每种协议的类型与约束。具体字节布局见[数据结构与 ABI](data-structures-and-abi.md)。

| 交接 | 发布与读取 | 取消、重试与退役 |
| --- | --- | --- |
| 区块 → ECS | 分帧构建独占预留实体与列页。`publish` 同步登记位置和刻度 | 需求消失、存档变化或重载使隐藏构建作废，回收所有预留项 |
| 变换 → 迁移 | 脏槽按索引去重，外部请求需匹配实体代次、来源和最新目标姿态 | 过期请求丢弃。满池时先验证运行时迁移环或通向空行的路径。无解则保留未完成项，重试不重复首次晋升 |
| 存档 → 空间层 | 构建前校验运行时描述和修改记录。分帧持有弱引用与行号，恢复时重新确认区块存档身份 | 无效记录拒绝发布。变更或删除同区块存档会撤回旧构建，其他区块不受影响 |
| 仿真 → 音频 | `AudioTimeline` 按绝对游戏秒派发，`MessageCursor<AudioEvent>` 不消耗其他读者的数据 | 取消票据限本次场景。消息过期先停遗留声部，热切重建输出 |
| 仿真 → 渲染 | 提取后的快照只读，扩展按注册顺序组合 | 资源随完成回执归还，旧视口反馈不得更新新历史 |
| 工作台 → 宿主 | 命令表达操作意图，宿主验证当前场景。`console_reply` 用序号去重 | 预览或资产回执先核对项目代次。状态快照仅保留最近一次控制台回复 |

变更共享类型时，核对默认值、容量、空结果、重复注册、取消和错误路径。新增能力的注册点见本页扩展表。具体模块入口见[文档索引](README.md)。

## 独立应用与场景如何交接

| 交接 | 写入者 | 约束与失效 |
| --- | --- | --- |
| 注册逻辑 | [GameProject](../crates/engine-sim/src/game.rs) | 项目库在新的注册表中绑定构建器。`logic` 选择编译时实现，`entry` 选择场景，重复注册、缺动作或目标不匹配均拒绝 |
| 角色动作 | `PlayerInput.actions` → [Mover](modules/engine-mover.md#项目移动策略) | 项目指定 0–31 槽位。按下边缘合并到下一个准入固定步，按住状态取当前帧。收到 `GameInput.reset` 时，项目负责清理下游未消费输入 |
| 移动决策 | [MovementPolicy](../crates/engine-mover/src/mover/policy.rs) → 胶囊 → UAF | 每个角色至多一份。每步只调用一次 `plan`，余时重算只调用只读 `velocity`。事件、落点和姿态由碰撞结果确定。检查点包含策略快照，换策略清旧输入，传送重置状态 |
| 项目动作 | [Player](../crates/engine-player/src/session.rs) → `GameInput` | 每帧交换一次。保留按住状态、模拟轴和短按边缘。拖动按逻辑像素，滚轮按格。`Reset` 清轴、按键和旧边缘。回放只发输入事件，不能直接写实体 |
| 玩法状态 | 调度系统 → `GameFlow` | 暂停影响下一帧计划，暂停期间仍处理输入和流送。`camera_cut` 在本帧提取前消费一次，时钟、快照与回复使用同一历史代次。退出在提交本帧后生效 |
| 区块行为 | 构建器 → 区块提交 → 系统 | 自定义玩法组件须随新行恢复，卸载后不得保留旧平台 ID。当玩家跨区时，更新物理位置和空间行，不替换玩家身份 |
| 发布与检查 | [包发布器](../crates/engine-player/src/package.rs) → 安装目录 | 暂存区烘焙和校验全部成功才发布。包内归档优先且只读，用户缓存可选。哈希覆盖程序与数据，不包含索引自身。格式见[版本表](data-structures-and-abi.md) |

[开发与发布手册](game-projects.md)维护构建命令和输入例子。独立窗口只接收游戏动作，在本 HWND 上解除输入法关联。项目绑定骨架、动作库和播放范围，Mover 持有世界位姿，UAF 写局部姿态和蒙皮矩阵。[Skyway](modules/game-skyway.md#动画从输入到画面) 的体力、跳跃及攀爬轨道、骨骼观测与验收阈值归项目持有。[游戏验收](game-validation.md)区分自动回放、真实键鼠和实体手柄。

## 1. ECS 组件、关系、钩子与多消费者消息契约（`engine-world`）

### 1.1 组件元数据与传递依赖（`ComponentRegistry`）
- **存储策略（`StoragePolicy`）**：
  - `StoragePolicy::Table`（默认）：存入 32 KiB `Archetype` 连续列页，优先批量遍历局部性；
  - `StoragePolicy::Sparse`：存入二级 256 槽分页 `SparseSet<T>`，高频动态增删无原型搬移，避免高实体索引稀疏空洞分配。清空一个叶的最后一项即回收该叶。
  - `query_activated_batches<T>` 只覆盖稠密表页，通用调用方用 `query_activated<T>`。外部迁移请求在提交时重验代次与最新姿态，空间不足允许部分完成并保留未完成实体，详见[跨区迁移](modules/engine-world.md)。
- **争用追踪、行级过滤与对称查询**：每个 32 KiB 页维护 256-bit + 原子活跃计数的 `PageContentionMask`（超过 64 个系统无槽位别名）；`QueryBuilder::{with, without, changed, added}`、`World::column_reader` 以及 `World::{select_mut, select_pair_mut, select_pair_with_mut}` 对 `Table` 与 `Sparse` 透明对称；`Commands` 基于 16 B 对齐线性字节带（`TapeChunk([MaybeUninit<u8>; 16])`）实现标准对齐命令零 `Box` 分配与跨帧容量复用。
- **传递 `requires`**：注册 `meta.require::<R>(Default::default)` 后，插入源组件时经带环路保护的 DFS 自动补齐缺失依赖组件（不覆盖实体上已存在的实例）。

### 1.2 只读延迟生命周期钩子（`HookQueue`）
- 四类钩子（`OnAdd` / `OnInsert` / `OnReplace` / `OnRemove`）统一签名：
  ```rust
  Fn(&World, HookContext, &mut HookQueue) + Send + Sync + 'static
  ```
- 钩子只读取 `&World`，派生结构操作入 `HookQueue`。最外层结构作用域退出后先按 FIFO 排空钩子，再按 FIFO 排空观察者，直至双方均无待办。每轮冻结队列长度，允许单批退役超过 65,536 条边；超过 65,536 轮仍有派生任务时显式报错以阻断死循环。内置关系操作与外部回调共享原顺序，外部回调可观察到逐条解除的反向边。8,192 项仅约束排空后保留的容量。

### 1.3 泛型双向关系与多消费者消息总线
- **`Relationship` / `RelationshipTarget`**：通过自动注册 `OnReplace / OnInsert / OnRemove` 钩子维护双向一致性，支持 `CASCADE_DESPAWN`（父销毁级联销毁子树）与 `ACYCLIC`（4,096 跳祖先环路拒绝）；跨 Crate 类型经 `register_foreign_relationship` 接入同一机制。
- `Children`、`BoneSocketChildren`、`SkinChildren` 经 `RelationshipTarget::sources()` 提供实体切片；第 33 项起启用带代次实体 ID 查表，降至 16 项释放索引，交换删除后同步修复末项槽号。层级兄弟遍历顺序由 `SceneGraph` 维护。
- **多消费者非破坏性消息总线（`MessageCursor<M>`）**：结构变更经 `StructuralEventBus` 汇聚并派生领域事件推入 `MessageBus`；各独立消费方各自持有轻量 `MessageCursor<M>` 推进 `next_seq`，互不抢占，可通过 `world.messages_missed(&cursor)` 检测双 Epoch 溢出以触发保守全量对齐。

### 1.4 驻留、共享名单与资产生命周期
- [动态实体](modules/engine-world.md)在有效驻留期间保持代际句柄。远离后，自动快照由当前位置索引，原始槽去重。成功重建后消费记录并分发新句柄的驻留事件。长期外部所有者通过 `KeepResident` 保留对象，组件以稳定版本名注册。落盘与安装分别使用 `snapshot_persistence` 和返回 `Result` 的 `load_persistence`。
- `Layer::Runtime` 使用独立槽号 4，晋升实体保留原始坐标与槽号。卸载前先收集移除钩子，结构变更完成后再分派。`World::query_activated` 过滤驻留页，`query_domain` 过滤仿真域，二者语义独立。
- `FastGeoDelta` 仅传 `(coord, page_tag)` 和挂卸类型。读者从 `World::fast_geo_page` 解析最终状态，漏消息后核对全部驻留页。物理句柄由绑定器分配，不允许从坐标、序号或旧区块文件推导。查询树与解算器消费同一份先删除再创建的差量。
- `ChunkBlueprint::write_binary` 返回 `CellFileInfo`（布局与预算计费见[数据结构与 ABI](data-structures-and-abi.md)），随场景清单传入 `World::register_chunk_file`。`IoTicket::wait` 允许同步刷新接管已提交异步请求，解码错误沿调用栈传播。
- `IoTicket<(CellRows, u64)>` 携带已解码区块的实际逻辑载荷字节，已就绪项在提交或撤销前持续占用队列预算。空间计数涵盖动态独占区块，未加载蓝图数取自 `StreamIndex`；滞留期未结束时静止视角仍推进滞留计时。
- `AgentRoster::ids` 按稳定注册顺序只读共享，仅在结构调整时替换。`ScenePackage::link_asset` 只建立引用，`unlink_asset` 保护已被场景实例使用的资产。
- FastGeo 的平铺与装配体列按完整代次句柄访问。同批相邻两行的槽号允许不连续。页退役后回收逻辑槽，已提交帧仍持有独立的不可变列。常规簇的静态页号与上述槽位独立。
- `World::install_representations` 校验当前静态目录页数。选择参数热切后，重新同步 CPU 冷热位并清除旧需求标记。同目录沿用 GPU 增量反馈，换目录时不继承。索引内的帧序号不能跨安装复用，失败时保留原索引。
- `static.rpack` 的聚合网格由 [归档缓存](modules/engine-world.md)按不同网格 ID 计费。场景、预热、可逆交接、在途帧分别持有 [网格租约](modules/engine-assets.md)。释放一个场景不能删掉另一个场景仍持有的网格或后来的热替换。CPU 代理的安装和逐出只改冷热位，GPU 页驻留与时间线退役分别处理。
- `AssetRegistry::mesh_snapshot` 在同锁下读取版本与网格，`release_mesh_cpu_geometry` 校验预期实例，仅允许回收可从匹配磁盘归档重建的静态几何。
- 离线贴图经 `TextureBake` 传递 `Arc<TextureAsset>`、编码布局与归档键；场景内按句柄与用途去重，跨场景按 128 位归档内容键去重。

---

## 2. 物理、运动学与动画三方解耦契约

`engine-physics`、`engine-mover` 与 `engine-uaf` 无循环编译依赖，仅通过三条窄契约协同：

1. **同步只读空间查询契约（`PhysicsSceneQuery`）**：
   - 项目在移动作业前调用 `MoverComponent::teleport`，或由行为返回 `AgentMotion::teleport`。同一次提交只发布最终脚底坐标。[移动作业](../crates/engine-sim/src/sim_runtime/movement/job.rs)负责消费，暂停不积步，物理未激活时只同步世界及显示。相机是否切镜由项目定义。
   - `QueryView<'a>` 受 `&'a QueryWorld` 共享借用保护，编译期阻断查询期写操作；内部静/动分离双 `Qbvh`（静态原点 4 km 阈值、动态原点三维 128 m 量化）无锁供多 Worker 并发执行 `Mover` 扫掠。
   - `SubstepQuery::new(&view, substep_idx)` 将当前固定子步序号注入 `QueryFilter`，自动对多子步运动学平台轨迹与高速动态刚体速度外推包络求交，并经 `support_delta` / `support_delta_at` 返回支撑面单步刚体位移与偏航增量，驱动 `MoverComponent::apply_support_carry` 实现移动/旋转平台无滑移跟随。
2. **只读几何翻越选择契约（`engine_core::motion::TraversalMotion`）**：
   - `Mover` 完成四阶段障碍探测产出 `TraversalProbe`，调用 `motion.choose(&probe, &mut |path| mover.admissible(path))`；UAF 仅按姿态代价排序候选并采样扭曲根轨迹，碰撞准入裁决权完全归 `Mover`。
3. **固定步根运动双阶段握手与成对原子回滚（`MotionProgram`、`engine_mover::StepGraph`、`MoverUafCheckpoint`）**：
   - 简单覆盖动作走无状态 `MotionProgram`（游标与 `SimBlackboard` / `TrajectoryHistory` / `MovementModifier` 由 `MoverCheckpoint` 托管支持回滚）。
   - 有状态 UAF 求值图走 `StepGraph`：扫掠前 `propose(GraphStep) -> Option<GraphMove>` 提议根运动并经全 3D `mesh_root_rot` 共轭（$R_{\text{world}} R_{\text{mount}} R_{\text{world}}^{-1}\Delta$）转换至世界空间；扫掠与地面吸附（及步内 `RemainingMs` 退还）裁决后每个固定子步精确调用一次 `resolve(ResolvedStep)`，逆变换回传真实接受位移 `accepted`、着地事件与 `TrajectoryPrediction`，驱动 UAF 推进双端点姿态（展示端按 `display_alpha()` 最短弧 `nlerp` 插值）与 `PoseHistory`。双向动力交互经 `MoverComponent::drain_reactions()` 汇入 `PhysicsInputBuffer::impulses`，跨模块预测回滚统一使用原子校验的 `MoverUafCheckpoint`。

---

## 3. RHI、RDG、渲染特性与运行时契约

### 3.1 窄编码器、后端无关设备抽象与帧提交包（`engine-rhi`）
- `PushConstants::from_pod` 在编译期限制载荷至 128 B 栈内联零堆分配。批内每个声明的 Split 事件槽须设置一次并至少等待一次，提交前校验配对。
- `engine-rhi` 定义 `RhiDevice`、`RhiBuffer`、`RhiImage` 与无头审计桩 `MockResourceAudit`；生产端由 `engine_rhi_vulkan::VulkanRhiDevice` 实现并托管于 `RenderDeviceShared::rhi`，供 `GpuSceneCache` 统一路由资源创建、Bindless 注册与即时提交。`engine-render-core` 的 `resources.rs`、`signals.rs`、`blackboard.rs`、`reconstruction.rs` 不导入 Vulkan 后端。
- 绑定申请使用 [`RhiImageBinding`](../crates/engine-rhi/src/device.rs) 和 `register_images`。整批视图共享一次容量判断，失败不占用任何新槽。注册方只在成功后发布编号，撤销或热切换时按最后使用值退役。已预留和已完成的区别见 [RHI 后端](modules/engine-rhi-vulkan.md)。
- 上层渲染模块经 `RenderEncoder`（光栅次级录制）与 `ImmediateEncoder`（计算/传输录制）发令；`DeviceCapabilities::r11g11b10_storage` 向上层声明 `B10G11R11_UFLOAT` 存储图像支持。
- [全局描述符约定](modules/engine-gpu-abi.md)供着色器构建器和 Vulkan 后端共同读取。构建检查编译产物实际使用的绑定和推送跨度，调用方用 `assert_push_abi!` 对照 Rust 结构及各变体的 `<SYM>_PUSH_BYTES`。命令抽象层维持独立，后端编译时核对双方推送容量。
- `RhiFramePacket::prepare_submission()` 入队前校验因果不变量（前向批次等待、传递规约去重、外部内核回退合法性、32 槽 Split-Event 配对、帧尾 `AsyncCompute/Transfer` 汇合至最末 `Graphics` 批次）。`parallel_record_compute_batches` 折叠连续 Compute/Transfer 为 `ParallelSecondary` 前，逐 Pass 调用 `ResourceAuditFrame::audit_pass(queue, pass)`。
- **多视口同帧提交槽位**：`RenderFrame::frame_slot` 与 `RhiExecutor` 按单调提交计数 `submission_seq % MAX_FRAMES_IN_FLIGHT`（`total_submitted % MAX_FRAMES_IN_FLIGHT`）轮转并等待对应时间线，禁止用 `frame_id % MAX_FRAMES_IN_FLIGHT` 推导槽位。
- [视口计算缓冲](../crates/engine-render-core/src/context/buffers.rs)首次分配或更换后，本次录制若在入队前失败，宿主调用 `GpuSceneCache::discard_unsubmitted_view` 重置该视口历史。失败帧首次使用的分配不能充当上一帧数据，同尺寸重试保留分配并重新初始化。RHI 接收包后禁止撤销。
- 提交、排空与交换链移交同时等待对应回执与 RHI 线程退出通知：回执已交付时优先消费，线程异常退出时上报首个保存错误，工作队列中残留发送端不阻塞等待方，且退出通知不改变 GPU 时间线。

### 3.2 `RenderSystem`、`BlackboardSlot`、`WorldExtractor` 与 `RayScene`
- 帧间资源由对应视口持有，帧内绑定经 `BlackboardSlot` 声明生产者与消费者。`MaterialPassRegistry` 允许在 GPU 间接调度表的已有槽位中替换执行器，扩容须同步更新 ABI 与分桶着色器。
- `RvtBake` 须早于软件三角形与硬件植被光栅；`VsmClearMask` 发布 `VsmContext` 后依次标记、分配和遍历；几何、光影、后处理与降噪阶段须显式声明通过 BDA 读取的缓冲区。

所有 `render-*` 特性包通过实现 `RenderSystem` 并声明 `prod::*` 产品令牌接入 `RenderSystemGraph`：

```rust
pub trait RenderSystem: Send + Sync {
    fn name(&self) -> &'static str { std::any::type_name::<Self>() }
    fn request_resources(&self, _requests: &mut RenderRequests) {}
    fn is_enabled(&self, _ctx: &RenderContext) -> bool { true }
    fn record(
        &self,
        ctx: &RenderContext,
        rdg: &mut GpuSystemGraph,
        blackboard: &mut RenderBlackboard,
    ) -> anyhow::Result<()>;
}
```

- **强类型黑板槽位与写审计（`BlackboardSlot`）**：特性私有中间图与全部 9 项跨特性信号（`CameraLightGrid`、`DiffuseExitance`、`SkySpecular`、`FilteredShadow`、`DiffuseSignal`、`SpecularSignal`、`LightingCacheFrame`、`DirectionalCache`、`ScreenProbeSeeds`）均经 `engine_render_api::products::BlackboardSlot`（含 `ALLOWED_WRITERS` 白名单）按 `TypeId` 读写，`RenderSystemGraph` 在每个系统前后执行 `begin_system_writes` / `verify_system_writes` 捕获未声明写操作；插件通过 `declare_transient_image` 注册的瞬态图经 `RenderBlackboard::{transient_image, require_transient_image}` 解析。
- **快照提取协议（`WorldExtractor` + `SnapshotExtensions` + `DynamicLightPacket`）**：`engine-sim` 定义 `WorldExtractor` 及默认注册集（`EnvironmentConfigExtractor`、`VfxExtractor`、`RvtExtractor`）与 `ExtractionCache`，每帧按序向 `RenderSnapshot.extensions: SnapshotExtensions` 写入只读帧包（`VfxFramePacket`、`DynamicLightPacket`、`RvtFramePacket`），隔离 `engine-render-core` 与 `engine-world`/`engine-vfx`。
- **零耦合需求协商（`DemandSet`）**：消费者在 `request_resources` 中调用 `requests.request::<DemandToken>()`（栈内联 16 槽 `[TypeId; 16]` + 溢出 `Vec<TypeId>`），生产者与 `RayScene` 经只读 `ctx.has_demand::<DemandToken>()` 按需激活。
- **管线与持久状态分层**：`GpuSceneCache` 字段按生命周期划分为 `shared` / `world` / `slots` / `viewport` 四层。特性包经 `shared.features.get_or_init(...)` 懒加载设备共享管线与缓冲，视口隔离状态（如 `ExposureState`）存于 `viewport.features`；按名共享持久 Compute Buffer 须经强类型 `BufferKey<T>`（断言 `TypeId` 一致，支持尺寸/用途重分配与 32 帧 LRU GC）。
- **MegaGeometry 与双级光追回退（`RayScene`）**：
  - `PersistentRayPool` 与 `fetchRayTriangle` 三模协议将静态 `.ndag` 网格（含小网格、体素树与远景 HLOD 代理，`DAG_BLAS_TAG_BIT`）和蒙皮角色/22 m 内风动植被（`DEFORM_BLAS_TAG_BIT`，每角色 1 个 TLAS 实例）统一绑定至驻留 `.ndag` 物理页，并在命中端回写 `markGeomPageUsed` 驱动流式反馈。
  - `PersistentRayPool` 对静态页与动态区分别维护独立槽位预算（容量见[数据结构与 ABI](data-structures-and-abi.md)）。静态同步先按有 BLAS 的活动页预检容量，确认后才退役和复用槽位；溢出时保留上一批常驻映射，可用合法输入重试。
  - 顶层默认启用原地 PTLAS（依赖 `engine-rhi-vulkan/src/rhi_thread/submit.rs` 帧首 `graphics_timeline` 等待确保无数据竞争），并由初始化时的 `RenderOptions::ray_backend`（`--ray-backend auto|khr-tlas|khr`）选择回退路径；运行时变更后端会在上传前返回错误，`ray_wind` 与风场开关支持帧边界热切并恢复被覆盖槽位的原 BLAS。
  - `StandardKhr` 路径经 `KhrBlas::build_static` 构建静态网格；动态网格由 `engine-render-core` 持有只读 `KhrBlasIndices`，按不透明标志创建 `KhrBlasTemplate`，同一模板多姿态经 `KhrBlas::build_dynamic(&template, positions)` 共享索引与临时缓冲并独占顶点/BLAS 存储。每条 Vulkan 命令仅构建一个 BLAS，相邻构建通过加速结构屏障或跨队列信号量排序；仅当前次读取该姿态的 GPU 提交已完成且拓扑、顶点数和不透明标志不变时才允许 `refit(positions)`。
  - 加速结构构建提交至 `GpuCommand::acceleration` 时，在 [RDG](modules/engine-rdg.md) 分别声明 `AccelerationInput`、`AccelerationIndirectInput`、`AccelerationOutput` 与 `AccelerationScratch`；开启资源审计时，共享索引每活跃网格审计一次，模板临时缓冲仅在本帧构建/更新时审计，姿态私有资源按本帧实际使用审计。
  - `GpuCamera.camera_flags` 分开传递反射屏幕预查（`--rays auto` 开启、`--rays hardware` 关闭）与 GI/透射硬件求交，详见[渲染 API 手册](modules/engine-render-api.md)。

### 3.3 纯 CPU `SimRuntime`、全生命周期 `EnginePlugin` 与无头裁剪
- `engine-sim` 承载纯 CPU 仿真与提取运行时 `SimRuntime`（`SimConfig`、`SimStepOptions`、`SimFrameOutcome`、`step_frame`、`step_cpu`、`load_scene`、`ExtractionCache` 与 [世界系统图](../crates/engine-sim/src/graph.rs)分发的 `BuiltinStep`），以及宿主无关的 `SceneHost`（由 `CpuSceneContext`、`SimRuntime`、`EngineRuntime` 共同实现）与 `SceneBuilder<'a>`；场景包仅依赖 `engine-sim` + `engine-render-api`，CPU 构建与 GPU 加载复用同一装配闭包。
- 世界系统图还包含组件调度阶段和场景作业。用 `--system-graphs <dir>` 读取当前项目的 `world.json`，不要用内建步骤的枚举数推断总节点数。
- `EngineRuntime` 组合 `SimRuntime`、`RenderThread`、`Reconstruction` 与 `StudioState`；`EnginePlugin` 覆盖全生命周期：`build_render(&mut RenderSystemGraph)` 经 `EngineConfig::with_plugin` 在 `RenderThread` 校验与瞬态装箱前注入自定义 `RenderSystem` 与 `declare_transient_image`，`build(&mut PluginApp)` 在游戏线程注册 ECS、`WorldExtractor` 与 `UiCommand`。
- `engine-procgen` 定义共享 `TerrainSurface` trait（`engine-sim` 重导出为 `HiGenSurface`），`HiGenCellKey::fast_geo_page_tag()` 采用无碰撞位打包编码；`engine-baker` 的 `OfflineBaker` 跨场景共享 `.ndag` 与 `.vtex` 去重集；`FrameTimelineHistory` 直接内嵌 `pub rdg: RdgTelemetrySummary`。
- `engine-harness` 经 `engine-runtime` 与 `engine-render-api` 执行无头评测、系统图、截图、视频、帧间稳定性与队列检查；`citadel-studio` 的 `ui` 特性统一启用 `engine-ui`、`engine-input/native` 与 `engine-audio/native`，`--no-default-features` 保留输入协议与无头 HUD 合成并剥离 GPUI 与原生设备挂接。`--quality-gate` 与 `BenchmarkOptions::check_queues` 契约见[评测手册](modules/engine-harness.md)。

### 3.4 视口输入、工作台、项目会话与 HUD
- `launch_gpui_studio_with_options` 启动回调接收 `Result<Rc<dyn ViewportSurface>>`，GPUI 开窗与 Win32 视口创建错误均交由宿主处理。游戏线程借用 `StudioChannels` 运行，关停时先排空并销毁交换链，再结束 `EngineBridgeEnd`；主线程收到关闭请求发送 `UiCommand::shutdown()` 并维持消息泵直至桥断开。预览异步开窗须同时校验所有者、会话代次与最后一次选择。
- [`engine-audio`](modules/engine-audio.md) 提供 `AudioTimeline` 和 `AudioEvent`。`ScenePackage` 负责解析及复制引用文件，`SimRuntime` 在推进游戏时钟后只读检查到期时间。有到期事件时才写时间线并发布世界消息。`SceneAudio` 独立读取并向设备提交有界批次，切换和回滚各建新时间线。Kira、CPAL 与 Symphonia 只能作为音频包的可选依赖。
- `engine-input` 负责 Win32 键鼠事件、游戏线程 XInput 采样与双马达震动；宿主提供原生视口句柄与 `Arc<AtomicBool>` 控制台焦点标志。失焦、输入溢出与场景重载清空持续动作；`InputReceiver::drain` 在锁外交付事件。`ButtonLayout::Viewport` 把手柄映射到视口快捷键，`ButtonLayout::Game` 保留手柄按钮供项目独立映射。鼠标拖拽按窗口 DPI 换算。
- `UiCommand` 仅承载工具指令：`SetPanel(Option<&'static str>)` 控制遥测订阅（`None` 无侧栏），`SetHud` 各字段独立生效，`TestRumble` 由宿主执行并回报控制台，查询命令直接读取最近快照，命令行无系统 Shell 调用。
- 场景经 `SceneBuilder::add_extractor` 在 `WorldExtractor::extract` 发布 `engine_sim::HudFrame`，`EngineRuntime` 在其后追加可选诊断，`render-post` 消费同类型 `SnapshotExtensions`。关闭诊断保留自定义图元，无图元时不上传也不合成；合成位于 `DebugViewPass` 后、`FrameOutput` 前。
- `RenderConfig.capture_timeline` 可独立收集瞬态资源名而无需同步回读（工作台订阅时间线时临时开启）；`capture_graph` 同样包含名称并等待当前帧；无订阅时仍保留聚合字节与执行计数。
- `ScenePackage` 仅在加载时恢复声明的 `placements`；资产导入与预览仅操作目录、引用或独立预览相机，不修改场景实例。
- `SceneProjectSnapshot.session` 标识项目会话，`revision` 区分同会话内的目录和状态变更。项目命令与异步文件选择器均绑定发起时的 `ProjectSessionId`；目标就绪后更换代次，重载或失败回滚均拒绝重放旧代次指令，重建前后各重置一次设备输入。当前清单存在未保存改动时，`pending_switch` 暂存目标并仅接受匹配版本的 `ResolveSceneSwitch`（保存后切换 / 放弃后切换 / 取消），保存出错保留旧项目与改动。

### 3.5 着色器时域分类、图资源与流式提交不变量
- 原生 TAA 在 `ImageReconstruction` 读取 GBuffer 执行可选半影调色，关闭 TAA 或使用外部重构时交由 `Tonemap`；外部重构不承诺保留 Alpha，须由输入法线判别天空。
- RDG 调试名称随资源登记保留。`RadianceTrace` 与 `IrradianceTrace` 仅求交，对 `DiffuseExitance` 的读取发生在对应的 `DecodeHits` 阶段；世界缓存与 GI 追踪直接读 `DiffuseExitance`，不得用 `RawDirect` 替代。
- `SkyState::bind_frame` 每帧首次绑定时先登记再命名球谐缓冲，`SkyResources.sky_sh_id` 与 `sky_sh_bda` 指向同一分配；经 `camera.skySh` 间接读取时仍须在 RDG 声明读依赖。仅硬件追踪未命中向世界缓存写入直接天光，GI12 使用纯屏幕缓存补洞时不扣除天光。
- `HdrColor.a` 为时域分类信号（天空 `0`、天空点光源/发光粒子 `0.25`、几何 `1..=2`，天空/几何阈值 `0.5`）。Niagara 仅混合 RGB；原生 TAA 仅在 3×3 均为普通天空时对透明粒子快速响应，历史纹理仍以 `packDisplayHistory` 编码（详见[数据结构与 ABI](data-structures-and-abi.md)）。
- `GeometryStreamingSystem::queue_asset` 预留 BVH、簇组与描述符设备地址，`GeometryStreaming` 计算预算时先扣除整表数据；`install_ready_pages` 将首帧驻留链接写入待传组表后再同批提交元数据与几何页，确保单批次内复制目标区间互斥，已有表仅更新变化的 4 字节链接。
- 注销资产取消待传元数据并解除待上传根页与原资产绑定；共享页尚有其他所有者时保留页头与切片顺序，旧任务不得发布新编号链接、修订或 CLAS，最后成员退役后再回收整页。
- 已录制命令中的设备地址当帧保持有效；瞬态池观察结果仅影响下次绑定目标前的布局，配置变更使旧布局失效。

---

## 4. 全引擎开放式扩展注册表清单

引擎核心扩展点统一采用开放 ID 与运行时注册表：

| 扩展维度 | 开放标识 / Trait | 宿主注册表 | 内置/自定义分界规则 |
| :--- | :--- | :--- | :--- |
| **资产类别** | `trait Asset` | `AssetRegistry` | 任意 `'static + Send + Sync` 类型按 `TypeId` 动态建仓与独立变更游标 |
| **材质着色模型** | `ShadingModel(pub u16)` | `MaterialSchemaRegistry` | 内置 `0..=5`，插件自定义模型从 `FIRST_CUSTOM = 16` 起动态分配 |
| **延迟材质分箱** | `MaterialBinId(pub usize)` | `MaterialPassRegistry` | 内置 `0..=6` 共 7 个分箱，支持注入自定义 Compute 解析管线 |
| **角色运动模式** | `ModeId(pub u32)` / `MovementMode` | `MoverComponent::custom_modes` | 内置 `0..=4`，自定义模式 `>= 1024`（支持编译期 FNV-1a `ModeId::from_name`） |
| **动画状态与算子** | `AnimState(pub u32)` / `AnimOp` / `PoseTrait` | `ProgramRegistry` | 内置状态 `0..=10`，自定义 `>= 1024`；支持自定义 JSON 求值图节点与 StateTree 任务 |
| **可视化调试视图** | `DebugViewId(pub u32)` / `DebugViewDesc` | `debug_view_registry()` (`engine-telemetry`) | 内置 `0..=7`，任意 `render-*` 插件动态注册 `>= 8` 自定义视图并自动暴露到 UI/CLI |
| **编辑器控制命令** | `UiCommand::new(cmd)` | `UiCommandRegistry` (`EnginePlugin`) | 宿主与插件注册类型化处理器，控制台按命令解析成具体类型 |
| **工作台面板** | `PanelId(&'static str)` / `StudioPanel` | `StudioView::register_panel` | 6 个内置面板与已注册扩展均可通过 `ui <name>` 打开 |
| **渲染黑板中间图槽** | `trait BlackboardSlot` | `RenderBlackboard` (`engine-render-api`) | 任意 `render-*` 插件声明强类型槽位并绑定 `prod::*` 写审计 |
| **世界渲染快照扩展** | `trait WorldExtractor` | `SnapshotExtensions` (`engine-sim` / `engine-render-api`) | 任意子系统/场景插件按 `TypeId` 向不可变渲染快照注入只读帧包 |
| **超分与光线重构** | `trait ReconstructionProvider` + `ExtensionRequest` | `EngineConfig::reconstruction_factory` | 切换原生 GCS TAA 与外部 `render-ngx` DLAA/DLSS-SR/DLSS-RR |

---

## 5. 本地依赖边界与源码检查

[工作区](../Cargo.toml)用 `crates/*` 收集引擎包。场景和项目可以只含数据，编译入口仍显式选择。新引擎包要有[分层决策](../crates/engine-runtime/tests/module_boundaries/layers.rs)和[模块手册](writing-guide.md)，本地路径依赖按需声明。

执行 `cargo test -p engine-runtime --test module_boundaries` 可独立运行[边界测试](../crates/engine-runtime/tests/module_boundaries.rs)（完整本地门禁见[自动化手册](automation.md)）。测试读取离线锁定的 Cargo 元数据，覆盖所有目标平台与可选生产依赖（含未启用声明），跨包路径在第三方包名处停止；核查第三方库内部实际依赖和特性可另跑 `cargo tree -e features -p <包名>`。

### 5.1 生产依赖方向

[分层表](../crates/engine-runtime/tests/module_boundaries/layers.rs)与文档检查共用。低层包不得依赖高层包；`scene-*`、`game-*`、`player-*` 与 `render-*` 自动套用对应规则，其他新成员须在表中明确层级。以下策略由[依赖规则](../crates/engine-runtime/tests/module_boundaries/policy.rs)执行：

| 范围 | 检查内容 |
| --- | --- |
| 场景与模拟 | 场景直接使用的工作区包限于 `engine-sim` 和 `engine-render-api`，作者经 `engine_sim::authoring` 访问底层类型。场景与模拟可经渲染 API 使用抽象 RDG，传递依赖排除运行时、渲染内核、渲染特性、Vulkan 后端和 UI。 |
| 游戏项目 | `game-*` 允许使用纯 CPU 领域包与场景包。传递依赖排除渲染执行器、窗口宿主和 UI。不能直接引入原生窗口库或别的游戏。`player-*` 的工作区生产依赖限 `engine-player` 和游戏库。两类独立宿主均排除 Studio、GPUI、评测库与录屏依赖。 |
| 世界与动画 | `engine-world` 的依赖路径不得通向物理、移动、UAF 或渲染执行器。`engine-uaf` 不直接依赖 `engine-mover`、`engine-physics`（两者可作为开发依赖用于集成测试）。 |
| 抽象契约 | `engine-rhi` 不依赖其他工作区包、Vulkan 或窗口平台库。`engine-rdg` 的工作区直接依赖仅限 `engine-core`、`engine-rhi`。三者（含 `engine-render-api`）的传递依赖均排除世界、渲染执行器、Vulkan 后端与 UI。 |
| 渲染内核与特性 | `engine-render-core` 与 `render-*` 的传递依赖排除 `engine-world` 及其他渲染特性，内核另排除 `engine-vfx`，由 `engine-runtime` 统一组装。仅 `render-ngx` 可为原生桥接声明可选 Vulkan 直接依赖，其余特性经内核与 RHI 使用后端。 |
| 基础包与工作台 | `engine-gpu-abi` 无生产依赖；`engine-input` 和 `engine-audio` 无工作区依赖；`engine-hud` 仅可直接引用 `engine-gpu-abi`；`engine-ui` 仅经 `engine-telemetry` 接入工作区，遥测仅可直接依赖 `engine-core`、`engine-jobs`。GPUI 系列包（含 `gpui_platform`）仅允许工作台与 Studio 直接引入。 |
| 工具 | `engine-baker` 依赖路径排除 GPU 执行器、UI、MP4 和 OpenH264；`engine-harness` 经运行时与渲染接口采集，排除 UI 并禁止直连 UAF、资产、渲染内核、渲染特性与 Vulkan 后端；`engine-shader-build` 用作构建依赖。 |

构建依赖与开发依赖不参与上述生产路径遍历。`engine-render-core` 和 `engine-rhi-vulkan` 的设备测试用开发依赖复用 `engine-shader-build`。生产渲染器只加载嵌入的字节码。`engine-gpu-tests` 仅允许开发依赖并沿后续生产路径排除 UI，其他包在任何依赖类型中均不得引用测试包。

### 5.2 特性与源码检查

[特性检查](../crates/engine-runtime/tests/module_boundaries/features.rs)按依赖本地键识别转发，展开默认特性、别名及 `alias/feature`、`alias?/feature`。`engine-input/native` 与 `engine-audio/native` 只允许两种生产入口。Studio 经 `ui` 开启可选依赖，`engine-player` 限 `cfg(windows)` 目标。`engine-sim` 仅使用 `engine-telemetry/catalog`，场景、游戏库与模拟不得直接或间接请求 `bridge`。

源码扫描按清单递归检查 `src` 中的 Rust 文件（忽略独占一行的 `//` 注释并折叠空白，覆盖跨行写法；不解析宏展开或类型别名）：

- 游戏库及其二进制之外的源码禁止直接引用游戏库路径或游戏目录。检查从 Cargo 成员生成项目名。
- RHI、RDG、渲染 API、除 NGX 外的渲染特性，以及渲染内核的 `resources.rs`、`signals.rs`、`blackboard.rs`、`reconstruction.rs` 禁止出现 `engine_rhi_vulkan`、`ash::vk` 与 `VulkanDevice`。
- 普通渲染特性禁止访问 `.gpu_scene.device`、`.gpu_scene.shared.device`、`.shared.device` 或使用 `GpuBuffer`、`GpuImage`、`cmd_pools`、`WorkerCommandPools`、`PipelinePool`、`SecondaryRecorder`。
- 内核 `lib.rs` 禁止公开重导出 Vulkan 后端；资源审计统一使用 `ResourceAuditFrame`，内核禁止向下转型至具体 `ResourceFrame`。

修改规则后须在[回归测试](../crates/engine-runtime/tests/module_boundaries/regressions.rs)中基于真实元数据补充违规用例与合法对照。
