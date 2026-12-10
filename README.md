# New Rust Engine

基于 Rust 2024、Vulkan 1.3（`ash` + `gpu-allocator`）、Slang 着色器、Rapier3D 物理引擎、UE5/6 风格流式大世界 + UAF 动画 + Mover 2.0 以及 `gpui` 编辑器的多模块游戏与渲染引擎。

引擎主干采用 **Game Thread / Render Thread / RHI Thread** 三线程流水线，辅以独立 **Physics Thread**、**IO Streaming Thread** 与无锁 **Task Worker 队列**；Render Thread 将不可变 `RenderSnapshot` 编排为 RDG（Render Dependency Graph），由 Worker 线程并行直录 Vulkan Secondary Command Buffer 并交由 RHI 线程汇总提交。

[架构总览](docs/architecture.md) · [Rust 核心接口规范](docs/rust_interfaces.md) · [UE5 八大子系统源码与算法剖析](docs/ue5_source_analysis.md) · [贡献规范](CONTRIBUTING.md)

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
| Kovir Alpine Fjord & Valdrest Port | 3.2 km × 3.2 km（`25×25 = 625` 块 128m 分块）高山峡湾与中世纪海港流式大世界：14 套 Poly Haven CC0 摄影测量 glTF + 7 套 1K PBR（Diffuse/NormalGL/ARM）贴图、`engine-procgen` 高精度植物学 3D 针叶树与 3D Voronoi 脆性断层红铁矿/玄武岩绝壁、三平面红铁矿/玄武岩/积雪地形、75,000+ 骨骼风动云杉与远景 3D 微体素森林、峡湾云雾光线步进、100 名 UAF 角色与 Rapier3D 港口物理 | [kovir.rs](apps/citadel-studio/src/kovir.rs) · [kovir_assets.rs](apps/citadel-studio/src/kovir_assets.rs) |
| Skybridge Grand Concourse | 1.4 km 浮空群岛流式大世界（128m 分块、320m 物理/动画活跃区、520m 高模保持、1800m 代理地平线、180 名多动作 UAF NPC、Rapier3D 动态碰撞与弹簧弹射） | [skybridge.rs](apps/citadel-studio/src/skybridge.rs) |
| Astral Botanical Citadel | 植物园与圣殿基准场景、24 小时昼夜天体周期、7 类光源实体、多角色巡逻与物理转盘 | [citadel.rs](apps/citadel-studio/src/citadel.rs) |
| 高精度程序化植被、Nanite Assemblies 与 PCG（`engine-procgen`） | 纯 Rust 植物学 3D 针叶树生成（零 Alpha 面片、黄金角叶序、12 骨骼层级主干 + 放射主枝蒙皮 + `QuantizeWeights` 精确求和量化）、**UE 5.7 Nanite Assemblies** 模块化树干 + 3 组可复用 3D 枝叶簇微实例化（`>6×` 唯一几何显存压缩）、3D Voronoi 脆性解理面 + 倾斜岩层红铁矿/玄武岩/花岗岩生成器（含 PBR + 16-bit 置换贴图）、统一混合三角/体素 Cluster DAG + 64 KiB `.pages` 烘焙器与 PCG 生态分布评估器 | [engine-procgen](crates/engine-procgen/src/lib.rs) · [assembly.rs](crates/engine-assets/src/assembly.rs) · [sggx.rs](crates/engine-assets/src/sggx.rs) |
| UE 5.7 解耦几何 ↔ 像素级材质分桶 ↔ 贴图架构（`VisBuffer64` + Per-Pixel Shading Bins + Virtual Textures） | 严格遵循 UE 5.7 **Geometry → Per-Pixel Material → Shadows → Lighting** 解耦流水线：① **几何层（`render-geometry`）** 仅输出统一 64-bit `UVisBuffer64`（高 32-bit Reverse-Z 深度 + 低 32-bit `vis_id`，单次 64-bit `InterlockedMax` 统一硬件与软件光栅化，零 GBuffer 带宽）；② **像素级材质分桶层（`render-material`）** 完整移植 UE `NaniteShadeBinning.usf` 三阶段 **Per-Pixel Shading Binning**（`material_bin_count` → `material_bin_reserve` → `material_bin_scatter`，2×2 Morton Z-Order 像素遍历 + Wave 标量化原子计数），按 6 种 `MaterialShadingBin`（PBR/Toon/Foliage/Water/Emitter/Terrain）生成紧凑 1D 像素队列并以 `[numthreads(64,1,1)]` `vkCmdDispatchIndirect` 执行 `material_resolve.slang`（**100% 活跃 SIMD 通道利用率**、双帧骨骼运动矢量、精确解析 `ddx/ddy` 与 O(1) 体素 `ReverseBrickBits` 反投影）；③ **贴图层（`VirtualTextureSystem` + `virtual_texture.slang`）** 通过不透明 `VirtualTextureId` → 32B `GpuVtDescriptor[]` BDA 表完全解耦逻辑贴图资产与物理 Bindless Mip 缓存及 8×8 解析梯度 SVT 反馈 | [virtual_texture.rs](crates/engine-render-core/src/virtual_texture.rs) · [material_bin_count.slang](shaders/material_bin_count.slang) · [material_bin_scatter.slang](shaders/material_bin_scatter.slang) · [material_resolve.slang](shaders/material_resolve.slang) · [virtual_texture.slang](shaders/virtual_texture.slang) |
| 统一混合三角 + 体素 Cluster DAG、`TSGGX` 微表面法线分布、离线 `.ndag` 缓存与 `ProxyOnly` SGGX 远景快路径 | 完整移植 UE 5.7 `ClusterDAG.cpp::ReduceGroup`、`Cluster.cpp::Voxelize`、`SGGX.h/.ush` 与 `NaniteRasterBinning.usf`，并将 `engine-procgen/src/baker.rs` 与 `engine-assets/src/dag_bvh.rs` 彻底统一：① 同一 DAG 层级内竞争边界锁定 QEM 简化误差与 `VoxelSize`，将植被簇原地烘焙为原生 `MESHLET_FLAG_VOXEL_BRICKS` 簇；② 每候选题素发射 12 条各向同性 Fibonacci 光线累积 3×3 `TSGGX` 协方差张量，经 `CoverageHeap` 最小堆按 `NDF.ProjectedArea(dir)` 向 26 邻域传递覆盖率与法线分布，并将 `ExtraVoxels` 保留至更粗父 DAG 层；③ 按空间 `4×4×4` 砖打包拟合各向同性 `(AvgNormal, Alpha)` 与 UE `ReverseBrickBits`，并序列化为 CRC32 校验的内容寻址 `NDAG` v1 离线缓存（`assets/baked_dag/dag_<hash16>.ndag`，`--bake-dags` 一次性烘焙，启动 **100% 命中零现烘**）；④ **彻底淘汰全部旧立方体网格代理**，`ProxyOnly` 超远区块在 `cluster_instances.slang` 中直接绕过 4 级 BVH8 遍历，按屏幕像素误差直出统一 DAG 的 SGGX 体素簇；⑤ GPU 剔除阶段按对数 `depthToBucket(view_z)`（64 桶）执行 Blelloch 前缀和 + Wave 标量化散布，驱动 HW Mesh Shader 与 Compute SW 严格从前往后光栅化并接入解析 SGGX 微表面双面植被 BRDF（`lighting_direct.slang`） | [dag_bvh.rs](crates/engine-assets/src/dag_bvh.rs) · [baker.rs](crates/engine-procgen/src/baker.rs) · [sggx.rs](crates/engine-assets/src/sggx.rs) · [cluster_instances.slang](shaders/cluster_instances.slang) · [brick_soft_rast.slang](shaders/brick_soft_rast.slang) · [lighting_direct.slang](shaders/lighting_direct.slang) |
| Two-Pass Hi-Z 遮挡剔除（统一 HW + SW `VisBuffer64` 深度） | 两阶段 Reverse-Z Hi-Z 金字塔直接读取 `vis64_buf` 高 32-bit 深度（`hiz_build.slang`），自动同时涵盖硬件 Mesh/Vertex 与软件 Compute 光栅化遮挡体；GPU `skinBvhNodeBounds` / `skinClusterBounds` 实时蒙皮包围盒视锥与上帧 Hi-Z 剔除 + 当帧 Hi-Z 补画恢复（零误剔除闪烁），同步输出 Cluster-LOD GPU 需求掩码驱动虚拟几何流式加载 | [hiz_build.slang](shaders/hiz_build.slang) · [cluster_bvh.slang](shaders/cluster_bvh.slang) · [cluster_occlusion.slang](shaders/cluster_occlusion.slang) · [render-geometry](crates/render-geometry/src/lib.rs) |
| Virtual Shadow Maps（VSM）与 SVT/几何流式 | 5 级相机中心世界对齐 VSM Clipmap（320 虚拟页 → 256 块 128×128 R32F 物理缓存页池 `2048×2048`，精确太阳方向哈希零漂移无闪烁，静止太阳 100% 缓存命中）+ 8×8 解析梯度 SVT 虚拟纹理反馈（64 KiB 物理瓦片池 + 间接页表）+ 专用 Transfer 队列异步 DMA 与 64 KiB 虚拟几何 `.pages` 工作守恒配额流式推送（`GpuOnly` 原子计数 + 帧末单次 DMA 回读） | [vsm_mark.slang](shaders/vsm_mark.slang) · [vsm_allocate.slang](shaders/vsm_allocate.slang) · [streaming.rs](crates/engine-render-core/src/streaming.rs) |
| 完整 UE Nanite Skinning 骨骼植被（零 WPO） | 彻底移除顶点 WPO，移植 UE `NaniteEncodeSkinning` + `NaniteVertexDeformation.ush`：全部植被采用 **12 骨骼层级树干 + 放射枝干骨架**（5 节树干 + 4 根低枝 + 3 根高枝，`QuantizeWeights` 精确求和 255 量化）、每簇编码 `ClusterBoneInfluences` / `VoxelBoneInfluences` 与每砖主导 `Brick.BoneIndex`，GPU 端双帧当前 + 上帧骨骼矩阵表（`skin_offset` / `prev_skin_offset`）同步驱动三角 Meshlet 顶点蒙皮、体素砖逆矩阵 `ReconstructVoxel` 与精确骨骼级 TAA 运动矢量 | [foliage.rs](crates/engine-assets/src/foliage.rs) · [common.slang](shaders/common.slang) · [brick_mesh.slang](shaders/brick_mesh.slang) |
| 空间流式与 64 KiB Arena | 预分配 64 KiB SoA 内存块、O(1) 实体跨区迁移与零碎片卸载、四态流式驻留 | [engine-world](crates/engine-world/src/world.rs) |
| UAF 动画 + Mover 2.0 | 24D→6D PCA KD-Tree Motion Matching、弹簧阻尼 Inertialization、SkewWarp Motion Warping、双帧并行蒙皮烘焙 | [engine-uaf](crates/engine-uaf/src/traits.rs) · [engine-mover](crates/engine-mover/src/mover.rs) |
| 模块化渲染管线与 RDG | 独立 `render-geometry`（Depth-Bucketed Vis64）→ `render-material`（3-Pass 像素级 6 Bin 延迟材质 + VirtualTexture）→ `render-shadow`（5 级 VSM + 粗 LOD 三角/体素砖阴影）→ `render-lighting`（含解析 SGGX 微表面植被光照）→ `render-denoise` → `render-effects`（峡湾高度雾 + 悬崖云雾）→ `render-post`（TAA + ACES + CAS） | [engine-render-core](crates/engine-render-core/src/rdg.rs) · [render_thread.rs](crates/engine-runtime/src/render_thread.rs) |
| Vulkan 1.3 RHI 与 Bindless | 独立 RHI 线程、`VK_EXT_mesh_shader` + 64-bit Buffer Atomics + `vkCmdDispatchIndirect`、Worker 并行 Secondary Command Buffer、专用 Transfer 队列异步 DMA 网格与 64 KiB 虚拟页上传、非阻塞 Swapchain 缩放 | [engine-rhi-vulkan](crates/engine-rhi-vulkan/src/rhi_thread.rs) |
| `gpui` 编辑器界面 | 无锁三缓冲遥测桥接、独立原生 Win32 Vulkan 视口、实时渲染开关与实体检查器 | [engine-ui](crates/engine-ui/src/studio.rs) |

## 实测参考（NVIDIA GeForce RTX 5070 · 1920×1080）

- **离线统一 SGGX DAG 烘焙（`--bake-dags`）**：全三场景共 **206 份** 内容寻址 `NDAG` v1 缓存（含 28 套植被 SGGX 体素 DAG、10,038 块 `4×4×4` 砖、31,614 个 SGGX 单元，总占用 **69.22 MiB**），全量冷烘仅 **4.05 s**，运行时全部三场景 **100% 离线缓存命中（0 misses，零现烘）**。
- **Kovir Alpine Fjord（3.2 km × 3.2 km · 625 分块）**：26,435 活跃实体、源场景 112.24M 主通道 / 224.49M 总三角形/帧（75 套统一混合三角/体素 DAG+BVH8 资产 / 14,003 DAG 实例，`NDAG` 缓存 `75/75` 命中，GPU 预热仅 **0.36 s**；9,522 株 12 骨骼双帧 Nanite Skin 植被 + 3,664 株 `ProxyOnly` SGGX 远景体素、100 名 UAF NPC），全管线实测：**101.0 FPS（9.90 ms/frame）**（GT 7.40 ms · RT 2.80 ms · RHI submit 0.30 ms · BVH8 遍历 133,160 节点/帧 · 41,394 三角 Meshlet/帧且集群级 Two-Pass Hi-Z 净剔除 **53.3%** · `ProxyOnly` 快路径直出 58,084 体素候选/帧，主通道渲染 38,849 体素簇 → 14,085 HW + 139,662 Compute SW `4×4×4` SGGX 砖/帧且**深度桶前向后 Early-Z 拒绝率 89.2%** · 像素级材质分桶精准着色 **1,724,285 px/f（83.2% 屏幕、100% 活跃 SIMD 通道）** · 89 套独立注册虚拟贴图 · 主通道实绘降至 **1.14M 三角/帧（98.5× 缩减）** · 静态太阳 VSM 100% 命中，闪烁审计仅 `0.47% >8/255` / `0.17% >22/255`；半岛城堡视角仅 `0.19%` / `0.03%`）
- **Skybridge Grand Concourse（1.4 km · 110 分块）**：180 名双帧 UAF 蒙皮卡通描边 NPC、2,628 实体、源场景 26.43M 主通道 / 52.86M 总三角形/帧（47 套 DAG+BVH8 资产、`NDAG` 缓存 `47/47` 命中、GPU 预热 **0.20 s** / 2,267 实例），全管线实测：**114.0 FPS（8.77 ms/frame）**（GT 4.48 ms · RT 0.65 ms · RHI submit 0.23 ms · BVH8 遍历 96,450 节点/帧 · `ProxyOnly` 快路径 1,668 体素候选/帧 · 4,636 体素簇 → 679 HW + 43,995 SW 砖/帧且 Early-Z 拒绝 **64.3%** · 像素级材质分桶精准着色 **1,487,643 px/f（71.7% 屏幕、100% SIMD）** · 主通道实绘降至 **2.62M 三角/帧（10.1× 缩减）**）
- **Astral Botanical Citadel（圣殿与植物园基准场景）**：160 名双帧 UAF NPC、2,358 实体、源场景 31.88M 主通道 / 63.75M 总三角形/帧（72 套 DAG+BVH8 资产、`NDAG` 缓存 `72/72` 命中、GPU 预热 **0.22 s** / 2,265 实例），全管线实测：**130.4 FPS（7.67 ms/frame）**（GT 3.98 ms · RT 0.60 ms · RHI submit 0.24 ms · `ProxyOnly` 快路径 414 体素候选/帧 · 4,437 体素簇 → 3,416 HW + 43,530 SW 砖/帧且 Early-Z 拒绝 **76.2%** · 像素级材质分桶精准着色 **1,555,259 px/f（75.0% 屏幕、100% SIMD）**）

## 目录结构

- `crates/`：20 个解耦核心、程序化资产与渲染模块 crate
- `apps/citadel-studio/`：可执行 Studio 与场景装配入口
- `shaders/`：Slang 着色器（Bindless + BDA 统一 ABI）
- `assets/`：自包含分发资产与原作者许可署名（详见 [资产清单](assets/README.md)）
- `captures/`：实验关键帧截图（大体积 `.mp4` / `.gif` 视频由 `.gitignore` 忽略）
- `docs/`：引擎架构方案、接口设计文档与 [UE 5.7+ 八大子系统（材质 / 贴图 / PCG / UAF / Chaos / 光照 / Nanite 体素化 / 几何与 GPUScene）源码与算法深度剖析](docs/ue5_source_analysis.md)
