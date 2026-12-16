# 直接光、间接光与虚幻源码对照

[模块边界](module-boundaries.md) · [直接光](direct-lighting.md) · [世界光照](world-cache.md) · [探针](directional-probes.md) · [采样](sampling.md) · [复测数据](measurements/README.md)

## 对照范围

对照本机 `ue6-main` 的 `8c550612d0b46732436a612bab768486ff220838` 与 `ue5-main` 的 `e9e1a53c01504a34c84956314ae8a51243d76497`。下面用 `Renderer/` 表示 `Engine/Source/Runtime/Renderer/Private/`，用 `Shaders/` 表示 `Engine/Shaders/Private/`。路径和行号以第一份源码为准。未在虚幻中重建本场景，所有耗时都来自本引擎。运行时还要看项目支持、后处理体积、设备、材质路径和质量等级。

用三个问题区分直接光与间接光。

1. 相机看到了地砖。地砖能直接看到哪些灯，灯的形状、发光方向、距离和遮挡会产生多少能量？这是 MegaLights 路径的工作。
2. 地砖能看到哪些被照亮的墙面？墙面把多少光反射回地砖？漫反射间接光在附近的一组探针上估计，按地砖表面法线积分。
3. 地砖是否映出一根清楚的蓝色灯管？窄的镜面波瓣需要更精确的方向和可见性。反射有独立追踪和历史验证，缓存能提供部分入射光，无法保证灯管边缘的逐像素位置。

## 虚幻路径与质量档

### MegaLights

- `Renderer/MegaLights/MegaLights.cpp` 第 27 至 77 行、第 215 行区分平台支持、项目启用和方向光开关。源码中的支持开关为真，项目开关和方向光开关初值为 0。项目可以覆盖它们。
- `Engine/Config/BaseScalability.ini` 的阴影档 0、1 每次着色用 2 个样本，2、3 用 4 个。普通档 2×2 降采样，Cine 以原分辨率用 4 个。每次着色的预算、有效屏幕像素数、去重后的实际阴影查询数是三个不同数字。
- `Shaders/MegaLights/MegaLightsLightTargetPDF.ush` 第 41 至 59 行和 `MegaLightsSampling.usf` 第 162 至 208、389 至 453 行负责目标权重、分层抽样、历史可见性与灯功率变化。`Renderer/MegaLights/MegaLightsSampling.cpp` 中被遮挡权重为 0.1，历史缺失时为 0.4，初始启用合并射线。压低一个提议的概率后，估计器仍须用实际采样概率归一化，避免暗处永久得不到新样本。
- `Renderer/MegaLights/MegaLightsRayTracing.cpp` 第 72 至 116、1753 至 1966 行先处理选用 VSM 的光源，屏幕追踪与世界空间追踪分别压紧队列，世界空间可用内联查询或 RayGen，并有材质重追路径。屏幕追踪默认距离约 1 米，上限 50 次迭代。屏幕深度复用、硬件三角形求交、软件距离场是不同机制。
- `Renderer/MegaLights/MegaLightsDenoising.cpp` 第 19 至 103 行的历史距离阈值为 0.03，历史上限 12 帧，空间核半径 8，常规空间采样数 4。遮挡变化另有快速响应和方差控制。匹配这几个数字不足以保证两套滤波输出相同。

### Lumen 屏幕探针

`Engine/Config/BaseScalability.ini` 第 420 至 424、469 至 473、519 至 523 行的基础值如下。表格表示配置输入。`Renderer/Lumen/LumenScreenProbeGather.cpp` 第 470 至 511 行还会按最终聚集质量调整射线分辨率和布点间隔。

| 全局光照档 | 均匀间距 px | 自适应候选设置 | 追踪边长 | RC 方向边长 | RC 更新预算 |
| --- | ---: | ---: | ---: | ---: | ---: |
| 2 | 32 | 16 | 8 | 16 | 100 |
| 3 | 16 | 8 | 8 | 32 | 150 |
| Cine | 8 | 4 | 16 | 32 | 350 |

- `LumenScreenProbeGather.cpp` 第 59 至 83、2588 至 2617 行有自适应额外存储比例、方向聚集分辨率及每格候选索引。质量 3、最终聚集质量 1、非参考模式、聚集倍率 1 时，基础追踪和聚集都是 8×8。多个候选可服务同一格内不同表面。金属护栏、细叶片和地面同处一格时，这会影响漏光。
- `Renderer/Lumen/LumenScreenProbeImportanceSampling.cpp` 第 13 至 65 行和 `Shaders/Lumen/LumenScreenProbeImportanceSampling.usf` 第 344 至 491 行区分局部 BRDF 分布、历史方向光、远处方向光和实际追踪预算。三份低优先级的预算加上原方向的一份，合成四个更细子方向。`LumenScreenProbeFiltering.usf` 再将观测归入方向纹理，进行历史和空间处理。
- 一张 8×8 方向图有 64 个格。半球剔除、方向细分、缺失、合并和复用会改变实际调用的光线数。将总射线数除以尺寸并不能恢复每条射线的 PDF。

### 世界表面和远场方向

- 两份源码的 `Renderer/Lumen/LumenWorldCache.cpp` 都需要项目显式满足 `r.Lumen.WorldCache.Supported` 等条件。UE6 快照第 219 至 244 行还检查波操作、硬件光追和着色器支持。`Shaders/Lumen/LumenHardwareRayTracingCommon.ush` 第 608 至 657 行按编译排列选择 World Cache 或 Mesh Cards 的 Surface Cache。不能把某一个实验分支视为所有项目的默认做法。
- UE6 快照的表面目录上限为 2²⁰，数据容量比例 0.5，每帧整理 256 条。首层半径 512 cm，分辨率 80，约 12.8 cm 一格。更新路径步距 8，最大反弹设置 3，历史最多 16 帧，未使用保留 64 帧。路径顶点存储和末段求交分开，不能只按结构体长度数反弹次数。
- `LumenScreenProbeGather.cpp` 第 622 至 677 行有 4 层、48³ 网格、方向边长 32、图集边长 128 个探针和预算默认值，配置可覆盖预算。`Renderer/Lumen/LumenReflections.cpp` 第 39 至 140 行独立控制反射读取方向缓存，相关开关初值为 0。屏幕探针和反射在同一点看到的远处光可以不同。

## 结构调整后的光照基线

这一节冻结在 GPU 命令合并完成、修改着色算法之前。对基线 `fcfc322` 的 119 个有效 SPIR-V 逐一比对，SHA-256 全部一致。四种图配置的 GPU 节点、依赖和提交批次一致。普通运行与开启时间戳的运行分开测。设备、路线和命令见[模块边界](module-boundaries.md)。

| Afterlight 1280×720，每次 1200 帧 | 正序 ms/帧 | 逆序 ms/帧 |
| --- | ---: | ---: |
| 默认 | 10.46 | 10.44 |
| 只留世界表面缓存 | 10.14 | 10.11 |
| 跳过两种缓存 | 9.83 | 9.78 |
| GI 只留 IBL | 8.01 | 8.09 |
| 关闭反射 | 9.07 | 9.06 |

[分路径计数](measurements/module-lighting-modes.csv)和[队列计时](measurements/module-lighting-gpu.csv)对应这一阶段。GI 每帧约 3162 个均匀探针、1581 个自适应探针和 218261 条首段射线，每个活跃探针约 46 条。按最终取得的光源分类，屏幕 15.69%，世界缓存 20.87%，命中点着色 25.16%，远场缓存 15.74%，其余 22.54% 包含未命中和无贡献。命中硬件几何后也可能重新投影到屏幕读取光照，因此屏幕占比不能直接当成节省的硬件查询比例。

世界表面表每帧约 266270 次查找，127230 次命中，平均读 1.196 个桶。远场每帧约 2477 个请求、142 个获更新，其中约 99 个是冷页。反射每帧还复用了约 20925 次世界表面、9486 次方向缓存。全局禁用缓存同时改变多个消费者。仅比较开关前后的帧时间会混入反射、二次着色、续射数量等变化。

带时间戳的独立采集里，反射追踪、GI 首段和簇灯网格平均为 1.307、0.993、0.546 ms，P95 分别为 2.625、1.617、1.105 ms。灯网格运行在异步计算队列，另外两项在图形队列。不能把这些数字直接相加当作总帧时间。

## 按需生产和读取缓存

`--radiance-cache auto|world|directional|off` 控制可请求的资源。`auto` 请求表面与远场两层，`world` 只保留表面，`directional` 让方向探针独立执行命中着色。`--reflection-cache shared|request|off` 分别表示只读已有缓存、主动请求和完全不读。默认 `shared`。

[调度器](../crates/engine-render-core/src/systems.rs)在帧开始合并 [LightingDemand](../crates/engine-render-core/src/context.rs)。[GI](../crates/render-lighting/src/gi.rs) 和[反射](../crates/render-effects/src/reflections.rs)独立声明。表面提供者无需知道间接光算法名。方向缓存可以接收 [ScreenProbeSeeds](../crates/engine-render-core/src/signals.rs)，没有漫反射种子时，[标记阶段](../shaders/radiance_update.slang)直接采集可见接收面和反射方向。这里的屏幕信息用于确定要更新的空间位置。真正的远场追踪走硬件查询。

| 配置 | 漫反射探针 | 世界表面 | 方向缓存 |
| --- | --- | --- | --- |
| 默认，硬件路径 | 开 | 开 | 开 |
| `--gi ibl` | 关 | 关 | 关 |
| `--gi ibl --reflection-cache request` | 关 | 开 | 开 |
| 再加 `--radiance-cache directional` | 关 | 关 | 开 |
| `--reflection-cache off`，默认 GI | 开 | 开，反射不读 | 开，反射不读 |

[九组模式切换](../apps/citadel-studio/src/capture/tests/optics/lights.rs)使用同一设备及 323×185 视口，每次切换都检查 GPU 图和实际方向缓存标记。关闭反射、强制仅屏幕和恢复硬件也在序列内。
