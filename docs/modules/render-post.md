# `render-post` — 重构引导、GCS Catmull-Rom TAA、自动曝光、Bloom、ACES 与 HUD 合成

- **所属层级**：Layer 3 — 去中心化渲染特性层（Image Reconstruction, Auto-Exposure, Karis Dual-Kawase Bloom, Tonemap, Debug Views & HUD）
- **Crate 路径**：`crates/render-post`
- **工作区依赖**：`engine-render-core`、`engine-rhi`、`engine-telemetry`、`engine-hud`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-post`（共编译 **10 个 Compute 着色器目标**）完成从抖动 HDR 辐射度到最终显示空间图像的全部后处理阶段：

1. **神经/时空重构引导生成（`add_reconstruction_guides`）**：在 `AsyncCompute` 上提取解耦深度、世界法线、漫反射/高光反照率（含单清漆 `f` 与 SGGX `eff_rough`）以及镜面/漫反射命中距离 6 张引导纹理，并将无效运动向量安全标记为屏外 `float2(-2.0)`。
2. **统一图像重构路由（`ImageReconstruction`）**：无缝托管原生 `10×10` LDS 分块 GCS 感知空间 5-tap Catmull-Rom TAA 或外部 `ReconstructionProvider`（如 `render-ngx` DLAA / DLSS-SR / DLSS-RR）。
3. **64 桶对数直方图自动曝光（`ExposureHistogram -> ExposureAdapt`，`AsyncCompute`）**：2×2 时间抖动采样与波前聚合 LDS 直方图统计，剔除暗/亮离群值后按非对称生理适应速率平滑推进相机曝光。
4. **6 级 Bloom**。首级按当前曝光调整阈值、软膝和亮度上限，对 5 个子区域分别执行 Karis 逆亮度加权。后续使用 `10×10` 和 `9×9` 线程组共享缓存，先 13 点降采样，再 9 点升采样。
5. **曝光归一化钳制 CAS 自适应锐化 + 风格化高饱和明暗交界线 + ACES 色调映射 + 内置 `1..=7` 实时调试视图**。
6. **显示空间 HUD 合成**。最后将快照中的有序图元叠加到显示输出，覆盖调试视图，不写入时域历史。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-post/
├── build.rs           # 10 个 Slang Compute 目标 (引导、曝光直方图/适应、Bloom 预滤/下/上采样、TAA、Tonemap、DebugView、HUD)
└── src/
    ├── lib.rs         # 原生重构、自动曝光、Tonemap 系统分发与后处理图注册
    ├── bloom.rs       # 6-Mip 曝光自适应 Karis 预滤与 Dual-Kawase Bloom 金字塔
    ├── debug_view.rs  # 7 种 Nanite/Voxel/Motion 调试视图计算 Pass
    ├── hud.rs         # 逐视口分块、按在途帧槽复用上传缓冲、录制 HudComposite
    ├── reconstruct.rs # ReconstructionGuides 异步生成、重构模式选择及外部超分插件路由
    └── pipelines.rs   # PostPipelines 10 条计算管线懒加载编译
```

- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`ExposurePush` (32 B)、`DebugViewPush` (40 B)、`BloomPush` (**48 B**，含 `camera_bda`/`exposure_bda`/`threshold`/`knee`/`blend_weight`/`firefly_cap` 零填充)、`PostPush` (64 B)、`GuidePush` (80 B)、`HudPush` (40 B)。

---

## 3. 核心算法与数学公式

后处理录制与帧内资源契约

- 所有使用相机地址的阶段均声明 `prod::View` 以及帧槽相机缓冲的 `ComputeStorageRead`。曝光直方图与适应共用视口的 272 B 缓冲，适应结束后标记跨帧输出。
- 外部重构使用 `ReconstructionGuides` 发布的 `Inputs` 类型槽，绑定 `prod::ReconstructionInputs` 并纳入黑板写入审计。外部重构输出使用 `ExternalWrite`。原生的等分辨率拷贝、时域混合和缩放统一录制为 `ComputeStorageWrite`，只有时域混合声明上一帧历史与运动矢量读取。
- `PostPush.guide_slot` 在原生 TAA 阶段提供运动矢量，在外部重构或空间缩放的色调映射阶段按需提供输入法线图。两个阶段各自绑定资源，Push Constant 仍为 64 B。
- `PostPush::bind_penumbra` 只在 `GpuStylizedParams::penumbra_enabled()` 为真时登记风格参数与反照率。原生 TAA 在 `TaaResolvePass` 中读取，关闭 TAA 以及空间或外部重构时改由 `CasBloomAcesTonemapPass` 读取。两个阶段只启用其一。`guide_slot` 在原生 TAA 中承载运动图，在外部或空间色调映射中承载输入法线。外部重构成功、求值失败当帧以及后续 `SpatialResolve` 均按最近输入像素的 `GBuf_Normal.w < -0.5` 识别天空，避免依赖提供器输出的 Alpha。空间回退对 RGB 做双线性过滤。关闭 TAA 的等分辨率原生路径使用当前颜色中的天空标记。
- [真机测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction.rs) 覆盖四种 NGX 组合、关闭风格化时的图依赖、`242×136` 到 `483×271` 空间回退的边缘颜色与材质分类，以及原生 TAA 下半像素边缘的亮度反转与两侧对比度。
- Bloom 首级和常规降采样共用目标 Mip 的写入与派发逻辑。首级从重构 HDR 读入，后续只采样前一层，升采样对目标层执行读改写。`DebugViewPass` 位于色调映射之后，只改写当前显示输出。

### 3.1 GCS 感知压缩空间 5-Tap Catmull-Rom TAA 与单帧反向抖动豁免（`shaders/post/post_taa_aces.slang`）
- **GCS 压缩感知空间与 `10×10` LDS 邻域统计**：`cs_taa` 先将 3×3 邻域（含 1 px 环绕边）载入 `10×10` LDS，所有邻域均值/标准差统计与历史混合均在有界感知压缩域内运算，解码时以 `min(g, 0.9998)` 守卫奇点防止无限辐射度溢出：
  $$\operatorname{GCS}(c) = \frac{c}{c + 0.17}, \qquad \operatorname{GCS}^{-1}(g) = \frac{0.17\,g}{1 - \min(g,\ 0.9998)}$$
- `gatherDisplayFootprint` 在同一个 3×3 邻域计算滤波色、颜色区间、均值、标准差、变化量和最大 Alpha。天空运动矢量直接用正交视空间反投影加单次 `prev_view_proj` 计算；几何边缘保留 5 点 Catmull–Rom 历史采样（零运动像素复用已载入中心历史纹素跳过 5-tap 插值），`cs_tonemap` 在非原生重构路径（`enable_taa == 2`）跳过 `10×10` LDS 填充与屏障。运动时同时受颜色区间与方差盒限制，静止细线将裁剪系数从 1.25 放宽到最多 2.25。
- 历史 Alpha 记录 32 个表面桶、4 种状态和 64 档对比度。同桶出现孤立亮度偏移时，`deferDisplayClamp` 延迟一次裁剪，期间按延迟权重把局部反射响应从 `r` 混合到 `r²`。同方向持续变化、完全变化、非抖动和运动像素保留及时响应。
- 静止镜头下的采样抖动可能使像素中心在不同表面间切换。第一次换桶仍按遮挡变化处理。仅在有效表面连续换桶时，`displayCoverage` 才放宽裁剪并积累子像素覆盖率。每帧移动小于 0.01 像素时权重为 1，在 0.09 像素处降为 0。失效标记和天空不参加换桶判断。
- 当 9 个采样均为没有点光源标记的天空时，叠加的透明粒子没有几何运动矢量。此时禁止静止细线的历史放宽和跨帧对比度余量。`resolveChange` 按历史色与当前滤波色的最大通道差调整当前帧权重，感知空间差值从 0.035 到 0.21 平滑过渡。即使移动的叶片仍在相邻像素内，也能清除原位置的残影。恒星、日月盘与计算着色器生成的环境亮点在天空上写入 0.25，覆盖到任一采样后保留细节历史。几何表面的标记仍从 1 起，不受影响。邻域接触几何体时，快速响应需要中心的反射变化标记和邻域支持。在抖动帧，静止细线与近期高对比细节还会抑制快速响应，避免单次反射命中重置整个历史。无抖动时保留整片反射移走和返回的首帧响应。该策略只作用于原生 TAA。

### 3.2 64 桶截尾对数自动曝光（`shaders/post/auto_exposure.slang`）
半分辨率统计 $[-12, +12]\text{ EV}$ 共 24 档对数亮度直方图，切除最暗 $10\%$ 与最亮 $5\%$ 极端像素后计算加权对数均值 $E_{\text{target}}$，按非对称人眼暗/明适应速率推进：
$$E_{t} = E_{\text{target}} + (E_{t-1} - E_{\text{target}})\exp(-k\,\Delta t), \qquad k = \begin{cases} 1.8, & \text{变亮} \\ 2.6, & \text{变暗} \end{cases}$$

### 3.3 曝光自适应 5 象限 Karis Bloom、LDS Tonemap 与风格化高饱和半影
- **曝光自适应 5 象限独立 Karis 加权与 LDS 预载**：`BloomPrefilterDownMip0` 显式声明读取 `prod::Exposure::NAME` 并与 `cs_tonemap` 共享 `lighting_exposure.slang::resolvedExposureEv`（读取本帧 `ExposureAdapt` 已更新的 `stamp == frame + 1` 自适应 EV），先按曝光空间缩放自适应阈值、软膝与保色相萤火虫上限，再将 13-tap 采样拆为 5 个重叠 $2\times 2$ 象限独立乘上逆亮度权重 $w_k = \frac{1}{1 + Y_k}$ 合成；上下采样阶段采用 `10×10` / `9×9` LDS 瓦片预载减少纹素重复读取。
- **原生 CAS 和风格化半影**。`gradePenumbra` 按场景线性亮度与反照率亮度之比定位明暗交界，`SHADING_EMITTER` 使用单位反照率。原生 TAA 模式在读取当前 HDR 时同时从该位置读取 `GBuf_Albedo`，先按材质调色，再计算 3×3 统计量、历史钳制和时间混合。相机切换或历史无效的首帧也走同一颜色变换，历史颜色本身不会被再次处理。此模式下测光和 Bloom 接收调色后的图像。`cs_tonemap` 对原生几何做 5 点 CAS，随后合成 Bloom，应用曝光和 ACES，输出 sRGB。`DebugViewPass` 仅在调试视图 `1..=7` 内派发。

### 3.4 最终显示空间的 HUD

`CasBloomAcesTonemapPass` 完成后，`Tonemap` 系统依次尝试录制 `DebugViewPass` 和 `HudComposite`。这两项都可单独跳过。合成在呈现和回读之前完成，因此窗口、截图与离屏输出可以使用同一份 HUD。

1. [hud.rs](../../crates/render-post/src/hud.rs) 从 `RenderSnapshot.extensions` 读取 [`HudFrame`](engine-hud.md)。缺少列表或列表为空时直接返回。按最终显示宽高生成稀疏的 16×16 像素分块，若全部被裁掉则不上传、不派发。
2. 每个视口按在途帧槽复用可映射的 `HudDisplayList`。宿主等待对应槽位后才覆盖其内容。容量不足时按二次幂增长，最小 4 KiB。缓冲连续存放每项 32 B 的图元、每项 16 B 的分块和每项 4 B 的图元索引。`HudPush` 前 24 B 传递三段设备地址，后 16 B 依次传递 LDR 存储槽、宽、高和分块数。
3. `HudComposite` 以 `Graphics` 队列上的计算任务读取上传缓冲，对 `ldr_output` 声明 `ComputeStorageReadWrite`。[hud.slang](../../shaders/post/hud.slang) 用 `linearGroup` 还原二维派发中的分块编号并裁掉多余工作组和边缘像素。每个像素只由一个线程按索引顺序处理，每次使用源透明度混合已映射到显示空间的 RGB，最后只写回命中图元的像素。
4. [真机测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/hud.rs) 用 321×185 的输出验证空列表、调试视图顺序、字形高位、跨帧共享以及右下角红底半透明蓝色像素的结果 `[127, 0, 128, 255]`。

---

## 4. 相关文档

- NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生重构插件：[render-ngx.md](render-ngx.md)
- ISO 12232 EV100 物理曝光基准：[engine-render-core.md](engine-render-core.md)
