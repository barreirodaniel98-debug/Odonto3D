use crate::dicom::{load_dicom_dir, LoadedStudy};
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
    if partes.is_empty() || partes.contains(&"__MACOSX") {
        return true;
    }
    let base = *partes.last().unwrap();
    if base.starts_with('.') {
        return true;
    }
    let lower = base.to_ascii_lowercase();
    const SKIP_EXTS: &[&str] = &[
        ".exe", ".dll", ".msi", ".dmg", ".pkg", ".app", ".so", ".dylib", ".pdf", ".doc", ".docx",
        ".xls", ".xlsx", ".mp4", ".mov", ".avi", ".mkv", ".mp3", ".wav", ".html", ".htm", ".txt",
        ".ini", ".bat", ".sh", ".lnk", ".url",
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
    let file = File::open(zip_path)
        .map_err(|_| "No se pudo abrir el archivo ZIP: puede estar dañado o incompleto.".to_string())?;
    let mut archive = ZipArchive::new(file)
        .map_err(|_| "No se pudo leer el archivo ZIP: puede estar dañado o incompleto.".to_string())?;
    let mut archivos = 0usize;
    let mut bytes = 0u64;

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
    let kind = detect_input_kind(path)?;
    match kind {
        InputKind::Dir | InputKind::File => load_dicom_dir(path),
        InputKind::Zip | InputKind::Rar => {
            let tmp = tempfile::Builder::new()
                .prefix("scan3d-ext-")
                .tempdir()
                .map_err(|e| e.to_string())?;
            let (n, label) = if kind == InputKind::Zip {
                (extract_zip(path, tmp.path())?, "ZIP")
            } else {
                (extract_rar(path, tmp.path())?, "RAR")
            };
            if n == 0 {
                return Err(format!(
                    "No encontré archivos DICOM dentro de este archivo {label}."
                ));
            }
            let mut study = load_dicom_dir(tmp.path())?;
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
