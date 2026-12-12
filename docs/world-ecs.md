# 世界分区与 ECS

## 当前能力与边界

当前引擎可以让相机离开角色，继续模拟角色附近的世界，同时为相机加载别处的细节和代理。将 `EngineRuntime::simulation_origin` 设为角色的世界坐标，镜头只影响视点、预测位置和姿态更新频率。省略该值时，模拟中心跟随相机。每个世界目前只有一个模拟中心。静态分区按区块中心测距，迁移出的活动对象和 NPC 按自身位置测距。两者共享进入半径和退出滞回。角色中心和最近脚下支撑体所属的流送分区都要进入 `ActiveSim`，控制器才会继续移动。若静态碰撞刚提交或代理资源缺失，角色保留上一次姿态并等待下一份可用查询快照。

| 数据 | 谁管理 | 跨区或卸载时的行为 |
| --- | --- | --- |
| 静态建筑、地表、植被和远景代理 | [世界分区](../crates/engine-world/src/world.rs) | 按区块中心切换四级驻留状态。代理与细节相互替换，卸载时收回所属行和扩展组件。 |
| 蓝图中带 `MOVABLE` 的实体 | 首次跨区后由运行时管理 | 保留 `EntityId` 和组件。原区重载时，跳过仍有存活实例的来源行。以当前位置判断模拟距离。 |
| 场景直接生成的实体 | 场景系统 | 自动流送保留它们。除 NPC 等有专门策略的对象外，场景负责设置激活和销毁条件。显式 `unload_chunk` 会销毁指定空间块中的运行时实体。 |
| NPC 的 Mover、行为与 UAF | [运行时](../crates/engine-runtime/src/runtime.rs) | 角色状态保留在 `NpcAgent` 数组。`AgentActivity` 控制更新，远处无姿态的角色可先初始化一次显示姿态，无需推进控制器或生成刚体。 |
| 刚体和触发器 | [模拟绑定](../crates/engine-runtime/src/simulation.rs) 与 Rapier | 首次激活时解析碰撞代理或直接注册的配置。休眠时移除刚体，唤醒时按实体当前位置和配置偏移重建。动态刚体恢复最近的线速度，角色胶囊由 Mover 提交目标。接触缓存、角速度变化等求解器内部状态未保存。 |

[四级驻留半径及提交预算](scenes.md#驻留与更新) 可由场景清单覆盖。几何页、虚拟纹理页和阴影页仍各自处理 GPU 反馈。几何已显示不能保证脚下的碰撞体已经进入本次移动查询。

## 在场景包中添加一个系统

[World](../crates/engine-world/src/ecs.rs) 的空间、变换和渲染数据沿用 64 KiB 分块的 SoA 列。可选组件按 Rust 类型分别存入连续数组，每个数组通过带代次的 `EntityId` 定位。组件需满足 `Send + Sync + 'static`。同一实体同一类型只保留一个值，可以用不同的结构体表达多个用途。

下例放在 `scenes/<name>/src/`。每个场景构建时注册一次系统，需要限时存在的道具在创建后附上 `Lifetime`。

```rust
use engine_runtime::scene::SceneBuilder;
use engine_world::EntitySpawnDesc;

struct Lifetime(f32);

fn install_lifetimes(scene: &mut SceneBuilder<'_>) {
    scene.add_system(|world, ctx, commands| {
        for (entity, life) in world.query_mut::<Lifetime>() {
            life.0 -= ctx.dt;
            if life.0 <= 0.0 {
                commands.despawn(entity);
            }
        }
    });
}

fn spawn_temporary(scene: &mut SceneBuilder<'_>, desc: EntitySpawnDesc) -> anyhow::Result<()> {
    let world = scene.world();
    let id = world.spawn(desc)?;
    world.insert_component(id, Lifetime(3.0));
    Ok(())
}
```

- `query` 和 `query_mut` 遍历单列。`query2` 选较短的列驱动只读交集。`for_each_mut_with::<A, B>` 写 A、读 B，要求两种类型不同。`for_each_tagged` 直接过滤内置标签。
- 查询默认包括休眠实体。上例按帧时间计时，适合即使离屏也要到期的道具。需要暂停的玩法应显式判断模拟范围或活动状态。
- 系统按注册顺序串行执行。直接写组件会影响后续系统。`Commands` 的生成、销毁、变换与组件增删等到本阶段末尾按记录顺序提交。`commands.spawn(desc, |world, id| { ... })` 在分配成功后初始化组件。分配失败时已提交的操作保留，余下命令丢弃，错误向上传递。
- 删除组件可能把数组末尾的值换入空位。不要把数组下标、块内行号或查询顺序当作稳定身份。实体销毁后旧代次的命令无法修改新实体。自定义组件目前只在内存中存在，重新实例化的蓝图行需要重新附加。
- 旧代码若直接修改 `EngineRuntime` 的 `rotation_motors`、`pending_physics_spawns` 或 `pending_trigger_zones`，请改用 [SceneBuilder](../crates/engine-runtime/src/scene.rs) 的 `add_motor`、`register_physics_body` 和 `register_trigger_zone`。旋转电机现在每个实体一个组件。

## 一帧内谁写变换

1. 游戏线程收取上次 [Rapier](../crates/engine-physics/src/thread.rs) 输出。动态刚体回写模拟姿态。NPC 从接触事件读取冲量，角色根变换和速度始终由 [NpcMoverSystem](mover.md) 维护。显示插值只用于渲染。
2. `World` 先处理已经跨界的脏行，再决定区块驻留。大地图通过按 Z、X 排序的区块索引查询视点、预测位置和模拟中心附近的候选，同时复查已驻留区块以处理退出滞回。小地图或覆盖范围很大时直接遍历。新增来源后首次查询需要重排索引。
3. 分区提交后执行 ECS 系统并提交延迟命令。NPC 按脚底位置决定是否活跃。物理绑定合并同帧的进入与退出，根据最终状态提交一次变更。缺少代理资源时等资产版本变化再重试。手动注册的刚体与流送代理共用退出路径。
4. Mover 读取上一份查询快照。角色控制器负责角色根变换，运动学物体由系统向物理线程提供目标。UAF 使用控制器轨迹及接触反馈，按投影尺寸和关键动作降频，批量并行求值。避免让自定义系统和控制器同时驱动同一根变换。
5. 在生成渲染快照前，再迁移本帧移动的对象。渲染使用独立的快照和插值姿态，不把显示坐标写回模拟。ECS 系统接收游戏帧的 `dt`，物理线程与 Mover 分别维护固定步长的时间累积。

## 人群更新与快照复用

- 自定义 `AgentBehavior` 默认串行。仅当控制器只写自身状态、读取不可变查询快照、不依赖其他角色的更新次序时，才让 `parallel_safe()` 返回 `true`。[示例场景行为](../scenes/shared/src/actors.rs) 已启用。存在任何未声明安全的活动控制器时，整批顺序执行。
- 当前至少 64 个待处理角色且有多个工作线程时，符合条件的控制器及脚部射线查询可以分批执行。工作线程只写各自的角色与输出。主线程按原顺序写入世界变换、运动扭曲目标和物理输入。随后 [UAF](../crates/engine-uaf/src/traits.rs) 独立并行计算姿态。
- [渲染线程](../crates/engine-runtime/src/render_thread.rs) 完成快照读取后通过原有回复通道归还对象和蒙皮矩阵数组。流水线通常在第 N 帧复用 N−2 帧的容量，游戏线程无需等待当前渲染结束。每次重新填充都会清空长度。单个数组超过 4 MiB 且容量超过当前需求四倍时释放多余容量。

## 大世界下一步

| 优先级 | 当前风险 | 建议改造与验收 |
| --- | --- | --- |
| 1 | 已知支撑体的来源区可阻止角色在桥面卸载时坠落。高速移动、首次接触的跨区碰撞体和瞬移落点仍可能超出已准备范围。 | 独立调度碰撞预取。为玩家、载具和传送落点保留多个模拟来源及各自的安全半径。物理线程回传区域版本和查询就绪状态后，再放开对应角色的移动。压力测试断言落点不会穿地、旧区域不会残留碰撞。 |
| 2 | 内存蓝图仍持有源描述。文件来源一次解析整份 JSON。单个准备线程、32 个待处理请求与整块提交使超大区块可能突破预算。 | 分离目录、代理、碰撞和细节数据，按字节与时间限制预读和构建。后台分批准备，主线程在完整可用时统一切换。跟踪请求等待时间、取消率、提交 p95/p99、峰值常驻内存。同时把编辑器的 `chunk_grid_summary` 改为按窗口查询或增量更新。它仍会枚举全部已知区块，离屏基准不包含这项开销。 |
| 3 | 跨区去重依赖本次来源注册的坐标、层和行号。替换来源、重排文件和重启后这些信息不再可靠。迁移后的对象会留在内存中。 | 烘焙稳定对象 ID，独立保存变换、销毁记录、速度及玩法状态。远区对象可序列化后释放。做跨区、重排、存读档往返测试。 |
| 4 | [Rapier 查询快照](../crates/engine-physics/src/rapier_backend.rs) 在求解或结构变化后复制刚体、碰撞器和查询结构。大量角色仍要遍历列表并复制缓存的姿态矩阵。 | 先测量快照和动画各自的瓶颈。静态碰撞按区共享不可变加速结构，动态查询独立更新。将根运动和游戏事件固定在模拟时间线，仅对可见或姿态变化的角色更新蒙皮数据。 |
| 5 | 每个场景系统可写整个世界，调度器无法安全推断并行依赖。 | 为系统声明读写组件及阶段，对无冲突的批次并行执行，按稳定顺序提交线程本地命令。用同一输入回放比较实体集合与姿态，确认结果可复现。 |

## 验证

```powershell
cargo test --locked -p engine-world -p engine-runtime -p engine-physics --lib
cargo run --locked --release -p citadel-studio -- --scene kovir --width 1280 --height 720 --benchmark 120 --gpu-overlap
cargo run --locked --release -p citadel-studio -- --scene skybridge --npcs 1000 --width 1280 --height 720 --benchmark 180 --gpu-overlap
```

观察 `Streaming + ECS + bodies`、`Agent controllers`、`Animation + skinning` 和 `Snapshot extraction`。`Physics solve (async)` 与 `Query clone (async)` 属于上一轮物理提交，可与游戏线程重叠。后者只计构造新查询快照的复制时间，复用时为零。`Physics receive` 包含游戏线程等候结果的时间。不要把这些列直接相加当作帧时间。
