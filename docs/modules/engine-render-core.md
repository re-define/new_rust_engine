# `engine-render-core` — 去中心化渲染框架、持久 GPUScene、RayScene 与流式虚拟资源

- **所属层级**：Layer 2 — 渲染硬件接口与图编译层（Render-Thread Framework, Persistent GPUScene, Hybrid RayScene, NDAG & SVT/RVT Runtime）
- **Crate 路径**：`crates/engine-render-core`
- **工作区依赖**：`engine-core`、`engine-gpu-abi`、`engine-jobs`、`engine-assets`、`engine-telemetry`、`engine-rhi`、`engine-rhi-vulkan`、`engine-rdg`、`engine-render-api`（**零 `engine-world`、零 `engine-vfx` 直接或传递依赖**，由 `module_boundaries.rs` 永久强制守护整个 `engine-render-core` 与全部 8 个 `render-*` 渲染子树；游戏线程 ECS 提取已完整归位至 `engine-sim::extract`，渲染线程仅消费不可变 `engine-render-api::RenderSnapshot` 与 `SnapshotExtensions`；构建依赖 `engine-gpu-abi`、`engine-shader-build`）。

---

## 1. 模块职责与系统定位

`engine-render-core` 是渲染线程的主干运行时与所有 `render-*` 特性包的去中心化宿主：

1. **去中心化特性编排框架（`RenderSystemGraph` / `RenderContext` / `RenderBlackboard` / `PipelineRegistry` / `FeatureStorage`）**：基于 80+ 个强类型 `prod::*` 令牌对高层 `RenderSystem` 做拓扑排序；`RenderBlackboard` 剥离全部特性私有硬编码字段（GTAO / Bloom / TAA History / Reflections 及全部 9 项跨特性信号 `CameraLightGrid` / `DiffuseExitance` / `SkySpecular` / `FilteredShadow` / `DiffuseSignal` / `SpecularSignal` / `LightingCacheFrame` / `DirectionalCache` / `ScreenProbeSeeds` 统一迁移为强类型 `BlackboardSlot`），并通过 `transient_image` / `require_transient_image` 暴露全部内置及插件声明（`declare_transient_image`）的瞬态图像；在 `RenderSystemGraph` 执行时自动审计特性发布的槽位是否均声明于 `SystemSpec::writes`；设备共享资源分配与即时提交经 `RenderDeviceShared::rhi: Arc<dyn RhiDevice>`（生产端 `VulkanRhiDevice`）路由；采用纯开放栈内联 16 槽零堆分配 `DemandSet`（`RenderDemand` 标记）完成跨特性资源协商，结合跨帧复用的线性竞技场 `rdg_scratch`、LPT 负载均衡并行管线编译、按特性隔离的 `TypeId` 持久资源仓以及编译后并行 Secondary Compute 录制。
2. **零拷贝列式快照消费与共享静态页解析缓存（`snapshot.rs` & `gpu_scene/sync.rs`）**：彻底与 `engine-world` 解耦，只读消费由 `engine-sim::ExtractionCache` 产出的不可变 `engine-render-api::RenderSnapshot` 与 `engine-assets::StaticFrame`（含三类 HLOD 页、零实体 `FastGeoPage` 与 `0.15 s` 可逆过渡表 `StaticOverlap`），并在渲染线程 `GpuWorldScene::shared_page_cache` 中按 `Arc::as_ptr` + `Weak::strong_count` + `(mesh_edits, surface_edits, assembly_edits, scene_origin)` 缓存静态 `RenderBatch::Shared(Arc<RenderColumns>)` 预解析行、传统批组与唯一资源 LRU 集合（稳态零矩阵/材质解析，两段 `extend_from_slice` 直接拷贝至跨帧复用 `sync_entities`/`sync_rows`/`sync_motion` 暂存表）。
3. **1024m 量化 LWC 与四层生命周期 `GpuSceneCache`（P3）**：`GpuSceneCache` 由 4 个按生命周期对齐的子结构组成——`shared: RenderDeviceShared`（设备级：`device`、`bindless`、`pipeline_registry`、设备共享 `features`、`deletions`、细分表、光学 LUT、`.ndag` 缓存目录）、`world: GpuWorldScene`（世界级：`RayScene`、SVT、RVT、`.ndag` 流式、网格/装配/实例/材质持久表、`SpatialHashSceneIndex` 与全部统计）、`slots: InFlightSlotPool`（`MAX_FRAMES_IN_FLIGHT` 帧缓冲环、逐槽上传版本与 `N-2` 回读反馈）、`viewport: RenderViewport`（目标、历史、重建会话与视口隔离 `features`）。在 `131,072` 容量的持久 GPU 实例表中，动态实体从 `0` 向上按 100 B `GpuInstancePatch` 脏槽增量修补，静态/FastGeo 页从 `131,072` 向下常驻分配（视野未变页跨帧 **0 字节上传**）。
4. **混合硬件光线追踪场景与全统一 `.ndag` MegaGeometry（`RayScene` / `ClasPagePool` / `DagBlasPool` / `DeformedMegaPool`）**：
   - **Per-Page NV CLAS 与蒙皮模板紧缩池（`geometry_streaming/clas_pool.rs`）**：在支持 `VK_NV_cluster_acceleration_structure` 的 GPU 上与 `GeometryStreamingSystem` 1:1 锁步，在页安装时通过 4 阶段纯 `AsyncCompute` 流水线（`cs_clas_prepare` 钳制 `DAG_MAX_VERTICES/TRIANGLES` 且模板置 `info.id = 0u` $\to$ `BUILD_TRIANGLE_CLUSTER (IMPLICIT, count_address)` $\to$ `cs_clas_plan_move` 基于 `WavePrefixSum` 仅压紧有效非溢出搬移项并经 `ComputeStorageReadWrite` 回写压紧计数、溢出时置 `0ull` 根除 `noMoveOverlap` 别名冲突 $\to$ `MOVE_OBJECTS`）直接以 24 B `VertexData` 步长从驻留 `.ndag` 物理页构建并紧缩硬件三角簇（`clusterID = packed_page_cluster`），存入 best-fit 复用的 `8 MiB -> 32 MiB` `ClasArenaSlab`（零 `immediate_submit` 阻塞、2 帧延迟游标回读与 `N-2` 安全退役）；对带 `PAGE_FLAG_HAS_SKIN` 的角色/风场页同步预编译紧缩 `TriangleClusterTemplate`（`root/stream_tpl_table`），页驱逐时由 `cs_clas_clear_pages` 一并清零；
   - **GPU 驱动 3 档 CLOD Cluster-BLAS 池（`ray_scene/dag_blas.rs`）**：所有 `.ndag` 静态网格（含小道具、体素树与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理）在 `PersistentRayPool` 中写入间接句柄 `DAG_BLAS_TAG_BIT | runtime_asset_id` 与 `row.batch = 0`（零重复顶点/属性缓冲，命中端经 `fetchRayTriangle` 三模协议在 `row.batch == 0` 时直接 `fetchPagedCluster` 并回写 `markGeomPageUsed` 驱动流式反馈，`ray_coverage` 含空指针与越界守卫、`hit_lighting` 已清理死分支与未用表参、`screen_depth_trace` 具备 `raw_z`/`allClear` 守卫）。多 LOD 资产按物空间误差构建 3 档 Cluster-BLAS（近景 `< 35 m` 误差 `0.0`、中景 `35..100 m` 误差 `max(0.012·R, 0.02)`、远景 `>= 100 m` 误差 `max(0.045·R, 0.08)`），单 LOD/单页小网格单次构建并镜像至 3 槽零冗余；资产页修订变化时在 GPU 端批处理 `cs_blas_select` $\to$ `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT)` $\to$ `cs_blas_plan_move`（`WavePrefixSum` 压紧有效搬移项 + `ComputeStorageReadWrite` 计数器回写 + 溢出清零目标 BLAS）$\to$ `MOVE_OBJECTS` 并发布至 `asset_blas_table[aid * 3 + tier]`；`cs_compact_tlas` 基于 16 m 量化相机锚点在 GPU 端按实例距相机距离自动选档（格内 100% Refit 稳定、跨格触发干净 TLAS `BUILD`），稳态帧 0 调度；
   - **统一蒙皮与风场 MegaGeometry 池（`ray_scene/deformed_mega.rs` + `shaders/raytracing/ray_mega_deform.slang`）**：彻底废除 62 槽 `rigid_parts` 刚体拆分、`SkinnedBatch` 与独立 `wind::Pool`。将所有蒙皮角色（含 `UAFMass` 共享骨骼切片的人群 NPC，每名角色仅占 **1 个 TLAS 实例**，`< 45 m` 走最细驻留割集、`45..140 m` 走 `RootPage` 粗切面、`>= 140 m` 退回静态 Cluster-BLAS）与近场 `< 22 m` 风场植被按 `(aid, skin_offset, skin_count, clod_tier)` 统一去重，以 5 阶段纯 GPU 流水线完成 `cs_deform_select`（有界 CAS 槽位预留防超容量越界）$\to$ `cs_deform_skin`（`DispatchIndirect` 直读 `.ndag` 页 `vertices_off`/`skin_verts_off`，执行骨骼权重归一化与零权绑定态回退并输出 32 B `DeformedVertex` 含法线与帧间位移 `prev_delta`）$\to$ 单次 `INSTANTIATE_TRIANGLE_CLUSTER` $\to$ 单次 `BUILD_CLUSTERS_BOTTOM_LEVEL` $\to$ `cs_deform_publish`（`DeformedPoseHeader`/`RayGeometry` 紧缩为精确半缓存行 **32 B**）；实例以 `DEFORM_BLAS_TAG_BIT | pose_slot` 经 `cs_compact_tlas` 解析，命中端 Mode 3 直读 `.ndag` 三角索引与 UV 并回写 `markGeomPageUsed`，零属性/索引副本；
   - **体素树最低粗三角保底切面常驻（Voxel-to-Triangle BFS Pin）**：针对 `has_voxel_bricks` 资产（如红枫），注册期不改动 `.ndag` 磁盘格式，仅沿 `MESHLET_FLAG_VOXEL_BRICKS` 簇的 `m.flags >> 16` 做 BFS 搜索定位紧贴体素层下方的最小水密三角流式页集合与 `min_voxel_error`，置入 `pinned_ray_pages`（永久豁免 LRU 驱逐、Frame 0 限流预载且 staging ring 保留 8 MiB 余量），保证相机背后或刚入视野的体素树永不出现 `blas_bda == 0` 阴影/反射缺失；
   - **空间分区 PTLAS 顶层加速结构与双级确定性回退（`PersistentRayPool::flush_to_ptlas` + `cs_ptlas_emit`）**：
     - 在支持 `VK_NV_partitioned_acceleration_structure` 的硬件上，由单份常驻原地 `PtlasTopLevel`（`src_as = dst_as`，受 `rhi_thread/submit.rs` 帧首 `graphics_timeline >= last_submitted_tl` 同步保障零数据竞争）接管顶层光追加速结构，惰性跳过 `compact_tlas` 缓冲以节省 `8 MiB` 显存；
     - `cs_ptlas_emit` 将静态/HLOD 实例按 128 m World Partition 格网哈希 `((uint(cz) & partition_mask) << partition_shift) | (uint(cx) & partition_mask)`（自适应 `64` / `256` 分区上限，对应小场景/大都市）写入对应空间分区，所有动态实体与蒙皮角色归入 `PTLAS_PARTITION_GLOBAL` (`0xFFFF_FFFF`)；增量帧仅发射 `dyn_count.max(prev_dyn)` + 本帧脏静态槽位（`patches` / `clear_slots`），彻底消除 16 帧周期全量 TLAS 重建尖峰，且角色/风场 BLAS 地址变动不再连累其余约 250 个静止分区重建；
     - **跨厂商与诊断双级回退**：支持类型化 `RayAccelBackend` 配置（CLI `--ray-backend khr-tlas`：NV CLAS + 共享 `PersistentRayPool` KHR TLAS `ALLOW_UPDATE` 原地 Refit；`--ray-backend khr`：全量厂商无关 `VK_KHR_acceleration_structure` BLAS + TLAS，经 `ensure_static_or_ndag` 从 `.ndag` `RootPage` 解包三角面，双端均可执行 `ReleaseAfterGpuUpload` 释放冷 CPU 几何，并支持装配体展开与 CPU 蒙皮 + 原地 Refit）。`PersistentRayPool` 为动态实例预留 `RAY_DYN_RESERVED = 65_536` 按距相机优先发射并暴露 `ray_dyn_instances` 遥测。
5. **虚拟几何（`.ndag` v13）与双虚拟纹理系统（SVT + RVT）**：驱动超前 20% 屏幕误差预取与同批次原子 `FixupChunk` 水密页安装，以及 SVT 8 步跨 Mip 时间淡入与 RVT 3 层地形图集 8 帧脏页原地旋转更新。
6. **UE6 无裂缝细分查表器（`TessellationTable`）与光学 LUT 烘焙**：生成 $560 + 120$ 套镜像对称边界吸附重网格化细分表、`128×128×64` 模拟退火时空蓝噪声（STBN）、Karis Split-Sum BRDF/Heitz LTC 表与 ISO 12232 EV100 物理曝光模型。

---

## 2. 真实源码目录结构

```text
crates/engine-render-core/
├── build.rs                     # 内容哈希缓存烘焙 4 MiB STBN 图集 + 编译核心维护、CLAS/模板页编译 (shaders/raytracing/clas_page_build.slang)、Cluster-BLAS (shaders/raytracing/ray_blas_assemble.slang) 与统一变形 MegaGeometry (shaders/raytracing/ray_mega_deform.slang) Compute Shader
└── src/
    ├── lib.rs                   # 顶层重导出门面 (零 pub use engine_rhi_vulkan；统一暴露 RenderBuffer/RenderImage/BufferRef、engine_gpu_abi as layout 与 engine_rdg as rdg)
    ├── resources.rs             # 不透明后端无关 RenderBuffer、RenderImage 与轻量 BufferRef 句柄封装
    ├── products.rs              # 80+ prod::* 强类型 GraphProduct、类型校验 BufferKey<T> 与栈内联 16 槽零分配开放 DemandSet
    ├── blackboard.rs            # RenderBlackboard 帧内 RDG 句柄交换板与 TypeId 扩展槽
    ├── context.rs               # RenderSystem 三阶段契约、RenderRequests、不透明 SecondaryRenderEncoder 与 RenderContext
    ├── pipeline_registry.rs     # PipelineRegistry (RhiPipelineBuilder + WorkerPool LPT 并行编译 + .vkcache) 与 FeatureStorage
    ├── systems.rs & systems/    # RenderSystemGraph 拓扑执行、cached_lifetimes 缓存、多视口解耦 (tick_world_scene -> WorldTickState + record_viewport / record_secondary_viewport)、显式 frame_slot (lifetimes.rs 瞬态池 Pass 级反馈与零 downcast 资源审计、parallel.rs 并行 Secondary 录制)
    ├── config.rs & viewport.rs  # RenderConfig、多视口 RenderViewport (含视口隔离 FeatureStorage) 与基于 NativeDeviceHandle 的零 Vulkan ReconstructionProvider
    ├── exposure.rs              # ISO 12232 EV100 物理相机曝光与预曝光增益计算
    ├── lighting_luts/           # STBN 8-帧分层模拟退火蓝噪声、Karis Split-Sum BRDF 与 Heitz 逆 LTC 表
    ├── tessellation/            # 560+120 规范三角形非等边欧氏嵌入重网格化与 snap_at_edges 无裂缝查表器 (mod.rs, table.rs, remesh.rs, tests.rs)
    ├── snapshot.rs & snapshot/  # GPU 侧材质编码 encode_material_gpu、ShadowView 阴影投影基、CameraPacket 与编译期 ABI 断言（重导出 engine-render-api::snapshot 数据模型）
    ├── gpu_scene.rs & gpu_scene/ # 四层 GpuSceneCache (upload.rs 资产/贴图上传, device_ops.rs 设备/视口运维, sync/{mod,batches,static_blocks,finalize}.rs 分阶段脏槽与静态块同步)、双端 131,072 持久实例池、增量空间哈希、帧缓冲与瞬态堆池
    ├── ray_scene.rs & ray_scene/ # 共享 PersistentRayPool (`persistent/{mod,gpu_ops,tests}.rs`, PTLAS 128 m 空间分区 cs_ptlas_emit + KHR TLAS cs_compact_tlas 压紧)、mega_frame.rs 单帧 MegaGeometry 编排、dag_blas/{mod,slab,record}.rs (3 档 CLOD Cluster-BLAS)、deformed_mega/{mod,buffers,record}.rs (统一蒙皮/风场 MegaGeometry) 与 KHR 静态/动态 BLAS 池
    ├── geometry_streaming.rs & geometry_streaming/ # .ndag v13 固定偏移共享 64 KiB RootPage 子分配 (shared_root.rs)、Per-Page NV CLAS 与蒙皮模板紧缩池 (clas_pool/{mod,arena,record}.rs)、体素树粗三角保底常驻切面、投射误差前瞻预取 (hints.rs)、资产注册管理 (assets.rs)、异步解码与原子 FixupChunk 水密割集更新
    └── virtual_texture/         # SVT 8 步时间渐进页表编码 + RVT 3 层地形虚拟纹理 8 帧脏页旋转与图章管理
```

---

## 3. 核心 GPU ABI 与架构契约

- **25 个跨 Rust $\leftrightarrow$ Slang 单源编译期校验结构体**（完整字段偏移见 [../data-structures-and-abi.md](../data-structures-and-abi.md)）：
  - `GpuCamera` (**864 B**, 外包 `CameraPacket` **1056 B**，尾挂 `root_addresses: [u64; 16]` 与 `stream_addresses: [u64; 8]` 分 Bank 指针表)、`GpuDrawInstance` (**96 B**)、`GpuInstancePatch` (**100 B**, 零填充)、`GpuMaterial` (**240 B**)、`GpuMeshTableEntry` (**40 B**)、`GpuPrevModel` (**48 B**)、`GpuLight` (**64 B**, 64B 缓存行对齐)、`GpuAssemblyPart` (**64 B**, 精确单 64B 缓存行)、`GpuVisFrameDesc` (**200 B**, 25 个根 BDA 指针)、`GpuVsmFrame` (**176 B**)、`GpuAtmosphereParams` (**96 B** `AtmosphereFrame`)、`GpuStylizedParams` (**112 B**)、`GpuRvtStamp` (**64 B**)、`GpuRvtVolume` (**96 B**) / `GpuRvtVolumeTable` (**400 B**)。
  - 间接调度核心表 `cluster_args` (**1296 B** = `324 × u32`)、遥测回读包 `GpuFeedbackPacket` (**568 B** = `142 × u32`)、流式开放寻址原子请求哈希表 `FEEDBACK_BYTES` (**32,776 B** = `1 + 4096` 个 8B 桶)。
  - **按需显存与瞬态队列架构（P1-1 / Wave F2）**：12 条可见性中间队列与 9 条 VSM 阴影队列通过 `buf::*` 类型键由 `TransientBufferPool` 帧内别名装箱；`TransientTargetPool` / `TransientBufferPool` 内置 `mem_req_cache` 避免稳态重排反复创建临时 `VkImage`/`VkBuffer`，并在堆数收缩时经 `DeferredDeletionQueue` 退役空闲物理堆；`.ndag` 流式页池改为 `8 × 32 MiB` 按需增长 Bank（启动 0 分配）；`brick_vis/soft_pass1/2_buf` 启动挂载 64 B 共享哑缓冲，仅当场景存在体素资产（`has_voxel_bricks()`）时惰性分配；`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 起按 $2\times$ 动态扩容；`FrameRenderTargets::compute_buffers` 升级为 `CachedComputeBuffer`，支持尺寸/用途变化自动重分配与 32 帧未访问 LRU 自动 GC（实测 `meadow` 总 live VRAM 从 `1726.92 MiB` 直降至 **`1011.74 MiB`**）。
- **Layer 2 → Layer 3 严格零 Vulkan 泄漏边界**：`engine-render-core/src/lib.rs` 零重导出 `engine_rhi_vulkan` 类型，`resources.rs`（`RenderBuffer`/`RenderImage` 基于 `Box<dyn RhiBuffer>`/`Box<dyn RhiImage>`）、`signals.rs`（`SkyState`/`ExposureState`）、`blackboard.rs` 与 `reconstruction.rs` 均实现 **100% 零 `engine_rhi_vulkan` 导入**；`PipelineRegistry::compile_graphics_batch` 通过 `&mut dyn engine_rhi::RhiPipelineBuilder` 编译，`SecondaryRenderEncoder<'a>` 对外隐藏 `SecondaryRecorder`，并由 `module_boundaries.rs` 源码扫描永久锁定。
- **冷静态网格 CPU 几何自动回收**：`GpuSceneCache::release_cold_mesh_cpu_geometry` 在 `Step::RayScene` 后扫描显存常驻且标记 `MeshCpuRetention::ReleaseAfterGpuUpload` 的静态网格（启用光追时强制等待 `RayScene::has_static_blas` 命中），调用 `AssetRegistry::release_mesh_cpu_geometry` 零日志递增原地释放冷顶点/索引内存。
- **`RenderSystem` 去中心化三阶段生命周期**：
  1. `request_resources(&self, &mut RenderRequests)`：在 TLAS 与共享服务准备前直接写入栈内联 16 槽 `DemandSet` 声明跨特性需求（零特性间直接导入、零帧内 `HashSet` 堆分配）；
  2. `is_enabled(&self, &RenderContext) -> bool`：通过 `env.has_demand::<demand::*>()` 判定当帧是否激活；
  3. `record(&self, &RenderContext, &mut GpuSystemGraph, &mut RenderBlackboard)`：向跨帧复用的线性竞技场 `engine-rdg` 发射 GPU Pass。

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
- **RVT 无闪烁脏页旋转**：包含 `RGBA8`（反照率+粗糙度）、`RG16F`（法线 XY）、`R16F`（世界高度+高光）三张物理图集；当脚印/贴花使区域失效时，最近 8 帧内刚被相机采样过的活跃页保持旧物理瓦片映射并置 `dirty = true` 直至 `RvtBake` 覆盖完成，杜绝失效瞬间退回粗 Mip 闪烁。

### 4.4 `TessellationTable` 非等边欧氏嵌入与无裂缝对称边吸附（`tessellation.rs`）
- 对规范有序细分三元组 $1 \le t_z \le t_y \le t_x \le 14$（常规 **560** 种 + Immediate `<= 8` **120** 种），将其嵌入边长等于 $(t_x, t_y, t_z)$ 的二维度量三角形：
  $$\cos\theta = \operatorname{clamp}\!\left(\frac{t_x^2 + t_z^2 - t_y^2}{2 t_x t_z},\ -0.92,\ 0.92\right)$$
  经 32 轮 Delaunay 预翻转与 48 轮短边坍缩/边翻转/长边分裂/Gauss-Seidel 一环重心松弛生成高质量近似等边微网格。
- **100% 镜像对称边界吸附（`snap_at_edges`）**：在 15-bit 满量程 $B = 32768$ 下，对任意边界边 $b_{e_0} + b_{e_1} = 32768$ **永远选取较小分量下标** $i_{\min} = \arg\min(b_{e_0}, b_{e_1})$ 执行整数舍入，另一分量取 $32768 - b'_{i_{\min}}$。由于 $\min(b, 32768 - b)$ 对边的正反遍历方向完全不变，共享边的相邻补丁独立算出的边界重心坐标逐比特严格一致，从数学上根除 T-Junction 裂缝。

---

## 5. 相关文档

- RDG 图编译器：[engine-rdg.md](engine-rdg.md)
- GPU 可见性与 Nanite 曲面细分执行端：[render-geometry.md](render-geometry.md)
- 材质分箱与 RVT 俯视烘焙执行端：[render-material.md](render-material.md)
