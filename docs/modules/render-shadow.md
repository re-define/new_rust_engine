# render-shadow · 硬件光追主光阴影与 256 页虚拟阴影图（VSM）

[模块索引](../modules.md) · [包清单](../../crates/render-shadow/Cargo.toml) · [光照与阴影装配](../lighting/frame.md) · [NDAG 阴影遍历](../ndag-culling.md)

## 1. 模块作用与定位

`render-shadow` 紧随 `render-material` 执行，负责为主方向光（太阳/月亮）生成屏幕空间阴影掩码 **`ShadowMask`（`bb.shadow_mask`）**，提供两套完全互斥、按设备能力与 CLI 开关自动切换的后端：
1. **硬件光追主光阴影（`RayShadows`）**：在支持硬件射线查询与 NV 簇加速结构的设备上，通过 `request_resources` 声明 `primary_shadows()`，直接针对 `vis64_buf` + `surface_buf` 追踪主光阴影射线并结合材质镂空裁剪输出锐利/软阴影掩码。
2. **15 阶段虚拟阴影图 + 远景级联（`Vsm`）**：当设备无硬件光追或显式选择 `--shadows vsm` 时，维护 256 槽双切片物理页缓存（`vsm_pool`）+ 远景深度级联（`shadow_map_far`），按需仅光栅化屏幕上可见且脏的近景阴影页，自动处理簇队列溢出的根切面重试回退。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [schedule.rs](../../crates/render-shadow/src/schedule.rs) | `add_shadow_systems` | 向 `RenderSystemGraph` 同时注册 `RayShadows` 与 15 阶段 `Vsm`（二者通过 `is_enabled` 互斥激活，均输出逻辑资源 `"ShadowMask"`） |
| [lib.rs](../../crates/render-shadow/src/lib.rs) | `RayShadows`、`Vsm`（15 变体）、全部带编译期大小断言的 Push 常量（含 `RayShadowPush` 48B、`ShadowDepthPush` 64B、`VsmAllocPush` 64B 等） | 调度 `MegaGeometryRayShadows` 或 VSM 清除、失效、标记、分配、清脏页、合并物理页与解析 `ShadowMaskResolvePass` |
| [culling.rs](../../crates/render-shadow/src/culling.rs) | `indexed`、`walk`、`resolve` | 传统阴影近/远景剔除；`ShadowInstanceSeed` + `BvhPass::Shadow` 多级 BVH8 遍历；`Cull`/`Check`/`Retry`/`CheckRetry` 带溢出自动回退至根切面保护 |
| [raster.rs](../../crates/render-shadow/src/raster.rs) | `record(..., virtual_pages: bool)` | 统一录制无附件 VSM 物理深度光栅（写入 `vsm_depth_buf`，`vk::Format::UNDEFINED`）与远景级联深度图（`bb.shadow_map_far`，`D32_SFLOAT`），结合并行二级命令缓冲与 `VK_EXT_mesh_shader` 三角/砖块阴影着色器 |

---

## 3. 帧内执行流程（`RdgQueue::Graphics`）

```mermaid
flowchart TD
  DEC{"shadows_enabled &&<br/>rays.primary() != 0 ?"}
  DEC -->|是: RayShadows| RS["MegaGeometryRayShadows<br/>读 TLAS / vis64 / surface / gbuf_normal / cutouts → 写 bb.shadow_mask"]
  DEC -->|否: 15 阶段 Vsm| V1["VsmClearMask → VsmInvalidate → VsmMark (after HiZFinal) → VsmAllocate (256 物理页)"]
  V1 --> V2["ShadowTraversal → ShadowCull/Check/Retry/CheckRetry & IndexedShadowCull"]
  V2 --> V3["VsmClearTiles → VsmRasterNear (vsm_depth_buf) & VsmRasterFar (shadow_map_far)"]
  V3 --> V4["VsmMerge (写入双切片 vsm_pool) → VsmResolve (ShadowMaskResolvePass → bb.shadow_mask)<br/>标记 vsm_pool / vsm_tags_buf / vsm_depth_buf 为跨帧外部持久输出"]
```

- 下游消费：`render-denoise::Temporal::Shadow` 接收 `bb.shadow_mask` 做时域滤波，再交由 `render-lighting::DirectLighting::Shade`。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 外部依赖 | `anyhow`、`ash`、`bytemuck` |
| 禁止依赖（CI 强制） | 任何其他 `render-*` 包与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 分别对比 VSM 与硬件光追主光阴影
cargo run --release --locked -p citadel-studio -- --scene afterlight --shadows vsm --benchmark 120
cargo run --release --locked -p citadel-studio -- --scene afterlight --rays hardware --shadows mega --benchmark 120
# 在有 Vulkan 环境中运行 VSM 回归测试
cargo test --release --locked -p citadel-studio vsm -- --ignored --test-threads=1
```
