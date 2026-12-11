# Scan 3D — Visor Dental CBCT (Mac y Windows)

Visor gratuito y rápido de tomografías dentales 3D (CBCT) escrito en **Rust**, diseñado para odontólogos e implantólogos con una curva de aprendizaje mínima.

- **Abre al instante** carpetas DICOM, archivos `.zip`, `.rar` y casos guardados `.o3d`.
- **Planificación de implantes 3D reales** con oclusión ósea (Z-buffer), medidas de hueso, nervio dentario y estilos 3D (*Hueso, Rayos X, Translúcido, Brillo máximo*).
- **Cortes sincronizados** (Axial, Panorámica, Transversal, Coronal, Sagital y Vista 3D) con perfiles personalizables, vista ampliada y divisores arrastrables.
- **Informes PDF A4** listos para el paciente o laboratorio, exportación DICOM estándar y modo Claro/Oscuro.

---

## Descargar e instalar (sin conocimientos técnicos)

Entra a la última versión publicada en **[Releases de Odonto3D](https://github.com/barreirodaniel98-debug/Odonto3D/releases/latest)** y elige tu sistema:

### En Mac (macOS)
1. Descarga el archivo **`.dmg`** (ej. `Scan 3D_1.2.0_aarch64.dmg`).
2. Ábrelo y arrastra **Scan 3D** a la carpeta **Aplicaciones**.
3. Si macOS muestra un aviso de desarrollador no verificado la primera vez: haz **clic derecho → Abrir → Abrir**.

### En Windows (Windows 10 / 11)
1. Descarga el archivo **`-setup.exe`** (ej. `Scan 3D_1.2.0_x64-setup.exe`).
2. Haz doble clic y sigue el asistente (*Siguiente → Instalar*).
3. Si Windows SmartScreen pregunta, pulsa **Más información → Ejecutar de todas formas**.

---

## Cómo usar (guía de 4 pasos)
1. **Abrir:** arrastra tu carpeta DICOM, `.zip`, `.rar` o caso `.o3d` sobre la ventana.
2. **Navegar:** usa la rueda del ratón para cambiar de corte, `⌘/Ctrl + rueda` para zoom y **clic derecho + arrastrar** para mover la imagen.
3. **Medir e implantes:** usa **Regla** (clic y arrastra o dos clics) y **Implante** (clic sobre el hueso; arrastra para mover o usa los puntos azul/blanco para inclinar).
4. **Guardar e imprimir:** guarda como `.o3d` para abrir al instante la próxima vez o genera tu PDF desde **Informe**.

---

## Para desarrolladores (compilar desde código fuente)

Requisitos: [Rust](https://rustup.rs/) y Node.js 20+.

```bash
npm install
# Ejecutar pruebas del motor Rust
cargo test --workspace
# Compilar aplicación de escritorio (.app / .dmg / .exe)
npx tauri build
# Compilar versión servidor web (para VPS)
cargo build --release -p scan3d-web
```

### Publicar una nueva versión automática (Mac + Windows)
Al crear y subir un tag `vX.Y.Z` (por ejemplo `git tag v1.2.0 && git push origin v1.2.0`), GitHub Actions compila automáticamente los instaladores `.dmg` y `.exe` y los publica en **Releases**.

## Licencia
MIT — ver [LICENSE](LICENSE).
