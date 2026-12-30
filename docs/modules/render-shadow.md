# `render-shadow` — 硬件光追主阴影与 5 级联滚动虚拟阴影图（VSM）

- **所属层级**：Layer 3 — 去中心化渲染特性层（Dual-Backend Primary Directional Shadows: RayQuery & 5-Cascade Scrolling VSM）
- **Crate 路径**：`crates/render-shadow`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与双后端架构

`render-shadow`（共编译 **24 个着色器目标**：15 Compute + 9 Raster，含 `FIXED_OPAQUE_SURFACES` 与 `NO_INTERPRETED_MATERIALS` 零 VM 栈特化变体）向黑板统一交付 `prod::ShadowMask`，根据硬件光追激活态选择以下路径：

1. **硬件光追阴影路径（`RayShadow`，当 `rays.primary() != 0` 时启用，运行于 `RdgQueue::AsyncCompute`）**：单 Pass `[128,1,1]` 16×8 Morton 瓦片 LDS 活跃光线紧致化 `RayQuery` 太阳圆盘软阴影（按场景能力选择 `fixed`/`no_vm`/完整三管线，并在无曲面细分时跳过 `surface_buf`/`GpuMaterial` 读取；`prod::ShadowMask` 标记 `async = true`），只使用此路径的视口无需初始化 `VsmShadowState`，可省去 VSM 的 80 MiB 主资源和页账本。
2. **5 级联滚动 Clipmap 虚拟阴影图路径（15 阶段 VSM 流水线，启用阴影且未启用主光追阴影时使用）**：5 层级联（物理页宽 `[8, 16, 32, 64, 128] m`）$\times 8 \times 8 = 320$ 个虚拟页映射至 256 个物理瓦片池（`2048×4096 R32Sfloat`，上下双切片分离静态缓存与动态重绘），`Vsm::ClearMask` 与 `Vsm::Invalidate` 运行于 `RdgQueue::AsyncCompute`；9 条 VSM 帧内遍历、可见列表、砖块与三角形队列（`VSM_BVH_NODES_A/B`、`VSM_CLUSTER_CANDIDATES`、`VSM_VISIBLE_NEAR/FAR`、`VSM_NEAR/FAR_BRICKS`、`VSM_NEAR/FAR_TRIANGLES`）全部经 `env.transient_buffer_typed(...)` 迁入 `TransientBufferPool`。光栅片元（`vsm_raster`、`brick_shadow_frag`）在纹理镂空与 12 步 DDA 之前执行脏页校验与松弛 Early-Z 预检，Mesh 阶段预乘 `shadow_mvp`，SMRT 遮罩针对同物理页采样跳过重复页表查询。这些缓冲可与主可见性及 Lighting/GI 中生存区间互不重叠的缓冲共用物理堆。`VsmShadowState` 经 `get_or_init_with_retire` 托管绑定与退役，结合队列溢出根簇自愈回退、SMRT 接触硬化软阴影、远景 $\pm 720\text{ m}$ 级联 PCF 与近距 `VisBuffer64` 屏幕空间接触阴影。

[`RenderConfig::use_ray_scene`](../../crates/engine-render-api/src/config.rs) 将主阴影与二次表面查询分开协商。显式 `Vsm` 可和硬件反射并存。`Auto` 只有在支持硬件光追且没有指定阴影队列测试上限时才选择光追主阴影。关闭阴影时两条主阴影路径均不录制。显式请求 `Mega` 但设备不支持时会返回错误。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-shadow/
├── build.rs         # 24 个 Slang 目标 (含 3 变体 ray_shadow RT 目标与 21 个 VSM 剔除/分配/光栅/SMRT 目标)
└── src/
    ├── lib.rs       # RayShadow 与 VSM 各阶段 RenderSystem 实现及 ShadowMask 解析
    ├── vsm_state.rs # 按视口持有 VsmShadowState，按帧发布 VsmContext 与 RDG 句柄
    ├── culling.rs   # 索引实例剔除、BVH 阴影遍历、队列溢出校验与根割集自愈重试（Check 阶段跳过无用三角瞬态缓冲申请）
    ├── raster.rs    # Mesh Shader 集群/体素砖块（按 clusters_active 与 has_voxel_bricks 门控）与传统索引网格向近处物理瓦片池及远景级联光栅化
    ├── pipelines.rs # RayShadowPipeline / VsmPipelines 按后端惰性拆分编译与缓存
    └── schedule.rs  # add_shadow_systems 双后端条件图编排
```

- **12 个 Push Constant 精确尺寸（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`VsmTilePush` (24 B)、`VsmMarkPush` (40 B)、`RayShadowPush` (48 B)、`VsmInvalidPush` (48 B)、`ShadowDepthPush` (64 B)、`VsmAllocPush` (64 B)、`ShadowMaskPush` (64 B)、`ClusterShadowPush` (72 B)、`BrickShadowPush` (80 B)、`IndexedShadowPush` (88 B)、`ShadowWalkPush` (104 B)、`ShadowCullPush` (128 B)。

---

## 3. 核心算法与数学公式

### 3.1 `RayShadow` 太阳圆盘抖动与位移表面防自遮挡偏置（`shaders/shadow/ray_shadow.slang`）
- `MegaGeometryRayShadows` 通过 `ComputeStorageRead` 读取 `camera_buf`，从 `GpuCamera` 获取主光向量、光源角半径与帧号。以像素索引和帧号生成哈希种子，调用 [sampleDisk](../../shaders/sampling/sequence.slang) 按 $\varphi=2\pi u_x,\ \rho=\sqrt{u_y}$ 均匀采样圆盘，构造 $\mathbf{d}=\operatorname{normalize}(\mathbf{L}_\odot+r_\odot\mathbf{u}_{\rm disk})$。直接光 BRDF 仍按圆盘中心求值。背光表面仅在植被、Toon、次表面散射或薄层透射时发射，发光表面跳过。
- 位移曲面在可见性缓冲中已经细分，而 TLAS 可能仍表示基底网格。对带 `MAT_FLAG_TESSELLATE_DISPLACE` 的材质，先运行 `offsetSurface`，再沿法线增加 `clamp(displacement.x + displacement.y, 0, 0.35)` 米的起点偏移，降低代理几何造成的自遮挡。

### 3.2 VSM 静态/动态双切片缓存与溢出自愈（`shaders/shadow/vsm_*.slang`, `shaders/shadow/cluster_shadow_cull.slang`）
- **视口与帧边界**。每个使用 VSM 的视口在 `viewport.features` 保存深度缓冲（32 MiB）、双切片池图像（32 MiB）、远景深度图（16 MiB）及页账本，按视口的退役时间线归还绑定。不可变管线留在 `shared.features`。`VsmClearMask` 每帧只绑定一次资源，在 `prod::DynamicMask` 的受审计黑板槽发布 `VsmContext`。`VsmMark` 显式排在此后，后续阶段借用同一份上下文。相机、VSM 帧和七个页管理缓冲的 `RdgBufferId` 在绑定时取得，后续阶段直接复用。整图捕获时先注册再命名，可沿 `vsm_wanted_buf`、`vsm_mapping_buf` 等标签核对生产者和消费者。
- **帧常量**。[系统声明](../../crates/render-shadow/src/schedule.rs)用 `View` 与 `ShadowView` 区分相机和裁剪图帧。失效、标记、遍历、剔除、根簇重试和遮罩解析通过 `ComputeStorageRead` 读取 `camera_buf` 与 `vsm_frame_buf`。页分配只读后者，纯清零、队列检查和页合并均无需这两项。存在绘制时，近景光栅通过 `GraphicsStorageRead` 读取两项，远景只读相机，`VsmRaster::frame` 为零。
- **读写契约**。`VsmAllocate` 完整覆盖 320 项映射和 30 个掩码字，初始化只清持久标签。`ShadowCull` 声明读取 `WantedPages`，近景与远景光栅均向 RDG 声明读取蒙皮矩阵。`ShadowCheck` 和 `ShadowCheckRetry` 读取计数时保留生成阶段的三角形与砖块容量上限，跳过临时任务列表的申请。无体素时砖块上限为零。
- **回归记录**。`023ce5b` 开始将是否绑定任务列表误用作容量条件。只修正检查阶段的体素任务上限，就能让同一条 Afterlight 路线的阴影溢出从 40 帧降为 0。三个机位的原图统计和复现条件见[交付验证](../validation.md)。
- **无序 64-bit 静态签名与波前聚合作业**：`vsm_invalidate` 与 `vsm_mark` 采用波前聚合原子并增加 Clipmap 中心与远景视锥守卫，对落入虚拟页的静态实例计算可交换 `(Add, Xor)` 几何与 Alpha Cutout 版本哈希；相机平移滚动时命中的静态页直接复用上切片（`y + 0`），移动角色仅标记下切片（`y + 2048`）重绘并在 `VsmMerge` 中取 `max(static_depth, dynamic_depth)` 合成；体素砖块阴影 `brick_shadow_mesh` 以解析正交 `svp` + `invert3x3(model)` 和 `lane == 0` LDS 广播执行每砖初始化（ALU 减半）。
- **队列溢出恢复（`ShadowCheck -> ShadowRetry`）**：若某帧极端特写导致近/远簇或体素砖块候选队列溢出，`cs_check` 立即作废被截断的间接参数并触发 `CARGS_SHADOW_RETRY` 退回常驻根簇割集重剔除。若重试仍溢出，丢弃受影响的间接绘制并报告溢出，近景失败时使映射失效。

### 3.3 SMRT（Shadow Map Ray Tracing）接触硬化锥判据（`shaders/shadow/shadow_mask.slang`）
发射 6 条圆盘光线 $\times$ 3 步二次步进 $d_s = (s/3)^2 \frac{p_{\max}}{\tan\theta_\odot}$，按接触硬化半影锥判定遮挡：
$$\|\mathbf{r}\|\cdot d_s \tan\theta_\odot \le 1.35\cdot \max\!\Big((z_{\text{occ}} - z_q)\tan\theta_\odot,\ 1.15\,\Delta_{\text{texel}}\Big)$$
在 Clipmap 边界外以相对 Clipmap 中心距离按需惰性混入 12-tap Poisson PCF 远景级联（含 Reverse-Z `+0.00025` 偏置与统一 IGN 旋转），并叠乘 $55\text{ m}$ 内基于**线性视空间深度**的 4 步 `VisBuffer64` 屏幕空间微接触阴影。

---

## 4. 相关文档

- 太阳阴影时间降噪器（`TemporalShadow`）：[render-denoise.md](render-denoise.md)
- 多光源随机阴影（MegaLights）：[render-lighting.md](render-lighting.md)
