# engine-procgen · 纯 Rust 程序化植被、地质岩石、O(1) 生态散布、HiGen 运行时调度与 NDAG 烘焙

[模块索引](../modules.md) · [包清单](../../crates/engine-procgen/Cargo.toml) · [引擎全景架构](../architecture.md) · [engine-assets](engine-assets.md)

## 1. 模块作用与定位

`engine-procgen` 是完全运行在 CPU 端的确定性程序化资产与世界散布套件，直接产出标准 `engine-assets` 资产类型（`MeshAsset`、`TextureAsset`、`ColliderShape`、`AssemblyPartPlacement` 与 `.ndag` v12 `PagedDagMetadata`）以及面向零实体 `FastGeoPage` 的分块散布批次，不依赖 GPU、渲染器或特定场景：
1. **真实 3D 实体植被与 Nanite Assembly 生成**：基于黄金角叶序生成弯曲树干、多级分枝与 3D V 形折叶针叶簇（零透明插片卡片），自动调用 `engine_assets::skin_foliage_mesh` 绑定 12 骨层次风动蒙皮并合成无缝树皮 PBR 贴图；同时支持拆分为 1 树干 + 3 复用枝簇的模块化 `NaniteAssembly`（实现 5×～12× 几何显存压缩）。
2. **高精度地质岩石生成**：以细分二十面体为基底，叠加 3D Voronoi 脆性节理断裂面、倾角沉积岩层与多倍频脊状裂隙噪声，生成网格、紧密包围盒碰撞代理（`ColliderShape::Box`）及 PBR + 16-bit 高度置换贴图。
3. **O(1) 哈希跨层生态位散布（`biome.rs`）**：用二维均匀空间哈希网格彻底替代旧版 $O(N^2)$ 线性扫描，支持同层与跨层（乔木 → 灌木 → 碎石）泊松排斥以及连续 `Steepness` 坡度平滑密度衰减（`BiomeEvaluationOptions`）。
4. **多尺度运行时程序化调度器（`higen.rs`）**：对标 UE 5.10 PCG `HiGen` / `RuntimeGen`，支持多级分辨率网格（如 128 m 乔木 / 64 m 岩灌 / 32 m 地被）、距离 + 视线方向加权排序、每帧单元/毫秒预算上限、迟滞清理半径，并直接输出带确定性 `page_tag`（`0x2000_0000..0x3fff_ffff`）的 `HiGenBatch` 供零实体 `FastGeoPage` 挂载。
5. **直连 `.ndag` v12 虚拟几何烘焙**：通过 `baker::bake_cluster_lod_and_voxels` 直接委托给 `engine_assets::dag_paging`，统一产出混合三角形 + SGGX 体素分页元数据并支持离线磁盘缓存命中。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与入口 | 职责说明 |
| --- | --- | --- |
| [rng.rs](../../crates/engine-procgen/src/rng.rs) | `Rng` | 各生成器共享的确定性 64-bit LCG 伪随机数器，提供独立域盐值 `with_salt`、`next_f32`、`range` 与单位球面方向 `unit_dir` |
| [foliage.rs](../../crates/engine-procgen/src/foliage.rs) | `TreeSpecies`、`FoliageRecipe`、`GeneratedFoliageAsset`、`GeneratedFoliageAssembly`、`generate_high_precision_tree`、`generate_conifer_assembly`、`generate_bark_pbr_textures` | 生成合并与分体 3D 植被网格、12 骨风动权重与程序化树皮 Albedo/Normal/ORM 贴图，或产出 4 部件模块化 `NaniteAssembly` |
| [geology.rs](../../crates/engine-procgen/src/geology.rs) | `RockKind`、`GeologyRecipe`、`GeneratedRockAsset`、`generate_high_precision_rock`、`generate_rock_pbr_textures`、`ridged_fbm3` | 细分二十面体经 Voronoi 软最小平面裁剪、倾角岩层与脊状噪声置换生成 `DAG_ELIGIBLE` 网格、紧密 `ColliderShape::Box` 代理，以及 PBR + 16-bit `displacement_u16` 贴图 |
| [biome.rs](../../crates/engine-procgen/src/biome.rs) | `BiomeLayerRule`、`BiomeEvaluationOptions`、`PcgChunk`、`PcgPlacement`（含连续 `density`）、`PointPattern`、`Scatter`、`Grid`、`evaluate_pcg_chunk`、`evaluate_pcg_chunk_ex` | O(1) 空间哈希网格同层/跨层泊松排斥 + 平滑 `steepness_falloff` 连续坡度密度场，输出确定性放置点 |
| [higen.rs](../../crates/engine-procgen/src/higen.rs) | `HiGenConfig`、`HiGenTier`、`HiGenCellKey`、`HiGenBatch`、`HiGenDelta`、`HiGenScheduler`、`HiGenStats` | 多尺度运行时 PCG 调度器：距离 + 视线方向权重优先、帧预算限流、清理迟滞半径，产出带确定性 `FastGeoPage` `page_tag` 的生成/清理增量 |
| [baker.rs](../../crates/engine-procgen/src/baker.rs) | `BakedVirtualGeometry`、`bake_cluster_lod_and_voxels` | 计算内容哈希并调用 `engine_assets::load_or_bake_paged_dag_metadata`，返回 `.ndag` v12 `PagedDagMetadata` 及 `cache_hit` 状态 |

---

## 3. 执行流程

```mermaid
flowchart LR
  R["FoliageRecipe / GeologyRecipe<br/>+ 确定性 seed"] --> GEN["CPU 网格、碰撞代理与 PBR 贴图生成<br/>共享 rng::Rng + 12 骨 skin_foliage_mesh"]
  GEN --> BK["baker::bake_cluster_lod_and_voxels<br/>→ engine_assets::load_or_bake_paged_dag_metadata (.ndag v12)"]
  CAM["相机位置 + 前向方向<br/>+ HiGenConfig 多尺度层"] --> HG["HiGenScheduler::tick<br/>迟滞清理 + 距离/方向优先级 + 帧预算"]
  HG --> PCG["evaluate_pcg_chunk_ex<br/>O(1) 空间哈希跨层排斥 + 连续 Steepness 密度"]
  PCG --> OUT["HiGenDelta::Generated(HiGenBatch)<br/>带确定性 page_tag 直挂 FastGeoPage"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md) |
| 外部依赖 | `glam`、`serde` |
| 上层使用者 | 独立程序化生成与 `HiGen` 套件，可由任意 `scene-*` 场景包或运行时直接接入 `FastGeoPage` |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-procgen
```

验证 3D 高精植被与 12 骨蒙皮、模块化 `NaniteAssembly` 压缩率（≥5×）、Voronoi 断裂岩石与 16-bit 置换贴图、`.ndag` v12 混合三角+SGGX 体素烘焙往返、O(1) 哈希跨层排斥与连续坡度密度场，以及 `HiGenScheduler` 前向优先、预算限流与清理迟滞。
