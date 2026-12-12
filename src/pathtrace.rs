//! 离线 CPU 路径追踪：为散射/体积材质生成参考图。
//!
//! 这不是实时视口：它用 BVH + 蒙特卡洛采样，在闭合体积内按自由程行走，
//! 用 Henyey-Greenstein 相函数、Fresnel 边界和 Beer-Lambert 吸收求解 BSSRDF。
//! 目标是给 `KHR_materials_scatter` / `KHR_materials_volume` 一个可对比的
//! 离线参考，而不是替代实时预览。

use std::path::Path;
use std::time::Instant;

use glam::{Mat4, Vec2, Vec3};

use crate::air::{AirDoc, AirMaterialExtension};

pub struct RenderOptions {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub bounces: u32,
    pub seed: u64,
    /// 异质密度场强度（0 = 均匀介质，1 = 强对比）。
    pub density: f32,
    pub denoise: bool,
    pub env: Option<std::path::PathBuf>,
    pub env_intensity: f32,
    pub adaptive: bool,
    pub adaptive_threshold: f32,
    pub voxel_resolution: u32,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: 512,
            height: 512,
            samples: 64,
            bounces: 16,
            seed: 0x5EED_1234,
            density: 0.45,
            denoise: true,
            env: None,
            env_intensity: 1.0,
            adaptive: true,
            adaptive_threshold: 0.02,
            voxel_resolution: 48,
        }
    }
}

pub struct RenderReport {
    pub path: String,
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub triangles: usize,
    pub seconds: f32,
}

#[derive(Clone, Copy)]
struct Ray {
    origin: Vec3,
    dir: Vec3,
}

#[derive(Clone, Copy)]
struct Aabb {
    min: Vec3,
    max: Vec3,
}

impl Aabb {
    fn empty() -> Self {
        Self {
            min: Vec3::splat(f32::INFINITY),
            max: Vec3::splat(f32::NEG_INFINITY),
        }
    }

    fn grow(&mut self, p: Vec3) {
        self.min = self.min.min(p);
        self.max = self.max.max(p);
    }

    fn union(&mut self, other: &Aabb) {
        self.min = self.min.min(other.min);
        self.max = self.max.max(other.max);
    }

    fn hit(&self, ray: &Ray, mut tmin: f32, mut tmax: f32) -> bool {
        for axis in 0..3 {
            let d = ray.dir[axis];
            if d.abs() < 1e-12 {
                if ray.origin[axis] < self.min[axis] || ray.origin[axis] > self.max[axis] {
                    return false;
                }
                continue;
            }
            let inv = 1.0 / d;
            let mut t0 = (self.min[axis] - ray.origin[axis]) * inv;
            let mut t1 = (self.max[axis] - ray.origin[axis]) * inv;
            if t0 > t1 {
                std::mem::swap(&mut t0, &mut t1);
            }
            tmin = tmin.max(t0);
            tmax = tmax.min(t1);
            if tmax < tmin {
                return false;
            }
        }
        true
    }
}

#[derive(Clone)]
struct Triangle {
    p: [Vec3; 3],
    n: [Vec3; 3],
    uv: [Vec2; 3],
    material: usize,
}

#[derive(Clone, Copy, Default)]
struct BvhNode {
    min: Vec3,
    max: Vec3,
    left: u32,
    right: u32,
    start: u32,
    count: u32,
}

impl BvhNode {
    fn bounds(&self) -> Aabb {
        Aabb {
            min: self.min,
            max: self.max,
        }
    }
}

#[derive(Clone)]
struct Texture {
    width: u32,
    height: u32,
    /// 线性 RGB + 原始 alpha（baseColor 已从 sRGB 转线性）。
    pixels: Vec<[f32; 4]>,
}

impl Texture {
    fn sample(&self, uv: Vec2) -> [f32; 4] {
        if self.width == 0 || self.height == 0 {
            return [1.0, 1.0, 1.0, 1.0];
        }
        let u = uv.x - uv.x.floor();
        let v = uv.y - uv.y.floor();
        let x = u * self.width as f32 - 0.5;
        let y = v * self.height as f32 - 0.5;
        let x0 = x.floor() as i32;
        let y0 = y.floor() as i32;
        let fx = x - x0 as f32;
        let fy = y - y0 as f32;
        let w = self.width as i32;
        let h = self.height as i32;
        let at = |x: i32, y: i32| {
            let px = x.rem_euclid(w) as usize;
            let py = y.rem_euclid(h) as usize;
            self.pixels[py * self.width as usize + px]
        };
        let c00 = at(x0, y0);
        let c10 = at(x0 + 1, y0);
        let c01 = at(x0, y0 + 1);
        let c11 = at(x0 + 1, y0 + 1);
        let mut out = [0.0; 4];
        for channel in 0..4 {
            let top = c00[channel] * (1.0 - fx) + c10[channel] * fx;
            let bottom = c01[channel] * (1.0 - fx) + c11[channel] * fx;
            out[channel] = top * (1.0 - fy) + bottom * fy;
        }
        out
    }
}

fn decode_textures(doc: &AirDoc) -> Vec<Option<Texture>> {
    use base64::Engine as _;
    doc.textures
        .iter()
        .map(|texture| {
            let data = texture.data_base64.as_ref()?;
            let bytes = base64::engine::general_purpose::STANDARD
                .decode(data)
                .ok()?;
            let image = image::load_from_memory(&bytes).ok()?.to_rgba8();
            let width = image.width();
            let height = image.height();
            let mut pixels = Vec::with_capacity((width * height) as usize);
            for pixel in image.pixels() {
                pixels.push([
                    srgb_to_linear(pixel[0] as f32 / 255.0),
                    srgb_to_linear(pixel[1] as f32 / 255.0),
                    srgb_to_linear(pixel[2] as f32 / 255.0),
                    pixel[3] as f32 / 255.0,
                ]);
            }
            Some(Texture {
                width,
                height,
                pixels,
            })
        })
        .collect()
}

fn srgb_to_linear(value: f32) -> f32 {
    if value <= 0.04045 {
        value / 12.92
    } else {
        ((value + 0.055) / 1.055).powf(2.4)
    }
}

struct Environment {
    width: u32,
    height: u32,
    pixels: Vec<Vec3>,
    cdf: Vec<f32>,
    total: f32,
    intensity: f32,
}

impl Environment {
    fn load(path: &Path, intensity: f32) -> Result<Self, String> {
        let image = image::open(path)
            .map_err(|error| format!("读取 HDR 环境贴图 {} 失败：{error}", path.display()))?
            .to_rgb32f();
        let (width, height) = image.dimensions();
        let mut pixels = Vec::with_capacity((width * height) as usize);
        let mut cdf = Vec::with_capacity((width * height) as usize);
        let mut total = 0.0;
        for y in 0..height {
            let theta = (y as f32 + 0.5) / height as f32 * std::f32::consts::PI;
            let weight = theta.sin().max(0.0);
            for x in 0..width {
                let pixel = image.get_pixel(x, y);
                let value = Vec3::new(pixel[0], pixel[1], pixel[2]);
                pixels.push(value);
                total += value.dot(Vec3::new(0.2126, 0.7152, 0.0722)) * weight;
                cdf.push(total);
            }
        }
        Ok(Self {
            width,
            height,
            pixels,
            cdf,
            total: total.max(1e-6),
            intensity,
        })
    }

    fn radiance(&self, dir: Vec3) -> Vec3 {
        let u = dir.x.atan2(dir.z) / std::f32::consts::TAU + 0.5;
        let v = dir.y.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;
        let x = (u * self.width as f32) as i32;
        let y = (v * self.height as f32) as i32;
        let x = x.rem_euclid(self.width as i32) as usize;
        let y = y.clamp(0, self.height as i32 - 1) as usize;
        self.pixels[y * self.width as usize + x] * self.intensity
    }

    fn pdf(&self, dir: Vec3) -> f32 {
        let u = dir.x.atan2(dir.z) / std::f32::consts::TAU + 0.5;
        let v = dir.y.clamp(-1.0, 1.0).acos() / std::f32::consts::PI;
        let x = ((u * self.width as f32) as i32).rem_euclid(self.width as i32) as usize;
        let y = (v * self.height as f32).clamp(0.0, self.height as f32 - 1.0) as usize;
        let pixel = self.pixels[y * self.width as usize + x];
        let luminance = pixel.dot(Vec3::new(0.2126, 0.7152, 0.0722));
        let pixel_pdf = (luminance / self.total).max(1e-8);
        let theta = (v * std::f32::consts::PI).max(1e-4);
        let solid_angle = (std::f32::consts::TAU / self.width as f32)
            * (std::f32::consts::PI / self.height as f32)
            * theta.sin().max(1e-4);
        pixel_pdf / solid_angle
    }

    /// 按亮度 CDF 采样方向；返回（方向、辐射、立体角 pdf）。
    fn sample(&self, rng: &mut Rng) -> (Vec3, Vec3, f32) {
        let target = rng.f32() * self.total;
        let index = self
            .cdf
            .partition_point(|value| *value < target)
            .min(self.cdf.len() - 1);
        let x = index % self.width as usize;
        let y = index / self.width as usize;
        let u = (x as f32 + rng.f32()) / self.width as f32;
        let v = (y as f32 + rng.f32()) / self.height as f32;
        let phi = u * std::f32::consts::TAU;
        let theta = v * std::f32::consts::PI;
        let dir = Vec3::new(theta.sin() * phi.sin(), theta.cos(), theta.sin() * phi.cos());
        let radiance = self.pixels[index] * self.intensity;
        let luminance = radiance.dot(Vec3::new(0.2126, 0.7152, 0.0722));
        let pixel_pdf = (luminance / self.total).max(1e-8);
        let solid_angle = (std::f32::consts::TAU / self.width as f32)
            * (std::f32::consts::PI / self.height as f32)
            * theta.sin().max(1e-4);
        (dir, radiance, pixel_pdf / solid_angle)
    }
}

#[derive(Clone)]
struct TraceMaterial {
    base: Vec3,
    base_texture: Option<usize>,
    occlusion_texture: Option<usize>,
    thickness_texture: Option<usize>,
    roughness: f32,
    metallic: f32,
    emissive: Vec3,
    volume: bool,
    scatter: Vec3,
    sigma_t: f32,
    g: f32,
    ior: f32,
    dispersion: f32,
}

impl TraceMaterial {
    fn opaque(base: Vec3, roughness: f32, metallic: f32, emissive: Vec3) -> Self {
        Self {
            base,
            base_texture: None,
            occlusion_texture: None,
            thickness_texture: None,
            roughness,
            metallic,
            emissive,
            volume: false,
            scatter: Vec3::ZERO,
            sigma_t: 0.0,
            g: 0.0,
            ior: 1.5,
            dispersion: 0.0,
        }
    }
}

/// 预计算的三维密度场：构建期填充一次，路径追踪时三线性插值。
/// 这不是逐路径噪声；场本身可以来自程序噪声、扫掠体素或外部密度数据。
struct VoxelField {
    dims: [usize; 3],
    min: Vec3,
    max: Vec3,
    data: Vec<f32>,
}

impl VoxelField {
    fn generate(bounds_min: Vec3, bounds_max: Vec3, resolution: u32, seed: u64) -> Self {
        let resolution = resolution.clamp(8, 128) as usize;
        let dims = [resolution, resolution, resolution];
        let min = bounds_min - Vec3::splat(0.01);
        let max = bounds_max + Vec3::splat(0.01);
        let extent = (max - min).max(Vec3::splat(1e-4));
        let mut data = Vec::with_capacity(dims[0] * dims[1] * dims[2]);
        for z in 0..dims[2] {
            for y in 0..dims[1] {
                for x in 0..dims[0] {
                    let p = Vec3::new(
                        x as f32 / (dims[0] - 1) as f32,
                        y as f32 / (dims[1] - 1) as f32,
                        z as f32 / (dims[2] - 1) as f32,
                    );
                    // 多倍频 + 低频团块，模拟骨松质/磨砂玻璃的不均匀密度。
                    let n = density_noise(p * Vec3::new(9.0, 9.0, 9.0) + Vec3::splat(seed as f32 * 0.001));
                    let coarse = density_noise(p * Vec3::new(2.5, 2.5, 2.5));
                    data.push((n * 0.65 + coarse * 0.35).clamp(0.0, 1.0));
                }
            }
        }
        let _ = extent;
        Self {
            dims,
            min,
            max,
            data,
        }
    }

    fn sample(&self, p: Vec3) -> f32 {
        let local = (p - self.min) / (self.max - self.min).max(Vec3::splat(1e-6));
        if local.x < 0.0 || local.y < 0.0 || local.z < 0.0
            || local.x > 1.0 || local.y > 1.0 || local.z > 1.0
        {
            return 0.5;
        }
        let coord = local
            * Vec3::new(
                (self.dims[0] - 1) as f32,
                (self.dims[1] - 1) as f32,
                (self.dims[2] - 1) as f32,
            );
        let x0 = coord.x.floor() as usize;
        let y0 = coord.y.floor() as usize;
        let z0 = coord.z.floor() as usize;
        let x1 = (x0 + 1).min(self.dims[0] - 1);
        let y1 = (y0 + 1).min(self.dims[1] - 1);
        let z1 = (z0 + 1).min(self.dims[2] - 1);
        let fx = coord.x - x0 as f32;
        let fy = coord.y - y0 as f32;
        let fz = coord.z - z0 as f32;
        let at = |x: usize, y: usize, z: usize| {
            self.data[(z * self.dims[1] + y) * self.dims[0] + x]
        };
        let c00 = at(x0, y0, z0) * (1.0 - fx) + at(x1, y0, z0) * fx;
        let c10 = at(x0, y1, z0) * (1.0 - fx) + at(x1, y1, z0) * fx;
        let c01 = at(x0, y0, z1) * (1.0 - fx) + at(x1, y0, z1) * fx;
        let c11 = at(x0, y1, z1) * (1.0 - fx) + at(x1, y1, z1) * fx;
        let c0 = c00 * (1.0 - fy) + c10 * fy;
        let c1 = c01 * (1.0 - fy) + c11 * fy;
        c0 * (1.0 - fz) + c1 * fz
    }
}

struct Scene {
    triangles: Vec<Triangle>,
    nodes: Vec<BvhNode>,
    order: Vec<u32>,
    materials: Vec<TraceMaterial>,
    textures: Vec<Option<Texture>>,
    voxel: VoxelField,
    min: Vec3,
    max: Vec3,
}

#[derive(Clone, Copy)]
struct Hit {
    t: f32,
    p: Vec3,
    n: Vec3,
    uv: Vec2,
    material: usize,
    front: bool,
}

impl Scene {
    fn hit(&self, ray: &Ray, tmin: f32, tmax: f32) -> Option<Hit> {
        let mut stack = [0u32; 96];
        let mut sp = 0usize;
        stack[sp] = 0;
        sp += 1;
        let mut best = tmax;
        let mut result = None;

        while sp > 0 {
            sp -= 1;
            let node = &self.nodes[stack[sp] as usize];
            if !node.bounds().hit(ray, tmin, best) {
                continue;
            }
            if node.count > 0 {
                for &index in self.order[node.start as usize..(node.start + node.count) as usize].iter()
                {
                    let tri = &self.triangles[index as usize];
                    if let Some((t, u, v)) = intersect_triangle(ray, tri, tmin, best) {
                        best = t;
                        let n = if tri.n[0].length_squared() > 0.0 {
                            (tri.n[0] * (1.0 - u - v) + tri.n[1] * u + tri.n[2] * v).normalize()
                        } else {
                            (tri.p[1] - tri.p[0]).cross(tri.p[2] - tri.p[0]).normalize()
                        };
                        result = Some(Hit {
                            t,
                            p: ray.origin + ray.dir * t,
                            n,
                            uv: tri.uv[0] * (1.0 - u - v) + tri.uv[1] * u + tri.uv[2] * v,
                            material: tri.material,
                            front: ray.dir.dot(n) < 0.0,
                        });
                    }
                }
            } else if sp + 2 < stack.len() {
                stack[sp] = node.left;
                sp += 1;
                stack[sp] = node.right;
                sp += 1;
            }
        }
        result
    }

    fn occluded(&self, ray: &Ray, tmin: f32, tmax: f32) -> bool {
        self.hit(ray, tmin, tmax).is_some()
    }
}

fn intersect_triangle(ray: &Ray, tri: &Triangle, tmin: f32, tmax: f32) -> Option<(f32, f32, f32)> {
    let e1 = tri.p[1] - tri.p[0];
    let e2 = tri.p[2] - tri.p[0];
    let p = ray.dir.cross(e2);
    let det = e1.dot(p);
    if det.abs() < 1e-10 {
        return None;
    }
    let inv = 1.0 / det;
    let tv = ray.origin - tri.p[0];
    let u = tv.dot(p) * inv;
    if !(0.0..=1.0).contains(&u) {
        return None;
    }
    let q = tv.cross(e1);
    let v = ray.dir.dot(q) * inv;
    if v < 0.0 || u + v > 1.0 {
        return None;
    }
    let t = e2.dot(q) * inv;
    if t > tmin && t < tmax {
        Some((t, u, v))
    } else {
        None
    }
}

fn node_world(index: usize, doc: &AirDoc, cache: &mut Vec<Option<Mat4>>) -> Mat4 {
    if let Some(matrix) = cache[index] {
        return matrix;
    }
    let node = &doc.nodes[index];
    let local = Mat4::from_scale_rotation_translation(
        Vec3::from_array(node.scale),
        glam::Quat::from_xyzw(
            node.rotation[0],
            node.rotation[1],
            node.rotation[2],
            node.rotation[3],
        )
        .normalize(),
        Vec3::from_array(node.position),
    );
    let world = match node.parent {
        Some(parent) if (parent as usize) < doc.nodes.len() => {
            node_world(parent as usize, doc, cache) * local
        }
        _ => local,
    };
    cache[index] = Some(world);
    world
}

fn build_scene(doc: &AirDoc, voxel_resolution: u32, seed: u64) -> Result<Scene, String> {
    let mut world_cache = vec![None; doc.nodes.len()];
    let mut triangles = Vec::new();
    let mut bounds = Aabb::empty();

    for (node_index, node) in doc.nodes.iter().enumerate() {
        let Some(mesh_index) = node.mesh else {
            continue;
        };
        let Some(mesh) = doc.meshes.get(mesh_index as usize) else {
            continue;
        };
        let world = node_world(node_index, doc, &mut world_cache);
        let normal_matrix = world.inverse().transpose();
        for part in &mesh.material_parts {
            let material = part.material.unwrap_or(0) as usize;
            let from = part.triangle_offset as usize * 3;
            let to = from + part.triangle_count as usize * 3;
            if from >= mesh.indices.len() {
                continue;
            }
            for triangle in mesh.indices[from..to.min(mesh.indices.len())].chunks_exact(3) {
                let mut p = [Vec3::ZERO; 3];
                for corner in 0..3 {
                    let index = triangle[corner] as usize;
                    let Some(position) = mesh.positions.get(index) else {
                        continue;
                    };
                    p[corner] = world.transform_point3(Vec3::from_array(*position));
                    bounds.grow(p[corner]);
                }
                let mut n = [Vec3::ZERO; 3];
                let mut uv = [Vec2::ZERO; 3];
                for corner in 0..3 {
                    let index = triangle[corner] as usize;
                    if let Some(normal) = mesh.normals.get(index) {
                        n[corner] = normal_matrix.transform_vector3(Vec3::from_array(*normal)).normalize();
                    }
                    if let Some(coords) = mesh.uvs.get(index) {
                        uv[corner] = Vec2::from_array(*coords);
                    }
                }
                triangles.push(Triangle { p, n, uv, material });
            }
        }
    }

    if triangles.is_empty() {
        return Err("可视口路径追踪：文档里没有可渲染的三角形".to_string());
    }

    let textures = decode_textures(doc);
    let mut extended = doc.material_extensions.iter();
    let mut materials = Vec::with_capacity(doc.materials.len());
    for material in &doc.materials {
        let extension: Option<&AirMaterialExtension> = extended
            .find(|extension| extension.material == material.index);
        let base = Vec3::new(
            material.base_color[0].min(1.0).max(0.0),
            material.base_color[1].min(1.0).max(0.0),
            material.base_color[2].min(1.0).max(0.0),
        );
        let mut trace = TraceMaterial::opaque(
            base,
            material.roughness.clamp(0.04, 1.0),
            material.metallic.clamp(0.0, 1.0),
            Vec3::from_array(material.emissive_factor),
        );
        trace.base_texture = material.base_color_texture.map(|index| index as usize);
        trace.occlusion_texture = material.occlusion_texture.map(|index| index as usize);
        if let Some(extension) = extension {
            trace.thickness_texture = extension.thickness_texture.map(|index| index as usize);
            if extension.transmission > 0.5 && extension.thickness > 0.0 {
                let scatter = Vec3::from_array(extension.scatter_color);
                let scatter = if scatter.length_squared() > 1e-6 {
                    scatter
                } else {
                    base
                };
                // 预览用消光系数：attenuationDistance 是米；乘以 0.35 让头骨有
                // 多次散射但仍能在合理 bounces 内逸出。
                let sigma_t = if extension.attenuation_distance > 1e-5 {
                    0.12 / extension.attenuation_distance
                } else {
                    8.0
                };
                trace.volume = extension.scatter > 0.0;
                trace.scatter = scatter;
                trace.sigma_t = sigma_t.clamp(0.5, 200.0);
                trace.g = extension.scatter_anisotropy.clamp(-0.9, 0.9);
                trace.ior = if extension.ior >= 1.0 {
                    extension.ior
                } else {
                    1.5
                };
                trace.dispersion = extension.dispersion.max(0.0);
            }
        }
        materials.push(trace);
    }

    let mut order: Vec<u32> = Vec::with_capacity(triangles.len());
    let mut nodes = Vec::new();
    let mut indices: Vec<u32> = (0..triangles.len() as u32).collect();
    build_bvh_with_order(&triangles, &mut indices, &mut order, &mut nodes);

    let voxel = VoxelField::generate(bounds.min, bounds.max, voxel_resolution, seed);
    Ok(Scene {
        triangles,
        nodes,
        order,
        materials,
        textures,
        voxel,
        min: bounds.min,
        max: bounds.max,
    })
}

fn build_bvh_with_order(
    triangles: &[Triangle],
    indices: &mut [u32],
    order: &mut Vec<u32>,
    nodes: &mut Vec<BvhNode>,
) -> u32 {
    let index = nodes.len() as u32;
    nodes.push(BvhNode::default());
    let mut bounds = Aabb::empty();
    for &triangle in indices.iter() {
        for p in triangles[triangle as usize].p {
            bounds.grow(p);
        }
    }
    nodes[index as usize].min = bounds.min;
    nodes[index as usize].max = bounds.max;
    if indices.len() <= 4 {
        nodes[index as usize].start = order.len() as u32;
        nodes[index as usize].count = indices.len() as u32;
        order.extend_from_slice(indices);
        return index;
    }
    let mut centroid_min = Vec3::splat(f32::INFINITY);
    let mut centroid_max = Vec3::splat(f32::NEG_INFINITY);
    for &triangle in indices.iter() {
        let tri = &triangles[triangle as usize];
        let centroid = (tri.p[0] + tri.p[1] + tri.p[2]) / 3.0;
        centroid_min = centroid_min.min(centroid);
        centroid_max = centroid_max.max(centroid);
    }
    let extent = centroid_max - centroid_min;
    let axis = if extent.x >= extent.y && extent.x >= extent.z {
        0
    } else if extent.y >= extent.z {
        1
    } else {
        2
    };
    indices.sort_by(|a, b| {
        let ca = (triangles[*a as usize].p[0]
            + triangles[*a as usize].p[1]
            + triangles[*a as usize].p[2])
            / 3.0;
        let cb = (triangles[*b as usize].p[0]
            + triangles[*b as usize].p[1]
            + triangles[*b as usize].p[2])
            / 3.0;
        ca[axis].partial_cmp(&cb[axis]).unwrap_or(std::cmp::Ordering::Equal)
    });
    let mid = indices.len() / 2;
    let (left_indices, right_indices) = indices.split_at_mut(mid);
    let left = build_bvh_with_order(triangles, left_indices, order, nodes);
    let right = build_bvh_with_order(triangles, right_indices, order, nodes);
    nodes[index as usize].left = left;
    nodes[index as usize].right = right;
    index
}

#[derive(Clone, Copy)]
struct Camera {
    origin: Vec3,
    forward: Vec3,
    right: Vec3,
    up: Vec3,
    tan_half: f32,
    aspect: f32,
}

impl Camera {
    fn fit(scene: &Scene, width: u32, height: u32) -> Self {
        let center = (scene.min + scene.max) * 0.5;
        let radius = ((scene.max - scene.min).length() * 0.5).max(0.001);
        let yaw = 0.6f32;
        let pitch = 0.45f32;
        let distance = radius / (22.5f32.to_radians()).tan() * 1.15;
        let eye = center
            + Vec3::new(
                pitch.cos() * yaw.sin(),
                pitch.sin(),
                pitch.cos() * yaw.cos(),
            ) * distance;
        let forward = (center - eye).normalize();
        let right = forward.cross(Vec3::Y).normalize();
        let up = right.cross(forward);
        Self {
            origin: eye,
            forward,
            right,
            up,
            tan_half: 22.5f32.to_radians().tan(),
            aspect: width as f32 / height.max(1) as f32,
        }
    }

    fn ray(&self, x: f32, y: f32, width: u32, height: u32) -> Ray {
        let nx = (2.0 * x / width as f32 - 1.0) * self.aspect * self.tan_half;
        let ny = (1.0 - 2.0 * y / height as f32) * self.tan_half;
        Ray {
            origin: self.origin,
            dir: (self.forward + self.right * nx + self.up * ny).normalize(),
        }
    }
}

struct Rng(u64);

impl Rng {
    fn new(seed: u64) -> Self {
        Self(seed | 1)
    }

    fn next(&mut self) -> u32 {
        self.0 ^= self.0 << 13;
        self.0 ^= self.0 >> 7;
        self.0 ^= self.0 << 17;
        (self.0 >> 32) as u32
    }

    fn f32(&mut self) -> f32 {
        (self.next() as f32) / (u32::MAX as f32 + 1.0)
    }
}

fn fresnel(cos_i: f32, eta: f32) -> f32 {
    let sin2 = eta * eta * (1.0 - cos_i * cos_i).max(0.0);
    if sin2 >= 1.0 {
        return 1.0;
    }
    let cos_t = (1.0 - sin2).sqrt();
    let r = (eta * cos_i - cos_t) / (eta * cos_i + cos_t);
    let r2 = r * r;
    r2
}

fn refract(dir: Vec3, n: Vec3, eta: f32) -> Option<Vec3> {
    let cos_i = (-dir).dot(n).max(0.0);
    let sin2 = eta * eta * (1.0 - cos_i * cos_i);
    if sin2 >= 1.0 {
        return None;
    }
    let cos_t = (1.0 - sin2).sqrt();
    Some((dir * eta + n * (eta * cos_i - cos_t)).normalize())
}

fn reflect(dir: Vec3, n: Vec3) -> Vec3 {
    dir - n * (2.0 * dir.dot(n))
}

fn sample_cosine(n: Vec3, rng: &mut Rng) -> Vec3 {
    let u1 = rng.f32();
    let u2 = rng.f32();
    let r = u1.sqrt();
    let phi = std::f32::consts::TAU * u2;
    let local = Vec3::new(r * phi.cos(), r * phi.sin(), (1.0 - u1).max(0.0).sqrt());
    let helper = if n.z.abs() < 0.999 { Vec3::Z } else { Vec3::X };
    let tangent = helper.cross(n).normalize();
    let bitangent = n.cross(tangent);
    (tangent * local.x + bitangent * local.y + n * local.z).normalize()
}

fn sample_hg(n: Vec3, g: f32, rng: &mut Rng) -> Vec3 {
    let u1 = rng.f32();
    let u2 = rng.f32();
    let cos_theta = if g.abs() < 1e-3 {
        1.0 - 2.0 * u1
    } else {
        let s = (1.0 - g * g) / (1.0 + g - 2.0 * g * u1);
        (1.0 + g * g - s * s) / (2.0 * g)
    }
    .clamp(-1.0, 1.0);
    let sin_theta = (1.0 - cos_theta * cos_theta).max(0.0).sqrt();
    let phi = std::f32::consts::TAU * u2;
    let helper = if n.z.abs() < 0.999 { Vec3::Z } else { Vec3::X };
    let tangent = helper.cross(n).normalize();
    let bitangent = n.cross(tangent);
    (tangent * (sin_theta * phi.cos())
        + bitangent * (sin_theta * phi.sin())
        + n * cos_theta)
        .normalize()
}

fn material_albedo(scene: &Scene, material: &TraceMaterial, uv: Vec2) -> Vec3 {
    let mut base = material.base;
    if let Some(Some(texture)) = material
        .base_texture
        .and_then(|index| scene.textures.get(index))
    {
        let sample = texture.sample(uv);
        base *= Vec3::new(sample[0], sample[1], sample[2]);
    }
    if let Some(Some(texture)) = material
        .occlusion_texture
        .and_then(|index| scene.textures.get(index))
    {
        let ao = texture.sample(uv)[0];
        base *= 0.35 + 0.65 * ao.clamp(0.0, 1.0);
    }
    base
}

fn material_thickness(scene: &Scene, material: &TraceMaterial, uv: Vec2) -> f32 {
    if let Some(Some(texture)) = material
        .thickness_texture
        .and_then(|index| scene.textures.get(index))
    {
        texture.sample(uv)[0].clamp(0.0, 1.0)
    } else {
        1.0
    }
}

fn hash3(x: i32, y: i32, z: i32) -> f32 {
    let mut h = (x as u32).wrapping_mul(374761393)
        ^ (y as u32).wrapping_mul(668265263)
        ^ (z as u32).wrapping_mul(2246822519);
    h ^= h >> 13;
    h = h.wrapping_mul(1274126177);
    (h & 0x00FF_FFFF) as f32 / 16_777_216.0
}

fn value_noise(p: Vec3) -> f32 {
    let x0 = p.x.floor() as i32;
    let y0 = p.y.floor() as i32;
    let z0 = p.z.floor() as i32;
    let f = Vec3::new(p.x - x0 as f32, p.y - y0 as f32, p.z - z0 as f32);
    let u = f * f * (Vec3::splat(3.0) - 2.0 * f);
    let mut result = 0.0;
    for dz in 0..2 {
        for dy in 0..2 {
            for dx in 0..2 {
                let weight = (if dx == 0 { 1.0 - u.x } else { u.x })
                    * (if dy == 0 { 1.0 - u.y } else { u.y })
                    * (if dz == 0 { 1.0 - u.z } else { u.z });
                result += hash3(x0 + dx, y0 + dy, z0 + dz) * weight;
            }
        }
    }
    result
}

fn density_noise(p: Vec3) -> f32 {
    let mut value = 0.0;
    let mut amplitude = 0.5;
    let mut frequency = 1.0;
    for _ in 0..3 {
        value += value_noise(p * frequency) * amplitude;
        frequency *= 2.03;
        amplitude *= 0.5;
    }
    (value / 0.875).clamp(0.0, 1.0)
}

fn hg_phase(cos_theta: f32, g: f32) -> f32 {
    let denom = (1.0 + g * g - 2.0 * g * cos_theta).max(1e-4);
    (1.0 - g * g) / (4.0 * std::f32::consts::PI * denom.powf(1.5))
}

fn channel_ior(material: &TraceMaterial, channel: usize) -> f32 {
    let shift = match channel {
        0 => 1.0,
        1 => 0.0,
        _ => -1.0,
    };
    (material.ior + material.dispersion * shift * 0.06).clamp(1.0, 2.5)
}

fn trace(
    scene: &Scene,
    mut ray: Ray,
    rng: &mut Rng,
    bounces: u32,
    channel: usize,
    density_amount: f32,
    environment: Option<&Environment>,
) -> Vec3 {
    let light_dir = Vec3::new(0.45, 0.8, 0.35).normalize();
    let light = Vec3::splat(3.2);
    let mut throughput = Vec3::ONE;
    let mut radiance = Vec3::ZERO;
    let mut inside = false;
    let mut medium: Option<usize> = None;
    let mut volume_scale = 1.0f32;
    // 上一次 BSDF/相函数采样的 pdf，用于环境贴图的 MIS 权重。
    let mut last_bsdf_pdf: Option<f32> = None;

    for bounce in 0..bounces {
        if inside {
            let material_index = medium.unwrap_or(0);
            let material = &scene.materials[material_index];
            let Some(exit) = scene.hit(&ray, 1e-4, f32::INFINITY) else {
                break;
            };
            let sigma_base = (material.sigma_t * volume_scale).max(1e-4);
            let density_amount = density_amount.clamp(0.0, 0.95);
            let sigma_max = (sigma_base * (1.0 + density_amount)).max(1e-4);
            // 异质介质：delta tracking / Woodcock tracking。先在 majorant 下走
            // 一步，再按局部密度接受；密度为 0 时退化为普通自由程采样。
            let mut scattered_at = None;
            let mut traveled = 0.0f32;
            for _ in 0..256 {
                let step = -(1.0 - rng.f32()).ln() / sigma_max;
                traveled += step;
                if traveled >= exit.t {
                    break;
                }
                let p = ray.origin + ray.dir * traveled;
                let modulation =
                    1.0 + density_amount * (scene.voxel.sample(p) * 2.0 - 1.0);
                let local_sigma = (sigma_base * modulation).max(0.0);
                if rng.f32() < (local_sigma / sigma_max).min(1.0) {
                    scattered_at = Some(p);
                    break;
                }
            }
            if let Some(p) = scattered_at {
                let cos_theta = ray.dir.dot(light_dir);
                let phase = hg_phase(cos_theta, material.g);
                // 体积 NEE：用吸收项模拟光到达散射点的衰减。
                let transmittance = (-sigma_max * 0.04).exp();
                radiance += throughput * material.scatter * light * phase * transmittance * 4.0;
                if let Some(environment) = environment {
                    let (dir, incoming, pdf) = environment.sample(rng);
                    let env_phase = hg_phase(ray.dir.dot(dir), material.g);
                    if pdf > 1e-6 {
                        let weight = (pdf * pdf) / (pdf * pdf + env_phase * env_phase);
                        radiance += throughput
                            * material.scatter
                            * incoming
                            * env_phase
                            / pdf
                            * 0.35
                            * weight;
                    }
                }
                if bounce >= 3 {
                    let q = throughput.max_element().clamp(0.05, 0.95);
                    if rng.f32() > q {
                        break;
                    }
                    throughput /= q;
                }
                throughput *= material.scatter;
                ray.dir = sample_hg(ray.dir, material.g, rng);
                last_bsdf_pdf = Some(phase.max(1e-6));
                ray.origin = p;
                continue;
            }

            // 到达边界：折射出体积或内反射。
            let n = exit.n;
            let n_face = if ray.dir.dot(n) < 0.0 { n } else { -n };
            let eta = channel_ior(material, channel);
            let cos_i = (-ray.dir).dot(n_face).max(0.0);
            let f = fresnel(cos_i, eta);
            if rng.f32() < f {
                ray.dir = reflect(ray.dir, n_face);
                ray.origin = exit.p + n_face * 1e-5;
                continue;
            }
            let Some(dir) = refract(ray.dir, n_face, eta) else {
                ray.dir = reflect(ray.dir, n_face);
                ray.origin = exit.p + n_face * 1e-5;
                continue;
            };
            ray.dir = dir;
            ray.origin = exit.p + dir * 1e-5;
            inside = false;
            medium = None;
            continue;
        }

        let Some(hit) = scene.hit(&ray, 1e-4, f32::INFINITY) else {
            if let Some(environment) = environment {
                let pdf_light = environment.pdf(ray.dir).max(1e-8);
                let pdf_bsdf = last_bsdf_pdf.unwrap_or(pdf_light);
                let weight = if last_bsdf_pdf.is_some() {
                    (pdf_bsdf * pdf_bsdf) / (pdf_bsdf * pdf_bsdf + pdf_light * pdf_light)
                } else {
                    1.0
                };
                radiance += throughput * environment.radiance(ray.dir) * weight;
            } else {
                radiance += throughput * Vec3::splat(0.02);
            }
            break;
        };
        let material = &scene.materials[hit.material.min(scene.materials.len() - 1)];
        let n = hit.n;
        let n_face = if ray.dir.dot(n) < 0.0 { n } else { -n };

        if material.volume {
            let eta = 1.0 / channel_ior(material, channel);
            let cos_i = (-ray.dir).dot(n_face).max(0.0);
            let f = fresnel(cos_i, eta);
            if rng.f32() < f {
                ray.dir = reflect(ray.dir, n_face);
                ray.origin = hit.p + n_face * 1e-5;
                continue;
            }
            let Some(dir) = refract(ray.dir, n_face, eta) else {
                ray.dir = reflect(ray.dir, n_face);
                ray.origin = hit.p + n_face * 1e-5;
                continue;
            };
            // 透射进入体积时给一点环境入射能量；否则纯 NEE 在厚介质里偏暗。
            radiance += throughput * material.scatter * 0.08;
            volume_scale = 0.5 + 0.5 * material_thickness(scene, material, hit.uv);
            ray.dir = dir;
            ray.origin = hit.p - n_face * 1e-5;
            inside = true;
            medium = Some(hit.material.min(scene.materials.len() - 1));
            continue;
        }

        let albedo = material_albedo(scene, material, hit.uv);
        if let Some(environment) = environment {
            let (dir, incoming, pdf) = environment.sample(rng);
            let cos = n_face.dot(dir).max(0.0);
            if cos > 0.0 && pdf > 1e-6 {
                let shadow = Ray {
                    origin: hit.p + n_face * 1e-4,
                    dir,
                };
                if !scene.occluded(&shadow, 1e-4, f32::INFINITY) {
                    let pdf_bsdf = cos / std::f32::consts::PI;
                    let weight = (pdf * pdf) / (pdf * pdf + pdf_bsdf * pdf_bsdf);
                    radiance += throughput
                        * albedo
                        * incoming
                        * cos
                        / (pdf * std::f32::consts::PI)
                        * weight;
                }
            }
        }
        let ndl = n_face.dot(light_dir).max(0.0);
        if ndl > 0.0 {
            let shadow_origin = hit.p + n_face * 1e-4;
            let shadow = Ray {
                origin: shadow_origin,
                dir: light_dir,
            };
            if !scene.occluded(&shadow, 1e-4, f32::INFINITY) {
                radiance += throughput * albedo * light * ndl * 0.55;
            }
        }
        radiance += throughput * albedo * 0.06;
        radiance += throughput * material.emissive;

        let new_dir = sample_cosine(n_face, rng);
        last_bsdf_pdf = Some(new_dir.dot(n_face).max(0.0) / std::f32::consts::PI);
        throughput *= albedo;
        ray.origin = hit.p + n_face * 1e-5;
        ray.dir = new_dir;
    }
    // 光谱采样：这次路径只代表一个 RGB 通道，避免用同一个 IOR 累加三色。
    let mut out = Vec3::ZERO;
    out[channel] = radiance[channel];
    out
}

fn render_band(
    scene: &Scene,
    camera: Camera,
    width: u32,
    height: u32,
    samples: u32,
    bounces: u32,
    seed: u64,
    density: f32,
    environment: Option<&Environment>,
    adaptive: bool,
    adaptive_threshold: f32,
    y0: u32,
    y1: u32,
) -> Vec<Vec3> {
    let count = ((y1 - y0) * width) as usize;
    let mut sum = vec![Vec3::ZERO; count];
    let mut sum_sq = vec![Vec3::ZERO; count];
    let mut counts = vec![0u32; count];
    let mut done = vec![false; count];
    for sample in 0..samples {
        for y in y0..y1 {
            for x in 0..width {
                let index = ((y - y0) * width + x) as usize;
                if done[index] {
                    continue;
                }
                let mut rng = Rng::new(
                    seed ^ (x as u64 * 73856093)
                        ^ (y as u64 * 19349663)
                        ^ (sample as u64 * 83492791),
                );
                let jx = x as f32 + rng.f32();
                let jy = y as f32 + rng.f32();
                let channel = (rng.next() % 3) as usize;
                let ray = camera.ray(jx, jy, width, height);
                let value =
                    trace(scene, ray, &mut rng, bounces, channel, density, environment) * 3.0;
                sum[index] += value;
                sum_sq[index] += value * value;
                counts[index] += 1;

                if adaptive && counts[index] >= 8 && sample % 4 == 3 {
                    let n = counts[index] as f32;
                    let mean = sum[index] / n;
                    let variance = (sum_sq[index] / n - mean * mean).max(Vec3::ZERO);
                    let scaled = variance / n;
                    let error = Vec3::new(scaled.x.sqrt(), scaled.y.sqrt(), scaled.z.sqrt());
                    let relative = error.max_element() / mean.max_element().max(1e-4);
                    if relative < adaptive_threshold && mean.max_element() > 1e-4 {
                        done[index] = true;
                    }
                }
            }
        }
        if done.iter().all(|done| *done) {
            break;
        }
    }
    let mut out = Vec::with_capacity(count);
    for index in 0..count {
        let n = counts[index].max(1) as f32;
        out.push(sum[index] / n);
    }
    out
}

/// 颜色双边滤波：按 HDR 亮度差保护边缘，压低蒙特卡洛萤火虫与颗粒。
fn denoise(input: &[Vec3], width: u32, height: u32) -> Vec<Vec3> {
    let mut output = vec![Vec3::ZERO; input.len()];
    let w = width as i32;
    let h = height as i32;
    for y in 0..h {
        for x in 0..w {
            let center = input[(y * w + x) as usize];
            let center_luma = center.dot(Vec3::new(0.2126, 0.7152, 0.0722));
            let mut sum = Vec3::ZERO;
            let mut weight = 0.0;
            for dy in -2..=2 {
                for dx in -2..=2 {
                    let nx = x + dx;
                    let ny = y + dy;
                    if nx < 0 || ny < 0 || nx >= w || ny >= h {
                        continue;
                    }
                    let sample = input[(ny * w + nx) as usize];
                    let luma = sample.dot(Vec3::new(0.2126, 0.7152, 0.0722));
                    let spatial = (-(dx * dx + dy * dy) as f32 / 6.0).exp();
                    let range = (-((luma - center_luma).powi(2)) / 0.02).exp();
                    let w = spatial * range;
                    sum += sample * w;
                    weight += w;
                }
            }
            output[(y * w + x) as usize] = if weight > 1e-6 {
                sum / weight
            } else {
                center
            };
        }
    }
    output
}

fn write_output(out: &Path, colors: &[Vec3], width: u32, height: u32) -> Result<(), String> {
    let extension = out
        .extension()
        .and_then(|value| value.to_str())
        .unwrap_or("")
        .to_ascii_lowercase();
    if extension == "exr" || extension == "hdr" {
        // 保留线性 HDR：EXR 用 f32 RGB，HDR 用 Radiance RGBE。
        let mut data = Vec::with_capacity(colors.len() * 3);
        for color in colors {
            data.push(color.x.max(0.0));
            data.push(color.y.max(0.0));
            data.push(color.z.max(0.0));
        }
        let bytes: &[u8] = bytemuck::cast_slice(&data);
        image::save_buffer(out, bytes, width, height, image::ColorType::Rgb32F)
            .map_err(|error| format!("写 HDR 图失败：{error}"))?;
        return Ok(());
    }
    let mut pixels = Vec::with_capacity((width * height * 4) as usize);
    for color in colors {
        pixels.extend_from_slice(&tone_map(*color));
    }
    image::save_buffer(
        out,
        &pixels,
        width,
        height,
        image::ColorType::Rgba8,
    )
    .map_err(|error| format!("写 PNG 失败：{error}"))?;
    Ok(())
}

fn tone_map(color: Vec3) -> [u8; 4] {
    let mapped = color.max(Vec3::ZERO);
    let mapped = mapped / (mapped + Vec3::ONE);
    let gamma = Vec3::new(
        mapped.x.powf(1.0 / 2.2),
        mapped.y.powf(1.0 / 2.2),
        mapped.z.powf(1.0 / 2.2),
    );
    [
        (gamma.x * 255.0).clamp(0.0, 255.0) as u8,
        (gamma.y * 255.0).clamp(0.0, 255.0) as u8,
        (gamma.z * 255.0).clamp(0.0, 255.0) as u8,
        255,
    ]
}

pub fn render_file(source: &Path, out: &Path, options: &RenderOptions) -> Result<RenderReport, String> {
    let doc = crate::export_core::import_doc(source)?;
    render_doc(&doc, out, options)
}

/// 渲染一份**已经在内存里的** AIR。GUI 用它保留当前贴图/网格编辑，而不是
/// 回头重读源文件。
pub fn render_doc(doc: &AirDoc, out: &Path, options: &RenderOptions) -> Result<RenderReport, String> {
    let started = Instant::now();
    let scene = build_scene(doc, options.voxel_resolution, options.seed)?;
    let environment = options
        .env
        .as_deref()
        .map(|path| Environment::load(path, options.env_intensity))
        .transpose()?;
    let camera = Camera::fit(&scene, options.width, options.height);
    let threads = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4)
        .min(16);
    let rows_per_band = (options.height as usize + threads - 1) / threads;
    let mut bands: Vec<Vec<Vec3>> = Vec::with_capacity(threads);

    std::thread::scope(|scope| {
        let mut handles = Vec::with_capacity(threads);
        for band in 0..threads {
            let scene_ref = &scene;
            let options_ref = options;
            let environment_ref = environment.as_ref();
            handles.push(scope.spawn(move || {
                let y0 = (band * rows_per_band) as u32;
                let y1 =
                    ((band + 1) * rows_per_band).min(options_ref.height as usize) as u32;
                if y0 >= y1 {
                    return Vec::new();
                }
                render_band(
                    scene_ref,
                    camera,
                    options_ref.width,
                    options_ref.height,
                    options_ref.samples,
                    options_ref.bounces,
                    options_ref.seed,
                    options_ref.density,
                    environment_ref,
                    options_ref.adaptive,
                    options_ref.adaptive_threshold,
                    y0,
                    y1,
                )
            }));
        }
        for handle in handles {
            bands.push(handle.join().expect("渲染线程不应 panic"));
        }
    });

    let mut colors = Vec::with_capacity((options.width * options.height) as usize);
    for band in &bands {
        colors.extend_from_slice(band);
    }
    if options.denoise {
        colors = denoise(&colors, options.width, options.height);
    }
    write_output(out, &colors, options.width, options.height)?;
    Ok(RenderReport {
        path: out.display().to_string(),
        width: options.width,
        height: options.height,
        samples: options.samples,
        triangles: scene.triangles.len(),
        seconds: started.elapsed().as_secs_f32(),
    })
}
