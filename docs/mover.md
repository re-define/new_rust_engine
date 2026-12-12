# NPC 移动、物理与动画图

[首页](../README.md) · [场景](scenes.md) · [世界分区与 ECS](world-ecs.md)

## 运行跑道

在仓库根目录构建 Studio 后运行以下命令。单人路线约 8 秒，36 人路线分六组错峰起跑。跑到终点后角色转向并往返。

```powershell
cargo build --locked --release -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene mover-lab
& $studio --scene mover-crowd --benchmark 600 --width 1280 --height 720 --gpu-overlap
& $studio --scene mover-lab --record-video captures/mover-lab.mp4 --width 1280 --height 720 --seconds 8.5 --fps 60
& $studio --scene mover-crowd --record-video captures/mover-crowd.mp4 --width 1280 --height 720 --seconds 9.6 --fps 60
```

[场景](../scenes/mover-lab/src/lib.rs)创建独立的 21 关节训练人偶、三道横栏和一个自由运动的刚体球。球在起跑前从侧面撞向第一条跑道的角色。受击由实际接触产生。其余跑道没有额外的球。[路线逻辑](../scenes/mover-lab/src/course.rs)根据角色到障碍物的距离提交方向和按键，分道通过 0.46 米低栏、1.36 米高墙和 0.83 米翻越栏。使用 `--npcs` 可改变人数。镜头按清单人数取景。

## 状态由谁写入

| 数据 | 写入方 | 读者 |
| --- | --- | --- |
| 目标方向、朝向、跳跃、翻越、速度档位和风格 | 场景的 `AgentBehavior::update` 返回 `AgentMotion` | [NpcMoverSystem](../crates/engine-runtime/src/runtime.rs) |
| 角色脚底位置、朝向、速度、移动模式和跳跃次数 | [MoverComponent](../crates/engine-mover/src/mover.rs) | 世界变换、运动学胶囊、动画图、下一次场景决策 |
| 刚体姿态和速度、场景查询和接触事件 | [Rapier 后端](../crates/engine-physics/src/rapier_backend.rs) | 运行时、Mover 和动画反馈 |
| 动画状态、姿态与蒙皮矩阵 | [GraphPlayer](../crates/engine-uaf/src/graph.rs) 与 [TraitStack](../crates/engine-uaf/src/traits.rs) | 渲染快照 |

`SceneBuilder::add_agent` 根据 Mover 的半高和半径自动创建运动学胶囊。场景只注册一次 NPC，箱子、球等物体单独按 `BodyKind::Dynamic` 注册。旧接口的 `DynamicCharacter`、`character_drives`、`is_dynamic_physics` 和手工胶囊偏移已移除。行为接口只读 Mover 和查询快照。场景需通过 `AgentMotion::teleport` 请求重置位置。

1. 游戏线程从上次物理输出读取动态刚体变换、接触冲量和不可变查询快照，完成流送和 ECS 系统更新。
2. 角色先检查模拟范围、所在区和最近支撑体所属区的碰撞是否就绪。没有姿态的远处角色可先求一次待机姿态。新提交的静态碰撞要等下一份快照。
3. Mover 按 60 Hz 积分，单帧输入最多累计 50 ms。短按会跨无子步帧保存，长按只消费一次。起跳后第二次按下可再起跳，走出边缘会占用地面起跳机会，着地清零。`max_jumps` 默认为 2。
4. 胶囊扫掠与滑动处理墙角。地面查询筛选可支撑的法线，弹跳表面可返回起跳冲量。翻越探测前方立面、顶部、落点以及弧线的 12 段净空。移动期间每个固定步再次扫掠，遇到新的阻挡可退出翻越。
5. 运行时把脚底位置换算为胶囊中心，向物理世界提交运动学目标。动态刚体可被胶囊推动。受击会触发动画，额外的击退位移应交给 Mover 的分层移动。物理求解器不会覆盖角色位置。

## 动画图

[UAF 动画运行时](uaf.md) 介绍[求值图](../assets/motion/pose-graphs/evaluation.json)的控制分支、片段播放、分层遮罩、任务执行和性能诊断。

[locomotion.json](../assets/motion/pose-graphs/locomotion.json) 定义状态优先级、速度阈值、切换时间、落地时长以及受击阈值和衰减时间。加载时检查状态完整性和参数范围。每个角色独立持有状态和计时器，同一动作库共享只读规则及片段。

```mermaid
flowchart LR
    A[移动轨迹与地面查询] --> B[状态选择]
    B --> C[待机 / 走 / 跑]
    B --> D[起跳 / 二段跳 / 下落]
    B --> E[翻越]
    B --> F[落地缓冲]
    C --> G[动作匹配和步态混合]
    D --> H[跳跃片段和收腿]
    E --> I[翻越片段与手掌接触]
    F --> J[上一动作的落地段]
    G --> K[姿态过渡]
    H --> K
    I --> K
    J --> K
    K --> L[受击叠加]
    M[刚体接触冲量] --> L
    L --> N[骨骼矩阵与渲染快照]
```

- 速度、接地、起跳次数、垂直速度、落地事件、翻越相位和碰撞冲量通过 `PhysicsAnimFeedback` 传入。状态选择先于姿态降频。离地、落地、状态切换及受击期间强制及时更新姿态，远处稳定走跑可降到 30 或 15 Hz。
- 走跑复用[现有 Kimodo 动作库](../assets/README.md)。`jump.bin` 和 `vault.bin` 使用[角色配置](../assets/motion/character-profile.json)中的起落帧。二段跳重采样起跳段并叠加左右腿不对称收腿。动画根平移不会再次累加到角色位移。
- 翻越在原动作的掌撑窗口中按障碍顶面修正蒙皮位置。修正有上限，不影响碰撞体。受击层按冲量越过阈值触发，作用于胸部并按时间衰减。
- 这是代码和 JSON 驱动的状态图。当前示例使用预设跑道，不含导航网格、自由人群避让、全身布娃娃或可视化节点编辑器。移动平台跟随、跨区预取和大范围传送仍需独立验证。

## 验证

```powershell
cargo test --locked -p scene-mover-lab -p scene-kovir -p engine-mover -p engine-uaf -p engine-runtime
```

单人测试以 30、60、144 FPS 驱动同一套 60 Hz 模拟，往返逐栏验证脚底高度、动作顺序和两端接地。多人 CPU 测试让 36 条路线分别读取同一份静态场景快照。完整的 Studio 基准同时运行所有角色和物理代理。`Animation actors` 统计进入过每个状态的不同角色数，单人和多人场景都应只有 1 人触发 `Hit`。控制器、动画和物理求解时间分列统计。离屏基准不含窗口显示和视频编码开销。
