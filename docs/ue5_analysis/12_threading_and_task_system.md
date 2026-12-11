# 12. Unreal Engine 5.7+ 多线程流水线、Task System（`UE::Tasks` / `FScheduler`）与帧同步架构深度对比

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 引擎线程拓扑与多帧重叠流水线哲学

现代 AAA 引擎的核心吞吐率瓶颈往往不在单核指令速度，而在**跨线程锁步气泡（Lockstep Bubbles）**与**任务调度的缓存行争用（Cache-Line Bouncing）**。UE 5.7+ 与 `new_rust_engine` 均构建了多阶段流水线（Game → Render → RHI → GPU，旁挂 Physics 与 IO 异步流式），但在线程组织、任务窃取队列与帧末同步深度上存在精妙的工程差异。

```mermaid
flowchart LR
    subgraph UE5["UE 5.7+ 帧重叠流水线 (r.OneFrameThreadLag=1, GTSyncType=0)"]
        direction TB
        GT_N2["GameThread (Frame N+2)\nTickGroups + UAF + World"] -->|"FRenderCommandPipe\n并行录制渲染命令"| RT_N1["RenderThread (Frame N+1)\nSceneVisibility + RDG Compile"]
        RT_N1 -->|"RHICmdList ParallelTranslate"| RHI_N0["RHIThread (Frame N)\nVulkan/D3D12 翻译提交"]
        RHI_N0 --> GPU_N0["GPU Queues (Frame N)\nGfx || AsyncCompute || Copy"]
        GT_N2 <-->|"FPhysicsSolverBase 虚拟任务链\n(无固定 PT, 跑在 High 优先级 Worker)"| PT_U["Chaos Async Solver\n固定步长 + 三缓冲 Marshalling"]
        IO_U["IoDispatcher + AsyncLoadingThread2"] -.->|"ZenLoader .utoc/.ucas"| GT_N2
    end

    subgraph NRE["new_rust_engine 五线程流水线 (MAX_FRAMES_IN_FLIGHT=2)"]
        direction TB
        GT_R["GameThread (Frame N+1)\nStreaming + Mover + 并行 UAF\n(engine-game-worker 池)"] -->|"不可变 RenderSnapshot\nbounded(4) + in_flight_reply 限 1 帧"| RT_R["RenderThread (Frame N)\nGPUScene 脏散射 + RDG 编译\nWorker 并行 Secondary CmdBuf\n(engine-render-worker 池)"]
        RT_R -->|"RhiFramePacket\nbounded(6) + slot_tl[N-2] 等槽"| RHI_R["RhiThread (Frame N)\nGraphics + AsyncCompute +\nDedicated Transfer vkQueueSubmit2"]
        RHI_R --> GPU_R["Vulkan 1.3 GPU\n4-Batch Fork/Join + DMA"]
        GT_R <-->|"双缓冲 PhysicsInput / Output\n+ 无锁只读 Arc<QuerySnapshot>"| PT_R["PhysicsThread (独立 OS 线程)\nRapier3D 1/60s 固定步长"]
        IO_R["DiskIoService (独立 OS 线程)\nBinaryHeap 优先级 + CRC32"] -.->|"64 KiB .pages/.vtex"| RT_R
    end
```

---

## 2. UE 5.7+ 核心并发机制与调度算法拆解

### 2.1 三级帧末同步深度（`FFrameEndSync`）与命令管道批处理

1. **并行渲染命令管道（`FRenderCommandPipe`）**：
   - 旧版 UE 每个 `ENQUEUE_RENDER_COMMAND` 都创建一个独立 TaskGraph 节点；UE 5.7+ 默认开启 `r.RenderCommandPipeMode = 2`，将命令批处理进多条并行的 `FRenderCommandPipe`，允许并行 Worker 线程各自无锁录制渲染命令并按确定性顺序拼接给 RenderThread。
2. **三档同步深度（`FRenderCommandFence` + `FFrameEndSync`）**：
   - **GT → RT 缓冲**：维护长度为 2 的 `RenderThreadFences` 队列（`r.OneFrameThreadLag = 1`），每帧推入新 Fence 并等待队头，严格把 GameThread 领先幅度锁定在 **≤ 1 帧**；
   - **GT → RHI / Swapchain 缓冲（`r.GTSyncType`）**：
     - `GTSyncType = 0`（默认）：对 `ESyncDepth::RHIThread` 保留 **2 帧重叠**，在最大吞吐与输入延迟间取得平衡；
     - `GTSyncType = 1`：压缩至 **1 帧 RHI 延迟**（竞技射击游戏低延迟模式）；
     - `GTSyncType = 2`：直接对齐 `ESyncDepth::Swapchain`（通过 `RHITriggerTaskEventOnFlip` 等待真实翻页，若关闭 VSync 则自动降级回 RHI 同步）；
   - **Fence 捆绑与消息泵**：批量销毁资源时自动开启 `GRenderCommandFenceBundlerState` 合并数百个冗余 Fence；GT 等待渲染 Fence 期间不会死等，而是持续泵送 OS 窗口消息、协助消化 GT 任务队列，并在超时（默认 `120 s`）时抓取渲染线程调用栈报 Hang 诊断。

### 2.2 底层任务调度器（`LowLevelTasks::FScheduler`）核心算法

UE 5.7+ 的底层调度器摒弃了传统动态扩容的 Chase-Lev 双端队列，改用一套针对高频小任务极致优化的**无锁固定环 + 5 级优先级车道 + 动态 OS 优先级升降**架构：

1. **128 B 缓存行隔离三态窃取队列（`TWorkStealingQueueBase2`）**：
   - 容量固定为 `1024`（内存紧张模式 `512`），`Head`、`Tail` 及每个槽位均按 `2 × CacheLineSize`（`128 B`）对齐彻底消除伪共享；
   - 每个槽位使用 **3 态原子状态机**：`Free (0)`、`Taken (1)`、`FTask*`；
   - 宿主线程在 `Head` 端按 **LIFO**（热缓存局部性）推入/弹出；窃取线程在 `Tail` 端按 **FIFO**（窃取最大粗粒度父任务）通过 `CAS(ptr → Taken)` 抢占，遇竞争最多重试 3 次即让出；
   - 队列满时无缝溢出至由 **Hazard Pointer** 保护的每优先级无锁 `FAAArrayQueue` 溢出队列。
2. **`GameThreadLocalQueue` 零竞争快路径与 5 级优先级隔离**：
   - 5 级优先级：`High (0)`、`Normal (1)`（前 2 级为前台）、`BackgroundHigh (2)`、`BackgroundNormal (3)`、`BackgroundLow (4)`；
   - **前台 Worker（默认 2 核）仅扫描 `0..1`**，永远不会被后台流式/压缩任务饿死；**后台 Worker 扫描 `0..4`**，前台爆发时自动支援前台，并在执行后台任务期间通过 `GTaskGraphUseDynamicPrioritization` 动态下调 OS 线程优先级；
   - GameThread 拥有专属 `GameThreadLocalQueue`，GT 派发任务直接本地入队零全局 CAS；Worker 窃取时优先检查 `GameThreadLocalQueue`（必要时临时提升 OS 优先级加速关键路径），再查自身本地队列，最后才轮询窃取其他 Worker。
3. **无锁 64-bit 位压缩休眠队列（`FWaitingQueue`）与超额订阅（Oversubscription）**：
   - 单个 64-bit 原子整数 `State` 同时打包：`14-bit 等待栈顶 | 14-bit 预等待计数 | 14-bit 待发信号计数 | 22-bit ABA 代纪`，彻底消除经典“唤醒丢失（Lost Wakeup）”与锁竞争；
   - 休眠前执行 **53 轮交错质数周期自旋**（`{719, 991, 1361, 1237, 1597, 953, 587, 1439}` 防止多核共振），并在 Park 前刷出 Profiler 缓冲区、标记 TLS 分配器缓存空闲；
   - 当 Worker 内部遭遇阻塞等待时，进入 `FOversubscriptionScope`，立即唤醒常备 **2.0× 待机线程（Standby Workers）**顶替空缺算力，防止线程池死锁或吞吐塌陷。

### 2.3 高层 `UE::Tasks`：`FTaskBase` 单原子双态计数、深度回撤与 `FPipe`

1. **单原子双相计数器（`NumLocks`）**：
   - 执行前：`NumLocks` 记录“启动锁 + 未完成前置依赖数 + Pipe 锁”，减至 0 即自动入队调度；
   - 开始执行瞬间：通过 `CAS(0 → 0x80000001)` 置位最高位 `ExecutionFlag`，此后 `NumLocks` 的低 31 位无缝转义为**动态嵌套子任务（`AddNested`）计数**——主任务必须等全部嵌套子任务完成才会解锁后续任务！
2. **深度任务回撤（Deep Task Retraction，`TryRetractAndExecute`）**：
   - 当某线程调用 `Task.Wait()` 等待一个尚未开始的任务时，**绝不干等死锁**，而是递归将其未执行的前置依赖、自身及嵌套子任务“回撤（Retract）”到当前线程内联直接执行（递归深度上限 `200`）；若任务正在其他核运行，则自旋 40 次后挂起于基于哈希 `ParkingLot` 的无锁 `UE::FEventCount`。
3. **无锁串行管道（`UE::Tasks::FPipe`）**：
   - 整个 `FPipe` 仅靠**一个原子尾指针 `std::atomic<FTaskBase*> LastTask`** 实现：新任务入管时仅需一次 `LastTask.exchange(&NewTask, acq_rel)` 并将自己挂为旧尾任务的后继（`OldLast->AddSubsequent(NewTask)`）。
   - 这意味着**无需为音频、流式元数据、资产注册表各自开独立 OS 线程**，就能让它们在任意空闲 Worker 上严格串行、零数据竞争地执行！
4. **自适应 `ParallelFor` 指数级爬坡**：
   - 动态切分为 `~6 × NumWorkers` 个批次，采用无锁 `BatchItem.fetch_add(1)` 动态认领（彻底解决负载不均衡）；
   - **懒惰指数唤醒**：主线程先只拉起 1 个 Worker，每个 Worker 发现剩余批次 `>= 2` 时再各自拉起 1 个同伴（1→2→4→8），小负载任务完全不惊动沉睡线程；
   - **尾批留主线程（`bSaveLastBlockForMaster`）**：最后一个批次留给调用线程自己收尾，多数情况下无需触发/等待内核事件即可零开销返回。

### 2.4 分组 Tick 编排（`FTickTaskManager`）与两级延迟回收

- **`ETickingGroup` 显式重叠物理**：`UWorld::Tick` 依次推进 `TG_PrePhysics` → `TG_StartPhysics` → **`TG_DuringPhysics`（异步不阻塞，与 Chaos 物理求解真正并行！）** → `TG_EndPhysics` → `TG_PostPhysics` → 流式更新 → `TG_PostUpdateWork`。等待期间 GT 主动调用 `ProcessOneOtherTask` 消化空闲任务。
- **两级无锁延迟回收**：CPU 渲染对象经 `TLockFreePointerListUnordered` 双缓冲延后至下一帧 `FFrameEndSync` 之后打包释放；GPU RHI 对象经 `UE::TConsumeAllMpmcQueue` 在 RHI 线程按帧刷清。

---

## 3. `new_rust_engine` 多线程与任务系统现状及逐维度细节对比

`new_rust_engine` 的并发底座位于 [engine-jobs](../../crates/engine-jobs/src/lib.rs)（`pool.rs` / `graph.rs` / `triple_buffer.rs`）与 [engine-runtime](../../crates/engine-runtime/src/lib.rs)（`runtime.rs` / `render_thread.rs` / `telemetry.rs`），配合 [engine-physics/thread.rs](../../crates/engine-physics/src/thread.rs)、[engine-assets/io_service.rs](../../crates/engine-assets/src/io_service.rs) 与 [rhi_thread.rs](../../crates/engine-rhi-vulkan/src/rhi_thread.rs)。

| 对比维度 | UE 5.7+ | `new_rust_engine` 当前实现 | 优势与真实短板 |
| :--- | :--- | :--- | :--- |
| **主线程拓扑与跨线程交接** | `GT → RT → RHI` 通过 `FRenderCommandPipe` 细粒度命令改写代理；Chaos 为虚拟任务链而非固定 OS 线程 | **五独立 OS 线程**（`GT / RT / RHI / Physics / DiskIO` + 可选 `gpui` UI）；GT 向 RT 传递**完全不可变的 `RenderSnapshot`**，彻底杜绝跨线程共享可变世界状态；Physics 与 UI 分别采用双缓冲回传与无锁 `TripleBuffer` | **优势**：不可变快照架构从根源消灭了数据竞争与代理生命周期悬空指针。<br>**短板**：双独立 Worker 池（`game-worker` + `render-worker`）避免 `CommandPool` 槽冲突，但也略微割裂了跨阶段算力共享。 |
| **帧重叠与同步深度** | `FFrameEndSync` 支持 `OneFrameThreadLag` + `r.GTSyncType` 三档可调（1~2 帧 RHI 或 Swapchain 翻页） | `in_flight_reply` 锁定 **1 帧 GT‖RT 重叠**；RT/RHI 以 `MAX_FRAMES_IN_FLIGHT = 2` 按 Vulkan 1.3 Timeline Semaphore 仅等 `Frame N-2` 槽位（`slot_timelines[slot]`）；Swapchain 缩放通过单 `AtomicU64` 合并无阻塞更新 | 帧重叠效率极高（Kovir 1080p 下 GT 10.5 ms 与 GPU 16.4 ms 充分掩盖）；缺少可配置 `SyncMode` 与帧率平滑限帧器。 |
| **任务队列与窃取机制** | `TWorkStealingQueueBase2`（128 B 对齐三态环 + Hazard Pointer 溢出）+ `GameThreadLocalQueue` + 5 级优先级车道 + 无锁 64-bit `FWaitingQueue` + 2× 超额订阅 | `WorkerPool` 基于 `crossbeam_deque` Chase-Lev 队列 + 2 个全局 `Injector`（`high` / `bg`）；`TaskContext` 提供无锁 `worker_index` 直索引 `WorkerCommandPools` | **核心瓶颈**：① `spawn_high/background` **始终**堆分配 `Box`、推入全局 `Injector`（从不走 TLS 本地队）且每次都加 `Mutex` 调 `Condvar::notify_one()`；② 仅 2 级优先级，且 `parallel_for` 协助线程窃取顺序会掉入 `bg_injector` 造成 **GT/RT 优先级反转**；③ 无超额订阅。 |
| **`parallel_for` 策略** | 无锁 `BatchItem.fetch_add(1)` 动态认领 + 指数级按需唤醒 + 尾批留主线程零内核事件 | 静态均分 `num_chunks` 并一次性全部 `spawn_high`（每 chunk 1 次堆分配 + 1 次 `Condvar` 唤醒）；调用线程在未注册的 `assist_local` 协助，空队时 `spin_loop()` | 大批量任务（UAF / Secondary CmdBuf）可用，但细粒度/不均衡负载存在尾部气泡与唤醒开销。 |
| **任务 DAG 与串行管道** | `UE::Tasks::FTaskBase`（单原子双态 `NumLocks` + 动态嵌套 + 深度回撤 `TryRetractAndExecute`）+ 无锁 `FPipe` + `FTaskEvent` | `TaskGraph` 为静态预建 DAG，`execute_and_wait` 用 `thread::yield_now()` 忙等且**仅在单元测试中使用，尚未接入 `step_frame`**；无 `FPipe` / `TaskEvent` / 嵌套任务 | `step_frame` 目前是硬编码 9 阶段顺序流程，尚未由动态任务 DAG 驱动；串行子系统只能靠独立 OS 线程承载。 |
| **固定步长与插值** | `FPhysicsSolverBase` 固定步长累积 + 插值 + `ETickingGroup::TG_DuringPhysics` 显式重叠 | `PhysicsThread` 严格 `1/60s` 固定步长（上限 4 子步）并已算出 `interpolation_alpha`；但 **审计发现 `runtime.rs` 尚未消费 `interpolation_alpha`**（原样写回动态变换），且 Mover 循环为单线程 | 非 60 Hz 显示器上动态物理体缺少亚帧平滑插值；Mover + FootIK 射线可立即并行化（`Arc<PhysicsSceneQuery>` 已无锁只读）。 |
| **延迟内存回收与剖析** | 两级无锁延迟回收（CPU `FDeferredCleanupInterface` + RHI `TConsumeAllMpmcQueue`）+ `TaskTrace` / Unreal Insights 全链路时间线 | Timeline 门控 `BindlessHeap::reclaim_completed`、`StagingRingBuffer::reclaim`、`PageLease::is_evictable` 与 `DeferredDeletionQueue`（**审计发现 `DeferredDeletionQueue` 已接入 `RhiThread::collect`，但 `GpuSceneCache` 尚未持有其句柄做 `push`**）；遥测仅聚合标量 `ms` | 需打通 `DeferredDeletionQueue` 调用点并引入任务级/GPU Pass 级时间线采样器。 |

---

## 4. `new_rust_engine` 多线程与任务系统高 ROI 演进路线（P2）

1. **P2.1 — 升级 `WorkerPool`：TLS 本地入队 + 无锁 `EventCount` 休眠 + 5 级优先级防反转 + 动态 `parallel_for`**
   - 将当前 Worker 的 `Worker<BoxedJob>` 存入 `thread_local!`，Worker 内部派发直接本地 LIFO 入队，消除全局 `Injector` 争用；
   - 用 64-bit 原子 `EventCount` + 短自旋（~50 周期）替换 `Mutex + Condvar`；
   - 拆分为 `High / Normal / BackgroundHigh / BackgroundNormal / BackgroundLow` 五级车道，严禁 GT/RT 协助线程窃取后台车道；
   - 将 `parallel_for` 改为原子 `AtomicUsize::fetch_add(1)` 动态认领 + 指数唤醒 + 尾批留主线程。
2. **P2.2 — 实现无锁 `TaskPipe`（对标 `UE::Tasks::FPipe`）与动态 `TaskHandle / TaskEvent` DAG**
   - 以单 `AtomicPtr` 尾交换链表实现 `TaskPipe`，供未来音频、资产注册、流式目录等串行状态零线程开销运行；
   - 升级 `TaskGraph` 为支持动态前置依赖、`add_nested`、工作窃取回撤（`try_retract_and_execute`）与 `EventCount` 休眠的动态任务图，并接入 `EngineRuntime::step_frame`。
3. **P2.3 — 引入 `TickGroup` 分组重叠、并行 Mover、启用物理插值与打通 `DeferredDeletionQueue`**
   - 并行化 `MoverComponent::simulate_step` + FootIK 射线查询；
   - 消费 `PhysicsOutputBuffer::interpolation_alpha` 做上一帧/当前帧变换插值；
   - 将 `Arc<DeferredDeletionQueue>` 注入 `GpuSceneCache` 与 `GpuVirtualPageStreamer`，确保动态重建/驱逐的资源零悬挂释放；
   - 增加 GPU `VkQueryPool` Pass 时间戳与任务级时间线追踪（支持 `gpui` 帧剖析视图或 Tracy 导出）。
