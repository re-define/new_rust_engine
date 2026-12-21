# Unreal Engine 5.10 / 6.0 模块依赖拓扑、`.Build.cs` 真实边界与跨线程契约

> 本文档直接基于本地只读仓库 `[UE5.10]` 实采提取的 **45 份核心 Runtime & Plugin `.Build.cs` 清单**（含逐行核验 `AutoRTFM.Build.cs` 与 `StateTreeModule.Build.cs`）以及 `[UE6]` 模块化场景扩展源码（`LumenSceneExtension.h`、`LumenSceneRenderer.h`、`LumenShowFlags.h`、`MegaLights.h`、`MegaLightsViewFamilyConfig.h`），系统阐述 UE 5.10 / 6.0 的 **六大核心解耦边界**、**真实模块依赖拓扑表**与 **跨线程所有权同步矩阵**。

[返回 UE 文档中心](./README.md) · [UE 全景架构与帧流水线](./architecture.md) · [29 个核心模块总索引](./modules.md) · [全模块差距分析](./05-engine-gap-analysis-and-roadmap.md) · [对照 NRE CI 边界守卫](../module-boundaries.md)

---

## 1. UnrealBuildTool（`.Build.cs`）依赖机制与六大解耦边界总览

Unreal Engine 通过 UnrealBuildTool（UBT）的 `.Build.cs` 模块规则声明构建期与链接期拓扑，核心区分四类依赖强度：

1. **`PublicDependencyModuleNames`**：传递暴露给上游消费者（符号与头文件均对外可见），要求严格最小化，避免头文件污染与编译雪崩；
2. **`PrivateDependencyModuleNames`**：仅模块内部实现（`.cpp`）链接与包含，切断对调用方的传递耦合（例如 `Core` 私有接入 `AutoRTFM`、`FastGeoStreaming` 全私有依赖 `Chaos`/`RenderCore`/`RHI`）；
3. **`PrivateIncludePathModuleNames` / `PublicIncludePathModuleNames`**：纯头文件可见而**不产生链接边**，典型用于底层反破环（如 `AutoRTFM.Build.cs` 仅向 `Core` 索取 `HAL/Platform.h` 的 `DLLEXPORT` 宏）；
4. **`DynamicallyLoadedModuleNames`**：运行期经 `FModuleManager` 按需加载，彻底从静态依赖图解耦（如 `Core` 对 `DerivedDataCache`/`Virtualization`，`UAF` 对 `UAFUncookedOnly`）。

```mermaid
flowchart LR
    B1["边界 1: Core / AutoRTFM\n头文件反破环与底层隔离"] --> B2["边界 2: StateStream / FastGeo\n零 UObject GT->RT 契约"]
    B2 --> B3["边界 3: Chaos / Mover / UAF\nPT-WT-GT 分离与桥接插件分层"]
    B1 --> B4["边界 4: RHI / RHICore\n零图形 API 泄漏抽象"]
    B4 --> B5["边界 5: RenderCore (RDG)\n特性 Pass 与后端屏障解耦"]
    B5 --> B6["边界 6: UE6 ISceneExtension\n拆解单体 DeferredSceneRenderer"]
```

---

## 2. 六大核心解耦边界逐条解析

### 边界 1：`Core` / `AutoRTFM` 底层隔离与零循环破环

- **真实源码锚点**：`[UE5.10] Engine/Source/Runtime/AutoRTFM/AutoRTFM.Build.cs`、`[UE5.10] Engine/Source/Runtime/Core/Core.Build.cs`、`[UE5.10] Engine/Source/Runtime/CoreUObject/CoreUObject.Build.cs`。
- **解耦机制**：
  - `Core` 是全引擎运行时根模块，向上严禁依赖 `CoreUObject`、`Engine`、`RHI` 或任何插件；但其内部需要私有接入 `AutoRTFM` 以提供 `FTransactionallySafeMutex` 与内存事务回调；
  - 为防止 `Core <-> AutoRTFM` 形成编译循环，`AutoRTFM.Build.cs` **不声明任何 `Public/PrivateDependencyModuleNames`**，仅通过 `PrivateIncludePathModuleNames.Add("Core")` 读取 `HAL/Platform.h` 的导出宏，并显式声明 `PrivateDefinitions.Add("SUPPRESS_PER_MODULE_INLINE_FILE")` 禁用 `Core` 的全局 `operator new/delete` 重载；
  - `CoreUObject` 仅公共依赖 `Core, TraceLog, CorePreciseFP, Json`，私有接入 `AutoRTFM, Projects`，向上同样不反向依赖 `Engine` 或 `Renderer`。

### 边界 2：`StateStream` / `FastGeoStreaming` 零 `UObject` GT→RT 契约

- **真实源码锚点**：`[UE5.10] Engine/Source/Runtime/StateStream/StateStream.Build.cs`、`[UE5.10] Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/FastGeoStreaming.Build.cs`、`[UE5.10] Engine/Plugins/Experimental/PCGInterops/PCGFastGeoInterop/Source/PCGFastGeoInterop/PCGFastGeoInterop.Build.cs`。
- **解耦机制**：
  - `StateStream` 的全部依赖仅为公共的 `Core, CoreUObject`，完全独立于 `Engine` 与 `Renderer`；因此 `Engine`、`RenderCore`、`Renderer` 均可作为平等消费者接入 `StateStream`，用无锁 `FPow2ChunkedArray` + CoW `FTick` 完成 GT 写入与 RT 时间连续插值消费，彻底避免传统 `UObject` 指针泄漏至渲染线程；
  - `FastGeoStreaming` 将所有引擎依赖（`Core, CoreUObject, Engine, NavigationSystem, Chaos, PhysicsCore, RenderCore, RHI, TraceLog`）全部收敛在 `PrivateDependencyModuleNames` 中，不向游戏逻辑暴露 `UActorComponent` 继承层次，在后台异步构建纯静态几何后直接注册到 `FScene` / `GPUScene` 与 `Chaos`；
  - `PCG` 与 `FastGeoStreaming` 彼此零直接依赖，而是由独立互操作插件 `PCGFastGeoInterop` 私有同时引入 `FastGeoStreaming, PCG` 完成程序化静态几何的零组件直写。

### 边界 3：`Chaos` / `Mover` / `UAF` 的 PT–WT–GT 解耦与插件化动画生态

- **真实源码锚点**：`ChaosCore.Build.cs`、`Chaos.Build.cs`、`Mover.Build.cs`、`ChaosMover.Build.cs`、`MoverAnimNext.Build.cs`、`UAF.Build.cs`、`UAFAnimGraph.Build.cs`、`UAFPoseSearch.Build.cs`、`UAFChooser.Build.cs`、`UAFStateTree.Build.cs`、`UAFWarping.Build.cs`、`UAFControlRig.Build.cs`、`UAFMass.Build.cs`。
- **解耦机制**：
  - **物理内核零 `Engine` 依赖**：`ChaosCore` 仅依赖 `Core, IntelISPC`；`Chaos` 公共依赖 `AutoRTFM, Core, CoreUObject, ChaosCore, GeometryCore, Voronoi, NNE` 等，**不依赖 `Engine`**，从而保证刚体与约束内核可纯数学独立运行于异步物理线程（PT），与 `UWorld`/Actor 生命周期彻底分离；
  - **`Mover` 与 `UAF` 零直接互依**：`Mover`（依赖 `Core, NetCore, NetworkPrediction, MotionWarping` 及私有 `Chaos, Engine, PoseSearch`）与 `UAF`（依赖 `Core, CoreUObject, RigVM, Engine, RenderCore`）彼此没有任何依赖边；两者在 PT 子步内联求值所需的耦合被精确隔离进两个桥接插件——`ChaosMover`（桥接 `Mover` 与 `Chaos`/`Engine`）和 `MoverAnimNext`（公共依赖 `Core, Mover, UAF, UAFAnimNode, PoseSearch`，私有接入 `ChaosMover, UAFAnimGraph`）；
  - **`UAF` 特性桥接插件矩阵**：`PoseSearch`、`Chooser`、`StateTreeModule`、`MotionWarping`、`ControlRig`、`MassEntity` 均为独立通用运行时模块，绝不反向引用 `UAF`；所有 UAF 集成均由单向桥接模块（`UAFPoseSearch`、`UAFChooser`、`UAFStateTree`、`UAFWarping`、`UAFControlRig`、`UAFMass`）向上聚合，防止通用 AI/动画工具链彼此粘连。

### 边界 4：`RHI` / `RHICore` 零后端图形 API 泄漏

- **真实源码锚点**：`[UE5.10] Engine/Source/Runtime/RHI/RHI.Build.cs`、`[UE5.10] Engine/Source/Runtime/RHICore/RHICore.Build.cs`、`[UE5.10] Engine/Source/Runtime/VulkanRHI/VulkanRHI.Build.cs`。
- **解耦机制**：
  - `RHICore` 仅私有依赖 `Core`；`RHI` 仅私有依赖 `Core, TraceLog, ApplicationCore, Cbor`（及 Windows 平台下的探测头 `WindowsD3D`），**绝对禁止依赖 `VulkanRHI`、`D3D12RHI`、`RenderCore` 或 `Renderer`**；
  - `VulkanRHI` 单向私有依赖 `RHI, RHICore, RenderCore`（以及 `Core, CoreUObject, ApplicationCore, Engine`），通过全局多态工厂 `FDynamicRHI`（`GDynamicRHI`）与虚接口 `IRHICommandContext` / `FRHICommandList` 在运行期注入，确保上层着色器、材质与 RDG 零感知 Vulkan 原生句柄细节。

### 边界 5：`RenderCore`（`FRDGBuilder`）分离特性 Pass 与后端屏障

- **真实源码锚点**：`[UE5.10] Engine/Source/Runtime/RenderCore/RenderCore.Build.cs`、`[UE5.10] Engine/Source/Runtime/Renderer/Renderer.Build.cs`。
- **解耦机制**：
  - `RenderCore` 仅公共依赖 `RHI, CoreUObject`，私有依赖 `Core, ShaderRuntime, Projects, ApplicationCore, TraceLog, StateStream`，**严禁反向依赖 `Renderer` 或任何具体 RHI 后端**；
  - `Renderer` 内部的全部高阶特性（Nanite / Substrate / VT / VSM / Lumen / LumenPT / MegaLights / Volumetrics / PostProcess）仅通过声明式 `BEGIN_SHADER_PARAMETER_STRUCT` 向 `FRDGBuilder` 描述逻辑资源读写与队列偏好（Graphics vs AsyncCompute），彻底剥离显式图像布局转换、跨队列信号量与瞬态显存池管理——这些关注点由 `RenderCore` 的死 Pass 裁剪、RenderPass 合并、紧致 Fork/Join 围栏与 1D 瞬态堆别名统一求解，再下发 `RHI` 翻译为 `VulkanRHI` Sync2 屏障。

### 边界 6：`[UE6]` `ISceneExtension` / `ISceneExtensionRenderer` + 模块化 ShowFlags 拆解单体渲染器

- **真实源码锚点**：`[UE5.10] Engine/Source/Runtime/Renderer/Private/SceneExtensions.h`、`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/LumenSceneExtension.h`、`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/LumenSceneRenderer.h`、`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/LumenShowFlags.h`、`[UE6] Engine/Source/Runtime/Renderer/Private/Lumen/Lumen.cpp`、`[UE6] Engine/Source/Runtime/Renderer/Private/MegaLights/MegaLights.h`、`[UE6] Engine/Source/Runtime/Renderer/Internal/MegaLights/MegaLightsViewFamilyConfig.h`。
- **解耦机制**：在 UE 5 早期版本中，`FScene` 与 `FDeferredShadingSceneRenderer` 长期膨胀为包含数十个渲染特性成员的“上帝类”。UE 5.10 引入并在 **`[UE6]` 大规模落地** 四套去中心化扩展契约：
  1. **持久场景扩展（`ISceneExtension`）**：通过 `DECLARE_SCENE_EXTENSION` / `IMPLEMENT_SCENE_EXTENSION` 自动注册到 `FSceneExtensionRegistry`，在 `FScene` 构造时实例化并经 `InitExtension(FScene&)` 发现依赖扩展。`[UE6]` 新增 `FLumenSceneExtension`（接管 `DefaultLumenSceneData`、多视图/多 GPU 变体与 `PrimitiveGroupIndices` 稀疏数组）与 `FMegaLightsSceneExtension`；
  2. **场景增量更新器（`ISceneExtensionUpdater`）**：以标准五阶段钩子（`PreLightsUpdate` / `PostLightsUpdate` / `PreSceneUpdate` / `PostSceneUpdate` / `PostGPUSceneUpdate`）响应 `FScene` 图元与光源变更集，消除 `FScene::UpdateAllPrimitiveSceneInfos` 中的硬编码特性分支；
  3. **帧级渲染器扩展（`ISceneExtensionRenderer`）**：由 `CreateRenderer(FSceneRendererBase&, const FEngineShowFlags&)` 按帧按需创建，挂载 6 个标准帧生命周期钩子（`PreVisibilityTasks` → `PreInitViews` → `UpdateViewData` → `UpdateSceneUniformBuffer` → `PreRender` → `PostRender`）。`[UE6]` 将 Lumen 与 MegaLights 的全部 RDG 调度方法迁入 `FLumenSceneRenderer` 与 `FMegaLightsSceneRenderer`；
  4. **模块化 ShowFlags 与视图族扩展数据**：`LumenShowFlags.h` 通过 `UE_DECLARE_MODULAR_SHOW_FLAGS(FLumenShowFlags, LUMEN_SHOW_FLAGS)` 与 `Lumen.cpp` 的 `UE_IMPLEMENT_MODULAR_SHOW_FLAGS(FLumenShowFlags, Lumen, SFG_Lumen)` 声明自治开关，不再修改核心 `FEngineShowFlags` 巨型宏；`MegaLightsViewFamilyConfig.h` 继承 `ISceneViewFamilyExtentionData`（通过导出指针 `GSubclassIdentifier` 做 $O(1)$ 查找），实现每视图族无侵入参数覆写。

---

## 3. 核心 Runtime 与 Plugin 模块真实 `.Build.cs` 依赖全景表

下表全部直接提取自本地 `[UE5.10]` 真实 `.Build.cs` 文件（共 **45 个核心运行时与插件模块**，Editor 仅构建期分支依赖以 *(Ed: ...)* 标出，零手工估算）：

| 层级 | 模块名称 | `.Build.cs` 源码路径（`[UE5.10]`） | `PublicDependencyModuleNames`（对外传递） | `PrivateDependencyModuleNames`（内部封装） |
| :---: | :--- | :--- | :--- | :--- |
| **L0** | **`AutoRTFM`** | `Engine/Source/Runtime/AutoRTFM/AutoRTFM.Build.cs` | *（无）* | *（无；仅 `PrivateIncludePathModuleNames: Core`，禁用 Core `new/delete`）* |
| **L0** | **`Core`** | `Engine/Source/Runtime/Core/Core.Build.cs` | `GuidelinesSupportLibrary`, `TraceLog`, `AtomicQueue` | `BuildSettings`, `AutoRTFM`, `mimalloc`/`mimalloc212`, `libpas`, `Detours`, 平台剖析库（动态加载 `DerivedDataCache`, `Virtualization`） |
| **L0** | **`CoreUObject`** | `Engine/Source/Runtime/CoreUObject/CoreUObject.Build.cs` | `Core`, `TraceLog`, `CorePreciseFP`, `Json` | `AutoRTFM`, `Projects`, `libpas` *(Ed: `DerivedDataCache`)* |
| **L0** | **`StateStream`** | `Engine/Source/Runtime/StateStream/StateStream.Build.cs` | `Core`, `CoreUObject` | *（无）* |
| **L1** | **`Engine`** | `Engine/Source/Runtime/Engine/Engine.Build.cs` | `Core`, `CoreOnline`, `CoreUObject`, `FieldNotification`, `NetCore`, `ImageCore`, `Json`, `JsonUtilities`, `SlateCore`, `Slate`, `InputCore`, `Messaging`, `RenderCore`, `RHI`, `AssetRegistry`, `GameplayTags`, `MeshDescription`, `Static/SkeletalMeshDescription`, `PakFile`, `PhysicsCore`, `StateStream`, `ApplicationCore`, `ClothingSystemRuntimeInterface`, `IoStoreOnDemandCore` 等 | `AnimationCore`, `AutoRTFM`, `Networking`, `Landscape`, `UMG`, `Projects`, `TypedElementFramework/Runtime`, `MaterialShaderQualitySettings`, `AudioMixer`, `IntelISPC`, `TraceLog`, `UniversalObjectLocator`, `GeometryCore`, `IoStoreOnDemand` *(Ed: `DerivedDataCache`, `Kismet`, `UnrealEd`, `TextureCompressor`)* |
| **L1** | **`FastGeoStreaming`** | `Engine/Plugins/Experimental/FastGeoStreaming/Source/FastGeoStreaming/FastGeoStreaming.Build.cs` | *（无）* | `Core`, `CoreUObject`, `Engine`, `NavigationSystem`, `Chaos`, `PhysicsCore`, `RenderCore`, `RHI`, `TraceLog` *(Ed: `UnrealEd`)* |
| **L1** | **`Landscape`** | `Engine/Source/Runtime/Landscape/Landscape.Build.cs` | *（无）* | `Core`, `CoreUObject`, `ApplicationCore`, `Engine`, `RenderCore`, `ImageCore`, `MathCore`, `RHI`, `Renderer`, `Foliage`, `GeometryCore`, `TraceLog`, `DeveloperSettings`, `MeshDescription` *(Ed: `UnrealEd`, `MeshBuilder`)* |
| **L1** | **`MassEntity`** | `Engine/Source/Runtime/MassEntity/MassEntity.Build.cs` | `Core`, `CoreUObject`, `Engine`, `DeveloperSettings`, `MassCore`, `TraceLog` | `RewindDebuggerRuntimeInterface` *(Ed: `UnrealEd`, `EditorSubsystem`)* |
| **L1** | **`MassLOD`** | `Engine/Plugins/Runtime/MassGameplay/Source/MassLOD/MassLOD.Build.cs` | `Core`, `CoreUObject`, `Engine`, `AIModule`, `MassCore`, `MassEntity`, `MassCommon`, `MassSimulation`, `MassSpawner` | *(Ed: `UnrealEd`)* |
| **L1** | **`MassCrowd`** | `Engine/Plugins/AI/MassCrowd/Source/MassCrowd/MassCrowd.Build.cs` | `AIModule`, `MassCore`, `MassEntity`, `Core`, `CoreUObject`, `Engine`, `MassActors`, `MassCommon`, `MassLOD`, `MassMovement`, `MassNavigation`, `MassZoneGraphNavigation`, `MassNetwork`, `MassReplication`, `MassAIReplication`, `MassSignals`, `MassSimulation`, `MassSpawner`, `MassRepresentation`, `MassAIBehavior`, `NetCore`, `StateTreeModule`, `ZoneGraph`, `ZoneGraphAnnotations`, `ZoneGraphDebug` | *（无）* |
| **L1** | **`ZoneGraph`** | `Engine/Plugins/Runtime/ZoneGraph/Source/ZoneGraph/ZoneGraph.Build.cs` | `Core`, `CoreUObject`, `Engine`, `RHI`, `RenderCore`, `DeveloperSettings`, `MassCore`, `MassEntity` | *(Ed: `EditorFramework`, `UnrealEd`)* |
| **L1** | **`SmartObjectsModule`** | `Engine/Plugins/Runtime/SmartObjects/Source/SmartObjectsModule/SmartObjectsModule.Build.cs` | `Core`, `CoreUObject`, `DeveloperSettings`, `Engine`, `AIModule`, `GameplayTags`, `GameplayAbilities`, `RHI`, `WorldConditions`, `NavigationSystem`, `TargetingSystem`, `PropertyBindingUtils`, `MassCore`, `MassEntity` *(Ed: `UnrealEd`, `BlueprintGraph`)* | `RenderCore`, `InputCore` |
| **L1** | **`PCG`** | `Engine/Plugins/PCG/Source/PCG/PCG.Build.cs` | `ComputeFramework`, `Core`, `CoreUObject`, `DeveloperSettings`, `Engine`, `Foliage`, `GeometryAlgorithms`, `GeometryCore`, `GeometryFramework`, `Landscape`, `PhysicsCore`, `Projects`, `RenderCore`, `RHI` | `NavigationSystem`, `PCGCompute`, `Renderer`, `Voronoi`, `Json` *(Ed: `UnrealEd`, `InteractiveToolsFramework`)* |
| **L1** | **`PCGFastGeoInterop`** | `Engine/Plugins/Experimental/PCGInterops/PCGFastGeoInterop/Source/PCGFastGeoInterop/PCGFastGeoInterop.Build.cs` | `Core`, `CoreUObject`, `Engine` | `FastGeoStreaming`, `PCG` |
| **L2** | **`PhysicsCore`** | `Engine/Source/Runtime/PhysicsCore/PhysicsCore.Build.cs` | `DeveloperSettings` | `Core`, `CoreUObject` |
| **L2** | **`ChaosCore`** | `Engine/Source/Runtime/Experimental/ChaosCore/ChaosCore.Build.cs` | `Core`, `IntelISPC` | *（无）* |
| **L2** | **`Chaos`** | `Engine/Source/Runtime/Experimental/Chaos/Chaos.Build.cs` | `AutoRTFM`, `Core`, `CoreUObject`, `ChaosCore`, `IntelISPC`, `TraceLog`, `Voronoi`, `GeometryCore`, `ChaosVDRuntime`, `TraceBasedDebuggers`, `NNE` | `Eigen`, `MeshDescription` |
| **L2** | **`ChaosCloth`** | `Engine/Plugins/ChaosCloth/Source/ChaosCloth/ChaosCloth.Build.cs` | `Core`, `CoreUObject`, `ClothingSystemRuntimeCommon`, `ClothingSystemRuntimeInterface`, `Engine`, `Chaos`, `ChaosCaching`, `Buoyancy`, `Water` | *（无）* |
| **L2** | **`ChaosFlesh`** | `Engine/Plugins/Experimental/ChaosFlesh/Source/ChaosFlesh/ChaosFlesh.Build.cs` | `Core`, `CoreUObject`, `Chaos`, `InputCore` | *（无）* |
| **L2** | **`ChaosFleshEngine`** | `Engine/Plugins/Experimental/ChaosFlesh/Source/ChaosFleshEngine/ChaosFleshEngine.Build.cs` | `Core`, `ProceduralMeshComponent`, `DataflowCore`, `DataflowEngine`, `DataflowSimulation` | `ClothingSystemRuntimeCommon`, `ComputeFramework`, `CoreUObject`, `Chaos`, `ChaosCaching`, `ChaosFlesh`, `Engine`, `FieldSystemEngine`, `GeometryCollectionEngine`, `GeometryCore`, `MeshConversion`, `MeshDescription`, `NetCore`, `OptimusCore`, `Projects`, `RenderCore`, `RHI`, `Renderer` *(USD 插件)* |
| **L2** | **`Mover`** | `Engine/Plugins/Experimental/Mover/Source/Mover/Mover.Build.cs` | `Core`, `NetCore`, `InputCore`, `NetworkPrediction`, `AnimGraphRuntime`, `MotionWarping`, `Water`, `GameplayTags`, `NavigationSystem`, `MoverCVDData` | `Chaos`, `CoreUObject`, `Engine`, `PhysicsCore`, `DeveloperSettings`, `PoseSearch` |
| **L2** | **`ChaosMover`** | `Engine/Plugins/Experimental/ChaosMover/Source/ChaosMover/ChaosMover.Build.cs` | `Core`, `GameplayTags`, `InputCore`, `NetCore`, `Mover`, `Water` | `CoreUObject`, `DeveloperSettings`, `Engine`, `MotionWarping` |
| **L2** | **`MoverAnimNext`** | `Engine/Plugins/Experimental/MoverAnimNext/Source/MoverAnimNext/MoverAnimNext.Build.cs` | `Core`, `Mover`, `UAF`, `UAFAnimNode`, `PoseSearch` | `CoreUObject`, `RigVM`, `Engine`, `Chaos`, `PhysicsCore`, `DeveloperSettings`, `AnimationCore`, `ChaosMover`, `GameplayTags`, `UAFAnimGraph` *(Ed: `RigVMDeveloper`)* |
| **L2** | **`RigVM`** | `Engine/Plugins/Runtime/RigVM/Source/RigVM/RigVM.Build.cs` | `AnimGraphRuntime`, `AnimationCore`, `Core`, `CoreUObject`, `DeveloperSettings`, `Engine`, `Projects`, `TraceLog`, `RewindDebuggerRuntimeInterface` | *(Ed: `UnrealEd`, `BlueprintGraph`, `StructUtilsEditor`, `AssetTools`)* |
| **L2** | **`UAF`** | `Engine/Plugins/Experimental/UAF/UAF/Source/UAF/UAF.Build.cs` | `Core`, `CoreUObject`, `GameplayTags`, `RigVM`, `Engine`, `RenderCore`, `HierarchyTableRuntime`, `HierarchyTableAnimationRuntime`, `RewindDebuggerRuntimeInterface`, `PropertyBindingUtils` | `AssetRegistry`, `UniversalObjectLocator`, `TraceLog`, `LiveCoding` *(Ed: `RigVMDeveloper`, `Slate`, `UnrealEd`; 动态: `UAFUncookedOnly`)* |
| **L2** | **`UAFAnimGraph`** | `Engine/Plugins/Experimental/UAF/UAFAnimGraph/Source/UAFAnimGraph/UAFAnimGraph.Build.cs` | `Core`, `CoreUObject`, `RigVM`, `Engine`, `UAF`, `HierarchyTableRuntime`, `HierarchyTableAnimationRuntime`, `TraceLog` | `AssetRegistry` *(Ed: `UnrealEd`, `RigVMDeveloper`)* |
| **L2** | **`UAFPoseSearch`** | `Engine/Plugins/Experimental/UAF/UAFPoseSearch/Source/UAFPoseSearch/UAFPoseSearch.Build.cs` | `Chooser`, `Core`, `CoreUObject`, `Engine`, `EvaluationNotifiesRuntime`, `HierarchyTableAnimationRuntime`, `HierarchyTableRuntime`, `PoseSearch`, `RigVM`, `UAF`, `UAFAnimGraph`, `UAFAnimNode`, `UAFMirroring` | *（无）* |
| **L2** | **`UAFChooser`** | `Engine/Plugins/Experimental/UAF/UAFChooser/Source/UAFChooser/UAFChooser.Build.cs` | `UAF`, `Chooser` | `Core`, `CoreUObject`, `PropertyBindingUtils`, `RigVM`, `ControlRig`, `Engine`, `GameplayTags`, `ProxyTable`, `UAFAnimGraph`, `UAFAnimNode`, `UAFMirroring` *(Ed: `UAFEditor`, `WorkspaceEditor`)* |
| **L2** | **`UAFStateTree`** | `Engine/Plugins/Experimental/UAF/UAFStateTree/Source/UAFStateTree/UAFStateTree.Build.cs` | `Core`, `CoreUObject`, `StateTreeModule`, `Engine`, `GameplayTags`, `UAF`, `HierarchyTableRuntime`, `HierarchyTableAnimationRuntime` | `RigVM`, `UAFAnimGraph`, `UAFAnimNode`, `UAFDefaultNotifies` *(Ed: `StateTreeEditorModule`, `UAFEditor`, `UnrealEd`)* |
| **L2** | **`UAFWarping`** | `Engine/Plugins/Experimental/UAF/UAFWarping/Source/UAFWarping/UAFWarping.Build.cs` | *（无）* | `Core`, `CoreUObject`, `AnimationCore`, `RigVM`, `Engine`, `UAF`, `UAFAnimGraph`, `UAFAnimNode` |
| **L2** | **`UAFControlRig`** | `Engine/Plugins/Experimental/UAF/UAFControlRig/Source/UAFControlRig/UAFControlRig.Build.cs` | `CoreUObject`, `Engine`, `Core`, `ControlRig`, `RigVM`, `UAF`, `UAFAnimGraph`, `UAFAnimNode` *(Ed: `ControlRigDeveloper`)* | `AnimationCore` *(Ed: `WorkspaceEditor`, `Slate`, `RigVMDeveloper`)* |
| **L2** | **`UAFMass`** | `Engine/Plugins/Experimental/UAF/UAFMass/Source/UAFMass/UAFMass.Build.cs` | `Core`, `UAF`, `MassCommon` | `CoreUObject`, `RigVM`, `Engine`, `MassSpawner`, `MassSimulation`, `MassCore`, `MassEntity`, `MassCharacterTrajectory` |
| **L2** | **`PoseSearch`** | `Engine/Plugins/Animation/PoseSearch/Source/Runtime/PoseSearch.Build.cs` | `AnimationCore`, `AnimGraphRuntime`, `BlendStack`, `Chooser`, `Core`, `CoreUObject`, `Engine`, `TraceLog` | `AnimationWarpingRuntime`, `DeveloperSettings`, `GameplayTags`, `MotionWarping`, `RewindDebuggerRuntimeInterface` *(Ed: `DerivedDataCache`, `RigVM`, `UnrealEd`)* |
| **L2** | **`Chooser`** | `Engine/Plugins/Chooser/Source/Chooser/Chooser.Build.cs` | *（无）* | `Core`, `CoreUObject`, `Engine`, `GameplayTags`, `AnimationCore`, `AnimGraphRuntime`, `BlendStack`, `TraceLog`, `RewindDebuggerRuntimeInterface` |
| **L2** | **`StateTreeModule`** | `Engine/Plugins/Runtime/StateTree/Source/StateTreeModule/StateTreeModule.Build.cs` | `Core`, `CoreUObject`, `DeveloperSettings`, `Engine`, `AIModule`, `GameplayTags`, `PropertyBindingUtils` *(Ed: `UnrealEd`, `BlueprintGraph`)* | `PropertyPath` *(Ed: `StructUtilsEditor`)* |
| **L2** | **`MotionWarping`** | `Engine/Plugins/Animation/MotionWarping/Source/MotionWarping/MotionWarping.Build.cs` | `Core`, `CoreUObject`, `Engine`, `NetCore` | `Slate`, `SlateCore` |
| **L2** | **`ControlRig`** | `Engine/Plugins/Animation/ControlRig/Source/ControlRig/ControlRig.Build.cs` | `AnimationCore`, `LevelSequence`, `RigVM`, `RHI`, `Constraints` *(Ed: `Slate`, `RigVMDeveloper`, `AnimGraph`, `Json`)* | `Core`, `CoreUObject`, `Engine`, `AnimGraphRuntime`, `MovieScene`, `MovieSceneTracks`, `PropertyPath`, `TimeManagement`, `DeveloperSettings`, `SlateCore` *(Ed: `UnrealEd`, `BlueprintGraph`)* |
| **L2** | **`MLDeformerFramework`** | `Engine/Plugins/Animation/MLDeformer/MLDeformerFramework/Source/MLDeformerFramework/MLDeformerFramework.Build.cs` | `Core` | `CoreUObject`, `Engine`, `RenderCore`, `RHI`, `GeometryCache`, `OptimusCore`, `ComputeFramework`, `Projects`, `MeshDescription`, `SkeletalMeshDescription` |
| **L2** | **`PhysicsControl`** | `Engine/Plugins/Animation/PhysicsControl/Source/PhysicsControl/PhysicsControl.Build.cs` | `Core` | `AnimationCore`, `AnimGraphRuntime`, `Core`, `CoreUObject`, `Engine` |
| **L3** | **`RHICore`** | `Engine/Source/Runtime/RHICore/RHICore.Build.cs` | *（无）* | `Core` |
| **L3** | **`RHI`** | `Engine/Source/Runtime/RHI/RHI.Build.cs` | *（无）* | `Core`, `TraceLog`, `ApplicationCore`, `Cbor`, `WindowsD3D`（平台条件） |
| **L3** | **`RenderCore`** | `Engine/Source/Runtime/RenderCore/RenderCore.Build.cs` | `RHI`, `CoreUObject` | `Core`, `ShaderRuntime`, `Projects`, `ApplicationCore`, `TraceLog`, `StateStream`, `Json`, `BuildSettings`, `ImageWrapper`, `FileUtilities` *(Ed: `DerivedDataCache`)* |
| **L3** | **`VulkanRHI`** | `Engine/Source/Runtime/VulkanRHI/VulkanRHI.Build.cs` | *（无）* | `Core`, `CoreUObject`, `ApplicationCore`, `Engine`, `RHI`, `RHICore`, `RenderCore`, `HeadMountedDisplay`, `PreLoadScreen`, `BuildSettings`, `TraceLog`, `Launch` |
| **L3–5** | **`Renderer`** | `Engine/Source/Runtime/Renderer/Renderer.Build.cs` | `Core`, `Engine` | `CoreUObject`, `ApplicationCore`, `RenderCore`, `ImageWriteQueue`, `RHI`, `MaterialShaderQualitySettings`, `StateStream`, `TraceLog`, `TargetPlatform`, `GeometryCore`, `NaniteUtilities`（动态: `HeadMountedDisplay`, `EyeTracker`） |
| **L5** | **`HairStrandsCore`** | `Engine/Plugins/Runtime/HairStrands/Source/HairStrandsCore/HairStrandsCore.Build.cs` | `Niagara`, `ChaosCaching` | `Core`, `CoreUObject`, `Engine`, `GeometryCache`, `Projects`, `MeshDescription`, `MovieScene`, `NiagaraCore`, `NiagaraShader`, `DataflowCore`, `DataflowEngine`, `RenderCore`, `Renderer`, `VectorVM`, `RHI`, `TraceLog`, `StaticMeshDescription`, `Eigen`, `ChaosCore`, `Chaos`, `GeometryCore` *(Ed: `NaniteBuilder`, `MeshBuilder`)* |

---

## 4. 跨线程所有权与同步边界矩阵

下表总结 UE 5.10 / 6.0 在单帧重叠流水线中 6 类执行域之间的严格状态归属、合法跨线程通信通道与硬性禁止违规操作：

| 执行域 | 独占所有权状态 | 合法跨线程输入契约 | 合法跨线程输出契约 | 绝对禁止越界行为 |
| :--- | :--- | :--- | :--- | :--- |
| **Game Thread（GT）** | `UWorld`、`UObject` 创建/销毁、增量 GC 状态、WorldPartition 流送状态机、`UAF ExecuteBindings_GT` | 消费 `FChaosResultsManager`（2-Step 插值 PT 快照）、ZenLoader 完成回调、`Mass` 同步点结果 | `PushPhysicsState` 推 PT；`StateStream Game_EndTick` 发 CoW 快照；`ENQUEUE_RENDER_COMMAND` 推 RT；向 WT 派发任务 | 严禁直接读写 `FScene`/`FGPUScene` 渲染内部结构，或阻塞等待单帧 GPU 完成（除显式 `FlushRenderingCommands`） |
| **Async Physics Thread（PT）** | `FPBDRigidsEvolutionGBF`、`TAABBTree` 求解态、`ChaosCloth`/`ChaosFlesh` 粒子态、`ChaosMover` 内部状态与 PT 内联 UAF 宿主 | 消费 GT 锁步推入的 `FPhysicsCommand` 与 `FMoverInputCmdContext` | 向 `FChaosResultsManager` 双缓冲发布带时间戳的刚体变换与 `FMoverSyncState` | 严禁调用任意非线程安全 `UObject` API、触发 GC 或直接提交 RHI 命令 |
| **Worker Threads（WT · `LowLevelTasks`）** | 局部窃取队列、无冲突着色 Mass 128 KiB Chunk 切片、独立 `FRHICommandList` 录制缓冲 | 由 GT / RT 通过 `UE::Tasks::Launch`、`FPipe` 与 `FTaskEvent` 授予的只读/独占切片 | 写入分片动画姿态、Mass Fragment、FastGeo 构建结果或录制完成的 RHI 子命令表 | 严禁跨 `ContentionMask` 并发写同一 Mass Archetype 块，或在无同步点时操作 `UObject` 图 |
| **Render Thread（RT）** | `FScene`、`FGPUScene`、`FSceneCulling`、全部 `ISceneExtension` / `ISceneExtensionRenderer`、`FRDGBuilder` 图与视口渲染状态 | 消费 `StateStream Render_Update`、FastGeo 异步代理注册、GT 渲染命令队列与上帧异步回读（VT/HZB/Lumen 反馈） | 向 WT 派发并行 Pass 录制与 RHI 翻译任务；向 RHI Submission 线程入队 `FVulkanPayload` | 严禁解引用裸 `UObject*`（除非经 GC 保护代理），严禁直接调用底层 `vkQueueSubmit2` |
| **RHI Submission & Interrupt 线程** | Vulkan 逻辑队列句柄（Gfx/Async/Xfer）、Sync2 屏障折叠器、64-bit Timeline 推进计数、延迟销毁队列与交换链呈现 | 消费来自 RT/WT 的已翻译 `FVulkanCmdBuffer` 与 `FVulkanPayload` 链表 | 调用 `vkQueueSubmit2` / `vkQueuePresentKHR`；Interrupt 线程监听 Timeline 信号完成并释放帧资源与回调读回 | 严禁修改 RDG 高层拓扑或回访 `FScene` 业务状态 |
| **GPU 三硬件队列（Gfx / Async / Xfer）** | VRAM 物理堆、瞬态别名区间、Bindless 描述符堆、Nanite/VSM/VT/LumenWorldCache 持久化 GPU 缓冲 | 仅经显式 Sync2 `VkMemoryBarrier2` 与跨队列 Timeline Semaphore 获取数据可见性 | 写出 Swapchain 呈现图像与异步回读缓冲（VT 反馈哈希、HZB、Lumen 卡片反馈） | 严禁跨队列隐式竞争未同步的别名显存区间 |

### 跨线程所有权与无锁交接边界图

```mermaid
flowchart TB
    subgraph GT_BOX["Game Thread (GT) · 独占 UWorld / GC / 流送决策"]
        GT_U["UObject / WorldPartition / UAF GT Bindings"]
    end

    subgraph PT_BOX["Async Physics Thread (PT) · 独占 Chaos / ChaosMover"]
        PT_C["FPBDRigidsEvolutionGBF + PT 内联 UAF + Cloth/Flesh"]
    end

    subgraph WT_BOX["Worker Threads (LowLevelTasks FG/BG 窃取池)"]
        WT_M["Mass 冲突着色分块 / PCG / FastGeo 构建 / UAF WT 求值"]
        WT_R["RDG 并行 Pass 录制 / FRHICommandListExecutor 并行翻译"]
    end

    subgraph RT_BOX["Render Thread (RT) · 独占 FScene / GPUScene / RDG"]
        RT_S["StateStream Render_Update + ISceneExtension + FRDGBuilder"]
    end

    subgraph RHI_BOX["RHI Submission & Interrupt (VulkanRHI)"]
        RHI_S["Sync2 屏障折叠 + 三队列 Timeline 提交 + 异步回收"]
    end

    subgraph GPU_BOX["GPU 硬件三队列"]
        GPU_Q["Transfer (DMA) || Graphics (Nanite/VSM/Sub) || AsyncCompute (Lumen/MegaLights)"]
    end

    GT_U -->|"PushPhysicsState (锁步输入)"| PT_C
    PT_C -->|"FChaosResultsManager (2-Step 插值快照)"| GT_U
    GT_U -->|"UE::Tasks / FPipe 分片"| WT_M
    WT_M -->|"FastGeo 异步代理注册"| RT_S
    GT_U -->|"StateStream CoW FTick (零 UObject)"| RT_S
    RT_S -->|"并行录制与翻译任务"| WT_R
    WT_R -->|"FVulkanPayload 无锁队列"| RHI_S
    RHI_S -->|"vkQueueSubmit2 + 64-bit Timeline"| GPU_Q
    GPU_Q -->|"Timeline Interrupt + VT/HZB 读回"| RHI_S
    RHI_S -->|"异步完成通知"| RT_S
```

---

## 5. UE 5.10 / 6.0 模块边界与 `NewRustEngine` 六条 CI 红线对照

将 Unreal Engine 的 `.Build.cs` 治理体系与 `NewRustEngine` 的自动化静态 CI 边界守卫（详见 [docs/module-boundaries.md](../module-boundaries.md)）横向对照，可以清晰定位二者的架构共鸣与演进方向：

| 解耦维度 | UE 5.10 / 6.0 实现机制 | `NewRustEngine` 对应守卫（[`module_boundaries.rs`](../../crates/engine-runtime/tests/module_boundaries.rs)） | 工程启示与差距参考 |
| :--- | :--- | :--- | :--- |
| **底层无环基座** | `AutoRTFM` 通过头文件依赖 + 禁用 `new/delete` 打破与 `Core` 的环 | `engine-core` / `engine-rhi` / `engine-shader-build` 零 workspace 内部依赖 | NRE 底座极简度高；未来可借鉴 `AutoRTFM` 的可回滚作用域思路服务脚本/编辑器撤销 |
| **世界存储与执行器隔离** | `StateStream` 仅依 `Core`/`CoreUObject`；`FastGeoStreaming` 绕开组件直写 | **Rule 6**：`engine-world` 严禁依赖 `physics` / `mover` / `uaf` / `render-core` | NRE 已通过 Cargo 物理分包与 `FastGeoPage` / `StateStream` 实现等价强隔离 |
| **物理、移动与动画解耦** | `Chaos` 零 `Engine` 依赖；`Mover` 与 `UAF` 经 `MoverAnimNext`/`ChaosMover` 桥接 | **Rule 5**：`engine-uaf` 生产严禁依赖 `engine-mover` / `engine-physics` | 两者哲学高度一致；NRE 可进一步补齐 PT 内联确定性 UAF 子步闭环（见 [05 路线图](./05-engine-gap-analysis-and-roadmap.md)） |
| **RHI 与后端隔离** | `RHI`/`RHICore` 零 `VulkanRHI` 依赖；多态 `FDynamicRHI` 注入 | **Rule 3**：5 个纯特性渲染包（实际 6/8 包）禁 `engine-rhi-vulkan`/`ash` | NRE 的 `engine-rhi` 零 `ash`/WSI 约束比 UE 更加彻底 |
| **渲染内核与特性解耦** | `RenderCore` 零 `Renderer` 依赖；`[UE6]` `ISceneExtension` 拆解单体 `Renderer` | **Rule 2**：8 个 `render-*` 彼此零依赖，且 `engine-render-core` 零反向依赖 `render-*` | NRE 在 Crate 物理编译隔离上领先单体 `Renderer` 模块；同时 `[UE6]` 的 `ISceneExtensionUpdater` / `ModularShowFlags` 为 `RenderSystemGraph` 动态扩展提供了极佳范式 |
| **UI 与场景归属单向性** | Editor / Slate 模块单向消费 Runtime，且业务插件不反向污染引擎 | **Rule 1 & Rule 4**：全引擎禁 `scene-*`；`engine-ui` 唯一白名单为 `engine-telemetry` | NRE 通过 `cargo metadata` 在每次 CI 测试中零漂移硬拦截，防架构腐化能力极强 |
