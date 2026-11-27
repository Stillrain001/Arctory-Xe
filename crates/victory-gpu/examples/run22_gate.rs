//! RUN22 gate: does this device accept a pixel shader that reads plain
//! interpolants but declares nothing about barycentrics?
//!
//! Every shader here is authored by us and compiled by the same dxc at run
//! time, so a signature mismatch between blobs produced elsewhere cannot
//! explain a failure. The root signature is empty (no CBV/SRV/sampler), so
//! no binding mismatch can either. What is left is the device's opinion of
//! the shader itself.

use std::path::{Path, PathBuf};
use std::process::Command;

use windows::core::{Interface, Result};
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

const DXC_CANDIDATES: [&str; 3] = [
    r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.26100.0\x64\dxc.exe",
    r"C:\Program Files (x86)\Windows Kits\10\bin\10.0.19041.0\x64\dxc.exe",
    "dxc.exe",
];

const VS_SRC: &str = r#"
struct VSOut {
    float4 pos : SV_Position;
    float4 t0  : TEXCOORD0;
    float4 t1  : TEXCOORD1;
    float4 t2  : TEXCOORD2;
    float4 t3  : TEXCOORD3;
};
VSOut main(uint id : SV_VertexID) {
    VSOut o;
    o.pos = float4((id == 1) ? 3.0 : -1.0, (id == 2) ? 3.0 : -1.0, 0.0, 1.0);
    o.t0 = float4(1.0, 0.25, 0.0, 1.0);
    o.t1 = float4(0.0, 1.0, 0.5, 1.0);
    o.t2 = float4(0.75, 0.0, 1.0, 1.0);
    o.t3 = float4(1.0, 1.0, 1.0, 1.0);
    return o;
}
"#;

const MS_SRC: &str = r#"
struct VSOut {
    float4 pos : SV_Position;
    float4 t0  : TEXCOORD0;
    float4 t1  : TEXCOORD1;
    float4 t2  : TEXCOORD2;
    float4 t3  : TEXCOORD3;
};
[numthreads(1, 1, 1)]
[outputtopology("triangle")]
void main(out vertices VSOut verts[3], out indices uint3 tris[1]) {
    SetMeshOutputCounts(3, 1);
    for (uint i = 0; i < 3; ++i) {
        verts[i].pos = float4((i == 1) ? 3.0 : -1.0, (i == 2) ? 3.0 : -1.0, 0.0, 1.0);
        verts[i].t0 = float4(1.0, 0.25, 0.0, 1.0);
        verts[i].t1 = float4(0.0, 1.0, 0.5, 1.0);
        verts[i].t2 = float4(0.75, 0.0, 1.0, 1.0);
        verts[i].t3 = float4(1.0, 1.0, 1.0, 1.0);
    }
    tris[0] = uint3(0, 1, 2);
}
"#;

const PS_IN1: &str = r#"
struct PSIn { float4 pos : SV_Position; float4 t0 : TEXCOORD0; };
float4 main(PSIn i) : SV_Target { return i.t0; }
"#;

const PS_IN4: &str = r#"
struct PSIn { float4 pos : SV_Position;
              float4 t0 : TEXCOORD0;
              float4 t1 : TEXCOORD1;
              float4 t2 : TEXCOORD2;
              float4 t3 : TEXCOORD3; };
float4 main(PSIn i) : SV_Target { return i.t0 + i.t1 + i.t2 + i.t3; }
"#;

const PS_FF: &str = r#"
struct PSIn { float4 pos : SV_Position; float4 t0 : TEXCOORD0; uint ff : SV_IsFrontFace; };
float4 main(PSIn i) : SV_Target { return i.t0 + float4((float)i.ff, 0.0, 0.0, 0.0); }
"#;

const PS_BARY: &str = r#"
struct PSIn { float4 pos : SV_Position; float3 b : SV_Barycentrics; };
float4 main(PSIn i) : SV_Target { return float4(i.b, 1.0); }
"#;

const PS_ZERO: &str = r#"
float4 main(float4 pos : SV_Position) : SV_Target { return float4(1.0, 0.0, 0.0, 1.0); }
"#;

fn mkerr(e: windows::core::Error) -> windows::core::Error {
    windows::core::Error::new(E_FAIL, &*format!("{} ({:#x})", e.message(), e.code().0 as u32))
}

fn hex(v: u32) -> String {
    format!("{v:#x}")
}

// ---------------------------------------------------------------- dxc

fn find_dxc() -> Option<PathBuf> {
    for c in DXC_CANDIDATES {
        if Path::new(c).is_file() {
            return Some(PathBuf::from(c));
        }
    }
    let path = std::env::var_os("PATH")?;
    for dir in std::env::split_paths(&path) {
        let p = dir.join("dxc.exe");
        if p.is_file() {
            return Some(p);
        }
    }
    None
}

fn out_dir() -> Result<PathBuf> {
    let d = std::env::temp_dir().join("run22_gate");
    std::fs::create_dir_all(&d).map_err(|e| windows::core::Error::new(E_FAIL, &*format!("{e}")))?;
    Ok(d)
}

fn compile(dxc: &Path, name: &str, target: &str, src: &str, dir: &Path) -> Result<Vec<u8>> {
    let hlsl = dir.join(format!("{name}.hlsl"));
    let out = dir.join(format!("{name}.dxil"));
    std::fs::write(&hlsl, src).map_err(|e| windows::core::Error::new(E_FAIL, &*format!("{e}")))?;
    let _ = std::fs::remove_file(&out);
    let o = Command::new(dxc)
        .arg("-T")
        .arg(target)
        .arg("-E")
        .arg("main")
        .arg("-Fo")
        .arg(&out)
        .arg(&hlsl)
        .output()
        .map_err(|e| windows::core::Error::new(E_FAIL, &*format!("dxc: {e}")))?;
    if !o.status.success() {
        let text = format!(
            "{}{}",
            String::from_utf8_lossy(&o.stdout),
            String::from_utf8_lossy(&o.stderr)
        );
        let one = text.lines().find(|l| !l.trim().is_empty()).unwrap_or("dxc failed");
        return Err(windows::core::Error::new(E_FAIL, &*format!("{name}: {one}")));
    }
    std::fs::read(&out).map_err(|e| windows::core::Error::new(E_FAIL, &*format!("{name}.dxil: {e}")))
}

// ---------------------------------------------------------------- device

fn pick_adapter() -> Result<IDXGIAdapter1> {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let factory: IDXGIFactory6 =
            CreateDXGIFactory2::<IDXGIFactory6>(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut found = None;
        let mut i = 0u32;
        while i < 16 {
            let Ok(a) = factory.EnumAdapters1(i) else { break };
            let d = a.GetDesc1().unwrap_or_default();
            let software = d.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            if d.VendorId == 0x8086 && !software && found.is_none() {
                found = Some(a);
            }
            i += 1;
        }
        found.ok_or_else(|| windows::core::Error::new(E_FAIL, "no Intel (0x8086) adapter"))
    }
}

fn make_device(a: &IDXGIAdapter) -> Result<ID3D12Device> {
    let mut d: Option<ID3D12Device> = None;
    // SAFETY: live adapter, feature level D3D12 accepts.
    unsafe { D3D12CreateDevice(a, D3D_FEATURE_LEVEL_11_0, &mut d)? };
    d.ok_or_else(|| windows::core::Error::new(E_FAIL, "no device"))
}

fn device() -> Result<ID3D12Device> {
    let a: IDXGIAdapter = pick_adapter()?.cast().map_err(mkerr)?;
    make_device(&a)
}

fn device_warp() -> Result<ID3D12Device> {
    // SAFETY: plain DXGI calls.
    let a: IDXGIAdapter1 = unsafe {
        let f: IDXGIFactory4 = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?;
        f.EnumWarpAdapter::<IDXGIAdapter1>()?
    };
    let a: IDXGIAdapter = a.cast().map_err(mkerr)?;
    make_device(&a)
}

// ---------------------------------------------------------------- roots

enum Params {
    /// The empty signature the pack asks for.
    None,
    /// run21's mesh signature shape (one root CBV at b0 space 0): used only to
    /// tell whether an empty signature is what a mesh pipeline rejects here.
    Cbv,
}

fn root_signature(dev: &ID3D12Device, params: &Params, heap_flags: bool) -> Result<ID3D12RootSignature> {
    let cbv = D3D12_ROOT_PARAMETER1 {
        ParameterType: D3D12_ROOT_PARAMETER_TYPE_CBV,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: 0,
                RegisterSpace: 0,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    let params_vec: Vec<D3D12_ROOT_PARAMETER1> = match params {
        Params::None => Vec::new(),
        Params::Cbv => vec![cbv],
    };
    let mut flags = D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT;
    if heap_flags {
        flags |= D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
            | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED;
    }
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params_vec.len() as u32,
                pParameters: params_vec.as_ptr(),
                NumStaticSamplers: 0,
                pStaticSamplers: std::ptr::null(),
                Flags: flags,
            },
        },
    };
    // SAFETY: the description points at live locals; the blob is read in full.
    unsafe {
        let mut sig: Option<ID3DBlob> = None;
        let mut e: Option<ID3DBlob> = None;
        if let Err(x) = D3D12SerializeVersionedRootSignature(&desc, &mut sig, Some(&mut e)) {
            if let Some(b) = e {
                let t = std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize());
                eprintln!("root signature: {}", String::from_utf8_lossy(t));
            }
            return Err(mkerr(x));
        }
        let b = sig.ok_or_else(windows::core::Error::empty)?;
        let bytes = std::slice::from_raw_parts(b.GetBufferPointer().cast::<u8>(), b.GetBufferSize());
        dev.CreateRootSignature(0, bytes)
    }
}

// ---------------------------------------------------------------- pipelines

fn blend() -> D3D12_BLEND_DESC {
    let mut b = D3D12_BLEND_DESC::default();
    for t in &mut b.RenderTarget {
        t.BlendEnable = false.into();
        t.SrcBlend = D3D12_BLEND_ONE;
        t.DestBlend = D3D12_BLEND_ZERO;
        t.BlendOp = D3D12_BLEND_OP_ADD;
        t.SrcBlendAlpha = D3D12_BLEND_ONE;
        t.DestBlendAlpha = D3D12_BLEND_ZERO;
        t.BlendOpAlpha = D3D12_BLEND_OP_ADD;
        t.LogicOp = D3D12_LOGIC_OP_NOOP;
        t.RenderTargetWriteMask = 0x0f;
    }
    b
}

fn raster() -> D3D12_RASTERIZER_DESC {
    D3D12_RASTERIZER_DESC {
        FillMode: D3D12_FILL_MODE_SOLID,
        CullMode: D3D12_CULL_MODE_NONE,
        FrontCounterClockwise: false.into(),
        DepthBias: 0,
        DepthBiasClamp: 0.0,
        SlopeScaledDepthBias: 0.0,
        DepthClipEnable: true.into(),
        MultisampleEnable: false.into(),
        AntialiasedLineEnable: false.into(),
        ForcedSampleCount: 0,
        ConservativeRaster: D3D12_CONSERVATIVE_RASTERIZATION_MODE_OFF,
    }
}

fn depth() -> D3D12_DEPTH_STENCIL_DESC {
    D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: false.into(),
        DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
        DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        StencilEnable: false.into(),
        ..Default::default()
    }
}

fn targets() -> D3D12_RT_FORMAT_ARRAY {
    let mut t = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: 1,
        ..Default::default()
    };
    t.RTFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    t
}

fn samples() -> DXGI_SAMPLE_DESC {
    DXGI_SAMPLE_DESC { Count: 1, Quality: 0 }
}

/// Vertex pipeline through the classic description. `ps` of `None` is the
/// VS-only control.
fn pso_vs(dev: &ID3D12Device, vs: &[u8], ps: Option<&[u8]>) -> Result<()> {
    let root = root_signature(dev, &Params::None, false)?;
    let vb = D3D12_SHADER_BYTECODE {
        pShaderBytecode: vs.as_ptr().cast(),
        BytecodeLength: vs.len(),
    };
    let pb = ps.map(|p| D3D12_SHADER_BYTECODE {
        pShaderBytecode: p.as_ptr().cast(),
        BytecodeLength: p.len(),
    });
    let mut desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC::default();
    desc.pRootSignature = std::mem::ManuallyDrop::new(Some(root.clone()));
    desc.VS = vb;
    desc.PS = pb.unwrap_or_default();
    desc.BlendState = blend();
    desc.SampleMask = u32::MAX;
    desc.RasterizerState = raster();
    desc.DepthStencilState = depth();
    desc.InputLayout = D3D12_INPUT_LAYOUT_DESC::default();
    desc.IBStripCutValue = D3D12_INDEX_BUFFER_STRIP_CUT_VALUE_DISABLED;
    desc.PrimitiveTopologyType = D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE;
    desc.NumRenderTargets = 1;
    desc.SampleDesc = samples();
    desc.DSVFormat = DXGI_FORMAT_UNKNOWN;
    desc.NodeMask = 0;
    desc.CachedPSO = D3D12_CACHED_PIPELINE_STATE::default();
    desc.Flags = D3D12_PIPELINE_STATE_FLAG_NONE;
    desc.RTVFormats[0] = DXGI_FORMAT_R8G8B8A8_UNORM;
    // SAFETY: the description points at live data for the whole call.
    unsafe {
        let device: ID3D12Device2 = dev.cast().map_err(mkerr)?;
        let pso: ID3D12PipelineState = device.CreateGraphicsPipelineState(&desc)?;
        drop(pso);
    }
    Ok(())
}

#[repr(C, align(8))]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

#[repr(C, align(8))]
struct StreamMesh {
    root: Sub<*mut core::ffi::c_void>,
    ms: Sub<D3D12_SHADER_BYTECODE>,
    ps: Sub<D3D12_SHADER_BYTECODE>,
    blend: Sub<D3D12_BLEND_DESC>,
    mask: Sub<u32>,
    raster: Sub<D3D12_RASTERIZER_DESC>,
    depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
    targets: Sub<D3D12_RT_FORMAT_ARRAY>,
    dsv: Sub<DXGI_FORMAT>,
    samples: Sub<DXGI_SAMPLE_DESC>,
}

#[repr(C, align(8))]
struct StreamMeshNoPs {
    root: Sub<*mut core::ffi::c_void>,
    ms: Sub<D3D12_SHADER_BYTECODE>,
    blend: Sub<D3D12_BLEND_DESC>,
    mask: Sub<u32>,
    raster: Sub<D3D12_RASTERIZER_DESC>,
    depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
    targets: Sub<D3D12_RT_FORMAT_ARRAY>,
    dsv: Sub<DXGI_FORMAT>,
    samples: Sub<DXGI_SAMPLE_DESC>,
}

/// Mesh pipeline. `ps` of `None` omits the PS subobject entirely.
fn pso_mesh(
    dev: &ID3D12Device,
    ms: &[u8],
    ps: Option<&[u8]>,
    params: &Params,
    heap_flags: bool,
) -> Result<()> {
    let root = root_signature(dev, params, heap_flags)?;
    let mb = D3D12_SHADER_BYTECODE {
        pShaderBytecode: ms.as_ptr().cast(),
        BytecodeLength: ms.len(),
    };
    let pb = ps.map(|p| D3D12_SHADER_BYTECODE {
        pShaderBytecode: p.as_ptr().cast(),
        BytecodeLength: p.len(),
    });
    // SAFETY: the stream points at live data for the whole call.
    unsafe {
        let device: ID3D12Device2 = dev.cast().map_err(mkerr)?;
        match pb {
            Some(pb) => {
                let s = StreamMesh {
                    root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
                    ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, mb),
                    ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, pb),
                    blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend()),
                    mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
                    raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster()),
                    depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, depth()),
                    targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets()),
                    dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT_UNKNOWN),
                    samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, samples()),
                };
                let d = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: std::mem::size_of_val(&s),
                    pPipelineStateSubobjectStream: (&raw const s).cast_mut().cast(),
                };
                let pso = device.CreatePipelineState::<ID3D12PipelineState>(&d)?;
                drop(s);
                drop(pso);
            }
            None => {
                let s = StreamMeshNoPs {
                    root: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE, root.as_raw()),
                    ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, mb),
                    blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend()),
                    mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
                    raster: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER, raster()),
                    depth: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL, depth()),
                    targets: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS, targets()),
                    dsv: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT, DXGI_FORMAT_UNKNOWN),
                    samples: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC, samples()),
                };
                let d = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: std::mem::size_of_val(&s),
                    pPipelineStateSubobjectStream: (&raw const s).cast_mut().cast(),
                };
                let pso: ID3D12PipelineState = device.CreatePipelineState(&d)?;
                drop(s);
                drop(pso);
            }
        }
    }
    Ok(())
}

fn report(label: &str, r: Result<()>) {
    match r {
        Ok(()) => println!("{label}\tok\thresult=0x0\tdetail=-"),
        Err(e) => println!(
            "{label}\tfail\thresult={}\tdetail={}",
            hex(e.code().0 as u32),
            e.message().replace(['\t', '\n'], " ")
        ),
    }
}

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match run(&args) {
        Ok(c) => c,
        Err(e) => {
            eprintln!("gate error: {e} (hr={})", hex(e.code().0 as u32));
            2
        }
    };
    std::process::exit(code);
}

fn run(args: &[String]) -> Result<i32> {
    let label = args
        .iter()
        .position(|a| a == "--label")
        .and_then(|i| args.get(i + 1))
        .cloned();
    let all = args.iter().any(|a| a == "--all");
    let warp = args.iter().any(|a| a == "--warp");
    let dxc = find_dxc()
        .ok_or_else(|| windows::core::Error::new(E_FAIL, "no dxc.exe (see DXC_CANDIDATES / PATH)"))?;
    println!("dxc={}", dxc.display());
    let dir = out_dir()?;
    let vs = compile(&dxc, "vs", "vs_6_6", VS_SRC, &dir)?;
    let ps_in1 = compile(&dxc, "ps_in1", "ps_6_6", PS_IN1, &dir)?;
    let ps_in4 = compile(&dxc, "ps_in4", "ps_6_6", PS_IN4, &dir)?;
    let ps_ff = compile(&dxc, "ps_frontface", "ps_6_6", PS_FF, &dir)?;
    let ps_bary = compile(&dxc, "ps_bary", "ps_6_6", PS_BARY, &dir)?;
    let ps_zero = compile(&dxc, "ps_zero", "ps_6_6", PS_ZERO, &dir)?;
    let ms = compile(&dxc, "ms", "ms_6_6", MS_SRC, &dir)?;
    let dev = if warp { device_warp()? } else { device()? };
    eprintln!(
        "device={} bytes: vs={} ps_in1={} ps_in4={} ps_ff={} ps_bary={} ps_zero={} ms={}",
        if warp { "warp" } else { "intel" },
        vs.len(),
        ps_in1.len(),
        ps_in4.len(),
        ps_ff.len(),
        ps_bary.len(),
        ps_zero.len(),
        ms.len()
    );
    let want = |n: &str| all || label.as_deref() == Some(n) || label.is_none();

    // The pack's cases: vertex pipeline, our VS, our PS.
    if want("control") {
        report("control", pso_vs(&dev, &vs, None));
    }
    if want("in1") {
        report("in1", pso_vs(&dev, &vs, Some(&ps_in1)));
    }
    if want("in4") {
        report("in4", pso_vs(&dev, &vs, Some(&ps_in4)));
    }
    if want("frontface") {
        report("frontface", pso_vs(&dev, &vs, Some(&ps_ff)));
    }
    if want("authored_bary") {
        report("authored_bary", pso_vs(&dev, &vs, Some(&ps_bary)));
    }

    // The same shaders in a mesh pipeline: our real target shape.
    if want("mesh_only") {
        report("mesh_only", pso_mesh(&dev, &ms, None, &Params::None, false));
    }
    if want("mesh_zero") {
        report("mesh_zero", pso_mesh(&dev, &ms, Some(&ps_zero), &Params::None, false));
    }
    if want("mesh_in1") {
        report("mesh_in1", pso_mesh(&dev, &ms, Some(&ps_in1), &Params::None, false));
    }
    if want("mesh_in4") {
        report("mesh_in4", pso_mesh(&dev, &ms, Some(&ps_in4), &Params::None, false));
    }
    if want("mesh_bary") {
        report("mesh_bary", pso_mesh(&dev, &ms, Some(&ps_bary), &Params::None, false));
    }
    if want("mesh_only_run21sig") {
        report("mesh_only_run21sig", pso_mesh(&dev, &ms, None, &Params::Cbv, true));
    }

    // An external mesh blob: separates "our mesh shader" from "our mesh
    // pipeline shape".
    if let Some(i) = args.iter().position(|a| a == "--ms-blob") {
        if let Some(p) = args.get(i + 1) {
            match std::fs::read(p) {
                Ok(b) => report("mesh_ext", pso_mesh(&dev, &b, None, &Params::Cbv, true)),
                Err(e) => eprintln!("--ms-blob {p}: {e}"),
            }
        }
    }
    let _ = E_INVALIDARG;
    Ok(0)
}
