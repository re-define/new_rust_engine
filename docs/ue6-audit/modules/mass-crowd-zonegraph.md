# `MassCrowd`、`ZoneGraph` & `SmartObjects` — 力驱动 CPA 预测避让、贝塞尔/Dubins 车道图与交互槽位占座

[返回审计总览](../README.md) · [全景架构](../architecture.md) · [UE 模块索引](../modules.md) · [跨模块边界](../module-boundaries.md) · [本引擎对标与路线图](../05-engine-gap-analysis-and-roadmap.md) · [相关模块: `MassEntity` & `MassLOD`](./mass-entity-lod.md) · [`WorldPartition`](./world-partition-hlod.md) · [NRE 对标: `engine-runtime`](../../modules/engine-runtime.md) / [`engine-world`](../../modules/engine-world.md)

---

## 1. 模块定位与核心职责

`MassCrowd`（含底层 `MassNavigation` / `MassMovement` / `MassZoneGraphNavigation`）、`ZoneGraph` 与 `SmartObjects` 共同构成 Unreal Engine 5.10 / 6.0 城市级人群与 AI 交通仿真的**路径拓扑 + 局部动力学避让 + 场景语义交互**三联闭环。

* **架构层级**：Layer 1 大规模人群与空间语义导航层（构建在 `MassEntity` 128 KiB SoA 内核与 `MassLOD` 变帧率调度之上）。
* **核心设计动机**：
  1. **用连续力驱动 CPA 避让替代线性规划 ORCA**：经源码逐行核实，`UMassMovingAvoidanceProcessor` **并未采用 ORCA 半平面线性规划**，而是采用面向缓存友好的**走廊圆-线前瞻转向 + 精确二次方程最近接近点（CPA）预测力 + 平方分离力 + Smoothstep 走廊边缘钳位 + 阻尼幽灵站立避让**流水线，对非合作障碍与窄缝挤出更具数值稳定性与视觉自然度。
  2. **用扁平车道图（`ZoneGraph`）替代高开销 NavMesh**：将道路与人行道编译为展平连续数组（`FZoneGraphStorage`）与 16 字节量化无栈包围体树（`FZoneGraphBVTree`），支持三次贝塞尔/Dubins 路口车道生成、$O(\log N)$ 弧长二分定位、路口开关态与等待区占座（`FCrowdWaitAreaData`）。
  3. **解耦场景交互点（`SmartObjects`）**：以抽象空间划分（2 级层次哈希网格 `USmartObjectHashGrid` 或 12 层八叉树 `USmartObjectOctree`）与车道注解（`USmartObjectZoneAnnotations`）索引海量交互槽位，支持**优先级抢占式预留状态机**（`Free` $\rightarrow$ `Claimed` $\rightarrow$ `Occupied`）及 `WorldConditions` 前置条件校验。

---

## 2. 代码架构与真实文件布局

### 2.1 UE 5.10 真实源码目录树

```text
[UE5.10] Engine/Plugins/AI/MassAI/Source/MassNavigation/
├── Public/
│   ├── Avoidance/MassAvoidanceFragments.h              # FMassMovingAvoidanceParameters / FMassGhostLocationFragment
│   └── MassNavigationUtils.h                           # Smooth(x)=x^2(3-2x) 与 2D 几何辅助
└── Private/
    ├── MassSteeringProcessors.cpp                      # UMassSteerToMoveTargetProcessor (前瞻与速度椭圆)
    └── MassAvoidanceProcessors.cpp                     # UMassMovingAvoidanceProcessor / StandingAvoidanceProcessor

[UE5.10] Engine/Plugins/AI/MassCrowd/Source/MassCrowd/
├── MassCrowd.Build.cs
├── Public/
│   ├── MassCrowdTypes.h                                # ECrowdLaneState / FCrowdWaitAreaData / FCrowdTrackingLaneData
│   ├── MassCrowdSubsystem.h                            # 路口车道状态锁、等待槽位 Acquire/Release 与密度掩码
│   ├── MassCrowdNavigationProcessor.h                  # 车道人数追踪信号与动态障碍封闭处理器
│   ├── MassCrowdFragments.h / MassCrowdSettings.h
│   ├── MassCrowdVisualizationProcessor.h / LODProcessor.h
│   └── Tasks/MassCrowdClaimWaitSlotTask.h              # StateTree 路口等待槽位认领任务
└── Private/
    ├── MassCrowdSubsystem.cpp / MassCrowdNavigationProcessor.cpp
    └── ZoneGraphCrowdLaneAnnotations.cpp               # 动态障碍扰动区与关闭车道注解

[UE5.10] Engine/Plugins/Runtime/ZoneGraph/Source/ZoneGraph/
├── ZoneGraph.Build.cs
├── Public/
│   ├── ZoneGraphTypes.h                                # FZoneGraphStorage / FZoneLaneData / FZoneLaneLinkData
│   ├── ZoneGraphBVTree.h                               # FZoneGraphBVNode (16B) & 无栈量化 FZoneGraphBVTree
│   ├── ZoneGraphQuery.h / ZoneGraphAStar.h             # CalculateLocationAlongLane / FindNearestLane / A*
│   └── ZoneShapeUtilities.h / BezierUtilities.h
└── Private/
    ├── ZoneGraphBVTree.cpp / ZoneGraphQuery.cpp        # Algo::UpperBound 弧长二分查询
    └── ZoneShapeUtilities.cpp                          # 样条展平、三次贝塞尔与 Dubins 圆-切线-圆路径

[UE5.10] Engine/Plugins/Runtime/SmartObjects/Source/SmartObjectsModule/
├── SmartObjectsModule.Build.cs
├── Public/
│   ├── SmartObjectSubsystem.h                          # 查找/入口校验/认领/使用/释放中枢
│   ├── SmartObjectRuntime.h                            # ESmartObjectSlotState / FSmartObjectRuntimeSlot / ClaimHandle
│   ├── SmartObjectDefinition.h                         # USmartObjectDefinition & USmartObjectBehaviorDefinition
│   ├── SmartObjectHashGrid.h / SmartObjectOctree.h     # THierarchicalHashGrid2D<2,4> 与 TOctree2(Depth=12)
│   └── Annotations/SmartObjectSlotEntranceAnnotation.h
└── Private/
    └── SmartObjectSubsystem.cpp / SmartObjectRuntime.cpp / SmartObjectHashGrid.cpp / SmartObjectOctree.cpp
```

### 2.2 核心源文件与职责索引

| 源码路径 | 核心类 / 结构体 | 关键工程职责 |
| --- | --- | --- |
| `[UE5.10] .../MassNavigation/Private/MassSteeringProcessors.cpp` | `UMassSteerToMoveTargetProcessor` | 走廊圆-线前瞻点计算、非对称椭圆方向速度缩放与目标驱动力 |
| `[UE5.10] .../MassNavigation/Private/MassAvoidanceProcessors.cpp` | `UMassMovingAvoidanceProcessor`、`UMassStandingAvoidanceProcessor` | High LOD 精确 CPA 预测避让、平方分离力、走廊边缘 Smoothstep 钳位与阻尼幽灵让路 |
| `[UE5.10] .../MassCrowd/Public/MassCrowdSubsystem.h` | `UMassCrowdSubsystem`、`FRegisteredCrowdLaneData`、`FCrowdWaitAreaData` | 维护每条车道的 `Opened`/`Closed` 开关态、在途人数、分流密度掩码与路口等待槽位 |
| `[UE5.10] .../ZoneGraph/Public/ZoneGraphTypes.h` | `FZoneGraphStorage`、`FZoneLaneData`、`FZoneLaneLinkData` | 全图车道点、切线、法向与单调累计弧长的扁平 SoA 数组存储 |
| `[UE5.10] .../ZoneGraph/Public/ZoneGraphBVTree.h` | `FZoneGraphBVTree`、`FZoneGraphBVNode` | 16 字节 16-bit 量化 AABB 节点，以负数 `Index` 编码无栈兄弟跳转偏移 |
| `[UE5.10] .../ZoneGraph/Private/ZoneShapeUtilities.cpp` | `TessellateSplineShape`、`TessellatePolygonShape`、`FDubinsPath` | 三次贝塞尔曲线自适应细分与路口 Dubins 弧路径（最多 8 次半径二分收缩） |
| `[UE5.10] .../SmartObjectsModule/Public/SmartObjectRuntime.h` | `FSmartObjectRuntimeSlot`、`FSmartObjectClaimHandle`、`ESmartObjectSlotState` | 交互槽位四态管理、高优先级抢占（`ClaimedPriority < ClaimPriority`）与失效回调 |
| `[UE5.10] .../SmartObjectsModule/Public/SmartObjectHashGrid.h` & `Octree.h` | `USmartObjectHashGrid`、`USmartObjectOctree` | 可替换空间索引，供 `USmartObjectSubsystem::FindSmartObjects` 区域候选检索 |

### 2.3 核心数据结构与内存 / 位布局

#### (1) `FZoneGraphBVNode`（严格 16 字节量化无栈 BVH 节点）

| 字节偏移 | 类型 | 字段 | 语义说明 |
| --- | --- | --- | --- |
| `+0..+5` | `uint16[3]` | `MinX, MinY, MinZ` | 相对 `Origin` 乘 `QuantizationScale` 量化至 `[0, 65534]` 的最小角点 |
| `+6..+11` | `uint16[3]` | `MaxX, MaxY, MaxZ` | 向上取整 `+1` 扩展的量化最大角点（保证保守无漏检） |
| `+12..+15` | `int32` | `Index` | `>= 0` 为叶子对应 Zone 下标；`< 0` 为内部节点，`-Index` 为跳过整棵子树的相对偏移步长 |

#### (2) `FMassMovingAvoidanceParameters` 源码默认常量表

| 参数名 | 默认值 | 物理含义 |
| --- | --- | --- |
| `ObstacleDetectionDistance` | `400` cm | `FNavigationObstacleHashGrid2D` 邻居检索半径（上限 24，按距截断最近 `MaxColliders = 6`） |
| `SeparationRadiusScale` / `ObstacleSeparationDistance` / `Stiffness` | `0.9` / `75` cm / `250` | 实体间即时分离半径缩放、缓冲距与刚度 $k_{\text{sep}}$ |
| `EnvironmentSeparationDistance` / `Stiffness` | `50` cm / `500` | 走廊边缘（最多 16 条线段）分离缓冲距与刚度 |
| `PredictiveAvoidanceTime` / `EnvironmentPredictiveAvoidanceTime` | `2.5` s / `1.0` s | 实体与环境预测时间视界 $T_{\text{horiz}}, T_{\text{env}}$ |
| `PredictiveAvoidanceRadiusScale` / `Distance` / `Stiffness` | `0.65` / `75` cm / `700` | 预测碰撞合并半径缩放、缓冲距与刚度 $k_{\text{pred}}$ |
| `EnvironmentPredictiveAvoidanceDistance` / `Stiffness` | `30` cm / `200` | 环境边缘射线-胶囊预测缓冲距与刚度 |
| `StandingObstacleAvoidanceScale` / `StaticObstacleClearanceScale` | `0.65` / `0.7` | 静止障碍权重系数 / 贴墙狭缝强制法线间隙系数 |
| `GhostVelocityDampingTime` / `GhostToTargetMaxDeviation` | `0.4` s / `80` cm | 站立避让 `FMassGhostLocationFragment` 阻尼时间常数与最大侧身偏离距 |

#### (3) `SmartObjects` 空间索引与槽位结构体参数

| 结构体 / 类 | 关键配置常量 / 字段 | 工程语义 |
| --- | --- | --- |
| `USmartObjectHashGrid` | `THierarchicalHashGrid2D<2, 4, FSmartObjectHandle>` | 2 层、每层步幅倍率 4 的 2D 层次空间哈希（适合城市场景平面分布） |
| `USmartObjectOctree` | `MaxElementsPerLeaf = 16`、`MinInclusiveElementsPerNode = 7`、`MaxNodeDepth = 12` | 3D 八叉树索引（适合多层立体建筑与大高差交互点） |
| `FSmartObjectRuntimeSlot` | `Offset (FVector3f)`、`Rotation (FRotator3f)`、`State (ESmartObjectSlotState)`、`ClaimedPriority`、`bSlotEnabled:1`、`bObjectEnabled:1`、`PreconditionState` | 运行时槽位状态 + `WorldCondition` 条件上下文 + `OnSlotInvalidatedDelegate` 抢占中止回调 |

---

## 3. 核心算法原理与数学公式

### 3.1 走廊前瞻转向与非对称椭圆速度缩放（`UMassSteerToMoveTargetProcessor`）

给定前瞻距离 $L = \max(1,\; T_{\text{lookahead}} \cdot v_{\text{desired}})$，临近目标时衰减为 $L_{\text{pred}} = L \cdot \text{clamp}(d_{\text{goal}} / L,\; 0,\; 1)$。沿目标走廊中心 $\mathbf{c}_{\text{target}}$ 与切向 $\hat{\mathbf{f}}_{\text{target}}$ 做圆-线求交计算前瞻点：

$$\text{SteerForward} = \sqrt{\max\left(0,\; L_{\text{pred}}^2 - \text{SidewaysOffset}^2\right)}$$

$$\mathbf{p}_{\text{steer}} = \mathbf{c}_{\text{target}} + \hat{\mathbf{f}}_{\text{target}} \cdot \text{clamp}\left(\text{ForwardOffset} + \text{SteerForward},\; 0,\; L_{\text{pred}}\right)$$

为避免行人横向急拐或倒退时保持全速滑步，`CalcDirectionalSpeedScale` 以当前朝向 $\hat{\mathbf{f}}$ 与左向 $\hat{\mathbf{l}}$ 构造非对称速度椭圆——侧向半轴 $A = 0.5$，前向半轴 $B = 1.0$（当转向方向 $\hat{\mathbf{s}}$ 指向背后时 $B = 0.25$）：

$$s_{\text{dir}} = \frac{A \cdot B}{\sqrt{A^2 \left(\hat{\mathbf{f}} \cdot \hat{\mathbf{s}}\right)^2 + B^2 \left(\hat{\mathbf{l}} \cdot \hat{\mathbf{s}}\right)^2}}$$

乘以抵达渐缓包络 $\sqrt{\max(\text{ArrivalFade},\; \text{NormalizedDistToSteerTarget})}$ 后，由比例控制器给出转向驱动力：

$$\mathbf{F}_{\text{goal}} = \frac{1}{T_{\text{react}}}\left(\mathbf{v}_{\text{steer}} - \mathbf{v}_{\text{desired}}\right)$$

### 3.2 精确 CPA 二次预测避让、平方分离与 Smoothstep 环境钳位（`UMassMovingAvoidanceProcessor`）

本处理器仅针对 High LOD 实体执行。记 2D 相对位置 $\mathbf{p}_{\text{rel}} = \mathbf{p}_a - \mathbf{p}_b$、相对速度 $\mathbf{v}_{\text{rel}} = \mathbf{v}_{\text{des},a} - \mathbf{v}_b$、预测合并半径 $R_{\text{tot}} = R_{\text{pred},a} + R_b$：

#### (1) 无分支统一最近接近时刻 $t_{\text{CPA}}$（`ComputeClosestPointOfApproach`）

$$A = \|\mathbf{v}_{\text{rel}}\|_2^2, \qquad B = \min\left(0,\; 2\langle \mathbf{v}_{\text{rel}}, \mathbf{p}_{\text{rel}} \rangle\right), \qquad C = \|\mathbf{p}_{\text{rel}}\|_2^2 - R_{\text{tot}}^2$$

$$t_{\text{CPA}} = \text{clamp}\left(\frac{-B - \sqrt{\max\left(0,\; B^2 - 4AC\right)}}{2A},\; 0,\; T_{\text{horiz}}\right)$$

当两轨迹未来相交（$B^2 - 4AC \ge 0$）时给出**首次相切碰撞时刻**；当擦肩而过（$B^2 - 4AC < 0$）时根号项被 $\max(0,\cdot)$ 归零，公式平滑坍缩为精确最近接近时刻 $-B/(2A)$，全程零分支。

#### (2) 实体间平方分离力与时间衰减预测力
即时侵入量 $\text{Pen}_{\text{sep}} = (R_{\text{sep},a} + R_b + d_{\text{sep}}) - \|\mathbf{p}_{\text{rel}}\|_2$ 与预测时刻 $\mathbf{p}_{\text{CPA}} = \mathbf{p}_{\text{rel}} + \mathbf{v}_{\text{rel}} t_{\text{CPA}}$ 处的侵入量 $\text{Pen}_{\text{avoid}} = (R_{\text{pred},a} + R_b + d_{\text{pred}}) - \|\mathbf{p}_{\text{CPA}}\|_2$ 分别施加平方弹性力：

$$\mathbf{F}_{\text{sep}} = \hat{\mathbf{n}}_{\text{sep}} \cdot k_{\text{sep}} \cdot \text{clamp}\left(\frac{\text{Pen}_{\text{sep}}}{d_{\text{sep}}},\; 0,\; 1\right)^2 \cdot s_{\text{stand}}$$

$$\mathbf{F}_{\text{avoid}} = \hat{\mathbf{n}}_{\text{CPA}} \cdot k_{\text{pred}} \cdot \text{clamp}\left(\frac{\text{Pen}_{\text{avoid}}}{d_{\text{pred}}},\; 0,\; 1\right)^2 \cdot \left(1 - \frac{t_{\text{CPA}}}{T_{\text{horiz}}}\right) \cdot s_{\text{stand}}$$

若静止障碍物与走廊墙壁形成的间隙不足以通过（$\text{Offset} - R_{\text{obs}} < 2 R_a \cdot 0.7$），将推离法线按迎头系数 $\max(0, -\langle \hat{\mathbf{n}}, \hat{\mathbf{v}}_{\text{rel}} \rangle)$ 混合至朝墙外的 `ForcedNormal`，防止窄缝卡死。

#### (3) 走廊边缘预测、Smoothstep 强拉回与幽灵站立避让
* 走廊边缘预测使用 2D 射线-胶囊求交（时间权重 $1 + (1 - t_{\text{CPA}}/T_{\text{env}})^2$）；边缘即时分离使用三次 Smoothstep：
  $$\text{Smooth}(x) = x^2 (3 - 2x)$$
  若行人被人群挤到车道边界外侧超过 $0.25 R_a$，强行将分离倍率抬升至 `SeparationMag = 10.0` 拉回走廊。
* 静止行人由 `UMassStandingAvoidanceProcessor` 以 `FMath::ExponentialSmoothingApprox`（时间常数 `0.4 s`）驱动虚拟目标 `FMassGhostLocationFragment`（最大偏离锚点 `80 cm`），对迎面来人构造长度 `3.0 * R * DirectionScale` 的前向个人空间胶囊主动侧身让路。
* `UMassApplyForceProcessor` $\rightarrow$ `UMassApplyMovementProcessor` 钳位步长 $\Delta t = \min(0.1,\; \Delta t_{\text{world}})$ 执行半隐式欧拉积分：
  $$\mathbf{v}_{\text{des}} \leftarrow \text{clamp}\left(\mathbf{v}_{\text{des}} + \mathbf{F}\Delta t,\; v_{\max}\right), \qquad \mathbf{p} \leftarrow \mathbf{p} + \mathbf{v}\Delta t$$

### 3.3 `ZoneGraph` 三次贝塞尔解析包围盒、Dubins 路口圆弧与 $O(\log N)$ 弧长定位

#### (1) 三次贝塞尔极值包围盒与自适应细分（`UE::CubicBezier`）
对控制点 $(P_0, P_1, P_2, P_3)$，无需采样即可逐轴求解一阶导数二次方程 $A t^2 + B t + C = 0$ 在 $(0, 1)$ 内的实根得到紧致 AABB：

$$A = -3P_0 + 9P_1 - 9P_2 + 3P_3, \qquad B = 6P_0 - 12P_1 + 6P_2, \qquad C = 3(P_1 - P_0)$$

自适应中点细分（默认最大递归深度 `MaxLevel = 6`，单跨最多 64 段）计算 $P_1 - P_0$ 与 $P_2 - P_0$ 到弦方向 $\hat{\mathbf{d}} = \widehat{P_3 - P_0}$ 的垂直距离平方，均小于 $\text{Tolerance}^2$ 时立即停止细分。

#### (2) 多边形交叉口路由（`TessellatePolygonShape`）
* `Bezier` 路由：沿进出槽口切线取句柄长 $\text{TangentLength} = \frac{1}{3}\|P_{\text{dest}} - P_{\text{src}}\|_2$ 拼接光滑三次贝塞尔；
* `Arcs` 路由：计算 2D **Dubins 圆-切线段-圆路径**（`FDubinsPath`）；若转向圆重叠则最多执行 **8 次二分半径收缩**确保几何有效；圆弧按弦高误差 $\text{Tol}$ 确定细分段数：

$$N_{\text{div}} = \left\lceil \frac{|\Delta\theta|}{\arccos\left(1 - \text{Tol} / R\right)} \right\rceil$$

#### (3) 无栈 BVH 查询与 $O(\log N)$ 弧长参数化定位
* **无栈量化遍历**（`FZoneGraphBVTree::Query`）：将世界查询框量化为 `QueryBounds`，从 `NodeIndex = 0` 单循环向前扫描——命中叶子即回调，内部节点不重叠则直接跳过整棵子树（`NodeIndex += -Node.Index`），零递归栈开销、100% 顺序缓存预取。
* **弧长二分定位**（`ZoneGraphQuery.cpp::CalculateLocationAlongLane`）：在单调累计弧长切片 `LanePointProgressions[PointsBegin..PointsEnd]` 上执行 `Seg = Algo::UpperBound(..., Distance) - 1`，再按段内归一化比例对 `LanePoints`、`LaneTangentVectors` 与 `LaneUpVectors` 做一次线性插值即得完整车道位姿，复杂度 $O(\log N)$。

---

## 4. 运行逻辑与执行流

### 4.1 MassCrowd 单帧导航—避让—运动执行流水线

```mermaid
flowchart LR
  subgraph PRE["路径与空间语义输入"]
    ZG["ZoneGraph\nFZoneGraphBVTree + O(logN) 弧长"]
    SO["SmartObjects\nHashGrid / Octree + LaneAnnotations"]
    CR["UMassCrowdSubsystem\n路口 Opened/Closed + WaitArea 槽位"]
  end

  subgraph PIPE["MassEntity 并行处理器链 (受 MassLOD 变帧率门控)"]
    PF["UMassZoneGraphPathFollowProcessor\n推进 ProgressDistance + 发射 CurrentLaneChanged"]
    STEER["UMassSteerToMoveTargetProcessor\n圆线前瞻 + 椭圆方向速度缩放"]
    MAVOID["UMassMovingAvoidanceProcessor (仅 High LOD)\nHashGrid2D(Max 6) + 精确 CPA + 平方分离 + Smoothstep"]
    SAVOID["UMassStandingAvoidanceProcessor\nGhostLocation (0.4s 阻尼 / 80cm 偏离)"]
    MOVE["MassApplyForce -> MassApplyMovement\n半隐式欧拉积分 (dt <= 0.1s)"]
    DYN["UMassCrowdDynamicObstacleProcessor\n低速静止障碍 -> ZoneGraphObstacleDisturbanceArea"]
  end

  ZG --> PF
  SO -->|"CandidatesFinder -> StateTree"| PF
  CR -->|"WaitDistance / ClaimWaitSlot"| PF
  PF --> STEER --> MAVOID --> SAVOID --> MOVE
  MOVE -->|"刷新 ObstacleHashGrid2D"| MAVOID
  MOVE --> DYN -->|"动态封闭受阻车道"| ZG
  PF -.->|"CurrentLaneChanged 信号"| CR
```

### 4.2 SmartObjects 槽位预留、优先级抢占与交互状态机

`USmartObjectSubsystem` 通过 `FindSmartObjects`（先查 `USmartObjectHashGrid` / `USmartObjectOctree`，再按 `FSmartObjectRequestFilter` 与 `WorldConditions` 过滤并剔除 Mass 实体的 `FMRUSlotsFragment` 最近用过槽位）找到候选，经 `FindEntranceLocationForSlot` 执行「导航投影 $\rightarrow$ 地表射线 $\rightarrow$ 过渡轨迹胶囊碰撞 $\rightarrow$ 入口/槽位重叠」五步校验后进入预留状态机：

```mermaid
stateDiagram-v2
  [*] --> Free: 注册 SmartObject 实例 (bSlotEnabled & bObjectEnabled)
  Free --> Claimed: Claim(User, Priority) 返回 FSmartObjectClaimHandle
  Claimed --> Claimed: 高优先级抢占 (NewPriority > ClaimedPriority) 触发 OnSlotInvalidatedDelegate
  Claimed --> Occupied: Use(ClaimHandle) 获取 BehaviorDefinition (不可抢占)
  Claimed --> Free: Release(ClaimHandle) 取消前往
  Occupied --> Free: Release(ClaimHandle) 交互完成或中止
  Free --> Invalid: Unregister / 所在 WorldPartition Cell 卸载
  Claimed --> Invalid: 禁用或卸载触发 OnSlotInvalidatedDelegate
  Occupied --> Invalid: 禁用或卸载强制中止交互
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 模块依赖（`.Build.cs` 核实）

| 模块 | `PublicDependencyModuleNames` | `PrivateDependencyModuleNames` |
| --- | --- | --- |
| **`MassCrowd`**（`Engine/Plugins/AI/MassCrowd/Source/MassCrowd/MassCrowd.Build.cs`） | `AIModule`、`MassCore`、`MassEntity`、`Core`、`CoreUObject`、`Engine`、`MassActors`、`MassCommon`、`MassLOD`、`MassMovement`、`MassNavigation`、`MassZoneGraphNavigation`、`MassNetwork`、`MassReplication`、`MassAIReplication`、`MassSignals`、`MassSimulation`、`MassSpawner`、`MassRepresentation`、`MassAIBehavior`、`NetCore`、`StateTreeModule`、`ZoneGraph`、`ZoneGraphAnnotations`、`ZoneGraphDebug` | — |
| **`ZoneGraph`**（`Engine/Plugins/Runtime/ZoneGraph/Source/ZoneGraph/ZoneGraph.Build.cs`） | `Core`、`CoreUObject`、`Engine`、`RHI`、`RenderCore`、`DeveloperSettings`、`MassCore`、`MassEntity` | Editor 下追加 `EditorFramework`、`UnrealEd` |
| **`SmartObjectsModule`**（`Engine/Plugins/Runtime/SmartObjects/Source/SmartObjectsModule/SmartObjectsModule.Build.cs`） | `Core`、`CoreUObject`、`DeveloperSettings`、`Engine`、`AIModule`、`GameplayTags`、`GameplayAbilities`、`RHI`、`WorldConditions`、`NavigationSystem`、`TargetingSystem`、`PropertyBindingUtils`、`MassCore`、`MassEntity` | `RenderCore`、`InputCore`；Editor 下追加 `UnrealEd`、`BlueprintGraph` |

### 5.2 跨线程与跨模块同步边界

| 交互边界 | 同步机制与契约不变量 |
| --- | --- |
| **避让邻居读（`IndirectFragments`）** | `FNavigationObstacleHashGrid2D` 在 `Avoidance` 组之前由位置更新处理器一次性写完；`UMassMovingAvoidanceProcessor` 并发只读网格并向 `FMassProcessorDependencySolver` 声明为 `IndirectFragments`（禁止构型不交裁剪），杜绝写-读竞争。 |
| **车道切换与路口锁信号** | `UMassZoneGraphPathFollowProcessor` 在并行块内不直接写 `UMassCrowdSubsystem` 计数表，而是向 `UMassSignalSubsystem` 发送 `UE::Mass::Signals::CurrentLaneChanged` 延迟信号，由 `UMassCrowdLaneTrackingSignalProcessor` 集中更新 `FCrowdTrackingLaneData::NumEntitiesOnLane` 与路口状态。 |
| **动态障碍反馈闭环** | `UMassCrowdDynamicObstacleProcessor` 检测到动态障碍持续低速（`CurrentSpeed < ObstacleStoppingSpeedTolerance` 超 `ObstacleTimeToStop`）时，向 `UZoneGraphAnnotationSubsystem` 投递 `FZoneGraphObstacleDisturbanceArea`，在下一帧统一刷新受影响车道的封闭 Tag。 |
| **`SmartObjects` 并发访问保护** | `USmartObjectSubsystem` 通过 `UE_MT_DECLARE_RW_ACCESS_DETECTOR` 与可选编译锁 `WITH_SMARTOBJECT_MT_INSTANCE_LOCK`（默认 `0`）保护槽位状态；Mass 侧由 `UMassSmartObjectCandidatesFinderProcessor` 在 `Behavior` 组之前批量完成空间/车道候选检索，并以 `FMassSmartObjectCompletedRequestTag` + 信号唤醒 StateTree。 |
| **NRE 对应模块** | [`engine-runtime`](../../modules/engine-runtime.md)、[`engine-world`](../../modules/engine-world.md) — 适合将 16B 无栈量化 BVH 车道图、无分支 CPA 二次避让与优先级槽位状态机直接迁移至本引擎的 Rust 人群仿真子系统。 |

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 核实表

| CVar 名称 | 默认语义 / 所属模块 | 所属源文件 | 作用说明 |
| --- | --- | --- | --- |
| `ai.mass.avoidance.EnableEnvironmentAvoidance` | `true`（Cheat） | `MassAvoidanceProcessors.cpp` | 开关走廊边缘预测与 Smoothstep 分离力 |
| `ai.mass.avoidance.UseAdjacentCorridors` | `true`（Cheat） | `MassAvoidanceProcessors.cpp` | 是否将相邻同向车道宽度并入有效走廊边界 |
| `ai.mass.avoidance.EnableSettingsForExtendingColliders` | `true`（Cheat） | `MassAvoidanceProcessors.cpp` | 开关双圆胶囊（Pill）扩展障碍物的专用避让参数 |
| `ai.mass.CrowdForceFillIntersections` | `false` | `MassCrowdSubsystem.cpp` | 强制填满交叉口等待槽位用于拥堵压力测试 |
| `Mass.CrowdTurnOffVisualization` | `0` | `MassCrowdVisualizationLODProcessor.cpp` | 全局关闭人群表现层渲染以便隔离仿真开销 |
| `ai.debug.zonegraph.DisplayZoneBVTree` | `false` | `ZoneGraphRenderingComponent.cpp` | 可视化绘制 16-bit 量化 `FZoneGraphBVTree` 节点层次 |
| `ai.debug.zonegraph.generation.RemoveOverlap` | `true` | `ZoneShapeUtilities.cpp` | 多边形路口构建时剔除重叠冗余连接车道 |
| `ai.debug.zonegraph.generation.RemoveSameDestination` | `true` | `ZoneShapeUtilities.cpp` | 裁剪合并到同一目标出口的多余交叉口车道 |

### 6.2 编译特性宏与关键源码锚点

* `WITH_SMARTOBJECT_MT_INSTANCE_LOCK`（`SmartObjectSubsystem.h:16`，默认 `0`）：设为 `1` 时为 `USmartObjectSubsystem` 实例槽位访问启用 `FTransactionallySafeCriticalSection` 事务安全锁。
* **关键核实锚点**：
  * `[UE5.10] Engine/Plugins/AI/MassAI/Source/MassNavigation/Private/MassAvoidanceProcessors.cpp`（`ComputeClosestPointOfApproach`、`UMassMovingAvoidanceProcessor`、`UMassStandingAvoidanceProcessor`）
  * `[UE5.10] Engine/Plugins/AI/MassCrowd/Source/MassCrowd/Public/MassCrowdTypes.h` & `MassCrowdSubsystem.h`（`ECrowdLaneState`、`FCrowdWaitAreaData`、`AcquireWaitingSlot`）
  * `[UE5.10] Engine/Plugins/Runtime/ZoneGraph/Source/ZoneGraph/Public/ZoneGraphBVTree.h`（16B `FZoneGraphBVNode` 与无栈 `Query` L13–L140）
  * `[UE5.10] Engine/Plugins/Runtime/ZoneGraph/Source/ZoneGraph/Public/ZoneGraphTypes.h`（`FZoneGraphStorage` 扁平数组 L693–L742）
  * `[UE5.10] Engine/Plugins/Runtime/SmartObjects/Source/SmartObjectsModule/Public/SmartObjectRuntime.h`（`ESmartObjectSlotState`、`FSmartObjectRuntimeSlot::CanBeClaimed` L23–L243）
  * `[UE5.10] Engine/Plugins/Runtime/SmartObjects/Source/SmartObjectsModule/Public/SmartObjectHashGrid.h` & `SmartObjectOctree.h`（2 级哈希网格与 12 层八叉树配置）
