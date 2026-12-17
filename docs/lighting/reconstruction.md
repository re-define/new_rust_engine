# 从光照历史到 TAA、DLSS 和光线重建

[光照手册](README.md) · [差异总览](comparison.md) · [读执行图](passes.md) · [复现与定位](validation.md) · [虚幻源码索引](sources.md)

射线降噪、探针积分和最终图像重建分别面对三种缺失。射线估计有方差，稀疏探针之间有整块未测的像素，显示器需要一张完整的目标尺寸图像。选用联合光线重建也必须先把探针贡献落到接收像素。

## 1　先确认究竟选了哪条路

[参数组合](../../apps/citadel-studio/src/cli.rs#L579)表达请求。[设备创建](../../crates/engine-runtime/src/runtime.rs#L399)尝试建立实际后端。下表假设初始化成功且未另选关闭分路降噪。

| 命令增量 | 渲染输入 | 逐像素阴影、直接光、反射 | GI 探针 | 输出重建 |
| --- | --- | --- | --- | --- |
| 默认或 `--aa taa` | 显示尺寸 | 分路过滤 | 方向过滤并积分，像素时域 | 内置 TAA |
| `--denoise off` | 默认显示尺寸 | 跳过分路过滤 | 散射、积分和落到像素仍在，省方向空间过滤与像素时域 | 默认 TAA 仍在 |
| `--aa dlaa` | 显示尺寸 | 分路过滤 | 同默认 | 外部原生尺寸抗锯齿 |
| `--aa dlss` | 后端按质量档协商 | 分路过滤 | 同默认，格数随输入尺寸 | 外部超分辨率 SR |
| `--denoise rr` | 显示尺寸 | 由联合重建接管 | 同默认 | 一次光线重建 RR 求值 |
| `--denoise rr --aa dlss` | 协商尺寸 | 由联合重建接管 | 同上 | 一次 RR 求值，输出到显示尺寸 |

`--dlss-quality` 可选 `quality`、`balanced`、`performance`、`ultra-performance`。单独给质量档也会启用缩放，`--aa dlss` 不指定时选 quality。显式 TAA 与 RR 或超分档互斥，DLAA 不能另指定缩放档。RR 加 DLAA 请求的是原生尺寸 RR。此处没有帧生成。

[过滤判断](../../crates/engine-render-core/src/config.rs#L250)中 `integrate_probes()` 控制探针过滤和像素历史资源，`denoiser()` 决定各路逐像素过滤。积分阶段对已启用的探针 GI 仍然需要。`--denoise off` 还可能保留表面及方向缓存、[可选采样复用](sampling.md)和显示历史。做无历史实验应分别检查每个生产者。

## 2　尺寸、投影与抖动

[协商](../../crates/engine-render-core/src/reconstruction.rs#L109)检查外部输入每边至少 16 像素、至多等于输出，原生质量要求完全相同。[相机副本](../../crates/engine-render-core/src/reconstruction.rs#L150)只调整提取到渲染侧的视图。世界流送、控制器和模拟仍用原来的时钟与视野。[主材质导数](../../crates/render-material/src/lib.rs#L262)乘横纵各自的 `输入 / 输出`，让采样细节考虑目标像素密度。几何剔除、探针数量与次级射线锥仍按各自的定义工作。

[投影序列](../../crates/engine-render-core/src/reconstruction.rs#L258)沿两个轴用基数 2 与 3 的 Halton。每轴 `j = 2 × (Halton(帧号 % 周期 + 1) − 0.5) / 该轴输入尺寸`，原生周期 8，[当前 NGX 后端](../../crates/render-ngx/src/native.rs#L335)取 32。禁用抖动时保留零值。[真正的像素位移](../../crates/engine-render-core/src/snapshot.rs#L368)为 `−j × 输入尺寸 / 2`，符号由投影矩阵中的加法位置决定。

外部超分让内部输入变小后，屏幕探针格数、代表像素数与每像素覆盖范围也会变。若想单独研究降噪，先比较原生尺寸的两种方案。若想研究同等超分比例下的光线重建，再对齐输入、输出和质量档。

## 3　原生 TAA 如何留下细线

[TaaResolvePass](../../shaders/post_taa_aces.slang#L77)每个输出像素读当前线性 HDR、运动与上一张 HDR 历史。背景 alpha 小于 0.5。重置显示历史、关 TAA 或重投影超界时不沿用旧颜色。

1. 取当前 3 × 3 邻域。每通道用 `G = max(C, 0) / (max(C, 0) + 0.17)` 压缩高动态范围，计算最小、最大、均值与标准差。按投影抖动移回像素中心，两轴权重各为 `2^(−6.75 × (采样偏移 + 相位)²)`。
2. 几何读[材质阶段的运动](surface.md)，要求预期前帧深度为正，前帧 UV 等于当前 UV 减去运动。天空把方向作为齐次 w 为零的点投影，保留镜头旋转，排除平移。通过 0～1 的全视口检查后，[五点 Catmull–Rom](../../shaders/post_taa_aces.slang#L38)读取旧颜色。
3. 用邻域极值和 `均值 ± γσ` 形成能容纳二者的颜色范围。运动时收紧，静止的细线可以放宽。一次抖动可能让整条细线错过九个采样点。[局部对比度记忆](../../shaders/post_taa_aces.slang#L166)为静止区域保留逐帧衰减的对比度，短时间放宽颜色范围。移动时记忆迅速淡出。
4. [变化判据](../../shaders/camera_response.slang#L28)把中心变化强度、邻域变化的一致性和旧颜色偏离本帧原始范围的误差结合起来。只有中心自己跳动，或者全邻域都标记变化却没有可见色差时，都不急着抛弃历史。
5. 可信的稳定细线降低当前帧权重，快速移动时提高，强变化时可以完全使用新帧。先把旧颜色夹回许可范围，在压缩空间混合，再逆映射回 HDR。逆映射前限制极端值，避免接近分母为零的区域。
6. 保存线性 HDR。alpha 改存天空或表面标志加四分之一对比度记忆。先前传入的反射变化、透射响应在当前阶段消耗，不能原样当作下一帧变化。

举例说，静止砖面上有一个高亮像素短暂消失，邻域大部分颜色没变，历史可以帮助补齐。灯牌整段移开时，中心、邻域和历史误差可以同时满足条件，快速降低残影。若旧帧本身投到了错误的墙上，调小当前帧权重只会留下更长的拖影。

[虚幻 TSR](sources.md#j1)能看见相同的 0.17 感知颜色常数。TSR 另外有速度扩张、历史缩减、可选细几何检测、独立明暗拒绝、闪烁周期与帧率调整、历史更新和分辨率选择。这里的原生 TAA 在一次同尺度计算里完成局部统计和混合。比较 TSR 时需写明所用质量档及历史分辨率，不能把本项目的 TAA、外部 SR、虚幻 TSR 当成同一算法。

## 4　外部后端拿到哪些量

[ReconstructionGuides](../../crates/render-post/src/reconstruct.rs#L42)先在输入尺寸转换各路信息，再由[外部调度](../../crates/render-post/src/reconstruct.rs#L191)把之后得到的合成 HDR 交给后端。[资源别名](../../crates/engine-runtime/src/render_systems.rs#L9)要求在大气合成复用 GBuffer 内存前读完材质。若把转换挪到最终 HDR 求值旁边，可能把光照颜色误读成底色。

| 图像 | 格式与坐标 | 生成方式与无效值 |
| --- | --- | --- |
| 场景颜色 | 线性 HDR，输入尺寸 | 含大气和已合成表面。尚未做显示曝光、Bloom 和色调映射 |
| 深度 | R32F，反向 Z | 读可见性高 32 位。无有效几何写 0 |
| 运动 | RG16F，输入像素 | 当前指向前帧，剔除投影抖动，按分量限制到半精度范围 |
| RR 漫反射反照率 | RGBA16F | 底色乘非金属比例、不透射比例和清漆通过率平方 |
| RR 镜面反照率 | RGBA16F | 分层镜面响应与清漆项。纯发光体两项反照率均为零 |
| RR 法线与粗糙度 | RGBA16F | 解码世界法线，第四分量为感知粗糙度 |
| RR 镜面距离 | R32F，米 | 取原始镜面命中元数据，距离单位 1/64 米，无命中 65504 |
| RR 漫反射距离 | R32F，米 | [方向积分](gather.md)得到有效距离倒数后还原，包含未命中方向影响，无有效值 65504 |
| RR 当前色偏好 | R16F，0～1 | 方向遮挡变化经亮度调制。无漫反射引导时为 0 |

核对[资源格式](../../crates/engine-render-core/src/reconstruction/images.rs#L53)、[生成](../../shaders/reconstruction.slang#L15)和[后端绑定](../../crates/render-ngx/src/bridge.cpp#L181)。普通 SR 与 DLAA 只需额外两张深度和速度图，RR 多六张。引导反照率描述前表面属性，着色后的光照总量在颜色图里。

### 速度的两种约定

[previousOffset](../../shaders/reconstruction_guides.slang#L3)收到的是 `当前 UV − 前帧 UV`。例如一盏灯向右移动了四个输入像素，材质输出横向 `4 / 输入宽度`，外部运动应填 −4。误用显示宽度时，超分比例越大，重投影就偏得越远。普通网格、动态骨骼簇、体素都要遵守同一约定。

缺速度时用当前世界位置和前帧矩阵求静态重投影。无几何的天空用方向，历史重置时速度归零。这个兜底无法恢复骨骼真实运动。[矩阵与时间](../../crates/render-post/src/reconstruct.rs#L199)传入无抖动投影、独立的抖动偏移和毫秒时间。取真实与游戏增量的较大者，不超过 1000 毫秒，两者皆零时给约 16.67 毫秒。显示历史重置位同时通知外部后端。

## 5　用实际图确认替换范围

[实际执行图](passes.md)中，RR 接管后移除了 `TemporalShadow`、`TemporalDirect`、`SpatialDirect`、`TemporalReflections` 和 `TaaResolvePass`，改用 `ReconstructionGuides` 与 `DlssRayReconstruction`。`Gi12Filter1/2/3`、`GiIntegrate` 和 `GiResolve` 仍在。`DenoiseAtrousPass` 仍负责合成，关闭了逐像素空间滤波。

为什么保留探针过滤？一条独立镜面射线的异常可以集中在一个像素，一个探针方向样本的异常却可能扩散到许多接收像素。若先把它直接放大成完整图像，后端很难再从像素颜色推回哪个探针的哪个方向出了问题。因此先在方向图里利用命中距离和方向历史，再将结果交给重建。

[NGX 创建](../../crates/render-ngx/src/bridge.cpp#L137)请求联合降噪、打包粗糙度、硬件深度。普通 SR 创建还声明自动曝光标志。求值使用单位运动比例、单位预曝光与曝光比例。以上只能由本项目接入代码核实，不能据此推断厂商模型内部结构。与虚幻的比较限于公开到本地源码的渲染阶段和输入组织。

## 6　怎样运行、确认与恢复

```powershell
cargo build --locked --release -p citadel-studio --features dlss
$studio = '.\target\release\citadel-studio.exe'
$view = @('--scene','afterlight','--width','1280','--height','720','--hour','20.65','--npcs','48','--particles','off','--benchmark','240')
& $studio @view --aa taa
& $studio @view --aa dlaa
& $studio @view --aa dlss --dlss-quality quality
& $studio @view --denoise rr
& $studio @view --denoise rr --aa dlss --dlss-quality quality
```

需要 Win64 MSVC、Vulkan 与对应可选 SDK、运行库和设备。[安装、目录和扩展](../modules/render-ngx.md)列出检查步骤。查看启动和基准日志的实际后端、尺寸、`evaluations` 与 `failed`。区分以下三种情况。

* [启动不可用](../../crates/engine-runtime/src/runtime.rs#L429)会改回原生尺寸和已配置的内置降噪器。仅编译成功不能证明外部求值运行过。
* [接口校验](../../crates/engine-render-core/src/reconstruction.rs#L194)先检查引导数量、图像与视图、尺寸和 mip 层级。不满足契约会报错，需要修正生产者。
* [录制时求值失败](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs#L60)会插入写后屏障，用空间采样覆盖整张目标，避免边界未写。[失败标志](../../crates/engine-render-core/src/reconstruction.rs#L246)让[后续装配](../../crates/engine-render-core/src/systems.rs#L291)恢复本地过滤策略。输入、输出仍不同大时，用空间放大且不继续施加抖动。已按失败配置搭出的帧不会倒回重新执行此前省掉的过滤。

## 并排回放

可用 Afterlight 的[比较脚本](../../scenes/afterlight/review/reconstruction.py#L42)在同一条[夜市路线](../../scenes/afterlight/cameras/market.json)生成原生 TAA、DLAA、DLSS 超分以及两种尺寸的 RR。先按上节构建带 `dlss` 的 Studio，使用一个没有同名录像的新目录。

```powershell
$review = 'target/afterlight-reconstruction'
python scenes/afterlight/review/reconstruction.py --capture --output $review
```

用浏览器打开输出目录里的 `Compare.html`。已有完整录制时去掉 `--capture` 可以重新生成页面。脚本会[核对日志与输出](../../scenes/afterlight/review/reconstruction.py#L21)，包括实际后端、固定步推进和关键帧。页面中的性能和跳变标签来自[已有测量记录](../measurements/reconstruction.csv)，不会随新录像自动重测。

先暂停看同一时刻的无损关键帧，再播放对比细线、人物边缘和门板上的亮斑。压缩视频适合检查持续性，不能代替逐像素原图。若差异与输入尺寸紧密相关，先看[法线随几何简化而改变的例子](surface.md#门板没动高光为什么会换形状)。改变输入尺寸也改变了上游采样，不能单独归因于输出端。

画面最后还需经过[相机与输出](output.md)。要复现闪烁，先锁定曝光并分别测试静态预热和真实运动。[复现与定位](validation.md)给出逐像素读回方法。

---

[← 透射与介质](transmission.md)　[↑ 光照手册](README.md)　[相机与输出 →](output.md)
