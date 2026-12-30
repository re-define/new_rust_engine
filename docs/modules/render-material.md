# `render-material` — 材质分桶、表面求值与虚拟纹理

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-material`
- **实现入口**　[lib.rs](../../crates/render-material/src/lib.rs) · [registry.rs](../../crates/render-material/src/registry.rs) · [rvt_bake.rs](../../crates/render-material/src/rvt_bake.rs) · [pipelines.rs](../../crates/render-material/src/pipelines.rs)

## 职责与边界

材质阶段消费可见性、几何与纹理记录，输出供光照使用的表面属性。材质图的编译和持久归档由资产模块处理，驻留请求和物理页分配交给渲染内核。

- **工作区依赖**　`engine-assets`、`engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`；依赖边界见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

可见像素按材质划分工作，求值时重建插值与导数，再执行对应材质路径。缺失的纹理页使用可用层级并上报需求。运行时虚拟纹理在写入后发布给采样阶段。

### 协作模块与运行条件

`render-material` 承接 `VisBuffer64`，将全屏异构图元解码为 **16 B/px Slim GBuffer** 并维护运行时地形虚拟纹理（共 **14 个着色器目标**　12 Compute + 2 Raster）：

1. **`RvtBakeStage` 批量增量运行时虚拟纹理烘焙（`src/rvt_bake.rs`）**　在硬件光栅、软件三角形光栅与曲面细分之前，将本帧最多 32 个脏页合批进单次 `"RvtRasterTiles"` 图形 Pass（通过 `RenderEncoder::set_viewport_scissor` 俯视正交光栅化至 `8×4` 网格 `1088×544` Scratch MRT，每格 `136×136` 含 4 px 环绕边框；`normalMatrix` 处理非均匀缩放法线、不钳制深度、`RVT_BAKE_PASS` 强制 `0.0` 静态湿度并复用 `octEncode`），随后由单次 `[17, 17, batch_len]` `"RvtFinalizeTiles"` 计算 Pass 读取 CPU 逐页 AABB 预裁剪后的 `GpuRvtFinalizeJob` 融合动态 `GpuRvtStamp`（仅在命中图章修改反照率时执行 sRGB/线性往返）写入三层持久 RVT 物理图集；采样端 `shaders/core/rvt.slang` 持直接 `GpuRvtVolumeTable*` 指针、支持 Toon 仅底色采样快路径（跳过法线图集与四倍频噪声）并对 4-tap 高度/梯度模板执行边界钳制与 `.w >= 0.25` 覆盖率守卫。
2. **8×8 Morton Z 序 7 分箱管线（`MaterialCount -> MaterialReserve -> MaterialScatter`）**　计数与散射采用无 LDS、无原子、无屏障的 8 路 Wave XOR 蝶形规约，按局部空间相关性聚合相同着色模型的像素，并将带 SSA `SurfaceProgram`、Cutout、RVT 或 Nanite 位移的 PBR 材质分流至 `MATERIAL_PBR_EXTENDED`（保持标准 `cs_pbr` 无 VM/RVT/细分分支），通过 2D 间接网格绕过 Vulkan 65535 维调度上限。
3. **解析重心微分 + 位移微三角形 2 次迭代重心逆解**　常规三角形直接由屏幕边矩阵解析求导（含精确符号 `grad_u/grad_v` 与计算 `lod`）；Nanite 曲面细分位移表面（经 `!is_dag_tri` 门控与世界空间 `invert3x3` 浮雕梯度）从 `VisBuffer64` 深度反推位移前基底重心坐标 `(u, v, w)` 与 `ddx/ddy`，无需额外微三角形编号位；蒙皮角色由 `skinVertexDual<BIN>` 与 `prev_off` 守卫重建前后帧位置，SGGX 体素砖块结合 `inst_scale`、解析 `ddx/ddy` 与 `ASSEMBLY_PART_NONE` 守卫着色。
4. **16 寄存器 SSA 材质虚拟机、Schüler 余切空间法线与 7 路并发 GBuffer 写出**　`material_eval` 采用带手性符号 `s` 的 Schüler 余切空间（适配 OpenGL/glTF 法线贴图），`shaders/core/svt.slang` 采用 Ben Golus Whiteout `planarNormal` 混合，并在命中 `rvt_cached_terrain` 时跳过重复 `MAT_FLAG_BASE_SCALE` 与 SSA VM 求值；7 个 `MaterialShadeBin_*` 以 `ComputeStorageOverlap` 并发写入不相交像素集，输出 `GBuf_Albedo`、`GBuf_Normal`、`surface_buf`、`MotionVectors` 与 SVT 页请求反馈。

### 模块构成、开放注册表与 RVT 契约

- **源码分工**　`src/lib.rs`（系统编排、RDG 读写声明、分箱与并发 ShadeBin 调度）、`src/registry.rs`（`MaterialBinId`、`MaterialBinDesc`、`MaterialPassRegistry`）、`src/pipelines.rs`（`MaterialPipelines` 与惰性 `RvtPipelines`）、`src/rvt_bake.rs`（`RvtBakeStage` 光栅烘焙与图章终态合成）、`build.rs`（14 个 Slang 目标）。
- **Push Constants**　`MaterialReservePush` (16 B)、`MaterialBinScatterPush` (24 B)、`MaterialBinPush` (32 B)、`RvtFinalizeBatchPush` (32 B)、`MaterialResolvePush` (40 B)、`RvtRasterPush` (40 B)。
- **开放分箱注册表 `MaterialPassRegistry`**　默认注册 7 个内置分箱（`0 = PBR`, `1 = Toon`, `2 = Foliage`, `3 = Water`, `4 = Emitter`, `5 = Terrain`, `6 = PBR_Extended` [当启用 SSA `SurfaceProgram`、Alpha Cutout、`COVERAGE_PAIR`、`UV_LUT`、RVT 或 Nanite 位移细分时自动从 Bin 0 分流至 Bin 6]）。插件通过 `MaterialBinDesc::custom` 与 `MaterialPassRegistry::register` 替换已有槽位（每槽对应 `mat_args_buf` 中的 16 B 间接调度参数，注册时拒绝越界编号与重名 Pass）。扩容槽位须同步更新 GPU ABI、分类/预留/散射着色器与解析管线。
- **RVT 顺序、预算与读写声明**　`RvtBake` 在 `InstancePatches` 后、`HardwareRaster` / `SoftTriangles` / `TessClusters` 前执行，复用 `RVT_COLOR_FORMATS` 与 `SVT_TILE_STRIDE`。默认每卷每帧烘焙 8 页（脏页突增时追加预算，每批至多 32 页）。`RvtRasterTiles` 通过帧描述符读取当前帧槽 `world_surface_buf`（与帧描述符、相机、实例和网格表一同登记为 `GraphicsStorageRead`）。
- **RVT 调色与覆雪顺序**　`fs_rvt_bake` 对带 `VERTEX_PALETTE | TOP_COAT` 的普通 Toon 写入材质保存干地颜色，并以坡度、海拔、噪声及材质强度计算静态遮罩（自定义 SSA 程序、`BASE_SCALE` 与覆盖强度 `> 1` 保持原求值顺序）；终态合成时脚印与车辙压低遮罩、步道贴花保留底层。`rvtSampleSurface` 先将图集颜色解码到线性 RGB，对遮罩 $m$ 以 $m\,\operatorname{saturate}(\text{palette\_weight})$ 在原色与三行矩阵变换色间插值，再按 $0.94\,m\,\operatorname{saturate}(\text{coat\_altitude.z})$ 混合底色、粗糙度与 `coat_tint_rough`（草叶叶尖的调色与覆雪权重额外乘以自身 `coat_strength`；缺页时按几何重建静态遮罩以相同顺序求值）。颜色图集 Alpha 与 `GpuWorldSurfaceParams` 布局见 [data-structures-and-abi.md](../data-structures-and-abi.md)。
- **设备地址与同步**　每个材质计算入口显式读取帧描述符；计数与着色复用 `track_visibility_lists` 并声明相机、实例与装配表依赖；审计计数读取材质程序并写反馈；解析阶段额外读取网格表、骨骼、上帧模型与天气参数；预留阶段写间接参数，RDG 由 `DispatchSize::Indirect` 自动登记间接读取。

### 计算方法与适用条件

#### 解析透视重心偏导与 2 次迭代位移重心逆解（`shaders/material/material_resolve.slang`、`shaders/geometry/tessellation.slang`）
1. **解析重心与屏幕梯度（`computeAnalyticBary`）**　设裁剪空间三顶点逆 $w$ 为 $w_i^{-1} = 1 / c_{i,w}$，由 2D NDC 边矩阵求逆得线性斜率向量 $\mathbf{D}, \mathbf{E}$，透视权重 $\boldsymbol{\lambda} = \frac{\mathbf{w}_{\text{num}}}{\sum w_{\text{num}}}$ 的精确解析屏幕偏导为：
   $$\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum D_w}{\sum w_{\text{num}}}\cdot \frac{2}{W}, \qquad \frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum E_w}{\sum w_{\text{num}}}\cdot \left(-\frac{2}{H}\right)$$
2. **位移微表面逆投影重心求解（`computeDisplacedBary`）**　从像素 `(px, py)` 与 `VisBuffer64` 位移后深度 $z_{\text{rev}}$ 反投影得到模型局部 3D 点 $\mathbf{p}_{\text{px}}$，执行 2 次不动点迭代：
   - 沿基底面法线投影求当前 $\mathbf{uvw}$ 并插值法线 $\mathbf{n}_{\text{interp}} = \sum \mathbf{n}_i\,uvw_i$；
   - 估算标量位移高度 $h = \frac{(\mathbf{p}_{\text{px}} - \sum \mathbf{p}_i\,uvw_i)\cdot\mathbf{n}_{\text{interp}}}{\|\mathbf{n}_{\text{interp}}\|^2}$；
   - 沿各自顶点法线平移虚拟基底三角形 $\tilde{\mathbf{p}}_i = \mathbf{p}_i + h\,\mathbf{n}_i$ 更新投影，最终将右/下相邻像素视线与收敛切平面求交获得无接缝各向异性纹理梯度 `ddx, ddy`。

#### 16 B/px Slim GBuffer 与 2D 间接派发
- **Slim GBuffer**　世界空间位置由 `VisBuffer64` 高 32 位深度按需重建，材质解析写出 `GBuf_Albedo`（`RGBA16F`）与 `GBuf_Normal`（`RGBA16F`）两张颜色图及 `MotionVectors`（完整通道打包定义见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。
- **大分箱 2D 间接派发**　[预留阶段](../../shaders/material/material_bin_reserve.slang) 先按可用像素上限裁剪各桶计数，每工作组处理 64 像素。需 $G$ 个工作组时，非空桶分配 $\lceil G / 65535 \rceil$ 行并按行数向上取整得到每行列数 `groups_per_row`（同时写入间接参数 X 分量）。[解析阶段](../../shaders/material/material_resolve.slang) 以 `(group.y * groups_per_row + group.x) * 64 + lane` 寻址并跳过尾部无效像素。

## 修改与扩展

新材质类别从 `MaterialPassRegistry` 接入。为每个分支定义默认输出和未识别类别处理。新增材质指令要同步资产编译、着色器解释、位编码及离线缓存版本。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

选择色彩、法线和位移槽共用源图像的资产，核对采样空间。遇到黑材质先查分桶和绑定，再查缺页反馈与导数。用真机检查位移边缘和 RVT 更新。

### 关联文档

- Slim GBuffer、RVT 图集与 `GpuWorldSurfaceParams` ABI：[data-structures-and-abi.md](../data-structures-and-abi.md)
- 上游 `VisBuffer64` 与 Nanite 曲面细分：[render-geometry.md](render-geometry.md)
- SVT / RVT 页表与脏页旋转管理：[engine-render-core.md](engine-render-core.md)
- 下游直接光与全局光照消费端：[render-lighting.md](render-lighting.md)
