FROM rust:1.86-slim-bookworm AS builder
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
# Abierto a la red: exige una clave. Arranca con  docker run -e SCAN3D_CLAVE='una-clave-larga' -p 8085:8085 ...
# Detras de un proxy https, agrega -e SCAN3D_HTTPS=1 para que la cookie de sesion solo viaje cifrada.
ENV HOST=0.0.0.0
ENV PORT=8085
EXPOSE 8085
CMD ["scan3d-web"]
