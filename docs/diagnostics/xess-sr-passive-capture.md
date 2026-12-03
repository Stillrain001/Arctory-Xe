# Arctory-Xe FFX 被动观测自动采集接线

2026-12-03（Asia/Shanghai） · main · HEAD 669ce6c6d8b12b89553e3ac62491f0521f998d35。接续 [被动透传入口](xess-sr-passive-entry.md)、[七槽观测](xess-sr-passive-observation.md) 和 [XeSS-SR 集成前审计](xess-sr-integration-readiness.md)。

## 1. 自动导出和窗口

- 宿主 run --execute 在主 EXE 绑定 import 前启动可选工作线程，要求原观测开关和绝对输出目录均已配置，并按现有资产策略检查输出位置。宿主 run 持有采集句柄，静态/动态透传门沿用原逻辑。 [启动](../../apps/victory/src/run.rs#L699) · [公开入口](../../crates/victory-hle/src/modules/fidelityfx.rs#L159) · [读取配置](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L153)
- 启动窗口从 dispatch 序号 1 起，默认 32 条。可另设一个较晚的目标窗口，格式为 first:count。两窗口互斥，各限 1 至 64 次调用。序号来自进程中所有进入观察 thunk 的具名 Dispatch，覆盖多个线程和 context，也包含 API 错误及描述解析失败。它是 CPU 入口序号。窗口外调用仍占序号并原样透传，会跳过描述扫描。 [参数校验](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L116) · [序号与透传](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L363)
- 启动和目标窗口分开写 startup.json 和 target.json。已解码及未解码调用占各自的序号名额。另预留 256 条生命周期记录供两份文件共享，128 项 context 表继续维护代次。窗口间空档和生命周期记录满均不占目标窗口名额。仅设置原开关且无目录时，旧手动导出仍可用。 [容量与丢失](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L147) · [记录预算](../../crates/victory-hle/src/modules/fidelityfx/passive.rs#L208)
- victory-ffx-observe 启动即尝试快照，然后每 500 ms 检查一次，有变化或前次失败时再写。快照使用 try_lock 获取标量副本，序列化和 I/O 在锁外进行。输出根目录下创建 session 子目录，先写同目录临时文件并 sync_all，再替换对应窗口文件。失败记录日志并保留已发布文件，原 FFX 调用继续。 [线程循环](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L193) · [快照发布](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L257)
- 宿主 run 正常返回或 Rust 展开时，采集句柄通知线程做最后一次保存，记录器繁忙时短重试，宿主等待最多 2 秒。Title main join 后其他线程仍可能活动，最终文件代表一次采样。现有 CRT exit、Win32 ExitProcess、TerminateProcess、abort 和强制终止可绕过析构，最后一批内存记录可能丢失，此前已发布文件保留。 [退出保存](../../crates/victory-hle/src/modules/fidelityfx/passive/auto.rs#L143) · [宿主 join](../../apps/victory/src/run.rs#L845) · [直接退出](../../crates/victory-hle/src/modules/kernel.rs#L369)

## 2. 落盘格式

输出沿用 schema v1 的 session、coverage、events、dispatches、calls 和七槽。capture 区包含窗口配置、进度和时间，时间为 UTC Unix 毫秒。诊断构建还输出与现有 DIRECT 数据共享的 process session ID、进程起点 FILETIME、QPC 频率和时钟锚点，每次调用附 entry_qpc/return_qpc。普通构建的两个 QPC 字段为 null。 [schema 导出](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L9) · [捕获元数据](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L61) · [共享进程身份](../../crates/victory-gpu/src/diagnostics/clock.rs#L37) · [现有 checkpoint 元数据](../../apps/victory/src/run/checkpoint.rs#L194)

合成示例节选。

~~~json
{
  "version": 1,
  "session": "ffx-4321-1796280000000000000",
  "coverage": {"complete": false, "dropped": 2},
  "capture": {
    "window": "startup", "status": "finished",
    "first_dispatch": 1, "last_dispatch": 4,
    "entered": 4, "returned": 4, "retained": 3, "decoded": 2,
    "missing_returned": 1, "snapshot_sequence": 5, "seen_dispatch_ordinal": 4,
    "session_started_unix_ms": 1796280000000, "started_unix_ms": 1796280001000,
    "ended_unix_ms": 1796280001500, "snapshot_unix_ms": 1796280001800,
    "capture_closed_unix_ms": null
  }
}
~~~

- 状态为 waiting、open、finished 或 closed_early。finished 表示所选调用都已返回观察层。未到达的目标窗口开始时间为 null，提前关闭时结束时间使用关闭时间。
- retained 含未解码调用。decoded 才进入 dispatches。missing_returned 是快照所见已返回但无记录的差额。运行中计数与回调并发采样，具体保留项以 dispatch_ordinal 为准。coverage.dropped 是会话级累计缺口，可含绑定、生命周期和 context 关联失败。coverage.complete 始终为 false，因为尚缺 GPU 证据链。
- 同一生命周期记录可出现在两个文件，按 session 和 call_sequence 去重。空窗口可读取 JSON 元数据，现有分析器要求至少一条已解码 Dispatch。 [分析器](../../scripts/ffx_passive_observation.py#L319)

## 3. 宿主关联与证据等级

唯一新增的宿主挂载点是 resource::hosted_with 在已有 made 锁内读取已取得的 HostTexture.serial。HLE 在所选原 FFX 调用的线程局部范围内携带七个原地址，只有精确同地址才记录 serial，同地址出现不同 serial 时标为 ambiguous。嵌套调用另起范围，返回后恢复外层。异线程、延迟回放或 descriptor 沿其他路径已有解析时仍可能缺证。固定七槽只复制标量，沿用原资源创建、保活、录制和提交路径。 [已有资源借用点](../../crates/victory-gpu/src/resource.rs#L2410) · [线程局部范围](../../crates/victory-gpu/src/ffx_observation.rs#L27) · [槽位导出](../../crates/victory-hle/src/modules/fidelityfx/passive/export.rs#L134)

| 等级 | 本轮证据 | 最小后续接口 |
| --- | --- | --- |
| ABI / 已解析 | 原槽、guest 地址、原 state 和部分同线程 Host serial。地址可能重用，解析仅证明该 lookup。 | Guest ID/代次由资源创建及释放的拥有者提供，allocation epoch 取实际 backing 替换与 alias/tile 交接。复用现有 ResourceIdentity，按代次保留替换前后记录。 [资源对象与 serial](../../crates/victory-gpu/src/resource.rs#L1406) · [ResourceIdentity](../../crates/victory-gpu/src/diagnostics/identity.rs#L70) |
| recording | 有 guest list 地址和 CPU 调用区间，native recording、producer、writer 留空。 | 在现有 draw/dispatch/copy 已选择真实列表和描述的调用点附 list ID、RecordingGeneration、命令序号、device、serial/epoch、mip/slice/plane、视图与有效区。薄列表需沿显式标识对应至回放。 [ListTrace](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L391) · [复制](../../crates/victory-gpu/src/list.rs#L1654) · [Dispatch](../../crates/victory-gpu/src/draw.rs#L5051) |
| submitted | queue/batch/fence 归因留空。 | 以同一 process session 读取既有只读 DIRECT checkpoint。按队列、批次、成员列表 ID/代次和提交 occurrence 联接。还需补齐 COPY、外部队列和 Present 内部覆盖。 [checkpoint](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L111) · [提交成员](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L554) |
| completed | 尚无 GPU 完成证据。 | 按相同 fence identity/value 核实已记录的 Signal 和完成观测，跨队列须有匹配 Wait 和依赖边。列表完成仍不足以证明 shader 访问了某槽。 [Signal](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L574) · [完成观测](../../crates/victory-gpu/src/host.rs#L7033) |
| actual read / writer | writer_event、producer、first_consumer 为空。存在的槽为 pending。 | 按资源 key 和内容版本排除覆盖、alias/twin 与更早候选。Copy 需执行及范围证据，SRV 与静态 shader 声明只列候选，actual read 需要实际 shader 访问或内容消费证据。之后再追 compose/Present、Alpha。 [读取候选](../../crates/victory-gpu/src/draw.rs#L6439) · [Present](../../crates/victory-gpu/src/queue.rs#L1592) |

后续最小接口由已有拥有者交出标量关联，包含显式 FFX dispatch ID 或跨线程 handoff token、实际记录 ID 和来源事件。QPC、线程及地址用于筛选候选，因果边使用明确的命令和 Fence 证据。现有 DIRECT Journal 可单独导出，自动 FFX 导出器未调用它。Timeline、DIRECT Journal、Barrier、HostList、card_steps 和 shader/PSO 生产路径保持现有实现。

## 4. CPU-only 验收

- 普通和 diagnostics 构建各执行 20 项 FidelityFX 测试。新增 6 项包括两个 64 条窗口、生命周期缓冲满、连续自动快照、丢记录、并发 context、失败保留旧快照和 mock 子进程正常退出。 [测试源码](../../crates/victory-hle/src/modules/fidelityfx/passive/tests.rs#L577)
- 13 项现有 Python 分析器测试通过。另用 diagnostics mock 子进程实际落盘的 JSON 运行分析器，接受 1 条 Dispatch 和 7 个槽，校验了进程身份、QPC 区间，以及 producer/consumer 保持未知。宿主关联的独立 CPU 用例覆盖多槽、不同 serial、嵌套、窗口外及跨线程隔离。无 diagnostics 的 victory-gpu lib test 编译受既有 bary_compat.rs 对 diagnostics-only capture 的引用阻塞。此次用 rustc 单独执行了宿主关联模块测试。 [宿主用例](../../crates/victory-gpu/src/ffx_observation.rs#L75) · [离线分析器](../../scripts/test_ffx_passive_observation.py)
- 离线构建命令为 cargo build --offline --locked -p victory --features diagnostics，输出为 D:\Temp\arctory-xe-ffx-passive-entry-target\debug\victory.exe。测试用 cargo test --offline --locked -p victory-hle --lib modules::fidelityfx::，diagnostics 测试另外加 --features diagnostics。

## 5. 下一次获准后的采集

以下命令仅供获准后执行。沿用已验证的 Series S 配置、驱动和数据目录。目标窗口 240:32 是示例，表示从观察到的第 240 次 FFX Dispatch 开始保留 32 次调用。

~~~powershell
$env:VICTORY_DLSS='0'
$env:VICTORY_FRAMEGEN='0'
$env:VICTORY_FSR_FRAMEGEN='0'
$env:VICTORY_PC_FSR='0'
$env:VICTORY_FSR_PATH='1'
$env:VICTORY_DLSS_MODE='quality'
$env:VICTORY_FFX_OBSERVE='1'
$env:VICTORY_FFX_OBSERVE_DIR='D:\Temp\arctory-xe-ffx-captures'
$env:VICTORY_FFX_OBSERVE_STARTUP='32'
$env:VICTORY_FFX_OBSERVE_TARGET='240:32'
$game = 'D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK\game_scarlett_master.exe'
& 'D:\Temp\arctory-xe-ffx-passive-entry-target\debug\victory.exe' run $game --console series-s --execute
~~~

1. 用日志中的 FFX observation output 路径核对 startup.json 和 target.json。检查状态、entered、returned、decoded、丢失和序号。运行中可读取已发布的快照，正常退出后保留最后快照与启动日志。
2. 在仓库根目录运行 py -B scripts/ffx_passive_observation.py <路径> 处理有解码 Dispatch 的文件。保留原始 JSON。若另有既有 DIRECT 采样，核对同进程身份后按明确的列表、批次和 Fence 证据关联。
3. 记录挂载命中率、同线程解析覆盖率及 CPU 开销。实际 guest generation、allocation epoch、producer、首个消费者、Alpha 和像素语义仍需后续接线和真实证据。

本轮未启用运行时观测、启动 GTA VI、执行 GPU 实验、进行像素 readback 或接入 XeSS。
