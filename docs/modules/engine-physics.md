# `engine-physics` — 双分区同步碰撞查询与异步确定性刚体物理

- **所属层级**：Layer 1 — 资产与模拟领域层（Synchronous Scene Query & Asynchronous Rigid-Body Simulation Layer）
- **Crate 路径**：`crates/engine-physics`
- **工作区依赖**：仅 `engine-core`、`engine-assets`（及 `rapier3d 0.22` [`simd-stable`]、`crossbeam-channel`、`glam`、`serde`），与 `engine-uaf` 及渲染层完全解耦。

---

## 1. 模块职责与系统定位

`engine-physics` 采用**“同步无锁游戏侧空间查询 + 异步单步在途刚体求解线程”**双轨架构：

1. **同步双分区查询世界（`QueryWorld`）**：与后台求解器仅共享不可变 `PhysicsShape(SharedShape)`，将静态几何（独立 `static_origin` 附 `4 km` 宽容重定基阈值）与动态/运动学代理（`origin` 附三维 128 m 量化）分置两棵独立的 Parry `Qbvh<u32>` 树中（移动物体及跨越 128 m 边界均不触发静态世界树重平衡），同时为运动学平台与高速 `Dynamic` 刚体预采样/外推多子步姿态包络并提供 `support_delta_at` 平台刚体位移/偏航增量，供 `WorkerPool` 多线程并发运行 `Mover 2.0` 胶囊体扫掠与平台跟随。
2. **确定性 Rapier 刚体后端（`RapierBackend`）**：提供 `128 m` 块量化大世界浮动原点（LWC Floating Origin）、7 类几何形状、速度平方滞回按需 CCD、稳态休眠刚体输出过滤、球铰关节角电机与运动学父锚点硬投影，以及通用触发冲量区（Trigger Impulse Zones）。
3. **零分配循环缓冲物理线程（`PhysicsThread`）**：通过容量为 `1` 的有界通道与游戏主线程流水线并行推进固定步长 `FIXED_DT`，双向循环复用 `PhysicsInputBuffer` 与 `PhysicsOutputBuffer` 的底层堆容量。
4. **双频距离滞回激活策略（`PhysicsActivationConfig`）**：独立于 World Partition 单元格驻留，分别裁决刚体求解带（默认 `128 m / 144 m`）与静态查询驻留带（默认 `192 m / 224 m`），并通过 `PhysicsShape::xz_bounding_radius` + `query_active_with_radius` 按碰撞体真实水平足迹半径扩展静态查询驻留边界，防止全域路面/大型街区台基在镜头远离中心点时提前卸载。

---

## 2. 真实源码目录结构

```text
crates/engine-physics/src/
├── lib.rs                    # 公共符号重导出门面
├── activation.rs             # PhysicsActivationConfig 刚体(128/144m)与带水平足迹半径扩展的查询(192/224m)双滞回带
├── geometry.rs               # PhysicsShape(SharedShape), xz_bounding_radius, 7 类形状防退化构建, 128m LWC 原点、子步插值与几何面法线还原(resolve_surface_normal)
├── backend.rs                # PhysicsBackend trait, BodyKind, PhysicsBodySpawn, JointLink/Drive, ContactEvent, StepImpulses, TriggerEvent, DynamicBodySample, PhysicsInputBuffer, PhysicsOutputBuffer
│   └── scene_query.rs        # PhysicsSceneQuery trait, QueryFilter, SweepHit(含真实 surface_normal 与 started_penetrating) 与 SubstepQuery 子步适配器
├── query/                    # 同步双分区查询世界 (mod.rs Proxy/ProxyPartition, world.rs QueryWorld 同步与动态子步外推, view.rs QueryView/PhysicsSceneQuery, tests.rs)
├── rapier_backend.rs         # RapierBackend LWC 重定基, 按需 CCD, 多子步运动学推进与休眠边沿输出过滤
│   ├── contacts.rs           # OwnerFilterHooks 同归属骨骼互斥、求解期冲量捕获 Contacts 与触发冲量区
│   ├── joints.rs             # SphericalJoint 对称三轴限位、2*asin(q.imag) 角电机与运动学父锚点硬投影
│   └── tests.rs              # 关节锚点投影、反弹冲量、角电机与同归属骨骼互斥单元测试
└── thread.rs                 # PhysicsThread bounded(1) 异步线程与输入/输出缓冲零分配回收环
    └── tests.rs              # 异步步进插值、双缓冲触发反弹与 LWC 扩展形状集成测试
```

---

## 3. 核心数据结构与协议布局

- **`QueryWorld` 双分区结构**：
  - `statics: ProxyPartition`（`BodyKind::Static`，挂接独立 `static_origin: DVec3`，仅偏移 $> 4096\text{ m}$ 时重定基）与 `dynamics: ProxyPartition`（`Kinematic | Dynamic`，挂接三维 128 m 量化 `origin: DVec3`）各自维护 `proxies: Vec<Proxy>`、`tree: Qbvh<u32>`、`workspace: QbvhUpdateWorkspace` 与 `edits_since_rebalance`（增删代理后在本轮 `refit` 时重平衡，普通更新累积 `64` 次触发重平衡，整体重定基只刷新边界）；`QueryView` 查询前按分区原点平移射线/胶囊体，并在命中后将证人点转换回世界坐标。
  - `samples: Vec<Isometry<f32>>`：当单帧跨多个固定步（`steps > 1`）时，平铺保存运动学平台插值姿态以及高速 `Dynamic` 刚体（单固定步位移 $> 0.02\text{ m}$ 或角速度 $> 0.01\text{ rad}$）的速度外推子步姿态（`apply_dynamic_extrapolation_for`），`Proxy::aabb` 对所有子步包络求并集，每帧仅需 `refit` 一次即可支持任意子步的精确 `SubstepQuery` 与 `support_delta_at(entity, point, substep)` 支撑面刚体位移/偏航增量查询。
- **`QueryFilter` 与对称同宿主过滤（`ResolvedFilter` & `OwnerFilterHooks`）**：
  - `QueryWorld` 与 `RapierBackend` 严格执行完全对称的碰撞过滤规则：① 排除自身及同一宿主角色（`owner`）下挂的所有物理骨骼碰撞体，同时完整保留跨角色骨骼与胶囊体交互；② 双向位掩码 `(a.memberships & b.filter) != 0 && (b.memberships & a.filter) != 0`。
- **`StepImpulses` 多子步接触冲量聚合器**：
  - 同一子步内对同一归属体的多个接触流形法向冲量求和，跨子步取峰值 `peak()`（保证 30 Hz 单帧双步不会将持续接触强度翻倍），并通过 `last(steps)` 严格区分“0 步高刷渲染帧（`None`）”与“有步进但末步脱离接触（`Some(0.0)`）”。

---

## 4. 跨线程帧同步契约

1. **帧首回收（`PhysicsReceive`）**。主线程调用 `PhysicsThread::collect_previous_output()` 取得上一帧异步求解完成的 `PhysicsOutputBuffer`。常规帧通过 `QueryWorld::sync_dynamics_staged(&output)` 暂存刚体位置、旋转和速度，查询仍看到上一份完整的姿态及广相包围盒。单步模式通过 `sync_dynamics` 立即发布。
2. **同步查询准备（`SceneQuery`）**。调用 `QueryWorld::sync_inputs(&inputs, steps)`，在同一轮动态代理遍历中外推动态刚体、清理运动学平台旧样本并重设平台起始姿态，随后应用本帧编辑，统一更新查询树。瞬移恢复权威旋转、清零线速度与角速度、废弃预测样本，避免瞬移后首帧查询使用错误的朝向。
3. **并发移动与骨骼增量发布**。Mover 在 `WorkerPool` 中并发只读查询 `QueryView`。`CharacterQueries` 在移动后同步角色胶囊体变更。`BoneQueries` 在 `PhysicalPose` 后同步骨骼目标。两者按同一游标调用 `QueryWorld::sync_edits`，仅处理上一次同步后追加的姿态目标、瞬移与形状修改。
4. **物理提交与单步**。`PhysicsThread::submit_step(inputs, time)` 将缓冲移交物理线程。常规帧允许求解器与 `AnimationPostPhysics`、`BoneSockets` 和快照提取重叠。`FrameInput::SINGLE_STEP` 在同一帧等待结果，立即更新查询、刚体变换和显示姿态。下一帧清空已消费的接触与触发事件，避免重放。

---

## 5. 核心算法与数学公式

### 5.1 三维 128m 块量化 LWC 浮动原点重定基（`geometry.rs`）
设当前物理原点为 $\mathbf{O} = (O_x, O_y, O_z)$，观察者世界坐标为 $\mathbf{V}$。当三维欧氏偏移 $\|\mathbf{V} - \mathbf{O}\| > 256.0\text{ m}$ 时触发重定基（提供滞回防抖带）：
$$\mathbf{O}_{\text{next}} = \left(\operatorname{round}\!\left(\frac{V_x}{128.0}\right)\cdot 128.0,\ \operatorname{round}\!\left(\frac{V_y}{128.0}\right)\cdot 128.0,\ \operatorname{round}\!\left(\frac{V_z}{128.0}\right)\cdot 128.0\right)$$
重定基时对所有 Rapier 刚体施加平移 $\boldsymbol{\Delta} = \operatorname{vec3}(\mathbf{O}_{\text{old}} - \mathbf{O}_{\text{new}})$ 且传入 `wake_up = false`，绝不惊醒稳态休眠刚体；同步查询世界的静态 `Qbvh` 树使用独立 4 km 阈值的 `static_origin`，彻底消除跨越 128 m 边界时的静态树重平衡尖峰。

### 5.2 双分区最佳优先剪枝扫掠与按需 CCD
- **静态遮挡剪枝（`best_partition_hit`）与几何面法线还原**：先遍历 `statics` QBVH；若在距离 $t_{\text{static}} < L$ 处命中，立即将 `max_time_of_impact` 收缩为 $t_{\text{static}}$ 再进入 `dynamics` 最佳优先遍历。`sweep_capsule_filtered` 采用 `target_distance = 0.005 m`，返回归一化步长比例 $\text{toi} \in [0, 1]$，并通过 `resolve_surface_normal` 在 `SweepHit::surface_normal` 暴露真实目标碰撞体面法线（解决胶囊半球触碰平踏步阶梯前缘时的法线偏斜，使 `Mover` 无需额外射线即可识别可走踏步）及 `started_penetrating` 标志。
- **按需 CCD 速度滞回**：动态刚体满足 $\|\mathbf{v}\|^2 > 64.0\ (\text{即 } 8\text{ m/s})$ 时自动开启连续碰撞检测，降至 $\|\mathbf{v}\|^2 < 25.0\ (\text{即 } 5\text{ m/s})$ 时关闭。

### 5.3 球铰关节角电机映射与运动学父锚点硬投影（`rapier_backend/joints.rs`）
- **角电机目标**：将目标相对四元数规范至 $q_w \ge 0$ 半球后，按 Rapier 0.22 内部正弦半角误差定义映射三轴目标角：
  $$\theta_k = 2\arcsin\!\big(\operatorname{clamp}(q_k,\ -1,\ 1)\big), \qquad k \in \{x, y, z\}$$
- **运动学父锚点硬投影**：对 `parent.is_kinematic() && child.is_dynamic()` 的物理骨骼关节，在每子步求解后计算世界锚点位置偏差 $\mathbf{e} = T_p\mathbf{a}_1 - T_c\mathbf{a}_2$；若 $\|\mathbf{e}\|^2 > 10^{-8}$，直接补偿子刚体位置 $\mathbf{x}_c \leftarrow \mathbf{x}_c + \mathbf{e}$ 与锚点相对线速度，消除角色高速挥砍/冲刺时的物理挂件拉伸脱节。

---

## 6. 相关文档

- 角色运动学与胶囊体扫掠消费端：[engine-mover.md](engine-mover.md)
- 物理动画与运行时流水线编排：[engine-runtime.md](engine-runtime.md)
- 跨模块接口契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
