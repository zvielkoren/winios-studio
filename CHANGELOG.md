# Changelog

All notable changes to WinIOS Studio. The release workflow copies the section for each
version into its GitHub Release notes, so add an entry here before tagging. Start each
version with a short plain paragraph on what the release is about; download links and a
sign-off are added automatically.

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
