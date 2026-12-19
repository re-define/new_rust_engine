# render-shadow · 硬件光追主光阴影与按需延迟分配的 256 页虚拟阴影图（VSM）

[模块索引](../modules.md) · [包清单](../../crates/render-shadow/Cargo.toml) · [engine-rhi](engine-rhi.md) · [光照与阴影装配](../lighting/frame.md) · [NDAG 阴影遍历](../ndag-culling.md)

## 1. 模块作用与定位

`render-shadow` 紧随 `render-material` 执行，负责为主方向光（太阳/月亮）生成屏幕空间阴影掩码 **`ShadowMask`（`bb.shadow_mask`）**，独立拥有自身全部着色器、管线与 VSM 私有资源，且**零 `ash` 依赖**，提供两套完全互斥、按设备能力与 CLI 开关自动切换的后端：
1. **硬件光追主光阴影（`RayShadows`）**：在支持硬件射线查询与 NV 簇加速结构的设备上，通过 `request_resources` 声明 `primary_shadows()`，直接针对 `vis64_buf` + `surface_buf` 追踪主光阴影射线并结合材质镂空裁剪输出阴影掩码；启用此路径时 `VsmShadowState` 永不初始化，可为全场景节省约 **118 MiB VRAM**。
2. **15 阶段虚拟阴影图 + 远景级联（`Vsm`）**：当设备无硬件光追或显式选择 `--shadows vsm` 时，由 [vsm_state.rs](../../crates/render-shadow/src/vsm_state.rs) 在 `FeatureStorage` 中按需懒分配 256 槽双切片物理页缓存（`vsm_pool`，2048×4096 `R32Sfloat`）+ 远景深度级联（`shadow_map_far`，`D32Sfloat`）及全部 VSM 元数据/队列缓冲，并发布 `VsmResources` 至黑板供体积雾等下游使用。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [build.rs](../../crates/render-shadow/build.rs) | 20 个 `ShaderTarget`（13 计算 + 7 光栅阶段） | 编译 `vsm_{check,indexed,seed,nodes,retry,cull,clear,invalidate,mark,allocate,populate}`、`shadow_mask`、`ray_shadow`，以及 `cluster_shadow_mesh`、`brick_shadow_mesh`、`brick_shadow_frag`（含 `PerPrimitiveEXT`）、`vsm_raster`（近/远片元）与 `shadow_depth` |
| [pipelines.rs](../../crates/render-shadow/src/pipelines.rs) | `ShadowPipelines` | 通过 `PipelineRegistry` 懒编译 12–13 条计算管线（`ray_shadow` 按 `supports_ray_queries()` 条件编译）与 6 条动态渲染光栅管线（`shadow_depth`、`vsm_raster`、以及支持 Mesh Shader 时的 `cluster_shadow_mesh`/`brick_shadow_mesh`/`vsm_tri`/`vsm_brick`，缓存于 `render_shadow_raster.vkcache`） |
| [vsm_state.rs](../../crates/render-shadow/src/vsm_state.rs) | `VsmShadowState` | 基于 `FeatureStorage::get_or_init` 按需分配 11 块 VSM GPU 缓冲与 2 张物理图像（从 `engine_rhi` 导入 `MemoryLocation`、格式与屏障描述），完成首次初始化清零/布局转换、注册 Bindless 槽并幂等绑定 `VsmResources` 至 RDG 与黑板 |
| [schedule.rs](../../crates/render-shadow/src/schedule.rs) | `add_shadow_systems` | 向 `RenderSystemGraph` 同时注册 `RayShadows` 与 15 阶段 `Vsm`（二者通过 `is_enabled` 互斥激活，均输出逻辑资源 `"ShadowMask"`） |
| [lib.rs](../../crates/render-shadow/src/lib.rs) | `RayShadows`、`Vsm`（15 变体）、全部带编译期大小断言的 Push 常量（`RayShadowPush` 48B、`ShadowDepthPush` 64B、`ClusterShadowPush` 80B、`BrickShadowPush` 80B、`VsmAllocPush` 64B、`ShadowMaskPush` 64B 等，已清理无用 `cascade_idx` 字段） | 调度 `MegaGeometryRayShadows` 或 VSM 清除、失效、标记、分配、清脏页、合并物理页与解析 `ShadowMaskResolvePass` |
| [culling.rs](../../crates/render-shadow/src/culling.rs) | `indexed`、`walk`、`resolve` | 传统阴影近/远景剔除；`ShadowInstanceSeed` + `BvhPass::Shadow` 多级 BVH8 遍历；`Cull`/`Check`/`Retry`/`CheckRetry` 带溢出自动回退至根切面保护 |
| [raster.rs](../../crates/render-shadow/src/raster.rs) | `record(..., virtual_pages: bool)` | 统一录制无附件 VSM 物理深度光栅（写入 `vsm_depth_buf`，`Format::Undefined`）与远景级联深度图（`vsm_res.far_map`，`Format::D32Sfloat`），结合并行二级命令缓冲与 `VK_EXT_mesh_shader` 三角/砖块阴影着色器 |

---

## 3. 帧内执行流程（`RdgQueue::Graphics`）

```mermaid
flowchart TD
  DEC{"shadows_enabled &&\nrays.primary() != 0 ?"}
  DEC -->|"是: RayShadows (零 VSM 显存)"| RS["MegaGeometryRayShadows\n读 TLAS / vis64 / surface / gbuf_normal / cutouts → 写 bb.shadow_mask"]
  DEC -->|"否: 15 阶段 Vsm (懒初始化 VsmShadowState)"| V1["VsmClearMask → VsmInvalidate → VsmMark (after HiZFinal) → VsmAllocate (256 物理页)"]
  V1 --> V2["ShadowTraversal → ShadowCull/Check/Retry/CheckRetry & IndexedShadowCull"]
  V2 --> V3["VsmClearTiles → VsmRasterNear (vsm_depth_buf) & VsmRasterFar (shadow_map_far)"]
  V3 --> V4["VsmMerge (写入双切片 vsm_pool) → VsmResolve (ShadowMaskResolvePass → bb.shadow_mask)\n标记 vsm_pool / vsm_tags_buf / vsm_depth_buf 为跨帧外部持久输出"]
```

- 下游消费：`render-denoise::Temporal::Shadow` 接收 `bb.shadow_mask` 做时域滤波，再交由 `render-lighting::DirectLighting::Shade`；`render-effects::Atmosphere::FogInject` 在非光追主光路径下通过黑板 `VsmResources` 采样 `vsm_pool`。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi](engine-rhi.md)（全部枚举/屏障/动态渲染描述）、[engine-rhi-vulkan](engine-rhi-vulkan.md)（仅 `vsm_state.rs` 用于按需分配 `GpuBuffer`/`GpuImage`/`MemoryClass`） |
| 构建依赖 | [engine-shader-build](engine-shader-build.md) |
| 外部依赖 | `anyhow`、`bytemuck`（零 `ash` 直接依赖） |
| 禁止依赖（CI 强制） | `ash`、任何其他 `render-*` 包与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 核对依赖边界（确认零 ash 依赖）
cargo tree --locked -p render-shadow -e normal --depth 1
# 分别对比 VSM 与硬件光追主光阴影
cargo run --release --locked -p citadel-studio -- --scene afterlight --shadows vsm --benchmark 120
cargo run --release --locked -p citadel-studio -- --scene afterlight --rays hardware --shadows mega --benchmark 120
# 在有 Vulkan 环境中运行 VSM 回归测试
cargo test --release --locked -p citadel-studio vsm -- --ignored --test-threads=1
```
