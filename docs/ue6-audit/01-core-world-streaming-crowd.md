# 01. Core 并发与内存基座、StateStream、世界流送、Mass 人群与 PCG 源码深度审计

[UE6 文档中心](README.md) · [全景架构](architecture.md) · [29 模块索引](modules.md) · [模块边界](module-boundaries.md) · [02 物理/Mover/UAF](02-physics-mover-uaf.md) · [03 几何/材质/阴影/RHI](03-geometry-material-shadow-rhi.md) · [04 UE6 光照/后处理](04-lighting-lumen-lumenpt-megalights-post.md) · [05 26模块改进方案](05-engine-gap-analysis-and-roadmap.md) · [06 《巫师 4》演示蓝图](06-witcher4-demo-feasibility-and-scene-plan.md)

> **源码审计基线**：本文全部路径相对于本地只读仓库 `D:\resource\code\UnrealEngine\`（`UE 5.10.0`，分支 `UE5`，提交 `e9e1a53c0`）。文中所有类/结构体名、常量、位域宽度、数学公式与同步边界均经源码逐行核实。

> **按模块独立深读入口（9 篇独立手册）**：本篇专题涵盖的 9 大核心模块均已拆分为包含文件树、位布局、数学推导、运行流、`.Build.cs` 依赖边界与 CVar 索引的独立深度手册：

| 模块独立手册 | 核心覆盖范围 |
| :--- | :--- |
| [`Core` Concurrency & Memory](./modules/core-concurrency-memory.md) | `LowLevelTasks` 工作窃取调度器、`FWaitingQueue`、`UE::Tasks::FPipe`、LWC 坐标桥与 `FMallocBinned3` |
| [`AutoRTFM`](./modules/autortfm.md) | 编译器协同软件事务内存（STM）、开放/封闭事务嵌套、事务锁与无损原子回滚 |
| [`CoreUObject`](./modules/coreuobject-reflection.md) | 反射元数据、分块对象池、增量可达性 GC 与 ZenLoader / IoStore 异步加载 |
| [`StateStream`](./modules/statestream.md) | 无锁跨线程状态流、`FPow2ChunkedArray`、CoW `FTick` 快照与时间连续插值复制 |
| [`WorldPartition` & `HLOD`](./modules/world-partition-hlod.md) | 开放世界空间分块、异步流送决策与 5 帧 Nanite/VT 资源预热交接 |
| [`FastGeoStreaming`](./modules/fastgeo-streaming.md) | 零 `UActorComponent` 静态几何容器与异步直写 `FScene` / Chaos 管线 |
| [`MassEntity` & `MassLOD`](./modules/mass-entity-lod.md) | 128 KiB SoA 分块 ECS 内核、冲突着色调度与 250 桶变帧率 LOD |
| [`MassCrowd`、`ZoneGraph` & `SmartObjects`](./modules/mass-crowd-zonegraph.md) | 力驱动 CPA 预测避让、贝塞尔/Dubins 车道图与交互槽位占座 |
| [`PCG`、`PCGCompute`、`PCGFastGeoInterop` & `PCGBiomeCore`](./modules/pcg.md) | 分层时间片程序化图、GPU 计算核与零 UObject 直写 GPUScene |

---

## 1. `Core` 并发与内存基座

`Core` 层为 UE 5.10 上层所有子系统提供四大基础能力：**细粒度无锁任务调度（`LowLevelTasks` / `UE::Tasks`）**、**大世界坐标精度桥梁（`FLargeWorldRenderPosition`）**、**编译器协同的软件事务内存（`AutoRTFM`）**，以及**无锁 TLS 分箱虚拟内存分配器（`FMallocBinned3`）**。

---

### 1.1 `LowLevelTasks` 工作窃取调度器、`FWaitingQueue` 与 `UE::Tasks::FPipe`

#### (a) 模块作用与定位
`LowLevelTasks` 是 UE 5.x 取代旧版 TaskGraph 底层锁队列的新一代低开销并发调度核心；`UE::Tasks`（`FTaskBase`、`FPipe`）构筑在其上，为 WorldPartition、FastGeoStreaming、StateStream、MassEntity、PCG、Chaos 与 UAF 提供统一的 DAG 依赖、嵌套任务、串行管道与命名线程派发能力。

* **核心源码**：
  * `Engine/Source/Runtime/Core/Public/Async/Fundamental/Scheduler.h` & `Core/Private/Async/Fundamental/Scheduler.cpp`
  * `Engine/Source/Runtime/Core/Public/Async/Fundamental/LocalQueue.h`
  * `Engine/Source/Runtime/Core/Public/Async/Fundamental/WaitingQueue.h` & `Core/Private/Async/Fundamental/WaitingQueue.cpp`
  * `Engine/Source/Runtime/Core/Public/Async/Fundamental/Task.h`
  * `Engine/Source/Runtime/Core/Public/Tasks/TaskPrivate.h` & `Core/Public/Tasks/Pipe.h`

#### (b) 核心数据结构与位布局

1. **五级任务优先级（`LowLevelTasks::ETaskPriority`）与缓存行任务体（`FTask`）**：
   * 优先级共 5 档：`High (0)`、`Normal/Default (1)`（前两档归入前景队列 `ForegroundCount = 2`）、`BackgroundHigh (2)`、`BackgroundNormal (3)`、`BackgroundLow (4)`（总计 `Count = 5`）。
   * `FTask` 严格对齐并限定为单缓存行大小（`LOWLEVEL_TASK_SIZE = PLATFORM_CACHE_LINE_SIZE`），内含原子状态机：`Ready` / `CanceledAndReady` $\rightarrow$ `Scheduled` / `Canceled` $\rightarrow$ `Running`，杜绝多核伪共享。
2. **本地工作窃取队列与全局溢出队列（`Private::TLocalQueueRegistry<NumLocalItems, MaxLocalQueues>`）**：
   * 默认 `MaxLocalQueues = 1024`，`NumLocalItems = 1024`（开启 `AGGRESSIVE_MEMORY_SAVING` 时降为 `512`）。
   * 每个 `TLocalQueue` 持有 5 条按优先级索引的有界双端无锁队列 `TWorkStealingQueue2<FTask, NumLocalItems>`，外加 5 条全局无锁溢出队列 `FAAArrayQueue<FTask>`（配备每线程危险指针 `DequeueHazard`）。
   * `TWorkStealingQueueBase2` 将 `Head`、`Tail` 与 `ItemSlots[NumItems]` 以 `alignas(PLATFORM_CACHE_LINE_SIZE * 2)` 隔离在不同双缓存行中，避免所有权线程与窃取线程的缓存行乒乓；槽位值编码为 `{Free = 0, Taken = 1, ptr > 1}`。
3. **`FWaitingQueue::State`（64 位无锁原子等待状态位布局）**：
   * 节点池 `NodesArray` 中每个 `FWaitEvent` 以 `alignas(64)` 对齐，含 `Next`、`Epoch`、`State (NotSignaled / Waiting / Signaled)`、`FEventRef (ManualReset)` 与 `bIsStandby`。
   * `FWaitingQueue::State` 将 **等待栈顶、预等待计数、挂起信号数与 22 位 ABA 纪元** 无锁打包进单个 `std::atomic<uint64>`（`WaiterBits = 14`，`StackMask = (1ull << 14) - 1 = 0x3FFF` 表示空栈）：

| 位区间 | 位宽 | 字段/掩码常量 | 语义说明 |
| --- | --- | --- | --- |
| `[0..13]` | 14 bit | `StackMask` | 已提交休眠的 waiter 链表栈顶索引（索引 `NodesArray`，`0x3FFF` 表示空栈） |
| `[14..27]` | 14 bit | `WaiterMask` (`WaiterShift = 14`) | 处于 `PrepareWait` 预等待状态的线程计数（在 `StandbyState` 中复用为当前活跃线程数） |
| `[28..41]` | 14 bit | `SignalMask` (`SignalShift = 28`) | 尚未被消费的挂起唤醒信号数（Pending Signals） |
| `[42..63]` | 22 bit | `EpochMask` (`EpochShift = 42`) | 防止栈顶 CAS 出现 ABA 问题的单调递增版本号 |

4. **`UE::Tasks::Private::FTaskBase` 与 `UE::Tasks::FPipe`**：
   * `FTaskBase::NumLocks` 为 32 位原子计数，利用最高有效位 `ExecutionFlag = 0x80000000` 将“执行前依赖计数（前置任务）”与“执行后完成依赖计数（经 `UE::Tasks::AddNested` 挂载的子任务）”复用到同一整数状态机中；同时支持 `EExtendedTaskPriority`（`Inline`、`TaskEvent` 及 GameThread / RenderThread / RHIThread 命名队列）。
   * `UE::Tasks::FPipe` 是极轻量的串行 FIFO 任务链，仅持有 `std::atomic<FTaskBase*> LastTask`、`TaskCount` 与 `FEventCount`；推入新任务时以原子交换将新任务注册为前一个 `LastTask` 的后继，实现零互斥锁的严格有序执行。

#### (c) 具体算法、数学公式与原理解析

1. **双端无锁窃取协议（`TWorkStealingQueueBase2`）**：
   * **本地压栈（Owner `Put`）**：向 `(Head + 1) % NumItems` 以 `release` 语义写入指针并递增 `Head`（满则溢出至全局 `FAAArrayQueue`）。
   * **本地弹出（Owner `Get`，LIFO 保局部性）**：对 `ItemSlots[Head % NumItems]` 执行 CAS 替换为 `Free` 并递减 `Head`。
   * **跨核窃取（Thief `Steal`，FIFO 取最老任务）**：读取 `IdxVer = Tail`，对 `ItemSlots[IdxVer % NumItems]` CAS 替换为 `Taken`，二次校验 `IdxVer == Tail` 后执行 `Tail.fetch_add(1)` 并将槽位清零为 `Free`（若竞争失败则恢复槽位，连续重试达 `GWorkStealingQueueRetryLimit` 后让出）。
2. **线程配比、优先级提升与取任务序（`FScheduler::StartWorkers` / `WorkerLoop`）**：
   * 默认工作线程切分：
     $$N_{\text{fg}} = \text{clamp}(N_{\text{spawn}} - 1,\; 1,\; 2), \qquad N_{\text{bg}} = \max(1,\; N_{\text{spawn}} - N_{\text{fg}})$$
   * 额外预分配 Standby 备用线程池上限：
     $$N_{\text{standby,max}} = \left\lceil N_{\text{workers}} \cdot \max(1.0,\; \texttt{GTaskGraphOversubscriptionRatio}) \right\rceil$$
   * **三段式出队与尾续内联**：
     1. **`TCombinedQueue::Dequeue`**：对优先级 $p \in [0, \text{MaxPriority}-1]$，优先从 `GameThreadLocalQueue->StealLocal(p)` 窃取（主线程从不自泵其本地队列，故工作线程优先消化主线程提交的任务；若 `GTaskGraphGameThreadBoostWorkerThreadPriority >= 0`，工作线程执行主线程前景任务期间会动态提升 OS 线程优先级），随后检查自身 `WorkerLocalQueue->Dequeue(p)`（先本地队列，后全局 `FAAArrayQueue` 溢出队列）。
     2. **`WorkerLocalQueue->DequeueSteal`**：使用 PCG 风格无分支哈希伪随机数生成器选择窃取受害者索引，消除多核同时扫描队列 0 的惊群效应：
        $$S' = S \cdot 747796405\text{U} + 2891336453\text{U}, \qquad R = \left(\left(S' \gg \left((S' \gg 28) + 4\right)\right) \oplus S'\right) \cdot 277803737\text{U}$$
     3. **尾续（Tail Continuation）**：任务执行完成时若返回后继 `FTask*`，调度器直接在当前线程内联执行，省去一次入队与出队开销。
3. **自适应自旋、超额订阅与安全休眠（`FWaitingQueue`）**：
   * 无任务可取时先执行 `PrepareWait` 再二次探查队列，避免丢唤醒（Lost Wakeup）；确认无任务后在 `CommitWait` 中先自旋 `WorkerSpinCycles = 53` 周期，再按 8 个质数等待周期表 `WaitTimes[8] = {719, 991, 1361, 1237, 1597, 953, 587, 1439}` 错峰退避，降低多核同时陷入内核的锁竞争。
   * 真正调用 `Node->Event->Wait()` 休眠前，`EnterWait` 依次执行 `TRACE_CPUPROFILER_EVENT_FLUSH()`、禁止递归超额订阅（`FOversubscriptionAllowedScope(false)`）以及 `FMemory::MarkTLSCachesAsUnusedOnCurrentThread()`；唤醒后立即调用 `FMemory::MarkTLSCachesAsUsedOnCurrentThread()`。
   * 当工作线程因等待 I/O 或同步原语阻塞时，通过 `FOversubscriptionScope` 调用 `WaitingQueue[bg].IncrementOversubscription()` 唤醒或按需创建 Standby 线程，防止线程池死锁与吞吐塌陷。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **与内存分配器协作**：`WaitingQueueImpl::EnterWait` 在线程休眠前主动通知 `FMallocBinned3` 释放/标记当前线程 TLS 缓存为闲置，消除休眠线程长期滞留空闲内存块的问题。
* **驱动全引擎异步并发**：WorldPartition 异步流送评估（`AsyncUpdateStreamingStateTask`）、FastGeoStreaming 的 `FFastGeoAsyncRenderStateJobQueue`（基于 `UE::Tasks::FPipe` + `BackgroundHigh`）、StateStream 异步 GC（`UE::Tasks::Launch`）、MassEntity 并行分块执行（`FProcessingQueue`）与 PCG 图任务调度（`FPCGGraphExecutor`）均以 `LowLevelTasks` 为唯一底层线程池。

---

### 1.2 大世界坐标（LWC）：`FLargeWorldRenderPosition` 分块算法与精度界

#### (a) 模块作用与定位
UE 5.x 在逻辑与物理层全面采用 FP64 坐标以支持公里级至行星级开放世界，但 GPU 渲染管线（`FScene` / `GPUScene` / 着色器）仍以 FP32 为主力算术单元。`FLargeWorldRenderPosition` 定义了统一的**块索引 + 块内相对偏移（Tile + Offset）**表达，将世界空间 FP64 变换安全映射至相对局部 FP32 矩阵，彻底消除远距离顶点抖动与矩阵精度坍塌。

* **核心源码**：`Engine/Source/Runtime/Core/Public/Misc/LargeWorldRenderPosition.h` & `Core/Private/Misc/LargeWorldRenderPosition.cpp`

#### (b) 核心数据结构与位布局
* **核心全局常量**：
  * `UE_LWC_RENDER_TILE_SIZE = 2097152.0`（即 $2^{21}\text{ cm} \approx 20.97152\text{ km}$）。
  * `UE_LWC_RENDER_MAX_OFFSET = 2097152.0 * 0.5 = 1048576.0`（即 $2^{20}\text{ cm} \approx 10.48576\text{ km}$）。
  * CVar `r.PrimitiveHasTileOffsetData`（`GPrimitiveHasTileOffsetData = 1` 默认启用）：为 `1` 时向 GPUScene 上传整数/浮点 Tile + Offset；为 `0` 时退回双浮点模拟（`DFVector3` / `DoubleFloat.h`）。
* **`TLargeWorldRenderScalar<TScalar>` / `FLargeWorldRenderPosition`**：保存 `Tile`（块坐标，可量化存储）与 `Offset`（相对该块中心的局部坐标偏移，严格落在半开区间 $[-2^{20}, +2^{20})$ 内）。

#### (c) 具体算法、数学公式与原理解析

1. **以原点为中心的块拆分（Tile-Offset Splitting）**：
   对任意世界坐标分量 $x$（单位 cm）：
   $$\text{Tile}(x) = \left\lfloor \frac{x}{2^{21}} + 0.5 \right\rfloor, \qquad \text{Offset}(x) = x - \text{Tile}(x) \cdot 2^{21} \in \left[-2^{20},\; +2^{20}\right)$$
   当需要在着色器或 GPUScene 中以量化步长 $Q$ 表示块偏移时：
   $$\text{QuantizedTile}(x, Q) = \frac{1}{Q} \left\lfloor \frac{x}{2^{21}} \cdot Q + 0.5 \right\rfloor$$
2. **相对世界矩阵重基（Relative-World Matrix Rebase）**：
   先在 `Validate` 阶段断言相对原点满足 $|\text{Origin}_i| \le 2^{20}\text{ cm}$，再在 FP64 精度下先平移消除大基数，最后截断为 FP32 `FMatrix44f`：
   * 正向（物体局部 $\rightarrow$ 相对世界）：`MakeToRelativeWorldMatrixDouble(Origin, ToWorld)` $= \mathbf{M}_{\text{ToWorld}} \cdot \mathbf{T}(-\text{Origin})$。
   * 逆向（相对世界 $\rightarrow$ 物体局部）：`MakeFromRelativeWorldMatrixDouble(Origin, FromWorld)` $= \mathbf{T}(\text{Origin}) \cdot \mathbf{M}_{\text{FromWorld}}$。
   * 钳位变体 `MakeClampedToRelativeWorldMatrixDouble`：对 `ToWorld.GetOrigin() - Origin` 逐分量钳位至 $[-2^{20}, +2^{20}]$，防止超距对象产生 NaN 或 FP32 精度雪崩。
3. **理论最大舍入误差界（`Validate` 数学推导）**：
   因为 $|\text{Offset}| < 2^{21}$ 且 IEEE-754 有效数字位数分别为 FP32 的 24 bit 与 FP64 的 53 bit：
   * **FP32 精度界**：保留 $24 - 21 = 3$ 位二进制小数，因此单分量最大量化误差严格满足：
     $$\varepsilon_{\text{FP32}} \le 2^{-(24 - 21)} = 2^{-3} = 0.125\text{ cm}$$
   * **FP64 精度界**：保留 $53 - 21 = 32$ 位二进制小数，因此单分量最大量化误差严格满足：
     $$\varepsilon_{\text{FP64}} \le 2^{-(53 - 21)} = 2^{-32}\text{ cm} \approx 2.33 \times 10^{-10}\text{ cm}$$

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **跨线程高精度到单精度边界**：Game Thread 上的 WorldPartition、MassEntity、PCG 与 Chaos 物理统一在 FP64 世界坐标中演化；经由 `StateStream`、`FastGeoStreaming` 或传统 `UpdatePrimitiveTransform` 跨越 GT $\rightarrow$ RT 边界进入 `FScene` / `GPUScene` 时，以 `FLargeWorldRenderPosition` 拆分为 Tile + FP32 相对矩阵供视图剔除、Nanite 光栅化与阴影投射消费，无需移动整个世界原点（World Origin Rebasing）即可避免全场景重载与物理抖动。

---

### 1.3 `AutoRTFM` 软件事务内存

#### (a) 模块作用与定位
`AutoRTFM`（Automatic Real-Time Functional Memory）是 Epic 专为 Verse 语言与并发/投机式逻辑回滚设计的**编译器插桩级软件事务内存（STM）**。它将函数编译为未插桩的 **Open** 与全写日志插桩的 **Closed** 两套机器码，允许任意 C++ 逻辑在事务块内自由修改堆内存，并在发生失败/冲突时以原子级精确度无损回滚。

* **核心源码**：
  * `Engine/Source/Runtime/AutoRTFM/Documentation/README.md`
  * `Engine/Source/Runtime/AutoRTFM/Private/Transaction.h`、`TransactionInlines.h`、`Transaction.cpp`
  * `Engine/Source/Runtime/AutoRTFM/Private/WriteLog.h` & `HitSet.h`

#### (b) 核心数据结构与位布局

1. **`FHitSetEntry`（64 位写去重表项，`HitSet.h`）**：
   仅用于 `Size <= FHitSet::MaxSize (16 字节)` 的高频小写入去重，严格等于 `sizeof(uintptr_t)`（8 字节）：

| 位区间 | 位宽 | 字段 | 语义说明 |
| --- | --- | --- | --- |
| `[0..47]` | 48 bit | `Address` | 目标写入地址（覆盖 48 位虚拟地址空间） |
| `[48..59]` | 12 bit | `Size` | 写入字节长度 |
| `[60..63]` | 4 bit | `Flags` | 写入属性标记（`EWriteFlags`） |

   `FHitSet` 采用开放寻址线性探测哈希表：初始容量 `InitialCapacity = 64`（`LogInitialCapacity = 6`，内联分配）、线性探测上限 `LinearProbeDepth = 32`、容量上限 `MaxCapacity = 128 MB / 8 = 16,777,216` 项。

2. **`FWriteLog` 双向生长内存块与 64 位 `FRecord` 布局（`WriteLog.h`）**：
   每个 `FBlock` 默认 2048 字节（`DefaultSize = 2048`），采用**双端相向生长（Opposing Growth）**布局：低地址端向上生长保存被覆盖前的原始字节快照（`DataStart -> DataEnd`），高地址端向下生长保存 8 字节 `FRecord` 描述符（`FirstRecord -> LastRecord`），彻底消除数据与元数据之间的固定比例浪费。`FRecord` 依据是否置位 `EWriteFlags::CustomRollback` 支持两种位布局（长度存储为 `Size - 1`）：

| 布局类型 | `[0..47]` Address | Flags 位域 | Size 位域 (`Size - 1`) | 单记录最大覆盖 |
| --- | --- | --- | --- | --- |
| `FRegularRecordLayout` | 48 bit | `[48..49]` (2 bit) | `[50..63]` (14 bit) | 16,384 字节 |
| `FCustomRollbackRecordLayout` | 48 bit | `[48..51]` (4 bit) | `[52..63]` (12 bit) | 4,096 字节 |

#### (c) 具体算法、数学公式与原理解析

1. **双版本编译与 Open/Closed 切换**：
   * Epic 定制版 Clang 对目标函数同时产出 **Open**（无插桩原生指令）与 **Closed**（所有内存写指令前插入 `RecordWrite` 钩子）两个版本。
   * 进入 `AutoRTFM::Transact` 后切入 Closed 路径，间接函数指针通过 `FunctionMap` 动态解析至对应的 Closed 副本；若需调用不可插桩的系统/引擎代码，可通过 `AutoRTFM::Open` / `UE_AUTORTFM_OPEN` 临时逃逸，修改堆状态前必须显式调用 `AutoRTFM::RecordOpenWrite`。
2. **`FTransaction::RecordWrite` 四级快速过滤管线**：
   1. **栈帧过滤**：`IsOnStack(Addr)` 检查地址是否位于当前事务 `FStackRange`（含 ASan fake stack），事务栈内局部写入直接跳过（回滚时栈帧自然弹出）。
   2. **Fibonacci 哈希写去重（`FHitSet`）**：对 `Size <= 16` 的写入，打包 64 位 `k = Entry.Payload()`，用黄金分割常数 `0x9E3779B97F4A7C15` 计算哈希槽：
      $$h(k) = \left(k \cdot \texttt{0x9E3779B97F4A7C15}\right) \gg \left(64 - \log_2 \text{Capacity}\right)$$
      探测步长为 `(Hash + D) & (Capacity - 1)`（$D \in [1, 31]$；并显式 `#pragma clang loop unroll(disable)` 防止 Clang 过度展开劣化指令缓存）。若命中 `Exists`，说明同一地址+尺寸在事务前的原始字节已落盘，直接跳过。
   3. **新分配内存过滤**：`NewMemoryTracker.Contains(Addr, Size)` 拦截本事务内新 `malloc` 出的堆内存（分配时经 `DidAllocate` 登记并挂接 `OnAbort` 释放，事务内 `free` 则推迟至 `OnCommit` 执行），避免为注定随 Abort 整块回收的内存记日志。
   4. **双向写入与相邻合并**：记录落入 `FWriteLog`；若新写入与前一条记录逻辑地址连续且同标记，经 `AppendToLastRecord` 原地合并并仅刷新 `FRecord` 中的 `Size` 位域。
3. **提交、回滚与嵌套事务语义**：
   * **Abort（回滚）**：销毁 `CommitTasks` $\rightarrow$ **LIFO** 执行 `PreAbortTasks` $\rightarrow$ 逆序（`rbegin..rend`）遍历 `WriteLog` 用 `memcpy` 或自定义回调恢复原始内存字节 $\rightarrow$ **LIFO** 执行 `AbortTasks`。
   * **最外层 Commit**：丢弃全部 Abort 任务，**FIFO** 依次执行 `CommitTasks`（含延迟的 `free` 与锁释放）。
   * **嵌套事务 Commit**：将子事务的 `WriteLog` 与 `HitSet` 回放并合并至 `Parent`（过滤掉属于父事务栈帧的地址并相对 `Parent->HitSet` 去重），同时把子事务的 `CommitTasks`、`PreAbortTasks`、`AbortTasks` 与 `NewMemoryTracker` 整体并入父事务。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **事务安全锁协议（`FTransactionallySafeMutex` / `FTransactionallySafeCriticalSection`）**：在事务内获取的互斥锁绝不能在事务内提前释放，解锁操作会被重写为挂入 `CommitTask`，一直持有至**最外层事务 Commit 或 Abort 恢复完毕**才真正释放。此举从根本上防止两类致命数据竞争：（1）未提交的临时写入提前泄露给其他线程；（2）事务 Abort 期间无锁 `Undo()` 恢复堆字节时与外部线程发生写-写撕裂。

---

### 1.4 `FMallocBinned3` 虚拟内存分配器

#### (a) 模块作用与定位
`FMallocBinned3` 是 UE 5.10 在 64 位平台上的核心通用堆分配器。通过**单块连续虚拟地址预留 + 固定 1GB 池步幅**实现零元数据解引用的 $O(1)$ 指针归属判断，配合 64 叉 `FBitTree` 位图索引、无锁每线程 TLS Free-Block Bundle 与多页低尾耗（Tail Waste）小对象分箱表，在高频并发小内存分配场景下兼具极低延迟与极低内存碎片率。

* **核心源码**：
  * `Engine/Source/Runtime/Core/Public/HAL/MallocBinned3.h` & `Core/Private/HAL/MallocBinned3.cpp`
  * `Engine/Source/Runtime/Core/Public/HAL/MallocBinnedCommon.h` & `Core/Private/HAL/MallocBinnedCommon.cpp`

#### (b) 核心数据结构与位布局

1. **虚拟地址空间切分**：
   * 启动时一次性预留连续虚拟地址段 `Binned3BaseVMPtr`，划分为 `UE_MB3_SMALL_POOL_COUNT` 个小池，每池独占 `UE_MB3_MAX_MEMORY_PER_POOL_SIZE` = **1024 MB**（`1ull << 30`，iOS 为 **512 MB**）。
2. **`FPoolInfoSmall`（每 Block 元数据，严格 4 字节，`MallocBinned3.cpp`）**：

| 位区间 | 位宽 | 字段 | 语义说明 |
| --- | --- | --- | --- |
| `[0..1]` | 2 bit | `Canary` | 完整性金丝雀：`Unassigned = 0x3`，`Assigned = 0x1` |
| `[2..16]` | 15 bit | `Taken` | 当前 Block 内已分配出去的 Bin 数量 |
| `[17]` | 1 bit | `NoFirstFreeIndex` | `0` 表示存在空闲 Bin 可读 `FirstFreeIndex`；`1` 表示该 Block 已耗尽 |
| `[18..31]` | 14 bit | `FirstFreeIndex` | 指向块内首个 `FFreeBlock` 对应的 Bin 序号 |

3. **`FFreeBlock`（原地嵌入空闲 Bin 头部，严格 $\le 8$ 字节以兼容最小 8B 档）**：
   包含 `BinSizeShifted`（`BinSize >> 3`）、`PoolIndex`、`Canary`（8 bit，固定魔数 `0xe7`）、`NumFreeBins`（连续未分配 Bin 数）与 `NextFreeBlockIndex`（指向同 Block 下一空闲段，或 `InvalidNextFreeBlock`）。每次分配从该段**顶部向下递减分配**（`--NumFreeBins; return (uint8*)this + NumFreeBins * BinSize;`）。
4. **`FBundleNode`（侵入式 TLS 自由链节点，8 字节，`MallocBinnedCommon.h`）**：

| 位区间 | 位宽 | 字段 | 语义说明 |
| --- | --- | --- | --- |
| `[0..47]` | 48 bit | `NextNodeInCurrentBundle` | 指向同 Bundle 内下一个空闲块 |
| `[48..55]` | 8 bit | `Count` | 当前 Bundle 长度（上限默认 `GMallocBinnedBundleCount = 64`） |
| `[56..63]` | 8 bit | `Reserved` | 显式保留给 ARM 硬件 TBI / MTE 指针标签特性 |

5. **大块元数据 `FPoolInfo`**：通过 `FPtrToPoolMapping` 移位哈希表索引，使用 32 位 `Canary`（`0x17ea5678` / `0x39431234`）校验合法性。

#### (c) 具体算法、数学公式与原理解析

1. **零解引用 $O(1)$ 池索引与 OS 分配判别**：
   给定任意指针 `Ptr`，只需一次减法与右移即可得到池索引，无需访问任何页表或哈希表：
   $$\text{PoolIndex}(\text{Ptr}) = \left(\text{uintptr}(\text{Ptr}) - \text{uintptr}(\texttt{Binned3BaseVMPtr})\right) \gg \texttt{UE\_MB3\_MAX\_MEMORY\_PER\_POOL\_SIZE\_SHIFT}$$
   $$\text{IsOSAllocation}(\text{Ptr}) \iff \text{PoolIndex}(\text{Ptr}) \ge \texttt{UE\_MB3\_SMALL\_POOL\_COUNT}$$
   对池内任意地址，块号与块首地址可由固定步幅直接反推：
   $$\text{BlockIndex} = \left\lfloor \frac{\text{uintptr}(\text{Ptr}) - \text{uintptr}(\text{PoolStart})}{\text{NumMemoryPagesPerBlock} \cdot \text{OsAllocationGranularity}} \right\rfloor$$
2. **52 / 77 档精确小对象尺寸表（`FSizeTableEntry::FillSizeTable`）**：
   最小档 `UE_MBC_MIN_BIN_SIZE = 8`，标准对齐 16 字节（8B 档为 8 字节对齐），位移 `UE_MBC_BIN_SIZE_SHIFT = 3`，基准页 `UE_MB3_BASE_PAGE_SIZE = 4096`。预定义 **52 档小池**（`UE_MBC_NUM_LISTED_SMALL_POOLS = 52`，最大 `28672` B）按 1~7 个 4KB 页组合，刻意选取能整除或近整除对应多页块大小的尺寸以最小化块尾浪费：

| Block 大小（4KB 页数） | 档数 | 精确 Bin 字节尺寸列表（最终合并后整体按升序排列） |
| --- | --- | --- |
| **4 KB**（1 页） | 28 档 | `8, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 288, 320, 368, 400, 448, 512, 576, 672, 816, 1024, 1360, 2048, 4096` |
| **8 KB**（2 页） | 5 档 | `736, 1168, 1632, 2720, 8192` |
| **12 KB**（3 页） | 6 档 | `1536, 1744, 2448, 3072, 6144, 12288` |
| **16 KB**（4 页） | 3 档 | `3264, 5456, 16384` |
| **20 KB**（5 页） | 3 档 | `5120, 10240, 20480` |
| **24 KB**（6 页） | 1 档 | `24576` |
| **28 KB**（7 页） | 6 档 | `4768, 5728, 7168, 9552, 14336, 28672` |
| **扩展大页档**（当 `UE_MB3_USE_CACHED_PAGE_ALLOCATOR_FOR_LARGE_ALLOCS == 0`） | +25 档 | 以 4 KB 等步长追加 `32768, 36864, ..., 131072`（`UE_MB3_MAX_SMALL_POOL_SIZE = 128 KB`），合计 **77 档** |

3. **64 叉 `FBitTree` 位图加速块分配**：
   每个 `FPoolTable` 维护两棵 64 叉层级位树：`BlocksAllocatedBits`（已提交物理页的 Block）与 `BlocksExhaustedBits`（已满的 Block）。中间层每个 bit 为 `1` 代表其子树 64 个子节点**全部已满**；分配新块时利用硬件指令 `CountTrailingZeros64` 逐层下行，时间复杂度仅 $O(\log_{64} N)$（对 26 万个 4KB 块仅需 3 层访存）。
4. **TLS Bundle 与大内存路径**：
   * 热路径在 `FPerThreadFreeBlockLists`（`thread_local`）内完全无锁完成；当单池缓存积攒满一个 Bundle（最多 `64` 项，上限 `64 KB` / 激进省内存模式下 `8 KB`）时批量刷入全局 `TGlobalRecycler`，避免每次释放争抢 `FPoolTable::Mutex`。
   * 超出小池范围的大分配在 Windows / Android / iOS 上走 `TCachedOSPageAllocator<64, 64MB>` 缓存 OS 页面以规避频繁 `VirtualAlloc`/`mmap` 系统调用，否则直接交由 OS VM。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **两级锁边界**：线程本地分配/释放零锁；跨越 Bundle 阈值向 `TGlobalRecycler` 回收或向 `FPoolTable` 申请新 Block 时仅锁定单个尺寸档的 `FPoolTable::Mutex`，不同尺寸档之间完全并行无竞争。
* **与 `LowLevelTasks` 联动**：如 1.1 节所述，工作线程进入休眠前调用 `FMemory::MarkTLSCachesAsUnusedOnCurrentThread()`，配合 `GMallocBinnedFlushRegisteredThreadCachesOnOneThread` 使闲置线程缓存可被全局回收，支撑全引擎大并发无抖动运行。

---

## 2. `StateStream` 无锁跨线程状态流

### (a) 模块作用与定位
在传统 Unreal 架构中，Game Thread（GT）通过 `UPrimitiveComponent::SendRenderTransform_Concurrent()` 逐个入队渲染命令来驱动 Render Thread（RT）的 `FPrimitiveSceneProxy`，不仅深度耦合 `UObject` 生命周期与锁，而且帧率不对齐时难以优雅插值。`StateStream` 是 UE 5.x/6 面向去 UObject 化、无锁跨线程复制与多帧率解耦设计的通用状态发布框架：GT 按仿真 Tick 发布**不可变 Copy-on-Write（CoW）快照**，RT 按自身渲染时间戳做**连续插值**并直接驱动 `FScene` / `FSkeletalMeshObject`，淘汰传统 GT$\rightarrow$RT Proxy 推送锁。

* **核心源码**：
  * `Engine/Source/Runtime/StateStream/Public/`: `StateStream.h`、`StateStreamManager.h`、`StateStreamManagerImpl.h`、`GenericStateStream.h`、`StateStreamStore.h`、`Pow2ChunkedArray.h`、`StateStreamHandle.h`、`StateStreamDefinitions.h`、`TransformStateStreamImpl.h`、`TransformStateStreamMath.h`
  * `Engine/Source/Runtime/StateStream/Private/`: `StateStreamManagerImpl.cpp`、`StateStreamHandle.cpp`、`TransformStateStreamImpl.cpp`
  * `Engine/Source/Runtime/Engine/Public/StateStream/`: `StaticMeshStateStream.h`、`SkinnedMeshStateStream.h`、`ParticleSystemStateStream.h`、`SkyAtmosphereStateStream.h`、`ExponentialHeightFogStateStream.h`
  * `Engine/Source/Runtime/Renderer/Private/StateStream/`: `StaticMeshStateStreamImpl.h/.cpp`、`SkinnedMeshStateStreamImpl.h/.cpp`、`SkyAtmosphereStateStreamImpl.*`、`ExponentialHeightFogStateStreamImpl.*`
  * 帧级挂载点：`Engine/Source/Runtime/Engine/Private/World.cpp`、`LevelTick.cpp`、`Engine/Source/Runtime/Renderer/Private/Renderer.cpp`、`SceneRendering.cpp`（L5417–5423）

### (b) 核心数据结构与位布局

1. **UHT 代码生成三元组**：
   每类流继承 `TStateStream<Settings>`（同时实现 `IStateStream`、`Settings::InterfaceType` 与 `IStateStreamHandleOwner`），围绕 UHT 自动生成的三种结构体组织：
   * `USTRUCT(StateStreamStaticState)`：创建期不可变静态描述（如资产引用、拓扑配置）。
   * `USTRUCT(StateStreamDynamicState)`：带逐属性 Dirty 位掩码的动态状态，支持增量 `Apply` 与双状态 `Interpolate`。
   * `USTRUCT(StateStreamHandle)`：强类型句柄包装 `FStateStreamHandle`。
2. **`FPow2ChunkedArray<T, MinSize = 16, MaxSize = 16777216>`（引用永不失效的无锁倍增分桶数组）**：
   拥有 `std::atomic<uint32> Size` 与定长桶指针数组 `volatile int64 Buckets[BucketCount]`（其中 `SkipCount = CeilLogTwo(MinSize) = 4`，`BucketCount = CeilLogTwo(MaxSize) - SkipCount + 1 = 21`）。由于旧桶永不 `realloc` 迁移，GT 并发新增元素时，RT 通过索引或裸指针读取已有元素严格线程安全。
   对任意元素下标 $i$ 与桶号 $b$，精确映射公式为：
   $$\text{BucketIndex}(i) = \left\lfloor \log_2\left(\left\lfloor \frac{i}{16} \right\rfloor + 1\right) \right\rfloor$$
   $$\text{BucketStart}(b) = \begin{cases} 0 & b = 0 \\ 16\left(2^b - 1\right) & b > 0 \end{cases}, \qquad \text{BucketSize}(b) = \max\left(\text{MinSize},\; 2^{b + \lceil \log_2 \text{MinSize} \rceil}\right)$$
   $$\text{BucketOffset}(i) = i - \text{BucketStart}\left(\text{BucketIndex}(i)\right)$$
   *验证*：$b=0 \Rightarrow [0, 16)$ 大小 16；$b=1 \Rightarrow [16, 48)$ 大小 32；$b=2 \Rightarrow [48, 112)$ 大小 64，全程 $O(1)$ 算术寻址。分配新槽时以 `Index = Size++` 原子占位，遇到空桶时 `Malloc` 后用 `InterlockedCompareExchange` 发布（CAS 失败则释放自身冗余分配）。
3. **`TStateStreamStore<T>` 与双仓库模型**：
   在 `FPow2ChunkedArray<T>` 之上套一层侵入式自由链表（`FirstFreeIndex`，仅在 Pop/Push 自由链表节点时短暂使用 `FRWLock`）。每个 `TStateStream` 维护两座 Store：
   * **`Instances`**：存放 `FInstance`，包含 `StaticState`、`RefCount`、`CreateTick`、`DeleteTick`、RT 专属 `TOptional<FDynamicState> RendDynamicState` 与 `void* UserData`。
   * **`DynamicStates`**：存放各个 Tick 的动态状态版本，一旦对应 Tick 封口即变为**严格只读不可变对象**。
4. **`FStateStreamHandle`（16 字节跨流依赖句柄，`StateStreamHandle.h`）**：

| 偏移 | 类型 | 字段 | 语义说明 |
| --- | --- | --- | --- |
| `+0` | `IStateStreamHandleOwner*` | `Owner` | 指向所属流实例，供 `Update`/`Edit`/`Render_GetUserData` 虚派发 |
| `+8` | `uint32` | `IsInternal` | `0` 为 GT 外部持有句柄（参与引用计数）；`1` 为内部/RT 副本（禁止修改 GT 引用计数） |
| `+12` | `uint32` | `Id` | 1-based 实例槽号（`InstanceIndex + 1`，`0` 表示无效句柄） |

   当句柄被复制到动态状态快照或传给 RT 时，经 `FStateStreamCopyContext` 自动调用 `MakeInternal()` 将 `IsInternal` 置 `1`，既避免 RT 析构时竞争 GT 的 `RefCount`，又让 RT 侧通过 `Handle.Render_GetUserData()` 以 $O(1)$ 直接查出被依赖流的渲染对象指针（例如 StaticMesh 流直接解析其父级 `FTransformObject*`）。

### (c) 具体算法、数学公式与原理解析

1. **GT 侧 Copy-on-Write `FTick` 快照发布**：
   * `UWorld` 在 `FRendererStateStreamManager` 上注册独立 Lane（`Game_SetLaneUserData(LaneId, Scene)`）。
   * `LevelTick.cpp` 每帧边界驱动 `Game_EndTick(RealTimeSeconds, LaneId)` $\rightarrow$ `Game_BeginTick(LaneId)`。
   * **`Game_BeginTick`**：分配新 `FTick`（`Index = TickCounter++`），浅拷贝 `NewestAvailableTick->DynamicStates` 的索引数组（未修改实例共享旧索引，零深拷贝开销），并清零位图 `ModifiedInstances`（`TBitArray<>`）。
   * **`Handle.Edit()` / `Handle.Update(Ds)`（Copy-on-Write）**：若当前 Tick 的 `ModifiedInstances[idx]` 为 `0`，则在 `DynamicStates` Store 中分配一份新的 `FDynamicState` 拷贝并覆写 `CurrentTick->DynamicStates[idx]`，同时置位 `ModifiedInstances[idx] = true` 并将旧版本内的依赖句柄置为 `Internal`。所有历史已闭合 `FTick` 及其指向的 `DynamicStates` 绝对不可变。
   * **`Game_EndTick(AbsoluteTime)`**：写入 `CurrentTick->Time`，将其挂入 `NewestAvailableTick->NextTick`，最后原子推进 `NewestAvailableTick` 指针完成发布。
2. **RT 侧无锁消费、多 Tick 合并与时间插值**：
   * 在渲染视图准备阶段（`SceneRendering.cpp:5418`），GT 仅派发一条渲染命令，调用 `StateStreamManager->Render_Update(RealTimeSeconds)`，紧接 `StateStreamManager->Render_GarbageCollect(true)`（以 `UE::Tasks::Launch` 投递至后台线程异步回收）。
   * `TStateStream::Render_Update(AbsoluteTime)` 沿 `FTick` 链表从 `RendTick` 推进至覆盖渲染时间戳 $t_{\text{render}}$ 的目标节点；若一次渲染跨越多帧仿真 Tick，只需将沿途 `FTick::ModifiedInstances` 位图按位 OR 合并，无需逐 Tick 重演中间态。
   * 在 `ApplyChanges` 中计算线性时间插值因子：
     $$\alpha = \frac{t_{\text{render}} - t_{\text{prev}}}{t_{\text{tick}} - t_{\text{prev}}}$$
     调用 `Ds.Interpolate(Context, From, To)`（在 `TransformStateStreamMath.h` 中对 `FTransform` 及骨骼数组 `TArray<FTransform>` 执行 `FTransform::Blend`）。
   * 随后批量派发 `Render_OnCreateInline`、`Render_OnUpdateInline` 与 `Render_OnDestroyInline`。同一帧内既创建又销毁的瞬态实例通过 `DeferredDestroys` 延迟至 `Render_PostUpdate` 处理（若流开启 `SkipCreatingDeletes = true` 则直接跳过创建与销毁双操作）。
3. **异步延迟垃圾回收（`Render_GarbageCollect`）**：
   安全回收严格早于 `RendTickUsed` 的历史 `FTick` 链表，将被覆盖淘汰的旧 `DynamicStates` 槽位与已终结的 `FInstance` 槽位归还给 `TStateStreamStore` 自由链表。

### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **零 UObject 直通渲染器三连链**：
  1. **`FTransformStateStreamImpl`（`Id = 1`）**：在 RT 侧维护纯原生 `FTransformObject` 父子层级树与侵入式双向链表 `FTransformObjectListener`；变换、可见性或骨骼数组更新时通过 `OnTransformObjectDirty()` 精准广播下游监听者。
  2. **`FStaticMeshStateStreamImpl`（`Id = 2`，依赖 `TransformStateStreamId`）**：在 RT 侧用 `FStaticMeshSceneProxyDesc` 构造 `FStaticMeshSceneProxy`，并直接调用 `Scene.AddPrimitive(&Object.PrimitiveSceneDesc)` 注入 `FScene` / `GPUScene`，全程零 `UObject` 读取与零 Proxy 锁。
  3. **`FSkinnedMeshStateStreamImpl`**：通过 `FSkinnedMeshSceneProxyDesc` 构造 `FSkeletalMeshObject` 与 `FSkinnedMeshSceneProxy`，直接把插值后的 `FTransformObject::Info::BoneTransforms` 喂给 `MeshObject->Update(...)` 与 `Scene.UpdatePrimitiveTransform_RenderThread(...)`，并在 `Render_PostUpdate()` 末段调用 `Scene.GetSkeletalMeshUpdater()->PushChangesToStream()` 统一刷新 GPU 蒙皮流。
* **同步边界总结**：GT 是唯一推进 `NewestAvailableTick` 的单生产者；RT 仅通过只读消费已闭合 `FTick` 读取不可变 `DynamicStates`，再由异步后台 GC 依据 `RendTickUsed` 滞后水位回收旧内存，构成典型的 **Single-Producer Snapshot + Multi-Frame Read-Only Consumer + Deferred Epoch Reclamation** 无锁架构。

---

## 3. `WorldPartition`、`HLOD` 与 `FastGeoStreaming`

UE 5.10 的开放世界流送由三层环环相扣组成：**空间哈希/松散层次网格划分**决定单元归属与流送优先级，**HLOD 预热切换**消除远近替换时的 Nanite/VT 闪烁，而实验性但极具里程碑意义的 **`FastGeoStreaming`** 则在烘焙阶段将静态几何彻底剥离 `AActor` / `UActorComponent`，运行时异步直写 `FScene` / `GPUScene` 与 Chaos 物理场景。

---

### 3.1 空间哈希网格（`FSquare2DGridHelper`）与松散层次网格（`URuntimePartitionLHGrid`）

#### (a) 模块作用与定位
负责将大世界海量静态与动态 Actor 划分为空间局部化的流送单元（`UWorldPartitionRuntimeCell`），平衡单单元加载包体、剔除精度与跨格边界大型物体的上浮层级。UE 5.10 同时保留经典 `UWorldPartitionRuntimeSpatialHash`（基于 `FSquare2DGridHelper`）与 5.4+/5.10 演进继任者 `UWorldPartitionRuntimeHashSet`（基于 `URuntimePartitionLHGrid`）。

* **核心源码**：
  * `Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionRuntimeSpatialHash.h` & `Private/WorldPartition/WorldPartitionRuntimeSpatialHash.cpp`
  * `Engine/Source/Runtime/Engine/Public/WorldPartition/RuntimeSpatialHash/RuntimeSpatialHashGridHelper.h` & `.cpp`
  * `Engine/Source/Runtime/Engine/Public/WorldPartition/RuntimeHashSet/WorldPartitionRuntimeHashSet.h` & `Private/WorldPartition/RuntimeHashSet/RuntimePartitionLHGrid.cpp`

#### (b) 核心数据结构与位布局
* **`FSpatialHashRuntimeGrid`**：默认 `CellSize = 12800` cm（128 m）、`LoadingRange = 25600` cm（256 m）。
* **`FSquare2DGridHelper::FGrid2D`**：每层保存 `CellSize`、`GridSize`（单边格子数）与 `Origin`；可通过 `bUseAlignedGridLevels` 控制各层网格缝隙是否对齐。
* **`URuntimePartitionLHGrid`**：支持 2D 与 3D 单元（最小 `CellSize = 1600` cm），采用有符号整数网格坐标与松散边界容忍度。

#### (c) 具体算法、数学公式与原理解析

1. **经典多级方格维度推导（`FSquare2DGridHelper`）**：
   给定世界包围盒 `WorldBounds` 与网格原点 `Origin`：
   $$E_{\max} = \max\left(\left\|(\text{WorldBounds.Min} - \text{Origin})_{xy}\right\|_\infty,\; \left\|(\text{WorldBounds.Max} - \text{Origin})_{xy}\right\|_\infty\right)$$
   $$\text{GridSize}_0 = 2^{\left\lceil \log_2\left(2 \cdot \lceil E_{\max} / \text{CellSize}_0 \rceil\right) \right\rceil}, \qquad \text{GridLevelCount} = \lfloor \log_2(\text{GridSize}_0) \rfloor + 1$$
   对第 $L \in [0, \text{GridLevelCount}-1]$ 层：
   $$\text{CellSize}_L = \text{CellSize}_0 \ll L, \qquad \text{GridSize}_L = \begin{cases} \text{GridSize}_0 \gg L & \text{对齐模式或 } L = L_{\max} \\ (\text{GridSize}_0 \gg L) + 1 & \texttt{bUseAlignedGridLevels == false} \text{ 且 } L < L_{\max} \end{cases}$$
   *设计原理*：在非对齐模式下给非顶层额外 `+1` 格以**错开层间网格缝隙**，避免刚好骑在原点轴线上的小物体被迫一路上浮到顶层常驻格。
2. **坐标映射与线性索引（`FGrid2D`）**：
   $$\text{Coord}(p) = \left(\left\lfloor \frac{p_x - O_x}{\text{CellSize}_L} + \frac{\text{GridSize}_L}{2} \right\rfloor,\; \left\lfloor \frac{p_y - O_y}{\text{CellSize}_L} + \frac{\text{GridSize}_L}{2} \right\rfloor\right), \qquad \text{CellIndex} = y \cdot \text{GridSize}_L + x$$
   $$\text{Min}(c) = O - \frac{\text{GridSize}_L \cdot \text{CellSize}_L}{2} + c \cdot \text{CellSize}_L, \qquad \text{Max}(c) = \text{Min}(c) + (\text{CellSize}_L, \text{CellSize}_L)$$
3. **Actor 放置与上浮（`GetPartitionedActors`）**：
   先由包围盒跨度算出最低候选层：
   $$L_0 = \max\left(0,\; \left\lceil \log_2\left(\frac{\max(\Delta x, \Delta y)}{\text{CellSize}_0}\right) \right\rceil\right)$$
   然后逐层上浮直到 `GetNumIntersectingCells(Bounds) == 1`；若顶层仍无法单格容纳则落入 AlwaysLoaded 单元。
4. **球体与扇区相交查询（`ForEachIntersectingCells`）**：
   先用 `Center ± Radius` 做 AABB 粗筛，再对候选格执行精确 2D 盒最近点平方距离测试：
   $$\left\|\mathbf{c} - \text{clamp}(\mathbf{c},\; \text{Cell.Min},\; \text{Cell.Max})\right\|_2^2 < R^2$$
   当流送源为视角扇区（张角 $< 360^\circ$）时，追加 `FSphericalSector::IntersectsBox(CellBounds)` 测试。
5. **松散层次网格（`URuntimePartitionLHGrid`）**：
   采用以原点为基准的有符号整数坐标 $\lfloor (p - O) / (\text{CellSize} \cdot 2^L) \rfloor$，并引入**四分之一格松散容差**：只要 Actor 伸出其中心所属格边界的最大溢出量严格小于 $\text{CellSize}_L / 4$，就允许停留在较精细的第 $L-1$ 层而不强行上浮，显著压低高层巨大单元的加载占比。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* 烘焙期将静态 Actor 分桶写入子包；运行期流送查询本身是只读空间计算，为 3.2 节异步流送状态评估奠定基础。

---

### 3.2 流送源优先级、角度调制距离排序与慢流送保护

#### (a) 模块作用与定位
负责聚合玩家相机、网络客户端、预加载触发器等所有流送源（`FWorldPartitionStreamingSource`），对候选 Cell 排序以决定 I/O 与激活队列顺序，并在玩家高速移动即将冲进未就绪区域时触发预警或强同步阻塞保护。

* **核心源码**：
  * `Engine/Source/Runtime/Engine/Public/WorldPartition/WorldPartitionStreamingSource.h`
  * `Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeCellDataSpatialHash.cpp`
  * `Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionStreamingPolicy.cpp`
  * `Engine/Source/Runtime/Engine/Private/WorldPartition/WorldPartitionRuntimeHash.cpp`

#### (b) 核心数据结构与位布局
* **`EStreamingSourcePriority`（`uint8`）**：`Highest = 0`、`High = 64`、`Normal/Default = 128`、`Low = 192`、`Lowest = 255`，映射为归一化权重：
  $$w_i = 1.0 - \frac{\text{Priority}_i}{255.0}$$
* **流送形状半径（`FStreamingSourceShapeHelper::ForEachShape`）**：
  $$R_{\text{shape}} = \left(\texttt{bUseGridLoadingRange} \;\text{?}\; R_{\text{grid}} \cdot \text{LoadingRangeScale} : \text{Shape.Radius}\right) + \text{ExtraRadius}$$
* **Cell 缓存排序字段（`UWorldPartitionRuntimeCellDataSpatialHash`）**：`CachedMinSourcePriority`、`CachedSourceSortingDistance`、`CachedMinSquareDistanceToSource2D`、`Extent` / `HierarchicalLevel` 与 Cell 固有 `Priority`。

#### (c) 具体算法、数学公式与原理解析

1. **角度调制距离公式（`ComputeSourceToCellAngleFactor`）**：
   受 CVar `wp.Runtime.RuntimeSpatialHashCellToSourceAngleContributionToCellImportance = 0.4f` 控制，使视线正前方 Cell 优先于同距离的背后 Cell：
   * 若流送源前向射线直接命中该 Cell 的 2D 包围盒，则 $\theta = 0$；
   * 否则在 Cell 的 4 个角点与中心点（共 5 点）中取最大方向余弦：
     $$\text{MaxDot} = \max_{k \in \{4\text{ corners},\;\text{center}\}} \left\langle \hat{\mathbf{f}}_{\text{src}},\; \widehat{\mathbf{p}_k - \mathbf{c}_{\text{src}}} \right\rangle, \qquad \theta = \frac{|\arccos(\text{MaxDot})|}{\pi}$$
   * 角度惩罚系数与调制平方距离：
     $$\text{AngleFactor}_i = \text{clamp}\left(\theta,\; \frac{\pi}{180},\; 1.0\right)^{0.4}, \qquad d_{\text{mod},i}^2 = d_{2D,i}^2 \cdot \text{AngleFactor}_i^2$$
   * 多流送源聚合排序距离（取“最高权重源的最小调制距”与“全相交源加权平均调制距”之较小值）：
     $$\text{CachedSourceSortingDistance} = \min\left(\min_{i \in \arg\max w_i} d_{\text{mod},i}^2,\;\; \frac{\sum_i d_{\text{mod},i}^2 \cdot w_i}{\sum_i w_i}\right)$$
2. **四级字典序比较（`SortCompare`，小值优先）**：
   1. `CachedMinSourcePriority` 升序（源优先级最高者先加载）；
   2. 更大的 `Extent` 优先（或当 `GRuntimeSpatialHashSortUsingCellExtent == false` 时按 `HierarchicalLevel`）；
   3. Cell 自身 `Priority` 升序（当 `GRuntimeSpatialHashSortUsingCellPriority == true`）；
   4. `CachedSourceSortingDistance` 升序，平局则回退至原始 `CachedMinSquareDistanceToSource2D`。
3. **慢流送检测与强阻塞阈值（`WorldPartitionRuntimeHash.cpp`）**：
   对处于等待激活状态的 Cell 计算相对距离比 $r = d_{2D} / R_{\text{shape}}$：
   * 默认 CVar：`wp.Runtime.SlowStreamingRatio = 0.25f`、`wp.Runtime.BlockOnSlowStreamingRatio = 0.25f`、`WarningFactor = 2.0f`。
   * 当 $r < 0.50$（即 $2 \times 0.25$）进入 **`Slow`** 警告态；
   * 当 $r < 0.25$ 且开启 `bBlockOnSlowStreaming` 时进入 **`Critical`** 态，触发 `BlockTillLevelStreamingCompleted` 防止角色穿出地板或掉进虚空。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **异步评估与量化哈希跳过**：`UWorldPartitionStreamingPolicy` 支持通过 `wp.Runtime.UpdateStreaming.EnableAsyncUpdate` 将网格遍历与优先级排序经 `UE::Tasks::Launch` 卸载到工作线程；并先用量化后的流送源位姿计算 `ComputeUpdateStreamingHash`，哈希未变时整帧跳过重算。
* **向 PCG 与 Mass 暴露查询**：PCG `UPCGGenSourceWPStreamingSource` 消费同一流送源集合并查询底层 Cell 加载完成度；Mass `UMassRepresentationProcessor` 查询 `IsCollisionLoaded` 决定是否允许把远景人群实例化为带碰撞的 `AActor`。

---

### 3.3 `HLOD` 层级体系与 5 帧 Nanite / Virtual Texture 预热切换

#### (a) 模块作用与定位
`UWorldPartitionHLODRuntimeSubsystem` 管理远景代理网格（HLOD）与近景精细 Cell 之间的无缝替换，核心难题在于**防止切换瞬间出现 Nanite 粗模或 VT 低清晰度纹理闪烁（Popping）**。UE 5.10 通过 `FSceneViewExtension` 在切换前主动锁定目标可见性并预热 5 帧资源驻留。

* **核心源码**：
  * `Engine/Source/Runtime/Engine/Public/WorldPartition/HLOD/HLODLayer.h`
  * `Engine/Source/Runtime/Engine/Public/WorldPartition/HLOD/HLODRuntimeSubsystem.h` & `Private/WorldPartition/HLOD/HLODRuntimeSubsystem.cpp`

#### (b) 核心数据结构与位布局
* **`UHLODLayer`**：支持 `EHLODLayerType` 六种构建策略——`Instancing`、`MeshMerge`、`MeshSimplify`、`MeshApproximate`、`Custom`、`CustomHLODActor`，并通过 `ParentLayer` 串联形成多级由细到粗的层次 HLOD 链（以及 `LinkedLayer`）。
* **单元映射表**：`UWorldPartitionHLODRuntimeSubsystem` 维护 `UWorldPartitionRuntimeCell::GetGuid() -> FCellData { bIsCellVisible, TArray<IWorldPartitionHLODObject*> LoadedHLODs }`。抽象接口 `IWorldPartitionHLODObject` 统一接管传统 `AWorldPartitionHLOD`、`StandaloneHLOD`、`CustomHLOD` 以及**无 UObject 的 `FFastGeoHLOD`**（经 `ForEachHLODObjectInCellEvent` 注册）。

#### (c) 具体算法、数学公式与原理解析

1. **可见性交接状态机**：
   * `OnCellShown(Cell)`：置 `bIsCellVisible = true`，对代表该 Cell 的所有 HLOD 调用 `HLODObject->SetVisibility(false)`。
   * `OnCellHidden(Cell)`：置 `bIsCellVisible = false`，按全局开关 `WorldPartitionHLODEnabled` 恢复对应 HLOD 可见性。
2. **5 帧 Nanite 与 VT 驻留预热门控（`PrepareToWarmup`）**：
   * `CanMakeInvisible(Cell)`（卸载精细 Cell、即将显示 HLOD）与 `CanMakeVisible(HLODCell)` 均会拦截可见性切换达 `wp.Runtime.HLOD.WarmupNumFrames = 5` 帧。
   * 期间，`FHLODResourcesResidencySceneViewExtension::BeginRenderViewFamily` $\rightarrow$ `OnBeginRenderViews` 对每个处于预热队列且与视锥相交的 HLOD 计算预期屏幕像素尺寸：
     $$\text{ScreenPixels} = \text{ComputeBoundsScreenSize}\left(\text{Origin},\; \|\text{Extent}\|,\; \text{View}\right) \cdot \text{ViewMatrices.GetScreenScale()} \cdot 2.0$$
     再乘以 `wp.Runtime.HLOD.WarmupVTScaleFactor = 2.0f` 并钳位到 `2048` 像素上限，随后向 Render Thread 入队 `MakeHLODRenderResourcesResident`，调用：
     * `GetRendererModule().RequestVirtualTextureTiles(...)` 提前触发 VT 物理页流送；
     * `GetRendererModule().PrefetchNaniteResource(NaniteResources, NumFramesUntilRender)` 按剩余预热帧数向 Nanite Streaming Manager 申请页驻留。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* 处于 WorldPartition（GT）、Renderer（RT via `FSceneViewExtension`）与 FastGeoStreaming（`FFastGeoHLOD`）三者交汇处：GT 负责 5 帧门控计数，RT 借由视图扩展在正式绘制前向 VT/Nanite 注入预取请求，确保第 6 帧完成可见性翻转时显存纹理与微几何均已就绪。

---

### 3.4 `FastGeoStreaming`（零 Actor/Component 异步直写 `FScene` / GPUScene）

#### (a) 模块作用与定位
开放世界流送在传统引擎中的最大 CPU 瓶颈早已不是磁盘读取，而是反序列化并注册成千上万个 `AActor` / `UStaticMeshComponent` 造成的 **UObject 分配、GC 图膨胀与主线程 `CreateRenderState` 卡顿**。`FastGeoStreaming` 在 Cook 阶段把静态图元剥离出 Actor/Component 体系，以纯 C++ 结构体簇随 `ULevel` 流送，并在运行时经由后台任务管道直接向 `FScene` / `GPUScene` 与 Chaos 物理场景异步提交。

* **核心源码**：
  * `Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/Public/FastGeoWorldPartitionRuntimeCellTransformer.h`
  * `.../Internal/`: `FastGeoContainer.h`、`FastGeoComponentCluster.h`、`FastGeoPrimitiveComponent.h`、`FastGeoStaticMeshComponent.h`、`FastGeoHLOD.h`、`FastGeoWorldSubsystem.h`、`FastGeoAsyncRenderStateJobQueue.h`
  * `.../Private/`: `FastGeoPrimitiveComponent.cpp`、`FastGeoStaticMeshComponent.cpp`、`FastGeoAsyncRenderStateJobQueue.cpp`

#### (b) 核心数据结构与位布局

1. **烘焙期容器（`UFastGeoContainer`）**：仅作为单个 `UAssetUserData` 挂接在流送 `ULevel` 上（整个 Cell 仅此一个外层 UObject 锚点），内部持有纯 C++ `IFastGeoElement` 层级。
2. **零 UObject 紧凑簇存储（`FFastGeoComponentCluster`）**：
   内部以类型分列的连续 `TArray` 持有无 UObject 分配、无 GC 追踪开销的原生图元结构：
   * 几何类：`FFastGeoStaticMeshComponent`、`FFastGeoInstancedStaticMeshComponent`、`FFastGeoSkinnedMeshComponent`、`FFastGeoInstancedSkinnedMeshComponent`、`FFastGeoProceduralISMComponent`（供 PCG GPU 直写）；
   * 贴花与局部光类：`FFastGeoDecalComponent`、`FFastGeoRectLightComponent`、`FFastGeoSpotLightComponent`、`FFastGeoPointLightComponent`；
   * 远景类：`FFastGeoHLOD`（继承 `FFastGeoComponentCluster` 并实现 `IWorldPartitionHLODObject`，其 `GetUObject() == nullptr`）。
3. **图元内联描述符（`FFastGeoPrimitiveComponent`）**：
   实现 `IPrimitiveComponent`，直接内嵌 `FPrimitiveSceneInfoData`、`FBodyInstance` 与序列化好的 `FStaticMeshSceneProxyDesc`（烘焙期由源组件提取，运行时经 `InitializeSceneProxyDescDynamicProperties` 补齐动态指针）。
4. **实例压缩判据（`EFastGeoInstanceStorageMode::Auto`）**：
   烘焙期比对 `FTransform3f` 紧凑存储与完整 `FMatrix`，仅当位置误差 $\le 0.05\text{ cm}$、旋转误差 $\le 10^{-4}$、缩放误差 $\le 10^{-4}$ 时启用半尺寸紧凑存储。

#### (c) 具体算法、数学公式与原理解析

1. **Cook 期 UObject 剥离（`UFastGeoWorldPartitionRuntimeCellTransformer::Transform(ULevel*)`）**：
   挂接在 WorldPartition Cell 变换管线上，依据 `UFastGeoTransformerSettings`（白/黑名单、静态移动性校验）提取合格图元写入 `UFastGeoContainer`，随即**从 Cell 包内直接删除已完全转化的 `AActor` 与 `UActorComponent`**。
2. **异步渲染状态构建管线（`FFastGeoAsyncRenderStateJobQueue`）**：
   * 关卡加入世界时（`UFastGeoWorldSubsystem::OnAddLevelToWorldExtension` 或运行时 `CreateRuntime`），GT 仅执行轻量预处理：预热材质 `PostLoad` 与 `UMaterialInterface::CachedRelevance`，缓存 `FFastGeoAsyncContext { World, Scene, PhysicsScene }`，并将任务推入队列（枚举涵盖 `PrecachePSOs`、`CreateRenderState`、`DestroyRenderState`、`DeferredCreateRenderState`、`RecreateRenderState`）。
   * 当关卡变更批处理完成、`OnAllLevelsChanged` 触发 `IsReadyToRunAsyncTasksEvent` 后，作业在独立的 **`UE::Tasks::FPipe`** 上以 **`ETaskPriority::BackgroundHigh`** 脱离 GT 并发推进，并通过 `RequestAsyncRenderStateTasksBudget_Concurrent` 进行帧预算时间片切分。
   * 在后台线程中，`FFastGeoPrimitiveComponent::CreateRenderState` 调用 `CreateStaticMeshSceneProxy`（直接 `new Nanite::FSceneProxy(NaniteMaterials, Desc)` 或 `new FStaticMeshSceneProxy(Desc, false)`），打包 `FPrimitiveSceneDesc` 并直接调用 **`Scene->AddPrimitive(&Desc)`** 注册进入 `FScene` / `GPUScene`。
3. **异步 Chaos 物理与代理命中解析**：
   * `UFastGeoContainer` 同时实现 `IAsyncPhysicsStateProcessor`（脱离主线程异步创建/销毁静态 Chaos `FBodyInstance`）与 `IPhysicsBodyInstanceOwnerResolver`。
   * 若启用 `bGenerateSurrogateComponents = true`，系统仅为整个容器挂接轻量 `AFastGeoSurrogateActor` + `UFastGeoSurrogateComponent`，将射线检测/重叠返回的 `HitResult.Item` / `OverlapResult.ItemIndex` 通过 `BodyInstance.InstanceBodyIndex` 反查回具体 FastGeo 刚体，无需为每个静态网格维持 `UStaticMeshComponent`。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **三端交汇点**：上游承接 WorldPartition 流送与 PCG `PCGFastGeoInterop` 程序化产出；下游在独立 `UE::Tasks::FPipe` 后台线程直写 `FScene::AddPrimitive`（进入 GPUScene 与 SceneCulling）以及异步构建 Chaos 静态碰撞，同时以 `FFastGeoHLOD` 接入 `UWorldPartitionHLODRuntimeSubsystem` 的 5 帧预热协议，将 GT 帧耗压缩至仅剩材质元数据预热与关卡状态切换。

---

## 4. `MassEntity`、`MassLOD`、`MassCrowd`、`ZoneGraph` 与 `SmartObjects`

Mass 是 UE 5.x/6 面向十万级实体与城市人群的面向数据（DOD / Archetype ECS）框架。UE 5.10 在核心调度上新增了 **`SparseElements`** 与 **`ActiveContentionMask` 动态分块着色**，并围绕 **250 桶计数封顶变帧率 LOD**、**力驱动预测 CPA 避让与幽灵站立避让** 以及 **ZoneGraph 三次贝塞尔/Dubins 车道** 构建出完整的城市交通与人群仿真管线。

---

### 4.1 `MassEntity` 128 KB SoA 分块架构、UE 5.10 并发着色与 6 类资源依赖求解器

#### (a) 模块作用与定位
提供高性能结构体数组（SoA）实体存储、基于组合签名（Archetype）的零虚函数批处理，以及全自动并行处理器图编译与执行引擎。

* **核心源码**：
  * `Engine/Source/Runtime/MassEntity/Internal/MassArchetypeData.h` & `Private/MassArchetypeData.cpp`
  * `Engine/Source/Runtime/MassEntity/Public/MassEntitySettings.h`
  * `Engine/Source/Runtime/MassEntity/Private/MassProcessorDependencySolver.cpp`
  * `Engine/Source/Runtime/MassEntity/Private/MassProcessingQueue.cpp`

#### (b) 核心数据结构与位布局

1. **128 KB SoA Chunk 内存布局（`FMassArchetypeData::ConfigureFragments`）**：
   * 默认块尺寸 `UMassEntitySettings::ChunkMemorySize = 128 * 1024`（128 KB），经 `SanitizeChunkMemorySize` 钳位至 $[1\text{ KB},\; 512\text{ KB}]$（`[1024, 524288]` 字节）。
   * 构型内所有 Fragment 按 `FScriptStructSortOperator` 确定性排序，避免成员声明序差异产生重复 Archetype。
   * 每实体字节占用、对齐预留与单块最大实体数公式：
     $$\text{TotalBytesPerEntity} = \text{sizeof}(\texttt{FMassEntityHandle}) + \sum_{f} \text{sizeof}(f), \qquad \text{AlignmentPadding} = \sum_{f} \text{alignof}(f)$$
     $$\text{NumEntitiesPerChunk} = \left\lfloor \frac{\text{ChunkAllocSize} - \text{AlignmentPadding}}{\text{TotalBytesPerEntity}} \right\rfloor$$
   * 单块 `FMassArchetypeChunk` 持有一整段连续 `RawMemory`：
     * 偏移 `0` 处为 `FMassEntityHandle[NumEntitiesPerChunk]`；
     * 每个 Fragment $f_k$ 起始于 `Offset_k = Align(CurrentOffset, alignof(f_k))`，紧致排布 SoA 数组 `f_k[NumEntitiesPerChunk]`，再推进 `CurrentOffset += NumEntitiesPerChunk * sizeof(f_k)`。
2. **四类附加元数据与 UE 5.10 新增特性**：
   * **Tags**：Chunk 内 **0 字节占用**，完全编码在 Archetype 的 `FMassElementBitSet`（`CompositionBitSet`）与折叠哈希 `CompositionSignature` 中。
   * **ChunkFragments**：每块一份 `TArray<FInstancedStruct> ChunkFragmentData`（如 `FMassSimulationVariableTickChunkFragment`）。
   * **SharedFragments / ConstSharedFragments**：经 `FMassArchetypeSharedFragmentValues` 按值分群，确保共享配置相同的实体自然聚在同一 Chunk 内。
   * **`SparseElements`（UE 5.10 新增）**：`UE::Mass::FChunkSparseElements` 在 Chunk 级维护 `SparseElementsPresent` 位图、每实体存在位图与致密引用计数（`FElementCounter`），而实际数据负载存于外部 `FSparseElementsStorage`，允许高频瞬态组件附加/移除而**完全避免触发昂贵的 Archetype 整实体迁移**。
   * **`ActiveContentionMask`（UE 5.10 新增，64 位原子分块锁掩码）**：`FMassArchetypeChunk::ActiveContentionMask`（`int64` 原子 CAS，操作为 `TryAcquireContention` / `ReleaseContention`）按资源颜色位表示当前正在访问该 Chunk 的并发查询集合。

#### (c) 具体算法、数学公式与原理解析

1. **六类资源危害自动依赖求解（`FMassProcessorDependencySolver`）**：
   将显式约束（`ExecuteInGroup`、`ExecuteBefore`、`ExecuteAfter`、`ExecutionPriority`）与自动数据危害分析（`FResourceUsage::HandleElementType`）融合成有向无环图，覆盖 **6 类资源**：
   `Fragments`、`IndirectFragments`、`ChunkFragments`、`SharedFragments`、`RequiredSubsystems`、`SparseElements`。
   * **危害连边规则**：
     * 读操作（Read）依赖所有活跃写者（**RAW**）；
     * 写操作（Write）依赖全部活跃读者与写者（**WAR / WAW**），并将自己提升为新的唯一活跃写者。
   * **构型不交裁剪（Archetype-Overlap Pruning）**：对于直接 `Fragments`，若 `DoArchetypeContainersOverlap(A.ValidArchetypes, B.ValidArchetypes) == false`，则两处理器即便读写同一种 Fragment 也彻底剪枝、允许完全并行；但对 **`IndirectFragments`**（如避让中跨实体读取邻居位置）与 **`RequiredSubsystems`**，禁止构型裁剪，保守保留全局串行边。若检出依赖环，则对其进行规范哈希并告警记录。
2. **动态冲突分块着色执行（`UE::Mass::FProcessingQueue`）**：
   借助 UE 5.10 的 `ActiveContentionMask`，两个在理论上可能存在潜在冲突的查询不必在整帧粒度上串行排队，而是可以在不同 Chunk 上并发执行；只有当两查询恰好碰撞到同一个 Chunk 的相同掩码位导致 CAS 失败时，才将其中一个 Chunk 任务轻量延后重试，极大释放多核扩展性。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* Mass 处理器图运行在 `LowLevelTasks` 线程池上；改变实体 Archetype、增删 Tag（如 LOD 切换标签）或销毁实体均通过线程安全的延迟命令缓冲区（Deferred Command Buffer）在阶段同步点集中冲刷，避免遍历 Chunk 期间破坏内存布局。

---

### 4.2 `MassLOD`：250 桶计数封顶、10% 滞回与 ±10% 变帧率调度

#### (a) 模块作用与定位
在视距内存在数万人群实体时，单纯靠距离阈值仍可能在人口密集区瞬间把几千个实体同时推入 High LOD 导致帧率崩塌。`MassLOD` 通过**桶化直方图计数封顶（Count-Capped Dynamic Distances）**保证每档 LOD 绝对不超过预算上限，再用**滞回防抖**与**按 LOD 标签分块变帧率**把 CPU 算力精准集中到前景实体。

* **核心源码**：
  * `Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/Public/`: `MassLODTypes.h`、`MassLODCalculator.h`、`MassLODTickRateController.h`、`MassSimulationLOD.h`
  * `Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/Private/MassSimulationLOD.cpp`

#### (b) 核心数据结构与位布局
* **四级 LOD（`EMassLOD`）**：`High (0)`、`Medium (1)`、`Low (2)`、`Off (3)`。
* **`FMassSimulationLODParameters` 默认参数**：
  * 基准距离阈值 `LODDistance = {0, 5000, 10000, 30000}` cm（0 m / 50 m / 100 m / 300 m）；
  * 数量预算上限 `LODMaxCount = {100, 200, 300, INT_MAX}`；
  * 晋升滞回比例 `BufferHysteresisOnDistancePercentage = 10.0%`（`0.1f`）。
* **`FMassSimulationVariableTickParameters` 默认节拍**：`TickRates = {0.0, 0.5, 1.0, 1.5}` 秒（High 每帧更新，Off 每 1.5 秒更新一次）。
* **分桶常量**：`UE::MassLOD::MaxBucketsPerLOD = 250`，当开启可见性区分（`bDoVisibilityLogic`）时，每个 LOD 区间维护独立的 `Visible` 与 `Base` 两套 250 桶计数直方图。

#### (c) 具体算法、数学公式与原理解析

1. **10% 距离滞回与视锥防抖（`ComputeLODFromSettings`）**：
   每个 LOD 档位区间 $[D_L, D_{L+1}]$ 均分为 250 桶，桶宽 $B_L = (D_{L+1} - D_L) / 250$。当实体尝试向更精细档位晋升 1 级（`PrevLOD - NewLOD == 1`）时，必须向内越过滞回门限才允许切换，防止实体在边界来回跳变触发频繁 Chunk 迁移：
   $$D_{\text{hyst}} = \text{Lerp}\left(D_{\text{NewLOD}},\; D_{\text{NewLOD}+1},\; 1 - \text{BufferHysteresisOnDistanceRatio}\right)$$
   可见性判定同样带有 `VisibleDistanceToFrustum + VisibleDistanceToFrustumHysteresis` 缓冲带。
2. **250 桶直方图计数封顶与连续显著度（`AdjustDistancesFromCountForRuntimeData`）**：
   * 初筛阶段，每实体落入桶号 $\text{BucketIdx} = \text{clamp}\left(\lfloor (\sqrt{d^2} - D_L) / B_L \rfloor,\; 0,\; 249\right)$，初始显著度为：
     $$\text{LODSignificance} = L + \frac{\text{BucketIdx}}{250.0} \quad (\texttt{Off} = 3.0)$$
   * 随后由近及远扫描所有 250 桶（**同桶内优先累计算入 `Visible` 视锥内实体，再计不可见实体**）；一旦某档位 $L$ 的累计实体数突破 `LODMaxCount[L]`，立即动态收缩该档位外边界：
     $$D'_{L+1} = \text{AdjustedLODDistance}[L+1] = D_{\text{bLOD}} + \text{BucketIdx} \cdot B_{\text{bLOD}}$$
   * 二次重评（`AdjustLODFromCount`）按收缩后的动态距离 $[D'_L, D'_{L+1}]$ 重新分配各实体最终 LOD 与连续显著度：
     $$\text{LODSignificance}' = L + \frac{\max\left(\sqrt{d^2} - D'_L,\; 0\right)}{D'_{L+1} - D'_L}$$
3. **Chunk 级 ±10% 抖动变帧率控制（`TMassLODTickRateController`）**：
   * 实体按自身 LOD 通过延迟命令打上不同零字节标签（`FMassHighLODTag` .. `FMassOffLODTag`），自然隔离进不同 Chunk。
   * 每个 Chunk 在 `FMassSimulationVariableTickChunkFragment` 中维护倒计时 `TimeUntilNextTick`：初始化分摊时取 $\text{Rand}(0, R_L)$（确定性模式下取 $0.5 R_L$）；每次触发后重置为带 **$\pm 10\%$ 随机抖动**的新间隔，避免同批次 Chunk 长期同步共振引起帧耗时尖峰：
     $$\text{TimeUntilNextTick} \leftarrow R_L \cdot \left(1 + \text{Rand}(-0.1,\; +0.1)\right)$$
   * 仅当 `TimeUntilNextTick <= 0` 或检测到结构改动（`ChunkSerialModificationNumber` 变化）时本帧勾选更新，并回写每实体累计步长 `TickRate.DeltaTime = WorldTime - LastTickedTime`。下游全部仿真处理器只需挂接 `SetChunkFilter(&FMassSimulationVariableTickChunkFragment::ShouldTickChunkThisFrame)` 即可整块跳过休眠 Chunk。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* `MassLOD` 产出的 LOD 标签与连续显著度直接驱动两条下游链路：（1）**仿真算力降级**（如 `UMassMovingAvoidanceProcessor` 仅对 High LOD 实体执行，低 LOD 直接按简化步长推进）；（2）**渲染/表现切换**（`UMassRepresentationProcessor` 结合 WorldPartition `IsCollisionLoaded` 将近景 High LOD 实体水合为带 Chaos 碰撞与骨骼动画的完整 `AActor`，中远景则批处理进 ISM 或 `MassUpdateSkinnedMeshProcessor` 直写 `FSkinnedMeshSceneProxy` / GPUScene）。

---

### 4.3 `MassSteering` 与 `MassAvoidance`：力驱动 CPA 预测避让与幽灵站立避让

#### (a) 模块作用与定位
源码核实表明，UE MassCrowd / MassNavigation **并未采用基于线性规划的 ORCA（Optimal Reciprocal Collision Avoidance）**，而是采用了一套计算量可控、视觉轨迹自然、对非合作动态障碍物鲁棒的**力驱动转向 + 精确最近接近点（CPA）二次预测避让 + 二次/平滑阶跃分离 + 阻尼幽灵站立避让**流水线：

`ZoneGraphPathFollow`（`Tasks`）$\rightarrow$ `MassSteerToMoveTarget` $\rightarrow$ `MassMovingAvoidance` $\rightarrow$ `MassStandingAvoidance`（`Avoidance`）$\rightarrow$ `MassApplyForce`（`ApplyForces`）$\rightarrow$ `MassApplyMovement`（`Movement`）。

* **核心源码**：
  * `Engine/Plugins/AI/MassAI/Source/MassNavigation/Private/MassSteeringProcessors.cpp`
  * `Engine/Plugins/AI/MassAI/Source/MassNavigation/Private/MassAvoidanceProcessors.cpp` & `Public/Avoidance/MassAvoidanceFragments.h`
  * `Engine/Plugins/AI/MassAI/Source/MassNavigation/Public/MassNavigationUtils.h`
  * `Engine/Plugins/Runtime/MassGameplay/Source/MassMovement/Private/MassMovementProcessors.cpp`

#### (b) 核心数据结构与位布局
* **2D 层次空间哈希（`FNavigationObstacleHashGrid2D`）**：单次邻居查询上限 `MaxObstacleResults = 24`，按平方距离升序排序后截断取最近 **`MaxColliders = 6`** 个碰撞体（支持单圆或双圆胶囊 Pill）。
* **环境车道边界（`NavEdges.AvoidanceEdges`）**：单实体最多收集 **16** 条局部走廊边缘线段。
* **`FMassMovingAvoidanceParameters` 源码默认常量**：

| 参数名 | 默认值 | 物理含义 |
| --- | --- | --- |
| `ObstacleDetectionDistance` | `400` cm | 障碍物哈希搜索半径 |
| `SeparationRadiusScale` / `ObstacleSeparationDistance` / `Stiffness` | `0.9` / `75` cm / `250` | 实体间即时分离系数、缓冲距与刚度 |
| `EnvironmentSeparationDistance` / `Stiffness` | `50` cm / `500` | 环境边缘分离缓冲距与刚度 |
| `PredictiveAvoidanceTime` / `EnvironmentPredictiveAvoidanceTime` | `2.5` s / `1.0` s | 实体与环境预测时间视界 $T_{\text{horiz}}, T_{\text{env}}$ |
| `PredictiveAvoidanceRadiusScale` / `Distance` / `Stiffness` | `0.65` / `75` cm / `700` | 实体预测避让缩放、缓冲距与刚度 |
| `EnvironmentPredictiveAvoidanceDistance` / `Stiffness` | `30` cm / `200` | 环境预测缓冲距与刚度 |
| `StandingObstacleAvoidanceScale` / `StaticObstacleClearanceScale` | `0.65` / `0.7` | 站立障碍权重缩放 / 窄缝硬推法线间隙系数 |

* **幽灵位置片段（`FMassGhostLocationFragment`）**：用于站立避让的虚拟阻尼目标点，默认阻尼时间 `GhostVelocityDampingTime = 0.4s`，相对 `MoveTarget.Center` 最大偏离上限 `GhostToTargetMaxDeviation = 80 cm`。

#### (c) 具体算法、数学公式与原理解析

1. **走廊对齐前瞻与椭圆方向速度缩放（`UMassSteerToMoveTargetProcessor`）**：
   * 前瞻距离 $L = \max(1,\; T_{\text{lookahead}} \cdot v_{\text{desired}})$，接近终点时线性衰减为 $L_{\text{pred}} = L \cdot \text{clamp}(d_{\text{goal}} / L,\; 0,\; 1)$。
   * 对目标走廊中心 $\mathbf{c}_{\text{target}}$ 与方向 $\hat{\mathbf{f}}_{\text{target}}$ 执行圆-线求交计算前瞻点：
     $$\text{SteerForward} = \sqrt{\max\left(0,\; L_{\text{pred}}^2 - \text{SidewaysOffset}^2\right)}$$
     $$\mathbf{p}_{\text{steer}} = \mathbf{c}_{\text{target}} + \hat{\mathbf{f}}_{\text{target}} \cdot \text{clamp}\left(\text{ForwardOffset} + \text{SteerForward},\; 0,\; L_{\text{pred}}\right)$$
   * **椭圆方向速度缩放（`CalcDirectionalSpeedScale`）**：以当前朝向 $\hat{\mathbf{f}}$ 和左向 $\hat{\mathbf{l}}$ 为轴构造非对称速度椭圆——侧向半轴 $A = 0.5$，前向半轴 $B = 1.0$（当转向向量 $\hat{\mathbf{s}}$ 指向背后时切为倒退半轴 $B = 0.25$）：
     $$s_{\text{dir}} = \frac{A \cdot B}{\sqrt{A^2 \left(\hat{\mathbf{f}} \cdot \hat{\mathbf{s}}\right)^2 + B^2 \left(\hat{\mathbf{l}} \cdot \hat{\mathbf{s}}\right)^2}}$$
   * 叠加抵达包络 $\sqrt{\max(\text{ArrivalFade},\; \text{NormalizedDistToSteerTarget})}$ 后，由比例控制器输出转向驱动力：
     $$\mathbf{F}_{\text{goal}} = \frac{1}{T_{\text{react}}}\left(\mathbf{v}_{\text{steer}} - \mathbf{v}_{\text{desired}}\right)$$

2. **移动实体精确 CPA 二次方程与平方分离/预测力（`UMassMovingAvoidanceProcessor`，仅 High LOD）**：
   令 2D 相对位置 $\mathbf{p}_{\text{rel}} = \mathbf{p}_a - \mathbf{p}_b$，相对速度 $\mathbf{v}_{\text{rel}} = \mathbf{v}_{\text{des},a} - \mathbf{v}_b$，预测合并半径 $R_{\text{tot}} = R_{\text{pred},a} + R_b$。
   * **精确最近接近时刻 $t_{\text{CPA}}$（`ComputeClosestPointOfApproach`）**：
     $$A = \|\mathbf{v}_{\text{rel}}\|^2, \qquad B = \min\left(0,\; 2\langle \mathbf{v}_{\text{rel}}, \mathbf{p}_{\text{rel}} \rangle\right), \qquad C = \|\mathbf{p}_{\text{rel}}\|^2 - R_{\text{tot}}^2$$
     $$t_{\text{CPA}} = \text{clamp}\left(\frac{-B - \sqrt{\max\left(0,\; B^2 - 4AC\right)}}{2A},\; 0,\; T_{\text{horiz}}\right)$$
     *数学精妙之处*：当两条轨迹将会相撞（判别式 $B^2 - 4AC \ge 0$）时，上式给出**首次相切碰撞时刻**；当两条轨迹擦肩而过不相撞（$B^2 - 4AC < 0$）时，$\max(0, \cdot)$ 将根号归零，式子自然坍缩为解析精确最近接近时刻 $-B/(2A)$，无需额外分支！
   * **实体间平方分离力**：
     $$\text{Pen}_{\text{sep}} = \left(R_{\text{sep},a} + R_b + d_{\text{sep}}\right) - \|\mathbf{p}_{\text{rel}}\|, \qquad \mathbf{F}_{\text{sep}} = \hat{\mathbf{n}}_{\text{sep}} \cdot k_{\text{sep}} \cdot \text{clamp}\left(\frac{\text{Pen}_{\text{sep}}}{d_{\text{sep}}},\; 0,\; 1\right)^2 \cdot s_{\text{stand}}$$
   * **实体间预测避让力**：
     在预测位置 $\mathbf{p}_{\text{CPA}} = \mathbf{p}_{\text{rel}} + \mathbf{v}_{\text{rel}} t_{\text{CPA}}$ 处计算侵入量 $\text{Pen}_{\text{avoid}} = (R_{\text{pred},a} + R_b + d_{\text{pred}}) - \|\mathbf{p}_{\text{CPA}}\|$：
     $$\mathbf{F}_{\text{avoid}} = \hat{\mathbf{n}}_{\text{CPA}} \cdot \text{clamp}\left(\frac{\text{Pen}_{\text{avoid}}}{d_{\text{pred}}},\; 0,\; 1\right)^2 \cdot \left(1 - \frac{t_{\text{CPA}}}{T_{\text{horiz}}}\right) \cdot k_{\text{pred}} \cdot s_{\text{stand}}$$
     对于贴墙静止且不可避让的障碍物，若它与走廊墙面形成的缝隙不足以通过（`Offset - R_obs < 2 * R_a * 0.7`），则把推离法线 $\hat{\mathbf{n}}$ 按迎头权重 $\max(0, -\langle \hat{\mathbf{n}}, \hat{\mathbf{v}}_{\text{rel}} \rangle)$ 混合至朝墙外的 `ForcedNormal`，彻底消除实体卡死在障碍与墙壁狭缝间的死锁。
   * **环境边缘预测与 Smoothstep 分离**：
     * 预测边缘碰撞采用 Inigo Quilez 的 2D 射线-胶囊求交算法（`ComputeClosestPointOfApproach` 线段重载），附带时间衰减权重 $1 + (1 - t_{\text{CPA}}/T_{\text{env}})^2$ 与终点渐隐因子 `NearEndScaling`。
     * 边缘即时分离采用三次 Smoothstep 函数（`MassNavigationUtils.h:86`）：
       $$\text{Smooth}(x) = x^2 (3 - 2x)$$
       若实体被人群挤出车道边缘背后超过 $0.25 R_a$，则强行拉升分离倍率至 `SeparationMag = 10.0` 将其拉回走廊内。
   * 最终所有避让力统一乘以起止渐隐 `NearStartScaling * NearEndScaling` 并钳位在 `MaxAcceleration` 内。

3. **站立幽灵避让（`UMassStandingAvoidanceProcessor`）与半隐式欧拉积分**：
   * 静止人群并非僵硬死站，而是通过 `FMath::ExponentialSmoothingApprox`（时间常数 `0.4s`）对虚拟 `FMassGhostLocationFragment` 做弹簧阻尼演化，使其在距原始锚点 `80 cm` 内优雅地为迎面走来的行人侧身让道。对其他幽灵使用 `Smooth(clamp(Pen/d, 0, 1))` 分离；对迎面接近的移动实体构造前向个人空间胶囊（`OtherPos -> OtherPos + Forward * R * 3.0 * DirectionScale`）提前让路。
   * `UMassApplyForceProcessor` 与 `UMassApplyMovementProcessor` 钳位最大步长 $\Delta t = \min(0.1, \Delta t_{\text{world}})$ 执行半隐式欧拉积分：
     $$\mathbf{v}_{\text{des}} \leftarrow \text{clamp}\left(\mathbf{v}_{\text{des}} + \mathbf{F}\Delta t,\; v_{\max}\right), \qquad \mathbf{p} \leftarrow \mathbf{p} + \mathbf{v}\Delta t$$
     并带有低于 `MinSpeed` 的归零截断与加速阶段 `MinSpeedAccelerating` 起步托底，避免原地微滑步。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* 空间哈希 `FNavigationObstacleHashGrid2D` 作为共享读结构在 `Avoidance` 阶段之前由位置同步处理器一次性刷新完毕，使所有实体在 `UMassMovingAvoidanceProcessor` 中以只读方式并发查询邻居位置（在依赖求解器中被标记为不可构型裁剪的 `IndirectFragments`）。

---

### 4.4 `ZoneGraph` 三次贝塞尔/Dubins 车道构建与 `MassCrowd` / `SmartObjects` 协同

#### (a) 模块作用与定位
`ZoneGraph` 是一套专为大规模 AI 交通与行人打造的轻量级**车道图（Lane Graph）**数据表示，相比 NavMesh 多边形网格具有极高的空间局部性、天然的双向/多车道拓扑以及 $O(\log N)$ 弧长参数化查询；结合 `SmartObjects` 的空间与车道注解，实现“车道通行 + 拥堵避障 + 交互点占座”的全闭环。

* **核心源码**：
  * `Engine/Source/Runtime/Engine/Classes/Curves/BezierUtilities.h` & `Private/Curves/BezierUtilities.cpp`
  * `Engine/Plugins/Runtime/ZoneGraph/Source/ZoneGraph/Private/ZoneShapeUtilities.cpp` & `ZoneGraphQuery.cpp`
  * `Engine/Plugins/AI/MassAI/Source/MassZoneGraphNavigation/Private/MassZoneGraphNavigationProcessors.cpp`
  * `Engine/Plugins/AI/MassCrowd/Source/MassCrowd/Private/MassCrowdNavigationProcessor.cpp`
  * `Engine/Plugins/Runtime/MassGameplay/Source/MassSmartObjects/Private/MassSmartObjectProcessor.cpp`

#### (b) 核心数据结构与位布局
* **`FZoneGraphStorage`（运行时扁平数组存储）**：将整片区域的车道点全部展平进四条对齐数组——`LanePoints`（3D 坐标）、`LaneTangentVectors`（单位切线）、`LaneUpVectors`（法向）以及单调递增的累计弧长数组 **`LanePointProgressions`**，配合车道起止索引区间 `PointsBegin..PointsEnd` 实现极高缓存命中率。
* **人群与交互注解结构**：`UMassCrowdSubsystem` 维护每条车道的密度/占用状态；`UZoneGraphAnnotationSubsystem` 接收动态事件 `FZoneGraphObstacleDisturbanceArea`；`USmartObjectZoneAnnotations` 将可交互槽位直接索引挂接到对应车道。

#### (c) 具体算法、数学公式与原理解析

1. **三次贝塞尔求值、解析极值包围盒与自适应递归细分（`UE::CubicBezier`）**：
   * De Casteljau 求值 `Eval(P0, P1, P2, P3, t)`、导数 `EvalDerivate = 3 * (Lerp(P12, P23, t) - Lerp(P01, P12, t))` 以及返回 5 个控制点的中点分割 `SplitAt(t)`。
   * **精确紧致 AABB（`CalcBounds`）**：无需采样估算，直接逐轴求解一阶导数二次方程 $A t^2 + B t + C = 0$ 的驻点根 $t \in (0, 1)$ 并并入端点：
     $$A = -3P_0 + 9P_1 - 9P_2 + 3P_3, \qquad B = 6P_0 - 12P_1 + 6P_2, \qquad C = 3(P_1 - P_0)$$
   * **自适应中点细分（`Tessellate`，默认最大递归深度 `MaxLevel = 6`，单跨最多 64 段）**：计算内部控制点 $P_1 - P_0$ 与 $P_2 - P_0$ 相对弦方向 $\hat{\mathbf{d}} = \widehat{P_3 - P_0}$ 的垂直距离平方；当两者均严格小于 $\text{Tolerance}^2$ 时立即终止细分。
2. **样条与路口多边形车道生成（`ZoneShapeUtilities.cpp`）**：
   * **样条路段（`FlattenSplineSegments` / `TessellateSplineShape`）**：按车道配置横向偏移样条控制点，按 `LaneTessTolerance` 细分简化，沿累计弧长比例 $\alpha = s_i / s_{\text{total}}$ 插值 `Up` 向量，并以中心差分 $\widehat{\mathbf{P}_{i+1} - \mathbf{P}_{i-1}}$ 重建平滑切线。
   * **多边形交叉口（`TessellatePolygonShape`）**：
     * `EZoneShapePolygonRoutingType::Bezier`：沿进出槽口前向向量取句柄长度 $\text{TangentLength} = \frac{1}{3}\|P_{\text{dest}} - P_{\text{src}}\|$ 构造平滑三次贝塞尔连接线；
     * `EZoneShapePolygonRoutingType::Arcs`：计算 2D **Dubins 圆-切线段-圆路径（`FDubinsPath`）**；若转向圆互相重叠或内嵌，执行最多 **8 次二分半径收缩**确保几何合法；圆弧按弦高误差 $\text{Tol}$ 确定细分段数并对 Z 轴线性插值：
       $$N_{\text{div}} = \left\lceil \frac{2\pi}{\arccos\left(1 - \text{Tol} / R\right)} \cdot \frac{|\Delta\theta|}{2\pi} \right\rceil$$
3. **$O(\log N)$ 弧长二分定位（`ZoneGraphQuery.cpp::CalculateLocationAlongLane`）**：
   给定沿车道距离 `Distance`，在单调数组 `LanePointProgressionsView` 上直接执行 `Algo::UpperBound(LanePointProgressionsView, Distance) - 1` 找到落点线段，随后按段内比例对位置、切线与法向做一次线性插值即得精确车道位姿。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **车道流转与动态拥堵闭环**：`UMassZoneGraphPathFollowProcessor` 每步推进 `ShortPath.ProgressDistance += DesiredSpeed * DeltaTime`，在路口切换 `Outgoing`/`Incoming`/`Adjacent` 车道并向 `UMassSignalSubsystem` 发射 `UE::Mass::Signals::CurrentLaneChanged` 信号；`UMassCrowdLaneTrackingSignalProcessor` 响应信号实时维护 `UMassCrowdSubsystem` 的车道占用密度。
* **动态静态障碍封闭车道**：当某动态障碍实体速度满足 `CurrentSpeed < ObstacleStoppingSpeedTolerance` 持续超过 `ObstacleTimeToStop` 时，`UMassCrowdDynamicObstacleProcessor` 向 `UZoneGraphAnnotationSubsystem` 广播 `FZoneGraphObstacleDisturbanceArea`，动态给受阻车道打上封闭/绕行标签，使上游人群自动变道。
* **SmartObjects 协同**：`UMassSmartObjectCandidatesFinderProcessor` 在 `Behavior` 组之前运行，统一处理 `WorldLocationRequest`（通过 `USmartObjectSubsystem::FindSmartObjects` 八叉树查询，剔除 `FMRUSlotsFragment` 最近刚用槽位后按 `DistSquared` 排序）与 `LaneLocationRequest`（直接查挂在车道上的 `USmartObjectZoneAnnotations`），完成后打标 `FMassSmartObjectCompletedRequestTag` 并经 `UMassSignalSubsystem` 唤醒行为状态树（StateTree）。

---

## 5. `PCG` 与 `PCGFastGeoInterop`（含 `PCGBiomeCore` 源码核实）

UE 5.10 的 PCG（Procedural Content Generation）已从离线编辑器工具全面进化为支持**分层动态流送（HiGen / RuntimeGen）**、**GPU Compute 图集群编译**以及**零 Actor/Component 直写 GPUScene（`PCGFastGeoInterop`）**的实时程序化生成基础设施。

---

### 5.1 图编译器、静态/动态引脚裁剪与多线程 / GPU 执行器

#### (a) 模块作用与定位
负责把可视化节点图 `UPCGGraph` 编译为拓扑有序的任务 DAG，静态内联子图、按 HiGen 网格尺度拆分并聚合 GPU 计算核，运行时在严格帧预算下驱动 CPU 多线程与 GPU Compute 协同求值。

* **核心源码**：
  * `Engine/Plugins/PCG/Source/PCG/Private/Graph/`: `PCGGraphCompiler.cpp`、`PCGGraphCompilerGPU.cpp`、`PCGGraphExecutor.h/.cpp`、`PCGGraphTask.h`

#### (b) 核心数据结构与位布局
* **扁平任务表**：`TArray<FPCGGraphTask>` + `FPCGStackContext`（调用栈上下文）。
* **引脚依赖布尔表达式（`FPCGPinDependencyExpression`）**：以“上游引脚 ID 析取项的合取式（CNF）”表示节点存活条件；运行时节点输出通过 **64 位 `InactiveOutputPinBitmask`** 向上下游传播失效状态。
* **两级 CRC 缓存**：全局 `FPCGGraphCache` 与单次执行级 `FPCGPerExecutionCache`。

#### (c) 具体算法、数学公式与原理解析

1. **图编译与双阶段引脚裁剪（`FPCGGraphCompiler`）**：
   * 静态展平非动态、非递归子图（动态/递归子图保留运行时延迟展开）。
   * **编译期静态裁剪（`pcg.GraphExecution.TaskStaticCulling`）**：直接化简常量分支上的 `FPCGPinDependencyExpression`，剔除不可达任务。
   * **运行期动态裁剪（`CullInactiveDownstreamNodes`）**：当上游分支节点输出置位 `InactiveOutputPinBitmask` 时，沿着表达式向下游级联剪除无效节点，避免空跑计算与资源分配。
2. **HiGen 网格切分与 GPU 计算图聚合（`FPCGGraphCompilerGPU`）**：
   * 按节点所属 `EPCGHiGenGrid` 层级将单图切分为多张尺度子图，并在跨尺度边界插入 `GridLinkage` 桥接任务。
   * 当启用 `pcg.GraphExecution.GPU.Enable = true` 时，编译器把连续 GPU 兼容节点聚合成 `UPCGComputeGraph` 批任务；开启 `pcg.Graph.GPU.PassGPUDataThroughGridLinks = true` 时，跨 `GridLinkage` 的数据代理（GPU Proxy Data）**全程常驻显存，免除 GPU $\rightarrow$ CPU $\rightarrow$ GPU 往返读回**。
3. **帧预算多线程调度（`FPCGGraphExecutor`）**：
   严格遵守锁序层次（`ScheduleLock` $\rightarrow$ `LiveTasksLock` 等）杜绝死锁；每帧按 `CVarTimePerFrame` 预算调度，线程安全节点打包为 `UE::Tasks::TTask<bool>` 派发至工作线程，依赖 UObject/世界修改的节点则进入专用 `ActiveTasksGameThreadOnly` 主线程队列。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* CPU 节点在 `LowLevelTasks` 工作线程与 GT 主线程队列之间按 `CanExecuteOnlyOnMainThread` 自动分流；GPU 计算节点经由 `ComputeFramework` / RDG 在 Render Thread 派发并在完成回调中唤醒下游任务。

---

### 5.2 `PCGSurfaceSampler`、`Steepness` 连续曼哈顿密度场与滤波算子

#### (a) 模块作用与定位
表面采样与连续密度场是 PCG 植被/岩石分布的数学核心，保证在不同网格边界、不同世界分块上实现**严格确定性（跨格无缝）**、**保点包围盒宽高比**且**带软边衰减过渡**的空间采样与集合运算。

* **核心源码**：
  * `Engine/Plugins/PCG/Source/PCG/Public/PCGPoint.h`、`Public/Helpers/PCGPointHelpers.h`、`Private/Helpers/PCGHelpers.cpp`
  * `Engine/Plugins/PCG/Source/PCG/Private/Data/PCGBasePointData.cpp`
  * `Engine/Plugins/PCG/Source/PCG/Private/Elements/`: `PCGSurfaceSampler.cpp`、`PCGDensityFilter.cpp`、`PCGDensityRemapElement.cpp`、`PCGNormalToDensity.cpp`

#### (b) 核心数据结构与位布局
* **`FPCGPoint`**：除变换、包围盒 `[BoundsMin, BoundsMax]`、颜色、密度 $D$ 与 32 位 `Seed` 外，显式携带陡峭度参数 **`Steepness` $s \in [0, 1]$**（默认 `0.5`）。
* **空间加速结构**：点云查询由 `PCGPointOctree` 加速。
* **内存安全护栏**：`PCGSurfaceSampler` 生成前检查 `sizeof(FPCGPoint) * CellCount < 0.8 * min(AvailPhys, AvailVirt)`，防止极端密度参数耗尽系统内存。

#### (c) 具体算法、数学公式与原理解析

1. **现代保宽高比网格尺寸与内盒抖动（`PCGSurfaceSampler::FSurfaceSamplerData`）**：
   给定每平方米目标点数 `PointsPerSquaredMeter` ($P$) 与点半尺寸 `PointExtents` $(e_x, e_y, e_z)$：
   $$A_{\text{pt}} = \frac{10000}{P}\text{ cm}^2, \qquad c_{\min} = 2\min(e_x, e_y), \qquad c_{\max} = 2\max(e_x, e_y)$$
   $$B = \sqrt{\frac{A_{\text{pt}}}{c_{\max} / c_{\min}}}, \qquad \text{CellSize}_{xy} = \max\left(2 e_{xy},\;\; B \cdot \frac{2 e_{xy}}{c_{\min}}\right)$$
   令余量 $\text{CellRemainder} = \text{CellSize} - 2 \cdot \text{PointExtents}$，松散度 $L = \text{clamp}(\text{Looseness},\; 0,\; 1)$，定义安全不重叠抖动内盒：
   $$\text{InnerCellSize} = \text{CellRemainder} \cdot L, \qquad \text{InnerCellOffset} = \frac{1 - L}{2}\text{CellRemainder}$$
   （兼容旧模式则令 `CellSize = 2 * e * (1 + Looseness)` 并以概率 `Ratio = clamp(TargetPointCount / CellCount, 0, 1)` 抽样。）
2. **世界空间确定性种子哈希（`PCGHelpers::ComputeSeed`）**：
   $$\text{Seed}(A, B, C) = (A \cdot 196314165\text{U} + 907633515\text{U}) \oplus (B \cdot 73148459\text{U} + 453816763\text{U}) \oplus (C \cdot 34731343\text{U} + 453816743\text{U})$$
   对每个世界整数网格单元 `(ix, iy)`，用 `FRandomStream(ComputeSeed(Seed, ix, iy))` 依次抽取 `Chance`、`RandX`、`RandY`；当 `Chance < Ratio` 时在 `(ix * CellSize.X + InnerCellOffset.X + RandX * InnerCellSize.X, ...)` 处向 `InSurface` 投影生点，并乘以 `BoundingShapeSample.Density` 及 `(Ratio - Chance) / Ratio`（当开启 `bApplyDensityToPoints`）。由于种子仅依赖绝对网格整数坐标 `(ix, iy)`，**无论如何切分 WorldPartition 或 HiGen 网格，同一地点的采样结果比特级一致**。
3. **`Steepness` 连续曼哈顿密度场（`PCGPointHelpers` / `UPCGBasePointData::ProjectPoint`）**：
   * 点的有效密度影响盒随陡峭度 $s \in [0, 1]$ 扩展为 $(2 - s) \cdot [\text{BoundsMin}, \text{BoundsMax}]$：$s = 1$ 退化为硬阶跃盒子；$s = 0$ 为向外线性衰减至 $2\times$ 包围盒的柔和势场。
   * 将查询点 $\mathbf{p}$ 映射至归一化局部坐标 $\mathbf{u} = (\text{InvTransform}(\mathbf{p}) - \text{LocalCenter}) / \text{Extents}$。仅当三轴均满足 $u_i \in (s - 2,\; 2 - s]$ 时有效，逐轴衰减斜率为：
     $$r_i = \frac{\max\left(0,\; |u_i| - s\right)}{\max\left(2 - 2s,\; \epsilon\right)}$$
   * **点查询聚合**：由 `PCGPointOctree` 收集全部重叠点；属性插值权重采用 `InverseEuclidianDistance` $= 1 - \|\mathbf{r}\|_2$，而总密度采用可分离乘积形式的 **`ManhattanDensity`**：
     $$\rho(\mathbf{p}) = \sum_{k} D_k \left(1 - r_{k,x}\right)\left(1 - r_{k,y}\right)\left(1 - r_{k,z}\right)$$
   * **体查询聚合**：以 `VolumeOverlap` 重叠体积比按总贡献归一化（`SumContributions > 1 ? 1 / SumContributions : 1`）。
4. **密度滤波与法线映射算子**：
   * **`PCGDensityFilter`**：按 `InRange != bInvertFilter` 保留 `[MinBound, MaxBound]` 区间，可选线性归一化 $\rho' = \frac{\rho - \min}{\max - \min}$（若 $\min = \max$ 则取 $0.5$）。
   * **`PCGDensityRemap`**：
     $$\rho' = \text{clamp}\left(\frac{\text{OutMax} - \text{OutMin}}{\text{InMax} - \text{InMin}}(\rho - \text{InMin}) + \text{OutMin},\; 0,\; 1\right)$$
   * **`PCGNormalToDensity`**：将点朝向与目标法线点积映射为密度，支持 `{Set, Min, Max, Add, Subtract, Multiply, Divide}` 组合：
     $$\rho_{\text{norm}} = \text{clamp}\left(\left\langle \hat{\mathbf{u}}_{\text{point}},\; \hat{\mathbf{n}} \right\rangle + \text{Offset},\; 0,\; 1\right)^{\frac{1}{\max(10^{-4},\;\text{Strength})}}$$

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* 采样与密度算子全部为纯数据变换（无状态或仅依赖确定性种子），可直接在工作线程并行切块求值，亦可在 GPU Compute 图内由等价 HLSL Kernel 执行。

---

### 5.3 `HiGen` 层级网格、`RuntimeGen` 与 `UPCGSchedulingPolicyDistanceAndDirection`

#### (a) 模块作用与定位
在超大开放世界中，森林大树适合按 256 m 粗格提前生成，灌木按 64 m 中格生成，碎石草叶只需在角色周围 16 m 细格按需生成。`HiGen` 与 `FPCGRuntimeGenScheduler` 实现多尺度嵌套网格的流式按需生成、视角优先排序与离场自动清理。

* **核心源码**：
  * `Engine/Plugins/PCG/Source/PCG/Public/PCGCommon.h` & `Private/PCGCommon.cpp`
  * `Engine/Plugins/PCG/Source/PCG/Private/Grid/PCGGridDescriptor.cpp`
  * `Engine/Plugins/PCG/Source/PCG/Private/RuntimeGen/PCGRuntimeGenScheduler.cpp`
  * `Engine/Plugins/PCG/Source/PCG/Private/RuntimeGen/SchedulingPolicies/PCGSchedulingPolicyDistanceAndDirection.cpp`

#### (b) 核心数据结构与位布局
* **`EPCGHiGenGrid`（2 的幂次米级位标志）**：通过 `GridToGridSize = Grid * 100` 换算为厘米；编辑器常规暴露 `Grid4`（400 cm）至 `Grid2048`（204,800 cm），枚举最高支持至 `Grid4194304`，外加无界域标志 `Unbounded = 1u << 31`。
* **`FPCGGridDescriptor`**：对 `{GridSize, bIs2DGrid, bIsRuntime, DataLayerAssets, HLODLayer}` 计算 CRC32 哈希，将单元隔离到 `APCGPartitionActor`（或无 Actor 的 `PCGRuntimeGenExecutionSource` / 池化分区 Actor，基础池 `BasePoolSize = 100`，并发生成上限 `NumGeneratingComponents = 16`）。
* **`FPCGRuntimeGenerationRadii`**：按画质等级 `FPerQualityLevelFloat` 配置每级网格生成半径，默认为 `GridSize * 2.0`（`DefaultGenerationRadiusMultiplier = 2.0`），并带清理滞回倍率 `CleanupRadiusScalar = 1.1`。

#### (c) 具体算法、数学公式与原理解析

1. **距离与视线方向综合优先级公式（`UPCGSchedulingPolicyDistanceAndDirection::CalculatePriority`）**：
   输出严格归一化在 $[0, 1]$ 内：
   * 若生成源位于单元包围盒内部（`GenSourceToComponent.IsNearlyZero()`），直接返回最高优先级 `1.0`；
   * 否则令 $\mathbf{v} = \text{ClosestPoint}(\text{Bounds}, \mathbf{p}_{\text{src}}) - \mathbf{p}_{\text{src}}$（2D 网格下 $v_z = 0$），按单元尺寸归一化距离 $\text{DistInCells} = \|\mathbf{v}\| / \max(\text{Size}_x, \text{Size}_y)$：
     $$P_{\text{dist}} = \frac{1}{\max\left(\text{DistInCells},\; 1.0\right)}, \qquad P_{\text{dir}} = w_{\text{dir}} \cdot \text{Lerp}\left(0.5,\; 1.0,\; \left\langle \hat{\mathbf{v}},\; \hat{\mathbf{d}}_{\text{src}} \right\rangle\right)$$
     $$P = \frac{P_{\text{dist}} + P_{\text{dir}}}{1 + w_{\text{dir}}}$$
     > **源码核实注**：在 UE 中 `FMath::Lerp(A, B, Alpha) = A + Alpha * (B - A)`。当方向点积 $d = \langle \hat{\mathbf{v}}, \hat{\mathbf{d}}_{\text{src}} \rangle \in [-1, 1]$ 时，`FMath::Lerp(0.5, 1.0, d)` $= 0.5 + 0.5 d$，恰好将 $[-1, 1]$ 线性映射至 $[0, 1]$（正前方得 $1.0$、正后方得 $0.0$），保证最终 $P \in [0, 1]$。
2. **视锥生成与清理滞回门控（`ShouldGenerate` / `ShouldCull`）**：
   * 生成测试：`ViewFrustum.IntersectBox(Center, Extents * GenerateBoundsModifier)`；
   * 清理测试：`!ViewFrustum.IntersectBox(Center, Extents * max(GenerateBoundsModifier + 0.1, CleanupBoundsModifier))`，强制至少 `+0.1` 缓冲带防止转头边界反复生灭。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* **与 WorldPartition 深度耦合**：通过 `UPCGGenSourceWPStreamingSource` 共享流送源；在 `pcg.RuntimeGeneration.EnableWorldStreamingQueries = true` 开启时，调度器会等待底层 WorldPartition Cell 完成流送后再派发本地网格生成，避免在尚未加载的地形/建筑上悬空生点；同时配合 `pcg.VirtualTexturePriming.Enable` 提前预热地表 RVT。

---

### 5.4 `PCGStaticMeshSpawner`、`PCGFastGeoInterop` 与 `PCGBiomeCore` 源码核实

#### (a) 模块作用与定位
负责将 PCG 点云（CPU 或 GPU 侧）高效落地为渲染几何实例。UE 5.10 提供**三级复用 CPU ISM 路径**与革命性的 **GPU Compute + `PCGFastGeoInterop` 零 Actor/Component 直写 GPUScene 路径**。

* **核心源码**：
  * `Engine/Plugins/PCG/Source/PCG/Private/Elements/PCGStaticMeshSpawner.cpp` & `PCGStaticMeshSpawnerKernel.cpp`
  * `Engine/Plugins/Experimental/PCGInterops/PCGFastGeoInterop/Source/PCGFastGeoInterop/Private/Compute/PrimitiveFactories/PCGPrimitiveFactoryFastGeoPISMC.cpp` & `Components/PCGManagedFastGeoContainer.h`
  * `Engine/Plugins/Experimental/PCGBiomeCore/PCGBiomeCore.uplugin`、`Source/PCGBiomeCore/Public/PCGBiomeCore.h`、`Private/PCGBiomeCore.cpp`

#### (b) 核心数据结构与位布局
* **CPU 网格选择器**：`UPCGMeshSelectorWeighted`、`ByAttribute`、`WeightedByCategory`、`PrimitiveData`。
* **GPU + FastGeo 托管容器**：`UPCGManagedFastGeoContainer` 托管运行时无序列化开销的 `UFastGeoContainer`（`bCollectReferences = false`），内部装填 `FFastGeoProceduralISMComponent`（携带 `FPCGProceduralISMComponentDescriptor` 与 `FInstanceSceneDataBuffers::FCompressedSpatialHashItem` 压缩空间哈希表）。

#### (c) 具体算法、数学公式与原理解析

1. **CPU 三级 ISM 复用策略（`pcg.ISM.AllowReuse = true`）**：
   1. **全复用（Full Reuse）**：`DependenciesCrc` 与 `CrcReuseCount` 完全匹配时直接保留现存组件与全部实例零重建；
   2. **部分复用（Partial Reuse）**：按单个输入 `DataCrc` 复用未改动切片；
   3. **组件复用（Component Reuse）**：描述符 CRC 匹配时仅清空并重填实例缓冲，避免销毁重建 `UInstancedStaticMeshComponent`。
2. **双 Kernel GPU 管线 + `PCGFastGeoInterop` 零 UObject 直写 GPUScene**：
   * `UPCGStaticMeshSpawnerSettings::CreateKernels` 编译出两阶段 GPU Compute 流水线：
     1. **`UPCGSMSpawnerAnalysisKernel`**：在 GPU 上并行统计各静态网格实例总数以及每个空间剔除网格单元内的实例计数（网格粒度经 `SanitizeCullGridSize = RoundUpToPowerOfTwo(max(In, 64))` 规范化）；
     2. **`UPCGStaticMeshSpawnerKernel`**：经由 `UPCGInstanceDataInterface` 将实例变换直接写入 GPU 侧实例缓冲。
   * **`FPCGPrimitiveFactoryFastGeoPISMC::Create`**（经 `SetupFastGeoPrimitiveFactory` 注册）：
     * 调用 `UFastGeoContainer::CreateRuntime`（`bCollectReferences = false` 彻底免除引用收集与序列化负担）；
     * 创建并填充 `FFastGeoProceduralISMComponent` 及其压缩空间哈希项 `FCompressedSpatialHashItem`，将生命周期交由 `UPCGManagedFastGeoContainer` 管理；
     * 通过 FastGeo 异步管线注册至 `FScene` 后，轮询直至 `SceneProxy->GetPrimitiveSceneInfo()->GetInstanceSceneDataOffset() != -1` 即宣告就绪——随后 GPU Compute Shader 直接向 GPUScene 偏移槽写入成千上万实例矩阵，**全链路零 `AActor` 创建、零 `UInstancedStaticMeshComponent` 创建、零 CPU 实例回读**。
3. **`PCGBiomeCore` 源码现状核实**：
   经直接查验 `Engine/Plugins/Experimental/PCGBiomeCore/` 与 `PCGBiomeSample`，在当前 UE 5.10 源码树中，`PCGBiomeCore` 仅包含一个空的 C++ 模块外壳 `FPCGBiomeCoreModule : IModuleInterface`（在 `.uplugin` 中声明依赖 `PCG` 与 `PCGGeometryScriptInterop` 且设置 `CanContainContent: true`）。全部生态群落（Biome）混合、优先级覆盖与资产装配逻辑均构建在 PCG Graph 与 DataAsset 资产层中，并未引入专用的底层 C++ 运行时类。

#### (d) 与上下游模块的交互机制与跨线程/队列同步边界
* 构成 **PCG RuntimeGen（GT 调度 + WT 图编译） $\rightarrow$ FastGeoStreaming（`UE::Tasks::FPipe` 注册 `FFastGeoProceduralISMComponent`） $\rightarrow$ FScene / GPUScene（分配 `InstanceSceneDataOffset`） $\rightarrow$ RDG GPU Compute（双 Kernel 直接填表）** 的完全异步异构管线，彻底打通大规模实时植被与碎石生成的 CPU 瓶颈。

---

## 6. 全链路模块交互架构图与跨模块关键不变量总结

### 6.1 世界流送、PCG 与 StateStream 到渲染器（FScene / GPUScene）数据流架构

```mermaid
flowchart LR
  subgraph CORE["Core 并发、LWC 与内存基座"]
    SCHED["LowLevelTasks::FScheduler\n5级队列 + FWaitingQueue + FPipe"]
    LWC["FLargeWorldRenderPosition\n2^21 cm Tile + Offset"]
    MB3["FMallocBinned3\nO(1) 1GB池 + 64叉FBitTree + TLS Bundle"]
  end

  subgraph WP_PCG["WorldPartition + HLOD + PCG RuntimeGen"]
    WPHASH["UWorldPartitionRuntimeSpatialHash /\nURuntimePartitionLHGrid\n角度调制距离排序 + 慢流送保护"]
    HLOD["UWorldPartitionHLODRuntimeSubsystem\n5帧 Nanite/VT 驻留预热门控"]
    PCGSCHED["FPCGRuntimeGenScheduler\nHiGen网格 + 距离方向优先级"]
    PCGEXEC["FPCGGraphExecutor & ComputeGraph\n静态/动态64位裁剪 + 双Kernel GPU生成"]
  end

  subgraph NO_UOBJECT["去 UObject 化跨线程桥接层"]
    FASTGEO["FastGeoStreaming\nUFastGeoContainer / FFastGeoComponentCluster\nFPipe(BackgroundHigh) 异步构建"]
    INTEROP["PCGFastGeoInterop\nFPCGPrimitiveFactoryFastGeoPISMC\nFFastGeoProceduralISMComponent"]
    SS["StateStream\nFPow2ChunkedArray + CoW FTick\nRT时间插值 + 异步GC"]
  end

  subgraph TARGET["渲染器与物理落地层"]
    FSCENE["FScene / GPUScene\nFScene::AddPrimitive(&FPrimitiveSceneDesc)\nNanite / StaticMesh / SkinnedMesh SceneProxy"]
    VTNANITE["Nanite Streaming & VT Manager\nPrefetchNaniteResource / RequestVTTiles"]
    CHAOS_S["Chaos 静态物理场景\nIAsyncPhysicsStateProcessor\nAFastGeoSurrogateActor 命中反查"]
  end

  SCHED -.->|"EnterWait 回收 TLS"| MB3
  SCHED --> WPHASH
  SCHED --> FASTGEO
  SCHED --> PCGEXEC
  SCHED -.->|"异步 Render_GarbageCollect"| SS

  WPHASH -->|"Cell 可见性交接"| HLOD
  WPHASH -->|"流送源与 Cell 就绪查询"| PCGSCHED
  WPHASH -->|"Cell 加载 UFastGeoContainer"| FASTGEO
  HLOD -->|"FSceneViewExtension 5帧预取"| VTNANITE
  HLOD -.->|"FFastGeoHLOD"| FASTGEO

  PCGSCHED --> PCGEXEC
  PCGEXEC -->|"零 UActor/UComponent"| INTEROP
  INTEROP -->|"CreateRuntime(bCollectReferences=false)"| FASTGEO

  LWC -->|"FP64 -> Tile + FP32 矩阵"| FSCENE
  FASTGEO -->|"后台异步 Scene->AddPrimitive"| FSCENE
  FASTGEO -->|"异步静态刚体构建"| CHAOS_S
  SS -->|"RT 无锁直写 Transform/Static/Skinned"| FSCENE
  FSCENE -.->|"InstanceSceneDataOffset != -1"| PCGEXEC
```

### 6.2 MassEntity / MassCrowd / ZoneGraph / SmartObjects 到物理、动画与渲染协同架构

```mermaid
flowchart TB
  subgraph ENV["世界与空间语义输入层"]
    ZG["ZoneGraph\nFZoneGraphStorage 扁平车道\n三次贝塞尔/Dubins弧 + 二分弧长"]
    SO["SmartObjects\nWorld 八叉树 + Lane 注解槽位"]
    WP_COL["WorldPartition\nIsCollisionLoaded 碰撞就绪查询"]
  end

  subgraph MASS_CORE["MassEntity 128KB SoA 内核与并行调度"]
    ARCH["FMassArchetypeChunk (128KB SoA)\nFragments / 0B Tags / ChunkFragments\nUE5.10 SparseElements + ActiveContentionMask"]
    SOLVER["FMassProcessorDependencySolver\n6类资源危害图 + 构型不交裁剪"]
    LOD["MassLOD\n250桶计数封顶 + 10%滞回\n按LOD分块 ±10% 抖动变帧率"]
  end

  subgraph MASS_NAV["MassCrowd 导航、转向与力驱动避让流水线"]
    PF["UMassZoneGraphPathFollowProcessor\n推进 ProgressDistance + CurrentLaneChanged"]
    STEER["UMassSteerToMoveTargetProcessor\n走廊圆线前瞻 + 椭圆方向速度缩放"]
    MAVOID["UMassMovingAvoidanceProcessor (仅High LOD)\nHashGrid2D(Max 6) + 精确CPA二次方程\n平方分离力 + 预测力 + 边缘Smoothstep"]
    SAVOID["UMassStandingAvoidanceProcessor\nFMassGhostLocationFragment 阻尼让路"]
    MOVE["MassApplyForce -> MassApplyMovement\n半隐式欧拉积分 (dt<=0.1s)"]
    DYNOBS["UMassCrowdDynamicObstacleProcessor\n静止障碍 -> ZoneGraphObstacleDisturbanceArea"]
  end

  subgraph DOWNSTREAM["分级表现与引擎下游子系统"]
    REP["UMassRepresentationProcessor\n按 LOD 与碰撞就绪度分级路由"]
    HYDRATE["近景 High LOD: 水合完整 AActor\nChaos 物理碰撞 + SkeletalMesh / UAF 动画"]
    DISTANT["中远景: 批处理 ISM /\nMassUpdateSkinnedMeshProcessor\n直写 FSkinnedMeshSceneProxy / GPUScene"]
  end

  SOLVER -->|"编排无竞争并行 DAG"| ARCH
  ARCH --> LOD
  LOD -->|"ChunkFilter 变帧率门控"| PF
  LOD -->|"仅 High LOD 准入"| MAVOID
  LOD -->|"连续显著度 + 预算上限"| REP

  ZG --> PF
  SO -->|"UMassSmartObjectCandidatesFinderProcessor"| PF
  PF --> STEER
  STEER --> MAVOID
  MAVOID --> SAVOID
  SAVOID --> MOVE
  MOVE -->|"回写 Transform / 刷新 HashGrid2D"| ARCH
  MOVE --> DYNOBS
  DYNOBS -->|"动态封闭拥堵车道"| ZG

  WP_COL --> REP
  REP -->|"近景且碰撞已加载"| HYDRATE
  REP -->|"中远景批量渲染"| DISTANT
```

### 6.3 跨模块关键工程不变量总结

| 编号 | 跨模块工程不变量 | 源码实现机制与违背后果 |
| --- | --- | --- |
| **I-1** | **线程休眠前必释 TLS 缓存与 Profiler 缓冲** | `FWaitingQueue::EnterWait` 在进入内核等待前强制调用 `TRACE_CPUPROFILER_EVENT_FLUSH()` 与 `FMemory::MarkTLSCachesAsUnusedOnCurrentThread()`；违背将导致休眠线程长期私吞 `FMallocBinned3` 内存页与性能追踪断片。 |
| **I-2** | **LWC 相对原点严格受限于半 Tile（$2^{20}\text{ cm}$）** | `FLargeWorldRenderPosition` 保证 $|\text{Offset}_i| < 2^{20}\text{ cm}$，从而锁定 FP32 误差 $\le 0.125\text{ cm}$、FP64 误差 $\le 2^{-32}\text{ cm}$；跨越 GT$\rightarrow$RT 边界进入 `FScene` 必须先在 FP64 下完成相对原点减法再降精度。 |
| **I-3** | **AutoRTFM 事务锁严禁在最外层提交前释放** | `FTransactionallySafeMutex` 将解锁推迟至最外层 `CommitTask`，确保未提交写入绝不外泄且 `Undo()` 逆序写回字节时无竞态撕裂。 |
| **I-4** | **StateStream 已闭合 `FTick` 绝对不可变且引用永不重分配** | 依靠 `FPow2ChunkedArray` 桶地址永不迁移 + GT CoW 写入 + `IsInternal=1` 隔离 RT 句柄引用计数，保障 RT 无锁读取与异步延迟 GC 的内存安全。 |
| **I-5** | **HLOD 替换前强制执行 5 帧 Nanite / VT 预热** | `UWorldPartitionHLODRuntimeSubsystem` 拦截 `CanMakeVisible`/`CanMakeInvisible` 满 5 帧并通过 `FSceneViewExtension` 预取资源，消除远近切换视觉闪烁。 |
| **I-6** | **FastGeo 后台直写 `FScene` 必须先于 GT 完成材质元数据预热** | GT 侧必须先行完成材质 `PostLoad` 与 `CachedRelevance` 缓存，且在 `OnAllLevelsChanged` 放行后，才允许 `UE::Tasks::FPipe` 后台线程并发调用 `Scene->AddPrimitive`。 |
| **I-7** | **Mass 间接读与子系统访问禁止构型不交裁剪** | `FMassProcessorDependencySolver` 仅对直接 `Fragments` 做 Archetype 重叠裁剪，`IndirectFragments`（避让空间哈希读）与 `RequiredSubsystems` 必须保全局危害边，否则将引入跨实体脏读竞争。 |
| **I-8** | **滞回与随机抖动是流送与大规模仿真防共振的必需品** | `MassLOD` 的 10% 距离滞回 + ±10% Chunk 帧率抖动、`PCG` 的 `CleanupRadiusScalar = 1.1` + `+0.1` 视锥清理缓冲、WorldPartition 非对齐网格 `+1` 错缝，共同杜绝边界抖动与多实体同帧尖峰。 |
| **I-9** | **PCG 采样确定性仅锚定于世界整数网格坐标** | `PCGHelpers::ComputeSeed(Seed, ix, iy)` 与单调局部坐标保证任意分块尺度（WorldPartition / HiGen）下边界零接缝与完全可复现。 |
| **I-10** | **PCG GPU 直写 GPUScene 必须以 `InstanceSceneDataOffset != -1` 为屏障** | `FPCGPrimitiveFactoryFastGeoPISMC` 确认 FastGeo 异步注册完 `SceneProxy` 并拿到 GPUScene 槽位偏移后，才放行 GPU Compute Shader 写入变换数据，实现零 UObject 下的安全异步握手。 |
