# 内存布局、缓存行对齐与跨语言 GPU ABI 契约（Memory Layout & Alignment）

> **关联模块文档**：[`engine-core`](./modules/engine-core.md) · [`engine-world`](./modules/engine-world.md) · [`engine-assets`](./modules/engine-assets.md) · [`engine-render-core`](./modules/engine-render-core.md)  
> **关联专题文档**：[世界存储与双域 ECS](./world-ecs.md) · [开放世界流式分区](./streaming.md) · [类型尺寸探针源码](./measurements/type-sizes.rs)

---

## 1. 模块角色与内存设计原则

在 CPU 多核 SoA 批处理与 Vulkan Buffer Device Address（BDA）无绑定渲染管线中，结构体字节大小与对齐直接决定 L1/L2 缓存行命中率、SIMD/Wave64 合并访存效率，以及 Rust 主机端与 Slang 着色器端二进制契约的安全性。

`NewRustEngine` 在四个核心 crate（`engine-core`、`engine-world`、`engine-assets`、`engine-render-core`）中贯彻五条硬性内存设计原则：
1. **编译期静态尺寸断言（Compile-Time ABI Lock）**：所有跨线程二进制载荷、磁盘分页格式与 GPU SSBO/BDA 结构体均使用 `#[repr(C)]`、`#[repr(C, align(64))]` 或 `#[repr(transparent)]` 修饰并派生 `bytemuck::Pod + Zeroable`，通过 `const _: () = assert!(std::mem::size_of::<T>() == N);` 在编译期锁定字节尺寸，并与 [`crates/engine-render-core/src/layout.rs`](../crates/engine-render-core/src/layout.rs) 生成的 Slang 共享头文件互为单一真源；
2. **64 字节缓存行边界对齐**：高频热结构（`BlockHeader`、`GpuLight`、`GpuClusterAsset`、`GpuGeomPageHeader`、`GpuVtDescriptor`）精确填充至 $64\text{ B}$（1 条缓存行），`GpuInstancePatch` 与 `GpuWorldSurfaceParams` 精确填充至 $128\text{ B}$（2 条缓存行），防止跨核伪共享（False Sharing）与缓存行分裂读；
3. **热冷分离（Hot/Cold Splitting）与旁路流（Side-Stream）**：实体 64 KiB 块仅存放高频空间四列，可选组件按需放入 32 KiB 原型页；顶点仅在静态基流保留 $24\text{ B}$ `GpuVertex`，蒙皮数据独立拆分为 $8\text{ B}$ `GpuSkinVertex` 旁路流，静态实例零蒙皮与零历史矩阵（`GpuPrevModel` 仅动态实例分配）开销；
4. **定长页池零堆碎片**：CPU 空间存储使用 `WorldMemoryArena` 一次性预分配的 64 KiB 块池，虚拟几何使用 64 KiB 根页 + 128 KiB 流送页池，流式装卸全程零 OS 堆碎片；
5. **Rust 结构体内对齐推导规则**：对 `#[repr(C)]` 结构体，设字段依次为 $f_0, \dots, f_{k-1}$，各自尺寸与对齐为 $(s_i, a_i)$，结构体对齐为 $A = \max(a_{\text{explicit}}, \max_i a_i)$，字段偏移与总尺寸严格满足：

$$
\text{off}_0 = 0, \qquad \text{off}_i = \operatorname{align\_up}\bigl(\text{off}_{i-1} + s_{i-1},\; a_i\bigr), \qquad \operatorname{sizeof}(S) = \operatorname{align\_up}\bigl(\text{off}_{k-1} + s_{k-1},\; A\bigr)
$$

其中 $\operatorname{align\_up}(x, a) = \lceil x / a \rceil \cdot a = (x + a - 1) \mathbin{\&} \neg(a - 1)$（$a$ 为 2 的幂）。

---

## 2. `engine-core` 底层原语与 64 KiB 块池布局

源码位置：[`crates/engine-core/src/handles.rs`](../crates/engine-core/src/handles.rs)、[`tags.rs`](../crates/engine-core/src/tags.rs)、[`arena.rs`](../crates/engine-core/src/arena.rs)。

| 结构体 | 布局修饰 | 精确大小（B） | 对齐（B） | 字段字节偏移推导与位域说明 |
| :--- | :--- | ---: | ---: | :--- |
| `BlockId` | `#[repr(transparent)]` | **4** | 4 | `0..4`: `u32`；哨兵 `INVALID = u32::MAX` |
| `EntityId` | `#[repr(C)]` | **8** | 4 | `0..4`: `index: u32`；`4..8`: `generation: u32`；打包为 `(generation << 32) \| index` |
| `AssetId` | `#[repr(transparent)]` | **8** | 8 | `0..8`: `u64`；哨兵 `INVALID = 0`，路径 FNV-1a 哈希保证 $\ge 1$ |
| `AssetHandle<T>` | `#[repr(transparent)]` | **8** | 8 | `0..8`: `AssetId` + 0 B `PhantomData<fn() -> T>` |
| `EntityTags` | `#[repr(transparent)]` | **16** | 16 | `0..16`: `u128`；位 `0..7` 空间、位 `8..15` 物理、位 `16..23` 动画/移动、位 `24..39` 渲染光照、位 `40..127` `TagRegistry` 动态位 |
| `Transform` | `#[repr(C)]` | **48** | 4 | `0..12`: `position([f32;3])`；`12..16`: `_pad0(f32)`；`16..32`: `rotation([f32;4])`；`32..44`: `scale([f32;3])`；`44..48`: `_pad1(f32)`（3 × 16 B 向量对齐，无隐式填充） |
| `BlockHeader` | `#[repr(C, align(64))]` | **64** | 64 | 编译期断言 `== 64`：`0..4`: `block_id(4)`；`4..8`: `chunk_slot(4)`；`8..12`: `archetype_id(4)`；`12..14`: `count(u16)`；`14..16`: `capacity(u16)`；`16..20`: `next_block(4)`；`20..24`: `_pad0(4)`；`24..32`: `version(u64)`；`32..64`: `_reserved([u64;4], 32)` |

`WorldMemoryArena` 一次性调用 `alloc_zeroed(Layout::from_size_align(N * 65536, 64))` 申请连续虚拟/物理内存区域，第 $b$ 块起始地址为 $\text{addr}(b) = \text{base} + 65536 \cdot b \equiv 0 \pmod{64}$。每 1 MiB 恰好对应 16 个 64 KiB 块（`with_megabytes(mib) => new(mib * 16)`）。

---

## 3. `engine-world` 64 KiB `block_soa` 与 32 KiB 分页 `Archetype` 布局

源码位置：[`crates/engine-world/src/block_soa.rs`](../crates/engine-world/src/block_soa.rs)、[`ecs/pages.rs`](../crates/engine-world/src/ecs/pages.rs)、[`ecs/changes.rs`](../crates/engine-world/src/ecs/changes.rs)。

### 3.1 64 KiB `block_soa` 精确内存映射（`BLOCK_ENTITY_CAPACITY = 736`）

每实体在 64 KiB 块内合计占用 $8 + 16 + 48 + 16 = 88\text{ B}$。在扣除 $64\text{ B}$ `BlockHeader` 后，理论最大容量为 $\lfloor 65472 / 88 \rfloor = 744$；为使 4 个列起点全部满足 **64 B 缓存行整除**（要求行容量 $N$ 同时使 $8N, 16N, 48N$ 均为 64 的倍数，即 $N \equiv 0 \pmod{8}$，并在 736 处保留足够尾余），代码锁定 $N = 736$（$736 = 92 \times 8$），并由 6 条编译期断言强制校验：

| 区段 | 起始偏移（B） | 结束偏移（B） | 字节长度（B） | 对齐检查（$\bmod 64$） | 每行元素与步长 |
| :--- | ---: | ---: | ---: | :---: | :--- |
| `BlockHeader` | `0` | `64` | `64` | `0` | 1 条缓存行块元数据 + 脏版本号 |
| `OFF_IDS` | `64` | `5,952` | `5,888` | `0` | `EntityId[736]`（$8\text{ B}/\text{行}$） |
| `OFF_TAGS` | `5,952` | `17,728` | `11,776` | `0` | `EntityTags[736]`（$16\text{ B}/\text{行}$） |
| `OFF_TRANSFORMS` | `17,728` | `53,056` | `35,328` | `0` | `Transform[736]`（$48\text{ B}/\text{行}$） |
| `OFF_BOUNDS` | `53,056` | `64,832` | `11,776` | `0` | `[f32; 4][736]`（局部包围球 $16\text{ B}/\text{行}$） |
| 尾部保留空间 | `64,832` | `65,536` | `704` | — | 块利用率 $64832 / 65536 = 98.93\%$ |

### 3.2 32 KiB 幂次分页 `Archetype` 与行位掩码布局

- `ComponentTicks`（[`ecs/changes.rs`](../crates/engine-world/src/ecs/changes.rs)）：`{ added: u64, changed: u64 }` = **$16\text{ B}$**（对齐 $8\text{ B}$）。
- `RowMask`（[`ecs/pages.rs`](../crates/engine-world/src/ecs/pages.rs)）：`([u64; 8])` = **$64\text{ B}$**（精确 1 条缓存行，覆盖最多 `MAX_ROWS = 512` 行）。
- `ActivityMasks`：`([RowMask; 5])` = **$320\text{ B}$**（5 条缓存行，对应 `Any / Physics / Animation / Mover / Ai`）。
- **每原型单页行容量公式**：

$$
b_{\text{row}} = 8 + \sum_{k=1}^{m}\bigl(\operatorname{sizeof}(T_k) + 16\bigr), \qquad C_{\text{page}} = 2^{\left\lfloor \log_2 \operatorname{clamp}\!\left(\lfloor 32768 / b_{\text{row}} \rfloor,\; 1,\; 512\right) \right\rfloor}
$$

例如：含 1 个 32 B 组件的原型 $b_{\text{row}} = 8 + (32 + 16) = 56\text{ B}$，$\lfloor 32768 / 56 \rfloor = 585 \xrightarrow{\text{clamp}} 512 \implies C_{\text{page}} = 512$ 行；含 4 个 64 B 组件的原型 $b_{\text{row}} = 8 + 4\times 80 = 328\text{ B}$，$\lfloor 32768 / 328 \rfloor = 99 \implies C_{\text{page}} = 64$ 行。幂次容量既避免稀疏单元格浪费整页内存，又确保 `Vec` 扩容恰好贴合页界无过度预留。

---

## 4. `engine-assets` 几何、体素与 `.ndag` v12 分页 POD 布局

源码位置：[`crates/engine-assets/src/types.rs`](../crates/engine-assets/src/types.rs)、[`dag_bvh.rs`](../crates/engine-assets/src/dag_bvh.rs)、[`dag_paging.rs`](../crates/engine-assets/src/dag_paging.rs)。全部结构体均带编译期 `assert!(size_of::<...>() == ...)` 并与 `shaders/common.slang` 字节一致：

| 结构体 | 源文件 | 精确大小（B） | 对齐（B） | 字段布局与位打包说明 |
| :--- | :--- | ---: | ---: | :--- |
| `GpuSkinVertex` | `types.rs` | **8** | 4 | `0..4`: `joints_u8x4(u32)`；`4..8`: `weights_u8x4(u32)`（和严格为 255 的最大余额量化） |
| `CutStats` | `dag_bvh.rs` | **8** | 2 | `triangles / voxels / voxel_rejections / retained`（4 × `u16`） |
| `FixupChunkHeader` | `dag_paging.rs` | **16** | 4 | `magic("FXUP")` + `num_group_fixups` + `num_part_fixups` + `num_parent_fixups` |
| `PartFixup` / `ParentFixup` | `dag_paging.rs` | **16** | 4 | 各 4 × `u32`：页内簇段映射 / 父簇 `MESHLET_FLAG_STREAMING_LEAF` 翻转坐标 |
| `GpuVertex` | `types.rs` | **24** | 4 | `0..12`: `pos([f32;3])`；`12..16`: `oct_normal(u32, snorm16x2)`；`16..24`: `uv([f32;2])` |
| `GpuVoxelCell` | `dag_bvh.rs` | **24** | 4 | 6 × `u32`：`material`、`color_rough`、`emission(RGB9E5)`、`properties`、`packed_normal(snorm8x3 + unorm8 ndf_alpha)`、`exposed_mask(6b面\|8b覆盖\|9b×2 UV)` |
| `GpuClusterGroup` | `dag_bvh.rs` | **32** | 4 | `bounds_sphere(16)` + `geometric_error(4)` + `parent_error(4)` + `first_cluster(4)` + `cluster_count(4)` |
| `GpuPagedClusterGroup` | `dag_paging.rs` | **32** | 4 | `bounds_sphere(16)` + `geometric_error(4)` + `parent_error(4)` + `resident_page_cluster(4: [31]is_root\|[30:9]slot\|[8:0]cluster)` + `count_and_page(4: [31:16]page\|[15:0]count)` |
| `GroupFixup` | `dag_paging.rs` | **32** | 4 | 8 × `u32`：组索引、Part/Parent/Dep 区间与 `FIXUP_FLAG_INSTALLED` |
| `PageStreamingState` | `dag_paging.rs` | **40** | 8 | `bulk_offset(u64, 0..8)` + `bulk_size / fixup_size / page_size / deps_start`(16 B) + `deps_count(u16) + lod_level(u8) + flags(u8)`(4 B) + `page_crc32 / cluster_count / _pad0`(12 B) |
| `GpuVoxelBrick` | `dag_bvh.rs` | **48** | 4 | `origin_size([f32;4], 16)` + `rev_occ_lo/hi`(8) + `bounds_packed(4)` + `joint_idx(4)` + `cell_offset(4)` + `cell_count(4)` + `_pad0/_pad1`(8) |
| `GpuClusterAsset` | `dag_paging.rs` | **64** | 8 | `bvh_bda(u64, 0..8)` + `groups_bda(u64, 8..16)` + 12 × `u32/f32`(48 B)，精确 1 条缓存行 |
| `GpuGeomPageHeader` | `dag_paging.rs` | **64** | 4 | 位于每张 64 KiB 根页 / 128 KiB 流送页字节 0；7 个 16 B 对齐子流偏移 + 标志 + 16 B `_pad` |
| `GpuBvhNode` | `dag_bvh.rs` | **80** | 4 | `bounds_sphere(16)` + `lod_sphere(16)` + `box_center(12) + max_error(4)` + `box_extent(12) + bone_mask(4)` + `first/count/level/frontier`(16) |
| `NdagHeader` | `dag_paging.rs` | **80** | 8 | 16 × `u32/f32`（`0..64`，含魔数 `"NDAG"` 与 `version = 12`）+ `metadata_and_roots_bytes(u64, 64..72)` + `CutStats(8, 72..80)` |
| `GpuMeshlet` | `dag_bvh.rs` | **96** | 4 | `bounds_sphere(16)` + `lod_sphere(16)` + `box_center+cluster_error(16)` + `box_extent+parent_error(16)` + 8 × `u32`(32 B)，统一承载三角簇或体素砖簇 |
| `GpuWorldSurfaceParams` | `types.rs` | **128** | 4 | 8 × `[f32; 4]`（2 条缓存行）：三平面缩放、顶涂海拔/色调、岩层/地面遮罩、全局湿度、SVT 偏置与帧 `dt` |

### `.ndag` v12 物理页内部 16 B 对齐子流布局

每张 64 KiB 根页（`ROOT_PAGE_BYTES = 65536`）与 128 KiB 流送页（`STREAMING_PAGE_BYTES = 131072`）在显存内完全自包含，其字节序列为：

```text
[0..64)                    GpuGeomPageHeader (64 B)
[meshlets_off..)           GpuMeshlet[cluster_count]           (16 B 对齐, 96 B/项)
[vertices_off..)           GpuVertex[unique_verts]             (16 B 对齐, 24 B/项)
[skin_verts_off..)         GpuSkinVertex[unique_verts]         (16 B 对齐, 8 B/项, 仅蒙皮资产)
[triangles_off..)          Packed local indices [u8; 4]        (16 B 对齐, 磁盘剥离第 4 零字节 LZ4 压缩)
[bricks_off..)             GpuVoxelBrick[...]                  (16 B 对齐, 48 B/项, 仅体素簇)
[cells_off..)              GpuVoxelCell[...]                   (16 B 对齐, 24 B/项, 仅体素簇)
[bone_inf_off..payload)    u32 packed (bone_idx<<8 | weight)   (16 B 对齐, 4 B/项)
```

---

## 5. `engine-render-core` GPU Scene 与渲染管线 ABI 布局

源码位置：[`crates/engine-render-core/src/snapshot.rs`](../crates/engine-render-core/src/snapshot.rs)、[`static_scene.rs`](../crates/engine-render-core/src/static_scene.rs)、[`gpu_scene/spatial_culling.rs`](../crates/engine-render-core/src/gpu_scene/spatial_culling.rs)、[`virtual_texture/encoding.rs`](../crates/engine-render-core/src/virtual_texture/encoding.rs)、[`layout.rs`](../crates/engine-render-core/src/layout.rs)。

| 结构体 | 源文件 | 精确大小（B） | 对齐（B） | 设计目的与内存效率说明 |
| :--- | :--- | ---: | ---: | :--- |
| `GpuLightHistory` | `snapshot.rs` | **8** | 4 | `previous_index(u32)` + `power_ratio(f32)`，主光时序映射 |
| `PackedChunkAttributes` | `spatial_culling.rs` | **20** | 4 | `instance_offset(4)` + `count_level_flags(4)` + `cell_xyz([i16;3], 6)` + `half_extent_dm([u16;3], 6)`（64 实例/Chunk 粗剔除描述符） |
| `GpuMeshTableEntry` | `snapshot.rs` | **40** | 8 | 4 × `u64` BDA（`vertex/skin/index/cluster_asset`）+ `mesh_flags(4)` + `index_count(4)` |
| `GpuPrevModel` | `snapshot.rs` | **48** | 4 | 3 × `[f32; 4]` 仿射 3×4 矩阵，仅动态实例分配（上限 `16,384`） |
| `GpuLight` | `snapshot.rs` | **64** | 64 | `#[repr(C, align(64))]`：4 × `[f32; 4]`（`pos_and_range / dir_and_type / color_and_power / shape_params`），精确 1 缓存行 |
| `GpuVtDescriptor` | `virtual_texture/encoding.rs` | **64** | 4 | 8 × `u32`（`physical_slot / width / height / mip_levels / vt_page_base / cutoff / _pad / flags`）+ `response([u16; 16], 32)` |
| `StaticRow` | `static_scene.rs` | **72** | 4 | 块相对 3×4 矩阵（48 B）+ 局部包围球（16 B）+ `radius_floor(4)` + `wind_offset(4)` |
| `GpuAssemblyPart` | `snapshot.rs` | **80** | 4 | 局部 3×4 矩阵（48 B）+ `part_mesh / part_mat / parent_bone / tint_packed`（16 B）+ `part_bounds_sphere`（16 B） |
| `GpuDrawInstance` | `snapshot.rs` | **112** | 4 | 3×4 仿射矩阵（48 B）+ `bounds_sphere`（16 B）+ 12 × `u32`（48 B：网格/材质/历史/双帧蒙皮偏移/零展平 Assembly 切片/运动键） |
| `GpuInstancePatch` | `snapshot.rs` | **128** | 4 | `dst_slot(4)` + 3 × `_pad(12)` + `GpuDrawInstance(112)`，精确 2 条缓存行，供 `gpu_scene_scatter.slang` 脏散射更新 |
| `GpuVsmFrame` | `snapshot.rs` | **192** | 4 | `world_to_sun(64)` + 5 级 Clipmap 整数原格 `levels(80)` + `limits(16)` + `view_center(16)` + `cascade_params(16)`（精确 3 缓存行） |
| `GpuVisFrameDesc` | `snapshot.rs` | **200** | 8 | 25 × `u64` BDA 句柄表，一次性绑定 VisBuffer64、材质分箱、软/硬光栅队列与 SVT 反馈 |
| `GpuFeedbackPacket` | `snapshot.rs` + `layout.rs` | **568** | 4 | `raw: [u32; feedback::WORD_COUNT]`（`142 × 4 = 568 B`），每在途帧槽独立回读 |
| `GpuCamera` | `snapshot.rs` | **848** | 8 | 相机矩阵、Reverse-Z 6 视锥平面、LWC 残差、4 m `cache_anchor` 与全子系统 BDA 句柄（`CameraPacket` 尾随 16 × `u64` 根页基址表，共 `976 B`） |
| `cluster_args` 间接缓冲 | `layout.rs` | **880** | 4 | `WORD_COUNT = 220` × `u32`，编译期断言 `BYTE_COUNT == 880`，承载全部 BVH/光栅间接派发与统计计数 |

---

## 6. 跨层内存流水线与缓存局部性流图

```mermaid
flowchart LR
    subgraph CPU["CPU 零碎片热存储 (engine-core / engine-world)"]
        Arena["WorldMemoryArena (64 KiB 块, align 64)"] --> SoA["block_soa (736 行/块: 64B Header + 4 列 64B 对齐)"]
        Arch["Archetype (32 KiB 幂次分页 + 64B RowMask×5)"] -->|"仅在脏版本号变化时读取"| Extract["ExtractionCache::extract (块版本复用 + FastGeo O(1))"]
        SoA --> Extract
    end

    subgraph Transfer["跨线程与 PCIe 差分传输 (engine-render-core)"]
        Extract --> Snap["RenderSnapshot (双缓冲复用 SnapshotBuffers)"]
        Snap --> Diff["GpuSceneCache::sync_instances (1024m LWC 量化, bit-identical 跳过)"]
        Diff -->|"仅脏槽位"| Patch["GpuInstancePatch (128 B = 2 缓存行) -> gpu_scene_scatter"]
    end

    subgraph GPU["GPU 持久显存与分页池 (GpuOnly BDA)"]
        Patch --> InstBuf["instances_gpu_buf (112 B GpuDrawInstance × <=131,072)"]
        NDAG["Paged Geometry Pools (64 KiB 根页 + 256 MiB 128 KiB 流送页)"] --> Vis["VisBuffer64 + Mesh Shader / SW Raster (GpuVisFrameDesc 200 B)"]
        SVT["SVT 3×28×28 图集 + 64K 页表 (GpuVtDescriptor 64 B)"] --> Vis
        InstBuf --> Vis
    end
```

---

## 7. 跨模块契约与验证命令

- **单一真源守卫**：[`crates/engine-render-core/src/layout.rs`](../crates/engine-render-core/src/layout.rs) 的 `shared_constants!` 宏同时服务于 Rust 分配尺寸与构建期生成的 `engine_layout.slang` 头文件；`engine-assets` 与 `engine-render-core` 内所有 `const _: () = assert!(std::mem::size_of::<...>() == ...);` 在每次 `cargo check` / `cargo test` 时自动校验。
- **动态布局探针**：[`docs/measurements/type-sizes.rs`](./measurements/type-sizes.rs) 覆盖 `engine-core`、`engine-world`、`engine-runtime`、`engine-mover`、`engine-uaf`、`engine-physics`、`engine-render-core` 的全量公开类型尺寸与对齐探测。

```powershell
# 编译期验证全部 #[repr(C)] / align(64) 静态尺寸断言与块布局测试
cargo test -p engine-core arena::tests
cargo test -p engine-world block_soa
cargo test -p engine-assets dag_paging
cargo test -p engine-render-core --lib

# 检查工作空间 CI 模块依赖边界
cargo test -p engine-runtime --test module_boundaries
```
