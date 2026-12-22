Rusted Spike
Path of Building Rust runtime with executables for Windows and Linux.

Run rusted-spike (Linux) or rusted-spike.exe (Windows) from this folder.

Your builds and settings are kept where Path of Building keeps them:
  Windows: Documents\Path of Building
  Linux:   ~/.local/share/Path of Building
(Path of Building (PoE2) uses "Path of Building (PoE2)" in the same places.)

Extras over the original runtime:
  - Node power (tree heatmap, power report) calculated in parallel.
  - Sharp text and correct sizing on high-DPI displays.
  - Live UI zoom: Ctrl+Shift+= / Ctrl+Shift+- (or Ctrl+Shift+mouse wheel),
    Ctrl+Shift+0 resets.

"Check for Update" looks for new Rusted Spike releases for the same game
(rusted-spike.json says which); they follow Path of Building's releases.

This folder contains Path of Building (src/, runtime/), unchanged, under its
MIT license (PathOfBuilding-LICENSE.md). Rusted Spike is MIT licensed too
(LICENSE.md). The open-source libraries built into rusted-spike, LuaJIT among
them, are listed with their licenses in THIRD-PARTY-LICENSES.html. Neither is affiliated with or endorsed by Grinding Gear Games.
