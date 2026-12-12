# engine-core · 实体身份、坐标和块内存

[运行手册索引](../modules.md) · [包清单](../../crates/engine-core/Cargo.toml) · [场景验证](../highpass.md)

## 输入与输出

World 创建时按容量预留块。实体编号、资源编号和块编号分属不同空间，调用者要带着各自的类型传递。这个包的代码在使用者所在线程执行。

## 执行顺序

1. `EntityId` 把索引和 generation 合成一个可哈希的身份。`to_u64` 用于跨边界传输，例如碰撞体的 user_data。收到旧帧结果时，World 会对照当前代次决定能否写回。
2. `AssetId::from_path` 由资源键建立标识。`AssetHandle<T>` 在编译期约束资源类型，真正的加载状态由注册表维护。没有绑定资源时使用无效标识。
3. `WorldMemoryArena` 以 64 KiB 为分配单位。分配取得空闲块，World 的 SoA 代码按固定偏移访问列，回收后块号可能立即复用。`BlockHeader` 中的版本和槽位用于识别变化。
4. `Transform` 保存平移、四元数和缩放。构造变换时规范化旋转。跨大距离相减先使用双精度，再将局部或相机相对坐标转为单精度矩阵。

## 调用关系与源码

| 方向 | 工作区包 |
| --- | --- |
| 直接依赖 | 无工作区内直接依赖 |
| 上层使用者 | [engine-assets](engine-assets.md)、[engine-world](engine-world.md)、[engine-physics](engine-physics.md)、[engine-mover](engine-mover.md)、[engine-uaf](engine-uaf.md)、[engine-render-core](engine-render-core.md)、[engine-runtime](engine-runtime.md)、[scene-shared](scene-shared.md)、[scene-highpass](scene-highpass.md) |

[handles.rs](../../crates/engine-core/src/handles.rs) · [arena.rs](../../crates/engine-core/src/arena.rs) · [tags.rs](../../crates/engine-core/src/tags.rs)

## 排查和验证

块剩余数降到零时先检查未被释放的分区和常驻实体。空间耗尽时应把错误返回给调用方。裸块号和行号都不能跨迁移长期保存。

在 arena 测试后再运行 `cargo test --locked -p engine-world failed_deferred_spawn`。关注失败后能否利用空闲槽位继续生成实体。

```powershell
cargo test --locked -p engine-core
```
