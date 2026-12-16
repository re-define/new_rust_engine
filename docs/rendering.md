# 渲染 ECS、资源池与 GPU 执行

[首页](../README.md) · [模块索引](modules.md) · [模块边界](module-boundaries.md) · [与虚幻的光照对照](lighting-comparison.md) · [验证命令](../CONTRIBUTING.md)

帧槽队列的字节预算、GPU 内存采样和共享页寿命见[内存布局](memory-layout.md)。各类页面的请求和回收见[流式加载](streaming.md)。

需要先确认帧号和数据归属时，参阅[跨线程生命周期](architecture.md#从渲染系统到硬件队列)。性能结果与改进建议见[实测报告](engineering-review.md)，排查步骤见[图像质量](operations.md#图像质量)。

## 一帧如何到达 GPU

[World](world-ecs.md) 只在 `ExtractSnapshot` 发布可见状态。渲染 ECS 具有独立的数据布局、生命周期和调度器。需要核对具体帧的读写、裁剪和队列时，先导出[两张系统图](system-graphs.md)。

```mermaid
flowchart TD
    A[RenderSnapshot] --> B[几何与表面绑定]
    A --> C[灯光和蒙皮上传]
    B --> N[InstanceSync]
    N --> P[GeometryPrefetch]
    O[已退役帧的页反馈] --> P
    P --> D[相机常量]
    C --> D
    D --> E[场景表与页上传]
    D --> F[可选光追加速结构]
    E --> G[可见性与材质分桶]
    G --> H[虚拟阴影或光追阴影]
    F --> H
    G --> I[天空、GTAO 与光网格]
    H --> J[直接光与间接光]
    I --> J
    J --> R[分信号重建与反射]
    F --> R
    R --> T[玻璃透射]
    T --> K[大气、粒子和后处理]
    K --> L[输出和反馈拷贝]
    L --> M[GPU 系统编译与 RHI 批次]
```

### 数据如何跨线程

1. [`ExtractionCache`](../crates/engine-render-core/src/snapshot/extract.rs) 按世界身份、组件游标和资产修订刷新实体投影。静态实体块持有 `Arc<RenderColumns>`，动态页指向可回收缓冲区内的范围。`FrameColumn` 的稀疏索引检查完整代次。纯视觉放置由 [`StaticScene`](../crates/engine-render-core/src/static_scene.rs) 另行发布共享页及风动基址，保留原始来源与预热清单。
2. [`RenderScene::instance_batches`](../crates/engine-render-core/src/snapshot.rs) 返回 [`RenderView`](../crates/engine-render-core/src/snapshot/columns.rs)。每个批次的 `entities`、`geometry`、`surfaces`、`transforms`、`bounds` 和 `skins` 以相同行号对齐，静态页可省略 `history`。`instances()` 提供逐行借用视图。灯光有独立实体序列和 GPU 数据，骨骼矩阵按切片索引。
3. [渲染线程](../crates/engine-runtime/src/render_thread.rs) 等待可复用槽位的时间线。[帧系统](../crates/engine-render-core/src/systems.rs) 先收反馈和资产变更，再更新几何池、材质池、蒙皮、灯光、实例、视图常量、上传和可选的 TLAS。必需场景表先于可延后的页上传占用暂存空间。
4. `BindTargets` 注册这一帧的图像与黑板。由[默认工厂](../crates/engine-runtime/src/render_systems.rs)装配的功能系统按依赖记录 GPU 工作。`FrameOutput` 标出呈现或离屏输出、历史与反馈回读等外部使用。
5. [`GpuSystemGraph`](../crates/engine-render-core/src/rdg.rs) 以单次绘制范围、计算调度、拷贝、清零或加速结构构建为节点。编译器按图像 mip 和缓冲区建立访问关系，反向裁去无消费者的工作，约束临时内存别名交接，再决定异步计算的批次、等待和屏障。批次可行性不足时回退到图形队列。
6. [RHI](../crates/engine-rhi-vulkan/src/rhi_thread.rs) 执行上传和主命令缓冲的组装、队列提交、呈现或回读。每个队列的帧槽按需分配批次资源，等待时间线后复用。渲染工作池可以录制二级命令，失败会传回整帧。

### 实例与可见性

`Vis64` 保存反向深度和图元索引。材质求值的坐标表按内部画幅分配，每个像素 4 B。单桶使用二维间接派发，高分辨率回归方法见[材质像素列表](modules/render-material.md#4k-和单一材质)。

[实例分配器](../crates/engine-render-core/src/gpu_scene/instances.rs) 按本帧已解析的实体总数确定连续区间。先标记区间内的幸存者，再把新实体及超出新区间的旧实例填入空位。旧值按目标槽比较，只上传变化的记录。一次换区可以整批替换同等数量的实例。跨帧运动标识来自带代次的实体 ID。GPU 槽可以移动，插件不能把它存为持久身份。

[静态块分配器](../crates/engine-render-core/src/gpu_scene/blocks.rs) 将没有实体身份的放置排在实体区间后面，复用仍有效的页区间并填补空位。切换到聚合时只发布选中页，预热资源与冷页回退不额外贡献绘制。两类数据共用 GPU 表、材质和纹理池。[普通索引网格](streaming.md#普通索引-mesh-和-clod-可以混用)还需要稳定批次、间接绘制和 Vis64 对应的图元解码，不能用是否拥有 NDAG 来判断可见性。
单帧最多 131,072 个有效实例、4,096 个传统绘制批次。超限、重复身份或同索引交叠代次会报错。蒙皮矩阵容量为 262,144，前一模型变换容量为 16,384。缺少可用的历史记录时拒绝相应的运动历史。`GPUScene+SVT` 中的更新数和总数都按全部有效实例逐帧统计。

[几何系统](../crates/render-geometry/src/schedule.rs) 先处理实例补丁和计数清零。传统网格做视锥与上一帧遮挡测试，簇路径依次生成根、遍历 BVH、筛选几何簇并按深度排列体素砖。硬件和两类软件光栅写入同一 Vis64。`HiZMid` 用当前可见结果建金字塔，恢复阶段只复查此前被延后的候选，`HiZFinal` 留给下一帧。每一级对应独立 GPU 名称。无可绘制对象时仍清理必要目标并发布空历史。

[材质系统](../crates/render-material/src/lib.rs) 清理元数据和虚拟纹理反馈，按像素统计分桶，前缀分配后散射到连续列表。PBR、Toon、Foliage、Water、Emitter 和 Terrain 各自记录一次间接调度。着色模型共享可见性索引，写入 GBuffer、运动向量及纹理反馈。

主视图、恢复和阴影各有最多 8 层 BVH 的间接参数。实例、子树和单簇都可因上帧遮挡被延后，在本帧中间深度就绪后复查。带运动历史的实例使用对应帧的模型矩阵和蒙皮。详见 [NDAG 遍历与对照实验](ndag-culling.md)。若导入数据超出层数，构图会报错。扩容时需要同时更新 [间接参数布局](../crates/engine-render-core/src/snapshot.rs)、着色器中的字偏移和 Pass 名称，并验证各段不重叠。

## 切换光照、阴影、粒子和 PCG

这些开关可用于交互、录制、闪烁检查和基准。下表第一项为默认值。

| 选项 | 可选值 | 影响范围 |
| --- | --- | --- |
| `--direct` | `mega`、`mega-full`、`clustered` | 局部光用半分辨率代表、全分辨率独立选样或逐灯累加。方向光和天空光走单独的全局列表。 |
| `--light-samples` | `1`、`2`、`4` | 每个有效局部样本包的选灯预算，默认 4。逐灯模式忽略此项。 |
| `--restir` | `off`、`di`、`gi`、`reflection`、`all` | [附加候选复用](sampling.md)可用逗号组合。可见性始终在本帧重新测量。 |
| `--gi` | `gi12`、`ibl` | 在环境光基础上追加漫反射多次反弹，或只保留原有天空光、GTAO 与 IBL。 |
| `--shadows` | `auto`、`mega`、`vsm`、`off` | 选择主方向光投影，关闭时同时禁用局部灯遮挡。 |
| `--local-shadows` | `auto`、`mega`、`contact`、`off` | 局部光使用发光体采样与硬件遮挡或短程接触近似，不分配局部 VSM 页。 |
| `--rays` | `auto`、`hardware`、`mega`、`screen` | 默认在支持时硬件求交。`hardware` 强制硬件，`mega` 允许屏幕先测，`screen` 只测屏幕。独立于阴影开关。 |
| `--reflections` | `hybrid`、`screen`、`off` | 使用选定的次级追踪路径，或指定仅屏幕、只保留预过滤环境。 |
| `--transmission` | `hybrid`、`screen`、`off` | 透射使用几何出口、单层近似或只留前表面。 |
| `--denoise` | `temporal`、`off`、`rr` | 引擎分路重建、对照旁路或单次联合光线重建。RR 保留稀疏 GI 积分。 |
| `--aa` | `taa`、`dlaa`、`dlss` | 原生 TAA、原生分辨率抗锯齿或较低分辨率输入。 |
| `--dlss-quality` | `quality`、`balanced`、`performance`、`ultra-performance` | 选择超分质量档。见[图像重建](reconstruction.md)。 |
| `--radiance-cache` | `auto`、`world`、`directional`、`off` | 默认按需启用表面缓存，硬件路径再启用方向缓存。另可只允许其中一层，或全部绕过。 |
| `--reflection-cache` | `shared`、`request`、`off` | 默认只读已发布缓存。反射也可以单独请求，或完全不读取。 |
| `--ray-wind` | `near`、`static` | 近处更新风动射线几何，或全部用静态姿态。 |
| `--exposure` | `auto`、`fixed <档数>`、`physical <光圈> <秒> <ISO>` | 固定模式 +1 档把显示映射前的线性值翻倍。 |
| `--clouds` | `clear`、`scene`、`overcast` | 默认无云。显式指定时才生成共享云密度图。 |
| `--fog` | `off`、`scene` | 默认不注入或积分局部体积雾。天空和远景大气透视独立。 |
| `--particles` | `off`、`fireflies`、`snow` | 可按需启用萤火虫或降雪，参与 HDR 后处理。 |
| `--pcg` | `off`、`scatter`、`grid` | 选择 GPU 世界空间点分布。关闭时粒子使用邻近发射器。潮汐港建筑和树木的放置来自 Blender 清单。 |

默认构建无 SDK 依赖。[启动示例](reconstruction.md#在-windows-上复现)包含可选构建步骤。启用 RR 但不指定超分时保持原生尺寸。每帧只调用一个最终重建后端。

### 光照估计

[直接光](../shaders/lighting_direct.slang)使用 16×10×24 的视锥灯表，超过 128 项时先筛父格，最多提交 2048 盏灯。全局光独立处理，局部光按可见性预算选择。每个 8×8 像素块保留已测和可见灯的位图，接收面版本通过验证后，用[材质响应和分层抽样](direct-lighting.md)挑选局部灯，再做当帧可见性测试。默认以 2×2 分组，拒绝共享处单独补算。`--direct mega-full` 对每个像素独立选灯。`--direct clustered` 提供同一灯表上的逐灯参照。次级交点另用 4 m 世界光网格。详细路径见[光照模块](modules/render-lighting.md)。

[屏幕探针](../shaders/gi_placement.slang)检查 3×3 邻域能否覆盖接收面，在局部缺口补点并去重。[GI 追踪](../shaders/gi.slang)在硬件模式下先确认交点，通过材质、朝向和深度检查才可读取屏幕上的漫反射出射光。近段真实交点可查 [World Cache](../shaders/world_cache.slang)，不满足几何与光照校验时直接着色。八角有效且近段无遮挡时，[Radiance Cache](../shaders/radiance_cache.slang)才为剩余射线提供方向光照。详见[三层查询、更新预算、失效规则与测试](world-cache.md)。

[混合反射](../shaders/reflections.slang)按置信度替换同一表面的镜面天空项。黑色命中仍可遮住天空。[透射](../shaders/transmission.slang)从反射后的结果读取前景，按 IOR、厚度、法线和吸收计算背景。玻璃之后才合成大气与粒子，再执行图像重建。纯屏幕追踪只能使用当前可见信息，无法恢复完全隐藏的内容。算法属于工程内独立实现。

### GI 降噪与运动向量

[Gi12 调度](../crates/render-lighting/src/gi.rs)先重建辐照度，再乘表面响应。`--denoise temporal` 默认开启。

1. `GiScheduleRays` 计算联合概率，`Gi12TraceProbes` 追踪主射线，`GiTraceBounces` 只处理有剩余贡献的未完成路径。`GiScatterDirections` 写入 8×8 方向格，`Gi12Filter1` 至 `Gi12Filter3` 分三轮过滤相同方向，有运动的探针另查外圈，最后 `GiIntegrate` 计算归一化辐照度。详见[方向采样](directional-probes.md)。
2. `Gi12Resolve` 按像素重建。用上一显示姿态、速度、投影抖动差及深度、法线和身份检查历史，按方差和运动限制复用。通用检查见[历史契约](../shaders/sampling/validation.slang)。
3. [最终合成](../shaders/denoise_atrous.slang)保留直接光细节。主阴影、随机直接光与反射各有独立的历史，`--denoise off` 可旁路。主阴影与反射的像素历史各为 16 B/像素，随机直接光的两个波瓣合计为 32 B/像素。按内部 1080p 计算，两代各占约 63.28、63.28、126.56 MiB。世界辐射缓存与选灯提示有独立生命周期。

[材质解析](../shaders/material_resolve.slang) 写入 RGBA16F 运动缓冲。RG 是去抖动的当前 UV 减上一帧 UV，B 是同一表面上一帧的线性视深，0 表示不可重投影。A 是实体、组合件局部序号和材质的 11 位散列加 1，天空保留 0。散列可能冲突，因此仍需检查深度和法线。

普通三角形和 Nanite 硬件、软件光栅化的分页三角簇共用当前可见点的透视校正重心坐标。上一帧位置取自上次显示的骨骼矩阵、组合件父骨骼和实例变换。体素砖从当前命中点反算局部坐标，再应用前一帧变换。动画图切换保留旧姿态，瞬移或缺少匹配的骨骼矩阵时拒绝历史。TAA 对天空只计算相机旋转。

在有 Vulkan 和场景资源的机器上运行 `cargo test --locked -p citadel-studio gi_history -- --ignored --nocapture`。测试固定相机、灯光和姿态，关闭粒子、TAA 与投影抖动，交替切换两次降噪，比较每轮预热后相邻帧的 RGB 平均绝对差。

### 簇模板与阴影

`--bake-dags` 同时在 `assets/baked_dag` 写入 [`.rtpl` 拓扑模板](../crates/engine-render-core/src/cluster_templates.rs)。模板包含顶点重映射和局部 8 位索引，每簇至多 128 个三角形、128 个顶点。加载时校验版本、CRC 和范围，缺失或损坏时从原始网格重建。驱动相关的模板在首次使用时通过 [Vulkan NV 簇加速结构](https://docs.vulkan.org/features/latest/features/proposals/VK_NV_cluster_acceleration_structure.html) 在 GPU 编译。

[光追场景](../crates/engine-render-core/src/ray_scene.rs)用同一份相机相对 TLAS 分开标记投影体和可着色表面。不投影的发光板依然可以出现在镜子里。静态实例共享 BLAS，纯刚性关节共享关节局部 BLAS。混合权重和跨关节面按帧槽重建变形几何。主光可独立选择 VSM。强制硬件模式要求 NV 簇、加速结构和射线查询扩展。

光追还从选中的静态块读取投射体，按页准备依赖。预热可构建 BLAS，只有可见页能进入本帧 TLAS。一次分配共享多个 BLAS 时，删除单个地址只撤掉该键，等所有地址都退役后才按时间线回收。
光追按源网格分簇，与光栅当前 DAG 层级分离。镂空材质用覆盖率短程序。近处风动使用共享姿态，远处或超预算使用静态代理。硬件查询仍按网格和模板分配，未细分到每个流送页。详见[几何与风动边界](rendering-progress.md)。

### 增加或替换系统

`EngineConfig.pipeline` 接收返回 `RenderSystemGraph` 的工厂。用 `engine_runtime::default_render_systems()` 取得标准组合，`replace` 或 `add` 一个命名系统。[系统图指南](system-graphs.md)说明访问声明。`InstanceSync` 后，各功能通过 [`request_resources`](../crates/engine-render-core/src/context.rs) 按本帧配置申请主光阴影、局部可见性、表面查询、世界灯光或遮挡修订。核心统一协商设备能力，给视图常量和光线场景同一份结果。

| 功能 | 影响范围和典型替换点 |
| --- | --- |
| 直接光 | `LightGrid`、`MegaLightsGenerate`、`MegaLightsVisibility`、`DirectLighting` 和 `FilterLightVisibility` 分别调度。天空 LUT 和 GTAO 也有自己的节点。`MegaLightsDirect` 是最终着色的 GPU 指令名 |
| 间接光 | 更新并发布 World Cache，基础和自适应布点，按需更新方向缓存，压紧队列，`GiTrace`、`GiBounce`、`GiScatter`，可选三轮方向滤波，`GiIntegrate` 和 `GiResolve` |
| 阴影 | `RayShadow` 和 13 个 VSM 节点按能力和配置启用。近远光栅分开，正常裁剪、检查、重试和重试后检查各有自己的时间戳 |
| 反射和透射 | `ReflectionTrace`、`TemporalReflections`、`ReflectionComposite`、`Transmission`，后两者交换已有全尺寸目标 |
| 大气 | `Atmosphere` 合成天空和远景，云场、体积雾注入与积分只在启用后运行 |
| 特效 | `WorldScatter` 发布点集，`ParticleClear`、`ParticleSplat`、`ParticleComposite` 经 `ParticleEnergy` 传递屏幕能量 |
| 后处理 | `ReconstructionGuides` 按需提取材质与运动，`ImageReconstruction` 选择当前视图的实现，曝光、Bloom、`Tonemap` 使用输出尺寸 |

[点生成与粒子](../crates/render-effects/src/particles.rs) 用 `PcgPoints` 交换世界坐标和种子，每点 16 字节。默认覆盖相机附近 13³ 个边长 4 米的单元。点由单元坐标确定，移动相机时重叠单元保持稳定。替换点源时在粒子系统前写同类型数据。粒子按时间解析求值，经可见性缓冲做深度测试，定点原子累加后写回 HDR。没有消费者的点生成会被裁剪。场景内地形散布可单独实现 [PointPattern](../crates/engine-procgen/src/biome.rs)。

在 CSV 中查找 `MegaGeometryCompileTemplates`、`MegaGeometryInstantiateCLAS`、`MegaGeometryBuildBLAS`、`MegaGeometryBuildTLAS`、`MegaGeometryRayShadows`、`MegaLightsGenerate`、`MegaLightsVisibility`、`MegaLightsDirect`、`TemporalDirect`、`SpatialDirect`、`Gi12TraceProbes`、`Gi12Filter1`、`Gi12Filter2`、`Gi12Filter3`、`Gi12Resolve` 和 `ParticleComposite`。基准预热期间完成的首次编译可能不在统计区间内。固定相机检查光照噪声时先指定 `--particles off`，避免粒子的实际运动影响像素差。

## 几何包围体与运动连续性

[材质解析](../shaders/material_resolve.slang)用模型线性部分的逆转置变换法线，再归一化。镜像变换还要保留行列式符号，合并网格时配合反转绕序。这样非均匀缩放下，普通 Mesh 切到 HLOD 再切回时保持相同的受光方向。体素用已有的逆变换计算同一方向。[回归测试](../apps/citadel-studio/src/capture/tests/blocks.rs)固定光照并比较三个表面的 RGB。
[光栅蒙皮](../shaders/skinning.slang)统一主视图、阴影、硬件网格着色器与软件光栅对三角形顶点的处理。缺少矩阵、顶点权重流或有效骨骼时保留原位置。四个权重的和大于 `1e-4` 才归一化，并把关节索引限制在当前调色板范围。[材质解析](../shaders/material_resolve.slang)对当前和上一显示姿态复用同一组权重，上一帧骨骼偏移缺失时使用当前偏移。体素砖只跟随一个关节。若阴影和可见轮廓对不上，先核对组合件变换和骨骼偏移，再检查各自的投影。光追几何有[独立的蒙皮输入和计算着色器](../shaders/ray_skin.slang)。

[包围体池](../crates/engine-render-core/src/snapshot/extract/geometry.rs)按网格或装配件的类型化资产 ID 共享局部包围球。发布绑定时获取槽号，移除最后一份绑定时归还。动态实例只按整数索引查找局部球并变换到世界坐标。装配件保存子网格依赖，任意子件重载时重新组合包围体。静态块只在相关键变化时失效。

同一 ID 的几何重载会让本帧受影响的实例拒绝旧运动向量。旁边未变的网格可以继续使用历史。若世界发生切换或丢失了删除记录，整份投影会重建并拒绝一帧历史。首次切换时需要保留逐行的历史有效标记，因此这一帧暂用动态列，下一帧再转为可共享静态页。已经交付的快照独立拥有自己的值。

## 共享材质和贴图

实体的 `MaterialComponent` 指向基础材质。给同一组实体插入相同的 `MaterialInstanceComponent` 和 `TextureOverrideComponent` 就能共享一份变体。仅改变颜色使用 `TintComponent`，不会分配额外材质槽。下例假设实体已有基础材质，传入的纹理句柄来自当前资产表。

```rust
use engine_assets::{AssetRegistry, MaterialParameters, TextureAsset, TextureBinding, TextureSet};
use engine_core::{AssetHandle, EntityId};
use engine_world::{MaterialInstanceComponent, TextureOverrideComponent, World};

fn wet_stone(world: &mut World, assets: &AssetRegistry, ids: &[EntityId],
             albedo: AssetHandle<TextureAsset>) {
    let wet = assets.insert_named("stone/wet", MaterialParameters {
        roughness: Some(0.18), ..Default::default()
    });
    let set = assets.insert_named("stone/surface", TextureSet {
        albedo: TextureBinding::Bind(albedo), ..Default::default()
    });
    for &id in ids {
        world.insert_bundle(id, (
            MaterialInstanceComponent(wet.id),
            TextureOverrideComponent(set.id),
        ));
    }
}
```

- [资产表](../crates/engine-assets/src/registry.rs)按类型记录修订。调用 `insert_with_id` 在原 ID 上替换参数、纹理集、材质或纹理，所有使用者都会看到更新。只想改动少数实例时应给它们另一组 ID。超出变更日志窗口的消费者会重新核对全部绑定。
- [材质键](../crates/engine-assets/src/material.rs)由基础材质、参数和纹理集三个 ID 组成。先应用可选的标量和颜色，再对底色、法线、ORM、调色板和三个细节槽分别执行 `Inherit`、`Clear` 或 `Bind`。同一纹理被当作颜色和法线使用时会形成两个用途相关的缓存项。
- [表面池](../crates/engine-render-core/src/gpu_scene/surfaces.rs)共 1,024 个槽，0 为默认值。装配件持有的材质会被保留。普通条目从最后一次使用起保温两个在飞帧，容量紧张时可提前复用未被本帧引用的槽。若同时使用的绑定耗尽表，返回错误。引用归零后按 GPU 时间线回收相应纹理页和表范围。
- 几何绑定也参与修订。更换网格会更新受影响的实例、光追加速结构和投影缓存。VSM 比较实体代次、几何版本及变换等投影状态。仅因压紧数组而改变密集槽号时，静止投影物保留阴影缓存。

## 三类页分别跟踪什么

| 数据 | 请求和回退 | 预算 |
| --- | --- | --- |
| [几何 DAG](../crates/engine-render-core/src/geometry_streaming.rs) | 主视图和阴影视图共享几何页池。根页固定驻留，细节页先满足父级依赖，再发布映射和修补信息。 | 默认每帧安装 24 个流送页，其中纯阴影来源最多 6 个。 |
| [虚拟纹理](../crates/engine-render-core/src/virtual_texture.rs) | 从 GPU 反馈解码纹理、层级与瓦片，分格式存入物理图集。缺失细节时向父级查找。 | 默认每帧 64 个纹理上传，运行时纹理另有 8 个的限制。 |
| [虚拟阴影](../crates/render-shadow/src/lib.rs) | GPU 按光空间标记、分配和失效深度页。近景覆盖多个裁剪层，远景使用单独的阴影路径。深度更新和投影几何的细化分别调度。 | 默认每帧更新上限 160 页，还受池容量限制。投影任务按近远景与三角形、体素分别计数。 |

几何和纹理共用 [PageBudgets、反馈解析和 LRU](../crates/engine-render-core/src/paging.rs)。GPU 反馈表有 4096 个请求槽。淘汰要考虑时间线和各自的依赖。阴影深度页由 GPU 管理，没有磁盘几何页号。增加纹理上传预算不会增加阴影绘制队列容量。

阴影裁剪生成四类间接任务。触发上限时尝试使用较粗的根层重新裁剪。基准中的 `overflow_frames` 统计触发重试的帧，`dropped` 反映剩余丢弃。两者需要分别检查。`ShadowRetryRootCut` 是间接命令，出现在采样表中本身不能证明发生了溢出。

## 查看某个 Pass 跑在哪个队列

打开 Studio 的 **GPU Passes**，选队列并用 **Freeze** 固定样本，用 **Show order** 回到执行顺序，**Resume** 继续刷新。批量分析在仓库根目录执行以下命令。

```powershell
$studio = '.\target\release\citadel-studio.exe'
New-Item -ItemType Directory -Force -Path target/measurements
& $studio --scene afterlight --benchmark 360 --shadows vsm --gpu-profile target/measurements/isolated.csv
& $studio --scene afterlight --benchmark 360 --shadows vsm --gpu-profile target/measurements/overlap.csv --gpu-overlap
& $studio --scene afterlight --benchmark 360
Import-Csv target/measurements/isolated.csv |
    Where-Object { $_.pass -eq 'ShadowCullClipmapsAndHorizon' } |
    Select-Object -First 5 frame,queue,family,queue_index,batch,wait_batches,gpu_ms
```

[基准程序](../apps/citadel-studio/src/benchmark.rs) 先预热 10 帧，排空后开始记录。控制台报告均值、P95、最大值及有效样本数量。完整的逐帧数据由 [gpu_report](../apps/citadel-studio/src/gpu_report.rs) 写入 CSV。

| 字段 | 读法 |
| --- | --- |
| `queue`、`family`、`queue_index` | 实际执行队列、队列族及族内编号。Compute Dispatch 可在 Graphics 上运行。 |
| `batch`、`wait_batches` | 当前提交批次和等待的前置批次。DMA 代表上传工作。 |
| `kind`、`pass`、`occurrence`、`pass_index` | 工作类型、名称、同名序号及顺序。比较样本时要区分同名项。 |
| `queue_start_ms`、`gpu_ms` | 队列内相对起点与区间耗时。区间包含同步成本。各队列时间轴独立，重叠区间不能相加当作整帧时长。 |
| `timestamp_valid_bits`、`mode` | 该队列时间戳的有效位宽与测量模式。无效采样不能按零耗时处理。 |

[计时器](../crates/engine-rhi-vulkan/src/profiler.rs) 在批次开始和工作完成处写入时间戳。默认 `Isolated` 在测量边界插入写到读的全命令阶段屏障，便于把成本归给生产者，也会改变重叠。`Overlap` 保留正常调度，耗时可能落在后续等待者上。评估最终吞吐应再跑一遍关闭采样的相同路线。

## 定位闪烁

- 先固定场景、镜头、尺寸、人数和光照，运行 `--flicker-audit <目录>`。查看 `frame8_*`、`frame9_*` 和 `heatmap_*`。连续两次亮度变化方向相反时，取两次变化绝对值的较小值，再对每个像素取时间峰值。输出统计超过 8/255 和 22/255 的比例。风动、角色运动、光照变化与 TAA 也会贡献这些像素。

  `held_no_jitter` 冻结模拟和投影抖动，`held_jitter` 在采样开始时打开抖动，`steady_jitter` 从预热开始持续抖动。先分别比较三个条件，再分析运动、遮挡变化与镜面反射。参见[对照方法](reconstruction.md#验证与排查)。
- 整块内容变化时用 [`--stream-report`](streaming.md#诊断顺序) 区分实体切换、渲染范围、聚合和冷页回退。只有轮廓跳变时查几何请求、父页依赖、Hi-Z 恢复和遮挡结果。表面细节变化时查法线、纹理页反馈冲突和 mip 偏置。
- 仅投影异常时，联合检查阴影任务重试、丢弃、VSM 请求与脏页更新。缩小 `--shadow-job-limit` 可触发压力路径，测完恢复默认值。
