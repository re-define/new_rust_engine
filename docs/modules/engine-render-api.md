# `engine-render-api` — 渲染快照、反馈与重构接口

- **Crate 路径**　[`crates/engine-render-api`](../../crates/engine-render-api/Cargo.toml)
- **实现入口**　[snapshot.rs](../../crates/engine-render-api/src/snapshot.rs) · [extractor.rs](../../crates/engine-render-api/src/extractor.rs) · [products.rs](../../crates/engine-render-api/src/products.rs) · [reconstruction.rs](../../crates/engine-render-api/src/reconstruction.rs)

## 职责与边界

模拟端和渲染端共享不可变帧数据、诊断请求与重构协议。这里不读取实时世界，也不调用 Vulkan。新增字段须能跨线程独立解释。

## 数据流与生命周期

提取器生成快照和扩展，渲染线程消费并返回带帧身份的反馈。异步结果到达后，拥有者核对帧号和视口再更新缓存或回收缓冲。静态页保持共享只读。

### 协作模块与运行条件

`engine-render-api` 定义后端无关的渲染数据模型、配置选项、逻辑产物令牌与跨子系统契约，供场景包、纯 CPU 仿真层与渲染特性共用：

1. **GPU 共享 C-ABI 与相机投影（`src/abi.rs`）**　承载跨 CPU/GPU 共享结构体（`GpuCamera`、`GpuDrawInstance`、`GpuInstancePatch`、`GpuMaterial`、`GpuMeshTableEntry`、`GpuPrevModel`、`GpuLight`、`GpuAssemblyPart`、`GpuVisFrameDesc`、`GpuVsmFrame`、`GpuFeedbackPacket` 等）以及 `CameraSnapshot`（Reverse-Z 无限远投影与视锥提取）；完整字节大小与字段布局见 [数据结构与 ABI](../data-structures-and-abi.md)。
2. **视图选项与物理相机/大气参数（`src/config.rs`、`src/exposure.rs`、`src/atmosphere.rs`）**　定义 `RenderConfig`、`RenderOptions`、`GeometryTuning`、各类渲染模式枚举（`ShadowMode` / `SecondaryRays` / `DirectMode` / `IndirectMode` / `CloudMode` / `ParticleMode` / `PcgMode` 等）、ISO 12232 EV100 物理曝光模型 `CameraExposure`，以及 `GpuAtmosphereParams` / `AtmosphereFrame` / `GpuStylizedParams`（`GpuStylizedParams::penumbra_enabled()` 统一判断明暗交界线强度 $> 0.001$）。
3. **逻辑产物、黑板槽位与开放需求协商（`src/products.rs`、`src/products/buf.rs`、`src/products/demands.rs`）**　提供 80+ 强类型 `prod::*` 产物令牌、元素类型绑定的 `BufferKey<T>`（`buf::*`）、强类型黑板契约 `BlackboardSlot`（内置 `GtaoSlot`、`BloomSlot`、`TaaHistorySlot`、`ReflectionScratchSlot` 等）与栈内联 16 槽的开放式 `DemandSet` / `RenderDemand`（`demand::*`）。
4. **不可变列式快照与扩展包（`src/snapshot.rs`、`src/extractor.rs`）**　提供 `RenderSnapshot`、`RenderScene`、`RenderColumns`（含 64 B `RenderTransform` = `DVec3 + Mat3`）、`SnapshotBuffers`、`GpuLightHistory`、`FrameColumn<T>` / `SkinSlices` 与 `RenderPageStats`；配套 `SnapshotExtensions`（`TypeId -> Arc<dyn Any + Send + Sync>`）及 `DynamicPointLight` / `DynamicLightPacket`，承载 `WorldExtractor` 产出的每帧只读子系统包（VFX、动态光、RVT、HUD 与插件扩展）。
5. **CPU 分页策略与虚拟纹理契约（`src/paging.rs`、`src/vt.rs`、`src/rvt/`）**　提供 `PageBudgets`、`PageLru`、`QualityScale`、`TableRanges`、`FEEDBACK_*`，SVT 64 B 描述符与 8 步时间淡入页表编码，以及 Runtime Virtual Texture CPU 状态机（`RvtWorld`、`RuntimeVirtualTexture` 与 `GpuRvtStamp` / `GpuRvtVolume` / `GpuRvtVolumeTable`）。
6. **后端无关重建接口（`src/reconstruction.rs`）**　定义 `ReconstructionProvider`、`Reconstruction`、`ReconstructionFrame`、`RayGuides` 与 Halton `jitter`，供外部超分/光追重建插件（如 `render-ngx`）经 `NativeDeviceHandle` 接入。`ReconstructionRequest::validate_input_size` 同时供后端创建特性前和公共初始化时使用。每个输入维度至少 16 像素且不超过对应输出维度，原生质量要求尺寸一致。

`buf::GI_SCRATCH` 在同帧依次承载自适应候选、可选的硬件射线排序数据和滤波图集。三阶段声明同一缓冲的读写，尺寸和切换顺序由 [render-lighting](render-lighting.md) 维护。

### 帧快照、页反馈与 RVT 契约

- **批次与列式索引**　`RenderScene::batch_refs` 保持提交顺序，`instance_batches` 与 `instances` 共用同一范围解析逻辑（共享页覆盖整页，瞬态批次仅访问声明行区间，`static_frame` 单独计数）。`FrameColumn<T>` 通过 `FAST_GEO_GEN_BIT` 区分 ECS 与 FastGeo 视觉页目录（物理句柄不得写入渲染列）（每页 256 行），查询核对完整代次，交换删除只更新被移动元素行号，清空时保留分页空间。
- **扩展快照共享**　`SnapshotExtensions` 每种具体类型保存一个 `Arc`，克隆快照复制目录并共享载荷，下一帧替换或移除不影响渲染线程持有的上一帧。`insert_arc` 直接接收共享载荷。自定义提取器通过同一接口放入 [`HudFrame`](engine-hud.md)，运行时追加诊断图元时保留原共享列表，[render-post](render-post.md) 从同一类型槽消费。
- **页反馈解码**　[paging.rs](../../crates/engine-render-api/src/paging.rs) 的 `read_feedback` 对字节切片按 8 字节记录作未对齐读取。首对保留给失败计数，后续排除零键并按优先级降序、键升序输出。
- **RVT 印记与失效**　静态印记最多占 256 总槽位的一半；占满后下一次成功写入会先淘汰最早的动态印记并分别标记原/新目标卷脏区，清理单卷仅撤销该卷遮罩位。`RvtWorld::invalidate_all` 用于烘焙输入变化（如积雪高度区间）；支持动态覆层的 Toon 调色板逐帧读取 `RenderConfig.world_surface` 中的干地调色矩阵、`palette_weight`、积雪覆盖率与色调，无需整卷失效。材质注册表变更由渲染线程跟踪，场景无需重复提交失效请求。

#### RVT 调度与物理槽退役

[页表调度器](../../crates/engine-render-api/src/rvt/page_table.rs)和[设备提交端](../../crates/engine-render-core/src/virtual_texture/rvt_gpu.rs)共用图形队列时间线。请求、失效、LRU 与烘焙传入本次提交值。游戏帧号可随场景切换重置，不能用于判断 GPU 完成状态。最近 8 次提交内使用的脏页原地重烘。过期页失效时立即撤下映射，物理槽等最后使用值完成后才能重分配。当前提交触及的槽也不能在同批内再次分配。

每卷先选预算内的请求，再按脏页优先、失效时间从早到晚、粗层优先、权重降序和页键升序派发。没有空槽的请求保留到下次。常规预算由 `RvtConfig.max_bakes_per_frame` 指定，脏页积压时可加倍，单卷受 `RVT_MAX_BAKES_PER_VOLUME` 限制。页表物理坐标各占 8 位，设备端在建图集前核对 `RvtConfig::MAX_PHYSICAL_TILES_PER_ROW`。`take_page_table_dirty` 把本轮变更交给提交端。页表与任务表一起发布，失败按[卷回收约定](engine-render-core.md)撤回整批，不能单独重试页表。

页表先填入驻留页，再从粗到细为缺页复制最近祖先的完整表项，包含第 21 位高度细节标记。原地重烘且标记不变时可复用 GPU 页表。映射或标记变化和上次上传未成功都会保留上传需求。

#### 诊断请求

[`RenderConfig`](../../crates/engine-render-api/src/config.rs) 将整图、时间线、像素回读与显存预算拆分为独立选项：

| 请求 | 渲染端行为 |
| :--- | :--- |
| `capture_graph` | 导出系统、GPU 节点与读写边、提交批次及瞬态资源甘特图。 |
| `capture_timeline` | 仅导出瞬态图像与缓冲甘特条（默认关闭；Studio 打开 `timeline` 面板时由运行时为本帧开启）。 |
| `capture_visibility` | 同步回读画面时额外取得每像素 64 位可见性信息。 |
| `gpu_memory_budget_bytes` | 调节显存压力诊断阈值；`0` 表示不指定本地阈值，页池容量由流送与 `page_budgets` 决定。 |

普通帧不复制甘特条资源名称，但仍统计瞬态堆字节数、节省字节数与缓存命中次数。

#### 光追后端与二次射线配置时机

Studio 和独立宿主共用 [RayAccelBackend](../../crates/engine-render-api/src/config.rs) 解析 `--ray-backend`。`auto` 按设备能力选择，`khr-tlas` 禁用 PTLAS，`khr` 同时禁用 NV CLAS 和 PTLAS。GPU 场景创建时绑定后端，更换后须重新加载场景。运行中的 `shadow`、`rays`、`ray_wind` 可按帧调整。

默认 `SecondaryRays::Auto` 搭配 `SurfaceMode::Hybrid` 时，反射先在屏幕空间查找，缺失或置信度不足才交给硬件补查（无硬件查询时仅走屏幕路径）；`Mega` 同样先查屏幕但要求支持硬件；`Hardware` 跳过预查，硬件命中经校验后仍可复用屏幕光照。`--reflections screen` 仅限制反射，`--rays screen` 限制全部二次表面查询；GI、透射与局部可见性由 `SecondaryRays::screen_first` 决定是否预查。

## 修改与扩展

场景专用数据优先注册 `WorldExtractor` 并使用 `SnapshotExtensions`。提升为公共字段时写清单位、有效帧、默认值与空值语义，同时更新生产端、CPU 用例和渲染读取路径。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-render-api`。

其中 [RVT 单测](../../crates/engine-render-api/src/rvt/tests.rs)覆盖超预算后的顺序重试、完成值滞后时的失效回收、同批物理槽互斥，并逐页对照最近驻留祖先与高度标记。设备侧还需核对实际图集容量、提交时间线和上传结果。

构造缺扩展、旧帧反馈和视口切换。核对当前帧始终有完整输出，并确保历史有效位和资源尺寸保持一致。改变后端选择时补测能力不足的回退。

### 关联文档

- 渲染线程宿主与持久 GPUScene：[engine-render-core.md](engine-render-core.md)
- 跨语言 C-ABI 布局字典：[../data-structures-and-abi.md](../data-structures-and-abi.md)
- 跨模块边界与接口契约：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
