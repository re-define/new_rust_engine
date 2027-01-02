# `engine-sim` — 仿真帧、场景构建与快照提取

- **Crate 路径**　[`crates/engine-sim`](../../crates/engine-sim/Cargo.toml)
- **实现入口**　[sim_runtime/frame.rs](../../crates/engine-sim/src/sim_runtime/frame.rs) · [scene/registry.rs](../../crates/engine-sim/src/scene/registry.rs) · [graph.rs](../../crates/engine-sim/src/graph.rs) · [authoring.rs](../../crates/engine-sim/src/authoring.rs)

## 职责与边界

[投影基准](../../crates/engine-sim/examples/projection_bench.rs)用 `cargo run --release --locked -p engine-sim --example projection_bench` 运行。每帧持有上一份快照，交替执行静止投影和单实体着色修改，检查旧快照内容与共享页数量。追加 `-- lights` 让每个实例携带一个视锥外点光源，测量[灯光收集](../../crates/engine-sim/src/extract/lights.rs)按实际空间块复用原点时的开销。跨区后即使表页保持不动也要重新检查实体位置。

仿真组织世界、物理、移动、动画和提取。场景通过 `engine_sim::authoring` 描述内容。直接访问窗口、播放设备与 Vulkan 的操作由宿主处理。

场景构建只读取 `engine-telemetry` 的 `catalog` 数据，窗口与遥测桥接留给宿主。

## 数据流与生命周期

[反向关系](../../crates/engine-sim/src/simulation.rs)将挂件、骨骼碰撞体和关节分别记入 `AgentParts`、`BoneColliders`、`JointChildren`。三类列表都按实体去重，移除时用末项补位，调用方不能把下标当成稳定标识。

[项目接口](../../crates/engine-sim/src/game.rs)在 CPU 侧定义动作映射、运行请求与[回放事件](../../crates/engine-sim/src/game/replay.rs)。场景系统可以在提取前请求本帧切镜。[投影、抖动和流送预热](../../crates/engine-sim/src/camera/view.rs)由 Studio、采集工具和独立宿主共用。注册与消费时序见[接口契约](../contracts-and-interfaces.md)。

[移动与动画检查点](../../crates/engine-sim/src/agent.rs)把移动器和姿态作为一对恢复。源视图、两份源组件和目标必须指向同一实体及代次，求值图与输入布局的代次、根运动驱动与混合参数、骨架容量也须匹配。两端都不能在提议与解算之间。源动画已接受的步号须匹配源移动器。首次启用尚无端点、外部传送有待同步标志时可无步号。失败时两边均保持原状。检查点不回放外部动作副作用。

[步态选择](../../crates/engine-sim/src/sim_runtime/animation.rs)使用 Mover 水平速度。显示求值和固定步求值共用选择逻辑。显式 `AgentMotion.clip` 优先，缺失时不替换成其他动作族。没有显式请求时，PoseSearch 继续自由检索，其余动作库采用 [UAF 的步态规则](engine-uaf.md#自动步态与缺片)。需要按实测水平速度同步单循环步幅的角色通过 `UafInstance.wanted_play_rate` 启用。

载入场景后建立世界资源与系统图。帧时钟先确定本次游戏增量和固定步，再运行流送、激活、模拟与提取。快照、消息和物理回执各有独立的消费时机。已提交的帧数据不能由下一帧直接覆盖。

`ScenePackage::load_into` 在执行构建器前注入 `AudioTimeline`，`SimRuntime::step_frame` 在推进游戏时间的帧末只读检查到期事件。有事件到期才取得时间线写权限并批量发布 `AudioEvent`，空闲帧不改变该资源的变更刻度。场景通过 `engine_sim::authoring` 取得两者。纯 CPU 执行不实例化混音器。 详见[音频手册](engine-audio.md)。

[代理刚体回写](../../crates/engine-sim/src/simulation/bodies.rs)在流送前把最后一次求解的线速度和角速度写到可流送代理的稀疏列。`register_runtime_ecs_metadata` 注册其版本化编码并返回 `Result`。切镜可早于物理停用，恢复时按新实体代次重新提交代理，旧代次退场。持有独立形状的显式刚体、角色控制器和多实体关系由其所有者管理，见[动态实体规则](engine-world.md)。

[远景求值](../../crates/engine-sim/src/sim_runtime/animation/crowd.rs)先按场景 `reduced_rate_m` 限制自动降频，再按投影高度和滞回选择 30 或 15 Hz。关键动作可立即恢复全频。超过 56 m 的稳定内建步态可按同库、同骨架绑定、同 LOD、镜像和半帧相位共享最终蒙皮。各自保留图、事件、插值端点和上次显示结果。自定义图不参与共享。

[骨骼需求](../../crates/engine-sim/src/sim_runtime/animation/demand.rs)按姿态来源实体合并自身和蒙皮子件的权重，包括仅阴影或光追可见的部件。挂点、物理骨骼、装配体、缺失或无效的权重只让对应角色使用完整骨架。相同骨架和有效关节集复用计划，近景需求不同仍可共享相同的远景轮廓。跨区移动不改变实体身份。换装和资产重载会刷新休眠姿态，最后的消费者卸载时释放绑定。骨架绑定更换时退役该角色的物理矩阵、骨序和提交历史，保留碰撞体并忽略唤醒首帧的旧物理解。同骨架换装保留物理结果。运行中替换动作库使用 `SceneHost::set_locomotion_for_skeleton`，直接改写注册表不会通知休眠角色。[动作库通道的裁剪和补算](engine-uaf.md)在 VM 内完成。

[唤醒回归](../../crates/engine-sim/src/sim_runtime/tests/resume.rs)覆盖激活后仍暂停或骨架暂缺的情况。姿态重置请求随角色保留，直到首次有有效绑定的展示任务才消费一次。等待期间保留最后的调色板，恢复时清除旧历史并重建足锁。

[批量求值](../../crates/engine-uaf/src/traits/presentation/batch.rs)保留宿主的角色顺序。工作线程按动作库、骨架和展示计划对有限窗口内的索引分组，小批量直接求值。分组只改变执行顺序，不授予共享权限。远景角色先独立推进时钟，再按原顺序发布旧调色板并选举最先满足条件的领队。所有跟随者保留自己的姿态端点。独立解算结束后才复制当帧调色板，人数回落时回收过大的索引表。

[骨骼调色板](../../crates/engine-sim/src/sim_runtime/animation/publication.rs)只复用最近两次同布局提交的缓冲。远处跟随者共享领队姿态时，其独立槽没有写入。跟随者进入休眠后，首次恢复独立槽还需保留一次修复机会，以覆盖第二块稍晚归还的缓冲。随后休眠帧直接复用该槽。布局变化和更早的回执仍需完整回填。

### 动画模块的执行时机

可选的 [AnimationModule](../../crates/engine-sim/src/sim_runtime/modules.rs) 与同一实体的 `UafInstance` 配对。未安装模块的角色直接走原有批处理。成员、依赖或世界图变化时重排，所有阶段先校验所有者、世界锚点、依赖方向和环路。暂停、休眠或禁用时不执行，已卸载的跨实例目标不阻止其余角色推进。

| 阶段 | 仿真位置与可读写数据 |
| --- | --- |
| PrePhysics | 调色板规划之后、图更新之前。展示图从 `presentation_inputs()` 修改输入，固定步图由 `AgentBehavior::animation_step` 驱动 |
| StartPhysics / DuringPhysics | 分别在物理提交前后。提交异步时不额外等待求解 |
| EndPhysics / PostPhysics | 分别在物理混合前后。后者可读供挂点使用的最终矩阵。`EndTick` 发布后可查 `last_frame()` |

回调不能保留帧引用。主线程事件按序执行，独立工作事件可并行。只读阶段不标记角色姿态已修改，避免使休眠缓存失效。单个事件失败向上传播，已完成的同波任务不重放。

### 协作契约

#### 角色名册、四域迟滞激活与刚体绑定

- **`AgentRoster`**　`ids()` 提供按注册顺序排列的共享 `Arc<Vec<EntityId>>` 快照。登记时写时复制，重建时按代次与旧槽位保留幸存者并追加稳定排序的新实体，成员未变时维持原资源变更时间戳。
- **[四域激活](../../crates/engine-sim/src/simulation/agents.rs)**　`AgentSets` 为 Physics、Animation、Mover、AI 分别维护进入与退出距离。活动队列、事件游标与休眠空间索引共同决定候选。存在休眠角色时再检查 `MoverComponent` 的变更行，只将位置改变的休眠角色补入候选，静止视点也能响应外部传送和检查点恢复。
- **传送时序**　[稀疏激活](../../crates/engine-sim/src/simulation/agents.rs)从增量中筛出有传送请求的休眠和禁用角色。项目也可在激活后的 `PreSimulation` 至 `PreMovement` 调用 `MoverComponent::teleport`。移动分派前再查这段时间的变更行，按名册槽位去重，排除已选中的活跃和冷姿态角色。补入的角色只同步最终位姿，下一帧激活仍能读到位置变更。传送当帧跳过移动积分，后续按目标区域碰撞驻留判定是否恢复。
- **跨区传送**　[移动提交](../../crates/engine-sim/src/sim_runtime/movement.rs)在零步、暂停或目的地尚未就绪时也同步角色和子部件，清除旧插值与运动历史。物理启用时查询和解算使用同一胶囊中心及形状，禁用时不复活碰撞体。已有姿态冻结时保留调色板，清除 UAF 历史、脚部世界锁点和接触权重。[骨骼碰撞体](../../crates/engine-sim/src/physical.rs)随脚底位移平移，保留各自朝向。恢复动画时，上一帧异步解算的动力学反馈按传送后的角色原点转回局部空间。
- **后台调度**　LOD 输入按槽序合并全速与后台队列，休眠角色跳过采样。暂停保留错峰标志。唯一后台角色每累计 `0.25 s` 更新一次，计时随世界、实体代次和后台成员变化而重置。多人按 250 桶错峰调度。`AgentCounts.active` 从唤醒队列扣除降频姿态，`reduced`、`background` 与 `dormant` 分列统计。
- **FastGeo 物理绑定**　`FastGeoBindings` 按最终挂载状态生成查询和解算共用的更新包。每次绑定使用单调递增的句柄段，替换时整体退役。碰撞代理未到齐的区块会阻止移动查询，相关资产到达或热更后重建，卸载立即取消等待。只在消息断档和切换世界时全量核对。
- **[物理激活](../../crates/engine-sim/src/simulation/bodies/activity.rs)**　`BodyBindings::refresh_activity` 消费驻留事件与代理增量，在预加载时撤销跟踪，重入时按实体代次去重。漏读事件后从激活页重建候选。复用 `BodyBindings` 时，切换世界会重扫候选并退役旧关节与刚体，即使新旧实体号和代理资产相同也重新绑定。宿主切换场景前仍需排空旧物理回执。激活距离由 `SpatialSample`、碰撞半径和大型静态地面的 `PhysicsShape::xz_bounding_radius` 确定。直接生成的实体可能已启用物理域但仅带 `PHYSICS_CAPABLE`，批末同时核对域位与 `PHYSICS_ACTIVE`，保留 Mover 所需的静态支撑。
- **平台位置与碰撞**　`BodyBindings::sync_kinematic_poses` 在角色扫掠前提交静态和运动学物体的最终姿态。若 `KinematicPoseEvent` 超过消息保留期，按已绑定实体恢复查询与解算的共同目标，跳过动态刚体、角色胶囊和骨骼。表面冲量随当前物理绑定退役。

#### `SceneHost` 装配、区块烘焙与资产盘点

[场景入口](../../crates/engine-sim/src/scene/mod.rs)的 `SCENE_MANIFEST` 供目录发现、烘焙和宿主共用。新建工程与加载共用 `Manifest::VERSION`，注册与模板共用项目构建器名。清单中的构建器仍由各应用显式注册，拒绝全空白或重复名字。Studio 的测试另从仓库场景目录枚举带 `builder` 的 JSON，防止界面悄悄漏掉损坏的变体。

- **[灯光提取](../../crates/engine-sim/src/extract/lights.rs)**　`query_activated_spatial` 筛选驻留页。每个灯光通过一次空间查询读取位置、旋转与标签，展示姿态存在时再覆盖位置与旋转。
- **构建闭包与宿主分工**　构建函数签名为 `fn(&mut SceneBuilder<'_>, &Path, usize) -> Result<S>`（构建器、资产根目录、NPC 数量）。`ScenePackage::build_cpu` 使用 `CpuSceneContext`，不启动物理或渲染线程，也不执行提取器；`SimRuntime` 支持无头仿真与帧提取；`engine_runtime::load_scene` 使用 `EngineRuntime`。
- **区块发布与烘焙**　`SceneBuilder::needs_source_cells` 指示是否需要源区块目录。逐块生成时可用 `needs_source_cell(coord)` 跳过清单中已有文件的坐标，仍须注册对应资产。`publish_cells` 按 `(z, x, y)` 合并多次提交（同坐标保留末次，显式 `chunks` 文件优先于程序化来源），存在 `render_blocks` 时直接安装静态目录。`ScenePackage::cook_cells` 将 `ChunkBlueprint::write_binary` 返回的目录信息存入 `chunks[].info`（使跨区块几何在冷加载前参与范围查询），并在所有区块写完后再写出 `scene.json`。
- **资产引用与只读导入**　`ScenePackage::link_asset` 仅在解析成功后发布引用（重复路径复用 ID，重名文件独立分配 ID）。`unlink_asset` 拒绝解除仍被实例引用的资产以保护 `placements`。导入与预览不生成场景实例。普通文件经 `persist_noclobber` 发布，外部 glTF 在独立暂存目录解析并复制相对依赖，非法路径、越界符号链接或无效 JSON 会中止导入并清理暂存目录。
- **FastGeo 热更新与列槽**　`RenderWorld::prepare` 同帧只轮询一次网格和装配体日志。`ExtractionCache` 将可见源和装配体子网格反向关联到页，包含暂缺的资产。卸载或替换先解除旧关联，变更记录溢出时全量重校。部件包围球和骨骼信息使用普通实体的几何计算，风场偏移变化只影响有风动骨骼的列。普通静态簇仍走独立的静态页。
- **平铺与装配体槽位**　按实际输出行数分配。先按长度找单个可用段，再按起点拼接空洞，最后才延长尾部。输出的代际句柄列同时记录回收顺序。资源热更保持相同行序时复用句柄，离开后重挂分配新代次。归还只合并左右邻居并收缩尾部。`fast_geo_slot_stats` 返回活行、空闲、最大空洞、当前尾部、峰值和当帧合并次数。
- **跨驻留资产盘点（`build_scene_asset_inventory`）**　通过 `query2::<MeshComponent, MaterialComponent>()`、骨骼与装配体组件统计常驻、预加载与激活实体；休眠物体从保存的描述符计入，未加载的内存蓝图排除已晋升、已休眠或持久化销毁的源槽；文件区块仅统计已驻留数据而不触发冷加载。`StaticScene` 只统计原始页，`FastGeo` 同时统计平铺实例与压缩簇（挂载页优先于内存蓝图副本），并按装配体实例数展开部件引用。纹理引用以材质为单位去重，相同频次的预览材质按 ID 稳定排序。

#### `WaveCost` 自适应并行门控（`src/graph.rs`）

[世界系统图](../../crates/engine-sim/src/graph.rs)在注册 UAF 事件前先解析所有外部世界系统依赖。缺失目标时保留原批次和回调，补齐目标后可同名重试。阶段清空后，调度图将其标记为跳过并清零旧耗时。已编译批次按节点序号排序，并行分发时按序跳过不属于本批的任务，省去每波临时引用数组和全图扫描。

对同一拓扑波前内的多个场景系统，复用 `engine_world::WaveCost` 在线跟踪单任务耗时 $t_i$ 与实测墙钟耗时 $t_{\text{wall}}$：
$$\text{span} = \max\!\left(\max_i t_i,\ \frac{\sum_i t_i}{\text{worker\_slots}}\right), \quad \text{gain} = \max\!\left(0,\ \sum_i t_i - \text{span}\right), \quad \text{overhead} = \max(0,\ t_{\text{wall}} - \text{span})$$
工作槽不足 2 时内联执行；前 3 次采样及此后每 64 个样本探测并行性能。节省时间按 $0.75$ 历史权重 + $0.25$ 新样本权重平滑；并行开销降低时立即采用较小值，升高时按相同权重平滑。其余轮次比较 `saving_ms` 与 `overhead_ms`（前一轮并行门槛 $0.8\times$ 开销，前一轮内联门槛 $1.2\times$ 开销），仅当节省超过门槛时经 `WorkerPool::scoped_dag` 分派，汇合后按注册顺序回放 `Commands`。

#### `HiGenRuntime`、流送视角预测与视口输入 / HUD

- **[程序化散布](../../crates/engine-sim/src/higen.rs)**　`WorldStreaming` 将 `HiGenScheduler` 生成的视觉实例与碰撞代理一起挂为 `FastGeoPage`。世界持有页面，生成器按 `HiGenCellKey` 记录弱引用。离开清理半径或通过 `install_higen` 更换生成器时，仅卸下仍对应原发布对象的页。同键替换的新页保留，提前卸载的页可立即释放。离线装配与实时仿真使用同一交接逻辑。
- **流送视角预测（`SimRuntime::stream_world`）**　在后期变换前采样相机，`StreamSources.authority` 取仿真原点，`view` 取相机位置。连续帧按位置差乘 $t / \max(\text{view\_dt}, 0.001)$ 计算预测偏移。同步路径的 $t$ 取配置的 `lookahead_s`，异步路径由[近期激活耗时](engine-world.md#视角切换与预热)调节。两条路径都按 `prediction_limit_m` 或区块边长限幅。历史重置、视图时间不前进或单帧跨越 $\ge 1$ 个区块边长时关闭预测。同步与异步路径共享来源与视锥（`stream_sync_view` / `stream_frame_view`），随后推进静态归档与 HiGen。
- **视口输入**　经 `engine_sim::{InputEvent, input_keys}` 复用 [engine-input](engine-input.md) 纯数据契约。`CameraController::route_input` 在跟随模式且存在 `SceneControls` 时将操作交由场景，否则交由相机。`ToggleTour` 与 `Reset` 同时清空两边输入。合并键盘与摇杆时仅限幅最大长度以保留微调量，鼠标位移单次积分。`SceneControls::sample` 仅向被控实体输出 `PlayerInput`，暂停帧保留按下边缘直至继续，每帧清空拖动与滚轮增量。
- **独立游戏动作**　[输入录像](../../crates/engine-sim/src/game/replay.rs)直接解码到单个有序队列，同帧事件保持文件顺序，漏读时保留下一项并报错。[GameInput](../../crates/engine-sim/src/game.rs) 每批更新一次，`reset` 只表示本批发生过复位。先清除上批传给 Mover 的边缘，再处理复位后的新事件。项目在 `PreMovement` 把动作名映射到 `PlayerInput.actions` 的独立槽位，`AgentBehavior` 原样送入 `MoverInputCmd.actions`。暂停是否丢弃待处理手势由项目决定，[跑酷策略](engine-parkour.md)在清空输入时取消未完成的双击。
- **自定义 HUD 与文档测试**　场景经 `SceneBuilder::add_extractor` 注册 `WorldExtractor`，在 `extract` 中只读访问世界，通过 `ctx.extensions.merge::<HudFrame>()` 追加图元。宿主在[封存快照](../render-snapshot.md)前追加内置诊断，分块与绘制见 [engine-hud](engine-hud.md)。`cargo test --doc -p engine-sim` 直接编译并运行 [HUD 手册](engine-hud.md) 中的两个示例。

## 修改与扩展

新增场景系统时先确定执行阶段、读写集合、睡眠和卸载行为。若需要传递帧数据，注册 `WorldExtractor` 并明确扩展合并规则。时间事件要使用共享游戏时钟，不从墙钟重新计算。

### 构建与执行入口

[场景构建](../../crates/engine-sim/src/scene/mod.rs)、[系统图](../../crates/engine-sim/src/graph.rs)、[无头仿真](../../crates/engine-sim/src/sim_runtime.rs)和[提取器](../../crates/engine-sim/src/extractor.rs)可在不创建设备时验证。系统标签和产物顺序以图声明为准。
[作者接口](../../crates/engine-sim/src/authoring.rs) 集中导出场景构建所需的资产、世界、物理、运动、动画、生态与特效类型。场景包通过 `engine_sim::authoring`、仿真 API 与 `engine_render_api` 访问引擎能力：局部实例染色使用 `TintComponent`，大范围地表调色与积雪通过 `GpuWorldSurfaceParams` 资源由环境提取器写入每帧渲染配置。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-sim`。

核对暂停、单步、掉帧补步和镜头切换时的步号、消息与提取顺序。资源缺失先区分尚未发布、已降为 Loaded 和已卸载，再查仿真域是否激活。

- [物理回归](../../crates/engine-sim/src/simulation/tests/bodies.rs)用射线核对事件断档后的平台位置，并通过 `PhysicsInputBuffer`、`QueryWorld` 和 Mover 核对弹跳、支撑保持与重新绑定。测试直接在物理输入包中指定表面冲量。
- [休眠回归](../../crates/engine-sim/src/simulation/tests/agents.rs)在 2,048 个角色中核对激活后传送的去重、检查数和次帧唤醒，并验证槽位复用后的后台计时。[散布回归](../../crates/engine-sim/src/higen.rs)核对更换生成器后查询碰撞体的数量、旧页释放及同键新页是否保留。
- [跨区回归](../../crates/engine-sim/src/sim_runtime/tests.rs)从 `PreMovement` 连续传送禁用角色，核对根与子部件的区块、提取位置及运动历史。[暂停回归](../../crates/engine-sim/src/sim_runtime/tests/teleports.rs)分别检查普通与固定步动画的脚部锁定，以及运动学和动力学骨骼在跨区当帧、次帧和恢复动画时的查询与局部姿态。
- [姿态回归](../../crates/engine-sim/src/sim_runtime/animation/publication/tests.rs)交替归还两块缓冲，检查休眠角色的矩阵和恢复次数。[调度回归](../../crates/engine-sim/src/graph/tests.rs)核对注册失败后的同名重试及不连续节点的内联、并行提交顺序。

参阅 [engine-render-api](engine-render-api.md) · [scene-afterlight](scene-afterlight.md) · [scene-meadow](scene-meadow.md)。
