# engine-rhi-vulkan · 从执行包到真实队列、完成信号与计时

[模块索引](../modules.md) · [包清单](../../crates/engine-rhi-vulkan/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [GPU 内存专题](../gpu-memory.md) · [读执行图](../lighting/passes.md)

先看一个能在 Afterlight 中观察到的交接。`ClusteredLightGridCullPass` 生成局部灯候选，`MegaLightsGenerate` 随后读取。在这次开启队列重叠的捕获里，前者在异步计算队列，后者在图形队列。两者都是计算派发。**着色器种类说明它做什么，提交批次才说明在哪里执行。**

[渲染核心](engine-render-core.md) 编译资源依赖和队列计划。Vulkan RHI 接住已经编排好的 [RhiFramePacket](../../crates/engine-rhi-vulkan/src/commands.rs#L534)，处理设备资源、命令录制、实际队列提交、完成通知和显示。追一次光照交接时，可以从批次向前查谁提供输入，也能向后查谁必须等它。

## 先确认设备提供了哪些队列

[设备创建](../../crates/engine-rhi-vulkan/src/device.rs#L102) 先让扩展提供者申报需要的实例和设备扩展，再检查硬件能力。主队列族必须同时支持图形和计算。可用时另选不带图形能力的计算族，以及不带图形和计算能力的传输族。没有独立选择时，相应工作使用主族。本实现从选中族取索引零的队列，因此核对实际并发时要同时看 `family` 和 `queue_index`。

Mesh Shader、缓冲原子能力、簇加速结构和时间戳可用性分别检查。一台设备能运行普通网格不代表所有高级路径都生效。[簇光追能力探测](../../crates/engine-rhi-vulkan/src/mega.rs#L30) 还检查加速结构、射线查询等扩展与特性位。哪些光照功能请求这些能力由上层决定。

## 一份执行包怎样进入 GPU

### 录制前先确定哪些东西可以复用

[WorkerCommandPools](../../crates/engine-rhi-vulkan/src/commands.rs#L10) 按工作线程和帧槽分配次级命令缓冲。几何绘制可先并行录制，再由主命令缓冲在动态渲染范围内执行。[批次池](../../crates/engine-rhi-vulkan/src/batch_pool.rs) 为队列录制提供本轮独立的缓冲和事件。合并相邻绘制范围时，仍要带上其中各个工作的名字。

[prepare_submission](../../crates/engine-rhi-vulkan/src/commands.rs#L548) 检查批次依赖、分离屏障事件和外部派发的输出约束。如果最后还有未被图形队列等待的计算批次，就把它接回最终图形批次。必要时补一个空的图形批次。否则图形时间线可能已经宣布“这一帧完成”，计算队列却还在读准备回收的表。

[enqueue](../../crates/engine-rhi-vulkan/src/rhi_thread.rs#L153) 将时间线值的预留和入队顺序串起来。RHI 线程收到后，[等待帧槽](../../crates/engine-rhi-vulkan/src/rhi_thread.rs#L336) 检查这个槽上一次图形及计算提交的完成值。等待结束才能读取旧查询结果、重置池和回收已到期资源，其他槽的工作可以继续。

### 新贴图和旧图集要走不同上传路径

上传从 [暂存环](../../crates/engine-rhi-vulkan/src/resources.rs#L505) 取得一段 CPU 能写、GPU 能读的空间。写指针可以绕到开头，不能碰到仍在被 GPU 使用的范围。提交时把已写区间与完成值关联，时间线经过后才能挪动回收边界。

- 新图像起始布局为 `UNDEFINED`。[上传屏障](../../crates/engine-rhi-vulkan/src/rhi_thread/uploads.rs#L22) 允许传输队列复制内容，图形队列等待传输信号，再把图像切到着色器可采样的布局。
- 已驻留的虚拟纹理图集可能仍被上一帧读取。在 [图形批次开头](../../crates/engine-rhi-vulkan/src/rhi_thread.rs#L581) 排好先前采样与本次复制的次序，写完再恢复可采样状态。共享表覆盖也需要保护上一次读取。

时间线负责表达“哪次提交已经到达”，屏障负责说明“哪些访问、布局和范围要交接”。只等待一次 CPU 录制结束，不能替代这两件事。

### 把计划变成真实等待

[record_pass](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs#L18) 将屏障、绘制、计算、间接派发和复制写进命令缓冲。直接屏障、设置事件和等待事件复用同一套访问转换。[提交批次](../../crates/engine-rhi-vulkan/src/rhi_thread.rs#L736) 按来源批次取出需要等待的信号值和消费阶段，组装 Vulkan 等待与信号列表。

回到开头的灯网格。一次捕获的顺序如下，具体批次编号会随功能开关改变。

```mermaid
flowchart LR
  A["图形队列准备共享输入"] --> B["计算队列筛选灯光"]
  A --> C["图形队列处理独立阴影工作"]
  B --> D["图形队列生成直接光样本"]
  C --> D
```

在这份报告里，灯网格批次等待准备输入的图形批次，直接光批次又等待灯网格批次。中间的阴影工作可以利用这段时间。没有显式 `wait_batches` 的行仍受同一队列的提交与屏障约束。有没有真正重叠还受硬件占用、等待阶段和工作量影响。

## 图像、描述符和加速结构谁来回收

[设备分配入口](../../crates/engine-rhi-vulkan/src/memory.rs#L136) 记录用途、真实分配大小和内存类型。图像本身、视图、绑定槽、底层分配可以有不同寿命。[临时堆](../../crates/engine-rhi-vulkan/src/resources/images.rs#L8) 允许不同生命期的图像使用重合的字节区间。同时存活的图像则要满足对齐且不能互相覆盖。图编译器必须知道和 Vulkan 实际绑定一致的范围。

换掉一张贴图时，即使新材质已指向新槽，前一帧的命令还可能读旧槽。[描述符退役](../../crates/engine-rhi-vulkan/src/resources.rs#L352) 先登记退役值，[回收](../../crates/engine-rhi-vulkan/src/resources.rs#L410) 只把满足完成条件的槽放回可分配集合。CPU 端移除引用和 GPU 端可以安全复用是两个时间点。

簇光追还要分清两种模板。[预处理拓扑](../../crates/engine-render-core/src/cluster_templates.rs#L141) 缓存设备无关的局部索引和簇范围。[设备编译](../../crates/engine-rhi-vulkan/src/mega.rs#L498) 根据设备约束生成原生模板、用顶点地址实例化簇，再构建底层加速结构。[常驻数据与临时资源](../../crates/engine-rhi-vulkan/src/mega.rs#L439) 分开管理。构建暂存区随帧槽退役，顶层结构仍引用的底层地址必须保持有效。

开启 [资源生命周期校验](../../crates/engine-rhi-vulkan/src/validation.rs#L19) 后，系统记录句柄的代际与父子关系。[提交校验](../../crates/engine-rhi-vulkan/src/validation/frame.rs#L59) 检查图像、缓冲范围、间接参数和可识别的设备地址，全部通过才预留信号值。这样被拒绝的帧不会留下永远无法到达的等待值。执行前还会复查。着色器运行时自行拼出的地址仍需结合实际 GPU 验证来排查。

## 外部计算出错或窗口暂时不可用

[ExternalDispatch](../../crates/engine-rhi-vulkan/src/commands.rs#L433) 同时携带外部录制对象和备用计算。提交前要求有可写输出、有效的备用派发，并使用图形主命令缓冲。[外部调用分支](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs#L59) 收到错误后先隔开可能已记录的写入，再用备用计算覆盖结果。后续系统因此仍能读取完整图像。一次 `External` 区间看不到第三方库内部每个派发的耗时。具体接入见 [NGX](render-ngx.md)。

窗口模式需要 [获取交换链图像](../../crates/engine-rhi-vulkan/src/swapchain.rs#L224)，在最终图形批次复制显示图并提交呈现。窗口最小化或暂时无法获取时可以跳过本次显示。`present_source` 只在交换链接受提交时记录源尺寸。离屏回读另走复制与等待流程。超分时应把呈现源与显示分辨率对照，内部着色尺寸可以更小。

## 读一次 GPU 计时

[时间戳采集](../../crates/engine-rhi-vulkan/src/profiler.rs#L220) 在实际提交的批次和工作边界写时间戳。帧槽退役后，[解析](../../crates/engine-rhi-vulkan/src/profiler.rs#L363) 用对应队列的有效位宽处理回绕，再按设备时间戳周期换算。缺少可靠时间戳时保留空值。重新开始一次捕获后，旧会话的迟到结果也不会混入新报告。

- 想定位一个具体 Pass，先按 `frame`、`queue`、`batch`、`pass` 和同名出现次序定位。默认 `Isolated` 在部分计时边界加入同步，减少前序写入被算到后续消费者的情况，也会改变正常重叠。
- 想看日常提交节奏，使用 `--gpu-overlap`。`gpu_ms` 是两个边界之间的区间，里面可能有屏障和等待。`queue_start_ms` 使用各队列自己的起点，不可跨队列直接相减。
- 想判断慢帧由谁阻塞，结合 [执行图](../system-graphs.md) 的实际批次、`wait_batches` 和 [Trace](engine-telemetry.md) 里的 CPU 等待。仅凭每行耗时相加推不出总帧时。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md)、[engine-telemetry](engine-telemetry.md) |
| 上层使用者 | [engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[render-geometry](render-geometry.md)、[render-ngx](render-ngx.md)、[render-shadow](render-shadow.md) |
| 仅测试时使用本包 | [citadel-studio](citadel-studio.md)、[render-lighting](render-lighting.md) |

## 验证

[尾批回接](../../crates/engine-rhi-vulkan/src/commands.rs#L653)、[新旧图像上传](../../crates/engine-rhi-vulkan/src/rhi_thread/uploads.rs#L107)、[槽位保护父资源](../../crates/engine-rhi-vulkan/src/validation/tests.rs#L97) 和 [跨队列时间戳](../../crates/engine-rhi-vulkan/src/profiler.rs#L400) 可分别检查四条约束。

```powershell
cargo test --locked -p engine-rhi-vulkan
```

具备 Vulkan 设备和 Afterlight 资产时，在相同场景和相同功能开关下分别采样。先看模式、实际队列和等待边，再比较同一工作在两份报告里的区间。

```powershell
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/rhi-isolated.csv
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/rhi-overlap.csv --gpu-overlap
```
