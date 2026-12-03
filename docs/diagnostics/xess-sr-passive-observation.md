# Arctory-Xe XeSS-SR 被动 FFX 资源观测

2026-12-03（Asia/Shanghai） · `VIctory-NVIDIA-intel2` · HEAD `669ce6c6d8b12b89553e3ac62491f0521f998d35`，行号以当前工作树为准。 [集成前接口审计](xess-sr-integration-readiness.md)

**范围。** 为以后在原 FidelityFX 路径执行时保留可核对的证据。阶段一先落实字段、挂载点和采样口径。阶段二在独立诊断脚本内实现 CPU 侧证据核对。现有运行时未接入观测，以下挂载点是后续实施位置。本阶段没有新的 title 样本。

## 1. 七槽字段与记录边界

同一调用分配 `session, context_id, context_generation, dispatch_id`。记录 guest list 与调用线程、原始 dispatch 结果、开始/结束以及关联帧窗口。调用、宿主录制、实际提交、GPU 完成各用独立事件。FFX 软件返回成功只能证明 API 返回；producer 必须另有宿主命令或访问证据。保留 creation flags 和本次 dispatch flags，按位保存 jitter、motion scale、reset 原始字节、preExposure 的 IEEE-754 位型；保留原 render/upscale 尺寸（含零）、context max 尺寸、有效尺寸与来源、帧间隔和可用的近远面。有效区域须带依据如明确 view/viewport/dispatch footprint。ABI 没给出矩形 origin 时保留未知。

| 索引 | 槽的既定用途 | 取证边界 |
| --- | --- | --- |
| 0 | Color | 记录有效采样矩形及 typed 解释，线性、色域与曝光需要像素和 shader 证据。 |
| 1 | Depth | 区分 base depth、colour twin、stencil plane；保留 clear 值和 depth 读取 plane 的依据。 |
| 2 | Motion Vector | 同时记录原 scale、有效网格、MV 的分辨率/Jitter 创建标志及生产 pass。 |
| 3 | Exposure | 判空并保留实际格式和尺寸。1×1 同格式资源只有随本槽身份取得时才可归类。 |
| 4 | Reactive | 与槽 5 分别记录来源、presence、内容和视图。 |
| 5 | Transparency / Composition | 即使当前 DLSS 不消费也保留原描述和状态。 |
| 6 | Output（第 7 槽） | 跟踪实际写入版本和所有可能覆盖它的 writer；按真实 host serial 与子资源定位后继操作。 |

每个 slot 必须有原始索引 `0…6`、presence、guest 资源 ID/代次（可含诊断地址）、**八个原始 u32 描述词**、原始 FFX state（空槽照录原词）。另外记录宿主 Device ID、Host Resource serial、allocation epoch、原生 resource format 和所用 view format；Width/Height、DepthOrArraySize、MipLevels、sample count/quality、mip/slice/plane 或实际范围、矩形、资源 flags、descriptor heap/offset/generation 及视图来源。状态单独记录资源级 planned ledger、列表 first/last 或命令点计划、实际 barrier/queue 证据，携带状态粒度、读取时点和未知原因。producer 钥匙为命令列表 ID、RecordingGeneration、命令序号、实际 Queue/批次及关联 Signal/Wait/完成事件；区分已找到录制与后续已提交。记录 alias/twin/copy 的 from/to resource key、区间及是否确实录制并执行。空 slot、present 但无 host copy、host 已有但 view/plane 未知是不同状态。槽名或候选纹理的格式不能决定身份。

## 2. 源码挂载点及冲突

| 目的 | 现有代码位置与后续插入点 | 只读约束 |
| --- | --- | --- |
| 合法调用与七槽 | HLE `ffxDispatch` 识别 context/tag 后、`upscale` 丢弃 description 前；`ffxCreateContext` 成功及 `ffxDestroyContext` 取 handle 建/退代次。PC FFX 在早期分支接走调用，其 `dispatch` 在清空原 guest 指针前有独立位置。观察模式只给原调用打前后点，保留原返回值、descriptor 链和调用次数。 [DispatchUpscale](../../crates/victory-hle/src/modules/fidelityfx.rs#L76) · [context 路径](../../crates/victory-hle/src/modules/fidelityfx.rs#L242) · [原入口](../../crates/victory-hle/src/modules/fidelityfx.rs#L352) · [PC FFX](../../crates/victory-hle/src/modules/fidelityfx/pc.rs#L292) | 常规 `Interpose::resolve` 依赖 Streamline serving 或 PC active；动态 `wrap` 只有 Streamline serving。使用 `VICTORY_FSR_PATH` 选择 renderer 7 本身不开放纯观察 wrapper。须另行批准独立、透传的 observation-only 接入门，覆盖静态/动态路径且原 FFX 恰好一次；本次不改这些门或借厂商接管激活。现有 `first_dispatch` 全进程只记一次，字段和代次不足。 [绑定门](../../crates/victory-hle/src/modules/fidelityfx.rs#L155) · [日志](../../crates/victory-hle/src/modules/fidelityfx.rs#L411) · [renderer 选择](../../apps/victory/src/run.rs#L398) |
| Guest → Host 身份和状态 | 在已有资源解析点借用 `HostTexture`、描述和视图，拷贝标量。 `HostTexture.serial` 跟踪宿主对象，分配/alias 页或宿主替换代次再限定关联。使用已有 `HostList::states` 首用/末态及执行到 prelude 的状态计划，列出 subresource 粒度。 [资源字段](../../crates/victory-gpu/src/resource.rs#L1426) · [宿主解析](../../crates/victory-gpu/src/resource.rs#L5030) · [HostList 状态](../../crates/victory-gpu/src/host.rs#L12142) · [prelude 规划](../../crates/victory-gpu/src/host.rs#L12465) | `host_copy` 可能按需建资源，`made_copy` 路经仍可能更新 `used`，让回收发生变化。观察点不得独立调用这些路径；优先复用已有借用对象，未解析就报未知。 `HostTexture.state` 可能在提交规划已被更新，不能把它单独等同于执行时硬件状态。 [used 更新时间](../../crates/victory-gpu/src/resource.rs#L2405) · [made_copy](../../crates/victory-gpu/src/resource.rs#L5085) |
| alias、twin、copy 与 producer | 复用真正的 alias/twin 交接及 copy 操作处的 src/dst、serial/范围，和其 producer 事件。观察 `twin_use` 的有效侧与相关回填、alias 的页所有权、应用 CopyResource/CopyTextureRegion 的子资源和 box。 [alias 所有权](../../crates/victory-gpu/src/host.rs#L12170) · [twin 使用](../../crates/victory-gpu/src/host.rs#L12225) · [CopyResource](../../crates/victory-gpu/src/list.rs#L1590) · [CopyTextureRegion](../../crates/victory-gpu/src/list.rs#L1862) | 已有 twin 或地址相同都不能代替实际复制。 `alias_of` 可增引用，`has_twin` 和 `twin` 可能建资源，`external::prepare_input` 会改变资源准备，本次只标注挂载点。 [twin API](../../crates/victory-gpu/src/resource.rs#L414) · [alias API](../../crates/victory-gpu/src/resource.rs#L2012) · [现有准备路径](../../crates/victory-gpu/src/external.rs#L16) |
| List 与 Queue 关联 | 在宿主已经选中列表处利用 `ListTrace::identity` 的 list ID/RecordingGeneration。同 list 以实际录制操作号相连。提交以 DIRECT Journal 批次成员及 queue identity，跨队列按真实 producer Signal、consumer Wait/value 及 Fence 代次相连。 `thin` 操作处要等对应 host 回放才能填 native list，不以 guest 指针代替。 [ListTrace](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L381) · [提交/Signal](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L508) · [thin 回放](../../crates/victory-gpu/src/list/thin.rs#L1062) · [宿主提交](../../crates/victory-gpu/src/host.rs#L10111) | `list::host_list` 可 flush held indirect，`list::external` 可改变列表行为。禁止为打点主动调用二者；亦不调用会新增 DRED/GPU marker 的 `HostList::note_op`。Timeline/DIRECT Journal 文件处于诊断主线程修改范围，保持只读，后续再接授权的关联出口。 [host_list](../../crates/victory-gpu/src/list.rs#L273) · [note_op](../../crates/victory-gpu/src/host.rs#L12650) |

**冲突结论。** 完整运行时挂载会跨 FidelityFX wrapper gating 和正在修改的 HostList、queue、capture、Timeline/DIRECT Journal。阶段二只在新文件实现不启动 title 的分析、保守归因和合成验证。运行时接入在此停下；没有通过打开 DLSS、PC FFX 或 FG 绕过门控。

## 3. 第 7 槽第一个消费者

1. 先以 dispatch 绑定槽 6 的确切宿主资源、分配代次与子资源。找到该次 FFX 的真 writer，排除同一资源上更早或覆盖后的版本。写入一个 view 或矩形只证明其覆盖范围。未知 alias、twin 或间隔覆盖会中断内容血缘。
2. 在 `draw::State::reads` 或描述符解释层记录 shader-declared 与绑定候选。录制有效 draw、dispatch、indirect 或 copy 时，在命令层记录 pipeline、实际 list/generation、视图、descriptor generation、subresource 和命令位置。静态 shader 资源指令、动态 heap 索引、predication、分支和间接执行数量分别标记；绑定或静态可访问只算候选。要把 shader 提升为 confirmed read，需有对应的分析与执行证据。提交/完成本身无法证实实际读取。GPU copy 需 exact source region 与执行证据。 [shader reads](../../crates/victory-gpu/src/draw.rs#L6439) · [Draw](../../crates/victory-gpu/src/draw.rs#L6515) · [Dispatch](../../crates/victory-gpu/src/draw.rs#L5100) · [ExecuteIndirect](../../crates/victory-gpu/src/draw.rs#L7207)
3. 用资源身份、命令位置、同队列因果顺序和跨队列 fence 边查第一个消费者。QPC 只用来缩小视窗。存在掉记录、竞争写入、较早候选或不可比较的队列事件时，输出候选或歧义，同时保留第一个已证实读操作；不能宣称它是实际第一个。
4. 沿已记录的读 → 目标写转移边跟踪到 compose、PSR/copy、swap-chain plane 和 Present。Present 的 queued、选 plane、compose/copy 录制与最终 DXGI 调用分别记录。Alpha 要区分 descriptor swizzle、可达的 shader A 读取、blend/A2C、写掩码、复制及 overwrite。宿主 compose 的 scene RGB 和 overlay Alpha 规则只证明相应分支。需要该分支与 slot 6 的因果链接。 [提交 Present](../../crates/victory-gpu/src/queue.rs#L1388) · [show_planes](../../crates/victory-gpu/src/queue.rs#L1592) · [Present/compose](../../crates/victory-gpu/src/host.rs#L17552) · [compose shader](../../crates/victory-gpu/src/compose.rs#L106)

## 4. 像素语义验证

**两层采集。** 默认只记元数据。后续若获准 GPU 采集，在相同 dispatch 窗口按已确认的资源 key、mip/slice/plane、rect 和 producer/content 版本，读取输入 producer 之后且 FFX 使用前的一小块，输出则在 verified writer 之后且首消费者/下一覆盖之前取样。读回副本落在项目外，索引用 `session/context/dispatch/resource key/command id`，带 row pitch、格式、plane、样本位置和 Copy/Fence。保留原通道与数值；对齐渲染轨迹，未闭合的 snapshot 标为未知。现有截图在 Present 附近集中采集，raw 导出有限制且 PNG 转换会重设 Alpha；不能用它证明 slot 6 原始像素。 [capture 调用与读回](../../crates/victory-gpu/src/capture.rs#L539) · [raw 条件](../../crates/victory-gpu/src/capture.rs#L637) · [PNG 颜色转换](../../crates/victory-gpu/src/capture.rs#L744)

| 项目 | 同一采样窗口要取的证据 |
| --- | --- |
| Color | tile/窗口内外、已知亮部和低亮 patch；统计原始范围，沿 producer shader、typed/sRGB view、tone-map 位置、显示/色彩空间设置验证线性、色域与 HDR/LDR。SDR 上屏或值域 [0,1] 单独不证明输入线性或原色。 |
| Depth | 背景 clear 与同视线远/近两个遮挡层的原始 depth plane；记录 clear/compare、投影和 reverse-Z flag。近值大/远值小且与 clear 一致才确认 reverse-Z，区分在非线性深度和 depth twin 中的表示。 |
| MV、Jitter | 连续帧抓静物、已知相机横/纵平移、单物体运动、遮挡边缘。对特征用 `p_prev-p_curr` 拟合原始 RG 与 FFX scale、有效输入/输出网格，检查轴方向、符号、尺度、相机项、物体项、无效值和 dilation。静止镜头取多组 jitter，对比 `jitter_prev-jitter_curr` 与残余 MV，确认 jitter 补偿发生在哪一层。 |
| Exposure | 在同一光照变化序列记录 exposure 原通道、preExposure、对应颜色与参考亮度，结合 producer 方程检验倍率及倒数/比值关系。 |
| Output Alpha | 写后原始 A 数值、首读视图 swizzle 和 shader/blend 使用；仅在后续受控的独立重放中对 Alpha 作 A/B，对比输出像素。绑定或 PNG 的 A=255 不能证明原始 A 无用途。 |

## 5. 观测开销与风险

默认关闭。未来以 context/帧窗口选择一次短样本，未选中时避免遍历描述符、资源或 Shader；命中后把固定长字段写入有界 per-thread 缓冲，离线连接跨线程数据。禁同步写日志、Flush、主动建纹理、AddRef 保活及 GPU map/readback；锁争用、看不到 generation、游标覆盖及丢记录要显式计数。独立保存 stdout/文件，避免元数据模式改变图形命令数、状态转换、Fence 值和队列唤醒。通过同设置 off/on 检查 CPU P50/P95、丢记录与提交/队列分布。元数据模式仍有分支、时钟、读取共享状态及诊断调度成本。像素采集会新增 GPU copy、staging/屏障/同步并可改变时间和复现率，必须与纯元数据模式分开标记，预算小区域和帧数，禁止用像素模式的性能外推未观测路径。

## 6. 离线实现和测试

阶段二新增标准库诊断工具 [ffx_passive_observation.py](../../scripts/ffx_passive_observation.py)。它只读归一化的 JSON 观测包并在 stdout 返回 JSON，无原生 SDK 或 GPU 依赖。它没有接到运行时，也不会自行读取现有 DIRECT Journal、旧日志、纹理或游戏文件并猜测 FFX 槽。归一化生产者须同时保留来源事件或偏移，以便复审。

| 对象 | 离线 schema v1 |
| --- | --- |
| 观测包 | `version=1`、`session`、`coverage={complete,dropped}`、`dispatches`、`events`。一个有界捕获窗口，最多 64 次 dispatch、4096 个事件、16 MiB JSON。工具对非有限 JSON 数拒绝解析，浮点特殊值应存原位型。 |
| Dispatch | `context={id,generation}`、`dispatch_id`、`entry_event`、`writer_event`（未知时为 null）、`slots`。传入的尺寸、jitter/motion scale 位型、reset、曝光、flags 等附加字段随原记录原样输出。 |
| Slot | `index`、`present`、`guest={id,generation}` 或 null、`ffx_description` 固定八个 u32、`ffx_state` u32、`host` 或 null。宿主信息包括 `key={device,serial,allocation_epoch,subresource}`、独立 `region`，建议附各 format/flags、尺寸、mip/slice/plane/sample、原生状态来源及复制证据。 `subresource` 顺序为 mip、array slice、plane。单条分析记录匹配确切子资源，范围用确切分解或保留未知；区域为半开 `[x0,y0,x1,y1]`、有证据覆盖全子资源时为 `"whole"`、未知时为 null。 |
| Event | `id`、`kind`（`dispatch/write/possible_write/bind/shader_read/copy_read/compose_read/present`）、`after`（有证据的前驱 ID 数组）、`resource`（同 key 形状）、`region`、`recording={list,generation,queue,ordinal}`、`executed`、`proof`。另附 batch、执行 occurrence、state/sync 来源、view、pipeline、channel use 和原始证据位置。执行了 Present 的事件用其可关联的上屏列表/批次，未知关联保留未知。 |
| 内容转移 | 目标 `write.source_read` 显式指向一个实际 copy/shader/compose 读，提供源与目的区域的真实变换证据。单个原生命令可产生多个归一化访问 ID；若同 resident 对象被覆盖或列表重新提交，按执行 occurrence 分配不同事件。 |

`after` 是采集端已审实的因果边。对跨队列检查 Fence identity/generation、匹配 Signal 和 Wait 的值、队列和事件出处。物理日志行序、QPC、guest queue kind、同一 ExecuteCommandLists 批次数组内的位置本身不足以证明必须先完成资源写入。DIRECT Journal 当前只覆盖主 DIRECT，COPY、外部队列和 Present 内部需要额外证据。前驱记录丢失时保留缺口并标记覆盖不全；工具拒绝悬空的前驱 ID。 [DIRECT 覆盖定义](../../crates/victory-gpu/src/diagnostics/direct.rs#L397)

输出保留整个 dispatch 和七槽，同时用 ID 指回原 `events` 中的原始状态、view、pipeline 和读写证据。 `input_producers` 逐槽列已证实的 producer（第 7 槽的 writer 单列）。`first_confirmed_read` 是有明确先后关系的已观测读中的唯一最早项；`first_actual_read` 还需覆盖完整并排除较早或不可排序的候选。捕获缺失时前者只是可复查的已观测读操作，真实首读及其内容归属仍需取证。已知不相交的区域不会误关联，同序号旧代次或未知子资源不会当作精准匹配。 `present_events` 只沿已证实内容链，在完整窗口中报实际 Present。工具不从资源名、view 或同帧尺寸推断 Alpha。

### 测试结果

运行命令（从 intel2 仓库根目录）：

```powershell
py -B -m unittest discover -s scripts -p test_ffx_passive_observation.py -v
py -B scripts/ffx_passive_observation.py 'D:\Temp\ffx-observation.json'
```

- **13 项纯 CPU 用例全部通过**。覆盖稀疏七槽及原始八词、缺少稳定身份、乱序输入、未知/不相交区域、不同 allocation epoch/子资源、竞争覆盖、未执行 writer、仅绑定、跨队列顺序未知、掉记录、显式 copy → Present 血缘、无效 schema 与依赖环。 [离线测试源码](../../scripts/test_ffx_passive_observation.py)
- CLI 用独立临时目录验证一个合成 JSON 正常输出，重复键和溢出为非有限数的两个输入均被拒绝。使用 Python 3.15.2，`-B` 禁止产生脚本字节码缓存。未启动 GTA VI、运行 GPU 测试、调用 XeSS、暂存或提交。

## 7. 等待真实 GTA VI 样本的未知项

- renderer 7 下七槽实际 presence、Host serial、typed views/planes、尺寸/矩形、实际 state 与 producer list/queue。历史候选纹理未与真实七槽关联。
- 实际色彩空间、reverse-Z 与 depth 清除、MV 编码与 dilation、jitter 补偿、曝光方向和 reset 出现条件。
- 第 7 槽的第一个证实读操作、真实最早消费者、是否及如何消费 Alpha、后续 Present 内容链与所需同步。
- 指定采样段的覆盖率、丢记录、开销、辅助队列，以及取样本身对现有设备移除/状态诊断的影响。下次游戏运行前仍需要获准完成运行时挂载并验证原 FFX 调用次数、输出路径和参数保持。

### 后续一次采集的交付清单

后续获准运行之前先做透传入口与日志落点的 CPU 验收。人工指定同一个 Series S renderer 7、原 FFX、无 FG 的窗口，滚动保留选中 dispatch **之前**的 producer 记录，窗口尾保留到下游 Present 或显式超时。运行期间的采样段覆盖静止、两轴相机运动、单物体运动与遮挡、曝光变化和 reset，优先在同一次获准运行中分窗口切换。若另获像素采集授权，再开启少量已验证资源的 ROI 读回，对照一个不读回的窗口。每窗口交付原始事件来源、归一化 JSON、工具结果、独立 raw 元数据索引、drop/gap 计数、driver/build/settings 及 InfoQueue/DRED 首错。报告中的挂载点是接入清单；当前没有可直接开启的运行时观测开关。
