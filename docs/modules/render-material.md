# render-material · 材质分桶、纹理反馈与运动向量

[运行手册索引](../modules.md) · [包清单](../../crates/render-material/Cargo.toml) · [系统图](../system-graphs.md) · [Afterlight 验证](../afterlight.md)

## 输入与输出

`add_material_systems` 注册的 `MaterialStage` 系统消费最终可见性、网格和材质表、相机矩阵以及蒙皮区间。输出 G-buffer、运动向量和 SVT 请求，供光照、GI 和 TAA 使用。

## 执行顺序

1. 开始时清理材质计数和本帧纹理反馈。`MaterialBinCountPass` 按可见像素统计着色模型，避免每个模型重复扫描全部像素。
2. `MaterialBinReservePass` 为各桶分配连续范围并准备间接分派，`MaterialBinScatterPass` 将像素映射到目标范围。桶容量、偏移和分派参数需要使用相同的布局约定。
3. PBR、Toon、Foliage、Water、Emitter 和 Terrain 分别执行对应着色入口。按可见三角形恢复属性，采样已驻留纹理页，记录缺页并写出表面参数。
4. 重建上一帧顶点时使用上一帧模型和对应蒙皮切片。骨骼历史必须包含角色、挂接部件与风场。相机原点发生变化时两帧变换都要使用本帧参考系，历史失效交给时间滤波处理。

## 表面、材质程序和绑定

[图编译器](../../crates/engine-assets/src/material_graph.rs)验证引用，折叠常量并移除不可达节点。实例参数、共享程序和带用途的虚拟纹理引用分开更新。[程序池](../../crates/engine-render-core/src/gpu_scene/programs.rs)复用相同字节码。[表面池](../../crates/engine-render-core/src/gpu_scene/surfaces.rs)保留稳定槽号、处理更换和版本递增。只做覆盖测试时使用更短的依赖集合。

纹理、材质图、法线和层参数在[表面求值](../../shaders/material_eval.slang)中汇合。光栅使用像素微分，二次射线按锥宽估计过滤级别。没有细页时读取已有祖先。光栅每个有效像素另存 32 位表面键，低 10 位标识材质，另外两个 11 位字段编码切线。天空不读取这个键。

透射、涂层、各向异性和 IOR 与吸收系数保存在 [GpuMaterial](../../crates/engine-render-core/src/snapshot.rs) 中。厚度以米、吸收系数以每米为单位。金属度会压低透过率。制作玻璃时使用介质表面，薄窗和实心容器分别设置 `thin`。程序示例见[材质图和光学层](../rendering-progress.md)。

## 超分辨率下的纹理梯度

[MaterialResolvePush](../../crates/render-material/src/lib.rs) 为两个屏幕轴传入 `input / output`。例如 1280×720 到 1920×1080，主表面求值的 UV 和世界坐标导数各乘 2/3。这样普通小贴图的 `SampleGrad` 与 VT 页选择都能看到对应输出像素的纹理范围。原生尺寸两个系数均为 1。该操作不抵消 VT 驻留压力产生的正向 mip 偏置，不改变可见性、几何法线方差或离屏射线的采样半径。参见[重建接口](../reconstruction.md)。

## 4K 和单一材质

[渲染目标](../../crates/engine-render-core/src/gpu_scene/targets.rs)按内部宽高分配 `MatPixelList`。每个可见像素占一个 `u32`，高低各 16 位保存坐标。列表与 Vis64 和着色掩码同尺寸更新，通过 RDG 声明写入与读取。元数据和间接参数仍由在途帧槽持有。

以没有天空的 3840×2160 墙面为例，旧列表容纳 4,194,304 项，后续分桶会被截断。完整列表需要 8,294,400 项。即便只用一种材质，64 线程一组也要 129,600 组，已经超过单维保证的 65,535 组。[预留阶段](../../shaders/material_bin_reserve.slang)发出 64,800 × 2 组并写入行宽，[求值阶段](../../shaders/material_resolve.slang)用 `(group.y × 行宽 + group.x) × 64 + lane` 定位像素，最后一行检查上界。

`cargo test --release --locked -p citadel-studio uhd_one_material -- --ignored --nocapture` 检查 Vis64 非空数、各桶计数和最后读回的红色像素。三项都应为 8,294,400。若某些机位在高分辨率出现大片发白或局部不着色，先检查这些数字，再分离 GI、反射与曝光。

## 植被表面

[材质解析](../../shaders/material_resolve.slang)对三角形与体素采用相同的色板和 AO 语义，未贴图的 PBR 表面不会仅因切入体素就额外压暗。[直接光](../../shaders/lighting_direct.slang)对 Foliage 材质统一使用双面 SGGX。三角形的几何展宽参数取 0，体素使用烘焙出的法线分布宽度。树干仍由 PBR 着色。检查交接时，先固定相机、风、曝光和页驻留，再分别看可见掩码、法线和光照，见[树木和聚合切换实验](../afterlight.md#切换连续性)。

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

每个 `ShadingModel` 通过明确的匹配选择计算管线。分类桶和间接命令仍以材质模型编号寻址。调整编号时需要同步检查着色器和命令偏移。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-assets](engine-assets.md)、[engine-render-core](engine-render-core.md) |
| 上层使用者 | [engine-runtime](engine-runtime.md) |

[lib.rs](../../crates/render-material/src/lib.rs)

## 排查和验证

法线或色彩异常时检查贴图色彩空间、材质模型编号与纹理句柄。拖影时先核对运动方向、抖动和前一姿态有效性，再调整时域滤波。

运行 `skin_motion_reprojects_into_previous_jittered_frame_after_rebase`。检查基准里的 PixelBins、纹理反馈和各个 `MaterialShadeBin` 的活动帧。零像素材质可以没有有效分派。

```powershell
cargo check --locked -p render-material
cargo test --locked -p engine-render-core
cargo run --release --locked -p citadel-studio -- --scene afterlight --benchmark 120 --gpu-profile target/render-material.csv --gpu-overlap
```
