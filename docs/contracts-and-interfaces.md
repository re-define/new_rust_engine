# 跨模块接口契约与本地架构检查（Contracts & Interfaces）

本文档定义 NewRustEngine 各子系统之间交互的正式协议、开放式注册表扩展机制、生命周期安全不变量以及由自动化测试强制守护的传递依赖与源码级模块边界铁律。

---

## 1. ECS 组件、关系、钩子与多消费者消息契约（`engine-world`）

### 1.1 组件元数据与传递依赖（`ComponentRegistry`）
- **存储策略（`StoragePolicy`）**：
  - `StoragePolicy::Table`（默认）：存入 32 KiB `Archetype` 连续列页，最大化批量 SIMD 遍历局部性；
  - `StoragePolicy::Sparse`：存入二级 256 槽分页 `SparseSet<T>`，高频动态挂载/卸载（如临时状态标签、层级边）**零原型搬移**且对稀疏高实体索引免于巨型扁平空洞分配。
- **多字无别名争用追踪、精确行级变更过滤与对称 `StoragePolicy::Sparse`**：每个 32 KiB 页维护 256-bit + 原子活跃计数的 `PageContentionMask`（`> 64` 系统无槽位别名）；`QueryBuilder::{with, without, changed, added}`、`World::column_reader` 以及 `World::{select_mut, select_pair_mut, select_pair_with_mut}` 均对 `StoragePolicy::Table` 与 `StoragePolicy::Sparse` 透明对称；`Commands` 采用 16B 对齐线性字节带（`TapeChunk([MaybeUninit<u8>; 16])`）实现标准对齐命令零 `Box` 堆分配与跨帧容量复用。
- **传递 `requires`**：注册 `meta.require::<R>(Default::default)` 后，插入源组件时经带环路保护的 DFS 自动补齐缺失依赖组件（绝不覆盖实体上已存在的实例）。

### 1.2 严格只读延迟生命周期钩子（`HookQueue`）
- 四类钩子（`OnAdd` / `OnInsert` / `OnReplace` / `OnRemove`）统一签名：
  ```rust
  Fn(&World, HookContext, &mut HookQueue) + Send + Sync + 'static
  ```
- 钩子只读取 `&World`，派生结构操作入 `HookQueue`。最外层结构作用域退出后按 FIFO 排空钩子，再按 FIFO 排空观察者，直至两边均无待办。每轮冻结开始时的队列长度，允许同批退役超过 65,536 条边。超过 65,536 轮仍有派生任务时显式报错，防止循环。

### 1.3 泛型双向关系与统一事件/消息出口
- **`Relationship` / `RelationshipTarget`**：通过自动挂载 `OnReplace / OnInsert / OnRemove` 钩子维护双向一致性，原生支持 `CASCADE_DESPAWN`（父销毁自动级联销毁子树）与 `ACYCLIC`（4,096 跳祖先环路拒绝）；跨 Crate 类型通过 `register_foreign_relationship` 绕过孤儿规则接入同一套自动维护逻辑。
- `Children`、`BoneSocketChildren`、`SkinChildren` 通过 `RelationshipTarget::sources()` 提供实体切片。第 33 项开始用带代次的实体 ID 查表，降至 16 项释放索引。交换删除后修复末项槽号。层级的兄弟遍历顺序仍由 `SceneGraph` 维护。
- **多消费者非破坏性消息总线（`MessageCursor<M>`）**：所有结构变更经 `StructuralEventBus` 统一汇聚并派生领域事件推入 `MessageBus`；各独立消费模块（物理绑定、动画实例表、流式统计等）各自持有轻量游标 `MessageCursor<M>` 独立推进 `next_seq`，互不抢占，并可通过 `world.messages_missed(&cursor)` 检测双 Epoch 窗口溢出以触发保守全量对齐。

---

### 1.4 驻留、共享名单与资产生命周期

- `Layer::Runtime` 使用独立槽号 4，晋升实体保留原始坐标和槽号。卸载前先收集移除钩子，结构变更完成后再分派。`World::query_activated` 过滤驻留页，`query_domain` 过滤仿真域，两者有独立语义。
- `ChunkBlueprint::write_binary` 返回 `CellFileInfo`，随场景清单传入 `World::register_chunk_file`。`IoTicket::wait` 供同步刷新接管已提交的异步请求。解码错误沿调用栈传播。
- `IoTicket<(CellRows, u64)>` 为完成的异步区块带回实际逻辑载荷字节，已就绪项直到提交或撤销仍占用队列预算。空间计数覆盖动态独占的区块，未加载的蓝图数单独取自 `StreamIndex`。滞留期未结束时相同视角仍要推进计时。
- `AgentRoster::ids` 按稳定注册顺序只读共享，结构调整时替换。`ScenePackage::link_asset` 只建立引用，`unlink_asset` 保护已被场景实例使用的引用。
- `AssetRegistry::mesh_snapshot` 在同一把锁下读取版本和网格，`release_mesh_cpu_geometry` 校验预期实例。仅可从匹配的磁盘归档重建的静态几何允许回收。
- 离线贴图通过 `TextureBake` 传递 `Arc<TextureAsset>`、编码布局与归档键。场景内按句柄与用途合并，场景间按同一个 128 位归档内容键合并。

## 2. 物理、运动学与动画三方零循环解耦契约

`engine-physics`、`engine-mover` 与 `engine-uaf` 严禁形成双向或三角编译依赖，仅通过以下三条窄契约协同：

1. **同步只读空间查询契约（`PhysicsSceneQuery`）**：
   - `QueryView<'a>` 受 `&'a QueryWorld` 共享借用保护，编译期阻断查询期间的任何写操作，内部静/动分离双 `Qbvh`（静态原点 4 km 宽容阈值、动态原点三维 128 m 量化）无锁供任意数量 Worker 线程并发执行 `Mover` 扫掠；
   - `SubstepQuery::new(&view, substep_idx)` 将当前固定步序号透明注入 `QueryFilter`，自动在预采样的多子步运动学平台轨迹与高速 `Dynamic` 刚体速度外推包络上求交，并通过 `support_delta(entity, world_point)` / `support_delta_at(entity, world_point, substep)` 返回支撑面单步刚体位移与偏航角增量，驱动 `MoverComponent::apply_support_carry` 实现移动/旋转平台零滑移基底跟随。
2. **只读几何翻越选择契约（`engine_core::motion::TraversalMotion`）**：
   - `Mover` 独立完成四阶段障碍几何探测产出 `TraversalProbe`，调用 `motion.choose(&probe, &mut |path| mover.admissible(path))`；UAF 仅负责按姿态代价排序候选变体并采样扭曲根轨迹，**碰撞准入裁决权 100% 归 `Mover`**。
3. **固定步根运动双阶段握手、空间变换与成对原子回滚契约（`MotionProgram`、`engine_mover::StepGraph` & `MoverUafCheckpoint`）**：
   - 简单覆盖动作走无状态 `MotionProgram`（游标与 `SimBlackboard` / `TrajectoryHistory` / `MovementModifier` 由 `MoverCheckpoint` 完整托管支持回滚）；
   - 完整有状态 UAF 求值图走 `StepGraph`：扫掠前 `propose(GraphStep) -> Option<GraphMove>` 在首个子片提议根运动并经全 3D `mesh_root_rot` 共轭（$R_{\text{world}} R_{\text{mount}} R_{\text{world}}^{-1}\Delta$）转换至 Mover 世界空间，扫掠与地面吸附（及步内 `RemainingMs` 退还）裁决后**每个固定子步精确调用一次** `resolve(ResolvedStep)` 逆变换回传真实碰撞接受位移 `accepted`、单步着地事件与含过去+未来及启停/急转分析的 `TrajectoryPrediction`，驱动 UAF 推进固定步双端点姿态（展示端通过 `evaluate_pose_jobs` / `PoseWorker::run` 按 `display_alpha()` 最短弧 `nlerp` 统一求值）与 `PoseHistory`；双向动力交互通过 `MoverComponent::drain_reactions()` 汇入 `PhysicsInputBuffer::impulses`，跨模块预测回滚统一使用原子校验的 `MoverUafCheckpoint`。

---

## 3. RHI、RDG 与去中心化渲染特性契约

### 3.1 窄编码器、零后端设备抽象与数据导向帧提交包（`engine-rhi`）
- `PushConstants::from_pod` 在编译期限制载荷至 128 字节。批内每个已声明的 Split 事件槽必须设置一次并至少等待一次，后端提交前检查配对。
- `engine-rhi` 提供 `RhiDevice`、`RhiBuffer`、`RhiImage` 与无头审计桩 `MockResourceAudit`；生产端由 `engine_rhi_vulkan::VulkanRhiDevice` 实现 `RhiDevice` 并托管于 `RenderDeviceShared::rhi`，供 `GpuSceneCache` 统一路由能力查询、缓冲/图像创建、Bindless 槽注册与即时命令提交；`engine-render-core/src/{resources,signals,blackboard,reconstruction}.rs` 全部零 `engine_rhi_vulkan` 导入运行。
- 上层渲染模块通过 `RenderEncoder`（光栅次级录制）与 `ImmediateEncoder`（单次计算/传输录制）发射命令，所有 Push Constants（含 `ExternalDispatch::fallback_push`）统一通过栈内联 128 B `PushConstants::from_pod(&pc)` 零堆分配传递；`DeviceCapabilities::r11g11b10_storage` 以能力标志向上层暴露 `B10G11R11_UFLOAT` 存储图像支持。
- **全工作区 100% Push Constant 编译期 ABI 校验（`assert_push_abi!`）**：`engine-shader-build` 直接在工作线程内存中反射每个 SPIR-V 着色器的 `StorageClass::PushConstant` 字节跨度导出 `<SYM>_PUSH_BYTES`，`engine-render-core` 导出 `assert_push_abi!` 宏并在全部 9 个渲染 Crate（`engine-render-core` 与 7 个 `render-*` 包）中覆盖每一条 GPU 派发与光栅 Push 结构体。
- `engine-rdg` 输出纯数据 `RhiFramePacket`，在入队前必须通过 `RhiFramePacket::prepare_submission()` 四项因果不变量校验（前向批次等待、精确传递规约去重、外部内核合法回退、32 槽 Split-Event 配对、帧尾悬空 `AsyncCompute/Transfer` 强制汇合至最末 `Graphics` 批次）；在 `parallel_record_compute_batches` 折叠连续 Compute/Transfer 为 `ParallelSecondary` 前，必须对每个待折叠 Pass 先调用 `ResourceAuditFrame::audit_pass(queue, pass)` 以消除验证盲区。
- 多视口同帧录制契约：`RenderFrame::frame_slot` 与 `RhiExecutor` 均按单调 RHI 提交计数 `submission_seq % MAX_FRAMES_IN_FLIGHT`（`total_submitted % MAX_FRAMES_IN_FLIGHT`）独立轮转并等待对应时间线，禁止以 `frame_id % MAX_FRAMES_IN_FLIGHT` 推导槽位，避免同帧多视口踩踏 `WorkerCommandPools`、主机映射 `frame_bufs` 与 `FrameSlot`。

### 3.2 去中心化 `RenderSystem`、`BlackboardSlot` 与 `WorldExtractor` 契约（`engine-render-api` / `engine-render-core` / `engine-sim`）
- 帧间资源由对应视口持有，帧内绑定经 `BlackboardSlot` 声明生产者和消费者。材质注册表允许在 GPU 间接调度表的已有槽位中替换执行器，扩容需同步修改 ABI 和分桶着色器。
- `RvtBake` 必须早于软件三角形和硬件植被光栅。`VsmClearMask` 发布 `VsmContext`，随后依次标记、分配和遍历。几何、光影、后处理与降噪阶段需显式记录通过 BDA 读取的缓冲区。
任何 `render-*` 特性包无需修改核心渲染器或彼此导入，仅需实现 `RenderSystem` 并向 `RenderSystemGraph` 声明读写的 `prod::*` 产品令牌：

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

- **强类型黑板槽位与全信号写声明审计（`BlackboardSlot`）**：除跨阶段通用核心图像外，所有特性私有中间图与全部 9 项跨特性信号（`CameraLightGrid`、`DiffuseExitance`、`SkySpecular`、`FilteredShadow`、`DiffuseSignal`、`SpecularSignal`、`LightingCacheFrame`、`DirectionalCache`、`ScreenProbeSeeds`）统一通过 `engine_render_api::products::BlackboardSlot`（含 `ALLOWED_WRITERS` 白名单）按 `TypeId` 读写，`RenderSystemGraph` 在每个系统前后执行 `begin_system_writes` / `verify_system_writes`，运行时捕获未声明 `prod::*` 的非法写操作；插件通过 `declare_transient_image` 注册的自定义瞬态图统一通过 `RenderBlackboard::{transient_image, require_transient_image}` 解析绑定。
- **开放式快照提取协议（`WorldExtractor` + `SnapshotExtensions` + `DynamicLightPacket`）**：`engine-sim` 定义 `WorldExtractor` trait 及默认注册集（`EnvironmentConfigExtractor`、`VfxExtractor`、`RvtExtractor`）与纯 CPU 投影器 `ExtractionCache`，每帧按注册顺序向 `RenderSnapshot.extensions: SnapshotExtensions`（`TypeId` 索引表）写入零拷贝只读帧包（含 `VfxFramePacket`、`DynamicLightPacket`、`RvtFramePacket`），彻底消除 `RenderScene` 硬编码字段克隆与 `engine-render-core -> engine-world / engine-vfx` 依赖。
- **跨特性零耦合资源协商**：特性 A 在 `request_resources` 中调用 `requests.request::<DemandToken>()`（底层栈内联 16 槽 `[TypeId; 16]` + 溢出 `Vec<TypeId>` 零堆分配 `DemandSet`，已彻底删除双轨 `LightingDemand` / `WorldGridDemand`），特性 B 或 `RayScene` 在 `is_enabled` / `record` 中通过 `ctx.has_demand::<DemandToken>()`（持有只读 `&DemandSet` 零克隆）按需激活生产者，无需硬编码枚举耦合。
- **管线与持久状态自治**：每个特性包通过 `ctx.gpu_scene.shared.features.get_or_init(|| ...)` 在设备共享 `FeatureStorage`（`TypeId` 索引）中懒加载私有管线集与持久缓冲，需要按视口隔离的状态（如自动曝光直方图 `ExposureState`）改用 `ctx.gpu_scene.viewport.features`；`GpuSceneCache` 的字段按生命周期分为 `shared` / `world` / `slots` / `viewport` 四层，特性包只能经这四个入口访问；跨特性按名共享持久 Compute Buffer 必须使用 `BufferKey<T>`（运行时强制断言 `TypeId::of::<T>()` 一致，尺寸/用途变更时自动重分配并受 32 帧 LRU GC 管理）。
- **统一 `.ndag` MegaGeometry 与双级光追回退契约（`RayScene`）**：
  - `PersistentRayPool` 与 `fetchRayTriangle` 三模协议将所有静态 `.ndag` 网格（含小网格、体素树与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理，标记 `DAG_BLAS_TAG_BIT` / `row.batch == 0`）、所有蒙皮角色与近场风场植被（标记 `DEFORM_BLAS_TAG_BIT` / Mode 3，每名角色 1 个 TLAS 实例）统一绑定至驻留 `.ndag` 物理页并在命中端自动回写 `markGeomPageUsed` 驱动流式反馈；
  - 顶层加速结构默认启用单份常驻原地 **PTLAS**（128 m 空间分区 + `PTLAS_PARTITION_GLOBAL` 动态分区，依赖 `rhi_thread/submit.rs` 帧首 `graphics_timeline` 等待确保零数据竞争），并通过类型化 `RenderOptions::ray_backend`（`RayAccelBackend`，CLI `--ray-backend auto|khr-tlas|khr`）提供双级确定性诊断/跨厂商回退：`KhrTlas`（NV CLAS + 共享 `PersistentRayPool` KHR TLAS Refit）与 `StandardKhr`（全量厂商无关 `VK_KHR_acceleration_structure` BLAS + TLAS，经 `.ndag` `RootPage` 解包支撑 `ReleaseAfterGpuUpload`）。
- `GpuCamera.camera_flags` 分开传递混合反射的屏幕预查策略与 GI、透射的求交策略。硬件可用时，`--rays auto` 允许反射先查屏幕，`--rays hardware` 跳过预查。两种模式均保留硬件表面查询，详见[配置接口](modules/engine-render-api.md)。
- `PersistentRayPool` 为静态和动态光追实例分别预留 131,072 与 65,536 个槽。静态同步先按有 BLAS 的活动页计算需求，确认容量后才退役和复用槽位。溢出时保留上一批常驻映射，可用合法输入重试。PTLAS 的空间分区与全局动态分区分别覆盖这两个预算。
- 标准 KHR 路径通过 `KhrBlas::build_static` 直接构建静态网格。动态网格由 `engine-render-core` 持有只读 `KhrBlasIndices`，按不透明标志分别创建 `KhrBlasTemplate`。同一模板的多个姿态通过 `KhrBlas::build_dynamic(&template, positions)` 共享索引和临时缓冲，独占顶点和加速结构存储。每条 Vulkan 命令只构建一个 BLAS，相邻构建通过加速结构读写屏障或跨队列信号量排序。仅当前次读取该姿态的 GPU 提交已完成，且网格拓扑、顶点数量和不透明标志不变时，才允许调用 `refit(positions)` 原地更新。
- 构建命令交给 `GpuCommand::acceleration` 时，渲染核心在 [RDG](modules/engine-rdg.md) 分别声明直接输入 `AccelerationInput`、间接命令与计数 `AccelerationIndirectInput`、输出 `AccelerationOutput` 和临时区 `AccelerationScratch`。各类缓冲统一在加速结构构建阶段同步，具体访问由 RHI 映射。
- 开启资源校验后，共享索引每个活跃网格审计一次，模板临时缓冲仅在本帧发生构建或更新时审计，姿态私有资源按本帧实际使用的 BLAS 审计。
- 提交、排空和交换链移交同时等待对应回执与 RHI 线程退出通知。回执已交付时优先消费，异常退出时上报保存的首个错误。工作队列中仍有发送端存活不影响等待者结束，退出通知不改变 GPU 时间线。

### 3.3 纯 CPU `SimRuntime` / `SceneHost`、全生命周期 `EnginePlugin` 与无 UI 裁剪契约（`engine-sim` / `engine-runtime` / `engine-harness` / `citadel-studio`）
- `engine-sim` 现承载完整的纯 CPU 零 GPU 仿真与提取引擎 `SimRuntime`（含 `SimConfig`、`SimStepOptions`、`SimFrameOutcome`、`step_frame`、`step_cpu`、`load_scene`、`ExtractionCache` 与 `WorldSystemGraph` 16 阶段 `BuiltinStep` 分发），以及宿主无关的 `SceneHost` trait（由 `CpuSceneContext`、`SimRuntime` 与 `EngineRuntime` 共同实现）与 `SceneBuilder<'a>`；场景包仅依赖 `engine-sim` + `engine-render-api`，`ScenePackage::build_cpu`、`SimRuntime::load_scene` 与 `engine_runtime::load_scene` 100% 复用同一装配闭包。
- `EngineRuntime` 瘦身为组合式 GPU 总装根（`sim: SimRuntime` + `render_thread: RenderThread` + `reconstruction: Reconstruction` + `studio: StudioState`），将编辑器/UI 状态剥离至 `StudioState`；`EnginePlugin` 升级为全生命周期协议（`build_render(&mut RenderSystemGraph)` 通过 `EngineConfig::with_plugin` 在 `RenderThread` 校验和瞬态装箱前注入自定义 `RenderSystem` 与 `declare_transient_image`，`build(&mut PluginApp)` 在游戏线程注册 ECS/Extractor/`UiCommand`）。
- **纯数据地形高度契约与统一离线烘焙会话（`TerrainSurface` / `OfflineBaker`）**：`engine-procgen` 定义共享 `TerrainSurface` trait（`engine-sim` 重导出为 `HiGenSurface`）消除跨 Crate 重复定义，`HiGenCellKey::fast_geo_page_tag()` 使用无碰撞位打包编码；`engine-baker` 提供 `OfflineBaker` 跨多场景共享 `.ndag` 与 `.vtex` 双去重集，避免多场景烘焙重复压缩共享纹理；`FrameTimelineHistory` 直接内嵌 `pub rdg: RdgTelemetrySummary` 消除 17 项平行扁平字段。
- `engine-harness` 经 `engine-runtime` 与 `engine-render-api` 执行无头评测、系统图、截图、视频和帧间稳定性检查。宿主的 `ui` 特性启用 `engine-ui`、`engine-input/native` 和命令通道。`--no-default-features` 保留纯数据输入协议及无头 HUD 合成，移除 GPUI 与原生设备挂接。
- `--quality-gate` 根据内置场景名称选择清单并核对构建器。`run_quality_gate` 接收新建的运行时和场景时钟，记录画质 JSON 和逐帧证据，阈值失败返回错误。基准的 `BenchmarkOptions::check_queues` 对排空后全部测量帧执行独立验收。详见[接口与判据](modules/engine-harness.md)。

### 3.4 视口输入、工作台与 HUD

`launch_gpui_studio_with_options` 的启动回调收到 `Result<Rc<dyn ViewportSurface>>`。GPUI 开窗和创建 Win32 视口失败都会送给宿主。游戏线程借用 `StudioChannels` 运行，先排空、销毁交换链，再结束 `EngineBridgeEnd` 的生命周期。主线程收到关闭请求时发送 `UiCommand::shutdown()`，维持消息泵直到桥断开。预览的异步开窗需同时检查所有者、会话代次和最后一次选择。

1. `engine-input` 负责 Win32 窗口事件、游戏线程手柄采样和双马达输出。宿主交付原生视口句柄和一个 `Arc<AtomicBool>` 控制台焦点标志。失焦、输入溢出和场景重载会清空持续动作。`InputReceiver::drain` 在锁外合并键盘与手柄键位，鼠标拖拽按窗口 DPI 转换。
2. `UiCommand` 只承载工具操作。`SetPanel(Option<&'static str>)` 决定运行时订阅，`None` 表示无侧栏。`SetHud` 的各字段独立生效。`TestRumble` 经宿主执行并向控制台回复，手柄未连接时有明确提示。查询命令直接读取最近发布的快照。命令行没有系统 Shell 调用。
3. 场景使用 `SceneBuilder::add_extractor`，在 `WorldExtractor::extract` 中发布 `engine_sim::HudFrame`。`EngineRuntime` 在已有图元后追加可选诊断，`render-post` 消费相同类型的 `SnapshotExtensions`。关闭诊断保留自定义内容，无图元则无 GPU 上传或合成。像素合成在 `DebugViewPass` 后、`FrameOutput` 前完成。
4. `RenderConfig.capture_timeline` 可独立收集瞬态资源名称，无需同步回读。工作台订阅时间线时临时开启该项。`capture_graph` 也包含名称并等待当前帧。无订阅时仍保留聚合字节数和执行计数。
5. `ScenePackage` 仅在读取时解析已有 `placements`。导入和预览只影响资产目录、引用或独立预览窗口，不改变场景实例变换。
6. `SceneProjectSnapshot.session` 标识当前项目会话，`revision` 区分同一会话的目录和状态变化。项目命令从发起操作时的 `ProjectSessionId` 构造，文件选择器也保留当时的代次。切换目标准备就绪后更换代次，同一目录重载或重建失败后回滚时也不得重放旧指令。重建前后都重置设备输入。
7. 当前清单有改动时，`pending_switch` 保留切换目标。只有对应版本的 `ResolveSceneSwitch` 可选择保存后切换、放弃后切换或取消。保存出错保留旧项目和改动。

### 3.5 加速结构与图资源

- 原生 TAA 在 `ImageReconstruction` 读取当前 GBuffer 进行可选半影调色，关闭 TAA 或外部重构则交给 `Tonemap`。外部重构不承诺保留 Alpha，需从输入法线判别天空。
- `RenderOptions.ray_backend` 在创建 GPU 场景时决定几何页是否跟踪 CLAS。运行时更改后端会在上传前返回错误。更改 `ray_wind` 和关闭风场可以在帧边界进行，曾被覆盖的静态槽恢复原 BLAS。
- RDG 的调试名称跟随资源登记。`RadianceTrace`、`IrradianceTrace` 只寻找命中，对屏幕出射度 `DiffuseExitance` 的读取发生在对应的 `DecodeHits` 阶段。世界缓存和 GI 追踪直接读出射度。禁止把 `RawDirect` 作为这些阶段的替代输入。
- `SkyState::bind_frame` 每帧首次绑定时先登记再命名球谐缓冲。`SkyResources.sky_sh_id` 是当前图的资源 ID，`sky_sh_bda` 是同一分配的设备地址。使用 `camera.skySh` 间接读时也必须声明读依赖。只有硬件追踪未命中会向世界缓存写入直接天光，GI12 使用纯屏幕缓存补洞时不能扣除天光。
- `HdrColor.a` 是时域分类信号。0 表示普通天空，0.25 表示星点、日月盘或环境发光粒子覆盖的天空，1 到 2 表示几何表面和反射变化强度。天空与几何的阈值保持 0.5。Niagara 只混合 RGB。原生 TAA 只在 3×3 全部是普通天空时对透明粒子的颜色变化快速响应，输出到历史纹理时仍使用 `packDisplayHistory` 编码。
- `GeometryStreamingSystem::queue_asset` 为新网格预留 BVH、簇组和描述符的设备地址。`GeometryStreaming` 计算安装预算时先扣除整表数据。`install_ready_pages` 将首帧驻留链接写入待传组表，随后统一提交元数据与几何页。一个提交批次内各复制命令的目的范围互不重叠，已有表只更新变化的 4 字节链接。
- 注销资产会取消待传元数据并解除待上传根页与原资产的绑定。共享页还有其他所有者时保留必要的页头和切片顺序，旧任务不得发布新编号的页链接、修订或 CLAS。最后一个成员退役后再回收整页。
- 已录制命令中的设备地址必须保持有效。瞬态资源的观察结果只影响下一次绑定目标前的放置，配置变化需使旧决定失效。

---

## 4. 全引擎开放式扩展注册表清单

引擎全面摒弃封闭硬编码枚举，所有扩展点均采用开放 ID + 运行时注册表：

| 扩展维度 | 开放标识 / Trait | 宿主注册表 | 内置/自定义分界规则 |
| :--- | :--- | :--- | :--- |
| **资产类别** | `trait Asset` | `AssetRegistry` | 任意 `'static + Send + Sync` 类型按 `TypeId` 动态建仓与独立变更游标 |
| **材质着色模型** | `ShadingModel(pub u16)` | `MaterialSchemaRegistry` | 内置 `0..=5`，插件自定义模型从 `FIRST_CUSTOM = 16` 起动态分配 |
| **延迟材质分箱** | `MaterialBinId(pub usize)` | `MaterialPassRegistry` | 内置 `0..=6` 共 7 个分箱，支持注入自定义 Compute 解析管线 |
| **角色运动模式** | `ModeId(pub u32)` / `MovementMode` | `MoverComponent::custom_modes` | 内置 `0..=4`，自定义模式 `>= 1024`（支持编译期 FNV-1a `ModeId::from_name`） |
| **动画状态与算子** | `AnimState(pub u32)` / `AnimOp` / `PoseTrait` | `ProgramRegistry` | 内置状态 `0..=10`，自定义 `>= 1024`；支持自定义 JSON 求值图节点与 StateTree 任务 |
| **可视化调试视图** | `DebugViewId(pub u32)` / `DebugViewDesc` | `debug_view_registry()` (`engine-telemetry`) | 内置 `0..=7`，任意 `render-*` 插件动态注册 `>= 8` 自定义视图并自动暴露到 UI/CLI |
| **编辑器控制命令** | `UiCommand::new(cmd)` | `UiCommandRegistry` (`EnginePlugin`) | 宿主与插件注册类型化处理器，控制台按命令解析成具体类型 |
| **工作台面板** | `PanelId(&'static str)` / `StudioPanel` | `StudioView::register_panel` | 6 个内置面板和已注册扩展可通过 `ui <name>` 打开 |
| **渲染黑板中间图槽** | `trait BlackboardSlot` | `RenderBlackboard` (`engine-render-api`) | 任意 `render-*` 插件声明强类型槽位并绑定 `prod::*` 写审计，不再膨胀核心结构体字段 |
| **世界渲染快照扩展** | `trait WorldExtractor` | `SnapshotExtensions` (`engine-sim` / `engine-render-api`) | 任意子系统/场景插件按 `TypeId` 向不可变渲染快照注入只读帧包 |
| **超分与光线重构** | `trait ReconstructionProvider` + `ExtensionRequest` | `EngineConfig::reconstruction_factory` | 无缝切换原生 GCS TAA 与外部 `render-ngx` DLAA/DLSS-SR/DLSS-RR |

---

## 5. 本地依赖边界与源码检查

执行 `cargo test -p engine-runtime --test module_boundaries` 可单独运行[边界测试](../crates/engine-runtime/tests/module_boundaries.rs)。测试调用 `cargo metadata --no-deps --format-version=1 --offline --locked`，以 Cargo 返回的包名和清单位置识别成员。检查覆盖所有目标平台和可选生产依赖，包括本次构建未启用的声明。跨包路径在第三方包名处停止。核查第三方库内部的实际依赖和特性时，另跑 `cargo tree -e features -p <包名>`。

### 5.1 生产依赖方向

[分层表](../crates/engine-runtime/tests/module_boundaries/layers.rs)与文档检查共用。低层包不能依赖高层包。`scene-*` 和 `render-*` 自动套用对应规则，其他新成员须在表中明确层级。新增包时同步检查手册、索引和架构图。以下限制由[依赖规则](../crates/engine-runtime/tests/module_boundaries/policy.rs)检查。

| 范围 | 检查内容 |
| --- | --- |
| 场景与模拟 | 场景直接使用的工作区包限于 `engine-sim` 和 `engine-render-api`，作者通过 `engine_sim::authoring` 使用底层类型。场景与模拟可通过渲染 API 使用抽象 RDG，传递依赖排除运行时、渲染内核、渲染特性、Vulkan 后端和 UI。 |
| 世界与动画 | `engine-world` 的依赖路径不得通向物理、移动、UAF 或渲染执行器。`engine-uaf` 不直接依赖 `engine-mover`、`engine-physics`，两者可作为集成测试的开发依赖。 |
| 抽象契约 | `engine-rhi` 不依赖其他工作区包、Vulkan 或窗口平台库。`engine-rdg` 的工作区直接依赖仅限 `engine-core`、`engine-rhi`。两者及 `engine-render-api` 的传递依赖排除世界、渲染执行器、Vulkan 后端与 UI。 |
| 渲染内核与特性 | `engine-render-core` 和 `render-*` 的传递依赖排除 `engine-world` 与其他渲染特性，内核也排除 `engine-vfx`。由 `engine-runtime` 组装特性。只有 `render-ngx` 可为原生桥接声明可选 Vulkan 直接依赖。其他特性经内核和 RHI 使用后端。 |
| 基础包与工作台 | `engine-gpu-abi` 无生产依赖。`engine-input` 无工作区依赖，`engine-hud` 仅可直接引用 `engine-gpu-abi`。`engine-ui` 仅通过 `engine-telemetry` 接入工作区，遥测仅可直接依赖 `engine-core`、`engine-jobs`。GPUI 系列包（含 `gpui_platform`）只允许工作台和宿主直接引入。 |
| 工具 | `engine-baker` 的依赖路径排除 GPU 执行器、UI、MP4 和 OpenH264。`engine-harness` 通过运行时和渲染接口采集，排除 UI，禁止直连 UAF、资产、渲染内核、渲染特性与 Vulkan 后端。`engine-shader-build` 用作构建依赖。 |

构建依赖与开发依赖不参与上述生产路径遍历。`engine-gpu-tests` 仅允许开发依赖，检查从这些依赖出发，沿后续生产路径排除 UI。其他包在任何依赖类型中均不得引用测试包。

### 5.2 特性与源码检查

[特性检查](../crates/engine-runtime/tests/module_boundaries/features.rs)按依赖的本地键识别转发，展开目标包的默认特性和特性别名，也检查 `alias/feature` 与 `alias?/feature`。只有 Studio 的可选依赖可以请求 `engine-input/native`。宿主用 `ui` 统一开启工作台和原生输入，其他特性不得绕过它。`engine-sim` 使用 `engine-telemetry/catalog`，场景和模拟不得直接或间接请求 `bridge`。检查从每个根包的所有特性声明出发，按各条路径请求的特性继续转发。运行时或工作台启用的 `bridge` 不会算到模拟侧。

源码扫描按清单位置递归检查 `src` 中的 Rust 文件，略过独占一行的 `//` 注释并合并空白，覆盖跨行写法。它补充检查指定名称和访问方式，无法解析宏展开或类型别名。

- RHI、RDG、渲染 API、除 NGX 外的渲染特性，以及渲染内核的 `resources.rs`、`signals.rs`、`blackboard.rs`、`reconstruction.rs` 禁止出现 `engine_rhi_vulkan`、`ash::vk` 和 `VulkanDevice`。
- 普通渲染特性还禁止访问 `.gpu_scene.device`、`.gpu_scene.shared.device`、`.shared.device` 或使用 `GpuBuffer`、`GpuImage`、`cmd_pools`、`WorkerCommandPools`、`PipelinePool`、`SecondaryRecorder`。
- 内核 `lib.rs` 禁止公开重导出 Vulkan 后端。资源审计使用 `ResourceAuditFrame`，内核禁止向下转换到具体的 `ResourceFrame`。

失败时按输出的依赖路径、别名、目标平台或源码路径定位。修改规则后，在[回归测试](../crates/engine-runtime/tests/module_boundaries/regressions.rs)中基于真实元数据构造违规路径，同时保留合法对照。
