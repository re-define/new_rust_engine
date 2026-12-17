# engine-physics · 同步查询和异步刚体模拟

[模块索引](../modules.md) · [包清单](../../crates/engine-physics/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [物理基础](../physics-basics.md)

机器人准备跨上升降平台，旁边有一只正在掉落的箱子。平台的位置由场景给出，机器人这一刻就得知道脚能否踩到它。箱子撞地后的反弹取决于一次完整的刚体求解。引擎把这两类工作分开，让运动控制能在当前帧查到新平台，同时允许求解器在另一条线程上工作。

## 两份世界怎样共享输入

| 对象 | 写入时机 | 谁使用 |
| --- | --- | --- |
| [QueryWorld](../../crates/engine-physics/src/query.rs#L51) | 当前输入同步时增删和移动代理，完成的刚体结果到达后再导入动态体 | 游戏侧的射线、重叠测试、胶囊扫掠与支撑查询 |
| [RapierBackend](../../crates/engine-physics/src/rapier_backend.rs#L113) | 求解线程收到批次后同步刚体、碰撞体、关节和目标 | 固定步碰撞检测、约束求解、接触和触发事件 |
| [PhysicsOutputBuffer](../../crates/engine-physics/src/backend.rs#L150) | 求解结束写出动态状态、前一姿态与事件，并携带提交时的步计划 | 运行时写回、接触反馈与显示插值 |

两份世界会读到同一批[物理输入](../../crates/engine-physics/src/backend.rs#L108)。静态路面由场景定义，运动学平台接受目标，动态箱子由求解器积分。角色的意图、跳跃和翻越由[Mover](engine-mover.md)决定，角色代理向其他系统提供形状和位置。

## 一帧中谁在什么时候写

```mermaid
flowchart TD
    P["此前提交的求解结果"] --> R["接收、导入动态体、归并接触"]
    R --> W["写回 World 并整理本帧编辑"]
    W --> Q["同步场景查询树"]
    Q --> M["Mover 读取各子步视图"]
    M --> C["统一发布角色胶囊和后续骨骼编辑"]
    C --> S["把输入提交给求解线程"]
    S --> N["后续接收点取得输出"]
```

1. [接收与反馈](../../crates/engine-runtime/src/runtime/physics.rs#L152)在有在途批次时取结果。[sync_dynamics](../../crates/engine-physics/src/query.rs#L238)只导入已完成的动态状态，保持当前静态和运动学编辑。结果的显示插值另算。
2. [绑定与同步](../../crates/engine-runtime/src/runtime/physics.rs#L180)把当前分区、实体和资产变更送入查询树。[sync_inputs](../../crates/engine-physics/src/query.rs#L115)先清理旧的中间样本和移除对象，必要时变更局部原点，再登记新代理、骨骼归属与触发区域，应用形状、目标与传送。没有固定步也能更新。
3. 同一轮移动查询共享不可变视图。[增量同步](../../crates/engine-runtime/src/runtime/physics.rs#L195)只发布上次游标后产生的编辑，避免再播一次整帧输入。因此同一批的后一个角色不会因工作线程先后，碰巧读到另一个角色半步的新位置。
4. [提交](../../crates/engine-physics/src/thread.rs#L78)把输入交给物理线程，一次只允许一批在途。下一次[收取](../../crates/engine-physics/src/thread.rs#L96)可能等待求解完成。单步调试有[额外同步](../../crates/engine-runtime/src/runtime/physics.rs#L262)，提交后马上接收、刷新动态位姿，已经执行过的移动和动画不会倒回重算。

因此“查询同步”指在明确的发布点读到确定的场景状态。移动平台和新加载墙体可以在本帧生效，动态体仍以最近一次交付为准。若帧耗时在接收处突然升高，应查上一批求解何时完成。

## 查询索引与时间

[代理索引](../../crates/engine-physics/src/query.rs#L51)用实体身份查稠密代理，用包围体树剪掉不相交的对象。删除时尾项可能补入空槽，映射和树叶都要更新。修改过的叶重新拟合和整理。[局部原点](../../crates/engine-physics/src/geometry.rs#L37)在相机远离时按水平格移动，双精度世界点先减原点再进入单精度碰撞计算。

**平台跨两个固定步移动。** 若只在查询树里放末端位置，第一步站在中途的角色会错过平台。这里让粗筛包围盒覆盖中间样本与末端位置，精查时由 [at_substep](../../crates/engine-physics/src/query.rs#L267) 选择对应姿态。查询接口从零开始编号，[插值函数](../../crates/engine-physics/src/geometry.rs#L57)按已经走了几步计算目标。常规视图取末态。传送按位置跳变处理，不为角色虚构沿途的支撑。

| 查询 | 怎么读结果 |
| --- | --- |
| [raycast](../../crates/engine-physics/src/query.rs#L325) | 把方向归一化，`toi` 表示沿射线的距离。适合测高度和定位表面 |
| [sweep_capsule](../../crates/engine-physics/src/query.rs#L385) | 沿给定的整段位移扫掠，`toi` 是允许推进的比例。半高不为正时使用球体，返回见证点和法线 |
| [overlap_sphere](../../crates/engine-physics/src/query.rs#L353) | 先找相交包围体，再做形状相交，结果按实体号排序。没有沿路径的先后含义 |

两种 `toi` 的单位不同。长度为两米的扫掠若返回一半，实际只能向前走约一米。忽略自身时还要[排除所属骨骼](../../crates/engine-physics/src/query.rs#L295)，否则手臂可能被当成前方障碍。

## 求解器怎样处理箱子和关节

[advance](../../crates/engine-physics/src/rapier_backend.rs#L440)先同步输入。无步时运动学编辑直接就位，恢复播放时避免从旧位置计算出过大的速度。多步时把运动学目标分摊给每一步。[固定步](../../crates/engine-physics/src/rapier_backend.rs#L483)保存动态体上一状态，按速度区间开关连续碰撞检测，交给 Rapier 做粗筛、接触、关节和运动求解，再处理触发与锚点投影。

关节锚点按各自刚体的局部坐标定义。运动学体移动后还需刷新世界质心，否则下一步会把已经走过的距离算进杠杆臂。只检查骨长可能看不出错误，[关节回归](../../crates/engine-physics/src/rapier_backend.rs#L677)也检查了速度。

[输出](../../crates/engine-physics/src/rapier_backend.rs#L601)会在进入休眠时交付最后的稳定变换，持续休眠时允许没有新记录。[display_pose](../../crates/engine-physics/src/backend.rs#L171)根据步计划在最后一对位姿间混合，供显示使用。把显示姿态写回查询树会在运动中引入额外的跟随误差。

## 接触如何成为受击

静止的重箱也会产生支撑冲量。[受击筛选](../../crates/engine-runtime/src/runtime/physics.rs#L51)检查物理冲量、接触点沿法线的闭合速度和来向，将骨骼碰撞体归到角色，排除自身与不应触发受击的支撑关系。

[StepImpulses](../../crates/engine-physics/src/backend.rs#L45)把同一固定步内的接触相加，跨步分别保留峰值和最后一步的样本。峰值描述撞击强度，末态用于判断接触是否还在。确实走过一步且没有接触时可报告零，零步帧则没有新证据。站立、落地和浮空还要结合 Mover 的地面状态，见[物理与动画同步](../animation-physics-sync.md)。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md) |
| 上层使用者 | [engine-mover](engine-mover.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md) |
| 仅测试时使用本包 | [engine-uaf](engine-uaf.md) |

## 验证

查看执行图时对照 `query_frame/query_step` 和 `simulation_frame/simulation_step`。用[阻塞求解器](../../crates/engine-physics/src/query/tests.rs#L166)检查新编辑仍可查询，用[移动平台](../../crates/engine-physics/src/query/tests.rs#L90)对照中间位置，再用[传送与插值](../../crates/engine-physics/src/thread.rs#L127)验证显示不跨传送补间。

```powershell
cargo test --locked -p engine-physics
cargo test --locked -p engine-runtime only_incoming_hits_reach_the_actor
```
