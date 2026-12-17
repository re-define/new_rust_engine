# engine-telemetry · 怎样传递操作、统计和带来源的快照

[模块索引](../modules.md) · [包清单](../../crates/engine-telemetry/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [基础设施](../infrastructure.md)

在检查器里关掉降噪，面板可能还显示着降噪 Pass 的耗时。这并不一定表示开关失效。按钮发出命令、游戏线程修改配置、GPU 完成上一份命令、界面收到统计，分别发生在不同时间。这个包定义它们之间传递的数据和时间标识。

## 先看使用者需要哪一半

[包入口](../../crates/engine-telemetry/src/lib.rs) 默认只导出 [GPU 执行记录](../../crates/engine-telemetry/src/gpu.rs) 和 [内存统计](../../crates/engine-telemetry/src/memory.rs)。RHI 可以记录一个计算派发及其耗时，渲染核心可以记录一次内存采样，二者都不需要引入窗口。开启 [bridge 功能](../../crates/engine-telemetry/Cargo.toml#L7) 才接入实体、时钟、消息通道与三缓冲。页末依赖表列出工作区声明，包含这些可选依赖。

## 一次操作走过三条通道

[create_ui_bridge](../../crates/engine-telemetry/src/bridge.rs#L154) 返回界面端和引擎端。两个方向传递的数据需要不同的交付方式。

| 通道 | 发送者和接收者 | 要保证什么 |
| --- | --- | --- |
| `InputEvent` | 视口与键盘 → 应用输入循环 | 相对位移、按下、松开、失焦重置按顺序到达。只留最后一条会丢失拖动距离或松键 |
| `UiCommand` | 检查器 → 游戏线程 | 选择实体、检查区块、修改渲染设置和调整采样等请求排队处理 |
| `TelemetrySnapshot` | 游戏线程 → 界面 | 读取最近一份完整状态，跳过中间显示帧也无需阻塞模拟 |

两条向引擎发送的通道各自使用无界队列。短时间大量鼠标事件不会因固定容量而挤掉释放事件。若消费者长期跟不上，未处理的消息仍会积累。两个队列之间没有统一顺序，[交互循环](../../apps/citadel-studio/src/interactive.rs#L66) 在一轮中先处理命令，再消费输入。必须一起生效的配置应封装为一次操作。

沿着降噪开关读一次代码。[点击按钮](../../crates/engine-ui/src/studio.rs#L109) 发送 `SetDenoiseEnabled`。[命令处理](../../crates/engine-runtime/src/runtime/inspection.rs#L16) 修改运行时渲染配置，下一次录制据此选择实际路径。游戏线程在 [发布遥测](../../crates/engine-runtime/src/runtime/inspection.rs#L88) 时收集本轮游戏信息和当下能取到的最新渲染、物理与 GPU 记录。界面接到按钮回调时，还不能据此推断 GPU 已执行新的配置。

## 三缓冲怎样避免读到半份状态

[TripleBuffer](../../crates/engine-jobs/src/triple_buffer.rs#L19) 有一个写者拥有的槽、一个读者拥有的槽和一个交接槽。写者填完后才交换自己与交接槽的索引并标为有新内容。读者更新时再交换自己的槽。读者仍在显示旧面板期间，写者可以继续发布，未被取走的旧版本会被替换。

这适合刷新仪表盘。若要复盘每个按键或每个 GPU 提交，必须在事件或报告产生处保留记录，不能靠反复读取最新快照补齐历史。

[分区摘要](../../crates/engine-telemetry/src/bridge.rs#L58) 只带坐标、驻留状态和计数。运行时在首次需要、定期刷新或发生区块装卸时重建共享摘要，其他帧复用。点开某格或常驻层后才组装 [对象列表](../../crates/engine-runtime/src/runtime/inspection.rs#L212)。检查器获得的是可显示的副本，不持有 World 组件借用。

## 面板里哪些字段属于同一帧

| 想确认的事实 | 看哪个来源 | 容易误读之处 |
| --- | --- | --- |
| 游戏现在推进到哪里 | `time.frame_id` 与固定步计划 | 一帧可以包含多步或零步 |
| 脚底查询和碰撞冲击来自何时 | `query_stamp` 与 `simulation_stamp` | 环境查询同步更新，冲击来自已经领取的求解批次 |
| GPU 执行了哪一份工作 | `gpu_profile.frame_index` | 等时间戳可读后才发布，关闭采样或尚未完成时可以缺省 |
| 内存统计采于何时 | `gpu_memory.frame_id` 与 `heaps_frame_id` | 引擎分配账和驱动堆预算更新节奏不同 |

[GpuFrame](../../crates/engine-telemetry/src/gpu.rs#L89) 包含有序批次。批次携带队列、族号、等待对象、有效时间戳位和任务列表。独立上传批次可以没有 RDG 编号。`start_ms` 相对本队列起点，`gpu_ms` 是相邻完成边界之间的区间，包含前导屏障。[批次耗时](../../crates/engine-telemetry/src/gpu.rs#L74) 在任何一项时长缺失时返回空值，避免把无法测量的工作记成零耗时。

## 为什么不能把所有内存数字相加

同一张贴图可能同时计入引擎的设备本地分配、驱动报告的已用堆和流送系统的驻留块。[渲染线程采样](../../crates/engine-render-core/src/gpu_scene/memory.rs#L18) 分别保留这些观察所需的分配、预算和暂存信息。[压力状态](../../crates/engine-telemetry/src/memory.rs#L128) 将驱动用量与驱动预算比较，再将引擎本地分配与目标比较。任一指标达到相应压力即可升级。驱动预算不可用时回到本地分配和堆容量。退出阈值留有余量，避免在边界附近来回跳。

暂存环占用还包含对齐空隙和未退役的复制。待删除数量按时间线记录计数，一条记录能持有多项分配。判断是否泄漏时，应先等相关帧退役，再比较同一口径的存活量。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-jobs](engine-jobs.md) |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-runtime](engine-runtime.md)、[engine-ui](engine-ui.md) |

## 验证

[重叠指标与滞回](../../crates/engine-telemetry/src/memory.rs#L174) 检查压力计算，[交接测试](../../crates/engine-jobs/src/triple_buffer.rs#L97) 检查最新值交付。分别验证基础包和带桥接的构建，再查看发布依赖。

```powershell
cargo test --locked -p engine-telemetry --no-default-features
cargo test --locked -p engine-telemetry --features bridge
cargo test --locked -p engine-jobs triple_buffer_handoff
cargo tree --locked -p engine-ui -e normal --depth 1
```

需要定位某次 GPU 峰值时，按记录自身的帧号去查 [队列与时间戳](engine-rhi-vulkan.md)，再回看对应的系统图。冻结面板只保留当时收到的记录，不会把各来源重新同步到同一帧。
