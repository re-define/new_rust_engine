# 跨模块接口契约与 CI 架构边界规范（Contracts & Interfaces）

本文档定义 NewRustEngine 各子系统之间交互的正式协议、开放式注册表扩展机制、生命周期安全不变量以及由自动化测试强制守护的 10 条模块边界铁律。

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
- **核心安全不变量**：钩子执行期间**仅持有只读 `&World`**，从类型系统上杜绝在 `Archetype` 行搬移或 `swap_remove` 中途重入修改 `World` 引发悬垂指针；所有派生结构变更必须压入 `HookQueue`，待最外层结构作用域退出（`flush_depth == 0`）时按 FIFO 顺序统一提交（单轮安全上限 `65,536` 步防无限递归）。

### 1.3 泛型双向关系与统一事件/消息出口
- **`Relationship` / `RelationshipTarget`**：通过自动挂载 `OnReplace / OnInsert / OnRemove` 钩子维护双向一致性，原生支持 `CASCADE_DESPAWN`（父销毁自动级联销毁子树）与 `ACYCLIC`（4,096 跳祖先环路拒绝）；跨 Crate 类型通过 `register_foreign_relationship` 绕过孤儿规则接入同一套自动维护逻辑。
- **多消费者非破坏性消息总线（`MessageCursor<M>`）**：所有结构变更经 `StructuralEventBus` 统一汇聚并派生领域事件推入 `MessageBus`；各独立消费模块（物理绑定、动画实例表、流式统计等）各自持有轻量游标 `MessageCursor<M>` 独立推进 `next_seq`，互不抢占，并可通过 `world.messages_missed(&cursor)` 检测双 Epoch 窗口溢出以触发保守全量对齐。

---

## 2. 物理、运动学与动画三方零循环解耦契约

`engine-physics`、`engine-mover` 与 `engine-uaf` 严禁形成双向或三角编译依赖，仅通过以下三条窄契约协同：

1. **同步只读空间查询契约（`PhysicsSceneQuery`）**：
   - `QueryView<'a>` 受 `&'a QueryWorld` 共享借用保护，编译期阻断查询期间的任何写操作，内部静/动分离双 `Qbvh`（静态原点 4 km 宽容阈值、动态原点三维 128 m 量化）无锁供任意数量 Worker 线程并发执行 `Mover` 扫掠；
   - `SubstepQuery::new(&view, substep_idx)` 将当前固定步序号透明注入 `QueryFilter`，自动在预采样的多子步运动学平台轨迹与高速 `Dynamic` 刚体速度外推包络上求交，并通过 `support_delta(entity, world_point)` / `support_delta_at(entity, world_point, substep)` 返回支撑面单步刚体位移与偏航角增量，驱动 `MoverComponent::apply_support_carry` 实现移动/旋转平台零滑移基底跟随。
2. **只读几何翻越选择契约（`engine_core::motion::TraversalMotion`）**：
   - `Mover` 独立完成四阶段障碍几何探测产出 `TraversalProbe`，调用 `motion.choose(&probe, &mut |path| mover.admissible(path))`；UAF 仅负责按姿态代价排序候选变体并采样扭曲根轨迹，**碰撞准入裁决权 100% 归 `Mover`**。
3. **固定步根运动双阶段握手、空间变换与成对原子回滚契约（`MotionProgram`、`engine_mover::StepGraph` & `MoverUafCheckpoint`）**：
   - 简单覆盖动作走无状态 `MotionProgram`（游标与 `SimBlackboard` / `TrajectoryHistory` / `MovementModifier` 由 `MoverCheckpoint` 完整托管支持回滚）；
   - 完整有状态 UAF 求值图走 `StepGraph`：扫掠前 `propose(GraphStep) -> Option<GraphMove>` 在首个子片提议根运动并经全 3D `mesh_root_rot` 共轭（$R_{\text{world}} R_{\text{mount}} R_{\text{world}}^{-1}\Delta$）转换至 Mover 世界空间，扫掠与地面吸附（及步内 `RemainingMs` 退还）裁决后**每个固定子步精确调用一次** `resolve(ResolvedStep)` 逆变换回传真实碰撞接受位移 `accepted`、单步着地事件与含过去+未来及启停/急转分析的 `TrajectoryPrediction`，驱动 UAF 推进固定步双端点姿态（展示端通过 `UafInstance::interpolated_simulation_pose` 按 `display_alpha()` 最短弧 `nlerp`）与 `PoseHistory`；双向动力交互通过 `MoverComponent::drain_reactions()` 汇入 `PhysicsInputBuffer::impulses`，跨模块预测回滚统一使用原子校验的 `MoverUafCheckpoint`。

---

## 3. RHI、RDG 与去中心化渲染特性契约

### 3.1 窄编码器与数据导向帧提交包（`engine-rhi`）
- 上层渲染模块通过 `RenderEncoder`（光栅次级录制）与 `ImmediateEncoder`（单次计算/传输录制）发射命令，所有 Push Constants 通过栈内联 128 B `PushConstants::from_pod(&pc)` 零堆分配传递。
- `engine-rdg` 输出纯数据 `RhiFramePacket`，在入队前必须通过 `RhiFramePacket::prepare_submission()` 四项因果不变量校验（前向批次等待、外部内核合法回退、32 槽 Split-Event 配对、帧尾悬空 `AsyncCompute/Transfer` 强制汇合至最末 `Graphics` 批次）；在 `parallel_record_compute_batches` 折叠连续 Compute/Transfer 为 `ParallelSecondary` 前，必须对每个待折叠 Pass 先调用 `ResourceAuditFrame::audit_pass(queue, pass)` 以消除验证盲区。
- 多视口同帧录制契约：`RenderFrame::frame_slot` 由调用方按单调 RHI 提交计数 `submission_seq % MAX_FRAMES_IN_FLIGHT` 独立轮转并等待对应 `slot_in_flight_tl[frame_slot]`，禁止以 `frame_id % MAX_FRAMES_IN_FLIGHT` 推导槽位，避免同帧多视口踩踏 `WorkerCommandPools` 与主机映射 `frame_bufs`。

### 3.2 去中心化 `RenderSystem` 三阶段托管契约（`engine-render-core`）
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

- **跨特性零耦合资源协商**：特性 A 在 `request_resources` 中调用 `requests.request::<DemandToken>()`（底层栈内联 16 槽 `[TypeId; 16]` + 溢出 `Vec<TypeId>` 零堆分配 `DemandSet`，已彻底删除双轨 `LightingDemand` / `WorldGridDemand`），特性 B 或 `RayScene` 在 `is_enabled` / `record` 中通过 `ctx.has_demand::<DemandToken>()`（持有只读 `&DemandSet` 零克隆）按需激活生产者，无需硬编码枚举耦合。
- **管线与持久状态自治**：每个特性包通过 `ctx.gpu_scene.shared.features.get_or_init(|| ...)` 在设备共享 `FeatureStorage`（`TypeId` 索引）中懒加载私有管线集与持久缓冲，需要按视口隔离的状态（如自动曝光直方图 `ExposureState`）改用 `ctx.gpu_scene.viewport.features`；`GpuSceneCache` 的字段按生命周期分为 `shared` / `world` / `slots` / `viewport` 四层，特性包只能经这四个入口访问；跨特性按名共享持久 Compute Buffer 必须使用 `BufferKey<T>`（运行时强制断言 `TypeId::of::<T>()` 一致，尺寸/用途变更时自动重分配并受 32 帧 LRU GC 管理）。

### 3.3 纯 CPU 场景构建与无 UI 裁剪契约（`engine-runtime` / `engine-harness` / `citadel-studio`）
- `SceneBuilder<'a>` 通过内部 `BuildTarget::{Runtime(&mut EngineRuntime), Cpu(&mut CpuSceneContext)}` 统一服务实时运行与纯 CPU 离线管线；`ScenePackage::build_cpu` 仅初始化 `World + AssetRegistry + IoPool + WorkerPool`，`ScenePackage::cook_cells(&World, &AssetRegistry, ...)` 与 `--bake-dags` 全程零 Vulkan 设备/线程依赖。
- `engine-world::WaveCost` 为 `Schedule` 与 `WorldSystemGraph` 提供共享的自适应并行成本门控；所有代理实体句柄统一托管于 `World` 原生 `AgentRoster` 资源。
- `engine-harness` 承接全部无头评测与采集流程（`camera`、`benchmark`、`graphs::capture_system_graphs`、`capture::{run_shots, run_flicker_audit, run_video_capture}`），`citadel-studio` 的 `engine-ui` 为可选 Cargo Feature `ui`（`--no-default-features` 编译零 `gpui` 纯无头二进制）。

---

## 4. 全引擎开放式扩展注册表清单

引擎全面摒弃封闭硬编码枚举，所有扩展点均采用开放 ID + 运行时注册表：

| 扩展维度 | 开放标识 / Trait | 宿主注册表 | 内置/自定义分界规则 |
| :--- | :--- | :--- | :--- |
| **资产类别** | `trait Asset` | `AssetRegistry` | 任意 `'static + Send + Sync` 类型按 `TypeId` 动态建仓与独立变更游标 |
| **材质着色模型** | `ShadingModel(pub u16)` | `MaterialSchemaRegistry` | 内置 `0..=5`，插件自定义模型从 `FIRST_CUSTOM = 16` 起动态分配 |
| **延迟材质分箱** | `MaterialBinId(pub u8)` | `MaterialPassRegistry` | 内置 `0..=6` 共 7 个分箱，支持注入自定义 Compute 解析管线 |
| **角色运动模式** | `ModeId(pub u32)` / `MovementMode` | `MoverComponent::custom_modes` | 内置 `0..=4`，自定义模式 `>= 1024`（支持编译期 FNV-1a `ModeId::from_name`） |
| **动画状态与算子** | `AnimState(pub u32)` / `AnimOp` / `PoseTrait` | `ProgramRegistry` | 内置状态 `0..=10`，自定义 `>= 1024`；支持自定义 JSON 求值图节点与 StateTree 任务 |
| **可视化调试视图** | `DebugViewId(pub u32)` / `DebugViewDesc` | `debug_view_registry()` (`engine-telemetry`) | 内置 `0..=7`，任意 `render-*` 插件动态注册 `>= 8` 自定义视图并自动暴露到 UI/CLI |
| **编辑器控制命令** | `UiCommand::custom(cmd)` | `UiCommandRegistry` (`EnginePlugin`) | 14 类内置命令之外支持任意 `TypeId` 强类型命令处理器 |
| **编辑器工作台面板** | `PanelId(&'static str)` / `StudioPanel` | `launch_gpui_studio_with_panels` | 5 个内置面板之外支持宿主注入任意 GPUI 遥测面板 |
| **超分与光线重构** | `trait ReconstructionProvider` + `ExtensionRequest` | `EngineConfig::reconstruction_factory` | 无缝切换原生 GCS TAA 与外部 `render-ngx` DLAA/DLSS-SR/DLSS-RR |

---

## 5. CI 强制守护的 10 条模块边界铁律（`module_boundaries.rs`）

`crates/engine-runtime/tests/module_boundaries.rs` 在每次测试运行中解析 `cargo metadata --no-deps` 与源码目录，违反以下任一条即构建失败：

1. **禁止场景反向依赖**：任何 `engine-*` 或 `render-*` 包不得依赖任何 `scene-*` 包。
2. **禁止渲染特性横向互赖**：任何 `render-*` 包及 `engine-render-core` 不得依赖任何 `render-*` 包（仅允许在 `engine-runtime` 中统一组装）。
3. **核心渲染特性零 Vulkan 绑定与源码级零泄漏扫描**：所有通配 `render-*`（`render-ngx` 除外）生产依赖严禁包含 `engine-rhi-vulkan` 或 `ash`，源码严禁出现 `engine_rhi_vulkan`、`ash::vk`、`.gpu_scene.device`、`.gpu_scene.shared.device`、`.shared.device`、`GpuBuffer`、`GpuImage`、`cmd_pools`、`WorkerCommandPools`、`PipelinePool`、`SecondaryRecorder`；`engine-render-core/src/lib.rs` 严禁 `pub use engine_rhi_vulkan`（对外统一暴露不透明 `RenderBuffer` / `RenderImage` / `BufferRef` 与 `pub(crate) cmd_pools`），`engine-render-core/src/reconstruction.rs` 严禁导入 `engine_rhi_vulkan`（改用 `NativeDeviceHandle`），且 `engine-render-core` 零 `downcast_mut::<ResourceFrame>()`。
4. **UI 零引擎/零渲染器耦合**：`engine-ui` 在工作区内**唯独只能依赖 `engine-telemetry`**。
5. **Telemetry 极简底座**：`engine-telemetry` 在工作区内**只能依赖 `engine-core` 或 `engine-jobs`**。
6. **UAF 动画独立于物理与移动执行器**：`engine-uaf` 不得依赖 `engine-mover` 或 `engine-physics`。
7. **RDG 编译器零后端/零场景耦合（Cargo 级）**：`engine-rdg` 不得依赖 `engine-rhi-vulkan`、`ash`、`engine-render-core` 或 `engine-ui`。
8. **RDG 源码级零 Vulkan 导入扫描**：递归扫描 `crates/engine-rdg/src/**/*.rs`，严禁出现任何 `"engine_rhi_vulkan"` 或 `"ash::vk"` 引用。
9. **Baker 纯 CPU 无头铁律**：`engine-baker` 严禁依赖 `engine-ui`、`gpui`、`mp4`、`openh264`、`engine-runtime`、`engine-render-core`、`engine-rhi-vulkan` 或 `ash`。
10. **World 存储与执行器分离 & Harness 无 UI 铁律**：`engine-world` 不得依赖 `engine-physics`、`engine-mover`、`engine-uaf`、`engine-render-core`；`engine-harness` 不得依赖 `engine-ui` 或 `gpui`。
