# 世界分区与 ECS

[首页](../README.md) · [模块索引](modules.md) · [Highpass 验收](highpass.md)

## 从一个角色理解存储边界

游戏线程持有 `World`，场景通过 `SceneBuilder::world()` 和 `systems()` 注册数据、资源和行为。模拟过程中只保留完整 `EntityId`。带代次的 ID 仅在所属 World 内有效。异步作业、变更游标和长期缓存还需保存 `world_id()`，切换世界时重建。

| 模块 | 负责的数据与边界 |
| --- | --- |
| [EntityRegistry](../crates/engine-world/src/world/registry.rs) | 一次代次检查定位空间块行和可选的原型表行。`location(id)` 返回只读定位，`archetype_row()` 对空签名返回 `None`。 |
| [SpatialStore](../crates/engine-world/src/world/spatial.rs) | 管理 64 KiB SoA 块、常驻层双精度位置、脏迁移和块槽位。空间分区和 ECS 的分块任务使用各自的行序。 |
| [WorldPartition](../crates/engine-world/src/world/partition.rs) | 管理分区来源、窗口索引、异步准备队列、额外模拟中心，以及已从原区迁出的对象。 |
| [Components](../crates/engine-world/src/ecs/archetype.rs) | 可选类型集合对应原型表，包含密排的值列和变更时间。World 资源按类型独立保存，每种类型在本世界只有一个资源实例。 |
| [Relations 与 Activity](../crates/engine-world/src/world.rs) | 前者管理层级、名称、骨骼挂接和组合体绑定，后者统计实体与植被并记录物理激活事件。 |

通过 `config()`、`chunk()`、`arena()` 和 `name()` 读取配置与空间数据。写入经过 `set_world_transform`、`set_tags`、`attach`、`detach` 和 `set_bone_attachment`。重挂接时检查环，拒绝后保留旧层级。更换父级、解绑或退役父级时清除失效的骨骼挂接。

| 操作 | 必须变化的内容 | 保留的内容 |
| --- | --- | --- |
| 跨越空间边界及迟滞带 | 迁移块行、修正被交换行及注册表 | 完整 ID 和可选组件 |
| 添加或删除一种组件 | 转移原型表中的共有列，回填换行索引 | 空间块、变换、实体代次 |
| 替换已有值 | 直接写入列中的原位置 | 两种行索引 |
| 暂停 NPC | 关闭模拟标记、撤销碰撞体 | 控制器、动画实例、最后显示姿态 |
| 销毁实体 | 退役编号、清空组件、解除关系和发出退出事件 | 下次复用编号时用新代次 |

## 批量结构变更与查询

[Bundle](../crates/engine-world/src/ecs/bundle.rs) 支持 1 到 6 个不同组件类型的元组。`insert_bundle_batch` 先排除失效句柄，按源签名求目标并预留容量。每个实体直接迁往最终原型，保留共有列的时间戳，再写入元组。重复 ID 按输入顺序覆盖，返回值计有效条目。`insert_batch` 使用单元素元组。`spawn_batch` 遇到空间分配失败会销毁本批已创建的实体。已有实体的修改和已经产生的生命周期事件不会整体回滚。

`query_batches` 通过类型到表的索引取得对齐切片。`query2`、`query3` 与类型化系统缓存匹配表号。首次从最短类型索引筛选，创建新签名时清空计划，包括此前未命中的查询。缓存只存表号，迁移和交换删除后重新借用当前切片。行号只在没有结构变化的借用期间有效。

### 增量消费者

[变更追踪](../crates/engine-world/src/ecs/changes.rs) 使用世界内单调递增的 `u64` 时钟，独立于画面帧号。`component_ticks::<T>(id)` 给出首次添加与最后修改时刻。`query_added` 和 `query_changed` 只返回仍存在且时间严格晚于游标的行，先跳过没有更新的列。替换已有值只更新修改时刻。可变借用保守地记作写访问，按表借用时会标记所有被借用的行，初筛后仍可比较实际值。

每个消费者独立保存世界编号和最后一次成功处理的 `change_tick()`。先处理 `removed_since::<T>(tick)`，再处理 `query_changed::<T>(tick)`，最后推进自己的游标。这保证同一轮删除再添加能取到新值。每种类型保留最近 4096 条移除事件，包括退役实体。返回 `None` 时要丢弃旧投影并从当前全量恢复。切换世界也要重建。内存开销包括每个可选组件值 16 字节时间戳，以及类型索引和移除记录。

## 在场景包中添加一个系统

```rust
use engine_render_core::RenderComponent;
use engine_runtime::scene::SceneBuilder;
struct Fade(f32);

fn install(scene: &mut SceneBuilder<'_>) {
    scene.systems().add_write::<Fade>(|_, fade, ctx, _| {
        fade.0 = (fade.0 + ctx.dt).min(1.0);
    });
    scene.systems().add_with::<RenderComponent, Fade>(|_, draw, fade, _, _| {
        draw.tint = Some([fade.0, fade.0, fade.0, 1.0]);
    });
}
```

例如给灯笼调用 `scene.world().insert_bundle(id, (Fade(0.0), RenderComponent::default()))`。两个类型共存时才会进入第二个系统。Highpass 的实际例子见[吊灯构建](../scenes/highpass/src/lib.rs)。

### 系统图与提交点

[Schedule](../crates/engine-world/src/ecs/schedule.rs) 从 `add_read`、`add_write`、`add_with` 的回调类型推导列访问。`World::insert_resource` 放入世界资源，`add_with_resource::<A, R>` 写组件 A 并读资源 R，`add_resource_mut::<R>` 独占写资源 R 一次。资源与同类型组件分别检查，缺少必需资源时该组返回错误。需要任意世界访问的 `add` 或 `SceneBuilder::add_system` 单独执行。

注册返回 `SystemId`。`set_phase(id, Phase::Animation)` 选择阶段，默认 `PreSimulation`。`after(consumer, producer)` 添加显式前驱。同阶段的读写、写读、写写冲突按注册顺序连边，只读访问可共享。`validate()` 可在构建完成后检查循环和反向跨阶段依赖。执行前按拓扑分组并缓存，增改系统或依赖时重新编译。`stage_count()` 统计各阶段的执行组总数。

工作池可同时调度无冲突系统。每张匹配表按 256 行拆分，单个大系统也能利用多核。小批次走串行路径。每个任务拥有独立的 `Commands`，合并顺序固定为系统注册顺序、原型表顺序和分块内行序。直接写列在后续执行组可见。生成、销毁和通过命令发出的结构变更在当前阶段末可见。若下游必须看见命令效果，将它安排到后续阶段。`after` 仅约束执行，不提前提交。分配出错时已经执行的命令保留，剩余命令丢弃。

`Schedule::run` 和 `run_parallel` 各顺序经过所有阶段一次。实际引擎逐阶段调用 `run_phase`，固定步由运行时累积时间。物理线程、Mover 和 UAF 保留各自的工作池或任务接口。详见[帧阶段表](modules/engine-runtime.md)。

## 一帧内谁写变换

1. [Runtime](../crates/engine-runtime/src/runtime.rs) 收取上一份物理输出。模拟位置写回 World，显示插值进入临时表。
2. [分区](../crates/engine-world/src/world/partition.rs) 先处理脏迁移，再按最近模拟中心和当前、预测视点决定目标。已驻留集合也进入候选，确保大跳转能卸载旧区域。
3. 提交场景系统后，`AgentSets` 按需修复池下标，`AgentActivity` 统一角色、物理和动画启停。`AgentPart` 标记随角色销毁的外观实体。普通父子链接只表示关系。
4. `BodyBindings` 汇总进入、离开和资产重试。未到达查询快照的新碰撞层会阻止角色提前迈步。Mover 更新根位置，物理后端接收运动学目标。
5. UAF 求值后，`BoneCollider` 根据源姿态更新运动学骨骼或驱动动力学关节。混合结果写显示矩阵。完成后再迁移当帧移动实体、发送物理包并提取快照。

## 人群更新与快照复用

[AgentSets](../crates/engine-runtime/src/simulation/agents.rs) 在模拟前维护角色池的有序工作列表。首次建立、池长度变化、角色退役或移除日志溢出时修复槽号和外观归属。平时只复查正在模拟的角色、改变策略的角色、收到物理活动通知的角色和跨越距离带的休眠角色。休眠索引使用 XZ 网格和冻结时的位置。模拟中心移动时先检查格子与距离，瞬移时还检查旧后台集合。`checked` 只统计进入 ECS 复查的数量。

| 活动状态 | Mover 与物理 | 动画及行为 |
| --- | --- | --- |
| Active | 等待支撑碰撞快照就绪后正常移动，胶囊和骨骼体激活 | 逐帧姿态或等待可用的查询数据 |
| Reduced | 与 Active 相同 | 投影高度和 `AgentPolicy.max_pose_hz` 限制姿态求值，过渡和关键动作可立即刷新。每帧仍执行图更新与插值。 |
| Background | 保留位置和速度，撤销碰撞体 | 在预取范围内按模拟时间约 4 Hz 调用 `AgentBehavior::background`。默认空操作，游戏可在行为对象中更新计划。 |
| Dormant | 撤销碰撞体 | 超出范围或 `enabled=false`，冻结姿态与行为 |

`EngineRuntime::npcs()` 提供只读切片，`agent(id)` 校验代次和槽号。调度时按槽位有序借用互斥的控制器和 UAF 实例，首帧无姿态的远处角色单独补一次显示姿态。显示阶段还会为所有有姿态的角色打包蒙皮切片。`SkinSlices` 通过稀疏页定位当帧稠密行，核对代次后读取角色或部件的矩阵范围。骨骼绑定变化时重建归属，否则按角色活动变化与物理事件同步。`agent_counts()` 可读取各层数量，Highpass 的 `Agent sets` 行输出各层及复查、冷启动和后台更新的帧均值。

[RenderWorld](../crates/engine-render-core/src/snapshot/extract.rs) 持有独立的 `RenderComponent` 游标和静态页。新增、修改和移除只使关联块重新提取。可见性、网格和材质变化会中断运动历史，已有覆盖的染色与投影变化保留历史。显式网格优先于组合体。灯光独立打包，隐藏外观不会自动关灯。

每帧的 `RenderScene` 按原空间遍历顺序交错引用静态页和动态切片。`instances()` 顺序遍历，`instance_batches()` 取得连续切片，`instance_count()` 返回总数。渲染线程借用快照，静态数据可跨帧共享。当前和上一帧的位置都用双精度存储，消费时按目标原点换算。物理骨骼的历史来自上次显示姿态。详见[渲染快照](modules/engine-render-core.md)与[新旧版本对照](highpass-p03.md)。

## 大世界的适用范围

`set_simulation_origins` 替换所有额外中心，空切片清除它们。`EngineRuntime.simulation_origin` 是主模拟中心的可选覆盖，默认跟随镜头。所有中心都在同一世界中计算 XZ 距离并使用退出迟滞。多中心仍共用一套单精度 Rapier 求解器和一个浮动原点，不能保证相隔很远的模拟岛同时具有近原点精度。CPU 分区和 GPU 页缓存分别管理。Highpass 的蓝图在建场时生成，外部分区文件路径另见[场景加载](scenes.md)。

## 验证

[角色集合与分区实测](highpass-p45.md) 记录休眠索引、跨区、文件加载与大分区发布结果。

```powershell
cargo test --locked -p engine-world -p engine-runtime -p engine-render-core
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```

第一组覆盖原型表换行、共享只读列、顺序提交、12,000 个分区的索引对照、缓存失效与蒙皮重投影。第二组需要 Vulkan 和场景资产。
