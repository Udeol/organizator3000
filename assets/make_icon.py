"""Draw the organizator3000 app icon (synthwave sun + grid + chrome "O")."""

import sys

from PIL import Image, ImageChops, ImageDraw, ImageFilter, ImageFont

OUT = sys.argv[1]
N = 4096
H = int(N * 0.60)
FONT = ("/System/Library/Fonts/Avenir Next.ttc", 9)  # Heavy Italic


def lerp(a, b, t):
    return tuple(int(a[i] + (b[i] - a[i]) * t) for i in range(3))


def vgradient(stops, box_top, box_bottom):
    """Full-canvas image with a vertical multi-stop gradient between two rows."""
    img = Image.new("RGB", (N, N))
    d = ImageDraw.Draw(img)
    span = box_bottom - box_top
    for y in range(N):
        t = min(max((y - box_top) / span, 0), 1)
        for (t0, c0), (t1, c1) in zip(stops, stops[1:]):
            if t0 <= t <= t1:
                d.line([(0, y), (N, y)], fill=lerp(c0, c1, (t - t0) / (t1 - t0 or 1)))
                break
    return img


def background():
    img = Image.new("RGB", (N, N))
    d = ImageDraw.Draw(img)
    for y in range(H):
        d.line([(0, y), (N, y)], fill=lerp((22, 8, 58), (150, 30, 160), y / H))
    for y in range(H, N):
        d.line([(0, y), (N, y)], fill=lerp((40, 10, 80), (14, 6, 40), (y - H) / (N - H)))

    # Sun with stripes and glow.
    r = int(N * 0.30)
    cx, cy = N // 2, H - int(r * 0.25)
    sun = vgradient([(0, (255, 236, 150)), (1, (240, 60, 190))], cy - r, cy + r)
    mask = Image.new("L", (N, N))
    md = ImageDraw.Draw(mask)
    md.ellipse([cx - r, cy - r, cx + r, cy + r], fill=255)
    md.rectangle([0, H, N, N], fill=0)
    y, gap = cy - int(r * 0.05), int(N * 0.012)
    while y < H:
        md.rectangle([0, y, N, y + gap], fill=0)
        y += gap + int(N * 0.035) - int((y - cy) * 0.03)
        gap = int(gap * 1.25)
    glow = mask.filter(ImageFilter.GaussianBlur(N * 0.04)).point(lambda v: int(v * 0.55))
    img.paste((255, 80, 200), (0, 0, N, N), glow)
    img.paste(sun, (0, 0), mask)

    # Perspective grid.
    lines = Image.new("L", (N, N))
    ld = ImageDraw.Draw(lines)
    w = int(N * 0.006)
    vp = (cx, H - int(N * 0.02))
    for i in range(-12, 13):
        ld.line([vp, (cx + i * N * 0.16, N * 1.05)], fill=255, width=w)
    ld.rectangle([0, 0, N, H], fill=0)
    for k in range(1, 14):
        t = (k / 13) ** 2.1
        yy = int(H + (N - H) * t)
        ld.line([(0, yy), (N, yy)], fill=255, width=max(2, int(w * (0.4 + t))))
    ld.line([(0, H), (N, H)], fill=255, width=w * 2)
    halo = lines.filter(ImageFilter.GaussianBlur(N * 0.012)).point(lambda v: int(v * 0.8))
    img.paste((80, 220, 255), (0, 0, N, N), halo)
    img.paste((80, 220, 255), (0, 0, N, N), lines)
    return img


def letter_o(img):
    font = ImageFont.truetype(FONT[0], int(N * 0.56), index=FONT[1])
    glyph = Image.new("L", (N, N))
    gd = ImageDraw.Draw(glyph)
    l, t, r, b = gd.textbbox((0, 0), "O", font=font)
    x = (N - (r - l)) // 2 - l
    y = int(N * 0.47) - (b - t) // 2 - t
    gd.text((x, y), "O", font=font, fill=255)
    top, bottom = y + t, y + b

    outline = glyph.filter(ImageFilter.MaxFilter(int(N * 0.012) | 1))
    # Pink neon glow, then cyan outline, then chrome fill (as in the banner title).
    glow = outline.filter(ImageFilter.GaussianBlur(N * 0.03))
    img.paste((255, 60, 200), (0, 0, N, N), glow)
    img.paste((90, 225, 255), (0, 0, N, N), outline)
    chrome = vgradient(
        [
            (0.0, (255, 255, 255)),
            (0.48, (200, 215, 240)),
            (0.50, (20, 25, 70)),
            (0.70, (60, 110, 190)),
            (1.0, (190, 235, 255)),
        ],
        top,
        bottom,
    )
    img.paste(chrome, (0, 0), glyph)
    return img


def macos_squircle(img):
    """macOS Big Sur style: 824/1024 rounded square, transparent margin, soft shadow."""
    size = int(N * 824 / 1024)
    radius = int(size * 0.225)
    off = (N - size) // 2
    tile = img.resize((size, size), Image.LANCZOS)
    mask = Image.new("L", (size, size))
    ImageDraw.Draw(mask).rounded_rectangle([0, 0, size - 1, size - 1], radius, fill=255)
    out = Image.new("RGBA", (N, N), (0, 0, 0, 0))
    shadow = Image.new("L", (N, N))
    shadow.paste(mask, (off, off + int(N * 0.012)))
    shadow = shadow.filter(ImageFilter.GaussianBlur(N * 0.015)).point(lambda v: int(v * 0.45))
    out.paste((0, 0, 0, 255), (0, 0, N, N), shadow)
    tile_rgba = tile.convert("RGBA")
    tile_rgba.putalpha(ImageChops.multiply(mask, tile_rgba.getchannel("A")))
    out.alpha_composite(tile_rgba, (off, off))
    return out


full = letter_o(background())
full.resize((1024, 1024), Image.LANCZOS).save(f"{OUT}/icon.png")
macos_squircle(full).resize((1024, 1024), Image.LANCZOS).save(f"{OUT}/icon-macos.png")
