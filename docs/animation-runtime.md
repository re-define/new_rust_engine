# 从 NPC 行为到最终蒙皮矩阵

[动作图编写与节点](uaf.md) · [物理与查询](physics.md) · [内存布局](memory-layout.md) · [ECS 评审](ecs-review.md)

跟踪一个角色时，建议在同一个 `EntityId` 上对齐四条记录，分别是 Mover 的位置与事件、`GraphPlayer` 的状态、`last_evaluation.revision` 和快照的两段骨骼矩阵。它们在不同的时机改变。跑步状态可以连着多帧保持不变，姿态图可以跳过一帧，屏幕上的角色依然可以移动。

## 安装和活动集合

[安装入口](../crates/engine-runtime/src/simulation.rs)把 `NpcAgent` 拆成 `AgentActivity`、`MoverComponent`、`UafInstance`、`AgentController`、`AgentPolicy` 和刚体创建参数，按一个 Bundle 加入已有实体。安装检查角色、Mover、UAF 三者 ID 一致，拒绝重复安装。根带可移动、运动学、Mover 和物理能力标签，起始清除动态体与物理活动位。场景可以直接安装，也可以用 `enqueue` 延迟到命令提交。

`AgentActivity` 组件保存角色的列表槽位、激活与恢复标记、支撑格和地面实体。同名系统通过 [AgentSets](../crates/engine-runtime/src/simulation/agents.rs) 维护活动槽位、按 XZ 格索引的休眠集合、背景集合和未初始化调色板集合。运行时另有一张紧凑句柄表 `agent_ids`。槽位只在当前列表内有效，跨帧引用用完整 ID。正常更新从活动者、发生变化的组件和可能跨过范围边界的休眠者中选择候选。重建索引时要重新核对成员关系。

四域分别按上次的活动位和本次水平距离选择，详见[各场景阈值](streaming.md#p2四个模拟域)。`AgentActivity` 在 `StreamingCommit` 之后、`PreSimulation` 之前执行。`resumed` 只重置刚刚恢复的移动状态，`pose_resumed` 只重置恢复动画的节拍。激活任一域的角色都会进入候选表，是否移动、发起动作图或同步刚体仍需分别判断。
| 运行状态 | 做哪些工作 | 从哪里验证 |
| --- | --- | --- |
| Mover 开且查询就绪 | 按计划步进。AI 开或有玩家输入时才调用控制器生成新意图，物理位单独控制运动学目标 | 对照 `Agent sets` 的 mover、ai、physics 和实际控制器作业数 |
| 仅动画仍开，或 Mover 在等支撑 | 固定角色根，按现有状态继续更新姿态。没有动画位的角色通常沿用旧调色板 | animation、`SceneQueries.source_frame`、`query_ready` 和待处理格 |
| AI 开而 Mover 关 | 有游戏时间就调用 `behavior.background`，允许更新内部决策，不能移动或提交物理动作 | `AgentSets::tick_background` 中的 `thinking` 集合 |
| 各域均关且在后台半径内 | 每累计至少 0.25 s 调一次 `behavior.background`，传入累计时间 | background 是外圈成员数，background ticks 是外圈实际回调数 |
| 更远或禁用 | 停止常规行为与姿态作业，已有调色板仍可显示 | dormant 与当前蒙皮切片 |
| 尚无调色板 | 即使非活动也可加入一次冷启动求值，普通角色默认尝试 idle，模拟图在首个真实步求得姿态 | cold 与 active 可能重叠。骨架未就绪时还会再尝试 |

`reduced` 是请求了非零姿态间隔的角色数。发生受击、落地或切换片段后，它仍可能在当帧求值。`checked` 是活动集合检查的候选数，不能用来推断动作图执行次数。

## 从场景意图到姿态作业

1. [移动系统](../crates/engine-runtime/src/runtime/movement.rs)从活动列表和冷启动列表选择角色，批量借出互不重叠的 Mover 与控制器。行为产生方向、跳跃、翻越、冲刺、可选片段和速度等输入。作业数至少 64、可用槽位超过 1 且所有活动行为都声明 `parallel_safe()` 才把这批控制器分给多个线程。分块下限为 16。任一活动行为要求串行时整批走本线程。
2. [Mover 固定步](../crates/engine-mover/src/mover.rs) 缓存按键边沿，零步帧保留到下个真实步，多步帧只消费一次。外部显式位移可在本批均分。翻越另按片段真实曲线逐步求差，预检和执行均走胶囊扫掠。作业释放借用后按选择顺序提交根变换。
3. `PhysicsAnimFeedback` 带接地、跳数、速度、着地边沿、滑铲相位和冲刺标记。翻越携带选中片段、相位、已接受的根位移和显示根局部空间中的四个目标。冲击峰值与末步状态来自上一次完成的求解。胶囊使用 Mover 朝向，网格朝向额外乘 `mesh_root_rot`。
4. [动画系统](../crates/engine-runtime/src/runtime/animation.rs)按骨架 ID 找专属动作集，找不到时尝试共享动作库。骨架修订失效时重建映射，若增量修订历史丢失则清空绑定缓存。动作库引用换掉也会重新建立 `SkeletonBankBinding`。缺少绑定时不会为该实体产生求值作业。
5. 场景提供的片段覆盖按水平速度选择的默认风格。非 idle 播放倍率为 `speed / max(natural, 0.4)`，限制到 0.70～1.65。配置 `pose-search.json` 且未指定片段时，匹配器在启用的动作库中选样。常规角色的片段范围改变会重置姿态节拍。多骨架时按骨架引用分组。作业内部携带目标实例，发布时仍按实体索引匹配。

## 三种时钟

| 时钟 | 推进条件 | 跳过一次的结果 |
| --- | --- | --- |
| Mover | [引擎时钟](engine-time.md)给本帧分配了 60 Hz 模拟步，且控制器已就绪 | 保留输入边沿并继续显示插值 |
| 默认人群的动作状态 | 角色有 `PoseJob` 就执行 `TraitStack::update` | 没有作业的休眠角色不会在后台自动推进整张图 |
| 默认人群的姿态图 | `PoseCadence` 到期或强制刷新 | 保留采样姿态，按节拍决定关节插值，仍执行 FK 和矩阵生成 |

### 让动画跟随模拟步

对需要逐步保存节点状态的角色，调用 `UafInstance::enable_simulation`。此后每个真实移动步都执行一次图更新和求值。若采用 `FollowMover`，更新读取本次碰撞结果。若允许根运动接管，图先提出位移，Mover 碰撞后再提交姿态。每次显示只插值上一次和这一次的姿态。两条路径可在同一批角色中共存。见[运行逻辑和回放边界](animation-physics-sync.md#一帧里有多步动画怎样保持一致)。

性能统计按实际执行点计数。`EngineRuntime::evaluated_poses` 包含本帧移动阶段完成的求值次数，以及 [显示作业](../crates/engine-uaf/src/traits/presentation.rs) 中新增的常规图求值次数。固定步角色只移动、未蒙皮时也要计入，重复显示同一份模拟结果不再加一。30 Hz 显示时单个固定步角色每帧通常贡献两次，120 Hz 下不同显示帧可能为一次或零次。用 `actor.simulation().unwrap().steps_this_frame()` 查个体。固定步角色不受显示降频约束，不会进入 `reduced`。

### 普通角色如何降低采样频率

基础重要性为 `屏幕高度 / tan(垂直视场角 / 2) / max(相机到脚底距离, 0.1)`。大于 48 时每帧求值，超过 20 且不超过 48 时目标 30 Hz，其余目标 15 Hz。正的有限 `max_pose_hz` 会限制非关键角色的最高频率。选中、有扭曲目标、未接地、滑铲、冲刺或冲量大于 2 时走关键路径。这里的 2 是运行时的调度阈值，受击层另外读取动作图的 `hit_threshold`。

[节拍实现](../crates/engine-uaf/src/traits/presentation.rs)累计实际 `dt`。间隔改变、恢复、动作状态或图变化、过渡尚未结束、受击层生效、落地、骨骼数不匹配都会触发刷新。重置后按实体索引错开下一次截止时间，避免大群角色同帧集中采样。正常降频时播放时钟逐作业推进，累计时间用于两次采样间的速度估计，髋部位置和关节旋转在 FK 前插值。间隔小于等于帧间隔时每帧都会求值。

例如以 60 Hz 推进、某角色稳定在 15 Hz 且没有事件时，每四帧约执行一次姿态图。四帧仍都可能创建作业、检查状态、计算 FK、写调色板、复制矩阵。第二帧若发生着地，立即用已积累的时间求值，不等到第四帧。

![稳定的四帧采样间隔里，求值两次之间仍有三次插值和四次 FK](figures/pose-cadence.svg)

把图里的 A、B、C 看成三份已经算出的关节旋转。这里选择一个已预热、没有过渡的角色。第 0 帧采出 B 时，插值起点还是 A。接下来三帧的权重是 0.25、0.5、0.75。第 4 帧采出 C，前后两份姿态变成 B 和 C，权重从零重新开始。这种方法保留采样间的连续性，也会让稳定降频的显示晚约一个采样间隔。图里画的是局部关节旋转，根移动还有独立的显示插值。

现在在第 2 帧插入一次落地。`GraphPlayer` 会先切到 `Land`，`PoseCadence::tick` 得到强制刷新，交给 VM 的是从上次求值至今累积的约 33.3 ms。此时节拍插值的 alpha 为 1，图内从旧动作到落地动作的过渡权重仍可为零。**节拍插值**连接两次求值，**状态过渡**决定这次求值里两种动作各占多少。调试时要同时看两者。

## 状态图、姿态图和执行器

[GraphPlayer](../crates/engine-uaf/src/graph.rs)按资产的优先级列表选择首个满足条件的状态。翻越或攀上看动作类型和相位，滑铲和冲刺看 Mover 状态，落地看接地边沿和停留时间，二段跳看跳跃次数与竖向速度，空中下降进入 Fall，地面移动用水平速度阈值。状态改变时可冻结旧姿态用于过渡。受击使用越过门限的边沿触发，能和移动状态同时存在。

[编译器](../crates/engine-uaf/src/program/compiler.rs)绑定节点、片段、遮罩和扩展，校验边与共享脚锁。[Update](../crates/engine-uaf/src/program/update.rs) 先按有效权重确定活跃节点，再更新匹配、扭曲、同步相位、通知和惯性化。被动作完全覆盖的走跑只推进游标，避免在看不到的分支做检索。[Evaluate](../crates/engine-uaf/src/program/vm.rs) 在采样到期时生成姿态任务，共享子图只算一次。工作线程复用全局矩阵、插值姿态和 VM 临时空间，分块下限 4 个作业。详见[节点速查](uaf.md#节点速查)和[检索评分](modules/engine-uaf.md#检索候选和续播)。

每个有作业的角色在显示 FK 或 IK 后记录[姿态历史](uaf.md#姿态历史如何进入检索)。默认图依据触地边沿发出脚步通知。序列图可配置同步标记、瞬时事件和持续窗口。World 在 `EvaluateAnimation` 归并 `AnimationEvents`，模拟步的通知先按步号累积，同一步内按子帧时间排列。即使不生成显示作业，也会收集运行中的模拟图的通知。游戏系统可在这一步后读取事件。完全休眠的角色保持冻结。

翻越和攀上由 [Mover](mover.md) 在固定步内读取片段根轨迹，扭曲、扫掠后把接受的平移和偏航传给 `PhysicsAnimFeedback.traversal_root`。Update 把这份结果写入 `last_root_motion`，不能再次叠加进世界根。其他动作可通过 `MoverInputCmd.warped_root_motion` 提交外部增量，同样需要通过胶囊检测。

### 按实际资产推演一次落地

打开[移动规则与默认姿态图](../crates/engine-uaf/src/graph.rs)。前者决定状态优先级和持续时间，后者描述求一套姿态需要的运算。以下跳跃示例使用[测试动作库](../crates/engine-uaf/tests/support/motion.rs)。假设过渡两端的髋部差不超过 0.36 m，因此使用最短 90 ms。位移更大时按[髋部速度预算](uaf.md#播放规则和运动边界)延长过渡。读 `GraphPlayer::advance` 和 `traversal_sample` 时逐行对照。

| 时刻 | 输入 | 选择和采样 |
| --- | --- | --- |
| 起跳后 | 离地、跳数 1、竖向速度 +2.8 m/s，起跳速度设为 5.6 | `Jump`。上升段进度为 `1 − 2.8 / 5.6 = 0.5` |
| 最高点 | 竖向速度 0 | 上升段走到末端。片段顶点取起跳帧与落地帧的中点 |
| 开始下降 | 竖向速度 −1.4 m/s | `Fall`。下降段进度为 `1.4 / 5.6 = 0.25` |
| 刚着地 | 水平速度 3 m/s，`grounded` 和 `landed` 同时为真 | `Land` 排在 `Run` 前，状态计时归零，保存旧姿态 |
| 着地后 45 ms | 仍接地，`landed` 已清除 | 过渡总长 90 ms。`u=0.5`，新姿态权重 `u²(3−2u)=0.5` |
| 着地后 120 ms | 仍接地，保持 3 m/s | 状态过渡完成，落地片段尾段播到一半 |
| 着地后达到 240 ms | 保持接地，没有新落地事件 | 落地保持条件失效，3 m/s 超过 1.95 的跑步阈值，切入 `Run` |

表中时间用于手算，实际转换发生在第一次满足条件的更新。普通跳跃用竖直速度选择进度。翻越和攀上按 `TraversalPose.clip_id` 与 `phase` 采样，翻越着地接同一片段的尾段，攀上则在平台上恢复地面移动。

**把图变成任务**。例如落地过渡到一半时，动作图从 `output` 往回找输入。`transition` 两路都要，先取冻结的 `previous`，压栈，再求 `target`。`traversal` 能直接采到落地片段，于是省去它下方走跑分支的采样。最后取出旧姿态完成混合。若命中权重大于零，再追加受击。`EvaluationVm::evaluate` 的前置动作匹配与扭曲更新仍可执行，分支省去的主要是姿态任务。

受击阈值默认 2 N·s。`impact_impulse` 取一批中各物理步外来冲量之和的最大值。`impact_end` 给出最后一步的值，零步提交保持上次边沿。见[逐步归并实验](animation-physics-sync.md#实验持续接触会不会重复触发受击)。

例如首次达到 8 N·s 时目标权重为 1。默认反应持续 0.28 s，前 0.056 s 平滑进入，随后 0.224 s 平滑恢复，两段都用 `t²(3−2t)`。再次命中从当前权重开始。胸部后仰和接地时的屈膝共享这一权重。即使下一渲染帧没有物理步，姿态也会按游戏时间继续恢复。降频角色在权重归零时还会求一次中立姿态。

根运动和扭曲使用 Mover 的 `world_rot`。髋部高度修正使用含骨架安装旋转的 `mesh_to_world`，先把世界上方向变换到模型空间，再沿该方向叠加地面高度差和最多 0.18 m 的下蹲。Courier 骨架的局部 Z 轴向上，直接减局部 Y 会让角色向前跳。

### 脚底为什么还可能滑

[FootIkTrait](../crates/engine-uaf/src/traits/modifiers.rs)在接地时读取一份 `ground_height_offset`，按触地标记分别维护两侧的锁定权重。记录的锚点取角色世界位置，漂移量会被限幅，再折算为腿长修正。求解器用余弦定理计算屈膝差值，限制角度并让大腿反向补偿一部分。失去接地时会清掉锁定状态。

把角色放在一道台阶的边线上，左脚踩高处，右脚在低处。如果两个脚踝都跟着同一个高度变化，先检查输入。普通走跑提供的是根附近的支撑探测，缺少逐脚的世界命中点和平台局部锚点。单独增大膝盖弯曲上限不能重建缺失的脚底信息。可以先记录左右脚世界轨迹、`planted` 和平台速度，确定误差来自地面估计、步态相位还是根速度。

### 哪些骨骼变换进入调色板

在 [evaluate_pose_jobs](../crates/engine-uaf/src/traits/presentation.rs) 里选一个肘关节，按以下次序核对。

1. `joint_to_bank_bone` 把网格骨骼序号转成动作库序号。没有映射就用绑定局部变换，因此某根骨始终不动时先查映射。
2. 使用绑定时的缩放、平移和当前局部旋转。髋关节额外叠加限幅后的位移。用髋部起伏替代角色世界移动会造成根错位。
3. 用父骨的模型矩阵左乘局部矩阵，结果写进线程临时数组。代码只接受排在子骨之前的父索引。父序号错误时应检查导入顺序。
4. 翻越期间先在模型空间求解[全身 IK](../crates/engine-uaf/src/full_body_ik.rs)，再统一乘一次逆绑定矩阵得到蒙皮矩阵。普通走跑直接乘逆绑定。手腕挂点使用关节的模型变换，直接拿蒙皮矩阵的平移会漏掉绑定偏移。用[弯肘算例](animation-basics.md#第三课骨骼怎样带动皮肤)可以验证。

## 物理混合、挂点和历史

`PhysicsAnimFeedback` 混合了两个时间点的信号。角色本批的落地边沿可以立刻切换动作，刚体接触却来自上次已交付的输出。见[动画和物理同步](animation-physics-sync.md#哪些输入属于本帧)及[状态切换与姿态显示的时间差](animation-physics-sync.md#为什么状态已切换画面还没跟上)。

```mermaid
flowchart LR
    A[上次显示姿态] --> H[上一帧切片]
    B[局部采样与插值] --> C[逐骨骼 FK]
    C --> D[按接触窗口进行全身 IK，再乘逆绑定]
    D --> E[PhysicalPose]
    F[上轮刚体姿态] --> E
    E --> G[当前切片]
    E --> I[下轮运动学目标与关节驱动]
    G --> J[骨骼挂点和渲染快照]
    H --> J
```

- 覆盖常驻调色板前，若骨骼数量匹配，优先复制上次物理混合后的显示矩阵，否则复制 UAF 调色板。风动植物的当前和上次实际风姿态放在角色数据前。风强变化也要保留上一帧。
- [PhysicalPose::apply](../crates/engine-runtime/src/physical.rs) 由蒙皮矩阵恢复模型空间骨骼姿态。运动学骨骼输出目标，动态骨骼按驱动参数混合。连接骨骼保留当前父级下的枢轴并混合旋转，锁定的手脚按权重抑制物理覆盖。最终显示姿态再乘逆绑定写入快照。
- `publish_poses` 遍历整个 `agent_ids`，有调色板就写当前切片。没有本帧输入的角色让前后切片指向同一段。`SkinComponent.pose_source` 支持多件网格共享同一姿态，挂点优先读取该来源，植物另有风动路径。
- 传送时移动系统对角色及子件调用 `invalidate_motion`。常规状态切换仍要保留此前显示的姿态。若换骨架后骨数相同，还要检查[快照身份与历史](world-ecs.md#快照边界)，单凭长度无法验证骨骼语义一致。

## 用实测判断下一步

用 `--npcs 1150` 跟踪全城角色，区分配置数量、活动域、图求值和 GPU 可见数量。性能分析同时记录作业数、VM 执行数、FK 骨骼数、发布及上传矩阵字节，缺少实测的列不要按角色数线性外推。见 [Afterlight 实测](afterlight.md)。

```powershell
cargo test --locked -p engine-uaf -p engine-mover -p engine-runtime
cargo test --release --locked -p citadel-studio afterlight_delivery_motion -- --ignored --test-threads=1
```

修改节拍检查 `cadence_preserves_elapsed_time_and_interrupts_without_lag`，调整混合图检查 `shared_subgraph_is_sampled_once_and_blended_on_the_pose_stack`。切换行为并行方式时检查 `controller_batch_preserves_actor_order_and_honors_serial_behaviors`。
