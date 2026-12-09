# 代码与文档规范

## 模块边界与代码约定

- **单向依赖。** 保持 workspace crate 边界清晰：`engine-core` / `engine-jobs` / `engine-assets` → `engine-world` / `engine-mover` / `engine-uaf` / `engine-physics` → `engine-rhi-vulkan` / `engine-render-core` → `render-*` 独立渲染模块 → `engine-runtime` / `engine-ui` → `apps/citadel-studio`。
- **渲染解耦。** `render-geometry`、`render-shadow`、`render-material`、`render-lighting`、`render-denoise`、`render-effects`、`render-post` 仅通过 `RenderBlackboard` 与 `RdgBuilder` 通信，禁止跨渲染模块直接硬编码依赖。
- **CPU / GPU ABI 一致性。** Rust `#[repr(C)]` `Pod` 结构与 `shaders/common.slang`（`-fvk-use-scalar-layout`）及各 Pass Push Constants 必须逐字节对齐，无隐式填充。
- **空间流式与模拟。** 所有世界坐标与跨区迁移均以 `StreamingConfig` 为单一事实来源；实体仅持有强类型 `AssetId` 句柄，禁止直接持有重资产缓冲。
- **资产署名。** 复用或新增资产须同步核对 [资产目录](assets/README.md) 与随附许可文件；`captures/` 仅提交轻量化关键帧或测量结果，不提交 `.mp4` 视频或临时日志。

## 本地验证

从仓库根目录运行：

```powershell
cargo test --workspace
cargo build --release --locked -p citadel-studio
.\target\release\citadel-studio.exe --scene skybridge --width 1920 --height 1080 --benchmark 120
```
