//! Host pipelines for title pipelines (decision 0007, step 3): the
//! title's graphics state with the translated shaders, under a root
//! signature of our own that the translated shaders' bindings define
//! (`victory_shader::emit`): per stage one block of root constants for the
//! user data, root views for the title's root views, static samplers for
//! the immediate samplers, and directly indexed heaps.

use std::ffi::{CStr, CString};
use std::sync::Arc;
use std::sync::atomic::{AtomicU32, Ordering};

use victory_shader::emit::{ROOT_CBV_SPACE, SAMPLER_SPACE, STRIDE_SPACE, USER_DATA_SPACE};
use windows::Win32::Graphics::Direct3D::ID3DBlob;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::{Interface, PCSTR};

use super::{Shader, Translated};
use crate::host::host;

/// A stream's graphics state, owned (the title's stream lives only for the
/// creation call). Subobjects the stream leaves out keep D3D12's defaults.
pub(crate) struct GraphicsState {
    blend: D3D12_BLEND_DESC,
    sample_mask: u32,
    rasterizer: D3D12_RASTERIZER_DESC,
    depth: D3D12_DEPTH_STENCIL_DESC,
    depth_bounds: bool,
    /// Input elements, their names pointing into `names`.
    inputs: Vec<D3D12_INPUT_ELEMENT_DESC>,
    names: Vec<CString>,
    strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE,
    pub(crate) topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE,
    pub(crate) targets: D3D12_RT_FORMAT_ARRAY,
    depth_format: DXGI_FORMAT,
    samples: DXGI_SAMPLE_DESC,
}

impl Default for GraphicsState {
    fn default() -> Self {
        let target = D3D12_RENDER_TARGET_BLEND_DESC {
            SrcBlend: D3D12_BLEND_ONE,
            DestBlend: D3D12_BLEND_ZERO,
            BlendOp: D3D12_BLEND_OP_ADD,
            SrcBlendAlpha: D3D12_BLEND_ONE,
            DestBlendAlpha: D3D12_BLEND_ZERO,
            BlendOpAlpha: D3D12_BLEND_OP_ADD,
            LogicOp: D3D12_LOGIC_OP_NOOP,
            RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
            ..Default::default()
        };
        let keep = D3D12_DEPTH_STENCILOP_DESC {
            StencilFailOp: D3D12_STENCIL_OP_KEEP,
            StencilDepthFailOp: D3D12_STENCIL_OP_KEEP,
            StencilPassOp: D3D12_STENCIL_OP_KEEP,
            StencilFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        };
        GraphicsState {
            blend: D3D12_BLEND_DESC {
                RenderTarget: [target; 8],
                ..Default::default()
            },
            sample_mask: u32::MAX,
            rasterizer: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_BACK,
                DepthClipEnable: true.into(),
                ..Default::default()
            },
            depth: D3D12_DEPTH_STENCIL_DESC {
                DepthEnable: true.into(),
                DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ALL,
                DepthFunc: D3D12_COMPARISON_FUNC_LESS,
                StencilReadMask: 0xff,
                StencilWriteMask: 0xff,
                FrontFace: keep,
                BackFace: keep,
                ..Default::default()
            },
            depth_bounds: false,
            inputs: Vec::new(),
            names: Vec::new(),
            strip_cut: D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            topology: D3D12_PRIMITIVE_TOPOLOGY_TYPE_UNDEFINED,
            targets: D3D12_RT_FORMAT_ARRAY::default(),
            depth_format: DXGI_FORMAT_UNKNOWN,
            samples: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
        }
    }
}

/// How many made mesh pipelines have had their state logged (RUN18): the
/// first few hundred are enough to compare against the refused ones.
static MESH_MADE_LOGGED: AtomicU32 = AtomicU32::new(0);
/// RUN56-3：前 N 条成功 graphics 管线的 state 计数。
static GRAPHICS_MADE_LOGGED: AtomicU32 = AtomicU32::new(0);

/// RUN56-4：成功管线里出现过的 pixel / mesh shader 池（各 48，按 hash 去重）。
static GOOD_PS: std::sync::Mutex<Vec<Arc<Shader>>> = std::sync::Mutex::new(Vec::new());
static GOOD_MS: std::sync::Mutex<Vec<Arc<Shader>>> = std::sync::Mutex::new(Vec::new());
/// 本轮交叉试验只对前 6 条拒绝执行。
static CROSS_DONE: AtomicU32 = AtomicU32::new(0);

fn note_good(shader: &Arc<Shader>, mesh: bool) {
    let pool = if mesh { &GOOD_MS } else { &GOOD_PS };
    let mut p = pool.lock().unwrap_or_else(|e| e.into_inner());
    if p.len() < 48 && !p.iter().any(|s| s.hash == shader.hash) {
        tracing::debug!(mesh, hash = %shader.hash, "good shader pooled");
        p.push(shader.clone());
    }
}

fn row_count(container: &[u8], part: victory_shader::dxbc::FourCC) -> usize {
    victory_shader::emit::signature_rows(container, part)
        .map(|r| r.len())
        .unwrap_or(0)
}

fn pick_partner(
    pool: &[Arc<Shader>],
    need_rows: usize,
    part: victory_shader::dxbc::FourCC,
) -> Option<Arc<Shader>> {
    pool.iter()
        .find(|s| row_count(s.container(), part) == need_rows)
        .cloned()
}

fn dump_cross(tag: &str, bytes: &[u8]) {
    let Some(dir) = std::env::var_os("VICTORY_SHADER_DUMP") else {
        return;
    };
    let path = std::path::Path::new(&dir).join(format!("cross-{tag}.dxbc"));
    if let Err(e) = std::fs::write(&path, bytes) {
        tracing::warn!(error = %e, ?path, "cross dump failed");
    }
}

/// RUN56-4：交叉创建试验。A=坏 MS+好 PS，B=好 MS+坏 PS；对象立即 drop。
#[allow(clippy::too_many_arguments)]
fn cross_mesh(
    host: &crate::host::Host,
    root: &ID3D12RootSignature,
    g: &GraphicsState,
    ms: &Arc<Shader>,
    ps: &Arc<Shader>,
    ms_code: D3D12_SHADER_BYTECODE,
    ps_code: D3D12_SHADER_BYTECODE,
    depth: Option<D3D12_DEPTH_STENCIL_DESC1>,
) {
    use victory_shader::dxbc::FourCC;
    let _ = ps_code;
    let mc = ms.container();
    let pc = ps.container();
    dump_cross(&format!("ms-{}", ms.hash), mc);
    dump_cross(&format!("ps-{}", ps.hash), pc);

    // case A：坏 MS + 好 PS
    let n = row_count(mc, FourCC::OSG1);
    let ms_rows = victory_shader::emit::signature_rows(mc, FourCC::OSG1).unwrap_or_default();
    let partner = GOOD_PS
        .lock()
        .ok()
        .and_then(|p| pick_partner(&p, n, FourCC::ISG1));
    match partner {
        Some(good_ps) => {
            let gc = good_ps.container();
            dump_cross(&format!("A-{}-good-ps", ms.hash), gc);
            let mut hr: Option<i32> = None;
            if let Some(newc) = victory_shader::emit::rewrite_input_signature(gc, &ms_rows) {
                dump_cross(&format!("A-{}-aligned-ps", ms.hash), &newc);
                if let Ok(nsh) = victory_shader::emit::translate_for(&newc, host.target()) {
                    let bc = D3D12_SHADER_BYTECODE {
                        pShaderBytecode: nsh.dxil.as_ptr().cast(),
                        BytecodeLength: nsh.dxil.len(),
                    };
                    let name = format!("cross-A-{}", ms.hash);
                    let made = match depth {
                        Some(d) => stream_pipeline(
                            &host.device,
                            root,
                            ms_code,
                            Some(bc),
                            g,
                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, d),
                            &name,
                            false,
                        ),
                        None => stream_pipeline(
                            &host.device,
                            root,
                            ms_code,
                            Some(bc),
                            g,
                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth),
                            &name,
                            false,
                        ),
                    };
                    hr = made.as_ref().err().map(|e| e.code().0);
                    drop(made);
                }
            }
            tracing::warn!(case = "cross_bad_ms_good_ps", hr = ?hr, rows = n, partner = %good_ps.hash, "cross");
        }
        None => tracing::warn!(case = "cross_bad_ms_good_ps", rows = n, partner = "none", "cross"),
    }

    // case B：好 MS + 坏 PS
    let m = row_count(pc, FourCC::ISG1);
    let partner = GOOD_MS
        .lock()
        .ok()
        .and_then(|p| pick_partner(&p, m, FourCC::OSG1));
    match partner {
        Some(good_ms) => {
            let gc = good_ms.container();
            dump_cross(&format!("B-{}-good-ms", ps.hash), gc);
            let gm_rows = victory_shader::emit::signature_rows(gc, FourCC::OSG1).unwrap_or_default();
            let mut hr: Option<i32> = None;
            if let Some(newc) = victory_shader::emit::rewrite_input_signature(pc, &gm_rows) {
                dump_cross(&format!("B-{}-aligned-ps", ps.hash), &newc);
                if let (Ok(nsh_ms), Ok(nsh_ps)) = (
                    victory_shader::emit::translate_for(gc, host.target()),
                    victory_shader::emit::translate_for(&newc, host.target()),
                ) {
                    let mb = D3D12_SHADER_BYTECODE {
                        pShaderBytecode: nsh_ms.dxil.as_ptr().cast(),
                        BytecodeLength: nsh_ms.dxil.len(),
                    };
                    let pb = D3D12_SHADER_BYTECODE {
                        pShaderBytecode: nsh_ps.dxil.as_ptr().cast(),
                        BytecodeLength: nsh_ps.dxil.len(),
                    };
                    let name = format!("cross-B-{}", ps.hash);
                    let made = match depth {
                        Some(d) => stream_pipeline(
                            &host.device,
                            root,
                            mb,
                            Some(pb),
                            g,
                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, d),
                            &name,
                            false,
                        ),
                        None => stream_pipeline(
                            &host.device,
                            root,
                            mb,
                            Some(pb),
                            g,
                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth),
                            &name,
                            false,
                        ),
                    };
                    hr = made.as_ref().err().map(|e| e.code().0);
                    drop(made);
                }
            }
            tracing::warn!(case = "cross_good_ms_bad_ps", hr = ?hr, rows = m, partner = %good_ms.hash, "cross");
        }
        None => tracing::warn!(case = "cross_good_ms_bad_ps", rows = m, partner = "none", "cross"),
    }
}

/// RUN55-7: shaders keys whose graphics-refusal variant probe already ran
/// (probe once per refusal).
static VARIANT_PROBED: std::sync::LazyLock<std::sync::Mutex<std::collections::HashSet<String>>> =
    std::sync::LazyLock::new(|| std::sync::Mutex::new(std::collections::HashSet::new()));

/// RUN56-2：是否尝试把 PS 的 ISG1 行按 MS 的 OSG1 行对齐（默认开，
/// `VICTORY_MESH_PS_ALIGN=0` 关）。
fn mesh_ps_align_enabled() -> bool {
    static ON: std::sync::OnceLock<bool> = std::sync::OnceLock::new();
    *ON.get_or_init(|| {
        std::env::var_os("VICTORY_MESH_PS_ALIGN").is_none_or(|v| v != "0")
    })
}

/// 签名行摘要：行数 + 前 4 行（行数不等时全列）。
fn rows_text(rows: &[(String, u32, u32, u8, u8, u8)]) -> String {
    let take = rows.len().min(4);
    rows[..take]
        .iter()
        .map(|(n, r, m, i, k, c)| format!("{n}#{r} mask=0x{m:x} interp={i} kind={k} type={c}"))
        .collect::<Vec<_>>()
        .join("; ")
}

/// Integer render target formats: D3D12 cannot blend into them.
fn integer_format(f: DXGI_FORMAT) -> bool {
    matches!(
        f,
        DXGI_FORMAT_R32G32B32A32_UINT
            | DXGI_FORMAT_R32G32B32A32_SINT
            | DXGI_FORMAT_R32G32B32_UINT
            | DXGI_FORMAT_R32G32B32_SINT
            | DXGI_FORMAT_R16G16B16A16_UINT
            | DXGI_FORMAT_R16G16B16A16_SINT
            | DXGI_FORMAT_R32G32_UINT
            | DXGI_FORMAT_R32G32_SINT
            | DXGI_FORMAT_R10G10B10A2_UINT
            | DXGI_FORMAT_R8G8B8A8_UINT
            | DXGI_FORMAT_R8G8B8A8_SINT
            | DXGI_FORMAT_R16G16_UINT
            | DXGI_FORMAT_R16G16_SINT
            | DXGI_FORMAT_R32_UINT
            | DXGI_FORMAT_R32_SINT
            | DXGI_FORMAT_R8G8_UINT
            | DXGI_FORMAT_R8G8_SINT
            | DXGI_FORMAT_R16_UINT
            | DXGI_FORMAT_R16_SINT
            | DXGI_FORMAT_R8_UINT
            | DXGI_FORMAT_R8_SINT
    )
}

/// The title's blend state as the host takes it: blending off on integer
/// render targets. The console ignores blending there, and titles leave it
/// on (the world sets it on an `R8_UINT` target), but D3D12 does not allow
/// it: vkd3d-proton refuses such a pipeline with `E_INVALIDARG` ("using
/// integer format is not supported"), and its draws are lost. With one
/// description for every target, each target gets its own copy so the
/// others keep theirs.
fn host_blend(blend: &D3D12_BLEND_DESC, targets: &D3D12_RT_FORMAT_ARRAY) -> D3D12_BLEND_DESC {
    let count = (targets.NumRenderTargets as usize).min(8);
    let per_target = blend.IndependentBlendEnable.as_bool();
    let blends = |i: usize| {
        blend.RenderTarget[if per_target { i } else { 0 }]
            .BlendEnable
            .as_bool()
    };
    if !(0..count).any(|i| integer_format(targets.RTFormats[i]) && blends(i)) {
        return *blend;
    }
    let mut host = *blend;
    if !per_target {
        host.IndependentBlendEnable = true.into();
        host.RenderTarget = [blend.RenderTarget[0]; 8];
    }
    for i in 0..count {
        if integer_format(targets.RTFormats[i]) {
            host.RenderTarget[i].BlendEnable = false.into();
        }
    }
    host
}

impl GraphicsState {
    /// Takes in one subobject of a stream: its type, then its data at +4
    /// (+8 for those holding pointers).
    ///
    /// # Safety
    /// `at` points at a whole subobject of type `kind`.
    pub(crate) unsafe fn read(&mut self, kind: u32, at: *const u8) {
        // SAFETY: the caller passes a whole subobject.
        unsafe {
            let data = at.add(4);
            match kind {
                8 => self.blend = data.cast::<D3D12_BLEND_DESC>().read_unaligned(),
                9 => self.sample_mask = data.cast::<u32>().read_unaligned(),
                10 => self.rasterizer = data.cast::<D3D12_RASTERIZER_DESC>().read_unaligned(),
                11 => {
                    self.depth = data.cast::<D3D12_DEPTH_STENCIL_DESC>().read_unaligned();
                    self.depth_bounds = false;
                }
                21 => {
                    // As before, read this console subobject with the PC layout.
                    let d = data.cast::<D3D12_DEPTH_STENCIL_DESC1>().read_unaligned();
                    self.depth_bounds = d.DepthBoundsTestEnable.as_bool();
                    self.depth = D3D12_DEPTH_STENCIL_DESC {
                        DepthEnable: d.DepthEnable,
                        DepthWriteMask: d.DepthWriteMask,
                        DepthFunc: d.DepthFunc,
                        StencilEnable: d.StencilEnable,
                        StencilReadMask: d.StencilReadMask,
                        StencilWriteMask: d.StencilWriteMask,
                        FrontFace: d.FrontFace,
                        BackFace: d.BackFace,
                    };
                }
                12 => {
                    let layout = at.add(8).cast::<D3D12_INPUT_LAYOUT_DESC>().read_unaligned();
                    if layout.pInputElementDescs.is_null() {
                        return;
                    }
                    let elements = std::slice::from_raw_parts(
                        layout.pInputElementDescs,
                        layout.NumElements as usize,
                    );
                    self.names = elements
                        .iter()
                        .map(|e| CStr::from_ptr(e.SemanticName.0.cast()).to_owned())
                        .collect();
                    self.inputs = elements
                        .iter()
                        .zip(&self.names)
                        .map(|(e, name)| D3D12_INPUT_ELEMENT_DESC {
                            SemanticName: PCSTR(name.as_ptr().cast()),
                            Format: DXGI_FORMAT(
                                crate::resource::pc_format(e.Format.0 as u32) as i32
                            ),
                            ..*e
                        })
                        .collect();
                }
                13 => {
                    self.strip_cut =
                        D3D12_INDEX_BUFFER_STRIP_CUT_VALUE(data.cast::<i32>().read_unaligned())
                }
                14 => {
                    self.topology =
                        D3D12_PRIMITIVE_TOPOLOGY_TYPE(data.cast::<i32>().read_unaligned())
                }
                15 => {
                    self.targets = data.cast::<D3D12_RT_FORMAT_ARRAY>().read_unaligned();
                    for f in &mut self.targets.RTFormats {
                        f.0 = crate::resource::target_format(f.0 as u32) as i32;
                    }
                }
                16 => {
                    let f = data.cast::<u32>().read_unaligned();
                    self.depth_format = DXGI_FORMAT(crate::resource::pc_format(f) as i32);
                }
                17 => self.samples = data.cast::<DXGI_SAMPLE_DESC>().read_unaligned(),
                _ => {}
            }
        }
    }

    /// Everything the state holds, as text: part of a pipeline's name in
    /// the library and of the key a title pipeline is started early by.
    pub(crate) fn describe(&self) -> String {
        let inputs: Vec<String> = self
            .inputs
            .iter()
            .zip(&self.names)
            .map(|(e, name)| {
                format!(
                    "{name:?} {} {} {} {} {} {}",
                    e.SemanticIndex,
                    e.Format.0,
                    e.InputSlot,
                    e.AlignedByteOffset,
                    e.InputSlotClass.0,
                    e.InstanceDataStepRate
                )
            })
            .collect();
        let depth_bounds = if self.depth_bounds { " depth bounds" } else { "" };
        format!(
            "{:?} {} {:?} {:?} {inputs:?} {} {} {:?} {} {:?}{depth_bounds}",
            self.blend,
            self.sample_mask,
            self.rasterizer,
            self.depth,
            self.strip_cut.0,
            self.topology.0,
            self.targets,
            self.depth_format.0,
            self.samples
        )
    }

    /// The numeric description fields D3D12 validates a mesh pipeline's
    /// stream description against, as one line of `key=value` pairs
    /// (RUN18: the same set is logged for the made and the refused ones so
    /// the two differ only where the driver's own cause is).
    fn mesh_fields(&self) -> String {
        self.state_fields()
    }

    /// RUN56-3：固定字段名的 PSO state 串，成功样本与拒绝样本共用。
    pub(crate) fn state_fields(&self) -> String {
        let count = (self.targets.NumRenderTargets as usize).min(8);
        let rts: Vec<i32> = (0..count).map(|i| self.targets.RTFormats[i].0).collect();
        let per_target = self.blend.IndependentBlendEnable.as_bool();
        let pick = |i: usize| if per_target { i } else { 0 };
        let blend: Vec<u8> = (0..count)
            .map(|i| self.blend.RenderTarget[pick(i)].BlendEnable.0 as u8)
            .collect();
        let masks: Vec<u8> = (0..count)
            .map(|i| self.blend.RenderTarget[pick(i)].RenderTargetWriteMask)
            .collect();
        format!(
            "n_rt={} rtf={rts:?} blend={blend:?} masks={masks:?} logic={} dsv={} depth_en={} depth_write={} depth_func={} stencil_en={} cull={} topo={} strip={} samples={}x{} alpha_to_coverage={} node=0x00000000 flags=0x0 layout={}",
            self.targets.NumRenderTargets,
            self.blend.RenderTarget[0].LogicOp.0,
            self.depth_format.0,
            self.depth.DepthEnable.as_bool() as u8,
            self.depth.DepthWriteMask.0,
            self.depth.DepthFunc.0,
            self.depth.StencilEnable.as_bool() as u8,
            self.rasterizer.CullMode.0,
            self.topology.0,
            self.strip_cut.0,
            self.samples.Count,
            self.samples.Quality,
            self.blend.AlphaToCoverageEnable.as_bool() as u8,
            self.inputs.len(),
        )
    }

    fn depth_with_bounds(&self, host: &crate::host::Host) -> Option<D3D12_DEPTH_STENCIL_DESC1> {
        if !self.depth_bounds {
            return None;
        }
        if !host.depth_bounds_supported {
            crate::host::warn_depth_bounds();
            return None;
        }
        let d = self.depth;
        Some(D3D12_DEPTH_STENCIL_DESC1 {
            DepthEnable: d.DepthEnable,
            DepthWriteMask: d.DepthWriteMask,
            DepthFunc: d.DepthFunc,
            StencilEnable: d.StencilEnable,
            StencilReadMask: d.StencilReadMask,
            StencilWriteMask: d.StencilWriteMask,
            FrontFace: d.FrontFace,
            BackFace: d.BackFace,
            DepthBoundsTestEnable: true.into(),
        })
    }

    /// Whether these are a pass over the screen's draws: no vertex input, no
    /// depth or stencil. Such passes fill tables once; their shaders are few.
    pub(crate) fn screen_pass(&self) -> bool {
        self.inputs.is_empty()
            && (self.depth_format == DXGI_FORMAT_UNKNOWN
                || !self.depth.DepthEnable.as_bool() && !self.depth.StencilEnable.as_bool())
            && self.topology == D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE
    }

    /// The vertex buffer slots the input layout reads.
    fn slots(&self) -> u32 {
        self.inputs
            .iter()
            .fold(0, |m, e| m | 1 << e.InputSlot.min(31))
    }

    /// The input elements with their byte offsets worked out.
    fn elements(&self) -> Vec<Input> {
        let mut next = [0u32; 32];
        self.inputs
            .iter()
            .map(|e| {
                let slot = e.InputSlot.min(31) as usize;
                let format = e.Format.0 as u32;
                let offset = if e.AlignedByteOffset == D3D12_APPEND_ALIGNED_ELEMENT {
                    next[slot]
                } else {
                    e.AlignedByteOffset
                };
                let bytes = crate::resource::element(format).map_or(0, |(b, _)| b as u32);
                next[slot] = offset + bytes;
                Input {
                    slot: slot as u32,
                    offset,
                    format,
                    per_instance: e.InputSlotClass == D3D12_INPUT_CLASSIFICATION_PER_INSTANCE_DATA,
                }
            })
            .collect()
    }
}

/// One input element: vertex buffer slot, byte offset, format.
#[derive(Debug, Clone, Copy)]
pub(crate) struct Input {
    pub(crate) slot: u32,
    pub(crate) offset: u32,
    pub(crate) format: u32,
    pub(crate) per_instance: bool,
}

/// The console's own primitive topology types.
const RECTANGLES: i32 = 19;
const QUADS: i32 = 32;

/// One stage of a host pipeline and where its bindings go.
pub(crate) struct Stage {
    pub(crate) shader: Arc<Shader>,
    /// The root parameter of its user data, and its size in dwords.
    pub(crate) user_data: Option<(u32, u32)>,
    /// Root parameters of its root views: (title root parameter, ours).
    pub(crate) root_cbvs: Vec<(u8, u32)>,
    pub(crate) root_srvs: Vec<(u8, u32)>,
    pub(crate) root_uavs: Vec<(u8, u32)>,
    /// Root parameter of the runtime stride table (`t0`, [`STRIDE_SPACE`]).
    pub(crate) stride_table: Option<u32>,
}

impl Stage {
    pub(crate) fn translated(&self) -> &Translated {
        self.shader
            .translated()
            .expect("host pipelines are made from translated shaders")
    }
}

pub(crate) struct HostPipeline {
    /// A compute pipeline (else graphics).
    pub(crate) compute: bool,
    /// A mesh pipeline (graphics without vertex input).
    pub(crate) mesh: bool,
    pub(crate) pso: ID3D12PipelineState,
    pub(crate) root: ID3D12RootSignature,
    /// Vertex, then pixel stage, or the compute stage.
    pub(crate) stages: Vec<Stage>,
    /// The vertex buffer slots it reads (bit per slot).
    pub(crate) slots: u32,
    pub(crate) inputs: Vec<Input>,
    /// Draws rectangle lists as they are, through a geometry shader that
    /// adds the fourth vertex.
    pub(crate) rectangles: bool,
    /// Its shaders, for reports of slow submissions.
    pub(crate) name: String,
}

/// Logs a pipeline that gets no host pipeline, once per reason.
fn refuse(reason: &'static str, shaders: &[Arc<Shader>]) -> Option<HostPipeline> {
    static SEEN: std::sync::Mutex<Vec<&str>> = std::sync::Mutex::new(Vec::new());
    let mut seen = SEEN.lock().unwrap_or_else(|e| e.into_inner());
    if !seen.contains(&reason) {
        seen.push(reason);
        tracing::warn!(?shaders, "no host pipeline: {reason} (logged once)");
    }
    None
}

impl HostPipeline {
    /// A host pipeline for vertex and pixel shaders with the graphics
    /// state `g`, or for one compute shader.
    pub(crate) fn new(shaders: &[Arc<Shader>], g: Option<&GraphicsState>) -> Option<HostPipeline> {
        let find = |stage| shaders.iter().find(|s| s.stage == stage);
        let compute = match shaders {
            [cs] if cs.stage == "compute" => Some(cs),
            _ => None,
        };
        if compute.is_none()
            && shaders
                .iter()
                .any(|s| !matches!(s.stage, "vertex" | "pixel" | "mesh"))
        {
            return refuse(
                "only vertex, mesh, pixel and compute stages are translated",
                shaders,
            );
        }
        let mesh = find("mesh");
        let stages = if let Some(cs) = compute {
            vec![(cs, D3D12_SHADER_VISIBILITY_ALL)]
        } else {
            let first = match (mesh, find("vertex")) {
                (Some(ms), _) => (ms, D3D12_SHADER_VISIBILITY_MESH),
                (None, Some(vs)) => (vs, D3D12_SHADER_VISIBILITY_VERTEX),
                (None, None) => return refuse("no vertex or mesh shader", shaders),
            };
            let mut stages = vec![first];
            stages.extend(find("pixel").map(|ps| (ps, D3D12_SHADER_VISIBILITY_PIXEL)));
            stages
        };
        if mesh.is_some() && !host()?.mesh_shaders() {
            return refuse(
                "the host GPU has no mesh shaders (or no shader model 6.6)",
                shaders,
            );
        }
        for (s, _) in &stages {
            s.translated()?;
        }
        let host = host()?;

        // The root signature the translated shaders' bindings define.
        let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
        let mut samplers = Vec::new();
        let mut bound = Vec::new();
        for &(shader, visibility) in &stages {
            let t = &shader.translated()?.host;
            let mut stage = Stage {
                shader: shader.clone(),
                user_data: None,
                root_cbvs: Vec::new(),
                root_srvs: Vec::new(),
                root_uavs: Vec::new(),
                stride_table: None,
            };
            let dwords = t.user_data_dwords();
            if dwords > 0 {
                stage.user_data = Some((params.len() as u32, dwords));
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_32BIT_CONSTANTS,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Constants: D3D12_ROOT_CONSTANTS {
                            ShaderRegister: 0,
                            RegisterSpace: USER_DATA_SPACE,
                            Num32BitValues: dwords,
                        },
                    },
                    ShaderVisibility: visibility,
                });
            }
            for (slots, kind, out) in [
                (
                    &t.root_cbvs,
                    D3D12_ROOT_PARAMETER_TYPE_CBV,
                    &mut stage.root_cbvs,
                ),
                (
                    &t.root_srvs,
                    D3D12_ROOT_PARAMETER_TYPE_SRV,
                    &mut stage.root_srvs,
                ),
                (
                    &t.root_uavs,
                    D3D12_ROOT_PARAMETER_TYPE_UAV,
                    &mut stage.root_uavs,
                ),
            ] {
                for &slot in slots {
                    out.push((slot, params.len() as u32));
                    params.push(D3D12_ROOT_PARAMETER1 {
                        ParameterType: kind,
                        Anonymous: D3D12_ROOT_PARAMETER1_0 {
                            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                                ShaderRegister: u32::from(slot),
                                RegisterSpace: ROOT_CBV_SPACE,
                                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                            },
                        },
                        ShaderVisibility: visibility,
                    });
                }
            }
            if t.stride_table {
                stage.stride_table = Some(params.len() as u32);
                params.push(D3D12_ROOT_PARAMETER1 {
                    ParameterType: D3D12_ROOT_PARAMETER_TYPE_SRV,
                    Anonymous: D3D12_ROOT_PARAMETER1_0 {
                        Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                            ShaderRegister: 0,
                            RegisterSpace: STRIDE_SPACE,
                            Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
                        },
                    },
                    ShaderVisibility: visibility,
                });
            }
            for (n, s) in t.static_samplers.iter().enumerate() {
                samplers.push(D3D12_STATIC_SAMPLER_DESC {
                    Filter: D3D12_FILTER(s.filter as i32),
                    AddressU: D3D12_TEXTURE_ADDRESS_MODE(s.address[0] as i32),
                    AddressV: D3D12_TEXTURE_ADDRESS_MODE(s.address[1] as i32),
                    AddressW: D3D12_TEXTURE_ADDRESS_MODE(s.address[2] as i32),
                    MipLODBias: s.mip_lod_bias,
                    MaxAnisotropy: s.max_anisotropy,
                    ComparisonFunc: D3D12_COMPARISON_FUNC(s.comparison as i32),
                    BorderColor: D3D12_STATIC_BORDER_COLOR(s.border as i32),
                    MinLOD: s.min_lod,
                    MaxLOD: s.max_lod,
                    ShaderRegister: n as u32,
                    RegisterSpace: SAMPLER_SPACE,
                    ShaderVisibility: visibility,
                });
            }
            bound.push(stage);
        }
        let (root, root_blob) =
            match root_signature(&host.device, &params, &samplers, compute.is_some()) {
                Ok(root) => root,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host root signature refused");
                    return None;
                }
            };
        let code = |i: usize| {
            stages.get(i).and_then(|(s, _)| s.translated()).map_or(
                D3D12_SHADER_BYTECODE::default(),
                |t| D3D12_SHADER_BYTECODE {
                    pShaderBytecode: t.host.dxil.as_ptr().cast(),
                    BytecodeLength: t.host.dxil.len(),
                },
            )
        };
        if compute.is_some() {
            let desc = D3D12_COMPUTE_PIPELINE_STATE_DESC {
                // SAFETY: a borrowed pointer the description never releases.
                pRootSignature: unsafe { std::mem::transmute_copy(&root) },
                CS: code(0),
                ..Default::default()
            };
            let name = super::library::name("compute", &root_blob, &[&code_bytes(&code(0))], "");
            let made = super::library::pipeline(
                &name,
                // SAFETY: the description points at live data.
                |library, name| unsafe { library.LoadComputePipeline(name, &desc) },
                // SAFETY: as above.
                || unsafe { host.device.CreateComputePipelineState(&desc) },
            );
            let pso = match made {
                Ok(pso) => pso,
                Err(e) => {
                    tracing::warn!(error = %e, ?shaders, "host pipeline refused");
                    host.log_messages();
                    super::dump_all(shaders);
                    return None;
                }
            };
            if victory_shader::emit::paired_compute_enabled() {
                // PORT-NEEDED: 本树没有 DXIL WaveSize 读取器，wave_lanes 待补。
                tracing::info!(?shaders, paired = true, "host compute pipeline");
            } else {
                tracing::info!(?shaders, "host pipeline");
            }
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: true,
                mesh: false,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rectangles: false,
            });
        }
        let Some(g) = g else {
            return refuse("graphics state not kept (plain description)", shaders);
        };
        let state = g.describe();
        let depth_with_bounds = g.depth_with_bounds(host);
        if mesh.is_some() {
            let name = super::library::name(
                "mesh",
                &root_blob,
                &[&code_bytes(&code(0)), &code_bytes(&code(1))],
                &state,
            );
            let ms = Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(0));
            let made = match depth_with_bounds {
                Some(depth) => stream_pipeline(
                    &host.device, &root, ms, Some(code(1)), g,
                    Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
                    &name,
                    true,
                ),
                None => stream_pipeline(
                    &host.device, &root, ms, Some(code(1)), g,
                    Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth),
                    &name,
                    true,
                ),
            };
            let pso = match made {
                Ok(pso) => pso,
                Err(e) => {
                    // RUN56-2：MS 的 OSG1 与 PS 的 ISG1 逐字段对照；行数相等时
                    // 把 PS 输入签名按 MS 输出重写后再建一次。
                    let mut aligned: Option<ID3D12PipelineState> = None;
                    if mesh_ps_align_enabled() {
                        let ms = shaders.iter().find(|s| s.stage == "mesh");
                        let ps = shaders.iter().find(|s| s.stage == "pixel");
                        if let (Some(ms), Some(ps)) = (ms, ps) {
                            let mc = ms.container();
                            let pc = ps.container();
                            let ms_rows = victory_shader::emit::signature_rows(
                                mc,
                                victory_shader::dxbc::FourCC::OSG1,
                            );
                            let ps_rows = victory_shader::emit::signature_rows(
                                pc,
                                victory_shader::dxbc::FourCC::ISG1,
                            );
                            if let (Some(mr), Some(pr)) = (ms_rows.as_ref(), ps_rows.as_ref()) {
                                tracing::warn!(
                                    ms_rows = mr.len(),
                                    ms_outputs = %rows_text(mr),
                                    ps_rows = pr.len(),
                                    ps_inputs = %rows_text(pr),
                                    ?shaders,
                                    "mesh signature rows"
                                );
                                if mr.len() == pr.len() {
                                    match victory_shader::emit::rewrite_input_signature(pc, mr) {
                                        Some(newc) => {
                                            match victory_shader::emit::translate_for(&newc, host.target()) {
                                                Ok(nsh) => {
                                                    let new_code = D3D12_SHADER_BYTECODE {
                                                        pShaderBytecode: nsh.dxil.as_ptr().cast(),
                                                        BytecodeLength: nsh.dxil.len(),
                                                    };
                                                    let aligned_name = format!("{name}-aligned");
                                                    let made_again = match depth_with_bounds {
                                                        Some(depth) => stream_pipeline(
                                                            &host.device, &root, code(0), Some(new_code), g,
                                                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
                                                            &aligned_name, true,
                                                        ),
                                                        None => stream_pipeline(
                                                            &host.device, &root, code(0), Some(new_code), g,
                                                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth),
                                                            &aligned_name, true,
                                                        ),
                                                    };
                                                    match made_again {
                                                        Ok(pso) => {
                                                            tracing::warn!(aligned = true, ?shaders, "mesh pipeline made after aligning the pixel signature");
                                                            aligned = Some(pso);
                                                        }
                                                        Err(err) => tracing::warn!(aligned = false, error = %err, ?shaders, "mesh pipeline still refused after aligning"),
                                                    }
                                                }
                                                Err(err) => tracing::warn!(aligned = false, translate = %err, ?shaders, "mesh pipeline still refused after aligning"),
                                            }
                                        }
                                        None => tracing::warn!(?shaders, "mesh signature align produced no container"),
                                    }
                                } else {
                                    tracing::warn!(ps_rows = pr.len(), ms_rows = mr.len(), ?shaders, "rows differ; aligning not attempted");
                                }
                            }
                        }
                    }
                    if let Some(pso) = aligned {
                        return Some(HostPipeline {
                            compute: false,
                            mesh: true,
                            pso,
                            root,
                            stages: bound,
                            name: format!("{shaders:?}"),
                            slots: 0,
                            inputs: Vec::new(),
                            rectangles: false,
                        });
                    }
                    tracing::info!(
                        state = %g.mesh_fields(),
                        ms_bytes = code(0).BytecodeLength,
                        ps_bytes = code(1).BytecodeLength,
                        ?shaders,
                        "RUN18 mesh state refused"
                    );
                    // RUN18 probe: the same stream with no pixel shader. A
                    // creation that succeeds here says the refusal is the pixel
                    // shader's input signature against the mesh shader's output.
                    let probe_ms = Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, code(0));
                    let probe = match depth_with_bounds {
                        Some(depth) => stream_pipeline(
                            &host.device, &root, probe_ms, None, g,
                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
                            "probe",
                            false,
                        ),
                        None => stream_pipeline(
                            &host.device, &root, probe_ms, None, g,
                            Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth),
                            "probe",
                            false,
                        ),
                    };
                    tracing::info!(
                        mesh_only = probe.is_ok(),
                        probe_error = probe.as_ref().err().map(|p| p.code().0),
                        ?shaders,
                        "RUN18 mesh probe without pixel shader"
                    );
                    drop(probe);
                    // RUN56-4：交叉创建试验（只前 6 条拒绝）。
                    if CROSS_DONE.fetch_add(1, Ordering::Relaxed) < 6 {
                        let ms = shaders.iter().find(|s| s.stage == "mesh");
                        let ps = shaders.iter().find(|s| s.stage == "pixel");
                        if let (Some(ms), Some(ps)) = (ms, ps) {
                            cross_mesh(&host, &root, g, ms, ps, code(0), code(1), depth_with_bounds);
                        }
                    }
                    tracing::warn!(error = %e, state = %g.mesh_fields(), ?shaders, "host mesh pipeline refused");
                    host.log_messages();
                    super::dump_all(shaders);
                    return None;
                }
            };
            for (s, _) in &stages {
                match s.stage {
                    "pixel" => note_good(s, false),
                    "mesh" => note_good(s, true),
                    _ => {}
                }
            }
            if MESH_MADE_LOGGED.fetch_add(1, Ordering::Relaxed) < 400 {
                tracing::info!(
                    state = %g.mesh_fields(),
                    ms_bytes = code(0).BytecodeLength,
                    ps_bytes = code(1).BytecodeLength,
                    ?shaders,
                    "mesh made"
                );
            }
            tracing::info!(?shaders, "host mesh pipeline");
            crate::host::name(&pso, || format!("{shaders:?}"));
            return Some(HostPipeline {
                compute: false,
                mesh: true,
                pso,
                root,
                stages: bound,
                name: format!("{shaders:?}"),
                slots: 0,
                inputs: Vec::new(),
                rectangles: false,
            });
        }

        // Rectangles whose vertices come from no buffer (an index into a
        // tile list, say): those from buffers are expanded on the CPU (see
        // `draw`).
        let gs = (g.topology.0 == RECTANGLES && g.inputs.is_empty())
            .then(|| stages.first().and_then(|(s, _)| s.translated()))
            .flatten()
            .and_then(|t| victory_shader::emit::rectangle_geometry(&t.host.dxil));
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: code(0),
            PS: code(1),
            GS: gs.as_ref().map_or(D3D12_SHADER_BYTECODE::default(), |gs| {
                D3D12_SHADER_BYTECODE {
                    pShaderBytecode: gs.as_ptr().cast(),
                    BytecodeLength: gs.len(),
                }
            }),
            BlendState: host_blend(&g.blend, &g.targets),
            SampleMask: g.sample_mask,
            RasterizerState: g.rasterizer,
            DepthStencilState: g.depth,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: g.inputs.as_ptr(),
                NumElements: g.inputs.len() as u32,
            },
            IBStripCutValue: g.strip_cut,
            // The console's rectangle and quad types draw as triangles on
            // the host (see `draw`).
            PrimitiveTopologyType: match g.topology.0 {
                RECTANGLES | QUADS => D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
                _ => g.topology,
            },
            NumRenderTargets: g.targets.NumRenderTargets,
            RTVFormats: g.targets.RTFormats,
            DSVFormat: g.depth_format,
            SampleDesc: g.samples,
            ..Default::default()
        };
        let name = super::library::name(
            if gs.is_some() { "rectangles" } else { "graphics" },
            &root_blob,
            &[&code_bytes(&code(0)), &code_bytes(&code(1))],
            &state,
        );
        let made = if let Some(depth) = depth_with_bounds {
            let vertex = VertexStream {
                vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, desc.VS),
                input: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_INPUT_LAYOUT, desc.InputLayout),
                strip_cut: Sub(
                    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE,
                    desc.IBStripCutValue,
                ),
                topology: Sub(
                    D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY,
                    desc.PrimitiveTopologyType,
                ),
            };
            stream_pipeline(
                &host.device, &root, vertex, Some(desc.PS), g,
                Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, depth),
                &name,
                true,
            )
        } else {
            super::library::pipeline(
                &name,
                // SAFETY: the description points at live data.
                |library, name| unsafe { library.LoadGraphicsPipeline(name, &desc) },
                // SAFETY: as above.
                || unsafe { host.device.CreateGraphicsPipelineState(&desc) },
            )
        };
        let pso = match made {
            Ok(pso) => pso,
            Err(e) => {
                let samples = format!("{}x{}", g.samples.Count, g.samples.Quality);
                tracing::warn!(
                    error = %e,
                    ?shaders,
                    state = %g.describe(),
                    rts = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
                    n_rt = g.targets.NumRenderTargets,
                    dsv = g.depth_format.0,
                    samples = %samples,
                    "host pipeline refused"
                );
                // RUN55-7: name the desc field the driver rejects. Five
                // read-only variants of the same description; none is kept.
                let key = format!("{shaders:?}");
                let fresh = VARIANT_PROBED
                    .lock()
                    .unwrap_or_else(|e| e.into_inner())
                    .insert(key);
                if fresh {
                    let mut v1 = desc.clone();
                    v1.InputLayout = D3D12_INPUT_LAYOUT_DESC {
                        pInputElementDescs: std::ptr::null(),
                        NumElements: 0,
                    };
                    let mut v2 = desc.clone();
                    v2.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
                    let mut v3 = desc.clone();
                    v3.DSVFormat = DXGI_FORMAT_UNKNOWN;
                    let mut v4 = desc.clone();
                    v4.SampleDesc = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 };
                    let mut v5 = v1.clone();
                    v5.DSVFormat = DXGI_FORMAT_UNKNOWN;
                    for (label, v) in [
                        ("V1 no input layout", v1),
                        ("V2 force RTV R8G8B8A8_UNORM", v2),
                        ("V3 dsv UNKNOWN", v3),
                        ("V4 samples 1x0", v4),
                        ("V5 V1+V3", v5),
                    ] {
                        // SAFETY: the description points at live data.
                        let r = unsafe {
                            host.device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&v)
                        };
                        tracing::warn!(
                            variant = label,
                            ok = r.is_ok(),
                            err = %r.as_ref().err().map(|x| x.code().0).unwrap_or(0),
                            ?shaders,
                            "RUN55-7 variant probe"
                        );
                        drop(r);
                    }
                }
                host.log_messages();
                super::dump_all(shaders);
                return None;
            }
        };
        for (s, _) in &stages {
            match s.stage {
                "pixel" => note_good(s, false),
                "mesh" => note_good(s, true),
                _ => {}
            }
        }
        if GRAPHICS_MADE_LOGGED.fetch_add(1, Ordering::Relaxed) < 400 {
            tracing::info!(state = %g.state_fields(), ?shaders, "graphics made");
        }
        #[cfg(feature = "diagnostics")]
        tracing::info!(?shaders, state = %g.describe(), "host pipeline");
        #[cfg(not(feature = "diagnostics"))]
        tracing::info!(?shaders, "host pipeline");
        crate::host::name(&pso, || format!("{shaders:?}"));
        tracing::debug!(
            ?shaders,
            depth = ?g.depth,
            dsv = g.depth_format.0,
            targets = ?&g.targets.RTFormats[..g.targets.NumRenderTargets.min(8) as usize],
            blend = ?g.blend.RenderTarget[0],
            cull = g.rasterizer.CullMode.0,
            "host graphics state"
        );
        Some(HostPipeline {
            compute: false,
            mesh: false,
            pso,
            root,
            stages: bound,
            name: format!("{shaders:?}"),
            slots: g.slots(),
            inputs: g.elements(),
            rectangles: gs.is_some(),
        })
    }
}

/// A stream subobject: its type, then its description, pointer-aligned.
#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

#[repr(C)]
struct VertexStream {
    vs: Sub<D3D12_SHADER_BYTECODE>,
    input: Sub<D3D12_INPUT_LAYOUT_DESC>,
    strip_cut: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
    topology: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
}

/// The stream form used by mesh pipelines and vertex pipelines with depth bounds.
fn stream_pipeline<S, D>(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    stages: S,
    ps: Option<D3D12_SHADER_BYTECODE>,
    g: &GraphicsState,
    depth: Sub<D>,
    name: &str,
    through_library: bool,
) -> windows::core::Result<ID3D12PipelineState> {
    #[repr(C)]
    struct Stream<S, D> {
        root: Sub<*mut std::ffi::c_void>,
        stages: S,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
    }
    let mut stream = Stream {
        root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
        stages,
        ps: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS,
            ps.unwrap_or_default(),
        ),
        blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, host_blend(&g.blend, &g.targets)),
        mask: Sub(
            D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK,
            g.sample_mask,
        ),
        raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer),
        depth,
        targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, g.targets),
        dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, g.depth_format),
        samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, g.samples),
    };
    let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
        SizeInBytes: size_of_val(&stream),
        pPipelineStateSubobjectStream: (&raw mut stream).cast(),
    };
    let device = device.cast::<ID3D12Device2>()?;
    if !through_library {
        // RUN18 probe: straight to the device, nothing written to the library.
        // SAFETY: the stream holds whole subobjects pointing at live data.
        return unsafe { device.CreatePipelineState(&desc) };
    }
    super::library::pipeline(
        name,
        // SAFETY: the stream holds whole subobjects pointing at live data.
        |library, name| unsafe { library.LoadPipeline(name, &desc) },
        // SAFETY: as above.
        || unsafe { device.CreatePipelineState(&desc) },
    )
}

/// RUN56-3 mesh state bisect（本轮按指令保持关闭，保留代码备后续启用）。
#[allow(dead_code)]
fn bisect_mesh(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    ms: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
    depth1: Option<D3D12_DEPTH_STENCIL_DESC1>,
) -> Vec<(&'static str, i32)> {
    #[repr(C)]
    struct Stream<D> {
        root: Sub<*mut std::ffi::c_void>,
        stages: Sub<D3D12_SHADER_BYTECODE>,
        ps: Sub<D3D12_SHADER_BYTECODE>,
        blend: Sub<D3D12_BLEND_DESC>,
        mask: Sub<u32>,
        raster: Sub<D3D12_RASTERIZER_DESC>,
        depth: Sub<D>,
        targets: Sub<D3D12_RT_FORMAT_ARRAY>,
        dsv: Sub<DXGI_FORMAT>,
        samples: Sub<DXGI_SAMPLE_DESC>,
        topo: Sub<D3D12_PRIMITIVE_TOPOLOGY_TYPE>,
        strip: Sub<D3D12_INDEX_BUFFER_STRIP_CUT_VALUE>,
    }
    const NAMES: [&str; 11] = [
        "V0 baseline",
        "V1 ps_none",
        "V2 dsv_unknown",
        "V3 blend_off",
        "V4 mask_zero",
        "V5 rt_one",
        "V6 rtf_28",
        "V7 samples_1x0",
        "V8 topo_3",
        "V9 strip_off",
        "V10 depth_always",
    ];
    let mut out = Vec::new();
    for (v, name) in NAMES.into_iter().enumerate() {
        let mut blend = host_blend(&g.blend, &g.targets);
        let mut targets = g.targets;
        let mut dsv = g.depth_format;
        let mut samples = g.samples;
        let mut ps_v = ps;
        let mut topo = g.topology;
        let mut strip = g.strip_cut;
        match v {
            1 => ps_v = D3D12_SHADER_BYTECODE::default(),
            2 => dsv = DXGI_FORMAT_UNKNOWN,
            3 => {
                for t in blend.RenderTarget.iter_mut() {
                    t.BlendEnable = windows::core::BOOL(0);
                }
            }
            4 => {
                for t in blend.RenderTarget.iter_mut() {
                    t.RenderTargetWriteMask = 0;
                }
            }
            5 => {
                for f in targets.RTFormats.iter_mut().skip(1) {
                    *f = DXGI_FORMAT_UNKNOWN;
                }
            }
            6 => {
                for f in targets.RTFormats.iter_mut() {
                    *f = DXGI_FORMAT(28);
                }
            }
            7 => samples = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            8 => topo = D3D12_PRIMITIVE_TOPOLOGY_TYPE(3),
            9 => strip = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            _ => {}
        }
        macro_rules! attempt {
            ($depth:expr) => {{
                let mut stream = Stream {
                    root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
                    stages: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms),
                    ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps_v),
                    blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend),
                    mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, g.sample_mask),
                    raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, g.rasterizer),
                    depth: $depth,
                    targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets),
                    dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, dsv),
                    samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, samples),
                    topo: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PRIMITIVE_TOPOLOGY, topo),
                    strip: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_IB_STRIP_CUT_VALUE, strip),
                };
                let desc = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of_val(&stream),
                    pPipelineStateSubobjectStream: (&raw mut stream).cast(),
                };
                match device.cast::<ID3D12Device2>() {
                    // SAFETY: whole subobjects pointing at live data.
                    Ok(dev2) => unsafe { dev2.CreatePipelineState::<ID3D12PipelineState>(&desc) }
                        .err()
                        .map(|e| e.code().0)
                        .unwrap_or(0),
                    Err(_) => -1,
                }
            }};
        }
        let hr = match depth1 {
            Some(mut d) => {
                if v == 10 {
                    d.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
                }
                attempt!(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL1, d))
            }
            None if v == 10 => {
                let mut d = g.depth;
                d.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS;
                attempt!(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, d))
            }
            None => attempt!(Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, g.depth)),
        };
        tracing::warn!(variant = name, hr, "mesh state bisect");
        out.push((name, hr));
    }
    out
}

/// RUN56-3 graphics state bisect（本轮按指令保持关闭）。
#[allow(dead_code)]
fn bisect_graphics(
    device: &ID3D12Device,
    root: &ID3D12RootSignature,
    vs: D3D12_SHADER_BYTECODE,
    ps: D3D12_SHADER_BYTECODE,
    g: &GraphicsState,
) -> Vec<(&'static str, i32)> {
    const NAMES: [&str; 11] = [
        "V0 baseline",
        "V1 ps_none",
        "V2 dsv_unknown",
        "V3 blend_off",
        "V4 mask_zero",
        "V5 rt_one",
        "V6 rtf_28",
        "V7 samples_1x0",
        "V8 topo_3",
        "V9 strip_off",
        "V10 depth_always",
    ];
    let mut out = Vec::new();
    for (v, name) in NAMES.into_iter().enumerate() {
        let mut blend = host_blend(&g.blend, &g.targets);
        let mut raster = g.rasterizer;
        let mut targets = g.targets;
        let mut dsv = g.depth_format;
        let mut samples = g.samples;
        let mut ps_v = ps;
        let mut topo = g.topology;
        let mut strip = g.strip_cut;
        let mut depth = g.depth;
        match v {
            1 => ps_v = D3D12_SHADER_BYTECODE::default(),
            2 => dsv = DXGI_FORMAT_UNKNOWN,
            3 => {
                for t in blend.RenderTarget.iter_mut() {
                    t.BlendEnable = windows::core::BOOL(0);
                }
            }
            4 => {
                for t in blend.RenderTarget.iter_mut() {
                    t.RenderTargetWriteMask = 0;
                }
            }
            5 => {
                for f in targets.RTFormats.iter_mut().skip(1) {
                    *f = DXGI_FORMAT_UNKNOWN;
                }
            }
            6 => {
                for f in targets.RTFormats.iter_mut() {
                    *f = DXGI_FORMAT(28);
                }
            }
            7 => samples = DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            8 => topo = D3D12_PRIMITIVE_TOPOLOGY_TYPE(3),
            9 => strip = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED,
            10 => depth.DepthFunc = D3D12_COMPARISON_FUNC_ALWAYS,
            _ => {}
        }
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            // SAFETY: a borrowed pointer the description never releases.
            pRootSignature: unsafe { std::mem::transmute_copy(&root) },
            VS: vs,
            PS: ps_v,
            InputLayout: D3D12_INPUT_LAYOUT_DESC {
                pInputElementDescs: g.inputs.as_ptr(),
                NumElements: g.inputs.len() as u32,
            },
            IBStripCutValue: strip,
            PrimitiveTopologyType: topo,
            BlendState: blend,
            SampleMask: g.sample_mask,
            RasterizerState: raster,
            DepthStencilState: depth,
            NumRenderTargets: targets.NumRenderTargets,
            RTVFormats: targets.RTFormats,
            DSVFormat: dsv,
            SampleDesc: samples,
            ..Default::default()
        };
        // SAFETY: the description points at live data.
        let r = unsafe { device.CreateGraphicsPipelineState::<ID3D12PipelineState>(&desc) };
        let hr = r.as_ref().err().map(|e| e.code().0).unwrap_or(0);
        tracing::warn!(variant = name, hr, "graphics state bisect");
        drop(r);
        out.push((name, hr));
    }
    out
}

/// The bytes of shader code (none for an absent stage).
fn code_bytes(code: &D3D12_SHADER_BYTECODE) -> Vec<u8> {
    if code.pShaderBytecode.is_null() {
        return Vec::new();
    }
    // SAFETY: a translation's own bytes, alive while its shader is.
    unsafe { std::slice::from_raw_parts(code.pShaderBytecode.cast::<u8>(), code.BytecodeLength) }
        .to_vec()
}

fn root_signature(
    device: &ID3D12Device,
    params: &[D3D12_ROOT_PARAMETER1],
    samplers: &[D3D12_STATIC_SAMPLER_DESC],
    compute: bool,
) -> windows::core::Result<(ID3D12RootSignature, Vec<u8>)> {
    let input = if compute {
        D3D12_ROOT_SIGNATURE_FLAG_NONE
    } else {
        D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
    };
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: windows::Win32::Graphics::Direct3D12::D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: input
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in
    // full before it is released.
    unsafe {
        let mut blob: Option<ID3DBlob> = None;
        let mut error: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut blob, Some(&mut error)) {
            if let Some(error) = error {
                let text = std::slice::from_raw_parts(
                    error.GetBufferPointer().cast::<u8>(),
                    error.GetBufferSize(),
                );
                tracing::warn!("root signature: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let blob = blob.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(blob.GetBufferPointer().cast::<u8>(), blob.GetBufferSize());
        Ok((device.CreateRootSignature(0, bytes)?, bytes.to_vec()))
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn targets(formats: &[DXGI_FORMAT]) -> D3D12_RT_FORMAT_ARRAY {
        let mut t = D3D12_RT_FORMAT_ARRAY {
            NumRenderTargets: formats.len() as u32,
            ..Default::default()
        };
        t.RTFormats[..formats.len()].copy_from_slice(formats);
        t
    }

    fn blending(independent: bool) -> D3D12_BLEND_DESC {
        let mut b = GraphicsState::default().blend;
        b.IndependentBlendEnable = independent.into();
        for t in &mut b.RenderTarget {
            t.BlendEnable = true.into();
            t.SrcBlend = D3D12_BLEND_SRC_ALPHA;
            t.DestBlend = D3D12_BLEND_INV_SRC_ALPHA;
        }
        b
    }

    #[test]
    fn integer_targets_do_not_blend() {
        let t = targets(&[
            DXGI_FORMAT_R8G8B8A8_UNORM,
            DXGI_FORMAT_R16G16B16A16_FLOAT,
            DXGI_FORMAT_R8_UINT,
        ]);
        for independent in [false, true] {
            let host = host_blend(&blending(independent), &t);
            assert!(host.IndependentBlendEnable.as_bool());
            assert!(host.RenderTarget[0].BlendEnable.as_bool());
            assert!(host.RenderTarget[1].BlendEnable.as_bool());
            assert!(!host.RenderTarget[2].BlendEnable.as_bool());
            // The rest of the target's state is the title's.
            assert_eq!(host.RenderTarget[2].SrcBlend, D3D12_BLEND_SRC_ALPHA);
            assert_eq!(host.RenderTarget[0].DestBlend, D3D12_BLEND_INV_SRC_ALPHA);
        }
    }

    #[test]
    fn blend_states_without_integer_blending_are_kept() {
        // No integer target.
        let b = blending(false);
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R11G11B10_FLOAT]);
        assert_eq!(host_blend(&b, &t), b);
        // An integer target that does not blend.
        let mut b = blending(true);
        b.RenderTarget[1].BlendEnable = false.into();
        let t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM, DXGI_FORMAT_R32_UINT]);
        assert_eq!(host_blend(&b, &t), b);
        // Integer formats past the targets in use.
        let mut t = targets(&[DXGI_FORMAT_R8G8B8A8_UNORM]);
        t.RTFormats[1] = DXGI_FORMAT_R8_UINT;
        assert_eq!(host_blend(&blending(false), &t), blending(false));
    }
}
