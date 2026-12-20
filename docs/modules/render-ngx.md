# `render-ngx` — 可选 NVIDIA NGX (DLSS / DLAA / DLSS-RR) 外部图像重建提供者

> 本文档对应代码库中的 `crates/render-ngx`，基于当前实际源码（Rust + C++17 C-ABI 桥接层 + `engine-render-core` 重建契约 + `engine-rhi` / `engine-rhi-vulkan` 外部内核执行器）编写。

---

## 1. 模块定位与核心职责

`render-ngx` 位于渲染特性层（**Optional External Provider Layer**），是 `NewRustEngine` 对接 **NVIDIA NGX Vulkan SDK** 的**可选、零核心侵入**时域超分辨率与光线重建提供者。它将 NVIDIA 专有 SDK 头文件、静态库与运行时 DLL（`nvngx_dlss.dll` / `nvngx_dlssd.dll`）完全隔离在独立的 Crate 与本地 C++17 C-ABI 封装内部，使核心引擎在默认构建下保持**零 C++ 编译依赖、零 SDK 链接与零 `ash` 依赖**。

其核心职责覆盖四个维度：

1. **条件编译隔离（`#[cfg(has_ngx)]`）**：通过 `Cargo` 可选特性 `sdk`（由宿主 `apps/citadel-studio` 经 `--features dlss` 转发）及 `build.rs` 环境探测，仅在 `x86_64-pc-windows-msvc` 平台且同时具备 `VULKAN_SDK` 与 `NGX_SDK_ROOT`（默认 `target/ngx-sdk`）时才编译 `src/bridge.cpp` 并注入 `cfg(has_ngx)`；任意前置条件缺失均平滑降级为“无 SDK 桩实现”，绝不阻断常规编译。
2. **四种重建模式封装**：通过统一工厂 `render_ngx::create(ReconstructionRequest)` 实现 `engine_render_core::reconstruction::ReconstructionProvider`，支持：
   - **DLAA**（`SuperResolution + Quality::Native`，Pass 名 `"Dlaa"`）
   - **DLSS Super Resolution**（`SuperResolution + Quality/Balanced/Performance/UltraPerformance`，Pass 名 `"DlssSuperResolution"`）
   - **DLSS Ray Reconstruction（DLSS-RR）**（`RayReconstruction + 全部 5 档画质`，Pass 名 `"DlssRayReconstruction"`，统一接管主噪与超分）
3. **无侵入 RHI / RDG 接入**：
   - 设备创建前经由 `ExtensionRequest` trait 向 `VulkanDevice::with_extensions` 注入 NGX 所需的 Vulkan 实例扩展与物理设备扩展；
   - 帧图录播期经由 `engine_render_core::reconstruction::Reconstruction::dispatch` 封装为 `GpuCommand::External(ExternalDispatch)`，在 RHI 线程上通过 `ExternalKernel::record` 直接向主图形 `VkCommandBuffer` 录播 NGX 评估命令，RDG 自动负责所有输入图像与输出存储图像的管线屏障与布局转换。
4. **三级运行期自动原生回退**：编译期无 SDK 回退 → 启动期设备/能力检测失败回退原生 TAA → 帧内评估异常时由 RHI 线程即时插桩内存屏障并切换执行预绑定的 `SpatialResolve` 备选计算管线，同时原子锁存失败标志并在后续帧永久退回原生路径，确保**零崩溃、零黑帧**。

---

## 2. 代码架构与真实文件布局

`render-ngx` 本身**不包含任何 `.slang` 着色器**；其输入的低分辨率深度、无抖动反向运动矢量以及 DLSS-RR 的 6 张引导缓冲区由 `render-post` 中的 `ReconstructionGuides` 通道（[`shaders/reconstruction.slang`](../../shaders/reconstruction.slang) 与 [`shaders/reconstruction_guides.slang`](../../shaders/reconstruction_guides.slang)）统一转换生成，彻底解耦上游照明/光追后端与下游重建提供者。

### 2.1 `crates/render-ngx` 完整文件清单

| 文件路径 | 语言 / 角色 | 核心内容与对外符号 |
| :--- | :--- | :--- |
| [`crates/render-ngx/Cargo.toml`](../../crates/render-ngx/Cargo.toml) | Cargo 清单 | 定义特性 `sdk = ["dep:cc", "dep:ash"]`；默认构建不启用 `cc` 与 `ash` |
| [`crates/render-ngx/build.rs`](../../crates/render-ngx/build.rs) | 构建脚本 | 声明 `cfg(has_ngx)`；探测 Win64 MSVC + `VULKAN_SDK` + `NGX_SDK_ROOT`；根据 `crt-static` 选择链接 `nvsdk_ngx_s.lib` 或 `nvsdk_ngx_d.lib` 并编译 `ngx_bridge` |
| [`crates/render-ngx/setup.ps1`](../../crates/render-ngx/setup.ps1) | 开发者安装脚本 | 固定检出 `NVIDIA/DLSS` Tag `v310.9.16`（Commit `9981c6350dc58c0ce21f024fd65e31e851c31689`），对 4 个二进制执行 SHA-256 哈希校验并对 `.dll` 执行 `NVIDIA Corporation` Authenticode 签名验证 |
| [`crates/render-ngx/src/lib.rs`](../../crates/render-ngx/src/lib.rs) | Crate 入口 | 条件引入 `#[cfg(has_ngx)] mod native;`；导出唯一公共工厂 `pub fn create(ReconstructionRequest) -> Result<Box<dyn ReconstructionProvider>>` 与硬件集成测试 `create_and_release_each_mode` |
| [`crates/render-ngx/src/native.rs`](../../crates/render-ngx/src/native.rs) | Rust FFI 与提供者实现 | `#[repr(C)]` FFI 布局 `Image`（32 B）与 `Frame`（464 B）、运行时 DLL 发现逻辑 `runtime_dir`、`Session`（RAII + `ExtensionRequest`）与 `Provider`（`Mutex<Session>` + `ReconstructionProvider`） |
| [`crates/render-ngx/src/bridge.cpp`](../../crates/render-ngx/src/bridge.cpp) | C++17 C-ABI 桥接层 | 隔离 `nvsdk_ngx_helpers_vk.h` / `nvsdk_ngx_helpers_dlssd_vk.h` / `nvsdk_ngx_helpers_dlssd_d3d.h`，导出 7 个 `extern "C"` 函数 `nre_ngx_*` 与 RAII 析构 |

### 2.2 关联的核心契约、执行器与宿主装配文件

| 文件路径 | 所属模块 | 交互职责 |
| :--- | :--- | :--- |
| [`crates/engine-render-core/src/reconstruction.rs`](../../crates/engine-render-core/src/reconstruction.rs) | `engine-render-core` | 定义 `ReconstructionMode`、`ReconstructionQuality`、`ReconstructionRequest`、`RayGuides`、`ReconstructionFrame`、`ReconstructionProvider`、`Reconstruction`、Halton 抖动函数 `jitter()` 与 `ExternalKernel` 包装器 `Reconstruct` |
| [`crates/engine-render-core/src/reconstruction/images.rs`](../../crates/engine-render-core/src/reconstruction/images.rs) | `engine-render-core` | 按输入分辨率懒分配 `GuideImages`（深度、速度及可选 6 张光线引导图）并向 RDG 注册 |
| [`crates/engine-render-core/src/snapshot.rs`](../../crates/engine-render-core/src/snapshot.rs) | `engine-render-core` | `CameraSnapshot::proj_matrix_reverse_z()`、`proj_matrix_unjittered()` 与 `projected_jitter_pixels()` |
| [`crates/engine-render-core/src/systems.rs`](../../crates/engine-render-core/src/systems.rs) | `engine-render-core` | 每帧调用 `effective_request()` 将失败后的提供者状态冻结为原生配置 |
| [`crates/engine-rhi/src/encoder.rs`](../../crates/engine-rhi/src/encoder.rs) | `engine-rhi` | 后端无关扩展协商 trait `ExtensionRequest` 与 `NativeDeviceProbe` |
| [`crates/engine-rhi/src/commands.rs`](../../crates/engine-rhi/src/commands.rs) | `engine-rhi` | 后端无关外部内核 trait `ExternalKernel` 与回退打包体 `ExternalDispatch` |
| [`crates/engine-rhi-vulkan/src/rhi_thread/record.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs) | `engine-rhi-vulkan` | RHI 线程录播 `CompiledPassSubmit::External`，处理评估失败时的全管线屏障与备选 `fallback_pipeline` 调度 |
| [`crates/engine-runtime/src/runtime.rs`](../../crates/engine-runtime/src/runtime.rs) | `engine-runtime` | `EngineRuntime::create_device` 执行工厂调用、扩展协商、`Reconstruction::initialize` 与启动失败回退 |
| [`crates/render-post/src/reconstruct.rs`](../../crates/render-post/src/reconstruct.rs) | `render-post` | `ReconstructionGuides` 系统与 `resolve()` 调度入口，准备 `ReconstructionFrame` 与 `SpatialResolve` 回退命令 |
| [`shaders/reconstruction.slang`](../../shaders/reconstruction.slang) | 共享着色器 | 将 `vis64_buf`、运动矢量、GBuffer 与原始光追信号转换为标准化的 `GuideImages` |
| [`shaders/reconstruction_guides.slang`](../../shaders/reconstruction_guides.slang) | 共享着色器 | 共享速度符号翻转/静态重投影函数 `previousOffset` 与反射命中距离解码 `reflectedDistance` |
| [`apps/citadel-studio/src/packages.rs`](../../apps/citadel-studio/src/packages.rs) | 宿主应用 | 唯一装配点：向 `EngineConfig` 注入 `reconstruction_factory: Some(render_ngx::create)` |

---

## 3. 核心算法原理与数学公式

### 3.1 Halton 低差异亚像素抖动与 Reverse-Z 像素位移推导

时域超分辨率与光线重建依赖跨帧的亚像素采样覆盖来从低分辨率输入 $(W_{\text{in}}, H_{\text{in}})$ 重建高分辨率输出 $(W_{\text{out}}, H_{\text{out}})$ 的高频细节。核心引擎在 [`crates/engine-render-core/src/reconstruction.rs`](../../crates/engine-render-core/src/reconstruction.rs) 中实现基于素数基 $b \in \{2, 3\}$ 的 **Halton 准随机低差异序列**（Radical Inverse）：

$$\Phi_b(n) = \sum_{k=0}^{\lfloor \log_b n \rfloor} d_k(n)\, b^{-(k+1)}, \qquad n = (\text{frame} \bmod P) + 1$$

其中 $d_k(n) \in \{0, \dots, b-1\}$ 是正整数 $n$ 在 $b$ 进制下的第 $k$ 位数字，$n$ 从 $1$ 开始以避免首帧零偏移退化。相位数 $P$ 由当前激活的重建提供者决定：
- 原生 TAA 默认使用 $P = \text{TAA\_JITTER\_PHASES} = 8$；
- `render-ngx::Provider::jitter_phases()` 返回 $P = 32$，在 Performance / UltraPerformance 等高倍率缩放下仍能为每个输出像素提供密集且均匀分布的亚像素历史样本；
- 若外部提供者运行期失效且当前 $W_{\text{in}} \ne W_{\text{out}}$，`Reconstruction::jitter_phases()` 返回 $P = 0$，立即停止抖动以避免无时域融合的空间双线性放大出现整帧画面颤动。

#### 投影矩阵注入与像素空间符号推导

由 Halton 序列映射得到的内部输入分辨率 $(W_{\text{in}}, H_{\text{in}})$ 下的 NDC 抖动偏置为：

$$\mathbf{j}_{\text{ndc}} = \left(\frac{2\big(\Phi_2(n) - 0.5\big)}{\max(W_{\text{in}}, 1)},\; \frac{2\big(\Phi_3(n) - 0.5\big)}{\max(H_{\text{in}}, 1)}\right)$$

在 [`crates/engine-render-core/src/snapshot.rs`](../../crates/engine-render-core/src/snapshot.rs) 中，右手坐标系 Vulkan Reverse-Z 无限远投影矩阵 $\mathbf{P}_{\text{unjit}}$ 满足第 4 行第 3 列 $P_{32} = -1$（故裁剪空间齐次分量 $w_c = -z_v$）。抖动直接叠加到投影矩阵的第 3 列（`m.z_axis.x` 与 `m.z_axis.y`）：

$$\mathbf{P}_{\text{jit}} = \mathbf{P}_{\text{unjit}} + \begin{pmatrix} 0 & 0 & j_x^{\text{ndc}} & 0 \\ 0 & 0 & j_y^{\text{ndc}} & 0 \\ 0 & 0 & 0 & 0 \\ 0 & 0 & 0 & 0 \end{pmatrix}$$

对任意视图空间顶点 $\mathbf{v} = (x_v, y_v, z_v, 1)^\top$ 进行透视除法后，其 NDC 坐标偏移为：

$$\mathbf{p}_{\text{ndc}}^{\text{jit}} = \frac{\mathbf{p}_{\text{clip}}^{\text{unjit}} + z_v \mathbf{j}_{\text{ndc}}}{-z_v} = \mathbf{p}_{\text{ndc}}^{\text{unjit}} - \mathbf{j}_{\text{ndc}}$$

由于 Vulkan NDC 范围 $[-1, 1]^2$ 线性映射到输入像素 $[0, W_{\text{in}}] \times [0, H_{\text{in}}]$（向右为 $+x$，向下为 $+y$），一个几何顶点在输入像素坐标系下的真实投影位移 `CameraSnapshot::projected_jitter_pixels()` 为：

$$\Delta \mathbf{p}_{\text{px}} = \left(-j_x^{\text{ndc}} \cdot \frac{W_{\text{in}}}{2},\; -j_y^{\text{ndc}} \cdot \frac{H_{\text{in}}}{2}\right) = \Big(-\big(\Phi_2(n) - 0.5\big),\; -\big(\Phi_3(n) - 0.5\big)\Big) \in [-0.5,\; 0.5)^2$$

该符号与量纲严格匹配 NGX `InJitterOffsetX` / `InJitterOffsetY` 契约，且在 [`crates/render-ngx/src/bridge.cpp`](../../crates/render-ngx/src/bridge.cpp) 中直接透传，无需额外二次缩放。

### 3.2 显示分辨率纹理梯度补偿（Mip-Bias / `gradient_scale`）

当内部渲染分辨率 $(W_{\text{in}}, H_{\text{in}})$ 低于最终输出分辨率 $(W_{\text{out}}, H_{\text{out}})$ 时，若着色器按内部像素尺寸计算屏幕空间纹理偏导数 $\partial \mathbf{u}/\partial x, \partial \mathbf{u}/\partial y$，SVT / 纹理硬件会选择过粗的 Mipmap 层级，导致超分后的表面纹理发糊。

`Reconstruction::gradient_scale()` 计算精确的各向异性分辨率比：

$$\mathbf{s}_{\text{grad}} = \left(\frac{W_{\text{in}}}{\max(W_{\text{out}}, 1)},\; \frac{H_{\text{in}}}{\max(H_{\text{out}}, 1)}\right)$$

上游 `render-material` 将该二维缩放因子乘在解析屏幕空间 UV 偏导数上：

$$\frac{\partial \mathbf{u}}{\partial x_{\text{out}}} = s_{\text{grad}, x} \frac{\partial \mathbf{u}}{\partial x_{\text{in}}}, \qquad \frac{\partial \mathbf{u}}{\partial y_{\text{out}}} = s_{\text{grad}, y} \frac{\partial \mathbf{u}}{\partial y_{\text{in}}}$$

从 Mip 层级等价视角看，这等效于自动施加连续精确的各向异性负 Mip 偏移：

$$\Delta \text{LOD}_x = \log_2\!\left(\frac{W_{\text{in}}}{W_{\text{out}}}\right) \le 0, \qquad \Delta \text{LOD}_y = \log_2\!\left(\frac{H_{\text{in}}}{H_{\text{out}}}\right) \le 0$$

同时，`Reconstruction::prepare_camera` 仅对提交给 GPU 的提取视角 `CameraSnapshot` 覆盖 `[width, height] = input` 与 `jitter_ndc`，而世界流送、LOD 逻辑与玩法逻辑保持原始显示分辨率与时钟不变。

### 3.3 NGX 输入引导契约、矩阵布局等价性与符号约定

[`shaders/reconstruction.slang`](../../shaders/reconstruction.slang) 与 [`shaders/reconstruction_guides.slang`](../../shaders/reconstruction_guides.slang) 在 HDR 覆盖材质缓冲前，以 $8 \times 8$ 计算线程组一次性完成引擎内部格式到 NGX 契约的规范化转换：

1. **反向深度（Reverse-Z）**：从 64 位 Visibility Buffer 高 32 位解包浮点深度 $z = \operatorname{asfloat}(\lfloor h / 2^{32} \rfloor)$，对天空与无效像素置 $0$，配合 NGX 标志 `NVSDK_NGX_DLSS_Feature_Flags_DepthInverted` 与 `NVSDK_NGX_DLSS_Depth_Type_HW`。
2. **低分辨率无抖动运动矢量（`MVLowRes`，`InMVScaleX = InMVScaleY = 1.0`）**：
   引擎内部网格/蒙皮/体素速度记录为 $\mathbf{v}_{\text{eng}} = \mathbf{u}_{\text{cur}} - \mathbf{u}_{\text{prev}}$（无抖动 UV 空间），而 NGX 要求指向**上一帧像素位置**的输入像素位移 $\Delta \mathbf{p}_{\text{prev}} = \mathbf{p}_{\text{prev}} - \mathbf{p}_{\text{cur}}$：
   $$\Delta \mathbf{p}_{\text{prev}} = \begin{cases} \mathbf{0}, & \text{若 } \text{CAMERA\_FLAG\_RESET\_HISTORY} \ne 0 \\[4pt] -\mathbf{v}_{\text{eng}} \odot (W_{\text{in}}, H_{\text{in}}), & \text{若 } m_z > 0 \text{ 且 } \mathbf{v}_{\text{eng}} \text{ 有限} \\[4pt] \operatorname{clamp}\!\left(\frac{1}{2}\left(\frac{\mathbf{q}_{\text{prev}, xy}}{q_{\text{prev}, w}} - \mathbf{p}_{\text{ndc}} - \mathbf{j}_{\text{ndc}}\right),\; -1,\; 1\right) \odot (W_{\text{in}}, H_{\text{in}}), & \text{静态重投影回退} \end{cases}$$
   其中 $\mathbf{q}_{\text{prev}} = \mathbf{M}_{\text{prev\_vp}} \mathbf{w}$；对无效/天空像素强制设 $w = 0$（齐次方向向量），自动消除相机平移仅保留旋转视差。最终分量钳制在半精度安全范围 $[-65504, 65504]$ 内写入 `R16G16Sfloat`。
3. **DLSS-RR 物理引导信号（6 张输入分辨率图像）**：
   - **漫反射反照率**（`GuideDiffuse`，`R16G16B16A16Sfloat`）：
     $$\mathbf{A}_{\text{diff}} = \operatorname{sat}\!\big(\mathbf{b}(1 - m)(1 - \tau_{\text{trans}})\, f_{\text{coat}}^2\big)$$
     自发光像素（`SHADING_EMITTER`）置 $\mathbf{0}$，防止光线重建将其误当作可去噪的间接漫反射表面。
   - **镜面反照率**（`GuideSpecular`，`R16G16B16A16Sfloat`）：
     $$\mathbf{A}_{\text{spec}} = \operatorname{sat}\!\Big(\text{layerSpecular}(\mathbf{l}, \mathbf{b}, m, \mathbf{n}\cdot\mathbf{v}, r, \text{BRDF\_LUT})\, f_{\text{coat}}^2 + c_{\text{coat}}\, F_{\text{Schlick}}(\mathbf{n}\cdot\mathbf{v}, 0.04)\Big)$$
   - **打包法线与粗糙度**（`GuideNormalRoughness`，`R16G16B16A16Sfloat`）：$(\mathbf{n}_x, \mathbf{n}_y, \mathbf{n}_z, \operatorname{sat}(r))$，对应 `NVSDK_NGX_DLSS_Roughness_Mode_Packed`。
   - **镜面命中距离**（`GuideSpecularDistance`，`R32Sfloat`）：由 `SpecularSignal` 低 16 位定点数按 $1/64\text{ m}$ 量化解码；未命中哨兵值为 $65504.0\text{ m}$：
     $$d_{\text{spec}} = \begin{cases} u_{16} / 64.0, & u_{16} \ne 0 \\ 65504.0, & u_{16} = 0 \end{cases}$$
   - **漫反射命中距离与遮挡变更掩码**（`GuideDiffuseDistance` `R32Sfloat` + `GuideDisocclusion` `R16Sfloat`）：经由 SPIR-V `UnpackHalf2x16` 从 `DiffuseSignal` 解包，其中 `indirect.y` 映射至 `pInBiasCurrentColorMask` 以抑制去遮挡区域的鬼影拖尾。
4. **矩阵内存布局零开销等价性**：
   `glam::Mat4` 以**列主序（Column-Major）**存储面向列向量右乘 $\mathbf{v}' = \mathbf{M}\mathbf{v}$ 的矩阵；其原始 16 个浮点字节序列在内存上与面向行向量左乘 $\mathbf{v}'^\top = \mathbf{v}^\top \mathbf{M}^\top$ 的**行主序（Row-Major）**转置矩阵完全一致。因此 `render-post::reconstruct::resolve` 直接传递 `camera.view_matrix().to_cols_array()` 与**无抖动**投影 `camera.proj_matrix_unjittered().to_cols_array()` 给 `pInWorldToViewMatrix` 和 `pInViewToClipMatrix`，实现零拷贝跨约定对接。

### 3.4 C-ABI 内存布局断言与模型策略固定

为确保 Rust 与 C++ 之间的零开销强类型互操作，[`crates/render-ngx/src/native.rs`](../../crates/render-ngx/src/native.rs) 与 [`crates/render-ngx/src/bridge.cpp`](../../crates/render-ngx/src/bridge.cpp) 双端均声明了编译期尺寸静态断言（`const _: () = assert!(...)` 与 `static_assert(...)`）：

| 结构体 | 精确尺寸 | 字段布局（`#[repr(C)]`） |
| :--- | :---: | :--- |
| `Image` | **32 B** | `vk::Image` (8 B) + `vk::ImageView` (8 B) + `vk::Format` (4 B) + `width: u32` (4 B) + `height: u32` (4 B) + `padding: u32` (4 B) |
| `Frame` | **464 B** | 10 × `Image` (`color`, `output`, `depth`, `motion`, `diffuse`, `specular`, `normals`, `distance`, `diffuse_distance`, `disocclusion` = 320 B) + `world_to_view: [f32; 16]` (64 B) + `view_to_clip: [f32; 16]` (64 B) + `jitter: [f32; 2]` (8 B) + `milliseconds: f32` (4 B) + `reset: u32` (4 B) |

在特征创建阶段（`nre_ngx_create`）：
- **公共标志**：`NVSDK_NGX_DLSS_Feature_Flags_IsHDR | NVSDK_NGX_DLSS_Feature_Flags_DepthInverted | NVSDK_NGX_DLSS_Feature_Flags_MVLowRes`。
- **DLSS-SR / DLAA**：额外附加 `NVSDK_NGX_DLSS_Feature_Flags_AutoExposure`，调用 `NGX_VULKAN_CREATE_DLSS_EXT1`。
- **DLSS-RR**：使用统一神经网络去噪 `NVSDK_NGX_DLSS_Denoise_Mode_DLUnified`，并对全部 5 档质量模式统一锁定 `NVSDK_NGX_RayReconstruction_Hint_Render_Preset_E`（规避 Vulkan 621.47 驱动上 RR2 首次评估私有清除竞争隐患），调用 `NGX_VULKAN_CREATE_DLSSD_EXT1`。
- **项目标识**：使用自定义引擎项目 UUID `"ba3cf30b-6a94-4c55-a8f0-f7f6e060b51d"`（`NVSDK_NGX_ENGINE_TYPE_CUSTOM`，版本 `"NewRustEngine 0.1"`），非 NVIDIA 商业 App ID。

---

## 4. 运行时逻辑与执行流程

### 4.1 构建探测、运行时 DLL 定位与设备生命周期

1. **编译期探测（`build.rs`）**：仅当启用 `--features sdk`（或宿主 `--features dlss`）、目标三元组为 `x86_64-pc-windows-msvc` 且 `VULKAN_SDK/Include/vulkan/vulkan.h`、`NGX_SDK_ROOT/include` 与对应 CRT 版本静态库（`nvsdk_ngx_s.lib` / `nvsdk_ngx_d.lib`）全部存在时，才编译 `bridge.cpp`、链接 `advapi32` / `user32` 并输出 `cargo:rustc-cfg=has_ngx`。
2. **运行时 DLL 解析顺序（`native::runtime_dir`）**：
   1. 环境变量 `NGX_RUNTIME_DIR`（强制要求绝对路径）；
   2. 当前可执行文件同级目录（查找 `nvngx_dlss.dll` 或 `nvngx_dlssd.dll`）；
   3. 开发者回退路径：`NGX_SDK_ROOT/lib/Windows_x86_64/rel` 或沿可执行文件祖先查找 `target/ngx-sdk/lib/Windows_x86_64/rel`，经 `canonicalize()` 后剥离 Windows 扩展前缀 `\\?\` 以兼容 NGX 加载器。
3. **宽字符串驻留与安全析构**：`Session` 在堆上持有 NUL 结尾 UTF-16 缓冲区 `_data`（`%LOCALAPPDATA%\NewRustEngine\NGX`）与 `_bin`（DLL 目录），直至 `Drop` 阶段先执行 `device.wait_idle()` 排空所有在途 GPU 提交，再顺序调用 `nre_ngx_close` 触发 C++ 析构（`ReleaseFeature` → `DestroyParameters` → `Shutdown1`）。

### 4.2 零侵入启动协商与帧内 RDG / RHI 调度序列

```mermaid
sequenceDiagram
    participant App as 宿主应用 (citadel-studio)
    participant RT as EngineRuntime (create_device)
    participant NGX as render-ngx (Provider / Session)
    participant RHI as VulkanDevice / RHI 线程
    participant Post as render-post (Guides + Resolve)

    App->>RT: 注入 reconstruction_factory = Some(render_ngx::create)
    RT->>NGX: factory(request) -> Session::open (定位 DLL 并创建原生会话)
    RT->>RHI: VulkanDevice::with_extensions(..., Some(&mut provider))
    RHI->>NGX: ExtensionRequest::instance_extensions()
    NGX-->>RHI: nre_ngx_extensions(NULL, NULL) 返回实例扩展列表
    RHI->>NGX: ExtensionRequest::device_extensions(NativeDeviceProbe::Vulkan)
    NGX-->>RHI: nre_ngx_extensions(instance, gpu) 返回设备扩展列表
    RT->>NGX: Reconstruction::initialize(provider, device, request, output)
    NGX->>NGX: nre_ngx_init 校验 SuperSampling[_Denoising]_Available
    NGX->>NGX: nre_ngx_size 协商最优输入分辨率 [W_in, H_in]
    NGX->>RHI: vulkan_interop::immediate_submit_raw(nre_ngx_create)
    NGX-->>RT: 返回已校验的 Reconstruction (input, output)

    loop 每帧渲染循环 (Graphics Queue)
        Post->>Post: ReconstructionGuides (shaders/reconstruction.slang)
        Post->>RT: Reconstruction::dispatch(frame, fallback_pipeline, fallback_push)
        RT-->>Post: GpuCommand::External(ExternalDispatch)
        Post->>RHI: RDG 声明输入 ShaderSampledRead 与输出 ExternalWrite
        RHI->>RHI: record_sync 插入所有布局转换与管线屏障
        RHI->>NGX: ExternalKernel::record(cmd) -> nre_ngx_record
        alt 评估成功 (NVSDK_NGX_Result_Success)
            NGX-->>RHI: completed.fetch_add(1, Release)
        else 评估失败 (Err)
            NGX-->>RHI: failed.store(true, Release)
            RHI->>RHI: 插入 ALL_COMMANDS->COMPUTE 内存屏障并调度 fallback_pipeline
        end
    end
```

### 4.3 三级自动原生回退状态机

```mermaid
stateDiagram-v2
    [*] --> CompileCheck: 编译构建
    CompileCheck --> StubFallback: 未启用 sdk 或缺少 Win64/Vulkan/NGX SDK
    CompileCheck --> StartupProbe: 已注入 cfg(has_ngx)

    StubFallback --> NativeTAA: create() 返回明确诊断错误

    StartupProbe --> NativeTAA: DLL 缺失 / 驱动不支持 / 尺寸校验失败 / 创建失败
    StartupProbe --> ActiveNGX: 协商 [W_in, H_in] 成功且特性创建完成

    ActiveNGX --> ActiveNGX: 每帧 ExternalKernel::record 成功 (evaluations++)
    ActiveNGX --> InFlightFallback: 帧内 nre_ngx_record 返回非 1 错误码

    InFlightFallback --> PermanentlyDisabled: RHI 线程插入 MemoryBarrier2 并执行 SpatialResolve (当帧零黑屏)
    PermanentlyDisabled --> NativeTAA: 下帧 effective_request() 冻结为 Native 且缩放时 jitter_phases() 归零
```

> [!IMPORTANT]
> **分辨率与安全契约断言**：
> - `Session::initialize` 要求输出分辨率至少为 $32 \times 32$；`Reconstruction::initialize` 进一步校验 $16 \le W_{\text{in}} \le W_{\text{out}}$、$16 \le H_{\text{in}} \le H_{\text{out}}$，且在 `ReconstructionQuality::Native`（DLAA）模式下强制断言 $W_{\text{in}} = W_{\text{out}} \land H_{\text{in}} = H_{\text{out}}$。
> - `Reconstruction::dispatch` 在入图前强校验：`RayReconstruction` 模式必须且只能携带 `Some(RayGuides)`；`color` / `reverse_z` / `motion` 及全部 6 张引导图必须非空、单一 Mip 层且严格等于 `self.input`，`output` 严格等于 `self.output`。
> - 启用 `RayReconstruction` 时，`render-post::ReconstructionGuides` 还强制断言 `SpecularSignal.temporal == false`，防止重复叠加时域滤波器导致画面涂抹与运动响应滞后。

---

## 5. 跨模块交互契约与 CI 依赖边界

### 5.1 显式上下游数据流

| 方向 | 对接模块 | 传递契约 / 共享数据结构 |
| :--- | :--- | :--- |
| **上游装配** | `apps/citadel-studio` → `engine-runtime` | 仅宿主装配根 [`apps/citadel-studio/src/packages.rs`](../../apps/citadel-studio/src/packages.rs) 持有对 `render-ngx` 的依赖，经函数指针 `ReconstructionFactory` (`fn(ReconstructionRequest) -> Result<Box<dyn ReconstructionProvider>>`) 注入 `EngineConfig` |
| **上游输入信号** | `render-post`（`ReconstructionGuides`）经 `engine-render-core` | 构造 `ReconstructionFrame`：`hdr_color`（输入分辨率线性 HDR）、`GuideDepth`（Reverse-Z）、`GuideVelocity`（输入像素位移）、可选 6 张 `RayGuides`、相机矩阵、`jitter_pixels`、`delta_ms`（钳制至 $(0, 1000]\text{ ms}$，默认 $1000/60$）及 `reset_reconstruction` |
| **上游请求信号** | `render-post` → `RenderRequests` | 当 `mode == RayReconstruction` 时调用 `requests.diffuse_hit_guide()`，通知 `render-lighting` 输出原始未滤波的漫反射命中距离与遮挡变化信号，并通知 `render-denoise` / `render-effects` 关闭重复的内部时域去噪 |
| **下游输出** | `render-ngx` → RDG → `render-post` | 在输出分辨率写回 `bb.taa_history_next`（RDG 声明 `RdgUsage::ExternalWrite`），随后由 `render-post` 衔接物理 Bloom、自动曝光与 ACES 色调映射输出 |
| **RHI 互操作桥** | `render-ngx` ↔ `engine-rhi-vulkan` | 经 `engine_rhi_vulkan::vulkan_interop` 仅在 FFI 边界将 opaque 句柄解包为 `vk::Instance` / `vk::PhysicalDevice` / `vk::Device` / `vk::CommandBuffer` / `vk::Image` / `vk::ImageView` / `vk::Format`，并通过 `immediate_submit_raw` 执行一次性特性初始化 |

### 5.2 同步契约与线程所有权

- **线程所有权**：`Session` 实现 `unsafe impl Send`；启动期归主线程独占并在无竞争下执行 `ExtensionRequest` 与 `initialize`；进入帧循环后由 `Provider` 内部的 `Mutex<Session>` 保护，并仅在单线程 RHI 录制线程上按帧顺序调用 `record()`，没有任何 FFI 调用跨函数保留 Rust 引用。
- **GPU 屏障契约**：`render-ngx` **自身不插入任何输入/输出图像布局转换屏障**；所有读取纹理（`ShaderSampledRead`）与输出存储图像（`ExternalWrite`）的布局转换和管线屏障完全由 RDG 编译器生成并在 `CompiledPassSubmit::External` 前统一提交。唯一额外的 GPU 屏障出现在评估失败分支：[`crates/engine-rhi-vulkan/src/rhi_thread/record.rs`](../../crates/engine-rhi-vulkan/src/rhi_thread/record.rs) 插入 `ALL_COMMANDS (MEMORY_WRITE) -> COMPUTE_SHADER (SHADER_STORAGE_WRITE | SHADER_SAMPLED_READ)` 全局 `vk::MemoryBarrier2`，隔离可能已被外部 SDK 部分写入的输出缓冲区，随后无缝调度 `fallback_pipeline`。

### 5.3 CI 依赖边界（[`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)）

Workspace CI 通过 `feature_packages_do_not_import_their_consumers_or_peers` 强约束：

1. **零兄弟 `render-*` / `scene-*` 依赖**：`render-ngx` 以及 `engine-render-core` 与全部其他 `render-*` crate 之间均**禁止存在任何生产依赖**（CI 断言 `"assemble features in runtime"` 与 `"scene ownership reversed"`）。即使 `render-post` 负责驱动 `ReconstructionGuides` 和调度重建，也仅通过 `engine-render-core` 中的 trait 与 `GpuCommand::External` 通信，对 `render-ngx` 零感知。
2. **后端依赖豁免边界**：全仓库 8 个 `render-*` crate 中有 **6 个**在生产依赖中零引用 `engine-rhi-vulkan` / `ash`（其中 `render-lighting`、`render-denoise`、`render-effects`、`render-material`、`render-post` 5 个受 CI 白名单规则强制断言 `!matches!(to, "engine-rhi-vulkan" | "ash")`，`render-geometry` 同样零依赖）；仅 `render-shadow`（懒分配物理页池状态）与 **`render-ngx`**（必须向 NVIDIA NGX Vulkan SDK 传入原生 `VkDevice` / `VkCommandBuffer` / `VkImageView` 句柄）合法依赖 `engine-rhi-vulkan`，且 `render-ngx` 对 `ash` 的依赖进一步收口在可选特性 `sdk` 之下，确保默认构建零 `ash` 传递。

---

## 6. 验证命令与测试覆盖

### 6.1 常规无 SDK 构建与架构边界验证（默认开启，无需 NVIDIA SDK）

```powershell
# 1. 验证默认构建在零 C++ / 零 SDK 环境下编译通过且桩函数行为正确
cargo check -p render-ngx

# 2. 验证 workspace 架构边界（确认 render-* 间零直接依赖与后端隔离规则）
cargo test -p engine-runtime --test module_boundaries

# 3. 验证重建契约与 render-post 引导/调度编译
cargo check -p engine-render-core -p render-post
```

### 6.2 可选 Win64 NGX SDK 安装、特性编译与真机集成测试

> [!WARNING]
> 在运行安装脚本或启用 `--features dlss` 之前，请先审阅 NVIDIA DLSS SDK 许可协议。脚本绝不会在 `cargo build` 或引擎启动期间自动联网下载，必须由开发者显式执行。

```powershell
# 1. 显式安装并校验固定版本的 NVIDIA DLSS SDK (v310.9.16，含 SHA-256 与 NVIDIA Authenticode 签名验证)
.\crates\render-ngx\setup.ps1

# 2. 启用 sdk 特性编译 render-ngx（需已配置 VULKAN_SDK 环境变量）
cargo check -p render-ngx --features sdk

# 3. 在支持 DLSS / DLSS-RR 的 NVIDIA GPU 上运行 4 种模式创建与释放真机集成测试：
#    (SuperResolution | RayReconstruction) × (Native | Quality) @ 1920x1080
cargo test -p render-ngx --features sdk -- --ignored --nocapture

# 4. 以宿主应用启用完整 DLSS / DLSS-RR 支持构建（转发至 render-ngx/sdk）
cargo check -p citadel-studio --features dlss
```

### 6.3 已覆盖测试项清单

| 测试位置 | 测试名称 / 验证维度 | 运行前提 |
| :--- | :--- | :--- |
| [`crates/render-ngx/src/native.rs`](../../crates/render-ngx/src/native.rs) & [`bridge.cpp`](../../crates/render-ngx/src/bridge.cpp) | 编译期 FFI 布局断言：`size_of::<Image>() == 32 && size_of::<Frame>() == 464` | `--features sdk`（Win64 MSVC + SDK） |
| [`crates/render-ngx/src/lib.rs`](../../crates/render-ngx/src/lib.rs) | `tests::create_and_release_each_mode`（`#[ignore]`）：遍历 4 组 `(SR/RR) × (Native/Quality)`，验证扩展协商、能力查询、1920×1080 最佳分辨率返回（且 `Native` 必须严格等于 `1920x1080`）以及安全析构 | NVIDIA RTX GPU + NGX SDK + `--features sdk -- --ignored` |
| [`crates/engine-runtime/tests/module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs) | `feature_packages_do_not_import_their_consumers_or_peers`：验证跨 `render-*` 零依赖与后端隔离边界 | 离线无 GPU 即可运行 |
| [`crates/render-ngx/setup.ps1`](../../crates/render-ngx/setup.ps1) | 供应链完整性校验：Git Commit 锁定 + 4 个静态库/DLL 的 SHA-256 精确匹配 + Authenticode `NVIDIA Corporation` 数字签名验证 | Win64 + Git |
