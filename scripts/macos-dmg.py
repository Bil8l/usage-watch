"""Finder layout for dmgbuild. Render the background separately for local review."""
from pathlib import Path
import sys


def render(path, scale):
    from PIL import Image, ImageDraw, ImageFont
    import math

    width, height = 560, 302
    image = Image.new("RGB", (width * scale, height * scale), "#12171c")
    draw = ImageDraw.Draw(image)
    font = ("C:/Windows/Fonts/segoeui.ttf" if sys.platform == "win32"
            else "/System/Library/Fonts/Supplemental/Arial.ttf")

    def points(coords):
        return [(round(x * scale), round(y * scale)) for x, y in coords]

    for i in range(18):
        wave = [(x, 274 + i * 3 + 18 * math.sin(x / 84 + i * .055))
                for x in range(width)]
        draw.line(points(wave), fill=(25, 48 - i, 51 - i), width=scale)
    for x, y, color in [(24, 30, "#6daaff"), (31, 24, "#ffb65a"), (38, 27, "#67e7be")]:
        draw.line(points([(x, 39), (x + (39-y)*.22, y)]), color, 4*scale)
    draw.text((50*scale, 31*scale), "Usage Watch", fill="#b7c5cf", anchor="lm",
              font=ImageFont.truetype(font, 13*scale))
    draw.text((280*scale, 84*scale), "Drag Usage Watch into Applications",
              fill="#f4f8fa", anchor="mm", font=ImageFont.truetype(font, 21*scale))
    draw.line(points([(243, 173), (315, 173)]), "#70ebc0", 3*scale)
    draw.line(points([(303, 161), (315, 173), (303, 185)]), "#70ebc0", 3*scale)
    image.save(path)


if __name__ == "__main__" and "defines" not in globals():
    render(sys.argv[1], int(sys.argv[2]))
else:
    format = "UDZO"
    files = ["dist/UsageWatch.app"]
    symlinks = {"Applications": "/Applications"}
    background = defines["art"]
    window_rect = ((160, 160), (560, 302))
    icon_locations = {"UsageWatch.app": (140, 173), "Applications": (420, 173)}
    icon_size = 88
    text_size = 13
    show_toolbar = show_status_bar = show_pathbar = show_sidebar = False
    default_view = "icon-view"
