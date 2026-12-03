//! Synthetic Intel XeSS-SR probe for a native D3D12 Arc A770, with no title or presenter.
#[cfg(not(all(windows, target_arch = "x86_64")))]
fn main() {
    eprintln!("xess_sr_probe requires x86_64 Windows");
    std::process::exit(1);
}

#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "xess_sr/gpu.rs"]
mod gpu;
#[cfg(all(windows, target_arch = "x86_64"))]
#[path = "xess_sr/sdk.rs"]
mod sdk;

#[cfg(all(windows, target_arch = "x86_64"))]
fn main() {
    if let Err(error) = probe::run() {
        eprintln!("FAIL: {error:#}");
        std::process::exit(1);
    }
}

#[cfg(all(windows, target_arch = "x86_64"))]
mod probe {
    use super::{
        gpu::{Gpu, transition},
        sdk::{Api, Context, Frame, Quality, Size},
    };
    use anyhow::{Context as _, Result, bail, ensure};
    use std::path::PathBuf;
    use windows::Win32::Graphics::Direct3D12::*;
    use windows::Win32::Graphics::Dxgi::Common::*;
    use windows::core::Interface;

    const OUTPUT: Size = Size { x: 1280, y: 720 };
    const COLOR: DXGI_FORMAT = DXGI_FORMAT_R16G16B16A16_FLOAT;
    const VELOCITY: DXGI_FORMAT = DXGI_FORMAT_R16G16_FLOAT;
    const DEPTH: DXGI_FORMAT = DXGI_FORMAT_R32_FLOAT;
    const READ: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_NON_PIXEL_SHADER_RESOURCE;
    const UPLOAD: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_COPY_DEST;
    const WRITE: D3D12_RESOURCE_STATES = D3D12_RESOURCE_STATE_UNORDERED_ACCESS;
    const FLAT: [u16; 4] = [0x3400, 0x3800, 0x3a00, 0];
    const BACKGROUND: [u16; 4] = [0x3000, 0x3400, 0x3800, 0];
    const FOREGROUND: [u16; 4] = [0x3a00, 0x3800, 0x3400, 0];
    const WARM: [u16; 4] = [0x3a00, 0x3800, 0x3800, 0];
    const COOL: [u16; 4] = [0x3400, 0x3800, 0x3800, 0];

    struct Sample {
        name: &'static str,
        color: [u16; 4],
        moving: Option<u32>,
        jitter: [f32; 2],
        reset: bool,
    }

    impl Sample {
        fn flat(name: &'static str, color: [u16; 4], reset: bool) -> Self {
            Self {
                name,
                color,
                moving: None,
                jitter: [0.0, 0.0],
                reset,
            }
        }

        fn moving(step: u32, jitter: [f32; 2]) -> Self {
            Self {
                name: "moving foreground",
                color: BACKGROUND,
                moving: Some(step),
                jitter,
                reset: step == 0,
            }
        }

        fn center(&self, size: Size) -> f32 {
            size.x as f32 * 0.43 + 2.0 * self.moving.unwrap_or_default() as f32
        }

        fn covers(&self, size: Size, x: u32, y: u32) -> bool {
            if self.moving.is_none() {
                return false;
            }
            // Projection shifts geometry by jitter; the sample in the nominal
            // image moves the other way. Apply the same coverage test to all inputs.
            let x = x as f32 + 0.5 - self.jitter[0];
            let y = y as f32 + 0.5 - self.jitter[1];
            (x - self.center(size)).abs() < size.x as f32 * 0.12
                && (y - size.y as f32 * 0.5).abs() < size.y as f32 * 0.19
        }
    }

    fn write_half(pixel: &mut [u8], values: &[u16]) {
        for (channel, value) in pixel.chunks_exact_mut(2).zip(values) {
            channel.copy_from_slice(&value.to_le_bytes());
        }
    }

    fn half(value: u16) -> f32 {
        let sign = if value & 0x8000 == 0 { 1.0 } else { -1.0 };
        let fraction = (value & 0x3ff) as f32;
        match (value >> 10) & 31 {
            0 => sign * fraction * 2f32.powi(-24),
            31 if fraction == 0.0 => sign * f32::INFINITY,
            31 => f32::NAN,
            exponent => sign * (1.0 + fraction / 1024.0) * 2f32.powi(exponent as i32 - 15),
        }
    }

    fn render(
        gpu: &mut Gpu,
        context: &Context<'_>,
        input: Size,
        sample: &Sample,
    ) -> Result<Vec<u8>> {
        let (_allocator, list) = gpu.open_list()?;
        let color = gpu.texture(
            "XeSS probe color",
            input,
            COLOR,
            D3D12_RESOURCE_FLAG_NONE,
            UPLOAD,
        )?;
        let motion = gpu.texture(
            "XeSS probe low-resolution velocity",
            input,
            VELOCITY,
            D3D12_RESOURCE_FLAG_NONE,
            UPLOAD,
        )?;
        let depth = gpu.texture(
            "XeSS probe inverted depth",
            input,
            DEPTH,
            D3D12_RESOURCE_FLAG_NONE,
            UPLOAD,
        )?;
        let output = gpu.texture(
            "XeSS probe output",
            OUTPUT,
            COLOR,
            D3D12_RESOURCE_FLAG_ALLOW_UNORDERED_ACCESS,
            UPLOAD,
        )?;
        let _uploads = [
            gpu.upload(&list, &color, 8, |x, y, dst| {
                let value = if sample.covers(input, x, y) {
                    FOREGROUND
                } else {
                    sample.color
                };
                write_half(dst, &value);
            })?,
            gpu.upload(&list, &motion, 4, |x, y, dst| {
                // Object moves right two input pixels per frame. XeSS wants current to previous.
                let dx = if sample.moving.is_some_and(|step| step > 0) && sample.covers(input, x, y)
                {
                    0xc000
                } else {
                    0
                };
                write_half(dst, &[dx, 0]);
            })?,
            gpu.upload(&list, &depth, 4, |x, y, dst| {
                let z: f32 = if sample.covers(input, x, y) {
                    0.875
                } else {
                    0.125
                };
                dst.copy_from_slice(&z.to_le_bytes());
            })?,
            gpu.upload(&list, &output, 8, |_, _, dst| write_half(dst, &[0x7e00; 4]))?,
        ];
        for texture in [&color, &motion, &depth] {
            transition(&list, texture, UPLOAD, READ);
        }
        transition(&list, &output, UPLOAD, WRITE);
        let mut frame = Frame::default();
        frame.color = color.as_raw();
        frame.velocity = motion.as_raw();
        frame.depth = depth.as_raw();
        frame.output = output.as_raw();
        frame.jitter_x = sample.jitter[0];
        frame.jitter_y = sample.jitter[1];
        frame.exposure = 1.0;
        frame.reset = u32::from(sample.reset);
        frame.input = input;
        context
            .execute(&list, &frame)
            .with_context(|| format!("recording {}", sample.name))?;
        // The UAV-to-copy transition orders the SDK's writes before CopyTextureRegion.
        transition(&list, &output, WRITE, D3D12_RESOURCE_STATE_COPY_SOURCE);
        let readback = gpu.readback(&list, &output)?;
        let fence = gpu.submit_and_wait(&list)?;
        gpu.check_messages()?;
        let pixels = readback.pixels()?;
        let hash = blake3::hash(&pixels);
        println!(
            "frame={} fence={fence} reset={} jitter={:?} moving_step={:?} readback_bytes={} blake3={hash}",
            sample.name,
            sample.reset,
            sample.jitter,
            sample.moving,
            pixels.len()
        );
        verify_pixels(&pixels)?;
        Ok(pixels)
    }

    fn rgba(pixel: &[u8]) -> [f32; 4] {
        std::array::from_fn(|c| half(u16::from_le_bytes([pixel[2 * c], pixel[2 * c + 1]])))
    }

    fn verify_pixels(pixels: &[u8]) -> Result<()> {
        ensure!(
            pixels.len() == OUTPUT.x as usize * OUTPUT.y as usize * 8,
            "readback size mismatch"
        );
        for (i, pixel) in pixels.chunks_exact(8).enumerate() {
            let [r, g, b, a] = rgba(pixel);
            ensure!(
                r.is_finite() && g.is_finite() && b.is_finite(),
                "unwritten or invalid RGB at output pixel {i}"
            );
            ensure!(
                (a - 1.0).abs() <= 0.002,
                "output alpha is {a} at pixel {i}, expected 1"
            );
        }
        Ok(())
    }

    fn region(pixels: &[u8], x: u32, y: u32) -> [f32; 3] {
        // 9×9 interior window, in output pixels.
        let mut sum = [0.0; 3];
        for y in y - 4..=y + 4 {
            for x in x - 4..=x + 4 {
                let at = (y * OUTPUT.x + x) as usize * 8;
                let p = rgba(&pixels[at..at + 8]);
                for (sum, channel) in sum.iter_mut().zip(p) {
                    *sum += channel / 81.0;
                }
            }
        }
        sum
    }

    fn expected(color: [u16; 4]) -> [f32; 3] {
        [half(color[0]), half(color[1]), half(color[2])]
    }

    fn distance(a: [f32; 3], b: [f32; 3]) -> f32 {
        a.into_iter()
            .zip(b)
            .map(|(a, b)| (a - b).abs())
            .fold(0.0, f32::max)
    }

    fn region_matches(label: &str, actual: [f32; 3], reference: [f32; 3]) -> Result<()> {
        let difference = distance(actual, reference);
        println!(
            "region={label} actual={actual:.5?} expected={reference:.5?} max_error={difference:.6}"
        );
        ensure!(difference < 0.08, "{label}: unexpected output color");
        Ok(())
    }

    fn validate(gpu: &mut Gpu, context: &Context<'_>, input: Size) -> Result<()> {
        let sample = Sample::flat("flat color", FLAT, true);
        let flat = render(gpu, context, input, &sample)?;
        let center = |pixels: &[u8]| region(pixels, OUTPUT.x / 2, OUTPUT.y / 2);
        region_matches("flat color", center(&flat), expected(FLAT))?;

        let jitters = [
            [0.0, -0.167],
            [-0.25, 0.167],
            [0.25, -0.389],
            [-0.375, -0.056],
            [0.125, 0.278],
            [-0.125, -0.278],
        ];
        let mut edge_centers = Vec::new();
        for (step, jitter) in jitters.into_iter().enumerate() {
            let sample = Sample::moving(step as u32, jitter);
            let pixels = render(gpu, context, input, &sample)?;
            let x = (sample.center(input) * OUTPUT.x as f32 / input.x as f32).round() as u32;
            region_matches(
                "foreground",
                region(&pixels, x, OUTPUT.y / 2),
                expected(FOREGROUND),
            )?;
            region_matches(
                "background",
                region(&pixels, OUTPUT.x / 8, OUTPUT.y / 2),
                expected(BACKGROUND),
            )?;
            let mut first = None;
            let mut last = 0;
            for x in 0..OUTPUT.x {
                let at = ((OUTPUT.y / 2) * OUTPUT.x + x) as usize * 8;
                if rgba(&pixels[at..at + 8])[0] >= 0.4375 {
                    first.get_or_insert(x);
                    last = x;
                }
            }
            let first = first.context("no visible moving edge")?;
            let observed = (first + last) as f32 * 0.5;
            println!("moving_edge expected_center={x} observed_center={observed:.2}");
            ensure!(
                (observed - x as f32).abs() < 6.0,
                "moving output did not follow the synthetic geometry"
            );
            edge_centers.push(observed);
        }
        ensure!(
            edge_centers[5] - edge_centers[0] > 8.0,
            "moving geometry did not advance"
        );

        let mut control = Sample::moving(jitters.len() as u32, [0.375, 0.056]);
        control.name = "history control keep";
        let keep_history = render(gpu, context, input, &control)?;

        let mut reset_regions = Vec::new();
        for (name, color) in [("warm", WARM), ("cool", COOL)] {
            for step in 0..3 {
                let sample = Sample::flat(name, color, step == 0);
                let pixels = render(gpu, context, input, &sample)?;
                if step == 2 {
                    region_matches(name, center(&pixels), expected(color))?;
                }
            }
            let sample = Sample::flat("reset to shared gray", [0x3800; 4], true);
            let pixels = render(gpu, context, input, &sample)?;
            let region = center(&pixels);
            region_matches("reset gray", region, [0.5; 3])?;
            reset_regions.push(region);
        }
        let reset_delta = distance(reset_regions[0], reset_regions[1]);
        println!("history_reset_seed_delta={reset_delta:.6}");
        ensure!(
            reset_delta < 0.01,
            "reset output depends on the preceding history"
        );

        // Replay the exact leading sequence before changing only resetHistory
        // on the control frame. This checks that the flag alters output.
        for (step, jitter) in jitters.into_iter().enumerate() {
            let sample = Sample::moving(step as u32, jitter);
            render(gpu, context, input, &sample)?;
        }
        control.name = "history control reset";
        control.reset = true;
        let discard_history = render(gpu, context, input, &control)?;
        let mut changed_pixels = 0;
        let mut max_error = 0.0f32;
        for (keep, discard) in keep_history
            .chunks_exact(8)
            .zip(discard_history.chunks_exact(8))
        {
            let [r1, g1, b1, _] = rgba(keep);
            let [r2, g2, b2, _] = rgba(discard);
            let delta = distance([r1, g1, b1], [r2, g2, b2]);
            changed_pixels += usize::from(delta > 1.0 / 1024.0);
            max_error = max_error.max(delta);
        }
        println!(
            "history_reset_control changed_pixels={changed_pixels} max_rgb_delta={max_error:.6}"
        );
        ensure!(
            changed_pixels > 0,
            "reset/no-reset control did not show an observable RGB difference"
        );
        Ok(())
    }

    pub(super) fn run() -> Result<()> {
        let mut args = std::env::args_os().skip(1);
        let usage = "xess_sr_probe <absolute-path-to-v3.0.2-libxess.dll> [--quality quality|ultra-quality] [--debug]";
        let path = match args.next() {
            Some(arg) if arg == "--help" || arg == "-h" => {
                println!("{usage}");
                return Ok(());
            }
            Some(arg) => PathBuf::from(arg),
            None => bail!("{usage}"),
        };
        let mut quality = Quality::UltraQuality;
        let mut debug = false;
        while let Some(arg) = args.next() {
            match arg.to_str() {
                Some("--debug") => debug = true,
                Some("--quality") => {
                    quality = match args.next().as_deref().and_then(|v| v.to_str()) {
                        Some("quality") => Quality::Quality,
                        Some("ultra-quality") => Quality::UltraQuality,
                        _ => bail!("{usage}"),
                    };
                }
                _ => bail!("{usage}"),
            }
        }
        let api = Api::load(&path)?;
        let mut gpu = Gpu::open(debug)?;
        let texture = D3D12_FORMAT_SUPPORT1_TEXTURE2D | D3D12_FORMAT_SUPPORT1_SHADER_LOAD;
        gpu.format(
            COLOR,
            texture | D3D12_FORMAT_SUPPORT1_TYPED_UNORDERED_ACCESS_VIEW,
            D3D12_FORMAT_SUPPORT2_UAV_TYPED_STORE,
        )?;
        gpu.format(VELOCITY, texture, D3D12_FORMAT_SUPPORT2_NONE)?;
        gpu.format(DEPTH, texture, D3D12_FORMAT_SUPPORT2_NONE)?;
        println!(
            "contract=color:RGBA16F velocity:RG16F(current_to_previous_px,low_res) depth:R32_FLOAT(inverted) output:RGBA16F states:COPY_DEST->NPSR/UAV->COPY_SOURCE queue:DIRECT"
        );
        let result = (|| {
            let context = api.create(&gpu.device)?;
            let input = context.init(OUTPUT, quality)?;
            validate(&mut gpu, &context, input)?;
            context.finish()
        })();
        let messages = gpu.check_messages();
        result.and(messages)?;
        println!("PASS: A770 XeSS-SR context, execution, fences, readback and history reset");
        Ok(())
    }
}
