<p align="center">
  <img src="assets/argus_eye_hero_animated.svg" width="140" alt="Argus Guiding" />
</p>

<h1 align="center">Argus Guiding</h1>

<p align="center">
  Native multi-star autoguider written in Rust. Small neural networks measure every guide star, a trained swarm fusion combines them, and predictive control corrects your mount. Runs locally on the CPU, PHD2-compatible for N.I.N.A.
</p>

<p align="center">
  <a href="https://argusguiding.com">Website</a> &middot;
  <a href="https://argusguiding.com/docs.html">Documentation</a> &middot;
  <a href="https://github.com/WBGaming/Argus/releases">Releases</a> &middot;
  <a href="https://models.argusguiding.com/manifest.json">Model CDN Manifest</a>
</p>

<p align="center">
  <img src="assets/screenshots/guiding.png" width="900" alt="Argus guiding view: star field, error graph and target plot" />
</p>

---

## Overview

Argus is a desktop autoguider written in Rust (`eframe`/`egui` + ONNX Runtime). It measures up to 20 or more guide stars in every frame, keeps a 2D star shape and seeing model per star, fuses the star displacements into one robust position, and drives your mount through ASCOM, ASCOM Alpaca, INDI or the ST-4 port of the guide camera. Cameras connect through the native ZWO, QHY, Player One, ToupTek and SVBONY SDKs, or through ASCOM, Alpaca and INDI.

### Key Features

- **Three-stage AI pipeline:** per-star sub-pixel measurement with calibrated uncertainty (Stage 1), trained swarm fusion that ignores hot pixels, satellites and moving objects (Stage 2), and temporal control with Kalman filter or AI Corrector (Stage 3).
- **Calibration wizard:** hot pixels, seeing, 2D camera matrix with pier side and DEC backlash, periodic error and polar alignment drift in one run. It also checks the entered guide focal length against the measured star motion.
- **Predictive periodic error correction (PPEC):** learns the fast pinion and the slow worm period while guiding and finds the worm phase again within about 15 to 30 s after a slew or meridian flip.
- **Comet and asteroid tracking:** measures the object's motion against the star field and moves the lock position at that rate.
- **Dark library and auto-exposure:** multi-exposure master darks, hot pixel and blinking (RTS) pixel maps; auto-exposure snaps to exposures with a matching dark.
- **Reliability:** cloud coasting, camera and mount watchdogs, automatic calibration flip after a meridian flip, one diagnostic FITS on a real star-lost event.
- **N.I.N.A. integration:** PHD2-compatible server on port `4400` and PHD2-format guide logs.
- **English and German UI**, switchable live.

---

## Screenshots

The screenshots were taken with Argus connected to the Argus sky simulator over ASCOM Alpaca. The simulator renders stars with the measured star profile of a real night; values shown are simulator results.

| Calibration wizard | Hardware |
| --- | --- |
| <img src="assets/screenshots/wizard.png" width="440" alt="Calibration wizard" /> | <img src="assets/screenshots/hardware.png" width="440" alt="Hardware tab" /> |
| **Live view** | **AI and Engine** |
| <img src="assets/screenshots/live.png" width="440" alt="Live view" /> | <img src="assets/screenshots/ai_engine.png" width="440" alt="AI and Engine tab" /> |

The full walkthrough is in the [documentation](https://argusguiding.com/docs.html).

---

## AI Models

The trained model weights (`Argus V4.6 Pro / Flash / Flash Lite / Ultra`, `Argus Hive V3`, `Corrector V3`) are hosted separately and are not stored in this repository.

On first launch, click **Cloud** in the top bar and download the models. Argus verifies every file with SHA-256 before it uses it. After that, Argus runs fully offline.

**Status:** Argus is a beta and not yet trained on real sky data. The current models learned from a physical sky simulation. The first real recordings from users are now coming in and help us check and improve the simulation. Early results look promising, but real-sky guiding still needs more testing on different mounts, optics and nights before we make performance claims.

---

## Installation

### Windows (x64)
Download `argus-*-windows-x64.zip` from [GitHub Releases](https://github.com/WBGaming/Argus/releases), extract it and run `argus.exe`. Later versions can be installed from inside Argus (Cloud window, signed updates).

### Debian / Ubuntu / Raspberry Pi OS (APT, `amd64` and `arm64`)
```bash
curl -fsSL https://apt.argusguiding.com/argus.gpg | sudo gpg --dearmor -o /usr/share/keyrings/argus.gpg
echo "deb [signed-by=/usr/share/keyrings/argus.gpg] https://apt.argusguiding.com stable main" | sudo tee /etc/apt/sources.list.d/argus.list
sudo apt update && sudo apt install argus
```

### Other Linux (AppImage)
Download `Argus-*-x86_64.AppImage` from [GitHub Releases](https://github.com/WBGaming/Argus/releases), make it executable (`chmod +x Argus-*.AppImage`) and start it.

### macOS (Apple Silicon)
Download the `.dmg` from [GitHub Releases](https://github.com/WBGaming/Argus/releases) and drag Argus into Applications.

Runtime data (`config.toml`, `models/`, `mounts/`, `logs/`) is stored next to `argus.exe` on Windows (or in `%LOCALAPPDATA%\Argus` if that folder is not writable), in `~/.local/share/argus/` on Linux and in `~/Library/Application Support/Argus` on macOS.

---

## Building from Source

Requirements: [Rust toolchain](https://rustup.rs/). On Linux, install the GUI development headers (`libxkbcommon-dev libwayland-dev libx11-dev libgl1-mesa-dev libfontconfig1-dev`).

```bash
cargo test --lib
cargo build --release --bin argus
```

---

## Privacy and Voluntary Training Data

Argus does not contact any server in the background. It only goes online when you click something in the Cloud window (model download, update check, upload). An automatic check at startup can be enabled there and is off by default.

Sharing data is voluntary and off by default, and nothing is sent until you click upload:

- **Anonymous samples:** small `32x32` pixel crops around guide stars plus seeing and signal values, without sky coordinates.
- **Training data mode (for clear nights):** every star crop with full annotation, including the sky position of the mount (RA/Dec, hour angle, pier side), exposure, optics and sensor values. The complete list is shown in the app before you start.

Never included: your location, serial numbers, user or computer names, file paths. Uploads go to `https://upload.argusguiding.com`.