# Arctory-Xe XeSS-SR 游戏内接管前接口审计

日期 2026-12-03（Asia/Shanghai） · 工作副本 `trustno1-coder__VIctory-NVIDIA-intel2` · HEAD `669ce6c6d8b12b89553e3ac62491f0521f998d35`，源码行号取含现有修改的工作树。

**当前暂不具备进入最小游戏内接管实验的条件。** A770 已通过独立 D3D12 SR 执行验证。当前缺少三类接管证据：同一真实 FFX 帧的七槽、有效像素和生产者身份，第 7 槽的第一个消费者及 Alpha 契约，以及失败录制在发布到队列前的安全隔离。既有游戏状态错误还需要同配置的 XeSS-off 对照。下一步可先做只观察 FFX 而不接管的证据采集设计，本次未启动游戏、未运行 GPU、未修改接管或诊断代码。

## 1. 证据范围

- **已实测，独立探针。** v3.0.2 归档的 `libxess.dll` 在 A770 `8086:56a0`、驱动 `32.0.101.9175` 上成功创建、初始化、执行、读回和销毁。两个档位各 23 帧，D3D12 调试层无告警和错误，23 个 Fence 均完成。此前只测了原生单线程、单 DIRECT 队列、同格式 LDR 合成输入。 [验证记录](D:/Temp/arctory-xe-xess-sr-prototype/verification.md) · [探针代码](../../crates/victory-gpu/examples/xess_sr_probe.rs#L111)
- **已确认，源码。** 当前 `DispatchUpscale` 有七槽、原始 FFX `state` 与资源描述、`jitter`、`motion_scale`、两组尺寸、`pre_exposure`、reset 和相机参数。`upscale()` 只把对象指针、状态及帧参数传给 GPU 层，丢弃 `Resource.description`。尺寸来自 dispatch，只有整对 `[0,0]` 才取 context 的 `max_output`。`first_dispatch` 只打印一次 slot presence、描述词、宽高、FFX 状态。DLSS 的 `formats()` 只打印非空宿主资源的 DXGI format 列表，空槽位置被压缩，且无资源 ID 或视图格式，不能单独重建七槽。PC FSR 可在这条日志之前处理并返回。 [FidelityFX ABI](../../crates/victory-hle/src/modules/fidelityfx.rs#L76) · [dispatch / first_dispatch / upscale](../../crates/victory-hle/src/modules/fidelityfx.rs#L352) · [宿主格式记录](../../crates/victory-gpu/src/streamline.rs#L2124)
- **已核对，现有游戏记录。** 在 `D:/vt8-side`、`D:/Temp` 和既有分析目录的可用文本记录中查找了 `the title's first upscale dispatch`、FFX context 创建、DLSS/PC FFX 成功录制等标记。未找到可为目标配置逐槽定值的原始行。最近 R3 日志显示本次历史运行把 choice 置为 6，源码把 6 定义为 title temporal，而 FidelityFX 独立路径为 7。该日志中 loader 出现及 present 格式只能说明 DLL 绑定与上屏实况。P0-E 运行配置亦记录 DLSS off、FG 关、THIN=0。历史文档记载 2026-11-26 第一帧的 near=10000、far=0.15 和 inverted-depth 标志，是历史参数证据。 [R3 日志](D:/Temp/arctory-xe-r3-20261203-073812/console-capture.log#L113) · [renderer 6/7](../../apps/victory/src/native_1440p.rs#L263) · [P0-E 配置](D:/Temp/arctory-xe-p0-e-20261202T190735267256Z/run.json#L43) · [历史深度记载](../../crates/victory-gpu/src/streamline/plan.rs#L281)
- **已观测，历史抓帧中的候选纹理。** `cap-world2` 的帧 50951，1280×720 的 `f27` 场景候选被 compute SRV 读取，也以 UAV 出现。1280×720 `f34`、`f19` 与 1×1 `f2` 有 SRV 绑定。另有 1920×1080 `f10` 多次作为 compute SRV，行 24538–24540 对应 compute `93cbd0fbe56c13e3`。这些码值分别对应 R8G8B8A8_TYPELESS、R16G16_FLOAT、R32G8X24_TYPELESS、R32G32B32A32_FLOAT、R16G16B16A16_FLOAT。捕获能证明绑定与资源描述，未提供该帧的 FFX 槽号、绑定所处的实际状态，也未证明某个绑定必被着色器采样。1×1 可以是常量纹理，f34 可以有其他用途。以下表中的候选均保留这一限制。 [场景候选与 SRV](D:/vt8-side/cap-world2/frame-50951-ops.txt#L74) · [同帧视图候选](D:/vt8-side/cap-world2/frame-50951-ops.txt#L11687) · [场景候选 UAV](D:/vt8-side/cap-world2/frame-50951-ops.txt#L20606) · [1080p 候选读取](D:/vt8-side/cap-world2/frame-50951-ops.txt#L24538) · [DXGI 格式](https://learn.microsoft.com/en-us/windows/win32/api/dxgiformat/ne-dxgiformat-dxgi_format)

## 2. 真实 FFX 输入与 XeSS 逐项映射

状态分三层记录。FFX 描述里的 `state` 属 FFX 枚举，不能把 `0x4` 当作宿主 RT。`plan::host_state` 将 FFX `0x2 / 0x4 / 0x8 / 0xc` 分别译为宿主 UAV / NPSR / PSR / 两种 SRV 状态。DLSS 传 tag 状态，PC FFX 按其 API 声明状态。底层资源实际执行态还需由 producer、prelude、barrier 和 queue fence 证据闭合。XeSS 要求输入为 `NON_PIXEL_SHADER_RESOURCE`、输出为 `UNORDERED_ACCESS`。首轮应显式进入所需状态，避免依赖隐式转换。 [状态表](../../crates/victory-gpu/src/streamline/plan.rs#L218) · [PC FFX 映射](../../crates/victory-gpu/src/streamline.rs#L1515) · [Intel 状态和同步规范](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L446-L462)

| FFX 槽或字段 | 已确认的用途和现有证据 | XeSS v3.0.2 入口与放行条件 |
| --- | --- | --- |
| 1 / `resources[0]` Color | 源码作为 SR 输入颜色，逻辑范围为 render。历史 `f27` 只是候选，实际槽的 FFX 枚举、宿主 resource/SRV 格式、色域、预曝光、有效矩形和 dispatch state 未知。 | `pColorTexture`、`inputColorBase`，线性颜色、NPSR。验证 typed 解释、线性/色域、HDR/LDR、plane/mip、单采样和实际有效区域。RGBA16F 直传只是已验探针分支。 |
| 2 / `resources[1]` Depth | 源码按 render 篇幅使用。历史 inverted flag 与 near/far 参数可见，候选 f19 是深度族资源。真实槽的 SRV/plane、采样尺寸、clear 值、实际像素顺序和状态未验证。 | `pDepthTexture`、`inputDepthBase`，与低分辨率 MV 同采样网格，NPSR。用已知遮挡物前后和清除值验证 reverse-Z，确认后启用 `INVERTED_DEPTH`。若需 depth twin 或提取，逐帧验证来源及写入完成。 |
| 3 / `resources[2]` MV | 源码按 `FFX_DISPLAY_RESOLUTION_MOTION_VECTORS` 选 render/output，根据 FFX 原始 scale 为 Streamline 另作归一化。`camera_motion_included=true`、`motion_vectors_dilated=false` 是该后端填的参数。真实 f34 槽身份、矢量方向、符号、单位、相机分量、抖动成分和是否已膨胀未验证。 | `pVelocityTexture`、`inputMotionVectorBase`，RG16F / NPSR。首选低分辨率未膨胀分支，验证 current→previous 像素位移，必要时用 `xessSetVelocityScale` 或转换 pass。只有显示分辨率且已膨胀才用 `HIGH_RES_MV`。原始 FFX scale 和经过 DLSS 归一化的 scale 不可交叉使用。 |
| 4 / `resources[3]` Exposure | 源码以 1×1 tag 传纹理；FFX Auto Exposure 创建旗标控制 DLSS 是否送纹理。同帧其他 1×1 SRV 无法确认身份；真实格式、通道、值、pre-exposure 方向和是否存在未验证。 | `exposureScale`、可选 `pExposureScaleTexture` 或 auto exposure。确认线性 LDR 后可用 1。HDR 需核对真实值及 `preExposure`，按 SDK 规则使用 exposure/preExposure 或倒数 multiplier。 |
| 5 / `resources[4]` Reactive | DLSS 可选映射为 bias-current-color hint；槽是否存在、格式、覆盖范围及 mask 值未知。 | 首轮不启用；后续仅在同 render 范围、R 通道 [0,1]、无 jitter 且含义核对后，用 `pResponsivePixelMaskTexture` 与相应 init flag。 |
| 6 / `resources[5]` Transparency / Composition | ABI 有此可选槽，PC FFX 原样传七槽，DLSS SR 跳过。真实格式、状态、内容和作用未知。 | v3.0.2 Execute 无同名槽，不能用作 output Alpha，亦不能直接与槽 5 合并。若基线质量依赖它，需有视觉对照和单独的映射设计。 |
| 7 / `resources[6]` Output | 源码确定它是 title 目标，DLSS 写其宿主资源，`output_state()` 得 UAV。历史 1080p f10 SRV 的槽身份未知。本机 FFX 原始描述状态、宿主合法状态、格式、rect 和 Alpha 未取证。 | `pOutputTexture`、`outputColorBase`。输出适配须遵守输入同格式/色彩空间、typed UAV 支持、区域尺寸及后续消费者要求。 |
| `jitter[] / motion_scale[] / reset / sizes` | 从同一 dispatch 原样取值。历史 tag 或宏名无法确认单位与时序；`dispatch.flags` 会记日志，现有 `Camera.flags` 取自 context 创建 flags。 | 用现帧有效宽高、经实测确认的 X/Y 轴 jitter（输入像素范围 ±0.5）和 `resetHistory`。对初次、切镜、resize、历史中断设定明确重置规则。用 SDK 查询目标输出的实际 min/optimal/max，验证 title 实际 render 尺寸及 base。 |

映射依据。 [FidelityFX 槽解析](../../crates/victory-hle/src/modules/fidelityfx.rs#L411) · [DLSS resource tags](../../crates/victory-gpu/src/streamline.rs#L2301) · [Streamline 相机假设](../../crates/victory-gpu/src/streamline/plan.rs#L272) · [Intel execute ABI](https://github.com/intel/xess/blob/v3.0.2/inc/xess/xess_d3d12.h#L29-L77) · [Intel MV、深度及 RPM](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L367-L432)

**取证方法，需后续单独授权。** 同一 context 代次采至少两帧连续的静止场景、已知相机 X/Y 平移、单独物体运动、前景遮挡、一次切镜。用实际 SR 槽 ID 对齐原始像素、生产 pass、矩形和 dispatch。对稳定特征比对 `p_prev - p_current`，拟合 MV 两轴符号与比例，检查相机与物体速度、无效值和边界膨胀。用固定几何在零运动情况下比较 jitter 位移与纹理中运动项，确定是否使用 `JITTERED_MV` 或自前处理移除 jitter，二者择一。核对 reversed clear、前后遮挡像素和实际 depth SRV plane 后再定标志。曝光采用同帧纹理、pre-exposure 与颜色数值核对。当前找得到 FFX 字段；缺的是与实际像素和最终调度关联的样本。 [Intel Jitter](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L265-L295) · [Intel Exposure](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L321-L358)

## 3. 输出、格式与 Alpha

- **已确认，XeSS。** 官方要求输出与输入同格式、同色彩空间，默认从纹理左上角写目标区域，Alpha 填 1.0。探针在 1280×720 RGBA16F typed UAV 上对整帧逐像素验证了这一点。历史 FFX 第 7 槽目前仅能确定逻辑角色和 DLSS 请求 UAV，仍不能判定可直接写、可复制或需要转换。历史 probe 的最佳输入尺寸也不能直接用于 1920×1080 目标。 [Intel 输出规格](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L434-L493) · [探针全像素检查](../../crates/victory-gpu/examples/xess_sr_probe.rs#L215)
- **已确认，宿主上屏边界。** `queue::show_planes → Host::present_placed` 使用 title Present 给的资源，按路径做 shader compose 或 `CopyResource` 到 back buffer。宿主两个 compose shader 都只消费 scene RGB，overlay 路径使用 premultiplied overlay Alpha，输出 Alpha 为 1。直接复制分支没有这个 shader 行为，不应假设它会改 Alpha。R3 第 1 帧报告 Present 的两个首资源为 1920×1080 与 3840×2160、皆 format 28，最终开窗口 1920×1080 format 28。在另一份旧帧记录中，1080p f10 有 compute SRV 消费。两组证据未串为同一槽、同一代次或同一帧。 [R3 Present 日志](D:/Temp/arctory-xe-r3-20261203-073812/console-capture.log#L457) · [show_planes](../../crates/victory-gpu/src/queue.rs#L1592) · [宿主 compose](../../crates/victory-gpu/src/compose.rs#L106) · [Present copy 分支](../../crates/victory-gpu/src/host.rs#L17647)
- **未知，第 7 槽路径。** 从该槽的真实 guest 对象和 host serial/subresource 出发，追首个 draw、dispatch、copy 或 Present；记录用到的视图/plane、producer 与 consumer 的 list generation、shader / descriptor slot 和 Alpha swizzle / blend / write mask。现有目标 PNG 导出有 RGB 转换和强制 Alpha（例如 RGBA8 存为 255，RGBA16F 解码只取 RGB），不能拿来证明 FFX 槽 Alpha 恒定或无消费者。要用同槽原始数据和原 pipeline 使用证据。 [现有 dump 编码](../../crates/victory-gpu/src/capture.rs#L637) · [RGB 转换](../../crates/victory-gpu/src/capture.rs#L744)
- **兼容性结论。** 只有 input 与 slot 7 的实际 typed 解释、色彩空间、采样、区域以及 UAV 能力兼容，并证明每个相关消费者可接受 Alpha 1，才可考虑直写。若仅资源格式族和尺寸/区域兼容，可由私有 XeSS 输出复制到最终资源。Copy 不做色域、sRGB、数值范围或 Alpha 转换。输出真正需要独立 Alpha 时，必须以已验证的本帧 Alpha 来源做复原/合成，并保持其它子资源及矩形外内容。缺少该来源则拒绝该配置。原输出的内容、alias 和状态标记应在选择的唯一路径实际录制并成功发布后与宿主账本一致。

## 4. CommandList、Queue、Fence 与生命周期

**已确认的录制和提交边界。** Guest `DispatchUpscale.list` 是兼容层对象。已有 `list::external` 在完整录制模式使用当前打开的 `HostList.list`，在 thin 模式写入操作流，由 `victory-list-*` 线程回放到对应宿主列表。闭包执行和 API 返回、guest Close、实际队列发布、GPU 完成是四个独立时点。guest 队列还可能 hold、cut、detach 或由后台提交线推进。原 `Host::make_list` 创建 DIRECT 宿主列表。带可选副队列／copy 的路径应按实际宿主执行事件识别拓扑，guest queue kind 和线程名字不能证明物理执行顺序。 [外部记录](../../crates/victory-gpu/src/list.rs#L208) · [thin worker](../../crates/victory-gpu/src/list/thin.rs#L491) · [thin 回放](../../crates/victory-gpu/src/list/thin.rs#L1062) · [切分和 detach](../../crates/victory-gpu/src/list.rs#L521) · [队列执行](../../crates/victory-gpu/src/queue.rs#L788) · [宿主 DIRECT list](../../crates/victory-gpu/src/host.rs#L8311) · [副队列规划](../../crates/victory-gpu/src/host.rs#L10756)

下图描述未来最小实验所需的因果链。P、X、W、C 可以是同一宿主列表中的位置，也可以是经过审计的独立列表。存在录制失败隔离要求时，X 必须能在发布前独立舍弃，或有等价的、经验证的重录机制。

```mermaid
sequenceDiagram
    participant T as Title HLE
    participant R as 宿主录制与状态账
    participant X as XeSS Context 所属线程
    participant Q as 实际 GPU 队列
    participant F as Fence 与回收
    T->>R: FFX dispatch 捕获身份、矩形和原始参数
    R->>R: P 完成输入准备及 producer 状态登记
    R->>X: 将独占的开放候选列表交给 Context owner
    X-->>R: XeSS Execute 录制结果，候选尚未发布
    alt 候选有效并可关闭
        R->>R: X 保留，W 复制或合入第 7 槽
    else 候选失败且已证实可隔离
        R->>R: 丢弃 X，选择同位置已验证的回退 W
    end
    R->>Q: 按依赖发布 prelude、P、X可选、W、C
    Note over Q: Producer 到 NPSR，输出 UAV，消费者前转换
    Q->>Q: 跨队列时生产队列 Signal，消费队列 Wait
    Q->>F: 最后使用者提交后的 Signal
    F-->>R: 确认完成，再归还资源、描述符和 allocator
    F-->>X: 停止新工作并排空后，在 owner 上销毁
```

- **Execute 前。** `prepare_input` 覆盖 alias、title 上传、twin 准备；`host_texture → ensure_state → HostList::transition` 处理合法状态、首用 prelude 与同列表后续 barrier。首用 transition 仅登记首末状态，实际 prelude 在 `Host::submit` 按列表加入。twin 具有独立有效侧和同步，动态索引的一部分使用不由 twin 路径感知。应逐槽记录最终被 XeSS 读到的对象、subresource、prelude 与输入 producer。维护真实资源状态，验证 copy/alias 移交和深度 plane；不能以 FFX 声明或 `GetDesc.Flags` 推定此时已进入 NPSR。 [宿主资源准备](../../crates/victory-gpu/src/external.rs#L16) · [ensure_state](../../crates/victory-gpu/src/list.rs#L1407) · [首用与 alias barrier](../../crates/victory-gpu/src/host.rs#L12142) · [深度 twin](../../crates/victory-gpu/src/host.rs#L12225) · [prelude 提交顺序](../../crates/victory-gpu/src/host.rs#L10874)
- **Execute 后。** 输出 UAV 到 SRV、COPY_SOURCE 等的转换由宿主记录到实际消费路径。若相邻访问仍为 UAV 且有依赖，使用合适的 UAV barrier；保留并恢复 title 的 root、heap、PSO 与 render state。当前 `draw::State::replay` 为下一 draw/dispatch 恢复绑定所需状态，仍要验证切分点的 render pass、predication、queries、split barrier 和其他未闭合命令成对关系。共享资源跨队列必须由正确的 producer fence 与等待保证队列间顺序，并按队列类型校验状态交接；屏障和 CPU 记录先后不代替 GPU 等待。 [State::replay](../../crates/victory-gpu/src/draw.rs#L2433) · [Microsoft 屏障](https://learn.microsoft.com/en-us/windows/win32/direct3d12/using-resource-barriers-to-synchronize-resource-states-in-direct3d-12) · [Microsoft 队列同步](https://learn.microsoft.com/en-us/windows/win32/direct3d12/executing-and-synchronizing-command-lists)
- **所有权与释放。** 每个 SR 流的 `CreateContext / Init / Execute / Destroy` 都归同一 owner，并以 context 代次核对实际 GPU 执行顺序。首轮约束完整串行录制、原生 DIRECT、同一 SR 队列。单个 mutex 可以序列化调用，无法保证同 owner thread 或 history 依赖的实际提交先后。为本列表持有输入、slot 7、私有 UAV/转换目标、上传、描述符、临时 heaps、allocator、Context 与 DLL。用最后使用队列与 `fence/value` 证实完成再归还；已关闭未提交、已排队、已提交未完成三者要分别跟踪。Resize、丢帧、取消、跨上下文切换时停接新工作，处理待发布列表、等待已提交工作并在 owner 上重置或销毁。SDK 可管理内部 descriptor heap；如果用外部可见 heap，偏移以字节计并按 in-flight 使用划分。现有 `finish_submitted()` 等已提交，不足以证明未发布列表不会再引用旧代次。 [HostList 保活](../../crates/victory-gpu/src/host.rs#L13347) · [列表回收](../../crates/victory-gpu/src/list.rs#L464) · [finish_submitted](../../crates/victory-gpu/src/external.rs#L46) · [Intel 线程约束](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L239-L245) · [描述符与重初始化](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L598-L609) · [Intel 销毁要求](https://github.com/intel/xess/blob/v3.0.2/inc/xess/xess.h#L291-L297)
- **现有同步证据能力。** 同步主队列 `ExecuteCommandLists → Signal → wait_host_fence` 与延后提交后 Signal 分支可独立观测。当前的 DIRECT Journal 已提供 list identity/generation、批次、Signal/Wait/完成事件。为 FFX 元数据及第一个 shader consumer 携带同一帧/context/list 标识，并补齐实际跨队列事件与 DRED。现有 journal 能复核主队列顺序，仍缺 SR 槽内容和具体消费者，也不能单凭 `ExecuteCommandLists` 返回或 Present 证明 GPU 完成。 [同步提交](../../crates/victory-gpu/src/host.rs#L11132) · [延后 Signal](../../crates/victory-gpu/src/host.rs#L11079) · [DIRECT Journal](../../crates/victory-gpu/src/diagnostics/direct_host.rs#L508) · [诊断第二轮记录](frame-timeline-sprint-2.md#L73)

## 5. 失败回退与录制隔离

现有返回值不能充作新后端的提交凭据。`list::external` 的布尔值表示安排了外部工作。完整模式也会丢掉闭包结果，只用它决定是否 replay；thin 模式可能晚执行或被取消。`Taken::Dlss → OK` 因此可能早于 SDK 的实际成功。`evaluate` 晚失败时只记日志，保留旧输出。PC FFX 的 `record_host_upscale` 在调用厂商后即使失败也要求 replay，因为 SDK 可能改了绑定。这些是当前实现语义。引用的 Intel 契约说明 Execute 向应用列表录制，未给出失败时列表或 Context 的原子回滚保证。因此应把失败后可能已有命令、绑定、状态账或 CPU history 变动视为设计输入。 [外部工作返回值](../../crates/victory-gpu/src/list.rs#L219) · [DLSS 晚失败](../../crates/victory-gpu/src/streamline.rs#L2045) · [PC FFX 绑定处理](../../crates/victory-gpu/src/streamline.rs#L1546) · [Intel Execute 契约](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L814-L826)

| 阶段 | 安全处理与验收 |
| --- | --- |
| DLL、CreateContext、Init、预检失败 | 在 title 模式选择或本帧写入前保留已验证的原 FFX。context 必须支持本帧原 render/output。现有 DLSS 为避开 shipping 限制可能创建钳制 context，不能在这个 context 上以原大尺寸盲目回退。记录 SDK 结果、初始化阶段、适配器和尺寸；旧驱动 advisory 与实际失败分别处理。 |
| Execute 未被调用且没有改写当前列表 | 选择一次原 FFX。若已经做过通用上传/过渡，先证明它们仍与 FFX 要求以及 host tracker 一致。临时失败、参数失败或设备错误要保留各自原因。 |
| Execute 或 Close 失败，候选完全私有且未发布 | 不发送候选 native list，也不发布其资源状态和 `output_written`。同时核验 allocator 没有其他在途用途，解除引用，处理候选 Context 内部可能提前推进的 history。经历不明确的失败时，退役该 context 代次，等它此前的工作完成再按官方方式重建。只有 prefix/suffix、状态和 FFX context 保持可用时才在原位置选另一条输出路径。 |
| Execute 已录到混合 title 列表、状态泄漏，或已发布 | 无法移除单条 D3D12 命令。全列表 Reset 会丢失此前绘制、依赖和记录状态，已发布后不能撤回。私有输出只隔离内容，不阻止非法命令、描述符破坏或状态账污染。不能补录原 FFX 作为通用回退。只有完整等价重录机制或未发布的可弃列表经验证后才开放接管。 |
| Device Removed、Signal 失败、Fence 完成未知 | 停止新录制和提交，走宿主故障路径，记录 HRESULT、首次 InfoQueue 错误、DRED、GPU/queue/list/context 代次和 fence。 `u64::MAX` 表示设备移除而非已完成。对设备丢失不发送原 FFX，也不继续等待失效 fence。是否恢复取决于整个宿主 Device/Queue/Context 的重建策略。 |

**建议的实现边界，尚未实现。** 首选评估同一 DIRECT 队列上可丢弃的 SR 候选列表加私有输出，必要时在可切边界把原录制分成 prefix / suffix。由原宿主调度把候选插在 producer 与消费者之间，独立创建列表本身不会建立依赖。候选成功 Close 后才可发布，并且 publish 的决定必须和 post-copy/convert、tracker 更新及 fallback 的选择一致。若失败，候选和其状态变化均未进入宿主账本，fallback W 只能在真实 context 及输入有效时录制。已有 `list::cut` 是为 console memory wait 设计的前例，按原规则重构 downstream state，不能视为随意切开任意 FFX 调用的现成保证。首轮采用可同步返回录制决定的路径，避免把 guest 借用的 description 指针在 thin worker 上事后用于原 dispatch。 [context 钳制与回退](../../crates/victory-hle/src/modules/fidelityfx.rs#L242) · [已有回退分支](../../crates/victory-hle/src/modules/fidelityfx.rs#L375) · [现有 cut 限制](../../crates/victory-gpu/src/list.rs#L521) · [Fence 设备移除规则](../../crates/victory-gpu/src/host.rs#L6979) · [DRED 取证](../../crates/victory-gpu/src/host.rs#L11277)

## 6. 版本、XMX 与性能证据

**版本实测。** 官方归档标签 `v3.0.2`、DLL 文件版本 `2.0.2.68`、`xessGetVersion=2.0.2` 是不同层级。探针在 DLL BLAKE3 核验后加载指定绝对路径，针对 A770 的 DXGI UMD `32.0.101.9175` 运行。`xessIsOptimalDriver=0` 与 46 帧通过支持此组合的 SR 功能兼容性。两档在 Init 后 `xessGetIntelXeFXVersion` 成功返回 `0.0.0`。官方头文件在非 Intel 平台用此值，当前日志却已通过 LUID/PCI ID 确认 A770，因此本记录没有确认实际选中的 XeFX 实现。Intel dispatcher 可选随包、随驱动或跨厂商实现。可能存在跨厂商实现被选中，也可能是此版包和驱动的报告行为；需要厂商选路日志或硬件证据。不能据此断定驱动不支持 XeSS、已走 DP4a 或已走 XMX。 [Quality 原始日志](D:/Temp/arctory-xe-xess-sr-prototype/a770-quality-debug.log#L1) · [SDK 版本查询](https://github.com/intel/xess/blob/v3.0.2/inc/xess/xess.h#L205-L224) · [Intel dispatcher 说明](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L102-L128)

**XMX 确认方案。**

1. 在后续独立探针中固定相同 DLL 摘要、驱动和 LUID，增加 CreateContext 前的进程模块基线、创建后的 SDK 回调记录、Init 前后 XeFX 返回码/四字段与模块变化。Intel 官方确认的后端诊断才可作为路径证据。模块可见性和 callback 无消息都只作辅助。
2. 在独立 workload 中为 SR 区间加 GPU 标记。用支持 A770 和该驱动的 Intel 性能采集工具查询当前可用硬件计数器，确认是否存在可归因矩阵/XMX 活动的计数器。用同适配器、同输入和同队列，有/无 XeSS Execute 交替测量，另用已知 XMX 工作负载做计数器正对照。要求 XMX 活动随 XeSS 标记区间出现，并排除其他进程 GPU 工作。若只能观测 EU 活跃、时间或通用 Compute 工作量，维持未确认；XeSS Inspector 或 SDK profiling 可以辅助定位 pass，不单独证明硬件选路。 [A770 XMX 规格](https://www.intel.com/content/www/us/en/products/sku/229151/intel-arc-a770-graphics-16gb/specifications.html) · [Intel GPA](https://www.intel.com/content/www/us/en/developer/tools/graphics-performance-analyzers/overview.html) · [Intel Metrics Discovery](https://github.com/intel/metrics-discovery) · [XeSS Inspector](https://github.com/GameTechDev/XeSSInspector)
3. 若工具未暴露可归因指标，保留 `unconfirmed`，用 Intel 官方支持认可的运行时诊断或对应硬件捕获补证。XMX 未确认不阻塞接口正确性审计，属于性能或加速路径承诺之前的验证项。

**耗时和资源占用。** 现有探针日志仅有逐帧 Fence、读回字节和结果，未采集 GPU 时间戳、init CPU 耗时或显存峰值。不能从命令输出速度或外部文件时间估算 SR 时延。RGBA16F+RG16F+R32_FLOAT 输入每像素 16 字节，RGBA16F 输出每像素 8 字节。四张资源的**逻辑 texel 大小**为 Ultra Quality 13,931,520 B（13.29 MiB）、Quality 12,481,152 B（11.90 MiB），其中输出每帧 7,372,800 B。另有上传缓冲及一份输出 readback。行对齐、资源分配粒度、descriptor heap、SDK 内部 storage/history 和驱动常驻量均需另测。探针逐帧新建 staging 且同步读回，测得的端到端耗时若有，也会含这部分成本。 [探针录制、读回与输出](../../crates/victory-gpu/examples/xess_sr_probe.rs#L111) · [探针 fence](../../crates/victory-gpu/examples/xess_sr/gpu.rs#L174)

后续同配置分别测冷启动 `CreateContext/Init` CPU 时间、预热后的 SR GPU p50/p95、输入转换和输出合成 GPU 时间、排队与 fence 等待，按 queue timestamp frequency 换算。用 `GetResourceAllocationInfo` 核算自有资源和 `xessGetProperties` 查 SDK 公布的临时资源需求，配合 `IDXGIAdapter3::QueryVideoMemoryInfo` 记录 local/nonlocal 使用量与 budget 的峰值和差值。可选 SDK profiling 辅助分 pass，诊断与性能数据分别采，性能采样排除逐帧读回、Debug Layer 和 dump 开销。未来 title 对照使用相同场景、尺寸、设置和队列配置，分别量化颜色转换、同步与 SR 成本。 [Microsoft GPU timing](https://learn.microsoft.com/en-us/windows/win32/direct3d12/timing) · [DXGI 显存信息](https://learn.microsoft.com/en-us/windows/win32/api/dxgi1_4/nf-dxgi1_4-idxgiadapter3-queryvideomemoryinfo) · [XeSS profiling API](https://github.com/intel/xess/blob/v3.0.2/inc/xess/xess_debug.h#L151-L167)

## 7. 最小接管前验收与阻塞项

| 验收门槛 | 当前结论 |
| --- | --- |
| A770 原生 SDK 启动与执行 | **已通过。** 对已验证 v3.0.2/32.0.101.9175 组合保留两个质量档原始日志。 |
| 真实 FFX 接口与内容 | **阻塞。** 在目标 Series S、无 FG 的固定输出上取实际 renderer 7。取得同一帧的七槽角色、原始 FFX state/description、对应 host resource serial 与视图/子资源、有效矩形。用运动、深度、jitter、曝光的对照样本确认适配方案。第一档仅在 SDK 查询的实际尺寸范围容纳 title 输入、并且备选 FFX context 未钳制时启用。 |
| 输出第一消费者与 Alpha | **阻塞。** 从第 7 槽串到首个 draw、dispatch 或 copy，再到实际 Present；验证格式、坐标、Alpha 及回写边界，选定直写或明确的独立转换输出。 |
| 同线程录制、上下游顺序与保活 | **阻塞。** 用 list/queue/context 代次和 fence 实证 SR 插入点位于 producer 后、consumer 前；覆盖未提交取消、重复或丢失的列表、resize、跨队列 copy、重用和安全销毁。独立原型的单列表结果不能覆盖游戏的多列表。 |
| 故障注入与回退 | **阻塞。** 用合成或离线记录重放验证在录制前拒绝、录制了部分命令再失败、Close 失败、候选取消及 device removal。要求失败候选从未发布，宿主状态账一致；要么产出同帧有效的 FFX 输出，要么按确定的故障路径停止。 |
| XeSS-off 稳定对照 | **阻塞。** 同驱动和相同 render/queue 配置建立原 FFX 的稳定采样段。历史记录出现 `0x887A0006`，RUN82 记录 ID 538 的 COPY_DEST 被绑定为 compute SRV。RUN83 未建立此状态错误与 device removal 的因果。接管验证要求对 SR 相关资源无新增状态错误，追到第一条告警、首次受影响的资源/list/fence 与 DRED。 [P0-E 设备丢失日志](D:/Temp/arctory-xe-p0-e-20261202T190735267256Z/data/7952987A/crashes.log#L327) · [RUN82](D:/GTA6/GTA6.Xbox.v1.0.2.1-CYBERLEEK/_analysis/RETURNS/RUN82_资源状态错误收敛.md#L15) · [RUN83](D:/GTA6/GTA6.Xbox.v1.0.2.1-CYBERLEEK/_analysis/RETURNS/RUN83_资源状态追踪统一设计.md#L104) |

本次只新增该报告。初始检查识别到 host、card_steps、queue、timeline 和现有诊断文档的工作树修改，以及独立原型的未跟踪文件。读取这些路径用于取证，写入使用新报告路径且禁止覆盖。未构建、运行游戏、执行 GPU 实验、暂存或提交。
