# GPU 显存架构、瞬态堆别名与生命周期审计（GPU Memory Architecture）

> **覆盖层级**：[`engine-telemetry`](./modules/engine-telemetry.md)（14 类账本与压力状态机）$\to$ [`engine-rhi-vulkan`](./modules/engine-rhi-vulkan.md)（`DeviceMemory`、`TransientMemoryHeap`、`StagingRingBuffer`、`DeferredDeletionQueue`、`ResourceValidation`）$\to$ [`engine-render-core`](./modules/engine-render-core.md)（1D 双管线瞬态装箱、`SharedGpuScratch`、`MemoryMonitor`）  
> **关联专题**：[系统图与 RDG 编译器](./system-graphs.md) · [渲染管线全景](./rendering.md) · [内存分布与类型尺寸](./memory-layout.md) · [运维与诊断手册](./operations.md)

`NewRustEngine` 的显存管理遵循**“唯一记账所有权、编译期自动别名、时间线零竞争回收、单调代次零 UAF 审计”**四项原则：`engine-rhi-vulkan` 封装 `gpu-allocator` 为每块物理设备维护唯一原子分类账本与对账清单；`engine-render-core` 基于 RDG 生命周期自动完成 1D 双管线瞬态堆装箱、双帧槽 `SharedGpuScratch` 复用与 30 帧周期驱动预算监测；压力等级仅做诊断告警，绝不静默篡改画质、流送容量或渲染路径。

---

## 1. 模块布局与显存数据流

| 组件 / 类型 | 所在模块与文件 | 核心职责 |
| :--- | :--- | :--- |
| `MemoryClass`（14 类）、`GpuMemoryStats`、`MemoryPressure` | [`crates/engine-telemetry/src/memory.rs`](../crates/engine-telemetry/src/memory.rs) | 14 类用途枚举、按类/全局字节与峰值统计、独立双表盘滞回压力状态机 |
| `DeviceMemory`、`DeviceAllocation`、`GpuAllocationReport` | [`crates/engine-rhi-vulkan/src/memory.rs`](../crates/engine-rhi-vulkan/src/memory.rs)、[`memory/inventory.rs`](../crates/engine-rhi-vulkan/src/memory/inventory.rs) | 物理分配唯一入口、按 `Allocation::size()` 单次记账、`VK_EXT_memory_budget` 查询与块级区间对账 |
| `TransientMemoryHeap`、`TransientImage`、`StagingRingBuffer`、`DeferredDeletionQueue` | [`crates/engine-rhi-vulkan/src/resources/images.rs`](../crates/engine-rhi-vulkan/src/resources/images.rs)、[`resources.rs`](../crates/engine-rhi-vulkan/src/resources.rs) | `VK_IMAGE_CREATE_ALIAS_BIT` 共享堆单次记账、单调 64-bit 暂存环与 $T_G$ 时间线延迟销毁 |
| `TransientInterval`、`pack_transient_intervals`、`PlacedResourceCache`、`TransientTargetPool`、`TransientBufferPool` | [`crates/engine-render-core/src/rdg/transient.rs`](../crates/engine-render-core/src/rdg/transient.rs)、[`gpu_scene/transient_pools.rs`](../crates/engine-render-core/src/gpu_scene/transient_pools.rs) | 双管线（Graphics + AsyncCompute）1D 首次适应图像与缓冲双瞬态堆装箱（持久池化 + 16 帧 GC 放置缓存），管理 13+ 瞬态图与 19+ 单帧暂存缓冲并输出 2D 甘特图 |
| `SharedGpuScratch`、`DynamicFrameBuffers`、`MemoryMonitor` | [`crates/engine-render-core/src/gpu_scene/frame_buffers.rs`](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs)、[`gpu_scene/memory.rs`](../crates/engine-render-core/src/gpu_scene/memory.rs) | 双帧槽共享纯 `GpuOnly` 可见性/光簇工作区与帧末零等待显存采样 |
| `ResourceValidation`、`ResourceFrame`、`ImageInfo` | [`crates/engine-rhi-vulkan/src/validation.rs`](../crates/engine-rhi-vulkan/src/validation.rs)、[`validation/frame.rs`](../crates/engine-rhi-vulkan/src/validation/frame.rs)、[`validation/images.rs`](../crates/engine-rhi-vulkan/src/validation/images.rs) | 单调代次资源森林追踪、BDA 越界检验、BC 压缩块足迹验证与零泄漏收尾断言 |
| `VsmShadowState`（惰性） / `SharedWindAsset` | [`crates/render-shadow/src/vsm_state.rs`](../crates/render-shadow/src/vsm_state.rs)、[`crates/engine-render-core/src/ray_scene/wind.rs`](../crates/engine-render-core/src/ray_scene/wind.rs) | 硬件光追主阴影时零分配 VSM；资产级共享 NV CLAS 风动模板 |
| CSV / JSON 诊断导出 | [`apps/citadel-studio/src/memory_report.rs`](../apps/citadel-studio/src/memory_report.rs) | 输出全 14 类逐帧 CSV、`after_flush` 物理块清单与 Studio `GPU` / `Timeline` 面板遥测 |

```mermaid
flowchart TD
    Decl["渲染特性声明 MemoryClass / TransientImageDesc"] --> Alloc["GpuBuffer / GpuImage / TransientTargetPool (1D 双管线装箱)"]
    Alloc --> Dev["VulkanDevice::allocate (gpu-allocator + DeviceMemory 唯一账本)"]
    Dev --> Val["ResourceValidation (单调代次注册 + 所有权祖先链)"]
    Alloc --> Retire["过期/缩放/重排资源 -> DeferredDeletionQueue::push(retire_tl)"]
    Retire --> RHI["RhiThread 等待 T_G >= slot_tl -> 锁外先毁 VkHandle 再归还物理分配"]
    RHI --> Dev
    Dev --> Mon["MemoryMonitor::record_memory (帧末零阻塞采样 + 每30帧 VK_EXT_memory_budget)"]
    Ring["StagingRingBuffer (64 MiB 单调 64-bit 环)"] --> Mon
    Mon --> Metrics["RenderThreadMetrics -> TelemetrySnapshot / memory.csv / render.json"]
```

---

## 2. 14 类 `MemoryClass` 账本与四种字节口径

### 2.1 四种字节读数与块级对账恒等式

在 [`crates/engine-rhi-vulkan/src/memory/inventory.rs`](../crates/engine-rhi-vulkan/src/memory/inventory.rs) 中，所有数值严格以 $1\text{ MiB} = 1{,}048{,}576\text{ B}$ 换算，并按需在锁外核对块级无重叠（$\text{offset}_k \ge \text{end}_{k-1}$）与三项精确恒等式：

$$
\sum_{c \in \text{MemoryClass}} \text{usage}(c) = \text{live}, \qquad
\text{live.bytes} + \text{padding} = \text{occupied}, \qquad
\text{occupied} + \text{unused} = \text{block\_capacity}
$$

| 观测口径 | 核心字段 | 物理含义 |
| :--- | :--- | :--- |
| **逻辑资源需求** | `live_bytes`、`local_bytes` | 全部存活 `DeviceAllocation` 之和及其具 `DEVICE_LOCAL` 属性的子集（共享 `TransientMemoryHeap` 仅计一次） |
| **块内已占用字节** | `after_flush.occupied_bytes` | `live_bytes + padding_bytes`，包含相邻子分配之间的硬件对齐空隙 |
| **分配器物理块容量** | `block_capacity_bytes` | `occupied_bytes + unused_block_bytes`，`gpu-allocator` 向 Vulkan 驱动申请的整块总容量 |
| **驱动本地堆遥测** | `driver_usage_bytes`、`driver_budget_bytes`、`heap_bytes` | `VK_EXT_memory_budget` 报告的进程总显存（含交换链、驱动内部着色器/页表等外部开销） |

### 2.2 RTX 5070 真机 14 类 `MemoryClass` 实测全景账本（1280×720）

以下数据由当前重构代码在 **NVIDIA GeForce RTX 5070（12 GB 物理本地堆 `11,943.00 MiB`，驱动可用预算 `11,175.00 MiB`）** 上执行 `--benchmark 30 --gpu-memory-report` 实测采集（第 40 帧，含 10 帧预热后）：

| `MemoryClass` | 典型物理资源归属 | Afterlight Auto RT (MiB / Allocs) | Afterlight VSM (MiB / Allocs) | Kovir Auto RT (MiB / Allocs) |
| :--- | :--- | :---: | :---: | :---: |
| **`Scene`** | 持久化 `instances_gpu_buf`(14 MiB)、`mesh_table_buf`、`material_table_buf`、`assembly_transforms_buf` | `15.61` (6) | `15.61` (6) | `15.61` (6) |
| **`Geometry`** | 传统网格顶点/索引/蒙皮流、按资产保存的 `.ndag` BVH 与簇组表元数据 | `35.05` (2,443) | `35.05` (2,443) | `3.13` (—) |
| **`GeometryPool`** | 按需 32 MiB 步进 64 KiB 根页池（Afterlight 2 Bank / Kovir 1 Bank）+ 256 MiB 流送页池（2048×128 KiB） | `320.00` (3) | `320.00` (3) | `288.00` (2) |
| **`Texture`** | 传统纹理、1024² STBN / 128² BRDF / 64² LTC 查找表、SVT 描述符 | `4.24` (8) | `4.24` (8) | `4.24` (8) |
| **`TexturePool`** | 3 组 $28\times 28$ 压缩 SVT 物理图集（BC7_sRGB / BC5 / BC7）+ 65,536 项线性页表 | `44.88` (4) | `44.88` (4) | `44.88` (4) |
| **`Shadow`** | 惰性 `VsmShadowState`（`VsmStaticDynamicDepth` 32 MiB + `VsmPhysicalPool` 32 MiB + `ShadowMap_Far` 16 MiB + 阴影砖/可见队列） | **`0.34`** (6) | **`99.55`** (19) | **`0.34`** (6) |
| **`Visibility`** | `VisBuffer64`、`HiZPyramidBuf`、`MatPixelList`、`ShadingMask4Bit` 及双槽共享 `SharedGpuScratch` 队列 | `375.82` (37) | `375.82` (37) | `375.82` (37) |
| **`Frame`** | 双槽 `DirtyPatches`(2×16 MiB)、`SkinsBank_GpuOnly`(2×16 MiB)、`CamBuf`、`LightBuf`、`WorldLightGrid`、反馈写缓冲 | `85.41` (30) | `85.41` (30) | `85.41` (30) |
| **`Target`** | 常驻非别名目标：`GBuf_Normal`、`Depth_ReverseZ`、`MotionVectors`、`TaaHistory[0..1]`、天空 LUT 组 | `34.95` (11) | `34.95` (11) | `34.95` (11) |
| **`Transient`** | RDG 图像堆 `RdgDynamicTransientHeap_0`（30.00 MiB，13 张瞬态图）+ 缓冲堆 `RdgTransientBufferHeap_0`（85.93 MiB，19 个单帧暂存缓冲，合计省 **81.14 MiB**） | **`115.93`** (2) | **`115.93`** (2) | **`115.93`** (2) |
| **`RayTracing`** | NV CLAS `ResidentClusters`、`SharedWindAsset` 模板、`SharedScratchPool`、近/远场 TLAS 与构建控制缓冲 | `613.89` (286) | `613.89` (286) | `35.26` (—) |
| **`Compute`** | 仅保留跨帧持久化缓冲（MegaLights 历史、`WorldCache` 24 级目录、`Gi12` / `RadianceCache` 历史与反射历史；原 124.98 MiB 单帧暂存已迁入 `Transient` 堆别名） | **`396.04`** (14) | **`396.04`** (14) | **`396.04`** (14) |
| **`Upload`** | 持久映射 64 MiB `StagingRingBuffer`（单调 64-bit 传输环） | `64.00` (1) | `64.00` (1) | `64.00` (1) |
| **`Readback`** | 主机可见 `GpuToCpu` 反馈镜像（`LdrReadback`、SVT/Geom/ClusterArgs 读回，`local_bytes = 0`） | `3.64` (11) | `3.64` (11) | `3.64` (11) |
| **合计 (`live` / `local`)** | 物理块对齐空隙仅数 KiB，分配/释放失败均为 `0/0`（较升级前净降 **23–36 MiB**） | **`2110.52` / `2106.87`** | **`2209.72` / `2206.07`** | **`1467.25` / `1463.60`** |
| **驱动本地堆 / 块容量** | `driver_usage / driver_budget` (`block_capacity`) | `2598.52 / 11175.00` (`2432.00`) | `2618.52 / 11175.00` (`2432.00`) | `1958.52 / 11175.00` (`1728.00`) |

---

## 3. 四大结构化显存压缩算法

### 3.1 `TransientMemoryHeap` 图像 + 缓冲双瞬态堆 1D 区间装箱（实测合计节省 81.14 MiB）

[`crates/engine-render-core/src/rdg/transient.rs`](../crates/engine-render-core/src/rdg/transient.rs) 彻底取代了硬编码瞬态堆分组。系统从编译后的 `RenderSystemGraph` 为每张内置或插件声明的瞬态图推导逻辑生命周期 $[f_{\text{gfx}}, l_{\text{gfx}}]$ 与可选异步计算窗口 $[f_{\text{async}}, l_{\text{async}}]$：

$$
e_{\text{first}} = \min(f_{\text{gfx}}, f_{\text{async}}), \qquad
e_{\text{last}} = \begin{cases} \texttt{usize::MAX}, & \text{if } \text{external\_output} \\ \max(l_{\text{gfx}}, l_{\text{async}}), & \text{otherwise} \end{cases}
$$

两图像 $A, B$ 禁止共享同一字节区域当且仅当：

$$
\text{conflicts}(A, B) \iff \bigl(e_{\text{first}}^A \le e_{\text{last}}^B \land e_{\text{first}}^B \le e_{\text{last}}^A\bigr) \;\lor\; \bigl(f_{\text{async}}^A \le l_{\text{async}}^B \land f_{\text{async}}^B \le l_{\text{async}}^A\bigr)
$$

`pack_transient_intervals` 先按 `memory_type_bits` 非零交集划桶，再按尺寸降序首次适应求最小对齐偏移：

$$
\text{offset}_i = \min\Bigl\{\, \operatorname{align\_up}(c, a_i) \;\Big|\; \forall j \text{ conflicting},\; \bigl[\operatorname{align\_up}(c, a_i),\; \operatorname{align\_up}(c, a_i) + \text{size}_i\bigr) \cap [s_j, e_j) = \varnothing \,\Bigr\}
$$

随后通过 `TransientImage::at_offset` + `TransientImage::bind_vec` 将 13 张 `VK_IMAGE_CREATE_ALIAS_BIT` 图像统一绑定至单个 `RdgDynamicTransientHeap_0`。在 1280×720 下，13 张图像独立分配总需 `72.09 MiB`（含硬件图像对齐），装箱后物理堆仅占 **`30.00 MiB`（`31,457,280 B`）**，实测节省 **`42.09 MiB`（`44,129,792 B`）**，节省率高达 **58.4%**。

### 3.2 `SharedGpuScratch` 双帧槽跨槽共享（节省约 386 MiB）

虽然引擎保持 `MAX_FRAMES_IN_FLIGHT = 2` 双槽 CPU 流水线，但 [`RhiThread`](../crates/engine-rhi-vulkan/src/rhi_thread/submit.rs) 保证帧 $N$ 的根图形/异步计算批次严格等待上一帧图形时间线 $T_G \ge t_{\text{prev}}$。因此，[`DynamicFrameBuffers::new_pair`](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) 将 20 个纯 `GpuOnly` 帧内瞬时工作缓冲收拢进 `SharedGpuScratch` 并在两个帧槽间以 `Arc<GpuBuffer>` 零拷贝共享：

| 共享缓冲组 | 容量公式（[`gpu_scene.rs`](../crates/engine-render-core/src/gpu_scene.rs)） | 单份体积 | 双槽共享省下 |
| :--- | :--- | :---: | :---: |
| BVH 乒乓 + 延迟队列 (`bvh_nodes_a/b`, `bvh_deferred`) | $3 \times 524{,}288 \times 16\text{ B}$ | 24 MiB | 24 MiB |
| 候选簇范围 + 延迟簇队列 (`cluster_candidates/deferred`) | $2 \times 2{,}097{,}152 \times 16\text{ B}$ | 64 MiB | 64 MiB |
| 硬/软两趟可见三角队列 (`cluster_vis/soft_tri_pass1/2`) | $4 \times 2{,}097{,}152 \times 8\text{ B}$ | 64 MiB | 64 MiB |
| 硬件体素砖未排序 + 两趟队列 (`brick_vis_*`) | $3 \times 524{,}288 \times 16\text{ B}$ | 24 MiB | 24 MiB |
| 软件体素砖未排序 + 两趟队列 (`brick_soft_*`) | $3 \times 3{,}932{,}160 \times 16\text{ B}$ | 180 MiB | 180 MiB |
| 传统可见列表 + 视锥/世界光源网格 (`visible_*`, `light_grid`, `world_light_grid`) | 传统 131K 索引 + 16×10×24 与 48×24×48 光簇 | ~30 MiB | ~30 MiB |
| **总计** | **20 个纯 `GpuOnly` 工作缓冲** | **~386 MiB** | **~386 MiB** |

### 3.3 惰性 VSM 资源与 NV CLAS 共享风动模板

- **惰性 `VsmShadowState`**：存放于 `FeatureStorage`，硬件光追主阴影激活时从不初始化，实测将 `Shadow` 类从 `99.55 MiB` 压低至 `0.34 MiB`（直接节省 `99.21 MiB`，叠加传统/阴影队列上限时最高省 ~118 MiB）。
- **资产级 `SharedWindAsset` + `SharedClusterTemplate`**：对风动植被按 `AssetId` 全局编译一次 `op = 3` 模板，所有活跃姿态共用只读模板与槽级 `SharedScratchPool`（按 $\max(2^{\lceil \log_2 \text{need}\rceil}, 1\text{ MiB})$ 增长），避免逐实例冗余模板拷贝。

---

## 4. 单调环形上传、时间线回收、滞回压力与代次审计

### 4.1 单调 64-bit `StagingRingBuffer` 与 `DeferredDeletionQueue`

1. **防环绕覆写 `StagingRingBuffer`（64 MiB，[`resources.rs`](../crates/engine-rhi-vulkan/src/resources.rs)）**：维护永不回绕的 64 位逻辑头尾指针 $h, t$ 与容量 $C = 64\text{ MiB}$。申请对齐 $a \ge 16$、长度 $L$ 的传输租约时：

$$
h' = \operatorname{align\_up}(h, a), \qquad p = h' \bmod C, \qquad
\Delta = \begin{cases} C - p, & p + L > C \\ 0, & \text{otherwise} \end{cases}, \qquad
s = h' + \Delta,\quad e = s + L
$$

当且仅当 $e - t \le C$ 时分配成功。每次提交将 `PageLease` 绑定到帧目标图形时间线 $t_f$，当 $T_G \ge t_f$ 时推进 $t$，根治传统模环边界踩踏活跃 DMA 字节的经典缺陷。
2. **时间线延迟回收（`DeferredDeletionQueue`）**：窗口缩放退役的 `FeatureStorage`（`get_or_init_extent`）、拓扑重排退役的旧 `TransientTargetPool` 以及卸载网格均调用 `push(retire_tl, Box<dyn Any + Send>)`。RHI 线程在槽位等待 $T_G \ge \text{slot\_tl}[s]$ 完成后，执行 `deletion_queue.collect(completed)` 与 `bindless.reclaim_completed(completed)`，**在互斥锁外**按声明顺序先销毁 `VkBuffer`/`VkImage`/`VkImageView` 再释放 `DeviceAllocation`。

### 4.2 `VK_EXT_memory_budget` 双表盘滞回压力状态机

[`MemoryMonitor::record_memory`](../crates/engine-render-core/src/gpu_scene/memory.rs) 每帧零阻塞读取原子账本，每 **30 帧**（或在帧号回退时立即）查询一次 `VK_EXT_memory_budget`。[`MemoryPressure::next`](../crates/engine-telemetry/src/memory.rs) 独立评估驱动本地堆占用率（缺失扩展时退化为 `local_bytes / heap_bytes`）与可选自定义阈值 `--gpu-budget-mib`（严禁将两表盘相加），以整数精确比例 `u128(used) * 100 >= u128(limit) * pct` 驱动带滞回的三态状态机：

```mermaid
stateDiagram-v2
    [*] --> Normal
    Normal --> High: "任意表盘 >= 90%"
    Normal --> Critical: "任意表盘 >= 97%"
    High --> Critical: "任意表盘 >= 97%"
    High --> Normal: "全部表盘 < 85%"
    Critical --> High: "全部表盘 < 92% 且存在 >= 85%"
    Critical --> Normal: "全部表盘 < 85%"
```

### 4.3 单调代次生命周期审计（`ResourceValidation`）

开启 `--validate-resources`（或 `--resource-report <json>`）时，[`crates/engine-rhi-vulkan/src/validation.rs`](../crates/engine-rhi-vulkan/src/validation.rs) 启用全链路零漏检安全审计：
1. **单调代次分配**：每个 `Allocation`/`Buffer`/`Image`/`View`/`Acceleration`/`Descriptor` 注册时获批全局递增代次 $g$，复用旧裸句柄必获新代次 $g' > g$，立即捕获陈旧引用。
2. **祖先林传递保护**：沿 $\text{Descriptor} \to \text{View} \to \text{Image} \to \text{Allocation}$ 与 $\text{Acceleration} \to \text{Buffer} \to \text{Allocation}$ 整条祖先链检查存活且未标记退休。
3. **两阶段原子时间线预留**：`inspect_commands` 遍历全帧 DMA 拷贝、压缩块字节边界（验证 $b_d \mid \text{start}_d$ 及 $\text{bytes} = B_{\text{blk}}\prod \lceil \text{len}_d/b_d \rceil$）、BDA 区间（`BTreeMap<u64, u64>` 前驱查找校验 $(p - a) + \text{size} \le \text{bytes}$）及外部附件；**全部合法后**才原子推进时间线并刷新保护水位 $\text{protection}(g) = t_f$，绝不在时间线上制造空洞。
4. **销毁与收尾定理**：释放时强制验证 $\text{protection}(g) \le t_{\text{done}}$；关闭时 `ResourceValidation::finish()` 断言 `faults == 0 && live.is_empty()`。

---

## 5. 验证与观测命令

```powershell
# 1. 验证物理分配记账、块对齐对账、瞬态堆单次记账与延迟销毁
cargo test --locked -p engine-rhi-vulkan memory:: -- --test-threads=1

# 2. 验证单调代次 UAF/复用/BDA/BC 块拷贝/别名堆 6 项审计测试
cargo test --locked -p engine-rhi-vulkan validation::tests

# 3. 验证 1D 双管线瞬态堆装箱算法与滞回压力状态机
cargo test --locked -p engine-render-core rdg::transient
cargo test --locked -p engine-telemetry memory::tests

# 4. 真机采集逐帧 14 类显存 CSV、压力告警模拟与具名物理块 JSON
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --gpu-memory-report target/mem.csv --validate-resources --resource-report target/resources.json
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 30 --gpu-budget-mib 1 --gpu-memory-report target/pressure_test.csv
```
