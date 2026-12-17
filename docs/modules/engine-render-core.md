# engine-render-core · 从只读快照、资源池到 GPU 执行图

[模块索引](../modules.md) · [包清单](../../crates/engine-render-core/Cargo.toml) · [一帧的生命周期](../architecture.md) · [模块边界](../module-boundaries.md) · [渲染总览](../rendering.md) · [流送专题](../streaming.md)

走近一栋楼，临街的玻璃门可以打开，墙上的每块装饰板却没有独立行为。两者最终都需要顶点、材质、变换、可见性和运动历史。渲染核心为门保留实体身份，为成片装饰保留静态页身份，让两者都能进入 GPU Scene。沿着门的移动和墙面的换级，可以看清这里为何有多套表。

```mermaid
flowchart LR
  W["World 组件变化"] --> B["渲染绑定与包围体"]
  B --> S["只读快照"]
  H["原始静态页与聚合页"] --> S
  S --> I["实例槽与变更补丁"]
  A["资产修订"] --> P["几何池与表面池"]
  P --> I
  I --> V["光栅与射线视图"]
  F["已完成帧的反馈"] --> U["几何页与纹理页更新"]
  I --> U
  V --> G["功能系统声明 GPU 工作"]
  U --> G
  G --> Q["GPU 图编译与 RHI 执行包"]
```

## 启动时怎样建立管线

场景运行前，[管线创建](../../crates/engine-render-core/src/gpu_scene/pipelines.rs)先按设备能力筛掉不可用的硬件光追程序。传给驱动的是已经编译好的 SPIR-V，驱动仍要创建适用于这块设备的管线。字节数相近的两个程序，创建时间可能相差很大。把所有任务事先轮流发给固定线程，可能让一个慢任务拖住一整列小任务。

引擎先按字节数从大到小排序，给每个工作线程准备一个起始任务。之后谁先完成，就用共享计数器领取下一个序号。原子 `fetch_add` 保证每次取到不同的索引。计数器只分配任务，不传递资源数据，所以可使用 `Relaxed`。资源句柄只写入各自的 [PipelinePool](../../crates/engine-rhi-vulkan/src/pipelines.rs)，失败时由池回收。所有作业汇合以后，按声明时的索引填回句柄。换了创建顺序，渲染系统仍能取到原来的管线，帧内依赖和队列录制不变。

用 `--trace` 查看 `Startup/RenderPipelines` 以及各线程的 `ComputePipeline` 区间。看最后一个工作线程何时收尾，同时核对每个启用的程序只出现一次。不同线程同时运行，不能把编译区间相加当成启动耗时。

## 一扇门怎样穿过线程边界

[ExtractionCache::extract](../../crates/engine-render-core/src/snapshot/extract.rs#L148) 由游戏线程调用。它读取 World 和资产表，把本帧能参与渲染的内容组织成 [RenderSnapshot](../../crates/engine-render-core/src/snapshot.rs#L427)。渲染线程消费这份快照时，游戏线程可以开始下一轮修改。

1. [持久绑定](../../crates/engine-render-core/src/snapshot/extract/bindings.rs#L112) 追踪组件变化、移除和资源依赖。完整实体标识包含代际，同一索引重新分配给另一扇门时，不能继承旧门的网格。网格或装配变化还会改动 [共享包围体](../../crates/engine-render-core/src/snapshot/extract/geometry.rs#L122) 以及引用它的静态批次。
2. [RenderColumns](../../crates/engine-render-core/src/snapshot/columns.rs#L59) 将几何、表面、变换、包围体、蒙皮和运动信息分列。同一批内按行对齐，消费者只取用所需列。稳定的场景数据块可共享已冻结的列，有显示覆盖、蒙皮或需要重新计算的距离范围时，再按当前帧处理。
3. [FrameColumn](../../crates/engine-render-core/src/snapshot/frame_column.rs#L7) 用实体索引定位稀疏页，再核对完整标识取出紧凑值。显示变换和骨骼切片适合这种访问。门的显示姿态可以位于两个物理步之间，渲染提取读取覆盖值，物理仍从真实步末位置继续。
4. [运动历史](../../crates/engine-render-core/src/snapshot/extract.rs#L279) 为动态物体寻找上一份显示变换，为角色匹配当前和前一份骨骼切片。历史断开、实体重新出现或切片不兼容时标记失效。相机原点平移还需要与 [上一视图矩阵](engine-runtime.md) 的校正配套。

**实体、快照行、GPU 槽分别回答不同的问题。** 实体表示是哪扇门，快照行表示这一次从哪几列读取它，GPU 槽表示着色器到哪里取实例。[实例分配](../../crates/engine-render-core/src/gpu_scene/instances.rs#L33) 先占住仍在本帧稠密范围里的旧槽，再给其余实例填空。即使场景少了一扇门，另一扇也可能因压紧而换槽。决定发不发上传补丁时要对照目标槽原有内容。

## 一面墙怎样绕开逐实体提取

[静态场景构建](../../crates/engine-render-core/src/static_scene.rs#L208) 从选择加入的区块提取适合共享的放置数据，剩余交互内容仍走 World。[聚合构建](../../crates/engine-render-core/src/static_scene/aggregate.rs) 利用兼容网格和相对布局形成聚合表示，保留它覆盖的原始页。[归档](../../crates/engine-render-core/src/static_scene/archive.rs) 分开保存可索引的目录和按需读取的网格。

- 世界分区给出当前要显示和要预热的集合。[归档请求](../../crates/engine-render-core/src/static_scene/archive/streaming.rs#L72) 将相同网格的需求去重，让可见请求优先。
- [StaticFrame](../../crates/engine-render-core/src/static_scene.rs#L161) 检查目标是否可用。聚合网格尚未完成时，沿来源列表保留对应原始页。预热不会让未准备好的代理取代原件。
- [块分配器](../../crates/engine-render-core/src/gpu_scene/blocks.rs) 利用实例表尾部按块复用、填洞或搬移。[视觉过渡](../../crates/engine-render-core/src/static_scene/handoff.rs) 在预算允许时让两侧短暂使用互补覆盖。需要的实例或可见性槽放不下时，优先保证完整的一侧，避免只换掉半面墙。
- 射线查询只选一边。[来源展开](../../crates/engine-render-core/src/static_scene.rs#L149) 能把聚合页还原成来源布局，预热与光栅过渡的额外副本不会一起进入顶层加速结构。否则一面墙在阴影或反射里可能变成两层。

## 先让实例指向正确的资源

[RenderSystemGraph](../../crates/engine-render-core/src/systems.rs#L65) 组织准备工作和功能模块。下面按依赖读，同一层的工作未必逐项相互等待。

1. [FeedbackReceive](../../crates/engine-render-core/src/gpu_scene/systems.rs#L26) 读取已退役帧槽的 GPU 反馈。[AssetChanges](../../crates/engine-render-core/src/gpu_scene/pools.rs#L16) 根据资产修订找到需要重建的资源。反馈帧与当前游戏帧可以不同，退役的网格不能让迟到的请求装入新网格。
2. `GeometryPool` 管理网格、装配与层级几何资源。[SurfacePool](../../crates/engine-render-core/src/gpu_scene/surfaces.rs#L138) 以材质及参数、贴图覆盖组合复用表槽。重新绑定时先取得新引用，再释放旧引用，避免两套材质共用的纹理短暂丢失。每个实例的颜色变化可以单独存放。
3. `SkinUpload`、`LightUpload` 准备骨骼和光源。[InstanceSync](../../crates/engine-render-core/src/gpu_scene/systems.rs#L142) 将快照中的身份映射到本帧可用的几何、表面和变换。是否需要主光投影、局部遮挡和次级表面射线，等实例和材质就位后再按启用的功能决定。
4. [RayScene](../../crates/engine-render-core/src/ray_scene.rs#L159) 根据实际需求准备加速结构，[交点属性表](../../crates/engine-render-core/src/ray_scene/surfaces.rs) 让命中记录能找回表面与 UV。主方向光可以用虚拟阴影贴图，同时让 GI 与反射使用硬件射线。具体选择见 [阴影](../lighting/shadows.md) 和 [表面与材质](../lighting/surface.md)。

## 几何页预取

靠近墙上的雕花时，World 可能早已装入墙面。此时需要的是更细的几何页。等 GPU 发现不够细再发回请求，来回会有延迟，因而这里先做低优先级预测。

- **预测需求。** 注册层级网格时，[ViewHints](../../crates/engine-render-core/src/geometry_streaming.rs#L58) 按页保存父级误差，并沿依赖链把需求传给祖先。实例同步时按投影尺度汇总同一资产最需要细节的视图提示。父级误差在屏幕上足够大时，子页成为预取候选。
- **先处理已有证据。** [请求队列](../../crates/engine-render-core/src/geometry_streaming/requests.rs#L211) 先读已到达的 GPU 反馈。主视图和阴影都能请求几何，纯阴影请求另受预算约束。相同父页合并优先级。剩余容量才用于[按预计屏幕误差预读](../../crates/engine-render-core/src/geometry_streaming/requests.rs#L155)。不同资产的页号没有共同尺度。将每页向父页传播后的误差乘以这个资产当前最大的投影倍率，先读误差最大的页。相同时按页序、资产序决定，保证依赖先行。未排进预算的候选在静止时继续尝试，镜头退开后过时的提示会冷却。
- **区分磁盘量和驻留量。** [读取任务](../../crates/engine-render-core/src/geometry_streaming/io.rs)只请求这一页的文件范围。按存储字节验证 CRC，随后展开 NDAG v12 的索引与页体。解码后仍使用原有的 GPU 页布局。压缩节省磁盘带宽，不能据此把同一块 GPU 内存分配给更多页。
- **等到能完整安装。** [安装](../../crates/engine-render-core/src/geometry_streaming/install.rs#L89) 检查父页、暂存空间、可复用物理槽和 GPU 时间线。读完磁盘仅代表数据到了 CPU。若换出旧页及修补映射的成本超出本次预算，保留原映射。
- **发布可遍历的层级。** [地址与层级标记修补](../../crates/engine-render-core/src/geometry_streaming/fixups.rs#L161) 把簇组地址与父级状态一起更新。子页还没接好时，遍历可以停在已有父级。预取改善准备时间，当前帧究竟画哪一层仍由 [几何系统](render-geometry.md) 判断。

## 普通贴图、虚拟贴图与阴影页

把砖纹换成更清晰的图，不需要重建装饰板实例。[注册](../../crates/engine-render-core/src/virtual_texture.rs#L679)用资源身份和用途选择路径。小图与调色板准备独立图像，复制前先绑定占位符。虚拟贴图分配连续页表片段和格式匹配的物理池。缓存可用时只读目录和根块，首次烘焙仍需生成完整派生内容。

1. **提交可验证的需求。** [采样着色器](../../shaders/virtual_texture.slang#L64)稀疏反馈虚拟贴图槽、mip 和二维块坐标，零键表示空槽。录制帧槽时另外保存注册序号。接收时，如果当前贴图比产生反馈时更新，丢弃旧需求。例如，墙砖被广告牌复用同一槽号，旧墙砖的精细页不会因此进入广告牌。
2. **合并读取。** [读取队列](../../crates/engine-render-core/src/virtual_texture/reads.rs#L230)对同一代次、文件内相邻且确实有需求的块合并范围。屏幕反馈高于预取，等待时长可以提升优先级。请求数、存储字节、解码字节和每帧上传数各有限额。工作线程只读取、验 CRC、解压缩。相邻坏块不会连带丢弃同一批里的好块。
3. **再检查，后安装。** [取完成结果](../../crates/engine-render-core/src/virtual_texture/reads.rs#L126)再核对代次、票据和需求时效。短暂读盘失败最多重试两次，坏块在这次注册期间保持回退。已完成的字节可跨帧等待上传。[申请物理槽](../../crates/engine-render-core/src/virtual_texture/upload.rs#L139)要同时满足暂存余量、淘汰安全时间和本帧预算。根块优先，运行时生产者另有预算，内容失效时可以原位刷新。
4. **一次提交可见结果。** [页表](../../crates/engine-render-core/src/virtual_texture.rs#L904)从粗到细重建。缺页继承最近的可用祖先。切到细页时只记录旧层级，每帧沿当前页表解析并混合，避免借用已经换主的图集坐标。[上传](../../crates/engine-render-core/src/virtual_texture/upload.rs#L293)同时提交图像、页表和描述符修改。卸载时撤销该代读取，释放映射并让旧的直接纹理等待 GPU 完成再销毁。

物理池根据近期活跃页和锁定的根页估算压力，三种格式共用最大细节偏置。满池里有很多冷页时仍可以恢复细节。运行时贴图的生产回调、文件块读取和阴影深度重画各自保留独立的生产流程。

[PageBudgets](../../crates/engine-render-core/src/paging.rs) 为不同系统提供预算入口。几何缺页会限制可遍历的细节，纹理缺页会读较粗的图块，[阴影页](render-shadow.md) 还要重新投影光源视角的深度。墙面轮廓细但字迹模糊时查纹理反馈。只有影子轮廓粗时，先分清是投影几何没到，还是光源深度页没更新。

## 大批量传统网格的可见性

普通索引网格也能写可见性缓冲。一个像素最终要能找回实例和三角形。[可见性编码](../../crates/engine-render-core/src/gpu_scene/batches.rs#L10) 将能直接编码的网格和图元较多的网格分开。后者用宽槽记录实例和图元段号，像素携带段内编号，解码时再拼回完整图元。这样大型网格仍可整件发起索引绘制。实例引用稳定的小型绘制表，前一个批次扩容时无需重写后面所有实例。

与之并行的 CLOD 路径按簇遍历。[遍历调度](../../crates/engine-render-core/src/gpu_scene/traversal.rs) 共用缓冲选择和参数组织，主视图、恢复阶段与阴影视图各自判断可见性。排查缺块时先查资产是否有层级信息，再查实际进了普通绘制表还是簇队列。

## 同一个效果为什么要看两张图

假设新增一层玻璃高光。[渲染系统录制](../../crates/engine-render-core/src/systems.rs#L284) 先决定它需要哪些逻辑输入，何时能读取材质和光照，关闭后由谁提供后续结果。[帧内共享资源](../../crates/engine-render-core/src/blackboard.rs) 与 [信号接口](../../crates/engine-render-core/src/signals.rs) 让生产者和消费者通过资源交接。效果启用后，可能只记录一个 GPU 节点，也可能产生多次追踪、过滤和合成。

[GpuSystemGraph](../../crates/engine-render-core/src/rdg.rs#L437) 决定这些实际命令的关系。

1. **声明访问。** 说明读写哪些图像、哪些 mip、哪些缓冲及加速结构。复制、填充和间接参数能从 [命令种类](../../crates/engine-render-core/src/rdg.rs#L697) 补上一部分依赖。着色器沿设备地址访问的表仍要显式声明。
2. **确定必要工作。** [帧输出](../../crates/engine-render-core/src/systems/output.rs) 标记对外可见的结果。[反向追踪](../../crates/engine-render-core/src/rdg/plan.rs#L129) 从这些结果和强制保留的工作寻找生产者。分块写入不一定覆盖整张图，因此同一子资源更早的写入仍可能有用。未被读到的其他 mip 可以单独剔除。
3. **排队和交接。** [批次计划](../../crates/engine-render-core/src/rdg/batches.rs#L103) 目前只将标为异步计算、且不读 TLAS 的计算派发列为异步候选。前置生产者和首个消费方之间还要有能重叠的图形工作。窗口不成立时回到图形队列并重新计算依赖。要知道实际跑在哪个队列，查看编译后的批次。
4. **生成屏障与命令。** [命令生成](../../crates/engine-render-core/src/rdg/lower.rs#L38) 跟踪资源状态、跨队列等待与别名范围。[临时图像布局](../../crates/engine-render-core/src/gpu_scene/targets.rs#L412) 中不同图像可以共用一段物理内存。即使图像名字不同，后一张图也得等前一张图的最后一次使用结束。最后交给 [RHI](engine-rhi-vulkan.md) 提交。

## 哪些状态可以带到下一帧

[历史有效性](../../crates/engine-render-core/src/history.rs#L94) 分别判断主光阴影、直接光、间接光、反射和显示历史。切换局部光的可见性方式会影响直接光，改变间接光缓存配置会影响相应缓存的使用者。最终显示历史还要满足前面各路信号和重建配置的条件。单个物体的运动有效性仍由该物体的历史决定。

外部重建启用时，几何和着色跟随输入尺寸，显示历史、输出与回读跟随输出尺寸。[录制开始](../../crates/engine-render-core/src/systems.rs#L291) 固定本帧使用的重建选择，避免 RHI 在录制中途报告失败后，不同系统对同一帧使用两套资源约定。快照临时列可在消费后回收，GPU 正在读取的表、图像与物理页必须继续等相应时间线完成。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-core](engine-core.md)、[engine-jobs](engine-jobs.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)、[engine-telemetry](engine-telemetry.md)、[engine-world](engine-world.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md)、[engine-runtime](engine-runtime.md)、[render-denoise](render-denoise.md)、[render-effects](render-effects.md)、[render-geometry](render-geometry.md)、[render-lighting](render-lighting.md)、[render-material](render-material.md)、[render-ngx](render-ngx.md)、[render-post](render-post.md)、[render-shadow](render-shadow.md) |

## 验证

可以从四个边界入手。[实体代际与替换](../../crates/engine-render-core/src/snapshot/tests.rs#L281)、[原点变化时的蒙皮重投影](../../crates/engine-render-core/src/snapshot/tests.rs#L196)、[未安装子页时保护父页](../../crates/engine-render-core/src/geometry_streaming/tests.rs#L208)、[异步队列回退仍保留依赖](../../crates/engine-render-core/src/rdg/tests.rs#L403)。

```powershell
cargo test --locked -p engine-render-core
```

若系统图有玻璃高光，画面却没有，沿 [读执行图](../lighting/passes.md) 先查逻辑开关，再查 GPU 节点有没有通往外部输出的路径，最后核对实际批次和间接计数。执行了一个空派发和节点被编译器裁掉，需要在不同位置修正。
