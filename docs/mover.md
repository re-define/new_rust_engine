# NPC 移动、开放模式、防穿墙扫掠与障碍翻越

[engine-mover 模块手册](modules/engine-mover.md) · [配送员与场景](modules/scene-afterlight.md) · [物理与查询](physics.md) · [动画与物理对齐](animation-physics-sync.md) · [UAF 动画运行时](uaf.md) · [World ECS](world-ecs.md)

从角色脚下看，翻过栏杆（Vault）和攀上平台（Mantle）最重要的区别是**最后要站在哪里**。栏杆后面的地面必须可达，平台顶面则要有容纳脚掌与整个站立胶囊的连续空间。`engine-mover` 先从同步物理查询确定几何目标与落点，再由动画候选片段匹配并经过全程 60 Hz 胶囊扫掠准入验证。

---

## 1. 状态归属与开放扩展模型

| 数据 | 负责写入 | 读取者 |
| --- | --- | --- |
| 移动意图、奔跑、跳跃、滑铲、冲刺、自动翻越开关 | 场景的 `AgentBehavior`，见[配送路线](../scenes/afterlight/src/dispatch.rs) | [NpcMover](../crates/engine-runtime/src/runtime/movement.rs) |
| 静/动双树几何、运动学子步目标与动态刚体位姿 | [同步查询系统](../crates/engine-runtime/src/runtime/physics.rs) | 场景行为、Mover、镜头 |
| 障碍测量、开放 `ModeId`、脚底位置、朝向、事件与预测轨迹 | [MoverComponent](../crates/engine-mover/src/mover.rs) | 运动学胶囊、动画反馈、显示插值 |
| 候选翻越片段、动作程序与累计根轨迹 | [AnimationGraph](../crates/engine-uaf/src/traversal.rs)（只读） | Mover 的固定步积分 |
| 采样相位、混合姿态、接触误差与骨骼蒙皮矩阵 | [UAF 姿态作业](../crates/engine-uaf/src/traits/presentation.rs) | `PhysicalPose`、骨骼挂点、渲染快照 |
| 独立动态刚体、骨骼球铰与接触事件 | [Rapier 后端](../crates/engine-physics/src/rapier_backend.rs) | 下一帧物理反馈与查询导入 |

- **脚底与胶囊中心偏移**：Mover 世界坐标是**脚底**，物理胶囊中心在脚底上方 `body_offset() = current_half_height() + capsule_radius`。默认站立半段长 `0.55 m`、半径 `0.30 m`（总高 `1.70 m`），偏移 `0.85 m`；滑铲时半段长缩至 `0.20 m`（总高 `1.00 m`），偏移 `0.50 m`。
- **开放 `ModeId(u32)` 与自定义模式注册**：内置 `WALKING(0)`、`FALLING(1)`、`VAULTING(2)`、`MANTLING(3)`、`SLIDING(4)`；自定义模式占据 `>= 1024`（`FIRST_CUSTOM`）空间，支持 `ModeId::from_name("Climbing")`（确定性 FNV-1a 哈希）或 `ModeId::custom(offset)`，通过 `MoverComponent::register_mode(id, Arc::new(mode))` 与 `set_active_mode(id)` 在运行时接入新移动模式，无需修改 `engine-mover`。
- **叠加分层移动（`LayeredMove` + `LayerFlags`）**：通过 `queue_layered_move` 叠加冲刺（`DashMove` 携带 `LayerFlags::DASH`）、击退等有限寿命位移层，支持 `Additive` / `Override` / `Blend(w)` 混合；翻越期间自动暂停分层叠加，确保扭曲接触轨迹不被破坏。

---

## 2. 防穿墙胶囊 Sweep & Slide 与翻越中止

每个 60 Hz 固定步在 [mover.rs](../crates/engine-mover/src/mover.rs) 中执行最多 3 次迭代的胶囊扫掠与滑行：
1. **安全前移**：从脚底上方 `body_offset() + 0.01 m` 发起 `sweep_capsule`，按 `(hit.toi - 0.001 / len).clamp(0.0, 1.0)` 扣留 1 mm 表面皮肤余量前进并扣减剩余向量 `remaining`。
2. **擦壁/微穿透防穿隧微推（Anti-Tunneling Nudge-Out）**：当剩余位移与命中法线的点积 `inward = remaining.dot(hit.normal) >= -1e-6`（即胶囊正擦过平行墙面或初始轻微贴面穿透）时，不再提前终止或跳过 `remaining`，而是沿 `hit.normal` 微推 `0.002 m`（零安全前移时）或 `0.001 m` 后继续下一轮扫掠，彻底防止高速贴墙滑行跳过前方转角或柱体。
3. **滑行投影与翻越撞墙取消**：若 `inward < -1e-6`，剔除指向墙内的法向分量 `remaining -= hit.normal * inward`；若此刻正处于翻越/攀上阶段（`traversing`）且撞到非可行走陡壁（`hit.normal.y < 0.65`），立刻调用 `cancel_traversal()` 清除 `state.traversal` 并切换至 `ModeId::FALLING`（钳制向上速度 `<= 0`），防止角色卡墙或穿模。
4. **贴地吸附与弹簧地面**：扫掠后若满足下探条件（`proposed.linear_velocity.y <= 0.01` 且非翻越中段），通过 `query.support` 执行 `0.20 m` 上探 + `0.22 m`（接地）/ `0.04 m`（空中）下探；若踩中带正向 `surface_impulse` 的弹跳面，立刻施加弹射速度并转入 `FALLING`。

---

## 3. 一次自动/手动翻越与连续厚度覆盖

```mermaid
flowchart TD
    A["当前固定步 SubstepQuery"] --> B["probe_traversal<br/>(静止手动按键回退至 orientation × Vec3::Z)"]
    B --> C["正面/膝盖球扫 + 顶面探测 (0.25..1.60 m) + 厚度二分扫描 (≤4.80 m)"]
    C --> D{"连续厚度分类<br/>(消除死区)"}
    D -->|"厚度 ≥ 2r + 0.08<br/>且 land_depth 顶面有支撑"| E["Mantle 攀上<br/>(覆盖宽台面与中间厚度墙)"]
    D -->|"薄障碍 < 2r + 0.08<br/>或顶面不可站立 → 共用 probe_vault_floor"| F["Vault 翻过<br/>(高度 ≤ 1.25 m，后缘+1.30 m 落差 ≥ 0.20 m)"]
    D -->|"无合法落点 / 足迹或四肢点不足"| X["保持普通移动与碰撞"]
    E & F --> G["TraversalMotion::choose 按几何与速度打分排序"]
    G --> H["提取 Root Motion 并三段 Motion Warping"]
    H --> I{"admissible()<br/>全程 60 Hz 胶囊扫掠无碰撞且终点误差 < 1 mm?"}
    I -->|否| J{"还有下一候选?"}
    J -->|有| H
    J -->|无| X
    I -->|是| K["锁定 TraversalPath (VAULTING / MANTLING)"]
    K --> L["每步复查顶面与落点实体/高度 (±0.035 m) + 扫掠实际增量"]
    L --> M["显示根插值 TraversalPose + FullBodyRig 4 肢体 IK + 蒙皮与物理混合"]
```

### 3.1 从查询得到几何约束（`probe_traversal`）

[traversal.rs](../crates/engine-mover/src/traversal.rs) 在当前 60 Hz 固定步对应的 `SubstepQuery` 上执行探测：
- **触发条件与静止朝向回退**：要求接地、处于 `ModeId::WALKING` 且无活跃分层移动。自动翻越（`auto_traverse`）探测距离 `1.15 m`（需非跳跃且输入长度平方 `>= 0.04`）；手动按下 `vault_pressed` 探测距离 `1.55 m`，**当角色站立静止（`intent.length_squared() < 1e-4`）时，自动回退使用角色当前朝向 `self.state.orientation * Vec3::Z` 作为探测方向**。
- **立面、膝部与动态体排除**：正面法线满足 `hit.normal.dot(fwd) <= -0.55`，排除动态刚体（`BodyKind::Dynamic`）；在膝盖高度（`radius + 0.04`）额外执行球扫，排除仅头顶受阻的滑铲低顶门。
- **顶面与连续厚度二分**：从前缘向内 `0.08 m` 探顶（`normal.y >= 0.65`，高度 `0.25..=1.60 m`）；沿前进方向按步长 `0.10 m`（`< 1 m`）与 `0.24 m`（`>= 1 m`）推进至最大 `4.80 m`，首次失撑后做 6 次二分精确定位后缘。连续性基于高度（允许 `±0.12 m`）判断，兼容复合碰撞体与跨区块拼接平台。
- **连续厚度分类（零死区）与共用落点探测**：

| 情况 | 判定条件（胶囊半径 `r`，默认 `0.30 m`） | 落点与分类策略 |
| --- | --- | --- |
| **攀上 Mantle** | `thickness >= 2r + 0.08`（默认 `>= 0.68 m`）且在 `land_depth = (2r + 0.08).min((thickness - r).max(r)).max(r)` 处存在顶面支撑 | 统一覆盖宽平台（`>= 3r + 0.08`）与中等厚度墙体（`2r + 0.08 .. 3r + 0.08`），**不再存在旧版 0.68～0.98 m 厚度死区** |
| **翻过 Vault** | `thickness < 2r + 0.08`，或中等墙体顶面 `land_depth` 无合法支撑时自动回退 | 两条路径复用同一个 `probe_vault_floor` 闭包：要求 `height <= 1.25 m`，在后缘外 `1.30 m` 处下探地面（上探 `0.35 m` / 下探 `0.45 m`），落点须比顶面低至少 `0.20 m` |
| **足迹与四肢接触校验** | 对选定落点四周 `±r` 校验 4 点足迹支撑且排除动态体 | 投影右掌、左掌、右脚、左脚 4 个接触点与障碍/落点实体句柄一并存入 `TraversalProbe` |

### 3.2 动作选片、三段 Motion Warping 与运行期复查
- **解耦选片**：`Mover` 只依赖 `engine-core::motion::TraversalMotion`，`UAF` 的 `AnimationGraph` 实现 `choose` 与 `sample`：按 `cost = (Δh / 0.18)² + (Δd / depth_scale)² + (Δv / 2.5)² + (Δs / 1.5)²`（`depth_scale` 在 Vault 为 `0.22 m`、Mantle 为 `1.5 m`）从低到高尝试，并经 `admissible()` 做全程 60 Hz 胶囊扫掠，要求无碰撞且终点距离 `< 1 mm`。
- **无漂移累计采样**：`traversal_step` 采样下一相位的累计根位移并减去角色自起跳以来已实际移动的距离，自动吸收末步残余与数值误差。
- **动态世界保护**：每步 `update_traversal` 复查 `probe.support`（障碍顶面）与 `probe.end`（落点）的实体代次与高度，若支撑消失或高度偏差 `>= 0.035 m`，以及前文扫掠撞到陡墙时，均立刻 `cancel_traversal()` 交回普通空中/接地逻辑。

### 3.3 显示插值、FullBodyIK 与滑铲净空
- **显示根一致**：[runtime/movement.rs](../crates/engine-runtime/src/runtime/movement.rs) 将 `mover.state.mode_time` 按 `FIXED_DT * (1.0 - alpha)` 对齐到 `display_pose(alpha)`，使 `TraversalPose::new` 用**显示根**把四肢世界接触点变换至模型空间，消除插值帧上的手掌滑移。
- **全身 IK**：[FullBodyRig](../crates/engine-uaf/src/full_body_ik.rs) 在骨架绑定时缓存骨盆、脊柱与四肢，FK 后按接触窗口先迭代分配骨盆平移（满权上限 `0.44 m`）与脊柱转动（上限 `0.50 rad`），再解 4 条二段骨链并记录 `ContactReport` 供 `PhysicalPose` 抑制锁定肢体的物理覆盖。
- **滑铲与起身净空**：滑铲将胶囊半段长缩至 `0.20 m`（总高 `1.00 m`），持续 `0.75 s` 后调用 `can_stand` 沿竖直方向球扫新增头顶空间；若上方仍被低矮横梁或斜面压住，自动转为低姿可控爬行（`crawl_speed = 1.65 m/s`），直至空间足够才恢复站姿并通知物理层同步 `shape_changes`。

---

## 4. 固定步动作程序与 `StepGraph` 接入

除翻越外，`MoverComponent::simulate` 还支持通过 `MotionSources` 挂载两种固定步动画驱动：
1. **`MotionProgram`（`mover_actions` + `op: "mover"`）**：动作游标由 `Mover` 内部 `Player` 步进，经 `display_motion(alpha)` 插值采样。
2. **`StepGraph`（`propose` / `resolve`）**：由 `engine-runtime` 为启用 `SimulationState` 的 UAF 角色挂载，支持 `GraphDrive::FollowMover` 与 `GraphDrive::RootMotion`，确保多帧率下每步碰撞回执、通知 `step_id` 与 `MoverCheckpoint` / `AgentCheckpoint` 回放完全一致。

---

## 5. 动作资产与验证命令

- 翻越片段格式与校验见 [graph.rs](../crates/engine-uaf/src/graph.rs) 及 [测试配置](../crates/engine-uaf/tests/support/motion.rs)；Afterlight 配送员资产见 [bank.json](../assets/afterlight/dispatch/bank.json)（由 [parcel.py](../scenes/afterlight/blender/parcel.py) 生成）。

```powershell
# Mover 单元测试（模式、分层冲刺、多帧率步数守恒、防穿隧扫掠、翻越探测）
cargo test --locked -p engine-mover
# 翻越与固定步集成测试（窄栏杆、中间厚度墙、宽平台、头顶遮挡、滑铲、中途插入障碍）
cargo test --locked -p engine-uaf --test traversal
cargo test --locked -p engine-runtime runtime::movement::animation::tests
# Vulkan 场景配送员实测与跟拍录像
cargo test --release --locked -p citadel-studio afterlight_delivery_motion -- --ignored --nocapture
cargo run --locked --release -p citadel-studio -- --scene afterlight --npcs 48 --camera scenes/afterlight/cameras/courier.json --record-video target/dispatch.mp4 --seconds 7 --fps 30
```
