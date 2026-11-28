# LightSync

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

```
lightsync                 open the window
lightsync --tray          start hidden in the system tray
lightsync --list          list detected devices
lightsync --set RRGGBB    set every device to one colour
lightsync --msi-dump      print the board's Mystic Light state
lightsync --msi-restore   restore the board's original lighting backup
lightsync --hid-list [VID]
lightsync --hid-probe [VID PID]   read-only HID descriptor probe
lightsync --smbus-detect [--aux]  read-only SMBus scan (admin)
lightsync --ram-scan              read-only ENE RAM scan (admin)
```

## Third-party

`assets/pawnio/SmbusPIIX4.bin` is from [PawnIO.Modules](https://github.com/namazso/PawnIO.Modules), LGPL-2.1 (see `assets/pawnio/COPYING`).
