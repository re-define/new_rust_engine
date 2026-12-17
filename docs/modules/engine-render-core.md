# engine-render-core · 列式快照、渲染 ECS 与 GPU 图

[运行手册索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

[快照与 GPU 内存](../memory-layout.md#快照到-gpu-的两种布局) · [页面流送](../streaming.md)

## 输入与输出

`ExtractionCache::extract` 读取 World、资产表及 `SnapshotInput`，只发布本帧的 `RenderSnapshot`。渲染线程收到快照后通过 `RenderSystemGraph::record` 组织渲染数据，最终产出 `RhiFramePacket`。着色器可见的字段布局由 Rust、生成的布局文件与 Slang 共同约束。

## 执行顺序

1. `RenderWorld` 按变更与删除游标更新实体绑定，`BoundsPool` 维护共享的局部包围体。`RenderScene::instance_batches` 与 `instances` 仅遍历实体列。另一条路径通过 [StaticFrame](../../crates/engine-render-core/src/static_scene.rs) 引用表示树选出的页，资源未到时取全套原始来源。`entity_instance_count()` 数实体行，`instance_count()` 包含两路。
2. `FeedbackReceive` 读取已退役帧的反馈，`AssetChanges` 比较资产修订。`GeometryPool` 和 `SurfacePool` 维护共享资源，`SkinUpload`、`LightUpload` 和 `InstanceSync` 分别更新矩阵、灯和稠密实例表。`GeometryPrefetch` 汇合 GPU 反馈和本帧实例的投影信息，先发出读请求。随后 `ViewUniforms` 构造相机常量。
3. `SceneTransfer` 提交必需的表更新。`TextureStreaming` 处理虚拟贴图，`GeometryStreaming` 按安装预算接收几何页、修补父子依赖并记录上传，`StreamingStats` 汇总状态。`RayScene` 按需准备加速结构。`BindTargets` 建立帧资源和黑板。
4. [功能系统](../../crates/engine-runtime/src/render_systems.rs)消费只读 `RenderContext`，按依赖写入 `GpuSystemGraph`。`FrameOutput` 标记外部输出和回读。GPU 编译器校验资源，反向裁剪未使用工作，跟踪每个 mip 的访问，按队列生成批次，再降为 RHI 屏障、等待、渲染段和命令。
5. 快照消费完成后可以回收临时列。GPU 实际使用的物理页、表范围、加速结构和上传内存分别遵守时间线与在飞帧限制。

[配置](../../crates/engine-render-core/src/config.rs)定义选项，[帧上下文](../../crates/engine-render-core/src/context.rs)收集能力请求并提供当前帧缓冲，[信号](../../crates/engine-render-core/src/signals.rs)定义包间数据布局。`frame_buffers()` 返回调度器选定的槽。替换实现可以请求表面查询并用 `secondary_reads` 登记设备地址背后的实际缓冲。

## 身份、池和历史

- `RenderColumns` 保存实体、几何、表面、变换、包围体、蒙皮和可选历史。只读 `RenderView` 的行号在同一批次对齐。静态块共享 `Arc<RenderColumns>`，动态列逐帧更新。每帧目录完整，旧快照可在分区退役后继续读取。
- `FrameColumn<T>` 将实体索引每 256 个分组，稀疏页定位稠密值，读取时再检查完整 ID。`SkinSlices` 特化为矩阵首项和数量。角色和外观可共用调色板。两帧相减先统一相机参考原点，漏帧、代次复用、几何和姿态来源改变会切断运动历史。
- 实例槽优先保留本帧范围内仍存活的旧映射，再填空位。压紧表后根据目的槽的旧数据发送补丁。实体 ID 与 GPU 槽分离。追踪 GPU 页 IO 还要携带资产槽代次，迟到的请求不能写入已复用的槽。
- 材质以基础 ID、参数集和纹理集为键。颜色覆盖属于实例列。几何键还包含簇和体素策略。同一网格可同时走传统与簇路径。见[材质池和历史](../rendering.md)与[系统图](../system-graphs.md)。

## 渲染剔除状态

[GeometryTuning](../../crates/engine-render-core/src/config.rs) 提供分层遮挡、BVH 展开目标和软件光栅阈值。[GPU Scene](../../crates/engine-render-core/src/gpu_scene/systems.rs) 按物理槽写实例补丁和前一帧变换，另传一份按类别与空间排序的 NDAG 索引。材质表给出世界偏移和本地位移上界。[DagTraversalStats](../../crates/engine-render-core/src/streaming.rs) 在帧槽复用时读取常规统计。需要当前帧原始可见性时，打开 `RenderConfig.capture_visibility` 并请求同步图像读回，结果在 `RenderThreadMetrics.visibility`。见[队列与回归](../ndag-culling.md)。

[遍历调度](../../crates/engine-render-core/src/gpu_scene/traversal.rs) 统一选择主视图、恢复及阴影各层的名称、输入输出缓冲和间接参数。每个视图仍独立判断可见性。[布局定义](../../crates/engine-render-core/src/layout.rs) 同时服务于 CPU 分配、读回和 Slang 编译。增删计数器时运行 `cargo test -p engine-render-core gpu_scene::traversal` 验证字段范围。

### 使用 GPU 数据的调用方

- `GpuDrawInstance.flags_and_skin` 的低 16 位包含近影、远影和静态蒙皮投影策略，16 至 23 位保存关节数。投影资格来自原件。通过装配和 `cluster_asset_bda` 区分实际 CLOD 路径，簇标志再区分三角形和体素。原始实例和聚合实例共享同一套表，不依赖 World 驻留枚举。
- 业务侧读 [GpuStreamStats](../../crates/engine-render-core/src/streaming.rs)。直接分析退役帧时，用 `layout::feedback` 的字段偏移访问 `GpuFeedbackPacket.raw`。阴影任务需求、限额和压力仍可通过相应方法读取。`engine_render_core::cluster_args` 保留根模块导出，定义移至 [layout.rs](../../crates/engine-render-core/src/layout.rs)。
- 渲染器内部先请求页，再安装已完成的页。合并两步的 `tick_streaming_and_uploads` 只在几何流送测试中使用。

## 无实体静态块

- [构建](../../crates/engine-render-core/src/static_scene/build.rs)按渲染族与独立格网打包 72 B 的行。[聚合](../../crates/engine-render-core/src/static_scene/aggregate.rs)合并兼容的小网格或复用简化模板。相同的模板与相对变换序列可以共享一个几何载荷。
- [打包](../../crates/engine-render-core/src/static_scene/archive.rs)将目录和可单独读取的网格写到 `static.rpack`。可见与预热请求按网格去重，来源发生变化时从原始页重建。
- [分配](../../crates/engine-render-core/src/gpu_scene/blocks.rs)把稠密表尾段用于无实体页。原地复用、填空洞和重新定位分开处理。`draw_group` 关联小型批次表，批次号调整不改实例内容。
- [光追](../../crates/engine-render-core/src/ray_scene.rs)按页准备 BLAS。预热不写 TLAS。共享分配逐个撤销失效键，最后一个键离开后按时间线回收分配。实例同步后才解析主光、局部投影与次级表面三种需求。主方向光使用 VSM 时，可以同时保留反射与 GI 的硬件射线。默认 `--rays auto` 在支持时先用硬件确认交点，`--rays hardware` 强制硬件，`--rays mega` 允许优先查屏幕深度。禁用硬件路径可用 `--shadows vsm --local-shadows contact --rays screen`。
- [射线属性](../../crates/engine-render-core/src/ray_scene/surfaces.rs)按模板批次共享，实例自定义索引找到帧内绑定，簇和图元编号进一步定位顶点及 UV。投影体掩码和可见表面掩码互相独立。详情见[交点与材质](../lighting/surface.md#3射线怎样找回同一套材质)。

## 几何页预取

1. [注册几何资产](../../crates/engine-render-core/src/geometry_streaming.rs)时，`ViewHints` 按流式页汇总簇组的最大有限父级误差，跳过常驻根页。每帧 [InstanceSync](../../crates/engine-render-core/src/gpu_scene/systems.rs) 用焦距、最大轴缩放和包围球最近距离求每个 DAG 在相机前方的最大投影比例。新分区进入第一份快照时就可参与估算。
2. [GeometryPrefetch](../../crates/engine-render-core/src/geometry_streaming/requests.rs) 先提交已到达的 GPU 反馈，再按粗到细交错处理各资产。父级误差的投影首次越过 `1.65 / 1.2` 像素时才建议读取。常驻或正在读取的目标页不重复请求。预取使用基础误差，实际 GPU 切分还受运行时压力调节。
3. 预读数量受物理页、当帧安装预算和 32 页上限限制，队列达到一半容量即停止追加。越过阈值但未取得名额的页保存在 `deferred`，下一帧仍有需求时续办。优先级 0 低于两类 GPU 请求，预读不会替换实际可见页。`prefetched` 统计新请求。
4. 首帧不阻塞等盘。预算不足、预读未命中或尚未完成时，继续显示已驻留的父级并通过 GPU 反馈细化。预读不会自行改变屏幕误差或放宽可见性和阴影队列。

预取和反馈到达后，由[安装阶段](../../crates/engine-render-core/src/geometry_streaming/install.rs)检查依赖、GPU 时间线和上传空间。[修补阶段](../../crates/engine-render-core/src/geometry_streaming/fixups.rs)合并簇组地址与父级标志。单槽复用的换入顺序见[几何换页流程](../streaming.md#几何页如何安全换入)。

## 三类页预算如何相互影响

[PageBudgets](../../crates/engine-render-core/src/paging.rs) 默认每帧允许安装 24 个几何页，其中仅由阴影请求的页最多 6 个。纹理上传预算是 64，运行时纹理另受 8 个的限制。VSM 深度更新上限为 160。几何页和纹理各自处理反馈，VSM 另有物理页池和投影任务容量。各项的计量单位与瓶颈不同。

例如阴影投射体只显示粗级时，先看 `shadow_only`、`shadow_installs` 和在途读取，再查 VSM 脏页与队列重试。如果主视图和阴影都稳定，只有纹理模糊，检查纹理反馈冲突和 mip 偏置。调大几何预算前也要看暂存上传可用空间、依赖页是否就绪及是否被在飞帧占用。

## 大批量传统网格的可见性

[编排批次](../../crates/engine-render-core/src/gpu_scene/batches.rs)先排宽图元网格，再排直接编码网格。稳定组号由网格槽和投影档位决定，批次、基址每帧重建。相同模型可同时使用普通索引和簇变体。

- [Vis64](../../shaders/common.slang) 直接编码使用 17 位实例号与 13 位图元号，覆盖 131,072 个实例槽。每个超过 8,192 面的实例在每个阶段预留 `ceil(三角形数 / 65536)` 个宽槽，合计上限 8,192 槽。超过上限返回错误。
- 宽槽记录实例与段号。片元将基槽加上图元号的高位，解析时用段号和 16 位段内编号恢复完整图元。主视图的初次和恢复阶段都使用同一公式，大网格无需按段拆成多次索引绘制。
- `peak traditional` 统计普通网格实例峰值。`afterlight_dense_district` 以 960×540、0 个 NPC 从高处看静态城市，让建筑和植被超过旧槽位上限。`indexed_render_blocks` 读回第 65,536 和 131,072 个零基图元后的可见性和颜色。

## GPU 编译边界

命名系统决定逻辑产物和注册关系。编译 GPU 指令时还须逐项声明图像、缓冲区和加速结构的真实访问，避免遗漏着色器设备地址访问。`GpuCommand` 中的复制、填充、间接参数自动补齐相关依赖。别名生命周期影响跨队列排序。异步工作若无法满足队列约束会回退到图形队列并重新计算批次。

## 从快照追到 GPU 工作

| 问题 | 查哪个阶段 | 如何缩小范围 |
| --- | --- | --- |
| World 看得到，画面完全没有 | `ExtractSnapshot`、`InstanceSync` | 用完整实体 ID 查提取列、几何及表面键和可见标记，再查实例槽与包围体 |
| 新材质出现后旧实例也变色 | `SurfacePool`、`SceneTransfer` | 核对基础资源与实例覆盖、引用计数、旧表槽退役和上传目标 |
| 运动中出现拖尾 | `SkinUpload`、`ViewUniforms` | 比较显示姿态来源、前一视图原点、失效历史和当前蒙皮切片 |
| 系统存在但 GPU 样本为空 | `is_enabled`、输出依赖、间接计数 | 分别查渲染节点是否跳过、GPU 节点是否被裁掉、间接执行是否有实际工作 |

## GPU 图编译的四个观察点

1. [访问声明](../../crates/engine-render-core/src/rdg.rs)记录图像、mip、缓冲和读写方式。只读一个 mip 时可用 `RdgImageAccess::mip`，整图使用才声明 `all`。设备地址间接访问的数据也要显式描述。
2. [依赖计划](../../crates/engine-render-core/src/rdg/plan.rs)分析资源生产和消费。中间结果没有通往输出的路径时，先查是否漏报读取或外部副作用。
3. [队列批次](../../crates/engine-render-core/src/rdg/batches.rs)把可并行工作分组并确定跨队列交接。动态开关改变图后要同时查看 `gpu.nodes` 与 `batches`。
4. [命令生成](../../crates/engine-render-core/src/rdg/lower.rs)跟踪资源状态和别名占用，产生屏障与提交内容。临时内存省了多少、屏障是否增加、是否真的重叠，需要分开衡量。

例如新增一个读取降噪颜色的特效，先在渲染系统图声明输入和结果，在 GPU 图登记对实际图像的读取和写入，再让下游消费新结果。关闭特效时也要提供可读的输出。用[两套系统图](../operations.md#核对系统图)检查前后差异。

## GPU 资源的创建和复用

渲染图编译成功后，[MemoryMonitor](../../crates/engine-render-core/src/gpu_scene/memory.rs)在 CPU 上采样。`GpuSceneCache::memory_stats()` 可读出最近一次结果。`RenderConfig.gpu_memory_budget_bytes` 仅用于观测超线，页安装量、缓存寿命和阴影任务上限仍由 `PageBudgets` 管理。`GpuStreamStats.feedback_frame_id` 记录回读数据来自哪个帧槽提交。见[分类、压力和帧号](../gpu-memory.md)。

[GPU 场景缓存](../../crates/engine-render-core/src/gpu_scene.rs)负责组合资源，按生命周期读下面三个入口。

| 资源 | 修改入口 | 需要保持的条件 |
| --- | --- | --- |
| 着色器与管线 | [RenderPipelines](../../crates/engine-render-core/src/gpu_scene/pipelines.rs) | 按设备能力选择计算、顶点或网格着色器，管线交给 [PipelinePool](../../crates/engine-rhi-vulkan/src/pipelines.rs) 持有。录制时使用的句柄必须活到最后一次 GPU 使用完成 |
| 跟随分辨率的图像、Hi-Z 和绑定槽 | [FrameRenderTargets](../../crates/engine-render-core/src/gpu_scene/targets.rs) | 调整尺寸时同时重建图像、别名范围和描述符。Bloom 每个有效 mip 单独注册视图 |
| 每个在途帧独占的缓冲 | [DynamicFrameBuffers](../../crates/engine-render-core/src/gpu_scene/frame_buffers.rs) | 当前槽位的 GPU 工作结束后才可复用。新建回读缓冲要有确定的初值，避免把未写入的计数当成反馈 |

13 张临时图像分在 4 个堆上。每个堆从偏移 0 开始复用。C 堆里的阴影遮罩、原始 GTAO 和过滤后 GTAO 可以同时存活，后两张图通过 `after` 按各自的对齐要求顺序放置。等这些读写结束后，`ResolvedLighting` 再从 0 开始复用。`TargetHeaps::bind` 从同一组绑定信息生成 `RdgAliasRegion`，区间右端不包含在内。新增目标时检查 `rdg_async_compute_fork_join_and_transient_aliasing`，并在系统图中核对资源最后一次使用、队列汇合和别名屏障。

## 外部图像重建的资源版本

[Reconstruction](../../crates/engine-render-core/src/reconstruction.rs) 保存输入与输出尺寸、活动提供者和共享的失败标记。视图初始化校验尺寸，创建外部命令前检查图像、单层视图、输入输出大小及引导图组合。成功计数表示主命令缓冲区已录制求值，队列完成仍需时间线。

`FrameRenderTargets` 按输入尺寸分配可见性、材质和着色资源，按输出尺寸分配显示历史、Bloom、LDR 和回读。`GuideImages` 在需要时单独创建，方便从 RDG 查询实际图像视图。`ExternalWrite` 在 GENERAL 布局下允许计算存储写和传输清除。系统层的 `ImageReconstruction` 生产 `ResolvedHdr`，GPU 图显示当前执行的具体实现。见[可选图像重建](../lighting/reconstruction.md)。

[shader_catalog.rs](../../crates/engine-render-core/shader_catalog.rs) 是编译入口和内建计算管线字段的共同清单。光线查询管线按设备能力创建，图形管线仍单独选择光栅能力。新增入口时请同时核对着色器绑定和推送常量布局。

[光照内存布局](../module-boundaries.md#谁决定信号的内存布局)为 18 种记录导出字节步长，生产着色器用编译期大小检查防止分配和访问失配。[时空蓝噪声](../lighting/sampling.md#2随机数从哪里来)与着色器并行构建，初始上传后由光照和降噪共用。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-telemetry](engine-telemetry.md)、[engine-world](engine-world.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-runtime](engine-runtime.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-ngx](render-ngx.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |

[snapshot.rs](../../crates/engine-render-core/src/snapshot.rs) · [snapshot/columns.rs](../../crates/engine-render-core/src/snapshot/columns.rs) · [snapshot/frame_column.rs](../../crates/engine-render-core/src/snapshot/frame_column.rs) · [snapshot/extract.rs](../../crates/engine-render-core/src/snapshot/extract.rs) · [snapshot/extract/bindings.rs](../../crates/engine-render-core/src/snapshot/extract/bindings.rs) · [snapshot/extract/geometry.rs](../../crates/engine-render-core/src/snapshot/extract/geometry.rs) · [systems.rs](../../crates/engine-render-core/src/systems.rs) · [config.rs](../../crates/engine-render-core/src/config.rs) · [signals.rs](../../crates/engine-render-core/src/signals.rs) · [context.rs](../../crates/engine-render-core/src/context.rs) · [blackboard.rs](../../crates/engine-render-core/src/blackboard.rs) · [gpu_scene/systems.rs](../../crates/engine-render-core/src/gpu_scene/systems.rs) · [gpu_scene/instances.rs](../../crates/engine-render-core/src/gpu_scene/instances.rs) · [gpu_scene/surfaces.rs](../../crates/engine-render-core/src/gpu_scene/surfaces.rs) · [rdg.rs](../../crates/engine-render-core/src/rdg.rs) · [rdg/plan.rs](../../crates/engine-render-core/src/rdg/plan.rs) · [rdg/batches.rs](../../crates/engine-render-core/src/rdg/batches.rs) · [rdg/lower.rs](../../crates/engine-render-core/src/rdg/lower.rs) · [rdg/capture.rs](../../crates/engine-render-core/src/rdg/capture.rs) · [paging.rs](../../crates/engine-render-core/src/paging.rs) · [geometry_streaming.rs](../../crates/engine-render-core/src/geometry_streaming.rs) · [virtual_texture.rs](../../crates/engine-render-core/src/virtual_texture.rs) · [ray_scene.rs](../../crates/engine-render-core/src/ray_scene.rs) · [cluster_templates.rs](../../crates/engine-render-core/src/cluster_templates.rs) · [layout.rs](../../crates/engine-render-core/src/layout.rs)

## 排查和验证

增加一个可渲染 ECS 字段时，要同时定义投影规则、影响的块、运动历史连续性和移除语义。新增 GPU 写入也要在 RDG 声明，否则编译器可能剔除该 Pass 或错排屏障。

检查 `ecs_projection_replaces_cached_geometry`、`skin_motion_reprojects` 和 RDG 的跨队列及别名测试。结合[渲染排查](../rendering.md)区分资源缺页、遮挡恢复和时间历史问题。

```powershell
cargo test --locked -p engine-render-core
```
