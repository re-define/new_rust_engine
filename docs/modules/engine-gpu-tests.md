# `engine-gpu-tests` — 独立真机 GPU 集成与物理光学契约测试包

- **所属层级**：Layer 4 — 纯 CPU 仿真、运行时组装与工具链层（Standalone GPU Integration & Optical Contract Test Suite）
- **Crate 路径**：`crates/engine-gpu-tests`
- **编译特性**：`dlss = ["render-ngx/sdk"]`
- **工作区依赖**：**生产 `[dependencies]` 为空**（由 CI `module_boundaries.rs` 强制守护，且任何其他 Crate 严禁反向依赖 `engine-gpu-tests`）；所有真机端到端测试依赖集中于 `[dev-dependencies]`（`engine-core`、`engine-assets`、`engine-world`、`engine-physics`、`engine-mover`、`engine-uaf`、`engine-render-api`、`engine-render-core`、`engine-rhi-vulkan`、`engine-sim`、`engine-runtime`、`engine-harness`、`render-ngx`、`scene-afterlight`、`scene-meadow`）。

---

## 1. 模块职责与架构价值

`engine-gpu-tests` 承接原寄生在顶层可执行宿主 `apps/citadel-studio/src/capture/tests/` 下的全部真机 Vulkan 集成与渲染契约测试：

1. **彻底解放 `citadel-studio` 的增量编译与测试隔离**：顶层宿主 `citadel-studio` 保持零 `[dev-dependencies]`，`cargo test -p citadel-studio` 仅毫秒级验证纯 CLI 与场景清单单元测试，修改底层 `engine-render-core` 或着色器不再触发宿主集成测试重链接。
2. **真机端到端物理与几何不变量守护**：通过共享离线运行器 `tests/gpu_suite/packages.rs`（`StudioRun` / `StudioPackages`）统一引导离屏 `EngineRuntime`，覆盖显存压测、阴影一致性、MegaGeometry 光追/PTLAS、`.ndag` 流式连续性、SVT 像素采样、物理光学能量守恒、深度精度与 `Afterlight` 大世界模拟契约。

---

## 2. 真实源码目录结构

```text
crates/engine-gpu-tests/
├── Cargo.toml                         # 空 [dependencies]，全量端到端测试依赖归入 [dev-dependencies]
├── src/
│   └── lib.rs                         # 空库锚点，声明独立集成测试包身份
└── tests/
    ├── gpu_suite.rs                   # 顶层集成测试入口
    └── gpu_suite/
        ├── packages.rs                # 离屏 StudioRun / StudioPackages 测试引导器与场景时钟控制
        ├── memory_and_shadows.rs      # 显存预算压测、资源验证零故障与双后端阴影一致性契约
        ├── afterlight_world.rs        # Afterlight 都市流式、车流/行人模拟与大世界回读契约
        ├── blocks.rs                  # 静态块切分、HLOD 交叉淡入与可见性打包契约
        ├── continuity.rs              # 视角旋转/推进、流式切页与画面连续性测试
        ├── dispatch.rs                # 间接调度、渲染图批次提交与并行录制契约
        ├── ndag.rs                    # .ndag v13 按需页流式、FixupChunk 水密割集与像素误差审计测试
        └── optics.rs & optics/        # 物理光学、BRDF、多光源能量守恒、滤波与重建契约 (filtering.rs, lights.rs, lights/{indirect,visibility}.rs, market.rs, reconstruction.rs, reconstruction/present.rs)
```

---

## 3. 常用验证命令

```powershell
# 仅编译校验全部 GPU 集成测试目标（无 GPU CI 门禁）
cargo test -p engine-gpu-tests --no-run

# 在真机 Vulkan 1.3 GPU 上运行指定集成测试子模块
cargo test -p engine-gpu-tests --test gpu_suite -- --ignored --nocapture
```

---

## 4. 相关文档

- 瘦身后的顶层宿主与纯 CLI 单测：[citadel-studio.md](citadel-studio.md)
- 无头基准与录屏框架：[engine-harness.md](engine-harness.md)
- CI 14 条模块边界规则：[../contracts-and-interfaces.md](../contracts-and-interfaces.md)
