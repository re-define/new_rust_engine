# render-denoise · 光照降噪与旁路

[运行手册索引](../modules.md) · [包清单](../../crates/render-denoise/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

[Temporal](../../crates/render-denoise/src/temporal.rs)处理主光阴影、随机直接光和反射。漫反射间接光由[探针与像素解析](../../crates/render-lighting/src/gi.rs)先重建，`RelaxAtrousDenoiser` 最后合成直接光与间接光。光照各自的历史在最终 TAA 之前更新。

## 执行顺序

1. `TemporalShadow` 在直接光前以十字邻域限制主光可见率。无主光或关闭投影时跳过。
2. `TemporalDirect` 按信号类型分别处理两种波瓣。随机选灯用四点重投影、亮度矩和 3×3 邻域裁剪，`SpatialDirect` 根据方差和历史置信度执行 4 或 8 点滤波。灯表完整但阴影需要采样时，每个波瓣用未遮挡亮度估计可见率，检查短期与长期差异，较大突变时查看同一表面的空间支持。此时 `SpatialDirect` 只执行差量合成。两类记录各有标记，不能混合。详见[直接光重建与实测](../direct-lighting.md)。
3. `GiScatterDirections` 对同一方向格求辐射度和亮度二阶矩。`GiFilter1` 至 `GiFilter3` 在同一世界方向上过滤，对应 GPU 报表中的 `Gi12Filter1` 至 `Gi12Filter3`，`GiIntegrate` 还原归一化辐照度，`Gi12Resolve` 在漫反射颜色调制前插值，按亮度方差和局部遮挡版本决定跨帧重用。[间接光重建](../world-cache.md)给出计算依据。之后 `DenoiseAtrousPass` 负责屏幕空间保边合成。
4. [TemporalReflections](../../shaders/reflection_denoise.slang)先以投影波瓣约束同表面 3×3 邻域，再结合虚像与接收面运动，分别验证四个历史位置的接收面和三维命中点。离屏速度未知时缩短历史。反射合成把不稳定程度传给最终 TAA。

## 历史和依赖

[公共历史检查](../../shaders/sampling/validation.slang)与[逐信号重建](../../shaders/temporal.slang)分开。当前 UV 减去无抖动速度，再校正两帧投影抖动差。帧号、视图、分辨率、算法、几何历史、法线与表面身份都需匹配。阴影和反射各两份 16 B/像素的历史，1080p 每路约 63.28 MiB。直接光两代各 32 B/像素，共约 126.56 MiB。按使用情况建立。`--denoise off` 旁路各路时间重建和间接光空间滤波。TAA 和世界缓存仍分别受自己的开关控制。

[光线重建](../reconstruction.md#为什么-rr-仍保留-gi-积分)启用时，`RenderConfig::denoiser()` 让三个 `Temporal` 系统和 `SpatialDirect` 跳过，`DenoiseAtrousPass` 仍承担颜色合成。`integrate_probes()` 单独控制 GI 探针和像素积分。外部后端在 HDR 合成之后同时完成抗锯齿与降噪。只启用超分或 DLAA 不影响这些内置滤波器。

启用[实验反射采样](../sampling.md)时，前后帧的光线可能偏离理想镜面。重建通过[路径记录](../../shaders/specular_path.slang)读取实际方向并验证帧号。命中变化时只拒绝对应的反射，不把失效标记扩大到整块地面。切换方向来源会重置对应的颜色历史。

## 具体滤波范围

[空间滤波器](../../shaders/denoise_atrous.slang)每次读取中心直接光和间接光。开启时在间接光上取步距为两个像素的 3×3 邻域，中心权重为 1，周边权重乘以核权重、法线点积的 16 次方和位置距离衰减。缺少有效法线或位置的相邻样本跳过。输出保留中心直接光，加上归一化后的间接光。此处只有一次屏幕空间滤波，直接高光的噪点不会被这一步单独抹掉。

`Off` 时输出中心两项之和。上游 [GI 系统](../../crates/render-lighting/src/gi.rs)也依据降噪模式选择是否启用探针过滤与历史，因此开关前后的差异包含多个阶段。要单独测空间核，需在同一份输入上旁路该核。

## 如何读静态回归

[固定镜头测试](../../apps/citadel-studio/src/capture/tests.rs)使用 642×362 和 0 名 NPC，停用粒子、TAA 和抖动。每组预热后比较连续 15 帧对的每通道绝对差。另有[受控光照测试](../../apps/citadel-studio/src/capture/tests/optics.rs)，可分离可见性、离屏发光体、反射物移动与曝光。测试均值不会显示稀疏坏点的位置，应同时查看高分位和图像。

[信号约定](../../crates/engine-render-core/src/signals.rs)定义可选导引图和历史对。需要读两帧时，`PixelHistory::read_pair` 只为有效的上一帧登记读访问，首次使用的旧地址为零。向本帧输出历史的工作另行声明写入。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[schedule.rs](../../crates/render-denoise/src/schedule.rs) · [temporal.rs](../../crates/render-denoise/src/temporal.rs) · [lib.rs](../../crates/render-denoise/src/lib.rs)

## 排查和验证

局部光斑既可能来自上游异常辐亮度，也可能是错误几何历史。静止帧对比有助于确认降噪生效，快速运动还要检查轮廓泄漏和拖影。

实机测试在 642×362 分辨率下关闭 TAA，按关闭、开启、关闭、开启的顺序采样四轮，各取后半段 16 帧。要求两次开启所得平均绝对 RGB 差都更低。

```powershell
cargo check --locked -p render-denoise
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-denoise.csv --gpu-overlap
```
