# render-ngx · 可选 NVIDIA NGX（DLAA / DLSS / 光线重建 RR）Vulkan 提供者

[模块索引](../modules.md) · [包清单](../../crates/render-ngx/Cargo.toml) · [DLSS 与光线重建专题](../lighting/reconstruction.md) · [render-post](render-post.md)

## 1. 模块作用与定位

`render-ngx` 是独立封装 **NVIDIA NGX Vulkan SDK**（DLAA、DLSS 超分辨率与 DLSS-RR 光线重建）的可选外部重建插件包：
1. **默认构建零 SDK 负担**：不启用 `sdk` 特性时，不编译 C++ 桥接层也不链接任何闭源 `.lib`/`.dll`，仅提供优雅的错误提示以触发引擎原生 TAA 回退。
2. **彻底与核心运行时解耦**：`engine-runtime`、`engine-render-core` 与 `render-post` 均不依赖 `render-ngx`；仅在顶层宿主组合根 [apps/citadel-studio/src/packages.rs](../../apps/citadel-studio/src/packages.rs) 中按工厂函数注入，通过 `ExtensionRequest` 与 `ReconstructionProvider` 两个 trait 接入。
3. **生产级生命周期与同帧热回退**：RAII 管理 NGX 会话与 `VulkanDevice` 引用，销毁前强制 `device.wait_idle()`；若驱动或 SDK 在运行期返回异常，立即锁存失败状态并由 RHI 在同一帧内自动插入屏障回退至原生计算着色器，绝不黑屏或崩溃。

---

## 2. 核心架构与文件布局

| 文件 | 作用与关键机制 |
| --- | --- |
| [build.rs](../../crates/render-ngx/build.rs) | 仅在 `x86_64-pc-windows-msvc` 且启用 `sdk` 特性、同时检测到 `NGX_SDK_ROOT`（默认 `../../target/ngx-sdk`）与 `VULKAN_SDK` 时发出 `cfg(has_ngx)`，编译 `src/bridge.cpp` 并链接 `nvsdk_ngx_{d,s}.lib` |
| [setup.ps1](../../crates/render-ngx/setup.ps1) | 可选本地安装脚本：拉取锁定版本的 NVIDIA DLSS SDK (`v310.9.16`) 并校验 SHA256 与 Authenticode 数字签名 |
| [src/lib.rs](../../crates/render-ngx/src/lib.rs) | 唯一公开工厂函数 `pub fn create(ReconstructionRequest) -> Result<Box<dyn ReconstructionProvider>>`；无 `has_ngx` 时返回明确构建指引错误 |
| [src/native.rs](../../crates/render-ngx/src/native.rs) (`#[cfg(has_ngx)]`) | Rust FFI 封装：带编译期大小断言的 `Image`(32B) 与 `Frame`(464B)、`Session`（搜索 `NGX_RUNTIME_DIR`/可执行目录/`NGX_SDK_ROOT` 定位 `nvngx_dlss*.dll`，析构前 `wait_idle`）与 `Provider`（`Mutex<Session>` 实现 `ExtensionRequest` 与 `ReconstructionProvider`） |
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
  NGX-->>VK: 返回 NGX 所需实例与设备 Vulkan 扩展名
  RT->>NGX: Provider::initialize(device, output_extent)
  NGX->>VK: immediate_submit(nre_ngx_create) → 返回协商内部渲染尺寸
  Note over POST,VK: 每帧渲染阶段
  POST->>VK: 经 RDG 发出 ExternalDispatch (ExternalWrite → taa_history_next)
  VK->>NGX: RhiThread::record_pass 调用 Provider::record(cmd, frame) → nre_ngx_record
  alt 运行时 SDK 异常
    VK->>VK: 锁存失败标记 + 插入内存屏障 + 同帧回退原生计算管线
  end
```

---

## 4. 工作区依赖与边界

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 外部依赖 | `anyhow`、`ash`；构建依赖 `cc`（仅 `sdk` 特性可选启用） |
| 上层使用者 | 仅 [citadel-studio](citadel-studio.md)（通过 `dlss = ["render-ngx/sdk"]` 特性桥接） |

---

## 5. 启用与验证命令

```powershell
# 1. 下载并校验 NVIDIA DLSS SDK 到 target/ngx-sdk
.\crates\render-ngx\setup.ps1
# 2. 开启 dlss 特性构建 Studio（需设置 $env:VULKAN_SDK）
cargo build --release --locked -p citadel-studio --features dlss
# 3. 运行 DLAA / DLSS / 光线重建 (RR)
.\target\release\citadel-studio.exe --scene afterlight --aa dlaa
.\target\release\citadel-studio.exe --scene afterlight --aa dlss --denoise rr
```
