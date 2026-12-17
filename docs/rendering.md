# 渲染架构与 GPU 执行

[项目首页](../README.md) · [模块索引](modules.md) · [系统图](system-graphs.md) · [光照手册](lighting/README.md) · [差异总览](lighting/comparison.md) · [运行指南](operations.md)

假设一块湿地砖刚随街区加载，雨后表面映着霓虹。World 只需发布它的放置、几何和材质绑定。渲染器把这些信息组织成实例表，决定该画哪些三角形、哪些表面需要投影、能沿哪些方向找到光，最后把一张有运动历史的 HDR 图交给相机。本文跟踪数据的所有者和执行边界。想沿着一束光学习算法，从[光如何传递](lighting/transport.md)开始。

## 一帧如何到达 GPU

```mermaid
flowchart TD
    W["World 提取快照"] --> S["解析几何、材质、骨骼与灯"]
    S --> I["同步实例，收集各系统需求"]
    I --> V["相机、场景表、几何与纹理上传"]
    R["已完成帧的页面反馈"] --> V
    I --> A["按需准备光追场景"]
    V --> G["可见性、材质和运动"]
    G --> H["主光投影、天空、遮蔽和光网格"]
    A --> H
    H --> L["直接光、间接光与信号重建"]
    A --> L
    L --> F["反射、透射、大气和粒子"]
    F --> P["图像重建、曝光和显示"]
    P --> O["呈现或离屏读回"]
    G --> Q["页面反馈，等本帧完成后回收"]
```

这张图省略了可选分支。箭头表示需要什么数据。每帧先生成工作描述，再编译和提交，图上前后两项若没有数据依赖，就可能重叠。

### 从世界到帧槽

1. [ExtractionCache](../crates/engine-render-core/src/snapshot/extract.rs#L76)用世界身份、变更游标和资产修订更新投影。静态页能共享只读列，动态对象携带本帧的状态。场景下一步可以继续模拟，已交付的快照仍有自己的生命周期。
2. [RenderScene](../crates/engine-render-core/src/snapshot.rs#L465)把不同来源整理成可按列读取的批次。[渲染线程](../crates/engine-runtime/src/render_thread.rs)取得可以复用的帧槽。[帧系统](../crates/engine-render-core/src/systems.rs#L335)先处理上一次使用此槽的反馈、资产和资源池变更，再同步蒙皮、灯和实例。读取反馈要用实际来源帧号，不能假定它恰好比相机早一帧。
3. [汇总需求](../crates/engine-render-core/src/systems.rs#L351)发生在实例和材质更新之后。此时才能知道场景有没有透射表面、哪些光线后端和缓存真的有使用者。结果决定相机标志、世界网格、光追场景和可选历史。[装配与执行](lighting/frame.md)专门说明这一轮协商。
4. `BindTargets` 建立黑板和目标。各功能通过[RenderSystem](../crates/engine-render-core/src/context.rs#L323)登记本帧图像、缓冲、加速结构和指令。`FrameOutput` 保留需要显示、回读或跨帧使用的结果。
5. [GPU 图编译](../crates/engine-render-core/src/rdg.rs#L754)追踪读写和图像子资源，裁去没有消费者也没有外部作用的工作，安排临时空间复用、屏障和队列批次。[Vulkan RHI](../crates/engine-rhi-vulkan/src/rhi_thread.rs)负责录制、提交与呈现或读回。时间线完成后才能回收资源。帧槽和分配细节见[内存布局](memory-layout.md)。

### 从实例表到可见像素

[实体实例](../crates/engine-render-core/src/gpu_scene/instances.rs#L33)先为仍在密集区间内的旧实例保留位置，再用新项和需要挪动的旧项填空。[静态块](../crates/engine-render-core/src/gpu_scene/blocks.rs#L213)管理另一段连续范围，保留可复用的页区间。原始页与聚合页按表示选择发布，预热页不应同时贡献绘制。一个 GPU 槽可以换主人，同一投射体也可以换槽。运动与阴影缓存要依据稳定身份和内容修订。

[几何调度](../crates/render-geometry/src/schedule.rs#L23)让普通索引网格与簇几何共享最终可见性。前者可按批次绘制，后者从层级根展开，依据投影误差和可用页选择三角簇或体素砖。早期使用旧深度保守延后可能被挡的实例、子树或簇。本帧建立中间深度金字塔后再检查这些项，避免刚从遮挡后露出的物体少画一帧。具体判断见[NDAG 剔除](ndag-culling.md)。

硬件与计算光栅写入同一份 `Vis64`，其中含反向深度和图元身份。[材质系统](modules/render-material.md)把有效像素按着色类别分组，恢复前后帧的同一个表面点，输出材质、法线、运动和纹理反馈。[光照](modules/render-lighting.md)随后才能区分湿砖、普通石材和发光门框。

## 几何包围体与运动连续性

[局部包围体池](../crates/engine-render-core/src/snapshot/extract/geometry.rs#L122)按网格或装配资产共享局部球，实例只需按槽取得并变换。装配件还要跟踪子网格重载。包围体太小会造成几何误剔除，法线变换错则会让轮廓稳定的表面突然变亮，两者要分开查。

* 非均匀缩放下，法线需要逆转置方向。镜像变换还涉及朝向和绕序。[普通网格与聚合切换](../apps/citadel-studio/src/capture/tests/blocks.rs#L151)专门验证受光方向能否保持。
* [蒙皮](../shaders/skinning.slang)需要在主视图和投影几何中使用一致的权重与调色板，未加权点保留原位置。[材质运动](lighting/surface.md)还要拿到前一次显示的骨骼和部件姿态。只记录实体根变换无法跟住手指。
* 同一 ID 下的几何重载也可能改变顶点对应关系。应让受影响的行拒绝旧运动，保留邻近未变物体的历史。世界切换或变更记录不完整时，可重建投影并主动拒绝旧值。

## 共享材质和贴图

实体通过 `MaterialComponent` 选基础表面，通过参数和纹理覆盖选变体。只换实例颜色可用 `TintComponent`。相同的[材质键](../crates/engine-assets/src/material.rs#L8)可以复用程序和表槽，纹理还按用途区分。下面让已有基础材质的地砖共用一套湿润参数和颜色贴图。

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

`Inherit` 沿用基础槽，`Clear` 去掉绑定，`Bind` 显式换图。[在原 ID 下替换](../crates/engine-assets/src/registry.rs#L127)会让所有共享者观察到修订。若只想改变几块砖，让它们引用另一套 ID。[表面池](../crates/engine-render-core/src/gpu_scene/surfaces.rs#L29)保留正在使用的槽，并跟踪旧纹理引用何时可以释放。绑定表满和纹理细页暂未驻留是两种故障，后者仍可从祖先页采样。

[执行桶](modules/render-material.md)和着色模型有不同的职责。六种模型里常用 PBR 和扩展 PBR 分开派发，仍输出同一个模型。判断硬件光追能否使用专用求值时还要检查离屏绑定。[三模块对照](geometry-material-texture.md)以细格栅说明为什么轮廓、采样足迹和发光材质需要一起诊断。

## 三类页分别跟踪什么

| 资源 | 谁发请求 | 细节没准备好时 | 何时需要重做 |
| --- | --- | --- | --- |
| [几何 DAG](../crates/engine-render-core/src/geometry_streaming.rs) | 主视图和阴影视图共用几何页池 | 由已驻留父级保持完整覆盖 | 按 NDAG 目录独立解码，细页与父依赖齐备后发布 |
| [虚拟纹理](../crates/engine-render-core/src/virtual_texture.rs) | 着色器按纹理、层级、瓦片反馈 | 查已驻留的较粗层 | 后台按 VTEX 目录读块、核对代次，上传后更新映射 |
| [虚拟阴影图](modules/render-shadow.md) | 接收面请求光空间深度 | 边界混合并按可用性回退远图 | 光投影改变、受影响的投射体变化或缺页 |

前两者复用[预算、反馈与淘汰工具](../crates/engine-render-core/src/paging.rs)，保留各自的依赖和回收条件。阴影深度由 GPU 重新生成。移动屋檐可以让阴影页失效，即使网格和所有贴图都仍驻留。世界分区还独立控制哪些实例存在、哪些表示可用，详见[流式加载](streaming.md)。

## 切换光照、阴影、粒子和 PCG

从项目根目录运行 `.\target\release\citadel-studio.exe --help` 可查看[启动参数](../apps/citadel-studio/src/cli.rs)。下列开关按要验证的问题分组，硬件不可用或系统没有消费者时，实际运行的分支需要看[执行图](lighting/passes.md)。

| 想改变的部分 | 启动参数 | 如何解释结果 |
| --- | --- | --- |
| [局部光](lighting/direct.md) | `--direct mega / mega-full / clustered` | 默认共享代表、逐像素独立抽样、枚举格内灯。枚举仍可能有面积阴影噪声 |
| [选灯和复用](lighting/sampling.md) | `--light-samples 1 / 2 / 4`，`--reflection-resampling on / off` | 前者控制每包样本数，后者只管反射额外的相位重采样。直接光和 GI 的历史策略各自内建 |
| [投影](lighting/shadows.md) | `--shadows auto / mega / vsm / off`，`--local-shadows auto / mega / contact / off` | 前者选择主光，设为 off 时连同局部投影一起关。局部灯没有单独的 VSM |
| [次级求交](lighting/hit-lighting.md) | `--rays auto / hardware / mega / screen`，`--ray-wind near / static` | 硬件可用时默认先硬件。mega 允许先试屏幕。此处不控制主光投影 |
| 间接漫反射 | `--gi gi12 / irradiance / ibl`，`--radiance-cache auto / world / directional / off` | 默认屏幕探针，可选硬件辐照度场或环境近似。第二组参数决定按需开放哪些共享空间缓存，场本身有独立页池 |
| [反射](lighting/reflection.md)与[透射](lighting/transmission.md) | `--reflections hybrid / screen / off`，`--transmission hybrid / screen / off`，`--reflection-cache shared / request / off` | 默认混合模式使用允许的表面后端。反射默认借用已有缓存，也可独立请求或禁读 |
| [重建](lighting/reconstruction.md) | `--denoise temporal / off / rr`，`--aa taa / dlaa / dlss`，`--dlss-quality quality / balanced / performance / ultra-performance` | 默认分信号降噪和原生 TAA。RR 接管部分信号并输出重建图。组合限制见对应章节 |
| [相机](lighting/output.md) | `--exposure auto`、`--exposure fixed 0` 或 `--exposure physical 4 0.01 100` | 对比算法时固定增益。物理相机依次给光圈、快门秒数、ISO |
| [可选效果](modules/render-effects.md) | `--clouds clear / scene / overcast`，`--fog off / scene`，`--particles off / snow / fireflies`，`--pcg off / grid / scatter` | 云、体积雾、粒子和 GPU 生成点默认关闭。关掉点生成仍可有备用发射器，也不移除场景清单里的树 |

斜杠隔开可选值，一次只填一个。例如要看地砖在保留环境镜面时失去了哪些细节，执行 `--reflections off --exposure fixed 0`。同机位的完整对照见[光照手册](lighting/README.md)。

### 簇模板与阴影

[离线烘焙](../apps/citadel-studio/src/bake.rs#L23)会把几何和光追拓扑缓存放到 `assets/baked_dag`。[簇模板](../crates/engine-render-core/src/cluster_templates.rs#L188)的 `.rtpl` 文件包含可重复使用的局部索引和顶点重映射。读入时校验与网格是否匹配，失效可从源三角形重建。驱动使用的加速结构仍需在设备上建立。

[光追场景](../crates/engine-render-core/src/ray_scene.rs)按源网格和模板组织几何，与此刻光栅化的 DAG 细化程度分开。静态实例可共享 BLAS，刚性关节可用关节局部模板，混合权重表面需更新变形几何。静态块可以提前准备资源，只有本帧选中用于显示的表示才应发布相应实例。表面和阴影用不同实例掩码，因此不投影的灯箱仍可出现在倒影里。当前硬件路径依赖 NV 簇加速结构和光线查询等能力。模板生成、变形更新、TLAS 构建、实际求交要分别计时。

### 增加或替换系统

[EngineConfig.pipeline](../crates/engine-runtime/src/runtime.rs#L49)接收图工厂。可从[默认组合](../crates/engine-runtime/src/render_systems.rs#L5)开始。

1. **选择边界。** [replace](../crates/engine-render-core/src/systems.rs#L236)只换已有功能的执行对象，沿用该名称已有的逻辑读写。若要引入新的中间结果，用 [add](../crates/engine-render-core/src/systems.rs#L220) 注册生产者和消费者，保证在绑定目标之后、最终输出之前。验证图无环并保留 `Ldr` 生产者。
2. **声明需求。** 在 `request_resources` 中判断本帧配置和场景条件。框架会询问各功能，单靠后面的 `is_enabled` 无法撤回已申请的资源。若新增的是一个只读反射器，先决定它应该借用现有缓存还是主动申请生产。
3. **登记具体访问。** `record` 通过黑板传递信号，向 GPU 图登记每张图的范围、每个缓冲和加速结构访问。用设备地址读材质也需要登记读依赖。临时空间复用必须在最后一次读取之后。对于新的共享布局，同步核对[Rust 布局](../crates/engine-render-core/src/layout.rs)与[着色器生成](../crates/engine-render-core/build.rs)。
4. **验证切换。** 同一机位导出启用和关闭两张图。检查生产者是否仍有消费者，后端是否按预期选择，旧格式历史是否被拒绝。[系统图指南](system-graphs.md)给出访问、裁剪和提交层次，[光照包](modules/render-lighting.md)列出下游需要的信号。

## 查看某个 Pass 跑在哪个队列

交互模式打开 **GPU Passes**，用 **Freeze** 固定样本，按队列筛选，**Show order** 回到执行顺序，**Resume** 继续刷新。批量观察时，先固定场景和后端，分别导出图、测归属、保留重叠测量，再关闭分析器测吞吐。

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

[逐帧报告](../apps/citadel-studio/src/gpu_report.rs#L87)把执行队列与指令类型分开。一个计算调度也可以跑在图形队列。

* 按 `frame`、`pass` 和 `occurrence` 找到工作，再看 `pass_index`。同名工作可能在同一帧出现多次。
* `queue`、`family` 和 `queue_index` 标识队列。`batch`、`wait_batches` 说明批次与等待。命令排在不同队列不等于一定同时执行。
* `queue_start_ms` 是该队列里的相对位置，`gpu_ms` 为测得区间。时间戳无效的空项不能算作零。跨队列区间可能重叠，不能直接求和得到帧时长。
* [计时器](../crates/engine-rhi-vulkan/src/profiler.rs)的隔离模式会增加测量边界同步以帮助归因。重叠模式更接近正常提交。比较改动对用户帧率的影响，还需同配置、不带计时的[基准](../apps/citadel-studio/src/benchmark.rs)。

## 定位闪烁

整栋楼或整片树一起变，先查[区块和表示](streaming.md)。轮廓断裂查深度恢复与几何页。轮廓稳定而材质变，查纹理层、法线和运动。只在影子里出现异常，再看[重试和最终丢弃](modules/render-shadow.md)。对 `--flicker-audit` 的峰值三帧检查 `geometry` 和 `view_depth_m`，先排除格栅和灯芯这样的交替命中。若只剩亮线或底色在抖，按[复现与定位](lighting/validation.md)逐项隔离选灯、反弹、反射、历史与曝光。
