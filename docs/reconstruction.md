# 图像重建、DLSS 与光线重建

[渲染主线](rendering.md) · [后处理](modules/render-post.md) · [降噪](modules/render-denoise.md) · [NGX 模块](modules/render-ngx.md) · [实测数据](measurements/reconstruction.csv)

## 三个问题

**哪里有光**由 [MegaLights](direct-lighting.md)、[GI](world-cache.md)、阴影与反射决定。屏幕空间命中、表面 World Cache、方向 Radiance Cache 和自适应探针仍在间接光系统内部。重建从这些系统产生的采样结果开始，不增加几何求交，也不修改选灯分布。

**怎样消掉随机采样的噪声**有两条路径。默认运行各信号自己的时间滤波。选择 RR 时，让它同时看到带噪 HDR、当前表面的材质、法线、粗糙度、运动和反射距离。RR 在输出图像的同时做抗锯齿，可以用原生或较低的输入分辨率。

**输出多少像素**由窗口或捕获尺寸决定。普通 TAA 与 DLAA 都按输出尺寸着色。DLSS Super Resolution 和低分辨率 RR 根据设备查询的输入尺寸构建场景目标。每个游戏帧都只产生一张输出，未接入帧生成。默认保持引擎自己的 TAA 和分路降噪，体积雾与云层默认关闭。

## 在 Windows 上复现

先满足 [基础构建条件](../README.md#在-windows-上运行)，设置包含 Vulkan 头文件的 `VULKAN_SDK`。SDK 桥目前面向 Win64 MSVC。先阅读 [NVIDIA SDK 许可](https://github.com/NVIDIA/DLSS/blob/9981c6350dc58c0ce21f024fd65e31e851c31689/LICENSE.txt)。[安装脚本](../crates/render-ngx/setup.ps1)固定 [NVIDIA DLSS SDK v310.9.16](https://github.com/NVIDIA/DLSS/releases/tag/v310.9.16)，只在显式运行时获取头文件、两个 CRT 链接版本的静态库和 SR、RR 运行库，校验提交、文件哈希与运行库签名。已有的其他版本不会被覆盖。引擎仓库不包含 SDK 文件。

```powershell
.\crates\render-ngx\setup.ps1
cargo build --locked --release -p citadel-studio --features dlss
$studio = ".\target\release\citadel-studio.exe"
$city = @("--scene","afterlight","--width","1920","--height","1080","--npcs","48","--hour","20.65","--particles","off")
& $studio @city --aa taa
& $studio @city --aa dlaa
& $studio @city --aa dlss --dlss-quality quality
& $studio @city --denoise rr
& $studio @city --denoise rr --aa dlss --dlss-quality quality
```

每条命令启动一次独立视图。手动安装可以设置 `NGX_SDK_ROOT` 指向 SDK 根目录。默认目录为 `target/ngx-sdk`，执行 `cargo clean` 会清理这里。运行库查找顺序为显式指定的绝对目录 `NGX_RUNTIME_DIR`、程序所在目录、开发用 SDK 下的 `lib/Windows_x86_64/rel`。SR 和 DLAA 使用 `nvngx_dlss.dll`，RR 使用 `nvngx_dlssd.dll`。发布时按上游许可和分发要求准备运行库。交付构建不需要指向开发者的源码目录。

| 设置 | 输入尺寸 | 逐像素阴影、直接光、反射 | 最终图像重建 |
| --- | --- | --- | --- |
| 默认或 `--aa taa` | 输出尺寸 | 引擎分路滤波 | TAA |
| `--aa dlaa` | 输出尺寸 | 引擎分路滤波 | DLAA |
| `--aa dlss` | 设备查询的质量档尺寸 | 引擎分路滤波 | DLSS Super Resolution |
| `--denoise rr`，可加 `--aa dlaa` | 输出尺寸 | RR | 单次 RR 求值 |
| `--denoise rr --aa dlss` | 设备查询的质量档尺寸 | RR | 单次 RR 求值并超分 |

- `--dlss-quality` 可选 `quality`、`balanced`、`performance`、`ultra-performance`。单独指定会启用超分。`--aa dlss` 默认质量档。
- `--aa taa` 与 RR 或超分档冲突，`--aa dlaa` 与超分档冲突。解析参数时直接报错，不会串联两次时域抗锯齿。
- `--denoise temporal` 可配合 TAA、DLAA 或 SR。`--denoise off` 用于对照，同时旁路 GI 探针滤波与像素历史。世界缓存仍由 `--radiance-cache` 控制。
- 启动时按设备和视图选定一种后端。改变尺寸或更换提供者需要重新建立对应的视图资源。这里没有逐帧切换模型或动态分辨率控制。

## 一帧中的位置

```text
场景、世界流送、动画及物理
         ↓  RenderSnapshot
    主视图输入尺寸
         ↓
可见性、材质、运动向量 → 阴影、直接光、GI、反射与透射
         │                        │
         └───────→ ReconstructionGuides
                                  ↓
                         大气与粒子合成 HDR
                                  ↓
              ImageReconstruction 只选一个实现
        TaaResolvePass / Dlaa / DlssSuperResolution / DlssRayReconstruction
                                  ↓
                        输出尺寸 ResolvedHdr
                                  ↓
                 计量、曝光适应、Bloom、色调映射
                                  ↓
                    LDR、交换链或离屏回读
```

逻辑系统用 [RenderSystemGraph](../crates/engine-render-core/src/systems.rs) 表达依赖。具体 GPU 工作是 [图像重建系统](../crates/render-post/src/reconstruct.rs) 录制的转换计算和外部命令。`ReconstructionGuides` 依赖材质、速度、反射信号和探针重建结果，必须早于大气合成。原因是 GBuffer 基色与 HDR 复用了内存，延后提取会把已经写入的光照当成材质。[默认管线](../crates/engine-runtime/src/render_systems.rs) 用 `GBuffer → Atmosphere` 声明这一组图像的生命周期，后来添加的读取者也受约束。[重建接口](../crates/engine-render-core/src/reconstruction.rs)通过 `dispatch` 一起封装外部求值和原生回退。只有外部后端才分配引导图。SR 与 DLAA 只需要深度、速度，RR 再加六张图。

世界仍以用户镜头、显示视野和时间运行。提取快照时复制相机，把副本宽高改为协商的输入尺寸。原生 TAA 保留既有 8 相位采样，每种外部实现通过 `jitter_phases()` 指定采样周期。NGX 按输入尺寸生成 32 相位 Halton 序列，纯空间算法可返回零。显式零抖动仍为零，方便固定条件测试。主视图材质把两个方向的导数各乘相应的 `input / output`，使小贴图和虚拟贴图按显示像素选择细节。VT 的驻留压力、阴影透明度覆盖、几何裁剪和次级射线锥各自独立。

显示端使用自己的历史、Bloom 和读回尺寸。亮度直方图和适应只处理重建后的线性 HDR。外部重建时关闭引擎二次锐化。最终颜色在色调映射阶段才变为显示颜色，UI 不写入时域历史。

## 输入契约

[核心接口](../crates/engine-render-core/src/reconstruction.rs)传递引擎资源和数值约定。[引导图计算](../shaders/reconstruction.slang)处理压缩的 GBuffer 和可见性字。[Vulkan SR 接口](https://github.com/NVIDIA/DLSS/blob/9981c6350dc58c0ce21f024fd65e31e851c31689/include/nvsdk_ngx_helpers_vk.h)和 [RR 接口](https://github.com/NVIDIA/DLSS/blob/9981c6350dc58c0ce21f024fd65e31e851c31689/include/nvsdk_ngx_helpers_dlssd_vk.h)只出现在 NGX 模块。

| 输入 | 格式和单位 | 生成方式与验证重点 |
| --- | --- | --- |
| 颜色、输出 | RGBA16F，线性 HDR | 第一张按输入尺寸，第二张按输出尺寸。计量和色调映射在输出之后。 |
| 深度 | R32F，反向 Z | `vis64` 高 32 位的浮点设备深度。远处和天空为 0，近处接近 1。 |
| 运动 | RG16F，输入像素 | 引擎存当前减前一帧的无抖动 UV 差，提供者需要从当前找上一帧。先取反，再乘输入宽高。 |
| 抖动 | 两个浮点数，输入像素 | 传入顶点投影位移，右和下为正。`clip.w = -view.z`，所以两轴都是 `-jitter_ndc × input / 2`。 |
| RR 漫反射 | RGBA16F | 基色减去金属、透射和清漆造成的非漫反射部分。纯自发光表面不把辐射值当反照率。 |
| RR 镜面反射 | RGBA16F | 复用分层材质、视角、粗糙度和 BRDF 积分表估计镜面反射率。 |
| RR 法线与粗糙度 | RGBA16F | 世界空间着色法线在 RGB，粗糙度在 A，避免把八面体编码直接交给外部实现。 |
| RR 镜面距离 | R32F，米 | 从未做时间滤波的反射样本解包，低 16 位除以 64。没有有效命中时写 65504。 |
| RR 漫反射距离 | R32F，米 | 各有效方向格保留最近命中，用投影面积计算倒距离均值，插值后再取倒数。纯天空和无信号为 65504。 |
| RR 遮挡变化 | R16F，0 到 1 | 动态遮挡和方向距离跳变经过面积归一，再用当前反弹亮度调制。没有可比较历史时为 0。 |
| RR 矩阵 | 两个 4×4 矩阵 | 相机相对的世界到视图、无抖动反向 Z 投影。glam 列主序列向量的内存可直接解释成行主序行向量的转置。 |

例如 1280×720 输入中某一点向右移动 8 像素，材质运动向量的 X 为 `8/1280`，交给后端的是 `−8`。输出即便为 1920×1080，运动仍然为 `−8`。普通网格、NDAG 簇、蒙皮和体素共用 [surfaceMotion](../shaders/material_resolve.slang)。有对应姿态时使用实际前一显示帧的骨骼和实例变换。缺乏速度时，几何用前帧矩阵作静态重投影，天空使用齐次方向去掉相机平移。切镜或历史失效时速度清零并通知后端重置。

参考 [NVIDIA 的 RR 引导图说明](https://github.com/NVIDIA-RTX/Streamline/blob/main/docs/ProgrammingGuideDLSS_RR.md)，本次采用法线、粗糙度、两类命中距离、当前帧颜色偏好掩码和相机矩阵组合。`DiffuseSignal` 仅在 RR 需要时生成。关闭 GI 仍会填入安全的远距离与零变化，关闭反射也不需要分配一套空的反射历史。引擎没有输出独立镜面运动向量，反射物自身运动、透明物体遮挡、粒子和复杂二次折射仍是近似。未提供单独的雾、粒子或景深引导层。文中的固定机位指标不能代替这些边界测试。

## 为什么 RR 仍保留 GI 积分

一条漫反射探针射线会影响一片接收面。若直接把稀疏探针结果插值后交给最终重建，整片像素会一起变亮或变暗。网络只能看到这一帧的颜色和表面，无法得知这个变化来自上游某一个低频探针。

在 960×540、夜市、固定曝光、冻结模拟和零抖动的同一组控制实验里，先用同一 RR 模型比较。禁用 GI 后，单测直接光和反射分别有 76、57 个像素超过 8/255。恢复 GI 但关闭探针滤波和历史时有 115,759 个。仅恢复空间滤波后仍有 76,296 个。保留当时的 `Gi12Filter1/2`（当前已扩为三轮方向滤波）和 `Gi12Resolve` 的历史积分后降至 66 个。这个对照用于选择数据交接位置，后续还更换了 RR 预设和主材质采样范围，最终数据另列。

因此 `RenderConfig::integrate_probes` 决定是否重建稀疏辐照度场，`denoiser()` 决定逐像素信号归谁处理。RR 路径仍保留 `DenoiseAtrousPass` 的颜色合成分支，跳过它的空间滤波，也跳过 `TemporalShadow`、`TemporalDirect`、`SpatialDirect`、`TemporalReflections` 和 TAA。屏幕追踪、World Cache、Radiance Cache 和可见灯光提示的历史仍由各自系统维护。

## 验证与排查

默认的 CPU 测试不要求 NGX。真实硬件用例会断言提供者名称和成功次数，缺 SDK、驱动不支持或已经回退都不能作为成功。先按前面的命令构建带 SDK 的 Studio，再在有 Afterlight 资产和 Vulkan 开发工具的环境运行。

```powershell
$env:VK_INSTANCE_LAYERS = "VK_LAYER_KHRONOS_validation"
$env:VK_LAYER_VALIDATE_SYNC = "1"
cargo test --locked -p engine-render-core optical_shader_contracts -- --ignored
cargo test --locked -p render-ngx --features sdk -- --ignored --test-threads=1
cargo test --locked --release -p citadel-studio --features dlss optics::reconstruction -- --ignored --nocapture --test-threads=1
& $studio @city --aa dlss --denoise rr --system-graphs target/rr-graph --graph-frame 12 --validate-resources
```

计时请在没有启用验证层的终端中运行。保留相同的资产、镜头、帧数和光照。每次只更换一组模式开关。

```powershell
& $studio @city --aa dlss --denoise rr --benchmark 1200
& $studio @city --aa dlss --denoise rr --benchmark 1200 --gpu-profile target/rr-gpu.csv
& $studio --scene afterlight --width 1920 --height 1080 --hour 20.65 --npcs 0 --particles off --exposure fixed 0 --aa dlss --denoise rr --flicker-audit target/rr-audit
```

1. 先看日志的 `[Reconstruction]` 和系统图 `metadata.reconstruction`，核对实际后端、输入尺寸、采样周期和求值次数。启动时工厂不可用或扩展发现、初始化失败，会记录原因并用原生尺寸、TAA 和配置的降噪器运行。此时不能将统计值归入 DLSS。
2. 在 `render.json` 检查 `gpu.nodes` 和 `rhi`。SR 与 DLAA 各有一个具体的外部 Pass，RR 只有 `DlssRayReconstruction`，不再出现额外 SR 或 TAA。`ReconstructionGuides` 与外部求值分别计时。统计区间应显示 `evaluations=1200/1200` 和 `failed=false`。这只验证命令录制，还需检查同步层、回读和画面。
3. 若求值在 RHI 录制中失败，立即用备用计算管线覆盖整个显示图像，避免沿用陈旧边缘。下一个读取到失败标记的渲染图恢复内置降噪，不再提交外部求值。等尺寸恢复 TAA。较小输入保持已分配尺寸，停止投影抖动并空间放大，重新创建视图才恢复原生分辨率着色。已排队的帧同样有备用输出。该处理不能恢复设备丢失。
4. `held_no_jitter`、`held_jitter`、`steady_jitter` 使用相同的夜市机位，冻结模拟，预热 32 帧，读取 16 帧。分别对应不抖动、读回时才启用抖动、预热时就启用抖动。`market` 固定镜头但继续推进场景，零抖动预热 8 帧后带抖动采样。`steady_motion` 也推进场景，从预热的第一帧就启用抖动，预热 32 帧再测量。这两组所处的模拟时刻不同。不要把这些条件混成一个平均值。
5. [检测器](../apps/citadel-studio/src/capture.rs)对连续两次方向相反的亮度变化取较小幅度，再取 16 帧中的最大值。统计超过 8/255 和 22/255 的像素数。它能发现明暗往复，对长期偏色、丢失细节、拖影和单向亮度漂移不敏感。观察反射遮挡、行人边缘和细灯带时需同时查看运动画面。

## 反射闪烁的定位与代价

夜市右下角的湿地面在静止镜头下会突然反出大片霓虹。为避免把它归因于某种重建器，先固定 1920×1080 输出、EV 0、零 NPC 和已预热的抖动序列，再单独改变上游信号。在 RR 质量档中，原始版本有 1,985 个像素超过 22/255。改为逐灯计算、仅环境间接光或关闭透射后依次仍有 2,001、2,029、1,997 个。仅用屏幕反射有 2,041 个，关闭反射则为 0。

进一步保留反射距离、移除反射颜色，严重波动只剩 3 个像素。反过来只清除距离，保留原有颜色，仍有 1,672 个。问题集中在反射锥对高亮细线的取样。[通用修复](modules/render-effects.md#湿地面的反射为什么会闪)只调整已有五个样本的权重，保留均匀高光、实际命中以及黑色遮挡。

| 同一固定机位，持续投影抖动 | 原始五点加权，超过 22/255 | 按线性亮度调整权重后，超过 22/255 |
| --- | ---: | ---: |
| TAA | 99 | 48 |
| DLSS 质量 | 291 | 232 |
| RR 质量 | 1,985 | 5 |
| DLAA | 252 | 237 |
| RR 原生 | 1,600 | 62 |

为检查是否丢掉了反射，同机位另外渲染原生 TAA 3840×2160 静帧，按每 2×2 像素求 RGB 平均作为对照。取左上角坐标为 (1730, 990) 的右下方 190×90 区域，RR 质量档第 9 张测量帧的 8 位颜色与该对照的平均绝对通道差从 8.17 降到 2.92。然而 RGB 均值超过 172 的像素数从 206 降到了 0，对照还有 21 个。极细的亮反射有变暗风险。这张 4K 图也使用了引擎的屏幕追踪与时间滤波，只适合作相对参考。

## 1080p 实测

Windows、Ryzen 7 9700X、RTX 5070 12 GB、驱动 621.47、Release，Afterlight 默认相机路线，固定 20.65 时，48 个 NPC，关闭粒子，雾和云保持默认关闭。每个进程预热 10 帧并等待队列完成，再测 1,200 帧。第一轮从表格第一行顺序执行，第二轮倒序执行。两轮都没有 GPU 时间戳、流送报表、图像读回和视频编码。平均列取两轮记录的每帧时间的算术平均，原始计时精度为 0.01 ms。

| 模式 | 内部着色 | 正序 ms | 逆序 ms | 平均 ms | 换算 FPS |
| --- | --- | ---: | ---: | ---: | ---: |
| TAA | 1920×1080 | 13.01 | 13.02 | 13.015 | 76.8 |
| DLSS 质量 | 1280×720 | 8.83 | 8.72 | 8.775 | 114.0 |
| RR 质量 | 1280×720 | 10.21 | 10.22 | 10.215 | 97.9 |
| DLAA | 1920×1080 | 13.64 | 13.68 | 13.660 | 73.2 |
| RR 原生 | 1920×1080 | 17.77 | 17.78 | 17.775 | 56.3 |

另开一轮独立 GPU 时间戳，并开启内存与流送报告。这轮只用于解释成本，区间包含屏障。下表单位为 ms。本表采集时直接光为 `MegaLightsDirect`，新版直接光还应加上[生成、可见性与提示过滤](direct-lighting.md)的耗时，探针仅计当时的 `Gi12TraceProbes`，后续的[方向图集版本](directional-probes.md)另有 `GiTraceBounces`，应将两次追踪相加，反射仅计 `HybridReflections`，信号滤波列为阴影、直接光、反射三个时域 Pass 之和。GPU 队列之间存在重叠，整帧时间看上表。

| 模式 | 直接光 | 探针追踪 | 反射 | 信号滤波 | 引导图 | 重建均值 | 重建 P95 |
| --- | ---: | ---: | ---: | ---: | ---: | ---: | ---: |
| TAA | 1.4734 | 1.2582 | 2.4830 | 0.5014 | 0 | 0.1258 | 0.1209 |
| DLSS 质量 | 0.6775 | 0.6412 | 1.1022 | 0.2088 | 0.0304 | 0.7076 | 0.9594 |
| RR 质量 | 0.6507 | 0.6435 | 1.1290 | 0 | 0.0704 | 2.4615 | 2.7073 |
| DLAA | 1.4724 | 1.2566 | 2.4638 | 0.4996 | 0.0665 | 0.7435 | 1.0050 |
| RR 原生 | 1.4380 | 1.2536 | 2.4844 | 0 | 0.1932 | 5.3191 | 5.6646 |

在这条路线中，质量档只着色 44.4% 的输出像素。局部光、GI 探针和反射追踪节省的时间足够承担超分和光线重建。DLSS 质量与 RR 质量的平均整帧时间分别降低约 32.6% 和 21.5%。原生 RR 省掉了逐像素时间滤波，但神经网络本身耗时更高，整帧增加约 36.6%。这些数字只代表本机、本路线与这个驱动版本。

### 固定相机的画面稳定性

另起进程，固定 EV 0、零 NPC，保留场景的材质和植被，表中每格为超过 8/255 与 22/255 的像素数，分母为 2,073,600。三个冻结组、两个推进组的预热和读回定义见[验证与排查](#验证与排查)。下表为独立复测，前面的反射消融另有一轮数据。GPU 并发更新、样本相位与时间历史会带来小幅波动。

| 模式 | 冻结，无抖动 | 冻结，读回时开启 | 冻结，持续抖动 | 推进，短预热后开启 | 推进，持续抖动 |
| --- | ---: | ---: | ---: | ---: | ---: |
| TAA | 8 / 7 | 124 / 33 | 155 / 48 | 4,953 / 620 | 137 / 48 |
| DLSS 质量 | 417 / 82 | 33,244 / 4,653 | 4,095 / 237 | 72,045 / 12,387 | 5,047 / 205 |
| RR 质量 | 22 / 0 | 734 / 32 | 33 / 2 | 20,513 / 3,849 | 361 / 32 |
| DLAA | 147 / 36 | 8,460 / 671 | 3,856 / 234 | 53,449 / 8,921 | 2,056 / 103 |
| RR 原生 | 6 / 1 | 213 / 18 | 89 / 60 | 19,895 / 3,461 | 229 / 12 |

- **看性能**可以先试 DLSS 质量档。本机节省的整帧时间最多，地面反射和招牌边缘仍有波动。
- **看反射和降噪**可以先试 RR 质量档。持续抖动时强波动较少，刚开启抖动时仍可能闪。场景运行且充分预热的对照中，强波动像素少于 TAA，轻微波动像素多于 TAA。
- **比较原生尺寸**可固定相同曝光分别运行 TAA、DLAA 和原生 RR。不同模式处理运动细节、积累速度和高光的方式不同，显卡性能、场景与驱动也会改变取舍。默认保留 TAA。

[完整 CSV](measurements/reconstruction.csv)还给出 960×540 对照、峰值和重建 P50、P95、P99。`sweep1/2` 对应正序和逆序，`iso` 对应开启分析的独立运行，`pre/post_reflection_filter` 对应反射锥改动前后单独采集的固定机位。`--shots` 与录像在抖动中等待流送稳定，最少 40 帧后以当前后端的完整周期为候选帧，连续 8 帧稳定才提前结束。超过 304 帧会取最后一帧并报告是否收敛。时间步进、丢帧、遮挡与运动模糊不能由静帧或这张统计表完全反映。

### 并排回放

安装 SDK 并完成上述 Release 构建后，在仓库根目录运行以下命令。录制会依次启动五个独立进程。输出目录已包含同名素材时，用 `--output` 选择一个新目录。已有录像、关键帧和日志时，省略 `--capture` 就能重新生成页面。

```powershell
python scenes/afterlight/review/reconstruction.py --capture
Start-Process target/afterlight-reconstruction/Compare.html
```

[比较脚本](../scenes/afterlight/review/reconstruction.py)固定[夜市镜头](../scenes/afterlight/cameras/market.json)、20.65 时、EV 0、48 名机器人，关闭粒子。每组输出 1920×1080 的 300 帧录像和 7 张无损关键帧，检查实际后端和 600 个固定模拟步。两侧可以独立选模式，移动分隔线或暂停逐帧比较。播放中两个解码器可能相差约一帧，检查光斑时优先暂停并切换到相应的 PNG。视频压缩也会改变局部细节。页面上的耗时与波动计数来自上面的[独立测量](measurements/reconstruction.csv)，录像耗时包含读回和编码。

另用 [courier 跟拍](../scenes/afterlight/cameras/courier.json)录制 210 帧。TAA、RR 质量档的全屏亮度和暗像素突变检测均为 0 次，DLSS 质量档触发 2 次。全屏统计会漏掉面积小的明暗跳变，查看金属面、细灯条和 NPC 遮挡时仍需局部比较。

### 辨别几何切换引起的亮斑

夜市镜头进入诊所门前时，右门板上原有一块三角形青色高光。播放第 168 帧和第 169 帧时对比窗下右上角。使用质量档时，内部高度 720 使门板在这里从第 2 层切换到第 1 层。原生 1080p 在这两帧都已使用较细的几何。关闭反射，改用 `--gi ibl --direct clustered --local-shadows off --shadows off --denoise off`，在原问题位置仍能复现。

从可见性缓冲定位到 `StationDoors/Shade` 的粗簇 14、第 78 号三角形。离线烘焙把源顶点 238 替换成 242，位置相差约 12 mm，局部法线却从 `(0,0,1)` 变成 `(0,0.447,0.894)`。投影到门板的插值法线朝上偏了约 14°。粗糙度 0.18 的金属面就会把门楣下的蓝光反射到镜头。着色时读到的材质、金属度和粗糙度都没有切换。整个网格只有一个常驻页，磁盘换页也没有参与这次跳变。

[端点约束](modules/engine-assets.md#分清导出文件的用途)生效后，门板仍有 600 个源三角形、3 级细节、15 个簇和一个常驻页，三个层级的平面法线一致。场景 374 份 NDAG 的常驻根页由 1,115 增至 1,122，流送页由 2,055 降至 2,054，当前版本归档合计从 290,881,852 字节变为 290,793,236 字节。旧缓存可以保留，不计入这组数字。

| 质量档 | 修复前第 168 → 169 帧的蓝通道 | 修复后同两帧 |
| --- | ---: | ---: |
| DLSS | 210.6 → 71.3 | 67.5 → 68.1 |
| RR | 207.4 → 76.9 | 76.4 → 76.7 |

取 [Blender 门板](../scenes/afterlight/blender/market.py)的局部范围 `x ∈ [1.86,2.02]`、`y = -0.101`、`z ∈ [2.44,2.58]`，以 10×12 个样本投影到未抖动的相机坐标。表中为双线性读取同镜头 H.264 解码结果的 8 位蓝通道均值，含视频压缩误差。该实验只覆盖门板上随几何层级切换的三角形高光。地面反射、护栏与移动物体需要分别测量。离线回归可运行 `cargo test --locked -p engine-assets a_short_bevel`，分别检查簇简化与有位移限制的代理简化。
