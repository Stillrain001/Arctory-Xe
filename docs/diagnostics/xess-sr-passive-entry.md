# Arctory-Xe FFX 被动透传入口

2026-12-03（Asia/Shanghai） · `main` · 基线 HEAD `669ce6c6d8b12b89553e3ac62491f0521f998d35`。本文接续 [七槽观测方案](xess-sr-passive-observation.md) 和 [XeSS-SR 集成前审计](xess-sr-integration-readiness.md)。

## 1. 接入路径与门控

| 路径 | 原有门控 | 新增被动入口 |
| --- | --- | --- |
| 主 EXE 静态 import | `run` 将主 EXE 交给 `Interpose`。它先调用内层 resolver，仅在 `streamline::serving() \|\| pc::active()` 时改绑目标 DLL 的具名 Title 导出。预加载的其他 Title DLL 继续用原 resolver 绑定。 [绑定点](../../apps/victory/src/run.rs#L696) | 两条既有接管门都关闭时，目标 DLL 中有地址的 Title 具名 `ffxCreateContext`、`ffxDispatch`、`ffxDestroyContext` 可进入被动绑定。成功时 provenance 为 HLE。 [`Interpose::resolve_with_observation`](../../crates/victory-hle/src/modules/fidelityfx.rs#L170) |
| 动态具名导出 | HLE `GetProcAddress` 先取原符号，`title_export` 通过已注册 Title image path 识别 DLL，调用 `fidelityfx::wrap`。原动态 wrapper 的门只有 `streamline::serving()`。Ordinal 与空地址在上游直接返回。 [`GetProcAddress`](../../crates/victory-hle/src/modules/kernel.rs#L240) · [`title_export`](../../crates/victory-hle/src/modules/kernel.rs#L276) | Streamline 接管优先。PC FFX 活动时保留原有动态路径。两者均关闭时，同三个具名原导出可进入被动绑定。 [`wrap_with_observation`](../../crates/victory-hle/src/modules/fidelityfx.rs#L206) |
| Renderer 与 provider | `streamline::serving()` 查看已装入的 DLSS/FG plan 或 FSR noting。`pc::active()` 检查已安装 API，PC FFX 预检在实际执行、无 DLSS 且显式请求时才进行。`VICTORY_FSR_PATH` 进入 `upscaler_mode` 的 renderer 选择，原生 FFX 仍受 Series S 尺寸门控。 [Streamline](../../crates/victory-gpu/src/streamline.rs#L1185) · [PC FFX](../../crates/victory-hle/src/modules/fidelityfx/pc.rs#L74) · [`active`](../../crates/victory-hle/src/modules/fidelityfx/pc.rs#L132) · [renderer](../../apps/victory/src/run.rs#L314) · [选择点](../../apps/victory/src/run.rs#L391) | 被动选项只决定是否包装已有原导出。renderer、SDK 预检与现有接管分支沿用原路径。 |

## 2. 已实现的透传契约

`静态或动态解析 → 被动 thunk → 调用前 CPU 快照 → 原 FFX 一次 → 记录结果 → 返回原 u32`。每个 thunk 按操作和来源固定一个原地址。之后的查找无法重定向已经返回的 thunk。传入原函数的 context storage、descriptor head 和 allocator 指针直接使用调用者的值，描述链只读，无换头、改链或身份转换。原函数调用位于观察者的错误捕获之外，原返回位型直接返回。观察前后的 Win32 调用分别保存和恢复 LastError，原函数对 LastError 的设置可见于调用者。 [thunk 绑定](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L490) · [Create](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L296) · [Dispatch](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L317) · [Destroy](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L341)

`VICTORY_FFX_OBSERVE=1` 是默认关闭、首次匹配查找时读取的进程级选项。本轮未设置它。关闭时直接返回旧路径的解析结果，执行端没有 thunk、记录器或描述链扫描。开启时可见的入口地址是 thunk 地址，静态与动态查找可以得到不同的 thunk。每次原生调用的参数指针仍保持一致。覆盖限于经上述 resolver 经过的具名调用，Title DLL 内部直接调用、其他静态 resolver、ordinal 和手动导出解析不在证据范围。 [开关](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L485) · [路由](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L528)

每种操作、每种来源最多绑定四个不同原目标。地址映射不符合条件或绑定名额已满时直接返回该次原地址。已知有生命周期导出从被动入口漏过时，后续 context 归因降为未知，原始调用记录仍可继续。记录器预留最多 128 个 context、256 条调用记录，其中最多 64 条已解码 dispatch。记录为进程初段的有界窗口，满后丢新记录，累计丢失计数。观察使用 `try_lock`，原函数执行时不持观察锁。读取失败、记录器繁忙、已满或观察侧可展开的 panic 都不会改写原调用结果。descriptor 扫描最多 16 个头节点，遇循环、不可读、guard 页或跨映射边界时放弃该快照。启用后仍有 CPU 读内存和记录开销，达到上限后也可能执行观察步骤。CPU mock 覆盖了接口透明性，运行时调度开销需另外测量。 [容量与丢失](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L131) · [观察错误隔离](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L205) · [只读快照](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L401)

## 3. 已实现的数据出口

| 内容 | 证据和表示 |
| --- | --- |
| 调用与代次 | `session`、调用序号、来源、线程 ID、provider 映射基址、context slot/handle、原指针和结果。成功 Create 的序号提供 generation，按 provider + opaque handle 关联。Destroy 开始时标记关闭，结束时仅撤销匹配代次。错误返回也结束该观察代次，避免从错误码推断 context 仍可用。未观察到 Create、生命周期记录中断或归因含糊时，generation 保留未知。 [生命周期](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L215) |
| Dispatch 与七槽 | 保留原 guest list 地址、dispatch ID、descriptor head/有效节点/next、尺寸、flags，以及 jitter、motion scale、preExposure、sharpening、帧间隔和相机参数原位型，保留 reset 和 sharpening 开关原字节。七槽逐索引记录 presence、guest 地址、八个 `u32` 原描述词及原 FFX state，空槽同样保留。 [`dispatch_raw`](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L457) · [JSON 字段](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L50) |
| 仍需关联 | 稳定 guest 资源身份和代次、Host Resource serial、allocation epoch、subresource、producer、Queue/List/Fence、writer 与 first consumer 都保留空值。存在的槽标为 `pending`、空槽为 `absent`。dispatch 锚点标为 `executed:false`，避免把 CPU API 返回解释为 GPU 写入或采样证据。 [覆盖与锚点](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L9) · [槽位状态](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L99) |

`fidelityfx::write_passive_observations(&mut writer)` 供调用方在 FFX 回调外导出快照。返回 `Ok(false)` 表示记录器未建立，`WouldBlock` 表示快照暂不可用。输出沿用 schema v1，`calls` 补充 Create、Destroy 和未解码的 Dispatch。未知 context 在 `calls` 中保持 null，在 v1 的 dispatch 主记录中用独立占位 ID 和 `context_status:"unknown"`。导出固定标注覆盖不完整，`dropped` 统计失去的记录或绑定，无法解码但仍保存的调用则另标 `snapshot_status:"unknown"`。现有分析器需要至少一条解码成功的 dispatch。导出 API 已实现，运行时自动落盘和窗口控制仍待接入。 [公开 API](../../crates/victory-hle/src/modules/fidelityfx.rs#L152) · [快照](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L564) · [`calls`](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L122) · [现有分析器](../../scripts/ffx_passive_observation.py#L319)

## 4. 已通过 CPU-only 验证

```powershell
$env:CARGO_TARGET_DIR='D:\Temp\arctory-xe-ffx-passive-entry-target'
cargo test --offline --locked -p victory-hle --lib modules::fidelityfx::
py -B -m unittest discover -s scripts -p test_ffx_passive_observation.py -v
```

- Rust **14 项通过**，含新增的 **8 项** mock/记录器用例和 6 项既有 FFX 回归。生产中使用的静态和动态 helper 均进入 mock，覆盖原函数恰好一次、原指针和链身份、跨路径代次、相同 handle 重新创建、连续查找后的原地址稳定性和关闭时的原地址。导出检查覆盖 6 个 mock dispatch、42 个槽及浮点位型。测试通过注入选择值进入这两个 helper。8 项新增用例另外连续运行 20 轮，全部通过。 [双路径与导出测试](../../crates/victory-hle/src/modules/fidelityfx/passive/tests.rs#L356)
- 其它 mock 检查原始错误码含 `u32::MAX`、LastError、无法读取 descriptor、满缓冲、锁争用、丢失 Create、延迟 Destroy，以及多 provider 的同值 handle 和并发原调用重叠。 [参数与错误测试](../../crates/victory-hle/src/modules/fidelityfx/passive/tests.rs#L187) · [代次与并发测试](../../crates/victory-hle/src/modules/fidelityfx/passive/tests.rs#L465)
- 现有 schema v1 离线分析器 **13 项通过**。运行只使用 Windows CPU / mock 和 Python 标准库。构建输出位于仓库外，编译警告来自既有 `victory-shader`、`victory-gpu` 和 HLE `xmem`。 [分析器测试](../../scripts/test_ffx_passive_observation.py)

## 5. 待实现与真实运行验收

| 状态 | 所需证据或工作 |
| --- | --- |
| 仅设计，待接线 | 选择回调外的导出采样点与存储位置，令进程初段上限覆盖需要的 title 帧。在已有宿主解析、录制、提交和队列证据处附加标量关联，建立真实资源 key、内容版本、producer/writer 与 first consumer。此入口未调用宿主资源解析、额外 pass 或 GPU readback。 [后续挂载方案](xess-sr-passive-observation.md#2-源码挂载点及冲突) |
| 需要真实运行 | 确认实际 Title 通过受覆盖的静态或动态入口，七槽命中、采样窗口、drop 与 context 覆盖率足够。核对观察开关前后同设置下的 CPU 耗时、原生 FFX 调用数与输出路径。实际格式、状态、队列顺序、输出写者和 shader 采样需用宿主关联证据确认。 |
| 需要真实内容证据 | 绑定只建立候选，实际 shader 读取需结合执行证据。Alpha、reverse-Z、MV 与 jitter、曝光、色彩和 Present 内容血缘仍需对应真实样本。像素采样另行验证。 [像素与消费者方案](xess-sr-passive-observation.md#3-第-7-槽第一个消费者) |

本次改动范围为 `fidelityfx.rs`、新的 `fidelityfx/passive.rs`、`passive/export.rs`、`passive/tests.rs` 与本报告。按开工前基线复核，62 个既有修改或未跟踪文件的 SHA-256 全部吻合，暂存区为空。可进入后续观测采集接线，当前交付足以验证 CPU 入口及数据契约。真实游戏资源证据仍待采集，本轮未启用运行时开关、启动 GTA VI 或执行 GPU / XeSS 测试。
