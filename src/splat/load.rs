//! Gaussian splat files -> `SplatCloud`.
//!
//! - `.ply`: the 3DGS training output (INRIA layout): `x y z`, `f_dc_0..2` (SH degree 0),
//!   `opacity` (logit), `scale_0..2` (log), `rot_0..3` (quaternion w x y z, unnormalized).
//!   Higher SH bands (`f_rest_*`) are ignored for now.
//! - `.splat`: antimatter15's 32-byte records: position (3 × f32), linear scale
//!   (3 × f32), RGBA8 (alpha = opacity), quaternion w x y z as bytes (`q * 128 + 128`).

use std::path::Path;

use anyhow::{Context, Result, anyhow, bail};
use glam::{Mat3, Quat, Vec3};

use super::SplatCloud;

/// Load a scene file: the splats, and the file's SHA-256 (hex), which keys the scene's
/// own config file (`scene_store`).
pub fn load(path: &Path) -> Result<(SplatCloud, String)> {
    let bytes = std::fs::read(path).with_context(|| format!("reading {}", path.display()))?;
    let hash = {
        use sha2::Digest;
        let digest = sha2::Sha256::digest(&bytes);
        digest
            .iter()
            .map(|b| format!("{b:02x}"))
            .collect::<String>()
    };
    let ext = path
        .extension()
        .and_then(|e| e.to_str())
        .map(str::to_ascii_lowercase);
    let cloud = if bytes.starts_with(b"ply\n") || bytes.starts_with(b"ply\r\n") {
        parse_ply(&bytes)
    } else if ext.as_deref() == Some("splat") {
        parse_splat(&bytes)
    } else {
        Err(anyhow!("unknown splat format (expected .ply or .splat)"))
    }
    .with_context(|| format!("parsing {}", path.display()))?;
    if cloud.is_empty() {
        bail!("{} holds no splats", path.display());
    }
    Ok((cloud, hash))
}

/// One splat as stored in files, already decoded to linear values.
pub struct RawSplat {
    pub position: Vec3,
    /// Standard deviations along the local axes.
    pub scale: Vec3,
    pub rotation: Quat,
    /// Straight (not premultiplied) color and opacity in 0..1.
    pub rgba: [f32; 4],
}

impl RawSplat {
    /// Σ = R S Sᵀ Rᵀ as (xx, xy, xz, yy, yz, zz).
    pub fn covariance(&self) -> [f32; 6] {
        let m = Mat3::from_quat(self.rotation) * Mat3::from_diagonal(self.scale);
        let s = m * m.transpose();
        [
            s.x_axis.x, s.y_axis.x, s.z_axis.x, s.y_axis.y, s.z_axis.y, s.z_axis.z,
        ]
    }
}

pub fn parse_splat(bytes: &[u8]) -> Result<SplatCloud> {
    const REC: usize = 32;
    if !bytes.len().is_multiple_of(REC) {
        bail!(".splat size {} is not a multiple of {REC}", bytes.len());
    }
    let mut cloud = SplatCloud::with_capacity(bytes.len() / REC);
    for rec in bytes.as_chunks::<REC>().0 {
        let f = |i: usize| f32::from_le_bytes(rec[i * 4..i * 4 + 4].try_into().unwrap());
        let q = |i: usize| (rec[28 + i] as f32 - 128.0) / 128.0;
        cloud.push(&RawSplat {
            position: Vec3::new(f(0), f(1), f(2)),
            scale: Vec3::new(f(3), f(4), f(5)),
            rotation: normalized(q(0), q(1), q(2), q(3)),
            rgba: [24, 25, 26, 27].map(|i| rec[i] as f32 / 255.0),
        });
    }
    Ok(cloud)
}

#[derive(Clone, Copy, Debug, PartialEq)]
enum Scalar {
    I8,
    U8,
    I16,
    U16,
    I32,
    U32,
    F32,
    F64,
}

impl Scalar {
    fn parse(s: &str) -> Option<Self> {
        Some(match s {
            "char" | "int8" => Self::I8,
            "uchar" | "uint8" => Self::U8,
            "short" | "int16" => Self::I16,
            "ushort" | "uint16" => Self::U16,
            "int" | "int32" => Self::I32,
            "uint" | "uint32" => Self::U32,
            "float" | "float32" => Self::F32,
            "double" | "float64" => Self::F64,
            _ => return None,
        })
    }

    fn size(self) -> usize {
        match self {
            Self::I8 | Self::U8 => 1,
            Self::I16 | Self::U16 => 2,
            Self::I32 | Self::U32 | Self::F32 => 4,
            Self::F64 => 8,
        }
    }

    fn read(self, b: &[u8]) -> f32 {
        match self {
            Self::I8 => b[0] as i8 as f32,
            Self::U8 => b[0] as f32,
            Self::I16 => i16::from_le_bytes([b[0], b[1]]) as f32,
            Self::U16 => u16::from_le_bytes([b[0], b[1]]) as f32,
            Self::I32 => i32::from_le_bytes(b[..4].try_into().unwrap()) as f32,
            Self::U32 => u32::from_le_bytes(b[..4].try_into().unwrap()) as f32,
            Self::F32 => f32::from_le_bytes(b[..4].try_into().unwrap()),
            Self::F64 => f64::from_le_bytes(b[..8].try_into().unwrap()) as f32,
        }
    }
}

struct Element {
    name: String,
    count: usize,
    /// (name, type, byte offset in the record)
    props: Vec<(String, Scalar, usize)>,
    stride: usize,
}

impl Element {
    fn prop(&self, name: &str) -> Option<(Scalar, usize)> {
        self.props
            .iter()
            .find(|(n, ..)| n == name)
            .map(|&(_, t, o)| (t, o))
    }
}

pub fn parse_ply(bytes: &[u8]) -> Result<SplatCloud> {
    let end = find(bytes, b"end_header\n").ok_or_else(|| anyhow!("PLY header has no end"))?;
    let body_start = end + b"end_header\n".len();
    let header = std::str::from_utf8(&bytes[..end]).context("PLY header is not text")?;

    let mut elements: Vec<Element> = Vec::new();
    let mut format_ok = false;
    for line in header.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["format", "binary_little_endian", _] => format_ok = true,
            ["format", other, _] => {
                bail!("PLY format {other} is not supported (need binary_little_endian)")
            }
            ["element", name, count] => elements.push(Element {
                name: name.to_string(),
                count: count.parse().context("PLY element count")?,
                props: Vec::new(),
                stride: 0,
            }),
            ["property", "list", ..] => bail!("PLY list properties are not supported"),
            ["property", ty, name] => {
                let el = elements
                    .last_mut()
                    .ok_or_else(|| anyhow!("PLY property before any element"))?;
                let ty = Scalar::parse(ty).ok_or_else(|| anyhow!("PLY type {ty}"))?;
                el.props.push((name.to_string(), ty, el.stride));
                el.stride += ty.size();
            }
            _ => {}
        }
    }
    if !format_ok {
        bail!("PLY header has no binary_little_endian format line");
    }
    if elements.iter().any(|e| e.name == "chunk") {
        bail!("compressed PLY (SuperSplat) is not supported yet");
    }
    // Offset of the vertex element in the body.
    let mut offset = body_start;
    let mut vertex = None;
    for el in &elements {
        if el.name == "vertex" {
            vertex = Some(el);
            break;
        }
        offset += el.count * el.stride;
    }
    let el = vertex.ok_or_else(|| anyhow!("PLY has no vertex element"))?;
    let data = bytes
        .get(offset..offset + el.count * el.stride)
        .ok_or_else(|| anyhow!("PLY body is truncated"))?;

    let field = |name: &str| {
        el.prop(name)
            .ok_or_else(|| anyhow!("PLY vertex has no `{name}`: not a 3DGS splat file"))
    };
    let pos = [field("x")?, field("y")?, field("z")?];
    let scale = [field("scale_0")?, field("scale_1")?, field("scale_2")?];
    let rot = [
        field("rot_0")?,
        field("rot_1")?,
        field("rot_2")?,
        field("rot_3")?,
    ];
    let opacity = field("opacity")?;
    let dc = [field("f_dc_0")?, field("f_dc_1")?, field("f_dc_2")?];

    const SH_C0: f32 = 0.282_094_8;
    let mut cloud = SplatCloud::with_capacity(el.count);
    for rec in data.chunks_exact(el.stride) {
        let get = |(t, o): (Scalar, usize)| t.read(&rec[o..]);
        let [r, g, b] = dc.map(|f| (0.5 + SH_C0 * get(f)).clamp(0.0, 1.0));
        let [qw, qx, qy, qz] = rot.map(get);
        cloud.push(&RawSplat {
            position: Vec3::from_array(pos.map(get)),
            scale: Vec3::from_array(scale.map(|f| get(f).exp())),
            rotation: normalized(qw, qx, qy, qz),
            rgba: [r, g, b, sigmoid(get(opacity))],
        });
    }
    Ok(cloud)
}

fn normalized(w: f32, x: f32, y: f32, z: f32) -> Quat {
    let q = Quat::from_xyzw(x, y, z, w);
    if q.length_squared() > 1e-12 {
        q.normalize()
    } else {
        Quat::IDENTITY
    }
}

fn sigmoid(x: f32) -> f32 {
    1.0 / (1.0 + (-x).exp())
}

fn find(haystack: &[u8], needle: &[u8]) -> Option<usize> {
    // The header is short; only scan its first 64 KiB.
    let scan = &haystack[..haystack.len().min(65536)];
    scan.windows(needle.len()).position(|w| w == needle)
}

#[cfg(test)]
mod tests {
    use super::*;

    fn splat_record(pos: [f32; 3], scale: [f32; 3], rgba: [u8; 4], rot: [u8; 4]) -> Vec<u8> {
        let mut v = Vec::new();
        for f in pos.iter().chain(&scale) {
            v.extend(f.to_le_bytes());
        }
        v.extend(rgba);
        v.extend(rot);
        v
    }

    #[test]
    fn splat_format_decodes() {
        let mut bytes = splat_record(
            [1.0, 2.0, 3.0],
            [0.5, 0.25, 0.1],
            [255, 0, 0, 128],
            [255, 128, 128, 128],
        );
        bytes.extend(splat_record(
            [0.0; 3],
            [1.0; 3],
            [0, 255, 0, 255],
            [128, 255, 128, 128],
        ));
        let cloud = parse_splat(&bytes).unwrap();
        assert_eq!(cloud.len(), 2);
        assert_eq!(cloud.positions[0], [1.0, 2.0, 3.0]);
        // Identity rotation: diagonal covariance = scale².
        let s = cloud.splat(0);
        assert!((s.cov[0] - 0.25).abs() < 1e-3);
        assert!((s.cov[3] - 0.0625).abs() < 1e-3);
        assert!(s.cov[1].abs() < 1e-4);
        assert_eq!(s.rgba, [255, 0, 0, 128]);
    }

    #[test]
    fn ply_format_decodes() {
        let names = [
            "x", "y", "z", "nx", "ny", "nz", "f_dc_0", "f_dc_1", "f_dc_2", "opacity", "scale_0",
            "scale_1", "scale_2", "rot_0", "rot_1", "rot_2", "rot_3",
        ];
        let mut bytes = b"ply\nformat binary_little_endian 1.0\nelement vertex 1\n".to_vec();
        for n in names {
            bytes.extend(format!("property float {n}\n").as_bytes());
        }
        bytes.extend(b"end_header\n");
        let values = [
            1.0,
            -2.0,
            3.0,
            0.0,
            0.0,
            0.0, // pos, normal
            (1.0 - 0.5) / 0.282_094_8,
            -10.0,
            0.0, // dc -> r=1, g=0, b=0.5
            0.0, // opacity logit -> 0.5
            0.5f32.ln(),
            0.5f32.ln(),
            0.5f32.ln(),
            2.0,
            0.0,
            0.0,
            0.0, // unnormalized identity
        ];
        for v in values {
            bytes.extend(f32::to_le_bytes(v));
        }
        let cloud = parse_ply(&bytes).unwrap();
        assert_eq!(cloud.len(), 1);
        assert_eq!(cloud.positions[0], [1.0, -2.0, 3.0]);
        let s = cloud.splat(0);
        assert_eq!(s.rgba, [255, 0, 128, 128]);
        assert!((s.cov[0] - 0.25).abs() < 1e-3 && (s.cov[5] - 0.25).abs() < 1e-3);
    }

    #[test]
    fn rotated_covariance_is_symmetric_and_rotated() {
        // 90° about Z swaps the x and y extents.
        let raw = RawSplat {
            position: Vec3::ZERO,
            scale: Vec3::new(2.0, 1.0, 1.0),
            rotation: Quat::from_rotation_z(std::f32::consts::FRAC_PI_2),
            rgba: [1.0; 4],
        };
        let c = raw.covariance();
        assert!((c[0] - 1.0).abs() < 1e-5, "xx {}", c[0]);
        assert!((c[3] - 4.0).abs() < 1e-5, "yy {}", c[3]);
    }

    #[test]
    fn ascii_ply_is_rejected() {
        let Err(err) = parse_ply(b"ply\nformat ascii 1.0\nend_header\n") else {
            panic!("ascii PLY accepted")
        };
        assert!(err.to_string().contains("ascii"));
    }
}
