//! Convert a 3DGS `.ply` (INRIA layout, binary little-endian floats) to antimatter15's
//! 32-byte `.splat` records, which is all wAyR uses (SH degree 0): about a quarter of
//! the size of a degree-3 PLY. Splats with opacity below 1/255 are dropped.
//!
//!   cargo run --release --example ply2splat -- scene.ply scene.splat
//!
//! Decoding matches `src/splat/load.rs`: color = 0.5 + SH_C0 · f_dc, alpha =
//! sigmoid(opacity), scale = exp(scale_i), rotation normalized (w x y z).

use std::io::Write;

use anyhow::{Context, Result, anyhow, bail};

const SH_C0: f32 = 0.282_094_8;

fn main() -> Result<()> {
    let args: Vec<String> = std::env::args().skip(1).collect();
    let [input, output] = args.as_slice() else {
        bail!("usage: ply2splat IN.ply OUT.splat");
    };
    let bytes = std::fs::read(input).with_context(|| format!("reading {input}"))?;
    let end = b"end_header\n";
    let header_len = bytes
        .windows(end.len())
        .position(|w| w == end)
        .ok_or_else(|| anyhow!("no end_header"))?
        + end.len();
    let header = std::str::from_utf8(&bytes[..header_len])?;
    if !header.contains("format binary_little_endian 1.0") {
        bail!("only binary_little_endian PLY is supported");
    }

    let mut count = 0usize;
    let mut props: Vec<String> = Vec::new();
    let mut in_vertex = false;
    for line in header.lines() {
        let words: Vec<&str> = line.split_whitespace().collect();
        match words.as_slice() {
            ["element", "vertex", n] => {
                count = n.parse()?;
                in_vertex = true;
            }
            ["element", ..] => in_vertex = false,
            ["property", "float", name] if in_vertex => props.push(name.to_string()),
            ["property", ty, _] if in_vertex => bail!("vertex property type {ty} unsupported"),
            _ => {}
        }
    }
    let stride = props.len() * 4;
    let idx = |name: &str| {
        props
            .iter()
            .position(|p| p == name)
            .ok_or_else(|| anyhow!("PLY vertex has no `{name}`"))
    };
    let pos = [idx("x")?, idx("y")?, idx("z")?];
    let scale = [idx("scale_0")?, idx("scale_1")?, idx("scale_2")?];
    let rot = [idx("rot_0")?, idx("rot_1")?, idx("rot_2")?, idx("rot_3")?];
    let opacity = idx("opacity")?;
    let dc = [idx("f_dc_0")?, idx("f_dc_1")?, idx("f_dc_2")?];

    let body = bytes
        .get(header_len..header_len + count * stride)
        .ok_or_else(|| anyhow!("PLY body is truncated"))?;
    let mut out = Vec::with_capacity(count * 32);
    let mut kept = 0usize;
    for rec in body.chunks_exact(stride) {
        let f = |i: usize| f32::from_le_bytes(rec[i * 4..i * 4 + 4].try_into().unwrap());
        let alpha = 1.0 / (1.0 + (-f(opacity)).exp());
        if alpha < 1.0 / 255.0 {
            continue;
        }
        for i in pos {
            out.extend(f(i).to_le_bytes());
        }
        for i in scale {
            out.extend(f(i).exp().to_le_bytes());
        }
        let unit = |v: f32| (v.clamp(0.0, 1.0) * 255.0).round() as u8;
        for i in dc {
            out.push(unit(0.5 + SH_C0 * f(i)));
        }
        out.push(unit(alpha));
        let q = rot.map(f);
        let len = q.iter().map(|v| v * v).sum::<f32>().sqrt();
        let q = if len > 1e-6 {
            q.map(|v| v / len)
        } else {
            [1.0, 0.0, 0.0, 0.0]
        };
        for v in q {
            out.push((v * 128.0 + 128.0).round().clamp(0.0, 255.0) as u8);
        }
        kept += 1;
    }
    std::fs::File::create(output)
        .and_then(|mut file| file.write_all(&out))
        .with_context(|| format!("writing {output}"))?;
    println!(
        "{count} splats, kept {kept} ({} dropped as invisible): {} MB",
        count - kept,
        out.len() / 1_000_000
    );
    Ok(())
}
