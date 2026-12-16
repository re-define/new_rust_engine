# render-effects · 反射、透射、大气与粒子

[运行手册索引](../modules.md) · [包清单](../../crates/render-effects/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

[反射](../../crates/render-effects/src/reflections.rs)读取已解析照明、几何、天空镜面贡献和由本帧发布的表面与方向缓存。[透射](../../crates/render-effects/src/transmission.rs)读取前表面颜色和光学参数。它们通过黑板交换两张已有的光照图。`Atmosphere` 合成 HDR，`WorldScatter` 与 `ParticleStage` 按需提供粒子。

## 执行顺序

1. `ReflectionTrace` 默认在设备支持时直接追踪硬件几何。`--rays mega` 保留屏幕优先并让硬件补足低置信度命中。真实命中可以复用屏内辐射、World Cache，或求值实际材质和光源。较粗糙的波瓣在近段无遮挡、八角探针都有效时才插值[远场方向光](../world-cache.md)。默认先执行 `TemporalReflections`，启用[联合光线重建](../reconstruction.md)时保留当帧样本和反射距离，交给后续重建。`ReflectionComposite` 加上置信度乘以命中项和环境镜面项的差值。黑色命中依然能遮挡天空。
2. `Transmission` 检查本帧绑定。对透明 PBR 介质计算菲涅耳、折射和 Beer 吸收。平行薄片使用标注厚度，闭合体追到同实例出口，限定相继三层，最多两次额外内部反射。屏幕模式只读方向和深度吻合的可见背景。细节见[分层透射](../rendering-progress.md)。
3. `AtmosphereComposite` 按深度合成天空与大气透视。默认 `--clouds clear --fog off`，不生成云场，不执行 `VolumetricFogInjectPass` 或 `VolumetricFogIntegratePass`。使用 `--clouds scene` 或 `--fog scene` 才会请求相应工作。
4. `PcgGrid` 或 `PcgScatter` 生成 `PcgPoints`。关闭 PCG 时粒子仍可使用邻近发射器。点缓冲与世界分区的实体编号独立。
5. `ParticleClear` 清理能量缓冲，`ParticleSimulateAndSplat` 写入粒子贡献，`ParticleComposite` 在图像重建和 Bloom 之前合成。关闭粒子时，没有消费者的点生成可被裁剪。

## 湿地面的反射为什么会闪

若停住相机后整片蓝光仍跳变，先区分照度与灯带倒影。画外 NPC 会改变邻近遮挡版本，历史重置会影响未命中反射的像素。参看[固定镜头对照和测量方法](../stationary-lighting.md)。以下讨论灯带本身。

粗糙表面的反射锥在屏幕上覆盖多个像素。夜市的一条窄灯带比地面亮得多。当投影抖动让五个采样点中的一个刚好扫过灯带时，算术平均会让地面突然变亮。下一帧那个点离开灯带，地面又暗下来。此时反射距离可以完全正确。

[反射锥采样](../../shaders/reflection_filter.slang)继续使用中心和上下左右五个位置。中心基础权重为 2，其他点为 1。每个位置的权重再除以 `1 + 0.25 × 线性亮度`，用加权颜色和除以权重和。RGB 共用一个权重以保留色相。若所有点同色，归一化后颜色不变，即使整面都是高亮霓虹。只有一个极亮点时，它对整个波瓣的影响会减弱。代价是很窄的真实高光也可能变暗。

该处理位于 [screenLight](../../shaders/reflections.slang)，所有重建方案共享。它没有增加取样次数，也不改几何命中、置信度、遮挡和环境镜面项。参见[实测对照](../reconstruction.md#反射闪烁的定位与代价)。

启用 [`--restir reflection`](../sampling.md) 时，粗糙波瓣用单位方形坐标做时间和空间重采样。[方向提议](../../shaders/restir_reflections.slang)只影响本次测量。`SpecularSignal.paths` 传递实际追踪的方向与帧号，供反射重建检查命中点。镜面维持确定方向，关闭实验时用独立的编译入口。

### 硬件模式下近处倒影为什么会变短

在花箱附近，反射强度已经按底层材质与清漆各自的粗糙度衰减。旧的硬件补射还按亮度和粗糙度压低命中置信度。混合模式里，屏幕先测到的灯管保留全权重。切换成纯硬件求交后，即使灯管和地面只隔几十厘米也会再暗一次。只减小射线偏移量没有改善。

现在对前 1 米内的真实表面保留波瓣算出的完整贡献，在 1 至 2 米间平滑过渡到原远段权重。远段预算为零时让硬件在 2 米处结束求交，仍可看见近处障碍和发光条。其他情况保留原来的远段、方向缓存和几何续查。`--rays hardware` 下仍允许**命中后**复用同一表面的屏幕着色。

[花箱实机回归](../../apps/citadel-studio/src/capture/tests/optics/market.rs)分别读出靠墙的一段灯带和左右等宽的地砖。每组 224 帧，要求灯带的蓝通道均值超过邻砖均值至少 15 级。还要测每像素时间标准差和短时反向跳变，避免靠抹平细节来降低闪烁。

## 数据依赖

屏幕反射和透射依赖 Vis64、材质槽、法线和颜色。硬件分支还声明 TLAS、图元属性、材质程序与世界光网格。`--rays screen` 可固定回退能力。光照和透射图位于不同别名区，后续 HDR 复用已经读完的 GBuffer 颜色区。切换功能时总是从 `resolved_lighting` 取得最近一次有效结果。

## 拆分雾、天空和粒子的贡献

[雾注入](../../shaders/volumetric_fog.slang)处理体积格点的局部量，积分阶段积累视线上的光和透射。若雾在运动中出现水平条纹，先比较同一深度附近相邻切片和纹理边界，再检查阴影可见性。若只在远景和天空交界处出现，优先检查大气合成使用的可见深度。

| 配置 | 希望隔离的工作 | 需要保留的控制量 |
| --- | --- | --- |
| `--particles off` | 停止粒子清理、散布与合成路径 | 保留相同 PCG、天空、时刻和相机 |
| `--particles fireflies` 或 `snow` | [模拟与写入能量](../../shaders/particles.slang)的模式差异 | 固定 PCG 点、输出分辨率和直接光 |
| `--pcg off` | 去掉 GPU 点缓冲输入，允许粒子使用备用发射方式 | Afterlight 的静态植被已由 Blender 布置，仍参与渲染 |

`ParticleClear` 初始化本帧中间缓冲，`ParticleSplat` 累加贡献，`ParticleComposite` 与 HDR 合成。新增粒子模式要检查关闭再开启、无点输入和非整工作组尺寸，避免读取上次启用时留下的能量。

反射、透射和雾按启用模式汇报各自的查询需求。光追分支通过 `secondary_reads` 登记表面、材质和灯网格缓冲。反射追踪输出信号，反射合成才写入与雾共用临时内存的目标。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[schedule.rs](../../crates/render-effects/src/schedule.rs) · [reflections.rs](../../crates/render-effects/src/reflections.rs) · [transmission.rs](../../crates/render-effects/src/transmission.rs) · [lib.rs](../../crates/render-effects/src/lib.rs) · [粒子](../../crates/render-effects/src/particles.rs) · [折射公式](../../shaders/dielectric.slang) · [透射路径](../../shaders/transmission.slang) · [天空和大气](../../shaders/sky_effects.slang)

## 排查和验证

静态亮点分析要先排除粒子。调整雾格数量后同时检查写入尺寸、积分读取范围和最终采样，避免仅修改分派而保留旧图集布局。

分别运行 `--particles off`、`--particles snow --pcg grid` 和 `--particles fireflies --pcg scatter`。对比 CSV 中的雾和粒子 Pass，确认关闭后对应工作消失。

```powershell
cargo check --locked -p render-effects
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-effects.csv --gpu-overlap
```
