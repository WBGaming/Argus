<p align="center">
  <img src="assets/argus_eye_hero_animated.svg" width="140" alt="Argus Guiding" />
</p>

<h1 align="center">Argus Guiding</h1>

<p align="center">
  Native Rust multi-star autoguider using per-star 2D seeing models, adaptive PPEC, comet vector tracking, and N.I.N.A. PHD2 TCP protocol support.
</p>

<p align="center">
  <a href="https://argusguiding.com">Website &amp; Documentation</a> &middot;
  <a href="https://github.com/WBGaming/Argus/releases">Releases</a> &middot;
  <a href="https://models.argusguiding.com/manifest.json">Model CDN Manifest</a>
</p>

---

## Overview

Argus is a native desktop autoguider written in Rust (`eframe`/`egui` + ONNX Runtime). It tracks up to 24 guide stars simultaneously, builds a per-star 2D PSF/seeing model, fuses star displacements via shift-invariant attention, and drives your mount through ZWO ASI Native USB, ASCOM Alpaca, ASCOM COM, INDI, or On-Camera ST-4.

### Key Features

- **Per-Star 2D Seeing Map & Constellation Mesh:** Subpixel position and uncertainty estimation across up to 24 stars with automatic rejection of satellite trails, cosmic rays, and localized seeing spikes.
- **Adaptive PPEC & Fast Post-Slew Re-Lock:** Learns both fast pinion and main worm periodic errors live; Gram-Schmidt variable projection recovers worm phase in 14â€“28 s after a slew or meridian flip.
- **Comet & Asteroid Vector Tracking:** Automatically flags objects drifting out of the rigid star mesh, fits their linear velocity vector in 20 s, and guides on the background star mesh plus vector offset.
- **Auto-Exposure & Multi-Exposure Dark Library:** Hysteresis exposure control snapping directly to captured dark tiers, complete with static hot-pixel and blinking RTS-pixel masks.
- **Reliability:** Blind cloud-coasting (PPEC + polar drift), independent camera and mount watchdogs, and a single 16-bit diagnostic FITS dump on true Star-Lost errors.
- **N.I.N.A. Integration:** Built-in PHD2-compatible TCP server on port `4400` and PHD2-format GuideLog export.
- **Multilingual UI:** English (default) and German, switchable live in the header.

---

## AI Models

Trained neural network weights (`Argus V4.2 Pro / Flash / Flash-Lite`, `Argus Hive V2`, `Corrector V2`) are hosted separately and not stored in this repository.

On first launch, click **Cloud -> Download Models** inside Argus to fetch and SHA-256-verify the models from `https://models.argusguiding.com`. After download, Argus runs 100% offline.

---

## Installation

### Windows (x64)
Download `argus-*-windows-x64.zip` from [GitHub Releases](https://github.com/WBGaming/Argus/releases), extract it, and run `argus.exe`.

### Debian / Ubuntu / Raspberry Pi OS (APT â€” `amd64` & `arm64`)
```bash
curl -fsSL https://apt.argusguiding.com/argus.gpg | sudo gpg --dearmor -o /usr/share/keyrings/argus.gpg
echo "deb [signed-by=/usr/share/keyrings/argus.gpg] https://apt.argusguiding.com stable main" | sudo tee /etc/apt/sources.list.d/argus.list
sudo apt update && sudo apt install argus
```

### Arch / Fedora / Other Linux (Portable AppImage)
Download `Argus-*-x86_64.AppImage` from [GitHub Releases](https://github.com/WBGaming/Argus/releases), make it executable (`chmod +x Argus-*.AppImage`), and launch it.

Linux runtime data (`config.toml`, `models/`, `mounts/`, `logs/`) is stored automatically in `~/.local/share/argus/`.

---

## Building from Source (Windows & Linux)

Requirements: [Rust toolchain](https://rustup.rs/). On Linux, install GUI development headers (`libxkbcommon-dev libwayland-dev libx11-dev libgl1-mesa-dev libfontconfig1-dev`).

```bash
cargo test --lib
cargo build --release --bin argus
```

---

## Privacy & Voluntary Training Data

Argus does not phone home in the background. Voluntary training telemetry (`Cloud -> Community Training Data`) is **disabled by default**. Only when explicitly enabled and manually submitted does Argus upload anonymized `32x32` star crops plus FWHM/SNR/seeing metrics to `https://upload.argusguiding.com/submit` (no sky coordinates, no file paths, no hardware serial numbers).