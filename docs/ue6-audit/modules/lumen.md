# `Lumen` — UE 6.0 混合全局光照、反射与解耦世界缓存体系

[总览](../README.md) · [全景架构](../architecture.md) · [模块索引](../modules.md) · [模块边界](../module-boundaries.md) · [25 模块改进方案](../05-engine-gap-analysis-and-roadmap.md) · 相关模块：[LumenPT](./lumen-pt.md) · [MegaLights](./megalights.md) · [Nanite](./nanite.md) · [Substrate](./substrate.md) · NRE 对标：[`render-lighting`](../../modules/render-lighting.md) · [`render-denoise`](../../modules/render-denoise.md)

---

## 1. 模块定位与核心职责

`Lumen` 隶属 Unreal Engine **Layer 5 光照与渲染层**，位于 `Renderer` 运行时模块内（`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/` 与 `[UE6] Engine/Shaders/Private/Lumen/`）。它是 UE 面向主机与 PC 实时渲染的全动态全局光照（GI）与高光反射核心子系统，核心职责包括：

1. **多反弹世界场景表达**：提供双范式世界缓存——经典的 **Surface Cache（Mesh Cards + Radiosity）**（支持软件光追 SDF 与硬件光追），以及 **`[UE6]` 全面重构的 `LumenWorldCache`**（稀疏哈希表 + 紧凑数据池 + 退碎片 + 3 反弹路径反向传播，面向 HWRT 逐步摆脱对 Mesh Cards 代理几何的依赖）。
2. **屏幕空间最终收集（Final Gather）**：通过 **`LumenScreenProbeGather`**（16×16 均匀探针 + Hammersley 自适应探针 + 八面体结构化重要性采样 + 32-bit 位掩码短距 AO/GI）或实验性 **`LumenReSTIRGather`** 计算全动态漫反射 GI 与粗糙高光。
3. **远场世界空间辐射缓存（`LumenRadianceCache`）**：以相机为中心维护 6 级 3D Clipmap 八面体探针网格，为 Screen Probes、Translucency Volume 与中粗糙度反射提供 Ray-Skip 截断加速与球面视差修正插值。
4. **高光反射与半透明体光照**：`LumenReflections` 依据材质粗糙度平滑衔接 Screen Probe 粗糙高光与独立高光追踪（HZB → SDF / HWRT + 5-tap BRDF 重建 + 时空双边降噪）；`LumenTranslucencyVolume` 输出 2 阶球谐视锥体素供体积雾与半透明材质采样。

### 1.1 `[UE6]` vs `[UE5.10]` 演进增量

通过对 `[UE6]` 与 `[UE5.10]` 源码树的逐文件核实（C++ 文件 55 处修改 + **4 处新增**；Shader 文件 35 处修改），UE 6.0 对 Lumen 实施了四大结构性演进：

| 演进方向 | `[UE5.10]` 基线 | `[UE6]` 演进实现 | 源码依据 |
| :--- | :--- | :--- | :--- |
| **渲染器模块化插件化** | 成员方法堆叠在 `FDeferredShadingSceneRenderer` 与 `FScene` 中 | 新增 `FLumenSceneExtension`（`ISceneExtension`）、`FLumenSceneRenderer`（`ISceneExtensionRenderer`）、`FLumenShowFlags`（`UE_DECLARE_MODULAR_SHOW_FLAGS`），以 `FScenePrimitiveData::TDataArraySparse<FPrimitiveGroupIndexArray>` 稀疏追踪图元组索引，支持多视口/多 GPU 独立 `FLumenSceneData` | `[UE6] LumenSceneExtension.{h,cpp}`、`LumenSceneRenderer.h`、`LumenShowFlags.h` |
| **`LumenWorldCache` 重大重构** | 传统 Surface Cache 为主，早期世界缓存缺乏碎片管理与多反弹加速 | **1M 稀疏哈希表 + 512K 紧凑数据池解耦** + GPU FreeList 分配器 + **每帧 256 项无锁后向退碎片** + **父级剪贴图历史继承** + **3 反弹路径反向传播**（含可选 `MaterialSort` 材质排序） | `[UE6] LumenWorldCache.cpp`、`LumenWorldCache.{ush,Sampling.ush,Update.usf,Backprop.usf}` |
| **Ambient Lighting Volumes 集成** | Lumen 与传统环境光体积解耦 | 新增 `FLumenRadiosityProbeAmbientLightingVolumeTintCS` 及 `PROJECT_SUPPORTS_AMBIENTLIGHTINGVOLUME_ON_LUMEN`，贯穿 Radiosity、Screen Probes、HWRT 与 WorldCache 注入美术可控着色偏置 | `[UE6] LumenRadiosity.cpp:367-400, 853-953` |
| **Substrate 3D 蓝噪声反射 & RadianceCache 清理** | 2D 蓝噪声反射采样；保留旧 WebGPU 标量原子路径 | `[UE6] LumenReflections.usf:298, 366` 引入 `GenerateRandom3` 适配 Substrate 多层 BSDF 采样；RadianceCache 清理旧变通路径并新增 `min(ProbeTraceAllocator[0], MaxProbesToTrace)` 越界保护 | `[UE6] LumenReflections.usf`、`LumenRadianceCacheUpdate.usf` |

---

## 2. 代码架构与真实文件布局

### 2.1 真实目录树（核心子系统划分）

```text
[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/
├── 模块化扩展与核心管理
│   ├── LumenSceneExtension.{h,cpp}          # [UE6 新增] ISceneExtension、稀疏图元组、多视口/GPU FLumenSceneData
│   ├── LumenSceneRenderer.h                 # [UE6 新增] ISceneExtensionRenderer、AsyncCompute 编排入口
│   ├── LumenShowFlags.h                     # [UE6 新增] UE_DECLARE_MODULAR_SHOW_FLAGS(FLumenShowFlags)
│   ├── Lumen.{h,cpp} / LumenScene.cpp       # 全局阈值、格式与场景状态维护
│   └── LumenSceneData.h / LumenViewState.h  # 跨帧持久视图状态与卡片池
├── 世界空间缓存双引擎
│   ├── LumenWorldCache.{h,cpp}              # [UE6 重构] 1M/512K 解耦哈希缓存、退碎片、3 跳路径反传
│   ├── LumenSurfaceCache.cpp                # Mesh Cards 128×128 物理页、UAV Aliasing BC7/BC5/BC6H 压缩
│   ├── LumenSceneCardCapture.{h,cpp}        # 按需卡片光栅化与重采样捕获
│   ├── LumenSceneDirectLighting*.cpp        # Surface Cache 直接光剔除与 SWRT/HWRT 阴影
│   └── LumenRadiosity.{h,cpp}               # 卡片半球探针多反弹 + AmbientLightingVolume Tint
├── 最终收集与世界辐射缓存
│   ├── LumenScreenProbeGather.{h,cpp}       # 16×16 均匀 + 自适应探针放置、过滤、时域混合
│   ├── LumenScreenProbeImportanceSampling.cpp / LumenScreenProbeTracing.cpp / LumenScreenProbeFiltering.cpp
│   ├── LumenScreenSpaceBentNormal.cpp / LumenShortRangeAO.h / LumenShortRangeAOHardwareRayTracing.cpp
│   ├── LumenRadianceCache.{h,cpp} / LumenRadianceCacheHardwareRayTracing.cpp / LumenRadianceCacheInterpolation.h
│   └── LumenReSTIRGather.{h,cpp}            # 实验性屏幕空间 ReSTIR GI 路径
└── 高光反射、半透明体与 HWRT 公共层
    ├── LumenReflections.{h,cpp} / LumenReflectionTracing.cpp / LumenReflectionHardwareRayTracing.cpp
    ├── LumenTranslucencyVolumeLighting.{h,cpp} / LumenTranslucencyRadianceCache.cpp / RayTracedTranslucency.h
    └── LumenHardwareRayTracingCommon.{h,cpp} / LumenHardwareRayTracingMaterials.cpp / LumenDiffuseIndirect.cpp

[UE6] Engine/Shaders/Private/Lumen/
├── LumenWorldCache.{ush,Sampling.ush,Update.usf,Backprop.usf,GeneratePaths.usf,TracePaths.usf,MaterialSort.usf,DirectLighting.usf}
├── SurfaceCache/LumenSurfaceCache.{usf,ush,Sampling.ush}
├── Radiosity/LumenRadiosity.{usf,ush,Culling.usf,HardwareRayTracing.usf}
├── LumenScreenProbe{Common.ush,Gather.usf,ImportanceSampling.usf,Tracing.usf,Filtering.usf,GatherTemporal.usf}
├── LumenScreenSpaceBentNormal.{usf,ush}
├── LumenRadianceCache{Common.ush,Interpolation.ush,Update.usf,HardwareRayTracing.usf}
├── LumenReflections.{usf,Combine.ush} / LumenReflection{Tracing.usf,HardwareRayTracing.usf,Resolve.usf,DenoiserTemporal.usf,DenoiserSpatial.usf}
├── LumenReSTIRGather.usf / LumenTranslucencyVolumeLighting.usf
└── LumenHardwareRayTracingCommon.ush / LumenSoftwareRayTracing.ush / LumenScreenTracing.ush
```

### 2.2 核心 GPU 资源与精确位布局

#### 2.2.1 `[UE6]` `LumenWorldCache` 解耦哈希池布局（核实自 `[UE6] LumenWorldCache.ush` & `LumenWorldCacheSampling.ush`）

相较于 1:1 绑定的平坦哈希表，`[UE6]` `LumenWorldCache` 将**1M 稀疏索引表**与**512K 紧凑数据池**（`DataEntriesFraction = 0.5`）解耦，既维持低碰撞率（≤50% 负载因子），又将每帧光照/退碎片带宽砍半：

| GPU 缓冲资源 | 规模 / 格式 | 精确位布局（LSB → MSB）与工程角色 |
| :--- | :--- | :--- |
| **`RWLumenWorldCacheHashTable`** | 默认 $2^{20} = 1,048,576$ × `uint2` | `.x = HashKey`：`[0..7]` `CellCoord.x & 0xFF`、`[8..15]` `y & 0xFF`、`[16..23]` `z & 0xFF`、`[24..28]` `ClipmapIndex` (5b, `0..23`)、`[29..31]` `FaceIndex` (3b, **`1..6` 编号确保有效键永不为 0**)；`.y = DataIndex + 1`（`0` 表示无效/未就绪） |
| **`RWLumenWorldCacheEntryInfo`** | 默认 $524,288$ (512K) × `uint2` | `uint2(HashKey, HashTableIndex)`；空闲槽存 `INVALID_ENTRY_INDEX`；**反向指针**支持退碎片搬迁时 $O(1)$ 回写哈希表 |
| **`RWLumenWorldCacheEntryState`** | 512K × `PF_R16_UINT` | `[0..7]` `NumFramesUnused` (8b, 驱逐上限 `64`)；`[8..15]` `NumFramesAccumulated` (8b, 时域上限 `16`) |
| **`RWLumenWorldCacheAccumulation` / `IndirectAccumulation`** | 512K × `uint4` / `uint3` | **定点原子累积缓冲**（缩放因子 `LUMEN_WORLD_CACHE_ACCUMULATION_SCALE = 1000.0`）：`.xyz` 存量化预曝光辐射度和，`.w` 存样本权重和；持久化不清全表，仅由 `UpdateCS` 原地清零当帧活跃项 |
| **`RWLumenWorldCacheLighting` / `IndirectLighting`** | 512K × `Buffer<float4>` | 存经随机量化后的总出射光照与纯入射间接光（源码注释记录因主机着色器编译器 Bug 使用 `float4` 而非 `float3`） |
| **`RWLumenWorldCacheFreeList` + `Allocator`** | 512K × `uint` + `4×uint` | `Allocator[0..3]`：`[0] NUM_ALLOCATED`（最高活跃槽 + 1）、`[1] NUM_FREE`、`[2] FREE_END`（高于此阈值空闲槽弃用转尾部 bump 分配）、`[3] NEXT_INDEX` |

#### 2.2.2 `RadianceCache` 与 `SurfaceCache` 紧凑编码布局

| 结构 / 资源 | 格式 / 尺寸 | 精确位段或页布局（核实自 `LumenRadianceCacheInterpolation.ush:226-329` & `LumenSurfaceCache.cpp:101-114`） |
| :--- | :--- | :--- |
| **`RadianceProbeIndirectionTexture`** | `Texture3D<uint>` | `[0..15]` `ProbeIndex` (16b, `0xFFFFFFFF` 无效)；`[16..18]` `NumAdaptiveProbes` (3b, `MAX_ADAPTIVE_PROBES = 2`) |
| **`RadianceCacheDepthAtlas`** (`EncodeProbeDepth`) | `Texture2D<uint>` (`R16_UINT`) | `[0]` `bTwoSided`（借用 FP16 尾数最低位）；`[1..14]` FP16 `HitDistance`（截断 `& 0x7FFE`，上限 `65503.0`）；`[15]` `bFrontface`（借用 FP16 符号位）；`0xFFFF` 表示未命中 |
| **`SurfaceCache` 材质物理图集** | 物理页 `128×128`（有效逻辑页 `127×127`，留 1 px 边框） | 4 层经 RHI UAV Format Aliasing 实时压缩：`Depth (PF_G16)`、`Albedo (R8G8B8A8 → PF_BC7)`、`Normal (R8G8 → PF_BC5)`、`Emissive (R11G11B10F → PF_BC6H)`；加 3 张光照图集 `Direct` / `Indirect` / `FinalLightingAtlas` |

---

## 3. 核心算法原理与数学公式

### 3.1 `[UE6]` `LumenWorldCache` 四大核心算法

#### (1) 对齐相机的多级 Clipmap 与无锁哈希分配

`[UE6] LumenWorldCacheSampling.ush:59-74, 137-140` 设定首级半径 $R_0 = 512\text{ cm}$（`r.Lumen.WorldCache.FirstClipmapRadius`）、每级直径分辨率 $N_{\text{res}} = 80$（`ClipmapResolution`），故首级单元格边长 $S_0 = 2 R_0 / N_{\text{res}} = 12.8\text{ cm}$。给定缓存相对坐标 $P_{\text{rel}}$，Clipmap 索引与单元格尺寸为：

$$c = \operatorname{clamp}\!\left(\left\lfloor 0.5\,\log_2\!\left(\|P_{\text{rel}}\|^2 \cdot \left(\frac{2}{R_0}\right)^2\right) \right\rfloor,\, 0,\, 23\right), \qquad S(c) = 2^c S_0$$

世界坐标先量化至最细层整数网格 $\text{FinestCoord}$，再右移 $c$ 位得第 $c$ 级单元格坐标并取模 256 打包；哈希槽索引采用位移而非取模以消除除法指令：

$$h_0 = \text{XXHash32}(\text{HashKey}) \gg (32 - \text{MaxEntriesLog2})$$

辅以 4 步线性探测。首次 CAS 抢占空哈希槽成功后，调用 `AllocateWorldCacheEntryData()`（`LumenWorldCache.ush:108-125`）：先原子递减 `Allocator[NUM_FREE]` 尝试从 `FreeList` 弹出空闲槽；若无空闲或弹出索引 $\ge \text{FREE\_END}$，则退回尾部原子递增 `Allocator[NEXT_INDEX]` 分配新槽，随后双向写入 `EntryInfo[DataIndex]` 与 `HashTable[EntryIndex].y = DataIndex + 1`。

#### (2) 每帧 256 项无锁后向退碎片（`LumenWorldCacheDefragCS`）

为避免长时间运行后数据池尾部残留稀疏洞导致 `UpdateCS` 间接派发线程数不断膨胀，`[UE6] LumenWorldCacheUpdate.usf:158-400` 设计了零停顿渐进退碎片机制：
1. **`LumenWorldCacheUpdateCS`** 按**逆序** `DataIndex = NumAllocatedSlots - 1 - Tid` 扫描 `[0, NumAllocatedSlots)`，驱逐超时（`NumFramesUnused >= 64`）或越界（`any(abs(CellOffset) > MaxEntryCellOffset)`）条目，按 Wave 通过 `WavePrefixCountBits` + 单次 `InterlockedAdd` 批量将空闲槽压入 `FreeList`，并通过 `InterlockedMax` 记录新的最高活跃水位 `NUM_ALLOCATED`。
2. **`LumenWorldCacheDefragCS`** 每帧仅派发固定轻量预算 `NumDefragThreads = 256`（`r.Lumen.WorldCache.DefragDataEntriesPerFrame`），专门扫描尾部窗口 `[MinAllocatedPostDefrag, NumAllocatedSlots)`（其中 $\text{MinAllocatedPostDefrag} = \max(0, \text{NumAllocatedSlots} - 256)$）：
   - 尾部每个存活条目以 Wave 批量从 `FreeList` 弹出低位目标槽 `DstDataIndex`；
   - **严格防竞争不变量**：仅当 `DstDataIndex < MinAllocatedPostDefrag` 时才执行搬迁，禁止在退碎片窗口内部互相覆盖，彻底杜绝无锁搬迁读写竞争；
   - 将 `EntryInfo`、`EntryState`、`Lighting`、`IndirectLighting` 搬移至 `DstDataIndex`，清空原尾部槽，并通过反向指针 `HashTableIndex` 原子级回写 `HashTable[HashTableIndex].y = DstDataIndex + 1`，最后以 `WaveActiveMax(DstDataIndex) + 1` 同步收紧 `FREE_END` 与 `NEXT_INDEX`。

#### (3) 父级剪贴图历史继承（`FindWorldCacheParentEntry`）

当相机前进、远处几何首次切入更精细 Clipmap 层级成为新条目（`NumFramesAccumulated == 0`）时，直接从 0 累积会产生明显亮度闪变。`[UE6] LumenWorldCacheUpdate.usf:79-105, 200-226` 先将模 256 坐标解包至相对相机原点的有符号偏移 `[-128, 127]`：

$$\Delta = \text{select}\!\left(d \ge 128,\, d - 256,\, d\right), \quad d = (\text{Key.CellCoordMod256} - \text{OriginCell}_c) \mathbin{\&} \text{0xFF}$$

恢复完整单元格坐标后右移 1 位并提升层级：$K_{\text{parent}} = \bigl(((\text{OriginCell}_c + \Delta) \gg 1) \mathbin{\&} \text{0xFF},\; c + 1,\; \text{FaceIndex}\bigr)$。若父级存在有效历史，直接继承其光照与 `HistoryNumFramesAccumulated` 再与当帧样本混合（$N_{\text{acc}} = \min(N_{\text{hist}} + 1, 16)$，$w_{\text{hist}} = 1 - 1/N_{\text{acc}}$），实现无缝跨层级过渡。

#### (4) 3 反弹路径反向传播（`LumenWorldCacheBackpropCS`）

缓存由降采样屏幕瓦片（`PathDownsampleFactor = 8`，每 8×8 像素随机选 1 像素）发射最多 `MaxBounces = 3` 跳路径填充（每跳续行概率 `ContinueProbability = 0.5`）。所有顶点完成材质与直接光计算后，`[UE6] LumenWorldCacheBackprop.usf:30-83` 沿每条路径遍历顶点 $v \in [0, \text{MaxPathVertices})$：
- 若下一跳顶点 $v+1$ 有效，则读取缓存中下一跳预曝光总光照 $L_{\text{next}} = \text{LoadWorldCacheLighting}(\text{NextDataIndex}) \cdot \text{PreExposure}$；若缓存尚无历史（全零），则回退至下一跳本帧直接光 `PathVertexDirectLighting[v+1]`。
- 经 `MaxRayIntensity = 40.0` 钳制后，使用定点原子加（`ACCUMULATION_SCALE = 1000.0`）将总出射辐射度与纯入射间接辐射度反向写回当前顶点槽位：

$$L_{\text{total}, v} = L_{\text{direct}, v} + \rho_v \cdot L_{\text{next}}, \qquad \text{Accum}[d_v] \mathrel{+}= \left\lfloor L_{\text{total}, v} \cdot 1000 + 0.5 \right\rfloor$$

多反弹能量通过单条 3 跳路径与前帧缓存递推耦合，在数帧内即完成全场景收敛。

---

### 3.2 经典 Screen Probes、结构化重要性采样与 32-bit 短距 AO/GI

1. **均匀 + 自适应探针放置**（`LumenScreenProbeGather.cpp`）：基础网格按 `DownsampleFactor = 16`（`16×16` 像素）均匀布设，默认 `TracingOctahedronResolution = 8`（每探针 64 条射线）。自适应阶段在每块内测试 `NumAdaptiveProbes = 8` 个 Hammersley 候选像素：当周边基础探针平面深度插值权重和低于 `MIN_PROBE_INTERPOLATION_WEIGHT` 时生成自适应探针（总预算上限 `AdaptiveProbeAllocationFraction = 0.5`）。
2. **结构化重要性采样（Structured Importance Sampling）**：结合重投影的历史探针辐射度（缺失回退 Radiance Cache）得 `LightingPDF`，与 3 阶球谐/八面体 `BRDF PDF` 相乘得联合 PDF；在 LDS 内执行并行排序，回收 PDF 低于 `MinPDFToTrace` 的 **3 条低重要性射线配额**，用于将 **1 条最高 PDF 射线细分（Subdivide）为 4 条八面体子射线**，在不增加总射线数的前提下聚焦于门窗亮口与窄高光方向。
3. **空域探针过滤**：邻域探针命中距离先钳制为 $\min(d_{\text{neighbor}}, d_{\text{center}})$ 防穿透漏光，并施加平面深度权重与命中点视差角权重：

$$w_{\text{pos}} = 2^{-s\,(\Delta z / z)^2}, \qquad w_{\text{angle}} = 1 - \operatorname{sat}\!\left(\frac{\theta_{\text{hit}}}{\theta_{\max}}\right)$$

4. **32-bit 位掩码短距 AO / Bent Normal 与短距 GI**（`[UE6] LumenScreenSpaceBentNormal.usf:60-71, 169-206`）：
   - 沿随机切片方向角 $\phi = (\text{Slice} + \xi)\pi / N_{\text{slices}}$ 按二次步长展开 $\text{StepRadius} = (i + \xi)^2 \cdot \text{MaxFraction} / N_{\text{steps}}^2$，将每步地平线角区间 $[h_{\min}, h_{\max}]$ 量化映射至 32-bit 扇区掩码（`BITMASK_SECTOR_COUNT = 32`）。
   - 开启 `SHORT_RANGE_GI` 时，利用当步新遮挡比特数直接加权采样上一帧历史场景颜色 `PrevSceneColorTexture`（因 ShortRangeAO 在 AsyncCompute 与直接光照并行运行，只能读历史颜色并做深度一致性验证）：

$$w_{\text{SRGI}} = \frac{\operatorname{countbits}\!\left(\text{StepMask} \mathbin{\&} \sim\text{OccludedMaskForGI}\right)}{32}$$

### 3.3 World-Space Radiance Cache（6 级 Clipmap 与球面视差修正）

验证自 `[UE6] LumenRadianceCacheInterpolation.ush:190-205`：
1. **射线截断跳转（Ray Skipping）**：Screen Probe 追踪仅需推进至保证不穿透本单元格的最小跳过距离，超出即由 Radiance Cache 插值接管：

$$t_{\text{skip}}(c) = \text{ProbeTMin}(c) + \text{CellSize}(c)\sqrt{3}$$

2. **球面视差重投影与立体角雅可比修正（`SIMPLE_SPHERE_PARALLAX`）**：将世界空间查询射线与以探针为中心、半径 $R = \text{ReprojectionRadiusScale} \cdot \text{ProbeTMin}$ 的假想球求交，得交点 $P_{\text{hit}}$、行进距 $T$ 与修正采样方向 $d' = \operatorname{normalize}(P_{\text{hit}} - P_{\text{probe}})$，并施加精确立体角雅可比能量守恒因子：

$$\text{CorrectionFactor} = \frac{T^2}{R\,(d' \cdot d)}$$

探针图集采用等面积八面体映射（`EquiAreaSphericalMapping`），时域累积上限 `4` 帧，空域遮挡过滤使用 3×3/5×5 核配合 $\cos^{64}$ 方向权重。

### 3.4 Surface Cache、Radiosity 与 `LumenReflections` 粗糙度分段复用

- **Surface Cache 卡片查表与 Radiosity**：世界命中点投影至卡片局部空间，测试 4 个双线性深度纹素，按法线轴向权重与深度容差权重 $1 - \operatorname{sat}\!\left((|d_{\text{hit}} - d_{\text{texel}}| - b) / (0.25\,b)\right)$ 混合辐射度，并按射线锥宽度回写反馈 `(CardIndex | (DesiredResLevel << 24), PageCoord)` 驱动动态页流送；Radiosity 在卡片 Tile 上布设半球探针追踪多反弹间接光，施加 4-tap/13-tap 平面滤波（$2^{s\,d_{\text{rel}}^2}$）与 `[UE6]` `AmbientLightingVolume` 着色偏置。
- **Lumen Reflections 粗糙度偏置与复用混合**（`[UE6] LumenReflectionsCombine.ush:12-59`）：先施加三次 Hermite 平滑粗糙度偏置使中低粗糙度高光更锐利，再计算独立反射射线与 Screen Probe 粗糙高光的混合权重 $\alpha$：

$$x = \operatorname{sat}\!\left(\frac{r}{\text{ReflectionSmoothBias}}\right), \qquad r' = r\,(3x^2 - 2x^3)$$

$$\alpha = \operatorname{sat}\!\left(\bigl(r_{\max} - r\bigr)\cdot \text{InvRoughnessFadeLength}\right)$$

其中植被 $r_{\max}$ 默认 `0.2`，过渡带宽 `0.1`；仅当 $\alpha > 0$（或清漆层需要独立反射）才发射高光追踪射线；更粗糙表面直接复用 Screen Probe 粗糙高光，并在接近 `MaxRoughnessToEvaluateRoughSpecular = 0.8` 时平滑退化为纯漫反射。独立高光采样对 GGX 截断 `0.1` 偏置，在 `[UE6]` 借助 `GenerateRandom3` 支持 Substrate 3D 蓝噪声多层采样，最终经 5-tap 屏幕空间 BRDF 重加权（半径 `8 px`）、12 帧色调映射压缩时域过滤与 4-tap 双边空域滤波输出。

---

## 4. 运行逻辑与执行流

### 4.1 经典 / UE6 混合 Lumen 帧执行链

```mermaid
flowchart TD
    Pre["前置任务 (WT + RT)\nBeginGatherLights (UE::Tasks) + BeginUpdateSurfaceCacheTasks"] --> WorldSel{"世界表达模式"}
    WorldSel -->|"经典 Surface Cache"| SC["UpdateSurfaceCache (Mesh Cards 捕获 & UAV BC7/5/6H 压缩)\n-> RenderSurfaceCacheDirectLighting -> Radiosity (+ ALV Tint)"]
    WorldSel -->|"[UE6] LumenWorldCache\n(r.Lumen.WorldCache.Supported)"| WC["FLumenSceneRenderer::RenderWorldCache\nGeneratePaths -> Defrag(256) -> TracePaths -> DirectLighting -> Backprop -> Update"]
    SC --> RC["World-Space Radiance Cache\nMarkUsedProbes -> Update (6 Clipmaps) -> Spatial/Temporal Filter"]
    WC --> RC
    RC --> FinalGather{"Final Gather 分支"}
    FinalGather -->|"默认 Screen Probes"| SP["LumenScreenProbeGather (可 AsyncCompute)\n16x16 + 8 Hammersley 自适应 -> 结构化 IS\n-> HZB/SDF/HWRT 追踪(Ray-Skip 查 RC) -> 滤波 + 32b ShortRangeAO/GI"]
    FinalGather -->|"实验性 ReSTIR"| ReSTIR["LumenReSTIRGather\n2x2 降采样初始采样 -> 时域 + 2趟空域蓄水池重采样"]
    RC --> Trans["ComputeTranslucencyGIVolume\n32px 视锥 Froxel 2阶 SH 体 (供 VolumetricFog / 半透明)"]
    SP --> Refl["LumenReflections\n按粗糙度分段复用 SP 或独立追踪 (HZB->SDF/HWRT + Substrate 3D 蓝噪声)\n-> 5-tap BRDF 重建 -> 12帧时域 + 双边空域降噪"]
    ReSTIR --> Refl
    Refl --> Comp["DiffuseIndirectComposite & Reflections 合成至 HDR SceneColor"]
    SC -. "帧尾回读 Feedback 缓冲" .-> Pre
```

### 4.2 `[UE6]` `LumenWorldCache` 单帧解耦更新与退碎片流

```mermaid
sequenceDiagram
    autonumber
    participant GP as GeneratePathsCS
    participant DF as DefragCS
    participant TP as TracePaths
    participant DL as DirectLightingCS
    participant BP as BackpropCS
    participant UP as UpdateCS

    GP->>GP: 每 8x8 瓦片随机选 1 像素生成首跳射线
    DF->>DF: 扫描尾部 256 槽并弹出低位空闲槽搬迁与回写 HashTable
    Note over DF,TP: 退碎片在路径写入前完成以保障零竞争
    TP->>TP: 追踪至多 3 跳并分配数据池槽位 (可选 Bookmark 与材质排序)
    DL->>DL: 对有效路径顶点执行 Inline RT WRS NEE 直接光阴影采样
    BP->>BP: 沿路径回传 Direct + Albedo * Next 并定点原子加 (x1000)
    UP->>UP: 逆序扫描池并继承父 Clipmap 历史, 16 帧累积并重建 FreeList
```

---

## 5. 上下游交互契约与跨线程/模块边界

### 5.1 所属模块 `.Build.cs` 真实依赖

`Lumen` 编入 `Renderer` 模块（核实自 `[UE5.10] Engine/Source/Runtime/Renderer/Renderer.Build.cs`）：

| 依赖类别 | 模块列表 |
| :--- | :--- |
| **`PublicDependencyModuleNames`** | `Core`、`Engine` |
| **`PrivateDependencyModuleNames`** | `TargetPlatform`、`GeometryCore`、`NaniteUtilities`、`CoreUObject`、`ApplicationCore`、`RenderCore`、`ImageWriteQueue`、`RHI`、`MaterialShaderQualitySettings`、`StateStream`、`TraceLog` |
| **`DynamicallyLoadedModuleNames`** | `HeadMountedDisplay`、`EyeTracker` |

### 5.2 上游生产者与下游消费者契约

| 方向 | 关联模块 | 交互契约与共享数据 |
| :--- | :--- | :--- |
| **上游几何与加速结构** | [Nanite](./nanite.md) / [GPUScene](./gpuscene-sceneculling.md) / `DistanceField` | 消费 `SceneDepth`、`Closest/FurthestHZB`、`Velocity`、GBuffer/[Substrate](./substrate.md)；SWRT 消费 `GlobalDistanceField` & `MeshSDF`；HWRT 消费 `TLAS`、`FarFieldTLAS`、`NaniteRayTracing` 与 `FLumenSceneExtension::LandscapeToNaniteProxyMap` |
| **共享随机基础设施** | `StochasticLighting`（与 [MegaLights](./megalights.md) 共用） | 复用 `StochasticLighting::GetStateFrameIndex`、Tile 分类、4-rooks 抖动与重投影编码 |
| **上游环境与光源** | `ForwardLightData` / [SkyAtmosphere](./atmosphere-volumetrics-hair-water.md) / `AmbientLightingVolume` | 消费视锥/世界光网格、天空盒/大气捕获、`FAmbientLightingVolumeUniformParameters` |
| **下游消费者** | [VolumetricFog & SingleLayerWater](./atmosphere-volumetrics-hair-water.md) / 半透明 / [PostProcess (TSR)](./postprocess-tsr-aces2.md) | 向 `VolumetricFog` 与半透明提供 `TranslucencyGIVolume`（2 阶 SH）；向主光照管线输出漫反射 GI、Rough/ClearCoat/Specular 反射与 BentNormal；残余高频噪声交由 TSR 收敛 |

### 5.3 跨线程与多队列同步边界

1. **GT → RT 场景扩展更新**：`FLumenSceneExtension::FUpdater` 监听 `FScene` 脏图元状态，在 RT 增删改 `FScenePrimitiveData::TDataArraySparse<FPrimitiveGroupIndexArray>` 并维护每视图/多 GPU 隔离的 `FLumenSceneData`（通过 `FLumenSceneDataKey{ViewUniqueId, GPUIndex}` 索引）。
2. **RT ↔ Worker Threads（`UE::Tasks::FTask`）**：`FLumenSceneRenderer::BeginGatherLights` 依赖 `IVisibilityTaskData` 与 `UpdateLightFunctionAtlasTask` 在工作线程异步收集 Surface Cache 直接光列表；`BeginUpdateSurfaceCacheTasks` 在 RDG 构图期并行筛选待捕获卡片页。
3. **Graphics ↔ AsyncCompute 重叠**：`FLumenSceneRenderer::DispatchAsyncIndirectLightingWork` 将 `RenderFinalGather`、`ComputeTranslucencyGIVolume`、`RenderReflections`、`RenderSurfaceCacheDirectLighting`、`RenderSurfaceCacheRadiosity` 以及 `[UE6]` `RenderWorldCache`（`r.Lumen.WorldCache.AsyncCompute = 1` 且支持异步光追派发时）以 `ERDGPassFlags::AsyncCompute` 调度至异步计算队列，与主图形队列直接光或阴影渲染重叠；RDG 自动在 `SceneDepth`/HZB/GBuffer 就绪处 Fork、在 `SceneColor` 合成前 Join。
4. **GPU → CPU 异步回读**：`BeginGatheringSurfaceCacheFeedback` / `FinishGatheringSurfaceCacheFeedback` 将本帧卡片分辨率反馈缓冲异步读回，驱动后续帧的 Mesh Card 虚拟页流送分配（允许 1–2 帧延迟避免管线停顿）。

> **NewRustEngine 对标入口**：NRE 中混合 GI、辐射缓存与时空降噪架构演进对照见 [`render-lighting`](../../modules/render-lighting.md) 与 [`render-denoise`](../../modules/render-denoise.md)。

---

## 6. 关键配置（CVar / 宏 / 编译特性）与源码核实索引

### 6.1 核心 CVar 配置表（核实自 `[UE6]` 源码）

| 归属子系统 | CVar 名称 | 默认值 | 工程作用 |
| :--- | :--- | :---: | :--- |
| **UE6 WorldCache** | `r.Lumen.WorldCache.Supported` / `.Allowed` | `false` / `true` | 项目只读编译开关 / 运行时允许开关（开启后 HWRT 采样 WorldCache 替代 Surface Cache） |
| **UE6 WorldCache** | `r.Lumen.WorldCache.MaxEntriesLog2` / `.DataEntriesFraction` | `20` (1M) / `0.5` (512K) | 稀疏哈希表规模（$2^{20}$）与紧凑数据池比例 |
| **UE6 WorldCache** | `r.Lumen.WorldCache.DefragDataEntriesPerFrame` | `256` | 每帧尾部后向退碎片处理条目预算 |
| **UE6 WorldCache** | `r.Lumen.WorldCache.FirstClipmapRadius` / `.ClipmapResolution` | `512.0` / `80` | 首级 Clipmap 半径（cm）与直径网格数（$S_0 = 12.8\text{ cm}$） |
| **UE6 WorldCache** | `r.Lumen.WorldCache.PathDownsampleFactor` / `.MaxBounces` / `.ContinueProbability` | `8` / `3` / `0.5` | 路径种子瓦片步长、最大弹射数与俄罗斯轮盘续行概率 |
| **UE6 WorldCache** | `r.Lumen.WorldCache.MaxFramesAccumulated` / `.NumFramesToKeepUnusedEntries` | `16.0` / `64` | 缓存时域累积上限帧数与未命中条目驱逐阈值 |
| **UE6 WorldCache** | `r.Lumen.WorldCache.AsyncCompute` / `.MaterialSort` | `true` / `false` | 异步计算卸载开关；是否启用 Inline 追踪 + 按材质排序 + BookmarkResolve |
| **Screen Probes** | `r.Lumen.ScreenProbeGather.DownsampleFactor` / `.TracingOctahedronResolution` | `16` / `8` | 均匀探针屏幕步长（px）与每探针追踪八面体分辨率（8×8 = 64 射线） |
| **Screen Probes** | `r.Lumen.ScreenProbeGather.NumAdaptiveProbes` / `.AdaptiveProbeAllocationFraction` | `8` / `0.5` | 每瓦片自适应候选数与自适应探针总预算占比 |
| **Screen Probes** | `r.Lumen.ScreenProbeGather.Temporal.MaxFramesAccumulated` / `.DistanceThreshold` | `10.0` / `0.01` | 时域累积上限帧数与相对深度拒绝阈值（植被为 `0.03`） |
| **Surface Cache** | `r.LumenScene.SurfaceCache.Compress` / `.DilationMode` | `1` (UAV Aliasing) / `0` | 运行时 BC7/BC5/BC6H 压缩策略与单纹素边界膨胀模式 |
| **ReSTIR Gather** | `r.Lumen.ReSTIRGather.DownsampleFactor` / `.SpatialResampling.NumPasses` | `2` / `2` | 实验性 ReSTIR GI 降采样因子与空域重采样趟数（每趟 4 样本） |
| **Translucency** | `r.Lumen.TranslucencyVolume.GridPixelSize` / `.TracingOctahedronResolution` / `.EndDistanceFromCamera` | `32` / `3` / `8000.0` | 半透明 GI 视锥体素像素步长、追踪八面体尺寸与远端覆盖距离（cm） |

### 6.2 关键编译宏与平台特性

- `LUMEN_WORLD_CACHE_RW` / `LUMEN_WORLD_CACHE_STORE_INDIRECT_LIGHTING` / `LUMEN_WORLD_CACHE_ALLOW_FILTERING`（`LumenWorldCache` 读写与 Hit-Lighting 纯间接光通道开关）
- `SHORT_RANGE_GI`、`BITMASK_SECTOR_COUNT = 32`、`HORIZON_SEARCH_USE_HZB`（32-bit 位掩码短距 AO 与屏幕空间近场溢色）
- `RADIANCE_PROBE_MAX_CLIPMAPS = 6`、`MAX_ADAPTIVE_PROBES = 2`、`SIMPLE_SPHERE_PARALLAX`
- `PROJECT_SUPPORTS_AMBIENTLIGHTINGVOLUME_ON_LUMEN`（`[UE6]` 环境光体积着色集成）
- `SUBSTRATE_GBUFFER_FORMAT`（Substrate 材质反射分支与 `GenerateRandom3` 3D 蓝噪声）
- `UE_DECLARE_MODULAR_SHOW_FLAGS(FLumenShowFlags, ...)`（`ScreenTraces` / `DetailTraces` / `GlobalTraces` / `FarFieldTraces` / `SecondaryBounces` / `ShortRangeAmbientOcclusion`）

### 6.3 源码核实索引

- UE6 模块化扩展与 ShowFlags：`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/{LumenSceneExtension.h, LumenSceneRenderer.h, LumenShowFlags.h}`
- UE6 WorldCache 全链路与 CVar：`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/LumenWorldCache.cpp:27-320, 1250-1701`
- UE6 WorldCache 稀疏哈希、分配器与定点累积：`[UE6] Engine/Shaders/Private/Lumen/{LumenWorldCache.ush, LumenWorldCacheSampling.ush}`
- UE6 WorldCache 退碎片与父级继承：`[UE6] Engine/Shaders/Private/Lumen/LumenWorldCacheUpdate.usf:79-105, 158-401`
- UE6 WorldCache 3 反弹反向传播：`[UE6] Engine/Shaders/Private/Lumen/LumenWorldCacheBackprop.usf:20-83`
- Screen Probes 与 32-bit 短距 AO/GI：`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/LumenScreenProbeGather.cpp:30-250`、`[UE6] Engine/Shaders/Private/Lumen/LumenScreenSpaceBentNormal.usf:59-253`
- Radiance Cache 编码与 Ray-Skip：`[UE6] Engine/Shaders/Private/Lumen/LumenRadianceCacheInterpolation.ush:9-205, 225-340`
- Surface Cache UAV 压缩与 Radiosity ALV：`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/{LumenSurfaceCache.cpp:16-114, LumenRadiosity.cpp:367-400, 853-953}`
- Reflections 粗糙度混合与 3D 蓝噪声：`[UE6] Engine/Shaders/Private/Lumen/{LumenReflectionsCombine.ush, LumenReflections.usf:298, 366}`
- ReSTIR Gather 与 TranslucencyVolume：`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/{LumenReSTIRGather.cpp:32-120, LumenTranslucencyVolumeLighting.cpp:32-160}`
