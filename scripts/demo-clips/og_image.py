"""Write the site's Open Graph picture (og.png, 1200x630): the logo and name, the headline, and
the History window from the demo harness running off the right and bottom edges.

    python -I scripts/demo-clips/og_image.py --still <shots-history-light.png> --logo <png>
        [--font <variable font>] --out <og.png>

scripts/site-media.ps1 runs this with the harness's light History still (150 %) and
docs/logo-256.png. --font is the site's Schibsted Grotesk; without it Segoe UI is used.
"""

import argparse
from pathlib import Path

from PIL import Image, ImageDraw, ImageFilter, ImageFont

W, H = 1200, 630
BG = (252, 252, 251)
INK = (23, 23, 23)
MUTED = (87, 87, 87)
HEADLINE = ["Private", "Screenshots", "and Screen", "Recording"]
TAGLINE = "Free and open source."


def font(path: Path | None, size: int, weight: str) -> ImageFont.FreeTypeFont:
    if path and path.exists():
        f = ImageFont.truetype(str(path), size)
        try:
            f.set_variation_by_name(weight)
        except (OSError, ValueError):
            pass
        return f
    fallback = {"Regular": "segoeui.ttf", "Medium": "seguisb.ttf", "SemiBold": "seguisb.ttf"}
    return ImageFont.truetype(fallback.get(weight, "segoeuib.ttf"), size)


def main() -> None:
    ap = argparse.ArgumentParser()
    ap.add_argument("--still", type=Path, required=True)
    ap.add_argument("--logo", type=Path, required=True)
    ap.add_argument("--font", type=Path)
    ap.add_argument("--out", type=Path, required=True)
    args = ap.parse_args()

    canvas = Image.new("RGBA", (W, H), BG + (255,))

    # The window: half size (the still is 150 %), top-left corner rounded, off the edges.
    win = Image.open(args.still).convert("RGBA")
    scale = 860 / win.width
    win = win.resize((round(win.width * scale), round(win.height * scale)), Image.LANCZOS)
    x, y = 560, 150
    radius = 10
    mask = Image.new("L", win.size, 0)
    ImageDraw.Draw(mask).rounded_rectangle((0, 0, win.width + 40, win.height + 40), radius, fill=255)
    shadow = Image.new("RGBA", canvas.size, (0, 0, 0, 0))
    alpha = Image.new("L", canvas.size, 0)
    alpha.paste(mask, (x, y + 10))
    shadow.putalpha(alpha.filter(ImageFilter.GaussianBlur(24)).point(lambda v: v * 50 // 255))
    canvas = Image.alpha_composite(canvas, shadow)
    win.putalpha(mask)
    canvas.alpha_composite(win, (x, y))
    ImageDraw.Draw(canvas).rounded_rectangle(
        (x, y, x + win.width + 40, y + win.height + 40), radius, outline=(222, 222, 222), width=1
    )

    d = ImageDraw.Draw(canvas)
    logo = Image.open(args.logo).convert("RGBA").resize((44, 44), Image.LANCZOS)
    canvas.alpha_composite(logo, (72, 72))
    d.text((128, 94), "Stinkshot", font=font(args.font, 32, "SemiBold"), fill=INK, anchor="lm")

    big = font(args.font, 60, "SemiBold")
    line_h = 66
    top = 270
    for i, line in enumerate(HEADLINE):
        d.text((70, top + i * line_h), line, font=big, fill=INK, anchor="ls")
    d.text(
        (72, top + (len(HEADLINE) - 1) * line_h + 56),
        TAGLINE,
        font=font(args.font, 24, "Regular"),
        fill=MUTED,
        anchor="ls",
    )
    args.out.parent.mkdir(parents=True, exist_ok=True)
    canvas.convert("RGB").save(args.out, "PNG", optimize=True)
    print(f"og.png {W}x{H} {args.out.stat().st_size // 1024} KB")


if __name__ == "__main__":
    main()
