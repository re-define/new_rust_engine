# engine-core · 身份、时间与系统依赖

[模块索引](../modules.md) · [包清单](../../crates/engine-core/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [读依赖图](../system-graphs.md)

一个送货机器人走出街区，物理求解还在后台执行。等结果返回，原来的数组位置已经住进另一名角色。引擎要回答三个问题。结果属于谁，描述哪个时刻，交给谁以后才能继续算。`engine-core` 提供各包共同使用的表达方式，具体的存储、线程和提交由各执行器负责。

## 先判断结果属于谁

| 手里的值 | 它回答什么 | 跨边界时还要检查什么 |
| --- | --- | --- |
| [EntityId](../../crates/engine-core/src/handles.rs#L15) | 实体槽及本次占用它的代次 | 槽仍然存活且代次相同。转成整数传给碰撞体时也要保留两部分 |
| [AssetHandle](../../crates/engine-core/src/handles.rs#L92) | 带类型的资源标识 | ID 来自资源键，是否已载入、内容是否变化还要问[资产表](engine-assets.md) |
| [BlockId](../../crates/engine-core/src/arena.rs#L14) | 一次块内存寻址 | 当前使用者、块头版本和行布局。回收后块号可以复用 |
| [EntityTags](../../crates/engine-core/src/tags.rs#L12) | 这个实体有哪些特征或活动标志 | 实际组件、调度条件和数据是否就绪 |

以前面的机器人为例。碰撞体保存完整实体号，结果解码后由 World 核对当前身份。若旧角色离开，丢掉旧结果。若只是组件迁移导致行号变化，通过身份重新找行。资产热重载又是另一回事，ID 可以不变，依赖旧内容的历史仍然需要更新。

### 内存和坐标也有自己的有效范围

[WorldMemoryArena](../../crates/engine-core/src/arena.rs#L56)预先申请一片连续内存，按 64 KiB 块切分。[分配](../../crates/engine-core/src/arena.rs#L107)从空闲栈取块，写入所属分区槽、原型、容量和新版本，将活跃行数归零。复用时只重设块头，列里的旧字节不能当成新组件。无空闲块就返回空值，[World](engine-world.md)负责处理失败和回滚。

[相机相对变换](../../crates/engine-core/src/handles.rs#L251)先把局部位置加到双精度分区原点，再减双精度相机原点，最后把小差值转换成单精度矩阵。若静止物体只在跨区时跳动，先确认两帧位置使用的参考原点。过早将很大的世界坐标降精度会抹掉小位移。

## 再判断结果属于哪段时间

[FrameInput](../../crates/engine-core/src/time.rs#L22)区分墙钟经过的时间和允许进入游戏的时间。暂停时自由相机仍可使用 `view_dt`。[EngineClock::advance](../../crates/engine-core/src/time.rs#L168)把游戏增量换算成固定步，保留不足一步的余量。

1. 每次推进都有新的呈现帧号。一次可能没有完整模拟步，也可能跨过多步。只有 [StepPlan::ids](../../crates/engine-core/src/time.rs#L115) 给出的编号才是这次要执行的步。
2. 余量通常形成前后姿态的显示混合系数。单步调试显示最新状态，紧接着的零步帧也会保留它，避免画面退回上个姿态。
3. 首帧或切镜更新 `history_epoch`，供使用时间历史的系统识别中断。同步查询带 [QueryStamp](../../crates/engine-core/src/time.rs#L125)，表示哪些编辑已经可查。异步求解回传 [PhysicsStamp](../../crates/engine-core/src/time.rs#L132)，其中保留提交帧与执行过的步。不能拿结果抵达的帧号替代提交帧。

例如相机在暂停时绕人旋转，呈现历史需要变化，角色的物理时间可以保持不变。更完整的例子见[引擎时钟](../engine-time.md)和[查询、求解与动作的同步](../animation-physics-sync.md)。

## 最后确定谁先读写

[SystemSpec](../../crates/engine-core/src/system_graph.rs#L115)描述名字、顺序和逻辑资源，`SystemGraph<T>` 保存声明和任务。[编译计划](../../crates/engine-core/src/system_graph.rs#L160)分两层确定执行关系。

1. 检查重名和缺失引用，加入 `before`、`after` 与框架硬约束，先求可行顺序。出现环时报告环上的系统，避免靠注册顺序强行跑完。
2. 沿这个顺序逐个资源更新[读写历史](../../crates/engine-core/src/system_graph.rs#L92)。读要等上一个写。写还要等中间所有读者离开。同一系统原地更新不能给自己加一条环。
3. 计算依赖和层级。[计划缓存](../../crates/engine-core/src/system_graph.rs#L328)让只变任务数据的帧复用计划。加节点或硬约束会使计划失效。框架准备接纳场景扩展时，可先[保留既有依赖](../../crates/engine-core/src/system_graph.rs#L309)，避免新约束把原本的生产和消费颠倒。

例如 A 写姿态，B 读姿态做剔除，C 读姿态做挂点，D 再覆盖姿态。B 和 C 都等 A，彼此有并行机会。D 需要等两者。若 C 还要读 B 的可见列表，就要把这份列表也声明出来。计划给出可行依赖，能否同时跑还要看执行器、线程和具体资源。[导出图](../system-graphs.md)中跨到下一帧的反馈也要与同帧边分开看。

## 如何跨包传动作和事件

[TraversalMotion](../../crates/engine-core/src/motion.rs#L65)把动作库的选择与采样约定放在公共层。Mover 提供障碍描述和可行性判断，动作库给出片段与累计根位移。比较相邻相位就能得到本步增量，跨过匹配窗口也不必把动画引擎嵌进物理世界。

[Trace::frame](../../crates/engine-core/src/trace.rs#L94)按起始帧与采样间隔选择事件。工作转移到别的线程时保留步号或请求号。通道容量受限，缺失事件时先看采样和丢弃，再断定某一步没有运行。导出时 GPU 时间的参考点见[基础设施](../infrastructure.md)。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-assets](engine-assets.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-runtime](engine-runtime.md)、[engine-telemetry](engine-telemetry.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[scene-afterlight](scene-afterlight.md) |

## 验证

用[插入系统测试](../../crates/engine-core/src/system_graph.rs#L420)检查显式顺序和资源边，用[暂停与单步](../../crates/engine-core/src/time.rs#L229)检查显示不会倒退。[块回收测试](../../crates/engine-core/src/arena.rs#L224)验证内存可重新借出。

```powershell
cargo test --locked -p engine-core
```
