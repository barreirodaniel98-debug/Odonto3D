use crate::archive::{detect_input_kind, extract_rar, extract_zip, InputKind};
use crate::dicom::load_dicom_dir;
use dicom_dictionary_std::tags;
use dicom_object::{DefaultDicomObject, InMemDicomObject, OpenFileOptions, Tag};
use serde_json::{json, Value};
use std::collections::BTreeMap;
use std::fs::{self, File};
use std::io::Read;
use std::path::{Path, PathBuf};
use zip::ZipArchive;

const TAG_SHARED_FG: Tag = Tag(0x5200, 0x9229);
const TAG_PER_FRAME_FG: Tag = Tag(0x5200, 0x9230);
const TAG_PIXEL_MEASURES_SEQ: Tag = Tag(0x0028, 0x9110);
const TAG_PLANE_POS_SEQ: Tag = Tag(0x0020, 0x9113);
const TAG_PLANE_ORI_SEQ: Tag = Tag(0x0020, 0x9116);
const TAG_PIXEL_VAL_TRANS_SEQ: Tag = Tag(0x0028, 0x9145);
const TAG_GRID_FRAME_OFFSET_VEC: Tag = Tag(0x3004, 0x000C);

fn ext_label(name: &str) -> String {
    let base = name.rsplit(['/', '\\']).next().unwrap_or(name);
    if base.eq_ignore_ascii_case("DICOMDIR") {
        return "DICOMDIR".to_string();
    }
    match base.rfind('.') {
        Some(idx) if idx > 0 && base.len() - idx <= 12 => base[idx..].to_ascii_lowercase(),
        _ => "(sin_ext)".to_string(),
    }
}

fn walk_all_files(dir: &Path, depth: usize, max_depth: &mut usize, out: &mut Vec<(PathBuf, u64)>) {
    if depth > *max_depth {
        *max_depth = depth;
    }
    if dir.is_file() {
        let sz = fs::metadata(dir).map(|m| m.len()).unwrap_or(0);
        out.push((dir.to_path_buf(), sz));
        return;
    }
    if depth > 12 {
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
            walk_all_files(&p, depth + 1, max_depth, out);
        } else {
            let sz = entry.metadata().map(|m| m.len()).unwrap_or(0);
            out.push((p, sz));
        }
    }
}

fn safe_str_in(obj: &InMemDicomObject, tag: Tag, max_len: usize) -> Option<String> {
    let s = obj
        .element(tag)
        .ok()
        .and_then(|e| e.to_str().ok())
        .map(|s| s.trim_matches('\0').trim().to_string())?;
    if s.is_empty() {
        None
    } else {
        Some(s.chars().take(max_len).collect())
    }
}

fn safe_str(obj: &DefaultDicomObject, tag: Tag, max_len: usize) -> Option<String> {
    safe_str_in(obj, tag, max_len)
}

fn seq_item(obj: &InMemDicomObject, seq_tag: Tag, idx: usize) -> Option<&InMemDicomObject> {
    obj.element(seq_tag).ok()?.items()?.get(idx)
}

fn tag_id_list(obj: &InMemDicomObject, limit: usize) -> Vec<String> {
    obj.iter()
        .take(limit)
        .map(|el| {
            let t = el.header().tag;
            format!("{:04X},{:04X}", t.0, t.1)
        })
        .collect()
}

fn extract_fg_summary(fg: &InMemDicomObject) -> Value {
    let sub_tags = tag_id_list(fg, 40);
    let pm = seq_item(fg, TAG_PIXEL_MEASURES_SEQ, 0);
    let pp = seq_item(fg, TAG_PLANE_POS_SEQ, 0);
    let po = seq_item(fg, TAG_PLANE_ORI_SEQ, 0);
    let pv = seq_item(fg, TAG_PIXEL_VAL_TRANS_SEQ, 0);
    json!({
        "sub_secuencias": sub_tags,
        "pixel_spacing": pm.and_then(|o| safe_str_in(o, tags::PIXEL_SPACING, 48)),
        "slice_thickness": pm.and_then(|o| safe_str_in(o, tags::SLICE_THICKNESS, 32)),
        "spacing_between_slices": pm.and_then(|o| safe_str_in(o, tags::SPACING_BETWEEN_SLICES, 32)),
        "image_position_patient": pp.and_then(|o| safe_str_in(o, tags::IMAGE_POSITION_PATIENT, 64)),
        "image_orientation_patient": po.and_then(|o| safe_str_in(o, tags::IMAGE_ORIENTATION_PATIENT, 96)),
        "rescale_intercept": pv.and_then(|o| safe_str_in(o, tags::RESCALE_INTERCEPT, 32)),
        "rescale_slope": pv.and_then(|o| safe_str_in(o, tags::RESCALE_SLOPE, 32)),
    })
}

fn inspect_candidate_file(path: &Path, size_bytes: u64) -> Value {
    let ext = path
        .file_name()
        .and_then(|s| s.to_str())
        .map(ext_label)
        .unwrap_or_else(|| "(sin_ext)".to_string());

    let mut head = [0u8; 132];
    let mut read_n = 0usize;
    if let Ok(mut f) = File::open(path) {
        read_n = f.read(&mut head).unwrap_or(0);
    }
    let has_dicm = read_n >= 132 && &head[128..132] == b"DICM";
    let magic_hex: String = head
        .iter()
        .take(read_n.min(8))
        .map(|b| format!("{b:02X}"))
        .collect::<Vec<_>>()
        .join(" ");

    let Ok(ds) = OpenFileOptions::new()
        .read_until(tags::PIXEL_DATA)
        .open_file(path)
    else {
        return json!({
            "extension": ext,
            "bytes": size_bytes,
            "es_dicom": false,
            "preambulo_dicm": has_dicm,
            "firma_8b_hex": magic_hex,
        });
    };

    // Lista blanca estricta de etiquetas técnicas geométricas y de equipo (CERO 0010,* paciente, CERO clínica/doctor, CERO píxeles)
    let shared_fg = seq_item(&ds, TAG_SHARED_FG, 0).map(extract_fg_summary);
    let pf_items = ds.element(TAG_PER_FRAME_FG).ok().and_then(|e| e.items());
    let per_frame_info = pf_items.map(|items| {
        let n = items.len();
        let first = items.first().map(extract_fg_summary);
        let last = if n > 1 {
            items.last().map(extract_fg_summary)
        } else {
            None
        };
        json!({
            "total_frames_seq": n,
            "frame_0": first,
            "frame_ultimo": last,
        })
    });

    let gfov_info = safe_str(&ds, TAG_GRID_FRAME_OFFSET_VEC, 4096).map(|s| {
        let vals: Vec<f64> = s
            .split('\\')
            .filter_map(|x| x.trim().parse::<f64>().ok())
            .collect();
        json!({
            "cantidad": vals.len(),
            "primero": vals.first().copied(),
            "ultimo": vals.last().copied(),
        })
    });

    json!({
        "extension": ext,
        "bytes": size_bytes,
        "es_dicom": true,
        "preambulo_dicm": has_dicm,
        "transfer_syntax_uid": ds.meta().transfer_syntax(),
        "media_storage_sop_class_uid": ds.meta().media_storage_sop_class_uid(),
        "sop_class_uid": safe_str(&ds, tags::SOP_CLASS_UID, 80),
        "modality": safe_str(&ds, tags::MODALITY, 24),
        "manufacturer": safe_str(&ds, tags::MANUFACTURER, 80),
        "manufacturer_model": safe_str(&ds, tags::MANUFACTURER_MODEL_NAME, 80),
        "software_versions": safe_str(&ds, tags::SOFTWARE_VERSIONS, 64),
        "patient_position": safe_str(&ds, tags::PATIENT_POSITION, 16),
        "rows": safe_str(&ds, tags::ROWS, 16),
        "columns": safe_str(&ds, tags::COLUMNS, 16),
        "number_of_frames": safe_str(&ds, tags::NUMBER_OF_FRAMES, 16),
        "samples_per_pixel": safe_str(&ds, tags::SAMPLES_PER_PIXEL, 16),
        "photometric_interpretation": safe_str(&ds, tags::PHOTOMETRIC_INTERPRETATION, 32),
        "bits_allocated": safe_str(&ds, tags::BITS_ALLOCATED, 16),
        "bits_stored": safe_str(&ds, tags::BITS_STORED, 16),
        "high_bit": safe_str(&ds, tags::HIGH_BIT, 16),
        "pixel_representation": safe_str(&ds, tags::PIXEL_REPRESENTATION, 16),
        "pixel_spacing": safe_str(&ds, tags::PIXEL_SPACING, 48),
        "imager_pixel_spacing": safe_str(&ds, tags::IMAGER_PIXEL_SPACING, 48),
        "slice_thickness": safe_str(&ds, tags::SLICE_THICKNESS, 32),
        "spacing_between_slices": safe_str(&ds, tags::SPACING_BETWEEN_SLICES, 32),
        "image_orientation_patient": safe_str(&ds, tags::IMAGE_ORIENTATION_PATIENT, 96),
        "image_position_patient": safe_str(&ds, tags::IMAGE_POSITION_PATIENT, 64),
        "rescale_intercept": safe_str(&ds, tags::RESCALE_INTERCEPT, 32),
        "rescale_slope": safe_str(&ds, tags::RESCALE_SLOPE, 32),
        "window_center": safe_str(&ds, tags::WINDOW_CENTER, 32),
        "window_width": safe_str(&ds, tags::WINDOW_WIDTH, 32),
        "grid_frame_offset_vector": gfov_info,
        "shared_functional_groups": shared_fg,
        "per_frame_functional_groups": per_frame_info,
        "etiquetas_presentes_hex": tag_id_list(&ds, 180),
    })
}

/// Genera un diagnóstico técnico 100% anónimo (cero nombres de archivos, pacientes, clínicas ni imágenes)
/// para agregar compatibilidad con nuevas marcas de tomógrafos CBCT.
pub fn diagnose_input(path: &Path) -> Result<Value, String> {
    let kind = detect_input_kind(path)?;
    let tipo_entrada = match kind {
        InputKind::Dir => "carpeta",
        InputKind::File => "archivo",
        InputKind::Zip => "zip",
        InputKind::Rar => "rar",
    };

    let mut archive_exts: BTreeMap<String, usize> = BTreeMap::new();
    let mut tmp_holder = None;
    let scan_root: PathBuf = match kind {
        InputKind::Dir | InputKind::File => path.to_path_buf(),
        InputKind::Zip => {
            if let Ok(f) = File::open(path) {
                if let Ok(mut z) = ZipArchive::new(f) {
                    for i in 0..z.len() {
                        if let Ok(e) = z.by_index_raw(i) {
                            if !e.is_dir() {
                                *archive_exts.entry(ext_label(e.name())).or_insert(0) += 1;
                            }
                        }
                    }
                }
            }
            let tmp = tempfile::Builder::new()
                .prefix("scan3d-diag-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let _ = extract_zip(path, tmp.path());
            let p = tmp.path().to_path_buf();
            tmp_holder = Some(tmp);
            p
        }
        InputKind::Rar => {
            let tmp = tempfile::Builder::new()
                .prefix("scan3d-diag-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let _ = extract_rar(path, tmp.path());
            let p = tmp.path().to_path_buf();
            tmp_holder = Some(tmp);
            p
        }
    };

    let mut max_depth = 0usize;
    let mut files = Vec::new();
    walk_all_files(&scan_root, 0, &mut max_depth, &mut files);

    let mut ext_counts: BTreeMap<String, usize> = BTreeMap::new();
    let mut total_bytes = 0u64;
    for (p, sz) in &files {
        total_bytes = total_bytes.saturating_add(*sz);
        if let Some(nm) = p.file_name().and_then(|s| s.to_str()) {
            *ext_counts.entry(ext_label(nm)).or_insert(0) += 1;
        }
    }

    // Elegir hasta 3 muestras representativas (el archivo más grande, el primero >= 1KB y el central)
    let mut candidates: Vec<(PathBuf, u64)> = files
        .iter()
        .filter(|(_, sz)| *sz >= 512)
        .cloned()
        .collect();
    candidates.sort_by(|a, b| b.1.cmp(&a.1));

    let mut samples = Vec::new();
    let mut chosen_paths = Vec::new();
    if let Some(largest) = candidates.first() {
        chosen_paths.push(largest.clone());
    }
    if let Some(mid) = files.get(files.len() / 2) {
        if !chosen_paths.iter().any(|(p, _)| p == &mid.0) {
            chosen_paths.push(mid.clone());
        }
    }
    if let Some(last) = candidates.last() {
        if !chosen_paths.iter().any(|(p, _)| p == &last.0) && chosen_paths.len() < 3 {
            chosen_paths.push(last.clone());
        }
    }
    for (p, sz) in chosen_paths.into_iter().take(3) {
        samples.push(inspect_candidate_file(&p, sz));
    }

    let resultado_motor = match load_dicom_dir(&scan_root) {
        Ok(st) => json!({
            "abre_actualmente": true,
            "nx": st.meta.nx,
            "ny": st.meta.ny,
            "nz": st.meta.nz,
            "sp_mm": st.meta.sp,
            "st_mm": st.meta.st,
            "sin_escala": st.meta.sin_escala,
            "otras_series": st.meta.otras_series,
            "saltados": st.meta.saltados,
            "avisos": st.meta.avisos,
        }),
        Err(err) => json!({
            "abre_actualmente": false,
            "error": err,
        }),
    };

    drop(tmp_holder);

    Ok(json!({
        "programa": "Odonto3D",
        "version": env!("CARGO_PKG_VERSION"),
        "sistema": std::env::consts::OS,
        "arquitectura": std::env::consts::ARCH,
        "privacidad": "100% anonimo: sin nombres de paciente, sin rutas personales, sin clinica y sin imagenes",
        "tipo_entrada": tipo_entrada,
        "resumen_archivos": {
            "total_archivos": files.len(),
            "profundidad_carpetas": max_depth,
            "tamano_total_mb": ((total_bytes as f64 / 1_048_576.0) * 10.0).round() / 10.0,
            "extensiones": if !archive_exts.is_empty() { archive_exts } else { ext_counts },
        },
        "muestras_cabecera": samples,
        "resultado_motor": resultado_motor,
    }))
}

#[cfg(test)]
mod tests {
    use super::*;
    use dicom_core::value::PrimitiveValue;
    use dicom_core::{DataElement, VR};

    #[test]
    fn diagnose_strips_all_patient_and_filename_phi() {
        let tmp = tempfile::tempdir().unwrap();
        let sub = tmp.path().join("PACIENTE_SECRETO_12345");
        fs::create_dir_all(&sub).unwrap();
        let fpath = sub.join("JUAN_PEREZ_CEDULA_099999.dcm");

        let mut obj = InMemDicomObject::new_empty();
        obj.put(DataElement::new(tags::PATIENT_NAME, VR::PN, PrimitiveValue::from("PEREZ^JUAN")));
        obj.put(DataElement::new(tags::PATIENT_ID, VR::LO, PrimitiveValue::from("0999998888")));
        obj.put(DataElement::new(tags::INSTITUTION_NAME, VR::LO, PrimitiveValue::from("CLINICA SECRETA")));
        obj.put(DataElement::new(tags::MANUFACTURER, VR::LO, PrimitiveValue::from("SironaTest")));
        obj.put(DataElement::new(tags::MODALITY, VR::CS, PrimitiveValue::from("CT")));
        obj.put(DataElement::new(tags::ROWS, VR::US, PrimitiveValue::from(512u16)));
        obj.put(DataElement::new(tags::COLUMNS, VR::US, PrimitiveValue::from(512u16)));
        obj.put(DataElement::new(tags::PIXEL_DATA, VR::OW, PrimitiveValue::U8(vec![0u8; 1024].into())));

        let file_obj = obj
            .with_meta(
                dicom_object::FileMetaTableBuilder::new()
                    .transfer_syntax("1.2.840.10008.1.2.1")
                    .media_storage_sop_class_uid("1.2.840.10008.5.1.4.1.1.2")
                    .media_storage_sop_instance_uid("1.2.3.4.5"),
            )
            .unwrap();
        file_obj.write_to_file(&fpath).unwrap();

        let rep = diagnose_input(&sub).unwrap();
        let serialized = serde_json::to_string(&rep).unwrap();
        assert!(serialized.contains("SironaTest"));
        assert!(!serialized.contains("PEREZ"));
        assert!(!serialized.contains("JUAN"));
        assert!(!serialized.contains("099999"));
        assert!(!serialized.contains("CLINICA SECRETA"));
        assert!(!serialized.contains("PACIENTE_SECRETO"));
    }
}
