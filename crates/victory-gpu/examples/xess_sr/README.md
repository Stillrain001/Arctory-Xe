# Intel XeSS-SR D3D12 probe

`xess_sr_probe` is a Windows x64 example in the `victory-gpu` Cargo package. It opens the Intel Arc A770 (PCI 8086:56a0) through native DXGI/D3D12 and uses one DIRECT queue. It runs headless with generated textures and owns the XeSS context on the recording thread.

## Build offline

From the repository root, with the workspace toolchain and dependencies already cached:

```powershell
$env:CARGO_TARGET_DIR = 'D:\Temp\arctory-xe-xess-sr-prototype\target'
cargo build --offline --locked -p victory-gpu --example xess_sr_probe
```

## Get the pinned Intel runtime

Use the official `XeSS_SDK_3.0.2.zip` release. Verify the archive's SHA-256 is `88b8a373f30e33f3558a77a93e634f11b8132fc3047ea1a8edeead32b8471990`. Extract the package into a directory outside the repository and keep its license alongside the extracted SDK. The probe checks that the D3D12 `bin\libxess.dll` matches the binary in the official archive before loading it. Intel lists Microsoft VC++ Redistributable 14.40.33810 or newer as a runtime requirement. [Intel release](https://github.com/intel/xess/releases/tag/v3.0.2) · [SDK license](https://github.com/intel/xess/blob/v3.0.2/LICENSE.txt) · [Intel deployment requirements](https://github.com/intel/xess/blob/v3.0.2/doc/xess_sr_developer_guide_english.md#L213-L237)

## Run the GPU probe

Set `$dll` to the absolute path of the verified SDK DLL. The optional `--debug` flag enables the Windows D3D12 debug layer and fails the probe on InfoQueue errors. The flag requires Windows Graphics Tools. The probe returns 0 for verified success, 1 for setup, recording or validation failure, and 2 if completion of a submitted list cannot be established. A failure after submission ends the probe process with GPU ownership still intact. Each fence wait is bounded to 30 seconds.

```powershell
$exe = Join-Path $env:CARGO_TARGET_DIR 'debug\examples\xess_sr_probe.exe'
& $exe $dll --quality ultra-quality --debug
& $exe $dll --quality quality --debug
```

Each run uses 1280×720 output and queries the corresponding optimal, minimum and maximum input sizes. The probe runs 23 synthetic frames on one context. It compares constant-color output, tracks a moving foreground with current-to-previous RG16F motion and two R32_FLOAT reverse-depth values, and compares the result of resetting two distinct histories to the same input. It also replays the same motion history twice and checks that toggling only the final `resetHistory` produces an observable RGB difference. Each frame starts with NaN-poisoned RGBA16F output. The probe checks finite RGB and alpha 1.0 over every pixel, reports a BLAKE3 readback digest and measures interior colors and moving-edge position. The motion/depth/jitter case checks the combined input contract and visual outcome. The metrics do not attribute changes to individual SDK inputs.

## Before a game integration

The probe uses its own resources, one recorder and one queue. Game integration still needs validation of the title's actual velocity, depth, color, jitter, output rectangles and alpha consumer. It also needs a list submission and lifetime contract that covers concurrent recording, cancellation, resize, context teardown and safe fallback. Establish an XeSS-off stability baseline for the game's queue path before attributing new failures.

