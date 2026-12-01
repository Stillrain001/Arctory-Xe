//! 路径 B 的语义前提验证（WARP 软件适配器，不需要真实 GPU）。
//!
//! 命题：一个 `noperspective` 的顶点属性，在 D3D12 光栅化后给出的是
//! **屏幕空间重心坐标**（与原语图元裁剪前的顶点对应），因此可以用来
//! 替代 `SV_Barycentrics`（Intel Arc 硬件不支持后者）。
//!
//! 做法：全屏三角形（顶点 0/1/2 分别携带权重 (1,0,0)/(0,1,0)/(0,0,1)），
//! PS 原样输出该属性；对若干像素断言它等于手算的重心坐标。

use crate::indirect::tests::WarpHarness;
use windows::Win32::Graphics::Direct3D::D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::Common::*;
use windows::core::s;

const VS: &str = r#"
struct VOut { float4 pos : SV_Position; noperspective float3 w : TEXCOORD0; };
[RootSignature("RootFlags(0)")]
VOut main(uint id : SV_VertexID) {
    float2 p = float2(id == 1 ? 3.0 : -1.0, id == 2 ? 3.0 : -1.0);
    VOut o;
    o.pos = float4(p, 0.0, 1.0);
    o.w = id == 0 ? float3(1.0, 0.0, 0.0)
         : id == 1 ? float3(0.0, 1.0, 0.0)
                   : float3(0.0, 0.0, 1.0);
    return o;
}
"#;

const PS: &str = r#"
[RootSignature("RootFlags(0)")]
float4 main(float4 pos : SV_Position, noperspective float3 w : TEXCOORD0) : SV_Target {
    return float4(w, 1.0);
}
"#;

#[test]
fn noperspective_attribute_carries_screen_barycentrics() {
    // 先在 WARP（软件适配器）上跑；真实硬件另有一个测试。
    let Some(mut gpu) = WarpHarness::new() else {
        eprintln!("skipping: no WARP adapter");
        return;
    };
    check_noperspective_link(gpu);
}

/// 同一链路在**真实硬件**上：区分「我们的 DXIL 写错了」与「Intel 驱动不接受」。
#[test]
fn noperspective_link_on_hardware() {
    let Some(mut gpu) = WarpHarness::on(false) else {
        eprintln!("skipping: no hardware adapter");
        return;
    };
    eprintln!("hardware adapter in use");
    check_noperspective_link(gpu);
}

fn check_noperspective_link(mut gpu: WarpHarness) {
    let vs = crate::host::compile(VS, s!("main"), s!("vs_6_0")).expect("vertex shader must compile");
    let ps = crate::host::compile(PS, s!("main"), s!("ps_6_0")).expect("pixel shader must compile");
    // SAFETY: every object here is created by this test; the calls are ordinary.
    unsafe {
        let root: ID3D12RootSignature = gpu.device.CreateRootSignature(0, vs.as_slice()).unwrap();
        let mut output: Option<ID3D12Resource> = None;
        gpu.device
            .CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES { Type: D3D12_HEAP_TYPE_DEFAULT, ..Default::default() },
                D3D12_HEAP_FLAG_NONE,
                &D3D12_RESOURCE_DESC {
                    Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
                    Width: 8,
                    Height: 8,
                    DepthOrArraySize: 1,
                    MipLevels: 1,
                    Format: DXGI_FORMAT_R32G32B32A32_FLOAT,
                    SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
                    Flags: D3D12_RESOURCE_FLAG_ALLOW_RENDER_TARGET,
                    ..Default::default()
                },
                D3D12_RESOURCE_STATE_RENDER_TARGET,
                None,
                &mut output,
            )
            .unwrap();
        let output = output.unwrap();
        let rtv_heap: ID3D12DescriptorHeap = gpu
            .device
            .CreateDescriptorHeap(&D3D12_DESCRIPTOR_HEAP_DESC {
                Type: D3D12_DESCRIPTOR_HEAP_TYPE_RTV,
                NumDescriptors: 1,
                ..Default::default()
            })
            .unwrap();
        let rtv = rtv_heap.GetCPUDescriptorHandleForHeapStart();
        gpu.device.CreateRenderTargetView(&output, None, rtv);
        let bytecode = |b: &[u8]| D3D12_SHADER_BYTECODE {
            pShaderBytecode: b.as_ptr().cast(),
            BytecodeLength: b.len(),
        };
        let mut rt_formats = [DXGI_FORMAT_UNKNOWN; 8];
        rt_formats[0] = DXGI_FORMAT_R32G32B32A32_FLOAT;
        let desc = D3D12_GRAPHICS_PIPELINE_STATE_DESC {
            pRootSignature: std::mem::transmute_copy(&root),
            VS: bytecode(vs.as_slice()),
            PS: bytecode(ps.as_slice()),
            RasterizerState: D3D12_RASTERIZER_DESC {
                FillMode: D3D12_FILL_MODE_SOLID,
                CullMode: D3D12_CULL_MODE_NONE,
                ..Default::default()
            },
            PrimitiveTopologyType: D3D12_PRIMITIVE_TOPOLOGY_TYPE_TRIANGLE,
            NumRenderTargets: 1,
            RTVFormats: rt_formats,
            SampleMask: u32::MAX,
            SampleDesc: DXGI_SAMPLE_DESC { Count: 1, Quality: 0 },
            BlendState: D3D12_BLEND_DESC {
                RenderTarget: [D3D12_RENDER_TARGET_BLEND_DESC {
                    RenderTargetWriteMask: D3D12_COLOR_WRITE_ENABLE_ALL.0 as u8,
                    ..Default::default()
                }; 8],
                ..Default::default()
            },
            ..Default::default()
        };
        let pso: ID3D12PipelineState = gpu.device.CreateGraphicsPipelineState(&desc).unwrap();
        let cmds = &gpu.list;
        cmds.SetPipelineState(&pso);
        cmds.SetGraphicsRootSignature(&root);
        cmds.OMSetRenderTargets(1, Some(&rtv), false, None);
        cmds.RSSetViewports(&[D3D12_VIEWPORT {
            Width: 8.0,
            Height: 8.0,
            MaxDepth: 1.0,
            ..Default::default()
        }]);
        cmds.RSSetScissorRects(&[windows::Win32::Foundation::RECT {
            left: 0,
            top: 0,
            right: 8,
            bottom: 8,
        }]);
        cmds.IASetPrimitiveTopology(D3D_PRIMITIVE_TOPOLOGY_TRIANGLELIST);
        cmds.DrawInstanced(3, 1, 0, 0);
        cmds.ResourceBarrier(&[crate::host::transition(
            &output,
            D3D12_RESOURCE_STATE_RENDER_TARGET,
            D3D12_RESOURCE_STATE_COPY_SOURCE,
        )]);
        let (buffer, footprint) = crate::capture::read_back(&gpu.device, cmds, &output).unwrap();
        gpu.submit_and_wait();
        let mut mapped = std::ptr::null_mut();
        buffer.Map(0, None, Some(&mut mapped)).unwrap();
        let base = mapped.cast::<u8>().add(footprint.Offset as usize);
        let row = footprint.Footprint.RowPitch as usize;
        // 像素 (px,py) 的中心 NDC：x=(2px+1)/8-1，y=1-(2py+1)/8。
        // 顶点 0=(-1,-1)、1=(3,-1)、2=(-1,3) => λ1=(x+1)/4, λ2=(y+1)/4, λ0=1-λ1-λ2。
        let check = |px: usize, py: usize| {
            let nx = (2.0 * px as f32 + 1.0) / 8.0 - 1.0;
            let ny = 1.0 - (2.0 * py as f32 + 1.0) / 8.0;
            let l1 = (nx + 1.0) / 4.0;
            let l2 = (ny + 1.0) / 4.0;
            let l0 = 1.0 - l1 - l2;
            let at = base.add(py * row + px * 16).cast::<f32>();
            let got = [*at, *at.add(1), *at.add(2)];
            assert!(
                (got[0] - l0).abs() < 0.02 && (got[1] - l1).abs() < 0.02 && (got[2] - l2).abs() < 0.02,
                "pixel ({px},{py}): got {got:?}, expected [{l0:.4}, {l1:.4}, {l2:.4}]"
            );
        };
        for &(px, py) in &[(3, 3), (5, 2), (2, 5), (6, 6), (4, 4)] {
            check(px, py);
        }
        buffer.Unmap(0, None);
        eprintln!("noperspective attribute carries screen barycentrics: OK");
    }
}
