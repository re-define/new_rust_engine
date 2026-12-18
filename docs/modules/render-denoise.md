# render-denoise · 分信号时域累积滤波与 À-trous 漫反射合成

[模块索引](../modules.md) · [包清单](../../crates/render-denoise/Cargo.toml) · [直接光滤波](../lighting/direct-filter.md) · [光照总览](../lighting/README.md)

## 1. 模块作用与定位

`render-denoise` 将不同物理信号（主光阴影、漫反射直接+间接光、镜面反射）的时空滤波拆分为三个独立挂载的轻量计算系统，彼此解耦且零 Vulkan/ash 依赖：
1. **避免混合失真**：阴影的半影边界、漫反射低频间接光与高光反射的镜面视差具有完全不同的重投影失效规律；分信号在各自最优时机滤波可显著减少拖影与漏光。
2. **严格遵守关闭与光线重建语义**：当 `DenoiseMode::Off` 时，时域滤波器直接跳过，而 `RelaxAtrousDenoiser` 仍作为透传合成 Pass 合并 `raw_direct` + `raw_indirect` + `SkySpecular` 输出 `resolved_lighting`；当外部光线重建（`RR`）接管反射降噪时，反射时域滤波自动跳过，防止把二次滤波后的模糊信号喂给神经网络。

---

## 2. 核心架构与文件布局

紧凑 3 文件设计（不足 300 行）：
| 源码文件 | 核心类型与职责 |
| --- | --- |
| [schedule.rs](../../crates/render-denoise/src/schedule.rs) | 导出三个独立装配钩子：`add_shadow_filter`、`add_diffuse_filter`、`add_reflection_filter` |
| [temporal.rs](../../crates/render-denoise/src/temporal.rs) | `Temporal::{Shadow, Reflection}`：维护双帧乒乓历史缓冲（`ShadowHistoryA/B`、`ReflectionHistoryA/B`），结合 `motion_vectors`、`gbuf_normal`、`vis64_buf` 及反射路径重采样/遮挡物修订历史进行时域累积，并更新黑板槽 `FilteredShadow` 或替换 `SpecularSignal { temporal: true, paths: None }` |
| [lib.rs](../../crates/render-denoise/src/lib.rs) | `RelaxAtrousDenoiser`：执行 `DenoiseAtrousPass`（3×3 边缘保持 À-trous 滤波或 `mode = Off` 透传合并），将 `raw_direct`、`raw_indirect` 与可选 `SkySpecular` 合成为 `bb.resolved_lighting` |

---

## 3. 帧内三处穿插执行位置（`RdgQueue::Graphics`）

```mermaid
flowchart LR
  SHD["render-shadow<br/>(bb.shadow_mask)"] --> T1["1. Temporal::Shadow<br/>→ 黑板 FilteredShadow"]
  T1 --> LGT["render-lighting<br/>(Direct + Indirect → raw_direct / raw_indirect)"]
  LGT --> AT["2. RelaxAtrousDenoiser<br/>→ bb.resolved_lighting"]
  AT --> RT["render-effects::Reflections::Trace<br/>(→ 黑板 SpecularSignal)"]
  RT --> T2["3. Temporal::Reflection<br/>(请求 occluder_revisions)<br/>→ 更新 SpecularSignal (temporal=true)"]
  T2 --> RC["render-effects::Reflections::Composite"]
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
# 核对依赖隔离
cargo tree --locked -p render-denoise -e normal --depth 1
# 对比开启/关闭降噪的静帧与闪烁热图
cargo run --release --locked -p citadel-studio -- --scene afterlight --denoise relax --flicker-audit target/denoise_on
cargo run --release --locked -p citadel-studio -- --scene afterlight --denoise off --flicker-audit target/denoise_off
```
