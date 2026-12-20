# `render-shadow` 模块技术文档

## 1. 模块定位与核心职责

`render-shadow` 是引擎渲染特性层中的**主方向光阴影可见性生产者**，负责计算全屏主方向光（太阳/月亮）阴影遮蔽掩码 `bb.shadow_mask`（逻辑产品 `ShadowMask`）。该模块内置两套**运行时严格互斥、对外契约完全一致**的阴影后端：

1. **硬件光线追踪主阴影（`RayShadows`）**：当设备支持 Inline Ray Query 且配置启用硬件主阴影时，通过 `RenderRequests::primary_shadows()` 向 `engine-render-core` 请求主场景 TLAS，直接基于 `vis64_buf` 重建表面位置并沿太阳角半径盘面发射内联光线（含精确锥形足迹 Alpha-Cutout 测试）。在此模式下，VSM 状态 `VsmShadowState` **永不初始化，零字节 VRAM 开销**（节省约 118 MiB 显存）。
2. **5 级相机中心虚拟阴影贴图（Virtual Shadow Map，VSM）+ 远景地平线级联（`Vsm`）**：当硬件主阴影未启用时自动激活。系统维护覆盖 5 个尺度层级、共 320 张虚拟页的相机中心 Clipmap，借助**绝对光空间坐标页表重映射**（无需搬移物理页数据即可随相机平移复用缓存）、**基于内容哈希的静/动态双层失效缓存**、**与主相机复用的 8-Way BVH 阴影遍历 + 溢出安全根回退**、**无附件直接物理深度写入光栅化**以及 **跨页 SMRT 接触硬化软阴影 + 远景 12-tap Poisson PCF + 屏幕空间接触阴影**，以极低每帧更新成本覆盖近景厘米级精度到 $\pm 720\text{ m}$ 远景地平线阴影。

> **架构设计边界**：`render-shadow` 与 `render-ngx` 是全部 8 个 `render-*` 特性包中仅有的两个生产依赖 `engine-rhi-vulkan` 的模块（`render-shadow` 需借此在 `FeatureStorage` 中按需延迟分配双切片物理池与远景深度图）；同时它仍严格遵守 CI 约束，对所有兄弟 `render-*` 与 `scene-*` crate 保持**零直接依赖**。

---

## 2. 代码架构与真实文件布局

### 2.1 Rust 源码清单（`crates/render-shadow/`）

| 文件路径 | 职责与核心符号 |
| :--- | :--- |
| [`crates/render-shadow/Cargo.toml`](../../crates/render-shadow/Cargo.toml) | 生产依赖 `anyhow`、`bytemuck`、`engine-render-core`、`engine-rhi`、`engine-rhi-vulkan`；构建依赖 `engine-shader-build`。 |
| [`crates/render-shadow/build.rs`](../../crates/render-shadow/build.rs) | 编译 20 个 SPIR-V 目标：13 个 Compute 入口（含 `ray_shadow` 及 12 个 VSM 失效/标记/分配/裁剪/清除/合并/解析入口）和 7 个光栅阶段入口（传统 VS、Mesh Shader 三角与体素砖、远景覆盖 FS、无附件 VSM 写入 FS 与体素砖 DDA FS）。 |
| [`crates/render-shadow/src/lib.rs`](../../crates/render-shadow/src/lib.rs) | 定义 `RayShadows`、`Vsm`（15 个阶段枚举）及 9 个 `#[repr(C)]` Push Constant ABI；实现 `VsmContext`、光线阴影录制与 VSM 非光栅/非裁剪阶段编排，在 `Vsm::Resolve` 末尾对持久化 `vsm_pool`/`tags_buf`/`depth_buf` 标记跨帧外部输出。 |
| [`crates/render-shadow/src/schedule.rs`](../../crates/render-shadow/src/schedule.rs) | 导出 [`add_shadow_systems`](../../crates/render-shadow/src/schedule.rs#L6-L136)，注册 1 个 `RayShadow` 节点与 15 个 VSM 节点，两者共同声明写入 `ShadowMask`，由 `is_enabled` 动态互斥选择其一。 |
| [`crates/render-shadow/src/vsm_state.rs`](../../crates/render-shadow/src/vsm_state.rs) | 定义延迟分配的 [`VsmShadowState`](../../crates/render-shadow/src/vsm_state.rs#L19-L36)（含 11 个 `GpuBuffer` + 2 个 `GpuImage`，仅在 VSM 启用时初始化，约 118 MiB），并幂等发布 `VsmResources` 至黑板。 |
| [`crates/render-shadow/src/culling.rs`](../../crates/render-shadow/src/culling.rs) | 实现传统索引阴影裁剪 `indexed()`、复用相机乒乓队列的 8-Way BVH 阴影遍历 `walk()`（`BvhPass::Shadow`）以及簇级裁剪、队列溢出校验与根切面重试 `resolve()`。 |
| [`crates/render-shadow/src/raster.rs`](../../crates/render-shadow/src/raster.rs) | 实现统一阴影光栅录制 `record()`：`virtual_pages = true` 时在无深度附件 $1024\times 1024$ 虚拟视口下原子写入 `depth_buf`；`virtual_pages = false` 时渲染至 $2048\times 2048$ `D32Sfloat` `shadow_map_far`。 |
| [`crates/render-shadow/src/pipelines.rs`](../../crates/render-shadow/src/pipelines.rs) | 定义 `ShadowPipelines`（19 个管线句柄），按设备 `supports_ray_queries()` 与 `supports_mesh_shader` 条件编译，延迟并行构建。 |

#### Push Constant ABI 尺寸契约（`crates/render-shadow/src/lib.rs` & `culling.rs`）

| 结构体 | 大小 | 绑定着色器 | 核心负载 |
| :--- | :---: | :--- | :--- |
| `RayShadowPush` | 48 B | `ray_shadow.slang` | `camera`、`vis64`、`tlas`、`cutouts` BDA + `normal`/`mask`/`albedo` 图像槽 |
| `VsmInvalidPush` | 48 B | `vsm_invalidate.slang` | 相机/实例/VSM 帧/动态掩码与签名/蒙皮 BDA + `instance_count` |
| `VsmMarkPush` | 40 B | `vsm_mark.slang` | 相机/VSM 帧/请求位图/`vis64` BDA + 屏幕宽高 |
| `VsmAllocPush` | 64 B | `vsm_allocate.slang` | VSM 帧/请求/动态掩码/持久标签/页映射/脏列表/间接参数/统计 BDA |
| `VsmTilePush` | 24 B | `vsm_populate.slang` (`cs_clear`/`cs_main`) | `dirty_bda`、`depth_bda`、`pool_slot` |
| `IndexedShadowPush` | 88 B | `shadow_indexed.slang` | 相机/实例/VSM 帧/映射/请求/近远间接与可见列表/绘制组 BDA + `count` |
| `ShadowWalkPush` | 104 B | `shadow_nodes.slang` (`cs_seed`/`cs_nodes`) | 相机/实例/蒙皮/VSM 帧/映射/请求/参数/输入/输出/范围队列 BDA |
| `ShadowCullPush` | 128 B | `cluster_shadow_cull.slang` (`cs_main`/`cs_retry`/`cs_check`) | 近远三角与砖队列/参数/VSM 帧/映射/标签/统计/请求/工作列表 BDA |
| `ShadowDepthPush` | 64 B | `shadow_depth.slang` + `vsm_raster.slang` | `VsmRaster`(24 B) + 相机/实例/蒙皮/可见索引 BDA + `base_instance` |
| `ClusterShadowPush` | 80 B | `cluster_shadow_mesh.slang` | `VsmRaster`(24 B) + 阴影簇队列/参数 BDA + `count_word_idx`、`capacity` |
| `BrickShadowPush` | 80 B | `brick_shadow_mesh.slang` + `brick_shadow_frag.slang` | `VsmRaster`(24 B) + 阴影砖队列/参数 BDA + `shadow_res` |
| `ShadowMaskPush` | 64 B | `shadow_mask.slang` | 相机/VSM 帧/页映射/`vis64` BDA + 法线/远景图/VSM 物理池/输出掩码槽 |

### 2.2 Slang 着色器清单（`shaders/`）

| 着色器文件 | 管线阶段 / 线程组 | 核心功能 |
| :--- | :--- | :--- |
| [`shaders/vsm_invalidate.slang`](../../shaders/vsm_invalidate.slang) | Compute `(64,1,1)` | 识别静/动态投影体；动态体置位脏页掩码，静态体对覆盖页原子折叠 64 位内容签名（检测移动、删除、流式更新与 Alpha 材质变更）。 |
| [`shaders/vsm_mark.slang`](../../shaders/vsm_mark.slang) | Compute `(8,8,1)` | 从 `vis64_buf` 重建世界坐标，按 $8\times 8$ 共享内存归约标记可见 VSM 虚拟页（含级联过渡带）及 $128\times 128$ 远景接收瓦片掩码。 |
| [`shaders/vsm_allocate.slang`](../../shaders/vsm_allocate.slang) | Compute `(64,1,1)` 1 WG | 逆映射持久化物理页标签实现跨帧缓存复用，粗到细优先准入，生成 `mapping[320]`、30 字足迹掩码、脏页表与 `(16,16,work)` 间接参数。 |
| [`shaders/vsm_populate.slang`](../../shaders/vsm_populate.slang) | Compute `(8,8,1)` Indirect | `cs_clear` 仅清零脏页静态/动态原子层；`cs_main` 将静态层写入物理池 Slice 0（`y+0`），将 `max(static, dynamic)` 合并写入 Slice 1（`y+2048`）。 |
| [`shaders/shadow_views.slang`](../../shaders/shadow_views.slang) | 共享模块 | 正交光空间覆盖掩码 `coverage`、远景接收瓦片交集 `touchesFarReceiver`、亚纹素中心覆盖测试 `coversShadowSample` 与正交 LOD 误差阈值 `shadowThreshold`。 |
| [`shaders/shadow_indexed.slang`](../../shaders/shadow_indexed.slang) | Compute `(64,1,1)` | 传统索引网格按静/动态脏页足迹及远景接收掩码裁剪，将 `(inst_idx << 3) \| level` 压入近/远可见列表。 |
| [`shaders/shadow_nodes.slang`](../../shaders/shadow_nodes.slang) | Compute `(64,1,1)` | `cs_seed` 与 `cs_nodes` 携带 6 位 `views` 位掩码执行 8-Way BVH 阴影共享遍历（单次遍历服务多级 Clipmap + 远景）。 |
| [`shaders/cluster_shadow_cull.slang`](../../shaders/cluster_shadow_cull.slang) | Compute `(64,1,1)` | `cs_main` 发射近/远三角簇与体素砖任务（每砖任务最多 16 砖）；`cs_check` 检测队列溢出并作废受损静态页标签；`cs_retry` 无条件回退至安全根 LOD 切面。 |
| [`shaders/shadow_depth.slang`](../../shaders/shadow_depth.slang) + [`shaders/vsm_raster.slang`](../../shaders/vsm_raster.slang) | Vertex + Fragment | 传统索引网格蒙皮投影；`fs_main` 经 `coverage()` Alpha 裁切后调用 `writeVsmDepth` 原子写入物理页深度；`fs_far` 执行 Alpha 测试并由硬件写 `D32Sfloat`。 |
| [`shaders/cluster_shadow_mesh.slang`](../../shaders/cluster_shadow_mesh.slang) | Mesh `(32,1,1)` | DAG 粗 LOD 三角簇阴影 Mesh Shader，共享 `vsm_raster.slang` 片段入口。 |
| [`shaders/brick_shadow_mesh.slang`](../../shaders/brick_shadow_mesh.slang) + [`shaders/brick_shadow_frag.slang`](../../shaders/brick_shadow_frag.slang) | Mesh `(32,1,1)` + Fragment | 每工作组光栅化最多 `SHADOW_BRICKS_PER_JOB = 16` 块蒙皮体素砖；片段着色器执行正交 3D `ReverseBrickBits` DDA，`fs_main` 输出 `SV_DepthLessEqual` 至远景图，`fs_vsm` 原子写入 VSM 物理层。 |
| [`shaders/shadow_mask.slang`](../../shaders/shadow_mask.slang) | Compute `(8,8,1)` | 跨页双切片 VSM + 6-ray × 3-step SMRT 接触硬化软阴影 + 远景 12-tap 旋转 Poisson PCF + 4 步屏幕空间 `vis64` 接触阴影。 |
| [`shaders/ray_shadow.slang`](../../shaders/ray_shadow.slang) + [`shaders/ray_query.slang`](../../shaders/ray_query.slang) + [`shaders/ray_coverage.slang`](../../shaders/ray_coverage.slang) | Compute `(8,8,1)` | 硬件 Inline RayQuery 主阴影（太阳盘抖动 + BDA 直接转换 TLAS + 精确三角形局部基底锥形足迹 Alpha-Cutout）。 |

---

## 3. 核心算法原理与数学公式

### 3.1 5 级相机中心 VSM Clipmap 虚拟页表映射与滚动缓存复用

#### 1. 相机中心双精度对齐与 5 级正交 Clipmap

在 [`crates/engine-render-core/src/snapshot/shadow.rs`](../../crates/engine-render-core/src/snapshot/shadow.rs#L76-L118) 中，系统以主光源方向 $\mathbf{L}$ 构造正交光空间基底矩阵 $\mathbf{B}_{\text{sun}} = [\mathbf{r},\, \mathbf{u},\, \mathbf{L}]^T$，取视点前方最多 32 m 的锚点 $\mathbf{p}_{\text{anchor}} = \mathbf{p}_{\text{cam}} + \operatorname{clamp}(\mathbf{p}_{\text{target}} - \mathbf{p}_{\text{cam}}, 32\text{ m})$，在 `f64` 精度下投影得光平面中心 $(c_x, c_y) = (\mathbf{p}_{\text{anchor}}\cdot\mathbf{r},\; \mathbf{p}_{\text{anchor}}\cdot\mathbf{u})$。

5 个 Clipmap 层级均采用 $N \times N = 8 \times 8$ 虚拟页网格（每页 $128\times 128$ 纹素，总计 $5 \times 64 = 320$ 个虚拟页），单页世界宽度固定为 `VSM_PAGE_WIDTHS = [8, 16, 32, 64, 128]` 米（对应纹素分辨率 $6.25\text{ cm}, 12.5\text{ cm}, 25\text{ cm}, 50\text{ cm}, 100\text{ cm}$，各层覆盖半宽 $32\text{ m} \sim 512\text{ m}$）。每层的整数绝对页原点为：

$$\mathbf{O}_l = \left(\left\lfloor \frac{c_x}{w_l} \right\rfloor - 4,\; \left\lfloor \frac{c_y}{w_l} \right\rfloor - 4\right) \in \mathbb{Z}^2, \qquad w_l \in \{8, 16, 32, 64, 128\}$$

任意世界点 $\mathbf{p}$ 在光平面坐标 $\mathbf{q}_{xy} = (\mathbf{B}_{\text{sun}}\mathbf{p})_{xy}$ 处映射到第 $l$ 层的局部页索引 $\mathbf{p}_{\text{local}}$ 与页内坐标 $\mathbf{u}_{\text{page}}$（[`shaders/common.slang`](../../shaders/common.slang#L1346-L1354)）：

$$\mathbf{p}_f = \frac{\mathbf{q}_{xy}}{w_l} - \mathbf{O}_l, \qquad \mathbf{p}_{\text{local}} = \lfloor \mathbf{p}_f \rfloor \in [0, 7]^2, \qquad \mathbf{u}_{\text{page}} = \operatorname{sat}(\mathbf{p}_f - \mathbf{p}_{\text{local}})$$

$$\text{vid}(l, \mathbf{p}_{\text{local}}) = 64 l + 8 p_{\text{local},y} + p_{\text{local},x} \in [0, 319]$$

#### 2. 滚动缓存免拷贝复用（绝对页标签逆映射）

与传统环绕（Toroidal）索引需要按 `(abs_xy mod 8)` 手动清理卷绕边界不同，本引擎维护容量为 `VSM_POOL_CAPACITY = 256` 的**持久化物理页池**，每个物理槽 $s \in [0, 255]$ 在 `tags_buf` 中持久记录其当前驻留的**绝对光空间坐标、层级与量化光源方向哈希**：

$$\text{tag}[s] = \big(A_x,\; A_y,\; l + 1,\; H(\mathbf{L})\big), \qquad H(\mathbf{L}) = \operatorname{hash}\!\big(\operatorname{round}(4096\,\mathbf{L})\big) \;\big|\; 1$$

每帧 `vsm_allocate.slang` 启动时，64 线程并行遍历全部 256 个物理槽，计算每个旧物理页在**当前帧滚动后 Clipmap** 中的虚拟页号 $\text{vid} = \text{vsmPageId}(\mathbf{A} - \mathbf{O}_l, l)$；只要该页仍在当前 $8\times 8$ 窗口内且光源哈希 $H(\mathbf{L})$ 及静态签名未变，即直接复用原物理槽 $s$，**零显存拷贝、零重新光栅化**实现平移滚动缓存命中！

#### 3. 相机相对投影与绝对光空间高度单调编码

为避免大世界浮点抖动，光栅阶段使用相机相对正交矩阵 `vsmProjection`（覆盖虚拟 $1024\times 1024$ 空间，Z 深度量程 $4096\text{ m}$ 居中于 `f.view_center.z`）。但在片段原子写入物理深度缓冲 `depth_buf` 时（[`shaders/common.slang`](../../shaders/common.slang#L1409-L1422)），系统还原**与相机位置完全无关的绝对光空间高度** $z_{\text{abs}}$，使相机移动时不破坏已缓存静态页深度：

$$z_{\text{abs}} = (z_{\text{ndc}} - 0.5)\cdot 4096.0 + z_{\text{center}}$$

由于 $z_{\text{abs}}$ 可正可负，采用全实数域保序的 IEEE-754 位变换（保留 `0` 作为空纹素哨兵）将浮点数映射为单调无符号整数，从而允许无附件光栅着色器直接通过 `InterlockedMax` 写入物理页深度池：

$$\operatorname{key}(z) = \operatorname{asuint}(z) \;\oplus\; \begin{cases} \text{0xFFFFFFFF}, & z < 0 \\ \text{0x80000000}, & z \ge 0 \end{cases}$$

---

### 3.2 脏页失效、静态内容签名与双切片物理页池管理

1. **内容哈希静态失效（`vsm_invalidate.slang`）**：
   对于每一个开启 `INST_FLAG_CAST_SHADOW_NEAR` 的实例，系统计算其光平面覆盖的 64 位页面矩形掩码 `vsmCoverage(f, l, xy, r)`：
   - **动态投影体**（`prev_model_idx != 0xFFFFFFFF` 或非静态风动蒙皮）：将其覆盖位通过 `InterlockedOr` 置入 `dynamic_mask_buf[0..9]`（10 个 `uint32` = 320 位）；
   - **静态投影体**：由实体代次键 `motion_key`、几何流式页版本号 `meshRevision`、镂空材质修订号 `casterMaterial`（非镂空材质仅改色不触发失效）与 12 个模型矩阵浮点位哈希出 32 位键 $k_i$，对覆盖的每个虚拟页 `vid` 执行顺序无关的 64 位交换聚合：

   $$S_0[\text{vid}] \leftarrow \sum_{i \in \text{page}} k_i \pmod{2^{32}}, \qquad S_1[\text{vid}] \leftarrow \bigoplus_{i \in \text{page}} \operatorname{mix}(k_i)$$

   只有当 `tags[s].w == H(L)` 且持久化 `cached[s] == (S_0[vid], S_1[vid])` 同时成立时，静态页才判定有效。因此，无论静态物体新增、删除、移动（新旧两页同时变动）、流式升级 LOD 或修改 Alpha-Cutout，均会精确触发静态切片重绘，且不漏检离屏页变化。

2. **粗到细优先准入与双切片合池（`vsm_allocate.slang` & `vsm_populate.slang`）**：
   - `vsm_allocate` 按 $l = 4 \to 0$（粗到细）顺序扫描 `wanted` 请求位图，优先保证大视野低频阴影不缺失；受每帧更新预算 `f.limits.w` 约束，未获预算的脏页保持未映射，自动平滑降级至更粗层级或远景级联。
   - 物理池 `vsm_pool`（`2048 × 4096 R32Sfloat`）纵向切分为两层：$y \in [0, 2048)$ 为 **Static Slice 0**，$y \in [2048, 4096)$ 为 **Merged Dynamic Slice 1**；`mapping[vid]` 的低 16 位存 `slot + 1`，bit 16 为 `has_dynamic` 标志，bit 17/18 分别指示本帧是否需要光栅静态/动态层。
   - 栅格化结束后，`vsm_populate.slang` 仅对脏页执行合并：若静态层脏则写入 Slice 0；若动态层脏则计算 `max(fixedDepth, dynamicDepth)` 写入 Slice 1——**静态原始深度层始终完好保留**，动态物体离开后下帧自动切回 Slice 0，无需重绘静态建筑与地形。

---

### 3.3 共享 BVH 阴影遍历、队列溢出自愈与 SMRT / PCF 滤波

#### 1. 共享 8-Way BVH 遍历与正交亚纹素剔除

`shadow_nodes.slang` 复用 `render-geometry` 的乒乓队列 `bvh_nodes_a/b_buf`，在每个节点任务 `job.w` 的高 16 位携带 6 位活跃视图掩码（bit $0..4$ 为 5 个 VSM 级联，bit $5$ 为远景级联），使跨多个级联的同一建筑仅遍历一次 BVH。每层的正交世界空间误差阈值（[`shaders/shadow_views.slang`](../../shaders/shadow_views.slang#L54-L58)）为：

$$\varepsilon_{\text{thresh}}(l) = \begin{cases} \varepsilon_{\text{near}} \cdot \dfrac{w_l}{w_0}, & 0 \le l < 5 \\ \varepsilon_{\text{far}}, & l = 5 \end{cases}$$

刚体三角簇在 `cluster_shadow_cull.slang` 中将其局部 OBB 投影到正交光轴 $(\mathbf{s}, \mathbf{t})$ 缩小阴影页足迹（防止细长栏杆污染方形区域），并执行 `coversShadowSample`（保留 $\frac{1}{16}$ 纹素保护带）剔除完全落于纹素采样中心缝隙之间的微簇；同时 `cs_check` 监控近/远三角与体素砖 4 条队列，若任一队列超出预算 `shadow_job_limit`，则立即作废受影响静态页标签并触发 `cs_retry` 回退至根节点切面，杜绝截断阴影进入持久缓存。

#### 2. 6-Ray × 3-Step SMRT 接触硬化软阴影、12-Tap PCF 与接触阴影（`shadow_mask.slang`）

- **跨页双切片 SMRT（`sampleVsmLevelSmrt`）**：在由近到远选取的 VSM 层级 $l$ 上，单纹素宽度 $\Delta_l = w_l / 128$，坡度自适应深度偏置 $b = \operatorname{lerp}(0.18, 0.70, 1 - N\cdot L)\cdot\max(1.35\Delta_l, 0.14)$，最大半影半径 $p_{\max} = \operatorname{clamp}(4.5\Delta_l, 0.14, 1.85)$。对 6 条经空间确定性 IGN 哈希旋转的 Vogel 盘方向 $\mathbf{r}_k$，沿太阳圆盘角半径正切 $\tau = \tan\theta_{\text{sun}}$ 执行 $s \in \{1, 2, 3\}$ 步二次间距步进：

$$d_s = \left(\frac{s}{3}\right)^2 \frac{p_{\max}}{\tau}, \qquad \mathbf{q}_{k,s} = \mathbf{q}_{xy} + \mathbf{r}_k \cdot (d_s \tau)$$

通过 `fetchVsmDepthCrossPage` 跨页无接缝读取对应物理切片遮挡高度 $z_{\text{occ}}$；若 $z_{\text{occ}} > q_z + b$，按真实遮挡距离 $d_{\text{blocker}} = z_{\text{occ}} - q_z$ 计算接触硬化锥宽并判定遮蔽：

$$\|\mathbf{r}_k\| (d_s \tau) \le 1.35 \cdot \max\!\big(d_{\text{blocker}}\,\tau,\; 1.15\,\Delta_l\big)$$

由此实现贴近遮挡物处锐利清晰、远离遮挡物处柔和展开的物理半影效果，并在级联边界宽带 `VSM_BLEND_WIDTH = 0.9` 页内平滑混合至更粗层级。

- **远景 12-Tap 旋转 Poisson PCF**：超出 VSM 覆盖或未分配页面时无缝衔接 `shadow_map_far`（$\pm 720\text{ m}$，$2048^2$），采用 12 点 IGN 旋转泊松盘采样（半径 `FAR_PCF_RADIUS = 1.85` 纹素，偏置 `0.00055`）。
- **4 步屏幕空间接触阴影（`evalScreenSpaceContactShadow`）**：对距相机 $< 55\text{ m}$ 的非 SGGX 表面，沿 $\mathbf{L}$ 在长度 $\operatorname{clamp}(0.022 d_{\text{cam}}, 0.14, 0.45)\text{ m}$ 内步进 4 次并与 `vis64_buf` Reverse-Z 深度作薄片厚度测试（$\Delta z \in (1.8\times 10^{-5},\; 0.0028/\max(0.18 d_{\text{cam}}, 0.4))$），补全鞋底、草根与细小接缝处微阴影。

---

### 3.4 硬件光追主阴影与锥形足迹 Alpha-Cutout（`ray_shadow.slang` + `ray_coverage.slang`）

当 `RayShadows` 激活时，[`shaders/ray_shadow.slang`](../../shaders/ray_shadow.slang) 对每个非自发光表面像素（对植被、Toon、次表面或薄透射材质跳过背面剔除，启用双面测试），在太阳方向 $\mathbf{L}$ 周围以盘面采样抖动光线方向：

$$\mathbf{d} = \operatorname{normalize}\!\big(\mathbf{L} + \tan\theta_{\text{sun}} \cdot \operatorname{sampleDisk}(\mathbf{L}, \text{seed})\big)$$

并通过 BDA 零描述符转换 `OpConvertUToAccelerationStructureKHR(tlas)` 发起 `RayQuery<RAY_FLAG_ACCEPT_FIRST_HIT_AND_END_SEARCH>`：
- **不透明快路径**：纯不透明实例或启用 `FIXED_OPAQUE_SURFACES` 时设置 `RAY_FLAG_FORCE_OPAQUE`，全程由 RT Core 硬件直接提交，无需回到着色器循环。
- **精确局部基底锥形足迹 Alpha-Cutout（[`shaders/ray_coverage.slang`](../../shaders/ray_coverage.slang#L45-L80)）**：对非不透明候选三角形命中点，设三角形世界空间两边 $\mathbf{e}_1 = \mathbf{p}_1 - \mathbf{p}_0$、$\mathbf{e}_2 = \mathbf{p}_2 - \mathbf{p}_0$，对应 UV 差 $\Delta\mathbf{u}, \Delta\mathbf{v}$，单位法线 $\mathbf{n} = (\mathbf{e}_1 \times \mathbf{e}_2) / \|\mathbf{e}_1 \times \mathbf{e}_2\|$，光线锥在命中距离 $t$ 处的直径 $D = t \cdot \frac{2}{|P_{11}| H}$。将其按入射夹角投影至三角形切平面得等效宽度 $w = D / \max(|\mathbf{n}\cdot\mathbf{d}|, 0.2)$，并沿正交局部基底 $\mathbf{u} = \mathbf{e}_1 / \|\mathbf{e}_1\|$ 与 $\mathbf{n} \times \mathbf{u}$ 精确求逆（克服狭长斜三角形独立边长近似低估足迹的问题）：

$$\mathbf{t}_x = \Delta\mathbf{u} \cdot \frac{w}{\|\mathbf{e}_1\|}, \qquad \mathbf{t}_y = \left(\Delta\mathbf{v} - \Delta\mathbf{u}\,\frac{\mathbf{u}\cdot\mathbf{e}_2}{\|\mathbf{e}_1\|}\right) \cdot \frac{w\,\|\mathbf{e}_1\|}{\|\mathbf{e}_1 \times \mathbf{e}_2\|}$$

随后调用与主光栅、VSM 完全同源的 `coverage(cam, vt_table_bda, mat, uv, tx, ty) >= mat.pbr_params.z`（含校准 Mip Alpha 与材质字节码不透明度切片），通过则调用 `q.CommitNonOpaqueTriangleHit()` 终结查询。

---

## 4. 运行时逻辑与执行流程

`add_shadow_systems` 将两条互斥分支统一注册到 `RenderSystemGraph`（全部在 `RdgQueue::Graphics` 队列执行）：

```mermaid
flowchart TD
    Up["上游: render-geometry (HiZFinal / vis64) & render-material (GBuffer)"] --> Check{"rays.primary() != 0 ?"}

    Check -- "是 (硬件主阴影 — 0B VSM显存)" --> RayS["RayShadow (MegaGeometryRayShadows: Inline RayQuery + 锥形足迹 Alpha-Cutout)"]
    RayS --> OutMask["共享输出: bb.shadow_mask (ShadowMask)"]

    Check -- "否 (5级 VSM + 远景级联)" --> VsmStart["VsmClearMask & VsmInvalidate (动态位图 + 静态内容签名)"]
    Up --> Mark["VsmMark (vis64 重建标记可见虚拟页 + 128x128 远景接收掩码)"]
    VsmStart --> Alloc["VsmAllocate (绝对页标签逆映射复用 + 粗到细准入 + 生成脏列表)"]
    Mark --> Alloc

    Alloc --> Trav["ShadowTraversal (8-Way BVH 6视图共享遍历)"]
    Alloc --> Idx["IndexedShadowCull (传统网格近/远裁剪)"]
    Alloc --> Clr["VsmClearTiles (Indirect 仅清零脏页静/动态层)"]

    Trav --> Cull["ShadowCull (簇级裁剪 + 16砖分组 + 流式保活)"]
    Cull --> Chk1["ShadowCheck (溢出校验 + 失效受损静态页)"]
    Chk1 --> Retry["ShadowRetry (若溢出则回退安全根切面)"]
    Retry --> Chk2["ShadowCheckRetry (复核根切面队列)"]

    Idx --> RN["VsmRasterNear (无附件 1024x1024 原子写物理层: 传统 + Mesh三角 + 16砖DDA)"]
    Chk2 --> RN
    Clr --> RN

    Idx --> RF["VsmRasterFar (2048x2048 D32Sfloat Clear=0.0 远景级联)"]
    Chk2 --> RF

    RN --> Merge["VsmMerge (Indirect 写 Slice 0 静态层 & max合成 Slice 1 动态层)"]
    Merge --> Res["VsmResolve (跨页双切片 6x3 SMRT + 远景 12-tap PCF + 4步接触阴影)"]
    RF --> Res
    Res --> OutMask
```

### 持久化跨帧状态与生命周期

- **延迟初始化**：`VsmShadowState::get` 仅在 VSM 首次启用时通过 `FeatureStorage::get_or_init` 分配物理池与元数据缓冲；光追主阴影模式下完全跳过。
- **跨帧外部输出保护**：`Vsm::Resolve` 对 `vsm_pool`（`ShaderSampledRead`）、`vsm_tags_buf` 与 `vsm_depth_buf` 调用 `mark_external_*_output`，确保缓存页面跨帧存活且布局正确交接至下一帧。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 上游输入

| 逻辑产品 / 资源 | 生产者 | 用途 |
| :--- | :--- | :--- |
| `Visibility`（`vis64_buf`） | `render-geometry` | `RayShadow`、`VsmMark` 与 `VsmResolve` 均由 `vis64_buf` 重建世界坐标（无需额外世界坐标 GBuffer）。 |
| `GBuffer`（`bb.gbuf_normal`, `bb.gbuf_albedo`） | `render-material` | 提供表面法线（用于法线偏移、背面剔除、双面材质与接触阴影）及着色模型/材质槽（`surface_buf`）。 |
| `ShadowView`（`fb.vsm_frame_buf`） / `View` | `engine-render-core` (`ViewUniforms`) | 提供双精度对齐的 `GpuVsmFrame`（5 级原点、光空间基底与光向哈希）及 `shadow_view_proj_far`。 |
| `TLAS` + `cutouts` 表面表 | `engine-render-core` (`RayScene`) | 由 `RayShadows::request_resources` 声明需求触发构建，经 `env.shadow_reads` 声明只读依赖。 |
| `Instances` / `GeometryPages` / `SkinBuffer` / `Materials` | `engine-render-core` | VSM 失效检测、8-Way BVH 遍历及光栅化阶段解引用。 |

### 5.2 下游输出

| 逻辑产品 / 物理资源 | 主要消费者 | 契约说明 |
| :--- | :--- | :--- |
| `ShadowMask`（`bb.shadow_mask`） | `render-denoise`（`add_shadow_filter`）、`render-lighting`（直接光与大气/雾效） | 主方向光屏幕空间可见性掩码（`[0, 1]`）。 |
| `VsmResources`（黑板自定义类型，仅 VSM 激活时发布） | `render-effects`（体积雾阴影采样）、`render-lighting`（二次命中/间接光采样） | 暴露 `pool`、`far_map`、`mapping_buf` 与 `mapping_bda`；未激活 VSM 时黑板无此条目。 |
| `GeometryFeedback` / 统计计数 | `engine-render-core` (`FrameOutput`) | VSM 命中率、脏页数、阴影重试/溢出计数及阴影视角触发的流式页请求（当 `cam.shadow_streaming != 0`）。 |

### 5.3 CI 依赖边界约束

依据 [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) 与 [`crates/render-shadow/Cargo.toml`](../../crates/render-shadow/Cargo.toml)：
- **零兄弟特性互依（CI 强断言）**：禁止依赖任何其他 `render-*` 或 `scene-*` crate；与 `render-geometry` 共用的 BVH 乒乓缓冲、流式几何页及 `BvhPass::Shadow` 逻辑完全经由 `engine-render-core` 共享契约桥接。
- **显式受控的 Vulkan 依赖**：因延迟管理 `VsmShadowState` 持久化 GPU 图像/缓冲资源，`render-shadow` 直接依赖 `engine-rhi-vulkan`（不直接依赖 `ash`），未列入 5 个禁止 `engine-rhi-vulkan` 的纯计算/后处理特性包清单。

---

## 6. 验证命令与测试覆盖

```powershell
# 1. 编译检查 render-shadow（含 build.rs 全部 20 个 Slang -> SPIR-V 目标编译）
cargo check -p render-shadow --offline --locked

# 2. 运行 CI 模块依赖边界测试，确认零 render-* 互依与零 scene-* 反向依赖
cargo test -p engine-runtime --test module_boundaries --offline --locked

# 3. 验证 engine-render-core 中的阴影视锥、VSM 布局与 RayScene 表面绑定测试
cargo test -p engine-render-core ray_scene --offline --locked
cargo test -p engine-render-core snapshot --offline --locked
```
