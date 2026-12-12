# 模块运行手册

[首页](../README.md) · [场景验证报告](highpass.md) · [世界分区与 ECS](world-ecs.md) · [动画图](uaf.md) · [GPU 排查](rendering.md)

以下 22 个入口与 Cargo 工作区一一对应。每篇说明输入和输出、执行顺序、工作区依赖、源码位置、失败表现与验证方法。可从一个角色的完整路径开始，再按性能数据定位具体阶段。

## 一帧如何流动

```mermaid
flowchart TD
    A[Studio 读取场景清单] --> B[Highpass 创建蓝图和角色]
    B --> C[游戏线程回收物理输出]
    C --> D[World 分区与 ECS 调度]
    D --> E[物理绑定和 Mover]
    E --> F[UAF 及骨骼物理]
    F --> G[迁移与变换提交]
    G --> H[物理线程固定步]
    H -->|下一帧| C
    G --> I[提取 RenderSnapshot]
    I --> J[GPU Scene 与 RDG]
    J --> K[Vulkan 提交与回读]
    K --> L[Studio 遥测与输出]
```

## 基础设施与内容

| 模块 | 运行逻辑 |
| --- | --- |
| [engine-core](modules/engine-core.md) | 实体身份、坐标和块内存 |
| [engine-jobs](modules/engine-jobs.md) | 工作线程与数据交接 |
| [engine-assets](modules/engine-assets.md) | 模型、材质与分页资源 |
| [engine-procgen](modules/engine-procgen.md) | 散布、地貌与离线几何生成 |

## 世界与模拟

| 模块 | 运行逻辑 |
| --- | --- |
| [engine-world](modules/engine-world.md) | 世界分区、原型表与系统调度 |
| [engine-physics](modules/engine-physics.md) | 异步物理世界、碰撞与查询 |
| [engine-mover](modules/engine-mover.md) | 角色移动、扫掠与轨迹预测 |
| [engine-uaf](modules/engine-uaf.md) | 动画图编译、检索与姿态执行 |
| [engine-runtime](modules/engine-runtime.md) | 帧调度、场景加载与跨线程同步 |

## 渲染基础设施与界面

| 模块 | 运行逻辑 |
| --- | --- |
| [engine-render-core](modules/engine-render-core.md) | 渲染快照、GPU 场景与渲染图 |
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
| [scene-shared](modules/scene-shared.md) | 日夜状态与场景灯光控制 |
| [scene-highpass](modules/scene-highpass.md) | 石路、松林、巡路角色与关节验证 |
| [citadel-studio](modules/citadel-studio.md) | 程序入口、交互与离屏验证 |

## 如何验证

`cargo test --locked --workspace` 运行默认测试。两个需要显卡和资产的用例需要显式传入 `--ignored`，运行方式与结果见[Highpass 报告](highpass.md)。渲染算法包的构图检查覆盖接口与依赖，GPU 结果需结合实际设备和镜头检查。
