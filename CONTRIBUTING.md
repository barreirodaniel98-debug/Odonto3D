# Cómo aportar a Odonto3D

Gracias por querer mejorar Odonto3D. El código es público, pero lo que llega a las
apps instaladas en las clínicas pasa siempre por el autor del proyecto.

## Si quieres aportar

1. Haz un *fork* del repositorio (botón **Fork** en GitHub).
2. Crea una rama, haz tus cambios y pruébalos:
   ```bash
   npm ci
   npm run dev                 # app de escritorio
   cargo test --workspace      # pruebas
   ```
3. Abre una **solicitud de cambios** (*Pull request*) hacia `main` explicando qué
   cambia y cómo lo probaste.
4. Nunca subas escáneres, datos de pacientes, claves ni contraseñas.

## Qué pasa después (para el autor)

1. Revisas la solicitud de cambios. Puedes pedir ajustes o fusionarla con
   **Merge pull request**. Solo tú, y quien agregues como colaborador, puede
   escribir en `main`.
2. Fusionar **no** actualiza las apps instaladas. Solo cuando tú subes el número de
   versión y creas una etiqueta `vX.Y.Z`, GitHub Actions arma los instaladores y los
   firma con tu clave del actualizador (el secreto `TAURI_SIGNING_PRIVATE_KEY`).
3. Las apps solo aceptan lo que va firmado con esa clave. Un cambio que alguien
   suba a otra rama, a un *fork* o a una solicitud de cambios sin fusionar nunca
   llega a las apps.

Los secretos del repositorio no se comparten con las solicitudes de cambios que
vienen de un *fork*, así que nadie de fuera puede firmar una versión.
