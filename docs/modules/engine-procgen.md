# engine-procgen · 纯 Rust 程序化植被、地质岩石、生态散布与 NDAG 烘焙

[模块索引](../modules.md) · [包清单](../../crates/engine-procgen/Cargo.toml) · [引擎全景架构](../architecture.md) · [engine-assets](engine-assets.md)

## 1. 模块作用与定位

`engine-procgen` 是完全运行在 CPU 端的确定性程序化资产与世界散布套件，直接产出标准 `engine-assets` 资产类型（`MeshAsset`、`TextureAsset`、`ColliderShape`、`AssemblyPartPlacement` 与 `.ndag` v12 `PagedDagMetadata`），不依赖 GPU、渲染器或特定场景：
1. **真实 3D 实体植被与 Nanite Assembly 生成**：基于黄金角叶序生成弯曲树干、多级分枝与 3D V 形折叶针叶簇（零透明插片卡片），自动调用 `engine_assets::skin_foliage_mesh` 绑定 12 骨层次风动蒙皮并合成无缝树皮 PBR 贴图；同时支持拆分为 1 树干 + 3 复用枝簇的模块化 `NaniteAssembly`（实现 5×～12× 几何显存压缩）。
2. **高精度地质岩石生成**：以细分二十面体为基底，叠加 3D Voronoi 脆性节理断裂面、倾角沉积岩层与多倍频脊状裂隙噪声，生成网格、紧密包围盒碰撞代理（`ColliderShape::Box`）及 PBR + 16-bit 高度置换贴图。
3. **规则驱动生态位散布（PCG）**：支持可插拔 `PointPattern`（`Scatter` / `Grid`）评估地形高度、法线坡度、岸线距离、自定义排除区与同层竞争排斥半径，输出确定性分块放置列表。
4. **直连 `.ndag` v12 虚拟几何烘焙**：通过 `baker::bake_cluster_lod_and_voxels` 直接委托给 `engine_assets::dag_paging`，统一产出混合三角形 + SGGX 体素分页元数据并支持离线磁盘缓存命中。

> 当前工作区状态：`engine-procgen` 作为独立可复用程序化资产生成套件维护并通过完整单元测试；默认城市演示场景 `scene-afterlight` 使用 Blender 导出的城市资产，暂未在运行时直接依赖 `engine-procgen`。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与入口 | 职责说明 |
| --- | --- | --- |
| [rng.rs](../../crates/engine-procgen/src/rng.rs) | `Rng` | 各生成器共享的确定性 64-bit LCG 伪随机数器，提供独立域盐值 `with_salt`、`next_f32`、`range` 与单位球面方向 `unit_dir` |
| [foliage.rs](../../crates/engine-procgen/src/foliage.rs) | `TreeSpecies`（`AlpineSpruce` / `ScotsPine` / `SubalpineFir` / `NordicBirch`）、`FoliageRecipe`、`GeneratedFoliageAsset`、`GeneratedFoliageAssembly`、`generate_high_precision_tree`、`generate_conifer_assembly`、`generate_bark_pbr_textures` | 生成合并与分体 3D 植被网格（`uv.x` 编码体积冠层 AO，`uv.y` 编码树皮/针叶/积雪材质类，带 `DAG_ELIGIBLE \| ALLOW_VOXEL_FALLBACK \| UV_BAKED_VERTEX_ATTRS` 标志）、12 骨风动权重与程序化树皮 Albedo/Normal/ORM 贴图，或产出 4 部件模块化 `NaniteAssembly` |
| [geology.rs](../../crates/engine-procgen/src/geology.rs) | `RockKind`、`GeologyRecipe`、`GeneratedRockAsset`、`generate_high_precision_rock`、`generate_rock_pbr_textures`、`ridged_fbm3` | 细分二十面体（3～5 级）经 Voronoi 软最小平面裁剪、倾角岩层与脊状噪声置换生成 `DAG_ELIGIBLE` 网格、紧密 `ColliderShape::Box` 代理，以及 4D 环面投影无缝 PBR + 16-bit `displacement_u16` 贴图 |
| [biome.rs](../../crates/engine-procgen/src/biome.rs) | `BiomeLayerRule`、`PcgChunk`、`PcgPlacement`、`PointPattern`、`Scatter`、`Grid`、`evaluate_pcg_chunk` | 针对单个空间区块按规则栈评估高度/法线/岸线/排除回调，按 `competition_radius` 执行同层空间排斥，输出确定性 `(layer_id, position, yaw, scale, variant)` 放置点 |
| [baker.rs](../../crates/engine-procgen/src/baker.rs) | `BakedVirtualGeometry`、`bake_cluster_lod_and_voxels` | 计算内容哈希 `compute_paged_dag_hash` 并调用 `engine_assets::load_or_bake_paged_dag_metadata`，返回规范 `.ndag` v12 `PagedDagMetadata` 及 `cache_hit` 状态 |

---

## 3. 执行流程

```mermaid
flowchart LR
  R["FoliageRecipe / GeologyRecipe<br/>+ 确定性 seed"] --> GEN["CPU 网格、碰撞代理与 PBR 贴图生成<br/>共享 rng::Rng + 12 骨 skin_foliage_mesh"]
  GEN --> BK["baker::bake_cluster_lod_and_voxels<br/>→ engine_assets::load_or_bake_paged_dag_metadata (.ndag v12)"]
  HF["地形高度/法线/岸线/排除回调<br/>+ BiomeLayerRule + PointPattern"] --> PCG["evaluate_pcg_chunk<br/>Scatter / Grid + 同层竞争排斥"]
  PCG --> OUT["Vec<PcgPlacement><br/>供场景装配为 ChunkBlueprint 实体"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md) |
| 外部依赖 | `glam`、`serde` |
| 上层使用者 | 当前无默认演示场景直接引入（可随时由新 `scene-*` 场景包或离线烘焙工具接入） |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-procgen
```

验证 3D 高精植被与 12 骨蒙皮、模块化 `NaniteAssembly` 压缩率（≥5×）、Voronoi 断裂岩石与 16-bit 置换贴图、`.ndag` v12 混合三角+SGGX 体素烘焙往返以及 `Scatter`/`Grid` 生态位散布约束。
