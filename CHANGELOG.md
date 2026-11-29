# Changelog

All notable changes to WinIOS Studio. The release workflow copies the section for each
version into its GitHub Release notes, so add an entry here before tagging. Start each
version with a short plain paragraph on what the release is about; download links and a
sign-off are added automatically.

## [1.0.6] - 2026-11-30

New setups connect to a remote Mac by default, such as a macOS VM on your own Proxmox
server, so the build host no longer uses this PC's CPU and memory. Your installed macOS
now survives recreating the VM, and setting one up no longer downloads the recovery image
twice. This release also fixes problems found while installing Sonoma end to end.

### Added
- **Remote Mac mode (new default).** Settings → macOS VM → “macOS runs on” chooses a
  remote Mac reached over SSH or the Docker-OSX VM on this PC. Existing installs keep the
  local VM until you switch. In remote mode WinIOS never starts Docker or WSL. Doctor skips
  the Docker and KVM checks, and builds copy the project over SSH.
- **Cloudflare Tunnel.** A remote Mac can be reached through a Cloudflare Tunnel
  hostname instead of an open port (Settings → macOS VM → “Connect via”). WinIOS runs
  `ssh` and `scp` through `cloudflared access ssh`, and Doctor checks for `cloudflared`
  and installs it with winget.
- **Nginx Proxy Manager.** The same setting works through NPM or another HTTPS reverse
  proxy. `deploy/ssh-bridge/compose.yaml` runs a small SSH-over-WebSocket bridge next to
  NPM, which forwards to it as a proxy host with Websockets Support.
- `deploy/proxmox/create-macos-vm.sh` creates a macOS VM on a Proxmox host, Intel or
  AMD. It installs macOS 26 Tahoe by default; Tahoe is the last release for Intel, so the
  newest a PC server can run. It uses the OpenCore-ISO boot image and downloads the
  recovery image from Apple and verifies it.
- `deploy/docker-osx/compose.yaml` runs the macOS VM on any Linux server with KVM.
  `deploy/README.md` covers all three setups (a Mac, Proxmox, Linux) and how to reach
  each.
- Guided setup asks which kind of machine runs macOS and shows the matching steps.
- For a remote Mac, Guided setup turns off SSH password login once the WinIOS key works.
  A changed host key is reported and never trusted automatically; signing over SSH
  checks it too.
- README: a Legal section on what WinIOS contains, what Apple's license allows, and the
  licenses of the tools it uses.

### Fixed
- New local Sonoma, Sequoia and Tahoe VMs get the vmxnet3 network card. With
  Docker-OSX's default e1000 they had no network, so “Reinstall macOS” failed.

### Changed
- The macOS disk is kept in its own Docker volume (`winios-macos-disk`) instead of inside
  the container, so recreating the VM keeps macOS. VMs created by earlier versions still
  keep their disk inside the container.
- The disk is created at the size set in Settings (default 128 GB). Before, Docker-OSX
  ignored that setting and always made a 256 GB disk.
- The recovery image WinIOS downloads from Apple is used directly. Before, Docker-OSX
  downloaded it a second time when the VM first started.
- TigerVNC opens the console in shared mode, so it no longer disconnects other viewers.
- Guided setup says which boot menu entries to pick. “EFI” stays on a black screen;
  choose “macOS Base System”, then “macOS Installer” after each restart.

## [1.0.5] - 2026-11-29

Installing macOS Sonoma in the VM now works. VMs were created without the CPU and
OpenCore settings Sonoma needs, so the installer stopped responding partway through.

### Fixed
- macOS Sonoma (and Sequoia / Tahoe) VMs no longer hang during install. The VM is now
  created with the CPU model and OpenCore config that Docker-OSX requires for these
  releases. VMs created by earlier versions need to be recreated (Guided setup → macOS VM).

## [1.0.4] - 2026-11-29

Mirroring now works out of the box. UxPlay was the default, but it has no Windows installer,
so for most people "Start mirror" just failed. This release adds USB mirroring, which needs
nothing extra, and makes it the default.

### Added
- **USB mirroring** (new default mirror backend): shows the iPhone screen over USB with
  `idevicescreenshot`, at about 5 frames per second, with nothing extra to install. If the
  iPhone needs its developer disk image, WinIOS mounts it from
  `%LOCALAPPDATA%\WinIOS-Studio\cache\ddi\<iOS version>`.

### Changed
- "UxPlay is not installed" now has a **Use USB mirroring** button that switches the
  backend and starts mirroring.

## [1.0.3] - 2026-11-29

This release is about getting started. Until now, setting up the macOS VM meant hunting for
VNC ports, SSH keys and Homebrew commands on your own. The new guided setup walks you through
every step, and does most of them for you.

### Added
- **Guided setup** (Actions → Guided setup). Takes you from no VM to building on your iPhone:
  - **macOS VM:** creates it, or recreates a VM made before the VNC console existed.
  - **Install macOS:** opens the console in a VNC viewer (installs TigerVNC if needed),
    shows a short checklist and detects when macOS is ready.
  - **Connect:** your macOS password is used once to install a WinIOS SSH key; it is never
    saved. Optionally lets WinIOS run admin commands in the VM without asking.
  - **Developer tools:** installs Command Line Tools, Homebrew, CocoaPods and Flutter, and
    sets up Xcode after you install it from the App Store.
  - **iPhone:** shares it with WSL through a single Windows admin prompt.
- The app suggests guided setup at startup until macOS is ready, and when a build fails
  because macOS can't be reached.

### Changed
- Updates always come from the official `zvielkoren/winios-studio` releases. The
  repository setting was removed so a config edit can't redirect the updater.
- A recreated VM's old SSH host key is removed automatically.

### Fixed
- Builds that can't reach macOS now explain why, instead of failing with
  "`scp` exited with code Some(255)".
- Release checksums list the same file names GitHub shows.

## [1.0.2] - 2026-11-29

The first release with proper Windows installers and in-app updates, so this should be the
last version you download by hand. It also replaces several raw error messages with ones
that tell you what to do next.

### Added
- **In-app updates:** the title bar shows when a new version is out. *Download & install*
  checks the installer's SHA-256 before running it. `winios update` does the same from
  the terminal.
- Windows installers (`.exe` and `.msi`) and a CLI zip on every GitHub Release.
- Settings → Updates: check on startup, check interval, stable or pre-release channel.
- The macOS VM exposes its console over VNC at `localhost:5999` (this PC only) so macOS
  can be installed.

### Changed
- Common errors now say what to do, with a button. Examples: UxPlay not installed,
  WebDriverAgent not running.
- Repeated identical notifications stack into one with a ×N count.
- The project directory can point at `Runner.xcodeproj` or the `ios` folder. WinIOS finds
  the Flutter project root itself.

### Fixed
- Restored missing signer test fixtures so CI and release builds pass.

## [0.1.0] - 2026-11-28

- First release: build, sign, deploy, mirror and debug iOS / Flutter apps from Windows 11.
