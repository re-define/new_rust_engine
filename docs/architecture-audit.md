# 全工作区架构、数据结构与接口契约深度重构审计报告（Architecture Audit）

本报告基于对当前工作区全部 **30 个 Crate（502 个 `.rs` 源文件）与 179 个 `.slang` 着色器文件**的逐行源码审计编写，聚焦**系统架构（Architecture）**、**数据结构与内存/显存布局（Data Structures）**、**接口契约与遗留半迁移（Interfaces & Contracts）**三大维度的真实技术债，并按 **P0 $\to$ P3** 给出可落地的重构路线图。

> [!IMPORTANT]
> 执行以下任何重构或改进任务时，必须严格遵守工作区根目录 [`agent.md`](../agent.md) 的六条工程铁律：**确认全工作区 100% 相关实现与调用方迁移至新接口、彻底清除旧垫片与多余代码、通过全量验证、同步更新所有相关文档并推送至远端**。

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

## 三、P2 级模块化隔离、数据结构瘦身与着色器去重

### P2-1. 彻底闭合 `engine-rhi` 抽象以移除 `engine-render-core` 对 `engine-rhi-vulkan` 的生产依赖
- **精确位置**：`crates/engine-render-core/Cargo.toml:14`、`src/lib.rs:42`、`src/context.rs:14, 415-446`、`src/pipeline_registry.rs:13, 108-115`、`src/reconstruction.rs:74`、`src/systems.rs:629`；`crates/render-effects/src/niagara.rs:89`；`crates/engine-runtime/tests/module_boundaries.rs:48, 61-67`。
- **重构方案**：
  1. 在 `engine-rhi` 中提炼 `RhiDevice` 与 `SecondaryPool` trait，令 `PipelineRegistry::compile_graphics_batch` 直接接收 `engine-rhi` 已有的 `GraphicsPipelineDesc`（不再暴露 `VulkanDevice` 与 `PipelinePool`），将 `sampled_slot / buffer_device_address` 提升进 `ResourceAuditFrame` 消除 `Any::downcast_mut`，从而**将 `engine-rhi-vulkan` 从 `engine-render-core/Cargo.toml` 彻底移除**；
  2. 加固 `module_boundaries.rs`：将硬编码 7 个包名升级为通配规则 `name.starts_with("render-") && name != "render-ngx"`，同时覆盖源码级零 Vulkan 导入扫描。

### P2-2. 关键运行时数据结构瘦身与热路径零分配化
1. **`GpuVfxParticle` 从 208 B 瘦身至 64 B（65K 粒子池从 13.0 MiB 降至 4.0 MiB）**：`crates/engine-vfx/src/gpu_types.rs:19-34` 将 128 B 不可变发射器常量冗余复制进了每颗粒子；改为通过 `emitter_slot: u16` 索引持久发射器常量表并用 Ping-Pong 存活列表间接派发替代 65,536 线程全池盲扫与 180 帧硬编码驻留；同时将 `VfxWorld` 实例表从 $O(N)$ `Vec::find` 升级为代际槽位 $O(1)$ 索引。
2. **`MotionBank` 采样四元数扁平化与 `UafInstance` 内核拆分**：
   - 将 `MotionBank::poses: Vec<MotionPose>` 中成千上万个碎片化 `Vec<Quat>` (`crates/engine-uaf/src/motion_bank.rs:274`) 压平为单一连续切片 `pose_rotations: Box<[Quat]>`（30,000 次堆分配降为 1 次）；
   - 将 `UafInstance` 拆分为轻量 `GraphInstanceCore` 与角色外壳（避免 `BlendStack` 动态子层 `dynamic.rs:116` 递归分配无用的 `PoseHistory` / `palette` / `hermite_rot`），并将 `update.rs:78` `GraphEffects`、`vm.rs:126` `sources`、`slot.rs:344` `candidates` 与 `module/instance.rs:335, 349` 全部改造为稳态 **0 堆分配**。
3. **`World` 流式与 ECS 精细化**：
   - `crates/engine-world/src/world/partition.rs:703-712, 845-875`：在 `can_skip` 早退前零拷贝计算确定性姿态哈希，并用排序二分扫描替代每帧重建 `vec![false; w * h]` 稠密网格；
   - `crates/engine-world/src/ecs/sparse.rs:104`：将平铺 `Vec<u32>` 升级为二级页表防止高实体索引稀疏空洞；
   - `crates/engine-world/src/ecs/schedule/execute.rs:199, 333-353`：修复 `> 64` 系统时的 `1u64 << (pos % 64)` 争用位别名，并为 `QueryBuilder::added/changed` 补齐精确行级掩码迭代；
   - `crates/engine-assets/src/appearance.rs:68` & `dag_paging/pack.rs:419`：为 `TextureAsset` 缓存惰性 CRC32 指纹（消除加载多图元 glTF 时重复全图哈希），并在 `.ndag` 物理页内增加跨相邻 Meshlet 共享边界顶点去重（提升页几何密度 15%–25%）及修复 `ray_grid.rs:233` 骨骼号 `>= 12` 的钳制折叠。

### P2-3. Slang 着色器公共算法去重与 Push Constant 单源 ABI 化
- **消除三处大段着色器复制**：
  1. 将 `cluster_soft_rast.slang:103`、`cluster_tess_rast.slang:52`、`tess_patch_rasterize.slang:173` 三处重复的 ~100 行 24.8 定点微三角形光栅化器统一提取至 `shaders/soft_rast_24_8.slang`；
  2. 将 `cluster_tess_rast.slang:164` 与 `tess_patch_split.slang:99` 重复的 32 线程 Hillis-Steele 工作重分配器提取为共享模板；
  3. 将 `reflections.slang:21-106` 与 `reflections_rt_trace.slang:23-105` 逐行重复的 SSR 二次步进追踪器合并入已有的 `shaders/reflections_common.slang`，并将 5 处手写 Hash/FBM 噪声收敛至统一 `shaders/noise.slang`。
- **消除双端手写 Push Constants 与无名裸数组**：替换 `crates/render-lighting/src/world_grid.rs:47, 94, 102` 与 `direct.rs:402` 的裸 `&[u64; 2..3]` 为具名 `#[repr(C)]` 结构体，并将全部 ~50 个 `*Push` 结构体纳入 `engine-gpu-abi` 单源生成或 Slang Reflection 编译期偏移校验。

---

## 四、P3 级演进方向（跨硬件对称光追、四层 `GpuSceneCache` 拆解与场景示范优化）

1. **拆解 65+ 字段 `GpuSceneCache` 上帝对象（`engine-render-core/src/gpu_scene.rs:129-243`）**：按真实生命周期拆为 `RenderDeviceShared`（管线/细分表/光学 LUT）、`GpuWorldScene`（持久实例/流式几何/SVT/RVT/RayScene）、`InFlightSlotPool`（按提交号轮转）与 `RenderViewport`（含视口级隔离 `FeatureStorage`）。
2. **用 `PersistentRayPool` 统一赋能标准 KHR 光追路径（`ray_scene/khr_blas.rs:321-428`）**：64 B `VkAccelerationStructureInstanceKHR` 在 NV CLAS 与 AMD/Intel 标准 KHR 路径完全同构——复用 GPU 端持久实例池与 `ray_scene_compact` 可消除非 NV 显卡每帧 CPU 全量拼装静态 TLAS 的瓶颈，同时在 `prepare_standard_khr` 中补齐 `NaniteAssembly` 部件展开与动态蒙皮 BLAS Refit。
3. **打通或精简游离模块（`StateStream` 与 `SpatialHashSceneIndex`）**：将 `engine-world/src/state_stream.rs` 正式接入跨固定步长渲染插值（或清理孤立死代码）；将 `gpu_scene/spatial_culling.rs` 接入 `PatchTracker` 增量脏槽用于 CPU `.ndag` 视锥候选快速筛选，消除 `sync.rs:45` 每帧清空全量重插但零下游消费的空转开销。
4. **场景层最佳实践清理**：在 `scenes/meadow/src/season.rs:820-861, 902` 中用 `World::set_visible` 替代“平移至地下 `-45 m` + 缩放 `0.001`”伪隐藏，并将 760 株 CPU 逐帧 `set_world_transform` 交互草下沉为读取 RVT/轨迹缓冲的 GPU `FastGeo` 实例；在 `engine-procgen/src/biome.rs:218` 中以 3×3 Halo 邻居采样替代硬编码 `1.0 m` 区块边缘死区走廊。

---

## 五、重构优先级执行矩阵总览

| 阶段 | 核心目标 | 主要涉及模块 | 验收指标 |
| :---: | :--- | :--- | :--- |
| **Phase 0 (P0)** ✅ | 构建缓存修复、多视口/并行录制验证闭环、UAF `nlerp` & 重定向接线、持久化/流式/烘焙/VFX 断路修复 | `engine-gpu-abi`, `engine-shader-build`, `engine-render-core`, `engine-rhi-vulkan`, `engine-uaf`, `engine-world`, `engine-vfx`, `engine-baker`, `engine-harness` | 二次增量构建 0 重编 `build.rs`；多视口 & `--validate-resources` `faults: 0`；全套新增单测通过 |
| **Phase 1 (P1)** ✅ | 显存按需瞬态化、Chase-Lev 本地窃取激活、纯 CPU 无头烘焙解耦、`AgentRoster`/`WaveCost` 统一、物理子步外推与平台跟随 | `engine-gpu-abi`, `engine-render-core`, `render-geometry`, `render-shadow`, `engine-jobs`, `engine-world`, `engine-runtime`, `engine-physics`, `engine-mover`, `engine-harness`, `citadel-studio` | `meadow` live VRAM 直降 **715.18 MiB**（`1726.92 -> 1011.74 MiB`）；VSM 瞬态别名省 `315.38 MiB`；纯 CPU `--bake-dags`/`--cook-cells` 与 `--no-default-features` 零 UI 构建通过；`stolen_jobs > 0`；全场景 `faults: 0` |
| **Phase 2 (P2)** | `engine-render-core` 零 Vulkan 依赖、粒子 64B 瘦身、UAF/`MotionBank`/流式零分配、Slang 光栅/SSR 去重与 Push 单源化 | `engine-rhi`, `engine-render-core`, `engine-vfx`, `engine-uaf`, `engine-world`, `engine-assets`, `shaders/*` | `engine-render-core` 零 `engine-rhi-vulkan` 依赖；粒子池降至 `4.0 MiB`；热路径稳态 0 堆分配 |
| **Phase 3 (P3)** | `GpuSceneCache` 四层拆解、KHR 光追对等化、`StateStream`/`SpatialHash` 闭环与场景 GPU 实例化 | `engine-render-core`, `engine-world`, `scene-meadow`, `scene-afterlight`, `engine-procgen` | KHR 路径支持 Assembly + 蒙皮 Refit + GPU TLAS 压紧；`meadow` 草地 CPU 更新归零 |
