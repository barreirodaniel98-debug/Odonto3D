use dicom_dictionary_std::tags;
use dicom_object::{open_file, DefaultDicomObject, InMemDicomObject, OpenFileOptions, Tag};
use dicom_pixeldata::{ConvertOptions, ModalityLutOption, PixelDecoder, VoiLutOption};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU8, AtomicUsize, Ordering};

const TOL_HUECO: f64 = 1.5;
const TOL_INCL: f64 = 0.9998476951563913; // cos(1 deg)
const TOL_ISO: f64 = 0.001;
use crate::{MAX_EJE, MAX_VOL_BYTES as MAX_VOL};

// Secuencias Enhanced CT / Enhanced Multiframe CBCT (Planmeca, Carestream, NewTom, Morita, Vatech, i-CAT)
const TAG_SHARED_FG: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG: Tag = Tag(0x5200, 0x9230);
const TAG_PIXEL_MEASURES_SEQ: Tag = Tag(0x0028, 0x9110);
const TAG_PLANE_POS_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_PLANE_ORI_SEQ: Tag = Tag(0x0020, 0x9116);
const TAG_PIXEL_VAL_TRANS_SEQ: Tag = Tag(0x0028, 0x9145);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct PatientMeta {
    pub nombre: String,
    pub id: String,
    pub nac: String,
    pub sexo: String,
    pub fecha: String,
    pub institucion: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RemuestreoMeta {
    #[serde(rename = "stOriginal")]
    pub st_original: f64,
    #[serde(rename = "nzOriginal")]
    pub nz_original: usize,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct StudyMeta {
    pub nx: usize,
    pub ny: usize,
    pub nz: usize,
    pub sp: f64,
    pub st: f64,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub remuestreo: Option<RemuestreoMeta>,
    #[serde(rename = "sinEscala", skip_serializing_if = "Option::is_none")]
    pub sin_escala: Option<bool>,
    pub nombre: String,
    #[serde(skip_serializing_if = "Option::is_none")]
    pub paciente: Option<PatientMeta>,
    #[serde(rename = "otrasSeries")]
    pub otras_series: usize,
    pub saltados: usize,
    pub avisos: Vec<String>,
}

#[derive(Debug, Clone)]
pub struct LoadedStudy {
    pub meta: StudyMeta,
    pub vol: Vec<u8>,
}

fn skip_non_dicom_name(name: &str) -> bool {
    let lower = name.to_ascii_lowercase();
    if lower.starts_with('.') {
        return true;
    }
    const SKIP_EXTS: &[&str] = &[
        ".exe", ".dll", ".msi", ".dmg", ".pkg", ".app", ".so", ".dylib", ".jnilib", ".sys",
        ".ocx", ".cab", ".bat", ".cmd", ".sh", ".ps1", ".vbs", ".js", ".ts", ".css", ".html",
        ".htm", ".xml", ".json", ".yaml", ".yml", ".ini", ".cfg", ".conf", ".log", ".txt", ".md",
        ".rtf", ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".png", ".jpg",
        ".jpeg", ".gif", ".bmp", ".ico", ".svg", ".webp", ".tif", ".tiff", ".mp4", ".mov",
        ".avi", ".mkv", ".wmv", ".mp3", ".wav", ".ttf", ".otf", ".woff", ".woff2", ".zip",
        ".rar", ".7z", ".tar", ".gz", ".o3d", ".oim", ".vdc", ".stl", ".ply", ".obj", ".db",
        ".sqlite", ".lnk", ".url", ".inf", ".chm", ".hlp", ".cur", ".ani", ".lic", ".key",
        ".pem", ".crt", ".jar", ".class", ".py", ".pyc", ".pak", ".properties", ".plist", ".x32",
        ".rsrc", ".dcr", ".bfc", ".pf", ".template", ".policy", ".security", ".framework",
        ".xtra", ".manifest", ".cat", ".mui", ".src",
    ];
    SKIP_EXTS.iter().any(|ext| lower.ends_with(ext))
}

fn is_likely_dicom(path: &Path) -> bool {
    let Ok(mut f) = fs::File::open(path) else {
        return false;
    };
    let Ok(md) = f.metadata() else { return false };
    if md.len() < 132 {
        return false;
    }
    use std::io::Read;
    let mut buf = [0u8; 132];
    if f.read_exact(&mut buf).is_err() {
        return false;
    }
    if &buf[128..132] == b"DICM" {
        return true;
    }
    // DICOM antiguo sin preámbulo de 128 bytes: suele empezar con grupo 0x0008 (little-endian)
    let g = u16::from_le_bytes([buf[0], buf[1]]);
    matches!(g, 0x0002 | 0x0008)
}

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if dir.is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        let Some(name) = p.file_name().and_then(|s| s.to_str()) else {
            continue;
        };
        if name.starts_with('.') || name == "__MACOSX" {
            continue;
        }
        if p.is_dir() {
            let lower = name.to_ascii_lowercase();
            if lower.ends_with(".app")
                || lower.ends_with(".framework")
                || lower.ends_with(".xtra")
                || lower.ends_with(".bundle")
            {
                continue;
            }
            walk_files(&p, out);
        } else if !skip_non_dicom_name(name) {
            out.push(p);
        }
    }
}

fn tag_str_in(obj: &InMemDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim_matches('\0').trim().to_string())
        .unwrap_or_default()
}

fn tag_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    tag_str_in(obj, tag)
}

fn seq_item(obj: &InMemDicomObject, seq_tag: Tag, idx: usize) -> Option<&InMemDicomObject> {
    obj.element(seq_tag).ok()?.items()?.get(idx)
}

fn nested_tag_str(
    fg: Option<&InMemDicomObject>,
    sub_seq: Tag,
    leaf_tag: Tag,
) -> Option<String> {
    let sub = seq_item(fg?, sub_seq, 0)?;
    let s = tag_str_in(sub, leaf_tag);
    if s.is_empty() {
        None
    } else {
        Some(s)
    }
}

fn first_non_empty<I, S>(it: I) -> String
where
    I: IntoIterator<Item = Option<S>>,
    S: Into<String>,
{
    for item in it.into_iter().flatten() {
        let s: String = item.into();
        if !s.is_empty() {
            return s;
        }
    }
    String::new()
}

fn tag_u16(obj: &DefaultDicomObject, tag: Tag) -> Option<u16> {
    obj.element(tag).ok().and_then(|e| e.to_int::<u16>().ok())
}

fn tag_i32(obj: &DefaultDicomObject, tag: Tag) -> Option<i32> {
    obj.element(tag).ok().and_then(|e| e.to_int::<i32>().ok())
}

fn parse_nums(s: &str) -> Vec<f64> {
    s.split('\\')
        .filter_map(|p| p.trim().parse::<f64>().ok())
        .collect()
}

fn valido(v: f64) -> bool {
    v.is_finite() && v > 0.0
}

fn escala(s: &str) -> Option<(f64, f64)> {
    let n = parse_nums(s);
    if !n.is_empty() && valido(n[0]) {
        let c = if n.len() > 1 && valido(n[1]) {
            n[1]
        } else {
            n[0]
        };
        Some((n[0], c))
    } else {
        None
    }
}

fn compute_normal(o: &[f64]) -> Option<[f64; 3]> {
    if o.len() != 6 || !o.iter().all(|v| v.is_finite()) {
        return None;
    }
    let n = [
        o[1] * o[5] - o[2] * o[4],
        o[2] * o[3] - o[0] * o[5],
        o[0] * o[4] - o[1] * o[3],
    ];
    let l = (n[0] * n[0] + n[1] * n[1] + n[2] * n[2]).sqrt();
    if l > 0.5 {
        Some([n[0] / l, n[1] / l, n[2] / l])
    } else {
        None
    }
}

/// Normaliza el vector de apilado para que en adquisiciones axiales (|nz| >= 0.5)
/// el eje Z crezca siempre de Inferior (z=0) a Superior (z=nz-1, cabeza arriba en LPS).
fn canonical_sort_normal(nor: [f64; 3]) -> [f64; 3] {
    if nor[2].abs() >= 0.5 && nor[2] < 0.0 {
        [-nor[0], -nor[1], -nor[2]]
    } else {
        nor
    }
}

fn apply_inplane_flips(slice: &mut [u8], rows: usize, cols: usize, flip_x: bool, flip_y: bool) {
    if (!flip_x && !flip_y) || rows == 0 || cols == 0 || slice.len() < rows * cols {
        return;
    }
    if flip_x {
        for r in 0..rows {
            let row = &mut slice[r * cols..(r + 1) * cols];
            row.reverse();
        }
    }
    if flip_y {
        for r in 0..(rows / 2) {
            let top = r * cols;
            let bot = (rows - 1 - r) * cols;
            for c in 0..cols {
                slice.swap(top + c, bot + c);
            }
        }
    }
}

fn extract_rescale(
    ds: &DefaultDicomObject,
    shared_fg: Option<&InMemDicomObject>,
    pf_fg: Option<&InMemDicomObject>,
) -> (f64, f64, bool) {
    let slope_s = first_non_empty([
        nested_tag_str(pf_fg, TAG_PIXEL_VAL_TRANS_SEQ, tags::RESCALE_SLOPE),
        Some(tag_str(ds, tags::RESCALE_SLOPE)),
        nested_tag_str(shared_fg, TAG_PIXEL_VAL_TRANS_SEQ, tags::RESCALE_SLOPE),
    ]);
    let inter_s = first_non_empty([
        nested_tag_str(pf_fg, TAG_PIXEL_VAL_TRANS_SEQ, tags::RESCALE_INTERCEPT),
        Some(tag_str(ds, tags::RESCALE_INTERCEPT)),
        nested_tag_str(shared_fg, TAG_PIXEL_VAL_TRANS_SEQ, tags::RESCALE_INTERCEPT),
    ]);
    let mut slope = if slope_s.is_empty() {
        1.0
    } else {
        slope_s.parse::<f64>().unwrap_or(0.0)
    };
    let mut pend_inv = false;
    if !slope.is_finite() || slope == 0.0 {
        slope = 1.0;
        pend_inv = true;
    }
    let inter = inter_s
        .parse::<f64>()
        .ok()
        .filter(|v| v.is_finite())
        .unwrap_or(0.0);
    (slope, inter, pend_inv)
}

fn dr(a: f64, b: f64) -> f64 {
    (a - b).abs() / b
}

struct SliceEntry {
    path: PathBuf,
    z: f64,
    ipp: [f64; 3],
    inst: i64,
    frame: u32,
}

struct SeriesGroup {
    rows: usize,
    cols: usize,
    pf: f64,
    pc: f64,
    sin_escala: bool,
    aprox: bool,
    esc_var: bool,
    iop: String,
    nor: Option<[f64; 3]>,
    flip_x: bool,
    flip_y: bool,
    sbs_neg: bool,
    con_pos: bool,
    esp: Option<f64>,
    sl: Vec<SliceEntry>,
    vistos: HashSet<String>,
}

fn build_quant_lut(
    slope: f64,
    inter: f64,
    mono1: bool,
    bits_stored: u16,
    signed: bool,
    pad: Option<i32>,
) -> Vec<u8> {
    let mut lut = vec![0u8; 65536];
    let bs = if bits_stored > 0 && bits_stored <= 16 {
        bits_stored
    } else {
        16
    };
    let mask = ((1i32 << bs) - 1) as i32;
    let scale = slope * (255.0 / 3500.0);
    let offset = (inter + 500.0) * (255.0 / 3500.0);
    for idx in 0..65536usize {
        let raw = if signed {
            (idx as u16 as i16) as i32
        } else {
            idx as i32
        };
        if let Some(p) = pad {
            if raw == p {
                lut[idx] = 0;
                continue;
            }
        }
        let v = if mono1 {
            if signed { -1 - raw } else { mask - raw }
        } else {
            raw
        };
        let q = v as f64 * scale + offset;
        lut[idx] = q.clamp(0.0, 255.0) as u8;
    }
    lut
}

fn quantize_u16_slice(vals: &[u16], n: usize, lut: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; n];
    for (dst, &raw) in out.iter_mut().zip(vals.iter().take(n)) {
        *dst = lut[raw as usize];
    }
    out
}

fn quantize_i16_slice(vals: &[i16], n: usize, lut: &[u8]) -> Vec<u8> {
    let mut out = vec![0u8; n];
    for (dst, &raw) in out.iter_mut().zip(vals.iter().take(n)) {
        *dst = lut[raw as u16 as usize];
    }
    out
}

fn remuestrear(
    slices: &[Vec<u8>],
    zs: &[f64],
    rows: usize,
    cols: usize,
    pf: f64,
    pc: f64,
    sp: f64,
) -> (Vec<u8>, usize, usize, usize) {
    let nx = (((cols - 1) as f64 * pc / sp).round() as usize) + 1;
    let ny = (((rows - 1) as f64 * pf / sp).round() as usize) + 1;
    let nz = (((zs[zs.len() - 1] - zs[0]) / sp).round() as usize) + 1;

    let build_axis = |m: usize, paso: f64, lim: usize| -> (Vec<usize>, Vec<f32>) {
        let mut i0 = Vec::with_capacity(m);
        let mut f = Vec::with_capacity(m);
        for i in 0..m {
            let x = ((i as f64) * sp / paso).min((lim - 1) as f64);
            let a = (x.floor() as usize).min(lim.saturating_sub(2));
            i0.push(a);
            f.push((x - a as f64) as f32);
        }
        (i0, f)
    };

    let (xi0, xf) = build_axis(nx, pc, cols);
    let (yi0, yf) = build_axis(ny, pf, rows);
    let mut vol = vec![0u8; nx * ny * nz];
    let slice_area = nx * ny;

    vol.par_chunks_mut(slice_area)
        .enumerate()
        .for_each(|(k, out_slice)| {
            let z = (zs[0] + k as f64 * sp).min(zs[zs.len() - 1]);
            let mut a = 0usize;
            while a < zs.len() - 2 && zs[a + 1] <= z {
                a += 1;
            }
            let denom = (zs[a + 1] - zs[a]).max(1e-12);
            let t = ((z - zs[a]) / denom).clamp(0.0, 1.0) as f32;
            let sa = &slices[a];
            let sb = &slices[a + 1];
            let mut cap = vec![0f32; rows * cols];
            for i in 0..cap.len() {
                cap[i] = sa[i] as f32 + (sb[i] as f32 - sa[i] as f32) * t;
            }
            for j in 0..ny {
                let y0 = yi0[j];
                let fy = yf[j];
                let r0 = y0 * cols;
                let r1 = (y0 + 1).min(rows - 1) * cols;
                let o = j * nx;
                for i in 0..nx {
                    let x0 = xi0[i];
                    let x1 = (x0 + 1).min(cols - 1);
                    let fx = xf[i];
                    let v0 = cap[r0 + x0] + (cap[r0 + x1] - cap[r0 + x0]) * fx;
                    let v1 = cap[r1 + x0] + (cap[r1 + x1] - cap[r1 + x0]) * fx;
                    out_slice[o + i] = (v0 + (v1 - v0) * fy).round().clamp(0.0, 255.0) as u8;
                }
            }
        });

    (vol, nx, ny, nz)
}

pub fn load_dicom_dir(dir: &Path) -> Result<LoadedStudy, String> {
    load_dicom_dir_with_progress(dir, |_, _| {})
}

pub fn load_dicom_dir_with_progress<F>(dir: &Path, on_progress: F) -> Result<LoadedStudy, String>
where
    F: Fn(u8, &str) + Sync,
{
    on_progress(4, "Buscando archivos DICOM…");
    let mut files = Vec::new();
    walk_files(dir, &mut files);
    let total_files = files.len().max(1);

    // Pasada 1: filtrar rápido por cabecera mágica y leer solo cabeceras DICOM en paralelo hasta PixelData
    on_progress(8, "Leyendo cabeceras DICOM…");
    let hdr_done = AtomicUsize::new(0);
    let hdr_last = AtomicU8::new(8);
    let headers: Vec<(PathBuf, Option<DefaultDicomObject>)> = files
        .into_par_iter()
        .filter_map(|p| {
            let done = hdr_done.fetch_add(1, Ordering::Relaxed) + 1;
            let pct = 8u8 + (((done * 16) / total_files) as u8).min(16);
            if pct > hdr_last.load(Ordering::Relaxed) && hdr_last.swap(pct, Ordering::Relaxed) < pct
            {
                on_progress(pct, "Leyendo cabeceras DICOM…");
            }
            if !is_likely_dicom(&p) {
                return None;
            }
            let obj = OpenFileOptions::new()
                .read_until(tags::PIXEL_DATA)
                .open_file(&p)
                .ok();
            Some((p, obj))
        })
        .collect();

    let mut series: HashMap<String, SeriesGroup> = HashMap::new();
    let mut saltados = 0usize;

    for (path, opt_ds) in headers {
        let Some(ds) = opt_ds else {
            saltados += 1;
            continue;
        };
        let rows = tag_u16(&ds, tags::ROWS).unwrap_or(0) as usize;
        let cols = tag_u16(&ds, tags::COLUMNS).unwrap_or(0) as usize;
        let bits_alloc = tag_u16(&ds, tags::BITS_ALLOCATED).unwrap_or(0);
        let samples = tag_u16(&ds, tags::SAMPLES_PER_PIXEL).unwrap_or(1);
        if rows == 0 || cols == 0 || bits_alloc != 16 || samples != 1 {
            saltados += 1;
            continue;
        }

        let nf = tag_str(&ds, tags::NUMBER_OF_FRAMES)
            .parse::<u32>()
            .unwrap_or(1)
            .max(1);
        let inst_f = tag_str(&ds, tags::INSTANCE_NUMBER)
            .parse::<i64>()
            .unwrap_or(0);

        let shared_fg = seq_item(&ds, TAG_SHARED_FG, 0);
        let pf0_fg = seq_item(&ds, TAG_PER_FRAME_FG, 0);

        let top_ipp_str = tag_str(&ds, tags::IMAGE_POSITION_PATIENT);
        let shared_ipp_str = nested_tag_str(shared_fg, TAG_PLANE_POS_SEQ, tags::IMAGE_POSITION_PATIENT)
            .unwrap_or_default();
        let gfov = parse_nums(&tag_str(&ds, TAG_GRID_FRAME_OFFSET_VEC));

        let base_iop_str = first_non_empty([
            Some(tag_str(&ds, tags::IMAGE_ORIENTATION_PATIENT)),
            nested_tag_str(shared_fg, TAG_PLANE_ORI_SEQ, tags::IMAGE_ORIENTATION_PATIENT),
            nested_tag_str(pf0_fg, TAG_PLANE_ORI_SEQ, tags::IMAGE_ORIENTATION_PATIENT),
        ]);

        let base_ps_str = first_non_empty([
            Some(tag_str(&ds, tags::PIXEL_SPACING)),
            nested_tag_str(shared_fg, TAG_PIXEL_MEASURES_SEQ, tags::PIXEL_SPACING),
            nested_tag_str(pf0_fg, TAG_PIXEL_MEASURES_SEQ, tags::PIXEL_SPACING),
        ]);
        let imager_ps_str = tag_str(&ds, tags::IMAGER_PIXEL_SPACING);

        let base_sbs_str = first_non_empty([
            Some(tag_str(&ds, tags::SPACING_BETWEEN_SLICES)),
            nested_tag_str(shared_fg, TAG_PIXEL_MEASURES_SEQ, tags::SPACING_BETWEEN_SLICES),
            nested_tag_str(pf0_fg, TAG_PIXEL_MEASURES_SEQ, tags::SPACING_BETWEEN_SLICES),
        ]);
        let base_st_str = first_non_empty([
            Some(tag_str(&ds, tags::SLICE_THICKNESS)),
            nested_tag_str(shared_fg, TAG_PIXEL_MEASURES_SEQ, tags::SLICE_THICKNESS),
            nested_tag_str(pf0_fg, TAG_PIXEL_MEASURES_SEQ, tags::SLICE_THICKNESS),
        ]);

        let series_uid = tag_str(&ds, tags::SERIES_INSTANCE_UID);
        let sop = tag_str(&ds, tags::SOP_INSTANCE_UID);

        for fr in 0..nf {
            let inst = if nf > 1 {
                inst_f * (nf as i64) + (fr as i64)
            } else {
                inst_f
            };
            let pf_fg = if nf > 1 || shared_fg.is_some() || pf0_fg.is_some() {
                seq_item(&ds, TAG_PER_FRAME_FG, fr as usize)
            } else {
                None
            };

            let raw_iop = nested_tag_str(pf_fg, TAG_PLANE_ORI_SEQ, tags::IMAGE_ORIENTATION_PATIENT)
                .unwrap_or_else(|| base_iop_str.clone());
            let iop_nums = parse_nums(&raw_iop);
            let raw_nor = compute_normal(&iop_nums);
            let sort_nor = raw_nor.map(canonical_sort_normal);
            let is_axial = raw_nor.map(|n| n[2].abs() >= 0.5).unwrap_or(true);
            let flip_x = is_axial && iop_nums.len() == 6 && iop_nums[0] < -0.5;
            let flip_y = is_axial && iop_nums.len() == 6 && iop_nums[4] < -0.5;

            // Posición espacial por frame: en multiframe (nf > 1) exige PlanePositionSequence por frame
            // o GridFrameOffsetVector para no colapsar 500 frames en una misma posición constante.
            let pf_ipp_str =
                nested_tag_str(pf_fg, TAG_PLANE_POS_SEQ, tags::IMAGE_POSITION_PATIENT);
            let mut ipp_vec = if let Some(ref s_ipp) = pf_ipp_str {
                parse_nums(s_ipp)
            } else if nf == 1 {
                let v = parse_nums(&top_ipp_str);
                if v.len() == 3 {
                    v
                } else {
                    parse_nums(&shared_ipp_str)
                }
            } else if gfov.len() == nf as usize {
                let mut base = parse_nums(&top_ipp_str);
                if base.len() != 3 {
                    base = parse_nums(&shared_ipp_str);
                }
                if base.len() == 3 {
                    let off = gfov[fr as usize];
                    let n = raw_nor.unwrap_or([0.0, 0.0, 1.0]);
                    vec![base[0] + n[0] * off, base[1] + n[1] * off, base[2] + n[2] * off]
                } else {
                    Vec::new()
                }
            } else {
                Vec::new()
            };
            if ipp_vec.len() != 3 || !ipp_vec.iter().all(|v| v.is_finite()) {
                ipp_vec.clear();
            }

            let con_pos = ipp_vec.len() == 3;
            let ipp = if con_pos {
                [ipp_vec[0], ipp_vec[1], ipp_vec[2]]
            } else {
                [0.0, 0.0, 0.0]
            };
            let z = if con_pos {
                if let Some(n) = sort_nor {
                    ipp[0] * n[0] + ipp[1] * n[1] + ipp[2] * n[2]
                } else {
                    ipp[2]
                }
            } else {
                inst as f64
            };

            let ps_frame_str = nested_tag_str(pf_fg, TAG_PIXEL_MEASURES_SEQ, tags::PIXEL_SPACING);
            let p0 = ps_frame_str
                .as_deref()
                .and_then(escala)
                .or_else(|| escala(&base_ps_str));
            let ps = p0.or_else(|| escala(&imager_ps_str));

            let iop = if iop_nums.is_empty() {
                String::new()
            } else {
                iop_nums
                    .iter()
                    .map(|v| format!("{:.2}", if v.abs() < 0.005 { 0.0 } else { *v }))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let uid = format!(
                "{}|{}x{}|{}",
                if series_uid.is_empty() { "?" } else { &series_uid },
                rows,
                cols,
                iop
            );

            let sbs_val = nested_tag_str(
                pf_fg,
                TAG_PIXEL_MEASURES_SEQ,
                tags::SPACING_BETWEEN_SLICES,
            )
            .unwrap_or_else(|| base_sbs_str.clone())
            .parse::<f64>()
            .ok()
            .filter(|v| v.is_finite() && *v != 0.0);
            let sbs_neg = sbs_val.map(|v| v < 0.0).unwrap_or(false);
            let st_val = nested_tag_str(pf_fg, TAG_PIXEL_MEASURES_SEQ, tags::SLICE_THICKNESS)
                .unwrap_or_else(|| base_st_str.clone())
                .parse::<f64>()
                .ok()
                .filter(|&v| valido(v));
            let esp = sbs_val.map(|v| v.abs()).filter(|&v| valido(v)).or(st_val);

            let g = series.entry(uid).or_insert_with(|| SeriesGroup {
                rows,
                cols,
                pf: ps.map(|x| x.0).unwrap_or(1.0),
                pc: ps.map(|x| x.1).unwrap_or(1.0),
                sin_escala: ps.is_none(),
                aprox: p0.is_none() && ps.is_some(),
                esc_var: false,
                iop,
                nor: sort_nor,
                flip_x,
                flip_y,
                sbs_neg,
                con_pos: true,
                esp,
                sl: Vec::new(),
                vistos: HashSet::new(),
            });

            if let Some((pf, pc)) = ps {
                if !g.sin_escala && (dr(pf, g.pf) > TOL_ISO || dr(pc, g.pc) > TOL_ISO) {
                    g.esc_var = true;
                }
            }
            let pk = if con_pos {
                format!("z{z:.6}")
            } else {
                format!("n{inst}")
            };
            let clave = if !sop.is_empty() {
                if nf > 1 {
                    format!("{sop}#{fr}")
                } else {
                    sop.clone()
                }
            } else {
                pk.clone()
            };
            if g.vistos.contains(&clave) || g.vistos.contains(&pk) {
                saltados += 1;
                continue;
            }
            g.vistos.insert(clave);
            g.vistos.insert(pk);
            g.sl.push(SliceEntry {
                path: path.clone(),
                z,
                ipp,
                inst,
                frame: fr,
            });
            if !con_pos {
                g.con_pos = false;
            }
        }
    }

    let mut grupos: Vec<SeriesGroup> = series.into_values().collect();
    grupos.sort_by(|a, b| b.sl.len().cmp(&a.sl.len()));
    let otras_series = grupos
        .iter()
        .skip(1)
        .filter(|x| x.sl.len() >= 20)
        .count();

    let mut s = grupos
        .into_iter()
        .next()
        .ok_or_else(|| "No encontré una serie DICOM 3D (CBCT) en esa carpeta.".to_string())?;
    if s.sl.len() < 20 {
        return Err("No encontré una serie DICOM 3D (CBCT) en esa carpeta.".to_string());
    }

    let mut avisos: Vec<String> = Vec::new();
    let sp = s.pf.min(s.pc);
    let mut dif: Vec<f64> = Vec::new();

    if s.con_pos {
        s.sl.sort_by(|a, b| a.z.total_cmp(&b.z));
        let mut uniq: Vec<SliceEntry> = Vec::with_capacity(s.sl.len());
        for q in s.sl {
            if let Some(last) = uniq.last() {
                if q.z - last.z < 0.01 * sp {
                    saltados += 1;
                    continue;
                }
            }
            uniq.push(q);
        }
        s.sl = uniq;
        if s.sl.len() < 20 {
            return Err("No encontré una serie DICOM 3D (CBCT) en esa carpeta.".to_string());
        }
        for i in 1..s.sl.len() {
            dif.push(s.sl[i].z - s.sl[i - 1].z);
        }
    } else {
        s.sl.sort_by_key(|a| a.inst);
        if s.sbs_neg {
            s.sl.reverse();
        }
    }

    let med = if !dif.is_empty() {
        let mut sorted = dif.clone();
        sorted.sort_by(|a, b| a.total_cmp(b));
        sorted[(sorted.len() - 1) >> 1]
    } else {
        s.esp.unwrap_or(s.pf)
    };
    let st = if s.con_pos {
        med
    } else {
        s.esp.unwrap_or(s.pf)
    };
    if !s.con_pos {
        avisos.push(format!(
            "Los cortes no traen todos su posición: se ordenaron por número y se asumió una separación de {:.3} mm entre cortes.",
            st
        ));
    }

    let zs: Vec<f64> = if s.con_pos {
        s.sl.iter().map(|q| q.z).collect()
    } else {
        (0..s.sl.len()).map(|i| i as f64 * st).collect()
    };

    let mut faltan = 0usize;
    if s.con_pos {
        for &d in &dif {
            if d > TOL_HUECO * med {
                faltan += ((d / med).round() as usize).saturating_sub(1);
            }
        }
    }
    if s.con_pos {
        if let Some(nor) = s.nor {
            let a = s.sl[0].ipp;
            let b = s.sl[s.sl.len() - 1].ipp;
            let d = [b[0] - a[0], b[1] - a[1], b[2] - a[2]];
            let l = (d[0] * d[0] + d[1] * d[1] + d[2] * d[2]).sqrt();
            if l > 0.0 && (d[0] * nor[0] + d[1] * nor[1] + d[2] * nor[2]).abs() / l < TOL_INCL {
                avisos.push("Los cortes están inclinados respecto a la imagen (pórtico inclinado): verifique las medidas verticales.".to_string());
            }
        }
    }

    let remu = !s.sin_escala
        && (dr(st, sp) > TOL_ISO
            || dr(s.pf, s.pc) > TOL_ISO
            || faltan > 0
            || dif.iter().any(|&d| dr(d, med) > TOL_ISO));
    if faltan > 0 {
        avisos.push(format!(
            "Faltan {} {} en la serie{}",
            faltan,
            if faltan > 1 { "cortes" } else { "corte" },
            if remu {
                ": se rellenaron por interpolación; revise esa zona antes de medir."
            } else {
                ": las medidas que crucen esa zona no son válidas."
            }
        ));
    }

    let est_dims = if remu {
        (
            (((s.cols - 1) as f64 * s.pc / sp).round() as usize) + 1,
            (((s.rows - 1) as f64 * s.pf / sp).round() as usize) + 1,
            (((zs[zs.len() - 1] - zs[0]) / sp).round() as usize) + 1,
        )
    } else {
        (s.cols, s.rows, s.sl.len())
    };
    if est_dims.0 > MAX_EJE || est_dims.1 > MAX_EJE || est_dims.2 > MAX_EJE {
        return Err("El estudio tiene dimensiones fuera de rango y no se puede abrir.".to_string());
    }
    if est_dims.0.saturating_mul(est_dims.1).saturating_mul(est_dims.2) > MAX_VOL {
        return Err("El estudio es demasiado grande para abrirlo (máximo 1,5 GB).".to_string());
    }

    // Pasada 2: decodificar todos los cortes EN PARALELO con rayon
    let first_meta = open_file(&s.sl[0].path).ok().map(|ds| {
        let g = |t: Tag| tag_str(&ds, t).replace('^', " ").trim().to_string();
        PatientMeta {
            nombre: g(tags::PATIENT_NAME),
            id: g(tags::PATIENT_ID),
            nac: g(tags::PATIENT_BIRTH_DATE),
            sexo: g(tags::PATIENT_SEX),
            fecha: g(tags::STUDY_DATE),
            institucion: g(tags::INSTITUTION_NAME),
        }
    });

    let total_slices = s.sl.len().max(1);
    on_progress(26, &format!("Decodificando {total_slices} cortes…"));
    let dec_done = AtomicUsize::new(0);
    let dec_last = AtomicU8::new(26);

    // Agrupamos por archivo para abrir cada archivo DICOM UNA SOLA VEZ (clave en multiframe de 400–600 frames)
    let mut by_path: HashMap<&Path, Vec<(usize, u32)>> = HashMap::new();
    for (idx, q) in s.sl.iter().enumerate() {
        by_path.entry(q.path.as_path()).or_default().push((idx, q.frame));
    }
    let groups: Vec<(&Path, Vec<(usize, u32)>)> = by_path.into_iter().collect();

    let flip_x = s.flip_x;
    let flip_y = s.flip_y;
    let per_file_results: Result<Vec<Vec<(usize, Vec<u8>, bool)>>, String> = groups
        .into_par_iter()
        .map(|(path, items)| {
            let ds = open_file(path).map_err(|_| {
                format!(
                    "No se pudo leer el archivo {} de la serie.",
                    path.file_name().and_then(|x| x.to_str()).unwrap_or("DICOM")
                )
            })?;
            let rows = tag_u16(&ds, tags::ROWS).unwrap_or(s.rows as u16) as usize;
            let cols = tag_u16(&ds, tags::COLUMNS).unwrap_or(s.cols as u16) as usize;
            let shared_fg = seq_item(&ds, TAG_SHARED_FG, 0);
            let pf0_fg = seq_item(&ds, TAG_PER_FRAME_FG, 0);
            let (base_slope, base_inter, base_pend_inv) = extract_rescale(&ds, shared_fg, pf0_fg);
            let signed = tag_u16(&ds, tags::PIXEL_REPRESENTATION).unwrap_or(0) == 1;
            let bits_stored = tag_u16(&ds, tags::BITS_STORED).unwrap_or(16);
            let mono1 = tag_str(&ds, tags::PHOTOMETRIC_INTERPRETATION) == "MONOCHROME1";
            let pad = tag_i32(&ds, tags::PIXEL_PADDING_VALUE);
            let base_lut =
                build_quant_lut(base_slope, base_inter, mono1, bits_stored, signed, pad);
            let has_per_frame_fg = ds.element(TAG_PER_FRAME_FG).is_ok();
            let n = rows * cols;
            let opts = ConvertOptions::new()
                .with_modality_lut(ModalityLutOption::None)
                .with_voi_lut(VoiLutOption::Identity);
            let fname = path.file_name().and_then(|x| x.to_str()).unwrap_or("DICOM");

            items
                .into_par_iter()
                .map(|(idx, frame)| {
                    let (frame_lut, pend_inv) = if has_per_frame_fg {
                        let pf = seq_item(&ds, TAG_PER_FRAME_FG, frame as usize);
                        let (sl, it, pi) = extract_rescale(&ds, shared_fg, pf);
                        if (sl - base_slope).abs() > 1e-9 || (it - base_inter).abs() > 1e-6 {
                            (
                                Some(build_quant_lut(sl, it, mono1, bits_stored, signed, pad)),
                                pi,
                            )
                        } else {
                            (None, pi || base_pend_inv)
                        }
                    } else {
                        (None, base_pend_inv)
                    };
                    let lut_ref = frame_lut.as_ref().unwrap_or(&base_lut);
                    let decoded = ds
                        .decode_pixel_data_frame(frame)
                        .map_err(|e| format!("No se pudo decodificar {fname}: {e}"))?;
                    let mut u = if signed {
                        let vals = decoded
                            .to_vec_with_options::<i16>(&opts)
                            .map_err(|e| e.to_string())?;
                        quantize_i16_slice(&vals, n, lut_ref)
                    } else {
                        let vals = decoded
                            .to_vec_with_options::<u16>(&opts)
                            .map_err(|e| e.to_string())?;
                        quantize_u16_slice(&vals, n, lut_ref)
                    };
                    apply_inplane_flips(&mut u, rows, cols, flip_x, flip_y);
                    let done = dec_done.fetch_add(1, Ordering::Relaxed) + 1;
                    let pct = 26u8 + (((done * 52) / total_slices) as u8).min(52);
                    if pct > dec_last.load(Ordering::Relaxed)
                        && dec_last.swap(pct, Ordering::Relaxed) < pct
                    {
                        on_progress(pct, &format!("Decodificando cortes ({done}/{total_slices})…"));
                    }
                    Ok((idx, u, pend_inv))
                })
                .collect()
        })
        .collect();

    let mut ordered: Vec<Option<Vec<u8>>> = vec![None; s.sl.len()];
    let mut pend_inv = false;
    for chunk in per_file_results? {
        for (idx, u, p_inv) in chunk {
            if p_inv {
                pend_inv = true;
            }
            ordered[idx] = Some(u);
        }
    }
    let slices: Vec<Vec<u8>> = ordered
        .into_iter()
        .map(|o| o.unwrap_or_else(|| vec![0u8; s.rows * s.cols]))
        .collect();

    let n = slices.len();
    let (vol, nx, ny, nz, remuestreo) = if remu {
        on_progress(80, "Ajustando a vóxel cúbico…");
        let (v, nx, ny, nz) = remuestrear(&slices, &zs, s.rows, s.cols, s.pf, s.pc, sp);
        avisos.push(format!(
            "Los cortes venían cada {:.3} mm con píxel de {:.3} × {:.3} mm: se ajustó a vóxel cúbico de {:.3} mm para que las medidas sean correctas.",
            st, s.pf, s.pc, sp
        ));
        (
            v,
            nx,
            ny,
            nz,
            Some(RemuestreoMeta {
                st_original: st,
                nz_original: n,
            }),
        )
    } else {
        on_progress(80, "Ensamblando volumen 3D…");
        let mut v = Vec::with_capacity(n * s.rows * s.cols);
        for sl in slices {
            v.extend_from_slice(&sl);
        }
        (v, s.cols, s.rows, n, None)
    };
    on_progress(84, "Verificando volumen…");

    let sat: usize = vol.par_iter().filter(|&&b| b == 255).count();
    if s.aprox {
        avisos.push("La escala de píxel es aproximada (viene del detector, no del paciente): las medidas pueden diferir un poco.".to_string());
    }
    if s.esc_var {
        avisos.push("Los cortes traen distinta escala de píxel; se usó la del primero: verifique las medidas.".to_string());
    }
    if pend_inv {
        avisos.push("Algunos cortes traen un factor de escala de intensidad inválido; se usó 1.".to_string());
    }
    if s.sin_escala {
        avisos.push("La imagen no trae escala de píxel: las medidas no son válidas.".to_string());
    }
    if (sat as f64) > (vol.len() as f64) * 0.02 {
        avisos.push("Más del 2 % de la imagen está saturada: puede haber metal o un ajuste de brillo errado.".to_string());
    }
    if s.iop.is_empty() {
        avisos.push("La imagen no trae su orientación: verifique el lado derecho e izquierdo antes de medir.".to_string());
    }
    if otras_series > 0 {
        avisos.push(format!(
            "Había {} en la carpeta. Se abrió la de más cortes.",
            if otras_series > 1 {
                format!("{otras_series} series más")
            } else {
                "otra serie".to_string()
            }
        ));
    }
    if saltados > 0 {
        avisos.push(format!(
            "{saltados} {} por no ser parte de la serie.",
            if saltados > 1 {
                "archivos se omitieron"
            } else {
                "archivo se omitió"
            }
        ));
    }

    let nombre = first_meta
        .as_ref()
        .filter(|p| !p.nombre.is_empty())
        .map(|p| p.nombre.clone())
        .unwrap_or_else(|| {
            dir.file_name()
                .and_then(|x| x.to_str())
                .unwrap_or("Estudio")
                .to_string()
        });

    Ok(LoadedStudy {
        meta: StudyMeta {
            nx,
            ny,
            nz,
            sp,
            st: if remu { sp } else { st },
            remuestreo,
            sin_escala: if s.sin_escala { Some(true) } else { None },
            nombre,
            paciente: first_meta,
            otras_series,
            saltados,
            avisos,
        },
        vol,
    })
}

/// Voltea un volumen 3D (`nx * ny * nz`) sobre el eje `"z"` (arriba/abajo) o `"x"` (espejo der./izq.).
pub fn flip_volume(vol: &mut [u8], nx: usize, ny: usize, nz: usize, axis: &str) -> Result<(), String> {
    let area = nx.saturating_mul(ny);
    if area == 0 || nz == 0 || vol.len() != area.saturating_mul(nz) {
        return Err("Dimensiones de volumen inválidas.".to_string());
    }
    match axis {
        "z" => {
            let mut tmp = vec![0u8; area];
            for k in 0..(nz / 2) {
                let a = k * area;
                let b = (nz - 1 - k) * area;
                tmp.copy_from_slice(&vol[a..a + area]);
                vol.copy_within(b..b + area, a);
                vol[b..b + area].copy_from_slice(&tmp);
            }
            Ok(())
        }
        "x" => {
            vol.par_chunks_mut(nx).for_each(|row| {
                row.reverse();
            });
            Ok(())
        }
        _ => Err("Eje de volteo no soportado.".to_string()),
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::{DataSetSequence, PixelFragmentSequence, PrimitiveValue, Value as DVal};
    use dicom_core::{DataElement, VR};

    #[test]
    fn enhanced_ct_multiframe_functional_groups_and_lps_z_order() {
        let tmp = tempfile::tempdir().unwrap();
        let dcm_path = tmp.path().join("planmeca_enhanced.dcm");

        let rows = 8u16;
        let cols = 8u16;
        let nf = 24usize;

        // SharedFunctionalGroupsSequence (5200,9229) con PixelMeasures, PlaneOrientation y Rescale
        let mut pm = InMemDicomObject::new_empty();
        pm.put(DataElement::new(tags::PIXEL_SPACING, VR::DS, PrimitiveValue::from("0.1500\\0.1500")));
        pm.put(DataElement::new(tags::SLICE_THICKNESS, VR::DS, PrimitiveValue::from("0.1500")));

        let mut po = InMemDicomObject::new_empty();
        po.put(DataElement::new(
            tags::IMAGE_ORIENTATION_PATIENT,
            VR::DS,
            PrimitiveValue::from("1.0\\0.0\\0.0\\0.0\\1.0\\0.0"),
        ));

        let mut pvt = InMemDicomObject::new_empty();
        pvt.put(DataElement::new(tags::RESCALE_INTERCEPT, VR::DS, PrimitiveValue::from("-1000")));
        pvt.put(DataElement::new(tags::RESCALE_SLOPE, VR::DS, PrimitiveValue::from("1")));

        let mut shared_item = InMemDicomObject::new_empty();
        shared_item.put(DataElement::new(
            TAG_PIXEL_MEASURES_SEQ,
            VR::SQ,
            DVal::Sequence(DataSetSequence::from(vec![pm])),
        ));
        shared_item.put(DataElement::new(
            TAG_PLANE_ORI_SEQ,
            VR::SQ,
            DVal::Sequence(DataSetSequence::from(vec![po])),
        ));
        shared_item.put(DataElement::new(
            TAG_PIXEL_VAL_TRANS_SEQ,
            VR::SQ,
            DVal::Sequence(DataSetSequence::from(vec![pvt])),
        ));

        // PerFrameFunctionalGroupsSequence (5200,9230): Frame 0 = Superior (z = 3.60), Frame 23 = Inferior (z = 0.15)
        let mut pf_items = Vec::with_capacity(nf);
        let mut px_words: Vec<u16> = Vec::with_capacity(nf * (rows as usize) * (cols as usize));
        for fr in 0..nf {
            let z_mm = (nf - fr) as f64 * 0.15;
            let mut pp = InMemDicomObject::new_empty();
            pp.put(DataElement::new(
                tags::IMAGE_POSITION_PATIENT,
                VR::DS,
                PrimitiveValue::from(format!("0\\0\\{z_mm:.4}")),
            ));
            let mut pf = InMemDicomObject::new_empty();
            pf.put(DataElement::new(
                TAG_PLANE_POS_SEQ,
                VR::SQ,
                DVal::Sequence(DataSetSequence::from(vec![pp])),
            ));
            pf_items.push(pf);

            // Frame 0 (Superior) tiene raw=2500 (HU=1500), Frame 23 (Inferior) tiene raw=800 (HU=-200)
            let raw_val = if fr == 0 { 2500u16 } else if fr == nf - 1 { 800u16 } else { 1500u16 };
            for _ in 0..(rows as usize * cols as usize) {
                px_words.push(raw_val);
            }
        }

        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(
            tags::SOP_CLASS_UID,
            VR::UI,
            PrimitiveValue::from("1.2.840.10008.5.1.4.1.1.2.1"),
        ));
        obj.put(DataElement::new(
            tags::SOP_INSTANCE_UID,
            VR::UI,
            PrimitiveValue::from("1.2.826.0.1.3680043.2.100.1"),
        ));
        obj.put(DataElement::new(
            tags::SERIES_INSTANCE_UID,
            VR::UI,
            PrimitiveValue::from("1.2.826.0.1.3680043.2.100.2"),
        ));
        obj.put(DataElement::new(tags::MODALITY, VR::CS, PrimitiveValue::from("CT")));
        obj.put(DataElement::new(tags::SAMPLES_PER_PIXEL, VR::US, PrimitiveValue::from(1u16)));
        obj.put(DataElement::new(
            tags::PHOTOMETRIC_INTERPRETATION,
            VR::CS,
            PrimitiveValue::from("MONOCHROME2"),
        ));
        obj.put(DataElement::new(
            tags::NUMBER_OF_FRAMES,
            VR::IS,
            PrimitiveValue::from(nf.to_string()),
        ));
        obj.put(DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(rows)));
        obj.put(DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(cols)));
        obj.put(DataElement::new(tags::BITS_ALLOCATED, VR::US, PrimitiveValue::from(16u16)));
        obj.put(DataElement::new(tags::BITS_STORED, VR::US, PrimitiveValue::from(12u16)));
        obj.put(DataElement::new(tags::HIGH_BIT, VR::US, PrimitiveValue::from(11u16)));
        obj.put(DataElement::new(tags::PIXEL_REPRESENTATION, VR::US, PrimitiveValue::from(0u16)));
        obj.put(DataElement::new(
            TAG_SHARED_FG,
            VR::SQ,
            DVal::Sequence(DataSetSequence::from(vec![shared_item])),
        ));
        obj.put(DataElement::new(
            TAG_PER_FRAME_FG,
            VR::SQ,
            DVal::Sequence(DataSetSequence::from(pf_items)),
        ));
        let mut px_bytes = Vec::with_capacity(px_words.len() * 2);
        for w in px_words {
            px_bytes.extend_from_slice(&w.to_le_bytes());
        }
        let _ = PixelFragmentSequence::new_fragments(Vec::<Vec<u8>>::new());
        obj.put(DataElement::new(
            tags::PIXEL_DATA,
            VR::OW,
            PrimitiveValue::U8(px_bytes.into()),
        ));

        let file_obj = obj
            .with_meta(
                dicom_object::FileMetaTableBuilder::new()
                    .transfer_syntax("1.2.840.10008.1.2.1")
                    .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2.1")
                    .media_storage_sop_instance_uid("1.2.826.0.1.3680043.2.100.1"),
            )
            .unwrap();
        file_obj.write_to_file(&dcm_path).unwrap();

        let study = load_dicom_dir(tmp.path()).unwrap();
        assert_eq!(study.meta.nx, 8);
        assert_eq!(study.meta.ny, 8);
        assert_eq!(study.meta.nz, 24);
        assert!((study.meta.sp - 0.15).abs() < 1e-6);
        assert!((study.meta.st - 0.15).abs() < 1e-6);
        assert_eq!(study.meta.sin_escala, None);
        assert!(
            !study.meta.avisos.iter().any(|a| a.contains("escala") || a.contains("orientación")),
            "No debe haber falsos avisos de escala u orientación: {:?}",
            study.meta.avisos
        );
        // z=0 debe ser Inferior (Frame 23, HU=-200 -> ~22), z=23 debe ser Superior (Frame 0, HU=1500 -> ~146)
        let z0 = study.vol[0];
        let z_top = study.vol[(nf - 1) * 64];
        assert!(
            z_top > z0 + 80,
            "El corte Superior debe quedar en z=nz-1 y el Inferior en z=0 (z0={z0}, z_top={z_top})"
        );
    }

    #[test]
    fn flip_volume_z_and_x() {
        let mut v = vec![
            1, 2, 3, 4, // z=0
            5, 6, 7, 8, // z=1
        ];
        flip_volume(&mut v, 2, 2, 2, "z").unwrap();
        assert_eq!(v, vec![5, 6, 7, 8, 1, 2, 3, 4]);
        flip_volume(&mut v, 2, 2, 2, "x").unwrap();
        assert_eq!(v, vec![6, 5, 8, 7, 2, 1, 4, 3]);
    }
}
