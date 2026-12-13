# engine-ui · 编辑视口、输入桥与世界检查器

[运行手册索引](../modules.md) · [包清单](../../crates/engine-ui/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`launch_gpui_studio` 创建应用窗口和 `StudioView`，原生视口提供渲染所需的窗口表面。界面和游戏线程通过运行时定义的事件与遥测桥交换数据。

## 执行顺序

1. 窗口构建时设置焦点和视口。原生窗口负责指针、按钮及尺寸事件，UI 将按键和操作转换成 `InputEvent` 或 `UiCommand`。鼠标增量由运行时摄像机控制器解释。
2. 游戏线程消费命令，处理相机、调试显示或检查目标。选择目标使用带代次的实体编号，分区则使用坐标。界面不会持有可以写入空间块的引用。
3. 收到遥测后刷新性能、渲染设置和空间驻留状态。分区列表使用摘要，详细行在请求检查时生成。展开检查器会增加 CPU 工作，测量时要记录是否打开。
4. 关闭窗口或改变大小时保持原生表面与渲染线程生命周期一致。按键释放、失焦和拖动中断后需清除持续输入，避免恢复焦点后持续移动。

## 与系统图的边界

交互入口把相机及日夜控制作为帧输入交给场景，World 系统生成灯光与角色状态。UI 读出的实体编号随代次校验，分区卸载后不能继续使用上次检查器缓存的行号。实时遥测适合观察帧负载。要逐项核对前后置、空阶段和 GPU 跨队列等待，使用 [Studio 的离线系统图](../system-graphs.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

[studio.rs](../../crates/engine-ui/src/studio.rs) · [viewport.rs](../../crates/engine-ui/src/viewport.rs) · [lib.rs](../../crates/engine-ui/src/lib.rs)

## 排查和验证

视角不转时按顺序检查原生事件、焦点、按键状态、控制器接管和巡游开关。渲染回读和离屏统计无法确认桌面窗口收到了鼠标输入。

先运行界面包与 `engine-runtime` 的相机测试，然后在窗口中切换巡游、拖动、滚轮调速和切换焦点。当前离屏可靠性报告只验证相机路径及渲染输出。

```powershell
cargo check --locked -p engine-ui
cargo test --locked -p engine-runtime
```
