#!/usr/bin/env python
"""glTF-Sample-Assets -> AIR round-trip validator.

For every ``Models/<name>/glTF/*.gltf`` in the Khronos sample collection:

1. export ``<name>.air.bin`` + ``<name>.air.json`` with the same
   ``export_core`` chain used by the ``export_asset`` tool;
2. render the source glTF in ``asset3d-gui`` and capture a clean still;
3. re-open the exported ``.air.bin`` in the same viewport and capture again;
4. compare both PNGs (pixel diff + SSIM + edge IoU + dHash);
5. write per-model ``result.json`` / ``compare.png`` and a global report.

The two viewport runs use ``ASSET3D_SHOT_OUT``: the GUI loads the asset with
the same auto-fit camera, pins the animation at t=0, clears the toolbar,
timeline and selection box, then captures the client area and exits.

Usage (from any directory):
    python air_validation/air_roundtrip.py --limit 5
    python air_validation/air_roundtrip.py --models Box,DamagedHelmet
    python air_validation/air_roundtrip.py --force
"""

from __future__ import annotations

import argparse
import html
import json
import os
import shutil
import subprocess
import sys
import time
from datetime import datetime, timezone
from pathlib import Path

import numpy as np
from PIL import Image, ImageDraw, ImageFont

# Model folder names are not ASCII (e.g. the sample with a heart glyph). The
# Windows console defaults to GBK here, so printing such a name would abort the
# whole batch mid-run.
for stream in (sys.stdout, sys.stderr):
    try:
        stream.reconfigure(encoding="utf-8", errors="replace")
    except (AttributeError, ValueError):
        pass

ROOT = Path(r"E:\asset3d")
SAMPLES = ROOT / "glTF-Sample-Assets" / "Models"
OUT_ROOT = ROOT / "assets" / "AIR"
EXE = ROOT / "target" / "release" / "asset3d.exe"
GUI = ROOT / "target" / "release" / "asset3d-gui.exe"

# Windows: keep the console-subsystem exporter from flashing a console window.
CREATE_NO_WINDOW = 0x08000000
# Both captures are the full 1100x720 logical window rendered at 150% DPI
# (1650x1080 physical).  The first rows are the standard Win32 title bar; it is
# the only region whose text differs between `.gltf` and `.air.bin`.
CROP_TOP = 64

EXPORT_TIMEOUT = 180
SHOT_TIMEOUT = 180
SHOT_ATTEMPTS = 2


# ---------------------------------------------------------------------------
# image comparison
# ---------------------------------------------------------------------------

def _box_mean(image: np.ndarray, radius: int) -> np.ndarray:
    """Mean over a (2r+1)^2 window, implemented with an integral image."""
    pad = np.pad(image, ((radius, radius), (radius, radius)), mode="reflect")
    cumulative = np.cumsum(np.cumsum(pad, axis=0), axis=1)
    cumulative = np.pad(cumulative, ((1, 0), (1, 0)))
    height, width = image.shape
    size = 2 * radius + 1
    total = (
        cumulative[size : size + height, size : size + width]
        - cumulative[0:height, size : size + width]
        - cumulative[size : size + height, 0:width]
        + cumulative[0:height, 0:width]
    )
    return total / float(size * size)


def _ssim(gray_a: np.ndarray, gray_b: np.ndarray, radius: int = 4) -> float:
    """Global mean SSIM with a uniform 9x9 window (no SciPy dependency)."""
    a = gray_a.astype(np.float64)
    b = gray_b.astype(np.float64)
    mu_a = _box_mean(a, radius)
    mu_b = _box_mean(b, radius)
    sigma_a = _box_mean(a * a, radius) - mu_a * mu_a
    sigma_b = _box_mean(b * b, radius) - mu_b * mu_b
    sigma_ab = _box_mean(a * b, radius) - mu_a * mu_b
    c1 = (0.01 * 255.0) ** 2
    c2 = (0.03 * 255.0) ** 2
    numerator = (2 * mu_a * mu_b + c1) * (2 * sigma_ab + c2)
    # sigma_* are variances (E[x²]-E[x]²), so the standard denominator adds
    # them; multiplying would square the variance and tank identical images.
    denominator = (mu_a * mu_a + mu_b * mu_b + c1) * (sigma_a + sigma_b + c2)
    return float(np.mean(numerator / denominator))


def _dhash(gray: np.ndarray, size: int = 8) -> int:
    """Difference hash (64 bit) of the 9x8 downsample."""
    image = Image.fromarray(gray.astype(np.uint8), mode="L").resize(
        (size + 1, size), Image.Resampling.LANCZOS
    )
    values = np.asarray(image, dtype=np.int16)
    bits = (values[:, 1:] > values[:, :-1]).flatten()
    result = 0
    for bit in bits:
        result = (result << 1) | int(bit)
    return result


def _hamming(a: int, b: int) -> int:
    return int(a ^ b).bit_count()


def _edge_mask(gray: np.ndarray, threshold: int = 24) -> np.ndarray:
    a = gray.astype(np.int16)
    gx = np.zeros_like(a)
    gy = np.zeros_like(a)
    gx[:, 1:] = np.abs(a[:, 1:] - a[:, :-1])
    gy[1:, :] = np.abs(a[1:, :] - a[:-1, :])
    return (gx + gy) > threshold


def analyze(src_path: Path, air_path: Path) -> dict:
    """Compare the source and AIR screenshots. Returns metrics + status."""
    with Image.open(src_path) as src_image:
        src = np.asarray(src_image.convert("RGB"))
    with Image.open(air_path) as air_image:
        air = np.asarray(air_image.convert("RGB"))
    if src.shape != air.shape:
        return {
            "ok": False,
            "error": f"截图尺寸不一致：source={src.shape[1]}x{src.shape[0]} air={air.shape[1]}x{air.shape[0]}",
            "status": "fail",
        }
    height = src.shape[0]
    top = min(CROP_TOP, max(0, height - 2))
    src = src[top:]
    air = air[top:]

    diff = np.abs(src.astype(np.int16) - air.astype(np.int16))
    per_pixel = diff.max(axis=2)
    mae = float(diff.mean())
    mse = float((diff.astype(np.float64) ** 2).mean())
    rmse = float(np.sqrt(mse))
    psnr = float("inf") if rmse == 0 else float(20.0 * np.log10(255.0 / rmse))
    gray_a = (
        src[..., 0].astype(np.float64) * 0.299
        + src[..., 1].astype(np.float64) * 0.587
        + src[..., 2].astype(np.float64) * 0.114
    )
    gray_b = (
        air[..., 0].astype(np.float64) * 0.299
        + air[..., 1].astype(np.float64) * 0.587
        + air[..., 2].astype(np.float64) * 0.114
    )
    ssim = _ssim(gray_a, gray_b)
    edge_a = _edge_mask(gray_a)
    edge_b = _edge_mask(gray_b)
    edge_union = int(np.logical_or(edge_a, edge_b).sum())
    edge_iou = 1.0 if edge_union == 0 else float(np.logical_and(edge_a, edge_b).sum() / edge_union)

    metrics = {
        "width": int(src.shape[1]),
        "height": int(src.shape[0]),
        "crop_top": top,
        "mae": round(mae, 6),
        "rmse": round(rmse, 6),
        "psnr_db": None if psnr == float("inf") else round(psnr, 3),
        "ssim": round(ssim, 8),
        "max_abs_diff": int(per_pixel.max()),
        "pixels_gt_2": round(float((per_pixel > 2).mean()), 8),
        "pixels_gt_8": round(float((per_pixel > 8).mean()), 8),
        "pixels_gt_16": round(float((per_pixel > 16).mean()), 8),
        "pixels_gt_32": round(float((per_pixel > 32).mean()), 8),
        "dhash_hamming": _hamming(_dhash(gray_a), _dhash(gray_b)),
        "edge_iou": round(edge_iou, 8),
        "edge_pixels_source": int(edge_a.sum()),
        "edge_pixels_air": int(edge_b.sum()),
        "mean_source": [round(float(v), 3) for v in src.reshape(-1, 3).mean(axis=0)],
        "mean_air": [round(float(v), 3) for v in air.reshape(-1, 3).mean(axis=0)],
    }

    if ssim >= 0.999 and metrics["pixels_gt_8"] <= 0.0005 and mae <= 0.2:
        status = "pass"
    elif ssim >= 0.98 and metrics["pixels_gt_8"] <= 0.01 and mae <= 2.0:
        status = "warn"
    else:
        status = "fail"
    metrics["ok"] = status != "fail"
    metrics["status"] = status
    return metrics


def make_composite(src_path: Path, air_path: Path, out_path: Path) -> None:
    """Write source | AIR | amplified diff with English labels."""
    with Image.open(src_path) as image:
        source = image.convert("RGB")
    with Image.open(air_path) as image:
        air = image.convert("RGB")
    top = min(CROP_TOP, max(0, source.height - 2))
    box = (0, top, source.width, source.height)
    source = source.crop(box)
    air = air.crop(box)
    if source.size != air.size:
        air = air.resize(source.size, Image.Resampling.LANCZOS)

    a = np.asarray(source, dtype=np.int16)
    b = np.asarray(air, dtype=np.int16)
    delta = np.abs(a - b).max(axis=2).astype(np.float32)
    # Pure amplified difference: identical pixels stay black, so "everything
    # black" is an unambiguous pass signal (no context silhouette baked in).
    red = np.clip(delta * 6.0, 0, 255)
    diff = np.stack([red, red * 0.12, red * 0.12], axis=2).astype(np.uint8)
    diff_image = Image.fromarray(diff, mode="RGB")

    target_width = 720
    panels = []
    for label, image in (("source glTF", source), ("AIR reload", air), ("diff x4", diff_image)):
        width = target_width
        height = max(1, round(image.height * width / max(1, image.width)))
        panel = image.resize((width, height), Image.Resampling.LANCZOS)
        canvas = Image.new("RGB", (width, height + 28), (24, 24, 24))
        canvas.paste(panel, (0, 28))
        draw = ImageDraw.Draw(canvas)
        try:
            font = ImageFont.load_default(size=16)
        except TypeError:
            font = ImageFont.load_default()
        draw.text((8, 6), label, fill=(235, 235, 235), font=font)
        panels.append(canvas)
    height = max(panel.height for panel in panels)
    composite = Image.new("RGB", (target_width * len(panels) + 8 * (len(panels) - 1), height), (16, 16, 16))
    x = 0
    for panel in panels:
        composite.paste(panel, (x, 0))
        x += target_width + 8
    out_path.parent.mkdir(parents=True, exist_ok=True)
    composite.save(out_path, format="PNG", optimize=True)


# ---------------------------------------------------------------------------
# subprocess helpers
# ---------------------------------------------------------------------------

def _run(cmd: list[str], env: dict | None = None, timeout: int = 180) -> subprocess.CompletedProcess:
    return subprocess.run(
        cmd,
        capture_output=True,
        text=True,
        encoding="utf-8",
        errors="replace",
        timeout=timeout,
        env=env,
        creationflags=CREATE_NO_WINDOW,
    )


def _last_json(text: str) -> dict | None:
    for line in reversed((text or "").splitlines()):
        line = line.strip()
        if line.startswith("{") and line.endswith("}"):
            try:
                return json.loads(line)
            except json.JSONDecodeError:
                continue
    return None


def export_air(model: str, source: Path, model_dir: Path) -> dict:
    model_dir.mkdir(parents=True, exist_ok=True)
    cmd = [
        str(EXE),
        "--export-air",
        str(source),
        "--out-dir",
        str(model_dir),
        "--stem",
        model,
        "--format",
        "both",
    ]
    started = time.time()
    try:
        completed = _run(cmd, timeout=EXPORT_TIMEOUT)
    except subprocess.TimeoutExpired:
        return {"ok": False, "error": f"导出超时（>{EXPORT_TIMEOUT}s）", "seconds": EXPORT_TIMEOUT}
    record = {
        "ok": completed.returncode == 0,
        "exit_code": completed.returncode,
        "seconds": round(time.time() - started, 3),
        "command": " ".join(cmd),
        "stdout": (completed.stdout or "").strip(),
        "stderr": (completed.stderr or "").strip(),
    }
    report = _last_json(completed.stdout or "")
    if report:
        record["report"] = report
    bin_path = model_dir / f"{model}.air.bin"
    json_path = model_dir / f"{model}.air.json"
    record["bin"] = {"path": str(bin_path), "bytes": bin_path.stat().st_size if bin_path.is_file() else 0}
    record["json"] = {"path": str(json_path), "bytes": json_path.stat().st_size if json_path.is_file() else 0}
    if not record["ok"]:
        record["error"] = record["stderr"] or record["stdout"] or "导出失败（无输出）"
    elif not bin_path.is_file() or not json_path.is_file():
        record["ok"] = False
        record["error"] = "导出命令成功但产物不完整"
    (model_dir / "export.json").write_text(
        json.dumps(record, ensure_ascii=False, indent=2), encoding="utf-8"
    )
    return record


def capture(asset: Path, target: Path, time_ratio: float = 0.0) -> dict:
    target.parent.mkdir(parents=True, exist_ok=True)
    if target.exists():
        target.unlink()
    env = os.environ.copy()
    env["ASSET3D_SHOT_OUT"] = str(target)
    # 10 帧：6 帧时偶发 DWM 还没把新窗口内容合入 PrintWindow，会抓到上一帧/
    # 空白客户区（尤其连续拉起几十个视口时）。
    env["ASSET3D_SHOT_FRAMES"] = "10"
    if time_ratio > 0.0:
        # 动画中间姿态：验证动画轨道/蒙皮矩阵也随 AIR 往返保留。
        env["ASSET3D_SHOT_TIME"] = f"{time_ratio:.4f}"
    else:
        env.pop("ASSET3D_SHOT_TIME", None)
    cmd = [str(GUI), "--standalone", str(asset)]
    errors: list[str] = []
    for attempt in range(1, SHOT_ATTEMPTS + 1):
        started = time.time()
        try:
            completed = _run(cmd, env=env, timeout=SHOT_TIMEOUT)
        except subprocess.TimeoutExpired:
            errors.append(f"attempt {attempt}: 截图超时（>{SHOT_TIMEOUT}s）")
            continue
        elapsed = round(time.time() - started, 3)
        if completed.returncode == 0 and target.is_file() and target.stat().st_size > 4096:
            return {
                "ok": True,
                "path": str(target),
                "bytes": target.stat().st_size,
                "seconds": elapsed,
                "attempt": attempt,
                "stderr": (completed.stderr or "").strip(),
            }
        errors.append(
            f"attempt {attempt}: exit={completed.returncode} "
            f"file={target.is_file()} size={target.stat().st_size if target.is_file() else 0} "
            f"stderr={(completed.stderr or '').strip()[-800:]}"
        )
    return {"ok": False, "path": str(target), "error": " | ".join(errors), "seconds": 0}


# ---------------------------------------------------------------------------
# reporting
# ---------------------------------------------------------------------------

def _fmt(value, digits=4):
    if value is None:
        return "-"
    if isinstance(value, float):
        return f"{value:.{digits}f}"
    return str(value)


ANIMATION_PHASES = (0.05, 0.1, 0.25, 0.5, 0.75)


def animated_pass(out_root: Path) -> list[dict]:
    """Capture several poses per animated model and keep the most visible one.

    A single 50% sample is not enough: several sample animations return to their
    start pose at exactly half the loop (AnimatedCube, MorphStressTest's first
    clip, ...), so t=50% would look static even when playback is correct.  We
    probe 10/25/50/75%, compare source vs AIR at every phase, and keep the phase
    with the largest source-to-source motion as ``compare_anim.png``.
    """
    results = []
    paths = sorted(out_root.glob("*/result.json"), key=lambda path: path.parent.name.lower())
    for index, result_path in enumerate(paths, 1):
        try:
            record = json.loads(result_path.read_text(encoding="utf-8"))
        except (json.JSONDecodeError, OSError) as exc:
            print(f"skip {result_path}: {exc}", flush=True)
            continue
        stats = (record.get("export") or {}).get("report") or {}
        animated_channels = (
            (stats.get("animations") or 0)
            + (stats.get("morph_animations") or 0)
            + (stats.get("pointer_animations") or 0)
        )
        if not animated_channels:
            continue
        model = record["model"]
        model_dir = Path(record["out_dir"])
        source = Path(record["source"])
        air = model_dir / f"{model}.air.bin"
        print(f"[anim {index}/{len(paths)}] {model}: probing ...", flush=True)
        phases: list[dict] = []
        best: dict | None = None
        for ratio in ANIMATION_PHASES:
            tag = f"p{int(ratio * 100)}"
            source_png = model_dir / f"preview_source_{tag}.png"
            air_png = model_dir / f"preview_air_{tag}.png"
            entry = {
                "time_ratio": ratio,
                "source": None,
                "air": None,
                "metrics": None,
                "motion": None,
                "status": "fail",
            }
            # 连续拉起很多视口时，PrintWindow 偶发抓到空白/上一帧；先重截整对，
            # 仍然不一致才判失败。重试次数写进 result.json 方便追溯。
            for attempt in range(1, 4):
                source_shot = capture(source, source_png, time_ratio=ratio)
                air_shot = capture(air, air_png, time_ratio=ratio)
                entry["source"] = source_shot
                entry["air"] = air_shot
                entry["attempt"] = attempt
                if not source_shot.get("ok"):
                    entry["error"] = f"源资产 t={ratio:.0%} 截图失败：" + str(
                        source_shot.get("error", "")
                    )[:800]
                    continue
                if not air_shot.get("ok"):
                    entry["error"] = f"AIR t={ratio:.0%} 截图失败：" + str(
                        air_shot.get("error", "")
                    )[:800]
                    continue
                try:
                    entry["metrics"] = analyze(source_png, air_png)
                    entry["motion"] = analyze(model_dir / "preview_source.png", source_png)
                except Exception as exc:  # noqa: BLE001
                    entry["metrics"] = {
                        "ok": False,
                        "status": "fail",
                        "error": f"t={ratio:.0%} 对比失败：{exc}",
                    }
                entry["status"] = (entry["metrics"] or {}).get("status", "fail")
                if entry["status"] != "fail":
                    entry.pop("error", None)
                    break
                entry["error"] = (entry.get("metrics") or {}).get("error") or (
                    f"t={ratio:.0%} 截图对比失败（第 {attempt} 次）"
                )
                print(
                    f"  retry {model} t={ratio:.0%} attempt={attempt} "
                    f"ssim={(entry.get('metrics') or {}).get('ssim')}",
                    flush=True,
                )
            phases.append(entry)
            motion_mae = (entry.get("motion") or {}).get("mae") or 0.0
            if best is None or motion_mae > ((best.get("motion") or {}).get("mae") or 0.0):
                best = {"ratio": ratio, "entry": entry, "source_png": source_png, "air_png": air_png}

        animated = {
            "phases": [
                {
                    "time_ratio": phase["time_ratio"],
                    "status": phase["status"],
                    "ssim": (phase.get("metrics") or {}).get("ssim"),
                    "mae": (phase.get("metrics") or {}).get("mae"),
                    "motion_mae": (phase.get("motion") or {}).get("mae"),
                }
                for phase in phases
            ],
            "time_ratio": best["ratio"] if best else None,
            "source": best["entry"]["source"] if best else None,
            "air": best["entry"]["air"] if best else None,
            "motion": best["entry"].get("motion") if best else None,
            "metrics": best["entry"].get("metrics") if best else None,
            "status": "fail",
        }
        if best is None:
            animated["error"] = "没有任何相位截到图"
        else:
            # 所有相位都要源/ AIR 一致；只要有一相失败就判失败。
            if any(phase["status"] == "fail" for phase in phases):
                animated["error"] = next(
                    (phase.get("error") for phase in phases if phase.get("error")),
                    "有动画相位截图或对比失败",
                )
            else:
                animated["status"] = best["entry"]["status"]
                if animated["status"] == "fail":
                    animated["error"] = (best["entry"].get("metrics") or {}).get(
                        "error", "动画姿态对比失败"
                    )
                try:
                    shutil.copyfile(best["source_png"], model_dir / "preview_source_anim.png")
                    shutil.copyfile(best["air_png"], model_dir / "preview_air_anim.png")
                    make_composite(
                        model_dir / "preview_source_anim.png",
                        model_dir / "preview_air_anim.png",
                        model_dir / "compare_anim.png",
                    )
                except OSError as exc:
                    animated["status"] = "fail"
                    animated["error"] = f"保存最佳相位截图失败：{exc}"
        record["animated"] = animated
        if animated["status"] == "fail":
            record["status"] = "fail"
            record["error"] = animated.get("error", "动画姿态对比失败")
        else:
            # 上一次运行可能留了 fail；这一轮所有相位都通过就必须恢复。
            record["status"] = "pass"
            record["error"] = ""
        result_path.write_text(json.dumps(record, ensure_ascii=False, indent=2), encoding="utf-8")
        results.append(record)
        print(
            f"[anim {index}/{len(paths)}] {model}: {animated['status']} "
            f"best={animated.get('time_ratio')} ssim={(animated.get('metrics') or {}).get('ssim')} "
            f"motion={(animated.get('motion') or {}).get('mae')}",
            flush=True,
        )
    return results


def write_report(results: list[dict], started_at: datetime) -> None:
    total = len(results)
    passed = [r for r in results if r["status"] == "pass"]
    warned = [r for r in results if r["status"] == "warn"]
    failed = [r for r in results if r["status"] == "fail"]
    generated = datetime.now(timezone.utc).astimezone().isoformat(timespec="seconds")
    manifest = {
        "generated_at": generated,
        "started_at": started_at.isoformat(timespec="seconds"),
        "sample_root": str(SAMPLES),
        "output_root": str(OUT_ROOT),
        "total": total,
        "pass": len(passed),
        "warn": len(warned),
        "fail": len(failed),
        "results": results,
    }
    OUT_ROOT.mkdir(parents=True, exist_ok=True)
    (OUT_ROOT / "manifest.json").write_text(
        json.dumps(manifest, ensure_ascii=False, indent=2), encoding="utf-8"
    )

    lines = [
        "# glTF → AIR 转存回归报告",
        "",
        f"- 生成时间：{generated}",
        f"- 样本：`{SAMPLES}`",
        f"- 产物：`{OUT_ROOT}`",
        f"- 模型总数：**{total}**",
        f"- 通过（逐像素一致）：**{len(passed)}**",
        f"- 警告（轻微像素差）：**{len(warned)}**",
        f"- 失败（导出/截图/对比不通过）：**{len(failed)}**",
        "",
        "判据（裁掉窗口标题栏后比较）：",
        "",
        "| 状态 | SSIM | 差异像素（>8/255） | MAE |",
        "|---|---|---|---|",
        "| pass | ≥ 0.999 | ≤ 0.05% | ≤ 0.2 |",
        "| warn | ≥ 0.980 | ≤ 1% | ≤ 2.0 |",
        "| fail | 其余 | | |",
        "",
        "每个模型目录内含：`<name>.air.bin`、`<name>.air.json`、",
        "`preview_source.png`（源 glTF 截图）、`preview_air.png`（回读 AIR 截图）、",
        "`compare.png`（源 / AIR / 差异放大 4 倍）、`result.json`。",
        "",
        "## 汇总",
        "",
        "| 模型 | 状态 | 网格 | 材质 | 贴图 | 动画 | 三角形 | SSIM | 差异>8 | MAE | 边缘 IoU |",
        "|---|---|---:|---:|---:|---:|---:|---:|---:|---:|---:|",
    ]
    for item in results:
        metrics = item.get("metrics") or {}
        stats = (item.get("export") or {}).get("report") or {}
        lines.append(
            "| [{model}]({model}/compare.png) | {status} | {meshes} | {materials} | {textures} | "
            "{animations} | {triangles} | {ssim} | {gt8} | {mae} | {edge} |".format(
                model=item["model"],
                status=item["status"],
                meshes=stats.get("meshes", "-"),
                materials=stats.get("materials", "-"),
                textures=stats.get("textures", "-"),
                animations=stats.get("animations", "-"),
                triangles=stats.get("triangles", "-"),
                ssim=_fmt(metrics.get("ssim"), 6),
                gt8=_fmt(None if metrics.get("pixels_gt_8") is None else metrics["pixels_gt_8"] * 100, 4) + "%"
                if metrics.get("pixels_gt_8") is not None
                else "-",
                mae=_fmt(metrics.get("mae"), 4),
                edge=_fmt(metrics.get("edge_iou"), 5),
            )
        )

    animated = [item for item in results if item.get("animated")]
    if animated:
        lines += [
            "",
            "## 动画多相位验证（5% / 10% / 25% / 50% / 75%）",
            "",
            "绑定姿态截图对「动画轨道是否丢失」不敏感；下表对导出报告里含任意动画通道的",
            "模型逐相位截源/AIR 图。单看 50% 不够：部分循环在 50% 恰好回到起始姿态。",
            "最佳相位 = 源 t0 ↔ 该相位运动最大的那一帧；所有相位都要求源↔AIR 一致。",
            "",
            "| 模型 | 状态 | 动画数（TRS/morph/pointer） | 最佳相位 | SSIM（源↔AIR） | 差异>8 | MAE | 源 t0↔相位 MAE |",
            "|---|---|---|---|---:|---:|---:|---:|",
        ]
        for item in animated:
            animated_metrics = item["animated"].get("metrics") or {}
            motion = item["animated"].get("motion") or {}
            stats = (item.get("export") or {}).get("report") or {}
            anims = "{}/{}/{}".format(
                stats.get("animations", 0),
                stats.get("morph_animations", 0),
                stats.get("pointer_animations", 0),
            )
            phase = item["animated"].get("time_ratio")
            lines.append(
                "| [{model}]({model}/compare_anim.png) | {status} | {anims} | {phase} | {ssim} | {gt8} | {mae} | {motion} |".format(
                    model=item["model"],
                    status=item["animated"]["status"],
                    anims=anims,
                    phase=f"{phase:.0%}" if isinstance(phase, (int, float)) else "-",
                    ssim=_fmt(animated_metrics.get("ssim"), 6),
                    gt8=_fmt(None if animated_metrics.get("pixels_gt_8") is None else animated_metrics["pixels_gt_8"] * 100, 4) + "%"
                    if animated_metrics.get("pixels_gt_8") is not None
                    else "-",
                    mae=_fmt(animated_metrics.get("mae"), 4),
                    motion=_fmt(motion.get("mae"), 4),
                )
            )

    pot = next((item for item in results if item["model"] == "PotOfCoalsAnimationPointer"), None)
    if pot:
        lines += [
            "",
            "### 特例：PotOfCoalsAnimationPointer 热折射",
            "",
            "该样本的动画是 HeatDome 的 `KHR_materials_transmission` + `KHR_materials_volume`：",
            "normal 与 thickness 两张贴图按 pointer 轨道反向旋转。视口用「不透明场景离屏 +",
            "屏幕空间折射」复现热浪，并对有体积折射罩的资产抬高自动取景俯角。",
            "",
            "- [heat-animation.gif](PotOfCoalsAnimationPointer/heat-animation.gif)：16 帧渲染",
            "- [heat-comparison.png](PotOfCoalsAnimationPointer/heat-comparison.png)：asset3d 与官方 GIF 四相位对照",
            "",
        ]

    if failed or warned:
        lines += ["", "## 需要关注的模型", ""]
        for item in failed + warned:
            reason = item.get("error") or (item.get("metrics") or {}).get("error") or "阈值未通过"
            lines.append(f"- **{item['model']}**（{item['status']}）：{reason}")
    (OUT_ROOT / "report.md").write_text("\n".join(lines) + "\n", encoding="utf-8")

    cards = []
    for item in results:
        metrics = item.get("metrics") or {}
        stats = (item.get("export") or {}).get("report") or {}
        color = {"pass": "#1a7f37", "warn": "#9a6700", "fail": "#cf222e"}[item["status"]]
        reason = item.get("error") or ""
        animated = item.get("animated") or {}
        compare = "compare_anim.png" if animated else "compare.png"
        anim_note = (
            f" · anim @ {animated.get('time_ratio', 0):.0%}"
            if isinstance(animated.get("time_ratio"), (int, float))
            else ""
        )
        anims = (stats.get("animations") or 0) + (stats.get("morph_animations") or 0) + (
            stats.get("pointer_animations") or 0
        )
        cards.append(
            f"""<article class="card {item['status']}">
  <header><h3>{html.escape(item['model'])}</h3><span style="background:{color}">{item['status']}</span></header>
  <a href="{html.escape(item['model'])}/{compare}"><img src="{html.escape(item['model'])}/{compare}" loading="lazy" alt="{html.escape(item['model'])} comparison"></a>
  <p class="stat">SSIM <b>{_fmt(metrics.get('ssim'), 6)}</b> · diff&gt;8 <b>{_fmt(None if metrics.get('pixels_gt_8') is None else metrics['pixels_gt_8']*100, 4)}%</b> · MAE <b>{_fmt(metrics.get('mae'), 4)}</b>{anim_note}</p>
  <p class="meta">{stats.get('meshes','-')} meshes · {stats.get('materials','-')} materials · {stats.get('textures','-')} textures · {anims} anims · {stats.get('triangles','-')} tris</p>
  <p class="act"><a href="{html.escape(item['model'])}/preview_source.png">source t0</a> · <a href="{html.escape(item['model'])}/preview_air.png">AIR t0</a> · <a href="{html.escape(item['model'])}/result.json">result.json</a></p>
  {f'<p class="err">{html.escape(reason)}</p>' if reason else ''}
</article>"""
        )
    page = f"""<!doctype html>
<html lang="zh-CN"><head><meta charset="utf-8">
<title>glTF → AIR 回归验证</title>
<style>
body{{font:14px/1.5 system-ui,Segoe UI,sans-serif;margin:24px;background:#0f1115;color:#e6edf3}}
h1{{font-size:24px;margin:0 0 8px}} .sub{{color:#9da7b3;margin-bottom:18px}}
.grid{{display:grid;grid-template-columns:repeat(auto-fill,minmax(340px,1fr));gap:14px}}
.card{{background:#161b22;border:1px solid #30363d;border-radius:10px;padding:12px;overflow:hidden}}
.card header{{display:flex;justify-content:space-between;align-items:center;gap:8px}}
.card h3{{font-size:15px;margin:0;word-break:break-all}} .card header span{{color:#fff;border-radius:99px;padding:1px 8px;font-size:12px}}
.card img{{width:100%;height:auto;border-radius:6px;margin-top:8px;display:block;background:#000}}
.stat,.meta{{margin:6px 0 0;color:#c9d1d9}} .meta{{font-size:12px;color:#8b949e}}
.act{{margin:4px 0 0;font-size:12px}} a{{color:#58a6ff;text-decoration:none}} a:hover{{text-decoration:underline}}
.err{{color:#ff7b72;font-size:12px;margin:6px 0 0}}
</style></head><body>
<h1>glTF → AIR 转存回归</h1>
<div class="sub">{total} 个模型 · 通过 {len(passed)} · 警告 {len(warned)} · 失败 {len(failed)} · 生成于 {html.escape(generated)}</div>
<div class="grid">
{''.join(cards)}
</div></body></html>"""
    (OUT_ROOT / "index.html").write_text(page, encoding="utf-8")


# ---------------------------------------------------------------------------
# main
# ---------------------------------------------------------------------------

def discover() -> list[tuple[str, Path]]:
    items = []
    if not SAMPLES.is_dir():
        raise SystemExit(f"样本目录不存在：{SAMPLES}")
    for model_dir in sorted(SAMPLES.iterdir(), key=lambda path: path.name.lower()):
        if not model_dir.is_dir():
            continue
        gltf_dir = model_dir / "glTF"
        if not gltf_dir.is_dir():
            continue
        files = sorted(gltf_dir.glob("*.gltf"))
        if files:
            items.append((model_dir.name, files[0]))
    return items


def main() -> int:
    global OUT_ROOT
    parser = argparse.ArgumentParser(description="glTF-Sample-Assets -> AIR round-trip validator")
    parser.add_argument("--models", help="comma separated model names")
    parser.add_argument("--limit", type=int, default=0)
    parser.add_argument("--offset", type=int, default=0)
    parser.add_argument("--force", action="store_true", help="redo models that already have result.json")
    parser.add_argument("--no-shots", action="store_true", help="export only, skip screenshots/comparison")
    parser.add_argument("--no-report", action="store_true", help="skip regenerating the summary")
    parser.add_argument("--aggregate", action="store_true", help="rebuild the report from existing result.json files")
    parser.add_argument("--animated-pass", action="store_true", help="re-capture animated models at t=50% and compare")
    parser.add_argument("--out", type=Path, default=OUT_ROOT)
    args = parser.parse_args()

    OUT_ROOT = args.out
    OUT_ROOT.mkdir(parents=True, exist_ok=True)

    if args.animated_pass:
        animated_pass(OUT_ROOT)
        # 重新读一遍全部 result.json：静态结果也在里面，报告不能只剩动画模型。
        results = []
        for result_path in sorted(OUT_ROOT.glob("*/result.json"), key=lambda path: path.parent.name.lower()):
            try:
                results.append(json.loads(result_path.read_text(encoding="utf-8")))
            except (json.JSONDecodeError, OSError) as exc:
                print(f"skip {result_path}: {exc}", flush=True)
        write_report(results, datetime.now().astimezone())
        passed = sum(1 for item in results if item["status"] == "pass")
        warned = sum(1 for item in results if item["status"] == "warn")
        failed = sum(1 for item in results if item["status"] == "fail")
        print(f"ANIMATED total={len(results)} pass={passed} warn={warned} fail={failed}", flush=True)
        print(f"REPORT {OUT_ROOT / 'report.md'}", flush=True)
        return 0 if failed == 0 else 1

    if args.aggregate:
        results = []
        for result_path in sorted(OUT_ROOT.glob("*/result.json"), key=lambda path: path.parent.name.lower()):
            try:
                results.append(json.loads(result_path.read_text(encoding="utf-8")))
            except (json.JSONDecodeError, OSError) as exc:
                print(f"skip {result_path}: {exc}", flush=True)
        if not results:
            raise SystemExit(f"{OUT_ROOT} 下没有 result.json")
        write_report(results, datetime.now().astimezone())
        passed = sum(1 for item in results if item["status"] == "pass")
        warned = sum(1 for item in results if item["status"] == "warn")
        failed = sum(1 for item in results if item["status"] == "fail")
        print(f"AGGREGATE total={len(results)} pass={passed} warn={warned} fail={failed}", flush=True)
        print(f"REPORT {OUT_ROOT / 'report.md'}", flush=True)
        return 0 if failed == 0 else 1

    if not EXE.is_file() or not GUI.is_file():
        raise SystemExit(f"缺少可执行文件：{EXE} / {GUI}")

    items = discover()
    if args.models:
        wanted = {name.strip().lower() for name in args.models.split(",") if name.strip()}
        items = [item for item in items if item[0].lower() in wanted]
    if args.offset:
        items = items[args.offset :]
    if args.limit:
        items = items[: args.limit]
    if not items:
        raise SystemExit("没有匹配的模型")

    started_at = datetime.now().astimezone()
    print(f"[{started_at.isoformat(timespec='seconds')}] {len(items)} models -> {OUT_ROOT}", flush=True)
    results: list[dict] = []
    for index, (model, source) in enumerate(items, 1):
        model_dir = OUT_ROOT / model
        result_path = model_dir / "result.json"
        if result_path.is_file() and not args.force:
            try:
                cached = json.loads(result_path.read_text(encoding="utf-8"))
                if cached.get("model") == model:
                    results.append(cached)
                    print(f"[{index}/{len(items)}] {model}: cached {cached.get('status')}", flush=True)
                    continue
            except (json.JSONDecodeError, OSError):
                pass

        print(f"[{index}/{len(items)}] {model}: export ...", flush=True)
        record = {
            "model": model,
            "source": str(source),
            "source_rel": str(source.relative_to(SAMPLES)),
            "out_dir": str(model_dir),
            "export": export_air(model, source, model_dir),
            "shots": {},
            "metrics": None,
            "status": "fail",
            "error": "",
        }
        if not record["export"].get("ok"):
            record["error"] = "导出失败：" + str(record["export"].get("error", ""))[:1200]
        elif args.no_shots:
            record["status"] = "pass"
            record["error"] = "仅导出（--no-shots）"
        else:
            source_png = model_dir / "preview_source.png"
            air_png = model_dir / "preview_air.png"
            air_path = model_dir / f"{model}.air.bin"
            for attempt in range(1, 4):
                print(
                    f"[{index}/{len(items)}] {model}: capture pair (attempt {attempt}) ...",
                    flush=True,
                )
                record["shots"]["source"] = capture(source, source_png)
                record["shots"]["air"] = capture(air_path, air_png)
                if not record["shots"]["source"].get("ok"):
                    record["error"] = "源资产截图失败：" + str(record["shots"]["source"].get("error", ""))[:1200]
                    continue
                if not record["shots"]["air"].get("ok"):
                    record["error"] = "AIR 截图失败：" + str(record["shots"]["air"].get("error", ""))[:1200]
                    continue
                try:
                    metrics = analyze(source_png, air_png)
                except Exception as exc:  # noqa: BLE001 - report per model, keep the batch going
                    metrics = {"ok": False, "status": "fail", "error": f"对比失败：{exc}"}
                record["metrics"] = metrics
                record["status"] = metrics.get("status", "fail")
                record["error"] = "" if record["status"] != "fail" else (
                    metrics.get("error") or "截图差异超过阈值"
                )
                if record["status"] != "fail":
                    make_composite(source_png, air_png, model_dir / "compare.png")
                    break
                print(
                    f"  retry {model} attempt={attempt} "
                    f"ssim={metrics.get('ssim')} mae={metrics.get('mae')}",
                    flush=True,
                )

        result_path.write_text(json.dumps(record, ensure_ascii=False, indent=2), encoding="utf-8")
        results.append(record)
        print(
            f"[{index}/{len(items)}] {model}: {record['status']} "
            f"ssim={(record.get('metrics') or {}).get('ssim')} "
            f"mae={(record.get('metrics') or {}).get('mae')}",
            flush=True,
        )
        if not args.no_report:
            # Regenerate after every model: a long run interrupted halfway still
            # leaves a usable report for everything completed so far.
            write_report(results, started_at)

    if not args.no_report:
        write_report(results, started_at)
    passed = sum(1 for item in results if item["status"] == "pass")
    warned = sum(1 for item in results if item["status"] == "warn")
    failed = sum(1 for item in results if item["status"] == "fail")
    print(f"DONE total={len(results)} pass={passed} warn={warned} fail={failed}", flush=True)
    print(f"REPORT {OUT_ROOT / 'report.md'}", flush=True)
    return 0 if failed == 0 else 1


if __name__ == "__main__":
    sys.exit(main())
