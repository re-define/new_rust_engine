# render-lighting · 天空、直接光与间接光

[运行手册索引](../modules.md) · [包清单](../../crates/render-lighting/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`SkyLut`、`Gtao`、`LightGrid`、`WorldLightGrid`、`DirectLighting`、`LightingCache` 和 `Gi12` 通过 [Render ECS](../../crates/engine-runtime/src/render_systems.rs) 调度。主视图输入有颜色、法线、材质槽与切线、运动、阴影和相机。输出包括直接光、间接光、可替换的环境镜面项、随机局部光分量、探针和世界表面缓存。

## 执行顺序

1. 按实际图像尺寸更新透射、多重散射、天空视图和空中透视查找表，准备实时天空照明的球谐与预过滤结果。这些表也会被大气合成读取。
2. 使用半分辨率深度层级估计 GTAO 并执行双边滤波。`ClusteredLightGridCullPass` 按空间范围裁剪局部光源，避免每像素遍历全部灯光。
3. `MegaLightsDirect` 或 `ClusteredDirect` 使用同一套灯具、BRDF 和投影开关。前者限制局部灯可见性查询次数，后者在同一候选表内逐灯计算。切换时需同时观察灯表截断、光源面积采样和局部光可见性。
4. `Gi12TraceProbes` 追踪并提出缓存候选。`PublishWorldCache` 发布胜出记录，探针经历两次过滤再解析。降噪系统随后合并两类照明。反射系统可以替换镜面环境项，玻璃再读取透射背景。

## 城区灯光怎样参与一帧

1. [提取阶段](../../crates/engine-render-core/src/snapshot/extract/lights.rs)先选全局灯，再按球体投影和 650 m 视深过滤局部灯。管灯计入半管长。超出预算时保留上一帧灯具的评分乘以 1.15，再按贡献选择，最终按实体 ID 排序。全局表预留 16 个字，计数占 1 个，方向光与半球光最多 15 盏。总表上限 2,048。
2. [光网格](../../shaders/light_grid_cull.slang)按 16×10×24 切视锥，深度对数分层。每组 32 个线程测试一个单元，先写命中位图，再前缀求和，保留索引顺序。一个 32 位字存两个 11 位索引。最后一个灯的单独亮度与满表亮度由 [Vulkan 用例](../../apps/citadel-studio/src/capture/tests/blocks.rs)核对。
3. [直接光](../../shaders/lighting_direct.slang)让无阴影点光、聚光和管灯走解析路径。密集列表仍需扫描候选和评估材质响应。最强灯按未加历史权重的响应判断，剩余预算由四路抽样和屏幕可见性记录分配，局部光每像素至多 4 次遮挡查询。支持硬件追踪时查询场景，否则可选屏幕接触测试。见[多灯原理和遮挡回归](../direct-lighting.md)。
4. [主光方向](../../crates/engine-render-core/src/snapshot/shadow.rs)取实际投影方向光。没有投影灯时优先取非投影方向灯，缺省时只构造备用方向。天空圆盘、散射、地面、次级表面和可选雾共享角半径、颜色、方向及强度。SH 的第 0 至 8 项保存漫反射环境，第 9 项保存当前主光穿过分子大气后的辐照度。相机曝光在最后显示时发生。
5. 离屏灯具由[世界光网格](../../shaders/world_light_grid.slang)独立选取。每个 4 m 单元保留四盏局部灯，覆盖相机附近 192×96×192 m。屏幕外的发光墙和非投影几何可由表面查询返回。表面照明由灯表近似，超过网格和每格预算的灯不会全部求值。

[潮汐港实测](../afterlight.md)列出灯具总量、驻留、提交与队列耗时。`--npcs` 影响机器人数量，与可见灯的预算分开。

## 替换和旁路

天空分为 `SkyTransmittance`、`SkyMultiScatter`、`SkyView`、`SkyAerial`、`SkyIrradiance` 和 `SkyPrefilter`。`GtaoSample`、`GtaoBilateral`、`LightGrid` 和 `DirectLighting` 有独立声明。仅更换直接光可用[替换示例](../system-graphs.md#扩展渲染图)。

`GiPrepare` 发布 `GiResources`。`GiTrace` 可从屏幕恢复交点，支持硬件时以 `GpuCommand::RayQuery` 声明加速结构读。`GiFilter1`、`GiFilter2` 可跳过，`GiResolve` 始终要读正确的探针。`--gi ibl` 跳过这组工作。

[缓存系统](../../crates/render-lighting/src/cache.rs)将前帧只读记录和本帧写目标分开。`ResetRadianceClaims` 清本帧竞争标志。每个探针最多发出两条候选，先写候选缓冲并原子竞争，发布时检查身份和有效期。只有匹配的表面才复用。缓存保存命中点的出射光，与本次观察路径的衰减分开。选灯蓄水池、世界辐射记录和像素历史的键、内容及失效规则也各自独立。详见[设计与实测](../rendering-progress.md)。

## 定位一个亮斑

1. 固定机位和时间，关闭粒子。保留同一组可见几何与光源，只把 `--direct mega` 切换到 `--direct clustered`。若变化随局部光源数量或采样分布改变，检查[直接光](../../shaders/lighting_direct.slang)的候选、重要性权重和可见性。
2. 保持直接光选择不变，比较 `--gi gi12` 与 `--gi ibl`。两种间接光模型本身的亮度可以不同，重点观察闪烁位置是否跟随遮挡边缘或运动物体。
3. 对比 `--radiance-cache off` 和 `--denoise off`，分别观察世界空间复用和像素重建。切镜、标准投影或分辨率变化后先看首帧，再看稳定段。检查 [重投影校验](../../shaders/history.slang)和[缓存有效性](../../shaders/world_cache.slang)。
4. 亮度在整幅图上同步改变时，继续看日夜和自动曝光。局部残留才进一步检查[降噪和历史](render-denoise.md)。`--gi ibl`、关闭降噪和关闭 TAA 分别改变不同阶段。

在[第 12 帧实例](../architecture.md#一次真实导出的读法)中，光网格与天空使用 AsyncCompute，`MegaLightsDirect` 在 Graphics 执行。看各阶段的实际批次才能判断能否与阴影工作重叠。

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
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-lighting.csv --gpu-overlap
```
