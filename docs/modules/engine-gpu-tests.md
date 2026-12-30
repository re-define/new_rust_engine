# `engine-gpu-tests` — 独立真机 GPU 集成与物理光学契约测试包

- **所属层级**：Layer 4 — 纯 CPU 仿真、运行时组装与工具链层（Standalone GPU Integration & Optical Contract Test Suite）
- **Crate 路径**：`crates/engine-gpu-tests`
- **编译特性**：`dlss = ["render-ngx/sdk"]`
- **工作区依赖**：**生产 `[dependencies]` 为空**（由本地测试 `module_boundaries.rs` 强制守护，且任何其他 Crate 严禁反向依赖 `engine-gpu-tests`）；所有真机端到端测试依赖集中于 `[dev-dependencies]`（`engine-core`、`engine-assets`、`engine-world`、`engine-mover`、`engine-uaf`、`engine-render-api`、`engine-render-core`、`engine-rhi-vulkan`、`engine-runtime`、`engine-harness`、`render-lighting`、`render-ngx`、`scene-afterlight`）。

---

## 1. 模块职责与架构价值

`engine-gpu-tests` 集中执行 Vulkan 端到端回归。宿主、离线评测器与渲染内核均无需依赖测试包。

1. **隔离真机依赖**。测试只在本包的 `[dev-dependencies]` 引入后端、运行时、场景及测试辅助库。`cargo test --workspace` 会编译这里的真机用例，实际执行需在对应硬件上显式指定 `--ignored`。
2. **真机端到端物理与几何不变量守护**：通过共享离线运行器 `tests/gpu_suite/packages.rs`（`StudioRun::load_offscreen` / `StudioRun::load_with`）统一引导离屏 `EngineRuntime`，覆盖显存压测、阴影一致性、MegaGeometry 光追/PTLAS、`.ndag` 流式连续性、SVT 像素采样、物理光学能量守恒、深度精度与 `Afterlight` 大世界模拟契约。

### 测试夹具与跨模块契约

- `packages::afterlight()` 使用仓库中的场景清单。离屏和 Win32 交换链测试都经 `StudioRun::load_with` 注入重构工厂、验证器和时钟。`dlss` 仅在有 NGX 运行库的机器启用。
- `afterlight_world.rs` 使用当前 128 m 分区的 374 个源区块，核对烘焙前后每个已登记区块的坐标、文件长度、世界空间边界，并验证街灯卸载与回访。出生点附近的管灯必须同时包含投影灯与补光灯，回访后逐灯核对位置和投影标志。临时包在 `target/tmp/gpu-cells-*` 下创建，GPU 排空和引擎释放后显式关闭临时目录。
- `blocks.rs` 独立构造 128 × 72 个传统可见网格，先核对 GPUScene 的实例总数，再从 VisBuffer64 读取 9,216 个不同的实例编号，防止编号在 8,192 处重叠。Afterlight 天际线另行覆盖以簇为主的混合几何负载。
- 宽索引测试给可烘焙 DAG 的网格显式指定 `TRADITIONAL_MESH`，在原始网格前插入一段或两段退化三角形。每段包含 `1 << VIS_INDEXED_PRIM_BITS` 个三角形，回读时同时核对实例分段槽、段内图元编号和两种材质的颜色。
- 满载 Froxel 测试显式使用 `DirectMode::Mega`，保证 `MAX_LIGHTS` 个重叠点光源都已上传且无丢弃。仅点亮最后一个或第一个光源时，中心像素亮度应相近且明显高于全暗基线。独立的 `Clustered` 测试逐帧核对不同灯数下的单灯能量。
- `continuity.rs` 在 6 个固定机位往返切换 HLOD，分别开启和关闭局部阴影。切换前两帧 RGB 最大通道差超过 8、22 级的像素数应分别小于 64、16。另在首个异步帧后显式调用 `flush_gpu`，核对 HLOD 驻留版本更新一次。空队列再次排空时版本保持不变。

### 真机结果的判读

| 测试 | 核对内容 |
| --- | --- |
| [显存与阴影](../../crates/engine-gpu-tests/tests/gpu_suite/memory_and_shadows.rs) | 页池按需增长，每帧核对 `MemoryClass::GeometryPool` 与 `geom_pool_bytes()` 容量一致。将诊断阈值设为 1 B 时，流送仍能推进。641×359 可见性回读增加一项分配，关闭后恢复原分配数量和字节数。另验 N−2 帧反馈、30 帧堆采样、检查器订阅及排空后的资源账本。时间线保持两帧，以核实异步回报上一帧的甘特条，关闭并排空后不再复制。 |
| [动画与移动](../../crates/engine-gpu-tests/tests/gpu_suite/dispatch.rs) | 对正在行走且完整着地锁定的脚比较显示姿态和世界锚点，水平漂移须小于 4 mm。纯 CPU 的混合图时钟与暂停/离线/单步时钟校验已迁至 `engine-sim`。 |
| [光学夹具](../../crates/engine-gpu-tests/tests/gpu_suite/optics.rs) | 空天受控光学夹具直接装配 Afterlight 同款大气与太阳/月亮方向光（免载 374 区块城市）。固定曝光下比较晴天、阴天、恢复晴天的接收面和太阳盘，恢复值每色通道与初值相差至多 1 级。 |
| [白天市场的 VSM 投影](../../crates/engine-gpu-tests/tests/gpu_suite/optics/daylight.rs) | Afterlight 首机位，1280×720、13.5 点、晴天、默认 NPC 数量。固定模拟并关闭局部光阴影，依次启用 VSM、关闭主阴影、恢复 VSM。每次等待流送收敛和完整抖动周期后，比较最终 RGBA8 画面。两次启用 VSM 都使亮度下降超过 16 级的像素，在右侧树冠和路缘的占比分别须高于 60% 和 30%。前景路面的亮度变化和各测区的恢复误差均须低于 3 级。 |
| [屏外反射与 TAA](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reflections.rs) | 先验证屏外黑墙遮住镜中天空，再固定镜面，逐帧推进 Halton 抖动。中心 40×40 像素的红通道均值在红色发光墙出现时须比未命中时高出 90 级以上。移走墙和移回墙后的第一帧，与未命中和稳定反射各自的参考值相差均须小于 6 级。再换成黑色非金属接收面，默认混合反射的红通道均值须比纯屏幕路径高出 60 级以上，覆盖 BRDF 分类绑定及屏外补查。 |
| [光追夹具](../../crates/engine-gpu-tests/tests/gpu_suite/optics/ray_fixture.rs)与[反射测试](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reflections.rs) | 用隔离几何验证屏外非投影物体的材质路径。风场反射分别运行 `Auto`、`KhrTlas` 与 `StandardKhr`。自动和 KHR 顶层后端在支持 NV 簇的硬件上验证近场变形，标准 KHR 验证静态三角形。三个后端均验证超出 22 m 以及显式传统几何时实例仍可见。`Auto` 场景还验证热切换到 `StandardKhr` 时上传前拒绝，恢复 `Auto` 后原场景继续出帧。 |
| [直接光与灯带遮挡](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/visibility.rs) | 球形面光源半影覆盖与遮挡切换对照；另用 8 m 投影 `TubeArea` 灯带在金属高光面与哑光漫反射面上分别验证“仅遮挡中央 20% 高光段时高光骤降而漫反射保留，仅遮挡两端 80% 时高光保持而漫反射骤降”，同时核对 `Clustered` 与 `Mega` 以及无投影积分能量一致。 |
| [光照依赖](../../crates/engine-gpu-tests/tests/gpu_suite/optics/lights/graph.rs) | 按启用的缓存组合检查节点与读写边。方向缓存和辐照度场在 `DecodeHits` 读取 `DiffuseExitance`，几何追踪阶段不读取该信号。各消费者都不能以 `RawDirect` 代替它。 |
| 几何、阴影与特效帧常量 | 两个光照用例共用 `assert_frame_reads`，在真机捕获图中核对非裁剪节点对 `camera_buf`、`atmosphere_buf` 与 `vsm_frame_buf` 的正反向断言。捕获到 `DagBlasSelectClusters` 或 `DeformSelectClusters` 时，核对其读取包含地址表的 `camera_buf`。覆盖索引与簇剔除、软硬光栅和细分，逐次核实两遍 Hi-Z 仅在最后一次派发读取相机。检查页分配读到已命名的 `vsm_wanted_buf`，以及 PCG 散布、粒子累加、合成和混合反射命中着色是否按条件执行。 |
| [市场湿地](../../crates/engine-gpu-tests/tests/gpu_suite/optics/market.rs) | 流送稳定后，在固定时钟、交互时钟和反射重采样场景各采 224 帧。近处反射和邻砖的蓝通道均值差须大于 15，各区域逐像素标准差均值须低于 1.45，并检查反向突变次数及历史复用。 |
| [HUD](../../crates/engine-gpu-tests/tests/gpu_suite/optics/hud.rs) | 先确认空列表不录制，再逐帧切换诊断层并保留提取器的共享图元列表。用 321×185 输出验证 `DebugViewPass` 先于 `HudComposite`、字形第 34 位和右下角透明混合。 |
| [RVT 调色与动态积雪](../../crates/engine-gpu-tests/tests/gpu_suite/optics/rvt.rs) | 两块相邻地面共用带粗糙度的贴花。通过非对称矩阵验证 RGB 行列方向、调色范围和首帧响应。再以贴花粗糙度确认图集命中，增加雪量时要求积雪地面连续变化、另一块材质保持不变且无重烘。最后压入脚印，检查满雪下局部痕迹仍可见，并检查 `RvtRasterTile` 的 `world_surface_buf` 读取声明。 |
| [重构与空间回退](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction.rs) | 发光面与天空交界处保留 RGB 线性过滤，按输入像素区分几何与天空，避免依赖外部重构返回的 Alpha。原生 TAA 将发光面边缘放在显示像素中心，预热 32 帧后复用 `oscillation` 检查 16 帧亮度反转，同时检查边缘两侧的对比和中心的混合值。 |

---

## 2. 真实源码目录结构

```text
crates/engine-gpu-tests/
├── Cargo.toml                         # 空 [dependencies]，全量端到端测试依赖归入 [dev-dependencies]
├── src/
│   └── lib.rs                         # 空库锚点，声明独立集成测试包身份
└── tests/
    ├── light_grid.rs                  # 单级与分层 Froxel 光源列表逐格、逐序比较
    ├── gpu_suite.rs                   # 顶层集成测试入口
    └── gpu_suite/
        ├── packages.rs                # 离屏与 Win32 共用的 StudioRun、场景路径和时钟控制
        ├── memory_and_shadows.rs & memory_and_shadows/ # 显存预算压测与资源验证零故障
        │   └── shadows.rs & surfaces.rs                # VSM 队列重试/静态缓存、无 TAA GI 历史与热切表面
        ├── afterlight_world.rs        # Afterlight 都市流式、车流/行人模拟与大世界回读契约
        ├── blocks.rs                  # 静态块切分、HLOD 交叉淡入与可见性打包契约
        ├── continuity.rs              # 视角旋转/推进、流式切页与画面连续性测试
        ├── dispatch.rs                # Afterlight 主角运动、足锁漂移与混合动画时钟
        ├── ndag.rs & ndag/            # .ndag v13 按需页流式、FixupChunk 水密割集与像素误差审计测试
        │   └── synthetic.rs           # 宽网格片、透明裁剪、Morton 遮挡恢复与混合权重蒙皮包围盒
        └── optics.rs & optics/        # 受控光学夹具、材质程序、曝光、透射与云遮蔽
            ├── daylight.rs            # 白天市场的方向光阴影覆盖、对照与恢复
            ├── filtering.rs           # 降噪与屏外材质路径
            ├── gi.rs                  # 屏外发光反弹、运动历史、辐照度场与近场遮挡
            ├── hud.rs                 # 共享图元、调试视图顺序与像素回读
            ├── materials.rs           # 曝光模式、解释型材质程序与光学透射层校验
            ├── ray_fixture.rs         # 隔离 TLAS 与变形姿态计数的最小场景
            ├── reflections.rs         # 屏外反射、TAA 响应、风场 TLAS 姿态与细条抖动
            ├── rvt.rs                 # RVT 调色矩阵、动态积雪与脚印烘焙读取声明
            ├── lights.rs & lights/    # 直接光、MegaLights 与采样器对比
            │   ├── dense.rs & indirect.rs & visibility.rs # 密集多光源/历史切换、间接光与区域阴影可见性
            │   └── graph.rs & graph/  # RDG 帧读取、缓存层组合与探针历史保留
            │       └── contracts.rs   # 捕获图缓冲区读取、辐照度场统计与缓存层断言
            ├── market.rs              # 移动人群下的静止湿地反射
            └── reconstruction.rs & reconstruction/present.rs # 重构、降级和 Win32 呈现
```

---

## 3. 常用验证命令

```powershell
# 仅编译校验全部 GPU 集成测试目标（本地无 GPU 的编译检查）
cargo test -p engine-gpu-tests --no-run

# 在 Vulkan 设备上串行执行两个测试入口，避免多个实例竞争显存
cargo test --release -p engine-gpu-tests -- --ignored --test-threads=1 --nocapture

# 独立验证 286 项 Slang 光学结果与五个 SVT 键
cargo test --release -p engine-render-core optical_shader_contracts -- --ignored --test-threads=1

# 只运行显示叠加和天气切换回归
cargo test --release -p engine-gpu-tests --test gpu_suite -- --ignored --test-threads=1 post_hud_composes cloud_extinction

# 只检查白天 Afterlight 的 VSM 最终着色与恢复
cargo test --release -p engine-gpu-tests --test gpu_suite afterlight_daylight_vsm -- --ignored --test-threads=1 --nocapture

# 只运行 HLOD 连续性和排空回归
cargo test --release -p engine-gpu-tests --test gpu_suite continuity -- --ignored --test-threads=1
```

白天市场回归使用 Rec.709 权重计算 0 至 255 的画面亮度。右侧树冠取 `[1088,1280) × [0,192)`，路缘取 `[1024,1280) × [480,640)`，前景路面取 `[384,896) × [608,720)`。前景路面逐像素取两次开关对照中较大的绝对差再求平均，排除整幅画面一起变暗的情况。恢复误差取两次启用 VSM 的逐像素平均绝对差。该测试检查最终受光效果，缓存命中与任务丢弃另看已退役帧的反馈。历史缺影的原因与定位过程见[验证记录](../validation.md#一次未改-slang-的阴影回归)。

完整套件包括使用 NV 簇和硬件光追的用例，Windows 呈现测试还需可用窗口环境。`dlss` 特性下的原生重建用例另需 RTX、NGX SDK 和对应 DLL，见 [render-ngx 的验证命令](render-ngx.md)。[光学测试入口](../../crates/engine-render-core/src/optics_tests.rs) 位于渲染内核，单独编译并执行 [optical_contracts.slang](../../shaders/tests/optical_contracts.slang)。

---

## 4. 相关文档

- 顶层宿主与 CLI 单测：[citadel-studio.md](citadel-studio.md)
- 无头基准与录屏框架：[engine-harness.md](engine-harness.md)
- 生产与测试依赖边界：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
