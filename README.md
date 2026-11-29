# WinIOS Studio

**Build, sign, deploy, mirror and debug iOS & Flutter apps from Windows 11 — no Mac on your desk.**

WinIOS Studio is an open-source desktop app (Tauri v2) and CLI (`winios`), written in
100% Rust. It drives a macOS build host over SSH: by default a remote Mac (a Mac you
own, or a macOS VM on your own server such as Proxmox), or a headless Docker-OSX VM on
this PC (WSL2/KVM). It also forwards your iPhone over USB into WSL2, signs and installs `.ipa` files, mirrors the
device screen with mouse-to-touch control, and streams live syslog and audio/DSP
telemetry into a studio-style UI.

> **Status:** early development (v0.1). Expect rough edges.

> **⚠ macOS licensing.** Apple's macOS Software License Agreement permits running
> macOS only on Apple-branded hardware. WinIOS Studio does **not** include or
> redistribute macOS or any Apple software; on explicit request it fetches recovery
> images from Apple's own servers. You are responsible for complying with the licenses
> that apply to you. See [Legal](#legal).

---

## Features

| | |
|---|---|
| 🩺 **Zero-config doctor** | `winios doctor` audits VT-x/AMD-V, Hyper-V/WSL2, nested KVM, Docker Desktop, usbipd-win, libimobiledevice and zsign; `winios setup` installs what's missing via `winget` or official open-source release binaries. |
| 🍎 **Headless macOS** | Docker-OSX container lifecycle over WSL2 with live CPU/RAM telemetry and a shared Windows ↔ macOS folder. |
| 🔨 **Remote builds** | `flutter build ipa` and `xcodebuild archive/export` over SSH with structured stage progress, CocoaPods/SPM/pub cache persistence and Flutter hot reload. |
| ✍️ **Code signing** | Local `zsign` re-signing, AltServer/Sideloadly hand-off, or Apple Developer certificate + provisioning profile injection into the build keychain. |
| 🔌 **USB bridge** | Auto-detect, bind and attach iPhones to WSL2 with usbipd-win; device info, `.ipa` install and app lifecycle with libimobiledevice. |
| 📜 **Live syslog** | High-throughput `idevicesyslog` streaming with regex filters, severity highlighting, pause/autoscroll and export. |
| 🎚️ **Audio telemetry** | Extracts `Peak (dB)`, `Noise Floor`, `Threshold`, `TRANSIENT ONSET DETECTED` and counters from logs into a 60 fps waveform with a draggable threshold line. |
| 📱 **Screen mirror** | UxPlay / QuickTime-USB H.264 capture (WDA screenshot fallback) with WebDriverAgent touch, swipe and hardware buttons. |

## Architecture

```mermaid
flowchart LR
    subgraph Windows 11 host
        UI["Tauri v2 UI<br/>(TypeScript + Tailwind)"]
        CLI["winios CLI<br/>(clap)"]
        subgraph Rust workspace
            CORE["winios-core<br/>events · config · CommandRunner"]
            BOOT[bootstrap]
            VM[vm-engine]
            BUILD[build-pipeline]
            SIGN[signer]
            USB[usb-bridge]
            TEL[telemetry]
            MIR[mirror-engine]
            UPD[updater]
        end
        USBIPD[usbipd-win]
        LIBIMD[libimobiledevice]
        ZSIGN[zsign]
    end
    subgraph WSL2 / Docker Desktop
        OSX["Docker-OSX container<br/>macOS + Xcode + Flutter"]
    end
    PHONE[(iPhone)]

    UI <-- "invoke / app-event / Channel" --> CORE
    CLI --> CORE
    CORE --- BOOT & VM & BUILD & SIGN & USB & TEL & MIR & UPD
    UPD -- HTTPS --> GH[(GitHub Releases)]
    VM -- docker CLI --> OSX
    BUILD -- SSH --> OSX
    SIGN -- zsign / SSH keychain --> ZSIGN
    USB --> USBIPD -- USB/IP --> PHONE
    USB --> LIBIMD --> PHONE
    TEL -- idevicesyslog --> PHONE
    MIR -- "WDA HTTP · H.264" --> PHONE
```

### Crate boundaries

```mermaid
graph TD
    core[winios-core]
    bootstrap[winios-bootstrap] --> core
    vm[winios-vm-engine] --> core
    build[winios-build-pipeline] --> core
    signer[winios-signer] --> core
    usb[winios-usb-bridge] --> core
    tel[winios-telemetry] --> core
    mirror[winios-mirror-engine] --> core
    updater[winios-updater] --> core
    cli[winios-cli] --> bootstrap & vm & build & signer & usb & tel & mirror & updater
    tauri[winios-studio / src-tauri] --> bootstrap & vm & build & signer & usb & tel & mirror & updater
```

Library crates never depend on each other: everything they share (events, config,
the process runner) lives in `winios-core`. Every external tool is invoked through the
`CommandRunner` trait, so the whole workspace is tested with a scripted
`MockCommandRunner` — no iPhone, Docker or WSL required.

### Build → deploy pipeline

```mermaid
sequenceDiagram
    participant U as UI / CLI
    participant B as build-pipeline
    participant M as macOS container
    participant S as signer
    participant D as usb-bridge
    participant P as iPhone
    U->>B: build(request)
    B->>M: sync sources (shared folder / ssh)
    B->>M: pub get · pod install (cached)
    B->>M: flutter build ipa / xcodebuild archive+export
    M-->>B: Runner.ipa
    B-->>U: BuildProgress events
    U->>S: sign(ipa)
    S-->>U: signed ipa
    U->>D: attach_iphones() (usbipd bind+attach)
    U->>D: install_ipa(udid, ipa)
    D->>P: ideviceinstaller -i
    D-->>U: DeployProgress events
```

### Event flow

All runtime state is published on a `tokio::broadcast` `EventBus` as typed `AppEvent`s
(`{ "type": "syslog", "payload": { … } }`), forwarded to the webview as the Tauri
`app-event` (batched for high-rate syslog/audio), while video frames use a dedicated
`tauri::ipc::Channel`.

## Requirements

- Windows 11 (or Windows 10 21H2+), x64
- An iPhone + USB cable for deployment, syslog and mirroring
- A macOS build host, one of:
  - **Remote Mac (default):** a Mac with Remote Login, or a macOS VM on your server,
    reachable over SSH (LAN, VPN, port forward, a Cloudflare Tunnel or Nginx Proxy
    Manager). See
    [deploy/README.md](deploy/README.md) for a Proxmox script and a Docker Compose file.
  - **Local VM:** VT-x/AMD-V enabled in firmware, WSL2 with nested virtualization
    (`/dev/kvm`) and Docker Desktop (WSL2 backend), 16 GB RAM (8 GB for the guest) and
    ~150 GB free disk. Choose it in Settings → macOS VM → "macOS runs on".

`winios doctor` tells you exactly what is missing.

## Install

Download the latest **`WinIOS Studio_<version>_x64-setup.exe`** (per-user install, no admin
needed) or the `.msi` from the
[Releases page](https://github.com/zvielkoren/winios-studio/releases). Each release also ships a
standalone `winios-cli-<version>-x86_64-pc-windows-msvc.zip` and a `SHA256SUMS.txt`.

### Updates

The desktop app checks GitHub Releases on startup (at most once per
`updates.checkIntervalHours`, default 24) and shows an **Update** button in the title bar.
*Download & install* fetches the installer, verifies its SHA-256 (from GitHub's asset digest
or `SHA256SUMS.txt` — unverified downloads are refused), starts it and closes the app. You can
skip a version, switch to the pre-release channel or turn checks off in **Settings → Updates**.
From the terminal:

```powershell
winios update                 # check
winios update --install       # download, verify and run the installer
winios update --prerelease --json
```

## Quick start

```powershell
# 1. Build the CLI
cargo install --path crates/cli

# 2. Audit and set up the machine
winios doctor
winios setup            # installs usbipd-win, libimobiledevice, Docker Desktop, … and the macOS VM

# 3. Boot macOS and build your app
winios up
winios build --project C:\src\my_flutter_app --release

# 4. Plug in the iPhone, deploy and watch the logs
winios deploy --release
winios logs --process Runner --filter "Peak|TRANSIENT" --audio
```

### CLI reference

| Command | Description |
|---|---|
| `winios doctor [--json]` | Audit the environment (exit code 1 on failures). |
| `winios setup [--yes] [--skip-vm]` | Install missing dependencies and create the macOS VM. |
| `winios up` / `down` / `status [--watch]` | Start / stop / inspect the Docker-OSX VM. |
| `winios build [--xcode] [--release\|--profile] [--project DIR] [--clean]` | Remote build in macOS. |
| `winios deploy [--ipa PATH] [--udid ID] [--no-build]` | Build → sign → install on the device. |
| `winios hot-reload [--restart]` | Flutter hot reload / restart. |
| `winios devices [--json]` | List USB and iOS devices. |
| `winios logs [--filter RE] [--process NAME] [--level LVL] [--audio]` | Stream device syslog / audio telemetry. |
| `winios mirror [--udid ID]` | Start screen mirroring. |
| `winios update [--prerelease] [--download [--dir DIR]] [--install] [--json]` | Check GitHub Releases for a newer version and optionally install it. |
| `winios config show\|path\|get KEY\|set KEY VALUE\|reset` | Manage `%APPDATA%\WinIOS-Studio\config.toml` (values are validated). |

Global flags: `--config PATH` (or `WINIOS_CONFIG`), `-v/-vv/-vvv`, `--no-color` (or `NO_COLOR`).
`winios logs` defaults to `telemetry.processFilter` (`Runner`); pass `--all-processes` to see everything.

## Desktop app

```powershell
npm --prefix ui install
cargo install tauri-cli --version "^2"
cargo tauri dev          # development
cargo tauri build        # MSI / NSIS installers in target/release/bundle
```

### Releasing

1. Bump `version` in the root `Cargo.toml` (the installers take their version from it).
2. Add a `## [x.y.z]` section to [CHANGELOG.md](CHANGELOG.md); it becomes the release notes.
3. Commit, then tag and push: `git tag v0.2.0 && git push origin v0.2.0`.
4. `.github/workflows/release.yml` tests the workspace, builds the NSIS + MSI installers and the
   CLI zip, writes `SHA256SUMS.txt` and publishes the GitHub Release. Tags containing `-`
   (e.g. `v0.3.0-beta.1`) are published as pre-releases and only offered on the pre-release
   update channel. Editing CHANGELOG.md later on `main` updates the notes of the newest
   release (`release-notes.yml`).

The studio uses a three-column Windows 11 dark layout:

- **Left** — live device mirror with mouse-to-touch and Home / Lock / Vol± / Rotate buttons.
- **Center top** — 60 fps audio telemetry graph with a draggable `Threshold (dB)` line and `▲ CLICK` transient markers.
- **Center bottom** — virtualized `SYS-LOG` terminal with regex search, severity colors, pause/autoscroll and export.
- **Right & status bar** — `Hot Reload`, `Full Rebuild & Deploy`, Docker-OSX CPU/RAM, audio metrics and USB link status.

Running `npm --prefix ui run dev` without Tauri starts the UI in **mock mode** with
synthetic telemetry, handy for UI work.

## Configuration

Settings live in `%APPDATA%\WinIOS-Studio\config.toml`; downloaded tools in
`%LOCALAPPDATA%\WinIOS-Studio\bin`. Secrets are never written to the config — the
`.p12` password is read from the environment variable named by
`signing.certificatePasswordEnv` (default `WINIOS_P12_PASSWORD`).

```toml
[vm]
mode = "remote"                     # or "local" for the Docker-OSX VM on this PC
sshHost = "mac-ssh.example.com"
sshPort = 22
sshUser = "dev"
sshTransport = "cloudflareTunnel"   # HTTPS via cloudflared (Cloudflare Tunnel or NPM), or "direct"
# Local VM only:
containerName = "winios-macos"
image = "sickcodes/docker-osx:latest"
macosVersion = "sonoma"
cpus = 4
ramGb = 8

[build]
projectDir = 'C:\src\my_flutter_app'
exportMethod = "development"

[signing]
mode = "zsign"
certificatePath = 'C:\certs\dev.p12'
provisioningProfile = 'C:\certs\dev.mobileprovision'

[telemetry]
processFilter = "Runner"
defaultThresholdDb = -30.0

[updates]
checkOnStartup = true
checkIntervalHours = 24
channel = "stable"          # or "prerelease"
```

Updates always come from the official `zvielkoren/winios-studio` releases; the source is built
into the app and can't be changed through the config.

## Known limitations & troubleshooting

- **First boot is interactive.** A fresh Docker-OSX VM boots into the macOS installer and has
  no SSH yet, so `winios up` times out until you complete the install. Open a VNC viewer
  (TigerVNC, RealVNC…) at **`localhost:5999`** — published on `127.0.0.1` only, since QEMU's VNC
  has no password — then enable *Remote Login* and install Xcode + Flutter in the guest.
  Containers created before this port existed must be recreated (`docker rm winios-macos`,
  then `winios setup`) to get the console.
- **Shared folder** is mounted with 9p (`mount_9p`) over SSH and needs passwordless `sudo`
  for the guest user; otherwise `vm.sharedHostDir` falls back to `scp`/`tar` sync.
- **Recreated container ⇒ new SSH host key.** Remove the stale entry with
  `ssh-keygen -R "[127.0.0.1]:50922"`.
- **usbipd bind needs admin once.** Run `usbipd bind --busid <id>` from an elevated shell the
  first time; WinIOS Studio never escalates silently.
- **WSL-side libimobiledevice** requires `usbmuxd` running in the distro. With native Win32
  tools, auto-attach to WSL is skipped (attaching would hide the iPhone from Windows).
- **iOS 17+** cannot launch apps through `idevicedebug` (needs the new developer tunnel);
  install works, launch from the home screen.
- **Free Apple IDs** (Sideloadly/AltServer) are limited to 7-day certificates and 3 apps.
- **`flutter run` / hot reload** needs the iPhone visible inside the macOS guest, which
  requires USB passthrough into the VM.
- **QuickTime-USB mirroring** relies on an external `qvh` pipeline that has not been
  validated on every device; override it in code via `MirrorEngine::with_capture_commands`
  or use the UxPlay / WDA-screenshot backends.
- **Recovery images** are verified chunk-by-chunk against Apple's chunklist SHA-256s; the
  chunklist's RSA signature is not verified.

## Development

```powershell
cargo fmt --all -- --check
cargo clippy --workspace --all-targets -- -D warnings
cargo test --workspace
```

See [CONTRIBUTING.md](CONTRIBUTING.md) and [CLAUDE.md](CLAUDE.md) for architecture
rules and coding standards.

## Acknowledgements

WinIOS Studio orchestrates excellent open-source projects:
[Docker-OSX](https://github.com/sickcodes/Docker-OSX),
[usbipd-win](https://github.com/dorssel/usbipd-win),
[libimobiledevice](https://libimobiledevice.org/),
[zsign](https://github.com/zhlynn/zsign),
[UxPlay](https://github.com/FDH2/UxPlay),
[WebDriverAgent](https://github.com/appium/WebDriverAgent) and
[Tauri](https://tauri.app/).

## Legal

WinIOS Studio is original open-source software, written from scratch and published
under the MIT license. It is meant for lawful use: building, signing and testing **your
own** apps on **your own** devices.

- **No Apple software inside.** This repository and its releases contain no macOS, no
  Xcode, no Apple firmware, keys or binaries. macOS recovery images are downloaded only
  from Apple's own servers, only when you ask for it, and checked against Apple's
  chunklist.
- **Running macOS is governed by Apple's license.** Apple's macOS Software License
  Agreement permits running macOS only on Apple-branded hardware. Using a Mac you own,
  or a rented cloud Mac, as the remote Mac is the setup that license allows. The
  Docker-OSX and Proxmox VM options run macOS on non-Apple hardware, which that license
  does not permit. Whether you may use them is your responsibility.
- **Signing and installing apps** use Apple's own mechanisms: your Apple Developer
  certificate and provisioning profile, or a free Apple ID through AltServer or
  Sideloadly, within Apple's limits. WinIOS does not bypass iOS code signing,
  jailbreak devices or install apps you have no right to.
- **Third-party tools** that WinIOS downloads or runs keep their own licenses. These
  include Docker-OSX (GPL-3.0), OpenCore-ISO (MIT), libimobiledevice (LGPL-2.1),
  usbipd-win (GPL-3.0), zsign (MIT), UxPlay (GPL-3.0) and cloudflared (Apache-2.0).
- **Not affiliated with Apple.** WinIOS Studio is not affiliated with, endorsed by or
  sponsored by Apple Inc. Apple, iPhone, iOS, macOS and Xcode are trademarks of Apple
  Inc., used here only to describe compatibility.

This section describes the project; it is not legal advice.

## License

[MIT](LICENSE). Not affiliated with or endorsed by Apple Inc. iPhone, iOS, macOS and
Xcode are trademarks of Apple Inc.
