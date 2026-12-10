use dicom_dictionary_std::tags;
use dicom_object::{open_file, DefaultDicomObject, OpenFileOptions, Tag};
use dicom_pixeldata::{ConvertOptions, ModalityLutOption, PixelDecoder, VoiLutOption};
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use std::collections::{HashMap, HashSet};
use std::fs;
use std::path::{Path, PathBuf};

const TOL_HUECO: f64 = 1.5;
const TOL_INCL: f64 = 0.9998476951563913; // cos(1 deg)
const TOL_ISO: f64 = 0.001;
const MAX_VOL: usize = 1_610_612_736; // 1.5 GB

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

fn walk_files(dir: &Path, out: &mut Vec<PathBuf>) {
    if dir.is_file() {
        out.push(dir.to_path_buf());
        return;
    }
    let Ok(rd) = fs::read_dir(dir) else { return };
    for entry in rd.flatten() {
        let p = entry.path();
        if p.is_dir() {
            walk_files(&p, out);
        } else if let Some(name) = p.file_name().and_then(|s| s.to_str()) {
            if !name.starts_with('.') {
                out.push(p);
            }
        }
    }
}

fn tag_str(obj: &DefaultDicomObject, tag: Tag) -> String {
    obj.element(tag)
        .ok()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim_matches('\0').trim().to_string())
        .unwrap_or_default()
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
    con_pos: bool,
    esp: Option<f64>,
    sl: Vec<SliceEntry>,
    vistos: HashSet<String>,
}

fn quantize_frame(
    vals: &[i32],
    rows: usize,
    cols: usize,
    slope: f64,
    inter: f64,
    mono1: bool,
    bits_stored: u16,
    signed: bool,
    pad: Option<i32>,
) -> Vec<u8> {
    let n = rows * cols;
    let bs = if bits_stored > 0 && bits_stored <= 16 {
        bits_stored
    } else {
        16
    };
    let mask = ((1i32 << bs) - 1) as i32;
    let mut out = vec![0u8; n];
    for (dst, &raw) in out.iter_mut().zip(vals.iter().take(n)) {
        let mut v = raw;
        if let Some(p) = pad {
            if v == p {
                *dst = 0;
                continue;
            }
        }
        if mono1 {
            v = if signed { -1 - v } else { mask - v };
        }
        let q = ((v as f64 * slope + inter) + 500.0) / 3500.0 * 255.0;
        *dst = q.clamp(0.0, 255.0) as u8;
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
    let mut files = Vec::new();
    walk_files(dir, &mut files);

    // Pasada 1: leer solo cabeceras en paralelo hasta PixelData (0x7FE0, 0x0010)
    let headers: Vec<(PathBuf, Option<DefaultDicomObject>)> = files
        .into_par_iter()
        .map(|p| {
            let obj = OpenFileOptions::new()
                .read_until(tags::PIXEL_DATA)
                .open_file(&p)
                .ok();
            (p, obj)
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

        for fr in 0..nf {
            let inst = if nf > 1 {
                inst_f * (nf as i64) + (fr as i64)
            } else {
                inst_f
            };
            let ipp_vec = parse_nums(&tag_str(&ds, tags::IMAGE_POSITION_PATIENT));
            let raw_iop = tag_str(&ds, tags::IMAGE_ORIENTATION_PATIENT);
            let nor = compute_normal(&parse_nums(&raw_iop));
            let con_pos = ipp_vec.len() == 3 && ipp_vec.iter().all(|v| v.is_finite());
            let ipp = if con_pos {
                [ipp_vec[0], ipp_vec[1], ipp_vec[2]]
            } else {
                [0.0, 0.0, 0.0]
            };
            let z = if con_pos {
                if let Some(n) = nor {
                    ipp[0] * n[0] + ipp[1] * n[1] + ipp[2] * n[2]
                } else {
                    ipp[2]
                }
            } else {
                inst as f64
            };

            let p0 = escala(&tag_str(&ds, tags::PIXEL_SPACING));
            let ps = p0.or_else(|| escala(&tag_str(&ds, tags::IMAGER_PIXEL_SPACING)));
            let iop = if raw_iop.is_empty() {
                String::new()
            } else {
                parse_nums(&raw_iop)
                    .iter()
                    .map(|v| format!("{:.2}", if v.abs() < 0.005 { 0.0 } else { *v }))
                    .collect::<Vec<_>>()
                    .join(",")
            };
            let series_uid = tag_str(&ds, tags::SERIES_INSTANCE_UID);
            let uid = format!(
                "{}|{}x{}|{}",
                if series_uid.is_empty() { "?" } else { &series_uid },
                rows,
                cols,
                iop
            );
            let sop = tag_str(&ds, tags::SOP_INSTANCE_UID);

            let esp = [
                tag_str(&ds, tags::SPACING_BETWEEN_SLICES),
                tag_str(&ds, tags::SLICE_THICKNESS),
            ]
            .iter()
            .filter_map(|s| s.parse::<f64>().ok())
            .find(|&v| valido(v));

            let g = series.entry(uid).or_insert_with(|| SeriesGroup {
                rows,
                cols,
                pf: ps.map(|x| x.0).unwrap_or(1.0),
                pc: ps.map(|x| x.1).unwrap_or(1.0),
                sin_escala: ps.is_none(),
                aprox: p0.is_none() && ps.is_some(),
                esc_var: false,
                iop,
                nor,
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
                    sop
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

    let decoded_results: Result<Vec<(Vec<u8>, bool)>, String> = s
        .sl
        .par_iter()
        .map(|q| {
            let ds = open_file(&q.path).map_err(|_| {
                format!(
                    "No se pudo leer el archivo {} de la serie.",
                    q.path.file_name().and_then(|x| x.to_str()).unwrap_or("DICOM")
                )
            })?;
            let rows = tag_u16(&ds, tags::ROWS).unwrap_or(s.rows as u16) as usize;
            let cols = tag_u16(&ds, tags::COLUMNS).unwrap_or(s.cols as u16) as usize;
            let mut slope = tag_str(&ds, tags::RESCALE_SLOPE)
                .parse::<f64>()
                .unwrap_or(1.0);
            let mut pend_inv = false;
            if !slope.is_finite() || slope == 0.0 {
                slope = 1.0;
                pend_inv = true;
            }
            let inter = tag_str(&ds, tags::RESCALE_INTERCEPT)
                .parse::<f64>()
                .ok()
                .filter(|v| v.is_finite())
                .unwrap_or(0.0);
            let signed = tag_u16(&ds, tags::PIXEL_REPRESENTATION).unwrap_or(0) == 1;
            let bits_stored = tag_u16(&ds, tags::BITS_STORED).unwrap_or(16);
            let mono1 = tag_str(&ds, tags::PHOTOMETRIC_INTERPRETATION) == "MONOCHROME1";
            let pad = tag_i32(&ds, tags::PIXEL_PADDING_VALUE);

            let decoded = ds.decode_pixel_data_frame(q.frame).map_err(|e| {
                format!(
                    "No se pudo decodificar {}: {e}",
                    q.path.file_name().and_then(|x| x.to_str()).unwrap_or("DICOM")
                )
            })?;
            let opts = ConvertOptions::new()
                .with_modality_lut(ModalityLutOption::None)
                .with_voi_lut(VoiLutOption::Identity);
            let vals: Vec<i32> = if signed {
                decoded
                    .to_vec_with_options::<i16>(&opts)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|v| v as i32)
                    .collect()
            } else {
                decoded
                    .to_vec_with_options::<u16>(&opts)
                    .map_err(|e| e.to_string())?
                    .into_iter()
                    .map(|v| v as i32)
                    .collect()
            };
            let u = quantize_frame(
                &vals,
                rows,
                cols,
                slope,
                inter,
                mono1,
                bits_stored,
                signed,
                pad,
            );
            Ok((u, pend_inv))
        })
        .collect();

    let decoded = decoded_results?;
    let pend_inv = decoded.iter().any(|(_, p)| *p);
    let slices: Vec<Vec<u8>> = decoded.into_iter().map(|(u, _)| u).collect();

    let n = slices.len();
    let (vol, nx, ny, nz, remuestreo) = if remu {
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
        let mut v = Vec::with_capacity(n * s.rows * s.cols);
        for sl in slices {
            v.extend_from_slice(&sl);
        }
        (v, s.cols, s.rows, n, None)
    };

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
