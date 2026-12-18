# 引擎全景架构与一帧的生命周期

[项目首页](../README.md) · [全部 23 个模块手册](modules.md) · [模块边界与扩展](module-boundaries.md) · [UAF 动画运行时](uaf.md) · [执行图](system-graphs.md) · [运行与排查](operations.md)

理解实时引擎的一帧，核心只围绕三个不变量：**谁拥有当前状态、下一位读者在哪个边界看见变化、以及跨帧历史在何时合法重用或必须失效**。本文从启动装配、线程模型、时间体系、World 系统图、动画/物理双阶段交接、双 ECS 快照投影、RDG 显存别名编译，一直追踪到 Vulkan RHI 多队列提交与呈现。

---

## 1. 分层架构与 23 个 Crate 拓扑

整个工作区按严格的单向依赖组织为 5 层，并由自动化边界测试 [module_boundaries.rs](../crates/engine-runtime/tests/module_boundaries.rs) 在每次 CI 与本地测试中强制校验：

```mermaid
flowchart TB
  L0["第 0 层 · 基础与并发<br/>engine-core · engine-jobs · engine-telemetry"]
  L1["第 1 层 · 资产、世界与模拟域<br/>engine-assets · engine-procgen · engine-world · engine-physics · engine-mover · engine-uaf"]
  L2["第 2 层 · 图形硬件与渲染核心<br/>engine-rhi-vulkan · engine-render-core"]
  L3["第 3 层 · 独立可替换渲染功能包（互不依赖）<br/>render-geometry · render-material · render-shadow · render-lighting · render-denoise · render-effects · render-post · render-ngx"]
  L4["第 4 层 · 运行时装配、UI 与场景宿主<br/>engine-runtime · engine-ui · scene-afterlight · citadel-studio"]

  L0 --> L1
  L0 --> L2
  L1 --> L2
  L2 --> L3
  L1 --> L4
  L2 --> L4
  L3 --> L4
```

关键隔离约束：
- `engine-world` 不依赖物理、移动、动画或渲染核心，只维护空间 SoA 块、分页原型组件、变更/删除日志与分区/HLOD 选择。
- `engine-uaf` 在正常构建中不依赖 `engine-mover` 或 `engine-physics`，二者通过 `engine-core::motion` 中的 `TraversalMotion` 与 `MotionProgram` 契约协作。
- 8 个 `render-*` 功能包之间**零互相依赖**，且 `render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 不允许直接导入 `engine-rhi-vulkan` 或 `ash`。
- `engine-ui` 在工作区内仅直接依赖 `engine-telemetry`（开启 `bridge` 特性），完全隔离游戏线程状态与 Vulkan 句柄。

---

## 2. 线程模型与跨帧流水线

引擎在运行时维护 **6 类独立执行上下文**，避免游戏侧动画/移动计算与渲染侧命令录制或磁盘流送互相抢占线程：

| 线程 / 线程池 | 名称 | 所在模块 | 核心职责与并发边界 |
| --- | --- | --- | --- |
| **UI 主线程** | OS / GPUI 主线程 | `engine-ui` | 承载 `gpui` 检查器界面与 Win32 浮动子窗口 `ViewportSurface`，仅通过无锁 `UiBridge` 发送输入/命令并读取三缓冲 `TelemetrySnapshot`。 |
| **游戏线程 (GT)** | `engine-game-thread` | `engine-runtime` | 独占 `World`、`QueryWorld`、`RigCache`、`PosePublication`、`ExtractionCache`，按 `WorldSystemGraph` 推进单帧。 |
| **游戏工作池** | `engine-game-worker` | `engine-jobs` | 执行 ECS 并行波次、批量 `NpcMover`、`evaluate_pose_jobs` 并行姿态求值与蒙皮。 |
| **后台物理线程** | `engine-physics-thread` | `engine-physics` | 独占 `RapierBackend`，通过 `bounded(1)` 通道接收封印后的 `PhysicsInputBuffer`，与 Frame N+1 游戏/渲染重叠求解。 |
| **渲染线程 (RT)** | `engine-render-thread` | `engine-runtime` + `engine-render-core` | 独占 `GpuSceneCache`、`GpuTransferStaging`、`RenderSystemGraph` 与 `WorkerCommandPools`，接收不可变 `RenderSnapshot`，编译 RDG 并组装 `RhiFramePacket`。 |
| **渲染工作池** | `engine-render-worker` | `engine-jobs` | 与 `engine-game-worker` 完全隔离，专用于平行录制传统几何/阴影的 Vulkan 二级命令缓冲。 |
| **RHI 提交线程** | `engine-rhi-thread` | `engine-rhi-vulkan` | 独占 `VulkanSwapchain`、`BatchPool`、三类队列（Transfer / AsyncCompute / Graphics），负责时间线等待、延迟资源回收、命令提交、呈现与时间戳回读。 |
| **异步 IO 池** | `engine-io-{i}` | `engine-jobs` | 优先级老化线程池，按独立配额 `IoLane` 服务 `.wcell` 分区、`.ndag` 几何页、`.vtex` 贴图块与 `static.rpack` 归档读取。 |

```mermaid
sequenceDiagram
  participant GT as 游戏线程 (GT)
  participant PH as 物理线程 (Rapier)
  participant RT as 渲染线程 (RT)
  participant RHI as RHI 线程 (Vulkan)

  Note over GT,RHI: 典型稳态帧 N（MAX_FRAMES_IN_FLIGHT = 2）
  PH-->>GT: PhysicsReceive 回收帧 N-1 刚体解与接触冲量
  GT->>GT: Streaming → SceneFixed → SceneQuery → Mover → Animation(PrePhysics) → PhysicalPose(Targets)
  GT->>PH: PhysicsSimulation 异步投递帧 N PhysicsInputBuffer
  par 物理求解与后段动画/快照并行
    PH->>PH: Rapier 60Hz 子步求解（LWC 浮动原点）
  and
    GT->>GT: AnimationPostPhysics → BoneSockets → Migration → ExtractSnapshot
    RT-->>GT: 回收帧 N-1 统计与退役 SnapshotBuffers
    GT->>RT: 异步投递不可变 RenderSnapshot(N)
  end
  RT->>RT: GPU Scene 更新 → 7 个渲染功能包录制 → RDG 别名编译
  RT->>RHI: 异步投递 RhiFramePacket(N)
  RHI->>RHI: 等待槽 N-2 完成 → 回收延迟删除 → DMA/Compute/Graphics 提交 → Present
```

---

## 3. 启动与退出时序

1. **入口与注册**：[apps/citadel-studio/src/main.rs](../apps/citadel-studio/src/main.rs) 解析 CLI 模式与参数，通过组合根 [packages.rs](../apps/citadel-studio/src/packages.rs) 注册场景包（如 `scene_afterlight::register`）和可选外部重建提供者（`render_ngx::create`）。
2. **运行时初始化**：[scene.rs](../crates/engine-runtime/src/scene.rs) 读取 `scene.json` 清单与流送策略，调用 [EngineRuntime::new_with_device](../crates/engine-runtime/src/runtime.rs) 创建 `VulkanDevice`（先向可选 `ExtensionRequest` 询问所需扩展）、`AssetRegistry`、`World`、双 `WorkerPool`、`IoPool`、`QueryWorld`、`PhysicsThread`、`RenderThread`（含 `RhiThread` 与全套 Slang 着色器管线）。
3. **场景构建与图校验**：场景构建函数向 `SceneBuilder` 写入持久实体、分区蓝图、动画库/骨架、行为控制器与自定义 ECS 系统，最后由运行时挂载外部区块流送源并编译校验 `WorldSystemGraph` 与 `RenderSystemGraph`。
4. **有序退出**：逆序停止新帧生成 → `RenderThread::flush()` 等待在途渲染与 GPU 时间线归零 → `PhysicsThread` 优雅结束 → 释放延迟删除队列与 Vulkan 设备对象 → 导出 Trace / 资源验证 / CSV 报告。

---

## 4. 统一时钟与模拟步（FrameTime & StepPlan）

[EngineClock::advance](../crates/engine-core/src/time.rs) 将每帧接收的 `FrameInput`（墙钟增量 `wall_dt_s`、运行模式 `TimeMode`、镜头切换标记）转换为统一的 `FrameTime`：

| 字段 | 语义 | 消费者 |
| --- | --- | --- |
| `frame_id` | 每次主循环严格递增的帧身份，即使暂停或零步也会递增 | GT、快照、RT、RHI、Trace、遥测 |
| `steps: StepPlan` | 本帧新接纳的 60 Hz（`FIXED_DT = 1/60 s`）整数模拟步区间 `ids()` 与步数 `count` | `FixedSimulation`、`MoverComponent`、`RapierBackend`、固定步 UAF 图 |
| `steps.alpha` | 上一个与当前固定步之间的显示插值进度 `[0, 1]`（单步模式下锁定 `1.0` 并在后续零步帧保持） | 刚体显示插值、Mover 显示位姿、固定步动画显示插值 |
| `history_epoch` | 首帧或镜头硬切时递增，不倒退游戏时间即可通知所有时域历史失效 | 渲染重投影、TAA/DLSS、阴影/反射/探针历史 |
| `QueryStamp` / `PhysicsStamp` | 分别记录“查询树包含到哪一帧的输入”与“刚体反馈来自哪一次提交和末步” | `SceneQueries`、`PhysicsFeedback`、UI 遥测与系统图导出 |

交互模式下单帧接纳的游戏时间受 50 ms 上限保护，防止卡顿引发死亡螺旋；暂停冻结游戏时间但保留自由相机的 `view_dt_s`、异步 IO 与 GPU 回收；离线录制按目标输出帧率精确步进。

---

## 5. 游戏线程一帧的精确执行顺序（WorldSystemGraph）

[EngineRuntime::step_frame](../crates/engine-runtime/src/runtime.rs) 按 [WorldSystemGraph](../crates/engine-runtime/src/runtime/graph.rs) 编译后的确定性拓扑依次执行以下 18 个具名阶段与 ECS 相位：

```mermaid
flowchart TD
  S1["1. PhysicsReceive<br/>领取帧 N-1 PhysicsOutputBuffer"] --> S2["2. PhysicsFeedback & PhysicsWriteback<br/>过滤外来冲量 / 同步动态查询树 / 写回刚体位姿"]
  S2 --> S3["3. PostPhysics → PreStreaming → WorldStreaming → StreamingCommit<br/>预测视锥+模拟原点分区流送 / 渐进提交 .wcell"]
  S3 --> S4["4. AgentActivity<br/>稀疏空间唤醒域 / 4Hz 后台 AI"]
  S4 --> S5["5. PreSimulation → FixedSimulation (× steps)<br/>场景固定步系统与 RotationMotor"]
  S5 --> S6["6. PhysicsBindings → SceneQuery<br/>同步刚体/代理/关节绑定 → 更新 QueryWorld 子步运动学视图"]
  S6 --> S7["7. PreMovement → NpcMover → CharacterQueries<br/>批量行为+Mover 60Hz 扫掠+固定步 UAF → 发布新胶囊"]
  S7 --> S8["8. Animation → EvaluateAnimation<br/>UafModule PrePhysics(GT→WT) / 错峰并行 PoseJob / 排序通知"]
  S8 --> S9["9. PhysicalPose (PrePhysics) → BoneQueries<br/>复制蒙皮切片 / 准备运动学骨骼与关节马达目标 / 同步骨骼碰撞体"]
  S9 --> S10["10. PhysicsSimulation<br/>封印 PhysicsInputBuffer 异步提交至 Rapier 线程"]
  S10 --> S11["11. AnimationPostPhysics<br/>PhysicalPose 混合刚体结果 / PoseStage::Published / UafModule PostPhysics+EndTick"]
  S11 --> S12["12. BoneSockets → LateTransform → Migration<br/>更新挂点变换 / 跨块实体迁移"]
  S12 --> S13["13. RenderExtraction → ExtractSnapshot → EndFrame<br/>增量提取不可变 RenderSnapshot 并投递至渲染线程"]
```

### 关键交接设计
- **同步查询 vs 异步求解**：`SceneQuery` 在 `NpcMover` 前将静态、运动学（含每个 60 Hz 子步插值位姿）与上一轮动态刚体写入 `QueryWorld`，并行移动作业只读共享 `QueryView`；批量结束后 `CharacterQueries` 与 `BoneQueries` 才增量发布新胶囊和骨骼代理，彻底杜绝线程遍历顺序相关的竞态。
- **UE6 风格 PrePhysics / PostPhysics 动画拆分**：
  - `EvaluateAnimation` 先在主线程运行已挂接 `UafModule` 的 `ExecuteBindings_GT`（`PreExecute`），随后通过 `WorkerPool` 并行评估 `PoseJob`（支持错峰降频 `PoseCadence` 与骨架需求并集 `JointPlan` LOD），再运行 `PrePhysics` `Execute`。
  - `PhysicalPose` 在物理提交前执行 `prepare_targets` 输出运动学骨骼目标与动态关节马达驱动。
  - `PhysicsSimulation` 移交物理输入后，`AnimationPostPhysics` 执行 `PhysicalPose::blend_physics`（对相连骨骼保持父级枢轴并按 `FullBodyRig::lock_weight` 抑制被锁定肢体的物理覆盖）、就地更新 `PoseStage::Published` 姿态历史、运行 `UafModule` 的 `EndPhysics`/`PostPhysics`、`EndTick` 原子发布输出变量并刷新 `flush_main_thread_actions()`。
- **自适应并行波次**：对于场景注册的独立声明式只读/写系统，`WorldSystemGraph` 依据实测的调度开销与任务收益动态决定在主线程顺序执行还是派发给 `engine-game-worker`。

---

## 6. 双 ECS 渲染流水线：从快照到 GPU 像素

```mermaid
flowchart LR
  SNAP["不可变 RenderSnapshot<br/>静态块复用 + 变更实体列 + 蒙皮切片 + 光源/相机"]
  PREP["RenderSystemGraph 固定前段<br/>FeedbackReceive → AssetChanges → Geometry/SurfacePool → Skin/LightUpload → InstanceSync(合并 RenderRequests) → Prefetch → ViewUniforms → Transfer → SVT/NDAG 流送 → RayScene → BindTargets"]
  VIS["render-geometry<br/>两阶段 Hi-Z + HW/SW/MeshShader 64-bit VisBuffer"]
  MAT["render-material<br/>7 类材质分桶延迟解析 → GBuffer + Surface + MV + SVT 反馈"]
  SHD["render-shadow<br/>硬件光追主光阴影 或 15 阶段 VSM+远景级联"]
  ENV["render-lighting (环境与网格)<br/>SkyLUT · GTAO · Camera/World LightGrid · WorldOccluders"]
  LGT["render-lighting + render-denoise<br/>阴影时域滤波 → MegaLights 直接光/滤波 → 世界表面缓存 → GI12 屏幕探针/辐照度场 → RelaxAtrous 漫反射降噪"]
  EFX["render-effects + render-denoise + render-post<br/>体积雾 → 混合反射追踪+时域滤波+合成 → 透射 → 重建引导图 → 大气合成 → 粒子"]
  POST["render-post (+ render-ngx)<br/>TAA / DLAA / DLSS / RR → 自动曝光 → 6 级 Dual-Kawase 泛光 → CAS+ACES → LDR"]
  RDG["GpuSystemGraph (RDG)<br/>死 Pass 裁剪 · 4 堆显存别名 · AsyncCompute 波次 · Split Barrier"]
  RHI["Vulkan RHI 线程<br/>Transfer DMA → AsyncCompute → Graphics → Present / Readback"]

  SNAP --> PREP --> VIS --> MAT --> SHD --> ENV --> LGT --> EFX --> POST --> RDG --> RHI
```

### 渲染管线核心机制
1. **增量快照与静态零重提**：[ExtractionCache](../crates/engine-render-core/src/snapshot/extract.rs) 跟踪 `WorldMemoryArena` 块头版本号、ECS 变更刻与 `StaticScene` HLOD 切面；未变动的静态街区直接复用只读 `StaticBlock` 批次与退役 `SnapshotBuffers`，仅增量投影动态实体与蒙皮切片。
2. **先合并需求、再解析硬件能力**：在 `InstanceSync` 后，框架遍历所有已注册 `RenderSystem::request_resources()` 合并光追需求（主光阴影/局部阴影/表面射线/硬件 TLAS）与缓存需求（世界表面缓存/相机灯网格/世界灯网格/遮挡物修订/漫反射引导），解耦功能开关间的相互猜测。
3. **两层图编译**：逻辑层 `RenderSystemGraph` 保证命名语义依赖与瞬态靶复用顺序（`with_target_reuse`）；帧内物理层 `GpuSystemGraph`（RDG）按逐 Mip 子资源状态、缓冲用途（含 `ComputeAtomicOverlap`）与 4 块瞬态堆字节区间裁剪死 Pass、调度 `AsyncCompute` 重叠波次、插入精确的 Sync2 屏障与 `VkEvent` Split Barrier，最终生成 `RhiFramePacket`。
4. **外部重建解耦**：`render-post` 通过 `engine-render-core::reconstruction` 的抽象接口调度原生 TAA 或外部 `render-ngx`（DLAA/DLSS/RR），在任何运行时错误时自动同帧无缝回退至计算着色器解析。

---

## 7. 排障与性能分析路径

遇到画面跳动、延迟或帧耗时异常时，建议沿着数据交接边界自上而下定位：

| 现象 | 首选检查边界 | 诊断工具与入口 |
| --- | --- | --- |
| 角色站定后外壳抖动或脚滑 | `MoverComponent` 步号与支撑 → `UafInstance` 求值修订与 `PoseCadence` → `PosePublication` 上一帧蒙皮切片 → `motion_vectors` | `--system-graphs`、`docs/animation-physics-sync.md`、`docs/modules/engine-uaf.md` |
| 镜头拉升/转角时建筑突现或闪缺 | `WorldStreaming` 选区 → `RepresentationIndex` HLOD 切换 → `GeometryStreamingSystem` 页预取 → `render-geometry` 两阶段 Hi-Z | `--stream-report`、`--dag-hiz all/none`、`docs/ndag-culling.md` |
| 固定镜头灯光或反射闪烁 | `HistoryValidity` 历史重置原因 → `MegaLights` 选灯可见性 → `GI12` 探针历史 → `Temporal::Reflection` → `TAA/RR` | `--flicker-audit`、`docs/lighting/validation.md` |
| 单 Pass 耗时低但整帧 FPS 低 | `EngineClock` 多步追赶 → `PhysicsReceive` 等待 → `RenderThread` 槽等待 → RHI 跨队列时间线等待 | `--trace`、`--gpu-profile --gpu-overlap`、`--memory-report` |
