# `engine-assets` — 资产注册、几何分页与材质归档

- **Crate 路径**　[`crates/engine-assets`](../../crates/engine-assets/Cargo.toml)
- **实现入口**　[registry.rs](../../crates/engine-assets/src/registry.rs) · [dag_paging.rs](../../crates/engine-assets/src/dag_paging.rs) · [bcn.rs](../../crates/engine-assets/src/bcn.rs) · [material_graph.rs](../../crates/engine-assets/src/material_graph.rs)

## 职责与边界

导入器把源文件转换成网格、材质和纹理，注册表给 CPU 读者提供类型化句柄。这里约定几何和纹理的磁盘表示。驻留决策和 GPU 槽分配交给渲染内核。

预览只共享遥测中的类型，不创建图形设备，也不依赖 ECS。

## 数据流与生命周期

[gltf_dependencies](../../crates/engine-assets/src/gltf_loader.rs)让工作台导入和游戏发布共用同一份相对 URI 规则。JSON 和 GLB 的外部图像与缓冲区都要收集，内嵌数据跳过，解码后拒绝上级路径和外部协议。调用方继续核对文件的规范路径和真实根目录。

[项目资源加载](../../crates/engine-sim/src/scene/project.rs)将模型交给 `load_gltf_scene`，独立图片交给 `load_image_texture`。[glTF 纹理导入器](../../crates/engine-assets/src/gltf_loader/assets.rs)接管解码后的像素，按通道宽度、图像尺寸和实收字节检查整个批次，完成转换后再发布纹理句柄。某张图像出错时会报告模型路径和图像序号，该批未发布的像素随返回释放。

RGBA8 图像沿用解码器交出的缓冲，Alpha 小于 250 的像素会参与材质遮罩判定。glTF 的 R8 扩展成灰度，RG8 保留红绿通道、蓝色补零，RGB8 保留原色，这三类都补不透明 Alpha。glTF 高位深图像沿用白色回退并记录来源，独立图片继续使用图像库的 RGBA8 转换。两条路径的高位深处理有差异。

源数据经过规范化、内容键计算、派生物构建和归档校验后才能发布。重载要更新对应类型的版本，消费端据此重做映射。相同图像作为颜色或法线时有不同采样语义。

### 已烘焙的 HLOD 网格

`AssetRegistry::lease_streamed_mesh` 为匿名远景代理返回 `Arc<StreamedMeshLease>`。相同内容的并存场景共享发布，冲突内容拒绝覆盖。普通热替换使旧租约失效。最后一份所有权退出后只移除仍匹配的匿名实例，推进网格变更日志。已有永久资源不会被借用者删除。`StaticFrame.archive_meshes` 覆盖可见、预热与尚在交接的网格，旧帧持有的租约可跨越场景卸载。

### 二进制格式布局

#### 顶点、网格与材质模型

`GpuVertex`（24 B）、`GpuSkinVertex`（8 B，4 路 `u8` 权重经 `quantize_weights_u8` 精确求和为 `255`）与 `GpuWorldSurfaceParams`（168 B，含干地线性 RGB 调色矩阵与权重，仅作用于支持动态覆层的 RVT 调色板且先调色再叠加积雪）的完整 GPU 字节布局见[数据结构与 ABI](../data-structures-and-abi.md)。本模块核心标志与资产语义如下：

- **`MeshFlags(pub u32)`**　显式几何分类掩码：
  - `DAG_ELIGIBLE (1 << 0)`：进入统一 Cluster DAG + 8-Way BVH + Mesh Shader 管线（覆盖任意 `>= 1` 三角形网格与 `PROXY_HLOD | DAG_ELIGIBLE` 远景代理，仅排除 `WATER`）；
  - `ALLOW_VOXEL_FALLBACK (1 << 1)`：粗层级允许向 SGGX `4×4×4` 稀疏体素砖块退化；
  - `WATER (1 << 3)` / `PROXY_HLOD (1 << 4)`（远景 HLOD 代理标记）；
  - `UV_BAKED_VERTEX_ATTRS (1 << 5)`：`uv.xy` 烘焙 `(ao, surface_class)`；
  - `RETAIN_BASE_BUFFERS (1 << 6)`：在分页 NDAG 之外保留基础顶点/索引缓冲供 RVT 俯视烘焙；
  - `RELEASE_CPU_AFTER_UPLOAD (1 << 7)` / `CPU_GEOMETRY_RELEASED (1 << 8)` / `BACKFACE_CULLABLE_HINT (1 << 9)`：控制静态网格冷几何释放。渲染端仅为具磁盘归档的非体素 DAG 在 GPU 上传与静态 BLAS 构建完成后调用 `AssetRegistry::release_mesh_cpu_geometry(id, &uploaded)`；函数在锁外计算哈希与剔除提示，写锁内用 `Arc::ptr_eq` 校验当前实例，仅命名资源且身份匹配时一同发布归档元数据与精简网格（不推进变更游标）。`mesh_snapshot(id)` 在单次读锁中返回 `MeshSnapshot`（同代 `Arc<MeshAsset>` 与归档恢复记录）；`insert_with_id` 热替换保留命名来源并清除前代哈希与几何计数，未登记来源的资源保留 CPU 几何。
- **`MaterialAsset`、`MaterialFlags(u32)` 与 `ShadingModel(u16)`**
  - 内置 `ShadingModel`：`0 = PBR`, `1 = TOON`, `2 = FOLIAGE`, `3 = WATER`, `4 = EMITTER`, `5 = TERRAIN`；外部插件通过 `MaterialSchemaRegistry` 从 `FIRST_CUSTOM = 16` 起动态分配。
  - 含 8 个纹理槽（通过 `MaterialAsset::texture_slots()` 统一枚举：`albedo`, `normal`, `orm`, `uv_lut`, `detail_a/b/c`, `displacement`）、`OpticalLayers`（清漆、各向异性、`ior`、透射厚度与 Beer-Lambert 吸收）、装箱 `coverage: Option<Box<CoverageProxy>>`、可选 `Arc<SurfaceProgram>` 以及 Nanite 细分参数（`displacement_scale`, `displacement_center`, `max_tess_factor`）。
  - `MaterialKey { base, parameters, textures }` 按稳定 `AssetId` 共享底层资产并写时复制覆写；实例 `tint` 独立传递而不派生新 GPU 材质。

#### SSA 材质字节码 `SurfaceProgram`

- 上限：`MAX_NODES = 128`，`MAX_REGISTERS = 16`（1-based 寄存器 `1..=16`，`0` 表示保留对应输入默认值）。
- 段头 `words[start]`（16 B = `[u32; 4]`）：`[count, packed_outputs_u8x4, texture_mask, visibility_offset]`。定义了 `opacity` 输出时，编译器在 `words[visibility_offset..]` 额外切片出仅依赖 `Uv`、`Coverage`、`Parameter` 与常量的 **Visibility 子程序**，使阴影/裁剪无需采样漫反射与法线贴图。
- 每条指令占 `2 × [u32; 4] = 32 B`（写入寄存器 `r = i + 1`），支持 7 种算子：`0 = CONSTANT`（下一 16 B 存 4 个 `f32` 字面量）、`1 = INPUT(0..8)`、`2 = ADD`、`3 = MUL`、`4 = MIX`、`5 = CHANNEL`、`6 = SATURATE`。

#### `.ndag` v13 虚拟几何分页格式

物理段结构与 7 个共享 GPU 结构体（`GpuClusterAsset` 64 B、`GpuGeomPageHeader` 64 B、`GpuBvhNode` 64 B、`GpuPagedClusterGroup` 32 B、`GpuMeshlet` 64 B、`GpuVoxelBrick` 32 B、`GpuVoxelCell` 24 B）的字节布局见[数据结构与 ABI](../data-structures-and-abi.md)。归档头与关键位编码如下：

| 结构体 | 大小 | 归档字段（`#[repr(C)]`） |
| :--- | :---: | :--- |
| `NdagHeader` | **80 B** | `magic = *b"NDAG"`, `version = 13`, `bvh_depth`, `lod_level_count`, `root_group_start/count`, `root_max_error`, `voxel_cluster_count`, `flags`, `header_crc32`, `bvh_nodes_len`, `groups_len`, `num_root_pages`, `num_streaming_pages`, `dependencies_len`, `total_meshlets`, `metadata_and_roots_bytes: u64`, `cuts: CutStats` |
| `PageStreamingState` | **40 B** | `bulk_offset: u64`, `bulk_size`, `fixup_size`, `page_size`, `deps_start`, `deps_count: u16`, `lod_level: u8`, `flags: u8`, `page_crc32`, `cluster_count` |

[元数据读取器](../../crates/engine-assets/src/dag_paging/archive.rs)先核对头部声明的根组尾区间、页数、表长与文件长度。v13 的 `header_crc32` 从头部结束处开始，覆盖目录与根页，头部字段本身需与 BVH、组和页目录交叉验证。各表直接读入最终数组。读取器核对每页簇数、父页依赖和修订数据长度，再复用一份缓冲逐个解码根页，核对页号、组号及局部簇范围。任一检查失败都不会发布元数据。读取上限止于最后一个根页，流送页的盘上校验由[离线烘焙器](engine-baker.md)或按需读取负责。

批量构建使用 `dag_paging::MeshBake::new` 将网格的只读借用、体素策略和内容键绑定到同一项。离线烘焙按 `key()` 去重，再由该项的 `load_or_bake` 复用同一个键，外部无法替换键或源网格。[GPUScene](../../crates/engine-render-core/src/gpu_scene/upload.rs)原有的 `load_or_bake_paged_dag_metadata` 入口在有归档目录时走同一逻辑。无目录时省去哈希，直接构建内存页。

- **关键位域编码**
  - `GpuBvhNode.frontier`：`starts | valid_lanes<<8 | expand_mask<<16 | active_interior_mask<<24`；
  - `GpuPagedClusterGroup.resident_page_cluster`：`(is_root<<31) | ((phys_slot & 0x3F_FFFF)<<9) | (first_local_cluster & 0x1FF)`，`count_and_page = count_u16 | (resource_page_idx_u16 << 16)`；
  - `GpuMeshlet.flags`：`bit0 = VOXEL_BRICKS`, `bit1 = STREAMING_LEAF`, `bits[15:2] = triangle_work`, `bits[31:16] = child_resource_page_idx`；
  - `GpuVoxelBrick.rev_occ_lo/hi`：64-bit 占据掩码的 `reverse_bits()`，支持 GPU `int64(rev64 << bit) < 0` 单指令判空。
- **确定性前瞻去重与 4 B $\to$ 3 B LZ4 编解码**　[分页打包器](../../crates/engine-assets/src/dag_paging/pack/mod.rs)的 `triangle_cluster_ids` 按组顺序过滤出纯三角形簇序列（跳过体素簇），供页容量估算与最终页发射共用，使两处滑窗前瞻顶点去重对齐同一后继三角形簇。页内局部三角形字 `v0 | (v1<<8) | (v2<<16)` 的最高零字节在 `dag_paging/codec.rs` 压缩前剥离，解码时在目标页缓冲尾部原地逆向展开回 4 字节对齐布局。

#### `.vtex` v5 虚拟纹理与 BC5/BC7 格式

- **`TextureBake` 缓存契约**　`TextureBake::new(Arc<TextureAsset>, usage, allow_bc)` 固定像素版本与编码布局，`key()` 与交互路径的 128 位归档键一致，`bake(dir)` 校验全部块并报告命中或重烘焙。编码前均校验 RGBA8 数据长度。
- **烘焙期间的像素所有权**　[缩略图生成器](../../crates/engine-assets/src/bcn/mip.rs)借用完整的 RGBA8 基层，只为缩小后的各级分配像素。独立调用 `generate_rgba8_mip_chain` 仍返回可独立修改的数组，并将短输入缺少的字节补为 255。资产加载与离线烘焙会在进入该步骤前拒绝短输入。
- **临时缓冲**　[纹理烘焙](../../crates/engine-assets/src/bcn/cook.rs)按预定偏移直接写入完整 mip 链或瓦片。BC5 和 BC7 每个编码任务只保留一个环绕边框缓冲，RGBA8 直接填充目标。所有缩略级源像素在覆盖率校准与存盘前释放。[归档审计](../../crates/engine-assets/src/bcn/archive.rs)对原始块核对长度和 CRC，对压缩块还要核对 LZ4 实际展开长度。每份归档共用一份细节瓦片解压缓冲，审计结束即释放。
- **SVT 瓦片与归档布局**　任一维 `> 128` 且非 `LutPalette` 的贴图自动切分为 SVT 金字塔（上限 `16,384 × 16,384`）：逻辑内尺寸 `SVT_TILE_INNER = 128`，四边各加 `SVT_TILE_BORDER = 4` 环绕边框，物理步长 `SVT_TILE_STRIDE = 136`（BC5/BC7 为 `34 × 34` 块 = **18,496 B/瓦片**；RGBA8 为 **73,984 B/瓦片**）。76 B `Header` 布局见[数据结构与 ABI](../data-structures-and-abi.md)；最粗 Mip 的 Root Tile 物理置顶在 `Record[0]`，启动一次顺序读即可注册占位，细节瓦片以 16 B `TileBlock` 描述符按需异步读取。

### 公共接口契约

[ArchiveDirs](../../crates/engine-assets/src/cache.rs) 定义开发用 `baked_dag`、纹理兄弟目录 `baked_vtex` 和只写入用户侧的 `pipeline_cache` 名称。独立包沿用[发布格式](../../crates/engine-player/src/package.rs)的 `baked_dags`。先读取 `installed` 中匹配内容键的归档，再查 `writable`。未找到时按当前设备和几何策略生成。只能向 `writable` 发布。两者都为空时直接在内存构建。已安装文件的长度和哈希由[独立宿主](engine-player.md)在载入前核对，索引校验失败不可通过缓存掩盖。

- **`AssetRegistry` 双层游标协议**　写入通过 `insert_named` / `insert_with_id` 发布不可变 `Arc<T>` 并以 `Ordering::Release` 递增 `revision: AtomicU64`。消费者持值类型 `AssetCursor` 调用 `poll_changes_of::<T>(&mut cursor)` 读取类型隔离环形日志（默认容量 `16,384`），避免大批量网格导入冲刷材质或骨骼窗口。收到 `TypedAssetDelta::Overflowed` 时须执行全量回退同步。
- **资产预览与只读隔离**　`render_mesh_preview` 通过 `AssetRegistry::mesh_snapshot` 原子取得网格与恢复记录。CPU 顶点/索引已释放时按 `(AssetId, dag_hash)` 缓存或从 `.ndag` `RootPage` 重建三角面，无可用几何时在 `PreviewOutput.stats_lines` 说明原因。`PreviewCamera` 的操作仅影响预览视图，不接收 `World` 或实体变换写权限（工程引用与既有 `placements` 由[engine-sim](engine-sim.md)管理）。
- **异常纹理预览**　[Studio 预览线程](../../apps/citadel-studio/src/preview_worker.rs)调用 [render_texture_preview](../../crates/engine-assets/src/preview/mod.rs) 时，按 64 位像素数核对可读的完整 RGBA8 像素。空尺寸或数据不足时仍返回背景帧，`stats_lines` 指出声明尺寸和实收字节数。修复后同一资产 ID 的下一次请求可以正常显示。预览只读取尺寸范围内的像素，烘焙要求长度严格匹配。
- **`.ndag` 水密割集（Valid Cut）安装契约**　页分配满足拓扑单调性 $\text{page}(\text{parent}) \le \text{page}(\text{child})$。安装流式页 $p$ 前必须确认全部 `page_dependencies` 已驻留。安装时原子写入各 `GroupFixup` 的 `resident_page_cluster` 并清除父 Meshlet 的 `MESHLET_FLAG_STREAMING_LEAF` 位，驱逐时逆向恢复，防止 GPU 端出现裂缝或父子双重光栅化。
- **原子磁盘缓存发布**　离线与按需产物通过 `cache::publish` 在目标同目录写入 `NamedTempFile` 后原子 `persist` 重命名，避免暴露半写文件。

### 计算方法与适用条件

#### 1mm 焊接流形背面剔除认证（`MeshAsset::is_backface_cullable`）
将顶点量化至 $\lfloor 1000 \cdot \mathbf{p} + 0.5 \rfloor \in \mathbb{Z}^3$ 焊接去重，累计六倍有向体积 $V_6 = \sum \mathbf{p}_0 \cdot (\mathbf{p}_1 \times \mathbf{p}_2)$ 与无向边正反向半边代数和。仅当网格为严格朝上的静态地形高度场，或满足 $V_6 > 10^{-6}$ 且所有边正反向半边代数和为 $0$（闭合外向一致二维流形）时，才允许开启背面剔除。

#### 体积约束 + 5D 属性梯度消元 QEM 简化（`dag_bvh/qem.rs`）
1. **5D 仿射属性消元**　在每个三角形平面内构造缩放后的法线与 UV 5 个分量的重心仿射梯度场 $\pi_k$（权重缩放 `[0.16, 0.16, 0.16, 0.5, 0.5]`），按二倍面积 $w = \|\mathbf{e} \times \mathbf{f}\|$ 累加二次型并对未知属性均值解析消元，得到纯 $3\times 3$ 顶点位置二次型：
   $$Q_{\text{total}}(\mathbf{x}) = Q_{\text{geom}}(\mathbf{x}) + Q_{\text{fields}}(\mathbf{x}) - \frac{1}{\sum w}\sum_{k=0}^{4} G_k(\mathbf{x}) G_k(\mathbf{x})^\top$$
2. **局部有向体积守恒拉格朗日解**　以折叠边中点 $\mathbf{m}$ 为局部原点，统计一环邻接面六倍有向体积目标 $V_{\text{target}}$ 与保留面法线向量和 $\mathbf{N} = \sum (\mathbf{v}_1 \times \mathbf{v}_2)$。由无约束极小点 $\mathbf{x}^* = \mathbf{m} - M^{-1}(A\mathbf{m} + \mathbf{b})$（$M = A + \epsilon I$），一步求得体积守恒最优位置：
   $$\mathbf{x}_{\text{vol}} = \mathbf{x}^* + M^{-1}\mathbf{N}\,\frac{V_{\text{target}} - \mathbf{N}^\top(\mathbf{x}^* - \mathbf{m})}{\mathbf{N}^\top M^{-1}\mathbf{N}}$$
   并校验非退化面法线不翻转、UV 雅可比符号保持及一环总面积变化 $\le 12\%$。

#### 16 射线 4D R-Sequence 体素化与 SGGX 拟合（`voxelize.rs`, `sggx.rs`）
- 在每个 SAT 相交候选体素立方体 $[-\frac{v_s}{2}, +\frac{v_s}{2}]^3$ 内，用 4D 低差异 R-sequence 生成最多 16 条球方向与圆盘偏移射线，对原始 LOD-0 三角形的 3D CSR 网格做盒裁剪 DDA 求交，获得无偏 Crofton 覆盖率 $c = N_{\text{hit}}/N_{\text{ray}}$ 与微片法线协方差张量 $S = \frac{1}{N_{\text{ray}}}\sum \hat{\mathbf{n}}_i \hat{\mathbf{n}}_i^\top$（代表性 UV 取与均值光学矩最接近的单次真实命中 UV，不跨 UV 岛线性平均）。
- `CoverageHeap` 按最小覆盖率优先弹出体素，并以 SGGX 投影面积 $w(\hat{\boldsymbol{\omega}}) = \sqrt{\max(0, \hat{\boldsymbol{\omega}}^\top S \hat{\boldsymbol{\omega}})}$ 加权合并入 26 邻域：$c' = c_{\text{src}} + c_{\text{dst}} - c_{\text{src}} c_{\text{dst}}$。
- 对 $S$ 执行 16 步双精度 Jacobi 特征分解得半轴 $\sigma_{0,1,2} = \sqrt{|\lambda_i|}$，取最接近相等的一对均值作为赤道半径 $\alpha_{xy}$，第三轴作为极向对称轴与尺度 $\alpha_z$，编码单字节 `ndf_alpha`：
  $$\text{code} = \begin{cases} 1 - 0.5\dfrac{\alpha_z}{\alpha_{xy}}, & \alpha_{xy} > \alpha_z \quad (\text{纤维/松针} \to 1.0) \\ 0.5\dfrac{\alpha_{xy}}{\alpha_z}, & \alpha_{xy} \le \alpha_z \quad (\text{薄片} \to 0.0,\ \text{各向同性球} \to 0.5) \end{cases}$$

#### BC7 Mode 6 最小二乘编码与解码态 Alpha 覆盖率二分校准（`bcn/*`）
- **BC7 Mode 6**　对 $4\times 4$ RGBA 像素块做协方差 3 步幂迭代初始化主轴端点，分配 4-bit 权重 $w_i \in [0, 1]$（$a_i = 1 - w_i$）后解 $2\times 2$ 闭式最小二乘方程 $\det = (\sum a_i^2)(\sum w_i^2) - (\sum a_i w_i)^2$ 精化端点，搜索最优共享奇偶位 `(p0, p1)` 并若像素 0 索引 $\ge 8$ 则翻转端点确保锚点最高位为 `0`。
- **解码态 Alpha Cutout 覆盖率校准**　统计 Mip 0 原始覆盖率 $f = \#\{A \ge T\} / (WH)$。对各级缩略 Mip，直接从压缩后的 BC7 比特流解码量化 Alpha 建立 256 桶直方图 $H[0..256]$，用 20 步二分法求解与着色器 8 码宽平滑阶跃对齐的阈值中心 $c \in [-4, 259]$：
  $$\sum_{i=0}^{255} H[i] \cdot \operatorname{clamp}\!\left(0.5 + \frac{i - c}{8},\ 0,\ 1\right) = f \cdot \sum_{i=0}^{255} H[i]$$

`StaticPage::source_ids` 统一返回原始页集合。叶页返回本页，聚合页返回已验证的源页。流送交接、快照来源追踪和项目诊断共用这一口径。

## 修改与扩展

增加纹理槽时同步修改导入器、材质图、覆盖率计算、缓存键和离线烘焙。分页头、簇布局或编码有变动时更新版本，并验证旧归档被明确拒绝或迁移。

### 源码导览

```text
crates/engine-assets/src/
├── lib.rs                    # 公共 API 重导出
├── types/                    # 核心资产定义 (mod.rs, mesh.rs, material.rs, texture.rs, tests.rs)
├── registry.rs               # Asset / AssetRecord / MeshSnapshot、按类型变更环形日志与 AssetCursor
├── preview/                  # 纯 CPU 资产预览渲染器（帧缓冲/相机/网格线 + 近裁剪光栅 + PBR 着色）
│   └── mod.rs & canvas.rs & raster.rs & shading.rs & tests.rs
├── material.rs               # MaterialKey, MaterialParameters, TextureBinding, TextureSet 8 槽覆写解析
├── material_graph.rs         # OpticalLayers, MaterialGraph -> SurfaceProgram 16 寄存器 SSA 编译器与求值器
│   └── tests.rs              # SSA 常量折叠、可见性切片与边界校验测试
├── appearance.rs             # BakeSurface 材质+8 贴图 FNV-1a 指纹、双线性采样、光学条件矩与 RGB9E5 编码
├── assembly.rs               # NaniteAssemblyPart, AssemblyPartPlacement, NaniteAssemblyAsset
├── primitives.rs             # unit_cube(), uv_sphere() 程序化基础几何体
├── sggx.rs                   # Heitz 2015 TSGGX 3x3 微片法线协方差、Jacobi 特征分解与精确和 255 权重量化
├── static_page.rs            # 纯数据静态页与几何策略契约 (GeometryMode, ClusterGeometryComponent, StaticRow 72B, StaticPage/Frame/Overlap, RepresentationStats)
├── foliage.rs                # 12 骨骼植物层级风场自动蒙皮与 32 变体双帧风场矩阵调色板
├── coverage.rs               # 192x192 正交深度 26 方向双层遮挡与发光背板 CoverageProxy 烘焙
├── cache.rs                  # publish() 同目录 NamedTempFile + persist 原子缓存发布
├── gltf_loader.rs            # glTF 2.0 / GLB 场景遍历与 KHR_texture_transform 解析
│   └── assets.rs & tests.rs  # 贴图、材质、骨骼与网格原语提取注册，图像载荷与通道回归
├── bcn.rs                    # 纹理压缩与 SVT 虚拟纹理顶层接口
│   ├── archive.rs            # .vtex v5 Header、Root Tile 置顶目录、CRC32 校验与按需 LZ4 解码
│   ├── cook.rs               # TextureBake、SVT 136x136 边框瓦片多线程编码与缓存键装配
│   ├── encode.rs             # BC5 (RGTC2) 与 BC7 Mode 6 (PCA + 2x2 最小二乘端点精化) 编码器
│   ├── mip.rs                # 奇偶面积守恒盒式下采样与 Toksvig 法线方差粗糙度响应
│   └── coverage.rs           # 解码态 BC7/RGBA8 Alpha 256 桶直方图与 20 步二分覆盖率校准
├── dag_bvh.rs                # 统一三角形 + SGGX 体素 Cluster DAG 门面（重导出 engine_gpu_abi::dag_limits）
│   ├── abi.rs                # BakedMeshlet, BakedClusterDag, CutStats 与 GPU 簇/体素结构定义
│   ├── builder.rs            # bake_mesh_dag_bvh 多层 Cluster DAG 构建与分组规约流水线
│   │   └── grouping.rs & finalize.rs # 层级聚类/缝边界聚合/骨骼权重排序 & 根切口尾部分区与 BVH8 终结
│   ├── partition.rs          # Morton3D + 边邻接贪心 Meshlet 划分与带权图递归二分 Cluster Group 聚类
│   ├── qem.rs                # 体积约束 + 5D 法线/UV 仿射场消元 Garland-Heckbert 简化器
│   │   └── fit.rs & ring.rs & solver.rs & tests.rs
│   ├── ray_grid.rs           # <=64^3 3D CSR 网格、稀疏 BoneVotes 与 Amanatides-Woo DDA
│   │   └── intersect.rs      # Möller–Trumbore 射线求交与 13 轴 SAT 三角形-AABB 测试
│   ├── voxelize.rs           # 16 射线 4D R-sequence 盒裁剪体素化与候选格网收集
│   │   └── reduce.rs & bricks.rs
│   ├── reduction.rs          # 三角形简化切口与 SGGX 体素砖块切口竞争择优
│   ├── hierarchy.rs          # SAH 8-Way BVH 构建与 8/64-lane frontier 掩码编码
│   ├── projection.rs         # 7 视角 32x32 正交轮廓掩码与辐射通量对比器
│   ├── quality.rs            # 面积、法线二阶矩与材质反照率/自发光能量门控 CutError
│   └── surface.rs            # 双向 BVH + 深度 6 递归四分三角形 Hausdorff 距离上界认证器
└── dag_paging.rs             # .ndag v13 虚拟几何分页接口与 UnpackedPageTriangles (KHR 回退/预览 RootPage 解包)
    ├── pack/                 # 64 KiB Root / 128 KiB Streaming 物理页打包与 FixupChunk 生成 (mod.rs, layout.rs, emit.rs)
    ├── archive.rs            # .ndag v13 FNV-1a 内容哈希、序列化与仅元数据+Root 页打开
    ├── codec.rs              # 局部三角形索引 4B->3B 剥离 + LZ4 压缩与原地逆向展开解码
    └── raster.rs             # Meshlet 软件光栅循环工作量提示 triangle_work 估算
```

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-assets`。

[分页测试](../../crates/engine-assets/src/dag_paging/tests.rs)用真实写入器给错配的根组、BVH、页号和修订记录重算 CRC。校验和正确时仍应拒绝越界或错配的归档，恢复原数据后可重新打开。多页蒙皮网格还会逐页比对原始字节，并验证按依赖安装与逆序驱逐的割集。

[纹理归档测试](../../crates/engine-assets/src/bcn/archive/tests.rs)逐级检查直接纹理的字节与对齐填充，逐瓦片对照内存和文件结果。复用解压缓冲时，第二块即使 CRC 正确，只要展开长度短一个字节，审计也必须失败。

[图像导入测试](../../crates/engine-assets/src/gltf_loader/tests.rs)从临时 glTF 与 PNG 检查像素、采样空间、材质引用和文件来源。另将错误载荷放在合法图像之后，核对失败时注册表版本不变，修复后可复用原始 RGBA8 缓冲。

### 关联文档

- 系统总览与帧流水线：[../architecture.md](../architecture.md)
- 二进制格式与 GPU ABI 字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
- 离线批量烘焙器：[engine-baker.md](engine-baker.md)
- 渲染核心流式系统：[engine-render-core.md](engine-render-core.md)
