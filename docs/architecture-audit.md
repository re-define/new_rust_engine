# 全工作区架构、数据结构与接口契约深度重构审计报告（Architecture Audit）

本报告基于对当前工作区全部 **30 个 Crate（502 个 `.rs` 源文件）与 179 个 `.slang` 着色器文件**的逐行源码审计编写，聚焦**系统架构（Architecture）**、**数据结构与内存/显存布局（Data Structures）**、**接口契约与遗留半迁移（Interfaces & Contracts）**三大维度的真实技术债，并按 **P0 $\to$ P3** 给出可落地的重构路线图。

> [!IMPORTANT]
> 执行以下任何重构或改进任务时，必须严格遵守工作区根目录 [`agent.md`](../agent.md) 的六条工程铁律：**确认全工作区 100% 相关实现与调用方迁移至新接口、彻底清除旧垫片与多余代码、通过全量验证、同步更新所有相关文档并推送至远端**。

---

## 一、P0 级高优缺陷（正确性漏洞、构建缓存失效与未闭环的半迁移）

### P0-1. `engine-shader-build` 监控不存在的源码路径导致 Cargo 每次构建判定 `build.rs` 永久脏化
- **精确位置**：`crates/engine-shader-build/src/lib.rs:13-15, 296-318`；`crates/engine-render-core/src/layout.rs:51-52`。
- **问题根因**：
  1. `emit_transitive_shader_watches` 解析 `#include "engine_layout.slang"` 与 `"engine_structs.slang"` 时，无条件向 Cargo 输出了 `cargo:rerun-if-changed=<workspace>/shaders/engine_layout.slang`——但这两个文件**实际生成在 `OUT_DIR` 中，物理上并不存在于 `shaders/` 目录**！Cargo 发现被监控路径不存在，每次 `cargo build / test / clippy` 均强制重跑全部 8 个着色器 Crate 的 `build.rs`。
  2. `lib.rs:13-15` 通过 `#[path = "../../engine-render-core/src/layout.rs"]` 跨 Crate 偷渡源码文件，而 `structs.rs` 仍要求手工镜像双写 25 个结构体字段。
  3. `lib.rs:142-168` 中 `inject_per_primitive_ext` 若未匹配到目标 `Location`（或遇到结构体 `OpMemberDecorate`）会静默返回未打补丁的 SPIR-V；`lib.rs:75-78` 的 `ShaderTarget::output_stem` 将光栅阶段输出后缀统一覆盖为 `.comp.spv`。
- **重构方案**：在 `emit_transitive_shader_watches` 中跳过生成于 `OUT_DIR` 的虚拟头文件（或先检查 `inc_path.is_file()`）；对未命中 `per_primitive` Location 直接 `panic!` 阻断编译；提炼零依赖的 `crates/engine-gpu-abi` Crate，以声明式宏单源生成 Rust `#[repr(C)]` 结构体与 `engine_structs.slang`，彻底删除跨包 `#[path]` 引用。

### P0-2. 多视口同帧录制槽位踩踏、并行次级录制绕过资源验证与瞬态 RT Pass 级别名断路
- **精确位置**：
  - `crates/engine-render-core/src/systems.rs:365-368, 433-449, 602, 682, 718-776`
  - `crates/engine-rhi-vulkan/src/validation/frame.rs:498-502`
- **问题根因**：
  1. **多视口槽位竞态**：`systems.rs:602` 使用 `slot = (snapshot.time.frame_id as usize) % MAX_FRAMES_IN_FLIGHT`。若同一帧对两个视口调用 `record_viewport`，第二视口计算出相同 `slot`，立即重置第一视口刚录好的 `WorkerCommandPools` 并覆写主机映射的 `camera_buf` / `vis_frame_buf`！
  2. **并行录制验证盲区**：`parallel_record_compute_batches` 将连续 $\ge 8$ 个 Compute/Fill/Copy 折叠为 `CompiledPassSubmit::ParallelSecondary`，而 `ResourceFrame::inspect_commands` (`validation/frame.rs:498`) 对 `ParallelSecondary` 是**空分支 `{}`**，导致被折叠的命令跳过了句柄存活与 BDA 审计。
  3. **瞬态 RT 细粒度别名死字段**：`systems.rs:367` 硬编码 `pass_image_intervals: HashMap::new()`，且帧尾未将 `report.observed_lifetimes.image_intervals` 回填给 `TransientTargetPool`（仅回填了 Buffer 池），导致瞬态纹理未能享受 Pass 级细粒度显存复用。
- **重构方案**：按单调 RHI 实际提交序号 `submission_id % MAX_FRAMES_IN_FLIGHT`（并等待对应时间线）轮转飞行槽；在折叠为 `ParallelSecondary` **之前**先对原始 `RhiFramePacket` 执行 `ResourceFrame::inspect_commands`；将 `observed_lifetimes.image_intervals` 回填至 `TransientTargetPool`。

### P0-3. UAF 远景降频展示对四元数做未归一化 `Quat::lerp` 引发肢体缩放畸变，且 5 模式位移重定向未接入 FK 热路径
- **精确位置**：
  - `crates/engine-uaf/src/traits/presentation.rs:34-59, 299, 307, 389-414`
  - `crates/engine-uaf/src/abstract_skeleton/bindings.rs:15-70` & `schema.rs:102, 139`
- **问题根因**：
  1. `display_pose` (`presentation.rs:299, 307`) 对相邻姿态四元数直接调用 `from[ch].lerp(to[ch], alpha)`——既**未做半球最短弧符号对齐（`dot < 0`）**，也**未归一化**！随后 `Mat4::from_scale_rotation_translation` 假定输入为单位四元数，导致 15Hz/30Hz 节流角色在大角度摆臂摆腿的中间插值帧出现肉眼可见的肢体体积缩水/剪切变形。
  2. `advance_display` (`presentation.rs:389`) 为保证节流角色在受击唤醒与通知事件上零延迟（由 `workers_update_every_actor_before_throttling_pose_and_wake_on_impact` 测试守护），在 `cadence.tick` 之前每帧全量执行 `EvaluationGraph::update`，对无外部事件/参数变更的稳态循环节点缺乏快路径跳过。
  3. `AbstractSkeleton` 完整烘焙了 5 种 `TranslationRetargetMode`，但 `local_matrix` (`presentation.rs:34-59`) 直接读取固定目标 `bind_trs` 而从未调用 `TranslationRetargetMode::apply()`；同时 `PoseHistoryConfig::collected_bones` 与 `root_bone_recovery_time_s` (`history.rs:37, 41`) 编译后未被求值器消费。
- **重构方案**：立即将 `display_pose` 改为最短弧归一化线性插值 `nlerp_shortest`；为稳态无信号变更的远景循环节点增加轻量时钟推进快路径（保留受击/事件即时唤醒契约）；在 `MotionBank` 中持久化源绑定平移并在 `local_matrix` 中闭合 5 模式位移重定向与稀疏 `collected_bones` 历史采样。

### P0-4. 世界分区、持久化、流式审计与离线烘焙中的四处功能断路 / 半迁移遗漏
- **精确位置**：
  1. **动态持久化实体重载丢失**：`crates/engine-world/src/persistence.rs:80, 145` 支持写入 `ChunkDelta::runtime_entities`，但 `world/partition.rs:514-547, 604-649` 与 `partition/build.rs:88-127` 加载区块时仅应用了销毁与修改槽位，**完全遗漏生成 `runtime_entities`**。
  2. **旋转扇形流式源被错误跳过**：`crates/engine-world/src/streaming/view.rs:239-245` 的 `quantized_hash` 漏掉了 `StreamingSource::forward` 与 `sector_half_angle_rad`，原地旋转锥形流式源会触发 `can_skip` 早退而不加载新扇区。
  3. **俯视流式审计 NaN 奇点**：`crates/engine-harness/src/stream_report.rs:27-39` 计算 `forward.cross(DVec3::Y).normalize()`，垂直俯视/仰视镜头产生 `NaN` 导致所有网格误差静默输出 `0`。
  4. **材质 8 槽扩展半迁移 & Arena 双重释放无校验**：`crates/engine-baker/src/lib.rs:82-90` 在 `MaterialAsset` 扩展第 8 槽 `displacement_tex` 后仍只手列了旧的 7 个贴图槽（且 `.vtex` 烘焙仍为单线程串行循环）；`crates/engine-core/src/arena.rs:124-182` 的 `free_block` 缺少 `allocated_bitmap` 双重释放断言且 `block_bytes_mut` 将头 64 B `BlockHeader` 暴露在可变字节切片内。

### P0-5. `engine-vfx` 声明式资产三项特性空转与半透明烟雾无序闪烁
- **精确位置**：`crates/engine-vfx/src/runtime.rs:79, 200, 254-256, 454, 587`；`crates/render-effects/src/niagara.rs:367-382`。
- **问题根因**：`runtime.rs:587` 中 `VfxRenderer::Ribbon(_) => {}` 为空分支，`SimTarget::Stateless`、`SimSpace::Local` 与 `attached_entity` 均未在 `tick_and_compile` 中实现；视距外裁剪时递增 `age_s` 却不推进 `fired_bursts` 与 `prev_origin`，导致靠近瞬间过期 Burst 集中补发炸开；GPU `alive_alpha_buf` 按原子竞争顺序无序绘制 `AlphaBlend` 粒子，造成烟雾重叠处帧间层次闪烁。
- **重构方案**：补齐 `SimSpace::Local` 局部矩阵变换、`VfxRenderer::Ribbon` 轨迹采样与视距外时间戳同步；为 `alive_alpha_buf` 增加轻量 GPU Bitonic/Radix 深度排序 Pass（64K 索引 `< 0.08 ms`）或 Weighted Blended OIT。

---

## 二、P1 级架构与性能重构（显存直降、线程池激活与双轨调度收敛）

### P1-1. 消除静态最坏情况显存预分配（小/中场景起步可立省 ~500+ MiB VRAM）
- **精确位置**：
  - `crates/engine-render-core/src/gpu_scene/frame_buffers.rs:173-196, 479-655`
  - `crates/engine-render-core/src/geometry_streaming.rs:372-383`
  - `crates/engine-render-core/src/context.rs:367-412`
- **现状账单**：
  1. `SharedGpuScratch::new` 在启动时无条件持久分配 **~376.6 MiB** 可见性队列——其中仅 `BrickVis + 3×BrickSoft*` 就占 **204 MiB**、`Tess*` 占 **19 MiB**（哪怕场景中零体素资产、零细分材质！），且这些仅在单帧可见性阶段存活的中间队列完全未接入已有的 `TransientBufferPool`。
  2. `GeometryStreamingSystem::new` 一次性静态分配 **256 MiB** `stream_pool_buf`（而同文件的 `root_banks` 已采用 32 MiB 按需分 Bank 增长）。
  3. `DynamicFrameBuffers` 双帧槽静态占用 `2 × 16 MiB` BAR `DirtyPatches` + `2 × 16 MiB` `SkinsBank` = **64 MiB**。
  4. `FrameRenderTargets::compute_buffers` 只增不减（切换关闭 GI / RadianceCache 后 **~409 MiB** 持久缓冲永不释放直至窗口缩放），且同名 Buffer 尺寸变化时直接 `ensure!(buf.size == bytes)` 报错崩溃。
- **重构方案**：将帧内可见性队列迁入 `TransientBufferPool` 并按资产特性标志惰性启用 Brick/Tess 缓冲；将 `stream_pool_buf` 改为 `8 × 32 MiB` 按需分段 Bank；`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 起按 $2\times$ 水位动态扩容；为 `compute_buffers` 引入 32 帧未访问 LRU 延迟回收与尺寸变更自动重分配。

### P1-2. `engine-jobs` 本地工作窃取双端队列死代码激活与 `Mp4VideoRecorder` 流式落盘
- **精确位置**：`crates/engine-jobs/src/pool.rs:234-354, 436-438`；`crates/engine-jobs/src/io/worker.rs:65-89`；`crates/engine-harness/src/video.rs:25, 95-166`。
- **问题根因**：
  1. `WorkerPool` 分配了每线程 Chase-Lev LIFO `Worker<JobBox>` 与 `Stealer`，**但全库没有任何代码调用 `local.push(...)`**（`stolen_jobs` 恒为 `0`），所有任务与 DAG 解锁后继全部争抢全局 `Injector` + `SeqCst` 栅栏，且 `parallel_for` 每次堆分配 `4W` 个 `Box<dyn FnOnce>`。
  2. `IoContext::read_range` 按单次 slice 长度检查 `max_read_bytes`，多次分段调用可绕过累计字节配额。
  3. `Mp4VideoRecorder` 将所有已编码 H.264 帧缓存在内存 `Vec<EncodedFrame>` 中直到 `finish()` 才写盘（长录屏耗尽数 GiB 内存）。
- **重构方案**：在 Worker 线程内产生的子任务与 `ScopedJobGraph` 解锁的首个就绪后继直接推入当前 Worker 的本地 LIFO 队列（零全局 CAS 争用，天然保持 L1/L2 缓存热度），并为 `parallel_for` 使用栈上共享 `AtomicUsize` 区间窃取消除逐块装箱；`Mp4VideoRecorder::push_rgba8_frame` 改为逐帧直接流式调用 `mp4_writer.write_sample`。

### P1-3. 收敛 `engine-runtime` 双轨世界调度器、`NpcAgent` 旁路数组与无头烘焙的 GPU 硬依赖
- **精确位置**：
  - `crates/engine-runtime/src/runtime.rs:58-115`、`src/simulation/agents.rs:25-68`、`src/scene.rs:88-95`
  - `apps/citadel-studio/src/bake.rs:34-44`、`src/main.rs:91-93`
- **问题根因**：
  1. `NpcAgent`（含 `MoverComponent`、`UafInstance`、`Box<dyn AgentBehavior>`）存储在 `World` 原型表之外的旁路 `Vec` 中，每帧需手工与 ECS 行双向同步变换；同时 `SceneBuilder` 并存 `WorldSystemGraph`（只读 `&World` + 串行 `Commands`）与 `engine_world::Schedule`（`&mut World` 并行列访问）两套调度图。
  2. `engine-baker` 虽然在 Cargo 层严守零 GPU 依赖，但 `citadel-studio --bake-dags` 与 `--cook-cells` 却通过启动完整 `EngineRuntime`（初始化 Vulkan 设备、编译上百条管线、拉起渲染与物理线程）来提取场景资产，导致无 GPU 的 CI 容器无法执行纯离线烘焙与区块打包！
- **重构方案**：
  1. 将 `UafInstance` 与角色行为组件迁入 `engine_world::World` 原生组件列，将 `WorldSystemGraph` 的 `WaveCost` 自适应门控下沉合并进统一的 `engine_world::Schedule`；
  2. 从 `SceneBuilder` 解耦出纯 CPU `SceneBuildContext`（`World + AssetRegistry + WorkerPool`），使 `--bake-dags` 与 `--cook-cells` 真正实现零 Vulkan 秒级无头运行，并将 `benchmark / capture / graphs` 下沉至 `engine-harness`（`citadel-studio` 的 `engine-ui` 设为可选 feature `ui`）。

### P1-4. 同步 `QueryWorld` 动态刚体子步外推、移动平台基底跟随与物理 LWC Y 轴解耦
- **精确位置**：`crates/engine-physics/src/query.rs:93-100, 208-215, 286-340`、`src/geometry.rs:39-46`；`crates/engine-mover/src/mover.rs:354-408, 545-560`。
- **重构方案**：
  1. 在 `QueryWorld::sync_dynamics` 中利用 `PhysicsOutputBuffer` 已携带的线速度/角速度为高速 `Dynamic` 刚体生成预测子步采样，消除角色与高速物理道具的 1 帧碰撞滞后；
  2. 在 `PhysicsSceneQuery` 中提供 `support_delta(entity)`，使站在水平移动或旋转运动学平台上的 `Mover` 角色自动继承支撑面刚体位移与偏航增量；
  3. 将物理 LWC 原点扩展至三维 128 m 量化，并为 `QueryWorld::statics` 维护独立偏移（查询射线作一次向量平移即可，彻底消除跨越 128 m 边界时的整棵静态 QBVH 重平衡尖峰）。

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
| **Phase 0 (P0)** | 构建缓存修复、多视口/并行录制验证闭环、UAF `nlerp` & 重定向接线、持久化/流式/烘焙/VFX 断路修复 | `engine-shader-build`, `engine-render-core`, `engine-rhi-vulkan`, `engine-uaf`, `engine-world`, `engine-vfx`, `engine-baker`, `engine-harness` | 二次增量构建 0 重编 `build.rs`；多视口 & `--validate-resources` `faults: 0`；全套新增单测通过 |
| **Phase 1 (P1)** | 显存按需瞬态化、Chase-Lev 本地窃取激活、纯 CPU 无头烘焙解耦、`NpcAgent`/双调度图统一、物理子步外推与平台跟随 | `engine-render-core`, `engine-jobs`, `engine-runtime`, `engine-physics`, `engine-mover`, `engine-harness`, `citadel-studio` | `meadow` 启动 VRAM 直降 `> 450 MiB`；无 GPU 环境可执行 `--bake-dags` / `--cook-cells`；`stolen_jobs > 0` |
| **Phase 2 (P2)** | `engine-render-core` 零 Vulkan 依赖、粒子 64B 瘦身、UAF/`MotionBank`/流式零分配、Slang 光栅/SSR 去重与 Push 单源化 | `engine-rhi`, `engine-render-core`, `engine-vfx`, `engine-uaf`, `engine-world`, `engine-assets`, `shaders/*` | `engine-render-core` 零 `engine-rhi-vulkan` 依赖；粒子池降至 `4.0 MiB`；热路径稳态 0 堆分配 |
| **Phase 3 (P3)** | `GpuSceneCache` 四层拆解、KHR 光追对等化、`StateStream`/`SpatialHash` 闭环与场景 GPU 实例化 | `engine-render-core`, `engine-world`, `scene-meadow`, `scene-afterlight`, `engine-procgen` | KHR 路径支持 Assembly + 蒙皮 Refit + GPU TLAS 压紧；`meadow` 草地 CPU 更新归零 |
