# 渲染 ECS、资源池与 GPU 执行

[首页](../README.md) · [模块索引](modules.md) · [验证命令](../CONTRIBUTING.md)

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
    J --> K[降噪、雾、粒子和后处理]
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
| `--direct` | `mega`、`clustered` | 局部光按重要性选样或逐灯累加。方向光和天空光走单独的全局列表。 |
| `--gi` | `gi12`、`ibl` | 在环境光基础上追加漫反射多次反弹，或只保留原有天空光、GTAO 与 IBL。 |
| `--shadows` | `auto`、`mega`、`vsm` | 自动选路、强制 NV 簇光追或强制虚拟阴影页。运行中还可用控制台 `shadows off` 关闭。 |
| `--particles` | `fireflies`、`snow`、`off` | 萤火虫、降雪或关闭。粒子参与 HDR 后处理。 |
| `--pcg` | `scatter`、`grid`、`off` | 控制 GPU 世界空间点分布。关闭后，仍开启的粒子使用一个邻近发射器。潮汐港建筑和树木的放置来自 Blender 清单。 |

### 光照估计

[直接光着色器](../shaders/lighting_direct.slang) 借鉴 [Epic MegaLights](https://dev.epicgames.com/documentation/en-us/unreal-engine/megalights-in-unreal-engine) 的固定采样预算。最多提交 2,048 盏光源，光网格使用 16×10×24 个视锥单元，每个单元最多记录 2,048 个 11 位局部索引。每像素超过 4 个局部候选时，可直接求值的无阴影解析灯先独立累加。对其余候选按光照范围、能量、距离、朝向和前一帧同一 8×8 区域的可见灯筛选。幸存者在 4 盏以内时逐个求值，更多时按累积分布分层抽取 4 个样本并用采样概率补偿。筛选仍需遍历候选列表。标记 `casts_shadows` 的局部光在 `mega` 直接光模式下使用到光源的射线，VSM 路径改用短距离屏幕空间接触阴影。`clustered` 保留原有逐灯求值。

[GI 探针](../shaders/gi.slang) 参考 [AMD GI-1.2](https://gpuopen.com/learn/gi-1-2-multibounce-indirect-rendering/) 的屏幕探针和两级世界空间辐射缓存。每个 8×8 区域从中心的漫反射表面发出 4 条余弦加权射线，按投影圆盘面积分层采样。第二级记录第二个交点的直接光，第一级记录首个交点的直接光及第二级贡献。两个层级各有 131072 个单元，按世界位置和法线散列。前后帧独立存储。每个单元中有两个 64 位槽。每个样本由种子决定槽号和优先级，打包优先级、标签和 RGB9E5 辐照度，再用 `InterlockedMax` 一次原子更新。同样的输入不再由工作组到达顺序决定胜者。上一帧只混入命中标签的槽，至少有一个命中时历史权重为 0.78。

这两条路径是引擎内的独立实现。直接光保留高光细节，合成后参与 TAA。间接光复用屏幕可见交点的 GBuffer 和直接光，屏幕外的硬件射线命中采用朝向入射方向的灰色漫反射近似，仅计算主方向光。屏幕空间路径无法恢复画面外的遮挡物。极亮光源、细薄几何和新显露区域仍可能有噪点或漏光。

### GI 降噪与运动向量

[Gi12 调度](../crates/render-lighting/src/gi.rs) 在漫反射颜色调制前处理多次反弹的辐照度。默认的 `denoise relax` 模式按以下顺序运行。

1. `Gi12TraceProbes` 记录相机相对位置、表面标识、法线、视深、平均辐照度和亮度二阶矩。`Gi12Filter1` 和 `Gi12Filter2` 以 1、2 个探针为步长做 3×3 à-trous 滤波，按表面归属、法线与平面距离限制邻域，第二级用方差估计区分光照突变和采样噪声。
2. `Gi12Resolve` 按像素重建辐照度，使用运动向量和两帧的投影抖动定位上一帧。双线性采样的四个历史像素分别通过表面标识、预期深度和法线检查后才参与混合。按亮度方差裁剪历史，静止时最多积累 24 帧，快速运动时缩短到 8 帧。镜头切换、帧号不连续、光追模式或降噪开关变化会使旧历史失效。
3. [最终合成](../shaders/denoise_atrous.slang) 对含环境光的间接光做一次保边滤波，随后叠加直接光。`denoise off` 旁路探针滤波、历史复用和最终滤波。`--gi ibl` 跳过整个 Gi12 路径。Gi12 的全分辨率历史按需分配两份，每份 16 字节/像素，1280×720 共约 28.1 MiB。关闭降噪后已分配的缓冲仍保留到渲染目标重建。

[材质解析](../shaders/material_resolve.slang) 写入 RGBA16F 运动缓冲。RG 是去抖动的当前 UV 减上一帧 UV，B 是同一表面上一帧的线性视深，0 表示不可重投影。A 是实体、组合件局部序号和材质的 11 位散列加 1，天空保留 0。散列可能冲突，因此仍需检查深度和法线。

普通三角形和 Nanite 硬件、软件光栅化的分页三角簇共用当前可见点的透视校正重心坐标。上一帧位置取自上次显示的骨骼矩阵、组合件父骨骼和实例变换。体素砖从当前命中点反算局部坐标，再应用前一帧变换。动画图切换保留旧姿态，瞬移或缺少匹配的骨骼矩阵时拒绝历史。TAA 对天空只计算相机旋转。

在有 Vulkan 和场景资源的机器上运行 `cargo test --locked -p citadel-studio gi_history -- --ignored --nocapture`。测试固定相机、灯光和姿态，关闭粒子、TAA 与投影抖动，交替切换两次降噪，比较每轮预热后相邻帧的 RGB 平均绝对差。

### 簇模板与阴影

`--bake-dags` 同时在 `assets/baked_dag` 写入 [`.rtpl` 拓扑模板](../crates/engine-render-core/src/cluster_templates.rs)。模板包含顶点重映射和局部 8 位索引，每簇至多 128 个三角形、128 个顶点。加载时校验版本、CRC 和范围，缺失或损坏时从原始网格重建。驱动相关的模板在首次使用时通过 [Vulkan NV 簇加速结构](https://docs.vulkan.org/features/latest/features/proposals/VK_NV_cluster_acceleration_structure.html) 在 GPU 编译。

[光追场景](../crates/engine-render-core/src/ray_scene.rs) 从投影实体创建相机相对的 TLAS。静态实例共享网格 BLAS，组合件按零件及骨骼变换放置。若每个三角形都刚性绑定到单个关节，角色在各帧和各实例间共享关节局部 BLAS，姿态变换写入实例。混合权重或跨关节面走整块蒙皮路径，按帧槽保留模板、地址及工作区，重新实例化 CLAS 并构建 BLAS。主方向光和体积雾使用同一 TLAS。启用光追时，VSM 页生成与阴影几何反馈停用。`auto` 遇到不支持的设备或 `--shadow-job-limit` 压测时选择 VSM。强制 `mega` 要求 `VK_NV_cluster_acceleration_structure`、`VK_KHR_acceleration_structure` 和 `VK_KHR_ray_query`，缺失时返回错误。

光追还从选中的静态块读取投射体，按页准备依赖。预热可构建 BLAS，只有可见页能进入本帧 TLAS。一次分配共享多个 BLAS 时，删除单个地址只撤掉该键，等所有地址都退役后才按时间线回收。
光追按原网格重新分簇，与光栅当前的 DAG 细节层级独立。静态 BLAS 跟随网格缓存生命周期，网格变更或淘汰时失效。光追数据仍按网格构建，未细分到流式几何页。风动画植被的非组合网格使用静态姿态，三角形按不透明处理，镂空叶片、风摆和体素代理周边可能与光栅轮廓不一致。比较两条路径时应同时记录显存和 GPU 时间。

### 增加或替换系统

`EngineConfig.pipeline` 接收返回 `RenderSystemGraph` 的工厂。用 `engine_runtime::default_render_systems()` 取得标准组合，然后 `replace` 一个具体功能节点，或 `add` 新的命名系统。工厂、访问声明和运行边界的示例见[系统图指南](system-graphs.md)。光追场景的主要消费者通过 `uses_ray_scene()` 声明需求，支持可选光追的节点按当前 TLAS 是否可用选路。

| 功能 | 影响范围和典型替换点 |
| --- | --- |
| 直接光 | `LightGrid`、`DirectLighting` 各自独立。天空 LUT 和 GTAO 也有自己的节点。`MegaLightsDirect` 是具体 GPU 指令名 |
| 间接光 | `GiPrepare`、`GiClear`、`GiTrace`、`GiFilter1`、`GiFilter2`、`GiResolve` 共享 `GiResources`。关闭降噪时跳过两级滤波 |
| 阴影 | `RayShadow` 和 13 个 VSM 节点按能力和配置启用。近远光栅分开，正常裁剪、检查、重试和重试后检查各有自己的时间戳 |
| 大气 | `FogInject`、`FogIntegrate`、`Atmosphere` 分别完成体积注入、积分与天空合成。注入只声明当前路径所用的阴影资源 |
| 特效 | `WorldScatter` 发布点集，`ParticleClear`、`ParticleSplat`、`ParticleComposite` 经 `ParticleEnergy` 传递屏幕能量 |
| 后处理 | `TaaResolve`、曝光直方图、曝光适应、Bloom 各级下采样和上采样、`Tonemap` 按实际目标尺寸运行 |

[点生成与粒子](../crates/render-effects/src/particles.rs) 用 `PcgPoints` 交换世界坐标和种子，每点 16 字节。默认覆盖相机附近 13³ 个边长 4 米的单元。点由单元坐标确定，移动相机时重叠单元保持稳定。替换点源时在粒子系统前写同类型数据。粒子按时间解析求值，经可见性缓冲做深度测试，定点原子累加后写回 HDR。没有消费者的点生成会被裁剪。场景内地形散布可单独实现 [PointPattern](../crates/engine-procgen/src/biome.rs)。

在 CSV 中查找 `MegaGeometryCompileTemplates`、`MegaGeometryInstantiateCLAS`、`MegaGeometryBuildBLAS`、`MegaGeometryBuildTLAS`、`MegaGeometryRayShadows`、`MegaLightsDirect`、`Gi12TraceProbes`、`Gi12Filter1`、`Gi12Filter2`、`Gi12Resolve` 和 `ParticleComposite`。基准预热期间完成的首次编译可能不在统计区间内。固定相机检查光照噪声时先指定 `--particles off`，避免粒子的实际运动影响像素差。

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
- 整块内容变化时用 [`--stream-report`](streaming.md#诊断顺序) 区分实体切换、渲染范围、聚合和冷页回退。只有轮廓跳变时查几何请求、父页依赖、Hi-Z 恢复和遮挡结果。表面细节变化时查法线、纹理页反馈冲突和 mip 偏置。
- 仅投影异常时，联合检查阴影任务重试、丢弃、VSM 请求与脏页更新。缩小 `--shadow-job-limit` 可触发压力路径，测完恢复默认值。
