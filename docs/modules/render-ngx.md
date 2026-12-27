# `render-ngx` — NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生 C++17 桥接器

- **所属层级**：Layer 3 — 去中心化渲染特性层（Optional Native Hardware Upscaling & Ray Reconstruction Plugin Crate）
- **Crate 路径**：`crates/render-ngx`
- **工作区依赖**：`engine-render-core`（可选特性 `sdk = ["dep:cc", "dep:ash", "dep:engine-rhi-vulkan"]`，默认无 SDK 构建零 `engine-rhi-vulkan` / `ash` 依赖）；**全工作区唯一因原生 C++ Vulkan SDK 互操作而在 `sdk` 特性下引入 `engine-rhi-vulkan` 的 `render-*` 包**。

---

## 1. 模块职责与优雅降级架构

`render-ngx` 通过可选编译期特性 `sdk`（由 `citadel-studio --features dlss` 开启）将 NVIDIA NGX / Streamline SDK 接入引擎的抽象重构契约：

1. **设备启动前扩展协商（`ExtensionRequest`）**：`render_ngx::extensions()` 在 `VulkanDevice` 创建前通过 `NativeDeviceProbe::Vulkan` 向 NGX 查询所需的全部 Vulkan Instance 与 Device 扩展名列表。
2. **统一 `ReconstructionProvider` 实现**：同时支持 **DLAA**（原生分辨率深度学习抗锯齿）、**DLSS Super Resolution**（`Quality / Balanced / Performance / UltraPerformance`）与 **DLSS Ray Reconstruction（DLSS-RR / DLSSD）**，提供 32 相位 Halton 亚像素抖动序列。
3. **无 SDK / 非 RTX 环境零侵入优雅回退**：当未开启 `sdk` 特性或运行机器缺少 `nvngx_dlss.dll` / `nvngx_dlssd.dll` 时，返回明确诊断错误并由 `EngineRuntime` 自动无缝回退至 `render-post` 的原生 GCS Catmull-Rom TAA。

---

## 2. 真实源码目录结构与 C FFI ABI

```text
crates/render-ngx/
├── build.rs        # 开启 --features sdk 时探测 NGX_SDK_ROOT 与 VULKAN_SDK，编译 C++17 bridge.cpp 并注入 cfg(has_ngx)
├── setup.ps1       # 开发者本地 NGX SDK 环境变量与运行时 DLL 校验脚本
└── src/
    ├── lib.rs      # extensions() 与 create() 公共门面 (含无 SDK 降级桩)
    ├── native.rs   # Rust <-> C FFI 封装、运行时 DLL 目录解析与 ReconstructionProvider 生命周期管理
    └── bridge.cpp  # C++17 NVSDK_NGX_VULKAN 初始化、特性创建与 EvaluateFeature 录制实现
```

- **双端静态大小锁定的 C FFI ABI（`native.rs` $\leftrightarrow$ `bridge.cpp`）**：
  - `Image`（`#[repr(C)]`，**32 B**）：`VkImage` + `VkImageView` + `VkFormat` + `width: u32` + `height: u32` + `padding: u32`。
  - `Frame`（`#[repr(C)]`，**464 B**）：10 张输入/输出与光线引导图像描述符（`color, output, depth, motion, diffuse, specular, normals, distance, diffuse_distance, disocclusion` = 320 B）+ `world_to_view: [f32; 16]` (64 B) + `view_to_clip: [f32; 16]` (64 B) + `jitter: [f32; 2]` (8 B) + `milliseconds: f32` (4 B) + `reset: u32` (4 B)。
- **驱动稳定性保护**：针对 DLSS Ray Reconstruction 在部分 Vulkan 驱动版本上的内部 Clear 冒险，`bridge.cpp` 显式锁定 **Render Preset E**，并将 `render-post::ReconstructionGuides` 生成的 6 张光线引导图直通注入 `NVSDK_NGX_VULKAN_EvaluateFeature_C`。

---

## 3. 相关文档

- 重构引导图生成与原生 TAA 回退路径：[render-post.md](render-post.md)
- Vulkan 原始句柄窄互操作层（`vulkan_interop.rs`）：[engine-rhi-vulkan.md](engine-rhi-vulkan.md)
