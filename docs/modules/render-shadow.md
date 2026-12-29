# `render-shadow` — 硬件光追主阴影与 5 级联滚动虚拟阴影图（VSM）

- **所属层级**：Layer 3 — 去中心化渲染特性层（Dual-Backend Primary Directional Shadows: RayQuery & 5-Cascade Scrolling VSM）
- **Crate 路径**：`crates/render-shadow`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与双后端架构

`render-shadow`（共编译 **20 个着色器目标**：13 Compute + 7 Raster）向黑板统一交付 `prod::ShadowMask`，并根据硬件光追激活态在两条互斥路径间零浪费切换：

1. **硬件光追阴影路径（`RayShadow`，当 `rays.primary() != 0` 时启用，运行于 `RdgQueue::AsyncCompute`）**：单 Pass 8×8 Morton 瓦片 `RayQuery` 太阳圆盘软阴影（`prod::ShadowMask` 标记 `async = true`），此时**完全不初始化 `VsmShadowState`，立省 ~118 MiB VSM 持久池显存**。
2. **5 级联滚动 Clipmap 虚拟阴影图路径（15 阶段 VSM 流水线，无光追时启用）**：5 层级联（物理页宽 `[8, 16, 32, 64, 128] m`）$\times 8 \times 8 = 320$ 个虚拟页映射至 256 个物理瓦片池（`2048×4096 R32Sfloat`，上下双切片分离静态缓存与动态重绘），`Vsm::ClearMask` 与 `Vsm::Invalidate` 运行于 `RdgQueue::AsyncCompute`；9 条 VSM 帧内遍历、可见列表、砖块与三角形队列（`VSM_BVH_NODES_A/B`、`VSM_CLUSTER_CANDIDATES`、`VSM_VISIBLE_NEAR/FAR`、`VSM_NEAR/FAR_BRICKS`、`VSM_NEAR/FAR_TRIANGLES`）全部经 `env.transient_buffer_typed(...)` 迁入 `TransientBufferPool`（单帧节省 ~19 MiB 持久缓冲并与主可见性及 Lighting/GI 物理堆别名复用，实测 VSM 瞬态缓冲别名节省 **315.38 MiB+** 且在光追模式下零占用；`VsmShadowState` 经 `get_or_init_with_retire` 托管实现零 Bindless 泄漏），结合队列溢出根簇自愈回退、SMRT 接触硬化软阴影、远景 $\pm 720\text{ m}$ 级联 PCF 与近距 `VisBuffer64` 屏幕空间接触阴影。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-shadow/
├── build.rs         # 20 个 Slang 目标 (含 ray_shadow RT 目标与 19 个 VSM 剔除/分配/光栅/SMRT 目标)
└── src/
    ├── lib.rs       # RayShadow 与 VSM 各阶段 RenderSystem 实现及 ShadowMask 解析
    ├── vsm_state.rs # VsmShadowState (~118 MiB 惰性分配双切片物理池、远景图与页缓存账本) 及模块私有 VsmResources
    ├── culling.rs   # 静态投射物 64-bit 签名失效检测、BVH 阴影遍历、队列溢出校验与根割集自愈重试（Check 阶段跳过无用三角瞬态缓冲申请）
    ├── raster.rs    # Mesh Shader 集群/体素砖块（按 supports_mesh_shader 与 has_voxel_bricks 精确门控）与传统索引网格向近处物理瓦片池及远景级联光栅化
    ├── pipelines.rs # RayShadowPipelines / VsmShadowPipelines 按后端惰性拆分编译与缓存
    └── schedule.rs  # add_shadow_systems 双后端条件图编排
```

- **12 个 Push Constant 精确尺寸（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`VsmTilePush` (24 B)、`VsmMarkPush` (40 B)、`RayShadowPush` (48 B)、`VsmInvalidPush` (48 B)、`ShadowDepthPush` (64 B)、`VsmAllocPush` (64 B)、`ShadowMaskPush` (64 B)、`ClusterShadowPush` (72 B)、`BrickShadowPush` (80 B)、`IndexedShadowPush` (88 B)、`ShadowWalkPush` (104 B)、`ShadowCullPush` (128 B)。

---

## 3. 核心算法与数学公式

### 3.1 `RayShadow` 太阳圆盘抖动与位移表面防自遮挡偏置（`shaders/shadow/ray_shadow.slang`）
- 对太阳角半径 $r_\odot$ 采用时空蓝噪声驱动的 Vogel 圆盘采样构造抖动光线 $\mathbf{d} = \operatorname{normalize}(\mathbf{L}_\odot + r_\odot\mathbf{u}_{\text{disk}})$；对非植被、非 Toon、非次表面的背光像素直接短路跳过发射，并单次读取复用材质属性消除重复加载。
- 当接收表面材质含有 `MAT_FLAG_TESSELLATE_DISPLACE` 时（`VisBuffer64` 几何已经过曲面细分位移，而 TLAS 仍为基底网格），沿几何法线自动补偿最大正位移偏置 `disp_bias`，根除位移凸起自阴影伪影。

### 3.2 VSM 静态/动态双切片缓存与溢出自愈（`shaders/shadow/vsm_*.slang`, `shaders/shadow/cluster_shadow_cull.slang`）
- **无序 64-bit 静态签名与波前聚合作业**：`vsm_invalidate` 与 `vsm_mark` 采用波前聚合原子并增加 Clipmap 中心与远景视锥守卫，对落入虚拟页的静态实例计算可交换 `(Add, Xor)` 几何与 Alpha Cutout 版本哈希；相机平移滚动时 >95% 静态页直接复用上切片（`y + 0`），移动角色仅标记下切片（`y + 2048`）重绘并在 `VsmMerge` 中取 `max(static_depth, dynamic_depth)` 合成；体素砖块阴影 `brick_shadow_mesh` 以解析正交 `svp` + `invert3x3(model)` 和 `lane == 0` LDS 广播执行每砖初始化（ALU 减半）。
- **体素检查容量**。检查阶段只读取任务计数，无需分配体素任务列表。普通检查和根簇重试检查都要使用与生产阶段相同的队列容量，只有场景不含体素砖时才将体素容量设为 0。
- **零残缺阴影自愈（`ShadowCheck -> ShadowRetry`）**：若某帧极端特写导致近/远簇或体素砖块候选队列溢出，`cs_check` 立即作废被截断的间接参数并触发 `CARGS_SHADOW_RETRY` 退回常驻根簇割集重剔除，绝不让缺面阴影污染跨帧静态瓦片缓存。

### 3.3 SMRT（Shadow Map Ray Tracing）接触硬化锥判据（`shaders/shadow/shadow_mask.slang`）
发射 6 条圆盘光线 $\times$ 3 步二次步进 $d_s = (s/3)^2 \frac{p_{\max}}{\tan\theta_\odot}$，按接触硬化半影锥判定遮挡：
$$\|\mathbf{r}\|\cdot d_s \tan\theta_\odot \le 1.35\cdot \max\!\Big((z_{\text{occ}} - z_q)\tan\theta_\odot,\ 1.15\,\Delta_{\text{texel}}\Big)$$
在 Clipmap 边界外以相对 Clipmap 中心距离按需惰性混入 12-tap Poisson PCF 远景级联（含 Reverse-Z `+0.00025` 偏置与统一 IGN 旋转），并叠乘 $55\text{ m}$ 内基于**线性视空间深度**的 4 步 `VisBuffer64` 屏幕空间微接触阴影。

---

## 4. 相关文档

- 太阳阴影时间降噪器（`TemporalShadow`）：[render-denoise.md](render-denoise.md)
- 多光源随机阴影（MegaLights）：[render-lighting.md](render-lighting.md)
