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
| **Step 3** | 通用数据驱动材质架构（彻底移除 `alpine_biome`、瀑布 WPO 与色板特化） | **已完成** | *(本提交)* | 彻底删除 `alpine_biome` 5 重耦合分支、瀑布 `flags & 2` 特化 WPO、硬编码 `0.92` 体素压暗、全局 `3.2×` 自发光倍增、滑移 `sin(world_pos)` 地形棋盘格、硬编码绿叶 SSS 与 SGGX 天顶偏置，以及整条零实体死轮廓管线；落地 112B 通用 `GpuMaterial`（`MaterialFlags` + `custom_vec0/1`）、每帧双缓冲 `GpuWorldSurfaceParams`（零 Frame N-1 竞态）、地形 `orm_tex` 真实采样、双时刻流体位移速度场、通用 `build_uv_lut_texture`、`ClearMatBinMetaBuf` 归位 `render-material` 并移除 `sky_effects` 冗余 `GBuf_Normal` 读取；28/28 单测全通 |
| **Step 4** | 统一几何 DAG / BVH 剔除、真持久槽位 GPUScene 与 GPU 装配体绑定 | 待开始 | — | 彻底消除全部字符串名称启发式（`dag_bvh.rs`、`snapshot.rs`、`gltf_loader.rs`）；删除假 32 MiB `page_pool` 与错位 `id & 127` 单元映射；删除 `ProxyOnly` 尾扫特化旁路与 `0.82` 植被 LOD 魔数，统一为显式 `root_group_start/count` 通用早停 + 单一 BVH8 主/影遍历；修复 SW 微三角静默丢弃与 `NaniteAssembly` 骨骼继承；落地稳定 `EntityId -> slot` + `TOMBSTONE` 持久 GPUScene 与阴影 LWC 精度修复 |
| **Step 5** | 跨模块特化 Fix 与死代码清零（大气/阴影/后处理/UAF/World/Runtime/Studio） | 待开始 | — | 移除 `RenderConfig.alpine_atmosphere` 替换为通用 `AtmosphereConfig`；移除 `GtaoPush.hiz_*` 与 `ShadowMaskPush.shadow_map_slot` 虚假 RDG 依赖；修复曝光真实 `dt`、显式 `RESET_HISTORY` 标志、UAF 硬编码骨骼号 `14/18` 与固定腿长、Runtime 硬编码复活边界与 Studio 重复代码 |
| **Step 6** | 离线重烘 `.ndag` v9 + `.vtex` v2 并执行全量 Vulkan Validation / 基准 / 视觉验收 | 待开始 | — | 离线重烘全场景缓存；三场景（Citadel / Skybridge / Kovir）Khronos Vulkan 1.3 Core + SyncVal **0 错误 / 0 冒险**；1080p 基准测试、静止太阳闪烁审计与截图视觉检查 |
| **Step 7** | 同步更新 UE5 对比分析文档与总索引并完成最终验收推送 | 待开始 | — | 同步刷新 `01`、`02`、`07`、`08`、`ue5_source_analysis.md` 至最终架构态，通过全链接与零 PII 校验并推送 |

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

### Step 3 — 通用数据驱动材质架构与特化分支清零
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
