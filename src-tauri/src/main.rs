#![cfg_attr(not(debug_assertions), windows_subsystem = "windows")]

mod drive;

use base64::Engine;
use scan3d_core::{
    detect_input_kind, diagnose_input, flip_volume, load_input_with_progress,
    read_oim_with_progress, write_dicom_zip, write_oim, CachedCompressed, InputKind,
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

const REPO: &str = "icris98/Odonto3D";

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
    inicial_leido: AtomicBool,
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
            inicial_leido: AtomicBool::new(false),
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

/// Crea la carpeta y la deja accesible solo para el usuario actual (Mac/Linux).
/// En Windows, %APPDATA% y %TEMP% ya son privadas de cada usuario.
pub(crate) fn carpeta_privada(dir: &Path) {
    let _ = fs::create_dir_all(dir);
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt;
        let _ = fs::set_permissions(dir, fs::Permissions::from_mode(0o700));
    }
}

/// Borra de `dir` los archivos con mas de `dias` de antiguedad (copias temporales de pacientes).
pub(crate) fn limpiar_antiguos(dir: &Path, dias: u64) {
    let limite = std::time::Duration::from_secs(dias * 24 * 60 * 60);
    if let Ok(rd) = fs::read_dir(dir) {
        for e in rd.flatten() {
            let viejo = e
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| t.elapsed().ok())
                .map(|d| d > limite)
                .unwrap_or(false);
            if viejo && e.path().is_file() {
                let _ = fs::remove_file(e.path());
            }
        }
    }
}

fn data_dir(app: &AppHandle) -> PathBuf {
    let dir = app
        .path()
        .app_data_dir()
        .unwrap_or_else(|_| PathBuf::from("."));
    carpeta_privada(&dir);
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
fn voltear_volumen(state: State<'_, AppState>, eje: String) -> Result<Value, String> {
    let mut guard = state.cur.lock().unwrap();
    let Some(cur) = guard.as_mut() else {
        return Ok(json!({ "ok": false, "error": "No hay ningún caso abierto" }));
    };
    let nx = cur.meta.get("nx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let ny = cur.meta.get("ny").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    let nz = cur.meta.get("nz").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
    flip_volume(&mut cur.vol, nx, ny, nz, &eje)?;
    cur.comp = None;
    Ok(json!({ "ok": true }))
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
    let Some(browser) = find_pdf_browser() else {
        // Respaldo universal (ej. Mac solo con Safari): abre el informe listo para imprimir / guardar como PDF (⌘P)
        let stem = default_name.trim_end_matches(".pdf");
        // Va a una carpeta privada de la app (no a la carpeta temporal compartida) y se borra al dia siguiente.
        let dir_imp = data_dir(&app).join("impresion");
        carpeta_privada(&dir_imp);
        limpiar_antiguos(&dir_imp, 1);
        let html_path = dir_imp.join(format!("{stem}.html"));
        let printable = html.replace(
            "style-src 'unsafe-inline'",
            "style-src 'unsafe-inline'; script-src 'unsafe-inline'",
        ) + "<script>window.onload=function(){setTimeout(function(){window.print();},300);};</script>";
        fs::write(&html_path, printable).map_err(|e| e.to_string())?;
        let _ = app
            .opener()
            .open_path(html_path.to_string_lossy().to_string(), None::<&str>);
        return Ok(json!({ "impresion": true }));
    };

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

fn is_case_ext(p: &str) -> bool {
    let lower = p.to_ascii_lowercase();
    lower.ends_with(".o3d") || lower.ends_with(".oim") || lower.ends_with(".vdc")
}

#[tauri::command]
async fn generar_diagnostico(app: AppHandle, modo: Option<String>) -> Result<Value, String> {
    let is_file = modo.as_deref() == Some("archivo");
    let app_pick = app.clone();
    let picked = tauri::async_runtime::spawn_blocking(move || {
        if is_file {
            app_pick
                .dialog()
                .file()
                .set_title("Selecciona el archivo del escáner a diagnosticar (.zip, .rar, .dcm…)")
                .blocking_pick_file()
        } else {
            app_pick
                .dialog()
                .file()
                .set_title("Selecciona la carpeta del escáner a diagnosticar")
                .blocking_pick_folder()
        }
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(fp) = picked else {
        return Ok(Value::Null);
    };
    let chosen = fp.into_path().map_err(|e| e.to_string())?;

    let rep = tauri::async_runtime::spawn_blocking(move || diagnose_input(&chosen))
        .await
        .map_err(|e| e.to_string())?;
    let val = match rep {
        Ok(v) => v,
        Err(msg) => return Ok(json!({ "error": msg })),
    };

    let pretty = serde_json::to_string_pretty(&val).map_err(|e| e.to_string())?;
    let app_save = app.clone();
    let desk = app
        .path()
        .desktop_dir()
        .ok()
        .or_else(|| app.path().download_dir().ok());
    let save_picked = tauri::async_runtime::spawn_blocking(move || {
        let mut dlg = app_save
            .dialog()
            .file()
            .set_title("Guardar diagnóstico anónimo de compatibilidad")
            .set_file_name("diagnostico_escaner_odonto3d.json")
            .add_filter("Diagnóstico JSON", &["json"]);
        if let Some(d) = desk {
            dlg = dlg.set_directory(d);
        }
        dlg.blocking_save_file()
    })
    .await
    .map_err(|e| e.to_string())?;

    let Some(sfp) = save_picked else {
        return Ok(Value::Null);
    };
    let mut dest = sfp.into_path().map_err(|e| e.to_string())?;
    if dest.extension().and_then(|e| e.to_str()) != Some("json") {
        dest.set_extension("json");
    }
    fs::write(&dest, pretty).map_err(|e| e.to_string())?;
    Ok(json!({ "ok": true, "path": dest.to_string_lossy() }))
}

#[tauri::command]
fn inicial(state: State<'_, AppState>) -> Value {
    state.inicial_leido.store(true, Ordering::Relaxed);
    let pend = state.pendiente.lock().unwrap().take();
    let mut vdc: Option<String> = None;
    let mut dir = std::env::var("VISOR_DIR").ok();
    if let Some(p) = pend {
        if is_case_ext(&p) {
            vdc = Some(p);
        } else {
            dir = Some(p);
        }
    }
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

/// Clave pública ed25519 del autor (base64). Se genera con:  python scripts/firma.py generar
/// Mientras esté vacía, la app no aplica estilos remotos ni instala nada: solo avisa de la versión nueva.
const FIRMA_PUBLICA: &str = "SfRgiBNg96Hr5ubcvUrmhzy/oVa+zNtfaq3jxk1I6lo=";
const CSS_FIRMADO: &str = "style-override.firmado.css";
const LIMITE_INSTALADOR: u64 = 1024 * 1024 * 1024;

fn papel_instalador() -> &'static str {
    if cfg!(target_os = "macos") {
        "instalador-macos"
    } else {
        "instalador-windows"
    }
}

fn es_instalador(nombre: &str) -> bool {
    if cfg!(target_os = "macos") {
        nombre.ends_with(".dmg")
    } else {
        nombre.ends_with("-setup.exe")
    }
}

/// (nombre en minúsculas, url) de los archivos de la release.
fn assets_release(j: &Value) -> Vec<(String, String)> {
    j.get("assets")
        .and_then(|a| a.as_array())
        .map(|v| {
            v.iter()
                .filter_map(|a| {
                    let n = a.get("name")?.as_str()?.to_ascii_lowercase();
                    let u = a.get("browser_download_url")?.as_str()?.to_string();
                    (!u.is_empty()).then_some((n, u))
                })
                .collect()
        })
        .unwrap_or_default()
}

fn url_de<'a>(assets: &'a [(String, String)], nombre: &str) -> Option<&'a str> {
    assets.iter().find(|(n, _)| n == nombre).map(|(_, u)| u.as_str())
}

/// Instalador de este sistema y su firma, si la release trae ambos.
fn instalador_firmado(assets: &[(String, String)]) -> Option<(String, String)> {
    assets.iter().find_map(|(n, u)| {
        if !es_instalador(n) {
            return None;
        }
        let sig = url_de(assets, &format!("{n}.sig"))?;
        Some((u.clone(), sig.to_string()))
    })
}

async fn texto_corto(client: &reqwest::Client, url: &str, limite: usize) -> Option<String> {
    let r = client.get(url).send().await.ok()?;
    if !r.status().is_success() {
        return None;
    }
    let b = r.bytes().await.ok()?;
    (b.len() <= limite).then(|| String::from_utf8_lossy(&b).into_owned())
}

async fn ultima_release(client: &reqwest::Client) -> Result<Value, String> {
    let url = format!("https://api.github.com/repos/{REPO}/releases/latest");
    match client.get(url).send().await {
        Ok(r) if r.status().is_success() => r.json::<Value>().await.map_err(|_| "No se pudo leer la respuesta".to_string()),
        Ok(r) if r.status().as_u16() == 404 => Err("Todavía no hay versiones publicadas".to_string()),
        _ => Err("Sin conexión".to_string()),
    }
}

#[tauri::command]
async fn buscar_actualizacion(app: AppHandle) -> Value {
    let actual = app.package_info().version.to_string();
    let css_cache_path = data_dir(&app).join(CSS_FIRMADO);
    // El caché solo se escribe después de verificar la firma, y solo se usa si hay clave configurada.
    let cached_css = (!FIRMA_PUBLICA.is_empty())
        .then(|| fs::read_to_string(&css_cache_path).ok())
        .flatten()
        .filter(|s| !s.trim().is_empty());
    let client = match reqwest::Client::builder().user_agent("Scan-3D").build() {
        Ok(c) => c,
        Err(_) => return json!({ "error": "Sin conexión", "actual": actual, "estiloCss": cached_css }),
    };
    let j = match ultima_release(&client).await {
        Ok(j) => j,
        Err(e) => return json!({ "error": e, "actual": actual, "estiloCss": cached_css }),
    };
    let ver = j
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_start_matches('v')
        .to_string();
    let html_url = j.get("html_url").and_then(|v| v.as_str()).unwrap_or("").to_string();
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
    let assets = assets_release(&j);
    // Se ofrece instalar solo si la release trae el instalador con su firma; la firma se comprueba al descargar.
    let instalable = !FIRMA_PUBLICA.is_empty() && instalador_firmado(&assets).is_some();

    // Parche de estilo: solo desde el archivo de la release y solo con firma válida.
    // Ya no se usa la rama main como respaldo.
    let mut estilo_css = cached_css;
    let mut estilo_auto = false;
    if solo_estilo && !FIRMA_PUBLICA.is_empty() {
        if let (Some(css_url), Some(sig_url)) = (
            url_de(&assets, "style-override.css"),
            url_de(&assets, "style-override.css.sig"),
        ) {
            if let (Some(txt), Some(sig)) = (
                texto_corto(&client, css_url, 131_072).await,
                texto_corto(&client, sig_url, 4096).await,
            ) {
                if scan3d_core::firma::verificar(FIRMA_PUBLICA, "style-override.css", txt.as_bytes(), &sig) {
                    let _ = fs::write(&css_cache_path, &txt);
                    estilo_css = Some(txt);
                    estilo_auto = true;
                }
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
        "instalable": instalable,
        "url": html_url,
        "notas": notas
    })
}

/// Descarga el instalador de la última release, comprueba la firma del autor y solo entonces lo abre.
/// Si la firma falta o no coincide, borra la descarga y no abre nada.
#[tauri::command]
async fn instalar_actualizacion(app: AppHandle) -> Result<Value, String> {
    use sha2::{Digest, Sha256};
    use std::io::Write as _;
    if FIRMA_PUBLICA.is_empty() {
        return Err("Esta copia de Scan 3D no tiene clave de firma configurada.".into());
    }
    let actual = app.package_info().version.to_string();
    let client = reqwest::Client::builder()
        .user_agent("Scan-3D")
        .build()
        .map_err(|_| "Sin conexión".to_string())?;
    let j = ultima_release(&client).await?;
    let ver = j
        .get("tag_name")
        .and_then(|v| v.as_str())
        .unwrap_or("")
        .trim_start_matches('v')
        .to_string();
    if ver.is_empty() || parse_semver(&ver) <= parse_semver(&actual) {
        return Err("No hay una versión nueva.".into());
    }
    let assets = assets_release(&j);
    let (url, sig_url) = instalador_firmado(&assets)
        .ok_or_else(|| "La versión nueva no viene firmada, así que no se instala.".to_string())?;
    let sig = texto_corto(&client, &sig_url, 4096)
        .await
        .ok_or_else(|| "No se pudo descargar la firma.".to_string())?;

    let dir = app.path().download_dir().unwrap_or_else(|_| std::env::temp_dir());
    let ext = if cfg!(target_os = "macos") { "dmg" } else { "exe" };
    let final_path = dir.join(format!("Scan3D-{ver}.{ext}"));
    let tmp_path = dir.join(format!("Scan3D-{ver}.{ext}.parcial"));
    let descarga = async {
        let mut r = client.get(&url).send().await.map_err(|_| ())?;
        if !r.status().is_success() {
            return Err(());
        }
        let mut f = fs::File::create(&tmp_path).map_err(|_| ())?;
        let mut h = Sha256::new();
        let mut total: u64 = 0;
        while let Some(c) = r.chunk().await.map_err(|_| ())? {
            total += c.len() as u64;
            if total > LIMITE_INSTALADOR {
                return Err(());
            }
            h.update(&c);
            f.write_all(&c).map_err(|_| ())?;
        }
        f.flush().map_err(|_| ())?;
        Ok::<_, ()>(h.finalize())
    };
    let huella = match descarga.await {
        Ok(h) => h,
        Err(_) => {
            let _ = fs::remove_file(&tmp_path);
            return Err("No se pudo descargar la actualización.".into());
        }
    };
    if !scan3d_core::firma::verificar_huella(FIRMA_PUBLICA, papel_instalador(), &huella, &sig) {
        let _ = fs::remove_file(&tmp_path);
        return Err("La firma no coincide. La descarga se borró y no se instaló nada.".into());
    }
    fs::rename(&tmp_path, &final_path).map_err(|e| e.to_string())?;
    let _ = app
        .opener()
        .open_path(final_path.to_string_lossy().to_string(), None::<&str>);
    Ok(json!({ "ok": true, "version": ver, "ruta": final_path.to_string_lossy() }))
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
    let initial_path = std::env::args()
        .skip(1)
        .find(|a| !a.starts_with('-') && Path::new(a).exists());
    let state = AppState::default();
    if let Some(p) = initial_path {
        *state.pendiente.lock().unwrap() = Some(p);
    }

    let app = tauri::Builder::default()
        .plugin(tauri_plugin_dialog::init())
        .plugin(tauri_plugin_opener::init())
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
            voltear_volumen,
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
            abrir_url,
            info_equipo,
            drive_estado,
            drive_conectar,
            drive_listar,
            drive_abrir,
            drive_subir,
            generar_diagnostico
        ])
        .build(tauri::generate_context!())
        .expect("error building Scan 3D");

    app.run(|app_handle, event| {
        #[cfg(target_os = "macos")]
        if let tauri::RunEvent::Opened { urls } = event {
            for u in urls {
                if let Ok(path) = u.to_file_path() {
                    let p_str = path.to_string_lossy().to_string();
                    let st = app_handle.state::<AppState>();
                    if st.inicial_leido.load(Ordering::Relaxed) {
                        let ev = if is_case_ext(&p_str) {
                            "abrir-vdc"
                        } else {
                            "abrir-dicom"
                        };
                        let _ = app_handle.emit(ev, p_str);
                    } else {
                        *st.pendiente.lock().unwrap() = Some(p_str);
                    }
                    break;
                }
            }
        }
        #[cfg(not(target_os = "macos"))]
        let _ = (app_handle, event);
    });
}

#[cfg(test)]
mod pruebas_archivos_privados {
    use super::*;

    #[cfg(unix)]
    #[test]
    fn carpeta_privada_solo_del_usuario() {
        use std::os::unix::fs::PermissionsExt;
        let base = tempfile::tempdir().unwrap();
        let d = base.path().join("datos");
        fs::create_dir_all(&d).unwrap();
        fs::set_permissions(&d, fs::Permissions::from_mode(0o755)).unwrap();
        carpeta_privada(&d);
        assert_eq!(fs::metadata(&d).unwrap().permissions().mode() & 0o777, 0o700);
    }

    #[test]
    fn limpiar_antiguos_borra_solo_lo_viejo() {
        let base = tempfile::tempdir().unwrap();
        let viejo = base.path().join("viejo.o3d");
        let nuevo = base.path().join("nuevo.o3d");
        fs::write(&viejo, b"x").unwrap();
        fs::write(&nuevo, b"y").unwrap();
        let hace_10_dias = std::time::SystemTime::now() - std::time::Duration::from_secs(10 * 24 * 3600);
        fs::File::options().write(true).open(&viejo).unwrap().set_modified(hace_10_dias).unwrap();
        limpiar_antiguos(base.path(), 7);
        assert!(!viejo.exists());
        assert!(nuevo.exists());
    }
}
