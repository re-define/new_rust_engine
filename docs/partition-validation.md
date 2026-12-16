# 世界分区与渲染表示的验收

> 历史记录。旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。当前场景与复现步骤见 [Afterlight · 潮汐港](afterlight.md)。

[架构和算法](streaming.md) · [场景打包](scenes.md) · [逐轮数据](measurements/partition-p0-p4.csv) · [覆盖统计](measurements/partition-coverage.csv) · [图像重放](measurements/partition-cuts.csv) · [追踪与校验](infrastructure.md)

## 先读结论

在 Highpass 和 Greenreach 的 600 帧巡游中，旧版分别出现 3,633 和 1,754 次距离相机不超过 320 m 的静态放置增删。新版本的两条路线这一项都为 0。**仍然存在表示切换**，尤其是 Greenreach 远山。判断肉眼是否可见还要看固定相机下的颜色变化、遮挡、运动历史和阴影。

这次用三种互补的实验回答不同问题。正式吞吐不打开诊断采集。逻辑覆盖逐帧检查放置与表示。图像重放锁定视图，比较相邻两帧的静态页集。解除实体和渲染的耦合后，三个实验不能互相替代。

## 测量条件

- 基线为 [ded00a0](https://github.com/re-define/new_rust_engine/commit/ded00a09c0d9d29f4945e94522ee0b2032eca84d) 的 GPU 内存统一版本。新版为 [2fa422e](https://github.com/re-define/new_rust_engine/commit/2fa422e1f2d8557d49e3a199620edec00ffbbf93)。各用自己的可执行文件、着色器和场景清单。两份场景清单的相机路径和编排参数相同，`streaming` 不同。这是整组改动的端到端比较，无法把变化都归给某个优化。
- Windows x86_64 MSVC、Rust 1.92.0、Ryzen 7 9700X、GeForce RTX 5070。离屏 Release，1280×720，每次新开进程，10 帧预热后等待 GPU 完成，再测 600 帧。稳定路径已经有烘焙几何缓存，启动时间另记。
- 每组 5 对运行，场景顺序为 Highpass 自动、Highpass VSM、Greenreach VSM。每轮交替谁先运行，相邻组也交替。每一列独立取 5 次结果的中位数。关闭 GPU 时间戳、Trace、验证层、流送报告和画面读回。正式吞吐来自 `Wall Throughput`，同时工作的线程时间不能相加。
- `--shadows auto` 在本机启用了 MegaGeometry。检查输出中模板计数和 VSM 任务数，其他显卡可能选择 VSM。使用 `--shadows vsm` 才能固定投影路径。

```powershell
cargo build --locked --release -p citadel-studio
$studio = './target/release/citadel-studio.exe'
& $studio --scene highpass --npcs 240 --shadows auto --width 1280 --height 720 --benchmark 600
& $studio --scene highpass --npcs 240 --shadows vsm --width 1280 --height 720 --benchmark 600
& $studio --scene greenreach --npcs 384 --shadows vsm --width 1280 --height 720 --benchmark 600
```

## 吞吐和代价

| 场景与路径 | FPS 基线 → 新版 | 变化 | GT，ms | RT，ms | GPU 槽等待，ms |
| --- | ---: | ---: | ---: | ---: | ---: |
| Highpass，240 人，自动光追 | 314.7 → 300.9 | −4.4% | 0.52 → 0.54 | 0.88 → 0.69 | 2.27 → 2.59 |
| Highpass，240 人，VSM | 216.3 → 222.4 | +2.8% | 0.55 → 0.58 | 0.86 → 0.69 | 3.71 → 3.77 |
| Greenreach，384 人，VSM | 161.6 → 178.4 | +10.4% | 1.09 → 1.05 | 1.49 → 1.24 | 4.68 → 4.32 |

| 场景与路径 | 流送、ECS、绑定，ms | 快照提取，ms | 快照 P95，ms | GPU 实例/帧 | 实例补丁/帧 | 未打包构建，秒 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: |
| Highpass 自动 | 0.033 → 0.059 | 0.098 → 0.064 | 0.160 → 0.106 | 5,213 → 7,290 | 922 → 823 | 0.36 → 0.46 |
| Highpass VSM | 0.039 → 0.070 | 0.106 → 0.071 | 0.171 → 0.114 | 5,213 → 7,290 | 922 → 827 | 0.37 → 0.47 |
| Greenreach VSM | 0.066 → 0.153 | 0.231 → 0.128 | 0.379 → 0.190 | 10,430 → 13,701 | 1,831 → 1,621 | 0.51 → 1.13 |

**快照节省的时间有一部分花在空间选择上。** Greenreach 平均每帧提交约 12,055 行紧凑静态实例，复用约 11,970 行，改写约 84 行。剩余补丁还包括角色等实体和重排。选中的聚合页约 394 页，平均只省约 44 个实例。高面数岩石的主要收益来自复用低面数模板，仍保留逐实例剔除。三角形数量和实例数量要分别看。

| 每帧百万个 DAG 三角形 | 主视图 | 阴影 |
| --- | ---: | ---: |
| Highpass 自动 | 2.55 → 3.06 | 0 → 0 |
| Highpass VSM | 2.55 → 3.06 | 7.52 → 9.36 |
| Greenreach VSM | 4.75 → 3.11 | 7.30 → 6.22 |

这里只统计 DAG 三角形，不能用来推算普通索引网格、体素或光追的成本。Highpass 增加了远景树木覆盖，普通和聚簇网格都能进入光追场景。自动光追下 RT 缩短，等待 GPU 的时间反而增长。保留这项回退，避免通过缩小可见范围掩盖开销。下一步优先检查远景簇遮挡测试和光追投射体候选，同时保留屏外投影与 GI 射线命中。

### Highpass 的光追路径慢在哪里

[单独的 GPU 分项](measurements/partition-gpu.csv)在上述 Highpass 自动命令后增加 `--gpu-profile target/passes.csv --gpu-overlap`，交错运行 3 对。每项先按名字合计一轮的执行时间再除以 600，取三轮中位数。时间单位为毫秒。并发队列可能重叠，同一段带宽竞争也可能让两个 Pass 同时变慢。

| Pass | 基线 | 新版 | 观察 |
| --- | ---: | ---: | --- |
| `HalfResHzbGtaoPass` | 0.118 | 0.166 | 半分辨率环境光遮蔽 |
| `ClusterOcclusionPass1` | 0.061 | 0.086 | 第一次簇剔除 |
| `ClusterOcclusionPass2_Recover` | 0.019 | 0.046 | 复查上次遮挡候选 |
| `VisibilityGeometryPass1` | 0.402 | 0.416 | 首轮可见性绘制 |
| `MegaGeometryRayShadows` | 0.452 | 0.465 | 光追可见性 |
| `BrickSoftRastPass1` | 0.069 | 0.082 | 体素软件光栅 |

所以仅优化光追阴影无法覆盖全部增量。这张表定位了实测耗时增加的位置，还需要隔离实验才能区分处理量和并发调度的影响。

### 同一版本逐项对照

为区分静态块、几何简化与前向覆盖的作用，使用**同一个新版程序**轮换四份临时场景清单。除下列字段外保持清单不变。每种设置、每个场景关闭采集测量 3 轮，取中位数。另开进程记录 1 轮覆盖。Highpass 用 240 人和自动光追，Greenreach 用 384 人和 VSM。每轮均为 10 帧预热、600 帧测量。该组与上面的五轮是独立采集。

- `entity` 删除 `streaming.representation`，由共享实体层管理静态物体，继续使用原始网格。
- `original` 保留渲染页，把 `streaming.representation.aggregate_m` 改成 9,999 m，实际选中聚合数为 0。
- `default` 使用提交的配置，开启静态块、预热、HLOD 和前向覆盖。
- `radial` 从默认清单只删除 `streaming.view_coverage`。仍有视点、预测位置、海拔和基础半径。

| 场景 | 设置 | FPS | 快照，ms | RT，ms | 平均实体 | ≤320 m 增删 |
| --- | --- | ---: | ---: | ---: | ---: | ---: |
| Highpass | entity | 303.9 | 0.086 | 1.03 | 7,276 | 0 |
| Highpass | original | 302.6 | 0.066 | 0.69 | 999 | 0 |
| Highpass | default | 303.0 | 0.067 | 0.72 | 999 | 0 |
| Highpass | radial | 308.5 | 0.063 | 0.67 | 994 | 3,530 |
| Greenreach | entity | 134.6 | 0.221 | 1.92 | 13,769 | 0 |
| Greenreach | original | 134.5 | 0.139 | 1.22 | 1,650 | 0 |
| Greenreach | default | 178.6 | 0.129 | 1.18 | 1,650 | 0 |
| Greenreach | radial | 193.6 | 0.124 | 1.10 | 1,650 | 5,285 |

[全部指标](measurements/partition-variants.csv)支持三点判断。

1. 由共享实体换成紧凑静态块时，Greenreach 的 RT 降了 0.70 ms，快照提取降了 0.082 ms，帧率仍在约 135 FPS。空间网格粒度不同，实际选择的实例数略有差别。该实验适合评估整体数据路径，无法单独测出某个存储操作的耗时。
2. 让紧凑块继续使用 HLOD 后，Greenreach 的主视图 DAG 三角形从 10.65M 降到 3.11M，VSM 的 DAG 三角形从 23.10M 降到 6.22M。Highpass 主要是无损合并和独立风动树，收益不同。
3. 保留 HLOD 但移除前向覆盖，Highpass 与 Greenreach 视锥内最近的增删分别回到 168.98 m 和 187.25 m。默认值保留前向扩展，以额外工作量换取更远的交接距离。

## 可见覆盖

[覆盖审计](../apps/citadel-studio/src/stream_report.rs)在帧 11 到 610，用**当前**相机的无抖动视锥同时筛选上一帧和本帧的锚点。转动相机让已有物体进入视野时不算新加载。一条记录用厘米位置、源网格 ID 和源材质 ID 组成逻辑键。统计可见标记开启、按空间加载且不可移动的静态 Mesh，聚合页按原始页来源展开。总数按帧累加，因此同一放置可能多次计数。最近距离均为相机至锚点的三维距离。

旧版没有 `--stream-report`，用同一条巡游上的独立探针遍历 `World::for_each_entity`。仅收录带 `SPATIALLY_LOADED` 和可见网格、无 `MOVABLE` 的行，坐标取块原点加局部位置。新旧键集的差集给出增删，交集内比较完整实体 ID。旧版记录的远景层翻转与新版的聚合页转换含义不同，CSV 单独保存。新版的报告还统计重复键，本次均为 0。

| 场景与版本 | 平均逻辑放置 | 平均 World 实体 | 增 / 删 | ≤160 m | ≤320 m | 最近增 / 删，m | 同键实体更换 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| Highpass 基线 | 4,244 | 5,221 | 3,223 / 410 | 537 | 3,633 | 124.38 / 124.38 | 1,680 |
| Highpass 新版 | 6,379 | 999 | 1,140 / 77 | 0 | 0 | 338.33 / 348.69 | 0 |
| Greenreach 基线 | 8,850 | 10,434 | 2,899 / 1,467 | 228 | 1,754 | 138.84 / 147.28 | 1,055 |
| Greenreach 新版 | 12,165 | 1,650 | 1,084 / 492 | 0 | 0 | 375.40 / 381.05 | 0 |
| Traversal 新版，1 人 | 1,021 | 62 | 0 / 0 | 0 | 0 | 无 | 0 |

平均逻辑放置指已选择的静态原始记录，包含在视锥外保留的项。平均 World 实体还包括常驻、角色、碰撞等实体，二者不能相加。无需实体的纯视觉页没有 `EntityId`，它们通过来源和页引用保持身份。

| 新版场景 | 有表示切换的放置次数 | 最近切换，m | 其中有几何简化 | 最近简化，m | 可见误差最大估计，px |
| --- | ---: | ---: | ---: | ---: | ---: |
| Highpass | 98 | 145.23 | 0 | 无 | 0 |
| Greenreach | 1,217 | 111.41 | 891 | 112.17 | 1.4999 |
| Traversal | 0 | 无 | 0 | 无 | 0 |

这里按发生变化的放置计数。高处的 HLOD 可以用一张聚合页代表几十个放置。`Static blocks` 中的 `switches` 按树节点计，也包括视锥外切换。因此两处数字通常不同。Traversal 的镜头集中在训练道上，零视锥内切换与选档器统计到 24 次节点切换可以同时成立。

锚点测试忽略包围球伸出画面的部分、遮挡和画面外投射体。`max_visible_error_px` 是几何表面误差上界乘像素焦距再除以相机到节点包围盒的最近距离。它是选档估计，无法直接限制颜色差，也不能证明在所有机位都看不到加载。实际使用时还要检查父页回退、VT、风动和阴影。

```powershell
& $studio --scene highpass --npcs 240 --benchmark 600 --shadows vsm --width 1280 --height 720 --stream-report target/highpass.csv
& $studio --scene greenreach --npcs 384 --benchmark 600 --shadows vsm --width 1280 --height 720 --stream-report target/greenreach.csv
& $studio --scene traversal --npcs 1 --benchmark 600 --shadows vsm --width 1280 --height 720 --stream-report target/traversal.csv
```

## 同机位重放

直接比较两个巡游帧会把相机运动、NPC、风、太阳和切换混在一起。为检查切换瞬间，[探针源码](measurements/partition-cuts.rs)先走完真实路线，记下指定帧的相机、环境参数和前后两组完整静态页编号 A、B。再冻结在第 610 帧的模拟状态，回到选定机位，关闭投影抖动。只在探针进程内临时用空间索引筛出指定的页集合，每次读回都核对页号集合完全一致。放置、顶点、材质、光照和 GPU 绘制沿用引擎路径。

1. 在 A 上重置历史，运行 32 帧，再连续读两帧。两帧之差为 `control`。
2. 保留时间历史，把 A 换成 B。B 的第一帧与 A 的最后一帧之差为 `first`，最接近换档带来的单帧跳动。
3. 在 B 上再走 32 帧，再切回 A 并走 32 帧。分别与原先 A 的最后一帧比较，得到 `steady` 和 `return`。这两项包含更多采样与累积历史的变化。

[完整的 12 个样本](measurements/partition-cuts.csv)选取了切换数量多、距离近或误差较高的帧。统计 8 位 RGB，每个像素取三通道绝对差的最大值。`gt8` 与 `gt22` 是严格超过 8 和 22 的像素数。`mad` 是所有 RGB 分量的平均绝对差。分母为 921,600 个像素。

| 场景与帧号 | 变化锚点 / 有简化 | 对照 >8 | 切换首帧 >8 | 切换首帧 >22 | 读法 |
| --- | ---: | ---: | ---: | ---: | --- |
| Highpass 527 | 21 / 0 | 0 | 0 | 0 | 无简化合并切换 |
| Greenreach 473 | 5 / 2 | 0 | 15 | 5 | 最近的简化锚点距相机 112.17 m |
| Greenreach 474 | 28 / 22 | 0 | 1,012 | 353 | 路线上同一帧简化变化数量最多 |
| Greenreach 483 | 18 / 18 | 0 | 2,824 | 818 | 抽测中首帧变化最多，约 0.31% |
| Greenreach 134 | 18 / 18 | 0 | 1,683 | 578 | 变化在 381 m 外也可能可见 |

Highpass 的 3 个样本里，超过 8 的像素最多为 1。Greenreach 远景还有可见的轮廓和表面变化。少量高对比像素集中在一条边上也可能显眼。这些机位经过挑选，不能当成全程最坏值或平均值。探针保留的是静态页选择，角色姿态和模拟时刻固定，不用于还原完整的历史画面。[复测命令](measurements/README.md#相邻帧静态页重放)可换成报告中其他帧。

### 普通 Mesh 和简化边界

- [普通网格集成测试](../apps/citadel-studio/src/capture/tests/blocks.rs)覆盖跨多个 65,536 面分段的解码、间接绘制和静态聚合。另一个用例固定三个非均匀缩放的立方体，第二个带旋转，第三个带旋转和镜像。原始、聚合、原始三个阶段，各表面的灰阶采样均依次为 243、238、242。该回归可发现把模型矩阵直接用于法线导致的亮度跳变。
- [QEM 接缝测试](../crates/engine-assets/src/dag_bvh.rs)覆盖同位置微小法线误差、普通 UV 接缝、硬边、打包顶点属性和蒙皮。Greenreach 的岩石源网格为 66,122 面，简化结果为 3,892 面。允许跨普通 UV 接缝后，仍要求归一化法线相近。
- 同一地点把 `streaming.representation.aggregate_m` 改为 9,999 m 可以逼近仅使用原始页。这个比较会一次换掉全部远景表示，差异应和相邻帧重放分开读。

### 怎样选误差预算

使用默认人数 Greenreach 384 人、Highpass 36 人。额外复制 Greenreach 的清单，只改 `streaming.representation.max_error_px`。用 `--flicker-audit` 产生的 `frame8_held_no_jitter.png` 与关闭聚合的同一机位比较。另跑一遍带流送报告的 600 帧巡游。下表的颜色差来自一个固定视图，几何量和切换来自整条路线。[原始计数](measurements/partition-errors.csv)包括大于 22 的像素数和最大差。

| 预算 | 同机位 >8 像素 | RGB 平均绝对差 | 简化变化次数 | 主视图 / 阴影 DAG 百万三角形 |
| --- | ---: | ---: | ---: | ---: |
| 1.5 px，当前设置 | 19,701 | 0.494 | 891 | 3.11 / 6.22 |
| 1.25 px | 10,132 | 0.233 | 1,008 | 5.23 / 11.58 |
| 1.0 px | 6,464 | 0.150 | 641 | 7.28 / 16.89 |
| 0.75 px | 5,594 | 0.133 | 487 | 8.54 / 19.80 |
| 仅原始页 | 0 | 0 | 0 | 10.65 / 23.10 |

默认 1.5 px 时，Greenreach 约 2.14% 的像素与整场禁用聚合的版本相差超过 8，差异集中在远景山坡和轮廓。画面底部 320 行均未超过该阈值。Highpass 相同检查只有 6 个像素超限。Greenreach 在 1.0 px 往下收紧时，差异减少的幅度开始变小，几何成本继续上升。重视远景静帧质量的场景可从 1.0 px 开始试。切换次数取决于路径穿过多少门槛，减小误差预算并不保证次数单调减少。

`--flicker-audit` 自身还会统计连续 16 帧的亮度振荡。仅当连续两步的亮度差反号时，取较小的绝对值作为本次振幅，再取该像素的峰值。Greenreach 固定模拟和镜头、关闭抖动时，超过 8/255 的振荡像素为 0。开启抖动后为 164 个。打开模拟的 `procession` 和 `bridge` 分别为 5.49% 和 5.78%，里面含角色、植被、光照和历史变化，无法单独归因给流送。

## 打包与预热

从各场景的默认编排导出到**新目录**。第一组以默认 NPC 数、VSM、1280×720 和 300 帧加载。在相同的资源根上显式开启 Vulkan 验证与同步验证、Trace 和资源报告。下表中的三列读取是运行时 IO 通道的成功票据，不包含初始化时的同步读取。

| 场景 | 实体格 / 静态放置 | WorldCell | GeometryPage | RenderHlod | 此次构建，秒 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Highpass，36 人 | 24 / 7,295 | 33 | 69 | 8 | 0.43 |
| Greenreach，384 人 | 19 / 13,279 | 0 | 164 | 34 | 0.57 |
| Traversal，1 人 | 20 / 969 | 0 | 37 | 67 | 0.36 |

Traversal 的 HLOD 通道两次临时达到准入上限，后续重试完成。三条路线最后均无未交付票据，无 IO 失败。一个 World 格可以多次升降档，已同步载入的格也可能完全不产生异步读取。Greenreach 打包后无需启动时再次生成整批简化模板。这里的构建时间是一次开启验证的实测，直接场景表里的值为关闭验证的五轮中位数。

```powershell
$lab = Join-Path 'target' ('partition-' + (Get-Date -Format 'yyyyMMdd-HHmmss'))
New-Item -ItemType Directory -Path $lab | Out-Null
foreach ($scene in 'highpass','greenreach','traversal') {
    $dest = Join-Path $lab $scene
    & $studio --scene $scene --cook-cells $dest
    & $studio --scene $dest --shadows vsm --width 1280 --height 720 --benchmark 300 --trace "$dest.json" --resource-report "$dest-res.json"
}
```

第二组分别恢复 240、384 和 1 人，按前文的 600 帧命令将 `--scene` 参数换成导出目录，再对齐有帧号的报告。三条路线的逐帧放置数、增删、切换、活动域格数与冷聚合回退一致。Highpass 有 23 帧的 `deferred` 和 `pending_reads` 不同，其余报告字段相同。另两条路线的所有字段均相同。这项对照检查报告中的计数，没有比较两条路线的每个像素。

这些场景使用本地磁盘。为了覆盖读盘慢、途中转身和档案损坏的情况，[目录与网格回归](../crates/engine-render-core/src/static_scene/archive/tests.rs)还检查冷聚合返回原始页、取消旧需求、CRC 失败、叶页归属和风矩阵索引。源资产变化要让旧聚合失效，等待读取时不得同时显示原始和聚合网格。CPU 仍常驻原始放置目录。更大地图需要另测目录大小和峰值内存。

## 高空、旋转与阴影压力

两条 2560×1440 路线各跑 640 帧，VSM，使用默认人数 Highpass 36、Greenreach 384。在场景清单的临时副本中仅替换 `camera.keys`。取 65 个等间隔关键点，`i = 0..64`，`t = i / 64`，`θ = 2πt`，长度单位为米。

```text
x = 80 sin(2θ)
z = 37 − 85 cos(2θ)
y = 10 + 105 (1 − cos θ)
eye    = [x, y, z]
target = [x + 115 sin(6θ), 2, z + 115 cos(6θ)]
```

| 场景 | 近砖 | 远砖 | 近三角簇 | 远三角簇 | 超限帧 / 丢弃任务 |
| --- | ---: | ---: | ---: | ---: | ---: |
| Highpass | 55,728 | 1,758 | 518,253 | 128,889 | 0 / 0 |
| Greenreach | 64,072 | 3,624 | 719,313 | 309,682 | 0 / 0 |

每列分别取峰值。Greenreach 的近层高于旧上限 524,288，低于复用遍历缓冲后的 1,048,576。两条路线的 `shadow_spill` 都为 0。默认巡游设置的正式对照中也没有超限或丢弃。将容量压到 393,216 后，180 帧中有 9 帧触发重试，最终丢弃任务数仍为 0。

使用原巡游清单给 Greenreach 人为设置小容量，检查重试与恢复。若再压低到连根切分也装不下，会跳过受影响的整组并报告。`vsm_retries_only_the_overloaded_view_and_recovers` 专门覆盖这个分支，不能把该测试的告警当成默认场景的结果。

```powershell
& $studio --scene greenreach --shadows vsm --width 2560 --height 1440 --benchmark 180 --shadow-job-limit 393216
& $studio --scene greenreach --shadows vsm --width 1280 --height 720 --flicker-audit target/forest-audit
```

## 图、Trace 与生命周期

在开启同步验证和内置校验的 Highpass 上同时导出 120 帧时间戳、内存报告、步长 4 的 Trace 和资源报告。另在第 12 帧单独导图。

| 后端 | World / Render 系统 | 存活 GPU 系统 / 批次 | Trace 的 GPU 区间 | 资源创建 / 回收 |
| --- | ---: | ---: | ---: | ---: |
| 自动光追 | 32 / 104 | 115 / 4 | 3,976 | 779 / 779 |
| VSM | 32 / 104 | 131 / 4 | 4,543 | 653 / 653 |

两组时间戳表均覆盖帧 11 至 130，包含 Graphics、AsyncCompute 和 Transfer。每组内存表均有 120 行。Trace 步长命中 30 帧，未丢事件。上述两次采集、一次 Greenreach 画面审计和三次打包加载共六份资源报告都满足 `faults == 0`、`live == {}`、`destroyed == next_id`。校验只覆盖已声明的资源和访问范围，动态着色器地址仍需结合设备验证和读回测试。

```powershell
& $studio --scene highpass --npcs 240 --width 1280 --height 720 --shadows vsm --benchmark 120 --gpu-profile target/passes.csv --gpu-overlap --gpu-memory-report target/mem.csv --trace target/trace.json --trace-stride 4 --resource-report target/resources.json
& $studio --scene highpass --npcs 240 --width 1280 --height 720 --shadows vsm --system-graphs target/graphs --graph-frame 12 --validate-resources
```

重复时改用 `--shadows auto` 和另一组输出名。核对 `world.json` 的 `AgentActivity` 先于 `PreSimulation`，`render.json` 中的 `IndexedShadowCull` 和 `MegaGeometryRayShadows` 按后端出现。`gpu_passes` 应与时间戳表中命中采样步长的行数相等。GPU 各队列采用帧内相对起点，跨队列时序以批次等待边为准。

[开发验证命令](../CONTRIBUTING.md)包含格式、全目标检查、Clippy、工作区测试和设备测试。本次工作区常规测试 264 项通过，17 项需要显式启用。在 Vulkan 验证与同步校验下又运行 22 项 RHI 测试和上述 17 项场景集成测试，全部通过。22 项 RHI 已包含在常规测试中。28 次 NDAG 原始深度对照的覆盖差异、深度差异与最大偏差均为 0。未记录验证层报错。

Greenreach 在固定 XZ 升高再下降时，带风动的静态页行数从 5,287 增至 5,614，再回到 5,287，模拟活动格保持 19 个。2,112 名 NPC 的独立压力测试中普通网格实例峰值达到 11,133。这两项覆盖空间和容量边界，未作为正式帧率样本。
