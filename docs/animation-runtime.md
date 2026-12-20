# 动画运行时端到端编排与 GPU 蒙皮发布（Animation Runtime Orchestration）

> **关联模块文档**：[`engine-runtime`](./modules/engine-runtime.md) · [`engine-uaf`](./modules/engine-uaf.md) · [`engine-render-core`](./modules/engine-render-core.md)  
> **关联专题文档**：[统一动画框架 UAF](./uaf.md) · [动画与物理同步契约](./animation-physics-sync.md) · [引擎时钟与因果时间戳](./engine-time.md)

---

## 1. 模块角色与架构定位

[`crates/engine-runtime/src/runtime/animation.rs`](../crates/engine-runtime/src/runtime/animation.rs) 及其子模块（`demand.rs`、`publication.rs`）与 [`simulation/agents.rs`](../crates/engine-runtime/src/simulation/agents.rs)、[`runtime/movement.rs`](../crates/engine-runtime/src/runtime/movement.rs) 共同构成 `NewRustEngine` 的**动画运行时编排中枢**。

`engine-uaf` 聚焦单角色与单骨架算法的数学正确性，而大规模开放世界人群（数百至数千带骨骼角色 + 植被风场）在帧预算下平稳运行，需要运行时层解决五大系统级工程问题：
1. **四级人群活动集调度（`AgentSets`）**：利用稀疏睡眠网格与 250 桶 MassLOD 避免每帧全量 ECS 扫描；
2. **屏幕投影高度双滞回降频（`pose_interval`）**：以 `42/48 px` 与 `16/20 px` 迟滞阈值将远距角色平滑降档至 `Full / 30 Hz / 15 Hz`，并在关键动作时瞬时零延迟唤醒；
3. **消费需求驱动的动态骨骼 LOD（`RigConsumers` / `RigCache`）**：按全场景蒙皮网格、骨骼挂件与物理骨碰撞体真实需求裁剪非必需关节的 FK，且单角色强制满骨骼不拖累同骨架兄弟角色；
4. **稳定槽位与休眠零拷贝调色板复用（`PosePublication`）**：在 `RenderThread` 回收的 `SnapshotBuffers` 上直接保留静止/休眠角色的蒙皮矩阵，仅覆写活跃角色并追加其上一帧展示矩阵供 TAA 运动向量消费；
5. **多阶段 `UafModule` 生命周期与植被双帧风场统一上传**：将风动植被与角色蒙皮收口至同一不可变 `frame.skins: Vec<Mat4>`，统一上传至 GPU 蒙皮缓冲并维护双帧历史切片。

---

## 2. 核心文件布局与源码索引

| 真实源码路径 | 核心类型与函数 | 职责说明 |
| :--- | :--- | :--- |
| [`crates/engine-runtime/src/simulation/agents.rs`](../crates/engine-runtime/src/simulation/agents.rs) | `AgentSets`、`AgentCounts`、`refresh`、`tick_background` | 稀疏睡眠空间索引（`BTreeMap<z, BTreeMap<x, BTreeSet<slot>>>`）、多原点滞回唤醒与 250 桶 MassLOD 背景调度 |
| [`crates/engine-runtime/src/runtime/types.rs`](../crates/engine-runtime/src/runtime/types.rs) | `pose_interval`、`AnimationScratch`、`NpcMoverSystem`、`AgentPolicy` | 屏幕投影高度双滞回降频函数、动静分离并发派发与最大姿态频率策略 |
| [`crates/engine-runtime/src/runtime/movement.rs`](../crates/engine-runtime/src/runtime/movement.rs) | `refresh_agents`、`move_agents`、`ControllerJob` | 计算屏幕投影高度、判定 `critical` 瞬时唤醒、组装 `ActorInput` 与展示插值覆写 |
| [`crates/engine-runtime/src/runtime/animation.rs`](../crates/engine-runtime/src/runtime/animation.rs) | `RigCache`、`set_gait`、`evaluate_animation`、`publish_poses`、`finalize_post_physics_animation`、`attach_sockets` | 骨骼绑定热缓存、Pre/PostPhysics 模块事件执行、并行 `PoseJob` 求值、风场双帧调色板与挂件更新 |
| [`crates/engine-runtime/src/runtime/animation/demand.rs`](../crates/engine-runtime/src/runtime/animation/demand.rs) | `RigConsumers`、`Demand`、`influences`、`refresh`、`needs_full_skeleton` | 增量监听 6 类组件变更、统计蒙皮权重非零关节与挂点集合、动态更新 `JointPlan` 与休眠角色补全 |
| [`crates/engine-runtime/src/runtime/animation/publication.rs`](../crates/engine-runtime/src/runtime/animation/publication.rs) | `PosePublication`、`PosePublicationStats`、`prepare_palettes`、`restore`、`copy_current` | 稳定槽位排布、双代回收缓冲校验、休眠零拷贝复用、停更差集恢复与运动向量历史区维护 |
| [`crates/engine-runtime/src/physical.rs`](../crates/engine-runtime/src/physical.rs) | `BoneCollider`、`PhysicalPose` | 物理骨骼 PrePhysics 目标提交与 PostPhysics 根补偿混合 |
| [`crates/engine-render-core/src/gpu_scene/`](../crates/engine-render-core/src/gpu_scene.rs) | `SkinUpload`、`GpuDrawInstance::{skin_offset, prev_skin_offset}` | 将 `RenderSnapshot.skins` 上传至 GPU 蒙皮 SSBO 并绑定至当前/历史帧索引 |

---

## 3. 核心算法原理与数学推导

### 3.1 四级人群活动集合（`active / reduced / background / dormant`）

[`simulation/agents.rs`](../crates/engine-runtime/src/simulation/agents.rs) 结合 `SimulationRanges` 4 域滞回半径 $(R_{\text{enter}}^{(d)}, R_{\text{exit}}^{(d)})$ 与远距降频结果，将所有角色动态归类为四个互斥成本层级（统计于 `AgentCounts`）：

$$
a_d(N) = \exists\,\mathbf{o} \in \mathcal{O}_{\text{sim}}\;\text{s.t.}\; (p_x - o_x)^2 + (p_z - o_z)^2 \le \begin{cases} \bigl(R_{\text{exit}}^{(d)}\bigr)^2, & a_d(N-1) = 1 \\ \bigl(R_{\text{enter}}^{(d)}\bigr)^2, & a_d(N-1) = 0 \end{cases}
$$

| 活动层级 | 准入条件 | 动画/移动/物理执行策略 |
| :--- | :--- | :--- |
| **`active`（Full）** | $\exists d,\, a_d = 1$ 且 `pose_interval == 0` | 全速 60 Hz Mover、全帧率 UAF 图求值、活跃物理体/骨碰撞体 |
| **`reduced`** | 已激活且 `pose_interval > 0`（从 `active` 扣减并计入 `reduced`） | Mover 正常推进，UAF 图按 `30 Hz` 或 `15 Hz` 降频采样，中间帧仅关节插值 + FK |
| **`background`** | $\forall d,\, a_d = 0$ 且在 $R_{\text{bg}}$ 内 | 退出物理与移动；经 250 桶 `LodBucketScheduler`（最慢封顶 $0.25\text{ s}$，$\pm 10\%$ 交错抖动）回调只读 `behavior.background()` |
| **`dormant`** | 超出 $R_{\text{bg}}$ 或 `AgentPolicy.enabled == false` | 零每帧 ECS 遍历，沉睡于稀疏哈希网格 `sleeping[z][x]`；蒙皮调色板在 `PosePublication` 中零拷贝复用 |

### 3.2 屏幕投影高度双滞回降频（`42/48 px` 与 `16/20 px`）

![60 Hz 游戏下 15 Hz 远距姿态求值：两次图采样之间仍逐帧执行关节插值与 FK](./figures/pose-cadence.svg)

在 [`movement.rs`](../crates/engine-runtime/src/runtime/movement.rs) 中，给定视口像素高度 $H$、垂直视场角 $\theta_{\text{fov}}$ 与角色到相机距离 $D = \max(\|\mathbf{p} - \mathbf{c}\|_2, 0.1)$，先计算单位高度的屏幕投影像素尺度：

$$
h_{\text{proj}} = \frac{H}{\tan(\theta_{\text{fov}} / 2) \cdot D}
$$

随后 [`pose_interval(h_proj, critical, prev_interval)`](../crates/engine-runtime/src/runtime/types.rs) 按双滞回阈值确定基础姿态更新周期 $\Delta t_{\text{base}}$，彻底根除阈值边界单像素频闪：

$$
\theta_{\text{full}} = \begin{cases} 42.0\text{ px}, & \Delta t_{\text{prev}} = 0 \\ 48.0\text{ px}, & \Delta t_{\text{prev}} > 0 \end{cases}, \qquad
\theta_{\text{mid}} = \begin{cases} 16.0\text{ px}, & \Delta t_{\text{prev}} \le \frac{1}{30} + 10^{-4} \\ 20.0\text{ px}, & \Delta t_{\text{prev}} > \frac{1}{30} + 10^{-4} \end{cases}
$$

$$
\Delta t_{\text{base}} = \begin{cases}
0\text{ s}\;(\text{Full}), & \text{critical} \;\lor\; h_{\text{proj}} > \theta_{\text{full}} \\[4pt]
\frac{1}{30}\text{ s}\;(30\text{ Hz}), & \theta_{\text{mid}} < h_{\text{proj}} \le \theta_{\text{full}} \\[4pt]
\frac{1}{15}\text{ s}\;(15\text{ Hz}), & h_{\text{proj}} \le \theta_{\text{mid}}
\end{cases}
$$

- **8 项瞬时唤醒条件（`critical == true`）**：固定步长图模拟、编辑器选中实体、存在活跃 `WarpTarget`、离地/空中、滑铲中、根运动动作程序驱动、冲刺（`dashing`）、或本帧遭受有效撞击冲量 `impact_now > 2.0`，满足任一条件即刻强制 $\Delta t_{\text{pose}} = 0$ 全速响应；
- **策略下界钳制**：非关键态下若实体附带 `AgentPolicy.max_pose_hz > 0`，最终周期受限于 $\Delta t_{\text{pose}} = \max(\Delta t_{\text{base}},\; 1 / \operatorname{clamp}(f_{\max}, 1, 240))$；
- **步态速率匹配（`set_gait`）**：非 Pose Search 模式下根据水平速率自动匹配片段前缀，播放倍率钳位至 $s_{\text{play}} = \operatorname{clamp}(v_{xz} / \max(v_{\text{natural}}, 0.4),\; 0.70,\; 1.65)$。

### 3.3 消费需求驱动的动态骨骼 LOD（`RigCache` + `RigConsumers`）

[`animation/demand.rs`](../crates/engine-runtime/src/runtime/animation/demand.rs) 与 [`RigCache`](../crates/engine-runtime/src/runtime/animation.rs) 实现零冗余的骨骼裁剪闭环：

1. **增量失效监听（`RigCache::invalidate_changed` + `RigConsumers::needs_refresh`）**：
   - `RigCache` 通过 `AssetRegistry::changes_since(revision)` 仅在 `SkeletonAsset` 或 `MeshAsset` 变更时失效对应绑定与影响表；
   - `RigConsumers` 利用 `World::query_changed` / `has_removed_since` 监听 6 类组件（`AgentActivity`、`SkeletonComponent`、`SkinComponent`、`MeshComponent`、`AssemblyComponent`、`BoneSocketAttachment`、`BoneCollider`），稳态帧零重建开销。
2. **消费关节收集与保守回退（`influences`）**：
   - 收集共享同一 `SkeletonAsset` 的全部网格（含阴影/光追可见网格）的非零蒙皮权重关节集 $\mathcal{J}_{\text{mesh}}$ 与全部 `BoneSocketAttachment` 挂点关节集 $\mathcal{J}_{\text{socket}}$；若任一网格蒙皮权重不完整、缺失资产或含非有限负权，则保守回退至满骨骼（`use_full_skeleton()`）绝不误剪；
   - 仅将携带 `BoneCollider` 或 `AssemblyComponent` 的**特定个体**记入 `full_skeleton_actors`（对应 `PoseJob::force_full_skeleton = true`），避免单个物理骨角色迫使同骨架全部 NPC 放弃骨骼 LOD；
   - 将 $\mathcal{J}_{\text{mesh}} \cup \mathcal{J}_{\text{socket}}$ 提交 `SkeletonBankBinding::set_required_joints` 求祖先闭包生成 `JointPlan`。
3. **休眠角色按需就地补全（`complete_display`）**：当消费需求扩大（如给休眠角色挂上新武器 Socket）时，在采集上一帧调色板之前调用 `UafInstance::complete_display(&skeleton, &binding)`，仅从现有插值端点原地补算新增骨骼的 FK，**绝不推进动画时钟或重复执行 IK**。

### 3.4 `PosePublication` 稳定槽位布局、双代回收复用与双帧运动历史

[`animation/publication.rs`](../crates/engine-runtime/src/runtime/animation/publication.rs) 彻底消除了大场景下每帧全量拷贝休眠角色蒙皮矩阵的 CPU 带宽浪费。一帧 `frame.skins: Vec<Mat4>` 的线性内存排布如下：

```text
[0 .. F)                 植被风场当前帧调色板 (32 变体 × 12 骨骼 = 384 Mat4)
[F .. 2F)                植被风场上一帧调色板 (resets_history 时复制当前帧)
[2F .. resident)         全角色固定槽位区: Slot_i(start, count) (当前帧展示调色板; 休眠者零拷贝复用!)
[resident .. resident+H) 仅本帧活跃角色的上一帧展示调色板历史区 (供 GPU 顶点运动向量使用)
```

1. **双代回收缓冲合法性验证**：由于 `MAX_FRAMES_IN_FLIGHT = 2`，`RenderThread` 归还的 `SnapshotBuffers` 来源于帧 $N-1$ 或 $N-2$。`PosePublication` 维护最近两代合法帧号 `frames: [Option<u64>; 2]`：

$$
\text{reusable} \iff \text{source\_frame} \in \text{frames} \;\land\; \text{buf.len()} \ge \text{resident} \;\land\; \neg\text{invalidated}
$$

   外部变更（`AgentActivity` / `UafInstance` / `BoneCollider` 的增删改或检查点恢复）通过 `ChangeTick` 游标自动触发失效检测（注意 `finalize_post_physics_animation` 中专门先做只读 `has_module()` 检查再 `component_mut`，防止无模块角色误递增 `change_tick` 破坏休眠复用缓存！）。
2. **三类统计与零拷贝不变量（`PosePublicationStats`）**：
   - `reusable == true` 时：保持活跃的角色由 `copy_current` 覆盖其槽位（计入 `written`）；持续休眠的角色**零字节拷贝**直接沿用回收缓冲中的残留矩阵（计入 `reused`），且其 `previous` 切片别名指向自身 `current` 槽位（GPU 运动向量严格为零）；仅针对上一帧活跃、本帧刚停更的差集角色做单次 `restore`（计入 `restored`，且优先拷贝 `PhysicalPose::previous` 以冻结最终展示物理覆盖而非原始 UAF 姿态）；
   - `reusable == false`（冷启动或布局重排）时：一次性 `restore` 全部休眠角色；
   - 满足恒等式：$\text{written} + \text{restored} + \text{reused} = |\text{current}|$。
3. **尾部内存自适应收缩**：若回收缓冲容量同时超过 `needed * 4` 且超过 `4 MiB`，自动 `shrink_to(needed)` 释放突发人群撤离后的峰值内存。
4. **双帧历史与 GPU 上传**：每名活跃角色在并行求值前将其上一帧展示调色板（有物理骨时取 `PhysicalPose::previous`，否则取 `uaf.palette`）追加到 `frame.skins[resident..]` 并写入 `entity_prev_skin_slices`（镜头切换 `resets_history()` 时直接令 `previous = current` 置零运动向量）。渲染线程 `SkinUpload` 将整段 `frame.skins` 一次性 DMA 上传，并在 `GpuDrawInstance` 中绑定 `(skin_offset, prev_skin_offset)`，使 VisBuffer / 硬件光追蒙皮与 TAA 运动向量完全对齐。

---

## 4. 运行时端到端单帧编排流

```mermaid
flowchart TD
    AA["AgentActivity: AgentSets::refresh (4 级滞回活动集 + 250 桶背景 AI)"] --> MV["NpcMover: move_agents (投影高度 h_proj -> pose_interval 42/48 & 16/20 px 滞回 + 8 项 critical 唤醒)"]
    MV --> CQ["CharacterQueries: 增量同步角色胶囊与滑铲形变至 QueryWorld"]
    CQ --> EA["EvaluateAnimation 阶段"]

    subgraph EvalAnim["EvaluateAnimation (runtime/animation.rs)"]
        RC["1. RigCache::invalidate_changed + ensure (骨架绑定缓存)"] --> Dem["2. RigConsumers::refresh (收集 Mesh/Socket/BoneCollider -> 更新 JointPlan + 休眠 complete_display)"]
        Dem --> Pub["3. PosePublication::prepare_palettes (校验双代回收缓冲 + 写入风场双帧 + 仅 restore 停更差集)"]
        Pub --> Prev["4. 仅将活跃角色上一帧展示调色板追加至 frame.skins 尾部历史区"]
        Prev --> ModPre["5. UafModule: begin_frame -> PrePhysics(PreExecute GT + Execute WT)"]
        ModPre --> Workers["6. 按骨架指针排序 -> WorkerPool 并行 evaluate_pose_jobs (PoseCadence + EvaluationVm + FK + IK)"]
        Workers --> Events["7. 按 EntityId 排序归并 AnimationEvents (独立于线程数与内存地址)"]
    end

    EA --> PP["PhysicalPose: publish_poses (copy_current -> 写入稳定槽位 + 提交运动学骨目标与动态关节马达)"]
    PP --> BQ["BoneQueries -> PhysicsSimulation (投递异步物理求解)"]
    BQ --> PostA["AnimationPostPhysics: finalize_post_physics_animation (根补偿物理骨混合 + Published 历史 + End/PostPhysics 模块事件)"]
    PostA --> Sock["BoneSockets: attach_sockets (按最终蒙皮矩阵更新挂件世界与展示变换 + SceneGraph 传播)"]
    Sock --> Ext["ExtractSnapshot -> RenderThread SkinUpload (DMA 上传 frame.skins 并绑定双帧偏移)"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

- **与 `engine-world`**：以 `ChangeTick` 增量监听组件增删改，并通过 `select_mut::<UafInstance>` 对活跃子集做紧凑可变借用；遵循“只读检查先于可变借用”原则，避免无谓推进 `change_tick` 造成休眠调色板缓存失效。
- **与 `engine-uaf`**：运行期按骨架分组排序 `PoseJob` 最大化共享 `EvaluationGraph` 与 `MotionBank` 的 L1/L2 缓存局部性，结束后按 `(entity.index, entity.generation)` 确定性归并 `AnimationEvents`，确保事件流对核数与堆地址完全不敏感。
- **与 `engine-render-core`**：借助 `RenderThread` 应答通道循环归还 `SnapshotBuffers`，仅通过不可变 `RenderSnapshot`（含 `skins`、`entity_skin_slices`、`entity_prev_skin_slices` 与 `foliage` 偏移）跨线程传递，严禁跨线程共享 `&mut UafInstance`。
- **CI 依赖边界**：[`crates/engine-runtime/tests/module_boundaries.rs`](../crates/engine-runtime/tests/module_boundaries.rs) 保障全部跨领域编排收口于 `engine-runtime`，底层 `engine-uaf`、`engine-mover`、`engine-physics`、`engine-world` 互不越界。

---

## 6. 验证命令

```powershell
# 运行骨骼需求裁剪、休眠补全与个例满骨骼测试
cargo test -p engine-runtime --lib animation::demand::tests

# 运行稳定槽位、双代回收零拷贝复用、停更恢复与物理覆盖冻结测试
cargo test -p engine-runtime --lib animation::publication::tests

# 运行四级滞回活动集、稀疏睡眠网格与 250 桶背景调度测试
cargo test -p engine-runtime --lib simulation::tests

# 运行运动与动画固定步桥接测试
cargo test -p engine-runtime --lib movement::animation::tests

# 验证 CI 模块依赖边界
cargo test -p engine-runtime --test module_boundaries
```
