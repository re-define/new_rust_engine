# 模块职责与审查记录

[回到首页](../README.md) · [运行场景](scenes.md) · [分析帧](rendering.md)

Studio 负责选择场景和运行方式。场景包向运行时注册构建函数。运行时调度世界、物理、动画、提取与渲染。渲染模块向 RDG 描述资源读写，RHI 负责 Vulkan 对象和队列提交。下表按依赖关系给出各包的审查入口和应保留的约束。部分模块只需验证边界和测试覆盖。

## 数据和模拟

| 包 | 审查结果与维护边界 |
| --- | --- |
| [engine-core](../crates/engine-core/src/lib.rs) | 管理带代次的实体 ID、类型化资源句柄、标签与 64 KiB 内存块。实体迁移后通过句柄重新定位，避免长期持有块内行号。 |
| [engine-jobs](../crates/engine-jobs/src/pool.rs) | 独立 Rayon 线程池承担有作用域的并行工作。渲染工作线程的索引对应命令池，分块录制按输入顺序收集，失败会返回错误。 |
| [engine-assets](../crates/engine-assets/src/lib.rs) | 管理资源注册、glTF、压缩纹理、DAG 烘焙和页读取。单个 I/O 线程持有文件缓存，页标识全程使用 u32，校验使用 crc32fast。 |
| [engine-procgen](../crates/engine-procgen/src/lib.rs) | 提供地质、植被、群落采样与烘焙函数。输入配方、采样函数和种子，具体场景决定摆放。 |
| [engine-world](../crates/engine-world/src/world.rs) | 维护实体、块、场景图、分区索引和 [ECS 组件与命令](../crates/engine-world/src/ecs.rs)。区分运行时对象与场景分层数据。同步与预算流送共用来源选择和驻留规则。 |
| [engine-physics](../crates/engine-physics/src/thread.rs) | 独立线程推进后端，回收输出缓冲。每个提交都对应一次取回，重复提交会返回错误，关闭通过释放发送端完成。 |
| [engine-mover](../crates/engine-mover/src/mover.rs) | 维护角色移动模式、分层移动、轨迹和显示姿态。地面与碰撞查询由物理接口提供。 |
| [engine-uaf](../crates/engine-uaf/src/traits.rs) | 负责[动画状态](../crates/engine-uaf/src/graph.rs)、[图编译与姿态任务](../crates/engine-uaf/src/program.rs)、动作检索、镜像和运动扭曲。详见 [UAF 运行时](uaf.md)。批次并行写入互不重叠的可变切片，镜像骨骼使用名字索引查找。 |
| [engine-runtime](../crates/engine-runtime/src/runtime.rs) | 拥有引擎生命周期、场景加载、相机、帧调度和遥测。[模拟绑定](../crates/engine-runtime/src/simulation.rs) 按实体最终激活状态提交刚体变更。渲染线程复用单个有界回传通道，交互、离屏读回和 flush 共用结果处理。 |
| [engine-ui](../crates/engine-ui/src/studio.rs) | 管理 gpui 面板、Win32 视口事件和性能显示。输入经桥接通道传给相机控制器，界面读取遥测。 |

## GPU 工作

| 包 | 审查结果与维护边界 |
| --- | --- |
| [engine-rhi-vulkan](../crates/engine-rhi-vulkan/src/rhi_thread.rs) | 每个队列与帧槽独立维护主命令池。批次和事件按需增长，复用前等待对应时间线。入队前检查依赖与拆分事件，末尾计算批次由图形提交收尾。 |
| [engine-render-core](../crates/engine-render-core/src/lib.rs) | 管理快照、GPU 场景缓存、页策略、RDG 和渲染接口。[布局定义](../crates/engine-render-core/src/layout.rs) 同时驱动 Rust 分配和构建时生成的 Slang 常量。 |
| [render-geometry](../crates/render-geometry/src/lib.rs) | 主通道和恢复通道按阶段绑定传统绘制、簇和体素列表。硬件及软件光栅由同一阶段确定间接参数。 |
| [render-material](../crates/render-material/src/lib.rs) | 依据可见性缓冲统计、分配和填充材质分桶，再进行间接着色。改动材质分桶时要检查 GPU 计数和缓冲容量。 |
| [render-shadow](../crates/render-shadow/src/lib.rs) | 在簇光追可用时写入方向光可见性掩码，VSM 模式下管理虚拟阴影深度页、远景阴影、提交预算与重试。和几何模块共享深度批次录制，任一批次出错都会中止该 Pass。 |
| [render-lighting](../crates/render-lighting/src/lib.rs) | 直接光采样和分层 GI 由独立算法调度。天空查找表和 GTAO 调度读取 RDG 图像尺寸。灯光网格与体积雾使用同一套光源索引约定。 |
| [render-denoise](../crates/render-denoise/src/lib.rs) | 根据降噪模式处理光照，发布后续模块读取的结果。修改旁路时仍需保证下游输入有效。 |
| [render-effects](../crates/render-effects/src/lib.rs) | 注入、积分和合成体积雾，生成世界空间点集并合成 GPU 粒子。切片位置、图集大小和采样边界由格子尺寸推导。 |
| [render-post](../crates/render-post/src/lib.rs) | 处理 TAA、曝光、Bloom 和色调映射。Bloom 根据真实 mip 数构建降采样与升采样链，最多 6 层。 |

## 内容和程序入口

| 包 | 审查结果与维护边界 |
| --- | --- |
| [scene-shared](../scenes/shared/src/lib.rs) | 放置多场景共用的角色、日夜变化和场景光照状态。 |
| [scene-kovir](../scenes/kovir/src/lib.rs) | 峡湾地形、植被、港口资产和场景专有的布置逻辑。 |
| [scene-skybridge](../scenes/skybridge/src/lib.rs) | 连廊建筑、行人布置和专有几何资源。 |
| [scene-mover-lab](../scenes/mover-lab/src/lib.rs) | 单人和 36 人跑道共用的障碍、角色外壳、移动意图和场景测试。 |
| [scene-citadel](../scenes/citadel/src/lib.rs) | 城堡、庭院和植物资源组合，使用本场景的构建入口。 |
| [citadel-studio](../apps/citadel-studio/src/main.rs) | 组合场景注册表，按模式分发到烘焙、基准、捕获或交互模块。参数错误在创建 GPU 设备前返回。 |

## 旧调用方迁移

- `TripleBuffer::new` 改为 `TripleBuffer::split`，返回生产者与消费者。原任务池的 `spawn_high` 和 `spawn_background` 已移除。循环、分块写入和有序结果分别使用 `parallel_for`、`count_chunks_mut`、`try_map_chunks`。长期后台服务需要单独管理生命周期。
- 动画入口使用 `evaluate_pose_jobs`。旧的 `evaluate_uaf_batch_bound` 已删除。调用方准备姿态任务和输出切片，运行时决定本帧哪些角色需要更新。
- `PageTarget` 现在是 `{ unit_id: u32, page_in_unit: u32 }`。世界块由 `ChunkSource` 和分区加载器处理。磁盘几何页的 CRC32 格式保持不变。
- 从 `rdg.image_info(id).mip_levels` 获取 Bloom 层数，已移除帧目标和黑板中重复的 `bloom_mip_count` 字段。
- `evaluate_pcg_chunk` 通过 `PcgChunk { origin, size, seed }` 接收分区参数。`warp_root_motion` 使用 `(DVec3, Quat)` 传递当前位置和朝向。
- 自定义 RHI 调用方可用 `wait_frame` 等待 `submit_async` 返回的时间线值。无效的提交依赖或事件会直接报错，发生设备提交故障后需重建运行时。
