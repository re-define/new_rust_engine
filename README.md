# New Rust Engine

基于 Rust 2024、Vulkan 1.3（`ash` + `gpu-allocator`）、Slang 着色器、Rapier3D 物理引擎、UE5/6 风格流式大世界 + UAF 动画 + Mover 2.0 以及 `gpui` 编辑器的多模块游戏与渲染引擎。

引擎主干采用 **Game Thread / Render Thread / RHI Thread** 三线程流水线，辅以独立 **Physics Thread**、**IO Streaming Thread** 与无锁 **Task Worker 队列**；Render Thread 将不可变 `RenderSnapshot` 编排为 RDG（Render Dependency Graph），由 Worker 线程并行直录 Vulkan Secondary Command Buffer 并交由 RHI 线程汇总提交。

[架构总览](docs/architecture.md) · [Rust 核心接口规范](docs/rust_interfaces.md) · [贡献规范](CONTRIBUTING.md)

## 构建与启动

需要 Rust MSVC 工具链、带有 `slangc` 的 Vulkan SDK，以及支持 Vulkan 1.3（Dynamic Rendering、Synchronization2、Timeline Semaphore、Buffer Device Address、Descriptor Indexing）的显卡驱动。所有着色器以 Slang（`.slang`）存放在 `shaders/` 目录中，编译期由 `engine-render-core/build.rs` 自动编译为 SPIR-V（可通过环境变量 `SLANGC` 指定编译器路径）。录像导出需要 `ffmpeg`。

```powershell
cargo build --release --locked -p citadel-studio
.\target\release\citadel-studio.exe
```

### 常用启动模式

```powershell
# 交互式 gpui Studio 窗口（默认 3.2 km Kovir 高山峡湾场景，支持自由飞行视角）
.\target\release\citadel-studio.exe

# 切换到 Skybridge 或 Citadel 场景
.\target\release\citadel-studio.exe --scene skybridge
.\target\release\citadel-studio.exe --scene citadel

# 1080p 无读回实时吞吐基准测试
.\target\release\citadel-studio.exe --scene kovir --width 1920 --height 1080 --benchmark 240
.\target\release\citadel-studio.exe --scene skybridge --width 1920 --height 1080 --benchmark 120

# 录制 1080p30 巡游视频并导出关键帧截图
.\target\release\citadel-studio.exe --scene kovir --record-video captures/kovir_tour.mp4 --keyframes-dir captures/kovir_keyframes --width 1920 --height 1080 --fps 30 --seconds 18
```

### 交互控制

- `WASD` / `Q` / `E` / `Space`：自由移动视角（按住 `Shift` 3 倍加速）
- 鼠标左键或右键拖拽：旋转视角；滚轮：调节飞行速度
- `F` 或 `Tab`：切换自动巡游与自由漫游（任意键盘或鼠标操作可即时接管）

## 场景与核心架构

| 场景 / 模块 | 说明 | 入口 |
| --- | --- | --- |
| Kovir Alpine Fjord & Valdrest Port | 3.2 km × 3.2 km（`25×25 = 625` 块 128m 分块）高山峡湾与中世纪海港流式大世界：14 套 Poly Haven CC0 摄影测量 glTF + 7 套 1K PBR（Diffuse/NormalGL/ARM）贴图、`engine-procgen` 高精度植物学 3D 针叶树与 3D Voronoi 脆性断层红铁矿/玄武岩绝壁、三平面红铁矿/玄武岩/积雪地形、75,000+ 骨骼风动云杉与远景 3D 微体素森林、峡湾云雾光线步进、100 名 UAF 角色与 Rapier3D 港口物理 | [kovir.rs](apps/citadel-studio/src/kovir.rs) · [kovir_assets.rs](apps/citadel-studio/src/kovir_assets.rs) |
| Skybridge Grand Concourse | 1.4 km 浮空群岛流式大世界（128m 分块、320m 物理/动画活跃区、520m 高模保持、1800m 代理地平线、180 名多动作 UAF NPC、Rapier3D 动态碰撞与弹簧弹射） | [skybridge.rs](apps/citadel-studio/src/skybridge.rs) |
| Astral Botanical Citadel | 植物园与圣殿基准场景、24 小时昼夜天体周期、7 类光源实体、多角色巡逻与物理转盘 | [citadel.rs](apps/citadel-studio/src/citadel.rs) |
| 高精度程序化植被、地质与 PCG（`engine-procgen`） | 纯 Rust 植物学 3D 针叶树生成（零 Alpha 面片、黄金角叶序、4 骨骼风动蒙皮、自动微体素代理）、3D Voronoi 脆性解理面 + 倾斜岩层红铁矿/玄武岩/花岗岩生成器（含 PBR + 16-bit 置换贴图）、Nanite 风格 Morton Meshlet + 4×4×4 64-bit 稀疏体素砖 + 64 KiB `.pages` 烘焙器与 PCG 生态分布评估器 | [engine-procgen](crates/engine-procgen/src/lib.rs) |
| Two-Pass Hi-Z 遮挡剔除与集群反馈 | 两阶段 Reverse-Z Hi-Z 金字塔（`hiz_build.slang`）+ 5 平面视锥/上帧 Hi-Z 剔除 + 当帧 Hi-Z 补画恢复（`cull_frustum.slang`，零误剔除闪烁），同步输出 Cluster-LOD GPU 需求掩码驱动 `vkCmdDrawIndexedIndirect` | [hiz_build.slang](shaders/hiz_build.slang) · [cull_frustum.slang](shaders/cull_frustum.slang) · [render-geometry](crates/render-geometry/src/lib.rs) |
| Virtual Shadow Maps（VSM）与 SVT/几何流式 | 5 级相机中心世界对齐 VSM Clipmap（320 虚拟页 → 128 块 128×128 R32F 物理缓存页池，跨帧缓存命中 >82%–84%，仅更新脏页）+ 8×8 子采样片元 SVT 虚拟纹理反馈（64 KiB 物理瓦片池 + 间接页表）+ 专用 Transfer 队列 64 KiB 虚拟几何 `.pages` 工作守恒配额流式推送（`N-2` 零停顿回读） | [vsm_mark.slang](shaders/vsm_mark.slang) · [vsm_allocate.slang](shaders/vsm_allocate.slang) · [streaming.rs](crates/engine-render-core/src/streaming.rs) |
| 骨骼植被与远景 3D 微体素 | 彻底移除顶点 WPO，全部近景树木采用 4 骨骼层级蒙皮风动（32 组相移骨骼调色板），远景代理自动烘焙 6 邻域剔除 + 26 邻域体积 AO + 顶面积雪的 3D 微体素树簇 | [foliage.rs](crates/engine-assets/src/foliage.rs) |
| 空间流式与 64 KiB Arena | 预分配 64 KiB SoA 内存块、O(1) 实体跨区迁移与零碎片卸载、四态流式驻留 | [engine-world](crates/engine-world/src/world.rs) |
| UAF 动画 + Mover 2.0 | 24D→6D PCA KD-Tree Motion Matching、弹簧阻尼 Inertialization、SkewWarp Motion Warping、并行蒙皮烘焙 | [engine-uaf](crates/engine-uaf/src/traits.rs) · [engine-mover](crates/engine-mover/src/mover.rs) |
| 模块化渲染管线与 RDG | 独立 `render-geometry`、`render-shadow`（5 级 VSM + 远景级联）、`render-material`、`render-lighting`、`render-denoise`、`render-effects`（峡湾高度雾 + 悬崖云雾）、`render-post`（TAA + ACES + CAS） | [engine-render-core](crates/engine-render-core/src/rdg.rs) · [render_thread.rs](crates/engine-runtime/src/render_thread.rs) |
| Vulkan 1.3 RHI 与 Bindless | 独立 RHI 线程、Worker 并行 Secondary Command Buffer、专用 Transfer 队列 64 KiB 虚拟页流式上传、非阻塞 Swapchain 缩放 | [engine-rhi-vulkan](crates/engine-rhi-vulkan/src/rhi_thread.rs) |
| `gpui` 编辑器界面 | 无锁三缓冲遥测桥接、独立原生 Win32 Vulkan 视口、实时渲染开关与实体检查器 | [engine-ui](crates/engine-ui/src/studio.rs) |

## 实测参考（NVIDIA GeForce RTX 5070 · 1920×1080）

- **Kovir Alpine Fjord（3.2 km × 3.2 km · 625 分块）**：26,210 活跃实体、50.23M 主通道 / 100.46M 总三角形/帧（含 `engine-procgen` 3D 植物学针叶树与 3D Voronoi 红铁矿/玄武岩绝壁、75,000+ 近景骨骼 + 远景微体素林簇、14 套摄影测量模型、100 名 UAF NPC），开启 Two-Pass Hi-Z + 5 级 VSM + SVT + 64 KiB 几何流式实测：**64.2 FPS（15.58 ms/frame）**（Two-Pass Hi-Z 净遮挡剔除 **9.2%** · VSM 跨帧缓存命中率 **84.4%** / 仅 8.9 脏页/帧 / 128/128 物理池驻留 · SVT 193/256 物理瓦片驻留 / 3,743 缓存命中 · 虚拟几何 22/512 页常驻）
- **Skybridge Grand Concourse（1.4 km · 110 分块）**：100 名 UAF 蒙皮 NPC、2,148 实体、19.98M 主通道三角形，开启全套 Two-Pass Hi-Z + 5 级 VSM + SVT 实测：**154.5 FPS（6.47 ms/frame）**（GT 1.66 ms · RT 0.30 ms · RHI submit 0.16 ms · VSM 缓存命中率 **82.0%** / 14.9 脏页/帧 · 虚拟几何 40/512 页 · SVT 65/256 瓦片）

## 目录结构

- `crates/`：20 个解耦核心、程序化资产与渲染模块 crate
- `apps/citadel-studio/`：可执行 Studio 与场景装配入口
- `shaders/`：Slang 着色器（Bindless + BDA 统一 ABI）
- `assets/`：自包含分发资产与原作者许可署名（详见 [资产清单](assets/README.md)）
- `captures/`：实验关键帧截图（大体积 `.mp4` / `.gif` 视频由 `.gitignore` 忽略）
- `docs/`：引擎架构方案与接口设计文档
