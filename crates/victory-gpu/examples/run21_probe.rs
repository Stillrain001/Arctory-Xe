//! RUN21: a standalone D3D12 probe for mesh-pipeline question.
//!
//! Subcommands:
//!   caps                                            device capabilities
//!   blob --file <dxbc>                              container / signature / PSV0 dump
//!   pso --ms <dxbc> [--ps <dxbc>] --label <name>    create one mesh PSO
//!   batch --pairs <tsv> --dump <dir>                one line per pair
//!
//! The PSO is built with the same subobject set as `pipeline::host`'s
//! mesh branch (see `stream_pipeline` there); only the MS/PS bytecode is
//! taken from the files.

use std::collections::BTreeMap;
use std::ffi::c_void;
use std::path::{Path, PathBuf};

use windows::core::{Interface, Result};
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Foundation::{E_FAIL, E_INVALIDARG};
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

// ---------------------------------------------------------------- device

fn adapter_desc(adapter: &IDXGIAdapter1) -> DXGI_ADAPTER_DESC1 {
    // SAFETY: a plain adapter query on a live adapter.
    unsafe { adapter.GetDesc1().unwrap_or_default() }
}

fn pick_adapter() -> Result<IDXGIAdapter1> {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut found = None;
        let mut seen = Vec::new();
        let mut i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            let desc = adapter_desc(&adapter);
            let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(128);
            let name = String::from_utf16_lossy(&desc.Description[..end]);
            seen.push(format!(
                "  vendor=0x{:04x} device=0x{:04x} flags=0x{:x} {:?}",
                desc.VendorId, desc.DeviceId, desc.Flags, name
            ));
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            if desc.VendorId == 0x8086 && !software && found.is_none() {
                found = Some(adapter);
            }
            i += 1;
            if i > 16 {
                break;
            }
        }
        match found {
            Some(a) => Ok(a),
            None => {
                eprintln!("no Intel (0x8086) adapter; adapters seen:");
                for s in seen {
                    eprintln!("{s}");
                }
                Err(windows::core::Error::empty())
            }
        }
    }
}

fn device(warp: bool) -> Result<ID3D12Device> {
    let adapter: IDXGIAdapter = if warp {
        // SAFETY: plain DXGI calls; the warp adapter is a software rasteriser
        // that supports barycentrics, so it tells "blob bad" from "card lacks".
        let f: IDXGIFactory4 = unsafe {
            CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?
        }
        .cast()
        .map_err(|e| windows::core::Error::new(E_FAIL, &*format!("{e}")))?;
        unsafe { f.EnumWarpAdapter() }
            .map_err(|e| windows::core::Error::new(E_FAIL, &*format!("{e}")))?    } else {
        pick_adapter()?.cast().map_err(|e| {
            windows::core::Error::new(E_FAIL, &*format!("{e}"))
        })?
    };
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a live adapter, a feature level D3D12 supports.
    unsafe { D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_11_0, &mut device)? };
    device.ok_or_else(windows::core::Error::empty)
}

fn hex(v: u32) -> String {
    format!("0x{v:x}")
}

fn caps(warp: bool) -> Result<()> {
    let dev = device(warp)?;
    // SAFETY: each query writes its own structure of its own size.
    unsafe {
        let mut o7 = D3D12_FEATURE_DATA_D3D12_OPTIONS7::default();
        let r7 = dev.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS7,
            (&raw mut o7).cast(),
            size_of_val(&o7) as u32,
        );
        let mut o3 = D3D12_FEATURE_DATA_D3D12_OPTIONS3::default();
        let r3 = dev.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS3,
            (&raw mut o3).cast(),
            size_of_val(&o3) as u32,
        );
        let mut o9 = D3D12_FEATURE_DATA_D3D12_OPTIONS9::default();
        let r9 = dev.CheckFeatureSupport(
            D3D12_FEATURE_D3D12_OPTIONS9,
            (&raw mut o9).cast(),
            size_of_val(&o9) as u32,
        );
        let levels = [
            D3D_FEATURE_LEVEL_12_2,
            D3D_FEATURE_LEVEL_12_1,
            D3D_FEATURE_LEVEL_12_0,
            D3D_FEATURE_LEVEL_11_0,
        ];
        let mut fl = D3D12_FEATURE_DATA_FEATURE_LEVELS {
            NumFeatureLevels: levels.len() as u32,
            pFeatureLevelsRequested: levels.as_ptr(),
            MaxSupportedFeatureLevel: D3D_FEATURE_LEVEL_11_0,
        };
        let rl = dev.CheckFeatureSupport(
            D3D12_FEATURE_FEATURE_LEVELS,
            (&raw mut fl).cast(),
            size_of_val(&fl) as u32,
        );
        println!("query_options7={}", r7.is_ok());
        println!(
            "MeshShaderTier={} ({})",
            o7.MeshShaderTier.0,
            hex(o7.MeshShaderTier.0 as u32)
        );
        println!(
            "AmplificationShaderTier={} (not in OPTIONS7; 1 means supported by the same tier)",
            o7.MeshShaderTier.0
        );
        println!("query_options3={}", r3.is_ok());
        println!(
            "BarycentricsSupported={} ({})",
            o3.BarycentricsSupported.as_bool(),
            if o3.BarycentricsSupported.as_bool() { 1 } else { 0 }
        );
        println!("query_options9={}", r9.is_ok());
        println!(
            "DerivativesInMeshAndAmplificationShadersSupported={} ({})",
            o9.DerivativesInMeshAndAmplificationShadersSupported.as_bool(),
            if o9.DerivativesInMeshAndAmplificationShadersSupported.as_bool() {
                1
            } else {
                0
            }
        );
        println!(
            "MeshShaderSupportsFullRangeRenderTargetArrayIndex={} ({})",
            o9.MeshShaderSupportsFullRangeRenderTargetArrayIndex.as_bool(),
            if o9.MeshShaderSupportsFullRangeRenderTargetArrayIndex.as_bool() {
                1
            } else {
                0
            }
        );
        println!("query_feature_levels={}", rl.is_ok());
        println!(
            "MaxFeatureLevel={} ({})",
            fl.MaxSupportedFeatureLevel.0,
            hex(fl.MaxSupportedFeatureLevel.0 as u32)
        );
        let removed = dev.GetDeviceRemovedReason().err().map_or(0, |e| e.code().0 as u32);
        println!("DeviceRemovedReason={} ({})", removed, hex(removed));
    }
    Ok(())
}

// ---------------------------------------------------------------- container

struct Chunk {
    name: String,
    offset: usize,
    size: usize,
}

fn chunks(bytes: &[u8]) -> Vec<Chunk> {
    let mut out = Vec::new();
    if bytes.len() < 32 || &bytes[0..4] != b"DXBC" {
        return out;
    }
    let count = u32::from_le_bytes(bytes[28..32].try_into().unwrap()) as usize;
    for i in 0..count {
        let at = 32 + 4 * i;
        if at + 4 > bytes.len() {
            break;
        }
        let off = u32::from_le_bytes(bytes[at..at + 4].try_into().unwrap()) as usize;
        if off + 8 > bytes.len() {
            continue;
        }
        let name = String::from_utf8_lossy(&bytes[off..off + 4]).to_string();
        let size =
            u32::from_le_bytes(bytes[off + 4..off + 8].try_into().unwrap()) as usize;
        out.push(Chunk { name, offset: off + 8, size });
    }
    out
}

fn part<'a>(bytes: &'a [u8], list: &[Chunk], name: &str) -> Option<&'a [u8]> {
    let c = list.iter().find(|c| c.name == name)?;
    bytes.get(c.offset..c.offset + c.size)
}

/// Element count from a signature part's first UINT, and the raw rows.
fn rows(part: &[u8]) -> Vec<&[u8]> {
    if part.len() < 8 {
        return Vec::new();
    }
    let n = u32::from_le_bytes(part[0..4].try_into().unwrap()) as usize;
    let stride = 32;
    (0..n)
        .filter_map(|i| {
            let at = 8 + stride * i;
            part.get(at..at + stride)
        })
        .collect()
}

fn row_sv(row: &[u8]) -> u32 {
    u32::from_le_bytes(row[12..16].try_into().unwrap())
}

fn row_reg(row: &[u8]) -> u32 {
    u32::from_le_bytes(row[20..24].try_into().unwrap())
}

/// A PSV0 binding: kind (1 sampler, 2 CBV), space, register.
fn psv_bindings(part: &[u8]) -> Vec<(u32, u32, u32)> {
    let mut out = Vec::new();
    if part.len() < 56 {
        return out;
    }
    let count = u32::from_le_bytes(part[52..56].try_into().unwrap()) as usize;
    let mut at = 56;
    if count > 0 {
        // The bindings are preceded by their own struct size.
        at += 4;
        for _ in 0..count {
            if at + 24 > part.len() {
                break;
            }
            let kind = u32::from_le_bytes(part[at..at + 4].try_into().unwrap());
            let space = u32::from_le_bytes(part[at + 4..at + 8].try_into().unwrap());
            let reg = u32::from_le_bytes(part[at + 8..at + 12].try_into().unwrap());
            out.push((kind, space, reg));
            at += 24;
        }
    }
    out
}

fn blob(path: &Path) -> Result<(Vec<u8>, Vec<Chunk>)> {
    let bytes = std::fs::read(path)
        .map_err(|e| windows::core::Error::new(E_FAIL, format!("{}: {e}", path.display())))?;
    let list = chunks(&bytes);
    if list.is_empty() {
        return Err(windows::core::Error::new(
            E_FAIL,
            format!("{} is not a DXBC container", path.display()),
        ));
    }
    Ok((bytes, list))
}

fn cmd_blob(path: &Path) -> Result<()> {
    let (bytes, list) = blob(path)?;
    println!("file={}", path.display());
    println!("magic={:?}", String::from_utf8_lossy(&bytes[0..4]));
    println!("total_size={}", bytes.len());
    for c in &list {
        println!("chunk={} offset={} size={}", c.name, c.offset, c.size);
    }
    for name in ["ISG1", "OSG1", "PSG1"] {
        if let Some(p) = part(&bytes, &list, name) {
            let r = rows(p);
            println!("{name}_elements={}", r.len());
            for (i, row) in r.iter().take(3).enumerate() {
                let hex: String = row.iter().map(|b| format!("{b:02x}")).collect();
                println!("{name}_row{i}={hex}");
            }
        }
    }
    if let Some(p) = part(&bytes, &list, "PSV0") {
        let n = (p.len() / 4).min(16);
        let vals: Vec<String> = p[..n * 4]
            .chunks(4)
            .map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap())))
            .collect();
        println!("PSV0_first16_uint={}", vals.join(" "));
        let b = psv_bindings(p);
        println!(
            "PSV0_bindings={}",
            b.iter()
                .map(|(k, s, r)| format!("kind{k}:{s},{r}"))
                .collect::<Vec<_>>()
                .join(" ")
        );
        println!(
            "PSV0_input_count={}",
            p.get(4 + 28).copied().unwrap_or(0)
        );
    }
    if let Some(p) = part(&bytes, &list, "SFI0") {
        let n = (p.len() / 4).min(2);
        let vals: Vec<String> = p[..n * 4]
            .chunks(4)
            .map(|c| format!("{:08x}", u32::from_le_bytes(c.try_into().unwrap())))
            .collect();
        println!("SFI0_first2_uint={}", vals.join(" "));
    }
    Ok(())
}

// ---------------------------------------------------------------- PSO

#[repr(C, align(8))]
#[allow(dead_code)]
struct Sub<T>(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE, T);

#[repr(C, align(8))]
struct StreamWithPs {
    root: Sub<*mut c_void>,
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
struct StreamVsWithPs {
    root: Sub<*mut c_void>,
    vs: Sub<D3D12_SHADER_BYTECODE>,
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
struct StreamNoPs {
    root: Sub<*mut c_void>,
    ms: Sub<D3D12_SHADER_BYTECODE>,
    blend: Sub<D3D12_BLEND_DESC>,
    mask: Sub<u32>,
    raster: Sub<D3D12_RASTERIZER_DESC>,
    depth: Sub<D3D12_DEPTH_STENCIL_DESC>,
    targets: Sub<D3D12_RT_FORMAT_ARRAY>,
    dsv: Sub<DXGI_FORMAT>,
    samples: Sub<DXGI_SAMPLE_DESC>,
}

fn blend_desc() -> D3D12_BLEND_DESC {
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

fn raster_desc() -> D3D12_RASTERIZER_DESC {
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

fn depth_desc() -> D3D12_DEPTH_STENCIL_DESC {
    D3D12_DEPTH_STENCIL_DESC {
        DepthEnable: false.into(),
        DepthWriteMask: D3D12_DEPTH_WRITE_MASK_ZERO,
        DepthFunc: D3D12_COMPARISON_FUNC_ALWAYS,
        StencilEnable: false.into(),
        ..Default::default()
    }
}

fn targets(n: u32) -> D3D12_RT_FORMAT_ARRAY {
    let mut t = D3D12_RT_FORMAT_ARRAY {
        NumRenderTargets: n,
        ..Default::default()
    };
    for i in 0..(n as usize).min(8) {
        t.RTFormats[i] = DXGI_FORMAT_R8G8B8A8_UNORM;
    }
    t
}

/// Target count a pixel shader writes: dearest SV_Target index plus one.
fn target_count(ps: &[u8], list: &[Chunk]) -> u32 {
    let Some(p) = part(ps, list, "OSG1") else {
        return 1;
    };
    let mut max = None;
    for row in rows(p) {
        if row_sv(&row) == 64 {
            let idx = u32::from_le_bytes(row[8..12].try_into().unwrap());
            max = Some(max.map_or(idx, |m: u32| m.max(idx)));
        }
    }
    max.map_or(1, |m| m + 1)
}

/// The root signature the translated shaders' own bindings imply: a root
/// CBV per (space, register) a blob declares as a CBV, a static sampler per
/// sampler register. Root CBVs carry no size, so the probe needs no
/// per-shader constant-buffer sizes.
fn make_root(
    dev: &ID3D12Device,
    stages: &[(&[u8], &[Chunk], D3D12_SHADER_VISIBILITY)],
) -> Result<ID3D12RootSignature> {
    let mut params: Vec<D3D12_ROOT_PARAMETER1> = Vec::new();
    let mut samplers: Vec<D3D12_STATIC_SAMPLER_DESC> = Vec::new();
    // The translated shaders' fixed binding layout (`victory_shader::emit`):
    // user data at `b0` space 0, the title's own cbuffer/SRV/UAV at
    // `b`/`t`/`u<i>` space 1, the runtime stride table at `t0` space 2,
    // immediate samplers at `s<n>` space 0. Cover every register that layout
    // can use: a root descriptor carries no size, so no per-shader sizes are
    // needed, and a resource the blob does not read simply goes unused.
    let descriptor = |kind: D3D12_ROOT_PARAMETER_TYPE, space: u32, reg: u32| D3D12_ROOT_PARAMETER1 {
        ParameterType: kind,
        Anonymous: D3D12_ROOT_PARAMETER1_0 {
            Descriptor: D3D12_ROOT_DESCRIPTOR1 {
                ShaderRegister: reg,
                RegisterSpace: space,
                Flags: D3D12_ROOT_DESCRIPTOR_FLAG_DATA_VOLATILE,
            },
        },
        ShaderVisibility: D3D12_SHADER_VISIBILITY_ALL,
    };
    // `b0` space 0 is the per-stage user data block.
    params.push(descriptor(D3D12_ROOT_PARAMETER_TYPE_CBV, 0, 0));
    for reg in 0..4u32 {
        params.push(descriptor(D3D12_ROOT_PARAMETER_TYPE_CBV, 1, reg));
    }
    for reg in 0..4u32 {
        params.push(descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 1, reg));
    }
    for reg in 0..4u32 {
        params.push(descriptor(D3D12_ROOT_PARAMETER_TYPE_UAV, 1, reg));
    }
    params.push(descriptor(D3D12_ROOT_PARAMETER_TYPE_SRV, 2, 0));
    let mut seen_smp: BTreeMap<(u32, u32), D3D12_SHADER_VISIBILITY> = BTreeMap::new();
    for (bytes, list, vis) in stages {
        let Some(p) = part(bytes, list, "PSV0") else {
            continue;
        };
        for (kind, space, reg) in psv_bindings(p) {
            if kind == 1 {
                seen_smp.entry((space, reg)).or_insert(*vis);
            }
        }
    }
    if seen_smp.is_empty() {
        for reg in 0..8u32 {
            seen_smp.insert((0, reg), D3D12_SHADER_VISIBILITY_ALL);
        }
    }
    for ((space, reg), vis) in seen_smp {
        samplers.push(D3D12_STATIC_SAMPLER_DESC {
            Filter: D3D12_FILTER_MIN_MAG_MIP_LINEAR,
            AddressU: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressV: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            AddressW: D3D12_TEXTURE_ADDRESS_MODE_WRAP,
            MipLODBias: 0.0,
            MaxAnisotropy: 1,
            ComparisonFunc: D3D12_COMPARISON_FUNC_ALWAYS,
            BorderColor: D3D12_STATIC_BORDER_COLOR_TRANSPARENT_BLACK,
            MinLOD: 0.0,
            MaxLOD: f32::MAX,
            ShaderRegister: reg,
            RegisterSpace: space,
            ShaderVisibility: vis,
        });
    }
    let desc = D3D12_VERSIONED_ROOT_SIGNATURE_DESC {
        Version: D3D_ROOT_SIGNATURE_VERSION_1_1,
        Anonymous: D3D12_VERSIONED_ROOT_SIGNATURE_DESC_0 {
            Desc_1_1: D3D12_ROOT_SIGNATURE_DESC1 {
                NumParameters: params.len() as u32,
                pParameters: params.as_ptr(),
                NumStaticSamplers: samplers.len() as u32,
                pStaticSamplers: samplers.as_ptr(),
                Flags: D3D12_ROOT_SIGNATURE_FLAG_ALLOW_INPUT_ASSEMBLER_INPUT_LAYOUT
                    | D3D12_ROOT_SIGNATURE_FLAG_CBV_SRV_UAV_HEAP_DIRECTLY_INDEXED
                    | D3D12_ROOT_SIGNATURE_FLAG_SAMPLER_HEAP_DIRECTLY_INDEXED,
            },
        },
    };
    // SAFETY: the description points at live arrays; the blob is read in full.
    unsafe {
        let mut sig: Option<ID3DBlob> = None;
        let mut err: Option<ID3DBlob> = None;
        if let Err(e) = D3D12SerializeVersionedRootSignature(&desc, &mut sig, Some(&mut err)) {
            if let Some(err) = err {
                let text = std::slice::from_raw_parts(
                    err.GetBufferPointer().cast::<u8>(),
                    err.GetBufferSize(),
                );
                eprintln!("root signature: {}", String::from_utf8_lossy(text));
            }
            return Err(e);
        }
        let sig = sig.ok_or_else(windows::core::Error::empty)?;
        let bytes =
            std::slice::from_raw_parts(sig.GetBufferPointer().cast::<u8>(), sig.GetBufferSize());
        dev.CreateRootSignature(0, bytes)
    }
}

fn make_pso(dev: &ID3D12Device, ms: &[u8], ms_list: &[Chunk], ps: Option<(&[u8], &[Chunk])>) -> Result<()> {
    let mut stages: Vec<(&[u8], &[Chunk], D3D12_SHADER_VISIBILITY)> =
        vec![(ms, ms_list, D3D12_SHADER_VISIBILITY_MESH)];
    if let Some((p, l)) = ps {
        stages.push((p, l, D3D12_SHADER_VISIBILITY_PIXEL));
    }
    let root = make_root(dev, &stages)?;
    let n_targets = ps.map_or(1, |(p, l)| target_count(p, l));
    let ms_code = D3D12_SHADER_BYTECODE {
        pShaderBytecode: ms.as_ptr().cast(),
        BytecodeLength: ms.len(),
    };
    let ps_code = ps.map(|(p, _)| D3D12_SHADER_BYTECODE {
        pShaderBytecode: p.as_ptr().cast(),
        BytecodeLength: p.len(),
    });
    // SAFETY: the stream holds whole subobjects pointing at live data.
    unsafe {
        let device = dev.cast::<ID3D12Device2>()?;
        let desc = match ps_code {
            Some(ps_code) => {
                let stream = StreamWithPs {
                    root: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                        root.as_raw(),
                    ),
                    ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms_code),
                    ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps_code),
                    blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend_desc()),
                    mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
                    raster: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                        raster_desc(),
                    ),
                    depth: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
                        depth_desc(),
                    ),
                    targets: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                        targets(n_targets),
                    ),
                    dsv: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                        DXGI_FORMAT_UNKNOWN,
                    ),
                    samples: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                        DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                    ),
                };
                let d = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of_val(&stream),
                    pPipelineStateSubobjectStream: (&raw const stream).cast_mut().cast(),
                };
                let pso = device.CreatePipelineState::<ID3D12PipelineState>(&d)?;
                drop(stream);
                drop(pso);
            }
            None => {
                let stream = StreamNoPs {
                    root: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                        root.as_raw(),
                    ),
                    ms: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_MS, ms_code),
                    blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend_desc()),
                    mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
                    raster: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                        raster_desc(),
                    ),
                    depth: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
                        depth_desc(),
                    ),
                    targets: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                        targets(n_targets),
                    ),
                    dsv: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                        DXGI_FORMAT_UNKNOWN,
                    ),
                    samples: Sub(
                        D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                        DXGI_SAMPLE_DESC {
                            Count: 1,
                            Quality: 0,
                        },
                    ),
                };
                let d = D3D12_PIPELINE_STATE_STREAM_DESC {
                    SizeInBytes: size_of_val(&stream),
                    pPipelineStateSubobjectStream: (&raw const stream).cast_mut().cast(),
                };
                let pso = device.CreatePipelineState::<ID3D12PipelineState>(&d)?;
                drop(stream);
                drop(pso);
            }
        };
    }
    Ok(())
}

/// Whether a pixel shader blob is acceptable to this device *outside* a mesh
/// pipeline: a vertex pipeline whose vertex shader (`stub_vs`, the emitter's
/// own) feeds the blob's inputs. It separates "our PS blob is unacceptable"
/// from "this GPU refuses PS in a mesh pipeline".
fn make_pso_vs(
    dev: &ID3D12Device,
    vs: &[u8],
    vs_list: &[Chunk],
    ps: (&[u8], &[Chunk]),
) -> Result<()> {
    let stages: Vec<(&[u8], &[Chunk], D3D12_SHADER_VISIBILITY)> = vec![
        (vs, vs_list, D3D12_SHADER_VISIBILITY_VERTEX),
        (ps.0, ps.1, D3D12_SHADER_VISIBILITY_PIXEL),
    ];
    let root = make_root(dev, &stages)?;
    let n_targets = target_count(ps.0, ps.1);
    let vs_code = D3D12_SHADER_BYTECODE {
        pShaderBytecode: vs.as_ptr().cast(),
        BytecodeLength: vs.len(),
    };
    let ps_code = D3D12_SHADER_BYTECODE {
        pShaderBytecode: ps.0.as_ptr().cast(),
        BytecodeLength: ps.0.len(),
    };
    // SAFETY: the stream holds whole subobjects pointing at live data.
    unsafe {
        let device = dev.cast::<ID3D12Device2>()?;
        let stream = StreamVsWithPs {
            root: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_ROOT_SIGNATURE,
                root.as_raw(),
            ),
            vs: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_VS, vs_code),
            ps: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_PS, ps_code),
            blend: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_BLEND, blend_desc()),
            mask: Sub(D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_MASK, u32::MAX),
            raster: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RASTERIZER,
                raster_desc(),
            ),
            depth: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL,
                depth_desc(),
            ),
            targets: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_RENDER_TARGET_FORMATS,
                targets(n_targets),
            ),
            dsv: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_DEPTH_STENCIL_FORMAT,
                DXGI_FORMAT_UNKNOWN,
            ),
            samples: Sub(
                D3D12_PIPELINE_STATE_SUBOBJECT_TYPE_SAMPLE_DESC,
                DXGI_SAMPLE_DESC {
                    Count: 1,
                    Quality: 0,
                },
            ),
        };
        let d = D3D12_PIPELINE_STATE_STREAM_DESC {
            SizeInBytes: size_of_val(&stream),
            pPipelineStateSubobjectStream: (&raw const stream).cast_mut().cast(),
        };
        let pso = device.CreatePipelineState::<ID3D12PipelineState>(&d)?;
        drop(stream);
        drop(pso);
    }
    Ok(())
}

fn cmd_vs(warp: bool, ps: &Path, label: &str) -> Result<()> {
    let dev = device(warp)?;
    let stub = ps == Path::new("stub");
    let (ps_bytes, ps_list) = if stub {
        let bytes = victory_shader::emit::host::stub_ps().dxil;
        let list = chunks(&bytes);
        (bytes, list)
    } else {
        blob(ps)?
    };
    let host = victory_shader::emit::HostShader {
        stage: victory_shader::native::HwStage::Ps,
        dxil: ps_bytes.clone(),
        user_data: Vec::new(),
        samplers: Vec::new(),
        static_samplers: Vec::new(),
        root_cbvs: Vec::new(),
        root_srvs: Vec::new(),
        root_uavs: Vec::new(),
        stride_table: false,
    };
    let vs_bytes = victory_shader::emit::host::stub_vs(&host)
        .map_err(|m| windows::core::Error::new(E_INVALIDARG, &*m))?;
    let vs_list = chunks(&vs_bytes.dxil);
    match make_pso_vs(&dev, &vs_bytes.dxil, &vs_list, (&ps_bytes, &ps_list)) {
        Ok(()) => println!("{label}\tok\thresult=0x0\tdetail=-"),
        Err(e) => println!(
            "{label}\tfail\thresult={}\tdetail={}",
            hex(e.code().0 as u32),
            e.message().replace(['\t', '\n'], " ")
        ),
    }
    Ok(())
}

fn one(
    dev: &ID3D12Device,
    label: &str,
    ms: &Path,
    ps: Option<&Path>,
) -> Result<bool> {
    let (ms_bytes, ms_list) = blob(ms)?;
    // `--ps stub` uses the emitter's own pixel shader (writes target 0, reads
    // nothing): a pixel-shader path this build already ships, so a failure
    // there is the probe's, not the blob's.
    let stub_ps = ps.as_deref().is_some_and(|p| p == Path::new("stub"));
    let psdata = match ps {
        Some(p) if stub_ps => {
            let bytes = victory_shader::emit::host::stub_ps().dxil;
            let list = chunks(&bytes);
            Some((bytes, list))
        }
        Some(p) => {
            let (b, l) = blob(p)?;
            Some((b, l))
        }
        None => None,
    };
    let r = make_pso(
        dev,
        &ms_bytes,
        &ms_list,
        psdata.as_ref().map(|(b, l)| (b.as_slice(), l.as_slice())),
    );
    match r {
        Ok(()) => {
            println!("{label}\tok\thresult=0x0\tdetail=-");
            Ok(true)
        }
        Err(e) => {
            println!(
                "{label}\tfail\thresult={}\tdetail={}",
                hex(e.code().0 as u32),
                e.message().replace(['\t', '\n'], " ")
            );
            Ok(false)
        }
    }
}

fn cmd_pso(warp: bool, ms: &Path, ps: Option<&Path>, label: &str) -> Result<()> {
    let dev = device(warp)?;
    one(&dev, label, ms, ps)?;
    Ok(())
}

fn find_blob(dir: &Path, stage: &[&str], hash: &str) -> Option<PathBuf> {
    let entries = std::fs::read_dir(dir).ok()?;
    for e in entries.flatten() {
        let name = e.file_name().to_string_lossy().to_string();
        // Only the host DXIL containers are what D3D12 consumes; the
        // same dump holds the console `.dxbc` next to them.
        if !name.ends_with(".dxil") {
            continue;
        }
        let Some((prefix, rest)) = name.split_once('-') else {
            continue;
        };
        if !stage.contains(&prefix) {
            continue;
        }
        if rest.contains(hash) {
            return Some(e.path());
        }
    }
    None
}

fn cmd_batch(warp: bool, pairs: &Path, dump: &Path) -> Result<i32> {
    let text = std::fs::read_to_string(pairs)
        .map_err(|e| windows::core::Error::new(E_FAIL, format!("{e}")))?;
    let dev = device(warp)?;
    let mut bad = 0;
    for line in text.lines() {
        let line = line.trim_end();
        if line.is_empty() || line.starts_with('#') {
            continue;
        }
        let mut f = line.split('\t');
        let (Some(label), Some(msh), Some(psh)) = (f.next(), f.next(), f.next()) else {
            println!("{line}\tmalformed\t-");
            bad += 1;
            continue;
        };
        let Some(ms) = find_blob(dump, &["ms", "mesh"], msh) else {
            println!("{label}\tmissing\tms {msh}");
            bad += 1;
            continue;
        };
        let ps = if psh == "-" {
            None
        } else {
            match find_blob(dump, &["ps", "pixel"], psh) {
                Some(p) => Some(p),
                None => {
                    println!("{label}\tmissing\tps {psh}");
                    bad += 1;
                    continue;
                }
            }
        };
        one(&dev, label, &ms, ps.as_deref())?;
    }
    Ok(bad)
}

// ---------------------------------------------------------------- main

fn main() {
    let args: Vec<String> = std::env::args().collect();
    let code = match run(&args) {
        Ok(0) => 0,
        Ok(n) => n,
        Err(e) => {
            eprintln!("probe error: {e}");
            2
        }
    };
    std::process::exit(code);
}

fn run(args: &[String]) -> Result<i32> {
    let cmd = args.get(1).map(String::as_str).unwrap_or("");
    let flag = |name: &str| -> Option<&Path> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .map(Path::new)
    };
    let text = |name: &str| -> Option<String> {
        args.iter()
            .position(|a| a == name)
            .and_then(|i| args.get(i + 1))
            .cloned()
    };
    let warp = args.iter().any(|a| a == "--warp");
    match cmd {
        "caps" => {
            caps(warp)?;
            Ok(0)
        }
        "blob" => {
            let file = flag("--file").ok_or_else(|| {
                windows::core::Error::new(E_FAIL, "blob needs --file <dxbc>")
            })?;
            cmd_blob(file)?;
            Ok(0)
        }
        "pso" => {
            let ms = flag("--ms")
                .ok_or_else(|| windows::core::Error::new(E_FAIL, "pso needs --ms <dxbc>"))?;
            let ps = flag("--ps");
            let label = text("--label").unwrap_or_else(|| "pso".into());
            cmd_pso(warp, ms, ps, &label)?;
            Ok(0)
        }
        "vs" => {
            let ps = flag("--ps")
                .ok_or_else(|| windows::core::Error::new(E_FAIL, "vs needs --ps <dxbc|stub>"))?;
            let label = text("--label").unwrap_or_else(|| "vs".into());
            cmd_vs(warp, ps, &label)?;
            Ok(0)
        }
        "batch" => {
            let pairs = flag("--pairs")
                .ok_or_else(|| windows::core::Error::new(E_FAIL, "batch needs --pairs <tsv>"))?;
            let dump = flag("--dump")
                .ok_or_else(|| windows::core::Error::new(E_FAIL, "batch needs --dump <dir>"))?;
            let bad = cmd_batch(warp, pairs, dump)?;
            Ok(if bad > 0 { 1 } else { 0 })
        }
        other => {
            eprintln!("unknown subcommand {other:?}; use caps | blob | pso | batch");
            Ok(2)
        }
    }
}

