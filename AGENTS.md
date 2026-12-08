# Guía para agentes

Instrucciones para cualquier agente que trabaje en este repositorio (compilar, probar o implementar fases del plan).

## Qué es

Jineterr es un servidor IPTV autoalojado: un solo binario en Rust (edición 2024) más ffmpeg, con los datos en SQLite.

- Código: `src/` (axum 0.8, tokio, rusqlite con SQLite incluido, reqwest con rustls).
- Interfaz: un único archivo, `static/index.html` (JavaScript sin framework), embebido en el binario.
- Solo Unix (usa `mkfifo` y señales de Unix): no compila en Windows.
- Plan de trabajo y estado de cada fase: [PLAN.md](PLAN.md). API HTTP: [docs/API.md](docs/API.md).

## Compilar y probar

Hace falta Rust estable y, para la prueba de integración de la ruta directa, `ffmpeg` en el PATH (sin él esa prueba se salta).

```sh
cargo test --locked -- --show-output
cargo build --release --locked
```

Con Docker, sin instalar nada en el equipo:

```sh
docker run --rm -v "$PWD":/src -w /src rust:1 sh -c \
  "apt-get update -qq && apt-get install -y -qq cmake clang ffmpeg >/dev/null && cargo test --locked -- --show-output"
```

La imagen final se construye con `docker build -t jineterr .` (Alpine, binario musl estático).

Una prueba de humo del binario: arrancarlo con `--port 9192 --data /tmp/jineterr-data` y pedir `GET /api/status`.

## Normas

- Cada fase va en su rama (`feat/...`) a partir de `main`. No se empuja a `main` ni se crean etiquetas: la fusión y las versiones las hace quien revisa.
- Solo se fusiona con `cargo test --locked` en verde. La CI (`.github/workflows/ci.yml`) lo ejecuta en cada rama.
- Si se añade o actualiza una dependencia, `Cargo.lock` va en el mismo commit.
- Comentarios y textos de cara al usuario, en español, con el estilo del código existente.
- Archivos en UTF-8 con saltos de línea LF. Antes de hacer commit, comprobar que no hay texto mal codificado (`grep -rn "Ã" src static`).
- En `static/index.html`, todo valor interpolado pasa por `esc()`; las acciones siguen el mapa `A={}` y `data-act`.
- Todo texto visible de `static/index.html` va por `t()` (HTML; escapa las variables), `tx()` (texto plano: `textContent`, toasts, `ask()`) o `ta()` (atributos), con la clave en las dos tablas `es` y `en`; en HTML estático, `data-i18n*`. No se concatenan frases sueltas.
- Cambios de esquema: en `db.rs::migrate` (`CREATE TABLE IF NOT EXISTS` o `ADD COLUMN` comprobando `pragma_table_info`), para que las bases de datos antiguas y las copias restauradas se actualicen solas.
- Ediciones localizadas: sin reformatear ni mover código ajeno al cambio.
- Nada de secretos, listas M3U reales ni claves en el repositorio: es público.

## Qué entregar

Al terminar una tarea, dejar en la rama (y en el mensaje del commit o en la descripción del PR):

- qué se cambió, por archivo;
- el resultado de los tests (número de pruebas y si la de integración con ffmpeg se ejecutó o se saltó);
- qué quedó sin probar con un stream real;
- cualquier desviación respecto a lo pedido.

## Verificación pendiente con streams reales

Hasta ahora todo se ha comprobado con pruebas unitarias y un flujo sintético. Queda por probar en un servidor en marcha:

- canales sin ClearKey a través del proxy (HLS y MPEG-TS por HTTP), con failover entre fuentes;
- perfiles de stream `audio` y `transcode`;
- límite de conexiones por cuenta;
- el botón de actualización (descarga, sustitución del binario y reinicio);
- la imagen `ghcr.io/juanlusoft/jineterr:latest` en arm64.
