# NDAG 的剔除、层级遍历和阴影视图

[渲染总览](rendering.md) · [几何](modules/render-geometry.md) · [阴影](modules/render-shadow.md) · [流送](streaming.md) · [动画历史](uaf.md#姿态历史如何进入检索)

理解这条路径时可以跟踪一棵有风动蒙皮的树。World 先决定所在分区有没有加载，以及这一帧提供树的精细模型还是代理。渲染快照包含实体、网格、材质、变换、包围范围和蒙皮切片。GPU 只在已提交的集合里选细节。树在屏幕外仍可能投影到玩家脚下，主视图和阴影因此分别选择可见集合并共同使用驻留页。

## 一帧的顺序

```mermaid
flowchart TD
    W[快照与驻留表] --> S[GPU Scene 实例补丁与 NDAG 索引]
    S --> C[空间分组与实例剔除]
    H[上一帧 Hi-Z] --> C
    C --> A[首轮 BVH 与簇检测]
    H --> A
    C --> D[延后实例 / 子树 / 单簇]
    A --> D
    A --> V[硬件与软件光栅写 Vis64]
    V --> M[本帧 HiZMid]
    M --> R[按本帧深度恢复]
    D --> R
    R --> F[第二次绘制与 HiZFinal]
    F --> P[VSM 标记与分配]
    S --> T[多视图阴影遍历]
    P --> T
    T --> J[按视图输出投影任务并检查容量]
    J --> X[近景脏页与远景光栅]
    A --> Q[几何使用位图与请求]
    R --> Q
    J --> Q
    Q --> L[回读、异步读取与依赖修补]
```

图中省略了传统网格的并行路径。它在 `GpuCullPass1_FrustumAndPrevHiZ` 和 `GpuCullPass2_RecoverDisoccluded` 中处理。光追阴影走独立的加速结构，仅 VSM 开启时执行下面的六视图遍历。[渲染系统注册](../crates/engine-runtime/src/render_systems.rs)描述资源依赖，[几何调度](../crates/render-geometry/src/schedule.rs)与[阴影调度](../crates/render-shadow/src/culling.rs)把系统拆成具体 GPU 命令。

## 从实例到候选范围

1. **槽位和空间排序**。[DagOrder](../crates/engine-render-core/src/gpu_scene/instances.rs) 维护稠密的 `u32` 物理槽位索引。先分静态刚性、带运动历史或蒙皮、组合件三类，再将场景原点相对坐标的 XZ 按 8 m 量化、交织成 Morton 键，最后以槽位打破平局。每帧只对跨格、换类别或新出现的槽位排序，再与保留项合并。槽位不变且没有新增或退休时复用结果。即使量化坐标饱和，也只会降低空间局部性，真正剔除使用本帧包围体。
2. **实例层级**。[ClusterInstancesSeedPass](../shaders/cluster_instances.slang) 一个工作组最多 32 个实例。子组归约得到实际根包围球的并集，整组先测当前视锥，组内历史都有效时再测上帧遮挡。剩余实例各自测试。组合件按部件解析几何、材质、安装关节和变换，单独筛选。这里的分组是每帧根据排序与实际包围体生成的，8 m 的格子只用于排序。
3. **根切分**。若常驻根组的最大误差已经满足阈值，直接加入根簇范围。否则进入 BVH8。[簇层级](../shaders/cluster_bvh.slang) 依次检查投影误差、视锥、遮挡和驻留。在没有流送回退簇时，远端误差仍超标的整组可以提前排除。只要有子页未就绪，就保留父簇的选择机会。
4. **候选范围**。[公共遍历](../shaders/ndag.slang) 将相邻的最多四个簇放入一条 16 字节记录。四个字段依次是实例槽、页和页内起始簇、数量与标志、部件槽。每个 64 线程工作组读取 16 个范围，尾部不足四个时只启用实际数量的线程。单簇延后仍可用长度为 1 的同一格式。
5. **实际请求**。[簇检测](../shaders/cluster_occlusion.slang) 先选当前细节，再检查实际变形后的可见性，最后标记驻留页、对未满足精度的流送叶发请求。`requests` 计数在哈希去重前，不能用它代替独立页数或磁盘读取次数。CPU 视图预取、阴影视图和其他实例仍可独立请求同一页。安装、淘汰和修补见[几何流送](../crates/engine-render-core/src/geometry_streaming.rs)。

### 为什么要保留两份包围范围

`bounds_sphere` 或变形后的 AABB 用来判定几何是否可见。`lod_sphere` 用来判定是否细化。在相邻两个细节层使用同一组烘焙误差和 LOD 变换，才能让上一层退出与下一层进入落在同一个切换点。组合件的最终绘制矩阵可包含附件骨骼，不应随意代替共享的 LOD 变换。

- 变换最大伸缩用线性部分 `A` 的 `AᵀA` 绝对行和最大值开平方来界定。正交缩放时恰为最大轴缩放，父子变换产生剪切时仍为上界。
- [材质记录](../crates/engine-render-core/src/snapshot.rs)提供世界空间偏移与局部位移的最大幅度，膨胀量为 `max_world_offset + scale × max_local_displacement`，各项用绝对值。水材质会同时考虑波幅。自定义顶点动画要提供可信最大值，默认两个值都是零。它们只改变剔除范围。
- 骨骼节点用骨骼掩码对局部 AABB 做变换并取并集。NDAG v10 的影响列表有上限。节点关节数超过 12 或掩码缺失时保守地合并整套调色板。三角形簇优先读其影响列表，可能截断时走保守路径。节点和三角形簇都纳入绑定范围，覆盖带权重和零权重顶点混用的情况。
- 体素砖按主导关节刚性变形。安装根页和流送页时，`prepare_page` 把同尺寸砖用到的实际关节编号写进内存副本的标志位 4 至 15。页面修补缓存保留这些位，磁盘格式不变。第 12 号及以上关节或不同尺寸的混合范围走逐砖包围检测。前四个投票权重不能代表所有砖的关节。
- `previousPart` 取上一帧模型、部件安装变换和蒙皮切片。测试上帧深度时再换算到当时的相机原点。首次出现、瞬移、历史重置和不可用的前一帧数据使时间遮挡失效。使用当前视锥和上帧深度各自匹配的坐标系。

### 屏幕误差与恢复

[projectedEdgeScales](../shaders/ndag.slang) 根据相机到 LOD 球的距离、球心到视轴的垂距、半径和近裁平面求切线角度。切点落在近裁平面后时，改用球和平面的截面。`cameraScale` 把近、远两个有效距离转成每局部单位覆盖的像素数。近端决定要不要继续细化，远端仅在整组都能被更细几何取代时用于剪枝。默认阈值是 `1.65 × geometry_error_scale` 像素。光源正交视图按各层的世界空间误差独立判断。

上帧 Hi-Z 只能决定先后。实例命中时保存根和 `DAG_RETEST_INSTANCE`，内部节点命中时只保存该子树，叶簇命中时只保存该簇。`HiZMid` 生成后，恢复路径先复查延后的根，再按需向下遍历，最多覆盖与主遍相同的八层。实例恢复计数表示根测试通过，后续仍可能剔除其子簇。恢复绘制完成才发布 `HiZFinal`。

例如一面墙挡住 96 个物体。第一遍仍可能把全部物体标为遮挡。撤墙后中间深度没有这面墙，第二遍就在同一帧发出物体的绘制命令。等待下一帧再画会产生一帧空洞。奇数分辨率下，Hi-Z 的第零级每个像素覆盖最多 2×2 个视口像素，[坐标换算](../shaders/common.slang)按实际视口的一半计算，末尾的半个纹素不能当完整纹素参与缩放。

## 自适应 BVH8 遍历

每次间接派发前已有 `n` 条节点记录，配置目标工作组数 `B`。`n = 0` 时没有工作。每个工作组有 64 个线程，有两种分工。

| 分工 | 一组读取 | 线程使用 |
| --- | --- | --- |
| 单层 | 最多 8 个父节点 | 每 8 个线程展开一个节点 |
| 双层 | 1 个父节点 | 8 组各负责一个孩子，再各自展开最多 8 个孙节点 |

用 `clamp(B, ceil(n / 8), n)` 作为总组数。令 `b = min(n, B)`，其中 `floor((8b − min(n, 8b)) / 7)` 组走双层，余下按单层覆盖。例子中 `n = 600`、`B = 256`，206 组处理前 206 个节点，另 50 组有 400 个槽处理余下的 394 个节点。末尾多出来的线程直接退出。`B = 0` 可关闭双层合并。小批次横向工作不足时，下探一层增加并行度，大批次恢复常规单层遍历。

[dagFrontier](../shaders/ndag.slang) 遇到叶子时只让一个线程消费。合并会省掉中间层读写与该层测试，可能多访问一些最终不可见的后代。比较两种策略时应对照最终深度和阴影输出。`fused_groups` 只记录主视图含恢复的双层组数，`simple` 和 `complex` 统计参与节点测试的线程数。

### 队列和光栅分流

- 同一子组用前缀和求写入偏移，领头线程一次原子操作预留一段空间。大队列使用二维间接参数，每行最多 32,768 组。包括软件三角形在内的消费者用同一行宽还原索引并检查尾部。
- [布局常量](../crates/engine-render-core/src/layout.rs)由 [build.rs](../crates/engine-render-core/build.rs) 写入 Slang 头。`cluster_args` 共 212 个 `u32`，即 848 字节。主视图、恢复、阴影各有 8 组层级参数，后续不清零前面需要回读的计数。深度超过可表达上限时在记录命令前报错。
- [每帧槽](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) 复用两个节点缓冲和一个延后节点缓冲，每个可容纳 524,288 条记录。两个候选缓冲各容纳 2,097,152 个范围。主视图写入超过物理容量时停止写入超出部分并增加 `overflow`，目前没有主视图整帧重试。压测出现非零值时不能把该帧的速度当成完整绘制的速度。
- `projectSphereScreenExtent` 根据投影矩阵给出整个球的像素直径上界及球内子物体的投影倍率上界。近裁平面相交、超预算和带镂空测试的三角形走硬件。其余三角形簇默认 16 像素以内可进软件光栅。体素按变形后单砖的保守尺寸判断，默认阈值 14 像素。两条路径都写 Vis64。阈值影响执行路径，几何细节仍由投影误差决定。

## 阴影如何共享遍历

`VsmAllocate` 之后的 `ShadowTraversal` 使用[阴影节点着色器](../shaders/shadow_nodes.slang)。每个投射体带 6 位掩码，低五位分别代表五级近景 clipmap，第六位代表远景。投射体标记、接收区域、各层误差、需求页和脏页仍分别判断。远景在根处用接收区限制投射体。一个节点同时覆盖多个视图时，读取一次后带掩码下传，`shadow_shared` 只统计保留多个视图的节点次数。主视图的相机遮挡不能用来删除太阳看得到的投影。

[ShadowCull](../shaders/cluster_shadow_cull.slang) 从范围还原每个候选簇。已缓存且有效的近景页仍保温几何，只有脏页产生绘制任务。对同一候选取各视图所需的最高请求优先级。`ShadowInstanceSeed`、`ShadowBvhLevel*` 和 `ShadowCullClipmapsAndHorizon` 三段合计才对应整段阴影剔除耗时。

`ShadowCheck` 检查近景砖、远景砖、近景三角形、远景三角形四条队列。任一输出超限，清空同一视图组的两条队列，`ShadowRetry` 直接遍历常驻根，保留另一组结果。共用的节点或候选范围队列超限时，`shadow_spill` 增加，两个视图组都重试。`ShadowCheckRetry` 再次超限就整组跳过，防止提交被截断的几何。通过 `--shadow-job-limit 1` 可人为触发这个分支。

## 对照 UE 5.10 时应看哪里

本次参考本机 UE 5.10 源码树 `e9e1a53c0`，下表路径从 `Engine/Shaders/Private/Nanite/` 起算。这里实现的是本引擎数据布局和 Vulkan 管线上的对应算法。

| UE 源码位置 | 本项目的实现与边界 |
| --- | --- |
| `NaniteInstanceHierarchyCulling.usf` 的 `InstanceHierarchyCellChunkCull_CS`、`InstanceHierarchyChunkCull_CS` | CPU 保留已排序的索引，GPU 每帧归约空间相邻实例。没有维护 UE 的持久多级实例树和 item chunk 资源 |
| `NaniteInstanceCulling.usf`、`NaniteHZBCull.ush` | 当前视锥、上一帧 Hi-Z、当帧二次测试。可分别关闭根、节点和簇的时间遮挡 |
| `NaniteCullingCommon.ush` 的 `GetProjectedEdgeScales` 和 `NaniteClusterCulling.usf` 的误差判断 | 使用球切线与近裁截面，保留近远两个误差尺度。资产格式、相机参数和阈值由本项目定义 |
| `NaniteHierarchyTraversal.ush`、`NaniteCullingQueue.ush` 的 `AllocateCandidateClusterRange` | 64 线程、BVH8、单层或双层、四簇范围。简单与复杂路径按索引排序和标志分流，共用着色器。没有 UE 的全部分类管线或任意数量的视图模板 |
| `NaniteRasterizer.usf` | 混合光栅写 Vis64，阈值按本机实测选取。对不同显卡和分辨率需重测 |
| `NaniteSkinningUpdateViewData.usf` | 使用渲染快照的当前与上一帧调色板，未改变 NDAG v10 的骨骼索引格式，也未实现骨架 LOD |

## 复测和排查

在仓库根目录运行。调优选项供 `--benchmark` 使用，正常运行由 `RenderConfig.geometry` 控制。`--dag-flat` 只关闭空间分组测试，`--dag-hiz none` 只关闭 NDAG 时间遮挡，传统实例仍按自己的规则处理。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$scene = @('--scene','highpass','--width','1280','--height','720','--npcs','240','--shadows','vsm')
& $studio @scene --benchmark 600
& $studio @scene --benchmark 300 --gpu-profile target/highpass-cull.csv
& $studio @scene --benchmark 300 --dag-flat --dag-hiz none --dag-expand 0
& $studio @scene --benchmark 300 --dag-hiz instance --dag-expand 256
& $studio @scene --benchmark 300 --sw-triangle-px 0 --sw-brick-px 0
& $studio @scene --benchmark 60 --shadow-job-limit 1
& $studio @scene --system-graphs target/highpass-graphs --graph-frame 12
cargo test --locked -p citadel-studio ndag_ -- --ignored --test-threads=1 --nocapture
cargo test --locked -p citadel-studio vsm_ -- --ignored --test-threads=1 --nocapture
```

| 现象 | 对照办法 |
| --- | --- |
| 视角改变时少一块，静止后恢复 | 在相同轨迹下用 `--dag-hiz none`、`instance`、`node`、`cluster` 和 `all` 切换测试范围。对照 `deferred`、`recovered` 以及首轮与恢复层级的 GPU 计时 |
| 上一帧人物或树枝位置错误 | 核对 `motion_invalid`、`prev_model_idx`、`prev_skin_offset` 以及实际显示矩阵。姿态求值间隔不等于显示帧间隔 |
| 簇计数增加但覆盖不变 | 用 `--dag-expand 0` 对照单层路径。`--dag-expand` 取 0 到 32768。`range_clusters` 统计范围覆盖的簇，`ranges` 统计记录，包含单簇重查 |
| 阴影出现局部丢失 | 查 `shadow_spill`、四队列峰值、`overflow_frames`、`dropped`，再查页面是否有效。自动模式选择光追时这些 VSM 计数可以全为零 |
| 软件光栅过慢 | 分别扫描 `--sw-triangle-px 0..28` 和 `--sw-brick-px 0..14`。0 表示强制该类几何走硬件。最终回到不启用 GPU 计时的基准对照整帧 |
| 降低剔除工作量后仍有性能损失 | 同时检查恢复绘制、VSM 脏页光栅、相机画面变化和 CPU 更新。不同队列并行，GPU 区间相加无法直接还原整帧 |

[实机回归](../apps/citadel-studio/src/capture/tests/ndag.rs)同步读取 641×359 的 Vis64，逐像素比较高 32 位反向 Z。三个固定机位分别对照单层无时间遮挡、双层和默认策略。另有二十个连续移动位置、撤除遮挡墙的第一帧和混合权重蒙皮，合计 28 对画面。全部深度值与覆盖一致。遮挡墙用例中 96 个物体都被延后，其中 64 个命中子组遮挡，撤墙首帧 96 个都恢复。蒙皮用例把关节移到视野外，整球带权重时无可见像素，半球保留原位时仍有可见像素。帧槽计数通常等两个提交后才返回，图像是同步读回。测试还核对固定机位的远景阴影簇数。它不比较 Vis64 低位索引、颜色或每个阴影像素，也不证明所有输入都不会出错。

## 与改动前的实测对照

Windows，Ryzen 7 9700X、RTX 5070、Rust 1.92.0，Release，1280×720 离屏巡游，几何缓存已预热。基线是 `388c7d9` 及其动作图，新版用本次修改的可执行文件和动作配置。每个场景按轮次对调运行顺序。所有测试先预热 10 帧。下面是 [42 次运行的分轮数据](measurements/uaf-ndag.csv) 的中位数。吞吐、动画和蒙皮来自四次各 600 帧的普通运行。没有开启 Vulkan 校验、逐帧图像读回或 GPU 计时。

| 场景 | NPC | 阴影 | FPS 前 → 后 | 墙钟 ms/帧 前 → 后 | 动画与蒙皮均值 ms 前 → 后 | 动画与蒙皮 p95 ms 前 → 后 |
| --- | ---: | --- | ---: | ---: | ---: | ---: |
| Highpass | 240 | 自动 | 293.6 → 291.25 | 3.405 → 3.430 | 0.1130 → 0.1230 | 0.1640 → 0.1735 |
| Highpass | 240 | VSM | 136.8 → 202.5 | 7.310 → 4.935 | 0.1255 → 0.1300 | 0.1765 → 0.1820 |
| Greenreach | 384 | VSM | 110.85 → 150.0 | 9.025 → 6.670 | 0.1940 → 0.2105 | 0.2555 → 0.2755 |

单独记录三次各 300 帧的 `--gpu-profile`，每次先求完整区间的逐帧均值，再取三次中位数。单位为毫秒。主视图剔除合计包括实例种子、BVH、簇检测和恢复。阴影剔除合计包括新旧版本各自的完整遍历与簇筛选，排除容量检查和阴影光栅。可见性光栅含两遍硬件、软件三角形和软件体素。每列独立取中位数。

| 场景与阴影 | 主视图 BVH 前 → 后 | 主视图剔除合计 前 → 后 | 阴影剔除合计 前 → 后 | 可见性光栅 前 → 后 |
| --- | ---: | ---: | ---: | ---: |
| Highpass 自动 | 0.150 → 0.125 | 0.261 → 0.269 | 0 → 0 | 0.647 → 0.712 |
| Highpass VSM | 0.148 → 0.130 | 0.251 → 0.257 | 2.682 → 0.187 | 0.618 → 0.677 |
| Greenreach VSM | 0.168 → 0.146 | 0.291 → 0.296 | 2.486 → 0.214 | 0.929 → 0.999 |

主要收益来自阴影视图共享遍历。三组的主视图 BVH 时间都下降。把实例、簇选择和恢复算进去，主视图剔除合计增加约 0.006 至 0.007 ms，可见性光栅增加约 0.060 至 0.070 ms。Highpass 自动路径吞吐约降 0.8%。动画与蒙皮均值在 Greenreach 增加 0.0165 ms。新旧版同时改变了姿态查询与剔除，无法从这组对照精确拆出单个算法的因果贡献。计时包含屏障，`Isolated` 模式改变并行程度，所以表中的 GPU 数字只在相同计时模式下对比。

下面用同四轮普通运行核对提交量。三角形数来自 GPU 计数器，单位为百万个三角形每帧。体素砖单独计数。范围节省比例按 `1 − ranges / range_clusters` 逐轮计算再取中位数，对照同一批候选每簇写一条记录的开销。实例延后和恢复是每帧平均数量。

| 场景与阴影 | 主视图三角形 前 → 后 | 阴影三角形 前 → 后 | 新版减少的候选记录 | 新版延后 / 恢复 |
| --- | ---: | ---: | ---: | ---: |
| Highpass 自动 | 2.47 → 2.55 | 0 → 0 | 61.7% | 52.0 / 18.6 |
| Highpass VSM | 2.47 → 2.55 | 7.24 → 7.52 | 61.7% | 52.0 / 18.6 |
| Greenreach VSM | 4.59 → 4.74 | 7.21 → 7.30 | 67.5% | 32.5 / 9.6 |

两个场景的 VSM 都提交了更多三角形。Highpass、Greenreach 每帧分别约有 1.65 万、2.22 万次节点测试保留了多个阴影视图。相机空间分组每帧分别通过视锥整组排除约 1,958、3,567 个实例，但这两条巡游轨迹的 `cell_hiz` 都为零。实际的实例遮挡来自单体测试。整组遮挡仅在专门的撤墙测试里命中。候选压缩率、视锥剔除数和多视图节点数都不能直接换算为帧率提升。

正常对照中阴影输出零溢出，新增的主队列和阴影中间队列也没有溢出。单独的压力测试将阴影任务上限设为 1，60 帧全部触发根重试和最终丢弃。该测试用于验证失败路径，不纳入性能表。
