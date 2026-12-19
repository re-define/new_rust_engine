# render-post · 图像重建引导、TAA/外部超分派发、自动曝光、泛光与色调映射

[模块索引](../modules.md) · [包清单](../../crates/render-post/Cargo.toml) · [engine-rhi](engine-rhi.md) · [DLSS 与光线重建](../lighting/reconstruction.md) · [render-ngx 提供者](render-ngx.md)

## 1. 模块作用与定位

`render-post` 位于每帧渲染流水线的末端，将内部着色分辨率的线性 HDR 画面（`bb.hdr_color`）重建并映射为目标显示分辨率的 LDR 成品图像（`bb.ldr_output`），独立拥有自身 8 个 Slang 计算着色器与懒编译管线，同时完全不依赖 `render-ngx`、`engine-rhi-vulkan` 或 `ash`：
1. **外部重建引导图提取（`ReconstructionGuides`）**：在 `Atmosphere::Composite` 之前（`gbuf_albedo` 生命周期尚未结束并被 RDG 动态瞬态池别名复用前），从 `vis64_buf`、`motion_vectors`、G-Buffer 以及可选未滤波 `DiffuseSignal`/`SpecularSignal` 提取外部 SDK 所需的深度、运动矢量与光线重建引导图。
2. **统一时域重建与超分入口（`PostStage::Reconstruct`）**：根据 `RenderConfig` 无缝切换原生计算 `TaaResolvePass`、空间回退 `SpatialResolve`，或通过 `engine_render_core::reconstruction` 派发外部 `ReconstructionProvider`（如 NVIDIA DLAA/DLSS/RR）并保留同帧原生计算热回退。
3. **懒分配自动曝光、多级泛光与电影色调映射**：在开启自动曝光时通过 `ExposureState::get` 懒取持久直方图/曝光缓冲并标记为外部输出（供下一帧世界缓存复用），执行 6 级逐 Mip RDG 追踪的 Dual-Kawase 泛光金字塔，最后运行 CAS 锐化 + 泛光叠加 + ACES 色调映射。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与函数 | 设计职责 |
| --- | --- | --- |
| [build.rs](../../crates/render-post/build.rs) | 8 个 `ShaderTarget` | 通过 `engine-shader-build` 独立编译 `reconstruction_guides`、`auto_exposure_{hist,adapt}`、`bloom_{prefilter,down,up}`、`post_taa_aces`（`post_taa.comp.spv`）与 `post_tonemap` |
| [pipelines.rs](../../crates/render-post/src/pipelines.rs) | `PostPipelines` | 通过 `PipelineRegistry::compile_compute_batch` 并行懒编译全部 8 条计算管线并缓存于 `FeatureStorage` |
| [reconstruct.rs](../../crates/render-post/src/reconstruct.rs) | `ReconstructionGuides`（80B `GuidePush`）、`resolve()` | 在光线重建模式下主动请求 `diffuse_hit_guide()` 并断言拒绝已时域滤波的反射信号（`ensure!(!signal.temporal)`），输出 `GuideDepth`、`GuideVelocity` 及最多 6 张 RR 引导图；`resolve()` 组装 `ReconstructionFrame` 派发外部提供者并配置同帧原生热回退 |
| [lib.rs](../../crates/render-post/src/lib.rs) | `PostStage`（`Reconstruct`、`Histogram`、`Adapt`、`BloomDown(lvl)`、`BloomUp(lvl)`、`Tonemap`）、`add_reconstruction_guides`、`add_post_systems`、3 组 Push 常量（`ExposurePush` 32B、`BloomPush` 28B、`PostPush` 56B） | 实现原生 TAA、双 Pass 自动曝光（直方图统计 + 指数适应，经 `ExposureState` 持久复用）、6 级 Dual-Kawase 降采样/上采样泛光（精确到单 Mip 子资源屏障）及 `CasBloomAcesTonemapPass` |

---

## 3. 帧内执行流程（`RdgQueue::Graphics`）

```mermaid
flowchart LR
  G["(Atmosphere 之前)\nReconstructionGuides\n提取 Depth/Velocity + 可选 RR 6 引导图"] -. "供外部重建消费" .-> REC
  HDR["bb.hdr_color (已含大气与粒子)"] --> REC["1. ImageReconstruction\n原生 TAA / SpatialResolve / 外部提供者 (ExternalWrite → taa_history_next)"]
  REC --> EXP["2. ExposureHistogram → ExposureAdapt\n(ExposureState 标记外部持久缓冲供下帧光照读取)"]
  REC --> BLM["3. BloomDown (Mip 0..5) → BloomUp (Mip 4..0)\n6 级 Dual-Kawase 逐 Mip 子资源追踪"]
  EXP & BLM & REC --> TM["4. Tonemap (CasBloomAcesTonemapPass)\n→ bb.ldr_output (供 Swapchain Blit 或离屏 Readback)"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi](engine-rhi.md) |
| 构建依赖 | [engine-shader-build](engine-shader-build.md) |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖（CI 强制） | `render-ngx`、`engine-rhi-vulkan`、`ash`、任何其他 `render-*` 与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 核对零 RHI-Vulkan / ash / NGX 依赖
cargo tree --locked -p render-post -e normal --depth 1
# 测试原生 TAA 与关闭 TAA 的静帧与时域稳定性
cargo run --release --locked -p citadel-studio -- --scene afterlight --aa taa --shots target/taa
cargo run --release --locked -p citadel-studio -- --scene afterlight --aa off --shots target/no_aa
```
