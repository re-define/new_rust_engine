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
| 高精度程序化植被、Nanite Assemblies 与 PCG（`engine-procgen`） | 纯 Rust 植物学 3D 针叶树生成（零 Alpha 面片、黄金角叶序、4 骨骼风动蒙皮）、**UE 5.7 Nanite Assemblies** 模块化树干 + 3 组可复用 3D 枝叶簇微实例化（`>6×` 唯一几何显存压缩）、3D Voronoi 脆性解理面 + 倾斜岩层红铁矿/玄武岩/花岗岩生成器（含 PBR + 16-bit 置换贴图）、Morton Meshlet + 4×4×4 64-bit 稀疏体素砖 + 64 KiB `.pages` 烘焙器与 PCG 生态分布评估器 | [engine-procgen](crates/engine-procgen/src/lib.rs) · [assembly.rs](crates/engine-assets/src/assembly.rs) |
| UE 5.7 解耦几何 ↔ 材质 ↔ 贴图渲染架构（`VisBuffer64` + Shading Bins + Virtual Textures） | 严格遵循 UE 5.7 **Geometry → Material → Shadows → Lighting** 解耦流水线：① **几何层（`render-geometry`）** 仅输出统一 64-bit `UVisBuffer64`（高 32-bit Reverse-Z 深度 + 低 32-bit `vis_id`，单次 64-bit `InterlockedMax` 统一硬件与软件光栅化，零 GBuffer 带宽、零材质代码）；② **材质层（`render-material`）** 经 `8×8` Tile 分类（`material_classify.slang`）按 6 种 `MaterialShadingBin`（PBR/Toon/Foliage/Water/Emitter/Terrain）独立 `vkCmdDispatchIndirect` 延迟求值（`material_resolve.slang`，解析透视重心 + 精确解析 `ddx/ddy` 导数 + O(1) 体素反投影与 `countbits` 索引，零 Overdraw）；③ **贴图层（`VirtualTextureSystem` + `virtual_texture.slang`）** 通过不透明 `VirtualTextureId` → 32B `GpuVtDescriptor[]` BDA 表完全解耦逻辑贴图资产与物理 Bindless Mip 缓存及 8×8 解析梯度 SVT 反馈 | [virtual_texture.rs](crates/engine-render-core/src/virtual_texture.rs) · [material_classify.slang](shaders/material_classify.slang) · [material_resolve.slang](shaders/material_resolve.slang) · [virtual_texture.slang](shaders/virtual_texture.slang) |
| 多层 Cluster DAG + 8-Way BVH + 混合 HW/SW 多级 `4×4×4` 体素砖 + 远景体素阴影 | 边界锁定 Garland-Heckbert QEM 半边塌缩构建多层无缝 Cluster DAG（`<=64` 顶点 / `<=124` 三角形 Meshlet）与 8 叉空间 BVH，并为骨骼植被在同一 BVH 内构建 3 级 `4×4×4` 稀疏体素砖层次 DAG（`16³ → 8³ → 4³` 密度/体积不透明度 `opacity_u8` 保持 + 量化原始 UV）；GPU 逐层 Indirect BVH8 遍历与 Per-Cluster Two-Pass Hi-Z 将大砖（`>5.5 px`）路由至硬件 `VK_EXT_mesh_shader`（`brick_mesh/brick_frag.slang`）、小/远砖（`<=5.5 px`）路由至 Compute 软件体素光栅化器（`brick_soft_rast.slang`，消除 2×2 Quad 辅助像素浪费）；远景阴影级联（±720m）直接对植被粗体素砖根执行正交 3D DDA 阴影光栅化（`brick_shadow_mesh/brick_shadow_frag.slang`） | [dag_bvh.rs](crates/engine-assets/src/dag_bvh.rs) · [cluster_occlusion.slang](shaders/cluster_occlusion.slang) · [brick_soft_rast.slang](shaders/brick_soft_rast.slang) · [brick_shadow_frag.slang](shaders/brick_shadow_frag.slang) |
| Two-Pass Hi-Z 遮挡剔除（统一 HW + SW `VisBuffer64` 深度） | 两阶段 Reverse-Z Hi-Z 金字塔直接读取 `vis64_buf` 高 32-bit 深度（`hiz_build.slang`），自动同时涵盖硬件 Mesh/Vertex 与软件 Compute 光栅化遮挡体；5 平面视锥/上帧 Hi-Z 剔除 + 当帧 Hi-Z 补画恢复（零误剔除闪烁），同步输出 Cluster-LOD GPU 需求掩码驱动虚拟几何流式加载 | [hiz_build.slang](shaders/hiz_build.slang) · [render-geometry](crates/render-geometry/src/lib.rs) |
| Virtual Shadow Maps（VSM）与 SVT/几何流式 | 5 级相机中心世界对齐 VSM Clipmap（320 虚拟页 → 256 块 128×128 R32F 物理缓存页池 `2048×2048`，精确太阳方向哈希零漂移无闪烁，静止太阳 100% 缓存命中）+ 8×8 解析梯度 SVT 虚拟纹理反馈（64 KiB 物理瓦片池 + 间接页表）+ 专用 Transfer 队列异步 DMA 与 64 KiB 虚拟几何 `.pages` 工作守恒配额流式推送（`GpuOnly` 原子计数 + 帧末单次 DMA 回读） | [vsm_mark.slang](shaders/vsm_mark.slang) · [vsm_allocate.slang](shaders/vsm_allocate.slang) · [streaming.rs](crates/engine-render-core/src/streaming.rs) |
| 骨骼植被与远景 3D 微体素 | 彻底移除顶点 WPO，全部近景树木与 Nanite Assembly 枝簇采用 4 骨骼层级蒙皮风动（32 组相移骨骼调色板），中远景自动经由多层 DAG 平滑过渡至骨骼绑定多级 `4×4×4` 稀疏体素砖 HW/SW 混合 DDA 光线步进与远景体素阴影，超远地平线由 26 邻域体积 AO 微体素林簇承接 | [foliage.rs](crates/engine-assets/src/foliage.rs) · [brick_mesh.slang](shaders/brick_mesh.slang) |
| 空间流式与 64 KiB Arena | 预分配 64 KiB SoA 内存块、O(1) 实体跨区迁移与零碎片卸载、四态流式驻留 | [engine-world](crates/engine-world/src/world.rs) |
| UAF 动画 + Mover 2.0 | 24D→6D PCA KD-Tree Motion Matching、弹簧阻尼 Inertialization、SkewWarp Motion Warping、并行蒙皮烘焙 | [engine-uaf](crates/engine-uaf/src/traits.rs) · [engine-mover](crates/engine-mover/src/mover.rs) |
| 模块化渲染管线与 RDG | 独立 `render-geometry`（Depth+Vis64）→ `render-material`（6 Bin 延迟材质 + VirtualTexture）→ `render-shadow`（5 级 VSM + 粗 LOD 三角/体素砖阴影）→ `render-lighting` → `render-denoise` → `render-effects`（峡湾高度雾 + 悬崖云雾）→ `render-post`（TAA + ACES + CAS） | [engine-render-core](crates/engine-render-core/src/rdg.rs) · [render_thread.rs](crates/engine-runtime/src/render_thread.rs) |
| Vulkan 1.3 RHI 与 Bindless | 独立 RHI 线程、`VK_EXT_mesh_shader` + 64-bit Buffer Atomics + `vkCmdDispatchIndirect`、Worker 并行 Secondary Command Buffer、专用 Transfer 队列异步 DMA 网格与 64 KiB 虚拟页上传、非阻塞 Swapchain 缩放 | [engine-rhi-vulkan](crates/engine-rhi-vulkan/src/rhi_thread.rs) |
| `gpui` 编辑器界面 | 无锁三缓冲遥测桥接、独立原生 Win32 Vulkan 视口、实时渲染开关与实体检查器 | [engine-ui](crates/engine-ui/src/studio.rs) |

## 实测参考（NVIDIA GeForce RTX 5070 · 1920×1080）

- **Kovir Alpine Fjord（3.2 km × 3.2 km · 625 分块）**：26,435 活跃实体、源场景 49.70M 主通道 / 99.41M 总三角形/帧（含 74 套烘焙 QEM DAG+BVH8 资产 / 10,458 DAG 实例、UE 5.7 Nanite Assembly 英雄云杉、`engine-procgen` 3D 植物学针叶树与 3D Voronoi 红铁矿/玄武岩绝壁、14 套摄影测量模型、100 名 UAF NPC），开启完整 **UE 5.7 解耦 VisBuffer64 + 6 Material Shading Bins + VirtualTextureSystem + 多级 `4×4×4` 稀疏体素砖 HW/SW 混合光栅化 + 远景体素阴影 DDA + Per-Cluster Two-Pass Hi-Z + 5 级 VSM + SVT + 异步 DMA 流式** 实测：**105.3 FPS（9.50 ms/frame，相比前代传统路径 +64.0% 帧率提升）**（GT 8.79 ms · RT 2.56 ms · RHI submit 0.29 ms · GPU slot-wait 1.75 ms · BVH8 遍历 142,877 节点/帧 · 选中 23,330 DAG 组/帧 · 31,590 三角 Meshlet/帧且集群级 Two-Pass Hi-Z 净剔除 **41.0%** · 实时混合 DDA 追踪 **118,205 HW + 54,212 Compute SW `4×4×4` 稀疏体素砖/帧** · 30,828 个 `8×8` 分类材质 Bin Tile/帧 · 89 套独立注册虚拟贴图 · 主通道实际绘制降至 **1.05M 三角/帧（47.3× 缩减）** / 阴影 **2.28M 三角/帧 + 89,722 块远景体素砖/帧** · 1020 帧 1080p30 巡游实测 `Avg dLuma = 0.227/255`）
- **Skybridge Grand Concourse（1.4 km · 110 分块）**：180 名 UAF 蒙皮卡通描边 NPC、2,628 实体、源场景 22.53M 主通道 / 45.07M 总三角形/帧（45 套 DAG+BVH8 资产 / 2,090 实例），全管线实测：**144.1 FPS（6.94 ms/frame）**（GT 2.62 ms · RT 0.45 ms · RHI submit 0.21 ms · BVH8 遍历 86,696 节点/帧 · 26,263 分类材质 Bin Tile/帧 · 7 套独立虚拟贴图 · 主通道实际绘制降至 **2.56M 三角/帧（8.8× 缩减）** / 阴影 **3.66M 三角/帧 + 1,581 块远景体素砖/帧**）

## 目录结构

- `crates/`：20 个解耦核心、程序化资产与渲染模块 crate
- `apps/citadel-studio/`：可执行 Studio 与场景装配入口
- `shaders/`：Slang 着色器（Bindless + BDA 统一 ABI）
- `assets/`：自包含分发资产与原作者许可署名（详见 [资产清单](assets/README.md)）
- `captures/`：实验关键帧截图（大体积 `.mp4` / `.gif` 视频由 `.gitignore` 忽略）
- `docs/`：引擎架构方案与接口设计文档
