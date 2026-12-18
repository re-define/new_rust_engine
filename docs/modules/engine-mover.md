# engine-mover · 从移动意图到碰撞允许的脚底轨迹

[模块索引](../modules.md) · [包清单](../../crates/engine-mover/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [角色移动专题](../mover.md) · [翻越专题](../traversal.md)

沿着护栏斜跑时，NPC 想向前，动画里的脚在迈步，角色却只能沿栏杆移动。到底该把哪一个位置交给世界？这里以胶囊实际走完的路径为准。行为提供意图，动作库提供候选根轨迹，物理世界回答哪里能通过，Mover 决定本步落在哪里。

从 [运行时接收控制器输出](../../crates/engine-runtime/src/runtime.rs) 读到 [MoverComponent](../../crates/engine-mover/src/mover.rs)。每个角色拥有一份同步状态、模式参数、分层移动和跨帧输入。`state.position` 表示脚底的世界坐标。做形状查询时用 [body_offset](../../crates/engine-mover/src/mover.rs) 换成胶囊中心，忽略自身实体。若把中心写回脚底，下一次查询便会再抬高一次角色。

## 一次按键可以跨过几帧

渲染每帧采样输入，模拟只在 [统一时钟](engine-core.md) 给出完整固定步时推进。[simulate_with_graph](../../crates/engine-mover/src/mover.rs) 处理持续意图、按键边沿、外部位移和固定步动作请求。

- 移动方向、注视方向和奔跑状态描述持续意图，当前计划里的各步都能读取。
- 跳跃、翻越和滑铲在按下沿置位。如果这一帧没有固定步，松手也不会抹去待处理的按键。有步时第一步取走它，后续追赶步不会重复起跳。每个键只有一个待处理位，同一个无步窗口里的多次短按会合并。
- 外部给出的根位移和转角先累加，再均分给本次计划的各步。主动翻越另有按动作相位连续采样的路径。
- `MoverInputCmd.animation` 记录最后一条播放或停止请求。没有固定步时保留请求，下一步再消费。同一个动作、序号和镜像组合重复到达不会重新起播。

每步记录前一姿态，选取对应子步的查询视图并调用 [integrate](../../crates/engine-mover/src/mover.rs)。帧结束时，调用者能同时得到最后的同步状态、这一帧积累的事件和预测轨迹。停在同一模拟步的两帧可以拥有不同的显示位置。

## 先算出想走的位移

[MovementMode](../../crates/engine-mover/src/modes.rs#L15) 将生成速度和判断退出条件分开，后者需要等碰撞和支撑查询完成。注意下面几种交接。

1. 行走让水平速度接近目标。跳跃先更新向上速度并切入空中模式。空中不推摇杆时保留水平动量，转向时限制单步加速度，竖直方向受重力影响。
2. 从平台边缘直接走出去也会占用地面那次跳跃。空中再次按下时，剩余次数决定能否重设向上速度。落地才重新计数，按住按键不会用完二段跳。
3. [滑铲进入和起身](../../crates/engine-mover/src/traversal.rs#L96) 会改变有效胶囊高度。时间到了、尝试跳跃或离地时，若查询显示头顶仍有障碍，角色会先维持低姿态。
4. 在基础模式之后依序混合 [分层移动](../../crates/engine-mover/src/layered.rs)。冲刺覆盖速度，击退叠加一段衰减速度，也可按权重混合。先覆盖再叠加和反过来会有不同结果。普通移动若还收到非零外部根位移，会用它除以步长得到提议速度。执行翻越时跳过分层混合。

## 用动画图驱动固定步

例如角色做一段带根位移的侧闪，镜头只有 30 FPS，模拟每秒走 60 步。两步之间可能撞墙或离开支撑面。先对整帧动画算一个位移再均分会丢失中间的轨迹变化。现在可以在 `pose-graphs/evaluation.json` 中声明动作，让每一步都独立取样。

```json
{
  "root":"body",
  "mover_actions":{
    "sidestep":{"clip":"strafe-left_41","rate":1.0,"mix":"override"},
    "assist":{"clip":"walk_41","mix":{"blend":0.5},"drive_facing":true}
  },
  "nodes":[
    {"id":"stride","op":"motion_match"},
    {"id":"body","op":"mover","input":"stride"}
  ]
}
```

示例片段取自测试动作库，场景需要用本库的完整片段名。通过 `AgentUpdate.motion_graph` 取得当前求值图，缓存 `motion_action("sidestep")` 的句柄。提交 `MotionCommand::Play(Playback { action, serial, mirrored: false })` 开始动作，改序号重播，或发 `Stop` 解除驱动。图代次变化时重新解析。普通移动可以一直不提交动作。

1. [固定步播放器](../../crates/engine-mover/src/mover/playback.rs) 以模拟步号过滤重复和重叠计划。动作时间只按实际接纳的步数前进。暂停与零步帧不消耗动作。传送清空历史。翻越期间接触轨迹独占根运动。
2. [MotionProgram](../../crates/engine-core/src/motion/program.rs) 只读动作数据，接收预测位移、位置、朝向、速度和上一模拟步实际接受的位移。[UAF 实现](../../crates/engine-uaf/src/program/mover.rs) 通过累计根轨迹按小数帧插值取差，镜像局部横向位移，转入世界坐标。`drive_facing` 使用片段的最短航向差。固定步动作播到末样本结束。
3. 依次组合移动模式、按加入顺序排列的分层移动、外部位移、动作图提议。动作图可使用 `additive`、`override` 或 `blend`。动作库根轨迹在水平面上工作，跳跃和重力继续控制竖直速度。随后才执行碰撞扫掠与支撑修正。
4. `mover.steps()` 在本轮按步记录原始动画提议、混合提议、碰撞后结果、支撑物和动作游标。翻越还附带路径、接触点和相位。用 `display_motion(alpha)` 和脚底插值同一对步。动画图里的 `mover` 节点使用返回的帧和镜像位，无动作时走输入分支。实际根位移供动画读取，避免世界位移执行两次。

## 从单个播放器扩展到完整动画图

`MoverComponent::simulate` 接收 [MotionSources](../../crates/engine-mover/src/mover/simulation.rs)。共享的 `traversal` 提供翻越轨道，`actions` 负责显式播放指令，`graph` 借用当前角色的可变 `StepGraph`。接口与具体动画库无关，模拟函数返回后不会保留调用方的引用。

每个被接纳的步骤有两处接入点。先处理按键、移动模式、分层位移、翻越和显式根运动，此时 `propose` 能读到本步意图、模拟前的位姿、运动预测和上一步碰撞后的真实位移。若 `can_drive` 为真，图可提交一次根位移。无效数值会被拒绝。显式动作、外部位移、分层冲量与翻越已经接管运动时，Mover 忽略图的位移，避免双重驱动。

扫掠、落地修正和模式切换完成后，`resolve` 取得该步的结果、更新后的状态和修正后的轨迹。一次显示帧内有六步时，第一步的跳跃边沿仅在第一步出现，帧汇总仍保留这次跳跃。没有新步时两个回调都不会运行，重复计划不会触发第二次求值。显示帧只在最后一对模拟结果之间插值。

[运行时适配器](../../crates/engine-runtime/src/runtime/movement/animation.rs) 把 UAF 接到这两个入口。注册角色时选择 `GraphDrive::FollowMover` 或 `GraphDrive::RootMotion { mix: MotionMix::Override, drive_facing: false }`。后者只在允许接管的地面行走步提交位移，保留 Mover 的竖直速度和地面约束。角色顶到墙时可以同时看到三个量，图仍希望前进的 `root`、应用混合后的 `proposed`、实际通过的 `accepted`。脚底位置和回放使用最后一个。

## 回放边界

`MoverComponent::checkpoint` 包含未消费的按键、分层移动计时、动作游标和上一对显示姿态。自定义 `LayeredMove` 可以实现 Clone 或提供 `SnapshotLayer`。从 `AgentView::checkpoint` 可同时捕获动画图的活跃路径、Trait 实例、播放器和姿态历史。恢复时校验实体代次和动画图布局，校验失败不会写入另一半。

这是进程内的角色快照。复演要提供相同的步计划、控制命令和碰撞查询世界。快照不含 AI 决策、流送分区、整个物理场景或网络协议。[测试](../../crates/engine-uaf/tests/traversal/fixed_step.rs) 覆盖跨帧率行程、墙体截断、重复和交叠步、镜像、重播与分层回放。

## 一段护栏与一座平台

主动请求和自动触发共用 [探测入口](../../crates/engine-mover/src/traversal.rs#L190)。自动触发要求角色在地面行走、有明确前进意图、没有同时请求跳跃，也没有正在处理的分层移动。主动请求能探得更远。两条路径都需要可查询的世界和能提供动作的对象。

1. **找正面。** 沿水平意图扫出站立胶囊，排除擦肩而过的斜面和动态物体。再从膝盖附近扫球，避免把下方能滑过的悬空横梁当成矮墙。
2. **找顶面。** 越过前沿一点查询支撑，高度相对起步脚底计算。沿前进方向逐次试探同高度可站立面，失去支撑时缩小区间定位后沿。相邻区块可能各有碰撞体，一段护栏与地板也可能共用一个复合体，单凭实体编号推不出厚度。
3. **选落点。** 宽平台让角色翻上去，`Mantle` 的终点在顶面。薄且较低的栏杆允许 `Vault`，还要在另一侧找到明显低于栏顶的落脚面。厚度介于两者之间、脚底周围支撑不足、落点为动态物体都能让探测失败。顶棚太低的宽平台会在路径检查中被拒绝，不会改判为跳过整座平台。
4. **交给动作库。** 将高度、厚度、接近速度、朝向、起终点和手脚支撑点交给 [动画图实现的 TraversalMotion](../../crates/engine-uaf/src/traversal.rs#L214)。动作库选片并扭曲根轨迹，Mover 的 [admissible](../../crates/engine-mover/src/traversal.rs#L39) 按固定步间隔采样，用相邻点间的胶囊扫掠检查整条路径，还要确认最后能对准落点。

开始动作后世界仍会变化。[持续检查支撑](../../crates/engine-mover/src/traversal.rs#L82) 核对原障碍和落点的实体与高度。支撑失效会取消动作。[每步根位移](../../crates/engine-mover/src/traversal.rs#L172) 用“当前相位的累计目标位移”减去“脚底从起点实际走过的位移”，这样上一步的小修正不会被一直带到动画末尾。

## 再把提议变成实际移动

[碰撞与滑动](../../crates/engine-mover/src/mover.rs) 从速度乘步长得到本步位移。胶囊扫掠返回的 `toi` 是这段位移中可前进的比例。先走到接触前留一点间隙，再用剩余位移点乘接触法线。指向墙内的分量被减掉，沿墙的分量再做一次扫掠，直到走完、停止或达到迭代上限。第二面墙也能挡住角色。翻越途中撞上阻挡前进的陡面还会中断路径。

[脚底支撑](../../crates/engine-mover/src/mover.rs) 只在没有明显上升、且翻越已到末尾或没有翻越时吸附。原先贴地的角色能向下寻找更远一点，便于下台阶。空中角色使用较短距离，减少提前着陆。命中带上抛冲量的表面时会立即再次离地。正常着陆记录碰撞前的向下速度，清空竖直速度和跳跃次数。翻越事件记录包含支撑修正的实际根位移。

## 交给动画和渲染的两份结果

[轨迹预测](../../crates/engine-mover/src/mover.rs) 在几个未来时刻让当前速度逐渐接近期望速度，再将水平偏移和朝向转回角色局部空间。动画可以据此挑选起步、变向或制动的片段。预测没有提前扫过未来的墙，下一步仍需查询。接触点交给动画系统做手脚约束，骨骼修正不能再把胶囊移动一次。

[display_pose](../../crates/engine-mover/src/mover.rs) 在最后两个固定步之间插值供显示，下一步从同步状态继续。[传送分支](../../crates/engine-runtime/src/runtime.rs) 重置角色后直接结束该次推进，避免在新区块尚未进入查询世界时沿旧地面继续积分。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-physics](engine-physics.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md) |
| 仅测试时使用本包 | [citadel-studio](citadel-studio.md)、[engine-uaf](engine-uaf.md) |

## 验证

先跑 [无步帧短按](../../crates/engine-mover/src/mover.rs)、[长按和落地](../../crates/engine-mover/src/mover.rs) 与 [冲刺和预测](../../crates/engine-mover/src/layered.rs)。再看 [场景移动测试](../../apps/citadel-studio/src/capture/tests/dispatch.rs#L8) 如何把控制器、碰撞和动画接起来。

```powershell
cargo test --locked -p engine-mover
cargo test --locked -p engine-uaf --test traversal fixed_step
```

以下集成测试需要 Vulkan 设备和已处理的 Afterlight 资产，常规测试会跳过它。

```powershell
cargo test --release --locked -p citadel-studio afterlight_delivery_motion -- --ignored --nocapture
```

排查“停住时抖动”时，同时比较固定步号、脚底、胶囊中心和显示姿态。脚底稳定而脚掌跳动时，继续检查 [动画采样和接触约束](engine-uaf.md)。脚底本身反复离地时，先查 [查询世界](engine-physics.md) 中的支撑形状、分区就绪和身体偏移。
