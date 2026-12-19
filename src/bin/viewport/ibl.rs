//! 轻量 IBL：程序化 HDR 环境 → 漫反射辐照度、GGX 预过滤高光、BRDF LUT。
//!
//! 参考 glTF Sample Renderer 的 split-sum 方案，但环境图在启动时用程序化
//! 摄影棚生成，避免给单文件 exe 再塞一张大 HDR。算法都在 CPU 上一次性算好：
//! - diffuse：余弦加权半球积分，预除 π；
//! - specular：GGX 重要性采样，5 级 roughness；
//! - BRDF LUT：64×64，x=NdotV、y=roughness。

use std::f32::consts::TAU;

use glam::Vec3;
use half::f16;

pub struct Ibl {
    pub diffuse: wgpu::Texture,
    pub diffuse_view: wgpu::TextureView,
    pub specular: wgpu::Texture,
    pub specular_view: wgpu::TextureView,
    pub brdf: wgpu::Texture,
    pub brdf_view: wgpu::TextureView,
    pub sampler: wgpu::Sampler,
}

const FACE_ENV: usize = 128;
const FACE_DIFFUSE: usize = 16;
const SPEC_LEVELS: usize = 5;
const SPEC_BASE: usize = 64;
const FACE_BRDF: usize = 64;
const DIFFUSE_SAMPLES: usize = 256;
const SPEC_SAMPLES: usize = 128;
const BRDF_SAMPLES: usize = 256;

pub fn create(device: &wgpu::Device, queue: &wgpu::Queue) -> Ibl {
    let env = EnvMap::procedural();
    let diffuse_levels = vec![EnvMap {
        size: FACE_DIFFUSE,
        faces: std::array::from_fn(|face| {
            let mut pixels = Vec::with_capacity(FACE_DIFFUSE * FACE_DIFFUSE);
            for y in 0..FACE_DIFFUSE {
                for x in 0..FACE_DIFFUSE {
                    let dir = face_dir(face, x, y, FACE_DIFFUSE).normalize();
                    pixels.push(irradiance(&env, dir, DIFFUSE_SAMPLES));
                }
            }
            pixels
        }),
    }];
    let mut specular_levels = Vec::with_capacity(SPEC_LEVELS);
    for level in 0..SPEC_LEVELS {
        let size = (SPEC_BASE >> level).max(1);
        let roughness = level as f32 / (SPEC_LEVELS - 1) as f32;
        specular_levels.push(EnvMap {
            size,
            faces: std::array::from_fn(|face| {
                let mut pixels = Vec::with_capacity(size * size);
                for y in 0..size {
                    for x in 0..size {
                        let n = face_dir(face, x, y, size).normalize();
                        pixels.push(prefilter(&env, n, roughness, SPEC_SAMPLES));
                    }
                }
                pixels
            }),
        });
    }

    let diffuse = upload_cube(
        device,
        queue,
        "asset3d-viewport-ibl-diffuse",
        &diffuse_levels,
    );
    let specular = upload_cube(
        device,
        queue,
        "asset3d-viewport-ibl-specular",
        &specular_levels,
    );
    let brdf = upload_brdf(device, queue);
    let sampler = device.create_sampler(&wgpu::SamplerDescriptor {
        label: Some("asset3d-viewport-ibl-sampler"),
        address_mode_u: wgpu::AddressMode::ClampToEdge,
        address_mode_v: wgpu::AddressMode::ClampToEdge,
        address_mode_w: wgpu::AddressMode::ClampToEdge,
        mag_filter: wgpu::FilterMode::Linear,
        min_filter: wgpu::FilterMode::Linear,
        mipmap_filter: wgpu::FilterMode::Linear,
        ..Default::default()
    });
    let diffuse_view = diffuse.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        ..Default::default()
    });
    let specular_view = specular.create_view(&wgpu::TextureViewDescriptor {
        dimension: Some(wgpu::TextureViewDimension::Cube),
        ..Default::default()
    });
    let brdf_view = brdf.create_view(&wgpu::TextureViewDescriptor::default());
    Ibl {
        diffuse,
        diffuse_view,
        specular,
        specular_view,
        brdf,
        brdf_view,
        sampler,
    }
}

struct EnvMap {
    size: usize,
    faces: [Vec<Vec3>; 6],
}

impl EnvMap {
    fn procedural() -> Self {
        Self {
            size: FACE_ENV,
            faces: std::array::from_fn(|face| {
                let mut pixels = Vec::with_capacity(FACE_ENV * FACE_ENV);
                for y in 0..FACE_ENV {
                    for x in 0..FACE_ENV {
                        pixels.push(studio(face_dir(face, x, y, FACE_ENV).normalize()));
                    }
                }
                pixels
            }),
        }
    }

    fn sample(&self, dir: Vec3) -> Vec3 {
        let (face, s, t) = cube_coords(dir);
        let size = self.size;
        let u = ((s * 0.5 + 0.5) * size as f32 - 0.5).clamp(0.0, size as f32 - 1.0);
        let v = ((t * 0.5 + 0.5) * size as f32 - 0.5).clamp(0.0, size as f32 - 1.0);
        let x0 = u.floor() as usize;
        let y0 = v.floor() as usize;
        let x1 = (x0 + 1).min(size - 1);
        let y1 = (y0 + 1).min(size - 1);
        let tx = u - x0 as f32;
        let ty = v - y0 as f32;
        let p = |x: usize, y: usize| self.faces[face][y * size + x];
        (p(x0, y0) * (1.0 - tx) + p(x1, y0) * tx) * (1.0 - ty)
            + (p(x0, y1) * (1.0 - tx) + p(x1, y1) * tx) * ty
    }
}

fn upload_cube(
    device: &wgpu::Device,
    queue: &wgpu::Queue,
    label: &str,
    levels: &[EnvMap],
) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some(label),
        size: wgpu::Extent3d {
            width: levels[0].size as u32,
            height: levels[0].size as u32,
            depth_or_array_layers: 6,
        },
        mip_level_count: levels.len() as u32,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba16Float,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    for (level, map) in levels.iter().enumerate() {
        for face in 0..6 {
            let mut halfs: Vec<u16> = Vec::with_capacity(map.size * map.size * 4);
            for color in &map.faces[face] {
                halfs.push(f16::from_f32(color.x).to_bits());
                halfs.push(f16::from_f32(color.y).to_bits());
                halfs.push(f16::from_f32(color.z).to_bits());
                halfs.push(f16::from_f32(1.0).to_bits());
            }
            queue.write_texture(
                wgpu::ImageCopyTexture {
                    texture: &texture,
                    mip_level: level as u32,
                    origin: wgpu::Origin3d {
                        x: 0,
                        y: 0,
                        z: face as u32,
                    },
                    aspect: wgpu::TextureAspect::All,
                },
                bytemuck::cast_slice(&halfs),
                wgpu::ImageDataLayout {
                    offset: 0,
                    bytes_per_row: Some(map.size as u32 * 4 * 2),
                    rows_per_image: Some(map.size as u32),
                },
                wgpu::Extent3d {
                    width: map.size as u32,
                    height: map.size as u32,
                    depth_or_array_layers: 1,
                },
            );
        }
    }
    texture
}

fn upload_brdf(device: &wgpu::Device, queue: &wgpu::Queue) -> wgpu::Texture {
    let texture = device.create_texture(&wgpu::TextureDescriptor {
        label: Some("asset3d-viewport-ibl-brdf"),
        size: wgpu::Extent3d {
            width: FACE_BRDF as u32,
            height: FACE_BRDF as u32,
            depth_or_array_layers: 1,
        },
        mip_level_count: 1,
        sample_count: 1,
        dimension: wgpu::TextureDimension::D2,
        format: wgpu::TextureFormat::Rgba8Unorm,
        usage: wgpu::TextureUsages::TEXTURE_BINDING | wgpu::TextureUsages::COPY_DST,
        view_formats: &[],
    });
    let mut pixels = vec![0u8; FACE_BRDF * FACE_BRDF * 4];
    for y in 0..FACE_BRDF {
        for x in 0..FACE_BRDF {
            let ndv = (x as f32 + 0.5) / FACE_BRDF as f32;
            let roughness = (y as f32 + 0.5) / FACE_BRDF as f32;
            let (scale, bias) = integrate_brdf(ndv, roughness);
            let dst = (y * FACE_BRDF + x) * 4;
            pixels[dst] = (scale.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[dst + 1] = (bias.clamp(0.0, 1.0) * 255.0).round() as u8;
            pixels[dst + 3] = 255;
        }
    }
    queue.write_texture(
        texture.as_image_copy(),
        &pixels,
        wgpu::ImageDataLayout {
            offset: 0,
            bytes_per_row: Some(FACE_BRDF as u32 * 4),
            rows_per_image: Some(FACE_BRDF as u32),
        },
        wgpu::Extent3d {
            width: FACE_BRDF as u32,
            height: FACE_BRDF as u32,
            depth_or_array_layers: 1,
        },
    );
    texture
}

fn studio(dir: Vec3) -> Vec3 {
    let up = dir.y * 0.5 + 0.5;
    let ground = Vec3::new(0.12, 0.105, 0.09);
    let sky = Vec3::new(0.32, 0.38, 0.48);
    let horizon = Vec3::new(0.62, 0.66, 0.72);
    let base = if up < 0.5 {
        ground.lerp(horizon, (up * 2.0).clamp(0.0, 1.0).powf(0.6))
    } else {
        horizon.lerp(sky, ((up - 0.5) * 2.0).clamp(0.0, 1.0).powf(0.8))
    };
    // 摄影棚主柔光箱 + 冷色填充，给金属/粗糙材质可读的方向性。
    let key = Vec3::new(0.45, 0.82, 0.35).normalize();
    let key_lobe = dir.dot(key).max(0.0).powf(60.0) * Vec3::new(5.0, 4.8, 4.4);
    let fill = Vec3::new(0.15, 0.22, 0.34)
        * dir.dot(Vec3::new(-0.65, 0.35, -0.55).normalize()).max(0.0).powf(18.0)
        * 1.4;
    base + key_lobe + fill
}

fn irradiance(env: &EnvMap, normal: Vec3, samples: usize) -> Vec3 {
    let (tangent, bitangent) = basis(normal);
    let mut sum = Vec3::ZERO;
    for i in 0..samples {
        let (xi, yi) = hammersley(i, samples);
        let r = xi.sqrt();
        let phi = TAU * yi;
        let local = Vec3::new(r * phi.cos(), r * phi.sin(), (1.0 - xi).max(0.0).sqrt());
        let dir = (tangent * local.x + bitangent * local.y + normal * local.z).normalize();
        sum += env.sample(dir);
    }
    sum / samples as f32
}

fn prefilter(env: &EnvMap, normal: Vec3, roughness: f32, samples: usize) -> Vec3 {
    if roughness <= 1e-4 {
        return env.sample(normal);
    }
    let view = normal;
    let alpha = roughness * roughness;
    let (tangent, bitangent) = basis(normal);
    let mut sum = Vec3::ZERO;
    let mut weight = 0.0;
    for i in 0..samples {
        let (xi, yi) = hammersley(i, samples);
        let h_local = sample_ggx(xi, yi, alpha);
        let half = (tangent * h_local.x + bitangent * h_local.y + normal * h_local.z).normalize();
        let light = (2.0 * view.dot(half) * half - view).normalize();
        let ndl = light.dot(normal).max(0.0);
        if ndl > 0.0 {
            sum += env.sample(light) * ndl;
            weight += ndl;
        }
    }
    if weight > 0.0 {
        sum / weight
    } else {
        env.sample(normal)
    }
}

fn integrate_brdf(ndv: f32, roughness: f32) -> (f32, f32) {
    let ndv = ndv.clamp(1e-4, 1.0);
    let roughness = roughness.clamp(0.0, 1.0);
    let alpha = roughness * roughness;
    let view = Vec3::new((1.0 - ndv * ndv).max(0.0).sqrt(), 0.0, ndv);
    let normal = Vec3::new(0.0, 0.0, 1.0);
    let (tangent, bitangent) = basis(normal);
    let mut scale = 0.0;
    let mut bias = 0.0;
    for i in 0..BRDF_SAMPLES {
        let (xi, yi) = hammersley(i, BRDF_SAMPLES);
        let h_local = sample_ggx(xi, yi, alpha);
        let half = (tangent * h_local.x + bitangent * h_local.y + normal * h_local.z).normalize();
        let light = (2.0 * view.dot(half) * half - view).normalize();
        let ndl = light.dot(normal).max(0.0);
        if ndl <= 0.0 {
            continue;
        }
        let ndh = normal.dot(half).max(0.0);
        let vdh = view.dot(half).max(0.0);
        let g = g_schlick(ndl, roughness) * g_schlick(ndv, roughness);
        let visibility = g * vdh / (ndh * ndv).max(1e-5);
        let fresnel = (1.0 - vdh).powi(5);
        scale += (1.0 - fresnel) * visibility;
        bias += fresnel * visibility;
    }
    (scale / BRDF_SAMPLES as f32, bias / BRDF_SAMPLES as f32)
}

fn g_schlick(ndv: f32, roughness: f32) -> f32 {
    let k = (roughness + 1.0) * (roughness + 1.0) / 8.0;
    ndv / (ndv * (1.0 - k) + k).max(1e-5)
}

fn sample_ggx(xi: f32, yi: f32, alpha: f32) -> Vec3 {
    let phi = TAU * yi;
    let cos_theta = ((1.0 - xi) / (1.0 + (alpha * alpha - 1.0) * xi)).max(0.0).sqrt();
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    Vec3::new(sin_theta * phi.cos(), sin_theta * phi.sin(), cos_theta)
}

fn hammersley(index: usize, count: usize) -> (f32, f32) {
    (index as f32 / count as f32, radical_inverse(index as u32))
}

fn radical_inverse(mut bits: u32) -> f32 {
    bits = (bits << 16) | (bits >> 16);
    bits = ((bits & 0x5555_5555) << 1) | ((bits & 0xAAAA_AAAA) >> 1);
    bits = ((bits & 0x3333_3333) << 2) | ((bits & 0xCCCC_CCCC) >> 2);
    bits = ((bits & 0x0F0F_0F0F) << 4) | ((bits & 0xF0F0_F0F0) >> 4);
    bits = ((bits & 0x00FF_00FF) << 8) | ((bits & 0xFF00_FF00) >> 8);
    bits as f32 * 2.3283064365386963e-10
}

fn basis(n: Vec3) -> (Vec3, Vec3) {
    let up = if n.z.abs() < 0.999 {
        Vec3::Z
    } else {
        Vec3::X
    };
    let tangent = up.cross(n).normalize_or_zero();
    let bitangent = n.cross(tangent);
    (tangent, bitangent)
}

fn face_dir(face: usize, x: usize, y: usize, size: usize) -> Vec3 {
    let s = (x as f32 + 0.5) / size as f32 * 2.0 - 1.0;
    let t = (y as f32 + 0.5) / size as f32 * 2.0 - 1.0;
    match face {
        0 => Vec3::new(1.0, -t, -s),
        1 => Vec3::new(-1.0, -t, s),
        2 => Vec3::new(s, 1.0, t),
        3 => Vec3::new(s, -1.0, -t),
        4 => Vec3::new(s, -t, 1.0),
        _ => Vec3::new(-s, -t, -1.0),
    }
}

fn cube_coords(dir: Vec3) -> (usize, f32, f32) {
    let abs = dir.abs();
    if abs.x >= abs.y && abs.x >= abs.z {
        if dir.x > 0.0 {
            (0, -dir.z / dir.x, -dir.y / dir.x)
        } else {
            (1, dir.z / -dir.x, -dir.y / -dir.x)
        }
    } else if abs.y >= abs.z {
        if dir.y > 0.0 {
            (2, dir.x / dir.y, dir.z / dir.y)
        } else {
            (3, dir.x / -dir.y, -dir.z / -dir.y)
        }
    } else if dir.z > 0.0 {
        (4, dir.x / dir.z, -dir.y / dir.z)
    } else {
        (5, -dir.x / -dir.z, -dir.y / -dir.z)
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cube_faces_round_trip() {
        for face in 0..6 {
            for (x, y) in [(0, 0), (FACE_ENV / 2, FACE_ENV / 2), (FACE_ENV - 1, FACE_ENV - 1)] {
                let dir = face_dir(face, x, y, FACE_ENV).normalize();
                assert_eq!(cube_coords(dir).0, face);
            }
        }
    }

    #[test]
    fn brdf_lut_is_bounded_and_nontrivial() {
        let (scale, bias) = integrate_brdf(0.5, 0.5);
        assert!(scale.is_finite() && bias.is_finite());
        assert!((0.0..=1.0).contains(&scale) && (0.0..=1.0).contains(&bias));
        assert!(scale > 0.0 || bias > 0.0);
    }
}
