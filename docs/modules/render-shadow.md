# `render-shadow` — 光追阴影与虚拟阴影图

- **Crate 路径**　[`crates/render-shadow`](../../crates/render-shadow/Cargo.toml)
- **实现入口**　[schedule.rs](../../crates/render-shadow/src/schedule.rs) · [culling.rs](../../crates/render-shadow/src/culling.rs) · [raster.rs](../../crates/render-shadow/src/raster.rs) · [vsm_state.rs](../../crates/render-shadow/src/vsm_state.rs)

## 职责与边界

[运行时](../../crates/engine-runtime/src/render_systems.rs)在可见性和材质阶段后调用 `add_shadow_systems`。主光源与投影实例由场景和提取端声明，光追加速结构归渲染内核。阴影阶段写入 `prod::ShadowMask`。[直接光](../../crates/render-lighting/src/direct.rs)优先读降噪后的 `FilteredShadow`，开启阴影且没有滤波结果时读取原始遮罩。

## 数据流与生命周期

主阴影有两类独立的历史。VSM 在视口的物理页池缓存静态深度，按光源投影、页坐标和投影物签名判断复用。[时间滤波](../../crates/render-denoise/src/temporal.rs)按视口保存像素历史，只有启用降噪且存在有效主光源时才运行。[ViewHistory](../../crates/engine-render-core/src/history.rs)在镜头切换、帧号不连续、投影改变、主阴影开关或实际光追模式切换时拒绝旧阴影历史。

[`VsmShadowState`](../../crates/render-shadow/src/vsm_state.rs) 建好图像并完成初始屏障后，一次申请物理页池的采样与存储槽和远景深度图的采样槽。登记失败时不发布该视口的阴影状态。正常销毁经 `FeatureStorage` 按最后一次使用退役。

### 光追与虚拟阴影图

[RenderConfig](../../crates/engine-render-api/src/config.rs) 分别协商主阴影和二次表面查询。默认 `Auto` 在设备支持光追且 `shadow_job_limit` 未设测试上限时请求光追。显式 `Mega` 在设备不支持时返回错误。`Vsm` 可与硬件反射并存。关闭阴影时两条主阴影路径均不录制。

1. **硬件光追**　当 `rays.primary() != 0` 时，`MegaGeometryRayShadows` 提交给异步计算队列，实际归队由 RDG 决定。16×8 Morton 瓦片内每个线程负责一个像素，先判断光源、材质和可见深度，再直接通过 `RayQuery` 求太阳圆盘软阴影。方向种子来自像素与帧号，位移偏置和遮罩测试沿用材质定义。按场景选择 `fixed`、`no_vm` 或完整管线。仅走这条路径的视口不创建 `VsmShadowState`。
2. **虚拟阴影图**　开启阴影且 `rays.primary() == 0` 时，VSM 最多执行 15 个逻辑阶段。5 层级联的页宽分别为 8、16、32、64、128 m。每层 8×8 页，共 320 个虚拟页映射到 256 个物理瓦片。双切片池为 `2048×4096 R32Sfloat`。`VsmClearMask` 和 `VsmInvalidate` 使用异步计算队列。近景光栅先检查脏页和已记录深度，再做纹理镂空测试或体素步进。SMRT 解析覆盖不足时混合远景 PCF。

无细分时可省去位移偏置所需的材质查询。但[光追着色器](../../shaders/shadow/ray_shadow.slang)仍会读取背光面的表面键与材质来判断次表面散射和薄层透射，因此 RDG 始终保留 `surface_buf` 和材质表读依赖。开启镂空时，[命中覆盖测试](../../shaders/raytracing/ray_coverage.slang)还会读取命中表和虚拟纹理，标记被访问的流送几何页。

### 计算方法与适用条件

#### `RayShadow` 太阳圆盘抖动与位移表面防自遮挡偏置（`shaders/shadow/ray_shadow.slang`）
- `MegaGeometryRayShadows` 以 `ComputeStorageRead` 读取 `camera_buf`，从 `GpuCamera` 获取主光向量、光源角半径与帧号。按像素索引和帧号生成哈希种子，调用 [sampleDisk](../../shaders/sampling/sequence.slang) 以 $\varphi=2\pi u_x,\ \rho=\sqrt{u_y}$ 均匀采样圆盘，构造 $\mathbf{d}=\operatorname{normalize}(\mathbf{L}_\odot+r_\odot\mathbf{u}_{\rm disk})$（直接光 BRDF 仍按圆盘中心求值）。背光表面仅在植被、Toon、次表面散射或薄层透射时发射，发光表面跳过。
- 叶片三角形用指向太阳圆盘采样点的方向偏移射线起点。这样即使风动画或叶片法线贴图使着色法线越过掠射角，起点也不会因法线翻转而跳到叶片背后。SGGX 体素和其他材质仍按法线偏移。
- 位移曲面在可见性缓冲中已细分而 TLAS 可能仍为基底网格。对带 `MAT_FLAG_TESSELLATE_DISPLACE` 的材质，先运行 `offsetSurface`，再沿法线增加 `clamp(displacement.x + displacement.y, 0, 0.35)` m 起点偏移以抑制代理几何自遮挡。

#### VSM 静态/动态双切片缓存、图契约与溢出自愈（`shaders/shadow/vsm_*.slang`、`shaders/shadow/cluster_shadow_cull.slang`）
- **视口与帧边界**　使用 VSM 的视口在 `viewport.features` 持有深度缓冲（32 MiB）、双切片池图像（32 MiB）、远景深度图（16 MiB）及页账本，按视口退役时间线归还绑定。不可变管线位于 `shared.features`。`VsmClearMask` 每帧绑定一次资源并在 `prod::DynamicMask` 黑板槽发布 `VsmContext`，`VsmMark` 及后续阶段借用同一上下文与 `RdgBufferId`。
- **帧常量**　[系统声明](../../crates/render-shadow/src/schedule.rs)以 `View` 与 `ShadowView` 区分相机和级联帧。失效、标记、遍历、剔除、根簇重试与遮罩解析读取 `camera_buf` 与 `vsm_frame_buf`。页分配仅读后者，纯清零、队列检查与页合并均不读这两项。存在绘制时近景光栅读取两项，远景仅读相机（`VsmRaster::frame == 0`）。`VsmAllocate` 完整覆盖 320 项映射与 30 个掩码字，初始化仅清持久标签。
- **物理页分配**　[分配器](../../shaders/shadow/vsm_allocate.slang)用一个工作组并行核对旧标签与投影物签名，先按从粗到细的顺序在 10 个位图字中选择请求，再按虚拟页编号升序分配未保留的物理槽并填写脏页列表。干净命中不消耗重绘预算，动态层更新不影响静态命中计数。所有旧标签读完后才更新标签，每个映射只写一次。
- **间接地址**　`VsmInvalidateDynamicPass`、实例播种、各层 BVH、簇剔除和根簇重试均经 `GpuSceneCache::cluster_tables` 登记 `mesh_table_buf` 和 `assembly_transforms_buf` 的计算读取。`IndexedShadowCull` 只需其中的网格表。近远景光栅有绘制时声明网格表的图形读取，有簇绘制时再读装配表。两条光栅路径均登记蒙皮矩阵。`ShadowCull` 还读取 `WantedPages`。
- 每个视域的硬件体素队列容量与主视图的 `PageBudgets.hardware_brick_jobs` 一致。`shadow_job_limit` 可进一步限制提交量。分配、生产、校验、重试和光栅化都按实际容量寻址。
- **瞬态队列**　节点、候选、可见索引及三角形与砖块任务经 `transient_buffer_typed` 申请，只有生存期互斥时才可共用物理内存。[遍历](../../crates/render-shadow/src/culling.rs)先校验深度。单层 BVH 只读播种队列 A，省去 B 的 524,288 个 16 字节槽位。多层在 A、B 之间交替，最后一层没有输出队列。8 MiB 是单层少申请的逻辑容量，实际物理堆用量还取决于别名和复用。
- **批次与顺序**　[索引光栅](../../crates/render-shadow/src/raster.rs)按近、远投影标志分别筛选批次。连续区间直接借用原切片，间断时只复制匹配项。保留原始 `batch_idx` 和 `base_instance`，以便复用间接参数与可见索引。近景每实例最多覆盖五层，远景每实例一项。
- **无序 64-bit 静态签名与波前聚合**　`vsm_invalidate` 与 `vsm_mark` 采用波前聚合原子并带 Clipmap 中心与远景视锥守卫，对落入虚拟页的静态实例计算可交换 `(Add, Xor)` 几何与 Alpha Cutout 版本哈希。相机滚动时命中的静态页复用上切片（`y + 0`），移动角色仅标记下切片（`y + 2048`）重绘并在 `VsmMerge` 中取 `max(static_depth, dynamic_depth)` 合成。`brick_shadow_mesh` 以解析正交 `svp`、`invert3x3(model)` 与 `lane == 0` LDS 广播执行每砖初始化。
- **高树的动态投影**　[静态页](../../crates/engine-render-core/src/gpu_scene/blocks.rs)和[渲染列](../../crates/engine-render-core/src/gpu_scene/sync/batches.rs)使用同一高度判据。风动网格的包围球中心高于根部至少 2.5 m 时，不写入 `INST_FLAG_VSM_STATIC_SKIN`。其蒙皮投影每帧更新动态切片。静止地形和低矮地被保留原有缓存策略。
- **物理深度页写入**　仅对有驻留脏页的像素执行覆盖测试或砖块求交。三角形与砖块统一以 `InterlockedMax` 提交反向深度键，光栅阶段不存在与原子写并发的普通深度读取。
- **队列溢出恢复**　`ShadowCheck` 与 `ShadowCheckRetry` 使用生成时的三角形和砖块容量上限，无体素时砖块上限为 0。剔除阶段只分配连续任务槽，[检查阶段](../../shaders/shadow/cluster_shadow_cull.slang)按最终任务数及网格行宽一次性发布四组绘制参数，无需每个任务争用网格原子计数。两次检查均不申请任务列表。首次溢出时 `cs_check` 作废受影响的间接参数，触发 `CARGS_SHADOW_RETRY` 用常驻根簇重剔除，保留未溢出的另一组队列。重试仍溢出时丢弃受影响绘制，记录溢出并使失败的近景映射失效。

#### SMRT（Shadow Map Ray Tracing）接触硬化锥判据（`shaders/shadow/shadow_mask.slang`）
发射 6 条圆盘光线 $\times$ 3 步二次步进 $d_s = (s/3)^2 \frac{p_{\max}}{\tan\theta_\odot}$，按半影锥判定遮挡。
$$\|\mathbf{r}\|\cdot d_s \tan\theta_\odot \le 1.35\cdot \max\!\Big((z_{\text{occ}} - z_q)\tan\theta_\odot,\ 1.15\,\Delta_{\text{texel}}\Big)$$
在 Clipmap 边界外以相对 Clipmap 中心距离按需混入 12-tap Poisson PCF 远景级联（含 Reverse-Z `+0.00025` 偏置与统一 IGN 旋转），并叠乘 $55\text{ m}$ 内基于**线性视空间深度**的 4 步 `VisBuffer64` 屏幕空间微接触阴影。

## 修改与扩展

增加投影类型先核对场景标志、提取字段、光源选择和遮挡查询。改页缓存要同时处理平移、新增与移除遮挡物、跨帧失效及保底采样。

### 源码与 Push Constant ABI

```text
crates/render-shadow/
├── build.rs         # 射线阴影、剔除与光栅入口和变体
└── src/
    ├── lib.rs       # RayShadow 与 VSM 各阶段 RenderSystem 实现及 ShadowMask 解析
    ├── vsm_state.rs # 按视口持有 VsmShadowState，按帧发布 VsmContext 与 RDG 句柄
    ├── culling.rs   # 索引实例剔除、BVH 阴影遍历、队列溢出校验与根割集自愈重试
    ├── raster.rs    # Mesh Shader 集群/体素砖块（按 clusters_active 与 has_voxel_bricks 门控）与传统索引网格光栅化
    ├── pipelines.rs # RayShadowPipeline / VsmPipelines 按后端惰性拆分编译与缓存
    └── schedule.rs  # add_shadow_systems 双后端条件图编排
```

[推送布局](../../crates/render-shadow/src/lib.rs)由编译期 ABI 断言约束。修改共享光栅前缀或间接任务计数时，要对照 [VSM 剔除](../../crates/render-shadow/src/culling.rs)和[绘制](../../crates/render-shadow/src/raster.rs)，尤其注意同宽字段、命令偏移与重试容量。

## 验证与排障

在仓库根目录运行 `cargo test -p render-shadow --lib --offline --locked`，覆盖单层与多层节点队列、三角形与砖块重试容量，以及五个索引批次的 243 种投影策略组合。CPU 测试只验证分配请求和提交数据。

真机运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。[图捕获断言](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph/contracts.rs)核对已执行节点的真实缓冲读取。[阴影回归](../../crates/engine-gpu-tests/tests/gpu_suite/memory_and_shadows/shadows.rs)检查单侧溢出、恢复容量后的完整重绘和槽位复用或网格重载后的静态页失效。路径未执行时不能从图中的缺席推定已通过。

固定接收面、遮挡物与单灯，分别比较开关投影和两种后端。暗部不明显时先查直射贡献与可见性，再区分反射、环境光和曝光。长路线重点看 `shadow_retried`、`shadow_jobs_dropped` 和 `vsm_cache_hits`。重试后有丢弃时应先定位哪一组容量不足。

参阅 [render-denoise](render-denoise.md) · [render-lighting](render-lighting.md)。
