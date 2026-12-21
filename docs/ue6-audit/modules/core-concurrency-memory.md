# `Core` Concurrency & Memory — 无锁工作窃取调度器、LWC 坐标桥与 `FMallocBinned3`

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 同层模块：[AutoRTFM](./autortfm.md) · [CoreUObject](./coreuobject-reflection.md) · [StateStream](./statestream.md) · NRE 对标：[`engine-core`](../../modules/engine-core.md) · [`engine-jobs`](../../modules/engine-jobs.md) · [`engine-telemetry`](../../modules/engine-telemetry.md)

---

## 1. 模块定位与核心职责

`Core` 位于 Unreal Engine 5.10 / 6.0 架构最底层的 **Layer 0（Runtime 基础设施层）**，是全引擎唯一被其余 198 个 Runtime 模块直接或间接依赖的基座。本手册聚焦 `Core` 中最核心的三组性能决定性子系统（`AutoRTFM` 与 `IoDispatcher`/`IoStore` 分别在 [`autortfm.md`](./autortfm.md) 与 [`coreuobject-reflection.md`](./coreuobject-reflection.md) 中专章剖析）：

1. **细粒度无锁任务调度器（`LowLevelTasks` + `UE::Tasks`）**：取代 UE4 传统锁队列版 TaskGraph，通过单缓存行任务体 `FTask`、每线程双端无锁工作窃取队列 `TWorkStealingQueue2`、全局 Fetch-And-Add 溢出队列 `FAAArrayQueue`、64 位无锁事件计数等待栈 `FWaitingQueue` 与按需 Standby 超额订阅（Oversubscription），支撑全引擎 DAG 任务图、嵌套任务与无锁串行管道 `FPipe`。
2. **大世界坐标渲染精度桥（`FLargeWorldRenderPosition`）**：在逻辑/物理层全面 FP64（厘米制）与 GPU 渲染管线主力 FP32 之间建立基于 $2^{21}\text{ cm}$ 静态分块的 **Tile + Offset** 表达与相对世界矩阵重基（Rebase）算法，无需全局世界原点重置（World Origin Rebasing）即可消除公里至行星级场景下的远距顶点抖动。
3. **无锁 TLS 分箱虚拟内存分配器（`FMallocBinned3`）**：面向 64 位平台，通过单段连续虚拟地址预留 + 固定 $1\text{ GiB}$ 池步幅实现零解引用 $O(1)$ 指针归属判别，结合 64 叉 `FBitTree` 层级位图、多页低尾耗（Tail Waste）52/77 档小对象尺寸表与每线程 `thread_local` 自由块 Bundle 缓存，实现高频并发小块分配的纳秒级无锁热路径。

> **源码基线说明**：本机 `[UE6]` 仓库（`D:\resource\code\UnrealEngine-ue6-main`）仅包含渲染器专精分支（`Lumen`/`LumenPT`/`MegaLights`），Layer 0 公共底座与 `[UE5.10]`（`D:\resource\code\UnrealEngine`，`5.10.0`）完全同源；本文所有符号、常量、位宽与 CVar 均直接核实自 `[UE5.10]` 真实源码。

---

## 2. 代码架构与真实文件布局

```text
Engine/Source/Runtime/Core/
├── Core.Build.cs
├── Public/
│   ├── Async/Fundamental/
│   │   ├── Scheduler.h                # FScheduler / FSchedulerTls / EQueuePreference
│   │   ├── Task.h                     # FTask (单缓存行) / ETaskPriority / ETaskState / FPackedData
│   │   ├── LocalQueue.h               # TWorkStealingQueueBase2 / TWorkStealingQueue2 / TLocalQueueRegistry
│   │   ├── WaitingQueue.h             # FWaitingQueue / FWaitEvent(alignas(64)) / EWaitState
│   │   ├── Oversubscription.h         # FOversubscriptionScope / FOversubscriptionAllowedScope
│   │   ├── TaskDelegate.h             # TTaskDelegate (内联小对象擦除调用体)
│   │   └── TaskShared.h               # FOutOfWork / FOversubscriptionLimitReached
│   ├── Experimental/Containers/
│   │   └── FAAArrayQueue.h            # Fetch-And-Add + Hazard Pointer 无锁多生产者/多消费者溢出队列
│   ├── Tasks/
│   │   ├── Task.h                     # UE::Tasks::Launch / TTask<T> / Wait / AddNested 公共接口
│   │   ├── TaskPrivate.h              # FTaskBase (NumLocks + ExecutionFlag) / EExtendedTaskPriority
│   │   ├── Pipe.h                     # UE::Tasks::FPipe (无锁原子链表串行管道)
│   │   ├── ManualPipe.h               # 消费者手动泵驱动管道 (Pump / PumpUntilIdle)
│   │   ├── TickingPipe.h              # 帧级节拍管道
│   │   └── TaskConcurrencyLimiter.h   # 并发槽位限流器
│   ├── Misc/
│   │   └── LargeWorldRenderPosition.h # UE_LWC_RENDER_TILE_SIZE / TLargeWorldRenderScalar / Position
│   └── HAL/
│       ├── MallocBinned3.h            # FMallocBinned3 / FPoolTable / FPoolInfo
│       ├── MallocBinnedCommon.h       # FBitTree / FSizeTableEntry / FBundleNode / FPtrToPoolMapping
│       ├── MallocBinnedCommonUtils.h  # 尺寸量化与公共分箱辅助工具
│       └── Allocators/
│           └── CachedOSPageAllocator.h # TCachedOSPageAllocator<64, 64MB> 大块 OS 页缓存
└── Private/
    ├── Async/
    │   ├── TaskGraph.cpp              # 兼容层与调度器核心 CVar 定义 (GTaskGraph*, GWorkStealing*)
    │   └── Fundamental/
    │       ├── Scheduler.cpp          # WorkerMain / WorkerLoop / StandbyLoop / GT 优先级动态提升
    │       └── WaitingQueue.cpp       # 64 位原子等待栈 CAS、EnterWait TLS 缓存释放与 Standby 唤醒
    ├── Tasks/
    │   ├── TaskPrivate.cpp            # FTaskBase 依赖解锁、深层任务回撤 (Retraction) 与命名线程桥接
    │   └── Pipe.cpp                   # FPipe::PushIntoPipe / ClearTask / WaitUntilEmpty
    ├── Misc/
    │   └── LargeWorldRenderPosition.cpp # 相对世界矩阵重基、钳位与 FP32/FP64 误差界 Validate()
    └── HAL/
        ├── MallocBinned3.cpp          # FFreeBlock / FPoolInfoSmall / 虚拟内存池提交与反提交
        └── MallocBinnedCommon.cpp     # 52 档精确分箱表 FillSizeTable、FBitTree 与 CVar 注册
```

### 2.1 核心源码与职责索引

| 源码文件（`[UE5.10]`） | 核心类型 / 函数 | 工程职责 |
| --- | --- | --- |
| `Core/Public/Async/Fundamental/Task.h` | `LowLevelTasks::FTask`, `FPackedData`, `ETaskState` | 单缓存行（64 B）低层任务体、位打包元数据与原子状态机 |
| `Core/Public/Async/Fundamental/LocalQueue.h` | `TWorkStealingQueueBase2`, `TLocalQueueRegistry` | 双缓存行隔离的 Chase-Lev 风格有界窃取队列、PCG 随机受害者选择与 `FAAArrayQueue` 溢出 |
| `Core/Public/Async/Fundamental/WaitingQueue.h` & `.cpp` | `FWaitingQueue`, `FWaitEvent`, `EnterWait` | 64 位打包等待栈/预等待/挂起信号/ABA 纪元，驱动线程自旋、休眠与 Standby 扩容 |
| `Core/Public/Async/Fundamental/Scheduler.h` & `.cpp` | `FScheduler`, `WorkerLoop`, `StandbyLoop`, `ExecuteTask` | 前景/后台工作池划分、三段式出队（GT 优先窃取→本地/全局→随机窃取）与尾续内联 |
| `Core/Public/Tasks/TaskPrivate.h` & `Pipe.h` | `UE::Tasks::Private::FTaskBase`, `UE::Tasks::FPipe` | DAG 前置/后继依赖、嵌套子任务、任务回撤、命名线程派发与零锁串行 FIFO 管道 |
| `Core/Public/Misc/LargeWorldRenderPosition.h` & `.cpp` | `TLargeWorldRenderScalar`, `FLargeWorldRenderPosition` | $2^{21}\text{ cm}$ 分块拆分、FP64 相对矩阵重基、超距钳位与误差验证 |
| `Core/Public/HAL/MallocBinned3.h` & `Private/HAL/MallocBinned3.cpp` | `FMallocBinned3`, `FPoolTable`, `FPoolInfoSmall`, `FFreeBlock` | 1 GiB/池虚拟地址映射、Block 级 4 B 元数据、栈式原地空闲头与 OS 页缓存 |
| `Core/Public/HAL/MallocBinnedCommon.h` & `.cpp` | `FBitTree`, `FBundleNode`, `FSizeTableEntry`, `FPtrToPoolMapping` | 64 叉层级位图、侵入式 TLS 自由块 Bundle、52/77 档低尾耗分箱表 |

### 2.2 关键数据结构与精确位布局

#### (1) `LowLevelTasks::FTask` 缓存行布局与 `FPackedData`（64 bit）
`LOWLEVEL_TASK_SIZE = PLATFORM_CACHE_LINE_SIZE`（x64/ARM64 为 64 B）：内部仅含 `FTaskDelegate Runnable`（占 $64 - 8 - 8 = 48\text{ B}$ 内联闭包缓冲）、`void* UserData`（8 B）与 8 B 原子位域 `FPackedDataAtomic PackedData`：

| 位区间 | 位宽 | 字段 | 约束与语义 |
| --- | --- | --- | --- |
| `[0..5]` | 6 bit | `State` | `ETaskState` 组合位掩码：`Canceled(1<<0)`、`Scheduled(1<<1)`、`Running(1<<2)`、`Expediting(1<<3)`、`Expedited(1<<4)`、`Completed(1<<5)` |
| `[6..58]` | 53 bit | `DebugName` | 静态调试名称指针（断言地址 $< 2^{53}$） |
| `[59..61]` | 3 bit | `Priority` | `ETaskPriority`：`High(0)`、`Normal(1)`、`BackgroundHigh(2)`、`BackgroundNormal(3)`、`BackgroundLow(4)` |
| `[62..63]` | 2 bit | `Flags` | `ETaskFlags`：`AllowBusyWaiting(1<<0)`、`AllowCancellation(1<<1)` |

#### (2) `FWaitingQueue::State` 与 `StandbyState`（64 bit 原子状态字）
`WaitingQueue.cpp` 使用 `WaiterBits = 14`，将 4 个并发状态字段打包入单个 `std::atomic<uint64>`，杜绝锁与 ABA 竞态：

| 位区间 | 位宽 | 掩码常量 | `State`（普通工作池）语义 | `StandbyState`（备用超额订阅池）语义 |
| --- | --- | --- | --- | --- |
| `[0..13]` | 14 bit | `StackMask` (`0x3FFF`) | 休眠 waiter 侵入式链表栈顶索引（`0x3FFF` = 空栈） | 休眠 Standby 线程栈顶索引 |
| `[14..27]` | 14 bit | `WaiterMask` (`<< 14`) | 处于 `PrepareWait` 预等待态的线程数（断言 `Waiters >= Signals`） | 当前已激活/已创建的线程总数 `ActiveThreadCount` |
| `[28..41]` | 14 bit | `SignalMask` (`<< 28`) | 尚未被消费的挂起唤醒信号数（Pending Signals） | 固定为 `0`（未使用） |
| `[42..63]` | 22 bit | `EpochMask` (`<< 42`) | 单调递增 ABA 防护版本号（`static_assert(EpochBits >= 20)`） | Standby 栈 ABA 防护版本号 |

#### (3) `FMallocBinned3` 内存元数据位布局
1. **`FPoolInfoSmall`**（每 Block 元数据，严格 `sizeof == 4` B，按池数组 `PoolInfos[][]` 旁路存储）：

| 位区间 | 位宽 | 字段 | 语义 |
| --- | --- | --- | --- |
| `[0..1]` | 2 bit | `Canary` | 金丝雀校验：`Unassigned = 0x3`，`Assigned = 0x1` |
| `[2..16]` | 15 bit | `Taken` | 当前 Block 内已分配出去的 Bin 数量 |
| `[17]` | 1 bit | `NoFirstFreeIndex` | `0` = 存在空闲 Bin；`1` = 当前 Block 已耗尽 |
| `[18..31]` | 14 bit | `FirstFreeIndex` | 块内首个 `FFreeBlock` 对应的 Bin 序号（最大支持 $2^{14}=16384$ Bin/Block） |

2. **`FFreeBlock`**（原地嵌入空闲 Bin 头部，`static_assert(sizeof(FFreeBlock) <= 8)` 以兼容 8 B 最小档）：位域依次打包 `BinSizeShifted`（`BinSize >> 3`）、`PoolIndex`、`Canary`（8 bit，固定魔数 `0xe7`）、`NumFreeBins`（连续未分配 Bin 数）与 `NextFreeBlockIndex`（同 Block 内下一空闲段序号或哨兵 `InvalidNextFreeBlock = 1 << MaxBitsForFreeBins`）。
3. **`FBundleNode`**（侵入式 TLS 自由块链表节点，严格 8 B，`MallocBinnedCommon.h`）：

| 位区间 | 位宽 | 字段 | 语义 |
| --- | --- | --- | --- |
| `[0..47]` | 48 bit | `NextNodeInCurrentBundle` | 同 Bundle 内下一空闲块虚拟地址 |
| `[48..55]` | 8 bit | `Count` | 当前 Bundle 节点数（上限默认 `UE_DEFAULT_GMallocBinnedBundleCount = 64`） |
| `[56..63]` | 8 bit | `Reserved` | 显式保留给 ARM64 硬件 TBI / MTE 指针标签 |

4. **`FPoolInfo`**（大块 OS 分配元数据，通过 `FPtrToPoolMapping` 哈希表查找）：`Canary`（32 bit：`Assigned = 0x17ea5678` / `Unassigned = 0x39431234`）、`AllocSize`、`VMSizeDivVirtualSizeAlignment`、`CommitSize`。

---

## 3. 核心算法原理与数学公式

### 3.1 `LowLevelTasks` 双端无锁窃取、线程配比与随机受害者选择

1. **前景 / 后台与 Standby 线程池配比（`Scheduler.cpp`）**：
   设平台建议工作线程数为 $N_{\text{spawn}} = \text{NumberOfWorkerThreadsToSpawn}()$，超额订阅倍率 $R_{\text{over}} = \max(1.0,\; \texttt{GTaskGraphOversubscriptionRatio})$（默认 `2.0f`）：

$$
N_{\text{fg}} = \operatorname{clamp}(N_{\text{spawn}} - 1,\; 1,\; 2), \qquad N_{\text{bg}} = \max(1,\; N_{\text{spawn}} - N_{\text{fg}})
$$

$$
N_{\text{fg,max}} = \left\lceil N_{\text{fg}} \cdot R_{\text{over}} \right\rceil, \qquad N_{\text{bg,max}} = \left\lceil N_{\text{bg}} \cdot R_{\text{over}} \right\rceil
$$

   创建线程时每个 `WorkerId` 从 8 个互质退避周期表 `WaitTimes[8] = {719, 991, 1361, 1237, 1597, 953, 587, 1439}` 轮询取 `WaitTime = WaitTimes[WorkerId % 8]`，自旋窗口固定 `WorkerSpinCycles = 53`，消除多核同时调用 OS `Wait()` 时的惊群效应。

2. **双端无锁工作窃取队列（`TWorkStealingQueueBase2<NumItems>`）**：
   默认容量 `NumItems = 1024`（开启 `AGGRESSIVE_MEMORY_SAVING` 为 `512`），`Head`、`Tail` 与每个 `ItemSlots[i]` 均按 `alignas(PLATFORM_CACHE_LINE_SIZE * 2)`（128 B）隔离防止硬件预取触发相邻行伪共享。槽位三态：`Free = 0`、`Taken = 1`、合法 `FTask*`（$> 1$）：
   - **Owner `Put`**：检查 `(Head + 1) mod NumItems` 为 `Free` 后以 `release` 存入指针并递增 `Head`；若满则溢出至全局 `FAAArrayQueue<FTask>`（固定 1024 槽块链，单操作仅需 1 次 `fetch_add` + 1 次 `CAS` + Hazard Pointer 内存安全回收，均摊 $O(1)$ 无锁进度）。
   - **Owner `Get`（LIFO，最大化 L1/L2 缓存局部性）**：对 `ItemSlots[Head mod NumItems]` 执行 `compare_exchange_strong(Slot, Free, acq_rel)`，成功则 `Head--`。
   - **Thief `Steal`（FIFO，取最老粗粒度任务以减少后续窃取频率）**：读 `IdxVer = Tail` 与 `Slot = ItemSlots[IdxVer mod NumItems]`；若遇 `Free` 须复检 `Tail` 防止漏看已被并发推进的槽位；若有效则 `compare_exchange_weak(Slot, Taken)`，再校验 `IdxVer == Tail` 后执行 `Tail.fetch_add(1)` 并将槽位置回 `Free`。若持续撞见 `Taken`，连续失败达 `GWorkStealingQueueRetryLimit`（默认 `3`）次后主动 `YieldThread()`。

3. **无分支 PCG 哈希受害者选择（`TLocalQueueRegistry::Rand`）**：
   避免全部空闲核从队列 0 线性扫描造成缓存行争用，以当前周期计数器 $S_0 = \text{Cycles}()$ 经 PCG-RXS-M-XS-32 置换选出起始受害者：

$$
S_1 = S_0 \cdot 747796405\text{U} + 2891336453\text{U}, \qquad S_2 = \left(\left(S_1 \gg \left((S_1 \gg 28) + 4\right)\right) \oplus S_1\right) \cdot 277803737\text{U}
$$

$$
R = (S_2 \gg 22) \oplus S_2
$$

4. **`FTaskBase` 单整数双阶段依赖状态机与 `FPipe`**：
   `UE::Tasks::Private::FTaskBase::NumLocks`（`std::atomic<uint32>`）将 `ExecutionFlag = 0x80000000` 置于最高位：
   - **执行前阶段**（高位为 `0`）：低 31 位表示尚未完成的前置依赖计数（初始含 `NumInitialLocks` 防止发射前被提前触发）；最后一个前置任务将计数减至 `0` 时调用 `TrySchedule()`。
   - **执行后阶段**（高位 `OR ExecutionFlag` 置 `1`）：低 31 位复用为尚未完成的嵌套子任务计数（经 `UE::Tasks::AddNested` 挂载）；仅当全部嵌套子任务归零时才真正标记任务完成并解锁全部后继 `Subsequents`。
   - **`UE::Tasks::FPipe`**：仅维护 `std::atomic<FTaskBase*> LastTask`。入队时对 `LastTask` 原子交换并把新任务挂为旧 `LastTask` 的后继，实现 $O(1)$ 无锁严格 FIFO 串行互斥，替代重量级命名线程。

### 3.2 `FLargeWorldRenderPosition` 分块算法与 IEEE-754 误差界

设渲染块边长常量为 `UE_LWC_RENDER_TILE_SIZE` $= T = 2^{21}\text{ cm} = 2{,}097{,}152.0\text{ cm} \approx 20.97152\text{ km}$，单块最大偏移 `UE_LWC_RENDER_MAX_OFFSET` $= T / 2 = 2^{20}\text{ cm}$。

1. **以原点为中心的分块与量化拆分**：
   对任意 FP64 世界坐标分量 $x \in \mathbb{R}$（单位 cm）：

$$
\operatorname{Tile}(x) = \left\lfloor \frac{x}{2^{21}} + 0.5 \right\rfloor, \qquad \operatorname{Offset}(x) = x - \operatorname{Tile}(x) \cdot 2^{21} \in \left[-2^{20},\; +2^{20}\right)
$$

   当 GPUScene 或着色器需要步长为 $1/Q$ 的量化块坐标时：

$$
\operatorname{QuantizedTile}(x, Q) = \frac{1}{Q} \left\lfloor \frac{x}{2^{21}} \cdot Q + 0.5 \right\rfloor
$$

2. **FP64 相对世界矩阵重基与防溢出钳位**：
   给定块原点 $\mathbf{o} \in \mathbb{R}^3$ 与物体世界变换 $\mathbf{M}_{\text{ToWorld}}$，先在 FP64 下消除大平移再降维至 `FMatrix44f`：

$$
\mathbf{M}_{\text{ToRelWorld}} = \operatorname{cast}_{\text{FP32}}\!\left(\mathbf{M}_{\text{ToWorld}} \cdot \mathbf{T}(-\mathbf{o})\right), \qquad \mathbf{M}_{\text{FromRelWorld}} = \operatorname{cast}_{\text{FP32}}\!\left(\mathbf{T}(\mathbf{o}) \cdot \mathbf{M}_{\text{FromWorld}}\right)
$$

   其中 `CheckMatrixInTileOffsetRange` 校验相对平移满足 $\|\mathbf{t}_{\text{rel}}\|_\infty \le 2^{20}\text{ cm}$；超距对象通过 `MakeClampedToRelativeWorldMatrixDouble` 将 $\mathbf{t}_{\text{rel}}$ 逐分量钳位至 $[-2^{20}, +2^{20}]$ 避免 FP32 精度雪崩。

3. **理论最大舍入误差界（`LargeWorldRenderPosition.cpp` `Validate()` 严格证明）**：
   因为 $|\operatorname{Offset}| < 2^{21}$，其二进制整数部分最多占用 21 位。IEEE-754 尾数（含隐含前导 `1`）在 FP32 中为 24 bit、在 FP64 中为 53 bit，故剩余二进制小数位分别为 $24 - 21 = 3$ bit 与 $53 - 21 = 32$ bit：

$$
\varepsilon_{\text{FP32}} = \left|\hat{x}_{\text{FP32}} - x\right| \le 2^{-(24 - 21)} = 2^{-3} = 0.125\text{ cm}
$$

$$
\varepsilon_{\text{FP64}} = \left|\hat{x}_{\text{FP64}} - x\right| \le 2^{-(53 - 21)} = 2^{-32}\text{ cm} \approx 2.328 \times 10^{-10}\text{ cm}
$$

### 3.3 `FMallocBinned3` 虚拟地址算术映射、64 叉 `FBitTree` 与低尾耗分箱

1. **零元数据解引用 $O(1)$ 指针定位**：
   初始化时向 OS 一次性预留 `UE_MB3_SMALL_POOL_COUNT` $\times$ `UE_MB3_MAX_MEMORY_PER_POOL_SIZE` 连续虚拟地址空间（基址 `Binned3BaseVMPtr`，步幅 $S_{\text{pool}} = 2^{30}\text{ B} = 1\text{ GiB}$，iOS 为 $2^{29}\text{ B} = 512\text{ MiB}$）。给定任意堆指针 $p$：

$$
\text{PoolIndex}(p) = \frac{\operatorname{uintptr}(p) - \operatorname{uintptr}(\texttt{Binned3BaseVMPtr})}{2^{\texttt{UE\_MB3\_MAX\_MEMORY\_PER\_POOL\_SIZE\_SHIFT}}}
$$

$$
\operatorname{IsOSAllocation}(p) \iff \text{PoolIndex}(p) \ge \texttt{UE\_MB3\_SMALL\_POOL\_COUNT}
$$

   对小池指针，所在 Block 索引与块基址无需查表即可由整数除法直接反推：

$$
\text{BlockIndex}(p) = \left\lfloor \frac{\operatorname{uintptr}(p) - \operatorname{uintptr}(\text{PoolBase}(\text{PoolIndex}))}{N_{\text{pages}} \cdot G_{\text{OS}}} \right\rfloor
$$

   同时借助静态数组 `SmallBinSizesShifted[UE_MB3_SMALL_POOL_COUNT + 1]`（首项为哨兵 `0`，索引 `+1` 偏移），`Realloc` 可无分支地检测新尺寸是否仍在当前池区间 `(PoolIndexToBinSize(PoolIndex - 1), PoolIndexToBinSize(PoolIndex)]` 内。

2. **52 / 77 档低尾耗多页尺寸表（`FSizeTableEntry::FillSizeTable`）**：
   最小档 `8 B`（8 B 对齐），其余档严格 16 B 对齐，移位常量 `UE_MBC_BIN_SIZE_SHIFT = 3`，基准页 `4096 B`。针对 1~7 页（4 KB ~ 28 KB）Block 精选 52 档小尺寸（例如 `736 B` 放进 8 KB 2 页块得 11 个 Bin，尾耗仅 $8192 - 11 \times 736 = 96\text{ B}$，尾耗率 $1.17\%$，远低于单 4 KB 页的 $4096 - 5 \times 736 = 416\text{ B}$ / $10.16\%$）：

| Block 大小（4 KB 页数） | 档数 | 精确 Bin 字节尺寸（排序后合并入 `SmallPoolTables`） |
| --- | --- | --- |
| 4 KB（1 页） | 28 档 | `8, 16, 32, 48, 64, 80, 96, 112, 128, 144, 160, 176, 192, 224, 256, 288, 320, 368, 400, 448, 512, 576, 672, 816, 1024, 1360, 2048, 4096` |
| 8 KB（2 页） | 5 档 | `736, 1168, 1632, 2720, 8192` |
| 12 KB（3 页） | 6 档 | `1536, 1744, 2448, 3072, 6144, 12288` |
| 16 KB（4 页） | 3 档 | `3264, 5456, 16384` |
| 20 KB（5 页） | 3 档 | `5120, 10240, 20480` |
| 24 KB（6 页） | 1 档 | `24576` |
| 28 KB（7 页） | 6 档 | `4768, 5728, 7168, 9552, 14336, 28672` |
| 扩展大页档（`UE_MB3_USE_CACHED_PAGE_ALLOCATOR_FOR_LARGE_ALLOCS == 0`） | +25 档 | 以 4 KB 等步长追加 `32768 .. 131072`（128 KB），合计 77 档 |

3. **64 叉 `FBitTree` 位图复杂度与内存需求**：
   对 $N$ 个 Block（1 GiB / 4 KB $= 262{,}144$ 块），树高仅 $h = \lceil \log_{64} N \rceil = 3$ 层。每层以 64 bit 字存储，中间层 bit 为 `1` 表示其下辖全部 64 个子节点均已满/已分配。`AllocBit()` 自顶向下每层仅执行一次 `~Word` + 硬件 `CountTrailingZeros64`，最坏仅 3 次访存（$O(\log_{64} N)$）定位首个空闲 Block，且位图内存仅约 $\sum_{k=0}^{h-1} \lceil N / 64^{k+1} \rceil \times 8\text{ B} \approx 33.3\text{ KiB}$。

---

## 4. 运行逻辑与执行流

### 4.1 `FScheduler` 工作线程三段式取任务与安全休眠流

```mermaid
flowchart TD
    Start["WorkerLoop 进入循环"] --> Q1["阶段1: 优先窃取 GameThreadLocalQueue (前景优先)"]
    Q1 -- "命中任务" --> Boost["检查 GTBoost: 动态提升 OS 线程优先级"]
    Boost --> Exec["ExecuteTask 执行任务本体"]
    Q1 -- "未命中" --> Q2["阶段2: 本地 LocalQueue (LIFO) -> 全局 FAAArrayQueue"]
    Q2 -- "命中任务" --> Exec
    Q2 -- "未命中" --> Q3["阶段3: PCG 随机受害者跨核窃取 (FIFO)"]
    Q3 -- "命中任务" --> Exec
    Exec --> Tail{"返回尾续 FTask* ?"}
    Tail -- "是" --> Exec
    Tail -- "否" --> CondStandby["Standby 线程检查 ConditionalStandby"]
    CondStandby --> Start

    Q3 -- "全空" --> Prep["FWaitingQueue::PrepareWait (WaiterCount++)"]
    Prep --> Recheck{"二次探查队列是否有新任务?"}
    Recheck -- "有新任务" --> Cancel["CancelWait (若消耗信号则转唤醒另一 Worker)"]
    Cancel --> Start
    Recheck -- "仍为空" --> Commit["CommitWait: 自旋 53 周期 + 质数退避 WaitTimes"]
    Commit --> Park["EnterWait: Flush Trace -> 禁递归超额订阅 -> 标记 TLS 内存缓存闲置"]
    Park --> Sleep["Node->Event->Wait() 休眠"]
    Sleep --> Wake["唤醒: 恢复 TLS 内存缓存 -> Start"]
```

### 4.2 `FMallocBinned3` 分配与跨线程回收执行流

```mermaid
sequenceDiagram
    autonumber
    participant T as 调用线程 (GT / WT / RT)
    participant TLS as FPerThreadFreeBlockLists (thread_local)
    participant GR as TGlobalRecycler (锁自由/轻量同步)
    participant PT as FPoolTable (Per-Bin Mutex + FBitTree)
    participant OS as TCachedOSPageAllocator / OS VM

    T->>T: PoolIndex = (Ptr - Binned3BaseVMPtr) >> 30 (或 Size 查表)
    alt 小对象 Size <= UE_MB3_MAX_SMALL_POOL_SIZE
        T->>TLS: 无锁尝试从当前池 Partial/Full Bundle Pop
        alt TLS 命中 (热路径, 零锁)
            TLS-->>T: 直接返回空闲 Bin 指针
        else TLS 未命中
            T->>GR: 尝试从 GlobalRecycler Pop 整批 Bundle (最多 64 块)
            alt Recycler 命中
                GR-->>TLS: 填充本地 Bundle 并返回首块
            else Recycler 空
                T->>PT: 锁定单尺寸档 FPoolTable::Mutex
                PT->>PT: FBitTree O(log64 N) 找未满 Block 或 Commit 新物理页
                PT->>PT: 批量预取最多 GMallocBinnedAllocExtra (32) 个 Bin
                PT-->>TLS: 填入本地 Bundle 后立即解锁
            end
        end
    else 大对象 Size > MaxSmallPoolSize
        T->>OS: 走 TCachedOSPageAllocator(64, 64MB) 或 FPlatformVirtualMemoryBlock
        OS-->>T: 返回大块地址并登记 FPtrToPoolMapping -> FPoolInfo
    end
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（`[UE5.10] Core.Build.cs`）

| 依赖类别 | 真实模块名 | 作用说明 |
| --- | --- | --- |
| `PublicDependencyModuleNames` | `GuidelinesSupportLibrary`, `TraceLog`, `AtomicQueue` | GSL 契约、Unreal Insights 零开销 Trace 事件、第三方无锁原子队列 |
| `PublicIncludePathModuleNames` | `AutoRTFM` | 公开头文件暴露 `AutoRTFM.h` 事务安全宏与原子注解 |
| `PrivateDependencyModuleNames` | `BuildSettings`, `AutoRTFM`, `BLAKE3`, `OodleDataCompression`, `xxhash`, `AtomicQueue`, Win64 平台含 `libpas`/`mimalloc`/`WinPixEventRuntime`/`IntelTBB`/`zlib` | 编译设置、STM 运行时、内容寻址哈希与平台备选分配器 |
| `DynamicallyLoadedModuleNames` | `DerivedDataCache`, `Virtualization`（Editor 含 `DirectoryWatcher`） | 延迟动态加载的数据缓存与虚拟化后端 |

### 5.2 跨线程 / 跨模块同步契约

- **与 `LowLevelTasks` 联动的内存缓存回收契约**：当工作线程进入 `WaitingQueueImpl::EnterWait()` 阻塞前，显式调用 `FMemory::MarkTLSCachesAsUnusedOnCurrentThread()`；唤醒后立即调用 `FMemory::MarkTLSCachesAsUsedOnCurrentThread()`。这与 `MallocBinned.FlushRegisteredThreadCachesOnOneThread = 1` 协同，使 `FMemory::Trim()` 可以在单线程上安全收割所有休眠工作线程的 TLS Bundle，彻底杜绝线程池扩张后的空闲内存滞留。
- **阻塞超额订阅契约（`FOversubscriptionScope`）**：任何在工作线程内部发起同步 I/O、等待 `FEvent` 或阻塞互斥锁的代码必须构造 `FOversubscriptionScope`，由 `WaitingQueue[bBackground].IncrementOversubscription()` 唤醒或动态创建 Standby 线程补位，确保活跃并发度不跌破物理核数并规避任务图死锁；在 `EnterWait` 自身内部则用 `FOversubscriptionAllowedScope(false)` 防止无限递归派生线程。
- **GT $\rightarrow$ RT 精度降维边界**：GT/PT 侧的 `WorldPartition`、`Chaos`、`MassEntity`、`PCG` 均以 FP64 `FVector`/`FTransform` 演算；在经 `StateStream`、`FastGeoStreaming` 或 `FScene::UpdatePrimitiveTransform` 跨越 RT 边界写入 `GPUScene` 时，通过 `FLargeWorldRenderPosition` 统一拆分为 Tile + FP32 相对矩阵。
- **全引擎上游生产 / 下游消费**：`CoreUObject`（并行 GC `FRealtimeGC`、异步加载 `AsyncLoading2`）、`StateStream`（`UE::Tasks::Launch` 异步 GC）、`WorldPartition`（异步流送评估）、`FastGeoStreaming`（`UE::Tasks::FPipe` 渲染态队列）、`MassEntity`（分块并行执行）、`Chaos` 与 `UAF` 全部以 `LowLevelTasks` 为唯一底层线程池，以 `FMallocBinned3`（或平台选定分配器）为统一堆后端。
- **New Rust Engine 对标**：本模块对应的 Rust 引擎实现参见 [`engine-core`](../../modules/engine-core.md)（基础类型/内存/LWC）、[`engine-jobs`](../../modules/engine-jobs.md)（工作窃取调度器与 DAG）及 [`engine-telemetry`](../../modules/engine-telemetry.md)（Trace 与性能计数），差距与改造路线图见 [`05-engine-gap-analysis-and-roadmap.md`](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar（全部核实自 `[UE5.10]` 源码）

| CVar 名称 | 默认值 | 源码定义位置 | 工程调优含义 |
| --- | --- | --- | --- |
| `TaskGraph.UseDynamicPrioritization` | `1`（`ECVF_ReadOnly`） | `Core/Private/Async/TaskGraph.cpp:105` | 按当前执行任务的 `ETaskPriority` 动态调整工作线程 OS 优先级，防止高优任务被抢占 |
| `TaskGraph.OversubscriptionRatio` | `2.0f`（`ECVF_ReadOnly`） | `Core/Private/Async/TaskGraph.cpp:123` | Standby 备用线程上限倍率；设为 `1.0f` 等效关闭超额订阅 |
| `TaskGraph.UseDynamicThreadCreation` | `PLATFORM_DESKTOP == 1` | `Core/Private/Async/TaskGraph.cpp:134` | 桌面端默认按需延迟创建 Standby 线程而非启动时全量创建 |
| `TaskGraph.GameThreadPriorityBoost.WorkerThreadPriorityLevel` | `TPri_Num`（禁用） | `Core/Private/Async/TaskGraph.cpp:116` | 非禁用时，Worker 窃取执行 `GameThreadLocalQueue` 前景任务期间临时提升 OS 优先级 |
| `TaskGraph.NumForegroundWorkers` | `2` | `Core/Private/Async/TaskGraph.cpp:142` | 配置前景工作线程数量（需重启调度器生效） |
| `TaskGraph.WorkStealingQueue.RetryLimit` | `3` | `Core/Private/Async/TaskGraph.cpp:157` | `Steal()` 遇到 `Taken` 槽连续重试上限，超限调用 `YieldThread()` |
| `r.PrimitiveHasTileOffsetData` | `1`（`ECVF_ReadOnly`） | `Core/Private/Misc/LargeWorldRenderPosition.cpp:144` | `1` 向 GPUScene 上传 Tile+Offset；`0` 回退至着色器 DoubleFloat 模拟 |
| `MallocBinned.PerThreadCaches` | `1` | `Core/Private/HAL/MallocBinnedCommon.cpp:555` | 启用/关闭 `FMallocBinned2/3` 每线程无锁 TLS 小对象缓存 |
| `MallocBinned.FlushRegisteredThreadCachesOnOneThread` | `1` | `Core/Private/HAL/MallocBinnedCommon.cpp:548` | 允许在单线程上集中刷回闲置/已注册线程的 TLS 缓存 |
| `MallocBinned.FlushThreadCacheMaxWaitTime` | `0.2f` s | `Core/Private/HAL/MallocBinnedCommon.cpp:540` | `FlushCurrentThreadCache` 告警超时阈值 |

### 6.2 关键编译宏与源码核实锚点

| 宏 / 编译特性 | 默认值 / 条件 | 源码核实锚点（`[UE5.10]`） |
| --- | --- | --- |
| `LOWLEVEL_TASK_SIZE` | `PLATFORM_CACHE_LINE_SIZE` (64 B) | `Core/Public/Async/Fundamental/Task.h:13` |
| `LOCALQUEUEREGISTRYDEFAULTS_MAX_LOCALQUEUES` / `MAX_ITEMCOUNT` | `1024` / `1024`（省内存模式 `512`） | `Core/Public/Async/Fundamental/LocalQueue.h:13-19` |
| `UE_LWC_RENDER_TILE_SIZE` / `UE_LWC_RENDER_MAX_OFFSET` | `2097152.0` ($2^{21}$) / `1048576.0` ($2^{20}$) | `Core/Public/Misc/LargeWorldRenderPosition.h:15`, `.cpp:24` |
| `UE_MB3_MAX_MEMORY_PER_POOL_SIZE_MB` | `1024`（iOS `512`） | `Core/Public/HAL/MallocBinned3.h:30-34` |
| `UE_MB3_USE_CACHED_PAGE_ALLOCATOR_FOR_LARGE_ALLOCS` | Win/Android/iOS 为 `1`，其余 `0` | `Core/Public/HAL/MallocBinned3.h:22-28` |
| `UE_MBC_NUM_LISTED_SMALL_POOLS` / `UE_MBC_MAX_LISTED_SMALL_POOL_SIZE` | `52` / `28672` B | `Core/Public/HAL/MallocBinnedCommon.h:28-34` |
| `UE_DEFAULT_GMallocBinnedBundleSize` / `BundleCount` / `AllocExtra` | `65536`（省内存 `8192`）/ `64` / `32` | `Core/Public/HAL/MallocBinnedCommon.h:46-57` |
| `UE_MB3_MAX_CACHED_OS_FREES` / `BYTE_LIMIT` | `64` / `64 MiB` | `Core/Private/HAL/MallocBinned3.cpp:19-20` |
