//! The F1 menu follows the Windows display language. Keep English as the
//! fallback and use the same setting names and values in either language.

use std::borrow::Cow;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Locale {
    English,
    Chinese,
}

impl Locale {
    pub(super) fn system() -> Self {
        // SAFETY: Windows returns the current user's display language by value.
        Self::from_language(unsafe { windows::Win32::Globalization::GetUserDefaultUILanguage() })
    }

    pub(super) fn from_language(id: u16) -> Self {
        // The low ten bits identify the language across regions and scripts.
        if id & 0x03ff == 0x04 { Self::Chinese } else { Self::English }
    }

    pub(super) fn cell(self, (width, height): (u32, u32)) -> (u32, u32) {
        match self {
            Self::English => super::CELL,
            Self::Chinese => {
                let scale = (height / 540).max(1);
                (
                    ((width / scale).saturating_sub(2 * super::RIM) / super::COLUMNS).clamp(super::CELL.0, 7),
                    ((height / scale).saturating_sub(2 * super::RIM) / super::LINES).clamp(super::CELL.1, 16),
                )
            }
        }
    }

    pub(super) fn text(self, english: &str) -> &str {
        if self == Self::English {
            return english;
        }
        match english {
            "SETTINGS       F1/ESC OR L3+R3 OR B/CIRCLE CLOSES" => "设置   F1/ESC、L3+R3 或 B/圆圈关闭",
            "SETTINGS       F1/ESC OR B/CIRCLE CLOSES" => "设置   F1/ESC 或 B/圆圈关闭",
            "SETTINGS                       F1 OR ESC CLOSES" => "设置   F1 或 ESC 关闭",
            "D-PAD/ARROWS PICK OR CHANGE   A/CROSS OR ENTER SELECTS" => "方向键选择或调整   A/叉键或回车确认",
            "UP/DOWN PICK  LEFT/RIGHT CHANGE  ENTER DOES IT" => "上下选择   左右调整   回车确认",
            "* = CHANGED: APPLIES AT THE NEXT START UNLESS LIVE" => "* 表示已修改。除实时选项外，下次启动生效。",
            "WHAT LIMITS FPS (F2)" => "帧率瓶颈提示 (F2)",
            "FRAME GENERATION" => "帧生成",
            "FRAME GEN TYPE" => "帧生成类型",
            "FRAME GEN PAUSED IN MOVIES" => "过场暂停帧生成",
            "MFG UNLOCKER (MOD, RTX 20/30)" => "MFG 解锁 (RTX 20/30)",
            "FORCE 3X ON RTX 40 (MOD)" => "RTX 40 强制三倍帧生成",
            "FRAME RATE CAP" => "帧率上限",
            "FPS AT THE TOP" => "顶部显示帧率",
            "STATS PANEL (F3)" => "性能面板 (F3)",
            "FULLSCREEN (NO BORDER)" => "无边框全屏",
            "CONTROLS" => "操作方式",
            "MOUSE CAPTURE" => "锁定鼠标",
            "MOUSE AND KEYBOARD" => "键盘和鼠标",
            "KEY BINDINGS" => "按键绑定",
            "VEHICLE AUTO-CENTER" => "驾驶镜头自动回正",
            "ENGLISH KEYBOARD" => "游戏内使用英文键盘",
            "GPU" => "显卡",
            "CONSOLE" => "主机模式",
            "SERIES X PICTURE" => "Series X 渲染分辨率",
            "SERIES S PICTURE" => "Series S 渲染分辨率",
            "DLSS MODEL" => "DLSS 模型",
            "LIGHT ESTIMATE" => "估算光照",
            "GRAY SHADOW LIFT" => "提亮灰暗阴影",
            "NEUTRAL PROBE LIGHT" => "中性探针光照",
            "REFLECTION ESTIMATE" => "估算反射",
            "FOG CAP" => "雾效亮度上限",
            "RAY TRACING" => "光线追踪",
            "HARDWARE RAY TRACING" => "硬件光线追踪",
            "WATER LIGHT" => "水体光照",
            "FACE RELOCATION AND HEAT HAZE" => "面部重定位与热浪",
            "EARLY DEPTH TEST" => "提前深度测试",
            "SKIP BIG COPY-BACKS" => "跳过大型缓冲回读",
            "SOFT VIEWS (NO CUT FREEZES)" => "软件视图 (减少转场卡死)",
            "TEXTURE NO WAIT" => "纹理异步加载",
            "REPAINTED TEXTURES" => "重绘纹理检查频率",
            "RELAY (SPEED, TRIANGLES)" => "中继提交",
            "CARD STEPS" => "GPU 执行阶段",
            "CONSTANTS AFTER PLACED COPIES" => "放置拷贝后读取常量",
            "NARROW GPU BARRIERS" => "缩小 GPU 屏障范围",
            "INDIRECT BATCH" => "间接绘制合批",
            "CARD COMPARES FROM (KB)" => "GPU 比较阈值 (KB)",
            "CONSTANTS HEAP IN PLACE" => "常量堆驻留显存",
            "THIN LISTS" => "精简命令列表",
            "JOIN PARTS" => "合并命令分段",
            "ASYNC SUBMIT (FRAME GEN WITHOUT THIN)" => "异步提交 (帧生成)",
            "ON" => "开",
            "OFF" => "关",
            "LIVE" => "实时",
            "LOCKED" => "锁定",
            "TEMPORARILY LOCKED IN THE F1 MENU." => "此项暂时锁定，无法在 F1 菜单中修改。",
            "QUALITY" => "质量",
            "BALANCED" => "平衡",
            "PERFORMANCE" => "性能",
            "ULTRA PERFORMANCE" => "极致性能",
            "DLAA (NATIVE)" => "DLAA (原生)",
            "6X (MOST)" => "6 倍 (最高)",
            "FSR 3 (OLDER CARDS)" => "FSR 3 (旧显卡)",
            "FSR 4 (EXPERIMENTAL)" => "FSR 4 (实验)",
            "30 (THE GAME)" => "30 (游戏默认)",
            "NONE" => "无",
            "AUTO" => "自动",
            "KEYBOARD" => "键盘",
            "GAMEPAD" => "手柄",
            "DUALSENSE (NATIVE)" => "DualSense (原生)",
            "ENTER OPENS" => "回车打开",
            "SERIES S (FASTER)" => "Series S (更快)",
            "1080P TO 1440P" => "1080p 升至 1440p",
            "1280X720 (THE GAME)" => "1280x720 (游戏默认)",
            "640X360 (FASTEST)" => "640x360 (最快)",
            "DEFAULT" => "默认",
            "AUTO (BY MODE)" => "按模式自动选择",
            "0% (OFF)" => "0% (关)",
            "100% (MAX)" => "100% (最大)",
            "LEFT OUT" => "跳过",
            "RUN (SLOWER, SMEARS)" => "启用 (较慢，可能拖影)",
            "EVERY FRAME" => "每帧",
            "EVERY 4 FRAMES" => "每 4 帧",
            "0 OFF" => "0 (关)",
            "1 (OFF)" => "1 (关)",
            "NOT SET" => "未设置",
            "PRELOAD SHADERS (RESTARTS THE GAME)" => "预编译着色器 (重启游戏)",
            "CLEAR SHADER CACHE (RESTARTS THE GAME)" => "清理着色器缓存 (重启游戏)",
            "RESET ALL TO PLAY DEFAULTS" => "恢复启动器默认设置",
            "EXPORT SAVE (TO SAVES IN THE GAME FOLDER)" => "导出存档到游戏目录的 Saves",
            "IMPORT SAVE (PICK FROM SAVES)" => "从 Saves 导入存档",
            "CLOSE" => "关闭菜单",
            "SAVE AND CLOSE GAME" => "保存设置并退出游戏",
            "SAVE AND RESTART NOW" => "保存设置并重启游戏",
            "SAVE FOR NEXT START" => "保存设置，下次启动生效",
            "KEY BINDINGS                      ESC GOES BACK" => "按键绑定   ESC 返回",
            "UP/DOWN PICK  ENTER, THEN A KEY OR MOUSE BUTTON" => "上下选择   按回车，再按键盘或鼠标按键",
            "IMPORT SAVE                       ESC GOES BACK" => "导入存档   ESC 返回",
            "IMPORT SAVE                 ESC OR B/CIRCLE GOES BACK" => "导入存档   ESC 或 B/圆圈返回",
            "UP/DOWN PICK  ENTER TWICE IMPORTS IT" => "上下选择   按两次回车导入",
            "UP/DOWN PICK   ENTER OR A/CROSS TWICE TO IMPORT" => "上下选择   按两次回车或 A/叉键导入",
            "  NONE YET: PUT A SAVE ZIP INTO SAVES IN THE GAME FOLDER" => "  暂无存档，请将 ZIP 放入游戏目录的 Saves",
            "BACK TO THE SETTINGS" => "返回设置",
            "MOVE FORWARD" => "向前移动",
            "MOVE BACK" => "向后移动",
            "MOVE LEFT" => "向左移动",
            "MOVE RIGHT" => "向右移动",
            "RT (SHOOT, ACCELERATE)" => "RT (射击、加速)",
            "LT (AIM, BRAKE)" => "LT (瞄准、刹车)",
            "A (CONFIRM)" => "A (确认)",
            "B (BACK)" => "B (返回)",
            "Y (CAR IN OR OUT)" => "Y (上车或下车)",
            "LEFT STICK CLICK" => "按下左摇杆",
            "RIGHT STICK CLICK" => "按下右摇杆",
            "MENU" => "菜单键",
            "VIEW" => "视图键",
            "D-PAD UP" => "方向键上",
            "D-PAD DOWN" => "方向键下",
            "D-PAD LEFT" => "方向键左",
            "D-PAD RIGHT" => "方向键右",
            "MOUSE SENSITIVITY" => "鼠标灵敏度",
            "ENTER AGAIN: SAVE, CLOSE THE GAME AND CLEAR SHADERS" => "再按回车，保存设置、退出并清理着色器缓存。",
            "ENTER AGAIN: SAVE, CLOSE THE GAME AND PRELOAD" => "再按回车，保存设置、退出并预编译着色器。",
            "ENTER AGAIN: IMPORT IT AND RESTART THE GAME" => "再按回车，导入存档并重启游戏。",
            "TURN ON MOUSE AND KEYBOARD AND RESTART FIRST" => "请先启用键盘和鼠标，然后重启游戏。",
            "NOT CHANGED: THE GAME WINDOW WAS NOT IN FRONT" => "游戏窗口不在前台，按键绑定未更改。",
            "RESTART REQUIRED TO ENABLE FRAME GENERATION" => "启用帧生成需要重启游戏。",
            "NO FOLDER FOR THE SETTINGS FILE" => "找不到设置文件的保存目录。",
            "SAVED. APPLIES AT THE NEXT START" => "已保存，下次启动生效。",
            "SAVED. APPLIES WHEN VICTORY.EXE STARTS THE GAME" => "已保存，由 Victory.exe 启动游戏时生效。",
            "COULD NOT SAVE THE SETTINGS FILE" => "无法保存设置文件。",
            "SAVED. START THE LAUNCHER AGAIN YOURSELF" => "已保存，请手动重新启动启动器。",
            "SAVED, BUT THE RESTART FAILED" => "已保存，但重启失败。",
            "SAVED. ON NOW" => "已保存，现已生效。",
            "WARMED UP, BUT THE MARK WOULD NOT WRITE: THIS RUN GOES ON" => "预热完成，但无法保存标记。本次继续运行。",
            "SAVE FOLDERS NOT KNOWN IN THIS START" => "本次启动未找到存档目录。",
            "NOTHING TO EXPORT: THE GAME HAS NOT SAVED YET" => "游戏尚未保存，目前没有存档可导出。",
            "EXPORT FAILED: THE GAME FOLDER CANNOT BE WRITTEN" => "导出失败，无法写入游戏目录。",
            "NO SAVE TO IMPORT: PUT ONE IN SAVES FIRST" => "没有可导入的存档，请先放入 Saves。",
            "IMPORT FAILED: NO SAVE IN THAT ZIP" => "导入失败，ZIP 内没有存档。",
            "IMPORT FAILED: THAT ZIP IS DAMAGED OR NOT A SAVE" => "导入失败，ZIP 已损坏或内容不是存档。",
            "IMPORTED, BUT THE RESTART FAILED: CLOSE THE GAME NOW" => "存档已准备就绪，自动重启失败，请关闭游戏。",
            "COULD NOT RESET THE SETTINGS FILE" => "无法重置设置文件。",
            "RESET. PLAY DEFAULTS AT THE NEXT START" => "已重置，下次启动采用默认设置。",
            "COULD NOT SAVE BINDINGS.INI" => "无法保存 bindings.ini。",
            _ => english,
        }
    }

    pub(super) fn note(self, english: &str) -> Cow<'_, str> {
        if self == Self::Chinese {
            if let Some(label) = english.strip_prefix("PRESS A KEY OR MOUSE BUTTON: ") {
                return format!("按键盘或鼠标按键绑定: {}", self.text(label)).into();
            }
            if let Some(name) = english.strip_prefix("EXPORTED TO SAVES: ") {
                return format!("已导出到 Saves: {name}").into();
            }
            if let Some(count) = english.strip_suffix(" IN SAVES") {
                return format!("Saves 中有 {count} 个存档").into();
            }
            if let Some((label, value)) = english.split_once(": ")
                && self.text(label) != label
            {
                return format!("{}: {value}", self.text(label)).into();
            }
        }
        self.text(english).into()
    }

    pub(super) fn help(self, english: [&'static str; 3]) -> [&'static str; 3] {
        if self == Self::English {
            return english;
        }
        let (first, second, third) = match english[0] {
            "TEMPORARILY LOCKED IN THE F1 MENU." => ("此项暂时锁定，无法在 F1 菜单中修改。", "", ""),
            "A LINE AT THE TOP SAYS WHAT HOLDS THE FRAME RATE BACK" => ("屏幕顶部显示帧率瓶颈与建议。", "游戏中可按 F2 开关。", ""),
            "NVIDIA DLSS: THE GAME DRAWS A SMALLER PICTURE AND DLSS" => ("以较低分辨率渲染，再使用 NVIDIA DLSS 放大。", "质量模式画质较好，性能模式较快。需要 RTX 显卡。", ""),
            "ADDS FRAMES MADE BETWEEN THE GAME FRAMES: SMOOTHER" => ("在游戏帧之间插入生成帧，使动作更流畅。", "会略微增加输入延迟。2 倍显示双倍帧数。", "3 倍或更高需要 RTX 50 系列或模组。"),
            "WHICH FRAME GENERATION: DLSS ON RTX 40 AND LATER, OR" => ("选择帧生成后端。自动模式按显卡选用。", "RTX 40 及以上可用 DLSS，旧卡可用 FSR 3 双倍帧。", ""),
            "ON: FRAME GENERATION PAUSES WHILE THE GAME PLAYS A MOVIE." => ("播放过场视频时暂停帧生成。", "游戏可能频繁处理视频，开启后帧生成可能一直暂停。", ""),
            "THE MOST FRAMES A SECOND SHOWN. 30 IS WHAT THE GAME RUNS" => ("限制每秒显示的帧数。主机默认 30 帧。", "限帧能让帧时间更均匀，并降低显卡负载。", ""),
            "THE LINE AT THE TOP OF THE SCREEN WITH THE FRAME RATE" => ("在屏幕顶部显示帧率和每帧耗时。", "", ""),
            "A PANEL OF NUMBERS: FRAME TIMES, CARD AND MEMORY USE," => ("显示帧时间、显卡与内存用量，以及等待和跳过的工作。", "游戏中可按 F3 开关。", ""),
            "ON: THE GAME FILLS THE SCREEN IN A WINDOW WITH NO BORDER." => ("开启时使用无边框全屏。关闭后可移动和缩放窗口。", "", ""),
            "AUTO: CONTROLLER PROMPTS, KEYBOARD ONES WHEN MOUSE AND" => ("自动：开启键鼠时显示键盘提示，否则显示手柄提示。", "手柄或 DualSense：仅使用手柄。", "键盘：始终向游戏提供键盘和鼠标。"),
            "ON: THE MOUSE STAYS IN THE GAME WINDOW AND ITS POINTER" => ("开启时鼠标留在游戏窗口内，游玩时隐藏指针。", "关闭后指针可自由移动。", ""),
            "ON: PLAY WITH A KEYBOARD AND MOUSE (THE KEYS ARE IN KEY" => ("启用键盘和鼠标，可在按键绑定中调整操作。", "关闭时使用手柄，并显示手柄提示。", ""),
            "ENTER OPENS THE LIST OF ACTIONS AND THEIR KEYS, TO PUT" => ("按回车打开按键列表，可重新绑定键盘或鼠标按键。", "需要先启用键盘和鼠标。", ""),
            "ON: THE GAME SWINGS THE CAMERA BACK BEHIND A VEHICLE" => ("开启时，驾驶中的镜头会自动回到车辆后方。", "关闭时，镜头停留在你转向的位置。", ""),
            "ON: AN ENGLISH KEYBOARD LAYOUT IS USED IN THE GAME" => ("游戏窗口使用英文键盘布局，避免输入法占用按键。", "", ""),
            "WHICH GRAPHICS CARD RUNS THE GAME, ON A PC WITH MORE" => ("为多显卡电脑选择运行游戏的显卡。", "自动模式由 Windows 和游戏选择。", ""),
            "WHICH CONSOLE THE GAME RUNS AS. SERIES X: MORE DETAIL AT" => ("选择游戏模拟的主机型号。", "Series X 分辨率和细节更高，Series S 更轻量。", ""),
            "THE SIZE THE GAME DRAWS AT AS A SERIES X. SMALLER IS" => ("设置 Series X 模式的渲染分辨率。分辨率越低越快。", "1080p 升至 1440p：以 1080p 渲染，输出 1440p。", ""),
            "THE SIZE THE GAME RENDERS AT. THE PICTURE IS 1920X1080." => ("设置 Series S 内部渲染分辨率。输出为 1920x1080。", "720p 以外的选项依赖 DLSS。", "Series S 模式不支持 DLAA。"),
            "THE DLSS MODEL THAT UPSCALES. DEFAULT: THE ONE THE GAME" => ("选择用于超分辨率的 DLSS 模型。", "默认用游戏自带模型，自动使用 NVIDIA 的模式建议。", ""),
            "LIGHT FOR PLACES THE GAME LIGHTS WITH ITS RAY TRACING," => ("关闭光追时估算间接光照。数值越高，阴影越亮。", "关闭后室内和阴影会更暗。", ""),
            "ON: PLAIN GRAY LIGHT WHERE THE LIGHT ESTIMATE HAS NONE," => ("估算光照不足时补入中性灰光，避免偏色。", "开启光追或关闭估算光照时无效。", ""),
            "ON: REFLECTIONS GET A STAND-IN FOR WHAT THEY WOULD SHOW," => ("用估算结果替代天空反射。反射颜色异常时可关闭。", "", ""),
            "THE MOST LIGHT THE FOG AND HAZE MAY HAVE. LOWER KEEPS" => ("限制雾和薄霾的亮度，低数值能避免雾效过亮。", "无：使用游戏原始亮度。", ""),
            "THE RAY TRACING OF THE GAME: LIGHT, SHADOWS, REFLECTIONS." => ("启用游戏的光追光照、阴影和反射。", "画质更好，性能与显存开销更高。关闭后使用估算光照。", ""),
            "THE RAYS OF THE GAME ON THE RAY TRACING CORES OF THE CARD." => ("使用显卡的光追核心，替代上方的光追路径。", "实验选项，会重新翻译光追着色器。", ""),
            "ON: THE WATER GETS THE LIGHT OF ITS OWN DEPTH. OFF: THE" => ("按水深计算水体光照。关闭后水更暗偏蓝，略快。", "", ""),
            "LEFT OUT: TWO STEPS OF THE GAME ARE SKIPPED, THE FACE" => ("跳过面部重定位与热浪，减轻开销及部分显卡的花屏。", "启用后执行游戏原本的两个步骤。", ""),
            "ON: PIXELS HIDDEN BEHIND OTHERS ARE DROPPED BEFORE THEY" => ("在着色前剔除被遮挡的像素，以提高性能。", "关闭仅供测试。", ""),
            "ON: WHAT SHADERS WRITE INTO BIG BUFFERS STAYS ON THE" => ("大型缓冲的着色器写入保留在显存，避免每帧回读。", "画面缺失时可关闭对照。", ""),
            "ON: MEMORY THE GAME MAPS TWICE IS KEPT AS COPIES, NOT" => ("把重复映射的内存保留为副本，减少转场卡死。", "", ""),
            "ON: A TEXTURE STILL LOADING IS SHOWN WITH WHAT IS THERE," => ("纹理加载时先显示现有内容，以减少卡顿。", "可能暂时看到模糊纹理。", ""),
            "TEXTURES THE GAME PAINTS AGAIN WITHOUT SAYING SO ARE" => ("设置未主动通知的重绘纹理的检查频率。", "检查越频繁，更新越快，开销也越高。", ""),
            "SENDS THE DRAWING OF THE GAME TO THE CARD FROM A THREAD" => ("通过独立线程将绘制提交给显卡。", "阶段越高越快，出现破碎三角形时可降低。", ""),
            "STEPS THAT WAITED FOR THE CARD ON THE CPU ARE DONE ON THE" => ("把原本在 CPU 等待的阶段转到显卡按序执行。", "阶段越高越快，画面异常时可降低。", ""),
            "ON: A FILL THAT READS WHAT A COPY JUST WROTE TAKES IT" => ("填充操作直接从显卡读取刚复制的数据，减少等待。", "", ""),
            "ON: THE WAITS BETWEEN GPU WORK COVER ONLY WHAT IS USED," => ("缩小 GPU 工作之间的同步范围，可能提高性能。", "实验选项，画面异常时可关闭。", ""),
            "DRAWS THE GAME HAS THE CARD WORK OUT ARE SENT IN BATCHES." => ("把 GPU 生成的绘制命令合并提交。更高阶段合批更多。", "画面缺失时可降低。", ""),
            "THE SMALLEST GAME BUFFER CHECKED FOR CHANGES ON THE CARD" => ("仅达到此大小的缓冲由 GPU 检查变化。", "更低的阈值减少 CPU 时间，但增加显存用量。", ""),
            "ON: THE SMALL GRAPHICS HEAP OF THE GAME LIVES IN CARD" => ("让小型图形常量堆原地驻留显存。", "实验选项，画面异常时可关闭。", ""),
            "ON: THE DRAWING CALLS OF THE GAME ARE RECORDED ON OUR" => ("在独立线程录制游戏的绘制调用，通常更快。", "帧生成需要此选项或异步提交。", ""),
            "HOW MANY PARTS OF THE GAME WORK ARE SENT TO THE CARD AS" => ("合并多个命令分段后提交，减少 CPU 开销。", "", ""),
            "ON: WORK FOR THE CARD IS SENT FROM A THREAD OF OURS, IN" => ("通过专用线程按序提交 GPU 工作。", "关闭精简命令列表时仍可使用帧生成。", ""),
            "RTX 40: 3X DLSS FRAME GEN THROUGH MFG UNLOCKER (A MOD)." => ("通过 MFG 模组在 RTX 40 上强制启用三倍 DLSS 帧生成。", "帧间隔可能不均匀。显卡不支持时仍为双倍。", ""),
            "A MOD, NOT OURS: DLSS FRAME GEN ON RTX 20 AND 30 CARDS." => ("第三方 MFG 模组，用于在 RTX 20/30 上启用 DLSS 帧生成。", "启用时会下载模组。", ""),
            "NVIDIA DLSS FILES MISSING (ABOUT 70 MB FROM NVIDIA)." => ("缺少 NVIDIA DLSS 文件，下载约 70 MB。", "通过 Victory 启动时，保存并重启后可下载。", "脚本启动可运行 Get-NVIDIA-DLSS.cmd。"),
            "RESTART REQUIRED TO ENABLE FRAME GENERATION: THIS RUN" => ("本次启动未启用帧生成。保存并重启后生效。", "启用后可实时调整或关闭。", ""),
            "MAKES EVERY SHADER AHEAD, THEN STARTS THE GAME AGAIN." => ("预先编译着色器，然后重启游戏。", "耗时取决于硬件，程序更新后可能需重新编译。", ""),
            "DELETES THE SHADERS AND PIPELINES MADE SO FAR AND RESTARTS." => ("清理已生成的着色器和管线，然后重启游戏。", "首次启动可能缺少画面，重启或预编译后可恢复。", "此操作保留存档。"),
            "MAKES A ZIP OF YOUR SAVE IN SAVES, IN THE FOLDER OF" => ("把当前存档压缩到游戏目录的 Saves，便于分享。", "导出文件不包含游戏设置。", ""),
            "PUT A SAVE ZIP INTO SAVES, IN THE FOLDER OF" => ("将存档 ZIP 放进游戏目录的 Saves，再从列表选择。", "导入会保留游戏设置。", ""),
            "THE SAVE ZIPS IN SAVES, IN THE GAME FOLDER, NEWEST FIRST." => ("列出 Saves 中的存档 ZIP，按时间从新到旧排序。", "按两次回车确认并重启。旧存档会先压缩备份。", ""),
            "SAVES THESE SETTINGS AND STARTS THE GAME AGAIN WITH THEM." => ("保存设置并重启游戏。", "游戏上次存档后的进度会丢失。", ""),
            "SAVES THESE SETTINGS AND CLOSES THE GAME." => ("保存设置并退出游戏。", "游戏上次存档后的进度会丢失。", ""),
            "SAVES THESE SETTINGS FOR THE NEXT START. EACH CHANGE IS" => ("保存设置，下次启动时应用。修改时也会自动保存。", "", ""),
            "DELETES YOUR SAVED SETTINGS: THE LAUNCHER DEFAULTS COME" => ("清除已保存的设置，下次启动使用默认值。", "此操作保留存档。", ""),
            "CLOSES THIS MENU. CHANGES ARE SAVED AS YOU MAKE THEM." => ("关闭菜单。修改设置时会自动保存。", "", ""),
            "THE KEY OR MOUSE BUTTON PRESSED REPLACES THE LINE KEYS." => ("按新的键盘或鼠标按键替换当前绑定。", "ESC 取消。左右键调整灵敏度。", "写入 bindings.ini 后立即生效。"),
            "BRIGHTENS DARK SCENE PIXELS BEFORE THE INTERFACE." => ("提亮暗部，0% 关闭，100% 为最大亮度。", "实时应用并保存，无需重启。", ""),
            _ => return english,
        };
        [first, second, third]
    }
}

pub(super) fn columns(line: &str) -> usize {
    line.chars().map(char_columns).sum()
}

pub(super) fn char_columns(c: char) -> usize {
    if c.is_ascii() { 1 } else { 2 }
}

pub(super) fn clip(line: &str, limit: usize) -> &str {
    let mut used = 0;
    for (at, c) in line.char_indices() {
        used += char_columns(c);
        if used > limit {
            return &line[..at];
        }
    }
    line
}
