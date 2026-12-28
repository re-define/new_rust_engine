# `render-post` — 重构引导、GCS Catmull-Rom TAA、自动曝光、Bloom、风格化半影与 ACES

- **所属层级**：Layer 3 — 去中心化渲染特性层（Image Reconstruction, Auto-Exposure, Karis Dual-Kawase Bloom, Tonemap & Debug Views）
- **Crate 路径**：`crates/render-post`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`、`engine-telemetry`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-post`（共编译 **9 个 Compute 着色器目标**）完成从抖动 HDR 辐射度到最终显示空间图像的全部后处理阶段：

1. **神经/时空重构引导生成（`add_reconstruction_guides`）**：在 `AsyncCompute` 上提取解耦深度、世界法线、漫反射/高光反照率（含单清漆 `f` 与 SGGX `eff_rough`）以及镜面/漫反射命中距离 6 张引导纹理，并将无效运动向量安全标记为屏外 `float2(-2.0)`。
2. **统一图像重构路由（`ImageReconstruction`）**：无缝托管原生 `10×10` LDS 分块 GCS 感知空间 5-tap Catmull-Rom TAA 或外部 `ReconstructionProvider`（如 `render-ngx` DLAA / DLSS-SR / DLSS-RR）。
3. **64 桶对数直方图自动曝光（`ExposureHistogram -> ExposureAdapt`，`AsyncCompute`）**：2×2 时间抖动采样与波前聚合 LDS 直方图统计，剔除暗/亮离群值后按非对称生理适应速率平滑推进相机曝光。
4. **6-Mip 曝光自适应 Karis 抗闪烁 Dual-Kawase Bloom**：首级结合实时相机曝光的自适应阈值/软膝/保色相萤火虫上限与 5 子象限独立 Karis 逆亮度加权彻底抑制亚像素闪烁，后接 `10×10`/`9×9` LDS 共享预载的 13-tap Jimenez 下采样与 9-tap 帐篷核逐级上采样。
5. **曝光归一化钳制 CAS 自适应锐化 + 风格化高饱和明暗交界线 + ACES 色调映射 + 内置 `1..=7` 实时调试视图**。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-post/
├── build.rs          # 9 个 Slang Compute 目标 (引导、曝光直方图/适应、Bloom 预滤/下/上采样、TAA、Tonemap、DebugView)
└── src/
    ├── lib.rs        # 自动曝光、6-Mip Bloom 与最终 Tonemap 系统分发
    ├── debug_view.rs # 8 种 Nanite/Voxel/Motion 调试视图计算 Pass
    ├── reconstruct.rs# ReconstructionGuides 异步生成与原生 TAA / 外部超分插件统一路由系统
    └── pipelines.rs  # PostPipelines 9 条计算管线懒加载编译
```

- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`ExposurePush` (32 B)、`DebugViewPush` (40 B)、`BloomPush` (**56 B**，含 `camera_bda`/`exposure_bda`/`inv_src_w`/`inv_src_h`/`firefly_cap` 零填充)、`PostPush` (64 B)、`GuidePush` (80 B)。

---

## 3. 核心算法与数学公式

### 3.1 GCS 感知压缩空间 5-Tap Catmull-Rom TAA 与单帧反向抖动豁免（`shaders/post/post_taa_aces.slang`）
- **GCS 压缩感知空间与 `10×10` LDS 邻域统计**：`cs_taa` 先将 3×3 邻域（含 1 px 环绕边）载入 `10×10` LDS，所有邻域均值/标准差统计与历史混合均在有界感知压缩域内运算，解码时以 `min(g, 0.9998)` 守卫奇点防止无限辐射度溢出：
  $$\operatorname{GCS}(c) = \frac{c}{c + 0.17}, \qquad \operatorname{GCS}^{-1}(g) = \frac{0.17\,g}{1 - \min(g,\ 0.9998)}$$
- **抗细高光拉锯闪烁与交集运动裁剪**：历史以 5-tap Catmull-Rom 双三次核采样，运动区域同时与瞬时 min/max 盒求交裁剪消除重影拖尾；针对静止亚像素倒角高光，将方差裁剪盒动态放宽至 $\gamma \in [1.25, 2.55]$，并将 32 个表面哈希桶、上一帧裁剪方向与对比度余量打包编码进 FP16 历史 `.a` 通道（值域 $[1, 64)$），对相邻反向亚像素抖动相位授予单帧裁剪豁免，彻底消除细金属棱线在静止镜头下的周期性明暗闪烁。

### 3.2 64 桶截尾对数自动曝光（`shaders/post/auto_exposure.slang`）
半分辨率统计 $[-12, +12]\text{ EV}$ 共 24 档对数亮度直方图，切除最暗 $10\%$ 与最亮 $5\%$ 极端像素后计算加权对数均值 $E_{\text{target}}$，按非对称人眼暗/明适应速率推进：
$$E_{t} = E_{\text{target}} + (E_{t-1} - E_{\text{target}})\exp(-k\,\Delta t), \qquad k = \begin{cases} 1.8, & \text{变亮} \\ 2.6, & \text{变暗} \end{cases}$$

### 3.3 曝光自适应 5 象限 Karis Bloom、LDS Tonemap 与风格化高饱和半影
- **曝光自适应 5 象限独立 Karis 加权与 LDS 预载**：`BloomPrefilterDownMip0` 显式声明读取 `prod::Exposure::NAME` 并与 `cs_tonemap` 共享 `lighting_exposure.slang::resolvedExposureEv`（读取本帧 `ExposureAdapt` 已更新的 `stamp == frame + 1` 自适应 EV），先按曝光空间缩放自适应阈值、软膝与保色相萤火虫上限，再将 13-tap 采样拆为 5 个重叠 $2\times 2$ 象限独立乘上逆亮度权重 $w_k = \frac{1}{1 + Y_k}$ 合成；上下采样阶段采用 `10×10` / `9×9` LDS 瓦片预载减少纹素重复读取。
- **风格化半影（`M_PP_SaturatedPenumbra`）与曝光归一化钳制 CAS**：`cs_tonemap` 采用 `10×10` LDS 预载重构色，将渲染分辨率 `GBuf_Albedo` 精确映射至显示像素并跳过 `SHADING_EMITTER` 自发光体，分离照明强度比并在明暗过渡带注入高饱和冷暖艺术色相偏移后乘回反照率；随后在曝光归一化空间执行防过冲钳制 5-tap CAS 锐化与 ACES Filmic sRGB 输出。`DebugViewPass` 仅在内置视图 `1..=7` 范围内派发。

---

## 4. 相关文档

- NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生重构插件：[render-ngx.md](render-ngx.md)
- ISO 12232 EV100 物理曝光基准：[engine-render-core.md](engine-render-core.md)
