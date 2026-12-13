# render-material · 材质分桶、纹理反馈与运动向量

[运行手册索引](../modules.md) · [包清单](../../crates/render-material/Cargo.toml) · [系统图](../system-graphs.md) · [双 ECS 验证](../dual-ecs-benchmark.md)

## 输入与输出

`add_material_systems` 注册的 `MaterialStage` 系统消费最终可见性、网格和材质表、相机矩阵以及蒙皮区间。输出 G-buffer、运动向量和 SVT 请求，供光照、GI 和 TAA 使用。

## 执行顺序

1. 开始时清理材质计数和本帧纹理反馈。`MaterialBinCountPass` 按可见像素统计着色模型，避免每个模型重复扫描全部像素。
2. `MaterialBinReservePass` 为各桶分配连续范围并准备间接分派，`MaterialBinScatterPass` 将像素映射到目标范围。桶容量、偏移和分派参数需要使用相同的布局约定。
3. PBR、Toon、Foliage、Water、Emitter 和 Terrain 分别执行对应着色入口。按可见三角形恢复属性，采样已驻留纹理页，记录缺页并写出表面参数。
4. 重建上一帧顶点时使用上一帧模型和对应蒙皮切片。骨骼历史必须包含角色、挂接部件与风场。相机原点发生变化时两帧变换都要使用本帧参考系，历史失效交给时间滤波处理。

## 植被表面

[材质解析](../../shaders/material_resolve.slang)对三角形与体素采用相同的色板和 AO 语义，未贴图的 PBR 表面不会仅因切入体素就额外压暗。[直接光](../../shaders/lighting_direct.slang)对 Foliage 材质统一使用双面 SGGX。三角形的几何展宽参数取 0，体素使用烘焙出的法线分布宽度。树干仍由 PBR 着色。检查交接时，先固定相机、风、曝光和页驻留，再分别看可见掩码、法线和光照，见[树木切换对照](scene-greenreach.md#树木切换对照)。

## 绑定和着色的分工

`Clear`、`Count`、`Reserve`、`Scatter` 和六个 `Shade(ShadingModel)` 由图独立排序。每个模型读取自己的间接分派参数，写共享的表面目标和反馈。绑定替换在上游 `SurfacePool` 处理，材质系统直接使用当前表槽。增加着色模型需同时检查枚举、分桶大小、分派偏移、着色器编译目标及记录系统，改变已有纹理时可直接替换[共享纹理集](../rendering.md#共享材质和贴图)。

## 从一个可见像素还原材质

[计数](../../shaders/material_bin_count.slang)先按可见性记录定位实例和着色模型。预留后，每个桶占一段连续索引。[散布](../../shaders/material_bin_scatter.slang)把像素写入对应范围，着色入口从列表取像素。出现大批量场景中零散错色时，先核对计数阶段与解析阶段使用同一套 [Vis64 解码](engine-render-core.md#大批量传统网格的可见性)，再排查纹理内容。

| 可见性来源 | 恢复表面 | 上一帧位置的关键输入 |
| --- | --- | --- |
| 普通三角形或分页三角簇 | 顶点属性与透视校正重心坐标 | 上次显示的实例变换。蒙皮需取对应的旧骨骼矩阵 |
| 组合件 | 实例、部件和该部件的局部变换 | 父骨骼和前一部件变换 |
| 体素砖 | 砖内占用位、单元序号、打包法线和 UV | 命中点反算到局部坐标，应用前一帧对应变换 |

运动数据保留无抖动位移，GI 和 TAA 各自处理历史采样位置。姿态来源变化、首次出现或历史中断时必须允许下游拒绝旧结果。调试蒙皮拖尾时同时固定相机和角色根位置，只让骨骼运动，随后反过来冻结骨骼、移动相机。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[lib.rs](../../crates/render-material/src/lib.rs)

## 排查和验证

法线或色彩异常时检查贴图色彩空间、材质模型编号与纹理句柄。拖影时先核对运动方向、抖动和前一姿态有效性，再调整时域滤波。

运行 `skin_motion_reprojects_into_previous_jittered_frame_after_rebase`。检查基准里的 PixelBins、纹理反馈和各个 `MaterialShadeBin` 的活动帧。零像素材质可以没有有效分派。

```powershell
cargo check --locked -p render-material
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene highpass --benchmark 120 --gpu-profile target/render-material.csv --gpu-overlap
```
