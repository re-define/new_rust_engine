# render-ngx · 可选 NVIDIA NGX（DLAA / DLSS / 光线重建 RR）Vulkan 提供者

[模块索引](../modules.md) · [包清单](../../crates/render-ngx/Cargo.toml) · [DLSS 与光线重建专题](../lighting/reconstruction.md) · [render-post](render-post.md) · [engine-rhi-vulkan](engine-rhi-vulkan.md)

## 1. 模块作用与定位

`render-ngx` 是独立封装 **NVIDIA NGX Vulkan SDK**（DLAA、DLSS 超分辨率与 DLSS-RR 光线重建）的可选外部重建插件包：
1. **默认构建零 SDK 与零 `ash` 负担**：`sdk = ["dep:cc", "dep:ash"]`；不启用 `sdk` 特性时，不编译 C++ 桥接层、不链接任何闭源 `.lib`/`.dll` 也不引入 `ash`，仅通过 `create()` 返回明确构建指引以触发引擎原生 TAA 回退。
2. **极窄原生互操作与彻底运行时解耦**：`engine-runtime`、`engine-render-core` 与 `render-post` 均不依赖 `render-ngx`；仅在顶层宿主组合根 [apps/citadel-studio/src/packages.rs](../../apps/citadel-studio/src/packages.rs) 中通过工厂函数注入，内部经 `engine_rhi_vulkan::vulkan_interop` 极窄逃生口与 `ExtensionRequest`（接收 `NativeDeviceProbe::Vulkan`）/`ReconstructionProvider` 两个 trait 接入。
3. **生产级生命周期与同帧热回退**：RAII 管理 NGX 会话与 `VulkanDevice` 引用，销毁前强制 `device.wait_idle()`；若驱动或 SDK 在运行期返回异常，立即锁存失败状态并由 RHI 在同一帧内自动插入屏障回退至原生计算着色器，绝不黑屏或崩溃。

---

## 2. 核心架构与文件布局

| 文件 | 作用与关键机制 |
| --- | --- |
| [build.rs](../../crates/render-ngx/build.rs) | 仅在启用 `sdk` 特性且为 `x86_64-pc-windows-msvc`、同时检测到 `NGX_SDK_ROOT`（默认 `../../target/ngx-sdk`）与 `VULKAN_SDK` 时发出 `cfg(has_ngx)`，用 `cc` 以 C++17 编译 `src/bridge.cpp` 并链接 `nvsdk_ngx_{d,s}.lib`、`advapi32`、`user32` |
| [setup.ps1](../../crates/render-ngx/setup.ps1) | 可选本地安装脚本：拉取锁定版本的 NVIDIA DLSS SDK 并校验 SHA256 与 Authenticode 数字签名 |
| [src/lib.rs](../../crates/render-ngx/src/lib.rs) | 唯一公开工厂函数 `pub fn create(ReconstructionRequest) -> Result<Box<dyn ReconstructionProvider>>`；无 `has_ngx` 时返回明确构建指引错误 |
| [src/native.rs](../../crates/render-ngx/src/native.rs) (`#[cfg(has_ngx)]`) | Rust FFI 封装：带编译期大小断言的 `Image`(32B) 与 `Frame`(464B)、`Session`（搜索 `NGX_RUNTIME_DIR`/可执行目录/`NGX_SDK_ROOT` 定位 `nvngx_dlss*.dll`，经 `vulkan_interop` 取得原生句柄与同步初始化提交，析构前 `wait_idle`）与 `Provider`（`Mutex<Session>` 实现 `ExtensionRequest` 与 `ReconstructionProvider`，`jitter_phases() = 32`） |
| [src/bridge.cpp](../../crates/render-ngx/src/bridge.cpp) | C ABI 桥接层（`nre_ngx_{open,close,extensions,init,size,create,record}`），封装 `nvsdk_ngx_helpers_vk.h` / `nvsdk_ngx_helpers_dlssd_vk.h`，锁定 DLSS-RR 至 Render Preset E 以规避驱动隐患 |

---

## 3. 启动协商与帧内执行流程

```mermaid
sequenceDiagram
  participant APP as citadel-studio (packages.rs)
  participant RT as engine-runtime (EngineRuntime)
  participant NGX as render-ngx (Provider)
  participant VK as engine-rhi-vulkan (VulkanDevice / RhiThread)
  participant POST as render-post (ImageReconstruction)

  APP->>RT: EngineConfig.reconstruction_factory = Some(render_ngx::create)
  RT->>NGX: create(request) → 打开 nvngx_dlss*.dll
  RT->>VK: VulkanDevice::with_extensions(NGX as ExtensionRequest)
  VK->>NGX: device_extensions(NativeDeviceProbe::Vulkan)
  NGX-->>VK: 返回 NGX 所需实例与设备 Vulkan 扩展名
  RT->>NGX: Provider::initialize(device, output_extent)
  NGX->>VK: vulkan_interop::immediate_submit_raw(nre_ngx_create) → 返回协商内部渲染尺寸
  Note over POST,VK: 每帧渲染阶段
  POST->>VK: 经 RDG 发出 ExternalDispatch (ExternalWrite → taa_history_next)
  VK->>NGX: RhiThread::record_pass 调用 Provider::record(CommandBufferHandle, frame) → nre_ngx_record
  alt 运行时 SDK 异常
    VK->>VK: 锁存失败标记 + 插入内存屏障 + 同帧回退原生计算管线
  end
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接工作区依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md)（`vulkan_interop`） |
| 外部依赖 | `anyhow`；`ash` 仅在 `--features sdk` 时可选启用；构建依赖 `cc` 仅在 `--features sdk` 时可选启用 |
| 上层使用者 | 仅 [citadel-studio](citadel-studio.md)（通过 `dlss = ["render-ngx/sdk"]` 特性桥接） |

---

## 5. 启用与验证命令

```powershell
# 核对默认构建零 ash / cc 依赖
cargo tree --locked -p render-ngx -e normal --depth 1
# 1. 下载并校验 NVIDIA DLSS SDK 到 target/ngx-sdk
.\crates\render-ngx\setup.ps1
# 2. 开启 dlss 特性构建 Studio（需设置 $env:VULKAN_SDK）
cargo build --release --locked -p citadel-studio --features dlss
# 3. 运行 DLAA / DLSS / 光线重建 (RR)
.\target\release\citadel-studio.exe --scene afterlight --aa dlaa
.\target\release\citadel-studio.exe --scene afterlight --aa dlss --denoise rr
```
