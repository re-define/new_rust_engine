# `render-lighting` — 物理大气、GTAO、MegaLights、24 级联 WorldCache 与 Gi12 全局光照

- **所属层级**：Layer 3 — 去中心化渲染特性层（Sky Atmosphere, HZB GTAO, MegaLights, 24-Cascade Spatial-Hash WorldCache & Gi12 Screen Probes）
- **Crate 路径**：`crates/render-lighting`
- **工作区依赖**：仅 `engine-render-core`、`engine-rhi`（构建依赖 `engine-shader-build`）；**生产与测试均实现 100% 零 `engine-rhi-vulkan` / `ash` 依赖**（原 `light_grid` GPU 真机校验测试已迁入 `crates/engine-gpu-tests/tests/light_grid.rs`）。

---

## 1. 模块职责与系统定位

`render-lighting` 是渲染管线中计算密度最高的特性包（共编译 **67 个 Compute 着色器目标**：55 个常规 Compute + 12 个硬件 `RayQuery` Compute），按数据流划分为三大子图：

1. **全异步环境与空间光源结构（`add_environment_systems`，全部运行于 `AsyncCompute`）**：
   - Bruneton / Hillaire 2020 物理天空 4 张 LUT + L2 球谐辐照度 + 4 段分帧八面体 GGX 预滤波环境图（太阳/大气未变时整组脏跳过）；
   - 半分辨率 HZB 视界积分环境光遮蔽（GTAO + Bent Normal + 精确 Vulkan Y-flip 与纹素中心对齐 + HZB mip 0/1 宽步深度读取 + `3×3` 深度与法线双边滤波）；
   - 两级对数深度 Froxel 局部光源网格（`LightGrid`，含聚光锥/单面区域光剔除与 Wave8 归约）与世界空间发光/遮挡网格（`WorldLightGrid` `any(lo > hi)` 早退 / `WorldOccluders` `waveTotals[8]`）。
2. **MegaLights 随机多光源直接照明（`add_direct_systems`）**：
   - 在 `AsyncCompute` 上结合历史可见性引导与预曝光 BRDF 重要性构建 4 层分层 CDF（`StratifiedCdf4`，修复 LTC CCW 绕序、`DiskArea` 面积常数、去除 Karis 双重能量归一化与镜面感知 `lightInRange`），合并重复光源抽样后发射屏幕 Hi-Z + 硬件 `RayQuery` 阴影光线，经 `AsyncCompute` `FilterLightVisibility` 解调 YCoCg 时间滤波与带法线一致性门控（`< 0.75`）的视空间圆盘空间滤波支持数百盏动态投影面光源。
3. **三层协同全局光照架构（`add_indirect_systems`）**：
   - **世界层 `WorldCache`**：24 级联（$0.128\text{ m} \sim 1073\text{ km}$）毫米级整数锚点 XXHash32 空间哈希辐射缓存（含平面扇区 `worldTag` 防穿墙漏光、过渡带一致 `s -> worldParent` 查询、屏外 `WC_TERMINAL` 终态着色与尾部逆序碎片整理，去除无效 `WorldSum.outgoing.w` 全局原子，`!ray` 路径的 `LightingCache::Direct` 运行于 `AsyncCompute`）；
   - **远场方向层 `ProbeUpdate`**：泛型三段式波前追踪（`Trace -> DecodeHits -> ShadeHits`，含单面背面剔除、`65535u` 溢出守卫与 `limitRadiance(sky)`）同时驱动 32×32 八面体自适应方向性 `RadianceCache`（`sRankHist[33]` LDS 直方图 + 波前聚合 `cs_mark`/`cs_scatter` + 4 子瓦片中心 `cs_tiles`、`ProbeUpdate::Filter` 运行于 `AsyncCompute`）与带 Chebyshev 矩和视无关重定位的 `IrradianceVolume`（`fieldVisibility` 零 `0.05` 漏光下限、64 线程 `radiance_filter`、`AsyncCompute` `IrradianceIntegrate`/`IrradianceOcclusion` 与 WorldCache 救援扣减重复天空 SH）；
   - **近场屏幕层 `Gi12`**：$16\times 16$ 均匀屏幕探针 + $0.5\times$ 几何突变自适应探针池、恒定 64 射线立体角 1-拆-4 PDF 重分配（`AsyncCompute` `Gi12::{Scatter, Filter1..3}`，`cs_scatter` 先钳制后乘倍率保持精确 4× 分裂上限）、俄罗斯轮盘赌二次弹射（`GiTraceBounces` 经 `GiPush.sky` 绑定 `SkyPrefilter` 实现二次弹射天空采样并跳过零值续写 RMW）以及共享 `filterProbeBin` + Wave8 矩规约 + 寄存器内融合 L2 SH 卷积（接收面电介质 Fresnel `(1 - F)` 与 WorldCache 救援扣减天空 SH）。

- **跨特性零耦合激活**：全部照明生产系统（`LightGrid`、`WorldLightGrid`、`WorldOccluders`、`LightingCache`、`ProbeUpdate`、`Direct`、`Gi12`）均统一通过 `env.has_demand::<engine_render_core::demand::*>()` 响应开放式栈内联 `DemandSet` 需求，零封闭照明枚举依赖。

---

## 2. 真实源码目录结构

```text
crates/render-lighting/
├── build.rs              # 67 个 Slang Compute 目标 (55 常规 + 12 RayQuery RT，通过 ShaderTarget::define 注入变体宏，零单行包装着色器)
└── src/
    ├── lib.rs            # 天空大气 LUT (SkyLutDirtyKey 脏跳过) 与半分辨率 HZB GTAO 系统
    ├── pipelines.rs      # 按子特性拆分的 7 个惰性管线束 (Sky/Gtao/LightGrid/WorldGrid/Direct/Cache/Probe/Gi) 并行编译与持久化缓存
    ├── light_grid.rs     # 两级对数 Froxel 视锥光源裁剪 (400B LDS 双索引位弹出)
    ├── world_grid.rs     # WorldLightGrid 与 WorldOccluders 世界空间体素光源/遮挡索引（全部经 assert_push_abi! 校验）
    ├── direct.rs         # MegaLights 分层重要性提案、可见性追踪、主直接光与 filter.rs 时空重构 (72 B 零填充 FilterPush)
    ├── cache.rs          # 24 级联空间哈希 WorldCache (探测、尾部紧缩、多弹射追踪与父级联冷启动回填)
    ├── radiance.rs       # 泛型 ProbeUpdate<IRRADIANCE> 16 桶年龄直方图预算器与三段式波前方向辐射缓存
    ├── irradiance.rs     # 带探针重定位与 Chebyshev 方差遮挡矩的世界辐照度体积封装（IrradianceSamples 单帧瞬态池化）
    ├── gi.rs             # Gi12 均匀+自适应屏幕探针、恒定 64 射线重分配、二次弹射与融合 SH 解析
    ├── dispatch.rs       # 间接波前工作组派发辅助工具
    └── schedule.rs       # add_environment_systems / add_direct_systems / add_indirect_systems 图编排
```

---

## 3. 核心算法与数学公式

### 3.1 Hillaire 物理大气无穷散射闭合与 Jimenez 余弦加权 GTAO
- **多重散射各向同性闭合与云影蚀（`shaders/lighting/sky_atmosphere.slang`）**：在 $R_b = 6360\text{ km}, R_t = 6460\text{ km}$ 球壳大气内沿 16 个球面 Fibonacci 方向积分二次内散射 $L_2$ 与散射转移因子 $f_{\text{ms}}$（已消除冗余 `1/(4π)` 衰减并补齐云层地球本影遮挡），按几何级数求和闭合高阶散射：
  $$\Psi_{\text{ms}} = \frac{L_2}{\max(1 - 0.92\,f_{\text{ms}},\ 0.08)}$$
- **GTAO 解析视界余弦积分（`shaders/lighting/gtao_pass.slang`）**：每像素 2 条 IGN 旋转切片 $\times$ 两侧 3 步二次步进（Vulkan Y-flip `dir_v` 符号对齐、纹素中心吸附、宽步读取 HZB mip 0/1 深度缓存与薄壁厚度衰减），对法线投影倾角 $n$ 与左右最大仰角 $(h_1, h_2)$ 求精确解析积分，并由 `3×3` 深度与法线双边滤波器降噪。天空直接返回中性遮蔽。有效中心以权重 1/4 初始化，余下 8 个邻点直接采样，无工作组共享内存或同步屏障。
  $$\text{AO}_{\text{slice}} = \frac{1}{4}\Big(-\cos(2h_1 - n) + \cos n + 2h_1\sin n - \cos(2h_2 - n) + \cos n + 2h_2\sin n\Big)$$

### 3.2 24 级联空间哈希 `WorldCache`（`shaders/lighting/world_cache/world_cache*.slang`）
- 基础体素宽 $w_0 = 0.128\text{ m}$，级联层宽 $w_l = 0.128 \cdot 2^l$（$l \in [0, 23]$）：
  $$l = \operatorname{clamp}\!\left(\left\lfloor \frac{1}{2}\log_2\!\left(\frac{\|\mathbf{p}\|^2}{2.56^2}\right) \right\rfloor,\ 0,\ 23\right)$$
- 采用毫米级整数锚点哈希与 4 步线性探测 XXHash32 目录表；哈希键内编码法线量化方向与局部平面有向偏移扇区版本号 `worldTag`，从键空间隔离薄墙正反两面，消除空间哈希穿墙漏光；新分配格优先继承上一级粗父级联辐照度实现零黑斑冷启动。

### 3.3 视差重投影方向缓存与 `Gi12` 恒定 64 射线 PDF 分裂（`shaders/lighting/radiance/radiance_cache.slang`, `shaders/lighting/gi/gi_*.slang`）
- **方向探针视差重投影与能量守恒**：复用相邻探针命中点重投影至当前着色方向时直接对 `bounce + sky` 做角重采样（已移除失真的立体角雅可比 `t^2/(Rh)` 缩放避免近场过曝或衰减），并经 64 线程空间滤波与 `rcBlocked` 局部遮挡门控保持漏光隔离。
- **`Gi12` 恒定工作量重要性分裂与二次天空弹射（`GiScheduleRays` / `GiTraceBounces`）**：融合归一化时间亮度先验、`farGuide`（对未观测方向回退至探针均值）与接收面 L2 余弦瓣密度后，选出 PDF 最高的 **16 个立体角格点各 1 拆 4**（产生 64 条精细子射线，`cs_scatter` 先钳制权重再乘分裂系数保证精确 4× 上限），同时**停用 PDF 最低的 48 个格点**，使每个 $8\times 8$ 探针在零可变长度发散的前提下严格保持 $64 - 16 - 48 + 16\times 4 = \mathbf{64}$ 条射线；首跳命中后按俄罗斯轮盘赌 $p_{\text{rr}} = \operatorname{clamp}(\max_{\text{rgb}}(\rho_d), 0, 0.75)$ 追踪余弦加权二次漫反射弹射，未命中几何时经 `GiPush.sky` 采样 `SkyPrefilter` 闭合二次天空漫反射。

---

## 4. 相关文档

- 漫反射 GI À-Trous 降噪与合成：[render-denoise.md](render-denoise.md)
- 混合光线追踪反射、透射与积云合成：[render-effects.md](render-effects.md)
