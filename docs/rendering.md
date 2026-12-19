# 渲染架构与 GPU 执行

[项目首页](../README.md) · [全部 25 个模块](modules.md) · [系统图](system-graphs.md) · [GPU 内存与别名](gpu-memory.md) · [光照手册](lighting/README.md) · [差异总览](lighting/comparison.md) · [运行指南](operations.md)

假设一块湿地砖刚随街区加载，雨后表面映着霓虹。World 只需发布它的放置、几何和材质绑定。渲染器把这些信息组织成实例表，决定该画哪些三角形、哪些表面需要投影、能沿哪些方向找到光，最后把一张有运动历史的 HDR 图交给相机。本文跟踪数据的所有者、去中心化功能包边界与 GPU 执行链。想沿着一束光学习算法，从[光如何传递](lighting/transport.md)开始。

## 一帧如何到达 GPU

```mermaid
flowchart TD
    W["World 提取不可变快照 (ExtractionCache)"] --> S["解析几何、材质、骨骼与灯"]
    S --> I["同步实例，聚合各功能包 RenderRequests"]
    I --> V["相机、场景表、NDAG 与 SVT 上传"]
    R["已退役帧槽的页面反馈"] --> V
    I --> A["按需准备 RayScene (共享风动模板 + TLAS)"]
    V --> G["render-geometry: 两阶段 Hi-Z + 64-bit VisBuffer"]
    G --> M["render-material: 开放分桶延迟着色 + MV + SVT 反馈"]
    M --> H["render-shadow / render-lighting: 主光阴影、天空、GTAO、光网格"]
    A --> H
    H --> L["MegaLights 直接光、表面缓存、GI12 与降噪"]
    A --> L
    L --> F["render-effects: 体积雾、混合光追反射/透射、大气与粒子"]
    F --> P["render-post (+ render-ngx): 图像重建、曝光、泛光与色调映射"]
    P --> RDG["GpuSystemGraph: 动态 1D 区间别名 + AsyncCompute + Sync2"]
    RDG --> O["Vulkan RHI 多队列提交与跨平台呈现 / 回读"]
    G --> Q["页面反馈，随槽位完成后回收"]
```

箭头表示数据依赖。每帧由 7 个独立 `render-*` 包向统一的 `GpuSystemGraph` 登记逻辑工作，再由 RDG 编译出实际队列批次、瞬态堆别名屏障与时间线同步；前后无数据依赖的工作可跨 Graphics 与 AsyncCompute 队列重叠。

### 从世界到帧槽

1. [ExtractionCache](../crates/engine-render-core/src/snapshot/extract.rs#L76) 按世界身份、变更游标和资产修订更新投影。静态页直接共享只读列，动态对象携带 60 Hz 统一显示 `alpha` 插值位姿与本帧蒙皮切片。交付快照后游戏线程即可继续推进下一帧。
2. [RenderScene](../crates/engine-render-core/src/snapshot.rs#L437) 将不同来源整理为按列读取的批次。[渲染线程](../crates/engine-runtime/src/render_thread.rs)取得空闲帧槽，在 [RenderSystemGraph::record](../crates/engine-render-core/src/systems.rs#L323) 中依次处理退役槽反馈、资产变更、几何与表面池更新、骨骼与灯光上传。读取反馈严格使用槽位记录的来源帧号 `feedback_frame_id`，从不假设它固定落后一帧。
3. [聚合 RenderRequests](../crates/engine-render-core/src/systems.rs#L396) 发生在 `InstanceSync` 之后。此时已知场景是否存在透射/镂空表面、各功能包真正需要哪些光线与缓存服务，再结合 `engine_rhi::RayTracingBackend` 硬件能力统一决定相机标志、世界灯网格与 `RayScene` 需求。详见[装配与执行](lighting/frame.md)。
4. `BindTargets` 绑定持久靶位与动态 1D 区间装箱的瞬态靶位到 `RenderBlackboard`。7 个去中心化功能包各自实现 [RenderSystem](../crates/engine-render-core/src/context.rs#L329)，首次启用时经 [PipelineRegistry](../crates/engine-render-core/src/pipeline_registry.rs) 编译专属 SPIR-V 管线（带磁盘 `VkPipelineCache` 持久缓存）并在 [FeatureStorage](../crates/engine-render-core/src/pipeline_registry.rs#L156) 中惰性持有自身缓冲与目标（例如 `render-shadow` 的 [VsmShadowState](../crates/render-shadow/src/vsm_state.rs) 在启用硬件光追主光阴影时完全不分配，省约 118 MiB 显存）。`FrameOutput` 登记展示、回读与跨帧持久化输出。
5. [GpuSystemGraph::compile](../crates/engine-render-core/src/rdg.rs#L746) 追踪逐 Mip 子资源与缓冲用途，执行死 Pass 裁剪、动态瞬态堆别名屏障注入与跨队列切分，输出 `RhiFramePacket` 交由 [Vulkan RHI 线程](../crates/engine-rhi-vulkan/src/rhi_thread.rs) 录制提交，并由跨平台 `VulkanSwapchain`（`raw-window-handle`）呈现或回读。帧槽与分配细节见[内存布局](memory-layout.md)与[GPU 内存诊断](gpu-memory.md)。

### 从实例表到可见像素

[实体实例](../crates/engine-render-core/src/gpu_scene/instances.rs#L16)先保留仍在密集区间内的旧实例槽，再用新项和搬迁项填空。[静态块](../crates/engine-render-core/src/gpu_scene/blocks.rs#L213)管理独立连续区间并复用页段。原始页与聚合页按 `RepresentationIndex` 发布，预热页不参与当帧绘制。一个 GPU 槽可换主人，同一投射体也可能换槽，运动与阴影缓存均依赖稳定身份与内容修订。

[几何调度](../crates/render-geometry/src/schedule.rs#L23)（零 `engine-rhi-vulkan` 依赖，通过后端无关 `engine-rhi::RenderEncoder` 与 `DynamicRenderingPassDesc` 录制二级命令）让普通索引网格与 NDAG 簇几何共享同一份 `Vis64`。前者经间接绘制批次提交，后者从 8 路 BVH 根展开并按投影误差与页驻留选择三角簇或 SGGX 体素砖。Pass 1 使用上一帧 Hi-Z 保守延后可能被遮挡的实例、子树与簇；建立本帧中间 Hi-Z 后在 Pass 2 恢复漏检项，避免刚露出遮挡物的表面缺画一帧。详见[NDAG 剔除](ndag-culling.md)。

硬件光栅（Vertex / `VK_EXT_mesh_shader`）与计算软光栅写入同一份 64-bit `Vis64`（高 32 位反向深度、低 32 位图元身份）。[render-material](modules/render-material.md) 按开放分桶表对有效像素计数、前缀预留、紧凑散射并间接分桶着色，恢复前后帧同一表面点，输出 GBuffer、法线、运动向量与 SVT 反馈。[render-lighting](modules/render-lighting.md) 据此区分湿砖、普通石材与发光门框。

## 去中心化着色器与动态 1D 区间 RDG 瞬态堆

- **按包独立编译 Slang**：[engine-shader-build](../crates/engine-shader-build/src/lib.rs) 为 `engine-render-core`（仅 `ray_skin` 与 STBN 蓝噪）及 7 个核心 `render-*` 包提供共享构建引擎 `compile_crate_shaders`。每个包在自己的 `build.rs` 中仅编译所属着色器，并由 `emit_transitive_shader_watches` 递归追踪 `#include` / `import` 依赖，共享与 [layout.rs](../crates/engine-render-core/src/layout.rs) 同步生成的 `engine_layout.slang`，同时自动对 Mesh Shader 片段输出注入 `PerPrimitiveEXT` 装饰。
- **动态 1D 生命周期区间瞬态堆别名**：[rdg/transient.rs](../crates/engine-render-core/src/rdg/transient.rs) 取代了固定 4 堆别名分组与手动复用提示。`RenderSystemGraph::transient_lifetimes()` 根据编译后的逻辑读写拓扑计算每份产物的 `[first_use, last_use]` 区间（外部输出如 `Ldr` 的有效终点保护至帧末 `usize::MAX`），`pack_transient_intervals` 按兼容 `memory_type_bits` 自动分桶，按尺寸降序首次适应地将 13 个内建 `BuiltInTransient` 靶位与插件经 `declare_transient_image` 注册的自定义瞬态图像装箱到 `RdgDynamicTransientHeap_{i}`（底层统一由 `TransientMemoryHeap` 绑定）。Afterlight 场景可自动节省约 **42 MiB** 瞬态显存；任何图拓扑或自定义瞬态目标变动都会经 `ensure_transient_targets` 自动重排并按时间线安全淘汰旧堆。
- **双帧槽共享纯 GPU Scratch**：[DynamicFrameBuffers::new_pair](../crates/engine-render-core/src/gpu_scene/frame_buffers.rs#L123) 通过 `SharedGpuScratch` 让纯 `GpuOnly` 可见性队列与灯光网格在双帧槽间共享（`RhiThread` 通过时间线串行化跨帧 Graphics/Compute 访问），避免约 **386 MiB** 重复显存。

## 几何包围体与运动连续性

[局部包围体池](../crates/engine-render-core/src/snapshot/extract/geometry.rs#L122)按网格或装配资产共享局部球，实例按槽变换；装配件同步跟踪子网格重载。包围体过小会导致误剔除，法线变换错误会导致静止表面异常提亮，两者须分开排查。

- 非均匀缩放下法线必须使用逆转置，镜像变换需维护绕序；[普通网格与聚合切换测试](../apps/citadel-studio/src/capture/tests/blocks.rs)专门校验受光方向一致性。
- [蒙皮](../shaders/skinning.slang)在主视图与阴影/光追几何中使用一致权重与调色板，未加权顶点保持原位。[表面解析](lighting/surface.md)依赖前一显示帧的骨骼调色板（由 `PosePublication` 对活跃角色提供历史切片、休眠角色零拷贝复用常驻切片），只记录实体根变换无法跟踪手指与摆动肢体。
- 同一 ID 下几何重载会拒绝受影响行的旧运动，保留邻近未变物体历史；世界切换或变更记录溢出时触发完整重建并主动置位历史失效。

## 开放共享材质、着色模型与贴图

实体通过 `MaterialComponent` 选择基础表面，经 `MaterialInstanceComponent` 与 `TextureOverrideComponent` 做参数和贴图覆盖，仅调色时可用 `TintComponent`。相同[材质键](../crates/engine-assets/src/material.rs#L8)共享编译程序与表面池槽位。

```rust
use engine_assets::{AssetRegistry, MaterialParameters, TextureAsset, TextureBinding, TextureSet};
use engine_core::{AssetHandle, EntityId};
use engine_world::{MaterialInstanceComponent, TextureOverrideComponent, World};

pub fn bind_wet_tiles(
    world: &mut World,
    assets: &AssetRegistry,
    tiles: &[EntityId],
    color: AssetHandle<TextureAsset>,
) {
    let finish = assets.insert_named("tiles/rain/finish", MaterialParameters {
        roughness: Some(0.18),
        ..Default::default()
    });
    let texture = assets.insert_named("tiles/rain/color", TextureSet {
        albedo: TextureBinding::Bind(color),
        ..Default::default()
    });
    for &tile in tiles {
        world.insert_bundle(tile, (
            MaterialInstanceComponent(finish.id),
            TextureOverrideComponent(texture.id),
        ));
    }
}
```

`Inherit` 沿用基础槽，`Clear` 去掉绑定，`Bind` 显式换图。[在原 ID 下替换](../crates/engine-assets/src/registry.rs#L102)会推送至 4096 项修订日志并通知全部共享者；[表面池](../crates/engine-render-core/src/gpu_scene/surfaces.rs#L29)跟踪在用槽位与旧纹理释放时机。

着色模型与材质分桶均已开放化：
- `engine-assets` 中的 [ShadingModel](../crates/engine-assets/src/types.rs#L122) 为开放 `u16` 标识（`0..16` 为内建 PBR/Toon/Foliage/Water/Emitter/Terrain，`>= 16` 可经 `MaterialSchemaRegistry` 动态注册，并配合 `MaterialParam` 携带扩展参数）；
- `render-material` 中的 [MaterialBinId 与 MaterialPassRegistry](../crates/render-material/src/lib.rs#L67) 将着色模型与像素执行桶解耦（如标准 PBR 与扩展 PBR 分桶派发，同时支持游戏通过 `add_material_systems_with` 注册自定义像素分桶着色 Pass）。详见[三模块对照](geometry-material-texture.md)。

## 三类页分别跟踪什么

| 资源 | 谁发请求 | 细节没准备好时 | 何时需要重做 |
| --- | --- | --- | --- |
| [几何 DAG](../crates/engine-render-core/src/geometry_streaming.rs) | 主视图和阴影视图共用 64 KiB 根页 + 128 KiB 流送页池 | 由已驻留父级保持完整覆盖 | 按 `.ndag` 目录独立解码，细页与父依赖齐备后原子发布 |
| [虚拟纹理](../crates/engine-render-core/src/virtual_texture.rs) | 着色器按纹理、层级、瓦片写入去重反馈 | 回退采样已驻留的较粗祖先层 | 后台按 `.vtex` 目录异步读块、核对代次，DMA 上传后更新映射 |
| [虚拟阴影图](modules/render-shadow.md) | 接收面请求光空间物理页（`VsmShadowState` 惰性分配） | 边界混合并按可用性回退远景级联 | 光投影变化、受影响投射体变化或物理页淘汰 |

前两者复用[预算、反馈与淘汰工具](../crates/engine-render-core/src/paging.rs)，各自维护依赖与时间线回收条件。世界分区还独立决定哪些实例驻留以及启用原始页还是 HLOD 聚合页，详见[流式加载](streaming.md)。

## Mega Geometry 共享风动模板与光追场景

[离线烘焙](../apps/citadel-studio/src/bake.rs#L17)将几何和光追拓扑缓存输出到 `assets/baked_dag`。[.rtpl 簇模板](../crates/engine-render-core/src/cluster_templates.rs#L141)保存可复用的局部 UINT8 索引与顶点重映射，载入时校验哈希，失效则按源三角形重建。

[RayScene](../crates/engine-render-core/src/ray_scene.rs) 按源网格与模板管理硬件光追加速结构（`VK_NV_cluster_acceleration_structure` + `VK_KHR_ray_query`），与光栅化 DAG 细化层级完全解耦：
- **静态与刚性关节共享**：静态块与 HLOD 聚合页共用同一份源网格不可变 BLAS；刚性多部件角色经 `ClusterTemplate::rigid_parts` 切分为关节局部 BLAS 跨帧复用；静态页 TLAS 实例表通过 `engine-render-worker` 并行组装（直接消费行主序 3×4 `StaticRow` 矩阵，跳过 `Mat4` 构造往返）。
- **共享风动模板架构（`SharedWindAsset`）**：[ray_scene/wind.rs](../crates/engine-render-core/src/ray_scene/wind.rs) 与 [mega.rs](../crates/engine-rhi-vulkan/src/mega.rs) 将风动植被的只读资产数据提升至每 `AssetId` 全局编译一次，跨所有活跃风动姿态与双帧槽共享：
  - `SharedWindAsset` 唯一持有 `BindVertex`、`TemplateIndices`、`[ClusterRange; C] ++ [Attribute; V]` 共享拓扑/属性缓冲（见 [ray_scene/surfaces.rs](../crates/engine-render-core/src/ray_scene/surfaces.rs#L48)），以及 `SharedClusterTemplate` 预编译的 NV `ClusterTemplates`（`op = 3` 仅在资产首次进入风动区时执行一次 `MegaGeometryCompileWindTemplates`）；
  - 每个帧槽仅维护单调容量桶（`1, 2, 4, 8, 16`）内的 `WindSlotBatch`（可变变形顶点 `positions`、`pose_meta` 与 `SharedClusterInstances`）以及槽级 `SharedScratchPool`；
  - 预校验模板经 `BuildResources::compile_trusted` 跳过热路径 O(N) 字节级索引复检；
  - 帧内计算蒙皮（`MegaGeometryWindVertices`）、簇实例化（`MegaGeometryInstantiateWindCLAS`）与 BLAS 构建（`MegaGeometryBuildWindBLAS`）严格按当帧 `active_poses` 裁剪，不对闲置容量槽做多余计算。
- **实测收益（Afterlight）**：`RayScene` CPU/录制 P95 从 **27.66 ms 降至 8.06 ms**，第 12 帧从 **27.66 ms 降至 6.08 ms**，`RayTracing` 分配数减少 **48.6%**，RT 显存降低 **71.5 MiB**。

## 切换光照、阴影、粒子和 PCG

在仓库根目录运行 `.\target\release\citadel-studio.exe --help` 查看全部[启动参数](../apps/citadel-studio/src/cli.rs)。硬件不可用或无消费者时，实际运行分支请以[光照执行图](lighting/passes.md)与导出的 `systems.html` 为准。

| 想改变的部分 | 启动参数 | 如何解释结果 |
| --- | --- | --- |
| [局部光](lighting/direct.md) | `--direct mega / mega-full / clustered` | 默认共享代表、逐像素独立抽样、枚举格内灯 |
| [选灯和复用](lighting/sampling.md) | `--light-samples 1 / 2 / 4`，`--reflection-resampling on / off` | 前者控制每包样本数，后者控制反射额外重采样 |
| [投影](lighting/shadows.md) | `--shadows auto / mega / vsm / off`，`--local-shadows auto / mega / contact / off` | `auto`/`mega` 启用光追主光时 `VsmShadowState` 零分配；`off` 同时关闭局部投影 |
| [次级求交](lighting/hit-lighting.md) | `--rays auto / hardware / mega / screen`，`--ray-wind near / static` | 硬件可用时优先硬件求交；`ray-wind near` 启用近距共享风动模板 |
| 间接漫反射 | `--gi gi12 / irradiance / ibl`，`--radiance-cache auto / world / directional / off` | 默认 GI12 屏幕探针，可选硬件辐照度场或 IBL |
| [反射](lighting/reflection.md)与[透射](lighting/transmission.md) | `--reflections hybrid / screen / off`，`--transmission hybrid / screen / off`，`--reflection-cache shared / request / off` | 混合模式结合屏幕与硬件表面求交；反射默认共享已有缓存 |
| [重建](lighting/reconstruction.md) | `--denoise temporal / off / rr`，`--aa taa / dlaa / dlss`，`--dlss-quality quality / balanced / performance / ultra-performance` | 默认分信号降噪 + 原生 TAA；`--features dlss` 编译后可启用 NGX |
| [相机](lighting/output.md) | `--exposure auto`、`--exposure fixed 0` 或 `--exposure physical 4 0.01 100` | 算法对照时建议锁定固定增益 |
| [可选效果](modules/render-effects.md) | `--clouds clear / scene / overcast`，`--fog off / scene`，`--particles off / snow / fireflies`，`--pcg off / grid / scatter` | 控制体积云、Froxel 体积雾、程序化粒子与 GPU 散点 |

## 增加或替换渲染系统

[EngineConfig.pipeline](../crates/engine-runtime/src/runtime.rs#L48) 接收图工厂，可从[默认组合](../crates/engine-runtime/src/render_systems.rs#L6)出发：

1. **选择边界**：[replace](../crates/engine-render-core/src/systems.rs#L275) 替换已有功能节点并继承其前后置约束；引入新中间产物时使用 [add](../crates/engine-render-core/src/systems.rs#L264) 注册在 `BindTargets` 与 `FrameOutput` 之间，确保图无环且存在 `Ldr` 生产者。
2. **自带着色器、管线与状态**：在新功能包中配置 `build-dependencies = engine-shader-build`，在本地 `build.rs` 调用 `compile_crate_shaders`（自动同步 [layout.rs](../crates/engine-render-core/src/layout.rs) 常量至 `engine_layout.slang`）；运行期经 `env.gpu_scene.pipeline_registry` 编译管线并将状态缓存至 `env.gpu_scene.features`（`FeatureStorage`）。
3. **声明需求与瞬态图像**：在 `request_resources` 中累加本帧所需光追与缓存服务；如需新瞬态颜色靶，在图构建期调用 `graph.declare_transient_image(TransientImageDesc)`，由 RDG 动态 1D 区间装箱自动管理其显存别名与寿命。
4. **登记具体访问并验证**：`record` 中向 `GpuSystemGraph` 完整申报所有图像子资源、缓冲及 BDA 读写访问；同机位导出开/关两份系统图核对裁剪、队列与历史有效性。详见[系统图指南](system-graphs.md)。

## 查看某个 Pass 跑在哪个队列

交互模式打开 **GPU Passes**，用 **Freeze** 固定样本、按队列筛选或点击 **Show order** 回到提交顺序。批量分析时按以下顺序采集系统图、隔离计时、重叠计时与无计时纯吞吐：

```powershell
$studio = '.\target\release\citadel-studio.exe'
$view = @('--scene','afterlight','--hour','20.65','--npcs','48','--particles','off','--shadows','vsm')
New-Item -ItemType Directory -Force -Path target/measurements
& $studio @view --system-graphs target/measurements/vsm --graph-frame 24
& $studio @view --benchmark 360 --gpu-profile target/measurements/isolated.csv
& $studio @view --benchmark 360 --gpu-profile target/measurements/overlap.csv --gpu-overlap
& $studio @view --benchmark 360
Import-Csv target/measurements/isolated.csv |
    Where-Object { $_.pass -eq 'ShadowCullClipmapsAndHorizon' } |
    Select-Object -First 5 frame,queue,family,queue_index,batch,wait_batches,gpu_ms
```

[逐帧报告](../apps/citadel-studio/src/gpu_report.rs#L78)将硬件队列与命令类型解耦（计算 Pass 也可运行在图形队列）：
- 按 `frame`、`pass`、`occurrence` 与 `pass_index` 定位具体执行项；
- `queue`、`family`、`queue_index` 与 `batch`、`wait_batches` 标识队列归属与时间线等待关系；
- 跨队列区间可真实重叠，切勿直接求和 `gpu_ms` 作为整帧时长；比较改动吞吐需使用不带计时与 CSV 的[基准](../apps/citadel-studio/src/benchmark.rs)。

## 定位闪烁

整栋楼或整片树同时跳变先查[区块与表示](streaming.md)；轮廓断裂查两阶段 Hi-Z 恢复与 NDAG 几何页；轮廓稳定而表面跳动查 SVT 层级、法线变换与运动向量；仅在阴影里闪烁查[render-shadow](modules/render-shadow.md)重试与风动 BLAS 边界；其余亮线或底色抖动按[固定镜头验证](lighting/validation.md)逐项隔离选灯、反弹、反射、历史与曝光。
