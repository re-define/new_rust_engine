# 模块手册

[项目首页](../README.md) · [一帧的生命周期](architecture.md) · [模块边界与扩展](module-boundaries.md) · [运行与排查](operations.md) · [光照手册](lighting/README.md) · [差异总览](lighting/comparison.md)

每个工作区包有一篇手册，文件名与 [工作区清单](../Cargo.toml) 中的包名一致。想理解整个引擎，可以先看一个对象怎么跨包流动。已经知道要改哪段代码，直接从下方的职责表进入。各篇末尾列出包之间的依赖和可执行检查，实验数字集中到 [测量记录](measurements/README.md)。

## 从一个问题出发

| 观察到的现象 | 顺着这些步骤读 | 第一件要分清的事 |
| --- | --- | --- |
| 抬高镜头后远处的树突然出现 | [选区](modules/engine-world.md#镜头接近车站时) → [表示交接](modules/engine-render-core.md#一面墙怎样绕开逐实体提取) → [几何页](modules/engine-render-core.md#几何页预取) → [选簇](modules/render-geometry.md#层级遍历怎样决定细到哪一级) | 是整组实例刚进入视野，还是同一实例的轮廓改变 |
| 转过墙角缺一块，停住又出现 | [遮挡恢复](modules/render-geometry.md#为什么要建两次-hi-z) → [烘焙误差](modules/engine-assets.md#三角形与体素的切换误差) → [表面解析](modules/render-material.md#贴图和几何为什么能分别跳变) | 是像素没有几何归属，还是材质看起来变了 |
| 角色停住后还在跳动 | [地面查询](modules/engine-physics.md#查询索引与时间) → [脚底与显示位置](modules/engine-mover.md#交给动画和渲染的两份结果) → [姿态更新](modules/engine-uaf.md#同一个角色的三种更新频率) → [运动向量](modules/render-material.md#同一像素如何拿到两帧位置) | 先找开始出现位移的那一层，再决定查模拟还是查显示 |
| 角色有时能翻过，有时登上平台 | [测量障碍](modules/engine-mover.md#一段护栏与一座平台) → [选片与根运动](modules/engine-uaf.md#翻越为何读两次同一个片段) → [碰撞修正](modules/engine-mover.md#再把提议变成实际移动) | 先确认落点在障碍顶面还是另一侧 |
| 固定镜头仍有蓝光闪烁 | [抖动对照](modules/citadel-studio.md#用固定机位找出闪烁来自哪一层) → [局部光](lighting/direct.md) → [探针积分](lighting/gather.md) → [反射](lighting/reflection.md) → [原帧和热图](lighting/validation.md) | 将发光表面、地面受光和镜面倒影分别检查 |
| 每个 Pass 都不慢，整帧却很慢 | [对齐帧号](modules/engine-runtime.md#为什么游戏帧渲染帧和统计标号不同) → [编译计划](modules/engine-render-core.md#同一个效果为什么要看两张图) → [实际等待](modules/engine-rhi-vulkan.md#读一次-gpu-计时) | 各线程和队列会重叠，先找阻塞下一步的那次交接 |

## 场景从哪里进入引擎

| 模块 | 负责的决定 | 交付给下一层 |
| --- | --- | --- |
| [citadel-studio](modules/citadel-studio.md) | 这次运行哪个场景，用交互、抓帧、基准还是录像 | 运行配置、相机与时间输入、报告 |
| [scene-afterlight](modules/scene-afterlight.md) | 街道放什么，昼夜、列车、灯和送货员如何行动 | 资源、区块蓝图、控制器与场景系统 |
| [engine-runtime](modules/engine-runtime.md) | 创建运行时，组织系统图和各线程交接 | 帧计划、模拟输入、渲染快照 |
| [engine-ui](modules/engine-ui.md) | 原生视口如何捕获输入，检查器如何显示结果 | 输入事件与操作请求 |
| [engine-telemetry](modules/engine-telemetry.md) | 界面能读取哪些信息，记录对应哪个来源帧 | 只读快照、队列记录与内存统计 |

## 数据怎样进入世界并跨帧存活

| 模块 | 负责的决定 | 交付给下一层 |
| --- | --- | --- |
| [engine-core](modules/engine-core.md) | 身份如何防止误用，时间如何分步，系统如何排序 | 实体与资产标识、时钟、共享契约和依赖计划 |
| [engine-jobs](modules/engine-jobs.md) | 哪些工作要在本阶段汇合，哪些结果允许晚到 | 工作池、异步 IO 票据与三缓冲 |
| [engine-assets](modules/engine-assets.md) | 源模型、贴图、材质与动作怎样变成可管理资源 | 资源修订、网格与派生分页数据 |
| [engine-procgen](modules/engine-procgen.md) | CPU 上怎样按规则选择候选位置或生成景物 | 可复用几何和放置结果，由场景选择接入 |
| [engine-world](modules/engine-world.md) | 实体住在哪、组件怎样连续遍历、区域何时装卸 | 组件页、空间选择、活动范围和变更记录 |

## 人物与物体怎样运动

| 模块 | 负责的决定 | 交付给下一层 |
| --- | --- | --- |
| [engine-physics](modules/engine-physics.md) | 当前形状能不能通过，受力的物体下一步在哪 | 同步查询视图、异步刚体位姿和接触反馈 |
| [engine-mover](modules/engine-mover.md) | 意图和根运动在碰撞约束下能执行多少 | 脚底、模式、动作事件和预测轨迹 |
| [engine-uaf](modules/engine-uaf.md) | 播放什么动作，何时求值，手脚如何对准接触点 | 动画事件、骨骼姿态与蒙皮矩阵 |

## 一份快照怎样变成画面

| 模块 | 负责的决定 | 交付给下一层 |
| --- | --- | --- |
| [engine-render-core](modules/engine-render-core.md) | 如何投影 World、复用静态块与资源、编译 GPU 工作 | 快照列、GPU Scene、帧内资源和执行包 |
| [render-geometry](modules/render-geometry.md) | 哪个普通网格、三角簇或体素砖覆盖像素 | 可见性标识、深度与层级遮挡历史 |
| [render-material](modules/render-material.md) | 在命中处读取什么表面，上一帧对应什么位置 | 材质属性、法线与运动信息 |
| [render-shadow](modules/render-shadow.md) | 主方向光从这块表面是否可见 | 主光阴影掩码 |
| [render-lighting](modules/render-lighting.md) | 如何求环境光、局部光、可见性与间接光 | 按后续用途区分的光照信号与缓存 |
| [render-denoise](modules/render-denoise.md) | 每路估计可以借多少历史和邻域信息 | 过滤后的阴影、直接光、漫反射和反射结果 |
| [render-effects](modules/render-effects.md) | 如何加入反射、透射、大气与粒子 | 合成颜色及相关中间信号 |
| [render-post](modules/render-post.md) | 怎样重建、曝光、泛光和映射到显示范围 | 显示分辨率的输出 |
| [render-ngx](modules/render-ngx.md) | 外部重建如何发现、协商、执行和回退 | 可选 DLAA、DLSS 与光线重建后端 |
| [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) | 命令落到哪条队列，资源何时能回收 | Vulkan 提交、时间戳、呈现或回读 |

表格按职责分组。真实执行时，一个包可以贡献多处工作，比如降噪会穿插在不同光照信号之间。要看具体次序，先看 [默认装配](../crates/engine-runtime/src/render_systems.rs)，再读 [运行时导出的依赖图](system-graphs.md)。要判断源代码能否反向引用，查看 [依赖边界](module-boundaries.md)。

## 旧场景与历史实验

[共享场景库](archive/scene-shared.md)、[Highpass 山路](archive/scene-highpass.md) 和 [Greenreach 河谷](archive/scene-greenreach.md) 已归档。[Switchyard 训练场](traversal.md) 保留动作示例和录像。当前可运行场景见 [Afterlight 检查入口](modules/scene-afterlight.md#可复现检查)。

核对工作区与场景注册可以分别执行以下命令。前者列出包关系，后者只检查 Studio 能发现的场景。

```powershell
cargo metadata --locked --no-deps --format-version 1
cargo run --release --locked -p citadel-studio -- --list-scenes
```
