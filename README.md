# Arctory-Xe

> **Project Status: Active Development**
>
> Arctory-Xe is still actively under development. The project has not been abandoned.
>
> Contributions, technical discussions, testing, and collaboration are welcome. If you're interested in helping improve Xbox-to-PC compatibility, feel free to open an issue or start a discussion.

A Windows host for the Xbox Series build of the game: the title's D3D12 work is
translated and run on a PC GPU. Derived from [VIctory](https://github.com/Marvisak/VIctory)
by Marvisak; the AMD-side fixes this tree carries came through
[Belobug/VIctory-Belobug-AMD](https://github.com/Belobug/VIctory-Belobug-AMD).

**This repository contains no game files, code or assets.** You need your own
copy of the game. It is not affiliated with or endorsed by the game's developer
or publisher.

## State (2026-11-27)

Measured on one machine only: Windows 11, Intel Arc A770 16 GB, i5-11600KF,
Series X profile. Nothing here has been run on an NVIDIA card.

| What | State |
|------|-------|
| Boot, menus, saves | load and run |
| Loading art | draws |
| The 3D world | **not yet**: its mesh/PS pairs are still rejected on Arc, so no geometry reaches the screen |
| Host pipeline library | loads and reuses (19.1 MB, no rejected entries) |
| A frame at the top of the heap ramp | 1,227 draws, 6,174.6 ms/frame, of which 3,891.0 ms is the bindless plan and 97.9% of that is making heap slots |

Long sessions end in `0x887A0005` (device removed) on this card; expect the
display driver to reset.

## Build

```
cargo build --locked --profile diag -p victory --features diagnostics
```

The binary lands in `target/diag/victory.exe`.

## Run

Set the four directories, then start the title with the Series X profile:

```
set VICTORY_GAME_DIR=<your copy of the game>
set VICTORY_CACHE_DIR=<where translated pipelines are kept>
set VICTORY_DATA_DIR=<where the title's saves and settings go>
set VICTORY_CAPTURE=<where frames are dumped, optional>
set VICTORY_LOG=victory_gpu=info,victory_shader=info

target\diag\victory.exe run <title>.exe --execute --console series-x
```

## History

This repository is a single import commit. The development history — including
every change this tree inherits — lives in the upstream repositories linked
above; this tree starts clean so that it can grow on its own.

## Thanks

Built on the work of Marvisak (VIctory) and the people whose commits this tree
carries: beloooo, mich0206, Duff, Manuel Pérez, r4., TG0000, tedin7, wrothgaril,
Maraco91, and the rest of the upstream history.

## License

GPL-3.0, as the upstream it derives from. See [LICENSE](LICENSE).
