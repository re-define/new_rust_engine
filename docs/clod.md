# 连续细节层级与虚拟几何 DAG（Continuous LOD & HLOD）

> **覆盖层级**：[`engine-assets`](./modules/engine-assets.md)（统一三角/体素 DAG 烘焙与质量门槛）$\to$ [`engine-render-core`](./modules/engine-render-core.md)（`StaticScene` / `.hcut` HLOD 归并、`Handoffs` 屏幕门交接与流送预取）$\to$ [`render-geometry`](./modules/render-geometry.md)（GPU 切线投影误差切割）  
> **关联专题**：[几何 / 材质 / 纹理管线](./geometry-material-texture.md) · [NDAG 裁剪与光栅化](./ndag-culling.md) · [统一遍历状态机](./traversal.md)

`NewRustEngine` 在两个空间尺度上构建了无缝衔接的连续细节层级（Continuous LOD，CLOD）体系：在**资产内部（亚米到百米级）**，由统一三角 + SGGX $4\times 4\times 4$ 稀疏体素 Cluster DAG（`.ndag` v12）按亚像素切线投影误差执行无裂隙局部切面细化；在**开放世界宏观尺度（百米到千米级高空）**，由静态分区 HLOD 树割、内容寻址 `.hcut` 模板归并缓存与可逆屏幕门交接（`Handoffs`）消解远景 Draw Call 与实例密度爆炸。

---

## 1. 核心架构与真实源码映射

| 子系统 | 关键文件 | 核心类型与职责 |
| :--- | :--- | :--- |
| **DAG 主构建与限制** | [`crates/engine-assets/src/dag_bvh.rs`](../crates/engine-assets/src/dag_bvh.rs)、[`limits.rs`](../crates/engine-assets/src/dag_bvh/limits.rs) | `bake_mesh_dag_bvh`、`MAX_MESHLET_VERTS = 128`、`MAX_MESHLET_TRIS = 128`、`MAX_BVH_FANOUT = 8` |
| **Meshlet 与均衡分组** | [`crates/engine-assets/src/dag_bvh/partition.rs`](../crates/engine-assets/src/dag_bvh/partition.rs) | 30 位 3D Morton 排序、共享边双图 Meshlet 生长与 Kernighan-Lin 跨边最小化均衡二分 |
| **三角 vs 体素竞争决策** | [`crates/engine-assets/src/dag_bvh/reduction.rs`](../crates/engine-assets/src/dag_bvh/reduction.rs)、[`qem.rs`](../crates/engine-assets/src/dag_bvh/qem.rs)、[`voxelize.rs`](../crates/engine-assets/src/dag_bvh/voxelize.rs) | 在统一对象空间长度误差度量下让 QEM 三角简化与 SGGX 16 光线体素化竞争并强制严格单调 |
| **8-Way SAH BVH** | [`crates/engine-assets/src/dag_bvh/hierarchy.rs`](../crates/engine-assets/src/dag_bvh/hierarchy.rs) | LOD 分带隔离（根切面归入独立带 7）、固定槽容量 SAH 划分与 4 字节 `frontier` 掩码 |
| **GPU 切线投影切割** | [`shaders/ndag.slang`](../shaders/ndag.slang)、[`shaders/cluster_bvh.slang`](../shaders/cluster_bvh.slang)、[`shaders/cluster_occlusion.slang`](../shaders/cluster_occlusion.slang) | `extentScale`、`projectedEdgeScales`、`cameraScale`、`cameraError`、`selectCluster` |
| **流送预取与滞回调控** | [`crates/engine-render-core/src/geometry_streaming.rs`](../crates/engine-render-core/src/geometry_streaming.rs)、[`paging.rs`](../crates/engine-render-core/src/paging.rs) | `BASE_ERROR_PX = 0.375`、领先 20% 预取阈值 `0.3125 px`、`QualityScale` 自适应缩放 |
| **`.hcut` HLOD 与交接** | [`crates/engine-render-core/src/static_scene/aggregate.rs`](../crates/engine-render-core/src/static_scene/aggregate.rs)、[`aggregate/cache.rs`](../crates/engine-render-core/src/static_scene/aggregate/cache.rs)、[`handoff.rs`](../crates/engine-render-core/src/static_scene/handoff.rs) | `HC02` 内容寻址 `.hcut` 缓存、`Templates`/`Merged` 静态合并与 0.15 s 可逆屏幕门 `Handoffs` |

---

## 2. 虚拟几何 Cluster DAG 构建与父子误差严格单调性

### 2.1 自底向上 DAG 构建循环

[`bake_mesh_dag_bvh`](../crates/engine-assets/src/dag_bvh.rs) 从 LOD-0 原始网格出发自底向上构建多级无环有向图（DAG）：

```mermaid
flowchart TD
    L0["LOD-0 三角网格 (Morton3D 排序 + 共享边双图切分 <=128V/<=128T Meshlet)"] --> Grp["Cluster 分组 (刚体<=16簇 / 蒙皮<=8簇 / 体素<=4簇; KL 4轮交换打破旧边界)"]
    Grp --> Lock["锁定组边界顶点 & 开放/接缝边 (保证相邻 Group 100% 无缝)"]
    Lock --> Comp{"对象空间误差竞争 (reduction.rs)"}
    Comp -- "QEM 三角误差更小" --> QEM["Parent::Triangles (5D属性Schur + 局部体积守恒)"]
    Comp -- "SGGX 体素误差更小且<=砖预算" --> Vox["Parent::Voxels (4D R4 16光线直追 LOD-0 + CoverageHeap 26邻域迁移)"]
    Comp -- "均超预算 / 无法收敛" --> Ret["Parent::Retain (标记为最终根切面节点)"]
    QEM --> Next["重切为父级 Meshlet (数量约减半) 并写单调误差"]
    Vox --> Next
    Next --> Done{"剩余簇组已收敛至根预算 ?"}
    Done -- "否" --> Grp
    Done -- "是" --> Root["剩余根切面 parent_error = +∞ -> 构建 8-Way SAH BVH & 打包 .ndag v12"]
    Ret --> Root
```

关键边界打散机制：在第 $\ell$ 层形成父级 Meshlet 后，下一层分组（`group_tri_clusters`）在加权邻接图中对**跨越上一层组边界的边赋权 $16$**（同胞边权 $12$、Morton 相邻边权 $1$），再经递归二分与最多 4 轮 Kernighan-Lin 边界交换将相邻旧边界吸入同一新组内部——上一层被锁定的边界顶点在下一层即获得自由折叠权限，从根源上消除传统分块简化随层级加深出现的边界锁死折痕。

### 2.2 父子误差严格单调不变式与唯一切割定理

为了使 GPU 在每个叶簇仅凭自身局部元数据即可无通信并行决定渲染归属，[`reduction.rs`](../crates/engine-assets/src/dag_bvh/reduction.rs) 对每一个生成的父组强制施加 **ULP 级严格单调递增误差**与共享 LOD 包围球合并：

$$
e_{\text{parent}} = \max\!\Bigl(e_{\text{local}},\; \operatorname{next\_up}\bigl(\max_{c \in \text{group}} e_c\bigr),\; \texttt{f32::MIN\_POSITIVE}\Bigr)
$$

其中 $\operatorname{next\_up}(x)$ 沿 IEEE-754 正方向严格推进至少 1 ULP，确保任何平面补丁（即便 $e_{\text{local}} = 0$）也严格满足：

$$
0 = e_{\text{LOD0}} < e_{\text{child}} < e_{\text{parent}} \le e_{\text{root\_parent}} = +\infty
$$

同时，父子两侧共用同一合并后的 `lod_sphere` 与 `d.lod` 无抖动变换矩阵。给定视图误差阈值 $\theta$（像素或正交世界误差），定义簇 $c$ 的渲染准入谓词：

$$
\text{render}(c) \iff \Bigl(e_{\text{parent}}(c) \cdot S_{\max}(\text{parent}) > \theta\Bigr) \;\land\; \Bigl(e_{\text{cluster}}(c) \cdot S_{\max}(c) \le \theta \;\lor\; \text{is\_streaming\_leaf}(c)\Bigr)
$$

**水密唯一切割定理**：沿着 DAG 从根节点到任意 LOD-0 原始面片的任意一条路径，误差序列严格递增 $(0, e_1, e_2, \dots, +\infty)$，且相邻父子在同一投影尺度函数下比较，因此对于任意阈值 $\theta \in (0, +\infty)$，路径上**有且仅有唯一一个簇**同时满足“父误差大于 $\theta$ 且自身误差不大于 $\theta$（或其子页尚未驻留而作为 `MESHLET_FLAG_STREAMING_LEAF` 后备）”——由此从数学上保证渲染切面 **100% 无缝隙、无重绘（Zero Cracks, Zero Overdraw Duplication）**。

---

## 3. 精确屏幕空间切线投影误差公式与流送预取

### 3.1 径向切线视锥投影公式（`shaders/ndag.slang`）

传统仅用球心深度 $z$ 估算投影误差在大视场角（FOV）边缘或大半径近景包围球处存在严重低估或畸变。[`shaders/ndag.slang`](../shaders/ndag.slang) 中的 `projectedEdgeScales`、`extentScale` 与 `cameraScale` 推导了球体轮廓切线在视锥径向截面上的精确投影距离区间 $[D_{\min}, D_{\max}]$：

1. **抗剪切矩阵尺度上界（Gram 矩阵无穷范数）**：设 `d.lod` 的 $3\times 3$ 线性部列向量为 $\mathbf{a}, \mathbf{b}, \mathbf{c}$，保守包络非均匀缩放及层级装配剪切的最大奇异值上界：

$$
s_{\text{lod}} = \sqrt{\max\!\Bigl(\|\mathbf{a}\|^2 + |\mathbf{a}\cdot\mathbf{b}| + |\mathbf{a}\cdot\mathbf{c}|,\; \|\mathbf{b}\|^2 + |\mathbf{a}\cdot\mathbf{b}| + |\mathbf{b}\cdot\mathbf{c}|,\; \|\mathbf{c}\|^2 + |\mathbf{a}\cdot\mathbf{c}| + |\mathbf{b}\cdot\mathbf{c}|\Bigr)}
$$

2. **径向轮廓切线角余弦与近平面夹紧**：令相机相对空间中球心 $\mathbf{c}$ 的视图深度 $z = -(\mathbf{V}\mathbf{c})_z$、距相机距离 $d = \|\mathbf{c}\|_2$、侧向偏移 $\ell = \sqrt{\max(0, d^2 - z^2)}$、切线长 $t = \sqrt{\max(0, d^2 - r^2)}$：

$$
\cos\theta_{\mp} = \frac{z t \mp \ell r}{\max(d^2,\; 10^{-12})}
$$

当轮廓切点落于近平面 $z_{\text{near}}$ 之后（$\cos\theta \cdot t < z_{\text{near}}$）时，计算球与近平面交圆半径 $w = \sqrt{\max(0, r^2 - (z_{\text{near}} - z)^2)}$ 并将射线夹紧至近平面截面边缘 $\cos\theta' = z_{\text{near}} / \sqrt{u^2 + z_{\text{near}}^2}$（若相机位于近平面截圆内则置 $\cos\theta_{+} = 1$）。最终有效投影距离与最大/最小每局部单位像素尺度为：

$$
D_{\min,\max} = \operatorname{sat}(\cos\theta_{\mp}) \cdot \max(z \mp r,\; z_{\text{near}}), \qquad
f_{\text{px}} = \frac{1}{2}\max\!\bigl(H |P_{11}|,\; W |P_{00}|\bigr)
$$

$$
S_{\max,\min} = \frac{s_{\text{lod}} \cdot f_{\text{px}}}{\max(D_{\min,\max},\; 10^{-6})}, \qquad
\varepsilon_{\text{px}} = \varepsilon_{\text{world}} \cdot S_{\max}
$$

- **BVH 提前剪枝**：`node.max_error * S_max <= cull_limits.x` 说明整个子树误差均小于阈值，直接剪枝；`leaf.geometric_error * S_min > cull_limits.x && !hasStreamingFallback` 说明更细子代已完全驻留且全包围球都需细分，跳过粗叶组。
- **自适应误差容差与领先 20% 流送预取**：基准像素容差 `BASE_ERROR_PX = 0.375 px`，在显存/队列高压力下经 `QualityScale` 滞回控制器乘以因子 $2^{\text{step}/4}$（$\text{step} \in [0, 12]$）；CPU 端 [`ViewHints`](../crates/engine-render-core/src/geometry_streaming.rs) 在页注册时沿依赖 DAG 反向传播每页最大父割误差，一旦某未驻留页满足：

$$
e_{\text{parent}}(p) \cdot \text{ppu}_{\max} \ge \theta_{\text{prefetch}} = \frac{0.375}{1.2} = 0.3125\text{ px}
$$

即在进入 GPU 渲染切割线前提前 20% 触发异步 I/O 预取；GPU 反馈端按视觉增益 $\text{score} = \frac{f_{\text{px}}}{\max(z_c, z_{\text{near}})}\sqrt{\max(0, \min(\varepsilon_{\text{world}} s_{\text{lod}}, 2 r_{\text{world}}))}$ 对缺页优先排序。

---

## 4. SGGX $4\times 4\times 4$ 体素簇转换机制

远距针叶林、灌木、栅栏与复杂细碎建筑结构若强行用三角形简化，不仅会出现大量跨像素拓扑撕裂，而且微三角形光栅吞吐急剧下降。[`reduction.rs`](../crates/engine-assets/src/dag_bvh/reduction.rs) 在每一层简化中让 QEM 三角形与 SGGX 稀疏体素在**同一对象空间长度标度**下公平竞争（材质响应绝不偏置 LOD 选择）：

1. **初始体素间距与砖块预算适配**：对总表面积 $A$、三角形数 $T$ 的三角组，设目标体素数 $N_{\text{target}} = \operatorname{clamp}(\lfloor 0.4 T \rfloor, 24, \texttt{MAX\_VOXEL\_CELLS})$，初始体素边长与砖块预算上限为：

$$
p_0 = \max\!\left(0.75\sqrt{\frac{A}{N_{\text{target}}}},\; e_{\text{child}},\; 0.004\right), \qquad
B_{\text{budget}} = \left\lceil \frac{N_{\text{children}}}{2} \right\rceil \cdot \texttt{MAX\_BRICKS\_PER\_VOXEL\_CLUSTER}
$$

在最多 6 轮迭代中（每轮超砖预算则 $p \leftarrow 1.2\,p$），仅当 $e(p) < e_{\text{triangle}}$ 且占用 $4\times 4\times 4$ 砖块数 $\le B_{\text{budget}}$ 时，该组平滑转入 SGGX 稀疏体素表示（`Parent::Voxels`）。
2. **体素到更粗体素的直接 LOD-0 重追踪**：当体素组继续向更高层级合并时，`Group::cells` 设步长 $p = \max(1.55\,p_{\text{child}}, e_{\text{child}}, 0.006)$、目标体素数 $\operatorname{clamp}(\lfloor N/2 \rfloor, 12, 96)$，并在 `voxelize_group_child_voxels_sggx` 中仍对原始 LOD-0 `MeshRayGrid` 发射 16 条 4D $R_4$ 光线，彻底杜绝多级递归体素化产生的几何膨胀。
3. **跨体素迁移与外观无缝衔接**：被 `CoverageHeap` 移除的低覆盖率体素按 SGGX 投影面积权重向 26 邻域实心体素执行无序混合迁移，保持体积能量与剪影密度守恒；在着色端（[`shaders/direct_brdf.slang`](../shaders/direct_brdf.slang)），SGGX 植被微面元 BRDF 将体素编码的 `ndf_alpha`（$\alpha_g$）与材质粗糙度 $\alpha_m = r^2$ 执行解析卷积：

$$
\alpha_{\text{spec}}^2 = \frac{\alpha_g^2 + \alpha_g\alpha_m + \alpha_m^2}{1 + \alpha_g\alpha_m + \alpha_g^2\alpha_m^2}, \qquad
\sigma(\mu) = \sqrt{\mu^2 + \alpha_{\text{spec}}^2(1 - \mu^2)}
$$

使三角形叶面与远距 SGGX 体素砖在法线高光与剪影透光上实现近乎不可察觉的平滑过渡。

---

## 5. `.hcut` HLOD 静态归并与可逆屏幕门交接（`Handoffs`）

在宏观开放世界层级（如 Afterlight 2,390 个 48 m 分区与 297 m 高空视野），[`crates/engine-render-core/src/static_scene/`](../crates/engine-render-core/src/static_scene/) 在静态表示树（3 级 HLOD，见各场景 `scene.json`）上运行基于内容寻址 `.hcut` 缓存的真几何代理聚合：

### 5.1 `.hcut` 模板化归并缓存（`aggregate.rs` & `aggregate/cache.rs`）

1. **准入过滤**：跳过风动植被、蒙皮网格、水体、Alpha-Cutout 材质及已属于 `PROXY_HLOD` 的网格；对三角形数 $\le 128$ 的小网格直接保留为模板，对 $128 < T \le 8192$（`MAX_MERGED_TRIANGLES = 1 << VIS_DIRECT_PRIM_BITS`）的多簇网格保留独立剔除优势，对 $T > 8192$ 的重型静态高模调用 `simplify_static_mesh`（目标三角形数 $T_{\text{target}} = 1400\cdot(1 + 0.30\cdot\text{sensitivity})$，最大位移界 $0.08 R_{\text{bounds}}$，辅以双向有界 Hausdorff 表面校验与 7 视角 32×32 正交轮廓/辐射通量质量门槛）。
2. **`HC02` `.hcut` 磁盘缓存**：按 `(REVISION="HC02", SIMPLIFICATION_REVISION, BakeSurface::key, vertices, normals, uvs, indices)` 计算 64 位指纹写入 `hlod/<hash16>.hcut`（4 B CRC32 + 8 B id + 4 B 位移误差 + $12\cdot N$ 字节原始索引三元组）。**支持负缓存**（16 字节且 `error == 0` 表示某重型高模经质量校验被拒绝简化，后续启动 0 ms 跳过，如 Afterlight 启动实测 `hits=99 misses=0 rejected=59`）。
3. **布局去重多实例合并**：当一个静态表示节点内同一模板出现 $3 \le \text{count} \le \lfloor 8192 / T_{\text{tpl}} \rfloor$ 次时，以相对布局 `(mesh_id, relative_3x4_bits[])` 为键去重合并为单个 `hlod/merged/...` 静态网格，将数百个远景建筑实例坍缩为单次直连 Draw Call。

### 5.2 可逆树割 0.15 s 屏幕门淡入交接（`handoff.rs`）

当相机移动触发静态表示树割（Split / Merge / Aggregate-to-Aggregate 或流送地平线边界进出）时，[`Handoffs`](../crates/engine-render-core/src/static_scene/handoff.rs) 在不破坏阴影/光追权威切面的前提下，仅对主相机可见性执行 `SECONDS = 0.15 s` 的可逆互补屏幕门交接：

- 每个配对过渡保留归一化相位 $x \in (0, 1)$（单帧步进夹紧 $\Delta x = \min(\Delta t_{\text{view}} / 0.15,\; 0.25)$），中途反转移动方向时直接反向推进同一 $x$ 而无跳变；
- 三次 Hermite 阈值编码为 7 位阈值 + 第 7 位符号位（父节点写 `threshold | 128`，子集写 `threshold`）：

$$
m(x) = \operatorname{clamp}\!\Bigl(\operatorname{round}\bigl(128 \cdot x^2(3 - 2x)\bigr),\; 1,\; 127\Bigr)
$$

- 额外过渡行预算严格封顶于 $\operatorname{clamp}(\lceil N_{\text{selected}} / 8 \rceil,\; 4096,\; 16384)$，防瞬移爆炸；
- GPU 端（传统 VS/FS、Mesh FS、SW 三角光栅与 SW/HW 体素砖共享 [`common.slang::hlodCovers`](../shaders/common.slang)）以确定性纯整数秩：

$$
g(x, y) = (4398x + 383y) \bmod 2^{16}, \qquad r(x, y) = \left\lfloor \frac{6782 \cdot g(x, y)}{2^{16}} \right\rfloor \bmod 128
$$

按 $(r < m) \equiv (s = 1)$ 判定像素归属，保证新旧两代表示在屏幕任意像素上严格互斥且并集覆盖 100%，零闪洞、零 Z-fighting。

---

## 6. 验证命令

```powershell
# 1. 验证混合三角/体素 DAG 严格单调性、材质无偏性、表面 Hausdorff 界与投影质量门槛
cargo test -p engine-assets dag_bvh --offline --locked

# 2. 验证 .hcut 负缓存/CRC32/边界保护与 Handoffs 可逆屏幕门交接测试
cargo test -p engine-render-core static_scene --offline --locked

# 3. 验证流送预取与 QualityScale 滞回控制
cargo test -p engine-render-core geometry_streaming --offline --locked
```
