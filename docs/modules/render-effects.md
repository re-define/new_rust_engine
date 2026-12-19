# render-effects · 体积雾、混合光追反射/透射、大气合成与程序化粒子

[模块索引](../modules.md) · [包清单](../../crates/render-effects/Cargo.toml) · [engine-rhi](engine-rhi.md) · [反射专题](../lighting/reflection.md) · [光照总览](../lighting/README.md)

## 1. 模块作用与定位

`render-effects` 负责把漫反射已解析的场景推进到最终 HDR 场景颜色（`bb.hdr_color`），在默认管线中穿插于 `render-denoise` 与 `render-post::ReconstructionGuides` 前后，独立拥有 14 个 Slang 计算着色器与懒编译管线，完全不依赖 `engine-rhi-vulkan` 或 `ash`：
1. **160×90×64 视锥体素体积雾（`Atmosphere::FogInject` / `FogIntegrate`）**：按相机视锥灯光网格、黑板 `SkyState` 与硬件光追 TLAS（或非光追路径下的黑板 `VsmResources`）注入局部与太阳散射，再沿深度切片前向积分。
2. **混合反射与透射（`Reflections` & `Transmission`）**：支持屏幕空间追踪、硬件光追混合追踪以及可选时空路径重采样（`SpecularPathA/B`），消费 `LightingCacheFrame` / `DirectionalCache` / `SkySpecular`；透明折射仅在场景存在透射材质时启用。
3. **大气天空/云/雾 HDR 合成（`Atmosphere::Composite`）**：将 `resolved_lighting`、天空视图、空中透视、积分体积雾与云场统一合成到 `bb.hdr_color`（此后不再读取的 G-Buffer 瞬态靶由 RDG 动态 1D 寿命区间装箱器自动与后续瞬态靶安全别名复用）。
4. **GPU 程序化散点与粒子（`WorldScatter` & `ParticleStage`）**：按 `grid` / `scatter` 模式生成 13³（2197）空间点位，并渲染萤火虫（`Fireflies`）或飘雪（`Snow`）能量缓冲叠加到 `bb.hdr_color`。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [build.rs](../../crates/render-effects/build.rs) | 通过 `engine-shader-build` 独立编译 14 个计算着色器（10 个通用计算：`pcg_points`、`particle_{splat,resolve}`、`vol_fog_{inject,integrate}`、`reflections`、`restir_reflections`、`transmission`、`reflections_composite`、`sky_effects`；4 个光追查询：`fog_rt`、`reflections_rt`、`restir_reflections_rt`、`transmission_rt`） |
| [pipelines.rs](../../crates/render-effects/src/pipelines.rs) | `EffectsPipelines`：通过 `PipelineRegistry::compile_compute_batch` 懒编译 10–14 条计算管线（4 条 RT 管线按 `device.supports_ray_queries()` 条件编译），缓存于 `FeatureStorage` |
| [schedule.rs](../../crates/render-effects/src/schedule.rs) | 导出 5 个分阶段装配入口：`add_fog_systems`、`add_reflection_trace`、`add_surface_composition`、`add_atmosphere`、`add_particle_systems` |
| [lib.rs](../../crates/render-effects/src/lib.rs) | `Atmosphere`（`FogInject` 80B `VolFogPush`，请求 `camera_light_grid()`，TLAS 可用时选 `fog_rt` 否则回退 `vol_fog_inject` 并读黑板 `VsmResources`；`FogIntegrate`；`Composite` 56B `EffectsPush` 输出 `bb.hdr_color`） |
| [reflections.rs](../../crates/render-effects/src/reflections.rs) | `Reflections`（128B Push：`Trace` 按 `ReflectionCache::Request` 申请 `lighting_cache`、按需维护 `SpecularPathA/B` 并发布 `SpecularSignal`；`Composite` 将 `SpecularSignal` 与 `SkySpecular` 混合进 `bb.reflections` 后与 `bb.resolved_lighting` 交换靶位） |
| [transmission.rs](../../crates/render-effects/src/transmission.rs) | `Transmission`（72B Push：`is_enabled` 检查 `env.gpu_scene.has_transmission()`；支持屏幕空间 `transmission` 或混合光追 `transmission_rt` 折射并再次交换 `resolved_lighting ↔ reflections`） |
| [particles.rs](../../crates/render-effects/src/particles.rs) | `WorldScatter`（输出黑板 `PcgPoints`）与 `ParticleStage`（`Clear` → `Splat` → `Composite`，经 `ParticleEnergy` 叠加至 `bb.hdr_color`，带编译期 48B Push 断言） |

---

## 3. 帧内穿插执行顺序（全部位于 `RdgQueue::Graphics`）

```mermaid
flowchart TD
  F1["1. FogInject → FogIntegrate\n(vol_fog_raw → vol_fog_integrated)"] --> R1["2. Reflections::Trace\n(→ 黑板 SpecularSignal)"]
  R1 --> RF["(render-denoise::Temporal::Reflection 可选滤波)"]
  RF --> C1["3. Reflections::Composite (swap resolved ↔ reflections)\n→ Transmission (存在透射材质时启用并再 swap)"]
  C1 --> GD["(render-post::ReconstructionGuides\n读取 GBuffer / Depth / MV 提取重建引导图)"]
  GD --> ATM["4. Atmosphere::Composite\nresolved_lighting + sky_view + sky_aerial + vol_fog + clouds → bb.hdr_color"]
  ATM --> PT["5. WorldScatter → ParticleClear → ParticleSplat → ParticleComposite\n累加粒子能量至 bb.hdr_color → 交由 render-post"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi](engine-rhi.md) |
| 构建依赖 | [engine-shader-build](engine-shader-build.md) |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖（CI 强制） | `engine-rhi-vulkan`、`ash`、任何其他 `render-*` 与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 核对依赖隔离（确认零 Vulkan / ash 依赖）
cargo tree --locked -p render-effects -e normal --depth 1
# 测试粒子、PCG 散布与反射重采样开关
cargo run --release --locked -p citadel-studio -- --scene afterlight --pcg grid --particles snow --reflection-resampling on --benchmark 120
```
