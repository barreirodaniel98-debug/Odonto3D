<p align="center">
  <img src="docs/icon.png" width="88" alt="Odonto3D">
</p>

<h1 align="center">Odonto3D (Scan 3D) — Visor Dental CBCT en Rust</h1>

<p align="center">
  Visor gratuito y ultrarrápido de tomografías dentales 3D (CBCT) para <strong>Mac y Windows</strong>, diseñado para odontólogos e implantólogos.
</p>

<p align="center">
  <a href="https://icris98.github.io/Odonto3D/"><strong>🌐 Página oficial de descarga (Mac y Windows)</strong></a> ·
  <a href="https://github.com/icris98/Odonto3D/releases/latest"><strong>⬇️ Descargar última versión</strong></a> ·
  <a href="https://icris98.github.io/OdontoRX/"><strong>🦷 Ver OdontoRX (Periapicales)</strong></a>
</p>

<p align="center">
  <img src="docs/preview.png" alt="Captura de Odonto3D con implante 3D real y cortes sincronizados" width="900">
</p>

---

## Descarga rápida (sin saber programar)

👉 **[Entra aquí para descargar Odonto3D en 1 clic](https://icris98.github.io/Odonto3D/)** (detecta automáticamente si usas Mac o Windows).

- **En Mac (macOS):** descarga el archivo `.dmg`, ábrelo y arrastra **Scan 3D** a **Aplicaciones**. *(Primera vez: clic derecho → Abrir → Abrir).*
- **En Windows (10 / 11):** descarga `-setup.exe`, haz doble clic y sigue *Siguiente → Instalar*. *(Si SmartScreen avisa: Más información → Ejecutar de todas formas).*

## Qué incluye
- **Apertura rápida en Rust:** lee carpetas DICOM (single-frame y multiframe), `.zip`, `.rar` y casos guardados `.o3d` en pocos segundos, ignorando archivos basura de visores antiguos.
- **Implantes 3D reales con Z-buffer:** oclusión real sobre el hueso, roscas helicoidales, pilar, corona, nervio dentario y 4 modos 3D (*Hueso, Rayos X, Translúcido, Brillo máximo*).
- **Cortes sincronizados y personalizables:** Axial, Panorámica, Transversal, Coronal, Sagital y 3D, con intercambio de vistas (`⇄`), pantalla completa (`⤢`), divisores arrastrables y perfiles guardables.
- **Medición de precisión e informes PDF:** regla con mira de precisión (clic-arrastrar o clic-clic), ángulos, áreas, hallazgos, exportación DICOM estándar y modo Claro/Oscuro.
- **Actualizaciones inteligentes:** aplica parches menores de estilo automáticamente y pregunta con la lista de novedades cuando sale una versión importante.
- **100% privado:** tus estudios se procesan localmente en tu equipo (Google Drive es totalmente opcional).

---

## Para desarrolladores (compilar desde código fuente)

Requisitos: [Rust](https://rustup.rs/) y Node.js 20+.

```bash
npm install
cargo test --workspace
npx tauri build
# Versión servidor web (para VPS):
cargo build --release -p scan3d-web
```

**Servidor web con clave.** `scan3d-web` pide una clave antes de dejar subir, ver o descargar escáneres, y cada navegador ve solo los casos que subió.

- En tu propio equipo (sin variables): escucha solo en `127.0.0.1` e imprime un enlace de entrada con una clave nueva en cada arranque.
- Abierto a la red o en un VPS: `HOST=0.0.0.0 SCAN3D_CLAVE='una-clave-de-12-o-mas' scan3d-web`. Sin `SCAN3D_CLAVE` no arranca.
- Ponlo detrás de https (por ejemplo Caddy o Nginx) y agrega `SCAN3D_HTTPS=1`; sin https la clave y los escáneres viajan sin cifrar.

## Actualizaciones firmadas (para el autor)

Scan 3D solo instala una versión nueva, o aplica un parche de estilo, si viene firmado con tu clave. Los pasos completos, con los comandos para Mac, están en [ACTUALIZACIONES_FIRMADAS.md](ACTUALIZACIONES_FIRMADAS.md). En resumen:

1. En tu computador: `pip install cryptography` y luego `python scripts/firma.py generar` (puedes usar la misma clave que en OdontoRX).
2. Copia la clave **pública** en `FIRMA_PUBLICA` dentro de `src-tauri/src/main.rs` y haz commit.
3. Guarda la clave **privada** como secreto `ODONTO3D_FIRMA_PRIVADA` en GitHub (Settings → Secrets and variables → Actions) y en un lugar seguro. Nunca la subas al repositorio.

Desde entonces, cada release publica junto al instalador y al `style-override.css` su `.sig`. La app descarga el instalador, comprueba la firma y recién ahí lo abre; si la firma falta o no coincide, no instala nada.

## Licencia
Copyright (C) 2026 icris98 — GNU GPLv3 (ver [LICENSE](LICENSE)).
