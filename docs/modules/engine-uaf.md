# `engine-uaf` — 动画图、动作选择与骨架求值

- **Crate 路径**　[`crates/engine-uaf`](../../crates/engine-uaf/Cargo.toml)
- **实现入口**　[graph.rs](../../crates/engine-uaf/src/graph.rs) · [program.rs](../../crates/engine-uaf/src/program.rs) · [motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs) · [traversal.rs](../../crates/engine-uaf/src/traversal.rs) · [warping.rs](../../crates/engine-uaf/src/warping.rs)

## 职责与边界

动画系统消费骨架、运动轨迹和动作请求，输出姿态与运动意图。它不直接调用移动器或物理后端。场景通过图和动作配置描述角色差异。

## 数据流与生命周期

[变量容器](../../crates/engine-uaf/src/module/variables.rs)在写入前核对模块、类型与有限值。外部写入还要求输入作用域，先进入待提交队列。工作值由模块直接更新，输出值在 `EndTick` 发布。

构建期解析图与骨架绑定。每个实例保留自己的播放相位、历史及过渡状态，求值时按有效分支取样并混合。休眠、唤醒和切镜都要区分可继承的相位与应重置的历史。

### 姿态历史的采样与发布

[`PoseHistory`](../../crates/engine-uaf/src/history.rs) 在图更新前按读者需求选择停用、脚部或完整历史。停用时归还采样、时间戳、挂载旋转和曲线缓冲。稳定子集复用已解析的关节映射，阶段、关节映射或容量变化时清空旧记录。固定步角色在 [Mover 接受位移后](../../crates/engine-uaf/src/program/simulation.rs) 写历史，展示插值不会重复推进。

远景角色可能省略脚踝求解。[`PoseAssembly`](../../crates/engine-uaf/src/traits/presentation.rs) 在需要脚部历史时，按 [`JointPlan`](../../crates/engine-uaf/src/motion_bank/lod.rs) 找到最近保留祖先，用该祖先的蒙皮变换和脚踝绑定姿态重建位置。这与画面上继承的变换一致，也避免读取工作线程上一个角色的临时姿态。

[`CapturePoseHistory`](../../crates/engine-uaf/src/program/vm/eval.rs) 先暂存浮点通道。正向运动学求值后，`record` 仅在采样到期时将通道与姿态写入同一槽，首次提交有效曲线时分配槽，稳定通道复用原有名称。撤销采集时丢弃对应待写值，保留已采样历史和无关手工通道。外部显式调用 `record_curves` 仍可修订最新槽。非固定步角色选择 `Published` 时，[物理融合](../../crates/engine-sim/src/sim_runtime/animation/post.rs) 仅能修订同一时间戳的槽。采样间隔内查询关节和曲线，以最近样本的实际年龄作为插值起点。脚部速度的分母为相邻两个样本的时间差。

### 图重载和打断

[动态动作层](../../crates/engine-uaf/src/program/dynamic.rs)和[注入站点](../../crates/engine-uaf/src/program/injection.rs)以实体和图代次区分同名槽。重载会关闭旧通知窗口并清除残姿。Update 后入队的动作等下一次 Update，不能改写当前求值快照。每一个栈独立限制存活层数，连续打断时冻结的过渡源也计入限额。超额层只保留短期衰减的姿态。

降频只允许在稳定、无待处理输入和时间条件的简单图上跳过完整更新。状态机、选择分支、序列和脚步仍按时消费。参数或叠加权重改变时即使活跃节点不变也会刷新一次姿态，重复写入相同值不强制唤醒。

### 自动步态与缺片

`AnimationGraph::locomotion` 根据水平速度给出目标步态。`MotionBank::locomotion_range` 再查可用片段。没有 PoseSearch 和旧式 KD 索引时，缺跑步改用步行，缺步行改用跑步，两者都缺时尝试待机。回退使用实际选中步态的参考速度。没有任何匹配片段时保持无范围约束。状态机仍报告物理状态，实际片段要查 `current_sample` 所在区间。验证动作还要核对最终姿态或蒙皮矩阵，连续变化的样本编号也可能来自待机循环。

对于无索引、只匹配到一条循环片段的角色，可在 `UafInstance.wanted_play_rate` 给出正的播放倍率区间。仿真调用 `MotionBank::loop_playback_rate`，用整周期水平位移和时长估算参考速度，按实际移动速度调节节奏。静止片段、多个片段、无效范围或未设置倍率的实例沿用默认规则。显式指定动作仍以场景给出的速度为准。

### 项目动作库

[动作库加载](../../crates/engine-uaf/src/motion_bank.rs)区分项目和独立工具。项目使用 `load_from_assets` 或带注册表的变体。库目录、导入子库和各文件以项目资产根为界，禁止绝对路径、父目录跳转和指向根外的链接。[读取器](../../crates/engine-uaf/src/motion_bank/files.rs)记录主库、子库片段、骨架映射、搜索数据、动作配置、图和轨道中实际消费的相对路径。缺省图仍可使用。工具通过 `load_from_dir` 加载的外部子库没有项目来源，无法直接导出。

### 动作库筛选

`pose-search.json` 可声明 `database_chooser`，例如 `{"rows":[{"filters":[{"kind":"speed_range","min":3,"max":5}],"databases":["run"]}],"fallback":["walk"]}`。库名必须已注册。行内的速度、方向 `angle_sector` 和标签 `gameplay_tag` 条件须同时满足。优先级 `priority` 高的行先命中，同级按声明顺序。未命中且没有 `fallback` 时搜索全部库。未启用姿态搜索的项目继续走原有片段选择。

`set_databases(Some(...))` 优先，传 `None` 恢复自动选择。换库在降频帧也能打破搜索冷却。重载后旧代次的选择失效，手动选择需重新解析库名。见[筛选器](../../crates/engine-uaf/src/motion_bank/pose_search/chooser.rs)与[跨帧回归](../../crates/engine-uaf/src/program/tests/search.rs)。

### 姿态搜索的骨骼位置

[骨骼位置通道](../../crates/engine-uaf/src/motion_bank/pose_search/features/position.rs)在建库与查询时共用源骨架前向运动学。`bank.json` 可按 `bones` 顺序提供 `bone_parents`（根为 `null`，父索引小于子索引）与 `bind_translations`（逐骨局部绑定平移，米）。旧库未指定父表时沿用语义骨链推断。

`bone_position` 取骨骼相对骨盆的位置。无骨盆时依次使用 Root 标签或唯一根节点。参考骨本身总是零。其他骨骼需要完整的平移和连通的父链，缺失时拒绝本次建库并保留当前索引。若原库曾用估算骨长，请补齐绑定数据后重新校准权重。

### 求值环境与骨架

`engine-uaf` 采用 Unreal Animation Framework（AnimNext）架构，将角色动画解耦为五大正交子系统：

1. **骨架无关抽象骨骼层**　通过 128 位语义 GUID（`LabelGuid` / `SetGuid`）、5 种位移重定向模式（`TranslationRetargetMode`）、多 LOD 扁平烘焙 `AttributeSchema`、拓扑继承 `AbstractBlendMask` 与网格旋转空间 `BoneSpace`，使同一套动作库与求值图可跨异构骨架运行。
2. **模块事件与变量发布**　[模块定义](../../crates/engine-uaf/src/module/definition.rs)维护事件顺序，跨实例依赖由 `schedule_module_waves` 分波次。`ExecuteBindings_GT` 冻结已暂存的输入，`ExecuteBindings_WT` 写入工作区，初始化事件据此运行。冻结后新写的输入留到下一轮。`EndTick` 才发布输出并递增版本。[仿真接入](engine-sim.md)说明事件相对物理和姿态发布的位置。
3. **姿态搜索与多列选择表**　动作库（`MotionBank`）以小端 4 字节块解码浮点数据、按 XYZW 四元组归一化旋转并平铺存储于单分配 `pose_rotations: Box<[Quat]>`；支持 Welford 共享方差 Z-Score 归一化、`PcaKdTreeIndex`（$K \le 8$）、`VpTreeIndex`、`ContinuingPoseBiasCurve`，以及在 `PoseSearch` 之前基于层级 `GameplayTag`、速度区间、夹角扇区与权重的泛型 `ChooserTable<T>`。
4. **Update / Evaluate 分离的求值图与虚拟机**　支持子图宏展开、层级 `StateTree` / `StateMachine`、多列 `Chooser`、`ProxyTable`、有界 `BlendStack`（默认 `MAX_BLEND_STACK_LAYERS = 4`，溢出自动折叠进指数 `DeadBlend` 残差）、运行时命名 `InjectionSite`（`op: "injection_site"`）、Leader-Follower 标记相位同步组与写时复制 `PoseValues`；`Update` 锁定相关性边快照 `Walk`，`Evaluate` 在 `WorkerPool` 的 `thread_local!` 栈式 `EvaluationVm` 中无锁并行求值。
5. **过渡混合、运动扭曲、全身 IK 与人群 LOD**　集成三次 Hermite 惯性化、指数 `DeadBlend`、`SkewWarp`、`OffsetRootBone` / `Steering` / `StrafeWarping`、双人对称对齐 `solve_two_actor_interaction_alignment`、8 次迭代躯干松弛 + 解析双骨 `FullBodyRig` + LWC `DVec3` 脚部锁定，以及黄金比例错峰节流器 `PoseCadence` 与远景祖先闭包关节裁剪 `JointPlan`（`UafActivationConfig` 默认激活 `128/144 m`、降频 `64 m`）。

### 声明式求值图规范与核心契约

> [!NOTE]
> 本节的 JSON 求值图规范由 `crates/engine-uaf/src/program/tests.rs` 及 `crates/engine-uaf/src/program/tests/` 在编译期通过 `include_str!` 直接加载并执行回归测试，保持文档示例与求值器行为一致。

#### 分层遮罩与零权重分支剪枝

`Update` 阶段自根节点向下计算相关性权重：当叠加层权重为 `0`（例如 `upper_body_overlay == false`）时，被遮蔽的子树在当帧 `Walk` 快照中被直接剪枝，仅采样 `1` 条底层姿态流；开启叠加后按 `AbstractBlendMask` 执行单位四元数混合：

```json
{
  "root": "layer",
  "nodes": [
    { "id": "stride", "op": "motion_match" },
    { "id": "ground", "op": "foot_ik", "input": "stride" },
    { "id": "arms", "op": "sequence", "clip": "walk_41", "rate": 1.0 },
    { "id": "layer", "op": "blend", "a": "ground", "b": "arms", "weight": "overlay", "mask": "upper_body" }
  ]
}
```

#### 标记相位同步组、`blend_stack` 与 `post_ik` 历史采样

处于同一同步组（如 `"group": "stride"`）的多个序列由最高优先级/最高权重的 Leader 驱动，Follower 按公共标记区间比例对齐步态相位并精确触发瞬时/区间 `notifies`：

```json
{
  "root": "mix",
  "history": "post_ik",
  "masks": {"neck": {"default": 0.0, "hip": 0.0, "bones": {"Neck_07": 0.6}}},
  "nodes": [
    {"id":"walk","op":"sequence","clip":"walk_41","timeline":{
      "group":"stride","priority":1,
      "markers":[{"name":"L","phase":0.0},{"name":"R","phase":0.5}],
      "notifies":[{"name":"left","phase":0.0},{"name":"support","phase":0.5,"end":0.8}]
    }},
    {"id":"run","op":"sequence","clip":"run_41","timeline":{
      "group":"stride",
      "markers":[{"name":"L","phase":0.0},{"name":"R","phase":0.4}]
    }},
    {"id":"neutral","op":"reference"},
    {"id":"mix","op":"blend_stack","base":"walk","layers":[
      {"input":"run","weight":0.35},
      {"input":"neutral","weight":0.5,"mask":"neck"}
    ]}
  ]
}
```

#### 场景自定义状态机

层级状态机支持父子状态继承（如 `patrol` 隶属 `normal`）、事件/参数/计时/物理信号组合逻辑门（`all` / `any`）以及平滑过渡期后台运动追踪：

```json
{
  "root":"behaviour",
  "parameters":{"armed":false},
  "nodes":[
    {"id":"locomotion","op":"motion_match"},
    {"id":"look","op":"sequence","clip":"walk_41"},
    {"id":"behaviour","op":"state_machine","entry":"normal",
     "states":[
       {"name":"normal","initial":"patrol"},
       {"name":"patrol","parent":"normal","input":"locomotion"},
       {"name":"alert","input":"look"}
     ],
     "transitions":[
       {"from":"normal","to":"alert","blend_s":0.12,
        "when":{"all":[{"event":"noise"},{"parameter":{"name":"armed","value":true}}]}},
       {"from":"alert","to":"normal","blend_s":0.18,
        "when":{"any":[{"after":0.8},{"signal":"airborne"}]}}
     ]}
  ]
}
```

#### 可复用子图、动作槽与 Chooser

`subgraphs` 在编译期以 `instance::node` 命名空间宏展开：多次实例化同一子图可共享同一个上游输入节点（通过编译期静态分配的 DAG 缓存槽求值一次），同时每个子图实例拥有各自独立的时间轴游标与动作槽路由：

```json
{
  "root":"hands",
  "parameters":{"strength":1.0},
  "subgraphs":{"hold":{"root":"layer","nodes":[
    {"id":"body","op":"graph_input","name":"base"},
    {"id":"arms","op":"sequence","clip":"walk_41","timeline":{
      "group":"action","notifies":[{"name":"grip","phase":0.0,"end":0.75}]}},
    {"id":"layer","op":"blend","a":"body","b":"arms","mask":"upper_body",
     "weight":{"parameter":"strength"}}
  ]}},
  "nodes":[
    {"id":"move","op":"motion_match"},
    {"id":"left","op":"subgraph","graph":"hold","inputs":{"base":"move"}},
    {"id":"right","op":"subgraph","graph":"hold","inputs":{"base":"move"}},
    {"id":"hands","op":"slot","fallback":"move","options":{"L":"left","R":"right"}}
  ]
}
```

独立选择表和 JSON `chooser` 都通过 `in_angle_sector` 将运动角归一化到 `(-180°, 180°]` 再判断扇区。边界包含在扇区内，`[135°, -135°]` 可覆盖正后方。`ChooserTable::evaluate_first` 在最高优先级的匹配行中选取最早声明的一行，可跳过后续不可能胜出的行。`evaluate_ranked` 则按优先级、权重依次降序排列，两者都相同时保留声明顺序。

#### 执行计划与缓存寿命

[编译器](../../crates/engine-uaf/src/program/compiler.rs)先验证整张图的引用、可达性和环路，再折叠零权重层和被全权重非加法全身层遮蔽的输入。保留节点 ID 用于诊断，按有效边统计共享节点。被淘汰的分支不推进片段时钟，也不产生通知。

[执行模板](../../crates/engine-uaf/src/program/vm/template.rs)归图代次所有。默认路径共享权重、相关节点和指令。只改变混合比例且各层启用与覆盖关系不变时，角色只更新自己的权重及贡献，不重建指令。层启停、全身覆盖切换、攀越或 Mover 覆盖会按需恢复实时遍历。可达的状态分支、装饰器、历史节点和自定义算子保留实时更新。两条路径共用[指令生成与绑定](../../crates/engine-uaf/src/program/vm/lower.rs)，采样游标和修正量按帧绑定。

[工作线程姿态池](../../crates/engine-uaf/src/program/vm/pool.rs)从两端提供连续操作数栈和缓存。模板从最后一次读取反向分配物理槽，生存期不重叠的结果可以复用，反向需求在对应写入处结清。换图释放旧通道布局。每 256 次求值检查一次近期峰值，回收超出余量的槽、旋转缓冲和闲置子虚拟机。稀疏姿态按两个端点各自冻结的任务补算。

#### 固定步动作与展示采样

`MotionBank` 实现 `engine_core::motion::MotionProgram`，`AnimationGraph` 实现同一模块的 `TraversalMotion`。Mover 持有播放游标，按固定步请求根运动提案，并将采纳后的游标交给展示层。编译动作时，`Actions::compile` 把片段名解析为帧区间，播放器只保留区间、播放速率、混合策略和朝向控制。`MotionProgram::step` 与 `EvaluationGraph::motion_pose` 共用 `player_at` 校验图标识、动作索引和帧游标，最后一帧仍可采样。固定步只计算根位移和可选的偏航变化，无需提前求出整套骨骼姿态。

固定步图的 [PoseWorker](../../crates/engine-uaf/src/traits/presentation.rs) 仅展示已提交端点。移动器休眠而动画仍在激活范围时使用最新端点，恢复活动后按固定步时钟插值。展示阶段不重复更新足锁、写入姿态历史、发通知或计入新的图求值。

#### 骨骼 LOD 与按需执行

[片段、动作库采样与统一权重的局部空间全身混合](../../crates/engine-uaf/src/rotations.rs)共用插值内核。SSE2 下按需求每四关节并行计算最短弧球面插值，含镜像来源和稀疏下标。尾部与其他后端走单关节 `glam::Quat::slerp`。升级 glam 时复核后端公式和逐位对照，不变更资产或姿态布局。

1. [绑定](../../crates/engine-uaf/src/motion_bank/lod.rs)分别对网格骨架和动作库补齐父链。动作库按原下标保留求值通道，含姿态搜索的关节、位置参考链和镜像来源。[宿主](engine-sim.md)按姿态来源实体收集权重，`required_joint_mask` 给出补齐依赖后的集合。同一需求沿用原计划，同一绑定可用 `reuse_distant_lod` 共享等价远景计划。用 `set_required_joints(skeleton, 0..count)` 恢复完整网格需求并重建远景计划。
2. [展示任务](../../crates/engine-uaf/src/traits/presentation/demand.rs)在 VM 前确定计划。固定步、完整历史和显式全骨请求保留完整旋转。时钟、根运动和通知在 Update 推进，裁掉采样不会撤销它们。
3. [节点需求](../../crates/engine-uaf/src/program/vm/planner.rs)从活动指令的输出反推。局部混合的右支只采样有权重的通道，其他通道取左支。网格空间混合补齐父链。共享节点先合并所有读取者的需求。髋位移与类型化属性独立于旋转，曲线历史按需保留，平移和缩放随属性包处理。工作线程只缓存最近一份计划，匹配绑定和指令依赖，不缓存角色值。
4. 惯性化、捕获、动态层、注入和外部算子取得完整输入。有单个此类节点且后面还有混合时，每个插值端点最多冻结一份完整旋转，旁支仍按需执行。多个此类节点、直接依赖上一姿态或末端不透明操作保守发布完整根姿态。遮罩仍可限制内部纯分支。FK 使用展示计划。
5. [补算](../../crates/engine-uaf/src/program/vm/demand.rs)只重放两端点的旋转指令，复用各自的采样游标、修饰参数和已冻结的结果，不重复执行外部算子、通知或根运动。动作库的遮罩、父链和样本旋转只读。重建搜索库后重绑骨架，在此之前以全骨求值保护新查询。

`current_pose()` 和 `previous_pose()` 提供[只读视图](../../crates/engine-uaf/src/traits/pose_view.rs)。`hip()` 和 `channel(handle)` 独立于旋转 LOD。`rotation(i)` 对省略或越界的旋转返回 `None`，`full_rotations()` 只在完整时提供切片。`evaluated_channels()` 列出两个端点都有效的通道，`None` 表示完整。

[按需读取](../../crates/engine-uaf/src/program/vm/request.rs)使用动作库下标。`request_pose(bank, channels)` 同时补齐两个端点的指定通道及父链，返回当前视图。`request_full_pose(bank)` 返回完整的当前姿态引用。首次求值前、换图未完成求值或下标越界时返回错误，两个端点均不变。新增通道在下一次实际求值时重新按展示计划确定。

动作库重载使用新代次。每次重绑都撤销发布，清空旧端点，即使两次切换回到原图也要等首次求值。脚部 IK、叠加与扭转等修饰通过图节点执行，外部代码不能直接覆写端点。需要更新休眠角色的蒙皮时调用 `complete_display(skeleton, binding, bank)`，它保留冻结时的插值和已解算父骨修正。

参见[节点与人群](../../crates/engine-uaf/src/program/tests/node_demand.rs)、[外部算子](../../crates/engine-uaf/src/program/tests/opaque_demand.rs)、[姿态访问](../../crates/engine-uaf/src/program/tests/requests.rs)和[切换测试](../../crates/engine-uaf/src/program/tests/lod.rs)。

#### 动画 VM 的姿态包与算子

`channels` 定义随 `CompactPose` 一同在 `EvaluationVm` 姿态栈中混合与传播的类型化附加通道（`PoseValues`：`f32`、`Vec3`、`bool`），可直接绑定手部接触角色或骨骼局部平移偏移：

```json
{
  "root":"reach",
  "channels":{
    "grip":{"default":1.0,"bone":"wrist_r","role":"right_hand"},
    "offset":{"default":[0,0,0],"bone":"wrist_r","role":"translation"},
    "closed":{"default":false}
  },
  "nodes":[{"id":"reach","op":"sequence","clip":"walk_41","tracks":{
    "grip":[[0.0,0.0],[0.4,1.0],[0.8,1.0],[1.0,0.0]],
    "offset":[[0.0,[0,0,0]],[0.4,[0,0.03,0]],[1.0,[0,0,0]]],
    "closed":[[0.0,false],[0.4,true],[0.8,false]]
  }}]
}
```

### 计算方法与适用条件

#### 5 模式骨骼位移重定向、最短弧 `nlerp` 插值与网格旋转空间混合
- **5 模式位移重定向（`local_matrix`）**　`SkeletonBankBinding::build` 从 `AbstractSkeletonSetBinding` 与可选 `MotionBank::bind_translations` 预提取每骨 `retarget_modes` 与 `source_bind_translations`。记采样平移 $\mathbf{t}_{\text{anim}}$、源绑定平移 $\mathbf{t}_{\text{src}}$（长 $L_s$）、目标绑定平移 $\mathbf{t}_{\text{tgt}}$（长 $L_t$）：
  - `Animation`：$\mathbf{t}_{\text{anim}}$；`Skeleton`：$\mathbf{t}_{\text{tgt}}$（保留显式臀部/附加通道位移）；
  - `AnimationScaled`：$\mathbf{t}_{\text{anim}}\cdot (L_t / L_s)$（零长退化骨回退增量平移）；
  - `AnimationRelative`：$\mathbf{t}_{\text{tgt}} + (\mathbf{t}_{\text{anim}} - \mathbf{t}_{\text{src}})$；
  - `OrientAndScale`：$(q_{\text{arc}}\cdot\mathbf{t}_{\text{anim}})\cdot (L_t / L_s)$，其中 $q_{\text{arc}} = \operatorname{rotation\_arc}(\mathbf{t}_{\text{src}}/L_s,\ \mathbf{t}_{\text{tgt}}/L_t)$。
- **远景降频最短弧 `nlerp` 与稳态快路径（`src/traits/presentation.rs`）**　`display_pose` 对节流端点四元数执行带半球符号对齐（`a.dot(b) < 0` 取 `-b`）的归一化 `nlerp_shortest`，避免大角度摆动中间帧的肢体缩放畸变。`advance_display` 在稳态无输入/事件/受击变更的节流帧走 `EvaluationGraph::try_advance_throttled_steady_state` 轻量时钟推进快路径，受击/着地/状态跳变时立即唤醒。
- **稀疏 `PoseHistory` 与 `root_bone_recovery_time_s`（`src/history.rs`）**　`PoseHistoryConfig::collected_bones` 非空且外部未强制 `HistoryScope::Full` 时启用稀疏 `Samples::Subset`（合并 `foot_joints` 保证 `foot_features()` 等价）。`InteractionAlign` 结束残留误差通过 `inject_root_offset` / `tick_root_recovery` 按指数衰减在 `root_bone_recovery_time_s` 内回收。
- **`MeshSpace` Slerp**　按拓扑序累积 $Q_i^{\text{mesh}} = Q_{p(i)}^{\text{mesh}}\cdot q_i^{\text{local}}$，逐关节球面插值 $Q_i^{\text{out}} = \operatorname{slerp}(Q_{a,i}^{\text{mesh}}, Q_{b,i}^{\text{mesh}}, \alpha_i)$ 后按逆拓扑序还原局部旋转 $q_i^{\text{local}} = (Q_{p(i)}^{\text{out}})^* \cdot Q_i^{\text{out}}$，消除下半身脊柱扭转对上半身瞄准/持握层的连带偏航。

#### Welford 共享通道方差 Z-Score 归一化与 PCA KD-Tree / VP-Tree 剪枝
- **各向同性通道增益**　对维度区间为 $R_c$（维数 $d_c = |R_c|$，权重 $w_c$）的每个特征通道，用 Welford 递推统计各列二阶中心矩 $M_{2,j}$ 后**共享该通道各轴平均方差** $\sigma_c^2 = \frac{1}{N d_c}\sum_{j \in R_c} M_{2,j}$，预乘缩放因子 $g_j = \sqrt{\frac{w_c}{d_c \max(\sigma_c^2, 10^{-8})}}$，将加权特征匹配化简为标准欧氏距离平方 $\|\tilde{\mathbf{q}} - \tilde{\mathbf{x}}\|_2^2$。
- **PCA KD-Tree（Parseval 精确下界）**　通过 24 次幂迭代 + Gram-Schmidt 正交化 + Hotelling 收缩提取前 $K \le 8$ 个正交主轴 $\mathbf{U}$。由 Parseval 不等式，投影点到节点 8D AABB $[\mathbf{l}, \mathbf{h}]$ 的平方距离满足：
  $$\sum_{a=0}^{K-1} \max(l_a - p_a,\ p_a - h_a,\ 0)^2 + b_{\min} \le \|\tilde{\mathbf{q}} - \tilde{\mathbf{x}}\|_2^2 + b(\mathbf{x})$$
  超过当前最优代价 $S_{\text{best}} + 10^{-4}$ 时无损剪枝整棵子树。

#### 三次 Hermite 惯性化、指数 Dead Blending 与运动扭曲

[残差](../../crates/engine-uaf/src/traits/inertialization.rs)由角色私有管理。含惯性化节点的图在首次切换采样时捕获完整端点，后续复用容量。检查点共享旧残差，新的切换按写时复制隔离。换图清除，计时仍由 `hermite_elapsed_s` 与 `hermite_duration_s` 表示。原来的 `hermite_rot_x0`、`hermite_rot_v0`、`hermite_hip_x0` 和 `hermite_hip_v0` 不再是公开字段。
- **三次 Hermite 残差核**（$u = \operatorname{clamp}(t/d, 0, 1)$）：
  $$w_0(u) = 2u^3 - 3u^2 + 1, \qquad w_1(u) = (u^3 - 2u^2 + u)\,d, \qquad \boldsymbol{\delta}(t) = \mathbf{x}_0 w_0(u) + \mathbf{v}_0 w_1(u)$$
- **指数衰减 Dead Blending**　双帧捕获复合源速度 $\mathbf{v}_{\text{src}}$ 后立即剪枝旧分支，按时间常数 $\tau \in [0.015, 0.20]\text{ s}$ 外推冻结源：
  $$s(\Delta t) = -\tau\operatorname{expm1}\!\left(-\frac{\Delta t}{\tau}\right) = \tau\left(1 - e^{-\Delta t/\tau}\right), \qquad \mathbf{p}_{\text{dead}} = \mathbf{p}_0 + \mathbf{v}_{\text{src}}\,s(\Delta t)$$
- **`SkewWarp`、`UAFWarping` 与对称双人对齐**
  - `SkewWarp`：沿剩余窗口预期运动轴 $\hat{\mathbf{a}} = \mathbf{P}_{\text{pred}}/L_p$ 正交分解当前步进 $\Delta\mathbf{s} = s_\parallel\hat{\mathbf{a}} + \Delta\mathbf{s}_\perp$ 与目标剩余向量 $\mathbf{R} = R_\parallel\hat{\mathbf{a}} + \mathbf{R}_\perp$：
    $$\Delta\mathbf{s}_{\text{warped}} = (s_\parallel k_\parallel)\hat{\mathbf{a}} + \Delta\mathbf{s}_\perp + \gamma_\perp\mathbf{R}_\perp, \quad k_\parallel = \operatorname{clamp}\!\left(\frac{R_\parallel}{L_p},\ 0.25,\ 3.25\right)$$
  - `OffsetRootBoneTrait`（`op: "offset_root_bone"`）：维护可回滚 `OffsetRootState`，按 `Accumulate` 累积胶囊体与根运动残差并限幅/投影至地面，`Interpolate`/`Release` 按半衰期 $e^{-\ln 2\cdot\Delta t/h_{1/2}}$ 平滑衰减，瞬移距离超出 `teleport_reset_dist` 时归零；
  - `SteeringTrait`（`op: "steering"`）：采样未来轨迹朝向角 $\theta_{\text{target}}$，将同向根偏航缩放至 `[0.5, 1.5]`，再以受限速率弹簧角速度叠加修正；
  - `StrafeWarpingTrait`（`op: "strafe_warping"`）：将角色局部水平速度角象限折叠至 $[-\frac{\pi}{2}, \frac{\pi}{2}]$ 后在限幅内扭转骨盆，沿脊柱链均匀分配反向补偿角 $-\theta_{\text{pelvis}} c / N_{\text{spine}}$ 锁定上半身瞄准；
  - 双人 `solve_two_actor_interaction_alignment`：按移动权重占比 $s_a = \frac{w_a}{w_a + w_b}$ 求解双方目标位姿 $(\mathbf{p}_a^*, R_a^*)$ 与 $(\mathbf{p}_b^*, R_b^*) = (\mathbf{p}_a^* + R_a^*\mathbf{d}_{\text{rel}},\ R_a^* R_{\text{rel}})$，直连 `op: "interaction_align"` 驱动收敛。

#### 8 次迭代脊柱/骨盆松弛 + 解析双骨 FullBodyIK + LWC 脚部锁定
- **Stage A（躯干协同延展）**　全身 IK 分支按骨架原始索引顺序收集子孙节点（跳过当前关节及其之前节点）。对超伸四肢目标累加带 `0.04` 正则化分母的脊柱力矩 $\boldsymbol{\tau} = \sum \frac{\mathbf{r}_i \times \mathbf{e}_i}{\|\mathbf{r}_i\|^2 + 0.04}$ 与骨盆平移误差，迭代 8 次在球半径 $0.44 w_{\max}\text{ m}$ 与扭角 $0.50 w_{\max}\text{ rad}$ 限幅内前倾躯干。
- **Stage B（解析余弦定理双骨 IK）**　肢体近伸直（$\|\mathbf{b}_0\| < 0.04\text{ m}$）时混入解剖极向量防奇异翻转，一步求肘/膝关节位置：
  $$x_{\text{along}} = \frac{L_1^2 - L_2^2 + D^2}{2D}, \qquad \mathbf{p}_{\text{mid}} = \mathbf{p}_{\text{base}} + x_{\text{along}}\hat{\mathbf{a}} + \sqrt{\max(L_1^2 - x_{\text{along}}^2,\ 0)}\,\hat{\mathbf{b}}$$
- **暂停中的位姿跳变**　[`UafInstance::reset_frozen_history`](../../crates/engine-uaf/src/traits/presentation.rs)供未执行姿态作业的角色使用。传送后立即解除两脚世界锚、清空接触、姿态历史和降频插值，保留局部姿态和播放状态。角色与附属骨骼的位移由 [engine-sim](engine-sim.md) 提交。
- **Stage C（LWC `DVec3` 脚部锁定）**　落脚瞬间在 `f64` 世界空间锚定脚踝坐标消除水平滑步，当漂移比 $r = \|\Delta_{xz}\|/(L_1 + L_2) \in [0.125, 0.25]$ 时按 $\operatorname{clamp}(2 - 8r, 0, 1)$ 平滑释放重定基。

## 修改与扩展

新增动作先选复用子图或动作槽，声明输入、输出骨骼、标记与根运动策略，再接入选择条件和过渡。改步频或远距离降频时同时核对轨迹时间、姿态间隔及接地偏移。

[动作库与搜索](../../crates/engine-uaf/src/motion_bank.rs)、[图编译与 VM](../../crates/engine-uaf/src/program.rs)、[特质](../../crates/engine-uaf/src/traits.rs)和[扭曲](../../crates/engine-uaf/src/warping.rs)分别负责候选选择、执行顺序、混合与对齐。上面的 JSON 示例按小节标题由单测装载，修改示例或标题时同步验证正例和非法变体。

## 验证与排障

在 Studio 用 [`anim.inspect`](engine-runtime.md) 对比角色的更新、求值和模块发布进度。

在仓库根目录运行 `cargo test --locked -p engine-uaf`。改编译或调度时重点核对[实时路径对照与缓存复用](../../crates/engine-uaf/src/program/tests/compiled.rs)、[姿态池回收](../../crates/engine-uaf/src/program/vm/pool/tests.rs)、[混合骨架批次](../../crates/engine-uaf/src/traits/presentation/batch/tests.rs)和[逐位插值](../../crates/engine-uaf/src/rotations/tests.rs)。

修改历史采样时，用[环形历史测试](../../crates/engine-uaf/src/history/tests.rs)检查跨帧物理修订、脚速和插值，再用[固定步动画图](../../crates/engine-uaf/src/program/tests/simulation.rs)观察曲线随采样更新和槽位复用。

对照 24、60、120 Hz 的同一路径，观察脚滑、转向过渡和上下台阶。结合 `cargo test --locked -p engine-sim` 复测唤醒、重采样与多角色状态隔离。

参阅 [engine-mover](engine-mover.md) · [engine-runtime](engine-runtime.md)。
