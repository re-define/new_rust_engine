# 虚幻物理源码导读，从组件到 Chaos 再回到骨骼

[物理基础](physics-basics.md) · [虚幻动画](unreal-animation.md) · [Rust 物理](physics.md) · [统一时钟](engine-time.md)

本篇使用本地开发树 `e9e1a53c0`，`Build.version` 为 5.10.0、Changelist 0。Epic 5.9 的[物理概览](https://dev.epicgames.com/documentation/en-us/unreal-engine/physics-in-unreal-engine)用于理解公开功能。行号对应本地源码，实验是建议的调试过程，未运行 UE 编辑器。

为了便于定位，以下三个前缀都从 `Engine/Source/Runtime/` 起算。

| 前缀 | 目录 | 主要职责 |
| --- | --- | --- |
| E | `Engine/Private` | World、组件、刚体、关节、骨骼和游戏事件 |
| P | `PhysicsCore/Private` | 物理场景、时间配置、派发和同步 |
| C | `Experimental/Chaos/Private` | 输入输出交换、求解器、粒子、接触和约束 |

## 第一遍，箱子为什么能落地

给一个有简单碰撞形状的组件开启模拟。在这条链上记录组件、刚体实例、物理代理和求解粒子的对应关系。

| 层次 | 读法 |
| --- | --- |
| 组件和形状 | `UBodySetup` 描述可复用的碰撞形状和烘焙数据。组件上的 `FBodyInstance` 保存本次实例的材料、过滤、运行属性与物理对象关联 |
| 创建和控制 | `E/PhysicsEngine/BodyInstance.cpp` 的 `InitBody` 1756、`SetBodyTransform` 2769、`AddForce` 3777、`AddImpulse` 3888。先看输入单位、是否允许子步、是否直接指定速度变化，再继续追踪接口 |
| 注册 | `C/PBDRigidsSolver.cpp`，`FPBDRigidsSolver::RegisterObject` 821 起有多个代理重载。辨认单刚体路径，跟踪代理何时进入求解器 |
| 模拟 | 从 World 的物理 Tick 到求解器的每一步。求解侧处理粒子、几何与约束，可与游戏侧组件更新处于不同时间 |
| 回传 | `E/PhysicsEngine/Experimental/PhysScene_Chaos.cpp`，`OnSyncBodies` 2528，搜索 `PullPhysicsStateForEachDirtyProxy_External`。留意变化代理的分派及之后的组件更新 |

同一碰撞形状被多个组件复用时，每个箱子仍需自己的位置和速度。切换模拟、删除或重新注册组件时，旧代理与新对象的生存期要分开。这个边界对应 Rust 侧的碰撞资产、`PhysicsBindings` 和后端实体映射。

## 第二遍，World 何时允许读取结果

```mermaid
sequenceDiagram
    participant W as UWorld 和组件
    participant S as ChaosScene
    participant C as Solver 与 Evolution
    W->>W: PrePhysics 确定本轮目标
    W->>S: StartPhysics / StartFrame
    S->>C: AdvanceAndDispatch_External
    par 可重叠工作
        W->>W: DuringPhysics
    and 求解任务
        C->>C: 输入、积分、检测、约束、输出
    end
    W->>S: EndPhysics 等待所需完成事件
    C-->>S: 已发布的 Pull 数据
    S-->>W: 同步刚体与事件
    W->>W: PostPhysics 读取已同步结果
```

1. 在 `E/LevelTick.cpp` 的 `UWorld::Tick` 1505 和 1753～1781 查看 `TG_PrePhysics`、`TG_StartPhysics`、`TG_DuringPhysics`、`TG_EndPhysics` 和 `TG_PostPhysics`。DuringPhysics 允许继续调度，依赖本轮结果的组件应选择合适的组和前置依赖。[Epic 的 Tick 组说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/actor-ticking-in-unreal-engine)给出使用场景。
2. `E/PhysicsEngine/PhysLevel.cpp` 214～293 负责设置本帧物理参数、启动和结束。结束 Tick 读取完成事件。如果工作尚未结束，可把 `FinishPhysicsSim` 挂到依赖链上，当前 Tick 的完成也受它约束。
3. `P/ChaosScene.cpp` 的 `SetUpForFrame` 333、`StartFrame` 365 处理帧时间上限、子步参数和 Solver 派发。`E/PhysicsEngine/Experimental/PhysScene_Chaos.cpp` 的 `OnStartFrame` 2348 会处理延迟更新的骨骼运动学目标和物理前回调。
4. 回到 `P/ChaosScene.cpp` 的 `EndFrame` 506。检查完成条件、同步发生变化的刚体、事件和查询材质。开启固定异步步长时，呈现结果的时间和外部游戏帧时间可能不同。不能直接把 UE 这条路径标成 Rust 的固定 N−1 查询协议。

## 第三遍，时间和数据如何穿过线程

`C/Chaos/Framework/PhysicsSolverBase.cpp` 的 `AdvanceAndDispatch_External` 586 是最值得单步走的函数。先记下 `InDt`、暂停后的时间、`InternalDt` 和 `NumSteps`。

| 条件 | 正常推进时的计算 | 检查点 |
| --- | --- | --- |
| 使用固定步长 | 把经过的时间加到余量中，按 `AsyncDt` 向下取整并扣除整步 | 小帧可能没有整步。`InDt == 0` 在该分支还有专用刷新路径 |
| 非固定步长且启用拆步 | 按最大步长向上取整。未超限时等分，超限时限制步数并取最大步长 | 达到上限后不能再假设完整帧时间都进入模拟 |
| 其他路径 | 通常按输入步长推进 | 仍受前面的时间限制、暂停、任务积压和求解配置影响 |

在 25 ms 输入、固定步长 10 ms、初始余量为零的教学条件下，第一种情况产生两步并留下 5 ms。第二种情况若单步上限 10 ms 且最多允许三步，会产生三步，每步约 8.33 ms。两种方式都会产生多步，下一帧的时间状态不同。参阅 [Epic 的物理子步说明](https://dev.epicgames.com/documentation/en-us/unreal-engine/physics-sub-stepping-in-unreal-engine)。

`C/PBDRigidsSolver.cpp` 的 `PushPhysicsState` 1610 收集外部输入。`C/Chaos/ChaosMarshallingManager.cpp` 的 `Step_External` 73 给子步记录外部时间戳、内部步号、在本批次的位置和总步数，后续步用 `CopySubstepData` 继承相应数据。回到 `PhysicsSolverBase.cpp` 663～744，跟踪输入处理、可选回调、推进及回滚任务之间的依赖。任务次序有配置分支。

求解器内部从 `ProcessPushedData_Internal` 2011 和 `AdvanceSolverBy` 1537 继续。`AdvanceOneTimeStepTask` 约 592 行进入 Evolution，约 651 行调用 `CompleteSceneSimulation`。`BufferPhysicsResults` 3073 等路径准备输出。`FinalizePullData_Internal` 为结果附上已消费的外部时间戳、模拟起止时间，再交给外部读取。学习这一段时，建议同时记录“提交帧、内部步号、结果覆盖时间”三个量。

## 第四遍，拆开一次刚体求解

主线在 `C/Chaos/PBDRigidsEvolutionGBF.cpp` 的 `FPBDRigidsEvolutionGBF::AdvanceOneTimeStepImpl` 533。下表按主要调用归组，调试绘制、回滚、缓存和不同配置下的可选分支已省略。

| 行号 | 阶段 | 用箱子观察 |
| --- | --- | --- |
| 579～618 | `Integrate`、`ApplyKinematicTargets`、更新约束状态及空间加速结构 | 重力如何改变预测位置？若地面换成运动平台，目标在何处插入？ |
| 637～661 | 宽相、可选中相修改、窄相和检测后回调 | 包围盒候选何时变成有效接触？ |
| 666～695 | 关节相关碰撞处理、碰撞修改和 CCD | 哪些接触会被过滤或修正？高速小物体何时处理连续碰撞？ |
| 701～741 | `CreateConstraintGraph`、`CreateIslands`、`BuildGroups` | 接触和关节把哪些刚体连接起来？哪些组可以独立处理？ |
| 749～775 | `IslandGroupManager.Solve`、CCD 投影和求解后回调 | 看求解前后速度、约束误差和接触响应 |
| 805～844 | 睡眠、禁用、聚类、回滚记录、位置提交和探测 | 刚体何时停止持续更新，何时将新位置写回？ |

这里的约束图每步受空间接触和关节影响。World 系统图则声明计算阶段之间的读写依赖。两种图可以用相似的调度和观测工具，图的节点、更新频率及依赖含义各不相同。

## 查询是另一条入口

`E/Collision/WorldCollision.cpp` 的 `LineTraceSingleByChannel` 130、`SweepSingleByChannel` 164 和 `OverlapMultiByChannel` 204 适合对比。同文件的 Sweep 路径还会处理接近零大小的形状。继续到 `E/Collision/SceneQuery.cpp`，看 `FGenericPhysicsInterface::RaycastSingle` 956、`GeomSweepSingle` 1034，以及内部查询上下文。查询要指定世界、形状、忽略对象、通道与响应过滤。

对照实验可以把一个盒子先设成只参与查询，再改为只参与模拟，最后启用两者。分别记录射线命中和一个动态球是否得到支撑。这样能分清“角色探测不到地面”和“刚体没有接触响应”。阅读跨引擎命中数据时注意字段单位，Rust 的射线 `toi` 直接给米，扫掠给比例。不要把所有接口里的时间或距离字段直接互换。

## 第五遍，前臂怎样被动画和物理共同控制

1. **创建刚体**。`E/SkeletalMeshComponentPhysics.cpp` 的 `InitArticulated` 827、`InstantiatePhysicsAsset` 920、`InstantiatePhysicsAssetBodies_Internal` 1001 和 `InstantiatePhysicsAsset_Internal` 1095 把 Physics Asset 的刚体设置按骨名映射，为组件创建刚体实例，再处理约束模板。可在 [Physics Asset Editor](https://dev.epicgames.com/documentation/en-us/unreal-engine/physics-asset-editor-in-unreal-engine) 对照检查形状和锚点。
2. **动画提供目标**。`E/Components/SkeletalMeshComponent.cpp` 3348～3371 和 `E/PhysicsEngine/PhysAnim.cpp` 的 `UpdateKinematicBonesToAnim` 540 处理运动学骨骼。允许延迟更新时，继续追到场景开步前的 `UpdateKinematicsOnDeferredSkelMeshes`。
3. **可选的物理动画驱动**。`E/PhysicsEngine/PhysicalAnimationComponent.cpp` 的 `UpdateTargetActors` 284 计算目标并设置运动学目标或传送，`TickComponent` 368 触发更新。随后读 `SetMotorStrength` 的位置、速度、方向和角速度参数。驱动强度会改变模拟本身。
4. **物理写回显示**。`E/SkeletalMeshComponentPhysics.cpp` 的 `EndPhysicsTickComponent` 3420 检查刚体同步和混合条件。`E/PhysicsEngine/PhysAnim.cpp` 的 `BlendInPhysicsInternal` 422 可安排并行混合。`PerformBlendPhysicsBones` 147 将物理变换转换到适合骨骼层级混合的空间，根据权重混合，再重建组件空间。`FinalizeAnimationUpdate` 470 完成后续更新。参阅 [Epic 物理驱动动画示例](https://dev.epicgames.com/documentation/en-us/unreal-engine/physics-driven-animation-in-unreal-engine)。

实验时先固定动画，逐步改变前臂的显示混合权重，再固定权重改变驱动刚度。第一轮看最终显示和刚体位置的差，第二轮看实际刚体追目标的滞后与振荡。若把两种权重一起改，难以判断是显示混合还是求解器响应造成的变化。

### 手肘为什么会被多转一次

画一条仅绕 Z 旋转的父子链。上臂世界角为 30°，动画给前臂的局部角为 20°，所以动画预测前臂世界角为 50°。此时物理解算出前臂世界角为 80°。为便于手算，假设关节与刚体轴对齐，父级保持不动，没有非均匀缩放。

| 要算的量 | 运算 | 结果 |
| --- | --- | --- |
| 物理结果相对父级的角度 | 80° − 30° | 50° |
| 权重 0.5 时前臂的局部角度 | 20° 与 50° 取中点 | 35° |
| 恢复到世界的显示角度 | 30° + 35° | 65° |

如果把世界 80° 和局部 20° 直接混合，再叠加上臂 30°，显示就会得到 80°。看起来像“混合权重没有效果”。换一个父级角度再试，误差就暴露了。三维情况下要用相对变换，不能直接减欧拉角。

在本地 `E/PhysicsEngine/PhysAnim.cpp` 第 304～316 行先确认实际 `PhysicsBlendWeight`。`bBlendPhysics` 会影响权重，物理已禁用的实例还会把它归零。第 324～347 行依次观察父级世界变换、`PhysTM.GetRelativeTransform(ParentWorldTM)` 和写回骨空间的混合。随后检查显示网格使用的是哪次定稿结果。

### 只改一个开关的对照实验

1. **先固定目标**。让前臂在静止姿态下受重力，打开碰撞体与骨骼显示。比较刚体轴、骨骼轴和关节锚点。若绑定时就有常量偏移，先核对 Physics Asset 和参考姿态。
2. **只变显示混合**。在允许分体权重生效的配置下，保持同一物理记录，分别以 0、0.5、1 做一次显示混合。分别记录目标、模拟、显示三组角度。用同一份模拟记录可以排除下一步物理反馈的影响。
3. **只变驱动**。固定显示权重，改动一个驱动参数，记录达到目标的时间、越过目标的最大角度和稳定后的差。可以对照[单轴弹簧的手算](physics-basics.md#用一根弹簧理解驱动和混合)理解刚度与阻尼。
4. **换成运动平台**。在 PrePhysics 记录目标，在 PostPhysics 记录已同步位姿，再在骨骼定稿后记录显示结果。三个记录要带帧号和可取得的求解时间。若目标与模拟总差一段近似恒定距离，先用速度乘时间差估计。例如以 3 m/s 移动时，一次 60 Hz 步就对应 5 cm。

## 如何用这些知识审查 Rust 引擎

| UE 中的观察点 | Rust 当前实现 | 可以验证的改进 |
| --- | --- | --- |
| 外部时间戳和内部步号 | [PhysicsStamp](../crates/engine-physics/src/backend.rs)记录来源帧、累计步号、步数和插值权重，已有暂停与单步 | 分开记录移动开始及帧末的查询步号，参阅[异步等待与采样时间](animation-physics-sync.md#异步-chaos-到底等哪一步) |
| 刚体兼有查询和模拟设置 | [碰撞代理与过滤](../crates/engine-runtime/src/simulation/bodies.rs)以刚体和组为主 | 若玩法需要，先写只查询、只模拟、两者兼有的行为测试，再扩展组件 |
| 运动学目标与物理姿态回写 | [PhysicalPose](../crates/engine-runtime/src/physical.rs)用上一轮刚体位姿和本轮动画目标 | 将目标生成、驱动参数、最终显示权重各自计时和可视化 |
| 求解器独立约束岛 | [Rapier 后端](../crates/engine-physics/src/rapier_backend.rs)内部管理岛和接触 | 先记录活动体、接触对、关节和查询重建原因，避免将每个接触都变成一个 World 系统 |

```powershell
$src = 'D:\resource\code\UnrealEngine\Engine\Source\Runtime'
rg -n 'StartPhysicsSim|FinishPhysicsSim|GetCompletionEvents' "$src\Engine\Private\PhysicsEngine\PhysLevel.cpp"
rg -n 'AdvanceAndDispatch_External|AccumulatedTime' "$src\Experimental\Chaos\Private\Chaos\Framework\PhysicsSolverBase.cpp"
rg -n 'AdvanceOneTimeStepImpl|RunBroadPhase|RunNarrowPhase|CreateIslands|IslandGroupManager.Solve' "$src\Experimental\Chaos\Private\Chaos\PBDRigidsEvolutionGBF.cpp"
```
