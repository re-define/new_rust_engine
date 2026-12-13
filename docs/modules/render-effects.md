# render-effects · 体积雾、大气合成与粒子

[运行手册索引](../modules.md) · [包清单](../../crates/render-effects/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`Atmosphere` 使用已解析光照、天空表、阴影和场景深度。`WorldScatter` 与 `ParticleStage` 负责 GPU 点集和粒子图像。场景的 CPU 植被生成走独立的 procgen 接口。

## 执行顺序

1. `VolumetricFogInjectPass` 按体积格子和切片位置注入密度与照明。`VolumetricFogIntegratePass` 沿视线积累透射和散射，生成供屏幕合成采样的积分数据。
2. `PhysicalSkyAndVolumetricFogPass` 根据几何深度、空中透视和天空背景合成 HDR 图像。图集的切片边界应根据实际格子尺寸计算，避免相邻切片渗色。
3. 点分布阶段在 `PcgGrid` 与 `PcgScatter` 间选择，生成 `PcgPoints`。关闭 PCG 后，仍开启的粒子可以走邻近发射路径，点缓冲和 CPU 分区没有实体编号对应关系。
4. 粒子先清理能量缓冲，再由 `ParticleSimulateAndSplat` 计算粒子贡献，最后 `ParticleComposite` 混入 HDR。萤火虫和降雪使用不同模式，关闭时跳过粒子工作。

## 数据依赖

`FogInject` 读取灯光表和阴影资源，光追路径还声明 TLAS 访问。`FogIntegrate` 只消费散射结果，`Atmosphere` 等待积分结果和 `RelaxAtrous` 输出。`WorldScatter` 发布类型化点集。`ParticleClear` 建立 `ParticleEnergy`，`ParticleSplat` 写能量，`ParticleComposite` 累加到 HDR。关闭粒子后，无消费者的 GPU 点生成可被裁剪。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[lib.rs](../../crates/render-effects/src/lib.rs) · [particles.rs](../../crates/render-effects/src/particles.rs)

## 排查和验证

静态亮点分析要先排除粒子。调整雾格数量后同时检查写入尺寸、积分读取范围和最终采样，避免仅修改分派而保留旧图集布局。

分别运行 `--particles off`、`--particles snow --pcg grid` 和 `--particles fireflies --pcg scatter`。对比 CSV 中的雾和粒子 Pass，确认关闭后对应工作消失。

```powershell
cargo check --locked -p render-effects
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene highpass --benchmark 120 --gpu-profile target/render-effects.csv --gpu-overlap
```
