#!/usr/bin/env python
"""Build a contact sheet and aggregate stats from assets/AIR/manifest.json."""

from __future__ import annotations

import json
from pathlib import Path

from PIL import Image, ImageDraw, ImageFont

ROOT = Path(r"E:\asset3d")
OUT = ROOT / "assets" / "AIR"
SELECTED = [
    "ABeautifulGame",
    "AnimatedMorphCube",
    "AnimationPointerUVs",
    "Box With Spaces",
    "CesiumMan",
    "CubeVisibility",
    "DamagedHelmet",
    "Fox",
    "GlassHurricaneCandleHolder",
    "MorphStressTest",
    "Sponza",
    "ToyCar",
    "TransmissionTest",
    "VirtualCity",
    "WaterBottle",
]


def font(size: int):
    try:
        return ImageFont.load_default(size=size)
    except TypeError:
        return ImageFont.load_default()


def main() -> None:
    manifest = json.loads((OUT / "manifest.json").read_text(encoding="utf-8"))
    results = manifest["results"]
    totals = {
        "models": len(results),
        "pass": sum(1 for r in results if r["status"] == "pass"),
        "warn": sum(1 for r in results if r["status"] == "warn"),
        "fail": sum(1 for r in results if r["status"] == "fail"),
        "animated": sum(1 for r in results if r.get("animated")),
        "animated_pass": sum(
            1 for r in results if (r.get("animated") or {}).get("status") == "pass"
        ),
        "meshes": sum(((r.get("export") or {}).get("report") or {}).get("meshes", 0) for r in results),
        "materials": sum(((r.get("export") or {}).get("report") or {}).get("materials", 0) for r in results),
        "textures": sum(((r.get("export") or {}).get("report") or {}).get("textures", 0) for r in results),
        "animations": sum(
            (
                ((r.get("export") or {}).get("report") or {}).get("animations", 0)
                + ((r.get("export") or {}).get("report") or {}).get("morph_animations", 0)
                + ((r.get("export") or {}).get("report") or {}).get("pointer_animations", 0)
            )
            for r in results
        ),
        "trs_animations": sum(((r.get("export") or {}).get("report") or {}).get("animations", 0) for r in results),
        "morph_animations": sum(((r.get("export") or {}).get("report") or {}).get("morph_animations", 0) for r in results),
        "pointer_animations": sum(((r.get("export") or {}).get("report") or {}).get("pointer_animations", 0) for r in results),
        "transmission_materials": sum(
            ((r.get("export") or {}).get("report") or {}).get("transmission_materials", 0)
            for r in results
        ),
        "triangles": sum(((r.get("export") or {}).get("report") or {}).get("triangles", 0) for r in results),
        "air_bin_bytes": sum(
            ((r.get("export") or {}).get("bin") or {}).get("bytes", 0) for r in results
        ),
        "air_json_bytes": sum(
            ((r.get("export") or {}).get("json") or {}).get("bytes", 0) for r in results
        ),
    }
    summary = {
        "totals": totals,
        "bind_pose": {
            "ssim_min": min(r["metrics"]["ssim"] for r in results if r.get("metrics")),
            "mae_max": max(r["metrics"]["mae"] for r in results if r.get("metrics")),
            "changed_pixels_gt8_max": max(
                r["metrics"]["pixels_gt_8"] for r in results if r.get("metrics")
            ),
        },
        "animated_phases": {
            "models": [r["model"] for r in results if r.get("animated")],
            "ssim_min": min(
                r["animated"]["metrics"]["ssim"]
                for r in results
                if (r.get("animated") or {}).get("metrics")
            ),
            "best_phase": {
                r["model"]: r["animated"].get("time_ratio")
                for r in results
                if r.get("animated")
            },
        },
        "selected": SELECTED,
    }
    (OUT / "summary.json").write_text(
        json.dumps(summary, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    tiles = []
    tile_width = 700
    for model in SELECTED:
        record = next((item for item in results if item["model"] == model), None)
        compare = (
            OUT / model / "compare_anim.png"
            if (record or {}).get("animated")
            else OUT / model / "compare.png"
        )
        if not compare.is_file():
            compare = OUT / model / "compare.png"
        if not compare.is_file():
            continue
        with Image.open(compare) as image:
            image = image.convert("RGB")
            height = max(1, round(image.height * tile_width / image.width))
            image = image.resize((tile_width, height), Image.Resampling.LANCZOS)
        canvas = Image.new("RGB", (tile_width, height + 26), (18, 18, 18))
        canvas.paste(image, (0, 26))
        draw = ImageDraw.Draw(canvas)
        draw.text((8, 5), model, fill=(235, 235, 235), font=font(15))
        tiles.append(canvas)

    columns = 3
    rows = (len(tiles) + columns - 1) // columns
    tile_height = max(tile.height for tile in tiles)
    sheet = Image.new(
        "RGB",
        (tile_width * columns + 10 * (columns - 1), tile_height * rows + 10 * (rows - 1)),
        (12, 12, 12),
    )
    for index, tile in enumerate(tiles):
        x = (index % columns) * (tile_width + 10)
        y = (index // columns) * (tile_height + 10)
        sheet.paste(tile, (x, y))
    sheet.save(OUT / "contact-sheet.png", format="PNG", optimize=True)
    print(json.dumps(totals, ensure_ascii=False, indent=2))
    print(f"WROTE {OUT / 'contact-sheet.png'}")


if __name__ == "__main__":
    main()
