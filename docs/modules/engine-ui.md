# engine-ui · 编辑视口、输入桥与世界检查器

[运行手册索引](../modules.md) · [包清单](../../crates/engine-ui/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`launch_gpui_studio` 创建应用窗口和 `StudioView`，原生视口提供渲染所需的窗口表面。界面和游戏线程通过[共用的事件与遥测桥](engine-telemetry.md)交换数据。降噪开关只传递开关值，游戏线程选择生效的算法。只有拖动测试需要链接 Runtime 的相机控制器。

## 执行顺序

1. 窗口构建时设置焦点和视口。原生窗口负责指针、按钮及尺寸事件，UI 将按键和操作转换成 `InputEvent` 或 `UiCommand`。鼠标增量由运行时摄像机控制器解释。
2. 游戏线程消费命令，处理相机、调试显示或检查目标。选择目标使用带代次的实体编号，分区则使用坐标。界面不会持有可以写入空间块的引用。
3. 收到遥测后刷新性能、渲染设置和空间驻留状态。读端通过 `latest()` 换入一帧，用 `current()` 借用同一帧。[分区面板](../../crates/engine-ui/src/studio/partition.rs)直接按共享切片的坐标放置区块，不为空洞创建控件。控件键保留两个完整的 32 位坐标。列表先按驻留等级、实体数和坐标选出前 120 行，再排序。选中高亮和详情都取自最新收到的 `inspected_chunk`。展开检查器会增加 CPU 工作，测量时要记录是否打开。
4. 关闭窗口或改变大小时保持原生表面与渲染线程生命周期一致。按键释放、失焦和拖动中断后需清除持续输入，避免恢复焦点后持续移动。

## 与系统图的边界

`GPU Passes` 页的 `Memory` 横条显示最新渲染帧和本地内存用量，展开后可查看驱动采样帧、活跃申请与整块容量、暂存环、退役记录和分类表。冻结同时保留显存快照和最新完成的 GPU 计时样本，两者分别标记帧号。需要严格同帧比较时使用[基准 CSV](../gpu-memory.md)或指定帧系统图。

交互入口把相机及日夜控制作为帧输入交给场景，World 系统生成灯光与角色状态。UI 读出的实体编号随代次校验，分区卸载后不能继续使用上次检查器缓存的行号。实时遥测适合观察帧负载。要逐项核对前后置、空阶段和 GPU 跨队列等待，使用 [Studio 的离线系统图](../system-graphs.md)。

## 从一次拖动追踪输入

1. [原生子窗口](../../crates/engine-ui/src/viewport.rs)在按下时取得指针捕获。`WM_MOUSEMOVE` 根据上个位置计算增量。中键产生平移，其余两个按钮产生转向。释放、`WM_CANCELMODE` 或 `WM_CAPTURECHANGED` 会结束对应拖动。
2. 如果指针移出视口后视角跳动，先验证捕获丢失以后没有消费上次按下的位置。`SetCapture` 与 `ReleaseCapture` 可能同步重入窗口过程，修改事件转发时要注意借用范围。
3. [交互循环](../../apps/citadel-studio/src/interactive.rs) 每轮消费命令，切换自动镜头与自由镜头，再调用 `step_frame`。交互时间步限制到 0.0001 至 0.05 秒。拖动测试使用 `captured_drag_reaches_camera_and_stops_on_capture_loss`，巡游接管检查 `handoff_keeps_focus_and_can_interrupt_blend`。
4. 性能面板显示的是最新收到的反馈。冻结 GPU 样本只固定查看的数据，游戏和 GPU 仍可继续前进。需要把具体实体、系统和批次对应起来时，另存一份固定帧的系统图。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-telemetry](engine-telemetry.md)、[engine-runtime](engine-runtime.md)（仅测试） |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

[studio.rs](../../crates/engine-ui/src/studio.rs) · [viewport.rs](../../crates/engine-ui/src/viewport.rs) · [lib.rs](../../crates/engine-ui/src/lib.rs)

## 排查和验证

视角不转时按顺序检查原生事件、焦点、按键状态、控制器接管和巡游开关。渲染回读和离屏统计无法确认桌面窗口收到了鼠标输入。

先运行界面包与 `engine-runtime` 的相机测试，然后在窗口中切换巡游、拖动、滚轮调速和切换焦点。当前离屏可靠性报告只验证相机路径及渲染输出。

```powershell
cargo check --locked -p engine-ui
cargo test --locked -p engine-runtime
```
