# 下一代 Rust + Vulkan 引擎重构架构方案（v2 · 技术选型锁定版）

> [!NOTE]
> 本文档基于已确认的技术选型，面向**独立新建工程目录**（通过相对路径/包复用现有 `assets/` 资产库），融合 **UE5**（三线程流水线、World Partition、UAF、Mover 2.0、RDG）与 **UE6**（组合式 Scene Graph + 分块 ECS、全多核并发模拟）理念，并深度细化了 **光源实体化**、**CPU 预分配大内存块与跨区块迁移**、以及对齐现有引擎的 **GPU 虚拟资源流送与 Visibility Buffer 渲染管线**。

---

## 0. 已锁定核心技术选型

| 维度 | 锁定方案 | 说明 |
| :--- | :--- | :--- |
| **工程组织** | **独立新建目录（独立 Cargo Workspace）** | 彻底脱离旧代码历史包袱，以数据目录挂载方式复用现有 `assets/` |
| **Vulkan 栈** | **`ash` + `gpu-allocator`（Vulkan 1.3 基线）** | 原生启用 `VK_KHR_dynamic_rendering`、`VK_KHR_synchronization2`、Bindless Descriptor Indexing、Timeline Semaphores |
| **RHI 多线程策略** | **Worker 线程直录 Vulkan Secondary Command Buffer + RHI 线程汇总提交** | 每个 `Worker × Frame-in-Flight` 持有独立 `VkCommandPool`，零锁并行录制；RHI 线程负责组装 Primary Command Buffer、插入 RDG Barriers 与 `vkQueueSubmit2` / `Present` |
| **物理引擎** | **`rapier3d`**（封装于 `PhysicsBackend` Trait 之下） | 纯 Rust、零 FFI 隐患、跨平台确定性，天然适配 Mover 回滚与双缓冲同步 |
| **光源模型** | **光源即实体（Light as Entity）** | 统一遵循 Entity 三段式模型（属性 + 标签 + 资产引用），支持流式加载、跨区块移动与空间裁剪 |
| **GPU 渲染基线** | **对齐现有引擎的 Visibility Buffer 管线** | 64-bit Visibility Buffer (`RG32UI`) + Reverse-Z + Material Binning + Cluster LOD / `4×4×4` 稀疏体素 + VSM + ReSTIR DI/GI + NRD + 卡通描边 + TAA |

---

## 1. 顶层线程拓扑与三帧流水线

```mermaid
flowchart LR
    subgraph AuxThreads["异步辅助线程"]
        IO["IO & Streaming 线程\n(磁盘异步读 / LZ4 解压 / 64KiB 页包)"]
        INPUT["Input & OS 线程\n(高轮询率时间戳 RingBuffer)"]
        PHYS["Physics 线程 / Workers\n(Rapier3D 固定步长 SOA 求解)"]
    end

    subgraph Workers["共享 Work-Stealing Task Worker 池"]
        TW["Task Graph DAG 调度器\n(crossbeam-deque)"]
    end

    subgraph Pipeline["主体三线程流水线 (3-Frame Pipelining)"]
        GT["Game Thread (Frame N+2)\nWorld / Chunk 迁移 / Mover / UAF 调度"]
        RT["Render Thread (Frame N+1)\n裁剪 / RDG 编译 / 派发 Secondary CmdBuf 录制"]
        RHI["RHI Thread (Frame N)\nPrimary CmdBuf 汇总 / Barriers / QueueSubmit2 / Present"]
    end

    subgraph GPUQueues["Vulkan 1.3 多队列 GPU"]
        Q_XFER["Dedicated Transfer Queue (DMA)\n64KiB 几何/纹理页异步上传"]
        Q_COMP["Async Compute Queue\n蒙皮 / Cluster 剔除 / VSM / ReSTIR"]
        Q_GFX["Graphics Queue\nVisibility / Material Binning / 合成 / Present"]
    end

    INPUT -->|"SPSC RingBuffer"| GT
    IO <-->|"CPU Chunk 流式请求 / 资产就绪"| GT
    IO -->|"写入 Staging RingBuffer"| RHI
    GT <-->|"双缓冲物理快照\n(本帧写入 / 下帧驱动位移与动画)"| PHYS

    GT <-->|"派发 Mover / UAF / Extraction"| TW
    RT <-->|"派发 Culling / 直录 Secondary CmdBuf"| TW

    GT -->|"不可变 RenderSnapshot (Frame Arena)"| RT
    RT -->|"Secondary CmdBuf 列表 + RDG Barrier 计划"| RHI
    RHI --> Q_XFER
    RHI --> Q_COMP
    RHI --> Q_GFX
    Q_GFX -.->|"GPU Feedback Buffer\n(缺页/LOD 请求异步回读)"| IO
```

---

## 2. World、实体统一模型与「光源即实体」

### 2.1 实体三段式结构 + UE6 Scene Graph
所有世界对象（静态建筑、蒙皮角色、动态刚体、**光源**、特效发射器）均为统一的轻量 `EntityId(u32 index, u32 generation)`，通过 **Scene Graph（父子变换树 + Prefab 组合）** 组织层级，由三部分构成：

1. **属性（Attributes / SoA Components）**：
   - 通用：`Transform`（Chunk 局部坐标 `Vec3` + `Quat` + `Scale`）、`WorldBounds`、`Velocity`。
   - 领域可选属性：`MoverState`、`UafInstanceRef`、`PhysicsBodyHandle`、**`LightParams`**（7 类物理光源参数：Directional / Point-Sphere / Spot / RectArea / DiskArea / TubeArea / Hemisphere）。
2. **标签（Tags / Bitflags）**：
   - 高频 128-bit 位掩码 `EntityTags`（O(1) 过滤）：
     - 空间与流式：`MOVABLE`、`SPATIALLY_LOADED`、`HLOD_PROXY`、`PERSISTENT`
     - 物理：`PHYSICS_CAPABLE`、`PHYSICS_ACTIVE`、`KINEMATIC`、`RAGDOLL`
     - 动画与移动：`HAS_SKELETON`、`UAF_ACTIVE`、`MOVER_ENABLED`
     - 渲染与光照：`VISIBLE`、`CAST_SHADOW`、`OUTLINE`、`CLUSTER_LOD`、`VOXEL_FOLIAGE`、**`LIGHT`**、**`LIGHT_INFINITE`**（平行光/半球天光，常驻层不随 Chunk 卸载）
3. **资产引用（Asset Refs — 仅存位置，不存本体）**：
   - 实体只持有强类型轻量句柄 `AssetHandle<T>`（64-bit `AssetId` + `AssetTypeId`），通过可扩展 `AssetRegistry` 解析为真实数据。
   - **光源资产引用**：光源实体同样可挂载 `AssetHandle<IesProfileAsset>`（光度分布）、`AssetHandle<TextureAsset>`（Light Cookie / 投影贴图）或 `AssetHandle<SkyLutAsset>`，无需特殊逻辑分支。

### 2.2 光源实体的生命周期与渲染流转
- **有限范围光源**（Point / Sphere / Spot / Rect / Disk / Tube）：按其 `WorldBounds`（受 `range` 约束）归属具体 Spatial Chunk，随区块流式加载/卸载；若带 `MOVABLE` 标签（例如角色手持火把、车载探照灯、可移动吊灯），可挂载于 Scene Graph 子节点并随父实体自动**跨区块迁移**。
- **无限范围光源**（Directional 太阳/月光、Hemisphere 天光）：带 `PERSISTENT | LIGHT_INFINITE` 标签，常驻 Persistent Layer，在浮动原点 / Camera-Relative 转换时保持方向不变。
- **Extraction 对齐现有光照栈**：GT 帧末抽取带 `LIGHT | VISIBLE` 标签的实体，直接打包为单缓存行对齐的 **64 字节 `GpuLight`（`4 × float4`）**，区分平行光与局域光喂给 GPU 3D Local Light Grid（`32×16×32`）与 ReSTIR DI / GI-1.2。

---

## 3. CPU 流式加载、预分配大内存块与跨区块实体迁移

### 3.1 核心问题：为什么区块必须用「预分配大内存块」？
在开放世界流式加载中，若每个 Chunk 使用标准堆 `Vec` / `Box` 动态分配实体数据，频繁的区块加载与卸载会导致：
1. 严重的堆内存碎片与 OS `malloc/free` 抖动（造成帧时间毛刺）；
2. 实体跨区块迁移时反复触发重新分配与指针失效。

### 3.2 两级预分配内存架构（Pre-allocated Slab + Paged SoA Chunk Pool）

引擎启动时，向操作系统一次性申请一块大连续虚拟/物理保留区 **`WorldMemoryArena`**（例如 256 MiB ~ 1 GiB，按 64 KiB 对齐），将其切分为固定大小的 **64 KiB Memory Blocks（页块）**，由全局无锁 **`BlockPool`（Free-List）** 统一管理。

```mermaid
flowchart TB
    subgraph Arena["WorldMemoryArena (启动时一次性预分配，如 512 MiB)"]
        direction LR
        B0["64 KiB Block #0\n(In-Use: Chunk(0,0) StaticMesh)"]
        B1["64 KiB Block #1\n(In-Use: Chunk(0,0) Movable)"]
        B2["64 KiB Block #2\n(In-Use: Chunk(1,0) Lights)"]
        B3["64 KiB Block #3\n(Free-List)"]
        B4["64 KiB Block #4\n(Free-List)"]
        BN["... Block #N"]
    end

    subgraph ChunkStruct["逻辑 Spatial Chunk (如 64m × 64m)"]
        CH["ChunkHeader\ncoord: IVec3 | state: ResidencyState\nArchetypeTable[]"]
        A1["Archetype Bucket: Movable+Skinned\n指向 Block #1 (SoA 数组)"]
        A2["Archetype Bucket: Static+CLOD\n指向 Block #0 (SoA 数组)"]
    end

    subgraph Indirection["全局 EntityLocationTable (按 EntityId.index O(1) 索引)"]
        EL["EntityId(idx, gen) -> { chunk_slot, archetype_id, block_id, row_idx }"]
    end

    CH --> A1
    CH --> A2
    A1 -.-> B1
    A2 -.-> B0
    EL -.->|"外部永远只存 EntityId\n绝不持有区块内存裸指针"| B1
```

#### 为什么选择「预分配大池 → 64 KiB 定长 SoA 页块」而非「每区块固定死一块 4 MiB」？
- **零浪费与弹性容量**：空旷平原 Chunk 可能只需要 1 个 64 KiB Block，而密集主城 Chunk 可按需从同一个预分配池 O(1) 弹出 8 个 64 KiB Block，彻底避免"小区块浪费几 MB、大区块溢出崩溃"的尴尬。
- **完美契合 CPU Cache 与 SIMD**：每个 64 KiB Block 内部采用 **SoA（Structure of Arrays）** 布局：
  ```text
  [ BlockHeader (64B) | EntityId[N] | EntityTags[N] | Transform[N] | WorldBounds[N] | AssetSlots[N] | ... ]
  ```
  系统遍历（如视锥裁剪、Mover 更新、Extraction）线性扫描连续内存，硬件预取器命中率最大化。
- **O(1) 零碎片卸载**：当一个 Spatial Chunk 离开流式半径被卸载时，无需逐个实体调用析构/释放，直接将其名下所有 `BlockId` 批量压回全局 `BlockPool` Free-List 并重置 `count = 0`，**全程零 OS 堆分配**。

### 3.3 CPU 侧四态流式状态机（Streaming Rings）
由 `WorldStreamingCoordinator` 根据 Streaming Source（玩家/相机）位置驱动，配合 **IO 线程** 异步执行：
1. **`Unloaded`**：仅在世界空间索引中保留 32B 元数据（Chunk 坐标、文件偏移、包围盒）。
2. **`ProxyOnly`（远景环，如 256m~1024m）**：从预分配池借用极少量 Block，仅实例化该 Chunk 的 **HLOD Proxy / Citadel `CLOD\x02` 根簇代理**，不开启物理与动画。
3. **`LoadedDormant`（预加载环，如 128m~256m）**：IO 线程异步读取 Chunk 二进制实体清单、LZ4 解压并**直接反序列化写入后台借用的 64 KiB Memory Blocks**（Staging Blocks）；就绪后在 GT 帧首通过指针交换（Pointer Swap）原子挂载到 World，实体处于休眠态（避免卡顿）。
4. **`ActiveSim`（近景环，如 0~128m）**：打开实体 `PHYSICS_ACTIVE` 与 `UAF_ACTIVE` 标签，向 `Rapier3D` 批量注册近景物理体、激活 UAF 动画模块与完整材质渲染。

### 3.4 实体跨区块移动协议（Cross-Chunk Entity Migration）
当带 `MOVABLE` 标签的实体（角色、载具、移动光源、动态刚体）经 Mover 或物理回写更新坐标后，如何安全、零碎片地从一个 Chunk 的内存块移动到另一个 Chunk 的内存块？

```mermaid
sequenceDiagram
    participant Sys as Mover / Physics 回写 (并行 Worker)
    participant Q as Per-Thread DeferredMigrationQueue
    participant Sync as ChunkMigrationSyncPass (GT 安全点)
    participant Src as 源 Chunk 64KiB Block
    participant Dst as 目标 Chunk 64KiB Block
    participant Map as EntityLocationTable

    Sys->>Sys: 更新局部坐标，发现越出 [0, ChunkSize) 边界
    Sys->>Q: 写入 MigrationReq { entity_id, old_chunk, new_chunk, new_local_pos }
    Note over Sync: 所有并行移动任务完成后，统一批量处理迁移
    Sync->>Dst: 在目标 Chunk 对应 Archetype 尾部申请 Row (若满则 O(1) 从 BlockPool 借新块)
    Sync->>Dst: 按 SoA 列 memcpy 实体属性 / Tags / AssetHandles，并写入新局部坐标
    Sync->>Map: 原子更新 EntityLocationTable[entity_id] -> (Dst, new_row)
    Sync->>Src: 将源 Block 最后一个实体 Swap-Remove 填补空位 (保持零空洞)
    Sync->>Map: 更新被搬运的末尾实体的 EntityLocationTable 索引
    Note over Sync: 物理句柄 / UAF 实例 / Scene Graph 仅引用 EntityId，全程零失效！
```

- **边界滞后防抖（Hysteresis Margin）**：仅当实体越过 Chunk 边界超过 `0.5m` 缓冲带时才触发迁移，防止角色在边界线上来回微动引发高频反复搬迁。
- **目标 Chunk 未就绪兜底**：若高速实体闯入尚未 `ActiveSim` 的目标 Chunk，立即将其提升为最高 IO 优先级并同步挂载临时空 Chunk 接收该实体，确保不会出现实体丢失。

---

## 4. GPU 虚拟资源流式加载与渲染管线（对齐现有引擎）

新引擎的 GPU 侧完全继承并升级当前仓库已验证的高性能架构：**统一 64-bit Visibility Buffer + 64 KiB 虚拟几何/纹理页流送 + 祖先闭合 DAG + ReSTIR/VSM/NRD**，并在 `ash` + `gpu-allocator` + Vulkan 1.3 上原生化。

### 4.1 GPU 侧 64 KiB 虚拟资源页流送闭环（Cluster LOD + Virtual Texture）

```mermaid
flowchart LR
    subgraph GPU["GPU 渲染与反馈 (Frame N)"]
        CULL["Cluster DAG 裁剪 & 纹理 UV 足迹采样\n(只使用祖先已闭合的驻留页)"]
        FB["GPU Feedback Buffer\n(Storage Buffer 原子记录缺失 UnitId / Mip)"]
    end

    subgraph Readback["异步回读与公平仲裁 (RT / IO)"]
        RB["Host-Visible Readback Ring\n(延迟 2 帧无停顿回读)"]
        ARB["预算仲裁器 (Work-Conserving)\n几何页池 vs 虚拟纹理页池公平配额\n祖先优先级提升 & 失败退避"]
    end

    subgraph Upload["异步 IO 与 DMA 上传"]
        DISK["IO 线程读取 .pages/.index\n(64 KiB 对齐块)"]
        STAGE["Staging Ring Buffer\n(Persistent Mapped Host-Visible, 如 16~32 MiB)"]
        DMA["Dedicated Transfer Queue\nvkCmdCopyBuffer2 批量拷贝至 Device-Local 页池"]
    end

    subgraph Lease["Page Lease 页租约管理"]
        POOL["GPU Device-Local 物理页池\n(Cluster Page Pool + Virtual Texture Pool)"]
        TL["Timeline Semaphore 追踪帧退役\n仅当占用该页的 GPU 帧全部完成后才允许驱逐复用"]
    end

    CULL --> FB
    FB -->|"每帧末尾 Copy"| RB
    RB --> ARB
    ARB -->|"下发读盘任务"| DISK
    DISK -->|"直接读入环形槽"| STAGE
    STAGE --> DMA
    DMA -->|"Timeline Semaphore Signal"| POOL
    POOL -->|"更新 Residency Bitmask & 页表"| CULL
    TL -.->|"保护在飞帧不发生页覆写"| POOL
```

#### 核心机制详解（继承并增强现有设计）：
1. **常驻根层 + 祖先闭合 DAG（Zero-Hole Cold Start）**：
   - Citadel `.clod` v2 的最粗级根簇与纹理尾级 Mip **永久常驻显存**；细化组打包为可流送单元（跨越 1~N 个 64 KiB 页）。
   - GPU 侧维护按资产去重的 **Group Residency Bitmask**，向祖先闭合：细页尚未到达或池满被驱逐时，自动无缝回退渲染已就绪的粗级父组，画面绝不出现空洞或闪烁。
2. **Staging Ring Buffer + Dedicated Transfer Queue（零卡顿拷贝）**：
   - 使用 `gpu-allocator` 分配一块持久化映射的 `Host-Visible | Host-Coherent` 环形缓冲（如 32 MiB）。
   - IO 线程从磁盘 `.pages` 读取 64 KiB 块后直接写入 Ring Buffer 槽位，RHI 线程将其合并为单批次 `vkCmdCopyBuffer2` 提交到 **Vulkan Dedicated Transfer Queue（独立 DMA 引擎）**。
   - 通过 **Timeline Semaphore** 与 Graphics/Compute Queue 异步同步，上传过程完全不阻塞主渲染管线。
3. **帧级页租约（Page Lease）**：
   - 每个正在 GPU 执行的帧（Frames-in-Flight = 2~3）对其引用的物理页持有逻辑租约；只有当对应帧的 Timeline Semaphore 信号到达（退役）后，LRU 驱逐器才允许回收并覆写该物理页，从根源杜绝竞态花屏。

### 4.2 渲染快照（RenderSnapshot）→ RDG → Worker 直录 Secondary Command Buffer

保留现有引擎已打磨成熟的渲染阶段，并在新引擎中通过 **RDG** 与 **多线程 Secondary Command Buffer** 重构调度：

| RDG 阶段 | 队列 | 多线程策略 | 职责与对齐现有特性 |
| :--- | :--- | :--- | :--- |
| **1. Transfer & Skinning** | Transfer / Async Compute | RHI 批量 DMA + Compute Dispatch | 64 KiB 页包拷贝；接收 UAF 骨骼矩阵执行 GPU 池化蒙皮（`SKINNED` 标签） |
| **2. GPU Culling & HZB** | Async Compute | Compute Dispatch | 两阶段遮挡剔除、Cluster LOD DAG 切面选择、生成 DrawIndirect 参数与缺页 Feedback |
| **3. Visibility Geometry Pass** | Graphics | **Worker 池直录 Secondary CmdBuf** | 普通网格、蒙皮网格、Cluster LOD 三角簇、区域代理簇与 `4×4×4` 稀疏体素砖统一写入 `RG32UI` Visibility Buffer + `D32_SFLOAT` Reverse-Z；带 `OUTLINE` 标签的几何描边（`hull`/`quad`）同步写入哨兵标识 |
| **4. VSM & RayScene Update** | Async Compute / Graphics | 并行 Compute / Secondary CmdBuf | 角色 VSM + 区域 VSM 产出 `ShadowMaskSlot`；动态蒙皮/植物更新加速结构（BLAS/TLAS） |
| **5. Material Binning & Shading** | Graphics / Compute | Compute 分箱 + 按材质并行着色 | 屏幕像素按材质分箱，经统一表面重建读取 Bindless 贴图与虚拟纹理，生成 Thin-GBuffer 与 Motion Vector |
| **6. Lighting (ReSTIR DI + GI-1.2 + IBL)** | Async Compute | Compute Dispatch | 消费 64B `GpuLight`（来自光源实体）：3D Local Light Grid + 平行光拆分 + ReSTIR DI + GI-1.2 探针 + Cubemap IBL |
| **7. Denoise & Transparency** | Async Compute / Graphics | Compute + 16×16 Tile 透明合成 | NRD SIGMA（太阳阴影）+ NRD ReLAX（局域光与间接漫反射）；半透明分块深度排序合成 |
| **8. Outline Image + TAA/DLSS + UI** | Graphics | Primary / Secondary CmdBuf | 屏幕空间描边（`image` 模式）、Reinhard 空间 TAA（消费光照突变响应掩码）与最终 Present |

#### Worker 线程直录 Vulkan Secondary Command Buffer 关键规范（`ash` + Vulkan 1.3）：
- **线程局部池**：每个 Worker 维护 `pools: [vk::CommandPool; MAX_FRAMES_IN_FLIGHT]`，帧开始时仅在对应帧 Fence/Timeline 完成后 `reset_command_pool`（零锁）。
- **Dynamic Rendering Inheritance**：利用 Vulkan 1.3 `vk::CommandBufferInheritanceRenderingInfo`，Worker 录制 Secondary Command Buffer 时无需绑定传统 `VkRenderPass`/`VkFramebuffer`，仅传入颜色/深度附件格式与采样数，彻底解放 RDG 的动态 Pass 组合能力。
- **RHI 线程汇总**：RHI 线程按 RDG 拓扑顺序开启 Primary Command Buffer，插入 RDG 自动推导的 `vkCmdPipelineBarrier2`，执行 `vkCmdBeginRendering`（带 `VK_RENDERING_CONTENTS_SECONDARY_COMMAND_BUFFERS_BIT`），调用 `vkCmdExecuteCommands` 汇总 Worker 产出的所有 Secondary Command Buffers，最后 `vkQueueSubmit2` 提交并 `vkQueuePresentKHR`。

---

## 5. 动画（UAF + Motion Matching + Motion Warping + 生成模型）、Mover 2.0 与物理（Rapier3D）协同闭环

### 5.1 UAF 动画系统核心架构（Motion Matching & Motion Warping 原生集成）

基于 UE **UAF（Unreal Animation Framework）** 的 `Module + DataInterface + TraitStack + PoseGraph` 模式，将 **Motion Matching** 与 **Motion Warping** 作为一等公民 Trait 纳入并行求值管线：

```mermaid
flowchart LR
    subgraph GenPipeline["专用模型动作资产管线 (Offline + Async Sidecar)"]
        MODEL["专用动作生成模型\n(Kimodo-SOMA / Diffusion / Flow-Matching)"]
        COOK["语义重定向 + 脚部锁定清理\n+ 接触/扭曲窗口标注 + PCA/BVH 烘焙"]
        BANK["标准 Motion Bank 资产\n(poses.bin / search.json / bank.json / traversal)"]
        MODEL --> COOK --> BANK
    end

    subgraph Runtime["运行时并行求值 (Task Workers)"]
        DI["UAF Data Interfaces\n• ITrajectoryData (Mover 未来轨迹)\n• IWarpTargets (墙沿/抓握/锁定目标)\n• IPhysicsFeedback (着地/冲量/Ragdoll)"]
        MM["MotionMatchingTrait\nPCA/BVH 检索 + 滞后成本偏置\n+ Inertialization 惯性混合"]
        MW["MotionWarpingTrait\nSkewWarp / ScaleWarp\n在 Notify 窗口内重映射 RootMotionDelta"]
        IK["Post-Process Traits\nFoot IK / Hand IK / UpperBodyMask\n/ PhysicsRagdollBlend"]
    end

    MOVER["Mover 2.0\nLayeredMove(RootMotionWarpMove)\n+ Rapier3D Sweep & Slide 裁决"]

    BANK -.->|"AssetHandle 异步流式加载"| MM
    DI --> MM
    DI --> MW
    MM -->|"选定片段 + 原始 RootMotion"| MW
    MW -->|"扭曲后 RootMotionDelta"| MOVER
    MW --> IK
    IK -->|"CompactPose + 骨骼矩阵"| SNAP["RenderSnapshot (Compute Skinning)"]
```

#### ① Motion Matching（动作匹配 Trait）
- **特征查询（Pose Search Schema）**：从 `ITrajectoryData` 获取 Mover 预测的未来轨迹点（如 `+0.2s / +0.4s / +0.6s` 位置与朝向），结合当前骨骼的运动学特征（双脚相对位置与速度、骨盆速度）。
- **加速检索与防抖动**：复用现有 `assets/motion/bank.json` + `poses.bin` + `search.json` 的 **PCA 降维 + 层次包围盒（BVH / KD-Tree）** 索引；对当前正在播放的片段施加 **Continuing Pose Cost Bias（持续播放偏置）**，防止在相似候选帧之间高频跳变。
- **零双倍求值过渡**：切换目标姿态时通过 **`InertializationTrait`（惯性弹簧阻尼混合）** 平滑衰减骨骼位置/速度差值，无需同时解码两段完整动画，极大节省 CPU 算力。
- **Chooser Table 路由**：结合实体标签与 Mover 状态（如 `Walking`、`Crouching`、`Traversal`）动态切换对应的 Motion Database 子集。

#### ② Motion Warping（动作扭曲 Trait + Mover 2.0 协同）
参考 Unreal Engine **Motion Warping** 插件的 `RootMotionModifier`（特别是 **`SkewWarp`**）设计，彻底打通 UAF 与 Mover 2.0：
- **Warp Target 注册**：Gameplay 或环境扫描器（如攀爬/翻越/近战锁定）通过 `IWarpTargets` Data Interface 写入命名空间目标点（如 `LedgeGrabTarget`、`VaultApex`、`LandingPoint`，含世界位置与朝向）。
- **Warp Window（扭曲窗口）**：直接复用并扩展 `character-profile.json` 中的接触/翻越时间窗口，标记允许调整根运动的 `[t_start, t_end]` 区间。
- **非线性扭曲求解（`SkewWarp` / `SimpleWarp`）**：
  - 在窗口内实时计算剩余动画原始 Root Motion 与 `WarpTarget` 的平移/旋转残差，按非线性权重扭曲当前帧的 `RootMotionDelta`，保留动作原本的发力节奏与弧线（不生硬拉伸）。
- **交由 Mover 2.0 裁决**：
  - `MotionWarpingTrait` 不直接强改实体坐标，而是将扭曲后的 `RootMotionDelta` 打包为 Mover 2.0 的 **`LayeredMove`（`RootMotionWarpMove`）**。
  - Mover 结合 `Rapier3D` 空间查询执行 Sweep & Slide（翻越阶段可按窗口标志临时忽略障碍物碰撞通道），确保最终位移在物理与网络预测上完全一致；同时由 `FootIKTrait` / `HandIKTrait` 修正末端穿模。

#### ③ 专用模型驱动的离线动作资产烘焙管线（Offline Generative Motion Pipeline）
新引擎原生将**专用动作生成模型**纳入离线资产生产体系（直接承接现有仓库的 `tools/generate_kimodo.py` / NVIDIA Kimodo-SOMA-RP-v1.2 路线，并保持模型无关的开放架构）：
1. **统一标准中间表示（Canonical Motion IR）**：
   - 定义与具体角色无关的语义骨架（SOMA 语义骨骼 + 根轨迹曲线 + 脚部/手部接触置信度通道），任何专用模型（Kimodo、Diffusion/MDM、Flow-Matching 等）只需输出该 IR。
2. **自动化离线烘焙流水线（Offline Synthesis → Motion Bank）**：
   - **语义重定向（Retargeting）**：依据 `character-profile.json` 将生成动作自动映射到目标角色骨架（如银狼）。
   - **物理与接触清理（Cleanup）**：自动检测脚部接触帧消除滑步（Foot Skate Removal），提取翻越/跳跃的接触与 Motion Warping 窗口。
   - **索引烘焙**：自动计算 30Hz/60Hz 轨迹与姿态特征、执行 PCA 降维并构建检索树，直接产出标准 `bank.json` + `poses.bin` + `search.json` 供 `engine-assets` 零改造加载。

### 5.2 每帧三方协同执行顺序（Frame N → Frame N+1）

1. **Frame N 帧首（物理结果回写）**：GT 读取上一帧异步步进完成的 `Rapier3D` 双缓冲输出（新位姿、速度、接触法线、冲量），更新 Dynamic 实体 Transform，触发 `ChunkMigration`，并将接触/冲量注入 **UAF Data Interface**（驱动 Foot IK、受击/Ragdoll 混合）与音频系统（触发 `impact.wav`）。
2. **Frame N 并行模拟（Task Workers）**：
   - **Mover 2.0**：消费 `InputCmd` + 上帧 UAF 扭曲后的 `RootMotionDelta` + 当前 `SyncState` → 评估互斥 `MovementMode`（Walk/Fall/Vault）与可叠加 `LayeredMoves`（Dash/Knockback/`RootMotionWarpMove`）→ 对 `Rapier3D` 只读查询视图执行 Sweep & Slide 裁决 → 输出新 `SyncState` 与未来预测轨迹。
   - **UAF 动画图**：对近景 `HAS_SKELETON | UAF_ACTIVE` 实体并行求值（`MotionMatchingTrait` → `MotionWarpingTrait` → `InertializationTrait` → `IK/Ragdoll`）→ 产出 `CompactPose` 与下一帧 `RootMotionDelta`。
   - **Chunk 迁移同步点**：批量执行 `DeferredMigrationQueue`，完成所有越界实体的预分配块间搬移。
3. **Frame N 帧尾（双路分发）**：
   - 一路将本帧 Kinematic 目标与外力写入 `PhysicsInputBuffer`，唤醒 **Physics 线程** 异步步进下一物理步；
   - 一路并行抽取不可变 **`RenderSnapshot`**（含相机相对坐标、光源实体 `GpuLight`、骨骼矩阵、Tag 特性掩码、材质句柄），投递给 **Render Thread**。

---

## 6. 独立工程目录结构与分阶段实施计划

### 6.1 独立新建目录 Workspace 规划
建议在仓库同级新建独立目录（例如 `d:\resource\code\rust\next_engine\`），通过配置指向 `../render_lab/assets` 零拷贝复用全部资产：

```text
next_engine/
├── Cargo.toml                  # Workspace 根配置 (ash, gpu-allocator, rapier3d, glam, crossbeam-deque, lz4_flex, ...)
├── crates/
│   ├── engine-core/            # EntityId、Frame Arena、64KiB Pre-allocated BlockPool、Profiling
│   ├── engine-jobs/            # Task Graph DAG、Work-Stealing Workers、GT/RT/RHI/IO/Input/Physics 线程编排
│   ├── engine-assets/          # AssetHandle<T>、可扩展 AssetRegistry、64KiB .pages/.index 异步 IO 服务、现有资产适配器
│   ├── engine-world/           # World、多层 Spatial Chunk、预分配 SoA 块管理、Scene Graph、Prefab、Entity(含光源)、跨区块迁移
│   ├── engine-mover/           # Mover 2.0：InputCmd、SyncState、MovementMode、LayeredMoves、Sweep 裁决
│   ├── engine-uaf/             # UAF：DataInterface、TraitStack、PoseGraph、MotionMatching(PCA/BVH)、MotionWarping(SkewWarp)、Inertialization
│   ├── engine-motion-gen/      # 专用动作生成模型离线烘焙桥接(Canonical Motion IR / 语义重定向 / 脚滑清理 / PCA·BVH 烘焙)
│   ├── engine-physics/         # PhysicsBackend Trait + Rapier3D 实现、SOA 代理同步、双缓冲异步步进
│   ├── engine-rhi/             # RHI 抽象、Bindless 管理器、Per-Thread Secondary CmdBuf 录制上下文
│   ├── engine-rhi-vulkan/      # ash + gpu-allocator (Vulkan 1.3 Dynamic Rendering / Sync2 / Dedicated Transfer / Timeline)
│   ├── engine-render-core/     # 渲染内核：RenderSnapshot、RDG 编译器、RenderBlackboard(具名信号槽)、GPU 虚拟页流送、管线编排
│   ├── render-geometry/        # 几何模块：普通网格、GPU 蒙皮、Cluster LOD、4×4×4 稀疏体素、几何描边(hull/quad/edges)
│   ├── render-material/        # 材质模块：材质实例、Bindless 虚拟纹理(TexturePages)、Material Binning 表面着色
│   ├── render-shadow/          # 阴影模块：ShadowAlgorithm Trait（角色 VSM / 区域 VSM / CSM / 光追阴影 + ShadowMask 合成）
│   ├── render-lighting/        # 光照模块：LightingAlgorithm Trait（解析直接光 / ReSTIR DI / GI-1.2 / Cubemap IBL）
│   ├── render-denoise/         # 降噪模块：DenoiserBackend Trait（NRD SIGMA / NRD ReLAX / SVGF 2.0 / 空域 / 直通热切）
│   ├── render-effects/         # 特效模块：屏幕描边(image)、16×16 Tile 透明合成、水体/大气/体积雾
│   ├── render-post/            # 后处理模块：TAA / DLSS·FSR 上采样、Bloom、ToneMapping、Color Grading、Debug 视图
│   ├── engine-platform/        # Win32/winit 窗口、独立 Input RingBuffer 线程、rodio 音频
│   └── engine-runtime/         # 三线程主循环启动、帧预算控制、控制台与热重载
└── apps/
    └── citadel-sandbox/        # 挂载 ../render_lab/assets 的验证入口（Citadel CLOD 流式世界 + 银狼 UAF/Mover/描边 + 动态光源实体）
```

### 6.2 分阶段里程碑（Milestones）
- **M1 · 基础设施与三线程 RHI 骨架**：`engine-core`（预分配 64 KiB `BlockPool`）+ `engine-jobs` + `engine-rhi-vulkan`（`ash` + `gpu-allocator` + Vulkan 1.3 Dynamic Rendering + Worker 直录 Secondary CmdBuf + RHI 线程汇总提交）。
- **M2 · 分块 World、光源实体与 CPU 流式迁移**：实现两级预分配 Chunk 内存池、Scene Graph、Entity（含 7 类光源实体）、IO 异步流式加载四态切换、以及带滞后防抖的跨区块实体迁移与压测。
- **M3 · GPU 虚拟页流送与 Visibility Buffer 管线**：实现 `Dedicated Transfer Queue` + `Staging Ring Buffer` + `GPU Feedback` + `Page Lease`，在 RDG 中跑通 Citadel `CLOD\x02`、稀疏体素、Bindless 材质、描边与基础光照。
- **M4 · Rapier3D 物理与 Mover 2.0 闭环**：接入双缓冲异步物理模拟，完成角色在流式多 Chunk 地形上的移动裁决、跨区块无缝迁移与碰撞音效回写。
- **M5 · UAF 动画（MM + MW + 生成管线）与完整现代光照栈**：接入 `assets/motion/` 与专用模型烘焙管线，完成 UAF 并行求值、Motion Matching、SkewWarp Motion Warping 与 Mover 2.0 闭环，补齐 VSM + ReSTIR DI/GI-1.2 + NRD + TAA。
