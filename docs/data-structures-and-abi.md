# 数据布局、归档版本与共享 ABI

先区分内存中的行、持久归档和设备可见字段。相同名称不保证相同的单位、对齐方式或有效期。下面按修改对象给出最低限度的联动检查，后文保留布局表和计算方法。

| 改动对象 | 必须核对 | 失败时的处理 |
| --- | --- | --- |
| 实体与空间块 | 代次、原型页、空间行、局部坐标、块版本 | 拒绝旧代次，目标分配失败保持原行，归还尾块前修正索引 |
| 场景或流送数据 | 清单键、字节序、文件版本、校验和、缓存键 | 缺失可选字段使用约定默认值。未知格式或越界数据在发布前拒绝 |
| 跨语言布局 | CPU 定义、Slang 生成器、标量对齐、大小、偏移、槽位与单位 | 重新生成全部引用方，检查推送常量与 ABI 断言 |
| 跨帧缓存 | 帧号、视口、原点、上一帧与本帧内容、GPU 完成值 | 历史无效时走当前帧完整路径，设备引用结束后再解绑 |

涉及接口行为的约定见[跨包契约](contracts-and-interfaces.md)。计量口径和旧基线见[验证记录](validation.md)。

## 游戏清单、安装索引与输入录像

三个 JSON 文件独立演进，当前各为 `version = 1`。未知版本、未知结构字段和不合法的路径须在使用前报错。项目逻辑另行版本化。Skyway 的 `relay-v2` 新增 `dash`、`duck` 动作和 `r` 绑定，要求完整的七份动作资源。旧 `relay-v1` 必须连同旧程序使用，升级需用新版项目整体重发。[移动录像](../games/skyway/traversal-input.json)沿用相同的输入格式。内存中 `ActionButtons` 的两个 32 位掩码和角色策略快照不写入安装索引或录像。项目清单不改变 [scene.json](../games/skyway/route/scene.json)、区块或渲染归档的版本。

| 文件 | 关键字段 | 读取语义 |
| --- | --- | --- |
| [game.json](../games/skyway/game.json) | `id`、`title`、`logic`、`entry`、`assets` | ID 使用 1–64 位小写字母、数字与短横线，隔离用户缓存。入口相对清单目录，素材相对资产根 |
| 同一清单 | `actions`、`runtime`、`export` | 动作名映射到非空且无重复的逻辑绑定列表。渲染宽高 640–7680 与 360–4320 像素，`look_scale` 为弧度每逻辑像素。发布配置含 Cargo 包、目标和 EXE 文件名 |
| [package.json 生成器](../crates/engine-player/src/package.rs) | `executable`、`files` | 文件键不能重复。每项以正斜杠相对路径为键，记录 `bytes` 与 64 个小写十六进制字符的 SHA-256。目录内的链接和重解析点拒绝纳入。额外的 `data` 文件也会拒绝 |
| [输入录像](../games/skyway/route-input.json) | `hz`、`frames`、`events` | 由 `Replay::MAX_SOURCE_BYTES` 限制为 16 MiB，频率 10–480 Hz。事件按从 1 开始的呈现帧号非递减排列，同帧按数组顺序交付。`frames` 是退出上限。暂停时仍可接收事件 |
| [录像事件](../crates/engine-sim/src/game/replay.rs) | `down`、`up`、`stick`、`look`、`scroll`、`reset` | 键边缘、两轴摇杆分量各在 −1 到 1 内、鼠标相对增量、滚轮格数与复位。不能包含传送、检查点或胜负状态 |

开发资源、安装文件与可写缓存的分工见[项目开发与导出](game-projects.md)。项目格式迁移需单独验证旧版本拒绝或转换策略，禁止只改示例文件。

## 1. 基础句柄与空间内存池布局

### 1.1 代际标识与空间标签（`engine-core`）

| 类型 | 字节大小 | 内存布局 | 不变量与设计目的 |
| :--- | :---: | :--- | :--- |
| `EntityId` | **8 B** | `{ index: u32, generation: u32 }` | `index` $O(1)$ 定位 `EntityRegistry` 槽位；`generation` 每次回收递增，防悬垂引用 ABA 误命中。 |
| `AssetId` | **8 B** | `#[repr(transparent)] pub struct AssetId(pub u64)` | `0` 为 `INVALID`；由规范化资产路径经确定性 FNV-1a / SplitMix64 导出。 |
| `AssetHandle<T>` | **8 B** | `{ id: AssetId, _marker: PhantomData<fn() -> T> }` | 零运行时开销强类型句柄，编译期自动具备 `Copy + Send + Sync`（不要求 `T: Copy`）。 |
| `EntityTags` | **16 B** | `#[repr(transparent)] pub struct EntityTags(pub u128)` | 低位存空间/移动性/可见性标志，高位存仿真域活跃位。 |
| `Transform` | **40 B** | `pos:[f32;3] (12B) + rot:[f32;4] (16B) + scale:[f32;3] (12B)` | 相对所属 128 m 区块原点的局部单精度刚体/缩放变换（紧凑无填充，单 64 KiB 块容纳 816 行）。 |
| `EntityLocation` | **32 B** | `generation` + `block_id` + `page` + `source_packed(28b row\|4b layer)` + `chunk_xyz:[i16;3]` + `row_index:u16` + `table:u16` + `table_row:u16` + `flags:u8` + `activity_bits:u8` + `_reserved:u16` | `#[repr(C)]`，数组起始地址不保证缓存行对齐。每轴区块索引为 −32,768 到 32,767，128 m 时约 ±4,194 km。直接创建、带实体的流送层与迁移在写行前检查范围。 |

### 1.2 64 KiB `SpatialBlock` 缓存行对齐 SoA 布局（`engine-world/src/block_soa.rs`）

`WorldMemoryArena` 一次性预分配 64 B 对齐的连续物理块池（附 `allocated_bitmap: Vec<u64>` 实现 $O(1)$ 双重释放断言，并提供排除 64 B `BlockHeader` 的安全载荷视图 `block_payload` / `block_payload_mut`）。每块固定 **`65,536 B`（64 KiB）**，容纳 **`816` 个实体**（利用率 99.7%），每条 SoA 列首地址严格对齐 64 B CPU 缓存行：

```text
Offset 0      [ BlockHeader (64 B, align 64): block_id, chunk_slot, archetype_id, count, capacity, version ]
Offset 64     [ EntityId[816]       ( 6,528 B) — 8 B/row, swap_remove 稠密无空洞排列                          ]
Offset 6592   [ EntityTags[816]     (13,056 B) — 16 B/row, block_metadata_mut 改仿真位不触发渲染块版本失效     ]
Offset 19648  [ Transform[816]      (32,640 B) — 40 B/row, 区块局部 FP32 TRS (零填充)                         ]
Offset 52288  [ BoundsSphere[816]   (13,056 B) — 16 B/row, [local_center_xyz, bounds_radius]                 ]
Offset 65344  [ Tail Padding        (   192 B) — 对齐补齐至 65,536 B                                          ]
```

### 1.3 渲染快照列与资产轻量布局（`engine-render-api` / `engine-assets`）

- **`RenderTransform`（64 B）**：`position: DVec3`（24 B）+ 预缩放 `rotation_scale: Mat3`（36 B）+ 4 B 尾对齐，精确对齐单 64 B 缓存行；`ExtractionCache` 的 `current_models`/`previous_models` 同样存储为 `(DVec3, Mat3)`。
- **`MaterialAsset::coverage`**：`Option<Box<CoverageProxy>>` 装箱存储，避免未烘焙覆盖率代理的常规材质内联大结构体。

### 1.4 32 KiB 分页 `Archetype` 与 `FastGeo` 自适应压缩簇（`engine-world`）

- **32 KiB 原型页**：每个原型内按列存储实体、组件与变更标记，单页最多 512 行。流送区块页与动态运行时页物理隔离，`query_activated` 按页排除未激活区块数据。每个原型把稳定页目录和空载荷池分离，缓存上限为 8 页。`PageStats.page_slots` 统计目录长度，`cached_pages` 统计已清空的可复用页。64 KiB 块的物理行会因迁移或回填改变，跨帧只保存 `EntityId`。区块槽号复用后需要重新核对物理块的 `version`，`chunk_slot=0` 用于未发布的隐藏块，`u32::MAX` 保留给常驻层。
- **`FastGeoStaticCluster` 零实体静态簇**：
  - `FastGeoCompressedInstance`（**44 B**）：相对区块水平中心的局部 `pos:[f32;3]`（12 B）+ `rot:[f32;4]`（16 B）+ `scale:[f32;3]`（12 B）+ `bounds_radius:f32`（4 B）。
  - 当任一实例往返重建位置误差 $> 0.05\text{ cm}$ 时，`FastGeoTransformMode::Auto` 自动将整簇升级为 **64 B** FP64 `FastGeoUncompressedInstance`。

---

### 世界存档

[世界差分](../crates/engine-world/src/persistence.rs)用字节 `80 00 4E 52 45 57` 加版本 `01` 标识，接 postcard 编码的区块差分和[休眠目录](../crates/engine-world/src/persistence/dormant.rs)。原有无头单映射仍可读取。未知版本、截断、尾随数据、非法来源和重复占用的源槽会被拒绝。可选标签显式写入 Option 判别位。空间目录按 `(z, x, y)` 记录目的区，行存可选来源和紧凑载荷，省略活动句柄和反向索引。加载后重建反向索引。原有 `.wcell` 与 GPU 布局不变。`EntityLocation.flags` 的第 3 位标记写过变换的蓝图动态行，复用槽位或晋升时清除。

### 场景清单中的音频

场景 JSON v1 新增可选 `audio` 字段，空配置保存时省略。旧资产可继续加载。使用 `deny_unknown_fields` 的旧引擎会明确拒绝带新字段的清单。烘焙时音频文件按相对路径原样复制，最后发布清单，保持 `.wcell` 与 GPU ABI 不变。字段、单位和容量见[音频手册](modules/engine-audio.md)。

## 2. 三大磁盘流式二进制归档格式

### 2.1 `.wcell` v4 世界分区区块格式（`engine-world/src/streaming/cell.rs`）

- **Header（24 B LE）**：`magic: *b"NRECell\0"`（8 B）+ `version: 4u32`（4 B，解码兼容 v1/v2/v3）+ `coord: [i32; 3]`（12 B）。
- **Layer Directory（4 × 12 B = 48 B，总头长 72 B）**：每项 `{ len: u64, crc32: u32 }`，依次对应 `[0 = shared, 1 = legacy_proxy, 2 = detail, 3 = fast_geo]`；v4 冷加载仅 Seek 读取并做 CRC32 校验槽 `0`、`2`、`3`。

v4 的 `FastGeoCollider` 只保存世界位置、旋转、缩放、形状、碰撞层和掩码。v3 解码器额外消费每个碰撞体开头的 `u64`，包括重复编号。由运行时分配独立句柄，重烘焙统一写入 v4，旧读取器必须升级。v1 和 v2 没有该层。

场景清单 `chunks[].info` 保存 `CellFileInfo { file_bytes: u64, decoded_bytes: u64, content_bounds: Option<[DVec3; 2]> }`（包围盒各轴有序且有限；清单缺省 `info` 时注册阶段回退查询文件长度）。打开文件时校验长度与区块坐标。

运行时按 `max(file_bytes, decoded_bytes)` 预留异步队列预算，I/O 线程解码后回传实际逻辑载荷字节 `(CellRows, u64)`（内存蓝图仅计复制的行与名称，共享 `Arc<FastGeoPage>` 不重复计费）。`StreamingStats.pending_read_bytes` 与 `ready_bytes` 分别记录在途预留和解码后的逻辑载荷。后者包括分帧构建正在持有的原始载荷，直到取消或发布。32 项限制针对异步待取队列，512 MiB 是计入构建载荷的准入预算，目标列、临时缓冲及分配器余量需要另计。

`static.rpack` 仍为 v5。CPU 缓存按 `AssetId` 保存可重读的 `Chunk { offset, len, crc }`，反向页号表、网格租约、闲置队列和预算统计只存在于运行时。`StreamingConfig` 新增可选的 JSON 字段 `hlod_cache_bytes` 与 `hlod_cache_idle_frames`，默认值见[世界分区](modules/engine-world.md)。

### 2.2 `.ndag` v13 虚拟几何与稀疏体素归档（`engine-assets/src/dag_paging/`）

- **物理段结构**：`[NdagHeader (80 B, magic = "NDAG", version = 13)]` $\to$ `[Metadata + Root Pages 连续启动段（64 B BvhNodes | 32 B PagedGroups | PageStreamingStates | u32 Dependencies | 64 KiB RootPage_0..R-1，整体受 header_crc32 保护）]` $\to$ `[128 KiB StreamingPage_0..S-1（各自带独立 page_crc32）]`。
- **页块编码**：`[FixupChunk 明文 ("FXUP" 16 B 头 + 32 B GroupFixup[] + 16 B PartFixup[] + 16 B ParentFixup[])]` + `[页载荷：64 B GpuMeshlet[] / 32 B GpuVoxelBrick[] 与剥离局部三角形第 4 零字节（4 B/tri -> 3 B/tri）后的 LZ4 压缩块；解码时在页缓冲尾部原地逆向展开]`。
- **共享 64 KiB `RootPage` 与统一流送**：所有非水体网格（含小道具与 `PROXY_HLOD | DAG_ELIGIBLE` 远景 HLOD 代理）均进入统一 `.ndag` Cluster DAG；单 Root 小网格在 GPU 侧由 `SharedRootPool` 按固定偏移区段合装共享 64 KiB 物理 Root 页（无蒙皮：128 簇 / 1,664 顶 / 4,336 三角 = 64 KiB；蒙皮：96 簇 / 1,200 顶 / 4,400 三角 / 832 骨影响 = 64 KiB）；静/动光追直接零拷贝复用驻留 `.ndag` 物理页。

### 2.3 `.vtex` v5 稀疏虚拟纹理归档（`engine-assets/src/bcn/archive.rs`）

- **Header（76 B，`#[repr(C)]`）**：`magic: *b"VTEX"`（4 B）+ `version: 5u32`（4 B）+ `format: u32`（`0=Rgba8, 1=Bc7Srgb, 2=Bc7Unorm, 3=Bc5Unorm`）+ `width: u32` + `height: u32` + `tiles: u32` + `key: [u8; 16]`（SHA-256 前 128 位）+ `response: [u16; 16]`（各级 Mip Toksvig 法线方差或解码态 Alpha 覆盖率校准中心）+ `crc: u32`。
- **Root Tile 置顶记录表**：紧接 `tiles.max(1) × 8 B` `{ stored: u32, crc: u32 }` 目录后，`Record[0]` 物理置顶存放最粗 Mip 的 **Root Tile**（物理分辨率 `136 × 136` = `128` 内核 + 四周 `4` 纹素环绕边框，BC5/BC7 单瓦片展开恒为 **18,496 B**），启动时一次顺序读即完成常驻回退绑定。

---

## 3. 核心屏幕像素与间接调度缓冲布局

### 3.1 `VisBuffer64`（8 B/px 原子可见性缓冲）

$$\text{vis64} = \big(\operatorname{uint64}(\operatorname{asuint}(z_{\text{rev}})) \ll 32\big) \mid \text{vis\_id}$$

| `vis_id >> 30` | 几何类型 | 低 30 位精确位域划分 |
| :---: | :--- | :--- |
| `0b00` | Nanite DAG / 曲面细分三角形 | `bit 29`: Pass（`0`=Main, `1`=Recovery）；`bits 28..7`: 22-bit 集群槽（`bit 21` 标记软光栅/细分微三角形）；`bits 6..0`: 7-bit 基底三角形号（`0..127`） |
| `0b01` | SGGX `4×4×4` 稀疏体素砖块 | `bit 29`: Pass；`bit 28`: Soft 标志；`bits 27..9`: 19-bit 砖块任务槽；`bits 8..6`: 3-bit 页内子砖号；`bits 5..0`: 6-bit 体素格号（`0..63`） |
| `0b10` | 传统间接剔除网格 | `bit 29`: Pass；`bits 28..16`: 13-bit 可见槽；`bits 15..0`: 16-bit 图元号 |
| `0b11` | 直接传统网格 | `bits 29..13`: 17-bit 实例号；`bits 12..0`: 13-bit 图元号 |

### 3.2 16 B/px Slim GBuffer 与辅助表面缓冲

- **`GBuf_Albedo`（`RGBA16F`，8 B/px）**：`.rgb` 反照率/自发光，`.a = float(shading_model) + saturate(metallic) * 0.95`。
- **`GBuf_Normal`（`RGBA16F`，8 B/px）**：`.xy = octEncode(world_normal)`，`.z = clamp(filtered_roughness, 0.08, 0.99)`，`.w = -1.0`（天空）/ `0.0`（网格）/ `> 0.0`（体素 SGGX 因子）。
- **`MotionVectors`（`RGBA16F`，8 B/px）**：`.xy` 去抖动 UV 速度，`.z` 预期历史视空间 `w`，`.w` 表面哈希标签（`1..=2048`）。
- **原生 TAA 显示历史（`RGBA16F`）**：RGB 保存场景线性结果，Alpha 单点采样。天空位于 `[0, 0.25]`，无有效运动标签几何为 `0.5`，有效几何取 `[1, 256)` 的 8 个半精度指数区间共 8,192 个离散值：低 6 位为对比度，中 2 位编码状态（空闲 / 亮侧裁剪 / 暗侧裁剪 / 表面切换），高 5 位为运动标签映射的表面桶。当前帧 HDR 的 Alpha 用作时域分类（普通天空 `0`、天空点光源/粒子 `0.25`、几何 `[1, 2]` 记录反射变化）；外部重构仅要求 RGB 有效。
- **`cluster_args`（1,296 B = `324 × u32`）**：集中承载双遍 BVH 遍历、实例/集群遮挡剔除、软硬三角形/体素砖块分派、6 层递归曲面细分与 VSM 重试的全部 GPU 间接绘制/派发参数字。
- **帧内可见性 & VSM 瞬态队列与按需显存池（`engine-render-core`）**：
  - 13 条可见性/细分队列（`VIS_DEFERRED_OCC`、`VIS_BVH_NODES_A/B`、`VIS_BVH_DEFERRED`、`VIS_CLUSTER_CANDIDATES/DEFERRED`、`VIS_BRICK_VIS/SOFT_UNSORTED`、`TESS_*` × 5）、9 条 VSM 阴影队列（`VSM_BVH_NODES_A/B`、`VSM_CLUSTER_CANDIDATES`、`VSM_NEAR/FAR_TRIANGLES`、`VSM_VISIBLE_NEAR/FAR`、`VSM_NEAR/FAR_BRICKS`）与 4 条 Niagara 排序缓冲（`NIAGARA_ALIVE_*` / `NIAGARA_ALPHA_BUCKETS`，详见 `crates/engine-render-api/src/products/buf.rs`）均由 `TransientBufferPool` 按单帧 Pass 区间与 Lighting/GI/Post 缓冲别名装箱。
  - `.ndag` 流式页池采用 `8 × 32 MiB` 按需分段 Bank（`GEOM_STREAM_BANK_PAGES = 256`），着色器 `geomPageBda` 经 `stream_addresses[phys_slot / 256]` 寻址。
  - `brick_vis/soft_pass1/2_buf` 启动仅挂载 64 B 共享哑缓冲，存在体素资产时惰性升级；`DirtyPatches` 与 `SkinsBank` 从 `512 KiB` 按 $2\times$ 动态扩容；`FrameRenderTargets::compute_buffers` 附带 32 帧未访问 LRU 自动 GC 与尺寸变更自动重分配。
- **`GpuFeedbackPacket`（568 B = `142 × u32`）** 与 **流式请求哈希表 `FEEDBACK_BYTES`（32,776 B = `1 + 4096` 个 8 B 开放寻址原子桶）**。

### 3.3 RVT 物理图集与地表参数

RVT 由两张 `RGBA8_UNORM` 表面图（sRGB 底色 + 遮罩；八面体法线 XY + 粗糙度 + 金属度）和一张 `RGBA16F` 高度图（高度 + 位移 + 环境遮蔽 + 有效位）组成。底色图 Alpha 的整数值 `0` 表示空纹素，`128..255` 表示有效写入且低 7 位为静态覆雪遮罩；过滤采样先判断有效性，再以 `saturate((255 * a - 128) / 127)` 还原遮罩。实时雪量取自 `GpuWorldSurfaceParams.coat_altitude.z`，该编码仅在 GPU 烘焙与采样间传递，不落盘。

`GpuWorldSurfaceParams`（168 B，由 `engine_gpu_abi::WORLD_SURFACE_BYTES` 定义，按 Vulkan Scalar Layout 上传）在前 128 B 表面控制参数之后依次排布线性 RGB 三行调色矩阵 `palette_r/g/b`（偏移 128、140、152，各 12 B）与权重 `palette_weight`（偏移 164，4 B）。材质采样时先按静态遮罩与当帧权重对干燥底色调色，再叠加实时积雪（中性矩阵或零权重保持原色）。

### 3.4 常驻光追实例容量

`PersistentRayPool` 为静态页保留 `GPU_MAX_INSTANCES`（131,072）个槽，动态实例单独预留 65,536 个槽，合计上限 196,608 个光追实例（组合模型可展开为多个实例）。容量独立于光栅实例表，动态区不占用静态预算，PTLAS 与 KHR TLAS 共用同一套稳定槽号。

---

### 3.5 方向与辐照度探针队列

每卷保留 `RC_MAX_UPDATES` 个任务号。粗采样一次覆盖四个原始纹素，全速采样的代价为四倍。冷启动可超出 `RC_COST_BUDGET`，但此时只允许粗采样。由此得到以下上界，Rust 分配与 Slang 写入、解码及着色共用同一容量。

| 临时数据 | 容量与条件 |
| --- | --- |
| 命中和着色队列 | 各含 16 B 间接头，最多 `RC_MAX_UPDATES × (边长 / 2)²` 项。方向卷 704512 项，辐照度卷 176128 项 |
| 瓦片队列 | 同一射线容量除以 `RC_TILE²`，每项 4 B |
| BRDF 分箱 | 仅方向卷的全速任务按任务号访问。只要有全速任务，整批任务数就不超过 400，每项 9 个 SH 系数加 1 个权重，共 40 B |
| 原始网格 | 保留全分辨率。滤波会读取粗采样复制出的全部纹素 |

屏幕探针 `Probe` 仍为 48 B。`flagsAndSpeed` 的位 0–2 为植被、年轻和远场覆盖标记，位 3–6 仅在已覆盖时表示裁剪层，高 16 位保留速度。末尾 `float2 phaseOrGuide` 在积分前后有两种用途，见[光照模块](modules/render-lighting.md)。`GiScratch` 使用同一 RDG 资源标识。波前排序需要 `GI_BIN_COUNT × 4` 字节直方图和每射线 4 B 索引，与图集取较大者，包含图集容不下直方图的小视口。

## 4. Rust 与 Slang 的共享布局

`engine-gpu-abi` 维护所有共享布局常量。构建期 `compile_crate_shaders` 依据 `engine-shader-build/src/structs.rs` 的三张结构表，为 `engine`、`vfx`、`hud` 分别生成 `*_structs.slang` 与 `*_struct_checks.rs`，在 `engine-render-core/src/snapshot.rs`、`render-effects/src/niagara/state.rs` 与 `render-post/src/hud.rs` 中按 Vulkan Scalar Layout 静态断言共 31 个结构体。下表列出 25 个核心结构体：

| # | Slang 结构体名 | Rust 对应路径 | 精确字节数 | 核心字段与位域摘要 |
| :-: | :--- | :--- | :---: | :--- |
| 1 | `VertexData` | `engine_assets::GpuVertex` | **24 B** | `pos: float3` (+0), `oct_normal: uint` (+12), `uv: float2` (+16) |
| 2 | `GpuSkinVertex` | `engine_assets::GpuSkinVertex` | **8 B** | `joints_u8x4: uint` (+0), `weights_u8x4: uint` (+4, 精确和 255) |
| 3 | `GpuMeshTableEntry` | `engine_render_core::GpuMeshTableEntry` | **40 B** | `vertex_bda`, `skin_verts_bda`, `index_bda`, `cluster_asset_bda` (4×8 B), `mesh_flags`, `index_count` |
| 4 | `GpuPrevModel` | `engine_render_core::GpuPrevModel` | **48 B** | 3×4 行主序上一帧相机/场景原点相对仿射矩阵 `row0..2` |
| 5 | `GpuCamera` | `engine_render_core::GpuCamera` | **864 B** | 相机矩阵组、6 视锥平面、太阳/风场/曝光响应、`scene_origin_delta` 及全局表 BDA 根指针（外包 `CameraPacket` = **1,056 B**，尾挂 `root_addresses: [u64; 16]` + `stream_addresses: [u64; 8]` 按需分 Bank 表，`geom_stream_pool_bda` 指向 `stream_addresses`） |
| 6 | `GpuAtmosphereParams` | `snapshot::AtmosphereFrame` | **96 B** | 空中透视/气辉、地平线薄雾、云层高度/风速、大气全局参数与云图槽位 |
| 7 | `GpuStylizedParams` | `engine_render_core::GpuStylizedParams` | **112 B** | 高饱和明暗交界线 `penumbra_*`、阴影冷暖着色、天顶/地平线渐变与多瓣积云受光参数 |
| 8 | `GpuLight` | `engine_render_core::GpuLight` | **64 B** | `align(64)`：`pos_and_range`, `dir_and_type`, `color_and_power`, `shape_params`（`.w` 位打包阴影/双面/动态位与 21-bit 稳定随机键） |
| 9 | `GpuMaterial` | `engine_render_core::GpuMaterial` | **240 B** | 反照率/粗糙度/金属度、8 贴图/SVT 槽、清漆/折射/Beer-Lambert 吸收、SSA `program` BDA 与曲面细分参数 |
| 10 | `GpuAssemblyPart` | `engine_render_core::GpuAssemblyPart` | **64 B** | 单 64 B 缓存行：`NaniteAssembly` 子部件局部 3×4 矩阵 (48 B)、子网格/材质/父风场骨骼索引与染色 (16 B) |
| 11 | `GpuDrawInstance` | `engine_render_core::GpuDrawInstance` | **96 B** | 3×4 模型矩阵 (48 B)、包围球 (16 B)、`tint_packed`、`mesh_and_material` (u16×2)、`prev_model_and_group` (u16×2, `0xFFFF`=静态)、双帧蒙皮偏移、`flags_and_skin`（低 16b 含 `INST_FLAG_MOTION_INVALID` bit 7、16..23b 骨骼数、高 8b HLOD 覆盖码）、`assembly_slice` (u16×2) 与 `motion_key` |
| 12 | `GpuInstancePatch` | `engine_render_core::GpuInstancePatch` | **100 B** | 零填充打包：`dst_slot: uint` (4 B) + 内嵌 `GpuDrawInstance` (96 B) |
| 13 | `GpuWorldSurfaceParams` | `engine_assets::GpuWorldSurfaceParams` | **168 B** | 三平面尺度、覆雪、岩层、湿度、SVT 偏置、线性调色矩阵与权重 |
| 14 | `GpuVisFrameDesc` | `engine_render_core::GpuVisFrameDesc` | **200 B** | 25 个 `uint64_t` BDA 指针汇总表（`camera`, `vis64`, `instances`, `materials`, 双遍可见队列与分箱列表等） |
| 15 | `GpuVsmFrame` | `engine_render_core::GpuVsmFrame` | **176 B** | `world_to_sun` 矩阵、5 级 Clipmap 环形页原点 `levels[5]`、物理池限制与太阳视点中心 |
| 16 | `GpuBvhNode` | `engine_assets::GpuBvhNode` | **64 B** | 单 64 B 缓存行：`lod_sphere`、`box_center` + `sphere_radius`、`max_error`、`box_extent`、`bone_mask`、`first_child_or_group`、`child_count_and_level` (u16×2) 与 64-lane `frontier` |
| 17 | `GpuGeomPageHeader` | `engine_assets::GpuGeomPageHeader` | **64 B** | 64 KiB / 128 KiB 物理几何页首部 7 条子流 16 B 对齐偏移表与资产页标识 |
| 18 | `GpuClusterGroup` | `engine_assets::GpuPagedClusterGroup` | **32 B** | `bounds_sphere`、`geometric_error`、`parent_error`、`resident_page_cluster` 与 `count_and_page` |
| 19 | `GpuMeshlet` | `engine_assets::GpuMeshlet` | **64 B** | 单 64 B 缓存行：统一三角形/SGGX 体素集群 `lod_sphere`、`box_center`/`box_extent` + `sphere_radius`、`cluster_error`、页内打包 `vertex_off_and_cnt`/`tri_off_and_cnt`/`bone_off_and_meta` 与 `flags`（含 `STREAMING_LEAF` 与 `child_page`） |
| 20 | `GpuVoxelBrick` | `engine_assets::GpuVoxelBrick` | **32 B** | 半 64 B 缓存行（零填充）：`[origin_xyz, voxel_size]`、反转占据位 `rev_occ_lo/hi`、`bounds_and_meta`（`[0..12] bounds_packed` / `[12..20] joint_idx` / `[20..27] cell_count`）与 `cell_offset` |
| 21 | `GpuVoxelCell` | `engine_assets::GpuVoxelCell` | **24 B** | 材质标签、`sqrt(RGB)+rough`、RGB9E5 发光、`[ao,cls,metal,slope]`、SGGX 主轴+`ndf_alpha` 与 6 面暴露/覆盖率/UV |
| 22 | `GpuClusterAsset` | `engine_assets::GpuClusterAsset` | **64 B** | 每资产 `bvh_bda`、`groups_bda`、层级统计与根/流式页计数描述符 |
| 23 | `GpuRvtStamp` | `engine_render_core::GpuRvtStamp` | **64 B** | 动态 RVT 图章中心/半尺寸、方向/深度强度、颜色/粗糙度与类型元数据 |
| 24 | `GpuRvtVolume` | `engine_render_core::GpuRvtVolume` | **96 B** | RVT 世界投影边界、虚拟页维度、3 张图集 Bindless 槽、`page_table_bda` 与 `stamps_bda` |
| 25 | `GpuRvtVolumeTable` | `engine_render_core::GpuRvtVolumeTable` | **400 B** | 16 B 头部（`volume_count`、主地表/高度体积索引）+ `4 × 96 B` `GpuRvtVolume` |

在 `GpuCamera.camera_flags` 中，bit 4（`CAMERA_FLAG_HARDWARE_TRACE`）控制 GI 与透射使用硬件求交，bit 9（`CAMERA_FLAG_REFLECTION_SSR`）控制混合反射先查屏幕空间；默认硬件光追模式下两位同时为 1。位掩码由 [engine-gpu-abi](../crates/engine-gpu-abi/src/lib.rs) 同步生成至 Slang。

### 4.1 VFX 和 HUD

| 结构 | 大小 | 关键布局 |
| --- | ---: | --- |
| `GpuVfxParticle`、`GpuVfxEmitterDesc`、`GpuVfxSpawnBatch`、`GpuVfxRibbonQuad` | 64、256、112、112 B | 共享粒子、发射器、生成批次与丝带四边形，完整字段见 [engine-vfx](modules/engine-vfx.md) |
| `GpuHudPrimitive` | 32 B | `x, y, width, height, rgba, mask_lo, mask_hi, glyph_scale` 为连续 `u32`，偏移依次为 0、4、8、12、16、20、24、28 |
| `GpuHudTile` | 16 B | `x, y, first, count` 分别位于 0、4、8、12，后两个值界定图元索引切片 |

HUD 使用输出像素坐标和非预乘 RGBA8（最低字节为红色）。`glyph_scale == 0` 表示实心矩形，正值表示 5×7 点阵字形（位序 `x + 5 * y`）。每个非空 16×16 像素块保留图元提交顺序，边缘块按实际输出尺寸裁剪。

`HudPush` 为 40 B 独立推送常量：三项 `u64` 设备地址（偏移 0、8、16）指向图元、块与 `u32` 索引数组，四项 `u32`（偏移 24、28、32、36）依次为目标槽、宽、高及块数，编译期与 SPIR-V 反射的 `HUD_COMP_PUSH_BYTES` 校验。

---

## 5. 其他跨边界 GPU / FFI 二进制结构体

| 所属子系统 | 结构体名称 | 精确大小 | 用途与校验方式 |
| :--- | :--- | :---: | :--- |
| **硬件光追 (`engine-rhi-vulkan`)** | `RayInstance` | **64 B** | 标准 `VkAccelerationStructureInstanceKHR`（3×4 行矩阵 48 B + 自定义索引/掩码/SBT/标志 8 B + BLAS/CLAS 地址 8 B） |
| **NV CLAS rev 4 (`engine-rhi-vulkan/src/mega/abi.rs`)** | `TriangleClusterInfo / Template / Instantiate / Bottom / MoveObjectsInfo` | **64 / 72 / 32 / 16 / 8 B** | `VK_NV_cluster_acceleration_structure` rev 4 全原语间接描述符（`IMPLICIT_DESTINATIONS`、`MOVE_OBJECTS`、自定义 `clusterID` 与间接 `count_address`） |
| **NV PTLAS rev 1 (`engine-rhi-vulkan/src/mega/ptlas.rs` + `shaders/raytracing/ray_scene_update.slang`)** | `PtlasWriteInstance / PtlasIndirectCommand / PtlasEmitPush / CompactPush` | **104 / 24 / 112 / 80 B** | `VK_NV_partitioned_acceleration_structure` rev 1 128 m 空间分区顶层加速结构写入指令、间接发射参数与 `cs_ptlas_emit` / `cs_compact_tlas` 推送常量（`PTLAS_PARTITION_GLOBAL = 0xFFFF_FFFF`） |
| **统一变形 MegaGeometry (`engine-render-core/src/ray_scene/surfaces.rs`、`engine-render-core/src/ray_scene/deformed_mega/` + `shaders/raytracing/ray_mega_deform.slang`)** | `RayGeometry / DeformedPoseHeader / DeformedVertex / DeformedClusterMeta / DeformSlotDesc / DeformSelectPush` | **32 / 32 / 32 / 16 / 96 / 56 B** | 半缓存行 32 B 表面/变形头、蒙皮角色与近场风场植被统一 GPU 变形顶点（`pos + oct_normal + prev_delta_xyz + pad`）、每簇元数据（`packed_page_cluster + vert_offset + tri_count + pad`）与每槽只读描述符 |
| **Niagara VFX (`engine-vfx` / `render-effects`)** | `GpuVfxParticle / EmitterDesc / SpawnBatch / RibbonQuad / VfxStateHeader / VfxAlphaBuckets / NiagaraSimPush` | **64 / 256 / 112 / 112 / 80 / 2048 / 120 B** | 65K 粒子池（`4.0 MiB`，以 `emitter_slot: u16` 索引 1,024 槽发射器表 `256 KiB`）、Ping-Pong 存活列表间接模拟参数（`sim_dispatch` @64 B）、生成批次、双边 Catmull-Rom 刀光/闪电四边形与 256 桶对数深度计数排序缓冲（`bytemuck::Pod` + SPIR-V `*_PUSH_BYTES` 静态断言） |
| **NVIDIA NGX (`render-ngx`)** | `native::Image` / `native::Frame` | **32 B / 464 B** | Rust `native.rs` 与 C++17 `bridge.cpp` 双端 `static_assert` 锁定的 DLSS-SR / DLSS-RR 评估帧包 |
