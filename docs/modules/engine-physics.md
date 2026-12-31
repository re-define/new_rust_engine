# `engine-physics` — 碰撞查询与异步刚体求解

- **所属层级**　Layer 1
- **Crate 路径**　`crates/engine-physics`
- **实现入口**　[backend.rs](../../crates/engine-physics/src/backend.rs) · [geometry.rs](../../crates/engine-physics/src/geometry.rs) · [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) · [thread.rs](../../crates/engine-physics/src/thread.rs)

## 职责与边界

移动系统通过只读查询视图做即时扫掠。刚体、关节与求解器状态由物理执行端持有。查询可见时刻和求解结果可用时刻分别记录。

- **工作区依赖**　`engine-core`、`engine-assets`（外部核心依赖 `rapier3d 0.22` [`simd-stable`]、`crossbeam-channel`、`glam`、`serde`；边界约束见 [跨模块契约](../contracts-and-interfaces.md)）。

## 数据流与生命周期

仿真整理静态几何和本帧刚体输入，更新查询世界并向物理线程交付固定步任务。回执按提交帧和步号关联，消费端校验实体代次。卸载碰撞体时同步撤销查询索引与后端对象。

- [查询世界](../../crates/engine-physics/src/query/world.rs)和 [Rapier 后端](../../crates/engine-physics/src/rapier_backend.rs)都先移除刚体，再创建、写入元数据。只给当前存在的刚体登记触发器。卸载期间送达的触发器更新随批次丢弃，重建时须重新登记。
- 动态刚体记录上次输出时的唤醒状态。首次休眠时发布一次最终姿态，后续持续休眠省略输出。唤醒后恢复发布。同一实体重建时重新初始化这一状态。

### 协作模块与运行条件

`engine-physics` 采用**同步无锁空间查询 + 异步单步在途刚体求解**双轨架构：

1. **同步双分区查询世界（`QueryWorld`，`src/query/`）**　与后台求解器共享不可变 `PhysicsShape(SharedShape)`，将静态几何（独立 `static_origin`，`4 km` 重定基阈值）与动态/运动学代理（`origin`，三维 `128 m` 量化）分置两棵 Parry `Qbvh<u32>` 树中（移动物体与跨 `128 m` 边界均不触发静态树重平衡）；为运动学平台与高速 `Dynamic` 刚体预采样/外推多子步姿态包络并提供 `support_delta_at` 平台刚体位移/偏航增量，供 `WorkerPool` 多线程并发只读执行 `Mover` 胶囊体扫掠与平台跟随。
2. **确定性 Rapier 刚体后端（`RapierBackend`，`src/rapier_backend.rs`）**　实现 `128 m` 块量化浮动原点（LWC）、7 类防退化几何形状、速度平方滞回按需 CCD、稳态休眠刚体输出过滤、球铰关节角电机与运动学父锚点硬投影，以及触发冲量区（Trigger Impulse Zones）。
3. **异步物理线程（`PhysicsThread`，`src/thread.rs`）**　通过容量为 `1` 的有界通道与主线程流水线并行推进固定步长 `FIXED_DT`，双向循环复用 `PhysicsInputBuffer` 与 `PhysicsOutputBuffer` 的底层堆容量。
4. **双频距离滞回激活策略（`PhysicsActivationConfig`，`src/activation.rs`）**　独立于 World Partition 单元格驻留，分别裁决刚体求解带（默认 `128 m / 144 m`）与静态查询驻留带（默认 `192 m / 224 m`），并通过 `PhysicsShape::xz_bounding_radius` + `query_active_with_radius` 按碰撞体水平足迹半径扩展静态查询驻留边界，防止大型路面或台基在镜头远离中心点时提前卸载。

### 协议布局

- **`QueryWorld` 双分区结构**
  - `statics: ProxyPartition`（`BodyKind::Static`，独立 `static_origin: DVec3`，偏移 $> 4096\text{ m}$ 时重定基）与 `dynamics: ProxyPartition`（`Kinematic | Dynamic`，三维 `128 m` 量化 `origin: DVec3`）各自维护 `proxies: Vec<Proxy>`、`tree: Qbvh<u32>`、`workspace: QbvhUpdateWorkspace` 与 `edits_since_rebalance`（增删代理后在本轮 `refit` 时重平衡，普通更新累积 `64` 次触发重平衡，整体重定基只刷新边界）；`QueryView` 查询前按分区原点平移射线/胶囊体，命中后将接触点转换回世界坐标。
  - `samples: Vec<Isometry<f32>>`：单帧跨多个固定步（`steps > 1`）时，平铺保存运动学平台插值姿态以及高速 `Dynamic` 刚体（单固定步位移 $> 0.02\text{ m}$ 或角速度 $> 0.01\text{ rad}$）的速度外推子步姿态（`apply_dynamic_extrapolation_for`）；`Proxy::aabb` 对所有子步包络求并集，每帧仅 `refit` 一次即可支持任意子步的 `SubstepQuery` 与 `support_delta_at(entity, point, substep)` 查询。
- **`QueryFilter` 与对称同宿主过滤（`ResolvedFilter` / `OwnerFilterHooks`）**
  - 分区清空时释放 QBVH 和更新工作区。非空分区刷新前检查节点与叶代理数组长度，任一超过 `max(64, 2 × 活代理数)` 时按稠密槽重建，包围盒仍覆盖全部子步。日常更新沿用增量路径，独立代理数组与实体索引保留容量供重访复用。
  - `QueryWorld` 与 `RapierBackend` 执行对称的碰撞过滤规则：① 排除自身及同一宿主（`owner`）下挂的物理骨骼碰撞体，保留跨角色骨骼与胶囊体交互；② 双向位掩码 `(a.memberships & b.filter) != 0 && (b.memberships & a.filter) != 0`；③ `PhysicsInputBuffer::non_walkable` 标记角色胶囊体与物理骨骼为不可踏面，供 `QueryFilter::walkable_only()` 在地面/跨阶探测中排除邻居角色。
- **`StepImpulses` 多子步接触冲量聚合器（`src/backend.rs`）**
  - 同一子步内对同一归属体的多个接触流形法向冲量求和，跨子步取峰值 `peak()`（避免 30 Hz 单帧双步将持续接触强度翻倍），并通过 `last(steps)` 区分 0 步高刷渲染帧（`None`）与有步进但末步脱离接触（`Some(0.0)`）。

### 跨线程帧同步契约

1. **帧首回收（`PhysicsReceive`）**　主线程调用 `PhysicsThread::collect_previous_output()` 取得上一帧异步求解完成的 `PhysicsOutputBuffer`。常规帧通过 `QueryWorld::sync_dynamics_staged(&output)` 暂存刚体位置、旋转和速度，查询仍看到上一份完整姿态及广相包围盒；单步模式通过 `sync_dynamics` 立即发布。
2. **同步查询准备（`SceneQuery`）**　调用 `QueryWorld::sync_inputs(&inputs, steps)`，在同一轮动态代理遍历中外推动态刚体、清理运动学平台旧样本并重设起始姿态，随后应用本帧编辑并统一更新查询树。同一平台在这批输入中有多个目标时，从帧初姿态插值到最后一个目标，原地覆盖该平台的中间样本。瞬移恢复权威旋转、清零线速度与角速度、废弃预测样本。
3. **并发移动与骨骼增量发布**　Mover 在 `WorkerPool` 中并发只读查询 `QueryView`。`CharacterQueries` 在移动后同步角色胶囊体变更，`BoneQueries` 在 `PhysicalPose` 后同步骨骼目标；两者按同一游标调用 `QueryWorld::sync_edits`，仅处理上次同步后追加的姿态目标、瞬移与形状修改。
4. **物理提交与单步**　`PhysicsThread::submit_step(inputs, time)` 将缓冲移交物理线程。常规帧允许求解器与 `AnimationPostPhysics`、`BoneSockets` 和快照提取重叠；`FrameInput::SINGLE_STEP` 在同一帧等待结果并立即更新查询、刚体变换和显示姿态。下一帧清空已消费的接触与触发事件，避免重放。

### 计算方法与适用条件

#### 三维 128 m 块量化 LWC 浮动原点重定基（`src/geometry.rs`）
设当前物理原点为 $\mathbf{O} = (O_x, O_y, O_z)$，观察者世界坐标为 $\mathbf{V}$。当三维欧氏偏移 $\|\mathbf{V} - \mathbf{O}\| > 256.0\text{ m}$ 时触发重定基：
$$\mathbf{O}_{\text{next}} = \left(\operatorname{round}\!\left(\frac{V_x}{128.0}\right)\cdot 128.0,\ \operatorname{round}\!\left(\frac{V_y}{128.0}\right)\cdot 128.0,\ \operatorname{round}\!\left(\frac{V_z}{128.0}\right)\cdot 128.0\right)$$
重定基时对所有 Rapier 刚体施加平移 $\boldsymbol{\Delta} = \operatorname{vec3}(\mathbf{O}_{\text{old}} - \mathbf{O}_{\text{new}})$ 且传入 `wake_up = false`，保持休眠刚体稳态；查询世界的静态 `Qbvh` 使用独立 `4 km` 阈值的 `static_origin`，避免跨越 `128 m` 边界时触发静态树重平衡。

#### 双分区最佳优先剪枝扫掠与按需 CCD
- **静态遮挡剪枝（`best_partition_hit`）、精确长方体扫掠与面法线还原**　先遍历 `statics` QBVH；若在距离 $t_{\text{static}} < L$ 处命中，立即将 `max_time_of_impact` 收缩为 $t_{\text{static}}$ 再进入 `dynamics` 最佳优先遍历。`sweep_capsule_filtered` 采用 `target_distance = 0.005 m`，通过 `ExactCuboidQueryDispatcher` 对 `(Cuboid, Ball/Capsule)` 执行 `f64` 解析/保守推进形状投射（消除宽路面/人行道长方体上 `f32` GJK 提前收敛导致的毫米至厘米级高度抖动），其余形状委托 `DefaultQueryDispatcher`；返回归一化步长比例 $\text{toi} \in [0, 1]$，并通过 `resolve_surface_normal` 在 `SweepHit::surface_normal` 暴露真实目标碰撞体面法线及 `started_penetrating` 标志，`support` / `support_filtered` 拒绝起点位于实体内部的伪 `+Y` 命中。
- **按需 CCD 速度滞回**　动态刚体满足 $\|\mathbf{v}\|^2 > 64.0\ (8\text{ m/s})$ 时开启连续碰撞检测，降至 $\|\mathbf{v}\|^2 < 25.0\ (5\text{ m/s})$ 时关闭。

#### 球铰关节角电机映射与运动学父锚点硬投影（`src/rapier_backend/joints.rs`）
- **角电机目标**　将目标相对四元数规范至 $q_w \ge 0$ 半球后，按 Rapier 0.22 正弦半角误差定义映射三轴目标角：
  $$\theta_k = 2\arcsin\!\big(\operatorname{clamp}(q_k,\ -1,\ 1)\big), \qquad k \in \{x, y, z\}$$
- **运动学父锚点硬投影**　对 `parent.is_kinematic() && child.is_dynamic()` 的物理骨骼关节，在每子步求解后计算世界锚点位置偏差 $\mathbf{e} = T_p\mathbf{a}_1 - T_c\mathbf{a}_2$。若 $\|\mathbf{e}\|^2 > 10^{-8}$，直接补偿子刚体位置 $\mathbf{x}_c \leftarrow \mathbf{x}_c + \mathbf{e}$ 与锚点相对线速度，消除高速运动时的挂件拉伸脱节。

## 修改与扩展

新增碰撞形状先定义尺度和坐标系，确保静态分区与动态分区给出一致的过滤、法线和首个命中距离。新增求解参数时同步快照、后端转换与重建路径。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-physics`。

对照两分区最近命中和全量扫描，再测同帧删除重建、零步与多步。人物偶发穿透时先检查查询版本和碰撞体生命周期，随后再调整求解参数。

### 关联文档

- 角色运动学与胶囊体扫掠消费端：[engine-mover.md](engine-mover.md)
- 物理动画与运行时流水线编排：[engine-runtime.md](engine-runtime.md)
- 跨模块接口契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
