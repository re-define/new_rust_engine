# engine-physics · 同步双树空间查询与异步 LWC Rapier 刚体求解器

[模块索引](../modules.md) · [包清单](../../crates/engine-physics/Cargo.toml) · [物理专题](../physics.md) · [物理基础](../physics-basics.md) · [动画与物理时序对齐](../animation-physics-sync.md)

## 1. 模块作用与定位

`engine-physics` 基于 **Rapier 3D 0.22**（Parry 空间查询 + 刚体动力学）为引擎同时提供两条职责严格隔离、但过滤语义 100% 对等（Collision-Filter Parity）的物理管线：
1. **游戏线程同步空间查询（`QueryWorld` / `QueryView`）**：将静态环境与动态/运动学代理拆分在两棵独立的 `Qbvh<u32>` 树中，采用结构脏标 + 64 次编辑阈值惰性 `rebalance`、运动学扫掠子步插值与对称碰撞组/同主兄弟骨骼排除，供 `engine-mover` 胶囊扫掠、障碍翻越探测与场景射线检测以零跨线程等待的方式并发只读访问。
2. **后台线程异步 1 帧流水线刚体求解（`PhysicsThread` / `RapierBackend`）**：独占 `engine-physics-thread` 线程，在大世界坐标（LWC）下采用 128 m 网格量化浮动原点求解动态刚体、运动学平台、球形关节马达（`w >= 0` 规范化 + Rapier 0.22 `2·asin(imag)` 坐标 + 零刚度阻尼自由摆动关闭）、双向触发器脉冲与按需 CCD，并与游戏线程双向回收输入/输出缓冲区避免稳态分配。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与接口 | 设计职责 |
| --- | --- | --- |
| [backend.rs](../../crates/engine-physics/src/backend.rs) | `BodyKind`、`PhysicsBodySpawn`、`ContactEvent`、`StepImpulses`、`TriggerEvent`、`SweepHit`、`JointLink`、`JointDrive`、`PhysicsInputBuffer`、`PhysicsOutputBuffer`、`QueryFilter`、`SubstepQuery<'a>`、`PhysicsSceneQuery`、`PhysicsBackend` | 定义与具体求解器解耦的帧输入/输出批次格式、带碰撞组与子步索引的 `QueryFilter` / `SubstepQuery`、多子步冲量聚合器 `StepImpulses` 及统一查询/求解 trait |
| [geometry.rs](../../crates/engine-physics/src/geometry.rs) | `PhysicsShape`、`next_origin`、`local_pose`、`substep_pose` | 将 `engine_assets::ColliderShape`（Box/Sphere/CapsuleY/ConvexHull/TriMesh/HeightField/Compound）构建为不可变共享 `SharedShape`；实现 256 m 阈值触发的 128 m 量化浮动原点重基准与子步线性/球面位姿插值 |
| [query.rs](../../crates/engine-physics/src/query.rs) | `QueryWorld`、`QueryView<'a>`、`ProxyPartition`、`ResolvedFilter` | 静态/动态双 `ProxyPartition` 分区 `Qbvh<u32>`；`REBALANCE_EDIT_THRESHOLD = 64` 惰性重平衡 + 结构增删强制重平衡；运动学多子步扫掠 AABB 与 `at_substep(i)`；`ResolvedFilter::allows` 实现与求解器 100% 对等的碰撞组与同主/兄弟骨骼过滤；静态优先收紧 `limit` 与确定性 `EntityId` 排序重叠查询 |
| [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) | `RapierBackend`、`OwnerFilterHooks`、`Contacts` | 完整实现 `PhysicsBackend`：128 m 浮动原点平移、`OwnerFilterHooks` 同主与兄弟骨骼自碰撞排除、球形 `ImpulseJoint` 与 `JointDrive`（零刚度阻尼移除 `motor_axes`，非零规范化 `w >= 0` 并映射为 `2·asin(q.xyz)`）、步末活动运动学质心刷新与按 `EntityId` 排序的 `project_kinematic_anchors`、上/下行双向 `trigger_zones` 速度判定、8 m/s 启 / 5 m/s 停按需 CCD、休眠抑发与确定性 `EntityId` 排序输出 |
| [thread.rs](../../crates/engine-physics/src/thread.rs) | `PhysicsThread` | 专用 `engine-physics-thread` 线程与 `bounded(1)` 请求/回复通道，严格限制至多 1 批在途，并通过 `take_recycled_input()` / `recycle_output()` 双向复用输入与输出缓冲区容量 |

---

## 3. 运行时执行流程

```mermaid
flowchart TD
  subgraph GT["游戏线程 (Game Thread)"]
    RX["1. PhysicsReceive<br/>collect_previous_output() 回收帧 N-1 输出并取回清空的 Input 缓冲"]
    SD["2. QueryWorld::sync_dynamics<br/>导入帧 N-1 动态刚体位姿 (仅更新 dynamics 分区)"]
    SI["3. QueryWorld::sync_inputs(steps)<br/>同步流送/运动学目标并展开 1..steps 扫掠子步位姿"]
    QV["4. 借出只读 QueryView / SubstepQuery<br/>并行 Mover 逐子步扫掠 (statics 先收紧 limit 再查 dynamics)"]
    SE["5. QueryWorld::sync_edits<br/>按 QueryCursor 增量同步新角色胶囊与骨骼代理"]
    TX["6. PhysicsThread::submit_step<br/>封印 PhysicsInputBuffer 投递至后台线程"]
    RX --> SD --> SI --> QV --> SE --> TX
  end

  subgraph PT["后台物理线程 (engine-physics-thread)"]
    RP["RapierBackend::advance(FIXED_DT, steps)<br/>逐子步插值运动学 + OwnerFilterHooks + JointDrive + CCD + 双向 Trigger"]
    OUT["write_outputs (按 EntityId 排序)<br/>含 previous_dynamic 供 display_pose(alpha) 插值"]
    RP --> OUT
  end

  TX -- "bounded(1) 异步移交" --> RP
  OUT -. "下一帧 (或 SingleStep 立即) 回收 (Output, 清空 Input)" .-> RX
```

### 关键同步与确定性细节
- **静动分离 `Qbvh` 与惰性重平衡**：`QueryWorld` 将 `BodyKind::Static` 与 `Kinematic`/`Dynamic` 隔离到 `statics` 和 `dynamics` 两个 `ProxyPartition`。常规帧中数百个运动学/动态代理更新只触发 `dynamics.tree.refit(0.01, ...)`，永不触碰庞大的静态地形/建筑树；仅在结构增删（`mark_structural`）或累计编辑次数达到 `REBALANCE_EDIT_THRESHOLD = 64` 时执行 `tree.rebalance`。
- **查询与求解 100% 过滤对等**：
  - `QueryView::resolve_filter` 读取 `ignore` 实体已登记的 `(memberships, filter)` 与 `owner`，在 `ResolvedFilter::allows` 中同时排除自身、归属自身的骨骼、自身所属角色，以及**共享同一 `owner` 的兄弟骨骼**，并校验对称位掩码 `(self.memberships & p.filter) != 0 && (p.memberships & self.mask) != 0`。
  - `RapierBackend` 通过 `OwnerFilterHooks`（在归属角色的骨骼碰撞体上开启 `FILTER_CONTACT_PAIRS | FILTER_INTERSECTION_PAIR`）以等价条件 `oa != Some(eb) && ob != Some(ea) && (oa.is_none() || oa != ob)` 排除同主及兄弟骨骼接触，同时保留跨角色骨骼与胶囊之间的完整交互。
- **球形关节驱动与 Rapier 0.22 坐标对齐**：当 `stiffness <= 0 && damping <= 0` 时，`sync_joints` 显式从 `motor_axes` 移除三轴并将 `motor_max_force` 置 0 实现真正的自由摆动；非零驱动将 `relative_rotation` 规范化至 `w >= 0` 最短弧半球，并以 `2.0 * q.{x,y,z}.clamp(-1.0, 1.0).asin()` 设定马达目标角，精确匹配 Rapier 0.22 的 `2·asin(ang_err.imag)` 误差定义。
- **确定性顺序与双向触发区**：`project_kinematic_anchors()` 与 `write_outputs()` 均按 `EntityId::to_u64()` 排序遍历，消除 `HashMap` 迭代顺序引起的非确定性；触发区垂直脉冲同时检查向上（`impulse.y > 1e-4 && v.y < impulse.y * 0.6`）与向下（`impulse.y < -1e-4 && v.y > impulse.y * 0.6`）符号条件。
- **零稳态分配双缓冲回收**：工作线程完成 `write_outputs` 后就地 `inputs.clear()` 并将 `(out, inputs)` 经回复通道交回主线程；下一帧 `EngineRuntime` 通过 `physics_thread.take_recycled_input()` 复用已保留容量的 `PhysicsInputBuffer`，归还旧输出时调用 `recycle_output()`。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)（仅 `ColliderShape`）、[engine-core](engine-core.md) |
| 外部依赖 | `anyhow`、`crossbeam-channel`、`glam`、`rapier3d` |
| 上层使用者 | [engine-mover](engine-mover.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)（测试期亦被 `engine-uaf` 使用） |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-physics
```

重点验证 `query/tests.rs` 静动双树、子步运动学扫掠与兄弟骨骼/碰撞组过滤对等、`rapier_backend.rs` 128 m 浮动原点、质心刷新、关节马达与锚点投影，以及 `thread.rs` 异步通道与输入/输出缓冲复用。
