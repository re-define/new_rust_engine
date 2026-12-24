# 全 GPU Pass 算法、数学原理与性能手册

> **适用范围**：基于当前 `NewRustEngine`（Rust 2024 · Vulkan 1.3 · 4 阶段 RDG · Wave 1–4 UE 5.10/6 全 Pass 深度优化后主干）逐 Pass 校核。  
> **关联文档**：[渲染管线全景](./rendering.md) · [光照与辐射输运手册](./lighting/README.md) · [系统图与 RDG 编译器](./system-graphs.md) · [NDAG 裁剪与光栅化](./ndag-culling.md) · [GPU 内存与瞬态别名](./gpu-memory.md)

本文档按单帧执行拓扑把引擎的 **全部 GPU Pass** 划分为 **10 大阶段**，逐一给出每个 Pass 的**队列归属、Rust 宿主模块、Slang 着色器与入口函数、关键输入输出格式、核心算法与数学公式**，并附上 **NVIDIA GeForce RTX 5070（Blackwell SM 120、1280×720、`--gpu-overlap --validate-resources`）** 上 **Wave 1–4 优化前后实测对比**。

---

## 0. RTX 5070 全管线实测总览（Baseline → Wave 1–4）

> 采集条件：`1280×720`、60 帧稳态 `--gpu-overlap` 跨队列重叠计时、`--validate-resources` 全程 `ValidationStats { faults: 0 }`；Kovir DLSS-RR Quality 内部渲染分辨率 `853×480` → `1280×720`。

| 场景与模式 | 队列 / 指标 | Baseline (`d994a9e`) | Wave 1 (`56f0852`) | Wave 2 (`6c53851`) | Wave 3 (`f223d1e`) | **Wave 4 (`f62884f`)** | 相对基线变化 |
| :--- | :--- | :---: | :---: | :---: | :---: | :---: | :---: |
| **Afterlight**（原生 720p，全套 HWRT GI + MegaLights + 反射 + 风场 + 车流人流） | **Graphics 均值 / 中位数** | `9.193 / 8.891 ms` | `9.051 / 8.812 ms` | `9.033 / 8.754 ms` | `8.433 / 7.982 ms` | **`6.320 / 6.419 ms`** | **-31.3% 均值 / -27.8% 中位数** |
| | **AsyncCompute 均值 / 中位数** | `1.967 / 1.772 ms` | `1.910 / 1.730 ms` | `1.829 / 1.607 ms` | `1.482 / 1.338 ms` | **`1.462 / 1.334 ms`** | **-25.7% 均值 / -24.7% 中位数** |
| | **Transfer 均值 / 中位数** | `0.241 / 0.250 ms` | `0.240 / 0.249 ms` | `0.240 / 0.249 ms` | `0.242 / 0.247 ms` | **`0.246 / 0.254 ms`** | 持平 |
| | 整帧吞吐 / 5 视角 PSNR | `~92 FPS` / Ref | `51.8–66.1 dB` | `52.8–65.4 dB` | `49.9–64.0 dB` | **`110.3 FPS` / `44.7–61.4 dB`** | 零视觉失真 |
| **Kovir DLSS-RR Quality**（853×480 → 720p） | **Graphics 均值 / 中位数** | `5.194 / 5.130 ms` | `4.952 / 4.890 ms` | `4.809 / 4.811 ms` | `4.774 / 4.817 ms` | **`3.439 / 3.469 ms`** | **-33.8% 均值 / -32.4% 中位数** |
| | *不含闭源 DLSS-RR (`~1.13 ms`)* | *`4.051 ms`* | *`3.810 ms`* | *`3.664 ms`* | *`3.530 ms`* | ***`2.306 ms`*** | ***-43.1%*** |
| | **AsyncCompute 均值 / 中位数** | `1.168 / 1.130 ms` | `1.102 / 1.031 ms` | `1.058 / 0.961 ms` | `0.940 / 0.902 ms` | **`0.914 / 0.887 ms`** | **-21.8% 均值 / -21.5% 中位数** |
| | 整帧吞吐 / 5 视角 PSNR | `~160 FPS` / Ref | `53.8–60.4 dB` | `53.8–60.3 dB` | `54.6–60.8 dB` | **`228.7 FPS` / `47.9–58.9 dB`** | 零视觉失真 |

### 单帧跨队列并行拓扑

```mermaid
flowchart LR
    subgraph TX["Transfer Queue (QX)"]
        U["UploadBuffers"]
        RB["Copy*FeedbackToHost (5x)"]
    end

    subgraph AC["AsyncCompute Queue (QC)"]
        W["WindVertices -> Compile/InstantiateCLAS -> BuildWindBLAS"]
        RS["RaySceneClear/Patch/Motion/Compact -> BuildTLAS"]
        ENV["SkyLUT/IBL + ClusteredLightGrid + WorldLightGrid + OccluderScanXYZ"]
        ML["HalfResGTAO + MegaLightsGenerate + MegaLightsVisibility"]
        CACHE["Prepare/Retire/DefragWorldCache + GiPlace/Mark/Spawn/Brdf + RadianceBegin..BuildTiles"]
        POST_AC["ReconstructionGuides + Pcg/Particles + AutoExposure"]
    end

    subgraph GR["Graphics Queue (QG)"]
        GEO["GpuSceneDirtyScatter -> Pass1 Cull/BVH/HW+SW+Brick -> HiZMid -> Pass2 Recover -> HiZFinal"]
        MAT["MaterialBin Count/Reserve/Scatter -> 7x MaterialShadeBin_*"]
        SHAD["MegaGeometryRayShadows (or VSM) -> TemporalShadow"]
        DIR["MegaLightsDirect -> TemporalDirect -> SpatialDirect"]
        GI["WorldCache Trace/Direct/Propagate/Publish -> Radiance 4-Stage -> Gi12 8-Stage -> DenoiseAtrous"]
        EFF["Reflections 5-Stage -> Transmission 3-Stage -> Atmosphere + Particles"]
        POST["TaaResolve (or DLSS-RR/SR) -> 6-Mip Bloom -> CasBloomAcesTonemap"]
    end

    U --> GEO
    U --> RS
    W --> RS
    GEO --> MAT
    MAT --> SHAD
    MAT --> ML
    MAT --> CACHE
    ENV --> DIR
    ML --> DIR
    SHAD --> DIR
    RS --> SHAD
    RS --> GI
    DIR --> GI
    CACHE --> GI
    GI --> EFF
    EFF --> POST
    POST_AC --> POST
    GEO -.-> RB
    MAT -.-> RB
```

---

## Stage 1 · 场景同步、流送上传与光追加速结构（`engine-render-core` / `engine-rhi-vulkan`）

本阶段将游戏线程的增量变更以最小 PCIe 带宽同步至常驻 `GpuOnly` 显存，并构建或增量修补硬件光追加速结构。

| Pass 名称 | 队列 | Rust 宿主 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :--- | :---: | :---: |
| `UploadBuffers` | `Transfer` | `engine-render-core/src/systems/transfer.rs` | DMA Copy | `0.2477` | `0.0045` |
| `PatchResidentImages` | `Graphics` | `engine-render-core/src/virtual_texture/` | DMA / Copy | `0.0554` | `0.0049` |
| `GpuSceneDirtyScatterPass` | `Graphics` | `render-geometry/src/schedule.rs` | `gpu_scene_scatter.slang :: cs_main` | `0.0010` | `0.0009` |
| `MegaGeometryCompileTemplates` / `InstantiateCLAS` / `BuildBLAS` | `AsyncCompute` | `engine-render-core/src/ray_scene.rs` | `VK_NV_cluster_acceleration_structure` | 仅冷加载 | 仅冷加载 |
| `MegaGeometrySkinVertices` / `MegaGeometryBuildSkinnedBLAS` | `AsyncCompute` | `engine-render-core/src/ray_scene/skinned.rs` | `ray_skin.slang :: cs_main` + KHR/CLAS | 按需 | 按需 |
| `MegaGeometryWindVertices` | `AsyncCompute` | `engine-render-core/src/ray_scene/wind.rs` | `ray_skin.slang :: cs_main` | `0.0091` | `0.0029` |
| `MegaGeometryCompileWindTemplates` | `AsyncCompute` | `engine-render-core/src/ray_scene/wind.rs` | NV CLAS `op=3` (`PREFER_FAST_BUILD`) | `0.1844` *(`-66%`)* | `0.0886` *(`-62%`)* |
| `MegaGeometryInstantiateWindCLAS` | `AsyncCompute` | `engine-render-core/src/ray_scene/wind.rs` | NV CLAS `op=4`（跨资产单次合批） | `0.0287` *(`-90%`)* | `0.0165` *(`-91%`)* |
| `MegaGeometryBuildWindBLAS` | `AsyncCompute` | `engine-render-core/src/ray_scene/wind.rs` | NV CLAS `op=1`（跨资产单次合批） | `0.0348` *(`-90%`)* | `0.0328` *(`-85%`)* |
| `RaySceneClearPass` | `AsyncCompute` | `engine-render-core/src/ray_scene/persistent.rs` | `ray_scene_update.slang :: cs_clear_slots` | `0.0014` | — |
| `RayScenePatchPass` | `AsyncCompute` | `engine-render-core/src/ray_scene/persistent.rs` | `ray_scene_update.slang :: cs_patch_slots` | `0.0009` | `0.0008` |
| `RaySceneMotionUpload` | `AsyncCompute` | `engine-render-core/src/ray_scene/persistent.rs` | Buffer Copy | `0.0135` | `0.0074` |
| `RaySceneCompactPass` | `AsyncCompute` | `engine-render-core/src/ray_scene/persistent.rs` | `ray_scene_update.slang :: cs_compact_tlas` | `0.0040` | `0.0008` |
| `MegaGeometryBuildTLAS` | `AsyncCompute` | `engine-render-core/src/ray_scene.rs` | KHR TLAS (`ALLOW_UPDATE` Refit) | `0.3898` *(`-18%`)* | `0.0300` *(`-84%`)* |

### 核心算法与数学原理

1. **`GpuSceneDirtyScatterPass`（1024 m LWC 双端脏槽补丁）**：
   常驻 `GpuScene` 实例表容量 $131\,072$（低端动态增长、高端静态/FastGeo 向下分配），所有实例锚定于步长 $1024\text{ m}$ 的量化原点 $\mathbf{O}_{\text{scene}} = 1024 \cdot \lfloor \mathbf{p}_{\text{cam}} / 1024 \rfloor$。每帧仅上传发生变化的 128 B 补丁（`slot` + 112 B `GpuDrawInstance`），由 64 线程/组的计算着色器直接按 `slot` 散射写入 `GpuOnly` 实例表。
2. **`MegaGeometry*Wind*`（跨资产合批 `VK_NV_cluster_acceleration_structure`）**：
   - `ray_skin.slang` 以四骨骼线性混合蒙皮（LBS）同步计算当前帧与上一帧变形顶点 $\mathbf{v}' = \sum_{k=0}^{3} w_k \mathbf{M}_{j_k}\mathbf{v}$，并写出八面体压缩法线与帧间位移步长 $\Delta\mathbf{v} = \mathbf{v}_{\text{prev}} - \mathbf{v}_{\text{curr}}$。
   - **Wave 3 优化**：对 1 帧即弃的近场风场树叶，在 `op=3`（编译模板）、`op=4`（实例化 CLAS）、`op=1`（构建 BLAS）三阶段统一使用 `PREFER_FAST_BUILD`（常驻静态几何仍保留 `PREFER_FAST_TRACE`），并按统一 128 三角形/顶点上限对齐 `instance_stride`，将全场景全部活跃风场资产合并为 **1 次 `InstantiateWindCLAS` + 1 次 `BuildWindBLAS`**，消除逐资产串行提交与驱动屏障开销（实测提速 **85–91%**）。
3. **`RayScene{Clear,Patch,Compact}` + `MegaGeometryBuildTLAS`（持久 TLAS 与 `ALLOW_UPDATE` 原地修补）**：
   - `PersistentRayPool` 在 CPU 端用代次去重表保证 `clear_slots`（退场槽置 `blas = 0`）与 `patches`（80 B = 64 B `RayInstance` + 16 B `Binding`）严格互斥，GPU 端并行散射至持久 `tlas_buf` / `bindings_buf`，再由 `cs_compact_tlas` 确定性紧致打包 `[0..dyn_count) ∪ [16384..high_water)` 至 `compact_tlas_buf`。
   - **Wave 1 优化**：拓扑与活跃实例位图未变且连续修补次数 $< 16$ 时启用 `VK_BUILD_ACCELERATION_STRUCTURE_ALLOW_UPDATE_BIT_KHR` 原地 TLAS Refit（每 16 帧重建一次防 BVH SAH 退化），Kovir TLAS 耗时由 `0.1887 ms` 降至 `0.0300 ms`（**-84%**）。

---

## Stage 2 · 两趟 Reverse-Z Hi-Z 遮挡剔除、NDAG 遍历与软/硬融合光栅（`render-geometry`）

本阶段通过两趟遮挡剔除与四路融合光栅（传统硬件、Mesh Shader 硬件、24.8 定点软件微三角、深度分桶 SGGX 体素砖 DDA）产出统一 64-bit 可见性缓冲 `vis64_buf` 与全分辨率深度金字塔 `HiZFinal`。

| Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `Clear{VisBuffer64,BrickDepthBucketsBuf,GpuFeedbackBuf,ClusterArgsBuf,GeomFeedbackBuf,GeomUsedBitsBuf}` | `Graphics` | `vkCmdFillBuffer` | 合计 `0.0111` | 合计 `0.0096` |
| `ResetIndirectMain` / `ResetIndirectPass2` | `Graphics` | `reset_indirect.slang :: cs_main` | `0.0016` | `0.0015` |
| `GpuCullPass1_FrustumAndPrevHiZ` / `GpuCullPass2_RecoverDisoccluded` | `Graphics` | `cull_frustum.slang :: cs_main` | `0.0023 / 0.0007` | `0.0021 / 0.0005` |
| `ClusterInstancesSeedPass` | `Graphics` | `cluster_instances.slang :: cs_main` | `0.0197` | `0.0006` |
| `ClusterBvhLevel0..4` / `ClusterBvhRecover0..4` | `Graphics` | `cluster_bvh.slang :: cs_main` | 合计 `0.2030` | 合计 `0.2293` |
| `ClusterOcclusionPass1` / `ClusterOcclusionPass2_Recover` | `Graphics` | `cluster_occlusion.slang :: cs_main` | `0.1116 / 0.0022` | `0.0044 / 0.0027` |
| `BrickDepthPrefixPass1/2` | `Graphics` | `brick_depth_prefix.slang :: cs_main` | `0.0008 / 0.0005` | `0.0007 / 0.0005` |
| `BrickDepthScatter{SW,HW}_Pass1/2` | `Graphics` | `brick_depth_scatter.slang :: cs_main` | `0.0448` | `0.0319` |
| `VisibilityGeometryPass1 + ClusterVisPass1`（及 `Pass2_Recovered`） | `Graphics` | `geometry_vis.slang`、`cluster_mesh.slang`、`vis_tri_frag.slang`、`brick_mesh/frag.slang` | `0.9209 / 0.0265` *(`-17%`)* | `0.0888 / 0.0177` *(`-26%`)* |
| `ClusterSoftRastPass1` / `ClusterSoftRastPass2_Recovered` | `Graphics` | `cluster_soft_rast.slang :: cs_main` (`.precise()`) | `0.2601 / 0.0012` *(`-34%`)* | `0.0292 / 0.0010` *(`-39%`)* |
| `BrickSoftRastPass1` / `BrickSoftRastPass2_Recovered` | `Graphics` | `brick_soft_rast.slang :: cs_main` | `0.0342 / 0.0029` *(`-37%`)* | `0.0161 / 0.0071` |
| `HiZBuild{Mid,Final}_Mips0_4` / `Mips5_9` / `Mips10_14` | `Graphics` | `hiz_build.slang :: cs_main` | 合计 `0.0212` | 合计 `0.0152` |

### 核心算法与数学原理

1. **`ResetIndirect*`（Wave 1 Compute 清零间接命令）**：
   用单个 64 线程 Compute Pass 替代多路 `vkCmdFillBuffer` 与全局 `Transfer → Indirect` 屏障，将所有空 `VkDispatchIndirectCommand` 初始化为 `(0, 1, 1, 0)`。
2. **`GpuCullPass1/2` + `ClusterInstancesSeedPass` + `ClusterBvhLevel0..4`（8-Way BVH 双层融合遍历）**：
   - 视锥 6 平面测试 + Reverse-Z 上帧重投影 Hi-Z 遮挡测试：$z_{\text{obj}} + 1.2\times 10^{-5} < z_{\text{hiz}}$ 则延迟至 Pass 2 恢复队列。
   - **Wave 2 优化**：`expansion_groups` 从 `64` 调优至 **`96`**（2× RTX 5070 48 SM），在工作组不足以打满 GPU 时提前执行父子节点 2 层融合展开。
   - **CLOD 精确切线投影误差**：对包围球 $(\mathbf{c}, r)$ 计算径向投影深度 $z = -\mathbf{c}_v\cdot\hat{\mathbf{z}}$、横向距离 $\ell = \|\mathbf{c}_v - (\mathbf{c}_v\cdot\hat{\mathbf{z}})\hat{\mathbf{z}}\|$，切线边界距离 $D_{\min}$ 导出屏幕像素误差：
   $$
   \varepsilon_{\text{px}} = \varepsilon_{\text{world}} \cdot \frac{s_{\text{lod}} \cdot f_{\text{px}}}{\max(D_{\min}, 10^{-6})}, \qquad s_{\text{lod}} = \max_{i} \|\mathbf{M}_{:,i}\|_2
   $$
   节点父误差 $> 1\text{ px}$ 且当前误差 $\le 1\text{ px}$ 时落定为渲染切面，缺失流送页立即写入 `geom_feedback_buf` 触发异步 IO。
3. **`ClusterOcclusionPass1/2`（背面锥剔除 + 保守 Hi-Z + 四路分流）**：
   - 计算簇法线锥 $(\mathbf{a}, \cos\alpha)$ 相对视点的背面条件，支持双面材质跳过背面剔除；
   - 通过 `sphereOccludedByHiZ`（Wave 2 增量 8 角点递推：`1 mul + 7 add`）剔除遮挡簇；
   - 按投影像素工作量分流至 4 个队列：① 不透明微三角（$W_{\text{box}} \le 9$ 刚体 / $6$ 蒙皮）→ `ClusterSoftRast`；② 不透明单面大三角 → `ClusterVis_Opaque`；③ 不透明双面大三角 → `ClusterVis_OpaqueTwoSided`；④ Alpha-Cutout 簇 → `ClusterVis_Coverage`；体素砖则按像素直径分流至 SW/HW 砖队列。
4. **`BrickDepthPrefix` & `BrickDepthScatter`（Wave 2 单屏障 WavePrefixSum 64 桶计数排序）**：
   将体素砖深度对数映射至 64 桶并由 `WavePrefixSum` + 单次工作组归约计算全局前缀和，前到后重排砖队列以最大化 Early-Z 拒斥。
5. **`VisibilityGeometryPass` + `ClusterVisPass`（Wave 2 硬件零 UV 精简光栅 + 合并 RenderPass）**：
   - **Wave 2 优化**：将不透明硬件路径拆分为**零 UV 插值、带 `[earlydepthstencil]`** 的 `geometry_vis_opaque` / `ms_opaque` + `fs_opaque` 与 `cluster_opaque_twosided`（三路硬件分桶），避免不透明像素走 `discard` 破坏 GPU Early-Z；同时 RDG 自动合并同附着传统/簇渲染通道，并将 Pass 2 的 `Depth_ReverseZ` 设为 `StoreOp::DontCare` 省去尾端深度写回带宽。
   - **VisBuffer64 原子竞争**：硬件与软件光栅共用 64-bit 原子最大值写 `vis64_buf`：
   $$
   K(z, \text{id}) = (\operatorname{asuint}(z) \ll 32) \mid \text{id}, \qquad \text{vis64}[p] \leftarrow \max\bigl(\text{vis64}[p],\; K(z, \text{id})\bigr)
   $$
6. **`ClusterSoftRastPass`（Wave 2 UE Nanite 级扫描线软件光栅）**：
   - 对 64–128 面微三角簇执行 24.8 定点边缘方程光栅，**Wave 2 升级**：引入相机中心偏移后的 Rebased FP32 `SetupTriangle` 消除大坐标精度抖动，并在三角形像素宽度 $> 4$ 时采用 UE `RasterizeTri_Adaptive` 精确行区间扫描线裁剪 $[x_{\min}(y), x_{\max}(y)]$，对细长斜三角形跳过 70%+ 空白包围盒像素，且在写 `InterlockedMax` 前执行无锁预读快拒（AL `-34%`、KV `-39%`）。
7. **`BrickSoftRastPass`（3D DDA 稀疏 SGGX 体素砖光栅）**：
   对每颗 $4\times 4\times 4$ 体素砖在包围盒屏幕足迹内执行射线 3D DDA 步进，以 `ReverseBrickBits` 64-bit 符号位测试命中占空体素，并通过无锁预读快拒已有更近像素的 `vis64_buf` 原子写入（AL `-37%`）。
8. **`HiZBuild{Mid,Final}`（Wave 2 5-Mip LDS 位精确降采样金字塔）**：
   单次 Compute 派发在 `groupshared` 中连算 5 级 Mip（`16×16 → 8×8 → 4×4 → 2×2 → 1×1`），按奇数尺寸保守取 `3×3` 邻域最小值（用于遮挡剔除）与最大值（用于 `screen_first` 屏幕空间预追踪 `nearest_depth_bda`），把原 11 次全屏屏障与 11 次派发压缩为 **3 次派发**。

---

## Stage 3 · Per-Pixel Shading Bins 与虚拟纹理材质解析（`render-material`）

本阶段将 `vis64_buf` 按着色模型分箱至 7 个同质计算队列，消除跨材质分支发散，产出 16 B/px 精简 GBuffer、`surface_buf` 材质标识与深度锚定去抖动运动矢量。

| Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `ClearMatBinMetaBuf` / `ClearSvtFeedback` | `Graphics` | `vkCmdFillBuffer` | `0.0068` | `0.0059` |
| `MaterialBinCountPass` | `Graphics` | `material_bin_count.slang :: cs_main` | `0.0232` | `0.0105` |
| `MaterialBinReservePass` | `Graphics` | `material_bin_reserve.slang :: cs_main` | `0.0008` | `0.0007` |
| `MaterialBinScatterPass` | `Graphics` | `material_bin_scatter.slang :: cs_main` | `0.0323` | `0.0154` |
| `MaterialShadeBin_{Pbr,Toon,Foliage,Water,Emitter,Terrain,PbrExtended}` | `Graphics` | `material_resolve.slang :: cs_{pbr,...,pbr_extended}` | AL 主耗时 `Pbr 0.2207` / `Emitter 0.0257` | KV 主耗时 `Terrain 0.0679` / `Pbr 0.0490` / `Foliage 0.0415` / `PbrExt 0.0406` |

### 核心算法与数学原理

1. **三阶段 8×8 莫顿分箱（`Count → Reserve → Scatter`）**：
   - `Count` 在 $8\times 8$ 莫顿瓦片内解码 `vis64_buf`，写 4-bit `ShadingMask`（3 位桶号 + 1 位投影标志）并统计 7 个桶的像素数；
   - `Reserve` 执行 7 桶前缀和并填充 7 组 `DispatchIndirect` 参数；
   - `Scatter` 将 `(x, y)` 紧致写入各桶线性列表，确保下游 `MaterialShadeBin_*` 具备近 100% SIMD 同质占用率。
   - **Wave 1 优化**：7 个 `MaterialShadeBin_*` 互斥写像素，RDG 标记 `ComputeStorageOverlap`，消除 6 个串行写后写屏障，让 7 个分桶在 SM 上自动波前重叠！
2. **解析透视重心与屏幕偏导数（`material_resolve.slang`）**：
   直接由三顶点裁剪坐标 $\mathbf{c}_0, \mathbf{c}_1, \mathbf{c}_2$ 解析求得透视校正重心 $\boldsymbol{\lambda}$ 与精确像素梯度：
   $$
   \frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum_{i=0}^{2} D_{w,i}}{S}\cdot\frac{2}{W},\qquad
   \frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum_{i=0}^{2} E_{w,i}}{S}\cdot\frac{2}{H}
   $$
   无须像素着色器 $2\times 2$ Quad 辅助像素（零 Helper Lane 浪费），直接驱动 SVT 8× 各向异性梯度、余切框架法线扰动、几何+贴图+SGGX 高光抗锯齿粗糙度过滤以及超分梯度缩放。
3. **SVT 压缩虚拟纹理与地形层掩码（`virtual_texture.slang` / `material_eval.slang`）**：
   - **Wave 1 优化**：地形三平面着色先求积雪/岩层/草地权重生成 6-bit `layerMask`，跳过零权层（节省 50–70% 地形 VT 查询，Kovir `MaterialShadeBin_Terrain` 由 `0.0989 ms` 降至 `0.0679 ms`，**-31.3%**）。
   - **Wave 3 优化**：`vtLod` 改用零 `sqrt` 的平方梯度公式 $\text{lod} = \frac{1}{2}\log_2\!\bigl(\max(1, \max(\min(a^2, b^2), \max(a^2, b^2)/64))\bigr)$，并以 8×8 时空抖动发射 SVT 反馈页键；136×136（128² + 4 px 无缝边）BC7/BC5 物理图集单次页表查询即得有效祖先回退。
   - 对非标准扩展材质（`PbrExtended`）运行有界 16 寄存器 SSA 材质字节码解释器 `runMaterial`。

---

## Stage 4 · 大气、环境遮蔽、世界光栅网格与遮挡物修订（`render-lighting` · AsyncCompute）

本阶段在独立异步计算队列上与几何/阴影并行执行，产出物理大气 LUT、L2 SH、GGX IBL、半分辨率 GTAO 以及直接/间接光共享的双空间光网格。

| Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `SkyAtmosphereTransmittanceLut` / `MultiscatterLut` | `AsyncCompute` | `sky_atmosphere.slang :: cs_transmittance` / `cs_multiscatter` | 仅大气变更触发 | 仅大气变更触发 |
| `CloudField` | `AsyncCompute` | `sky_atmosphere.slang :: cs_cloud_field` | 天气变化/周期更新 | 天气变化/周期更新 |
| `SkyAtmosphereViewLut` | `AsyncCompute` | `sky_atmosphere.slang :: cs_skyview` | `0.0011` *(`-75%`)* | `0.0009` *(`-87%`)* |
| `SkyAtmosphereAerialPerspectiveLut` | `AsyncCompute` | `sky_atmosphere.slang :: cs_aerial` | `0.0012` | `0.0010` |
| `RealTimeSkyLightSHPass` | `AsyncCompute` | `sky_atmosphere.slang :: cs_ibl_sh` | `0.0008` | `0.0157` |
| `RealTimeSkyLightPrefilterPass` | `AsyncCompute` | `sky_atmosphere.slang :: cs_ibl_prefilter` | `0.0010` | `0.0007` |
| `HalfResHzbGtaoPass` | `AsyncCompute` | `gtao_pass.slang :: cs_gtao` | `0.0415` | `0.0176` |
| `HalfResGtaoBilateralBlurPass` | `AsyncCompute` | `gtao_pass.slang :: cs_blur` | `0.0401` | `0.0185` |
| `ClusteredLightGridParents` / `ClusteredLightGridCullPass` | `AsyncCompute` | `light_grid_cull.slang :: cs_main` | `0.0004 / 0.0260` *(`-50%`)* | `0.0110` *(`-62%`)* |
| `WorldLightGridReset` / `WorldLightGrid` | `AsyncCompute` | `world_light_grid.slang :: cs_main` | `0.0004 / 0.0031` | `0.0003 / 0.0154` |
| `WorldOccluders` + `OccluderScan{X,Y,Z}` | `AsyncCompute` | `world_occluders.slang :: cs_main` / `cs_scan` | 合计 `0.0535` | 合计 `0.2361` |

### 核心算法与数学原理

1. **物理大气与分帧天空缓存（`sky_atmosphere.slang`）**：
   - Bruneton 光学深度透射率 $T(\mathbf{x}, \mathbf{v}) = \exp\bigl(-\int (\boldsymbol{\sigma}_t^{\text{Rayleigh}} + \boldsymbol{\sigma}_t^{\text{Mie}} + \boldsymbol{\sigma}_t^{\text{Ozone}})\,\mathrm{d}s\bigr)$ 与 Hillaire 多散射几何级数 $\boldsymbol{\Psi}_{\text{ms}} = \mathbf{L}_{2\text{nd}} / \max(\mathbf{1} - 0.92\mathbf{f}_{\text{ms}}, 0.08)$；
   - `SkyView`（非线性仰角映射）、3D `SkyAerial`（二次深度分布）、64 向 L2 球谐辐照度 SH 与分帧 4 粗糙度带八面体 GGX 预滤波；**Wave 1 优化**：稳态天空仅按变更位更新，大幅削减稳态派发开销（`-75%` 至 `-87%`）。
2. **半分辨率 HZB GTAO + 双边滤波（`gtao_pass.slang`）**：
   - 沿随机旋转切片在 HZB 金字塔上搜索正反最大地平角 $h_1, h_2$，闭式积分可见余弦立体角 $I(h_1, h_2, n)$；
   - **Wave 1 优化**：改用解析 Reverse-Z 视图空间重建（替代全矩阵逆投影），随后经深度/法线引导的双边滤波输出半分辨率 AO。
3. **两级视锥光簇剔除（`light_grid_cull.slang`）**：
   - `ClusteredLightGridParents` 先对 $4\times 3\times 6$ 父块做粗筛，再由 `ClusteredLightGridCullPass` 在 $16\times 10\times 24$ 对数深度视锥簇中以 32-lane 协作压缩生成有序光源列表；
   - **Wave 1 优化**：将单工作组 LDS 从大数组瘦身至 **400 B**，显著提升 SM 占用率，AL `-50%`、KV `-62%`。
4. **世界空间光栅与 3 轴遮挡物修订前缀（`world_light_grid.slang` / `world_occluders.slang`）**：
   - 在相机量化 $48\times 24\times 48$（体素 4 m）世界网格中为每个体素保留 4 盏主锚光源 + 12 盏无放回水塘抽样尾灯（含精确逆包含权重 `tailWeight`）供二次命中着色使用；
   - `WorldOccluders`（Wave 1 波前合并原子更新）与三轴可分离扫描 `OccluderScan{X,Y,Z}` 分别维护 `structural`（静态几何/灯光修改）与 `moving`（动态实体）两路修订号，为历史验证与缓存失效提供 O(1) 判定。

---

## Stage 5 · 主方向光阴影与双路径切换（`render-shadow` & `render-denoise`）

引擎支持运行时零切换成本的双路径主方向光阴影：硬件光追默认走 **Inline RayQuery**（VSM 零显存）；无光追或显式 `--shadows vsm` 走 **5 级相机中心 VSM + 远景级联**。

| Pass 名称 | 路径 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :---: | :--- | :---: | :---: |
| `MegaGeometryRayShadows` | 默认 RT | `Graphics` | `ray_shadow.slang :: cs_main` | `0.4118` *(`-11%`)* | `0.2846` |
| `ClearVsmDynamicMask` / `VsmInvalidateDynamicPass` / `ClearVsmWantedBuf` / `VsmMarkVisiblePagesPass` / `VsmAllocatePhysicalPagesPass` | VSM | `Graphics` | `vsm_{invalidate,mark,allocate}.slang` | `0.1073` (VSM) | — |
| `ShadowInstanceSeed` → `ShadowBvhLevel0..4` → `ShadowCullClipmapsAndHorizon` → `ShadowCheckQueues` / `ShadowRetryRootCut` → `IndexedShadowCull` | VSM | `Graphics` | `shadow_nodes.slang`、`cluster_shadow_cull.slang`、`shadow_indexed.slang` | `0.3125` (VSM) | — |
| `VsmClearDirtyLayers` → `VsmRasterDirtyPages` → `ShadowDepthPass_Far` → `VsmMergeDirtyPages` → `ShadowMaskResolvePass` | VSM | `Graphics` | `cluster/brick_shadow_mesh/frag`、`vsm_raster.slang`、`vsm_populate.slang`、`shadow_mask.slang` | `3.4143` (VSM) | — |
| `TemporalShadow` | 共享（非 RR） | `Graphics` | `temporal.slang :: cs_shadow` | `0.0595` *(`-24%`)* | RR 跳过 |

### 核心算法与数学原理

1. **`MegaGeometryRayShadows`（Wave 3 莫顿光追 + 延迟材质查询 + `R8Unorm` 瘦身）**：
   - 线程组 `[numthreads(64,1,1)]` 内按 8×8 **Morton `ZOrder2D`** 映射像素，使 Wave32 相邻线程在 2×2 空间块内高度相干；
   - 仅当非自发光表面朝向太阳或属 Foliage/Toon 时直接追踪，背面非植被像素才延迟读取 `surface_buf + GpuMaterial` 判断次表面/薄透射（~70% 背面像素零材质读取）；
   - 沿太阳角半径抖动方向 $\mathbf{d} = \operatorname{normalize}(\mathbf{L} + r_{\text{sun}}\cdot\operatorname{sampleDisk})$ 发起 `RayQuery<ACCEPT_FIRST_HIT_AND_END_SEARCH | SKIP_PROCEDURAL_PRIMITIVES>`，非不透明命中按像素圆锥投影足迹精确评估 `coverage()`；输出目标由 `R16Sfloat` 瘦身至 **`R8Unorm`**（带宽减半）。
2. **5 级相机中心 VSM + 远景级联（`--shadows vsm`）**：
   - 5 级 $8\times 8$ 虚拟页（页宽 $[8, 16, 32, 64, 128]\text{ m}$）映射到 256 个 $128^2$ 物理槽，经由绝对光空间页标签滚动复用；静态切片 0 与动态切片 1 分离光栅并在 `VsmMergeDirtyPages` 中合并；
   - `ShadowMaskResolvePass` 执行 6-ray × 3-step 跨页接触硬化 SMRT + 远景 2048² 级联 12-tap 旋转 Poisson PCF + 4 步屏幕接触阴影。
3. **`TemporalShadow`（切平面验真 + 4 邻域方差裁剪）**：
   以去抖动运动矢量重投影上帧阴影，用世界法线切平面容差过滤几何跳变，并按 $3\times 3$ 邻域均值方差裁剪与速度自适应因子（静态 10 帧 / 动态 4 帧）消除太阳盘软影噪点（Wave 3 `R8Unorm` 带来 `-24%` 耗时下降）。

---

## Stage 6 · 直接光与 MegaLights 随机局部光（`render-lighting`）

本阶段通过时间可见性导向的分层 RIS 随机采样支持场景内数千盏动态局部面光源，并经解调双叶时空滤波收敛为洁净直接光。

| Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `ResetMegaLightWork` / `ResetLightVisibility` | `AsyncCompute` | `reset_indirect.slang` / Clear | `0.0101` | `0.0056` |
| `MegaLightsGenerate` | `AsyncCompute` | `lighting_direct.slang :: cs_generate` | `0.1799` | `0.0944` |
| `MegaLightsVisibility` | `AsyncCompute` | `lighting_rt.slang :: cs_visibility`（或 `lighting_direct.slang`） | `0.1926` *(`-8%`)* | `0.2479` |
| `MegaLightsDirect`（或 `--direct clustered` `DirectLighting`） | `Graphics` | `lighting_rt.slang :: cs_main` | `0.2672` | `0.0946` |
| `FilterLightVisibility` | `Graphics` | `filter_light_visibility.slang :: cs_main` | `0.0020` | `0.0006` |
| `TemporalDirect` | `Graphics` | `mega_filter.slang :: cs_direct` | `0.1104` | RR 跳过 |
| `SpatialDirect` | `Graphics` | `mega_filter.slang :: cs_direct_spatial` | `0.2011` *(`-32%`)* | RR 跳过 |

### 核心算法与数学原理

1. **`MegaLightsGenerate`（4 槽分层 CDF RIS + 时间可见性导向）**：
   在半分辨率 $2\times 2$ 单元（按帧轮转代表像素）内遍历所属视锥簇光源，结合上帧 $8\times 8$ 瓦片哈希表记录的可见性提示（预测可见权 `1.0`、遮挡降权 `0.25`、新露区域 `0.6`）构造目标权重 $w_i = \ln(1 + Y_i \cdot f_{\text{falloff}}(Y_i)) \cdot p_{\text{vis}}$，经 4 槽分层逆 CDF 抽样写入紧致 40 B `LightPacket`。
2. **`MegaLightsVisibility`（异步硬件光追 / 可选 HZB 屏幕预追踪）**：
   - 在 AsyncCompute 队列上对每盏带阴影局部灯的解析面光采样点发射 `shadowRay`（支持 `--rays mega` 下 HZB 屏幕预追踪 + `freeDistance` 接力；RTX 硬件默认直通 RT Core，避免软件步进 ALU 瓶颈）；
   - 将遮挡结果符号编码回 `LightPacket.weight`，并向 $8\times 8$ 瓦片哈希表原子投票供下帧 `FilterLightVisibility` 更新可见性提示。
3. **`MegaLightsDirect`（统一 PBR + Heitz LTC 面光 + 双叶解调输出）**：
   - 合并太阳主光（Cook-Torrance GGX / 椭圆各向异性 / 双程清漆 / SGGX 树叶微面元卷积）、LTC 解析多边形面光、抽样局部光与环境天空镜面 `SkySpecular`；
   - 写出漫反射出射光表 `DiffuseExitance`（供后续 GI / WorldCache 屏幕回投复用）与按 BRDF 反照率/菲涅尔解调后的随机直接光双叶（漫反射 + 镜面）。
4. **`TemporalDirect` & `SpatialDirect`（Wave 1 解析视图重构 + Wave 4 UE 8 采样滤波）**：
   - `TemporalDirect` 维护双叶颜色、一二阶亮度矩与置信度历史；
   - `SpatialDirect` 仅对高变异系数（$\text{CV} > 0.5$）或新露像素执行 Hammersley 圆盘双边滤波；**Wave 1** 以 `tap.receiver.x` FP16 深度 + 正交 `cam.view` 2 MAD 重建视图空间平面距离（省去 20× `vis64` 读取与矩阵逆乘），**Wave 4** 将 `MEGA_QUALITY.spatialSamples` 校准至 UE 5.10 默认 **`8`**，AL `SpatialDirect` 耗时由 `0.2960 ms` 降至 **`0.2011 ms`**（**-32%**）。

---

## Stage 7 · 多层级全局光照：WorldCache、RadianceCache、Gi12 与 IrradianceField（`render-lighting` & `render-denoise`）

本阶段实现了完整对标 UE 5.10/6 Lumen 的三层辐射缓存与 Wavefront 光追管线（支持 `--gi gi12` 默认屏幕自适应探针或 `--gi irradiance` 6 级世界辐照度场）。

| 子系统与 Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| **WorldCache**：`Prepare` / `Retire` / `Defrag` | `AsyncCompute` | `world_cache_update.slang :: cs_{begin,retire,defrag}` | 合计 `0.0187` | 合计 `0.0191` |
| **WorldCache**：`Trace` → `Direct` → `Propagate` → `Publish` | `Graphics` | `world_cache_rt.slang :: cs_{place,direct}`、`world_cache_update.slang :: cs_{propagate,resolve}` | 合计 `0.2687` *(`-24%`)* | 合计 `0.0802` *(`-56%`)* |
| **RadianceCache**：`Begin` → `Mark` → `Rank` → `Budget` → `Compact` → `ScatterBrdf` → `BuildTiles` | `AsyncCompute` | `radiance_update.slang :: cs_*` | 合计 `0.0367` | 合计 `0.0368` |
| **RadianceCache**：`ResetRadianceQueues` → `RadianceTrace` → `RadianceDecodeHits` → `RadianceShadeHits` → `RadianceFilter` | `Graphics` | `radiance_{trace_rays,decode_hits,shade_hits,filter}.slang` | 合计 `0.2625` *(`-83%`!)* | 合计 `0.2381` *(`-81%`!)* |
| **Gi12 布局**：`GiPlaceUniform` → `GiMarkAdaptive` → `GiSpawnAdaptive` → `GiProjectBrdf` | `AsyncCompute` | `gi.slang :: cs_{place,mark,spawn,brdf}` | 合计 `0.1034` | 合计 `0.0492` |
| **Gi12 追踪与着色**：`GiScheduleRays` → `ResetGiPrimaryShade` → `Gi12TraceProbes` → `Gi12ShadeHits` → `ResetGiBounceShade` → `GiTraceBounces` → `GiBounceShadeHits` | `Graphics` | `gi.slang`、`gi_rt.slang`、`gi_shade_hits.slang` | 合计 `0.9131` *(`-40%`!)* | 合计 `0.4824` *(`-35%`!)* |
| **Gi12 滤波与解析**：`GiScatterDirections` → `Gi12Filter1..3`（融合 `GiIntegrate`）→ `Gi12Resolve` | `Graphics` | `gi.slang :: cs_{scatter,filter,filter_integrate,resolve}` | 合计 `0.2558` *(`-21%`)* | 合计 `0.1337` *(`-17%`)* |
| **IrradianceField（可选 `--gi irradiance`）**：`Irradiance{Begin,Mark,Rank,Budget,Compact,Relocate,BuildTiles}` → `Trace/Decode/Shade/Filter/Integrate/Occlusion/Interpolate/Resolve` | `AC` + `GR` | `irradiance_{update,trace_rays,decode_hits,shade_hits,filter,gather}.slang` | VSM+Field 合计 `0.65` | — |
| **间接降噪合成**：`DenoiseAtrousPass` | `Graphics` | `denoise_atrous.slang :: cs_main` | `0.0680` | `0.0148` (仅合成) |

### 核心算法与数学原理

1. **24 级对数世界哈希辐射度缓存 `WorldCache`（Wave 3–4 持久优化）**：
   - 体素边长按相机距离对数分级：$w_l = 0.128\cdot 2^l\text{ m},\; l = \operatorname{clamp}(\lfloor \frac{1}{2}\log_2(\|\mathbf{p}\|^2 / 2.56^2)\rfloor, 0, 23)$；$2^{20}$ 哈希槽 + 4 步无分支 XXHash32 线性探测。
   - **Wave 3**：`reserveWorldSlot` 引入无原子预读快路径消除稳态热点 4× `InterlockedOr`；`Prepare`/`Retire`/`Defrag` 下沉 AsyncCompute。
   - **Wave 4**：① `WC_BOUNCES` 由 `3` 设为 UE 5.10 默认 **`2`**（首跳缓存顶点 + 终端续接查询，通过时域多帧传播自然形成无限多跳）；② 哈希失效键改为 **`structuralIncidentKey`**（仅响应结构几何与静态光源变更，不再因动态行人/车辆/风吹树叶每帧清空 4 m 邻域）；③ 放宽 `worldTag` 平面量化 (`>> 8`) 与 `sameSurface` 容差（法线点积 $\ge 0.90$、反照率差 $\le 0.16$、切平面距 $< \min(0.12, 0.25 w)$），并采用单射线 RIS + `FORCE_OPAQUE` 间接阴影。实测命中率从 **14.3% 翻升至 26.6%**，WorldCache 总耗时 AL `-24%`、KV `-56%`！
2. **4 级 $48^3$ 方向性远场缓存 `RadianceCache`（Wave 1–4 提速 >80%）**：
   - `cs_begin..cs_tiles` 在 AsyncCompute 上完成环形剪辑图标记、寿命回收、16 桶对数优先级预算与 BRDF 球谐散射分块（将重要 $8\times 8$ 父块细分为 $4\times 8\times 8$ 高清子块）。
   - **Wavefront 三段式光追（`Trace → DecodeHits → ShadeHits`）**：
     - Stage 1 `RadianceTrace` 仅做 `RayQuery`，天空未命中直接落盘，有效命中压缩为 **48 B `RcPendingHit`**（Wave 3：`unorm16x2` 重心 + `half2×5` `objectToWorld`）；
     - Stage 2 `RadianceDecodeHits` 零 `RayQuery` 寄存器开销：**Wave 3** 先执行 `screenSurface` + `matchesRayMaterial`（~40% 屏幕命中零矩阵逆转置、零顶点/材质求值）；离屏命中在 **Wave 4 `PROBE_FAST_MATERIAL`** 下采用单 Mip SVT、跳过法线贴图、1-Octave `vnoise2` 与单主轴三平面（$w_{\text{axis}} > 0.18$）；随后查询 `WorldCache`，仅未命中漫反射点紧致压入 **40 B `RcShadeJob`**；
     - Stage 3 `RadianceShadeHits` 在 100% 满占用波前上执行 **Wave 4 单射线联合 RIS**（太阳 + 局部灯合一）与 **硬件不透明 200 m 截断间接阴影 `indirectShadowRay`**。
   - **Wave 1 融合 `RadianceFilter`**：6 邻域视差重投影空间滤波（含 LDS 遮挡预剔除与未细分粗块 4× 复用）直接就地时域混合并发布到 `cell.page`，彻底消灭 `RadiancePublish` Pass。
   - **Wave 4 持久化与稳态冷探针限流**：`cs_rank` 改用 `structuralIncidentKey` 消除动态物体引发的每帧 ~1,400 冷探针雪崩，稳态冷探针预算按 UE 5.10 封顶 `256`（相机切换时开放满额快收敛），RadianceCache 全套耗时从 **`1.57 ms` → `0.26 ms`（AL `-83%`）**、**`1.28 ms` → `0.24 ms`（KV `-81%`）**！
3. **屏幕自适应探针 `Gi12`（Wave 1–4 提速 ~40%）**：
   - `GiPlaceUniform` / `GiMarkAdaptive` / `GiSpawnAdaptive` 在 $16\times 16$ 均匀网格基础上于深度/法线边缘自适应增补探针，`GiProjectBrdf` 统计局部接收面 BRDF 球谐；
   - `GiScheduleRays` 结合 BRDF × 历史/远场重要性将每探针 64 射线动态分裂至高能方向；
   - `Gi12TraceProbes`（默认硬件 RT Core 直通；`--rays mega` 支持 HZB 屏幕预追踪 + `freeDistance` 接力）在远场超出 `rcNearEnd` 时插值 `RadianceCache`，近场未命中 `WorldCache` 的表面压入 **40 B `GiShadeJob`** 交由 `Gi12ShadeHits` 着色；
   - **Wave 4 无偏俄罗斯轮盘赌二跳（`GiTraceBounces` + `GiBounceShadeHits`）**：对一跳未命中 `WorldCache` 的漫反射表面，以存活概率 $p_{\text{rr}} = \operatorname{clamp}(\max_c \rho_c, 0, 0.75)$ 决定是否入队二跳（射程截断 64 m）并以 $\boldsymbol{\rho} / p_{\text{rr}}$ 维持严格无偏能量守恒，跳过暗面 75–85% 冗余二跳追踪（AL `GiTraceBounces` `0.317 → 0.046 ms`、**-85%**；KV `0.137 → 0.029 ms`、**-79%**）；
   - `GiScatterDirections` → `Gi12Filter1..2` → **Wave 1 融合 `Gi12Filter3`**（直接将八面体方向滤波结果就地积分至探针 L2 球谐，消灭独立 `GiIntegrate` Pass）→ `Gi12Resolve` 执行法线/切平面引导的双边探针上采样。
4. **可选 6 级 `IrradianceField`（`--gi irradiance`）**：
   6 级 $64^3$ 世界探针体，支持 `IrradianceRelocate` 防穿墙重定位（推离过近正反面）、单边切比雪夫遮挡矩 $V(d) = \max\!\bigl(0.05, (\frac{\sigma^2}{\sigma^2 + (d - \mu)^2})^3\bigr)$ 防漏光插值与 `IrradianceResolve`。
5. **`DenoiseAtrousPass`（`render-denoise`）**：
   在原生降噪模式下仅对解调间接漫反射执行步长 2 的 $3\times 3$ 边缘保持 À-Trous 滤波，再乘回反照率并与直接光、`SkySpecular`、AO 合成写入 `ResolvedLighting`；DLSS-RR 模式下旁路空间滤波仅做光照合成（`0.0148 ms`）。

---

## Stage 8 · 混合反射、物理透射、大气合成与粒子（`render-effects` & `render-denoise`）

| Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `ResetReflectionQueues` / `ReflectionClassify` | `Graphics` | `reset_indirect.slang`、`reflections.slang :: cs_classify` | `0.0011 / 0.0399` | `0.0015 / 0.0093` |
| `HybridReflections`（含可选 ReSTIR） | `Graphics` | `reflections_rt_trace.slang :: cs_trace` / `cs_trace_resampled` | `0.2186` *(`-31%`)* | `0.0443` *(`-11%`)* |
| `HybridReflectionsShade` | `Graphics` | `reflections_rt_shade.slang :: cs_shade` | `0.2655` *(`-26%`)* | `0.0698` *(`-28%`)* |
| `TemporalReflections` | `Graphics` | `temporal.slang :: cs_specular` | `0.0755` | RR 跳过 |
| `ReflectionComposite` | `Graphics` | `reflections.slang :: cs_composite` | `0.0212` | `0.0052` |
| `ResetTransmissionWork` / `TransmissionClassify` / `HybridTransmission` | `Graphics` | `transmission.slang` / `transmission_rt.slang` | 合计 `0.0257` | 无透射跳过 |
| `AtmosphereComposite` | `Graphics` | `sky_effects.slang :: cs_main` | `0.1026` | `0.0079` |
| `PcgScatter` / `ParticleClear` / `ParticleSimulateAndSplat` / `ParticleComposite` | `AC` + `GR` | `particles.slang :: cs_{points,splat,resolve}` | 合计 `0.0242` | 合计 `0.0106` |

### 核心算法与数学原理

1. **Wavefront 混合反射（`Classify → Trace → Shade → Temporal → Composite`）**：
   - `ReflectionClassify` 过滤非光滑像素并将活跃反射像素紧致入队；**Wave 4** 将粗糙度追踪截止从 `0.47` 收敛至 **`0.38`**（`traceWeight(r) = 1 - smoothstep(0.18, 0.38, r)`），平滑衔接天空预滤波与 GI，剔除 ~30% 近似漫反射的高粗糙度光线。
   - `HybridReflections` 支持截断 GGX ReSTIR 时空重采样（可选）、屏幕空间二次步进 + 5 步二分 SSR（`--rays mega/screen`）与硬件 RT，屏幕回投或远场 `RadianceCache` 命中立即完成；仅离屏命中压缩为恰好 **64 B（单缓存行）的 `ReflPendingHit`**（Wave 3）送入 `HybridReflectionsShade`。
   - `HybridReflectionsShade` 先查 `WorldCache`，未命中则调用 **`outgoingRadiance`**——**Wave 4** 将其由穷举最多 17 条阴影射线的 `diffuseHitLighting<false>` 升级为 **单射线联合 RIS + `FORCE_OPAQUE` 阴影** `diffuseHitLighting<true, true>`，耗时直降 **26–28%**。
   - `TemporalReflections` 执行 3×3 投影波瓣预重构与虚像视差重投影 $\mathbf{p}_{\text{virt}} = \mathbf{h}_{\text{old}} - 2\mathbf{n}\bigl((\mathbf{h}_{\text{old}} - \mathbf{p}_{\text{recv,prev}})\cdot\mathbf{n}\bigr)$ 及 3D 终点校验；`ReflectionComposite`（**Wave 1 就地写 `HdrColor`**，省去整帧图像拷贝）按置信度替换 `SkySpecular`。
2. **物理电介质透射（`TransmissionClassify` → `HybridTransmission`）**：
   压缩透明玻璃/水体像素后追踪最多 3 层介质界面，严格计算非偏振 Snell/Fresnel 透射率、封闭实体最多 2 次全内反射（TIR）与 Beer-Lambert 体内吸收 $T = \exp(-\boldsymbol{\sigma}_{\text{abs}} d)$，同样采用 **Wave 1 就地合成** 与 **Wave 4 单射线 RIS**。
3. **大气合成与顺序无关粒子（`AtmosphereComposite` + `Particle*`）**：
   - `AtmosphereComposite` 对天空背景采样 `SkyView` 与太阳盘，对前景表面叠加 `SkyAerial` 三维空中透视；
   - `PcgScatter` 与 `ParticleSimulateAndSplat` 在 AsyncCompute 上完成 $13^3$ 网格化程序分布与顺序无关加性粒子的屏空间光栅 Splat，最终在 `ParticleComposite` 中合成至 `HdrColor`。

---

## Stage 9 · 神经引导导出、时空超分重建、自动曝光、Bloom 与色调映射（`render-post` & `render-ngx`）

| Pass 名称 | 队列 | 着色器 / 入口 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `ReconstructionGuides` | `AsyncCompute` | `reconstruction.slang :: cs_main` | 仅 DLSS-RR | `0.0152` *(从 GR 移至 AC)* |
| `TaaResolvePass`（或 `DlssRayReconstruction` / `DlssSuperResolution` / `Dlaa` / `SpatialResolve`） | `Graphics` | `post_taa_aces.slang :: cs_taa` 或 NGX `ExternalDispatch` | `0.0101` (TAA) | `1.1334` (DLSS-RR) |
| `AutoExposureHistogramPass` | `AsyncCompute` | `auto_exposure.slang :: cs_histogram` | `0.0064` | `0.0045` |
| `AutoExposureAdaptPass` | `AsyncCompute` | `auto_exposure.slang :: cs_adapt` | `0.0007` | `0.0006` |
| `BloomPrefilterDownMip0` + `BloomDownMip1..5` + `BloomUpMip4..0` | `Graphics` | `bloom_pass.slang :: cs_{prefilter_down,downsample,upsample}` | 合计 `0.0332` *(`Up1 -28%`)* | 合计 `0.0324` *(`Up1 -33%`)* |
| `CasBloomAcesTonemapPass` | `Graphics` | `post_taa_aces.slang :: cs_tonemap` | `0.0150` | `0.0113` |

### 核心算法与数学原理

1. **`ReconstructionGuides`（Wave 3 移至 AsyncCompute + 瘦身引导图）**：
   导出 DLSS-RR 所需反向运动矢量、线性深度与 6 路物理引导图；**Wave 3** 将 `GuideDiffuse` / `GuideSpecular` 瘦身至 `R8G8B8A8Unorm`，`GuideDiffuseDistance` / `GuideSpecularDistance` 瘦身至 `R16Sfloat`，`GuideDisocclusion` 瘦身至 `R8Unorm`（`GuideNormalRoughness` 保留 `R16G16B16A16Sfloat` 高精度法线），显存与带宽减半并异步执行。
2. **原生 `TaaResolvePass` vs `render-ngx`（DLAA / DLSS-SR / DLSS-RR）**：
   - 原生 TAA 在感知压缩空间 $\mathbf{g}(\mathbf{c}) = \mathbf{c} / (\mathbf{c} + 0.17)$ 执行 3×3 抖动相位高斯重构、5-tap Catmull-Rom 历史采样与自适应方差裁剪；
   - 启用 NGX 时通过 `ExternalDispatch` 调用 NVIDIA Tensor Core 神经超分/光线重建（32 相位 Halton、Preset E），支持自动零黑帧 `SpatialResolve` 回退。
3. **24 EV 自动曝光（`AutoExposureHistogramPass` + `AutoExposureAdaptPass`）**：
   半分辨率统计 $\log_2 Y \in [-12, +12]$ 的 64 桶对数亮度直方图，裁去最暗 10% 与最亮 5% 像素求加权均值，按暗慢明快非对称速率（$1.8 / 2.6\text{ s}^{-1}$）指数适应；对非有限值与极值做严格钳制消除单帧亮度跳变。
4. **6 级 `B10G11R11Ufloat` 物理辉光金字塔（Wave 3 带宽减半）**：
   - `BloomPrefilterDownMip0` 执行 13-tap Karis 加权软膝降采样抑制高亮闪烁萤火虫；
   - `BloomDownMip1..5` 执行 Jimenez 13-tap 降采样，`BloomUpMip4..0` 执行 9-tap Dual-Kawase 帐篷升采样叠加；
   - **Wave 3 优化**：运行时探测硬件支持 `STORAGE_IMAGE` 的 `VK_FORMAT_B10G11R11_UFLOAT_PACK32`（`4 B/px`，不支持则回退 `R16G16B16A16Sfloat`），将全部 6 级辉光显存与读写带宽减半，`BloomUpMip1` 提速 **28–33%**。
5. **`CasBloomAcesTonemapPass`**：
   叠加 Post-TAA AMD FidelityFX CAS 自适应锐化、$0.065 \times \text{Bloom}$ 辉光、`2^EV` 曝光增益与 Narkowicz ACES Filmic 色调映射曲线，经精确 sRGB 传递函数输出至显示缓冲 `ldr_output`：
   $$
   \text{ACES}(x) = \operatorname{sat}\!\left(\frac{x(2.51x + 0.03)}{x(2.43x + 0.59) + 0.14}\right)
   $$

---

## Stage 10 · 异步回读与 RDG 跨队列同步（`engine-render-core` / `engine-rdg`）

| Pass 名称 | 队列 | 作用 | AL 中位 (ms) | KV 中位 (ms) |
| :--- | :---: | :--- | :---: | :---: |
| `Copy{GeomFeedback,GeomPageUsedBits,ClusterArgs,SvtFeedback,GpuFeedback}ToHost` | `Transfer` | 将 N 帧几何/纹理流送请求与统计缓冲异步 DMA 回读至 CPU（N+2 帧消费，零管线停顿） | 合计 `0.0048` | 合计 `0.0045` |
| `RdgSplitBarrierSet` / `RdgSplitBarrierWait` / `ResetSplitEvents` | `Graphics` | RDG 自动插入 Vulkan Split Event，将长跨度依赖拆分为非阻塞 Set/Wait 以掩盖 L2 冲刷延迟 | 合计 `0.0049` | 合计 `0.0035` |
| `RdgCrossQueueEpilogueTransition` | `GR` / `AC` | 跨队列资源所有权安全交接与尾声布局转换 | `0.0020` | `0.0019` |
| `ReadbackVisibilityToHost` | `Transfer` | 仅 `--capture-visibility` 审计模式启用，回读原始 `vis64_buf` | 默认关闭 | 默认关闭 |

---

## 附录：Wave 1–4 关键工程经验（Blackwell RTX 5070 实测结论）

1. **避免在共享材质头中使用 `WaveActiveAllEqual` 复制 `SampleGrad`**：会成倍抬高所有包含 `virtual_texture.slang` 的光追/材质着色器 VGPR 寄存器占用（实测退化 `+0.55 ms`）；保留直接 `NonUniformResourceIndex` 单路径最优。
2. **RTX Blackwell 硬件上默认 HWRT 直通优于软件 HZB 预追踪**：当 ~90% 射线最终仍需回退硬件 BVH 时，50 步软件 HZB 步进的 ALU 开销反而比 4th-gen RT Core 更慢；保留 `--rays mega` 供中低端/无光追硬件开启 HZB 预追踪 + `freeDistance` 接力。
3. **`VK_NV_cluster_acceleration_structure` 标志与步长一致性**：动态风场模板编译（`op=3`）、实例化（`op=4`）与 BLAS 构建（`op=1`）必须全程一致使用 `PREFER_FAST_BUILD`，跨资产合批时所有资产的 `instance_stride` 必须按统一上限（128 三角/顶点）对齐。
4. **RDG 瞬态别名与资源校验闭环**：每阶段修改均在 `--validate-resources` 严格单调代次校验下保持 `ValidationStats { faults: 0 }`，全套 `optical_shader_contracts` 合约测试与工作区单测 100% 通过。
