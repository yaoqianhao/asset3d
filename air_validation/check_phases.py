"""Probe additional animation phases for models whose t=50% pose equals t=0."""

import json
from pathlib import Path

import air_roundtrip as rt

ROOT = Path(r"E:\asset3d\assets\AIR")
manifest = json.loads((ROOT / "manifest.json").read_text(encoding="utf-8"))
for record in manifest["results"]:
    animated = record.get("animated")
    if not animated:
        continue
    motion = animated.get("motion") or {}
    if (motion.get("mae") or 0.0) > 0.2:
        continue
    model = record["model"]
    model_dir = Path(record["out_dir"])
    source = Path(record["source"])
    air = model_dir / f"{model}.air.bin"
    print(f"--- {model} t50 mae={motion.get('mae')}", flush=True)
    for phase in (0.1, 0.25, 0.5, 0.75):
        source_png = model_dir / f"phase_source_{int(phase*100)}.png"
        air_png = model_dir / f"phase_air_{int(phase*100)}.png"
        source_shot = rt.capture(source, source_png, time_ratio=phase)
        air_shot = rt.capture(air, air_png, time_ratio=phase)
        if not source_shot.get("ok") or not air_shot.get("ok"):
            print(f"  phase {phase}: capture failed", source_shot.get("error"), air_shot.get("error"), flush=True)
            continue
        compare = rt.analyze(source_png, air_png)
        moved = rt.analyze(model_dir / "preview_source.png", source_png)
        print(
            f"  phase {phase}: ssim={compare.get('ssim')} mae={compare.get('mae')} "
            f"motion_mae={moved.get('mae')} motion_gt8={moved.get('pixels_gt_8')}",
            flush=True,
        )
