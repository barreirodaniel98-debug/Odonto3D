FROM rust:1.89-slim-bookworm AS builder
WORKDIR /app
RUN apt-get update && apt-get install -y g++ pkg-config && rm -rf /var/lib/apt/lists/*
COPY Cargo.toml Cargo.lock ./
COPY crates ./crates
COPY ui ./ui
# Excluir src-tauri del build de servidor Linux
RUN sed -i 's/, "src-tauri"//' Cargo.toml && cargo build --release -p scan3d-web

FROM debian:bookworm-slim
RUN apt-get update && apt-get install -y ca-certificates libstdc++6 && rm -rf /var/lib/apt/lists/*
COPY --from=builder /app/target/release/scan3d-web /usr/local/bin/scan3d-web
ENV HOST=0.0.0.0
ENV PORT=8085
# Obligatorio al arrancar (si no, el servidor se niega a iniciar sin contraseña):
#   docker run -e SCAN3D_CLAVE='una-clave-larga' -p 127.0.0.1:8085:8085 scan3d-web
# Opcionales: SCAN3D_USUARIO, SCAN3D_MAX_SUBIDA_MB, SCAN3D_MAX_CASOS, SCAN3D_MAX_PROCESOS.
EXPOSE 8085
CMD ["scan3d-web"]
