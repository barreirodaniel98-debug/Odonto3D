use axum::body::Body;
use axum::extract::{DefaultBodyLimit, Form, Multipart, Path, Request, State};
use axum::http::{header, HeaderMap, HeaderValue, Method, StatusCode};
use axum::middleware::{self, Next};
use axum::response::{Html, IntoResponse, Redirect, Response};
use axum::routing::{get, post};
use axum::{Extension, Json, Router};
use scan3d_core::{flip_volume, load_input, read_oim, write_dicom_zip, write_oim};
use serde::Deserialize;
use serde_json::{json, Value};
use std::collections::HashMap;
use std::fs::{self, File};
use std::io::Write;
use std::net::SocketAddr;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};
use uuid::Uuid;

const INDEX_HTML_RAW: &str = include_str!("../../../ui/index.html");
const WEB_BRIDGE_JS: &str = include_str!("../../../ui/web-bridge.js");
const MAX_UPLOAD_BYTES: usize = 1536 * 1024 * 1024; // 1.5 GB
const MAX_SESSIONS: usize = 6;
const SESSION_TTL: Duration = Duration::from_secs(2 * 60 * 60);
const LOGIN_TTL: Duration = Duration::from_secs(12 * 60 * 60);
const COOKIE: &str = "scan3d_sesion";
const MAX_FALLOS_POR_MINUTO: u32 = 10;

struct WebCase {
    meta: Value,
    vol: Vec<u8>,
    last_used: Instant,
    /// Sesion (navegador con clave) que subio el caso: solo ella puede verlo o descargarlo.
    dueno: String,
}

struct ServerState {
    cases: Mutex<HashMap<String, WebCase>>,
    /// Clave que hay que escribir para entrar.
    clave: String,
    /// Sesiones abiertas tras escribir la clave, con su ultima actividad.
    sesiones: Mutex<HashMap<String, Instant>>,
    /// Intentos fallidos de clave en el minuto en curso (freno a quien prueba claves).
    fallos: Mutex<(Instant, u32)>,
    /// Se usa https (detras de un proxy): la cookie solo viaja cifrada.
    https: bool,
}

/// Sesion del navegador que hace la peticion, puesta por el control de acceso.
#[derive(Clone)]
struct Sesion(String);

fn iguales_tiempo_constante(a: &[u8], b: &[u8]) -> bool {
    if a.len() != b.len() {
        return false;
    }
    a.iter().zip(b).fold(0u8, |acc, (x, y)| acc | (x ^ y)) == 0
}

fn token_aleatorio() -> String {
    format!("{}{}", Uuid::new_v4().simple(), Uuid::new_v4().simple())
}

fn cookie_de(headers: &HeaderMap, nombre: &str) -> Option<String> {
    for v in headers.get_all(header::COOKIE) {
        let Ok(txt) = v.to_str() else { continue };
        for parte in txt.split(';') {
            if let Some((k, val)) = parte.trim().split_once('=') {
                if k == nombre {
                    return Some(val.to_string());
                }
            }
        }
    }
    None
}

impl ServerState {
    fn new(clave: String, https: bool) -> Self {
        ServerState {
            cases: Mutex::new(HashMap::new()),
            clave,
            sesiones: Mutex::new(HashMap::new()),
            fallos: Mutex::new((Instant::now(), 0)),
            https,
        }
    }

    fn sesion_valida(&self, token: &str) -> bool {
        let mut s = self.sesiones.lock().unwrap();
        let ahora = Instant::now();
        s.retain(|_, t| ahora.duration_since(*t) < LOGIN_TTL);
        match s.get_mut(token) {
            Some(t) => {
                *t = ahora;
                true
            }
            None => false,
        }
    }

    fn abrir_sesion(&self) -> String {
        let t = token_aleatorio();
        self.sesiones.lock().unwrap().insert(t.clone(), Instant::now());
        t
    }

    /// Devuelve false si ya hubo demasiados intentos fallidos en el ultimo minuto.
    fn puede_intentar(&self) -> bool {
        let mut f = self.fallos.lock().unwrap();
        if f.0.elapsed() > Duration::from_secs(60) {
            *f = (Instant::now(), 0);
        }
        f.1 < MAX_FALLOS_POR_MINUTO
    }

    fn anotar_fallo(&self) {
        let mut f = self.fallos.lock().unwrap();
        if f.0.elapsed() > Duration::from_secs(60) {
            *f = (Instant::now(), 0);
        }
        f.1 += 1;
    }

    fn put(&self, meta: Value, vol: Vec<u8>, dueno: &str) -> String {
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
                dueno: dueno.to_string(),
            },
        );
        id
    }

    fn get_vol(&self, id: &str, dueno: &str) -> Option<Vec<u8>> {
        let mut map = self.cases.lock().unwrap();
        let c = map.get_mut(id).filter(|c| c.dueno == dueno)?;
        c.last_used = Instant::now();
        Some(c.vol.clone())
    }

    fn get_case(&self, id: &str, dueno: &str) -> Option<(Value, Vec<u8>)> {
        let mut map = self.cases.lock().unwrap();
        let c = map.get_mut(id).filter(|c| c.dueno == dueno)?;
        c.last_used = Instant::now();
        Some((c.meta.clone(), c.vol.clone()))
    }

    fn flip_case(&self, id: &str, eje: &str, dueno: &str) -> Result<(), String> {
        let mut map = self.cases.lock().unwrap();
        let c = map
            .get_mut(id)
            .filter(|c| c.dueno == dueno)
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
    Extension(Sesion(dueno)): Extension<Sesion>,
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
            let id = state.put(meta.clone(), vol, &dueno);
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
    Extension(Sesion(dueno)): Extension<Sesion>,
    Path(id): Path<String>,
) -> Response {
    match state.get_vol(&id, &dueno) {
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
    Extension(Sesion(dueno)): Extension<Sesion>,
    Path(id): Path<String>,
    Json(req): Json<SaveReq>,
) -> Response {
    let Some((mut meta, vol)) = state.get_case(&id, &dueno) else {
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
    Extension(Sesion(dueno)): Extension<Sesion>,
    Path(id): Path<String>,
    Json(req): Json<ExportReq>,
) -> Response {
    let Some((meta, vol)) = state.get_case(&id, &dueno) else {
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
    Extension(Sesion(dueno)): Extension<Sesion>,
    Path(id): Path<String>,
    Json(req): Json<FlipReq>,
) -> Response {
    match state.flip_case(&id, &req.eje, &dueno) {
        Ok(()) => Json(json!({ "ok": true })).into_response(),
        Err(msg) => (StatusCode::BAD_REQUEST, Json(json!({ "ok": false, "error": msg }))).into_response(),
    }
}

// ---------------- control de acceso ----------------
// Sin la clave nadie puede subir, ver ni descargar escaneres. Ademas:
//  - Solo se aceptan peticiones de esta misma pagina (sin CORS abierto, Origin comprobado).
//  - Cada caso subido solo lo ve la sesion que lo subio.
//  - Tras 10 claves erroneas en un minuto se deja de aceptar intentos durante ese minuto.

const PAGINA_ENTRAR: &str = r#"<!doctype html><html lang="es"><meta charset="utf-8">
<meta name="viewport" content="width=device-width,initial-scale=1"><title>Scan 3D</title>
<body style="font:15px system-ui,sans-serif;background:#0A0A0A;color:#ddd;display:grid;place-items:center;height:100vh;margin:0">
<form method="post" action="/entrar" style="display:grid;gap:10px;width:260px">
<b style="font-size:18px">Scan 3D</b><span style="color:#999">Escribe la clave del servidor</span>
<input name="clave" type="password" autofocus required style="padding:9px;border-radius:8px;border:1px solid #444;background:#151515;color:#eee">
<button style="padding:9px;border-radius:8px;border:0;background:#2f7cf6;color:#fff">Entrar</button>__ERROR__</form></body></html>"#;

fn pagina_entrar(error: &str) -> Response {
    let extra = if error.is_empty() {
        String::new()
    } else {
        format!("<span style=\"color:#f77\">{error}</span>")
    };
    let mut r = Html(PAGINA_ENTRAR.replace("__ERROR__", &extra)).into_response();
    *r.status_mut() = StatusCode::UNAUTHORIZED;
    r
}

#[derive(Deserialize)]
struct EntrarReq {
    clave: String,
}

fn con_cookie(state: &ServerState, mut r: Response, token: &str) -> Response {
    let seguro = if state.https { "; Secure" } else { "" };
    let v = format!("{COOKIE}={token}; HttpOnly; SameSite=Strict; Path=/; Max-Age={}{seguro}", LOGIN_TTL.as_secs());
    if let Ok(h) = HeaderValue::from_str(&v) {
        r.headers_mut().append(header::SET_COOKIE, h);
    }
    r
}

async fn entrar_get() -> Response {
    pagina_entrar("")
}

async fn entrar_post(State(state): State<Arc<ServerState>>, Form(f): Form<EntrarReq>) -> Response {
    if !state.puede_intentar() {
        let mut r = pagina_entrar("Demasiados intentos. Espera un minuto.");
        *r.status_mut() = StatusCode::TOO_MANY_REQUESTS;
        return r;
    }
    if !iguales_tiempo_constante(f.clave.as_bytes(), state.clave.as_bytes()) {
        state.anotar_fallo();
        tokio::time::sleep(Duration::from_millis(400)).await;
        return pagina_entrar("Clave incorrecta.");
    }
    let t = state.abrir_sesion();
    con_cookie(&state, Redirect::to("/").into_response(), &t)
}

async fn salir(State(state): State<Arc<ServerState>>, headers: HeaderMap) -> Response {
    if let Some(t) = cookie_de(&headers, COOKIE) {
        state.sesiones.lock().unwrap().remove(&t);
    }
    let mut r = Redirect::to("/entrar").into_response();
    r.headers_mut().append(
        header::SET_COOKIE,
        HeaderValue::from_static("scan3d_sesion=; HttpOnly; SameSite=Strict; Path=/; Max-Age=0"),
    );
    r
}

fn origen_ajeno(headers: &HeaderMap) -> bool {
    let sitio = headers
        .get("sec-fetch-site")
        .and_then(|v| v.to_str().ok())
        .unwrap_or("");
    if sitio == "cross-site" || sitio == "same-site" {
        return true;
    }
    let Some(origen) = headers.get(header::ORIGIN).and_then(|v| v.to_str().ok()) else {
        return false;
    };
    let host = headers.get(header::HOST).and_then(|v| v.to_str().ok()).unwrap_or("");
    let sin_esquema = origen
        .strip_prefix("https://")
        .or_else(|| origen.strip_prefix("http://"))
        .unwrap_or("");
    sin_esquema.is_empty() || !sin_esquema.eq_ignore_ascii_case(host)
}

async fn control_acceso(State(state): State<Arc<ServerState>>, mut req: Request, next: Next) -> Response {
    let ruta = req.uri().path().to_string();
    let headers = req.headers().clone();
    if origen_ajeno(&headers) {
        return (StatusCode::FORBIDDEN, Json(json!({ "error": "Peticion de otro sitio rechazada." }))).into_response();
    }
    if ruta == "/entrar" || ruta == "/api/health" {
        return next.run(req).await;
    }
    // Enlace de entrada que imprime el servidor local: /?clave=... (se cambia por una cookie).
    if ruta == "/" && req.method() == Method::GET {
        if let Some(q) = req.uri().query() {
            for par in q.split('&') {
                if let Some(v) = par.strip_prefix("clave=") {
                    if state.puede_intentar() && iguales_tiempo_constante(v.as_bytes(), state.clave.as_bytes()) {
                        let t = state.abrir_sesion();
                        return con_cookie(&state, Redirect::to("/").into_response(), &t);
                    }
                    state.anotar_fallo();
                }
            }
        }
    }
    match cookie_de(&headers, COOKIE) {
        Some(t) if state.sesion_valida(&t) => {
            req.extensions_mut().insert(Sesion(t));
            next.run(req).await
        }
        _ if ruta.starts_with("/api/") => {
            (StatusCode::UNAUTHORIZED, Json(json!({ "error": "Escribe la clave del servidor para continuar." }))).into_response()
        }
        _ => Redirect::to("/entrar").into_response(),
    }
}

async fn cabeceras_seguras(req: Request, next: Next) -> Response {
    let mut r = next.run(req).await;
    let h = r.headers_mut();
    h.insert(header::CACHE_CONTROL, HeaderValue::from_static("no-store"));
    h.insert(header::X_CONTENT_TYPE_OPTIONS, HeaderValue::from_static("nosniff"));
    h.insert(header::X_FRAME_OPTIONS, HeaderValue::from_static("DENY"));
    h.insert(header::REFERRER_POLICY, HeaderValue::from_static("same-origin"));
    h.remove(header::ACCESS_CONTROL_ALLOW_ORIGIN);
    r
}

fn es_local(host: &str) -> bool {
    matches!(host, "127.0.0.1" | "localhost" | "::1" | "[::1]")
}

fn construir_app(state: Arc<ServerState>) -> Router {
    Router::new()
        .route("/", get(index_html))
        .route("/entrar", get(entrar_get).post(entrar_post))
        .route("/salir", get(salir))
        .route("/web-bridge.js", get(web_bridge_js))
        .route("/api/health", get(health))
        .route("/api/upload", post(upload_study))
        .route("/api/volume/{id}", get(get_volume))
        .route("/api/flip/{id}", post(flip_study_volume))
        .route("/api/save/{id}", post(save_oim_download))
        .route("/api/export-dicom/{id}", post(export_dicom_download))
        .layer(DefaultBodyLimit::max(MAX_UPLOAD_BYTES))
        .layer(middleware::from_fn_with_state(state.clone(), control_acceso))
        .layer(middleware::from_fn(cabeceras_seguras))
        .with_state(state)
}

#[tokio::main]
async fn main() {
    let port: u16 = std::env::var("PORT")
        .ok()
        .and_then(|s| s.parse().ok())
        .unwrap_or(8085);
    // Por defecto solo escucha en este equipo. Para abrirlo a la red o a internet hay que
    // poner HOST=0.0.0.0 y una clave propia en SCAN3D_CLAVE (minimo 12 caracteres).
    let host = std::env::var("HOST").unwrap_or_else(|_| "127.0.0.1".to_string());
    let clave_env = std::env::var("SCAN3D_CLAVE").unwrap_or_default();
    let clave = if !clave_env.is_empty() {
        if clave_env.chars().count() < 12 {
            eprintln!("SCAN3D_CLAVE es muy corta: usa al menos 12 caracteres.");
            std::process::exit(2);
        }
        clave_env
    } else if es_local(&host) {
        token_aleatorio()
    } else {
        eprintln!(
            "Scan 3D Web no arranca abierto a la red sin clave.\n\
             Define SCAN3D_CLAVE con una clave de al menos 12 caracteres, por ejemplo:\n\
             docker run -e SCAN3D_CLAVE='una-clave-larga' -p 8085:8085 scan3d-web"
        );
        std::process::exit(2);
    };
    let https = std::env::var("SCAN3D_HTTPS").map(|v| v == "1").unwrap_or(false);
    let generada = std::env::var("SCAN3D_CLAVE").unwrap_or_default().is_empty();
    let state = Arc::new(ServerState::new(clave, https));
    let app = construir_app(state.clone());

    let addr: SocketAddr = format!("{host}:{port}").parse().expect("valid bind address");
    if generada {
        println!("Scan 3D Web escuchando solo en este equipo. Abre: http://{addr}/?clave={}", state.clave);
    } else {
        println!("Scan 3D Web escuchando en http://{addr} (pide la clave de SCAN3D_CLAVE)");
    }
    if !https && !es_local(&host) {
        println!("Aviso: sin https la clave y los escaneres viajan sin cifrar. Ponlo detras de un proxy https y usa SCAN3D_HTTPS=1.");
    }
    let listener = tokio::net::TcpListener::bind(addr).await.unwrap();
    axum::serve(listener, app).await.unwrap();
}

#[cfg(test)]
mod pruebas {
    use super::*;
    use axum::http::Request as HttpReq;
    use http_body_util::BodyExt;
    use tower::ServiceExt;

    const CLAVE: &str = "clave-de-prueba-larga";

    fn app() -> (Router, Arc<ServerState>) {
        let st = Arc::new(ServerState::new(CLAVE.to_string(), false));
        (construir_app(st.clone()), st)
    }

    async fn pedir(app: &Router, req: HttpReq<Body>) -> Response {
        app.clone().oneshot(req).await.unwrap()
    }

    fn get(ruta: &str) -> axum::http::request::Builder {
        HttpReq::get(ruta).header(header::HOST, "visor.clinica.cl")
    }

    async fn entrar(app: &Router, clave: &str) -> Response {
        pedir(
            app,
            HttpReq::post("/entrar")
                .header(header::HOST, "visor.clinica.cl")
                .header(header::CONTENT_TYPE, "application/x-www-form-urlencoded")
                .body(Body::from(format!("clave={clave}")))
                .unwrap(),
        )
        .await
    }

    fn cookie(r: &Response) -> String {
        r.headers()[header::SET_COOKIE].to_str().unwrap().split(';').next().unwrap().to_string()
    }

    #[tokio::test]
    async fn sin_clave_no_se_ve_nada() {
        let (app, _) = app();
        let r = pedir(&app, get("/").body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/entrar");
        for ruta in ["/api/volume/x", "/web-bridge.js"] {
            let r = pedir(&app, get(ruta).body(Body::empty()).unwrap()).await;
            assert!(r.status() == StatusCode::UNAUTHORIZED || r.status() == StatusCode::SEE_OTHER, "{ruta}");
        }
        let r = pedir(
            &app,
            HttpReq::post("/api/upload").header(header::HOST, "visor.clinica.cl").body(Body::empty()).unwrap(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
    }

    #[tokio::test]
    async fn clave_erronea_y_freno_de_intentos() {
        let (app, _) = app();
        let r = entrar(&app, "otra-cosa").await;
        assert_eq!(r.status(), StatusCode::UNAUTHORIZED);
        assert!(r.headers().get(header::SET_COOKIE).is_none());
        for _ in 0..10 {
            entrar(&app, "mal").await;
        }
        // Ni siquiera la clave correcta entra mientras dura el freno.
        let r = entrar(&app, CLAVE).await;
        assert_eq!(r.status(), StatusCode::TOO_MANY_REQUESTS);
    }

    #[tokio::test]
    async fn con_clave_funciona_y_la_cookie_es_segura() {
        let (app, _) = app();
        let r = entrar(&app, CLAVE).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        let sc = r.headers()[header::SET_COOKIE].to_str().unwrap().to_string();
        assert!(sc.contains("HttpOnly") && sc.contains("SameSite=Strict"), "{sc}");
        let c = cookie(&r);
        let r = pedir(&app, get("/").header(header::COOKIE, &c).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), StatusCode::OK);
        assert_eq!(r.headers()[header::CACHE_CONTROL], "no-store");
        assert!(r.headers().get(header::ACCESS_CONTROL_ALLOW_ORIGIN).is_none());
        let html = String::from_utf8(r.into_body().collect().await.unwrap().to_bytes().to_vec()).unwrap();
        assert!(html.contains("/web-bridge.js"));
    }

    #[tokio::test]
    async fn enlace_local_con_clave() {
        let (app, _) = app();
        let r = pedir(&app, get(&format!("/?clave={CLAVE}")).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), StatusCode::SEE_OTHER);
        assert_eq!(r.headers()[header::LOCATION], "/");
        assert!(cookie(&r).starts_with("scan3d_sesion="));
        let r = pedir(&app, get("/?clave=adivinada-aaaaaaaaa").body(Body::empty()).unwrap()).await;
        assert_eq!(r.headers()[header::LOCATION], "/entrar");
    }

    #[tokio::test]
    async fn otro_sitio_rechazado_aunque_tenga_sesion() {
        let (app, st) = app();
        let c = cookie(&entrar(&app, CLAVE).await);
        let tok = c.split_once('=').unwrap().1.to_string();
        let id = st.put(json!({"nx":1,"ny":1,"nz":1}), vec![7], &tok);
        let ok = pedir(&app, get(&format!("/api/volume/{id}")).header(header::COOKIE, &c).body(Body::empty()).unwrap()).await;
        assert_eq!(ok.status(), StatusCode::OK);
        for (k, v) in [("origin", "https://pagina-maliciosa.example"), ("origin", "null"), ("sec-fetch-site", "cross-site")] {
            let r = pedir(
                &app,
                get(&format!("/api/volume/{id}")).header(header::COOKIE, &c).header(k, v).body(Body::empty()).unwrap(),
            )
            .await;
            assert_eq!(r.status(), StatusCode::FORBIDDEN, "{k}: {v}");
        }
        let r = pedir(
            &app,
            get(&format!("/api/volume/{id}"))
                .header(header::COOKIE, &c)
                .header("origin", "https://visor.clinica.cl")
                .body(Body::empty())
                .unwrap(),
        )
        .await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn cada_sesion_ve_solo_sus_casos() {
        let (app, st) = app();
        let c1 = cookie(&entrar(&app, CLAVE).await);
        let c2 = cookie(&entrar(&app, CLAVE).await);
        let t1 = c1.split_once('=').unwrap().1.to_string();
        let id = st.put(json!({"nx":1,"ny":1,"nz":1}), vec![1], &t1);
        let r = pedir(&app, get(&format!("/api/volume/{id}")).header(header::COOKIE, &c2).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), StatusCode::NOT_FOUND);
        let r = pedir(&app, get(&format!("/api/volume/{id}")).header(header::COOKIE, &c1).body(Body::empty()).unwrap()).await;
        assert_eq!(r.status(), StatusCode::OK);
    }

    #[tokio::test]
    async fn salir_cierra_la_sesion() {
        let (app, _) = app();
        let c = cookie(&entrar(&app, CLAVE).await);
        pedir(&app, get("/salir").header(header::COOKIE, &c).body(Body::empty()).unwrap()).await;
        let r = pedir(&app, get("/").header(header::COOKIE, &c).body(Body::empty()).unwrap()).await;
        assert_eq!(r.headers()[header::LOCATION], "/entrar");
    }

    #[test]
    fn comparacion_de_claves() {
        assert!(iguales_tiempo_constante(b"abc", b"abc"));
        assert!(!iguales_tiempo_constante(b"abc", b"abd"));
        assert!(!iguales_tiempo_constante(b"abc", b"abcd"));
    }
}
