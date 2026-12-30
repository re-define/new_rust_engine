# 模块审查与回归入口

本页按包记录应保持的行为和需要追加的验证。表中最后一列是检查条件，不能据此断言该场景已经通过。实测环境、样本和数字见[验证记录](validation.md)。

## 先找失效边界

- **跨区后消失或重复**　保留实体代次、蓝图源槽、当前空间块和最新姿态。先查所在区的驻留与晋升索引，再查仿真域和渲染块版本。
- **反复进出后内存升高**　分开记录异步载荷、隐藏列页、稀疏叶、活动块和空闲块。把持续增长与一次性容量扩张分开。卸载后仍有引用时检查关系钩子与外部缓存。
- **定时音效缺失或重复**　按游戏秒、时间线、消息游标、声部和设备的顺序检查。确认重载后没有沿用旧票据，暂停时没有用墙钟补发。
- **画面回归**　先固定机位与时钟，再对照快照字段、资源绑定、图顺序和着色结果。定位路径见[架构审计](architecture-audit.md)。

新增或拆分包时同步[索引](README.md)、[架构](architecture.md)和[边界测试](../crates/engine-runtime/tests/module_boundaries.rs)。每个模块的修改步骤与复现命令在对应手册中。

## 第 0 层 · 基础、输入、音频与构建

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-core](modules/engine-core.md) | 块池容量换算采用受检乘法防溢出，编译期校验 64 B 块头大小与对齐，分配位图守卫双重释放。 | 扩大世界容量时验证块号上限、整池耗尽及跨位图回收。 |
| [engine-gpu-abi](modules/engine-gpu-abi.md) | 跨语言布局常量与 DAG 硬限制的单一真相源；主机侧数组维度转着色器常量时校验位宽，CPU 分桶与着色器共用 `HUD_TILE_SIZE`。 | 调整分组大小时同步检查边缘瓦片、线程数和调度上限。 |
| [engine-jobs](modules/engine-jobs.md) | `IoTicket` 单次交付配额，严格刷新等待在途任务，禁止 I/O 工作线程阻塞等待同池票据。 | 高速折返时分别统计排队取消、在途取消、实际读取字节和最长等待。 |
| [engine-telemetry](modules/engine-telemetry.md) | `catalog` 与 `bridge` 按特性解耦；桥接层仅承载命令、预览和遥测，不含主视口输入通道。 | 添加面板时检查关闭后的数据复制量及消费者落后一帧时的行为。 |
| [engine-shader-build](modules/engine-shader-build.md) | `compile_crate_shaders` 统一生成核心 25 项、VFX 4 项、HUD 2 项结构、Push Constant 反射常量与字段偏移断言。 | 修改共享结构后核对受影响的构建脚本、Slang 引用和 Rust 断言消费者。 |
| [engine-audio](modules/engine-audio.md) | 场景时间线按序派发，播放工作线程随场景退出。无界面不打开设备。 | 同时核对跨帧事件、磁盘拷贝、真实混音采样和默认设备的停止回收。 |
| [engine-input](modules/engine-input.md) | 主视口接收 Win32 键鼠事件，游戏线程轮询 XInput 并控制震动；失焦、断连和切场景清除持续输入。 | 用实体手柄验证热插拔、双设备同时按键、控制台抢焦和震动停止；其他平台需补齐原生后端。 |
| [engine-hud](modules/engine-hud.md) | `HudFrame` 按绘制顺序记录矩形、位图文字、进度条和准星；`HudBatch` 仅索引被覆盖的 16×16 输出瓦片。 | 按重叠图元数和覆盖面积测量上传量；需要中文时再引入字形图集与排版。 |

## 第 1 层 · 资产、世界与仿真

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-assets](modules/engine-assets.md) | 版本与网格同锁读取，冷 CPU 几何回收前核对实例与磁盘可恢复性；纹理编码前拒绝不完整像素。 | 交替执行热替换、预览和回访，对照资产版本、归档键与恢复后的几何。 |
| [engine-procgen](modules/engine-procgen.md) | 零半径规则与跨层排斥保持一致；HiGen 复用候选数组，每帧仅对入选项排序。 | 在共享边界比较不同生成次序、种子和分帧预算下的落点及最小间距。 |
| [engine-world](modules/engine-world.md) | 流送列页私有构建后发布。首次晋升离开源页，后续跨区按同一归属回填空间行。稀疏叶和空块按占用回收。 | 保留一行的往返迁移、旧请求和满池重试都要校验。共享父级退场需单独测最慢区块。 |
| [engine-physics](modules/engine-physics.md) | 查询发布时重建动态采样范围，瞬移恢复权威旋转并清空预测样本；动静 QBVH 原点分离避免跨块重平衡尖峰。 | 按刚体数、旋转速度和移动平台密度比较查询树更新耗时与接触连续性。 |
| [engine-mover](modules/engine-mover.md) | 修饰器到期与标签取消共用保序筛选，每项仅执行一次 `on_end`，支持步内时间退还与平台动量继承。 | 新增叠加技能时回放同时结束、标签取消和步内时间退还，核对状态与冲量。 |
| [engine-uaf](modules/engine-uaf.md) | 扇区判断统一处理 ±180° 跨越，首选与排序查询分别保留声明顺序与权重语义，固定步与展示采样共用游标校验。 | 扩充动作库前记录搜索候选数、姿态共享率及脚锁漂移。 |
| [engine-vfx](modules/engine-vfx.md) | 按系统一次性预留发射器槽，旧实例保留原资产版本，存活粒子继续占用退役槽防新效果覆写。 | 高密度爆发时同时检查创建失败次数、残留粒子寿命和视距恢复后的补发。 |

## 第 2 层 · 硬件抽象、渲染图与渲染内核

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-rhi](modules/engine-rhi.md) | 提交前校验拆分屏障设置/等待配对、Push Constant 边界及未汇合队列尾部，保持零后端依赖。 | 增加队列工作时构造独立的计算、传输尾批次，验证最终图形提交等待完整。 |
| [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) | 暂存环回绕按物理偏移对齐；帧槽与交换链图像分离同步并传播时间线错误；PTLAS 核对分区与全局上限，异常退出独立通知各等待方。 | 窗口持续缩放、最小化和大块上传并发时检查释放失败、超时及资源峰值。 |
| [engine-rdg](modules/engine-rdg.md) | 合并通道严守读后写屏障偏序不提前；图捕获直接读取跟踪资源标签，保留捕获前已登记名称。 | 修改合批或别名算法时，对比关闭合批与延长生命周期两组画面和屏障数。 |
| [engine-render-api](modules/engine-render-api.md) | 快照扩展包共享不可变数据且隔离在途帧；时间线采集独立于同步图捕获，RVT 印记淘汰同步标脏。 | 新增快照包时检查替换后旧帧可读、跨视口尺寸与资源生命周期。 |
| [engine-render-core](modules/engine-render-core.md) | 瞬态池延迟至下帧绑定前按观察期重排；光追后端与场景绑定，近场风动按实例筛选、远景保留静态几何；静态页并行准备并按序上传，合并首帧组表；静态/动态光追预算分离并复用 KHR 动态姿态。 | 复测 22 m 风动边界、同相位远近实例和 HLOD 往返，分别记录常驻显存与切换峰值。 |

## 第 3 层 · 渲染特性

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [render-geometry](modules/render-geometry.md) | 分开录制传统索引与簇绘制，显式声明软光栅与细分阶段对材质、蒙皮和虚拟纹理的读取。 | 在视锥边缘和遮挡恢复时对照硬件、软件光栅的覆盖与深度。 |
| [render-material](modules/render-material.md) | `RvtBake` 排在硬件/软件光栅与细分之前；材质分箱注册时校验间接调度范围。 | 扩展分箱时验证覆盖保留槽的行为以及地形踩踏是否同帧可见。 |
| [render-shadow](modules/render-shadow.md) | VSM 状态按视口惰性创建，主光追路径可跳过 VSM 分配；校验与重试阶段统一核对体素任务上限。 | 同一机位比较光追与 VSM 的遮挡方向、级联接缝及动态投影跟随。 |
| [render-lighting](modules/render-lighting.md) | 云场缓存键取实际上传覆盖率，显式声明天空球谐与光源网格读取；区分探针追踪与命中解码依赖，半分辨率 GTAO 保留投影修正与直接采样滤波。 | 晴天、阴天再恢复时比较同一接收面；光照模式切换时检查缓存按需创建和释放。 |
| [render-denoise](modules/render-denoise.md) | 时域与空间滤波统一声明相机和可见性缓冲；外部重建器接管降噪时保留 HDR 合成。 | 分离测试静态噪声、移动遮挡后的残影以及重建器切换后的首帧。 |
| [render-effects](modules/render-effects.md) | 反射分类与追踪共用 BRDF 查找表，默认屏幕优先、硬件补查并按 GGX 宽度 `r²` 混合；Niagara 历史按视口隔离且首帧不重复清池。 | 湿路面同时测反射对比、时间方差与亮度反转次数，并关注反射入队像素变化。 |
| [render-post](modules/render-post.md) | `HudComposite` 在最终调试视图之后合成且不进入时域历史，无图元时跳过；原生 TAA 区分天空运动粒子与几何边缘反射抖动。 | 对比 HUD 开关下的截图、奇数尺寸边缘像素、透明叠加和 GPU 耗时。 |
| [render-ngx](modules/render-ngx.md) | 构建期核对 SDK 头文件、目标库与跨语言关键字段偏移，保留 Windows 路径语义，无 SDK 时回退原生路径。 | SDK 升级后分别验证不同输入输出分辨率、切镜清历史及初始化或求值失败的回退。 |

## 第 4 层 · 仿真总装与工具

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-sim](modules/engine-sim.md) | 角色名册共享只读快照，后台调度跳过休眠角色，刚体跟踪按最终驻留状态去重；场景经 `authoring` 获取纯 CPU 类型。 | 分开统计全速、降频、后台和休眠角色，测量集中唤醒时的候选数与姿态更新耗时。 |
| [engine-runtime](modules/engine-runtime.md) | 同步回读与排空前先消费旧帧驻留反馈；合并场景 HUD 与诊断信息，按面板订阅生成检查数据；共享离线 Cargo 元数据校验边界、卫生与文档。 | 异步切同步、跨场景切换和关闭时间线后检查反馈帧号、数据复制量与残留订阅。 |
| [engine-ui](modules/engine-ui.md) | 默认仅显示视口与控制台，`ui list` / `ui hide` 按需切换面板；资产面板与预览只读不修改场景；GPUI 0.3 异步开窗，停机等待交换链释放。 | 逐项核对预览、控制台与主视口焦点，验证关闭面板后视口恢复及快捷键互斥。 |
| [engine-baker](modules/engine-baker.md) | 跨场景纹理按含位移槽的完整归档内容键去重；流送页校验失败保留重试能力。 | 同一图像使用不同采样语义时核对产物，损坏归档后比较重试结果与干净构建。 |
| [engine-harness](modules/engine-harness.md) | 拒绝零帧基准，按工作量、世界、计时、几何与光照分节输出；固定机位执行画质判定，完整测量窗口执行队列校验。 | 固定帧数、分辨率和路径，独立采集吞吐、GPU 时间戳及资源验证结果。 |
| [engine-player](modules/engine-player.md) | 由清单选择已编译逻辑。检查资源闭包、哈希和所有区块后发布。独立窗口销毁晚于渲染线程。 | 破坏文件或重命名 EXE 时拒绝启动，换路径和空缓存时应能运行。 |
| [engine-gpu-tests](modules/engine-gpu-tests.md) | 光学夹具在场景安装后应用指定配置，覆盖真实解码节点、按需几何池、三条光追路径、HUD 像素顺序与日间 VSM 开关恢复对照。 | 资源校验与光影断言分别执行；新增画质场景时保存采样区域、时钟与阈值依据。 |

## 第 5 层 · 场景与宿主

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [scene-afterlight](modules/scene-afterlight.md) | 仅依赖高层纯 CPU 构建接口；主店招上下双灯带参与局部投影；人车空间探针按帧重建有效键并复用桶容量防空键累积。 | 人流高峰时记录邻域候选数、避障耗时和路口等待，折返后核对灯光与水面实例。 |
| [scene-meadow](modules/scene-meadow.md) | 共享季节时钟，权重稳定时跳过遍历，渐显终点恢复基础缩放；地表按当帧线性矩阵与雪量实时着色，换季不触发重烘跳变。 | 多次跨季后检查道具尺寸、衣物挂点、地形颜色和雪地印记连续性。 |
| [game-skyway](modules/game-skyway.md) | 各系统在调度中读取动作、驱动 Mover 并根据真实接触更新检查点。平台重新发布时恢复组件。 | 对照角色代次、平台新代次、落地与视图重置，覆盖高频往返和冷区重开。 |
| [player-skyway](modules/player-skyway.md) | 可执行入口只负责链接，不负责输入或玩法。 | 校验 Release 依赖、重定位、独立窗口出图、重开和退出。 |
| [citadel-studio](modules/citadel-studio.md) | 连接原生视口与输入模块，重建场景前后重置输入；项目切换校验代次并事务化处理未保存清单；导入只建资产引用不增 `placements`，启动与停机均传播错误。 | 覆盖损坏场景回滚、同名导入、预览回执过期和无界面构建，核实场景清单未产生额外实例。 |

## ECS 在哪些路径上已有收益

[灯光提取](../crates/engine-sim/src/extract/lights.rs)与[物理激活](../crates/engine-sim/src/simulation/bodies/activity.rs)调用 `query_activated<T>`。稠密组件进入[按页查询](../crates/engine-world/src/ecs/archetype/world_ops.rs)，同一来源的相邻页共享驻留判定，未激活的整页可以跳过。[相同输入的对照](validation.md)显示，部分区块激活时加速最明显。稀疏组件仍按实体检查，逐行遍历在本次对照中没有改善。

[流送阶段](../crates/engine-world/src/world/partition/stream.rs)先处理已有移动，[仿真帧](../crates/engine-sim/src/sim_runtime/frame.rs)再处理移动和物理产生的新位置。一次屏障只处理每个脏槽的最后位置。运行时实体可以改变空间行，同时保留组件页地址、稀疏附件和父子关系。新增系统若持有物理行下标，即使实体仍存活，也会在尾行回填后读错对象。

[私有列页](../crates/engine-world/src/world/partition/build.rs)分摊构建工作，取消无需先发布实体。[卸载](../crates/engine-world/src/world/partition.rs)仍要维护关系边、通知和代次，不能仅用清空整页的时间估算。优先分别观察共享父级的最慢退场时间、存档预检和整批发布时长，再决定是否拆小区块。低密度运行时区块各有独立尾块，不能从总空闲行数推断某个目标一定有可用行。

### ECS 与流送收益判断方法

跨区时用[迁移基准](../crates/engine-world/examples/migration_bench.rs)将变换写入与迁移屏障拆开测。检查代次、位置、组件行址和屏障后的占用块峰值。流送预算以载荷计，内存还需分别看页目录、缓存和稀疏叶。

1. **查询微基准**：用[分区基准](../crates/engine-world/examples/partition_bench.rs)校验按页过滤与逐行过滤返回相同实体 ID 及顺序，再比较 `page_us` 与 `row_us` 中位数（稀疏组件仍逐行判定，FastGeo 不计入 ECS 行）。复现命令与参考数据见[真机验证](validation.md)。
2. **发布与等待拆解**：分开排查 `pending_read_bytes`、`ready_bytes`、`pending_builds`、`deferred_transitions` 与 `blocking_flushes`——在途读取积压查 I/O 与解码，就绪字节积压查提交预算、钩子与大区块发布。
3. **整帧对照**：在相同路线、帧数、硬件与预热缓存下交替跑基线与修改版，联合对照墙钟吞吐、GT/RT 耗时、GPU 时间戳、显存峰值与长帧分位数；若仅查询变快而整帧无变化，转向排查渲染、物理或同步等待。
