# `game-skyway` — 跨区平台跳跃的玩法库

- **Crate 路径**　[`games/skyway`](../../games/skyway/Cargo.toml)
- **实现入口**　[项目注册](../../games/skyway/src/lib.rs) · [关卡](../../games/skyway/src/course.rs) · [玩家和动作](../../games/skyway/src/runner.rs) · [移动策略](../../games/skyway/src/movement.rs) · [速度与接触](../../games/skyway/src/movement/kinetics.rs) · [系统](../../games/skyway/src/systems.rs) · [HUD](../../games/skyway/src/hud.rs)

## 职责与边界

[游戏清单](../../games/skyway/game.json)选择 `relay-v2` 逻辑和[路线场景](../../games/skyway/route/scene.json)。本包负责关卡、玩家、动作语义、检查点和 HUD。库只访问 CPU 领域模块，不持有 HWND、GPUI 或渲染设备。独立程序在 [player-skyway](player-skyway.md) 装配。

## 数据流与生命周期

关卡沿负 Z 轴排列九段 12 m 的平台，从首段中心到远端中心 96 m。两侧的楼群、穹顶、地表和平台外观进入静态渲染页。平台、两侧立柱、横梁及练习障碍的碰撞代理随区块激活。中心线保留普通跳跃路线。两侧使用相同的区块和物理装配流程，向左可练蹬墙与低梁滑行，向右可练攀上 1.5 m 台面与下坡滑行。角色根实体持有 `Player`、`MoverComponent` 和 `UafInstance`，其他网格通过 `AgentPart` 和 `SkinComponent` 共享根姿态。`Run` 只保存代际句柄与本局状态。

| 阶段与系统 | 生产和消费 |
| --- | --- |
| `PreStreaming / RunControl` | 处理暂停、重开、退出、掉落或手动返回检查点。调用 `MoverComponent::teleport`，在暂停时也按当前方向重算里程，申请一次历史重置，等待目标平台激活。角色与六个子部件由 [engine-sim](engine-sim.md) 一起提交 |
| `StreamingCommit / BindStreamedPlatforms` | 只看新增名称组件，恢复区块所带的 `Platform` 和 `Checkpoint`，重访不沿用旧句柄 |
| `PreMovement / MoveAndJump` | 按相机水平基向量生成运动输入，`PlayerInput.actions` 同时交付跳、冲刺与蹲的按住状态和按下边缘。Mover 在固定步消费，由物理查询决定支撑 |
| `LateTransform / PlatformContact` | 累积移动事件，角色在激活检查点中心落稳时发布 `Touch` |
| `CheckpointAndGoal` → `FollowCamera` | 独立消息游标推进检查点、折返和完成状态。相机用半径 0.19 m 的扫球避开立柱和横梁。低姿态时先检查竖向净空和前方开口。若角色已离开低梁但视点仍低，再向后做双高度扫球，等相机通过后渐进恢复。遇实墙仍收回相机臂 |
| `RelayHud` | 提取时组合进 `HudFrame`。显示距离、方向、检查点、坠落、暂停与通关。底部显示动作、水平速度、体力和冲刺跳提示 |

暂停时按 Q 或手柄 Back 可回到检查点。传送当帧更新角色、跟随相机和 HUD，保持停表，手动返回不增加坠落数。`Run::update_meters` 同时用于正常移动和传送，返程用全程减去角色沿路线距起点的距离。即使目标区块仍在加载，也能显示正确里程。恢复游戏且查询命中已激活的平台后，角色才继续移动。

### 移动与体力

操作见[项目手册](../game-projects.md#先跑通一个项目)。项目给玩家的 [Mover](engine-mover.md#项目移动策略) 安装 `Traversal`。角色每秒运行 60 个固定步，体力上限 3 格，每 270 步回 1 格，允许半格消费。停表不回体力，落地只重置空中次数和疲劳。暂停或设备复位清掉未消费的边缘与双击记录，重开或重生还会结束当前动作、回满体力。

| 动作 | 触发和约束 | 位移与消耗 |
| --- | --- | --- |
| 地面冲刺 | 按相机相对方向，无方向时朝镜头前方。启动步为第 0 步 | 花 1 格，峰值 16.13 m/s，约 0.62 秒内衰减 |
| 冲刺跳 | 第 18–29 步有效，跑出平台边缘仍可接。过早按会锁定本次机会。只有体力足够才出现蓝色提示 | 追加 1 格，水平起速 20.65 m/s，前 15 步空中转向加速度增加 30% |
| 空中跳、冲刺、下冲 | 每次腾空分别可用一次。双击蹲间隔须小于 0.44 秒。连续按住只触发一次 | 分别花 1、1、0.5 格。空中冲刺短暂停止下落，下冲竖直速度 −22 m/s |
| 蹬墙 | 按跳时从躯干向周边查询静态或运动学墙面。朝墙更高，离墙更远，保留部分切向速度 | 首次免费，后续每次 0.5 格。连续蹬墙降低起跳高度，1.25 秒后恢复，不消耗空中跳次数 |
| 滑行与滑跳 | 蹲键配合水平速度大于 8.9 m/s 或下坡。冲刺后、落地及普通滑行的低阻力期分别为 1、0.75、0.6 秒 | 免费，沿坡加速。滑跳继承水平动量。低梁阻止起身和跳跃，但阻力继续生效 |
| 攀爬与滑出 | 持续向台面移动并按住跳。到顶时保持蹲姿可滑出 | 通过 UAF 完整攀爬路径检查后移动，到顶滑出起速 13.97 m/s |

默认跑速 7.5 m/s、跳速 6.4 m/s、重力 −18 m/s² 保持中线原有跳距。空中只限制输入方向上的增速，垂直于前进方向的输入可以改变轨迹。计时由 `plan` 推进，纯速度计算及墙面探测见[运动计算](../../games/skyway/src/movement/kinetics.rs)。`game.movement` 输出动作、体力、可跳窗口、冲刺计时和空中动作消耗，`velocity` 是实际三轴速度。

参考 Deadlock 公布的[体力和首次蹬墙调整](https://forums.playdeadlock.com/threads/12-16-2025-update.93983/)及[滑跳与空中控制调整](https://forums.playdeadlock.com/threads/03-06-2026-update.114328/)。社区[冲刺](https://deadlock.wiki/Dashing)与[冲刺跳](https://deadlock.wiki/Dash_Jumping)对窗口起点有不同记载。本项目选 0.30–0.50 秒，左闭右开。[滑行](https://deadlock.wiki/Sliding)、[蹬墙](https://deadlock.wiki/Wall_Jumping)、[空中转向](https://deadlock.wiki/Air_Strafing)和[攀爬滑出](https://deadlock.wiki/Mantle_Glide)按本关卡调参。速度曲线、碰撞体和动画均由项目实现，未覆盖英雄、装备或地图交通设施。

### 动画从输入到画面

玩家沿用 [UAF](engine-uaf.md) 的默认动画图。Mover 控制位置、地面支撑和跳跃速度，UAF 读取这些信号，选择待机、走路或跑步。运动片段原地播放，`wanted_play_rate` 设为 0.45–1.65，以单循环的实际步幅调节速率。超过速率区间会限幅。跳跃轨道以垂直速度采样起跳、顶点和下落，接地后按时间缓冲。跳跃轨道只调整骨骼姿态，胶囊位置由 Mover 决定。

[角色装配](../../games/skyway/src/runner.rs)绑定 `afterlight/dispatch.glb` 与项目自己的 [动作库](../../assets/skyway/runner/bank.json)。[离线生成脚本](../../games/skyway/bake_motion.py)用与模型一致的 0.292 m 大腿和小腿求解脚踝轨迹。跳跃的第 0、11、22 帧对应离地、顶点和着地，最后 7 帧用于缓冲。脚部特征、髋部位移及关节旋转都使用角色局部坐标。调整跑速、腿长或飞行相位时按[重建步骤](../game-projects.md#角色动作与重建)同步生成资源，复测脚底与接触点。

冲刺和滑行为姿态轨道。攀爬的 `mantle.bin` 同时带根轨迹，`character-profile.json` 提供阶段标记与接触权重。UAF 按目标台面变形轨迹，Mover 逐步扫掠，只有通过的位移才写入世界。角色创建前检查四个片段、攀爬根配置、跳跃窗口和骨架。

[玩家动画模块](../../games/skyway/src/runner.rs)在初始化时设定步速缩放范围，在 `PostPhysics` 从最终调色板计算手脚位置。`game.animation.published_frame` 与 `module_ticks` 分别标识最近一次完成的帧和累计发布次数。正常跑步每帧发布一次，暂停时保持。每帧诊断 `game.animation` 记录图状态、当前样本所属的基础片段和由最终蒙皮矩阵还原的手脚位置。`feet_dz_m`、`hands_dz_m` 是左侧减右侧的前向距离，`ankles_y_m` 是左右脚踝相对模型原点的高度，单位均为米。空中基础片段仍可前进，判断收腿要同时查状态和蒙皮后的脚踝。角色诊断只在项目侧读取数据。

## 修改与扩展

- 改关卡先保证可见尺寸与物理形状一致。`DECK` 名称只用于本项目重建组件，不要求引擎认识平台。变更间距后重算两程跳距并调整[输入录像](../../games/skyway/route-input.json)。
- 角色用项目资源里的 glTF、骨架和动作库。更换角色时一起检查关节名、蒙皮姿态、胶囊和脚底高度。
- 新行为在 `register` 里设置阶段及必要顺序。`inspect` 只负责导出可选诊断，不能写游戏状态。`active_parts` 从玩家的 [`AgentParts` 反向关系](../../crates/engine-sim/src/simulation.rs)中统计已激活且与根同区的部件。调整按键要同步初学者提示和回放。

## 验证与排障

```powershell
cargo test --locked -p game-skyway --lib
pwsh -NoProfile -File scripts/check.ps1 -Suite Game
```

[发布检查](../../games/skyway/check-export.ps1)只向本轮新建的外部临时包注入文件损坏。恢复后核对每轮的 EXE 与清单哈希。[启动器](../../games/skyway/player-process.ps1)从游戏目录启动，单次进程超时五分钟。按阶段查看 `game/` 内各目录的 `summary.json` 及运行日志。

[移动回归](../../games/skyway/src/movement/tests.rs)覆盖 30、60、144、240 Hz 一致性、回滚、时机边界、次数与体力、低顶阻力和双击失效。[组合动作录像](../../games/skyway/traversal-input.json)由 `-Traversal` 选择，[断言](../../games/skyway/check-traversal.ps1)检查位移、胶囊、关节和相机。抓图时还检查冲刺跳蓝条及低梁下的遮挡。

[CPU 回归](../../games/skyway/src/tests.rs)覆盖烘焙后往返、故意漏跳、真实支撑、高频边界折返、冷区重开，以及 120 Hz 下半推摇杆每周期的位移。暂停时分别从去程跨区返回起点和从返程回到第六号平台，里程应为 0 m 和 120 m。暂停帧与历史重置帧从 `AgentPart` 正向关系核对部件数，逐件检查渲染快照中的位姿、蒙皮和历史有效性，再核对 HUD 数字字形。

[窗口验收](../../games/skyway/verify.ps1)检查平台代次、缺口、相机、HLOD、预算、动画状态、手脚交替和退出。加 `-Capture` 还检查连续帧里的双腿轮廓和腾空收腿。丢碰撞时先对齐区块驻留、平台激活位和查询支撑，再检查 Mover 步数。`visual_mask` 按当前可见静态页的原始来源与平台中心计算。CPU 测试单独从实际快照反查，区分渲染选页与碰撞实体。命令和实测见[游戏验收](../game-validation.md)。
