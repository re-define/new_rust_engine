# `engine-render-core` — 去中心化渲染框架、持久 GPUScene、RayScene 与流式虚拟资源

- **所属层级**：Layer 2 — 渲染硬件接口与图编译层（Render-Thread Framework, Persistent GPUScene, Hybrid RayScene, NDAG & SVT/RVT Runtime）
- **Crate 路径**：`crates/engine-render-core`
- **工作区依赖**：`engine-core`、`engine-gpu-abi`、`engine-jobs`、`engine-assets`、`engine-telemetry`、`engine-rhi`、`engine-rhi-vulkan`、`engine-rdg`、`engine-render-api`（**零 `engine-world`、零 `engine-vfx` 直接或传递依赖**，由 `module_boundaries.rs` 永久强制守护整个 `engine-render-core` 与全部 8 个 `render-*` 渲染子树；游戏线程 ECS 提取已完整归位至 `engine-sim::extract`，渲染线程仅消费不可变 `engine-render-api::RenderSnapshot` 与 `SnapshotExtensions`；构建依赖 `engine-gpu-abi`、`engine-shader-build`）。

[共享根页解码](../../crates/engine-render-core/src/geometry_streaming/shared_root.rs)先核对载荷范围，再按各 GPU 类型的 `size_of` 读取定宽块。数据来自字节切片，继续用 `pod_read_unaligned`，无需假设起始地址符合结构体对齐要求。固定分组的快照编码保持原位序。

---

## 1. 模块职责与系统定位

`engine-render-core` 是渲染线程的主干运行时与所有 `render-*` 特性包的去中心化宿主：

1. **去中心化特性编排框架（`RenderSystemGraph` / `RenderContext` / `RenderBlackboard` / `PipelineRegistry` / `FeatureStorage`）**：基于 80+ 个强类型 `prod::*` 令牌对高层 `RenderSystem` 做拓扑排序；`RenderBlackboard` 剥离全部特性私有硬编码字段（GTAO / Bloom / TAA History / Reflections 及全部 9 项跨特性信号 `CameraLightGrid` / `DiffuseExitance` / `SkySpecular` / `FilteredShadow` / `DiffuseSignal` / `SpecularSignal` / `LightingCacheFrame` / `DirectionalCache` / `ScreenProbeSeeds` 统一迁移为强类型 `BlackboardSlot`），并通过 `transient_image` / `require_transient_image` 暴露全部内置及插件声明（`declare_transient_image`）的瞬态图像；在 `RenderSystemGraph` 执行时自动审计特性发布的槽位是否均声明于 `SystemSpec::writes`；设备共享资源分配与即时提交经 `RenderDeviceShared::rhi: Arc<dyn RhiDevice>`（生产端 `VulkanRhiDevice`）路由；采用纯开放栈内联 16 槽零堆分配 `DemandSet`（`RenderDemand` 标记）完成跨特性资源协商，结合跨帧复用的线性竞技场 `rdg_scratch`、LPT 负载均衡并行管线编译、按特性隔离的 `TypeId` 持久资源仓以及编译后并行 Secondary Compute 录制。
2. **零拷贝列式快照消费与共享静态页解析缓存（`snapshot.rs` & `gpu_scene/sync/`）**：彻底与 `engine-world` 解耦，只读消费由 `engine-sim::ExtractionCache` 产出的不可变 `engine-render-api::RenderSnapshot` 与 `engine-assets::StaticFrame`（含三类 HLOD 页、零实体 `FastGeoPage` 与 `0.15 s` 可逆过渡表 `StaticOverlap`），并在渲染线程 `GpuWorldScene::shared_page_cache` 中按 `Arc::as_ptr` + `Weak::strong_count` + `(mesh_edits, surface_edits, assembly_edits, scene_origin)` 缓存静态 `RenderBatch::Shared(Arc<RenderColumns>)` 预解析行、传统批组与唯一资源 LRU 集合（稳态零矩阵/材质解析，两段 `extend_from_slice` 直接拷贝至跨帧复用 `sync_entities`/`sync_rows`/`sync_motion` 暂存表）。
3. **1024m 量化 LWC 与四层生命周期 `GpuSceneCache`（P3）**：`GpuSceneCache` 由 4 个按生命周期对齐的子结构组成——`shared: RenderDeviceShared`（设备级：`device`、`bindless`、`pipeline_registry`、设备共享 `features`、`deletions`、细分表、光学 LUT、`.ndag` 缓存目录）、`world: GpuWorldScene`（世界级：`RayScene`、SVT、RVT、`.ndag` 流式、网格/装配/实例/材质持久表、`SpatialHashSceneIndex` 与全部统计）、`slots: InFlightSlotPool`（`MAX_FRAMES_IN_FLIGHT` 帧缓冲环、逐槽上传版本与 `N-2` 回读反馈）、`viewport: RenderViewport`（目标、历史、重建会话与视口隔离 `features`）。在 `131,072` 容量的持久 GPU 实例表中，动态实体从 `0` 向上按 100 B `GpuInstancePatch` 脏槽增量修补，静态/FastGeo 页从 `131,072` 向下常驻分配（视野未变页跨帧 **0 字节上传**）。
4. **混合硬件光线追踪场景与全统一 `.ndag` MegaGeometry（`RayScene` / `ClasPagePool` / `DagBlasPool` / `DeformedMegaPool`）**：
   - **Per-Page NV CLAS 与蒙皮模板紧缩池（`geometry_streaming/clas_pool/`）**：在支持 `VK_NV_cluster_acceleration_structure` 的 GPU 上与 `GeometryStreamingSystem` 1:1 锁步，在页安装时通过 4 阶段纯 `AsyncCompute` 流水线（`cs_clas_prepare` 钳制 `DAG_MAX_VERTICES/TRIANGLES` 且模板置 `info.id = 0u` $\to$ `BUILD_TRIANGLE_CLUSTER (IMPLICIT, count_address)` $\to$ `cs_clas_plan_move` 基于 `WavePrefixSum` 仅压紧有效非溢出搬移项并经 `ComputeStorageReadWrite` 回写压紧计数、溢出时置 `0ull` 根除 `noMoveOverlap` 别名冲突 $\to$ `MOVE_OBJECTS`）直接以 24 B `VertexData` 步长从驻留 `.ndag` 物理页构建并紧缩硬件三角簇（`clusterID = packed_page_cluster`），存入 best-fit 复用的 `8 MiB -> 32 MiB` `ClasArenaSlab`（零 `immediate_submit` 阻塞、2 帧延迟游标回读与 `N-2` 安全退役）；对带 `PAGE_FLAG_HAS_SKIN` 的角色/风场页同步预编译紧缩 `TriangleClusterTemplate`（`root/stream_tpl_table`），页驱逐时由 `cs_clas_clear_pages` 一并清零；
   - **GPU 驱动 3 档 CLOD Cluster-BLAS 池（`ray_scene/dag_blas/`）**：所有 `.ndag` 静态网格（含小道具、体素树与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理）在 `PersistentRayPool` 中写入间接句柄 `DAG_BLAS_TAG_BIT | runtime_asset_id` 与 `row.batch = 0`（零重复顶点/属性缓冲，命中端经 `fetchRayTriangle` 三模协议在 `row.batch == 0` 时直接 `fetchPagedCluster` 并回写 `markGeomPageUsed` 驱动流式反馈，`ray_coverage` 含空指针与越界守卫、`hit_lighting` 已清理死分支与未用表参、`screen_depth_trace` 具备 `raw_z`/`allClear` 守卫）。多 LOD 资产按物空间误差构建 3 档 Cluster-BLAS（近景 `< 35 m` 误差 `0.0`、中景 `35..100 m` 误差 `max(0.012·R, 0.02)`、远景 `>= 100 m` 误差 `max(0.045·R, 0.08)`），单 LOD/单页小网格单次构建并镜像至 3 槽零冗余；资产页修订变化时在 GPU 端批处理 `cs_blas_select` $\to$ `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT)` $\to$ `cs_blas_plan_move`（`WavePrefixSum` 压紧有效搬移项 + `ComputeStorageReadWrite` 计数器回写 + 溢出清零目标 BLAS）$\to$ `MOVE_OBJECTS` 并发布至 `asset_blas_table[aid * 3 + tier]`；`cs_compact_tlas` 基于 16 m 量化相机锚点在 GPU 端按实例距相机距离自动选档（格内 100% Refit 稳定、跨格触发干净 TLAS `BUILD`），稳态帧 0 调度；
   - **统一蒙皮与风场 MegaGeometry 池（`ray_scene/deformed_mega/` + `shaders/raytracing/ray_mega_deform.slang`）**：彻底废除 62 槽 `rigid_parts` 刚体拆分、`SkinnedBatch` 与独立 `wind::Pool`。将所有蒙皮角色（含 `UAFMass` 共享骨骼切片的人群 NPC，每名角色仅占 **1 个 TLAS 实例**，`< 45 m` 走最细驻留割集、`45..140 m` 走 `RootPage` 粗切面、`>= 140 m` 退回静态 Cluster-BLAS）与近场 `< 22 m` 风场植被按 `(aid, skin_offset, skin_count, clod_tier)` 统一去重，以 5 阶段纯 GPU 流水线完成 `cs_deform_select`（有界 CAS 槽位预留防超容量越界）$\to$ `cs_deform_skin`（`DispatchIndirect` 直读 `.ndag` 页 `vertices_off`/`skin_verts_off`，执行骨骼权重归一化与零权绑定态回退并输出 32 B `DeformedVertex` 含法线与帧间位移 `prev_delta`）$\to$ 单次 `INSTANTIATE_TRIANGLE_CLUSTER` $\to$ 单次 `BUILD_CLUSTERS_BOTTOM_LEVEL` $\to$ `cs_deform_publish`（`DeformedPoseHeader`/`RayGeometry` 紧缩为精确半缓存行 **32 B**）；实例以 `DEFORM_BLAS_TAG_BIT | pose_slot` 经 `cs_compact_tlas` 解析，命中端 Mode 3 直读 `.ndag` 三角索引与 UV 并回写 `markGeomPageUsed`，零属性/索引副本；
   - **体素树最低粗三角保底切面常驻（Voxel-to-Triangle BFS Pin）**：针对 `has_voxel_bricks` 资产（如红枫），注册期不改动 `.ndag` 磁盘格式，仅沿 `MESHLET_FLAG_VOXEL_BRICKS` 簇的 `m.flags >> 16` 做 BFS 搜索定位紧贴体素层下方的最小水密三角流式页集合与 `min_voxel_error`，置入 `pinned_ray_pages`（永久豁免 LRU 驱逐、Frame 0 限流预载且 staging ring 保留 8 MiB 余量），保证相机背后或刚入视野的体素树永不出现 `blas_bda == 0` 阴影/反射缺失；
   - **空间分区 PTLAS 顶层加速结构与双级确定性回退（`PersistentRayPool::flush_to_ptlas` + `cs_ptlas_emit`）**：
     - **稳定槽号与容量**。一个光栅装配体可展开成多个光追部件。`PersistentRayPool` 为动态实例独立保留前 `65,536` 个槽，静态/HLOD 与 FastGeo 共用后续 `GPU_MAX_INSTANCES = 131,072` 个槽。三条后端路径使用相同的 24 位实例 ID。总计 `196,608` 槽对应 `12 MiB` 的 `RayInstance` 表和 `3 MiB` 的 `Binding` 表，后者另含 16 B 表头及动态运动数据。相较原池固定显存增加 `5 MiB`。
     - **流送与回收**。`sync_static_pages` 在标记活跃页时统计具备 BLAS 的行数，只暂存新增或替换页。超限会在替换常驻页、恢复风场和分配槽位之前报告实际需求。通过检查后先释放退出页，再复用碎片区间和尾部空间。风场变形覆盖原静态槽，稳定帧无需重传未变化的静态页。
     - 支持 `VK_NV_partitioned_acceleration_structure` 的设备使用单份常驻 `PtlasTopLevel` 原地更新（`src_as = dst_as`）。`rhi_thread/submit.rs` 在帧首等待 `graphics_timeline >= last_submitted_tl`。仅两条 KHR TLAS 路径按需创建额外的 `12 MiB` 压紧缓冲，较原缓冲增加 `4 MiB`。
     - **PTLAS 扩容**。全局动态分区与静态容量分别按 2 的幂增长，扩容时全量重建。多个 128 m 格可能哈希到同一分区，单个空间分区的实例上界取当前静态容量。实际加速结构和构建暂存空间大小由驱动查询确定。
     - `cs_ptlas_emit` 将静态/HLOD 实例按 128 m World Partition 格网哈希 `((uint(cz) & partition_mask) << partition_shift) | (uint(cx) & partition_mask)`（自适应 `64` / `256` 分区上限，对应小场景/大都市）写入对应空间分区，所有动态实体与蒙皮角色归入 `PTLAS_PARTITION_GLOBAL` (`0xFFFF_FFFF`)；增量帧仅发射 `dyn_count.max(prev_dyn)` + 本帧脏静态槽位（`patches` / `clear_slots`），彻底消除 16 帧周期全量 TLAS 重建尖峰，且角色/风场 BLAS 地址变动不再连累其余约 250 个静止分区重建；
     - **跨厂商与诊断双级回退**：支持类型化 `RayAccelBackend` 配置（CLI `--ray-backend khr-tlas`：NV CLAS + 共享 `PersistentRayPool` KHR TLAS `ALLOW_UPDATE` 原地 Refit；`--ray-backend khr`：全量厂商无关 `VK_KHR_acceleration_structure` BLAS + TLAS，经 `ensure_static_or_ndag` 从 `.ndag` `RootPage` 解包三角面，双端均可执行 `ReleaseAfterGpuUpload` 释放冷 CPU 几何，并支持装配体展开与 CPU 蒙皮 + 原地 Refit）。`PersistentRayPool` 为动态实例预留 `RAY_DYN_RESERVED = 65_536` 按距相机优先发射并暴露 `ray_dyn_instances` 遥测。
5. **虚拟几何（`.ndag` v13）与双虚拟纹理系统（SVT + RVT）**：驱动超前 20% 屏幕误差预取与同批次原子 `FixupChunk` 水密页安装，以及 SVT 8 步跨 Mip 时间淡入与 RVT 3 层地形图集 8 帧脏页原地旋转更新。
6. **UE6 无裂缝细分查表器（`TessellationTable`）与光学 LUT 烘焙**：生成 $560 + 120$ 套镜像对称边界吸附重网格化细分表、`128×128×64` 模拟退火时空蓝噪声（STBN）、Karis Split-Sum BRDF/Heitz LTC 表与 ISO 12232 EV100 物理曝光模型。

---

## 2. 真实源码目录结构

```text
crates/engine-render-core/
├── build.rs                     # 按源码与图集尺寸缓存烘焙 4 MiB STBN 图集 + 编译核心维护、CLAS/模板页编译 (shaders/raytracing/clas_page_build.slang)、Cluster-BLAS (shaders/raytracing/ray_blas_assemble.slang) 与统一变形 MegaGeometry (shaders/raytracing/ray_mega_deform.slang) Compute Shader
└── src/
    ├── lib.rs                   # 顶层重导出门面 (零 pub use engine_rhi_vulkan；统一暴露 RenderBuffer/RenderImage/BufferRef、engine_gpu_abi as layout 与 engine_rdg as rdg)
    ├── resources.rs             # 不透明后端无关 RenderBuffer、RenderImage 与轻量 BufferRef 句柄封装
    ├── dispatch.rs              # dispatch_groups / dispatch_64，供光照和 HUD 共用的二维派发
    ├── history.rs & signals.rs  # 时域历史、跨特性信号与天空/曝光资源
    ├── blackboard.rs            # RenderBlackboard 帧内 RDG 句柄交换板与 TypeId 扩展槽
    ├── context.rs & context/    # RenderSystem 三阶段契约、RenderRequests、不透明 SecondaryRenderEncoder (secondary.rs)、类型化缓冲辅助 (buffers.rs) 与 RenderContext
    ├── pipeline_registry.rs     # PipelineRegistry (RhiPipelineBuilder + WorkerPool LPT 并行编译 + .vkcache) 与 FeatureStorage
    ├── systems/                 # RenderSystemGraph 拓扑执行、cached_lifetimes 缓存与多视口解耦 (mod.rs, world_tick.rs, record.rs, lifetimes.rs, output.rs, parallel.rs, stats.rs)
    ├── viewport.rs              # RenderViewport 与视口隔离 FeatureStorage
    ├── reconstruction.rs & reconstruction/ # 重建会话、输入图像与提供方路由
    ├── streaming.rs             # GpuStreamStats、几何页容量与传输统计
    ├── optics_tests.rs          # 真机 Slang 光学契约和 SVT 键一致性测试
    ├── lighting_luts.rs & lighting_luts/ # STBN 8-帧分层模拟退火蓝噪声、Karis Split-Sum BRDF 与 Heitz 逆 LTC 表
    ├── tessellation/            # 560+120 规范三角形非等边欧氏嵌入重网格化与 snap_at_edges 无裂缝查表器 (mod.rs, table.rs, remesh.rs, tests.rs)
    ├── snapshot.rs & snapshot/  # GPU 侧材质编码 encode_material_gpu、ShadowView 阴影投影基、CameraPacket 与编译期 ABI 断言（重导出 engine-render-api::snapshot 数据模型）
    ├── gpu_scene.rs & gpu_scene/ # 四层 GpuSceneCache (init.rs, upload.rs, device_ops.rs, targets.rs, targets/descriptors.rs, frame_buffers.rs, frame_buffers/alloc.rs, sync/{mod,batches,static_blocks,finalize}.rs, transient_pools/{mod,images,buffers}.rs)、双端 131,072 持久实例池 (instances/tests.rs)、增量空间哈希 (spatial_culling/tests.rs)、帧缓冲与瞬态堆池
    ├── ray_scene.rs & ray_scene/ # 共享 PersistentRayPool (persistent/{mod,buffers,static_sync,gpu_ops,ptlas,tests}.rs, PTLAS 128 m 空间分区 cs_ptlas_emit + KHR TLAS cs_compact_tlas 压紧)、共享装配展开 (assembly.rs)、mega_frame/{mod,collect,submit}.rs 单帧 MegaGeometry 编排、dag_blas/{mod,slab,prepare,record}.rs (3 档 CLOD Cluster-BLAS)、deformed_mega/{mod,buffers,record}.rs (统一蒙皮/风场 MegaGeometry) 与 KHR 静态/动态 BLAS 池 (khr_blas/{mod,frame,draws,dynamic,tests}.rs)
    ├── geometry_streaming.rs & geometry_streaming/ # .ndag v13 固定偏移共享 64 KiB RootPage 子分配 (shared_root.rs)、Per-Page NV CLAS 与蒙皮模板紧缩池 (clas_pool/{mod,arena,record,compact}.rs)、资产注册与体素树粗三角保底切面 (assets.rs, assets/{types,voxel_fallback}.rs)、投射误差前瞻预取 (hints.rs)、异步解码与原子 FixupChunk 水密割集更新
    └── virtual_texture.rs & virtual_texture/ # SVT 8 步时间渐进页表编码 (registry.rs, upload.rs) + RVT 3 层地形虚拟纹理 8 帧脏页旋转与图章管理 (rvt_gpu.rs, rvt_gpu/resources.rs)
```

---

## 3. 核心 GPU ABI 与架构契约

### 静态网格首次使用与传输

`InstanceSync` 先处理实体批次。静态页首次遇到未驻留的网格时，按活动页、预热页、FastGeo 页的顺序收集缺少的网格，键为资产编号、是否启用 DAG 和是否允许体素。只有多个新键时才分批交给 `WorkerPool`。每批至多占用一个工作池并行宽度。工作线程从同一次资产发布取得网格与恢复记录，计算背面剔除资格、读取或烘焙归档。只有渲染线程能按原顺序分配 GPU 槽、根页和地址。磁盘文件继续通过同目录临时文件一次发布。没有新网格时不提交这些工作。

`GeometryStreamingSystem::queue_asset` 预留 BVH、分组和描述符缓冲，保留已解码的向量到 `GeometryStreaming`。`install_ready_pages` 从预算中先扣除待上传元数据和环形缓冲保留空间，按剩余量安装页。`PageWrites::merge_initial_links` 把新资产本帧生成的驻留链接直接合入初始组表，只有上一帧已发布的表才发独立链接补丁。`stage_page_batch` 提交互不重叠的目的范围，零页预算也会发三张必需表。若发生环尾回绕而空间不足，`StagingRingBuffer::stage_required` 使用按提交时间线退役的独立上传缓冲。

共享根页的第一份上传携带完整页头。该网格在上传前退役，其他成员仍在使用同一页时，保留原切片顺序并清空任务的 `owner`。脱离所有者的任务只写数据，不能发布组链接、资产修订与 CLAS，也不会增加新网格的根页驻留计数。最后一个成员离开时清除整页任务。

`ViewHistory` 单独跟踪原生 TAA 的半影调色启用状态。由关闭变为开启或反向切换时，仅重置显示历史，阴影、直接光、间接光和反射仍可复用。连续的季节颜色变化保留累积。

新增网格不会使其他有效槽位失效。替换或回收槽位前会更新 `mesh_edits`。只有共享页的全部源行都得到有效结果时才缓存解析行。缺少网格或组合资产时，本帧仍显示可用部分，下次同步重试缺失行。


- `config`、`exposure`、`products` 和 `paging` 从 [engine-render-api](engine-render-api.md) 重导出。逻辑产品、缓冲键和渲染参数定义集中在该包。
- [dispatch.rs](../../crates/engine-render-core/src/dispatch.rs) 对工作组总数 `n` 生成 `[min(n, 65535), max(1, ceil(n / 65535)), 1]`。`dispatch_64` 先按 64 项折算一组。光照和 HUD 着色器与 [dispatch_queue.slang](../../shaders/sampling/dispatch_queue.slang) 共享行宽，最后一行由消费者按真实数量裁剪。
- **25 个核心跨 Rust $\leftrightarrow$ Slang 单源编译期校验结构体**。`snapshot.rs` 编译对应断言。另外 4 个 VFX 结构和 2 个 HUD 结构分别由 `render-effects` 与 `render-post` 校验，详见 [数据结构与 ABI](../data-structures-and-abi.md)。
  - `GpuCamera` (**864 B**, 外包 `CameraPacket` **1056 B**，尾挂 `root_addresses: [u64; 16]` 与 `stream_addresses: [u64; 8]` 分 Bank 指针表)、`GpuDrawInstance` (**96 B**)、`GpuInstancePatch` (**100 B**, 零填充)、`GpuMaterial` (**240 B**)、`GpuMeshTableEntry` (**40 B**)、`GpuPrevModel` (**48 B**)、`GpuLight` (**64 B**, 64B 缓存行对齐)、`GpuAssemblyPart` (**64 B**, 精确单 64B 缓存行)、`GpuVisFrameDesc` (**200 B**, 25 个根 BDA 指针)、`GpuVsmFrame` (**176 B**)、`GpuAtmosphereParams` (**80 B**，随 **96 B** `AtmosphereFrame` 上传)、`GpuStylizedParams` (**112 B**)、`GpuRvtStamp` (**64 B**)、`GpuRvtVolume` (**96 B**) / `GpuRvtVolumeTable` (**400 B**)。
  - 间接调度核心表 `cluster_args` (**1296 B** = `324 × u32`)、遥测回读包 `GpuFeedbackPacket` (**568 B** = `142 × u32`)、流式开放寻址原子请求哈希表 `FEEDBACK_BYTES` (**32,776 B** = `1 + 4096` 个 8B 桶)。
  - **按需显存与瞬态队列架构（P1-1 / Wave F2）**：13 条可见性中间队列与 9 条 VSM 阴影队列通过 `buf::*` 类型键由 `TransientBufferPool` 帧内别名装箱；`TransientTargetPool` / `TransientBufferPool` 内置 `mem_req_cache` 避免稳态重排反复创建临时 `VkImage`/`VkBuffer`，并在堆数收缩时经 `DeferredDeletionQueue` 退役空闲物理堆；`.ndag` 流式页池改为 `8 × 32 MiB` 按需增长 Bank（启动 0 分配）；`brick_vis/soft_pass1/2_buf` 启动挂载 64 B 共享哑缓冲，仅当场景存在体素资产（`has_voxel_bricks()`）时惰性分配；`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 起按 $2\times$ 动态扩容；`FrameRenderTargets::compute_buffers` 升级为 `CachedComputeBuffer`，支持尺寸/用途变化自动重分配与 32 帧未访问 LRU 自动 GC。
- **跨帧重排**。编译后 `observe_transient_pools` 只合并当前配置观测到的生存区间并标记待重排。输出图像保留外部使用标志。上次未装箱或尺寸变化的瞬态缓冲先独立分配。下一帧 `ensure_transient_targets` 在绑定前才重排，避免当前命令录制、并行分段或读回仍使用的描述符提前退役。图拓扑、输入或显示尺寸、异步模式、体素和细分需求等进入 `transient_config_hash`。配置键变化时丢弃旧的细化区间。
- **诊断开销**。仅 `capture_graph` 或 `capture_timeline` 开启时，[record.rs](../../crates/engine-render-core/src/systems/record.rs) 才复制图像及缓冲的瞬态甘特条。物理字节、节省字节和缓存命中统计始终保留。启用同步回读和 `capture_visibility` 时才分配可见性回读缓冲。
- **页池容量与驻留**。`GpuStreamStats::geom_pool_bytes()` 使用已分配根页容量 × 64 KiB 加流送页容量 × 128 KiB，分别以每组 512 和 256 页增长。`geom_resident_vram_bytes` 只统计驻留数据。`DagBlasPool` 在首次光追请求前保持空表，流送卸载只处理已分配的代次与槽。
- **Layer 2 → Layer 3 严格零 Vulkan 泄漏边界**：`engine-render-core/src/lib.rs` 零重导出 `engine_rhi_vulkan` 类型，`resources.rs`（`RenderBuffer`/`RenderImage` 基于 `Box<dyn RhiBuffer>`/`Box<dyn RhiImage>`）、`signals.rs`（`SkyState`/`ExposureState`）、`blackboard.rs` 与 `reconstruction.rs` 均实现 **100% 零 `engine_rhi_vulkan` 导入**；`PipelineRegistry::compile_graphics_batch` 通过 `&mut dyn engine_rhi::RhiPipelineBuilder` 编译，`SecondaryRenderEncoder<'a>` 对外隐藏 `SecondaryRecorder`，并由 `module_boundaries.rs` 源码扫描永久锁定。
- [视口历史](../../crates/engine-render-core/src/history.rs)按实际可用的表面查询和反射模式设置 `CAMERA_FLAG_REFLECTION_SSR`。在有硬件查询的混合模式下，`Auto` 与 `Hardware` 互切会使反射和显示历史失效，阴影、直接光与 GI 可继续复用。纯屏幕反射走独立入口，不使用此位。

- `SkyState::bind_frame` 在当前图登记天空贴图和球谐缓冲，先注册缓冲再命名为 `sky_sh_buf`。`SkyResources` 向光照、反射和透射共享 `sky_sh_id: RdgBufferId` 与 `sky_sh_bda: u64`，二者对应同一分配。帧内复用黑板项，跨帧重新登记。
- **冷静态网格的回收与回访**。传统和 DAG 两条上传路径通过 `publish_mesh` 统一更新 GPU 槽位及索引信息。已登记、启用 `MeshCpuRetention::ReleaseAfterGpuUpload` 且有磁盘 `.ndag` 的非体素静态 DAG 网格通过弱引用排队。`Step::RayScene` 结束时仅检查待释放项，启用光追时等待静态 BLAS 可用。保留 CPU 数据的情形包括传统绘制、只驻留内存的 DAG、体素、蒙皮和 RVT 基础网格。GPU 槽回收后再次请求几何时，`MeshSource::resolve` 用压缩前登记的 `dag_hash`、`cached_triangles` 重载元数据及根页。归档损坏或缺失会显式报错。

光栅与光追缓存的生命周期分别处理。保留 `RETAIN_BASE_BUFFERS` 的 DAG 网格还拥有供 RVT 等通道使用的顶点、索引和可选蒙皮缓冲。注销网格和退役这些缓冲各自执行，GPU 缓冲等最后一次提交完成再释放。纯分页网格只回收其分页资源。光追按 `AssetId` 选择 DAG 映射。首次绑定、替换和退役旧映射时同步清理旧的 BLAS 绑定并重新解析静态实例，即使静态页的内容没有变化也要更新顶层结构。保留同一网格的其他 DAG 变体时可转到该变体，否则按传统路径建立加速结构。
- `SkyLutDirtyKey` 的 CPU 比较键包括地面高度、地平线雾和夜光 RGB 的 5 个浮点位模式，晴天调整大气参数时也会刷新天空 LUT。GPU 布局保持不变。
- **静态光追页替换**。`PersistentRayPool` 仅对未失效且共享同一 `Arc<StaticPage>` 的页复用旧绑定。同 ID 换页或强制失效时，新 BLAS 就绪后才标记为本帧驻留。缺失的旧绑定随离场页一并清除，风场覆盖恢复复用同一份 `RayPatch` 格式，清除与写回由槽位去重规则协调。
- **风场光追**。[mega_frame/collect.rs](../../crates/engine-render-core/src/ray_scene/mega_frame/collect.rs) 会先登记网格和表面，再为 `RayWind::Near` 下距离小于 22 m 且骨骼切片有效的非传统风场几何申请变形。超出距离或显式选择传统几何的实例仍走常规 BLAS 提交，保留反射和投影资格。标准 KHR 的风场植被使用原始三角形。投影资格与是否出现在反射中分别判断。
- **共享风场姿态的作用范围**。[`PersistentRayPool::collect_static_wind`](../../crates/engine-render-core/src/ray_scene/persistent/static_sync.rs) 同时扫描 `StaticPage` 与 `FastGeo` 页。跳过 `Traditional` 和无风动的页后，以页包围球筛选，再逐行检查实例位置。动态和静态实例共用 `WindRequests::observe` 的平方距离判定，距离恰好 22 m 的实例也保留静态 BLAS。共享网格和风动相位只允许复用一次姿态求解，不能把变形传给范围外的同相位实例。下一帧先恢复上帧覆盖的槽，再对仍满足条件的行应用新姿态，驱逐时的清除仍按槽位去重。见 [持久池回归测试](../../crates/engine-render-core/src/ray_scene/persistent/tests.rs)。
- **`RenderSystem` 去中心化三阶段生命周期**：
  1. `request_resources(&self, &mut RenderRequests)`：在 TLAS 与共享服务准备前直接写入栈内联 16 槽 `DemandSet` 声明跨特性需求（零特性间直接导入、零帧内 `HashSet` 堆分配）；
  2. `is_enabled(&self, &RenderContext) -> bool`：通过 `env.has_demand::<demand::*>()` 判定当帧是否激活；
  3. `record(&self, &RenderContext, &mut GpuSystemGraph, &mut RenderBlackboard)`：向跨帧复用的线性竞技场 `engine-rdg` 发射 GPU Pass。

### 3.1 光追加速结构的生命周期

渲染线程按提交序号轮转帧槽并等待该槽上次提交的 GPU 时间线完成。`systems/world_tick.rs` 将同一槽号写入 `RayInput.frame_slot`，使 KHR 与 MegaGeometry 两条路径复用的构建资源、持久实例补丁、CLAS 与 BLAS 上传和游标回读缓冲都与相机、蒙皮数据对应。跳过模拟帧或在多个视口重复提交同一快照时，快照帧号与提交序号可不同。`last_tlas_slot` 仅记录上一次实际构建的顶层结构，供后续重拟合读取。

`GpuSceneCache` 创建时将 `RenderOptions::ray_backend` 交给 [GeometryStreamingSystem::with_ray_backend](../../crates/engine-render-core/src/geometry_streaming.rs)。`geom_streaming.clas_tracking_enabled` 由设备是否支持簇加速和配置是否允许 CLAS 共同决定。页事件跟踪、非体素根页的 KHR 三角形预解包以及 [RayScene::prepare](../../crates/engine-render-core/src/ray_scene.rs) 依据同一判定选择路径。进入 CLAS 路径后，若设备支持分区加速且未指定 `KhrTlas`，顶层使用 PTLAS。

[CameraPacket::geometry_table_addresses](../../crates/engine-render-core/src/snapshot.rs) 统一计算根页和流送页的地址表位置。两表位于同一个相机包内，偏移分别为 864 B 和 992 B。构造 `GpuCamera` 时填入这两个地址。`RayInput` 通过 `camera_packet: BufferRef` 一并传递缓冲句柄和基地址，仅在 MegaGeometry 路径绑定 [RayPageTables](../../crates/engine-render-core/src/ray_scene.rs)。

[DagBlasSelectClusters](../../crates/engine-render-core/src/ray_scene/dag_blas/record.rs) 和 [DeformSelectClusters](../../crates/engine-render-core/src/ray_scene/deformed_mega/record.rs) 各自调用 `RayPageTables::read` 取得两个地址，并为 `camera_buf` 登记一项 `ComputeStorageRead`。地址表指向的物理页缓冲及 CLAS 或模板表仍各自声明。两个着色器的推送布局保持不变。[布局测试](../../crates/engine-render-core/src/ray_scene/tests.rs)将实际数组位置与选择器收到的地址对照，同时验证对应的 RDG 资源编号。

[CLAS 页构建](../../crates/engine-render-core/src/geometry_streaming/clas_pool/record.rs)、静态和变形 Cluster-BLAS 构建通过 [RDG](engine-rdg.md) 为间接命令和计数声明 `AccelerationIndirectInput`。隐式构建的地址表、尺寸和目标存储声明 `AccelerationOutput`，复用的构建临时区声明 `AccelerationScratch`。显式搬移读取目标地址表并写入目标存储。[PTLAS 提交](../../crates/engine-render-core/src/ray_scene/mega_frame/submit.rs) 的 24 B 命令和偏移 24 B 的计数共用一个间接输入缓冲。实例记录、网格及已有结构仍是 `AccelerationInput`。

[RenderSystemGraph::tick_world_scene](../../crates/engine-render-core/src/systems/world_tick.rs) 在同步与上传前比对本帧配置和场景绑定。更换后端必须重建 GPU 场景，以免沿用旧根页表示和 BLAS 地址。若请求被拒绝，恢复原配置后仍可继续使用原场景。

**标准 KHR 路径的蒙皮与资源复用**

[ordered_draws](../../crates/engine-render-core/src/ray_scene/khr_blas/draws.rs) 先为所有本帧绘制保留可复用的姿态，再按角色优先、距离从近到远的顺序提交。[PosePool](../../crates/engine-render-core/src/ray_scene/khr_blas/dynamic.rs) 按 `AssetId` 和几何不透明标志分组，逐字节比对当前骨骼矩阵切片。共享切片、位于不同偏移的相同姿态和跨帧保持的姿态都能复用同一份 BLAS。相同偏移中的内容发生变化时会重新蒙皮。每个实体仍独立写入模型变换、前帧模型变换、材质、颜色和投影标志。此路径的运动数据描述实体变换，骨骼变形使用当前姿态。

每份动态网格只上传一份三角形索引和顶点属性（每顶点 12 B 法线与 UV）。每个姿态独立持有顶点位置、加速结构和 32 B `Header`。表头的 `indices` 和 `topology` 指向共享缓冲，`positions` 指向该姿态的位置缓冲。网格热更新时，`retire_meshes` 将旧资产的静态条目和整组动态资源交给时间线延迟删除队列。

同一网格的不透明与非不透明几何分别按需创建 `KhrBlasTemplate`。每个模板查询一次构建尺寸，并在本组各姿态间共享一块对齐的 GPU 构建暂存区。每条命令只构建或更新一个 BLAS，Vulkan 录制器在命令之间插入加速结构构建读写屏障，帧间通过图形时间线排序。若改为同一条命令并发构建多个 BLAS，需要为并发项分配互不重叠的暂存区。模板仅在本帧实际发出构建或更新时登记一次暂存区。

调度器重新交还帧槽后，姿态池才将该槽此前提交及更早的提交视为完成。新姿态优先使用已完成且当前帧不再需要的同组条目，原位更新其顶点并提交 `UPDATE`。如无可用条目则创建新 BLAS。处理完当前帧后，每组额外保留的空闲条目不超过仍在使用或在途条目数的 `1/16`，无活跃条目时释放整组。关闭光追、跳过模拟帧或重复提交同一快照都不会凭快照编号推断 GPU 进度。

`KhrBlasPool::declare` 逐帧登记由主机写入的顶点、索引和表面数据。共享的动态索引和属性按网格登记一次。着色 Pass 共享这份资源生命周期审计，RDG 继续追踪光追加速结构以及由 GPU 写入的绑定表、几何页和变形数据。

---

## 4. 核心算法与数学公式

### 4.1 1024m 量化大世界浮动原点（Quantized LWC）
所有世界实体与块原点以 `DVec3`（`f64`）维护；仅当相机偏离当前渲染场景原点任一轴超过 $1024\text{ m}$ 时才重锚定至 $1024\text{ m}$ 整数网格 $\mathbf{O}_{\text{scene}} = \lfloor \mathbf{P}_{\text{cam}} / 1024.0 \rfloor \times 1024.0$。在 $1024\text{ m}$ 漫游邻域内，持久 `GPUScene` 与 `PersistentRayPool` 中的数万静态实例**零重算、零重传**；相机局部空间永远以 `(0, 0, 0)` 为原点，仅向着色器传递 $\Delta\mathbf{O} = \operatorname{vec3}(\mathbf{P}_{\text{cam}} - \mathbf{O}_{\text{scene}}) \in [-1024, 1024]^3\text{ m}$（`f32` 定位精度优于 $0.06\text{ mm}$）。

### 4.2 `.ndag` 前瞻预取、原子水密割集安装与 `QualityScale` 迟滞
- `ViewHints` 自底向上沿 `page_dependencies` 传播子页最大投射像素误差，以超前 GPU 裁剪阈值（`0.375 px`）20% 的门限 $E_{\text{prefetch}} = 0.375 / 1.2 = 0.3125\text{ px}$ 提前触发异步 I/O。
- **增量空间哈希视锥 + 360° 近景（`< 40 m`）预取**：`sync_instances` 在 `blocks::sync` 产出 `dirty_patches` 后，按 $O(\text{脏槽数})$ 增量维护 `world.spatial_culling`（包围球 $w \ge 0$ 时 `upsert`，墓碑 $w < 0$ 时 `remove`；仅在原点重锚/全量同步时清空）。每 32 帧或相机跳切时，在单次 `cull_multi_view` 调用中同时裁剪主视锥（`view 0`，全权重 `1.0`）与相机周围 `40 m` 360° 立方包围盒（`view 1`，权重 `0.35`），对可见与近景背向槽位经 `mesh_dag_handles[mesh_idx]` 发出 `hint_view(dag, f \cdot w \cdot s / \max(d - r, 0.25))`，确保转身 180° 时近场阴影与反射细节平滑就绪；常驻静态 HLOD 页只在首次驻留时提示，不再每 32 帧扫描全部 1.5 万页。
- **小网格固定偏移共享 64 KiB `RootPage` 子分配器（`geometry_streaming/shared_root.rs`）**：单 Root、无流式页、无体素的小网格（无蒙皮 `<= 32` 簇 / `<= 832` 顶点 / `<= 2,168` 三角；蒙皮 `<= 32` 簇 / `<= 600` 顶点 / `<= 2,168` 三角）按零竞态固定偏移区段（无蒙皮 `128` 簇 / `1,664` 顶点 / `4,336` 三角 = 精确 `65,536 B`；蒙皮 `96` 簇 / `1,200` 顶点 / `4,400` 三角 / `832` 骨骼影响 = 精确 `65,536 B`）追加合装进同一 64 KiB 物理 Root 页，仅写入严格互不相交的尾部字节切片与偏移 0 处单调递增 `hdr.cluster_count`，使所有小道具与 HLOD 代理统一迁入 Cluster DAG 而不浪费 64 KiB 槽位，且与 `MAX_FRAMES_IN_FLIGHT = 2` 零数据竞争。
- `PageWrites::update_cut` 在同一帧同一 Staging 批次内原子执行：**物理页几何 DMA 写入 + `GpuPagedClusterGroup.resident_page_cluster` 更新 + 父集群 `MESHLET_FLAG_STREAMING_LEAF` 位翻转**。
- 当流式池压力超载时按四分之一倍频程平滑提升误差容忍倍率 $\text{quality\_scale} = 2^{\text{step}/4} \in [1.0, 8.0]$，仅在连续 30 帧压力 $< 0.70$ 后才降档防止呼吸抖动。

### 4.3 SVT 8 步时间渐进页表与 RVT 8 帧脏页原地旋转
- **SVT 32-bit 页表项**：
  $$\text{Entry} = (\text{tx}\ \&\ \text{0xFF}) \mid ((\text{ty}\ \&\ \text{0xFF}) \ll 8) \mid ((\text{mip}\ \&\ \text{0xF}) \ll 16) \mid (1 \ll 20) \mid (\text{from\_mip} \ll 21) \mid (\text{fade\_left} \ll 25)$$
  新精细页装入时置 `fade_left = 7` 并在 8 帧内与祖先粗页做三线性时间淡入，根除纹理流式跳变。
- **RVT 页面与图集**。完整的地表和高度卷包含两张 `RGBA8_UNORM` 图集，分别存储 sRGB 反照率与地表响应遮罩、八面体法线 XY 与粗糙度和金属度。第三张 `RGBA16F` 存储世界高度、位移、空腔遮蔽与有效位。`RvtScratchTargets` 维护 `8×4` 网格临时烘焙图集（`1088×544`，容纳单批最多 32 个 `136×136` 脏页）与 `finalize_jobs_buf`，供 `render-material` 在单次图形 Pass + 单次计算 Pass 内批量完成全部脏页光栅与图章合成。局部印记使页面失效时，最近 8 帧内使用过的页保持映射直到原地重烘。遮罩编码见 [render-material](render-material.md)。
- **着色器特化能力标志**：`RayScene` 分别追踪 `fixed_opaque_surfaces()`（无镂空且无解释材质）、`opaque_geometry()`（TLAS 全不透明无镂空，供纯追踪/阴影光线启用 `RAY_FLAG_FORCE_OPAQUE`）、`has_interpreted_cutout()`（仅当存在含 `visibility_offset != 0` 的 SSA 程序镂空材质时为真）与 `has_interpreted_materials()`，`GpuSceneCache` 同步暴露 `has_interpreted_cutout()` 与 `has_tessellation()`，供光追、阴影、反射与透射管线在场景未启用材质 VM 或透明镂空时选择零栈溢出特化变体。
- **逐槽地表参数**。每个帧槽按 `size_of::<GpuWorldSurfaceParams>()` 分配 168 B。`gpu_scene/view.rs` 将本帧地表参数、SVT 驻留偏移与渲染步长写入对应槽的映射缓冲，沿用 `world_surface_bda`。支持实时覆层的 Toon 调色板材质在采样时依次调色和覆雪，权重变化不占用页面烘焙预算，也不修改材质注册表版本。

### 4.4 `TessellationTable` 非等边欧氏嵌入与无裂缝对称边吸附（`tessellation/remesh.rs`）
- 对规范有序细分三元组 $1 \le t_z \le t_y \le t_x \le 14$（常规 **560** 种 + Immediate `<= 8` **120** 种），将其嵌入边长等于 $(t_x, t_y, t_z)$ 的二维度量三角形：
  $$\cos\theta = \operatorname{clamp}\!\left(\frac{t_x^2 + t_z^2 - t_y^2}{2 t_x t_z},\ -0.92,\ 0.92\right)$$
  经 32 轮 Delaunay 预翻转与 48 轮短边坍缩/边翻转/长边分裂/Gauss-Seidel 一环重心松弛生成高质量近似等边微网格。
- **100% 镜像对称边界吸附（`snap_at_edges`）**：在 15-bit 满量程 $B = 32768$ 下，对任意边界边 $b_{e_0} + b_{e_1} = 32768$ **永远选取较小分量下标** $i_{\min} = \arg\min(b_{e_0}, b_{e_1})$ 执行整数舍入，另一分量取 $32768 - b'_{i_{\min}}$。由于 $\min(b, 32768 - b)$ 对边的正反遍历方向完全不变，共享边的相邻补丁独立算出的边界重心坐标逐比特严格一致，从数学上根除 T-Junction 裂缝。

---

## 5. 相关文档

- HUD 叠加与显示输出：[render-post.md](render-post.md)
- RDG 图编译器：[engine-rdg.md](engine-rdg.md)
- GPU 可见性与 Nanite 曲面细分执行端：[render-geometry.md](render-geometry.md)
- 材质分箱与 RVT 俯视烘焙执行端：[render-material.md](render-material.md)
