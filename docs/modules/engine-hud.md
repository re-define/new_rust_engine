# `engine-hud` — 场景叠加图元与瓦片批次

- **所属层级**　Layer 0
- **Crate 路径**　[`crates/engine-hud`](../../crates/engine-hud/Cargo.toml)
- **实现入口**　[lib.rs](../../crates/engine-hud/src/lib.rs) · [batch.rs](../../crates/engine-hud/src/batch.rs) · [diagnostics.rs](../../crates/engine-hud/src/diagnostics.rs)

## 职责与边界

场景与内置仪表写入同一份 `HudFrame`。本包记录有序图元并建立覆盖索引，实际叠加由 `render-post` 执行，输入命中测试由宿主或场景处理。

## 数据流与生命周期

提取器按注册顺序追加图元，帧快照带走本帧列表。渲染端按输出尺寸分桶并在最终画面上合成，刷新时清空旧列表并复用容量。内部渲染分辨率改变时仍按输出像素定位。

### 绘制与复用

坐标原点在最终画面左上角，向右为正 X，向下为正 Y。宽高均为输出像素，矩形不包含右边和下边。分辨率重建开启时使用重建后的尺寸。颜色按 `[R, G, B, A]` 传入，通道范围为 0 到 255，使用非预乘透明度。后追加的图元覆盖先追加的图元。

```rust
use engine_hud::{HudBatch, HudFrame, HudReadout, HudSettings};

let extent = [1920, 1080];
let mut frame = HudFrame::default();
let mut batch = HudBatch::default();
let mint = [79, 231, 193, 255];
let graphite = [10, 19, 27, 212];

frame.rect([24, 992], [220, 56], graphite);
frame.text([36, 1004], "ENERGY", 2, mint);
frame.bar([36, 1030], [196, 6], 0.68, [80, 108, 120, 128], mint);
frame.crosshair([960, 540], 2, mint);

let settings = HudSettings {
    visible: true,
    crosshair: false, // 上面已经添加自定义准星
    ..HudSettings::default()
};
let readings = HudReadout {
    fps: 60.0,
    frame_ms: 16.67,
    ..HudReadout::default()
};
frame.draw_diagnostics(extent, settings, readings);
batch.prepare(&frame, extent)?;
assert!(!batch.tiles.is_empty());
# Ok::<(), engine_hud::HudBatchError>(())
```

渲染端一次读取 `frame.primitives()`、`batch.tiles`、`batch.indices`。三个切片应来自同一帧和同一输出尺寸。图元全部在画面外时，`frame.is_empty()` 仍可能为假，渲染端可以用 `batch.tiles.is_empty()` 判断是否有合成工作。在消费者使用结束后调用 `frame.clear()`，下一帧复用该列表。每次 `batch.prepare(&frame, extent)` 都会清空上帧索引并保留容量。

| API | 行为 |
| --- | --- |
| `rect(origin, size, rgba)` | 添加实心矩形，宽高为零或完全透明时不产生图元。 |
| `text(origin, text, scale, rgba)` | 5×7 点阵，每格步长为 6×8 乘整数倍率。支持可打印 ASCII、换行和 CRLF。空格只推进光标，其他字符用单个 `?` 表示。 |
| `bar(origin, size, fraction, track, fill)` | 先绘轨道，再按比例从左向右填充。比例限制在 0 到 1，填充宽度舍入到整数像素。 |
| `crosshair(center, scale, rgba)` | 绘制四个短刻度和一像素暗色轮廓，留空中心。文字和准星的倍率为零时跳过。 |
| `draw_diagnostics(extent, settings, data)` | 追加内置仪表和准星。关闭仪表不会清除已有的自定义图元。 |

### 内置仪表

`HudSettings::default()` 关闭总开关 `visible`。只打开总开关时显示左上角帧率、帧耗时和中央准星。`stats`、`ecs`、`streaming`、`crosshair` 四个开关可独立组合。仪表只格式化传入的 `HudReadout`，不自行计时、查询实体或触发流送。

| 分组 | 标签 | 数据含义 |
| --- | --- | --- |
| `stats` | FPS、ms | `fps` 的整数显示值与 `frame_ms` 的两位小数显示值。 |
| `ecs` | ENTITIES、AGENTS | `entities` 和 `active_agents / total_agents`。横条表示全速角色占名册的比例。 |
| `streaming` | A/L/U | 依次为 `activated`、`loaded`、`unloaded`，对应已激活区块、已加载区块与未加载蓝图的数量。 |
| `streaming` | READS、IN FLIGHT、READY | `pending_reads` 表示在途读取数，`pending_bytes` 与 `ready_bytes` 分别表示在途估计字节和已解码待提交字节。 |
| `streaming` | DEFERRED | `deferred` 表示本轮延后的状态转换数。 |

`AGENTS` 的分子来自 `AgentCounts.active`，仅包括至少一个仿真域开启且未进入降频姿态的角色。降频、后台及休眠角色仍计入名册总数。`ENTITIES` 统计已发布实体，FastGeo 静态实例不占 ECS 实体槽。`A/L/U` 的前两项统计空间区块，最后一项统计未加载蓝图。存在纯运行时区块时，三项之和会大于蓝图数。

成组计数最多显示五格，较大数值按十进制 K、M 截断。字节数使用二进制单位 KiB 至 EiB。画面宽高同时达到 960×540、2560×1440、3840×2160 时分别使用 2、3、4 倍整数缩放，更小的画面使用原始倍率。完整面板放不下或会遮挡准星时，按帧率、实体数、在途读取数的优先级选取已启用的一项。空间不足时隐藏读数，最短边不足 15 像素时也隐藏内置准星。

### 数据布局与分块契约

[`lib.rs`](../../crates/engine-hud/src/lib.rs) 对两个 `#[repr(C)]`、`Pod`、`Zeroable` 类型执行编译期尺寸和字段偏移检查。字段均为连续的 `u32`。

| 记录 | 字节偏移 | 字段 |
| --- | --- | --- |
| `GpuHudPrimitive`，32 B | 0、4、8、12 | `x, y, width, height`，已缩放像素包围盒。 |
| 同上 | 16、20、24、28 | `rgba, mask_lo, mask_hi, glyph_scale`。颜色最低字节为 R，最高字节为 A。 |
| `GpuHudTile`，16 B | 0、4、8、12 | `x, y` 为分块左上角像素坐标，`first, count` 为索引数组中的起点和元素数。 |

`glyph_scale = 0` 表示实心矩形。对于字形，先将像素相对左上角的坐标整除倍率得到字形坐标 `(u, v)`，再取位 `u + 5*v`。左上角为第 0 位，前 32 位在 `mask_lo`，末行右侧三个像素在 `mask_hi` 的低三位。`font.rs` 在编译期打包点阵。

[`batch.rs`](../../crates/engine-hud/src/batch.rs) 使用 `engine_gpu_abi::HUD_TILE_SIZE` 定义的 16×16 像素分块。构建顺序如下。

1. 先用饱和加法求出图元包围盒，裁剪到输出范围，按行列跨度计算交集总数。单批图元数和索引数必须分别能用 `u32` 表示。`HudBatch::prepare` 返回 `Result<(), HudBatchError>`。任一超限会在遍历或分配分块之前返回错误。申请空间失败也会终止本次构建，两段输出保持为空，下一帧可以复用。
2. 按绘制顺序登记相交分块。每块在首次命中时分配编号，每次命中查询一次稀疏表，将编号写入可复用的 CPU 临时数组。
3. 以前缀和求出每块的结束位置，逆序遍历图元，按各自覆盖数取回连续的一段编号，向前填入图元索引。每块中的索引保持原绘制顺序，分块间互不重叠。渲染端还须裁剪最后一行和最后一列中超出输出尺寸的像素。

共有 P 个图元、T 个命中分块和 I 对图元与分块交集时，构建的期望时间为 O(P + T + I)，空间为 O(T + I)。每次命中额外保留 4 字节 CPU 临时编号，省去回填时的哈希查询。输出尺寸再大也只索引命中的分块。[`render-post`](../../crates/render-post/src/hud.rs) 仍只上传图元、分块和索引三段数据。

## 修改与扩展

新增图元先定义坐标、裁剪、半透明叠放和瓦片覆盖，再迁移共享布局、生成头及 GPU 绘制分支。场景特有的血条等组合图形优先复用现有图元。

### 在场景中接入

运行 `citadel-studio --scene afterlight --hud` 即可在启动时显示帧统计和准星。交互窗口内输入 `hud ecs on`、`hud stream on` 开启其他读数，`hud off` 仅关闭内置诊断。无头抓帧和录屏也可显式开启 `--hud`。

场景包可使用 `engine_sim::HudFrame`，由 `SceneBuilder::add_extractor` 注册提取器，无需额外的工作区依赖。插件可使用 `engine_runtime::HudFrame` 与 `PluginApp::add_extractor`。两者指向同一帧类型。若有多个提取器写入，按注册顺序取出旧包、追加图元、再放回，保留前一个生产者的内容。

下面的场景提取器示例从世界资源读取体力比例。场景构建函数调用 `install_stamina_hud(builder)` 一次，之后由游戏逻辑更新 `Stamina`。示例只依赖场景包已有的 `engine-sim` 和 `anyhow`。

```rust
use engine_sim::{ExtractContext, HudFrame, SceneBuilder, WorldExtractor, authoring::World};
use std::sync::Arc;

struct Stamina(f32);
struct StaminaHud;

impl WorldExtractor for StaminaHud {
    fn name(&self) -> &'static str {
        "StaminaHud"
    }

    fn extract(&mut self, world: &mut World, ctx: &mut ExtractContext<'_>) -> anyhow::Result<()> {
        let stamina = world.resource::<Stamina>().expect("Stamina installed with HUD");
        let mut hud = ctx.extensions.remove::<HudFrame>().unwrap_or_default();
        Arc::make_mut(&mut hud).bar(
            [24, 248], [180, 8], stamina.0,
            [10, 19, 27, 212], [79, 231, 193, 255],
        );
        ctx.extensions.insert_arc(hud);
        Ok(())
    }
}

fn install_stamina_hud(builder: &mut SceneBuilder<'_>) {
    builder.world().insert_resource(Stamina(0.68));
    builder.add_extractor(StaminaHud);
}
```

开启内置诊断时，运行时按输出尺寸追加仪表。注意给左上角仪表预留空间。渲染器在调试视图之后合成 HUD，不将图元写入场景时域历史。像素格式、GPU 上传与调度见 [render-post](render-post.md)。

用 `cargo test --doc -p engine-sim` 编译本页的场景提取器并运行下方绘制示例。

## 验证与排障

在仓库根目录运行 `cargo test --locked -p engine-hud`。

用非整瓦片尺寸、贴近画面边缘的准星和重叠半透明图元检查裁剪。CPU 测试通过后执行 `cargo test --locked -p engine-hud -p engine-sim --doc`，再用真机验证最终合成顺序。

### 源码与验证

- [`diagnostics.rs`](../../crates/engine-hud/src/diagnostics.rs) 组织内置布局、输入快照与显示单位。
- [`font.rs`](../../crates/engine-hud/src/font.rs) 提供 94 个可见字符的字形和缺字处理。
- [`tests.rs`](../../crates/engine-hud/src/tests.rs) 核对首次命中的分块顺序、连续区间和完整索引，覆盖跨块半开边界、画面缩放后复用、极端坐标、字形高位、换行、缩略图与准星中心留空。溢出回归构造总计 2³² 次命中的两个矩形，检查拒绝时尚未分配分块和索引。
