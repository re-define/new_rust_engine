# render-denoise · 光照降噪与旁路

[运行手册索引](../modules.md) · [包清单](../../crates/render-denoise/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

`RelaxAtrousDenoiser` 实现 `DenoiserBackend`。它消费直接光、间接光、法线和可见性深度，向黑板登记的 `resolved_lighting` 写入供天空和雾合成读取的结果。

## 执行顺序

1. 构图时解析输入输出资源，依据实际渲染尺寸设置调度范围。输入按读取、结果按写入声明，图编译器由此安排光照和合成之间的同步。
2. `DenoiseAtrousPass` 传入尺寸、模式与资源地址。空间滤波在邻域中检查深度和法线差异，降低跨前景与背景边界的错误混合，主要处理间接光。
3. GI 探针历史和像素重投影由上游 GI 路径管理。这里的空间处理与后续 TAA 位于不同阶段。关掉 TAA 仍可单独测量光照阶段的帧间变化。
4. 选择 `Off` 时需保持下游的输入契约。运行中切换 Off 和 RelaxAtrous 还要考虑历史的重新建立，尤其是相机切换或目标尺寸变化时。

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
