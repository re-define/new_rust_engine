# scene-shared · 日夜、分区景物及角色装配

> 历史记录。旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。当前场景与复现步骤见 [Afterlight · 潮汐港](../afterlight.md)。

[运行手册索引](../modules.md) · 包清单（`15b50f0:scenes/shared/Cargo.toml`） · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`SceneClock` 读取引擎的 `FrameInput` 并用双精度累计场景小时数。它保存时刻、周期、录制时长换算与审计镜头，输出 `CelestialFrame`。太阳和补光实体由具体场景拥有。

## 执行顺序

1. 清单构建器返回时钟。录像可调用 `apply_video_duration` 将周期设为录制秒数乘节奏系数，并按场景最短周期限制。
2. 每帧调用 `publish_daylight`，指定时刻优先，否则在循环启用时根据 `dt` 和周期推进，按 24 小时回绕。
3. `sample_celestial` 一次性求出太阳、月亮、主光方向、颜色、强度和相位。把结果插入或更新到 World 的 `CelestialFrame` 资源，同时返回同一份采样供相机使用。
4. 场景系统按自己的标记查询灯光并提交变换和组件更新。三个内置场景共用的 `Daylight` 在 `StreamingCommit` 与 `PreSimulation` 之间执行。之后的快照提取再选择主投影光。

## 分区景物与角色

- landscape.rs（`15b50f0:scenes/shared/src/landscape.rs`） 先为每一行计算来源格。`Cells::add(row, true)` 将远近都需要的内容写入 `shared_entities`，传入 `false` 则进入详细附加层。`Cells::publish` 交给 `SceneBuilder::publish_cells`。构建器返回后，引擎先解决同坐标覆盖，再按用途拆分实体格与渲染页。
- `Tree::load` 为树干和树冠按共同包围盒生成风蒙皮。`plant` 只编排一份树干和一份树冠，材质分别为 PBR 和 Foliage，两者共用位置决定的 12 骨风场。树木不逐棵运行 UAF 或物理。几何模型、材质和投影策略不会因为世界格切换而重建。细化由[几何页预取](../modules/engine-render-core.md#几何页预取)、可见性、屏幕误差与实际驻留共同决定。
- couriers.rs（`15b50f0:scenes/shared/src/couriers.rs`） 组装 21 关节角色（`15b50f0:scenes/shared/src/mannequin.rs`）、Kimodo 动作库、运动学胶囊和首名角色的手臂约束。调用方提供出生点、服装和 `AgentBehavior`。具体路线在各场景中。`Lcg` 提供可复现的随机序列。

## 一名 Courier 对应多少对象

生成函数（`15b50f0:scenes/shared/src/couriers.rs`）先准备共享骨架、动作库和网格，再向场景回调获取每名角色的初始位置、配色和行为。四个外观网格分别对应四个可见实体。第一件是根，持有 Mover、行为和 `UafInstance`。另外三件建立挂接关系，并通过 `AgentPart` 和 `SkinComponent::pose_source` 引用根。四个可见部件共享一次姿态求值，渲染时仍可能产生四份实例工作。

第一名角色额外创建两个骨骼碰撞体用于物理姿态验证。序号从零开始，`i >= 24` 的角色附加 `max_pose_hz = 30`。该策略限制普通姿态的最高更新频率，关键事件可提前求值，移动控制器仍单独工作。为单个场景增加路线时只需修改提供 `Courier` 的回调。改变所有角色的外观装配或骨架契约才需要改共享包。

## 复用场景系统

场景构建时调用 `daylight` 注册规则，帧开始前由 `SceneClock` 发布本次天体数据。修改昼夜速度时分别检查交互、视频和审计时钟。`tree_layers_share_dags_materials_and_wind_without_proxy_physics` 检查共享行和资产，`greenreach_climb` 检查升空后的渲染页数量和模拟范围。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](../modules/engine-assets.md)、[engine-core](../modules/engine-core.md)、[engine-mover](../modules/engine-mover.md)、[engine-physics](../modules/engine-physics.md)、[engine-runtime](../modules/engine-runtime.md)、[engine-uaf](../modules/engine-uaf.md)、[engine-world](../modules/engine-world.md) |
| 上层使用者 | [citadel-studio](../modules/citadel-studio.md)、[scene-greenreach](scene-greenreach.md)、[scene-highpass](scene-highpass.md)、[scene-traversal](../traversal.md) |

lib.rs（`15b50f0:scenes/shared/src/lib.rs`） · day_night.rs（`15b50f0:scenes/shared/src/day_night.rs`）

## 排查和验证

若相机天空和物体阴影方向不一致，检查两者是否来自同一时刻的采样。固定太阳只冻结日夜推进，运行中的 NPC、粒子和风场仍会改变画面。

运行 `--flicker-audit` 对照固定太阳和变化太阳，再关闭人群和粒子以隔离动态物体贡献。记录镜头进度与初始小时，确保两次测量可比。

```powershell
cargo check --locked -p scene-shared
cargo test --locked -p engine-runtime
```
