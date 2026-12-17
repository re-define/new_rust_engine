# engine-ui · 从视口拖动到分区检查和 GPU 面板

[模块索引](../modules.md) · [包清单](../../crates/engine-ui/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [操作说明](../operations.md)

在视口里按住右键转身，拖到面板上松手，镜头应该停下来。切回场景后，之前按住的键也不能让角色自己走出去。要理解这个行为，沿着原生窗口、GPUI、消息桥和游戏线程各看一次，能比只看相机数学更快定位问题。

## 主窗口怎样容纳 Vulkan 画面

[launch_gpui_studio](../../crates/engine-ui/src/studio.rs#L525) 创建 GPUI 应用和窗口，构造 `StudioView`、设置键盘焦点，再通过回调返回 [ViewportSurface](../../crates/engine-ui/src/viewport.rs#L10)。界面负责安排视口在窗口中的位置。[Studio 应用](../../apps/citadel-studio/src/interactive.rs#L111) 将有效的窗口和显示句柄传给游戏线程，由运行时创建实际渲染设备和交换链。

在 Windows 上，视口是跟随宿主的原生弹出窗口。[布局回调](../../crates/engine-ui/src/viewport.rs#L318) 将 GPUI 逻辑坐标换成物理像素，定位显示区域，同时给指针处理器保存缩放因子。当前非 Windows 分支提供 `HeadlessViewport` 占位，没有交互所需的原生句柄。不要用这条分支判断 Vulkan 画面是否正常。

[每次界面刷新](../../crates/engine-ui/src/studio.rs#L196) 从遥测读端取最新完整快照，检查原生视口尺寸。只有尺寸变化才发 `SetViewportExtent`。[运行时接收尺寸](../../crates/engine-runtime/src/runtime/inspection.rs#L43) 过滤无效尺寸并通知渲染线程重建交换链。视口矩形、窗口显示尺寸、内部着色分辨率分属不同环节，开启超分时尤其容易混淆。

## 从按下鼠标到转动视角

1. [原生窗口消息](../../crates/engine-ui/src/viewport.rs#L143) 将指针交给当前视口的处理器。按下时记录按钮和起点，并取得指针捕获。移出视口后还会收到消息，坐标甚至能为负，解包时要保留符号。
2. [Pointer::event](../../crates/engine-ui/src/viewport.rs#L85) 先看当前消息是否仍带有对应按钮的按下标志。若已松开就结束本次拖动。否则使用当前位置减去上一个位置，再除以显示缩放因子。中键发送 `Pan`，左右键发送 `MouseDelta`，滚轮单独发送 `Scroll`。
3. [绑定转发器](../../crates/engine-ui/src/studio.rs#L63) 将事件送进 [输入通道](engine-telemetry.md)。[游戏循环](../../apps/citadel-studio/src/interactive.rs#L71) 依序取出，暂停与单步由应用处理，剩余交给 [相机路由](../../crates/engine-runtime/src/camera.rs#L203)。跟随模式有场景控制器时，移动和转向可以由场景接收。自由镜头收到拖动后直接应用位移差，鼠标位移已经积累了这段时间的运动，再乘帧长会让灵敏度随帧率改变。
4. 匹配的按钮抬起、捕获被别的窗口取走或系统取消操作时清掉拖动状态。失焦还会触发 [reset_input](../../crates/engine-ui/src/studio.rs#L124)，终止捕获并发送 `Reset`，让下一次输入从干净的按键状态开始。

修改 Win32 回调时留意 `SetCapture` 与 `ReleaseCapture` 可能立即重入窗口过程。当前实现先取出并克隆处理器引用，再调用可能重入的 API，避免还借用着注册表就再次访问它。

## 键盘和按钮的处理边界

[键名映射](../../crates/engine-ui/src/studio.rs#L20) 将方向键或 WASD 转成统一输入码。按下时忽略自动重复，同时更新修饰键。松开和修饰键变化也要送达。`F` 或 `Tab` 请求切换镜头，`P` 控制暂停，`N` 请求单步。角色在这些输入下能否跳跃或滑铲，由场景控制和 Mover 判断。

降噪、阴影等按钮通过 [命令通道](../../crates/engine-ui/src/studio.rs#L99) 传递请求。界面可以立即重绘按钮，但算法的切换和历史处理在运行时与渲染端完成。增加一个开关时，先约定发送什么命令、由谁持有真实状态、下一份遥测要反映什么，再加控件。

## 点开一格街区时发生什么

[分区地图](../../crates/engine-ui/src/studio/partition.rs#L17) 根据已有区块的范围计算位置。负坐标和相距很远的区块都保留空间关系，只为存在的格子建立控件。[列表](../../crates/engine-ui/src/studio/partition.rs#L55) 则按驻留状态过滤，优先展示活跃、实体多的区块，再用坐标稳定排序。列表有数量上限，地图上有而短列表里没有的区块未必已卸载。

点格子发送坐标，检查常驻层发送单独的请求。[运行时生成详情](../../crates/engine-runtime/src/runtime/inspection.rs#L212) 后，[检查器](../../crates/engine-ui/src/studio/partition.rs#L387) 根据收到的结果显示实体。点击实体发送完整的带代际编号。区块卸载再加载后，旧行号和旧实体可能都已失效，不能用列表位置当身份。纯静态渲染块也可能没有对应的一行交互实体。

## GPU 面板冻结了什么

[采样开关](../../crates/engine-ui/src/studio/gpu.rs#L31) 仅在 GPU 页打开并且未冻结时请求周期采样。面板可以按提交次序看等待关系，也可以按耗时排序、过滤特定队列。切换隔离与重叠模式会清除旧冻结结果并重新请求采样。

[冻结](../../crates/engine-ui/src/studio/gpu.rs#L141) 将最近完成的 GPU 帧和当下可用的内存记录一起留在面板上。游戏照常推进。两份记录保留各自的帧号，驱动预算还有独立的采样时间。要把某个慢 Pass 和一次上传对应起来，再查 [队列批次](engine-rhi-vulkan.md) 与 [系统图](../system-graphs.md)。离开 GPU 页会清掉冻结并停止面板采样，整个视图释放时发出关闭命令。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-telemetry](engine-telemetry.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |
| 仅测试时依赖 | [engine-runtime](engine-runtime.md) |

## 验证

[Windows 拖动回归](../../crates/engine-ui/src/viewport.rs#L339) 构造指针消息并接到真实相机控制器，覆盖缩放、负坐标和捕获丢失。[稀疏地图测试](../../crates/engine-ui/src/studio/partition.rs#L582) 与 [列表筛选测试](../../crates/engine-ui/src/studio/partition.rs#L602) 覆盖空间显示。控制器属于测试依赖，发布依赖可以单独核对。

```powershell
cargo test --locked -p engine-ui
cargo tree --locked -p engine-ui -e normal --depth 1
```

真实窗口还要检查两次交接。拖动到视口外再松手，移回时不应继续转动。按住移动键切出窗口，松开后返回，镜头不应延续旧输入。若第一项失败先查捕获消息，若第二项失败先查焦点和重置事件。
