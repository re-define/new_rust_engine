# 几何、材质与虚拟纹理端到端管线（Geometry, Material & Texture Pipeline）

> **覆盖层级**：[`engine-assets`](./modules/engine-assets.md)（离线/按需烘焙与档案编码）$\to$ [`engine-render-core`](./modules/engine-render-core.md)（GPU 场景表、流送池与虚拟纹理引擎）$\to$ [`render-geometry`](./modules/render-geometry.md) & [`render-material`](./modules/render-material.md)（GPU 光栅与全屏计算材质解析）  
> **关联专题**：[连续 LOD（CLOD）](./clod.md) · [NDAG 裁剪与光栅化](./ndag-culling.md) · [统一遍历状态机](./traversal.md) · [GPU 显存与瞬态别名](./gpu-memory.md)

`NewRustEngine` 将几何（统一三角 + SGGX 稀疏体素 `.ndag` v12）、纹理（BC5/BC7 `.vtex` v5 SVT + 世界空间 RVT）与材质（208 B `GpuMaterial` + 有界 16 寄存器 SSA 字节码 + 7 桶 Per-Pixel Shading Bins）解耦为三条正交但共享内容指纹与 GPU BDA 契约的资产到像素流水线，保证主可见性光栅、阴影、二次光追命中与离线烘焙全部读取同一套精确物理表达。

---

## 1. 全链路数据拓扑与核心文件布局

```mermaid
flowchart LR
    subgraph Cook["1. 资产烘焙层 (engine-assets)"]
        Mesh["MeshAsset / glTF / NaniteAssembly / 12骨风动"] --> DAG["QEM (5D属性Schur) vs SGGX 16光线体素化 -> BVH8"]
        DAG --> NDAG[".ndag v12 (64 KiB 根页 + 128 KiB 流送页 + LZ4 + FixupChunk)"]
        Tex["TextureAsset (RGBA8/sRGB/Usage)"] --> Mip["奇偶面积守恒 Mip + 法线方差 + BC7 Cutout 二分校准"]
        Mip --> VTEX[".vtex v5 (BC5/BC7 136x136 4px 边界独立 LZ4 瓦片)"]
        Mat["MaterialAsset / MaterialGraph"] --> Prog["SurfaceProgram (<=16 条 SSA 字节码 + 26向 CoverageProxy)"]
    end

    subgraph Runtime["2. 运行时流送与常驻表 (engine-render-core)"]
        GPool["GeometryStreamingSystem (32 MiB/Bank 根页池 + 256 MiB 流送池)"]
        VTPool["VirtualTextureSystem (3x 28x28 物理图集 + 65,536 页表) & RuntimeVirtualTexture (RVT)"]
        Scene["GpuSceneCache (GpuDrawInstance 112B / GpuAssemblyPart 80B / GpuMaterial 208B)"]
        NDAG --> GPool
        VTEX --> VTPool
        Prog --> Scene
    end

    subgraph Shade["3. GPU 消费阶段 (render-geometry & render-material)"]
        Vis["render-geometry: VisBuffer64 + 几何/体素流送反馈"]
        Bin["render-material: 8x8 Morton 分桶 -> 7 路 Indirect -> 解析偏导数 + SSA VM + SVT 8x各向异性 -> 16 B/px GBuffer"]
        GPool --> Vis --> Bin
        Scene --> Vis
        Scene --> Bin
        VTPool --> Bin
        Bin -. "svt_feedback_buf (N-2 异步回读)" .-> VTPool
        Vis -. "geom_feedback_buf (N-2 异步回读)" .-> GPool
    end
```

| 阶段 | 关键源文件 | 核心职责与锁死 ABI |
| :--- | :--- | :--- |
| **几何烘焙 & `.ndag` v12** | [`crates/engine-assets/src/dag_bvh.rs`](../crates/engine-assets/src/dag_bvh.rs)、[`qem/fit.rs`](../crates/engine-assets/src/dag_bvh/qem/fit.rs)、[`sggx.rs`](../crates/engine-assets/src/sggx.rs)、[`voxelize.rs`](../crates/engine-assets/src/dag_bvh/voxelize.rs)、[`dag_paging/pack.rs`](../crates/engine-assets/src/dag_paging/pack.rs)、[`codec.rs`](../crates/engine-assets/src/dag_paging/codec.rs) | QEM 边折叠、SGGX 椭球拟合、8-Way SAH BVH、64/128 KiB 无环分页、LZ4 零填充剥离与 `FixupChunk` |
| **虚拟几何流送** | [`crates/engine-render-core/src/geometry_streaming.rs`](../crates/engine-render-core/src/geometry_streaming.rs)、[`fixups.rs`](../crates/engine-render-core/src/geometry_streaming/fixups.rs)、[`install.rs`](../crates/engine-render-core/src/geometry_streaming/install.rs) | 投影误差领先预取、CRC32 异步解码、父依赖引用计数保护与 `PageWrites` 同批原子装卸 |
| **BC5/BC7 & `.vtex` v5** | [`crates/engine-assets/src/bcn/encode.rs`](../crates/engine-assets/src/bcn/encode.rs)、[`mip.rs`](../crates/engine-assets/src/bcn/mip.rs)、[`coverage.rs`](../crates/engine-assets/src/bcn/coverage.rs)、[`archive.rs`](../crates/engine-assets/src/bcn/archive.rs) | 纯 Rust BC5/BC7 Mode 6 编码、奇偶面积守恒 Mip、Toksvig 法线方差与 Cutout 覆盖率校准 |
| **SVT & RVT 引擎** | [`crates/engine-render-core/src/virtual_texture.rs`](../crates/engine-render-core/src/virtual_texture.rs)、[`encoding.rs`](../crates/engine-render-core/src/virtual_texture/encoding.rs)、[`rvt.rs`](../crates/engine-render-core/src/virtual_texture/rvt.rs) | 3 物理瓦片图集池、8 步 `advance_refinement` 淡入、自适应 `residency_mip_bias` 与 RVT 世界脏区失效 |
| **材质图与分桶解析** | [`crates/engine-assets/src/material_graph.rs`](../crates/engine-assets/src/material_graph.rs)、[`crates/engine-render-core/src/snapshot.rs`](../crates/engine-render-core/src/snapshot.rs)、[`crates/render-material/src/lib.rs`](../crates/render-material/src/lib.rs)、[`shaders/material_ops.slang`](../shaders/material_ops.slang)、[`shaders/material_resolve.slang`](../shaders/material_resolve.slang) | `GpuMaterial`（208 B）、SSA 字节码解释器、7 桶 `MaterialPassRegistry` 与解析重心偏导数 |

---

## 2. 几何管线：QEM + SGGX + `.ndag` v12 + `FixupChunk`

### 2.1 Garland-Heckbert QEM 与 5 维属性 Schur 消元

在 [`crates/engine-assets/src/dag_bvh/qem/fit.rs`](../crates/engine-assets/src/dag_bvh/qem/fit.rs) 中，每个三角形面除累积经典位置误差二次型 $\mathbf{Q}_{\text{geom}} = \sum_f \mathbf{p}_f \mathbf{p}_f^T$ 外，还对 5 维属性向量 $\mathbf{a} = (n_x, n_y, n_z, u, v)$（尺度权 $\mathbf{s} = (0.16, 0.16, 0.16, 0.5, 0.5)$）在面积权 $w_f$ 下构造仿射预测平面 $\mathbf{h}_{f,k}$。通过闭式 Schur 补消去全部 5 个属性未知数，将联合位置-属性极小化压缩回等效 $3\times 3$ 位置二次型：

$$
\mathbf{Q}_{\text{total}} = \mathbf{Q}_{\text{geom}} + \sum_{k=1}^{5}\left(\sum_f w_f \mathbf{h}_{f,k}\mathbf{h}_{f,k}^T - \frac{1}{W} \mathbf{G}_k \mathbf{G}_k^T\right), \qquad \mathbf{G}_k = \sum_f w_f \mathbf{h}_{f,k},\quad W = \sum_f w_f
$$

引入 Tikhonov 正则化 $\mathbf{M} = \mathbf{H} + \varepsilon \mathbf{I}$（$\varepsilon = \max(\operatorname{tr}(\mathbf{H}), 1)\cdot 10^{-8}$）与一环局部有向体积线性约束 $\mathbf{n}_V^T (\mathbf{x} - \mathbf{m}) = V_{\text{target}}$，求得体积守恒候选解 $\mathbf{x}^*_{\text{vol}} = \mathbf{x}^* + \mathbf{d}\frac{V_{\text{target}} - \mathbf{n}_V^T(\mathbf{x}^* - \mathbf{m})}{\mathbf{d}^T \mathbf{n}_V}$（$\mathbf{d} = \mathbf{M}^{-1}\mathbf{n}_V$）。组间边界顶点与开放/接缝边被硬锁定，配合 `EdgeRing::accepts` 拓扑、法线、UV 朝向与一环面积守恒（$|A_{\text{after}} - A_{\text{before}}| \le 0.12 A_{\text{before}}$）护栏保证跨组 100% 无缝。

### 2.2 SGGX 微表面张量拟合与 $4\times 4\times 4$ 稀疏体素砖

当细碎几何或远景植被的三角简化误差高于体素误差时，[`sggx.rs`](../crates/engine-assets/src/sggx.rs) 与 [`voxelize.rs`](../crates/engine-assets/src/dag_bvh/voxelize.rs) 通过 13 轴 SAT 筛选候选格，使用 4D $R_4$ 低差异序列发射 $N_{\text{rays}} = 16$ 条截断盒内光线直接追踪原始 LOD-0 网格（3D CSR `MeshRayGrid` + Amanatides-Woo DDA），累积对称半正定微表面二阶张量：

$$
\mathbf{S} = \frac{1}{N_{\text{rays}}}\sum_{i=1}^{K} \mathbf{n}_i \mathbf{n}_i^T, \qquad \sigma(\boldsymbol{\omega}) = \sqrt{\max\!\bigl(0,\; \boldsymbol{\omega}^T \mathbf{S} \boldsymbol{\omega}\bigr)}
$$

经至多 16 轮双精度 Jacobi 特征分解得到半轴 $(s_0, s_1, s_2)$，将最接近的一对特征轴合并为赤道半径 $\alpha_{xy}$，对称轴 $\mathbf{c}_{\text{axis}}$ 经半球平均法线定向后，将二维形态压缩编码为 `ndf_alpha` $\in [0.01, 0.99]$ 打包进 24 B `GpuVoxelCell`（每 $4\times 4\times 4$ 砖为 48 B `GpuVoxelBrick`，64 位占据掩码经 `occ.reverse_bits()` 存储以支持 GPU 单周期符号位测试）。对于 12 骨植物风动蒙皮与传统角色，4 骨骼权重采用**最大余额法**（`quantize_weights_u8`）保证严格 $\sum_{i=0}^{3} q_i = 255$。

### 2.3 `.ndag` v12 64/128 KiB 无环分页与 `FixupChunk` 原子安装

[`dag_paging/pack.rs`](../crates/engine-assets/src/dag_paging/pack.rs) 与 [`geometry_streaming.rs`](../crates/engine-render-core/src/geometry_streaming.rs) 共同维护零全量网格 VRAM 的按需流送体系：

- **两级物理页池**：
  - **常驻根页池（Pinned Root Banks）**：按 `32 MiB`（512 页 × 64 KiB）步进扩容，上限 16 Bank（`MAX_ROOT_PAGES = 8192`），永不淘汰；
  - **流送页池（Streaming Pool）**：固定 `256 MiB`（`MAX_STREAMING_PAGES = 2048` × 128 KiB），主机在途挂起上限 `MAX_PENDING_PAGES = 128`（封顶 16 MiB），6 帧无人请求自动老化丢弃。
- **无环分页不变式与 LZ4 零剥离编解码**：全部非根簇组严格按 `(lod_level DESC, Morton3D ASC)` 装入 128 KiB 流送页，数学上必然保证每条 DAG 父子边满足 $\text{page}(\text{parent}) \le \text{page}(\text{child})$。磁盘块先剥离三角形局部索引第 4 零填充字节再做独立 `lz4_flex` 压缩，I/O 线程校验 CRC32 后原地逆向展开。
- **`FixupChunk`（魔数 `"FXUP"`）无撕裂安装/淘汰**：流送页按最坏 16 B 对齐估算 Staging 开销 $\text{cost}(p) = |\text{payload}| + 16 + 16(|\text{part\_fixups}| + |\text{parent\_fixups}|)$，在**同一帧 Transfer 批**内先写入 128 KiB 负载页，再由 `PageWrites` 原子更新 `GpuPagedClusterGroup.resident_page_cluster`（`[31] is_root | [30:9] phys_slot | [8:0] local_cluster`）并清除所有父簇 `GpuMeshlet.flags` 的 `MESHLET_FLAG_STREAMING_LEAF` 位（同时完整保留高位 `DAG_BRICK_JOINT_SHIFT` 体素骨骼掩码）；父页通过 `child_resident_count` 与 `pending_parents` 禁止提前 LRU 淘汰，确保任意时刻 DAG 切面 100% 水密零裂缝。
- **零展平 Nanite Assembly 与 `GpuMeshTableEntry`**：`NaniteAssemblyAsset` 部件以 80 B `GpuAssemblyPart` 驻留持久 SSBO，实例仅引用 `(offset, count)` 零展平；网格表项为 40 B `GpuMeshTableEntry`。

---

## 3. 虚拟纹理管线：BC7/BC5 `.vtex` v5 SVT 与世界空间 RVT

### 3.1 BC5 / BC7 Mode 6 离线压缩、面积守恒 Mip 与 Cutout 校准

1. **BC5（RGTC2）与 BC7 Mode 6（[`bcn/encode.rs`](../crates/engine-assets/src/bcn/encode.rs)）**：
   - 法线图 RG 双通道编码为双 8 B BC4 块（16 B / $4\times 4$），8 级线性插值调色板 $P_i = \lfloor ((8-i)a_0 + (i-1)a_1 + 3)/7 \rfloor$；
   - 色彩/ORM 图编码为 BC7 Mode 6（1 子集、双 7-bit 端点 + 独立 1-bit p-bit + 4-bit 索引）：先对 4D RGBA 协方差矩阵执行 3 步幂迭代提取主轴初始化端点，再以 Khronos 权重 $w_i = W_4[\text{idx}_i]/64$ 求解 $2\times 2$ 最小二乘正规方程精炼端点，搜索最优 p-bit 并在 `idx[0] >= 8` 时执行锚点交换（PSNR 实测 $> 42\text{ dB}$）。
2. **奇尺寸面积守恒 Mip 与 Toksvig 法线方差（[`bcn/mip.rs`](../crates/engine-assets/src/bcn/mip.rs)）**：
   - 奇数维度 $W = 2w + 1$ 采用三点面积权 $(\frac{w-i}{W}, \frac{w}{W}, \frac{i+1}{W})$ 严格守恒线性辐射度；
   - 法线降采样保留上层平均向量长度 $\bar{r} = \frac{1}{N}\sum \|\bar{\mathbf{n}}_p\|$，按 $\sigma_{\text{normal}}^2 = \operatorname{clamp}((1-\bar{r})/\max(\bar{r}, 10^{-6}), 0, 1)$ 存入 `GpuVtDescriptor.response[mip]` 驱动着色期高光抗锯齿。
3. **解码态 BC7 Cutout 覆盖率二分校准（[`bcn/coverage.rs`](../crates/engine-assets/src/bcn/coverage.rs)）**：直接解码已压缩 BC7 块建立每级 Mip 的 Alpha 256-bin 直方图 $H[a]$，以 20 步二分求解最优中心阈值 $c^*$ 令 $\sum_a H[a]\cdot\operatorname{clamp}(0.5 + \frac{a-c^*}{8}, 0, 1) = f_0\sum_a H[a]$，防止远景植被越远越稀或膨胀成实心块。
4. **`.vtex` v5 档案（[`bcn/archive.rs`](../crates/engine-assets/src/bcn/archive.rs)）**：所有瓦片自带 4 px 环绕边界（$136\times 136\text{ px} = 18{,}496\text{ B}$）支持最高 8× 硬件各向异性过滤，独立 LZ4 + CRC32 打包，启动时仅加载根瓦片（Afterlight 仅 `271.8 KiB` 启动 I/O）。

### 3.2 `VirtualTextureSystem`（SVT）与 `RuntimeVirtualTexture`（RVT）

- **SVT 物理瓦片缓存与 8 步淡入（[`virtual_texture.rs`](../crates/engine-render-core/src/virtual_texture.rs)）**：维护 3 组 $28\times 28$（共 2,352 物理瓦片槽，RTX 5070 账本 `TexturePool = 44.88 MiB`）图集（`ColorSrgb` BC7_sRGB、`NormalBc5` BC5、`LinearUnorm` BC7）与 65,536 项无冲突线性页表。GPU 通过 32-bit 1-based 反馈键 $\text{key} = ((v \ll 18) \mid (m \ll 14) \mid (y \ll 7) \mid x) + 1$ 回传缺页；新瓦片装入时由 `advance_refinement` 驱动 8 步 `smoothstep` 从实时页表追踪的 `prior_mip` 祖先平滑淡入（零陈旧物理坐标花屏），并按热瓦片占用率自适应调节全局 `residency_mip_bias`：

$$
b_{t+1} = \begin{cases} 0, & C = 0 \lor N_{\text{locked}} > 0.65 C \\ \operatorname{clamp}\!\left(b_t + 0.2\left(\frac{N_{\text{vis}}}{C} - 0.95\right),\; 0,\; 4\right), & \text{otherwise} \end{cases}
$$

- **世界空间 RVT（[`virtual_texture/rvt.rs`](../crates/engine-render-core/src/virtual_texture/rvt.rs)）**：复用相同 $136\times 136$ 物理瓦片布局与页表编码。发生地形编辑、道路修改或贴花写入时，`invalidate_world_rect` 将世界矩形 $[x_{\min}, x_{\max}] \times [z_{\min}, z_{\max}]$ 归一化至 $[u_0, u_1]\times[v_0, v_1]$ 并逐级失效全部重叠常驻 Mip 瓦片，按“脏重烘优先 $\to$ 粗 Mip 优先 $\to$ 反馈权重降序”受每帧预算 `max_bakes_per_frame` 限流重烘；页表由粗到细递推生成，未就绪精细瓦片在 $O(1)$ 查表中自动回退至最近常驻祖先 $\text{PT}[m, t_x, t_y] = \text{PT}[m+1, t_x \gg 1, t_y \gg 1]$。

---

## 4. 材质管线：208 B `GpuMaterial`、SSA 字节码与 Per-Pixel Shading Bins

### 4.1 208 B `GpuMaterial` ABI 与有界 SSA 字节码虚拟机

持久化 `material_table_buf`（上限 `MAX_MATERIALS = 1024`，脏追踪增量上传）中每条 `GpuMaterial` 经编译期断言严格锁定为 **208 字节**（13 个 `vec4` 槽位）：

| 字节区间 | 字段内容 | 物理与管线用途 |
| :--- | :--- | :--- |
| `0..64` | `base_color`、`pbr_params`（roughness/metallic/alpha_cutoff/shading_model）、`emissive`、`displacement`（位移包络） | 基础 PBR、Alpha 截断阈值、着色模型索引与保守包围体膨胀 |
| `64..128` | `optical_layers`（清漆强度/粗糙度、透射/IOR）、`medium_absorption`（电介质 Beer-Lambert 吸收）、`subsurface`、`coverage_proxy` | 扩展物理光学层、次表面包裹与 26 方向覆盖代理 |
| `128..176` | `textures_a/b`（Albedo/ORM/Normal/Detail_A/B/C/UV_LUT 的 Bindless 或 SVT 槽位）、`flags`、`uv_scale_offset` | 7 槽位纹理路由与 `MaterialFlags`（双面/顶涂/三平面/覆盖对/顶点色板） |
| `176..208` | `program: u64`（SSA 字节码 BDA）、`program_meta`、`palette_colors` / 扩展参数 | 指向常驻 GPU 字节码池与植被/Toon 调色板 |

[`shaders/material_ops.slang`](../shaders/material_ops.slang) 执行由 [`engine-assets/src/material_graph.rs`](../crates/engine-assets/src/material_graph.rs) 编译的无跳转、无循环、至多 **16 条指令** 的有界 SSA 字节码流（17 个 `float4` 寄存器 `r[0..16]`，7 种操作码：`0:Literal`、`1:LoadInput`、`2:Add`、`3:Mul`、`4:Lerp`、`5:SwizzleScalar`、`6:Saturate`）。含 Alpha-Cutout 的材质将独立不透明度子切片偏移存于头部 `visibility_offset`，确保主可见性光栅、VSM、硬件光追阴影与二次反射命中执行完全同一套镂空逻辑。

### 4.2 Per-Pixel Shading Bins（7 桶零发散材质解析）

[`crates/render-material/src/lib.rs`](../crates/render-material/src/lib.rs) 通过三阶段分桶 + 7 路 `DispatchIndirect` 消除传统延迟着色的波前分支发散与 $2\times 2$ Helper Lane 浪费：

1. **`MaterialCount`（`material_bin_count.slang`）**：以 $8\times 8$ Morton Z-Order 扫描 `vis64_buf`，天空像素直接写 `GBuf_Normal.w = -1.0`；非空像素根据着色模型与扩展标志归入 **7 个专用分桶**（`0:Pbr`、`1:Toon`、`2:Foliage`、`3:Water`、`4:Emitter`、`5:Terrain`、`6:PbrExtended`），每像素打包 4-bit `code = bin | (casts_shadow << 3)` 写入 `0.5 B/px` 的 `shading_mask_buf`，并以波前标量化累加直方图。
2. **`MaterialReserve`（`material_bin_reserve.slang`）**：单工作组计算 7 桶独占前缀和 $S_b$ 与遵守 Vulkan 65535 单轴上限的 2D 间接分派尺寸 $(C_b, R_b, \text{active})$。
3. **`MaterialScatter`（`material_bin_scatter.slang`）**：仅用 8 次 `u32` 突读加载 `shading_mask_buf`（零 `vis64`/实例/材质指针追踪），波前标量化将像素坐标 `(py << 16) | px` 压紧至 `mat_pixel_list_buf`。
4. **7 路特化 `MaterialShadeBin_*`（`material_resolve.slang`）**：满载波前解包 4 类 `vis64` 图元，解析计算重心坐标 $\boldsymbol{\lambda}$ 与屏幕偏导数 $\partial\boldsymbol{\lambda}/\partial x, \partial\boldsymbol{\lambda}/\partial y$（乘超分 `gradient_scale` 驱动 8× 各向异性 SVT `SampleGrad` 与无切线余切框架法线扰动），同时计算深度锚定去抖动双帧运动矢量与高光抗锯齿，最终输出精简 16 B/px GBuffer（`GBuf_Albedo` 8 B + `GBuf_Normal` 8 B）、`motion_vectors`、`surface_buf` 与 `svt_feedback_buf`（声明 `ComputeAtomicOverlap` 免除桶间冗余屏障）。

---

## 5. 验证命令与回归测试

```powershell
# 1. 验证 QEM、SGGX、NDAG v12 FixupChunk 水密性、LZ4 编解码、BC5/BC7 与 VTEX v5 全部单元测试
cargo test -p engine-assets --offline --locked

# 2. 验证运行时几何流送、SVT/RVT 虚拟纹理引擎单元测试
cargo test -p engine-render-core geometry_streaming --offline --locked
cargo test -p engine-render-core virtual_texture --offline --locked

# 3. 编译检查 render-geometry 与 render-material 全部着色器入口（20 + 11 个 SPIR-V）
cargo check -p render-geometry -p render-material --offline --locked

# 4. 离线并行烘焙全部场景的 .ndag v12 与 .vtex v5 资产并导出成本清点表
cargo run --release -p citadel-studio -- --bake-dags
```
