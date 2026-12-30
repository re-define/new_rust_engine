# `render-geometry` — 几何剔除、曲面细分与可见性光栅

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-geometry`
- **实现入口**　[schedule.rs](../../crates/render-geometry/src/schedule.rs) · [culling.rs](../../crates/render-geometry/src/culling.rs) · [raster.rs](../../crates/render-geometry/src/raster.rs) · [tessellation.rs](../../crates/render-geometry/src/tessellation.rs)

## 职责与边界

几何阶段把当前可见的几何页和实例转成深度与可见性记录。材质阶段依据记录重建表面，阴影和光追维护各自的可见性需求。

- **工作区依赖**　`engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`；依赖边界见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

输入包括实例、簇层级、视锥和可用的历史深度。剔除生成间接工作，软硬光栅共同写出可见性，后续阶段按记录解码。缺页时保留可显示的粗层并提交反馈。

### 协作模块与运行条件

`render-geometry` 驱动主可见性管线（共 **27 个着色器目标**　16 Compute + 11 Raster），将四类几何表示汇聚至 64 位原子可见性缓冲 `VisBuffer64`：

1. **GPUScene 脏补丁散射与双遍 Reverse-Z Hi-Z（`Phase::Main` & `Phase::Recovery`）**　Pass 1 利用上一帧 Hi-Z 剔除并将被遮挡实例/BVH 节点/集群暂存至延迟队列，构建中间 `HiZMid` 后在 Pass 2 复测补画新暴露几何并生成最终 `HiZFinal`（含可选 `closest` 最大值金字塔）。
2. **8 叉 BVH 64 线程双层融合遍历（`cluster_bvh`）**　在烘焙 `frontier` 位掩码引导下将单根节点一步寄存器展开至 $8 \times 8 = 64$ 个孙节点，结合抗剪切最大奇异值与轮廓切线锥误差选择水密 DAG 割集。
3. **硬件 Mesh Shader 三分箱 + 统一 24.8 定点软件微三角形混合光栅化**　硬件路径按单面不透明、双面不透明、Alpha Cutout/HLOD 抖动三分箱并由 RDG `MergeRenderPasses` 融合进单个 `vkCmdBeginRendering`（`vis_tri_frag` 将 `ddx/ddy` 外提至 `discard` 之前确保辅助通道梯度合法，`cluster_mesh` / `cluster_soft_rast` 将 `hasClusterRvtFoliageTrample` 外提至工作组级）；亚像素微三角形与曲面细分微三角形共享 `shaders/geometry/soft_rast_24_8.slang` 24.8 定点光栅化器（对扫描线整型边界强制钳制防止远距大三角形溢出），并通过 `shaders/core/common.slang` 的显式 FMA 变换（`preciseDot4`/`preciseMul4`/`preciseMul4x4`，覆盖 `resolveAssemblyEffective`、`skinning.slang` 与全部 5 个 `.precise()` 软光栅/细分着色器）弥补 Slang `-fp-mode precise` 不对 SPIR-V `OpMatrixTimesMatrix`/`OpVectorTimesMatrix`/`OpDot` 附带 `NoContraction` 的缺口，避免驱动在 FMUL+FADD 与 FFMA 间切换造成 1 ULP 跨帧/跨变体深度抖动；32 线程工作重分配由 `shaders/geometry/work_distribute_32.slang` 提供 Wave32 2 屏障/0 屏障快路径，剔除与间接发布（`cull_frustum`、`cluster_occlusion`、`tess_patch_split`、`ndag_abi::publish*`）采用波前原子聚合与松弛 `requestPage` 预检。
4. **双路径 Nanite Tessellation**　低倍细分（$\max(\text{tf}) \le 8$）走 `ClusterTessRast` 滑动缓存 Immediate Dice（八面体法线打包为 `uint` 并与 `sPrevVert` 共用 LDS 槽位）；高倍特写走 6 层递归 `TessPatchSplit`（Nießner & Loop 法线锥位移包围盒双遍 Hi-Z 剔除、`[32,1,1]` `cs_init_args` 与遮挡队列溢出上报）+ `TessPatchRasterize`，直接写回基底三角形 `VisBuffer64` 槽位。
5. **64 对数深度桶 SGGX `4×4×4` 稀疏体素砖块 3D DDA 与按需瞬态队列**　Subgroup 前缀和（`brick_depth_prefix` `s_wave[8]`）从前向后排序，按 $14\text{ px}$ 投影跨度分流硬件 Mesh Shader（近裁剪保守扩张、`vis_id` 与 `hlod` 紧致打包进 `rev_occ_bounds_vis` 并使用 7 槽 `PerPrimitiveEXT` `LOC0..=6`）与软件 32 路锁步存活环队列 12 步 DDA（循环尾加 `px_base` WAR 屏障）；全部 13 条帧内中间队列（`VIS_DEFERRED_OCC`、`VIS_BVH_NODES_A/B`、`VIS_BVH_DEFERRED`、`VIS_CLUSTER_CANDIDATES/DEFERRED`、`VIS_BRICK_VIS_UNSORTED`、`VIS_BRICK_SOFT_UNSORTED` 及 5 条 `TESS_*`）经 `env.transient_buffer_typed(...)` 接入 `TransientBufferPool` 与下游 Lighting/GI/Post 物理别名复用；体素砖块（`Prefix / Scatter* / SoftBricks / brick_mesh`）与曲面细分 Pass 分别由 `scene.has_voxel_bricks()` / `scene.has_tessellation()` 按需跳过。

### 计算方法与适用条件

#### `VisBuffer64` 64 位原子编码（`shaders/core/common.slang`）
$$\text{vis64} = \big(\operatorname{uint64}(\operatorname{asuint}(z_{\text{rev}})) \ll 32\big) \mid \text{vis\_id}$$
单条 `InterlockedMax` 同步完成 Reverse-Z 深度竞争与图元身份落盘；`vis_id >> 30` 区分 DAG/细分三角形（`0b00`）、SGGX 体素砖块（`0b01`）、传统间接网格（`0b10`）与直接传统网格（`0b11`），完整位域见 [data-structures-and-abi.md](../data-structures-and-abi.md)。

#### 轮廓切线锥屏幕误差与 64 线程双层融合 BVH 遍历（`shaders/geometry/ndag.slang`）
- **抗剪切奇异值上界**　$s(M) = \sqrt{\max_i\left(\|\mathbf{c}_i\|^2 + \sum_{j \neq i}|\mathbf{c}_i\cdot\mathbf{c}_j|\right)}$。
- **切线锥有效投影距离**　对视空间中心距 $d = \|\mathbf{c}\|$、深度 $z$、横向偏移 $l = \sqrt{\max(d^2 - z^2, 0)}$、切线长 $t = \sqrt{\max(d^2 - r^2, 0)}$：
  $$\cos\theta_{\mp} = \frac{z t \mp l r}{d^2}, \qquad d_{\text{eff}} = \operatorname{saturate}(\cos\theta_{\mp})\cdot \max([z - r,\ z + r],\ z_{\text{near}}), \qquad S = \frac{\text{lodScale}\cdot f_{\text{px}}}{d_{\text{eff}}}$$
  水密 DAG 切割判据：`parent.max_error * S.x > threshold >= cluster_error * S.x`。
- **双层融合预算**　给定队列节点数 $N$ 与工作组预算 $E$（$c = \min(N, E)$），将 $G_{\text{fused}} = \lfloor(8c - \min(N, 8c))/7\rfloor$ 个工作组升级为单次展开 64 孙节点的双层模式，省去整层全局队列读写往返。

#### Nießner & Loop 法线锥位移包围盒与递归曲面细分（`shaders/geometry/tess_patch_split.slang`）
在 6 层递归 `PatchSplit` 中，针对法线锥半角 $\alpha$（$\cos\alpha$）与最大位移量 $D$，沿各轴计算球冠极值：
$$A = \cos\alpha \cdot |c_n|, \quad B = \sqrt{(1 - \cos^2\alpha)(1 - c_n^2)}, \quad [\text{cap}_{\min}, \text{cap}_{\max}] = \big[A - B,\ |c_n| \ge \cos\alpha\ ?\ 1 : A + B\big]$$
据此扩张子补丁 AABB 执行 5 平面视锥与双遍 Hi-Z 遮挡剔除（Pass 1 用 `prev_model` 重投影并将被遮挡补丁暂存至 `OccludedPatches` 供 Pass 2 恢复），直至三边对称细分因子 $\max(\text{tf}) \le 14$ 送入 `[64, 1, 1]` `TessPatchRasterize` 求值 PN 曲面、RVT 高度图与纹理位移并执行 24.8 定点光栅化。

#### 64 桶体素排序与反转掩码 3D DDA（`shaders/geometry/brick_soft_rast.slang`）
- 对数深度桶 $b = \operatorname{clamp}\!\left(\left\lfloor \frac{\log_2(\operatorname{clamp}(z, 2, 2500)) - 1}{\log_2(2500) - 1}\times 64 \right\rfloor, 0, 63\right)$ 实现从前向后派发；
- 12 步 Amanatides-Woo DDA 利用烘焙时预先 `reverse_bits()` 的 64 位砖块占据字，以单条移位符号判定 `int64_t(rev64 << (x + 4*y + 16*z)) < 0` 测试体素命中，并通过 SGGX 微片卷积修正等效粗糙度：
  $$\alpha_{\text{eff}}^2 = \frac{\alpha_g^2 + \alpha_g\alpha_m + \alpha_m^2}{1 + \alpha_g\alpha_m + \alpha_g^2\alpha_m^2}$$

## 修改与扩展

修改簇或可见性位编码时，核对烘焙数据、CPU 容量、Slang 写入和材质解码。加入新的细分路径要同步边界、绕序、位移、历史失效和间接参数访问。

### 源码与资源契约

```text
crates/render-geometry/
├── build.rs            # 27 个 Slang 目标（5 个软光栅/细分 Compute 启用 .precise()；BRICK_FRAG_FRAG 注入 7 槽 PerPrimitiveEXT LOC0..=6）
└── src/
    ├── lib.rs          # Phase::{Main, Recovery}、RasterLists、深度桶前缀和与散射
    ├── pipelines.rs    # GeometryPipelines 核心管线 + 惰性子束 TessPipelines / BrickPipelines / AuditPipelines（无 Mesh Shader 时回退 null）
    ├── push.rs         # 15 个 Push Constant 结构体（16 B ~ 128 B）
    ├── culling.rs      # 实例剔除、ClusterSeed、8 叉 BVH 遍历与集群遮挡分流
    ├── raster.rs       # 硬件 Dynamic Rendering 批次录制、软件微三角形与体素砖块光栅化
    ├── tessellation.rs # TessClusters Immediate Dice + 6 层递归 TessPatchSplit + TessPatchRasterize
    └── schedule.rs     # add_visibility_systems 双遍 RenderSystemGraph 节点注册
```

- **Push Constants（`src/push.rs`）**　`DepthPrefixPush` (16 B)、`ScatterPush` (24 B)、`DepthScatterPush` (48 B)、`BrickMeshPush` (56 B)、`SoftRasterPush` (56 B)、`GeometryPush` (72 B)、`ClusterMeshPush` (72 B)、`HiZPush` (80 B)、`CullPush` (88 B)、`ClusterTessPush` (88 B)、`ClusterInstPush` (96 B)、`PatchRastPush` (96 B)、`ClusterBvhPush` (104 B)、`PatchSplitPush` (112 B)、`ClusterOccPush` (128 B)。

#### 可见性与 RDG 资源依赖

- 上述 13 个临时队列的 [缓冲键](../../crates/engine-render-api/src/products/buf.rs) 按可见性 8 项与细分 5 项划分。最终可见列表由帧槽保存，材质解析与 [DebugViewPass](render-post.md) 通过 `track_visibility_lists` 共享同一组 RDG 句柄。
- [剔除阶段](../../crates/render-geometry/src/culling.rs) 以 `ComputeStorageRead` 读取 `camera_buf`。簇实例播种、BVH 遍历与最终遮挡测试共享 `cluster_accesses` 的七项访问声明，每遍在层循环前解析一次共享句柄，各层追加输入、输出与延迟队列。
- [Hi-Z 构建](../../shaders/geometry/hiz_build.slang) 每次派发最多生成 5 级 mip。`HiZMid` 与 `HiZFinal` 仅在 `write_footer != 0` 的末次派发读取相机并写入本帧投影视图矩阵、世界位置和有效位；首组读取 `VisBuffer64`，后续分组读写同一深度金字塔。
- `raster::indexed_draws` 与 `cluster_draws` 分别录制传统索引与网格着色器命令。`hardware` 负责深度附件首次清零与后续加载，仅在实际绘制时登记 `GraphicsStorageRead` 相机、材质、VT/SVT 页表与 RVT 图集（空场景仍保留深度清零）；开启 `raster_audit` 时额外登记经 `cam.vis_frame_bda` 间接读取的反馈表描述符。
- 软件三角形与体素砖块均以计算着色器读取相机。`SoftTriangles` / `RecoverySoftTriangles` 额外读取 `Materials` 与 `RvtPages`（植被踩踏经相机描述符间接读取当前帧 RVT 表、各卷页表与图集）；软件体素无此依赖。
- 曲面细分通过 `tess_inputs` 共享相机、实例、蒙皮与两张细分查找表的读取声明；仅初始化分裂参数或播种遮挡补丁的派发不读取相机。直接细分与叶片光栅读取材质及 VT/SVT/RVT 数据，递归分裂额外登记历史模型矩阵，六层复用同一组 RDG 资源编号。恢复播种仅提交遮挡补丁、分裂队列与计数器地址，保持 `PatchSplitPush` 布局一致。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

在遮挡边缘、近裁剪面和快速移动镜头处查裂缝、跳变和漏绘。对照软硬路径的同像素深度和标识，结合请求数、溢出帧、细分任务数定位异常。

### 关联文档

- 核心位域与缓冲布局：[data-structures-and-abi.md](../data-structures-and-abi.md)
- `.ndag` v13 几何与 SGGX 体素离线烘焙：[engine-assets.md](engine-assets.md)
- 无裂缝 `TessellationTable` 与流式页安装：[engine-render-core.md](engine-render-core.md)
- 下游材质分箱与位移重心逆解：[render-material.md](render-material.md)
