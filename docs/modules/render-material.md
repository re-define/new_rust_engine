# `render-material` — 材质分桶、表面求值与虚拟纹理

- **所属层级**　Layer 3
- **Crate 路径**　[`crates/render-material`](../../crates/render-material/Cargo.toml)
- **实现入口**　[lib.rs](../../crates/render-material/src/lib.rs) · [registry.rs](../../crates/render-material/src/registry.rs) · [rvt_bake.rs](../../crates/render-material/src/rvt_bake.rs) · [pipelines.rs](../../crates/render-material/src/pipelines.rs)

## 职责与边界

[默认渲染图](../../crates/engine-runtime/src/render_systems.rs)调用 `add_material_systems`，注册运行时虚拟纹理烘焙、可见像素分类和表面求值。着色阶段从 [VisBuffer64](render-geometry.md) 重建几何并写出供光照使用的表面属性。材质程序编译与持久归档归[资产模块](engine-assets.md)，纹理驻留、物理页分配与上传归[渲染内核](engine-render-core.md)。

## 数据流与生命周期

### 运行时虚拟纹理

[页表](../../crates/engine-render-api/src/rvt/page_table.rs)根据优先级和可回收槽位分配任务。默认每卷每帧 8 页，脏页积压时可加倍，单卷上限 32 页。四卷最多合计 128 页。[渲染内核](../../crates/engine-render-core/src/virtual_texture/rvt_gpu.rs)按卷生成本帧 `GpuRvtFinalizeJob` 表，按页裁剪图章。只有存在待烘焙任务和临时图集时才录制 `RvtBake`，它排在 `InstancePatches` 之后、硬件绘制、软件三角形和细分之前。

[烘焙阶段](../../crates/render-material/src/rvt_bake.rs)按原顺序每 32 页分批。每批配对以下两个步骤。

1. `RvtRasterTiles` 清空临时附件的活动区域。网格为 8 列 4 行，每格为包含四边各 4 像素边框的 136×136 纹素。CPU 以双精度世界坐标测试写入实例与带边框瓦片的相交，保留恰好相切的实例。首个命中设置该格视口和裁剪矩形，后续绘制沿用它。同一次级命令缓冲中，索引缓冲和索引类型均相同即可复用绑定。没有写入实例的格子仍保留清空值。着色器经帧描述符读取 `world_surface_buf`，与相机、实例和网格表一起登记图形阶段读依赖。
2. [RvtFinalizeTiles](../../shaders/material/rvt_bake.slang) 以 `[17, 17, batch_len]` 派发。每批从临时图集左上角重新排布，`job_offset + tid.z` 仍索引整帧任务表。只登记本批出现的卷及其实际图层，无图章的批次不读取图章缓冲。输出写入持久图集后供几何与材质采样。图章修改反照率时才进行 sRGB 与线性 RGB 的往返转换。

**RVT 调色与覆雪顺序**　`fs_rvt_bake` 对带 `VERTEX_PALETTE | TOP_COAT` 的普通 Toon 写入材质保存干地颜色，并以坡度、海拔、噪声及材质强度计算静态遮罩（自定义 SSA 程序、`BASE_SCALE` 与覆盖强度 `> 1` 保持原求值顺序）。终态合成时脚印与车辙压低遮罩、步道贴花保留底层。`rvtSampleSurface` 先将图集颜色解码到线性 RGB，对遮罩 $m$ 以 $m\,\operatorname{saturate}(\text{palette\_weight})$ 在原色与三行矩阵变换色间插值，再按 $0.94\,m\,\operatorname{saturate}(\text{coat\_altitude.z})$ 混合底色、粗糙度与 `coat_tint_rough`（草叶叶尖的调色与覆雪权重额外乘以自身 `coat_strength`。缺页时按几何重建静态遮罩以相同顺序求值）。颜色图集 Alpha 与 `GpuWorldSurfaceParams` 布局见 [data-structures-and-abi.md](../data-structures-and-abi.md)。

### 可见像素分箱与资源声明

- [计数](../../shaders/material/material_bin_count.slang)按 8×8 瓦片的 Morton 顺序解码可见性，清空天空像素并把法线图的 W 设为 `-1`。每像素的 [4 位分类码](../../shaders/core/visbuf.slang) 以低 3 位存分箱、高 1 位存阴影投射标志，类别 7 保留给天空和越界像素。8 路 Wave XOR 用于打包分类码，像素计数仍按波内相同分箱聚合后原子累加。审计变体另读程序首字并写反馈。
- [预留](../../shaders/material/material_bin_reserve.slang)按屏幕像素数裁剪并分配连续区间，写回分箱元数据与间接调度参数。[散射](../../shaders/material/material_bin_scatter.slang)广播已缓存的分类码，按波前原子预留列表位置，避免再次读取可见性、实例与材质。
- [材质解析](../../crates/render-material/src/lib.rs)与计数阶段复用 `track_visibility_lists`。首次执行解析时，`ShadeBindings` 在当前视口的帧黑板中缓存 RDG 资源号，包括驻留材质程序、蒙皮和历史模型、天气、页表、图集、像素列表与反馈。后续分箱复用这些编号，各自登记完整访问，逐次从当前黑板取得输出图。重绑视口目标时会创建[新黑板](../../crates/engine-render-core/src/systems/record.rs)，编号不跨图使用。
- 七个分箱以 `ComputeStorageOverlap` 写入互斥的颜色、法线和运动矢量像素集，`surface_buf` 与 SVT 请求反馈登记为 `ComputeAtomicOverlap`。每个间接槽占四个 32 位字，前三个为派发维度，第四个为像素数。RDG 从 `DispatchSize::Indirect` 登记间接读取。缓存的访问列表不包含固定分箱偏移。
- [表面求值](../../shaders/material/material_eval.slang)使用带手性符号的 Schüler 余切空间法线和 16 寄存器 SSA 材质程序。已命中地形 RVT 时跳过重复的 `MAT_FLAG_BASE_SCALE` 和程序求值。蒙皮由 `skinVertexDual` 重建前后帧位置，SGGX 砖块通过装配标记区分已绑定骨骼的部件。

### 计算方法与适用条件

#### 解析透视重心偏导与 2 次迭代位移重心逆解（`shaders/material/material_resolve.slang`、`shaders/geometry/tessellation.slang`）
装配解析共享材质、染色和前后帧变换。簇三角形与体素从所属页取几何，传统索引三角形才读取实例网格表。

1. **解析重心与屏幕梯度**　普通三角形由屏幕边矩阵求得斜率 $\mathbf{D},\mathbf{E}$，分别乘各顶点逆 $w$ 得到 $\mathbf{D}_w,\mathbf{E}_w$。令 $s=\sum_i w_{\text{num},i}$，透视重心为 $\boldsymbol{\lambda}=\mathbf{w}_{\text{num}}/s$。两个屏幕轴在本路径的 NDC 步长均为正。退化三角形回退到等权重和零偏导。
   $$\frac{\partial \boldsymbol{\lambda}}{\partial x} = \frac{\mathbf{D}_w - \boldsymbol{\lambda}\sum D_w}{s}\cdot \frac{2}{W}, \qquad \frac{\partial \boldsymbol{\lambda}}{\partial y} = \frac{\mathbf{E}_w - \boldsymbol{\lambda}\sum E_w}{s}\cdot\frac{2}{H}$$
2. **位移微表面逆投影重心求解**　对非基础 PBR 分箱中启用细分的 DAG 三角形，由可见深度反投影得到模型局部点 $\mathbf{p}_{\text{px}}$。[解析着色器](../../shaders/material/material_resolve.slang)调用 `computeDisplacedBary` 做两次不动点迭代。
   - 沿基底面法线投影求当前 $\mathbf{uvw}$ 并插值法线 $\mathbf{n}_{\text{interp}} = \sum \mathbf{n}_i\,uvw_i$。
   - 估算标量位移高度 $h = \frac{(\mathbf{p}_{\text{px}} - \sum \mathbf{p}_i\,uvw_i)\cdot\mathbf{n}_{\text{interp}}}{\|\mathbf{n}_{\text{interp}}\|^2}$。
   - 沿各自顶点法线平移虚拟基底三角形 $\tilde{\mathbf{p}}_i = \mathbf{p}_i + h\,\mathbf{n}_i$ 更新投影，最终将右/下相邻像素视线与收敛切平面求交获得无接缝各向异性纹理梯度 `ddx, ddy`。

#### 16 B/px Slim GBuffer 与 2D 间接派发
- **Slim GBuffer**　世界空间位置由 `VisBuffer64` 高 32 位深度按需重建，材质解析写出 `GBuf_Albedo`（`RGBA16F`）与 `GBuf_Normal`（`RGBA16F`）两张颜色图及 `MotionVectors`（完整通道打包定义见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。
- **大分箱 2D 间接派发**　[预留阶段](../../shaders/material/material_bin_reserve.slang) 先按可用像素上限裁剪各桶计数，每工作组处理 64 像素。需 $G$ 个工作组时，非空桶分配 $\lceil G / 65535 \rceil$ 行并按行数向上取整得到每行列数 `groups_per_row`（同时写入间接参数 X 分量）。[解析阶段](../../shaders/material/material_resolve.slang) 以 `(group.y * groups_per_row + group.x) * 64 + lane` 寻址并跳过尾部无效像素。

## 修改与扩展

[MaterialPassRegistry](../../crates/render-material/src/registry.rs) 固定七个槽位，依次为 PBR、Toon、Foliage、Water、Emitter、Terrain 和 PBR Extended。基础 PBR 带程序、透明裁切、联合覆盖、UV 查表、RVT 或细分标志时分流到扩展槽。插件用 `MaterialBinDesc::custom` 和 `register` 替换已有槽，再通过 `add_material_systems_with` 注册。越界编号或与其他槽重名会在登记时失败。

增加槽位须同步调整 GPU ABI、分类码保留位、阴影投射判断、预留、散射和解析。增改着色器时核对[构建目标](../../crates/render-material/build.rs)与 Rust 推送常量的布局断言。修改材质指令还须同步资产编译、解释器和离线缓存版本。

## 验证与排障

在仓库根目录运行 `cargo test -p render-material --lib --offline --locked`。CPU 用例检查插件替换后的间接偏移、首个分箱读取像素列表与图集的屏障，以及后续分箱的重叠写入。RVT 用例通过真实页表调度四卷共 128 页及 67 页，检查整帧任务偏移、尾批视口、边框相切、写入顺序和跨批索引重绑。

真机运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。用 [UHD 单材质覆盖](../../crates/engine-gpu-tests/tests/gpu_suite/blocks.rs) 核查二维派发的最后一行，用 [RVT 测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/rvt.rs) 核查实时调色和积雪无需重烘、脚印会触发局部更新。遇到黑材质先检查分箱和绑定，再查缺页反馈、采样空间与导数。

### 关联文档

- Slim GBuffer、RVT 图集与 `GpuWorldSurfaceParams` ABI：[data-structures-and-abi.md](../data-structures-and-abi.md)
- 上游 `VisBuffer64` 与 Nanite 曲面细分：[render-geometry.md](render-geometry.md)
- SVT / RVT 页表与脏页旋转管理：[engine-render-core.md](engine-render-core.md)
- 下游直接光与全局光照消费端：[render-lighting.md](render-lighting.md)
