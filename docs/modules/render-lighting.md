# render-lighting · 天空、直接光与间接光

[运行手册索引](../modules.md) · [包清单](../../crates/render-lighting/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`SkyLut`、`Gtao`、`LightGrid`、`DirectLighting` 和 `Gi12` 分别实现 `RenderSystem`。输入来自场景光源表、表面缓冲、遮挡、运动向量和阴影掩码。输出直接光与间接光供后续滤波。

## 执行顺序

1. 按实际图像尺寸更新透射、多重散射、天空视图和空中透视查找表，准备实时天空照明的球谐与预过滤结果。这些表也会被大气合成读取。
2. 使用半分辨率深度层级估计 GTAO 并执行双边滤波。`ClusteredLightGridCullPass` 按空间范围裁剪局部光源，避免每像素遍历全部灯光。
3. 直接光路径根据模式选择 `MegaLightsDirect` 或 `ClusteredDirect`。前者使用引导和可见性历史进行采样，后者按分簇光源列表求值。切换时要同时检查参与计算的灯光数量和随机噪声。
4. GI 路径初始化历史及哈希表，执行 `Gi12TraceProbes`、两轮探针过滤和 `Gi12Resolve`。运动向量和表面信息用于重投影与拒绝不匹配的样本。IBL 路径提供单独的间接光选择。

## 替换和旁路

天空分为 `SkyTransmittance`、`SkyMultiScatter`、`SkyView`、`SkyAerial`、`SkyIrradiance` 和 `SkyPrefilter`。`GtaoSample`、`GtaoBilateral`、`LightGrid` 和 `DirectLighting` 有独立声明。仅更换直接光可用[替换示例](../system-graphs.md#扩展渲染图)。

`GiPrepare` 在黑板发布 `GiResources`，`GiClear` 清理哈希索引，`GiTrace` 根据设备能力选择追踪方式。支持光追时使用 `GpuCommand::RayQuery` 声明加速结构读取。`GiFilter1`、`GiFilter2` 可在关闭降噪时跳过，`GiResolve` 仍要读取正确的探针结果。IBL 模式跳过这组 GI12 工作。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[lib.rs](../../crates/render-lighting/src/lib.rs) · [gi.rs](../../crates/render-lighting/src/gi.rs)

## 排查和验证

动态角色出现亮斑时分别切换直接光和 GI，检查历史是否被错误接受、能量是否集中在少数探针。光源总数相同也可能因可见区域和材质不同而产生不同采样负担。

对照 `--direct mega --gi gi12` 和 `--direct clustered --gi ibl`。定位单个变量时一次只改一个选项。运行 `gi_history_reduces_stationary_noise_without_taa` 测量固定镜头变化。

```powershell
cargo check --locked -p render-lighting
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene highpass --benchmark 120 --gpu-profile target/render-lighting.csv --gpu-overlap
```
