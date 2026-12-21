# `StateStream` — 无锁跨线程状态流、CoW `FTick` 快照与时间连续插值复制

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 同层模块：[Core](./core-concurrency-memory.md) · [AutoRTFM](./autortfm.md) · [CoreUObject](./coreuobject-reflection.md) · 相关渲染模块：[GPUScene](./gpuscene-sceneculling.md) · NRE 对标：[`engine-world`](../../modules/engine-world.md) · [`engine-render-core`](../../modules/engine-render-core.md)

---

## 1. 模块定位与核心职责

`StateStream` 位于 Unreal Engine 5.10 / 6.0 的 **Layer 0（跨线程无锁状态复制层）**，紧邻 `Core` 与 `CoreUObject` 之上，直接服务于 `Engine`、`RenderCore` 与 `Renderer`。

在传统 Unreal 架构中，Game Thread（GT）通过 `UPrimitiveComponent::SendRenderTransform_Concurrent()` / `MarkRenderStateDirty()` 逐个分配渲染命令闭合并入队到 Render Thread（RT），再由 RT 读取并更新 `FPrimitiveSceneProxy`。这种设计存在三大结构性痛点：（1）深度绑定 `UObject` / `UActorComponent` 生命周期，难以支撑 MassEntity / FastGeo 等去 UObject 化海量实体；（2）高频变换产生海量细粒度命令与跨线程锁竞争；（3）当 GT 仿真步长与 RT 渲染帧率解耦（例如 30 Hz 逻辑仿真驱动 120 Hz 渲染）时，缺乏内建的多帧快照时间插值框架。

`StateStream` 正是为彻底解决上述问题而设计的 **单生产者 CoW 快照 + 只读插值消费者 + 后台异步纪元回收** 通用跨线程复制基础设施：

1. **UHT 代码生成三元组**：通过 `USTRUCT(StateStreamStaticState)`、`USTRUCT(StateStreamDynamicState)`、`USTRUCT(StateStreamHandle)` 自动生成带逐属性脏位掩码、增量 `Apply`、双态 `Interpolate` 与依赖句柄遍历（`GetDependencies`）的强类型代码。
2. **引用永不失效的倍增分桶无锁存储（`FPow2ChunkedArray`）**：支持 GT 并发追加新元素而永不重定位旧元素地址，保证 RT 通过槽位索引或裸指针并发只读访问严格免锁。
3. **基于 `FTick` 的 Copy-on-Write 快照发布与多 Tick 合并插值**：GT 仅对当帧修改的实例触发 CoW 拷贝，未改实例零开销共享旧版本索引；RT 按自身渲染绝对时间戳 $t_{\text{render}}$ 在不可变 `FTick` 链表上自动跨越合并修改位图并做精确线性插值。
4. **后台任务异步延迟垃圾回收**：RT 消费完成后将早于 `RendTickUsed` 的历史 `FTick` 与过期状态槽位交由 `UE::Tasks::Launch` 卸载至 `LowLevelTasks` 后台工作线程异步回收，零阻塞主/渲染线程。

---

## 2. 代码架构与真实文件布局

```text
Engine/Source/Runtime/StateStream/
├── StateStream.Build.cs                     # 仅依赖 Core + CoreUObject
├── Public/
│   ├── StateStream.h                        # IStateStream 抽象流接口
│   ├── StateStreamDefinitions.h             # DefaultLaneId / StateStreamTime(double) / FStateStreamInterpolateContext / 泛型插值
│   ├── StateStreamHandle.h                  # FStateStreamHandle (16 B) / IStateStreamHandleOwner / FStateStreamCopyContext
│   ├── Pow2ChunkedArray.h                   # FPow2ChunkedArray<T, 16, 16777216> 无锁倍增分桶数组
│   ├── StateStreamStore.h                   # TStateStreamStore<T> (FPow2ChunkedArray + 侵入式自由链表)
│   ├── GenericStateStream.h                 # TStateStream<Settings> 通用 CoW Tick / 插值 / 延迟销毁 / 异步 GC 模板实现
│   ├── StateStreamManager.h                 # IStateStreamManager (GT 公共接口) & FStateStreamLaneScope
│   ├── StateStreamManagerImpl.h             # FStateStreamManagerImpl (RT 管理器与 UE::Tasks::FTask GarbageCollectTask)
│   ├── StateStreamCreator.h                 # FStateStreamCreator 静态自注册链表 (按 StreamId 升序注册)
│   ├── StateStreamDebugRenderer.h           # IStateStreamDebugRenderer 调试叠加统计接口
│   ├── TransformStateStream.h               # TransformStateStreamId = 1 接口与状态结构
│   ├── TransformStateStreamHandle.h         # FTransformHandle 强类型句柄
│   ├── TransformStateStreamImpl.h           # FTransformObject / FTransformObjectListener / FTransformStateStreamImpl
│   └── TransformStateStreamMath.h           # FTransform::Blend 与骨骼数组 TArray<FTransform> 插值特化
└── Private/
    ├── StateStreamHandle.cpp                # 句柄拷贝/移动/引用计数与 MakeInternal 实现
    ├── StateStreamManagerImpl.cpp           # Manager 生命周期、FStateStreamCreator 有序链表与 UE::Tasks::Launch GC
    └── TransformStateStreamImpl.cpp         # 渲染侧纯原生父子变换层级与脏传播

Engine/Source/Runtime/Engine/Public/StateStream/   # 上层声明式接口 (仅数据定义, 零渲染器依赖)
├── StaticMeshStateStream.h / Handle.h             # StaticMeshStateStreamId = 2
├── SkinnedMeshStateStream.h / Handle.h            # SkinnedMeshStateStreamId = 3
├── ParticleSystemStateStream.h / Handle.h         # ParticleSystemStateStreamId = 4
├── SkyAtmosphereStateStream.h / Handle.h          # SkyAtmosphereStateStreamId = 6
└── ExponentialHeightFogStateStream.h / Handle.h   # ExponentialHeightFogStateStreamId = 7

Engine/Source/Runtime/Renderer/Private/StateStream/ # RT 侧零 UObject 直写 FScene / GPUScene 实现
├── StaticMeshStateStreamImpl.h/.cpp               # 依赖 Transform(1) -> FStaticMeshSceneProxyDesc -> Scene.AddPrimitive
├── SkinnedMeshStateStreamImpl.h/.cpp              # 依赖 Transform(1) -> FSkeletalMeshObject + SkeletalMeshUpdater
├── SkyAtmosphereStateStreamImpl.h/.cpp            # FSkyAtmosphereSceneProxy 生命周期直控
└── ExponentialHeightFogStateStreamImpl.h/.cpp     # FExponentialHeightFogSceneProxy 生命周期直控
```

### 2.1 关键数据结构与精确内存布局

#### (1) `FStateStreamHandle`（16 字节跨流依赖句柄，`StateStreamHandle.h:25-51`）

| 字节偏移 | 类型 | 字段 | 语义与线程所有权规则 |
| --- | --- | --- | --- |
| `+0` | `IStateStreamHandleOwner*` | `Owner` | 指向所属流实例，供 `Game_Update`/`Game_Edit`/`Render_GetUserData` 虚派发 |
| `+8` | `uint32` | `IsInternal` | `0` = GT 外部持有句柄（拷贝/析构会增减 GT `FInstance::RefCount`）；`1` = 内部历史快照或 RT 副本（严禁修改 GT `RefCount`） |
| `+12` | `uint32` | `Id` | 1-based 实例槽位号（`InstanceIndex + 1`；`0` 表示无效空句柄） |

当句柄随状态复制到历史快照或 RT 侧时，经 `FStateStreamCopyContext`（默认 `IsInternal = 1`）或显式调用 `MakeInternal()` 将 `IsInternal` 置为 `1`：既防止 RT 析构副本时无锁竞争 GT 的 `RefCount`，又允许下游流在 RT 侧经 `Handle.Render_GetUserData()` 以 $O(1)$ 直取上游流的原生渲染对象指针（如 `StaticMesh` 流直取其父级 `FTransformObject*`）。

#### (2) `TStateStream<Settings>` 双仓库与 `FInstance` / `FTick` 布局（`GenericStateStream.h:120-196`）
每个具体流实例维护两座 `TStateStreamStore<T>` 仓库（底层均为 `FPow2ChunkedArray<T>` + `FRWLock` 保护的侵入式单向自由链表，回收槽位首 4 字节原地复写为 `NextFreeIndex`，哨兵 `~0u`）：

| 核心结构 | 关键字段 | 生命周期与线程归属 |
| --- | --- | --- |
| `FInstance`（存 `Instances` 仓） | `FStaticState StaticState`、`uint32 RefCount`、`uint32 CreateTick`、`uint32 DeleteTick (~0u)`、`TOptional<FDynamicState> RendDynamicState`、`FInstanceUserDataType* UserData` | `StaticState`/`RefCount`/`CreateTick`/`DeleteTick` 由 GT 写入；`RendDynamicState` 与 `UserData` 仅由 RT 读写，彻底物理隔离无竞争 |
| `FTick`（双向链表节点） | `TArray<uint32> DynamicStates`（每实例索引映射到 `DynamicStates` 仓槽位）、`TBitArray<> ModifiedInstances`、`PrevTick`/`NextTick`、`StateStreamTime Time`（`double`）、`uint32 Index` | `CurrentTick` 处于 GT 写窗口期间可被修改；一旦经 `Game_EndTick` 挂入 `NewestAvailableTick` 链即成为**永久不可变只读对象** |
| `FTransformObject`（RT 原生对象） | `TRefCountPtr<FTransformObject> Parent`、`FTransformObjectListener* First`（侵入式双链）、`const FTransformDynamicState* LocalState`、`FTransform WorldTransform`、`bool bDirty`, `bool bVisible` | 纯 C++ 渲染侧变换树，不触碰任何 `USceneComponent` |

---

## 3. 核心算法原理与数学公式

### 3.1 `FPow2ChunkedArray` 无锁倍增分桶寻址数学证明

`FPow2ChunkedArray<T, MinSize = 16, MaxSize = 16777216>` 定义编译期常量：

$$
\text{SkipCount} = \lceil \log_2(\text{MinSize}) \rceil = 4, \qquad \text{BucketCount} = \lceil \log_2(\text{MaxSize}) \rceil - \text{SkipCount} + 1 = 24 - 4 + 1 = 21
$$

其持有 `std::atomic<uint32> Size` 与定长指针表 `volatile int64 Buckets[21]`。第 $b \in [0, 20]$ 个桶的容量以 2 的幂严格倍增（$16, 32, 64, \dots, 16{,}777{,}216$），总容纳上限达 $16(2^{21} - 1) = 33{,}554{,}416$ 元素，且旧桶一经分配永不 `realloc` 迁移。

对任意全局元素索引 $i \ge 0$，其所属桶号 $b$、桶起始全局下标 $S(b)$、桶容量 $C(b)$ 与桶内偏移 $o(i)$ 的闭式解析映射为（`Pow2ChunkedArray.h:159-174`）：

$$
b(i) = \left\lfloor \log_2\!\left(\left\lfloor \frac{i}{16} \right\rfloor + 1\right) \right\rfloor
$$

$$
S(b) = \begin{cases} 0 & b = 0 \\ 16\left(2^b - 1\right) & b > 0 \end{cases}, \qquad C(b) = \max\!\left(\text{MinSize},\; 2^{b + \text{SkipCount}}\right) = 16 \cdot 2^b
$$

$$
o(i) = i - S(b(i)) \in \left[0,\; C(b(i)) - 1\right]
$$

**正确性校验**：
- $b=0$: $S(0)=0,\; C(0)=16 \Rightarrow i \in [0, 15] \Rightarrow \lfloor i/16 \rfloor + 1 = 1 \Rightarrow \lfloor \log_2 1 \rfloor = 0$。
- $b=1$: $S(1)=16,\; C(1)=32 \Rightarrow i \in [16, 47] \Rightarrow \lfloor i/16 \rfloor + 1 \in \{2, 3\} \Rightarrow \lfloor \log_2(\cdot) \rfloor = 1$。
- $b=2$: $S(2)=48,\; C(2)=64 \Rightarrow i \in [48, 111] \Rightarrow \lfloor i/16 \rfloor + 1 \in \{4, 5, 6, 7\} \Rightarrow \lfloor \log_2(\cdot) \rfloor = 2$。
- 归纳可得对所有 $b \ge 0$ 区间 $[16(2^b-1),\; 16(2^{b+1}-1)-1]$ 严格等价于 $2^b \le \lfloor i/16 \rfloor + 1 < 2^{b+1}$。

并发写入 `AddUninitialized` 首先原子自增 `Index = Size++` 抢占唯一槽位；若目标 `Buckets[b]` 为空，则调用 `FMemory::Malloc(C(b) * sizeof(T), alignof(T))` 并以 `InterlockedCompareExchange(&Buckets[b], NewPtr, 0)` 无锁发布（若 CAS 竞争落败，即释放自身冗余分配并直接使用胜出线程的桶指针），全程 $O(1)$ 无锁。

### 3.2 CoW 快照发布、多 Tick 位图合并与连续时间插值

1. **Copy-on-Write 快照增量规则（`Game_BeginTick` / `Edit` / `Game_EndTick`）**：
   - `Game_BeginTick`：新建 `CurrentTick`（`Index = TickCounter++`），仅浅拷贝 `NewestAvailableTick->DynamicStates`（每实例仅 4 字节索引，未改对象零状态拷贝），并清零 `ModifiedInstances` 位图。
   - 首次 `Edit(HandleId)` / `Update(HandleId, Ds)`：在 `CurrentTickLock.ReadLock()` 下发现 `ModifiedInstances[idx] == false` 时，向 `DynamicStates` 仓分配新槽位 `DsIndex`，放置构造拷贝 `OldDs`，覆写 `CurrentTick->DynamicStates[idx] = DsIndex`，置位 `ModifiedInstances[idx] = true`，并对 `OldDs` 调用 `MakeInternal(OldDs)`（递归遍历最多 256 个依赖句柄将旧快照的外部引用降级为内部只读句柄）。同一 Tick 内对同一实例的二次修改直接原地覆写新槽位，避免重复拷贝。
   - `Game_EndTick(AbsoluteTime)`：封口写入 `CurrentTick->Time = AbsoluteTime`，链接 `NewestAvailableTick->NextTick = CurrentTick`，最后原子推进 `NewestAvailableTick = CurrentTick` 发布给 RT。

2. **RT 多 Tick 跨越合并与线性时间插值（`Render_Update` / `ApplyChanges`）**：
   当 RT 渲染时间戳 $t_{\text{render}}$ 推进跨越 $k \ge 1$ 个已封口仿真 Tick $T_{m+1}, \dots, T_{m+k}$ 时，无需逐 Tick 重放中间渲染状态，只需沿链表前推并用位运算合并脏位图：

$$
M_{\text{merged}} = \bigvee_{j=1}^{k} T_{m+j}.\texttt{ModifiedInstances}
$$

   对 $M_{\text{merged}}$ 中每个置位实例 $i$：
   - 生命周期判定：设上一渲染帧所处 Tick 序号为 $I_{\text{prev}}$，当前目标 Tick 序号为 $I_{\text{cur}}$：
     - $\text{IsCreate} \iff I_{\text{prev}} < \text{CreateTick}_i \le I_{\text{cur}}$
     - $\text{IsDestroy} \iff I_{\text{prev}} < \text{DeleteTick}_i \le I_{\text{cur}}$
     - 若同帧既创建又销毁且流配置 `Settings::SkipCreatingDeletes == true`，直接短路跳过创建与销毁双操作；否则把销毁推入 `DeferredDestroys` 延迟至 `Render_PostUpdate()`，保证同帧依赖链安全。
   - 时间插值因子（当 $t_{\text{render}} < T_{\text{cur}}.\text{Time}$ 且存在 $T_{\text{prev}}$）：

$$
\Delta t = T_{\text{cur}}.\text{Time} - T_{\text{prev}}.\text{Time}, \qquad \alpha = \begin{cases} 0 & \Delta t = 0 \\ \dfrac{t_{\text{render}} - T_{\text{prev}}.\text{Time}}{\Delta t} \in (0, 1) & \Delta t > 0 \end{cases}
$$

   - 随后调用 `Ds.Interpolate(Context, From, To)`：标量按 $(1-\alpha)\cdot\text{From} + \alpha\cdot\text{To}$ 线性插值；`TransformStateStreamMath.h` 对 `FTransform` 与骨骼矩阵数组 `TArray<FTransform>` 逐骨执行 `FTransform::Blend(From, To, Factor)`（平移/缩放线性插值 + 四元数最短路径球面/规范化线性混合）。

3. **滞后水位延迟回收（`Render_GarbageCollect`）**：
   安全回收边界 `RendTickUsed` 定义为：若当前正处于 `RendTick` 区间内插值（`RendTick->Time != RendTime`），则回退一格保留 `RendTick->PrevTick` 作为插值左端点，防止删掉仍在使用的 `From` 状态；否则 `RendTickUsed = RendTick`。随后在 `UE::Tasks::Launch` 后台任务中遍历 `[OldestAvailableTick, RendTickUsed)` 链段：
   - 对每段 `Tick -> Next`，凡在 `Next->ModifiedInstances` 置位且槽号发生变更的旧 `DynamicStates` 槽位即归还自由链表；
   - 对 `Instance.DeleteTick == Tick->Index` 的已终结实例，同时释放其末版 `DynamicStates` 槽与 `FInstance` 槽；
   - 最终释放旧 `FTick` 节点并将 `OldestAvailableTick` 前移至 `RendTickUsed`。

---

## 4. 运行逻辑与执行流

### 4.1 跨线程完整帧生命周期时序（GT / RT / Worker）

```mermaid
sequenceDiagram
    autonumber
    participant GT as Game Thread (UWorld / LevelTick)
    participant SS as TStateStream (CoW FTick + Stores)
    participant RT as Render Thread (SceneRendering)
    participant WT as Worker Thread (LowLevelTasks)
    participant Scene as FScene / GPUScene

    GT->>SS: Game_BeginTick(LaneId): 浅拷贝 DynamicStates 索引表, 清空 ModifiedInstances
    GT->>SS: Game_CreateInstance / Handle.Edit() / Handle.Update() (首次写入触发 CoW)
    GT->>SS: Handle 析构 RefCount 归零 -> 标记 DeleteTick 并 MakeInternal
    GT->>SS: LevelTick: Game_EndTick(RealTimeSeconds, LaneId) 封口并发布 NewestAvailableTick
    GT->>SS: 紧接 Game_BeginTick(LaneId) 开启下一仿真帧窗口
    GT->>RT: ENQUEUE_RENDER_COMMAND(UpdateStateStream) (每帧仅 1 条渲染命令)

    RT->>SS: FStateStreamManagerImpl::Render_Update(RealTimeSeconds)
    SS->>SS: 推进 RendTick 链表, 按位 OR 合并 ModifiedInstances, 计算插值因子 alpha
    SS->>Scene: 按流注册序依次执行 Render_OnCreateInline -> UpdateInline -> DestroyInline
    Note over SS,Scene: Id=1 Transform 更新 FTransformObject 并广播 Listener -> Id=2 StaticMesh / Id=3 SkinnedMesh 直写 FScene
    RT->>SS: Render_PostUpdate(): 处理同帧 DeferredDestroys & PushChangesToStream()
    RT->>WT: Render_GarbageCollect(true) -> UE::Tasks::Launch 异步回收旧 FTick 与过期槽位
```

### 4.2 流间零 UObject 依赖与脏广播执行链

```mermaid
flowchart LR
    TStream["FTransformStateStreamImpl (Id=1)"] --> TObj["FTransformObject 渲染侧层级树"]
    TObj -- "FTransformObjectListener 侵入式双链\nOnTransformObjectDirty()" --> SMObj["FStaticMeshObject (Id=2)"]
    TObj -- "WorldTransform + BoneTransforms" --> SKObj["FSkinnedMeshObject (Id=3)"]
    SMObj --> AddSM["FStaticMeshSceneProxyDesc -> FScene::AddPrimitive / UpdateTransform"]
    SKObj --> AddSK["FSkinnedMeshSceneProxyDesc -> FSkeletalMeshObject::Update + SkeletalMeshUpdater"]
    AddSM --> GPUScene["GPUScene / SceneCulling"]
    AddSK --> GPUScene
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖表（`[UE5.10] StateStream.Build.cs`）

| 依赖类别 | 真实模块名 | 作用说明 |
| --- | --- | --- |
| `PublicDependencyModuleNames` | `Core`, `CoreUObject` | `UE::Tasks::Launch`、`FRWLock`、`FPow2ChunkedArray` 内存分配与 `USTRUCT` 反射代码生成支持 |
| `PrivateDependencyModuleNames` | （无） | 保持极端轻量，不反向依赖 `Engine`、`RenderCore` 或 `Renderer` |

反向依赖关系（核实自各模块 `.Build.cs`）：
- `Engine.Build.cs`：`PublicDependencyModuleNames` 引入 `StateStream`，在 `Engine/Public/StateStream/` 声明 5 套业务流接口，在 `World.cpp`（初始化注册 Lane 并将 `FScene*` 写入 `Game_SetLaneUserData(LaneId, Scene)`）与 `LevelTick.cpp:2067-2068` 驱动帧级 Tick 边界。
- `RenderCore.Build.cs` & `Renderer.Build.cs`：`PrivateDependencyModuleNames` 引入 `StateStream`；`Renderer.cpp:201-202` 创建 `FRendererStateStreamManager` 并经 `FStateStreamCreator::RegisterStateStreams()` 按 `StreamId` 升序注册全部渲染流；`SceneRendering.cpp:5418-5421` 在每帧视图准备时派发唯一一条 `UpdateStateStream` 渲染命令。

### 5.2 跨线程安全与设计边界契约

| 交互边界 | 生产者 / 消费者 | 同步原语与安全不变量 |
| --- | --- | --- |
| GT 并发建/改实例 $\leftrightarrow$ GT 自身 | 多 Worker / GT（经 `CurrentTickLock`） | `CurrentTickLock`（`FRWLock`）仅协调 GT 侧对 `CurrentTick` 数组扩容与位图更新，**RT 永不触碰 `CurrentTick` 也不获取该锁** |
| GT 封口发布 $\rightarrow$ RT 消费 | 单生产者（GT）$\rightarrow$ 单消费者（RT） | `NewestAvailableTick` 之前的所有历史 `FTick` 及其指向的 `DynamicStates` 严格不可变；`FPow2ChunkedArray` 旧桶地址永不移动，保证 RT 索引只读安全 |
| RT 消费 $\rightarrow$ 异步 GC 回收 | RT 同步触发 $\rightarrow$ `LowLevelTasks` Worker | `FStateStreamManagerImpl::Render_GarbageCollect` 开始前先 `GarbageCollectTask.Wait()` 确保至多 1 个后台 GC 在飞；GC 仅回收严格早于 `RendTickUsed` 的节点，且 `TStateStreamStore::Remove` 通过内部短临界区 `FRWLock` 归还自由链表槽位 |
| 跨流注册顺序依赖 | `FStateStreamCreator` 全局侵入式有序链表 | 按 `StreamId` 严格升序插入（`Transform=1 < StaticMesh=2 < SkinnedMesh=3 < Particle=4 < SkyAtmosphere=6 < ExponentialHeightFog=7`），保证 `Render_Update` 先更新父级 `FTransformObject` 再驱动依赖其 `UserData` 的网格流 |

- **New Rust Engine 对标**：本模块对应的跨线程快照复制与无锁帧同步架构参见 [`engine-world`](../../modules/engine-world.md) 与 [`engine-render-core`](../../modules/engine-render-core.md)，差距分析与 Rust 侧改造建议参见 [`05-engine-gap-analysis-and-roadmap.md`](../05-engine-gap-analysis-and-roadmap.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 关键编译宏、UHT 标记与模板策略配置

> 核实说明：`StateStream` 模块本身刻意保持零运行时 CVar 开销（全目录无 `TAutoConsoleVariable` / `FAutoConsoleVariable`），其行为全部由编译期策略、UHT 元数据宏与流注册 ID 控制。

| 配置宏 / 策略项 | 默认值 / 含义 | 源码核实锚点（`[UE5.10]`） |
| --- | --- | --- |
| `UE_STATESTREAM_TIME_TYPE` | 默认 `double`（定义为 `StateStreamTime`） | `StateStream/Public/StateStreamDefinitions.h:23-27` |
| `FPow2ChunkedArray<T, MinSize, MaxSize>` | 默认 `MinSize = 16`, `MaxSize = 16777216`（21 桶） | `StateStream/Public/Pow2ChunkedArray.h:17-22` |
| `TStateStreamSettings::SkipCreatingDeletes` | 默认 `false`（置 `true` 时同帧创建并销毁的瞬态实例短路跳过） | `StateStream/Public/GenericStateStream.h:40, 742` |
| `STATE_STREAM_DEBUG_CREATE_DESTROY` | 默认 `0`（置 `1` 时每 100 帧翻转 `Render_Enable` 压测全量重建/销毁） | `StateStream/Private/StateStreamManagerImpl.cpp:8, 107` |
| `DECLARE_STATESTREAM(Type)` / `DECLARE_STATESTREAM_HANDLE(Type)` | UHT 为 `StateStreamStaticState`/`DynamicState`/`Handle` 生成绑定与句柄转发 | `StateStream/Public/StateStreamDefinitions.h:15`, `StateStreamHandle.h:80` |
| `STATESTREAM_CREATOR_INSTANCE` / `_WITH_DEPENDENCY` | 静态全局构造器向 `FStateStreamCreator` 按 `StreamId` 升序自注册 | `StateStream/Public/StateStreamCreator.h`, `Renderer/Private/StateStream/*.cpp` |
| `DECLARE_STATESTREAM_COUNTER_STATS` | 同时注册 `STATGROUP_StateStream` 与 Unreal Insights 原子计数器 | `StateStream/Public/GenericStateStream.h:16-26` |

### 6.2 已注册流 ID 与帧级核心挂载锚点索引

| 流 / 挂载点 | 标识 / 行号 | 源码核实路径（`[UE5.10]`） |
| --- | --- | --- |
| `TransformStateStreamId` | `1` | `StateStream/Public/TransformStateStream.h:59` |
| `StaticMeshStateStreamId` | `2`（依赖 `1`） | `Engine/Public/StateStream/StaticMeshStateStream.h:57` |
| `SkinnedMeshStateStreamId` | `3`（依赖 `1`） | `Engine/Public/StateStream/SkinnedMeshStateStream.h:52` |
| `ParticleSystemStateStreamId` | `4` | `Engine/Public/StateStream/ParticleSystemStateStream.h:44` |
| `SkyAtmosphereStateStreamId` | `6` | `Engine/Public/StateStream/SkyAtmosphereStateStream.h:126` |
| `ExponentialHeightFogStateStreamId` | `7` | `Engine/Public/StateStream/ExponentialHeightFogStateStream.h:118` |
| 世界初始化与 `Scene` Lane 绑定 | `L2478-2481` | `Engine/Private/World.cpp` |
| GT 每帧 `Game_EndTick` $\rightarrow$ `Game_BeginTick` | `L2067-2068` | `Engine/Private/LevelTick.cpp` |
| RT 管理器创建与流自注册 | `L201-202` | `Renderer/Private/Renderer.cpp` |
| RT 帧更新与异步后台 GC 投递 | `L5418-5421` | `Renderer/Private/SceneRendering.cpp` |
