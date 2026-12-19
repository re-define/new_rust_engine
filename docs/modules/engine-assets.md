# engine-assets · 开放资产注册表、材质字节码、SVT 与 NDAG 虚拟几何烘焙

[模块索引](../modules.md) · [包清单](../../crates/engine-assets/Cargo.toml) · [CLOD 与 Nanite 对照](../clod.md) · [几何材质与贴图专题](../geometry-material-texture.md)

## 1. 模块作用与定位

`engine-assets` 是引擎的资产模型、离线/按需烘焙器与线程安全注册中心：
1. **解耦资产存储与实体**：实体仅保存 64-bit `AssetId` / `AssetHandle<T>`，所有不可变资产载荷集中存放于类型擦除的 `AssetRegistry`，通过单调递增修订号与 4096 项变更日志驱动物理、动画与渲染侧增量同步。
2. **开放式材质架构与表面字节码**：提供开放 ID 空间的 `ShadingModel(u16)` / `MaterialSchemaRegistry`（允许下游游戏与插件在不修改引擎源码的前提下注册自定义着色模型与命名参数）、`MaterialKey` 变体解析，以及编译为 ≤16 寄存器的 `MaterialGraph` / `SurfaceProgram` 字节码。
3. **统一现代资产烘焙流水线**：包含 BC5/BC7 + 稀疏虚拟纹理 `.vtex` v5 烘焙器、混合三角形 + 16 射线 SGGX `4×4×4` 微体素簇 DAG（8 路 SAH BVH + `.ndag` v12 64 KiB/128 KiB 分页归档）烘焙器、glTF 2.0 加载器以及 12 骨层次植被风动蒙皮器。

---

## 2. 核心架构与文件布局

| 模块 / 文件 | 核心类型与函数 | 职责说明 |
| --- | --- | --- |
| [registry.rs](../../crates/engine-assets/src/registry.rs) | `Asset`、`AssetRegistry` | 类型擦除 `RwLock<HashMap<TypeId, Box<dyn ErasedStorage>>>`；提供 `insert_named` / `insert_with_id` / `get` / `iter` 与 4096 项 `changes_since(since)` 变更日志（各下游独立维护游标，互不清除） |
| [types.rs](../../crates/engine-assets/src/types.rs) | `ShadingModel(u16)`、`MaterialSchemaRegistry`、`material_schema_registry()`、`MaterialParam`、`MeshAsset`、`MeshFlags`、`GpuVertex`（24 B）、`GpuSkinVertex`（8 B）、`SkeletonAsset`、`MaterialAsset`、`MaterialFlags`、`GpuWorldSurfaceParams`（128 B）、`TextureAsset`、`PhysicsProxyAsset`、`ColliderShape` | 核心资产定义与对齐 Slang 着色器的 `#[repr(C)]` `Pod` 顶点/世界表面参数；`ShadingModel` 保留 `0..16` 为内置模型（`PBR`/`TOON`/`FOLIAGE`/`WATER`/`EMITTER`/`TERRAIN`），`>= 16`（`FIRST_CUSTOM`）经 `MaterialSchemaRegistry` 动态注册，配合 `extra_params` / `extra_textures` 支持自定义着色模式 |
| [material.rs](../../crates/engine-assets/src/material.rs)、[material_graph.rs](../../crates/engine-assets/src/material_graph.rs) & [appearance.rs](../../crates/engine-assets/src/appearance.rs) | `MaterialKey`、`MaterialParameters`、`TextureBinding`、`TextureSet`、`MaterialGraph`、`SurfaceProgram`、`OpticalLayers`、`BakeSurface` | 不可变基础材质的变体参数/贴图覆盖；表达式图常量折叠、死节点消除、≤16 寄存器 GPU/CPU 共享字节码、`base_multiplier` 快速路径识别与独立可见性不透明度子程序切片 |
| [bcn.rs](../../crates/engine-assets/src/bcn.rs) & `bcn/{mip,coverage,archive}.rs` | `CompressedFormat`、`CompressedTexture`、`TextureUsage`、`SvtMipDesc`、`SvtTiledData`、`TileBlock`、`VTEX_VERSION`（5）、`bake_texture`、`load_or_compress_texture` | 线性/法线再归一 Mip 链、镂空 Alpha 覆盖率校准（`bcn/coverage.rs`）、BC5 与 BC7 Mode-6 编码、`136×136`（`128` 内部 + 每侧 `4 px` 边界）SVT 瓦片切分、LZ4+CRC32 `.vtex` v5 归档 |
| [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) & `dag_bvh/{hierarchy,limits,partition,projection,qem,qem/fit,quality,reduction,surface}.rs` | `BakedClusterDag`、`GpuBvhNode`（80 B）、`GpuClusterGroup`（32 B）、`GpuMeshlet`（96 B）、`GpuVoxelBrick`、`GpuVoxelCell`、`bake_mesh_dag_bvh`、`simplify_static_mesh` | LOD0 ≤128v/128t Meshlet 切分、自底向上 QEM 边折叠与 16 射线 4D R-sequence SGGX `4×4×4` 微体素化竞争选择、8 路 SAH BVH 构建与 `bone_mask` 蒙皮剔除边界 |
| [dag_paging.rs](../../crates/engine-assets/src/dag_paging.rs) & `dag_paging/{codec,raster}.rs` | `PagedClusterDag`、`PagedDagMetadata`、`FixupChunk`、`GroupFixup`、`ParentFixup`、`PartFixup`、`NDAG_VERSION`（12）、`ROOT_PAGE_BYTES`（64 KiB）、`STREAMING_PAGE_BYTES`（128 KiB）、`load_or_bake_paged_dag_metadata`、`decode_streaming_page_blob` | 无环粗到细分页打包（常驻 64 KiB 根页 + 按需 128 KiB 流送页）、水密跨页 `FixupChunk` 与 `MESHLET_FLAG_STREAMING_LEAF` 修补、元数据优先打开与按需流送 `.ndag` v12 归档 |
| [foliage.rs](../../crates/engine-assets/src/foliage.rs)、[gltf_loader.rs](../../crates/engine-assets/src/gltf_loader.rs)、[coverage.rs](../../crates/engine-assets/src/coverage.rs)、[sggx.rs](../../crates/engine-assets/src/sggx.rs)、[assembly.rs](../../crates/engine-assets/src/assembly.rs)、[primitives.rs](../../crates/engine-assets/src/primitives.rs) & [cache.rs](../../crates/engine-assets/src/cache.rs) | `FOLIAGE_BONE_COUNT`（12）、`FOLIAGE_WIND_VARIANTS`（32）、`skin_foliage_mesh`、`merge_foliage_wood_canopy`、`evaluate_foliage_wind_palettes_dual`、`load_gltf_scene_with_options`、`bake_coverage_pair`、`Sggx`、`NaniteAssemblyAsset` | 12 骨层次植被风动蒙皮（5 节树干 + 4 下主枝 + 3 上主枝，零 WPO 且支持双帧速度向量）、glTF 2.0 导入、覆盖率代理烘焙、SGGX 椭球拟合、Nanite Assembly 部件与同目录临时文件原子重命名缓存发布 |

---

## 3. 运行时与离线烘焙执行流程

```mermaid
flowchart TD
  SRC["源资产<br/>glTF / PNG / MaterialGraph / Procgen"] --> REG["AssetRegistry<br/>Arc<T> + 4096 项修订日志"]
  SRC --> VT["VTEX v5 烘焙/加载<br/>Mip 链 + Alpha 覆盖校准 → BC5/BC7 → 136×136 SVT 瓦片"]
  SRC --> ND["NDAG v12 烘焙/加载<br/>dag_bvh (Meshlet / QEM vs SGGX 体素 / BVH8) → dag_paging (64K 根页 + 128K 流送页)"]
  VT -- "启动仅读头+根瓦片<br/>运行时 IoPool 按需拉取 TileBlock" --> RC["engine-render-core<br/>VirtualTextureSystem"]
  ND -- "启动仅读元数据+根页<br/>运行时按需 decode_streaming_page_blob + FixupChunk" --> GS["engine-render-core<br/>GeometryStreamingSystem"]
  REG -- "changes_since(rev)" --> DOWN["Physics / UAF / Render 增量同步"]
```

1. **开放式材质注册与字节码编译**：
   - 游戏与插件可通过 `ShadingModel::register_custom("MyShader")` 在 `MaterialSchemaRegistry` 注册大于等于 16 的稳定着色模型 ID，并将自定义标量/向量/贴图放入 `MaterialAsset::extra_params` / `extra_textures`。
   - `MaterialGraph::compile()` 拒绝环路、非法通道、非有限常量与超过 16 条活跃指令的图，产出主程序与仅依赖 UV/覆盖率/参数的不透明度裁剪子程序，供离线烘焙与 `render-material` 共享求值语义。
2. **原子缓存发布（`cache.rs`）**：所有 `.vtex` 与 `.ndag` 缓存先写入同目录 `NamedTempFile` 并计算 CRC32，完成后以单次原子重命名落盘；并发构建或中断失败时既不破坏旧缓存也不暴露半残文件。
3. **无锁增量消费**：`AssetRegistry::changes_since(since)` 在读锁下同时捕获当前 `revision` 与日志尾段；若两次查询间变更数超过 4096，返回 `None` 触发该消费者的全量重建，其他消费者的游标不受影响。

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-core](engine-core.md) |
| 外部依赖 | `anyhow`、`bytemuck`、`crc32fast`、`glam`、`gltf`、`image`、`lz4_flex`、`serde`、`serde_json`、`sha2`、`tempfile` |
| 上层使用者 | [engine-procgen](engine-procgen.md)、[engine-physics](engine-physics.md)、[engine-uaf](engine-uaf.md)、[engine-render-core](engine-render-core.md)、[render-material](render-material.md)、[engine-runtime](engine-runtime.md)、[scene-afterlight](scene-afterlight.md)、[citadel-studio](citadel-studio.md) |

---

## 5. 验证命令

```powershell
cargo test --locked -p engine-assets
```

覆盖 `AssetRegistry` 修订日志、`MaterialSchemaRegistry` 与 `MaterialGraph` 编译折叠、BC5/BC7 与 `.vtex` v5 编解码、`dag_bvh` QEM 与 SGGX 体素化、`.ndag` v12 分页与 `FixupChunk` 校验、12 骨植被风动蒙皮及原子缓存发布。
