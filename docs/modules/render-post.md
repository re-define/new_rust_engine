# `render-post` — 图像重构、曝光、色调映射与 HUD

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-post`
- **实现入口**　[reconstruct.rs](../../crates/render-post/src/reconstruct.rs) · [bloom.rs](../../crates/render-post/src/bloom.rs) · [hud.rs](../../crates/render-post/src/hud.rs) · [debug_view.rs](../../crates/render-post/src/debug_view.rs)

## 职责与边界

后处理接收场景 HDR 与运动、深度等引导信号，输出适合显示或回读的最终图像。场景提供 HUD 数据，重构提供者管理自己的设备资源。

- **工作区依赖**　`engine-render-core`、`engine-rhi`、`engine-telemetry`、`engine-hud`（构建依赖 `engine-shader-build`；依赖边界见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

每帧确定输入与输出尺寸，准备重构所需的历史和引导，之后处理曝光、泛光与输出变换。HUD 按输出像素叠加。切镜、尺寸变化或外部重构失败时要重置相关历史并完成当帧输出。

### 协作模块与运行条件

`render-post`（共 **10 个 Compute 着色器目标**）完成从抖动 HDR 辐射度到最终显示空间图像的后处理管线：

1. **重构引导生成（`add_reconstruction_guides`）**　在 `AsyncCompute` 上提取深度、世界法线、漫反射/高光反照率（含单清漆 `f` 与 SGGX `eff_rough`）及镜面/漫反射命中距离 6 张引导纹理，并将无效运动向量标记为屏外 `float2(-2.0)`。
2. **统一图像重构路由（`ImageReconstruction`）**　托管原生 `10×10` LDS 分块 GCS 感知空间 5-tap Catmull-Rom TAA 或外部 `ReconstructionProvider`（如 `render-ngx` DLAA / DLSS-SR / DLSS-RR）。
3. **64 桶对数直方图自动曝光（`ExposureHistogram -> ExposureAdapt`，`AsyncCompute`）**　2×2 时间抖动采样与波前聚合 LDS 直方图统计，剔除暗/亮离群值后按非对称生理适应速率推进相机曝光。
4. **6 级曝光自适应 Karis Dual-Kawase Bloom**　首级按当前曝光缩放阈值、软膝与保色相萤火虫上限，对 5 个子区域分别执行 Karis 逆亮度加权；后续采用 `10×10` / `9×9` LDS 瓦片完成 13-tap 降采样与 9-tap 升采样。
5. **CAS 自适应锐化 + 风格化半影 + ACES 色调映射 + `1..=7` 实时调试视图**。
6. **显示空间 HUD 合成**　在色调映射与调试视图之后叠加有序图元，不写入时域历史。

### 计算方法与适用条件

#### GCS 感知压缩空间 5-Tap Catmull-Rom TAA 与单帧抖动保护（`shaders/post/post_taa_aces.slang`）
- **GCS 压缩感知空间与 `10×10` LDS 邻域统计**　`cs_taa` 先将 3×3 邻域（含 1 px 环绕边）载入 `10×10` LDS，邻域统计与历史混合在有界感知域内进行，解码以 `min(g, 0.9998)` 守卫奇点：
  $$\operatorname{GCS}(c) = \frac{c}{c + 0.17}, \qquad \operatorname{GCS}^{-1}(g) = \frac{0.17\,g}{1 - \min(g,\ 0.9998)}$$
- `gatherDisplayFootprint` 在同一 3×3 邻域计算滤波色、颜色区间、均值、标准差、变化量与最大 Alpha。天空运动矢量由正交视空间反投影与单次 `prev_view_proj` 求得；几何边缘执行 5-tap Catmull-Rom 历史采样（零运动像素复用已载入中心纹素），`cs_tonemap` 在非原生重构（`enable_taa == 2`）跳过 `10×10` LDS 填充与屏障。运动像素同时受颜色区间与方差盒约束，静止细线将裁剪系数从 `1.25` 放宽至最多 `2.25`。
- **历史 Alpha 编码与防闪烁门控**　历史 Alpha 编码 32 个表面桶、4 种状态与 64 档对比度（位布局见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。同桶孤立亮度偏移由 `deferDisplayClamp` 延迟一次裁剪并按延迟权重将局部反射响应从 `r` 混合至 `r²`。静止镜头下仅在有效表面连续换桶时，`displayCoverage` 放宽裁剪并积累子像素覆盖率（每帧移动 `< 0.01 px` 权重为 1、`0.09 px` 降为 0，失效标记与天空不参与）。
- **纯天空透明粒子残影消除**　当 3×3 全为无点光源标记的普通天空时，关闭静止细线历史放宽与跨帧对比度余量，`resolveChange` 按历史色与当前滤波色最大通道感知差（`0.035..0.21`）平滑提高当前帧权重。星点、日月盘与环境亮点写入 `0.25` 以保护细节历史。邻域接触几何时，快速响应需中心反射变化标记与邻域支持，抖动帧的静止细线与高对比细节抑制单次反射命中重置历史，无抖动帧保留整片反射切变的首帧响应。

#### 64 桶截尾对数自动曝光（`shaders/post/auto_exposure.slang`）
半分辨率统计 $[-12, +12]\text{ EV}$ 共 24 档对数亮度直方图，切除最暗 $10\%$ 与最亮 $5\%$ 极端像素后计算加权对数均值 $E_{\text{target}}$，按非对称暗/明适应速率推进：
$$E_{t} = E_{\text{target}} + (E_{t-1} - E_{\text{target}})\exp(-k\,\Delta t), \qquad k = \begin{cases} 1.8, & \text{变亮} \\ 2.6, & \text{变暗} \end{cases}$$

#### 曝光自适应 5 象限 Karis Bloom、CAS 与风格化半影
- **Bloom**　`BloomPrefilterDownMip0` 读取 `prod::Exposure::NAME` 并与 `cs_tonemap` 共享 `shaders/core/lighting_exposure.slang` 的 `resolvedExposureEv`（读取本帧 `ExposureAdapt` 已更新的 `stamp == frame + 1` EV），按曝光缩放自适应阈值、软膝与保色相萤火虫上限，将 13-tap 采样拆为 5 个重叠 $2\times 2$ 象限分别乘以 $w_k = \frac{1}{1 + Y_k}$ 合成。上下采样采用 `10×10` / `9×9` LDS 瓦片预载。
- **CAS、半影与 ACES**　`gradePenumbra` 按场景线性亮度与反照率亮度之比定位明暗交界（`SHADING_EMITTER` 取单位反照率）。原生 TAA 在读取当前 HDR 与 `GBuf_Albedo` 时先调色再执行统计、钳制与混合（不重复处理历史，测光与 Bloom 消费调色后图像）；其他路径在 `cs_tonemap` 调色。`cs_tonemap` 对原生几何执行 5-tap CAS，合成 Bloom、应用曝光与 ACES 输出 sRGB；`DebugViewPass` 仅在调试视图 `1..=7` 内派发。

#### 最终显示空间 HUD 合成
`CasBloomAcesTonemapPass` 之后，`Tonemap` 依次按需录制 `DebugViewPass` 与 `HudComposite`（均位于呈现与回读之前）：
1. [hud.rs](../../crates/render-post/src/hud.rs) 从 `RenderSnapshot.extensions` 读取 [`HudFrame`](engine-hud.md)，空帧或全被裁掉时跳过上传与派发；非空时按最终输出尺寸生成稀疏 `16×16` 分块。
2. 每视口按在途帧槽复用主机映射缓冲 `HudDisplayList`（按二次幂增长、最小 4 KiB），依次写入图元、分块与索引切片（结构体布局与 `HudPush` 偏移见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。
3. `HudComposite` 在 `Graphics` 队列以计算任务对 `ldr_output` 声明 `ComputeStorageReadWrite`；[hud.slang](../../shaders/post/hud.slang) 用 `linearGroup` 还原二维派发分块号，单线程按索引顺序以源 Alpha 混合显示空间 RGB 并仅写回命中像素。

## 修改与扩展

接入新重构方式时优先实现 `ReconstructionProvider`。改变合成顺序时明确每个节点的色彩空间和屏幕坐标，检查原生路径、降级路径、调试视图及抓帧。

### 源码与录制契约

```text
crates/render-post/
├── build.rs           # 10 个 Slang Compute 目标（引导、曝光直方图/适应、Bloom 预滤/下/上采样、TAA、Tonemap、DebugView、HUD）
└── src/
    ├── lib.rs         # 原生重构、自动曝光、Tonemap 分发与 add_reconstruction_guides / add_post_systems
    ├── bloom.rs       # 6-Mip 曝光自适应 Karis 预滤与 Dual-Kawase Bloom 金字塔
    ├── debug_view.rs  # 7 种 Nanite/Voxel/Motion 调试视图计算 Pass
    ├── hud.rs         # 逐视口分块、按在途帧槽复用上传缓冲、录制 HudComposite
    ├── reconstruct.rs # ReconstructionGuides 异步生成、重构模式选择与外部超分插件路由
    └── pipelines.rs   # PostPipelines 10 条计算管线懒加载
```

- **Push Constants**　`ExposurePush` (32 B)、`DebugViewPush` (40 B)、`HudPush` (40 B)、`BloomPush` (48 B)、`PostPush` (64 B)、`GuidePush` (80 B)。

#### 帧内资源与重构回退契约

- 所有使用相机地址的阶段均声明 `prod::View` 及相机缓冲 `ComputeStorageRead`。曝光直方图与适应共用视口 272 B 缓冲，适应结束后标为跨帧输出。
- 外部重构使用 `ReconstructionGuides` 发布的 `Inputs` 黑板槽（`prod::ReconstructionInputs`）并向输出声明 `ExternalWrite`。原生等分辨率拷贝、时域混合与空间缩放均声明 `ComputeStorageWrite`，仅时域混合读取上一帧历史与运动矢量。
- `PostPush::bind_penumbra` 仅在 `GpuStylizedParams::penumbra_enabled()` 为真时登记风格参数与反照率：原生 TAA 归 `TaaResolvePass`（`guide_slot` 承载运动矢量），关闭 TAA、空间缩放或外部重构改由 `CasBloomAcesTonemapPass` 执行（`guide_slot` 承载输入法线）。外部重构成功、求值失败当帧及后续 `SpatialResolve` 均按最近输入像素 `GBuf_Normal.w < -0.5` 识别天空而不依赖提供器 Alpha，空间回退对 RGB 做双线性过滤；关闭 TAA 的等分辨率原生路径沿用当前颜色天空标记。
- Bloom 首级从重构 HDR 读入，后续各级采样前一层，升采样对目标层做读改写。`DebugViewPass` 位于色调映射之后、只改写当前显示输出。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

首帧单独看冷曝光，后续固定机位检查稳定性。切换输出尺寸与重构模式后核对文字锐度、HUD 叠加顺序及运动边缘残影。

### 关联文档

- 显示历史 Alpha、HUD 结构体与 ABI：[data-structures-and-abi.md](../data-structures-and-abi.md)
- NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生重构插件：[render-ngx.md](render-ngx.md)
- ISO 12232 EV100 物理曝光基准：[engine-render-core.md](engine-render-core.md)
