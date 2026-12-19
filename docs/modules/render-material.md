# render-material · 基于 VisBuffer 的开放式材质分桶延迟着色与 SVT 反馈

[模块索引](../modules.md) · [包清单](../../crates/render-material/Cargo.toml) · [engine-rhi](engine-rhi.md) · [几何材质与贴图专题](../geometry-material-texture.md) · [表面解析](../lighting/surface.md)

## 1. 模块作用与定位

`render-material` 紧接在 `render-geometry`（`HiZFinal`）之后运行，完成从 64-bit `vis64_buf` 到屏幕表面属性缓冲（G-Buffer、紧凑表面记录与精准运动向量）的**完全计算驱动延迟解析**，同时保持零 `engine-rhi-vulkan` / `ash` 依赖：
1. **开放式材质分桶注册表（`MaterialPassRegistry`）**：对接 `engine-assets` 的开放式 `ShadingModel(u16)` / `MaterialSchemaRegistry`，不再受限于封闭枚举；内置 7 个标准分桶（`PBR`、`TOON`、`FOLIAGE`、`WATER`、`EMITTER`、`TERRAIN` 与 `PBR_EXTENDED`），并允许游戏或插件通过 `MaterialPassRegistry::register` 与 `add_material_systems_with` 注册自定义 `MaterialBinId` 及其间接计算命令构造器，消除不同材质分支在同一 GPU Wavefront 中的发散。
2. **独立着色器归属与懒编译**：通过 [build.rs](../../crates/render-material/build.rs) 独立编译 11 个计算着色器（4 个分桶前置 Pass + 7 个材质求值入口），运行期经 `MaterialPipelines` 并行编译并缓存于 `FeatureStorage`。
3. **统一像素表面重建与 SVT 反馈**：从 `vis64_buf` 回查传统三角形、Paged Cluster DAG 网格簇或微体素砖块，结合 `reconstruction.gradient_scale()` 计算纹理 Mip 梯度并执行材质图求值，输出 `gbuf_albedo`、`gbuf_normal`、`surface_buf` 与 `motion_vectors`，同时经 `ComputeAtomicOverlap` 并发向 `svt_feedback_buf` 写入缺失纹理瓦片需求。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [build.rs](../../crates/render-material/build.rs) | 通过 `engine-shader-build` 编译 11 个计算着色器：`material_bin_count`、`material_bin_count_audit`、`material_bin_reserve`、`material_bin_scatter` 与 `material_resolve` 的 7 个着色入口（`cs_pbr`、`cs_pbr_extended`、`cs_toon`、`cs_foliage`、`cs_water`、`cs_emitter`、`cs_terrain`） |
| [pipelines.rs](../../crates/render-material/src/pipelines.rs) | `MaterialPipelines`：经 `PipelineRegistry::compile_compute_batch` 并行懒编译全部 11 条计算管线并存入 `FeatureStorage` |
| [lib.rs](../../crates/render-material/src/lib.rs) | 开放式分桶标识 `MaterialBinId(pub usize)`、`MaterialBinDesc`、`MaterialBinCommandBuilder`、`MaterialPassRegistry`（`empty()`/`builtin()`/`register()`/`bins()`）；`MaterialStage`（`Clear`/`Count`/`Reserve`/`Scatter`/`Shade(MaterialBinDesc)`）；4 组带大小断言的 Push 常量（`MaterialBinPush` 40B、`MaterialBinScatterPush` 24B、`MaterialReservePush` 16B、`MaterialResolvePush` 40B）；`VisibilityInputs` 黑板缓存一次性共享 12 个可见性/簇缓冲的 `RdgBufferId` |

---

## 3. 帧内执行顺序（全部位于 `RdgQueue::Graphics`）

```mermaid
flowchart LR
  C["1. MaterialClear\nfill_buffer(0) 清空 mat_bin_meta_buf 与 svt_feedback_buf"] --> CNT["2. MaterialCount (after HiZFinal)\n解码 vis64_buf → 4-bit/px shading_mask_buf + 统计各桶像素数\n同时为空背景像素写入天空默认 GBuffer 与相机运动向量"]
  CNT --> RSV["3. MaterialReserve ([1,1,1])\n计算各桶前缀和偏移 → 写入 mat_args_buf 间接派发参数与统计"]
  RSV --> SCT["4. MaterialScatter\n读 shading_mask_buf 将像素坐标紧缩写入 mat_pixel_list_buf"]
  SCT --> SHD["5. 间接派发 MaterialPassRegistry 各注册桶\n按 mat_args_buf[bin_id * 16] 仅对非空桶执行求值\n→ 输出 gbuf_albedo / gbuf_normal / motion_vectors / surface_buf + SVT 反馈"]
```

- 若屏幕中没有某一类材质，对应分桶的间接派发组数为 0，硬件零着色开销。
- 当启用 `raster_audit` 审计模式时，`MaterialCount` 自动切换至 `material_bin_count_audit` 管线输出逐像素可见性来源分类。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-assets](engine-assets.md)（开放式 `ShadingModel`）、[engine-render-core](engine-render-core.md)、[engine-rhi](engine-rhi.md) |
| 构建依赖 | [engine-shader-build](engine-shader-build.md) |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖（CI 强制） | `engine-rhi-vulkan`、`ash`、任何其他 `render-*` 与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 核对依赖边界（确认零 Vulkan / ash 依赖）
cargo tree --locked -p render-material -e normal --depth 1
# 运行材质/运动向量/光学集成回归
cargo test --release --locked -p citadel-studio optics -- --ignored --test-threads=1
```
