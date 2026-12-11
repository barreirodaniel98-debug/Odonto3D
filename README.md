# Scan 3D — Visor Dental CBCT (Mac y Windows)

Visor gratuito y rápido de tomografías dentales 3D (CBCT) escrito en **Rust**, diseñado para odontólogos e implantólogos con una curva de aprendizaje mínima.

- **Abre al instante** carpetas DICOM, archivos `.zip`, `.rar` y casos guardados `.o3d` (también `.oim` / `.vdc`).
- **Planificación de implantes 3D reales** con oclusión ósea (Z-buffer), medidas de hueso, nervio dentario y estilos 3D (*Hueso, Rayos X, Translúcido, Brillo máximo*).
- **Cortes sincronizados** (Axial, Panorámica, Transversal, Coronal, Sagital y Vista 3D) con perfiles personalizables, vista ampliada y divisores arrastrables.
- **Informes PDF A4** listos para el paciente o laboratorio, exportación DICOM estándar y modo Claro/Oscuro.
- **Se actualiza solo:** cuando sale una versión nueva, la app avisa y pregunta si actualizar.

---

## Descargar e instalar (sin conocimientos técnicos)

Entra a la última versión publicada en **[Releases de Odonto3D](https://github.com/barreirodaniel98-debug/Odonto3D/releases/latest)** y elige tu sistema:

### En Mac (macOS)
1. Descarga el archivo **`.dmg`** (ej. `Scan 3D_1.2.0_universal.dmg`; funciona en Mac con Apple Silicon y en Mac Intel).
2. Ábrelo y arrastra **Scan 3D** a la carpeta **Aplicaciones**.
3. Si macOS muestra un aviso de desarrollador no verificado la primera vez: haz **clic derecho → Abrir → Abrir**.

### En Windows (Windows 10 / 11)
1. Descarga el archivo **`-setup.exe`** (ej. `Scan 3D_1.2.0_x64-setup.exe`).
2. Haz doble clic y sigue el asistente (*Siguiente → Instalar*).
3. Si Windows SmartScreen pregunta, pulsa **Más información → Ejecutar de todas formas**.

Guía completa (Mac, Windows, servidor web y el visor anterior odontos-imagen):
**[docs/INSTALACION.md](docs/INSTALACION.md)**.

---

## Cómo usar (guía de 4 pasos)
1. **Abrir:** arrastra tu carpeta DICOM, `.zip`, `.rar` o caso `.o3d` sobre la ventana.
2. **Navegar:** usa la rueda del ratón para cambiar de corte, `⌘/Ctrl + rueda` para zoom y **clic derecho + arrastrar** para mover la imagen.
3. **Medir e implantes:** usa **Regla** (clic y arrastra o dos clics) y **Implante** (clic sobre el hueso; arrastra para mover o usa los puntos azul/blanco para inclinar).
4. **Guardar e imprimir:** guarda como `.o3d` para abrir al instante la próxima vez o genera tu PDF desde **Informe**.

---

## Para desarrolladores

El mismo motor se usa de tres formas:

| Pieza | Carpeta | Para qué |
|---|---|---|
| Motor | `crates/scan3d-core` | Lee DICOM/ZIP/RAR, arma el volumen, guarda casos y exporta DICOM. Sin interfaz. |
| App de escritorio | `src-tauri` + `ui/` | Programa para Mac y Windows (Tauri v2). |
| Servidor web | `crates/scan3d-web` + `ui/` | Abre los escáneres desde el navegador, sin instalar nada (para un VPS). |

La interfaz (`ui/index.html`) es la misma en escritorio y web; cambia solo el
"puente": `ui/tauri-bridge.js` en escritorio y `ui/web-bridge.js` en el navegador.

Requisitos: [Rust](https://rustup.rs/) estable y Node.js 20+. En Linux, además, las librerías de WebKitGTK que pide Tauri.

```bash
npm ci                      # instala la herramienta de Tauri
npm run dev                 # abre la app de escritorio en modo desarrollo
cargo test --workspace      # pruebas del motor y del servidor
npx tauri build             # compila la app de escritorio (.app / .dmg / .exe)
cargo build --release -p scan3d-web   # compila el servidor web (para VPS)
```

Servidor web en tu equipo (sin Docker):

```bash
HOST=127.0.0.1 cargo run -p scan3d-web
# abre http://127.0.0.1:8085
```

### Publicar una versión nueva (Mac + Windows)

1. Sube el número de versión (por ejemplo a `1.3.0`) en `src-tauri/tauri.conf.json`,
   `package.json`, `src-tauri/Cargo.toml`, `crates/scan3d-core/Cargo.toml` y
   `crates/scan3d-web/Cargo.toml`.
2. Haz commit, crea la etiqueta y súbela:
   ```bash
   git tag v1.3.0
   git push origin main v1.3.0
   ```
3. GitHub Actions arma el `.dmg` (Mac, universal) y el `-setup.exe` (Windows) y los
   publica en **Releases**.
4. Las apps ya instaladas detectan la versión nueva (al abrir y cada 6 horas) y
   preguntan si actualizar. Si el usuario acepta, se descarga, se verifica la firma,
   se instala y la app se reinicia.

Como la versión se publica sola, prueba los cambios antes de etiquetar
(`npm run dev` o "Run workflow" a mano, que solo arma los instaladores).

### Actualización automática

Usa el actualizador oficial de Tauri contra las *Releases* de este repositorio:

- La app consulta `releases/latest/download/latest.json`, por eso el repositorio
  tiene que ser público.
- Cada paquete de actualización va firmado con una clave propia del actualizador
  (gratis, distinta de los certificados de Apple o Microsoft). La app solo instala
  paquetes con esa firma, así nadie puede colarle una actualización falsa.
- Si una versión se publicó sin esa firma, la app no falla: avisa que hay versión
  nueva y abre la página de descarga.

La clave se configura una sola vez; los pasos están en
[docs/INSTALACION.md](docs/INSTALACION.md#5-configurar-la-actualización-automática-una-sola-vez).

### Seguridad y datos de pacientes

- Nunca subas escáneres al repositorio. `.gitignore` ya excluye `*.dcm`, `*.zip`,
  `*.rar`, `*.o3d`, `*.oim`, `*.vdc`; revisa con `git status` antes de cada commit.
- La clave privada del actualizador y cualquier contraseña van como *secretos* de
  GitHub, nunca en archivos del repositorio.
- El servidor web pide usuario y contraseña (`SCAN3D_CLAVE`) y debe ir detrás de
  HTTPS. Ver [docs/INSTALACION.md](docs/INSTALACION.md#3-servidor-web-vps).

## Licencia
MIT — ver [LICENSE](LICENSE).
