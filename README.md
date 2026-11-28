# Lumora

One native Rust app for all the PC's RGB lighting on Windows, instead of separate vendor apps.

| Device | Backend | Status |
|---|---|---|
| Logitech G502 HERO | HID++ 2.0, feature 0x8070 | Working |
| MSI MPG X570 Gaming Pro Carbon WiFi (onboard, JRGB1, JRAINBOW1/2) | Mystic Light 185-byte feature report | Working |
| RAM (ENE / Patriot Viper) | SMBus via [PawnIO](https://pawnio.eu/) `SmbusPIIX4` | In progress |
| Volkano Obsidian keyboard (28E9:3214) | Unknown vendor protocol | Parked |

## Build

Needs the MSVC toolchain (pinned in `rust-toolchain.toml`) and Visual Studio Build Tools with the C++ workload.

```powershell
cargo build --release
```

## Command line

`lumora.exe` is a windowed app (it never opens a console), so terminals don't wait for it. For scripts and terminals use `lumora-cli.exe`, which runs it with the same arguments, waits, and returns its exit code.

```
lumora                 open the window
lumora --tray          start hidden in the system tray
lumora --list          list detected devices
lumora --set RRGGBB    set every device to one colour
lumora --msi-dump      print the board's Mystic Light state
lumora --msi-restore   restore the board's original lighting backup
lumora --hid-list [VID]
lumora --hid-probe [VID PID]   read-only HID descriptor probe
lumora --smbus-detect [--aux]  read-only SMBus scan (admin)
lumora --ram-scan              read-only ENE RAM scan (admin)
lumora --sensors [PID]         print sensor readings; FPS for PID (game FPS needs admin)
```

## Third-party

`assets/pawnio/SmbusPIIX4.bin` is from [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules), LGPL-2.1 (see `assets/pawnio/COPYING`).
