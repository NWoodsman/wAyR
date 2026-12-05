# Credits

## Scenes

wAyR's code is licensed under the [Apache License 2.0](LICENSE). The Gaussian-splat
scenes below are **not** part of wAyR: they are separate works, kept out of the
repository and the packages, and downloaded on request by `wayr-fetch-scenes`
(`scripts/fetch-scenes.sh`) from the GitHub release
[`scenes-v1`](https://github.com/NWoodsman/wAyR/releases/tag/scenes-v1). Each keeps
its own license, and a copy of it (`license.txt`) is installed next to the scene.

### haussmann (default)

| | |
|---|---|
| Title | SA3D – Dataset – Haussmann |
| Author | Stéphane Agullo (https://superspl.at/user/sa3d) |
| Source | https://superspl.at/scene/d5cac1c1 |
| License | [CC BY-NC 4.0](https://creativecommons.org/licenses/by-nc/4.0/): attribution, **non-commercial use only** |
| Changes | Converted from the original PLY to the `.splat` format with `examples/ply2splat.rs`: spherical-harmonic bands above degree 0 dropped, colors, opacity and rotations quantized to 8 bits. Placement (`scene.toml`) added. No splats were removed or edited. |

Because of the NC term, the scene may not be used commercially, and it can't be
redistributed under wAyR's license. If you redistribute wAyR commercially, leave the
scene out (wAyR works without it) or choose a scene with a license that fits.
