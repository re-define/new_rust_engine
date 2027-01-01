# NewRustEngine 维护手册

## 先选工作流程

1. **开发和发布**　从[创建游戏项目](game-projects.md)开始，查[玩法示例](modules/game-skyway.md)、[移动规则](modules/game-skyway.md#移动与体力)、[动作重建](game-projects.md#角色动作与重建)和[可执行入口](modules/player-skyway.md)。场景检查和导入使用 [Studio](modules/citadel-studio.md)。
2. **理解架构**　沿[单帧交接](architecture.md)追踪输入到画面，按[接口契约](contracts-and-interfaces.md)确认谁能写数据，按[数据布局](data-structures-and-abi.md)维护格式版本。
3. **修改模块**　在下面的目录查入口，按各手册的“验证与排障”选回归，用[文档规范](writing-guide.md)维护本批改动。
4. **验证和运维**　先查[游戏验收与缺口](game-validation.md)、[引擎实测](validation.md)和[风险与排障](architecture.md#已知边界与排障)。构建环境、检查、报告与缓存维护见[本地自动化](automation.md)。

## 按改动查入口

| 想做的改动 | 先看 | 接着核对 |
| --- | --- | --- |
| 首次运行、增加控制台命令或面板 | [启动说明](../README.md) · [工作台](modules/engine-ui.md) | [命令和遥测](modules/engine-telemetry.md) · [宿主](modules/citadel-studio.md) |
| 修改流送预算、区块卸载、远处实体休眠或高频迁移 | [世界与 ECS](modules/engine-world.md) · [任务池](modules/engine-jobs.md) | [仿真](modules/engine-sim.md) · [基准与边界](validation.md) |
| 新增场景行为、定时音效和叠加 | [场景作者入口](modules/engine-sim.md) · [音频](modules/engine-audio.md) | [输入](modules/engine-input.md) · [HUD](modules/engine-hud.md) |
| 修改运动、动画事件或骨骼 LOD | [角色移动](modules/engine-mover.md) · [骨架求值](modules/engine-uaf.md) · [模块调度](modules/engine-sim.md#动画模块的执行时机) | [物理查询](modules/engine-physics.md) · [共享时钟](modules/engine-core.md) |
| 改材质、着色器或渲染阶段 | [渲染接口](modules/engine-render-api.md) · [渲染内核](modules/engine-render-core.md) | [布局与 ABI](data-structures-and-abi.md) · [构建器](modules/engine-shader-build.md) · [渲染图](modules/engine-rdg.md) |
| 排查画质或性能回归 | [评测工具](modules/engine-harness.md) · [渲染回归对照](validation.md#渲染与着色器复验2026-12-31) | [真机夹具](modules/engine-gpu-tests.md) · [自动化](automation.md) |
| 拆包、重构或交接维护 | [架构与线程](architecture.md) · [跨包契约](contracts-and-interfaces.md) | [分层策略](../crates/engine-runtime/tests/module_boundaries/layers.rs) · [文档规范](writing-guide.md) |

[工程约定](../AGENTS.md)说明基线、测试、提交与交付要求。在仓库根目录执行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Contracts` 可复查索引、分层、源码引用、手册及可执行示例。流送、独立导出与整机检查见[验证套件](automation.md)。

各手册链接本包清单和实现。用 `cargo tree --locked --offline -p engine-runtime --depth 1` 查实际依赖，[边界策略](contracts-and-interfaces.md#5-本地依赖边界与源码检查)约束合法依赖。目录按[生成规则](writing-guide.md#模块手册怎样帮助维护)排列。

## 六层模块目录

| 层级 | 模块手册 | 职责 |
| --- | --- | --- |
| 0 | [`engine-audio`](modules/engine-audio.md) | 场景音频与游戏时间事件 |
| 0 | [`engine-core`](modules/engine-core.md) | 实体句柄、内存池与帧时钟 |
| 0 | [`engine-gpu-abi`](modules/engine-gpu-abi.md) | CPU 与 GPU 共用的布局常量 |
| 0 | [`engine-hud`](modules/engine-hud.md) | 场景叠加图元与瓦片批次 |
| 0 | [`engine-input`](modules/engine-input.md) | 视口事件与手柄反馈 |
| 0 | [`engine-jobs`](modules/engine-jobs.md) | 计算调度、异步读取与三缓冲 |
| 0 | [`engine-shader-build`](modules/engine-shader-build.md) | Slang 编译、布局生成与 SPIR-V 检查 |
| 0 | [`engine-telemetry`](modules/engine-telemetry.md) | 控制台命令、只读快照与诊断采样 |
| 1 | [`engine-assets`](modules/engine-assets.md) | 资产注册、几何分页与材质归档 |
| 1 | [`engine-mover`](modules/engine-mover.md) | 角色移动、分层运动与翻越 |
| 1 | [`engine-physics`](modules/engine-physics.md) | 碰撞查询与异步刚体求解 |
| 1 | [`engine-procgen`](modules/engine-procgen.md) | 生物群落散布与分层生成调度 |
| 1 | [`engine-uaf`](modules/engine-uaf.md) | 动画图、动作选择与骨架求值 |
| 1 | [`engine-vfx`](modules/engine-vfx.md) | 粒子发射器、丝带与灯光数据 |
| 1 | [`engine-world`](modules/engine-world.md) | 流式世界、组件存储与跨区迁移 |
| 2 | [`engine-rdg`](modules/engine-rdg.md) | 渲染依赖图的编译与同步 |
| 2 | [`engine-render-api`](modules/engine-render-api.md) | 渲染快照、反馈与重构接口 |
| 2 | [`engine-render-core`](modules/engine-render-core.md) | 渲染调度、GPU 场景与跨帧缓存 |
| 2 | [`engine-rhi`](modules/engine-rhi.md) | 设备抽象、帧包与命令编码 |
| 2 | [`engine-rhi-vulkan`](modules/engine-rhi-vulkan.md) | Vulkan 设备、队列与资源退役 |
| 3 | [`render-denoise`](modules/render-denoise.md) | 阴影、漫反射与镜面历史过滤 |
| 3 | [`render-effects`](modules/render-effects.md) | 反射、透射、大气与粒子合成 |
| 3 | [`render-geometry`](modules/render-geometry.md) | 几何剔除、曲面细分与可见性光栅 |
| 3 | [`render-lighting`](modules/render-lighting.md) | 直接光、间接光与世界空间缓存 |
| 3 | [`render-material`](modules/render-material.md) | 材质分桶、表面求值与虚拟纹理 |
| 3 | [`render-ngx`](modules/render-ngx.md) | NGX 重构桥接与失效回退 |
| 3 | [`render-post`](modules/render-post.md) | 图像重构、曝光、色调映射与 HUD |
| 3 | [`render-shadow`](modules/render-shadow.md) | 光追阴影与虚拟阴影图 |
| 4 | [`engine-baker`](modules/engine-baker.md) | 离线几何与纹理烘焙 |
| 4 | [`engine-gpu-tests`](modules/engine-gpu-tests.md) | 真机测试夹具与图形回归 |
| 4 | [`engine-harness`](modules/engine-harness.md) | 无界面评测、质量门禁与采集 |
| 4 | [`engine-player`](modules/engine-player.md) | 独立游戏的装载、发布与窗口 |
| 4 | [`engine-runtime`](modules/engine-runtime.md) | 运行时总装、线程交接与插件 |
| 4 | [`engine-sim`](modules/engine-sim.md) | 仿真帧、场景构建与快照提取 |
| 4 | [`engine-ui`](modules/engine-ui.md) | 工作台、控制台与只读预览 |
| 5 | [`citadel-studio`](modules/citadel-studio.md) | 交互宿主、无界面评测与离线工具 |
| 5 | [`game-skyway`](modules/game-skyway.md) | 跨区平台跳跃的玩法库 |
| 5 | [`player-skyway`](modules/player-skyway.md) | Skyway Relay 可执行入口 |
| 5 | [`scene-afterlight`](modules/scene-afterlight.md) | 港城主场景、交通与战斗变体 |
| 5 | [`scene-meadow`](modules/scene-meadow.md) | 草甸季节变化、地形与白昼森林 |
