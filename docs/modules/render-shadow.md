# `render-shadow` — 光追阴影与虚拟阴影图

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-shadow`
- **实现入口**　[schedule.rs](../../crates/render-shadow/src/schedule.rs) · [culling.rs](../../crates/render-shadow/src/culling.rs) · [raster.rs](../../crates/render-shadow/src/raster.rs) · [vsm_state.rs](../../crates/render-shadow/src/vsm_state.rs)

## 职责与边界

阴影阶段负责求光源可见性。光源是否投影由场景和提取端声明，光追加速结构归渲染内核，降噪与最终光照分别消费阴影结果。

- **工作区依赖**　`engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`；依赖边界见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

根据设备与配置选择射线或 VSM 路径。射线依赖当前几何和实例掩码。VSM 依赖级联、页映射与脏区更新。视口切换、光源方向变化或缓存失效时重新确认可用页。

### 光追与虚拟阴影图

`render-shadow`（共 **24 个着色器目标**　15 Compute + 9 Raster，含 `FIXED_OPAQUE_SURFACES` 与 `NO_INTERPRETED_MATERIALS` 特化变体）向黑板交付 `prod::ShadowMask`，按硬件光追激活态在两条后端间择一录制：

1. **硬件光追阴影路径（`RayShadow`，当 `rays.primary() != 0` 时启用，运行于 `RdgQueue::AsyncCompute`）**　单 Pass `[128,1,1]` 16×8 Morton 瓦片 LDS 活跃光线紧致化 `RayQuery` 太阳圆盘软阴影（按场景能力选择 `fixed`/`no_vm`/完整三管线，无曲面细分时跳过 `surface_buf`/`GpuMaterial` 读取；`prod::ShadowMask` 标记 `async = true`）；仅走该路径的视口无需初始化 `VsmShadowState`（80 MiB 主资源与页账本）。
2. **5 级联滚动 Clipmap 虚拟阴影图路径（15 阶段 VSM 流水线）**　5 层级联（物理页宽 `[8, 16, 32, 64, 128] m`）$\times 8 \times 8 = 320$ 个虚拟页映射至 256 个物理瓦片池（`2048×4096 R32Sfloat`，上下双切片分离静态缓存与动态重绘），`Vsm::ClearMask` 与 `Vsm::Invalidate` 运行于 `RdgQueue::AsyncCompute`。9 条帧内队列（`VSM_BVH_NODES_A/B`、`VSM_CLUSTER_CANDIDATES`、`VSM_VISIBLE_NEAR/FAR`、`VSM_NEAR/FAR_BRICKS`、`VSM_NEAR/FAR_TRIANGLES`）经 `env.transient_buffer_typed(...)` 接入 `TransientBufferPool`，与生存区间互不重叠的可见性/光照缓冲共享物理堆。光栅片元（`vsm_raster`、`brick_shadow_frag`）在纹理镂空与 12 步 DDA 前执行脏页校验与松弛 Early-Z 预检，Mesh 阶段预乘 `shadow_mvp`，SMRT 遮罩对同物理页采样复用页表查询。`VsmShadowState` 经 `get_or_init_with_retire` 托管绑定与退役，结合队列溢出根簇自愈回退、SMRT 接触硬化软阴影、远景 $\pm 720\text{ m}$ 级联 PCF 与近距 `VisBuffer64` 屏幕空间接触阴影。

[`RenderConfig::use_ray_scene`](../../crates/engine-render-api/src/config.rs) 将主阴影与二次表面查询分开协商：显式 `Vsm` 可与硬件反射并存；`Auto` 仅在支持硬件光追且未指定阴影队列测试上限时选择光追主阴影；关闭阴影时两条路径均不录制；显式请求 `Mega` 而设备不支持时返回错误。

### 计算方法与适用条件

#### `RayShadow` 太阳圆盘抖动与位移表面防自遮挡偏置（`shaders/shadow/ray_shadow.slang`）
- `MegaGeometryRayShadows` 以 `ComputeStorageRead` 读取 `camera_buf`，从 `GpuCamera` 获取主光向量、光源角半径与帧号；按像素索引和帧号生成哈希种子，调用 [sampleDisk](../../shaders/sampling/sequence.slang) 以 $\varphi=2\pi u_x,\ \rho=\sqrt{u_y}$ 均匀采样圆盘，构造 $\mathbf{d}=\operatorname{normalize}(\mathbf{L}_\odot+r_\odot\mathbf{u}_{\rm disk})$（直接光 BRDF 仍按圆盘中心求值）。背光表面仅在植被、Toon、次表面散射或薄层透射时发射，发光表面跳过。
- 位移曲面在可见性缓冲中已细分而 TLAS 可能仍为基底网格：对带 `MAT_FLAG_TESSELLATE_DISPLACE` 的材质，先运行 `offsetSurface`，再沿法线增加 `clamp(displacement.x + displacement.y, 0, 0.35)` m 起点偏移以抑制代理几何自遮挡。

#### VSM 静态/动态双切片缓存、图契约与溢出自愈（`shaders/shadow/vsm_*.slang`、`shaders/shadow/cluster_shadow_cull.slang`）
- **视口与帧边界**　使用 VSM 的视口在 `viewport.features` 持有深度缓冲（32 MiB）、双切片池图像（32 MiB）、远景深度图（16 MiB）及页账本，按视口退役时间线归还绑定。不可变管线位于 `shared.features`。`VsmClearMask` 每帧绑定一次资源并在 `prod::DynamicMask` 黑板槽发布 `VsmContext`，`VsmMark` 及后续阶段借用同一上下文与 `RdgBufferId`。
- **帧常量与读写契约**　[系统声明](../../crates/render-shadow/src/schedule.rs) 以 `View` 与 `ShadowView` 区分相机和裁剪图帧。失效、标记、遍历、剔除、根簇重试与遮罩解析以 `ComputeStorageRead` 读取 `camera_buf` 与 `vsm_frame_buf`；页分配只读后者，纯清零、队列检查与页合并均不读此两项；存在绘制时近景光栅以 `GraphicsStorageRead` 读取两项，远景仅读相机（`VsmRaster::frame == 0`）。`VsmAllocate` 完整覆盖 320 项映射与 30 个掩码字（初始化仅清持久标签）；`ShadowCull` 读取 `WantedPages`；近/远景光栅均声明读取蒙皮矩阵；`ShadowCheck` 与 `ShadowCheckRetry` 保留生成阶段的三角形与砖块容量上限（无体素时砖块上限为 0），不额外申请临时任务列表。
- **无序 64-bit 静态签名与波前聚合**　`vsm_invalidate` 与 `vsm_mark` 采用波前聚合原子并带 Clipmap 中心与远景视锥守卫，对落入虚拟页的静态实例计算可交换 `(Add, Xor)` 几何与 Alpha Cutout 版本哈希；相机滚动时命中的静态页复用上切片（`y + 0`），移动角色仅标记下切片（`y + 2048`）重绘并在 `VsmMerge` 中取 `max(static_depth, dynamic_depth)` 合成；`brick_shadow_mesh` 以解析正交 `svp`、`invert3x3(model)` 与 `lane == 0` LDS 广播执行每砖初始化。
- **队列溢出恢复（`ShadowCheck -> ShadowRetry`）**　若极端特写导致近/远簇或体素砖块候选队列溢出，`cs_check` 立即作废截断的间接参数并触发 `CARGS_SHADOW_RETRY` 退回常驻根簇割集重剔除。若重试仍溢出，则丢弃受影响绘制并报告溢出，近景失败时使映射失效。

#### SMRT（Shadow Map Ray Tracing）接触硬化锥判据（`shaders/shadow/shadow_mask.slang`）
发射 6 条圆盘光线 $\times$ 3 步二次步进 $d_s = (s/3)^2 \frac{p_{\max}}{\tan\theta_\odot}$，按接触硬化半影锥判定遮挡：
$$\|\mathbf{r}\|\cdot d_s \tan\theta_\odot \le 1.35\cdot \max\!\Big((z_{\text{occ}} - z_q)\tan\theta_\odot,\ 1.15\,\Delta_{\text{texel}}\Big)$$
在 Clipmap 边界外以相对 Clipmap 中心距离按需混入 12-tap Poisson PCF 远景级联（含 Reverse-Z `+0.00025` 偏置与统一 IGN 旋转），并叠乘 $55\text{ m}$ 内基于**线性视空间深度**的 4 步 `VisBuffer64` 屏幕空间微接触阴影。

## 修改与扩展

增加投影类型先核对场景标志、提取字段、光源选择和遮挡查询。改页缓存要同时处理平移、新增与移除遮挡物、跨帧失效及保底采样。

### 源码与 Push Constant ABI

```text
crates/render-shadow/
├── build.rs         # 24 个 Slang 目标（3 变体 ray_shadow 与 21 个 VSM 剔除/分配/光栅/SMRT 目标）
└── src/
    ├── lib.rs       # RayShadow 与 VSM 各阶段 RenderSystem 实现及 ShadowMask 解析
    ├── vsm_state.rs # 按视口持有 VsmShadowState，按帧发布 VsmContext 与 RDG 句柄
    ├── culling.rs   # 索引实例剔除、BVH 阴影遍历、队列溢出校验与根割集自愈重试
    ├── raster.rs    # Mesh Shader 集群/体素砖块（按 clusters_active 与 has_voxel_bricks 门控）与传统索引网格光栅化
    ├── pipelines.rs # RayShadowPipeline / VsmPipelines 按后端惰性拆分编译与缓存
    └── schedule.rs  # add_shadow_systems 双后端条件图编排
```

- **Push Constants**　共享片元前缀 `VsmRaster` (24 B) 以及 12 个派发/绘制结构：`VsmTilePush` (24 B)、`VsmMarkPush` (40 B)、`RayShadowPush` (48 B)、`VsmInvalidPush` (48 B)、`ShadowDepthPush` (64 B)、`VsmAllocPush` (64 B)、`ShadowMaskPush` (64 B)、`ClusterShadowPush` (72 B)、`BrickShadowPush` (80 B)、`IndexedShadowPush` (88 B)、`ShadowWalkPush` (104 B)、`ShadowCullPush` (128 B)。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

固定接收面、遮挡物与单灯，分别比较开关投影和两种后端。暗部不明显时先查直射贡献与可见性，再区分反射、环境光和曝光。长路线检查页溢出与实例缺失。

### 关联文档

- 太阳阴影时间降噪器（`TemporalShadow`）：[render-denoise.md](render-denoise.md)
- 多光源随机阴影（MegaLights）：[render-lighting.md](render-lighting.md)
