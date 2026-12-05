# Arctory-Xe

An independent continuation of the **VIctory** line: a compatibility layer that
runs the Xbox Series build of *Grand Theft Auto VI* (`game_scarlett_master.exe`,
v1.0.2.1) natively on Windows, on both NVIDIA and Intel Arc GPUs.

> **This repository contains no game files, code or assets.** You supply your own
> legally obtained copy of the title. It is not affiliated with or endorsed by
> the title's developer or publisher, nor by NVIDIA or Intel. See
> [docs/asset-policy.md](docs/asset-policy.md).

## Repository status (2026-12-05)

The original upstream `trustno1-coder/VIctory-NVIDIA` was taken down by a DMCA
notice (2026-12-01) and is unreachable; its history is **not** a prerequisite.
This repository keeps:

| Branch | What it is |
| --- | --- |
| `main` | the development line (default branch) |
| `old` | the import snapshot — preserved untouched |
| `checkpoint/*` | pinned checkpoints (diagnostics, render fixes) |

All work is clean-room: metadata, counts, specs and test definitions only.

## Reporting a problem

Attach **both** logs of the run that went wrong; without them we can only guess.

1. **Play log**: `%LOCALAPPDATA%\victory\logs\victory-nvidia-play-<date>-<time>-*.log`
   (with `VICTORY_HOME` set, under `<VICTORY_HOME>\logs`). The window names it on
   its `Log:` line at startup.
2. **Crash log**: `%LOCALAPPDATA%\VIctory\data\7952987A\crashes.log`, plus the
   newest `victory-<date>-<time>-*.crash.log` in `...\temp\` if one exists.

Also state: GPU (and driver), Windows version, commit SHA, the exact `--set`
settings, the starting save/cache used, and whether the top overlay reported
`N draws skipped / cannot be converted`.

Start every report run with the diagnostics on: `VICTORY_FPS_LINE=1` and
`VICTORY_ADVISOR=1`.

## Supported hardware

| GPU | Status |
| --- | --- |
| Intel Arc (A770 and similar) | **the supported target** — developed and verified here |
| NVIDIA RTX / AMD RDNA | **not supported by this line** (upstream was NVIDIA-targeted; we run Arc) |

This line is built around Intel Arc: the launch discipline, the shader fallback
and the memory measurements below are Arc results. Other cards may boot from
the same code, but they are not a supported configuration here.

**Intel Arc and `barycentrics`.** Arc reports `BarycentricsSupported=false`.
About **4,870** shaders read barycentric weights; their pipelines are refused by
the driver unless the fallback path is used:

- `VICTORY_PS_INTERP=attr` — do not declare `SV_Barycentrics`; read weights from
  ordinary attributes instead;
- `VICTORY_BARY_REBUILT=1` — experimental rebuild of screen-space weights in
  VS/mesh. Requires **every** intermediate stage (VS, mesh, rect geometry) to
  emit the same attribute; keep it off unless that chain is verified — an
  incomplete chain can get the device removed.

The translator keys its output by host capability, so caches stay valid per GPU
and are safe to share between machines of the same card class.

## Quick start

```powershell
# fixed profile used by every measured run
victory.exe play <game_scarlett_master.exe> --series-s --dlss off `
  --no-framegen-ready --fps 30 `
  --set VICTORY_FPS_LINE=1 --set VICTORY_ADVISOR=1
```

- **Never point the launcher at the live profile**: copy a clean checkpoint save
  into the run directory and set `VICTORY_CACHE_DIR` / `VICTORY_DATA_DIR` /
  `VICTORY_HOME` to per-run directories.
- **One shared shader cache** per card class (content-addressed); do not copy it
  per run.
- Keep the host memory healthy: the layer mirrors title buffers and keeps pools;
  see the memory notes below before long sessions.

## Built from many projects

This tree is the end of a comparison, not the start. We built, ran and measured
the line on real hardware: Leonida, Marvisak's VIctory, fxceless's fork, the
7900 XTX fork, Belobug's AMD fork, DexNom's fork, Kelvaroq's, CGBJ's cool_fox,
foxhound and the *Megafork* line, plus our own earlier branches
(`codex/window-*`, `checkpoint/*`). On each we recorded what stopped it, fixed
or worked around it, measured, and carried the lesson forward.

### What this project brings

- **Diagnostics first**: capability-gated pipeline refusal reporting, per-run
  memory telemetry (`procmem`, sampler with pages-in/out), address-space
  breakdowns, and a fixed launch/diagnostic baseline so two agents measure the
  same thing.
- **Cache discipline**: content-addressed DXIL shader cache and pipeline
  library, shared across runs, keyed by host capability.
- **Barycentrics fallback path** for GPUs without the feature (above).
- **Records over claims**: every measured run keeps its scripts, logs and
  evidence paths.

### Base and history

The current source derives from VIctory and the NVIDIA fork, with Arctory-Xe
changes. The published `main` history starts with the upstream source
baseline and preserves the Arctory-Xe development commits in order. The previous development history
is preserved in a separate archive. Work in progress is kept on `checkpoint/*`
and `codex/*` branches.

## How we ran it (reproduction)

Every number in this repository comes from the same harness, so two people get
the same measurement.

**Environment**: Windows 11, Intel Arc A770; title `game_scarlett_master.exe`
v1.0.2.1, Series S profile, DLSS off, frame generation off, 30 FPS cap.

**Isolation**: each run gets its own `VICTORY_HOME` / `VICTORY_CACHE_DIR` /
`VICTORY_DATA_DIR`. The shader cache is a *shared* content-addressed tree
(junction-mounted), and the save starts from a clean checkpoint copy — never the
live `%LOCALAPPDATA%\Arctory-Xe` data.

**Collected per run**:

- `sampler-qpc.jsonl` (~1 Hz): private bytes, working set, system commit/limit,
  available physical, **pages in/out**;
- `monitor.jsonl`: process private/working set + window title (fps, ms/frame,
  draws/frame);
- `logs\victory.log`: `procmem` (console/host/images/mapped), `memory now`
  (DXGI local/budget), `compilemem`, pipeline refusals;
- `vminfo.jsonl`: address-space census via `VirtualQueryEx`
  (type/protection/size buckets, top regions);
- optionally ETW (`VirtualAllocation` + `HardFaults`) for allocation churn.

**Representative results** (same scene, same cache start, 240 s):

| Run | Private peak | DXGI local | PagesIn peak | Outcome |
|---|---|---|---|---|
| baseline (terrain) | ~21.8 GiB | 11.3 / 13.1 GiB (86%) | 78 k/s | device removed @ ~120–135 s |
| `VICTORY_MEMORY_CARD_MB=1024` | ~21.5 GiB | 11.5 / 13.5 GiB (85%) | — | **ran the full 240 s, no DRED** |
| `VICTORY_CARD_BUFFERS=0` | **~51 GiB** | — | — | system commit 85.6/85.7 GiB → crash @165 s |

Further measured findings: the layer's private commit peaks at ~19–22 GiB and
the unexplained remainder (~10–12 GiB) is resource/pool churn — an ETW capture
showed ~100 GiB of virtual-address alloc/free in 2 minutes with ~580k page
faults; and **376 pipelines are refused on Arc** because they need
`barycentrics` (4,870 shaders use them), which is why some glass/decal/prop
draws are skipped unless the fallback above is enabled.

Reproduce with:

```powershell
powershell -NoProfile -ExecutionPolicy Bypass -File .\run-staged-test.ps1 `
  -Batch card_mb1024 -MaxSeconds 240
```

(one batch = one variable at a time; scripts and per-run evidence are kept
outside this repository together with the numbered reports.)

## Where it stands

Measured on one PC (Windows 11, 12 logical cores, 32 GB RAM, Intel Arc A770):
the title runs at 3–6 fps in heavy scenes, and long sessions were ending in
device removal until the launch discipline above was applied. Current focus:
memory pressure (private commit peaked at ~19–22 GiB; system commit limit was
reached once) and the render gaps caused by unsupported shader features.

Known open items:

- **No ray tracing** — the title's own RT is off; indirect light/reflections are
  estimates.
- **Intel Arc shader coverage** — pipelines needing `barycentrics` are skipped
  unless the fallback is enabled; textures/props tied to those shaders can be
  missing (window glass, decals, some props).
- **Memory** — spikes scale with resource churn; the lease/pool policy is still
  being tuned.

## How to run it

`victory.exe play <title.exe>` with the profile above. Switches live in
`victory.example.toml` and the F1 settings menu; environment overrides use
`VICTORY_*`. Logs go to `VICTORY_HOME\logs`; crash dumps to `VICTORY_DATA_DIR`.

## How it works, and the findings

The layer translates the title's Xbox shaders to DXIL, builds D3D12 pipelines,
and mirrors title memory into host copies with residency and budget control.
Measurements, bug journals and the launch/diagnostic baseline are kept as
numbered reports alongside the run data (outside this repository).

## Credits

Built on the work of the VIctory authors and the many forks listed above
(Leonida, Marvisak, fxceless, avatarmanz, Belobug, DexNom, Kelvaroq,
readmet3xt-lab/foxhound, codec-d/cool_fox, and others), and on the community
tools used to inspect the package (SixNG/Sollumz, vice-lens, gta6-explorer,
rage-tools-vi).

## License

GPL-3.0-or-later, as inherited from the base and its components. No game
assets, keys or DRM tooling are included; the title remains the property of its
rights holders.
