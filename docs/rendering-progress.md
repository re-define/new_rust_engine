# P0–P7 渲染实现与实测

[改造前的设计和验收方法](rendering-roadmap.md) · [渲染系统](rendering.md) · [复现测试](../CONTRIBUTING.md)

每节记录对应阶段的行为。后续阶段会继续调整算法和性能。基线取 `8164671` 的 Release，RTX 5070，Afterlight 1920×1080，20.65 时、48 名 NPC，关粒子，默认机位 1200 帧，单轮无插桩为 152.5 FPS。表中涉及屏幕颜色的数字均为 8 位显示值，不能用于推算物理能量。

## P0 · 光栅与射线的表面身份

[实例与加速结构](../crates/engine-render-core/src/ray_scene.rs) 在同一帧槽上传 TLAS 和[表面绑定](../crates/engine-render-core/src/ray_scene/surfaces.rs)。掩码位 0 代表能投射阴影，位 1 代表能被表面查询看见。24 位自定义实例号索引一条 16 字节记录，内容是批次地址、材质池槽号和实例染色。没有投影的物件也能反射或发光。聚合交替期间只取选定一侧的原始实例，预热只建几何。

[命中解码](../shaders/ray_surface.slang) 用 NV 簇号索引本次编译的完整模板表，再用簇内图元号取三个局部 8 位索引。不能把簇尾的 4 字节对齐填充当作三角形。每个顶点保留位置、八面体法线和 UV。混合蒙皮使用该帧变形后的位置及法线，刚性骨骼和组合件使用各自的实例变换。法线经逆转置变换，几何法线负责射线偏移。索引和静态位置与 BLAS 同寿命，动态数据在帧槽退役后复用。纹理和材质引用单独跟随材质池。

[共享表面](../shaders/surface.slang) 把基础属性、发光和湿润度计算集中。主视图仍写紧凑 GBuffer，GI 先尝试复用可见像素，离屏命中改读真实表面。P0 的离屏光照只包含发光和主光，纹理与局部光分别在 P1 和 P2 处理。

**对照实验。** [RHI 测试](../crates/engine-rhi-vulkan/src/test_ray.slang) 在两个簇中分别命中图元 0、1 和 0，核对实例 ID、重心坐标、未命中与独立阴影掩码。[离屏测试](../apps/citadel-studio/src/capture/tests/optics.rs) 在相机后方放置一面不投影的发光墙，前方为哑光白墙。后墙从红换成蓝，中央 40×40 区域均值从 (242, 8, 11) 变为 (17, 8, 242)。切到 IBL，两次都是 (5, 7, 10)。同一轮 641×359 同步验证通过。主轨道单轮 136.4 FPS，末帧光追分配 407.71 MiB，基线为 247.05 MiB。新增约 161 MiB 主要用于原始 CLAS 几何和属性。单轮性能仅供定位，最后统一复测。

```powershell
cargo test --locked -p engine-rhi-vulkan triangle_template_to_tlas -- --nocapture
cargo test --release --locked -p citadel-studio optics -- --ignored --test-threads=1 --nocapture
```

## P1 · 材质图、光学层和资源池

[表达式编译器](../crates/engine-assets/src/material_graph.rs) 接收四通道节点及输出索引。输入可以是初步着色后的基色、属性、发光、UV、原始颜色贴图、ORM、细节贴图、实例参数或覆盖率。运算包括常量、取通道、加、乘、混合和饱和。检查所有节点的环、下标和非有限值，折叠常量，再从输出追到实际需要的寄存器。最多 128 个源节点，每份程序最多 16 条去重后的指令。未绑定的输出保留原值。覆盖率仅使用 UV、覆盖率、参数和常量，这样几何阶段可以执行单独编译的子图。

下面的程序给基色乘实例参数。同一份程序可同时给青瓷和邮筒用。把 `parameter` 改为其他值不改变程序。场景写法见 [Blender 调色板](../scenes/afterlight/blender/surfaces.py) 和 [加载器](../scenes/afterlight/src/library.rs)。

```json
{
  "graph": {
    "nodes": [{"input": "base"}, {"input": "parameter"}, {"mul": [0, 1]}],
    "color": 2
  },
  "parameter": [0.91, 1.0, 0.96, 1.0],
  "optics": {"clearcoat": 0.5, "coat_roughness": 0.12}
}
```

[程序池](../crates/engine-render-core/src/gpu_scene/programs.rs) 按指令流内容共享不可变缓冲，引用归零后按时间线退役。`GpuMaterial` 从 128 变为 208 字节，新增两组光学系数、吸收、实例参数和程序地址等。`GpuCamera` 附加表面与可见帧地址。每个命中像素另写 32 位，低 10 位为本帧材质槽，剩余两组 11 位为各向异性切线。1080p 约 7.91 MiB。纯天空不得读取这一项。GPU 槽不能用作跨帧稳定身份。

[光栅与射线共用求值](../shaders/material_eval.slang)。光栅采用解析梯度，六类分桶通过编译期常量消除无关分支。射线通过距离、锥宽、表面倾角及三角形 UV 差估计足迹，读当前可用 mip，关闭二次命中反馈。图指令在[独立解释器](../shaders/material_ops.slang)运行，无图时跳过。CPU 可用 `SurfaceProgram::evaluate` 传入烘焙采样值。

[光学层](../shaders/bsdf.slang) 根据 IOR 算正入射反射率，IOR 1.5 对应 4%。点光、管光、主光等使用椭圆 GGX、清漆高光和底层的双程能量衰减，环境项为底层和清漆分别取预滤天空。矩形灯和圆盘沿用 LTC 近似。次表面散射使用归一化的局部包裹漫反射，薄片可接收背光。这两项不能模拟光在实体内部的任意距离扩散。窗和瓶子的折射背景在 P7 处理。

**对照实验。** 表达式单测覆盖坏引用、环、非法覆盖率、常量折叠、寄存器预算、参数与纹理混合。Vulkan 测试将颜色贴图与参数混合，CPU 算得发光 (0.25, 0.45, 1.5)。烘焙常量和实时程序显示均值同为 (118, 159, 224)。覆盖率清零后变为背景色 (14.5, 23.9, 51.5)。离屏墙换色测试继续通过。
