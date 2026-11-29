# Product

<!-- impeccable:product-schema 1 -->

## Platform

windows-desktop (native Rust app, eframe/egui; not web, not mobile)

## Users

Two audiences, equally important:
- New PC gamers on their first gaming rig, not technical. They open Lumora before or between games to set their lights, check temperatures and FPS, and switch power or audio settings.
- Enthusiasts who already know OpenRGB, HWiNFO and vendor tools and want one app instead of several.

Simple by default, with the depth one step away for power users.

## Product Purpose

One app that replaces the pile of vendor tools on a gaming PC: RGB lighting across brands (motherboard, mouse, RAM), an in-game performance overlay (FPS, CPU, GPU, RAM), temperatures and fan control, power modes, and per-app audio with a mic mute hotkey. Success: the user stops opening MSI Center, G Hub, Armoury Crate and the Windows settings maze.

## Positioning

Light and fast, with no accounts and no ads: it opens instantly from the tray and works across brands. Safe defaults: fans hand back to the BIOS, there is no DLL injection (anti-cheat safe), and hardware is identified before anything is written to it.

## Operating Context

- Lives in the system tray, starts with Windows (elevated scheduled task). The main window is opened briefly, then closed back to the tray.
- Used next to games: the overlay and the toasts show over windowed and borderless games. Global hotkeys: Ctrl+Shift+F9 (overlay), Ctrl+Shift+F10 (mic).
- The window is narrow, about 520 px wide, and scrolls vertically.

## Capabilities and Constraints

- Views: Lighting (scenes, effects, per-zone colours, devices), System (power modes, CPU/GPU/RAM stats, fans), Audio (speakers, mic, per-app volume and output), Settings (start with Windows, overlay options, RAM kit), and a 3-step first-run setup.
- egui immediate-mode UI: custom painting is possible, the default font is the egui one, and every widget is drawn by the app.
- Supported hardware today: MSI Mystic Light boards, Logitech HID++ mice, Patriot Viper RGB / Viper Steel RAM. More brands later.

## Brand Commitments

- Name: Lumora. Icon: a rainbow ring.
- UI copy is minimal: gamers don't read paragraphs. Short labels, no explanations unless something needs attention.
- No layout width jumps; the same rounded corners on every control state.
- Look: gamer feel like Steam or Discord, bold and a bit edgy, but no neon or RGB overload. (User preference, 2026-11-29.)

## Evidence on Hand

Screenshots of the current UI: `.shots/before/` (lighting, system, audio, settings, setup). Regenerate with `lumora --shots <dir>` (elevated, replaces the running copy).
No testimonials, users or benchmarks exist; don't invent any.

## Product Principles

1. One glance: the state that matters (what's lit, how hot, how fast) shows without reading.
2. Safe by default: never risk hardware; hand control back when unsure.
3. Fast and quiet: opens instantly, stays out of the way during games.
4. Depth on demand: per-zone, per-app and per-fan controls exist but don't crowd the first view.
