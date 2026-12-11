# Scan 3D (Odonto3D)

Visor de tomografías dentales (CBCT) hecho en Rust. Abre carpetas DICOM, archivos
`.dcm`/`.ima`, ZIP y RAR, y casos guardados `.o3d` / `.oim` / `.vdc`. Muestra cortes
axial, coronal, sagital, panorámica y 3D, con medidas, implantes, nervio dentario e
informes en PDF.

El mismo motor se usa de tres formas:

| Pieza | Carpeta | Para qué |
|---|---|---|
| Motor | `crates/scan3d-core` | Lee DICOM/ZIP/RAR, arma el volumen, guarda casos y exporta DICOM. Sin interfaz. |
| App de escritorio | `src-tauri` + `ui/` | Programa para Mac y Windows (Tauri v2). |
| Servidor web | `crates/scan3d-web` + `ui/` | Abre los escáneres desde el navegador, sin instalar nada (para un VPS). |

La interfaz (`ui/index.html`) es la misma en escritorio y web; cambia solo el
"puente": `ui/tauri-bridge.js` en escritorio y `ui/web-bridge.js` en el navegador.

**Cómo instalar cada cosa (Mac, Windows, servidor y el visor anterior odontos-imagen):
[docs/INSTALACION.md](docs/INSTALACION.md).**

## Desarrollo

Requisitos: [Rust](https://rustup.rs) estable y Node.js 20 o superior.
En Linux, además, las librerías de WebKitGTK que pide Tauri.

```bash
npm ci                 # instala la herramienta de Tauri
npm run dev            # abre la app de escritorio en modo desarrollo
cargo test -p scan3d-core -p scan3d-web   # pruebas del motor y del servidor
```

Servidor web en tu equipo (sin Docker):

```bash
HOST=127.0.0.1 cargo run -p scan3d-web
# abre http://127.0.0.1:8085
```

## Publicar una versión nueva

1. Sube el número de versión (por ejemplo a `1.3.0`) en `src-tauri/tauri.conf.json`,
   `package.json`, `src-tauri/Cargo.toml`, `crates/scan3d-core/Cargo.toml` y
   `crates/scan3d-web/Cargo.toml`.
2. Haz commit, crea la etiqueta y súbela:
   ```bash
   git tag v1.3.0
   git push origin main v1.3.0
   ```
3. GitHub Actions arma el `.dmg` (Mac, universal) y el `-setup.exe` (Windows) y crea
   una versión en **borrador** en la pestaña *Releases*.
4. Descarga y prueba los instaladores. Si están bien, pulsa **Publish release**.
5. Las apps ya instaladas detectan la versión nueva (al abrir y cada 6 horas) y
   preguntan si actualizar. Si el usuario acepta, se descarga, se verifica la firma,
   se instala y la app se reinicia.

## Actualización automática

Usa el actualizador oficial de Tauri contra las *Releases* de este repositorio:

- La app consulta `releases/latest/download/latest.json`. Por eso **el repositorio
  tiene que ser público**, o las apps no pueden ver las versiones.
- Cada paquete de actualización va firmado con una clave propia del actualizador
  (gratis, distinta de los certificados de Apple o Microsoft). La app solo instala
  paquetes con esa firma, así nadie puede colarle una actualización falsa.
- Si una versión se publicó sin esa firma, la app no falla: avisa que hay versión
  nueva y abre la página de descarga.

La clave se configura una sola vez; los pasos están en
[docs/INSTALACION.md](docs/INSTALACION.md#5-configurar-la-actualización-automática-una-sola-vez).

## Seguridad y datos de pacientes

- Nunca subas escáneres al repositorio. `.gitignore` ya excluye `*.dcm`, `*.zip`,
  `*.rar`, `*.oim`, `*.vdc`; revisa con `git status` antes de cada commit.
- La clave privada del actualizador y cualquier contraseña van como *secretos* de
  GitHub, nunca en archivos del repositorio.
- El servidor web pide usuario y contraseña (`SCAN3D_CLAVE`) y debe ir detrás de
  HTTPS. Ver [docs/INSTALACION.md](docs/INSTALACION.md#3-servidor-web-vps).
