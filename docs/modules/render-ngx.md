# `render-ngx` — NGX 重构桥接与失效回退

- **所属层级**　Layer 3
- **Crate 路径**　`crates/render-ngx`
- **实现入口**　[lib.rs](../../crates/render-ngx/src/lib.rs) · [native.rs](../../crates/render-ngx/src/native.rs)

## 职责与边界

这里封装 NGX SDK 的可选接入和原生 ABI。宿主决定编译特性与启动参数，后处理通过统一重构协议消费能力，不直接保留 SDK 对象。

- **工作区依赖**　`engine-render-api`（可选特性 `sdk = ["dep:cc", "dep:ash", "dep:engine-rhi-vulkan"]`，边界规则见 [contracts-and-interfaces.md](../contracts-and-interfaces.md)）

## 数据流与生命周期

构建时探测头文件与库。启动后按设备协商能力，为视口配置特性资源。录制时校验布局、尺寸和历史，失败需让当帧走可用的重构路径。销毁前等待最后一次设备引用退役。

### 构建、启动协商与回退

宿主在 `EngineConfig::reconstruction_factory` 中注册 `render_ngx::create`。默认构建不链接 NGX；`cargo build --release -p citadel-studio --features dlss` 启用 `render-ngx/sdk`，在 Win64 MSVC 下编译 C++17 桥接。`build.rs` 探测 `NGX_SDK_ROOT`（默认 `target/ngx-sdk`）与 `VULKAN_SDK`，检查三个直接包含的 NGX 头文件、与 CRT 匹配的静态库（`nvsdk_ngx_s` / `nvsdk_ngx_d`）及 Vulkan 头文件，仅对实际存在的文件注册构建监视；缺失时输出告警并回退至无 SDK 入口（补装 SDK 后可设置 `NGX_SDK_ROOT` 触发重新探测）。`crates/render-ngx/setup.ps1` 提供固定版本 SDK 的安装与提交/摘要/签名校验。

1. **扩展发现**　`EngineRuntime::create_device` 仅在请求超分或光线重建时调用工厂。`Provider` 实现 `ExtensionRequest`，先查实例扩展，再经 `NativeDeviceProbe::Vulkan` 查物理设备扩展并立即复制 SDK 返回列表。
2. **特性创建与抖动**　`ReconstructionProvider::initialize` 固定输出尺寸、向 SDK 查询最优输入分辨率并录制创建命令。超分 `Native` 质量对应 DLAA，其余质量对应 DLSS-SR；光线重建对应 DLSS-RR。提供者声明 32 个抖动相位，由 `engine-render-api` 计算 Halton 偏移。
3. **运行时 DLL 查找**　优先检查绝对路径 `NGX_RUNTIME_DIR`，其次检查可执行文件目录，最后从 `NGX_SDK_ROOT` 或开发树 `target/ngx-sdk` 解析 `lib/Windows_x86_64/rel`（SR/DLAA 需 `nvngx_dlss.dll`，RR 需 `nvngx_dlssd.dll`）。传给 SDK 的两个 UTF-16 路径缓冲保留至会话关闭，规范化 Windows 长路径时保留 UNC 共享根与原始 UTF-16 码元。
4. **回退与析构顺序**　启动协商失败时 `EngineRuntime` 报告原因并重建原生 TAA 设备；录制中求值失败时标记提供者失效并切换预先声明的计算回退，分辨率不同的后续帧走 `SpatialResolve`。会话由互斥锁串行访问，释放时先 `wait_idle`（报告等待失败），再依次释放 `feature`、`params`、`caps` 与 `NVSDK_NGX_VULKAN_Shutdown1`。

###  C FFI ABI

- **源码分工**　`src/lib.rs`（`create()` 公共入口与无 SDK 诊断）、`src/native.rs`（Rust/C FFI、DLL 目录解析与 `ReconstructionProvider` 生命周期）、`src/bridge.cpp`（C++17 `NVSDK_NGX_VULKAN` 初始化、特性创建与求值录制）、`build.rs`、`crates/render-ngx/setup.ps1`。
- **C FFI ABI（`src/native.rs` $\leftrightarrow$ `src/bridge.cpp`）**　双端编译期 `assert!` / `static_assert` 锁定 `Image`（32 B：`VkImage`/`VkImageView`/`VkFormat`/`width`/`height`/`padding`）与 `Frame`（464 B：10 张图像描述符 + `world_to_view` + `view_to_clip` + `jitter` + `milliseconds` + `reset`）的大小与关键偏移（摘要见 [data-structures-and-abi.md](../data-structures-and-abi.md)）。
- **求值与预设**　DLSS-RR 在 `src/bridge.cpp` 锁定 **Render Preset E** 以规避部分 Vulkan 驱动上的首次求值内部 Clear 冒险，将 `render-post::ReconstructionGuides` 的 6 张引导图经 `NGX_VULKAN_EVALUATE_DLSSD_EXT` 传入（DLSS-SR / DLAA 走 `NGX_VULKAN_EVALUATE_DLSS_EXT`）。

## 修改与扩展

升级 SDK 要核对构建探测、运行库、桥接结构两端字段和能力标志。新增模式要同步尺寸限制、抖动、运动缩放、重置条件及失败回执。

## 验证与排障

在仓库根目录运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu -Dlss`。

分别测试带 SDK 和不带 SDK 的构建。记录实际采用的重构路径，检查尺寸热切、失效重试和关停。设备不满足条件时记下回退原因。

### 验证

- SDK 路径单测：`cargo test -p render-ngx --features sdk`（校验本地盘符与 UNC 长路径转换）。
- 真机验证：`cargo test -p engine-gpu-tests --features dlss --test gpu_suite ngx_evaluates_both_resolutions_and_resets_on_camera_cuts -- --ignored --test-threads=1`（覆盖 DLAA/SR/RR 分辨率切换、求值、切镜重置与释放）。

### 关联文档

- 重构引导图生成、原生 TAA 回退与 HUD：[render-post.md](render-post.md)
- Vulkan 原始句柄互操作层：[engine-rhi-vulkan.md](engine-rhi-vulkan.md)
