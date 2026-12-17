# render-post · 从场景 HDR 到显示颜色

[模块索引](../modules.md) · [包清单](../../crates/render-post/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

这个包处理相机最后看见的图像。间接光、倒影和空气已经由上游求好。这里先恢复显示尺寸的稳定颜色，再决定哪些亮度进入泛光、全图采用多大增益，以及如何压到显示范围。场景里的墙不会再读到这一步产生的光晕。

## 两种尺寸，两次交接

[默认装配](../../crates/engine-runtime/src/render_systems.rs#L34)分开注册重建导引和最终后处理。前者可以在表面、运动和光线信号就绪后生成。后者还要等大气与粒子完成 HDR。

| 阶段 | 尺寸和输入 | 交给下一步 |
| --- | --- | --- |
| [导引](../../crates/render-post/src/reconstruct.rs#L43) | 渲染输入尺寸的可见性、材质、运动，按需加镜面与间接光信号 | 深度、指向前帧的像素位移和可选光线导引 |
| [重建](../../crates/render-post/src/lib.rs#L230) | 当前 HDR，原生分支还可取上次显示的 HDR | 显示尺寸的 `ResolvedHdr` |
| [曝光与泛光](../../crates/render-post/src/lib.rs#L110) | 两路分别读同一份重建结果 | 曝光状态、亮区多级图 |
| [显示](../../shaders/post_taa_aces.slang#L194) | 已稳定的颜色、光晕和相机增益 | `Ldr`，供后续显示或读回 |

## 先稳定运动，再做显示变换

* **原生**　[TAA](../../shaders/post_taa_aces.slang#L77)用运动找前帧，对天空改用方向投影。用当前邻域限制旧颜色，依据运动和局部对比度调混合。切镜或找不到前帧时从本帧开始。历史图在显示映射前保存。
* **外部后端**　[构造求值参数](../../crates/render-post/src/reconstruct.rs#L137)传入颜色、深度、运动、抖动、时间和重置标志。光线重建还要反照率、法线与粗糙度、命中距离和遮挡变化等导引。已做独立时域滤波的镜面信号会在[入口校验](../../crates/render-post/src/reconstruct.rs#L110)被拒绝。速度的正负、坐标单位和实际接管范围见[图像重建](../lighting/reconstruction.md)。
* **尺寸仍不同且外部求值不可用**　[SpatialResolve](../../crates/render-post/src/reconstruct.rs#L155)保留显示尺寸，用空间采样写满输出。检查[设备初始化与失败恢复](render-ngx.md)，避免把这个结果当成外部算法的质量。

## 为什么固定镜头下的细倒角会闪

当投影小于一像素时，某个抖动相位可能恰好让一整排采样点落在倒角上。即使几何和灯光没变，当前 3×3 邻域也可能只有亮的一侧。把历史硬拉到当前邻域的下界，会在一帧内把一段暗边拉亮。下一帧采样又落回平面，亮线随即消失。

原生 TAA 的[历史限制](../../shaders/camera_response.slang#L72)为这种情况多看一次采样。只有启用抖动、重投影有效、表面提示一致、运动很小的像素才会放宽第一次单向越界。本帧的颜色仍按权重参与累积。下一次仍向同一方向越界，就恢复常规裁剪。速度从 0.01 到 0.09 像素逐渐取消这项宽限。着色阶段确认的真实亮度变化同样会缩短宽限。

[历史编码](../../shaders/camera_response.slang#L35)复用原有 RGBA16F 的 alpha。小于 0.5 仍表示天空，0.5 表示没有可用表面提示。其他值用六个半精度指数区间编码 32 个表面桶、三种越界方向和 64 级对比度。按像素读取这份记录，不能对编码做线性插值。桶可能冲突，只能用于这次短暂的放宽，不能证明两帧的物体身份相同。该逻辑不改变 GI、反射或外部重建后端自己的历史。

用 [Afterlight 对照实验](../clod.md) 区分三类变化。先看关闭抖动时的深度与覆盖，再看启用抖动后相邻像素是否同步跳变，最后单独检查直接光与间接光的真实变化。

## 曝光和泛光怎样会合

1. 自动曝光才有直方图和适应。[目标亮度](../../shaders/auto_exposure.slang#L45)在对数亮度上舍去极端值，得到一个全图目标。[明暗适应](../../shaders/camera_response.slang#L18)让增益随时间靠近目标。固定或物理相机模式直接提供增益。
2. [泛光提取](../../shaders/bloom_pass.slang#L24)以连续阈值保留亮区。逐层降采样扩大影响范围，再上采样加回。每层能独立调度，实际图像太小时只运行存在的层。泛光读重建后的线性颜色，因此改变显示增益与提高灯源本身能量会产生不同光晕。
3. [色调映射](../../shaders/post_taa_aces.slang#L194)按路径对非天空表面做可选锐化，加入光晕、应用增益，最后压缩亮度并编码。外部重建和空间放大路径跳过这里的内置锐化。曲线与虚幻的差异见[相机与输出](../lighting/output.md)。

## 替换或排查

替换抗锯齿后端时，应通过[ReconstructionProvider](../../crates/engine-render-core/src/reconstruction.rs#L71)协商输入尺寸、采样周期和重置。只替换泛光时，保留分级图的实际子资源读写，让执行图知道哪一层已经就绪。

转头后全街变暗，先锁 `--exposure fixed 0`。路灯边缘有白圈，分别检查重建前后 HDR 和泛光首层。角色手指后拖着亮线，先核对[蒙皮运动](render-material.md)，再判断是反射历史还是最终 TAA 保留了旧像素。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

## 验证

[曝光切换](../../apps/citadel-studio/src/capture/tests/optics.rs#L890)验证增益只应用一次。[后端失败测试](../../apps/citadel-studio/src/capture/tests/optics/reconstruction.rs#L149)检查启动和逐帧求值两类失败。

```powershell
cargo test --release --locked -p citadel-studio display_exposure_is_applied_once -- --ignored --test-threads=1
cargo test --release --locked -p citadel-studio startup_and_evaluation_failure -- --ignored --test-threads=1
```
