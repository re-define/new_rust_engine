# 架构级通用化重构与冗余清理进度文档（材质 / 贴图与 VT / 几何 / 跨模块）

> 关联设计基线：[UE 5.7+ 15 模块源码深度对比总览](ue5_source_analysis.md)（[01 材质](ue5_analysis/01_material_system.md) · [02 贴图与 VT](ue5_analysis/02_texture_and_vt_system.md) · [07 Nanite 体素与蒙皮](ue5_analysis/07_nanite_voxelization_and_skinning.md) · [08 几何系统](ue5_analysis/08_geometry_system.md)）

## 核心原则

1. **算法 100% 通用，严禁特化 Fix**：不保留任何针对单一场景（如 `alpine_biome`、Kovir 海拔/铁矿硬编码）、单一资产名称（如 `"kovir_spruce"` / `"sun"` / `"proxy_"` 字符串启发式）或单一 Bug 的魔数补丁，统一由显式数据契约与通用物理/几何算法驱动。
2. **彻底清除假实现与死代码**：不允许保留任何“写只型未接入着色器的假流式缓冲 / 图集”、未接线回调或零调用 crate。
3. **分步可验证、每步提交远端**：每完成一个阶段均须通过 `cargo test --workspace`（零告警、零失败），并在本进度文档更新后提交推送至 `origin/main`。

---

## 阶段总进度表

| 步骤 | 阶段目标 | 状态 | 提交 SHA | 核心产出与删减摘要 |
| :--- | :--- | :--- | :--- | :--- |
| **Step 1** | 删除死 Crate / 死脚手架并修复 Vulkan RHI / Transfer / RDG 边界隐患 | **已完成** | `66aec4f` | 净删 **1,002 行**（删除零引用 crate `engine-motion-gen`、`TaskGraph`、`FrameArena`、`IesProfileAsset`、`Prefab`/`extra_assets`、`is_spring_pad` 兼容垫片、`past_trajectory`、225 行死云杉生成器等）；开启 `texture_compression_bc`、修复 Transfer 队列合法布局转换与 `StagingRingBuffer` 满环覆盖、修复 4 处 RDG 编译器边界；26/26 单测全通 |
| **Step 2** | 真实 BC7/BC5 压缩分块 SVT 虚拟纹理引擎与安全资源回收 | **已完成** | `4e24044` | 彻底删除 18.9 MiB 写只假 RGBA8 `svt_atlas`，落地着色器真实采样的 3 格式压缩 2D 物理瓦片图集（`BC7_SRGB` 576 块 + `BC5_UNORM` 256 块 + `BC7_UNORM` 144 块 = **976 瓦片 / 17.22 MiB**）+ 无冲突 Mip 金字塔页表（顶向下祖先回退 + 锁定 1×1 根瓦片）+ 全槽位 26-bit GPU 哈希反馈 + `.vtex` v2 预压缩瓦片缓存 + 接线 `DeferredDeletionQueue` / `BindlessHeap::retire_*` + 修复程序化贴图 sRGB 编码；28/28 单测全通 |
| **Step 3** | 通用数据驱动材质架构（彻底移除 `alpine_biome`、瀑布 WPO 与色板特化） | **已完成** | `d6fe746` | 彻底删除 `alpine_biome` 5 重耦合分支、瀑布 `flags & 2` 特化 WPO、硬编码 `0.92` 体素压暗、全局 `3.2×` 自发光倍增、滑移 `sin(world_pos)` 地形棋盘格、硬编码绿叶 SSS 与 SGGX 天顶偏置，以及整条零实体死轮廓管线；落地 112B 通用 `GpuMaterial`（`MaterialFlags` + `custom_vec0/1`）、每帧双缓冲 `GpuWorldSurfaceParams`（零 Frame N-1 竞态）、地形 `orm_tex` 真实采样、双时刻流体位移速度场、通用 `build_uv_lut_texture`、`ClearMatBinMetaBuf` 归位 `render-material` 并移除 `sky_effects` 冗余 `GBuf_Normal` 读取；28/28 单测全通 |
| **Step 4** | 统一几何 DAG / BVH 剔除、真持久槽位 GPUScene 与 GPU 装配体绑定 | **已完成** | `cd5de5b` | 彻底删除全部字符串启发式（`is_dag_eligible_mesh` / `is_voxel_dag_mesh` / `MeshRayGrid` / `"sun"` 阴影光源）与假 32 MiB `.pages` 池（替换为 `GpuTransferStaging`）；升级 `NDAG` v9（32B `GpuClusterGroup` + 96B 连续根组分区 `GpuClusterAsset` + 准确体素误差 `1.15 * voxel_size`）；消除 `ProxyOnly` 24 组尾扫、阴影 48 组特化、半缓冲指针拆分与 `0.82` 植被 LOD 魔数，统一为数学等价的 $O(1)$ 根组早停 + 单一 BVH8 主/影混合遍历；修复 `vis_tri_frag` `location(1)` SPIR-V 接口错配、SW 微三角/体素保守屏幕范围路由、阴影/VSM `f64` LWC 精度、真持久 `EntityId -> slot` + `TOMBSTONE` 槽位复用与 `World.bone_attachments` 通用骨骼插槽；28/28 单测全通 |
| **Step 5** | 跨模块特化 Fix 与死代码清零（大气/阴影/后处理/UAF/World/Runtime/Studio） | **已完成** | `6394090` | 彻底删除 `RenderConfig.{alpine_atmosphere,enable_aerial_fog}`，替换为每帧双缓冲 64B 通用 `GpuAtmosphereParams`；消除 `GtaoPush.hiz_*` 与 `ShadowMaskPush.shadow_map_slot` 虚假 RDG 依赖及 `BloomPush.add_slot` / `SkyLutPush.flags` 死字段；接入真实 `dt` 曝光、显式 `CAMERA_FLAG_RESET_HISTORY` 与 `INST_FLAG_VSM_STATIC_SKIN`；清理 `common.slang` 死函数/常量、`EntityTags` 5 个死位、`UiCommand::ToggleRenderTag`、`RenderStage::TransferAndSkinning`；修复 UAF 语义腿骨解析（根治 `Right leg` 误匹配膝盖 Bug）与绑定姿态腿长推导；集中 `World` 驻留标签与 O(1) 植被计数门控、提取通用 `PropRespawnBounds`、抽离 Studio `scene_common.rs` 消除重复代码与场景特判；28/28 单测全通 |
| **Step 6** | 离线重烘 `.ndag` v9 + `.vtex` v2 并执行全量 Vulkan Validation / 基准 / 视觉验收 | **已完成** | `d54986f` | 全量重烘 **172 个 `.ndag` v9**（115.09 MiB，36 棵 SGGX 植被 DAG / 52,121 砖 / 123,078 格）+ **111 个 `.vtex` v2**（165.79 MiB），二次启动 100% 缓存命中（3.06s）；三场景 Khronos Vulkan 1.3 Core + SyncVal **0 错误 / 0 同步冒险**；修复 7 项通用根因缺陷（`SV_PrimitiveID` Geometry 特性、`cluster_mesh` PerPrimitive `location` 偏移、Transfer WAW 去重、DAG 体素误差递进、三平面 SVT `out` 参数求值顺序、负坐标 `vnoise2/vnoise3/frac` 精度与 SVT Linear 池扩容/持久化脏页表）；1080p 基准 Citadel **121.6 FPS** / Skybridge **129.0 FPS** / Kovir **63.6 FPS（53.4 亿源三角/帧）**；静止太阳闪烁审计仅 **0.02%**；28/28 单测全通 |
| **Step 7** | 同步更新 UE5 对比分析文档与总索引并完成最终验收推送 | **已完成** | `0fdb506` | 同步更新 `01_material_system.md`、`02_texture_and_vt_system.md`、`07_nanite_voxelization_and_skinning.md`、`08_geometry_system.md`、`ue5_source_analysis.md`、`README.md` 与 `refactor_progress.md` 至最终重构态；通过全仓零 PII / 零本地路径、全 Markdown 相对链接完整性与外部仓库零改动审计并推送 |
| **P2-1** | `NDAG` v10 自包含 64 KiB/128 KiB 几何页格式与 `FFixupChunk` 依赖图 | **已完成** | `7710063` | 在 `engine-assets` 落地 `dag_paging.rs`（64B `GpuGeomPageHeader`、32B `GpuPagedClusterGroup`、40B `PageStreamingState`、完整 `FixupChunk` / `GroupFixup` / `PartFixup` / `ParentFixup`）；追踪真实 DAG 父簇 <-> 子组依赖边并按 `(lod_level DESC, Morton3D)` 打包无环 64 KiB 根页 + 128 KiB 流式页（页内自包含 24B `GpuVertex` + 8B `GpuSkinVertex` + 三角/体素/骨骼影响）；支持 `.ndag` v10 仅读元数据与根页（零流式页预读）；新增单测形式化验证逐页安装/淘汰全过程 100% 无缝；29/29 单测全通 |
| **P2-2** | `GeometryStreamingSystem`（64/128 KiB `GpuOnly` 物理页池 + `DiskIoService` + GPU 反馈 + Transfer 修补） | **已完成** | `a98f6b4` | 新增 `geometry_streaming.rs`（512×64 KiB 根页池 32 MiB + 512×128 KiB 流式页池 64 MiB、`DiskIoService` 异步读取、`O(log N)` LRU + `child_resident_count` 引用计数 + `AddParentRequests` 父页提权 + 零 WAW 合并 `FFixupChunk` 修补）；删除 `GpuClusterMeshBuffers` 与 DAG 网格整资产顶点/蒙皮/索引显存缓冲及 v9 序列化；升级全部 11 个几何/阴影/材质 Slang 着色器支持 `NDAG` v10 物理页访问、GPU 去重页请求哈希与 1024-bit 活跃页 LRU 位图；29/29 单测全通 |
| **P2-3** | GPU 原生零展平 Nanite Assemblies（`GpuDrawInstance` + `AssemblyTransforms` SSBO + 直接子 DAG 遍历） | **已完成** | `b3bf932` | 在 `GpuDrawInstance`（112B）新增 `assembly_transform_offset/count` 并建立持久化 `GpuOnly` `AssemblyTransforms` SSBO（80B `GpuAssemblyPart`，按唯一装配体资产零重复共享）；BVH8 队列扩为 `uint4(inst, node, part_slot, 0)`，全管线 12 个 Slang 着色器支持 Modified Gram-Schmidt 双帧父骨正交化（未蒙皮矩阵算 LOD 误差、蒙皮矩阵算剔除与光栅化）、逐部件材质分桶与双帧运动矢量；`kovir.rs` 6 棵英雄装配针叶树由 ~300 个 CPU 展平实体收敛为 6 个单一实体（0 展平子实体 / 0 CPU `bone_attachments`）；30/30 单测全通 |
| **P2-4** | 全量离线重烘 `.ndag` v10 与三场景 Vulkan 1.3 SyncVal / 1080p 基准 / 闪烁 / 视觉验收 | **已完成** | `5529e8d` | 重烘 172 个 `.ndag` v10（234 根页 + 3,353 流式页，二次 100% 命中）并改为与 `.vtex` 一致的 git 忽略本地派生缓存；验收中从根因修复 3 项通用流式缺陷（重复页 I/O 与无界就绪队列 -> `MAX_PENDING_PAGES` + 预取老化；64 MiB 流式池小于 Kovir 工作集导致抖动 -> 256 MiB；录制首帧冷缓存 -> 流式收敛预热）；三场景 SyncVal 0 错误、1080p Citadel 101–112 / Skybridge 108–120 / Kovir 58.7–59.7 FPS、闪烁 ≤ 0.05%、VSM 静态命中 87/87 |
| **P2-5** | 同步更新 UE5 分析文档 / README / 进度文档并执行最终零 PII 与链接审计推送 | **已完成** | *(本提交)* | 更新 `07` / `08` / `ue5_source_analysis.md` / `dag_bvh_culling_algorithms.md`（新增第七章分页流式与装配体算法）/ `README.md` 至 P2 落地态与实测指标；全仓零 PII / 零本地路径、Markdown 相对链接完整、外部仓库零改动 |

---

## 分步详细变更日志

### Step 1（`66aec4f`）— 删除死代码与 RHI/Transfer/RDG 边界加固
- **删除死 Crate 与死模块**：移除零引用的 `crates/engine-motion-gen/`、`crates/engine-jobs/src/graph.rs`（`TaskGraph`）、`FrameArena`、`IesProfileAsset`、`MaterialInstanceAsset`（未接线半成品）、`create_foliage_skeleton`、`Sggx::surface_area`、`GpuImage::new_2d_array`、`Prefab`/`PrefabNode`/`World::extra_assets`、`UafInstance::past_trajectory` 与旧版 UAF 包装函数、`MaterialFrameSummary`、`kovir_assets.rs` 225 行死云杉构建器、`main.rs` 冗余 `sync_npc_scene_graph_children`、`PhysicsBodySpawn::{is_spring_pad, spring_impulse}`（全面迁移至通用 `register_trigger_zone`）。
- **Vulkan RHI 规范修复**：
  - `device.rs`：查询并启用 `PhysicalDeviceFeatures::texture_compression_bc`，移除未使用的 `geometry_shader` 与 `fill_mode_non_solid`。
  - `resources.rs`：将未使用的 `shadow_sampler` 替换为 `linear_clamp_aniso_sampler`（`gSamplers[2]`，供 Step 2 物理瓦片图集 8× 各向异性采样）；将 `StagingRingBuffer` 升级为单调 64-bit `head`/`tail` 游标，根治满环回绕覆写。
  - `commands.rs`：修复 `WorkerCommandPools::acquire_secondary` 超过 8 个溢出后未缓存的问题；移除废弃 `RhiFramePacket::{passes, present_swapchain_image}`。
  - `rhi_thread.rs`：修复专用 Transfer 队列非法执行 `SHADER_READ_ONLY_OPTIMAL` 布局转换的问题（Transfer 队列仅保留 `TRANSFER_DST_OPTIMAL`，首 Graphics Batch 入口完成 `TRANSFER_DST_OPTIMAL -> SHADER_READ_ONLY_OPTIMAL` 与在位图集更新，并在共享缓冲覆盖前等待上一帧 `graphics_timeline`）。
- **RDG 编译器边界加固（`rdg.rs`）**：移除死 `BufferBarrier` 与无用枚举变体，修复单 Batch 丢失 `used_split_events` 重置、`MergeRenderPasses` 继承尾 Pass `store_op`、跨队列 Epilogue / External-Final 多 Mip 逐层转换以及 Post-Join 精确消费阶段并集计算。
- **验证**：`cargo test --workspace` 26/26 全通，零编译告警。

### Step 2（`4e24044`）— 真实 BC7/BC5 压缩分块 SVT 虚拟纹理引擎与安全资源回收
- **`.vtex` v2 预压缩分块格式（`engine-assets/src/bcn.rs`）**：
  - 引入 `TextureUsage::{Color, NormalMap, LinearData, LutPalette}`；`> 128px` 贴图离线/多线程按 `136×136`（`128² + 4px` 环绕边界、`34×34` BC 块 = 18,496 B/瓦片）预压缩整棵 SVT Mip 金字塔至 `1×1` 根瓦片并落盘 `.vtex` v2；`<= 128px` 或 `LutPalette` 走直接 Bindless 压缩 mip 链；`--bake-dags` 同步预烘 `assets/baked_vtex/`。
  - 导出 `linear_to_srgb_u8` 并修复 `engine-procgen/{geology,foliage}.rs` 程序化 Albedo 贴图线性字节标 `srgb: true` 的双重压暗缺陷。
- **真实 3 格式压缩物理瓦片池（`engine-render-core/src/virtual_texture.rs`）**：
  - 删除 `streaming.rs` 全部写只假 `svt_atlas` / `svt_page_table` / `extract_bordered_tile` / `tick_svt_feedback` 桩代码。
  - 建立 3 个按格式分离的压缩 2D 物理图集：`BC7_SRGB`（24×24 = 576 块，10.16 MiB）、`BC5_UNORM`（16×16 = 256 块，4.52 MiB）、`BC7_UNORM`（12×12 = 144 块，2.54 MiB），总容量 976 瓦片 / **17.22 MiB**（无 BC 硬件时自动回退 RGBA8）。
  - `vt_table_buf` 与 `svt_page_table_buf` 升级为 `MemoryLocation::GpuOnly`，经 `StagingCopyCmd` 与瓦片图像 DMA 原子同步；每张 SVT 纹理分配无冲突连续页表切片，永久锁定 `1×1` 根瓦片，每次映射/淘汰执行顶向下 DP 保证着色器单次 BDA 读取必中有效祖先。
  - 落地 UE5 风格 `O(log N)` 惰性最小堆 LRU（优先级 `(last_used_timeline << 4) | (mip & 0xF)`）与平滑 `residency_mip_bias`；将 `DeferredDeletionQueue` 与 `BindlessHeap::retire_sampled_image` 接入 `unload_texture`。
- **着色器真采样与全槽位无冲突反馈（`shaders/{common,virtual_texture,material_resolve,vis_tri_frag,geometry_vis}.slang`）**：
  - `GpuCamera` 暴露 `svt_page_table_bda`（静态断言 `size_of::<GpuCamera>() == 688`）；`vtSampleGradEx` 对 `VT_FLAG_TILED_SVT` 纹理执行 IGN 随机三线性 + 4px 边界钳位 8× 各向异性物理图集采样（`gSamplers[2]`）；`vtSampleAlpha` 同步支持 SVT 透明度裁切；`vtLoadPalette` 改为按 `d.width` 动态钳位；26-bit 无冲突 GPU 开放寻址哈希反馈覆盖 Albedo / Normal / ORM / Triplanar 全部槽位并删除旧 16 槽反馈环。
- **验证**：38 个 Slang 着色器全编通过；`cargo test --workspace` **28/28 全通**，零编译告警。

### Step 3（`d6fe746`）— 通用数据驱动材质架构与特化分支清零
- **彻底删除场景/材质特化 Hack**：
  - 删除 `MaterialAsset.alpine_biome` 与全仓 5 处耦合分支（包括 Citadel 热带榕树被迫挂 `alpine_biome` 的失真写法）；引入显式场景无关 `MaterialFlags`（`DOUBLE_SIDED` / `TOP_COAT` / `VERTEX_PALETTE` / `TRIPLANAR_LAYERS` / `UV_LUT`）。
  - 删除 `geometry_vis.slang` 与 `material_resolve.slang` 中的瀑布 `(instFlags & 2) && !(mat.flags & 2)` 硬编码位移，统一为 `SHADING_WATER` 材质数据驱动的波纹/流向参数 `water_wave_params = [wave_speed, world_wave_amp, uv_flow_speed, uv_disp_amp]`，并在 `skinVertexDual` 同步求值 `t` 与 `t - dt` 修复动态水体运动矢量。
  - 将 `citadel_surface_palette()` 移出核心 `engine-assets` 归位至 `apps/citadel-studio/src/citadel.rs`，核心仅提供通用 `primitives::build_uv_lut_texture` 与 `MaterialAsset.uv_lut_tex`。
  - 删除 `SHADING_TERRAIN` 相机相对滑移 `sin(world_pos.x * 1.8)` 棋盘格 Hack，并新增 `vtSampleTriplanarLinearGrad` 真实接入地形 `orm_tex`；删除 `SHADING_FOLIAGE` 体素 `0.92` 压暗补丁；删除 `SHADING_EMITTER` 静默 `3.2×` 倍增（场景直接书写线性 HDR 辐亮度），并在 `gltf_loader` 与 `material_resolve` 中尊重所有材质的 `emissive` 字段与 PBR/Toon 双面法线翻转。
  - `lighting_direct.slang`：将硬编码绿叶透射色 `(0.55, 0.72, 0.32)` 替换为由表面 `albedo` 推导的通用次表面透射；将 SGGX 天顶偏置 Hack `lerp(bent_n, up, 0.18)` 替换为 L2 SH 精确解析各向同性 DC 项 `sh[0] * Y_00`；统一 Bent-Normal 混合权重（移除 `0.55 vs 0.72` 特化）。
- **每帧双缓冲通用世界表面参数与管线瘦身**：
  - 将单缓冲 `CpuToGpu` 的 Kovir 默认 `GpuMaterialParamCollection` 替换为位于 `DynamicFrameBuffers` 每帧槽位的双缓冲场景无关 `GpuWorldSurfaceParams`（128B，零 Frame N-1 覆写竞态），Kovir 场景在 `kovir.rs` 自行配置山地参数。
  - 删除零实体使用的死轮廓管线（`OutlineMode`、`EntityTags::OUTLINE`、`VIS_KIND_OUTLINE`、`geometry_outline_hull`、`enable_outlines`、`UiCommand::SetOutlinesEnabled`）、死 `mark_material_dirty`、冗余 `GpuVisFrameDesc.svt_page_table_bda`（208B -> 200B）、冗余 `ClearMatArgsBuf`、冗余 `MaterialResolvePush.bin_id`（40B -> 32B）、冗余 `MaterialBinScatterPush` 图像槽（40B -> 24B），将 `ClearMatBinMetaBuf` 归位至 `render-material`，并移除 `sky_effects.slang` / `render-effects` 对 `GBuf_Normal` 的冗余全屏读取（直接复用 `vis64`）。
- **验证**：全部 Slang 着色器编译通过；`cargo test --workspace` **28/28 全通**，零编译告警。

### Step 4（`cd5de5b`）— 统一几何 DAG / BVH 剔除、真持久槽位 GPUScene 与通用骨骼插槽
- **彻底清除字符串启发式与假 32 MiB 虚拟几何页池**：
  - `engine-assets/{types,clod,primitives,foliage,gltf_loader,dag_bvh}.rs` 与 `engine-procgen/{baker,foliage,geology,biome}.rs`：删除 `MeshFlags::EXPLICIT_SET`、重命名 `ALLOW_VOXEL_FALLBACK`、新增 `UV_BAKED_VERTEX_ATTRS`，删除 `clod_streams`/`clod_paging`/`pages_path` 与 `write_virtual_pages_package`；`is_dag_eligible_mesh` / `is_voxel_dag_mesh` / `MeshRayGrid::build` 100% 改为显式 `MeshFlags` 判定，零名称子串匹配；全场景所有网格构建器显式声明 `MeshFlags`。
  - `engine-render-core/src/streaming.rs`：删除未接入着色器的假 32 MiB `page_pool`、`page_residency_buf`、`DiskIoService` 死读与错位 `id & 127` 页单元映射，重构为精简 `GpuTransferStaging`（共享 64 MiB `StagingRingBuffer` + 真实 SVT/DAG/VSM 遥测）；UI 侧边栏与基准输出同步替换为真实 BC7/BC5 SVT 瓦片指标。
  - `engine-world/src/light.rs` & `snapshot.rs` & `lighting_direct.slang`：新增显式 `LightComponent.casts_shadows` 与 `GpuCamera.primary_shadow_light_idx`，彻底删除 `"sun"` 名称启发式与 `(li == 0u)` 隐式下标约定。
- **`NDAG` v9 与完全通用的主/影 DAG 剔除管线**：
  - 瘦身 `GpuClusterGroup`（48B -> **32B**），删除冗余 `GpuClusterAsset.vertices_bda`（全部网格/微三角/阴影着色器统一读取 `mesh.vertex_bda`），将所有 `parent_error = INF` 根组连续分区至 `groups[root_group_start..+root_group_count]` 并记录精确 `root_max_error`，体素组误差在烘焙期精确写入 `1.15 * voxel_size`（删除 `cluster_bvh.slang` `is_foliage ? 0.82 : 1.0` 魔数与死 `coversLodDither`/`packed_fade` 分支）。
  - `cluster_instances.slang`：彻底删除 `ProxyOnly` 24 组尾扫 Hack、`near_via_voxels` 48 组尾扫 Hack、`far_via_voxels` 8 组特化及 `shadow_far_bricks_buf` 半缓冲指针拆分（拆分为独立 RDG 追踪的 `shadow_near_bricks_buf` + `shadow_far_bricks_buf`）；落地与全 BVH8 数学等价的通用 $O(1)$ 根组早停与**单一统一混合（三角 + 体素砖）64 深栈 BVH8 阴影遍历**，阴影级联参数统一由 `GpuCamera.shadow_cascade_params` 数据驱动，全部 `cluster_args_buf` 槽位经 Rust `cluster_args::*` 与 Slang `CARGS_*` 共享常量对齐。
  - `cluster_occlusion.slang` & `cluster_soft_rast.slang`：引入保守裁剪空间屏幕范围估算 `projectSphereScreenExtent`，仅在全部 8 角点严格位于近平面前且投影尺寸满足安全上界（微三角 `<= 28 px`、体素砖 `<= 14 px`）时路由至 SW 光栅器，彻底根除 `cluster_soft_rast.slang` 静默丢弃 `> 64 px` 三角形与 `brick_soft_rast.slang` 31×31 截断问题。
  - 修复真实 SPIR-V 接口错配：`vis_tri_frag.slang` `vis_meta` 与 `build.rs` `PerPrimitiveEXT` 统一修正为 `location(1)`；删除 `brick_mesh.slang` / `brick_frag.slang` 未使用的 `LOC8 cells_bda_u2`。
- **真持久槽位 GPUScene、阴影 LWC 精度与通用骨骼插槽**：
  - `gpu_scene.rs` & `snapshot.rs`：移除每帧 28k+ 项全量 `sort_unstable_by_key`；落地真持久 `EntityId -> GPUScene slot` 分配器 + `INST_FLAG_TOMBSTONE` 空闲表复用，静态实体在区块流式加载/卸载期间槽位 100% 稳定（零级联覆写），传统网格按 `BTreeMap` 确定性分批；修复 `shadow_view_proj_cascade` 与 `build_vsm_frame` 过早降级 `f32` 导致的远距 LWC 阴影抖动。
  - `engine-world/{world,lib}.rs`、`engine-procgen/src/foliage.rs`、`engine-runtime/src/runtime.rs`、`apps/citadel-studio/src/kovir.rs`：引入通用 `World.bone_attachments: HashMap<EntityId, BoneSocketAttachment>`，每帧按 `parent_world * bone_mat[bone_index] * local_transform` 更新挂载体（并自动追踪双帧运动矢量）；修复 `NaniteAssembly` 树枝风摆脱节问题（枝基锚定 Bone 0、枝梢柔性二次摆动并绑定主干 `pl.bone_index`）。
- **验证**：全部 Slang 着色器编译通过；`cargo test --workspace` **28/28 全通**，零编译告警。

### Step 5（`6394090`）— 跨模块特化 Fix 与死代码清零（大气 / 阴影 / 后处理 / UAF / World / Runtime / Studio）
- **通用数据驱动大气与虚假 RDG 屏障消除**：
  - `engine-render-core/{snapshot,modules,gpu_scene}.rs` & `render-lighting` & `render-effects` & `shaders/{common,sky_atmosphere,volumetric_fog,sky_effects}.slang`：彻底删除 `RenderConfig.{alpine_atmosphere,enable_aerial_fog}`、`SkyLutPush.flags`、`VolFogPush.mode_flags` 与 `EffectsPush.enable_aerial_fog`，引入每帧双缓冲 64B `GpuAtmosphereParams`（高度雾基密度/高度密度/基准海拔/衰减系数、散射反照率与 3D 大气透视权重、可选高空云雾带参数、地表基准海拔 km 与 Henyey-Greenstein 相函数系数 `g`），由场景按数据自行配置。
  - `render-lighting/src/lib.rs` & `shaders/gtao_pass.slang`：删除 `GtaoPush` 中从未被读取的 `hiz_bda` / `hiz_w` / `hiz_h`（64B -> 48B），并移除 `HalfResHzbGtaoPass` 对 `hiz_buf` 的虚假 RDG 依赖，彻底释放 AsyncCompute 并行重叠窗口。
  - `render-shadow/src/lib.rs` & `shaders/shadow_mask.slang`：删除 `ShadowMaskPush` 中从未读取的近级联 `shadow_map_slot` 及 `ShadowMaskResolvePass` 对 `smap_id` 的虚假 RDG 访问，改为传入真实 `inv_shadow_far_res` 消除 `1.85 / 2048.0` 硬编码。
  - `render-post/src/lib.rs` & `shaders/{bloom_pass,auto_exposure,post_taa_aces,sky_atmosphere}.slang`：删除 `BloomPush.add_slot` 死字段（32B -> 28B）；`ExposurePush.delta_time` 改为传入真实 `snapshot.delta_time_s`；在 `GpuCamera.camera_flags` 中引入显式 `CAMERA_FLAG_RESET_HISTORY`（首帧或相机瞬移 `> 25m` 自动置位），统一驱动 TAA、AutoExposure 与 4-Band SkyIBL Prefilter 的历史重置，消除 `frame_idx > 1u` / `>= 4u` 魔数判断。
  - `shaders/vsm_invalidate.slang` & `gpu_scene.rs`：引入显式 `INST_FLAG_VSM_STATIC_SKIN` 标志，消除着色器对植被位 `flags & 1` 的隐式假设。
  - `shaders/common.slang`：删除已由物理 SkyView 替代的死函数 `evalCelestialSky`、`sggxSurfaceArea`、`sggxDiffuse` 以及死常量 `TAG_VOXEL_FOLIAGE` / `TAG_EMITTER`；`modules.rs` 删除未使用 `RenderStage::TransferAndSkinning` 并按 `PostProcessStage::order()` 排序执行。
- **Core / Assets / UAF / World / Runtime / Studio 全面瘦身与通用化**：
  - `engine-core/src/tags.rs`：删除 5 个未消费死位（`STREAMING_SOURCE`、`RAGDOLL`、`EMITTER`、`TRANSPARENT`、`TOON_SHADING`），清理场景中只写不读的冗余标签；`engine-runtime/src/telemetry.rs` 删除空实现 `UiCommand::ToggleRenderTag`。
  - `engine-assets/src/foliage.rs`：删除 `evaluate_foliage_wind_palettes{_dual}` 未使用的 `_ref_height_m` 参数。
  - `engine-uaf/src/{motion_bank,traits}.rs`：重构腿部骨骼语义解析（同时兼容 Kimodo-SOMA / Mixamo / UE Mannequin，修复此前 `"Right leg_0126"` 误匹配膝盖导致索引回退硬编码 `13/14/17/18` 的隐蔽缺陷），`clip_has_active_leg_motion` 改读 `self.leg_ik_bones[1/3]`；`SkeletonBankBinding` 从骨架绑定姿态计算真实 `leg_bone_lengths`，供 `FootIkTrait` 取代硬编码 `(0.42, 0.42)`。
  - `engine-world/src/world.rs`：集中 `apply_residency_tags` 消除 4 处重复驻留标签逻辑，维护 O(1) `active_foliage_count` 并在 `unload_chunk` 同步清理 `bone_attachments`。
  - `engine-runtime/src/runtime.rs`：将硬编码 `-16 / 96 / 260 / -62` 动态物件复活坐标提取为场景可选配置 `PropRespawnBounds`；按 `world.has_foliage_entities()` 门控植被骨骼风场求值；修正 `"citadel hour"` 日志文案并删除尾部 9 行死 `let _ = ...` 语句。
  - `apps/citadel-studio/src/scene_common.rs`：抽离三场景重复的 `Lcg`、`TourKey`/`catmull_rom`/`sample_tour_spline`、`SceneLightRig`（含 `video_cycle_multiplier` / `min_video_cycle_seconds` 彻底消除 `main.rs` 中的 `if scene == SceneKind::Kovir` 特判）、`push_bp_detail`/`push_bp_proxy` 与 `load_clod_raw`。
- **验证**：全部 Slang 着色器编译通过；`cargo test --workspace` **28/28 全通**，零编译告警。

### Step 6（`d54986f`）— 离线重烘 `.ndag` v9 / `.vtex` v2 与全量 Validation / 基准 / 闪烁 / 视觉验收
- **离线全量烘焙与缓存清理**：
  - 清除全部旧版 v8 `.ndag`、废弃 `.pages` 与 `.index` 缓存，使用 `--bake-dags` 离线重烘 **172 个 `.ndag` v9**（共 `115.09 MiB`，含 36 棵 SGGX 统一植被 DAG / 52,121 砖 / 123,078 体素格）与 **111 个 `.vtex` v2** 预压缩 SVT 金字塔（`165.79 MiB`，git-ignored 本地缓存）；二次执行验证 **172/172 DAG 命中 + 125/125 VTEX 命中（耗时 3.06s）**。
- **验收期间发现并从根因修复的 7 项通用工程问题**：
  1. `engine-rhi-vulkan/src/device.rs`：按 Vulkan 1.3 规范为 `geometry_vis.slang` 的 `SV_PrimitiveID` 重新启用 `PhysicalDeviceFeatures::geometry_shader`（消除 `VUID-VkShaderModuleCreateInfo-pCode-08740`）。
  2. `shaders/cluster_mesh.slang`：`ClusterPrimOut` 声明为 `[[vk::location(0)]]`（Slang 会按顶点输出 location 数量 +1 偏移 `out primitives`，确保发射 SPIR-V `Location 1` 与 `vis_tri_frag.slang` 完全匹配，消除 `VUID-RuntimeSpirv-OpEntryPoint-08743`）。
  3. `engine-render-core/src/{virtual_texture,gpu_scene}.rs`：`dirty_vt_descs` 与 `dirty_pt_vts` 改为持久化 `BTreeSet<u32>`，材质/网格上传改用 `BTreeMap` 按槽位合并，彻底消除单 Transfer 批次同偏移 `SYNC-HAZARD-WRITE-AFTER-WRITE` 冒险且保证瞬时满环永不丢页表更新。
  4. `engine-assets/src/dag_bvh.rs`：收紧体素 DAG 层级误差增长（`(g_max_err * 1.22 + ext_y * 0.0012).max(voxel_size * 0.90)` 与 `max_root_vs = 0.14 * ext_y`），避免指数膨胀同时让远景体素过渡更稳健。
  5. `shaders/virtual_texture.slang`：修复 `vtSampleTriplanarGrad` / `vtSampleTriplanarNormalGrad` 中 `vtDecode*(d, vtSampleGradEx(..., d))` 未定序先读未初始化 `d` 的严重 GPU UB（此前导致平坦地面跳过 X 轴分支时 `VT_FLAG_BC5`/`VT_FLAG_HW_SRGB` 读到随机寄存器垃圾，引发黑白噪点）；同时将物理瓦片 `in_tile` 锚定到查表命中的驻留瓦片坐标 `(res_tx, res_ty)` 消除边界浮点跳变，并将 `uv_wrap` 统一为 `saturate(uv - floor(uv))`。
  6. `shaders/{material_resolve,volumetric_fog,common}.slang`：将 `vnoise2` / `vnoise3` 升级为位精确整数格点哈希 + `saturate(p - floor(p))`（彻底消除负世界坐标下格点噪声出现方格跳变的现象），并统一 `vsmPageCoords` 使用同源 `floor(pf)` 计算 `page_uv`。
  7. `engine-render-core/src/{virtual_texture,streaming}.rs` & `render_thread.rs` & `main.rs`：将 Linear ORM SVT 物理池由 `12×12` 扩至 `16×16`（总计 **1,088 瓦片 / 19.20 MiB**）、对 `root_mip - 1` 预取增加 `>50%` 空闲余量门控，并暴露动态 `svt_tiles_capacity` 消除硬编码 `/976`。
- **实测验证汇总（NVIDIA GeForce RTX 5070）**：

| 场景 | Vulkan 1.3 Core + SyncVal（12f 720p） | 180 帧 1080p 实时吞吐 | Stage 耗时（GT / RT / RHI） | 几何吞吐（源三角 -> 主/影 DAG 三角） | SVT 瓦片 & NDAG 命中 |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Citadel** | **0 错误 / 0 同步冒险**（122.4 FPS） | **121.6 FPS**（8.22 ms/f） | 3.33 / 1.60 / 0.31 ms | 31.9M -> 5.13M / 8.61M | 342/1088（bias 0.00）· 35/35 命中 |
| **Skybridge** | **0 错误 / 0 同步冒险**（127.7 FPS） | **129.0 FPS**（7.75 ms/f） | 3.65 / 1.76 / 0.32 ms | 26.4M -> 2.55M / 3.69M | 93/1088（bias 0.00）· 44/44 命中 |
| **Kovir** | **0 错误 / 0 同步冒险**（42.6 FPS） | **63.6 FPS**（15.72 ms/f） | 6.32 / 4.08 / 0.47 ms | **5.34B** -> 6.41M / 8.31M | 915/1088 · 81/81 命中 · DirtyPatches 1,243/21,063（94.1% 零补丁复用） |

- **Kovir 逐像素闪烁审计（`--flicker-audit`，1280×720）**：
  - `valdrest_moving_sun`：振荡 `>8/255` = **0.02%**（229 px），严重 `>22/255` = **0.00%**（9 px）。
  - `valdrest_steady_sun`：振荡 `>8/255` = **0.02%**（212 px），严重 `>22/255` = **0.00%**（4 px），VSM 静态缓存命中 **87/87（100.0%）**。
  - `citadel_moving_sun`：振荡 `>8/255` = **0.03%**（263 px），严重 `>22/255` = **0.01%**（88 px）。
- **三场景关键帧视觉审查**：Citadel、Skybridge 与 Kovir（含高崖俯瞰、Valdrest 港口村镇、Peninsula Citadel 半岛堡垒与远景黄金时段全景）全部清晰锐利、零噪点、零接缝、零方格跳变；`cargo test --workspace` **28/28 全通**，零编译告警。

### Step 7 — 同步更新 UE5 对比分析文档与最终全仓审计推送
- **文档全面同步至重构落地态**：
  - [01_material_system.md](ue5_analysis/01_material_system.md)：更新至 16 B/px 瘦身 GBuffer、4-bit `ShadingMask`、6× 特化低 VGPR PSO、112B 脏追踪 `GpuOnly` `GpuMaterial`（`MaterialFlags` + `custom_vec0/1`）与每帧双缓冲 128B `GpuWorldSurfaceParams`，全面反映清除 `alpine_biome`、瀑布特化与死轮廓管线后的现状。
  - [02_texture_and_vt_system.md](ue5_analysis/02_texture_and_vt_system.md)：更新至纯 Rust 线性 Mip + BC7/BC5 压缩 + `.vtex` v2 预压缩分块缓存、3 格式分离 2D 物理图集（576 + 256 + 256 = 1,088 瓦片 / 19.20 MiB）、无冲突 `GpuOnly` 祖先回退页表、`O(log N)` LRU、全槽位 26-bit GPU 哈希反馈及 `DeferredDeletionQueue` / `BindlessHeap` 安全回收。
  - [07_nanite_voxelization_and_skinning.md](ue5_analysis/07_nanite_voxelization_and_skinning.md)：更新至 `NDAG` v9（32B `GpuClusterGroup` + 连续根组分区 + 平滑误差递进 + 通用 $O(1)$ 根组早停与统一 BVH8 主/影混合遍历）及 Step 6 三场景 1080p 基准与 0.02% 闪烁审计结果。
  - [08_geometry_system.md](ue5_analysis/08_geometry_system.md)：更新至真持久 `EntityId -> slot` + `TOMBSTONE` 空闲表 `GpuOnly` GPUScene（94.1% 静态零覆写）、24B 精简顶点 + 8B 可选蒙皮流、显式 `MeshFlags`、保守裁剪范围 SW 微三角 & 体素路由、阴影/VSM `f64` LWC 精度与通用 `World.bone_attachments`。
  - [ue5_source_analysis.md](ue5_source_analysis.md) 与 [README.md](../README.md)：同步 19 库 Crate + 1 Studio 应用、40 个 Slang 着色器、172 份 `.ndag` v9 与三场景实测指标，并接入本进度文档入口。
- **全仓最终安全与完整性审计**：全追踪文本文件零 PII / 零本地绝对路径，全 Markdown 相对链接 100% 有效，工作区 `render_lab` 与 `UnrealEngine` 源码目录保持零改动。

---

## 几何 P2 演进日志（簇页级按需几何流式 + GPU 原生零展平 Nanite Assemblies）

### P2-1（`7710063`）— `NDAG` v10 自包含 64 KiB/128 KiB 几何页格式与 `FFixupChunk` 依赖引擎
- **真实 DAG 父子依赖追踪（`engine-assets/src/dag_bvh.rs`）**：在 `bake_mesh_dag_bvh` 的 `ReduceGroup` 阶段显式记录每个父簇对应的生成子组 `child_group_idx`（含根组连续分区后的索引重映射）以及各组 `group_lod_levels`，导出 `BakedClusterDag::{cluster_child_group, group_lod_levels}`。
- **共享紧致顶点 ABI 上移（`engine-assets/src/types.rs`）**：将 24B `GpuVertex`、8B `GpuSkinVertex`、`pack_oct_normal_snorm16x2` 与 `pack_skin_vertex` 提升至 `engine-assets` 单一真源（`engine-render-core::snapshot` 直接重导出，消除跨 Crate 重复）。
- **UE 5.10 风格分页与 `FFixupChunk` 打包器（`engine-assets/src/dag_paging.rs`）**：
  - 定义 64B `GpuGeomPageHeader`、32B `GpuPagedClusterGroup`（含动态修补的 `resident_page_cluster`）、40B `PageStreamingState`（含绝对 `bulk_offset`、`fixup_size`、`page_size`、拓扑 `deps_start/count`、`lod_level` 与 `page_crc32`）、`FixupChunk`（`GroupFixup` / `PartFixup` / `ParentFixup`）与 80B `NdagHeaderV10`。
  - 小资产（整资产 `<= 64 KiB`）自动单根页封装实现零流式开销；大资产将根截断组封入常驻 **64 KiB 根页**，非根组严格按 `(lod_level DESC, Morton3D ASC)` 打包为 **128 KiB 流式页**，数学保证所有页依赖无环（`dep_page < page_idx`）；每页内 16B 对齐自包含 `GpuMeshlet[]`、`GpuVertex[]`、可选 `GpuSkinVertex[]`、局部三角索引、`GpuVoxelBrick[]`、`GpuVoxelCell[]` 与 `bone_influences[]`。
  - 拆分 `.ndag` v10 磁盘布局为 `[Header | Metadata + Root Pages (header_crc32)] + [Streaming Pages (逐页 page_crc32)]`，`PagedDagMetadata::load_from_file` 仅读元数据与根页，彻底跳过磁盘上的多 MiB 流式页，留待 `DiskIoService` 按偏移异步按需读取。
- **验证**：`cargo test --workspace` **29/29 全通**（含新增 `paged_ndag_v10_fixup_chunk_and_watertight_residency_invariants` 单测，形式化验证从根页 -> 逐页安装 -> 逐页淘汰的每一步 `MESHLET_FLAG_STREAMING_LEAF` 均为 100% 无缝截断），零编译告警。

### P2-2（`a98f6b4`）— 真实簇页级按需几何流式系统（`GeometryStreamingSystem` + 全管线着色器分页 ABI）
- **物理页池与异步按需流式引擎（`engine-render-core/src/geometry_streaming.rs`）**：
  - 分配两个 `MemoryLocation::GpuOnly` 物理几何页池：64 KiB 常驻根页池 `geom_root_pool_buf`（`512 × 64 KiB = 32 MiB`）与 128 KiB 按需流式页池 `geom_stream_pool_buf`（`512 × 128 KiB = 64 MiB`）。
  - 挂载独立后台 `DiskIoService` 按 `PageStreamingState.bulk_offset` 读取 CRC32 校验的 `[FixupChunk || PagePayload]`，支持 UE 5.10 风格 `AddParentRequests` 父页提权（`prio + 1`）、`child_resident_count` 父子拓扑保护与 `O(log N)` 惰性最小堆 LRU（优先级 `(last_used_timeline << 8) | lod_level`）+ 祖先保活触碰。
  - 统一 `apply_page_fixups` 在安装/淘汰时经专用 Transfer 队列原子下发页体与 4 字节 `resident_page_cluster` / `MESHLET_FLAG_STREAMING_LEAF` 修补；同帧写入页体的 4 字节修补原位合并进 `full_page_writes`，其余经 `BTreeMap` 去重，数学保证零 Transfer WAW 同步冒险。
- **彻底淘汰全量整资产驻留与 v9 旧代码（`engine-assets` / `engine-procgen` / `engine-render-core` / `render-geometry` / `engine-runtime`）**：
  - 精简 `GpuClusterAsset` 至 64B（仅保留 `bvh_bda` + `groups_bda` + 元数据）；删除 `GpuClusterMeshBuffers` 及 v9 `.ndag` 序列化代码；`GpuMeshBuffers::{vertex_buf, skin_buf, index_buf}` 改为 `Option<GpuBuffer>`，DAG 网格在 GPU 侧零整资产顶点/蒙皮/索引缓冲占用。
  - `GpuCamera` 扩至 752B 暴露物理池与反馈 BDA；新增每帧 `geom_feedback_hash_buf`（`uint[1024]`）、`geom_feedback_compact_buf`（`uint2[513]`）与 `geom_page_used_bits_buf`（`uint[32]`）+ `N - 2` 回读与 RDG 清零/拷贝 Pass（`ClearGeomFbHashBuf` / `ClearGeomFbCompactBuf` / `ClearGeomUsedBitsBuf` / `CopyGeomFeedbackCompactToHost` / `CopyGeomPageUsedBitsToHost`）。
- **11 个 Slang 着色器全面切换 `NDAG` v10 分页 ABI**：
  - 更新 `common.slang`、`cluster_instances.slang`、`cluster_bvh.slang`、`cluster_occlusion.slang`、`cluster_mesh.slang`、`cluster_soft_rast.slang`、`cluster_shadow_mesh.slang`、`brick_mesh.slang`、`brick_soft_rast.slang`、`brick_shadow_mesh.slang` 与 `material_resolve.slang`：取消全局 `meshlet_vertices` 间接查表，直接通过 `fetchPagedCluster` 读取自包含物理页载荷；`cluster_bvh.slang` 在 `MESHLET_FLAG_STREAMING_LEAF` 节点触发 `emitGeomPageRequest` 并无缝回退绘制父簇；主/影遍历统一经 `markGeomPageUsed` 置位活跃页位图；`VisBuffer64` 位布局保持 100% 兼容。
- **验证**：全部 40 个 Slang 着色器零错全编通过；`cargo test --workspace` **29/29 全通**，零编译告警。

### P2-3（`b3bf932`）— GPU 原生零展平 Nanite Assemblies（`AssemblyTransforms` SSBO + 直接子 DAG 遍历）
- **世界层与持久化 `AssemblyTransforms` SSBO（`engine-world` / `engine-render-core` / `engine-runtime`）**：
  - `EntitySpawnDesc` 与 `World` 新增可选 `assembly: AssetId` 绑定（`World.assemblies` 在 `despawn` 与 `unload_chunk` 中同步清理，64 KiB SoA 内存块布局保持 0 膨胀）；`extract_snapshot` 为装配体实体提取精确复合局部包围球与 12 骨双帧植被风场切片。
  - 新增 80B POD `GpuAssemblyPart` 与 1.25 MiB 持久化 `GpuOnly` `assembly_transforms_buf`（`MAX_ASSEMBLY_PARTS = 16,384`，通过 `GpuCamera.assembly_transforms_bda` 暴露），`ensure_assembly_uploaded` 按唯一 `NaniteAssemblyAsset` 去重注册全部共享部件子 DAG 与材质，并在 `drain_gpu_scene_transfers` 经 `BTreeMap` 合并零 WAW 上传；`GpuDrawInstance` 扩至 112B（新增 `assembly_transform_offset/count`，`GpuInstancePatch` 恰为 128B 两缓存行）；`bvh_nodes_a/b/deferred_buf` 升级为 `uint4`（`MAX_BVH_QUEUE = 524,288`，总显存不变）。
- **全管线 12 个 Slang 着色器支持直接子 DAG 遍历与 UE 5.10 正交化父骨继承**：
  - `common.slang` 实现 `orthogonalizeMat4`（Modified Gram-Schmidt 保留轴长与平移、消除父骨剪切）、`resolveAssemblyEffective`（未蒙皮 `eff_lod_model` 计算时间稳定的 `projectErrorPixels`，蒙皮 `eff_model` 执行剔除与光栅化）、`resolveAssemblyEffectiveDual`（双帧精确运动矢量与逐部件 `tint` 混合）及 `decodeVisInstanceAndPart`。
  - `cull_frustum.slang` 自动跳过装配体实例；`cluster_instances.slang` 在粗实例级视锥/阴影剔除后直接将全部共享部件子 DAG 展开至 `O(1)` 根早停、BVH8 主队列与统一 BVH8 阴影队列；`cluster_bvh.slang` / `cluster_occlusion.slang` / `cluster_mesh.slang` / `cluster_soft_rast.slang` / `cluster_shadow_mesh.slang` / `brick_mesh.slang` / `brick_soft_rast.slang` / `brick_shadow_mesh.slang` 全程通过队列 `job.w`（零 VisBuffer64 位宽变更）无损传递 `part_slot`，并在 `cluster_mesh.slang` 输出部件 `eff_mat_idx` 支持逐部件 Alpha 裁切；`material_bin_count.slang` 与 `material_resolve.slang` 解码 `(inst_idx, part_slot)` 实现逐部件 `ShadingModel` 分桶与双帧蒙皮解析。
- **Kovir 场景零展平升级与单测验证（`apps/citadel-studio/src/kovir.rs` / `engine-procgen`）**：
  - 移除 `kovir.rs` 中将 6 棵英雄装配针叶树 CPU 展平为 ~300 个独立实体 + ~294 条 `World.bone_attachments` 每帧更新的代码，改为仅生成 **6 个单一 ECS 实体**；顺带修正 `engine-procgen/src/foliage.rs` 低枝骨骼匹配拼写 `"bough_low"`。
  - 新增 `gpu_native_zero_flattening_assembly_extracts_single_item_with_skin_and_tight_bounds` 单测；`cargo test --workspace` **30/30 全通**，零编译告警。

### P2-4（`5529e8d`）— 全量重烘 `.ndag` v10 与三场景 Validation / 基准 / 闪烁 / 视觉验收
- **离线重烘与缓存策略**：
  - 删除全部 v9 `.ndag`，`--bake-dags` 重烘 **172 个 `.ndag` v10**（Kovir 137 + Skybridge 35；共 **234 个 64 KiB 根页 + 3,353 个 128 KiB 流式页**，36 棵 SGGX 植被 DAG），首次 18.31s，二次执行 **172/172 命中（3.15s）**。
  - v10 自包含页按簇组复制顶点并做 16B 对齐，磁盘体积由 115.09 MiB 增至 **422.10 MiB**（单文件最大 78.13 MiB）。`.ndag` 是由网格内容哈希确定性派生、运行时缺失即自动重烘的缓存，因此改为与 `.vtex` 一致的 git 忽略本地缓存（`/assets/baked_dag/`），仓库不再提交派生二进制。
- **验收中发现并从根因修复的 3 项通用流式缺陷（`geometry_streaming.rs` / `main.rs`）**：
  1. **重复页 I/O 与无界就绪队列**：磁盘读完成即清除 `stream_pending_io`，而页面可能因页池已满在就绪队列中滞留，下一帧 GPU 反馈再次提交同一页读取（Kovir `ioPend` 峰值 7,673，远超该场景全部 2,751 个流式页）。改为页面从提交到安装（或丢弃）全程保持 pending；引入 UE `MaxPendingPages` 等价的 `MAX_PENDING_PAGES = 128`（CPU 侧在途 + 就绪上限 16 MiB）；反馈请求按优先级降序处理，父依赖页先于子页提交；就绪但连续 `PENDING_PAGE_MAX_AGE_FRAMES = 6` 帧未被再次请求的页面自动老化释放。修复后 Kovir `ioPend` 7,673 → 107，相同 180 帧内流入 1,260 → 751、淘汰 748 → 239，RT 7.04 → 4.77 ms。
  2. **流式页池小于工作集导致 LRU 抖动**：512 × 128 KiB（64 MiB）页池在 Kovir 中持续满载并反复淘汰（静止相机 300 帧仍无法收敛）。按 UE `r.Nanite.Streaming.StreamingPoolSize` 的量级扩容为 **2,048 × 128 KiB = 256 MiB**，GPU 活跃页位图同步扩为 2,048 bit（Rust `USED_BITS_WORDS` 与 Slang `GEOM_MAX_STREAM_PAGES` 镜像常量）。扩容后三场景 180 帧内 **0 淘汰、0 未决请求、0 在途 I/O**，Kovir 实际活跃页 850（证实旧池容量不足），主视图三角由 5.68M 提升至 6.42M。
  3. **录制首帧冷缓存**：视频录制原先固定预热 4 帧，首帧植被仍为粗糙根簇体素块。改为 UE Movie Render Queue 式“流式收敛预热”：几何页与 SVT 瓦片连续 3 帧无上传且无在途 I/O 才开始录制（上限 300 帧），Kovir 41 帧（1.02s）收敛，首帧与稳态画面一致。
- **实测验证（NVIDIA GeForce RTX 5070）**：

| 场景 | Vulkan 1.3 Core + SyncVal（12f 720p） | 180 帧 1080p 吞吐 | Stage（GT / RT / RHI） | DAG 主 / 影三角 | NDAG v10 几何页（根 + 流式 / 活跃 / 淘汰） |
| :--- | :--- | :--- | :--- | :--- | :--- |
| **Citadel** | **0 校验消息** | **101.2–112.4 FPS** | 3.55 / 1.93 / 0.43 ms | 5.09M / 8.58M | 79 + 563 / 414 / 0 |
| **Skybridge** | **0 校验消息** | **107.9–119.7 FPS** | 3.82 / 2.05 / 0.42 ms | 2.51M / 3.67M | 88 + 540 / 414 / 0 |
| **Kovir** | **0 校验消息** | **58.7–59.7 FPS（53.4 亿源三角/帧）** | 6.48 / 5.48 / 0.61 ms | 6.42M / 7.87M | 98 + 1,557 / 850 / 0 · 5 个 GPU 零展平装配体（45 个共享部件槽） |

- **与 Step 6（v9 全量驻留）对比**：Citadel 121.6 / Skybridge 129.0 / Kovir 63.6 FPS → 本轮多次运行区间如上，Citadel 与 Skybridge 约低 8–15%、Kovir 约低 6–8%，三者均为 GPU 受限（slot-wait 6–11 ms）。主要开销来源是每簇额外一次页头读取与 BVH 队列 `uint2 -> uint4`；换来的是 DAG 网格全量顶点/索引显存清零与按需驻留。
- **Kovir 闪烁审计（1280×720）**：`valdrest_moving_sun` 振荡 **0.05%**（严重 0.01%）、`valdrest_steady_sun` **0.02%**（严重 0.00%，VSM 静态缓存 **87/87**）、`citadel_moving_sun` **0.02%**（严重 0.01%）。
- **视觉验收**：34s Kovir 巡游视频（1,020 帧）`Temporal Spikes: 0`、`Max dLuma 1.90/255`；关键帧检查高崖俯瞰、Valdrest 港口、峡湾与半岛城堡均无流式空洞或簇缺失。
- **已知待办**：Kovir 1080p 下 SVT 物理池 927/1088 驻留并触发 `mipBias 2.00`（纹理侧压力，与本次几何改动无关）；v10 页内顶点为未压缩 24B 格式，后续可参照 UE 的位打包量化缩减磁盘与页池占用。
- **验证**：`cargo test --workspace` **30/30 全通**，零编译告警。

### P2-5 — UE5 分析文档同步与最终审计
- **文档同步**：[08_geometry_system.md](ue5_analysis/08_geometry_system.md)（对比表“顶点布局 / GPUScene / 虚拟几何流式 / Assemblies”四行与演进路线改为 P2 落地态，P3 改为比特流量化 + `TranscodePageToGPU` + 流式质量缩放）、[07_nanite_voxelization_and_skinning.md](ue5_analysis/07_nanite_voxelization_and_skinning.md)（`NDAG` v10 统一打包、新增装配体骨骼继承对齐行、实测改为 v10 数据并列出与 v9 的差异）、[ue5_source_analysis.md](ue5_source_analysis.md)（架构图、07/08 行、路线图前言）、[dag_bvh_culling_algorithms.md](dag_bvh_culling_algorithms.md)（第二章结构体与磁盘格式改为 v10，新增第七章：页寻址、`STREAMING_LEAF` 回退与 GPU 请求去重、CPU 流式状态机、零展平装配体双矩阵规则）与 [README.md](../README.md)。
- **审计**：全部 git 追踪文本文件零 PII / 零本地绝对路径；修复 [assets/README.md](../assets/README.md) 中从旧仓库沿用、指向不存在路径的 13 处失效链接（代码链接改指本仓库实际源码，未随仓库分发的资产去掉链接并注明），全部 Markdown 相对链接可解析；`render_lab` 与 `UnrealEngine` 工作区零改动。
