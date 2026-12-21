# `AutoRTFM` — 编译器协同软件事务内存（STM）与无损原子回滚

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 同层模块：[Core](./core-concurrency-memory.md) · [CoreUObject](./coreuobject-reflection.md) · [StateStream](./statestream.md) · NRE 对标：[`engine-core`](../../modules/engine-core.md)

---

## 1. 模块定位与核心职责

`AutoRTFM`（Automatic Real-Time Functional Memory）位于 Unreal Engine 5.10 / 6.0 的 **Layer 0（Runtime 底层运行时）**，在模块依赖图中甚至位于 `Core` 之下（仅对 `Core` 持有头文件级 `PrivateIncludePathModuleNames` 依赖，自身不链接 `Core` 的常规堆重载，定义 `SUPPRESS_PER_MODULE_INLINE_FILE`）。

它的核心设计动机源于 **Verse 语言的可失败表达式（Failable Expressions）与投机事务语义**：在 Verse 与 C++ 混合执行环境中，一段调用复杂引擎逻辑（创建 `UObject`、修改容器、更新 Chaos 粒子索引或脚本状态）的代码块可能在任意深处失败（Fail）并要求所有副作用原子级撤销，就像从未执行过一样。传统手工 Undo 机制面对数百万行既有 C++ 引擎代码几乎不可维护；`AutoRTFM` 通过 **Epic 定制版 Clang（`-fautortfm`）编译器插桩 + 极轻量级 C++ 撤销日志（Undo-Log）运行时** 解决该难题：

1. **Open / Closed 双版本机器码编译**：在不重写既有引擎算法的前提下，将每个 `AUTORTFM_ENABLE` 函数编译出原生零开销的 **Open** 副本与全内存写拦截插桩的 **Closed** 副本。
2. **极低开销写前撤销日志（Undo-Log）**：进入事务后直接原地修改内存（Direct Update），修改前把原始字节写入双端相向生长的 `FWriteLog`，借助 64 位 Fibonacci 哈希 `FHitSet` 与红黑树新分配区间追踪器 `FMemoryTracker` 过滤冗余日志，使提交路径接近零拷贝开销。
3. **惰性物化嵌套事务与结构化回调**：支持任意深度嵌套事务（含未物化的延迟事务计数器 `NumDeferredTransactions`）、非栈展开式高速长跳转（`FLongJump`）以及严格排序的 `OnCommit` / `OnPreAbort` / `OnAbort` / `OnComplete` / `OnRetry` 副作用钩子。
4. **事务安全同步与并发隔离**：与 `Core` 协同提供 `FTransactionallySafeMutex` / `CriticalSection` / `RWLock`，确保事务内获取的锁延后至最外层提交或回滚结束后释放，杜绝脏读与回滚期数据竞争。

---

## 2. 代码架构与真实文件布局

```text
Engine/Source/Runtime/AutoRTFM/
├── AutoRTFM.Build.cs                 # 零运行时模块依赖 + 平台 .aem 外部映射表配置
├── Documentation/
│   ├── README.md                     # Open/Closed 事务模型与设计原则
│   ├── ModesAndAttributes.md         # 5 种编译模式与属性优先级规则
│   └── ExternalMappings.md           # .aem 外部库函数映射规范 (StdLib/ASAN/NewDelete)
├── Public/
│   ├── AutoRTFM.h                    # C++ 公共接口: Transact / Open / Close / OnCommit / OnAbort / Sanitizer
│   └── AutoRTFM/
│       ├── CAPI.h                    # 编译器调用的 C ABI 钩子 (autortfm_record_write_* 等)
│       ├── Defines.h                 # UE_AUTORTFM / AUTORTFM_ENABLE / AUTORTFM_DISABLE / AUTORTFM_OPEN
│       ├── Constants.h               # 枚举常量定义 (EContextStatus / ETransactionStatus / EWriteFlags)
│       ├── Task.h                    # AutoRTFM 内部轻量 TTask<void()> 类型擦除回调
│       ├── OpenWrapper.h             # 跨 Open/Closed 边界包装工具
│       ├── ReturnFromOpenMode.h      # Open 块返回值的事务安全复制策略
│       ├── ReportHazard.h            # 事务违规/危险操作上报接口
│       ├── Metrics.h                 # 运行时事务计数与内存峰值指标
│       └── Testing.h                 # 单元测试辅助
└── Private/
    ├── Context.h / ContextInlines.h / Context.cpp        # 线程级 FContext 状态机与事务栈管理
    ├── Transaction.h / TransactionInlines.h / Transaction.cpp # FTransaction 写拦截、提交、嵌套合并与回滚
    ├── WriteLog.h                                        # 双端相向生长 FBlock + 64 位 FRecord 写日志
    ├── HitSet.h                                          # 64 位 Fibonacci 哈希小写入去重表
    ├── MemoryTracker.h / Interval.h / IntervalTree.h     # SoA 红黑树区间合并新内存追踪器
    ├── FunctionMap.h / FunctionMapInlines.h / FunctionMap.cpp # Open->Closed 函数指针映射表与 DLL Thunk 解引用
    ├── CompilerInterface.cpp                             # autortfm_record_write_{1,2,4,8} 与重定向读写入口
    ├── CallNest.h / CallNestInlines.h                    # FCallNest 作用域保护与异常/跳转状态传播
    ├── LongJump.h / LongJump.cpp                         # Win64 自定义 SaveContext/RestoreContext (256 B) 零展开长跳
    ├── TaskArray.h                                       # 键控 (Keyed) Commit/Abort 延迟任务数组
    ├── Sanitizer.h / Sanitizer.cpp                       # -fsanitize=autortfm 开放写冲突检测器
    ├── StdLibSupport.cpp / Memcpy.cpp / ExternAPI.cpp    # 标准库映射、事务化 memcpy 与宿主引擎外部 API 桥
    └── Allocator.h / BlockAllocator.h / Pool.h / IntrusivePool.h / Toggles.h
```

UE 引擎侧桥接与事务安全原语位于 `Core`：
- `[UE5.10] Engine/Source/Runtime/Core/Private/AutoRTFM/AutoRTFMUE.cpp`（日志、崩溃上下文、全部 AutoRTFM CVar 注册）
- `[UE5.10] Engine/Source/Runtime/Core/Public/Async/TransactionallySafeMutex.h`（及 `RecursiveMutex` / `SharedMutex` / `CriticalSection` / `RWLock` / `MpscQueue`）

### 2.1 核心数据结构与精确位布局

#### (1) `FHitSetEntry`（64 位小写入去重表项，`AutoRTFM/Private/HitSet.h`）
仅用于 `Size <= FHitSet::MaxSize`（16 字节）的高频标量写去重，`static_assert(sizeof(FHitSetEntry) == sizeof(uintptr_t))`（8 B）：

| 位区间 | 位宽 | 字段 | 语义 |
| --- | --- | --- | --- |
| `[0..47]` | 48 bit | `Address` | 写入逻辑地址（覆盖 48 位 canonical 虚拟地址空间） |
| `[48..59]` | 12 bit | `Size` | 写入字节数 |
| `[60..63]` | 4 bit | `Flags` | `EWriteFlags`（`NoSanitize` / `CustomRollback` / `CustomFlag0` / `CustomFlag1`） |

`FHitSet` 内联 `SmallPayload[64]`（`LogInitialCapacity = 6`），线性探测上限 `LinearProbeDepth = 32`，堆扩展上限 `MaxCapacity = 128 MiB / 8 B = 16,777,216` 项。

#### (2) `FWriteLog::FBlock` 双向生长块与 64 位 `FRecord`（`AutoRTFM/Private/WriteLog.h`）
每个 `FBlock` 默认 `DefaultSize = 2048` 字节，内部采用 **低端数据向上生长、高端描述符向下生长（Opposing Growth）** 布局：

```text
低地址 ──────────────────────────────────────────────────────────────────── 高地址
┌────────┬────┬────┬────┬────┬─────────────────────────┬────┬────┬────┬────┐
│ FBlock │ D0 │ D1 │ D2 │ D3 │ ->    剩余可用空间    <- │ R3 │ R2 │ R1 │ R0 │
└────────┴────┴────┴────┴────┴─────────────────────────┴────┴────┴────┴────┘
         ^                   ^                         ^              ^
     DataStart()          DataEnd                  LastRecord    FirstRecord
```

剩余空间 `SpaceRemaining() = LastRecord - DataEnd`；任意大小的写日志无需在数据区与元数据区之间做静态比例猜测。每条 `FRecord` 严格 8 B，按 `EWriteFlags::CustomRollback` 是否置位动态切换两种位布局（长度编码为 `Size - 1`，因记录长度必 $\ge 1$）：

| 位布局模板 | `[0..47]` Address | Flags 位域 | Size 位域 (`Size - 1`) | 单条 `FRecord` 最大覆盖 |
| --- | --- | --- | --- | --- |
| `FRegularRecordLayout` | 48 bit | `[48..49]` (2 bit) | `[50..63]` (14 bit) | $2^{14} = 16{,}384\text{ B}$ |
| `FCustomRollbackRecordLayout` | 48 bit | `[48..51]` (4 bit) | `[52..63]` (12 bit) | $2^{12} = 4{,}096\text{ B}$ |

#### (3) `FMemoryTracker`（SoA 红黑树新分配区间表，`AutoRTFM/Private/MemoryTracker.h`）
追踪事务内新 `malloc` 出的不重叠区间 $[Start, End)$，以 Structure-of-Arrays（`Interval[]`、`Left[]`、`Right[]`、`Parent[]`、`ColorWord[]` 1 bit/节点）紧凑存储，相邻区间插入时自动合并，节点索引 `uint32_t`（`InitialCapacity = 32`）。

---

## 3. 核心算法原理与数学公式

### 3.1 编译器五态模式系统与双版本调度

根据 `[UE5.10] AutoRTFM/Documentation/ModesAndAttributes.md`，开启 `-fautortfm` 后每个函数在编译期归属 5 种互斥模式之一：

| 模式枚举 | 宏属性 | Open 副本 | Closed 副本 | 可调用性与行为 |
| --- | --- | --- | --- | --- |
| `autortfm_mode_enable` | `AUTORTFM_ENABLE`（默认） | 原生无插桩 | 全写指令插桩 | Open 与 Closed 均可调用 |
| `autortfm_mode_disable` | `AUTORTFM_DISABLE` | 原生无插桩 | 不生成 | 仅 Open 可调用；Closed 调用为编译错误（除非前导 `UnreachableIfClosed()`） |
| `autortfm_mode_infer` | `AUTORTFM_INFER`（模板默认） | 原生无插桩 | 按传递调用图推导 | 若不传递调用 `disable` 函数则自动升格为 `enable` |
| `autortfm_mode_open` | `AUTORTFM_OPEN` | 原生无插桩 | 生成状态切换 Stub | Closed 调用时自动切入 Open 执行原生代码再切回 Closed |
| `autortfm_mode_internal` | `AUTORTFM_INTERNAL` | 仅运行时内部 | 直接复用 Open | 不切状态直接调用，专供 AutoRTFM 运行时自身使用 |

此外，通过外部映射文件（`.aem`，如 `StdLib.Common.aem`、`StdLib.Windows.aem`、`ASAN.aem`）将无法重编的第三方/CRT 函数（`memcpy`、`malloc` 等）映射到运行时提供的事务安全替代实现；针对虚函数或函数指针间接调用，编译器发射 `autortfm_lookup_function(OpenFn, Where)`，在 `FFunctionMap` 中查找对应的 Closed 入口（支持解包 Windows PE `0x25ff` `jmp qword ptr [rip+disp]` DLL 导入 Thunk 重定位）。

### 3.2 `RecordWrite` 四级快速过滤与 Fibonacci 哈希去重

编译器对 1/2/4/8 字节标量写直接内联调用特化入口 `autortfm_record_write_{1,2,4,8}`，走 `FTransaction::RecordWrite<SIZE>`（尾调用优化 `AUTORTFM_MUST_TAIL` 拆分快/慢路径）；变长写走 `autortfm_record_write(Ptr, Size)`，依次通过四级过滤：

1. **栈帧区间过滤**：`IsOnStack(Addr)` 检查地址是否位于当前事务 `FStackRange`（开启 ASan 时同步调用 `__asan_addr_is_in_fake_stack` 映射回真实栈地址）。事务内栈变量会随 `FLongJump` 自然弹出，绝不可记入 `WriteLog`（否则回滚会破坏已弹栈帧）。
2. **64 位 Fibonacci 乘法哈希写去重（`FHitSet`）**：
   对于 `Size <= 16` 的写入，将 `FHitSetEntry` 打包为 64 位整数 $k$，使用 64 位黄金分割奇数乘数 $M_{\varphi} = \lfloor 2^{64} / \varphi \rfloor = \texttt{0x9E3779B97F4A7C15} = 11{,}400{,}714{,}819{,}323{,}198{,}485$ 计算桶索引（表容量 $C = 2^m$，`SixtyFourMinusLogCapacity` $= 64 - m$）：

$$
h_0(k) = \left(k \cdot \texttt{0x9E3779B97F4A7C15}\right) \gg (64 - m)
$$

$$
h_d(k) = (h_0(k) + d) \bmod 2^m, \qquad d \in \{0, 1, \dots, 31\}
$$

   - `FFunctionMap::FunctionPtrHash` 同样采用完全相同的 Fibonacci 乘数（`LoadFactor = 2`，初始 $2^{10}=1024$ 槽）。
   - `FHitSet::Contains` 显式加 `#pragma clang loop unroll(disable)` 防止 Clang 过度展开探测循环劣化 I-Cache。
   - 若命中 `Exists`，说明同一 `(Address, Size, Flags)` 在本事务进入前的原始值已落盘，直接 $O(1)$ 返回，避免循环内反复写同一字段撑爆日志。
3. **新分配堆区间过滤（`FMemoryTracker`）**：
   事务内 `malloc` 经 `DidAllocate(Addr, Size)` 插入红黑树并挂接 `OnAbort` 释放；事务内 `free` 延迟至 `OnCommit` 执行。因此对新分配区间的写入直接由 `NewMemoryTracker.Contains(Addr, Size)` 拦截（简化单路 BST 查找，时间复杂度 $O(\log K)$，其中 $K$ 为合并后的区间数），不写日志。
4. **原地相邻记录合并（`FWriteLog`）**：
   真正落盘时若新写入地址紧接上一条 `LastRecord` 末尾、同 `Flags` 且合并后总长不超过该布局 `MaxSize`，仅拷贝增量原始字节并调用 `LastRecord->SetSize(NewSize)` 原地扩展描述符，减少 `FRecord` 占用。

### 3.3 惰性延迟事务、嵌套合并与精准回滚序

- **惰性物化（Deferred Transactions）**：在已开启的事务内调用无作用域 `FContext::StartTransaction()` 时，并不立刻从 `TIntrusivePool<FTransaction, 16>` 分配实体，而是仅递增 `NumDeferredTransactions++`（“一次加载、加一、写回”）；若该子事务未发生任何堆写或回调注册即 `Commit`/`Abort`，直接 `NumDeferredTransactions--` 零开销结束。仅在首次真正写入或注册回调调用 `GetCurrentTransaction()` 时才触发 `MaterializeDeferredTransactions()` 批量推入 `FTransaction`。
- **Abort 严格四步执行序（`FTransaction::Abort()`）**：
  1. **销毁 `CommitTasks`**（`CommitTasks.Reset()`）：先析构提交回调的捕获闭包，防止其引用稍后会被回滚释放的事务内分配内存；
  2. **逆序（LIFO）执行 `PreAbortTasks`**（内存恢复前钩子）；
  3. **逆序（`WriteLog.rbegin() .. rend()`）执行 `Undo()`**：逐条按后写先恢复顺序将原始字节 `memcpy` 回写，若含 `CustomRollback` 则调 `GExternAPI.RollbackWrite(...)`；
  4. **逆序（LIFO）执行 `AbortTasks`**（内存恢复后钩子，例如释放本事务内新分配的堆块与归还资源 ID）。
- **最外层 Commit（`CommitOuterNest()`）**：清空 `PreAbortTasks` 与 `AbortTasks`，然后 **正序（FIFO）** 执行 `CommitTasks`（含延迟 `free` 与解锁）。
- **嵌套 Commit（`CommitNested()`）**：正向遍历子 `WriteLog`，丢弃落在 `Parent->IsOnStack()` 上的写入，对 `Size <= 16` 条目相对 `Parent->HitSet` 去重后再推入 `Parent->WriteLog`；同步合并 `HitSet`、键控延迟弹出栈（`DeferredPopOnCommitHandlers` / `DeferredPopOnAbortHandlers`）、三类任务数组与 `NewMemoryTracker`。

---

## 4. 运行逻辑与执行流

### 4.1 事务上下文状态机（`EContextStatus`）

```mermaid
stateDiagram-v2
    [*] --> Idle
    Idle --> OnTrack : Transact 进入最外层事务
    OnTrack --> InStaticLocalInitializer : 静态局部初始化器 (Open 语义)
    InStaticLocalInitializer --> OnTrack : 初始化深度归零
    OnTrack --> Committing : CommitTransaction 正常结束
    Committing --> OnTrack : 嵌套事务合并入 Parent
    Committing --> Completing : 最外层 CommitTasks FIFO 执行完毕
    OnTrack --> Aborting : AbortTransaction (Request / Language / Cascading)
    Aborting --> OnTrack : 非级联 Abort (仅撤销当前层)
    Aborting --> Unwinding : 级联 Abort / Retry (撤销整条事务栈)
    Unwinding --> Retrying : AbortedByCascadingRetry 触发重试
    Retrying --> OnTrack : 重入 Transact 循环
    Unwinding --> Completing : AbortedByCascadingAbort 弹出至最外层
    Completing --> Idle : CompletionTasks 执行完毕并重置 Context
```

### 4.2 嵌套事务写拦截与异常/回滚控制流

```mermaid
sequenceDiagram
    autonumber
    participant Caller as Open 调用方 (Verse / C++)
    participant Ctx as FContext (单线程事务栈)
    participant Tx as FTransaction (Closed 路径)
    participant Log as FHitSet / FMemoryTracker / FWriteLog
    participant Jump as FLongJump (Win64 256B Context)

    Caller->>Ctx: AutoRTFM::Transact(OpenFn, ClosedFn, Arg)
    Ctx->>Tx: PushTransaction(StackRange) & PushCallNest()
    Ctx->>Jump: SaveContext() 保存 CPU 寄存器快照
    Jump->>Tx: 调用 ClosedFn(Arg) (插桩机器码)
    loop 每次非栈内存写入
        Tx->>Log: 1. IsOnStack? -> 2. HitSet Fibonacci 去重 -> 3. NewMemoryTracker?
        Log-->>Tx: 未命中则向 FBlock 双端写入原始字节 + FRecord
    end
    alt 正常结束 (Commit)
        Ctx->>Tx: Commit(): 嵌套则合并入 Parent; 最外层则 FIFO 执行 CommitTasks
        Ctx-->>Caller: 返回 ETransactionResult::Committed
    else 失败回滚 (AbortTransactionAndThrow)
        Ctx->>Tx: Abort(): 析构 CommitTasks -> LIFO PreAbort -> 逆序 Undo -> LIFO AbortTasks
        Ctx->>Jump: RestoreContext() 跳过 C++ 栈展开直接跳回 CallNest::Try
        Jump-->>Caller: 返回 AbortedByRequest / Language / CascadingAbort
    end
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（`[UE5.10] AutoRTFM.Build.cs`）

| 依赖类别 | 真实项 | 作用说明 |
| --- | --- | --- |
| `PublicDependencyModuleNames` | （无） | 彻底零运行时上游依赖，避免与 `Core` 形成循环依赖 |
| `PrivateIncludePathModuleNames` | `Core` | 仅包含 `HAL/Platform.h` 获取 `DLLEXPORT`/`DLLIMPORT` 等平台宏 |
| `AutoRTFMExternalMappingFiles` | `Internal.aem`, `StdLib.Common.aem`, 平台 `StdLib.{Windows,Linux}.aem`, 可选 `ASAN`/`UBSAN`/`MSAN`/`TSAN`/`NewDelete.*.aem` | 声明外部函数 Open$\rightarrow$Closed 替换映射表 |

### 5.2 跨线程安全协议与全引擎集成点

1. **事务安全锁协议（`FTransactionallySafeMutex` 等，`Core/Public/Async/TransactionallySafeMutex.h`）**：
   - **严格两阶段封锁（Strict 2PL）原则**：在事务内获取的互斥锁**严禁在事务结束前真正释放**。即使代码在事务内调用了 `Unlock()`，锁句柄仅递减事务内重入计数并将真正的底层解锁操作挂入 `AutoRTFM::OnCommit` / `OnAbort`。
   - **防数据竞争原理**：若提前解锁，其他工作线程会读到尚未提交的“脏写”，或更致命地——在本事务 Abort 期间执行无锁 `Undo()` 恢复原始字节时与外部线程发生写-写撕裂（Torn Write）。
2. **与 `CoreUObject` 与 GC 的契约**：
   - `CoreUObject/Private/UObject/GarbageCollection.cpp`：禁止在活跃事务中执行完整 GC 或增量清除（`if (AutoRTFM::IsTransactional())` 直接跳过或触发 `AutoRTFM::UnreachableIfTransactional()`）。
   - `FUObjectItem` 标志位修改（`UObjectArray.h:234-291`）：原子修改内部标志放入 `UE_AUTORTFM_OPEN`，并在成功改变标志时挂接 `UE_AUTORTFM_ONABORT` 恢复原位；若 `UObject` 构造在事务回滚中被中止，标记 `EInternalObjectFlags::AutoRTFMConstructionAborted`（`1 << 17`），GC 的 `CallARO()` 据此安全跳过未完成构造对象的子引用遍历。
3. **与 VerseVM 的契约**：
   - `CoreUObject/Private/VerseVM/VVMContextImpl.cpp`（`FAccessContext::HandleAutoRTFMFailure`）将 AutoRTFM 事务中止状态映射为 Verse 失败语义；`VVMFloatStateSaveRestore.cpp` 使用键控 `PushOnAbortHandler` / `PopOnAbortHandler` 保护浮点环境。
4. **与 `Chaos` 物理的契约**：
   - `Chaos/Public/Chaos/PBDRigidsEvolution.h:829` 在 `UE_AUTORTFM_OPEN` 中生成粒子 `UniqueIdx` 并注册 `AutoRTFM::OnAbort` 归还索引；`Chaos/Public/Chaos/RefCountedObject.h` 将 `Release()` 减引用推迟至 `UE_AUTORTFM_ONCOMMIT`、将 `AddRef()` 补偿挂入 `UE_AUTORTFM_ONABORT`；`Chaos/Public/Chaos/Framework/Threading.h` 提供 `FPhysOpenConstructedLock`。
5. **New Rust Engine 对标**：Rust 引擎目前无独立 STM 运行时（依赖 Rust 所有权模型与显式快照回滚），相关评估见 [`engine-core`](../../modules/engine-core.md) 与 [`05-engine-gap-analysis-and-roadmap.md`](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar（核实自 `[UE5.10] Core/Private/AutoRTFM/AutoRTFMUE.cpp`）

| CVar 名称 | 默认值 / 可选值 | 源码位置 | 工程用途 |
| --- | --- | --- | --- |
| `AutoRTFMRuntimeEnabled` | `"default"`（支持 `On`/`Off`/`ForceOn`/`ForceOff`） | `AutoRTFMUE.cpp:96` | 运行时全局开关 AutoRTFM 事务执行 |
| `AutoRTFMInternalAbortAction` | `"default"`（支持 `Crash` / `Abort`） | `AutoRTFMUE.cpp:142` | 遇到不可事务化违规时触发崩溃断言还是仅中止事务 |
| `AutoRTFMRetryTransactions` | `0`（`NoRetry=0`, `RetryNonNested=1`, `RetryNestedToo=2`） | `AutoRTFMUE.cpp:168` | 压力测试模式：强制事务先回滚再重试一次，验证所有 Abort 路径正确性 |
| `AutoRTFMSanitizerMode` | `"default"`（`disable` / `warn` / `error`，需 `AUTORTFM_SANITIZER`） | `AutoRTFMUE.cpp:181` | 检测 Open 代码覆写 Closed 事务已修改内存导致的潜在回滚破坏 |
| `AutoRTFMSanitizerRecordWriteCallstacks` | 编译默认（`enable` / `disable`） | `AutoRTFMUE.cpp:212` | 为 AutoRTFM Sanitizer 记录每次 Closed 写入调用栈 |
| `AutoRTFMEnabledProbability` | 运行时默认（`[0..100]` 浮点百分比） | `AutoRTFMUE.cpp:235` | 灰度 A/B 开关阈值（`CoinTossDisable`） |

### 6.2 关键编译宏与源码核实锚点

| 宏 / 常量 | 数值 / 条件 | 源码核实锚点（`[UE5.10]`） |
| --- | --- | --- |
| `-fautortfm` / `__AUTORTFM` / `UE_AUTORTFM` | 定制 Clang 启用事务双编译 | `AutoRTFM/Public/AutoRTFM/Defines.h`, `Core/Private/AutoRTFM/AutoRTFMUE.cpp:29` |
| `-fsanitize=autortfm` / `AUTORTFM_SANITIZER` | 开启 Open/Closed 写冲突 Sanitizer | `AutoRTFM/Public/AutoRTFM.h:204` |
| `FHitSet::MaxSize` / `InitialCapacity` / `LinearProbeDepth` / `MaxCapacity` | `16 B` / `64` / `32` / `16,777,216` | `AutoRTFM/Private/HitSet.h:48-56` |
| `FWriteLog::FBlock::DefaultSize` | `2048 B` | `AutoRTFM/Private/WriteLog.h:204` |
| `AUTORTFM_USE_SAVE_RESTORE_CONTEXT` | Win64 为 `1`（256 B / 16 B 对齐寄存器缓冲） | `AutoRTFM/Private/LongJump.h:13-44` |
| `bTrackAllocationLocations` | Shipping 为 `false`，其余为 `true` | `AutoRTFM/Private/Toggles.h:17-21` |
| `UE_AUTORTFM_OPEN` / `UE_AUTORTFM_ONCOMMIT` / `UE_AUTORTFM_ONABORT` | 引擎侧作用域 Open 逃逸与延迟回调语法糖 | `AutoRTFM/Public/AutoRTFM.h` |
