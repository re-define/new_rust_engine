# scene-greenreach · 河谷与桥上人群

> 历史记录。旧场景和配套资源保存在版本 `15b50f0`。涉及旧场景的命令需在对应版本运行，具体测量以各实验注明的版本为准。当前场景与复现步骤见 [Afterlight · 潮汐港](../afterlight.md)。

[模块索引](../modules.md) · 场景清单（`15b50f0:scenes/greenreach/scene.json`） · [驻留规则](../scenes.md#驻留与更新) · [共享树木与角色](scene-shared.md)

## 运行

在仓库根目录执行以下命令。进入窗口后按 F 切换自动巡游，或用 E 自由升高，查看 World 面板的 `Prx` 数量和目标半径。

```powershell
cargo build --locked --release -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
& $studio --scene greenreach
& $studio --scene greenreach --benchmark 600
& $studio --scene greenreach --shadows vsm --benchmark 600
& $studio --scene greenreach --npcs 1000 --width 1920 --height 1080 --benchmark 600
& $studio --scene greenreach --system-graphs target/greenreach-graphs
& $studio --scene greenreach --record-video target/greenreach.mp4 --seconds 50 --fps 30 --width 1920 --height 1080
```

## 场景如何运行

1. 构建器（`15b50f0:scenes/greenreach/src/lib.rs`） 组装地貌、植被、建筑和人群。场景共用 `Daylight` 和运动系统，路径、着色、分区预算和行为留在场景目录。巡游从双向人流中穿过拱门，沿天文塔转向，升到山谷上空再沿河返回。
2. 地貌（`15b50f0:scenes/greenreach/src/basin.rs`） 在 1,536 米见方的区域用脊状分形噪声叠加坡地、峰顶和河床。36 块地形与 8 块水面常驻，跨块用相同的世界坐标求高度与法线。树根高度按实际地形三角形插值。河谷是可视背景，角色碰撞面位于桥上。
3. 森林（`15b50f0:scenes/greenreach/src/forest.rs`）以固定格点和独立种子散布松树、榕树、蕨类与巨石。`--pcg grid` 取格心，`--pcg off` 关闭散布。树干、树冠与风场只编排一次，远近沿用 CLOD。巨石可以使用经双向表面验证的简化模板。蕨类和小岩石采用较短的视觉范围。
4. 桥与人群（`15b50f0:scenes/greenreach/src/avenue.rs`） 用 18 段带碰撞面的桥板承载 384 名角色。四组环形路线各有两个方向，角色在两端按切线转弯，外侧步行，内侧跑动。每名角色使用独立的 Mover 和 UAF 状态，沿预定路径前进，不包含自由导航或人群避障。动画按投影尺寸和重要性降频。有人群时 Z 为 ±87 米的两个额外模拟中心使交通不随镜头远离而停止。
5. World 格宽 48 米，物理、动画、Mover、AI 的进入半径分别为 108、124、108、105 米。渲染格宽 40 / 80 / 160 米，详细与远景基础覆盖 176 / 312 米，视线前方最多增加 176 / 164 米，远景上限 640 米。每帧最多切换 24 个实体格并构建 1,280 行。交互和基准异步，录像与定点捕获使用同步定位。

## 复测与排查

```powershell
cargo test --locked -p scene-greenreach -p scene-shared
cargo test --locked -p citadel-studio greenreach -- --ignored --nocapture
& $studio --scene greenreach --cook-cells target/greenreach-cooked
& $studio --scene target/greenreach-cooked --shadows vsm --benchmark 300 --width 641 --height 359
```

使用新目录导出。默认编排写出 19 个 `.wcell` 和含 13,279 个原始放置的 `static.rpack`。地形、素材和行为由构建器创建。改变 PCG 模式或布局后应重新打包。观察 `Static blocks` 和 `Agent sets`，不能根据 `World proxies` 推算树的数量。

当前 384 人升降回归中，风动页数依次为 1,241、1,408、1,241，风动行数依次为 5,287、5,614、5,287。模拟活动格保持 19。2,112 人压力测试中普通网格实例峰值 11,133。见[覆盖与性能验证](../partition-validation.md)。

## 历史基准与覆盖范围

以下基准和单树实验记录旧版实体双层结构，供追溯几何细化与切换问题。当前版本的静态页和世界格分开统计。

在 Ryzen 7 9700X、RTX 5070、Windows 和 Release 构建下运行 `--benchmark 600`。每组运行三次，列出各项中位数。默认阴影在这台机器上选用 MegaGeometry。基准不回读图像、不计窗口呈现时间，使用热缓存，自动镜头的每次采样位置相同。固定半径对照组仅从 `scene.json` 删除 `streaming.elevated_horizon`。

| 分辨率 | NPC | 阴影 | 代理半径（米） | 代理区块峰值 | 传统实例峰值 | GT（ms） | RT（ms） | 吞吐（FPS） |
| --- | ---: | --- | --- | ---: | ---: | ---: | ---: | ---: |
| 1280×720 | 384 | MegaGeometry | 320–640 | 364 | 4,359 | 0.81 | 1.59 | 237.6 |
| 1920×1080 | 384 | MegaGeometry | 320 | 114 | 2,542 | 0.83 | 1.58 | 152.9 |
| 1920×1080 | 384 | MegaGeometry | 320–640 | 364 | 4,359 | 0.86 | 1.77 | 149.6 |
| 1920×1080 | 384 | VSM | 320–640 | 364 | 4,359 | 0.89 | 1.38 | 100.7 |
| 1920×1080 | 1,000 | MegaGeometry | 320–640 | 364 | 6,823 | 1.88 | 2.40 | 118.1 |

GT 和 RT 分别为游戏线程和渲染线程的平均耗时，流水线阶段会重叠。1080p 下，扩展半径使代理区块峰值增加 250 个，吞吐下降约 2.2%。扩展组每帧构建峰值 324 行，巡游结束无待处理请求。384 人和千人巡游的动画图分别平均求值 132.3 和 340.1 次/帧。将人数提高到 1,800 的定点测试中，传统实例峰值达到 10,026，见 [Vis64 编码](../modules/engine-render-core.md#大批量传统网格的可见性)。

- 导出 420 个分区，含 13,345 条精细记录和 8,423 条代理记录。2,326 棵松树和 481 棵榕树每棵各有两条远景记录。4,576 株蕨类只占精细层。
- 固定桥面 XZ 坐标，镜头从 4.6 米升至 156.6 米再下降。驻留代理区块数依次为 97、377、108，代理实体数分别为 3,236、6,960、3,515。模拟区块始终为 28，休眠细节区块始终为 14。返回时额外保留的外圈区块来自 10 米退出缓冲。这个定点测试与表中的移动巡游经过不同位置。
- 384 人的三轮 1080p VSM 巡游与单次千人 VSM 压测都未丢弃阴影任务。若在旧的导出目录测试，请重新导出分区，盘上的旧数据会覆盖构建器内最新的两层配置。

## 树木切换对照

当时从 524 面静态代理切换到两件带风场的簇实例，普通实例减少，簇遍历和体素绘制增加。1080p 的 384 人 MegaGeometry 中位数由 163.8 降至 149.6 FPS，VSM 由 107.0 降至 100.7 FPS，千人 MegaGeometry 由 127.1 降至 118.1 FPS。

为区分分区交接与簇细化，单独放置一棵树，在 158 米锁定相机、光照、曝光和风场，页面稳定后分别捕获精细层、代理层和强制原始三角形的可见性。下表的差异为两幅树木掩码中仅一方覆盖的像素数除以并集像素数。第一组比较同位置两层，第二组用全三角形作为混合簇的参考。

| 样本 | 两层切换前 | 两层切换后 | 与全三角形差异（旧） | 与全三角形差异（新） |
| --- | ---: | ---: | ---: | ---: |
| 松树正面 | 57.0% | 0% | 22.0% | 15.7% |
| 松树 45° | 51.0% | 0% | 22.2% | 18.1% |
| 松树 90° | 55.0% | 0% | 24.7% | 18.3% |
| 榕树正面 | 50.3% | 0% | 27.9% | 21.1% |

松树正面与全三角形共同覆盖的体素像素上，法线夹角中位数从 37.7° 降到 19.8°，榕树从 78.3° 降到 43.1°。两版重叠像素集合随轮廓变化。榕树的平均绝对亮度差从 0.076 到 0.077，仍有局部明暗差异。分区交接一致不能保证移动中每一次簇细化都无跳变。

另一次单树冷驻留测试中，松树在 60 米和 158 米分别预读 21 页和 5 页。按第 1 帧起算，稳定的三角形和体素像素计数分别从第 10、4 帧提前到第 2 帧。首帧仍可能只有常驻根页。实际细化速度受磁盘、在途请求和页池空位影响。

## 把高空巡游拆成三个实验

| 操作 | 主要观察 | 解释范围 |
| --- | --- | --- |
| 固定 XZ，只升高视点 | 风动页数、行数和活动格数 | 可见范围随高度扩大，桥上交通继续沿用模拟中心 |
| 384 与 1,000 人，同一巡游 | `Agent sets`、`Agent controllers`、`UAF`、`MegaGeometryInstantiateSkinCLAS` | 比较 CPU 行为、图求值和 GPU 蒙皮成本。两组都保留额外中心 |
| 去掉 NPC | `World streaming`、`RenderWorld`、投影和可见性任务 | avenue.rs（`15b50f0:scenes/greenreach/src/avenue.rs`）只有在人群存在时增加两个模拟中心。零人组的驻留也会变化 |

### 算一次海拔对应的半径

清单（`15b50f0:scenes/greenreach/scene.json`）从世界 Y 为 12 米处开始，每升高一米增加 2.6 米远景半径，上限 640 米。视点与预测位置较高者为 100 米时，基础半径为 `312 + (100 − 12) × 2.6 = 540.8` 米。升到 156.6 米时原始结果为 687.96 米，截断至 640 米。视场前方的额外覆盖同样受此上限约束。退出距离和保持时间会影响实际工作集。

`--flicker-audit` 的 `procession`、`bridge`、`spire`、`summit`、`river` 分别采样人群、桥、塔、高空和河面。`held_no_jitter` 和 `held_jitter` 在第一个机位固定模拟，便于隔离采样噪声。前面的单树对照使用了独立的诊断构建，普通巡游和审计命令不会自动输出单树掩码或强制全三角形参考。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](../modules/engine-assets.md)、[engine-core](../modules/engine-core.md)、[engine-mover](../modules/engine-mover.md)、[engine-procgen](../modules/engine-procgen.md)、[engine-render-core](../modules/engine-render-core.md)、[engine-runtime](../modules/engine-runtime.md)、[engine-world](../modules/engine-world.md)、[scene-shared](scene-shared.md) |
| 上层使用者 | [citadel-studio](../modules/citadel-studio.md) |
