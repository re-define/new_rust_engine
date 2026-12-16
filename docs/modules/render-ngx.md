# render-ngx · 可选 Vulkan 图像重建后端

[模块索引](../modules.md) · [启动与实测](../reconstruction.md) · [Rust 接口](../../crates/render-ngx/src/lib.rs) · [本机桥](../../crates/render-ngx/src/bridge.cpp)

## 边界

本模块把 [ReconstructionProvider](../../crates/engine-render-core/src/reconstruction.rs) 实现为 NGX Vulkan 调用。场景、动画、GI、VSM、路径选择与 UI 都不接触 NGX 类型。只有 [Studio 的装配入口](../../apps/citadel-studio/src/packages.rs) 注入 `render_ngx::create`。`render-post` 负责屏幕尺寸与引导图，RHI 负责编译、同步和提交，模型预设、SDK 路径和结果码归本模块。

## 从构建到第一帧

1. [build.rs](../../crates/render-ngx/build.rs) 只在启用 `sdk` 时寻找 Vulkan 头文件和 NGX 库。Studio 的 `dlss` 功能转发该开关。无 SDK、没有对应编译目标或未开启功能时，只构建能返回原因的工厂入口。Cargo 构建不联网，运行时也不会由本模块下载 SDK。
2. [Session::open](../../crates/render-ngx/src/native.rs) 检查运行库，保存 UTF-16 搜索路径和数据目录。选择 SR 或 RR，创建自定义引擎项目的发现信息。项目 GUID 仅用于此引擎。另一个独立应用应按它自己的项目身份配置。
3. `ExtensionRequest` 先查询实例扩展，再对引擎选定的物理设备查询设备扩展。RHI 核对可用性并按名称去重。字符串在创建调用返回前一直存活。缺扩展、能力查询失败、模式不支持或创建失败都让运行时改用原生视图。
4. 创建参数和能力参数分开持有。通过 [SR](https://github.com/NVIDIA/DLSS/blob/9981c6350dc58c0ce21f024fd65e31e851c31689/include/nvsdk_ngx_helpers_vk.h) 或 [RR](https://github.com/NVIDIA/DLSS/blob/9981c6350dc58c0ce21f024fd65e31e851c31689/include/nvsdk_ngx_helpers_dlssd_vk.h) 的最优设置查询输入尺寸。只接受非零、每轴至少 16 且不超过输出的尺寸。原生模式必须严格等尺寸。初始化使用单次提交的图形主命令缓冲区。
5. 每帧 RHI 线程持有当前会话锁，构造带格式、视图、范围和尺寸的图像描述。SR 设置线性 HDR、反向深度、输入尺寸运动向量和内部曝光估计。RR 选择统一重建、硬件深度和打包粗糙度，传递漫反射与镜面反照率、法线、镜面和漫反射命中距离、遮挡变化掩码以及两个无抖动矩阵。外部 API 不持有 Rust 引用。一次成功录制增加一次计数，GPU 完成仍由队列时间线判断。
6. 最后一个会话引用释放时等待设备空闲，依次释放 feature、参数和 SDK 设备会话。创建过程中失败也执行已完成阶段的清理。这个等待在退出或初始化失败时发生，正常帧间不执行。

## 为什么固定 RR 预设 E

在 RTX 5070、驱动 621.47 和上述 SDK 下，默认模型与显式 F 在首次 `nv.ngx.dlssd.Evaluate` 中各产生两条写后写同步错误。Vulkan API 记录显示，SDK 对两张私有的 1×1 R16F 纹理切换布局后执行清除，前一个屏障只覆盖了着色器访问。显式传入单位曝光或启用自动曝光都未消除这两条错误。

本次比较了 [SDK 提供的预设](https://github.com/NVIDIA/DLSS/blob/9981c6350dc58c0ce21f024fd65e31e851c31689/include/nvsdk_ngx_defs_dlssd.h)。D 和 E 的校验均通过。960×540、相同 GI 积分、质量档的冷启动抖动对照中，超过 8/255 的像素分别为 4,637 和 2,981。E 在两者中较低，因此所有 RR 质量档统一请求 E。该设置是给驱动的提示，更新驱动、运行库或外部覆盖后需重跑校验。普通 SR 和 DLAA 保留其默认模型选择。

外部输出图像本身也允许传输清除。RHI 声明 `ExternalWrite`，覆盖传输和计算写入。这个同步要求与上述 SDK 内部资源是两个问题，代码没有过滤验证层输出。

## 替换后端

另建实现 `ReconstructionProvider` 的包，注册自己的工厂。`ExtensionRequest` 没有必需扩展时可以使用默认实现。`initialize` 返回输入分辨率，`jitter_phases` 返回投影采样周期，`record` 在已开始的主命令缓冲区里录制，必须保持声明的图像布局，不自行提交和等待。`SuperResolution` 表示输入已经完成内置降噪，`RayReconstruction` 表示提供者接管最终逐像素降噪，两者都允许原生分辨率。若后端需要新的信号，应扩充通用契约、资源读写和测试，并在接入层处理供应商数据格式。当前实现绑定 Vulkan，不具备跨图形 API 的二进制兼容性。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | [engine-render-core](engine-render-core.md)、[engine-rhi-vulkan](engine-rhi-vulkan.md) |
| 上层使用者 | [citadel-studio](citadel-studio.md) |

## 回归入口

[真实图像测试](../../apps/citadel-studio/src/capture/tests/optics/reconstruction.rs)以 483×271 的红蓝发光板测试切镜，检查画面四角、中央、系统图和成功次数。另一个提供者故意在录制时失败，验证当帧回写和后续帧回退。无 SDK 的构建同样可以在 Vulkan 机器上执行后者。[交换链测试](../../apps/citadel-studio/src/capture/tests/optics/reconstruction/present.rs)创建不显示的 Win32 窗口，让 RR 从 322×181 重建至 483×271。先异步提交 4 帧，再在另外 4 帧核对成功呈现的复制尺寸和回读长度。命令和限制见[重建验证](../reconstruction.md#验证与排查)。
