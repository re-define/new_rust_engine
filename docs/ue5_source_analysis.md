# Unreal Engine 5.7+（`ue5-main` 5.10）全引擎十五大核心子系统逻辑、算法与 `new_rust_engine` 深度对比总览

> 本文档系列基于 **Unreal Engine `ue5-main`（版本标识 `5.10.0`）** 完整源码与 **`new_rust_engine`**（Rust 2024 + Vulkan 1.3 + Slang，**19 个解耦核心/渲染 Crate + 1 个 Studio 应用**）当前落地实现交叉验证撰写。全系列**以系统架构、核心算法、状态机、数学公式与多线程/GPU 调度逻辑为核心**，避免堆砌样板代码，全面覆盖渲染、几何、材质、贴图、光照、后处理、RDG、Vulkan RHI、大世界流式、任务调度、物理、动画、移动、PCG 与编辑器 UI 十五大子系统。另可参阅 [架构级通用化重构进度日志](refactor_progress.md)。

---

## 一、十五大专题文档全索引（覆盖 `new_rust_engine` 全部 19 个库 Crate + Studio 应用）

| 序号 | 子系统专题 | UE 5.7+（`ue5-main`）核心算法与设计逻辑 | `new_rust_engine` 对照模块 | 专题文档 |
| :---: | :--- | :--- | :--- | :--- |
| **01** | **材质系统（Material）** | 双翻译器（`HLSLTranslator` + `MIR`）、Preshader VM、**Substrate**（Belcour 2018 统计光瓣叠层与自适应 `MaterialTextureArray`）、Nanite 分桶、**MaterialCache**、PBR/GGX/解析透视偏导 | `render-material`、`engine-assets`、`material_bin_*`、`material_resolve.slang` | [01_material_system.md](ue5_analysis/01_material_system.md) |
| **02** | **贴图与虚拟纹理（Texture & VT）** | 三层 Cooked BulkData + Oodle RDO、SIMD Mip 流式、**SVT**（四叉树页表 / 祖先回退 / 最小堆 LRU / 3-Pass GPU 哈希反馈）、**RVT** + UAV 实时 BCn 压缩 | `engine-assets/bcn`、`virtual_texture.rs`、`streaming.rs`、`virtual_texture.slang` | [02_texture_and_vt_system.md](ue5_analysis/02_texture_and_vt_system.md) |
| **03** | **程序化内容生成（PCG）** | 静态+CNF 动态图编译、5 ms 时间片并发、`UPCGPointArrayData` SoA 单值压缩与 COW、`RuntimeGenScheduler` 多级网格、**GPU Compute PCG 直写 `GPUScene`** | `engine-procgen`（`foliage` / `geology` / `baker` / `biome`）、`assembly.rs` | [03_pcg_system.md](ue5_analysis/03_pcg_system.md) |
| **04** | **UAF 动画系统** | `FUAFAnimNode` + `FUAFAnimOp` + `ValueRuntime`、RigVM、**PoseSearch PCA + KD-Tree 剪枝**、**Cubic Hermite 惯性化 & ISPC Dead Blending**、**Sync-Space SkewWarp**、`MoverAnimNext` | `engine-uaf`（`traits` / `motion_bank` / `warping`） | [04_uaf_animation_system.md](ue5_analysis/04_uaf_animation_system.md) |
| **05** | **Chaos 物理系统** | 9 类 `FPBDRigidsSOAs`、增量无锁 Marshalling、隐式陀螺力矩、4-Wide SIMD `TAABBTree`、GJK/EPA、**PBD/XPBD + Split Impulse + Shock Propagation + 局部岛休眠**、气泡回滚 | `engine-physics`（`backend` / `rapier_backend` / `thread`） | [05_chaos_physics_system.md](ue5_analysis/05_chaos_physics_system.md) |
| **06** | **光照与阴影系统（Lighting / VSM / Lumen）** | `64×64×32` Froxel LightGrid + 3D `WorldLightGrid` + Heitz LTC、**MegaLights**（分层 RIS + 128-bit 可见性哈希）、双切片 **VSM & SMRT**、**Lumen**（Surface/World Cache + Probes + Radiance Cache） | `render-shadow`、`render-lighting`、`engine-world/light`、`lighting_luts.rs` | [06_lighting_system.md](ue5_analysis/06_lighting_system.md) |
| **07** | **Nanite 体素化、SGGX 与骨骼蒙皮** | 统一混合三角+体素 DAG、**13 轴 SAT + LOD-0 3D CSR `MeshRayGrid` 盒内裁剪光追**、`TSGGX` Jacobi 特征分解 + Crofton `CoverageHeap`、`4×4×4` 砖 `ReverseBrickBits`、**`BRICK_TRACE_WORK_REDISTRIBUTION`** 波级重分配、12 骨骼 Nanite Skinning | `dag_bvh.rs`、`sggx.rs`、`foliage.rs`、`brick_soft_rast.slang`、`brick_mesh.slang` | [07_nanite_voxelization_and_skinning.md](ue5_analysis/07_nanite_voxelization_and_skinning.md) |
| **08** | **几何与 GPUScene 系统** | 24B 拆分 SOA 顶点、48B 分块 SOA `FGPUScene` 脏散射、**3 层投机自适应扇出（已废除持久线程）**、比特流 + `FFixupChunk` GPU 转码、零展平 Assemblies、SW 亚像素光栅与两阶段 Tessellation | `render-geometry`、`gpu_scene.rs`、`clod.rs`、`cluster_*.slang` | [08_geometry_system.md](ue5_analysis/08_geometry_system.md) |
| **09** | **RDG 渲染依赖图编译器** | 线性 Arena + 着色器反射自动建图、Per-Subresource 增量死 Pass 剔除、前瞻状态合并、`SkipBarrier` UAV 重叠、**128 MB 放置堆 / 64 KB 虚拟页池动态瞬态别名**、单调 Async Compute Fork/Join、4 级并行执行与 RenderPass 合并 | `engine-render-core/rdg.rs`、`blackboard.rs`、`gpu_scene.rs`（4 瞬态堆）、`render_thread.rs` | [09_rdg_compiler.md](ue5_analysis/09_rdg_compiler.md) |
| **10** | **Vulkan RHI、并行录制与 Bindless** | `Dispatch/Translate/Submit` 三管线 + `Submit/Interrupt` 双高优线程、Dynamic Rendering **`SUSPENDING/RESUMING` Primary 并行录制**、**`VK_EXT_descriptor_buffer` / `descriptor_heap`**、3 级定制显存分配器 + Sparse、磁盘/分块 `VkPipelineCache` + GPL/`shader_object` | `engine-rhi-vulkan`（`device` / `rhi_thread` / `commands` / `resources` / `swapchain`）、`build.rs` | [10_vulkan_rhi_and_bindless.md](ue5_analysis/10_vulkan_rhi_and_bindless.md) |
| **11** | **World Partition、ECS、LWC 与资产 IO** | `UWorldPartitionRuntimeHashSet` 多网格 + Hilbert R-Tree + DataLayers + 5 帧 HLOD 预热、`MassEntity` 128 KiB 动态 SoA + `SparseElements`、全链路 fp64 + `20.97 km` Tile-Offset / Double-Float LWC、**ZenLoader + `.utoc`/`.ucas` 完美哈希 IO**、增量 `FSceneProxy` | `engine-core`（`arena` / `handles` / `tags`）、`engine-world`（`world` / `block_soa` / `streaming`）、`engine-assets`（`registry` / `io_service`）、`snapshot.rs` | [11_world_partition_ecs_and_io.md](ue5_analysis/11_world_partition_ecs_and_io.md) |
| **12** | **多线程流水线与 Task System** | `FFrameEndSync` 三级同步深度、`FRenderCommandPipe` 并行命令批、`LowLevelTasks::FScheduler`（128 B 对齐三态窃取环 + 5 级优先级 + 无锁 64-bit `FWaitingQueue` + 2× 超额订阅）、`FTaskBase` 单原子双态计数 + 深度回撤 + 无锁 `FPipe`、`ETickingGroup` 物理重叠 | `engine-jobs`（`pool` / `triple_buffer`）、`engine-runtime`（`runtime` / `render_thread` / `telemetry`） | [12_threading_and_task_system.md](ue5_analysis/12_threading_and_task_system.md) |
| **13** | **Mover 2.0 与 ChaosMover 角色移动** | 不可变 `TickStart -> TickEnd`、`FMovementRecord` 相关性速度保真、**子步时间退还 FSM**、4 态 `FMovementMixer`（`Priority → StartTime` 仲裁 + `OverrideAllExceptVerticalVelocity`）、双 MTD 脱困 + **2 墙折缝滑行** + 事务性 3 阶段 Step-Up + 平底双盒探地、ChaosMover 双体 `FCharacterGroundConstraint`、阴影槽预测与双后端回滚 | `engine-mover`（`mover` / `modes` / `layered`）、`runtime.rs`、`rapier_backend.rs` | [13_mover_system.md](ue5_analysis/13_mover_system.md) |
| **14** | **后处理、降噪与体积雾/大气** | 电影级顺序（**10-Pass TSR** `DilateVelocity` / `PrevAtomic` 视差解遮挡 / SMCS 互毁 / Moire 追踪 / History Resurrection → 双桶 64-Bin 曝光 → 6 级高斯/FFT Bloom → **32³/64³ 缓存 ACES LUT** + HDR 边掩码锐化 + 三角抖动）、6 阶段 SSD 时空方差降噪、**3D Halton 时域重投影 Froxel 体积雾** + 5-LUT `SkyAtmosphere` | `render-post`、`render-denoise`、`render-effects`、`post_taa_aces.slang`、`auto_exposure.slang`、`bloom_pass.slang`、`denoise_atrous.slang`、`volumetric_fog.slang`、`sky_*.slang` | [14_postprocess_denoise_and_atmosphere.md](ue5_analysis/14_postprocess_denoise_and_atmosphere.md) |
| **15** | **编辑器 UI（Slate vs gpui）与视口集成** | 保留模式 `SWidget` + FastPath 顶点缓存 + 同 RHI/RDG 合成、`FSceneViewport` 离屏贴片、`SWorldPartitionEditorGrid2D` 无限缩放画布 + 俯视底图 + `SDetailsView` 反射编辑、`FEngineShowFlags` + 双影无锁 `IConsoleVariable` + `FStatUnitData` 200 帧剖析 | `engine-ui`（`studio.rs` / `viewport.rs`）、`citadel-studio/src/main.rs`、`telemetry.rs` | [15_ui_editor_and_viewport.md](ue5_analysis/15_ui_editor_and_viewport.md) |

---

## 二、全引擎端到端数据流与多线程协作全景

```mermaid
flowchart TB
    subgraph UILayer["UI 与工具层 (OS Main Thread)"]
        UI["gpui Studio (engine-ui)\nWorld Partition 2D/列表可视化 + 实体检查 + 实时开关"]
    end

    subgraph GameLayer["仿真与大世界层 (GameThread + engine-game-worker + PhysicsThread)"]
        WP["World Partition (engine-world)\n4 态距离环 + 64 KiB Arena SoA + O(1) 跨块迁移"]
        MOV["Mover 2.0 (engine-mover)\n模式/分层移动 + 胶囊扫掠 + 轨迹预测"]
        UAF["UAF 动画 (engine-uaf)\nPCA KD-Tree Motion Matching + Cubic Hermite + SkewWarp + 2-Bone IK"]
        PHY["PhysicsThread (engine-physics)\nRapier3D 1/60s 固定步长 + 128m/256m LWC 浮动原点 + 双缓冲只读快照"]
        PCG["程序化内容与资产 (engine-procgen / engine-assets)\n3D 植物/Voronoi/Assemblies + NDAG v10 自包含几何页 + BC7/BC5 .vtex v2"]
        WP --> MOV --> UAF
        PHY <-->|"无锁 Arc<QuerySnapshot> / ActiveSim 联动"| MOV
        PCG -.->|"AssetHandle 句柄解耦"| WP
    end

    subgraph RenderLayer["渲染编排层 (RenderThread + engine-render-worker)"]
        SNAP["不可变 RenderSnapshot -> GpuSceneCache\n1024m LWC 原点 + 真持久槽位 112B 脏散射 + GPU 零展平装配体 + NDAG v10 簇页流式 (32 MiB 根池 + 256 MiB 流式池) + 3 池压缩 2D SVT (1088 瓦片)"]
        RDG["UE 5.7 级 RDG 编译器 (rdg.rs)\n双路死 Pass 剔除 + AsyncCompute 提升 + 4 物理别名堆 (省 60.62 MiB)\n+ Per-Mip + Read->Read 消除 (159/f) + UAV Overlap + 6 Split Events"]
        SNAP --> RDG
    end

    subgraph RHILayer["Vulkan 1.3 RHI 与 GPU 多队列执行 (RhiThread)"]
        RHI["RhiThread (rhi_thread.rs)\n纯 vkQueueSubmit2 + 4 路 Timeline Semaphore"]
        QX["Dedicated Transfer: 64 MiB 单调环形缓冲 -> GPUScene / BC7/BC5 SVT / 页表 异步 DMA"]
        QG["Graphics: Vis64 (HW Mesh + SW MicroTri + SW SGGX Brick) -> 6x 特化材质分桶 -> Shadow/VSM -> Lighting -> Denoise -> VolFog -> TAA -> Exposure -> 6-Mip Bloom -> ACES"]
        QC["Dedicated AsyncCompute (9 Pass 硬件重叠): Sky 4-LUT + SkyLight SH/IBL + HZB GTAO + Clustered LightGrid"]
        RHI --> QX
        RHI --> QG
        RHI --> QC
        QC <-->|"fork_timeline / compute_timeline"| QG
    end

    UI <-->|"无锁 TripleBuffer + bounded(512) Input"| WP
    WP -->|"1 帧 GT||RT 重叠"| SNAP
    RDG -->|"bounded(6) RhiFramePacket"| RHI
    QG -.->|"N-2 零停顿反馈 (Hi-Z/SVT/VSM/ClusterStats)"| SNAP
```

---

## 三、`ue5-main` 跨模块演进的五大共同工程哲学

纵观上述十五大子系统，UE 5.7+ → UE6 的底层演进高度收敛于五条统一设计主线：
1. **全面 SoA + Copy-On-Write + 单值/位压缩布局**：Chaos `FPBDRigidsSOAs`、MassEntity 128 KiB SoA + `SparseElements`、PCG `UPCGPointArrayData`、UAF `FLODPose` SoA、Substrate 自适应 8B~变长 BSDF 流，一切围绕缓存行效率与零堆碎片展开。
2. **彻底消灭锁步边界与队列化异步**：`FFrameEndSync` 三级重叠、`FRenderCommandPipe`、`RHISubmissionThread + RHIInterruptThread`（`WAIT_ANY`）、Chaos 增量 Marshalling、ZenLoader 9 阶段异步 IO DAG、`UE::Tasks::FPipe` 取代重型专用 OS 线程。
3. **重计算全面下沉 GPU 并形成零回读闭环**：Nanite 3 层投机扇出 + SW 光栅、GPU Compute PCG 直写 `GPUScene`、3-Pass GPU 哈希 SVT 反馈压缩、UAV 实时 BCn 压缩、VSM 脏页直栅与 10-Pass TSR，CPU 仅做高层决策与脏增量推送。
4. **逻辑与物理资源解耦 + 延迟按需物化**：RDG 逻辑描述符 → 动态瞬态显存堆/64 KB 虚拟页池别名；`UWorldPartitionRuntimeHashSet` 多网格 + 5 帧 HLOD 预热；`VK_EXT_descriptor_buffer` / `VK_EXT_graphics_pipeline_library` 彻底消灭驱动态切换与编译卡顿。
5. **确定性与网络回滚成为一等公民**：Mover 2.0 不可变子步时间退还 + `TRollbackCircularBuffer` + ChaosMover 气泡回滚 + `MoverAnimNext` 动画快照同步，首次打通“物理 + 移动 + 动画”的全确定性回滚闭环。

---

## 四、十五大子系统全景对照矩阵（UE 5.7+ vs `new_rust_engine` @ `d54986f`）

| 序号 | 子系统 | UE 5.7+ 核心水位 | `new_rust_engine` 当前落地水位 | 对齐度与核心差距 |
| :---: | :--- | :--- | :--- | :--- |
| **01** | **材质** | 节点图 + `MIR` + Preshader VM + Substrate 多瓣 + `MaterialCache` | **通用数据驱动重构已落地**：16 B/px 瘦身 GBuffer、4-bit `ShadingMask`、6× 编译期特化低 VGPR PSO、112B 脏追踪 `GpuOnly` 材质表（`MaterialFlags` + `custom_vec0/1`）、每帧双缓冲 128B `GpuWorldSurfaceParams`（零场景/瀑布/色板特化） | **高**（Vis64 像素级特化分桶、数据驱动解耦与带宽瘦身齐平）。P2：Substrate-Lite 双瓣与运行时图编译。 |
| **02** | **贴图与 VT** | Oodle RDO + SIMD 流式 + SVT/RVT/Adaptive VT + UAV 实时 BCn | **真实 3 池压缩 SVT 已落地**：纯 Rust BC7/BC5 + `.vtex` v2 预压缩分块缓存、专用 Transfer 合法异步 DMA、3 格式分离 2D 物理图集（576 `BC7_SRGB` + 256 `BC5` + 256 `BC7_UNORM` = **1,088 瓦片 / 19.20 MiB**，4px 边框）+ 无冲突 `GpuOnly` 祖先回退页表 + 锁定根瓦片 + `O(log N)` LRU + 动态 `MipBias` + 全槽位 26-bit GPU 哈希反馈 + `DeferredDeletionQueue` / `BindlessHeap` 回收 | **高**（真实压缩 2D SVT 闭环完备，SyncVal 0 冒险）。P2：`.vtex` 逐瓦片异步磁盘流读、地形 RVT 与 UAV 压缩。 |
| **03** | **PCG** | 编译型 DAG + 5 ms 时间片 + SoA 点云 + 多级网格运行时流式 + GPU PCG | 纯 Rust 3D 植物/Voronoi/Nanite Assembly/规则生态分布；64 KiB 分块流式 + World Partition 可视化 | **中**。P2：修复 `biome.rs` 空间哈希、按需懒生成调度器、SoA 点云与 GPU PCG。 |
| **04** | **UAF 动画** | `FUAFAnimNode`/`AnimOp` + RigVM + PoseSearch PCA KD-Tree + Cubic Hermite/Dead Blend + Sync-Space SkewWarp | **P0+P1 已落地**：零堆分配 `SkeletonBankBinding`（通用语义腿骨解析 + 绑定姿态真实腿长推导）、过滤式 24D→6D PCA KD-Tree + `PoseReselectHistory` + Runway 防护、C1 Cubic Hermite 惯性化、`ToRootSyncSpace` SkewWarp、`BoneMask` + `MirrorBoneTable`、2-Bone 脚锁 IK | **高**。P2：轻量字节码图节点与确定性回滚状态同步。 |
| **05** | **Chaos 物理** | 9 类 SoA + 增量 Marshalling + fp64 + SIMD `TAABBTree` + 局部岛休眠 + 气泡回滚 | **P0+P1 已落地**：Rapier3D 独立线程 + 双缓冲只读 `Arc<RapierQuerySnapshot>`、128m/256m LWC 浮动原点、7 类形状（含 `ConvexHull`/`TriMesh`/`HeightField`/`Compound`）、层掩码 + 通用 `TriggerZone`、按速 CCD、`1/60s` 固定步长与 `ActiveSim` 联动 | **高**。P2：消费 `interpolation_alpha` 做视觉插值、物理驱动角色地面约束与回放调试。 |
| **06** | **光照与阴影** | LightGrid + LTC + **MegaLights** + 双切片直栅 VSM/SMRT + **Lumen** | **P0+P1 已落地**：`2048×4096` 双切片动静 VSM + 显式 `INST_FLAG_VSM_STATIC_SKIN` 失效 + 间接脏页 + 统一 BVH8 近/远混合阴影 + 跨页 SMRT + HZB 接触影（全 `f64` LWC 精度、显式 `casts_shadows` 主光源）、`16×10×24` Clustered LightGrid + 64² Heitz LTC、半分辨率 HZB GTAO（无虚假 Hi-Z 依赖）+ Bent Normal、双缓冲 64B `GpuAtmosphereParams` + 4-LUT `SkyAtmosphere` + 实时 SkyLight SH/IBL | **高**（直接光/VSM/GTAO/大气齐平）。P2：HZB SSR/SSGI、世界辐射缓存与轻量化 MegaLights。 |
| **07** | **Nanite 体素与蒙皮** | 混合 DAG + 13 轴 SAT + LOD-0 `MeshRayGrid` + `TSGGX` + Crofton `CoverageHeap` + `BRICK_TRACE_WORK_REDISTRIBUTION` + Nanite Skinning | **`NDAG` v10 全栈对齐落地**：精确 13 轴 SAT + 全层 LOD-0 3D CSR `MeshRayGrid` + `RayBackUp=0` 盒内 16 光线 + Crofton `CoverageHeap` + 离散命中 UV + 体素/三角簇统一打包进自包含流式页 + UE 5.7 波级工作重分配 + 12 骨骼双帧蒙皮 + GPU 零展平装配体正交化父骨，53.4 亿源面 1080p **58.7–59.7 FPS**、静止闪烁 **0.02%** | **极高**（核心算法与反膨胀几何保真度高度对齐 UE 5.7）。 |
| **08** | **几何与 GPUScene** | 24B SOA 顶点 + 48B 分块 SOA `FGPUScene` + 3 层投机自适应扇出 + GPU 比特流转码 + Assemblies + Tessellation | **P2 簇页级流式与零展平装配体已落地**：真持久 `EntityId -> slot` + `TOMBSTONE` 空闲表 `GpuOnly` GPUScene（112B `GpuDrawInstance` + 24B 精简顶点 + 8B 可选蒙皮 + 显式 `MeshFlags`）、`NDAG` v10 自包含 64/128 KiB 页 + `FFixupChunk` + GPU 反馈按需流式（DAG 网格零整资产顶点/索引显存）、GPU 原生零展平 `AssemblyTransforms`（正交化双帧父骨）、1–8 层自适应 BVH8 + 节点级双趟 Hi-Z + 通用 $O(1)$ 根组早停 + 统一 BVH8 主/影混合遍历、保守屏幕范围路由 SW 微三角 & 体素光栅 | **高**。P3：簇内比特流量化 + `TranscodePageToGPU`、流式质量缩放、两阶段 Tessellation。 |
| **09** | **RDG 编译器** | 线性 Arena + 着色器反射 + 动态 128 MB 堆/64 KB 页池别名 + 声明序单调 AsyncCompute + 4 级并行 | **UE 5.7 级 RDG 已落地（4 处边界全部修补）**：一等 `RdgBufferId`（**33→0** 手写屏障）、精确 Vulkan 1.3 内存模型 Read→Read 消除（**159 次/帧**）、`ComputeAtomicOverlap`、Per-Mip 6 级 Bloom、4 物理堆瞬态别名（实省 **60.62 MiB**）、**自动 Pass 提升 AsyncCompute（9 Pass / 4 Batches）**、6 个 GPU-Only Split Events、RenderPass 合并、**三场景 Core+Sync Validation 0 错误 / 0 同步冒险** | **高**（在自动 Pass 提升与纯 Vulkan 1.3 Split Events 上有独特优势）。P2：动态图/缓冲别名分配器与延迟录制。 |
| **10** | **Vulkan RHI** | 5 段流水线（Translate/Submit/Interrupt）+ `SUSPENDING/RESUMING` Primary + `descriptor_buffer`/`heap` + 磁盘/GPL PSO | 纯 Vulkan 1.3 `vkQueueSubmit2`（零 `VkFence`）+ 4 路 Timeline + 专用 Transfer（合法布局分流 + 单调 64-bit 64 MiB 环形缓冲）& AsyncCompute 队列 + Worker 并行 `SecondaryRecorder` + `descriptor_indexing` + BDA + `DeferredDeletionQueue` / `BindlessHeap` 回收 + 无阻塞 `AtomicU64` 缩放与 100 ms 超时防死锁 | **中高**（现代 Sync2/Transfer/防死锁缩放极干净，SyncVal 0 冒险）。P2：磁盘 `VkPipelineCache`、GPU 时间戳/DebugUtils、`SUSPENDING/RESUMING` Primary、`descriptor_buffer`、`maintenance9`。 |
| **11** | **World Partition / ECS / IO** | `RuntimeHashSet` 多网格 Hilbert R-Tree + DataLayers + 5 帧 HLOD 预热 + `MassEntity` + 全 fp64 + ZenLoader `.utoc`/`.ucas` | 预分配 128 MiB 64 KiB Arena SoA（93.1% 利用率、零碎片）+ $O(1)$ 跨块迁移 + 集中驻留标签管理 + 4 态距离环 + 通用 `bone_attachments` + 3 层混合 LWC + 优先堆 `DiskIoService` | **中高**。P2：异步磁盘 `.wchunk`/`.ndag`/`.vtex` 按页流读、多网格/DataLayers/预热帧、多原型紧凑块。 |
| **12** | **多线程与 Task System** | `FFrameEndSync` 三级同步 + 128 B 三态窃取环 + 5 级优先级 + 无锁 `FWaitingQueue` + 深度回撤 + `FPipe` + `ETickingGroup` | 五独立 OS 线程 + 不可变 `RenderSnapshot` + 1 帧 GT‖RT 重叠 + `MAX_FRAMES_IN_FLIGHT=2` + 无锁 `TripleBuffer` + `crossbeam_deque` `WorkerPool` | **中高**。P2：TLS 本地入队 + 无锁 `EventCount` + 5 级防优先级反转 + 动态 `parallel_for` + `TaskPipe` 与帧剖析器。 |
| **13** | **Mover 2.0** | 不可变子步时间退还 FSM + 4 态优先级 `FMovementMixer` + 双 MTD/2 墙折缝/事务 Step-Up/平底探地 + `ChaosMover` + 阴影槽预测与双后端回滚 | `MoverComponent` + `Walking/Falling/Vaulting` + `Dash/Knockback/RootMotionWarp` + 无锁 `RapierQuerySnapshot` 胶囊扫掠 + 3 点轨迹预测与 UAF 联动 | **中**。P2：二次滑行扫掠/MTD/Step-Up/平底探地（最优先）、子步时间退还不可变 FSM、可序列化优先级分层移动、固定步长环形回滚与模式驱动轨迹预测。 |
| **14** | **后处理、降噪与大气** | 10-Pass TSR + 双桶曝光 + 高斯/FFT Bloom + 32³/64³ ACES LUT + 6 阶段时空 SSD + 3D 时域重投影体积雾 | **P0+P1 已落地**：正确 UE 顺序 `TAA(LinearToGCS) → 64-Bin 真实 dt 曝光 → 单图 6-Mip Karis/Dual-Kawase Bloom → Post-TAA CAS + ACES` + 显式 `CAMERA_FLAG_RESET_HISTORY`、单趟 3×3 À-Trous、`160×90×64` VSM/LightGrid 体积雾（位精确整数格点 `vnoise3`）+ 双缓冲 `GpuAtmosphereParams` + AsyncCompute 4-LUT 大气/IBL | **中高**（顺序与稳定度优秀）。P2：体积雾 3D 时域重投影 + `ConservativeDepth`、`32³` AsyncCompute Grading LUT、`DilateVelocity` 多趟 TSR、真时空 SVGF/ReLAX 降噪。 |
| **15** | **编辑器 UI 与视口** | Slate 保留快路径 + 同 RHI/RDG 合成 + `SWorldPartitionEditorGrid2D` 无限画布 + `SDetailsView` 反射编辑 + `IConsoleVariable` + 200 帧统计 | `gpui 0.2.2` 彻底线程隔离 + 无锁 `TripleBuffer` 遥测 + 无焦点 `WS_POPUP` 零死锁缩放 + 实时 4 态 World Partition 2D/列表与实体下钻检查器 | **中高**（线程隔离与实时 4 态流式可视化出色）。P2：Vulkan/DXGI 共享纹理去浮窗、基于 `vis64_buf` 零额外 Pass 3D 拾取、双影 CVar 控制台与 200 帧 GPU Pass 剖析图。 |

---

## 五、全引擎下一阶段（P2）高 ROI 联合演进路线图

在 **P0 + P1 + 通用化重构（真实 3 池 BC7/BC5 SVT + 零特化数据驱动材质/大气 + 真持久 GPUScene + UE 5.7 级 RDG）+ 几何 P2（`NDAG` v10 簇页级按需流式 + GPU 原生零展平 Nanite Assemblies）** 全部落地并实测达到 **Kovir 58.7–59.7 FPS（53.4 亿源三角/帧） / Skybridge 107.9–119.7 FPS / Citadel 101.2–112.4 FPS（三场景 Core + Sync Validation 0 校验消息）** 的基础上，下一阶段按投入产出比（ROI）推荐分三波推进：

1. **Wave 1 — 基础设施与 CPU/GPU 剖析**：
   - **Vulkan RHI 基础设施**：磁盘 `VkPipelineCache` + 启动期并行 PSO 编译 + `VK_QUERY_TYPE_TIMESTAMP` GPU Pass 剖析 + `VK_EXT_debug_utils` 命名标注；
   - **物理插值与无锁任务队列**：消费物理 `interpolation_alpha` 消除高频帧微抖；`WorkerPool` 升级 TLS 本地入队、无锁 `EventCount`、5 级防优先级反转车道与动态 `parallel_for`，并行化 Mover 更新。
2. **Wave 2 — 体感、画质与真异步磁盘流式**：
   - **Mover 2.0 几何鲁棒性与子步 FSM**：双 MTD 脱困 + 2 墙折缝二次扫掠 + 事务性 3 阶段 Step-Up + 平底双盒地面探测 + 可序列化优先级分层移动 + 真实模式驱动轨迹预测；
   - **后处理与体积雾升级**：Froxel 体积雾 3D Halton 时域重投影 + `ConservativeDepth` 防穿墙；`32³` AsyncCompute Color Grading / ACES LUT + 三角抖动；单趟 À-Trous 升级为 3 趟倍增时空 SVGF/ReLAX；
   - **真异步全磁盘流式**：`.ndag` 簇页（`FFixupChunk`）已接通 `DiskIoService` + 专用 Transfer DMA；继续接通 `.wchunk` / `.vtex` 逐瓦片异步流读，补齐多网格、DataLayers 与 HLOD 预热帧。
3. **Wave 3 — 次世代特性与完整编辑器闭环**：
   - **渲染前沿**：Substrate-Lite 双瓣材质与地形 RVT/MaterialCache、簇内比特流压缩与流式质量缩放、多趟 TSR（`DilateVelocity` + `PrevAtomic` 解遮挡 + 超分）、HZB SSR/SSGI 与世界辐射缓存、轻量化 MegaLights、`VK_EXT_descriptor_buffer` + `SUSPENDING/RESUMING` 多线程 Primary 录制；
   - **编辑器与创作闭环**：Vulkan/DXGI 共享纹理融入 `gpui` 画布、基于 `vis64_buf` 的零额外 Pass 3D 拾取与变换 Gizmo、双影无锁 CVar 调试视图（Vis64/Meshlet/VSM/Hi-Z）、200 帧 RDG GPU Pass 剖析图与 `gpui::canvas` 可缩放世界地图。
