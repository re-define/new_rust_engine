# `render-ngx` — NGX 重构桥接与失效回退

- **所属层级**　Layer 3
- **Crate 路径**　[`crates/render-ngx`](../../crates/render-ngx/Cargo.toml)
- **实现入口**　[工厂](../../crates/render-ngx/src/lib.rs) · [运行库查找](../../crates/render-ngx/src/paths.rs) · [Rust 会话](../../crates/render-ngx/src/native.rs) · [C++ 桥接](../../crates/render-ngx/src/bridge.cpp)

## 职责与边界

宿主把 `render_ngx::create` 注册到 `EngineConfig::reconstruction_factory`。[运行时](../../crates/engine-runtime/src/runtime.rs)仅在请求超分或光线重构时调用。默认构建不链接 NGX，工厂会报告缺失的构建条件，运行时保留原生 TAA 和已配置的降噪器。

本包依赖 [engine-render-api](engine-render-api.md) 的 `ReconstructionProvider`。只有 `sdk` 特性引入 `cc`、`ash` 与 `engine-rhi-vulkan`。[后处理](render-post.md)只提交重构帧和备用计算命令，SDK 对象由会话持有。

## 数据流与生命周期

### 编译与部署

在 Win64 MSVC 上执行 `cargo build --release -p citadel-studio --features dlss` 时，[构建脚本](../../crates/render-ngx/build.rs)从 `NGX_SDK_ROOT`（默认 `target/ngx-sdk`）和 `VULKAN_SDK` 查找头文件与匹配 CRT 的静态库。缺少依赖时构建会告警并保留无 SDK 入口。补装后可设置 `NGX_SDK_ROOT` 触发重新探测。[安装脚本](../../crates/render-ngx/setup.ps1)固定 SDK 版本并检查提交、摘要和签名。

DLAA 与 DLSS-SR 需要 `nvngx_dlss.dll`，DLSS-RR 需要 `nvngx_dlssd.dll`。[运行库查找](../../crates/render-ngx/src/paths.rs)按以下规则选择目录。

1. 显式指定 `NGX_RUNTIME_DIR` 时，只接受含所需 DLL 的绝对目录。路径错误会报告失败，避免开发机的 SDK 掩盖部署问题。
2. 未指定时先查可执行文件所在目录。发布目录可随 EXE 携带 DLL，启动工作目录不影响这一步。
3. 开发环境最后检查 `NGX_SDK_ROOT` 或 EXE 祖先目录下的 `target/ngx-sdk`，再解析其 `lib/Windows_x86_64/rel` 子目录。

运行库与可写数据目录分开。会话在 `LOCALAPPDATA` 下创建 `NewRustEngine/NGX`，缺失该环境变量时使用系统临时目录。传给 SDK 的两个 UTF-16 缓冲保持到会话关闭，处理长路径前缀时保留 UNC 共享根和原始码元。

### 协商、录制与退役

1. `Provider` 经 `ExtensionRequest` 依次查询实例与物理设备扩展，在下一次 SDK 调用前复制列表。会话保留设备引用，输出每边至少 32 像素。
2. `Session::initialize` 查询最优输入尺寸，先调用 [`ReconstructionRequest::validate_input_size`](../../crates/engine-render-api/src/reconstruction.rs)，再录制特性创建。每边须至少 16 像素且不超过输出，`Native` 质量还须输入输出等大。主机发布会话前对所有提供者复核同一条件。超分的 `Native` 质量使用 DLAA，其余质量使用 DLSS-SR。光线重构使用 DLSS-RR。会话固定尺寸，提供 32 相位 Halton 抖动。
3. [重构引导](../../crates/render-post/src/reconstruct.rs)提供反向深度与去抖后的当前到上一帧运动，单位为输入像素，桥接层缩放系数为 1。RR 还读取六张光线引导图及无抖动投影矩阵。首帧和切镜通过 `reset` 失效。RR 固定使用 Preset E，规避已观察到的 Vulkan 首次求值清除冲突。
4. 启动失败时运行时重建原生设备。录制失败时当帧运行预留的全屏空间回退，提供者持续失效。后续异分辨率帧走 `SpatialResolve`，等分辨率帧回到原生 TAA 或拷贝。检查 `failed()` 和 `evaluations()` 判断是否真正求值成功，仅有提供者名称不够。
5. 录制由互斥锁串行化。关闭时先 `wait_idle` 并报告等待错误，再释放 `feature`、`params`、`caps` 和已初始化设备的 NGX 会话。协商中途失败也沿这条路径清理已取得的对象。

## 修改与扩展

升级 SDK 时同步检查构建探测、运行库查找和 C++17 调用参数。Rust 与 C++ 两端以编译期断言约束 [`Image` 和 `Frame` 的大小与关键偏移](../data-structures-and-abi.md)。新增模式时核对输入尺寸、引导图顺序、运动方向、重置条件，以及求值失败后的全帧输出。

## 验证与排障

- 在 Windows 上运行 `cargo test -p render-ngx`。无 SDK 也会检查本地盘符、UNC 长路径、非 Unicode 名称、EXE 旁的运行库优先级和错误覆盖路径。
- 运行 `cargo test -p engine-render-api reconstruction` 检查协商尺寸边界。运行 `cargo test -p render-ngx --features sdk` 时检查构建告警，确认是否真的编入桥接层。
- 在已准备 SDK、DLL、RTX 设备、桌面和场景资产的机器上运行 `pwsh -NoProfile -File scripts/check.ps1 -Suite Gpu -Dlss`。[重构夹具](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction.rs)检查 DLAA、SR、RR、切镜和故障回退。[交换链夹具](../../crates/engine-gpu-tests/tests/gpu_suite/optics/reconstruction/present.rs)另核对输出尺寸、读回和释放。缺少硬件时单独记录未覆盖路径。
