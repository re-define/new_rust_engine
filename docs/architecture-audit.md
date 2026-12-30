# 架构审计与剩余风险

审计以实际生产路径为准。先沿[线程与数据流](architecture.md)锁定写入者，用[接口契约](contracts-and-interfaces.md)和[布局表](data-structures-and-abi.md)检查交接，再用[单包验证](module-review.md)和[本地门禁](automation.md)复现。

## 独立游戏接入

[项目审查](game-projects.md)记录了哪些能力直接复用，缺口和分级工作项见[独立验收](game-validation.md)。需要持续检查三件事。项目内容不得进入通用宿主。离线与运行时必须解析同一批资源。跨区时相机、碰撞和可见性必须跟随同一位玩家。

## ECS、流送与设备边界

| 风险 | 守住的条件 | 仍需观察 |
| --- | --- | --- |
| 高频迁移导致碎片 | 运行时行从同区块同归属尾块回填，修正替换行索引。空块及时归还 | 不同区块和归属不能共享尾行。大量低密度区块仍会有部分占用的块 |
| 加载取消后隐性驻留 | 构建期间保留载荷计量。取消释放预留 ID、隐藏块和列值，单签名限制清空页缓存 | 请求数组、实体槽、散列表与操作系统分配器可能保留峰值容量 |
| 存档恢复产生瞬时副本 | 只在消费时复制单行，先拒绝无效坐标、变换和常驻标签，取消时释放隐藏实体 | 构建前会线性检查存档差分，最终发布仍需逐行填写位置表 |
| 关系密集区块长帧 | 内置解除关系动作直接入队，保留通知顺序。大批退场排空后归还超限缓冲，测试核对回调交错、反向索引与子链 | 共享父级的十万行退场仍明显贵于普通网格，见[对照数据](validation.md) |
| 旧场景声音串入新场景 | 时间线票据带场景身份，混音器和独立消息游标随场景销毁 | 实际出声延迟取决于帧、解码和设备。更换输出设备可重载场景 |
| 文档与实现漂移 | 每包检查层级、实现链接、章节、源码树、验证命令 | 人工核对单位、适用条件与示例含义，遵循[文档规范](writing-guide.md) |

## 当前架构保障与可重复验证

| 领域 | 当前结构不变量与设计保障 | 可重复验证入口 |
| --- | --- | --- |
| 分层与边界隔离 | 六层单向无环依赖；`engine-sim` 及场景包经 `engine_sim::authoring` 保持传递零 GPU/Vulkan；`engine-rdg` 与所有 `render-*`（`render-ngx` 可选 `sdk` 特性除外）零 Vulkan 泄漏；`engine-render-core` 零 `engine-world` / `engine-vfx` 依赖。 | `module_boundaries`（`scripts/check.ps1 -Suite Contracts`） |
| 跨语言 ABI 与着色器 | `engine-gpu-abi` 为核心 25 项、VFX 4 项、HUD 2 项共享布局与常量唯一真源；`engine-shader-build` 统一编译期反射 Push Constant（`<= 128 B`）并生成字段偏移断言；187 个 `.slang` 归入规范功能子目录且零孤立。 | `engine-shader-build` 单测、`repo_hygiene`、`optical_shader_contracts` |
| ECS 与分区流送 | 主区块与叠加层按标签隔离，区块目录携带真实内容边界，严格刷新接管在途请求与分批构建；按页驻留过滤与 `SpatialHashSceneIndex` 增量同步驱动 `.ndag` 预取；大反向关系表按完整代际实体 ID 索引，I/O 线程回传逻辑字节，后台 LOD 跳过休眠角色。 | `partition_bench`（2,048 行上限与两轮查询 ID 顺序核对）、`engine-world` / `engine-sim` 单测、`migration_bench` 的往返行址与块数校验 |
| 物理、移动与动画 | `QueryWorld` 拆分动静 QBVH 原点（4 km 宽容阈值避免跨 128 m 静态重平衡尖峰），为高速刚体提供子步外推包络与移动平台跟随；`Mover` 支持步内时间退还与保序修饰器回收；`UAF` 采用扁平连续 `MotionBank`、单位化最短弧插值与远景相位桶蒙皮共享。 | `engine-physics`、`engine-mover`、`engine-uaf`（含文档内嵌 JSON 校验） |
| 资产与离线烘焙 | 跨场景材质按含位移槽的完整纹理归档键去重；冷 CPU 几何回收同锁校验实例与磁盘可恢复性；`.ndag` v13 与 `.vtex` v5 支持纯 CPU 并行离线烘焙，损坏页校验失败保留重试能力。 | `engine-assets`、`engine-baker`、`engine-render-core` 重载恢复测试 |
| RHI 与 RDG 编译 | `RhiFramePacket` 提交前校验拆分屏障配对、Push Constant 边界与未汇合队列尾部；暂存环回绕按物理偏移对齐；RDG 合并通道保持读后写屏障偏序，并行次级录制逐 Pass 执行资源审计；瞬态池延迟至下帧视口绑定前按观察周期重排。 | `engine-rhi`、`engine-rhi-vulkan`、`engine-rdg` 单测与 `--validate-resources` |
| 渲染总装与惰性资源 | `RvtBake` 先于硬件/软件光栅与细分执行，相机、蒙皮与纹理页表显式声明读写；VSM、Niagara 与帧目标历史按视口隔离；体素、细分、VSM 与 RVT 的缓冲及管线束按场景特性按需分配，默认不复制甘特图资源名。 | RDG 总装顺序测试、多视口测试与日间 VSM 开关对照 |
| 静态网格流送 | 新静态页按工作池并行准备、按原序分配 GPU 槽并合并首帧组表写入；解绑退役共享页的原资产，带基础缓冲的 DAG 在帧完成后释放，光追映射变更同步刷新静态绑定。 | `engine-render-core` 共享页复用、溢出回读与静态页重绑测试 |
| 光追持久池与 KHR 回退 | 静态页（131,072 槽）与动态实例（65,536 槽）预算分离，预检拒绝超限时保持既有映射；几何页、CLAS 与 TLAS 绑定同一加速后端，近场风动按 22 m 筛选且远景保留静态几何；PTLAS、KHR-TLAS 与标准 KHR 均复用 `PersistentRayPool`，动态蒙皮按精确矩阵去重并对齐已退休上传槽。 | 三后端 240 帧资源审计、131,072 静态槽边界与碎片复用测试 |
| 光照与混合反射 | GI12 世界缓存救援扣除直达天光；反射分类与追踪共用 BRDF 查找表，默认屏幕优先、硬件补查并按 GGX 宽度 `r²` 混合；细长店招灯管采用确定性采样避免随机闪烁。 | `engine-gpu-tests` 光学/湿路/屏外反射与多视角连续性测试 |
| 时域、地表与 HUD | 原生 TAA 对齐风格化半影与反照率，区分天空粒子与几何轮廓亚像素换面，外部重构按输入法线判天；RVT 保留静态覆雪遮罩，换季按当帧矩阵与雪量实时着色；`HudComposite` 合并诊断与自定义图元且置于调试视图之后，不进入时域历史。 | `--quality-gate`、`--flicker-audit`、三季过渡与 HUD 真机像素读回 |
| 交互音频 | 原生播放由 Studio 的 `ui` 特性或 Windows 独立宿主装配。游戏时钟驱动有界队列，切场景时先释放旧混音器。 | `engine-audio` 原生混音测试、`engine-sim` 时钟与场景烘焙测试、`audio_probe` 真机验证 |
| 视口、窗口与工程管理 | 主视口键鼠与 XInput 振动归 `engine-input`，GPUI 负责控制台与按需订阅面板；资产预览绑定独立相机且不改动场景实例；项目切换按代次隔离异步回执并事务化移交活体交换链，停机先停帧、释放交换链再销毁原生窗口。 | `engine-input` 原生窗口测试、`engine-ui` 与 `citadel-studio` 开关窗及热切回归 |
| 自动化门禁与代码卫生 | `-Suite Contracts` 锁死依赖边界、文档路径与代码卫生（禁用 `#[allow(dead_code/too_many_arguments/warnings)]`、环境变量白名单、着色器目录规范、生产/测试文件行数上限 700/800 与 GPU 测试隔离）；`-Suite Gpu` 串行验收光学、GPU 套件、双场景画质门禁、日间 VSM 与 GPUI 窗口。 | `scripts/check.ps1`、`.githooks/pre-push`、`crates/engine-runtime/tests/repo_hygiene.rs` |

## 已知权衡与后续关注项

- **纯 KHR 光追回退成本**：标准 KHR 路径需为不同活跃蒙皮姿态维护独立 BLAS，在密集人群场景下显存峰值与渲染线程耗时显著高于 PTLAS / KHR-TLAS，且植被走静态 BLAS 不含风动反射变形；后续优先压缩活跃蒙皮 BLAS 驻留开销。
- **整帧瓶颈与长帧来源**：ECS 按页查询已显著降低激活筛选成本，但大区块同步发布、碰撞就绪、父子级联与 GPU 静态页突发注册仍是主要 CPU 长帧源；GPU 侧以 PTLAS 脏分区比例、GI 探针失效与光追阴影射线数为主要优化抓手。
- **平台输入与外设验证**：`engine-input` 当前原生后端面向 Windows（Win32 + XInput），其他桌面平台需按需补充原生接入；实体手柄的物理摇杆、扳机与震动体验需在真机外设上人工复核。
- **HUD 排版范围**：`engine-hud` 当前面向固定位图字形与 16×16 分块像素合成，暂不包含动态字体图集与复杂文本排版。

> 历史重构里程碑（P0–P3、Batch 1A–4、Phase A–G、MegaGeometry 与 Waves A–F 等演进明细与对应提交）已归档于仓库 `git log`，本页仅维护当前架构状态。
