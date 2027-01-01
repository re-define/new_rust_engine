# `render-geometry` — 几何剔除、曲面细分与可见性光栅

- **Crate 路径**　[`crates/render-geometry`](../../crates/render-geometry/Cargo.toml)
- **实现入口**　[schedule.rs](../../crates/render-geometry/src/schedule.rs) · [culling.rs](../../crates/render-geometry/src/culling.rs) · [raster.rs](../../crates/render-geometry/src/raster.rs) · [tessellation.rs](../../crates/render-geometry/src/tessellation.rs)

## 职责与边界

[默认渲染图](../../crates/engine-runtime/src/render_systems.rs)通过 `add_visibility_systems` 注册主视图的两遍剔除和光栅。输入为当前视口相机、GPUScene 实例、已驻留几何页和历史深度。输出为材质和调试视图共享的 `VisBuffer64`、当前视口的 Hi-Z 历史及流送反馈。阴影和光追各自选择可见集合。

[网格上传策略](../../crates/engine-render-core/src/gpu_scene/upload.rs)根据 Mesh Shader 能力和网格策略选择 DAG 或传统索引路径。只有支持 Mesh Shader 且存在活动 DAG 实例时才启用簇遍历。缺少 Mesh Shader 时不能假定只靠软件微三角形就能绘制全部 DAG。烘焙格式归[资产模块](engine-assets.md)，物理页预算、安装和退役归[渲染内核](engine-render-core.md)。

## 数据流与生命周期

### 从剔除到流送反馈

1. [帧内准备](../../crates/render-geometry/src/lib.rs)将脏补丁散射到持久实例表，清零可见性、反馈和计数器，按传统批次模板复位间接绘制参数。实例剔除只遍历动态和静态有效区间。主遍借用上一帧 Hi-Z，将暂时不可见的实例、BVH 节点和簇送入各自的延迟队列。
2. [簇播种](../../shaders/geometry/cluster_instances.slang)按 Morton 单元、实例和装配部件展开根节点。[BVH 遍历](../../shaders/geometry/cluster_bvh.slang)按烘焙的 `frontier` 掩码分配 64 个线程，决定沿 8 叉树推进一层或两层。恢复遍以 `HiZMid` 重测延迟任务，包含整棵树可在根部截断的实例。
3. [簇选择](../../shaders/geometry/cluster_occlusion.slang)结合屏幕误差和驻留标记取舍细节。仍需细分但替代页缺失时，`MESHLET_FLAG_STREAMING_LEAF` 保留粗簇。`visibleClusterPage` 标记已使用页，必要时按优先级请求子页。此时即使后续测试认为投影不覆盖像素，也会保留细节需求。[页安装](../../crates/engine-render-core/src/geometry_streaming/install.rs)在预算内保护待处理的父页、提交就绪页并更新链接。
4. [硬件绘制](../../crates/render-geometry/src/raster.rs)按单面不透明、双面不透明、透明裁切或 HLOD 过渡分箱。传统索引和簇命令可由 RDG 合并。硬件网格两个入口共享页解码、蒙皮、踩踏和绕序，分别输出不透明与覆盖测试的载荷。软件光栅在变换顶点之前按原线程顺序预取最多两个三角索引。软件微三角形与细分光栅共用 [24.8 定点边界](../../shaders/geometry/soft_rast_24_8.slang)。跨管线对照深度时需同时检查 [FMA 变换](../../shaders/core/common.slang)、`precise` 编译选项和裁切前的屏幕导数。
5. 低倍细分直接光栅化，高倍走多级补丁分裂和[补丁光栅](../../crates/render-geometry/src/tessellation.rs)。主遍和补洞遍的可见性都指回基底三角形。SGGX 体素砖按对数深度桶排序，按投影跨度选择硬件或软件 DDA。没有对应内容时不录制该类工作。
6. 主遍产出 `HiZMid`，恢复遍补绘后产出 `HiZFinal`。空视图仍清零深度并保留中间金字塔供下一帧使用。最终金字塔按屏幕追踪需求增加最近深度层。

### 计算方法与适用条件

竞争同一 `VisBuffer64` 像素时，裁切与砖块的深度预查通过设备级原子读取完成。页使用位图和反馈哈希表同样对并发读写使用原子访问。后续只读阶段由 RDG 屏障保护。

间接参数由成功预留连续区间的首线程发布。多个区间允许乱序完成，变化的维度用原子最大值更新，恒为一的维度仅由从零开始的区间写入。软件三角形只读取表的下半区，细分使用上半区。位移采样和法线扰动共用 `displacementAtlasUv` 的虚拟纹理回退与接缝处理。

#### `VisBuffer64` 64 位原子编码（`shaders/core/common.slang`）
$$\text{vis64} = \big(\operatorname{uint64}(\operatorname{asuint}(z_{\text{rev}})) \ll 32\big) \mid \text{vis\_id}$$
单条 `InterlockedMax` 同步完成 Reverse-Z 深度竞争与图元身份落盘。`vis_id >> 30` 区分 DAG/细分三角形（`0b00`）、SGGX 体素砖块（`0b01`）、传统间接网格（`0b10`）与直接传统网格（`0b11`），完整位域见 [data-structures-and-abi.md](../data-structures-and-abi.md)。

#### 轮廓切线锥屏幕误差与 64 线程双层融合 BVH 遍历（`shaders/geometry/ndag.slang`）
- **抗剪切奇异值上界**　$s(M) = \sqrt{\max_i\left(\|\mathbf{c}_i\|^2 + \sum_{j \neq i}|\mathbf{c}_i\cdot\mathbf{c}_j|\right)}$。
- **切线锥有效投影距离**　对视空间中心距 $d = \|\mathbf{c}\|$、深度 $z$、横向偏移 $l = \sqrt{\max(d^2 - z^2, 0)}$、切线长 $t = \sqrt{\max(d^2 - r^2, 0)}$。
  $$\cos\theta_{\mp} = \frac{z t \mp l r}{d^2}, \qquad d_{\text{eff}} = \operatorname{saturate}(\cos\theta_{\mp})\cdot \max([z - r,\ z + r],\ z_{\text{near}}), \qquad S = \frac{\text{lodScale}\cdot f_{\text{px}}}{d_{\text{eff}}}$$
  公式适用于未被近裁剪面截断的投影，切点越过近裁剪面时由 `projectedEdgeScales` 修正。遍历以 `max_error * S.x` 判断是否继续，用 `geometric_error * S.y` 和 `hasStreamingFallback` 排除已有完整替代的粗层。簇级最终判定使用该簇 LOD 球的 `cameraError`。
- **双层融合预算**　给定队列节点数 $N$ 与工作组预算 $E$（$c = \min(N, E)$），将 $G_{\text{fused}} = \lfloor(8c - \min(N, 8c))/7\rfloor$ 个工作组升级为单次展开 64 孙节点的双层模式，省去整层全局队列读写往返。

#### Nießner & Loop 法线锥位移包围盒与递归曲面细分（`shaders/geometry/tess_patch_split.slang`）
在 6 层递归 `PatchSplit` 中，针对法线锥半角 $\alpha$（$\cos\alpha$）与最大位移量 $D$，沿各轴计算球冠极值。
$$A = \cos\alpha \cdot |c_n|, \quad B = \sqrt{(1 - \cos^2\alpha)(1 - c_n^2)}, \quad [\text{cap}_{\min}, \text{cap}_{\max}] = \big[A - B,\ |c_n| \ge \cos\alpha\ ?\ 1 : A + B\big]$$
据此扩张子补丁 AABB 执行 5 平面视锥与双遍 Hi-Z 遮挡剔除（Pass 1 用 `prev_model` 重投影并将被遮挡补丁暂存至 `OccludedPatches` 供 Pass 2 恢复），直至三边对称细分因子 $\max(\text{tf}) \le 14$ 送入 `[64, 1, 1]` `TessPatchRasterize` 求值 PN 曲面、RVT 高度图与纹理位移并执行 24.8 定点光栅化。

#### 64 桶体素排序与反转掩码 3D DDA（`shaders/geometry/brick_soft_rast.slang`）
- [硬件砖块任务](../../shaders/core/ndag_abi.slang)记录首砖。簇内至多 128 个已占单元时每组最多处理 8 砖，更密的簇每组最多处理 2 砖，保证单元序号能放入 7 位。材质解析与体素视图都从任务首砖的连续单元偏移还原实际命中的砖及其骨骼。深度相同时按稳定的实例、部件、簇和单元顺序判定。
- `PageBudgets.hardware_brick_jobs` 指定每遍硬件任务上限。首次遇到体素时分配两条常驻结果队列。容量变化时按完成时间线退役旧队列，重新规划临时排序空间。光栅化读取排序阶段接受的任务数，溢出统计保留总需求。
- 对数深度桶 $b = \operatorname{clamp}\!\left(\left\lfloor \frac{\log_2(\operatorname{clamp}(z, 2, 2500)) - 1}{\log_2(2500) - 1}\times 64 \right\rfloor, 0, 63\right)$ 实现从前向后派发。
- 12 步 Amanatides-Woo DDA 利用烘焙时预先 `reverse_bits()` 的 64 位砖块占据字，以单条移位符号判定 `int64_t(rev64 << (x + 4*y + 16*z)) < 0` 测试体素命中，并通过 SGGX 微片卷积修正等效粗糙度。
  $$\alpha_{\text{eff}}^2 = \frac{\alpha_g^2 + \alpha_g\alpha_m + \alpha_m^2}{1 + \alpha_g\alpha_m + \alpha_g^2\alpha_m^2}$$

## 修改与扩展

修改簇或可见性位编码时，核对烘焙数据、CPU 容量、Slang 写入和材质解码。加入新的细分路径要同步边界、绕序、位移、历史失效和间接参数访问。

[构建脚本](../../crates/render-geometry/build.rs)声明入口、阶段和宏。在 [push.rs](../../crates/render-geometry/src/push.rs) 给同一结构的全部变体补齐 `assert_push_abi!`。特别检查传统可见性与簇覆盖率的 `NO_INTERPRETED_MATERIALS` 分支。字节跨度检查无法识别同宽字段交换，需比对地址、字偏移和两遍计数器的含义。

### 可见性与 RDG 资源依赖

- [缓冲键](../../crates/engine-render-api/src/products/buf.rs)把 可见性与细分中间队列交给瞬态池。最终列表保留在帧槽内，材质与[调试视图](render-post.md)通过 `track_visibility_lists` 共享同一组 RDG 句柄。
- [剔除阶段](../../crates/render-geometry/src/culling.rs)主遍通过 `instMesh` 读取网格表。恢复遍单独读取 `HIZ_DEFERRED`，原子写入 `HIZ_RECOVERED` 和 `INDEXED_TRIS`。后一个计数来自 [appendDraw](../../shaders/geometry/cull_frustum.slang)。两项写入构成连续的 8 字节区间，其他反馈写入仍可重叠。
- 簇播种、BVH 遍历与遮挡复用 `cluster_accesses`。软硬簇光栅和细分同样通过 [GpuSceneCache::cluster_tables](../../crates/engine-render-core/src/gpu_scene.rs) 登记相机间接引用的网格表和装配变换表，按实际入口选择计算或图形读取阶段。
- [Hi-Z 构建](../../shaders/geometry/hiz_build.slang) 每次派发最多生成 5 级 mip。`HiZMid` 与 `HiZFinal` 仅在 `write_footer != 0` 的末次派发读取相机并写入本帧投影视图矩阵、世界位置和有效位。首组读取 `VisBuffer64`，后续分组读写同一深度金字塔。
- `DepthPass` 在主遍首次清除反向深度，后续段执行 `Load`。传统索引和簇命令分开提交时，中间段必须 `Store`，只有恢复遍的最后一段可以 `DontCare`。合并后沿用首段的加载与末段的保存策略。审计变体还要登记经 `cam.vis_frame_bda` 读取的帧描述符和原子反馈。
- 软件三角形与体素砖块均以计算着色器读取相机。`SoftTriangles` / `RecoverySoftTriangles` 额外读取 `Materials` 与 `RvtPages`（植被踩踏经相机描述符间接读取当前帧 RVT 表、各卷页表与图集）。软件体素无此依赖。
- 曲面细分通过 `tess_inputs` 共享相机、实例、蒙皮与两张细分查找表的读取声明。仅初始化分裂参数或播种遮挡补丁的派发不读取相机。直接细分与叶片光栅读取材质及 VT/SVT/RVT 数据，递归分裂额外登记历史模型矩阵，六层复用同一组 RDG 资源编号。恢复播种仅提交遮挡补丁、分裂队列与计数器地址，保持 `PatchSplitPush` 布局一致。

## 验证与排障

在仓库根目录运行 `cargo test -p render-geometry --lib --offline --locked`。两个 CPU 用例直接编译 RDG，检查恢复遍两项统计对读回的屏障，以及合并开启和关闭时深度附件的加载、保存与最终丢弃。

再运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。[合成几何夹具](../../crates/engine-gpu-tests/tests/gpu_suite/ndag/synthetic.rs)对照软硬覆盖、裁切孔洞、遮挡恢复和混合权重包围体。[城区审计](../../crates/engine-gpu-tests/tests/gpu_suite/ndag.rs)在驻留集合一致时对照剔除路径。若出现裂缝或漏绘，先查两遍溢出计数、恢复数和请求页，再核对同像素的深度与标识。

参阅 [render-material](render-material.md)。
