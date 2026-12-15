# 模块运行手册

[首页](../README.md) · [完整帧生命周期](architecture.md) · [故障排查](operations.md) · [当前实测](engineering-review.md) · [世界分区与 ECS](world-ecs.md) · [动画图](uaf.md) · [GPU 排查](rendering.md)

以下 24 个入口与 Cargo 工作区一一对应。每篇说明输入和输出、执行顺序、工作区依赖、源码位置、失败表现与验证方法。可从一个角色的完整路径开始，再按性能数据定位具体阶段。

## 按功能追踪跨包调用

| 功能 | 先读 | 接着追到 | 验证出口 |
| --- | --- | --- | --- |
| 加载一个场景 | [应用注册](modules/citadel-studio.md) | [运行时](modules/engine-runtime.md) → [共享装配](modules/scene-shared.md) → [资源](modules/engine-assets.md) | [清单和外部分区](scenes.md) |
| 新增一类 World 系统 | [依赖分析](modules/engine-core.md) | [分页组件](modules/engine-world.md) → [工作池](modules/engine-jobs.md) | [运行时系统图](system-graphs.md) |
| NPC 跨区并翻越 | [Traversal](traversal.md)、[Highpass](modules/scene-highpass.md) | [查询](modules/engine-physics.md) → [Mover](modules/engine-mover.md) → [UAF](modules/engine-uaf.md) | [角色排查](operations.md#角色与刚体) |
| 摄像机升高时扩大森林 | [Greenreach](modules/scene-greenreach.md) | [PCG](modules/engine-procgen.md) → [空间选择](streaming.md) → [静态块](modules/engine-render-core.md) → [几何](modules/render-geometry.md) | [覆盖和切换对照](partition-validation.md) |
| 看一个像素的光照和运动 | [材质](modules/render-material.md) | [阴影](modules/render-shadow.md) → [光照](modules/render-lighting.md) → [降噪](modules/render-denoise.md) → [特效](modules/render-effects.md) → [后处理](modules/render-post.md) | [图像对照](operations.md#图像质量) |
| 查 GPU 队列 | [快照与 GPU 图](modules/engine-render-core.md) | [Vulkan 提交](modules/engine-rhi-vulkan.md) → [面板](modules/engine-ui.md) | [时间戳与吞吐](operations.md#性能与回归) |

各包末尾的依赖表描述工作区包之间的直接关系。运行时调用还可能通过回调、快照、资源或命令缓冲跨越这些边界。仅测试使用的依赖单独标注。

## 一帧如何流动

```mermaid
flowchart TD
    A[Studio 读取场景清单] --> B[场景注册蓝图、角色与系统]
    B --> C[接收上一帧物理结果]
    C --> D[导入动态位姿与接触]
    D --> E[分区流送与组件作业]
    E --> F[角色激活、物理绑定、同步查询和 Mover]
    F --> G[动画评估和物理姿态]
    G --> H[提交物理线程]
    H -.下一帧.-> C
    G --> I[骨骼挂点、变换与迁移]
    I --> J[提取列式 RenderSnapshot]
    J --> K[渲染 ECS 与资源池]
    K --> L[渲染系统录制 GPU 工作]
    L --> M[依赖、裁剪、屏障与 RHI 批次]
    M --> N[Vulkan 执行、反馈与遥测]
```

这是职责概览。查看[运行时导出的系统图](system-graphs.md)可定位每个系统的读写、队列和批次。性能数据见[双 ECS 对照](dual-ecs-benchmark.md)。

## 基础设施与内容

| 模块 | 运行逻辑 |
| --- | --- |
| [engine-core](modules/engine-core.md) | 公共依赖图、实体身份、坐标、块内存和跨线程 Trace |
| [engine-jobs](modules/engine-jobs.md) | 工作线程、数据交接、带预算与取消的异步 IO |
| [engine-assets](modules/engine-assets.md) | 模型、材质与分页资源 |
| [engine-procgen](modules/engine-procgen.md) | 散布、地貌与离线几何生成 |

## 世界与模拟

| 模块 | 运行逻辑 |
| --- | --- |
| [engine-world](modules/engine-world.md) | 世界分区、分页组件与类型化系统调度 |
| [engine-physics](modules/engine-physics.md) | 同步场景查询与异步刚体世界 |
| [engine-mover](modules/engine-mover.md) | 角色移动、扫掠与轨迹预测 |
| [engine-uaf](modules/engine-uaf.md) | 动画图编译、检索与姿态执行 |
| [engine-runtime](modules/engine-runtime.md) | 帧调度、场景加载与跨线程同步 |

## 渲染基础设施与界面

[GPU 内存与逐帧报告](gpu-memory.md)串起 RHI 分配、Render Core 采样、Runtime 帧号和 Studio 面板。[统一基础设施](infrastructure.md)说明如何从 Trace 查到占用队列、排队读盘与 GPU 资源的最后一次访问。

| 模块 | 运行逻辑 |
| --- | --- |
| [engine-render-core](modules/engine-render-core.md) | 列式快照、渲染 ECS、资源池与 GPU 图 |
| [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) | Vulkan 设备、队列执行与计时 |
| [engine-ui](modules/engine-ui.md) | 编辑视口、输入桥与世界检查器 |

## 渲染算法

| 模块 | 运行逻辑 |
| --- | --- |
| [render-geometry](modules/render-geometry.md) | 可见性缓冲、两阶段裁剪与光栅 |
| [render-material](modules/render-material.md) | 材质分桶、纹理反馈与运动向量 |
| [render-shadow](modules/render-shadow.md) | 方向光可见性、VSM 与簇光追 |
| [render-lighting](modules/render-lighting.md) | 天空、直接光与间接光 |
| [render-denoise](modules/render-denoise.md) | 光照降噪与旁路 |
| [render-effects](modules/render-effects.md) | 体积雾、大气合成与粒子 |
| [render-post](modules/render-post.md) | 时间抗锯齿、曝光与输出映射 |

## 场景和应用

| 模块 | 运行逻辑 |
| --- | --- |
| [scene-shared](modules/scene-shared.md) | 日夜、分区景物及角色装配 |
| [scene-greenreach](modules/scene-greenreach.md) | 高密度森林、山谷巡游和跨区人群 |
| [scene-traversal](traversal.md) | 角色操控、障碍动作、跟拍镜头和跨区往返 |
| [scene-highpass](modules/scene-highpass.md) | 石路、松林、巡路角色与关节验证 |
| [citadel-studio](modules/citadel-studio.md) | 程序入口、交互与离屏验证 |

## 如何验证

`cargo test --locked --workspace` 运行默认测试。Studio 的场景 GPU 用例需要传入 `--ignored`，运行方式与结果见[Highpass 报告](highpass.md)和[河谷巡游](modules/scene-greenreach.md)。渲染算法包主要通过 Render Core、Runtime 和 Studio 集成验证。详见[测试边界](operations.md#测试边界)。
