# `engine-sim` — 纯 CPU 仿真运行时、声明式场景构建 API 与世界执行图

- **所属层级**：Layer 4A — 纯 CPU 仿真与场景契约层（Pure-CPU Simulation Runtime, Scene Authoring API & World Execution Graph）
- **Crate 路径**：`crates/engine-sim`
- **工作区依赖**：`engine-core`、`engine-input`、`engine-hud`、`engine-jobs`、`engine-assets`、`engine-procgen`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-vfx`、`engine-telemetry`（`catalog`）、`engine-render-api`（**本地测试检查依赖闭包排除 `engine-runtime`、`engine-render-core`、`engine-rhi-vulkan`、`ash` 与全部 `render-*` 着色器/GPU 依赖**）。

---

## 1. 模块职责与架构价值

`engine-sim` 将场景作者接口与纯 CPU 世界仿真契约从 `engine-runtime` 中完整解耦，构成所有场景包（`scene-afterlight`、`scene-meadow` 等）与离线构建工具的零 GPU 底座：

1. **零 Vulkan / 零着色器传递编译隔离**：修改 `engine-render-core`、`engine-rhi-vulkan` 或任一 `render-*` / `.slang` 着色器时，`engine-sim` 及所有 `scene-*` 包完全无需重新编译，同时离线烘焙（`--bake-dags` / `--cook-cells`）与无头单元测试可直接通过 `CpuSceneContext` 在无 GPU 环境下完整构建和验证世界。
2. **宿主无关的 `SceneHost` / `SceneBuilder` / `ScenePackage<S>`**：
   - `SceneHost` 抽象了场景装配目标所需的最小状态访问器（`world`、`assets`、`render_config`、`world_graph`、`systems`、`add_extractor` 等）；
   - `CpuSceneContext`（离线构建）、`SimRuntime`（CPU 仿真）与 `engine_runtime::EngineRuntime`（GPU 完整运行时）均实现 `SceneHost`，确保 `--bake-dags` / `--cook-cells` 与实机渲染共享 100% 同一套场景装配路径；
   - `ScenePackage<S>::load_into(...)` 与 `ScenePackage<S>::build_cpu(...)` 统一驱动配置解析、程序化构建、二进制区块烘焙以及 `scene.json` 声明的本地/外部资产引用与放置实例（`asset_roots` / `assets` / `placements`）；配套内置零代码数据驱动 `"project"` 构建器（`register_project_builder`）、工程脚手架（`create_new_project`）、本地导入复制（`copy_asset_into_project`）与清单写回（`save_manifest`），以及纯 CPU 场景资产使用统计扫描器（`inventory::build_scene_asset_inventory`）。
3. **无宿主耦合的 `WorldSystemGraph` 与 `BuiltinStep`**：
   - 定义 27 个强类型 `wsys::*` 系统标签、对应 `wprod::*` 产品令牌以及 16 个纯数据枚举 `BuiltinStep`；
   - 通过 `engine_world::WaveCost` 在线关键路径自适应门控并行派发至 `WorkerPool::scoped_dag`，由 `SimRuntime::run_world` 分派内置步骤、场景回调和 ECS 阶段。`EngineRuntime` 在获得仿真结果后才向渲染线程提交快照。
4. **完整纯 CPU 渲染快照投影器（`extract`）与开放式 `WorldExtractor` 契约**：`ExtractionCache`、`RenderWorld`、`SnapshotInput` 将 `World` 空间块、ECS 组件增量（`bindings`）、资产包围球池（`geometry`）、光源重要性裁剪与 VFX 动态点光源（`lights`）、`FastGeoDelta` 增量编译（含每簇 `max_draw_distance_m` 相机距离剔除与 `world.has_fast_geo_wind()` 风场激活）以及 `StaticScene` HLOD 过渡（`Handoffs`）在纯 CPU 端完整投影为不可变 `engine-render-api::RenderSnapshot`，彻底解除 `engine-render-core` 对 `engine-world` 的耦合；配套 `WorldExtractor` / `ExtractContext` / `default_world_extractors()` 向 `SnapshotExtensions` 发布子系统帧包。
5. **独立纯 CPU 多帧仿真运行时（`SimRuntime`）与全套仿真组件**：承载完整的零 GPU 游戏线程仿真闭环 `SimRuntime`（含 `SimConfig`、`SimStepOptions`、`SimFrameOutcome`、`SimRuntime::step_frame` / `step_cpu` / `load_scene`，以及异步 `PhysicsThread` 回传/提交、并行 `NpcMoverSystem`、`StepGraph` 根运动握手、屏幕高度自适应 UAF 动画 + `UAFMass` 16 桶相位别名、`BoneSockets`、`HiGenRuntime` 零实体生态散布、`WorldExtractor` 与 `ExtractionCache`），支持在无 Vulkan/无 GPU 环境下完整推进物理 + Mover + UAF + 流送并产出 `RenderSnapshot`，同时聚合 `NpcAgent` / `AgentRoster` / `AgentActivity` / `AgentSets` / `BodyBindings`（4 域迟滞激活圈与 250 桶错峰背景 AI）、`PhysicalPose` / `BoneColliders`、`CameraController` 与 `SceneControls`。

---

## 2. 真实源码目录结构
`authoring.rs` 集中导出构造场景需要的资产、运动、生态与世界类型。场景包只从 `engine_sim::authoring`、仿真 API 和 `engine_render_api` 取得引擎依赖。场景可修改 `TintComponent` 给少量实例染色，通过 `GpuWorldSurfaceParams` 资源驱动大范围地表调色和积雪，后者由环境提取器写入每帧渲染配置。

```text
crates/engine-sim/
└── src/
    ├── lib.rs                 # 公共纯 CPU 仿真 API 汇总与重导出
    ├── authoring.rs           # 场景构建所需的显式类型与函数门面
    ├── agent.rs               # NpcAgent, AgentBehavior, AgentController, MoverUafCheckpoint, FrameTimings 等代理核心类型
    ├── camera.rs              # 自由飞行 / 预设漫游轨迹相机控制器 (CameraController)
    │   └── tests.rs           # 相机路径样条、视口输入路由与帧率无关阻尼单元测试
    ├── controls.rs            # 设备无关输入采样与场景控制状态 (PlayerInput, SceneControls)
    ├── extract.rs             # ExtractionCache, RenderWorld, SnapshotInput 纯 CPU World -> RenderSnapshot 列式投影器
    │   ├── bindings.rs        # 代际 ECS 组件增量绑定表 (RenderWorld::prepare)
    │   ├── blocks.rs          # 空间块遍历、静态页列缓存与骨骼切片解析
    │   ├── fast_geo.rs        # MessageCursor<FastGeoDelta> 增量零实体 FastGeoPage 编译与缓存管理
    │   │   └── alloc.rs       # 零实体 FastGeo 代理槽与静态页 ID 复用分配器
    │   ├── geometry.rs        # 资产局部包围球引用计数池 (BoundsPool)
    │   ├── lights.rs          # 光源视锥/重要度预算裁剪、历史提案与 DynamicLightPacket 注入
    │   └── tests/             # 按主题拆分的提取快照、静态页、FastGeo 与光源单元测试
    │       └── mod.rs & dynamic.rs & fast_geo.rs & lights.rs & static_pages.rs
    ├── extractor.rs           # WorldExtractor trait、ExtractContext 与默认 EnvironmentConfig / Vfx / Rvt 提取器
    ├── higen.rs               # HiGenRuntime 桥接 engine-procgen::HiGenScheduler -> 零实体 FastGeoPage
    ├── inventory.rs           # build_scene_asset_inventory 扫描 ECS、区块蓝图、StaticScene、FastGeo 与材质，生成资产引用和溯源清单
    │   └── tests.rs           # 跨驻留状态的资产计数及持久化销毁回归
    ├── physical.rs            # 物理动画骨骼碰撞绑定与 JointDrive 目标 (BoneCollider, PhysicalPose)
    ├── graph.rs               # WorldSystemGraph、BuiltinStep（16 个内置步骤）与 WaveCost 自适应并行调度器
    │   ├── builtin.rs         # wsys::* / wprod::* 强类型令牌与默认 27 节点 DAG 拓扑装配
    │   └── tests.rs           # 依赖拓扑、并行波次与产品覆盖单元测试
    ├── scene/                 # SceneHost/SceneBuilder/CpuSceneContext (mod.rs)、scene.json 校验 (manifest.rs)、SceneRegistry/ScenePackage (registry.rs)、昼夜时钟 (clock.rs)、数据驱动工程与本地/外部资产管理 (project.rs、project/builder.rs、project/import.rs) 及 tests.rs
    ├── sim_runtime.rs         # SimRuntime, SimConfig, SimStepOptions, SimFrameOutcome 与共享 create_default_pools (由 SimRuntime 与 EngineRuntime 复用)
    │   ├── types.rs & frame.rs # NpcMoverSystem, AnimationScratch, step_frame / run_world / WorldStreaming / Migration / ExtractSnapshot
    │   ├── physics.rs         # PhysicsReceive / Feedback / Writeback / Simulation 跨线程同步
    │   ├── movement.rs & movement/ # WorkerPool 并行 Mover 扫掠、反作用冲量与 StepGraph 固定步根运动双向握手
    │   │   └── job.rs & animation.rs # ControllerJob 扫掠/反馈打包，StepGraph 固定步双向握手（含 animation/tests.rs）
    │   └── animation.rs & animation/ # EvaluateAnimation 入口、RigCache 与步态选择
    │       └── crowd.rs & demand.rs & post.rs & publication.rs # UAFMass 相位桶别名、骨骼消费者裁剪、发布/物理混合/插槽与姿态切片缓存
    └── simulation.rs          # AgentRoster, AgentActivity, AgentPart/JointChildren 关系与 ECS 元数据注册
        ├── agents.rs          # AgentCounts, AgentSets 4 域迟滞激活队列与 MassLOD 250 桶后台调度
        ├── bodies.rs          # BodyBindings 静态/动态刚体生命周期及 PhysicsShape::xz_bounding_radius 大地基保护
        │   └── activity.rs & fast_geo.rs & links.rs # 物理激活域追踪、零实体 FastGeo 代理静态碰撞体与增量 JointLink 关节同步
        └── tests/             # 按主题拆分的 4 域激活、刚体绑定与元数据钩子单元测试 (mod.rs, agents.rs, bodies.rs)
```

---

## 3. 核心算法与协作契约
- `AgentRoster::ids()` 提供注册顺序切片，更新移动、姿势和后台 AI 时共享 `Arc<Vec<EntityId>>` 快照。登记时写时复制，重建时按代次和旧槽位保留幸存者，追加稳定排序的新实体。成员不变时维持原资源变更时间戳。
- `AgentSets` 通过活动队列、事件游标和休眠空间索引筛选候选。LOD 输入按槽序合并全速与后台队列，休眠角色跳过采样。暂停时禁止消费上帧的错峰标志。只有一个后台角色时按 0.25 秒累计间隔更新，多角色时按各自桶调度。`AgentCounts.active` 从唤醒队列人数中扣除降频姿态，`reduced`、`background` 和 `dormant` 分列统计。灯光提取按 `query_activated` 筛选页，位置、旋转和标签共享一次实体定位。
- `BodyBindings::refresh_activity` 先读取驻留事件和物理代理增量，再按当前激活状态统一调整跟踪表。预加载状态撤销活动和跟踪，重入时同一代实体只保留一份。错过事件保留期会查询激活页重建候选。激活判定只读取 `SpatialSample` 和碰撞半径，变更在批末提交。
- 烘焙器把 `write_binary` 返回的目录信息保存在 `chunks[].info`，使跨区块几何在冷加载前即可参加范围查询。

### 3.1 `SceneHost` 场景装配协议
- 构建函数签名为 `fn(&mut SceneBuilder<'_>, &Path, usize) -> Result<S>`，参数依次为场景构建器、资产根目录和 NPC 数量，通过 `SceneBuilder` 统一向宿主写入 ECS 实体、`AssetRegistry` 资产、`FastGeoPage`、`StaticScene`、`RvtWorld`、`WorldExtractor` 与 `WorldSystemGraph` 自定义系统。
- `ScenePackage::build_cpu` 使用 `CpuSceneContext`，包含世界、资产、任务与 I/O 池、渲染配置、执行图、调度器、刚体绑定、运动库与可选 HiGen。它不启动物理或渲染线程，也不运行帧提取器。`SimRuntime` 支持无头仿真与帧提取。`engine_runtime::load_scene` 使用 `EngineRuntime`。
- `SceneBuilder::needs_source_cells` 指示场景是否需要生成原始区块。`publish_cells` 按 `(z,x,y)` 合并多次提交，同坐标保留最后一次，显式 `chunks` 文件优先于程序化来源。存在 `render_blocks` 时直接安装烘焙的静态目录。`ScenePackage::cook_cells` 从注册源导出区块，最后写入 `scene.json`，避免发布不完整的目录。

#### 资产引用与实例计数

- `ScenePackage::link_asset` 在解析文件成功后才发布资产引用。重复路径复用已有 ID，重名文件分配独立 ID。`unlink_asset` 会拒绝解除仍被场景物体引用的资产，保护清单中已有的 `placements`。导入与预览均不写入场景物体。载入场景时仍按清单生成已有实例。
- 只读纹理预览直接使用纹理。清单确有对应实例时才创建并复用场景卡片网格和材质。普通文件通过 `persist_noclobber` 发布，外部 glTF 在独立目录内解析并复制相对依赖。缺文件、非法路径、越界符号链接或无效 JSON 会终止导入并清理暂存目录。
- `build_scene_asset_inventory` 通过 `query2::<MeshComponent, MaterialComponent>()`、骨骼和装配体组件查询统计常驻、预加载与激活的实体。未加载的内存蓝图按源槽位补齐，排除已提升或已持久化销毁的物体。文件区块只统计已驻留的数据，清单扫描不会主动加载冷文件。
- StaticScene 只统计原始页。FastGeo 同时支持平铺实例与压缩簇，挂载页优先于内存蓝图副本。按装配体实例数展开部件引用。纹理引用以材质为单位，同一材质多个槽指向同一纹理只计一次。相同频次的预览材质按 ID 排序，保证刷新结果稳定。

### 3.2 `WaveCost` 自适应并行门控（`src/graph.rs`）
对同一拓扑波前内的多个场景系统，复用 `engine_world::WaveCost` 在线跟踪单任务耗时 $t_i$ 与实测墙钟耗时 $t_{\text{wall}}$：
$$\text{span} = \max\!\left(\max_i t_i,\ \frac{\sum_i t_i}{\text{worker\_slots}}\right), \quad \text{gain} = \max\!\left(0,\ \sum_i t_i - \text{span}\right), \quad \text{overhead} = \max(0,\ t_{\text{wall}} - \text{span})$$
工作槽不足两个时内联执行。前三次采样及此后每 64 个样本探测并行性能。节省时间以 0.75 的历史权重与 0.25 的新样本权重平滑。并行开销降低时立即采用较小值，升高时才使用同样的平滑权重。其余轮次比较 `saving_ms` 和 `overhead_ms`。前一轮并行时用 0.8 倍开销作为门槛，前一轮内联时用 1.2 倍。只有节省超过门槛才通过 `WorkerPool::scoped_dag` 分派，汇合后按注册顺序回放 `Commands`。

### 3.3 四域独立激活与 `HiGenRuntime` 零实体生态散布
- **`AgentSets` 4 域迟滞激活**：对 Physics、Animation、Mover、AI 分别维护进/出距离迟滞阈值，防止角色在边界抖动；`BodyBindings` 使用 `PhysicsShape::xz_bounding_radius` 扩展大尺寸地面/路面静态刚体流式保护足迹。
- **`HiGenRuntime`**：每帧由 `WorldStreaming` 驱动，将 `engine_procgen::HiGenScheduler` 产出的程序化微散布直接装入 `FastGeoPage` 挂载至 `World`，全程零 ECS 实体开销。

---

### 3.4 流送来源和视角预测

`SimRuntime::stream_world` 在后期变换前采样相机。`StreamSources.authority` 使用仿真原点，`view` 使用相机位置。连续帧用位置差乘 `lookahead_s / max(view_dt, 0.001)` 得到预测偏移，再按 `prediction_limit_m` 或区块边长限幅。历史重置、视图时间不前进或单帧跨越至少一个区块边长时关闭预测。同步和异步路径共享来源与视锥，分别调用 `stream_sync_view` 和 `stream_frame_view`，之后再推进静态归档和 HiGen。

### 3.5 视口输入和自定义 HUD

- 场景通过 `engine_sim::{InputEvent, input_keys}` 获取 [engine-input](engine-input.md) 的纯数据契约。`CameraController::route_input` 在跟随模式且存在 `SceneControls` 时把操作交给场景，其余情况下交给相机。`ToggleTour` 和 `Reset` 同时清空相机与场景输入。合并键盘和摇杆后只限制最大长度，保留小幅模拟量。相机对鼠标位移只积分一次。
- `SceneControls::sample` 提供按住、按下边缘、摇杆、升降轴、拖动、滚轮和水平朝向。只有被控制实体接收 `PlayerInput`。暂停帧保留按下边缘直到模拟继续，每帧清空拖动和滚轮增量。
- 场景在 `SceneBuilder::add_extractor` 注册 `WorldExtractor`，其 `extract` 可通过 `engine_sim::HudFrame` 构建自定义画面元素，并将其写入 `ExtractContext.extensions`。同一类型只占一个槽位。多个生产者应合并后再发布，避免后写覆盖前写。内置诊断由 [engine-runtime](engine-runtime.md) 在仿真之后追加，分块与绘制见 [engine-hud](engine-hud.md)。在 `cargo test --doc -p engine-sim` 中编译并运行 [HUD 手册](engine-hud.md)的两个示例。
- 资产目录读取 `engine-telemetry/catalog` 的纯数据类型。模拟层不创建命令队列、窗口、原生设备或 GPU 资源。

## 4. 相关文档

- 上游 GPU 总装运行时：[engine-runtime.md](engine-runtime.md)
- 零 Vulkan 渲染配置与快照扩展契约：[engine-render-api.md](engine-render-api.md)
- 场景包消费端示例：[scene-afterlight.md](scene-afterlight.md)、[scene-meadow.md](scene-meadow.md)
- 全引擎架构与依赖闭包检查：[../architecture.md](../architecture.md)、[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
