# 03. Unreal Engine 5.7+ PCG（程序化内容生成）系统源码深度剖析与 `new_rust_engine` 对比

> 返回总索引：[UE5 五大子系统源码分析总览](../ue5_source_analysis.md)

---

## 1. Unreal Engine 5.7+（`ue5-main`）PCG 系统源码架构

Unreal Engine 的 PCG（`Engine/Plugins/PCG/`）已从早期编辑器辅助散布工具演进为一套**支持多级网格运行时流式生成、SoA 列式数据压缩、CPU 时间片多线程调度、以及零回读 GPU Compute 直写 `GPUScene`** 的全功能程序化世界引擎。

### 1.1 编译型 DAG、层次网格链接与时间片并发执行器

- **图与节点模型**：
  - `UPCGGraph`（`Engine/Plugins/PCG/Source/PCG/Public/PCGGraph.h`）：资产级有向无环图，包含 `UPCGNode`、`UPCGPin`、`UPCGEdge`、`FInstancedPropertyBag` 用户参数、嵌套子图及按 `(GridSize, ComputeGraphIndex)` 池化的 `FComputeGraphInstancePool`。
  - `UPCGSettings`（`PCGSettings.h`）：不可变配置即数据（本身继承 `UPCGData`），通过反射宏（`PCG_Overridable`、`PCG_OverridableCPUAndGPU`、`PCG_OverridableCPUAndGPUWithReadback`）自动生成可覆写引脚，并计算 `GetSettingsCrc()` 支撑确定性缓存。
  - `IPCGElement`（`PCGElement.h`）+ `FPCGContext`（`PCGContext.h`）：无状态线程安全处理器配对有状态执行上下文（阶段机：`NotExecuted → PrepareData → Execute → PostExecute → Done`），支持工作线程安全构造 `UObject`（`NewObject_AnyThread`）、运行期追加动态依赖（`DynamicDependencies`）以及跨帧主动让出（`PauseUntilNextFrame()`）。
- **图编译器 `FPCGGraphCompiler`**（`Private/Graph/PCGGraphCompiler.h/.cpp`）：
  将 `UPCGGraph` 按每个目标 **`GenerationGridSize`** 编译并缓存为扁平的 `TArray<FPCGGraphTask>`（独立发布包中烘焙为 `UPCGGraphCompilationData`），执行五项核心编译优化：
  1. **静态子图内联与静态裁剪**（`CullTasksStaticInactive`）：展开非递归静态子图、消除 `UPCGRerouteSettings` 并剔除无输出连接的死分支。
  2. **多级网格解析与跨网格桥接**（`ResolveGridSizes` / `CreateGridLinkages`）：按输入与 `UPCGHiGenGridSizeSettings` 推导每个任务的最细网格；每当边从粗网格流向细网格时，自动插入 `FPCGGridLinkageElement` 按 `FPCGStack` 唯一 `ResourceKey` 跨网格传递父级输出，并裁剪掉不属于当前网格的任务。
  3. **GPU 孤岛折叠**（`FPCGGraphCompilerGPU::CreateGPUNodes`）：识别相邻可运行于 GPU 的节点子图，自动打包为单个 `FPCGComputeGraphElement` 任务。
  4. **CNF 动态分支裁剪表达式**（`FPCGPinDependencyExpression`）：在每个任务上编译合取范式布尔表达式（64-bit 引脚掩码）；运行时一旦上游置位 `InactiveOutputPinBitmask`，执行器立即裁剪整条失效下游链路（`CullInactiveDownstreamNodes`）。
  5. **单消费者零拷贝窃取分析**（`bIsUsedMultipleTimes` / `CanStealOutputData()`）：若某输出引脚仅被单个下游消费，允许下游原地修改数据免深拷贝。
- **时间片并发执行器 `FPCGGraphExecutor`**（`Private/Graph/PCGGraphExecutor.h/.cpp`）：
  - 任务流转：`ScheduledTasks → Tasks (等待依赖) → ReadyTasks → ActiveTasks / ActiveTasksGameThreadOnly ↔ PausedTasks`。
  - 通过严格 4 级锁顺序（`ScheduleLock [L1] → TasksLock [L2] → LiveTasksLock [L3] → PausedTaskSuccessorsLock [L4]`）与工作线程 `TryLock` 彻底避免死锁与自旋等待；默认运行时帧预算 `pcg.FrameTime = 5.0 ms`（编辑器 15 ms，调度占比上限 30%），异步线程受 `pcg.Async.OutOfTickBudgetInMilliseconds` 与 `pcg.Runtime.MaxExecutingThreads`（默认 8）限流，并可选配无锁 `TMpscQueue` 驱动的独立 `FPostTaskExecuteConsumerThread`。
  - 节点内部点遍历使用 `FPCGAsync::AsyncProcessingRangeEx`（`Public/Helpers/PCGAsync.h`，默认 64 点分片）实现确定性序并发与中途中断续算；结果存入 CRC 索引的 `FPCGGraphCache`（`TLruCache` + 显式内存预算回收）。

### 1.2 从 AoS 到 SoA 单值压缩的数据模型（`UPCGPointArrayData`）

- **空间数据与惰性 CSG**：`UPCGData` → `UPCGSpatialData`（`Public/Data/PCGSpatialData.h`）支持解析式 `SamplePoint`/`ProjectPoint` 与惰性隐式布尔组合（`Intersection` / `Union` / `Difference` / `Projection`），仅在必要时经 `FPCGPointDataCache` 离散化为点云；此外还支持 `UPCGSurfaceData`、`UPCGSplineData`、`UPCGParamData`（属性表）与 `UPCGDynamicMeshData`。
- **点云存储革命**：`UPCGBasePointData`（`Public/Data/PCGBasePointData.h`）提供跨步视图 `TPCGValueRange<T>` 与 `PCGPointOctree`，底层由旧 AoS `UPCGPointData` 全面切换至现代 SoA **`UPCGPointArrayData`**（`Public/Data/PCGPointArrayData.h`、`PCGPointArray.h`）：
  - **单值压缩（Single-Value Compression）**：每个原生属性（Transform/Density/Bounds/Color/Steepness/Seed/MetadataEntry）由 `FPCGPointArrayProperty<T>` 封装——若所有点同值，仅存 1 个标量 `Value`（**零数组分配**）；写入不同值时才惰性展平。
  - **Copy-On-Write 列继承**：通过 `ParentData` + `InheritedProperties` 掩码零拷贝共享上游未修改列，仅在写入列时 `FlattenPropertyIfNeeded<Property>()`。
- **多域层级元数据**（`Public/Metadata/PCGMetadata.h/.cpp`、`PCGMetadataDomain.h`）：支持 `Data`（整表）与 `Elements`（逐点/控制点）多域，父链 COW 继承、值去重映射（`EntryToValueKeyMap`）、权重插值，并在 5.7/5.8 扩展支持任意结构体与容器属性（`TArray` / `TSet` / `TMap`）。

### 1.3 多级网格、World Partition 与无组件运行时流式生成

```mermaid
flowchart TB
    Sources["FPCGGenSourceManager\n(玩家 / 编辑器相机 / WP 流式源 / GenSourceComponent)"] --> Sched["FPCGRuntimeGenScheduler"]
    Sched --> Policy["UPCGSchedulingPolicyDistanceAndDirection\n(距离 + 视锥权重 + Priority += GridSize 确保粗网先于细网)"]
    Policy --> Gate{"门控检查\n1. WorldPartition + DataLayer 就绪?\n2. RVT Priming 完成?"}
    Gate -->|"是"| ExecMode{"UseActorComponentlessGeneration?"}
    ExecMode -->|"新路径 (5.7/5.8)"| CompLess["UPCGRuntimeGenExecutionSource\n(轻量 UObject，无 APCGPartitionActor)"]
    ExecMode -->|"传统路径"| PartActor["PartitionActorPool (APCGPartitionActor)\n+ Local UPCGComponent"]
    CompLess --> Exec["FPCGGraphExecutor (5ms 时间片)"]
    PartActor --> Exec
    Exec --> Res["UPCGManagedResource (CRC 复用)\n/ FastGeo / ProceduralISM"]
```

- **层次化 2 的幂网格（`EPCGHiGenGrid`）**：从 `Grid4`（4m）至 `Grid4194304` + `Unbounded`，每个层级配独立画质半径（`FPCGRuntimeGenerationRadii` + `CleanupRadiusScalar = 1.1` 滞回）。
- **`FPCGRuntimeGenScheduler`**（`Private/RuntimeGen/PCGRuntimeGenScheduler.cpp`）：按距离、视向权重与 `Priority += GridSize`（确保粗网格严格先于细网格生成）排队，受 `pcg.RuntimeGeneration.NumGeneratingComponents`（默认 16）节流，并强制门控 `UWorldPartitionSubsystem::IsStreamingCompleted` 与 **RVT 提前预热（`TickRequestVirtualTexturePriming`）**。
- **5.7/5.8 无组件运行时源**：`UPCGRuntimeGenExecutionSource`（`Internal/RuntimeGen/PCGRuntimeGenExecutionSource.h`）直接绕过 `APCGPartitionActor` 与本地 `UPCGComponent` 的重量级 Actor 构造开销。离线大世界烘焙则由 `UPCGWorldPartitionBuilder`（2D 迭代单元格加载 + Commandlet GPU 渲染支持 + CRC 无改动回退）承接。

### 1.4 GPU Compute PCG 与零回读 `GPUScene` 直写

- **GPU 图编译与 13 阶段 RDG 状态机**（`Private/Graph/PCGGraphCompilerGPU.h`、`Private/Compute/PCGComputeGraph.h`、`Private/Compute/Elements/PCGComputeGraphElement.h/.cpp`）：
  - 将连通 GPU 节点打包为 `UPCGComputeGraph`（含统一 GPU `AttributeTable`/`StringTable` 绑定 `UPCGDataBinding`），运行时通过 13 阶段非阻塞状态机提交至场景 `FSceneInterface` RDG 渲染组（含 Post-TLAS 阶段支持 GPU 内联硬件光追 `PCGRayTrace::RenderPCGRayTraceInline`）。
- **零回读驻留与直写 `GPUScene`**：
  - `UPCGDataCollectionDataInterface` 在 RDG 分配持久化 `FRDGPooledBuffer` 并包装为 `UPCGProxyForGPUData` 传递至下游 GPU 节点（仅当 CPU 节点消费时才按需异步 `FRHIGPUBufferReadback`）。
  - `UPCGStaticMeshSpawnerKernel` + `UPCGInstanceDataInterface` 在 `PostSubmit` 阶段调用 `Scene->UpdatePrimitiveInstancesFromCompute`，执行 **`FPCGSceneWriterCS`**（`PCGCompute/Internal/PCGSceneWriterCS.h`）将生成实例变换与自定义数据**直接写入 `GPUScene`**，驱动零 CPU 实例数组的 `UPCGProceduralISMComponent` 或无 Actor 的 **FastGeo**（`PCGFastGeoInterop`）。
- **生态与 PVE**：`PCGNaniteAssembliesInterop`（`UPCGNaniteAssemblyStaticMeshBuilderSettings`）将 PCG 点云直接烘焙为硬件微实例化 Nanite Assembly `UStaticMesh`；`PCGGrammar` 提供建筑形状文法（`[A,B]*`）；`ProceduralVegetationEditor`（`UProceduralVegetationGraph : UPCGGraph`）直接建构于 PCG 之上导出骨骼化体素 Nanite Foliage。

---

## 2. `new_rust_engine`（`engine-procgen` + `engine-world`）源码现状

`crates/engine-procgen/src/` 包含 5 个纯 Rust 模块（`lib.rs`、`foliage.rs`、`geology.rs`、`baker.rs`、`biome.rs`），与 `crates/engine-assets/src/{assembly.rs, dag_bvh.rs}`、`crates/engine-world/src/{streaming.rs, world.rs}` 及 `apps/citadel-studio/src/{kovir.rs, kovir_assets.rs}` 协同构建 3.2 km 峡湾世界：

- **强项：高纯度零依赖程序化 3D 资产生成**
  - **植物学 3D 针叶树与 Nanite Assembly**（[foliage.rs](../../crates/engine-procgen/src/foliage.rs)、[assembly.rs](../../crates/engine-assets/src/assembly.rs)）：黄金角叶序（`2.3999631 rad`）、管状弯曲树干与下垂主枝、6 三角形 V 折 3D 针叶簇（零 Alpha 面片）、烘焙树冠 AO + 材质分类 + 无缝树皮 PBR；调用 `engine_assets::skin_foliage_mesh` 绑定当前已升级的 **12 骨骼层级树干+主枝风动骨架**（注：`engine-procgen/src/foliage.rs:6` 注释仍残留旧“4-bone”表述，底层已为 12 骨骼）；`generate_conifer_assembly` 输出 1 树干 + 3 复用枝簇的模块化装配体（`5×–12×` 唯一几何压缩）。
  - **3D Voronoi 脆性断层岩体**（[geology.rs](../../crates/engine-procgen/src/geology.rs)）：细分二十面体 + 8–64 平面平滑最小 Voronoi 节理切割 + 倾斜岩层波纹 + 3D 脊状 FBM + 曲率边缘磨损 PBR 与 16-bit 置换图。
  - **64 KiB SoA 零碎片分块流式底座**（[world.rs](../../crates/engine-world/src/world.rs)、[streaming.rs](../../crates/engine-world/src/streaming.rs)）：128m 分块、`Unloaded ↔ ProxyOnly ↔ LoadedDormant ↔ ActiveSim` 四态流式环、预分配 64 KiB SoA 内存块 `O(1)` 整块回收与实体跨区无缝迁移。
- **源码审计暴露的关键短板**
  1. **启动期全量同步预生成 + 同步流式提交**：[kovir.rs](../../apps/citadel-studio/src/kovir.rs) 在启动阶段同步一次性构建全部 **625 个 `128m` `ChunkBlueprint`**（1,250 个高/低地形网格 + 内联森林散布）；`World::update_streaming()` 单帧同步克隆并生成所有跃迁区块，无时间片预算、无异步后台按需生成。
  2. **无 DAG 图与列式属性系统**：仅提供命令式生成器函数与固定 `PcgPlacement` / `BiomeLayerRule` 结构体；且 Kovir 主体森林散布直接硬编码在 `kovir.rs` 中，仅在内圈 `9×9` 块对 2 条辅助规则调用了 `evaluate_pcg_chunk`。
  3. **`biome.rs` 真实缺陷**：[biome.rs](../../crates/engine-procgen/src/biome.rs) 将 `let mut layer_pts = Vec::new()` 放在 `for rule in rules` 循环内部，导致虽然文档声称上层树冠会抑制下层灌木，实际竞争**仅限同层内部**；间距检测为 $O(N^2)$ 线性扫描且缺乏跨块 Halo 边界一致性检测。
  4. **`NaniteAssemblyAsset` 在 CPU 侧被展平**：[kovir.rs](../../apps/citadel-studio/src/kovir.rs) 在 `build_kovir_scene` 中将每棵树的 `asm.placements` 展开为 ~50+ 个独立 `EntitySpawnDesc`（且丢弃了 `pl.bone_index`），仅省了 Mesh 显存，未能省去 ECS 与实例剔除开销。
  5. **双烘焙器分裂与零 GPU Compute PCG**：运行时主渲染使用的是 [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) 的完整多层统一三角+SGGX 体素 DAG 烘焙器，而 [baker.rs](../../crates/engine-procgen/src/baker.rs) 的独立 `.pages` 打包器仍停留在 LOD0 + 硬编码绿色体素；全部程序化散布均在单线程 CPU 执行，零 GPU Compute PCG。

---

## 3. 核心架构逐项对比表

| 对比维度 | UE 5.7+（`ue5-main`）PCG | `new_rust_engine`（`engine-procgen` + `engine-world`） |
| :--- | :--- | :--- |
| **图与并发执行** | 编译型 DAG（`FPCGGraphCompiler` 静态+CNF动态裁剪 / HiGen `GridLinkage` / Alias 窃取）+ 5 ms 时间片 `FPCGGraphExecutor` + 节点内并行 `FPCGAsync` + CRC LRU 缓存 | 无图执行器；命令式 Rust 函数在启动期同步单线程执行；无节点结果缓存 |
| **数据与属性模型** | 多态 `UPCGData` + 惰性空间 CSG + **SoA `UPCGPointArrayData`**（单值压缩 + COW 列继承）+ 多域 COW `UPCGMetadata` + `PCGPointOctree` | 固定 `PcgPlacement` / `BiomeLayerRule` / `EntitySpawnDesc`；无动态属性列、无空间 CSG、无点八叉树 |
| **运行时分区流式** | `EPCGHiGenGrid` 多级网格（4m..4194km）+ 多源 `FPCGRuntimeGenScheduler` 粗→细视锥优先生成 + WP/RVT 门控 + 无组件 `UPCGRuntimeGenExecutionSource` | 单级 128m `World` 网格 + 64 KiB SoA 零碎片四态流式；但 625 块在启动时全量预烘焙，运行时同步跃迁无时间片限流 |
| **GPU Compute PCG** | `FPCGGraphCompilerGPU` + `UPCGComputeGraph` 13 阶段 RDG + `UPCGProxyForGPUData` 零回读驻留 + GPU 内联光追 + **`FPCGSceneWriterCS` 直写 `GPUScene`** | **零 GPU Compute PCG**；所有生成在 CPU 完成，GPU 仅负责下游剔除 |
| **生态规则与程序化资产** | `PCGBiomeCore` + `PCGGeometryScriptInterop` + `PCGGrammar` + `PCGNaniteAssembliesInterop` + `ProceduralVegetationEditor` | 纯 Rust 3D 植物/Voronoi 岩体/12 骨骼蒙皮质量突出；但 `biome.rs` 竞争未跨层且无跨块 Halo，Assembly 在 CPU 展平为 ~50 实体/树 |

---

## 4. `new_rust_engine` 演进路线建议

1. **P0 — 立刻修复 `biome.rs` 并接入按需懒生成 + 限帧提交**：
   - 修复 [biome.rs](../../crates/engine-procgen/src/biome.rs)：将竞争足迹提升为跨层共享的 2D 空间哈希网格，并采用 `chunk_size + 2 * max_radius` Halo + 世界坐标确定性哈希，保证跨块 100% 无缝且 $O(1)$ 查询。
   - 用基于 `engine-jobs` WorkerPool 的 **`RuntimePcgScheduler`** 取代 `kovir.rs` 启动全量构造 625 块：仅当区块进入 `ProxyOnly`/`LoadedDormant` 时按 `(层级, 距离, 视锥点积)` 后台异步生成，主线程 `World::update_streaming` 设 2–4 ms 提交预算并加 `(chunk_coord, rules_crc)` LRU 缓存。
2. **P1 — 引入轻量 Rust PCG DAG + SoA COW `PointCloud` + 多级网格**：
   - 借鉴 `UPCGPointArrayData` 定义 `enum Column<T> { Uniform(T), Dense(Vec<T>) }` 与 `Arc` COW 属性表，在 `engine-jobs` DAG 调度器上支持 `512m`（宏观地貌/聚落）→ `128m`（森林/巨岩）→ `32m`（近景灌木/碎石）三级网格。
3. **P2 — 原生 GPU Nanite Assembly 展开与 Slang GPU Compute PCG**：
   - 每棵装配树仅保留 **1 个 ECS 实体**，将 `AssemblyPartPlacement[]` 驻留 SSBO 并在 `cluster_instances.slang` 中直接按 `bone_matrix[pl.bone_index] * pl.local_transform` 展开（恢复真正 6×–12× 实体缩减并保留枝干骨骼）。
   - 将高密度近景草丛/蕨类/碎石迁移至 Slang Compute Shader（对标 `FPCGSceneWriterCS`），直接采样 GPU 高度/坡度/生态图写入间接实例缓冲（零 CPU 回读、零 ECS 实体）。
4. **P3 — 统一 `.pages` 烘焙器与形状文法**：
   - 将 `engine-procgen/src/baker.rs` 与 `engine-assets/src/dag_bvh.rs` 统一为单一多层 SGGX DAG `.pages` 管线；将生态规则外置为 RON/JSON 资产并引入轻量化建筑形状文法取代聚落硬编码坐标。
