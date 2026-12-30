# Changelog

## Unreleased — Local soundboard and compatibility diagnostics
- Optional named Soundboard pad picker and Stop All, with search and fixed typed launch actions.
- Pad labels refresh as names change; labels never become command arguments.
- Recognize older wired Scimitar products and Wireless SE as diagnostic-only; no unsupported control commands are sent.

## Unreleased — Cluster Library
- Prominent cluster chooser to select, rename or add optional clusters, up to 12.
  Only Cluster 1 exists by default; each additional cluster starts with twelve
  blank groups. Existing mappings and colors migrate losslessly to schema 5.
- Triple-tap DPI to cycle existing clusters; with only one cluster, show its
  current group. Single-tap and held DPI side-button selectors continue to work
  within the selected cluster.
- Dedicated typed cluster actions and named target picker in the button editor.
- Legacy layers retained under Advanced; per-cluster active group and selected
  cluster persisted. Existing group colors and Main red accent preserved.

## Unreleased — interface and group selection

- Original Q-Control logo in the native window, refined Ivory Atelier palette,
  more readable mapping tiles and twelve named groups in a compact, numbered
  two-row control surface with distinct UI accents and red reserved for Main.
- Dedicated DPI selector: single tap and side-button selection, held modifier,
  three-second current-group display, and cancellation without mapped input.
- Lossless migration to twelve groups and blank new bindings; preserved group
  colors, profile settings, and existing session-action safety checks.
- KDE on-screen group feedback with desktop notification fallback.

## 0.1.0 — initial source release

- Scimitar Elite Wireless wired/receiver detection, paired-device validation,
  button mapping and two-zone lighting.
- Groups, profiles, layers, macros, advanced lighting feedback, in-app guide,
  three-second safeguards for power/session actions, and tray integration.
- Visible per-button zone preview and a longer restored-on-time feedback interval.
