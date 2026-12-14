# 从 NPC 行为到最终蒙皮矩阵

[动作图编写与节点](uaf.md) · [物理与查询](physics.md) · [内存布局](memory-layout.md) · [ECS 评审](ecs-review.md)

跟踪一个角色时，建议在同一个 `EntityId` 上对齐四条记录，分别是 Mover 的位置与事件、`GraphPlayer` 的状态、`last_evaluation.revision` 和快照的两段骨骼矩阵。它们在不同的时机改变。跑步状态可以连着多帧保持不变，姿态图可以跳过一帧，屏幕上的角色依然可以移动。

## 安装和活动集合

[安装入口](../crates/engine-runtime/src/simulation.rs)把 `NpcAgent` 拆成 `AgentActivity`、`MoverComponent`、`UafInstance`、`AgentController`、`AgentPolicy` 和刚体创建参数，按一个 Bundle 加入已有实体。安装检查角色、Mover、UAF 三者 ID 一致，拒绝重复安装。根带可移动、运动学、Mover 和物理能力标签，起始清除动态体与物理活动位。场景可以直接安装，也可以用 `enqueue` 延迟到命令提交。

`AgentActivity` 组件保存角色的列表槽位、激活与恢复标记、支撑格和地面实体。同名系统通过 [AgentSets](../crates/engine-runtime/src/simulation/agents.rs) 维护活动槽位、按 XZ 格索引的休眠集合、背景集合和未初始化调色板集合。运行时另有一张紧凑句柄表 `agent_ids`。槽位只在当前列表内有效，跨帧引用用完整 ID。正常更新从活动者、发生变化的组件和可能跨过范围边界的休眠者中选择候选。重建索引时要重新核对成员关系。

| 运行状态 | 做哪些工作 | 从哪里验证 |
| --- | --- | --- |
| 活动且查询可用 | 行为更新、固定步移动、动作状态更新、按需姿态求值、生成矩阵 | `Agent sets` 的 full 和 reduced 分类，结合实际控制器作业数 |
| 活动但等待支撑 | 等待可用查询和碰撞支撑。已有姿态可以保留 | `SceneQueries.source_frame`、`query_ready` 和待处理格 |
| 非活动且位于外圈 | 每累计至少 0.25 s 调一次 `behavior.background`，传入累计时间 | background 是成员数，background ticks 是本帧实际回调数 |
| 更远或禁用 | 停止常规行为与姿态作业，已有调色板仍可显示 | dormant 与当前蒙皮切片 |
| 尚无调色板 | 即使非活动也可加入一次冷启动求值，默认尝试 idle | cold 与 active 可能重叠。骨架未就绪时还会再尝试 |

`reduced` 是请求了非零姿态间隔的角色数。发生受击、落地或切换片段后，它仍可能在当帧求值。`checked` 是活动集合检查的候选数，不能用来推断动作图执行次数。

## 从场景意图到姿态作业

1. [移动系统](../crates/engine-runtime/src/runtime/movement.rs)从活动列表和冷启动列表选择角色，批量借出互不重叠的 Mover 与控制器。行为产生方向、跳跃、翻越、冲刺、可选片段和速度等输入。作业数至少 64、可用槽位超过 1 且所有活动行为都声明 `parallel_safe()` 才把这批控制器分给多个线程。分块下限为 16。任一活动行为要求串行时整批走本线程。
2. [Mover 固定步](../crates/engine-mover/src/mover.rs)缓存跳跃和翻越的按下边沿，零子步时留到下一次推进。跨多个子步时按键只消费一次，累计的显式根运动位移和偏航按步数分摊。作业结束并释放组件借用后，游戏线程按选择顺序提交根变换、子件和胶囊目标。
3. `PhysicsAnimFeedback` 的接地、起跳次数、速度、着地边沿、翻越相位来自 Mover。冲击强度取自上一轮接触，脚底偏差取支撑探测。翻越接触点和方向转换到模型空间。网格朝向还乘 `mesh_root_rot`，胶囊用 Mover 朝向及刚体偏移。
4. [动画系统](../crates/engine-runtime/src/runtime/animation.rs)按骨架 ID 找专属动作集，找不到时尝试共享动作库。骨架修订失效时重建映射，若增量修订历史丢失则清空绑定缓存。动作库引用换掉也会重新建立 `SkeletonBankBinding`。缺少绑定时不会为该实体产生求值作业。
5. 场景提供的片段覆盖按水平速度选择的默认风格。非 idle 播放倍率为 `speed / max(natural, 0.4)`，限制到 0.70～1.65。片段范围改变会重置姿态节拍。多骨架时按骨架引用分组。作业内部携带目标实例，发布时仍按实体索引匹配。

## 三种时钟

| 时钟 | 推进条件 | 跳过一次的结果 |
| --- | --- | --- |
| Mover | 各实例的 60 Hz 余量达到整步 | 保留输入边沿并继续显示插值 |
| 动作状态 | 角色有 `PoseJob` 就执行 `TraitStack::update` | 没有作业的休眠角色不会在后台自动推进整张图 |
| 姿态图 | `PoseCadence` 到期或强制刷新 | 保留采样姿态，按节拍决定关节插值，仍执行 FK 和矩阵生成 |

基础重要性为 `屏幕高度 / tan(垂直视场角 / 2) / max(相机到脚底距离, 0.1)`。大于 48 时每帧求值，超过 20 且不超过 48 时目标 30 Hz，其余目标 15 Hz。正的有限 `max_pose_hz` 会限制非关键角色的最高频率。选中、有扭曲目标、未接地、冲量大于 2、上次根运动允许忽略障碍时走关键路径。这里的 2 是运行时的调度阈值，受击层另外读取动作图的 `hit_threshold`。

[节拍实现](../crates/engine-uaf/src/traits.rs)累计实际 `dt`。间隔改变、恢复、动作状态或图变化、过渡尚未结束、受击层生效、落地、骨骼数不匹配都会触发刷新。重置后按实体索引错开下一次截止时间，避免大群角色同帧集中采样。正常降频时用累计时间求值，髋部位置和关节旋转在 FK 前插值。间隔小于等于帧间隔时每帧都会求值。

例如以 60 Hz 推进、某角色稳定在 15 Hz 且没有事件时，每四帧约执行一次姿态图。四帧仍都可能创建作业、检查状态、计算 FK、写调色板、复制矩阵。第二帧若发生着地，立即用已积累的时间求值，不等到第四帧。

## 状态图、姿态图和执行器

[GraphPlayer](../crates/engine-uaf/src/graph.rs)按资产的优先级列表选择首个满足条件的状态。翻越看相位，落地看接地边沿和停留时间，二段跳看跳跃次数与竖向速度，空中下降进入 Fall，地面移动用水平速度阈值。状态改变时可冻结旧姿态用于过渡。受击使用越过门限的边沿触发，按剩余时间平方衰减，能和移动状态同时存在。

[EvaluationGraph 与 VM](../crates/engine-uaf/src/program.rs)编译节点引用、片段、权重和时钟位置，检查环、不可达节点、脚部 IK 的共享约束等。运行时先推进动作匹配、扭曲和惯性化计时，再从根节点遍历有效分支，生成采样、混合、缓存或修正任务。共享子图在一次求值内可复用。各角色保存图状态和播放时钟，每个工作线程复用全局矩阵、插值姿态与 VM 临时空间，分块下限 4 个作业。详见[节点速查](uaf.md#节点速查)与[检索评分](modules/engine-uaf.md#检索候选和续播)。

`last_root_motion` 保存求值结果。通用运行时读取其 `ignore_obstacles` 参与节拍判断。要让位移驱动角色，控制路径还需显式把增量交给 `MoverInputCmd.warped_root_motion`。不要在动画求值结束后再次给世界根叠加位移。

## 物理混合、挂点和历史

```mermaid
flowchart LR
    A[上次显示姿态] --> H[上一帧切片]
    B[局部采样与插值] --> C[FK 与逆绑定]
    C --> D[翻越掌撑修正]
    D --> E[PhysicalPose]
    F[上轮刚体姿态] --> E
    E --> G[当前切片]
    E --> I[下轮运动学目标与关节驱动]
    G --> J[骨骼挂点和渲染快照]
    H --> J
```

- 覆盖常驻调色板前，若骨骼数量匹配，优先复制上次物理混合后的显示矩阵，否则复制 UAF 调色板。风动植物的当前和上次实际风姿态放在角色数据前。风强变化也要保留上一帧。
- [PhysicalPose::apply](../crates/engine-runtime/src/physical.rs)由蒙皮矩阵乘逆绑定矩阵的逆恢复模型空间骨骼姿态。父骨骼的显示偏移传到子骨骼。运动学骨骼输出目标，动态骨骼用刚体位姿按权重混合，当前显示姿态乘逆绑定矩阵写回帧切片。UAF 的源姿态和角色根保留各自的控制权。
- `publish_poses` 遍历整个 `agent_ids`，有调色板就写当前切片。没有本帧输入的角色让前后切片指向同一段。`SkinComponent.pose_source` 支持多件网格共享同一姿态，挂点优先读取该来源，植物另有风动路径。
- 传送时移动系统对角色及子件调用 `invalidate_motion`。常规状态切换仍要保留此前显示的姿态。若换骨架后骨数相同，还要检查[快照身份与历史](world-ecs.md#快照边界)，单凭长度无法验证骨骼语义一致。

## 用实测判断下一步

在本次 [Greenreach 测量](ecs-review.md)中，384 个角色平均每帧求值 118.3 次。性能分析应同时记录作业数、VM 执行数、FK 骨骼数、发布及上传矩阵字节。当前后两项没有完整分项计时。若降低采样频率后时间降不下来，可先分别计时 `evaluate_pose_jobs` 和 `publish_poses`，然后再决定是否缓存休眠调色板。

```powershell
cargo test --locked -p engine-uaf -p engine-mover -p engine-runtime
cargo test --locked -p citadel-studio greenreach_dense_forest_and_crowd -- --ignored --test-threads=1
```

修改节拍检查 `cadence_preserves_elapsed_time_and_interrupts_without_lag`，调整混合图检查 `shared_subgraph_is_sampled_once_and_blended_on_the_pose_stack`。切换行为并行方式时检查 `controller_batch_preserves_actor_order_and_honors_serial_behaviors`。
