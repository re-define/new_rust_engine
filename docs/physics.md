# 物理世界、同步查询与异步模拟

[首页](../README.md) · [物理基础](physics-basics.md) · [引擎时钟](engine-time.md) · [测量与 UE 对照](animation-physics-sync.md) · [当前场景](afterlight.md)

`engine-physics` 负责碰撞几何、空间查询和刚体模拟。`engine-mover` 对角色有最终位移决定权。`engine-uaf` 提供可供移动使用的根轨迹和用于显示的姿态。World 将它们接成一张有顺序的系统图。

| 数据 | 写入方 | 哪个状态可读 |
| --- | --- | --- |
| 静态环境、门、运动平台 | 游戏线程把流送和场景目标写入 `QueryWorld` | 这一帧已知的位姿，运动学碰撞体还提供按步采样 |
| 角色 | `NpcMover` 按固定步扫掠胶囊并提交脚点 | `CharacterQueries` 后可读新的胶囊位置和半高 |
| 骨骼 | `PhysicalPose` 发布运动学目标及关节驱动 | `BoneQueries` 同步已知目标。动态骨骼下次求解才得到新结果 |
| 刚体、接触、触发事件 | Rapier 工作线程 | 最近已完成的求解批次，使用独立的 `PhysicsStamp` |

## 一次提交跨两帧

1. `PhysicsReceive` 领取上一批输出。`PhysicsFeedback` 归并接触，`QueryWorld::sync_dynamics` 导入动态变换。`PhysicsWriteback` 写回 World。常规模式至多一批在途，如果工作线程没完成，领取会等待。
2. 完成世界流送、固定逻辑和绑定后，`SceneQuery` 在游戏线程登记本帧的结构和目标。场景可在 `Phase::PreMovement` 调用 `SceneQueries::spatial()`，此时射线和扫掠都同步返回。
3. `NpcMover` 并行借用同一只读视图，读者退出后依次同步角色与骨骼变更。`QueryCursor` 只处理自上次同步之后追加的目标、传送和形状。最后把输入整体交给物理线程，避免多个消费者各自从 ECS 重建一遍。
4. [PhysicsThread](../crates/engine-physics/src/thread.rs) 持有后端，按 `StepPlan` 求解并发送 `PhysicsOutputBuffer`。输出带动态姿态、速度、接触和时间戳。输出中的向量容量可回收。按 N 单步时本次提交也收口，再返回画面。

[系统顺序](../crates/engine-runtime/src/runtime/graph.rs) · [帧内收发](../crates/engine-runtime/src/runtime/physics.rs) · [查询接口](../crates/engine-physics/src/backend.rs)

## 刚体如何进入和离开

1. 代码注册的 `PhysicsBodySpawn` 保存生成配方，组件路径使用 `PhysicsProxyComponent` 引用碰撞资产。绑定系统合并驻留变化、组件增删、等待资产和修订变化。实体关联使用完整 `EntityId`。
2. [激活管理](streaming.md#p2四个模拟域)单独决定物理位。动态体和运动学代理按物理域绑定，静态查询形状还要覆盖 Mover 的扫掠范围。对资产代理，`DYNAMIC_BODY` 优先，其次 `KINEMATIC`，否则为静态。渲染原始页切到聚合页时，已登记的碰撞仍可查询。
3. 失活或替换先移除旧刚体。仍存在的实体可以通过 `SuspendedVelocity` 或刚收回的速度恢复线速度和角速度。卸载并销毁实体后，不能依靠旧代次找回状态。子体上的 `JointLink` 只有在两端都存在时才建立，一端替换会清理旧约束。
4. [`query_ready`](../crates/engine-runtime/src/simulation/bodies.rs)分别检查脚下格与支撑格。`pending_cells` 中缺少形状的格需要等待，已编排格还要满足 `activity.mover || activity.physics`。未编排格允许直接查询已注册的全局形状。刚登记的静态碰撞在本帧即可用。远端重置先清除移动历史，目的地未就绪时冻结移动。

[BodyBindings](../crates/engine-runtime/src/simulation/bodies.rs) 还消费 World 的碰撞变换变更。角色胶囊、旋转马达和骨骼由各自的系统写目标，每个代理只保留一条驱动路径。对大型场景，重点检查开始驻留、离开驻留、原地替换和代次复用四种情况。

## 时间、空间和求解步骤

[EngineClock](../crates/engine-core/src/time.rs) 给出共享的 60 Hz 固定步计划。交互模式正常倍率下的 100 ms 卡顿只接纳 50 ms，最多推进 3 步。离线 10 FPS 每帧完整处理 6 步。暂停仍同步结构与变换，既不会积累补步债务，也不会把编辑时的移动速度带入恢复帧。

例子中一个平台在三步内从 X=1.0 移到 1.3 m。查询和后端都通过 [substep_pose](../crates/engine-physics/src/geometry.rs) 取 1.1、1.2、1.3 m。旋转用球面插值。角色逐步读取 `QueryView::at_substep` 的第 0、1、2 个样本。主视图使用批次目标，动态体取最近交付的求解位置。详细对照见[平台实验](animation-physics-sync.md#实验平台从脚下移开)。

- **坐标**。World 位置使用 `DVec3`。水平距离大于 256 m 后将查询和求解的局部原点对齐到 128 m 网格。查询命中点转回世界空间，关节锚点始终在刚体局部空间。
- **后端**。先移除、创建和同步关节，设置碰撞组、触发区、形状和姿态目标，处理冲量与传送。动态体速度超过 8 m/s 时开启 CCD，降到 5 m/s 以下时关闭。每步保留上一步动态位姿以便显示插值，刚入睡时再写一次结果。
- **关节**。`JointLink` 在子体上定义球关节，`JointDrive` 提供相对旋转目标、刚度和阻尼。运动学父体沿指定动画轨迹移动，无法承担另一半位置纠偏。求解后将动态子体的球铰锚点投回父锚点，修正锚点相对线速度，保留自由转动。两端都参与动态求解的关节继续由迭代求解器处理。
- **显示**。父子骨骼有约束时，连接处使用当前父级和骨长，动态模拟贡献旋转。手脚锁定期间按接触权重抑制物理覆盖。独立刚体仍使用模拟结果与其自身的 `alpha`。

## 查询和接触有不同语义

[QueryWorld](../crates/engine-physics/src/query.rs) 维护稠密代理表、完整 `EntityId` 到下标的映射和 Parry 四叉包围盒树。碰撞几何由 `PhysicsShape` 共享，移动和求解分别保留自己的位姿。删除时用末尾代理补洞，同时修复索引和树节点。新增、更新或原点变更标记受影响节点，再执行 `refit` 和 `rebalance`。多步运动学目标的包围盒覆盖所有离散样本，窄相使用指定子步。读取期结束前禁止写入。

| 查询 | 使用方式 |
| --- | --- |
| `raycast`、`raycast_down` | 方向归一，命中 `toi` 表示米数 |
| `sweep_capsule`、`sweep_sphere` | 传位移向量，`toi` 表示位移比例。翻越预检与实际扫掠使用相同几何和自身过滤 |
| `overlap_sphere` | 返回区域内实体，可用来确认滑铲胶囊是否已经缩短 |
| `support` | 从脚底上方发射向下射线，再按表面法线筛可走支撑 |

每个固定步结束时，[Rapier 后端](../crates/engine-physics/src/rapier_backend.rs) 检查活动运动学刚体的世界质心。若缓存与当前位姿变换后的局部质心不一致，就先刷新质量属性，再投影关节。锚点速度等于质心速度加上 `角速度 × (锚点 − 世界质心)`。例如手臂长 0.28 m，角速度为 4 rad/s，摆动最多贡献 1.12 m/s。若质心停留在 74 m 外，即使肘部的位置最终被拉回原处，错误的速度仍会进入下一步求解。

`ContactEvent` 记录从 1 开始的批内步号、接触点、法线、两侧朝向对方的法向速度和求解器给出的法向冲量。回弹后两物体可能已经分开，因此后端在求解回调里采集冲量。步末刚出现的接触可以有零冲量，切向滑动不增加冲量。触发区主动改变速度时另发 `TriggerEvent`。Mover 对弹跳面使用当前查询里的表面信息。

[运行时](../crates/engine-runtime/src/runtime/physics.rs) 把骨骼归到所属角色，排除同主接触和角色当前的支撑物。对方沿法线的来向速度、双方的闭合速度都达到 1 m/s，且求解冲量为正时，才向这一侧发送受击候选。静止负重、手肘主动擦过栏杆、外部物体撞到手肘会产生不同的结果。前两种保留原始接触，最后一种才可能触发角色受击。落地继续由 Mover 的 `landed` 和 `landing_speed` 表达。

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
- 零步也接受编辑。此时不应重新发送上一批接触事件。查询用 `QueryWorld` 单独执行，即使工作线程正在求解，读取也不会等它返回。

## 验证

[36 人与 384 人的查询成本对照](measurements/README.md#实验七同步查询的游戏线程开销) · [旧训练场实验](traversal.md#两种验证方式)

```powershell
cargo test --locked -p engine-physics -p engine-mover -p engine-uaf -p engine-runtime
cargo test --locked -p citadel-studio traversal_ -- --ignored --test-threads=1 --nocapture
```

第一组覆盖查询生命周期、子步位置、接触聚合、运动轨迹和关节绑定。第二组需要 Vulkan，覆盖场景移动、胶囊切换、姿态锁定、球铰误差和文件分区重载。要分析耗时，分别看 `Query sync (GT)`、`Physics receive` 和异步求解时间。三者的计时区间可以重叠。
