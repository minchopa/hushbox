"""Regenerate the checked-in assets with resvg-py 0.5.0 and Pillow."""
from io import BytesIO
from pathlib import Path
from struct import pack
from PIL import Image
from resvg_py import svg_to_bytes

icons = Path(__file__).resolve().parents[1] / "src-tauri" / "icons"
source = (icons / "icon.svg").read_text(encoding="utf-8")
states = ("normal", "unread", "login", "offline")
sizes = (16, 20, 24, 32, 48, 256)


def render(size, state):
    svg = source.replace(f'id="{state}" display="none"', f'id="{state}"')
    if state == "offline":
        svg = svg.replace("#648fff", "#91a4bc").replace("#405be6", "#60738e")
        svg = svg.replace("#2937ac", "#42536c").replace("#252b99", "#34435c")
    png = svg_to_bytes(svg_string=svg, width=size * 4, height=size * 4)
    return Image.open(BytesIO(png)).convert("RGBA").resize((size, size), Image.Resampling.LANCZOS)


# Use individually rendered PNG frames even for the smallest Windows sizes.
directory = bytearray(pack("<HHH", 0, 1, len(sizes)))
frames = bytearray()
tray = bytearray()
preview = Image.new("RGB", (440, 148), "#f2f5fa")
preview.paste("#202430", (0, 74, 440, 148))
for size in sizes:
    icon = render(size, "normal")
    output = BytesIO()
    icon.save(output, format="PNG")
    data = output.getvalue()
    offset = 6 + 16 * len(sizes) + len(frames)
    directory += pack("<BBBBHHII", size % 256, size % 256, 0, 0, 1, 32, len(data), offset)
    frames += data
    if size == 256:
        (icons / "icon.png").write_bytes(data)
        (icons.parents[1] / "dist" / "icon.png").write_bytes(data)
    if size <= 32:
        for index, state in enumerate(states):
            image = render(size, state)
            tray += image.tobytes()
            if size in (16, 32):
                for y in (37, 111):
                    x = index * 110 + (24 if size == 16 else 70)
                    preview.paste(image, (x - size // 2, y - size // 2), image)

(icons / "icon.ico").write_bytes(directory + frames)
(icons / "tray.rgba").write_bytes(tray)
preview.save(icons / "preview.png")
