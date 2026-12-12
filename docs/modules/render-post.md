# render-post · 时间抗锯齿、曝光与输出映射

[运行手册索引](../modules.md) · [包清单](../../crates/render-post/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

`TaaAndAcesPostStage` 接收 HDR、运动向量、前后两份 TAA 历史、曝光状态和 Bloom 金字塔。输出供交换链或离屏回读使用的 LDR 图像。

## 执行顺序

1. `TaaResolvePass` 按运动向量和抖动关系重投影历史，生成当前解析结果和下一帧历史。发生摄像机跳变或历史尺寸变化时检查历史有效标记。
2. `AutoExposureHistogramPass` 汇总亮度分布，`AutoExposureAdaptPass` 更新曝光。突然进入树荫可能带来整体亮度改变，与单个像素的高频振荡要分开测量。
3. Bloom 先预过滤再逐级降采样，然后逆序上采样合并。使用已分配的真实 mip 数量，最多六层。相邻层的读写依赖按子资源描述。
4. `CasBloomAcesTonemapPass` 合成锐化、Bloom 与色调映射，写出最终图像。离屏编码器使用输出像素，视频帧率和编码耗时不参与游戏固定步选择。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[lib.rs](../../crates/render-post/src/lib.rs)

## 排查和验证

小尺寸或奇数分辨率特别容易暴露 mip 越界和边缘覆盖不足。调试光斑时要区分 HDR 输入异常和 Bloom 放大，避免一次调整多个滤镜。

使用 16×16 和 641×359 离屏基准，配合同步验证检查 Bloom 子资源屏障。录像路径需要偶数宽高。用禁用 TAA 的专门测试隔离光照噪声。

```powershell
cargo check --locked -p render-post
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene highpass --benchmark 120 --gpu-profile target/render-post.csv --gpu-overlap
```
