# engine-assets · 开放资产注册表、材质字节码、SVT 与 NDAG 虚拟几何烘焙

[模块索引](../modules.md) · [包清单](../../crates/engine-assets/Cargo.toml) · [CLOD 与 Nanite 对照](../clod.md) · [几何材质与贴图专题](../geometry-material-texture.md)

## 1. 模块作用与定位

`engine-assets` 是引擎的资产模型、离线烘焙器与线程安全注册中心：
1. **解耦资产存储与实体**：实体只保存 64-bit `AssetId` / `AssetHandle<T>`，所有不可变资产载荷集中存放于类型擦除的 `AssetRegistry`，通过单调递增修订号与 4096 项变更日志驱动物理、动画与渲染侧增量同步。
2. **现代材质与光学表达**：提供 `MaterialKey` 变体解析与 `MaterialGraph` 字节码编译器（产出 ≤16 寄存器的 `SurfaceProgram` 及独立不透明度子程序）。
3. **离线与按需烘焙流水线**：包含 BC5/BC7 + 稀疏虚拟纹理 `.vtex` v5 烘焙器、UE 5.7 风格混合三角形 + 16 射线 SGGX `4×4×4` 微体素簇 DAG（8 路 SAH BVH + `.ndag` v12 分页归档）烘焙器、glTF 2.0 加载器以及 12 骨层次植被风动蒙皮器。

---

## 2. 核心架构与文件布局

| 模块 / 文件 | 核心类型与函数 | 职责说明 |
| --- | --- | --- |
| [registry.rs](../../crates/engine-assets/src/registry.rs) | `Asset`、`AssetRegistry` | 类型擦除 `RwLock<HashMap<TypeId, ...>>` 存储；`insert_named` / `insert_with_id` / `get` / `iter` / `changes_since(rev)`（各下游独立消费变更日志，互不干扰） |
| [types.rs](../../crates/engine-assets/src/types.rs) | `MeshAsset`、`MeshFlags`、`GpuVertex`(24B)、`GpuSkinVertex`(8B)、`SkeletonAsset`、`MaterialAsset`、`MaterialFlags`、`ShadingModel`、`TextureAsset`、`PhysicsProxyAsset`、`ColliderShape` | 资产数据结构与严格对齐 Slang 着色器的 `#[repr(C)]` `Pod` 顶点/表面参数 |
| [material.rs](../../crates/engine-assets/src/material.rs) & [material_graph.rs](../../crates/engine-assets/src/material_graph.rs) & [appearance.rs](../../crates/engine-assets/src/appearance.rs) | `MaterialKey`、`MaterialParameters`、`TextureSet`、`MaterialGraph`、`SurfaceProgram`、`OpticalLayers`、`BakeSurface` | 材质变体参数合并、常量折叠与死节点消除、≤16 寄存器 GPU 表面字节码生成、不透明度裁剪子程序切片与烘焙表面求值 |
| [bcn.rs](../../crates/engine-assets/src/bcn.rs) & `bcn/{mip,coverage,archive}.rs` | `CompressedTexture`、`SvtTiledData`、`TileBlock`、`bake_texture`、`load_or_compress_texture` | 线性/法线方差保持 Mip 链、镂空 Alpha 覆盖率校准（`bcn/coverage.rs`）、BC5 与 BC7 Mode-6 编码、136×136 含 4px 边界 SVT 瓦片切分、LZ4+CRC32 `VTEX` v5 归档 |
| [dag_bvh.rs](../../crates/engine-assets/src/dag_bvh.rs) & `dag_bvh/{hierarchy,partition,qem,reduction,surface,projection,quality}.rs` | `BakedClusterDag`、`GpuBvhNode`、`GpuClusterGroup`、`GpuMeshlet`、`GpuVoxelBrick`、`bake_mesh_dag_bvh` | LOD0 ≤128v/128t Meshlet 切分、自底向上 QEM 边折叠简化 vs 16 射线 SGGX 4×4×4 体素化竞争判定、8 路 SAH BVH 构建与几何误差传播 |
| [dag_paging.rs](../../crates/engine-assets/src/dag_paging.rs) & `dag_paging/{codec,raster}.rs` | `PagedClusterDag`、`PagedDagMetadata`、`FixupChunk`、`load_or_bake_paged_dag_metadata`、`decode_streaming_page_blob` | 将 Cluster DAG 切分为 64 KiB 常驻根页 + 128 KiB 按需流送页，生成跨页父子依赖与 `FixupChunk` 修补表，写入 LZ4+CRC32 `.ndag` v12 缓存 |
| [gltf_loader.rs](../../crates/engine-assets/src/gltf_loader.rs) & [foliage.rs](../../crates/engine-assets/src/foliage.rs) & [coverage.rs](../../crates/engine-assets/src/coverage.rs) & [sggx.rs](../../crates/engine-assets/src/sggx.rs) & [assembly.rs](../../crates/engine-assets/src/assembly.rs) | `load_gltf_scene_with_options`、`skin_foliage_mesh`、`evaluate_foliage_wind_palettes`、`bake_coverage_pair`、`NaniteAssemblyAsset` | glTF 2.0 导入、12 骨风动层级蒙皮与运行时风动矩阵求值、双面/透射/镂空代理覆盖烘焙、SGGX 椭球拟合与 Nanite Assembly 部件定义 |

---

## 3. 运行时与离线烘焙执行流程

```mermaid
flowchart TD
  SRC["原始源资产<br/>glTF / PNG / MaterialGraph"] --> REG["AssetRegistry<br/>Arc<T> + 4096 项修订日志"]
  SRC --> VT["VTEX v5 烘焙/加载<br/>Mip 链 + Alpha 覆盖校准 → BC5/BC7 → 136×136 SVT 瓦片"]
  SRC --> ND["NDAG v12 烘焙/加载<br/>Meshlet 切分 → QEM vs SGGX 4×4×4 体素 → 8 路 BVH → 64K 根页 + 128K 流送页"]
  VT -- "启动仅读头+根瓦片<br/>运行时 IoPool 按需拉取 TileBlock" --> RC["engine-render-core<br/>VirtualTextureSystem"]
  ND -- "启动仅读元数据+根页<br/>运行时按反馈流送 decode_streaming_page_blob" --> GS["engine-render-core<br/>GeometryStreamingSystem"]
  REG -- "changes_since(rev)" --> DOWN["Physics / UAF / Render 增量更新"]
```

1. **原子缓存发布（`cache.rs`）**：所有 `.vtex` 与 `.ndag` 缓存文件先写入同目录临时文件并校验 CRC32，再通过原子重命名发布，防止多进程或中断留下半残缓存。
2. **变更日志解耦**：`AssetRegistry::changes_since(last_rev)` 在持读锁下同时拷贝修订尾段与最新版本号；若超过 4096 项则回退返回 `None` 触发全量重建。渲染、物理、动画各自保存游标，互不清除对方的更新事件。
3. **材质字节码编译**：`MaterialGraph::compile()` 将节点图折叠为静态校验的紧凑字节码并输出 `SurfaceProgram`，在 `render-material` 与离线烘焙间共享完全一致的求值语义。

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
覆盖材质图编译与常量折叠、BC5/BC7 与 VTEX v5 归档编解码、QEM 与 SGGX 体素化、`.ndag` v12 分页打包与 CRC32 校验、12 骨植被风动与覆盖率校准。
