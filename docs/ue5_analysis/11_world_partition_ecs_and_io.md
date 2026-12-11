# 11. Unreal Engine 5.7+ World Partition、MassEntity ECS、LWC 与 ZenLoader 资产流式 IO 深度对比

> 返回总索引：[UE 5.7+ 全模块源码逻辑、核心算法与 `new_rust_engine` 深度对比总览](../ue5_source_analysis.md)

---

## 1. 超大世界的核心四难题与整体架构对照

当开放世界扩展至数公里至数十公里、活跃实体突破数万至数十万时，引擎必须同时攻克四大工程难题：
1. **内存碎片与缓存局部性**：频繁加载/卸载区块不能引发堆碎片，核心仿真/提取不能被指针追踪拖垮；
2. **多粒度空间流式与无缝远景**：近处需要全物理/全动画、中距保持高精渲染、远处无弹窗切换为超轻量代理/HLOD；
3. **大世界坐标精度（LWC）**：数公里外 `f32` 精度跌至毫米级以上，导致顶点抖动、阴影闪烁与物理穿模；
4. **异步磁盘 IO 与世界→渲染低开销交接**：磁盘解压/上传不能卡死主线程，场景变更同步给 GPU 应尽量接近 $O(\text{dirty})$ 而非 $O(N_{\text{scene}})$。

```mermaid
flowchart TB
    subgraph UE5["UE 5.7+ 大世界架构"]
        direction TB
        WP["UWorldPartitionRuntimeHashSet\n(多网格 LHGrid + Hilbert 3D/2D 静态 R-Tree)"] --> Policy["UWorldPartitionStreamingPolicy\n(多源球/锥 + 4级优先队列 + DataLayers + 5帧 HLOD Warmup)"]
        Policy --> IO["ZenLoader (FAsyncLoadingThread2 9阶段 DAG)\n+ FIoDispatcher (.utoc 完美哈希 / .ucas Oodle 分块)"]
        IO --> Storage["双实体存储:\nAActor/Component (AoS UObject)\n+ MassEntity (128 KiB SoA Chunk + SparseElements)"]
        Storage --> LWC_U["全链路 fp64 (CPU + Chaos)\n+ 20.97km Tile-Offset / Double-Float GPU"]
        LWC_U --> Proxy["增量脏标记 -> FPrimitiveSceneProxy\n-> FGPUScene 持久化稀疏散射 O(dirty)"]
    end

    subgraph NRE["new_rust_engine 大世界架构"]
        direction TB
        Grid["单 128m 2D 网格 + Persistent 层\n(4 态距离环 + 28m 滞回)"] --> Stream["World::update_streaming\n(内存 ChunkBlueprint 实例化/卸载 + ActiveSim 物理联动)"]
        Stream --> Arena["预分配 128 MiB 连续 WorldMemoryArena\n(2048 × 64 KiB 对齐 SoA 块, 448 实体/块, O(1) 跨块迁移)"]
        Arena --> LWC_R["三层混合 LWC:\nChunk-Local f32 + DVec3 块原点\n+ 1024m GPU SceneOrigin\n+ 128m/256m Rapier 浮动原点"]
        LWC_R --> Snap["每帧不可变 RenderSnapshot 提取\n-> GpuSceneCache CPU Diff 脏散射 (>99% 跳过)"]
        IO_R["DiskIoService (优先堆 + CRC32)\n-> 64 KiB .pages 虚拟几何池 + 2D SVT 图集\n(注: .ndag/.vtex 磁盘加载目前仍同步)"] -.-> Snap
    end
```

---

## 2. 实体与组件存储：MassEntity / AActor vs 64 KiB `WorldMemoryArena` SoA

### 2.1 UE 5.7+ 双轨实体体系
1. **`MassEntity` 工业级 Archetype ECS**：
   - **并发分页句柄表（`FConcurrentEntityStorage`）**：支持最高 $2^{30}$ 实体、每页 65,536 槽位的二级分页表，8 字节代纪句柄 `FMassEntityHandle (Index:32, Serial:32)`；
   - **128 KiB 动态 SoA 块（`FMassArchetypeChunk`）**：按 `FMassElementBitSet`（统一涵盖 Fragment / Tag / ChunkFragment / SharedFragment）对实体分类，同一 Archetype 的列按对齐规则紧密打包进 128 KiB 内存块；查询先用 **64-bit 折叠签名（`CompositionSignature`）** $O(1)$ 预过滤，再做完整位图匹配；
   - **防原型爆炸的稀疏元素（`FChunkSparseElements`）**：把高频变更的临时标签/片段留在块内稀疏表（`PerEntityElements` + 块汇总位图），免去频繁迁移 Archetype 的内存拷贝；每块还携带 `int64 ActiveContentionMask` 实现块级无锁并行争用门控。
2. **传统 `AActor` / `UActorComponent`**：World Partition 默认流式载体仍为堆分配、GC 托管的 AoS `UObject` 对象图，表达力极强但缓存局部性与大批量遍历成本远逊于 SoA。

### 2.2 `new_rust_engine` 预分配 64 KiB Arena + 空间分块 SoA
[arena.rs](../../crates/engine-core/src/arena.rs) 与 [block_soa.rs](../../crates/engine-world/src/block_soa.rs) 走出了一条**“空间分区 + 固定 Schema 64 KiB Arena SoA + 128-bit 位标签”**的极简高性能路线：
- **零运行期堆分配与零碎片**：启动时单次 `alloc_zeroed` 申请整块连续大内存（默认 `128 MiB = 2048 × 64 KiB`），由 $O(1)$ Free-List 按块分配与整块归还；
- **93.07% 极密缓存行对齐布局**：每 64 KiB 块首部放 64 B `BlockHeader`，其后严格按 64 B 缓存行对齐排布 448 个实体（`136 B/实体`）：`EntityId(8B)`、`EntityTags(16B)`、`Transform(48B)`、`Bounds(16B)`、4 组纯句柄资产槽（`Mesh / Material / Skeleton / Physics`，仅存 8 B `AssetId` 绝不存资产本体）、`Tint(16B)`；冷数据（层级 `SceneGraph`、名称、光源参数、扩展 `UntypedAssetRef`）旁挂在稀疏哈希表；
- **真正 $O(1)$ 定位与零分配跨区迁移**：全局平坦表 `locations[id.index]` 一步定位 `(chunk_coord, block_id, row_index)`；`EntityTags(u128)` 切换任意物理/动画/渲染标签零原型迁移；可移动实体越过 `128m + 1m` 滞回边界时，经 `block_bytes_pair_mut` 零堆分配写入目标区块块并 `swap_remove` 源行（**审计小瑕疵**：源块所有移动实体迁空后未立即回收块，要等到 `unload_chunk` 才归还 Arena）。

---

## 3. 空间分区与流式状态机：World Partition vs 4 态距离环

### 3.1 UE 5.7+ `UWorldPartitionRuntimeHashSet` + `StreamingPolicy` 算法全解
1. **异构多网格 + Hilbert 曲线静态 R-Tree**：
   - 取代旧版单一 2D 空间哈希，UE 5.7+ 默认采用 `UWorldPartitionRuntimeHashSet`：允许为不同资产类别定义独立网格（如小物件 `128m` 网格、地标建筑 `512m` 网格、3D 垂直分层 `URuntimePartitionLHGrid` 及多级自动倍增 HLOD 网格），每个分区构建经 **Hilbert 空间填充曲线排序的静态 R-Tree** 加速空间范围查询。
2. **多流式源与 DataLayer 组合门控**：
   - 同时支持多玩家、相机、过场动画、预测速度锥（`FSphericalSector` 球+视锥）作为流式源，结合任务/剧情/天气的运行时 **DataLayers**（`Unloaded / Loaded / Activated`），每个 Cell 综合空间查询与数据层状态算出 `GetCellEffectiveWantedState`。
3. **四级确定性 Cell 优先级排序与防弹窗机制**：
   - 所有待加载 Cell 严格按 4 级键值排序：
     1. 最高优先级流式源（`EStreamingSourcePriority`）；
     2. **最高层级优先（`HierarchicalLevel` 粗层/HLOD 永远先于细层加载）**；
     3. 网格/数据层自定义优先级；
     4. 空间距离与视锥夹角加权：$\text{Score} = \text{clamp}(d^2 / R^2, 0, 1) \cdot (0.5\cos\theta + 0.5)$（越近且越在视线前方越优先）。
   - **并发限流 + 5 帧 HLOD 预热**：`wp.Runtime.MaxLoadingStreamingCells = 4` 限制同时加载数，`UpdateStreamingStateTimeLimit` 限制单帧评估毫秒预算；卸载细 Cell 切换回 HLOD 时，**强制延迟 5 帧并主动预热 Nanite 与 VT 页面**（`WarmupNanite`/`WarmupVT`），彻底杜绝切换瞬间糊图或空洞。

### 3.2 `new_rust_engine` 四态驻留环与 `ProxyOnly` SGGX 远景快路径
[world.rs](../../crates/engine-world/src/world.rs) 与 [streaming.rs](../../crates/engine-world/src/streaming.rs) 实现了紧凑高效的 **4 态距离环状态机**：
- **`Unloaded` ↔ `ProxyOnly`（1800m）↔ `LoadedDormant`（520m）↔ `ActiveSim`（320m）**，所有降级边附加 `28m` 滞回带宽防止临界抖动；
- **`LoadedDormant ↔ ActiveSim` 零内存拷贝切换**：仅在 64 KiB 块的 `tags` 列原地翻动 `PHYSICS_ACTIVE | UAF_ACTIVE` 比特位并推送 `entered/exited_active_physics` 事件联动 Rapier3D 刚体生灭；
- **特色创新——`ProxyOnly` 统一 DAG SGGX 体素快路径**：[cluster_instances.slang](../../shaders/cluster_instances.slang) 对带有 `HLOD_PROXY` 标记（`flags & 8`）的超远植被实例，直接执行 $O(1)$ 尾部扫描发射统一 DAG 的根级 `4×4×4` SGGX 体素簇，**完全绕过 8 层 BVH 遍历**且与近景细模无缝共享 `1.35 px` 投影切分阈值，无需离线维护额外两套 HLOD 代理网格！
- **与 UE5 的主要差距**：仅单一 2D `(X, Z)` 网格与单一相机流式源；无 DataLayers；所有 `ChunkBlueprint` 预先常驻内存且无每帧加载数量/时间预算与优先级排序；切换卸载无预热缓冲帧。

---

## 4. 大世界坐标精度（LWC）算法对比

| 层次 | UE 5.7+ LWC 方案 | `new_rust_engine` 三层混合 LWC 方案 |
| :--- | :--- | :--- |
| **CPU 世界空间** | 全引擎 `FVector` / `FTransform` / `FMatrix` 统一升级为原生 **`double`（fp64）** | `SpatialChunk` 原点为 `DVec3`（`128m` 整数倍），64 KiB 块内 `Transform.position` 存块内相对 `f32`（128m 范围内精度达 `~7.6 μm`），对外统一还原 `DVec3` |
| **物理引擎** | Chaos 原生 `Chaos::FReal = double`，全域无须原点重定位 | Rapier3D 为 `f32`，在 [rapier_backend.rs](../../crates/engine-physics/src/rapier_backend.rs) 实现 **`128m` 量化 / `256m` 阈值浮动原点重定位**（不唤醒休眠刚体），GT 查询快照自动透明做 `DVec3` 转换 |
| **GPU 视图与场景实例** | 三套协同：① **TranslatedWorld**（相机相对）；② **`FLargeWorldRenderPosition`（`20.97 km` Tile + Offset）**；③ **`FDFVector3` Double-Float（高低双 `f32` 提供 48-bit 尾数）** | ① 相机相对渲染矩阵（`f64` 求差后降 `f32`）；② **1024m 量化持久 `scene_origin`**（静态实例相对原点矩阵跨帧比特不变，保障脏散射 >99% 跳过），着色器实时减 `scene_origin_delta`；③ **审计发现小隐患**：阴影/VSM 投影矩阵在 [snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) 中直接将 `DVec3` 转 `Vec3` 后做光源空间点积，超过 10 km 会引入微抖动，应先减去 `scene_origin` 再降 `f32` |

---

## 5. 资产注册表、句柄解耦与异步磁盘 IO 对比

1. **UE 5.7+ ZenLoader + `FIoDispatcher` + `.utoc`/`.ucas`**：
   - `FAssetRegistryState` 只索引资产元数据与依赖图（无需打开包即可按路径/标签/类型检索）；
   - `.utoc` 目录表使用 **完美哈希（Perfect Hash）** 实现 12 字节 `FIoChunkId` $O(1)$ 定位，支持内存映射零拷贝读取与 12 字节位压缩块表（Oodle/LZ4）；
   - `FIoDispatcher` 统一调度批量异步读取（支持动态优先级修改、取消、DirectStorage 硬件直达）；
   - `FAsyncLoadingThread2` 用 **9 阶段事件驱动 DAG** 并行解析包摘要、预加载导出与分帧限时 `PostLoad`，彻底消除卡顿。
2. **`new_rust_engine`（`AssetRegistry` + `DiskIoService` + 内容寻址 `.ndag`/`.vtex`/`.pages`）**：
   - `AssetHandle<T>`（8 B 零开销 FNV-1a 强类型句柄）+ `UntypedAssetRef` + 类型擦除 `AssetRegistry` 实现了极佳的开放资产扩展性；
   - `DiskIoService`（优先堆 `BinaryHeap` + 缓存文件句柄 + IEEE CRC32 校验）已驱动 `GpuVirtualPageStreamer`（`512 × 64 KiB` 几何页池 + `O(log N)` Timeline 门控 LRU + `2176×2176` 2D SVT 物理瓦片图集 + 祖先回退页表 + 动态 `ResidencyMipMapBias`）；
   - **关键差距**：① `PageTarget::CpuChunkStaging` 已声明但尚未接入磁盘区块异步反序列化；② `.ndag` 与 `.vtex` 磁盘读取在 RT 上仍是同步 `std::fs::read`（`ensure_mesh_uploaded` 首次上传仍走 `immediate_transfer_submit`）；③ `AssetRegistry` 缺少磁盘元数据目录与引用计数驱逐回收。

---

## 6. 世界到渲染交接：持久化代理（`FSceneProxy`）vs 不可变快照（`RenderSnapshot`）

| 维度 | UE 5.7+ (`FScene` + `FPrimitiveSceneProxy` + `FGPUScene`) | `new_rust_engine` (`RenderSnapshot` + `GpuSceneCache`) |
| :--- | :--- | :--- |
| **跨线程模型** | 组件维护 4 个 1-bit 脏标志，帧末仅将脏组件通过命令队列同步到 RT 常驻镜像 `FPrimitiveSceneProxy`，`FGPUScene` 按 `FPersistentPrimitiveIndex` + `FSpanAllocator` 做纯 **$O(\text{dirty})$** 稀疏散射 | GT 帧末全量提取**完全不可变** `RenderSnapshot` 交给 RT（杜绝跨线程可变共享），RT 经 `GpuSceneCache` 与上一帧 CPU 镜像逐槽 Diff 后通过 `gpu_scene_scatter.slang` 脏散射进持久 `GpuOnly` 显存 |
| **流式抖动与复杂度** | CPU 与 GPU 双端均严格 **$O(\text{dirty})$**，流式增删实体不影响其他静态实体的槽位索引 | **审计核心瓶颈**：`extract_snapshot` + `prepare_frame` 每帧仍需 $O(N_{\text{visible}})$ 遍历与 `sort_unstable_by_key`；区块流式增删实体会导致排序后数组整体移位，引发大量未变动静态实例触发假性脏散射（目前靠 `instStableSeed` 与固定风动槽位缓解） |

---

## 7. `new_rust_engine` 大世界、ECS 与流式 IO 高 ROI 演进路线（P2）

1. **P2.1 — 持久化 `GpuInstanceSlot` + 增量脏事件流（消除 $O(N)$ 排序与流式假脏爆发）**：为实体分配稳定 `GpuInstanceSlot`（复用 `INST_FLAG_TOMBSTONE`），在 `RenderSnapshot` 中发送 `Spawned / Moved / TagChanged / Despawned` 增量事件，让 GT→RT→GPU 全链路达到真正 $O(\text{dirty})$；同步修正阴影/VSM 矩阵的 `scene_origin` 双精度预减。
2. **P2.2 — 打通异步磁盘 `.wchunk` / `.ndag` / `.vtex` 全异步管线**：把 `PageTarget::CpuChunkStaging` 接入分块二进制流式加载，将 `.ndag`/`.vtex` 迁至 `DiskIoService` + `StagingRingBuffer` 专用 Transfer DMA（彻底消灭 RT `fs::read` 与 `immediate_transfer_submit`），并增加每帧并发加载数与毫秒预算。
3. **P2.3 — 多网格 `RuntimeHashSet`、多流式源、DataLayers 与 HLOD 预热帧**：支持按资产类别划分多级网格与视锥优先排序；引入 `DataLayerBitSet`；区块切出前保留旧表象若干帧等待 `.pages`/SVT 驻留位就绪，实现真正零弹窗切换。
4. **P2.4 — 启用 `BlockHeader::archetype_id` 多原型紧致块与空块回收**：将单一 136 B 固定布局拆分为 `StaticMesh (80 B)` / `DynamicCharacter (136 B)` / `LightOnly (96 B)` / `ProxyHlod (64 B)` 4 种紧凑块，补充块级 `tags_union` 64-bit 布隆掩码实现 $O(1)$ 子系统跳块，并在 `flush_migrations` 立即回收空块。
