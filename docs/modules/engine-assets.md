# `engine-assets` — 资产注册表、虚拟几何烘焙与虚拟纹理归档

- **所属层级**：Layer 1 — 资产与模拟领域层（Asset, Compression & Virtual Geometry Cooking Layer）
- **Crate 路径**：`crates/engine-assets`
- **工作区依赖**：仅 `engine-core`、`engine-gpu-abi`、`engine-telemetry`（默认零依赖模式，复用预览模式单源枚举）及纯 CPU 算法库，**零 Vulkan / RHI / ECS 依赖**。

[分页打包器](../../crates/engine-assets/src/dag_paging/pack/mod.rs)的 `triangle_cluster_ids` 为页容量估计和最终发射提供同一条有序簇序列。它保留全局簇号与组顺序，跳过体素簇，使两处前瞻去重选中相同的下一组三角形。固定宽度解码以完整块为单位，归档格式和缓存版本不变。

---

## 1. 模块职责与系统定位

`engine-assets` 是全引擎的数据模型与离线/按需资产编译核心，承担七项核心职责：

1. **开放式类型擦除资产注册表与溯源元数据（`AssetRegistry` / `AssetRecord`）**：通过 `Arc<T>` 线程安全地托管任意实现 `Asset` trait 的资产类型，提供按类型隔离的有界环形变更日志（`AssetCursor` / `TypedAssetDelta`，无全局写锁争用），并在注册/加载时自动记录每个资产的规范键、`source_path` 磁盘路径以及冷 CPU 几何释放前保存的 `.ndag` 内容哈希与顶点数/三角面数，供 Studio 资产管理器与子窗口预览使用。
2. **核心资产与开放材质 Schema**：定义 `MeshAsset`、`SkeletonAsset`、`MaterialAsset`、`TextureAsset`、`PhysicsProxyAsset`、`NaniteAssemblyAsset`、动态可扩展 `ShadingModel`（`MaterialSchemaRegistry`）以及写时复制材质变体键 `MaterialKey`。
3. **有界 SSA 材质表达式字节码（`MaterialGraph` $\to$ `SurfaceProgram`）**：编译期执行无环校验、常量折叠、公共子表达式消除（CSE）、死代码消除（DCE）与 16 寄存器分配，自动切片出零贴图采样的 `Opacity` 可见性子程序，供 CPU 烘焙与 GPU 光栅/光追共享解释执行。
4. **统一三角形 + `4×4×4` SGGX 稀疏体素 Cluster DAG 烘焙（`dag_bvh`）**：结合 Garland-Heckbert 有向体积约束与 5D 法线/UV 属性场消元 QEM 简化、16 射线 4D R-sequence 盒裁剪体素化、`TSGGX` $3\times 3$ 微片协方差 Jacobi 特征拟合、26 邻域投影面积加权 `CoverageHeap` 缩减、SAH 8-Way BVH（含 8/64-lane `frontier` 位掩码）以及双向 Hausdorff 几何误差上界与 7 视角辐射通量门控。
5. **`.ndag` v13 虚拟几何分页归档（`dag_paging`）**：64 KiB 常驻 Root Page + 128 KiB 按需 Streaming Page、64 B 缓存行紧缩 `GpuBvhNode`/`GpuMeshlet` 与 32 B 零填充 `GpuVoxelBrick`、页内跨相邻 Meshlet 滑窗边界顶点去重（同步反馈 `PageBuilderAcc` 提升页几何密度）、粗到细无环依赖分配（$\text{page}(\text{parent}) \le \text{page}(\text{child})$）、`FixupChunk` 水密驻留补丁、局部三角形第 4 零字节剥离（4B $\to$ 3B）+ LZ4 块压缩，启动期仅顺序读取元数据与 Root Page。
6. **`.vtex` v5 稀疏虚拟纹理与 BC5/BC7 压缩（`bcn`）**：纯 Rust 实现 BC5（RGTC2）与 BC7 Mode 6 4×4 块编码器、奇偶精确面积守恒线性/法线方差 Mip 链、解码态 Alpha Cutout 直方图 20 步二分覆盖率校准、`136×136`（`128 + 2×4` 环绕边框）SVT 物理瓦片金字塔及 Root Tile 置顶的独立 LZ4 归档。
7. **植物 12 骨骼风场蒙皮（`foliage`）、glTF 2.0 导入（`gltf_loader`，自动记录 `.glb`/`.gltf`/外部贴图路径溯源）、纯 CPU PBR 3D/2D 资产预览渲染器（`preview`，输出 BGRA8 帧支持网格/材质球/纹理通道/骨骼树及冷几何释放后的 `.ndag` `RootPage` 自动解包回退）、26 向双层刚体覆盖率代理（`coverage`）、纯数据静态页/HLOD 契约（`static_page`：`StaticRow`/`StaticPage`/`StaticFrame`/`StaticOverlap`/`ClusterGeometryComponent`/`GeometryMode`/`RepresentationStats`）与同目录原子落盘（`cache`）**（Phase 4 起所有静态、蒙皮与风场光追均原生消费 `.ndag` 物理页，历史 `cluster_templates.rs` 与 `RT01` 离线模板已彻底移除）。

---

## 2. 真实源码目录结构

```text
crates/engine-assets/src/
├── lib.rs                    # 公共 API 重导出门面
├── types/                    # 按域拆分的核心资产定义 (mod.rs 重导出, mesh.rs MeshAsset/GpuVertex/GpuSkinVertex/Skeleton/Collider, material.rs MaterialAsset/ShadingModel/GpuWorldSurfaceParams, texture.rs TextureAsset, tests.rs)
├── registry.rs               # Asset / AssetRecord / MeshSnapshot，按类型同锁发布资产与溯源元数据，变更环形日志与 AssetCursor
├── preview/                  # 纯 CPU Studio 资产子窗口预览渲染器（帧缓冲/相机/网格线 + 近裁剪光栅 + PBR 着色）
│   └── mod.rs & canvas.rs & raster.rs & shading.rs & tests.rs
├── material.rs               # MaterialKey, MaterialParameters, TextureBinding, TextureSet 8 槽贴图覆写解析
├── material_graph.rs         # OpticalLayers, MaterialGraph -> SurfaceProgram 16 寄存器 SSA 字节码编译器与求值器
│   └── tests.rs              # SSA 常量折叠、可见性切片与边界校验单测
├── appearance.rs             # BakeSurface 材质+8贴图 FNV-1a 指纹、双线性采样、光学条件矩与 RGB9E5 编码
├── assembly.rs               # NaniteAssemblyPart, AssemblyPartPlacement, NaniteAssemblyAsset (6x-12x 几何复用)
├── primitives.rs             # unit_cube(), uv_sphere() 程序化基础几何体
├── sggx.rs                   # Heitz 2015 TSGGX 3x3 微片法线协方差、Jacobi 特征分解与精确和 255 权重量化
├── static_page.rs            # 纯零 ECS 静态页与几何策略契约 (GeometryMode, ClusterGeometryComponent, StaticRow 72B, StaticPage, StaticFrame, StaticOverlap, RepresentationStats, mat4_to_rows3, pack_unorm8x4)
├── foliage.rs                # 12 骨骼植物层级风场自动蒙皮与 32 变体双帧风场矩阵调色板求值
├── coverage.rs               # 192x192 正交深度 26 方向双层遮挡与发光背板 CoverageProxy 烘焙
├── cache.rs                  # publish() 同目录 NamedTempFile + persist 原子缓存发布
├── gltf_loader.rs            # glTF 2.0 / GLB 场景遍历、KHR_texture_transform 解析与入口
│   └── assets.rs             # 贴图、材质、骨骼与网格原语提取注册
├── bcn.rs                    # 纹理压缩、sRGB 查找表与 SVT 虚拟纹理顶层接口
│   ├── archive.rs            # .vtex v5 76B Header、Root Tile 置顶目录、CRC32 校验与按需 LZ4 解码
│   ├── cook.rs               # TextureBake、SVT 136x136 边框瓦片多线程编码与缓存键装配
│   ├── encode.rs             # BC5 (RGTC2) 与 BC7 Mode 6 (PCA + 2x2 最小二乘端点精化) 编码器
│   ├── mip.rs                # 奇偶面积守恒盒式下采样与 Toksvig 法线方差粗糙度响应
│   └── coverage.rs           # 解码态 BC7/RGBA8 Alpha 256 桶直方图与 20 步二分覆盖率校准
├── dag_bvh.rs                # 统一三角形 + SGGX 体素 Cluster DAG 门面与空间包围运算（直接重导出 engine_gpu_abi::dag_limits）
│   ├── abi.rs                # GpuBvhNode(64B), GpuClusterGroup(32B), BakedMeshlet, GpuMeshlet(64B), GpuVoxelBrick(32B), GpuVoxelCell(24B), CutStats 与 BakedClusterDag
│   ├── builder.rs            # bake_mesh_dag_bvh 多层 Cluster DAG 构建与分组规约流水线
│   │   └── grouping.rs & finalize.rs # 层级聚类/缝边界聚合/骨骼权重排序 & 根切口尾部分区与 BVH8 终结
│   ├── partition.rs          # Morton3D + 边邻接贪心 Meshlet 划分与带权图递归二分 Cluster Group 聚类
│   ├── qem.rs                # 体积约束 + 5D 法线/UV 仿射场消元 Garland-Heckbert 简化器 (Rev 11)
│   │   └── fit.rs & ring.rs & solver.rs & tests.rs
│   ├── ray_grid.rs           # <=64^3 3D CSR 网格、稀疏 BoneVotes (无>=12骨骼钳制) 与 Amanatides-Woo DDA
│   │   └── intersect.rs      # Möller–Trumbore 射线求交与 13 轴 SAT 三角形-AABB 测试
│   ├── voxelize.rs           # 16 射线 4D R-sequence 盒裁剪体素化与候选格网收集
│   │   └── reduce.rs & bricks.rs
│   ├── reduction.rs          # 三角形简化切口与 SGGX 体素砖块切口竞争择优
│   ├── hierarchy.rs          # SAH 8-Way BVH 构建与 8/64-lane frontier 掩码编码
│   ├── projection.rs         # 7 视角 32x32 正交轮廓掩码与辐射通量对比器
│   ├── quality.rs            # 面积、法线二阶矩与材质反照率/自发光能量门控 CutError
│   └── surface.rs            # 双向 BVH + 深度 6 递归四分三角形 Hausdorff 距离上界认证器
└── dag_paging.rs             # .ndag v13 虚拟几何分页接口 + UnpackedPageTriangles / append_page_triangles (供 KHR 光追回退从 RootPage 直接解包三角面)
    ├── pack/                 # 64 KiB Root / 128 KiB Streaming 自包含物理页打包与 FixupChunk 生成 (mod.rs, layout.rs 页规划与滑窗去重计数, emit.rs 页载荷与 FixupChunk 发射)
    ├── archive.rs            # .ndag v13 FNV-1a 内容哈希、序列化与仅元数据+Root 页打开
    ├── codec.rs              # 局部三角形索引 4B->3B 剥离 + LZ4 压缩与原地逆向展开解码
    └── raster.rs             # Meshlet 软件光栅循环工作量提示 triangle_work 估算
```

---

## 3. 核心数据结构与二进制格式布局

### 3.1 顶点、网格与材质模型

- **`MeshFlags(pub u32)`**：显式几何分类掩码（零字符串启发式）：
  - `DAG_ELIGIBLE (1 << 0)`：进入统一 Cluster DAG + 8-Way BVH + Mesh Shader 管线（`is_dag_eligible_mesh` 放宽至任意 `>= 1` 三角形小网格与 `PROXY_HLOD | DAG_ELIGIBLE` 远景代理网格，仅排除 `WATER`）；
  - `ALLOW_VOXEL_FALLBACK (1 << 1)`：粗层级允许向 SGGX `4×4×4` 稀疏体素砖块退化；
  - `WATER (1 << 3)` / `PROXY_HLOD (1 << 4)`（远景合并/简化 HLOD 代理标记，配合 `DAG_ELIGIBLE` 走统一 Cluster-LOD 光栅与 MegaGeometry CLAS）；
  - `UV_BAKED_VERTEX_ATTRS (1 << 5)`：`uv.xy` 烘焙 `(ao, surface_class)`；
  - `RETAIN_BASE_BUFFERS (1 << 6)`：在分页 NDAG 之外保留基础顶点/索引缓冲供 RVT 俯视烘焙使用；
  - `RELEASE_CPU_AFTER_UPLOAD (1 << 7)` / `CPU_GEOMETRY_RELEASED (1 << 8)` / `BACKFACE_CULLABLE_HINT (1 << 9)` 控制静态网格的冷几何释放。渲染端仅为具有磁盘归档的非体素 DAG 排队，在 GPU 上传和必要的静态 BLAS 构建完成后，将当时上传的实例传给 `AssetRegistry::release_mesh_cpu_geometry(id, &uploaded)`。该函数在锁外计算哈希与剔除提示，进入对应类型的写锁后用 `Arc::ptr_eq` 验证当前实例，只有命名资源且身份仍匹配时才一同发布归档元数据和精简网格。变更游标保持不动。已有读者继续使用原始几何，最后一个强引用释放时收回内存。
  - `mesh_snapshot(id)` 在一次读锁中取得 `MeshSnapshot`，包含 `Arc<MeshAsset>` 和仅在压缩后存在的恢复记录。资产预览和 GPU 槽位回访使用该快照中的同代归档哈希与顶点、三角形数量。`insert_with_id` 热替换保留命名资源来源，同时清除前一代哈希和几何计数。未登记来源的资源保留 CPU 几何。
- **`GpuVertex`（24 B，`#[repr(C)]`）**：
  - `pos: [f32; 3]` (12 B) + `oct_normal: u32` (4 B，八面体投影 `snorm16x2`) + `uv: [f32; 2]` (8 B)。
- **`GpuSkinVertex`（8 B，`#[repr(C)]`）**：仅对带骨骼网格分配侧流：`joints_u8x4: u32` + `weights_u8x4: u32`（4 路 `u8` 权重经 `quantize_weights_u8` 保证严格求和为 `255`）。
- **`MaterialAsset`、`MaterialFlags(u32)` 与 `ShadingModel(u16)`**：
  - 内置 `ShadingModel`：`0 = PBR`, `1 = TOON`, `2 = FOLIAGE`, `3 = WATER`, `4 = EMITTER`, `5 = TERRAIN`；外部插件通过 `MaterialSchemaRegistry` 从 `FIRST_CUSTOM = 16` 起动态分配。
  - 含 8 个纹理槽（`albedo_tex`, `normal_tex`, `orm_tex`, `uv_lut_tex`, `detail_tex_a/b/c`, `displacement_tex`，统一通过单源真值 `MaterialAsset::texture_slots()` 枚举）、`OpticalLayers`（清漆、各向异性、折射率 `ior`、透射厚度与 Beer-Lambert 吸收系数）、装箱 `coverage: Option<Box<CoverageProxy>>`、可选 `Arc<SurfaceProgram>` 以及 Nanite 细分参数（`displacement_scale`, `displacement_center`, `max_tess_factor`）；`bcn` 编码器内置 256 项 `srgb_u8_to_linear` 查表加速。
  - `MaterialKey { base, parameters, textures }` 支持材质变体按稳定 `AssetId` 共享底层资产并写时复制覆写，实例 `tint` 独立传递而不派生新 GPU 材质。
- **`GpuWorldSurfaceParams`（168 B，`#[repr(C)]`）**。前 128 B 的 8 个 `[f32; 4]` 承载三平面贴图缩放、海拔积雪及覆层、岩层坡度掩码、湿度、SVT Mip 偏移与帧步长。偏移 128、140、152 处各有一行 `[f32; 3]`，组成干地调色矩阵，偏移 164 处是 `palette_weight: f32`。默认单位矩阵且权重为零。仅对支持动态覆层的 RVT 调色板生效，先在线性 RGB 中调色，再覆盖积雪。

### 3.2 SSA 材质字节码 `SurfaceProgram`

- 上限：`MAX_NODES = 128`，`MAX_REGISTERS = 16`（1-based 寄存器 `1..=16`，`0` 表示保留对应输入默认值）。
- 段头 `words[start]`（16 B = `[u32; 4]`）：`[count, packed_outputs_u8x4, texture_mask, visibility_offset]`。若定义了 `opacity` 输出，编译器在 `words[visibility_offset..]` 额外生成一段仅依赖 `Uv`、`Coverage`、`Parameter` 与常量的 **Visibility 子程序**，使阴影/裁剪无需采样漫反射与法线贴图。
- 每条指令占 `2 × [u32; 4] = 32 B`（写入寄存器 `r = i + 1`），支持 7 种算子：`0 = CONSTANT`（下一 16B 存 4 个 `f32` 字面量）、`1 = INPUT(0..8)`、`2 = ADD`、`3 = MUL`、`4 = MIX`、`5 = CHANNEL`、`6 = SATURATE`。

### 3.3 `.ndag` v13 虚拟几何分页格式

| 结构体 | 大小 | 核心字段与位域编码（`#[repr(C)]`） |
| :--- | :---: | :--- |
| `NdagHeader` | **80 B** | `magic = *b"NDAG"`, `version = 13`, `bvh_depth`, `lod_level_count`, `root_group_start/count`, `root_max_error`, `voxel_cluster_count`, `flags`, `header_crc32`, `bvh_nodes_len`, `groups_len`, `num_root_pages`, `num_streaming_pages`, `dependencies_len`, `total_meshlets`, `metadata_and_roots_bytes: u64`, `cuts: CutStats` |
| `GpuClusterAsset` | **64 B** | `bvh_bda: u64`, `groups_bda: u64`, 节点/组/Meshlet 计数、`root_group_start/count`、`root_max_error`、`runtime_asset_id`、`num_root_pages`、`num_streaming_pages`、`flags` |
| `GpuGeomPageHeader` | **64 B** | 每个 64 KiB Root / 128 KiB Streaming 物理页偏移 `0` 头部：`cluster_count` 及 16B 对齐的 `meshlets_off(=64)`、`vertices_off`、`skin_verts_off`、`triangles_off`、`bricks_off`、`cells_off`、`bone_inf_off`、`payload_bytes`、`page_flags`、`runtime_asset_id`、`resource_page_idx` |
| `GpuBvhNode` | **64 B** | 精确单 64B 缓存行：`lod_sphere`、`box_center` + `sphere_radius`、`max_error`、`box_extent`、`bone_mask`、`first_child_or_group`、`child_count_and_level` (`child_count_u16 \| level_u16<<16`)、`frontier` (`starts \| valid_lanes<<8 \| expand_mask<<16 \| active_interior_mask<<24`) |
| `GpuPagedClusterGroup` | **32 B** | `bounds_sphere` (16 B), `geometric_error` (4 B), `parent_error` (4 B, Root 为 $+\infty$), `resident_page_cluster` (4 B: `(is_root<<31) \| ((phys_slot & 0x3F_FFFF)<<9) \| (first_local_cluster & 0x1FF)`), `count_and_page` (4 B: `count_u16 \| (resource_page_idx_u16 << 16)`) |
| `GpuMeshlet` | **64 B** | 精确单 64B 缓存行（`BakedClusterDag::meshlets` 烘焙期使用 CPU `BakedMeshlet` 再页内紧缩）：`lod_sphere`、`box_center`/`box_extent` + `sphere_radius`、`cluster_error`、`vertex_off_and_cnt` (`voff_u16 \| vcnt_u8<<16 \| bicnt_u8<<24`)、`tri_off_and_cnt` (`toff_u16 \| tcnt_u16<<16`)、`bone_off_and_meta` (`bioff_u16 \| root_cut<<16`)、`flags` (`bit0=VOXEL_BRICKS`, `bit1=STREAMING_LEAF`, `bits[15:2]=triangle_work`, `bits[31:16]=child_resource_page_idx`) |
| `GpuVoxelBrick` | **32 B** | 精确半 64B 缓存行（零填充）：`origin_size: [f32; 4]`, `rev_occ_lo/hi: u32`（64-bit 占据掩码的 `reverse_bits()`，供 GPU `int64(rev64 << bit) < 0` 单指令判空）, `bounds_and_meta: u32` (`[0..12] bounds_packed` / `[12..20] joint_idx` / `[20..27] cell_count`), `cell_offset: u32` |
| `GpuVoxelCell` | **24 B** | `material`, `color_rough` (`[sqrt(RGB), rough]` unorm8×4), `emission` (RGB9E5), `properties` (`[ao, cls, metal, slope]`), `packed_normal` (`snorm8x3` SGGX 主轴 + `unorm8` `ndf_alpha`), `exposed_mask` (6 面暴露位 + 8-bit 覆盖率 + `2×9-bit` UV) |
| `PageStreamingState` | **40 B** | `bulk_offset: u64`, `bulk_size`, `fixup_size`, `page_size`, `deps_start`, `deps_count: u16`, `lod_level: u8`, `flags: u8`, `page_crc32`, `cluster_count` |

- **页载荷 4B $\to$ 3B 索引剥离 + LZ4 编码**：页内局部三角形字 `v0 | (v1<<8) | (v2<<16)` 的最高字节恒为 `0`，`dag_paging/codec.rs` 在 LZ4 块压缩前剥离该零字节；解码时在目标页缓冲区尾部原地逆向展开回 4 字节对齐布局。

### 3.4 `.vtex` v5 虚拟纹理与 BC5/BC7 格式
- 烘焙器用 `TextureBake::new(Arc<TextureAsset>, usage, allow_bc)` 固定像素版本和编码布局。`key()` 与交互路径的归档键相同，`bake(dir)` 验证每个数据块并报告命中或重新烘焙。两条路径在编码前都会核对 RGBA8 数据长度。

- **SVT 瓦片规格**：任一维 $> 128$ 且非 `LutPalette` 的贴图自动切分为 SVT 金字塔（上限 `16,384 × 16,384`）：逻辑内尺寸 `SVT_TILE_INNER = 128`，四边各加 `SVT_TILE_BORDER = 4` 纹素，物理步长 `SVT_TILE_STRIDE = 136`（`34 × 34` 个 BC 块 = **18,496 B/瓦片**；未压缩 RGBA8 为 **73,984 B/瓦片**）。
- **`.vtex` v5 文件布局**：`Header` (**76 B**：`magic = *b"VTEX"`, `version = 5`, `format`, `width`, `height`, `tiles`, 16B SHA-256 `key`, `response: [u16; 16]`, `crc`) + `Record` 目录（`tiles.max(1) × 8 B`：`{ stored, crc }`）。**最粗 Mip 的 Root Tile 物理置顶在 `Record[0]`**，使启动时一次顺序读即可完成纹理占位注册，细节瓦片仅保留 16 B `TileBlock` 描述符按需异步读取解码。

---

## 4. 公共接口契约

- **`AssetRegistry` 双层游标协议**：
  - 写入通过 `insert_named` / `insert_with_id` 发布不可变 `Arc<T>` 并原子递增 `revision: AtomicU64`（`Ordering::Release`）。
  - 消费者持有值类型 `AssetCursor`：调用 `poll_changes_of::<T>(&mut cursor)` 读取类型隔离日志（默认容量 `16,384`），避免海量网格导入冲刷掉材质或骨骼的变更窗口；若返回 `TypedAssetDelta::Overflowed`，消费者必须执行全量回退同步。
- **资产预览**。`render_mesh_preview` 通过 `AssetRegistry::mesh_snapshot` 同时取得网格与恢复记录。CPU 顶点或索引已经释放时，预览器按 `(AssetId, dag_hash)` 查找最近一次解包结果，必要时从 `.ndag` 根页重建三角形。没有可用几何时，在 `PreviewOutput.stats_lines` 显示原因。`PreviewCamera` 的 `yaw`、`pitch`、`zoom` 和 `pan` 只改变预览，接口不接收 `World` 或物体变换写入权限。工程引用和既有 `placements` 由 [engine-sim](engine-sim.md) 处理。
- **`.ndag` 水密割集（Valid Cut）安装契约**：
  - 页分配严格满足拓扑单调性 $\text{page}(\text{parent}) \le \text{page}(\text{child})$。
  - 安装流式页 $p$ 前必须确认其全部 `page_dependencies` 已驻留；安装时原子写入该页各 `GroupFixup` 的 `resident_page_cluster` 并清除父 Meshlet 的 `MESHLET_FLAG_STREAMING_LEAF` 位；驱逐时逆向恢复，保证 GPU 端在任意帧均不会出现几何裂缝或父子双重光栅化。
- **原子磁盘缓存发布**：所有离线/按需产物通过 `cache::publish` 在目标同目录写入 `NamedTempFile` 后调用原子 `persist` 重命名，并发烘焙或中断绝不暴露半写文件。

---

## 5. 核心算法与数学公式

### 5.1 1mm 焊接流形背面剔除认证（`MeshAsset::is_backface_cullable`）
将顶点量化至 $\lfloor 1000 \cdot \mathbf{p} + 0.5 \rfloor \in \mathbb{Z}^3$ 焊接去重，累计六倍有向体积 $V_6 = \sum \mathbf{p}_0 \cdot (\mathbf{p}_1 \times \mathbf{p}_2)$ 与无向边上的正反向半边代数和。仅当网格为严格朝上的静态地形高度场，或满足 $V_6 > 10^{-6}$ 且所有边正反向半边计数代数和严格为 $0$（闭合外向一致二维流形）时，才允许开启硬件/软件背面剔除。

### 5.2 体积约束 + 5D 属性梯度消元 QEM 简化（`dag_bvh/qem.rs`）
1. **5D 仿射属性消元**：在每个三角形平面内构造缩放后的法线与 UV 5 个分量的重心仿射梯度场 $\pi_k$（权重缩放 `[0.16, 0.16, 0.16, 0.5, 0.5]`），按二倍面积 $w = \|\mathbf{e} \times \mathbf{f}\|$ 累加二次型并对未知属性均值求极小解析消元，得到纯 $3\times 3$ 顶点位置二次型：
   $$Q_{\text{total}}(\mathbf{x}) = Q_{\text{geom}}(\mathbf{x}) + Q_{\text{fields}}(\mathbf{x}) - \frac{1}{\sum w}\sum_{k=0}^{4} G_k(\mathbf{x}) G_k(\mathbf{x})^\top$$
2. **局部有向体积守恒拉格朗日解**：以折叠边中点 $\mathbf{m}$ 为局部原点，统计一环邻接面六倍有向体积目标 $V_{\text{target}}$ 与保留面法线向量和 $\mathbf{N} = \sum (\mathbf{v}_1 \times \mathbf{v}_2)$。由无约束极小点 $\mathbf{x}^* = \mathbf{m} - M^{-1}(A\mathbf{m} + \mathbf{b})$（$M = A + \epsilon I$），一步求得体积守恒最优位置：
   $$\mathbf{x}_{\text{vol}} = \mathbf{x}^* + M^{-1}\mathbf{N}\,\frac{V_{\text{target}} - \mathbf{N}^\top(\mathbf{x}^* - \mathbf{m})}{\mathbf{N}^\top M^{-1}\mathbf{N}}$$
   并强制校验非退化面法线不翻转、UV 雅可比符号保持及一环总面积变化 $\le 12\%$。

### 5.3 16 射线 4D R-Sequence 体素化与 SGGX 各向同性拟合（`voxelize.rs`, `sggx.rs`）
- 在每个 SAT 相交候选体素立方体 $[-\frac{v_s}{2}, +\frac{v_s}{2}]^3$ 内，用 4D 无理数低差异 R-sequence 生成最多 16 条球方向与圆盘偏移射线，对原始 LOD-0 三角形的 3D CSR 网格做盒裁剪 DDA 求交，获得无偏 Crofton 覆盖率 $c = N_{\text{hit}}/N_{\text{ray}}$ 与微片法线协方差张量 $S = \frac{1}{N_{\text{ray}}}\sum \hat{\mathbf{n}}_i \hat{\mathbf{n}}_i^\top$（代表性 UV 取与均值光学矩最接近的单次真实命中 UV，禁止跨 UV 岛线性平均）。
- `CoverageHeap` 按最小覆盖率优先弹出体素，并以 SGGX 投影面积 $w(\hat{\boldsymbol{\omega}}) = \sqrt{\max(0, \hat{\boldsymbol{\omega}}^\top S \hat{\boldsymbol{\omega}})}$ 加权合并入 26 邻域：$c' = c_{\text{src}} + c_{\text{dst}} - c_{\text{src}} c_{\text{dst}}$。
- 对 $S$ 执行 16 步双精度 Jacobi 特征分解得半轴 $\sigma_{0,1,2} = \sqrt{|\lambda_i|}$，取最接近相等的一对均值作为赤道半径 $\alpha_{xy}$，第三轴作为极向对称轴与尺度 $\alpha_z$，编码单字节 `ndf_alpha`：
  $$\text{code} = \begin{cases} 1 - 0.5\dfrac{\alpha_z}{\alpha_{xy}}, & \alpha_{xy} > \alpha_z \quad (\text{纤维/松针} \to 1.0) \\ 0.5\dfrac{\alpha_{xy}}{\alpha_z}, & \alpha_{xy} \le \alpha_z \quad (\text{薄片} \to 0.0,\ \text{各向同性球} \to 0.5) \end{cases}$$

### 5.4 BC7 Mode 6 最小二乘编码与解码态 Alpha 覆盖率二分校准（`bcn/*`）
- **BC7 Mode 6**：对 $4\times 4$ RGBA 像素块做协方差 3 步幂迭代初始化主轴端点，分配 4-bit 权重 $w_i \in [0, 1]$（$a_i = 1 - w_i$）后解 $2\times 2$ 闭式最小二乘方程 $\det = (\sum a_i^2)(\sum w_i^2) - (\sum a_i w_i)^2$ 精化端点，搜索最优共享奇偶位 `(p0, p1)` 并若像素 0 索引 $\ge 8$ 则翻转端点确保锚点最高位为 `0`。
- **解码态 Alpha Cutout 覆盖率校准**：统计 Mip 0 原始覆盖率 $f = \#\{A \ge T\} / (WH)$；对各级缩略 Mip，直接从压缩后的 BC7 比特流解码真实量化 Alpha 建立 256 桶直方图 $H[0..256]$，用 20 步二分法求解与着色器 8 码宽平滑阶跃严格对齐的阈值中心 $c \in [-4, 259]$：
  $$\sum_{i=0}^{255} H[i] \cdot \operatorname{clamp}\!\left(0.5 + \frac{i - c}{8},\ 0,\ 1\right) = f \cdot \sum_{i=0}^{255} H[i]$$

---

## 6. 相关文档

- 系统总览与帧流水线：[../architecture.md](../architecture.md)
- 二进制格式与 GPU ABI 字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
- 离线批量烘焙器：[engine-baker.md](engine-baker.md)
- 渲染核心流式系统：[engine-render-core.md](engine-render-core.md)
