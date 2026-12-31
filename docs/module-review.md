# 模块审查与回归入口

按包列出近期修正、保留的设计和下一次修改的检查条件。表末列包括尚未覆盖的场景。实测样本见[引擎验证](validation.md)和[游戏验收](game-validation.md)。

## 先找失效边界

- **跨区后消失或重复**　保留实体代次、蓝图源槽、当前空间块和最新姿态。先查所在区的驻留与晋升索引，再查仿真域和渲染块版本。
- **反复进出后内存升高**　分开记录异步载荷、隐藏列页、稀疏叶、活动块和空闲块。把持续增长与一次性容量扩张分开。卸载后仍有引用时检查关系钩子与外部缓存。
- **定时音效缺失或重复**　按游戏秒、时间线、消息游标、声部和设备的顺序检查。确认重载后没有沿用旧票据，暂停时没有用墙钟补发。
- **画面回归**　先固定机位与时钟，再对照快照字段、资源绑定、图顺序和着色结果。定位路径见[架构审计](architecture-audit.md)。

新增或拆分包时同步[索引](README.md)、[架构](architecture.md)和[边界测试](../crates/engine-runtime/tests/module_boundaries.rs)。每个模块的修改步骤与复现命令在对应手册中。

## 第 0 层 · 基础、输入、音频与构建

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-core](modules/engine-core.md) | 标签注册共享前缀存储，反序列化去重并拒绝无效哨兵。块池守卫对齐和重复释放。 | 跨世界按名重映射标签。扩大池时复测块号上限和跨位图回收。 |
| [engine-gpu-abi](modules/engine-gpu-abi.md) | 编译时核对位域、反馈槽、分组与 DAG 容量。共享头从同一布局生成。 | 改枚举或上限时同时核对哨兵、Rust 偏移、生成头及实际调度。 |
| [engine-jobs](modules/engine-jobs.md) | 任务提交异常归还未发出的计数，外池前置持有调度使用权。I/O 长度预算不会回绕。 | 验证取消、失败与关停交错。手动构造的循环等待仍会阻塞。 |
| [engine-telemetry](modules/engine-telemetry.md) | 单遍计算滑动窗口均值和分位点，累计计数饱和，桥接层按需传递命令、预览和遥测。 | 窗口长度变化时与完整排序对照。面板关闭后看复制量。 |
| [engine-shader-build](modules/engine-shader-build.md) | 反射拒绝循环类型、无效指针和溢出，生成布局断言直接消费实际符号。 | 换编译器后对比全部生成物。仅经 PATH 找到的同路径工具被替换后要主动重建。 |
| [engine-audio](modules/engine-audio.md) | 场景按游戏时钟派发。静态和流式声部在同批播放后立即暂停时也能静音和恢复。 | Kira 升级后复测混音样本、跨批命令、寻址、停止回收与设备故障。 |
| [engine-input](modules/engine-input.md) | 工作台和独立游戏各自管理按键。失焦、断连和切场景清理持续输入，旧拖拽按代次失效。 | 实体手柄复验热插拔、双设备重叠按键和震动停止。 |
| [engine-hud](modules/engine-hud.md) | 顺序保留绘制图元，整批预检瓦片范围并复用索引暂存。分配与容量错误传给渲染端。 | 高覆盖时记录命中数、每个命中多用的 4 B 暂存及上传开销。 |

## 第 1 层 · 资产、世界与仿真

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-assets](modules/engine-assets.md) | NDAG 解码按表检查范围、校验值与引用。VTEX 烘焙复用暂存。预览和 glTF 解码先检查尺寸。 | 保留损坏索引、旧版拒绝和二进制等价对照。版本升级重烘源资产。 |
| [engine-procgen](modules/engine-procgen.md) | 稀疏分桶容量按候选数约束，极远相机位置仍可安全裁剪。 | 对照密集与稀疏输入，复测边界、确定性和重访。 |
| [engine-world](modules/engine-world.md) | 跨区批次复用目的地尾块，部分提交也刷新活动索引。加载失败释放预算，失败的邻区可重试。 | 跟踪蓝图晋升、持久化与跨区回收。分开测迁移、退场、稀疏叶与块占用。 |
| [engine-physics](modules/engine-physics.md) | 同帧多次平台目标保持帧初插值起点，触发状态随刚体回收。动静查询树分别维护原点。 | 集中增删仍涉及有序数组移动。按数量测更新时间与接触连续性。 |
| [engine-mover](modules/engine-mover.md) | 小半径找地与分段轨迹使用实际碰撞尺度。暂停或休眠时到来的传送只发布一次。 | 覆盖晚注册、同帧多次传送、跨原点与平台动量继承。 |
| [engine-uaf](modules/engine-uaf.md) | 姿态历史和曲线游标跟随角色，暂停传送解除旧脚锚并清空插值，保留播放状态。 | 交替复用工作线程，核对缺骨骼、跳采、跨区重生和脚锁漂移。 |
| [engine-vfx](modules/engine-vfx.md) | 复用排序游标，按共享生成环剩余容量截断请求。保留需求计数，超额不积压到下帧。 | 密集爆发后检查粒子寿命、环槽复用、请求与实际生成差额。 |

## 第 2 层 · 硬件抽象、渲染图与渲染内核

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-rhi](modules/engine-rhi.md) | 提交前拒绝无效等待阶段和上传范围。图像批量注册一次声明采样与存储需求并返回结果。 | 扩展提交原语时检验因果顺序、队列汇合和失败后的所有权。 |
| [engine-rhi-vulkan](modules/engine-rhi-vulkan.md) | 核对堆类型和放置基址，整批预留图像槽，部分失败可清理。按实际队列等待并延迟归还。 | 裸槽号复用后仍靠持有者区分代次。另测驱动分配失败及不同物理队列拓扑。 |
| [engine-rdg](modules/engine-rdg.md) | 按三队列可执行顺序约束别名区间，间接参数覆盖实际读取范围。装箱复用回收索引。 | 跨队列方案与独立图遍历对照，再查关闭合批与延长生命周期的画面。 |
| [engine-render-api](modules/engine-render-api.md) | 快照扩展隔离在途帧。RVT 印记与失效按同一时间线更新，重构前检查输入输出尺寸。 | 重建失败后核对旧快照、下一帧重试与不同视口尺寸。 |
| [engine-render-core](modules/engine-render-core.md) | 纹理替换、虚拟页发布与瞬态堆重排先准备再提交。落选的并发初始化释放资源，按实际时间线退役。 | 主视口复验扩容失败、反馈滞后、场景切换和射线池重建。辅助视口仍缺生产调用。 |

## 第 3 层 · 渲染特性

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [render-geometry](modules/render-geometry.md) | 遮挡恢复跨渲染段保留已有深度，补全两处 HiZ 反馈同步与簇表读取。 | 视锥边缘对照软硬光栅覆盖、深度和遮挡恢复。 |
| [render-material](modules/render-material.md) | 同视口分箱共用资源追踪，仅按索引与视口变动重绑 RVT。 | 扩充分箱时核对间接调度和同帧地形踩踏。 |
| [render-shadow](modules/render-shadow.md) | 单层遍历只需一个 VSM 队列，连续投影批次借用原切片。重试与检查共用容量。 | 复验多层树、超限恢复、级联接缝和动态投影。 |
| [render-lighting](modules/render-lighting.md) | 按实际光源、TLAS 和缓存需求准备队列，命中分支声明实际缓存与虚拟纹理读取。 | 对照屏幕、硬件和回退，查 GI、BRDF、零光源和缓存切换。 |
| [render-denoise](modules/render-denoise.md) | 按视口管理冷启动、历史激活和停用，已滤波样本不可再次绑定为输入。 | 固定湿路面机位，记录反射对比、时间方差与亮度反转。 |
| [render-effects](modules/render-effects.md) | 声明粒子与各着色变体的原子反馈和 RVT 读取。粒子包在分配前验限。 | 检查空包、超限、失效页和远距离位移。 |
| [render-post](modules/render-post.md) | 按实际读取登记 TAA 与调试资源。HUD 扩容在写入成功后发布，合成结果不进时域历史。 | 对照 HUD 开关、奇数边缘、透明顺序及失败重试。 |
| [render-ngx](modules/render-ngx.md) | 创建特性前校验尺寸。Windows 库定位保留原生路径，求值失败回退到完整原生帧。 | SDK 升级后核对两档分辨率、切镜和创建或求值失败。 |

## 第 4 层 · 仿真总装与工具

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [engine-sim](modules/engine-sim.md) | 调度注册失败不留半个节点。角色睡眠、移位和重装按身份重新激活，蒙皮快照轮换保留。 | 区分休眠与低频，测集中唤醒候选数、姿态更新和在途引用。 |
| [engine-runtime](modules/engine-runtime.md) | 渲染线程启动、重置和关闭均反馈失败。按槽恢复提交状态，排空前处理旧回执。 | 交错测试异步转同步、错误断连、重载和停机。 |
| [engine-ui](modules/engine-ui.md) | 默认视口与控制台。资产目录按会话和修订刷新，预览先核对身份与 BGRA8 长度。 | 多次切换面板、焦点与项目，检查旧回执、图像释放和快捷键互斥。 |
| [engine-baker](modules/engine-baker.md) | 并行烘焙借用网格并复用缓存键，按名称稳定排序去重。纹理键包含位移和采样语义。 | 同名异源与同图异语义分别对照产物，损坏后重试须与干净构建一致。 |
| [engine-harness](modules/engine-harness.md) | 按反馈帧号锁定测量窗口，收齐最后的队列计数。输出路径和实际生成文件共用计划。 | 单帧窗口核对预热、反馈与排空，分开做吞吐、时间戳和资源校验。 |
| [engine-player](modules/engine-player.md) | 遍历安装树时核销索引，模型按实际引用验证闭包。回放仅打开一次，读写共用长度上限，逐帧刷新报告。关闭输出管道仍能完成资源检查。 | 复测重复项、嵌套目录、损坏模型、缓存隔离和窗口正常退出。 |
| [engine-gpu-tests](modules/engine-gpu-tests.md) | 光学夹具检查当前样本并显式收尾，复用局部采样。覆盖间接地址、实际绑定、季节循环和资源退役。 | 新增画质断言时保存区域、时钟和阈值依据，单独验证设备故障。 |

## 第 5 层 · 场景与宿主

| 模块 | 当前状态与关键不变量 | 后续验证或优化条件 |
| --- | --- | --- |
| [scene-afterlight](modules/scene-afterlight.md) | 停车按车道保守预筛后执行原精确判断。主店招上下灯带参与局部投影。 | 全路网回放路口与超车，折返检查灯光、行人和水面。 |
| [scene-meadow](modules/scene-meadow.md) | 季节稳定时跳过重复写入，潜水钟网格和草丛复用旋转计算。 | 对照纹理像素、接缝与季节端点，检查衣物挂点和雪地印记连续性。 |
| [game-skyway](modules/game-skyway.md) | 调度内按接触更新检查点。暂停回程同帧更新角色、相机、部件、空间块与 HUD。 | 重访核对平台新代次、跳跃接触、重生、暂停保持和恢复后第一步。 |
| [player-skyway](modules/player-skyway.md) | 入口仅链接项目与通用宿主。发布脚本在仓库外检验闭包、独立进程与两条路线。 | 复验发布依赖、重定位、只读安装和独立窗口。保留入口的链接职责。 |
| [citadel-studio](modules/citadel-studio.md) | 预览请求与完成各留最新项。输入错误走统一排空。输出计划拒绝场景资产碰撞及硬链接别名。 | 覆盖无界面构建、热切、过期预览、空路线、同名导入与现有资产保护。 |

## ECS 在哪些路径上已有收益

[灯光提取](../crates/engine-sim/src/extract/lights.rs)与[物理激活](../crates/engine-sim/src/simulation/bodies/activity.rs)调用 `query_activated<T>`。稠密组件进入[按页查询](../crates/engine-world/src/ecs/archetype/world_ops.rs)，同一来源的相邻页共享驻留判定，未激活的整页可以跳过。[相同输入的对照](validation.md)显示，部分区块激活时加速最明显。稀疏组件仍按实体检查，逐行遍历在本次对照中没有改善。

[流送阶段](../crates/engine-world/src/world/partition/stream.rs)先处理已有移动，[仿真帧](../crates/engine-sim/src/sim_runtime/frame.rs)再处理移动和物理产生的新位置。一次屏障只处理每个脏槽的最后位置。运行时实体可以改变空间行，同时保留组件页地址、稀疏附件和父子关系。新增系统若持有物理行下标，即使实体仍存活，也会在尾行回填后读错对象。

[私有列页](../crates/engine-world/src/world/partition/build.rs)分摊构建工作，取消无需先发布实体。[卸载](../crates/engine-world/src/world/partition.rs)仍要维护关系边、通知和代次，不能仅用清空整页的时间估算。优先分别观察共享父级的最慢退场时间、存档预检和整批发布时长，再决定是否拆小区块。低密度运行时区块各有独立尾块，不能从总空闲行数推断某个目标一定有可用行。

### ECS 与流送收益判断方法

跨区时用[迁移基准](../crates/engine-world/examples/migration_bench.rs)将变换写入与迁移屏障拆开测。检查代次、位置、组件行址和屏障后的占用块峰值。流送预算以载荷计，内存还需分别看页目录、缓存和稀疏叶。

1. **查询微基准**：用[分区基准](../crates/engine-world/examples/partition_bench.rs)校验按页过滤与逐行过滤返回相同实体 ID 及顺序，再比较 `page_us` 与 `row_us` 中位数（稀疏组件仍逐行判定，FastGeo 不计入 ECS 行）。复现命令与参考数据见[真机验证](validation.md)。
2. **发布与等待拆解**：分开排查 `pending_read_bytes`、`ready_bytes`、`pending_builds`、`deferred_transitions` 与 `blocking_flushes`——在途读取积压查 I/O 与解码，就绪字节积压查提交预算、钩子与大区块发布。
3. **整帧对照**：在相同路线、帧数、硬件与预热缓存下交替跑基线与修改版，联合对照墙钟吞吐、GT/RT 耗时、GPU 时间戳、显存峰值与长帧分位数；若仅查询变快而整帧无变化，转向排查渲染、物理或同步等待。
