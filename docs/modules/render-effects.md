# render-effects · 体积雾、混合光追反射/透射、大气合成与程序化粒子

[模块索引](../modules.md) · [包清单](../../crates/render-effects/Cargo.toml) · [反射专题](../lighting/reflection.md) · [光照总览](../lighting/README.md)

## 1. 模块作用与定位

`render-effects` 负责把漫反射已解析的场景推进到最终 HDR 场景颜色（`bb.hdr_color`），在默认管线中穿插于 `render-denoise` 与 `render-post::ReconstructionGuides` 前后，完全不依赖 `engine-rhi-vulkan` 或 `ash`：
1. **160×90×64 视锥体素体积雾（`Atmosphere::FogInject` / `FogIntegrate`）**：按相机视锥灯光网格与硬件光追或 VSM 主光阴影注入局部与太阳散射，再沿深度切片前向积分。
2. **混合反射与透射（`Reflections` & `Transmission`）**：支持屏幕空间追踪、硬件光追混合追踪以及可选时空路径重采样（`SpecularPathA/B`），消费 `LightingCacheFrame` / `DirectionalCache` / `SkySpecular`；透明折射仅在场景存在透射材质时启用。
3. **大气天空/云/雾 HDR 合成（`Atmosphere::Composite`）**：将 `resolved_lighting`、天空视图、空中透视、积分体积雾与云场统一合成到 `bb.hdr_color`（此时 `GBuffer` 显存堆可安全别名让位给 HDR 靶）。
4. **GPU 程序化散点与粒子（`WorldScatter` & `ParticleStage`）**：按 `grid` / `scatter` 模式生成 13³ 空间点位，并渲染萤火虫（`Fireflies`）或飘雪（`Snow`）能量缓冲叠加到 `bb.hdr_color`。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [schedule.rs](../../crates/render-effects/src/schedule.rs) | 导出 5 个分阶段装配入口：`add_fog_systems`、`add_reflection_trace`、`add_surface_composition`、`add_atmosphere`、`add_particle_systems` |
| [lib.rs](../../crates/render-effects/src/lib.rs) | `Atmosphere`（`FogInject` 请求 `camera_light_grid()`、TLAS 可用时选 `fog_rt` 否则回退 `vol_fog_inject`；`FogIntegrate`；`Composite` 输出 `bb.hdr_color`） |
| [reflections.rs](../../crates/render-effects/src/reflections.rs) | `Reflections`（`Trace` 按 `ReflectionCache::Request` 申请 `lighting_cache` 并发布 `SpecularSignal`；`Composite` 将 `SpecularSignal` 与 `SkySpecular` 混合进 `bb.reflections` 后与 `bb.resolved_lighting` 交换靶位） |
| [transmission.rs](../../crates/render-effects/src/transmission.rs) | `Transmission`（`is_enabled` 严格检查 `env.gpu_scene.has_transmission()`；支持屏幕空间或混合光追折射并再次交换 `resolved_lighting ↔ reflections`） |
| [particles.rs](../../crates/render-effects/src/particles.rs) | `WorldScatter`（输出黑板 `PcgPoints`）与 `ParticleStage`（`Clear` → `Splat` → `Composite`，经 `ParticleEnergy` 叠加至 `bb.hdr_color`，带编译期 48B Push 断言） |

---

## 3. 帧内穿插执行顺序（全部位于 `RdgQueue::Graphics`）

```mermaid
flowchart TD
  F1["1. FogInject → FogIntegrate<br/>(vol_fog_raw → vol_fog_integrated)"] --> R1["2. Reflections::Trace<br/>(→ 黑板 SpecularSignal)"]
  R1 --> RF["(render-denoise::Temporal::Reflection 可选滤波)"]
  RF --> C1["3. Reflections::Composite (swap resolved ↔ reflections)<br/>→ Transmission (存在透射材质时启用并再 swap)"]
  C1 --> GD["(render-post::ReconstructionGuides<br/>趁 GBuffer 尚未被 HDR 堆别名覆盖前提取引导图)"]
  GD --> ATM["4. Atmosphere::Composite<br/>resolved_lighting + sky_view + sky_aerial + vol_fog + clouds → bb.hdr_color"]
  ATM --> PT["5. WorldScatter → ParticleClear → ParticleSplat → ParticleComposite<br/>累加粒子能量至 bb.hdr_color → 交由 render-post"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖（CI 强制） | `engine-rhi-vulkan`、`ash`、任何其他 `render-*` 与 `scene-*` |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证与排查命令

```powershell
# 测试粒子、PCG 散布与反射重采样开关
cargo run --release --locked -p citadel-studio -- --scene afterlight --pcg grid --particles snow --reflection-resampling on --benchmark 120
```
