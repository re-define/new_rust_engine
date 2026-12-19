# 物理世界、同步查询与异步模拟

[首页](../README.md) · [物理基础](physics-basics.md) · [引擎时钟](engine-time.md) · [动画与物理对齐](animation-physics-sync.md) · [engine-physics 模块手册](modules/engine-physics.md) · [当前场景](afterlight.md)

`engine-physics` 负责碰撞几何、游戏线程同步空间查询和后台异步刚体模拟；`engine-mover` 对角色位移拥有最终裁决权；`engine-uaf` 提供可供移动使用的根轨迹与显示姿态；`engine-runtime` 将它们接入一张有严格先后约束的系统图。

| 数据 | 写入方 | 哪个状态可读 |
| --- | --- | --- |
| 静态环境、门、运动平台 | 游戏线程把流送与场景目标写入 `QueryWorld`（静/动双 `Qbvh` 分区） | **本帧**已知位姿；运动学碰撞体额外提供多子步插值样本 |
| 角色胶囊 | `NpcMover` 按 60 Hz 固定步扫掠胶囊并提交脚点 | `CharacterQueries` 后本帧即刻可读新位置与滑铲半高 |
| 骨骼代理 | `PhysicalPose::prepare_targets` 发布运动学目标及球形关节马达 | `BoneQueries` 同步已知运动学目标；动态骨骼下次求解得出新姿态 |
| 动态刚体、接触、触发事件 | 后台 `engine-physics-thread`（`RapierBackend`） | 最近一次已完成求解批（常规帧 N−1、单步模式帧 N），带独立 `PhysicsStamp` |

---

## 1. 两条管线：同步查询 vs 1 帧异步求解

```mermaid
flowchart LR
  subgraph Sync["游戏线程同步查询 (QueryWorld)"]
    ST["statics: ProxyPartition<br/>静态地形/建筑 Qbvh<br/>(移动物体永不触发其 refit/rebalance)"]
    DY["dynamics: ProxyPartition<br/>运动学/动态代理 Qbvh<br/>(惰性 rebalance: 结构变更或 ≥64 次编辑)"]
    VW["QueryView / SubstepQuery<br/>at_substep(i) + ResolvedFilter (同主/兄弟骨骼过滤)"]
    ST & DY --> VW
  end

  subgraph Async["后台 1 帧异步求解 (PhysicsThread / RapierBackend)"]
    IN["PhysicsInputBuffer<br/>(经 take_recycled_input 双向回收容量)"]
    RP["Rapier 0.22 求解<br/>128 m 浮动原点 · OwnerFilterHooks · JointDrive<br/>按需 CCD · 双向 Trigger · 确定性排序"]
    OUT["PhysicsOutputBuffer<br/>(dynamic_transforms + previous_dynamic + contacts)"]
    IN --> RP --> OUT
  end

  OUT -. "下一帧 PhysicsReceive 回收<br/>并同步回 dynamics 分区" .-> DY
  VW -. "Mover & 骨骼目标封印写入" .-> IN
```

1. **领取与写回（`PhysicsReceive` → `PhysicsFeedback` / `PhysicsWriteback`）**：游戏线程通过 `PhysicsThread::collect_previous_output()` 领取上一批完成的 `(PhysicsOutputBuffer, 清空的 PhysicsInputBuffer)`，归并外来受击冲量、调用 `QueryWorld::sync_dynamics` 更新动态分区、按 `output.display_pose(i)` 写回 `World` 与显示插值缓存，并调用 `recycle_output` 回收旧输出缓冲。常规模式下 `bounded(1)` 通道严格限制至多 1 批在途。
2. **同步空间查询（`SceneQuery` → `Phase::PreMovement` → `NpcMover`）**：完成流送、固定逻辑与刚体绑定后，`SceneQuery` 调用 `QueryWorld::sync_inputs(&frame.physics, steps)` 建立本帧查询树并记下 `QueryCursor`。场景系统与并行 `NpcMover` 共享不可变 `QueryView`，以零跨线程等待执行射线、球重叠与胶囊扫掠。
3. **增量编辑与异步投递（`CharacterQueries` → `BoneQueries` → `PhysicsSimulation`）**：读者退出后，运行时按 `QueryCursor` 只把新增的 `pose_targets`、`teleports`、`shape_changes` 增量同步给 `QueryWorld::sync_edits`，最后将复用容量填好的 `PhysicsInputBuffer` 整体移交后台线程，避免各系统重复扫描 ECS。
4. **单步收口（`TimeMode::SingleStep`）**：调试按 `N` 时，`PhysicsSimulation` 投递后会同步等待本次求解完成、立即刷新查询与显示变换并置位 `single_step_consumed`，确保下一帧不会重放本次接触事件。

[系统顺序](../crates/engine-runtime/src/runtime/graph.rs) · [帧内收发](../crates/engine-runtime/src/runtime/physics.rs) · [查询与后端接口](../crates/engine-physics/src/backend.rs)

---

## 2. 刚体生命周期与支撑就绪

1. **统一绑定路径**：代码注册的 `PhysicsBodySpawn` 存为 `BodyRecipe`，资产路径经 `PhysicsProxyComponent` 引用 `PhysicsProxyAsset`。[BodyBindings](../crates/engine-runtime/src/simulation/bodies.rs) 每帧合并流送进入/退出队列、组件增删、等待中资产与修订日志变化，按完整 `EntityId`（含 `generation`）关联刚体。
2. **模拟域隔离**：动态体与运动学代理受 `physics` 域控制；带 `STATIC_COLLIDER` 的静态碰撞体在 `mover` 域活跃时也会保留 `PHYSICS_ACTIVE`，确保边缘角色扫掠始终有地面与墙体可踩。资产代理默认优先级为 `DYNAMIC_BODY` > `KINEMATIC` > `Static`。渲染从原始页切到 HLOD 聚合页不影响已登记碰撞。
3. **休眠速度保留与约束清理**：失活或替换前先移除旧刚体；存活实体将末帧线/角速度保存在 `SuspendedVelocity` 供唤醒恢复。休眠滑铲中的 Mover 重新激活时自动恢复低姿偏移、半高与权威竖直朝向（不含视觉 `mesh_root_rot`）。`JointLink` 仅在父子刚体均存活时建立，任一端替换即自动撤销旧关节。
4. **支撑就绪守卫（`query_ready`）**：分别检查角色脚下格与当前支撑格，缺少未加载碰撞资产（`pending_cells`）或已编排区块尚未进入 `mover || physics` 域时暂停该角色积分，防止掉穿未就绪地面。

---

## 3. 同步查询架构（`QueryWorld` 深度细节）

[QueryWorld](../crates/engine-physics/src/query.rs) 仅与运行中的求解器共享不可变 `PhysicsShape`（Parry `SharedShape`），自身位姿与树结构完全归游戏线程独占：

- **静态/动态双 `Qbvh` 分区**：`statics` 存放全部 `BodyKind::Static`，`dynamics` 存放 `Kinematic` 与 `Dynamic`。每帧移动角色、平台和动态箱子只脏化 `dynamics` 分区，**永不对海量静态世界几何执行 `refit` 或 `rebalance`**。
- **结构脏标 + 64 次编辑惰性重平衡**：`ProxyPartition::refit` 仅在 `dirty == true` 时调用 `tree.refit(0.01, ...)`；昂贵的 `tree.rebalance(0.01, ...)` 仅在发生结构增删（`mark_structural`）或累计位姿编辑达到 `REBALANCE_EDIT_THRESHOLD = 64` 时才触发。
- **多子步运动学扫掠**：当本帧包含 `steps > 1` 个 60 Hz 步时，`sync_inputs` 与 `RapierBackend::advance` 采用完全一致的 [substep_pose](../crates/engine-physics/src/geometry.rs) 生成第 `1..steps` 步的线性/球面插值位姿，并将全部离散样本的 AABB 合并进代理包围盒；`QueryView::at_substep(i)` 与 `SubstepQuery` 在窄相中精确读取第 `i` 子步姿态。
- **与求解器 100% 对等的碰撞过滤（`QueryFilter` + `ResolvedFilter::allows`）**：
  - `QueryView::resolve_filter` 读取 `ignore` 实体在查询世界中的 `(memberships, filter)` 与所属角色 `owner`，与外部传入的组掩码求交；
  - `ResolvedFilter::allows` 同时排除 `ignore` 自身、归属 `ignore` 的全部骨骼、`ignore` 的 `owner`，以及**同一 `owner` 下的所有兄弟骨骼**，并执行对称位掩码测试 `(self.memberships & p.filter) != 0 && (p.memberships & self.mask) != 0`；
  - `raycast_filtered` 与 `sweep_capsule_filtered` 先遍历 `statics` 并用命中的 `time_of_impact` 收紧 `limit` 再遍历 `dynamics`；`overlap_sphere_filtered` 输出按 `EntityId::to_u64()` 排序保证确定性。

| 查询方法 | 语义与返回 |
| --- | --- |
| `raycast` / `raycast_filtered` / `raycast_down` | 方向自动归一，`SweepHit::toi` 为命中距离（米） |
| `sweep_capsule` / `sweep_capsule_filtered` / `sweep_sphere` | 传入位移向量 `delta`，`toi` 为 `0..=1` 位移比例（`target_distance = 0.005`）；翻越预检与实际扫掠共用几何与过滤 |
| `overlap_sphere` / `overlap_sphere_filtered` | 返回排序去重后的相交 `EntityId` 列表 |
| `support` | 从脚底上方 `step_up` 向下发射长度 `step_up + step_down` 的射线，过滤 `normal.y >= 0.65`（约 49.46° 坡度上限） |

---

## 4. 异步刚体求解器细节（`RapierBackend`）

- **128 m 网格量化 LWC 浮动原点**：`World` 使用双精度 `DVec3`。当模拟原点偏离当前 `physics_origin` 的水平距离超过 `256 m`（`LWC_REBASE_THRESHOLD_M`）时，`next_origin` 将原点对齐到 `128 m` 网格（`LWC_ORIGIN_QUANT_M`），同步平移全部刚体局部坐标，使 Rapier 始终工作在单精度高精度区间；命中点与动态输出均转回双精度世界坐标。
- **同主与兄弟骨骼过滤（`OwnerFilterHooks`）**：归属角色的骨骼碰撞体启用 `ActiveHooks::FILTER_CONTACT_PAIRS | FILTER_INTERSECTION_PAIR`。`allows_pair` 判定 `oa != Some(eb) && ob != Some(ea) && (oa.is_none() || oa != ob)`，与 `QueryWorld` 的 `ResolvedFilter::allows` 完全一致，既杜绝自身骨骼与胶囊互撞，又保留跨角色肢体接触。
- **球形关节驱动与 Rapier 0.22 坐标匹配**：
  - 当 `stiffness <= 0 && damping <= 0` 时，从 `j.data.motor_axes` 移除三轴并设 `motor_max_force = 0.0`，实现无残留约束力的真正自由摆动；
  - 非零刚度/阻尼时，将 `JointDrive::relative_rotation` 规范化至 `w >= 0` 最短弧半球，并以 `2.0 * q.{x,y,z}.clamp(-1.0, 1.0).asin()` 设置 `JointAxis::{AngX, AngY, AngZ}` 目标角，精确对齐 Rapier 0.22 的 `2·asin(ang_err.imag)` 角度误差定义。
- **运动学质心刷新与确定性锚点投影**：Rapier 0.22 在步末不自动刷新位置驱动运动学刚体的世界质心（COM）。`RapierBackend::step` 在 `pipeline.step` 后检测活动运动学刚体的 COM 偏差并立即调用 `recompute_mass_properties_from_colliders`，防止长距离行进后在 `velocity_at_point` 中产生虚假力臂速度；随后按 `EntityId::to_u64()` 确定性顺序执行 `project_kinematic_anchors()`，将挂在运动学父体下的动态子骨骼锚点投回父锚点并修正相对线速度，同时保留自由转动。
- **双向触发脉冲区（`trigger_zones`）**：在窄相活跃接触对中检测触发区与动态体接触，同时检查向上脉冲（`impulse.y > 1e-4 && v.y < impulse.y * 0.6`）与向下脉冲（`impulse.y < -1e-4 && v.y > impulse.y * 0.6`）以及水平分量，命中时设定目标速度并发出 `TriggerEvent`。
- **按需 CCD、休眠抑制与确定性输出**：动态体速度 `> 8 m/s` 开启 CCD、`< 5 m/s` 关闭；`write_outputs` 按 `EntityId::to_u64()` 排序导出动态刚体，并在刚进入休眠态时仅再写回最后 1 次稳态位姿后跳过持续休眠体。
- **外来冲击过滤（`Contacts` + `StepImpulses` + `collect_impacts`）**：在求解回调中记录每步峰值流形冲量与求解前入射速度 `incoming_velocity`；游戏线程的 `collect_impacts` 将骨骼接触归并至所属角色，剔除同主接触、脚下支撑物与闭合/来向速度 `< 1 m/s` 的静压或擦碰，再用 `StepImpulses` 区分多子步批内的峰值冲量与末步是否已释放，避免 30 FPS 下的双步把持续接触加倍。

---

## 5. 脚底支撑探测与反弹追踪示例

### 从脚底向下画一条线

默认 [Mover](../crates/engine-mover/src/mover.rs) 站立胶囊半段长 `0.55 m`、半径 `0.30 m`（总高 `1.70 m`），脚底位于 `Y = 0` 时运动学胶囊中心在 `body_offset() = 0.85 m`，扫掠起点再上抬 `0.01 m`：

```text
脚底上方 0.20 m   ●  support 射线起点
                   │
脚底 0.00 m       ┼  当前脚底
脚底下方 0.04 m   ├  空中接近地面时的下探终点（总长 0.24 m）
                   │
脚底下方 0.22 m   └  上一步站稳时的贴地吸附终点（总长 0.42 m）
```

走下 `0.12 m` 台阶时，上一步接地状态以 `0.42 m` 射线保持平滑贴地；腾空后缩短为 `0.24 m` 防止起跳初期过早吸回地面。`Mover` 站稳后，[移动作业](../crates/engine-runtime/src/runtime/movement.rs) 另用上探 `0.28 m` / 下探 `0.35 m` 采样 `ground_height_offset` 仅供动画 `FootIkTrait` 使用，不改变 Mover 接地裁决。

### 跟踪一次双缓冲反弹

运行 `cargo test --locked -p engine-physics rapier_double_buffered_fall_and_spring_bounce`（源码见 [thread.rs](../crates/engine-physics/src/thread.rs)）：
- 静态地面盒顶面在 `Y = 0`，注册 `trigger_zones` 脉冲 `(0, 8.5, 0)`；半径 `0.4 m` 的动态球心初始在 `Y = 2.5 m`（自由下落 `2.1 m`，理论首次接触约 `0.654 s` / 第 39～40 步）。
- 首次接触触及触发区后将球竖向速度设为 `8.5 m/s` 并发出 `TriggerEvent`；紧随其后提交一帧零步 `FrameInput::WARMUP`，验证零步帧清空旧 `contacts` 与 `trigger_events`、`step_ms == 0.0` 且不重放事件。

---

## 6. 验证命令

```powershell
cargo test --locked -p engine-physics -p engine-mover -p engine-uaf -p engine-runtime
cargo test --locked -p citadel-studio traversal_ -- --ignored --test-threads=1 --nocapture
```

第一组无头验证静动双树、碰撞过滤对等、子步运动学、关节马达与锚点投影、双向触发区、输入/输出缓冲复用与外来冲量聚合；第二组（需 Vulkan）验证完整场景中的胶囊切换、姿态锁定、球铰误差与分区重载。性能分析建议对比 `Query sync (GT)`、`Physics receive` 与异步 `phys_ms` 三项指标。
