# 全工作区架构、数据结构与接口契约深度重构审计报告（Architecture Audit）

本报告基于对当前工作区全部 **33 个 Crate 与 184 个 `.slang` 着色器文件**的逐行源码审计编写，聚焦**系统架构（Architecture）**、**数据结构与内存/显存布局（Data Structures）**、**接口契约与遗留半迁移（Interfaces & Contracts）**三大维度的真实技术债，并按 **P0 $\to$ P3**、**Batch 1A–4**、**Phase A–G** 与 **MegaGeometry + HLOD-on-CLOD Phase 0–5** 给出了完整的闭环落地记录。

> [!IMPORTANT]
> 执行以下任何重构或改进任务时，必须严格遵守工作区根目录 [`AGENTS.md`](../AGENTS.md) 的六条工程铁律：**确认全工作区 100% 相关实现与调用方迁移至新接口、彻底清除旧垫片与多余代码、通过全量验证、同步更新所有相关文档、推送至远端并清理本地无用编译缓存**。

---

## 一、P0 级高优缺陷（✅ Phase 0 已全部闭环修复）

### P0-1. ✅ 已修复：`engine-shader-build` 监控不存在的源码路径导致 Cargo 每次构建判定 `build.rs` 永久脏化
- **闭环改动**：
  1. 提炼零依赖 Layer 0 Crate [`crates/engine-gpu-abi`](../crates/engine-gpu-abi/) 作为跨 CPU/GPU 布局常量与 `dag_limits` 单源真值，彻底删除 `crates/engine-render-core/src/layout.rs` 及 `engine-shader-build/src/lib.rs`、`engine-render-core/build.rs` 的跨包 `#[path]` 源码偷渡；
  2. `emit_transitive_shader_watches` 拆分为 `collect_transitive_shader_watches` 并强制过滤仅对物理存在的源码文件（`path.is_file()`）输出 `cargo:rerun-if-changed=`，跳过 `OUT_DIR` 虚拟头文件（二次增量 `cargo check -p render-geometry` 实测 `0` 次 `build.rs` 重跑）；
  3. 修正 `ShaderTarget::output_stem` 使光栅阶段输出 `.spv`（不再覆写为 `.comp.spv`），并加固 `inject_per_primitive_ext` 对缺失目标 `Location` 或 `OpMemberDecorate` 返回显式错误阻断编译。

### P0-2. ✅ 已修复：多视口同帧录制槽位踩踏、并行次级录制绕过资源验证与瞬态 RT Pass 级别名断路
- **闭环改动**：
  1. **单调提交号驱动飞行槽**：`RenderFrame` 新增显式 `frame_slot: usize`，`RenderWorker` 改由单调 `submission_seq % MAX_FRAMES_IN_FLIGHT` 轮转并等待对应 `slot_in_flight_tl[frame_slot]`，彻底根除同帧多视口槽位踩踏；
  2. **并行录制零验证盲区**：在 `engine_rhi::ResourceAuditFrame` 新增 `audit_pass(queue, pass)` 并由 `engine_rhi_vulkan::ResourceFrame` 实现，`parallel_record_compute_batches` 在折叠为 `ParallelSecondary` 前逐 Pass 审计全部 `ComputeDispatchIndirect` / `CopyBuffer` / `FillBuffer` 句柄与字节区间；
  3. **瞬态 RT Pass 级区间反馈闭环**：`RenderSystemGraph::build_lifetime_plan` 统一将系统级 `product_intervals` 缩放至 256-tick 组锚定坐标系，帧末 `GpuSceneCache::update_transient_pools` 将 `ObservedPassLifetimes::image_intervals` 单调并集回填 `TransientTargetPool::observe_and_repack`（且 `label_rdg_resources` 不再覆写瞬态图规范名）。

### P0-3. ✅ 已修复：UAF 远景降频四元数未归一化插值、5 模式位移重定向与稀疏 `PoseHistory` 接线
- **闭环改动**：
  1. `display_pose` 全面切换至最短弧单位化 `nlerp_shortest`（半球符号对齐 `dot < 0` + 归一化），彻底根除大角度摆臂摆腿中间帧的肢体缩放畸变；
  2. `EvaluationGraph::try_advance_throttled_steady_state` 为稳态无信号变更的远景节流角色提供轻量时钟推进快路径，保留受击/着地/状态变迁零延迟唤醒契约；
  3. `SkeletonBankBinding` 预提取每骨 `retarget_modes` 与 `source_bind_translations`，在 FK `local_matrix` 中正式接入 5 模式 `TranslationRetargetMode::apply`；`PoseHistory` 新增稀疏 `Samples::Subset`（消费 `collected_bones` 同时保留 `foot_features()`）与平滑衰减 `root_bone_recovery_time_s` 根骨恢复。

### P0-4. ✅ 已修复：世界分区动态持久化、扇形流式源哈希、俯视流式审计、8 槽烘焙与 Arena 双重释放守护
- **闭环改动**：
  1. `WorldPartition`（`spawn_count` / `publish_rows` / `Build` / `persisted_custom_state`）完整恢复 `ChunkDelta::runtime_entities`（分配独立 `RUNTIME_PERSISTED_SOURCE_LAYER = 4` 防与 authored 槽 0 冲突）；
  2. `StreamPlan::quantized_hash` 纳入量化 `StreamingSource::forward` 航向/俯仰与 `sector_half_angle_rad`；
  3. `engine-harness/src/stream_report.rs::View::rendered` 引入极点参考上向量切换与 `normalize_or`，根除垂直俯仰 `NaN` 奇点；
  4. `engine-baker` 补齐第 8 槽 `displacement_tex` 并在 `WorkerPool` 上并行执行 `.vtex` 烘焙；`WorldMemoryArena` 新增 `allocated_bitmap` 强断言双重释放、释放递增 `version` 并提供 `block_payload` / `block_payload_mut` 保护 64 B 块头。

### P0-5. ✅ 已修复：`engine-vfx` 声明式特性空转与半透明粒子 O(N) GPU 深度排序
- **闭环改动**：
  1. `VfxWorld::tick_and_compile` 在视距外裁剪时同步推进 `fired_bursts` 与 `prev_origin` 防止靠近瞬间集中补发；新增 `spawn_attached_system` + `sync_attached_instances` 并接入 `engine-runtime/src/runtime/frame.rs`；完整实现 `VfxRenderer::Ribbon` 轨迹采样与 `SimSpace::Local` / `SimTarget::Stateless`（GPU 端按 `emitter_uid` 追踪实时局部变换）；
  2. 在 `niagara_sim.slang` 与 `render-effects/src/niagara.rs` 新增 `NiagaraAlphaPrefix` + 间接派发 `NiagaraAlphaScatter`，以 256 桶对数距离深度计数排序对 `AlphaBlend` 粒子按远到近无闪烁排序绘制。

---

## 二、P1 级架构与性能重构（✅ Phase 1 已全部闭环修复）

### P1-1. ✅ 已修复：消除静态最坏情况显存预分配（`meadow` 实测 VRAM 直降 **715.18 MiB / -41.4%**）
- **闭环改动**：
  1. **帧内可见性 & VSM 阴影队列全面瞬态化**：将 12 条帧内可见性中间队列与 5 条 VSM 阴影遍历/三角形队列从 `SharedGpuScratch` / `DynamicFrameBuffers` 迁入 `TransientBufferPool`（`buf::*` 类型键），与 Lighting/GI/Post 缓冲实现同帧物理别名复用（RTX 5070 实测 `meadow` 瞬态 Buffer 别名节省 **218.13 MiB**，VSM 模式达 **315.38 MiB**）；
  2. **体素砖块 & 曲面细分按需惰性启用**：`brick_vis/soft_pass1/2_buf` 启动仅挂载 64 B 共享哑缓冲，仅当场景含体素资产（`has_voxel_bricks()`）时按需分配（为 `meadow` 立省 136 MiB）；Brick 与 Tessellation Pass 按 `has_voxel_bricks()` / `has_tessellation()` 门控跳过；
  3. **`.ndag` 流式页池 8×32 MiB 按需分 Bank**：在 `engine-gpu-abi` 新增 `GEOM_STREAM_BANK_PAGES = 256`，将 `CameraPacket.stream_addresses: [u64; 8]` 尾挂至 `CameraPacket`（保持 `GpuCamera` 精确 880 B 零 ABI 破坏），`GeometryStreamingSystem` 启动零分配、按需增长 32 MiB Bank（`meadow` 仅占 `64 MiB`，`afterlight` 按需升至 `224 MiB`）；
  4. **动态扩容与 Compute 缓冲 LRU 回收**：`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 起按 $2\times$ 扩容并延迟回收旧缓冲；`FrameRenderTargets::compute_buffers` 升级为 `CachedComputeBuffer`，支持尺寸变更自动重分配与 32 帧未访问 LRU 自动 GC。
  - **真机验收（RTX 5070, 1280×720, `--validate-resources`）**：`meadow` live VRAM 从 P0 基线 `1726.92 MiB` 降至 **`1011.74 MiB`**（`-715.18 MiB`），`meadow`/`afterlight`/`afterlight-combat`/`meadow --shadows vsm` 全部 **`faults: 0`** 且队列 `overflow = 0`。

### P1-2. ✅ 已修复：`engine-jobs` Chase-Lev 本地工作窃取激活、I/O 累计配额与 `Mp4VideoRecorder` 流式落盘
- **闭环改动**：
  1. 在 `WorkerPool` 引入线程局部 `ActiveWorker` 与 RAII `WorkerThreadGuard`，通过 `enqueue_local_or_global` / `enqueue_batch_local_or_global` 将 Worker 线程派生的 `High`/`Normal` 子任务及 `ScopedJobGraph` / `PendingJob` 解锁后继直接推入本地 Chase-Lev LIFO 队列，嵌套协助 `pop_for_nested` 优先弹本地 LIFO，并删除废弃 `enqueue_global`；重构 `parallel_for_with_priority` 为栈上 `AtomicUsize` 游标无装箱分块窃取（单测断言 `pool.stats().stolen_jobs > 0`）；
  2. `IoContext::read_range` 改为累计追踪已读字节数（`self.bytes.checked_add(len) <= self.permit.bytes`），杜绝多次分段读绕过配额；
  3. `Mp4VideoRecorder` 改为首帧延迟打开 `Mp4Writer<BufWriter<File>>`，每帧 `push_rgba8_frame` 编码后直接流式写盘（$O(1)$ 常驻内存）。

### P1-3. ✅ 已修复：收敛双轨调度 `WaveCost`、`World` 原生 `AgentRoster`、纯 CPU `CpuSceneContext` 与无 UI 裁剪构建
- **闭环改动**：
  1. 在 `engine-world` 提炼统一 `WaveCost` 并接入 `Schedule::run_typed_region` 自适应并行门控，`WorldSystemGraph` 复用同一 `engine_world::WaveCost`；将 `EngineRuntime` 旁路 `agent_ids: Vec<EntityId>` 收敛为 `World` 原生 `AgentRoster` 资源；
  2. 为 `SceneBuilder` 引入 `BuildTarget::{Runtime, Cpu}` 与纯 CPU `CpuSceneContext`（`ScenePackage::build_cpu` + `cook_cells(&World, &AssetRegistry, ...)`），使 `citadel-studio --bake-dags` 与 `--cook-cells` 实现 **100% 零 Vulkan / 零 GPU 线程**无头运行；
  3. 将 `camera`、`benchmark`（含 `stats`/`report`）、`graphs::capture_system_graphs` 与 `capture`（含 `audit`）下沉至 `engine-harness`，`citadel-studio` 的 `engine-ui` 改为可选 feature `ui`（通过 `cargo clippy -p citadel-studio --no-default-features -- -D warnings` 零警告校验）。

### P1-4. ✅ 已修复：`QueryWorld` 动态刚体子步外推、移动平台基底跟随与 3D LWC 静/动 QBVH 原点解耦
- **闭环改动**：
  1. `next_origin` 扩展至三维 128 m 量化；`QueryWorld` 拆分动态 `origin`（128 m/256 m 量化）与静态 `static_origin`（4 km 宽容阈值 `STATIC_ORIGIN_REBASE_THRESHOLD_M`），跨 128 m 边界零静态 QBVH 重平衡尖峰；
  2. `QueryWorld` 为高速 `Dynamic` 刚体按 `linvel`/`angvel` 预计算每固定子步外推包络（`apply_dynamic_extrapolation_for`），消除高速碰撞 1 帧滞后；
  3. 在 `PhysicsSceneQuery` 新增 `support_delta` / `support_delta_at`，`MoverComponent::apply_support_carry` 在接地时自动继承移动/旋转运动学与动态平台的单步刚体位移与偏航角增量（含顶棚扫掠防穿透且不污染角色自主速度）。

---

## 三、P2 级模块化隔离、数据结构瘦身与着色器去重（✅ Phase 2 已全部闭环修复）

### P2-1. ✅ 已修复：闭合 `engine-rhi` 抽象与 Layer 2 → Layer 3 零 Vulkan 泄漏边界加固
- **闭环改动**：
  1. 在 `engine-rhi` 提炼 `RhiPipelineBuilder` trait（由 `engine_rhi_vulkan::pipelines::PipelinePool` 实现）、扩展 `ResourceAuditFrame` 新增 `audit_sampled_slot` 与 `audit_device_address` 消除 `engine-render-core` 内全部 6 处 `downcast_mut::<ResourceFrame>()`，并引入不透明 `NativeDeviceHandle` 彻底移除 `engine-render-core/src/reconstruction.rs` 对 `VulkanDevice` / `engine_rhi_vulkan` 的依赖；
  2. 为 `engine-render-core` 新增不透明 `SecondaryRenderEncoder<'a>` 与 `GpuSceneCache::{capabilities, supports_mesh_shader, supports_ray_queries}`，将全部 `render-*`（`render-ngx` 除外）彻底剥离 `.gpu_scene.device`、`GpuBuffer::new`、`PipelinePool` 与 `SecondaryRecorder`；`engine-render-core` 作为 Layer 2 Vulkan 持久资源托管层保留与 `engine-rhi-vulkan` 的具体缓冲/绑定封装，而 Layer 2→Layer 3 及 `reconstruction.rs` 边界实现 100% 抽象闭合；
  3. 加固 `crates/engine-runtime/tests/module_boundaries.rs`：将硬编码 7 个渲染包名升级为通配规则 `name.starts_with("render-") && name != "render-ngx"`，并新增源码级扫描测试 `render_features_and_reconstruction_have_zero_vulkan_leaks` 永久锁死零泄漏红线。

### P2-2. ✅ 已修复：粒子 64 B 瘦身、UAF 扁平动作库零分配化与 `World`/资产精细化
- **闭环改动**：
  1. **`GpuVfxParticle` 208 B → 64 B（65K 粒子池 `13.0 MiB → 4.0 MiB`）与间接模拟派发**：将 128 B 发射器常量从逐粒子拷贝改为 1,024 槽持久 GPU 发射器表（256 KiB，FIFO 固定+环形分配，同工作组 LWC 偏移与帧散射），引入 Ping-Pong 存活索引表与 `cs_finalize_sim_args` + `DispatchSize::Indirect` 消除空闲/轻量场景下的 65,536 线程全池盲扫及 180 帧硬编码驻留；`VfxWorld` 实例管理升级为 $O(1)$ 代际槽位表；
  2. **`MotionBank` 扁平化与 UAF 热路径零分配**：去除 `MotionPose::rotations: Vec<Quat>`（改为 `Copy`）并压平为单一连续 `MotionBank::pose_rotations: Box<[Quat]>`；新增轻量 `UafInstance::new_layer` 消除 `BlendStack` 子层冗余 `PoseHistory`/`palette` 分配；`Chooser::RandomWeighted`、`EvaluationVm::sources_scratch`、`ProgramState::effects_scratch` 与 `UafModuleInstance` 均完成零分配化；
  3. **`World` 流式与 ECS/资产精细化**：`StreamPlan::quantized_hash` 零拷贝接受基础/瞬态流式源使 `can_skip` 零分配返回，HLOD 未就绪查询改用可复用排序二分 `unready_scratch: Vec<(i32, i32)>` 替代稠密 `w * h` 网格；`SparseSet<T>` 与 `SparseStorage::attached_counts` 升级为 256 槽二级页表消除高实体索引稀疏空洞；`Table::contention_mask` 升级为 256-bit `PageContentionMask` + `active` 原子计数消除 `> 64` 系统槽位别名，并补齐 `Packed::last_added` 与精确行级 `PageView::matching_indices()`；`TextureAsset` 新增惰性 `OnceLock<u32>` `crc32()` 缓存；`dag_paging/pack.rs` 实现页内跨相邻 Meshlet 滑窗边界顶点去重（零格式/零着色器变更）；`dag_bvh/ray_grid.rs` 改用稀疏 `BoneVotes` 修复骨骼索引 `>= 12` 被钳制折叠至 11 号骨骼的缺陷。

### P2-3. ✅ 已修复：Slang 着色器三处公共算法去重与 SPIR-V Push Constant 编译期反射校验
- **闭环改动**：
  1. 提取共享 `shaders/soft_rast_24_8.slang`（统一 `cluster_soft_rast`、`cluster_tess_rast`、`tess_patch_rasterize` 三处 24.8 定点光栅化器）、`shaders/work_distribute_32.slang`（统一 32 线程 Hillis-Steele 工作重分配器）、`shaders/noise.slang`（收敛 5 处手写 2D/3D Hash/FBM/CurlNoise）并将重复的 SSR 二次步进追踪器合并入 `shaders/reflections_common.slang`；
  2. 在 `engine-shader-build` 新增 `reflect_push_constant_bytes` 直接从编译期 SPIR-V 反射 `PushConstant` 字节长度、强制断言 `<= 128 B` 并导出 `<SYM>_PUSH_BYTES` 常量；将 `render-lighting/src/{world_grid.rs, direct.rs}` 全部裸 `&[u64; 2..3]` 替换为具名 `#[repr(C)]` 结构体并绑定编译期 `size_of == *_PUSH_BYTES` 断言。

---

## 四、P3 级演进（✅ 已全部闭环：跨硬件对称光追、四层 `GpuSceneCache` 拆解与场景示范优化）

### P3-1. ✅ 已修复：拆解 65+ 字段 `GpuSceneCache` 上帝对象
- **闭环改动**：`GpuSceneCache` 按真实生命周期拆为 `shared: RenderDeviceShared`（设备/bindless/管线注册表/设备共享 `FeatureStorage`/延迟删除/细分表/光学 LUT）、`world: GpuWorldScene`（RayScene/SVT/RVT/`.ndag` 流式/持久表/空间哈希/统计）、`slots: InFlightSlotPool`（帧缓冲环/上传版本/`N-2` 回读）与 `viewport: RenderViewport`（取代旧 `ViewportState`，新增视口隔离 `FeatureStorage`，`ExposureState` 迁入）。视口切换由 5 次逐字段 `mem::swap` 简化为整体 `RenderViewport` 交换；全部 `render-*`、`engine-runtime` 共 218 处字段访问按编译器诊断精确迁移，零兼容层；`module_boundaries.rs` 进一步禁止 `.shared.device` 泄漏到特性包。

### P3-2. ✅ 已修复：`PersistentRayPool` 统一赋能标准 KHR 光追路径
- **闭环改动**：`prepare_standard_khr` 改为复用 `self.persistent`（`begin_frame` / `emit_dynamic[_animated]` / `sync_static_pages` / `flush_to_gpu` + `RayTopLevel::prepare_from_gpu_buffer` 跨槽 `ALLOW_UPDATE` Refit），静态页不再每帧 CPU 全量拼装；补齐 `NaniteAssemblyAsset` 部件展开；蒙皮动态体经新增 `skin_mesh_positions` CPU 线性蒙皮后由 `ensure_or_refit_dynamic` 原地 Refit，动态 BLAS 自带表面属性缓冲；`KhrBlasPool` 新增 `static_blas_map` 直接喂给持久池。仅旧 KHR 路径使用的 CPU `Instances` 拼装器与 `Slot::bindings` 已删除。

### P3-3. ✅ 已修复：游离模块闭环（`StateStream` 删除 / `SpatialHashSceneIndex` 增量接线）
- **闭环改动**：全仓零生产调用的 `engine-world/src/state_stream.rs` 删除（展示插值由 `PreviousTransform`/Mover/UAF 承担）；删除每帧清空重插的 `sync_spatial_culling`，改为按 `dirty_patches` $O(\text{脏槽})$ 增量 `upsert/remove`，并用 `cull_multi_view` 驱动 `.ndag` 视锥预取（新增 `mesh_dag_handles` 密集表），常驻 HLOD 页不再周期性全扫描；新增单测验证增量结果与全量重建一致。

### P3-4. ✅ 已修复：场景层最佳实践与 PCG 边缘死区
- **闭环改动**：新增 `World::set_visible` / `is_visible`；`scene-meadow` 全部季节道具与晾衣改用它，删除“地下 `-45/-40 m` + `0.001` 缩放”伪隐藏；约 650 株草丛从 ECS 实体改为一个 `FastGeoPage`（Data Layer `MeadowGrass`，12 骨 GPU 风场蒙皮），删除 `InteractiveGrass` 与 CPU 逐帧变换循环；踩踏改为 `GpuRvtStamp::grass_trample` + 顶点阶段 `rvtSampleFoliageTrample`；冬季以 `DataLayerState::Loaded` O(1) 卸载草地。`engine-procgen/src/biome.rs` 以逐候选确定性 RNG + 3×3 三级边界分解取代 `1.0 m` 死区，跨缝零 Poisson 违例。
- **实测（RTX 5070，Release，`--validate-resources`）**：`meadow` 实体 **209**（FastGeo 641 实例），**197.7 FPS**（P2 时 186.9）；`afterlight` **93.0 FPS**（P2 时 85.4）；`afterlight-combat` **145.4 FPS**；三场景 `faults: 0`、`overflow_frames = 0`。

---

## 五、重构优先级执行矩阵总览

| 阶段 | 核心目标 | 主要涉及模块 | 验收指标 |
| :---: | :--- | :--- | :--- |
| **Phase 0 (P0)** ✅ | 构建缓存修复、多视口/并行录制验证闭环、UAF `nlerp` & 重定向接线、持久化/流式/烘焙/VFX 断路修复 | `engine-gpu-abi`, `engine-shader-build`, `engine-render-core`, `engine-rhi-vulkan`, `engine-uaf`, `engine-world`, `engine-vfx`, `engine-baker`, `engine-harness` | 二次增量构建 0 重编 `build.rs`；多视口 & `--validate-resources` `faults: 0`；全套新增单测通过 |
| **Phase 1 (P1)** ✅ | 显存按需瞬态化、Chase-Lev 本地窃取激活、纯 CPU 无头烘焙解耦、`AgentRoster`/`WaveCost` 统一、物理子步外推与平台跟随 | `engine-gpu-abi`, `engine-render-core`, `render-geometry`, `render-shadow`, `engine-jobs`, `engine-world`, `engine-runtime`, `engine-physics`, `engine-mover`, `engine-harness`, `citadel-studio` | `meadow` live VRAM 直降 **715.18 MiB**（`1726.92 -> 1011.74 MiB`）；VSM 瞬态别名省 `315.38 MiB`；纯 CPU `--bake-dags`/`--cook-cells` 与 `--no-default-features` 零 UI 构建通过；`stolen_jobs > 0`；全场景 `faults: 0` |
| **Phase 2 (P2)** ✅ | Layer 2→3 零 Vulkan 边界闭合、粒子 64 B + 间接派发瘦身、UAF/`MotionBank`/ECS/资产精细化、Slang 去重与 SPIR-V Push 反射校验 | `engine-rhi`, `engine-rhi-vulkan`, `engine-render-core`, `engine-shader-build`, `engine-vfx`, `render-effects`, `engine-uaf`, `engine-world`, `engine-assets`, `render-geometry`, `render-lighting`, `shaders/*` | `module_boundaries` 源码级零 Vulkan 泄漏扫描通过；粒子池 `13.0 → 4.0 MiB` + 间接派发；UAF/流式热路径零堆分配；全场景真机 `faults: 0` |
| **Phase 3 (P3)** ✅ | `GpuSceneCache` 四层拆解、KHR 光追对等化、`StateStream` 删除/`SpatialHash` 增量闭环与场景 GPU 实例化 | `engine-render-core`, `render-*`, `engine-runtime`, `engine-world`, `scene-meadow`, `engine-procgen`, `shaders/*` | KHR 路径支持 Assembly + 蒙皮 Refit + GPU TLAS 压紧；`meadow` 草地 CPU 更新归零（实体 209，197.7 FPS）；三场景真机 `faults: 0` |
| **Batch 1A** ✅ | `GpuSystemGraph` 线性 Arena 跨帧复用、RT `Arc<RenderColumns>` 静态页缓存与 `sync_*` 复用、16 槽栈内联 `DemandSet`、开放 `DebugViewId` + `DebugViewRegistry` | `engine-rdg`, `engine-render-core`, `engine-telemetry`, `engine-ui`, `render-*`, `engine-runtime` | 消除每帧 RDG/RT/Demand 堆分配并移除封闭调试视图枚举，双场景 `faults: 0` |
| **Batch 1B** ✅ | GPU C-ABI 64 B 缓存行紧缩（`GpuVoxelBrick` `48→32B`、`GpuBvhNode` `80→64B`、`GpuMeshlet` `96→64B`、`GpuDrawInstance` `112→96B`、`GpuInstancePatch` `128→100B`）与 `.ndag` v13 | `engine-gpu-abi`, `engine-shader-build`, `engine-assets`, `engine-render-core`, `shaders/*` | 全 25 项 C-ABI `size_of`/`offset_of!` 编译期锁定、18 个着色器同步更新，双场景 `faults: 0` |
| **Batch 2** ✅ | `EntityLocation` `48→32B`、16B 线性字节带 `Commands`、`StoragePolicy::Sparse` 全链路对称、`SweepHit` 表面法线 & `DynamicBodySample`、冷 CPU 网格释放、强类型 `WorldSystemGraph`、`engine-render-core` 零 Vulkan 公共 API | `engine-core`, `engine-world`, `engine-physics`, `engine-assets`, `engine-render-core`, `engine-runtime`, `render-*` | `module_boundaries` 强化 `GpuBuffer`/`GpuImage`/`cmd_pools`/`pub use engine_rhi_vulkan` 零泄漏守护，双场景 `faults: 0` |
| **Batch 3** ✅ | UE6 `Mover` 步内 `RemainingMs` 退还、可插拔 `MovementTransition`、`InstantMovementEffect` / `MovementModifier`（含层级 `GameplayTag` 取消与 `StanceModifier`）/ `SimBlackboard`、离地平台动量继承、`ChaosMover` 反作用冲量、2.0 s `TrajectoryHistory` + 模式推演 + `TrajectoryAnalysis`、全 3D `mesh_root_rot` 共轭与 `MoverUafCheckpoint` | `engine-core`, `engine-mover`, `engine-uaf`, `engine-runtime` | 稳态零堆 `ReportStorage`；16 项 `engine-mover` 单测与 43 项 `engine-runtime` 单测全过，双场景 `faults: 0` |
| **Batch 4** ✅ | UE6 `UAFWarping` 三件套（`OffsetRootBone`/`Steering`/`StrafeWarping`）、`BlendStack` `N=4` 溢出 `DeadBlend` 折叠、命名运行时 `InjectionSite`、多列 `ChooserTable` + `ContinuingPoseBiasCurve` + 对称双人 `InteractionAlignment`、`UAFMass` 远景 16 相位桶 `SkinMatrices` 切片别名共享 | `engine-uaf`, `engine-runtime` | 全工作区 Clippy（含 `--no-default-features`）零警告、`module_boundaries` 与全部单测/文档内嵌 JSON 校验全过；三场景真机 `faults: 0` |
| **Phase A** ✅ (`47cc8c7`) | 全仓死代码清扫与空转路径激活：删除 `GpuCamera` (`880→864B`) / `GpuAssemblyPart` (`80→64B`) / `GpuVsmFrame` (`192→176B`) 未读 ABI 字段、删除废弃 `FarFieldTlas`（同步修复 KHR 远距剔除漏项）、删除冗余 `interpolated_simulation_pose` 与 `AgentCheckpoint`、清扫 `engine-procgen` 遗留 Kovir 生成器并接入 `scene-meadow` 实时 `HiGenRuntime`、静态网格启用 `ReleaseAfterGpuUpload`、Mover 消费 `SweepHit::{started_penetrating, surface_normal}`、`UAFMass` 阈值对齐与遥测暴露 | `engine-shader-build`, `engine-render-core`, `engine-uaf`, `engine-mover`, `engine-procgen`, `engine-harness`, `scene-meadow`, `scene-afterlight` | `meadow` `HiGen / FastGeo : enabled=true resident_cells=20 placements=461`；`afterlight` `UAF publication : aliased=46.4/f`；三场景 `faults: 0` |
| **Phase B** ✅ (`b526b98`) | 拆分零 Vulkan / 零 World 渲染公共接口包 **`engine-render-api`**（`exposure` / `config` / `products` / `paging` / `atmosphere` / `vt` / `rvt` / `abi` / `reconstruction`），`scene-meadow` 彻底迁离 `engine-render-core` | `engine-render-api`, `engine-render-core`, `scene-meadow`, `engine-runtime` | `engine-render-api` 14/14 单测通过，CI 边界测试禁止 `engine-render-api` 引入 Vulkan / `engine-world` / `render-*` |
| **Phase C** ✅ (`1c1ca9c`) | 统一静态世界层：将全部 `static_scene`（含 `.rpack`、聚合与 HLOD 归约缓存）从 `engine-render-core` 迁入 `engine-world` 与 `FastGeo` 合并，移除 `engine-render-core` 冗余 `postcard` 生产依赖 | `engine-gpu-abi`, `engine-assets`, `engine-world`, `engine-render-core`, `engine-runtime`, `engine-harness`, `citadel-studio` | `engine-world` 97/97、`engine-render-core` 78/78 单测通过，世界层与渲染层职责彻底闭合 |
| **Phase D** ✅ (`3758646`) | 强类型 `BlackboardSlot` + 写声明运行时校验（清除 `RenderBlackboard` 8 个特性私有字段）、开放式 `WorldExtractor` + `SnapshotExtensions`、`RhiDevice`/`RhiBuffer`/`RhiImage` + `MockRhiDevice` 闭合 `engine-render-core/src/{resources,signals}.rs` 零 Vulkan 导入 | `engine-rhi`, `engine-rhi-vulkan`, `engine-render-api`, `engine-render-core`, `render-{lighting,effects,post}`, `engine-runtime` | `engine-rhi` 6/6、`engine-render-api` 15/15、`engine-render-core` 78/78 全部通过；边界测试永久锁定 `resources`/`signals`/`blackboard`/`reconstruction` 零 Vulkan 导入 |
| **Phase E** ✅ (`9c081cd`) | 拆分纯 CPU 零 GPU 仿真与场景构建包 **`engine-sim`**（`SceneHost`/`SceneBuilder`/`CpuSceneContext`/`WorldSystemGraph`+`BuiltinStep`/`WorldExtractor`/`HiGenRuntime`），`scene-afterlight` 与 `scene-meadow` 彻底迁离 `engine-runtime`；瘦身 `citadel-studio` 生产依赖（移除未用 `image`、`crossbeam-channel` 归入 `ui` feature、测试依赖下沉 `[dev-dependencies]`）；`module_boundaries.rs` 升级为**全传递依赖闭包零 GPU 断言** | `engine-sim`, `engine-runtime`, `scene-afterlight`, `scene-meadow`, `citadel-studio` | `engine-sim` 28/28、`engine-runtime` 16/16、传递零 GPU 边界测试 3/3 全通过，修改渲染器/着色器时场景包零重编 |
| **Phase F** ✅ (`79d7bc3`) | 修复 `engine-shader-build` 偏移量单测（`GpuCamera::atmosphere_bda == 824`）、全工作区 **558 lib 单测 + 3 边界测试**与双特征 Clippy 零警告门禁、三场景 Release 真机 `--validate-resources` 终验、全套全局文档同步 33-Crate 拓扑与清理本地无用编译缓存 | `engine-shader-build`, `AGENTS.md`, `README.md`, `docs/*` | RTX 5070 `--validate-resources` 实测：`meadow` (`36,207` refs)、`afterlight` (`243,544` refs)、`afterlight-combat` (`219,594` refs) 全部 **`live: 0, faults: 0`** 且 `overflow_frames = 0` |
| **Phase G** ✅ (`a176e89`..`1111ec8`) | ① 修复 `afterlight` 人物阴影缺失：`PersistentRayPool::RAY_DYN_RESERVED` `16,384→65,536`、角色优先按距相机由近及远发射与 `ray_dyn_instances` 溢出遥测；② 修复 Niagara VFX 动态点光源丢失（`DynamicLightPacket` via `SnapshotExtensions`）、删除 `RenderScene.{vfx,rvt}` 重复克隆与 `engine-render-core -> engine-vfx` 依赖、接线 `declare_transient_image` 黑板查询并清扫死字段/死依赖；③ 全 9 跨特性信号接入 `BlackboardSlot`（含 `ALLOWED_WRITERS`）写审计并落地生产 `VulkanRhiDevice` 接管 `RenderDeviceShared::rhi`；④ 彻底剥离 `engine-render-core` 与全 `render-*` 子树对 `engine-world` 的依赖（静态页 DTO 归 `engine-assets::static_page`、`RenderSnapshot` 归 `engine-render-api::snapshot`、`ExtractionCache` 归 `engine-sim::extract`）；⑤ 抽出完整纯 CPU `engine-sim::SimRuntime` 与 `StudioState`、升级全生命周期 `EnginePlugin::{build_render, build}` 并收窄 `engine-harness` 门面（移除 `engine-uaf`/`engine-assets`/`engine-render-core` 直连） | `engine-assets`, `engine-world`, `engine-rhi-vulkan`, `engine-render-api`, `engine-render-core`, `render-{denoise,effects,lighting,post}`, `engine-sim`, `engine-runtime`, `engine-harness`, `citadel-studio`, `AGENTS.md`, `docs/*` | 双特征 Clippy 零警告、全仓 **566 tests passed**（含纯 CPU `SimRuntime` 多帧仿真单测与 13 条 CI 传递边界测试）；RTX 5070 Release `--validate-resources` 实测：`meadow` **187.4 FPS**（`36,207` refs）、`afterlight` **82.5 FPS**（`Ray TLAS dyn` peak `37,742 / 65,536`, **`dropped 0`**, `243,555` refs）、`afterlight-combat` **150.4 FPS**（`219,594` refs）三场景全部 **`live: 0, faults: 0`** 且 `overflow_frames = 0` |
| **MegaGeometry + HLOD-on-CLOD (Phase 0–5)** ✅ (`8f7e290`..`468a48d`) | ① **Phase 0**：零竞态固定偏移小网格共享 64 KiB `RootPage` 子分配器（`shared_root.rs`）、远景 HLOD 代理全量入簇（`StaticScene` archive v4 `PROXY_HLOD | DAG_ELIGIBLE`）并接入 Cluster RVT 植被踩踏，废除独立传统索引 HLOD 管线；② **Phase 1**：补齐 `VK_NV_cluster_acceleration_structure` rev 4 全原语（`BUILD_TRIANGLE_CLUSTER`、`IMPLICIT_DESTINATIONS`、`COMPUTE_SIZES`、`MOVE_OBJECTS`、间接 `count_address`）与 `VK_NV_partitioned_acceleration_structure` rev 1 (`PtlasTopLevel`)；③ **Phase 2**：与 `.ndag` 锁步的 Per-Page CLAS 紧缩池（`ClasPagePool`，零 `immediate_submit`、best-fit slab 复用）、GPU `.ndag` Cluster-BLAS 池（`DagBlasPool`）、零拷贝 `.ndag` 光追命中（`row.batch == 0`）、体素树粗三角保底切面常驻（Voxel-to-Triangle BFS Pin）并彻底删除 `RT01` `.rtpl` 磁盘缓存；④ **Phase 3**：3 档 GPU-Driven CLOD Cluster-BLAS（`< 35 m / 35..100 m / >= 100 m`，16 m 量化锚点保 Refit 稳定）+ 360° `< 40 m` 近场预取；⑤ **Phase 4**：Per-Page `PAGE_FLAG_HAS_SKIN` 模板预编译与统一蒙皮/风场 `DeformedMegaPool`（每角色仅 1 个 TLAS 实例，近场风场优先 + 45..140 m `RootPage` 粗切面，删除 `cluster_templates.rs`/`rigid_parts`/`skinned.rs`/`wind.rs`/`ray_skin.slang`/`mega/shared.rs`/`ClusterRange`/`GeometryInput`）；⑥ **Phase 5**：单份常驻原地 **PTLAS**（128 m 空间分区 + `PTLAS_PARTITION_GLOBAL` 动态分区 + `cs_ptlas_emit`）与双级回退（`NRE_DISABLE_PTLAS=1` KHR TLAS Refit、`NRE_FORCE_KHR_RAY=1` 全厂商 KHR BLAS+TLAS） | `engine-core`, `engine-assets`, `engine-baker`, `engine-world`, `engine-rhi-vulkan`, `engine-render-core`, `render-geometry`, `scene-afterlight`, `scene-meadow`, `shaders/*`, `AGENTS.md`, `README.md`, `docs/*` | 双特征 Clippy 零警告、全仓 **579 tests passed**（含 3 条 CI 边界测试、15 项 UAF 文档 JSON 测试与 389 项 `optical_shader_contracts` ABI 契约）；RTX 5070 Release 实测：`afterlight` `Ray TLAS dyn` peak `37,742 → 8,498`（`-77.5%`）、`RayTracing` VRAM `680.82 → 507.22 MiB`（`-173.6 MiB`）、`--validate-resources` 吞吐 `40.7 → 60.5 FPS`（`+48.6%`，无校验基准 **`77.0 FPS`**，`meadow` **`191.3 FPS`**，`afterlight-combat` **`128.2 FPS`**），PTLAS / `NRE_DISABLE_PTLAS=1` / `NRE_FORCE_KHR_RAY=1` 三种模式全场景 **`faults: 0`** 且静帧目视零伪影 |
| **全仓空转修复与死代码清扫（Audit Cleanup Pass）** ✅ | ① **修复 15 项静默失效/热路径空转缺陷**：修复 `HiGenScheduler` 跨区块 XOR 种子破坏 `3×3` Poisson 无缝拼接、修复 `archive::streaming::prepare` 覆写 GPU 5 帧 HLOD 驻留位（新增正交 `cold_archive_pages`）、接线 `FastGeo` `max_draw_distance_m` 距离剔除与 `has_fast_geo_wind()` 风场激活、修复 `niagara_sim.slang` 3D 漩涡轴与吸引子半径、将 `prod::NiagaraVfx` 纳入 `ASYNC_COMPUTE_PRODUCTS`、修复 `ParallelSecondary` Sync2 屏障统计漏计、修复 Studio UI `SetEnvironment` 逐字段差分与 `wind_override`/`cloud_override`、`SetShadowsEnabled` 自动重开阴影、`ReloadShaders` 去除永久 `capture_graph` 管线停顿、`StudioControlState` 真实状态同步、`citadel-studio` 实时视口抖动/投影宽高、`engine-harness` `--shots` 禁用 `use_scene_camera` 抢占，并修复 `engine-sim` 独立编译缺失 `engine-telemetry/bridge` 特性；② **清除 12 项迁移残留与全仓 0 调用死代码**：`RayGeometry`/`DeformedPoseHeader` 从 `48→32 B`（删 `dynamic_normals` 与死 Mode 2）、`FilterPush` 从 `80→72 B` 零填充、移除 `VsmResources::mapping_buf`、`AssetRegistry` 全局无类型写锁日志、`HlodLayerType`（`NREHLOD` v5）、`PROXY_LAYER`/`LIGHT_INFINITE`/`TERRAIN_TRADITIONAL`、`VehicleTrafficState`/`bg_phase`、两处每帧空转 `UafModuleInstance` 循环、`BuiltinStep::BoneQueries`、`engine-world` 重复 `crc32fast` 依赖与 `engine-runtime` 未使用 `engine-render-api` 依赖，并提升 HLOD 合并上限至 `32,768` 三角、`meadow` 静态地标改用 `spawn_dag_mesh` | 全工作区 24 个 Crate + 7 个 `.slang` 着色器 + 全套文档 | 双特征 Clippy 零警告、`module_boundaries` 3/3、全工作区单测 + 15 项 UAF 文档 JSON 测试 + `optical_shader_contracts` 全通过；RTX 5070 Release `--validate-resources` 实测：`meadow`（`46,820` refs，`176.9 FPS`，`DirtyPatches 13/f`）、`afterlight`（`394,969` refs，GPU 5 帧 HLOD 预热正式激活 `hlod_warmup_held=4848`）、`afterlight-combat`（`247,309` refs，`108.6 FPS`）三场景全部 **`live: 0, faults: 0`**、`overflow_frames = 0`，静帧目视零伪影 |
