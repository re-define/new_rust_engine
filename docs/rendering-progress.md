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
