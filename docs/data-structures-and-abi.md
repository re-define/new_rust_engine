# 核心数据结构、二进制归档与跨语言 GPU ABI 规范（Data Structures & ABI）

本文列出 CPU 内存池、磁盘归档和 GPU 接口的布局。磁盘格式按版本和字段逐项编解码。共享着色器结构由构建期的 `size_of`、`offset_of!` 断言校验。

---

## 1. 基础句柄与空间内存池布局

### 1.1 代际标识与空间标签（`engine-core`）

| 类型 | 字节大小 | 内存布局 | 不变量与设计目的 |
| :--- | :---: | :--- | :--- |
| `EntityId` | **8 B** | `{ index: u32, generation: u32 }` | `index` O(1) 定位 `EntityRegistry` 槽位；`generation` 每次回收递增，根除悬垂引用 ABA 误命中。 |
| `AssetId` | **8 B** | `#[repr(transparent)] pub struct AssetId(pub u64)` | `0` 为 `INVALID`；由规范化资产路径经确定性 FNV-1a / SplitMix64 导出。 |
| `AssetHandle<T>` | **8 B** | `{ id: AssetId, _marker: PhantomData<fn() -> T> }` | 零运行时开销强类型句柄，编译期自动具备 `Copy + Send + Sync`（不要求 `T: Copy`）。 |
| `EntityTags` | **16 B** | `#[repr(transparent)] pub struct EntityTags(pub u128)` | 低位存核心空间/移动性/可见性标志，高位存仿真域活跃位。 |
| `Transform` | **40 B** | `pos:[f32;3] (12B) + rot:[f32;4] (16B) + scale:[f32;3] (12B)` | 相对所属世界区块（128 m Cell）原点的局部单精度刚体/缩放变换（无死填充，使 64 KiB 块容量提升至 816 行）。 |
| `EntityLocation` | **32 B** | `generation` + `block_id` + `page` + `source_packed(28b row\|4b layer)` + `chunk_xyz:[i16;3]` + `row_index:u16` + `table:u16` + `table_row:u16` + `flags:u8` + `activity_bits:u8` + `_reserved:u16` | 精确半个 64B 缓存行、零跨行分裂（`#[repr(C)]`，`±4,194 km @ 128 m`），单条 `EntityRegistry` 索引项从 44/48 B 紧缩至 32 B。 |

### 1.2 64 KiB `SpatialBlock` 缓存行对齐 SoA 布局（`engine-world/src/block_soa.rs`）

`WorldMemoryArena` 一次性预分配 64B 对齐的连续物理块池（附 `allocated_bitmap: Vec<u64>` 实现 $O(1)$ 双重释放强断言，并提供排除头 64 B `BlockHeader` 的安全载荷视图 `block_payload` / `block_payload_mut`），每块固定 **`65,536 B`（64 KiB）**，容纳 **`816` 个实体**（利用率 99.7%），每条 SoA 列首地址严格对齐 64-byte CPU Cache Line：

```text
Offset 0      [ BlockHeader (64 B, align 64): block_id, chunk_slot, archetype_id, count, capacity, version ]
Offset 64     [ EntityId[816]       ( 6,528 B) — 8 B/row, swap_remove 稠密无空洞排列                          ]
Offset 6592   [ EntityTags[816]     (13,056 B) — 16 B/row, block_metadata_mut 改仿真位不触发渲染块版本失效     ]
Offset 19648  [ Transform[816]      (32,640 B) — 40 B/row, 区块局部 FP32 TRS (零填充)                         ]
Offset 52288  [ BoundsSphere[816]   (13,056 B) — 16 B/row, [local_center_xyz, bounds_radius]                 ]
Offset 65344  [ Tail Padding        (   192 B) — 对齐补齐至 65,536 B                                          ]
```

### 1.3 渲染快照列与资产轻量布局（`engine-render-api` / `engine-assets`）

- **`RenderTransform`（64 B）**：由 `position: DVec3` (24 B) + 预缩放 `rotation_scale: Mat3` (36 B) + 4 B 尾对齐构成（较旧 `DVec3 + Mat4` 96 B 缩减 33%，精确对齐单 64 B CPU 缓存行；`ExtractionCache` 的 `current_models`/`previous_models` 同步压缩为 `(DVec3, Mat3)`）。
- **`MaterialAsset::coverage`**：`Option<Box<CoverageProxy>>` 装箱存储，避免未烘焙覆盖率代理的常规材质内联大结构体。

### 1.4 32 KiB 分页 `Archetype` 与 `FastGeo` 自适应压缩簇（`engine-world`）

- **32 KiB 原型页**在每个原型内按列存储实体、组件和变更标记。单页最多 512 行。流送区块页与动态运行时页隔离，`query_activated` 可按页排除未激活的作者数据。回收页块与逐行执行钩子、解绑关系和释放组件分别计费。
- **`FastGeoStaticCluster` 零实体静态簇**：
  - `FastGeoCompressedInstance`（**44 B**）：相对区块水平中心局部 `pos:[f32;3]` (12 B) + `rot:[f32;4]` (16 B) + `scale:[f32;3]` (12 B) + `bounds_radius:f32` (4 B)。
  - 当任一实例往返重建位置误差 $> 0.05\text{ cm}$ 时，`FastGeoTransformMode::Auto` 自动将整簇无损升级为 **64 B** FP64 `FastGeoUncompressedInstance`。

---

## 2. 三大磁盘流式二进制归档格式

### 2.1 `.wcell` v3 世界分区区块格式（`engine-world/src/streaming/cell.rs`）

- **Header（24 B LE）**：`magic: *b"NRECell\0"` (8 B) + `version: 3u32` (4 B，解码兼容 v1/v2/v3) + `coord: [i32; 3]` (12 B)。
- **Layer Directory（4 × 12 B = 48 B，总头长 72 B）**：每项 `{ len: u64, crc32: u32 }`，依次对应 `[0 = shared, 1 = legacy_proxy, 2 = detail, 3 = fast_geo]`；v3 冷加载仅 Seek 读取并做 CRC32 校验槽 `0`、`2`、`3`。

场景清单 `chunks[].info` 保存 `CellFileInfo { file_bytes: u64, decoded_bytes: u64, content_bounds: Option<[DVec3; 2]> }`。包围盒为世界坐标最小值和最大值，需各轴有序且有限。`decoded_bytes` 是生成端估算的逻辑载荷，读完后依据实际行、名称和自有 FastGeo 数据重新计量。缺少目录信息的旧清单注册时查询文件长度。打开文件时核对长度与区块坐标，二进制头和层目录保持 v3。

运行时先按 `max(file_bytes, decoded_bytes)` 预留异步请求，I/O 线程回传 `(CellRows, u64)`。内存蓝图只计复制的行和名称，原有的 `Arc<FastGeoPage>` 继续共享。`StreamingStats.pending_read_bytes` 和 `ready_bytes` 分别记录未完成请求和已完成待接收的逻辑载荷，均不包含分配器余量。32 项和 512 MiB 是队列准入限制，不是进程峰值内存保证。

### 2.2 `.ndag` v13 虚拟几何与稀疏体素归档（`engine-assets/src/dag_paging/`）

- **物理段结构**：`[NdagHeader (80 B, magic = "NDAG", version = 13)]` $\to$ `[Metadata + Root Pages 连续启动段（64 B BvhNodes | 32 B PagedGroups | PageStreamingStates | u32 Dependencies | 64 KiB RootPage_0..R-1，整体受 header_crc32 保护）]` $\to$ `[128 KiB StreamingPage_0..S-1（各自带独立 page_crc32）]`。
- **页块编码**：`[FixupChunk 明文 ("FXUP" 16B 头 + 32B GroupFixup[] + 16B PartFixup[] + 16B ParentFixup[])]` + `[页载荷：64 B GpuMeshlet[] / 32 B GpuVoxelBrick[] 与剥离局部三角形字第 4 零字节（4B/tri -> 3B/tri）后的 LZ4 压缩块；解码时在页缓冲尾部原地逆向展开]`。
- **小网格共享 64 KiB `RootPage` 与静态/HLOD 统一流送**：所有非水体网格（包括 `>= 1` 三角形的小道具与 `StaticScene` archive v5 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理网格）全部进入统一 `.ndag` Cluster DAG；单 Root 小网格在 GPU 侧由 `SharedRootPool` 按零竞态固定偏移区段（无蒙皮 128 簇/1664 顶/4336 三角 = 精确 64 KiB；蒙皮 96 簇/1200 顶/4400 三角/832 骨影响 = 精确 64 KiB）合装共享同一 64 KiB 物理 Root 页；所有静/动光追直接零拷贝复用驻留 `.ndag` 物理页，彻底移除历史 `RT01` `.rtpl` 离线模板缓存。

### 2.3 `.vtex` v5 稀疏虚拟纹理归档（`engine-assets/src/bcn/archive.rs`）

- **Header（76 B，`#[repr(C)]`）**：`magic: *b"VTEX"` (4 B) + `version: 5u32` (4 B) + `format: u32` (`0=Rgba8, 1=Bc7Srgb, 2=Bc7Unorm, 3=Bc5Unorm`) + `width: u32` + `height: u32` + `tiles: u32` + `key: [u8; 16]` (SHA-256 前 128 位) + `response: [u16; 16]` (各级 Mip Toksvig 法线方差或解码态 Alpha 覆盖率校准中心) + `crc: u32`。
- **Root Tile 置顶记录表**：紧接 `tiles.max(1) × 8 B` `{ stored: u32, crc: u32 }` 目录后，`Record[0]` 物理置顶存放最粗 Mip 的 **Root Tile**（每个 SVT 瓦片物理分辨率 `136 × 136` = `128` 内核 + 四周 `4` 纹素环绕边框，BC5/BC7 单瓦片展开恒为 **18,496 B**），启动时一次顺序读即可完成常驻回退绑定。

---

## 3. 核心屏幕像素与间接调度缓冲布局

### 3.1 `VisBuffer64`（8 B/px 原子可见性缓冲）

$$\text{vis64} = \big(\operatorname{uint64}(\operatorname{asuint}(z_{\text{rev}})) \ll 32\big) \mid \text{vis\_id}$$

| `vis_id >> 30` | 几何类型 | 低 30 位精确位域划分 |
| :---: | :--- | :--- |
| `0b00` | Nanite DAG / 曲面细分三角形 | `bit 29`: Pass (`0`=Main, `1`=Recovery)；`bits 28..7`: 22-bit 集群槽（`bit 21` 标记软光栅/细分微三角形）；`bits 6..0`: 7-bit 基底三角形号 (`0..127`) |
| `0b01` | SGGX `4×4×4` 稀疏体素砖块 | `bit 29`: Pass；`bit 28`: Soft 标志；`bits 27..9`: 19-bit 砖块任务槽；`bits 8..6`: 3-bit 页内子砖号；`bits 5..0`: 6-bit 体素格号 (`0..63`) |
| `0b10` | 传统间接剔除网格 | `bit 29`: Pass；`bits 28..16`: 13-bit 可见槽；`bits 15..0`: 16-bit 图元号 |
| `0b11` | 直接传统网格 | `bits 29..13`: 17-bit 实例号；`bits 12..0`: 13-bit 图元号 |

### 3.2 16 B/px Slim GBuffer 与辅助表面缓冲

- **`GBuf_Albedo`（`RGBA16F`，8 B/px）**：`.rgb` 反照率/自发光，`.a = float(shading_model) + saturate(metallic) * 0.95`。
- **`GBuf_Normal`（`RGBA16F`，8 B/px）**：`.xy = octEncode(world_normal)`，`.z = clamp(filtered_roughness, 0.08, 0.99)`，`.w = -1.0` (天空) / `0.0` (网格) / `> 0.0` (体素 SGGX 因子)。
- **`MotionVectors`（`RGBA16F`，8 B/px）**：`.xy` 去抖动 UV 速度，`.z` 预期历史视空间 `w`，`.w` 表面哈希标签 (`1..=2048`)。
- **原生 TAA 的显示历史**。`RGBA16F` 的 RGB 保存场景线性结果，Alpha 单点采样。天空位于 `[0, 0.25]`，无有效运动标签的几何为 0.5。有效几何取 `[1, 256)` 的 8 个半精度指数区间，正好容纳 8,192 个离散值。编码索引的低 6 位是对比度，随后 2 位分别记录空闲、向亮侧裁剪、向暗侧裁剪或表面切换这四种状态，高 5 位是运动标签映射的表面桶。当前帧 HDR 的 Alpha 另有用途，普通天空为 0，天空中的点光源为 0.25，几何使用 `[1, 2]` 记录反射变化。外部重构只要求 RGB 有效。
- **`cluster_args`（1,296 B = `324 × u32`）**：集中承载双遍 BVH 遍历、实例/集群遮挡剔除、软硬三角形/体素砖块分派、6 层递归曲面细分与 VSM 重试的全部 GPU 间接绘制/派发参数字。
- **帧内可见性 & VSM 瞬态队列与按需显存池（`engine-render-core`）**：
  - 12 条可见性中间队列（`DEFERRED_OCCLUDED`、`BVH_NODES_A/B`、`BVH_DEFERRED`、`CLUSTER_CANDIDATES/DEFERRED`、`BRICK_VIS/SOFT_UNSORTED`、`TESS_*`）与 5 条 VSM 阴影队列（`VSM_BVH_NODES_A/B`、`VSM_CLUSTER_CANDIDATES`、`VSM_NEAR/FAR_TRIANGLES`）全部由 `TransientBufferPool` 按单帧 Pass 区间别名装箱（与 Lighting/GI/Post 缓冲共享物理堆）；
  - `.ndag` 流式页池采用 `8 × 32 MiB` 按需分段 Bank（`GEOM_STREAM_BANK_PAGES = 256`），着色器 `geomPageBda` 经 `stream_addresses[phys_slot / 256]` 寻址；
  - `brick_vis/soft_pass1/2_buf` 启动仅挂载 64 B 共享哑缓冲，仅当存在体素资产时惰性升级；`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 起按 $2\times$ 动态扩容；`FrameRenderTargets::compute_buffers` 附带 32 帧未访问 LRU 自动 GC 与尺寸变更自动重分配。
- **`GpuFeedbackPacket`（568 B = `142 × u32`）** 与 **流式请求哈希表 `FEEDBACK_BYTES`（32,776 B = `1 + 4096` 个 8B 开放寻址原子桶）**。

### 3.3 RVT 物理图集

两张 `RGBA8_UNORM` 表面图分别保存 sRGB 颜色与遮罩、八面体法线 XY 与粗糙度和金属度。一张 `RGBA16F` 图保存高度、位移、环境遮蔽和有效位。颜色图第 4 分量的整数值 `0` 表示空纹素，`128..255` 表示有效写入，其低 7 位为静态覆雪遮罩。过滤采样后先判断有效性，再以 `saturate((255 * a - 128) / 127)` 还原遮罩。实时雪量来自 `GpuWorldSurfaceParams.coat_altitude.z`。这套编码只在 GPU 烘焙和采样间传递，不写入磁盘归档。

`GpuWorldSurfaceParams` 保持前 128 B 字段的偏移，新增线性 RGB 的三行变换 `palette_r/g/b`（偏移 128、140、152，各 12 B）和 `palette_weight`（偏移 164，4 B）。材质先按静态遮罩与当帧权重对干燥底色调色，再叠加积雪。中性变换或零权重保持原色。该结构按 Vulkan Scalar Layout 上传，大小由 `engine_gpu_abi::WORLD_SURFACE_BYTES` 统一规定。

### 3.4 常驻光追实例

`PersistentRayPool` 为静态页保留 `GPU_MAX_INSTANCES`（131,072）个槽，动态实例单独预留 65,536 个槽。两者合计最多 196,608 个光追实例。组合模型可展开为多个光追实例。该容量独立于光栅实例表的行数，动态区不占用静态预算，PTLAS 与 KHR TLAS 使用同一组稳定的槽号。

---

## 4. Rust 与 Slang 的共享布局

`engine-gpu-abi` 集中维护布局常量。构建时 `compile_crate_shaders` 以 `engine-shader-build/src/structs.rs` 的三张结构表生成 `engine`、`vfx`、`hud` 各自的 `*_structs.slang` 与 `*_struct_checks.rs`。三个消费位置分别为 `engine-render-core/src/snapshot.rs`、`render-effects/src/niagara/state.rs` 和 `render-post/src/hud.rs`。按 Vulkan Scalar Layout 校验共 31 个结构，以下为 25 个核心结构。

| # | Slang 结构体名 | Rust 对应路径 | 精确字节数 | 核心字段与位域摘要 |
| :-: | :--- | :--- | :---: | :--- |
| 1 | `VertexData` | `engine_assets::GpuVertex` | **24 B** | `pos: float3` (+0), `oct_normal: uint` (+12), `uv: float2` (+16) |
| 2 | `GpuSkinVertex` | `engine_assets::GpuSkinVertex` | **8 B** | `joints_u8x4: uint` (+0), `weights_u8x4: uint` (+4, 精确和 255) |
| 3 | `GpuMeshTableEntry` | `engine_render_core::GpuMeshTableEntry` | **40 B** | `vertex_bda`, `skin_verts_bda`, `index_bda`, `cluster_asset_bda` (4×8B), `mesh_flags`, `index_count` |
| 4 | `GpuPrevModel` | `engine_render_core::GpuPrevModel` | **48 B** | 3×4 行主序上一帧相机/场景原点相对仿射矩阵 `row0..2` |
| 5 | `GpuCamera` | `engine_render_core::GpuCamera` | **864 B** | 相机矩阵组、6 视锥平面、太阳/风场/曝光响应、`scene_origin_delta` 及全局表 BDA 根指针（外包 `CameraPacket` = **1,056 B**，尾挂 `root_addresses: [u64; 16]` + `stream_addresses: [u64; 8]` 按需分 Bank 表，`geom_stream_pool_bda` 指向 `stream_addresses`） |
| 6 | `GpuAtmosphereParams` | `snapshot::AtmosphereFrame` | **96 B** | 空中透视/气辉、地平线薄雾、云层高度/风速、大气全局参数与云图槽位 |
| 7 | `GpuStylizedParams` | `engine_render_core::GpuStylizedParams` | **112 B** | 高饱和明暗交界线 `penumbra_*`、阴影冷暖着色、天顶/地平线渐变与多瓣积云受光参数 |
| 8 | `GpuLight` | `engine_render_core::GpuLight` | **64 B** | `align(64)`：`pos_and_range`, `dir_and_type`, `color_and_power`, `shape_params`（`.w` 无损位打包阴影/双面/动态位与 21-bit 稳定随机键） |
| 9 | `GpuMaterial` | `engine_render_core::GpuMaterial` | **240 B** | 反照率/粗糙度/金属度、8 贴图/SVT 槽、清漆/折射/Beer-Lambert 吸收、SSA `program` BDA 与曲面细分参数 |
| 10 | `GpuAssemblyPart` | `engine_render_core::GpuAssemblyPart` | **64 B** | 精确单 64B 缓存行：`NaniteAssembly` 子部件局部 3×4 矩阵 (48B)、子网格/材质/父风场骨骼索引与染色 (16B) |
| 11 | `GpuDrawInstance` | `engine_render_core::GpuDrawInstance` | **96 B** | 3×4 模型矩阵 (48B)、包围球 (16B)、`tint_packed`、`mesh_and_material` (u16×2)、`prev_model_and_group` (u16×2, `0xFFFF`=静态)、双帧蒙皮偏移、`flags_and_skin`（低 16b 含 `INST_FLAG_MOTION_INVALID` bit 7、16..23b 骨骼数、高 8b HLOD 覆盖码）、`assembly_slice` (u16×2) 与 `motion_key` |
| 12 | `GpuInstancePatch` | `engine_render_core::GpuInstancePatch` | **100 B** | 零死填充紧致打包：`dst_slot: uint` (4B) + 内嵌 `GpuDrawInstance` (96B) |
| 13 | `GpuWorldSurfaceParams` | `engine_assets::GpuWorldSurfaceParams` | **168 B** | 三平面尺度、覆雪、岩层、湿度、SVT 偏置、线性调色矩阵与权重 |
| 14 | `GpuVisFrameDesc` | `engine_render_core::GpuVisFrameDesc` | **200 B** | 25 个 `uint64_t` BDA 指针汇总表（`camera`, `vis64`, `instances`, `materials`, 双遍可见队列与分箱列表等） |
| 15 | `GpuVsmFrame` | `engine_render_core::GpuVsmFrame` | **176 B** | `world_to_sun` 矩阵、5 级 Clipmap 环形页原点 `levels[5]`、物理池限制与太阳视点中心 |
| 16 | `GpuBvhNode` | `engine_assets::GpuBvhNode` | **64 B** | 精确单 64B 缓存行：`lod_sphere`、`box_center` + `sphere_radius`、`max_error`、`box_extent`、`bone_mask`、`first_child_or_group`、`child_count_and_level` (u16×2) 与 64-lane `frontier` |
| 17 | `GpuGeomPageHeader` | `engine_assets::GpuGeomPageHeader` | **64 B** | 64 KiB / 128 KiB 物理几何页首部 7 条子流 16B 对齐偏移表与资产页标识 |
| 18 | `GpuClusterGroup` | `engine_assets::GpuPagedClusterGroup` | **32 B** | `bounds_sphere`、`geometric_error`、`parent_error`、`resident_page_cluster` 与 `count_and_page` |
| 19 | `GpuMeshlet` | `engine_assets::GpuMeshlet` | **64 B** | 精确单 64B 缓存行：统一三角形/SGGX 体素集群 `lod_sphere`、`box_center`/`box_extent` + `sphere_radius`、`cluster_error`、页内紧致打包 `vertex_off_and_cnt`/`tri_off_and_cnt`/`bone_off_and_meta` 与 `flags`（含 `STREAMING_LEAF` 与 `child_page`） |
| 20 | `GpuVoxelBrick` | `engine_assets::GpuVoxelBrick` | **32 B** | 精确半 64B 缓存行（零填充）：`[origin_xyz, voxel_size]`、反转占据位 `rev_occ_lo/hi`、`bounds_and_meta`（`[0..12] bounds_packed` / `[12..20] joint_idx` / `[20..27] cell_count`）与 `cell_offset` |
| 21 | `GpuVoxelCell` | `engine_assets::GpuVoxelCell` | **24 B** | 材质标签、`sqrt(RGB)+rough`、RGB9E5 发光、`[ao,cls,metal,slope]`、SGGX 主轴+`ndf_alpha` 与 6 面暴露/覆盖率/UV |
| 22 | `GpuClusterAsset` | `engine_assets::GpuClusterAsset` | **64 B** | 每资产 `bvh_bda`、`groups_bda`、层级统计与根/流式页计数描述符 |
| 23 | `GpuRvtStamp` | `engine_render_core::GpuRvtStamp` | **64 B** | 动态 RVT 图章中心/半尺寸、方向/深度强度、颜色/粗糙度与类型元数据 |
| 24 | `GpuRvtVolume` | `engine_render_core::GpuRvtVolume` | **96 B** | RVT 世界投影边界、虚拟页维度、3 张图集 Bindless 槽、`page_table_bda` 与 `stamps_bda` |
| 25 | `GpuRvtVolumeTable` | `engine_render_core::GpuRvtVolumeTable` | **400 B** | 16 B 头部 (`volume_count`, 主地表/高度体积索引) + `4 × 96 B` `GpuRvtVolume` |

在 `GpuCamera.camera_flags` 中，bit 4 指示 GI 和透射直接走硬件求交，bit 9 指示混合反射先查屏幕。默认启用硬件表面查询和混合反射时两位同时为 1。标志由 [engine-gpu-abi](../crates/engine-gpu-abi/src/lib.rs) 生成到 Slang，沿用原有 32 位字段。相机与反射推送常量的大小及偏移均未变化，更新程序时重编着色器即可，磁盘资产无需迁移。

### 4.1 VFX 和 HUD

| 结构 | 大小 | 关键布局 |
| --- | ---: | --- |
| `GpuVfxParticle`、`GpuVfxEmitterDesc`、`GpuVfxSpawnBatch`、`GpuVfxRibbonQuad` | 64、256、112、112 B | 共享粒子、发射器、生成批次、丝带四边形，完整字段见 [engine-vfx](modules/engine-vfx.md) |
| `GpuHudPrimitive` | 32 B | `x, y, width, height, rgba, mask_lo, mask_hi, glyph_scale` 为连续 `u32`，偏移依次为 0、4、8、12、16、20、24、28 |
| `GpuHudTile` | 16 B | `x, y, first, count` 分别位于 0、4、8、12，后两个值界定图元索引切片 |

HUD 使用输出像素坐标和非预乘 RGBA8，最低字节为红色。缩放为 0 表示矩形，正值表示 5×7 点阵，位序为 `x + 5*y`。每个非空的 16×16 块保留图元顺序，边缘块按实际输出尺寸裁剪。

`HudPush` 是 40 B 的独立推送常量。三项 `u64` 设备地址分别指向图元、块和 `u32` 索引数组，偏移为 0、8、16。四项 `u32` 为目标槽、宽、高及块数，偏移为 24、28、32、36。编译期将结构大小与 SPIR-V 反射的 `HUD_COMP_PUSH_BYTES` 核对。

---

## 5. 其他跨边界 GPU / FFI 二进制结构体

| 所属子系统 | 结构体名称 | 精确大小 | 用途与校验方式 |
| :--- | :--- | :---: | :--- |
| **硬件光追 (`engine-rhi-vulkan`)** | `RayInstance` | **64 B** | 标准 `VkAccelerationStructureInstanceKHR`（3×4 行矩阵 48B + 自定义索引/掩码/SBT/标志 8B + BLAS/CLAS 地址 8B） |
| **NV CLAS rev 4 (`mega/abi.rs`)** | `TriangleClusterInfo / Template / Instantiate / Bottom / MoveObjectsInfo` | **64 / 72 / 32 / 16 / 8 B** | `VK_NV_cluster_acceleration_structure` rev 4 全原语间接描述符（支持 `IMPLICIT_DESTINATIONS`、`MOVE_OBJECTS`、自定义 `clusterID` 与间接 `count_address`） |
| **NV PTLAS rev 1 (`mega/ptlas.rs` + `shaders/raytracing/ray_scene_update.slang`)** | `PtlasWriteInstance / PtlasIndirectCommand / PtlasEmitPush / CompactPush` | **104 / 24 / 112 / 80 B** | `VK_NV_partitioned_acceleration_structure` rev 1 128 m 空间分区顶层加速结构写入指令、间接发射参数与 `cs_ptlas_emit` / `cs_compact_tlas` 推送常量（`PTLAS_PARTITION_GLOBAL = 0xFFFF_FFFF`） |
| **统一变形 MegaGeometry (`ray_scene/{surfaces,deformed_mega}.rs` + `shaders/raytracing/ray_mega_deform.slang`)** | `RayGeometry / DeformedPoseHeader / DeformedVertex / DeformedClusterMeta / DeformSlotDesc / DeformSelectPush` | **32 / 32 / 32 / 16 / 96 / 56 B** | 精确半缓存行 32 B 表面/变形头、蒙皮角色与近场风场植被统一 GPU 变形顶点（`pos + oct_normal + prev_delta_xyz + pad`）、每簇元数据（`packed_page_cluster + vert_offset + tri_count + pad`）与每槽只读描述符缓冲 |
| **Niagara VFX (`engine-vfx` / `render-effects`)** | `GpuVfxParticle / EmitterDesc / SpawnBatch / RibbonQuad / VfxStateHeader / VfxAlphaBuckets / NiagaraSimPush` | **64 / 256 / 112 / 112 / 80 / 2048 / 120 B** | 65K 瘦身粒子池（`4.0 MiB`，以 `emitter_slot: u16` 索引 1,024 槽持久发射器表 `256 KiB`）、Ping-Pong 存活列表间接模拟参数（`sim_dispatch` @64 B）、生成批次、双边 Catmull-Rom 刀光/闪电四边形与 256 桶对数深度计数排序缓冲（`bytemuck::Pod` + SPIR-V `*_PUSH_BYTES` 静态断言） |
| **NVIDIA NGX (`render-ngx`)** | `native::Image` / `native::Frame` | **32 B / 464 B** | Rust `native.rs` 与 C++17 `bridge.cpp` 双端 `static_assert` 锁定的 DLSS-SR / DLSS-RR 评估帧包 |
