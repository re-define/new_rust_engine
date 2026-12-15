# World ECS、流式驻留与快照

[双系统图](system-graphs.md) · [场景包与分区格式](scenes.md) · [渲染 ECS](rendering.md) · [Highpass 实测](dual-ecs-benchmark.md)

[架构评审](ecs-review.md)对照两种作业调度和命令提交时机。驻留和布局可分别查看[流式加载](streaming.md)与[内存分布](memory-layout.md)。

[架构总览](architecture.md)给出 World、物理和渲染的完整交接顺序。[流送排查](operations.md#流送和资源)说明如何区分分区、组件页、几何页和阴影页。

## 从一次换区理解内存布局

穿过 Highpass 的拱门时，树干和树冠由独立表示树选页，GPU 按视图选择几何簇。路面碰撞和互动实体按 World 格加载，角色跨格时可以保留控制器和动画状态。空间索引和组件列通过带代次的实体句柄连接。没有玩法身份的视觉行直接走[静态块](streaming.md)。

| 所有者 | 数据和职责 |
| --- | --- |
| [EntityRegistry](../crates/engine-world/src/world/registry.rs) | 先验证 `EntityId.index + generation`。`World::location` 定位空间块行，`archetype_row()` 返回可选的原型、页和行。跨世界缓存还要核对 `world_id()` |
| [SpatialStore](../crates/engine-world/src/world/spatial.rs) | 一个 64 KiB [空间块](../crates/engine-world/src/block_soa.rs) 包含 736 行 ID、空间和模拟标签、局部变换、包围球。常驻实体保留双精度位置，分区实体以单元原点还原世界位置 |
| [Archetype](../crates/engine-world/src/ecs/pages.rs) | 同一组件签名共享布局，每个类型在页内单独连续排列。单元作者数据按坐标拥有页，运行时实体使用公共页池。无扩展组件的实体可以只占空间行 |
| [WorldPartition](../crates/engine-world/src/world/partition.rs) | 管理来源、空间窗口、异步任务、正在构建的层、激活与退出，以及从作者层迁出并继续存活的实体 |
| [World 资源](../crates/engine-world/src/ecs.rs) | 一个类型在当前 World 有一个值，如 `SceneQueries`。访问资源和访问同名实体组件属于不同的依赖 |

每种签名按类型排序，同一签名的页共享一份只读目录。每页把各列元数据紧密排放，读取宽签名时可对目录二分查找。分区发布时将暂存目录换成世界内的共享目录。

每种签名用 `EntityId`、各列值和变更时间戳的大小估算行数。以 32 KiB 为目标，取不超过估算值的 2 的幂，范围 1 到 512 行。同一所有者的第一页按需增长，写满后追加的整页一次预留所有列，减少反复扩容。32 KiB 是逻辑预算，列容器、掩码及组件持有的堆内存另计。每个签名最多保留 8 个空页的列存储以供复用。`component_page_stats()` 返回行数、活跃行数、运行时页、单元页及缓存页。

- **进入**。视图、预测视点和模拟中心给出目标驻留状态。后台读取、校验和准备数据。大层按帧预算构建，预留的 ID 在发布前保持不可用，暂存组件也不会被查询命中。完成后同步发布空间位置、组件页和物理事件，取消时回收预留资源。
- **切换**　共享行贯穿 `ProxyOnly`、`LoadedDormant` 与 `ActiveSim`。远景和详细附加层按需原子替换。`ActiveSim` 表示有模拟需求，具体系统各看一位。切换活动位不改原型，也不强制重建静态渲染列。
- **移动**。标为可移动的实体在变换更新时进入脏迁移集合。越过边界和迟滞带后迁移空间行并修复被交换的行。作者实体离开源单元后，其组件转入运行时页，来源记录防止回载时生成副本。普通运行时角色跨区时只更新空间归属。
- **退出**。整层移除时先释放该层拥有的组件页，逐个退役实体代次和关系并发送退出事件。父子层级使用双向兄弟链，删除单个子节点时直接改写相邻链接，移除父节点只需走一遍其直接子节点。单独删除用页内末行补位。失效 ID 不会命中后续复用该索引的对象。`Unloaded` 仍然保留可重载的蓝图或文件来源。

## 高度与代理范围

`proxy_horizon` 按视点和预测位置中较高的 Y 扩大地平线。配置 `view_coverage` 后，精确测试还使用格边界、镜头视场和朝向，候选索引使用包含整个扇区的搜索半径。模拟中心单独驱动各域。超过 4,096 个来源的稀疏地图使用窗口查询，表示树另建根索引。见[场景流送](scenes.md#驻留与更新)。

## 场景代码和组件

`EntitySpawnDesc`、JSON 和 `.wcell` 是输入格式。[生成逻辑](../crates/engine-world/src/ecs/presentation.rs)按最终签名写入页。`VISIBLE`、`CAST_SHADOW`、`CLUSTER_LOD` 和 `TRADITIONAL_MESH` 在创建时转换为渲染组件，最后一个显式要求普通网格。运行中通过组件更改显示，`World::set_tags` 用于空间和模拟状态。

| 组件 | 作用 |
| --- | --- |
| `MeshComponent` 或 `AssemblyComponent` | 网格或组合体的资产 ID。创建时有效的组合体优先。运行中切换类型需移除旧的几何绑定 |
| `ClusterGeometryComponent` | `GeometryMode::Auto`、`Traditional`、`ClusterLod` 和是否允许体素后备表示。网格资格及设备能力仍参与最终选择 |
| `MaterialComponent`、`MaterialInstanceComponent`、`TextureOverrideComponent` | 分别保存基础材质、参数集和纹理集的 ID。单个实例的乘色放在 `TintComponent` |
| `VisibilityComponent`、`ShadowComponent` | 显示与投影策略独立。缺省投影关闭，单独关闭显示时写 `VisibilityComponent(false)` |
| `SkeletonComponent`、`SkinComponent` | 骨架资产和姿态来源可以不同。衣物、装备可共享另一实体的骨骼矩阵切片 |
| `BoneSocketAttachment`、`AgentPart` | 挂点和生命周期关系。用 `set_bone_attachment` 同步更新层级。随角色退役的外观需要显式 `AgentPart(owner)` |
| `LightComponent`、`NameComponent`、`PhysicsProxyComponent` | 独立灯光、名称和流式碰撞代理。给网格添加名字无需复制几何资产 |

### 添加一个按页运行的场景系统

在 `scenes/<name>/src/` 定义自己的组件和行为。这里以脉冲标记驱动已有的实例颜色。调用者为需要更新的实体插入 `Pulse` 和 `TintComponent` 即可。

```rust
use engine_runtime::scene::SceneBuilder;
use engine_world::{Phase, TintComponent};

struct Pulse { speed: f32 }

fn register(scene: &mut SceneBuilder<'_>) {
    let schedule = scene.systems();
    let id = schedule.add_with::<TintComponent, Pulse>(|_, tint, pulse, ctx, _| {
        let t = ctx.time.game_end_s as f32 * pulse.speed;
        tint.0[0] = 0.7 + 0.3 * t.sin();
    });
    schedule.set_name(id, "PulseTint");
    schedule.set_phase(id, Phase::PreSimulation);
}
```

`Send + Sync + 'static` 的类型自动符合组件约束。`add_read` 和 `add_write` 操作一列，`add_with` 同时读另一列，`add_with_resource` 读取全局资源，`add_resource_mut` 更新资源。`add` 接收独占 World。跨引擎节点插入只读查询和延迟命令可用 `scene.world_graph().add`，示例见[系统图](system-graphs.md)。

[Schedule](../crates/engine-world/src/ecs/schedule.rs) 默认使用 `PreSimulation`。该阶段以及 `FixedSimulation` 和 `Animation` 默认只遍历活跃行，`set_active_only` 可以覆盖。一个执行批次有多个页任务且总行数达到 256 时可分配给工作池。不同系统和同一系统的不同页都能并行。无论实际执行顺序如何，列写入在后续批次可见，结构命令在阶段末按依赖批次、声明、页和行的顺序提交。若下游必须看到新组件，把它放在下一阶段。`after` 不会提前提交结构命令。

## 批量操作和变更游标

按组件类型扫描全部行时使用 `query_batches`。若调用者已经有一批角色 ID，`let mut read = world.column_reader::<MoverComponent>()` 返回只读查询函数。连续的 `read(id)` 会复用上次命中的页切片。每次先检查实体代次，换签名或跨页时重新定位。函数持有 World 的共享借用，批量读完再写回。角色激活、移动和姿态发布都用这条路径。

- `insert_batch` 和 `insert_bundle_batch` 按目标签名迁移，保留未变组件的时间戳。元组支持 1 到 6 个不同类型。重复输入按顺序覆盖，失效 ID 跳过。`spawn_batch` 遇到空间分配失败会销毁本批已创建的实体。命令队列失败时已执行编辑保留，尚未执行的命令丢弃。
- `query_batches` 借用对齐的数据切片。`query`、`query2`、`query3` 遍历匹配原型，`query_active` 过滤休眠行。缓存的是匹配表号，结构变更后重新借用当前页。请勿跨帧保存行号、指针或 GPU 槽号。
- `query_domain::<T>(SimulationDomain::…)` 读取某个域的有效行。每页保存活动并集和物理、动画、Mover、AI 的独立掩码，调用 `Schedule::set_domain` 可以为系统指定范围。`PreMovement` 默认选择 Mover，动画阶段使用动画域。
- [`select_mut` 和 `select_pair_mut`](../crates/engine-world/src/ecs/select.rs) 适用于稀疏角色集合。先按原型、页、行排列，然后分离可变借用。结果恢复调用者顺序，缺失或已回收的行产生 `None`，重复可变访问同一个活实体会报错。
- 每个消费者保存自己的 `(world_id, change_tick)`。[变更追踪](../crates/engine-world/src/ecs/changes.rs) 用类型及页上的时间上界和掩码跳过冷数据，再用行时间戳精确筛选。`query_added`、`query_changed` 只返回时间严格晚于游标且仍存在的行。借用可变列会保守地标记写入。
- `removed_since::<T>` 每类最多保留 4,096 条删除记录。整页删除共享同一个时间戳，若这个时间戳自身就放不下，整组丢弃并记录失效边界。`Some` 可迭代，`None` 表示消费者已经错过删除，需要重建投影。只在成功处理完当前批次后推进游标。资产注册表有独立修订号。

## 角色、物理与动画

`NpcAgent` 提供角色初始化数据。`SceneBuilder::add_agent` 在构造时保留注册顺序，运行时可用 `EngineRuntime::add_agent`。在 `Commands::spawn` 的初始化回调中用 `agent.install(world)`，在只读任务中可用 `agent.enqueue(commands)` 绑定已发布的带代次实体。`.wcell` 保存场景数据，Rust 行为由场景系统在发布后装配。要让角色在本帧移动，最迟在 `AgentActivity` 前完成提交。

1. `PhysicsReceive` 领取上次提交。`PhysicsFeedback` 导入动态位姿和接触，`PhysicsWriteback` 写回刚体，`PostPhysics` 可读取这些反馈。
2. `WorldStreaming` 更新驻留和域状态。`StreamingCommit` 可装配游戏组件。`AgentActivity` 在 `PreSimulation` 前更新稳定 ID 工作表，优先复查活动、跨带、改策略和刚进入的角色。`AgentPolicy` 控制启停及非关键姿态频率，后台行为约每 0.25 秒执行一次。
3. `PreSimulation` 读取本帧的域状态。`FixedSimulation` 按[统一的 60 Hz 步号](engine-time.md)执行。每个固定回调从 `ctx.step_id` 取步号。运动暂停时动画仍可更新，恢复时分别处理运动和显示历史。
4. `PhysicsBindings` 收集驻留事件、碰撞代理变更、变换写入、延迟资产和骨骼绑定。`SceneQuery` 更新同步查询树。场景在 `PreMovement` 可主动查询，然后 `NpcMover` 按步探测、选片、适配轨迹并扫掠移动。`CharacterQueries` 统一发布角色新位姿和胶囊高度。
5. `EvaluateAnimation` 使用 `MoverComponent` 的运动结果、命中和过渡状态，在 `UafInstance` 列上运行[动画图](uaf.md)。关键状态和投影高度大于 48 像素的角色逐帧更新，其他角色按高度选择 30 或 15 Hz 的基础频率。
6. `PhysicalPose` 处理骨骼物理和显示矩阵，`BoneQueries` 同步代理，`PhysicsSimulation` 提交本帧物理输入。骨骼挂点、晚期变换、迁移及快照提取可与求解重叠。`engine.agent(id)`、`engine.npcs()` 和 `engine.agent_ids()` 提供当前视图。

## 快照边界

[`ExtractionCache`](../crates/engine-render-core/src/snapshot.rs) 持有显示覆盖和增量投影。`RenderWorld` 根据变更游标更新绑定，网格和组合体通过资产到块的反向索引失效。静态块共享不可变页，动态行写入可回收列。交换世界、代次复用、几何或姿态来源变化要切断旧历史，单独修改颜色和投影开关保留运动历史。瞬移时可显式调用 `invalidate_motion(id)`。

系统图的 `RenderExtraction` 是场景最后一次提交渲染编辑的入口。`ExtractSnapshot` 完成后，`EndFrame` 发出的修改留给下一帧。渲染线程只拿到本次发布的快照及按句柄访问的资源。具体列、材质变体和指令生成见[渲染手册](rendering.md)。

## 验证

```powershell
cargo test --locked -p engine-world -p engine-runtime -p engine-render-core
cargo run --release --locked -p engine-world --example partition_bench -- 1000000 4 wcell
cargo run --release --locked -p engine-world --example partition_bench -- 1000000 4 wcell mesh
cargo run --release --locked -p engine-world --example partition_bench -- 8192 4 wcell linked
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```

分区探针对 16 个单元检查行预算和完整发布。默认测试空间行，`mesh` 增加网格、材质、色调、可见性、阴影及簇策略，`linked` 再挂到同一个常驻父节点。后两者分别验证完整发布和卸载。这些测试只测 CPU，模型和材质使用共享的测试 ID。带真实资产的测量见[Highpass 对照](dual-ecs-benchmark.md)。
