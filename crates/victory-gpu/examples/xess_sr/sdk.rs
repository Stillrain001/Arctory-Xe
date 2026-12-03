//! D3D12 XeSS-SR ABI for Intel's v3.0.2 SDK package.
use anyhow::{Context as _, Result, bail, ensure};
use std::ffi::{CStr, c_char, c_void};
use std::path::Path;
use windows::Win32::Foundation::{FreeLibrary, HMODULE};
use windows::Win32::Graphics::Direct3D12::{ID3D12Device, ID3D12GraphicsCommandList};
use windows::Win32::System::LibraryLoader::{
    GetProcAddress, LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR, LOAD_LIBRARY_SEARCH_SYSTEM32, LoadLibraryExW,
};
use windows::core::{Interface, PCSTR, PCWSTR};

type Handle = *mut c_void;
const PINNED_DLL_BLAKE3: &str = "e8162cd6fa810cb09bd9b54827ed692a097ce35f618e7f65c006493bd8e7140f";
const OLD_DRIVER: i32 = 2;
const INVERTED_DEPTH: u32 = 1 << 1;
const LDR_INPUT_COLOR: u32 = 1 << 6;

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
struct Version {
    major: u16,
    minor: u16,
    patch: u16,
    reserved: u16,
}

impl std::fmt::Display for Version {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "{}.{}.{}", self.major, self.minor, self.patch)
    }
}

#[repr(C)]
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Size {
    pub x: u32,
    pub y: u32,
}

#[repr(i32)]
#[derive(Clone, Copy, Debug)]
pub(super) enum Quality {
    Quality = 103,
    UltraQuality = 104,
}

#[repr(C)]
struct Init {
    output: Size,
    quality: Quality,
    flags: u32,
    creation_node: u32,
    visible_node: u32,
    temp_buffer: *mut c_void,
    buffer_offset: u64,
    temp_texture: *mut c_void,
    texture_offset: u64,
    pipeline_library: *mut c_void,
}

#[repr(C)]
#[derive(Default)]
pub(super) struct Frame {
    pub color: *mut c_void,
    pub velocity: *mut c_void,
    pub depth: *mut c_void,
    exposure_texture: *mut c_void,
    mask: *mut c_void,
    pub output: *mut c_void,
    pub jitter_x: f32,
    pub jitter_y: f32,
    pub exposure: f32,
    pub reset: u32,
    pub input: Size,
    color_base: Size,
    velocity_base: Size,
    depth_base: Size,
    mask_base: Size,
    reserved: Size,
    output_base: Size,
    descriptor_heap: *mut c_void,
    descriptor_offset: u32,
}

const _: () = {
    assert!(size_of::<Version>() == 8);
    assert!(size_of::<Init>() == 64);
    assert!(std::mem::offset_of!(Init, temp_buffer) == 24);
    assert!(size_of::<Frame>() == 136);
    assert!(std::mem::offset_of!(Frame, output) == 40);
    assert!(std::mem::offset_of!(Frame, input) == 64);
    assert!(std::mem::offset_of!(Frame, descriptor_heap) == 120);
};

struct Library(HMODULE);

impl Drop for Library {
    fn drop(&mut self) {
        // SAFETY: this is the reference obtained by LoadLibraryExW.
        let _ = unsafe { FreeLibrary(self.0) };
    }
}

pub(super) struct Api {
    get_version: unsafe extern "C" fn(*mut Version) -> i32,
    get_xefx: unsafe extern "C" fn(Handle, *mut Version) -> i32,
    create: unsafe extern "C" fn(*mut c_void, *mut Handle) -> i32,
    optimal_driver: unsafe extern "C" fn(Handle) -> i32,
    logging: unsafe extern "C" fn(Handle, i32, extern "C" fn(*const c_char, i32)) -> i32,
    init: unsafe extern "C" fn(Handle, *const Init) -> i32,
    input_size:
        unsafe extern "C" fn(Handle, *const Size, Quality, *mut Size, *mut Size, *mut Size) -> i32,
    execute: unsafe extern "C" fn(Handle, *mut c_void, *const Frame) -> i32,
    destroy: unsafe extern "C" fn(Handle) -> i32,
    _library: Library,
}

fn success(call: &str, code: i32) -> Result<()> {
    if code == 0 {
        return Ok(());
    }
    let name = match code {
        2 => "WARNING_OLD_DRIVER",
        -1 => "ERROR_UNSUPPORTED_DEVICE",
        -2 => "ERROR_UNSUPPORTED_DRIVER",
        -3 => "ERROR_UNINITIALIZED",
        -4 => "ERROR_INVALID_ARGUMENT",
        -5 => "ERROR_DEVICE_OUT_OF_MEMORY",
        -6 => "ERROR_DEVICE",
        -8 => "ERROR_INVALID_CONTEXT",
        -9 => "ERROR_OPERATION_IN_PROGRESS",
        -10 => "ERROR_UNSUPPORTED",
        -11 => "ERROR_CANT_LOAD_LIBRARY",
        -12 => "ERROR_WRONG_CALL_ORDER",
        _ => "unrecognized XeSS result",
    };
    bail!("{call}: {name} ({code})")
}

extern "C" fn sdk_log(message: *const c_char, level: i32) {
    use std::io::Write as _;
    if !message.is_null() {
        // SAFETY: Intel guarantees a terminated UTF-8 string for this callback's duration.
        let text = unsafe { CStr::from_ptr(message) }.to_string_lossy();
        let _ = writeln!(
            std::io::stderr().lock(),
            "xess log {level}: {}",
            text.trim_end()
        );
    }
}

impl Api {
    pub(super) fn load(path: &Path) -> Result<Self> {
        use std::os::windows::ffi::OsStrExt as _;
        ensure!(path.is_absolute(), "pass an absolute libxess.dll path");
        let path = path
            .canonicalize()
            .with_context(|| format!("locating {}", path.display()))?;
        ensure!(
            path.file_name()
                .is_some_and(|n| n.eq_ignore_ascii_case("libxess.dll")),
            "the D3D12 SDK runtime must be named libxess.dll"
        );
        let mut hasher = blake3::Hasher::new();
        hasher
            .update_reader(std::fs::File::open(&path)?)
            .with_context(|| format!("hashing {}", path.display()))?;
        let digest = hasher.finalize();
        ensure!(
            digest.to_hex().as_str() == PINNED_DLL_BLAKE3,
            "libxess.dll does not match the official v3.0.2 archive (BLAKE3 {digest})"
        );
        let wide: Vec<u16> = path.as_os_str().encode_wide().chain([0]).collect();
        // SAFETY: a terminated absolute path with a restricted dependency search.
        let library = Library(
            unsafe {
                LoadLibraryExW(
                    PCWSTR(wide.as_ptr()),
                    None,
                    LOAD_LIBRARY_SEARCH_DLL_LOAD_DIR | LOAD_LIBRARY_SEARCH_SYSTEM32,
                )
            }
            .with_context(|| format!("loading {}", path.display()))?,
        );
        macro_rules! symbol {
            ($name:literal) => {{
                let name: &CStr = $name;
                // SAFETY: these exports have the x64 C signatures declared by the pinned SDK.
                unsafe {
                    let ptr = GetProcAddress(library.0, PCSTR(name.as_ptr().cast())).with_context(
                        || format!("missing XeSS export {}", name.to_string_lossy()),
                    )?;
                    std::mem::transmute(ptr)
                }
            }};
        }
        let api = Self {
            get_version: symbol!(c"xessGetVersion"),
            get_xefx: symbol!(c"xessGetIntelXeFXVersion"),
            create: symbol!(c"xessD3D12CreateContext"),
            optimal_driver: symbol!(c"xessIsOptimalDriver"),
            logging: symbol!(c"xessSetLoggingCallback"),
            init: symbol!(c"xessD3D12Init"),
            input_size: symbol!(c"xessGetOptimalInputResolution"),
            execute: symbol!(c"xessD3D12Execute"),
            destroy: symbol!(c"xessDestroyContext"),
            _library: library,
        };
        let mut version = Version::default();
        // SAFETY: the SDK fills a version structure of the documented layout.
        success("xessGetVersion", unsafe { (api.get_version)(&mut version) })?;
        println!(
            "sdk_package=v3.0.2 sr_api={version} dll_blake3={digest} dll={}",
            path.display()
        );
        Ok(api)
    }

    pub(super) fn create(&self, device: &ID3D12Device) -> Result<Context<'_>> {
        let mut handle = std::ptr::null_mut();
        // SAFETY: the native D3D12 device and output handle are valid.
        success("xessD3D12CreateContext", unsafe {
            (self.create)(device.as_raw(), &mut handle)
        })?;
        ensure!(!handle.is_null(), "XeSS returned a null context");
        let context = Context { handle, api: self };
        // SAFETY: context is live and all API calls are on the creating thread.
        unsafe {
            success("xessSetLoggingCallback", (self.logging)(handle, 1, sdk_log))?;
            let driver = (self.optimal_driver)(handle);
            if driver != OLD_DRIVER {
                success("xessIsOptimalDriver", driver)?;
            }
            println!("context=create_ok xessIsOptimalDriver={driver}");
        }
        Ok(context)
    }
}

pub(super) struct Context<'a> {
    handle: Handle,
    api: &'a Api,
}

impl Context<'_> {
    pub(super) fn init(&self, output: Size, quality: Quality) -> Result<Size> {
        let flags = INVERTED_DEPTH | LDR_INPUT_COLOR;
        let p = Init {
            output,
            quality,
            flags,
            creation_node: 0,
            visible_node: 0,
            temp_buffer: std::ptr::null_mut(),
            buffer_offset: 0,
            temp_texture: std::ptr::null_mut(),
            texture_offset: 0,
            pipeline_library: std::ptr::null_mut(),
        };
        let (mut optimal, mut min, mut max) = (Size::default(), Size::default(), Size::default());
        let mut xefx = Version::default();
        // SAFETY: the context belongs to this thread and the parameter structs are valid.
        unsafe {
            success("xessD3D12Init", (self.api.init)(self.handle, &p))?;
            success(
                "xessGetIntelXeFXVersion",
                (self.api.get_xefx)(self.handle, &mut xefx),
            )?;
            success(
                "xessGetOptimalInputResolution",
                (self.api.input_size)(
                    self.handle,
                    &output,
                    quality,
                    &mut optimal,
                    &mut min,
                    &mut max,
                ),
            )?;
        }
        ensure!(
            (1..=output.x).contains(&optimal.x)
                && (1..=output.y).contains(&optimal.y)
                && (min.x..=max.x).contains(&optimal.x)
                && (min.y..=max.y).contains(&optimal.y),
            "invalid XeSS input size {optimal:?}, range {min:?} to {max:?}"
        );
        println!(
            "context=init_ok quality={quality:?} flags=0x{flags:x} input={optimal:?} min={min:?} max={max:?} output={output:?} intel_xefx={xefx}"
        );
        Ok(optimal)
    }

    pub(super) fn execute(&self, list: &ID3D12GraphicsCommandList, frame: &Frame) -> Result<()> {
        // SAFETY: the caller holds the open list and all bound resources through queue completion.
        success("xessD3D12Execute", unsafe {
            (self.api.execute)(self.handle, list.as_raw(), frame)
        })
    }

    fn close(&mut self) -> Result<()> {
        if self.handle.is_null() {
            return Ok(());
        }
        let handle = std::mem::replace(&mut self.handle, std::ptr::null_mut());
        // SAFETY: called on the owner thread, after every submitted list has completed.
        success("xessDestroyContext", unsafe { (self.api.destroy)(handle) })
    }

    pub(super) fn finish(mut self) -> Result<()> {
        self.close()?;
        println!("context=destroy_ok");
        Ok(())
    }
}

impl Drop for Context<'_> {
    fn drop(&mut self) {
        if let Err(error) = self.close() {
            eprintln!("cleanup: {error:#}");
        }
    }
}
