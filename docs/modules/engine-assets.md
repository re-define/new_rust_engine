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

### 几何与表面约定

- [网格标记](../../crates/engine-assets/src/types/mesh.rs)决定 DAG、体素回退、水体和 HLOD 分类。`UV_BAKED_VERTEX_ATTRS` 会占用 UV 存储 AO 和表面类别。RVT 顶视图需要基础缓冲时保留 `RETAIN_BASE_BUFFERS`。
- 仿真、几何分页、GPU 上传和光追通过 `MeshAsset::has_skin_stream()` 判断非空网格是否逐顶点提供关节和权重。权重值和骨骼索引由消费端校验。蒙皮网格保留 CPU 几何。静态网格的 `RELEASE_CPU_AFTER_UPLOAD` 表示允许释放，`CPU_GEOMETRY_RELEASED` 表示已释放，仍保留内容键、剔除认证和预览恢复路径。
- [材质](../../crates/engine-assets/src/types/material.rs)纹理槽统一用 `texture_slots()` 枚举。`max_world_offset` 与 `max_local_displacement` 分别用世界米和网格单位，`displacement_center` 指中性高度，`tessellation_dice_rate` 是微三角形目标边长（像素）。改细分时同时校验剔除范围、覆盖率与材质解析。
  - `MaterialKey { base, parameters, textures }` 按稳定 `AssetId` 共享底层资产并写时复制覆写；实例 `tint` 独立传递而不派生新 GPU 材质。

#### SSA 材质字节码 `SurfaceProgram`

- 上限：`MAX_NODES = 128`，`MAX_REGISTERS = 16`（1-based 寄存器 `1..=16`，`0` 表示保留对应输入默认值）。
- 段头 `words[start]`（16 B = `[u32; 4]`）：`[count, packed_outputs_u8x4, texture_mask, visibility_offset]`。定义了 `opacity` 输出时，编译器在 `words[visibility_offset..]` 额外切片出仅依赖 `Uv`、`Coverage`、`Parameter` 与常量的 **Visibility 子程序**，使阴影/裁剪无需采样漫反射与法线贴图。
- 每条指令占 `2 × [u32; 4] = 32 B`（写入寄存器 `r = i + 1`），支持 7 种算子：`0 = CONSTANT`（下一 16 B 存 4 个 `f32` 字面量）、`1 = INPUT(0..8)`、`2 = ADD`、`3 = MUL`、`4 = MIX`、`5 = CHANNEL`、`6 = SATURATE`。

#### 几何分页

布局、页偏移、启动段与流送段见[归档格式](../data-structures-and-abi.md)。[分页定义](../../crates/engine-assets/src/dag_paging.rs)中的 `NDAG_VERSION` 同时约束缓存键、写出和读取。
[元数据读取器](../../crates/engine-assets/src/dag_paging/archive.rs)先核对头部声明的根组尾区间、页数、表长与文件长度。v13 的 `header_crc32` 从头部结束处开始，覆盖目录与根页，头部字段本身需与 BVH、组和页目录交叉验证。各表直接读入最终数组。读取器核对每页簇数、父页依赖和修订数据长度，再复用一份缓冲逐个解码根页，核对页号、组号及局部簇范围。任一检查失败都不会发布元数据。读取上限止于最后一个根页，流送页的盘上校验由[离线烘焙器](engine-baker.md)或按需读取负责。

批量构建使用 `dag_paging::MeshBake::new` 将网格的只读借用、体素策略和内容键绑定到同一项。离线烘焙按 `key()` 去重，再由该项的 `load_or_bake` 复用同一个键，外部无法替换键或源网格。[GPUScene](../../crates/engine-render-core/src/gpu_scene/upload.rs)原有的 `load_or_bake_paged_dag_metadata` 入口在有归档目录时走同一逻辑。无目录时省去哈希，直接构建内存页。

- **关键位域编码**
  - `GpuBvhNode.frontier`：`starts | valid_lanes<<8 | expand_mask<<16 | active_interior_mask<<24`；
  - `GpuPagedClusterGroup.resident_page_cluster`：`(is_root<<31) | ((phys_slot & 0x3F_FFFF)<<9) | (first_local_cluster & 0x1FF)`，`count_and_page = count_u16 | (resource_page_idx_u16 << 16)`；
  - `GpuMeshlet.flags`：`bit0 = VOXEL_BRICKS`, `bit1 = STREAMING_LEAF`, `bits[15:2] = triangle_work`, `bits[31:16] = child_resource_page_idx`；
  - `GpuVoxelBrick.rev_occ_lo/hi`：64-bit 占据掩码的 `reverse_bits()`，支持 GPU `int64(rev64 << bit) < 0` 单指令判空。
- **确定性前瞻去重与 4 B $\to$ 3 B LZ4 编解码**　[分页打包器](../../crates/engine-assets/src/dag_paging/pack/mod.rs)的 `triangle_cluster_ids` 按组顺序过滤出纯三角形簇序列（跳过体素簇），供页容量估算与最终页发射共用，使两处滑窗前瞻顶点去重对齐同一后继三角形簇。页内局部三角形字 `v0 | (v1<<8) | (v2<<16)` 的最高零字节在 `dag_paging/codec.rs` 压缩前剥离，解码时在目标页缓冲尾部原地逆向展开回 4 字节对齐布局。

#### 虚拟纹理与 BC5/BC7

- **`TextureBake` 缓存契约**　`TextureBake::new(Arc<TextureAsset>, usage, allow_bc)` 固定像素版本与编码布局，`key()` 与交互路径的 128 位归档键一致，`bake(dir)` 校验全部块并报告命中或重烘焙。编码前均校验 RGBA8 数据长度。
- **烘焙期间的像素所有权**　[缩略图生成器](../../crates/engine-assets/src/bcn/mip.rs)借用完整的 RGBA8 基层，只为缩小后的各级分配像素。独立调用 `generate_rgba8_mip_chain` 仍返回可独立修改的数组，并将短输入缺少的字节补为 255。资产加载与离线烘焙会在进入该步骤前拒绝短输入。
- **临时缓冲**　[纹理烘焙](../../crates/engine-assets/src/bcn/cook.rs)按预定偏移直接写入完整 mip 链或瓦片。BC5 和 BC7 每个编码任务只保留一个环绕边框缓冲，RGBA8 直接填充目标。所有缩略级源像素在覆盖率校准与存盘前释放。[归档审计](../../crates/engine-assets/src/bcn/archive.rs)对原始块核对长度和 CRC，对压缩块还要核对 LZ4 实际展开长度。每份归档共用一份细节瓦片解压缓冲，审计结束即释放。
- [纹理格式](../../crates/engine-assets/src/bcn.rs)的 `VTEX_VERSION` 进入内容键和归档头。着色器改变采样布局时，先用[归档读取器](../../crates/engine-assets/src/bcn/archive.rs)核对根瓦片顺序、边界与校验和，见[布局表](../data-structures-and-abi.md)。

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

#### 简化、体素与覆盖率

- [QEM 简化](../../crates/engine-assets/src/dag_bvh/qem.rs)同时约束几何、法线、UV 和局部体积。排查折叠时检查法线翻转、UV 雅可比符号与一环面积，不能只比较三角形数。
- [体素化](../../crates/engine-assets/src/dag_bvh/voxelize.rs)对候选体素采样覆盖率，按投影面积合并并拟合 SGGX。调整覆盖或坐标变换时验证稀疏砖块占据顺序、解码方向和阴影。
- [BC 编码](../../crates/engine-assets/src/bcn/cook.rs)和[透明覆盖率](../../crates/engine-assets/src/bcn/coverage.rs)共同决定远处镂空抗闪烁。以解码后的 Alpha 对照原图，覆盖阈值、相邻 Mip、边缘和全透明输入都要验证。
  $$\sum_{i=0}^{255} H[i] \cdot \operatorname{clamp}\!\left(0.5 + \frac{i - c}{8},\ 0,\ 1\right) = f \cdot \sum_{i=0}^{255} H[i]$$

`StaticPage::source_ids` 统一返回原始页集合。叶页返回本页，聚合页返回已验证的源页。流送交接、快照来源追踪和项目诊断共用这一口径。

## 修改与扩展

增加纹理槽时同步修改导入器、材质图、覆盖率计算、缓存键和离线烘焙。分页头、簇布局或编码有变动时更新版本，并验证旧归档被明确拒绝或迁移。

需要追踪旧代次时，从[注册表](../../crates/engine-assets/src/registry.rs)的句柄和变更游标进入。几何错页查[分页归档](../../crates/engine-assets/src/dag_paging/archive.rs)，材质值错位查[指令生成](../../crates/engine-assets/src/material_graph.rs)和[消费端](render-material.md)。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-assets`。

[分页测试](../../crates/engine-assets/src/dag_paging/tests.rs)用真实写入器给错配的根组、BVH、页号和修订记录重算 CRC。校验和正确时仍应拒绝越界或错配的归档，恢复原数据后可重新打开。多页蒙皮网格还会逐页比对原始字节，并验证按依赖安装与逆序驱逐的割集。

[纹理归档测试](../../crates/engine-assets/src/bcn/archive/tests.rs)逐级检查直接纹理的字节与对齐填充，逐瓦片对照内存和文件结果。复用解压缓冲时，第二块即使 CRC 正确，只要展开长度短一个字节，审计也必须失败。

[图像导入测试](../../crates/engine-assets/src/gltf_loader/tests.rs)从临时 glTF 与 PNG 检查像素、采样空间、材质引用和文件来源。另将错误载荷放在合法图像之后，核对失败时注册表版本不变，修复后可复用原始 RGBA8 缓冲。

参阅 [engine-render-core](engine-render-core.md)。
