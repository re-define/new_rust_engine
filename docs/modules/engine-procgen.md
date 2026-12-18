# engine-procgen · 纯 Rust 程序化植被、岩石与生态位分布生成

[模块索引](../modules.md) · [包清单](../../crates/engine-procgen/Cargo.toml) · [引擎全景架构](../architecture.md)

## 1. 模块作用与定位

`engine-procgen` 是完全运行在 CPU 端的确定性程序化资产与世界散布套件，直接产出标准 `engine-assets` 资源（`MeshAsset`、`TextureAsset`、`ColliderShape`、`AssemblyPartPlacement` 与 `.ndag` v12 `PagedDagMetadata`），不依赖 GPU 或特定场景：
1. **3D 实体植被与 Nanite Assembly 生成**（无透明插片卡片，真实 3D 枝干/针叶簇 + 12 骨层次风动蒙皮 + 程序化树皮 PBR 贴图）；
2. **高精度地质岩石生成**（3D Voronoi 脆性断裂 + 倾角岩层 + 切线法线/曲率/空腔 AO/16-bit 高度置换贴图）；
3. **规则驱动生态位散布（PCG）**（按海拔、坡度、曲率、岸线距离与树冠排斥半径生成分块放置点）；
4. **直连虚拟几何烘焙**（一键把程序化生成的网格烘焙为混合三角+SGGX 体素 `.ndag` v12 分页元数据）。

> 当前工作区状态：`engine-procgen` 作为独立可复用资产生成套件维护并通过完整单测；当前默认演示场景 `scene-afterlight` 使用 Blender 导出的城市资产，暂未在运行时直接依赖 `engine-procgen`。

---

## 2. 核心架构与文件布局

| 源码文件 | 核心类型与入口 | 职责说明 |
| --- | --- | --- |
| [rng.rs](../../crates/engine-procgen/src/rng.rs) | `Rng` | 各生成器共用的确定性 64-bit LCG 随机数器（支持独立盐值 `with_salt`、`next_f32`、`range`、`unit_dir`） |
| [foliage.rs](../../crates/engine-procgen/src/foliage.rs) | `TreeSpecies`、`FoliageRecipe`、`GeneratedFoliageAsset`、`GeneratedFoliageAssembly`、`generate_high_precision_tree`、`generate_conifer_assembly`、`generate_bark_pbr_textures` | 生成真实 3D 树干、多级分枝与叶簇网格，调用 `engine_assets::skin_foliage_mesh` 绑定 12 骨风动权重，或拆分为共享部件 + 实例变换的 `NaniteAssembly` |
| [geology.rs](../../crates/engine-procgen/src/geology.rs) | `RockKind`、`GeologyRecipe`、`GeneratedRockAsset`、`generate_high_precision_rock`、`generate_rock_pbr_textures`、`ridged_fbm3` | 在细分球/柱基底上叠加 Voronoi 节理断裂与分层噪声，生成网格、凸包碰撞代理及 PBR + 16-bit 置换贴图 |
| [biome.rs](../../crates/engine-procgen/src/biome.rs) | `BiomeLayerRule`、`PcgChunk`、`PcgPlacement`、`PointPattern`（`Scatter` / `Grid`）、`evaluate_pcg_chunk` | 按网格或随机分布评估地形高度场回调，过滤坡度/海拔/海岸线并按半径执行空间排斥 |
| [baker.rs](../../crates/engine-procgen/src/baker.rs) | `BakedVirtualGeometry`、`bake_cluster_lod_and_voxels` | 衔接 `engine_assets::{bake_mesh_dag_bvh, pack_dag_into_pages}` 输出内存分页虚拟几何元数据 |

---

## 3. 执行流程

```mermaid
flowchart LR
  R["FoliageRecipe / GeologyRecipe<br/>+ 确定性种子"] --> GEN["CPU 网格与 PBR 贴图生成<br/>共享 rng::Rng + 12 骨风动蒙皮"]
  GEN --> BK["baker::bake_cluster_lod_and_voxels<br/>→ .ndag v12 PagedDagMetadata"]
  HF["地形高度/法线回调 + BiomeLayerRule"] --> PCG["evaluate_pcg_chunk<br/>Scatter / Grid + 排斥过滤"]
  PCG --> OUT["Vec<PcgPlacement><br/>供场景装配为 ChunkBlueprint 实体"]
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md) |
| 外部依赖 | `glam`、`serde` |
| 上层使用者 | 当前无默认场景直接引入（可随时由新 `scene-*` 或离线工具接入） |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-procgen
```
验证植被树/装配体生成、岩石断裂与 PBR/置换贴图、PCG 生态位分布规则及虚拟几何直连烘焙。
