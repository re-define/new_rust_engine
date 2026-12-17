# render-ngx · 可选的 Vulkan 图像重建后端

[模块索引](../modules.md) · [包清单](../../crates/render-ngx/Cargo.toml) · [渲染架构](../rendering.md) · [光照手册](../lighting/README.md) · [读执行图](../lighting/passes.md)

[Studio 注册](../../apps/citadel-studio/src/packages.rs#L77)给运行时一个工厂。场景与光照系统只提供通用信号。这个包处理厂商扩展、会话和命令录制。想知道哪些降噪阶段被接管、导引各自代表什么，先读[图像重建](../lighting/reconstruction.md)。

## 如何决定使用哪种重建

[模式映射](../../crates/render-ngx/src/native.rs#L287)把超分请求交给 SR，原生尺寸的 SR 对应 DLAA，光线重建交给 RR。RR 可按原生尺寸或缩放尺寸输出。一次 RR 求值负责所选尺寸下的联合重建，不需要再叠一次 TAA 或 SR。本包没有录制帧生成。

## 安装与发现

普通构建无须 SDK。以下针对本仓库的 Win64 MSVC 接入。

1. [构建检查](../../crates/render-ngx/build.rs#L8)只在包功能 `sdk` 生效时编译桥接层，Studio 通过 `dlss` 转发。`VULKAN_SDK` 应指向含 `Include/vulkan/vulkan.h` 的 SDK。`NGX_SDK_ROOT` 指向含 `include` 和 `lib/Windows_x86_64` 的目录，开发默认位置为 `target/ngx-sdk`。
2. 已有 SDK 可直接指定目录。若选择[可选安装脚本](../../crates/render-ngx/setup.ps1)，先核对所用 SDK 许可。它固定检出版本，检查头文件、库哈希与 DLL 签名。Cargo 构建和引擎启动都不会替你下载 SDK。
3. [运行时搜索](../../crates/render-ngx/src/native.rs#L78)优先采用显式指定的绝对路径 `NGX_RUNTIME_DIR`，否则依次看可执行文件旁和 SDK 的 `lib/Windows_x86_64/rel`。SR 与 DLAA 查 `nvngx_dlss.dll`，RR 查 `nvngx_dlssd.dll`。
4. 编译条件不齐时仍可能构建成功。[工厂入口](../../crates/render-ngx/src/lib.rs#L10)会报告缺少后端，[运行时](../../crates/engine-runtime/src/runtime.rs#L429)会进行原生恢复。启动后要检查实际的后端名和输入尺寸。

```powershell
# 仅在准备使用项目提供的固定版 SDK 时运行安装脚本
.\crates\render-ngx\setup.ps1
cargo build --release --locked -p citadel-studio --features dlss
.\target\release\citadel-studio.exe --scene afterlight --denoise rr --aa dlss --benchmark 120
```

## 从创建到释放

1. [打开会话](../../crates/render-ngx/src/native.rs#L132)保存数据目录和运行库搜索路径。[发现信息](../../crates/render-ngx/src/bridge.cpp#L63)为此自定义引擎填写项目标识。[扩展请求](../../crates/render-ngx/src/native.rs#L307)先查实例扩展，选择物理设备后再查设备扩展。
2. [初始化](../../crates/render-ngx/src/native.rs#L207)绑定设备、查询能力与合适的输入尺寸，校验后通过一次初始化提交创建实例。渲染核心使用返回的尺寸准备可见性和光照目标。最终显示、泛光与交换链沿用输出尺寸。
3. 每帧[后处理](../../crates/render-post/src/reconstruct.rs#L137)登记图像访问。[提供者](../../crates/render-ngx/src/native.rs#L331)在引擎已经开始录制的命令缓冲区上，把图像、视图、格式、范围和尺寸传给[桥接求值](../../crates/render-ngx/src/bridge.cpp#L153)。运动已经指向前一帧，以输入像素为单位。抖动偏移和切镜重置单独传入。
4. 最后一个会话引用释放时，[Rust 侧](../../crates/render-ngx/src/native.rs#L121)等待已绑定设备空闲，[C++ 侧](../../crates/render-ngx/src/bridge.cpp#L30)依次释放已创建的功能、参数与 SDK 设备会话。正常逐帧录制无需这次等待。

## 为什么单独指定 RR 预设

[预设 E](../../crates/render-ngx/src/bridge.cpp#L125)保留了此前 Vulkan 驱动环境下规避首次求值内部清除冲突的选择。它只约束当前后端。引擎侧仍需声明 `ExternalWrite` 并覆盖输出图像可能发生的传输及计算写入。升级 SDK 或驱动后，首帧同步检查、冷启动画质和切镜都值得复测。

## 如何判断真的在工作

* 构建成功只说明生成了程序。查看日志中的 `Dlaa`、`DlssSuperResolution` 或 `DlssRayReconstruction`，再看[成功录制计数与失败标志](../../crates/engine-render-core/src/reconstruction.rs#L162)。计数增加表示录制成功，GPU 是否执行完还要看提交与完成情况。
* 启动失败回到原生配置。录制期间失败时，[恢复处理](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs#L60)补屏障并用空间采样覆盖这一帧。后续装配读取[有效请求](../../crates/engine-render-core/src/reconstruction.rs#L172)，恢复本地路径。若目标已按较小尺寸分配，还需要空间放大。
* 更换实现时遵守[提供者接口](../../crates/engine-render-core/src/reconstruction.rs#L71)，让工厂负责扩展与能力协商，逐帧回调只录制约定工作。所声明的图像范围、读写和布局要与回调实际操作相符。

## 工作区依赖

| 关系 | 包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

## 验证

[会话测试](../../crates/render-ngx/src/lib.rs#L34)检查创建和释放。[切镜测试](../../apps/citadel-studio/src/capture/tests/optics/reconstruction.rs#L180)在不同尺寸下验证求值。需兼容设备、SDK 与运行库。检查测试名称确实出现，防止条件编译后匹配零项。

```powershell
cargo test --release --locked -p render-ngx --features sdk create_and_release_each_mode -- --ignored --test-threads=1
cargo test --release --locked -p citadel-studio --features dlss ngx_evaluates_both_resolutions -- --ignored --test-threads=1
```
