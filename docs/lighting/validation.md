# 如何实测光照、定位闪烁与检查偏差

[光照手册](README.md) · [差异总览](comparison.md) · [读执行图](passes.md) · [虚幻源码索引](sources.md)

看一个闪烁像素，先问“哪一层贡献在变”，再问“这层为什么变”。关掉一条路径能帮助定位，但也会改动下游输入。为了判断原因，还要找到**最先出现差异的中间结果**。

## 1　先复现同一块地砖

[固定相机](../../scenes/afterlight/cameras/neon-floor.json)有两个相同的关键帧。锁住相机、天空和曝光，保留地砖材质与角色。以下是[首页四张原图](README.md)的生成方法。需要本地已烘焙的 Afterlight 资产和可用 Vulkan 设备，见[运行指南](../operations.md)。

```powershell
cargo build --release --locked -p citadel-studio
$studio = '.\target\release\citadel-studio.exe'
$view = @('--scene','afterlight','--camera','scenes/afterlight/cameras/neon-floor.json',
          '--hour','20.65','--npcs','48','--particles','off','--width','1280','--height','720',
          '--exposure','fixed','0')
& $studio @view --shots target/light-default --at 0
& $studio @view --shots target/light-no-reflections --at 0 --reflections off
& $studio @view --shots target/light-ibl --at 0 --gi ibl
& $studio @view --shots target/light-ibl-no-reflections --at 0 --gi ibl --reflections off
```

每次独立启动，使用 [shots](../../apps/citadel-studio/src/capture.rs#L65) 等待流送与投影相位趋稳，目录里取 `shot_00.png`。日志应显示 `converged`。若是 `capped`，先检查几何页、纹理页与区块表示是否还在切换。固定曝光让去掉一项照明后的亮度差不会被自动测光抵消。不同设备或不同启动之间不能假定所有像素逐位相同。

**先横向看。** 用默认图与关闭场景反射的图对照。砖上两条青色细线和花箱旁小白斑跟着场景反射消失，门口仍有一片青色照明。由此能把这几个细节定位到倒影路径。还不能断言倒影内的不稳定来自求交、被反射物着色还是时域重建。

**再纵向看。** 保持场景反射关闭，只把 GI 从探针路径切到 IBL。砖缝附近大面积底色明显变暗。再看只切 IBL 的图，地面虽暗仍能看见清晰倒影。这里改变的是漫反射求解路径及其资源需求。若反射仍开着，默认共享缓存也可能一起改变，因而第二组对照要先关反射。

## 2　同一个“不动”有几种含义

```powershell
& $studio @view --flicker-audit target/light-audit
```

[审计入口](../../apps/citadel-studio/src/capture.rs#L123)保留几组不同的时间条件，方便逐一排除。使用固定相机覆盖场景轨道后，场景里不同的镜头标签也可能指向同一观察位置。

| 对照 | 预热与测量 | 要区分的因素 |
| --- | --- | --- |
| `held_no_jitter` | 模拟保持，投影不抖动 | 相机固定时仍会前进的渲染帧序列、光照抽样与缓存 |
| `held_jitter` | 保持模拟，预热后才加抖动 | 从未抖动历史切入采样序列的瞬态 |
| `steady_jitter` | 保持模拟，预热与测量都加抖动 | 细线是否在某些子像素相位丢失 |
| `steady_motion` | 投影正常抖动，同时推进模拟 | 角色、风动、遮挡变化与相应历史失效 |

[振荡量](../../apps/citadel-studio/src/capture.rs#L103)在相邻三帧中找“变亮后立即变暗”或反向情况，用两次亮度变化里较小的一次作幅度。热图保存整个窗口的峰值，相邻帧示例只显示两个时刻，未必正好是峰值帧。平稳变暗可能不会标出，快速移动的叶片却可能被标出。**红黄区域是回看位置，不能直接当作光照错误。**

## 3　验证实时闪烁还要让人群继续走

[霓虹地砖回归](../../apps/citadel-studio/src/capture/tests/optics/market.rs#L96)等待流送稳定后切镜，预热，再连续读回未压缩的显示图像。测试有自己的相机、时钟和曝光配置。不要把它的区域亮度与上面的固定增益静帧直接相减。

```powershell
cargo test --release --locked -p citadel-studio wet_paving -- --ignored --test-threads=1 --nocapture
```

* **固定模拟步**让角色运动可重复，方便查相同阶段是否持续出错。
* **交互时钟与异步流送**按实际帧间隔推进。它能暴露只在真实交互时序下出现的版本变化，帧间隔也会受到读回影响。
* **复用与热切换**先有默认历史，再开各路 ReSTIR，检查重投影、邻域候选和初次更新。切换过程中必须拒绝无效记录，并能从本帧新样本重新建立历史。

测试分别观察地砖背景、两侧倒影、小白斑、近端细线及其左右邻带。[像素更新](../../apps/citadel-studio/src/capture/tests/optics/market.rs#L20)对每个像素的蓝通道积累一阶、二阶矩，统计短时间往返突变。[通过条件](../../apps/citadel-studio/src/capture/tests/optics/market.rs#L203)同时约束稳定性、背景亮度、两条倒影与局部细线的对比。若先求整块平均，两个位置轮流闪就可能互相抵消。若只检查方差，把倒影抹平也能“通过”。

这次三种场景回归都通过。单独的固定增益审计里，选定地砖和倒影区域未出现热图标记，推进模拟后区域外的花箱植被附近仍有变化。结论只适用于这些取样区域、配置和时间窗口。

## 4　沿最短的因果链排查

| 症状 | 一次只改一件事 | 下一张要看的图 |
| --- | --- | --- |
| 整个画面一起明暗起伏 | 固定曝光和天体时刻 | [重建后的 HDR 与本帧增益](output.md) |
| 整块物体、轮廓和影子一起跳 | 在相同位置等流送收敛，检查相机和骨骼上帧数据 | [可见性 ID、深度、法线、速度](surface.md)与[资源驻留](../streaming.md) |
| 墙角直射光有颗粒 | `mega` 改 `mega-full`，随后才改 `clustered` | [代表像素、补做任务与随机信号](direct.md)。逐灯仍可能采样面积阴影 |
| 影子跳，物体位置稳定 | 固定表面后端，单独指定主光和局部光阴影方式 | [主光遮挡、页失效与局部灯可见性](shadows.md) |
| 发光物照亮隔壁墙后残留 | 保持实时 GI，依次只留表面缓存、只留方向缓存、两层都关 | [局部灯与遮挡修订](hit-lighting.md)，再看缓存新旧交点 |
| 宽阔底色或窄栏杆在跳 | 对比固定面、追加点及覆盖缺口 | [位置与方向图](probes.md)、[命中年龄与像素重投影](gather.md) |
| 只有灯管倒影跳 | 先关场景反射定位，再分别对照屏幕来源、硬件来源和反射缓存 | [原始镜面信号、交点距离和虚像重投影](reflection.md) |
| 原始信号稳定，显示图跳 | 对齐输入尺寸，检查实际重建后端 | [投影抖动、速度符号、颜色拒绝与历史重置](reconstruction.md) |

`--denoise off` 会同时影响多个信号。先通过[实际执行图](passes.md)确认被旁路的阶段，再用原始输出确定变化来自输入或重建。`--rays screen` 不会自动把主光阴影也换成屏幕算法。

## 5　按机制选择回归

在具备相应依赖的机器上，从仓库根目录运行。`--ignored` 选中需要 GPU、着色器编译器或场景资源的测试。单线程执行便于读日志。

```powershell
cargo test --release --locked -p engine-render-core optical_shader_contracts -- --ignored --nocapture
cargo test --release --locked -p citadel-studio optics:: -- --ignored --test-threads=1 --nocapture
cargo test --release --locked -p citadel-studio vsm_ -- --ignored --test-threads=1 --nocapture
```

* [着色器契约](../../crates/engine-render-core/src/optics_tests.rs#L9)用已知输入检查公式和编码，适合改公共采样或引导。再用[密集局部灯](../../apps/citadel-studio/src/capture/tests/optics/lights/indirect.rs#L11)检查截短名单后是否仍能保留通量。
* [缓存消费者](../../apps/citadel-studio/src/capture/tests/optics/lights.rs#L688)验证没有 GI 时，反射仍能独立申请和释放缓存。[远处遮挡](../../apps/citadel-studio/src/capture/tests/optics/lights/visibility.rs#L130)让遮挡发生变化而不编辑接收面。
* [离屏黑墙](../../apps/citadel-studio/src/capture/tests/optics.rs#L530)检查命中黑色物体时能否正确替换天空。[风动叶片](../../apps/citadel-studio/src/capture/tests/optics.rs#L614)检查光线场景是否使用更新后的姿态。
* [阴影过载](../../apps/citadel-studio/src/capture/tests.rs#L245)人为压低容量，预期会出现重试和跳过不完整视图的提示。要看随后能否恢复。这和正常路线遇到溢出是两种情况。
* [重建失败](../../apps/citadel-studio/src/capture/tests/optics/reconstruction.rs#L149)覆盖启动与运行时回退。完整 NGX 验证需要按[`render-ngx.md`](../modules/render-ngx.md)配置并给测试启用 `--features dlss`。

---

[← 读执行图](passes.md)　[↑ 光照手册](README.md)　[虚幻源码索引 →](sources.md)
