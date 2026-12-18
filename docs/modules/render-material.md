# render-material · 基于 VisBuffer 的 7 类材质分桶延迟着色与 SVT 反馈

[模块索引](../modules.md) · [包清单](../../crates/render-material/Cargo.toml) · [几何材质与贴图专题](../geometry-material-texture.md) · [表面解析](../lighting/surface.md)

## 1. 模块作用与定位

`render-material` 紧接在 `render-geometry`（`HiZFinal`）之后运行，完成从 64-bit `vis64_buf` 到屏幕表面属性缓冲（G-Buffer、紧凑表面记录与精准运动向量）的**完全计算驱动延迟解析**，且在全工作区渲染功能包中保持**最纯净的 RHI 隔离**（零 `ash` / `engine-rhi-vulkan` 依赖）：
1. **按着色模型分桶（Material Binning）**：将全屏像素按 7 类材质模型分类、前缀和分配、坐标紧缩并生成间接派发参数，消除不同材质分支在同一 GPU Wavefront 中的严重发散。
2. **统一像素表面重建与解析导数**：直接从 `vis64_buf` 回查传统三角形、Paged Cluster DAG 网格簇或微体素砖块，结合 `reconstruction.gradient_scale()` 计算纹理 Mip 梯度并执行 `MaterialGraph` 字节码，输出 `gbuf_albedo`、`gbuf_normal`、`surface_buf` 与前后两帧精确 `motion_vectors`。
3. **稀疏虚拟纹理反馈**：所有 7 个分桶着色 Pass 经 `ComputeAtomicOverlap` 并发向 `svt_feedback_buf` 写入缺失纹理瓦片需求，驱动 `VirtualTextureSystem` 异步流送。

---

## 2. 核心架构与文件布局

单文件高内聚实现 [crates/render-material/src/lib.rs](../../crates/render-material/src/lib.rs)：
- **4 组带大小断言的 Push 常量**：`MaterialBinPush`(40B)、`MaterialBinScatterPush`(24B)、`MaterialReservePush`(16B)、`MaterialResolvePush`(40B)。
- **`MaterialStage`**：`Clear`、`Count`、`Reserve`、`Scatter`、`Shade(MaterialBin)`。
- **`MaterialBin`（7 类着色桶，与 `engine_assets::ShadingModel` 判别值严格对齐）**：`Pbr`、`Toon`、`Foliage`、`Water`、`Emitter`、`Terrain`、`PbrExtended`。
- **`VisibilityInputs` 黑板缓存**：在 `MaterialCount` 阶段一次性将 12 个共享可见性/实例/簇缓冲的 `RdgBufferId` 缓存在 `RenderBlackboard` 中，供全部 7 个 `Shade` Pass 零重复注册复用。

---

## 3. 帧内执行顺序（全部位于 `RdgQueue::Graphics`）

```mermaid
flowchart LR
  C["1. MaterialClear<br/>fill_buffer(0) 清空 mat_bin_meta_buf 与 svt_feedback_buf"] --> CNT["2. MaterialCount (after HiZFinal)<br/>解码 vis64_buf → 4-bit/px shading_mask_buf + 统计 7 桶像素数<br/>同时为空背景像素写入天空默认 GBuffer 与相机运动向量"]
  CNT --> RSV["3. MaterialReserve ([1,1,1])<br/>计算各桶前缀和偏移 → 写入 mat_args_buf 间接派发参数与统计"]
  RSV --> SCT["4. MaterialScatter<br/>读 shading_mask_buf 将像素坐标紧缩写入 mat_pixel_list_buf"]
  SCT --> SHD["5. 7 路间接 MaterialShadeBin_*<br/>按 mat_args_buf[model×16] 仅对非空桶执行材质求值<br/>→ 输出 gbuf_albedo / gbuf_normal / motion_vectors / surface_buf + SVT 反馈"]
```

- 若屏幕中没有某一类材质（例如无水体或无地形），对应的间接派发组数为 0，硬件零着色开销。
- 当启用 `raster_audit` 审计模式时，`MaterialCount` 自动切换至 `material_bin_count_audit` 管线以输出逐像素可见性来源分类。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)（`ShadingModel`）、[engine-render-core](engine-render-core.md) |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖（CI 强制） | `engine-rhi-vulkan`、`ash`、任何其他 `render-*` 与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 核对依赖边界（确认零 Vulkan/ash 依赖）
cargo tree --locked -p render-material -e normal --depth 1
# 运行材质/运动向量/光学集成回归
cargo test --release --locked -p citadel-studio optics -- --ignored --test-threads=1
```
