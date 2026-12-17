# 沿本地虚幻源码核对算法与配置

[光照手册](README.md) · [差异总览](comparison.md) · [读执行图](passes.md) · [复现与定位](validation.md)

## 核对范围

本手册按两份确定的源码对照。项目链接指向仓库内对应的实现，虚幻链接固定在所读提交，便于检查分支条件。

* 本项目的光照实现以 `e5673cc` 为基准。门口四张光路分解图保留自 `186e1e7`，用于辨认光的来源。当前版本的地砖、灯笼与子像素覆盖实验见[三模块对照报告](../geometry-material-texture.md)及[复现与定位](validation.md)。
* 虚幻取本地 `UnrealEngine-ue6-main` 的 [`8c55061`](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Build/Build.version)，`Build.version` 标识为 6.0.0、UE6。比较的是这个开发分支快照。没有在虚幻里运行同一个关卡，也未比较两套引擎的帧率。
* Epic 仓库需要相应源码权限。链接不可用时，可在自己的授权检出中按文件名和提交定位。下列索引只列入口与用途。C++ 看系统何时执行，配置文件看质量档覆写，着色器看每个样本实际做了什么。

## 怎样沿源码核对一个结论

以“虚幻的每个屏幕探针射出多少条射线”为例。先看[质量档](sources.md#r1)设置的空间间距与基础方向边长，再看[运行时公式](sources.md#p1)如何按视图质量缩放。接着看[方向权重](sources.md#p2)与[细分逻辑](sources.md#p3)改变了哪些方向。最后检查[求交分派](sources.md#h3)，分清屏幕已经处理的样本和真正进入场景追踪的样本。只找到一个控制台变量的默认值，还不能推断某个具体视图执行的工作。

```powershell
$ue = 'D:\resource\code\UnrealEngine-ue6-main'
$rev = '8c550612d0b46732436a612bab768486ff220838'
git -C $ue show "${rev}:Engine/Build/Build.version"
git -C $ue show "${rev}:Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp" |
    Select-String 'TracingOctahedronResolution|DownsampleFactor'
```

同名模块的功能边界未必一致。这里所说的 World Cache 指该虚幻版本中特定的世界表面缓存路径，不能与 Mesh Cards 的 Surface Cache、Radiance Cache 或虚拟阴影页互换。[差异总览](comparison.md)给出了本项目的对应关系。

## 视图、表面与环境

### F1

**视图选择和异步执行**　回到[装配与执行](frame.md)

* `IndirectLightRendering.cpp`　[逐视图选择漫反射间接光、AO 和反射方法](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/IndirectLightRendering.cpp#L598-L658) · [StepsLeft 和 RenderFinalGather，如何消费异步结果](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/IndirectLightRendering.cpp#L969-L1130)
* `DeferredShadingRenderer.cpp`　[生成 MegaLights 样本与派发异步间接光的条件和相对顺序](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L2668-L2774) · [常规直接光、MegaLights、间接光及天空反射的合成位置](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/DeferredShadingRenderer.cpp#L2933-L3038)

### B1

**材质分组与运动**　回到[表面与材质](surface.md)

* `NaniteShadeBinning.usf`　[Nanite 着色分桶与保留区间](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteShadeBinning.usf#L943-L990)
* `NaniteVertexDeformation.ush`　[当前与上一姿态的骨骼变形](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Nanite/NaniteVertexDeformation.ush#L94-L151)
* `VelocityShader.usf`　[顶点工厂及前帧材质位移](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VelocityShader.usf#L83-L105)

### B2

**材质反射模型**　回到[表面与材质](surface.md)

* `SubstrateEvaluation.ush`　[分层材质、GGX、各向异性以及可见项选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Substrate/SubstrateEvaluation.ush#L265-L312)
* `BRDF.ush`　[Smith 联合可见性与 Fresnel 近似](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/BRDF.ush#L374-L416)
* `ShadingModels.ush`　[传统材质通路的高光与默认材质入口，源码已标注迁移方向](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/ShadingModels.ush#L171-L248)

### A1

**天空、大气与短程遮蔽**　回到[环境与主光](sky.md)

* `SkyAtmosphereRendering.cpp`　[天光捕获和视图表复用条件](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/SkyAtmosphereRendering.cpp#L110-L125) · [透射查表的开关、采样与尺寸](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/SkyAtmosphereRendering.cpp#L230-L254)
* `ReflectionEnvironmentRealTimeCapture.cpp`　[实时天空捕获与卷积的时间分片](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/ReflectionEnvironmentRealTimeCapture.cpp#L42-L60)
* `LumenScreenProbeGather.cpp`　[短程遮蔽用来补足探针缺少的高频信息](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L313-L319) · [弯曲法线与辐照度格式](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L547-L567)

## 直接光、投影与采样

### D1

**项目、设备和质量档共同决定是否使用 MegaLights**　回到[局部直接光](direct.md)

* `MegaLights.cpp`　[支持、项目、允许开关、分辨率与样本数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.cpp#L27-L77) · [方向光参与开关](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.cpp#L214-L218) · [区分视图请求、运行时可用与项目启用](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.cpp#L502-L529) · [方向光、逐灯许可与投影方法](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.cpp#L618-L651)
* `BaseScalability.ini`　[阴影最低档的样本和分辨率](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L158-L163) · [第二档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L202-L203) · [第三档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L246-L247) · [Epic 档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L290-L291) · [Cine 档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L334-L335)

### D2

**视图灯网格、局部候选和波内共享**　回到[局部直接光](direct.md)

* `LightGridInjection.cpp`　[父网格阈值和缩小指数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/LightGridInjection.cpp#L219-L237) · [开启条件与父层构造](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/LightGridInjection.cpp#L2381-L2398)
* `MegaLightsSampling.usf`　[常规分层采样、参考序列和共格快速路径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsSampling.usf#L380-L453)
* `MegaLightsShading.usf`　[低分辨率样本随机回填](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsShading.usf#L214-L242)

### D3

**目标函数、可见性提示与功率变化**　回到[局部直接光](direct.md)

* `MegaLightsLightTargetPDF.ush`　[预曝光、光度分布、阈值和对数权重](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsLightTargetPDF.ush#L41-L59)
* `MegaLightsSampling.usf`　[缺少可见记录时恢复潜在新亮灯并调整概率](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsSampling.usf#L162-L208)
* `MegaLightsLightPowerDelta.usf`　[估计跨帧功率比](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsLightPowerDelta.usf#L49-L60)
* `MegaLightsSampling.cpp`　[两种历史惩罚](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsSampling.cpp#L22-L33)
* `MegaLights.cpp`　[可见灯哈希分配](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.cpp#L1424-L1433)
* `MegaLightsShading.usf`　[重复射线计数、按引导类别限权和可见样本可信度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsShading.usf#L123-L158) · [分灯聚合样本并处理无灯的像素](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsShading.usf#L255-L296) · [归一、预曝光与材质因子分离](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsShading.usf#L466-L502)
* `MegaLightsShading.ush`　[分离漫反射与镜面，读取 Substrate 材质](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsShading.ush#L49-L108)

### H1

**局部光投影的追踪链**　回到[阴影](shadows.md)

* `MegaLightsRayTracing.cpp`　[屏幕步进、最大距离和迭代配置](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsRayTracing.cpp#L72-L116) · [硬件交点材质求值方式](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsRayTracing.cpp#L168-L178) · [平台及材质条件](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsRayTracing.cpp#L591-L613) · [虚拟阴影页、屏幕查询和压实](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsRayTracing.cpp#L1753-L1832) · [世界射线、材质延续与派发](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsRayTracing.cpp#L1880-L1968)

### H2

**虚拟阴影图层级、失效和软阴影**　回到[阴影](shadows.md)

* `VirtualShadowMapClipmap.cpp`　[方向光偏置、起止层与粗层](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/VirtualShadowMapClipmap.cpp#L43-L83)
* `VirtualShadowMapCacheManager.cpp`　[逐灯投影变化与缓存](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/VirtualShadowMapCacheManager.cpp#L259-L307) · [失效实例范围](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/VirtualShadowMapCacheManager.cpp#L444-L486)
* `VirtualShadowMapProjection.cpp`　[SMRT 与方向光可选 SPCSS](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/VirtualShadowMapProjection.cpp#L118-L125) · [方向光独立投影与单次投影约束](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VirtualShadowMaps/VirtualShadowMapProjection.cpp#L465-L485)

### D4

**时域直接光重建**　回到[直接光降噪](direct-filter.md)

* `MegaLightsDenoising.cpp`　[总开关、距离阈值、历史长度与裁剪尺度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsDenoising.cpp#L11-L51)
* `MegaLightsDenoiser.ush`　[可信度和积累上限的关系](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsDenoiser.ush#L7-L16)
* `MegaLightsDenoiserTemporal.usf`　[邻域统计区间](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsDenoiserTemporal.usf#L151-L172) · [按漫反射和高光分别裁剪并控制帧数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsDenoiserTemporal.usf#L390-L451)

### D5

**空间直接光重建**　回到[直接光降噪](direct-filter.md)

* `MegaLightsDenoising.cpp`　[半径、采样数、刚露出表面的尺度和历史离散度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLightsDenoising.cpp#L53-L114)
* `MegaLightsDenoiserSpatial.usf`　[量化上限和缺少历史的程度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsDenoiserSpatial.usf#L218-L257) · [局部统计与方差估计](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsDenoiserSpatial.usf#L326-L385) · [邻域偏移和核半径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsDenoiserSpatial.usf#L450-L490)

### S1

**序列和分层候选**　回到[采样与复用](sampling.md)

* `BlueNoise.ush`　[标量和二维时空蓝噪声的纹理约定](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/BlueNoise.ush#L8-L26)
* `LumenScreenProbeTracingCommon.ush`　[探针方向抖动与编译路径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeTracingCommon.ush#L7-L27)
* `MegaLightsSampling.ush`　[分层随机坐标和参考模式的入口](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsSampling.ush#L48-L73) · [增量权重、样本替换与方向光占比限制](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/MegaLights/MegaLightsSampling.ush#L85-L118)

## 表面求光与空间缓存

### H3

**屏幕探针的屏幕与世界求交**　回到[间接光入口](hit-lighting.md)

* `LumenScreenProbeTracing.cpp`　[屏幕步进、分层深度及全分辨率深度开关](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeTracing.cpp#L16-L48) · [前帧输入、显示与后处理条件，步数与命中类别](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeTracing.cpp#L727-L761) · [屏幕阶段之后选择硬件路径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeTracing.cpp#L795-L822) · [可选距离场和剩余工作压实](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeTracing.cpp#L837-L887)

### H4

**World Cache 交点的直接光求值**　回到[间接光入口](hit-lighting.md)

* `LumenWorldCache.cpp`　[每项局部候选数默认上限](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L156-L161)
* `LumenWorldCacheDirectLighting.usf`　[读取世界灯、能量阈值与方向灯参选](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheDirectLighting.usf#L47-L77) · [采样发光面后按需要查询阴影](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheDirectLighting.usf#L79-L109)
* `LumenPTLightSampler.ush`　[平滑衰减、对数目标、候选概率修正](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/LumenPT/LumenPTLightSampler.ush#L85-L112) · [随机起点与按步长遍历局部光](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/LumenPT/LumenPTLightSampler.ush#L122-L159)

### H5

**屏幕射线从哪些深度层取证**　回到[间接光入口](hit-lighting.md)

* `LumenScreenTracing.ush`　[法线偏移、最近深度与不确定命中](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenTracing.ush#L14-L69)
* `HZBTracing.ush`　[裁视口与跨越第一个像素](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/HZBTracing.ush#L34-L118) · [分层步进、全分辨率确认、继续追踪的起点](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/HZBTracing.ush#L119-L244)

### W1

**World Cache 的项目条件和命中回退**　回到[表面缓存](world-cache.md)

* `LumenWorldCache.cpp`　[平台、波操作、项目光追以及运行时两种硬件支持](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L215-L244) · [项目支持和质量许可各有独立初值](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L27-L44)
* `LumenHardwareRayTracingCommon.ush`　[距离门限、世界缓存与 Mesh Cards 的编译分支](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenHardwareRayTracingCommon.ush#L608-L655)
* `LumenScreenProbeHardwareRayTracing.cpp`　[屏幕探针按视图族选择世界缓存变体](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeHardwareRayTracing.cpp#L408-L443)
* `LumenReflectionHardwareRayTracing.cpp`　[反射按视图族选择世界缓存变体](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionHardwareRayTracing.cpp#L600-L614)

### W2

**表面索引、单元和查找**　回到[表面缓存](world-cache.md)

* `LumenWorldCache.cpp`　[键数、数据比例、整理数量、首层半径与分辨率](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L46-L81)
* `LumenWorldCache.h`　[首层单元宽度公式](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.h#L60-L79)
* `LumenWorldCacheSampling.ush`　[探测步数与数据结构](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheSampling.ush#L20-L43) · [单元、层、主法线面和散列](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheSampling.ush#L100-L144) · [有限线性探测](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheSampling.ush#L197-L237) · [切平面扰动查找与中心回落](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheSampling.ush#L278-L298)
* `LumenWorldCache.ush`　[并发插入](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCache.ush#L131-L178)

### W3

**路径和历史**　回到[表面缓存](world-cache.md)

* `LumenWorldCache.cpp`　[路径步长与反弹预算](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L85-L98) · [亮度上限、保留、整理和延续配置](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L129-L181) · [反弹数到路径顶点数的转换](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp#L1232-L1242)
* `LumenWorldCacheTracePaths.usf`　[是否延续材质路径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheTracePaths.usf#L128-L136)
* `LumenWorldCacheBackprop.usf`　[下个顶点的历史和直接光兜底](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheBackprop.usf#L47-L81)
* `LumenWorldCacheUpdate.usf`　[父项、历史长度、超界和回收](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheUpdate.usf#L181-L247) · [数据整理](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenWorldCacheUpdate.usf#L312-L365)

### R1

**方向缓存的空间、角分辨率与质量档**　回到[方向缓存](radiance-cache.md)

* `LumenScreenProbeGather.cpp`　[层数、范围、预算、网格、方向图、图集和重投影半径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L622-L687) · [快速相机、更新速度与编辑器预算](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L728-L770)
* `BaseScalability.ini`　[全局光照 2 档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L420-L424) · [全局光照 3 档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L469-L473) · [全局光照 Cine 档](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L519-L523)

### R2

**方向缓存的优先级、细化与读回**　回到[方向缓存](radiance-cache.md)

* `LumenRadianceCacheUpdate.usf`　[优先级直方图按追踪成本计数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCacheUpdate.usf#L307-L331) · [预算和截止桶](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCacheUpdate.usf#L461-L495)
* `LumenRadianceCache.usf`　[屏幕探针的 BRDF 球谐散布到八邻](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L305-L356) · [方向块细分测试](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L430-L444) · [自适应方向块生成](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L480-L522)
* `LumenRadianceCacheInterpolation.ush`　[球面视差校正与方向采样](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCacheInterpolation.ush#L375-L416) · [角点插值、预曝光及天空合成](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCacheInterpolation.ush#L440-L508)

## 屏幕探针与积分

### R3

**辐照度场的布局、可见性和读回**　回到[方向缓存](radiance-cache.md)

* `LumenIrradianceFieldGather.cpp`　[场的级数、范围、图集尺寸与偏移](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenIrradianceFieldGather.cpp#L25-L102) · [插值降采样、布点反馈与标记](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenIrradianceFieldGather.cpp#L119-L158)
* `LumenIrradianceFieldGather.usf`　[标记需求和逐点插值](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenIrradianceFieldGather.usf#L33-L149)
* `LumenRadianceCache.usf`　[从投影邻域推算探针偏移](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L134-L228) · [余弦积分与边界](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L1008-L1098) · [遮挡矩与正反面有效性](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L1153-L1308)
* `LumenIrradianceFieldInterpolation.ush`　[从距离矩到方向权重](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenIrradianceFieldInterpolation.ush#L76-L155) · [接收点偏移与取样](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenIrradianceFieldInterpolation.ush#L382-L456)

### R4

**空间探针滤波**　回到[方向缓存](radiance-cache.md)

* `LumenRadianceCache.usf`　[邻居的视角和双向遮挡检验](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenRadianceCache.usf#L853-L980)

### P1

**屏幕探针的布局和质量缩放**　回到[探针与方向](probes.md)

* `LumenScreenProbeGather.cpp`　[自适应尝试数、预留比例、基础边长与间距](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L52-L99) · [追踪分辨率、最终聚集质量、参考与图集尺寸](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L470-L518)
* `LumenScreenProbeGather.usf`　[用重建权重标出覆盖缺口](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGather.usf#L1726-L1788) · [合并近邻、批量申请自适应槽](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGather.usf#L1807-L1925)

### P2

**方向分布、历史与重要性**　回到[探针与方向](probes.md)

* `LumenScreenProbeImportanceSampling.cpp`　[重要性、细分层、光照历史和最小 PDF](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeImportanceSampling.cpp#L13-L66)
* `LumenScreenProbeGatherScreenData.usf`　[检查表面并构造漫反射球谐](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGatherScreenData.usf#L113-L158) · [归并与归一](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGatherScreenData.usf#L182-L211)
* `LumenScreenProbeImportanceSampling.usf`　[历史辐射度与方向缓存补充](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeImportanceSampling.usf#L75-L154) · [亮度 PDF 归一](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeImportanceSampling.usf#L177-L196) · [BRDF 与光照 PDF，保留最小概率](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeImportanceSampling.usf#L344-L380)

### P3

**方向细化**　回到[探针与方向](probes.md)

* `LumenScreenProbeImportanceSampling.cpp`　[调度器确定可用方向层](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeImportanceSampling.cpp#L348-L356)
* `LumenScreenProbeImportanceSampling.usf`　[排序射线](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeImportanceSampling.usf#L384-L429) · [每三条低 PDF 射线换取一次四分](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeImportanceSampling.usf#L432-L478)

### G1

**屏幕探针散射、方向历史和邻域过滤**　回到[追踪与积分](gather.md)

* `LumenScreenProbeFiltering.cpp`　[过滤轮数、反遮挡、角度、位置、亮度上限和探针历史参数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeFiltering.cpp#L14-L91)
* `LumenScreenProbeFiltering.usf`　[样本散射、压缩和运动统计](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeFiltering.usf#L31-L169) · [历史颜色与预曝光校正](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeFiltering.usf#L216-L259) · [位置与射线命中角度权重](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeFiltering.usf#L277-L356) · [基础十字和额外邻居](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeFiltering.usf#L388-L451)

### G2

**辐照度表示、材质求值和像素时域**　回到[追踪与积分](gather.md)

* `LumenScreenProbeFiltering.usf`　[方向辐射度转换](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeFiltering.usf#L509-L575)
* `LumenScreenProbeGather.cpp`　[八面体和三带球谐选项](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L344-L353) · [累积帧数参数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L232-L245) · [后处理质量对历史长度的影响](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp#L590-L597)
* `LumenScreenProbeGather.usf`　[法线方向、粗糙镜面和背面求值](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGather.usf#L922-L1011) · [积分分支](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGather.usf#L1258-L1316)
* `LumenScreenProbeGatherTemporal.usf`　[光照运动比例与快速更新](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenScreenProbeGatherTemporal.usf#L420-L458)

## 反射、透射与相机

### V1

**镜面射线的分配与方向**　回到[反射](reflection.md)

* `BaseScalability.ini`　[反射质量档和重建采样数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L552-L597)
* `LumenReflections.cpp`　[降采样、棋盘选项与远场缓存条件](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflections.cpp#L38-L108) · [最大粗糙度、过渡与 GGX 偏置](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflections.cpp#L117-L153)
* `LumenReflections.usf`　[随机维度](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenReflections.usf#L273-L297) · [镜面分支、可见 GGX 法线和各向异性](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenReflections.usf#L369-L403)

### V2

**反射可见性与硬件命中**　回到[反射](reflection.md)

* `LumenReflectionTracing.cpp`　[屏幕层次深度与拒绝条件](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionTracing.cpp#L24-L81) · [命中时复用场景颜色](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionTracing.cpp#L115-L158) · [屏幕分派与硬件路径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionTracing.cpp#L1339-L1373)
* `LumenReflectionHardwareRayTracing.cpp`　[着色与透射条件](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionHardwareRayTracing.cpp#L60-L87) · [追踪压缩与材质分桶](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionHardwareRayTracing.cpp#L611-L655)

### V3

**反射重建、双路重投影与空间滤波**　回到[反射](reflection.md)

* `LumenReflections.cpp`　[历史长度与距离参数](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflections.cpp#L154-L190) · [重建排列、采样与降采样](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflections.cpp#L1719-L1746)
* `LumenReflectionDenoiserTemporal.usf`　[狭窄波瓣的射线历史与接收面历史](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenReflectionDenoiserTemporal.usf#L367-L401)
* `LumenReflectionDenoiserSpatial.usf`　[基于反遮挡的样本数、法线、亮度和深度权重](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/LumenReflectionDenoiserSpatial.usf#L91-L150)

### T1

**光追半透明与折射**　回到[透射与介质](transmission.md)

* `LumenReflectionTracing.cpp`　[首次及次级事件上限、吞吐量与折射控制](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionTracing.cpp#L214-L267) · [视图和平台条件](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/Lumen/LumenReflectionTracing.cpp#L333-L373)
* `RayTracedTranslucency.usf`　[主路径与次级路径事件循环](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/RayTracedTranslucency.usf#L195-L226) · [反射、折射、介质和概率选择](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/Lumen/RayTracedTranslucency.usf#L359-L448)

### A2

**体积雾与云的可选路径**　回到[透射与介质](transmission.md)

* `VolumetricFog.cpp`　[网格、重投影与历史](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VolumetricFog.cpp#L125-L172)
* `VolumetricFog.usf`　[MegaLights 体积照明和历史光散射](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VolumetricFog.usf#L1118-L1163) · [近到远积分](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VolumetricFog.usf#L1170-L1216)
* `VolumetricCloudRendering.cpp`　[视线采样控制](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VolumetricCloudRendering.cpp#L77-L95) · [云阴影图控制](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/VolumetricCloudRendering.cpp#L180-L200)
* `VolumetricCloud.usf`　[云体积采样数量](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VolumetricCloud.usf#L685-L709) · [体积材质和保守空区跳步](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/VolumetricCloud.usf#L784-L838)

### J1

**TSR 如何处理历史**　回到[图像重建](reconstruction.md)

* `BaseScalability.ini`　[抗锯齿各档与重投影场](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Config/BaseScalability.ini#L54-L107)
* `TemporalSuperResolution.cpp`　[历史分辨率与样本容量](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L87-L112) · [闪烁检测周期与帧率](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L189-L235) · [运动扩张阶段](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L2898-L2917) · [细几何检测](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L3198-L3220) · [明暗变化与着色拒绝](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L3523-L3549) · [更新历史](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/TemporalSuperResolution.cpp#L3814-L3840)
* `TSRColorSpace.ush`　[感知空间压缩与还原](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/TemporalSuperResolution/TSRColorSpace.ush#L51-L83)

### O1

**测光、局部曝光、泛光和输出设备**　回到[相机与输出](output.md)

* `PostProcessEyeAdaptation.cpp`　[曝光补偿与曲线](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessEyeAdaptation.cpp#L467-L507) · [直方图分位区间与亮度范围](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessEyeAdaptation.cpp#L584-L608) · [适应速度与过渡](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessEyeAdaptation.cpp#L672-L714)
* `PostProcessing.cpp`　[直方图与局部曝光网格](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1480-L1535) · [卷积和降采样泛光路径](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Source/Runtime/Renderer/Private/PostProcess/PostProcessing.cpp#L1597-L1665)
* `PostProcessTonemap.usf`　[曝光、颜色查找表和输出](https://github.com/EpicGames/UnrealEngine/blob/8c550612d0b46732436a612bab768486ff220838/Engine/Shaders/Private/PostProcessTonemap.usf#L517-L596)

---

[← 复现与定位](validation.md)　[↑ 光照手册](README.md)
