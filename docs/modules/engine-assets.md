# `engine-assets` — 开放资产注册表、统一三角/体素 Cluster DAG（NDAG v12）与 BC5/BC7 虚拟纹理烘焙

## 1. 模块定位与核心职责

`engine-assets` 位于引擎数据与离线/按需资产管线层（Asset & Cooking Layer），向上游仅依赖 `engine-core`（以及 `glam`、`bytemuck`、`crc32fast`、`lz4_flex`、`gltf`、`image`、`sha2`、`serde` 等数据处理库），不涉及任何 Vulkan/RHI 状态或 ECS 世界调度。实体组件仅持有 `AssetHandle<T>`，所有重型资产载荷与内容寻址缓存均由本 crate 统一建模、烘焙与托管。

其六大核心职责为：
1. **类型擦除开放资产注册表（`AssetRegistry`）**：基于 `TypeId -> RwLock<HashMap<AssetId, Arc<T>>>` 支持任意新资产类别零入侵扩展；内置 4096 条有界变更日志（`changes_since(revision)`），让渲染、物理、动画多个独立观察者无损消费增量资产更新而不互相干扰。
2. **统一三角 + SGGX 稀疏体素 Cluster DAG 烘焙器（`dag_bvh/`）**：将网格划分为 $\le 128$ 顶点 / $\le 128$ 三角形的 Meshlet，按共享边构建无接缝 Cluster Group，在每一层级以对象空间几何误差让 Garland-Heckbert QEM 三角简化与基于 16 光线追踪的 SGGX `4×4×4` 稀疏体素化竞争，最终构建 8-Way SAH BVH。
3. **NDAG v12 自包含分页与 `FixupChunk` 拓扑修补（`dag_paging/`）**：将 DAG 打包为 64 KiB 驻留根页与 128 KiB 流式页，采用严格粗到细排序保证无环页依赖，配合独立 LZ4 块压缩与仅读元数据的磁盘打开接口（`PagedDagMetadata::load_from_file`），实现运行时零全量网格 VRAM 与水密（无孔洞、无重绘）按需流式装卸。
4. **BC5/BC7 块压缩、面积守恒 Mip、覆盖率校准与 VTEX v5 稀疏虚拟纹理（`bcn/`）**：提供符合 Khronos 规范的纯 Rust BC5（RGTC2）法线与 BC7 Mode 6 RGBA 块编码器、线性空间与法线色散方差保留的奇偶尺寸 Mip 链、针对 BC7 解码后 Alpha 分布的 Cutout 覆盖率二分校准，以及带 4 px 环绕边界（$136\times 136$ px / 18,496 B）的 VTEX v5 分页档案。
5. **材质组合、字节码表达图与覆盖代理（`material.rs`、`material_graph.rs`、`appearance.rs`、`coverage.rs`）**：提供开放的 `ShadingModel` 注册表、参数/纹理覆盖键 `MaterialKey`、有界 16 寄存器 CPU/GPU 共享 `SurfaceProgram` 字节码、26 方向正交深度缓冲联合覆盖代理 `CoverageProxy`，以及 128 字节场景无关的 `GpuWorldSurfaceParams`。
6. **glTF 2.0 导入、模块化 Nanite Assembly 与 12 骨骼植物风场蒙皮（`gltf_loader.rs`、`assembly.rs`、`foliage.rs`）**：原生解析 glTF/GLB（含 `KHR_texture_transform`）、提供零件微实例复用容器 `NaniteAssemblyAsset`，以及零 WPO、双帧速度矢量的 12 骨骼 × 32 变体植物骨骼动画生成。

---

## 2. 代码架构与真实文件布局

```text
crates/engine-assets/
├── Cargo.toml
└── src/
    ├── lib.rs                      # 顶层导出与 crc32 / splitmix64 重导出
    ├── registry.rs                 # Asset trait 与类型擦除线程安全 AssetRegistry (4096 变更日志)
    ├── types.rs                    # MeshAsset / MaterialAsset / TextureAsset / SkeletonAsset / GpuVertex / GpuSkinVertex / 八面体法线
    ├── cache.rs                    # 同目录临时文件原子发布 publish() (抗并发竞态与损坏)
    ├── primitives.rs               # unit_cube / uv_sphere 程序化基础网格
    ├── gltf_loader.rs              # glTF 2.0 / GLB 网格、骨骼、材质与 KHR_texture_transform 导入
    ├── material.rs                 # MaterialKey / MaterialParameters / TextureSet 材质变体组合
    ├── material_graph.rs           # OpticalLayers / MaterialGraph / SurfaceProgram (16 寄存器字节码)
    ├── appearance.rs               # BakeSurface (不可变烘焙表面指纹、光学采样与灵敏度)
    ├── coverage.rs                 # CoverageProxy (26 方向正交深度缓冲联合过滤)
    ├── assembly.rs                 # NaniteAssemblyAsset / NaniteAssemblyPart / AssemblyPartPlacement
    ├── foliage.rs                  # 12 骨骼植物树骨架蒙皮与 32 变体双帧风场矩阵求值
    ├── sggx.rs                     # Sggx 3×3 微表面张量、Jacobi 特征分解、各向同性拟合与 quantize_weights_u8
    ├── dag_bvh.rs                  # 统一三角+体素 Cluster DAG 烘焙主编排与 GPU 结构体定义
    ├── dag_bvh/
    │   ├── limits.rs               # MAX_MESHLET_VERTS(128) / MAX_MESHLET_TRIS(128) / MAX_BVH_FANOUT(8)
    │   ├── partition.rs            # 3D Morton 排序、双图 Meshlet 生长与 Kernighan-Lin 均衡组二分
    │   ├── qem.rs                  # Garland-Heckbert QEM 边折叠求解器与静态 HLOD 简化入口
    │   ├── qem/
    │   │   └── fit.rs              # 位置二次型 + 5 维仿射法线/UV 属性场消元与局部体积守恒求解
    │   ├── reduction.rs            # 三角简化与体素化在对象空间误差与砖块预算下的统一竞争决策
    │   ├── ray_grid.rs             # LOD-0 三角形 3D CSR 空间加速网格、Amanatides-Woo DDA 与 13 轴 SAT
    │   ├── voxelize.rs             # 4D R-序列 16 光线体素化、CoverageHeap 归约与 4×4×4 砖块打包
    │   ├── hierarchy.rs            # 8-Way SAH 平衡 BVH 构建与 4 字节 frontier 展开掩码编码
    │   ├── surface.rs              # 双向有界表面 Hausdorff 距离验证器 (HLOD 切换位移上界)
    │   ├── projection.rs           # 7 视角 32×32 正交轮廓/辐射通量差异比较
    │   ├── quality.rs              # 静态 HLOD 代理的几何矩、法线分布与辐射通量质量门槛
    │   └── tests.rs                # 坐标舍入、权重平局确定性、体素单调性与混合 DAG 集成测试
    ├── dag_paging.rs               # NDAG v12 常量、POD 头结构体与 FixupChunk 序列化
    ├── dag_paging/
    │   ├── pack.rs                 # 64 KiB 根页 / 128 KiB 流式页粗到细打包与无环依赖生成
    │   ├── archive.rs              # FNV-1a 内容指纹、.ndag v12 写出与仅读元数据/根页磁盘打开
    │   ├── codec.rs                # 三角形零填充字节剥离 + 独立 LZ4 块编解码与安全边界校验
    │   ├── raster.rs               # 软件光栅化斜细三角形期望扫描工作量提示编码
    │   └── tests.rs                # 生成顶点蒙皮一致性与全路径水密 FixupChunk 装卸形式化验证
    ├── bcn.rs                      # CompressedTexture / SvtMipDesc / SVT 136² 边界提取与多线程纹理烘焙
    └── bcn/
        ├── encode.rs               # Khronos BC5 (RGTC2) 与 BC7 Mode 6 主轴+最小二乘块编码器
        ├── mip.rs                  # 奇偶尺寸面积守恒 Mip 过滤与法线色散方差提取
        ├── coverage.rs             # 解码态 BC7 Alpha 直方图二分校准 (保持远距 Cutout 覆盖率)
        ├── archive.rs              # VTEX v5 档案头、TileBlock、LZ4 独立瓦片压缩与仅读根瓦片打开
        ├── archive/
        │   └── tests.rs            # VTEX v5 根驻留、损坏边界修复与直接图像对齐测试
        └── tests.rs                # BC7/BC5 软件解码回环 PSNR、奇尺寸线性守恒与 SVT 金字塔测试
```

| 源文件 | 核心类型 / 函数 | 职责摘要 |
| --- | --- | --- |
| [`crates/engine-assets/Cargo.toml`](../../crates/engine-assets/Cargo.toml) | crate 清单 | 依赖 `engine-core`、`bytemuck`、`crc32fast`、`lz4_flex`、`glam`、`gltf`、`image`、`sha2`、`serde`、`tempfile` |
| [`crates/engine-assets/src/registry.rs`](../../crates/engine-assets/src/registry.rs) | `Asset`、`AssetRegistry` | 类型擦除多读者无锁/读写锁资产库与 4096 槽修订日志 |
| [`crates/engine-assets/src/types.rs`](../../crates/engine-assets/src/types.rs) | `MeshAsset`、`MaterialAsset`、`GpuVertex`、`GpuSkinVertex`、`pack_oct_normal_snorm16x2`、`pack_skin_vertex` | 核心资产定义、开放 `ShadingModel` 注册表、128 B 世界表面参数与顶点打包 |
| [`crates/engine-assets/src/sggx.rs`](../../crates/engine-assets/src/sggx.rs) | `Sggx`、`quantize_weights_u8` | 微表面二阶张量投影面积、Jacobi 特征求解、各向同性拟合与严格和 255 权重量化 |
| [`crates/engine-assets/src/dag_bvh.rs`](../../crates/engine-assets/src/dag_bvh.rs) | `bake_mesh_dag_bvh`、`BakedClusterDag`、`GpuBvhNode`、`GpuMeshlet`、`GpuVoxelBrick`、`GpuVoxelCell` | 统一三角+体素多级 DAG 主循环与根切面尾部分区 |
| [`crates/engine-assets/src/dag_bvh/qem.rs`](../../crates/engine-assets/src/dag_bvh/qem.rs) | `reduce_patch`、`simplify_static_mesh`、`SIMPLIFICATION_REVISION` | 边环拓扑校验、二次型边折叠优先队列与延迟重定价 |
| [`crates/engine-assets/src/dag_bvh/qem/fit.rs`](../../crates/engine-assets/src/dag_bvh/qem/fit.rs) | `Quadric`、`Volume`、`Fit` | 位置与 5 维属性场消元二次型、Tikhonov 正则逆与体积守恒位置求解 |
| [`crates/engine-assets/src/dag_bvh/partition.rs`](../../crates/engine-assets/src/dag_bvh/partition.rs) | `build_meshlets_from_tris`、`group_tri_clusters` | 3D Morton 排序、邻接优先 Meshlet 构建与 Kernighan-Lin 递归均衡二分 |
| [`crates/engine-assets/src/dag_bvh/ray_grid.rs`](../../crates/engine-assets/src/dag_bvh/ray_grid.rs) | `MeshRayGrid`、`tri_intersects_box` | LOD-0 网格 3D CSR 加速结构、Amanatides-Woo DDA 与 13 轴 SAT 检测 |
| [`crates/engine-assets/src/dag_bvh/voxelize.rs`](../../crates/engine-assets/src/dag_bvh/voxelize.rs) | `voxelize_group_triangles_sggx`、`voxelize_group_child_voxels_sggx`、`pack_voxels_into_clusters` | 4D R-序列 16 光线截断体素化、`CoverageHeap` 26 邻域迁移与 `4×4×4` 砖打包 |
| [`crates/engine-assets/src/dag_bvh/hierarchy.rs`](../../crates/engine-assets/src/dag_bvh/hierarchy.rs) | `build_bvh8` | LOD 分带隔离、固定槽容量 SAH 8-Way BVH 与 4 字节 `frontier` 掩码 |
| [`crates/engine-assets/src/dag_paging.rs`](../../crates/engine-assets/src/dag_paging.rs) | `GpuClusterAsset`、`GpuGeomPageHeader`、`GpuPagedClusterGroup`、`PageStreamingState`、`FixupChunk`、`NdagHeader` | NDAG v12 全部 GPU/磁盘 POD 布局与位打包原语 |
| [`crates/engine-assets/src/dag_paging/pack.rs`](../../crates/engine-assets/src/dag_paging/pack.rs) | `pack_dag_into_pages` | 编译期预算断言、64/128 KiB 分页与无环 `ParentFixup` 构造 |
| [`crates/engine-assets/src/dag_paging/archive.rs`](../../crates/engine-assets/src/dag_paging/archive.rs) | `compute_paged_dag_hash`、`load_or_bake_paged_dag_metadata` | `.ndag` v12 原子写出与仅读元数据 + 根页的流式打开 |
| [`crates/engine-assets/src/dag_paging/codec.rs`](../../crates/engine-assets/src/dag_paging/codec.rs) | `Encoder`、`decode_streaming_page_blob` | 局部索引零填充剥离 + LZ4 独立块压缩与原地逆向展开 |
| [`crates/engine-assets/src/dag_paging/raster.rs`](../../crates/engine-assets/src/dag_paging/raster.rs) | `triangle_work` | 14 位软件光栅化斜细三角形工作量提示编码 |
| [`crates/engine-assets/src/bcn/encode.rs`](../../crates/engine-assets/src/bcn/encode.rs) | `encode_bc5_block`、`encode_bc7_mode6_block`、`compress_rgba8_to_bc5`、`compress_rgba8_to_bc7` | BC5 双通道与 BC7 Mode 6 主轴 + 最小二乘 16 B 块压缩 |
| [`crates/engine-assets/src/bcn/mip.rs`](../../crates/engine-assets/src/bcn/mip.rs) | `generate_rgba8_mip_chain`、`MaterialAsset::albedo_usage` | 奇偶尺寸面积守恒 Mip 链与法线色散方差表 |
| [`crates/engine-assets/src/bcn/coverage.rs`](../../crates/engine-assets/src/bcn/coverage.rs) | `calibrate` | 解码后 BC7 Alpha 分布二分校准 |
| [`crates/engine-assets/src/bcn/archive.rs`](../../crates/engine-assets/src/bcn/archive.rs) | `TileBlock`、`save`、`open` | VTEX v5 校验头、LZ4 独立瓦片压缩与仅读根瓦片按需加载 |

### 关键 GPU / 档案 `#[repr(C)]` 结构体字节大小与位域

| 结构体 | 源文件 | 大小（字节） | 核心布局与位域说明 |
| --- | --- | ---: | --- |
| `GpuVertex` | `types.rs` | 24 | `pos([f32;3])` + `oct_normal(u32, snorm16x2)` + `uv([f32;2])` |
| `GpuSkinVertex` | `types.rs` | 8 | `joints_u8x4(u32)` + `weights_u8x4(u32)`（仅蒙皮网格分配的旁路流） |
| `GpuWorldSurfaceParams` | `types.rs` | 128 | 8 组 `vec4`：三平面缩放、顶涂海拔/色调、岩层/地面遮罩、全局湿度与帧 `dt` |
| `GpuBvhNode` | `dag_bvh.rs` | 80 | 包围球 + LOD 球 + 局部 AABB + `max_error` + 32 位 `bone_mask` + `frontier(u32)` 4 字节展开掩码 |
| `GpuClusterGroup` | `dag_bvh.rs` | 32 | `bounds_sphere(16)` + `geometric_error(4)` + `parent_error(4)` + `first_cluster(4)` + `cluster_count(4)` |
| `GpuMeshlet` | `dag_bvh.rs` | 96 | 统一承载三角 Meshlet 或体素砖簇；`flags[0]` 体素位、`flags[1]` `STREAMING_LEAF`、`flags[15:2]` 光栅工作提示、`flags[31:16]` 子资源页号 |
| `GpuVoxelBrick` | `dag_bvh.rs` | 48 | `origin_size([f32;4])` + 64 位位反转占用 `rev_occ_lo/hi` + 紧致子盒 `bounds_packed`（每轴 2-bit `lo/hi`）+ `joint_idx` + 单元偏移/计数 |
| `GpuVoxelCell` | `dag_bvh.rs` | 24 | `material` + `color_rough`（平方根 RGB+粗糙度）+ `emission(RGB9E5)` + `properties(ao/cls/metal/slope)` + `packed_normal(snorm8x3 + unorm8 ndf_alpha)` + `exposed_mask(6b 面暴露 \| 8b 覆盖 \| 9b×2 UV)` |
| `GpuClusterAsset` | `dag_paging.rs` | 64 | `bvh_bda(u64)` + `groups_bda(u64)` + 节点/组/簇/根页/流式页计数与标志 |
| `GpuGeomPageHeader` | `dag_paging.rs` | 64 | 位于每张 64/128 KiB 物理页字节 0，存储 16 字节对齐的 7 个子流偏移与 `page_flags` |
| `GpuPagedClusterGroup` | `dag_paging.rs` | 32 | `resident_page_cluster`：`[31] is_root \| [30:9] phys_page_slot \| [8:0] first_local_cluster`（未驻留为 `0xFFFF_FFFF`）；`count_and_page`：`[15:0] count \| [31:16] page_idx` |
| `PageStreamingState` | `dag_paging.rs` | 40 | `.ndag` 偏移 `bulk_offset`、`bulk_size`、`fixup_size`、`page_size`、父依赖范围、`lod_level`、`page_crc32` |
| `GroupFixup` / `PartFixup` / `ParentFixup` | `dag_paging.rs` | 32 / 16 / 16 | `FixupChunk`（魔数 `"FXUP"`，16 B 头）内的组、段与父簇叶子位修补记录 |
| `NdagHeader` | `dag_paging.rs` | 80 | 魔数 `"NDAG"`、`version = 12`、`header_crc32`、`metadata_and_roots_bytes`、`CutStats(8B)` |

---

## 3. 核心算法原理与数学公式

### 3.1 Garland-Heckbert QEM 边折叠、属性场消元与局部体积守恒

`dag_bvh/qem.rs` 与 `dag_bvh/qem/fit.rs` 实现面向无缝分块与属性保真的双精度误差二次型求解器：

1. **基本平面二次型**：对每个非退化三角形面 $f$（单位法线 $\mathbf{n}_f$，过点 $\mathbf{p}_0$，平面方程 $\mathbf{n}_f^T \mathbf{x} + d_f = 0$，$d_f = -\mathbf{n}_f^T \mathbf{p}_0$），令齐次平面向量 $\mathbf{p}_f = (\mathbf{n}_f^T, d_f)^T \in \mathbb{R}^4$，顶点累计几何误差二次型为：

$$
\mathbf{Q}_{\text{geom}} = \sum_{f} \mathbf{p}_f \mathbf{p}_f^T = \begin{pmatrix} \mathbf{A} & \mathbf{b} \\ \mathbf{b}^T & c \end{pmatrix}, \qquad E_{\text{geom}}(\mathbf{x}) = \mathbf{x}^T \mathbf{A} \mathbf{x} + 2\mathbf{b}^T \mathbf{x} + c \ge 0
$$

2. **5 维仿射属性场的 Schur 消元**（[`fit.rs`](../../crates/engine-assets/src/dag_bvh/qem/fit.rs)）：在允许生成新顶点（`movable = true`）的 DAG 父级简化中，记 5 维属性向量 $\mathbf{a} = (n_x, n_y, n_z, u, v)$ 与尺度权 $\mathbf{s} = (0.16, 0.16, 0.16, 0.5, 0.5)$。在每个面积权 $w_f = \|(\mathbf{p}_1 - \mathbf{p}_0)\times(\mathbf{p}_2 - \mathbf{p}_0)\|$ 的三角形平面内，计算属性重心梯度 $\mathbf{g}_{f,k}$ 与仿射预测平面 $\mathbf{h}_{f,k} = s_k (\mathbf{g}_{f,k},\; a_{0,k} - \mathbf{g}_{f,k}^T \mathbf{p}_0)^T$。对任意新位置 $\tilde{\mathbf{x}} = (\mathbf{x}, 1)^T$，若使第 $k$ 维属性残差平方和 $\sum_f w_f (\mathbf{h}_{f,k}^T \tilde{\mathbf{x}} - s_k a_k)^2$ 关于未知属性 $a_k$ 极小化，最优属性具有闭式解：

$$
a_k^*(\mathbf{x}) = \frac{\mathbf{G}_k^T \tilde{\mathbf{x}}}{s_k W}, \qquad \mathbf{G}_k = \sum_f w_f \mathbf{h}_{f,k}, \qquad W = \sum_f w_f
$$

将 $a_k^*(\mathbf{x})$ 代回残差平方和，直接消除全部 5 个属性未知数，仅留一个等效的 $3\times 3$ 位置二次型：

$$
\mathbf{Q}_{\text{total}} = \mathbf{Q}_{\text{geom}} + \sum_{k=1}^{5}\left(\sum_f w_f \mathbf{h}_{f,k}\mathbf{h}_{f,k}^T - \frac{1}{W} \mathbf{G}_k \mathbf{G}_k^T\right)
$$

3. **Tikhonov 正则化与局部有向体积守恒约束**：设边中点 $\mathbf{m} = \frac{1}{2}(\mathbf{a}+\mathbf{b})$、梯度 $\nabla = \mathbf{H}\mathbf{m} + \mathbf{b}$、正则化 Hessian $\mathbf{M} = \mathbf{H} + \varepsilon \mathbf{I}$，其中 $\varepsilon = \max(\operatorname{tr}(\mathbf{H}), 1) \cdot 10^{-8}$。无约束极小解为 $\mathbf{x}^* = \mathbf{m} - \mathbf{M}^{-1}\nabla$。进一步，一环（one-ring）关于 $\mathbf{m}$ 的 6 倍有向体积线性约束为 $\mathbf{n}_V^T (\mathbf{x} - \mathbf{m}) = V_{\text{target}}$，由拉格朗日乘子法得到体积守恒候选解：

$$
\mathbf{x}^*_{\text{vol}} = \mathbf{x}^* + \mathbf{d} \cdot \frac{V_{\text{target}} - \mathbf{n}_V^T (\mathbf{x}^* - \mathbf{m})}{\mathbf{d}^T \mathbf{n}_V}, \qquad \mathbf{d} = \mathbf{M}^{-1}\mathbf{n}_V
$$

求解器依次检验 $[\mathbf{x}^*_{\text{vol}},\; \mathbf{x}^*,\; \mathbf{x}^*_{\text{edge}},\; \mathbf{m}]$ 四个候选位置，必须通过 `EdgeRing::accepts` 的全部几何与拓扑护栏：公共邻点 $=2$ 且删除面 $=2$（防非流形与四面体退化）、新面法线不翻转且与原面点积 $\ge 0.5 + 0.3\cdot\text{priority}$、UV 朝向不翻转、以及一环总面积变化满足 $|A_{\text{after}} - A_{\text{before}}| \le 0.12 A_{\text{before}}$。组间边界顶点与开放/接缝边被硬锁定（`locked`），保证相邻 Cluster Group 间 100% 无缝衔接。

### 3.2 SGGX 各向异性微表面椭球分布与多光线体素化

`sggx.rs` 与 `dag_bvh/voxelize.rs` 完整实现了 Heitz et al. (2015) / UE 5.7 的微薄片（Microflake）SGGX 分布模型：

1. **对称二阶协方差张量与投影面积**：在单个体素单元内，累积 $K$ 次光线命中的单位法线 $\mathbf{n}_i$，构造对称半正定 $3\times 3$ 矩阵（存储 6 个独立分量 `xx, yy, zz, xy, xz, yz`）：

$$
\mathbf{S} = \frac{1}{N_{\text{rays}}} \sum_{i=1}^{K} \mathbf{n}_i \mathbf{n}_i^T
$$

SGGX 椭球微表面法线分布函数 $D(\boldsymbol{\omega}_m)$ 及其沿任意单位观察方向 $\boldsymbol{\omega}$ 的精确投影面积 $\sigma(\boldsymbol{\omega})$ 分别为：

$$
D(\boldsymbol{\omega}_m) = \frac{1}{\pi \sqrt{\det(\mathbf{S})}\, \left(\boldsymbol{\omega}_m^T \mathbf{S}^{-1} \boldsymbol{\omega}_m\right)^2}, \qquad \sigma(\boldsymbol{\omega}) = \sqrt{\max\!\left(0,\; \boldsymbol{\omega}^T \mathbf{S} \boldsymbol{\omega}\right)}
$$

2. **16 步双精度循环 Jacobi 特征分解与各向同性拟合**（[`sggx.rs`](../../crates/engine-assets/src/sggx.rs)）：对 $\mathbf{S}$ 执行至多 16 轮最大非对角元消零（阈值 $|a_{pq}| < 10^{-10}$ 提前终止），分解得 $\mathbf{S} = \mathbf{V}\operatorname{diag}(\lambda_0, \lambda_1, \lambda_2)\mathbf{V}^T$ 及半轴长度 $s_k = \sqrt{|\lambda_k|}$。`fit_isotropic()` 选取比值 $\min(s_{k_0}, s_{k_1}) / \max(s_{k_0}, s_{k_1})$ 最大的特征轴对合并为赤道面：

$$
\alpha_{xy} = \frac{s_{k_0} + s_{k_1}}{2}, \qquad \alpha_z = s_{k_2}, \qquad \mathbf{c}_{\text{axis}} = \pm \mathbf{v}_{k_2}
$$

并通过半球平均法线 $\bar{\mathbf{n}}$ 消解特征向量符号歧义（若 $\mathbf{c}_{\text{axis}}\cdot\bar{\mathbf{n}} < 0$ 则取反）。随后将二维形态压缩编码为单个标量 `ndf_alpha` $\in [0.01, 0.99]$ 存入 `GpuVoxelCell::packed_normal[31:24]`：

$$
\text{code}(\alpha_{xy}, \alpha_z) = \begin{cases}
1 - \dfrac{\alpha_z}{2\alpha_{xy}}, & \alpha_{xy} > \alpha_z \;\;(\to 1.0 \text{ 圆柱针叶纤维}), \\[6pt]
\dfrac{\alpha_{xy}}{2\alpha_z}, & \alpha_{xy} \le \alpha_z \;\;(\to 0.0 \text{ 扁平叶片平面},\; 0.5 \text{ 各向同性球})
\end{cases}
$$

3. **4D R-序列盒截断 16 光线追踪与 `CoverageHeap` 迁移**：
   - 先用 Akenine-Möller 13 轴分离轴测试（SAT：`tri_intersects_box`）收集与三角组严格相交的候选格，消除斜向针叶周围的空包围盒光晕。
   - 对每个候选体素格，使用 4 维低差异 $R_4$ 序列常数 $\boldsymbol{\alpha}_4 = (0.8566749,\, 0.73389184,\, 0.6287067,\, 0.5385972)$ 生成 $N_{\text{rays}} = 16$ 条各向同性均匀圆盘光线（圆盘半径 $R = \frac{\sqrt{3}}{2}\cdot\text{vs}$），严格截断于盒内 $[-0.5\,\text{vs}, +0.5\,\text{vs}]^3$，并在 3D CSR `MeshRayGrid` 上通过 Amanatides-Woo DDA + 双面 Möller-Trumbore 相交直接追踪原始 LOD-0 三角形（粗父层级同样直追 LOD-0，杜绝多级体素膨胀）。
   - 依据 Crofton 公式计算精确覆盖率 $c = K / N_{\text{rays}}$，使用最小堆 `CoverageHeap` 迭代移除最低覆盖体素直至体素数降至 $\min(N_{\text{target}}, \max(1, \lfloor \sum c \rfloor))$。被移除体素保留于 `extra_voxels` 供更粗层级使用，同时按投影面积权重 $w_j = \sigma_{\text{removed}}(\mathbf{d}_j) / \sum_m \sigma_{\text{removed}}(\mathbf{d}_m)$ 向 26 邻域中已存在的体素执行无序混合（over/under 平均）迁移：

$$
c_{\text{src}} = w_j \cdot c_{\text{rem}}, \qquad b_{\text{src}} = 1 - \frac{1}{2} c_{\text{dst}}, \qquad b_{\text{dst}} = 1 - \frac{1}{2} c_{\text{src}}
$$

$$
\mathbf{S}_{\text{dst}}' = b_{\text{dst}} \mathbf{S}_{\text{dst}} + (b_{\text{src}} w_j)\mathbf{S}_{\text{rem}}, \qquad c_{\text{dst}}' = c_{\text{src}} + c_{\text{dst}} - c_{\text{src}} c_{\text{dst}}
$$

   UV 采用概率离散继承（仅当 $c_{\text{src}} b_{\text{src}} > \text{denom}\cdot u$ 时替换，绝不跨不连通 UV 岛求均值）。最终按欧几里得商 `div_euclid(4)` 聚合为 `4×4×4` 稀疏体素砖，64 位占用掩码经 `occ.reverse_bits()` 存储，支持着色器单次移位符号位测试 `int64(rev64 << idx) < 0`。

### 3.3 3D Morton 空间排序、8-Way BVH、`.ndag` v12 分页与 `FixupChunk`

1. **30 位 3D Morton 编码**（[`dag_bvh.rs`](../../crates/engine-assets/src/dag_bvh.rs)）：将包围盒内归一化坐标 $\mathbf{q} = \lfloor \operatorname{clamp}((\mathbf{p}-\mathbf{p}_{\min})\oslash\mathbf{e}, 0, 1)\cdot 1023 \rfloor \in [0, 1023]^3$ 的三个 10 位整数经 4 次位扩散（`expand_bits_10`）交错为 30 位 Z-order 空间曲线键：

$$
\operatorname{Morton3D}(q_x, q_y, q_z) = \sum_{b=0}^{9} \left( q_{x,b}\, 2^{3b} + q_{y,b}\, 2^{3b+1} + q_{z,b}\, 2^{3b+2} \right)
$$

2. **Meshlet 双图构建与 Kernighan-Lin 均衡组二分**（[`partition.rs`](../../crates/engine-assets/src/dag_bvh/partition.rs)）：
   - Meshlet 划分以 Morton 序取种子三角形，沿共享边前沿优先选择 `(共享边数 links, -新增顶点数, -距种子平方距离)` 最优的三角形，严守 `MAX_MESHLET_VERTS = 128` 与 `MAX_MESHLET_TRIS = 128`。
   - Cluster 分组（无蒙皮上限 16 簇/组，蒙皮上限 8 簇/组；体素簇上限 4 簇/组）构建加权邻接图：跨越上一级组边界的边赋权 $16$、同胞边赋权 $12$、Morton 相邻边赋权 $1$，通过递归二分与最多 4 轮 Kernighan-Lin 边界交换（当 $g_i + g_j > 2 w_{ij}$ 时互换两侧节点）最小化割边，在下一级 QEM 简化中自动打散前一级被锁定的旧边界。

3. **8-Way SAH 平衡 BVH 与 `frontier` 位掩码**（[`hierarchy.rs`](../../crates/engine-assets/src/dag_bvh/hierarchy.rs)）：
   - 根节点（`level = 0`）优先按 LOD 分带隔离（将 `parent_error = ∞` 的根切面单独归入带 7，避免无限误差污染可细化子树）。
   - 子树以固定槽容量 $C = 8^{\lceil \log_8 n \rceil - 1}$ 约束三轴连续划分位置 $k \in [\max(l, n - r C),\, \min(l C, n - r)]$，最小化表面积启发式（SAH）：

$$
\operatorname{SAH}(k) = A_{\text{half}}(\text{Box}_{[0,k)}) \cdot k + A_{\text{half}}(\text{Box}_{[k,n)}) \cdot (n - k)
$$

   - 每个内部节点计算 4 字节 `frontier` 掩码：`[7:0] starts | [15:8] valid_lanes | [23:16] expand | [31:24] active`，使 GPU 8-lane 普通任务可零代价将小内部子节点直接展开到空闲 lane，同时支持 64-lane 深度扩展遍历。

4. **`.ndag` v12 64/128 KiB 无环分页与 `FixupChunk` 水密修补**（[`dag_paging/pack.rs`](../../crates/engine-assets/src/dag_paging/pack.rs)）：
   - 编译期 `const _` 静态断言：最大合法无蒙皮组（16 簇）、蒙皮组（8 簇）和体素组（4 簇）打包后字节数均严格 $\le \text{ROOT\_PAGE\_BYTES} = 64\text{ KiB}$，确保任何退化保留的切面均可原子装入单页。
   - 若整个资产可装入单张 64 KiB 根页则零流式开销；否则将全部根切面组（`parent_error == ∞`）装入常驻 64 KiB 根页，将非根组严格按 `(lod_level DESC, Morton3D ASC)` 排序并装入 128 KiB 流式页。由于父组 `lod_level` 严格大于子组，数学上必然保证对任意 DAG 有向边：

$$
\text{page}(\text{parent\_group}) \le \text{page}(\text{child\_group})
$$

   - 所有跨页父簇初始置位 `MESHLET_FLAG_STREAMING_LEAF` 并在 `flags[31:16]` 写入目标子页号；安装流式页 $p$ 时执行 `FixupChunk`，原子写入该页组的 `resident_page_cluster` 并清除所有 `ParentFixup` 中父簇的 `STREAMING_LEAF` 位；驱逐页 $p$ 时反向重置为 `PHYS_PAGE_INVALID` 并恢复父簇 `STREAMING_LEAF` 位，保证任意子集驻留状态下从根切面到活跃叶子的每一条 DAG 路径均精确命中唯一活跃簇（100% 水密）。
   - **磁盘编解码优化**（[`codec.rs`](../../crates/engine-assets/src/dag_paging/codec.rs)）：对三角形局部索引流（每三角形 3 个 `u8` + 1 个零填充字节）先剥离零字节再进行独立 `lz4_flex` 块压缩，解码时直接在目标上传缓冲区尾部反向原地展开回 4 字节对齐，单次分配且防恶意长度越界。
   - **软件光栅化工作量估计**（[`raster.rs`](../../crates/engine-assets/src/dag_paging/raster.rs)）：对三角簇复用 `flags[15:2]`（14 位），结合随机三维朝向下长度为 $l$ 的线段期望投影包围盒面积 $\frac{2 l^2}{3\pi}$ 与三角形平均投影面积 $\frac{1}{2}A_\Delta$ 计算均方根（RMS）并按簇直径平方归一化：

$$
s_i = \frac{2 l_{\max, i}^2}{3\pi} + \frac{1}{2} A_{\Delta, i}, \qquad w_{\text{norm}} = \frac{\sqrt{\frac{1}{M}\sum_{i=1}^{M} s_i^2}}{4 R_{\text{cluster}}^2}
$$

### 3.4 BC5 双通道端点插值、BC7 Mode 6 量化与解码态覆盖校准

1. **BC5（RGTC2）法线块压缩**（[`bcn/encode.rs`](../../crates/engine-assets/src/bcn/encode.rs)）：对 $4\times 4$ 像素块的 R、G 通道分别编码为两个 8 字节 BC4 块（合计 16 B）。取通道极值 $a_0 = \max_p v_p$、$a_1 = \min_p v_p$；当 $a_0 > a_1$ 时触发 Khronos 8 级全线性插值调色板：

$$
P_0 = a_0, \qquad P_1 = a_1, \qquad P_i = \left\lfloor \frac{(8-i)a_0 + (i-1)a_1 + 3}{7} \right\rfloor \quad (i = 2, \dots, 7)
$$

   每像素穷举最小绝对误差 $|v_p - P_i|$ 得 3 位索引，16 个像素打包为 48 位小端整数。

2. **BC7 Mode 6（16 B / 4×4 RGBA）编码**（[`bcn/encode.rs`](../../crates/engine-assets/src/bcn/encode.rs)）：采用 1 子集、双 7-bit RGBA 端点 + 独立 1-bit p-bit（有效恢复 8-bit 精度）+ 4-bit 索引（锚点像素 0 为 3-bit）：
   - **主轴初始化**：在 4D RGBA 空间计算 $4\times 4$ 协方差矩阵 $\boldsymbol{\Sigma} = \sum_{i=0}^{15} (\mathbf{x}_i - \bar{\mathbf{x}})(\mathbf{x}_i - \bar{\mathbf{x}})^T$，执行 3 步幂迭代提取主方向 $\mathbf{u}$，沿 $\mathbf{u}$ 投影取极值像素作为初始端点 $(\mathbf{e}_0, \mathbf{e}_1)$。
   - **闭式最小二乘端点精炼**：将 16 像素投影量化为初始 4-bit 索引，查 Khronos 权重表 $w_i = W_4[\text{idx}_i] / 64$（$W_4 = [0, 4, 9, 13, 17, 21, 26, 30, 34, 38, 43, 47, 51, 55, 60, 64]$），令 $a_i = 1 - w_i$，解 $2\times 2$ 正规方程极小化 $\sum_i \|a_i \mathbf{e}_0 + w_i \mathbf{e}_1 - \mathbf{x}_i\|^2$：

$$
\begin{pmatrix} \sum a_i^2 & \sum a_i w_i \\ \sum a_i w_i & \sum w_i^2 \end{pmatrix} \begin{pmatrix} \mathbf{e}_0 \\ \mathbf{e}_1 \end{pmatrix} = \begin{pmatrix} \sum a_i \mathbf{x}_i \\ \sum w_i \mathbf{x}_i \end{pmatrix}
$$

   - **联合 p-bit 量化与锚点规范化**：对每个端点分别尝试 $p \in \{0, 1\}$，令 $q_c = \operatorname{clamp}(\operatorname{round}((e_c - p)/2), 0, 127)$，重构值 $\hat{e}_c = 2 q_c + p$，选 4 通道总平方误差更小的 $p$；再构建 16 级调色板 $\mathbf{P}_k = ((64 - W_4[k])\hat{\mathbf{e}}_0 + W_4[k]\hat{\mathbf{e}}_1 + 32) \gg 6$ 为每像素选最小欧氏误差索引。若 `idx[0] >= 8`，交换端点与 p-bit 并将全部索引取反 $\text{idx}_i \leftarrow 15 - \text{idx}_i$ 以满足 Mode 6 锚点最高位必为 0 的硬件解码规范。

3. **奇尺寸面积守恒 Mip、法线色散方差与 Cutout 解码校准**（[`bcn/mip.rs`](../../crates/engine-assets/src/bcn/mip.rs)、[`bcn/coverage.rs`](../../crates/engine-assets/src/bcn/coverage.rs)）：
   - 当源维度为奇数 $W = 2w + 1$ 时，第 $i$ 个输出纹素精确覆盖源区间 $[2i + i/w,\, 2i + 2 + (i+1)/w)$，三点滤波核权重为 $\bigl(\frac{w-i}{W},\; \frac{w}{W},\; \frac{i+1}{W}\bigr)$，保证线性空间能量严格守恒。
   - 法线图降采样时保留上一层平均向量长度 $l_p \in [0, 1]$，加权求均值后按 Toksvig 关系将丢失的高频法线色散转化为有效粗糙度平方增量并量化存入 `response[mip]`：

$$
\bar{r} = \frac{1}{N}\sum_{p} \|\bar{\mathbf{n}}_p\|, \qquad \sigma_{\text{normal}}^2 = \operatorname{clamp}\!\left(\frac{1 - \bar{r}}{\max(\bar{r}, 10^{-6})},\; 0,\; 1\right)
$$

   - 对 `TextureUsage::Cutout(threshold)`，直接解码已压缩的 BC7 块构建每级 Mip 的 Alpha 256-bin 直方图 $H[a]$，通过 20 步二分求解中心阈值 $c^*$ 使得着色器 8 码平滑过渡窗的期望存活率严格匹配 Mip 0 原始覆盖率 $f_0$：

$$
\sum_{a=0}^{255} H[a]\cdot \operatorname{clamp}\!\left(0.5 + \frac{a - c^*}{8},\; 0,\; 1\right) = f_0 \sum_{a=0}^{255} H[a]
$$

### 3.5 八面体法线 `snorm16x2` 编码与 `quantize_weights_u8` 最大余额法

1. **八面体等面积法线编码**（[`types.rs`](../../crates/engine-assets/src/types.rs)）：对单位法线 $\mathbf{v} = (v_x, v_y, v_z)$ 先投影至 $L_1$ 单位八面体，若 $v_z < 0$ 则沿对角线将下半球折叠至正方形四角：

$$
(o_x, o_y) = \frac{(v_x, v_y)}{\max(|v_x| + |v_y| + |v_z|,\; 10^{-6})}
$$

$$
(o_x', o_y') = \begin{cases}
(o_x,\; o_y), & v_z \ge 0, \\[4pt]
\bigl((1 - |o_y|)\operatorname{sgn}(o_x),\; (1 - |o_x|)\operatorname{sgn}(o_y)\bigr), & v_z < 0
\end{cases}
$$

随后量化为双 16 位有符号整数 $i_x = \operatorname{round}(\operatorname{clamp}(o_x', -1, 1)\cdot 32767)$ 并打包为 `u32`（`GpuVertex` 仅 24 B）。

2. **4 骨骼权重的严格和 255 最大余额法**（[`sggx.rs`](../../crates/engine-assets/src/sggx.rs)）：对非负权重 $w_0, \dots, w_3$（若总和 $S \le 10^{-6}$ 返回 `[255, 0, 0, 0]`），计算精确浮点份额 $s_i = 255 \cdot w_i / S$，拆分为下取整部分 $q_i = \lfloor s_i \rfloor$ 与小数余额 $r_i = s_i - q_i$。若 $\sum q_i < 255$，迭代选取当前最大余额 $r_i$（且 $q_i < 255$）的槽位令 $q_i \leftarrow q_i + 1$ 并置 $r_i = -1$，直到严格满足 $\sum_{i=0}^{3} q_i = 255$（若超额则按最小余额扣减），在 $L_\infty$ 与 $L_2$ 意义下最小化量化舍入误差，杜绝蒙皮顶点缩放漂移。

---

## 4. 运行时逻辑与执行流程

### 4.1 离线/按需几何与纹理烘焙及元数据打开流水线

```mermaid
flowchart TD
    Mesh["MeshAsset (位置 / 法线 / UV / 蒙皮 / MeshFlags / BakeSurface)"] --> Hash["compute_paged_dag_hash (FNV-1a)"]
    Hash --> CacheCheck{"缓存命中 dag_<hash16>.ndag ?"}
    CacheCheck -->|"是"| MetaLoad["PagedDagMetadata::load_from_file() (仅读 80B 头 + BVH/Groups + 64 KiB 根页)"]
    CacheCheck -->|"否"| Bake["bake_mesh_dag_bvh() (Morton Meshlet -> KL 分组 -> QEM vs SGGX 体素化 -> BVH8)"]
    Bake --> Pack["pack_dag_into_pages() (64 KiB 根页 + 128 KiB 流式页 + FixupChunk)"]
    Pack --> Publish["cache::publish() (同目录 NamedTempFile + 原子 rename)"]
    Publish --> MetaLoad

    Tex["TextureAsset (RGBA8 / sRGB / TextureUsage)"] --> TexHash["SHA-256 128-bit 指纹"]
    TexHash --> VtexCheck{"命中 vtex_<key32>.vtex ?"}
    VtexCheck -->|"是"| VtexOpen["archive::open() (仅读目录 + 根瓦片, audit=true 时校验全块)"]
    VtexCheck -->|"否"| Mip["mip::build() (奇偶面积守恒 + 法线色散方差)"]
    Mip --> Encode["std::thread::scope 并行 BC5/BC7 编码 (136² 边界瓦片或直传 Mip)"]
    Encode --> Calib["Cutout 时 coverage::calibrate() 解码直方图二分"]
    Calib --> VtexSave["archive::save() (独立 LZ4 + CRC32 + 原子发布)"]
    VtexSave --> VtexOpen
```

### 4.2 `.ndag` v12 流式页装卸与 `FixupChunk` 拓扑状态机

```mermaid
stateDiagram-v2
    [*] --> RootOnly: "加载 PagedDagMetadata (仅 Root Pages 驻留)"
    RootOnly --> StreamingInstall: "IO 线程按 bulk_offset 读取 + CRC32 + decode_streaming_page_blob"
    StreamingInstall --> ParentCheck: "验证 page_dependencies (所有 dep_page < p 已驻留)"
    ParentCheck --> Installed: "上传 128 KiB 页 -> 写 resident_page_cluster -> 清除父簇 STREAMING_LEAF"
    Installed --> Evicting: "VRAM LRU 回收 (要求无更细子页依赖 p)"
    Evicting --> RootOnly: "置 resident_page_cluster = PHYS_PAGE_INVALID -> 恢复父簇 STREAMING_LEAF"
```

### 4.3 线程归属与并发发布安全

- **`AssetRegistry`**：全线程安全（`Send + Sync`），外部按 `Arc<AssetRegistry>` 共享。读访问仅持有外层与内层 `RwLock` 读锁；写操作先更新 `TypedStorage<T>` 再推进 4096 槽环形 `journal`，最后以 `Release` 序递增 `revision`，与 `changes_since` 的 `Acquire` 读配对。
- **并发烘焙防撕裂（`cache::publish`）**：多个进程或并发加载器同时烘焙同一内容哈希时，均写入同目录私密 `NamedTempFile`，仅在完整刷盘后通过单次 `persist()`（原子 rename）切换目标路径，失败则自动清理临时文件，永不向读者暴露半截 `.ndag` 或 `.vtex` 档案。
- **多线程纹理编码**：`bcn.rs` 对大型 SVT 瓦片金字塔通过 `std::thread::scope` 将瓦片均匀切分到 `available_parallelism()` 线程并行压缩，无全局线程池依赖。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 上游输入与下游消费者

- **上游依赖**：仅依赖 `engine-core`（`AssetHandle`、`AssetId`、`UntypedAssetRef`、`fnv1a_64_extend`、`FNV1A_64_OFFSET`、`splitmix64`）；第三方库为 `anyhow`、`bytemuck`、`crc32fast`、`lz4_flex`、`glam`、`gltf`、`image`、`serde`、`serde_json`、`sha2`、`tempfile`。
- **下游消费矩阵**：
  - `engine-procgen`：生成程序化 `MeshAsset`、`TextureAsset`、`MaterialAsset` 与 `NaniteAssemblyAsset`。
  - `engine-physics`：消费 `PhysicsProxyAsset` / `ColliderShape` 构建刚体与静态地形碰撞体。
  - `engine-uaf`：消费 `SkeletonAsset` 进行骨骼层次求值与动画重定向。
  - `engine-render-core` 与 `render-material`：消费 `PagedDagMetadata`、`GpuClusterAsset`、`FixupChunk`、`CompressedTexture`、`SvtTiledData`、`SurfaceProgram`、`MaterialKey` 与 `GpuWorldSurfaceParams`。
  - `engine-runtime`、`scene-afterlight`、`scene-kovir`、`citadel-studio`：管理 `AssetRegistry`、导入 glTF 场景与触发烘焙缓存。

### CI 依赖边界（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

- `engine-assets` 严禁依赖任何 `scene-*`、`engine-rhi*`、`engine-render-core` 或 `engine-world`：所有几何/材质分类均由显式位标志（`MeshFlags`、`MaterialFlags`、`ShadingModel`）与不可变 `BakeSurface` 驱动，禁止任何场景字符串启发式。
- `engine-render-core` 和着色器（`shaders/common.slang`）与 `engine-assets` 之间通过编译期 `assert!(size_of::<...>() == ...)` 强制锁定全部 `#[repr(C)]` POD 结构体字节大小与位域定义。

---

## 6. 验证命令与测试覆盖

### 验证命令

```powershell
# 运行 engine-assets 全部单元测试（涵盖 QEM、SGGX、BVH8、NDAG v12、BC5/BC7、VTEX v5、MaterialGraph 等）
cargo test -p engine-assets

# 运行模块依赖边界检查
cargo test -p engine-runtime --test module_boundaries
```

### 单元测试覆盖清单

| 测试模块 | 代表性测试用例 | 验证目标 |
| --- | --- | --- |
| [`registry.rs`](../../crates/engine-assets/src/registry.rs) | `asset_changes_are_typed_bounded_and_repeatable` | 4096 槽有界变更日志、同键跨类型区分与溢出回退重建信号 |
| [`cache.rs`](../../crates/engine-assets/src/cache.rs) | `failed_and_overlapping_cooks_never_expose_an_incomplete_archive` | 并发重叠烘焙与中途失败时保留旧/新完整档案且无残留临时文件 |
| [`sggx.rs`](../../crates/engine-assets/src/sggx.rs) | `sggx_fits_flat_plane_isotropic_sphere_and_fiber_accurately`、`quantize_weights_sums_strictly_to_255` | 平面/球/纤维 SGGX 拟合与编码、4 权重严格和 255 量化 |
| [`coverage.rs`](../../crates/engine-assets/src/coverage.rs) | `joint_depth_sees_half_the_emitter_and_preserves_the_reverse_side` | 26 方向正交深度缓冲遮挡比例与非法材质/位移拦截 |
| [`dag_bvh/qem.rs`](../../crates/engine-assets/src/dag_bvh/qem.rs) | `a_short_bevel_does_not_bend_the_shading_of_a_flat_panel`、`a_free_plane_reconstructs_uv_and_preserves_all_edges_and_skin` | 平面斜角法线保护、延迟重定价保朝向与自由顶点 UV/蒙皮重构 |
| [`dag_bvh/partition.rs`](../../crates/engine-assets/src/dag_bvh/partition.rs) | `every_authored_face_survives_even_on_nonmanifold_and_disconnected_islands`、`balanced_partition_exchanges_crossing_edges` | 非流形/孤岛网格面守恒、邻接优先于同 Morton 码与 KL 跨边交换 |
| [`dag_bvh/hierarchy.rs`](../../crates/engine-assets/src/dag_bvh/hierarchy.rs) | `area_partition_separates_layers_on_a_short_axis`、`all_frontiers_preserve_the_same_cut_and_nested_bounds` | SAH 短轴分层与 3 种 `frontier` 遍历模式均精确覆盖全部叶子且嵌套包围严格成立 |
| [`dag_bvh/surface.rs`](../../crates/engine-assets/src/dag_bvh/surface.rs) | `translated_patch_bound_is_tight_in_both_directions`、`flat_retriangulation_is_tight_but_a_filled_opening_is_rejected` | 双向 Hausdorff 距离紧上界与封闭空洞拦截 |
| [`dag_bvh/quality.rs`](../../crates/engine-assets/src/dag_bvh/quality.rs) | `luminous_cut_retains_area_flux_and_direction_distribution` | 自发光球体简化后红光通量比与投影轮廓误差满足质量门槛 |
| [`dag_bvh/tests.rs`](../../crates/engine-assets/src/dag_bvh/tests.rs) | `unified_mixed_tri_voxel_dag_sggx_and_nanite_skinning_are_strictly_monotonic`、`material_response_cannot_bias_cluster_selection` | 混合三角/体素 DAG 误差严格单调性、确定性权重序与材质无偏性 |
| [`dag_paging/codec.rs`](../../crates/engine-assets/src/dag_paging/codec.rs) | `triangles_keep_padding_and_adjacent_streams_even_at_odd_file_offsets`、`reject_malformed_ranges_and_unbounded_decode_before_allocation` | LZ4 索引压缩无损回环与畸形页头/越界长度预分配前拦截 |
| [`dag_paging/raster.rs`](../../crates/engine-assets/src/dag_paging/raster.rs) | `hints_distinguish_slivers_and_are_scale_invariant` | 细长条与宽三角工作量排序及尺度不变性 |
| [`dag_paging/tests.rs`](../../crates/engine-assets/src/dag_paging/tests.rs) | `generated_vertices_keep_their_skin_and_attributes_in_every_page`、`paged_ndag_v12_fixup_chunk_and_watertight_residency_invariants` | 64/128 KiB 大小约束、无环依赖、`.ndag` 磁盘按偏移流式读取及全路径水密装卸形式化检验 |
| [`bcn/tests.rs`](../../crates/engine-assets/src/bcn/tests.rs) | `bc7_mode6_roundtrip_high_psnr_and_anchor_swap`、`bc5_normal_roundtrip_accurate`、`odd_mips_cover_the_full_image_in_linear_space`、`svt_tiled_pyramid_and_border_wrap` | BC7 Mode 6（PSNR $>42\text{ dB}$ + 锚点交换）、BC5 精度、奇尺寸线性守恒与 136² SVT 金字塔 |
| [`bcn/mip.rs`](../../crates/engine-assets/src/bcn/mip.rs) | `variance_precedes_normalization_and_survives_later_levels`、`cutoff_family_tracks_alpha_multiplier_and_visibility_program` | 法线色散方差跨层保留与材质图 Cutout 阈值推导 |
| [`bcn/coverage.rs`](../../crates/engine-assets/src/bcn/coverage.rs) | `uniform_mip_preserves_coverage_after_quantization` | 25% 棋盘格 Alpha 量化后全级 Mip 存活率校准精度 $< 0.001$ |
| [`bcn/archive/tests.rs`](../../crates/engine-assets/src/bcn/archive/tests.rs) | `warm_and_fresh_cooks_keep_only_the_root_and_read_every_tile_exactly`、`repair_bad_headers_roots_and_detail_blocks_at_their_validation_boundary` | VTEX v5 仅驻留根瓦片启动字节、单瓦片精准读出与损坏自愈 |
