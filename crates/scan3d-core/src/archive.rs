use crate::dicom::{load_dicom_dir_with_progress, LoadedStudy};
use std::fs::{self, File};
use std::io::{self, Read};
use std::path::Path;
use zip::ZipArchive;

const MAX_ARCHIVOS: usize = 10_000;
const MAX_BYTES: u64 = 3 * 1024 * 1024 * 1024; // 3 GB

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum InputKind {
    Dir,
    File,
    Zip,
    Rar,
}

fn omitir_entrada(nombre: &str) -> bool {
    let norm = nombre.replace('\\', "/");
    if norm.is_empty() || norm.ends_with('/') {
        return true;
    }
    let partes: Vec<&str> = norm.split('/').filter(|s| !s.is_empty()).collect();
    if partes.is_empty()
        || partes.iter().any(|p| {
            let pl = p.to_ascii_lowercase();
            *p == "__MACOSX"
                || pl.ends_with(".app")
                || pl.ends_with(".framework")
                || pl.ends_with(".xtra")
                || pl.ends_with(".bundle")
        })
    {
        return true;
    }
    let base = *partes.last().unwrap();
    if base.starts_with('.') {
        return true;
    }
    let lower = base.to_ascii_lowercase();
    const SKIP_EXTS: &[&str] = &[
        ".exe", ".dll", ".msi", ".dmg", ".pkg", ".app", ".so", ".dylib", ".jnilib", ".sys",
        ".ocx", ".cab", ".pdf", ".doc", ".docx", ".xls", ".xlsx", ".ppt", ".pptx", ".mp4",
        ".mov", ".avi", ".mkv", ".wmv", ".mp3", ".wav", ".html", ".htm", ".xml", ".json", ".css",
        ".js", ".txt", ".md", ".ini", ".cfg", ".log", ".bat", ".cmd", ".sh", ".lnk", ".url",
        ".png", ".jpg", ".jpeg", ".gif", ".bmp", ".ico", ".svg", ".ttf", ".otf", ".jar", ".class",
        ".plist", ".x32", ".rsrc", ".dcr", ".properties", ".bfc", ".pf", ".template", ".policy",
        ".security", ".manifest", ".cat", ".mui", ".src", ".zip", ".rar", ".o3d", ".oim", ".vdc",
    ];
    SKIP_EXTS.iter().any(|ext| lower.ends_with(ext))
}

fn nombre_seguro(idx: usize, nombre: &str) -> String {
    let norm = nombre.replace('\\', "/");
    let raw_base = norm.rsplit('/').next().unwrap_or("archivo");
    let mut clean: String = raw_base
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .collect();
    while clean.starts_with('.') {
        clean.remove(0);
    }
    if clean.len() > 80 {
        clean.truncate(80);
    }
    if clean.is_empty() {
        clean = "archivo".to_string();
    }
    format!("f_{idx:05}_{clean}")
}

pub fn detect_input_kind(path: &Path) -> Result<InputKind, String> {
    let md = fs::metadata(path)
        .map_err(|_| "No se encontró la carpeta o el archivo seleccionado.".to_string())?;
    if md.is_dir() {
        return Ok(InputKind::Dir);
    }
    if !md.is_file() {
        return Err("El elemento seleccionado no es una carpeta ni un archivo válido.".to_string());
    }
    let mut h = [0u8; 8];
    let n = File::open(path)
        .and_then(|mut f| f.read(&mut h))
        .unwrap_or(0);
    if n >= 4
        && h[0] == 0x50
        && h[1] == 0x4b
        && ((h[2] == 0x03 && h[3] == 0x04)
            || (h[2] == 0x05 && h[3] == 0x06)
            || (h[2] == 0x07 && h[3] == 0x08))
    {
        return Ok(InputKind::Zip);
    }
    if n >= 6
        && h[0] == 0x52
        && h[1] == 0x61
        && h[2] == 0x72
        && h[3] == 0x21
        && h[4] == 0x1a
        && h[5] == 0x07
    {
        return Ok(InputKind::Rar);
    }
    let lower = path.to_string_lossy().to_ascii_lowercase();
    if lower.ends_with(".zip") {
        return Ok(InputKind::Zip);
    }
    if lower.ends_with(".rar") {
        return Ok(InputKind::Rar);
    }
    Ok(InputKind::File)
}

pub fn extract_zip(zip_path: &Path, dest: &Path) -> Result<usize, String> {
    extract_zip_with_progress(zip_path, dest, |_, _| {})
}

fn extract_zip_with_progress<F>(zip_path: &Path, dest: &Path, on_progress: F) -> Result<usize, String>
where
    F: Fn(u8, &str),
{
    let file = File::open(zip_path)
        .map_err(|_| "No se pudo abrir el archivo ZIP: puede estar dañado o incompleto.".to_string())?;
    let mut archive = ZipArchive::new(file)
        .map_err(|_| "No se pudo leer el archivo ZIP: puede estar dañado o incompleto.".to_string())?;
    let total = archive.len().max(1);
    let mut archivos = 0usize;
    let mut bytes = 0u64;
    let mut last_pct = 4u8;
    on_progress(4, "Extrayendo archivo ZIP…");

    for i in 0..archive.len() {
        let mut entry = archive.by_index(i).map_err(|e| {
            let msg = e.to_string().to_ascii_lowercase();
            if msg.contains("password") || msg.contains("encrypt") {
                "Este archivo ZIP está protegido con contraseña. Descomprímalo primero o pida una copia sin clave.".to_string()
            } else {
                "No se pudo extraer un archivo del ZIP: puede estar dañado o usar un método no compatible.".to_string()
            }
        })?;
        if entry.is_dir() || omitir_entrada(entry.name()) {
            continue;
        }
        if entry.encrypted() {
            return Err("Este archivo ZIP está protegido con contraseña. Descomprímalo primero o pida una copia sin clave.".to_string());
        }
        archivos += 1;
        if archivos > MAX_ARCHIVOS {
            return Err(format!(
                "El archivo ZIP contiene demasiados archivos (máximo {MAX_ARCHIVOS})."
            ));
        }
        if bytes.saturating_add(entry.size()) > MAX_BYTES {
            return Err(
                "El archivo ZIP supera el límite permitido (3 GB) al descomprimirse.".to_string(),
            );
        }
        let out_path = dest.join(nombre_seguro(archivos, entry.name()));
        let mut out_file = File::create(&out_path)
            .map_err(|_| "No se pudo escribir un archivo temporal al abrir el ZIP.".to_string())?;
        let copied = io::copy(&mut entry, &mut out_file)
            .map_err(|_| "No se pudo extraer un archivo del ZIP: puede estar dañado.".to_string())?;
        bytes = bytes.saturating_add(copied);
        if bytes > MAX_BYTES {
            return Err(
                "El archivo ZIP supera el límite permitido (3 GB) al descomprimirse.".to_string(),
            );
        }
        let pct = 4u8 + ((((i + 1) * 18) / total) as u8).min(18);
        if pct > last_pct {
            last_pct = pct;
            on_progress(pct, &format!("Extrayendo ZIP ({}/{})…", i + 1, total));
        }
    }
    Ok(archivos)
}

pub fn extract_rar(rar_path: &Path, dest: &Path) -> Result<usize, String> {
    let mut archive = unrar::Archive::new(rar_path)
        .open_for_processing()
        .map_err(|e| {
            let msg = e.to_string().to_ascii_lowercase();
            if msg.contains("password") || msg.contains("encrypt") {
                "Este archivo RAR está protegido con contraseña. Descomprímalo primero o pida una copia sin clave.".to_string()
            } else {
                "No se pudo abrir el archivo RAR: puede estar dañado o incompleto.".to_string()
            }
        })?;

    let mut archivos = 0usize;
    let mut bytes = 0u64;

    while let Some(header) = archive.read_header().map_err(|e| {
        let msg = e.to_string().to_ascii_lowercase();
        if msg.contains("password") || msg.contains("encrypt") {
            "Este archivo RAR está protegido con contraseña. Descomprímalo primero o pida una copia sin clave.".to_string()
        } else {
            "No se pudo leer el archivo RAR: puede estar dañado o incompleto.".to_string()
        }
    })? {
        let entry = header.entry();
        let name = entry.filename.to_string_lossy().to_string();
        if entry.is_directory() || omitir_entrada(&name) {
            archive = header
                .skip()
                .map_err(|_| "No se pudo leer una entrada del archivo RAR.".to_string())?;
            continue;
        }
        if entry.is_encrypted() {
            return Err("Este archivo RAR está protegido con contraseña. Descomprímalo primero o pida una copia sin clave.".to_string());
        }
        if entry.is_split() {
            return Err("Este archivo RAR está dividido en varias partes. Descomprímalo primero en una carpeta y ábrala.".to_string());
        }
        archivos += 1;
        if archivos > MAX_ARCHIVOS {
            return Err(format!(
                "El archivo RAR contiene demasiados archivos (máximo {MAX_ARCHIVOS})."
            ));
        }
        bytes = bytes.saturating_add(entry.unpacked_size);
        if bytes > MAX_BYTES {
            return Err(
                "El archivo RAR supera el límite permitido (3 GB) al descomprimirse.".to_string(),
            );
        }
        let out_path = dest.join(nombre_seguro(archivos, &name));
        archive = header.extract_to(&out_path).map_err(|e| {
            let msg = e.to_string().to_ascii_lowercase();
            if msg.contains("password") || msg.contains("encrypt") {
                "Este archivo RAR está protegido con contraseña. Descomprímalo primero o pida una copia sin clave.".to_string()
            } else {
                "No se pudo extraer un archivo del RAR: puede estar dañado o usar un formato no compatible.".to_string()
            }
        })?;
    }
    Ok(archivos)
}

pub fn load_input(path: &Path) -> Result<LoadedStudy, String> {
    load_input_with_progress(path, |_, _| {})
}

pub fn load_input_with_progress<F>(path: &Path, on_progress: F) -> Result<LoadedStudy, String>
where
    F: Fn(u8, &str) + Sync,
{
    let kind = detect_input_kind(path)?;
    match kind {
        InputKind::Dir | InputKind::File => load_dicom_dir_with_progress(path, on_progress),
        InputKind::Zip | InputKind::Rar => {
            let tmp = tempfile::Builder::new()
                .prefix("scan3d-ext-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let (n, label) = if kind == InputKind::Zip {
                (extract_zip_with_progress(path, tmp.path(), &on_progress)?, "ZIP")
            } else {
                on_progress(8, "Extrayendo archivo RAR…");
                let c = extract_rar(path, tmp.path())?;
                on_progress(22, "Archivo RAR extraído…");
                (c, "RAR")
            };
            if n == 0 {
                return Err(format!(
                    "No encontré archivos DICOM dentro de este archivo {label}."
                ));
            }
            let mut study = load_dicom_dir_with_progress(tmp.path(), |p, msg| {
                // Escala 4..84 de load_dicom_dir a 24..84
                let scaled = 24u8 + (((p.saturating_sub(4) as u16) * 60) / 80) as u8;
                on_progress(scaled.min(84), msg);
            })?;
            let sin_nombre_pac = study
                .meta
                .paciente
                .as_ref()
                .map(|p| p.nombre.trim().is_empty())
                .unwrap_or(true);
            if sin_nombre_pac {
                if let Some(stem) = path.file_stem().and_then(|s| s.to_str()) {
                    study.meta.nombre = stem.to_string();
                }
            }
            Ok(study)
        }
    }
}
