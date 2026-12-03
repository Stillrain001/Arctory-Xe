# Frame Timeline 的 WPR / ETW 采集

## 采集范围

在采集机上使用管理员 PowerShell，准备仓库以外的输出目录。基础 profile 使用一个 64 MiB 的 WPR Memory mode 环形缓冲，采集进程与线程生命周期、模块、Hard Fault，以及 Disk I/O 和 File I/O 的发起与完成信息。怀疑线程长时间 Ready 或被切走时，改用调度 profile 增加 CSwitch 和 ReadyThread。两者都使用系统级内核采集，按进程实例和线程在分析时筛选。系统线程代表目标进程完成的分页 I/O 也应纳入分析。

## 采集脚本

在源码仓库根目录执行。脚本创建带日期和 GUID 的输出子目录，默认采集 60 秒，允许 5–90 秒。`-TargetPid` 可选，适用于目标进程已存在的情况。尚未取得 PID 时可从后续 Timeline 或 checkpoint 元数据识别。`-Scheduling` 选择调度 profile。采集器只调用 WPR 和写入采集文件。

```powershell
.\docs\diagnostics\capture-frame-etw.ps1 -OutputDirectory D:\captures\arctory -Seconds 60
.\docs\diagnostics\capture-frame-etw.ps1 -OutputDirectory D:\captures\arctory -Seconds 30 -Scheduling
```

脚本调用 `wpr -start`，到时执行 `wpr -stop`，保存 `frame.etl`、`capture.json`、使用的 profile 和两个时钟标记文件。若合并 ETL 失败，保留错误及 `capture.json`，使用同一 instance 重试停止。环形缓冲可能覆盖早期事件，分析前核对保留范围和事件损失。

### 手动开始和停止

在同一个 PowerShell 会话运行。手动方式由操作员在 30–60 秒内停止。上面的脚本会自动停止并生成时钟标记。

```powershell
$captureId = [guid]::NewGuid().ToString('N')
$instance = "Arctory-$captureId"
$out = New-Item -ItemType Directory -Path "D:\captures\arctory\$captureId"
$profile = Join-Path $out.FullName 'frame-timeline.wprp'
[IO.File]::Copy((Resolve-Path .\docs\diagnostics\frame-timeline.wprp.txt).Path, $profile)
wpr.exe -profiledetails "$profile!ArctoryFrame.Light"
wpr.exe -start "$profile!ArctoryFrame.Light" -instancename $instance
# 在 30–60 秒内执行停止命令。调度采集时两条 profile 命令均使用 ArctoryScheduling.Light。
wpr.exe -stop (Join-Path $out.FullName 'frame.etl') 'Arctory frame timeline' -skipPdbGen -instancename $instance
```

开始失败时查看返回码和 `wpr -status`。确认是本次 instance 且接受丢弃其数据时，可执行 `wpr.exe -cancel -instancename $instance`。

## 同次采集的内部诊断

采集目标进程之前设置以下环境变量。为每次运行使用新的输出目录，并让 ETL 覆盖 Timeline 录制窗口。示例请求约 5 秒后开始及收集 30 个 Present 间隔，可按现象调整。

```powershell
$dir = New-Item -ItemType Directory -Path "D:\captures\arctory\internal-$([guid]::NewGuid().ToString('N'))"
$env:VICTORY_TIMELINE = "5,30,$($dir.FullName)\timeline.json"
$env:VICTORY_TIMELINE_STALL = '3'
$env:VICTORY_DIRECT_JOURNAL = '1'
$env:VICTORY_JOURNAL_CHECKPOINT_DIR = Join-Path $dir.FullName 'journal'
```

从目标进程终端取得 `checkpoint event=...` 的完整名称。在同一 Windows 登录会话的另一个 PowerShell 中请求非破坏性 checkpoint。保存含 `complete` 标记的 checkpoint 目录及其中的 `metadata.txt`。调查 Device Hung 时，尽量在进程退出前请求 checkpoint，并保留同次进程已有的 DRED 输出。

```powershell
$name = Read-Host 'Paste the full checkpoint event name'
$event = [Threading.EventWaitHandle]::OpenExisting($name)
try { if (-not $event.Set()) { throw 'Checkpoint signal failed.' } }
finally { $event.Dispose() }
```

## 时钟与进程关联

1. 用 Timeline 的 `victory.session_id` 与 checkpoint 的 `session_id` 核对内部日志，再核对 PID、进程启动 FILETIME、可执行文件和 QPC frequency。ETL 需来自同一机器和同次开机窗口。用进程创建时间或 WPA 中独立的进程实例区分复用的 PID。
2. 有支持原始 ETW 时间戳的读取器时，使用 `OpenTrace` 的 `PROCESS_TRACE_MODE_RAW_TIMESTAMP`，确认会话用 QPC，并核对 ETL 的 `PerfFreq` 与 `qpc_frequency_hz`。使用 `t0_qpc`、`t1_qpc` 或 Journal ticks 直接作差。微秒为 `(end_qpc - begin_qpc) × 1,000,000 / qpc_frequency_hz`，先作整数差再转换。Chrome 的 `ts` 用于展示，精确原点见 `trace_origin_qpc_exact`。
3. 在 WPA 中可用 `capture.json` 的起止文件标记校准。打开 File I/O 表，按 `capture_shell_pid` 和 `basename` 找到成功的文件 Create，取该事件的 ETL 相对时间。其 QPC 落在 `qpc_before` 至 `qpc_after`。用区间中点估算时，把 WPA 时间差按同一频率转成 ticks 再加到中点。两个标记都在时检查两次推导是否相符，并记录 QPC 夹取区间与 WPA 显示精度。开头标记被环形缓冲覆盖时只能做单点校准。两个标记都缺失时，可使用原始 QPC，或用内部 `clock_anchor_*` 做近似 UTC 对齐，后者受系统时钟调整和导出精度影响。

## WPA 读表

- 用 System Activity 的 Processes 和 Threads 找到目标进程实例与关键 TID。调度版可在 CPU Usage (Precise) 检查关键线程的运行、等待与 Ready 区间。
- 在 Memory 的 Hard Faults 查看 faulting TID、时间、文件与地址。按明确路径或可证明的 FileObject/请求关系检查实际读取。在 Storage 的 Disk Usage 和 File I/O 查看操作时间、路径、大小和 I/O 类型，保留系统线程发起的操作。映射文件的读取归于该映射文件，明确指向分页文件（如 `pagefile.sys`）或有可靠分页证据的记录才归于 Pagefile I/O。缺失路径或关联时标 Unknown。`PageFaultCount` 同时包含软缺页，此处使用 ETW Hard Fault 记录。
- Timeline 每约一秒采集 `ProcessMemoryBytes`（Private Bytes、Working Set）、`SystemCommitBytes`（Commit Total、Limit）、`AvailablePhysicalBytes` 和 `GpuLocalBytes` / `GpuNonlocalBytes`（Usage、Budget）。各点单位均为 bytes，按 `a`、`b` 顺序记录。Local/Non-local 是 DXGI 内存段，在 UMA 上按内存段理解。
- 需要 Windows 的 Dedicated/Shared Usage 时，可在另一个 PowerShell 按 PID 低频采集 `GPU Process Memory` 计数器。计数器名称可能本地化，先用 `Get-Counter -ListSet *` 查本机名称。CSV 样本使用 UTC 时间，只和 QPC 轨道做近似对齐。

```powershell
$target = [int](Read-Host 'Target PID')
$csv = Read-Host 'New CSV path outside the repository'
$paths = @((Get-Counter -ListSet 'GPU Process Memory').PathsWithInstances |
    Where-Object { $_ -match "\(pid_$($target)_.*\)\\(Dedicated Usage|Shared Usage)$" })
if ($paths.Count -eq 0) { throw 'No matching GPU Process Memory counters.' }
Get-Counter -Counter $paths -SampleInterval 1 -MaxSamples 60 | ForEach-Object {
    foreach ($sample in $_.CounterSamples) {
        [pscustomobject]@{
            utc = $sample.Timestamp.ToUniversalTime().ToString('o')
            path = $sample.Path
            bytes = $sample.CookedValue
        }
    }
} | Export-Csv -LiteralPath $csv -NoTypeInformation -NoClobber
```

本轮在 WPR 10.0.26100 上验证两个 Memory mode profile 的解析和事件关键词，并验证 PowerShell 语法及非管理员检查。实际 ETL、环形覆盖深度、文件标记的对齐误差和 Pagefile I/O 证据留待管理员采集。
