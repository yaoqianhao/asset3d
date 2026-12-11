import json
import pathlib
import re

from PIL import Image

root = pathlib.Path(r"E:\asset3d\assets\AIR")
manifest = json.loads((root / "manifest.json").read_text(encoding="utf-8"))
problems = []
for record in manifest["results"]:
    directory = pathlib.Path(record["out_dir"])
    for ext in (".air.bin", ".air.json"):
        path = directory / (record["model"] + ext)
        if not path.is_file() or path.stat().st_size == 0:
            problems.append(f"missing/empty {path}")
    for name in ("preview_source.png", "preview_air.png", "compare.png", "result.json", "export.json"):
        path = directory / name
        if not path.is_file() or path.stat().st_size == 0:
            problems.append(f"missing/empty {path}")
    for name in ("preview_source.png", "preview_air.png"):
        path = directory / name
        if path.is_file():
            with Image.open(path) as image:
                if image.size != (1650, 1080):
                    problems.append(f"{path} size {image.size}")
    if record.get("animated"):
        for name in ("preview_source_anim.png", "preview_air_anim.png", "compare_anim.png"):
            path = directory / name
            if not path.is_file() or path.stat().st_size == 0:
                problems.append(f"missing/empty {path}")
        for ratio in (5, 10, 25, 50, 75):
            for prefix in ("preview_source_p", "preview_air_p"):
                path = directory / f"{prefix}{ratio}.png"
                if not path.is_file() or path.stat().st_size == 0:
                    problems.append(f"missing/empty {path}")
    if record["status"] != "pass":
        problems.append(f"{record['model']} status {record['status']}")
    metrics = record.get("metrics") or {}
    if metrics.get("ssim") != 1.0 or metrics.get("mae") != 0.0:
        problems.append(f"{record['model']} metrics {metrics.get('ssim')} {metrics.get('mae')}")

bad_magic = []
for record in manifest["results"]:
    path = pathlib.Path(record["out_dir"]) / (record["model"] + ".air.bin")
    if path.read_bytes()[:4] != b"AIRB":
        bad_magic.append((record["model"], path.read_bytes()[:4]))

markdown = (root / "report.md").read_text(encoding="utf-8")
md_links = set(re.findall(r"\]\(([^)]+)\)", markdown))
missing_md = [link for link in md_links if not (root / link).exists() and not link.startswith("http")]

page = (root / "index.html").read_text(encoding="utf-8")
page_links = set(re.findall(r'(?:src|href)="([^"]+)"', page))
missing_page = [
    link
    for link in page_links
    if not link.startswith(("http", "#", "data:")) and not (root / link).exists()
]

print("models", len(manifest["results"]))
print("problems", len(problems), problems[:10])
print("bad AIRB magic", bad_magic)
print("markdown links", len(md_links), "missing", missing_md[:10])
print("html links", len(page_links), "missing", missing_page[:10])
print("animated", sum(1 for record in manifest["results"] if record.get("animated")))
print(
    "total size MB",
    round(sum(path.stat().st_size for path in root.rglob("*") if path.is_file()) / 1048576, 1),
)
