# scene-highpass · 石路、松林、巡路角色与关节验证

> 历史记录。旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。当前场景与复现步骤见 [Afterlight · 潮汐港](../afterlight.md)。

[运行手册索引](../modules.md) · 包清单（`15b50f0:scenes/highpass/Cargo.toml`） · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

清单（`15b50f0:scenes/highpass/scene.json`） 定义 32 秒相机路径、默认 36 名角色和 32 米分区。构建器接收资源目录和人数，向 World 注册 240 个分区源，返回日夜控制器。巡逻路线、翻越逻辑和吊灯属于本场景，树木及角色装配复用 [scene-shared](scene-shared.md)。

## 执行顺序

1. `landscape::build` 读取松树、拱门、岩石、glTF 货箱和地表贴图。路面碰撞按 32 米实体格管理。树干、树冠、岩石和无交互货箱可进入独立的 40 / 80 / 160 米渲染树。可见性范围向前扩展，地平线基础半径从 244 米随高度增加，到 Y 为 96 米时为 459 米，前方最远受 480 米上限约束。
2. `traffic::build` 绑定 Kimodo 动作库和 21 关节骨架。六列角色各自保存前进方向和下次起跳意图。根实体挂运动学胶囊，其余三件外观通过 `AgentPart` 与根共享生命周期，并用 `SkinComponent::pose_source` 明确读取根实体的蒙皮切片。
3. 三道障碍位于 Z 等于 −3、6 和 17 米处，分别触发单跳、二段跳和翻越请求。首名角色绑定一对手臂碰撞体，其中一个由动画跟随，另一个通过关节驱动并按 0.32 权重混入姿态。
4. 两盏吊灯由固定锚点与动态球关节连接。用 `insert_bundle` 一次挂载 `JointLink` 和 `Beacon`。默认 `PreSimulation` 阶段中 `BeaconPhase` 写相位，`BeaconLight` 和 `BeaconTint` 共享读取相位，分别写 `LightComponent` 和 `TintComponent`。自由滚动的球提供真实接触，碰撞冲量进入动画反馈。

## 场景图

`SceneClock` 在调用帧入口前发布天体资源。`Daylight` 读取天体和灯光标记，`PendulumCables` 读取吊灯与挂点位置。这两个命名任务可以同批运行，在 `PreSimulation` 前提交命令。四个类型化任务包括 `RotationMotor` 和三个信标任务。可用 `--system-graphs target/highpass-graphs` 查看引擎和场景系统的合并结果。

## 文件流送验证

用 `--scene highpass --cook-cells target/highpass-cooked` 导出 240 个来源。加载生成的目录时，清单中的分区替换构建器生成的同坐标内存蓝图，路线、骨架和灯光仍由 Highpass 负责。用 `--scene target/highpass-cooked --npcs 500 --benchmark 600` 观察 `Agent sets` 和 `World streaming`。当前样本见[引擎实测](../engineering-review.md)，历史版本见[双 ECS 对照](../dual-ecs-benchmark.md)和[压力测试](../highpass-p45.md)。

## 按系统拆解回归

建议先用 `--npcs 1` 观察动作，再用 `--npcs 240` 验证压力。改变人群规模会同时增加行为、蒙皮部件和光追加速结构工作，不能把帧率差都归给 UAF。

| 位置 | 场景负责的输入 | 需要核对的引擎输出 |
| --- | --- | --- |
| 障碍前 | traffic.rs（`15b50f0:scenes/highpass/src/traffic.rs`）给出起跳或翻越意图 | `NpcMover` 的模式、起跳次数、支撑状态，随后检查 UAF 的片段与相位 |
| 吊灯和手臂 | 局部关节锚、驱动参数、混合权重 | 物理关节数、显示姿态与骨骼切片。吊索由 `PendulumCables` 更新 |
| 信标 | `BeaconPhase` 推进相位，`BeaconLight` 与 `BeaconTint` 消费结果 | 导出图中两个消费者应位于相位写入之后。观察灯光与表面是否同步 |
| 拱门 | 独立网格和碰撞代理 | 先核对源几何、简化边和驻留，再判断是否只在某个阴影路径缺失 |

[highpass_streaming_round_trip](../../apps/citadel-studio/src/capture/tests.rs) 覆盖往返过程的移动、接触、关节与跨区。当前本机样本记录到 3 个关节、144 次迁移。场景脚本或路线发生变化后，先复核测试断言代表的行为，再比较计数。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](../modules/engine-assets.md)、[engine-core](../modules/engine-core.md)、[engine-mover](../modules/engine-mover.md)、[engine-physics](../modules/engine-physics.md)、[engine-procgen](../modules/engine-procgen.md)、[engine-render-core](../modules/engine-render-core.md)、[engine-runtime](../modules/engine-runtime.md)、[engine-world](../modules/engine-world.md)、[scene-shared](scene-shared.md) |
| 上层使用者 | [citadel-studio](../modules/citadel-studio.md) |

lib.rs（`15b50f0:scenes/highpass/src/lib.rs`） · landscape.rs（`15b50f0:scenes/highpass/src/landscape.rs`） · traffic.rs（`15b50f0:scenes/highpass/src/traffic.rs`） · mannequin.rs（`15b50f0:scenes/shared/src/mannequin.rs`） · random.rs（`15b50f0:scenes/shared/src/random.rs`）

## 排查和验证

石栏使用独立的隐藏箱体，石墙与顶盖在不同高度结束以避免共面。实体格和渲染树各有自己的生命周期。默认场景打包后有 24 个实体格和 7,295 行纯视觉放置。角色沿预设路线运动。具体活动半径、聚合规则和高低机位对照见[流送](../streaming.md)与[实测](../partition-validation.md)。

运行 `cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture`。检查首名角色动作、三处约束、移除角色后的清理以及跨区返回，详见[实测数据](../highpass.md)。

```powershell
cargo test --locked -p citadel-studio highpass_streaming_round_trip -- --ignored --nocapture
```
