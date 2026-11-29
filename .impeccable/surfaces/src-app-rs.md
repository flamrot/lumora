---
version: 1
slug: "src-app-rs"
primary_target: "src/app.rs"
related_targets: ["src/ui"]
---

# Lumora app UI (all views)

Scope: the whole main window (Lighting, System, Audio, Overlay, Settings, first-run setup). Mode: Operate.
Audience and job: new PC gamers and enthusiasts open the tray window for seconds between games to set lights, read temps and FPS, and change power, audio and overlay settings.
Constraints: native egui, window about 520 px wide, scrolls vertically; minimal copy; no layout width jumps; one corner treatment for every control state.

## Direction contract

THESIS: Your PC presented like a match broadcast. It refuses the generic dark dashboard of grey cards with a single accent.
OWN-WORLD: Broadcast navy ink #0B0D12, panel #1A1F2B, raised #232A3A, text #E9ECF2, muted #8A93A6; team blue #2F6BFF for selection and live state, amber #FFB020 for "attention" and secondary data. Plates have a cut top-right corner. Lower-third label bars are full tinted strips, never side bars. Barlow Semi Condensed in caps for labels and tabs, Barlow for body, tabular numerals for every number.
STORY: The user sees live FPS and temperatures at once, picks a scene or mode with one click, and leaves.
FIRST VIEWPORT: A scorebug header: the Lumora mark plus three stat plates (FPS, CPU °C, GPU °C, each with a colour cap line). Under it, a tab row: Lighting, System, Audio, Overlay, then Settings on the right. In the body, each section starts with a lower-third label strip (SCENES, EFFECTS, DEVICES); scenes as a 5-wide segmented row, effects as 4 tiles, devices as roster plates with zone chips. Footer: device count, Rescan, Quit.
FORM: Broadcast Desk (esports broadcast graphics), my top-ranked grounded candidate (list position 1), chosen by the user as IMPECCABLE'S PICK over the roll. seed:3d55b815e3f1a468
SIGNATURE: The scorebug is always live in the header (FPS, CPU, GPU) and changes its cap colour to amber or red when hot. Switching views slides the lower-third strips in once (short ease-out); no other motion.
FINISH: unreviewed and undocumented is unfinished; this build ends with the finish review, the verdict, DESIGN.md, and every shipping raster carrying its provenance
