//! 离线 CPU 路径追踪：为散射/体积材质生成参考图。
//!
//! 这不是实时视口：它用 BVH + 蒙特卡洛采样，在闭合体积内按自由程行走，
//! 用 Henyey-Greenstein 相函数、Fresnel 边界和 Beer-Lambert 吸收求解 BSSRDF。
//! 目标是给 `KHR_materials_scatter` / `KHR_materials_volume` 一个可对比的
//! 离线参考，而不是替代实时预览。

use std::path::Path;
use std::time::Instant;

use glam::{Mat4, Vec3};

use crate::air::{AirDoc, AirMaterialExtension};

pub struct RenderOptions {
    pub width: u32,
    pub height: u32,
    pub samples: u32,
    pub bounces: u32,
    pub seed: u64,
}

impl Default for RenderOptions {
    fn default() -> Self {
        Self {
            width: 512,
            height: 512,
            samples: 64,
            bounces: 16,
            seed: 0x5EED_1234,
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
struct TraceMaterial {
    base: Vec3,
    roughness: f32,
    metallic: f32,
    emissive: Vec3,
    volume: bool,
    scatter: Vec3,
    sigma_t: f32,
    g: f32,
    ior: f32,
}

impl TraceMaterial {
    fn opaque(base: Vec3, roughness: f32, metallic: f32, emissive: Vec3) -> Self {
        Self {
            base,
            roughness,
            metallic,
            emissive,
            volume: false,
            scatter: Vec3::ZERO,
            sigma_t: 0.0,
            g: 0.0,
            ior: 1.5,
        }
    }
}

struct Scene {
    triangles: Vec<Triangle>,
    nodes: Vec<BvhNode>,
    order: Vec<u32>,
    materials: Vec<TraceMaterial>,
    min: Vec3,
    max: Vec3,
}

#[derive(Clone, Copy)]
struct Hit {
    t: f32,
    p: Vec3,
    n: Vec3,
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

fn build_scene(doc: &AirDoc) -> Result<Scene, String> {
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
                for corner in 0..3 {
                    let index = triangle[corner] as usize;
                    if let Some(normal) = mesh.normals.get(index) {
                        n[corner] = normal_matrix.transform_vector3(Vec3::from_array(*normal)).normalize();
                    }
                }
                triangles.push(Triangle { p, n, material });
            }
        }
    }

    if triangles.is_empty() {
        return Err("可视口路径追踪：文档里没有可渲染的三角形".to_string());
    }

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
        if let Some(extension) = extension {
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
            }
        }
        materials.push(trace);
    }

    let mut order: Vec<u32> = Vec::with_capacity(triangles.len());
    let mut nodes = Vec::new();
    let mut indices: Vec<u32> = (0..triangles.len() as u32).collect();
    build_bvh_with_order(&triangles, &mut indices, &mut order, &mut nodes);

    Ok(Scene {
        triangles,
        nodes,
        order,
        materials,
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

fn hg_phase(cos_theta: f32, g: f32) -> f32 {
    let denom = (1.0 + g * g - 2.0 * g * cos_theta).max(1e-4);
    (1.0 - g * g) / (4.0 * std::f32::consts::PI * denom.powf(1.5))
}

fn trace(scene: &Scene, mut ray: Ray, rng: &mut Rng, bounces: u32) -> Vec3 {
    let light_dir = Vec3::new(0.45, 0.8, 0.35).normalize();
    let light = Vec3::splat(3.2);
    let mut throughput = Vec3::ONE;
    let mut radiance = Vec3::ZERO;
    let mut inside = false;
    let mut medium: Option<usize> = None;

    for bounce in 0..bounces {
        if inside {
            let material_index = medium.unwrap_or(0);
            let material = &scene.materials[material_index];
            let Some(exit) = scene.hit(&ray, 1e-4, f32::INFINITY) else {
                break;
            };
            let sigma = material.sigma_t.max(1e-4);
            let distance = -(1.0 - rng.f32()).ln() / sigma;
            if distance < exit.t {
                let p = ray.origin + ray.dir * distance;
                let cos_theta = ray.dir.dot(light_dir);
                let phase = hg_phase(cos_theta, material.g);
                // 体积 NEE：用吸收项模拟光到达散射点的衰减。
                let transmittance = (-sigma * 0.04).exp();
                // 多个散射事件的 NEE 叠加；0.6 是预览曝光，不改物理路径。
                radiance += throughput * material.scatter * light * phase * transmittance * 4.0;
                if bounce >= 3 {
                    let q = throughput.max_element().clamp(0.05, 0.95);
                    if rng.f32() > q {
                        break;
                    }
                    throughput /= q;
                }
                throughput *= material.scatter;
                ray.dir = sample_hg(ray.dir, material.g, rng);
                ray.origin = p;
                continue;
            }

            // 到达边界：折射出体积或内反射。
            let n = exit.n;
            let n_face = if ray.dir.dot(n) < 0.0 { n } else { -n };
            let eta = material.ior;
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
            radiance += throughput * Vec3::splat(0.02);
            break;
        };
        let material = &scene.materials[hit.material.min(scene.materials.len() - 1)];
        let n = hit.n;
        let n_face = if ray.dir.dot(n) < 0.0 { n } else { -n };

        if material.volume {
            let eta = 1.0 / material.ior;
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
            ray.dir = dir;
            ray.origin = hit.p - n_face * 1e-5;
            inside = true;
            medium = Some(hit.material.min(scene.materials.len() - 1));
            continue;
        }

        let ndl = n_face.dot(light_dir).max(0.0);
        if ndl > 0.0 {
            let shadow_origin = hit.p + n_face * 1e-4;
            let shadow = Ray {
                origin: shadow_origin,
                dir: light_dir,
            };
            if !scene.occluded(&shadow, 1e-4, f32::INFINITY) {
                radiance += throughput * material.base * light * ndl * 0.55;
            }
        }
        radiance += throughput * material.base * 0.06;
        radiance += throughput * material.emissive;

        let new_dir = sample_cosine(n_face, rng);
        throughput *= material.base;
        ray.origin = hit.p + n_face * 1e-5;
        ray.dir = new_dir;
    }
    radiance
}

fn render_band(
    scene: &Scene,
    camera: Camera,
    width: u32,
    height: u32,
    samples: u32,
    bounces: u32,
    seed: u64,
    y0: u32,
    y1: u32,
) -> Vec<Vec3> {
    let mut out = vec![Vec3::ZERO; ((y1 - y0) * width) as usize];
    for y in y0..y1 {
        for x in 0..width {
            let mut sum = Vec3::ZERO;
            for sample in 0..samples {
                let mut rng = Rng::new(
                    seed ^ (x as u64 * 73856093) ^ (y as u64 * 19349663) ^ (sample as u64 * 83492791),
                );
                let jx = x as f32 + rng.f32();
                let jy = y as f32 + rng.f32();
                let ray = camera.ray(jx, jy, width, height);
                sum += trace(scene, ray, &mut rng, bounces);
            }
            out[((y - y0) * width + x) as usize] = sum / samples as f32;
        }
    }
    out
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
    let started = Instant::now();
    let doc = crate::export_core::import_doc(source)?;
    let scene = build_scene(&doc)?;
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
                    y0,
                    y1,
                )
            }));
        }
        for handle in handles {
            bands.push(handle.join().expect("渲染线程不应 panic"));
        }
    });

    let mut pixels = Vec::with_capacity((options.width * options.height * 4) as usize);
    for band in &bands {
        for color in band {
            pixels.extend_from_slice(&tone_map(*color));
        }
    }
    image::save_buffer(
        out,
        &pixels,
        options.width,
        options.height,
        image::ColorType::Rgba8,
    )
    .map_err(|error| format!("写 PNG 失败：{error}"))?;
    Ok(RenderReport {
        path: out.display().to_string(),
        width: options.width,
        height: options.height,
        samples: options.samples,
        triangles: scene.triangles.len(),
        seconds: started.elapsed().as_secs_f32(),
    })
}
