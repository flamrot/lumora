# Lumora · Broadcast Desk

The main window puts FPS and temperatures ahead of navigation. Lighting follows the picked 520 px mock: five scene slots, the In games selector, four effect tiles, a brightness and colour plate, and a device roster. Presets and the live device preview remain available, with the preview below the roster. System, Audio, Overlay, Settings and all three Setup steps share the same visual system.

## Palette and contrast

| Role | Colour |
| --- | --- |
| Canvas and inset | `#0B0D12` |
| Plate | `#1A1F2B` |
| Raised control and section strip | `#232A3A` |
| Primary text | `#E9ECF2` |
| Muted text | `#8A93A6` |
| Live signal and selection rule | `#2F6BFF` |
| Selected segment fill | `#244FC4` |
| Selected tile fill | `#242E47` |
| Selected tile secondary text | `#A8B3C9` |
| Attention and warm | `#FFB020` |
| Error and hot | `#FF7980` |

Muted text on raised surfaces is 4.65:1. Primary text on the mock's selected blue is 5.93:1. Selected tile secondary text is 6.40:1. Saturated blue is used for rules, controls and meter fills. CPU and GPU use blue below 80 °C, amber from 80 °C, and red from 90 °C.

## Typography, geometry and motion

Barlow Regular is the body face. Barlow SemiBold is used for device names. Barlow Semi Condensed Semibold and Bold are used for tabs, labels, section titles and readings. Numeric readouts use equal digit advances or fixed-width fields. The bundled egui fonts remain in the fallback chain.

Plates have an 8 px top-right cut. Section strips tint the full width. Native controls use a 2 px corner radius in every state. Fill establishes elevation. Focus outlines and blue selection rules identify interaction states.

On a view change, section strips travel 18 px horizontally over 150 ms with a cubic ease-out. The scorebug uses the existing 500 ms sampling cadence while the main window is visible. FPS follows the app's existing foreground fullscreen detection and uses an en dash when no reading is available.

## Asset provenance

The Lumora ring uses the existing procedural artwork in `src/icon_art.rs`. The effect and device icons are drawn with the egui painter. The four Barlow fonts and the project's SIL Open Font License are in `assets/fonts/`. The redesign adds no raster assets.
