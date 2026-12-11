//! Servidor web de Scan 3D: permite abrir escáneres CBCT desde el navegador.
//!
//! Configuración por variables de entorno (ver README.md):
//! - `HOST` / `PORT`: dirección y puerto (por defecto 0.0.0.0:8085).
//! - `SCAN3D_CLAVE`: contraseña de acceso (usuario `SCAN3D_USUARIO`, por defecto "clinica").
//!   Obligatoria si el servidor escucha fuera de localhost, salvo `SCAN3D_SIN_CLAVE=1`.
//! - `SCAN3D_MAX_SUBIDA_MB`: tamaño máximo de una subida (por defecto 1536 MB).
//! - `SCAN3D_MAX_CASOS`: casos abiertos a la vez en memoria (por defecto 6).
//! - `SCAN3D_MAX_PROCESOS`: escáneres que se procesan a la vez (por defecto 2).

use axum::body::{Body, Bytes};
use axum::extract::{DefaultBodyLimit, Multipart, Path, Request, State};
use axum::http::{header, HeaderValue, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use base64::Engine;
use scan3d_core::{load_input, read_oim, write_dicom_zip, write_oim};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use subtle::ConstantTimeEq;
use tokio::sync::Semaphore;
use uuid::Uuid;

const INDEX_HTML_RAW: &str = include_str!("../../../ui/index.html");
const WEB_BRIDGE_JS: &str = include_str!("../../../ui/web-bridge.js");

/// Un caso se borra de memoria si nadie lo usa durante este tiempo.
const SESSION_TTL: Duration = Duration::from_secs(2 * 60 * 60);
/// Con el servidor lleno, solo se libera el caso de otra persona si su pestaña
/// lleva este tiempo sin dar señales (el navegador avisa cada 5 minutos).
const IDLE_EVICT: Duration = Duration::from_secs(15 * 60);
const CLEANUP_EVERY: Duration = Duration::from_secs(10 * 60);

struct Config {
    usuario: String,
    clave: Option<String>,
    max_subida_bytes: usize,
    max_casos: usize,
}

impl Config {
    fn from_env() -> Self {
        let num = |k: &str, def: usize| -> usize {
            std::env::var(k)
                .ok()
                .and_then(|s| s.trim().parse::<usize>().ok())
                .filter(|n| *n > 0)
                .unwrap_or(def)
        };
        Config {
            usuario: std::env::var("SCAN3D_USUARIO")
                .ok()
                .filter(|s| !s.is_empty())
                .unwrap_or_else(|| "clinica".to_string()),
            clave: std::env::var("SCAN3D_CLAVE").ok().filter(|s| !s.is_empty()),
            max_subida_bytes: num("SCAN3D_MAX_SUBIDA_MB", 1536).saturating_mul(1024 * 1024),
            max_casos: num("SCAN3D_MAX_CASOS", 6),
        }
    }
}

struct WebCase {
    meta: Value,
    /// `Bytes` se clona sin copiar el volumen (puede pesar cientos de MB).
    vol: Bytes,
    last_used: Instant,
}

struct ServerState {
    cfg: Config,
    cases: Mutex<HashMap<String, WebCase>>,
    procesando: Arc<Semaphore>,
}

enum Lleno {
    Ocupado,
}

impl ServerState {
    /// Quita los casos vencidos y, si sigue lleno, el caso más inactivo
    /// solo si su pestaña ya está cerrada. Nunca cierra un caso en uso.
    fn hacer_espacio(&self, map: &mut HashMap<String, WebCase>) -> Result<(), Lleno> {
        let now = Instant::now();
        map.retain(|_, c| now.duration_since(c.last_used) < SESSION_TTL);
        while map.len() >= self.cfg.max_casos {
            let oldest = map
                .iter()
                .map(|(k, c)| (k.clone(), now.duration_since(c.last_used)))
                .max_by_key(|(_, idle)| *idle);
            match oldest {
                Some((k, idle)) if idle >= IDLE_EVICT => {
                    map.remove(&k);
                }
                _ => return Err(Lleno::Ocupado),
            }
        }
        Ok(())
    }

    fn hay_espacio(&self) -> bool {
        let mut map = self.cases.lock().unwrap();
        self.hacer_espacio(&mut map).is_ok()
    }

    fn put(&self, meta: Value, vol: Vec<u8>) -> Result<String, Lleno> {
        let mut map = self.cases.lock().unwrap();
        self.hacer_espacio(&mut map)?;
        let id = Uuid::new_v4().to_string();
        map.insert(
            id.clone(),
            WebCase {
                meta,
                vol: Bytes::from(vol),
                last_used: Instant::now(),
            },
        );
        Ok(id)
    }

    fn touch(&self, id: &str) -> bool {
        let mut map = self.cases.lock().unwrap();
        match map.get_mut(id) {
            Some(c) => {
                c.last_used = Instant::now();
                true
            }
            None => false,
        }
    }

    fn get_case(&self, id: &str) -> Option<(Value, Bytes)> {
        let mut map = self.cases.lock().unwrap();
        let c = map.get_mut(id)?;
        c.last_used = Instant::now();
        Some((c.meta.clone(), c.vol.clone()))
    }

    fn limpiar_vencidos(&self) {
        let now = Instant::now();
        self.cases
            .lock()
            .unwrap()
            .retain(|_, c| now.duration_since(c.last_used) < SESSION_TTL);
    }
}

fn error(code: StatusCode, msg: impl Into<String>) -> Response {
    (code, Json(json!({ "error": msg.into() }))).into_response()
}

const MSG_LLENO: &str =
    "El servidor tiene el máximo de casos abiertos. Cierra un caso en otra pestaña o intenta en unos minutos.";

// ---------- seguridad ----------

fn ct_eq(a: &str, b: &str) -> bool {
    a.as_bytes().ct_eq(b.as_bytes()).into()
}

/// Exige usuario y contraseña (HTTP Basic) si `SCAN3D_CLAVE` está definida.
/// El navegador muestra su propia ventana de acceso y luego reenvía la clave
/// en cada petición. Usar siempre detrás de HTTPS (ver README.md).
async fn exigir_clave(State(st): State<Arc<ServerState>>, req: Request, next: Next) -> Response {
    let Some(clave) = st.cfg.clave.as_deref() else {
        return next.run(req).await;
    };
    if req.uri().path() == "/api/health" {
        return next.run(req).await;
    }
    let ok = req
        .headers()
        .get(header::AUTHORIZATION)
        .and_then(|v| v.to_str().ok())
        .and_then(|v| v.strip_prefix("Basic "))
        .and_then(|b| base64::engine::general_purpose::STANDARD.decode(b.trim()).ok())
        .and_then(|d| String::from_utf8(d).ok())
        .map(|cred| {
            let (u, p) = cred.split_once(':').unwrap_or((cred.as_str(), ""));
            // `&` y no `&&`: comparar siempre ambos para no filtrar cuál falló.
            ct_eq(u, &st.cfg.usuario) & ct_eq(p, clave)
        })
        .unwrap_or(false);
    if ok {
        return next.run(req).await;
    }
    // Frena los intentos de adivinar la clave.
    tokio::time::sleep(Duration::from_millis(400)).await;
    (
        StatusCode::UNAUTHORIZED,
        [(
            header::WWW_AUTHENTICATE,
            "Basic realm=\"Scan 3D\", charset=\"UTF-8\"",
        )],
        "Se requiere usuario y contraseña.",
    )
        .into_response()
}

/// Cabeceras básicas: sin caché para datos de pacientes y sin incrustar la app en otros sitios.
async fn cabeceras(req: Request, next: Next) -> Response {
    let es_api = req.uri().path().starts_with("/api/");
    let mut res = next.run(req).await;
    let h = res.headers_mut();
    h.insert("x-content-type-options", HeaderValue::from_static("nosniff"));
    h.insert("x-frame-options", HeaderValue::from_static("DENY"));
    h.insert("referrer-policy", HeaderValue::from_static("no-referrer"));
    if es_api {
        h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    }
    res
}

// ---------- rutas ----------

async fn index_html() -> Html<String> {
    Html(
        INDEX_HTML_RAW
            .replace(
                "<script src=\"tauri-bridge.js\"></script>",
                "<script src=\"/web-bridge.js\"></script>",
            )
            .replace("connect-src 'none'", "connect-src 'self'"),
    )
}

async fn web_bridge_js() -> impl IntoResponse {
    (
        [(
            header::CONTENT_TYPE,
            "application/javascript; charset=utf-8",
        )],
        WEB_BRIDGE_JS,
    )
}

async fn health() -> Json<Value> {
    Json(json!({
        "ok": true,
        "service": "scan3d-web",
        "version": env!("CARGO_PKG_VERSION")
    }))
}

fn nombre_subida(raw_name: &str) -> String {
    let base = raw_name
        .replace('\\', "/")
        .rsplit('/')
        .next()
        .unwrap_or("archivo.bin")
        .chars()
        .map(|c| {
            if c.is_ascii_alphanumeric() || matches!(c, '.' | '_' | '-') {
                c
            } else {
                '_'
            }
        })
        .take(80)
        .collect::<String>();
    let base = base.trim_start_matches('.').to_string();
    if base.is_empty() {
        "archivo.bin".to_string()
    } else {
        base
    }
}

async fn upload_study(State(state): State<Arc<ServerState>>, mut multipart: Multipart) -> Response {
    // Rechazar antes de recibir gigas si no hay dónde guardar el caso.
    if !state.hay_espacio() {
        return error(StatusCode::SERVICE_UNAVAILABLE, MSG_LLENO);
    }
    let Ok(permiso) = state.procesando.clone().try_acquire_owned() else {
        return error(
            StatusCode::SERVICE_UNAVAILABLE,
            "El servidor está procesando otros escáneres. Intenta de nuevo en un minuto.",
        );
    };

    let tmp = match tempfile::Builder::new().prefix("scan3d-web-up-").tempdir() {
        Ok(t) => t,
        Err(e) => {
            return error(
                StatusCode::INTERNAL_SERVER_ERROR,
                format!("No se pudo preparar carpeta temporal: {e}"),
            )
        }
    };

    let mut saved_files = Vec::new();
    let mut idx = 0usize;
    loop {
        let mut field = match multipart.next_field().await {
            Ok(Some(f)) => f,
            Ok(None) => break,
            Err(e) => return error_subida(e),
        };
        let raw_name = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("archivo_{idx}.bin"));
        let out_path = tmp
            .path()
            .join(format!("{idx:05}_{}", nombre_subida(&raw_name)));
        let mut file = match File::create(&out_path) {
            Ok(f) => f,
            Err(e) => {
                return error(
                    StatusCode::INTERNAL_SERVER_ERROR,
                    format!("No se pudo guardar archivo subido: {e}"),
                )
            }
        };
        loop {
            match field.chunk().await {
                Ok(Some(chunk)) => {
                    if let Err(e) = file.write_all(&chunk) {
                        return error(
                            StatusCode::INTERNAL_SERVER_ERROR,
                            format!("Error al escribir subida: {e}"),
                        );
                    }
                }
                Ok(None) => break,
                // Antes este error se ignoraba y se procesaba un archivo cortado.
                Err(e) => return error_subida(e),
            }
        }
        saved_files.push(out_path);
        idx += 1;
    }

    if saved_files.is_empty() {
        return error(StatusCode::BAD_REQUEST, "No se recibió ningún archivo.");
    }

    let tmp_path = tmp.path().to_path_buf();
    let first_file = saved_files[0].clone();
    let single_file = saved_files.len() == 1;

    let decoded = tokio::task::spawn_blocking(
        move || -> Result<(Value, Option<Value>, Vec<u8>), String> {
            let _keep_tmp = tmp;
            let _permiso = permiso;
            if single_file {
                let lower = first_file.to_string_lossy().to_ascii_lowercase();
                if lower.ends_with(".o3d") || lower.ends_with(".oim") || lower.ends_with(".vdc") {
                    let oim = read_oim(&first_file)?;
                    return Ok((oim.meta, Some(oim.state), oim.vol));
                }
                let study = load_input(&first_file)?;
                let meta = serde_json::to_value(&study.meta).map_err(|e| e.to_string())?;
                return Ok((meta, None, study.vol));
            }
            let study = load_input(&tmp_path)?;
            let meta = serde_json::to_value(&study.meta).map_err(|e| e.to_string())?;
            Ok((meta, None, study.vol))
        },
    )
    .await;

    match decoded {
        Ok(Ok((meta, case_state, vol))) => match state.put(meta.clone(), vol) {
            Ok(id) => (
                StatusCode::OK,
                Json(json!({ "id": id, "meta": meta, "state": case_state })),
            )
                .into_response(),
            Err(Lleno::Ocupado) => error(StatusCode::SERVICE_UNAVAILABLE, MSG_LLENO),
        },
        Ok(Err(msg)) => error(StatusCode::BAD_REQUEST, msg),
        Err(e) => error(
            StatusCode::INTERNAL_SERVER_ERROR,
            format!("Error interno al procesar escáner: {e}"),
        ),
    }
}

fn error_subida(e: axum::extract::multipart::MultipartError) -> Response {
    if e.status() == StatusCode::PAYLOAD_TOO_LARGE {
        error(
            StatusCode::PAYLOAD_TOO_LARGE,
            "El archivo supera el tamaño máximo permitido por el servidor.",
        )
    } else {
        error(
            StatusCode::BAD_REQUEST,
            format!("La subida se interrumpió antes de terminar: {e}"),
        )
    }
}

async fn get_volume(State(state): State<Arc<ServerState>>, Path(id): Path<String>) -> Response {
    match state.get_case(&id) {
        Some((_, bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(bytes))
            .unwrap(),
        None => error(
            StatusCode::NOT_FOUND,
            "Sesión de volumen expirada o inexistente.",
        ),
    }
}

/// El navegador llama aquí cada pocos minutos mientras la pestaña está abierta,
/// para que el servidor no libere un caso que alguien sigue mirando.
async fn keepalive(State(state): State<Arc<ServerState>>, Path(id): Path<String>) -> StatusCode {
    if state.touch(&id) {
        StatusCode::NO_CONTENT
    } else {
        StatusCode::NOT_FOUND
    }
}

#[derive(Deserialize)]
struct SaveReq {
    state: Value,
    #[serde(default)]
    anonimo: bool,
}

const MSG_EXPIRADA: &str = "Sesión expirada. Vuelve a cargar el escáner.";

async fn save_oim_download(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<SaveReq>,
) -> Response {
    let Some((mut meta, vol)) = state.get_case(&id) else {
        return error(StatusCode::NOT_FOUND, MSG_EXPIRADA);
    };
    let mut st = req.state;
    if req.anonimo {
        if let Some(m) = meta.as_object_mut() {
            m.remove("paciente");
            m.insert("nombre".to_string(), json!("Caso anónimo"));
        }
        if let Some(s) = st.as_object_mut() {
            s.insert("nombre".to_string(), json!("Caso anónimo"));
            s.insert("notas".to_string(), json!(""));
        }
    }
    let res = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let out = tmp.path().join("caso.oim");
        write_oim(&out, &meta, &st, &vol, None)?;
        fs::read(&out).map_err(|e| e.to_string())
    })
    .await;

    match res {
        Ok(Ok(bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"caso.o3d\"",
            )
            .body(Body::from(bytes))
            .unwrap(),
        Ok(Err(msg)) => error(StatusCode::BAD_REQUEST, msg),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

#[derive(Deserialize)]
struct ExportReq {
    nombre: Option<String>,
    #[serde(default)]
    anonimo: bool,
}

async fn export_dicom_download(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<ExportReq>,
) -> Response {
    let Some((meta, vol)) = state.get_case(&id) else {
        return error(StatusCode::NOT_FOUND, MSG_EXPIRADA);
    };
    let nombre = req.nombre.unwrap_or_else(|| "estudio".to_string());
    let anonimo = req.anonimo;
    let res = tokio::task::spawn_blocking(move || -> Result<Vec<u8>, String> {
        let tmp = tempfile::tempdir().map_err(|e| e.to_string())?;
        let out = tmp.path().join("dicom.zip");
        write_dicom_zip(&out, &meta, &vol, anonimo, Some(&nombre))?;
        fs::read(&out).map_err(|e| e.to_string())
    })
    .await;

    match res {
        Ok(Ok(bytes)) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/zip")
            .header(
                header::CONTENT_DISPOSITION,
                "attachment; filename=\"estudio-DICOM.zip\"",
            )
            .body(Body::from(bytes))
            .unwrap(),
        Ok(Err(msg)) => error(StatusCode::BAD_REQUEST, msg),
        Err(e) => error(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()),
    }
}

fn es_local(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn app(state: Arc<ServerState>) -> Router {
    let limite = state.cfg.max_subida_bytes;
    Router::new()
        .route("/", get(index_html))
        .route("/web-bridge.js", get(web_bridge_js))
        .route("/api/health", get(health))
        .route("/api/upload", post(upload_study))
        .route("/api/volume/{id}", get(get_volume))
        .route("/api/keepalive/{id}", post(keepalive))
        .route("/api/save/{id}", post(save_oim_download))
        .route("/api/export-dicom/{id}", post(export_dicom_download))
        .layer(DefaultBodyLimit::max(limite))
        .layer(middleware::from_fn_with_state(state.clone(), exigir_clave))
        .layer(middleware::from_fn(cabeceras))
        // Sin CORS: la página y la API viven en el mismo origen, así que ningún
        // otro sitio web necesita (ni debe poder) llamar a esta API.
        .with_state(state)
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8085);
    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let cfg = Config::from_env();

    let sin_clave_permitido = std::env::var("SCAN3D_SIN_CLAVE").as_deref() == Ok("1");
    match cfg.clave.as_deref() {
        None if !es_local(&host) && !sin_clave_permitido => {
            eprintln!(
                "ERROR: el servidor escucharía en {host} sin contraseña.\n\
                 Define SCAN3D_CLAVE (y opcionalmente SCAN3D_USUARIO), o usa HOST=127.0.0.1,\n\
                 o SCAN3D_SIN_CLAVE=1 si de verdad quieres dejarlo abierto (no recomendado con datos de pacientes)."
            );
            std::process::exit(1);
        }
        None => eprintln!("AVISO: servidor sin contraseña."),
        Some(c) if c.chars().count() < 10 => {
            eprintln!("AVISO: SCAN3D_CLAVE es corta; usa al menos 10 caracteres.")
        }
        Some(_) => {}
    }

    let procesos = std::env::var("SCAN3D_MAX_PROCESOS")
        .ok()
        .and_then(|s| s.parse::<usize>().ok())
        .filter(|n| *n > 0)
        .unwrap_or(2);
    println!(
        "Límites: subida {} MB, {} casos abiertos, {} procesos a la vez, contraseña {}",
        cfg.max_subida_bytes / (1024 * 1024),
        cfg.max_casos,
        procesos,
        if cfg.clave.is_some() { "sí" } else { "no" }
    );

    let state = Arc::new(ServerState {
        cfg,
        cases: Mutex::new(HashMap::new()),
        procesando: Arc::new(Semaphore::new(procesos)),
    });

    let limpieza = state.clone();
    tokio::spawn(async move {
        let mut tick = tokio::time::interval(CLEANUP_EVERY);
        loop {
            tick.tick().await;
            limpieza.limpiar_vencidos();
        }
    });

    let addr: SocketAddr = format!("{host}:{port}")
        .parse()
        .expect("HOST/PORT no forman una dirección válida");
    println!("Scan 3D Web escuchando en http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app(state)).await.unwrap();
}

#[cfg(test)]
mod tests {
    use super::*;

    fn estado(max_casos: usize) -> ServerState {
        ServerState {
            cfg: Config {
                usuario: "clinica".into(),
                clave: None,
                max_subida_bytes: 1024,
                max_casos,
            },
            cases: Mutex::new(HashMap::new()),
            procesando: Arc::new(Semaphore::new(1)),
        }
    }

    #[test]
    fn lleno_no_cierra_casos_en_uso() {
        let st = estado(2);
        st.put(json!({}), vec![1]).ok().unwrap();
        st.put(json!({}), vec![2]).ok().unwrap();
        assert!(st.put(json!({}), vec![3]).is_err());
        assert_eq!(st.cases.lock().unwrap().len(), 2);
    }

    #[test]
    fn lleno_libera_caso_inactivo() {
        let st = estado(1);
        let viejo = st.put(json!({}), vec![1]).ok().unwrap();
        st.cases.lock().unwrap().get_mut(&viejo).unwrap().last_used =
            Instant::now() - IDLE_EVICT - Duration::from_secs(1);
        let nuevo = st.put(json!({}), vec![2]).ok().unwrap();
        let map = st.cases.lock().unwrap();
        assert!(map.contains_key(&nuevo) && !map.contains_key(&viejo));
    }

    #[test]
    fn nombres_de_subida_seguros() {
        assert_eq!(nombre_subida("../../etc/passwd"), "passwd");
        assert_eq!(nombre_subida("C:\\x\\..\\.bashrc"), "bashrc");
        assert_eq!(nombre_subida(""), "archivo.bin");
    }

    #[test]
    fn compara_claves() {
        assert!(ct_eq("abc", "abc"));
        assert!(!ct_eq("abc", "abd"));
        assert!(!ct_eq("abc", "abcd"));
    }
}
