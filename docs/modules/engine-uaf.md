# engine-uaf · 动画图编译、检索与姿态执行

[运行手册索引](../modules.md) · [包清单](../../crates/engine-uaf/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

输入为共享 `MotionBank`、骨架绑定、每个角色的 `UafInstance` 和本帧移动与物理反馈。输出为当前姿态、蒙皮矩阵、根运动结果与求值统计。图结构和节点示例见[UAF 手册](../uaf.md)。

## 执行顺序

1. 加载动作库时读取骨骼名称、动作片段、姿态样本和检索索引。`SkeletonBankBinding` 预计算目标骨架映射和绑定姿态。资源版本变化时重新建立绑定。
2. `AnimationGraph` 和 `GraphPlayer` 根据速度、移动模式、起跳次数、翻越相位、落地和冲击推进状态。编译后的 `EvaluationGraph` 只运行所需分支，共享子图可恢复缓存姿态。
3. 在姿态任务中执行检索或序列采样、分层和过渡混合、动作扭曲及末端修正。由父到子合成模型空间骨矩阵，乘逆绑定矩阵得到蒙皮矩阵。根位移的最终消费由控制器决定。
4. `evaluate_pose_jobs` 批量调度。非关键状态按屏幕高度和场景频率限制降频，切换、冲击和着地等条件可提前求值。显示骨骼物理在运行时的后处理阶段叠加，保留源姿态。

活动与降频角色按槽号进入姿态任务。低频图求值间的帧仍更新状态和插值。当前和上一帧的蒙皮切片通过[分页索引](engine-render-core.md)查找，同一角色的各外观部件引用相同切片。未拿到首次有效姿态的远处角色可以补一次显示姿态，之后复用最后的调色板。详见[角色活动集合](../world-ecs.md)。

## 运行时任务的数据来源

`UafInstance` 属于 World 原型页，`AgentActivity` 决定本轮需要处理哪些实体。`NpcMover` 写入运动结果后，[EvaluateAnimation](../../crates/engine-runtime/src/runtime/animation.rs)按稳定工作表借用实例，处理冷启动、动作切换、扭曲目标及缓存。`PhysicalPose` 再按权重叠加刚体结果。显示蒙皮切片由 `SkinComponent` 指定的姿态源共享。运行时系统图控制先后依赖，单个角色的姿态程序仍根据图节点决定本次实际工作量。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-mover](engine-mover.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-runtime](engine-runtime.md)、[scene-highpass](scene-highpass.md) |

[graph.rs](../../crates/engine-uaf/src/graph.rs) · [program.rs](../../crates/engine-uaf/src/program.rs) · [motion_bank.rs](../../crates/engine-uaf/src/motion_bank.rs) · [traits.rs](../../crates/engine-uaf/src/traits.rs) · [warping.rs](../../crates/engine-uaf/src/warping.rs)

## 排查和验证

排查抖动时同时看活动节点、求值 revision、上一帧显示矩阵和根变换。重用前一姿态属于正常降频。骨架关节数变化时，前一矩阵切片不能继续用于重投影。

检查 `last_evaluation` 中的 task_count、samples 和 cache_hits。搭配 `--npcs 1` 与 `--npcs 240` 观察求值频率、关键状态唤醒和蒙皮时间。图测试覆盖分层混合和共享子图。

```powershell
cargo test --locked -p engine-uaf
```
