# Arctory-Xe 运行时资源内存快照端到端实施

## 采集就绪结论

**已达到可由用户授权执行首次 GTA VI 内存快照采集的状态。** 游戏、GPU 测试及真实采集均未执行。最终诊断宿主为 `E:\arctory-memory-snapshot-e2e-target\diag\victory.exe`，22,603,264 bytes。SHA-256 写入下方启动命令。

本次复用第一阶段的标量 backing 账本和第二阶段的同步 DIRECT 证据链。范围和 Unknown 的依据见四份基线报告。[第一阶段](runtime-memory-snapshot-phase1.md) · [第二阶段](runtime-memory-snapshot-phase2.md) · [生命周期](resource-lifecycle-memory-audit.md) · [字节核算](resource-memory-accounting.md)

## 资源路径与实际生命周期

| 路径 | 已接入的证据 | 当前边界 |
| --- | --- | --- |
| 共享堆、纹理堆、Upload 堆、Staging block | 成功进入 allocator block 后生成父 backing ID。每次切片生成独立 lease ID，附偏移和 allocator span。现有 private-data 回调或带类型的 StagingPiece 传递 lease。归还分为 resting 和 returned，整块从池摘除单独记录。 | 同一个槽位下一次使用时的新父 backing 获得新 ID。同一父堆重新切出同偏移时，新 lease ID 表示新代次。原生堆最终释放保持 Unknown。 |
| Host Texture | 独立路线沿用已取得的 D3D12 allocation info。Placed 路线从原生对象关联到已记录的 lease。HostTexture serial 识别包装。缓存摘除与包装析构分开记录。 | Layout 只提供分配需求证据。别名、tile、导入或未关联的 backing 容量为 Unknown。 |
| Loose Mirror、普通注册 Buffer Mirror | Shadow ID 识别包装。两侧分别记录 Primary 与 CpuMirror，一侧可指向租约，另一侧可指向独立 backing。注册表或 Loose 容器摘除与包装结束分开记录。私有 CPU 区域按操作系统页对齐，成功 VirtualFree 后才记录 Released。 | 直通 Guest 区域、独立 D3D12 fallback、尚未接入的 CPU backing 和原生对象最终 COM Release 仅保留有证据的部分。 |
| Staging、Upload、send、list scratch | 池化 Staging 通过类型携带 lease。Upload、send 和 scratch 在已有包装与复用路径记录身份、请求长度及缓存归池或借出。归缓存与底层 lease 归分配器分开记录。 | 独立分配 fallback 如果缺少容量证据，逻辑记录仍可见，实际分配容量为 Unknown。 |
| List、Submission、Fence 与退役 | 延用已验证的 Deferred::copies 路径，将部分注册 Mirror 的已知 backing 接入同一录制身份。记录关闭、独立提交 ID 和 Fence 目标、完成等待、提交结束及实物清除。一个持有者退出后其他 hold 仍独立有效。 | 异步或成员不全时输出 unsupported，相关 backing 转 Unknown。通用 RETIRED 容器、任意 Descriptor hold、其他队列和真实读写保留 Unknown。 |

源码入口。分配和归池见 [pool.rs 的 Pool::taken / add / give / reclaim](../../crates/victory-gpu/src/pool.rs#L486) 和 [give_back_to](../../crates/victory-gpu/src/pool.rs#L1263)。纹理包装和摘除见 [resource.rs 的 HostTexture::new / detach_host](../../crates/victory-gpu/src/resource.rs#L4931)。Mirror 见 [Shadow::observe_memory / retire_memory](../../crates/victory-gpu/src/shadow.rs#L5889) 和 [CardCpu::drop](../../crates/victory-gpu/src/shadow.rs#L233)。缓存入口见 [texture::staging](../../crates/victory-gpu/src/texture.rs#L3175)、[take_chunk_kind / give_chunks_to](../../crates/victory-gpu/src/host.rs#L3905)、[take_upload / give_uploads](../../crates/victory-gpu/src/host.rs#L4082) 与 [send::memory / give_back](../../crates/victory-gpu/src/host/send.rs#L543)。列表证据见 [Deferred 清理](../../crates/victory-gpu/src/host.rs#L5021)、[同步 DIRECT 提交](../../crates/victory-gpu/src/host.rs#L11206) 和 [录制侧持有](../../crates/victory-gpu/src/host.rs#L13002)。

### 身份及字节示例

父堆 ID 10、容量 256 bytes。lease 11 占偏移 0 的 64 bytes。两个 Mirror 指向 lease 11 时，账本记 1 个父 backing、2 条逻辑关联，有效片段仅记 64 bytes，其余 192 bytes 记分配器空闲。解除第一个关联后，另一个仍可持有同一片段。已观测列表仍持有时记 List-held，已观察到列表解除而待退役回调时按现有证据记 Retired 或 Unknown。Fence 完成仅结束对应 Submission hold。allocator returned 关闭该 lease，父容量仍存在。相同偏移再次借出生成新的 lease ID。父堆摘除后保留已知历史容量，由 Unknown 表示当前原生释放未证实。 [PoolEvent / lease_state / heap_totals](../../crates/victory-gpu/src/memory_snapshot/pooled.rs) · [录制与提交重放](../../crates/victory-gpu/src/memory_snapshot/recording.rs)

## 快照与导出

- 仅 diagnostics 版的 run --execute、显式启用开关且输出目录检查通过时启动。启动位置在标题映射和设备创建之前。采集线程每约 100 ms 排空生产者队列，立即安排首份快照，随后按配置间隔调度。历史达到 262,144 条、窗口到期或启动器正常退出时，停止采集并尝试最后一次发布。无捕获支持的二进制无需处理开关。 [run.rs](../../apps/victory/src/run.rs#L362) · [采集 worker](../../apps/victory/src/run/resource_memory.rs)
- 位置为 E:\arctory-memory-captures\memory-<PID>-<FILETIME>\snapshot-NNNN.json。启动日志输出实际会话目录。写线程先写 .part，flush 与 sync_all 成功后，以硬链接发布完整文件，已有快照不会被覆盖。写入失败会记录错误，慢写跳过中间周期，正常退出最多等 4 秒。强制结束或设备故障可能使最终快照缺失，可保留此前已发布的快照。 [publish](../../apps/victory/src/run/resource_memory.rs#L202)
- JSON schema 为 arctory.runtime_memory_snapshot.v1。字段包含 identity、start_qpc、cut_qpc、end_reason、coverage、backings、leases、resources、recordings、submissions、owner_totals、metrics 和 publication_complete。64 位标识及字节数以十进制字符串输出。资源行保存逻辑大小、关系、包装 serial 和存续中的 hold。已归还 lease 行用于追溯，当前占用以 owner_totals 为准。 [JSON writer](../../apps/victory/src/run/resource_memory_json.rs)
- owner_totals 以实际父 backing 所有者计容量，以逻辑所有者计请求长度。CPU 私有提交、共享堆、纹理 Local 意向、Upload Non-local 意向、Staging allocator span 分列。OS Private Bytes、Working Set、系统 Commit、DXGI 节点 0 Local/Non-local usage 与 budget 保持独立。后者可在宿主设备存在时读取，每组带 QPC 起止，API 失败写 null。布局、堆分类和驻留用量口径各自独立。 [Ledger::totals](../../crates/victory-gpu/src/memory_snapshot.rs#L395) · [sample_metrics](../../crates/victory-gpu/src/memory_snapshot/metrics.rs#L66)
- 快照以事件序号前缀截取。QPC 提供共同时间参考，事件发生和系统指标读取之间存在时间差。传输丢失、序号冲突和不合法转换使前缀状态降为 Unknown。unsupported recording 使关联 backing 状态降级。地址查找失效分片、未关联逻辑侧和未知容量也显式显示。publication_complete 只说明 JSON 发布完成，覆盖情况由 coverage、状态和空值分别判断。该 JSON 是重放后的数据，未导出原始逐事件日志。

## 开销与准确性限制

CPU-only 布局测试测得 Record 为 72 bytes，Option<Observation> 为 80 bytes，Option<BackingId> 为 16 bytes。64 × 1,024 个生产槽位和同容量的后台排空缓冲各约 4.5 MiB。262,144 条历史约 18 MiB。一次并行导出最多还有约 18 MiB 的历史副本及一份重放索引，四项固定记录容量最多约 45 MiB。另有分片原生映射、BTree 索引及包装字段。上述容量估算未包含分配器开销、线程栈、索引峰值和文件缓冲，也无法代表实测 RSS。

生产侧只传标量和 QPC，分片使用 try_lock，竞争或满载时丢组并使覆盖降级。原生映射使用现有生命周期回调，没有新增 Arc/COM 持有、Map、Fence 轮询、提交或资源读回。关闭时不建立采集缓冲或后台线程，diagnostics 版仍有检查及字段大小开销。16 GB 机器上实际热路径耗时、采集峰值内存、关联失效率以及历史容量能覆盖多久，均需要首次运行的数据。没有运行时数据可用于评价哪类资源实际消耗最多，也没有形成预算额度。

## 验证结果

| 验证 | 命令 | 结果 |
| --- | --- | --- |
| 账本及事件队列 | cargo test --offline --locked -p victory-gpu --features diagnostics --lib memory_snapshot:: -- --nocapture | 30 passed。覆盖去重、租约代次、状态、多个 List、Fence、乱序、缺失、释放边界和关闭路径。 |
| 导出与文件发布 | cargo test --offline --locked -p victory --features diagnostics resource_memory:: -- --nocapture | 4 passed。覆盖参数、历史容量、JSON、失败清理和原子发布，PowerShell ConvertFrom-Json 另行验证大整数 ID、QPC 和 Non-local 字段。 |
| 普通构建 | cargo check --offline --locked -p victory 和 cargo build --offline --locked -p victory | 通过。 |
| diagnostics 构建 | cargo build --offline --locked --profile diag -p victory --features diagnostics | 通过。目标在 E:，关增量、调试信息及 LTO，codegen units 为 16。 |
| 首次启动静态检查 | 诊断二进制参数帮助、SHA-256、游戏文件存在性、重复进程检查和 E: 合成硬链接发布 | 通过。run --help 确认 series-s 与 --execute。E: 为 NTFS，验证时约 71 GiB 可用。 |

构建输出包含工作树已有的 unused/dead-code 警告和 MSVC 链接器消息。诊断构建选项只作用于构建进程，无 Cargo 配置文件改动。

## 首次运行

1. 在新 PowerShell 会话重新核对宿主 SHA-256、两条 EXE 路径、E: 剩余空间和 NTFS 权限。若存在其他游戏或诊断采集实例，先结束冲突会话。当前只验证了本机系统 D3D12Core 文件存在及启动器回退分支，实际 D3D12 设备创建待首次采集确认。
2. 保持本机已知可用的普通 D3D12 配置和缓存位置。确保没有来自 Shader/PSO、Timeline、DIRECT Journal 或 FFX 采集的残留开关。本次保留原 FFX 路径，只有内存快照开关打开。
3. 用户授权后执行下列命令。先看启动日志中的会话目录，等待窗口结束及最终快照出现。采集窗口关闭后，宿主继续运行，需手动正常退出。发生卡顿或设备故障时保留已发布文件和启动日志。

~~~powershell
$exe = 'E:\arctory-memory-snapshot-e2e-target\diag\victory.exe'
$game = 'D:\GTA6\GTA6.Xbox.v1.0.2.1-CYBERLEEK\game_scarlett_master.exe'
$expected = 'FF7ECA994B0B4519CD28BAC465222ECD2180995B46339C427D0A1D5065F0D3C7'
if (!(Test-Path -LiteralPath $exe) -or !(Test-Path -LiteralPath $game)) { throw 'Executable missing' }
if ((Get-FileHash -LiteralPath $exe -Algorithm SHA256).Hash -ne $expected) { throw 'Unexpected host SHA-256' }
if (Get-Process -Name victory,game_scarlett_master -ErrorAction SilentlyContinue) { throw 'Existing Victory or GTA VI process' }
$env:VICTORY_DLSS = '0'
$env:VICTORY_FRAMEGEN = '0'
$env:VICTORY_FSR_FRAMEGEN = '0'
$env:VICTORY_PC_FSR = '0'
$env:VICTORY_FSR_PATH = '1'
$env:VICTORY_FFX_OBSERVE = '0'
$env:VICTORY_DIRECT_JOURNAL = '0'
$env:VICTORY_TIMELINE = $null
$env:VICTORY_RESOURCE_MEMORY_EVENTS = '1'
$env:VICTORY_RESOURCE_MEMORY_DIR = 'E:\arctory-memory-captures'
$env:VICTORY_RESOURCE_MEMORY_SECONDS = '90'
$env:VICTORY_RESOURCE_MEMORY_INTERVAL = '10'

& $exe run $game --console series-s --execute
~~~

SECONDS 支持 5–300 秒，INTERVAL 支持 5–120 秒。输出目录必须为仓库之外的绝对路径。若 end_reason 为 history_limit，按实际 cut_qpc 和计数判定覆盖时长。若最终快照缺失，使用最近有效周期快照，并报告缺失。可用 PowerShell 离线读取，按实际会话目录替换路径。

~~~powershell
$session = 'E:\arctory-memory-captures\memory-<PID>-<FILETIME>'
$file = Get-ChildItem -LiteralPath $session -Filter 'snapshot-*.json' |
    Sort-Object Name | Select-Object -Last 1
if (!$file) { throw 'No published snapshot' }
$snapshot = Get-Content -LiteralPath $file.FullName -Raw | ConvertFrom-Json
if ($snapshot.schema -ne 'arctory.runtime_memory_snapshot.v1' -or !$snapshot.publication_complete) { throw 'Invalid snapshot' }
$snapshot.coverage
$snapshot.owner_totals | ConvertTo-Json -Depth 5
$snapshot.metrics | ConvertTo-Json -Depth 5
~~~

## 工作区保护

基线 main，HEAD 669ce6c6d8b12b89553e3ac62491f0521f998d35。已有文件逐一比较内容哈希，并核对暂存区与 git diff --check。既有 Barrier、card_steps、Timeline、DIRECT Journal、队列诊断等受保护文件由哈希确认原样。host.rs 内的新增项为观测接线和既有证据读取。既有同步、Eviction 和 Gate 决策沿用原实现。

修改了 pool.rs、resource.rs、shadow.rs、texture.rs、host.rs、host/send.rs、memory_snapshot.rs、memory_snapshot/recording.rs、memory_snapshot/runtime.rs、victory-hle/src/lib.rs 和 apps/victory/src/run.rs。新增了 memory_snapshot/pooled.rs、pooled_tests.rs、metrics.rs、run/resource_memory.rs、run/resource_memory_json.rs 及本报告。二进制、Cargo 目标目录和采集路径均在仓库之外。
