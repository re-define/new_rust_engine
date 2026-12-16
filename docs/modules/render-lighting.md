# render-lighting · 天空、直接光与间接光

[运行手册索引](../modules.md) · [包清单](../../crates/render-lighting/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`SkyLut`、`Gtao`、`LightGrid`、`WorldLightGrid`、`WorldOccluders`、`DirectLighting`、`LightingCache`、`RadianceCache` 和 `Gi12` 通过[本包调度表](../../crates/render-lighting/src/schedule.rs)注册到 Render ECS。输入包括颜色、法线、材质槽与切线、运动、阴影和相机。输出包括直接光、间接光、可替换的环境镜面项、随机局部光分量、屏幕探针、世界表面缓存和方向缓存。

## 执行顺序

1. 按实际图像尺寸更新透射、多重散射、天空视图和空中透视查找表，准备实时天空照明的球谐与预过滤结果。这些表也会被大气合成读取。
2. 使用半分辨率深度层级估计 GTAO 并执行双边滤波。按需发布 `CameraLightGrid`。主表超过 128 项时先由 `ClusteredLightGridParents` 每边 4 格生成保守位图。`ClusteredLightGridCullPass` 按原顺序精筛，低灯数时直接从主表开始。
3. `MegaLightsGenerate` 先选择相容代表并生成紧凑工作队列。可选的 `ResampleLocalLights` 合入已验证的灯样本。`MegaLightsVisibility` 间接追踪。`FilterLightVisibility` 和可选世界发布阶段更新下帧提示。最终 `MegaLightsDirect` 或 `ClusteredDirect` 使用同一套灯具、BRDF 和投影开关。前者限制局部灯可见性查询次数，后者在同一候选表内逐灯计算。切换时需同时观察灯表截断、光源面积采样和局部光可见性。
4. `PrepareWorldCache` 到 `PublishWorldCache` 完成表面采样、离屏直接光和跨交点回传。`GiPlaceUniform` 放基础探针，`GiMarkAdaptive` 找支持不足的接收点，`GiSpawnAdaptive` 去重并补点。
5. `RadianceMark` 从屏幕探针请求空间探针，没有种子时从可见接收面生成独立请求。`RadianceRank`、`RadianceBudget`、`RadianceCompact` 决定本帧更新，`RadianceTrace` 写入方向光照和深度。
6. `GiScheduleRays` 把有效方向压紧为 GPU 队列。`GiResample` 可在保留预算的前提下选择格内相位。`Gi12TraceProbes` 默认在支持的设备上先用硬件求交，确认后尝试屏幕着色复用和表面缓存，近段未命中才尝试方向缓存，`GiTraceBounces` 独立追踪未完成的反弹。`GiScatterDirections` 保留 8×8 方向格，各自存储能量、距离、方差和年龄。可选三轮方向滤波之后才执行 `GiIntegrate`，`GiResolve` 负责像素重建和光线重建输入。反射替换镜面环境项，玻璃再读取透射背景。

## 城区灯光怎样参与一帧

1. [提取阶段](../../crates/engine-render-core/src/snapshot/extract/lights.rs)先选全局灯，再按球体投影和 650 m 视深过滤局部灯。管灯计入半管长。超出预算时保留上一帧灯具的评分乘以 1.15，再按贡献选择，最终按实体 ID 排序。全局表预留 16 个字，计数占 1 个，方向光与半球光最多 15 盏。总表上限 2,048。
2. [光网格](../../shaders/light_grid_cull.slang)按 16×10×24 切视锥，深度对数分层。每组 32 个线程测试一个单元，先写命中位图，再前缀求和，保留索引顺序。一个 32 位字存两个 11 位索引。最后一个灯的单独亮度与满表亮度由 [Vulkan 用例](../../apps/citadel-studio/src/capture/tests/blocks.rs)核对。
3. [直接光](../../shaders/lighting_direct.slang)让无阴影点光、聚光和管灯走解析路径。密集列表仍需扫描候选和评估材质响应。最强灯按未加历史权重的响应判断，剩余预算由统一累积分布上的分层位置与可见性记录分配。`--light-samples 1|2|4` 控制预算，每个代表或补算包的局部光至多 4 次遮挡查询。支持硬件追踪时查询场景，否则可选屏幕接触测试。见[多灯原理和遮挡回归](../direct-lighting.md)。
4. [主光方向](../../crates/engine-render-core/src/snapshot/shadow.rs)取实际投影方向光。没有投影灯时优先取非投影方向灯，缺省时只构造备用方向。天空圆盘、散射、地面、次级表面和可选雾共享角半径、颜色、方向及强度。SH 的第 0 至 8 项保存漫反射环境，第 9 项保存当前主光穿过分子大气后的辐照度。相机曝光在最后显示时发生。
5. 离屏灯具由[世界光网格](../../shaders/world_light_grid.slang)独立选取。每个 4 m 单元保留四个强候选和最多十二个随机尾部候选，用尾部总体和入选数之比补偿能量。[离屏命中着色](../../shaders/hit_lighting.slang)对漫反射命中再选至多一个需要投影的局部灯做硬件遮挡测试。覆盖相机附近 192×96×192 m。
6. [遮挡物版本](../../shaders/world_occluders.slang)按实例的稳定身份、变换和范围在邻近格子累加签名。灯和接收面都静止时，把中间的墙挪开也能使局部历史失效。提供给已重测的屏幕 GI 和反射的版本独立于移动遮挡列，实际命中变化在路径级验证。详见[固定机位实测](../stationary-lighting.md)。

[潮汐港实测](../afterlight.md)列出灯具总量、驻留、提交与队列耗时。`--npcs` 影响机器人数量，与可见灯的预算分开。

## 替换和旁路

[公共采样框架](../sampling.md)说明 `LightProposals`、`ProbeRayQueue`、`ProbeRayPhases` 的读写约定。`--restir off` 使用默认候选。`--restir di,gi` 在两个阶段启用独立的蓄水池历史。关闭颜色滤波后仍可用上一帧方向来提议本帧射线。

天空分为 `SkyTransmittance`、`SkyMultiScatter`、`SkyView`、`SkyAerial`、`SkyIrradiance` 和 `SkyPrefilter`。`GtaoSample`、`GtaoBilateral`、`LightGrid`、`MegaLightsGenerate`、`MegaLightsVisibility` 和 `DirectLighting` 有独立声明。仅更换直接光可用[替换示例](../system-graphs.md#扩展渲染图)。

`GiPrepare` 准备 `GiResources`。通过 `DispatchSize::indirect` 指定参数缓冲，`reads_tlas` 独立声明加速结构读。`GiFilter1`、`GiFilter2`、`GiFilter3` 可跳过，`GiResolve` 仍会从积分后的探针重建。`--gi ibl` 跳过漫反射探针。默认反射只读已有缓存，`--reflection-cache request` 可单独申请缓存。

[表面缓存](../../crates/render-lighting/src/cache.rs)只向消费者发布 `LightingCacheFrame`。[方向缓存](../../crates/render-lighting/src/radiance.rs)独立发布 `DirectionalCache`。未注册、关闭或缺少能力时，相应地址为零，当前帧的表面着色仍然可用。不要把点灯提示、表面辐射度、空间探针和像素历史当成同一种记录。详见[逐阶段说明、源代码对照和实测](../world-cache.md)。

[世界灯网格](../../crates/render-lighting/src/world_grid.rs)只消费汇总需求。替换直接光或 GI 时在 `request_resources` 中声明是否需要灯、遮挡修订和光追表面。关掉 GI 后，反射仍能独立请求修订。具体差异和夜市测量见[与虚幻的对照](../lighting-comparison.md)。

## 定位一个亮斑

1. 固定机位和时间，关闭粒子。用 `--light-guide screen|world|off` 分别观察屏幕提议、带空间记录验证的提议和不参考历史的提议。后者仍保留降噪需要的观测。详见[灯光提议缓存](../direct-lighting.md#为什么再试一层世界可见性)。保留同一组可见几何与光源，只把 `--direct mega` 切换到 `--direct clustered`。若变化随局部光源数量或采样分布改变，检查[直接光](../../shaders/lighting_direct.slang)的候选、重要性权重和可见性。
2. 保持直接光选择不变，比较 `--gi gi12` 与 `--gi ibl`。两种间接光模型本身的亮度可以不同，重点观察闪烁位置是否跟随遮挡边缘或运动物体。
3. `--radiance-cache auto` 包含可用的两层缓存，`world` 只用表面，`directional` 只用远场，`off` 只保留屏幕和完整交点求值。另测 `--denoise off` 排除时间重建。切镜、投影或分辨率变化后先看首帧，再看稳定段。检查[重投影](../../shaders/sampling/validation.slang)和[表面判定](../../shaders/world_cache.slang)。
4. 亮度在整幅图上同步改变时，继续看日夜和自动曝光。局部残留才进一步检查[降噪和历史](render-denoise.md)。`--gi ibl`、关闭降噪和关闭 TAA 分别改变不同阶段。

在[第 12 帧实例](../architecture.md#一次真实导出的读法)中，光网格与天空使用 AsyncCompute，`MegaLightsDirect` 在 Graphics 执行。看各阶段的实际批次才能判断能否与阴影工作重叠。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)（仅测试） |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[schedule.rs](../../crates/render-lighting/src/schedule.rs) · [light_grid.rs](../../crates/render-lighting/src/light_grid.rs) · [world_grid.rs](../../crates/render-lighting/src/world_grid.rs) · [cache.rs](../../crates/render-lighting/src/cache.rs) · [radiance.rs](../../crates/render-lighting/src/radiance.rs) · [dispatch.rs](../../crates/render-lighting/src/dispatch.rs) · [lib.rs](../../crates/render-lighting/src/lib.rs) · [direct.rs](../../crates/render-lighting/src/direct.rs) · [light_guide.rs](../../crates/render-lighting/src/light_guide.rs) · [gi.rs](../../crates/render-lighting/src/gi.rs)

## 排查和验证

动态角色出现亮斑时分别切换直接光和 GI，检查历史是否被错误接受、能量是否集中在少数探针。光源总数相同也可能因可见区域和材质不同而产生不同采样负担。

对照 `--direct mega --gi gi12` 和 `--direct clustered --gi ibl`。定位单个变量时一次只改一个选项。运行 `gi_history_reduces_stationary_noise_without_taa` 测量固定镜头变化。

```powershell
cargo check --locked -p render-lighting
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-lighting.csv --gpu-overlap
```
