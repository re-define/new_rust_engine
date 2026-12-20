# 开发者构建、CLI 运维与 QA 诊断手册（Operations Handbook）

> **权威真源**：[`apps/citadel-studio/src/cli.rs`](../apps/citadel-studio/src/cli.rs) · [`apps/citadel-studio/src/main.rs`](../apps/citadel-studio/src/main.rs) · [`crates/engine-ui/src/studio.rs`](../crates/engine-ui/src/studio.rs) · [`crates/render-ngx/setup.ps1`](../crates/render-ngx/setup.ps1)  
> **关联模块手册**：[`citadel-studio`](./modules/citadel-studio.md) · [`engine-ui`](./modules/engine-ui.md) · [`render-ngx`](./modules/render-ngx.md) · [系统图与 RDG](./system-graphs.md) · [GPU 显存与瞬态别名](./gpu-memory.md) · [场景包与基准](./scenes.md)

本手册面向引擎研发、技术美术与 QA 工程师，所有命令与标志均 100% 对照当前源码 [`apps/citadel-studio/src/cli.rs`](../apps/citadel-studio/src/cli.rs) 逐项核实，覆盖构建环境、全部运行模式与渲染开关、GPUI Studio 交互调试面板、自动化回归审计、故障排查及 CI 验证命令。

---

## 1. 环境准备与构建命令

### 1.1 前置依赖

- **Rust 工具链**：Edition 2024（工作区 `Cargo.toml` `resolver = "3"`）；
- **Vulkan 1.3 驱动与 SDK**：硬件需支持 Vulkan 1.3（Dynamic Rendering、Synchronization2、Timeline Semaphores、BDA、Bindless）；Slang 着色器由 `engine-shader-build` 在 `build.rs` 期间自动编译为 SPIR-V；
- **可选 NVIDIA DLSS / DLSS-RR 支持（仅 Win64 MSVC）**：默认构建零 C++ / 零 SDK 依赖；如需启用 `--aa dlaa|dlss` 或 `--denoise rr`，需先审阅 NVIDIA DLSS SDK 协议后手动运行安装脚本（固定检出 `v310.9.16`，含 SHA-256 与 NVIDIA Authenticode 签名校验），再以 `--features dlss` 编译。

### 1.2 常用构建命令（Windows PowerShell）

```powershell
# 1. 标准 Release 构建（零外部 C++/SDK 依赖，推荐所有基准与录制均使用 Release）
cargo build --release --locked -p citadel-studio

# 2. 启用可选 NVIDIA NGX (DLSS / DLAA / DLSS-RR) 支持（需先运行 setup.ps1 且已设 VULKAN_SDK）
.\crates\render-ngx\setup.ps1
cargo build --release --locked -p citadel-studio --features dlss

# 3. 查看内置实时帮助摘要
.\target\release\citadel-studio.exe --help
```

---

## 2. `citadel-studio` 完整 CLI 参数手册（真源：`cli.rs`）

### 2.1 运行模式（单次运行互斥，未指定时默认启动交互式 GPUI Studio）

| 模式标志 | 作用与行为 | 配套限定标志 |
| :--- | :--- | :--- |
| *（无模式标志）* | **交互式 GPUI Studio**（`Mode::Interactive`）：主线程运行 `engine-ui`，后台 `engine-game-thread` 驱动实时渲染 | 支持所有场景/画面/诊断标志（不含 `--benchmark` 专属调优项） |
| `--list-scenes` | 列出所有已注册与发现的场景包及其标题（无 GPU 依赖） | — |
| `--bake-dags` | 按内容哈希跨场景去重，多核并行烘焙 `.ndag` v12 簇/体素几何与 7 槽位 `.vtex` v5 虚拟纹理，导出 `assets/baked_dag/mesh_costs.csv` | 默认烘焙全部场景；加 `--scene` 仅烘焙指定场景 |
| `--cook-cells <dir>` | 离线导出二进制场景分块包（`static.rpack` + `cell_*.wcell` + 更新后的 `scene.json`） | `--scene`、`--assets`、`--npcs` |
| `--benchmark <frames>` | **10 帧预热 + $N$ 帧零回读流水线吞吐压测**（$N > 0$），打印墙钟 FPS、9 阶段 CPU 均值/P95、Hi-Z / NDAG / VSM / GI / Sync2 汇总 | `--gpu-profile`、`--gpu-overlap`、`--gpu-memory-report`、`--gpu-budget-mib`、`--stream-report`、`--shadow-job-limit`、`--dag-*`、`--sw-*`、`--raster-audit` |
| `--system-graphs <dir>` | 在目标帧冻结导出 `world.json`、`render.json`（含物理块布局与 RHI 批校验）及自包含交互网页 `systems.html` | `--graph-frame <n>`（默认第 `12` 帧，$n > 0$） |
| `--shots <dir>` | 经 `settle_view` 流式收敛预热后导出静帧 RGBA8 PNG | 可重复指定 `--at <0..1>` 覆盖默认 5 组审计机位 |
| `--flicker-audit <dir>` | 对场景全部审计机位 + 4 组基准对照录制 16 帧 RGBA8 + Vis64，执行三帧亮度反转振荡检测，输出 `heatmap_*.png`、`visibility_*.csv` 与第 8/9 帧对照图 | 全部通用渲染与场景标志 |
| `--record-video <out.mp4>` | 零外部 `ffmpeg` 依赖，内嵌 OpenH264 + ISO-BMFF 录制标准 `.mp4` 并实时监控帧间亮度/暗区跳变 | `--keyframes-dir <dir>`、`--fps <rate>`（默认 `30`）、`--seconds <duration>`（默认 `30.0`）、`--stream-report <csv>` |

### 2.2 场景、视口与全局渲染开关

| 标志 | 可选值与默认值 | 说明与内部映射 |
| :--- | :--- | :--- |
| `--scene <name\|folder\|scene.json>` | 如 `afterlight`、`kovir`、`scenes/afterlight`、`scenes/kovir` | 选择加载的场景包 |
| `--assets <dir>` | 自定义资产目录 | 覆盖默认资产根路径 |
| `--npcs <count>` | 正整数（覆盖 `scene.json` 默认配额） | 动态指定 NPC 数量（Afterlight 默认 48，Kovir 默认 64） |
| `--camera <path.json>` | 自定义机位轨道 JSON | 替换本次运行的相机轨（如 `scenes/afterlight/cameras/pico-preview.json`） |
| `--width <px>` / `--height <px>` | 默认 `1280` × `720`（最小 `16×16`，视频需正偶数） | 设置输出视口分辨率 |
| `--hour <0..24>` | `[0.0, 24.0]` | 在运行时模式下锁定昼夜时钟时刻 |
| `--clouds` | `scene` \| `clear` \| `overcast` | 控制 4 切片周期平流云层模式 |
| `--fog` | `scene` \| `off` | 控制 160×90×64 Froxel 物理体积雾 |
| `--exposure` | `auto` \| `fixed <gain-ev>` \| `physical <f-number> <seconds> <iso>` | 相机曝光模式（物理模式按 $\text{EV}_{100}$ 换算显示增益） |
| `--shadows` | `auto` \| `mega` \| `vsm` \| `off` | 主方向光阴影后端（`mega` = 硬件 RayQuery，`vsm` = 5 级 Clipmap） |
| `--local-shadows` | `auto` \| `mega` \| `contact` \| `off` | 局部光源阴影模式 |
| `--rays` | `auto` \| `mega` \| `hardware` \| `screen` | 二次光线追踪后端 |
| `--direct` | `mega` \| `mega-full` \| `clustered` | 直接局部光模式（MegaLights 半/全分辨率或确定性全遍历） |
| `--light-samples` | `1` \| `2` \| `4` | MegaLights 每像素 RIS 采样预算 |
| `--gi` | `gi12` \| `irradiance` \| `ibl` | 全局光照求解器（`Gi12` 屏幕探针 / 6 级 `IrradianceField` / 仅天空 IBL） |
| `--denoise` | `temporal` \| `off` \| `rr` | 模块化降噪（ReLAX + 时空滤波 / 关闭 / DLSS-RR 光线重建） |
| `--aa` | `taa` \| `dlaa` \| `dlss` | 抗锯齿与神经重建选择 |
| `--dlss-quality` | `quality` \| `balanced` \| `performance` \| `ultra-performance` | DLSS 超分画质档位（隐含启用上采样，与 `--aa taa`/`dlaa` 互斥） |
| `--ray-wind` | `near` \| `static` | 光追植被风动模式（近景共享模板变形 vs 静态） |
| `--radiance-cache` | `auto` \| `world` \| `directional` \| `off` | 辐射度缓存层级开关 |
| `--reflection-cache` | `shared` \| `request` \| `off` | 反射对辐射度缓存的消费策略 |
| `--reflections` / `--transmission` | `hybrid` \| `screen` \| `off` | 镜面反射 / 电介质折射透射后端 |
| `--reflection-resampling` | `on` \| `off` | 实验性光泽表面 ReSTIR 路径重采样 |
| `--particles` | `fireflies` \| `snow` \| `off` | GPU PCG 顺序无关粒子类型 |
| `--pcg` | `scatter` \| `grid` \| `off` | 世界空间 4 m 细胞 PCG 散点模式 |

### 2.3 诊断、验证与 `--benchmark` 专属调优标志

| 标志 | 适用范围 | 说明 |
| :--- | :--- | :--- |
| `--validate-resources` | 全部运行时模式 | 开启 `ResourceValidation` 单调代次全链路 UAF/BDA/BC 块拷贝/别名堆审计，退出时断言 `faults == 0` 且零泄漏 |
| `--resource-report <json>` | 全部运行时模式 | 隐含开启 `--validate-resources`，并在退出时额外导出完整资源账本 JSON |
| `--trace <trace.json>` | 全部运行时模式 | 导出 Chrome Trace JSON（CPU `pid=1`、队列相对 GPU `pid=2`，可载入 Perfetto / `chrome://tracing`） |
| `--trace-stride <n>` | 需搭配 `--trace`（$n > 0$） | 每 $n$ 帧采样一次追踪以控制文件体积 |
| `--stream-report <csv>` | `--benchmark` / `--record-video` | 逐帧逻辑视锥流送覆盖、HLOD 替换与视频帧对齐审计 |
| `--gpu-profile <csv>` | `--benchmark` | 导出逐帧逐队列逐 Pass 硬件 GPU 时间戳 CSV 及 Top-15 统计 |
| `--gpu-overlap` | 需搭配 `--gpu-profile` | 将 GPU 计时从 `Isolated` 切至 `Overlap` 模式以测量真实异步重叠耗时 |
| `--gpu-memory-report <csv>` | `--benchmark` | 导出全 14 类 `MemoryClass` 逐帧显存、驱动预算、压力等级与瞬态节省字节 CSV |
| `--gpu-budget-mib <MiB>` | `--benchmark`（正整数） | 注入诊断用自定义本地显存阈值以验证 `High`/`Critical` 压力告警（不改画质） |
| `--shadow-job-limit <count>` | `--benchmark`（禁用于 `--shadows mega`） | 收紧 VSM 阴影队列上限以压测溢出自愈状态机 |
| `--dag-hiz` | `--benchmark` | `all` \| `none` \| `instance` \| `node` \| `cluster`：细粒度控制 NDAG Hi-Z 遮挡剔除层级 |
| `--dag-flat` | `--benchmark` | 关闭 32-lane 莫顿波前层级裁剪，改为扁平逐实例播种 |
| `--dag-expand <0..32768>` | `--benchmark`（默认 `256`） | 控制 8-Way BVH 双层融合（64-lane）工作组扩展预算 |
| `--sw-triangle-px <0..64>` | `--benchmark`（默认 `64.0`） | 软件光栅微三角形最大屏幕像素跨度阈值（`0` 强制全硬光栅） |
| `--sw-brick-px <0..14>` | `--benchmark`（默认 `14.0`） | 软件光栅体素砖最大屏幕像素直径阈值（`0` 强制全硬光栅） |
| `--raster-audit` | `--benchmark` | 启用审计变体着色器统计过度绘制损失与材质波前程序发散度 |

> [!IMPORTANT]
> **CLI 强校验铁律（`validate_and_finalize` & `finalize_reconstruction`）**：
> - 所有输出文件路径（`--record-video`、`--gpu-profile`、`--gpu-memory-report`、`--stream-report`、`--trace`、`--resource-report`）在规范化后必须**两两不同**，防止多报告互相覆写；
> - `--aa taa` 不可与 `--denoise rr` 或 `--dlss-quality` 同时出现；`--aa dlaa` 锁定原生分辨率不可指定 `--dlss-quality`；
> - `--trace` / `--validate-resources` / `--hour` / `--camera` 不可用于 `--list-scenes` / `--bake-dags` / `--cook-cells` 等非运行时模式。

---

## 3. 交互式 GPUI Studio 操作与 5 大检视面板

执行 `cargo run --release -p citadel-studio -- --scene scenes/afterlight`（或 `scenes/kovir`）启动非阻塞 GPUI Studio（主线程 `gpui 0.2.2` + `WS_POPUP` 零撕裂 Vulkan 子视口，UI 重绘对渲染零阻塞）：

### 3.1 视口与仿真快捷键

| 输入 / 快捷键 | 行为说明 |
| :--- | :--- |
| **`F`** | 在**自动巡游样条（CameraPath）**与**指数阻尼自由飞行相机**之间平滑切换（回归巡游时执行 0.65 s Smoothstep 融合） |
| **`W A S D` + `Q E` + 鼠标左/右拖拽 + 滚轮** | 自由相机移动、DPI 归一化视角旋转/平移与移速调节（暂停状态下 `view_dt` 依然驱动相机顺畅观察） |
| **`P`** | 暂停 / 恢复 60 Hz 固定步长仿真（`TimeMode::Paused`，零时间欠账累积） |
| **`N`** | 确定性单步仿真（`TimeMode::SingleStep`，同步物理栅栏推进 1 步，展示插值 $\alpha = 1.0$ 防回跳） |

### 3.2 五大内置侧边栏面板（[`crates/engine-ui/src/studio/`](../crates/engine-ui/src/studio/)）

1. **`Chunks`（世界分区与实体检视器）**：稀疏负坐标安全 2D 世界分区投影地图、Top-120 分区列表（按驻留状态与实体密度排序）、4 态过滤、`Persistent` 层检视与 160 实体滚动属性卡片。
2. **`Controls`（渲染与仿真控制台）**：汇总 SVT 瓦片/灯光/NPC/物理体/RDG Pass 指标，提供自动巡游切换以及 **Shadows / ReLAX Denoiser / TAA+ACES / 24h 昼夜循环** 实时热开关。
3. **`Look-Dev`（环境与视觉调试台）**：
   - 实时调节 **Time of Day**（$\pm 0.5\text{ h}$ + 4 预设 `Dawn 6.5h` / `Noon 12.5h` / `Golden 17.2h` / `Night 22.5h`）、**Exposure EV**（$[-4, +4]$，归零自动切回 Auto Exposure）、**Fog Density**（$[0, 3]\times$）、**Cloud Coverage**（$[0\%, 100\%]$）与 **Wind Strength**（$[0, 3]\times$）；
   - **8 档互斥 `DebugViewMode`**：`Lit`、`VisBuffer`、`Overdraw`、`WorldCache`、`VsmPages`、`MotionVectors`、`Roughness`、`Normals`；
   - **Live Shader Tools**：一键触发 `ReloadShaders` 刷新管线并捕获 RDG 快照。
4. **`GPU`（硬件时间戳与 VRAM 剖析器）**：仅在切入本面板且未点 `Freeze` 时按需每 12 帧启用硬件时间戳查询（切走即零开销）；支持 `Isolated`/`Overlap` 切换、队列过滤、虚拟化 Pass 耗时条以及展开 **14 类 `MemoryClass`** 实时申请量/本地量/峰值/分配数表。
5. **`Timeline`（120 帧卡顿与 RDG/Sync2 监控）**：渲染最近 60 帧柱状波形（绿 $\le 16.67\text{ ms}$ / 琥珀 $> 16.67\text{ ms}$ / 红触发 `> max(2x avg, 20ms)` 卡顿告警），并实时显示 **RDG 瞬态显存复用占比双色条**与 **Sync2 屏障折叠率**。

---

## 4. 典型 QA 运维与回归工作流

```powershell
# A. 标准双场景发布前回归（零回读 240 帧 + 全量资源生命周期审计）
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --validate-resources
cargo run --release -p citadel-studio -- --scene scenes/kovir --benchmark 240 --validate-resources

# B. 全维度性能/显存/流送/Trace 联采（注意：测纯吞吐时应关闭 CSV 与 Trace）
cargo run --release -p citadel-studio -- --scene scenes/afterlight --benchmark 240 --gpu-profile target/qa/gpu.csv --gpu-overlap --gpu-memory-report target/qa/mem.csv --stream-report target/qa/stream.csv --trace target/qa/trace.json --trace-stride 4 --validate-resources --resource-report target/qa/resources.json

# C. 视觉回归：多机位静帧 + 16 帧逐像素三帧反转闪烁审计
cargo run --release -p citadel-studio -- --scene scenes/afterlight --shots target/qa/shots_afterlight
cargo run --release -p citadel-studio -- --scene scenes/afterlight --flicker-audit target/qa/flicker_afterlight

# D. 录制 1280x720 60 FPS OpenH264 MP4 审查视频（同时导出代表关键帧 PNG）
cargo run --release -p citadel-studio -- --scene scenes/kovir --record-video target/qa/kovir.mp4 --keyframes-dir target/qa/kovir_kf --fps 60 --seconds 20

# E. 冻结第 12 帧审查 RDG / WorldSystemGraph / VRAM 物理块分布
cargo run --release -p citadel-studio -- --scene scenes/afterlight --system-graphs target/qa/graphs_afterlight --graph-frame 12

# F. 离线烘焙全部场景的 .ndag v12 与 .vtex v5 资产缓存
cargo run --release -p citadel-studio -- --bake-dags
```

---

## 5. 故障排查速查表与完整 CI 验证命令

### 5.1 常见问题排查

| 现象 / 报错 | 根因定位 | 解决措施 |
| :--- | :--- | :--- |
| `--aa dlss` / `--denoise rr` 启动自动退回原生 TAA | 未启用 `--features dlss`、未运行 `crates/render-ngx/setup.ps1`、或运行环境缺少 `nvngx_dlss.dll` / `nvngx_dlssd.dll` | 确认 `VULKAN_SDK` 与 `NGX_SDK_ROOT` 就绪后重编 `--features dlss`，或检查 `NGX_RUNTIME_DIR` 指向合法绝对路径 |
| `--validate-resources` 报告 `faults > 0` 或退出泄漏 | 新接入的资源未通过 `DeferredDeletionQueue` 绑定 $T_G$ 退役，或 RDG 漏声明读写依赖/外部输出标记 | 附加 `--resource-report target/leak.json` 与 `--system-graphs target/g`，检查 `ResourceSite` 对应的 Pass 与存活代次 |
| `--flicker-audit` 检出严重振荡像素（$A_{\max} > 22/255$） | 静止像素在微几何、Alpha-Cutout、体素砖排序或 TAA 反应掩码处产生来回反转 | 查阅 `heatmap_<label>.png` 与 `visibility_<label>.csv` 中的 `Kind`（Cluster/Brick/Mesh）与 `crossed` 几何类别跳变计数 |
| 基准 FPS 明显偏低或波动大 | 使用了 Debug 构建、或基准同时打开了 `--gpu-profile` / `--trace` / `--stream-report` | 确保使用 `--release`，测量纯吞吐时仅保留 `--benchmark N`（必要时配 `--validate-resources`） |
| 窗口缩放出现交换链重建失败 | 拖拽期间表面尺寸瞬时跳变或最小化至 $0\times 0$ | 引擎内建无锁 `AtomicU64` 合并、100 ms 有界 `acquire_next_image` 与旧链安全退休重试，恢复窗口即可自动复原 |

### 5.2 完整工作区 CI 验证命令集

```powershell
# 1. 工作区全量架构依赖边界守卫（零 ash 污染、零 render-* 互依、零 scene-* 反向依赖、UI 仅依赖 telemetry）
cargo test --offline --locked -p engine-runtime --test module_boundaries

# 2. 核心与渲染基础设施单元测试
cargo test --offline --locked -p engine-core -p engine-assets -p engine-telemetry -p engine-rhi -p engine-ui

# 3. 后端、渲染核心、运行时与 CLI 单元测试（含 Sync2 折叠、光追、RDG、流送、SVT/RVT、CLI 50+ 校验）
cargo test --offline --locked -p engine-rhi-vulkan
cargo test --offline --locked -p engine-render-core
cargo test --offline --locked -p engine-runtime --lib
cargo test --offline --locked -p render-lighting -p scene-afterlight
cargo test --offline --locked -p citadel-studio --lib

# 4. 全部特性渲染包与宿主编译校验
cargo check --offline --locked -p render-geometry -p render-material -p render-shadow -p render-lighting -p render-denoise -p render-effects -p render-post -p render-ngx -p citadel-studio
```
