use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Multipart, Path, State};
use axum::http::{header, StatusCode};
use axum::response::{Html, IntoResponse, Response};
use axum::routing::{get, post};
use axum::{Json, Router};
use scan3d_core::{flip_volume, load_input, read_oim, write_dicom_zip, write_oim};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use tower_http::cors::CorsLayer;
use uuid::Uuid;

const INDEX_HTML_RAW: &str = include_str!("../../../ui/index.html");
const WEB_BRIDGE_JS: &str = include_str!("../../../ui/web-bridge.js");
const MAX_UPLOAD_BYTES: usize = 1536 * 1024 * 1024; // 1.5 GB
const MAX_SESSIONS: usize = 6;
const SESSION_TTL: Duration = Duration::from_secs(2 * 60 * 60);

struct WebCase {
    meta: Value,
    vol: Vec<u8>,
    last_used: Instant,
}

#[derive(Default)]
struct ServerState {
    cases: Mutex<HashMap<String, WebCase>>,
}

impl ServerState {
    fn put(&self, meta: Value, vol: Vec<u8>) -> String {
        let mut map = self.cases.lock().unwrap();
        let now = Instant::now();
        map.retain(|_, c| now.duration_since(c.last_used) < SESSION_TTL);
        while map.len() >= MAX_SESSIONS {
            if let Some(oldest_key) = map
                .iter()
                .min_by_key(|(_, c)| c.last_used)
                .map(|(k, _)| k.clone())
            {
                map.remove(&oldest_key);
            } else {
                break;
            }
        }
        let id = Uuid::new_v4().to_string();
        map.insert(
            id.clone(),
            WebCase {
                meta,
                vol,
                last_used: now,
            },
        );
        id
    }

    fn get_vol(&self, id: &str) -> Option<Vec<u8>> {
        let mut map = self.cases.lock().unwrap();
        let c = map.get_mut(id)?;
        c.last_used = Instant::now();
        Some(c.vol.clone())
    }

    fn get_case(&self, id: &str) -> Option<(Value, Vec<u8>)> {
        let mut map = self.cases.lock().unwrap();
        let c = map.get_mut(id)?;
        c.last_used = Instant::now();
        Some((c.meta.clone(), c.vol.clone()))
    }

    fn flip_case(&self, id: &str, eje: &str) -> Result<(), String> {
        let mut map = self.cases.lock().unwrap();
        let c = map
            .get_mut(id)
            .ok_or_else(|| "Sesión expirada. Vuelve a cargar el escáner.".to_string())?;
        let nx = c.meta.get("nx").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let ny = c.meta.get("ny").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        let nz = c.meta.get("nz").and_then(|v| v.as_u64()).unwrap_or(0) as usize;
        flip_volume(&mut c.vol, nx, ny, nz, eje)?;
        c.last_used = Instant::now();
        Ok(())
    }
}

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

async fn upload_study(
    State(state): State<Arc<ServerState>>,
    mut multipart: Multipart,
) -> impl IntoResponse {
    let tmp = match tempfile::Builder::new().prefix("scan3d-web-up-").tempdir() {
        Ok(t) => t,
        Err(e) => {
            return (
                StatusCode::INTERNAL_SERVER_ERROR,
                Json(json!({ "error": format!("No se pudo preparar carpeta temporal: {e}") })),
            );
        }
    };

    let mut saved_files = Vec::new();
    let mut idx = 0usize;
    while let Ok(Some(mut field)) = multipart.next_field().await {
        let raw_name = field
            .file_name()
            .map(|s| s.to_string())
            .unwrap_or_else(|| format!("archivo_{idx}.bin"));
        let safe_name: String = raw_name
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
            .collect();
        let out_path = tmp.path().join(format!("{idx:05}_{safe_name}"));
        let mut file = match File::create(&out_path) {
            Ok(f) => f,
            Err(e) => {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("No se pudo guardar archivo subido: {e}") })),
                );
            }
        };
        while let Ok(Some(chunk)) = field.chunk().await {
            if let Err(e) = file.write_all(&chunk) {
                return (
                    StatusCode::INTERNAL_SERVER_ERROR,
                    Json(json!({ "error": format!("Error al escribir subida: {e}") })),
                );
            }
        }
        saved_files.push(out_path);
        idx += 1;
    }

    if saved_files.is_empty() {
        return (
            StatusCode::BAD_REQUEST,
            Json(json!({ "error": "No se recibió ningún archivo." })),
        );
    }

    let tmp_path = tmp.path().to_path_buf();
    let first_file = saved_files[0].clone();
    let single_file = saved_files.len() == 1;

    let decoded = tokio::task::spawn_blocking(move || -> Result<(Value, Option<Value>, Vec<u8>), String> {
        let _keep_tmp = tmp;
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
    })
    .await;

    match decoded {
        Ok(Ok((meta, case_state, vol))) => {
            let id = state.put(meta.clone(), vol);
            (
                StatusCode::OK,
                Json(json!({
                    "id": id,
                    "meta": meta,
                    "state": case_state
                })),
            )
        }
        Ok(Err(msg)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": format!("Error interno al procesar escáner: {e}") })),
        ),
    }
}

async fn get_volume(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
) -> Response {
    match state.get_vol(&id) {
        Some(bytes) => Response::builder()
            .status(StatusCode::OK)
            .header(header::CONTENT_TYPE, "application/octet-stream")
            .body(Body::from(bytes))
            .unwrap(),
        None => (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Sesión de volumen expirada o inexistente." })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct SaveReq {
    state: Value,
    #[serde(default)]
    anonimo: bool,
}

async fn save_oim_download(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<SaveReq>,
) -> Response {
    let Some((mut meta, vol)) = state.get_case(&id) else {
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Sesión expirada. Vuelve a cargar el escáner." })),
        )
            .into_response();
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
        Ok(Err(msg)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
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
        return (
            StatusCode::NOT_FOUND,
            Json(json!({ "error": "Sesión expirada. Vuelve a cargar el escáner." })),
        )
            .into_response();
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
        Ok(Err(msg)) => (StatusCode::BAD_REQUEST, Json(json!({ "error": msg }))).into_response(),
        Err(e) => (
            StatusCode::INTERNAL_SERVER_ERROR,
            Json(json!({ "error": e.to_string() })),
        )
            .into_response(),
    }
}

#[derive(Deserialize)]
struct FlipReq {
    eje: String,
}

async fn flip_study_volume(
    State(state): State<Arc<ServerState>>,
    Path(id): Path<String>,
    Json(req): Json<FlipReq>,
) -> Response {
    match state.flip_case(&id, &req.eje) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg }))).into_response(),
    }
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8085);
    let host = std::env::var("HOST").unwrap_or_else(|_| "0.0.0.0".to_string());
    let state = Arc::new(ServerState::default());

    let app = Router::new()
        .route("/", get(index_html))
        .route("/web-bridge.js", get(web_bridge_js))
        .route("/api/health", get(health))
        .route("/api/upload", post(upload_study))
        .route("/api/volume/{id}", get(get_volume))
        .route("/api/flip/{id}", post(flip_study_volume))
        .route("/api/save/{id}", post(save_oim_download))
        .route("/api/export-dicom/{id}", post(export_dicom_download))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .layer(CorsLayer::permissive())
        .with_state(state);

    let addr: SocketAddr = format!("{host}:{port}").parse().expect("valid bind address");
    println!("Scan 3D Web escuchando en http://{addr}");
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}
