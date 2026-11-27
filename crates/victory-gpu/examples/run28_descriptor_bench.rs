//! RUN28: what one descriptor write costs on this host.
//!
//! Standalone: its own D3D12 device, its own heaps and resources, the
//! `windows` crate only. Nothing from `victory-gpu` is imported, so the
//! numbers are the driver's, not the translator's.
//!
//! Run twice: once on the default adapter (Intel) and once with `--warp`.
//! Every item warms up 200 calls untimed, then times N calls and reports the
//! median, the p95 and the total. All resources are created before timing, so
//! the loop only writes descriptors.
//!
//! Items:
//!   A empty loop                       (noise floor)
//!   B SRV Texture2D 256x256, 1 mip
//!   C SRV Texture2D 4096x4096, 12 mip
//!   D SRV Texture2DArray 512x512, 8 slices, 1 mip
//!   E SRV Buffer, structured, 64 KB
//!   F CBV 256 B
//!   G UAV Texture2D 256x256
//!   H CopyDescriptorsSimple, 2048 descriptors
//!   I SRV alternating between two 2048 heaps, 2048 writes
//!   J SRV overwriting one slot, 2048 writes

use std::hint::black_box;
use std::time::{Duration, Instant};

use windows::core::{GUID, Interface};
use windows::Win32::Foundation::E_FAIL;
use windows::Win32::Graphics::Direct3D::*;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::Win32::Graphics::Dxgi::*;

/// Slots per heap for the single-write items; 4096 is a round CPU heap.
const SLOTS: u32 = 4096;
/// The IID of ID3D12Device, for the adapter's UMD version.
const ID3D12DEVICE_IID: GUID = GUID::from_u128(0x9d8e1289_d7b3_465f_8126_250e349af85d);

struct Stats {
    median: f64,
    p95: f64,
    total_ms: f64,
    n: usize,
    downgraded: bool,
}

fn main() -> Result<(), Box<dyn std::error::Error>> {
    let warp = std::env::args().any(|a| a == "--warp");
    let adapter = match warp { true => warp_adapter()?, false => intel_adapter()? };
    let desc = unsafe { adapter.GetDesc1() }.unwrap_or_default();
    let name = {
        let end = desc.Description.iter().position(|&c| c == 0).unwrap_or(128);
        String::from_utf16_lossy(&desc.Description[..end])
    };
    let driver = match unsafe { adapter.CheckInterfaceSupport(&ID3D12DEVICE_IID as *const GUID) } {
        Ok(v) => {
            let u = v as u64;
            format!(
                "0x{u:016x} (as four 16-bit parts: {}.{}.{}.{})",
                (u >> 48) & 0xffff,
                (u >> 32) & 0xffff,
                (u >> 16) & 0xffff,
                u & 0xffff
            )
        }
        Err(_) => "未取得".into(),
    };
    println!("adapter      : {name}");
    println!("vendor/device: 0x{:04x} / 0x{:04x}", desc.VendorId, desc.DeviceId);
    println!(
        "dedicated    : {} MiB (shared {} MiB)",
        desc.DedicatedVideoMemory / (1024 * 1024),
        desc.SharedSystemMemory / (1024 * 1024)
    );
    println!("driver (UMD) : {driver}");
    println!("warp         : {warp}");
    println!();

    let base: IDXGIAdapter = adapter.cast()?;
    let mut device: Option<ID3D12Device> = None;
    // SAFETY: a live adapter; the feature level D3D12 supports.
    unsafe { D3D12CreateDevice(&base, D3D_FEATURE_LEVEL_11_0, &mut device)? };
    let device = device.ok_or_else(|| windows::core::Error::new(E_FAIL, "no device"))?;

    let step = unsafe { device.GetDescriptorHandleIncrementSize(D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };

    // Everything the loop touches, made once.
    let tex256 = texture(&device, 256, 256, 1, 1, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE)?;
    let tex4096 = texture(&device, 4096, 4096, 12, 1, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE)?;
    let tex_array = texture(&device, 512, 512, 1, 8, DXGI_FORMAT_R8G8B8A8_UNORM, D3D12_RESOURCE_FLAG_NONE)?;
    let buffer = make_buffer(&device, 64 * 1024)?;
    let cbuffer = make_buffer(&device, 256)?;
    let tex_uav = texture(
        &device,
        256,
        256,
        1,
        1,
        DXGI_FORMAT_R8G8B8A8_UNORM,
        D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
    )?;

    let srv_256 = srv_texture2d(DXGI_FORMAT_R8G8B8A8_UNORM);
    let srv_4096 = srv_texture2d(DXGI_FORMAT_R8G8B8A8_UNORM);
    let srv_array = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2DARRAY,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2DArray: D3D12_TEX2D_ARRAY_SRV {
                MostDetailedMip: 0,
                MipLevels: u32::MAX,
                FirstArraySlice: 0,
                ArraySize: 8,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    };
    let srv_buffer = D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: DXGI_FORMAT_UNKNOWN,
        ViewDimension: D3D12_SRV_DIMENSION_BUFFER,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Buffer: D3D12_BUFFER_SRV {
                FirstElement: 0,
                NumElements: 64 * 1024 / 16,
                StructureByteStride: 16,
                Flags: D3D12_BUFFER_SRV_FLAG_NONE,
            },
        },
    };
    let cbv = D3D12_CONSTANT_BUFFER_VIEW_DESC {
        BufferLocation: unsafe { cbuffer.GetGPUVirtualAddress() },
        SizeInBytes: 256,
    };
    let uav = D3D12_UNORDERED_ACCESS_VIEW_DESC {
        Format: DXGI_FORMAT_R8G8B8A8_UNORM,
        ViewDimension: D3D12_UAV_DIMENSION_TEXTURE2D,
        Anonymous: D3D12_UNORDERED_ACCESS_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_UAV { MipSlice: 0, PlaneSlice: 0 },
        },
    };

    let heap = make_heap(&device, SLOTS)?;
    let cpu = unsafe { heap.GetCPUDescriptorHandleForHeapStart() };
    let at = |i: usize| D3D12_CPU_DESCRIPTOR_HANDLE {
        ptr: cpu.ptr + (i % SLOTS as usize) * step as usize,
    };

    let heap_a = make_heap(&device, 2048)?;
    let heap_b = make_heap(&device, 2048)?;
    let (a0, b0) = unsafe {
        (
            heap_a.GetCPUDescriptorHandleForHeapStart(),
            heap_b.GetCPUDescriptorHandleForHeapStart(),
        )
    };

    let mut out = Vec::new();
    let mut noise = 0u64;

    let a = item("A empty loop", 2048, &mut |i| {
        noise = noise.wrapping_add(i as u64);
        black_box(noise);
    });
    print(&mut out, "A", "empty loop", a);

    let b = item("B SRV 256x256 1mip", 2048, &mut |i| {
        unsafe { device.CreateShaderResourceView(Some(&tex256), Some(&srv_256), at(i)) };
    });
    print(&mut out, "B", "SRV Texture2D 256x256 (1 mip)", b);

    let c = item("C SRV 4096x4096 12mip", 2048, &mut |i| {
        unsafe { device.CreateShaderResourceView(Some(&tex4096), Some(&srv_4096), at(i)) };
    });
    print(&mut out, "C", "SRV Texture2D 4096x4096 (12 mip)", c);

    let d = item("D SRV array 512x512x8", 2048, &mut |i| {
        unsafe { device.CreateShaderResourceView(Some(&tex_array), Some(&srv_array), at(i)) };
    });
    print(&mut out, "D", "SRV Texture2DArray 512x512, 8 slices", d);

    let e = item("E SRV buffer 64KB", 2048, &mut |i| {
        unsafe { device.CreateShaderResourceView(Some(&buffer), Some(&srv_buffer), at(i)) };
    });
    print(&mut out, "E", "SRV Buffer, structured 64 KB", e);

    let f = item("F CBV 256B", 2048, &mut |i| {
        unsafe { device.CreateConstantBufferView(Some(&cbv), at(i)) };
    });
    print(&mut out, "F", "CBV 256 B", f);

    let g = item("G UAV 256x256", 2048, &mut |i| {
        unsafe { device.CreateUnorderedAccessView(Some(&tex_uav), None::<&ID3D12Resource>, Some(&uav), at(i)) };
    });
    print(&mut out, "G", "UAV Texture2D 256x256", g);

    // H copies 2048 descriptors per call: 64 calls is already 131k descriptors.
    let h = item("H copy 2048", 64, &mut |_| {
        unsafe { device.CopyDescriptorsSimple(2048, at(0), a0, D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV) };
    });
    print(&mut out, "H", "CopyDescriptorsSimple 2048 (64 calls)", h);

    // I and J write 2048 descriptors per iteration: 8 bursts is 16k writes.
    let i_item = item("I two heaps 2048 writes", 8, &mut |_| {
        for k in 0..2048 {
            let (handle, slot) = if k % 2 == 0 { (a0, k % 1024) } else { (b0, k % 1024) };
            let at = D3D12_CPU_DESCRIPTOR_HANDLE {
                ptr: handle.ptr + slot * step as usize,
            };
            unsafe { device.CreateShaderResourceView(Some(&tex256), Some(&srv_256), at) };
        }
    });
    print(&mut out, "I", "SRV alternating two heaps, 2048 writes", i_item);

    let j = item("J same slot 2048 writes", 8, &mut |_| {
        let at = D3D12_CPU_DESCRIPTOR_HANDLE { ptr: cpu.ptr };
        for _ in 0..2048 {
            unsafe { device.CreateShaderResourceView(Some(&tex256), Some(&srv_256), at) };
        }
    });
    print(&mut out, "J", "SRV overwriting one slot, 2048 writes", j);

    println!();
    println!("RESULT\titem\tmedian_us\tp95_us\ttotal_ms\tn\tnote\tname");
    for line in &out {
        println!("{line}");
    }
    Ok(())
}

/// One item: 200 warm-up calls untimed, then the planned count timed. If the
/// first hundred already average over 50 us, the count drops to 256 (and the
/// report says so). Aborts at 60 s.
fn item(name: &str, planned: usize, body: &mut dyn FnMut(usize)) -> Option<Stats> {
    let started = Instant::now();
    for i in 0..200 {
        body(i);
    }
    let mut samples: Vec<f64> = Vec::with_capacity(planned);
    let mut total = Duration::ZERO;
    let first = planned.min(100);
    for i in 0..first {
        let t = Instant::now();
        body(i);
        let d = t.elapsed();
        samples.push(d.as_secs_f64() * 1e6);
        total += d;
    }
    let avg = total.as_secs_f64() * 1e6 / first.max(1) as f64;
    let mut n = planned;
    let mut downgraded = false;
    if first == 100 && avg > 50.0 && planned > 256 {
        n = 256;
        downgraded = true;
    }
    let mut i = first;
    while i < n {
        let t = Instant::now();
        body(i);
        let d = t.elapsed();
        samples.push(d.as_secs_f64() * 1e6);
        total += d;
        i += 1;
        if i % 32 == 0 && started.elapsed() > Duration::from_secs(60) {
            println!("  {name}: over 60 s, stopped at {i} of {n}");
            return None;
        }
    }
    let mut sorted = samples.clone();
    sorted.sort_by(|a, b| a.partial_cmp(b).unwrap_or(std::cmp::Ordering::Equal));
    let median = sorted.get(sorted.len() / 2).copied().unwrap_or(0.0);
    let p95 = sorted.get((sorted.len() * 95 / 100).min(sorted.len() - 1)).copied().unwrap_or(0.0);
    println!("  {name}: median {median:.2} us, p95 {p95:.2} us, n {n} (first 100 avg {avg:.2} us)");
    Some(Stats {
        median,
        p95,
        total_ms: total.as_secs_f64() * 1e3,
        n,
        downgraded,
    })
}

fn print(out: &mut Vec<String>, id: &str, name: &str, stats: Option<Stats>) {
    match stats {
        Some(s) => {
            let note = if s.downgraded { "downgraded to 256" } else { "" };
            out.push(format!(
                "RESULT\t{id}\t{:.2}\t{:.2}\t{:.2}\t{}\t{}\t{name}",
                s.median, s.p95, s.total_ms, s.n, note
            ));
        }
        None => out.push(format!(
            "RESULT\t{id}\t超时未取得\t超时未取得\t超时未取得\t0\tstopped at 60 s\t{name}"
        )),
    }
}

fn intel_adapter() -> Result<IDXGIAdapter1, Box<dyn std::error::Error>> {
    // SAFETY: plain DXGI enumeration.
    unsafe {
        let factory: IDXGIFactory6 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
        let mut i = 0u32;
        while let Ok(adapter) = factory.EnumAdapters1(i) {
            let desc = adapter.GetDesc1().unwrap_or_default();
            let software = desc.Flags & DXGI_ADAPTER_FLAG_SOFTWARE.0 as u32 != 0;
            if desc.VendorId == 0x8086 && !software {
                return Ok(adapter);
            }
            i += 1;
            if i > 16 {
                break;
            }
        }
    }
    Err("no Intel (0x8086) adapter".into())
}

fn warp_adapter() -> Result<IDXGIAdapter1, Box<dyn std::error::Error>> {
    // SAFETY: plain DXGI calls; the warp adapter is a software rasteriser.
    unsafe {
        let factory: IDXGIFactory4 = CreateDXGIFactory2::<IDXGIFactory4>(DXGI_CREATE_FACTORY_FLAGS(0))?;
        Ok(factory.EnumWarpAdapter::<IDXGIAdapter>()?.cast()?)
    }
}

fn texture(
    device: &ID3D12Device,
    width: u32,
    height: u32,
    mips: u16,
    slices: u16,
    format: DXGI_FORMAT,
    flags: D3D12_RESOURCE_FLAGS,
) -> Result<ID3D12Resource, Box<dyn std::error::Error>> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
        Alignment: 0,
        Width: u64::from(width),
        Height: height,
        DepthOrArraySize: slices,
        MipLevels: mips,
        Format: format,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_UNKNOWN,
        Flags: flags,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: plain creation on a live device.
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut resource,
        )?;
    }
    resource.ok_or_else(|| windows::core::Error::new(E_FAIL, "no texture").into())
}

fn make_buffer(device: &ID3D12Device, bytes: u64) -> Result<ID3D12Resource, Box<dyn std::error::Error>> {
    let props = D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() };
    let desc = D3D12_RESOURCE_DESC {
        Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
        Alignment: 0,
        Width: bytes,
        Height: 1,
        DepthOrArraySize: 1,
        MipLevels: 1,
        Format: DXGI_FORMAT_UNKNOWN,
        SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
        Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
        Flags: D3D12_RESOURCE_FLAG_NONE,
    };
    let mut resource: Option<ID3D12Resource> = None;
    // SAFETY: plain creation on a live device.
    unsafe {
        device.CreateCommittedResource(
            &props,
            D3D12_HEAP_FLAG_NONE,
            &desc,
            D3D12_RESOURCE_STATE_COMMON,
            None,
            &mut resource,
        )?;
    }
    resource.ok_or_else(|| windows::core::Error::new(E_FAIL, "no buffer").into())
}

fn make_heap(device: &ID3D12Device, slots: u32) -> Result<ID3D12DescriptorHeap, Box<dyn std::error::Error>> {
    // SAFETY: plain creation; a CPU-visible heap for view writes.
    let heap = unsafe {
        device.CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
            Type: D3D12_DESCRIPTOR_HEAP_TYPE_CBV_SRV_UAV,
            NumDescriptors: slots,
            Flags: D3D12_DESCRIPTOR_HEAP_FLAG_NONE,
            NodeMask: 0,
        })?
    };
    Ok(heap)
}

fn srv_texture2d(format: DXGI_FORMAT) -> D3D12_SHADER_RESOURCE_VIEW_DESC {
    D3D12_SHADER_RESOURCE_VIEW_DESC {
        Format: format,
        ViewDimension: D3D12_SRV_DIMENSION_TEXTURE2D,
        Shader4ComponentMapping: D3D12_DEFAULT_SHADER_4_COMPONENT_MAPPING,
        Anonymous: D3D12_SHADER_RESOURCE_VIEW_DESC_0 {
            Texture2D: D3D12_TEX2D_SRV {
                MostDetailedMip: 0,
                MipLevels: u32::MAX,
                PlaneSlice: 0,
                ResourceMinLODClamp: 0.0,
            },
        },
    }
}




