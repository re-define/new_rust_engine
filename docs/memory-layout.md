# 内存分布，从 64 KiB 空间块到 GPU 帧槽

[架构评审](ecs-review.md) · [流送](streaming.md) · [类型尺寸原始表](measurements/type-sizes.csv) · [进程采样](measurements/memory-samples.csv) · [场景计数和耗时](measurements/frame-costs.csv)

本文区分四个量。**类型大小**是一个值内联占几字节。**容量**是池最多容纳多少条目。**使用量**是现在有多少有效条目。**系统采样**是操作系统在某个时刻报告的进程或 GPU 计数。四者回答不同问题。1 KiB = 1024 B，1 MiB = 1,048,576 B。

## 先看运行时测量

下表保留引擎 `98c6028` 的进程历史采样，条件为 Windows x86_64 MSVC、Rust 1.92.0、Release、RTX 5070，1280×720，10 帧预热和 1,200 帧巡游。各列取独立峰值。当前配置见[港区实测](afterlight.md)，分区重构对照见[历史记录](partition-validation.md)，下方 Rust 类型尺寸已经重新编译测量。

| 场景 | 样本数 | 工作集 MiB | 私有字节 MiB | GPU 专用 MiB | GPU 共享 MiB | 空间块使用峰值 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Highpass，36 人，VSM | 48 | 461.30 | 2296.18 | 1748.85 | 109.86 | 151 / 2048，9.44 MiB |
| Greenreach，384 人，自动 | 37 | 440.82 | 2969.41 | 2456.86 | 107.86 | 437 / 2048，27.31 MiB |

采样间隔为每轮等待 150 ms 再加查询耗时。工作集取 `WorkingSet64`，私有字节取 `PrivateMemorySize64`。GPU 用 `Win32_PerfFormattedData_GPUPerformanceCounters_GPUProcessMemory` 中匹配 PID 的 `DedicatedUsage` 和 `SharedUsage`，按实例相加。CSV 空值表示当次没有匹配值。计数器有刷新延迟，短峰值可能漏掉。不要把四列相加，也不要把两场景的差额全归因于 NPC。资产、可见范围、光追结构、驱动和内存分配器都可能改变结果。

**可以确认的结论**是两个样例在本次路径中都没有用尽空间块池。只靠扩大 World Arena 无法解决显存占用。最大的一些固定分配来自 GPU 队列和几何池。具体到哪个 Vulkan 分配耗用多少常驻显存，还需要分配器或驱动层逐项统计。

## 空间块中的字节位置

[WorldMemoryArena](../crates/engine-core/src/arena.rs)一次申请连续区域，64 字节对齐，按 64 KiB 切块，空闲块 ID 存在自由列表。样例 2048 块对应 128 MiB 的区域大小。释放一个块会交还给该 Arena 复用，不能据此推断进程工作集立刻降低。

[block_soa.rs](../crates/engine-world/src/block_soa.rs)定义了如下布局。每块最多 736 行，偏移是相对块首地址的字节数。右端不包含在区间内。

| 区间 | 数据 | 计算 |
| --- | --- | --- |
| [0, 64) | `BlockHeader` | 块号、空间槽、类型、行数、容量、版本等 |
| [64, 5952) | `EntityId` | 736 × 8 |
| [5952, 17728) | `EntityTags` | 736 × 16 |
| [17728, 53056) | `Transform` | 736 × 48 |
| [53056, 64832) | 局部包围球 | 736 × 16 |
| [64832, 65536) | 尾部未用 | 704 |

从 0 开始编号，读取行号 10 的变换时从 `17728 + 10 × 48 = 18208` 开始。只扫标签时连续访问 16 B 的值。四列负载合计 88 B/行。行读写临时值 `EntityRowData` 实测 96 B，含类型对齐。拿 96 乘行数将高估块内负载。每个块可能只装少量实体，块数乘 64 KiB 得到已借出的块容量。

[位置表](../crates/engine-world/src/world/registry.rs)中 `EntityLocation` 为 44 B，内含四个域的 `SystemActivity`。索引定位登记槽后还要检查存活与代次。位置表连接空间行和组件行，尾行回填、跨格和签名变化都可能改变行号。

## 组件页按签名估算行数

[Archetype](../crates/engine-world/src/ecs/pages.rs)按组件集合保存签名。编排实体按格拥有页，运行时实体共用该签名的运行时页。每个页有实体 ID 列，每种组件有独立 `Vec<T>` 和 `Vec<ComponentTicks>`。这是多段连续数组，32 KiB 是估算行数的目标。页可以有多次分配，空间块和组件页不会一一对应。

```text
每行估算 = 8 + Σ(组件内联字节数 + 16 字节变更信息)
候选行数 = clamp(floor(32768 / 每行估算), 1, 512)
页容量   = 不大于候选行数的最大 2 的幂
```

- 一个只有网格、材质和染色的签名，三个组件分别为 8、8、16 B。加实体 ID 和三个 tick 对后共 88 B，候选行数 372，容量 256。若再加一个 1 B 的开关，也要考虑它附带的 16 B 变更信息。
- 以 Mover、UAF、控制器、活动状态和策略构造教学签名，实测分别为 608、1088、64、48、8 B。加 ID 与五组变更时间后估算每行 1,904 B，候选 17 行，容量 16。真实角色还带刚体创建参数和其他组件。
- 这些容量描述可容纳的行数。每个所有者的首个新页可以从零容量增长，后续满页按目标预留。回收时每个签名最多保留 8 份带列容量的空页，再多的空表可以只保留槽号。`World::component_page_stats()` 分开报告行数、活动行、运行时页、分区页与缓存页。

[组件页](../crates/engine-world/src/ecs/pages.rs)有活动并集及四个模拟域的掩码，每个最多 512 位。[变更日志](../crates/engine-world/src/ecs/changes.rs)按组件类型保留最多 4,096 条移除记录。消费游标过旧返回 `None`，需要重建投影。

## 角色和物理还占哪些内存

| 对象 | 本机内联大小 | 还需另计 |
| --- | ---: | --- |
| `NpcAgent` | 1760 B | 安装时拆成多个组件，不应再把该装配对象乘人数叠加到常驻组件 |
| `MoverComponent` / `AgentController` | 608 / 64 B | 行为对象、分层动作、扭曲目标等堆分配 |
| `UafInstance` / `CompactPose` | 1088 / 40 B | 当前与历史旋转、调色板、惯性化偏差、节点时钟等动态数组 |
| `PhysicsBodySpawn` | 112 B | 碰撞网格顶点、凸包和组合形状可另占空间 |
| `PhysicsInputBuffer` / `PhysicsOutputBuffer` | 320 / 184 B | 列表容量、独立查询树、共享形状和 Rapier 刚体集合 |
| `PhysicsStamp` / `StepPlan` | 24 / 16 B | 随物理结果按值回传，计划已在时间戳内部 |
| `FrameInput` / `FrameTime` | 32 / 72 B | 按值随上下文和快照传递，输入已含在帧时间内 |
| `RenderSnapshot` | 688 B | 实体列、静态块引用、灯光、调色板和回收缓冲 |

以 384 个角色每人 64 根骨为容量示例。每个 `Mat4` 64 B，单套调色板是 `384 × 64 × 64 = 1.5 MiB`。若帧快照为所有人各写当前和历史两段，合计 3 MiB。骨数是例子，实际还要区分休眠共用切片、角色多部件、植物风动以及物理混合缓冲。`Vec` 的外部分配按 `capacity × 元素大小` 估算，`Arc` 按唯一所有对象统计一次，不能按引用个数重复计算。

`UafInstance` 内联尺寸从 664 B 增到 1088 B，其中含 192 B 的 `PoseHistory` 控制数据。四份关节矩阵另按 `4 × 关节数 × 64 B` 计算。384 人每人 64 关节，显示历史的矩阵有效负载是 6 MiB。只在首次记录后建立缓冲。注册处理的实例数据按图编译出的 `f32` 数量分配。单条 `AnimationNotify` 为 40 B，节点和通知名通过 `Arc` 共享，归并到世界时另存实体句柄。这里的 64 关节是容量示例，姿态通道数和绑定目标骨架关节数可能不同。

## 快照到 GPU 的两种布局

[实体快照列](../crates/engine-render-core/src/snapshot/columns.rs)的单行元素为实体 8、几何 24、表面 40、变换 96、包围体 32、蒙皮切片 12 B，合计 212 B。附带 `RenderMotion` 时再加 112 B，为 324 B。不含列容量富余、批次元数据与实际骨骼矩阵。

[提取器](../crates/engine-render-core/src/snapshot/extract.rs)检查缓存块身份、版本和脏标记。模拟掩码与附加层驻留不再作为几何精度输入。旧帧仍持有自己的列引用，最后一位读者释放后才回收。

[静态表示](../crates/engine-render-core/src/static_scene.rs)另有以下分配。类型大小只计算内联部分。

| 对象 | 字节 | 另计 |
| --- | ---: | --- |
| `StaticRow` | 72 | 局部矩阵、球、半径下限和风索引全部内联 |
| `StaticPage` | 128 | 连续行数组、原始来源号、引用计数 |
| `RepresentationNode` | 96 | 子节点数组、独立的历史记录与根索引 |
| `RepresentationSelection` | 72 | 可见页号和预热页号数组 |
| `StaticFrame` | 136 | 可见页、预热页、交接历史与过渡行引用的外部数组，行内容跨帧共享 |

Afterlight 的 174,947 行纯静态放置，其 `StaticRow` 合计 12,596,184 B。同样多的行若全部展开为不含运动历史的实体快照列，列元素合计 37,088,764 B。这个例子只比较内联布局。要核算实际的常驻和瞬时开销，还需计入可见性、层级、来源映射、预热记录、过渡引用、容器容量和资源共享。

[GpuSceneCache](../crates/engine-render-core/src/gpu_scene.rs)的持久实例条目为 112 B，最多 131,072 条，逻辑容量 14 MiB。变化项用 128 B 的 `GpuInstancePatch`。材质表 1024 × 208 B = 208 KiB。材质程序独立池化，像素表面键占 4 B。`GpuCamera` 为 848 B，天空参数与相机相对天气数据共 144 B。主存快照、上传补丁和 GPU 实例三种格式用途不同，数量可能因组合件和可见性不同。

阴影、随机直接光、漫反射 GI 与反射分别维护按需分配的双份像素历史。每路每代 16 B/像素，1080p 四路合计约 253.13 MiB，另有帧尾标记。反射与透射交换两张已有的全分辨率图像。查看实际分配时区分当前活跃、在途退役和分配器保留量。

## GPU 大块预算

运行时数据和复测命令见 [GPU 内存诊断](gpu-memory.md)。下表用于从代码估算容量，`local_bytes` 由 Vulkan 实际选择的内存类型决定。

以下按[帧槽缓冲](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs)的创建尺寸计算。所列缓冲都请求 `GpuOnly`，本工程有[两个在途帧槽](../crates/engine-rhi-vulkan/src/device.rs)。只统计表中列出的部分，不含显存分配对齐、其他缓冲和图像。

| 每槽用途 | 每槽计算 | 每槽 MiB |
| --- | --- | ---: |
| BVH 两个遍历队列及延迟队列 | 3 × 524288 × 16 | 24 |
| 簇候选范围和延迟队列 | 2 × 2097152 × 16 | 64 |
| 两遍可见三角形和软件三角形 | 4 × 2097152 × 8 | 64 |
| 体素砖可见任务 | 3 × 524288 × 16 | 24 |
| 软件体素砖未排序及两遍任务 | 3 × 3932160 × 16 | 180 |
| 近远阴影体素砖 | 2 × 524288 × 16，三角形队列复用延迟簇与未排序软件砖缓冲 | 16 |
| 蒙皮矩阵 | 262144 × 64 | 16 |
| **列出项合计** | **两个帧槽共 776 MiB** | **388** |

[NDAG 遍历](ndag-culling.md)在主视图恢复后将节点和候选缓冲复用于阴影。每条候选可对应一至四个相邻簇，容量仍按范围条目预留。每槽另有 848 B 间接参数表、最多 512 KiB 的 `u32` 有序实例索引以及 16 MiB 的 `CpuToGpu` 实例补丁缓冲。开启可见性诊断且请求同步读回时，额外准备 `8 × 宽 × 高` 字节的 Vis64 读回缓冲。`CpuToGpu` 是请求的内存用途，落在哪个物理堆取决于硬件和分配器。跨帧池还包括以下项目。

- [几何](../crates/engine-render-core/src/geometry_streaming.rs)以 512 × 64 KiB 为一组按需扩充根页，最多 16 组，每组独立寻址。在潮汐港巡游中申请到 3 组，加上 2,048 × 128 KiB 流送页合计 352 MiB。Afterlight 默认烘焙的 1,109 个根页和 2,004 个细节页若全部占槽，合计为 319.81 MiB。磁盘大小、有效槽、物理池是三种口径。
- [注册 NDAG](../crates/engine-render-core/src/geometry_streaming.rs) 只分配一块临时上传缓冲，分别拷贝 BVH、簇组表和资产描述。流送器记录簇组数量，不再常驻另一份每组 32 字节的 CPU 表。按 10 万个簇组算，这份副本原本占约 3.05 MiB。这里按结构尺寸计算，不包含资产缓存，也不代表进程占用会等量下降。根页安装后释放其修补记录，保留可更新的簇标志。可淘汰页要保留解除引用所需的记录。
- [SVT](../crates/engine-render-core/src/virtual_texture.rs)底色 BC7 sRGB、法线 BC5、线性 BC7 各有 28² 块，合计 2,352。128 像素内区加两侧各 4 像素边框，每 4×4 像素占 16 B。图像有效数据约 41.49 MiB。设备申请含对齐，RTX 5070 账本的 `TexturePool` 为 44.88 MiB。未压缩回退另算。
- [传输](../crates/engine-render-core/src/streaming.rs)环形暂存区为 64 MiB。[渲染目标](../crates/engine-render-core/src/gpu_scene/targets.rs)包含 Vis64、着色掩码和材质像素坐标列表。像素列表按内部宽高分配，每个像素 4 B，1080p 为 7.91 MiB，4K 为 31.64 MiB。它随目标尺寸一起重建，已从每帧槽独立预留项中移除。VSM 双区图像为 2048×4096 的 R32，像素负载 32 MiB。
- 分配器现在能按 14 种用途统计活跃申请、本地子集、峰值和数量。查看[统一分配和采样](gpu-memory.md)可以核对网格、光追、工作区和分辨率相关目标。具名分配清单按内存块列出含对齐的范围，驱动内部开销只能从设备堆报告观察。

## 复测类型尺寸

上方进程采样保留原始版本，类型表按Afterlight 版本的 Windows x86_64 MSVC、Rust 1.92.0 Release 构建复测。探针只使用公开类型。脚本从 Cargo 构建消息取对应依赖，避免误选旧 rlib。在仓库根目录执行，结果写在 `target/ecs-notes`。

```powershell
$ErrorActionPreference = 'Stop'
$lab = 'target/ecs-notes'
New-Item -ItemType Directory -Path $lab -Force | Out-Null
$artifacts = cargo build --release --locked -p citadel-studio --message-format=json
if ($LASTEXITCODE -ne 0) { throw 'Release build failed' }
$libs = 'engine_core','engine_world','engine_runtime','engine_mover','engine_uaf','engine_physics','engine_render_core'
$deps = foreach ($line in $artifacts) {
    $a = $line | ConvertFrom-Json
    if ($a.reason -eq 'compiler-artifact' -and $libs -contains $a.target.name) {
        foreach ($path in $a.filenames) {
            if ($path.EndsWith('.rlib')) {
                '--extern'
                "$($a.target.name)=$path"
            }
        }
    }
}
rustc --edition 2024 -L dependency=target/release/deps @deps docs/measurements/type-sizes.rs -o "$lab/sizes.exe"
if ($LASTEXITCODE -ne 0) { throw 'Type probe build failed' }
& "$lab/sizes.exe" | Set-Content -Encoding ascii "$lab/sizes.csv"
```

[探针源码](measurements/type-sizes.rs) · [测量协议和复跑步骤](measurements/README.md)
