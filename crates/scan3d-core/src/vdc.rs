use flate2::read::ZlibDecoder;
use flate2::write::ZlibEncoder;
use flate2::Compression;
use rayon::prelude::*;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs::{self, File};
use std::io::{BufReader, Read, Seek, SeekFrom, Write};
use std::path::{Path, PathBuf};
use std::time::UNIX_EPOCH;

const MAX_HEADER_BYTES: usize = 128 * 1024 * 1024;
use crate::{MAX_EJE, MAX_VOL_BYTES};
const DANADO: &str = "El caso está dañado o fue modificado. Ábralo desde una copia de respaldo.";

#[derive(Debug, Clone)]
pub struct CachedCompressed {
    pub path: PathBuf,
    pub off: u64,
    pub len: usize,
    pub mtime_ms: u128,
    pub sig: u32,
}

#[derive(Debug, Clone)]
pub struct LoadedOim {
    pub meta: Value,
    pub state: Value,
    pub vol: Vec<u8>,
    pub path: PathBuf,
    pub comp: Option<CachedCompressed>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct WriteOimResult {
    pub path: String,
    pub mb: f64,
    pub rapido: bool,
    #[serde(skip)]
    pub comp: Option<CachedCompressed>,
}

/// Huella rápida (16 muestras + largo), idéntica a volSig() en odontos-imagen/main.js
pub fn vol_sig(v: &[u8]) -> u32 {
    let mut h = v.len() as u32;
    let step = (v.len() >> 4).max(1);
    let mut i = 0;
    while i < v.len() {
        h = h.wrapping_mul(31).wrapping_add(v[i] as u32);
        i += step;
    }
    h
}

/// Filtro predictivo sin pérdida (L + U - UL), procesado en paralelo por corte con rayon
pub fn filtrar(v: &[u8], nx: usize, ny: usize) -> Vec<u8> {
    let slice_len = nx * ny;
    if slice_len == 0 || v.is_empty() {
        return Vec::new();
    }
    let mut out = vec![0u8; v.len()];
    out.par_chunks_mut(slice_len)
        .zip(v.par_chunks(slice_len))
        .for_each(|(dst, src)| {
            if src.len() < slice_len {
                dst.copy_from_slice(src);
                return;
            }
            for y in 0..ny {
                let row = y * nx;
                for x in 0..nx {
                    let i = row + x;
                    let l = if x > 0 { src[i - 1] as i32 } else { 0 };
                    let u = if y > 0 { src[i - nx] as i32 } else { 0 };
                    let d = if x > 0 && y > 0 {
                        src[i - nx - 1] as i32
                    } else {
                        0
                    };
                    let p = (l + u - d).clamp(0, 255) as u8;
                    dst[i] = src[i].wrapping_sub(p);
                }
            }
        });
    out
}

/// Reconstrucción in-place en paralelo por corte (los cortes son independientes entre sí)
pub fn desfiltrar(d: &mut [u8], nx: usize, ny: usize) {
    let slice_len = nx * ny;
    if slice_len == 0 || d.is_empty() {
        return;
    }
    d.par_chunks_mut(slice_len).for_each(|s| {
        if s.len() < slice_len {
            return;
        }
        for x in 1..nx {
            s[x] = s[x].wrapping_add(s[x - 1]);
        }
        for y in 1..ny {
            let row = y * nx;
            s[row] = s[row].wrapping_add(s[row - nx]);
            for x in 1..nx {
                let i = row + x;
                let u = i - nx;
                let p = (s[i - 1] as i32 + s[u] as i32 - s[u - 1] as i32).clamp(0, 255) as u8;
                s[i] = s[i].wrapping_add(p);
            }
        }
    });
}

fn file_mtime_ms(p: &Path) -> u128 {
    fs::metadata(p)
        .and_then(|m| m.modified())
        .ok()
        .and_then(|t| t.duration_since(UNIX_EPOCH).ok())
        .map(|d| d.as_millis())
        .unwrap_or(0)
}

pub fn read_oim(path: &Path) -> Result<LoadedOim, String> {
    read_oim_with_progress(path, |_, _| {})
}

pub fn read_oim_with_progress<F>(path: &Path, on_progress: F) -> Result<LoadedOim, String>
where
    F: Fn(u8, &str),
{
    on_progress(5, "Leyendo cabecera del caso…");
    let file = File::open(path).map_err(|e| format!("No se pudo abrir el caso: {e}"))?;
    let file_len = file
        .metadata()
        .map_err(|e| format!("No se pudo abrir el caso: {e}"))?
        .len();
    let mut reader = BufReader::with_capacity(256 * 1024, file);

    let mut prefix = [0u8; 8];
    reader
        .read_exact(&mut prefix)
        .map_err(|_| "Este archivo no es un caso de Scan 3D.".to_string())?;
    if &prefix[0..4] != b"OIM1" && &prefix[0..4] != b"VDC1" {
        return Err("Este archivo no es un caso de Scan 3D.".to_string());
    }
    let hl = u32::from_le_bytes([prefix[4], prefix[5], prefix[6], prefix[7]]) as usize;
    if hl < 2 || hl > MAX_HEADER_BYTES || (8 + hl as u64) > file_len {
        return Err(DANADO.to_string());
    }
    let mut head_bytes = vec![0u8; hl];
    reader
        .read_exact(&mut head_bytes)
        .map_err(|_| DANADO.to_string())?;

    let mut head: Value = serde_json::from_slice(&head_bytes).map_err(|_| DANADO.to_string())?;
    let meta = head.get("meta").cloned().ok_or_else(|| DANADO.to_string())?;
    let state = head
        .get_mut("state")
        .ok_or_else(|| DANADO.to_string())?;
    if !state.is_object() {
        return Err(DANADO.to_string());
    }

    let nx = meta.get("nx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let ny = meta.get("ny").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let nz = meta.get("nz").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let sp = meta.get("sp").and_then(|v| v.as_f64()).unwrap_or(0.0);
    if nx == 0 || ny == 0 || nz == 0 || nx > MAX_EJE || ny > MAX_EJE || nz > MAX_EJE || !sp.is_finite() || sp <= 0.0 {
        return Err(DANADO.to_string());
    }
    let total = nx
        .checked_mul(ny)
        .and_then(|v| v.checked_mul(nz))
        .ok_or_else(|| DANADO.to_string())?;
    if total > MAX_VOL_BYTES {
        return Err(DANADO.to_string());
    }

    // Valores por defecto para casos antiguos sin wl, slab o pos
    if let Some(st_obj) = state.as_object_mut() {
        if !st_obj.contains_key("wl") {
            st_obj.insert("wl".to_string(), serde_json::json!({ "L": 1000, "W": 3000 }));
        }
        if !st_obj.contains_key("slab") {
            st_obj.insert("slab".to_string(), serde_json::json!(10));
        }
        if !st_obj.contains_key("pos") {
            st_obj.insert(
                "pos".to_string(),
                serde_json::json!({ "X": nx >> 1, "Y": ny >> 1, "Z": nz >> 1, "ai": 0 }),
            );
        }
    }

    let state = state.clone();

    let comp_off = (8 + hl) as u64;
    let comp_len = (file_len - comp_off) as usize;
    on_progress(10, "Descomprimiendo volumen 3D…");

    let mut decoder = ZlibDecoder::new(reader);
    let mut vol = vec![0u8; total];
    let mut pos = 0usize;
    let mut last_pct = 10u8;
    const CHUNK: usize = 2 * 1024 * 1024;
    while pos < total {
        let end = (pos + CHUNK).min(total);
        let n = decoder
            .read(&mut vol[pos..end])
            .map_err(|_| DANADO.to_string())?;
        if n == 0 {
            return Err(DANADO.to_string());
        }
        pos += n;
        let pct = 10u8 + (((pos as u64 * 58) / total as u64) as u8);
        if pct > last_pct {
            last_pct = pct;
            on_progress(pct, "Descomprimiendo volumen 3D…");
        }
    }
    let mut extra = [0u8; 1];
    if decoder.read(&mut extra).map_err(|_| DANADO.to_string())? != 0 {
        return Err(DANADO.to_string());
    }

    let filtro = head.get("filtro").and_then(|v| v.as_str()).unwrap_or("");
    if filtro == "lud" {
        on_progress(72, "Reconstruyendo cortes…");
        desfiltrar(&mut vol, nx, ny);
    }

    on_progress(82, "Preparando datos del caso…");
    let comp = if filtro == "lud" {
        Some(CachedCompressed {
            path: path.to_path_buf(),
            off: comp_off,
            len: comp_len,
            mtime_ms: file_mtime_ms(path),
            sig: vol_sig(&vol),
        })
    } else {
        None
    };

    Ok(LoadedOim {
        meta,
        state,
        vol,
        path: path.to_path_buf(),
        comp,
    })
}

pub fn write_oim(
    dest: &Path,
    meta: &Value,
    state: &Value,
    vol: &[u8],
    cached: Option<&CachedCompressed>,
) -> Result<WriteOimResult, String> {
    let nx = meta.get("nx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let ny = meta.get("ny").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let nz = meta.get("nz").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    // Mismos límites que read_oim: nunca guardar un caso que luego no se pueda reabrir.
    if nx == 0 || ny == 0 || nz == 0 || nx > MAX_EJE || ny > MAX_EJE || nz > MAX_EJE || vol.len() > MAX_VOL_BYTES {
        return Err(
            "No se pudo guardar: el caso supera el tamaño máximo (1,5 GB) y no se podría volver a abrir."
                .to_string(),
        );
    }
    if nx.checked_mul(ny).and_then(|v| v.checked_mul(nz)) != Some(vol.len()) {
        return Err(
            "No se pudo guardar: los datos del caso no están completos. Vuelva a abrir el caso e inténtelo de nuevo."
                .to_string(),
        );
    }

    let head_json = serde_json::json!({
        "v": 1,
        "filtro": "lud",
        "meta": meta,
        "state": state,
        "fecha": chrono::Utc::now().to_rfc3339(),
    });
    let head_bytes = serde_json::to_vec(&head_json).map_err(|e| e.to_string())?;
    let sig = vol_sig(vol);

    let mut comp: Option<Vec<u8>> = None;
    if let Some(c) = cached {
        if c.sig == sig {
            if let Ok(md) = fs::metadata(&c.path) {
                if file_mtime_ms(&c.path) == c.mtime_ms && md.len() == c.off + c.len as u64 {
                    if let Ok(mut f) = fs::File::open(&c.path) {
                        if f.seek(SeekFrom::Start(c.off)).is_ok() {
                            let mut buf = vec![0u8; c.len];
                            if f.read_exact(&mut buf).is_ok() {
                                comp = Some(buf);
                            }
                        }
                    }
                }
            }
        }
    }

    let recomprimio = comp.is_none();
    let comp_bytes = match comp {
        Some(c) => c,
        None => {
            let filtered = filtrar(vol, nx, ny);
            let mut enc = ZlibEncoder::new(Vec::new(), Compression::new(4));
            enc.write_all(&filtered).map_err(|e| e.to_string())?;
            enc.finish().map_err(|e| e.to_string())?
        }
    };

    if let Some(parent) = dest.parent() {
        fs::create_dir_all(parent).map_err(|e| e.to_string())?;
    }
    let tmp = dest.with_extension(format!("oim.guardando-{}", std::process::id()));
    {
        let mut f = fs::File::create(&tmp).map_err(|e| e.to_string())?;
        f.write_all(b"OIM1").map_err(|e| e.to_string())?;
        f.write_all(&(head_bytes.len() as u32).to_le_bytes())
            .map_err(|e| e.to_string())?;
        f.write_all(&head_bytes).map_err(|e| e.to_string())?;
        f.write_all(&comp_bytes).map_err(|e| e.to_string())?;
        f.sync_all().ok();
    }
    if let Err(e) = fs::rename(&tmp, dest) {
        let _ = fs::remove_file(&tmp);
        return Err(format!(
            "No se pudo guardar el archivo (puede estar en uso por otro programa): {e}"
        ));
    }

    let size = fs::metadata(dest).map(|m| m.len()).unwrap_or(0);
    let mb = ((size as f64 / 1048576.0) * 10.0).round() / 10.0;
    let new_cache = CachedCompressed {
        path: dest.to_path_buf(),
        off: 8 + head_bytes.len() as u64,
        len: comp_bytes.len(),
        mtime_ms: file_mtime_ms(dest),
        sig,
    };

    Ok(WriteOimResult {
        path: dest.to_string_lossy().to_string(),
        mb,
        rapido: !recomprimio,
        comp: Some(new_cache),
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn filtrar_desfiltrar_roundtrip() {
        let nx = 32;
        let ny = 24;
        let nz = 5;
        let orig: Vec<u8> = (0..(nx * ny * nz)).map(|i| ((i * 37 + 13) & 255) as u8).collect();
        let mut f = filtrar(&orig, nx, ny);
        desfiltrar(&mut f, nx, ny);
        assert_eq!(f, orig);
    }

    #[test]
    fn oim_write_and_read_roundtrip() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("caso.oim");
        let vol: Vec<u8> = (0..(16 * 16 * 4)).map(|i| ((i * 19) & 255) as u8).collect();
        let meta = serde_json::json!({ "nx": 16, "ny": 16, "nz": 4, "sp": 0.2, "st": 0.2, "nombre": "Prueba" });
        let state = serde_json::json!({ "nombre": "Prueba", "wl": { "L": 1000, "W": 3000 }, "slab": 10, "pos": { "X": 8, "Y": 8, "Z": 2, "ai": 0 } });
        let w = write_oim(&path, &meta, &state, &vol, None).unwrap();
        assert!(!w.rapido);
        let r = read_oim(&path).unwrap();
        assert_eq!(r.vol, vol);
        let w2 = write_oim(&path, &meta, &state, &vol, r.comp.as_ref()).unwrap();
        assert!(w2.rapido);
    }

    /// Antes, un eje de más de 2048 vóxeles se guardaba pero al reabrir salía "dañado".
    #[test]
    fn caso_con_eje_mayor_de_2048_se_reabre() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("largo.oim");
        let (nx, ny, nz) = (2600usize, 3usize, 2usize);
        let vol: Vec<u8> = (0..(nx * ny * nz)).map(|i| ((i * 7) & 255) as u8).collect();
        let meta = serde_json::json!({ "nx": nx, "ny": ny, "nz": nz, "sp": 0.1 });
        let state = serde_json::json!({});
        write_oim(&path, &meta, &state, &vol, None).unwrap();
        let r = read_oim(&path).unwrap();
        assert_eq!(r.vol, vol);
    }

    #[test]
    fn no_guarda_lo_que_no_podria_reabrir() {
        let dir = tempfile::tempdir().unwrap();
        let path = dir.path().join("malo.oim");
        let n = crate::MAX_EJE + 1;
        let vol = vec![0u8; n];
        let meta = serde_json::json!({ "nx": n, "ny": 1, "nz": 1, "sp": 0.1 });
        let err = write_oim(&path, &meta, &serde_json::json!({}), &vol, None).unwrap_err();
        assert!(err.contains("tamaño máximo"));
        assert!(!path.exists());
    }
}
