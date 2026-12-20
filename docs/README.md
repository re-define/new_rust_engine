# 引擎文档

[安装并运行](../README.md#构建与运行) · [一帧的生命周期](architecture.md) · [全部 25 个模块手册](modules.md) · [UE6 源码审计与改进路线图](ue6-audit/README.md) · [模块边界与扩展](module-boundaries.md) · [故障排查](operations.md) · [开发与验证](../CONTRIBUTING.md)

## 从一条路径开始

第一次读源码时，先在 [Afterlight](modules/scene-afterlight.md) 里选一个熟悉的对象，比如街角的派送员。跟随它从进入街区、移动、产生姿态到投影到地面。每换一次模块，先确认谁持有数据、谁能修改它、下一步读的是哪个时刻的结果。

| 想弄清的问题 | 建议的阅读顺序 |
| --- | --- |
| 为什么看得见远处的街区，附近的角色才需要模拟 | [场景装配](scenes.md) → [驻留、激活与表示](streaming.md) → [组件与快照](world-ecs.md) |
| 派送员踩上平台后，腿什么时候弯曲，旋转时为什么没有拖尾 | [时钟与步号](engine-time.md) → [查询与模拟](physics.md) → [移动决策](mover.md) → [落地与异步物理如何进入动画](animation-physics-sync.md) |
| 一栋楼的三角形怎么变成簇，走远后哪些细节会被替换 | [CLOD 算法、Nanite 对照与改造前后实测](clod.md) → [主视图与阴影遍历](ndag-culling.md) |
| 细灯笼、树叶风动和贴图远看为什么会跳动，光追如何共享风动模板 | [几何、材质与贴图的 UE6 源码对照和实测](geometry-material-texture.md) → [渲染架构与光追场景](rendering.md) → [表面解析](lighting/surface.md) |
| 为什么停下镜头，地面的反光仍会变化 | [从湿地砖读懂光照](lighting/README.md) → [反射命中](lighting/reflection.md) → [重建历史](lighting/reconstruction.md) → [固定镜头排查](lighting/validation.md) |
| 系统在什么线程、什么队列执行，RDG 如何做动态瞬态堆别名 | [依赖与执行图](system-graphs.md) → [GPU 内存分配与瞬态别名](gpu-memory.md) → [跨线程追踪、IO 与生命周期](infrastructure.md) → [队列提交与回读](modules/engine-rhi-vulkan.md) |
| 想加一种能力、自定义标签/着色模型/移动模式/动画状态/UI 命令，代码放哪里 | [职责、开放注册表与扩展方法](module-boundaries.md) → [全部 25 个模块入口](modules.md) → [验证行为](operations.md) |

## 补足基础

- 跟着[动画基础](animation-basics.md)手算一次骨骼变换和混合，再读[动画如何批量求值](animation-runtime.md)、[图编译与 UAF 运行时](uaf.md)。
- 在[物理基础](physics-basics.md)里观察一个箱子落下、接触和停止，随后对照[本引擎的物理世界](modules/engine-physics.md)，区分同步 `QueryWorld`（静/动分离 `Qbvh`）、异步 `RapierBackend` 刚体接触与角色状态。
- 从[光路](lighting/transport.md)出发，先分清直接光、反弹光和镜面反射。[采样与复用](lighting/sampling.md)解释有限条射线怎样代表更多方向。[表面缓存](lighting/world-cache.md)和[方向缓存](lighting/radiance-cache.md)分别解释命中点和周围空间能复用哪些光。

虚幻源码全景审计与对标改进体系见 **[UE 5.10 / 6.0 源码全景审计与 25 模块改进总览](ue6-audit/README.md)**（涵盖 [Core/StateStream/FastGeo/Mass/PCG](ue6-audit/01-core-world-streaming-crowd.md)、[Chaos/Mover/UAF](ue6-audit/02-physics-mover-uaf.md)、[Nanite/Substrate/VT/VSM/RDG/VulkanRHI](ue6-audit/03-geometry-material-shadow-rhi.md)、[UE 6.0 LumenPT/Lumen/MegaLights/后处理](ue6-audit/04-lighting-lumen-lumenpt-megalights-post.md)、[全 25 模块对标改进路线图](ue6-audit/05-engine-gap-analysis-and-roadmap.md) 及 [《巫师 4》演示还原可行性与场景蓝图](ue6-audit/06-witcher4-demo-feasibility-and-scene-plan.md)）。早期专题导读仍保留：[动画蓝图、UAF 与动作匹配](unreal-animation.md)、[Chaos 与骨骼物理](unreal-physics.md)、[MegaLights、Lumen 与本引擎](lighting/comparison.md) 及 [源码索引](lighting/sources.md)。

## 深入实现

- **世界与数据**　[内存布局](memory-layout.md)沿分区、组件页、快照和 GPU 帧槽解释拷贝与所有权。[ECS 架构评审](ecs-review.md)记录设计取舍和待验证的判断。
- **渲染、RHI 与着色器构建**　从[渲染架构](rendering.md)进入[NDAG 遍历、遮挡与阴影视图](ndag-culling.md)。了解后端无关抽象与去中心化着色器编译时对照 [engine-rhi](modules/engine-rhi.md)、[engine-shader-build](modules/engine-shader-build.md) 与 [engine-render-core](modules/engine-render-core.md)。跟踪资源与动态 1D 区间瞬态堆别名时看[GPU 分配和回收](gpu-memory.md)，核对某个光照阶段是否执行时看[光照执行图](lighting/passes.md)。
- **场景与工具**　[制作与重建资产](../assets/README.md)介绍离线流程。[Studio](modules/citadel-studio.md) 说明如何打开场景、导出系统图和重放同一镜头。

## 实验与归档

[潮汐港实验](afterlight.md)提供现有场景的复现方法。表格记录各次实验使用的版本、硬件和机位。查看某次改动的效果时，先固定这些条件，再到[测量目录](measurements/README.md)找原始记录。

以下内容保留旧场景的设计背景和测量过程。当前可运行的场景以 `--list-scenes` 为准。

| 回看什么 | 对应记录 |
| --- | --- |
| 场景如何共用资产和路线 | [共享场景库](archive/scene-shared.md) · [Highpass](archive/scene-highpass.md) · [Greenreach](archive/scene-greenreach.md) · [Traversal 动作训练场](traversal.md) |
| 山路的几何缺口和世界重构 | [画面回归](highpass.md) · [World 与快照](highpass-p03.md) · [角色调度与分区](highpass-p45.md) |
| 为何分离世界和渲染表示 | [双 ECS 对照](dual-ecs-benchmark.md) · [世界分区验收](partition-validation.md) · [早期整帧评审](engineering-review.md) |
