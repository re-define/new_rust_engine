# 物理世界、角色移动与查询快照

[架构](architecture.md) · [动画执行](animation-runtime.md) · [流送](streaming.md) · [物理包接口](modules/engine-physics.md) · [ECS 评审](ecs-review.md)

角色脚底、胶囊、刚体和屏幕上的模型有各自的更新时间。排查位置错位时，第一步是确认读的是谁的坐标和哪次提交的结果。

| 对象 | 负责更新的系统 | 其他系统读到什么 |
| --- | --- | --- |
| NPC 脚底和朝向 | [Mover](../crates/engine-mover/src/mover.rs) 根据行为意图、固定步和只读查询积分 | 游戏线程回写世界变换，同时给胶囊发运动学目标 |
| 静态支撑、运动平台 | `PhysicsBindings` 系统通过 [BodyBindings](../crates/engine-runtime/src/simulation/bodies.rs) 建立代理，旋转马达等系统提交目标 | 查询看到上次完成的碰撞体位置。运动平台可通过求解影响动态体 |
| 动态道具和动态骨骼 | [RapierBackend](../crates/engine-physics/src/rapier_backend.rs) 独占求解 | World 收到最新模拟变换。显示缓存另外保存最后两个子步的插值结果 |
| 角色关节 | UAF 给源姿态，[PhysicalPose](../crates/engine-runtime/src/physical.rs) 合成显示姿态 | 运动学骨骼跟随动画，动态骨骼可由关节驱动并按权重反向影响画面。根位置仍由 Mover 写入 |

## 一次提交跨两帧

窗口入口和离屏入口都通过 [`EngineRuntime::new_with_device`](../crates/engine-runtime/src/runtime.rs) 构造 Rapier 后端，`PhysicsThread::spawn<B: PhysicsBackend>` 接受实现了接口的后端。替换求解器时要改运行时的创建点。场景只需注册刚体、碰撞资产、关节和意图。物理线程不借用可变 World。

```mermaid
sequenceDiagram
    participant W as World 游戏线程
    participant Q as 只读查询和角色作业
    participant P as 物理线程
    P-->>W: PhysicsReceive 领取 N−1 结果
    W->>Q: SceneQuery 发布查询和冲量
    W->>W: PhysicsWriteback 写回动态体
    W->>W: 流送提交、活动集合、刚体绑定
    Q->>Q: NpcMover 和姿态求值
    Q-->>W: 角色目标和骨骼驱动
    W->>P: PhysicsSimulation 提交 N
    par 后台求解
        P->>P: 同步输入、固定步、发布查询
    and 本帧其余工作
        W->>W: 挂点、迁移、提取显示快照
    end
    P-->>W: N+1 的 PhysicsReceive 领取 N
```

[执行图](../crates/engine-runtime/src/runtime/graph.rs)中的 `SceneQuery` 和 `PhysicsWriteback` 都依赖 `PhysicsReceive`。上图按一次读取顺序展开。`PhysicsSimulation` 记录的是提交操作，实际求解在[工作线程](../crates/engine-physics/src/thread.rs)。请求和结果通道容量各为 1，`in_flight` 禁止在领取前再提交。若求解迟到，下一次接收会等待。首次启动没有上一帧，`SceneQueries::source_frame()` 和 `spatial()` 都可能为空。

[接收与写回](../crates/engine-runtime/src/runtime/physics.rs)将上一份输出归还给线程，保留查询引用及各向量的容量供下次复用。`PhysicsInputBuffer` 每帧从 `Frame` 移交，包含进出、碰撞过滤、归属、关节、运动学目标、冲量、传送和模拟原点。`PhysicsOutputBuffer` 装有动态变换、速度、接触、触发事件、查询和时钟信息。两者的容器大小不能代表求解器内存，见[内存分布](memory-layout.md)。

## 刚体如何进入和离开

1. 代码注册的 `PhysicsBodySpawn` 保存生成配方，组件路径使用 `PhysicsProxyComponent` 引用碰撞资产。绑定系统合并驻留变化、组件增删、等待资产和修订变化。实体关联使用完整 `EntityId`。
2. 有效的活动代理才进入求解器。对资产代理，`DYNAMIC_BODY` 优先，其次 `KINEMATIC`，否则为静态。渲染网格和碰撞形状各自加载，换材质不会改变碰撞。
3. 失活或替换先移除旧刚体。仍存在的实体可以通过 `SuspendedVelocity` 或刚收回的速度恢复线速度和角速度。卸载并销毁实体后，不能依靠旧代次找回状态。子体上的 `JointLink` 只有在两端都存在时才建立，一端替换会清理旧约束。
4. 新建静态体所在格和仍在等待代理的格进入 `pending_cells`。Mover 分别检查脚下格与可选支撑格。注册了蓝图的格必须处于 `ActiveSim`，还要通过待处理检查并有可读查询。首帧允许给空调色板准备冷启动姿态，此时不推进移动。

举例来说，第 N 帧刚发布一座桥的详细模型和碰撞代理。当前查询仍可能来自 N−1。角色会等待新支撑进入求解器，下一次收回结果后再按条件移动。若持续不走，依次记录脚底格、支撑格、`pending_cells`、代理资产修订和查询来源帧。只检查桥有没有绘制会遗漏后三项。

## 时间、空间和求解步骤

[EngineClock](../crates/engine-core/src/time.rs)在游戏线程规划本帧的整步。物理收到 `FrameTime` 后直接使用 `steps.count` 和固定步长。活动且支撑已就绪的 Mover 使用同一串步号。交互 100 ms 卡顿在正常倍率下只接纳 50 ms，输出 3 步。离线 10 FPS 则每帧完整处理 6 步。冷启动和休眠不会给每个角色积压待补时间。

**看一个平台**。假定本轮时间覆盖 3 步，一个运动学平台的 X 从 1.0 m 移向 1.3 m。`RapierBackend::advance` 取起始变换和目标，按 1/3、2/3、3/3 分配，三个目标依次是 1.1、1.2、1.3 m。这样平台每步对应约 6 m/s。如果第一步就送到 1.3 m，表观速度会先冲到 18 m/s，后两步又变成零。接触平台的箱子会感到一次突变。

**查询能看到哪一步**。假设上次已完成第 40 步，本轮计划 41～43。游戏线程的三次 Mover 积分都使用已发布的那份查询。平台的三个中间目标在物理线程内依次生效。正常模式下，下一轮领取后查询才会报告第 43 步。调试单步会在提交后等待，再发布新查询和动态体变换。该帧提交前做过的移动与骨骼混合不会自动重跑。

| 阶段 | 运行逻辑 | 影响 |
| --- | --- | --- |
| 变换坐标 | `viewer_origin` 来自模拟中心。水平距离超过 256 m 时，X、Z 四舍五入到 128 m 网格，Y 原点固定为 0。移动所有刚体并更新查询 | 世界位置为 `DVec3`，Rapier 内用相对原点的 `f32`。高空观察时还要区分摄像机和模拟中心 |
| 同步 | 先清上一轮事件，再移除、创建、登记骨骼归属、关节和过滤，最后应用运动学目标、冲量和传送 | 零子步也处理结构、传送和查询刷新。运动学目标要等求解步才推进 |
| 积分 | 重力 Y 为 −9.81，动态体线性和角阻尼分别为 0.08、0.15。多子步时从起点插到本轮运动学目标 | 速度大于 8 m/s 开 CCD，小于 5 m/s 关 CCD，区间内维持原状态 |
| 碰撞 | Rapier 宽相筛选候选，窄相建立接触，再由约束求解处理刚体、关节和 CCD。每个子步后采集活动接触 | 接触和触发累积到本次输出，不能当作一个去重后的进入事件集合 |
| 发布 | 记录最后一步前后的动态姿态。刚入睡时发一次最终姿态，持续睡眠时省去重复输出 | 显示用位置线插、旋转球插。游戏逻辑和查询使用模拟状态。重生路径还会切断渲染运动历史 |

碰撞资产支持盒、球、Y 轴胶囊、凸包、三角网格、高度场和组合形状。盒半尺寸、球半径及胶囊参数有 0.05 的下限。凸包生成失败会退到半径 0.5 的球，顶点数不足或索引为空的三角网格会退到半尺寸 0.5 的盒。若碰撞轮廓和模型明显不符，先检查导入形状和单位。

## 查询和接触有不同语义

[查询实现](../crates/engine-physics/src/rapier_backend.rs)在发布后只读。射线内部归一化方向，命中 `toi` 以米计。球体或胶囊扫掠输入整段位移，`toi` 为比例，例如移动 2 m 且命中值为 0.25 时行进了 0.5 m。`overlap_sphere` 清空输出并按实体值排序。忽略角色 ID 时还会按所有者排除其骨骼体。骨骼和角色胶囊分别占碰撞组第 31 和 30 位，默认两类互相过滤。

- `ContactEvent` 在活动接触的估计强度超过 0.25 时写入。计算会参考求解冲量、热启动信息及相对速度估计。`SceneQuery` 将每一方的强度累加到实体，骨骼体先归到所属角色。`impact(id)` 适合驱动反馈，不能直接当作精确受力或一次性伤害。
- 触发区对接触的动态体做速度调整。Y 方向有速度门限，水平分量可累加，实际调整后才记录 `TriggerEvent`。角色跳跃、二段跳、翻越与着地边沿仍由 Mover 判断。
- 骨骼球关节可设角度限制并关闭相连两体间接触。`JointDrive` 用相对旋转、刚度和阻尼驱动角轴。`BoneCollider.weight` 单独决定显示混合比例。调高显示权重不会自动增强驱动。

### 从脚底向下画一条线

默认 [Mover](../crates/engine-mover/src/mover.rs) 的胶囊半段长 0.55 m，半径 0.30 m。脚底在 Y=0 时，运动学代理的中心在 0.85 m，胶囊总高 1.70 m。常规移动的扫掠起点还上移 0.01 m。不要把屏幕上角色网格的几何中心直接当成胶囊中心。

```text
脚底上方 0.20 m   ●  支撑射线起点
                   │
脚底 0.00 m       ┼  当前脚底
脚底下方 0.04 m   ├  从空中接近地面时的射线终点
                   │
脚底下方 0.22 m   └  上一步站稳时的射线终点
```

假设脚底下方 0.12 m 有一块水平踏板。从空中接近时，0.24 m 长的射线还差 0.08 m 才能碰到它。上一步已接地时，射线长 0.42 m，足以跟随这一小段向下台阶。这样走下小台阶时更容易维持支撑，跳起后又不容易过早吸回地面。实际还要通过向下速度、翻越阶段和命中法线检查。`support` 接受 `normal.y ≥ 0.65`，对单位法线相当于与竖直夹角不超过约 49.46°。

[移动作业](../crates/engine-runtime/src/runtime/movement.rs)在 Mover 判定站稳后还会用上探 0.28 m、下探 0.35 m 采样脚部修正。这个查询提供动画输入。调整它不能改变 Mover 何时落地。

### 跟踪一次真正的反弹

运行 `cargo test --locked -p engine-physics rapier_double_buffered_fall_and_spring_bounce`。打开[测试场景](../crates/engine-physics/src/thread.rs)，先找地面和球，再找 `trigger_zones`。

- 地面中心 Y=−0.5 m，盒半高 0.5 m，顶面在 0。球半径 0.4 m、球心初始高度 2.5 m。理想首次接触时球心离地仍有 0.4 m，自由下落距离为 2.1 m。
- 忽略阻尼和离散误差，首次接触时间约 `√(2 × 2.1 / 9.81) = 0.654 s`。在第 39～40 步附近开始观察比从第一步逐帧等更有效。真实接触帧由求解器决定。
- 在 `RapierBackend::step` 中分别观察求解结束和应用 `trigger_kicks` 后的速度。测试地面另外注册了向上的 8.5。若触发条件满足，代码直接将竖向速度设为 8.5 m/s。这个值没有按质量折算成物理冲量，不能拿它和[基础课的 9 N·s](physics-basics.md#怎样看懂求解器的一次修正)直接相加。
- 测试在触发后又发一次零步提交。接触和触发列表清空，空间查询仍能共用原对象。**事件描述刚发生的变化，查询描述当前可以读取的世界**。两者的有效期不同。

## 查询快照的三条路径

| 观察 | 后端操作 | 排查重点 |
| --- | --- | --- |
| 已发布查询仍有效 | 直接共享原 `Arc` | 零步且无结构变化时允许复用 |
| 有可独占回收的同类缓冲，拓扑标识和原点相同 | 遍历非静态体，比较位置，对变化的碰撞体增量更新查询树 | `refitted_colliders = Some(0)` 也走过检查。更新数量少不代表没有扫描 |
| 旧缓冲仍有读者，或拓扑、原点不同 | 复制刚体集、碰撞体集和查询结构，部分映射共享 | 长期保存旧查询、密集换区、频繁传送都会影响这条路径 |

`query_clone_ms` 包含重建或更新发布视图的时间，`None` 的更新计数无法单独区分完整复制和直接复用。对照 `step_ms`、`stamp.steps.count`、接收等待及结构变化。不要把异步求解耗时直接加到游戏线程墙钟时间上。

## 验证

```powershell
cargo test --locked -p engine-physics -p engine-mover -p engine-runtime
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --test-threads=1 --nocapture
```

第一组覆盖固定步、碰撞、查询复用和插值。第二组需要 Vulkan 与 Highpass 资产，覆盖移动、接触、迁移、关节与查询更新。跨区问题优先核对 `recycled_query_refits_exclusive_buffers_and_preserves_pinned_readers` 和 `interpolation_uses_final_substep_and_resets_on_teleport`。
