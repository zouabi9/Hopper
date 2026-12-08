# Hopper app icon

A monitor with floppy bunny ears on a purple rounded tile.

| File | Use |
| --- | --- |
| `hopper.svg` | Master artwork (1024×1024). Edit this one. |
| `hopper-macos.svg` | macOS variant: tile shrunk to Apple's 824px grid with transparent margin. |
| `hopper-ios.svg` | iOS variant: full-bleed square, the OS applies the rounded mask. |
| `hopper.icns` | macOS app bundle icon (16 to 1024 px). |
| `hopper.ico` | Windows icon (16, 24, 32, 48, 64, 128, 256 px). |
| `png/hopper-<size>.png` | General PNG set (16 to 1024), e.g. for window icons, tray, Linux. |
| `macos/hopper-<size>.png` | PNGs of the macOS variant. |
| `ios/hopper-1024.png` | iOS / App Store icon, opaque, single 1024 size. |

## Regenerating

After editing the SVGs, re-derive everything with:

```sh
node scripts/icons/render.cjs   # needs Playwright + Chromium
python3 scripts/icons/pack.py   # needs Pillow
```

## Using it in Rust

- Window icon (winit / eframe): load `assets/icon/png/hopper-256.png` with `image` and pass the RGBA bytes to `IconData` / `Icon::from_rgba`.
- Windows exe icon: embed `assets/icon/hopper.ico` from `build.rs` with the `winres` (or `embed-resource`) crate.
- macOS bundle: point `cargo-bundle` / `Info.plist` `CFBundleIconFile` at `assets/icon/hopper.icns`.
