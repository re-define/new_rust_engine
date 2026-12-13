# scene-highpass · 石路、松林、巡路角色与关节验证

[运行手册索引](../modules.md) · [包清单](../../scenes/highpass/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

[清单](../../scenes/highpass/scene.json) 定义 32 秒相机路径、默认 36 名角色和 32 米分区。构建器接收资源目录和人数，向 World 注册 240 个分区源，返回日夜控制器。所有玩法代码都在本场景包内。

## 执行顺序

1. `landscape::build` 从现有簇归档读取松树、拱门、岩石，加载 glTF 货箱及石块和林地贴图。每段路面注册独立箱体代理。远景保留路基、岩石和拱门等对象，树木等细节仅进入细节层。
2. `traffic::build` 绑定 Kimodo 动作库和 21 关节骨架。六列角色各自保存前进方向和下次起跳意图。根实体挂运动学胶囊，其余三件外观通过 `AgentPart` 与根共享生命周期，并用 `SkinComponent::pose_source` 明确读取根实体的蒙皮切片。
3. 三道障碍位于 Z 等于 −3、6 和 17 米处，分别触发单跳、二段跳和翻越请求。首名角色绑定一对手臂碰撞体，其中一个由动画跟随，另一个通过关节驱动并按 0.32 权重混入姿态。
4. 两盏吊灯由固定锚点与动态球关节连接。用 `insert_bundle` 一次挂载 `JointLink` 和 `Beacon`。默认 `PreSimulation` 阶段中 `BeaconPhase` 写相位，`BeaconLight` 和 `BeaconTint` 共享读取相位，分别写 `LightComponent` 和 `TintComponent`。自由滚动的球提供真实接触，碰撞冲量进入动画反馈。

## 场景图

`SceneClock` 在调用帧入口前发布天体资源。`Daylight` 读取天体和灯光标记，`PendulumCables` 读取吊灯与挂点位置。这两个命名任务可以同批运行，在 `PreSimulation` 前提交命令。四个类型化任务包括 `RotationMotor` 和三个信标任务。可用 `--system-graphs target/highpass-graphs` 查看引擎和场景系统的合并结果。

## 文件流送验证

用 `--scene highpass --cook-cells target/highpass-cooked` 导出 240 个来源。加载生成的目录时，清单中的分区替换构建器生成的同坐标内存蓝图，路线、骨架和灯光仍由 Highpass 负责。用 `--scene target/highpass-cooked --npcs 500 --benchmark 600` 观察 `Agent sets` 和 `World streaming`。当前结果见[双 ECS 对照](../dual-ecs-benchmark.md)，早期数据见[压力测试](../highpass-p45.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-mover](engine-mover.md)、[engine-physics](engine-physics.md)、[engine-procgen](engine-procgen.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[engine-uaf](engine-uaf.md)、[engine-world](engine-world.md)、[scene-shared](scene-shared.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

[lib.rs](../../scenes/highpass/src/lib.rs) · [landscape.rs](../../scenes/highpass/src/landscape.rs) · [traffic.rs](../../scenes/highpass/src/traffic.rs) · [mannequin.rs](../../scenes/highpass/src/mannequin.rs) · [random.rs](../../scenes/highpass/src/random.rs)

## 排查和验证

几何与碰撞分开建模。石栏使用完整高度的隐藏箱体，石墙与顶盖在不同高度结束，避免两个顶面共面。代理层按对象筛选，同一资产可能在两层复用。角色执行预设路线，未包含自由导航。

运行 `cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture`。检查首名角色动作、三处约束、移除角色后的清理以及跨区返回，详见[实测数据](../highpass.md)。

```powershell
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```
