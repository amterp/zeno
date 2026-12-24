# Zeno brand assets

| Asset | Use |
| --- | --- |
| `zeno-icon.svg`, `zeno-icon-1024.png`, `zeno-icon-2048.png` | Full macOS icon with an edge-to-edge dark background |
| `zeno-mark.svg`, `zeno-mark-1024.png` | Full-color Fold ribbon on transparency |
| `zeno-mark-mono-dark.svg` | Dark Fold mark for light backgrounds |
| `zeno-mark-mono-light.svg` | Light Fold mark for dark backgrounds |
| `zeno-wordmark-dark.svg`, `zeno-wordmark-dark-2048.png` | Fold mark and Zeno lettering for light backgrounds |
| `zeno-wordmark-light.svg`, `zeno-wordmark-light-2048.png` | Fold mark and Zeno lettering for dark backgrounds |

Edit [`../icon.svg`](../icon.svg) for the macOS icon and [`../icon-16.svg`](../icon-16.svg) for its
16 px drawing. [`../readme-icon.svg`](../readme-icon.svg) puts the icon in its Dock shape for the README.
Edit the mark and wordmark SVGs in this directory. The wordmarks use outlined
lettering and render without an installed font.

Run `./tools/make-icns.sh` from the repo root on macOS with `iconutil` and `rsvg-convert` installed
(`brew install librsvg`). The script copies the macOS icon SVG here and regenerates every PNG
along with [`Zeno.icns`](../Zeno.icns) and [`readme-icon.png`](../readme-icon.png).
