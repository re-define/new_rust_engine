# `Substrate` — 基于物理的分层材质代数与自适应 GBuffer 框架

[审计总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 关联模块：[Nanite](./nanite.md) · [Virtual Texturing](./virtual-texturing.md) · [Lumen](./lumen.md) · [MegaLights](./megalights.md) · [RenderCore RDG](./rendercore-rdg.md) · NRE 对标：[`render-material`](../../modules/render-material.md)

> **源码基线**：`[UE5.10]` `D:\resource\code\UnrealEngine`（提交 `e9e1a53c0`）与 `[UE6]` `D:\resource\code\UnrealEngine-ue6-main`（`6.0.0`）。本文所有结构体、位域压缩布局、算子公式、CVar 默认值与 `[UE6]` 3D 蓝噪声反射演进均直接核验自本地源码。

---

## 1. 模块定位与核心职责

`Substrate` 位于 Unreal Engine 渲染主干 **Layer 4（几何、材质与虚拟阴影层）**，彻底取代 UE4/UE5 早期固定互斥的 Legacy `ShadingModel`（`DefaultLit`、`ClearCoat`、`Subsurface`、`Cloth`、`TwoSidedFoliage` 等）与僵化定宽 GBuffer 架构。其核心设计目标是：以单一、能量守恒的物理介质基元 **Slab（介质薄板，`FSubstrateBSDF`）** 配合组合代数算子树（`FSubstrateTree`），在不膨胀普通像素带宽的前提下表达任意多层涂装、半透明介质叠加、各向异性拉丝金属、绒毛布料、薄膜干涉虹彩与微表面闪烁（Glints）。

核心工程职责涵盖四方面：
1. **统一 Slab 参数化与多闭合组合代数**：通过 `SubstrateVerticalLayering`（垂直堆叠）、`SubstrateHorizontalMixing`（水平混合）、`SubstrateAdd`（能量叠加）与 `Weight`（覆盖率缩放）算子在 BasePass 内联求值任意深度的材质拓扑，完成多散射能量守恒、沿视线与法向透射率积分以及 Belcour 统计粗糙度方差传播。
2. **按像素复杂度自适应压缩写入 `MaterialTextureArray`**：放弃固定通道数 GBuffer，改为由 `Texture2DArray<uint>` 组成的字节流容器，自动将像素降级压入 **Layout 0（Simple，固定 8 字节）**、**Layout 1（Single，变长单闭合）** 或 **Layout 2（Complex / ComplexSpecial，多闭合 + 共享局部切空间基）**，并把顶层法线与粗糙度抽离至 `TopLayerTexture` 供 SSR/AO/Lumen 零解压复用。
3. **8×8 Tile 精细分类与多闭合间接派发**：在 BasePass 结束后执行 `TileMainCS`（9 类 Tile）与 `ClosureTileMainCS`（记录 `ClosureIndex >= 1` 的次级闭合列表），驱动下游延迟直接光、`MegaLights`、`Lumen` 与粗糙折射/SSS 按最小特化路径间接调度，根除 Uber-Shader 在 90% 简单像素上的 VGPR 与带宽浪费。
4. **`[UE5.10]` → `[UE6]` 演进要点**：
   - `[UE5.10]` 已建立完整的 9 类 Tile 分类、DBuffer 贴花集成、Beckmann Glint 特殊路径、`SpecularProfile`、`FSubstrateToonData` 与 `StochasticLighting` 联合分类支持；
   - `[UE6]` 在 `LumenReflections.usf` 中对 Substrate 多层材质反射引入了 **3D 蓝噪声反射采样集成（`GenerateRandom3`）**，将 2D 蓝噪声扩展为 3D 蓝噪声向量直接馈入 `SubstrateImportanceSampleBSDF`，结合 `ClosureOffsetTexture` 与 `PERMUTATION_OVERFLOW_TILE` 精确采样任意次级闭合的镜面波瓣与匹配射线锥角。

---

## 2. 代码架构与真实文件布局

### 2.1 目录与真实文件树

```text
[UE5.10] Engine/
├── Source/Runtime/
│   ├── RenderCore/Private/RenderUtils.cpp       # r.Substrate.BytesPerPixel / ClosuresPerPixel / ProjectGBufferFormat 等核心开关
│   └── Renderer/Private/Substrate/
│       ├── Substrate.h                          # FSubstrateViewData, FSubstrateSceneData, ESubstrateTileType 接口
│       ├── Substrate.cpp                        # 帧资源分配、TileMainCS / ClosureTileMainCS / StencilPass 调度
│       ├── SubstrateRoughRefraction.cpp         # 不透明粗糙折射后处理与深度感知模糊 Pass
│       ├── SubstrateVisualize.cpp               # 材质树、字节占用、闭合数与复杂度可视化调试
│       └── Glint/
│           ├── GlintShadingLUTs.{h,cpp}         # 微表面 Glint 预计算高斯统计查找表资源
│           └── GlintShadingLUTsData.h           # 预烘焙 LUT 静态数据
└── Shaders/
    ├── Shared/SubstrateDefinitions.h            # 容量上限 (8 Closures / 15 Ops / 4 Bases)、Tile 枚举与模式位常量
    └── Private/
        ├── ParticipatingMediaCommon.ush         # IsotropicMediumSlabTransmittance 与 11x11x9x8 SimpleVolume 4D LUT
        ├── ThinFilmBSDF.ush                     # Belcour & Barla 薄膜干涉虹彩 (F_ThinFilm / F_ThinFilmRef)
        ├── ShadingCommon.ush                    # GetVerticalLayeringInfo 非相关垂直覆盖率分解
        └── Substrate/
            ├── Substrate.ush                    # FSubstrateBSDF, FSubstratePixelHeader, FSubstrateTree, 位打包布局
            ├── SubstrateTree.ush                # 自顶向下统计 + 自底向上权重/透射/粗糙度方差传播
            ├── SubstrateEvaluation.ush          # Slab GGX/Aniso/Haze/ClearCoat/Fuzz/SSS/Glint/SpecProfile 求值
            ├── SubstrateExport.ush              # BasePass 按 Layout 0/1/2 压缩写入 MaterialTextureArray 与 TopLayerTexture
            ├── SubstrateExportCommon.ush        # 顶层法线/粗糙度与 SSS 侧切片导出辅助
            ├── SubstrateRead.ush                # FSubstrateGBufferBSDF 全局着色器统一读取接口
            ├── SubstrateMaterialClassification.usf # 8x8 TileMainCS (9 分类) 与 ClosureTileMainCS (多闭合列表)
            ├── SubstrateTile.{ush,usf}          # FSubstrateClosureTile / FSubstrateClosureOffset 与 Tile Stencil 写入
            ├── SubstrateStatisticalOperators.ush   # Belcour 2018 统计波瓣操作符 (粗糙度 <-> 方差转换与折射传播)
            ├── SubstrateDeferredLighting.ush    # 延迟直接光分闭合求值与 LuminanceWeight(L) 折射透射
            ├── SubstrateForwardLighting.ush     # 前向半透明与单层水体内联求值
            ├── SubstrateMaterialSampling.{ush,usf} # SubstrateImportanceSampleBSDF 重要性采样 (供 Lumen/LumenPT 消费)
            ├── SubstrateSubsurface.ush          # FSubstrateSubsurfaceHeader / Data 与 7 种 SSS 模式编解码
            ├── SubstrateDBuffer.usf             # Substrate 原生 DBuffer 贴花读取与混合
            ├── SubstrateRoughRefraction.usf     # 底层粗糙折射模糊着色器
            ├── SubstrateLegacyConversion.ush    # 传统 ShadingModel 到 Slab 的无损/近似转换桥
            ├── SubstrateToonBSDF.ush            # 卡通扩展闭合 (SUBSTRATE_BSDF_TYPE_TOON)
            └── Glint/GlintThirdParty.ush        # 微表面 Beckmann Glint 随机闪烁分布评估

[UE6] Engine/Shaders/Private/Lumen/
└── LumenReflections.usf                         # 新增 GenerateRandom3 (3D 蓝噪声) 直连 SubstrateImportanceSampleBSDF
```

### 2.2 核心源码模块职责速查

| 源码文件 | 关键结构 / 函数 | 核心工程职责 |
| :--- | :--- | :--- |
| `[UE5.10]` `SubstrateDefinitions.h` | `SUBSTRATE_MAX_CLOSURE_COUNT (8)`、`SUBSTRATE_TILE_TYPE_* (9类)` | 统一 C++ 与 HLSL 侧闭合上限、算子类型、7 种 SSS 类型及 Tile 间接参数偏移 |
| `[UE5.10]` `Substrate.ush` | `FSubstrateBSDF`、`FSubstratePixelHeader`、`FSubstrateTree`、`GetSubstrateSlabBSDF` | 定义 Slab 寄存器态 VGPR 布局、三大存储 Layout 编解码函数及 `SubstrateVerticalLayering` / `HorizontalMixing` / `Add` 入口 |
| `[UE5.10]` `SubstrateTree.ush` | `UpdateSingleBSDFOperatorCoverageTransmittance`、`UpdateSingleOperatorCoverageTransmittance` | 实现材质树双趟求值（覆盖率/透射率统计 + 视线/法向权重与折射波瓣方差传播） |
| `[UE5.10]` `SubstrateEvaluation.ush` | `SubstrateEvaluateBSDF`、`SubstrateEvaluateBSDFCommon` | 计算 GGX/Aniso、多散射补偿、Haziness/SimpleClearCoat、Sheen LTC、Burley/SimpleVolume SSS、SpecProfile 与 Glint |
| `[UE5.10]` `SubstrateMaterialClassification.usf` | `TileMainCS`、`ClosureTileMainCS` | 8×8 波前规约分类 9 类 Tile 并构建多闭合偏移纹理 `RWClosureOffsetTexture` 与多尺度 Indirect Args |
| `[UE6]` `LumenReflections.usf` | `GenerateRandom3`、`ReflectionGenerateRaysCS` | `[UE6]` 升级为 3D 蓝噪声驱动 `SubstrateImportanceSampleBSDF`，结合多闭合 Overflow Tile 精确生成反射射线与锥角 |

### 2.3 核心结构体与 `MaterialTextureArray` 精确位压缩布局

材质树容量硬上限（`SubstrateDefinitions.h`）：单像素最多 `SUBSTRATE_MAX_CLOSURE_COUNT = 8` 个闭合、单材质最多 `SUBSTRATE_MAX_OPERATOR_COUNT = 15` 个算子、最多 `SUBSTRATE_MAX_SHAREDLOCALBASES_REGISTERS = 4` 个共享局部切空间基寄存器；默认单像素预算 `r.Substrate.BytesPerPixel = 80` 字节（最多 20 个 `uint32` 切片）。

1. **通用 8-bit `Header.State` 位域**（核验自 `[UE5.10]` `Substrate.ush`、`SubstrateDefinitions.h`）：
   - `[2:0]` `MaterialMode`：`0=None`, `1=SlabSimple`, `2=SlabSingle`, `3=SlabComplex`, `4=SLWater`, `5=Hair`, `6=Eye`；
   - `[3]` `HasPrecShadowMask`；`[4]` `ZeroPrecShadowMask`（静态光照关闭时复用为 `IsFirstPerson`）；`[5]` `CastContactShadow`；`[6]` `HasDynIndirectShadowCaster`；`[7]` `HasSubsurface`。

2. **`MaterialTextureArray`（`Texture2DArray<uint>`）三大自适应位压缩布局**：

| 布局类别 | 字节占用 | 精确切片与位布局 | 法线来源与适用条件 |
| :--- | :---: | :--- | :--- |
| **Layout 0（Simple / Fast）** | 固定 **8 B**（2 uint） | **Slice 0（32b）**：`[State:8 \| AO:8 \| Roughness:8 \| DiffuseAlbedo_lo:8]`；**Slice 1（32b）**：`[F0_RGB:20 \| DiffuseAlbedo_hi:12]` | 仅单 Slab 且无任何扩展特性；法线直接复用 `TopLayerTexture`，零 Basis 与 State 开销 |
| **Layout 1（Single）** | 自适应变长（$\ge 12\text{ B}$） | **Slice 0（Header 30b）**：`[State:8 \| AO:8 \| OptLegacyMode:3 \| Aniso:1 \| TopLayer:1 \| SSSType:2 \| GreyWeightV:1 \| Haze:1 \| F90:1 \| SimpleVol:1 \| MFP:1 \| Fuzz:1 \| Thin:1]`；后续 Slice 仅按置位标志紧缩追加对应属性字段 | 单 BSDF 但含 ClearCoat/Haziness、Fuzz、SSS/MFP、F90 等扩展特性；法线读自 `TopLayerTexture`（不含自定义切线各向异性） |
| **Layout 2（Complex / ComplexSpecial）** | 自适应变长（受限于 `MaxBytesPerPixel`） | **Slice 0（Header 29b）**：`[State:8 \| AO:8 \| BSDFCount:4 \| BasisCount:3 \| BasisType:4 \| ComplexPathMode:2]`（`0=Slab, 1=SlabSpecial, 2=Toon`）；随后紧接 `BasisCount` 个局部基（每个 `32b` `Oct 16/16` 法线；若各向异性则追加 `11/11/10` 切线）；最后为每个闭合写入 `16b State(i)`（`[BSDFType:3 \| NormalId:2 \| Aniso:1 \| TopLayer:1 \| SSSType:2 \| GreyWeightV:1 \| Haze:1 \| F90:1 \| SimpleVol:1 \| MFP:1 \| Fuzz:1 \| Thin:1]`）+ 变长载荷（含 `Glint` `uint2` / `SpecProfile` / `TransmittanceAboveAlongN`） | 多层堆叠、水平混合、各向异性或开启 `Glint` / `SpecularProfile` / `Toon` 的复杂材质 |

   - **专用紧凑布局**：`Eye`、`Hair`、`SingleLayerWater` 共用 16-bit `[State:8 | AO:8]` 头前缀并复用 `TopLayerTexture` 法线，以固定 2–3 uint 存储虹膜法线/发丝散射/分离方向光 `R11G11B10F` 辐亮度。
   - **侧缓冲资源**：
     - `TopLayerTexture`（`R32_UINT`）：存储像素顶层加权八面体法线与粗糙度，供 SSR/AO/Lumen 无需解包字节流直接读取；
     - `RWClosureOffsetTexture`（`R32_UINT`）：每像素 `8 × 4 bit`，编码第 `0..7` 个闭合在 `MaterialTextureArray` 中的起始 `uint` 偏移；
     - `SSSData` 侧切片：自 `FirstSliceStoringSubstrateSSSData` 起连续占用 `SUBSTRATE_SSS_DATA_UINT_COUNT = 2` 个切片（存储 `BaseColor` + `MFP`/`ProfileID`/`Opacity`），供屏幕空间 Burley SSS 后处理消费。

---

## 3. 核心算法原理与数学公式

### 3.1 Slab 物理 BSDF 与能量守恒方程

在 `SubstrateEvaluation.ush` 中，粗糙度强制钳制为 $\alpha_r = \max(\text{Roughness}, 0.02)$（`SUBSTRATE_MIN_GGX_ROUGHNESS = 0.02`），掠射菲涅耳引入微遮蔽调制 $F_{90}' = F_{90} \cdot \text{F0RGBToMicroOcclusion}(F_0)$：

1. **多散射能量守恒镜面 + 漫反射项**：
   采用 GGX（各向同性 `D_GGX` 或各向异性 `D_GGXaniso`）+ Smith 联合遮蔽（`Vis_SmithJoint` / `Vis_SmithJointAniso`）+ Schlick 菲涅耳 $F_{\text{Schlick}}(F_0, F_{90}', \mathbf{v}\cdot\mathbf{h})$。记预计算 GGX 方向反照率查表结果为 $E(\mathbf{n}\cdot\mathbf{v}, \alpha_r)$，多散射能量补偿系数 `ComputeEnergyConservation` 为 $W_{\text{MS}}$、透射能量保持项 `ComputeEnergyPreservation` 为 $T_{\text{spec}}$：

$$f_{\text{spec}}(\mathbf{v}, \mathbf{l}) = D_{\text{GGX}}(\mathbf{h}, \alpha_x, \alpha_y)\, V_{\text{SmithJoint}}(\mathbf{v}, \mathbf{l}, \alpha_x, \alpha_y)\, F_{\text{Schlick}}(F_0, F_{90}', \mathbf{v}\cdot\mathbf{h}) \cdot W_{\text{MS}}$$

$$f_{\text{diff}}(\mathbf{v}, \mathbf{l}) = T_{\text{spec}}(\mathbf{v}, F_0, \alpha_r) \cdot \frac{\rho_d}{\pi} \cdot \Phi_{\text{rough}}(\mathbf{v}, \mathbf{l}, \alpha_r)$$

   其中高质量路径下 $\Phi_{\text{rough}}$ 采用反向剥离了内置 $F_0 = 0.04$ 的粗糙 GGX 漫反射 `Diffuse_GGX_Rough`，面光源则通过 `RectGGXApproxLTC` 线性变换余弦解析积分。

2. **双瓣镜面 Haziness / SimpleClearCoat**：
   紧缩字段 `FHaziness` 复用表达两种高频物理外观：
   - **双瓣粗糙度混合**：$f_{\text{spec,haze}} = \text{lerp}\big(f_{\text{spec}}(\alpha_r),\; f_{\text{spec}}(\alpha_{\text{haze}}),\; w_{\text{haze}}\big)$；
   - **轻量单闭合清漆（`SimpleClearCoat`）**：固定清漆界面 $F_{0,\text{coat}} = 0.04, F_{90,\text{coat}} = 1.0$，可选独立打包底层八面体法线 `BottomNormalOct`，并用 `SimpleClearCoatTransmittance` 衰减底层漫反射与基面高光。

3. **Fuzz（Disney Sheen LTC 绒毛覆盖）**：
   最小粗糙度 `SUBSTRATE_MIN_FUZZ_ROUGHNESS = 0.02`，顶层使用线性变换余弦布料波瓣 `SheenLTC_Eval`（面光为 `RectSheenApproxLTC`）求值，按布料方向反照率 $E_{\text{cloth}}$ 严格守恒地衰减下层漫反射、镜面与透射能量：

$$\text{Attenuation}_{\text{under}} = \text{lerp}\!\big(1.0,\; 1.0 - E_{\text{cloth}}(\mathbf{n}\cdot\mathbf{v}, \alpha_{\text{fuzz}}),\; \text{FuzzAmount}\big)$$

4. **次表面散射（Burley SSS / SimpleVolume 4D LUT）**：
   支持 7 种 `SSS_TYPE_*` 模式。对 `DIFFUSION` / `DIFFUSION_PROFILE`，背面透射采用 Burley 扩散近似 `GetBurleyTransmission(Albedo, MFP_cm, OpticalDepth)` 结合折射方向 Henyey-Greenstein 相位函数 $P_{\text{HG}}\big(g,\; \mathbf{l}\cdot \text{refract}(\mathbf{v}, -\mathbf{n}, 1/\eta)\big)$；对 `SIMPLEVOLUME`（单次 + 多次体散射均匀薄板），将用户厚度归一化至参考厚度 `SUBSTRATE_SIMPLEVOLUME_THICKNESS_CM = 100.0 cm`（等比缩放 MFP），经 `ParticipatingMediaCommon.ush` 的 **$11 \times 11 \times 9 \times 8$ 四维 LUT**（维度：MFP、BaseColor、$\mathbf{n}\cdot\mathbf{l}$、$\mathbf{n}\cdot\mathbf{v}$）或有理多项式 ALU 拟合快速求解。

5. **Glint 微表面闪烁与薄膜干涉虹彩（Thin-Film Iridescence）**：
   - **Beckmann Glint（`SUBSTRATE_COMPLEXSPECIALPATH`）**：借助预计算高斯查找表 `GlintShadingLUTs` 与 `GlintThirdParty.ush`，以屏幕 UV 导数足迹内的随机微法线分布 $f_P\!\left(\mathbf{v}_t, \mathbf{l}_t, \text{Beckmann}, g, \mathbf{u}, \frac{\partial \mathbf{u}}{\partial x}, \frac{\partial \mathbf{u}}{\partial y}\right)$ 替换 GGX $D$ 项，并在 `GlintValue` $\in [0.95, 1.0]$ 线性过渡回标准 GGX 消除视距突变。
   - **薄膜干涉虹彩（`ThinFilmBSDF.ush`）**：在空气（$n_1 = 1$）— 薄膜（$\eta_2$，厚度 $D_{\text{inc}} = 10\,d_{\mu\text{m}}$）— 基底（$\eta_3 + i\kappa_3$，由 Gulbrandsen 公式反推）三层结构上，令光程差 $\text{OPD} = D_{\text{inc}}\cos\theta_2$，在傅里叶空间对 CIE XYZ 高斯灵敏度曲线求和 $m = 0..3$ 阶干涉谐波并转换回 RGB 反射率：

$$I(\text{OPD}, \phi_2) = C_0 S(0, 0) + \sum_{m=1}^{3} 2\,C_m\, S(m\cdot \text{OPD},\; m\cdot \phi_2), \qquad C_m = (R_s - T_{121})\, r_{123}^m$$

### 3.2 多 Slab 组合算子、Beer-Lambert 透射与统计粗糙度传播

设单层介质消光系数 $\sigma_t = 1 / \max(\text{MFP}, 10^{-12})$，厚度为 $d$（归一化至参考薄板）。

1. **双方向折射透射率**（`SubstrateTree.ush`、`SubstrateEvaluation.ush`）：
   - **BasePass 沿视线透射率**（`IsotropicMediumSlabTransmittance`）：经界面折射视线余弦 $\cos\theta_v$ 计算：

$$T_V(\theta_v) = \exp\!\left(-\max(\sigma_t, 10^{-6}) \cdot \frac{d}{\max(|\cos\theta_v|, 10^{-4})}\right)$$

   - **延迟光照沿光源透射率**（`LuminanceWeight`）：BasePass 仅将法向基准透射率 $T_N = \exp(-\sigma_t d)$ 与上层覆盖率 $C_{\text{above}}$ 压缩存入缓冲；延迟光照对任意光源方向 $\mathbf{l}$，按折射率 $n_{\text{above}} = 1.5$（随 $C_{\text{above}}$ 渐隐）求折射光线 $\mathbf{l}' = \text{refract}\big(-\mathbf{l}, \mathbf{n}, \text{lerp}(1.0, 1/1.5, C_{\text{above}})\big)$，令 $\cos\theta_l = \text{saturate}(\mathbf{n}\cdot(-\mathbf{l}'))$：

$$T_L(\theta_l) = \big(\max(T_N, 10^{-4})\big)^{1 / \max(\cos\theta_l, 10^{-3})} = \exp\!\left(-\frac{\sigma_t d}{\cos\theta_l}\right)$$

$$\text{Weight}(\mathbf{l}) = \text{LuminanceWeightV} \cdot \text{lerp}\!\big(1.0,\; T_L(\theta_l),\; C_{\text{above}}\big)$$

2. **四大拓扑组合算子**（`SubstrateTree.ush`）：
   - **`Weight(w)`**：$C = \text{sat}(w)\, C_A$，透射率不变；自底向上将子闭合权重与覆盖率均乘 $\text{sat}(w)$。
   - **`SubstrateHorizontalMixing(A, B, m)`**：令 $a = 1 - m, b = m$，面积加权混合：

$$C = a C_A + b C_B, \qquad T = \frac{a C_A T_A + b C_B T_B}{\max(\epsilon,\; a C_A + b C_B)}$$

   - **`SubstrateVerticalLayering(Top = A, Bottom = B)`**：采用非相关覆盖率分解 `GetVerticalLayeringInfo(C_top, C_bot)`（`ShadingCommon.ush`）：

$$\begin{aligned}
w_{\text{both}} &= C_{\text{top}} C_{\text{bot}}, & w_{\text{onlyBot}} &= (1 - C_{\text{top}}) C_{\text{bot}}, & w_{\text{onlyTop}} &= (1 - C_{\text{bot}}) C_{\text{top}} \\
C_{\text{total}} &= C_{\text{top}} + (1 - C_{\text{top}}) C_{\text{bot}}, & T_{\text{total}} &= w_{\text{onlyTop}} T_{\text{top}} + w_{\text{onlyBot}} T_{\text{bot}} + w_{\text{both}} T_{\text{top}} T_{\text{bot}}
\end{aligned}$$

   自底向上遍历底层闭合时，视线权重按 $\text{LuminanceWeightV} \leftarrow \text{LuminanceWeightV} \cdot \big((1 - C_{\text{top}}) + C_{\text{top}} T_{\text{top},V}\big)$ 衰减，并累积更新 `CoverageAboveAlongN` 与重归一化后的 `TransmittanceAboveAlongN`。
   - **`SubstrateAdd(A, B)`**：覆盖率截断相加 $C = \text{sat}(C_A + C_B)$，透射率按两者覆盖率占比插值。

3. **Belcour 2018 统计波瓣粗糙度传播**（`SubstrateStatisticalOperators.ush`）：
   开启 `r.Substrate.Debug.RoughnessTracking = 1` 时，材质树追踪每个算子的 `FSubstrateLobeStatistic` $(\boldsymbol{\mu}, E, \sigma)$，通过粗糙度与波瓣方差的精确双射映射模拟磨砂上层介质对底层反射的模糊效应：

$$\sigma(\alpha) = \frac{\alpha^{1.1}}{1 - \alpha^{1.1}}, \qquad \alpha(\sigma) = \left(\frac{\sigma}{1 + \sigma}\right)^{1 / 1.1}, \qquad \sigma_{\text{out}} = \frac{\sigma_{\text{in}}}{\eta_{12}} + \sigma(\alpha_{\text{interface}})$$

---

## 4. 运行逻辑与执行流

### 4.1 端到端帧执行流程与 `[UE6]` 3D 蓝噪声反射集成

1. **帧首分配（`Substrate::InitialiseSubstrateFrameSceneData`）**：依 `r.Substrate.AllocationMode`（默认 `1`：按视口与场景最大需求分配且只增不缩防重构卡顿）创建或复用 `MaterialTextureArray`、`TopLayerTexture`、SSS 侧切片与 9 类 Tile 缓冲。
2. **BasePass 内联求值与自适应导出**：
   - Nanite `NaniteShadeBinning` Compute 着色器与非 Nanite 光栅 BasePass 共同执行 `FSubstrateTree` 两趟求值（自顶向下算子统计 → 自底向上闭合权重传播与能量简化）；
   - `SubstrateExport.ush` 根据实际有效闭合数与特性掩码自动选择 Layout 0 / 1 / 2 压缩写入 `MaterialTextureArray`，同时将顶层加权法线/粗糙度写入 `TopLayerTexture`，自发光直接写入 `SceneColor`。
3. **可选 DBuffer 贴花应用（`SubstrateDBuffer.usf`）**：若启用 DBuffer，按贴花 Tile 列表就地读取并修改 `MaterialTextureArray` 与 `TopLayerTexture`。
4. **8×8 Tile 分类与多闭合列表构建（`SubstrateMaterialClassification.usf`，默认 `r.Substrate.AsyncClassification = 1` 可与阴影异步并行）**：
   - `TileMainCS`（每组 8×8 线程）扫描像素 `Header.State`，通过 `WaveActiveBitOr` 无原子冲突求得 Tile 最高复杂度，将压缩的 8-bit/16-bit Tile 坐标追加至 9 类缓冲之一（`Simple` / `Single` / `Complex` / `ComplexSpecial` / `OpaqueRoughRefraction` / `OpaqueRoughRefractionSSSWithout` / `DecalSimple` / `DecalSingle` / `DecalComplex`），同步累加 Draw/Dispatch Indirect 参数；
   - 对含多闭合的像素，运行 `ClosureTileMainCS` 填充 `RWClosureOffsetTexture` 与 `1× / 2×` 下采样 `RWClosureTileBuffer` 及光追/计算间接参数。
5. **分路径延迟光照、粗糙折射与 `[UE6]` 3D 蓝噪声反射**：
   - 延迟直接光、`MegaLights` 与 `Lumen` 分别针对 `Simple`（`SUBSTRATE_FASTPATH=1`）、`Single`（`SUBSTRATE_SINGLEPATH=1`）、`Complex` 与 `ComplexSpecial` 间接派发高度特化的着色器变体，并对次级闭合（`ClosureIndex >= 1`）单独派发 Overflow Tile；
   - 在 `[UE6]` `LumenReflections.usf` 的 `ReflectionGenerateRaysCS` 中，不透明 Substrate 表面（非随机光照路径）通过 `GenerateRandom3` 生成 3D 蓝噪声 `float3(BlueNoiseVec2, BlueNoiseScalar)`（应用 `1 - GGXSamplingBias` 截断），结合 `ClosureOffsetTexture` 定位目标闭合后关闭 Haziness，调用 `SubstrateImportanceSampleBSDF(Context, E, SHADING_TERM_SPECULAR, Settings)` 直接获得物理一致的镜面射线方向与匹配锥角 `ConeAngle = 1 / max(Sample.PDF, 1e-4)`；
   - 屏幕空间 Burley SSS 与可选 `AddSubstrateOpaqueRoughRefractionPasses` 读取粗糙折射 Tile 与 SSS 侧切片完成散射与底层折射模糊合成。

```mermaid
flowchart TD
  INIT["InitialiseSubstrateFrameSceneData (MaterialTextureArray / TopLayer / 9 类 Tile 缓冲)"] --> BP1["NaniteShadeBinning + Compute 材质"]
  INIT --> BP2["Non-Nanite BasePass 光栅"]
  BP1 --> TREE["FSubstrateTree 双趟求值 (统计覆盖率/透射率 + 权重/粗糙度方差传播)"]
  BP2 --> TREE
  TREE --> EXP["SubstrateExport: 自适应压缩 Layout 0(8B) / Layout 1(Single) / Layout 2(Complex) + TopLayerTexture"]
  EXP --> CLS["TileMainCS (8x8 WaveActiveBitOr -> 9 类 Tile) + ClosureTileMainCS (ClosureOffsetTexture + Overflow 列表)"]
  CLS --> DEC["SubstrateDBuffer (可选贴花就地混合)"]
  DEC --> DL["Deferred Lighting / MegaLights (按 Simple / Single / Complex / ComplexSpecial 间接派发)"]
  CLS --> LR["Lumen Reflections ([UE6] GenerateRandom3 3D 蓝噪声 -> SubstrateImportanceSampleBSDF + Overflow Tile)"]
  DL --> POST["Burley SSS 扩散 + OpaqueRoughRefraction 模糊 -> SceneColor"]
  LR --> POST
```

### 4.2 像素复杂度自适应降级状态机

```mermaid
stateDiagram-v2
  [*] --> EvaluateTree : BasePass 内联求值 FSubstrateTree
  EvaluateTree --> CheckBudget : 检查 ClosuresPerPixel 与 BytesPerPixel 预算
  CheckBudget --> SimplifyTree : 超出平台/像素预算 (自动合并简化闭合树)
  CheckBudget --> ClassifyPixel : 满足预算约束
  SimplifyTree --> ClassifyPixel
  ClassifyPixel --> Layout0_Simple : 1 个 Slab 且无 Haze/Fuzz/SSS/Aniso/Glint (固定 8 B, 复用 TopLayer 法线)
  ClassifyPixel --> Layout1_Single : 1 个 BSDF 含 Haze/ClearCoat/Fuzz/SSS/MFP (变长, 复用 TopLayer 法线)
  ClassifyPixel --> Layout2_Complex : 多闭合 OR 各向异性 OR SpecularProfile (含共享 Basis + 16b State)
  ClassifyPixel --> Layout2_ComplexSpecial : 启用 Beckmann Glints 或 Toon (进入 ComplexSpecial 独立 Tile)
  Layout0_Simple --> ExportArray : 写入 MaterialTextureArray
  Layout1_Single --> ExportArray
  Layout2_Complex --> ExportArray
  Layout2_ComplexSpecial --> ExportArray
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 真实 `.Build.cs` 依赖关系

`Substrate` 并非独立动态库，而是深度内嵌于 `RenderCore`（平台策略与 CVar 仲裁）、`Engine`（材质图编译器 `HLSLMaterialTranslator` 生成 `FSubstrateTree` 代码）与 `Renderer`（帧资源管理、Tile 分类与光照消费）之中：

| 宿主模块 | 依赖类别 | 真实依赖模块（核验自 `.Build.cs`） |
| :--- | :--- | :--- |
| **`RenderCore`** | `Public` / `Private` | Public：`RHI`, `CoreUObject`；Private：`Core`, `ShaderRuntime`, `Projects`, `ApplicationCore`, `TraceLog`, `StateStream` |
| **`Renderer`** | `Public` / `Private` | Public：`Core`, `Engine`；Private：`TargetPlatform`, `GeometryCore`, `NaniteUtilities`, `CoreUObject`, `ApplicationCore`, `RenderCore`, `ImageWriteQueue`, `RHI`, `MaterialShaderQualitySettings`, `StateStream`, `TraceLog` |

### 5.2 上下游数据契约与跨队列同步边界

- **上游生产者（材质编译 → BasePass）**：
  - 编辑器/离线阶段材质编译器将节点图中的 `SubstrateSlabBSDF`、`VerticalLayering`、`HorizontalMixing` 等节点静态展平为最多 15 个算子的拓扑索引序列，并计算该材质的静态字节上限与闭合数，写入材质着色器元数据供 RT 帧首按视口最大需求分配 `MaterialTextureArray`；
  - 运行时 Nanite Compute 材质着色器与非 Nanite BasePass 并行写入 `MaterialTextureArray`（UAV/RT）、`TopLayerTexture` 与 `SSSData`，RDG 在 `TileMainCS` 之前自动插入写后读（`UAV/RTV -> SRV`）合并屏障。
- **异步计算重叠边界（`r.Substrate.AsyncClassification = 1`）**：
  - `TileMainCS` 与 `ClosureTileMainCS` 可在 RDG `AsyncCompute` 队列上与 VSM 阴影光栅化并发执行，随后在延迟光照、MegaLights、Lumen 消费 9 类 Tile Indirect Args 前由 RDG 自动插入跨队列 Join 围栏。
- **下游消费者**：
  - 延迟光照（`RenderLights`、`SubstrateDeferredLighting.ush`）、`MegaLights`（`StochasticLighting` 联合分类 + 解调着色）、`Lumen` / `LumenPT`（`SubstrateMaterialSampling.ush` 重要性采样 + `[UE6]` 3D 蓝噪声反射）、屏幕空间 SSS、SSR 与 `OpaqueRoughRefraction` 均通过统一 `FSubstrateGlobalUniformParameters`（Uniform Buffer 名 `"Substrate"`）只读访问。
- **NRE 引擎对标参考**：对应本引擎物理材质与 GBuffer 编码模块 [`render-material`](../../modules/render-material.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心运行时 CVar 速查（默认值核验自源码）

| CVar 名称 | 默认值 | 定义位置 | 工程语义 |
| :--- | :---: | :--- | :--- |
| `r.Substrate.ProjectGBufferFormat` | `1` | `RenderUtils.cpp:2261` | 项目 GBuffer 格式选择（Adaptive GBuffer vs Blendable GBuffer） |
| `r.Substrate.BytesPerPixel` | `80` | `RenderUtils.cpp:2269` | 每像素分配给 `MaterialTextureArray` 的最大字节预算（20 uint 切片） |
| `r.Substrate.ClosuresPerPixel` / `ProjectClosuresPerPixel` | `1` / `4` | `RenderUtils.cpp:2275, 2281` | 平台每像素闭合数上限（60fps 默认 1）与项目级高级闭合上限（默认 4，最大 8） |
| `r.Substrate.UseClosureCountFromMaterial` | `1` | `Substrate.cpp:32` | 按场景实际可见材质所需闭合数动态缩放，避免盲目分配上限 |
| `r.Substrate.AsyncClassification` | `1` | `Substrate.cpp:50` | 在 AsyncCompute 队列上与阴影渲染并行执行 8×8 Tile 分类 |
| `r.Substrate.AllocationMode` | `1` | `Substrate.cpp:62` | 资源分配策略：`0` 按视口、`1` 只增不缩防重构卡顿、`2` 固定平台上限 |
| `r.Substrate.TileCoord8bits` | `1` | `Substrate.cpp:68` | 使用紧凑 8-bit Tile 坐标编码降低分类缓冲带宽 |
| `r.Substrate.UseStochasticLightingClassification` | `1` | `Substrate.cpp:86` | 在 Blendable GBuffer 模式下与 `StochasticLighting` 合并单趟分类 |
| `r.Substrate.StencilPassStage` | `1` | `Substrate.cpp:92` | Tile 模板标记阶段：`0` 间接合成期、`1` 光照前独立 Pass、`2` 按需自适应 |
| `r.Substrate.OpaqueMaterialRoughRefraction` | `0` | `RenderUtils.cpp:2299` | 启用不透明多层材质顶层粗糙折射模糊后处理（默认关闭） |
| `r.Substrate.Debug.RoughnessTracking` | `1` | `Substrate.cpp:44` | 启用 Belcour 统计波瓣粗糙度从顶层向底层传播 |
| `r.Substrate.Debug.PeelLayersAboveDepth` | `0` | `Substrate.cpp:38` | 调试逐层剥离顶层介质以检视底层参数 |

### 6.2 关键编译宏与特化路径

- 复杂度特化开关：`SUBSTRATE_FASTPATH`（Layout 0 极简快速路径）、`SUBSTRATE_SINGLEPATH`（Layout 1 单闭合）、`SUBSTRATE_COMPLEXPATH`（Layout 2 多闭合）、`SUBSTRATE_COMPLEXSPECIALPATH`（开启 Glint / Toon 特殊路径）。
- 执行阶段开关：`SUBSTRATE_INLINE_SHADING`（BasePass/前向内联求值，局部基驻留寄存器）vs `SUBSTRATE_DEFERRED_SHADING`（从字节流按需解压）；`SUBSTRATE_MATERIALCONTAINER_IS_VIEWRESOURCE`（自动区分屏幕 `Texture2DArray` 与光追 `FSubstrateRaytracingPayload`）。
- 功能开关：`SUBSTRATE_GLINTS_ENABLED`、`SUBSTRATE_SPECPROFILE_ENABLED`、`SUBSTRATE_MATERIAL_CLOSURE_COUNT`、`SUBSTRATE_GBUFFER_FORMAT`、`SUBSTRATE_STOCHASTIC_LIGHTING_ALLOWED`。

### 6.3 源码核实索引

- 共享定义与配置：`[UE5.10] Engine/Shaders/Shared/SubstrateDefinitions.h`、`[UE5.10] Engine/Source/Runtime/RenderCore/Private/RenderUtils.cpp`
- C++ 调度与资源管理：`[UE5.10] Engine/Source/Runtime/Renderer/Private/Substrate/{Substrate.h,Substrate.cpp,SubstrateRoughRefraction.cpp,Glint/GlintShadingLUTs.cpp}`
- 核心 HLSL 管线：`[UE5.10] Engine/Shaders/Private/Substrate/{Substrate.ush,SubstrateTree.ush,SubstrateEvaluation.ush,SubstrateExport.ush,SubstrateMaterialClassification.usf,SubstrateTile.ush,SubstrateStatisticalOperators.ush,SubstrateDeferredLighting.ush,SubstrateMaterialSampling.ush}`、`[UE5.10] Engine/Shaders/Private/{ParticipatingMediaCommon.ush,ThinFilmBSDF.ush,ShadingCommon.ush}`
- `[UE6]` 3D 蓝噪声反射演进：`[UE6] Engine/Shaders/Private/Lumen/LumenReflections.usf`（`GenerateRandom3` 与 `ReflectionGenerateRaysCS`）
