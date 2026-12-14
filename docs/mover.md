# NPC 移动、物理与动画图

[首页](../README.md) · [场景](scenes.md) · [世界分区与 ECS](world-ecs.md)

理解扫掠和滑动可先做[一次沿墙移动的手算](physics-basics.md#第四课角色移动为什么要查询)。随后追踪[查询快照](physics.md)如何影响[动作选择](animation-runtime.md)。

先从[单人场景](scenes.md#从一份新清单追踪角色)建立可复现的输入。跨帧交接见[帧时间与模拟步](architecture.md#帧时间与模拟步)，状态正确但显示不连续时参阅[运动与历史排查](operations.md#角色与刚体)。

## 运行 Highpass

```powershell
cargo build --locked --release -p citadel-studio
.\target\release\citadel-studio.exe --scene highpass --npcs 1
.\target\release\citadel-studio.exe --scene highpass --npcs 36 --benchmark 600 --gpu-overlap
```

[交通规则](../scenes/highpass/src/traffic.rs) 按六列布置巡路角色。控制器按前进方向计算到三处障碍的距离。接近低墙触发单跳，接近高墙后在空中再次起跳，接近石栏时申请翻越。实际成功与否由移动系统和碰撞查询裁决。首名角色另有两个手臂碰撞体，物理结果按权重影响最终蒙皮矩阵。

## 状态由谁写入

| 数据 | 写入方 | 读者 |
| --- | --- | --- |
| 目标方向、朝向、跳跃、翻越、速度档位和风格 | 场景的 `AgentBehavior::update` 返回 `AgentMotion` | [NpcMoverSystem](../crates/engine-runtime/src/runtime.rs) |
| 角色脚底位置、朝向、速度、移动模式和跳跃次数 | [MoverComponent](../crates/engine-mover/src/mover.rs) | 世界变换、运动学胶囊、动画图、下一次场景决策 |
| 刚体姿态和速度、场景查询和接触事件 | [Rapier 后端](../crates/engine-physics/src/rapier_backend.rs) | 运行时、Mover 和动画反馈 |
| 动画状态、姿态与蒙皮矩阵 | [GraphPlayer](../crates/engine-uaf/src/graph.rs) 与 [TraitStack](../crates/engine-uaf/src/traits.rs) | 渲染快照 |

`SceneBuilder::add_agent` 根据 Mover 的半高和半径自动创建运动学胶囊。场景只注册一次 NPC，箱子、球等物体单独按 `BodyKind::Dynamic` 注册。`NpcAgent` 是一次性装配参数。流入的角色可在 `StreamingCommit` 应用 `NpcAgent::install` 或将 `NpcAgent::enqueue` 交给命令缓冲。`AgentActivity` 对齐角色索引，`PhysicsBindings` 负责胶囊的注册、暂停和释放。行为接口只读 Mover 和查询快照。场景需通过 `AgentMotion::teleport` 请求重置位置。

[World 系统图](system-graphs.md) 中，`NpcMover` 的[移动作业](../crates/engine-runtime/src/runtime/movement.rs)修改 `MoverComponent` 及控制器状态。[EvaluateAnimation](../crates/engine-runtime/src/runtime/animation.rs) 单独更新 `UafInstance`。查看当前角色可用 `engine.agent(id)` 或遍历 `engine.npcs()`。

1. `PhysicsReceive` 取回上次物理输出，`SceneQuery` 发布接触冲量和不可变查询快照，`PhysicsWriteback` 交付动态刚体变换。运行时完成流送和当前模拟阶段的 ECS 更新。
2. 角色先检查模拟范围、所在区和最近支撑体所属区的碰撞是否就绪。没有姿态的远处角色可先求一次待机姿态。新提交的静态碰撞要等下一份快照。
3. Mover 按[共享计划](engine-time.md)以 60 Hz 积分，交互模式单帧最多接纳 50 ms，离线模式执行所有到期步。短按会跨无子步帧保存，长按只消费一次。起跳后第二次按下可再起跳，走出边缘会占用地面起跳机会，着地清零。`max_jumps` 默认为 2。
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
- 这是代码和 JSON 驱动的状态图。当前示例使用预设路线，不含导航网格、自由人群避让、全身布娃娃或可视化节点编辑器。移动平台跟随、跨区预取和大范围传送仍需独立验证。

## 验证

```powershell
cargo test --locked -p engine-mover -p engine-uaf -p engine-runtime
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```

第二条需要 Vulkan。验收读首名角色的移动事件、全场接触与迁移计数、关节数量和离屏像素。随后移动镜头、启停额外模拟中心、销毁角色，并核对附属实体的代次和数量。详见[验证报告](highpass.md)。
