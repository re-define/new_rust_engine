# `render-ngx` — NVIDIA NGX DLAA / DLSS-SR / DLSS-RR 原生 C++17 桥接器

- **所属层级**：Layer 3 — 去中心化渲染特性层（Optional Native Hardware Upscaling & Ray Reconstruction Plugin Crate）
- **Crate 路径**：`crates/render-ngx`
- **工作区依赖**：`engine-render-api`（可选特性 `sdk = ["dep:cc", "dep:ash", "dep:engine-rhi-vulkan"]`，默认无 SDK 构建零 `engine-rhi-vulkan` / `ash` / `engine-render-core` 依赖）；**全工作区唯一因原生 C++ Vulkan SDK 互操作而在 `sdk` 特性下引入 `engine-rhi-vulkan` 的 `render-*` 包**。

---

## 1. 启动协商与回退

宿主在 `EngineConfig::reconstruction_factory` 中注册 `render_ngx::create`。默认构建不链接 NGX。`cargo build --release -p citadel-studio --features dlss` 会启用 `render-ngx/sdk`，由 Win64 MSVC 编译 C++17 桥接。`build.rs` 检查直接包含的三个 NGX 头、与 CRT 匹配的静态库以及 Vulkan 头，确实存在的文件才参与构建监视。缺少上述文件会给出诊断并保留无 SDK 入口。若已在缺文件时构建过，首次补装 SDK 后可设置 `NGX_SDK_ROOT` 触发重新探测。

1. `EngineRuntime::create_device` 仅在请求超分或光线重建时调用工厂。`Provider` 直接实现 `ExtensionRequest`，先查询实例扩展，再使用 `NativeDeviceProbe::Vulkan` 查询物理设备扩展，并立即复制 SDK 返回的名称。
2. `ReconstructionProvider::initialize` 固定输出尺寸，向 SDK 查询输入分辨率并录制创建命令。超分使用原生质量时为 DLAA，其他质量为 DLSS-SR。光线重建使用 DLSS-RR。提供者声明 32 个抖动相位，由 `engine-render-api` 计算 Halton 偏移。
3. 运行时优先使用绝对目录 `NGX_RUNTIME_DIR`，随后检查程序所在目录，再从 `NGX_SDK_ROOT` 或开发环境 `target/ngx-sdk` 解析 `lib/Windows_x86_64/rel`。SR 和 DLAA 需要 `nvngx_dlss.dll`，RR 需要 `nvngx_dlssd.dll`。两个传给 SDK 的路径缓冲均保留到会话结束，转换 Windows 长路径时保留 UNC 共享根与 UTF-16 名称。
4. 启动协商失败时 `EngineRuntime` 报告原因并重新创建原生 TAA 设备。录制中求值出错时 `Reconstruction` 标记提供者失败并使用预先声明的计算回退，输入与输出分辨率不同的后续帧走 `SpatialResolve`。会话由互斥锁串行访问，关闭时等待设备空闲，报告等待失败，并按特性、参数、能力表、SDK 的次序释放资源。

---

## 2. 真实源码目录结构与 C FFI ABI

```text
crates/render-ngx/
├── build.rs        # 开启 --features sdk 时探测 NGX_SDK_ROOT 与 VULKAN_SDK，编译 C++17 bridge.cpp 并注入 cfg(has_ngx)
├── setup.ps1       # 显式安装固定版本 SDK，核对提交、二进制摘要和 NVIDIA 签名
└── src/
    ├── lib.rs      # create() 公共入口与缺少 SDK 时的诊断
    ├── native.rs   # Rust <-> C FFI 封装、运行时 DLL 目录解析与 ReconstructionProvider 生命周期管理
    └── bridge.cpp  # C++17 NVSDK_NGX_VULKAN 初始化、特性创建与 EvaluateFeature 录制实现
```

- **双端编译期校验大小和关键偏移的 C FFI ABI（`native.rs` $\leftrightarrow$ `bridge.cpp`）**：
  - `Image`（`#[repr(C)]`，**32 B**）：`VkImage` + `VkImageView` + `VkFormat` + `width: u32` + `height: u32` + `padding: u32`。
  - `Frame`（`#[repr(C)]`，**464 B**）：10 张输入/输出与光线引导图像描述符（`color, output, depth, motion, diffuse, specular, normals, distance, diffuse_distance, disocclusion` = 320 B）+ `world_to_view: [f32; 16]` (64 B) + `view_to_clip: [f32; 16]` (64 B) + `jitter: [f32; 2]` (8 B) + `milliseconds: f32` (4 B) + `reset: u32` (4 B)。
  - `Image.format` 和 `padding` 分别位于字节 16、28。`Frame.diffuse`、`disocclusion`、两个矩阵、`jitter` 和 `reset` 的偏移依次为 128、288、320、384、448 和 460。
- **驱动稳定性保护**：针对 DLSS Ray Reconstruction 在部分 Vulkan 驱动版本上的内部 Clear 冒险，`bridge.cpp` 显式锁定 **Render Preset E**，并将 `render-post::ReconstructionGuides` 生成的 6 张光线引导图直通注入 `NVSDK_NGX_VULKAN_EvaluateFeature_C`。

---

## 3. 验证

`cargo test -p render-ngx --features sdk` 在可用 SDK 构建下验证本地盘符和 UNC 路径处理。四种请求的创建、求值、镜头切换、释放统一由真机套件 `cargo test -p engine-gpu-tests --features dlss --test gpu_suite ngx_evaluates_both_resolutions_and_resets_on_camera_cuts -- --ignored --test-threads=1` 验证。

## 4. 相关文档

- 重构引导图生成、原生 TAA 回退与重建后的 HUD：[render-post.md](render-post.md)
- Vulkan 原始句柄窄互操作层（`vulkan_interop.rs`）：[engine-rhi-vulkan.md](engine-rhi-vulkan.md)
