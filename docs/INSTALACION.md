# Instalación de Scan 3D y de odontos-imagen

Hay dos repositorios con visores:

| Repositorio | Qué es | Tecnología | Estado |
|---|---|---|---|
| **Odonto3D** (este) | Scan 3D: visor CBCT actual, con 3D, escritorio y web | Rust + Tauri v2 | Activo |
| **odontos-imagen** | odontOS Imagen: visor anterior (2D, panorámica, medidas) | Electron | Anterior, publicado aparte |

Índice:

1. [Scan 3D en Mac](#1-scan-3d-en-mac)
2. [Scan 3D en Windows](#2-scan-3d-en-windows)
3. [Servidor web (VPS)](#3-servidor-web-vps)
4. [odontos-imagen (visor anterior)](#4-odontos-imagen-visor-anterior)
5. [Configurar la actualización automática (una sola vez)](#5-configurar-la-actualización-automática-una-sola-vez)
6. [Evaluación: Mac y Windows, firma y costos](#6-evaluación-mac-y-windows-firma-y-costos)

---

## 1. Scan 3D en Mac

**Requisitos:** macOS 12 (Monterey) o superior. Un solo instalador sirve para Mac
con chip Apple (M1–M4) y Mac con Intel.

1. Entra a la pestaña **Releases** del repositorio Odonto3D y descarga
   `Scan 3D_<versión>_universal.dmg`.
2. Abre el `.dmg` y arrastra **Scan 3D** a **Aplicaciones**.
3. Primera apertura (mientras la app no esté firmada por Apple):
   - Abre la app; macOS dirá que no puede verificar al desarrollador.
   - Ve a **Ajustes del Sistema → Privacidad y seguridad**, baja hasta el aviso de
     Scan 3D y pulsa **Abrir igualmente**. Solo se pide la primera vez.
   - Si dice que la app "está dañada", abre Terminal y ejecuta:
     ```bash
     xattr -cr "/Applications/Scan 3D.app"
     ```
4. Desde ahí, las versiones nuevas se instalan solas cuando aceptes el aviso
   "Hay una versión nueva".

**Opcional:**
- **Informes PDF:** necesitan Google Chrome o Microsoft Edge instalados.
- **Google Drive:** necesita [rclone](https://rclone.org): `brew install rclone`.
  Luego, en la app, menú Drive → *Conectar / Cambiar carpeta*.

## 2. Scan 3D en Windows

**Requisitos:** Windows 10 u 11 de 64 bits (x64).

1. En **Releases** descarga `Scan 3D_<versión>_x64-setup.exe`.
2. Ejecútalo. Mientras no esté firmado, Windows mostrará "Windows protegió su PC":
   pulsa **Más información → Ejecutar de todas formas**.
3. El instalador está en español; si al equipo le falta WebView2 (raro en Windows
   10/11 al día), lo descarga solo.
4. Las versiones nuevas se instalan solas cuando aceptes el aviso; el instalador
   cierra y vuelve a abrir la app.

**Opcional:**
- **Informes PDF:** usan Microsoft Edge, que ya viene en Windows.
- **Google Drive:** `winget install Rclone.Rclone` y luego conectar desde la app.

## 3. Servidor web (VPS)

Permite abrir escáneres desde el navegador sin instalar nada. Los archivos se
procesan en el servidor y quedan en memoria solo mientras se usan (máximo 2 horas
sin uso); no se guardan en disco más allá de la carpeta temporal de cada subida.

**Requisitos:** Linux con Docker, un dominio apuntando al VPS y RAM suficiente:
cada caso abierto ocupa en memoria aproximadamente lo que pesa su volumen
(típicamente 100–500 MB), por `SCAN3D_MAX_CASOS` casos, más el procesamiento.
Con 6 casos, 4 GB de RAM es un mínimo razonable. Disco temporal: hasta 2× el
tamaño de la subida mientras se procesa.

### Instalar

```bash
git clone https://github.com/barreirodaniel98-debug/Odonto3D.git
cd Odonto3D
docker build -t scan3d-web .

docker run -d --name scan3d --restart unless-stopped \
  -p 127.0.0.1:8085:8085 \
  -e SCAN3D_CLAVE='una-clave-larga-y-unica' \
  -e SCAN3D_USUARIO='clinica' \
  scan3d-web
```

- `-p 127.0.0.1:8085:8085` deja el puerto visible solo dentro del VPS; el acceso
  desde afuera entra por HTTPS (siguiente paso).
- Sin `SCAN3D_CLAVE` el servidor **no arranca** si escucha fuera de localhost.

Variables:

| Variable | Por defecto | Uso |
|---|---|---|
| `SCAN3D_CLAVE` | (ninguna) | Contraseña de acceso. Obligatoria en un VPS. Mínimo 10 caracteres. |
| `SCAN3D_USUARIO` | `clinica` | Usuario de acceso. |
| `SCAN3D_MAX_SUBIDA_MB` | `1536` | Tamaño máximo de una subida. |
| `SCAN3D_MAX_CASOS` | `6` | Casos abiertos a la vez. Con el máximo alcanzado, un usuario nuevo recibe "servidor lleno" en vez de cerrarle el caso a otro. |
| `SCAN3D_MAX_PROCESOS` | `2` | Escáneres que se procesan a la vez. |
| `SCAN3D_SIN_CLAVE` | — | `1` para permitir arrancar sin contraseña (no recomendado). |

### HTTPS con Caddy (recomendado, el certificado se renueva solo)

```bash
sudo apt install -y caddy
```

`/etc/caddy/Caddyfile`:

```
visor.tudominio.cl {
    reverse_proxy 127.0.0.1:8085
}
```

```bash
sudo systemctl reload caddy
sudo ufw allow 80,443/tcp    # y cierra el 8085 si estaba abierto
```

Con Nginx, agrega al `server` HTTPS: `client_max_body_size 1600m;` y
`proxy_read_timeout 600s;` (las subidas son grandes y tardan).

### Actualizar el servidor

```bash
cd Odonto3D && git pull
docker build -t scan3d-web .
docker rm -f scan3d
# vuelve a ejecutar el mismo "docker run" de arriba
```

Comprobar: `curl https://visor.tudominio.cl/api/health` responde con la versión.

## 4. odontos-imagen (visor anterior)

Es otro programa (Electron) con su propio repositorio y sus propias versiones.
Scan 3D ya **no** mira sus versiones para actualizarse.

**Usarlo:** en la pestaña *Releases* de odontos-imagen descarga
`odontOS-Imagen-mac.zip` o `odontOS-Imagen-windows.zip`.
- Mac: descomprime y mueve *odontOS Imagen.app* a Aplicaciones. Primera apertura igual
  que en Scan 3D (Privacidad y seguridad → Abrir igualmente, o `xattr -cr`).
  El build de Mac es solo para chip Apple (arm64).
- Windows: descomprime la carpeta y abre `odontOS Imagen.exe` (versión portable, sin
  instalador). En el aviso de SmartScreen: *Más información → Ejecutar de todas formas*.

**Compilarlo** (en un Mac): `npm ci`, luego `./build.sh` (Mac) y `./build-win.sh`
(Windows). Los resultados quedan en el Escritorio.

**Publicar versión:** subir una etiqueta `v*` en ese repositorio; su flujo
`publicar.yml` arma ambos `.zip` y crea la versión.

No tiene actualización automática: si lo vas a seguir usando, conviene migrar a
Scan 3D, que ya la tiene.

## 5. Configurar la actualización automática (una sola vez)

La app solo instala actualizaciones firmadas con tu clave. Se hace una vez, en tu
computador (no en el servidor ni en un chat):

1. En la carpeta del proyecto:
   ```bash
   npx tauri signer generate -w ~/.tauri/odonto3d.key
   ```
   Pide una contraseña. Guarda **el archivo de la clave y la contraseña** en un lugar
   seguro (por ejemplo tu gestor de contraseñas): si se pierden, las apps ya
   instaladas no podrán actualizarse solas y habrá que reinstalarlas una vez.
2. El comando muestra una **clave pública**. Pégala en `src-tauri/tauri.conf.json`,
   en `plugins.updater.pubkey`, en lugar de `PEGAR_AQUI_LA_CLAVE_PUBLICA_DEL_ACTUALIZADOR`.
   La clave pública no es secreta y sí va en el repositorio.
3. En GitHub: repositorio → **Settings → Secrets and variables → Actions → New
   repository secret**, crea:
   - `TAURI_SIGNING_PRIVATE_KEY`: el contenido del archivo `~/.tauri/odonto3d.key`.
   - `TAURI_SIGNING_PRIVATE_KEY_PASSWORD`: la contraseña del paso 1.
4. Publica una versión (ver README). Los usuarios que ya tenían una versión **sin**
   actualizador deben instalar esta una vez a mano; desde ahí, se actualiza sola.
5. Tras publicar, abre `releases/latest/download/latest.json` del repositorio y
   comprueba que tenga `darwin-aarch64`, `darwin-x86_64` y `windows-x86_64`.
6. Con la clave configurada, cada versión también sube `style-override.css` y
   `style-override.css.sig`. En las versiones de parche (por ejemplo 1.2.0 → 1.2.1)
   las apps aplican ese estilo solas, sin preguntar, después de verificar la firma.
   Las versiones importantes (1.2 → 1.3) muestran las novedades y piden permiso.

Requisito: el repositorio debe ser **público** para que las apps puedan leer las
versiones sin iniciar sesión.

## 6. Evaluación: Mac y Windows, firma y costos

**Lo que ya queda resuelto en el flujo de GitHub Actions** (`build-release.yml`):

- Mac: un `.dmg` **universal** (Apple Silicon + Intel), macOS 12+. Antes solo se
  armaba para el tipo de Mac del servidor de GitHub (Apple Silicon).
- Windows: instalador NSIS en español, x64.
- Al subir una etiqueta `vX.Y.Z`, la versión se publica sola en *Releases* con ambos
  instaladores y el `latest.json` del actualizador.

**Lo que falta y cuánto cuesta:**

| Tema | Sin hacer nada | Para quitar el aviso |
|---|---|---|
| Firma Mac (Gatekeeper) | Aviso la primera vez; el usuario debe ir a Privacidad y seguridad | Apple Developer Program: 99 USD al año. Luego crear certificado "Developer ID Application", cargar los 6 secretos `APPLE_*` y descomentarlos en el flujo. La notarización la hace el mismo flujo. |
| Firma Windows (SmartScreen) | Aviso "Windows protegió su PC" hasta que la app gane reputación | Azure Artifact Signing (antes Trusted Signing), pago mensual; exige verificar la empresa. O un certificado de firma de código OV de una autoridad certificadora. Se conecta con `bundle.windows.signCommand`. |
| Actualizaciones firmadas | Avisa y abre la página de descarga | Gratis: clave propia del actualizador (sección 5). |
| Windows ARM | No se arma | Agregar `aarch64-pc-windows-msvc` al flujo si algún cliente lo necesita. |

Recomendación: antes de entregar a clínicas, configurar la clave del actualizador
(gratis) y la firma de Apple (los avisos de macOS asustan más que los de Windows).
La firma de Windows puede esperar mientras sean pocos equipos.
