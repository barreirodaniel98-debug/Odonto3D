use serde::{Deserialize, Serialize};
use serde_json::Value;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;

pub const REMOTE: &str = "scan3d_drive";
pub const DEFAULT_FOLDER: &str = "Scan3D/Escáneres";

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct DriveEstado {
    pub instalado: bool,
    pub conectado: bool,
    pub carpeta: String,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
#[serde(rename_all = "camelCase")]
pub struct DriveItem {
    pub name: String,
    pub rel_path: String,
    pub folder: String,
    pub ext: String,
    pub size: u64,
    pub mod_time: String,
}

pub fn find_rclone() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    for p in ["/opt/homebrew/bin/rclone", "/usr/local/bin/rclone"] {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    let bin_name = if cfg!(target_os = "windows") {
        "rclone.exe"
    } else {
        "rclone"
    };
    if let Ok(path_env) = std::env::var("PATH") {
        for dir in std::env::split_paths(&path_env) {
            let cand = dir.join(bin_name);
            if cand.exists() {
                return Some(cand);
            }
        }
    }
    None
}

fn run_rclone(args: &[&str]) -> Result<String, String> {
    let bin = find_rclone().ok_or_else(|| "No está instalado rclone en este equipo.".to_string())?;
    let mut cmd = Command::new(bin);
    cmd.args(args);
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        cmd.creation_flags(CREATE_NO_WINDOW);
    }
    let out = cmd
        .output()
        .map_err(|e| format!("No se pudo ejecutar rclone: {e}"))?;
    if !out.status.success() {
        let err = String::from_utf8_lossy(&out.stderr).trim().to_string();
        return Err(if err.is_empty() {
            "No se pudo completar la operación con Google Drive.".to_string()
        } else {
            err
        });
    }
    Ok(String::from_utf8_lossy(&out.stdout).to_string())
}

pub fn normalizar_carpeta(c: Option<&str>) -> Result<String, String> {
    let raw = c
        .unwrap_or(DEFAULT_FOLDER)
        .trim()
        .replace('\\', "/");
    let trimmed = raw.trim_matches('/').to_string();
    if trimmed.split('/').any(|p| p == ".." || p == ".") {
        return Err("Ruta de carpeta en Drive no válida.".to_string());
    }
    Ok(trimmed)
}

fn valid_ext(path_str: &str) -> Option<String> {
    let lower = path_str.to_ascii_lowercase();
    for ext in ["o3d", "oim", "vdc", "zip", "rar", "dcm", "ima"] {
        if lower.ends_with(&format!(".{ext}")) {
            return Some(ext.to_string());
        }
    }
    None
}

pub fn estado(carpeta: Option<&str>) -> Result<DriveEstado, String> {
    let c = normalizar_carpeta(carpeta)?;
    if find_rclone().is_none() {
        return Ok(DriveEstado {
            instalado: false,
            conectado: false,
            carpeta: c,
        });
    }
    let conectado = match run_rclone(&["listremotes"]) {
        Ok(out) => out.lines().any(|l| l.trim() == format!("{REMOTE}:")),
        Err(_) => false,
    };
    Ok(DriveEstado {
        instalado: true,
        conectado,
        carpeta: c,
    })
}

pub fn conectar(carpeta: Option<&str>) -> Result<DriveEstado, String> {
    let est = estado(carpeta)?;
    if !est.instalado {
        return Err("No está instalado rclone en este equipo.".to_string());
    }
    run_rclone(&["config", "create", REMOTE, "drive", "scope", "drive"])?;
    estado(carpeta)
}

pub fn listar(carpeta: Option<&str>) -> Result<Vec<DriveItem>, String> {
    let c = normalizar_carpeta(carpeta)?;
    let est = estado(Some(&c))?;
    if !est.conectado {
        return Err("Google Drive todavía no está conectado.".to_string());
    }
    let target = if c.is_empty() {
        format!("{REMOTE}:")
    } else {
        format!("{REMOTE}:{c}")
    };
    let out = run_rclone(&["lsjson", "-R", "--files-only", "--fast-list", &target])?;
    let parsed: Vec<Value> = serde_json::from_str(&out).unwrap_or_default();
    let mut items: Vec<DriveItem> = parsed
        .into_iter()
        .filter_map(|x| {
            if x.get("IsDir").and_then(|v| v.as_bool()).unwrap_or(false) {
                return None;
            }
            let raw_path = x.get("Path").and_then(|v| v.as_str())?;
            let ext = valid_ext(raw_path)?;
            let rel_path = raw_path.replace('\\', "/").trim_start_matches('/').to_string();
            let parts: Vec<&str> = rel_path.split('/').filter(|s| !s.is_empty()).collect();
            let name = parts.last().copied().unwrap_or(&rel_path).to_string();
            let folder = if parts.len() > 1 {
                parts[..parts.len() - 1].join(" / ")
            } else {
                "Raíz".to_string()
            };
            let size = x.get("Size").and_then(|v| v.as_u64()).unwrap_or(0);
            let mod_time = x
                .get("ModTime")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_string();
            Some(DriveItem {
                name,
                rel_path,
                folder,
                ext,
                size,
                mod_time,
            })
        })
        .collect();
    items.sort_by(|a, b| b.mod_time.cmp(&a.mod_time));
    Ok(items)
}

pub fn descargar(carpeta: Option<&str>, rel_path: &str) -> Result<PathBuf, String> {
    let c = normalizar_carpeta(carpeta)?;
    let rel = rel_path.replace('\\', "/").trim_start_matches('/').to_string();
    if rel.is_empty() || Path::new(&rel).is_absolute() || rel.split('/').any(|p| p == ".." || p == ".") {
        return Err("Ruta de archivo en Drive no válida.".to_string());
    }
    // Copias locales de escaneres bajados de Drive: carpeta privada del usuario y se borran a los 7 dias.
    let cache_dir = std::env::temp_dir().join("scan3d-drive-cache");
    fs::create_dir_all(&cache_dir).map_err(|e| e.to_string())?;
    crate::carpeta_privada(&cache_dir);
    crate::limpiar_antiguos(&cache_dir, 7);
    let dest = cache_dir.join(rel.replace('/', "__"));
    let remote_src = if c.is_empty() {
        format!("{REMOTE}:{rel}")
    } else {
        format!("{REMOTE}:{c}/{rel}")
    };
    let dest_str = dest.to_string_lossy().to_string();
    run_rclone(&["copyto", &remote_src, &dest_str])?;
    if !dest.exists() {
        return Err("No se pudo descargar el archivo desde Google Drive.".to_string());
    }
    Ok(dest)
}

fn limpiar_segmento(s: &str, fallback: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                ' '
            } else {
                c
            }
        })
        .collect();
    let t = cleaned.trim().trim_matches('.');
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

pub fn subir(
    local_path: &Path,
    carpeta: Option<&str>,
    subcarpeta: &str,
    nombre_archivo: &str,
) -> Result<String, String> {
    if !local_path.exists() {
        return Err("No existe el archivo local a subir.".to_string());
    }
    let c = normalizar_carpeta(carpeta)?;
    let sub = limpiar_segmento(subcarpeta, "Estudio");
    let fname = limpiar_segmento(nombre_archivo, "estudio.o3d");
    let remote_path = if c.is_empty() {
        format!("{sub}/{fname}")
    } else {
        format!("{c}/{sub}/{fname}")
    };
    let local_str = local_path.to_string_lossy().to_string();
    let target = format!("{REMOTE}:{remote_path}");
    run_rclone(&["copyto", &local_str, &target])?;
    Ok(remote_path)
}
