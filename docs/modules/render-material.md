# `render-material` — 8×8 Morton 材质着色分箱、位移重心逆解、SSA 材质 VM 与 RVT 烘焙

- **所属层级**：Layer 3 — 去中心化渲染特性层（Deferred Shading Binning, Analytic/Displaced Barycentrics & RVT Bake Feature Crate）
- **Crate 路径**：`crates/render-material`
- **工作区依赖**：仅 `engine-assets`、`engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-material` 承接 `VisBuffer64`，负责将全屏异构图元解码为紧凑的 **16 B/px Slim GBuffer** 并维护运行时地形虚拟纹理（共编译 **14 个着色器目标**：12 Compute + 2 Raster）：

1. **`RvtBakeStage` 批量增量运行时虚拟纹理烘焙（`rvt_bake.rs`）**：在硬件光栅、软件三角形光栅与曲面细分之前，将本帧最多 32 个脏页合批进单次 `"RvtRasterTiles"` 图形 Pass（通过 `RenderEncoder::set_viewport_scissor` 俯视正交光栅化至 `8×4` 网格 `1088×544` Scratch MRT，每格 `136×136` 含 4 px 环绕边框；`normalMatrix` 正确变换非均匀缩放法线、不钳制深度、`RVT_BAKE_PASS` 强制 `0.0` 静态湿度并复用 `octEncode`），随后由单次 `[17, 17, batch_len]` `"RvtFinalizeTiles"` 计算 Pass 读取经 CPU 逐页 AABB 预裁剪后的 `GpuRvtFinalizeJob` 融合动态 `GpuRvtStamp`（仅在命中图章修改反照率时执行 sRGB/线性往返）写入三层持久 RVT 物理图集；采样端 `rvt.slang` 持直接 `GpuRvtVolumeTable*` 指针、支持 Toon 仅底色采样快路径（跳过法线图集与四倍频噪声）并对 4-tap 高度/梯度模板执行边界钳制与 `.w >= 0.25` 覆盖率守卫。
2. **8×8 Morton Z 序 7 分箱管线（`MaterialCount -> MaterialReserve -> MaterialScatter`）**：计数与散射采用零 LDS、零原子、零屏障的 8 路 Wave XOR 蝶形规约，按局部空间相关性聚合相同着色模型的像素，并将带 SSA `SurfaceProgram`、Cutout、RVT 或 Nanite 位移的 PBR 材质分流至 `MATERIAL_PBR_EXTENDED`（保持标准 `cs_pbr` 零 VM/RVT/细分分支），以 2D 间接网格绕过 4K 分辨率下 Vulkan 65535 维调度上限。
3. **解析重心微分 + 位移微三角形 2 次迭代重心逆解**：对常规三角形直接由屏幕边矩阵解析求导（含精确符号 `grad_u/grad_v` 与计算的 `lod`）；对 Nanite 曲面细分位移表面（经 `!is_dag_tri` 门控与世界空间 `invert3x3` 浮雕梯度）从 `VisBuffer64` 深度反推真实位移前基底重心坐标 `(u, v, w)` 与 `ddx/ddy`，无需在 `VisBuffer64` 中耗费任何额外比特存储微三角形号；对蒙皮角色由 `skinVertexDual<BIN>` 与 `prev_off` 守卫同步重建前后帧位置，对 SGGX 体素砖块结合 `inst_scale` 与解析 `ddx/ddy` 及 `ASSEMBLY_PART_NONE` 守卫完成一致着色。
4. **16 寄存器 SSA 材质虚拟机、Schüler 余切空间法线与 7 路并发 GBuffer 写出**：`material_eval` 采用带手性符号 `s` 的 Schüler 余切空间（正确适配 OpenGL/glTF 法线贴图）、`svt.slang` 采用 Ben Golus Whiteout `planarNormal` 混合，并在命中 `rvt_cached_terrain` 时跳过重复 `MAT_FLAG_BASE_SCALE` 与 SSA VM 求值；7 个 `MaterialShadeBin_*` 通过 `ComputeStorageOverlap` 零屏障并行写入不相交像素集，输出 `GBuf_Albedo` (`RGBA16F`)、`GBuf_Normal` (`RGBA16F`)、`surface_buf` (`u32`)、`MotionVectors` (`RGBA16F`) 与 SVT 页请求反馈。

---

## 2. 真实源码目录结构与开放注册表契约

```text
crates/render-material/
├── build.rs         # 14 个 Slang 目标 (含 7 个独立特化 material_resolve_* 计算入口与 RVT_BAKE 顶点/片元)
└── src/
    ├── lib.rs       # 生产者排序、RDG 读写声明、分箱计数/预留/散射与并发 ShadeBin 调度
    ├── registry.rs  # MaterialBinId(usize)、MaterialBinDesc 与按 ABI 槽位索引的 MaterialPassRegistry
    ├── pipelines.rs # MaterialPipelines 核心延迟材质管线 + 惰性 RvtPipelines 子束（非 RVT 场景跳过烘焙管线编译，经 FeatureStorage 托管）
    └── rvt_bake.rs  # RvtBakeStage 俯视正交光栅化与 GpuRvtStamp 终态合成
```

- **开放分箱注册表 `MaterialPassRegistry`**：默认注册 7 个内置分箱（`0 = PBR`, `1 = Toon`, `2 = Foliage`, `3 = Water`, `4 = Emitter`, `5 = Terrain`, `6 = PBR_Extended` [当启用 SSA `SurfaceProgram`、Alpha Cutout、`COVERAGE_PAIR`、`UV_LUT`、RVT 或 Nanite 位移细分时自动从 Bin 0 分流至 Bin 6，使纯标准 PBR 保持极致寄存器占用]）。插件通过 `MaterialBinDesc::custom` 和 `MaterialPassRegistry::register` 替换已有槽位。每个槽位对应 `mat_args_buf` 中的 16 字节间接调度参数。注册时拒绝超出 `MATERIAL_BIN_COUNT` 的编号和与其他槽位重名的 Pass。增加新的槽位时须同步扩充 GPU ABI、分类、预留和散射着色器及解析管线。
- **RVT 顺序与预算**。`RvtBake` 在 `InstancePatches` 后、`HardwareRaster`、`SoftTriangles` 和 `TessClusters` 前执行。烘焙与管线创建复用 `RVT_COLOR_FORMATS` 和 `SVT_TILE_STRIDE`。默认每个卷每帧烘焙 8 页，脏页突增时可追加预算；每批至多 32 页合批进入单次 `RvtRasterTiles` 与单次 `RvtFinalizeTiles` 派发。
- `RvtRasterTiles` 通过帧描述符读取当前帧槽的 `world_surface_buf`，使用纹理偏置、海拔门限等参数。光栅阶段将它与帧描述符、相机、实例和网格表一同登记为 `GraphicsStorageRead`。[积雪与脚印真机测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/rvt.rs) 检查脚印触发的烘焙任务是否声明了这条读取。
- **可动态积雪的调色板**。`fs_rvt_bake` 对带 `VERTEX_PALETTE | TOP_COAT` 的普通 Toon 写入材质保存干地颜色，并用坡度、海拔、噪声及材质强度计算静态遮罩。自定义 SSA 程序、`BASE_SCALE` 和覆盖强度大于 1 的写入材质保留原有求值顺序。不同材质可以共用同一页，未开启积雪的表面遮罩为零。
- **图集编码**。临时颜色附件的 Alpha 保存遮罩。合成时，脚印和车辙局部压低遮罩，步道颜色贴花留在底层。持久 `RGBA8_UNORM` 颜色图集的 Alpha 字节 0 表示空白，128 到 255 表示有效表面的遮罩 0 到 1。高度层的有效位与位移、空腔遮蔽数据保持独立。改变遮罩来源（如坡度或海拔门限）需要刷新对应页。
- **调色与覆层顺序**。`rvtSampleSurface` 先将图集颜色解码到线性 RGB。对遮罩 $m$，以 $m\,\mathrm{saturate}(\text{palette_weight})$ 在原色和三行矩阵变换后的颜色之间插值，默认权重为零。再按 $0.94\,m\,\mathrm{saturate}(\text{coat_altitude.z})$ 混合底色、粗糙度与 `coat_tint_rough`。主光栅、次级光线、草叶和岩石接触带共享采样逻辑，无需追加纹理访问。
- **叶尖与缺页求值**。草叶从图集继承调色后的地色，叶尖的调色与覆雪权重还需乘以叶片自身的 `coat_strength`。未命中页面时，带 `RVT_WRITER` 或 `RVT_SAMPLE_SURFACE` 的同类调色板从几何重建静态遮罩，沿用材质强度，按相同顺序直接求值。
- **设备地址与同步**。每个材质计算入口显式读取帧描述符。计数和着色复用 `track_visibility_lists`，并声明相机、实例与装配表依赖。审计计数读取材质程序并写反馈。解析阶段还读取网格表、骨骼、上帧模型及天气参数。预留阶段写入间接参数，RDG 从 `DispatchSize::Indirect` 自动登记间接读取。
- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`MaterialReservePush` (16 B)、`MaterialBinScatterPush` (24 B)、`MaterialBinPush` (32 B)、`MaterialResolvePush` (40 B)、`RvtRasterPush` (40 B)、`RvtFinalizeBatchPush` (32 B)。

---

## 3. 核心算法与数学公式

### 3.1 解析透视重心偏导与 2 次迭代位移重心逆解（`shaders/material/material_resolve.slang`, `shaders/geometry/tessellation.slang`）
1. **解析重心与屏幕梯度（`computeAnalyticBary`）**：设裁剪空间三顶点逆 $w$ 为 $w_i^{-1} = 1 / c_{i,w}$，由 2D NDC 边矩阵求逆得线性斜率向量 $\mathbf{D}, \mathbf{E}$，透视权重 $\boldsymbol{\lambda} = \frac{\mathbf{w}_{\text{num}}}{\sum w_{\text{num}}}$ 的精确解析屏幕偏导为：
   $$\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum D_w}{\sum w_{\text{num}}}\cdot \frac{2}{W}, \qquad \frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum E_w}{\sum w_{\text{num}}}\cdot \left(-\frac{2}{H}\right)$$
2. **位移微表面逆投影重心求解（`computeDisplacedBary`）**：从像素 `(px, py)` 与 `VisBuffer64` 位移后深度 $z_{\text{rev}}$ 反投影得到模型局部 3D 点 $\mathbf{p}_{\text{px}}$，执行 2 次不动点迭代：
   - 沿基底面法线投影求当前 $\mathbf{uvw}$ 并插值法线 $\mathbf{n}_{\text{interp}} = \sum \mathbf{n}_i\,uvw_i$；
   - 估算标量位移高度 $h = \frac{(\mathbf{p}_{\text{px}} - \sum \mathbf{p}_i\,uvw_i)\cdot\mathbf{n}_{\text{interp}}}{\|\mathbf{n}_{\text{interp}}\|^2}$；
   - 沿各自顶点法线平移虚拟基底三角形 $\tilde{\mathbf{p}}_i = \mathbf{p}_i + h\,\mathbf{n}_i$ 更新投影，最终将右/下相邻像素视线与收敛切平面求交获得无接缝各向异性纹理梯度 `ddx, ddy`。

### 3.2 16 B/px Slim GBuffer 紧凑布局（`shaders/core/common.slang`）
- **`GBuf_Albedo`（`RGBA16F`，8 B/px）**：`.rgb` 存储反照率（`Emitter` 存 HDR 自发光），`.a` 紧凑打包着色模型与金属度：`float(shading_model) + saturate(metallic) * 0.95`。
- **`GBuf_Normal`（`RGBA16F`，8 B/px）**：`.xy` 为八面体编码世界法线 `octEncode(N)`，`.z` 为经法线方差（Toksvig / SGGX）滤波后的粗糙度 `clamp(roughness, 0.08, 0.99)`，`.w` 区分天空哨兵（`-1.0`）、普通网格（`0.0`）与体素 SGGX 各向异性因子（`> 0`）。
- 世界空间位置完全由 `VisBuffer64` 高 32 位深度按需重建，与 40 B/px 的参照布局相比，两张颜色图像的存储量少 60%。可见性、材质附加属性及采样开销没有计入此比例。

### 3.3 大分箱的二维间接派发

[预留阶段](../../shaders/material/material_bin_reserve.slang) 先按实际可用像素数裁剪每桶数量。一个工作组处理 64 个像素。若总共需要 `G` 个工作组，非空桶使用 `ceil(G / 65535)` 行，再按行数向上取整得到每行列数。列数同时写入 `groups_per_row` 和间接参数的 X 分量。[解析阶段](../../shaders/material/material_resolve.slang) 以 `(group.y * groups_per_row + group.x) * 64 + lane` 寻址并跳过结尾的无效像素。

[4K 单材质回归](../../crates/engine-gpu-tests/tests/gpu_suite/blocks.rs) 用红色自发光表面覆盖 3840×2160 个像素。一个分箱共需 129,600 个工作组，分两行、每行 64,800 组。测试同时核对可见像素、分箱计数和最终红色像素，防止遗漏第二行。

---

## 4. 相关文档

- 上游 `VisBuffer64` 与 Nanite 曲面细分：[render-geometry.md](render-geometry.md)
- SVT / RVT 页表与脏页旋转管理：[engine-render-core.md](engine-render-core.md)
- 下游直接光与全局光照消费端：[render-lighting.md](render-lighting.md)
