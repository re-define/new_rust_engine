# render-post · 图像重建、曝光与输出映射

[运行手册索引](../modules.md) · [包清单](../../crates/render-post/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`add_post_systems` 登记重建、计量、Bloom 和映射阶段。`ImageReconstruction` 从输入尺寸的 HDR 与运动向量产生输出尺寸的 `ResolvedHdr`。原生路径沿用两张 TAA 历史，外部后端在自己的会话中保存历史，只写本帧的解析目标。最终 LDR 供交换链或离屏回读使用。

## 执行顺序

1. 在大气复用基色内存前，[ReconstructionGuides](../../crates/render-post/src/reconstruct.rs) 按需提取反向深度与屏幕速度，联合光线重建再提取四张引导图。合成 HDR 后，原生 `TaaResolvePass` 按速度与抖动重投影。选用外部提供者时同一位置只执行一次外部求值。两条路径都接收历史重置。
2. 自动模式才运行 `AutoExposureHistogramPass` 和 `AutoExposureAdaptPass`。计量时忽略非有限值和近黑，按真实时间适应。切镜、跳帧或手动恢复到自动时，过期计量不会参与混合。
3. Bloom 先预过滤再逐级降采样，然后逆序上采样合并。使用已分配的真实 mip 数量，最多六层。相邻层的读写依赖按子资源描述。
4. `CasBloomAcesTonemapPass` 合成锐化、Bloom 与色调映射，写出最终图像。离屏编码器使用输出像素，视频帧率决定每帧累计的游戏时间，编码耗时不影响步数。曝光适应用帧时间，零游戏时间不推进适应。

## 图与尺寸

`BloomPrefilterDownMip0` 与每一级 `BloomDownMipN`、`BloomUpMipN` 都是独立可替换系统。逻辑图保留最大层级，`is_enabled` 按实际纹理尺寸过滤。具体 GPU 工作只声明所读写的 mip。`Tonemap` 负责 `Ldr` 契约，图校验要求存在生产者，录制结束还要检查该帧的 LDR 目标确有写入。

主视图按协商的输入尺寸构建，历史、计量、Bloom、显示和回读按输出尺寸构建。外部路径跳过内置二次锐化。求值出错时，当前命令缓冲区补写空间解析。后续帧恢复内置降噪，等尺寸视图恢复 TAA，已缩小的视图继续空间放大，直至重建视图。详见[引导图和故障处理](../reconstruction.md)。

## 相机约定

[CameraExposure](../../crates/engine-render-core/src/exposure.rs)仅控制显示增益。自动模式采用场景曝光补偿。`--exposure fixed 0` 将增益设为 1，`fixed 1` 设为 2。物理模式使用 `EV100 = log₂(N²/t × 100/ISO)`，`--exposure physical 4 0.015625 100` 对应 EV100 10。这里不模拟光圈景深和运动模糊。比较不同照明算法时固定增益，避免屏幕亮度自动回调掩盖误差。

## 区分重投影、曝光和锐化

[时间解析](../../shaders/post_taa_aces.slang)在曝光和 Bloom 之前保存 HDR 历史，透明度通道区分天空与几何。锐化读取时间解析后的图像。修改锐化参数时不要把锐化后的高频信号重新写进历史，避免逐帧增强边缘。相机转动时天空只使用旋转，几何依赖运动向量和历史有效性。

| 症状 | 隔离方式 |
| --- | --- |
| 角色轮廓有尾迹，背景稳定 | 固定相机，比较前后显示骨骼和运动。再用关闭 TAA 的受控测试分离 GI 历史 |
| 进入拱门时整屏亮度改变 | 记录 [亮度直方图和曝光](../../shaders/auto_exposure.slang)的变化，保持太阳方向固定 |
| 极小图像报 mip 越界或奇数边缘缺色 | 分别用 16×16 和 641×359 导图，对照 [Bloom](../../shaders/bloom_pass.slang) 的上下采样层与资源尺寸 |
| 只在视频上有异常 | 先比对离屏原始帧，排除色调映射后的编码与播放问题 |

`--flicker-audit` 的数值是最终图像变化。它同时包含场景运动、曝光和各级历史，无法直接当作 TAA 的单独误差。

本包分别注册 `ReconstructionGuides` 和后处理节点。光线重建要在基色显存被 HDR 覆盖前导出引导图，后续的 `ImageReconstruction` 在完整 HDR 上调用选定后端。详见[重建接口](../reconstruction.md)。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[reconstruct.rs](../../crates/render-post/src/reconstruct.rs) · [lib.rs](../../crates/render-post/src/lib.rs)

## 排查和验证

小尺寸或奇数分辨率特别容易暴露 mip 越界和边缘覆盖不足。调试光斑时要区分 HDR 输入异常和 Bloom 放大，避免一次调整多个滤镜。

使用 16×16 和 641×359 离屏基准，配合同步验证检查 Bloom 子资源屏障。录像路径需要偶数宽高。用禁用 TAA 的专门测试隔离光照噪声。

```powershell
cargo check --locked -p render-post
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-post.csv --gpu-overlap
```
