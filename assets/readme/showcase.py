"""Compose the README cover from a Cropmark --render-ui preview-beautify PNG."""

import sys
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter

from render import Art, MINT, SCALE


def showcase(preview):
    art = Art(754, dark=True)
    art.icon(62, 84, 76)
    art.text(155, 102, "Cropmark", 39, "#F4FFFD", True)
    art.text(66, 241, "截下画面，", 74, "#F4FFFD", True)
    art.text(66, 343, "标出重点。", 74, MINT, True)
    art.text(70, 486, "离线取字  ·  贴图  ·  长截图  ·  录屏", 26, "#CEF2E8")
    art.text(70, 636, "Windows   /   macOS   /   Linux", 24, "#A8D7CF", True)

    width, height = 980 * SCALE, 629 * SCALE
    origin = (558 * SCALE, 62 * SCALE)
    mask = Image.new("L", (width, height))
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, width, height), 22 * SCALE, fill=255)
    shadow = Image.new("L", art.im.size)
    shadow.paste(mask, (origin[0], origin[1] + 14 * SCALE))
    art.im.paste("#052524", (0, 0, *art.im.size), shadow.filter(ImageFilter.GaussianBlur(24 * SCALE)))
    with Image.open(preview) as image:
        art.im.paste(image.convert("RGB").resize(mask.size, Image.Resampling.LANCZOS), origin, mask)
    art.save("showcase.png")


if __name__ == "__main__":
    showcase(Path(sys.argv[1]))
