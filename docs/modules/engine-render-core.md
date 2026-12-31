# `engine-render-core` — 渲染调度、GPU 场景与跨帧缓存

- **所属层级**　Layer 2
- **Crate 路径**　[`crates/engine-render-core`](../../crates/engine-render-core/Cargo.toml)
- **实现入口**　[context.rs](../../crates/engine-render-core/src/context.rs) · [blackboard.rs](../../crates/engine-render-core/src/blackboard.rs) · [gpu_scene.rs](../../crates/engine-render-core/src/gpu_scene.rs) · [ray_scene.rs](../../crates/engine-render-core/src/ray_scene.rs) · [history.rs](../../crates/engine-render-core/src/history.rs)

## 职责与边界

渲染内核连接快照、渲染系统、RDG 和资源池。它管理长期驻留的 GPU 场景及视口历史，具体特效由各自的渲染包注册。

## 数据流与生命周期

[GPU 场景初始化](../../crates/engine-render-core/src/gpu_scene/init.rs)保留来自宿主的两类几何路径，分别推导同级的 `baked_vtex`。管线缓存只使用可写目录。CPU 原始顶点释放后，[网格上传器](../../crates/engine-render-core/src/gpu_scene/upload.rs)按压缩前的内容键重新打开归档，查找顺序和首次上传一致。恢复数据缺失时返回错误。

一帧开始时处理上一轮回执并准备静态页和动态实例。渲染系统经黑板共享图内资源，提交后记录本次引用的完成值。拓扑、配置、视口或资产变更需要失效相应历史，旧槽等待时间线退役。

[槽回读](../../crates/engine-render-core/src/gpu_scene/feedback.rs)在完成值到达后一起检查统计、簇参数、SVT 与几何请求、几何使用位图。映射或长度失败返回缓冲名和所属帧号，保留上一份完整快照。尚未提交的槽清空所有观测，返回空帧号，不能把前一次的请求当成本帧结果。

[原生视口重建](../../crates/engine-render-core/src/viewport.rs)在会话副本上协商尺寸，将[持久目标、重构辅助图和初始瞬态图](../../crates/engine-render-core/src/gpu_scene/targets.rs)的视图放在同一批次登记。只有成功后才发布新尺寸、重置历史并退役旧目标及尺寸相关特性。失败或返回旧尺寸时原视口仍可用，外部重建会话沿用协商的固定尺寸。

### 协作模块与运行条件

`engine-render-core` 是渲染线程的主干运行时与所有 `render-*` 特性包的去中心化宿主：

1. **去中心化特性编排框架**　`RenderSystemGraph` 基于强类型 `prod::*` 令牌对高层 `RenderSystem` 拓扑排序；`RenderBlackboard` 以强类型 `BlackboardSlot` 托管特性私有图像与跨特性信号（`CameraLightGrid` / `DiffuseExitance` / `SkySpecular` / `FilteredShadow` / `DiffuseSignal` / `SpecularSignal` / `LightingCacheFrame` / `DirectionalCache` / `ScreenProbeSeeds` 等），并在执行期审计写声明与 `SystemSpec::writes` 一致；设备资源创建与即时提交经 `RenderDeviceShared::rhi: Arc<dyn RhiDevice>` 路由；跨特性资源协商采用栈内联 16 槽 `DemandSet`，配合跨帧复用竞技场 `rdg_scratch`、LPT 并行管线编译、按 `TypeId` 隔离的 `FeatureStorage` 及编译后并行 Secondary Compute 录制。三阶段 `RenderSystem` 协议与插件扩展见 [跨模块契约](../contracts-and-interfaces.md)。
2. **列式快照消费与共享静态页缓存**　只读消费 `engine-render-api::RenderSnapshot` 与 `engine-assets::StaticFrame`（含 HLOD 页、`FastGeoPage` 与 `0.15 s` 可逆过渡表 `StaticOverlap`），在 `GpuWorldScene::shared_page_cache` 中按 `Arc::as_ptr` + `Weak::strong_count` + `(mesh_edits, surface_edits, assembly_edits, scene_origin)` 缓存共享静态页的预解析行、批组与唯一资源集合，稳态直接拷贝至跨帧复用 `sync_entities`/`sync_rows`/`sync_motion` 暂存表。
3. **1024 m 量化 LWC 与四层生命周期 `GpuSceneCache`**　按生命周期拆分为 `shared: RenderDeviceShared`（设备、Bindless、管线注册表、设备共享 `features`、延迟删除、细分表、光学 LUT、`.ndag` 目录）、`world: GpuWorldScene`（`RayScene`、SVT、RVT、`.ndag` 流式、网格/装配/实例/材质持久表、`SpatialHashSceneIndex`）、`slots: InFlightSlotPool`（`MAX_FRAMES_IN_FLIGHT` 帧缓冲环与 `N-2` 反馈回读）与 `viewport: RenderViewport`（目标、历史、重建会话与视口隔离 `features`）。`131,072` 容量的持久实例表中，动态实体从 `0` 向上按 `100 B` `GpuInstancePatch` 脏槽修补，静态/FastGeo 页从 `131,072` 向下常驻分配。
4. **混合硬件光线追踪与统一 `.ndag` MegaGeometry（`RayScene`）**
   - **Per-Page NV CLAS 与蒙皮模板紧缩池（`src/geometry_streaming/clas_pool/`）**　在支持 `VK_NV_cluster_acceleration_structure` 的设备上与 `GeometryStreamingSystem` 锁步，通过 4 阶段纯 `AsyncCompute` 流水线（`cs_clas_prepare` 钳制 `DAG_MAX_VERTICES/TRIANGLES` 且模板置 `info.id = 0u` $\to$ `BUILD_TRIANGLE_CLUSTER (IMPLICIT, count_address)` $\to$ `cs_clas_plan_move` 基于 `WavePrefixSum` 压紧非溢出搬移项并经 `ComputeStorageReadWrite` 回写压紧计数、溢出置 `0ull` 避免 `noMoveOverlap` 冲突 $\to$ `MOVE_OBJECTS`）直接以 `24 B` `VertexData` 步长从驻留 `.ndag` 页构建硬件三角簇（`clusterID = packed_page_cluster`），存入 best-fit 复用的 `8 MiB -> 32 MiB` `ClasArenaSlab`（2 帧延迟游标回读与 `N-2` 退役）；对 `PAGE_FLAG_HAS_SKIN` 页同步预编译紧缩 `TriangleClusterTemplate`，页驱逐时由 `cs_clas_clear_pages` 清零。
   - **3 档 CLOD Cluster-BLAS 池（`src/ray_scene/dag_blas/`）**　所有 `.ndag` 静态网格（含小道具、体素树与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理）在 `PersistentRayPool` 写入间接句柄 `DAG_BLAS_TAG_BIT | runtime_asset_id` 与 `row.batch = 0`，命中端经 `fetchRayTriangle` 三模协议直读 `fetchPagedCluster` 并回写 `markGeomPageUsed` 驱动流式反馈。多 LOD 资产按物空间误差构建 3 档 Cluster-BLAS（`< 35 m`: `0.0`；`35..100 m`: `max(0.012·R, 0.02)`；`>= 100 m`: `max(0.045·R, 0.08)`），单页小网格单次构建并镜像至 3 槽；页修订变化时批处理 `cs_blas_select` $\to$ `BUILD_CLUSTERS_BOTTOM_LEVEL (IMPLICIT)` $\to$ `cs_blas_plan_move` $\to$ `MOVE_OBJECTS` 发布至 `asset_blas_table[aid * 3 + tier]`；`cs_compact_tlas` 基于 `16 m` 量化相机锚点选档（格内 Refit 稳定，跨格触发完整 `BUILD`）。
   - **统一蒙皮与风场 MegaGeometry 池（`src/ray_scene/deformed_mega/`、`shaders/raytracing/ray_mega_deform.slang`）**　所有蒙皮角色（含 `UAFMass` 共享骨骼切片的人群 NPC，每角色占 `1` 个 TLAS 实例：`< 45 m` 最细驻留割集、`45..140 m` `RootPage` 粗切面、`>= 140 m` 静态 Cluster-BLAS）与近场 `< 22 m` 风场植被按 `(aid, skin_offset, skin_count, clod_tier)` 去重，经 5 阶段 GPU 流水线（`cs_deform_select` 有界 CAS 预留 $\to$ `cs_deform_skin` `DispatchIndirect` 直读 `.ndag` 页并输出 `32 B` `DeformedVertex` $\to$ `INSTANTIATE_TRIANGLE_CLUSTER` $\to$ `BUILD_CLUSTERS_BOTTOM_LEVEL` $\to$ `cs_deform_publish` 发布 `32 B` `DeformedPoseHeader`）更新，实例以 `DEFORM_BLAS_TAG_BIT | pose_slot` 经 Mode 3 直读 `.ndag` 索引与 UV 并回写 `markGeomPageUsed`。
   - **体素树粗三角保底切面（Voxel-to-Triangle BFS Pin）**　对 `has_voxel_bricks` 资产沿 `MESHLET_FLAG_VOXEL_BRICKS` 簇的 `m.flags >> 16` 做 BFS，定位紧贴体素层下方的最小水密三角流式页集合与 `min_voxel_error` 并置入 `pinned_ray_pages`（豁免 LRU 驱逐、Frame 0 限流预载且 staging ring 保留 `8 MiB` 余量），避免体素树出现 `blas_bda == 0` 阴影/反射缺失。
   - **空间分区 PTLAS 与双级回退（`src/ray_scene/persistent/`）**　`PersistentRayPool` 为动态实例预留前 `65,536` 槽（`RAY_DYN_RESERVED`，按距相机优先发射并暴露 `ray_dyn_instances` 遥测），静态/HLOD 与 FastGeo 共用后续 `131,072` 槽，三条后端路径共享同一 24 位实例 ID（总计 `196,608` 槽：`12 MiB` `RayInstance` + `3 MiB` `Binding` 与运动尾区）。`sync_static_pages` 先统计具备 BLAS 的活动页需求，超限在替换常驻页、恢复风场和分配槽位前即报错；通过检查后先释放退出页，再复用碎片区间与尾部空间。静态槽按帧代次记录最后一次补丁或清空的列表下标，相反操作互相抵消并修正换入下标，同帧驱逐、复用和风动切换也只向 GPU 发射一次最终操作。动态槽顺序追加，缩短时仅清空尾段，无需静态去重表。静态坐标、分区计数和增量写入列表共用一次遍历。支持 PTLAS 的设备使用单份常驻 `PtlasTopLevel` 原地更新（`src_as = dst_as`），全局动态与静态容量按 2 的幂增长；`cs_ptlas_emit` 将静态实例按 `128 m` 格网哈希 `((uint(cz) & partition_mask) << partition_shift) | (uint(cx) & partition_mask)`（`64` / `256` 分区）写入空间分区，动态与蒙皮归入 `PTLAS_PARTITION_GLOBAL` (`0xFFFF_FFFF`)，增量帧仅发射 `dyn_count.max(prev_dyn)` 与脏静态槽位。双级回退由 `RenderOptions::ray_backend` 控制：`--ray-backend khr-tlas`（NV CLAS + 额外 `12 MiB` 压紧缓冲驱动 KHR TLAS `ALLOW_UPDATE` Refit）与 `--ray-backend khr`（全量厂商无关 KHR BLAS + TLAS，经 `ensure_static_or_ndag` 从 `.ndag` `RootPage` 解包三角形，支持 `ReleaseAfterGpuUpload`、装配体展开与 CPU 蒙皮 Refit）。
5. **虚拟几何（`.ndag` v13）与双虚拟纹理（SVT + RVT）**　驱动超前 `20%` 屏幕误差预取、同批次原子 `FixupChunk` 水密页安装、SVT 8 步跨 Mip 时间淡入与 RVT 3 层地形图集 8 帧脏页原地旋转。
6. **无裂缝细分查表与光学 LUT**　生成 `560 + 120` 套边界对称细分表、`128×128×64` 模拟退火时空蓝噪声（STBN）、Karis Split-Sum BRDF 与 Heitz LTC 表。

### 核心架构与生命周期契约

`config`、`exposure`、`products` 与 `paging` 从 [engine-render-api](engine-render-api.md) 重导出；25 个核心跨 Rust $\leftrightarrow$ Slang 结构体的编译期布局断言位于 `src/snapshot.rs`（完整字节大小与字段字典见 [数据结构与 ABI](../data-structures-and-abi.md)）；[dispatch.rs](../../crates/engine-render-core/src/dispatch.rs) 对总数 `n` 生成 `[min(n, 65535), max(1, ceil(n / 65535)), 1]`（`dispatch_64` 按 64 项折算一组），与 [dispatch_queue.slang](../../shaders/sampling/dispatch_queue.slang) 共享行宽。

#### 静态网格首次使用、流式上传与冷几何回收

- **体素光追保底页**　[保底页发现](../../crates/engine-render-core/src/geometry_streaming/assets/voxel_fallback.rs)与[异步流送](../../crates/engine-render-core/src/geometry_streaming/io.rs)共用 `PageTarget::decode_file_page`。磁盘子页先对修补记录和压缩载荷的完整字节范围核对 CRC32，再解码。保底页发现以解码结果向量作为广度优先队列，每个依赖页只读一次。缺页、校验或解码失败会中止本次注册，保留资产编号、根页槽和体素计数，可修复归档后重试。排障时按错误中的文件、偏移、逻辑页与代次定位。
- **流式页的使用时间**　反馈即时刷新页及其父页的最后使用时间。仍有空槽时，同一页多帧续用不反复修改有序表。需要驱逐时才扫描有更新的池，按最后使用时间、LOD 和槽位恢复顺序，随后检查时间线与父子依赖。注销使用表内的旧键删除，避免槽复用后残留候选。每个驻留槽额外记录一个 `u64` 时间戳。
- **满池时的保底页重试**　[注册](../../crates/engine-render-core/src/geometry_streaming/assets.rs)按父页在先的顺序保留本代预载页。复用资产编号时仍等待旧反馈隔离期结束再安装。在途读取与待安装队列合计最多 128 页，超出的保底页只保留逻辑编号，由[需求收集](../../crates/engine-render-core/src/geometry_streaming/requests.rs)在队列有余量时重试。物理池满时暂停可选预取，保底页仍可通过[安装器](../../crates/engine-render-core/src/geometry_streaming/install.rs)回收时间线已完成、没有驻留或待装子页的普通叶子。没有合格槽位时继续等待，注销时随资产一起取消。
- **并行首用烘焙**　`InstanceSync` 先处理实体批次。静态页首次遇到未驻留网格时，按活动页、预热页、FastGeo 页顺序收集缺失键 `(AssetId, dag_enabled, allow_voxel)`，多键时按工作池宽度分批交 `WorkerPool` 读取或烘焙归档，仅渲染线程按原顺序分配 GPU 槽、根页与地址。磁盘归档通过同目录临时文件原子发布。
- **元数据与页安装预算**　`GeometryStreamingSystem::queue_asset` 预留 BVH、分组与描述符缓冲。`install_ready_pages` 从预算中先扣除待传元数据与环形缓冲保留空间后再安装页，`PageWrites::merge_initial_links` 将新资产首帧驻留链接直接并入初始组表（已发布表仅发独立链接补丁），`stage_page_batch` 保证单批目的范围互不重叠且零页预算仍提交三张必需表（环满时经 `StagingRingBuffer::stage_required` 走时间线退役独立上传缓冲）。
- **共享根页脱离所有者上传**　首份上传携带完整页头；该网格在上传前退役而其他成员仍复用该页时，保留切片顺序并清空任务 `owner`，脱离所有者的任务只写数据，不发布组链接、资产修订、CLAS 或根页计数；最后一个成员退役时清除整页任务。
- **槽位失效与共享页缓存**　新增网格不使既有有效槽位失效，替换或回收前递增 `mesh_edits`。共享页仅在全部源行均解析有效时写入缓存。缺少网格或装配资产时当帧渲染可用部分并在下次同步重试。
- **冷静态网格回收与回访**　`publish_mesh` 统一更新传统与 DAG 路径 GPU 槽位；启用 `MeshCpuRetention::ReleaseAfterGpuUpload` 且有磁盘 `.ndag` 的非体素静态 DAG 网格经弱引用排队，在 `Step::RayScene` 结束时释放 CPU 几何（启用光追时等待静态 BLAS 就绪；传统绘制、纯内存 DAG、体素、蒙皮与 RVT 基础网格保留 CPU 数据）。GPU 槽回收后再访时由 `MeshSource::resolve` 按压缩前登记的 `dag_hash` 与 `cached_triangles` 重载元数据及根页，归档损坏或缺失直接报错。
- **光栅与光追缓存分离**　带 `RETAIN_BASE_BUFFERS` 的 DAG 网格保留供 RVT 等通道使用的基础顶点/索引/蒙皮缓冲，其注销与退役独立于分页资源。光追按 `AssetId` 选择 DAG 映射。首次绑定、替换或退役映射时同步清理旧 BLAS 绑定并重新解析静态实例（静态页内容未变也刷新顶层结构），无其他 DAG 变体时回退传统路径。

#### 瞬态池、显存按需分配与视图/天空状态契约

- **特性初始化与退休**　[FeatureStorage](../../crates/engine-render-core/src/pipeline_registry.rs)先查现有同类型对象，未命中才在锁外构建。多个候选并发完成时只发布一个，其余对象在锁外按时间线 0 调用退役回调，随后释放。已发布对象在热重载或尺寸失效时按最后一次提交的时间线退役。
- **瞬态别名的物理身份**　[图像和缓冲池](../../crates/engine-render-core/src/gpu_scene/transient_pools/mod.rs)按实选内存类型、基址对齐和线性类别核对建堆条件。所有新增堆都分配成功后，才一次替换缓存并按时间线退役旧堆。仅改变逻辑用途时原地复用，缓存键包含独立于审计开关的物理堆编号。
- **按需显存与瞬态队列**　13 条可见性/细分中间队列与 9 条 VSM 阴影队列通过 `buf::*` 类型键由 `TransientBufferPool` 帧内别名装箱；`TransientTargetPool` / `TransientBufferPool` 内置 `mem_req_cache` 缓存内存需求并在堆收缩时经 `DeferredDeletionQueue` 退役空闲物理堆；`.ndag` 流式页池按 `8 × 32 MiB` Bank 按需增长（启动 0 分配）；`brick_vis/soft_pass1/2_buf` 启动挂载 `64 B` 哑缓冲，存在体素资产时惰性分配；`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 起 $2\times$ 扩容；`FrameRenderTargets::compute_buffers` 支持尺寸/用途变化重分配与 32 帧未访问 LRU GC。
- **跨帧重排隔离**　编译后 `observe_transient_pools` 仅合并当前配置观测到的生存区间并标记待重排，下一帧 `ensure_transient_targets` 在绑定前才执行重排，避免提前退役在录命令或读回仍在使用的描述符。图拓扑、尺寸、异步模式、体素与细分需求进入 `transient_config_hash`，键变更时丢弃旧细化区间，保留尚未完成的重排请求。
- **重排中断和重试**　[图像池](../../crates/engine-render-core/src/gpu_scene/transient_pools/images.rs)和[缓冲池](../../crates/engine-render-core/src/gpu_scene/transient_pools/buffers.rs)在解析需求和分配候选堆时保留原有绑定。整批图像和各级视图建成后才登记新槽。绑定失败时撤回部分布局，同一物理堆上已发布的对象回到放置缓存，换堆对象和描述符按完成时间线退役。[图像回归](../../crates/engine-render-core/src/gpu_scene/transient_pools/images/tests.rs)与[缓冲回归](../../crates/engine-render-core/src/gpu_scene/transient_pools/buffers/tests.rs)在真实设备上覆盖命中缓存后第二项失败、换堆与重新绑定。
- **整景生命周期**　[初始化](../../crates/engine-render-core/src/gpu_scene/init.rs)先建主视口，后续任一步失败时按时间线 0 退役未提交的视口。退出时宿主先排空 GPU，再销毁 `GpuSceneCache`。视口、特性、光照查找表、SVT 和 RVT 都要归还各自的槽，共享堆可以继续存在。
- **诊断开销与页池统计**　仅 `capture_graph` 或 `capture_timeline` 开启时 [record.rs](../../crates/engine-render-core/src/systems/record.rs) 才复制甘特条（字节统计与缓存命中始终保留）；仅同步回读 + `capture_visibility` 开启时分配可见性回读缓冲。`GpuStreamStats::geom_pool_bytes()` 按已分配根页容量 `× 64 KiB` + 流送页容量 `× 128 KiB`（每组 `512` / `256` 页增长）计费，`geom_resident_vram_bytes` 仅计驻留数据；`DagBlasPool` 在首次光追请求前保持空表。
- **视口历史与天空状态**　[history.rs](../../crates/engine-render-core/src/history.rs) 按实际可用表面查询与反射模式设置 `CAMERA_FLAG_REFLECTION_SSR`（混合模式下 `Auto`/`Hardware` 互切仅失效反射与显示历史），并单独跟踪原生 TAA 半影调色开关（开关切换仅重置显示历史，连续季节调色保留累积）。`SkyState::bind_frame` 帧内先登记再命名 `sky_sh_buf`，`SkyResources` 共享同一分配的 `sky_sh_id` 与 `sky_sh_bda`。`SkyLutDirtyKey` 包含地面高度、地平线雾与夜光 RGB 5 个浮点位模式以在大气调参时刷新天空 LUT。

#### 光追加速结构生命周期、风场与 KHR 复用

- **材质槽复用**　[材质池](../../crates/engine-render-core/src/gpu_scene/surfaces.rs)区分资产内容修改、槽位回收和每槽已上传版本。静态光栅页缓存按网格和本槽材质版本命中。光追静态页在材质池代次改变后复查实际绑定，只替换发生变化的页。无关槽位回收不重建 PTLAS，也不清空 GI 或抗锯齿历史。纹理绑定按物理槽维护一份，重绑先获取新引用，再释放旧引用。
- **光栅实例的槽位交接**　[动态分配器](../../crates/engine-render-core/src/gpu_scene/instances.rs)按实际静态行数预留尾段，动态与静态行数之和超限时在换槽前返回错误。幸存实体沿用原槽，只有落在新尾段的实体需要移到较低空槽。运动键、前帧模型及蒙皮历史随行迁移。同一代次表同时判定占用与重复，无增减或纯重排时省去退役和分配两轮扫描。[静态块同步](../../crates/engine-render-core/src/gpu_scene/blocks.rs)先退役和合并旧区间，再写动态行与静态页。散射表按目标槽保留最后一次写，避免旧页清理覆盖新实例。光追槽位由独立的 `PersistentRayPool` 管理。
- **帧槽与后端绑定**　渲染线程按提交序号轮转帧槽并等待该槽上次 GPU 时间线完成，`systems/world_tick.rs` 将同一槽号写入 `RayInput.frame_slot`（`last_tlas_slot` 仅记录上次实际构建的顶层结构）。`GpuSceneCache` 创建时将 `RenderOptions::ray_backend` 传入 [GeometryStreamingSystem::with_ray_backend](../../crates/engine-render-core/src/geometry_streaming.rs)，由设备能力与配置共同决定 `clas_tracking_enabled`、页事件跟踪、非体素根页 KHR 三角形预解包与 [RayScene::prepare](../../crates/engine-render-core/src/ray_scene.rs) 路径。[RenderSystemGraph::tick_world_scene](../../crates/engine-render-core/src/systems/world_tick.rs) 在同步上传前校验配置与场景绑定一致，更换后端必须重建 GPU 场景。
- **几何间接读取**　[GpuSceneCache::cluster_tables](../../crates/engine-render-core/src/gpu_scene.rs) 按调用者的计算或图形阶段登记网格表与装配变换表。簇剔除、光栅、细分和 VSM 遍历在解引用相机中的地址前声明两表。只读取传统网格的图形通道单独登记网格表。资源审计覆盖两张表。
- **次级命中与反馈**　[RenderContext](../../crates/engine-render-core/src/context.rs) 的 `secondary_reads` 登记求交与命中数据，完整材质解码用 `secondary_surface_reads` 同时登记 RVT 卷表、页表与物理图集。解码三角形和裁切透明覆盖都可能原子更新几何页使用位，必须先于 `CopyGeomPageUsedBitsToHost`。纯屏幕追踪不需要这些命中数据。
- **相机包页表与 RDG 声明**　[CameraPacket::geometry_table_addresses](../../crates/engine-render-core/src/snapshot.rs) 统一计算根页（偏移 `864 B`）与流送页（偏移 `992 B`）地址表位置，`RayInput` 通过 `camera_packet: BufferRef` 仅在 MegaGeometry 路径绑定 [RayPageTables](../../crates/engine-render-core/src/ray_scene.rs)。[DagBlasSelectClusters](../../crates/engine-render-core/src/ray_scene/dag_blas/record.rs) 与 [DeformSelectClusters](../../crates/engine-render-core/src/ray_scene/deformed_mega/record.rs) 调用 `RayPageTables::read` 并为 `camera_buf` 登记 `ComputeStorageRead`（由 [ray_scene/tests.rs](../../crates/engine-render-core/src/ray_scene/tests.rs) 校验地址与 RDG 资源编号）。[CLAS 页构建](../../crates/engine-render-core/src/geometry_streaming/clas_pool/record.rs)、静态/变形 Cluster-BLAS 与 [PTLAS 提交](../../crates/engine-render-core/src/ray_scene/mega_frame/submit.rs)（PTLAS 两条 24 B 命令与偏移 48 B 的计数共用同一缓冲）统一在 [RDG](engine-rdg.md) 中声明 `AccelerationIndirectInput` / `AccelerationInput` / `AccelerationOutput` / `AccelerationScratch`。
- **静态光追页替换与近场风场**　`PersistentRayPool` 仅对未失效且共享同一 `Arc<StaticPage>` 的页复用旧绑定；换页或失效时待新 BLAS 就绪才标记驻留。[mega_frame/collect.rs](../../crates/engine-render-core/src/ray_scene/mega_frame/collect.rs) 为 `RayWind::Near` 下距离 `< 22 m` 且骨骼切片有效的非传统风场几何申请变形（超出距离或传统几何保持静态 BLAS；标准 KHR 使用原始三角形）。[`PersistentRayPool::collect_static_wind`](../../crates/engine-render-core/src/ray_scene/persistent/static_sync.rs) 同步扫描 `StaticPage` 与 `FastGeo` 页，动/静实例共用 `WindRequests::observe` 的平方距离判定（恰好 `22 m` 保留静态 BLAS）；共享网格与风动相位仅复用一次姿态求解且不向范围外实例传播，下帧先恢复上帧覆盖槽再应用新姿态（见 [persistent/tests.rs](../../crates/engine-render-core/src/ray_scene/persistent/tests.rs)）。
- **标准 KHR 路径的蒙皮与资源复用**
  - [ordered_draws](../../crates/engine-render-core/src/ray_scene/khr_blas/draws.rs) 先保留本帧可复用姿态，再按角色优先、由近及远提交；[PosePool](../../crates/engine-render-core/src/ray_scene/khr_blas/dynamic.rs) 按 `(AssetId, opaque)` 分组并逐字节比对当前骨骼矩阵切片复用同一 BLAS，每个实体仍独立写入变换、材质、颜色与投影标志。
  - 每份动态网格仅上传一份三角形索引与顶点属性（`12 B/顶点` 法线+UV），每份姿态独立持有位置缓冲、加速结构与 `32 B` `Header`；热更新由 `retire_meshes` 交时间线延迟删除。同一网格的不透明/非不透明几何分别按需创建 `KhrBlasTemplate` 共享对齐构建暂存区，每条命令只构建或更新一个 BLAS 并由屏障/图形时间线排序。
  - 帧槽重新交还后才将此前提交视为完成；新姿态优先复用已完成且本帧未用的同组条目原位 `UPDATE`，无可用条目再创建新 BLAS，每组最多保留不超过活跃/在途数 `1/16` 的空闲条目（无活跃条目时释放整组）。`KhrBlasPool::declare` 逐帧审计主机写入的顶点、索引与表面数据（共享动态索引/属性每活跃网格审计一次）。

### 计算方法与适用条件

#### 1024 m 量化大世界浮动原点（Quantized LWC）
所有世界实体与块原点以 `DVec3`（`f64`）维护；相机偏离当前渲染场景原点任一轴超过 $1024\text{ m}$ 时重锚定至整数网格 $\mathbf{O}_{\text{scene}} = \lfloor \mathbf{P}_{\text{cam}} / 1024.0 \rfloor \times 1024.0$。在 $1024\text{ m}$ 邻域内持久 `GPUScene` 与 `PersistentRayPool` 静态实例无需重算重传，仅向着色器传递 $\Delta\mathbf{O} = \operatorname{vec3}(\mathbf{P}_{\text{cam}} - \mathbf{O}_{\text{scene}}) \in [-1024, 1024]^3\text{ m}$（`f32` 精度优于 $0.06\text{ mm}$）。

#### `.ndag` 前瞻预取、共享 64 KiB 根页、原子割集与 `QualityScale` 迟滞
- **HLOD 驻留反馈**　[静态页绑定](../../crates/engine-render-core/src/gpu_scene/sync/static_blocks.rs)用两份按 64 页分组的位图记录本帧和上帧成功绑定的 HLOD 页与预热页。逐字异或，按页号递增发出进入和离开事件。两条路径同时命中同一页也只发布一次，FastGeo 保持独立的页号空间。[空间索引](../../crates/engine-render-core/src/gpu_scene/spatial_culling.rs)由块内的实例簇持有网格坐标，实例只保存范围和反向定位信息。
- **页面安装与冷却**　[几何安装](../../crates/engine-render-core/src/geometry_streaming/install.rs)在空闲槽足够容纳就绪队列时跳过待处理父页扫描。需要驱逐时仍保护所有待处理依赖。按优先级原地保留延后、失败与未处理项。[虚拟纹理池](../../crates/engine-render-core/src/virtual_texture/pool.rs)把根页锁定位放在驻留记录里，仅可驱逐页进入 LRU。按全部驻留页计算的 MIP 偏移上限为零时才跳过精确可见页统计。
- **误差预取与 360° 近景提示**　`ViewHints` 自底向上沿 `page_dependencies` 传播子页最大投射像素误差，以超前 GPU 裁剪阈值（`0.375 px`）20% 的门限 $E_{\text{prefetch}} = 0.375 / 1.2 = 0.3125\text{ px}$ 触发异步 I/O。`sync_instances` 按 $O(\text{脏槽数})$ 增量维护 `world.spatial_culling`。每 32 帧或相机跳切时在单次 `cull_multi_view` 中同时裁剪主视锥（权重 `1.0`）与 `40 m` 360° 立方包围盒（权重 `0.35`）并发出 `hint_view(dag, f \cdot w \cdot s / \max(d - r, 0.25))`，静态 HLOD 页仅在首次驻留时提示。
- **小网格共享 64 KiB `RootPage`（[shared_root.rs](../../crates/engine-render-core/src/geometry_streaming/shared_root.rs)）**　单 Root、无流式页、无体素的小网格（无蒙皮 `<= 32` 簇 / `<= 832` 顶 / `<= 2,168` 三角；蒙皮 `<= 32` 簇 / `<= 600` 顶 / `<= 2,168` 三角）按固定偏移区段（无蒙皮 `128` 簇 / `1,664` 顶 / `4,336` 三角 = `65,536 B`；蒙皮 `96` 簇 / `1,200` 顶 / `4,400` 三角 / `832` 骨影响 = `65,536 B`）合装进同一 64 KiB 物理根页，仅追加互不相交的尾部字节切片与偏移 0 处单调递增 `hdr.cluster_count`；解码先核对载荷范围再以 `pod_read_unaligned` 按 `size_of` 读取定宽块。
- **原子割集与滞回缩放**　`PageWrites::update_cut` 在同一 Staging 批次内原子执行物理页 DMA 写入、`GpuPagedClusterGroup.resident_page_cluster` 更新与父集群 `MESHLET_FLAG_STREAMING_LEAF` 翻转。流式池压力超载时按 $\text{quality\_scale} = 2^{\text{step}/4} \in [1.0, 8.0]$ 提升误差容忍倍率，连续 30 帧压力 $< 0.70$ 后才降档。

#### SVT 时间渐进页表、RVT 脏页旋转与着色器特化标志
- **材质与纹理引用**　[材质池](../../crates/engine-render-core/src/gpu_scene/surfaces.rs)先解析整组纹理再替换引用。失败时只撤回本批新增的纹理和材质分配，保留共享引用及待重载记录。同键热重载仍会先使旧内容失效。逻辑纹理表满或直接纹理注册失败会返回错误，并归还新领的编号。缺失资产沿用未绑定哨兵。三个 SVT 图集和三个占位图一起注册。
- **SVT 槽位复用与发布**　[纹理注销](../../crates/engine-render-core/src/virtual_texture/registry.rs)归还逻辑编号和页表区间，物理瓦片等 GPU 时间线完成后再用。[纹理上传](../../crates/engine-render-core/src/virtual_texture/upload.rs)在同一批次写入新页表切片与描述符。根瓦片延迟时先写无效页，由[采样器](../../shaders/core/svt.slang)返回缺页默认值。主暂存环不足时，表更新共用一个按已分配页数、对齐和脏描述符数限定容量的临时缓冲，随当帧时间线退役。表写入失败保留脏标记并返回错误。瓦片上传仍受原预算限制。
- **SVT 32-bit 页表项**
  $$\text{Entry} = (\text{tx}\ \&\ \text{0xFF}) \mid ((\text{ty}\ \&\ \text{0xFF}) \ll 8) \mid ((\text{mip}\ \&\ \text{0xF}) \ll 16) \mid (1 \ll 20) \mid (\text{from\_mip} \ll 21) \mid (\text{fade\_left} \ll 25)$$
  新精细页装入时置 `fade_left = 7`，在 8 帧内与祖先粗页做三线性时间淡入。
- **RVT 图集与逐槽地表参数**　完整地表和高度卷含两张 `RGBA8_UNORM` 表面图集与一张 `RGBA16F` 高度图集（编码见 [render-material.md](render-material.md)）。`RvtScratchTargets` 维护 `8×4` 临时烘焙图集（`1088×544`，单批最多 32 个 `136×136` 脏页）与 `finalize_jobs_buf`，最近 8 次图形提交使用过的局部失效页保持映射直至原地重烘。每个帧槽分配 `168 B` `GpuWorldSurfaceParams`（`src/gpu_scene/view.rs` 写入地表参数、SVT 偏移与步长），实时调色/覆雪变化不占用烘焙预算。
- **RVT 调度与回收**　[世界更新](../../crates/engine-render-core/src/systems/world_tick.rs)把请求、失效和烘焙记在同一条图形完成时间线上，场景帧号重置不改变槽的安全复用时机。[卷替换](../../crates/engine-render-core/src/virtual_texture/rvt_gpu.rs)先核对整批容量与 8 位物理坐标，再创建候选资源。每卷最多处理 32 页，4 卷共用 128 项任务表。无可用槽或超预算的请求保留原优先级。卷描述无效或候选创建失败时保留原图集。页表与烘焙任务必须整批上传，暂存环满时使用按时间线退役的独立缓冲。新卷与新增临时目标整批登记。调度后若上传失败，撤回本批拷贝和烘焙任务。全新的未提交资源按 0 退役，原有卷和复用目标按之前最后一次预留值退役，下次由固定根页重新建立映射。该保证只覆盖本批上传，后续帧图录制或提交失败仍需宿主处理。
- **着色器特化标志**　`RayScene` 追踪 `fixed_opaque_surfaces()`、`opaque_geometry()`（供纯追踪/阴影光线启用 `RAY_FLAG_FORCE_OPAQUE`）、`has_interpreted_cutout()` 与 `has_interpreted_materials()`，`GpuSceneCache` 同步暴露 `has_interpreted_cutout()` 与 `has_tessellation()` 供各管线选择特化变体。

#### `TessellationTable` 非等边欧氏嵌入与对称边吸附（`src/tessellation/remesh.rs`）
- 对规范有序细分三元组 $1 \le t_z \le t_y \le t_x \le 14$（常规 `560` 种 + Immediate `<= 8` `120` 种），嵌入边长为 $(t_x, t_y, t_z)$ 的二维度量三角形：
  $$\cos\theta = \operatorname{clamp}\!\left(\frac{t_x^2 + t_z^2 - t_y^2}{2 t_x t_z},\ -0.92,\ 0.92\right)$$
  经 32 轮 Delaunay 预翻转与 48 轮短边坍缩/边翻转/长边分裂/Gauss-Seidel 一环重心松弛生成微网格。
- **镜像对称边界吸附（`snap_at_edges`）**　在 15-bit 满量程 $B = 32768$ 下，对任意边界边 $b_{e_0} + b_{e_1} = 32768$ 始终取较小分量下标 $i_{\min} = \arg\min(b_{e_0}, b_{e_1})$ 舍入，另一分量取 $32768 - b'_{i_{\min}}$，使共享边相邻补丁独立算出的边界重心坐标逐比特一致，消除 T-Junction 裂缝。

遮罩求交与完整材质命中共用 [fetchRayTriangle](../../shaders/raytracing/ray_coverage.slang) 的页校验、几何索引和驻留反馈。仅测试覆盖时，编译期特化省去法线与变形历史加载。

视口命名缓冲的首次使用按本视口的录制次数标记，模拟帧号只用于闲置回收。首次清零未入队时保留同尺寸分配，下次取用仍报告 `fresh`，并禁止读取未提交的历史。已入队的缓冲更换时仍走时间线退役。

## 修改与扩展

新增渲染阶段应声明 `RenderSystem` 输入、输出和 `BlackboardSlot`，在关闭时仍提供消费端需要的结果。扩容时同步生产容量、上传预算、故障读回与重试条件。

### 子系统布局

| 子系统 | 入口文件 | 核心职责 |
| :--- | :--- | :--- |
| **构建期烘焙与着色器** | `crates/engine-render-core/build.rs` | 缓存烘焙 4 MiB STBN 图集，编译维护、CLAS（`shaders/raytracing/clas_page_build.slang`）、Cluster-BLAS（`shaders/raytracing/ray_blas_assemble.slang`）与变形（`shaders/raytracing/ray_mega_deform.slang`）着色器 |
| **去中心化框架与上下文** | `src/systems/mod.rs`、`src/context.rs`、`src/blackboard.rs`、`src/pipeline_registry.rs`、`src/viewport.rs` | `RenderSystemGraph` 拓扑调度、生命周期缓存、多视口隔离、`RenderBlackboard`、LPT 并行管线编译与不透明 `SecondaryRenderEncoder` |
| **后端无关资源与信号** | `src/resources.rs`、`src/signals.rs`、`src/history.rs`、`src/reconstruction.rs`、`src/dispatch.rs` | `RenderBuffer`/`RenderImage`/`BufferRef`、天空/曝光信号、视口历史、重建会话与二维派发工具 |
| **持久 GPUScene** | `src/gpu_scene.rs`、`src/gpu_scene/transient_pools/mod.rs` | 四层 `GpuSceneCache`、双端 131,072 实例表、增量空间哈希、瞬态图像/缓冲别名池与帧缓冲环 |
| **混合光线追踪** | `src/ray_scene.rs`、`src/ray_scene/persistent/mod.rs`、`src/ray_scene/khr_blas/mod.rs` | `PersistentRayPool`（PTLAS / KHR TLAS）、`dag_blas`、`deformed_mega`、装配体展开与 KHR 动/静 BLAS 池 |
| **流式几何与虚拟纹理** | `src/geometry_streaming.rs`、`src/virtual_texture.rs`、`src/streaming.rs` | `.ndag` 共享 64 KiB 根页、Per-Page CLAS 池、体素保底切面、原子割集更新、SVT/RVT 运行时 |
| **ABI 校验、细分与 LUT** | `src/snapshot.rs`、`src/tessellation/mod.rs`、`src/lighting_luts.rs` | GPU 材质编码、阴影投影基、25 个核心跨语言 ABI 断言、无裂缝细分表与 STBN/BRDF/LTC 烘焙 |

## 验证与排障

独立光学测试通过 [engine-shader-build](engine-shader-build.md) 加载生产生成头和编译选项，验证 8 B 输出地址的推送布局，再从设备读回光学与反馈结果。

在仓库根目录运行 `cargo test --locked -p engine-render-core`。

`geometry_streaming::tests::retired_dag_rejects_old_io_and_feedback_after_slot_reuse` 在同一设备上复用资产编号，篡改仍能解码的保底页修补记录，检查拒绝注册与恢复归档后重试。随后用默认预算和单个可用物理槽验证在用保护、时间线完成后回收、待处理队列填满再取消和超额保底页恢复。夹具只检查设备资源与上传计划，未提交合成几何绘制。

`virtual_texture::tests::disk_and_runtime_tiles_keep_root_fallback_and_discard_stale_generations` 复用非零描述符与页表区间，在主环只能放描述符及两表都放不下时，检查清零、复制范围、临时缓冲退役和后续根瓦片重试。该用例检查上传命令，屏幕采样效果需另做画面对照。

从丢弃计数、溢出帧和绑定代次追查缺失实例。先运行 CPU 资源测试，再做真机加载、切换、长路线和关停。正常负载应无溢出、无实例丢弃，超限后应能恢复。

### 关联文档

- 后端无关渲染契约：[engine-render-api.md](engine-render-api.md)
- 跨语言 C-ABI 布局字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
- RDG 图编译器：[engine-rdg.md](engine-rdg.md)
- GPU 可见性与细分执行端：[render-geometry.md](render-geometry.md)
- 材质分箱与 RVT 烘焙执行端：[render-material.md](render-material.md)
- HUD 叠加与显示输出：[render-post.md](render-post.md)
