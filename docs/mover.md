# NPC 移动、物理与动画图

[训练场与录像](traversal.md) · [物理与查询](physics.md) · [动画运行时](animation-runtime.md) · [World ECS](world-ecs.md)

从角色脚下看，翻过栏杆和翻上平台最重要的区别是**最后要站在哪里**。栏杆后面的地面必须可达，平台上则要有容纳脚掌和整个胶囊的空间。先从碰撞确定这个目标，再让动作去匹配它。

## 状态由谁写入

| 数据 | 负责写入 | 读取者 |
| --- | --- | --- |
| 方向、跑步、跳跃、滑铲、冲刺、是否自动翻越 | 场景的 [AgentBehavior](../scenes/traversal/src/pilot.rs) | [NpcMover](../crates/engine-runtime/src/runtime/movement.rs) |
| 形状、运动学目标和已完成的刚体位姿 | [同步查询系统](../crates/engine-runtime/src/runtime/physics.rs) | 区域行为、Mover、镜头 |
| 障碍测量、移动模式、脚底位置、姿态方向和移动事件 | [MoverComponent](../crates/engine-mover/src/mover.rs) | 碰撞胶囊、动画反馈、显示插值 |
| 候选片段和根轨迹 | [AnimationGraph](../crates/engine-uaf/src/traversal.rs)，加载后只读 | Mover 的固定步作业 |
| 采样相位、混合姿态、接触误差和骨骼矩阵 | [UAF 姿态作业](../crates/engine-uaf/src/traits/presentation.rs) | 骨骼物理、挂点、蒙皮 |
| 箱子等动态刚体、关节和接触 | [Rapier 后端](../crates/engine-physics/src/rapier_backend.rs) | 下一轮物理反馈及查询导入 |

`SceneBuilder::add_agent` 用胶囊注册角色。Mover 的世界位置是脚底，物理代理的位置是脚底加 `body_offset()`。普通站姿半段长 0.55 m、半径 0.30 m，总高 1.70 m。把胶囊中心直接当作脚底会产生 0.85 m 偏移。

## 一次自动翻越

```mermaid
flowchart TD
    A[当前固定步的场景查询] --> B[测前缘、高度、厚度、落点、手脚接触点]
    B --> C{可站立的表面在哪里}
    C -->|薄栏后有地面| D[筛选 Vault]
    C -->|宽台面可站| E[筛选 Mantle]
    C -->|空间不够| X[保持普通移动和碰撞]
    D --> F[按几何和进入速度给片段打分]
    E --> F
    F --> G[提取 Root Motion 并分段扭曲]
    G --> H{全程胶囊预检通过}
    H -->|否| I{还有候选}
    I -->|有| G
    I -->|无| X
    H -->|是| J[锁定片段与目标]
    J --> K[每步复查支撑和扫掠实际增量]
    K --> L[发布已消费的根位移和姿态相位]
    L --> M[混合姿态和正向运动学]
    M --> N[全身 IK 与手脚锁定]
    N --> O[蒙皮、物理骨骼混合与渲染快照]
```

### 1. 从查询得到几何约束

[probe_traversal](../crates/engine-mover/src/traversal.rs) 使用 `QueryView::at_substep`。先沿归一化的水平意图扫一个站立胶囊。自动触发要求在地面行走、有足够方向输入、没有分层移动，且这一刻没有主动跳跃。自动探测距离为 1.15 m。`vault_pressed` 可显式请求较远的 1.55 m 探测，仍须通过几何和轨迹检查。

- 正面法线与前进方向的点积须 ≤ −0.55。膝盖高度另扫一个球，排除只能碰到头部的低顶门。普通动态刚体不作为障碍支撑或落点。
- 前缘向里 0.08 m 探顶，法线 Y 至少为 0.65，允许相对脚底高 0.25～1.60 m。
- 沿行进方向寻找第一段连续顶面，近处每次深入 0.10 m，超过约 1 m 后每次深入 0.24 m。首次失去支撑后用六次二分逼近后缘。最大测量深度 4.80 m，更深的平台按这一上限记录。高度允许约 0.12 m 起伏。连续性依据支撑高度判断，同一复合网格里的地面和栏杆仍能分开，相邻分区的拼接平台也能合并。
- 对半径 `r` 的胶囊使用下表。选好落点后，在其前后左右各偏移一个半径复查支撑，再投影右掌、左掌、右脚和左脚的接触点。测量值、支撑和落点的实体句柄一并保存到 `TraversalProbe`。

| 情况 | 条件 | 目标 |
| --- | --- | --- |
| 翻过 Vault | 厚度 ≤ `2r + 0.08` 且高度 ≤ 1.25 m | 后缘再向前 1.30 m 探地，落点需比顶面低至少 0.20 m |
| 攀上 Mantle | 厚度 ≥ `3r + 0.08` | 从前缘向内 `2r + 0.08` 的顶面 |
| 过渡区、无落点、手脚支撑不足 | 默认半径下厚度在 0.68 和 0.98 m 之间，或任一必要检查失败 | 保持正常碰撞。可改为跳跃或绕行 |

例如训练场第一道栏杆实测厚 0.460 m，落点在前缘之后约 1.76 m。随后平台实测厚 3.596 m，落点只深入台面 0.68 m。即使两者使用同一种材质，结果也相同。

### 2. 选择最匹配且能完成的动作

Mover 定义 `TraversalMotion` 接口，UAF 的 `AnimationGraph` 实现 `choose` 和 `sample`。这样控制器无需依赖具体骨架或姿态虚拟机。运行时使用 `simulate_with_motion` 注入图。只有 `simulate_frame` 或没有动作库时，不能产生自动翻越位移。

候选先按 Vault 或 Mantle 过滤。将测量值与片段参考值之差分别记作 Δh、Δd、Δv 和 Δs。最后一项是沿进入方向的落点距离减去原片段前进距离。

```text
cost = (Δh / 0.18)² + (Δd / depth_scale)² + (Δv / 2.5)² + (Δs / 1.5)²
depth_scale = 0.22 m（翻过）或 1.5 m（攀上）
```

候选按代价从低到高尝试，同分依名称顺序。每个候选用扭曲后的轨迹做一遍 60 Hz 胶囊扫掠，终点须落在目标 1 mm 内。预检失败继续尝试下一个，全部失败则不启动。完整预检仅在有合格障碍并尝试启动时执行。启动后只保存 `TraversalPath` 中的测量、片段 ID 和时长。

### 3. 根运动和 Motion Warping

以片段的起跳、两个同步点和落地帧切成三段。翻过使用相位 0.31 和 0.65，攀上使用 0.27 和 0.61。每段沿用原始根轨迹的前进进度，重映射到实际距离。前两段分别保证接近前缘、抬升和越过边缘的空间。末段收敛到落点。竖向保留局部隆起并分配端点高度差，横向保留相对摆动。偏航在接近阶段对齐方向，并保留原动作的局部变化。

[每步执行](../crates/engine-mover/src/traversal.rs)使用下一个相位的累计根曲线，减掉已经实际走过的位移。这样可以吸收最后一个不足整步的片段末尾和数值误差。Mover 对候选增量再扫胶囊。它只向动画发布已执行的平移、偏航和落点修正。`last_root_motion` 是结果，不能再写回一次世界根。

预检无法预测下一帧突然出现的障碍。执行时会复查落点和顶面的实体代次及高度，偏差达到 0.035 m 或支撑消失就中止。撞到不可行走的面也会中止并由普通接地或空中逻辑接管。目标记录在本次动作的起始坐标系内，尚不支持攀着持续平移、旋转的平台一起运动。

### 4. 显示姿态与 Full Body IK

固定步位置用于碰撞，显示位置可在最后两步之间插值。`TraversalPose::new` 用**显示根**将四个接触点转换到骨架模型空间。使用模拟根做这一步会在插值帧引入可见的手掌滑移。

[FullBodyRig](../crates/engine-uaf/src/full_body_ik.rs) 在建立骨架绑定时缓存骨盆、脊柱和四肢分支。正向运动学后按接触窗口把掌底和鞋底目标转成腕、踝约束。最多八轮联合分配无法触及的距离，骨盆位移上限为满权重时 0.44 m，脊柱总转动预算为 0.50 rad。随后按肘或膝的弯曲平面解二段骨链并调整末端朝向。无法触及的目标保留误差，缺失的骨链跳过。最后统一乘逆绑定矩阵。

`ContactReport` 的 `before`、`after` 记录四个表面参考点到目标的距离。物理姿态混合尊重锁定权重。该求解器针对当前双足角色，掌底和鞋底的局部偏移依赖骨架比例。更换骨架时应核对关节映射、弯曲方向和接触偏移。普通走跑的 `FootIkTrait` 仍按根附近的地面高度修正。

## 动作资产

[角色配置](../assets/motion/character-profile.json) 中 `flight` 指定片段帧窗口，`motion` 指定类型、标定几何、速度、倍率、两个同步点和四个接触窗口。每个窗口按“开始淡入、完全接触、开始释放、结束淡出”排列，`null` 表示不锁定。当前 Vault 只用右掌和右脚，Mantle 用双手和双脚。

- 有 `motion` 的片段按小端 `f32` 存储。每帧依次为根轨迹 `[横向, 高度, 前进, 偏航弧度]`、原地姿态的四个标量和各骨局部四元数。字节步长为 `16 × (骨数 + 2)`。其他片段少第一组，步长为 `16 × (骨数 + 1)`。
- [加载器](../crates/engine-uaf/src/graph.rs) 校验帧大小、有限值、四元数和起落窗口。声明 `motion` 必须提供同名文件。同步点须严格递增，接触窗口有序，每段都须向前推进，动作时长限 0.1～4 秒。
- [离线脚本](../assets/motion/source/bake_actions.py) 从已有 Kimodo 翻越、下蹲和跑步片段以及编排的关键姿态烘焙动作。翻过保留原始前进节奏并加入抬升，快版另调收腿和倾身。攀上以支撑、抬腿和站立关键姿态配合腿部求解。滑铲和冲刺也各自有独立姿态。运行时直接读烘焙结果，无需 Python 或动作生成服务。

```powershell
# 仅重烘焙时需要 Python、NumPy 和 SciPy
python assets/motion/source/bake_actions.py
cargo test --locked -p engine-uaf --test traversal
```

## 动画图

[优先级表](../assets/motion/pose-graphs/locomotion.json) 按 Vault、Mantle、Slide、Dash、Land、DoubleJump、Jump、Fall、Run、Walk、Idle 的顺序选择。翻过接原片段落地尾段，攀上站稳后回到地面移动。受击作为独立层叠加。选择状态在降频判断之前，离地、滑铲、冲刺和关键反馈会要求及时采样。图程序和骨骼频率见 [UAF](uaf.md)。

滑铲把胶囊高度降到 1.00 m。0.75 秒后先向上扫新增的空间，仍被压住时保持低姿并允许转向。冲刺是分层移动，也经过普通碰撞。零步输入边沿会保存到下一固定步，低帧率下同一输入不会在每个子步重复触发。

## 验证

```powershell
cargo test --locked -p engine-mover -p engine-uaf -p engine-runtime
cargo test --locked -p citadel-studio traversal_ -- --ignored --test-threads=1 --nocapture
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```

[CPU 回归](../crates/engine-uaf/tests/traversal.rs) 覆盖不同刷新率、复合碰撞、拼接平台、头顶遮挡、支撑撤销和中途插入的障碍。后两条需要 Vulkan。训练场检查实际动作、手脚和分区，Highpass 还检查多角色、骨骼关节和销毁。

## 运行 Highpass

```powershell
cargo run --locked --release -p citadel-studio -- --scene highpass --npcs 36
```

需要逐个观察动作时可切到[单人训练场](traversal.md)。[活动域](streaming.md#p2四个模拟域)分别决定角色是否移动、是否接受 AI 控制、是否有物理胶囊和是否求值动画。Mover 还要等待[脚下与支撑格就绪](physics.md)。
