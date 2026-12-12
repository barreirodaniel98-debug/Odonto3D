# Pasos para activar las actualizaciones firmadas de OdontoRX y Odonto3D

Para hacer en tu Mac, de una vez. Toma unos minutos. Al final, OdontoRX 1.3.0 y Odonto3D 1.5.0 quedan publicadas y firmadas con tu clave.

Una sola clave sirve para las dos apps. Cada app firma con su propia etiqueta, así que una firma de OdontoRX no vale para Odonto3D ni al revés.

## 1. Tener las dos carpetas al día

Abre la app Terminal. Si ya tienes los repos clonados en otra carpeta, cambia `~/OdontoRX` y `~/Odonto3D` por esa ruta en todos los pasos.

Si no los tienes en tu Mac:

```
cd ~ && git clone https://github.com/icris98/OdontoRX.git && git clone https://github.com/icris98/Odonto3D.git
```

Si ya los tienes, tráete los últimos cambios:

```
cd ~/OdontoRX && git checkout main && git pull
cd ~/Odonto3D && git checkout main && git pull
```

## 2. Preparar la herramienta de firma

Crea un entorno aparte con la librería de firma, para no tocar el Python del sistema:

```
python3 -m venv ~/odonto-firma && ~/odonto-firma/bin/pip install cryptography
```

Si macOS te pide instalar las herramientas de desarrollo, acepta y vuelve a ejecutar el comando.

## 3. Generar la clave

```
cd ~/OdontoRX && ~/odonto-firma/bin/python visor/firma.py generar
```

Sale en pantalla una clave **PÚBLICA** y una clave **PRIVADA**. Cada una es una línea de 44 caracteres que termina en `=`.

## 4. Guardar la clave privada en un lugar seguro, ahora mismo

Copia la línea de la clave **privada** y guárdala en tu gestor de contraseñas (la app Contraseñas del Mac, 1Password o el que uses), en una entrada llamada por ejemplo «Clave de firma Odonto».

- Con ella cualquiera podría publicar una actualización que tus apps aceptarían como tuya. No la mandes por correo ni chat, no la pegues en ningún archivo del repo y no la subas a GitHub salvo como secreto (paso 6).
- Si la pierdes, no hay forma de recuperarla: tendrías que generar otra, y tus usuarios tendrían que bajar a mano la versión siguiente una vez.

## 5. Poner la clave pública en las dos apps

En la primera línea, reemplaza `PEGA_AQUI` por tu clave **pública** (dentro de las comillas simples). Luego copia y pega el bloque completo:

```
PUB='PEGA_AQUI'
cd ~/OdontoRX && sed -i '' "s|^FIRMA_PUBLICA = ''|FIRMA_PUBLICA = '$PUB'|" visor/app.py && grep -n "^FIRMA_PUBLICA" visor/app.py
cd ~/Odonto3D && sed -i '' "s|^const FIRMA_PUBLICA: &str = \"\";|const FIRMA_PUBLICA: \&str = \"$PUB\";|" src-tauri/src/main.rs && grep -n "const FIRMA_PUBLICA" src-tauri/src/main.rs
```

Cada `grep` debe mostrar una línea con tu clave pública entre comillas. Si alguna sale vacía, no sigas.

La clave pública no es secreta: está bien que quede en el código.

## 6. Guardar la clave privada como secreto en GitHub

Hazlo en los dos repos, en el navegador:

1. Abre https://github.com/icris98/OdontoRX/settings/secrets/actions y pulsa **New repository secret**.
2. En **Name** escribe `ODONTORX_FIRMA_PRIVADA`. En **Secret** pega tu clave **privada**. Pulsa **Add secret**.
3. Abre https://github.com/icris98/Odonto3D/settings/secrets/actions y pulsa **New repository secret**.
4. En **Name** escribe `ODONTO3D_FIRMA_PRIVADA`. En **Secret** pega la misma clave **privada**. Pulsa **Add secret**.

GitHub guarda los secretos cifrados y nadie puede volver a leerlos, ni tú. Solo los usan las compilaciones para firmar.

## 7. Subir el cambio a main

```
cd ~/OdontoRX && git commit -am "Activa actualizaciones firmadas" && git push
cd ~/Odonto3D && git commit -am "Activa actualizaciones firmadas" && git push
```

## 8. Publicar las versiones

```
cd ~/OdontoRX && git tag v1.3.0 && git push origin v1.3.0
cd ~/Odonto3D && git tag v1.5.0 && git push origin v1.5.0
```

Esto arranca la compilación para Mac y Windows y publica cada versión. Tarda varios minutos.

## 9. Comprobar que salieron firmadas

1. En https://github.com/icris98/OdontoRX/actions abre la ejecución de **v1.3.0** y espera a que quede en verde. Haz lo mismo en https://github.com/icris98/Odonto3D/actions con **v1.5.0**.
2. Dentro de cada ejecución, revisa que no aparezca el aviso amarillo «Falta el secreto … la release sale sin firma». Si aparece, el secreto del paso 6 quedó mal escrito.
3. En la página de la versión (pestaña **Releases**), cada instalador debe tener al lado un archivo con el mismo nombre terminado en `.sig`. En Odonto3D también deben estar `style-override.css` y `style-override.css.sig`.

## 10. Limpiar

Borra la pantalla de la Terminal con **⌘K** para que la clave privada no quede a la vista. Si quieres, borra también la herramienta del paso 2:

```
rm -rf ~/odonto-firma
```

## Qué cambia para tus usuarios

- Quien tenga OdontoRX 1.2.0 u Odonto3D 1.4.1 verá el aviso de la versión nueva y la bajará desde el navegador, como hasta ahora.
- Desde la 1.3.0 y la 1.5.0, el botón «Actualizar ahora» descarga la siguiente versión, comprueba que la firmaste tú y recién ahí abre el instalador. Si la firma falta o no coincide, no instala nada.
- Los parches de estilo solo se aplican si vienen firmados.

## Si la clave se filtra o se pierde

Genera una nueva (pasos 3 a 7), reemplaza los dos secretos en GitHub y publica una versión nueva. Tus usuarios tendrán que bajar esa versión a mano una vez, porque sus apps todavía confían en la clave anterior.
