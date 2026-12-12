//! 离线路径追踪参考渲染器。
//!
//! 用法：
//!   asset3d-pathtrace <asset> --out <png> [--samples 64] [--bounces 16]
//!                       [--width 512] [--height 512] [--seed 1]
//!
//! 该工具不打开窗口、不依赖 GPU；适合给 `KHR_materials_scatter` 生成
//! 可对照的 BSSRDF 参考图。

use std::path::PathBuf;

use asset3d_core::pathtrace::{render_file, RenderOptions};

fn main() {
    let mut asset: Option<PathBuf> = None;
    let mut out: Option<PathBuf> = None;
    let mut options = RenderOptions::default();
    let args: Vec<String> = std::env::args().skip(1).collect();
    let mut index = 0;
    while index < args.len() {
        match args[index].as_str() {
            "--out" => {
                index += 1;
                out = args.get(index).map(PathBuf::from);
            }
            "--samples" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.samples = value.parse().unwrap_or(options.samples);
                }
            }
            "--bounces" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.bounces = value.parse().unwrap_or(options.bounces);
                }
            }
            "--width" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.width = value.parse().unwrap_or(options.width);
                }
            }
            "--height" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.height = value.parse().unwrap_or(options.height);
                }
            }
            "--seed" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.seed = value.parse().unwrap_or(options.seed);
                }
            }
            "--density" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.density = value.parse().unwrap_or(options.density);
                }
            }
            "--env" => {
                index += 1;
                options.env = args.get(index).map(std::path::PathBuf::from);
            }
            "--env-intensity" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.env_intensity = value.parse().unwrap_or(options.env_intensity);
                }
            }
            "--no-denoise" => {
                options.denoise = false;
            }
            "--no-adaptive" => {
                options.adaptive = false;
            }
            "--threshold" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.adaptive_threshold =
                        value.parse().unwrap_or(options.adaptive_threshold);
                }
            }
            "--voxel-res" => {
                index += 1;
                if let Some(value) = args.get(index) {
                    options.voxel_resolution = value.parse().unwrap_or(options.voxel_resolution);
                }
            }
            value if !value.starts_with("--") && asset.is_none() => {
                asset = Some(PathBuf::from(value));
            }
            other => {
                eprintln!("asset3d-pathtrace: 未知参数 `{other}`");
                print_usage();
                std::process::exit(2);
            }
        }
        index += 1;
    }
    let Some(asset) = asset else {
        print_usage();
        std::process::exit(2);
    };
    let out = out.unwrap_or_else(|| {
        let stem = asset
            .file_stem()
            .and_then(|value| value.to_str())
            .unwrap_or("pathtrace");
        asset.with_file_name(format!("{stem}.pathtrace.png"))
    });
    eprintln!(
        "path-trace: {}x{} / {} spp / {} bounces / density {:.2} / voxel {} / adaptive {} / denoise {}",
        options.width,
        options.height,
        options.samples,
        options.bounces,
        options.density,
        options.voxel_resolution,
        options.adaptive,
        options.denoise
    );
    if let Some(env) = &options.env {
        eprintln!("path-trace: HDR 环境 {}", env.display());
    }
    match render_file(&asset, &out, &options) {
        Ok(report) => eprintln!(
            "path-trace → {}（{} 三角形，{}s）",
            report.path, report.triangles, report.seconds
        ),
        Err(error) => {
            eprintln!("path-trace 失败：{error}");
            std::process::exit(1);
        }
    }
}

fn print_usage() {
    eprintln!(
        "用法：asset3d-pathtrace <asset> --out <png|exr> [--samples N] [--bounces N] [--width N] [--height N] [--seed N] [--density 0..1] [--voxel-res N] [--threshold N] [--no-adaptive] [--env env.hdr] [--env-intensity N] [--no-denoise]"
    );
}
