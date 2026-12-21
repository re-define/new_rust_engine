# `CoreUObject` — 反射元数据、分块对象池、增量可达性 GC 与 ZenLoader / IoStore 异步加载

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 同层模块：[Core](./core-concurrency-memory.md) · [AutoRTFM](./autortfm.md) · [StateStream](./statestream.md) · NRE 对标：[`engine-core`](../../modules/engine-core.md) · [`engine-assets`](../../modules/engine-assets.md) · [`engine-jobs`](../../modules/engine-jobs.md)

---

## 1. 模块定位与核心职责

`CoreUObject` 位于 Unreal Engine 5.10 / 6.0 的 **Layer 0（对象运行时与资产 IO 基座层）**，直接架设在 [`Core`](./core-concurrency-memory.md) 与 [`AutoRTFM`](./autortfm.md) 之上，为 `Engine`、`Renderer`、`MassEntity`、`PCG`、`UAF` 及编辑器提供统一的托管对象生命周期、运行时反射、实时并行垃圾回收与高性能异步资产流送能力：

1. **轻量级反射与 $O(1)$ 类型系统（`UClass` / `UStruct` / `FField` / `FProperty`）**：将属性反射从重型 `UObject` 剥离为轻量级非 `UObject` 的 `FField` / `FProperty`（配合 `FFieldClass`）；通过 `FStructBaseChain` 基类链数组实现 $O(1)$ `IsChildOf` 判断；UE 5.10 进一步引入 `UE_WITH_CONSTINIT_UOBJECT`，允许 UHT 生成 `consteval` 编译期反射结构，大幅压缩进程冷启动耗时。
2. **引用永不失效的分块对象池（`FUObjectArray` / `FChunkedFixedUObjectArray`）**：以 65,536 项/块的分块表管理全引擎百万级 `UObject` 元数据项 `FUObjectItem`，将 `EInternalObjectFlags` 与 `RefCount` 打包入单个 64 位原子字，并支持 13 位高位指针压缩（`UE_ENABLE_FUOBJECT_ITEM_PACKING`）与弱指针序列号验证。
3. **基于 `FSchemaView` 的并行/增量可达性 GC（`FRealtimeGC` + `FUObjectCluster`）**：完全取代旧版 `EGCReferenceType` 令牌流，采用 64 位紧凑 `FMemberWord`（每字 4 个 16 位 `FMemberPacked`）+ 16 对象 3 级软件预取流水线 `FPrefetchingObjectIterator` + 4 KB 固定 `FWorkBlock` 工作窃取块；以 $O(1)$ 双色标志翻转（`SwapReachableAndMaybeUnreachable`）消除 GC 前全表清零扫描，并结合 `UE_WITH_GC_BARRIER` 支持分帧时间片增量可达性分析、分帧增量销毁（`IncrementalPurgeGarbage`）、集群 GC（`FUObjectCluster`）及 VerseVM 协同回收（FrankenGC）。
4. **事件图驱动的 ZenLoader 异步包加载与 `IoStore` 内容寻址存储（`AsyncLoading2` + `FIoDispatcher`）**：通过 `EEventLoadNode2` 九阶段屏障依赖图、`FZenPackageHeader` 零拷贝内存视图、`FPackageObjectIndex` 64 位紧凑索引，以及底层 `Core/IO` 的 `FIoDispatcher` + `FIoChunkId`（12 B）+ `FIoHash`（BLAKE3-160）+ `.utoc` 完美哈希表实现极低 CPU 占用的并行流送反序列化。

---

## 2. 代码架构与真实文件布局

```text
Engine/Source/Runtime/CoreUObject/
├── CoreUObject.Build.cs
├── Public/
│   ├── UObject/
│   │   ├── UObjectBase.h              # UObjectBase 核心头字段 (Flags/InternalIndex/Class/Name/Outer)
│   │   ├── ObjectMacros.h             # EObjectFlags / EInternalObjectFlags / EClassFlags / EPropertyFlags
│   │   ├── UObjectArray.h             # FUObjectItem / FChunkedFixedUObjectArray / FUObjectArray / FUObjectCluster
│   │   ├── Class.h                    # UField / FStructBaseChain / UStruct / UClass / UFunction
│   │   ├── Field.h & UnrealType.h     # FField / FFieldClass / FProperty 轻量级反射属性族
│   │   ├── GarbageCollectionSchema.h  # UE::GC::EMemberType / FSchemaView / FMemberPacked / FMemberWord
│   │   ├── FastReferenceCollector.h   # FPrefetchingObjectIterator / FWorkBlock / FWorkBlockifier / FWorkerContext
│   │   ├── GCObject.h                 # FGCObject / UGCObjectReferencer (非 UObject 强引用桥)
│   │   └── UObjectClusters.h          # 集群调试与 CanCreateObjectClusters
│   └── Serialization/
│       └── AsyncLoading2.h            # FPackageObjectIndex / FZenPackageSummary / FExportMapEntry / FExportBundleEntry
├── Internal/Serialization/
│   └── ZenPackageHeader.h             # FZenPackageHeader 零拷贝包头视图
└── Private/
    ├── UObject/
    │   ├── GarbageCollection.cpp      # FRealtimeGC / CollectGarbageInternal / IncrementalPurgeGarbage / GC CVar
    │   ├── GarbageCollectionInternalFlags.h # FGCFlags (Reachable / MaybeUnreachable O(1) 位翻转)
    │   ├── GarbageCollectionSchema.cpp # Schema 构建、压缩与引用计数管理
    │   ├── ReachabilityAnalysisState.h/.cpp # FReachabilityAnalysisState 增量时间片状态机与 TThreadedGather
    │   ├── UObjectArray.cpp           # GUObjectArray 分配/回收/序列号生成
    │   └── UObjectClusters.cpp        # GUObjectClusters 集群构建、合并与解体
    └── Serialization/
        ├── AsyncLoading2.cpp          # FAsyncLoadingThread2 / EEventLoadNode2 九阶段事件图 / ZenLoader 管线
        ├── ZenPackageHeader.cpp       # MakeView 解析 .uasset/.ucas Zen 包头
        └── UnversionedPropertySerialization.cpp # 无版本紧凑属性流

Engine/Source/Runtime/Core/            # IoStore & FIoDispatcher 底层存储与调度实现
├── Public/IO/
│   ├── IoDispatcher.h                 # FIoDispatcher / FIoBatch / FIoRequest / FIoReadOptions / EIoContainerFlags
│   ├── IoChunkId.h                    # FIoChunkId (12 B) / EIoChunkType
│   ├── IoHash.h                       # FIoHash (BLAKE3-160, 20 B)
│   └── PackageId.h                    # FPackageId (CityHash64 小写包名)
├── Internal/IO/
│   ├── IoStore.h                      # FIoStoreTocHeader / FIoStoreTocEntryMeta / FIoStoreTocCompressedBlockEntry
│   └── IoOffsetLength.h               # FIoOffsetAndLength (10 B 大端 40b Offset + 40b Length)
└── Private/IO/
    ├── IoDispatcher.cpp               # 后端多路挂载、优先级队列与块解码调度
    ├── IoStore.cpp                    # .utoc 读取、RSA-SHA1 签名校验与 HashChunkIdWithSeed 完美哈希
    └── PackageId.cpp                  # FPackageId::FromName (CityHash64)
```

### 2.1 关键数据结构与精确内存/位布局

#### (1) `UObjectBase` 对象头与 `FUObjectItem` 对象池槽位
`UObjectBase`（`UObjectBase.h:410-480`）在 x64 下最小固定头部包含：`vptr`（8 B）+ `EObjectFlags ObjectFlags`（4 B）+ `int32 InternalIndex`（4 B）+ 可选 `FRemoteObjectId RemoteIdPrivate` + `ClassPrivate`（8 B `TObjectPtr<UClass>`）+ `NamePrivate`（8 B `FName` 或 `const UTF8CHAR*`）+ `OuterPrivate`（8 B），共 40 B（不含远程对象 ID）。

每个活跃 `UObject` 在全局 `GUObjectArray`（底层为 `FChunkedFixedUObjectArray`，每块固定 `NumElementsPerChunk = 65536`）中对应唯一 `FUObjectItem`（`UObjectArray.h:45-92`）：

| 字段 | 大小 | 位域 / 编码布局 | 语义说明 |
| --- | --- | --- | --- |
| `FlagsAndRefCount` | 8 B | 低 32 bit：`RefCount`；高 32 bit：`EInternalObjectFlags`（位 `[14..31]`），开启 `UE_ENABLE_FUOBJECT_ITEM_PACKING` 时 `[0..12]` 复用存放 `UObject*` 高 13 位 | 单次 64 位 `InterlockedCompareExchange` 同步更新标志与引用计数，免锁评估 RootFlags + RefCount |
| `Object` / `ObjectPtrLow` | 8 B（打包时 4 B） | 8 字节对齐丢弃低 3 个零位：48 位地址拆为 32 位 `ObjectPtrLow` + 13 位高指针嵌入 `FlagsAndRefCount` | 指向实际堆上 `UObjectBase` |
| `SerialNumber` | 4 B | 自 `START_SERIAL_NUMBER = 1000` 单调递增 | `TWeakObjectPtr` 验证槽位复用的代数哨兵 |
| `ClusterRootIndex` | 4 B | `> 0`：所属集群根对象的 `InternalIndex`；`< 0`：本对象即集群根，解码 `ClusterIndex = -ClusterRootIndex - 1` | $O(1)$ 判断对象是否隶属或引领 GC 集群 |

**`EInternalObjectFlags` 核心位定义（`ObjectMacros.h:659-712`，位于 `FlagsAndRefCount` 高 32 位）**：
- `bit 14..16`：`ReachabilityFlag0 (1<<14)`、`ReachabilityFlag1 (1<<15)`、`ReachabilityFlag2 (1<<16)`（GC 可达性轮转标记位）
- `bit 17`：`AutoRTFMConstructionAborted`（AutoRTFM 事务回滚导致未构造完的废对象）
- `bit 20`：`LoaderImport`；`bit 21`：`Garbage`（镜像自 `RF_MirroredGarbage`）；`bit 22 / 27`：`AsyncLoadingPhase1 / 2`
- `bit 23`：`ReachableInCluster`；`bit 24`：`ClusterRoot`；`bit 25`：`Native`；`bit 26`：`Async`
- `bit 28`：`Unreachable`（唯一允许非 GC 线程安全读取的可达性位）；`bit 30`：`RootSet`；`bit 31`：`PendingConstruction`

#### (2) GC Schema 令牌字：`FSchemaView` & `FMemberWord`（`GarbageCollectionSchema.h:106-221`）
每个 `UClass::ReferenceSchema` 持有 64 位 `FSchemaView`（最低位 `OriginBit = 1` 区分 `EOrigin::Other` 与 `EOrigin::Blueprint`，高位指向 `FMemberWord` 数组，前导 `-1` 偏移存 `FSchemaHeader { uint32 StructStride; std::atomic<int32> RefCount; }`）。每个 8 字节 `FMemberWord` 打包 **4 个 16 位 `FMemberPacked`** 或 1 个 64 位扩展载荷（`InnerSchema` / `ObjectARO` / `StructARO` / `FStridedLayout`）：

| `FMemberPacked` 位区间 | 位宽 | 字段 | 语义与范围 |
| --- | --- | --- | --- |
| `[0..4]` | 5 bit | `Type` | `EMemberType`（18 种操作码：`Stop`, `Jump`, `Reference`, `ReferenceArray`, `StructArray`, `StridedArray`, `StructSet`, `FieldPath`, `FieldPathArray`, `FreezableReferenceArray`, `FreezableStructArray`, `Optional`, `DynamicallyTypedValue`, `ARO`, `SlowARO`, `MemberARO`, `VerseValue`, `VerseValueArray`） |
| `[5..15]` | 11 bit | `WordOffset` | 相对当前基址的 8 字节字偏移（范围 $[0, 2047]$ 字 $= 16\text{ KiB}$；超出 16 KiB 时发射 `EMemberType::Jump` 推进基址指针） |

#### (3) ZenLoader & `IoStore` 二进制结构位布局
1. **`FPackageObjectIndex`（8 B，`AsyncLoading2.h:59-178`）**：高 2 位 `[62..63]` 编码 `EType`（`0 = Export`、`1 = ScriptImport`、`2 = PackageImport`、`3 = Null`），低 62 位 `[0..61]` 编码局部导出索引、脚本路径哈希或 `(ImportedPackageIndex << 32) | ImportedPublicExportHashIndex`。
2. **`FIoChunkId`（12 B，`IoChunkId.h:18-32`）**：`[0..7]` `uint64 ChunkId`（常为 `FPackageId`）、`[8..9]` 大端 `uint16 ChunkIndex`、`[10]` `uint8 ChunkGroup`（BulkData 分组）、`[11]` `uint8 EIoChunkType`（13 种类型：`ExportBundleData=1`, `BulkData=2`, `OptionalBulkData=3`, `MemoryMappedBulkData=4`, `ScriptObjects=5`, `ContainerHeader=6`, `ExternalFile=7`, `ShaderCodeLibrary=8`, `ShaderCode=9`, `PackageStoreEntry=10`, `DerivedData=11`, `EditorDerivedData=12`, `PackageResource=13`）。
3. **`FIoHash`（20 B，`IoHash.h:28`）**：取 BLAKE3-256 的前 160 bit（兼顾抗碰撞强度与 4 B 对齐紧凑体积）。
4. **`FIoOffsetAndLength`（10 B，`IoOffsetLength.h:12-70`）**：大端 5 字节 `Offset`（40 bit，最大 $2^{40} = 1\text{ TiB}$）+ 大端 5 字节 `Length`（40 bit）。
5. **`FIoStoreTocCompressedBlockEntry`（12 B，`IoStore.h:106-165`）**：

| 字节区间 | 位宽 | 字段 | 寻址/长度上限 |
| --- | --- | --- | --- |
| `[0..4]` | 40 bit | `Offset` | 单分区最高 $1\text{ TiB}$ |
| `[5..7]` | 24 bit | `CompressedSize` | 单压缩块最大 $16\text{ MiB}$ |
| `[8..10]` | 24 bit | `UncompressedSize` | 解压块最大 $16\text{ MiB}$ |
| `[11]` | 8 bit | `CompressionMethodIndex` | 索引 `.utoc` 压缩算法表（如 Oodle Kraken/Mermaid） |

---

## 3. 核心算法原理与数学公式

### 3.1 `FStructBaseChain` $O(1)$ 类型继承判定

传统 `IsChildOf` 需沿 `UStruct::SuperStruct` 链表逐级向上指针追逐，耗时 $O(D)$（$D$ 为继承深度）且极易触发 Cache Miss。UE 5.10 在 `FStructBaseChain`（`Class.h:406-453`）中为每个 `UStruct` / `UClass` 扁平缓存从根类 `UObject` 到自身的基类指针数组 `StructBaseChainArray[0..d]`，记 $d_C = \texttt{NumStructBasesInChainMinusOne}$。判断子类 $C$ 是否继承自父类 $P$ 严格缩减为一次边界比较与一次数组查表：

$$
\operatorname{IsChildOf}(C, P) \iff \left(d_P \le d_C\right) \;\land\; \left(C.\texttt{StructBaseChainArray}[d_P] = \&P\right)
$$

时间复杂度恒定 $O(1)$，配合 `EClassCastFlags` 64 位位掩码可对核心原生基类做单指令位与判定。

### 3.2 GC 零扫描标记轮转、工作块窃取、3 级软件预取与集群折叠

1. **$O(1)$ 双标志轮转替代全表清零（`FGCFlags`）**：
   传统 Mark-Sweep 在标记阶段开始前须遍历整个对象数组将百万个对象置 `Unreachable`，耗时 $O(N_{\text{obj}})$。UE 5.10 维护两个角色互换的标志变量 `ReachableObjectFlag` 与 `MaybeUnreachableObjectFlag`（取自 `ReachabilityFlag0/1/2`）。每轮 GC 开始时，仅需在锁保护下执行一次指针/整数交换 `Swap(ReachableObjectFlag, MaybeUnreachableObjectFlag)`，上一轮全部“可达”对象即在 **$O(1)$** 时间内自动变为本轮“待证可达（MaybeUnreachable）”态；而新创建对象始终直接赋予当前 `ReachableObjectFlag`。仅在标记线程首次发现某对象时，通过原子操作 `MarkAsReachableInterlocked_ForGC` 执行：

$$
\text{Old} = \operatorname{AtomicAnd}\!\left(\text{Flags},\; \neg F_{\text{maybe}}\right), \qquad \operatorname{AtomicOr}\!\left(\text{Flags},\; F_{\text{reach}}\right)
$$

   仅首次将 `MaybeUnreachable` 置零的线程返回 `true` 并将对象推入工作队列，天然保证每个可达对象在并行遍历中只被展开一次。

2. **4 KB `FWorkBlock` 与 3 级软件预取流水线（`FastReferenceCollector.h`）**：
   > 注：早期 UE 4/5.0 的 `FGCArrayPool` 动态数组池在 UE 5.10 中已演进为固定大小的 **`FWorkBlock` + `FWorkBlockifier` + `FContextPoolScope`** 体系。

   每个 `FWorkBlock` 包含 1 个链表头 `Previous` + `ObjectCapacity = 512 - 1 - 16 = 495` 个对象指针 + `ObjectLookahead = 16` 个尾部填充哨兵（重复末项有效对象指针，合计精确 $512 \times 8 = 4096\text{ B}$）。
   工作线程消耗当前块时通过 `FPrefetchingObjectIterator` 建立深度为 16 的三段流水预取，将随机对象图遍历的内存延迟（~80–120 ns）完全隐藏在指令执行窗口内：
   - **提前 16 步（`It[16]`）**：预取 `UObjectBase::ClassPrivate` 所在缓存行；
   - **提前 6 步（`It[6]`）**：预取 `OuterPrivate` 与 `Class->ReferenceSchema`；
   - **提前 2 步（`It[2]`）**：解引用加载 `FSchemaView` 句柄；
   - **提前 1 步（`It[1]`）**：预取 `Schema->GetWords()` 令牌流数据。

   并行调度上，最多 `MaxWorkers = 16` 个工作线程各自在 `FWorkBlockifier` 攒满 495 个对象后推入无锁工作窃取队列 `FWorkstealingQueue`，空闲线程按 $O(W^2)$ 全连接窃取整块 `FWorkBlock`。

3. **集群 GC（`FUObjectCluster`）将子图折叠为 $O(1)$ 边**：
   对于烘焙静态资产（如材质树、蓝图资产、Level 内部子对象），若连通分量大小 $\ge \texttt{GMinGCClusterSize}$（默认 `2`），则构建 `FUObjectCluster`：集群内所有内部对象的 `FUObjectItem::ClusterRootIndex` 指向根索引，集群记录外部强引用表 `ReferencedClusters` 与不可入群的 `MutableObjects`。可达性分析命中集群内任意对象时，只标记其集群根并将 `ReferencedClusters` 与 `MutableObjects` 展开，跳过整个集群内部成百上千个对象的 `FSchemaView` 遍历，可达图边数显著下降。若运行时集群内对象被标记为 `Garbage` 或引用外部非法变更，则置 `bNeedsDissolving = true` 在后处理阶段自动解体（`DissolveClusters`）。

4. **时间片增量可达性与写屏障（`UE_WITH_GC_BARRIER`）**：
   当编译启用 `UE_WITH_GC_BARRIER = 1` 且开启 `gc.AllowIncrementalReachability = 1` 时，`FReachabilityAnalysisState` 按单帧预算 `gc.IncrementalReachabilityTimeLimit`（默认 `5 ms`）检查 `IsTimeLimitExceeded()`；超时后挂起全部 `FWorkerContext`（保存 `FWorkBlock` 与 `FSuspendedStructBatch`）交还主线程继续跑游戏帧。在帧间游戏逻辑执行期间，对 `TObjectPtr` / 引用容器的写屏障会把新写入的灰/白对象与集群登记到 `Private::GReachableObjects` / `GReachableClusters`（三色不变式保护），下一帧恢复 `PerformReachabilityAnalysisPass` 时将其重新并入初始根集，直到所有工作块与屏障队列全空才进入 `GatherUnreachableObjects` 与分帧 `IncrementalPurgeGarbage`。

### 3.3 `IoStore` `.utoc` 完美哈希查表与 `FPackageId` 寻址公式

1. **包名到 64 位 `FPackageId` 映射（`PackageId.cpp`）**：
   先将长包名全部转为小写宽字符缓冲区 `LowerName`，再以 CityHash64 哈希：

$$
\text{PackageId}(\text{Name}) = \operatorname{CityHash64}\!\left(\operatorname{ToLower}(\text{Name})\right) \in \mathbb{Z}_{2^{64}} \setminus \{0\}
$$

2. **`.utoc` CHD 两级完美哈希 + 溢出表（`EIoStoreTocVersion::PerfectHashWithOverflow`）**：
   为避免加载数十万 Chunk 的容器时在内存中重建庞大的 `TMap<FIoChunkId, int32>`，`.utoc` 头部直接持久化 `ChunkPerfectHashSeeds`（大小 $M$）与 `ChunkIndicesWithoutPerfectHash`（溢出线性表）。对任意 12 字节 `FIoChunkId` 字节流 $b_0, \dots, b_{11}$，带种子的 64 位 FNV-1a 哈希定义为（`IoStore.cpp:1699`）：

$$
H_0(s) = \begin{cases} \texttt{0xcbf29ce484222325} & s = 0 \\ \text{uint64}(s) & s \ne 0 \end{cases}, \qquad H_{k+1}(s) = \left(H_k(s) \cdot \texttt{0x00000100000001B3}\right) \oplus b_k
$$

   查询时先计算一级桶 $i = H_{12}(0) \bmod M$ 读取种子 $s = \texttt{Seeds}[i]$：若 $s = 0$ 则查无此块；若 $s < 0$ 则直接命中唯一槽位 `Index = -s - 1`；若 $s > 0$ 则二次哈希定位最终槽位 `Index = H_{12}(s) mod N_{\text{entries}}` 并比对 `ChunkIds[Index] == QueryId`（若落入溢出集合则扫描极短的 `ChunkIndicesWithoutPerfectHash`）。全过程零动态内存分配、支持直接 `mmap`（`IoStore.AllowMemoryMappedUtoc = true`），查询期望复杂度严格 $O(1)$。

---

## 4. 运行逻辑与执行流

### 4.1 增量可达性 GC 与增量销毁完整生命周期

```mermaid
flowchart TD
    Req["触发 CollectGarbageInternal(KeepFlags, bFullPurge)"] --> Pre["PreCollectGarbageImpl: FlushAsyncLoading -> Broadcast PreGC -> AcquireGCLock -> LockUObjectHashTables"]
    Pre --> Start["StartReachabilityAnalysis: FGCFlags::Swap O(1) 位轮转 + MarkObjectsAsUnreachable 收集根集 & FGCObject"]
    Start --> VerseStart["StartVerseGC (若启用 FrankenGC)"]
    VerseStart --> Pass["PerformReachabilityAnalysisPass: 并行展开 FWorkBlock (495 obj + 16 预取)"]
    Pass --> CheckTime{"增量模式且超过 TimeLimit (5ms)?"}
    CheckTime -- "是" --> Suspend["挂起 FWorkerContext -> 解锁 HashTables & GCLock -> 返回 GT 跑游戏帧"]
    Suspend --> Barrier["游戏帧期: GC 写屏障收集变更引用至 GReachableObjects / GReachableClusters"]
    Barrier --> NextFrame["下一帧恢复: 合并屏障对象 -> 重新加锁"]
    NextFrame --> Pass
    CheckTime -- "否: 队列全空" --> VerseStop["StopVerseGC"]
    VerseStop --> Post["PostCollectGarbageImpl: DissolveClusters -> ClearWeakReferences -> GatherUnreachableObjects"]
    Post --> Unlock["UnlockUObjectHashTables & ReleaseGCLock"]
    Unlock --> Purge["IncrementalPurgeGarbage (按时间片分帧执行 BeginDestroy -> IsReadyForFinishDestroy -> FinishDestroy -> delete)"]
    Purge --> Done["Broadcast GarbageCollectComplete & FMemory::Trim"]
```

### 4.2 ZenLoader（`AsyncLoading2`）九阶段事件图与 `FIoDispatcher` 异步管线

```mermaid
sequenceDiagram
    autonumber
    participant GT as Game Thread
    participant ALT as FAsyncLoadingThread2 (ALT / Worker)
    participant IOD as FIoDispatcher & IoStore Backend
    participant UObj as GUObjectArray (FChunkedFixedUObjectArray)

    GT->>ALT: LoadPackageAsync(PackagePath, Priority) 入队请求
    ALT->>IOD: FIoBatch::Read(FIoChunkId(PackageId, ExportBundleData))
    IOD->>IOD: .utoc 完美哈希 O(1) 定位 FIoOffsetAndLength -> 读取并异步解压 Oodle 块
    IOD-->>ALT: 完成回调释放 Package_ProcessSummary 屏障
    ALT->>ALT: 1. ProcessSummary: FZenPackageHeader::MakeView 零拷贝解析头/ImportMap/ExportMap
    ALT->>ALT: 2. ProcessDependencies -> 3. DependenciesReady (递归拉起导入包与 FDependencyBundleHeader 约束)
    ALT->>UObj: 4. CreateExports (按 FExportBundleEntry Create 命令批量分配 UObject, 置 AsyncLoadingPhase1/2)
    ALT->>ALT: 5. ResolveImports (脚本导入查全局 ScriptObjects 表, 包导入查 FPublicExportKey)
    ALT->>ALT: 6. PreloadExports (按 ExportCommandType_Serialize 反序列化属性/UnversionedSchema) -> 7. ExportsSerialized
    ALT-->>GT: 投递至 GT 队列执行 8. PostLoad -> 9. DeferredPostLoad
    GT->>UObj: 清除 AsyncLoading 标志, 触发完成委托并交付资产
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（`[UE5.10] CoreUObject.Build.cs`）

| 依赖类别 | 真实模块名 | 作用说明 |
| --- | --- | --- |
| `PublicDependencyModuleNames` | `Core`, `TraceLog`, `CorePreciseFP`, `Json` | 并发内存底座、Insights 追踪、精确浮点与元数据 JSON |
| `PrivateDependencyModuleNames` | `AutoRTFM`, `Projects`（远程对象开启时 + `libpas`；桌面编辑器 + `DerivedDataCache`） | 事务安全钩子、插件描述符与 DDC |
| `PrivateIncludePathModuleNames` | `TargetPlatform`（编译含 AppCore 时 + `ApplicationCore`） | 烘焙平台配置接口 |

### 5.2 跨线程 / 跨模块同步契约

- **GC 锁与异步加载锁边界（`FGCCSyncObject` / `FGCScopeGuard`）**：
  - `AsyncLoading2` 在后台线程（ALT）调用 `StaticAllocateObject` 创建 `UObject` 或修改 `GUObjectArray` 时必须持有 `FGCScopeGuard`（读端），并在新建对象上标记 `EInternalObjectFlags::AsyncLoadingPhase1/2` 与 `Async`（属于 `EInternalObjectFlags_GarbageCollectionKeepFlags`，确保正在后台加载但尚未挂入 GT 对象图的资产绝不会被并发 GC 误回收）。
  - GC 开始 `PreCollectGarbageImpl` 时调用 `AcquireGCLock()`（写端独占）与 `LockUObjectHashTables()`，保证可达性分析期间对象图与名称哈希表处于一致快照；完成后立即在 `PostCollectGarbageImpl` 释放 `GCLock`，允许 `BeginDestroy`/`FinishDestroy` 与后台异步加载恢复并发。
- **非 `UObject` 宿主与渲染线程销毁边界**：
  - 所有非 `UObject` 长期持有 `UObject*` 的子系统（如 `AssetManager`、`UMG`、部分渲染缓存）须继承 `FGCObject` 注册至全局 `UGCObjectReferencer`（位于 RootSet）。
  - 涉及 GPU 资源的 `UObject`（纹理、网格、材质）在 `BeginDestroy()` 仅向 RT 发送 `FRenderCommandFence`；`IncrementalPurgeGarbage` 每帧轮询 `IsReadyForFinishDestroy()` 直到 RT 确认 GPU 不再引用后，才调用 `FinishDestroy()` 与 C++ 析构释放内存。
- **向上游 / 下游服务关系**：几乎全部上层模块（`Engine`、`Renderer`、`StateStream`、`MassEntity`、`Chaos`、`PCG`、`UAF`）均直接依赖 `CoreUObject` 进行类型反射、资产序列化、对象生存期管理与 `IoStore` 异步流送。
- **New Rust Engine 对标**：Rust 引擎以静态类型 + 显式 Handle/Generation 池替代运行时 GC，对应实现见 [`engine-core`](../../modules/engine-core.md)（句柄与类型基础）、[`engine-assets`](../../modules/engine-assets.md)（内容寻址异步资产流送）与 [`engine-jobs`](../../modules/engine-jobs.md)，详细对比参见 [`05-engine-gap-analysis-and-roadmap.md`](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar（全部核实自 `[UE5.10]` 源码）

| CVar 名称 | 默认值 | 源码定义位置 | 工程调优含义 |
| --- | --- | --- | --- |
| `gc.AllowParallelGC` | `1` | `CoreUObject/Private/UObject/GarbageCollection.cpp:4766` | 启用/强制关闭多核并行可达性分析 |
| `gc.IncrementalBeginDestroyEnabled` | `1` | `CoreUObject/Private/UObject/GarbageCollection.cpp:233` | 按帧时间片增量执行不可达对象的 `BeginDestroy`/`FinishDestroy` |
| `gc.IncrementalBeginDestroyGranularity` | `10` | `CoreUObject/Private/UObject/GarbageCollection.cpp:241` | 每销毁 N 个对象检查一次时间片预算 |
| `gc.AllowIncrementalReachability` | `0`（需 `UE_WITH_GC_BARRIER=1`） | `CoreUObject/Private/UObject/GarbageCollection.cpp:336` | 开启分帧时间片增量可达性分析 |
| `gc.IncrementalReachabilityTimeLimit` | `0.005f` s（5 ms） | `CoreUObject/Private/UObject/GarbageCollection.cpp:308` | 增量可达性分析单帧时间片上限 |
| `gc.AllowIncrementalGather` | `0` | `CoreUObject/Private/UObject/GarbageCollection.cpp:351` | 控制是否增量收集不可达对象列表 |
| `gc.CreateGCClusters` | `1` | `CoreUObject/Private/UObject/UObjectClusters.cpp:28` | 启用烘焙资产集群折叠优化 |
| `gc.MinGCClusterSize` | `2` | `CoreUObject/Private/UObject/UObjectClusters.cpp:45` | 允许构建 `FUObjectCluster` 的最小对象数阈值 |
| `gc.EnableFrankenGC` | `true`（`WITH_VERSE_VM`） | `CoreUObject/Private/UObject/GarbageCollection.cpp:250` | 允许 Verse GC 与 UE GC 并行协同标记 |
| `s.AllowMultithreadedLoading` | `false` | `CoreUObject/Private/Serialization/AsyncLoading2.cpp:535` | 允许 `AsyncLoading2` 将部分加载阶段多线程展开到 Worker |
| `s.AsyncCreatePackagesFromQueueMaxTimeLimitMs` | `2.5f` ms（Editor `0.0f`） | `CoreUObject/Private/Serialization/AsyncLoading2.cpp:547` | 限制单次循环在 ALT 上创建包的时长以尽早派发多线程任务 |
| `s.AllowPreemptingPackagesDuringGC` | `true` | `CoreUObject/Private/Serialization/AsyncLoading2.cpp:623` | 允许 GC 在包创建间隙抢占 ALT 减少 GC 等待毛刺 |
| `IoStore.AllowMemoryMappedUtoc` | `true` | `Core/Private/IO/IoStore.cpp:1142` | 允许直接 `mmap` `.utoc` 容器目录而非整块读入堆内存 |

### 6.2 关键编译宏与源码核实锚点

| 宏 / 常量 | 数值 / 条件 | 源码核实锚点（`[UE5.10]`） |
| --- | --- | --- |
| `UE_WITH_GC_BARRIER` | 由 `Target.bWithGCBarrier` 注入 | `CoreUObject/CoreUObject.Build.cs:62-69` |
| `UE_ENABLE_FUOBJECT_ITEM_PACKING` | `UE_PACK_FUOBJECT_ITEM && !UE_WITH_REMOTE_OBJECT_HANDLE` | `CoreUObject/Public/UObject/UObjectArray.h:25-35` |
| `UE_WITH_CONSTINIT_UOBJECT` | 编译期 `consteval` 反射对象构造开关 | `CoreUObject/Public/UObject/UObjectBase.h:109`, `Class.h:415` |
| `FChunkedFixedUObjectArray::NumElementsPerChunk` | `64 * 1024`（65,536） | `CoreUObject/Public/UObject/UObjectArray.h:706` |
| `UE::GC::ObjectLookahead` / `FWorkBlock::ObjectCapacity` | `16` / `495`（整块 4096 B） | `CoreUObject/Public/UObject/FastReferenceCollector.h:86, 130` |
| `FReachabilityAnalysisState::MaxWorkers` | `16` | `CoreUObject/Private/UObject/ReachabilityAnalysisState.h:28` |
| `FIoStoreTocHeader::TocMagicImg` | `"-==--==--==--==-"`（16 B） | `Core/Internal/IO/IoStore.h:46` |
