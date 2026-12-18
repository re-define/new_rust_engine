# render-lighting · 天空/GTAO、灯光网格、MegaLights、世界缓存与 GI12/辐照度场

[模块索引](../modules.md) · [包清单](../../crates/render-lighting/Cargo.toml) · [光照总览](../lighting/README.md) · [MegaLights 直接光](../lighting/direct.md) · [屏幕探针 GI](../lighting/gather.md) · [世界表面缓存](../lighting/world-cache.md)

## 1. 模块作用与定位

`render-lighting` 承担场景绝大部分物理光照计算，以**零 Vulkan/ash 依赖**纯粹面向 `engine-render-core` 编写，向默认渲染管线提供三组可按配置与硬件能力独立组合的系统：
1. **环境与灯光索引（`add_environment_systems`）**：生成大气天空/云/IBL LUT、半分辨率 HZB GTAO、相机视锥灯光网格（`LightGrid`）、世界空间二次灯光网格（`WorldLightGrid`）与离屏遮挡物历史失效体素（`WorldOccluders`）。
2. **局部与主光直接照明（`add_direct_systems`）**：支持基于屏幕块可见性历史引导的 **MegaLights** 随机选灯（硬件光追/屏幕空间可见性）与传统 **Clustered** 直接光回退，并附带解调直接光时空滤波（`DirectFilter`）。
3. **世界表面缓存与多反弹间接光（`add_indirect_systems`）**：运行 7 阶段持久世界表面哈希缓存（`LightingCache`），向上支撑 **GI12 屏幕空间定向探针汇聚 + 世界定向辐射度缓存（`RadianceCache`）**，或硬件光追 **世界辐照度场（`IrradianceCache` + `IrradianceField`）**。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与职责 |
| --- | --- |
| [schedule.rs](../../crates/render-lighting/src/schedule.rs) | `add_environment_systems`、`add_direct_systems`、`add_indirect_systems`：声明全部逻辑资源读写、异步计算队列与自定义黑板槽衔接 |
| [lib.rs](../../crates/render-lighting/src/lib.rs) | `SkyLut`（7 阶段：`Clouds`/`Transmittance`/`MultiScatter`/`View`/`Aerial`/`Irradiance`→`sky_sh_buf`/`Prefilter`）与 `Gtao`（`Sample`+`Bilateral`） |
| [light_grid.rs](../../crates/render-lighting/src/light_grid.rs) & [world_grid.rs](../../crates/render-lighting/src/world_grid.rs) | `LightGrid`（活跃灯光 >128 自动启用两级父子簇剔除，运行于 `AsyncCompute`）、`WorldLightGrid`（供次级射线与缓存查询）、`WorldOccluders`（X/Y/Z 轴体素扫描使离屏移入遮挡物的历史失效） |
| [direct.rs](../../crates/render-lighting/src/direct.rs) & [direct/filter.rs](../../crates/render-lighting/src/direct/filter.rs) | `DirectLighting`（`Generate` → 间接 `Visibility` → `Shade`，产出 `raw_direct`、`raw_indirect`、`SkySpecular`、可选 `DiffuseExitance`/`StochasticDirect`）、`FilterLightVisibility`（发布下一帧屏幕块选灯可见性哈希）与 `DirectFilter`（`Temporal` + `Spatial` 解调直接光滤波） |
| [cache.rs](../../crates/render-lighting/src/cache.rs) | `LightingCache`（7 阶段持久世界表面缓存：`Prepare` → `Retire` → `Defrag` → `Trace` → `Direct` → `Propagate` → `Publish` → 黑板 `LightingCacheFrame`） |
| [gi.rs](../../crates/render-lighting/src/gi.rs) | `Gi12`（14 阶段定向屏幕探针：`Prepare`/`Place`/`Mark`/`Spawn`/`ProjectBrdf`/`Schedule`/`Trace`/`Bounce`/`Scatter`/`Filter1..3`/`Integrate`/`Resolve`）与 `ScreenBrdf` |
| [radiance.rs](../../crates/render-lighting/src/radiance.rs) & [irradiance.rs](../../crates/render-lighting/src/irradiance.rs) | 常量泛型 `ProbeUpdate<const IRRADIANCE: bool>` 同时驱动 10 阶段 `RadianceCache`（`false`）与 `IrradianceCache`（`true`）；`IrradianceField`（4 阶段：`Integrate`/`Occlusion`/`Interpolate` 2×2/`Resolve` 全分辨率） |
| [dispatch.rs](../../crates/render-lighting/src/dispatch.rs) | `dispatch_groups` / `dispatch_64`：超过 `DISPATCH_ROW_GROUPS` 上限时自动将 1D 派发安全溢出到 2D 网格 |

---

## 3. 帧内执行拓扑

```mermaid
flowchart TD
  subgraph ENV["1. Environment (AsyncCompute + Graphics)"]
    E1["SkyLut (7 阶段) + Gtao (2 阶段) + LightGrid [AsyncCompute]"]
    E2["WorldLightGrid + WorldOccluders [Graphics]"]
  end
  ENV --> SHDF["(render-denoise::Temporal::Shadow → FilteredShadow)"]
  SHDF --> DIR["2. Direct (Graphics)<br/>MegaLightsGenerate → MegaLightsVisibility → DirectLighting::Shade<br/>→ FilterLightVisibility → DirectFilter (Temporal + Spatial)"]
  DIR --> WC["3. Indirect: LightingCache (7 阶段 → LightingCacheFrame)"]
  WC --> BRANCH{"IndirectMode"}
  BRANCH -->|Gi12| G1["Gi12 (14 阶段屏幕探针) + RadianceCache (10 阶段 → DirectionalCache)"]
  BRANCH -->|Irradiance| G2["IrradianceCache (10 阶段) + IrradianceField (4 阶段)"]
  G1 & G2 --> OUT["更新 raw_indirect + 可选 DiffuseSignal (供 RR 引导)<br/>交由 render-denoise::RelaxAtrousDenoiser 合成"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 外部依赖 | `anyhow`、`bytemuck` |
| 禁止依赖（CI 强制） | `engine-rhi-vulkan`、`ash`、任何其他 `render-*` 与 `scene-*`（仅 `dev-dependencies` 含 `engine-rhi-vulkan` 用于 `light_grid` GPU 单测） |
| 装配入口 | [engine-runtime/src/render_systems.rs](../../crates/engine-runtime/src/render_systems.rs) |

---

## 5. 验证命令

```powershell
# CPU 派发溢出单元测试
cargo test --locked -p render-lighting
# 对比 MegaLights + GI12 与 Clustered + IBL / Irradiance 模式
cargo run --release --locked -p citadel-studio -- --scene afterlight --direct mega --gi gi12 --benchmark 120
cargo run --release --locked -p citadel-studio -- --scene afterlight --gi irradiance --benchmark 120
```
