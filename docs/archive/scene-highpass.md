# scene-highpass · 沿山路复查流送、角色与关节的协作

[当前模块索引](../modules.md) · [当前场景 Afterlight](../modules/scene-afterlight.md) · [历史包清单](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/Cargo.toml)

> 本文记录 [`15b50f0`](https://github.com/re-define/new_rust_engine/tree/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass) 的实现。这个包已从当前工作区移除。下文源码链接固定在该版本，实验结果以各报告标注的版本为准。

Highpass 把几种容易混淆的问题放在同一条巡游路线上。走过石栏时看角色能不能越障，穿过拱门时看镜头和几何是否连续，转向吊灯时看刚体、外观与灯光能否各自更新。阅读旧版性能报告前，先分清这些对象的来源。

## 一条山路，几种生命周期

[历史清单](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/scene.json) 给出巡游镜头和分区策略。[地形构建](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/landscape.rs#L10) 将道路、松林、岩石、拱门和货箱放进空间目录。道路要提供可查询的支撑，静态装饰则可以交给独立的渲染表示树。[树木装配](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/shared/src/landscape.rs#L131) 以相同的树脚放置树干和树冠，保留风动与簇级细节能力。

石栏尤其适合检查错位。[隐藏碰撞体与石材外观](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/landscape.rs#L198) 用完整盒子描述阻挡范围，墙面和顶盖由不同高度的网格表示，避免重叠表面竞争同一深度。角色能站上石栏，只能说明支撑查询命中。要确认外观完整，还得检查对应实例、几何页和可见性。

## 从一次起跳追到着陆

[Patrol::update](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/traffic.rs#L18) 让角色沿各自的列往返，根据偏离车道的距离做侧向修正。对前方障碍的判断使用有方向的剩余距离，因此返程也能正确触发。第一处按距离发出跳跃请求，第二处先记住还需要空中起跳，等角色确实起跳且经过一段时间再发第二次，第三处发出翻越请求。

这里的触发区是作者布置的。移动模式、胶囊是否能通过、落地和动作相位仍由引擎处理。要学习由碰撞结果决定翻上平台还是翻过障碍物，可对照 [旧训练场](../traversal.md) 与 [当前 Mover](../modules/engine-mover.md)。角色数增加时，行为作业、骨骼求值、可见部件与射线几何都会变，不能把整帧差异全部算到动画上。

## 为什么吊索不会把灯拉两次

[吊灯与关节](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/lib.rs#L67) 分开创建固定锚点、动态灯体和可见吊索。关节连接锚点和灯体，物理引擎求灯的位置。[PendulumCables](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/lib.rs#L142) 随后根据可读的灯体位置和固定点计算中点、朝向和长度，只写吊索的显示变换。若吊索也参与驱动灯体，同一个约束就会有两个来源。

信标还有另一条只涉及组件的路径。[相位更新](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/lib.rs#L63) 推进相位，[光强和外观](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/lib.rs#L165) 分别读取它，写入光源强度和颜色覆盖。两名消费者都需要相位写入完成，彼此不必因为使用同一个只读相位而排队。可结合 [系统图](../system-graphs.md) 理解读写依赖。

## 如何读旧版验证

- [拱门镜头](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/scenes/highpass/src/lib.rs#L190) 检查插值后的相机样本能否穿过开口。只验关键帧会漏掉两点之间的越界。此测试没有验证三角形是否缺失。
- [往返测试](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/apps/citadel-studio/src/capture/tests.rs#L176) 检查查询视图、动作通知和关节等状态。应将装卸造成的重建与角色休眠后恢复分开判断。
- [时钟测试](https://github.com/re-define/new_rust_engine/blob/15b50f03bad5d64e3ffbdc876693b4ae4aed27bc/apps/citadel-studio/src/capture/tests.rs#L957) 覆盖暂停、离线推进与单步。复核求解延迟时同时记下游戏帧和消费的模拟批次。

完整历史条件和结果分别见 [场景说明](../highpass.md)、[早期 World 重构](../highpass-p03.md)、[调度与存储改动](../highpass-p45.md) 和 [双 ECS 对照](../dual-ecs-benchmark.md)。当前场景的入口和工作负载已经变化。要比较两次实现，先固定同一版资产和路线，再选择可比的运行条件。
