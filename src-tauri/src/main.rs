#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod drive;

use base64::Engine;
use scan3d_core::{
    detect_input_kind, load_input_with_progress, read_oim_with_progress, write_dicom_zip,
    write_oim, CachedCompressed, InputKind,
};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs;
use std::path::{Path, PathBuf};
use std::process::Command;
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::Mutex;
use tauri::ipc::{InvokeBody, Request, Response};
use tauri::menu::{Menu, MenuItem, PredefinedMenuItem, Submenu};
use tauri::{AppHandle, Emitter, Manager, State, WebviewUrl, WebviewWindowBuilder};
use tauri_plugin_dialog::DialogExt;
use tauri_plugin_opener::OpenerExt;
use tauri_plugin_updater::UpdaterExt;

/// Repositorio donde se publican las versiones de Scan 3D (pestaña Releases).
/// Ojo: odontos-imagen es otro programa (visor Electron); no mezclar sus versiones.
/// La consulta es anónima, así que solo funciona si este repositorio es público.
const REPO: &str = "barreirodaniel98-debug/Odonto3D";

#[derive(Clone)]
struct OpenCase {
    meta: Value,
    path: Option<PathBuf>,
    vol: Vec<u8>,
    comp: Option<CachedCompressed>,
}

struct AppState {
    cur: Mutex<Option<OpenCase>>,
    ant_cur: Mutex<Option<OpenCase>>,
    pending_vols: Mutex<HashMap<u64, Vec<u8>>>,
    next_vol_id: AtomicU64,
    sucio: AtomicBool,
    pendiente: Mutex<Option<String>>,
}

impl Default for AppState {
    fn default() -> Self {
        Self {
            cur: Mutex::new(None),
            ant_cur: Mutex::new(None),
            pending_vols: Mutex::new(HashMap::new()),
            next_vol_id: AtomicU64::new(1),
            sucio: AtomicBool::new(false),
            pendiente: Mutex::new(None),
        }
    }
}

#[derive(Serialize, Deserialize, Clone)]
struct Reciente {
    tipo: String,
    ruta: String,
    nombre: String,
    fecha: String,
}

fn data_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    let _ = fs::create_dir_all(&dir);
    dir
}

fn rec_file(app: &AppHandle) -> PathBuf {
    data_dir(app).join("recientes.json")
}

fn cfg_file(app: &AppHandle) -> PathBuf {
    data_dir(app).join("clinica.json")
}

fn leer_recientes(app: &AppHandle) -> Vec<Reciente> {
    let raw = match fs::read_to_string(rec_file(app)) {
        Ok(s) => s,
        Err(_) => return Vec::new(),
    };
    serde_json::from_str::<Vec<Reciente>>(&raw)
        .unwrap_or_default()
        .into_iter()
        .filter(|r| Path::new(&r.ruta).exists())
        .collect()
}

fn add_reciente(app: &AppHandle, tipo: &str, ruta: &Path, nombre: &str) {
    let ruta_str = ruta.to_string_lossy().to_string();
    let mut l: Vec<Reciente> = leer_recientes(app)
        .into_iter()
        .filter(|r| r.ruta != ruta_str)
        .collect();
    l.insert(
        0,
        Reciente {
            tipo: tipo.to_string(),
            ruta: ruta_str,
            nombre: nombre.to_string(),
            fecha: chrono::Utc::now().to_rfc3339(),
        },
    );
    l.truncate(30);
    if let Ok(json) = serde_json::to_string(&l) {
        let _ = fs::write(rec_file(app), json);
    }
}

fn clean_filename(s: &str, fallback: &str) -> String {
    let cleaned: String = s
        .chars()
        .map(|c| {
            if matches!(c, '/' | '\\' | ':' | '*' | '?' | '"' | '<' | '>' | '|') {
                '-'
            } else {
                c
            }
        })
        .collect();
    let t = cleaned.trim();
    if t.is_empty() {
        fallback.to_string()
    } else {
        t.to_string()
    }
}

fn stash_vol(state: &AppState, vol: Vec<u8>) -> u64 {
    let id = state.next_vol_id.fetch_add(1, Ordering::Relaxed);
    state.pending_vols.lock().unwrap().insert(id, vol);
    id
}

#[tauri::command]
fn obtener_volumen(state: State<'_, AppState>, vol_id: u64) -> Result<Response, String> {
    let bytes = state
        .pending_vols
        .lock()
        .unwrap()
        .remove(&vol_id)
        .ok_or_else(|| "Volumen no disponible en memoria.".to_string())?;
    Ok(Response::new(bytes))
}

#[tauri::command]
async fn abrir(
    app: AppHandle,
    state: State<'_, AppState>,
    dir: Option<String>,
    sec: Option<bool>,
    modo: Option<String>,
) -> Result<Value, String> {
    let sec = sec.unwrap_or(false);
    let chosen: PathBuf = match dir.filter(|s| !s.trim().is_empty()) {
        Some(p) => PathBuf::from(p),
        None => {
            let app_clone = app.clone();
            let is_file = modo.as_deref() == Some("archivo");
            let picked = tauri::async_runtime::spawn_blocking(move || {
                if is_file {
                    app_clone
                        .dialog()
                        .file()
                        .set_title("Abrir DICOM comprimido (.zip / .dcm)")
                        .add_filter("Tomografía comprimida o DICOM", &["zip", "rar", "dcm", "ima"])
                        .blocking_pick_file()
                } else {
                    app_clone
                        .dialog()
                        .file()
                        .set_title("Abrir carpeta DICOM")
                        .blocking_pick_folder()
                }
            })
            .await
            .map_err(|e| e.to_string())?;
            let Some(fp) = picked else {
                return Ok(Value::Null);
            };
            fp.into_path().map_err(|e| e.to_string())?
        }
    };

    let path_for_load = chosen.clone();
    let app_prog = app.clone();
    let emit_prog = move |pct: u8, sub: &str| {
        let _ = app_prog.emit(
            "carga-progreso",
            json!({ "pct": pct, "tit": "Procesando tomografía CBCT…", "sub": sub }),
        );
    };
    emit_prog(2, "Iniciando lectura…");
    let loaded = tauri::async_runtime::spawn_blocking(move || {
        load_input_with_progress(&path_for_load, |pct, msg| emit_prog(pct, msg))
    })
    .await
    .map_err(|e| e.to_string())?;

    let study = match loaded {
        Ok(s) => s,
        Err(msg) => return Ok(json!({ "error": msg })),
    };

    let _ = app.emit(
        "carga-progreso",
        json!({ "pct": 88, "tit": "Procesando tomografía CBCT…", "sub": "Transfiriendo volumen al visor…" }),
    );
    let meta_val = serde_json::to_value(&study.meta).map_err(|e| e.to_string())?;
    let vol_for_js = study.vol.clone();
    let vol_id = stash_vol(&state, vol_for_js);

    if !sec {
        let prev = state.cur.lock().unwrap().take();
        *state.ant_cur.lock().unwrap() = prev;
        *state.cur.lock().unwrap() = Some(OpenCase {
            meta: meta_val.clone(),
            path: None,
            vol: study.vol,
            comp: None,
        });
        let kind = match detect_input_kind(&chosen) {
            Ok(InputKind::Zip) => "zip",
            Ok(InputKind::Rar) => "rar",
            _ => "dicom",
        };
        add_reciente(&app, kind, &chosen, &study.meta.nombre);
    }

    Ok(json!({
        "meta": meta_val,
        "volId": vol_id
    }))
}

#[tauri::command]
async fn abrir_vdc(
    app: AppHandle,
    state: State<'_, AppState>,
    p: Option<String>,
    sec: Option<bool>,
) -> Result<Value, String> {
    let sec = sec.unwrap_or(false);
    let chosen: PathBuf = match p.filter(|s| !s.trim().is_empty()) {
        Some(s) => PathBuf::from(s),
        None => {
            let app_clone = app.clone();
            let picked = tauri::async_runtime::spawn_blocking(move || {
                app_clone
                    .dialog()
                    .file()
                    .set_title("Abrir caso guardado (.o3d / .oim)")
                    .add_filter("Caso Odonto 3D", &["o3d", "oim", "vdc"])
                    .blocking_pick_file()
            })
            .await
            .map_err(|e| e.to_string())?;
            let Some(fp) = picked else {
                return Ok(Value::Null);
            };
            fp.into_path().map_err(|e| e.to_string())?
        }
    };

    let path_for_load = chosen.clone();
    let app_prog = app.clone();
    let emit_prog = move |pct: u8, sub: &str| {
        let _ = app_prog.emit(
            "carga-progreso",
            json!({ "pct": pct, "tit": "Abriendo caso guardado…", "sub": sub }),
        );
    };
    emit_prog(2, "Leyendo cabecera del caso…");
    let loaded = tauri::async_runtime::spawn_blocking(move || {
        read_oim_with_progress(&path_for_load, |pct, msg| emit_prog(pct, msg))
    })
    .await
    .map_err(|e| e.to_string())?;

    let oim = match loaded {
        Ok(o) => o,
        Err(msg) => return Ok(json!({ "error": msg })),
    };

    let _ = app.emit(
        "carga-progreso",
        json!({ "pct": 88, "tit": "Abriendo caso guardado…", "sub": "Transfiriendo volumen al visor…" }),
    );
    let vol_id = stash_vol(&state, oim.vol.clone());
    let nombre = oim
        .state
        .get("nombre")
        .and_then(|v| v.as_str())
        .or_else(|| oim.meta.get("nombre").and_then(|v| v.as_str()))
        .unwrap_or("Caso")
        .to_string();

    if !sec {
        let prev = state.cur.lock().unwrap().take();
        *state.ant_cur.lock().unwrap() = prev;
        *state.cur.lock().unwrap() = Some(OpenCase {
            meta: oim.meta.clone(),
            path: Some(chosen.clone()),
            vol: oim.vol,
            comp: oim.comp,
        });
        add_reciente(&app, "vdc", &chosen, &nombre);
    }

    Ok(json!({
        "meta": oim.meta,
        "state": oim.state,
        "path": chosen.to_string_lossy(),
        "volId": vol_id
    }))
}

#[tauri::command]
async fn guardar(
    app: AppHandle,
    state: State<'_, AppState>,
    case_state: Value,
    como: Option<bool>,
    anonimo: Option<bool>,
) -> Result<Value, String> {
    let como = como.unwrap_or(false);
    let anonimo = anonimo.unwrap_or(false);
    let cur = match state.cur.lock().unwrap().clone() {
        Some(c) => c,
        None => return Ok(json!({ "error": "No hay ningún caso abierto" })),
    };

    let mut target_path = if anonimo { None } else { cur.path.clone() };
    if target_path.is_none() || como || anonimo {
        let default_name = if anonimo {
            "Caso anónimo.o3d".to_string()
        } else {
            let base = case_state
                .get("nombre")
                .and_then(|v| v.as_str())
                .or_else(|| cur.meta.get("nombre").and_then(|v| v.as_str()))
                .unwrap_or("caso");
            format!("{}.o3d", clean_filename(base, "caso"))
        };
        let app_clone = app.clone();
        let docs = app.path().document_dir().ok();
        let picked = tauri::async_runtime::spawn_blocking(move || {
            let mut dlg = app_clone
                .dialog()
                .file()
                .set_title("Guardar caso")
                .set_file_name(&default_name)
                .add_filter("Caso Odonto 3D", &["o3d"]);
            if let Some(d) = docs {
                dlg = dlg.set_directory(d);
            }
            dlg.blocking_save_file()
        })
        .await
        .map_err(|e| e.to_string())?;

        let Some(fp) = picked else {
            return Ok(Value::Null);
        };
        let mut p = fp.into_path().map_err(|e| e.to_string())?;
        if p.extension().and_then(|e| e.to_str()) != Some("o3d") {
            p.set_extension("o3d");
        }
        target_path = Some(p);
    }

    let dest = target_path.unwrap();
    let mut meta_out = cur.meta.clone();
    let mut st_out = case_state.clone();
    if anonimo {
        if let Some(obj) = meta_out.as_object_mut() {
            obj.remove("paciente");
            obj.insert("nombre".to_string(), json!("Caso anónimo"));
        }
        if let Some(obj) = st_out.as_object_mut() {
            obj.insert("nombre".to_string(), json!("Caso anónimo"));
            obj.insert("notas".to_string(), json!(""));
            if let Some(tomas) = obj.get_mut("tomas").and_then(|v| v.as_array_mut()) {
                for t in tomas {
                    if let Some(to) = t.as_object_mut() {
                        to.insert("nota".to_string(), json!(""));
                    }
                }
            }
        }
    }

    let dest_clone = dest.clone();
    let vol = cur.vol.clone();
    let cached = cur.comp.clone();
    let res = tauri::async_runtime::spawn_blocking(move || {
        write_oim(&dest_clone, &meta_out, &st_out, &vol, cached.as_ref())
    })
    .await
    .map_err(|e| e.to_string())?;

    let w = match res {
        Ok(r) => r,
        Err(msg) => return Ok(json!({ "error": msg })),
    };

    if !anonimo {
        let nombre = case_state
            .get("nombre")
            .and_then(|v| v.as_str())
            .or_else(|| cur.meta.get("nombre").and_then(|v| v.as_str()))
            .unwrap_or("Caso");
        if let Some(c) = state.cur.lock().unwrap().as_mut() {
            c.path = Some(dest.clone());
            c.comp = w.comp;
        }
        add_reciente(&app, "vdc", &dest, nombre);
    }

    Ok(json!({
        "path": w.path,
        "mb": w.mb,
        "rapido": w.rapido
    }))
}

#[tauri::command]
async fn enviar_nube(
    app: AppHandle,
    state: State<'_, AppState>,
    case_state: Value,
) -> Result<Value, String> {
    let cur = match state.cur.lock().unwrap().clone() {
        Some(c) => c,
        None => return Ok(json!({ "error": "No hay ningún caso abierto" })),
    };
    let desktop = app
        .path()
        .desktop_dir()
        .map_err(|e| e.to_string())?;
    let base = case_state
        .get("nombre")
        .and_then(|v| v.as_str())
        .or_else(|| cur.meta.get("nombre").and_then(|v| v.as_str()))
        .unwrap_or("estudio");
    let dest = desktop
        .join("Escáneres a Nube")
        .join(format!("{}.o3d", clean_filename(base, "estudio")));

    let res = tauri::async_runtime::spawn_blocking(move || {
        write_oim(&dest, &cur.meta, &case_state, &cur.vol, cur.comp.as_ref())
    })
    .await
    .map_err(|e| e.to_string())?;

    match res {
        Ok(w) => Ok(json!({ "path": w.path, "mb": w.mb })),
        Err(msg) => Ok(json!({ "error": msg })),
    }
}

#[tauri::command]
async fn exportar_dicom(
    app: AppHandle,
    state: State<'_, AppState>,
    nombre: Option<String>,
    anonimo: Option<bool>,
) -> Result<Value, String> {
    let anonimo = anonimo.unwrap_or(false);
    let cur = match state.cur.lock().unwrap().clone() {
        Some(c) => c,
        None => return Ok(json!({ "error": "No hay ningún caso abierto" })),
    };
    let base = if anonimo {
        "Caso anónimo".to_string()
    } else {
        nombre
            .filter(|s| !s.trim().is_empty())
            .or_else(|| {
                cur.meta
                    .get("nombre")
                    .and_then(|v| v.as_str())
                    .map(|s| s.to_string())
            })
            .unwrap_or_else(|| "estudio".to_string())
    };
    let limpio = clean_filename(&base, "estudio");
    let default_name = format!("{limpio} - DICOM.zip");
    let app_clone = app.clone();
    let docs = app.path().document_dir().ok();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut dlg = app_clone
            .dialog()
            .file()
            .set_title("Exportar DICOM (.zip)")
            .set_file_name(&default_name)
            .add_filter("Serie DICOM comprimida (.zip)", &["zip"]);
        if let Some(d) = docs {
            dlg = dlg.set_directory(d);
        }
        dlg.blocking_save_file()
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(fp) = picked else {
        return Ok(Value::Null);
    };
    let mut dest = fp.into_path().map_err(|e| e.to_string())?;
    if dest.extension().and_then(|e| e.to_str()) != Some("zip") {
        dest.set_extension("zip");
    }

    let res = tauri::async_runtime::spawn_blocking(move || {
        write_dicom_zip(&dest, &cur.meta, &cur.vol, anonimo, Some(&limpio))
    })
    .await
    .map_err(|e| e.to_string())?;

    match res {
        Ok(r) => Ok(json!({ "path": r.path, "cortes": r.cortes, "mb": r.mb })),
        Err(msg) => Ok(json!({ "error": msg })),
    }
}

fn find_pdf_browser() -> Option<PathBuf> {
    #[cfg(target_os = "macos")]
    let candidates = [
        "/Applications/Google Chrome.app/Contents/MacOS/Google Chrome",
        "/Applications/Microsoft Edge.app/Contents/MacOS/Microsoft Edge",
        "/Applications/Brave Browser.app/Contents/MacOS/Brave Browser",
        "/Applications/Chromium.app/Contents/MacOS/Chromium",
    ];
    #[cfg(target_os = "windows")]
    let candidates = [
        r"C:\Program Files (x86)\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Microsoft\Edge\Application\msedge.exe",
        r"C:\Program Files\Google\Chrome\Application\chrome.exe",
        r"C:\Program Files (x86)\Google\Chrome\Application\chrome.exe",
    ];
    #[cfg(not(any(target_os = "macos", target_os = "windows")))]
    let candidates = ["/usr/bin/chromium", "/usr/bin/google-chrome"];

    for p in candidates {
        let pb = PathBuf::from(p);
        if pb.exists() {
            return Some(pb);
        }
    }
    None
}

#[tauri::command]
async fn informe(
    app: AppHandle,
    html: String,
    nombre: Option<String>,
    sufijo: Option<String>,
) -> Result<Value, String> {
    let limpio = clean_filename(nombre.as_deref().unwrap_or("caso"), "caso");
    let pref = if sufijo.as_deref() == Some("completo") {
        "Informe completo "
    } else {
        "Informe "
    };
    let default_name = format!("{pref}{limpio}.pdf");
    let app_clone = app.clone();
    let docs = app.path().document_dir().ok();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut dlg = app_clone
            .dialog()
            .file()
            .set_title("Guardar informe")
            .set_file_name(&default_name)
            .add_filter("PDF", &["pdf"]);
        if let Some(d) = docs {
            dlg = dlg.set_directory(d);
        }
        dlg.blocking_save_file()
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(fp) = picked else {
        return Ok(Value::Null);
    };
    let mut dest = fp.into_path().map_err(|e| e.to_string())?;
    if dest.extension().and_then(|e| e.to_str()) != Some("pdf") {
        dest.set_extension("pdf");
    }

    let dest_clone = dest.clone();
    let res = tauri::async_runtime::spawn_blocking(move || -> Result<String, String> {
        let browser = find_pdf_browser().ok_or_else(|| {
            "Para generar el PDF automáticamente instala Google Chrome o Microsoft Edge."
                .to_string()
        })?;
        let tmp_dir = tempfile::Builder::new()
            .prefix("scan3d-pdf-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let html_path = tmp_dir.path().join("informe.html");
        fs::write(&html_path, html).map_err(|e| e.to_string())?;
        let url_str = format!("file://{}", html_path.to_string_lossy());
        let pdf_arg = format!("--print-to-pdf={}", dest_clone.to_string_lossy());

        let mut cmd = Command::new(browser);
        cmd.args([
            "--headless=new",
            "--disable-gpu",
            "--no-pdf-header-footer",
            &pdf_arg,
            &url_str,
        ]);
        #[cfg(target_os = "windows")]
        {
            use std::os::windows::process::CommandExt;
            const CREATE_NO_WINDOW: u32 = 0x08000000;
            cmd.creation_flags(CREATE_NO_WINDOW);
        }
        let status = cmd
            .status()
            .map_err(|e| format!("No se pudo generar el PDF: {e}"))?;
        if !status.success() || !dest_clone.exists() {
            return Err("No se pudo generar el archivo PDF del informe.".to_string());
        }
        Ok(dest_clone.to_string_lossy().to_string())
    })
    .await
    .map_err(|e| e.to_string())?;

    match res {
        Ok(p) => Ok(json!(p)),
        Err(msg) => Ok(json!({ "error": msg })),
    }
}

#[tauri::command]
async fn drive_estado(carpeta: Option<String>) -> Result<Value, String> {
    let res = tauri::async_runtime::spawn_blocking(move || drive::estado(carpeta.as_deref()))
        .await
        .map_err(|e| e.to_string())?;
    match res {
        Ok(e) => serde_json::to_value(e).map_err(|e| e.to_string()),
        Err(msg) => Ok(json!({ "instalado": false, "conectado": false, "error": msg })),
    }
}

#[tauri::command]
async fn drive_conectar(carpeta: Option<String>) -> Result<Value, String> {
    let res = tauri::async_runtime::spawn_blocking(move || drive::conectar(carpeta.as_deref()))
        .await
        .map_err(|e| e.to_string())?;
    match res {
        Ok(e) => serde_json::to_value(e).map_err(|e| e.to_string()),
        Err(msg) => Ok(json!({ "error": msg })),
    }
}

#[tauri::command]
async fn drive_listar(carpeta: Option<String>) -> Result<Value, String> {
    let res = tauri::async_runtime::spawn_blocking(move || drive::listar(carpeta.as_deref()))
        .await
        .map_err(|e| e.to_string())?;
    match res {
        Ok(items) => Ok(json!({ "items": items })),
        Err(msg) => Ok(json!({ "error": msg })),
    }
}

#[tauri::command]
async fn drive_abrir(
    app: AppHandle,
    state: State<'_, AppState>,
    carpeta: Option<String>,
    rel_path: String,
) -> Result<Value, String> {
    let dl = tauri::async_runtime::spawn_blocking(move || {
        drive::descargar(carpeta.as_deref(), &rel_path)
    })
    .await
    .map_err(|e| e.to_string())?;

    let local_path = match dl {
        Ok(p) => p,
        Err(msg) => return Ok(json!({ "error": msg })),
    };
    let path_str = local_path.to_string_lossy().to_string();
    let lower = path_str.to_ascii_lowercase();
    if lower.ends_with(".o3d") || lower.ends_with(".oim") || lower.ends_with(".vdc") {
        abrir_vdc(app, state, Some(path_str), Some(false)).await
    } else {
        abrir(app, state, Some(path_str), Some(false), None).await
    }
}

#[tauri::command]
async fn drive_subir(
    state: State<'_, AppState>,
    tipo: String,
    carpeta: Option<String>,
    paciente: Option<String>,
    case_state: Value,
    nombre: Option<String>,
) -> Result<Value, String> {
    let cur = match state.cur.lock().unwrap().clone() {
        Some(c) => c,
        None => return Ok(json!({ "error": "No hay ningún caso abierto" })),
    };
    let base_raw = nombre
        .filter(|s| !s.trim().is_empty())
        .or_else(|| {
            cur.meta
                .get("nombre")
                .and_then(|v| v.as_str())
                .map(|s| s.to_string())
        })
        .unwrap_or_else(|| "estudio".to_string());
    let base = clean_filename(&base_raw, "estudio");
    let sub = paciente.filter(|s| !s.trim().is_empty()).unwrap_or_else(|| base.clone());

    let res = tauri::async_runtime::spawn_blocking(move || -> Result<Value, String> {
        let tmp_dir = tempfile::Builder::new()
            .prefix("scan3d-up-")
            .tempdir()
            .map_err(|e| e.to_string())?;
        let (local_file, remote_name) = if tipo == "dicom" {
            let rn = format!("{base} - DICOM.zip");
            let lf = tmp_dir.path().join(&rn);
            write_dicom_zip(&lf, &cur.meta, &cur.vol, false, Some(&base))?;
            (lf, rn)
        } else {
            let rn = format!("{base}.o3d");
            let lf = tmp_dir.path().join(&rn);
            write_oim(&lf, &cur.meta, &case_state, &cur.vol, cur.comp.as_ref())?;
            (lf, rn)
        };
        let size = fs::metadata(&local_file).map(|m| m.len()).unwrap_or(0);
        let mb = ((size as f64 / 1048576.0) * 10.0).round() / 10.0;
        let remote_path = drive::subir(&local_file, carpeta.as_deref(), &sub, &remote_name)?;
        Ok(json!({ "ok": true, "remotePath": remote_path, "mb": mb }))
    })
    .await
    .map_err(|e| e.to_string())?;

    match res {
        Ok(v) => Ok(v),
        Err(msg) => Ok(json!({ "error": msg })),
    }
}

#[tauri::command]
async fn png(app: AppHandle, data_url: String, nombre: String) -> Result<Value, String> {
    let fname = format!("{}.png", clean_filename(&nombre, "captura"));
    let app_clone = app.clone();
    let pics = app.path().picture_dir().ok();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut dlg = app_clone
            .dialog()
            .file()
            .set_title("Guardar captura")
            .set_file_name(&fname)
            .add_filter("PNG", &["png"]);
        if let Some(d) = pics {
            dlg = dlg.set_directory(d);
        }
        dlg.blocking_save_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(fp) = picked else {
        return Ok(Value::Null);
    };
    let p = fp.into_path().map_err(|e| e.to_string())?;
    let b64 = data_url.split(',').nth(1).unwrap_or("");
    let bytes = base64::engine::general_purpose::STANDARD
        .decode(b64)
        .map_err(|e| e.to_string())?;
    fs::write(&p, bytes).map_err(|e| e.to_string())?;
    Ok(json!(p.to_string_lossy()))
}

#[tauri::command]
async fn stl(app: AppHandle, request: Request<'_>) -> Result<Value, String> {
    let bytes = match request.body() {
        InvokeBody::Raw(b) => b.clone(),
        InvokeBody::Json(_) => return Ok(json!({ "error": "Datos STL inválidos" })),
    };
    let raw_name = request
        .headers()
        .get("x-stl-name")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("modelo");
    let fname = format!("{}.stl", clean_filename(raw_name, "modelo"));
    let app_clone = app.clone();
    let docs = app.path().document_dir().ok();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        let mut dlg = app_clone
            .dialog()
            .file()
            .set_title("Guardar modelo 3D")
            .set_file_name(&fname)
            .add_filter("STL", &["stl"]);
        if let Some(d) = docs {
            dlg = dlg.set_directory(d);
        }
        dlg.blocking_save_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(fp) = picked else {
        return Ok(Value::Null);
    };
    let p = fp.into_path().map_err(|e| e.to_string())?;
    fs::write(&p, bytes).map_err(|e| e.to_string())?;
    Ok(json!(p.to_string_lossy()))
}

#[tauri::command]
fn cfg_leer(app: AppHandle) -> Value {
    fs::read_to_string(cfg_file(&app))
        .ok()
        .and_then(|s| serde_json::from_str(&s).ok())
        .unwrap_or_else(|| json!({}))
}

#[tauri::command]
fn cfg_guardar(app: AppHandle, cfg: Value) -> bool {
    serde_json::to_string(&cfg)
        .ok()
        .and_then(|s| fs::write(cfg_file(&app), s).ok())
        .is_some()
}

#[tauri::command]
fn recientes(app: AppHandle) -> Vec<Reciente> {
    leer_recientes(&app)
}

#[tauri::command]
async fn imagen(app: AppHandle) -> Result<Value, String> {
    let app_clone = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app_clone
            .dialog()
            .file()
            .set_title("Elegir imagen")
            .add_filter("Imagen", &["png", "jpg", "jpeg"])
            .blocking_pick_file()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(fp) = picked else {
        return Ok(Value::Null);
    };
    let p = fp.into_path().map_err(|e| e.to_string())?;
    let bytes = fs::read(&p).map_err(|e| e.to_string())?;
    let mime = if p
        .extension()
        .and_then(|e| e.to_str())
        .map(|e| e.eq_ignore_ascii_case("png"))
        .unwrap_or(false)
    {
        "image/png"
    } else {
        "image/jpeg"
    };
    let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
    Ok(json!(format!("data:{mime};base64,{b64}")))
}

#[tauri::command]
async fn imagenes(app: AppHandle) -> Result<Value, String> {
    let app_clone = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        app_clone
            .dialog()
            .file()
            .set_title("Adjuntar radiografías")
            .add_filter("Imágenes", &["png", "jpg", "jpeg", "webp"])
            .blocking_pick_files()
    })
    .await
    .map_err(|e| e.to_string())?;
    let Some(fps) = picked else {
        return Ok(json!([]));
    };
    let mut out = Vec::new();
    for fp in fps {
        if let Ok(p) = fp.into_path() {
            if let Ok(bytes) = fs::read(&p) {
                let ext = p
                    .extension()
                    .and_then(|e| e.to_str())
                    .unwrap_or("")
                    .to_ascii_lowercase();
                let mime = match ext.as_str() {
                    "png" => "image/png",
                    "webp" => "image/webp",
                    _ => "image/jpeg",
                };
                let nombre = p
                    .file_stem()
                    .and_then(|s| s.to_str())
                    .unwrap_or("imagen")
                    .to_string();
                let b64 = base64::engine::general_purpose::STANDARD.encode(bytes);
                out.push(json!({
                    "nombre": nombre,
                    "dataUrl": format!("data:{mime};base64,{b64}")
                }));
            }
        }
    }
    Ok(Value::Array(out))
}

#[tauri::command]
fn inicial(state: State<'_, AppState>) -> Value {
    let vdc = state.pendiente.lock().unwrap().take();
    let dir = std::env::var("VISOR_DIR").ok();
    json!({ "dir": dir, "vdc": vdc })
}

#[tauri::command]
fn carga_fallo(state: State<'_, AppState>) -> bool {
    let prev = state.ant_cur.lock().unwrap().take();
    *state.cur.lock().unwrap() = prev;
    true
}

#[tauri::command]
fn sucio(state: State<'_, AppState>, v: bool) {
    state.sucio.store(v, Ordering::Relaxed);
}

fn parse_semver(v: &str) -> (u32, u32, u32) {
    let mut it = v
        .trim()
        .trim_start_matches('v')
        .split('.')
        .map(|s| s.parse::<u32>().unwrap_or(0));
    (
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
        it.next().unwrap_or(0),
    )
}

/// Busca una versión nueva y combina dos caminos, los dos con tu firma:
/// - Parche (X.Y.Z sube solo el último número): si la versión trae
///   `style-override.css` con su `.sig`, se verifica la firma con la clave
///   pública del actualizador y se aplica sola, sin preguntar.
/// - Versión importante (sube X o Y): la interfaz muestra las notas y pide
///   permiso; con permiso se descarga e instala dentro de la app, con la firma
///   verificada por el actualizador de Tauri (`auto: true`).
/// Si la versión publicada no trae paquete firmado, queda el enlace directo al
/// .dmg o .exe (`descargaUrl`) para instalar a mano.
#[tauri::command]
async fn buscar_actualizacion(app: AppHandle) -> Value {
    let actual = app.package_info().version.to_string();
    let clave = clave_publica_actualizador(&app);
    let cached_css = estilo_guardado(&app, &actual, clave.as_deref());
    let client = match reqwest::Client::builder()
        .user_agent("Scan-3D")
        .timeout(std::time::Duration::from_secs(15))
        .build()
    {
        Ok(c) => c,
        Err(_) => return json!({ "error": "Sin conexión", "actual": actual, "estiloCss": cached_css }),
    };
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    let j = match client
        .get(url)
        .header("Accept", "application/vnd.github+json")
        .send()
        .await
    {
        Ok(r) if r.status().is_success() => match r.json::<Value>().await {
            Ok(j) => j,
            Err(_) => {
                return json!({ "error": "No se pudo leer la respuesta", "actual": actual, "estiloCss": cached_css })
            }
        },
        Ok(r) if r.status().as_u16() == 404 => {
            return json!({ "error": "Todavía no hay versiones publicadas", "actual": actual, "estiloCss": cached_css })
        }
        _ => return json!({ "error": "Sin conexión", "actual": actual, "estiloCss": cached_css }),
    };

    let ver = j
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_start_matches('v')
        .to_string();
    let html_url = j
        .get("html_url")
        .and_then(|v| v.as_str())
        .map(str::to_string)
        .unwrap_or_else(|| format!("https://github.com/{REPO}/releases/latest"));
    let notas = j
        .get("body")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .chars()
        .take(1500)
        .collect::<String>();
    let v_new = parse_semver(&ver);
    let v_cur = parse_semver(&actual);
    let nueva = !ver.is_empty() && v_new > v_cur;
    let importante = nueva && (v_new.0 > v_cur.0 || v_new.1 > v_cur.1);
    let solo_estilo = nueva && !importante;

    // Instalador directo según sistema y parche de estilo con su firma.
    let mut descarga_url = html_url.clone();
    let mut css_url: Option<String> = None;
    let mut sig_url: Option<String> = None;
    if let Some(assets) = j.get("assets").and_then(|a| a.as_array()) {
        let want_ext = if cfg!(target_os = "macos") { ".dmg" } else { "-setup.exe" };
        for a in assets {
            let name = a
                .get("name")
                .and_then(|v| v.as_str())
                .unwrap_or("")
                .to_ascii_lowercase();
            let dl = a
                .get("browser_download_url")
                .and_then(|v| v.as_str())
                .unwrap_or("");
            if dl.is_empty() || !dl.starts_with("https://github.com/") {
                continue;
            }
            if name == "style-override.css" {
                css_url = Some(dl.to_string());
            } else if name == "style-override.css.sig" {
                sig_url = Some(dl.to_string());
            } else if name.ends_with(want_ext) {
                descarga_url = dl.to_string();
            }
        }
    }

    // Parche: solo se aplica si la firma coincide con tu clave pública.
    let mut estilo_css = cached_css;
    let mut estilo_auto = false;
    if solo_estilo {
        if let (Some(clave), Some(css_url), Some(sig_url)) = (clave.as_deref(), css_url, sig_url) {
            if let (Some(css), Some(sig)) = (
                bajar_texto(&client, &css_url, 131_072).await,
                bajar_texto(&client, &sig_url, 4_096).await,
            ) {
                if firma_valida(css.as_bytes(), &sig, clave) {
                    guardar_estilo(&app, &ver, &css, &sig);
                    estilo_css = Some(css);
                    estilo_auto = true;
                } else {
                    eprintln!("Parche de estilo {ver} rechazado: la firma no coincide");
                }
            }
        }
    }

    // ¿Se puede instalar dentro de la app? Solo si la versión trae el paquete
    // firmado del actualizador (latest.json) para esta misma versión.
    let mut auto = false;
    if nueva {
        if let Ok(u) = app.updater() {
            if let Ok(Some(upd)) = u.check().await {
                auto = parse_semver(&upd.version) == v_new;
            }
        }
    }

    json!({
        "actual": actual,
        "ultima": ver,
        "nueva": nueva,
        "importante": importante,
        "soloEstilo": solo_estilo,
        "estiloAuto": estilo_auto,
        "estiloCss": estilo_css,
        "auto": auto,
        "url": html_url,
        "descargaUrl": descarga_url,
        "notas": notas
    })
}

/// Clave pública del actualizador (`plugins.updater.pubkey` en tauri.conf.json).
/// Mientras siga el texto de ejemplo no hay clave y no se aplica ningún parche.
fn clave_publica_actualizador(app: &AppHandle) -> Option<String> {
    let k = app
        .config()
        .plugins
        .0
        .get("updater")?
        .get("pubkey")?
        .as_str()?
        .trim()
        .to_string();
    if k.is_empty() || k.starts_with("PEGAR_AQUI") {
        None
    } else {
        Some(k)
    }
}

/// Verifica una firma hecha con `npx tauri signer sign` (mismo formato que el
/// actualizador de Tauri: clave y firma minisign en base64).
fn firma_valida(datos: &[u8], firma_b64: &str, clave_b64: &str) -> bool {
    let b64 = base64::engine::general_purpose::STANDARD;
    let texto = |s: &str| {
        b64.decode(s.trim())
            .ok()
            .and_then(|b| String::from_utf8(b).ok())
    };
    let (Some(clave), Some(firma)) = (texto(clave_b64), texto(firma_b64)) else {
        return false;
    };
    let (Ok(clave), Ok(firma)) = (
        minisign_verify::PublicKey::decode(&clave),
        minisign_verify::Signature::decode(&firma),
    ) else {
        return false;
    };
    clave.verify(datos, &firma, true).is_ok()
}

async fn bajar_texto(client: &reqwest::Client, url: &str, max: usize) -> Option<String> {
    let r = client.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    let b = r.bytes().await.ok()?;
    if b.len() > max {
        return None;
    }
    String::from_utf8(b.to_vec()).ok()
}

fn guardar_estilo(app: &AppHandle, ver: &str, css: &str, sig: &str) {
    let dir = data_dir(app);
    let _ = fs::write(dir.join("style-override.css"), css);
    let _ = fs::write(dir.join("style-override.css.sig"), sig);
    let _ = fs::write(dir.join("style-override.version"), ver);
}

/// Parche ya descargado: se vuelve a verificar la firma y solo se usa para la
/// misma versión X.Y instalada (al pasar a otra X.Y la app trae sus estilos).
fn estilo_guardado(app: &AppHandle, actual: &str, clave: Option<&str>) -> Option<String> {
    let clave = clave?;
    let dir = data_dir(app);
    let ver = fs::read_to_string(dir.join("style-override.version")).ok()?;
    let (v, a) = (parse_semver(&ver), parse_semver(actual));
    if (v.0, v.1) != (a.0, a.1) || v < a {
        return None;
    }
    let css = fs::read_to_string(dir.join("style-override.css")).ok()?;
    let sig = fs::read_to_string(dir.join("style-override.css.sig")).ok()?;
    (!css.trim().is_empty() && firma_valida(css.as_bytes(), &sig, clave)).then_some(css)
}

/// Descarga e instala la versión nueva (la firma se verifica antes de instalar).
/// En Windows el instalador cierra la app; en Mac hay que reiniciar después.
#[tauri::command]
async fn instalar_actualizacion(app: AppHandle) -> Value {
    let upd = match app.updater().map_err(|e| e.to_string()) {
        Ok(u) => match u.check().await {
            Ok(Some(upd)) => upd,
            Ok(None) => return json!({ "error": "Ya tienes la última versión." }),
            Err(e) => return json!({ "error": format!("No se pudo buscar la actualización: {e}") }),
        },
        Err(e) => return json!({ "error": format!("Actualizador no disponible: {e}") }),
    };
    let emisor = app.clone();
    let mut bajado: u64 = 0;
    let res = upd
        .download_and_install(
            move |chunk, total| {
                bajado += chunk as u64;
                let _ = emisor.emit(
                    "actualizacion-progreso",
                    json!({ "bajado": bajado, "total": total }),
                );
            },
            || {},
        )
        .await;
    match res {
        Ok(()) => json!({ "ok": true, "version": upd.version }),
        Err(e) => json!({ "error": format!("No se pudo instalar la actualización: {e}") }),
    }
}

#[tauri::command]
fn reiniciar(app: AppHandle) {
    app.restart();
}

#[tauri::command]
fn info_equipo() -> Value {
    let cores = std::thread::available_parallelism()
        .map(|n| n.get())
        .unwrap_or(4);
    let ram_gb = detect_ram_gb();
    json!({ "cores": cores, "ramGb": ram_gb })
}

fn detect_ram_gb() -> u32 {
    #[cfg(target_os = "macos")]
    {
        if let Ok(out) = Command::new("sysctl").args(["-n", "hw.memsize"]).output() {
            if let Ok(s) = String::from_utf8(out.stdout) {
                if let Ok(bytes) = s.trim().parse::<u64>() {
                    return ((bytes as f64) / 1073741824.0).round() as u32;
                }
            }
        }
    }
    #[cfg(target_os = "windows")]
    {
        use std::os::windows::process::CommandExt;
        const CREATE_NO_WINDOW: u32 = 0x08000000;
        if let Ok(out) = Command::new("powershell")
            .args([
                "-NoProfile",
                "-Command",
                "[math]::Round((Get-CimInstance Win32_ComputerSystem).TotalPhysicalMemory/1GB)",
            ])
            .creation_flags(CREATE_NO_WINDOW)
            .output()
        {
            if let Ok(s) = String::from_utf8(out.stdout) {
                if let Ok(gb) = s.trim().parse::<u32>() {
                    if gb > 0 {
                        return gb;
                    }
                }
            }
        }
    }
    0
}

#[tauri::command]
fn abrir_url(app: AppHandle, url: String) {
    if url.starts_with("https://github.com/") {
        let _ = app.opener().open_url(url, None::<&str>);
    }
}

fn build_menu(app: &AppHandle) -> tauri::Result<Menu<tauri::Wry>> {
    let item = |id: &str, label: &str, acc: Option<&str>| {
        MenuItem::with_id(app, id, label, true, acc)
    };

    let archivo = Submenu::with_items(
        app,
        "Archivo",
        true,
        &[
            &item("dicom", "Abrir carpeta DICOM…", Some("CmdOrCtrl+O"))?,
            &item("dicom-archivo", "Abrir archivo comprimido (.zip / .rar / .dcm)…", None)?,
            &item("vdc", "Abrir caso guardado (.o3d)…", Some("CmdOrCtrl+Shift+O"))?,
            &PredefinedMenuItem::separator(app)?,
            &item("guardar", "Guardar caso", Some("CmdOrCtrl+S"))?,
            &item("guardar-como", "Guardar como…", Some("CmdOrCtrl+Shift+S"))?,
            &item("guardar-anonimo", "Guardar copia anónima…", None)?,
            &item("exportar-dicom", "Exportar DICOM (.zip)…", Some("CmdOrCtrl+E"))?,
            &item("enviar-nube", "Enviar caso a Escáneres a Nube…", None)?,
            &PredefinedMenuItem::separator(app)?,
            &item("informe", "Exportar informe PDF…", Some("CmdOrCtrl+P"))?,
            &item("informe-completo", "Exportar informe completo (4 por fila)…", Some("CmdOrCtrl+Shift+P"))?,
        ],
    )?;

    let edicion = Submenu::with_items(
        app,
        "Edición",
        true,
        &[
            &item("deshacer", "Deshacer", Some("CmdOrCtrl+Z"))?,
            &item("rehacer", "Rehacer", Some("CmdOrCtrl+Shift+Z"))?,
            &PredefinedMenuItem::separator(app)?,
            &PredefinedMenuItem::cut(app, Some("Cortar"))?,
            &PredefinedMenuItem::copy(app, Some("Copiar"))?,
            &PredefinedMenuItem::paste(app, Some("Pegar"))?,
            &PredefinedMenuItem::select_all(app, Some("Seleccionar todo"))?,
        ],
    )?;

    let ayuda = Submenu::with_items(
        app,
        "Ayuda",
        true,
        &[
            &item("ayuda", "Atajos de teclado", Some("CmdOrCtrl+/"))?,
            &item("actualizar", "Buscar actualizaciones…", None)?,
        ],
    )?;

    #[cfg(target_os = "macos")]
    {
        let app_menu = Submenu::with_items(
            app,
            "Scan 3D",
            true,
            &[
                &PredefinedMenuItem::about(app, None, None)?,
                &PredefinedMenuItem::separator(app)?,
                &PredefinedMenuItem::quit(app, Some("Salir"))?,
            ],
        )?;
        Menu::with_items(app, &[&app_menu, &archivo, &edicion, &ayuda])
    }

    #[cfg(not(target_os = "macos"))]
    {
        Menu::with_items(app, &[&archivo, &edicion, &ayuda])
    }
}

fn main() {
    let initial_vdc = std::env::args()
        .skip(1)
        .find(|a| a.ends_with(".o3d") || a.ends_with(".oim") || a.ends_with(".vdc"));
    let state = AppState::default();
    if let Some(p) = initial_vdc {
        *state.pendiente.lock().unwrap() = Some(p);
    }

    tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
        .plugin(tauri_plugin_updater::Builder::new().build())
        .manage(state)
        .setup(|app| {
            let handle = app.handle();
            let menu = build_menu(handle)?;
            app.set_menu(menu)?;

            WebviewWindowBuilder::new(app, "main", WebviewUrl::App("index.html".into()))
                .title("Scan 3D")
                .inner_size(1500.0, 920.0)
                .min_inner_size(1024.0, 680.0)
                .center()
                .build()?;

            Ok(())
        })
        .on_menu_event(|app, event| {
            let _ = app.emit("menu", event.id().as_ref());
        })
        .invoke_handler(tauri::generate_handler![
            abrir,
            abrir_vdc,
            obtener_volumen,
            guardar,
            enviar_nube,
            exportar_dicom,
            informe,
            png,
            stl,
            cfg_leer,
            cfg_guardar,
            recientes,
            imagen,
            imagenes,
            inicial,
            carga_fallo,
            sucio,
            buscar_actualizacion,
            instalar_actualizacion,
            reiniciar,
            abrir_url,
            info_equipo,
            drive_estado,
            drive_conectar,
            drive_listar,
            drive_abrir,
            drive_subir
        ])
        .run(tauri::generate_context!())
        .expect("error running Scan 3D");
}

#[cfg(test)]
mod pruebas_firma {
    use super::firma_valida;

    // Clave y firma de prueba hechas con `npx tauri signer` (la privada no se guarda).
    const CLAVE: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IG1pbmlzaWduIHB1YmxpYyBrZXk6IEM2QzZGMUQ0NjRBODdCRUEKUldUcWU2aGsxUEhHeG1KczRKMm1EVm93emhhNHdKT3lha1pMU2VvWlhEVFVueEhwUVFwUWdQT24K";
    const FIRMA: &str = "dW50cnVzdGVkIGNvbW1lbnQ6IHNpZ25hdHVyZSBmcm9tIHRhdXJpIHNlY3JldCBrZXkKUlVUcWU2aGsxUEhHeHV6WjhEckFEWVBUU1QxWlBSSkRLVDVaZ0o0VHRFQXFGUFp4RkhoeXNSdm4zZGNla296OXVSdVVUUDY3Y25NWkdBVTVhL1M0ZVd0SUhnQW9vQ0ZKamd3PQp0cnVzdGVkIGNvbW1lbnQ6IHRpbWVzdGFtcDoxNzk3MDE5MjU1CWZpbGU6c3R5bGUtb3ZlcnJpZGUuY3NzClY0ZlMydStJdW5hTHZoMnBka1dXMzl4blordmVhdmZoSnlHY0gzakk4SnYrT3BUcWJ0bVBDSk9OaTl1QTliWm44ODhDTUR0Yjg3L1lNaExZRklqZEFBPT0K";
    const CSS: &str = "body{--ac:#38bdf8}\n";

    #[test]
    fn acepta_parche_firmado() {
        assert!(firma_valida(CSS.as_bytes(), FIRMA, CLAVE));
    }

    #[test]
    fn rechaza_parche_modificado_o_sin_firma() {
        assert!(!firma_valida(b"body{--ac:red}\n", FIRMA, CLAVE));
        assert!(!firma_valida(CSS.as_bytes(), "", CLAVE));
        assert!(!firma_valida(CSS.as_bytes(), FIRMA, "PEGAR_AQUI_LA_CLAVE_PUBLICA_DEL_ACTUALIZADOR"));
    }
}
