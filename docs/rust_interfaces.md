# 核心模块 Rust 数据结构与 Trait 接口详细规格书

> [!NOTE]
> 本文档紧承 [architecture.md](architecture.md)，定义新引擎各核心 Crate 的 **Rust 结构体布局、内存对齐、Trait 契约与线程安全边界**。所有设计均以零数据竞争、零运行期 OS 堆抖动、高度模块化扩展为目标。

---

## 1. `engine-core`：基础句柄、标签与预分配 64 KiB 区块内存池

### 1.1 实体 ID、标签与强类型资产句柄
```rust
use std::marker::PhantomData;
use std::any::TypeId;

/// 64-bit 代际实体句柄：外部系统（Mover/UAF/Physics/UI/SceneGraph）只持有此 ID，
/// 永远不持有指向区块内存的裸指针，确保跨区块迁移 100% 安全。
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(C)]
pub struct EntityId {
    pub index: u32,
    pub generation: u32,
}

/// 128-bit 高频静态标签位掩码（单条位运算即可完成系统过滤与 Archetype 分桶）
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Hash)]
#[repr(transparent)]
pub struct EntityTags(pub u128);

impl EntityTags {
    // 空间与流式
    pub const MOVABLE: Self          = Self(1 << 0);
    pub const SPATIALLY_LOADED: Self = Self(1 << 1);
    pub const HLOD_PROXY: Self       = Self(1 << 2);
    pub const PERSISTENT: Self       = Self(1 << 3);
    // 物理
    pub const PHYSICS_CAPABLE: Self  = Self(1 << 8);
    pub const PHYSICS_ACTIVE: Self   = Self(1 << 9);
    pub const KINEMATIC: Self        = Self(1 << 10);
    pub const RAGDOLL: Self          = Self(1 << 11);
    // 动画与移动
    pub const HAS_SKELETON: Self     = Self(1 << 16);
    pub const UAF_ACTIVE: Self       = Self(1 << 17);
    pub const MOVER_ENABLED: Self    = Self(1 << 18);
    // 渲染与光照
    pub const VISIBLE: Self          = Self(1 << 24);
    pub const CAST_SHADOW: Self      = Self(1 << 25);
    pub const OUTLINE: Self          = Self(1 << 26);
    pub const CLUSTER_LOD: Self      = Self(1 << 27);
    pub const VOXEL_FOLIAGE: Self    = Self(1 << 28);
    pub const LIGHT: Self            = Self(1 << 29);
    pub const LIGHT_INFINITE: Self   = Self(1 << 30); // Directional / Hemisphere
}

/// 实体内部仅存放资产定位符（64-bit 内容哈希或注册表稳定 ID），不存放资产本体
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
#[repr(C)]
pub struct AssetId(pub u64);

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct AssetHandle<T: 'static> {
    pub id: AssetId,
    _marker: PhantomData<fn() -> T>,
}

/// 实体资产槽位：支持任意可扩展资产类型（网格、骨骼、物理代理、材质、贴图、IES、动作库等）
#[derive(Clone, Copy, Debug)]
pub struct UntypedAssetRef {
    pub type_id: TypeId,
    pub id: AssetId,
}
```

### 1.2 预分配大内存块池（`WorldMemoryArena` + 64 KiB `BlockPool`）
启动时一次性向 OS 申请大块对齐连续内存（如 512 MiB），切分为固定 64 KiB 页块，供所有 Spatial Chunk 的 Archetype SoA 数组按需借用与 O(1) 归还。

```rust
pub const CHUNK_BLOCK_BYTES: usize = 64 * 1024; // 64 KiB
pub const CHUNK_BLOCK_ALIGN: usize = 64;        // Cache-Line 对齐

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct BlockId(pub u32);

/// 单个 64 KiB 页块的头部元数据（位于块起始 64 字节）
#[repr(C, align(64))]
pub struct BlockHeader {
    pub block_id: BlockId,
    pub chunk_slot: u32,
    pub archetype_id: u32,
    pub count: u16,      // 当前存储的实体行数
    pub capacity: u16,   // 该 Archetype 在 64 KiB 内可容纳的最大行数
    pub next_block: u32, // 同 Archetype 链表的下一个 BlockId（u32::MAX 表示尾）
    pub version: u64,    // 变更检测版本号（用于增量 Extraction）
}

/// 引擎启动时一次性预分配的全局连续内存池
pub struct WorldMemoryArena {
    base_ptr: std::ptr::NonNull<u8>,
    total_blocks: u32,
    free_list: Vec<BlockId>, // O(1) 弹出与归还（也可升级为无锁 Treiber Stack）
}

impl WorldMemoryArena {
    /// 启动时分配 total_blocks * 64 KiB 连续 64B 对齐内存
    pub fn new(total_blocks: u32) -> anyhow::Result<Self>;

    /// O(1) 借出 64 KiB 页块（零 OS 堆分配）
    pub fn alloc_block(&mut self) -> Option<BlockId>;

    /// O(1) 批量归还（Chunk 卸载时整组回收，零碎片）
    pub fn free_blocks(&mut self, blocks: &[BlockId]);

    /// 获取只读/可写 64 KiB 原始切片（由 ArchetypeLayout 按偏移切分为各组件 SoA 数组）
    pub fn block_slice(&self, id: BlockId) -> &[u8; CHUNK_BLOCK_BYTES];
    pub fn block_slice_mut(&mut self, id: BlockId) -> &mut [u8; CHUNK_BLOCK_BYTES];
}
```

---

## 2. `engine-jobs`：Task Graph 与多核 Work-Stealing 调度器

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TaskPriority {
    FrameCritical, // GT / RT 关键路径（Mover、UAF、Culling、Secondary CmdBuf 录制）
    Background,    // 后台流式解压、PCA 烘焙、低优预加载
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub struct TaskHandle(pub u32);

/// 单帧 DAG 任务图（构建于 Frame Arena，帧末 O(1) 重置）
pub struct TaskGraph<'frame> {
    nodes: Vec<TaskNode<'frame>>,
}

impl<'frame> TaskGraph<'frame> {
    pub fn add_task<F>(&mut self, name: &'static str, prio: TaskPriority, f: F) -> TaskHandle
    where
        F: FnOnce(&TaskContext) + Send + 'frame;

    /// 声明依赖边：dependent 必须在 prerequisite 完成后才可调度
    pub fn add_dependency(&mut self, prerequisite: TaskHandle, dependent: TaskHandle);

    /// 提交至 Work-Stealing Worker Pool 并等待图执行完毕（调用线程自身也会参与 Steal）
    pub fn execute_and_wait(self, pool: &WorkerPool);
}

/// Worker 线程上下文：暴露当前 worker_index，供 RHI 直接索引 Thread-Local VkCommandPool
pub struct TaskContext {
    pub worker_index: usize,
    pub frame_index: u64,
}
```

---

## 3. `engine-assets`：可扩展资产注册表与 64 KiB 异步 IO 流送

```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AssetState {
    Unloaded,
    Loading,
    Resident,
    Failed,
}

/// 任何新资产类型只需实现此 Trait 即可接入引擎（网格、CLOD、骨骼、物理代理、材质、动作库、IES 等）
pub trait Asset: Send + Sync + 'static {
    const TYPE_NAME: &'static str;
}

/// 资产加载器接口（运行在 IO 线程，禁止阻塞 Game Thread）
pub trait AssetLoader<T: Asset>: Send + Sync + 'static {
    fn load_sync(&self, id: AssetId, bytes: &[u8]) -> anyhow::Result<T>;
}

/// 类型擦除的全局资产注册表（支持无限扩展新资产种类）
pub struct AssetRegistry {
    storages: std::collections::HashMap<TypeId, Box<dyn ErasedAssetStorage>>,
}

impl AssetRegistry {
    pub fn register_asset_type<T: Asset>(&mut self);
    pub fn get<T: Asset>(&self, handle: AssetHandle<T>) -> Option<&T>;
    pub fn state<T: Asset>(&self, handle: AssetHandle<T>) -> AssetState;
    pub fn request_load<T: Asset>(&self, handle: AssetHandle<T>, priority: u8);
}

/// 统一 64 KiB 页包异步读盘服务（同时服务 CPU Chunk 清单、CLOD 几何页、虚拟纹理页）
pub struct PageReadRequest {
    pub package_id: u32,
    pub page_index: u32,
    pub priority: u16,
    pub target: PageTarget,
}

pub enum PageTarget {
    CpuChunkStaging { chunk_coord: glam::IVec3 },
    GpuStagingSlot { ring_offset: u64, unit_id: u32, page_in_unit: u16 },
}
```

---

## 4. `engine-world`：分块 World、Scene Graph、光源实体与跨区块迁移

### 4.1 统一光源组件（光源即实体）
```rust
/// 对齐现有引擎的 7 类物理光源，挂载于带 EntityTags::LIGHT 的实体上
#[derive(Clone, Copy, Debug)]
pub enum LightKind {
    Directional { angular_radius_deg: f32, sky_fraction: f32 },
    Point { range: f32, radius: f32 }, // radius > 0 即球形光源
    Spot { range: f32, inner_cone_deg: f32, outer_cone_deg: f32, radius: f32 },
    RectArea { width: f32, height: f32, range: f32, two_sided: bool },
    DiskArea { radius: f32, range: f32, two_sided: bool },
    TubeArea { length: f32, radius: f32, range: f32 },
    Hemisphere { ground_color: [f32; 3] },
}

#[derive(Clone, Copy, Debug)]
pub struct LightComponent {
    pub kind: LightKind,
    pub color: [f32; 3],
    pub intensity: f32,
    pub ies_profile: Option<AssetHandle<IesProfileAsset>>,
    pub cookie_tex: Option<AssetHandle<TextureAsset>>,
}
```

### 4.2 区块管理、全局定位表与跨区块迁移协议
```rust
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ChunkResidency {
    Unloaded,
    ProxyOnly,     // 仅远景 HLOD / CLOD 根簇
    LoadedDormant, // 已读入 64 KiB 块，休眠态
    ActiveSim,     // 近景全激活（物理 + UAF + Mover）
}

/// 全局实体定位表项：按 EntityId.index O(1) 查找实体当前落在哪个 Chunk 的哪块 64 KiB 内存的哪一行
#[derive(Clone, Copy, Debug)]
pub struct EntityLocation {
    pub generation: u32,
    pub chunk_slot: u32,   // u32::MAX 表示 Persistent Layer
    pub archetype_id: u32,
    pub block_id: BlockId,
    pub row_index: u16,
}

/// 逻辑空间区块（不直接持有大数组，仅管理指向 WorldMemoryArena 的 64 KiB BlockId 链表）
pub struct SpatialChunk {
    pub coord: glam::IVec3,
    pub residency: ChunkResidency,
    pub archetype_heads: Vec<(u32, BlockId)>, // (archetype_id, head_block_id)
}

/// 跨区块迁移请求（由并行 Mover/Physics Worker 写入线程局部队列）
#[derive(Clone, Copy, Debug)]
pub struct MigrationRequest {
    pub entity: EntityId,
    pub from_chunk: glam::IVec3,
    pub to_chunk: glam::IVec3,
    pub new_local_pos: glam::Vec3, // 换算到目标 Chunk 坐标系下的局部坐标
}

/// UE6 风格 Scene Graph：维护父子变换层级与 Prefab 关系（全部基于 EntityId）
pub struct SceneGraph {
    pub parents: Vec<Option<EntityId>>,
    pub first_child: Vec<Option<EntityId>>,
    pub next_sibling: Vec<Option<EntityId>>,
}

pub struct World {
    pub arena: WorldMemoryArena,
    pub locations: Vec<EntityLocation>,
    pub chunks: std::collections::HashMap<glam::IVec3, SpatialChunk>,
    pub persistent: SpatialChunk, // 平行光、天光、全局 IBL 等
    pub scene_graph: SceneGraph,
    pub migration_hysteresis_m: f32, // 默认 0.5m 防边界抖动
}

impl World {
    /// 安全同步点执行批量跨区块迁移：
    /// 1) 目标 Chunk 末尾分配 Row -> 2) 按 SoA 列 memcpy -> 3) 更新 EntityLocation -> 4) 源块 Swap-Remove 压缩
    pub fn flush_migrations(&mut self, requests: &[MigrationRequest]);

    /// O(1) 卸载区块：归还所有关联 64 KiB BlockId 至 arena.free_list
    pub fn unload_chunk(&mut self, coord: glam::IVec3);
}
```

---

## 5. `engine-mover`、`engine-uaf` 与 `engine-motion-gen`

### 5.1 Mover 2.0 裁决接口
```rust
/// 权威运动状态（纯数据、可快照、天然支持回滚）
#[derive(Clone, Debug)]
pub struct MoverSyncState {
    pub position: glam::DVec3,
    pub orientation: glam::Quat,
    pub velocity: glam::Vec3,
    pub active_mode: ModeId,
    pub grounded: bool,
    pub ground_normal: glam::Vec3,
}

#[derive(Clone, Debug, Default)]
pub struct MoverInputCmd {
    pub move_intent: glam::Vec3,
    pub look_dir: glam::Vec3,
    pub jump_pressed: bool,
    pub vault_pressed: bool,
    pub sprint_down: bool,
    pub warped_root_motion: Option<RootMotionDelta>, // 来自 UAF MotionWarpingTrait
}

#[derive(Clone, Copy, Debug)]
pub struct ProposedMove {
    pub delta_pos: glam::Vec3,
    pub delta_rot: glam::Quat,
    pub ignore_obstacles: bool, // 翻越/攀爬窗口期内由 Motion Warping 激活
}

/// 互斥基础移动模式（Walking / Falling / Climbing / Vaulting）
pub trait MovementMode: Send + Sync + 'static {
    fn id(&self) -> ModeId;
    fn generate_move(
        &self,
        input: &MoverInputCmd,
        state: &MoverSyncState,
        dt: f32,
    ) -> ProposedMove;
    fn evaluate_transition(&self, state: &MoverSyncState, query: &dyn PhysicsSceneQuery) -> Option<ModeId>;
}

/// 可叠加分层移动（Dash / Knockback / RootMotionWarpMove），支持多条同时混合与自动过期
pub trait LayeredMove: Send + Sync + 'static {
    fn mix_mode(&self) -> MixMode; // Additive / Override / Blend(weight)
    fn generate_move(&mut self, state: &MoverSyncState, dt: f32) -> (ProposedMove, bool /* finished */);
}
```

### 5.2 UAF（含 Motion Matching & Motion Warping）与专用生成模型接口
```rust
/// 严格只读数据契约：彻底隔离动画图与实体逻辑
pub struct UafEvalContext<'a> {
    pub dt: f32,
    pub trajectory: &'a TrajectoryPrediction,     // 来自 Mover（未来 0.2/0.4/0.6s 预测点）
    pub warp_targets: &'a [WarpTarget],           // 墙沿/抓握/锁定目标点
    pub physics_feedback: &'a PhysicsAnimFeedback,// 接触窗口/着地速度/冲量/Ragdoll 骨骼
    pub assets: &'a AssetRegistry,
}

#[derive(Clone, Copy, Debug)]
pub struct WarpTarget {
    pub name_hash: u64,
    pub world_pos: glam::DVec3,
    pub world_rot: glam::Quat,
}

/// UAF Trait 统一接口：可自由堆叠组合（MotionMatching -> MotionWarping -> Inertialization -> FootIK -> RagdollBlend）
pub trait AnimTrait: Send + Sync + 'static {
    fn evaluate(
        &self,
        ctx: &UafEvalContext,
        instance_mem: &mut [u8], // 该实体的私有持久状态槽
        pose: &mut CompactPose,
        out_root_motion: &mut RootMotionDelta,
    );
}

/// 离线动作生成模型烘焙管线输入（Canonical Motion IR -> Motion Bank）
pub struct OfflineMotionBakeSpec {
    pub source_ir_path: std::path::PathBuf,
    pub character_profile_path: std::path::PathBuf,
    pub output_bank_dir: std::path::PathBuf,
    pub target_fps: u32,
}
```

---

## 6. `engine-physics`：`Rapier3D` 异步双缓冲与空间查询

```rust
/// 物理后端抽象（默认实现为 RapierBackend，隔离底层以便未来扩展）
pub trait PhysicsBackend: Send + Sync + 'static {
    fn sync_inputs(&mut self, inputs: &PhysicsInputBuffer);
    fn step(&mut self, fixed_dt: f32);
    fn write_outputs(&self, outputs: &mut PhysicsOutputBuffer);
    fn scene_query(&self) -> &dyn PhysicsSceneQuery; // 供 Mover 并发只读 Sweep & Slide
}

pub struct PhysicsInputBuffer {
    pub register_bodies: Vec<PhysicsBodySpawn>,    // 近景 Chunk 激活的实体
    pub unregister_bodies: Vec<EntityId>,          // 离开近景 Chunk 休眠的实体
    pub kinematic_targets: Vec<(EntityId, glam::DVec3, glam::Quat)>,
    pub impulses: Vec<(EntityId, glam::Vec3)>,
}

pub struct PhysicsOutputBuffer {
    pub dynamic_transforms: Vec<(EntityId, glam::DVec3, glam::Quat, glam::Vec3 /* linvel */)>,
    pub contacts: Vec<ContactEvent>,               // 回传给 Mover、UAF(FootIK) 与 Audio(impact.wav)
    pub ragdoll_poses: Vec<(EntityId, Vec<glam::Mat4>)>,
}
```

---

## 7. `engine-render` 与 `engine-rhi-vulkan`：Snapshot、RDG、多线程 Secondary CmdBuf 与 GPU 流送

### 7.1 不可变渲染快照与 64B `GpuLight`
```rust
/// 单缓存行对齐 64B GPU 光源结构（直接对接 ReSTIR DI / 3D Local Light Grid）
#[repr(C, align(64))]
#[derive(Clone, Copy, bytemuck::Pod, bytemuck::Zeroable)]
pub struct GpuLight {
    pub pos_and_range: [f32; 4],    // xyz: camera-relative pos, w: range
    pub dir_and_type: [f32; 4],     // xyz: normalized dir, w: encoded LightKind
    pub color_and_power: [f32; 4],  // rgb: linear color, w: intensity
    pub shape_params: [f32; 4],     // radius / width / height / cone / two_sided
}

/// GT 帧末并行抽取出的完全不可变快照（分配在 Frame Arena 上，零实体指针）
pub struct RenderSnapshot {
    pub frame_index: u64,
    pub camera: CameraSnapshot,
    pub render_items: Vec<ExtractedRenderItem>, // 含 RenderFeatureFlags(OUTLINE/SKINNED/CLOD/VOXEL) 与 MaterialHandle
    pub lights: Vec<GpuLight>,
    pub skin_matrices: Vec<glam::Mat4>,         // UAF 并行求值产出
    pub selected_entity: Option<EntityId>,
}
```

### 7.2 模块化渲染框架（Blackboard + 可插拔阴影 / 光照 / 降噪 / 后处理 Trait）

渲染层拆分为极简的 **`engine-render-core`（RDG + 黑板 + 管线编排）** 与相互独立的领域模块（`render-geometry`、`render-material`、`render-shadow`、`render-lighting`、`render-denoise`、`render-effects`、`render-post`）。模块间**严禁互相直接调用**，仅通过 `RenderBlackboard` 交换强类型具名 RDG 资源句柄，关闭任一模块时 RDG 死 Pass 剔除自动实现零开销。

```rust
/// 渲染阶段槽位：决定模块注册的 Pass 在整帧管线中的拓扑挂载点
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord)]
pub enum RenderStage {
    TransferAndSkinning,
    CullingAndHzb,
    VisibilityGeometry,
    Shadow,
    MaterialShading,
    Lighting,
    Denoise,
    EffectsAndTransparency,
    PostProcess,
    OverlayAndDebug,
}

/// 强类型具名资源黑板：模块间通过标准槽位解耦通信
pub struct RenderBlackboard {
    pub visibility_buffer: Option<RdgTextureHandle>,    // RG32UI
    pub depth_reverse_z: Option<RdgTextureHandle>,      // D32_SFLOAT
    pub motion_vectors: Option<RdgTextureHandle>,       // RG16F
    pub shadow_mask: Option<RdgTextureHandle>,          // R8/R16F (多阴影 min 合成输出)
    pub raw_direct: Option<RdgTextureHandle>,           // 局域直接光未降噪信号
    pub raw_indirect_diffuse: Option<RdgTextureHandle>, // GI-1.2 未降噪信号
    pub resolved_lighting: Option<RdgTextureHandle>,    // 降噪与合成后的 HDR 光照
    pub hdr_color: Option<RdgTextureHandle>,            // 含光照突变响应掩码(alpha)
    pub ldr_output: Option<RdgTextureHandle>,           // 最终输出至 Swapchain
    custom_slots: std::collections::HashMap<std::any::TypeId, Box<dyn std::any::Any>>,
}

/// 通用可插拔渲染模块 Trait（几何 / 材质 / 特效等均实现此接口）
pub trait RenderModule: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn stage(&self) -> RenderStage;
    fn is_enabled(&self, snapshot: &RenderSnapshot, config: &RenderConfig) -> bool;
    fn build_passes(
        &self,
        snapshot: &RenderSnapshot,
        rdg: &mut RdgBuilder,
        blackboard: &mut RenderBlackboard,
    );
}

/// 独立阴影算法 Trait（SkinnedVsm / RegionalVsm / CSM / RayTracedShadow 可并存，结果经 ShadowMask 合并）
pub trait ShadowAlgorithm: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn build_shadow_mask(
        &self,
        snapshot: &RenderSnapshot,
        rdg: &mut RdgBuilder,
        blackboard: &RenderBlackboard,
    ) -> Option<RdgTextureHandle>;
}

/// 独立光照算法 Trait（AnalyticDirect / RestirDi / GiProbes / CubemapIbl 自由组合）
pub trait LightingAlgorithm: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn requires_ray_scene(&self) -> bool { false }
    fn evaluate_lighting(
        &self,
        snapshot: &RenderSnapshot,
        rdg: &mut RdgBuilder,
        blackboard: &mut RenderBlackboard,
    );
}

/// 独立降噪后端 Trait（支持控制台/UI 运行期热切 NRD SIGMA+ReLAX / SVGF 2.0 / Spatial / Off）
pub trait DenoiserBackend: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn denoise(
        &self,
        snapshot: &RenderSnapshot,
        rdg: &mut RdgBuilder,
        blackboard: &mut RenderBlackboard,
    );
}

/// 独立后处理与上采样阶段 Trait（TAA / DLSS·FSR / Bloom / ToneMapping / OutlineImage）
pub trait PostProcessStage: Send + Sync + 'static {
    fn name(&self) -> &'static str;
    fn order(&self) -> u32;
    fn apply(
        &self,
        snapshot: &RenderSnapshot,
        rdg: &mut RdgBuilder,
        input_hdr: RdgTextureHandle,
        blackboard: &RenderBlackboard,
    ) -> RdgTextureHandle;
}

/// 顶层可编排渲染管线：按配置动态组装各模块，零硬编码耦合
pub struct ModularRenderPipeline {
    pub geometry_modules: Vec<Box<dyn RenderModule>>,
    pub shadow_algorithms: Vec<Box<dyn ShadowAlgorithm>>,
    pub material_module: Box<dyn RenderModule>,
    pub lighting_algorithms: Vec<Box<dyn LightingAlgorithm>>,
    pub denoiser: Box<dyn DenoiserBackend>,
    pub effect_modules: Vec<Box<dyn RenderModule>>,
    pub post_stages: Vec<Box<dyn PostProcessStage>>,
}
```

### 7.3 RDG 编译器与 Worker 直录 Vulkan Secondary Command Buffer（`ash` + `gpu-allocator`）
```rust
/// 每个 Worker 线程 × Frames-in-Flight 独占的 CommandPool（零互斥锁）
pub struct WorkerCommandPools {
    pub pools: Vec<[ash::vk::CommandPool; 3]>, // [worker_idx][frame_slot]
}

/// RHI 暴露给 Worker 线程的直录上下文（Vulkan 1.3 Dynamic Rendering Inheritance）
pub struct SecondaryRecorder<'a> {
    pub device: &'a ash::Device,
    pub cmd: ash::vk::CommandBuffer,
    pub bindless_set: ash::vk::DescriptorSet,
}

/// RDG 声明式 Pass：明确读写资源，由 RDG 自动推导 vkCmdPipelineBarrier2 与资源别名
pub struct RdgPassDesc {
    pub name: &'static str,
    pub queue: QueueKind, // Graphics / AsyncCompute / Transfer
    pub reads: Vec<RdgResourceUsage>,
    pub writes: Vec<RdgResourceUsage>,
    pub parallel_record: bool, // 为 true 时由 Task Worker 并行直录 Secondary CmdBuf
}

/// Render Thread 编译完成后提交给 RHI Thread 的整帧执行包
pub struct RhiFramePacket {
    pub frame_index: u64,
    pub transfer_copies: Vec<StagingCopyCmd>,      // 提交至 Dedicated Transfer Queue
    pub compiled_passes: Vec<CompiledPassSubmit>,  // 包含 Barriers + Worker 录制的 Secondary CmdBuf 切片
}
```

### 7.4 GPU 64 KiB 虚拟页流送与页租约
```rust
/// 持久化映射的 Staging Ring Buffer（gpu-allocator 分配 Host-Visible | Host-Coherent）
pub struct StagingRingBuffer {
    pub buffer: ash::vk::Buffer,
    pub allocation: gpu_allocator::vulkan::Allocation,
    pub mapped_ptr: *mut u8,
    pub capacity_bytes: u64,
    pub head: u64,
    pub tail: u64,
}

/// GPU 物理页租约：仅当 timeline_value 对应的 GPU 帧退役后，该物理页才允许被 LRU 驱逐
#[derive(Clone, Copy, Debug)]
pub struct PageLease {
    pub physical_page: u32,
    pub unit_id: u32,
    pub last_used_timeline: u64,
}
```

---

## 8. `engine-ui`：基于 `gpui` 的非阻塞 UI 与 Viewport 集成架构

采用 `Studio` + `ViewportSurface` + `SceneInspector` + `Console` + `Hud` 组合式编辑器架构，针对新引擎的三线程流水线做**彻底的读写解耦**：

```mermaid
flowchart LR
    subgraph MainUI["OS / UI 主线程 (gpui)"]
        STUDIO["Studio Root View\n(Theme / Inspector / Console / Tour)"]
        VP["ViewportSurface\n(Win32 子 HWND, HTTRANSPARENT\n承接独立 Vulkan Swapchain)"]
        HUD["Native Overlay HUD\n(Telemetry / 帧耗时 / 虚拟页驻留)"]
    end

    subgraph Bridge["无锁 UiBridge 通信层"]
        IN_Q["SPSC InputRingBuffer\n(键鼠/手柄时间戳采样)"]
        CMD_Q["MPSC UiCommandQueue\n(Console 命令 / 实体选中 / 昼夜与光照调节)"]
        TEL["Triple-Buffered TelemetrySnapshot\n(GT/RT/RHI 只读遥测 + 选中实体详情)"]
    end

    GT["Game Thread"]
    RHI["RHI Thread (Vulkan Swapchain)"]

    STUDIO --> VP
    STUDIO --> HUD
    VP -.->|"RawWindowHandle & Resize"| RHI
    STUDIO -->|"高频输入事件"| IN_Q --> GT
    STUDIO -->|"控制台/面板操作"| CMD_Q --> GT
    GT -->|"定期写入最新快照"| TEL -->|"零锁读取刷新 UI"| HUD
    TEL --> STUDIO
```

### 8.1 `gpui` 桥接核心 Trait 与数据结构
```rust
/// 平台无关的 Vulkan 视口宿主接口（沿用现有设计：Windows 下为 HTTRANSPARENT 子 HWND）
pub trait ViewportSurface: Send + Sync {
    fn raw_window_handle(&self) -> raw_window_handle::RawWindowHandle;
    fn raw_display_handle(&self) -> raw_window_handle::RawDisplayHandle;
    fn extent(&self) -> Option<[u32; 2]>;
    fn attach_overlay(&self, window: &gpui::Window) -> anyhow::Result<()>;
    fn detach_overlay(&self);
}

/// UI 线程发往 Game Thread 的异步指令（绝不跨线程直接锁 World）
pub enum UiCommand {
    ExecuteConsole(String),
    SelectEntity(Option<EntityId>),
    SetViewportExtent([u32; 2]),
    SetStreamingBudget { cluster_pool_pages: u32, texture_pool_pages: u32 },
    ToggleRenderFeature { tag: EntityTags, enabled: bool },
}

/// 三缓冲只读遥测快照：供 gpui HUD & Inspector 零阻塞渲染
#[derive(Clone, Default)]
pub struct TelemetrySnapshot {
    pub fps: f32,
    pub gt_ms: f32,
    pub rt_ms: f32,
    pub rhi_ms: f32,
    pub cpu_blocks_used: u32,
    pub cpu_blocks_total: u32,
    pub active_chunks: u32,
    pub proxy_chunks: u32,
    pub gpu_cluster_pages_resident: u32,
    pub gpu_texture_pages_resident: u32,
    pub gpu_page_uploads_this_frame: u32,
    pub active_lights: u32,
    pub selected_details: Vec<String>, // 选中实体的属性、标签、Chunk 坐标与资产句柄列表
}
```
