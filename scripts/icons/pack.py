"""Packs rendered PNGs into hopper.ico (Windows) and hopper.icns (macOS). Needs Pillow."""
from pathlib import Path
from PIL import Image

icon = Path(__file__).resolve().parents[2] / "assets" / "icon"

png = icon / "png"
big = Image.open(png / "hopper-256.png")
big.save(icon / "hopper.ico", sizes=[(s, s) for s in (16, 24, 32, 48, 64, 128, 256)],
         append_images=[Image.open(png / f"hopper-{s}.png") for s in (16, 24, 32, 48, 64, 128)])

mac = icon / "macos"
Image.open(mac / "hopper-1024.png").save(
    icon / "hopper.icns",
    append_images=[Image.open(mac / f"hopper-{s}.png") for s in (16, 32, 64, 128, 256, 512)])

ios = Image.open(icon / "ios" / "hopper-1024.png").convert("RGB")  # App Store icons must be opaque
ios.save(icon / "ios" / "hopper-1024.png")
print("wrote hopper.ico, hopper.icns, ios/hopper-1024.png")
