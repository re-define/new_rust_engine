# render-denoise · 光照降噪与旁路

[运行手册索引](../modules.md) · [包清单](../../crates/render-denoise/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`RelaxAtrousDenoiser` 以 `RelaxAtrous` 名称实现 `RenderSystem`，在间接光解析与大气合成之间运行。它消费直接光、间接光、法线和可见性深度，向黑板登记的 `resolved_lighting` 写入供天空和雾合成读取的结果。

## 执行顺序

1. 构图时解析输入输出资源，依据实际渲染尺寸设置调度范围。输入按读取、结果按写入声明，图编译器由此安排光照和合成之间的同步。
2. `DenoiseAtrousPass` 传入尺寸、模式与资源地址。空间滤波在邻域中检查深度和法线差异，降低跨前景与背景边界的错误混合，主要处理间接光。
3. GI 探针历史和像素重投影由上游 GI 路径管理。这里的空间处理与后续 TAA 位于不同阶段。关掉 TAA 仍可单独测量光照阶段的帧间变化。
4. 选择 `Off` 时需保持下游的输入契约。运行中切换 Off 和 RelaxAtrous 还要考虑历史的重新建立，尤其是相机切换或目标尺寸变化时。

## 历史和依赖

`GiFilter1`、`GiFilter2` 负责探针域，`RelaxAtrous` 负责屏幕域。旁路时仍需要一份可供 `Atmosphere` 读取的合成结果。替换 `RelaxAtrous` 时保留 `ResolvedLighting` 输出，并核对 GPU 图中的颜色、法线及可见性读写。定位运动残影应一起查看蒙皮切片、前一模型变换、GI 历史和 TAA 的拒绝条件。

## 具体滤波范围

[空间滤波器](../../shaders/denoise_atrous.slang)每次读取中心直接光和间接光。开启时在间接光上取步距为两个像素的 3×3 邻域，中心权重为 1，周边权重乘以核权重、法线点积的 16 次方和位置距离衰减。缺少有效法线或位置的相邻样本跳过。输出保留中心直接光，加上归一化后的间接光。此处只有一次屏幕空间滤波，直接高光的噪点不会被这一步单独抹掉。

`Off` 时输出中心两项之和。上游 [GI 系统](../../crates/render-lighting/src/gi.rs)也依据降噪模式选择是否启用探针过滤与历史，因此开关前后的差异包含多个阶段。要单独测空间核，需在同一份输入上旁路该核。

## 如何读静态回归

[gi_history_reduces_stationary_noise_without_taa](../../apps/citadel-studio/src/capture/tests.rs)在 Highpass 以 642×362 运行，停用粒子与 TAA，固定时间步为零、关闭抖动。按关、开、关、开顺序各执行 32 帧，对每组后 16 帧的 15 个相邻帧对计算每通道绝对差均值。本次结果为 4.0643、3.0681、4.0825、3.0568 个 8 位色阶。这个指标反映静态稳定性。移动角色、细枝和新显露区域还需用运动序列检查残影与细节。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[lib.rs](../../crates/render-denoise/src/lib.rs)

## 排查和验证

局部光斑既可能来自上游异常辐亮度，也可能是错误几何历史。静止帧对比有助于确认降噪生效，快速运动还要检查轮廓泄漏和拖影。

实机测试在 642×362 分辨率下关闭 TAA，按关闭、开启、关闭、开启的顺序采样四轮，各取后半段 16 帧。要求两次开启所得平均绝对 RGB 差都更低。

```powershell
cargo check --locked -p render-denoise
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene highpass --benchmark 120 --gpu-profile target/render-denoise.csv --gpu-overlap
```
