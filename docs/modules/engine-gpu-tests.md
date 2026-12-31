# `engine-gpu-tests` — 真机测试夹具与图形回归

- **Crate 路径**　[`crates/engine-gpu-tests`](../../crates/engine-gpu-tests/Cargo.toml)
- **实现入口**　[tests/gpu_suite.rs](../../crates/engine-gpu-tests/tests/gpu_suite.rs) · [tests/gpu_suite/packages.rs](../../crates/engine-gpu-tests/tests/gpu_suite/packages.rs) · [tests/light_grid.rs](../../crates/engine-gpu-tests/tests/light_grid.rs)

## 职责与边界

这个包只承载需要真实 GPU 和窗口能力的集成测试。纯逻辑留在对应 CPU 包。运行时与场景属于测试依赖，生产代码不引用这个包。

- **编译特性**　`dlss = ["render-ngx/sdk"]`

- **依赖边界**　生产 `[dependencies]` 为空，端到端测试依赖（运行时、渲染核心、Vulkan RHI、评测框架、`scene-afterlight` 与 `scene-meadow`）集中于 `[dev-dependencies]`，且无其他包反向依赖本包（详见 [契约与接口](../contracts-and-interfaces.md)）。

## 数据流与生命周期

[DLSS 交换链夹具](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction/present.rs)由隐藏窗口的创建线程准备表面并处理消息。游戏线程消费 `PreparedSurface`，检查完整输出尺寸和读回字节数，八帧评价结束后先释放运行时，再通知关窗并完成资源校验。该用例覆盖图像交付，不代表前台键鼠验收。

场景取景、初始流送覆盖和 TAA 抖动通过 `engine_runtime::camera` 使用[共享实现](../../crates/engine-sim/src/camera/view.rs)。保留独立合成夹具，避免为了相机工具额外加载完整游戏。

建立满足用例的最小场景，固定视口和时钟，提交目标帧并按帧号读取结果。多阶段用例共用设备，阶段间恢复配置、清理临时实体并按需切镜。最后核对资源释放。

[共享颜色读回检查](../../crates/engine-gpu-tests/tests/gpu_suite.rs)在预热取样、日间 VSM、市场湿地、无 TAA 的 GI 历史、反射条纹、HUD 与重构用例中逐个核对所需的同步样本。回执须为本次新交付，生产帧号与仿真一致，显示尺寸和 RGBA8 字节数完整。不能因缺少一个样本跳过该帧，再用固定分母计算差分。GPU 计数器另按槽位退休，分析时应看 `feedback_frame_id`，详见[评测窗口](engine-harness.md#对照实验与队列验收queuecheck)。

[光学夹具](../../crates/engine-gpu-tests/tests/gpu_suite/optics.rs)把 `ResourceValidation` 句柄保留到运行时和设备销毁后。共用的 `finish_fixture` 先排空工作再释放引擎，要求至少一次受校验的提交，并调用 [`finish`](../../crates/engine-rhi-vulkan/src/validation.rs) 检查资源错误和未释放对象。重构初始化失败与录制失败的两次冷启动分开检查。交换链测试还须在释放引擎后通知窗口线程关窗。

反射条纹在 48 帧预热后保留 16 帧的 148×68 测区，原生重构在 32 帧预热后逐帧确认边缘两侧对比度，只保留中心采样点的 16 组 RGBA。两者沿用同一个 [亮度反转算法](../../crates/engine-harness/src/capture/audit.rs)，保留原测区内每个像素、采样帧和判定门槛，完整帧在本次检查后即可释放。

[间接资源断言](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph/contracts.rs)在已编译的帧图上核对每条实际执行路径。VSM 按剔除与光栅方式读取网格和装配表，`GiProjectBrdf` 读取世界光网格，远场 GI 和缓存传播读取可见性帧数据。混合反射着色与透射写入命中页位图及反馈计数，纯屏幕路径不写命中页。最终回读节点必须以该位图为源。

### 共享夹具与运行条件

`engine-gpu-tests` 集中承载需 Vulkan 设备的端到端回归测试，包含两个集成测试入口：[`tests/light_grid.rs`](../../crates/engine-gpu-tests/tests/light_grid.rs) 与 [`tests/gpu_suite.rs`](../../crates/engine-gpu-tests/tests/gpu_suite.rs)。`cargo test --workspace` 校验全套测试编译，实际真机执行须显式传入 `--ignored` 并串行运行（`--test-threads=1`）。共享引导器 [`tests/gpu_suite/packages.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/packages.rs)（`StudioRun::load_offscreen` / `StudioRun::load_with`）统一装配离屏与 Win32 交换链运行时，注入重构工厂、资源验证器与时钟。

#### 关键不变量与合成夹具约束

- **大世界烘焙与回读**　`afterlight_world.rs` 使用 128 m 分区的 374 个源区块核对烘焙前后已登记区块的坐标、文件长度与世界边界，验证街灯卸载与回访（出生点管灯含投影与补光灯，回访逐灯核对位置与投影标志）。临时包写入 `target/tmp/gpu-cells-*`，GPU 排空与引擎释放后显式清理。
- **宽实例与宽索引打包**　`blocks.rs` 独立构造 $128 \times 72$ 个传统可见网格核对 `VisBuffer64` 9,216 个不重叠实例编号（跨过 8,192 边界），Afterlight 天际线另覆盖混合簇负载。`ndag/synthetic.rs` 对 `TRADITIONAL_MESH` 插入含 `1 << VIS_INDEXED_PRIM_BITS` 退化三角形的前缀段，回读核对实例分段槽、段内图元编号与材质颜色。
- **满载光源与 HLOD 连续性**　`optics/lights/dense.rs` 使用 `DirectMode::Mega` 验证 `MAX_LIGHTS` 个重叠点光源零丢弃且首尾单灯亮度一致，`Clustered` 独立核对单灯能量。`continuity.rs` 在 6 个固定机位用同目录重装选择索引往返切换 HLOD（分别开关局部阴影，安装出错直接中断），要求切换前两帧 RGB 最大通道差 $> 8$ 与 $> 22$ 级的像素数分别 $< 64$ 与 $< 16$，并验证首帧 `flush_gpu` 仅推进一次 HLOD 驻留版本且空队列再排空不变。

## 修改与扩展

加入光学或材质回归时先在合成几何上保留可复现失败条件。涉及流送、人群、远景交接和大世界阴影时再引入整场景。给断言附带机位、信号名和测量值。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu`。

确认实际运行了目标用例，普通工作区测试会跳过标为忽略的真机项。检查校验报告和关键帧，区分缺少设备、SDK 或资产与结果超出阈值。

### 真机测试套件覆盖总览

| 测试模块 | 核对不变量 |
| :--- | :--- |
| [Froxel 光源网格](../../crates/engine-gpu-tests/tests/light_grid.rs) | 单级与分层列表逐格、逐序对照。[末位光源](../../crates/engine-gpu-tests/tests/gpu_suite/blocks.rs)在满载时验证 MegaLights 与 Clustered，后者再跨越 1,024 及打包边界，逐帧与单灯像素比较。 |
| [显存、阴影与表面热切](../../crates/engine-gpu-tests/tests/gpu_suite/memory_and_shadows.rs)（[`shadows.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/memory_and_shadows/shadows.rs)、[`surfaces.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/memory_and_shadows/surfaces.rs)） | 页池按需增长（`MemoryClass::GeometryPool` 与 `geom_pool_bytes()` 一致）；1 B 诊断阈值下流送仍推进；641×359 可见性回读增删分配恢复原账本；VSM 重试/静态缓存、无 TAA GI 历史、热切表面、N−2 帧反馈、30 帧堆采样、检查器订阅、排空后零残留与两帧时间线甘特图回收。 |
| [大世界与静态块](../../crates/engine-gpu-tests/tests/gpu_suite/afterlight_world.rs)、[`blocks.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/blocks.rs)、[`continuity.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/continuity.rs) | 374 源区块烘焙回读、街灯卸载回访、高空爬升树块流送、9,216 传统可见实例编号与 6 机位 HLOD 切换连续性。 |
| [NDAG 流送与合成几何](../../crates/engine-gpu-tests/tests/gpu_suite/ndag.rs)（[`synthetic.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/ndag/synthetic.rs)） | `.ndag` v13 都市遍历审计、按需页流送、样本拒收、宽索引分段、透明裁剪、Morton 遮挡恢复与混合权重蒙皮包围盒。 |
| [行人足锁](../../crates/engine-gpu-tests/tests/gpu_suite/dispatch.rs) | 比较行走中完整着地锁定脚部的显示姿态与世界锚点，水平漂移须 $< 4\text{ mm}$。 |
| [光学基础、材质与过滤](../../crates/engine-gpu-tests/tests/gpu_suite/optics.rs)（[`materials.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/materials.rs)、[`filtering.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/filtering.rs)） | 轻量空天夹具（晴天/阴天/恢复晴天每通道误差 $\le 1$ 级）；冷自动/固定/物理曝光模式、解释型材质程序与光学透射层；屏幕空间材质分派与透明裁剪覆盖率。 |
| [白天市场 VSM](../../crates/engine-gpu-tests/tests/gpu_suite/optics/daylight.rs) | Afterlight 首机位（1280×720、13.5 时、晴天、关闭局部光阴影）依次启用、关闭、恢复 VSM，收敛后按 Rec.709 亮度（0–255）比较最终 RGBA8：两次启用均使亮度下降 $> 16$ 级的像素在右侧树冠 `[1088,1280)×[0,192)` 与路缘 `[1024,1280)×[480,640)` 占比分别 $> 60\%$ 与 $> 30\%$；前景路面 `[384,896)×[608,720)` 变化及各测区恢复误差均 $< 3$ 级。 |
| [全局光照](../../crates/engine-gpu-tests/tests/gpu_suite/optics/gi.rs) | Gi12 屏外发光反弹、运动历史汇聚、辐照度裁剪图与近场遮挡。 |
| [屏外反射与光追后端](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reflections.rs)、[`ray_fixture.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/ray_fixture.rs) | 屏外黑墙遮挡与红发光墙 Halton 抖动响应（中心 40×40 红通道均值高 $> 90$ 级，移除/恢复首帧误差 $< 6$ 级）；黑色非金属接收面混合反射比纯屏幕高 $> 60$ 级；风场反射覆盖 `Auto`、`KhrTlas`、`StandardKhr`（含 $> 22\text{ m}$ 与传统几何可见性，以及 `Auto` 热切 `StandardKhr` 上传前拒绝并可恢复）。 |
| [直接光、面光源遮挡与光照图依赖](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights.rs)（[`dense.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/dense.rs)、[`indirect.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/indirect.rs)、[`visibility.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/visibility.rs)、[`graph.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph.rs)、[`contracts.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph/contracts.rs)） | 球形面光源半影与遮挡；8 m 投影 `TubeArea` 灯带在金属高光面与哑光面分别验证中央 20% 与两端 80% 遮挡及 `Clustered`/`Mega` 能量一致；缓存层读写边（方向缓存与辐照度场仅在 `DecodeHits` 读 `DiffuseExitance`，禁用 `RawDirect` 替代）及 `assert_frame_reads` 对 `camera_buf`/`atmosphere_buf`/`vsm_frame_buf`/`vsm_wanted_buf`、两遍 Hi-Z 与条件 Pass 的声明校验。 |
| [市场湿地](../../crates/engine-gpu-tests/tests/gpu_suite/optics/market.rs) | 固定时钟、交互时钟与反射重采样场景各采 224 帧：近处反射与邻砖蓝通道均值差 $> 15$，各区逐像素标准差均值 $< 1.45$，并核查反向突变与历史复用。 |
| [HUD 合成](../../crates/engine-gpu-tests/tests/gpu_suite/optics/hud.rs) | 空列表零录制；逐帧切换诊断层并保留提取器共享图元；321×185 输出核对 `DebugViewPass` 先于 `HudComposite`、字形位图与右下角透明混合。 |
| [草甸季节循环](../../crates/engine-gpu-tests/tests/gpu_suite/optics/seasons.rs) | 固定 640×360 机位、13.5 时与 24 Hz。跨过秋季、积雪和下一轮夏天，检查地表参数、前景颜色、两处过渡和下一轮恢复。取下方五分之一中间半幅，夏秋红绿差各保留至少 12 级方向裕量，覆雪后蓝通道比秋季高 70 级以上。中间采样离两端均超过 5 级，恢复后三通道与首轮相差各小于 12 级。基线见[验证记录](../validation.md)。 |
| [RVT 调色与动态雪](../../crates/engine-gpu-tests/tests/gpu_suite/optics/rvt.rs) | 非对称矩阵验证 RGB 行列方向、调色范围与首帧响应；贴花粗糙度确认图集命中；增雪时积雪材质连续变化且非积雪材质不变、无重烘；满雪脚印可见，且 `RvtRasterTile` 声明读取 `world_surface_buf`。 |
| [重构与 Win32 呈现](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction.rs)（[`present.rs`](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction/present.rs)） | 发光面/天空边界保留 RGB 线性过滤且按输入像素区分天空（不依赖外部重构 Alpha）；原生 TAA 边缘居中预热 32 帧后用 `oscillation` 检验 16 帧亮度反转及对比度；含 Win32 交换链呈现验证。 |

### 常用验证命令

```powershell
# 无 GPU 环境编译检查
cargo test -p engine-gpu-tests --no-run

# 串行执行全量 GPU 集成测试（含 light_grid 与 gpu_suite）
cargo test --release -p engine-gpu-tests -- --ignored --test-threads=1 --nocapture

# 独立验证渲染内核中 286 项 Slang 光学契约与 5 组 SVT 键打包
cargo test --release -p engine-render-core optical_shader_contracts -- --ignored --test-threads=1

# 定向子集示例（HUD/天气、日间 VSM、HLOD 连续性）
cargo test --release -p engine-gpu-tests --test gpu_suite -- --ignored --test-threads=1 post_hud_composes cloud_extinction
cargo test --release -p engine-gpu-tests --test gpu_suite afterlight_daylight_vsm -- --ignored --test-threads=1 --nocapture
cargo test --release -p engine-gpu-tests --test gpu_suite continuity -- --ignored --test-threads=1
```

完整套件覆盖 NV 簇、硬件光追与 Windows 交换链呈现（需可用桌面）。启用 `dlss` 特性的原生重构测试需 RTX 显卡、NGX SDK 与运行库（见 [render-ngx.md](render-ngx.md)）。[光学着色器入口](../../crates/engine-render-core/src/optics_tests.rs) 编译执行 [optical_contracts.slang](../../shaders/tests/optical_contracts.slang)；全量真机验收编排见 [自动化手册](../automation.md)。

### 关联文档

- 宿主与 CLI 入口：[citadel-studio.md](citadel-studio.md)
- 无头评测与画质门禁：[engine-harness.md](engine-harness.md)
- 自动化门禁与依赖边界：[../automation.md](../automation.md)、[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
