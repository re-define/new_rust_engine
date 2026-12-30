# `engine-uaf` — UE6 UAF 模块编排、抽象骨架、姿态搜索与动画虚拟机

- **所属层级**：Layer 1 — 资产与模拟领域层（Unreal Animation Framework: Module DAG, AbstractSkeleton, Pose Search, Evaluation VM & Full-Body IK）
- **Crate 路径**：`crates/engine-uaf`
- **工作区依赖**：仅 `engine-core`、`engine-assets`、`engine-jobs`（及 `glam`、`serde`、`serde_json`）；由本地测试 `module_boundaries.rs` 强制保证**零 `engine-mover`、`engine-physics`、`engine-render-core` 生产依赖**。

动作库按完整的小端 4 字节块解码浮点数，旋转通道按 XYZW 四元组构建并归一化。全身 IK 分支按骨架原始索引顺序收集子孙节点，跳过当前关节及其之前的节点。

---

## 1. 模块职责与系统定位

`engine-uaf` 严格对标 Unreal Engine 6 UAF（AnimNext）架构，将角色动画解耦为五大正交子系统：

1. **骨架无关抽象骨骼层（`abstract_skeleton`）**：通过 128 位语义 GUID（`LabelGuid` / `SetGuid`）、5 种位移重定向模式（`TranslationRetargetMode`）、多 LOD 扁平烘焙 `AttributeSchema`、拓扑继承 `AbstractBlendMask` 与网格旋转空间 `BoneSpace`，使同一套动作库与求值图无需重新编译即可跨异构角色骨架运行。
2. **UAF 模块事件与三缓冲变量编排（`module`）**：编译期注入 `ExecuteBindings_GT` / `ExecuteBindings_WT` / `Initialize` / `EndTick`，使用四元优先级 Kahn 算法线性化模块内事件并由 `schedule_module_waves` 生成跨实例拓扑并行波次；依托 `ModuleVariableContainer` 三缓冲隔离主线程暂存输入、Worker 工作区与已发布输出。
3. **多数据库可配置姿态搜索与声明式多列选择表（`motion_bank` / `pose_search` / `chooser`）**：采用 Welford 在线算法与同通道各轴共享平均方差实现各向同性 Z-Score 归一化，同时提供 Parseval 下界剪枝的 `PcaKdTreeIndex`（$K \le 8$）、度量球三角不等式剪枝的 `VpTreeIndex` 与时间衰减连续姿态偏置曲线 `ContinuingPoseBiasCurve`；独立泛型 `ChooserTable<T>` 支持在 `PoseSearch` 之前基于层级 `GameplayTag`、速度区间、运动夹角扇区与标量/枚举列筛选并排序目标 `DatabaseSet` / 动作片段。
4. **Update / Evaluate 严格分离的编译式求值图、有界 `BlendStack` 与命名 `InjectionSite`（`program`）**：支持命名空间子图展开、层级 `StateTree` / `StateMachine`、多列 `Chooser`（支持 `gameplay_tag` / `speed_range` / `angle_sector` 与 2-pass 零分配 `RandomWeighted`）、`ProxyTable`、默认上限 `MAX_BLEND_STACK_LAYERS = 4` 且溢出自动折叠进指数 `DeadBlend` 残差的有界 `BlendStack`、支持运行时动态挂载/替换/优雅弹出的命名 `InjectionSite`（`op: "injection_site"`）、Leader-Follower 标记相位对齐同步组与写时复制类型化通道 `PoseValues`；`Update` 复用 `ProgramState::effects_scratch` 锁定相关性边快照 `Walk`，`Evaluate` 在 `WorkerPool` 的 `thread_local!` 栈式 `EvaluationVm` 中稳态零堆分配无锁并行求值。
5. **过渡混合、`UAFWarping` 三件套、对称双人对齐、全身接触 IK 与人群降频 LOD（`traits` / `warping` / `full_body_ik` / `history`）**：集成三次 Hermite 惯性化、双帧速度捕获指数衰减 Dead Blending、`SkewWarp` 斜切根运动扭曲、`OffsetRootBoneTrait`（`Accumulate`/`Interpolate`/`Release` + 瞬移重置）、`SteeringTrait`（`[0.5, 1.5]` 旋转缩放 + 轨迹前瞻弹簧转向）、`StrafeWarpingTrait`（骨盆速度方向扭转 + 脊柱反向补偿锁定瞄准）、对称/非对称权重双人 `solve_two_actor_interaction_alignment`、8 次迭代脊柱/骨盆协同延展 + 解析双骨 `FullBodyRig` + LWC `DVec3` 脚部防滑锁定，以及黄金比例错峰节流器 `PoseCadence` + 远景祖先闭包关节裁剪 `JointPlan`。

---

## 2. 真实源码目录结构

```text
crates/engine-uaf/src/
├── lib.rs                        # 公共符号导出与角度/平滑阶跃数学原语
├── activation.rs                 # UafActivationConfig (激活 128/144m, 降频 64m)
├── chooser.rs                    # 独立多列声明式 ChooserTable<T> (GameplayTag/速度/扇区/排序与 PoseSearch 数据库预选)
├── abstract_skeleton.rs          # 抽象骨骼门面
│   ├── collections.rs            # 128-bit LabelGuid / SetGuid, 父先于子拓扑集合与属性类型
│   ├── bindings.rs & defaults.rs # 5 模式 TranslationRetargetMode, 跨骨架双级映射与 18 标准语义骨骼自动识别
│   ├── schema.rs                 # [set_index * num_lods + lod] 扁平烘焙 AttributeSchema
│   ├── blend.rs                  # 拓扑继承权重 AbstractBlendMask 与 TimeFactor/WeightFactor 配置
│   └── space.rs                  # Local / MeshSpace 正逆旋转空间转换器 BoneSpace
├── module.rs                     # UAF 模块编排门面
│   ├── events.rs                 # ScriptEventPhase, TickGroup, TaskRunLocation, TraitEvent 生命周期
│   ├── variables.rs              # Input/Internal/Output 作用域与三缓冲 ModuleVariableContainer
│   ├── definition.rs             # UafModule::compile 优先级 Kahn 线性化与 default_character 模板
│   ├── instance.rs               # UafModuleInstance 事件推进、前置/后置任务队列与主线程延迟动作刷新
│   └── waves.rs                  # schedule_module_waves 跨 Actor 依赖波次编排器
├── motion_bank.rs                # MotionBank 共享只读动作库（Copy MotionPose + 扁平单分配 pose_rotations: Box<[Quat]>）与累积水平根位移积分表
│   ├── binding.rs                # SkeletonBankBinding, BoneMask 与 MirrorBoneTable 对称镜像表
│   ├── library.rs                # 多库命名空间链接与跨骨架旋转通道自动重映射
│   ├── lod.rs                    # 祖先闭包关节裁剪计划 JointPlan (lod & 深度<=2 distant_lod)
│   ├── search.rs & search/validation.rs # 离线 24D->6D PcaKdTree 搜索与正交基/包围盒完整性校验
│   └── pose_search.rs & pose_search/
│       ├── database.rs & features.rs # 数据库/标注与特征提取共享方差归一化
│       └── index.rs & index/pca_kd.rs & index/vp_tree.rs # PCA KD-Tree 与 VP-Tree 空间搜索索引
├── program.rs                    # 声明式求值图与虚拟机门面
│   ├── compiler.rs & compiler/spec.rs & compiler/link.rs & compiler/node.rs & compiler/pose_nodes.rs & compiler/branch_nodes.rs # 图声明、子图链接与节点编译
│   ├── branch.rs                 # 活跃分支与过渡路由
│   ├── interfaces.rs             # Trait 生命周期、状态和接口查询
│   ├── operation.rs              # 固定输入数量的姿态操作及类型校验
│   ├── walk.rs                   # 小图零分配位集 NodeSet 与单趟父先于子相关性边传播器 Walk
│   ├── update.rs & update/root_motion.rs # EvaluationGraph::update 单次状态推进、同步组时钟与根运动/对齐/脚步提取
│   ├── vm/mod.rs & vm/lower.rs & vm/eval.rs & vm/compose.rs # EvaluationVm 扁平字节码降低、任务执行与姿态合成/MeshSpace 并行混合
│   ├── machine.rs & machine/compile.rs & machine/condition.rs # 层级 StateTree / StateMachine 编译、执行与转移条件
│   ├── slot.rs & slot/chooser.rs # Slot, 多列 Chooser (含 gameplay_tag/speed_range/angle_sector) 与 ProxyTable
│   ├── dynamic.rs                # 有界动态层栈 BlendStack (MAX_BLEND_STACK_LAYERS = 4 + 溢出 DeadBlend 折叠)
│   ├── injection.rs              # 命名运行时 InjectionSite (inject_subgraph / inject_clip / eject_site + DeadBlend 衰减)
│   ├── blend.rs & transition.rs  # 6 种 BlendCurve、骨骼缩放 Profile 与双帧速度捕获 Freeze/Inertial/DeadBlend
│   ├── timeline.rs               # 公共标记分段线性相位同步组与瞬时/区间 AnimationNotify
│   ├── values.rs                 # Arc CoW 类型化附加姿态通道 PoseValues (f32/bool/Vec3)
│   ├── parameters.rs & registry.rs # 图参数/事件句柄与开放式 AnimationTrait/PoseTrait/StateTreeTask/AnimOp 注册表
│   ├── tests.rs & tests/         # 回放 playback.rs、时间轴 timeline.rs、求值规范 uaf_ue6.rs、扭曲与动态层 warping_and_layers.rs 与文档示例回归
│   └── mover.rs & simulation.rs  # MotionProgram 实现、StepGraph SimulationState 与 display_alpha 双端点姿态插值
├── traits.rs                     # 角色动画状态 UafInstance、TraitStack 与评估上下文
│   ├── matching.rs & inertialization.rs & modifiers.rs # 运动匹配、三次 Hermite 惯性化与脚部 IK / 上半身叠加修饰器
│   └── presentation.rs & presentation/skinning.rs # 降频节流、Worker 调度与 FK/重定向/蒙皮矩阵生成
├── warping.rs & warping/traits.rs # SkewWarp、双人 InteractionAlignment 与 OffsetRootBone/Steering/StrafeWarping 扭曲特质
├── traversal.rs                  # 四关键帧三段式翻越轨迹扭曲与 TraversalMotion 实现
├── full_body_ik.rs               # 8 次迭代脊柱/骨盆松弛 + 解析双骨余弦定理 FullBodyRig + LWC 脚部锁定
├── history.rs & history/         # Evaluated/PostIk/Published 三阶段环形 PoseHistory (含 tests.rs)
└── graph.rs & graph/             # state.rs 开放式状态标识 AnimState(u32)，clip.rs 动作片段采样与测试
```

---

## 3. 声明式求值图规范与核心契约

> [!NOTE]
> 本节中的 JSON 求值图规范由 `crates/engine-uaf/src/program/tests.rs` 及其 `tests/` 子模块 在编译期通过 `include_str!` 直接加载并执行行为回归测试，确保文档示例与线上求值器 100% 同步。

### 3.1 分层遮罩与零权重分支剪枝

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

### 3.2 标记相位同步组、`blend_stack` 与 `post_ik` 历史采样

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

### 场景自定义状态机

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

### 可复用子图、动作槽与 Chooser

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

### 固定步动作与展示采样

`MotionBank` 实现 `engine_core::motion::MotionProgram`，`AnimationGraph` 实现同一模块的 `TraversalMotion`。Mover 持有播放游标，按固定步请求根运动提案，并将采纳后的游标交给展示层。编译动作时，`Actions::compile` 把片段名解析为帧区间，播放器只保留区间、播放速率、混合策略和朝向控制。`MotionProgram::step` 与 `EvaluationGraph::motion_pose` 共用 `player_at` 校验图标识、动作索引和帧游标，最后一帧仍可采样。固定步只计算根位移和可选的偏航变化，无需提前求出整套骨骼姿态。

### 动画 VM 的姿态包与算子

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

---

## 4. 核心算法与数学公式

### 4.1 5 模式骨骼位移重定向、最短弧 `nlerp` 展示插值与网格旋转空间混合（`abstract_skeleton` & `traits/presentation`）
- **5 模式位移重定向（已接入 FK 热路径 `local_matrix`）**：`SkeletonBankBinding::build` 从 `AbstractSkeletonSetBinding` 与可选 `MotionBank::bind_translations` 预提取每骨 `retarget_modes` 与 `source_bind_translations`。记采样平移 $\mathbf{t}_{\text{anim}}$、源绑定平移 $\mathbf{t}_{\text{src}}$（长 $L_s$）、目标绑定平移 $\mathbf{t}_{\text{tgt}}$（长 $L_t$）：
  - `Animation`：$\mathbf{t}_{\text{anim}}$；`Skeleton`：$\mathbf{t}_{\text{tgt}}$（保留显式臀部/附加通道位移）；
  - `AnimationScaled`：$\mathbf{t}_{\text{anim}}\cdot (L_t / L_s)$（零长退化骨自动回退增量平移）；
  - `AnimationRelative`：$\mathbf{t}_{\text{tgt}} + (\mathbf{t}_{\text{anim}} - \mathbf{t}_{\text{src}})$；
  - `OrientAndScale`：$(q_{\text{arc}}\cdot\mathbf{t}_{\text{anim}})\cdot (L_t / L_s)$，其中 $q_{\text{arc}} = \operatorname{rotation\_arc}(\mathbf{t}_{\text{src}}/L_s,\ \mathbf{t}_{\text{tgt}}/L_t)$。
- **远景降频最短弧单位 `nlerp` 与稳态快路径（`presentation.rs`）**：`display_pose` 对节流端点四元数执行带半球符号对齐（`a.dot(b) < 0` 取 `-b`）与归一化的 `nlerp_shortest`，杜绝大角度摆动中间帧的肢体缩放畸变；`advance_display` 在稳态无输入/事件/受击变更的节流帧走 `EvaluationGraph::try_advance_throttled_steady_state` 轻量时钟推进快路径，保留受击/着地/状态跳变零延迟唤醒。
- **稀疏 `PoseHistory` 与 `root_bone_recovery_time_s`（`history.rs`）**：当 `PoseHistoryConfig::collected_bones` 非空且外部未强制 `HistoryScope::Full` 时自动启用稀疏 `Samples::Subset`（合并 `foot_joints` 保证 `foot_features()` 等价）；`InteractionAlign` 结束残留误差通过 `inject_root_offset` / `tick_root_recovery` 按指数衰减在 `root_bone_recovery_time_s` 内平滑回收。
- **`MeshSpace` Slerp**：先按拓扑序累积 $Q_i^{\text{mesh}} = Q_{p(i)}^{\text{mesh}}\cdot q_i^{\text{local}}$，逐关节球面插值 $Q_i^{\text{out}} = \operatorname{slerp}(Q_{a,i}^{\text{mesh}}, Q_{b,i}^{\text{mesh}}, \alpha_i)$ 后，按逆拓扑序还原局部旋转 $q_i^{\text{local}} = (Q_{p(i)}^{\text{out}})^* \cdot Q_i^{\text{out}}$，彻底消除下半身脊柱扭转对上半身瞄准/持握层的连带偏航。

### 4.2 Welford 共享通道方差 Z-Score 归一化与 PCA KD-Tree / VP-Tree 剪枝
- **各向同性通道增益**：对维度区间为 $R_c$（维数 $d_c = |R_c|$，权重 $w_c$）的每个特征通道，用 Welford 递推统计各列二阶中心矩 $M_{2,j}$ 后**共享该通道各轴平均方差** $\sigma_c^2 = \frac{1}{N d_c}\sum_{j \in R_c} M_{2,j}$，预乘缩放因子 $g_j = \sqrt{\frac{w_c}{d_c \max(\sigma_c^2, 10^{-8})}}$，将加权特征匹配统一化简为标准欧氏距离平方 $\|\tilde{\mathbf{q}} - \tilde{\mathbf{x}}\|_2^2$。
- **PCA KD-Tree（Parseval 精确下界）**：通过 24 次幂迭代 + Gram-Schmidt 正交化 + Hotelling 收缩提取前 $K \le 8$ 个正交主轴 $\mathbf{U}$；由 Parseval 不等式，投影点到节点 8D AABB $[\mathbf{l}, \mathbf{h}]$ 的平方距离满足：
  $$\sum_{a=0}^{K-1} \max(l_a - p_a,\ p_a - h_a,\ 0)^2 + b_{\min} \le \|\tilde{\mathbf{q}} - \tilde{\mathbf{x}}\|_2^2 + b(\mathbf{x})$$
  一旦超过当前最优代价 $S_{\text{best}} + 10^{-4}$ 即无损剪枝整棵子树。

### 4.3 三次 Hermite 惯性化、指数 Dead Blending 与 `SkewWarp`
- **三次 Hermite 残差核**（$u = \operatorname{clamp}(t/d, 0, 1)$）：
  $$w_0(u) = 2u^3 - 3u^2 + 1, \qquad w_1(u) = (u^3 - 2u^2 + u)\,d, \qquad \boldsymbol{\delta}(t) = \mathbf{x}_0 w_0(u) + \mathbf{v}_0 w_1(u)$$
- **指数衰减 Dead Blending**：双帧捕获复合源速度 $\mathbf{v}_{\text{src}}$ 后立即剪枝旧分支，按时间常数 $\tau \in [0.015, 0.20]\text{ s}$ 外推冻结源：
  $$s(\Delta t) = -\tau\operatorname{expm1}\!\left(-\frac{\Delta t}{\tau}\right) = \tau\left(1 - e^{-\Delta t/\tau}\right), \qquad \mathbf{p}_{\text{dead}} = \mathbf{p}_0 + \mathbf{v}_{\text{src}}\,s(\Delta t)$$
- **`SkewWarp`、`UAFWarping` 三件套与对称双人 `InteractionAlignment`**：
  - `SkewWarp`：沿剩余窗口预期运动轴 $\hat{\mathbf{a}} = \mathbf{P}_{\text{pred}}/L_p$ 正交分解当前步进 $\Delta\mathbf{s} = s_\parallel\hat{\mathbf{a}} + \Delta\mathbf{s}_\perp$ 与目标剩余向量 $\mathbf{R} = R_\parallel\hat{\mathbf{a}} + \mathbf{R}_\perp$：
    $$\Delta\mathbf{s}_{\text{warped}} = (s_\parallel k_\parallel)\hat{\mathbf{a}} + \Delta\mathbf{s}_\perp + \gamma_\perp\mathbf{R}_\perp, \quad k_\parallel = \operatorname{clamp}\!\left(\frac{R_\parallel}{L_p},\ 0.25,\ 3.25\right)$$
  - `OffsetRootBoneTrait`（`op: "offset_root_bone"`）：维护可回滚 `OffsetRootState`，按 `Accumulate` 累积胶囊体与根运动残差并限幅/投影至地面，`Interpolate`/`Release` 按半衰期 $e^{-\ln 2\cdot\Delta t/h_{1/2}}$ 平滑衰减，瞬移距离超出 `teleport_reset_dist` 时归零；
  - `SteeringTrait`（`op: "steering"`）：采样未来轨迹朝向角 $\theta_{\text{target}}$，将同向作者根偏航缩放至 `[0.5, 1.5]`，再以受限速率弹簧角速度叠加修正；
  - `StrafeWarpingTrait`（`op: "strafe_warping"`）：将角色局部水平速度角象限折叠至 $[-\frac{\pi}{2}, \frac{\pi}{2}]$ 后在限幅内扭转骨盆，同时沿脊柱链均匀分配反向补偿角 $-\theta_{\text{pelvis}} c / N_{\text{spine}}$ 锁定上半身瞄准；
  - 对称双人 `solve_two_actor_interaction_alignment`：按移动权重占比 $s_a = \frac{w_a}{w_a + w_b}$ 精确求解双方目标位姿 $(\mathbf{p}_a^*, R_a^*)$ 与 $(\mathbf{p}_b^*, R_b^*) = (\mathbf{p}_a^* + R_a^*\mathbf{d}_{\text{rel}},\ R_a^* R_{\text{rel}})$，并直连 `op: "interaction_align"` 驱动收敛。

### 4.4 8 次迭代脊柱/骨盆松弛 + 解析双骨 FullBodyIK + LWC 脚部锁定
- **Stage A（躯干协同延展）**：对超伸四肢目标累加带 `0.04` 正则化分母的脊柱力矩 $\boldsymbol{\tau} = \sum \frac{\mathbf{r}_i \times \mathbf{e}_i}{\|\mathbf{r}_i\|^2 + 0.04}$ 与骨盆平移误差，迭代 8 次在球半径 $0.44 w_{\max}\text{ m}$ 与扭角 $0.50 w_{\max}\text{ rad}$ 限幅内柔和前倾躯干。
- **Stage B（解析余弦定理双骨 IK）**：在肢体近伸直（$\|\mathbf{b}_0\| < 0.04\text{ m}$）时混入解剖极向量防奇异翻转，一步求肘/膝关节位置：
  $$x_{\text{along}} = \frac{L_1^2 - L_2^2 + D^2}{2D}, \qquad \mathbf{p}_{\text{mid}} = \mathbf{p}_{\text{base}} + x_{\text{along}}\hat{\mathbf{a}} + \sqrt{\max(L_1^2 - x_{\text{along}}^2,\ 0)}\,\hat{\mathbf{b}}$$
- **Stage C（LWC `DVec3` 脚部锁定）**：落脚瞬间在 `f64` 世界空间锚定脚踝坐标消除水平滑步，当漂移比 $r = \|\Delta_{xz}\|/(L_1 + L_2) \in [0.125, 0.25]$ 时按 $\operatorname{clamp}(2 - 8r, 0, 1)$ 平滑释放重定基。

---

## 5. 相关文档

- Mover 2.0 运动学与 `StepGraph` 耦合：[engine-mover.md](engine-mover.md)
- 运行时屏幕像素高度自适应动画调度：[engine-runtime.md](engine-runtime.md)
- 跨模块运动与并行任务契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
