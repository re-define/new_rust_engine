# 系统性运行时虚拟纹理（UE6-Modeled Runtime Virtual Texture · RVT）技术手册

> **覆盖层级**：[`engine-assets`](./modules/engine-assets.md)（`MaterialFlags::RVT_*`）$\to$ [`engine-shader-build`](./modules/engine-shader-build.md)（25 个 Rust↔Slang 共享 ABI 结构体）$\to$ [`engine-rdg`](./modules/engine-render-core.md)（`GpuSystemGraph::track_image` + `VERTEX_SHADER` Sync2 屏障）$\to$ [`engine-render-core`](./modules/engine-render-core.md)（`RvtWorld` / `RuntimeVirtualTexture` / `RvtGpuRuntime`）$\to$ [`render-material`](./modules/render-material.md)（`RvtBakeStage` + `shaders/rvt_bake.slang`）$\to$ [`render-geometry`](./modules/render-geometry.md)（顶点位移消费）$\to$ [`scene-meadow`](./modules/scene-meadow.md) & [`scene-kovir`](./modules/scene-kovir.md)  
> **虚幻 6 源码对照**：`Engine/Source/Runtime/Engine/Public/VT/RuntimeVirtualTextureEnum.h` · `Engine/Source/Runtime/Renderer/Private/VT/{RuntimeVirtualTextureProducer,RuntimeVirtualTextureSceneProxy,RuntimeVirtualTextureRender}.*`（详见 [UE6 Virtual Texturing 源码审计](./ue6-audit/modules/virtual-texturing.md)）  
> **关联专题**：[风格化渲染管线与 `scene-meadow` 手册](./stylized-meadow.md) · [`render-material` 模块手册](./modules/render-material.md) · [`engine-render-core` 模块手册](./modules/engine-render-core.md)

本文档系统阐述 `NewRustEngine` 严格参照 **Unreal Engine 5.10 / 6.0 RVT 架构**实现的一整套**通用、零耦合、按需懒分配的系统性 Runtime Virtual Texture（RVT）子系统**。在未注册 `RvtWorld` 的写实城市等场景（如 `scene-afterlight`）中，RVT 分配 **0 字节显存**、记录 **0 个 RDG Pass**、保持 **0 额外开销**；在自然开放世界与风格化交互场景（`scene-kovir`、`scene-meadow`）中，它以同一套分页基础设施统一承载 **O(1) 地形着色缓存、零 Overdraw 贴花与车辙/马道、草地与地形无缝色块融合、巨石/遗迹 Mesh-to-Terrain 高度接触混合，以及无限范围高精度 3D 雪地足迹 GPU 顶点位移与 4-Tap 有限差分法线**。

---

## 1. 与 Unreal Engine 6 RVT 架构的逐项对照

| UE6 源码组件 / 机制 | 本引擎实现位置 | 工程设计与核心契约 |
| :--- | :--- | :--- |
| `URuntimeVirtualTextureComponent` & `FRuntimeVirtualTextureSceneProxy` | [`crates/engine-render-core/src/virtual_texture/rvt.rs`](../crates/engine-render-core/src/virtual_texture/rvt.rs) (`RvtWorld`, `RvtVolumeDesc`, `RvtFramePacket`) | 纯数据驱动 ECS 资源（最多 `RVT_MAX_VOLUMES = 4` 个世界空间体积）；支持静态/动态世界印章、脏矩形失效与 `RequestPreload` 主动预热 |
| `ERuntimeVirtualTextureMaterialType` | `RvtMaterialType` (`BaseColorNormalRoughness` / `WorldHeightDisplacement` / `SurfaceAndHeight`) | 物理层按需分配：`Layer 0 = Color (RGBA8)`、`Layer 1 = OctNormal + Rough + Metal (RGBA8)`、`Layer 2 = WorldHeight + DispDelta + CavityAO + Valid (RGBA16F)` |
| `FVirtualTextureFeedback` 统一反馈流 | [`crates/engine-render-core/src/layout.rs`](../crates/engine-render-core/src/layout.rs) (`rvt::FEEDBACK_SLOT_BASE = 2044`) + [`shaders/virtual_texture.slang`](../shaders/virtual_texture.slang) | 复用现有 `svt_feedback_buf` 与异步 Transfer 回读，从 11-bit `vt_id`（`0..2047`）顶端保留 `[2044..2047]` 专供 4 个 RVT 体积，**零额外回读缓冲与 DMA Pass** |
| `r.VT.RVT.DirtyPagesKeptMappedFrames = 8` | `RVT_DIRTY_PAGES_KEPT_MAPPED_FRAMES = 8` + `dirty_frame` 防饥饿轮转老化 | 活跃脏瓦片在 8 帧窗口内**保留页表映射原地重烘**（脚步雕刻与季节变换零闪烁）；冷门脏瓦片直接淘汰释放槽位；连续每帧全量失效时按 `dirty_frame ASC` 轮转，杜绝精细 Mip-0 饥饿 |
| 子先于父 `(frame << 4) + mip` LRU 淘汰 | `PageLru` (`rvt.rs`) + `pinned_root` 常驻根页 | 淘汰低频细 Mip 子页优先于粗 Mip 祖先，常驻根页永不淘汰，确保未烘焙页在页表中 $O(1)$ 自动回退至最近常驻祖先 |
| `FRuntimeVirtualTextureSceneProxy::RequestPreload` | `RvtWorld::request_preload` + `drain_frame_packet` 相机移步自动预热 | 角色踩雪落脚或相机大幅移动前提前点亮周边 Mip 0 / Mip 2 瓦片，消除快速奔跑时的滞后感 |
| `RuntimeVirtualTextureRender.cpp` 顶视正交光栅 + 合并写池 | [`crates/render-material/src/rvt_bake.rs`](../crates/render-material/src/rvt_bake.rs) (`RvtBakeStage`) + [`shaders/rvt_bake.slang`](../shaders/rvt_bake.slang) | 两步 GPU 瓦片烘焙：`RvtRasterTile_{i}`（`136×136` 共享暂存 MRT 顶视 Reverse-Z 光栅，直接复用 `evaluateSurface()`）$\to$ `RvtFinalizeTile_{i}`（Compute 叠加 4 类 `GpuRvtStamp` 写入持久物理图集） |
| 零耦合模块边界与资源验证 | `RvtBakeStage` 零 `engine-rhi-vulkan` 依赖 + `GpuSystemGraph::track_image` + `RvtGpuRuntime::declare_resources` | 全自动 Sync2 屏障（`ColorAttachmentWrite -> ShaderSampledRead -> ComputeStorageWrite -> VERTEX/FRAGMENT/COMPUTE ShaderSampledRead`），`--validate-resources` 实测 `faults: 0` |

---

## 2. 端到端单帧架构与数据流

```mermaid
flowchart LR
    subgraph GT["Game Thread (ECS & Scene Systems)"]
        Vol["RvtWorld 资源\n• 注册 RvtVolumeDesc (最多 4 体积)\n• add_static_stamp / add_dynamic_stamp\n• invalidate_rect / invalidate_all / request_preload"]
        Drain["EngineRuntime::extract_render_snapshot\nRvtWorld::drain_frame_packet(cam_pos)\n(自动附加相机周缘 Mip0/Mip2 Preload)"]
        Vol --> Drain
    end

    subgraph RT["Render Thread (TextureStreaming & InstanceSync)"]
        Sync["GpuSceneCache::sync_instances\n收集所有 MAT_FLAG_RVT_WRITER 传统索引绘制\n(RvtWriterDraw + 世界包围球)"]
        Tick["RvtGpuRuntime::tick_and_upload\n1. 路由统一 VT 反馈 (vt_id >= 2044)\n2. 应用全量失效 / SurfacePool 编辑 / SVT 刷新 / 脏矩形 / Preload\n3. 调度预算内 RvtBakeJob (含 2× 脏刷新突发上限 32)\n4. Staging 上传页表 SSBO + 写 rvt_stamps_buf / rvt_table_buf"]
        Sync --> Tick
    end

    subgraph GPU["GPU RDG 流水线 (Vulkan 1.3 · Sync2 全自动同步)"]
        BakeA["RvtBake::RvtRasterTile_i (GraphicsSecondary)\n136×136 共享暂存 MRT (Color/NormalRough/Height + Rev-Z Depth)\n顶视正交光栅 RVT_WRITER 网格并调用 evaluateSurface()"]
        BakeB["RvtBake::RvtFinalizeTile_i (Compute 17×17×1 WG)\n叠合 SnowFootprint / ColorDecal / TrackGroove / HeightSculpt\n写入持久 2176×2176 物理图集"]
        Geo["HardwareRaster / RecoveryHardwareRaster (vs_main)\nCase 4: rvtSampleDisplacementDelta 驱动顶点法向位移"]
        Mat["MaterialShadeBin_* (material_resolve + material_eval)\n• Case 1: O(1) 地形表面缓存\n• Case 2: 草地 RVT 融地着色\n• Case 3: 巨岩/道具 Mesh-to-Terrain 接触混合\n• Case 4: 4-Tap 有限差分法线 + Cavity AO\n• 写入统一 svt_feedback_buf (vt_id = 2044..2047)"]
        BakeA --> BakeB --> Geo --> Mat
    end

    Drain --> Tick
    Tick --> BakeA
    Tick --> BakeB
    Mat -. "FrameOutput 异步 Transfer 回读 (N+2 帧)" .-> Tick
```

---

## 3. 核心数据结构、ABI 与精确坐标数学

### 3.1 共享 Rust ↔ Slang GPU ABI（[`crates/engine-shader-build/src/structs.rs`](../crates/engine-shader-build/src/structs.rs)）

全部 RVT 结构体纳入 `SHARED_STRUCTS`（共 25 项），编译期同时锁定 Rust `size_of` 与 Slang `engine_structs.slang` 字节偏移：

| 结构体 | 大小 | 布局与核心字段 |
| :--- | :---: | :--- |
| `GpuCamera`（扩展） | **864 B** | 新增 `rvt_table_bda: u64`（非 RVT 场景恒为 `0`，着色器 O(1) 短路跳过）+ `rvt_pad: u64` |
| `GpuRvtStamp` | **64 B** | `center_extents` (`xy` 世界中心、`zw` 沿向/横向半轴)、`dir_strength` (`xy` 单位前向、`z` 深度或权重、`w` 雪垄高或柔边)、`color_rough`、`meta` (`kind`, `vol_mask`, `cavity_ao`, `extra`) |
| `GpuRvtVolume` | **96 B** | `world_bounds` (`origin_xz, 1/span, span`)、`dims_and_id` (`virt_res, mip_count, phys_tpr, fb_vt_id`)、`atlas_slots_flags` (`color_s, normal_s, height_s, flags`)、`height_and_blend` (`min_y, max_y, blend_h, stamp_cnt`)、`page_table_bda`、`stamps_bda` |
| `GpuRvtVolumeTable` | **400 B** | 16 B 头（`volume_count`, `active_surface_vol`, `active_height_vol`, `pad0`）+ `GpuRvtVolume[4]`（`4 × 96 B = 384 B`） |

### 3.2 材质标志位契约（[`crates/engine-assets/src/types.rs`](../crates/engine-assets/src/types.rs) & [`shaders/common.slang`](../shaders/common.slang)）

| 标志位 | Bit | 语义与组合行为 |
| :--- | :---: | :--- |
| `MaterialFlags::RVT_SAMPLE_SURFACE` | `1 << 7` | 采样 RVT Surface 物理栈（`Color + NormalRough`） |
| `MaterialFlags::RVT_SAMPLE_HEIGHT` | `1 << 8` | 采样 RVT Height 物理栈（`BaseWorldHeight + DispDelta + CavityAO`） |
| `MaterialFlags::RVT_WRITER` | `1 << 9` | 实例作为写入源在 `RvtRasterTile` 中顶视光栅烘焙至 RVT 物理瓦片 |

不同标志组合在着色器中零硬编码派生出四种通用角色：
- `RVT_WRITER | RVT_SAMPLE_SURFACE | RVT_SAMPLE_HEIGHT`：地形主体（烘焙入 RVT + 主视口 O(1) 缓存读取 + 顶点位移 + 4-Tap 法线）；
- `RVT_SAMPLE_SURFACE`（非 Writer）：草地/低矮植被（Case 2 继承脚下 RVT 地面色彩）；
- `RVT_SAMPLE_SURFACE | RVT_SAMPLE_HEIGHT`（非 Writer）：巨石、废墟、树根等地面嵌入道具（Case 3 高度接触混合）。

### 3.3 `136×136` 无缝带边界物理瓦片与精确对齐公式

与 SVT 严格共用物理块几何规格：内区有效尺寸 $T_{\text{in}} = 128\text{ px}$、四周无缝过渡边界 $B = 4\text{ px}$、物理步距 $T_{\text{stride}} = 136\text{ px}$。当物理图集配置为 $16 \times 16 = 256$ 物理瓦片时，每层物理图集尺寸为 $2176 \times 2176$：
- `Color` (`RGBA8_UNORM`): $18.06\text{ MiB}$
- `NormalRough` (`RGBA8_UNORM`): $18.06\text{ MiB}$
- `HeightDisp` (`RGBA16F`): $36.13\text{ MiB}$
- 三层合计仅 **$72.25\text{ MiB}$**，即可为 $8192^2$ 虚拟分辨率（如 `256 m × 256 m` 上达到 **$3.125\text{ cm/texel}$**，`512 m × 512 m` 上达到 **$6.25\text{ cm/texel}$**）提供完整按需缓存！

对第 $m$ 层、瓦片坐标 $(t_x, t_y)$ 的页（设该层每边瓦片数 $D_m = \max(D_0 \gg m, 1)$，单瓦片内区世界边长 $L_m = W / D_m$），其边界扩展量与光栅/结算世界覆盖框为：

$$
\Delta_{\text{border}} = L_m \cdot \frac{B}{T_{\text{in}}} = \frac{L_m}{32}, \qquad
\mathbf{b}_{\min} = \mathbf{o}_{xz} + (t_x, t_y) L_m - (\Delta_{\text{border}}, \Delta_{\text{border}}), \qquad
\mathbf{b}_{\text{span}} = \left(L_m + 2\Delta_{\text{border}},\; L_m + 2\Delta_{\text{border}}\right)
$$

在 `vs_rvt_bake` 与 `cs_rvt_finalize` 中，纹素中心 $\text{tid} \in \{0,\dots,135\}^2$ 映射到世界 XZ 坐标：

$$
\mathbf{w}(\text{tid}) = \mathbf{b}_{\min} + \frac{\text{tid} + (0.5, 0.5)}{136.0} \odot \mathbf{b}_{\text{span}}
$$

代入 $\text{tid} = (4, 4)$ 可直接验证：

$$
\mathbf{w}(4, 4) = \mathbf{o}_{xz} + (t_x, t_y) L_m - \frac{4}{128} L_m + \frac{4.5}{136} \cdot \frac{136}{128} L_m = \mathbf{o}_{xz} + \left(t_x + \frac{0.5}{128},\; t_y + \frac{0.5}{128}\right) L_m
$$

这与采样端 `rvtResolvePhysicalUv` 中的物理 UV 映射

$$
\mathbf{u}_{\text{phys}} = \frac{(p_x, p_y) \cdot 136 + (4, 4) + \operatorname{clamp}\!\bigl(\mathbf{u}\cdot R_m - (r_x, r_y)\cdot 128,\; -3.5,\; 131.5\bigr)}{P_{\text{row}} \cdot 136}
$$

达到**亚像素零偏移完全一致**，彻底消除跨瓦片接缝、半纹素漂移以及 8× 各向异性采样或 4-Tap 有限差分越界渗色。

### 3.4 页表祖先回退、防饥饿脏老化与统一 VT 反馈路由

1. **统一 32-bit 反馈键路由**：`layout::svt::SLOT_BITS = 11` 支持 $0 \dots 2047$ 个槽位，RVT 固定占用顶端 `FEEDBACK_SLOT_BASE = 2044` 至 `2047`。采样器在 `rvtSampleSurface` / `rvtSampleHeight` / `rvtApplyHeightDetail` 中经 $8\times 8$ 时域抖动调用 `emitSvtFeedbackKey(2044 + vol_idx, req_mip, tx, ty, ...)` 写入 `svt_feedback_buf`。下帧回读后，`RvtGpuRuntime::tick_and_upload` 过滤 `vt_id >= 2044` 路由至对应体积，SVT 主系统自然忽略越界槽位。
2. **`DirtyPagesKeptMapped` 与防饥饿轮转老化（`rvt.rs`）**：
   - 当脏矩形覆盖已常驻页时，若该页属于常驻根页或距上次命中不足 `8` 帧（`frame - last_frame <= 8`），则保持页表映射并标记 `dirty = true`，仅在其由干净转为脏时记录 `dirty_frame = Some(frame)`（重复失效绝不覆盖旧时间戳）；否则直接淘汰回收物理槽位。
   - 调度排序键为 `(dirty_rebake DESC, dirty_frame ASC, mip DESC, weight DESC, key ASC)`：保证连续每帧动态天气/季节刷新时全部常驻瓦片按“最久未刷新优先”公平轮转，并在 `dirty_pages.len() > base_budget` 时自动开启 $2\times$（上限 32 瓦片/帧）脏刷新突发预算，1–2 帧内即可同步完成整片可见地形过渡。
3. **页表 $O(1)$ 祖先回退**：每次槽位变更后自顶（根页）向下递推重建页表：

$$
\text{PT}[m, t_x, t_y] = \begin{cases}
\operatorname{pack}(p_x, p_y, m), & (m, t_x, t_y) \in \text{Resident} \\
\text{PT}[m + 1,\; t_x \gg 1,\; t_y \gg 1], & \text{otherwise}
\end{cases}
$$

---

## 4. 两阶段 GPU 瓦片烘焙器与四类世界印章

### 4.1 Pass A：`RvtRasterTile_{i}`（`vs_rvt_bake` + `fs_rvt_bake`）

- **正交投影与 Reverse-Z 顶层胜出**：在 `136×136` 共享暂存 MRT 上配置 `CullMode::None` 与 `CompareOp::Greater`（深度清零 `0.0`），顶点着色器将写入源的绝对世界坐标直接投影为：
  $$\text{ndc}_{xy} = 2 \cdot \frac{\mathbf{p}_{\text{abs}, xz} - \mathbf{b}_{\min}}{\mathbf{b}_{\text{span}}} - (1, 1), \qquad \text{ndc}_z = \operatorname{saturate}\!\left(\frac{p_{\text{abs}, y} - y_{\min}}{\max(y_{\max} - y_{\min}, 1.0)}\right)$$
  更高表面映射至更大 $\text{ndc}_z$ 并胜出深度测试，使多段重叠地表或坡体自然保留顶层表面。
- **共享材质求值与零反馈污染**：`fs_rvt_bake` 以 `#define RVT_BAKE_PASS 1` 引入 [`shaders/material_eval.slang`](../shaders/material_eval.slang) 并强制置 `vf.svt_feedback_bda = 0`（保持全局缓冲严格只读），直接调用与主视口完全一致的 `evaluateSurface<MATERIAL_BIN_COUNT>` 写出 `Color`（sRGB + valid）、`NormalRough`（八面体法线 + 粗糙度 + 金属度）与 `HeightDisp`（`abs_wp.y, 0.0, 1.0, 1.0`）。

### 4.2 Pass B：`RvtFinalizeTile_{i}`（`cs_rvt_finalize`，`17×17×1` 线程组）

读取 `136×136` 暂存 MRT，遍历 `rvt_stamps_buf`（最多 `RVT_MAX_STAMPS = 256`）中 `volume_bit` 命中且距离裁剪通过的世界印章，支持四种通用印章模式：

| `RvtStampKind` | 编号 | 物理数学模型与通道输出 |
| :--- | :---: | :--- |
| **`SnowFootprint`** | `0` | 沿步进方向定向椭圆半径 $r$：$r < 1$ 下压靴坑 $\Delta y = \min(\Delta y, d_{\text{pit}}(1-r^2)^{0.80})$ + 空腔 AO + 冷冰蓝着色；$1 \le r < 1.85$ 挤出周围雪垄 $\Delta y = \max(\Delta y, h_{\text{rim}}\sin^{1.15}(\pi\frac{r-1}{0.85}))$ |
| **`ColorDecal`** | `1` | 零 Overdraw 世界空间颜色/粗糙度柔边贴花（土路、苔斑、泥渍、焦痕），直接烘入 Surface 瓦片，运行时完全零额外绘制开销 |
| **`TrackGroove`** | `2` | 定向胶囊段车辙/马蹄泥道沟槽：中央凹槽下压 + 泥浆变暗/高粗糙度，两侧 $1 \le d_{\text{seg}} < 1.65$ 堆起泥土路肩 |
| **`HeightSculpt`** | `3` | 平滑径向/椭圆高度雕刻与空腔遮蔽叠加，用于实时弹坑或地形微雕 |

结算后直接写入持久物理图集目标偏移 `(phys_tx * 136 + tid.x, phys_ty * 136 + tid.y)`，并在 RDG 中自动插入 `ComputeStorageWrite -> ShaderSampledRead (VERTEX | FRAGMENT | COMPUTE)` Sync2 屏障。

---

## 5. 四类着色器消费场景

1. **Case 1 · O(1) 地形表面缓存（`material_eval.slang`）**：标记 `RVT_WRITER | RVT_SAMPLE_SURFACE` 的地形表面在主视口与二次光追路径直接以单次 `rvtSampleSurface` 读出烘焙好的 4 层三平面山地、风化土路或季节调色板结果，替代每像素 12+ 次三平面 VT 采样。
2. **Case 2 · 草地与地形无缝色块融合（`material_eval.slang`）**：标记 `RVT_SAMPLE_SURFACE`（非 Writer）的草丛/灌木从 RVT Surface 读取脚下地面实时色彩作为根部基准色 `base_patch`，使其自动继承绿草斑块、磨损土路边缘与季节变色。
3. **Case 3 · 巨岩 / 道具 Mesh-to-Terrain 高度接触混合（`material_eval.slang`）**：标记 `RVT_SAMPLE_SURFACE | RVT_SAMPLE_HEIGHT`（非 Writer）的岩石/遗迹计算像素高出地表的高度差 $\Delta h = p_{\text{abs}, y} - (h_{\text{world}} + h_{\text{disp}})$；在 $\Delta h < h_{\text{blend}}$（如 `0.42 m`）范围内平滑融合脚下地形的 RVT 反照率、粗糙度与法线，彻底消除刚体插地硬边。
4. **Case 4 · 分页高精度 GPU 顶点位移与 4-Tap 法线（`geometry_vis.slang` + `material_resolve.slang` + `material_eval.slang`）**：
   - 顶点阶段（光栅与双帧运动矢量重建同步调用 `rvtSampleDisplacementDelta`）读取 Mip 0 `HeightDisp.g` 并沿顶点法线位移；
   - 像素阶段调用 `rvtApplyHeightDetail` 在物理瓦片 `4 px` 边界安全范围内以 $1.5\text{ texel}$ 步长做 4-Tap 中心差分扰动法线 $\mathbf{n}_w \gets \operatorname{normalize}(\mathbf{n}_w + (-1.45\,\partial h/\partial x, 0, -1.45\,\partial h/\partial z))$ 并叠乘 `HeightDisp.b` 空腔 AO。

---

## 6. 多场景集成与 RTX 5070 真机实测基线

以下数据均由当前主干代码在 **NVIDIA GeForce RTX 5070（1280×720、`--benchmark 60 --validate-resources`）** 实测采得：

| 场景包 | RVT 体积规格与消费用例 | 帧率 / 平均帧时 | `TexturePool` 显存 | RVT 运行时遥测（`RVT Physical`） | 资源生命周期验证 |
| :--- | :--- | :---: | :---: | :--- | :---: |
| **`afterlight`**（Port Meridian） | 未注册 `RvtWorld`（零侵入基准对照） | **99.5 FPS** (`10.05 ms`) | **`44.88 MiB`**（+0 MiB） | `Volumes 0 \| Writers 0 \| Resident 0/0 \| Baked 0/f` | `343,963 refs`, **`faults: 0`** |
| **`kovir`**（Valdrest Fjord） | `512 m × 512 m` · `8192²`（`6.25 cm/texel`）：缓存 4 层三平面雪峰山地 + 凯尔皮马道 `TrackGroove` 泥泞车辙 | **167.7 FPS** (`5.96 ms`) | **`117.15 MiB`**（+72.27 MiB） | `Volumes 1 \| Writers 48 \| Resident 256/256 \| Baked 16/f \| Invalidations 691` | `85,944 refs`, **`faults: 0`** |
| **`meadow`**（Stylized Diving Bell Meadow） | `256 m × 256 m` · `8192²`（`3.125 cm/texel`）：O(1) 地形 + 零 Overdraw 土路 `ColorDecal` + 760 簇草地 RVT 融地 + 巨岩接触混合 + 冬季 3D `SnowFootprint` 位移 | **214.0 FPS** (`4.67 ms`) | **`117.15 MiB`**（+72.27 MiB） | `Volumes 1 \| Writers 1 \| Resident 256/256 \| Baked 2/f \| Dirty 0 \| Evicted 2` | `34,141 refs`, **`faults: 0`** |

### 验证与回归命令

```powershell
# 1. RVT 单元测试（祖先回退、DirtyPagesKeptMapped、LRU 淘汰、防饥饿轮转老化与 RvtWorld 印章帧包）
cargo test -p engine-render-core virtual_texture::rvt::tests

# 2. ABI / RDG / 渲染系统图与 CI 模块边界测试（验证 render-material 零 Vulkan 依赖与 RvtBake 拓扑序）
cargo test -p engine-shader-build -p engine-rdg
cargo test -p engine-runtime --test module_boundaries
cargo test -p engine-runtime render_systems::tests

# 3. 三场景 RTX 5070 实机资源验证与 RVT 遥测基准
.\target\release\citadel-studio.exe --scene afterlight --benchmark 60 --validate-resources
.\target\release\citadel-studio.exe --scene kovir --benchmark 60 --validate-resources
.\target\release\citadel-studio.exe --scene meadow --benchmark 60 --validate-resources
```
