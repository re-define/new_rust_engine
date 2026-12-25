# `engine-render-core` 模块技术文档

> **架构层级**：Layer 3 — 渲染核心与 Render ECS 基础设施层（Render ECS, GPU Scene, RDG Compiler, RayScene, Virtual Geometry & Virtual Texture Engine）  
> **物理路径**：[`crates/engine-render-core/`](../../crates/engine-render-core/)  
> **核心定位**：承上启下的渲染中枢：面向游戏线程实现双 ECS 增量提取与大世界坐标（LWC）量化快照；面向渲染线程实现持久化 `GpuSceneCache`、$8\times 8\times 8$ 分层空间哈希多视图粗剔除、双后端硬件光追场景 `RayScene`（NV CLAS / KHR BLAS + 远场 TLAS）、四阶段自动同步/别名 RDG 编译器、`.ndag` 虚拟几何流送引擎、SVT/RVT 虚拟纹理引擎、STBN/BRDF/LTC 光学查找表与物理相机曝光模型，并为全部上层 `render-*` 特性渲染包提供零互依赖的统一服务契约。

---

## 1. 模块定位与核心职责

`engine-render-core` 在引擎整体架构中扮演**渲染内核（Render Kernel）**的角色：它将游戏世界（`engine-world`）与资产注册表（`engine-assets`）的领域数据转化为不可变、零实体指针的 `RenderSnapshot`，并在渲染线程通过编译期拓扑排序的 `RenderSystemGraph`（Render ECS）驱动所有共享子系统与可插拔 `RenderSystem` 特性包（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`、`render-ngx`）。

其核心职责涵盖八大支柱：

1. **双 ECS 增量提取、FastGeo 同质合批与不可变快照**：基于块版本号缓存已激活（`ChunkResidency::Activated`）静态实体列（`RenderColumns`）、`FastGeoStaticCluster` 零实体集群快路径（每集群仅解析一次资产句柄 + `FastGeoTransformMode::Auto` FP32/FP64 压缩）及静态分区 HLOD 树割（`StaticScene` / `HlodLayerType` / `StaticFrame` / `Handoffs`），生成完全脱离游戏线程引用的 `RenderSnapshot`。
2. **持久化 `GpuSceneCache` 与 $8\times 8\times 8$ 分层空间哈希剔除**：以 1024 m 量化 LWC 原点保持静态实例 bit-identical，仅通过 128 B 脏补丁散射更新 112 B `GpuDrawInstance`，并增量维护多视图 $O(\text{visible chunks})$ 粗剔除空间索引（`SpatialHashSceneIndex`）。
3. **双后端硬件光追场景（`RayScene`）**：依据设备能力自动分派 NVIDIA CLAS（含资产级 `SharedWindAsset` 模板共享）或跨厂商标准 KHR `KhrBlasPool`（静态 `PREFER_FAST_TRACE` + 动态 `ALLOW_UPDATE` 原地 Refit），并支持近/远场 `FarFieldTlas` 平滑衔接。
4. **四阶段后端无关 RDG 编译器（`GpuSystemGraph`）**：**零 `engine-rhi-vulkan`/`ash` 导入**（由 CI `rdg_core_has_zero_vulkan_imports` 强制守护），全自动执行全覆盖感知死 Pass 裁剪与 `GpuCommand::Deferred` 延迟录制、支持 Compute RayQuery 与 `RdgQueue::Transfer` 的单调多波次三队列 Fork/Join 调度、`(Mip, ArrayLayer, Aspect)` 图像子资源 + 字节区间缓冲追踪、持久池化 + 16 帧 GC `PlacedResourceCache` 图像与缓冲双瞬态堆别名、序言屏障提升与共享附件消除的 `MergeRenderPasses`、Worker 并行二级命令缓冲录制（`ParallelSecondary`）以及 `--rdg-clobber` NaN 投毒 / `--rdg-extend-lifetimes` / 2D 甘特图诊断。
5. **`.ndag` 虚拟几何流送（`GeometryStreamingSystem`）**：管理按需增长的 64 KiB 根页池与 256 MiB（2048×128 KiB）流送页池，结合投影误差领先预取、GPU Feedback 优先级驱动、父依赖引用计数保护与 `FixupChunk` 同批原子安装实现零撕裂 LOD 切换。
6. **SVT + 系统性 RVT 虚拟纹理引擎（`VirtualTextureSystem`、`RvtWorld` & `RvtGpuRuntime`）**：SVT 驱动 3 组 $28\times 28$ 物理瓦片图集池（BC7_sRGB / BC5 / BC7_Unorm，每瓦片 $136\times 136$）、65,536 项无冲突线性页表与 8 步精细化淡入（`advance_refinement`）；系统性 RVT 完整对标 UE6（[`docs/rvt.md`](../rvt.md)），包含 `RvtWorld` ECS 资源、按需懒分配 3 层物理图集（非 RVT 场景 0 字节开销）、复用 `svt_feedback_buf` 的 `[2044..2047]` 统一反馈通道、`DirtyPagesKeptMapped` 8 帧原地重烘与防饥饿 `dirty_frame` 轮转老化、子先于父 `(frame << 4) + mip` LRU 淘汰、`RequestPreload` 预热以及 `RvtWriterDraw` 自动采集。
7. **光学查找表与物理曝光**：构建期烘焙 $1024\times 1024$ 时空蓝噪声（STBN），启动期烘焙 $128\times 128$ Split-Sum GGX BRDF LUT 与 $64\times 64$ Heitz 2016 LTC LUT，提供统一 $\text{EV}_{100}$ 物理相机曝光模型。
8. **面向全部 `render-*` 的去中心化托管契约**：通过 `GpuSceneCache::clusters_active()`、`RenderContext::read_exposure()`、`PipelineRegistry`、`FeatureStorage`、`RenderBlackboard` 与 `RenderRequests` 能力协商，确保所有特性包零互依赖且无需直连 Vulkan。

---

## 2. 代码架构与真实文件布局

[`crates/engine-render-core/`](../../crates/engine-render-core/) 经深度模块化拆分，所有核心子系统均已拆分为高内聚子目录（全部路径已按磁盘实文件核实）：

| 子系统 / 文件路径 | 核心职责与关键公开类型 |
| :--- | :--- |
| [`Cargo.toml`](../../crates/engine-render-core/Cargo.toml) / [`build.rs`](../../crates/engine-render-core/build.rs) / [`src/lib.rs`](../../crates/engine-render-core/src/lib.rs) | 依赖配置、构建期并行烘焙 `stbn.rgba8` + 编译 `ray_skin.comp.spv`、公共符号导出 |
| [`src/layout.rs`](../../crates/engine-render-core/src/layout.rs) | Rust 与 `engine_layout.slang` 单一真源常量表（`cluster_args` 1296 B、`tess` 细分查表/队列常量、`feedback` 142 槽、`svt`、`rvt`、`culling`、`draw_flags`、`lighting_stride`） |
| [`src/tessellation.rs`](../../crates/engine-render-core/src/tessellation.rs) | UE6 对标零裂缝 `TessellationTableData`（560 常规 `<= 14` + 120 立即 `<= 8` 模式，`snap_at_edges` + 32 槽 FIFO 窗口约束）与持久化 `GpuTessellationTable` 上传 |
| [`src/context.rs`](../../crates/engine-render-core/src/context.rs) / [`src/blackboard.rs`](../../crates/engine-render-core/src/blackboard.rs) / [`src/pipeline_registry.rs`](../../crates/engine-render-core/src/pipeline_registry.rs) | `RenderContext`（含 `read_exposure`、`pixel_history`、`compute_buffer`、`record_depth_batches`）、`RenderRequests`、`RenderSystem`、`RenderBlackboard`、`PipelineRegistry`、`FeatureStorage` |
| [`src/systems.rs`](../../crates/engine-render-core/src/systems.rs) + [`systems/output.rs`](../../crates/engine-render-core/src/systems/output.rs) / [`systems/stats.rs`](../../crates/engine-render-core/src/systems/stats.rs) | `RenderSystemGraph`（16 个内建帧系统 + 动态特性插槽、自动推导 `TransientLifetimePlan`）、帧尾读回与统计汇总 |
| [`src/config.rs`](../../crates/engine-render-core/src/config.rs) / [`src/exposure.rs`](../../crates/engine-render-core/src/exposure.rs) / [`src/history.rs`](../../crates/engine-render-core/src/history.rs) / [`src/signals.rs`](../../crates/engine-render-core/src/signals.rs) / [`src/streaming.rs`](../../crates/engine-render-core/src/streaming.rs) / [`src/reconstruction.rs`](../../crates/engine-render-core/src/reconstruction.rs) + [`reconstruction/images.rs`](../../crates/engine-render-core/src/reconstruction/images.rs) | 渲染配置开关、`CameraExposure`（`EV100`）、`ViewHistory` / `HistorySignal` 细粒度历史失效矩阵、跨特性共享信号句柄、`Reconstruction` 分辨率与引导图像管理 |
| [`src/lighting_luts.rs`](../../crates/engine-render-core/src/lighting_luts.rs) + [`lighting_luts/blue_noise.rs`](../../crates/engine-render-core/src/lighting_luts/blue_noise.rs) / [`src/optics_tests.rs`](../../crates/engine-render-core/src/optics_tests.rs) | STBN $(0,6,2)$ Sobol 时空蓝噪声烘焙、128×128 GGX BRDF LUT、64×64 Heitz LTC LUT 及光学测试 |
| [`src/paging.rs`](../../crates/engine-render-core/src/paging.rs) + [`paging/ranges.rs`](../../crates/engine-render-core/src/paging/ranges.rs) / [`src/cluster_templates.rs`](../../crates/engine-render-core/src/cluster_templates.rs) | `PageBudgets`、`PageLru`（$O(\log N)$ `BTreeSet`）、`QualityScale` 滞回控制器、`read_feedback`、`TableRanges` 连续区间分配器、`ClusterTemplate` |
| [`src/snapshot.rs`](../../crates/engine-render-core/src/snapshot.rs) + [`snapshot/{atmosphere,columns,extract,frame_column,shadow,tests}.rs`](../../crates/engine-render-core/src/snapshot/extract.rs) + [`snapshot/extract/{bindings,geometry,lights}.rs`](../../crates/engine-render-core/src/snapshot/extract/geometry.rs) | 全部 GPU ABI 结构体（`GpuCamera`、`GpuDrawInstance`、`GpuMaterial` 等）、`CameraSnapshot`、`ExtractionCache`、`RenderWorld`、`RenderColumns`、`BoundsPool`、灯光与大气快照提取 |
| [`src/static_scene.rs`](../../crates/engine-render-core/src/static_scene.rs) + [`static_scene/{aggregate,archive,build,handoff,tests}.rs`](../../crates/engine-render-core/src/static_scene/handoff.rs) + [`aggregate/cache.rs`](../../crates/engine-render-core/src/static_scene/aggregate/cache.rs) / [`archive/streaming.rs`](../../crates/engine-render-core/src/static_scene/archive/streaming.rs) | 不可变静态分区页（`StaticRow` 72B、`StaticPage`、`HlodLayerType`、`StaticScene`、`StaticFrame`）、`FastGeoCellTransformer` 接入、`HC03` 无死区 HLOD 简化缓存、`.rpack` v3 归档与可逆树割屏幕门淡入交接 `Handoffs` |
| [`src/gpu_scene.rs`](../../crates/engine-render-core/src/gpu_scene.rs) + [`gpu_scene/{spatial_culling,sync,view,feedback,instances,blocks,targets,transient_pools,traversal,assemblies,batches,frame_buffers,light_history,lighting_luts,memory,pools,programs,surfaces,tables}.rs`](../../crates/engine-render-core/src/gpu_scene/transient_pools.rs) | `GpuSceneCache`（含 `clusters_active()`、`update_transient_buffers()`）、`TransientTargetPool`、`TransientBufferPool`（持久池化 + 16 帧 GC `PlacedResourceCache`）、`SpatialHashSceneIndex`、LWC 实例同步与脏补丁散射、13 内置瞬态目标、HiZ 金字塔布局 |
| [`src/ray_scene.rs`](../../crates/engine-render-core/src/ray_scene.rs) + [`ray_scene/{khr_blas,skinned,static_emit,surfaces,wind,tests}.rs`](../../crates/engine-render-core/src/ray_scene/khr_blas.rs) | `RayScene` 双后端光追分派、`KhrBlasPool`、`FarFieldTlas`、`SharedWindAsset` 共享风动模板、关节刚体分片与蒙皮批处理、并行静态页 TLAS 发射 |
| [`src/rdg.rs`](../../crates/engine-render-core/src/rdg.rs) + [`rdg/{plan,batches,transient,lower,validation,capture,tests}.rs`](../../crates/engine-render-core/src/rdg/plan.rs) + [`rdg/lower/{images,buffers,finalize}.rs`](../../crates/engine-render-core/src/rdg/lower/images.rs) | 零 Vulkan 耦合 `GpuSystemGraph`、`RdgDebugConfig`、`GpuCommand::Deferred`、`(Mip, Layer, Aspect)` 子资源与字节范围追踪、单调多波次三队列调度（Graphics / AsyncCompute+RayQuery / Transfer）、`PlacedResourceCache` & `RdgGanttBar`、序言屏障提升 `MergeRenderPasses`、三维向量时钟验证器 |
| [`src/geometry_streaming.rs`](../../crates/engine-render-core/src/geometry_streaming.rs) + [`geometry_streaming/{requests,io,fixups,install,tests}.rs`](../../crates/engine-render-core/src/geometry_streaming/fixups.rs) | `GeometryStreamingSystem`、投影误差领先预取 `ViewHints`、CRC32 异步 I/O、`PageFlags` / `PageWrites` / `FixupChunk` 原子切页安装 |
| [`src/virtual_texture.rs`](../../crates/engine-render-core/src/virtual_texture.rs) + [`virtual_texture/{encoding,pool,reads,upload,rvt,rvt_gpu,tests}.rs`](../../crates/engine-render-core/src/virtual_texture/rvt_gpu.rs) | `VirtualTextureSystem`、3 物理瓦片池、`advance_refinement`、`TileReads`；系统性 RVT：`RvtWorld`、`RuntimeVirtualTexture`、`RvtGpuRuntime`（懒分配物理池、`136×136` 暂存 MRT、统一反馈路由、`RvtWriterDraw` 采集与资源声明） |

---

## 3. 核心算法原理与数学公式

### 3.1 双 ECS 增量提取、LWC 1024 m 量化原点与核心 GPU ABI

在游戏线程调用 [`ExtractionCache::extract`](../../crates/engine-render-core/src/snapshot/extract.rs) 时，渲染投影层通过三级增量复用避免逐帧遍历静态世界：
- **块级缓存**：对 `ChunkResidency::Activated` 的 authored ECS 块（`Loaded` 暂存块隐藏不提取），若无动态姿态/蒙皮写入且 `(block.slot, block.version) == (header.chunk_slot, header.version)`，直接以 `Arc::clone` 复用已冻结的 `RenderColumns`（零历史列分配）；且模拟活动位通过 `block_metadata_mut` 修改，绝不引发块版本号抖动；
- **FastGeo 零实体静态集群统一驻留路径**：每个不可变 `FastGeoPage` 以 `(Arc::as_ptr, asset_revision, foliage_offsets)` 为键缓存；非 `NaniteAssembly` 的 `FastGeoStaticCluster` 在挂载时仅编译一次为带 `FAST_GEO_PAGE_BIT` 标记的不可变 `Arc<StaticPage>`，每帧以 $O(1)$ `Arc::clone` 注入 `StaticFrame::fast_geo_pages`，与 HLOD 页统一共用持久 GPU `Blocks` 尾部槽位分配器（零 `RenderColumns` 展开、零伪 `EntityId`、稳态零 `GpuDrawInstance` 重建），仅 `NaniteAssembly` 集群与遗留 flat 实例走 `RenderColumns`；
- **静态分区 HLOD 与增量驻留反馈（`StaticScene`）**：仅将可见裁剪结果与 `prewarm_sizing`（`PrewarmRequest { screen_pixels, vt_requested_pixels }`）封装入 `StaticFrame` 跨线程传递，在 RT 侧同步驱动 `GeometryStreamingSystem::hint_view` 与 `VirtualTextureSystem::prefetch_for_pixels`，并通过位图差分将增量驻留变化 `(resident_static_entered, resident_static_exited)` 回报 GT 侧 `RepresentationIndex::apply_resident_page_deltas` 闭环 5 帧预热闸门（稳态零全量拷贝、零无谓 `residency_version` 递增）；切面就绪后配合 [`Handoffs`](../../crates/engine-render-core/src/static_scene/handoff.rs) 在 0.15 s 窗口内执行三次 Hermite 屏幕门淡入阈值 $\operatorname{round}(\operatorname{clamp}(128(3x^2 - 2x^3), 1, 127))$。

进入渲染线程 [`GpuSceneCache::sync_instances`](../../crates/engine-render-core/src/gpu_scene/sync.rs) 后，绑定阶段通过每帧代际戳的直映 L1 网格/材质缓存（`mesh_l1` 1024 槽 + `mat_l1` 512 槽）与稠密平表 `IndexedBatches` 消除万级 SipHash / `BTreeMap` 查找，并采用 **1024 m 量化 LWC 场景原点**消除大世界坐标单精度抖动：

$$
\mathbf{O}_{\text{scene}} \gets \left\lfloor \frac{\mathbf{p}_{\text{cam}}}{1024.0} \right\rfloor \cdot 1024.0 \qquad \text{当且仅当} \qquad \|\mathbf{p}_{\text{cam}} - \mathbf{O}_{\text{scene}}\|_\infty > 1024.0\text{ m}
$$

对每个实例，在双精度下完成相对平移再截断至 `f32`：

$$
\mathbf{t}_{\text{scene}} = (\mathbf{p}_{\text{world}} - \mathbf{O}_{\text{scene}})_{\text{f32}}, \qquad \Delta\mathbf{O}_{\text{cam}} = (\mathbf{p}_{\text{cam}} - \mathbf{O}_{\text{scene}})_{\text{f32}}
$$

只要相机停留在当前 $1024\text{ m}$ 量化格内，所有静态实例生成的 112 B `GpuDrawInstance` 与上一帧缓存 `cache.previous[slot]` 严格 **bit-identical**，差分比对直接跳过，仅对变更槽位生成 128 B `GpuInstancePatch` 经 `gpu_scene_scatter.slang` 散射写入持久 `GpuOnly` 缓冲 `instances_gpu_buf`（上限 `MAX_INSTANCES = 131_072`）。

核心 `#[repr(C)]` GPU ABI 经 Rust 编译期 `const _: () = assert!(...)` 严格锁定：

| GPU 结构体 | 精确字节数 | 用途与关键对齐设计 |
| :--- | :---: | :--- |
| `GpuCamera` | **880 B** | 相机矩阵、Reverse-Z 视锥平面、LWC 原点残差、`cache_anchor`（4 m 格）、`rvt_table_bda`、`tess_offsets_bda` / `tess_verts_indices_bda`、全子系统 BDA 句柄 |
| `GpuRvtVolumeTable` / `GpuRvtVolume` / `GpuRvtStamp` | **400 / 96 / 64 B** | 4 体积系统性 RVT GPU 描述表、单体积物理图集槽与页表 BDA、4 类世界空间印章（足迹/贴花/车辙/雕刻） |
| `GpuMaterial` | **240 B** | PBR + Clearcoat + Medium + Subsurface + CoverageProxy + 8 槽 Bindless/SVT（含第 8 槽线性位移贴图 `displacement_tex`）+ `tess_params`/`tess_extra` 细分控制参数与材质字节码指针 |
| `GpuVisFrameDesc` | **200 B** | VisBuffer64、材质分箱列表、SVT 反馈、软/硬光栅工作队列与最近深度金字塔统一 BDA 描述表 |
| `GpuVsmFrame` | **192 B** | 5 级相机中心 VSM Clipmap 变换矩阵与预算限流描述符 |
| `GpuInstancePatch` | **128 B** | 精确 2 条缓存行（`dst_slot` + padding + 112 B `GpuDrawInstance`），用于脏散射更新 |
| `GpuDrawInstance` | **112 B** | 3×4 仿射矩阵 + 包围球 + 蒙皮双帧偏移 + 零展平 Nanite Assembly 切片索引 |
| `GpuAssemblyPart` | **80 B** | 持久 `AssemblyTransforms` 部件局部变换、骨骼挂点与局部包围球 |
| `StaticRow` | **72 B** | 静态分区单实例相对块原点变换与包围球 |
| `GpuLight` / `GpuVtDescriptor` | **64 B** | 缓存行对齐物理光源（上限 `2048`） / 虚拟纹理描述符（含 16 级 mip 响应） |
| `GpuPrevModel` | **48 B** | 仅动态实例分配的上一帧相机相对 3×4 矩阵（上限 `16_384`） |
| `GpuMeshTableEntry` | **40 B** | 持久网格表项（传统顶点/蒙皮/索引 BDA 或 `.ndag` `cluster_asset_bda`） |
| `PackedChunkAttributes` | **20 B** | 空间哈希粗剔除 Chunk 紧凑 GPU 描述符 |

同时，[`CameraSnapshot`](../../crates/engine-render-core/src/snapshot.rs) 采用 Vulkan Reverse-Z 无穷远投影矩阵（$z_{\text{near}} \mapsto 1,\; z_{\infty} \mapsto 0$，$Y$ 轴翻转，jitter 叠加在 $M_{0,2}, M_{1,2}$ 上）：

$$
P_{\text{revZ}} = \begin{bmatrix}
\frac{f}{\text{aspect}} & 0 & j_x & 0 \\
0 & -f & j_y & 0 \\
0 & 0 & 0 & n \\
0 & 0 & -1 & 0
\end{bmatrix}, \qquad f = \frac{1}{\tan(\text{fov}_y / 2)}, \qquad n = \max(\text{near}, 0.05)
$$

### 3.2 $8\times 8\times 8$ 分层空间哈希多视图粗剔除

[`gpu_scene/spatial_culling.rs`](../../crates/engine-render-core/src/gpu_scene/spatial_culling.rs) 参考 UE 5.10 `FSceneCulling` 设计，采用平坦槽位索引 `Vec<Option<InstanceRecord>>` 维护多尺度空间哈希索引 `SpatialHashSceneIndex`，并通过 `GpuSceneCache::sync_spatial_culling` 按需从当前活跃实例构建（避免无消费者时的热路径开销）。基础尺度 $S_0 = 8.0\text{ m}$，每块包含 $8\times 8\times 8 = 512$ 个单元，单个 `InstanceChunk` 至多打包 64 个实例（对齐 64-lane GPU Wave），单趟支持最多 32 个并发视锥（`u32 active_view_mask`）。

1. **幂次尺度层级与网格坐标**：给定包围球 $(\mathbf{c}, R)$，其所属尺度层 $\ell$ 与整数格坐标为：
   $$
   \ell = \operatorname{clamp}\!\left(\left\lceil \log_2\!\left(\max\!\left(\frac{2R}{S_0},\; 1\right)\right) \right\rceil,\; 0,\; 15\right), \qquad
   S_\ell = S_0 \cdot 2^\ell, \qquad
   \mathbf{g} = \left\lfloor \frac{\mathbf{c}}{S_\ell} \right\rfloor \in \mathbb{Z}^3
   $$
   该分层保证了每个对象的直径 $2R \le S_\ell$，从而只需插入**单个**空间单元格，彻底避免大物体跨格重复插入导致的膨胀。

2. **父块坐标与 64-bit `coarse_cell_mask`**：利用欧几里得商余运算将负数坐标无缝映射到 $8\times 8\times 8$ 父块及其内部 $4\times 4\times 4$ 粗子格位掩码：
   $$
   \mathbf{b} = \operatorname{div\_euclid}(\mathbf{g},\; 8), \qquad
   \mathbf{l} = \left\lfloor \frac{\operatorname{rem\_euclid}(\mathbf{g},\; 8)}{2} \right\rfloor \in \{0, 1, 2, 3\}^3
   $$
   $$
   \text{bit}(\mathbf{g}) = 1\text{u64} \ll \bigl(l_x \mid (l_y \ll 2) \mid (l_z \ll 4)\bigr), \qquad
   M_{\text{block}} = \bigvee_{\text{chunk} \in \mathbf{b}} \text{coarse\_cell\_mask}(\text{chunk})
   $$

3. **20 B `PackedChunkAttributes` 紧凑编码**：
   - `instance_offset: u32`（4 B）；
   - `count_level_flags = count | (level << 8) | (flags << 16)`（4 B）；
   - `cell_xyz: [i16; 3]`（6 B）；
   - `half_extent_dm: [u16; 3]`（6 B，半尺寸量化到分米 $\operatorname{round}(10 \cdot h_k)$，单 Chunk 可表示最高 6.55 km）。

4. **Gribb-Hartmann 6 平面提取与 P-vertex 多视图剔除**：对列主序 $VP$ 矩阵行向量 $\mathbf{r}_0, \mathbf{r}_1, \mathbf{r}_2, \mathbf{r}_3$ 提取 6 个内向归一化平面：
   $$
   \Pi = \Bigl\{\, \widehat{\mathbf{r}_3 + \mathbf{r}_0},\; \widehat{\mathbf{r}_3 - \mathbf{r}_0},\; \widehat{\mathbf{r}_3 + \mathbf{r}_1},\; \widehat{\mathbf{r}_3 - \mathbf{r}_1},\; \widehat{\mathbf{r}_2},\; \widehat{\mathbf{r}_3 - \mathbf{r}_2} \,\Bigr\}, \qquad \widehat{\mathbf{v}} = \frac{\mathbf{v}}{\|\mathbf{v}_{xyz}\|_2}
   $$
   对任意 AABB $[\mathbf{a}_{\min}, \mathbf{a}_{\max}]$ 与平面 $(\mathbf{n}, d)$，构造最正顶点（P-vertex）$p_k = a_{\max, k}$ 若 $n_k \ge 0$ 否则 $a_{\min, k}$；当且仅当 $\forall (\mathbf{n}, d) \in \Pi,\; \mathbf{n} \cdot \mathbf{p} + d \ge 0$ 时判定相交并置位 `view_mask_bit`。`cull_multi_view` 先测试 $8\times 8\times 8$ 块得 `block_mask`，仅当 `block_mask != 0` 且 `(block.coarse_mask & chunk.coarse_cell_mask) != 0` 时对 `block_mask` 命中的视图子集测试子 Chunk，将多视图粗剔除复杂度降至 $O(\text{visible chunks})$。

### 3.3 `RayScene` 双后端分派与近/远场 `FarFieldTlas` 平滑衔接

[`ray_scene.rs`](../../crates/engine-render-core/src/ray_scene.rs) 与 [`ray_scene/khr_blas.rs`](../../crates/engine-render-core/src/ray_scene/khr_blas.rs) 在每帧 `RayScene::prepare` 入口依据设备能力执行双后端分派：
- **NVIDIA CLAS 路径（`supports_cluster_acceleration() == true`）**：静态资产以 `ClusterTemplate` 批量编译为 `ResidentClusters`；近景风动植被经 [`ray_scene/wind.rs`](../../crates/engine-render-core/src/ray_scene/wind.rs) 按包围球预剔除后按 `AssetId` 编译一次 `SharedWindAsset`（共享 NV `op=3` 模板、UINT8 索引与拓扑属性），每帧按单调容量桶 $\{1, 2, 4, 8, 16\}$ 仅运行 `ray_skin` + `op=4` + `op=1`（受预算上限 16 姿态、600K 三角形、距离滞回 $d - 2\text{ m}$ 与平滑衰减 $u = \operatorname{clamp}((22 - d)/(22 - 14), 0, 1),\; s = 3u^2 - 2u^3$ 约束）；骨骼刚体分片由 `ClusterTemplate::rigid_parts` 零重编直接实例化；静态页与 `FastGeoStaticCluster` 经 `StaticFrame::all_ray_sources()` 统一汇总，通过直映 L1 缓存（`touch_l1` / `blas_l1` / `mat_l1`）与持久高水位 `Instances` 缓冲在 `static_row_total >= 512` 时经 `WorkerPool::try_map_mut` 零拷贝并行直写输出切片（[`static_emit.rs`](../../crates/engine-render-core/src/ray_scene/static_emit.rs)）。
- **跨厂商标准 KHR 路径（`!supports_cluster_acceleration() && supports_standard_khr()`）**：运行 `prepare_standard_khr`，由 `KhrBlasPool` 缓存静态 `PREFER_FAST_TRACE` BLAS 并支持动态 `ALLOW_UPDATE` 原地 `refit`，无缝覆盖 AMD RDNA2/3/4、Intel Arc 与 RTX 20/30。

**近/远场 `FarFieldTlas` 三次 Hermite 衔接模型**（[`FarFieldTlasConfig`](../../crates/engine-render-core/src/ray_scene/khr_blas.rs)，默认 $d_0 = 180\text{ m},\; d_1 = 220\text{ m},\; d_{\max} = 2000\text{ m}$）：

$$
t(d) = \operatorname{clamp}\!\left(\frac{d - d_0}{\max(d_1 - d_0,\; 10^{-3})},\; 0,\; 1\right), \qquad
w(d) = 3t^2 - 2t^3
$$

实例归属判定为：
- 纳入远场 TLAS 当且仅当 $\text{enabled} \land (d + R \ge d_0) \land (d - R \le d_{\max})$；
- 纳入近场 TLAS 当且仅当 $\neg\text{enabled} \lor d \le d_1$。

由此在 $[180, 220]\text{ m}$ 重叠带内，近/远场 TLAS 同时包含过渡几何，着色器以 $w(d)$ 平滑抖动切换光线起点，消除远场切换跳变。此外，[`surfaces.rs`](../../crates/engine-render-core/src/ray_scene/surfaces.rs) 对动态光追命中点仅在 $M_{\text{prev}} \neq M_{\text{curr}}$ 时记录稀疏增量矩阵 $\Delta M = M_{\text{prev}} - M_{\text{curr}}$（在同一当前相机原点下计算，剥离相机平移），静态页零运动开销。

### 3.4 RDG 编译器四阶段算法

[`rdg.rs`](../../crates/engine-render-core/src/rdg.rs) 及其子模块实现了完整的声明式四阶段编译流水线：

#### 阶段 1：子资源粒度反向可达死 Pass 裁剪（[`rdg/plan.rs`](../../crates/engine-render-core/src/rdg/plan.rs)）
将全部图像按 Mip 展开为连续槽位索引 $S_{\text{img}}(i, m)$，并衔接全部缓冲槽位 $S_{\text{buf}}(b)$。以 `external_outputs` 与 `external_buffer_outputs` 为根集初始化布尔向量 $\text{live}$。逆序扫描声明 Pass 列表 $p = N-1 \dots 0$：

$$
\text{keep}(p) \iff p.\text{pinned} \;\lor\; \exists w \in \operatorname{Writes}(p),\; \text{live}[w] = \text{true}
$$

若 $\text{keep}(p)$ 为真，则令 $\forall r \in \operatorname{Reads}(p) \cup \operatorname{Writes}(p),\; \text{live}[r] \gets \text{true}$。因为写操作可能是局部的（瓦片、原子操作），保留写目标此前生产者但绝不误保留同金字塔无关 Mip 的死 Pass。复杂度 $O(P + A)$。

#### 阶段 2：单调多波次三队列 Fork/Join 围栏调度（[`rdg/batches.rs`](../../crates/engine-render-core/src/rdg/batches.rs)）
在构建完整依赖 DAG（含 `(Mip, Layer, Aspect)` 图像子资源读写、字节范围缓冲读写、加速结构读/写及图像/缓冲物理别名依赖边）后，对候选 `AsyncCompute`（已解锁 Compute Inline `RayQuery`）及 `Transfer`（如帧内 GPU→Host 反馈 DMA 读回）执行正反两趟定点迭代 DP。设图形序列为 $G = [g_0, \dots, g_{M-1}]$：
- **正向趟（最早可分叉点）**：$P_{\text{fork}}(i) = \max\bigl(\{0\} \cup \{ P_{\text{fork}}(p) \mid p \in \operatorname{pred}(i) \}\bigr)$；
- **反向趟（最晚须汇合点）**：$P_{\text{join}}(i) = \min\bigl(\{N\} \cup \{ P_{\text{join}}(s) \mid s \in \operatorname{succ}(i) \}\bigr)$（无下游图形消费者的纯外部输出 `Transfer` Pass 自动锚定至末图形批 $|G|-1$）；
- **单调重叠多波次（Monotonic Multi-Wave）**：波次 $k$ 仅要求 $P_{\text{fork}}(k) \ge P_{\text{fork}}(k-1)$ 且 $P_{\text{join}}(k) \ge P_{\text{join}}(k-1)$，并满足 $P_{\text{fork}} + 1 < P_{\text{join}} < |G|$，允许波次 $k$ 在波次 $k-1$ 尚未 Join 前即分叉并发（实测 `afterlight` / `kovir` 稳定生成 **8 硬件批 · 3 轮 Fork/Join · 15–16 AsyncCompute + 5 Transfer Pass**），跨队列尾转换按精确子资源与目标用途生成；[`rdg/validation.rs`](../../crates/engine-render-core/src/rdg/validation.rs) 维护三维向量时钟 $C_b = [c_G, c_C, c_X]$ 静态验证每条依赖边的跨队列因果可达性。

#### 阶段 3：图像 + 缓冲双瞬态堆装箱、`PlacedResourceCache` 与逻辑序号锚定（[`rdg/transient.rs`](../../crates/engine-render-core/src/rdg/transient.rs)、[`gpu_scene/transient_pools.rs`](../../crates/engine-render-core/src/gpu_scene/transient_pools.rs)）
每个瞬态图像与单帧暂存缓冲（如 `MegaLightCells`、`WorldVertices`、`WorldLightSums`、`RadianceScratch`、`GiBounceQueue`、`GiRayLights`、`SpecularSignal`、`ParticleEnergy`）均采用逻辑系统序号锚定（`group_ordinal * 256 + local_sub`）消除前置动态风场 Pass 波动，并定义双管线有效区间：

$$
e_{\text{first}} = \min(f_{\text{gfx}},\; f_{\text{async}}), \qquad
e_{\text{last}} = \begin{cases}
\texttt{usize::MAX}, & \text{if } \text{external\_output} \\
\max(l_{\text{gfx}},\; l_{\text{async}}), & \text{otherwise}
\end{cases}
$$

两资源 $A, B$ 的双管线冲突谓词为：
$$
\text{conflicts}(A, B) \iff \bigl(e_{\text{first}}^A \le e_{\text{last}}^B \land e_{\text{first}}^B \le e_{\text{last}}^A\bigr) \;\lor\; \bigl(f_{\text{async}}^A \le l_{\text{async}}^B \land f_{\text{async}}^B \le l_{\text{async}}^A\bigr)
$$

[`pack_transient_intervals`](../../crates/engine-render-core/src/rdg/transient.rs) 分别在图像堆（`heap_id = 0..`）与线性缓冲堆（`heap_id = 1024..`）内按字节降序首次适应装箱，底层由持久池化 `TransientMemoryHeap` 与 16 帧 GC `PlacedResourceCache`（换堆时 `evict_where` 即刻驱逐旧堆引用防止泄漏）支撑。实测 RTX 5070 合计节省 **`81.14 MiB` 瞬态显存**（图像 **`42.09 MiB`** + 缓冲 **`39.05 MiB`**），并产出 32 条 `RdgGanttBar` 供 `--system-graphs` JSON 与 Studio UI 2D 甘特图渲染。

#### 阶段 4：Lowering 同步优化、序言屏障提升合并与 Worker 并行二级录制（[`rdg/lower/{images,buffers,finalize}.rs`](../../crates/engine-render-core/src/rdg/lower/finalize.rs)、[`systems.rs`](../../crates/engine-render-core/src/systems.rs)）
1. **Read→Read 缓存域消除 & `Compute/GraphicsAtomicOverlap`**：同布局只读访问跳过屏障；连续同阶段原子写（`ComputeAtomicOverlap` / `GraphicsAtomicOverlap`）跳过 WAW Flush。
2. **智能 Split Barrier 门控**：仅对发生真实图像布局迁移且跨度 $\ge 2$ 的同批 RAW 屏障拆分 `SetSplitEvent`/`WaitSplitEvent`；同布局 `General -> General` 保留给 Sync2 全局 `VkMemoryBarrier2` 折叠。
3. **序言屏障提升 + 共享附件消除 `MergeRenderPasses`**：相邻兼容 `GraphicsSecondary`（如传统索引 `GeometryVisPass1` 与 NDAG 网格着色器 `ClusterVisPass1`）在合并为单个 `vkCmdBeginRendering` 时，自动消除冗余的共享深度/颜色 ROP 附件 WAW 屏障，并将后者不依赖前者的输入缓冲/图像屏障提升至 RenderPass 之前、将前者尾部的 `SetSplitEvent` 下沉至合并后尾部（实测 `MergedRP: 2 (hoisted 2)`）。
4. **Worker 并行二级录制与 `RdgDebugConfig` 诊断**：非 `--gpu-profile` 模式下将长连续计算/传输段（$\ge 8$ Pass）经 `WorkerPool` 并发录为 `CompiledPassSubmit::ParallelSecondary`（实测并行录制 104–116 Pass / 30–34 二级命令缓冲，叠加 `RecordState` 绑定去重省去 117–126 次冗余绑定）；支持 `--rdg-clobber`（NaN 投毒 35 Pass 零花屏验证）与 `--rdg-extend-lifetimes`。

### 3.5 `.ndag` 虚拟几何投影误差流送与 `FixupChunk` 无撕裂安装

[`geometry_streaming.rs`](../../crates/engine-render-core/src/geometry_streaming.rs) 及其 4 个子模块管理两级物理显存页池：
- **根页池（Pinned Root Banks）**：按 32 MiB（512 页 × 64 KiB）步进追加，最多 16 Bank（`MAX_ROOT_PAGES = 8192`），永不淘汰，确保每个资产随时可回退至粗粒度根网格；
- **流送页池（Streaming Pool）**：2048 页 × 128 KiB = **256 MiB**（`MAX_STREAMING_PAGES = 2048`），在途挂起上限 `MAX_PENDING_PAGES = 128`（封顶 16 MiB 主机内存），6 帧未再请求的待安装页自动老化丢弃。

1. **投影误差领先预取方程**（[`gpu_scene/sync.rs`](../../crates/engine-render-core/src/gpu_scene/sync.rs) & [`ViewHints`](../../crates/engine-render-core/src/geometry_streaming.rs)）：
   设屏幕焦距像素 $f_{\text{px}} = \frac{H}{2 \tan(\text{fov}_y / 2)}$，资产各可见实例最大投影缩放为：

   $$
   \text{ppu}_{\max} = \max_{k} \frac{f_{\text{px}} \cdot s_k}{\max(\|\mathbf{c}_k - \mathbf{p}_{\text{cam}}\|_2 - R_k,\; 0.25)}
   $$

   资产注册时先将每页最大父割误差 $e_{\text{parent}}(p)$ 沿依赖 DAG 反向传播至所有祖先页（$e_{\text{parent}}(\text{par}) \gets \max(e_{\text{parent}}(\text{par}), e_{\text{parent}}(\text{child}))$）。当某未常驻流送页的投影像素误差越过领先 GPU 裁剪容差（`BASE_ERROR_PX = 0.375 px`）20% 的预取阈值：

   $$
   e_{\text{proj}}(p) = e_{\text{parent}}(p) \cdot \text{ppu}_{\max} \ge \theta_{\text{prefetch}} = \frac{0.375}{1.2} = 0.3125\text{ px}
   $$

   即在闲置页槽预算内触发异步 I/O 预读（受 `QualityScale` 滞回自适应压力系数 $\text{scale} = 2^{\text{step}/4},\; \text{step} \in [0, 12]$ 动态调控高负载下的裁剪容差）。

2. **依赖父链保护与 `FixupChunk` 原子无撕裂安装**（[`fixups.rs`](../../crates/engine-render-core/src/geometry_streaming/fixups.rs) & [`install.rs`](../../crates/engine-render-core/src/geometry_streaming/install.rs)）：
   - 文件 I/O 线程在读取 `.ndag` 块后强制执行 **CRC32 完整性校验**再解码 `(FixupChunk, payload)`；
   - 任何流送页入队 I/O 或常驻时，其全部父页必先于子页请求并安装，常驻父页维护 `child_resident_count` 引用计数并在 `pending_parents` 集合保护下禁止 LRU 淘汰；
   - 安装前预先按最坏 16 B 对齐代价估算并预留 Staging 环空间：

     $$
     \text{upload\_cost}(p) = |\text{payload}| + 16 + 16 \cdot \bigl(|\text{part\_fixups}| + |\text{parent\_fixups}|\bigr)
     $$
   - `PageWrites` 将整页字节流、`GpuPagedClusterGroup.resident_page_cluster` 槽位链接修补以及父页 `GpuMeshlet.flags` 中的 `MESHLET_FLAG_STREAMING_LEAF` 位翻转（同时保留高位 `DAG_BRICK_JOINT_SHIFT` 体素骨骼联合位掩码）合并于**同一帧 Transfer 批**内先写页后改链接，彻底消除渲染裂隙与悬空页表指针。

### 3.6 SVT 反馈页表精细化淡入与 RVT 脏区多 Mip 失效/祖先回退

#### (A) SVT 物理瓦片缓存与 `advance_refinement` 精细化淡入（[`virtual_texture/{encoding,pool,upload}.rs`](../../crates/engine-render-core/src/virtual_texture/encoding.rs)）
`VirtualTextureSystem` 维护 3 个 $28\times 28$（每池 784 槽，单瓦片含 4 px 边界共 $136\times 136$）物理图集池（`ColorSrgb` BC7_sRGB、`NormalBc5` BC5、`LinearUnorm` BC7）与 65,536 项无冲突线性页表。32-bit 1-based 瓦片反馈键位布局为（`COORD_BITS=7`, `MIP_BITS=4`, `SLOT_BITS=11`, `MIP_SHIFT=14`, `SLOT_SHIFT=18`）：

$$
\text{key}(v, m, x, y) = \bigl((v \ll 18) \mid (m \ll 14) \mid (y \ll 7) \mid x\bigr) + 1
$$

页表项低 21 位编码物理坐标与常驻 Mip（`ptx | (pty << 8) | (mip << 16) | (1 << 20)`），高位 `[21..24]` 存 `prior_mip`、`[25..28]` 存剩余淡入步数 `remaining`（`FADE_STEPS = 8`, `TILE_GRACE = 15`）。[`advance_refinement`](../../crates/engine-render-core/src/virtual_texture/encoding.rs) 的状态转移方程为：

$$
(\text{from},\; \text{left}) = \begin{cases}
\bigl(\text{prior},\; 7\bigr), & m_{\text{cur}} < m_{\text{prev}} \;\land\; r_{\text{prev}} > 4 \\
\bigl(m_{\text{prev}},\; 7\bigr), & m_{\text{cur}} < m_{\text{prev}} \;\land\; r_{\text{prev}} \le 4 \\
\bigl(\text{prior},\; r_{\text{prev}} - 1\bigr), & m_{\text{cur}} = m_{\text{prev}} \;\land\; r_{\text{prev}} > 1 \\
\text{稳态无淡入}, & \text{otherwise}
\end{cases}
$$

着色器在淡入期间通过 `prior_mip` 直接在实时页表中追踪有效祖先而非引用陈旧物理地址，即使祖先被重排也绝不花屏；同时每个物理池按热瓦片占用率自适应调节全局采样 `residency_mip_bias`：

$$
b_{t+1} = \begin{cases} 0, & C = 0 \lor N_{\text{locked}} > 0.65 C \\ \operatorname{clamp}\!\left(b_t + 0.2 \cdot \left(\frac{N_{\text{vis}}}{C} - 0.95\right),\; 0,\; 4\right), & \text{otherwise} \end{cases}
$$

#### (B) RVT 脏区多 Mip 失效与祖先回退公式（[`virtual_texture/rvt.rs`](../../crates/engine-render-core/src/virtual_texture/rvt.rs)）
`RuntimeVirtualTexture` 复用同样的 $136\times 136$ 物理瓦片布局与页表条目编码。设世界空间覆盖原点 $\mathbf{o}_{xz} = (o_x, o_z)$、总跨度 $W > 0$，Mip 0 瓦片维度 $D_0 = \operatorname{next\_power\_of\_two}(\max(R_{\text{virt}} / 128, 1))$，总层级 $M = \lfloor \log_2 D_0 \rfloor + 1$，第 $m$ 层维度 $D_m = \max(D_0 \gg m, 1)$。

当发生地形雕刻、道路编辑或脚印/贴花写入的脏矩形 $[x_{\min}, x_{\max}] \times [z_{\min}, z_{\max}]$ 时，`invalidate_world_rect` 先归一化至 $[u_0, u_1] \times [v_0, v_1] \subseteq [0, 1]^2$：

$$
u_0 = \operatorname{clamp}\!\left(\frac{x_{\min} - o_x}{W}, 0, 1\right), \quad u_1 = \operatorname{clamp}\!\left(\frac{x_{\max} - o_x}{W}, 0, 1\right)
$$

（$v_0, v_1$ 对 $z$ 同理），对全部层级 $m \in \{0, \dots, M-1\}$ 失效所有重叠常驻瓦片：

$$
t_x \in \bigl[\operatorname{clamp}(\lfloor u_0 D_m \rfloor, 0, D_m - 1),\; \operatorname{clamp}(\lfloor u_1 D_m \rfloor, 0, D_m - 1)\bigr]
$$
并按“脏重烘优先 → `dirty_frame` 最久优先（防饥饿轮转老化）→ 粗 Mip 优先 → 反馈权重降序”在 `max_bakes_per_frame`（脏页积压时触发 $2\times$ 突发上限 32）限额内调度 GPU 烘焙；活跃脏页在 8 帧 `RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES` 窗口内保持页表映射原地重烘，冷门脏页直接回收槽位。完整 GPU 烘焙流水线与 4 类着色器消费详见 [系统性 RVT 技术手册](../rvt.md)。页表更新由粗到细递推，未常驻精细瓦片在 $O(1)$ 单次查表中自动回退到最近常驻祖先：
$$
\text{PT}[m, t_x, t_y] = \begin{cases}
\operatorname{pack}(p_x, p_y, m), & (m, t_x, t_y) \in \text{Resident} \\
\text{PT}\bigl[m + 1,\; t_x \gg 1,\; t_y \gg 1\bigr], & \text{otherwise}
\end{cases}
$$

### 3.7 时空蓝噪声 STBN 烘焙与物理相机曝光 $\text{EV}_{100}$ 公式

1. **STBN 时空蓝噪声烘焙**（[`lighting_luts/blue_noise.rs`](../../crates/engine-render-core/src/lighting_luts/blue_noise.rs)）：在构建期生成 $1024 \times 1024$ RGBA8 图集（$128 \times 128$ 空间周期块 × $8 \times 8 = 64$ 帧；RG 通道为 2D 向量序列，BA 通道为独立标量序列与每帧抖动，避免光源选择与光源表面采样相关）。每像素初始填入数字移位的 $(0, 6, 2)$ Sobol 网，随后执行 $8 \cdot (128^2 \cdot 64)$ 次局部能量下降交换，**仅允许在同一像素的 8 帧对齐八元组内互换**（严格保持 8 帧短窗口与 64 帧全周期的 1D/2D 分层不变性）。样本相似核与高斯时空权重为：
   $$
   g(d) = \exp\!\left(-\frac{1}{2}\left(\frac{d}{256 \cdot 0.12}\right)^2\right), \qquad
   K(\Delta u, \Delta v) = \operatorname{round}\!\left(512 \cdot \bigl(g(\Delta u) + g(\Delta v) + g(\Delta u)\,g(\Delta v)\bigr)\right)
   $$
   $$
   w_{\text{spatial}}(\Delta x, \Delta y) = \operatorname{round}\!\left(256 \exp\!\left(-\frac{\Delta x^2 + \Delta y^2}{2 \cdot 1.4^2}\right)\right)\ (\Delta x^2 + \Delta y^2 \le 10), \qquad
   w_{\text{temporal}}(\Delta t) = \operatorname{round}\!\left(512 \exp\!\left(-\frac{\Delta t^2}{50}\right)\right)\ (|\Delta t| \le 12)
   $$
   单元测试严格校验 4×4 空间和与 8 帧时间低频功率分别被压低至白噪声的 45% 与 40% 以下。

2. **物理相机曝光 $\text{EV}_{100}$ 公式**（[`exposure.rs`](../../crates/engine-render-core/src/exposure.rs)）：支持 `Auto`、`Fixed { gain_ev }` 与 `Physical { aperture, shutter_s, iso }` 三种模式。给定光圈值 $N > 0$、快门时间 $t > 0$（秒）与感光度 $S > 0$（ISO），标准曝光值与显示增益为：
   $$
   \text{EV}_{100} = \log_2\!\left(\frac{N^2}{t}\right) - \log_2\!\left(\frac{S}{100}\right) = 2\log_2 N - \log_2 t + \log_2 100 - \log_2 S
   $$
   $$
   \text{gain}_{\text{ev}} = -\text{EV}_{100} - \log_2(1.2), \qquad \text{gain}_{\text{ev}} \in [-32.0,\; +32.0]\text{ stops}
   $$
   其中常数 $1.2$ 来自 ISO 12232 饱和基准系数（线性曝光缩放系数为 $2^{\text{gain}_{\text{ev}}} = \frac{1}{1.2 \cdot 2^{\text{EV}_{100}}}$）。该增益仅作用于显示输出阶段，世界空间照明、GI、反射、TAA 与 Bloom 始终在物理线性辐射度下运行。

---

## 4. 运行时逻辑与执行流程

`RenderSystemGraph` 在渲染线程按拓扑编译顺序驱动每帧全部 16 个内建核心系统及所有注册的 `render-*` 特性系统，并最终经 `GpuSystemGraph::compile` 产出供 `RhiThread` 异步提交的 `RhiFramePacket`：

```mermaid
flowchart TD
    subgraph GameThread["游戏线程 (Game Thread)"]
        World["engine-world ECS / FastGeoPage / StaticScene"]
        Extract["ExtractionCache::extract (块版本复用 + LWC + Handoffs)"]
        Snap["Immutable RenderSnapshot"]
        World --> Extract --> Snap
    end

    subgraph RenderThread["渲染线程 (RenderSystemGraph)"]
        FB["FeedbackReceive (收回 N-2 反馈 & 已用位掩码)"]
        Asset["AssetChanges -> GeometryPool -> SurfacePool"]
        Upload["SkinUpload & LightUpload"]
        Inst["InstanceSync (1024m LWC 量化 + 128B 脏补丁 + 8x8x8 空间哈希 + RenderRequests 需求汇总)"]
        Pre["GeometryPrefetch (投影误差领先 20% 预取)"]
        View["ViewUniforms (GpuCamera / VSM / ViewHistory / QualityScale)"]
        Xfer["SceneTransfer -> TextureStreaming (SVT/RVT) & GeometryStreaming (FixupChunk)"]
        Ray["RayScene (NV CLAS SharedWind / KHR BLAS + FarFieldTlas)"]
        Bind["BindTargets (Dynamic TransientTargetPool + RenderBlackboard)"]
        Feat["Plugged render-* Feature Systems (通过 RenderContext & Blackboard 解耦录制)"]
        Out["FrameOutput (Readback + Feedback 拷贝)"]
        RDG["GpuSystemGraph::compile (四阶段: 死Pass裁剪 -> Fork/Join -> 瞬态别名 -> Barrier/Merge Lowering)"]

        FB --> Asset --> Inst
        Upload --> Inst
        Inst --> Pre --> View --> Xfer --> Bind
        Inst --> Ray --> Bind
        Bind --> Feat --> Out --> RDG
    end

    Snap -->|"跨帧通道交接"| RenderThread
    RDG -->|"RhiFramePacket (Multi-Queue Batches + DMA)"| RHI["engine-rhi-vulkan::RhiThread"]
```

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 向上游与向下游的核心契约

- **上游输入**：
  - `engine-core`（`EntityId`、`AssetId`、`SystemGraph`、`FrameTime`、`Trace`）；
  - `engine-assets`（网格/材质/纹理/Nanite Assembly/Paged DAG `.ndag` 与 SVT 格式定义）；
  - `engine-world`（只读 ECS 块、FastGeoPage、RepresentationIndex）；
  - `engine-jobs`（`WorkerPool` 并行任务池与 `IoPool` 异步 I/O 车道）；
  - `engine-rhi` 与 `engine-rhi-vulkan`（底层设备、缓冲/图像/管线池与 RHI 提交包）。
- **向下游 8 个 `render-*` 特性渲染包提供的统一托管接口**：
  - **`GpuSceneCache::clusters_active(&self) -> bool`**：统一判断当前帧是否激活虚拟几何簇 DAG + Mesh Shader 管线；
  - **`RenderContext::read_exposure(&self, rdg, buffers) -> Result<u64>`**：自动登记自动曝光缓冲读依赖并返回 BDA（手动曝光返回 `0`），使光照、大气、特效与后处理无需互相引用曝光状态类型；
  - **`PipelineRegistry`**（`compile_compute_batch` / `compile_compute` / `compile_graphics_batch`）：各 `render-*` 包按需并行编译并持久化缓存本包管线；
  - **`FeatureStorage`**（`get_or_init` / `get_or_init_extent` / `retire_extent_dependent`）：类型安全的 `TypeMap` 托管各特性自有持久及分辨率相关 GPU 资源，窗口缩放时自动经 `DeferredDeletionQueue` 退休；
  - **`RenderBlackboard` & `signals.rs` & `RenderRequests`**：强类型命名黑板、跨特性共享信号句柄与加性资源需求声明。

### 5.2 CI 依赖边界守卫

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)：
1. **`engine-render-core` 零反向依赖 `render-*`**：`engine-render-core` 绝不允许依赖任何 `render-*` 包或 `scene-*` 包；
2. **`render-*` 零互依赖**：`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`、`render-ngx` 之间严禁互相导入，仅允许依赖 `engine-render-core` 与 `engine-rhi` 并在 `engine-runtime` 中装配；
3. **`engine-world` 隔离执行器**：`engine-world` 禁止依赖 `engine-render-core`；
4. **`engine-rhi` 零 `ash`**：所有抽象句柄契约下沉至 `engine-rhi`。

---

## 6. 验证命令与测试覆盖

### 6.1 单元测试与模块边界验证命令

```powershell
# 运行 engine-render-core 全部单元与集成测试
cargo test -p engine-render-core

# 定向运行核心算法测试套件
cargo test -p engine-render-core spatial_culling::tests
cargo test -p engine-render-core ray_scene::khr_blas::tests
cargo test -p engine-render-core ray_scene::wind::tests
cargo test -p engine-render-core ray_scene::tests
cargo test -p engine-render-core rdg::transient::tests
cargo test -p engine-render-core rdg::validation::tests
cargo test -p engine-render-core rdg::tests
cargo test -p engine-render-core geometry_streaming::tests
cargo test -p engine-render-core tessellation::tests
cargo test -p engine-render-core virtual_texture::rvt::tests
cargo test -p engine-render-core virtual_texture::tests
cargo test -p engine-render-core exposure::tests
cargo test -p engine-render-core lighting_luts::tests
cargo test -p engine-render-core pipeline_registry::tests
cargo test -p engine-render-core paging::tests
cargo test -p engine-render-core history::tests

# 验证工作区跨模块 CI 依赖边界
cargo test -p engine-runtime --test module_boundaries
```

### 6.2 RTX 5070 真机全链路实测数据

在 NVIDIA RTX 5070 真机上启用全套 `engine-render-core`（LWC 增量提取 + 虚拟几何 `.ndag` 流送 + SVT 虚拟纹理 + NV CLAS 共享模板光追 + RDG 四阶段自动同步与瞬态装箱 + 物理曝光）并配合 `ResourceValidation` 全量代次审计实测结果如下：

| 实测场景 | 平均帧率 | `ResourceValidation` 故障数 | Sync2 物理屏障压缩 |
| :--- | :---: | :---: | :---: |
| `scene-afterlight`（Afterlight） | **92.2 FPS** | `faults: 0` | `386 -> 195`（**-49.5%**） |
| `scene-kovir`（Kovir） | **126.5 FPS** | `faults: 0` | `345 -> 181`（**-47.5%**） |
