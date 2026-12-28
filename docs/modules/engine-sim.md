# `engine-sim` — 纯 CPU 仿真运行时、声明式场景构建 API 与世界执行图

- **所属层级**：Layer 4A — 纯 CPU 仿真与场景契约层（Pure-CPU Simulation Runtime, Scene Authoring API & World Execution Graph）
- **Crate 路径**：`crates/engine-sim`
- **工作区依赖**：`engine-core`、`engine-jobs`、`engine-assets`、`engine-procgen`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-vfx`、`engine-telemetry`、`engine-render-api`（**CI 传递闭包强制断言零 `engine-runtime`、`engine-render-core`、`engine-rhi-vulkan`、`ash` 与全部 `render-*` 着色器/GPU 依赖**）。

---

## 1. 模块职责与架构价值

`engine-sim` 将场景作者接口与纯 CPU 世界仿真契约从 `engine-runtime` 中完整解耦，构成所有场景包（`scene-afterlight`、`scene-meadow` 等）与离线构建工具的零 GPU 底座：

1. **零 Vulkan / 零着色器传递编译隔离**：修改 `engine-render-core`、`engine-rhi-vulkan` 或任一 `render-*` / `.slang` 着色器时，`engine-sim` 及所有 `scene-*` 包完全无需重新编译，同时离线烘焙（`--bake-dags` / `--cook-cells`）与无头单元测试可直接通过 `CpuSceneContext` 在无 GPU 环境下完整构建和验证世界。
2. **宿主无关的 `SceneHost` / `SceneBuilder` / `ScenePackage<S>`**：
   - `SceneHost` 抽象了场景装配目标所需的最小状态访问器（`world_mut`、`assets_mut`、`workers`、`io`、`register_extractor`、`schedule_system` 等）；
   - `CpuSceneContext`（纯 CPU 实现）与 `engine_runtime::EngineRuntime`（GPU 完整运行时）均实现 `SceneHost`，确保 `--bake-dags` / `--cook-cells` 与实机渲染共享 100% 同一套场景装配路径；
   - `ScenePackage<S>::load_into(...)` 与 `ScenePackage<S>::build_cpu(...)` 统一驱动配置解析、程序化构建、二进制区块烘焙以及 `scene.json` 声明的本地/外部资产引用与放置实例（`asset_roots` / `assets` / `placements`）；配套内置零代码数据驱动 `"project"` 构建器（`register_project_builder`）、工程脚手架（`create_new_project`）、本地导入复制（`copy_asset_into_project`）与清单写回（`save_manifest`），以及纯 CPU 场景资产使用统计扫描器（`inventory::build_scene_asset_inventory`）。
3. **无宿主耦合的 `WorldSystemGraph` 与 `BuiltinStep`**：
   - 定义 27 个强类型 `wsys::*` 系统标签、对应 `wprod::*` 产品令牌以及 16 个纯数据枚举 `BuiltinStep`；
   - 通过 `engine_world::WaveCost` 在线关键路径自适应门控并行派发至 `WorkerPool::scoped_dag`，由上游宿主（`engine-runtime`）在 `run_world` 中分发执行具体 GPU/物理桥接步骤。
4. **完整纯 CPU 渲染快照投影器（`extract`）与开放式 `WorldExtractor` 契约**：`ExtractionCache`、`RenderWorld`、`SnapshotInput` 将 `World` 空间块、ECS 组件增量（`bindings`）、资产包围球池（`geometry`）、光源重要性裁剪与 VFX 动态点光源（`lights`）、`FastGeoDelta` 增量编译（含每簇 `max_draw_distance_m` 相机距离剔除与 `world.has_fast_geo_wind()` 风场激活）以及 `StaticScene` HLOD 过渡（`Handoffs`）在纯 CPU 端完整投影为不可变 `engine-render-api::RenderSnapshot`，彻底解除 `engine-render-core` 对 `engine-world` 的耦合；配套 `WorldExtractor` / `ExtractContext` / `default_world_extractors()` 向 `SnapshotExtensions` 发布子系统帧包。
5. **独立纯 CPU 多帧仿真运行时（`SimRuntime`）与全套仿真组件**：承载完整的零 GPU 游戏线程仿真闭环 `SimRuntime`（含 `SimConfig`、`SimStepOptions`、`SimFrameOutcome`、`SimRuntime::step_frame` / `step_cpu` / `load_scene`，以及异步 `PhysicsThread` 回传/提交、并行 `NpcMoverSystem`、`StepGraph` 根运动握手、屏幕高度自适应 UAF 动画 + `UAFMass` 16 桶相位别名、`BoneSockets`、`HiGenRuntime` 零实体生态散布、`WorldExtractor` 与 `ExtractionCache`），支持在无 Vulkan/无 GPU 环境下完整推进物理 + Mover + UAF + 流送并产出 `RenderSnapshot`，同时聚合 `NpcAgent` / `AgentRoster` / `AgentActivity` / `AgentSets` / `BodyBindings`（4 域迟滞激活圈与 250 桶错峰背景 AI）、`PhysicalPose` / `BoneColliders`、`CameraController` 与 `SceneControls`。

---

## 2. 真实源码目录结构

```text
crates/engine-sim/
└── src/
    ├── lib.rs                 # 公共纯 CPU 仿真 API 汇总与重导出
    ├── agent.rs               # NpcAgent, AgentBehavior, AgentController, MoverUafCheckpoint, FrameTimings 等代理核心类型
    ├── camera.rs              # 自由飞行 / 预设漫游轨迹相机控制器 (CameraController)
    ├── controls.rs            # 无锁输入事件消费与场景控制状态 (PlayerInput, SceneControls)
    ├── extract.rs             # ExtractionCache, RenderWorld, SnapshotInput 纯 CPU World -> RenderSnapshot 列式投影器
    │   ├── bindings.rs        # 代际 ECS 组件增量绑定表 (RenderWorld::prepare)
    │   ├── fast_geo.rs        # MessageCursor<FastGeoDelta> 增量零实体 FastGeoPage 编译与代理槽/页 ID 分配器
    │   ├── geometry.rs        # 资产局部包围球引用计数池 (BoundsPool)
    │   ├── lights.rs          # 光源视锥/重要度预算裁剪、历史提案与 DynamicLightPacket 注入
    │   └── tests/             # 按主题拆分的提取快照/FastGeo/光源与可见性单元测试 (mod.rs, dynamic.rs, lights.rs, static_and_fast_geo.rs)
    ├── extractor.rs           # WorldExtractor trait、ExtractContext 与默认 EnvironmentConfig / Vfx / Rvt 提取器
    ├── higen.rs               # HiGenRuntime 桥接 engine-procgen::HiGenScheduler -> 零实体 FastGeoPage
    ├── inventory.rs           # build_scene_asset_inventory / find_mesh_material 扫描 ECS/StaticScene/FastGeo/材质生成资产使用与溯源清单
    ├── physical.rs            # 物理动画骨骼碰撞绑定与 JointDrive 目标 (BoneCollider, PhysicalPose)
    ├── graph.rs               # WorldSystemGraph、wsys::* / wprod::* 强类型令牌与 WaveCost 自适应并行调度器
    │   ├── builtin.rs         # BuiltinStep (16 个内置帧阶段枚举) 与默认 27 节点 DAG 拓扑装配
    │   └── tests.rs           # 依赖拓扑、并行波次与产品覆盖单元测试
    ├── scene.rs               # SceneHost trait, ScenePackage<S> (含 asset_roots/assets/placements 与 save_manifest), SceneRegistry (discover/discover_with_variants), SceneBuilder, CpuSceneContext
    │   ├── clock.rs           # SceneClock 昼夜节律与可锁定时间控制器
    │   └── project.rs         # 数据驱动 "project" 场景构建器、本地/外部资产解析与复制 (copy_asset_into_project)、实例放置与 create_new_project 脚手架
    ├── sim_runtime.rs         # SimRuntime, SimConfig, SimStepOptions, SimFrameOutcome 纯 CPU 零 GPU 完整单帧仿真/提取引擎
    │   ├── types.rs & frame.rs # NpcMoverSystem, AnimationScratch, WorldStreaming / Migration / ExtractSnapshot
    │   ├── physics.rs         # PhysicsReceive / Feedback / Writeback / Simulation 跨线程同步
    │   ├── movement.rs & movement/ # WorkerPool 并行 Mover 扫掠、反作用冲量与 StepGraph 固定步根运动双向握手
    │   └── animation.rs & animation/ # EvaluateAnimation、RigConsumers 末端骨骼裁剪与 PosePublication / UAFMass 相位桶别名
    └── simulation.rs          # AgentRoster, AgentActivity, AgentSets 4 域迟滞激活集与 ECS 元数据注册
        ├── agents.rs          # NpcAgent 绑定 (bind_agent) 与代理部件关系 (AgentPart / AgentParts)
        ├── bodies.rs          # BodyBindings 静态/动态刚体生命周期及 PhysicsShape::xz_bounding_radius 大地基保护
        └── tests.rs           # 4 域迟滞激活、刚体绑定与元数据钩子单元测试
```

---

## 3. 核心算法与协作契约

### 3.1 `SceneHost` 双目标零分支装配协议
- 场景包仅实现一次构造闭包 `|b: &mut SceneBuilder<'_>| -> Result<S>`，通过 `SceneBuilder` 统一向宿主写入 ECS 实体、`AssetRegistry` 资产、`FastGeoPage`、`StaticScene`、`RvtWorld`、`WorldExtractor` 与 `WorldSystemGraph` 自定义系统。
- 当执行离线烘焙（`ScenePackage::build_cpu`）时，宿主为 `CpuSceneContext`（仅持有 `World + AssetRegistry + IoPool + WorkerPool`）；当运行实机或无头 GPU 基准（`engine_runtime::load_scene`）时，宿主为 `EngineRuntime`。

### 3.2 `WaveCost` 自适应并行门控（`src/graph.rs`）
对同一拓扑波前内的多个场景系统，复用 `engine_world::WaveCost` 在线跟踪单任务耗时 $t_i$ 与实测墙钟耗时 $t_{\text{wall}}$：
$$\text{span} = \max\!\left(\max_i t_i,\ \frac{\sum_i t_i}{\text{worker\_slots}}\right), \quad \text{gain} = \max\!\left(0,\ \sum_i t_i - \text{span}\right), \quad \text{overhead} = \max(0,\ t_{\text{wall}} - \text{span})$$
以指数滑动平均（$0.75\text{ old} + 0.25\text{ new}$）维护 `saving_ms` 与 `overhead_ms`，仅在满足迟滞判据 $\text{saving\_ms} > \text{overhead\_ms}\times (0.8\text{ [当前并行]}\ \text{或}\ 1.2\text{ [当前串行]})$ 时派发至 `WorkerPool::scoped_dag`，汇合后按注册顺序确定性回放 `Commands`。

### 3.3 四域独立激活圈与 `HiGenRuntime` 零实体生态散布
- **`AgentSets` 4 域迟滞激活**：对 Physics、Animation、Mover、AI 分别维护进/出距离迟滞阈值，防止角色在边界抖动；`BodyBindings` 使用 `PhysicsShape::xz_bounding_radius` 扩展大尺寸地面/路面静态刚体流式保护足迹。
- **`HiGenRuntime`**：每帧由 `WorldStreaming` 驱动，将 `engine_procgen::HiGenScheduler` 产出的程序化微散布直接装入 `FastGeoPage` 挂载至 `World`，全程零 ECS 实体开销。

---

## 4. 相关文档

- 上游 GPU 总装运行时：[engine-runtime.md](engine-runtime.md)
- 零 Vulkan 渲染配置与快照扩展契约：[engine-render-api.md](engine-render-api.md)
- 场景包消费端示例：[scene-afterlight.md](scene-afterlight.md)、[scene-meadow.md](scene-meadow.md)
- 全引擎架构与 CI 传递边界规则：[../architecture.md](../architecture.md)、[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
