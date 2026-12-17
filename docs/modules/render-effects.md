# render-effects · 反射、透射、大气和粒子

[模块索引](../modules.md) · [包清单](../../crates/render-effects/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

湿砖要把环境镜面的一部分换成霓虹倒影，玻璃要看到前层后面的物体，空气要把远处颜色衰减成天光，雪花还要被前方屋檐挡住。这几项都可能让画面变亮，取材范围和执行位置各不相同。

## 看一次颜色交接

[逻辑依赖](../../crates/render-effects/src/schedule.rs)为反射、透射、大气和粒子分别命名。实际颜色存储会轮换。跟踪某一像素时，应查每一步录制时黑板中的 `resolved_lighting` 当前指向哪张图。

1. [反射追踪](../../crates/render-effects/src/reflections.rs#L48)需要已经合成的漫反射与直接光、单独的 `SkySpecular`、表面和视图。混合模式可以请求场景求交。只有明确要求生产缓存且后端支持时才会为反射额外申领，默认只借用已提供的缓存。
2. 追踪先写 [SpecularSignal](../../crates/engine-render-core/src/signals.rs#L70)。可选重采样还写实际射线路径，[时域滤波](render-denoise.md)可据此检查倒影端点。[合成](../../crates/render-effects/src/reflections.rs#L199)才把新颜色写到另一张图并交换句柄。命中黑墙时，结果应能比原有天空更暗。推导见[反射](../lighting/reflection.md)。
3. [透射](../../crates/render-effects/src/transmission.rs#L30)检查选项和场景是否有透射材质。生效时读到的是上一步已经交换过的颜色，写入另一张图，再交换。薄片与有体积的实心玻璃如何寻找背景见[透射与介质](../lighting/transmission.md)。若关闭反射，透射仍有上游照明可读。
4. [大气合成](../../crates/render-effects/src/lib.rs#L172)依据可见深度、天空视图和空中透视产生 HDR。可选雾在独立阶段先注入局部光和散射，再沿视线积分。即使关闭雾，仍要绘制天空并把表面结果送到 HDR。
5. [粒子阶段](../../crates/render-effects/src/schedule.rs#L109)在 HDR 上合成，之后才交给[重建和泛光](render-post.md)。这类亮点能产生镜头光晕。它们没有作为本帧早先的局部光源进入选灯表。

## PCG 点怎样变成粒子

[PcgPoints](../../crates/render-effects/src/particles.rs#L8)只提供点缓冲和数量。每个点带世界位置与整数种子。当前 [点生成](../../shaders/particles.slang#L23) 跟随相机所在格移动，使用带符号的世界格坐标求种子。`grid` 取格心，`scatter` 在格内偏移。两个相邻视图重叠的格能保留同一个发射位置，镜头轻微平移不会让整片雪重新洗牌。它与场景静态树木的世界分区相互独立。

* `ParticleClear` 清本帧能量，防止上次使用的值再被混合。
* [模拟和投影](../../shaders/particles.slang#L40)按种子和时间直接求出轨迹。雪花下落并漂移，萤火虫在发射点周围摆动。无点输入时使用相机附近的备用发射点。投影、距离淡出和深度遮挡后，把贡献按定点数原子累加，重叠时不依赖线程先后。
* [合成](../../shaders/particles.slang#L83)将能量加到 HDR。粒子关闭且没有别的点消费者时，检查 GPU 图中生成点的工作是否被裁剪。

## 替换和排查

更换点生成器时沿用 `PcgPoints` 的布局与读写声明。更换反射器时保持环境镜面可替换、路径历史可选、输出句柄正确轮换。使用硬件表面查询要像[反射](../../crates/render-effects/src/reflections.rs#L182)和[透射](../../crates/render-effects/src/transmission.rs#L89)一样登记材质、几何及灯表读取。仅把设备地址塞入着色器参数，执行图无法据此建立资源依赖。

细线停住也闪，先按[复现与定位](../lighting/validation.md)关反射对照，再固定曝光和抖动分辨打到哪里、命中颜色如何变化、后续历史是否失效。只在天空交界出现条纹，先核对大气拿到的深度和雾切片。只在雪花周围拖尾，要检查粒子合成和最终显示历史。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

## 验证

[黑墙遮住天空](../../apps/citadel-studio/src/capture/tests/optics.rs#L714)检查能否扣回环境项。[玻璃测试](../../apps/citadel-studio/src/capture/tests/optics.rs#L936)分别验证薄片、实心物和遮挡。第三条命令导出带 PCG 点和雪花的执行图，便于核对粒子阶段。

```powershell
cargo test --release --locked -p citadel-studio reflection_replaces_sky -- --ignored --test-threads=1
cargo test --release --locked -p citadel-studio transmission_separates -- --ignored --test-threads=1
cargo run --release --locked -p citadel-studio -- --scene afterlight --pcg scatter --particles snow --system-graphs target/graphs/snow
```
