//! Native D3D12 test queue and staging. Each submission is fenced before any
//! list, allocator or staging buffer can be released or reused.
use super::sdk::Size;
use anyhow::{Context as _, Result, bail, ensure};
use std::mem::ManuallyDrop;
use windows::Win32::Foundation::{CloseHandle, HANDLE, WAIT_OBJECT_0};
use windows::Win32::Graphics::Direct3D::D3D_FEATURE_LEVEL_12_0;
use windows::Win32::Graphics::Direct3D12::*;
use windows::Win32::Graphics::Dxgi::{Common::*, *};
use windows::Win32::System::Threading::{CreateEventW, WaitForSingleObject};
use windows::core::{Interface, PCWSTR};

const FENCE_TIMEOUT_MS: u32 = 30_000;

struct Event(HANDLE);

impl Drop for Event {
    fn drop(&mut self) {
        // SAFETY: the event is owned here and no registration remains in flight.
        let _ = unsafe { CloseHandle(self.0) };
    }
}

pub(super) struct Gpu {
    pub device: ID3D12Device,
    queue: ID3D12CommandQueue,
    fence: ID3D12Fence,
    event: Event,
    value: u64,
    info: Option<ID3D12InfoQueue>,
    next_message: u64,
}

impl Gpu {
    pub(super) fn open(debug: bool) -> Result<Self> {
        // SAFETY: all objects are native D3D12/DXGI objects created and owned by the probe.
        unsafe {
            if debug {
                let mut layer: Option<ID3D12Debug> = None;
                D3D12GetDebugInterface(&mut layer)
                    .context("D3D12 debug layer unavailable; check Graphics Tools")?;
                layer
                    .context("D3D12 debug interface was not returned")?
                    .EnableDebugLayer();
            }
            let factory: IDXGIFactory4 = CreateDXGIFactory2(DXGI_CREATE_FACTORY_FLAGS(0))?;
            let mut adapter = None;
            for index in 0.. {
                let card = match factory.EnumAdapters1(index) {
                    Ok(card) => card,
                    Err(e) if e.code() == DXGI_ERROR_NOT_FOUND => break,
                    Err(e) => return Err(e.into()),
                };
                let desc = card.GetDesc1()?;
                let name = String::from_utf16_lossy(&desc.Description);
                if desc.VendorId == 0x8086 && desc.DeviceId == 0x56a0 && name.contains("A770") {
                    adapter = Some((card, desc, name));
                    break;
                }
            }
            let (adapter, desc, name) =
                adapter.context("Intel Arc A770 (8086:56a0) was not found")?;
            let luid = desc.AdapterLuid;
            println!(
                "adapter={} pci={:04x}:{:04x} luid={:08x}:{:08x} vram_mib={}",
                name.trim_end_matches('\0'),
                desc.VendorId,
                desc.DeviceId,
                luid.HighPart as u32,
                luid.LowPart,
                desc.DedicatedVideoMemory / (1024 * 1024)
            );
            match adapter.CheckInterfaceSupport(&IDXGIDevice::IID) {
                Ok(raw) => {
                    let v = raw as u64;
                    println!(
                        "dxgi_umd_version={}.{}.{}.{}",
                        v >> 48,
                        v >> 32 & 0xffff,
                        v >> 16 & 0xffff,
                        v & 0xffff
                    );
                }
                Err(e) => println!("dxgi_umd_version=unavailable ({e})"),
            }
            let mut device = None;
            D3D12CreateDevice(&adapter, D3D_FEATURE_LEVEL_12_0, &mut device)
                .context("creating the A770 D3D12 device")?;
            let device: ID3D12Device = device.context("D3D12 returned no device")?;
            let info = if debug {
                Some(device.cast::<ID3D12InfoQueue>()?)
            } else {
                None
            };
            let mut model = D3D12_FEATURE_DATA_SHADER_MODEL {
                HighestShaderModel: D3D_SHADER_MODEL_6_6,
            };
            device
                .CheckFeatureSupport(
                    D3D12_FEATURE_SHADER_MODEL,
                    (&raw mut model).cast(),
                    size_of_val(&model) as u32,
                )
                .context("querying shader-model support")?;
            println!(
                "device=FL12_0 shader_model_at_probe_cap=0x{:x} debug_layer={debug}",
                model.HighestShaderModel.0
            );
            let queue: ID3D12CommandQueue =
                device.CreateCommandQueue(&D3D12_COMMAND_QUEUE_DESC {
                    Type: D3D12_COMMAND_LIST_TYPE_DIRECT,
                    ..Default::default()
                })?;
            let fence = device.CreateFence(0, D3D12_FENCE_FLAG_NONE)?;
            let event = Event(CreateEventW(None, false, false, None)?);
            Ok(Self {
                device,
                queue,
                fence,
                event,
                value: 0,
                info,
                next_message: 0,
            })
        }
    }

    pub(super) fn format(
        &self,
        format: DXGI_FORMAT,
        support1: D3D12_FORMAT_SUPPORT1,
        support2: D3D12_FORMAT_SUPPORT2,
    ) -> Result<()> {
        let mut caps = D3D12_FEATURE_DATA_FORMAT_SUPPORT {
            Format: format,
            ..Default::default()
        };
        // SAFETY: feature query receives the size and address of the corresponding structure.
        unsafe {
            self.device.CheckFeatureSupport(
                D3D12_FEATURE_FORMAT_SUPPORT,
                (&raw mut caps).cast(),
                size_of_val(&caps) as u32,
            )?;
        }
        println!(
            "format={} support1=0x{:x} support2=0x{:x}",
            format.0, caps.Support1.0, caps.Support2.0
        );
        ensure!(
            caps.Support1.contains(support1) && caps.Support2.contains(support2),
            "unsupported format capabilities for {}",
            format.0
        );
        Ok(())
    }

    pub(super) fn open_list(&self) -> Result<(ID3D12CommandAllocator, ID3D12GraphicsCommandList)> {
        // SAFETY: a new allocator/list pair is used by this thread.
        unsafe {
            let allocator = self
                .device
                .CreateCommandAllocator(D3D12_COMMAND_LIST_TYPE_DIRECT)?;
            let list = self.device.CreateCommandList(
                0,
                D3D12_COMMAND_LIST_TYPE_DIRECT,
                &allocator,
                None,
            )?;
            Ok((allocator, list))
        }
    }

    pub(super) fn submit_and_wait(&mut self, list: &ID3D12GraphicsCommandList) -> Result<u64> {
        self.value = self
            .value
            .checked_add(1)
            .context("fence counter exhausted")?;
        let value = self.value;
        // Resolve fallible preparation before Execute. Once submitted, an uncertain
        // completion must end the isolated process without running object destructors.
        // SAFETY: open, uniquely recorded list and resources owned until the wait below.
        unsafe {
            list.Close().context("closing the probe list")?;
            let list = list.cast::<ID3D12CommandList>()?;
            self.queue.ExecuteCommandLists(&[Some(list)]);
            let result = (|| -> Result<()> {
                self.queue
                    .Signal(&self.fence, value)
                    .context("signaling probe fence")?;
                self.fence
                    .SetEventOnCompletion(value, self.event.0)
                    .context("arming probe fence")?;
                let wait = WaitForSingleObject(self.event.0, FENCE_TIMEOUT_MS);
                let done = self.fence.GetCompletedValue();
                self.device
                    .GetDeviceRemovedReason()
                    .context("device removed after probe submission")?;
                ensure!(
                    wait == WAIT_OBJECT_0 && done != u64::MAX && done >= value,
                    "fence wait 0x{:x}: completed {done}, expected {value}",
                    wait.0
                );
                Ok(())
            })();
            if let Err(error) = result {
                eprintln!("unsafe-to-retire submission {value}: {error:#}");
                let _ = self.check_messages();
                std::process::exit(2);
            }
        }
        Ok(value)
    }

    pub(super) fn check_messages(&mut self) -> Result<()> {
        let Some(info) = self.info.as_ref() else {
            return Ok(());
        };
        let mut errors = 0;
        // SAFETY: GetMessage writes into an aligned buffer sized by the initial query.
        unsafe {
            let count = info.GetNumStoredMessagesAllowedByRetrievalFilter();
            for index in self.next_message..count {
                let mut size = 0;
                info.GetMessage(index, None, &mut size)?;
                let mut data = vec![0u64; size.div_ceil(size_of::<u64>())];
                let message = data.as_mut_ptr().cast::<D3D12_MESSAGE>();
                info.GetMessage(index, Some(message), &mut size)?;
                let msg = &*message;
                if msg.Severity.0 <= D3D12_MESSAGE_SEVERITY_WARNING.0 {
                    let bytes = if msg.DescriptionByteLength == 0 {
                        &[]
                    } else {
                        std::slice::from_raw_parts(msg.pDescription, msg.DescriptionByteLength)
                    };
                    let description = String::from_utf8_lossy(bytes);
                    eprintln!(
                        "d3d12 id={} severity={} {}",
                        msg.ID.0,
                        msg.Severity.0,
                        description.trim_end_matches(char::from(0))
                    );
                    if msg.Severity.0 <= D3D12_MESSAGE_SEVERITY_ERROR.0 {
                        errors += 1;
                    }
                }
            }
            self.next_message = count;
        }
        if errors > 0 {
            bail!("D3D12 debug layer reported {errors} error(s)");
        }
        Ok(())
    }

    pub(super) fn texture(
        &self,
        name: &str,
        size: Size,
        format: DXGI_FORMAT,
        flags: D3D12_RESOURCE_FLAGS,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_TEXTURE2D,
            Width: u64::from(size.x),
            Height: size.y,
            DepthOrArraySize: 1,
            MipLevels: 1,
            Format: format,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Flags: flags,
            ..Default::default()
        };
        let texture = self.resource(D3D12_HEAP_TYPE_DEFAULT, &desc, state)?;
        let wide: Vec<u16> = name.encode_utf16().chain([0]).collect();
        // SAFETY: the name is terminated and the resource is live.
        unsafe { texture.SetName(PCWSTR(wide.as_ptr()))? };
        Ok(texture)
    }

    fn buffer(
        &self,
        heap: D3D12_HEAP_TYPE,
        bytes: u64,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource> {
        let desc = D3D12_RESOURCE_DESC {
            Dimension: D3D12_RESOURCE_DIMENSION_BUFFER,
            Width: bytes,
            Height: 1,
            DepthOrArraySize: 1,
            MipLevels: 1,
            SampleDesc: DXGI_SAMPLE_DESC {
                Count: 1,
                Quality: 0,
            },
            Layout: D3D12_TEXTURE_LAYOUT_ROW_MAJOR,
            ..Default::default()
        };
        self.resource(heap, &desc, state)
    }

    fn resource(
        &self,
        heap: D3D12_HEAP_TYPE,
        desc: &D3D12_RESOURCE_DESC,
        state: D3D12_RESOURCE_STATES,
    ) -> Result<ID3D12Resource> {
        let mut resource = None;
        // SAFETY: a committed single-adapter resource with a matching heap and initial state.
        unsafe {
            self.device.CreateCommittedResource(
                &D3D12_HEAP_PROPERTIES {
                    Type: heap,
                    CreationNodeMask: 1,
                    VisibleNodeMask: 1,
                    ..Default::default()
                },
                D3D12_HEAP_FLAG_NONE,
                desc,
                state,
                None,
                &mut resource,
            )?;
        }
        resource.context("D3D12 returned no committed resource")
    }

    fn footprint(&self, texture: &ID3D12Resource, bpp: usize) -> Result<Footprint> {
        let mut layout = D3D12_PLACED_SUBRESOURCE_FOOTPRINT::default();
        let mut bytes = 0;
        let mut row = 0;
        // SAFETY: the probe owns a single-subresource 2D texture and supplies valid outputs.
        unsafe {
            self.device.GetCopyableFootprints(
                &texture.GetDesc(),
                0,
                1,
                0,
                Some(&mut layout),
                None,
                Some(&mut row),
                Some(&mut bytes),
            );
        }
        ensure!(
            bytes != u64::MAX && row == u64::from(layout.Footprint.Width) * bpp as u64 && row > 0,
            "invalid texture copy footprint"
        );
        Ok(Footprint {
            layout,
            bytes,
            row: row as usize,
        })
    }

    pub(super) fn upload(
        &self,
        list: &ID3D12GraphicsCommandList,
        texture: &ID3D12Resource,
        bpp: usize,
        fill: impl Fn(u32, u32, &mut [u8]),
    ) -> Result<ID3D12Resource> {
        let footprint = self.footprint(texture, bpp)?;
        let staging = self.buffer(
            D3D12_HEAP_TYPE_UPLOAD,
            footprint.bytes,
            D3D12_RESOURCE_STATE_GENERIC_READ,
        )?;
        let mut data = std::ptr::null_mut();
        // SAFETY: rows use the footprint offset and pitch; the source bytes fit in the mapped upload buffer.
        unsafe {
            staging.Map(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }), Some(&mut data))?;
            let pixels =
                std::slice::from_raw_parts_mut(data.cast::<u8>(), footprint.bytes as usize);
            for y in 0..footprint.layout.Footprint.Height {
                let start = footprint.row_start(y);
                for (x, pixel) in pixels[start..start + footprint.row]
                    .chunks_exact_mut(bpp)
                    .enumerate()
                {
                    fill(x as u32, y, pixel);
                }
            }
            staging.Unmap(0, None);
            let (texture, buffer) = locations(texture, &staging, footprint.layout);
            list.CopyTextureRegion(&texture, 0, 0, 0, &buffer, None);
        }
        Ok(staging)
    }

    pub(super) fn readback(
        &self,
        list: &ID3D12GraphicsCommandList,
        texture: &ID3D12Resource,
    ) -> Result<Readback> {
        let footprint = self.footprint(texture, 8)?;
        let buffer = self.buffer(
            D3D12_HEAP_TYPE_READBACK,
            footprint.bytes,
            D3D12_RESOURCE_STATE_COPY_DEST,
        )?;
        let (source, target) = locations(texture, &buffer, footprint.layout);
        // SAFETY: caller puts the texture in COPY_SOURCE and retains the returned buffer through the fence.
        unsafe { list.CopyTextureRegion(&target, 0, 0, 0, &source, None) };
        Ok(Readback { buffer, footprint })
    }
}

struct Footprint {
    layout: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
    bytes: u64,
    row: usize,
}

impl Footprint {
    fn row_start(&self, y: u32) -> usize {
        self.layout.Offset as usize + y as usize * self.layout.Footprint.RowPitch as usize
    }
}

pub(super) struct Readback {
    buffer: ID3D12Resource,
    footprint: Footprint,
}

impl Readback {
    pub(super) fn pixels(&self) -> Result<Vec<u8>> {
        let footprint = &self.footprint;
        let mut pixels =
            Vec::with_capacity(footprint.row * footprint.layout.Footprint.Height as usize);
        let mut data = std::ptr::null_mut();
        // SAFETY: the caller has observed the fence from the recorded copy. Copy only the unpadded rows.
        unsafe {
            self.buffer.Map(
                0,
                Some(&D3D12_RANGE {
                    Begin: 0,
                    End: footprint.bytes as usize,
                }),
                Some(&mut data),
            )?;
            let bytes = std::slice::from_raw_parts(data.cast::<u8>(), footprint.bytes as usize);
            for y in 0..footprint.layout.Footprint.Height {
                let start = footprint.row_start(y);
                pixels.extend_from_slice(&bytes[start..start + footprint.row]);
            }
            self.buffer
                .Unmap(0, Some(&D3D12_RANGE { Begin: 0, End: 0 }));
        }
        Ok(pixels)
    }
}

fn locations(
    texture: &ID3D12Resource,
    buffer: &ID3D12Resource,
    layout: D3D12_PLACED_SUBRESOURCE_FOOTPRINT,
) -> (D3D12_TEXTURE_COPY_LOCATION, D3D12_TEXTURE_COPY_LOCATION) {
    // SAFETY: these descriptors borrow the resources, so the copied COM pointer is never dropped.
    unsafe {
        (
            D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(texture),
                Type: D3D12_TEXTURE_COPY_TYPE_SUBRESOURCE_INDEX,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    SubresourceIndex: 0,
                },
            },
            D3D12_TEXTURE_COPY_LOCATION {
                pResource: std::mem::transmute_copy(buffer),
                Type: D3D12_TEXTURE_COPY_TYPE_PLACED_FOOTPRINT,
                Anonymous: D3D12_TEXTURE_COPY_LOCATION_0 {
                    PlacedFootprint: layout,
                },
            },
        )
    }
}

pub(super) fn transition(
    list: &ID3D12GraphicsCommandList,
    resource: &ID3D12Resource,
    before: D3D12_RESOURCE_STATES,
    after: D3D12_RESOURCE_STATES,
) {
    // SAFETY: caller tracks the previous state; this barrier borrows the live resource.
    unsafe {
        list.ResourceBarrier(&[D3D12_RESOURCE_BARRIER {
            Type: D3D12_RESOURCE_BARRIER_TYPE_TRANSITION,
            Flags: D3D12_RESOURCE_BARRIER_FLAG_NONE,
            Anonymous: D3D12_RESOURCE_BARRIER_0 {
                Transition: ManuallyDrop::new(D3D12_RESOURCE_TRANSITION_BARRIER {
                    pResource: std::mem::transmute_copy(resource),
                    Subresource: D3D12_RESOURCE_BARRIER_ALL_SUBRESOURCES,
                    StateBefore: before,
                    StateAfter: after,
                }),
            },
        }]);
    }
}
