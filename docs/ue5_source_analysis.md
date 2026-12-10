# Unreal Engine 5.7+（`ue5-main`）八大核心子系统源码级剖析、核心算法与 `new_rust_engine` 深度对比

> 本文档系列直接基于 **Unreal Engine `ue5-main`（版本标识 `5.10.0`）** 完整 C++/HLSL 源码与 **`new_rust_engine`**（Rust 2024 + Vulkan 1.3 + Slang）当前实现逐行交叉验证撰写。所有类名、数据结构、着色器入口、管线阶段与源码路径均来自真实代码库，力求清晰揭示工业级 AAA 引擎的底层工程哲学、`ue5-main` 的最新演进方向，以及 `new_rust_engine` 现阶段的优势、真实短板与高 ROI 演进路线。

---

## 目录与专题文档导航

| 序号 | 子系统专题 | UE5 源码核心焦点 | `new_rust_engine` 对照模块 | 文档入口 |
| :---: | :--- | :--- | :--- | :--- |
| **01** | **材质系统（Material + 计算与视觉表现）** | `UMaterial` / `MIC` / `MID`、双翻译器（`FHLSLMaterialTranslator` + 新一代 `MIR::FModule`）、Preshader VM、**Substrate**（Belcour 2018 统计光瓣叠层与自适应 `MaterialTextureArray`）、Nanite 分桶、**MaterialCache**、PBR/GGX/Specular AA 与解析透视重心偏导数学 | `engine-assets`、`engine-render-core`、`render-material`、`material_bin_*`、`material_resolve.slang`、`lighting_direct.slang` | [01_material_system.md](ue5_analysis/01_material_system.md) |
| **02** | **贴图与虚拟纹理（Texture & VT）** | `UStreamableRenderAsset` / `FTexturePlatformData` 三层 BulkData + Oodle RDO、`FRenderAssetStreamingManager` SIMD 启发式与 PRT/Async 更新、**SVT**（`FVirtualTextureSystem` / 四叉树页表 / 祖先回退 / 最小堆 LRU / 3-Pass GPU 反馈压缩）、**RVT** + `VirtualTextureCompress.usf`、Adaptive VT | `engine-assets`、`VirtualTextureSystem`、`BindlessHeap`、`GpuVirtualPageStreamer`、`DiskIoService`、`virtual_texture.slang` | [02_texture_and_vt_system.md](ue5_analysis/02_texture_and_vt_system.md) |
| **03** | **程序化内容生成（PCG）** | `UPCGGraph` / `FPCGGraphCompiler`（静态+CNF动态裁剪 / HiGen `GridLinkage`）、`FPCGGraphExecutor` 时间片并发、`UPCGPointArrayData` SoA 单值压缩与 COW Metadata、`FPCGRuntimeGenScheduler` + 无组件运行源、**GPU Compute PCG**（`UPCGComputeGraph` / `FPCGSceneWriterCS` 直写 `GPUScene`）、`PCGBiomeCore` / PVE | `engine-procgen`（`foliage` / `geology` / `baker` / `biome`）、`assembly.rs`、`engine-world`、`kovir.rs` | [03_pcg_system.md](ue5_analysis/03_pcg_system.md) |
| **04** | **UAF 动画系统（含核心算法公式）** | **旧 Trait Stack 已标废弃，转向 `FUAFAnimNode` + `FUAFAnimOp` + `ValueRuntime`**、RigVM `UUAFSystem` 与 `EUAFVariableScope`、**PoseSearch PCA+KD-Tree 剪枝**、**Cubic Hermite 惯性化 & ISPC Dead Blending 数学**、**Sync-Space SkewWarp 剪切矩阵**、`MoverAnimNext` 模拟线程回滚 | `engine-uaf`（`traits` / `motion_bank` / `warping`）、`engine-mover`（`mover` / `modes` / `layered`）、`engine-runtime` | [04_uaf_animation_system.md](ue5_analysis/04_uaf_animation_system.md) |
| **05** | **Chaos 物理系统（含求解器算法公式）** | `FPBDRigidsSOAs`、增量 Marshalling、**隐式陀螺力矩与惯性调理**、4-Wide Double SIMD `TAABBTree`、GJK/向量化 EPA、**PBD/XPBD 广义逆质量 / Split Impulse / Shock Propagation / 2D 库仑摩擦锥**、**局部岛休眠** + 着色/空间分区 + `FusedWaves`、破碎/角色地面约束/回滚/CVD | `engine-physics`（`backend` / `rapier_backend` / `thread`）、`engine-mover`、`engine-world`、`engine-runtime` | [05_chaos_physics_system.md](ue5_analysis/05_chaos_physics_system.md) |
| **06** | **光照系统（Lighting / VSM / MegaLights / Lumen / Atmosphere）** | 分层直接光 + `64×64×32` 两级 Froxel LightGrid + 3D `WorldLightGrid` + Heitz LTC 面光源、**MegaLights**（分层 RIS / 128-bit 可见性哈希引导 / HWRT+VSM / 去调制时空降噪）、**VSM**（双切片动静物理池 / 脏页直栅 / GPU 失效 / SMRT）、**Lumen**（4K Surface Cache / World Cache / Radiosity / Screen Probes / Radiance Cache / Short-Range AO / Reflections）、Bruneton/Hillaire 5-LUT `SkyAtmosphere` + 实时 SkyLight + Froxel 体积雾与体积云 | `engine-world/light`、`render-shadow`（VSM/CSM/体素砖阴影）、`render-lighting`（7 类光源 / 解析 SGGX）、`render-denoise`、`render-effects`（峡湾雾与悬崖云雾）、`render-post`、`day_night.rs` | [06_lighting_system.md](ue5_analysis/06_lighting_system.md) |
| **07** | **Nanite 体素化、SGGX 与骨骼蒙皮算法全解** | **统一混合三角+体素 Cluster DAG**（QEM vs `VoxelSize` 竞争）、**12 光线 Fibonacci + 3×3 `TSGGX` Jacobi 特征分解 + `CoverageHeap` 26 邻域传递与 `ExtraVoxels`**、空间 `4×4×4` 砖与 **`ReverseBrickBits` 单移位 DDA**、**64 对数深度桶前向后 Early-Z 光栅化**、解析 SGGX 微表面 BRDF、**12 骨骼 Nanite Skinning + `QuantizeWeights` + GPU 蒙皮包围盒** | `dag_bvh.rs`、`sggx.rs`、`foliage.rs`、`brick_depth_prefix/scatter`、`brick_soft_rast`、`brick_mesh/frag`、`lighting_direct.slang` | [07_nanite_voxelization_and_skinning.md](ue5_analysis/07_nanite_voxelization_and_skinning.md) |
| **08** | **几何系统（Mesh / GPUScene / Nanite / Tessellation）** | `FMeshDescription` / 24B 拆分 SOA `FStaticMeshLODResources` / `FDynamicMesh3` / `FastGeo` / 统一 `FSkinningSceneExtension` / 分块 SOA `FGPUScene`（48B 压缩实例 + 2 GiB Reserved Resources + 脏散射）；**Nanite 5.7+ 重大演进：废除持久线程改用 3 层投机自适应扇出 + 32 簇稀疏范围记录**、METIS+属性 QEM、比特流量化与 `FFixupChunk` + 两阶段 GPU 转码、零展平 **Assemblies**、16.8 亚像素无分支 Top-Left SW 光栅化与两阶段 **Nanite Tessellation** | `engine-assets`（`types`/`clod`/`dag_bvh`/`assembly`）、`gpu_scene.rs`、`streaming.rs`、`render-geometry`、`cluster_*.slang`、`geometry_vis.slang` | [08_geometry_system.md](ue5_analysis/08_geometry_system.md) |

---

## 一、`ue5-main` 跨子系统演进的五大共同工程哲学

通读上述八大子系统在 `ue5-main` 中的最新实现，可以清晰提炼出虚幻引擎面向次世代（UE 5.7+ → UE6）的五条统一底层主线：

```mermaid
flowchart TB
    subgraph Authoring["离线 / 编译期资产管线 (Cooked & DDC)"]
        A1["Material MIR / Substrate / Preshader"]
        A2["Texture Oodle RDO / Tiled VT Chunks"]
        A3["PCG Compiled Graph / ComputeGraph"]
        A4["UAF RigVM / AnimTree / PoseSearch Index"]
        A5["Chaos GeometryCollection / Cooked Convex/BVH"]
    end

    subgraph RuntimeSim["运行时多线程仿真与流式 (GT / Worker / PT)"]
        S1["PCGRuntimeGenScheduler\n(多级网格 + 视锥优先级 + RVT 门控)"]
        S2["Chaos FPBDRigidsSolver\n(异步固定步长 + 三缓冲 AABBTree + RewindData)"]
        S3["Mover 2.0 + ChaosMover + MoverAnimNext\n(PT 模拟线程锁步 + NetSerialize 快照回滚)"]
        S4["UAF ModuleEventTickFunction\n(AnyThread 任务 DAG + 作用域变量双缓冲)"]
    end

    subgraph RenderGPU["GPU-Driven 渲染与零回读驻留 (RT / RDG / GPU)"]
        R1["PCGComputeGraph + FPCGSceneWriterCS\n(GPU 计算直写 GPUScene，零 CPU 回读)"]
        R2["Nanite VisBuffer64 + Per-Pixel/Quad 分桶\n(独立材质 Compute/WorkGraph Shader Bundle)"]
        R3["Substrate 自适应 GBuffer + MaterialCache\n(8B~变长 BSDF 流 + UV 空间 VT 烘焙)"]
        R4["FVirtualTextureSystem (SVT / RVT / Adaptive)\n(GPU 哈希表反馈压缩 + 分层页表 + UAV 实时 BCn 压缩)"]
        R5["光照闭环: LightGrid / MegaLights / VSM(SMRT)\n+ Lumen (SurfaceCache/Probes/RC) + SkyAtmosphere/Froxel"]
    end

    A1 --> R2
    A1 --> R3
    A2 --> R4
    A3 --> S1
    A3 --> R1
    A4 --> S4
    A5 --> S2

    S1 -->|"RVT Priming & 空间流式"| R4
    S1 -->|"生成物理/静态/快速几何"| S2
    S2 <-->|"FCharacterGroundConstraint + 快照回滚"| S3
    S3 <-->|"FUAFMoverMixer + Trajectory/RootMotion"| S4
    S4 -->|"Worker 直写骨骼变换 + 双帧蒙皮"| R2
    R1 -->|"ProceduralISM / FastGeo"| R2
    R2 --> R3
    R3 <-->|"VT 反馈与 MaterialCache 烘焙"| R4
    R3 --> R5
    R2 -->|"Nanite VSM 脏页直栅"| R5
    R4 -->|"RVT / CloudShadow / SkyLight"| R5
```

1. **全面 SoA + Copy-On-Write + 单值压缩的数据布局**：
   - Chaos 用 9 类分桶 `FPBDRigidsSOAs`；PCG 用 `UPCGPointArrayData`（常量列零内存分配 + `InheritedProperties` COW）；UAF 用 `TTransformArraySoA`（`FLODPose`）和 `FPoseValueBundleCoWRef`；Substrate 用按复杂度自适应伸缩的 `MaterialTextureArray`（简单像素仅 8B/px）。
2. **彻底的锁步消除与异步/无锁跨线程边界**：
   - Chaos 借助 `TSpscQueue` 池化 `FPushPhysicsData`/`FPullPhysicsData` 与三缓冲 `ExternalStructuresQueue` 消除 GT/PT 互等；VT 借助 8 槽 Fence Ring 异步回读反馈；UAF 借助 `EUAFVariableScope`（`Input`/`Output` 帧边界发布）与 `TaskSyncManager` 批处理；PCG 借助 4 级锁层级与时间片（5 ms）让大世界生成不卡帧。
3. **计算向 GPU 迁移与零回读闭环**：
   - 不止 Nanite 剔除与光栅化，PCG 散布（`UPCGComputeGraph` → `FPCGSceneWriterCS` 直写 `GPUScene`）、VT 反馈去重（3-Pass GPU 哈希表压缩）、RVT 贴图压缩（`VirtualTextureCompress.usf` UAV 别名直写 BCn）、以及 `MaterialCache` 材质烘焙全部在 RDG 内闭环完成。
4. **渲染数据与资产/场景高度解耦 + 延迟按需物化**：
   - 材质通过 `FMaterialRenderProxy` + Preshader VM 与图解耦；贴图通过 `FVirtualTextureSpace` 页表 + 祖先回退与物理池解耦；`MaterialCache` 与 RVT 把昂贵的程序化/多层材质按 UV 瓦片摊平到多帧。
5. **原生确定性与网络回滚（Rollback/Resim）成为一等公民**：
   - Chaos 的 `FRewindData` 气泡回滚（`FrozenDuringResim`）、`ChaosMover`、以及 UAF 新一代 `FUAFAnimNode::NetSerialize` + `MoverAnimNext` 的 `FUAFMoverSnapshotSyncExtension`，首次打通了“物理 + 移动 + 动画状态机”的完整确定性回滚闭环。

---

## 二、八大子系统全景对照矩阵（UE 5.7+ vs `new_rust_engine`）

| 子系统 | 能力维度 | UE 5.7+（`ue5-main`）现状 | `new_rust_engine` 现状 | 当前成熟度与主要差距 |
| :--- | :--- | :--- | :--- | :--- |
| **1. 材质** | 表达与编译 | 节点图 + `MIC`/`MID` 继承 + `MPC` + 双翻译器（`HLSLTranslator`/`MIR`）+ Preshader VM + DDC/PSO 预缓存 | **P0+P1 已落地**：16 B/px 瘦身 GBuffer（八面体法线 + SGGX Alpha + `vis64_buf` 深度重建）、4-bit/px 缓存 `ShadingMask`、6× 编译期特化低 VGPR `material_resolve` PSO、`MaterialInstanceAsset` 覆写、128B `MPC`、脏追踪持久 `GpuOnly` 材质表 | **对齐度：高（Vis64 + 像素级特化分桶 + 16B GBuffer + MPC/实例已对齐）**。P2 展望：Substrate-Lite 双瓣 Slab 与运行时图编译器。 |
| **2. 贴图** | 压缩与流式 | Oodle RDO BCn/ASTC + 3 级 Cooked BulkData + SIMD Mip 流式 + 完整 SVT/RVT/Adaptive VT + GPU 哈希反馈压缩 + UAV 实时压缩 | **P0+P1 已落地**：纯 Rust 线性 Mip 链 + BC7 Mode-6/BC5 块压缩（`bcn.rs`）+ `.vtex` 缓存、专用 Transfer 队列异步 DMA 上传、Timeline 门控 Bindless Free-List、真实 `2176×2176`（4px 边框）2D SVT 物理图集 + 祖先回退页表 + `O(log N)` LRU + 动态 `ResidencyMipMapBias` + 512 槽 GPU 哈希去重反馈 | **对齐度：高（真 BCn + 异步 Transfer DMA + 真实 2D SVT 图集/页表闭环已落地）**。P2 展望：地形 RVT / MaterialCache 与 UAV 实时压缩。 |
| **3. PCG** | 生成与流式 | 编译型 DAG + 5 ms 时间片 + SoA `UPCGPointArrayData` + 多级网格运行时流式 + 无组件源 + **GPU Compute PCG 直写 `GPUScene`** | 纯 Rust 3D 植物/Voronoi 岩体/Nanite Assembly/规则分布器；4 态 64 KiB SoA 分块流式 + `gpui` Studio 实时加载区块可视化与实体检查器 | **对齐度：中（纯 Rust 程序化资产 + World Partition 可视化完备）**。后续可推进按需懒生成调度器、SoA `PointCloud` 与 GPU PCG。 |
| **4. UAF** | 动画与移动 | `UUAFSystem` RigVM + 新一代 `FUAFAnimNode`/`AnimOp`/`FPoseValueBundle` + ISPC Dead Blend & Cubic Hermite + 通用 PoseSearch + Sync-Space SkewWarp + `MoverAnimNext` PT 锁步回滚 | **P0+P1 已落地**：预计算 `SkeletonBankBinding` 零堆分配批处理、标签/范围过滤 + `PoseReselectHistory` + Runway 防护的 24D→6D PCA KD-Tree、C1 连续 Cubic Hermite `FInertialize`、UE5 `ToRootSyncSpace` 精确 `SkewWarp`、数据驱动 `BoneMask` + `MirrorBoneTable`、解析 2-Bone 脚部锁定 IK、零拷贝双帧蒙皮交换 | **对齐度：高（核心算法与 Mover/IK 闭环已完整对齐 P1）**。P2 展望：轻量 `AnimNode/AnimOp` 字节码图与网络回滚同步。 |
| **5. 物理** | 求解与同步 | 9 类 SoA + 增量无锁 Marshalling + 三缓冲 SIMD `TAABBTree` + 局部岛休眠 + 岛内着色/分区 + 破碎/布料/载具 + 气泡回滚 + `ChaosMover` + CVD | **P0+P1 已落地**：`Rapier3D 0.22` 独立物理线程 + 双缓冲只读 `Arc<RapierQuerySnapshot>`（真实 Mover 扫掠与 FootIK 射线）、128m/256m 区块级 LWC 浮动原点、7 类碰撞体（含 `ConvexHull`/`TriMesh`/`HeightField`/`Compound`）、碰撞层掩码与通用 `TriggerZone`、按速 CCD、世界坐标接触点、休眠过滤、严格 `1/60s` 固定步长与渲染插值 `alpha`、`ActiveSim` 流式生命周期联动 | **对齐度：高（查询隔离、LWC 浮动原点、全形状与流式闭环已落地）**。P2 展望：物理驱动角色控制器与帧回放调试器。 |
| **6. 光照** | 直接/阴影/GI/大气 | Clustered LightGrid + LTC + **MegaLights** + 双切片直栅 **VSM & SMRT** + **Lumen**（Surface/World Cache + 探针 + Radiance Cache + 反射 + Short-Range AO）+ 5-LUT `SkyAtmosphere` + 实时 SkyLight + Froxel 体积雾/体积云 | **P0+P1 已落地**：双切片动静 `2048×4096` VSM + GPU 动态失效 + 间接脏页更新 + 近/远体素砖阴影 + 跨页 **SMRT** 软影 + HZB 接触阴影、`16×10×24` Clustered LightGrid + 64² Heitz LTC 面光源 + 球/管光能量归一化、半分辨率 HZB **GTAO** + Bent Normal、4-LUT `SkyAtmosphere` + 实时 SkyLight L2 SH/八面体预滤波 + 128² BRDF LUT、`160×90×64` Froxel 体积雾、64-Bin 自动曝光 + 6 级 Dual-Kawase Bloom + 天空解析速度 TAA | **对齐度：高（直接光、VSM/SMRT、大气/体积雾、GTAO 与电影级后处理全面达成 P1）**。P2 展望：HZB SSR/SSGI、世界辐射缓存/内联光追、轻量化 MegaLights 与体积云。 |
| **7. Nanite 体素与蒙皮** | 混合 DAG / SGGX / 深度桶 | 统一混合三角+体素 DAG + 12 光线 `TSGGX` + `CoverageHeap`/`ExtraVoxels` + 空间 `4×4×4` 砖 `ReverseBrickBits` + 64 深度桶前向后 Early-Z 光栅化 + 解析 SGGX 着色 + Nanite Skinning | **全链路原生对齐移植（`NDAG` v6 离线缓存 100% 命中）**：含尺度无关 Nyquist 误差梯度、单层根部 LOD 分桶 BVH8、近/远双级联体素砖阴影、9 变体 122k–685k 3D 针叶面摄影测量树 12 骨骼双帧蒙皮，Kovir 深度桶 Early-Z 拒绝率 **88.0%–94.3%** | **对齐度：高（全栈落地并完成 53.4 亿源面森林实测验证）**。 |
| **8. 几何与 GPUScene** | 编码/流式/剔除/光栅/细分 | 24B 拆分 SOA 静态顶点 + 48B 分块 SOA `FGPUScene` 脏散射 + 统一 `FSkinningSceneExtension` + `FastGeo` + Nanite 比特流编码/`FFixupChunk`/GPU 转码 + **3 层投机自适应扇出（已废除持久线程）** + SW 亚像素三角光栅 + 零展平 Assemblies + 两阶段 Tessellation | **P0+P1 已落地**：持久化 `GpuOnly` GPUScene（96B 实例脏散射 + 动态专属 `prev_models_buf` + 40B 网格表）、24B 精简顶点 + 8B 可选蒙皮旁路流 + 16-bit 索引、单层 LOD 分桶的自适应 **1–8 层 BVH8** + 节点级双趟 Hi-Z 剔除、`O(log N)` BVH8 阴影遍历、活体 `page_residency_buf` 祖先闭合门控、**Compute SW 微三角光栅器（UE `SetupTriangle<256>`，承接 67%–82% 簇）** | **对齐度：高（带宽瘦身、自适应 BVH8、活体页驻留与 SW 微三角光栅已全面落地）**。P2 展望：GPU 原生 Nanite Assembly 展开与两阶段 Tessellation。 |

---

## 三、`new_rust_engine` 跨子系统统一演进路线图（按 ROI 排序）

综合八篇专题分析中暴露的真实代码缺陷与性能瓶颈，建议按 **P0（立即可见收益/缺陷修复）→ P1（核心架构补齐）→ P2（次世代特性升级）** 三阶段演进：

### P0：高 ROI 性能、显存与正确性闭环（几何/材质/贴图/动画/物理/光照已全面落地 ✅）
1. **[已落地] 材质 GBuffer 瘦身与分桶专用化（Material）**：删除未使用的 `Visibility_RG32UI`（8B/px）与可深度重建的 `GBuf_WorldPos`（16B/px），将 GBuffer 压至 16B/px（八面体法线 + SGGX Alpha + Roughness/Metallic）；新增 4-bit/px `ShadingMask` 消除 `material_bin_scatter` 二次 BDA 追踪；用编译期特化将 `material_resolve.slang` 拆分为 6 个精简低 VGPR 管线。
2. **[已落地] 贴图 BCn 压缩 + 异步 Transfer DMA 上传（Texture）**：纯 Rust 线性空间 Mip 链 + BC7 Mode-6/BC5 压缩（`bcn.rs`）与 `.vtex` 磁盘缓存，将 `VirtualTextureSystem::resolve_or_upload` 接入 `RhiThread` 专用 Transfer 队列与 `StagingRingBuffer`，彻底消灭 `immediate_submit()` 阻塞，并为 `BindlessHeap` 增加 Timeline 门控 Free-List。
3. **[已落地] 打通物理 GT 查询快照、流式生命周期与固定步长（Chaos/Physics）**：在 `PhysicsOutputBuffer` 发布双缓冲只读 `Arc<RapierQuerySnapshot>`，使 `MoverComponent::simulate_step` 与 `FootIkTrait` 获得真实胶囊扫掠与地面射线查询；将 `World` 的 `ActiveSim` 进出事件联动到 `phys_in.spawn_bodies` / `remove_bodies`；修复 `ContactEvent.point` 世界坐标变换、过滤休眠刚体、锁定 `1/60s` 固定步长并引入渲染插值 `alpha`。
4. **[已落地] 消除 UAF 批处理每帧堆分配与闭合 Root Motion（UAF）**：预计算 `SkeletonBankBinding` 消除 `bake_skin_matrices` 每帧 `HashMap` 构造；升级 `WarpMode::SkewWarp` 为 UE5 精确 `ToRootSyncSpace` 剪切矩阵，并将 UAF Root Motion 接入 `MoverComponent`。
5. **修复 `biome.rs` 跨层/跨块生态竞争（PCG）**：将 `layer_pts` 提升为跨层共享的 2D 空间哈希网格并增加块边界 Halo，消除 $O(N^2)$ 扫描与块缝重叠。
6. **[已落地] 补齐 HZB 接触 AO、LTC 面光源与后处理三大短板（Lighting）**：复用 `HiZPyramidBuf` 新增半分辨率 GTAO + Bent Normal；为 `RectArea`/`DiskArea` 接入 64×64 Heitz LTC 与 `TubeArea`/`Sphere` 半径粗糙度能量归一化；补齐天空解析旋转速度矢量、6 级 Dual-Kawase + Karis Bloom 与 64-Bin 直方图自动曝光。
7. **[已落地] 持久化 `GpuOnly` GPUScene + 顶点/实例瘦身（Geometry）**：将 `instances_gpu_buf`/`material_table_buf`/`mesh_table_buf`/`skins_gpu_buf` 迁至持久化 `GpuOnly` 显存并改用脏散射更新，把 `GpuDrawInstance`（224B→96B）与 `GpuVertex`（80B→24B 拆分流 + 8B 可选蒙皮 + 16-bit 索引）压缩 3–4×，修复 `packVisTradTri` `prim_id` 位数。

### P1：真正的大世界与次世代管线补全（几何/材质/贴图/光照/动画/物理已全面落地 ✅）
8. **[已落地] 接通虚拟几何 `page_pool` 驻留 + 自适应 1–8 层 LOD 分桶 BVH8 + Compute SW 微三角光栅化（Geometry）**：活体 `page_residency_buf` 祖先闭合门控接入 `cluster_bvh.slang`；单层 LOD 分桶自适应 1–8 层 BVH8 + 节点级双趟 Hi-Z 剔除 + `O(log N)` BVH8 阴影遍历；新增 `SetupTriangle<256>` Compute SW 三角光栅化器（承接 67%–82% 微三角簇）。
9. **[已落地] 将 SVT 桩升级为真实页表 + 2D 物理瓦片图集 + GPU 哈希反馈压缩（Texture）**：真实 `2176×2176`（256 块 `136×136` 含 4px 边框）2D BC7/BC5 物理图集 + `R32_UINT` 祖先回退页表 + `virtual_texture.slang` 各向异性 Mip + 512 槽 GPU 哈希表反馈压缩 + `O(log N)` 最小堆 LRU 与动态 `ResidencyMipMapBias`。
10. **[已落地] 将 VSM 升级为双切片动静直栅 + SMRT，补齐 Froxel LightGrid 与物理大气/体积雾（Lighting）**：`2048×4096` Static/Dynamic 双切片 VSM + GPU 动态失效 + 间接脏页更新 + 近/远体素砖阴影 + 跨页 SMRT 软影 + HZB 接触阴影；`16×10×24` Froxel LightGrid；4-LUT `SkyAtmosphere` + 实时 SkyLight L2 SH & 八面体预滤波 IBL + `160×90×64` Froxel 体积雾。
11. **按需懒生成 `RuntimePcgScheduler` + SoA `PointCloud` DAG（PCG）**：替代 `kovir.rs` 启动全量生成 625 块，按 `(网格层级, 距离, 视锥方向)` 在 Worker 池按需生成并限帧提交（2–4 ms），同时引入模仿 `UPCGPointArrayData` 的 `Uniform | Dense` COW 列式点云与多级网格（512m → 128m → 32m）。
12. **[已落地] UAF 升级至速度连续 Cubic Hermite 惯性化、骨骼遮罩、镜像表与 2-Bone 脚锁 IK（UAF）**：落地 C1 连续 `FInertialize`、数据驱动 `BoneMask`、`MirrorBoneTable`、解析 2-Bone 腿部 IK 与 `planted` 脚锁、过滤式 `PcaKdTree` 检索与 `PoseReselectHistory` / Runway 防护。
13. **[已落地] 物理 LWC 浮动原点与 7 类复合/网格碰撞体（Physics）**：`RapierBackend` 128m/256m 区块级浮动原点重定位（匹配 LWC `DVec3`），全量支持 `ConvexHull` / `TriMesh` / `HeightField` / `Compound` 形状、碰撞层掩码、通用 `TriggerZone` 与按速 CCD。

### P2：对标 UE 5.7+ / UE6 前沿特性
14. **Substrate-Lite 统一 BSDF Slab + 分块光照分类 + MaterialCache / RVT（Material & Texture）**：以精简双瓣 Slab 统一材质表达，将地形 15 次/像素三平面采样烘焙至 RVT/MaterialCache（配 UAV 格式别名 Compute BCn 压缩），并在光照阶段加入 8×8 Tile 分类与光源分簇。
15. **真实 SVGF/ReLAX 时空降噪 + HZB SSR/SSGI → 辐射缓存/内联光追 + 轻量化 MegaLights + VRT 体积云（Lighting）**：先复用 `HiZPyramidBuf` + `TaaHistory` 落地屏幕空间反射与 SSGI，再叠加 3D 世界辐射缓存 / `VK_KHR_ray_query` 内联光追、分层 RIS 多光源与四分之一分辨率时域体积云（含 `512²` 云影图）。
16. **原生 GPU Nanite Assembly 展开、Nanite Tessellation 与 GPU Compute PCG 散布（Geometry & PCG）**：保留单棵树 1 个 ECS 实体，在 BVH 遍历时直接按持久化 `AssemblyTransforms` SSBO 引用共享部件子 DAG 并原生绑定 12 骨骼；按需叠加两阶段无裂缝 Nanite 位移与 Slang Compute PCG 直写 `GpuInstanceData`。
17. **统一物理驱动角色（ChaosMover 风格）+ 确定性快照回滚 + 轻量化可视化调试器（Physics & UAF）**：以 PT 地面约束统一 `MoverComponent` 与 `DynamicCharacter`，打通物理/移动/动画快照回滚，并在 `gpui` Studio 内集成碰撞体/接触力/岛状态帧回放调试视图。
