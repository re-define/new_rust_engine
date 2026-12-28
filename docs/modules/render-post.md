# `render-post` — 重构引导、GCS Catmull-Rom TAA、自动曝光、Bloom、风格化半影与 ACES

- **所属层级**：Layer 3 — 去中心化渲染特性层（Image Reconstruction, Auto-Exposure, Karis Dual-Kawase Bloom, Tonemap & Debug Views）
- **Crate 路径**：`crates/render-post`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`、`engine-telemetry`（构建依赖 `engine-shader-build`）；**零 `engine-rhi-vulkan` / `ash` 依赖**。

---

## 1. 模块职责与系统定位

`render-post`（共编译 **9 个 Compute 着色器目标**）完成从抖动 HDR 辐射度到最终显示空间图像的全部后处理阶段：

1. **神经/时空重构引导生成（`add_reconstruction_guides`）**：在 `AsyncCompute` 上提取解耦深度、世界法线、漫反射/高光反照率以及镜面/漫反射命中距离 6 张引导纹理。
2. **统一图像重构路由（`ImageReconstruction`）**：无缝托管原生 GCS 感知空间 5-tap Catmull-Rom TAA 或外部 `ReconstructionProvider`（如 `render-ngx` DLAA / DLSS-SR / DLSS-RR）。
3. **64 桶对数直方图自动曝光（`ExposureHistogram -> ExposureAdapt`，`AsyncCompute`）**：剔除暗/亮离群值后按非对称生理适应速率平滑推进相机曝光。
4. **6-Mip Karis 抗闪烁 Dual-Kawase Bloom**：首级 5 子象限独立 Karis 逆亮度加权彻底抑制亚像素萤火虫闪烁，后接 13-tap Jimenez 下采样与 9-tap 帐篷核逐级上采样。
5. **CAS 自适应锐化 + 风格化高饱和明暗交界线 + ACES 色调映射 + 8 模式实时调试视图**。

---

## 2. 真实源码目录结构与 Push Constant ABI

```text
crates/render-post/
├── build.rs          # 9 个 Slang Compute 目标 (引导、曝光直方图/适应、Bloom 预滤/下/上采样、TAA、Tonemap、DebugView)
└── src/
    ├── lib.rs        # 自动曝光、6-Mip Bloom、最终 Tonemap 与 8 种 Nanite/Voxel/Motion 调试视图系统
    ├── reconstruct.rs# ReconstructionGuides 异步生成与原生 TAA / 外部超分插件统一路由系统
    └── pipelines.rs  # PostPipelines 9 条计算管线懒加载编译
```

- **Push Constants（全部经 `assert_push_abi!` 与 SPIR-V 反射静态锁定）**：`BloomPush` (28 B)、`ExposurePush` (32 B)、`DebugViewPush` (40 B)、`PostPush` (64 B)、`GuidePush` (80 B)。

---

## 3. 核心算法与数学公式

### 3.1 GCS 感知压缩空间 5-Tap Catmull-Rom TAA 与单帧反向抖动豁免（`shaders/post/post_taa_aces.slang`）
- **GCS 压缩感知空间**：所有邻域均值/标准差统计与历史混合均在有界感知压缩域内运算，解码时精确逆映射，防止单个高动态范围高光纹素吞噬边缘几何抗锯齿：
  $$\operatorname{GCS}(c) = \frac{c}{c + 0.17}, \qquad \operatorname{GCS}^{-1}(g) = \frac{0.17\,g}{1 - g}$$
- **抗细高光拉锯闪烁状态机**：历史以 5-tap Catmull-Rom 双三次核采样；针对静止亚像素倒角高光，不仅将方差裁剪盒动态放宽至 $\gamma \in [1.25, 2.55]$，还将 32 个表面哈希桶、上一帧裁剪方向与对比度余量打包编码进 FP16 历史 `.a` 通道（值域 $[1, 64)$），对相邻反向亚像素抖动相位授予单帧裁剪豁免，彻底消除细金属棱线在静止镜头下的周期性明暗闪烁。

### 3.2 64 桶截尾对数自动曝光（`shaders/post/auto_exposure.slang`）
半分辨率统计 $[-12, +12]\text{ EV}$ 共 24 档对数亮度直方图，切除最暗 $10\%$ 与最亮 $5\%$ 极端像素后计算加权对数均值 $E_{\text{target}}$，按非对称人眼暗/明适应速率推进：
$$E_{t} = E_{\text{target}} + (E_{t-1} - E_{\text{target}})\exp(-k\,\Delta t), \qquad k = \begin{cases} 1.8, & \text{变亮} \\ 2.6, & \text{变暗} \end{cases}$$

### 3.3 5 象限 Karis Bloom 预滤波、CAS 与风格化高饱和半影
- **5 象限独立 Karis 加权**：Mip 0 13-tap 采样拆为 5 个重叠 $2\times 2$ 象限，每个象限**先独立乘上逆亮度权重** $w_k = \frac{1}{1 + Y_k}$ 再加权平均，使单像素强高光无法在帧间抖动跨越纹素边界时引发大范围光晕跳变。
- **风格化半影（`M_PP_SaturatedPenumbra`）**：将重构后 HDR 除以 `GBuf_Albedo` 分离出纯照明强度比，在明暗过渡带（Penumbra）注入高饱和冷暖艺术色相偏移后重新乘回反照率，最终叠加 5-tap CAS 锐化（$\text{amt} = 0.18\operatorname{saturate}(1 - 1.8\cdot\text{contrast})$）与 ACES Filmic sRGB 输出。

---

## 4. 相关文档

- NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生重构插件：[render-ngx.md](render-ngx.md)
- ISO 12232 EV100 物理曝光基准：[engine-render-core.md](engine-render-core.md)
