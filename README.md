# Lumora

One light, native Rust app for a gaming PC instead of a pile of vendor apps: RGB lighting, a performance overlay, instant replay clips, fans, per-app audio, power modes and per-game profiles. In the tray it uses about 15–20 MB of RAM and next to no CPU.

<p>
  <img src="docs/screenshots/system.png" width="32%" alt="System: power modes, CPU and GPU readings, fans">
  <img src="docs/screenshots/games.png" width="32%" alt="Games: per-game lighting, power and overlay">
  <img src="docs/screenshots/overlay.png" width="32%" alt="Overlay settings">
</p>

## Install

### Linux (Bazzite, SteamOS, Fedora, Ubuntu, Arch, ...)

Open a terminal, paste this line and press Enter:

```bash
mkdir -p ~/.local/share && curl -fsSL https://github.com/flamrot/lumora/releases/latest/download/lumora-linux-x86_64.tar.gz | tar -xz -C ~/.local/share && setsid -f ~/.local/share/lumora/lumora --takeover
```

That's it: Lumora opens, and from then on it's in your app menu like any other app. It lives in `~/.local/share/lumora` and updates itself (**Settings → Updates**). Running the same line again reinstalls it, replacing a copy that's running. Any x86-64 distro with glibc 2.31 or newer works.

To remove it later:

```bash
rm -rf ~/.local/share/lumora ~/.local/share/applications/lumora.desktop
```

### Windows 10/11

Open PowerShell, paste this line and press Enter:

```powershell
irm https://github.com/flamrot/lumora/releases/latest/download/lumora-windows-x86_64.zip -OutFile "$env:TEMP\lumora.zip"; Expand-Archive "$env:TEMP\lumora.zip" "$env:LOCALAPPDATA\Lumora" -Force; & "$env:LOCALAPPDATA\Lumora\lumora.exe"
```

Or download `lumora-windows-x86_64.zip` from [Releases](https://github.com/flamrot/lumora/releases/latest), right-click it, choose **Extract All**, and run `lumora.exe`. Turn on **Start with Windows** in Settings to install it properly (see [Running](#running)).

### macOS

Download `Lumora-macos.zip` from [Releases](https://github.com/flamrot/lumora/releases/latest), open it, and drag **Lumora** into Applications. When a new version is out, **Settings → Updates** opens its download page.

## Features

- **Lighting**: one scene across every device (static, breathing, colour cycle, rainbow wave), per-zone colours, per-key painting on keyboards and mice, and Windows Dynamic Lighting devices. Optionally lights off, or a chosen scene, while a game runs.
- **Clips**: instant replay (Ctrl+Shift+F8 saves the last 15 s to 2 min) and manual recording (Ctrl+Shift+F7). Encoded on the graphics card (AMD AMF, NVIDIA NVENC, Intel Quick Sync) through Media Foundation into H.264 or HEVC MP4s, with no FFmpeg. Sound from the whole PC, only the game, or one app, plus a chosen microphone. The replay buffer lives on disk, not in memory.
- **Overlay**: FPS with lows and highs, CPU and GPU usage, temperatures and memory, in games or always; horizontal or vertical, three sizes. Ctrl+Shift+F9 toggles it.
- **Games**: per-game profiles that switch the lighting scene, power mode and overlay while that game is in front.
- **System**: CPU, GPU and RAM readings, motherboard fan curves (handed back to the BIOS on exit), and Saver / Balanced / Performance power modes, optionally Performance while gaming.
- **Audio**: per-app volume and mute, and per-app output or microphone.

## Hardware

| Device | Backend | Status |
|---|---|---|
| Logitech G502 HERO: lighting, and DPI stages, buttons and polling rate in the mouse's memory | HID++ 2.0, features 0x8070 and 0x8100 | Working |
| Logitech wireless mice (Lightspeed/Unifying receiver): DPI stages, buttons and polling rate in the mouse's memory | HID++ 2.0, feature 0x8100 | Experimental |
| MSI MPG X570 Gaming Pro Carbon WiFi (onboard, JRGB1, JRAINBOW1/2) | Mystic Light 185-byte feature report | Working |
| RAM: Patriot Viper RGB (detected automatically) | SMBus via [PawnIO](https://pawnio.eu/) `SmbusPIIX4` | Working |
| RAM and ASUS board lighting on Intel chipsets | SMBus via PawnIO `SmbusI801` (Linux: `i2c-i801`) | Experimental |
| Other Logitech HID++ devices, incl. Lightspeed receivers and per-key keyboards | HID++ 0x8070 / 0x8071 / 0x8081 | Experimental |
| Other MSI boards with the 185-byte report | Mystic Light | Experimental |
| ASUS Aura (USB); ASUS boards and RAM over SMBus | Aura USB HID / ENE SMBus | Experimental |
| Gigabyte RGB Fusion 2 (USB) | Fusion 2 HID | Experimental |
| Gigabyte RGB Fusion 2 over SMBus (2018-era AORUS boards on OpenRGB's list) | Fusion 2 SMBus (IT8295) | Experimental |
| ASRock Polychrome (USB) | Polychrome HID | Experimental |
| Razer, Corsair, SteelSeries and HyperX mice and keyboards | Each vendor's HID protocol | Experimental |
| MSI Vigor GK30 keyboard, MSI Clutch GM11 mouse (lighting) | MSI HID feature reports | Experimental |
| Windows Dynamic Lighting devices | HID LampArray | Experimental |
| Sensors on Windows: AMD Ryzen CPU temperature and clocks, Radeon GPU | PawnIO `AMDFamily17`, AMD ADLX | Working |
| Sensors on Windows: Intel CPU temperature and clocks, NVIDIA GPU | PawnIO `IntelMSR`, NVIDIA NVML | Experimental |

Experimental backends follow the published protocols but haven't been confirmed on real hardware yet; the app marks them as such.

## Platforms

Windows 10/11 is the main target. Lumora also builds for Linux (including SteamOS) and macOS.

Linux: lighting, sensors, per-app audio, game profiles, the Deck and start at login work out of the box. A few features use what the system has:
- **Overlay**: [MangoHud](https://github.com/flightlessmango/MangoHud) (built into Bazzite and SteamOS). It shows in games started after you log out and back in; OpenGL games also need `mangohud %command%` in their Steam launch options.
- **Power modes**: power-profiles-daemon, or tuned-ppd on Fedora and Bazzite.
- **Fans**: the motherboard's sensor driver (often `nct6775` or `it87`) and write access to `/sys/class/hwmon/*/pwm*` (root or a udev rule).
- **RAM lighting**: the `i2c-dev` module and access to `/dev/i2c-*`.
- **Device access**: lighting devices and the RAM's SMBus need a udev rule before a normal user can open them. When one can't be opened, Lighting shows **Set up device access**, which installs Lumora's rules ([`assets/linux/60-lumora.rules`](assets/linux/60-lumora.rules)) after one password prompt. By hand: `sudo cp 60-lumora.rules /etc/udev/rules.d/ && sudo udevadm control --reload && sudo udevadm trigger`.
- **Clips**: gpu-screen-recorder on Wayland.
- **Deck hotkeys and typing**: xdotool on X11; ydotool on Wayland (built into Bazzite). Lumora starts its own `ydotoold` when yours isn't running, which needs your user to be able to open `/dev/uinput`.

macOS (13 or later; per-app audio needs 14.2): a menu bar app with USB lighting, CPU/GPU/RAM sensors and temperatures, the overlay and notices, clips through ScreenCaptureKit and VideoToolbox, per-app volume, mute and output through Core Audio process taps, game profiles, Low Power / High Power Mode, the Deck, and start at login. Not on a Mac: game FPS, per-app microphones, fan control and RAM lighting. Changing the power mode asks for an administrator password, so it never switches by itself while gaming. macOS asks once each for Screen Recording (clips), System Audio Recording (per-app audio), Microphone (mic in clips) and Accessibility (Deck hotkeys).

## Build

Windows needs the MSVC toolchain (pinned in `rust-toolchain.toml`) and Visual Studio Build Tools with the C++ workload.

```powershell
cargo build --release
```

macOS: `scripts/macos-app.sh` builds `target/release/Lumora.app` (Rust from rustup or Homebrew; no Xcode project needed).

Linux: `scripts/linux-portable.sh` builds `target/linux-portable/lumora-linux-x86_64.tar.gz` inside Debian 11 (needs Docker). That binary runs on any distro with glibc 2.31 or newer, Bazzite and SteamOS included. A plain `cargo build` on a new distro gives a binary that only runs on distros at least as new.

GitHub Actions builds Windows, Linux and macOS on every push (`.github/workflows/build.yml`). Pushing a version tag that matches `Cargo.toml` (e.g. `v0.3.0`) also publishes a release with those builds and a `SHA256SUMS` file, which the in-app updater checks downloads against.

## Running

Turn on **Start with Windows** in Settings: Lumora installs itself to `C:\Program Files\Lumora` and starts at sign-in through an elevated scheduled task. Administrator rights are needed for RAM lighting (SMBus), fan control and accurate game FPS; everything else works without them. Closing the window hides Lumora to the tray.

## Command line

`lumora.exe` is a windowed app (it never opens a console), so terminals don't wait for it. For scripts and terminals use `lumora-cli.exe`, which runs it with the same arguments, waits, and returns its exit code.

```
lumora                        open the window
lumora --tray                 start hidden in the system tray
lumora --list                 list detected devices
lumora --set RRGGBB           set every device to one colour
lumora --power [saver|balanced|performance]   show or set the power mode
lumora --audio                list audio devices and apps with sound
lumora --sensors [PID]        print sensor readings; FPS for PID (game FPS needs admin)
lumora --clip-test [SECS] [hevc] [app:EXE]    record and save a test clip

Diagnostics (read-only unless noted):
lumora --hid-list [VID]
lumora --hid-reports VID PID  reports a device declares
lumora --lamparray [RRGGBB]   list Dynamic Lighting devices; with a colour, light them for 5 s
lumora --msi-dump             print the board's Mystic Light state
lumora --msi-restore          restore the board's original lighting backup (writes)
lumora --smbus-detect [--aux] SMBus scan (admin)
lumora --smbus-map            map both chipset SMBus ports (admin)
lumora --ram-id               identify the RAM's RGB kit from its SPD (admin)
lumora --ram-kit auto|viper-steel|none   choose the RAM lighting controller
lumora --update                          install this build over the Start-with-Windows copy and restart it
lumora --ram-scan             ENE RAM scan (admin)
lumora --fan-test FAN DUTY    hold one fan at a duty for 10 s, then hand it back (admin, writes)
lumora --shots DIR            save a screenshot of every tab
```

## Third-party

- `assets/pawnio/SmbusPIIX4.bin`, `SmbusI801.bin`, `AMDFamily17.bin`, `IntelMSR.bin` and `LpcIO.bin` are from [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules), LGPL-2.1 (see `assets/pawnio/COPYING`).
- `assets/fonts/` holds the Barlow fonts, SIL Open Font License 1.1 (see `assets/fonts/OFL.txt`).

## License

Lumora is MIT licensed (see `LICENSE`). Bundled third-party files keep their own licenses, listed above.
