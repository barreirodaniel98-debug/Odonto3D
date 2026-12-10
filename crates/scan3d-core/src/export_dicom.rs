use rand::Rng;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::Write;
use std::path::Path;
use zip::write::SimpleFileOptions;
use zip::{CompressionMethod, ZipWriter};

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct ExportDicomResult {
    pub path: String,
    pub cortes: usize,
    pub mb: f64,
}

fn inv_lut() -> [u16; 256] {
    let mut l = [0u16; 256];
    for q in 0..256 {
        let v = (((q as f64 + 0.5) * 3500.0 / 255.0).floor() as u32) + 500;
        l[q] = v.min(4000) as u16;
    }
    l
}

fn nuevo_uid() -> String {
    let mut rng = rand::thread_rng();
    let hi: u128 = rng.gen::<u64>() as u128;
    let lo: u128 = rng.gen::<u32>() as u128;
    let n = (hi << 32) | lo;
    let s = format!("2.25.{n}");
    if s.len() > 64 {
        s[..64].to_string()
    } else {
        s
    }
}

fn is_long_vr(vr: &str) -> bool {
    matches!(
        vr,
        "OB" | "OD" | "OF" | "OL" | "OW" | "SQ" | "UC" | "UR" | "UT" | "UN"
    )
}

fn write_tag_raw(out: &mut Vec<u8>, group: u16, elem: u16, vr: &str, payload: &[u8]) {
    out.extend_from_slice(&group.to_le_bytes());
    out.extend_from_slice(&elem.to_le_bytes());
    out.extend_from_slice(&vr.as_bytes()[..2]);
    if is_long_vr(vr) {
        out.extend_from_slice(&0u16.to_le_bytes());
        out.extend_from_slice(&(payload.len() as u32).to_le_bytes());
    } else {
        out.extend_from_slice(&(payload.len() as u16).to_le_bytes());
    }
    out.extend_from_slice(payload);
}

fn write_tag_str(out: &mut Vec<u8>, group: u16, elem: u16, vr: &str, val: &str) {
    let mut bytes = val.as_bytes().to_vec();
    if bytes.len() % 2 == 1 {
        bytes.push(if vr == "UI" { 0x00 } else { 0x20 });
    }
    write_tag_raw(out, group, elem, vr, &bytes);
}

fn write_tag_u16(out: &mut Vec<u8>, group: u16, elem: u16, val: u16) {
    write_tag_raw(out, group, elem, "US", &val.to_le_bytes());
}

fn write_tag_u32(out: &mut Vec<u8>, group: u16, elem: u16, val: u32) {
    write_tag_raw(out, group, elem, "UL", &val.to_le_bytes());
}

fn clean_dicom_date(v: &str) -> String {
    let digits: String = v.chars().filter(|c| c.is_ascii_digit()).collect();
    if digits.len() >= 8 {
        digits[..8].to_string()
    } else {
        String::new()
    }
}

#[allow(clippy::too_many_arguments)]
fn build_dicom_header(
    nx: usize,
    ny: usize,
    sp: f64,
    k: usize,
    study_uid: &str,
    series_uid: &str,
    frame_uid: &str,
    sop_uid: &str,
    pac: Option<&Value>,
    anonimo: bool,
) -> Vec<u8> {
    let mut meta_body = Vec::with_capacity(256);
    write_tag_raw(&mut meta_body, 0x0002, 0x0001, "OB", &[0x00, 0x01]);
    write_tag_str(
        &mut meta_body,
        0x0002,
        0x0002,
        "UI",
        "1.2.840.10008.5.1.4.1.1.2",
    );
    write_tag_str(&mut meta_body, 0x0002, 0x0003, "UI", sop_uid);
    write_tag_str(&mut meta_body, 0x0002, 0x0010, "UI", "1.2.840.10008.1.2.1");
    write_tag_str(
        &mut meta_body,
        0x0002,
        0x0012,
        "UI",
        "1.2.826.0.1.3680043.8.498.1",
    );
    write_tag_str(&mut meta_body, 0x0002, 0x0013, "SH", "SCAN3D_1");

    let mut out = Vec::with_capacity(1024);
    out.resize(128, 0);
    out.extend_from_slice(b"DICM");
    write_tag_u32(&mut out, 0x0002, 0x0000, meta_body.len() as u32);
    out.extend_from_slice(&meta_body);

    let pstr = |key: &str| -> &str {
        if anonimo {
            ""
        } else {
            pac.and_then(|p| p.get(key))
                .and_then(|v| v.as_str())
                .unwrap_or("")
        }
    };

    let z_pos = format!("{:.6}", k as f64 * sp);
    let sp_str = format!("{sp:.6}");

    write_tag_str(&mut out, 0x0008, 0x0005, "CS", "ISO_IR 192");
    write_tag_str(&mut out, 0x0008, 0x0008, "CS", "ORIGINAL\\PRIMARY\\AXIAL");
    write_tag_str(&mut out, 0x0008, 0x0016, "UI", "1.2.840.10008.5.1.4.1.1.2");
    write_tag_str(&mut out, 0x0008, 0x0018, "UI", sop_uid);

    let study_date = clean_dicom_date(
        pac.and_then(|p| p.get("fecha"))
            .and_then(|v| v.as_str())
            .unwrap_or(""),
    );
    if !study_date.is_empty() {
        write_tag_str(&mut out, 0x0008, 0x0020, "DA", &study_date);
    }
    write_tag_str(&mut out, 0x0008, 0x0060, "CS", "CT");
    if !pstr("institucion").is_empty() {
        write_tag_str(&mut out, 0x0008, 0x0080, "LO", pstr("institucion"));
    }

    if !pstr("nombre").is_empty() {
        write_tag_str(&mut out, 0x0010, 0x0010, "PN", pstr("nombre"));
    }
    if !pstr("id").is_empty() {
        write_tag_str(&mut out, 0x0010, 0x0020, "LO", pstr("id"));
    }
    let nac = clean_dicom_date(pstr("nac"));
    if !nac.is_empty() {
        write_tag_str(&mut out, 0x0010, 0x0030, "DA", &nac);
    }
    if !pstr("sexo").is_empty() {
        write_tag_str(&mut out, 0x0010, 0x0040, "CS", pstr("sexo"));
    }

    write_tag_str(&mut out, 0x0018, 0x0050, "DS", &sp_str);
    write_tag_str(&mut out, 0x0018, 0x0088, "DS", &sp_str);
    write_tag_str(&mut out, 0x0020, 0x000d, "UI", study_uid);
    write_tag_str(&mut out, 0x0020, 0x000e, "UI", series_uid);
    write_tag_str(&mut out, 0x0020, 0x0011, "IS", "1");
    write_tag_str(&mut out, 0x0020, 0x0013, "IS", &(k + 1).to_string());
    write_tag_str(&mut out, 0x0020, 0x0032, "DS", &format!("0\\0\\{z_pos}"));
    write_tag_str(&mut out, 0x0020, 0x0037, "DS", "1\\0\\0\\0\\1\\0");
    write_tag_str(&mut out, 0x0020, 0x0052, "UI", frame_uid);
    write_tag_str(&mut out, 0x0020, 0x1041, "DS", &z_pos);

    write_tag_u16(&mut out, 0x0028, 0x0002, 1);
    write_tag_str(&mut out, 0x0028, 0x0004, "CS", "MONOCHROME2");
    write_tag_u16(&mut out, 0x0028, 0x0010, ny as u16);
    write_tag_u16(&mut out, 0x0028, 0x0011, nx as u16);
    write_tag_str(&mut out, 0x0028, 0x0030, "DS", &format!("{sp_str}\\{sp_str}"));
    write_tag_u16(&mut out, 0x0028, 0x0100, 16);
    write_tag_u16(&mut out, 0x0028, 0x0101, 16);
    write_tag_u16(&mut out, 0x0028, 0x0102, 15);
    write_tag_u16(&mut out, 0x0028, 0x0103, 0);
    write_tag_str(&mut out, 0x0028, 0x1050, "DS", "1000");
    write_tag_str(&mut out, 0x0028, 0x1051, "DS", "3000");
    write_tag_str(&mut out, 0x0028, 0x1052, "DS", "-1000");
    write_tag_str(&mut out, 0x0028, 0x1053, "DS", "1");

    // PixelData header (OW)
    out.extend_from_slice(&0x7fe0u16.to_le_bytes());
    out.extend_from_slice(&0x0010u16.to_le_bytes());
    out.extend_from_slice(b"OW");
    out.extend_from_slice(&0u16.to_le_bytes());
    out.extend_from_slice(&((nx * ny * 2) as u32).to_le_bytes());
    out
}

pub fn write_dicom_zip(
    destino: &Path,
    meta: &Value,
    vol: &[u8],
    anonimo: bool,
    carpeta: Option<&str>,
) -> Result<ExportDicomResult, String> {
    let nx = meta.get("nx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let ny = meta.get("ny").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let nz = meta.get("nz").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let sp = meta.get("sp").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if nx == 0 || ny == 0 || nz == 0 || !sp.is_finite() || sp <= 0.0 {
        return Err("Los metadatos del volumen no son válidos para exportar a DICOM.".to_string());
    }
    let area = nx * ny;
    if vol.len() != area * nz {
        return Err("El volumen no coincide con las dimensiones indicadas.".to_string());
    }

    let lut = inv_lut();
    let study_uid = nuevo_uid();
    let series_uid = nuevo_uid();
    let frame_uid = nuevo_uid();
    let base_raw = carpeta
        .map(|s| s.to_string())
        .or_else(|| destino.file_stem().and_then(|s| s.to_str()).map(|s| s.to_string()))
        .unwrap_or_else(|| "estudio".to_string());
    let base_folder: String = base_raw
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '_'
            } else {
                c
            }
        })
        .collect();
    let base_folder = if base_folder.trim().is_empty() {
        "estudio".to_string()
    } else {
        base_folder.trim().to_string()
    };

    if let Some(parent) = destino.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = destino.with_extension(format!("zip.exportando-{}", std::process::id()));
    let pac = meta.get("paciente");

    let write_res: Result<(), String> = (|| {
        let f = File::create(&tmp).map_err(|e| e.to_string())?;
        let mut zw = ZipWriter::new(f);
        let opts = SimpleFileOptions::default()
            .compression_method(CompressionMethod::Deflated)
            .compression_level(Some(1));
        let mut px_buf = vec![0u8; area * 2];

        for k in 0..nz {
            let slice = &vol[k * area..(k + 1) * area];
            for (i, &q) in slice.iter().enumerate() {
                let u = lut[q as usize].to_le_bytes();
                px_buf[i * 2] = u[0];
                px_buf[i * 2 + 1] = u[1];
            }
            let sop_uid = nuevo_uid();
            let hdr = build_dicom_header(
                nx,
                ny,
                sp,
                k,
                &study_uid,
                &series_uid,
                &frame_uid,
                &sop_uid,
                pac,
                anonimo,
            );
            let entry_name = format!("{base_folder}/slice_{:04}.dcm", k + 1);
            zw.start_file(entry_name, opts).map_err(|e| e.to_string())?;
            zw.write_all(&hdr).map_err(|e| e.to_string())?;
            zw.write_all(&px_buf).map_err(|e| e.to_string())?;
        }
        zw.finish().map_err(|e| e.to_string())?;
        Ok(())
    })();

    if let Err(e) = write_res {
        let _ = fs::remove_file(&tmp);
        return Err(e);
    }

    fs::rename(&tmp, destino).map_err(|e| {
        let _ = fs::remove_file(&tmp);
        e.to_string()
    })?;

    let size = fs::metadata(destino).map(|m| m.len()).unwrap_or(0);
    let mb = ((size as f64 / 1048576.0) * 10.0).round() / 10.0;
    Ok(ExportDicomResult {
        path: destino.to_string_lossy().to_string(),
        cortes: nz,
        mb,
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::archive::load_input;

    #[test]
    fn export_dicom_zip_and_reimport_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let zip_path = dir.path().join("test_cbct.zip");
        let (nx, ny, nz) = (24, 20, 22);
        let vol: Vec<u8> = (0..(nx * ny * nz)).map(|i| ((i * 11) % 250) as u8).collect();
        let meta = serde_json::json!({
            "nx": nx,
            "ny": ny,
            "nz": nz,
            "sp": 0.25,
            "paciente": { "nombre": "Juan Perez", "id": "12345", "fecha": "20261210" }
        });
        let exp = write_dicom_zip(&zip_path, &meta, &vol, false, Some("caso_test")).unwrap();
        assert_eq!(exp.cortes, nz);

        let loaded = load_input(&zip_path).unwrap();
        assert_eq!(loaded.meta.nx, nx);
        assert_eq!(loaded.meta.ny, ny);
        assert_eq!(loaded.meta.nz, nz);
        assert!((loaded.meta.sp - 0.25).abs() < 1e-5);
        assert_eq!(loaded.vol.len(), vol.len());
        // Verifica exactitud de cuantización ida y vuelta (tolerancia <= 1 por redondeo)
        for (a, b) in loaded.vol.iter().zip(vol.iter()) {
            assert!((*a as i32 - *b as i32).abs() <= 1);
        }
    }
}
