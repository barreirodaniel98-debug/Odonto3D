<p align="center">
  <img src="docs/icon.png" width="88" alt="Odonto3D">
</p>

<h1 align="center">Odonto3D (Scan 3D) — Visor Dental CBCT en Rust</h1>

<p align="center">
  Visor gratuito y ultrarrápido de tomografías dentales 3D (CBCT) para <strong>Mac y Windows</strong>, diseñado para odontólogos e implantólogos.
</p>

<p align="center">
  <a href="https://barreirodaniel98-debug.github.io/Odonto3D/"><strong>🌐 Página oficial de descarga (Mac y Windows)</strong></a> ·
  <a href="https://github.com/barreirodaniel98-debug/Odonto3D/releases/latest"><strong>⬇️ Descargar última versión</strong></a> ·
  <a href="https://barreirodaniel98-debug.github.io/OdontoRX/"><strong>🦷 Ver OdontoRX (Periapicales)</strong></a>
</p>

<p align="center">
  <img src="docs/preview.png" alt="Captura de Odonto3D con implante 3D real y cortes sincronizados" width="900">
</p>

---

## Descarga rápida (sin saber programar)

👉 **[Entra aquí para descargar Odonto3D en 1 clic](https://barreirodaniel98-debug.github.io/Odonto3D/)** (detecta automáticamente si usas Mac o Windows).

- **En Mac (macOS):** descarga el archivo `.dmg`, ábrelo y arrastra **Scan 3D** a **Aplicaciones**. *(Primera vez: clic derecho → Abrir → Abrir).*
- **En Windows (10 / 11):** descarga `-setup.exe`, haz doble clic y sigue *Siguiente → Instalar*. *(Si SmartScreen avisa: Más información → Ejecutar de todas formas).*

Guía completa (Mac, Windows, servidor web y el visor anterior odontos-imagen): **[docs/INSTALACION.md](docs/INSTALACION.md)**.

## Qué incluye
- **Apertura ultrarrápida en Rust:** lee carpetas DICOM (single-frame y multiframe), `.zip`, `.rar` y casos guardados `.o3d` en menos de 1 segundo, ignorando archivos basura de visores antiguos.
- **Implantes 3D reales con Z-buffer:** oclusión real sobre el hueso, roscas helicoidales, pilar, corona, nervio dentario y 4 modos 3D (*Hueso, Rayos X, Translúcido, Brillo máximo*).
- **Cortes sincronizados y personalizables:** Axial, Panorámica, Transversal, Coronal, Sagital y 3D, con intercambio de vistas (`⇄`), pantalla completa (`⤢`), divisores arrastrables y perfiles guardables.
- **Medición de precisión e informes PDF:** regla con mira de precisión (clic-arrastrar o clic-clic), ángulos, áreas, hallazgos, exportación DICOM estándar y modo Claro/Oscuro.
- **Actualizaciones inteligentes y firmadas:** aplica solos los parches menores de estilo y, cuando sale una versión importante, muestra las novedades y pregunta antes de instalar. Solo acepta lo que va firmado por el autor.
- **100% privado:** tus estudios se procesan localmente en tu equipo (Google Drive es totalmente opcional).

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

Todo lo que la app instala o aplica sola va firmado con la clave del actualizador
(gratis, distinta de los certificados de Apple o Microsoft). Sin esa firma, la app
no instala nada.

| Tipo de versión | Ejemplo | Qué hace la app |
|---|---|---|
| Parche | 1.2.0 → 1.2.1 | Si la versión trae `style-override.css` firmado, lo aplica sola, sin preguntar. El resto del parche queda en "Ver cambios". |
| Importante | 1.2 → 1.3, 1 → 2 | Muestra las novedades y pregunta. Si la persona acepta, se descarga, se verifica la firma, se instala y la app se reinicia. |

- El flujo de versiones firma `ui/style-override.css` y lo sube a la versión junto
  con `latest.json`. Para que un parche cambie estilos, edita ese archivo antes de
  etiquetar. Al pasar a la siguiente versión importante, mueve esos estilos a
  `ui/index.html` y deja `style-override.css` vacío.
- La app consulta las *Releases* de este repositorio, por eso tiene que ser público.
- Si una versión se publicó sin firma, la app no falla: avisa que hay versión nueva
  y ofrece el instalador para instalar a mano.

La clave se configura una sola vez; los pasos están en
[docs/INSTALACION.md](docs/INSTALACION.md#5-configurar-la-actualización-automática-una-sola-vez).

### Aportes de otras personas

Ver [CONTRIBUTING.md](CONTRIBUTING.md). En corto: los aportes llegan como
solicitudes de cambios, tú los revisas y fusionas, y solo cuando tú etiquetas una
versión se arma, se firma y llega a las apps instaladas.

### Seguridad y datos de pacientes

- Nunca subas escáneres al repositorio. `.gitignore` ya excluye `*.dcm`, `*.zip`,
  `*.rar`, `*.o3d`, `*.oim`, `*.vdc`; revisa con `git status` antes de cada commit.
- La clave privada del actualizador y cualquier contraseña van como *secretos* de
  GitHub, nunca en archivos del repositorio.
- El servidor web pide usuario y contraseña (`SCAN3D_CLAVE`) y debe ir detrás de
  HTTPS. Ver [docs/INSTALACION.md](docs/INSTALACION.md#3-servidor-web-vps).

## Licencia
MIT — ver [LICENSE](LICENSE).
