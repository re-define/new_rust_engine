# New Rust Engine

基于 Rust 2024、Vulkan 1.3（`ash` + `gpu-allocator`）、Slang 着色器、Rapier3D 物理引擎、UE5/6 风格流式大世界 + UAF 动画 + Mover 2.0 以及 `gpui` 编辑器的多模块游戏与渲染引擎。

引擎主干采用 **Game Thread / Render Thread / RHI Thread** 三线程流水线，辅以独立 **Physics Thread**、**IO Streaming Thread** 与无锁 **Task Worker 队列**；Render Thread 将不可变 `RenderSnapshot` 编排为 RDG（Render Dependency Graph），由 Worker 线程并行直录 Vulkan Secondary Command Buffer 并交由 RHI 线程汇总提交。

[架构总览](docs/architecture.md) · [Rust 核心接口规范](docs/rust_interfaces.md) · [DAG/BVH 构建与运行时筛选算法](docs/dag_bvh_culling_algorithms.md) · [UE5 十五大全模块算法与架构深度对比](docs/ue5_source_analysis.md) · [贡献规范](CONTRIBUTING.md)

## 构建与启动

需要 Rust MSVC 工具链、带有 `slangc` 的 Vulkan SDK，以及支持 Vulkan 1.3（Dynamic Rendering、Synchronization2、Timeline Semaphore、Buffer Device Address、Descriptor Indexing）的显卡驱动。所有着色器以 Slang（`.slang`）存放在 `shaders/` 目录中，编译期由 `engine-render-core/build.rs` 自动编译为 SPIR-V（可通过环境变量 `SLANGC` 指定编译器路径）。录像导出需要 `ffmpeg`。

```powershell
cargo build --release --locked -p citadel-studio
.\target\release\citadel-studio.exe
```

### 常用启动模式

```powershell
# 交互式 gpui Studio 窗口（默认 3.2 km Kovir 高山峡湾场景，支持自由飞行视角）
.\target\release\citadel-studio.exe

# 切换到 Skybridge 或 Citadel 场景
.\target\release\citadel-studio.exe --scene skybridge
.\target\release\citadel-studio.exe --scene citadel

# 1080p 无读回实时吞吐基准测试
.\target\release\citadel-studio.exe --scene kovir --width 1920 --height 1080 --benchmark 240
.\target\release\citadel-studio.exe --scene skybridge --width 1920 --height 1080 --benchmark 120

# 离线全场景统一 SGGX Cluster DAG 烘焙（生成 assets/baked_dag/dag_<hash16>.ndag 内容寻址缓存，秒开零现烘）
.\target\release\citadel-studio.exe --bake-dags

# 录制 1080p30 巡游视频并导出关键帧截图
.\target\release\citadel-studio.exe --scene kovir --record-video captures/kovir_tour.mp4 --keyframes-dir captures/kovir_keyframes --width 1920 --height 1080 --fps 30 --seconds 18
```

### 交互控制

- `WASD` / `Q` / `E` / `Space`：自由移动视角（按住 `Shift` 3 倍加速）
- 鼠标左键或右键拖拽：旋转视角；滚轮：调节飞行速度
- `F` 或 `Tab`：切换自动巡游与自由漫游（任意键盘或鼠标操作可即时接管）

## 场景与核心架构

| 场景 / 模块 | 说明 | 入口 |
| --- | --- | --- |
| Kovir Alpine Fjord & Valdrest Port | 3.2 km × 3.2 km（`25×25 = 625` 块 128m 分块）高山峡湾与中世纪海港流式大世界：16 套 Poly Haven CC0 摄影测量 glTF（含 9 变体 122k–685k 3D 针叶面 `fir_sapling_medium` / `pine_sapling_small` / `fir_sapling` 高精针叶树森林，主视角 **53.4 亿** 源场景三角面）+ 7 套 1K PBR 贴图、`engine-procgen` 植物学 3D 针叶树与 3D Voronoi 脆性断层绝壁、三平面红铁矿/玄武岩/积雪地形、12 骨骼 Nanite Skinning 风动与远景 SGGX 体素森林、Froxel 峡湾体积雾、100 名 UAF 角色与 Rapier3D 港口物理 | [kovir.rs](apps/citadel-studio/src/kovir.rs) · [kovir_assets.rs](apps/citadel-studio/src/kovir_assets.rs) |
| Skybridge Grand Concourse | 1.4 km 浮空群岛流式大世界（128m 分块、320m 物理/动画活跃区、520m 高模保持、1800m 代理地平线、180 名多动作 UAF NPC、Rapier3D 动态碰撞与弹簧弹射） | [skybridge.rs](apps/citadel-studio/src/skybridge.rs) |
| Astral Botanical Citadel | 植物园与圣殿基准场景、24 小时昼夜天体周期、7 类光源实体、多角色巡逻与物理转盘 | [citadel.rs](apps/citadel-studio/src/citadel.rs) |
| 高精度程序化植被、Nanite Assemblies 与 PCG（`engine-procgen`） | 纯 Rust 植物学 3D 针叶树生成（零 Alpha 面片、黄金角叶序、12 骨骼层级主干 + 放射主枝蒙皮 + `QuantizeWeights` 精确求和量化）、**UE 5.7 Nanite Assemblies** 模块化树干 + 3 组可复用 3D 枝叶簇微实例化（`>6×` 唯一几何显存压缩）、3D Voronoi 脆性解理面 + 倾斜岩层红铁矿/玄武岩/花岗岩生成器（含 PBR + 16-bit 置换贴图）、统一混合三角/体素 Cluster DAG + 64 KiB `.pages` 烘焙器与 PCG 生态分布评估器 | [engine-procgen](crates/engine-procgen/src/lib.rs) · [assembly.rs](crates/engine-assets/src/assembly.rs) · [sggx.rs](crates/engine-assets/src/sggx.rs) |
| UE 5.7 解耦几何 ↔ 像素级材质分桶 ↔ 贴图架构（`VisBuffer64` + 16B GBuffer + 6× 特化管线 + 真实 2D SVT） | 严格遵循 UE 5.7 **Geometry → Per-Pixel Material → Shadows → Lighting** 解耦流水线：① **几何层（`render-geometry`）** 采用持久化 `GpuOnly` GPUScene（96B `GpuDrawInstance` 脏散射 + 24B 精简顶点 + 8B 可选蒙皮旁路流 + 16-bit 索引），单层 LOD 分桶的自适应 **1–8 层 BVH8** 遍历与节点级双趟 Hi-Z 剔除、活体流式页驻留祖先闭合门控，以及硬件 `VK_EXT_mesh_shader` + Compute SW 微三角形光栅器（UE `SetupTriangle<256>` 24.8 定点无裂缝扫描）与 SW/HW `4×4×4` SGGX 体素砖光栅器（兼顾近/远双级联体素砖阴影），统一写入 64-bit `UVisBuffer64`；② **像素级材质分桶层（`render-material`）** 完整落地 16 B/px 瘦身 GBuffer（八面体法线 + SGGX Alpha + `vis64_buf` 深度重建，删除冗余 `GBuf_WorldPos` 节省 60% 带宽）、4-bit/px 缓存 `ShadingMask`（`material_bin_scatter` O(1) 零追踪）、6 个编译期特化低 VGPR SPIR-V PSO（`cs_pbr`/`cs_toon`/`cs_foliage`/`cs_water`/`cs_emitter`/`cs_terrain`）、数据驱动 128B `MaterialParameterCollection` 与脏追踪持久 `GpuOnly` 材质表；③ **贴图层（`VirtualTextureSystem` + `bcn.rs` + `streaming.rs`）** 纯 Rust 线性 Mip 链 + BC7 Mode-6 / BC5 块压缩与 `.vtex` 磁盘缓存、专用 Transfer 队列零阻塞异步上传、Timeline 门控 Bindless Free-List、真实 `2176×2176`（256 块 `136×136` 含 4px 边框）2D 物理瓦片图集 + 祖先回退页表 + `O(log N)` 最小堆 LRU + 动态 `ResidencyMipMapBias` + 512 槽 GPU 哈希去重 SVT 反馈 | [virtual_texture.rs](crates/engine-render-core/src/virtual_texture.rs) · [bcn.rs](crates/engine-assets/src/bcn.rs) · [cluster_soft_rast.slang](shaders/cluster_soft_rast.slang) · [material_resolve.slang](shaders/material_resolve.slang) · [virtual_texture.slang](shaders/virtual_texture.slang) |
| 统一混合三角 + 体素 Cluster DAG、`TSGGX` 微表面法线分布、离线 `.ndag` 缓存与 `ProxyOnly` SGGX 远景快路径 | 完整移植 UE 5.7 `ClusterDAG.cpp::ReduceGroup`、`Cluster.cpp::Voxelize`、`SGGX.h/.ush`、`NaniteRasterBinning.usf` 与 `NaniteRasterizer.usf::ClusterTraceBricks`（`BRICK_TRACE_WORK_REDISTRIBUTION`），并将 `engine-procgen/src/baker.rs` 与 `engine-assets/src/dag_bvh.rs` 彻底统一：① 同一 DAG 层级内竞争边界锁定 QEM 简化误差与 `0.95×voxel_size` 亚像素误差梯度，将植被簇原地烘焙为原生 `MESHLET_FLAG_VOXEL_BRICKS` 簇；② **UE 5.7 反膨胀体素化（`NDAG` v8）**：精确 13 轴 Triangle–AABB SAT 分箱 + LOD-0 3D CSR `MeshRayGrid` 全层直追原始叶片 + 16 条严格体素立方体内裁剪 `GenerateRay`（`RayBackUp = 0.0`）+ 零命中空气格即刻剔除 + Crofton 投影面积守恒 `CoverageHeap`（`grid.len() <= floor(CoverageSum)`）与离散命中三角形重心 UV，彻底消除体素“比叶片大一圈”膨胀；③ 按空间 `4×4×4` 砖打包拟合各向同性 `(AvgNormal, Alpha)` 与 UE `ReverseBrickBits`，序列化为 CRC32 校验的 `NDAG` v8 离线缓存（`assets/baked_dag/dag_<hash16>.ndag`，`--bake-dags` 全三场景 **14.1s** 完成烘焙，启动 **100% 命中零现烘**）；④ **彻底淘汰全部旧立方体网格代理**，`ProxyOnly` 超远区块与近/远双级联阴影在 `cluster_instances.slang` 中以 O(1) 尾部扫描直接发射统一 DAG 的 SGGX 体素簇；⑤ GPU 剔除阶段按对数 `depthToBucket(view_z)`（64 桶）执行 Blelloch 前缀和 + Wave 标量化散布，在 `brick_soft_rast.slang` 以 UE 5.7 波级工作重分配 + 64 槽 Early-Z 环形队列 + 精确像素中心包围盒 + 1 周期近似倒数除法严格从前往后光栅化（支撑 `1.35 px` → 单格 `<= 1.42 px` / 中位 `~0.98 px` 真亚像素级微体素），并接入与三角面能量守恒对齐的解析 SGGX 微表面双面植被 BRDF（`lighting_direct.slang`） | [dag_bvh.rs](crates/engine-assets/src/dag_bvh.rs) · [baker.rs](crates/engine-procgen/src/baker.rs) · [sggx.rs](crates/engine-assets/src/sggx.rs) · [cluster_instances.slang](shaders/cluster_instances.slang) · [brick_soft_rast.slang](shaders/brick_soft_rast.slang) · [lighting_direct.slang](shaders/lighting_direct.slang) |
| Two-Pass Hi-Z 遮挡剔除（统一 HW + SW `VisBuffer64` 深度） | 两阶段 Reverse-Z Hi-Z 金字塔直接读取 `vis64_buf` 高 32-bit 深度（`hiz_build.slang`），自动同时涵盖硬件 Mesh/Vertex 与软件 Compute 光栅化遮挡体；GPU `skinBvhNodeBounds` / `skinClusterBounds` 实时蒙皮包围盒视锥与上帧 Hi-Z 剔除 + 当帧 Hi-Z 补画恢复（零误剔除闪烁），同步输出 Cluster-LOD GPU 需求掩码驱动虚拟几何流式加载 | [hiz_build.slang](shaders/hiz_build.slang) · [cluster_bvh.slang](shaders/cluster_bvh.slang) · [cluster_occlusion.slang](shaders/cluster_occlusion.slang) · [render-geometry](crates/render-geometry/src/lib.rs) |
| 物理光照、双层 VSM + SMRT、大气 4-LUT、Froxel 体积雾与电影级后处理 | ① **双切片动静 VSM（`2048×4096` R32F）**：Static Slice 0 + Dynamic Slice 1 + GPU 动态实体失效（`vsm_invalidate.slang`）+ `vkCmdDispatchIndirect` 精确脏页更新（静止太阳 **100% 静态命中，>80% 页零开销**）+ 跨页无缝 **SMRT** 接触硬化软影 + 4 步屏幕空间 HZB 接触阴影；② **3D Froxel Clustered LightGrid（`16×10×24`）** + **64² Heitz LTC 面光源**（Rect/Disk）+ Karis 球/管光半径粗糙度能量归一化 + IES/Cookie 调制；③ **半分辨率 HZB 短距 GTAO + Bent Normal**（Jimenez 多反弹 Albedo AO + 双边滤波）；④ **Bruneton/Hillaire 物理 `SkyAtmosphere` 4-LUT**（Transmittance / MultiScatter / SkyView / `32³` Aerial Perspective）+ **分帧实时 SkyLight L2 SH & 4 档八面体预滤波 IBL + 128² Split-Sum BRDF LUT** + **`160×90×64` Froxel 体积雾**（VSM 体积丁达尔光柱 + 局部光源体积光）；⑤ **UE 5.7 官方顺序后处理**：Pre-Bloom Catmull-Rom TAA（UE `LinearToGCS: c/(c+0.17)` 感知色域 + `TSRShadingAnalysis` 静止细几何边缘历史松弛 + 天空解析相机旋转运动矢量）→ Post-TAA **64-Bin 自动曝光** → Post-TAA **6 级 Dual-Kawase Bloom** → **Post-TAA CAS + ACES** | [lighting_luts.rs](crates/engine-render-core/src/lighting_luts.rs) · [sky_atmosphere.slang](shaders/sky_atmosphere.slang) · [gtao_pass.slang](shaders/gtao_pass.slang) · [light_grid_cull.slang](shaders/light_grid_cull.slang) · [volumetric_fog.slang](shaders/volumetric_fog.slang) · [shadow_mask.slang](shaders/shadow_mask.slang) · [bloom_pass.slang](shaders/bloom_pass.slang) · [auto_exposure.slang](shaders/auto_exposure.slang) · [post_taa_aces.slang](shaders/post_taa_aces.slang) |
| 完整 UE Nanite Skinning 骨骼植被（零 WPO） | 彻底移除顶点 WPO，移植 UE `NaniteEncodeSkinning` + `NaniteVertexDeformation.ush`：全部植被采用 **12 骨骼层级树干 + 放射枝干骨架**（5 节树干 + 4 根低枝 + 3 根高枝，`QuantizeWeights` 精确求和 255 量化）、每簇编码 `ClusterBoneInfluences` / `VoxelBoneInfluences` 与每砖主导 `Brick.BoneIndex`，GPU 端双帧当前 + 上帧骨骼矩阵表（`skin_offset` / `prev_skin_offset`）同步驱动三角 Meshlet 顶点蒙皮、体素砖逆矩阵 `ReconstructVoxel` 与精确骨骼级 TAA 运动矢量 | [foliage.rs](crates/engine-assets/src/foliage.rs) · [common.slang](shaders/common.slang) · [brick_mesh.slang](shaders/brick_mesh.slang) |
| 空间流式、Rapier3D LWC 物理与 64 KiB Arena | 预分配 64 KiB SoA 内存块、O(1) 实体跨区迁移与零碎片卸载、四态流式驻留；`engine-physics` 双缓冲只读 `Arc<RapierQuerySnapshot>`（真实 Mover 胶囊扫掠与 `FootIkTrait` 射线）、128m/256m 区块级 LWC 浮动原点、7 类碰撞体（Box/Sphere/CapsuleY/ConvexHull/TriMesh/HeightField/Compound）、碰撞层掩码与通用 `TriggerZone`、按速按需 CCD、休眠过滤、严格 `1/60s` 固定步长与渲染插值 `alpha`、`ActiveSim` 流式生命周期联动 | [engine-world](crates/engine-world/src/world.rs) · [engine-physics](crates/engine-physics/src/rapier_backend.rs) |
| UAF 动画 + Mover 2.0（P0 + P1） | 预计算 `SkeletonBankBinding` O(1) 关节映射与零堆分配批处理、标签/范围过滤 + `PoseReselectHistory` 惩罚与 Runway 防护的 24D→6D PCA KD-Tree Motion Matching、C1 连续 Cubic Hermite `FInertialize`、UE5 `ToRootSyncSpace` 精确并行+剪切 `SkewWarp`、数据驱动 `BoneMask` + `MirrorBoneTable`、解析 2-Bone 腿部 IK 与 `planted` 脚锁、零拷贝双帧蒙皮交换 | [engine-uaf](crates/engine-uaf/src/traits.rs) · [motion_bank.rs](crates/engine-uaf/src/motion_bank.rs) · [warping.rs](crates/engine-uaf/src/warping.rs) · [engine-mover](crates/engine-mover/src/mover.rs) |
| 模块化渲染管线与 UE 5.7 级 RDG | 独立 `render-geometry`（持久 GPUScene + 自适应 BVH8 + HW/SW 三角与 SGGX 体素砖 Vis64）→ `render-material`（16B GBuffer + ShadingMask + 6× 特化 PSO + 真实 SVT）→ `render-shadow`（双切片动静 VSM + 间接脏页 + 跨页 SMRT + 接触阴影）→ `render-lighting`（物理大气 4-LUT + 实时 SkyLight SH/IBL + HZB GTAO + Clustered LightGrid + Heitz LTC）→ `render-denoise` → `render-effects`（160×90×64 Froxel 体积雾 + 物理大气空透）→ `render-post`（64-Bin 自动曝光 + 单图 6-Mip Dual-Kawase Bloom + 天空解析速度 TAA + ACES + CAS）。RDG 编译器全面补齐 UE 5.7 级能力：① **一等 `RdgBufferId` 追踪 + 图/缓冲双路死 Pass 剔除**（彻底删除全管线 **33 个手写 `BufferBarrier` Pass**、2 个哑 0-group 转换 Pass 与全部 `pinned` 标记）；② **Vulkan 1.3 内存模型 Read→Read 屏障消除**（按 `(visible_stages, visible_accesses)` 精确校验，单帧消除 **163 次** 冗余屏障）+ **UE 5.7 `BeginUAVOverlap`（`ComputeAtomicOverlap`）**；③ **Per-Mip 子资源独立状态追踪**（单张 6-Mip `BloomPyramid` + 6 个单级 `VkImageView`）；④ **物理 VRAM 瞬态别名堆（`TransientMemoryHeap` + `VK_IMAGE_CREATE_ALIAS_BIT`）**（12 张不相交 RenderTarget 打包至 4 块物理显存堆，1080p 实省 **60.62 MiB** 显存，编译期验证重叠并自动插入 `VkMemoryBarrier2` 别名交接）；⑤ **多队列 Async Compute 自动 Fork/Join 调度**（9 个无阴影依赖的光照/大气/GTAO/簇光剔除 Pass 在 `device.compute_queue` 与图形队列阴影/VSM 100% 硬件重叠，4 个提交 Batch）；⑥ **GPU-Only Split Barriers（`vkCmdSetEvent2`/`vkCmdWaitEvents2` + `VK_EVENT_CREATE_DEVICE_ONLY_BIT`）** 与 **自动 RenderPass 合并** | [rdg.rs](crates/engine-render-core/src/rdg.rs) · [gpu_scene.rs](crates/engine-render-core/src/gpu_scene.rs) · [render_thread.rs](crates/engine-runtime/src/render_thread.rs) |
| Vulkan 1.3 RHI 与 Bindless | 独立 RHI 线程、多队列 `Graphics + Dedicated AsyncCompute + Dedicated Transfer` Timeline Semaphore 同步（独立 `fork_timeline` 保持 `graphics_timeline` 单调递增）、每 `(slot, queue, batch)` 独立 `VK_EVENT_CREATE_DEVICE_ONLY_BIT` 分裂事件池、`TransientMemoryHeap` 别名绑定、`VK_EXT_mesh_shader` + 64-bit Buffer Atomics + `vkCmdDispatchIndirect`、Worker 并行 Secondary Command Buffer、专用 Transfer 队列异步 DMA 网格/BCn 贴图/SVT 瓦片与 64 KiB 虚拟页上传、Timeline 门控 Bindless Free-List、非阻塞 Swapchain 缩放 | [rhi_thread.rs](crates/engine-rhi-vulkan/src/rhi_thread.rs) · [resources.rs](crates/engine-rhi-vulkan/src/resources.rs) |
| `gpui` 编辑器与 World Chunks 可视化 | 无锁三缓冲遥测桥接、独立原生 Win32 Vulkan 视口、实时渲染开关、**World Partition 加载区块 2D 网格 / 列表可视化（按 `ActiveSim` / `LoadedDormant` / `ProxyOnly` / `Unloaded` 着色与过滤，点击任意区块或 Persistent 层实时下钻查看内部 Entity 列表与属性检查器）** | [engine-ui](crates/engine-ui/src/studio.rs) |

## 实测参考（NVIDIA GeForce RTX 5070 · 1920×1080 · 全 P0/P1 管线 + 高精摄影测量森林）

- **离线统一 SGGX DAG 烘焙（`--bake-dags`）与 Vulkan 1.3 严格同步验证**：全三场景共 **178 份** 内容寻址 `NDAG` v8 反膨胀缓存（含 36 套 UE 5.7 精确 SAT + LOD-0 `MeshRayGrid` 盒内裁剪光追 + Crofton `CoverageHeap` SGGX 体素 DAG、50,830 块紧凑 `4×4×4` 砖、119,240 个 SGGX 微面元单元，总占用 **116.18 MiB**，离线全量重烘仅需 **14.10s**），运行时全部三场景 **100% 离线缓存命中（0 misses，零现烘）**；全三场景通过 **Khronos Vulkan 1.3 Core + Synchronization Validation**（`VK_VALIDATION_FEATURE_ENABLE_SYNCHRONIZATION_VALIDATION_EXT`）**0 Core 错误、0 Sync 同步冒险**。
- **UE 5.7 级 RDG 编译器实测（1920×1080）**：全管线 **0 个手写 `BufferBarrier` Pass**（原 33 个全部自动合成）、单帧 **Read→Read 消除 163 次冗余屏障**、**6 个 GPU-Only `VkEvent` Split Barriers**、**9 个 Async Compute Pass 与阴影/VSM 4-Batch 硬件重叠**、12 张瞬态 RenderTarget 物理显存别名压缩实省 **60.62 MiB VRAM**（~47% 瞬态 RT 显存）。
- **Kovir Alpine Fjord（3.2 km × 3.2 km · 625 分块）**：35,198 活跃实体、源场景 **5,339.11M（53.4 亿）主通道 / 10,678.21M（106.8 亿）总三角形/帧**（84 套 DAG+BVH8 资产 `84/84` 命中、0.88s 热身；20,840 DAG 实例；12,693 株 12 骨骼双帧 Nanite Skin 高精摄影测量冷杉/松树 + 7,365 株 `ProxyOnly` SGGX 远景体素 + 100 名 UAF NPC），全 P0+P1 + UE 5.7 级 RDG + `NDAG` v8 反膨胀亚像素体素管线实测：**60.9 FPS（16.41 ms/frame）**（GT 10.46 ms · RT 4.41 ms · RHI submit 0.61 ms · 266,749 三角簇中 **213,757 簇（80.1%）** 走 Compute SW 微三角光栅器，集群级 Hi-Z 净剔除 **32.7%** · 4 HW + **3,133,798 SW** `4×4×4` 砖且深度桶 Early-Z 拒绝率 **76.2%** · 静止太阳双切片 VSM **100% 静态命中，仅 17/87 动态页更新（80% 零开销）** · **1080p 闪烁审计：`valdrest_steady_sun` `0.02% >8/255`（392 px） / `0.00% >22/255`（仅 11 px，Peak osc `53.4/255`），`valdrest_moving_sun` `0.04%` / `0.01%`，`citadel_moving_sun` `0.07%` / `0.03%`**）
- **Skybridge Grand Concourse（1.4 km · 110 分块）**：180 名双帧 UAF 蒙皮卡通描边 NPC、2,628 实体、源场景 26.43M 主通道 / 52.86M 总三角形/帧（`47/47` 命中、0.22s 热身、2,267 DAG 实例），全 P0+P1 + UE 5.7 级 RDG 实测：**127.7 FPS（7.83 ms/frame）**（GT 4.01 ms · RT 1.66 ms · RHI submit 0.41 ms · **48,195 / 58,837 簇（81.9%）** 走 Compute SW 微三角光栅器 · SVT MipBias `0.00` · 100% 活跃 SIMD 材质分桶）
- **Astral Botanical Citadel（圣殿与植物园基准场景）**：160 名双帧 UAF NPC、2,358 实体、源场景 31.88M 主通道 / 63.75M 总三角形/帧（`35/35` 命中、0.24s 热身、2,228 DAG 实例），全 P0+P1 + UE 5.7 级 RDG 实测：**121.7 FPS（8.22 ms/frame）**（GT 3.69 ms · RT 1.53 ms · RHI submit 0.40 ms · **75,500 / 115,487 簇（65.4%）** 走 Compute SW 微三角光栅器 · 深度桶 Early-Z **68.0%** · 单图 6-Mip Post-TAA Bloom + 物理大气与 SMRT 软影全程稳定）

## 目录结构

- `crates/`：20 个解耦核心、程序化资产与渲染模块 crate
- `apps/citadel-studio/`：可执行 Studio 与场景装配入口
- `shaders/`：Slang 着色器（Bindless + BDA 统一 ABI）
- `assets/`：自包含分发资产与原作者许可署名（详见 [资产清单](assets/README.md)）
- `captures/`：实验关键帧截图（大体积 `.mp4` / `.gif` 视频由 `.gitignore` 忽略）
- `docs/`：引擎架构方案、接口设计文档、[Cluster DAG / LOD 分层 BVH8 构建与 GPU 运行时筛选算法详解](docs/dag_bvh_culling_algorithms.md) 与 [UE 5.7+ 十五大全模块（材质 / 贴图 / PCG / UAF / Chaos / 光照 / Nanite 体素化 / 几何 / RDG / Vulkan RHI / World Partition & ECS & IO / 多线程与 Task System / Mover 2.0 / 后处理与降噪体积雾 / 编辑器 UI）逻辑与算法深度对比](docs/ue5_source_analysis.md)
