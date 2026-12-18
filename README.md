# jineterr

**Español** · [English](README.en.md)

Servidor IPTV autoalojado, escrito en Rust, con interfaz web. Reúne tus listas M3U y tus guías XMLTV, y sirve los canales a Plex, Jellyfin, Emby, VLC, TiviMate o el navegador. Su especialidad son los canales **DASH con cifrado ClearKey** (`#KODIPROP`), que descifra él mismo.

Un solo binario (~16 MB) más ffmpeg, con los datos en SQLite. Sus límites están en «Qué no hace».

La interfaz está en español y en inglés: se elige sola según el navegador y se cambia en Ajustes → Mi cuenta o en la pantalla de acceso. Los mensajes de error que envía el servidor están en español en ambos idiomas.

## Qué hace

**Listas y canales**
- **Listas M3U**: varias cuentas (URL o texto pegado) con refresco automático por horas. Lee `#KODIPROP`, `tvg-id`, `tvg-chno`, logo y grupo. Al refrescar conserva tus ediciones.
- **Proveedores Xtream como entrada**: escribes servidor, usuario y contraseña, y Jineterr prepara la lista y la guía.
- **Canales**: renombrar, grupo, número, logo, activar o desactivar, reordenar, ID de EPG manual y edición en bloque.
- **Grupos**: activar o desactivar grupos enteros (la regla se recuerda para futuras importaciones) y numeración por rangos (por ejemplo, Cine desde el 100).
- **Reglas de importación** por cuenta: desactivar, cambiar de grupo o descartar los canales nuevos según su nombre o su grupo.
- **Varias fuentes por canal**: añade URL alternativas a mano o fusiona duplicados por nombre (🔀). Si la principal falla, el proxy prueba la siguiente y aparta la caída 90 s.

**Reproducción**
- **Proxy compartido**: todos los canales pasan por Jineterr, con o sin ClearKey. Hay un solo ffmpeg por canal y formato aunque lo vean varios clientes; se cierra 8 s después del último. Si el origen deja de dar datos 30 s, la sesión se recrea sola.
- **ClearKey**: baja los segmentos DASH, los descifra en Rust y los pasa a ffmpeg ya en claro para entregar MPEG-TS (`/stream/N`) o MP4 para el navegador (`/play/N`).
  - Esquemas `cenc` (AES-CTR), `cbcs` (AES-CBC con patrón e IV constante) y `cbc1`, comprobados contra fragmentos de Shaka Packager y, `cenc`, con canales reales.
  - Con varias claves, cada pista usa la de su KID; si falta la de un KID, el canal no arranca y el error lo nombra.
  - Acepta las claves en sus formas habituales, una o varias: `KID:KEY,KID:KEY`, `{KID:KEY}`, `{"KID":"KEY"}`, JSON de inputstream.adaptive en hexadecimal o base64url, y `drm_legacy`/`drm` de Kodi 21.
- **Perfiles de stream** por canal: copiar tal cual, recodificar solo el audio a AAC o recodificar todo.
- **Timeshift** (opcional, `--timeshift-minutes N`): volver atrás en un canal; solo hay lo emitido desde que alguien lo abrió.
- **Catch-up** (si tu lista trae `catchup-source`): ver programas ya emitidos desde la guía, con saltos de ±1/±10 min y deslizador. Lo sirve el operador; no se guarda nada en tu equipo, salvo que pulses «Descargar»: entonces el programa pasado se baja a Grabaciones como una grabación más.
- **Reproductor en el panel**: el botón «Ampliar» lo extiende a toda la pestaña del navegador sin perder los controles (Esc para volver).

**Guía y grabaciones**
- **EPG (XMLTV)**: varias fuentes (`.xml` o `.xml.gz`), refresco automático, «ahora/luego», guía de 24 h por canal y emparejado automático de canales. Los programas ya emitidos se conservan 7 días, para poder elegirlos en el catch-up.
- **Grabaciones**: programadas desde la guía o con «Grabar ahora». Usan el proxy compartido y se guardan en MKV (o en TS, a elegir en los ajustes del DVR). Descarga con Range y reproducción en el navegador.
- **DVR**: reglas que graban solas los programas cuyo título coincide, márgenes antes y después, y retención por días o por número de grabaciones.

**Salidas**
- `/playlist.m3u` (filtro `?group=A,B`) y `/xmltv.xml`. La lista anuncia el catch-up de los canales que lo tienen, así que Kodi (IPTV Simple), TiviMate y similares ofrecen los programas pasados desde su guía; con `/xmltv.xml?past=7` la guía trae también los últimos 7 días.
- **Plex, Jellyfin y Emby (HDHomeRun)**: descubrimiento automático por UDP 65001 y por SSDP/UPnP, o dirección manual `IP:puerto`. Desactivado por defecto; se activa en Ajustes → Plex / HDHomeRun porque funciona **sin login**, como un sintonizador real. Los streams usan un token propio que solo vale para ver canales, no para la API.
- **Xtream Codes** (solo TV en directo) para TiviMate, IPTV Smarters y similares, con el usuario y la contraseña de Jineterr. Apagado por defecto.

**Administración**
- **Usuarios**: el primer arranque crea el administrador; los usuarios normales solo ven y reproducen. Cada uno puede tener límite de streams simultáneos, fecha de caducidad y grupos visibles. Contraseñas con argon2id, sesiones por cookie y token personal para las URL de los reproductores.
- **Límites**: de streams en total, por usuario y por cuenta de proveedor (más un User-Agent propio por cuenta).
- **Estadísticas**: quién está viendo qué ahora mismo (usuario, equipo, IP y reproductor; el contador de streams de arriba lo abre), historial y canales más vistos. A cada equipo se le puede poner nombre.
- **Webhooks**: avisos a Home Assistant, ntfy, n8n y similares (inicio y fin de reproducción, grabaciones, refrescos, cambio de fuente, versión nueva, accesos fallidos), con firma HMAC opcional.
- **Copias de seguridad**: manual, automática cada 24 h (las 10 últimas), descarga y restauración.
- **Actualización** desde el panel.

La API HTTP completa está en [docs/API.md](docs/API.md).

## Docker Compose

El repositorio trae un [`docker-compose.yml`](docker-compose.yml) listo (red de host, `./data` como volumen, `--hdhr-port 80`, healthcheck):

    git clone https://github.com/juanlusoft/jineterr.git && cd jineterr
    docker compose pull && docker compose up -d     # baja ghcr.io/juanlusoft/jineterr:latest

La imagen está publicada en GHCR para `linux/amd64` y `linux/arm64` (Raspberry Pi 4/5, servidores ARM); Docker elige la tuya.
Para compilarla tú desde el código: `docker compose up -d --build`.

Sin acceso a GHCR, descarga la imagen `linux/amd64` de [Releases](../../releases), cárgala y arranca sin `--build`:

    docker load -i jineterr-docker.tar.gz
    docker compose up -d

Abre `http://servidor:9192` y crea el administrador.

| Puerto | Para qué | Cuándo |
|---|---|---|
| 9192/tcp | Panel web, API y streams | Siempre |
| 80/tcp | Solo las rutas HDHomeRun (lo que Plex prueba tras descubrirlo) | Con `--hdhr-port 80` |
| 65001/udp | Descubrimiento HDHomeRun | Con el sintonizador activado en el panel |
| 1900/udp | Descubrimiento SSDP | Con el sintonizador activado en el panel |

Los datos quedan en `./data`: `jineterr.db` (canales, cuentas, usuarios, guía, ajustes y claves), `backups/`, `recordings/` y `timeshift/`.
Contiene credenciales y claves: no la subas a ningún repositorio.

| Opción | Por defecto | Descripción |
|---|---|---|
| `--port N` | `9192` | Puerto del panel |
| `--data RUTA` | `.` (`/data` en la imagen) | Carpeta de datos |
| `--hdhr-port N` | desactivado | Puerto extra con solo las rutas HDHomeRun |
| `--timeshift-minutes N` | desactivado | Minutos de búfer para ver con retraso |
| `JINETERR_NATIVE_CENC=0` (variable) | descifrado propio | Fuerza que descifre ffmpeg |

## Docker a mano

La imagen sale de GHCR (`linux/amd64` y `linux/arm64`). Para actualizar: `docker pull ghcr.io/juanlusoft/jineterr:latest`,
`docker rm -f jineterr` y vuelves a lanzar el `docker run`.

Para que Plex lo descubra solo hace falta red de host (el broadcast UDP no entra en la red puente de Docker) y, opcionalmente, el puerto 80
que Plex prueba tras descubrir el dispositivo:

    docker run -d --name jineterr --init --restart unless-stopped --network host -v jineterr-data:/data ghcr.io/juanlusoft/jineterr:latest \
        --port 9192 --data /data --hdhr-port 80

Sin eso sigue funcionando todo, pero hay que añadir el sintonizador a mano en Plex con `IP:9192`.

Con red puente normal:

    docker run -d -p 9192:9192 -v jineterr-data:/data ghcr.io/juanlusoft/jineterr:latest
    # con timeshift de 30 min:
    docker run -d -p 9192:9192 -v jineterr-data:/data ghcr.io/juanlusoft/jineterr:latest --port 9192 --data /data --timeshift-minutes 30
    # compilando tú: docker build -t jineterr .  y usa `jineterr` en lugar de la imagen de GHCR

## Sin Docker (necesita ffmpeg)

    cargo run --release -- --port 9192 --data ./data [--timeshift-minutes 30]
    jineterr ts "http://host/canal.mpd#clearkey=KID:KEY" > salida.ts   # modo perfil de stream

Solo funciona en Linux y otros Unix. En [Releases](../../releases) hay binarios para Linux x86-64 y arm64.

## Actualizar

En **Ajustes → Actualización** (solo administradores) Jineterr consulta la última versión publicada en este repositorio y, si hay
una nueva, el botón «Actualizar» la instala: descarga el binario de la release, comprueba su suma SHA-256 y que arranca, guarda
antes una copia de seguridad, lo pone en el lugar del actual y se reinicia solo. Los streams en curso se cortan unos segundos.

- Hay binario publicado para Linux x86-64 y arm64. En otras plataformas el panel avisa de la versión nueva pero hay que compilarla.
- En Docker el binario nuevo vive dentro del contenedor: si lo recreas (`docker compose up --force-recreate`, `down`/`up`)
  vuelve la versión de la imagen. Para dejarlo fijo, actualiza la imagen: `docker compose pull && docker compose up -d`
  (o, si compilas tú, `git pull && docker compose up -d --build`).
- Necesita salida a `api.github.com` y `github.com`. No se comprueba ni se instala nada sin que lo pidas.

## Migrar desde Dispatcharr

Dispatcharr publica su lista y su guía en formatos estándar. Añade en Jineterr una cuenta con
`http://dispatcharr:9191/output/m3u` y una fuente EPG con `http://dispatcharr:9191/output/epg` (se leen los números `tvg-chno`).
Para canales ClearKey usa tu lista original con los `#KODIPROP`. No hay importador directo de su base de datos.

## Seguridad

- La sesión usa cookie `HttpOnly; SameSite=Strict`. El servidor habla HTTP: detrás de un proxy o túnel con TLS, reenvía
  `X-Forwarded-Proto` y `X-Forwarded-Host` y la cookie llevará `Secure` y las URL de lista y HDHomeRun saldrán con tu dominio https.
- Cambia tu contraseña en Ajustes → Mi cuenta (mínimo 6 caracteres).
- El token personal va en las URL de la lista y de los streams (`?token=`): quien tenga la URL puede ver tus canales. Se regenera en Ajustes → Mi cuenta.
- Máximo 10 intentos de acceso fallidos por usuario y dirección IP cada 5 min.
- Las URL de las listas y de las guías (que suelen llevar las credenciales del operador) solo las ven los administradores.
- Con «Plex / HDHomeRun» activado, cualquiera de tu red ve los canales sin contraseña. Apágalo antes de exponer el puerto fuera de casa.
- Si activas «Redirigir al origen los canales sin ClearKey» (Ajustes → Límites), quien los ve recibe la URL original de la lista
  (con las credenciales del operador, si las lleva).
- Xtream Codes viene apagado: ese protocolo pone la contraseña del usuario en la URL de cada canal. Si lo activas fuera de tu red, que sea detrás de HTTPS.
- El contenedor corre como root (lo necesita para abrir el puerto 80).

Jineterr no incluye canales, listas ni claves. Úsalo solo con contenido al que tengas derecho de acceso.

## Qué no hace

- Películas y series (VOD) de Xtream: solo TV en directo.
- Plugins; en su lugar hay webhooks.
- DRM que no sea ClearKey (Widevine, PlayReady), ni el esquema `cens` (tampoco ffmpeg lo descifra bien).
- Windows: solo Linux y otros Unix.

## Si Plex no lo encuentra

`docker logs jineterr | grep -E "hdhr|ssdp"` muestra cada búsqueda SSDP y cada petición de HDHomeRun con la IP de quien la hace. Si no aparece
nada cuando Plex busca, el tráfico multicast/UDP no llega al servidor (red puente de Docker sin `--network host`, VLAN distinta o cortafuegos).
También aparece cada descarga de la guía (`GET /xmltv.xml`).

**Canales desordenados o sin emparejar en Plex.** La guía que recibe Plex identifica cada canal por su número, el mismo que en el
sintonizador, y Plex los empareja y ordena por él. Si vienes de la v1.3.1 o anterior (donde el identificador era un nombre), refresca
la guía en Plex y rehaz el emparejado: «Volver a escanear» en la ventana de concordancia de canales o, si no basta, elimina el DVR y vuelve a añadirlo.

## Rendimiento

**Capacidad.** Prueba con 12 núcleos y un stream de prueba de poco bitrate: 30 espectadores en un canal → 2 ffmpeg (uno por formato,
TS para VLC/Plex y MP4 para el navegador); 20 canales distintos a la vez → 20 ffmpeg, ~55 MB de RAM cada uno y ~7 % de CPU en
total; 60 espectadores en 20 canales → todos reciben datos. No hay límite fijo en el código: lo marcan la RAM (unos 55 MB
por canal y formato en uso), el ancho de banda de salida y el límite de streams simultáneos que tenga tu operador.
El catch-up, la reproducción de grabaciones y el timeshift en navegador usan un ffmpeg por espectador (no se comparten).

**Estabilidad en directo real.** Canal de deporte de una lista real, 720p50 a 5,24 Mbps (el máximo de esa lista), 2 pruebas de 10 min:
- Vídeo y audio **sin huecos, repetidos ni saltos**: 30.401 fotogramas a exactamente 20 ms, 0 segmentos perdidos, 0 errores del origen.
- Descarga de segmentos: media 48 ms, máxima 163 ms. Servidor: ~3 % de CPU y ~44 MB de RAM.
- El CDN entrega a veces dos segmentos juntos (esperas de ~4,4 s en vez de 2 s, unas 26 veces en 10 min). Como el stream
  arranca ~10 s por detrás del directo (la ventana del operador), el reproductor siempre llevó ≥5 s de colchón: sin microcortes
  con cualquier reproductor normal. Contrapartida: se ve con 7–10 s de retraso respecto a la emisión.
- Diagnóstico en directo: `GET /api/sessions` (segmentos, errores, segmentos perdidos, mayor espera, tiempos de descarga).

**Memoria.** El descifrado CENC de ffmpeg (probado hasta la versión 9) acumula memoria sin límite en directos largos
(~2 MB/min a 50 fps). Jineterr descifra por su cuenta, así que ffmpeg recibe vídeo en claro y su memoria se queda plana
(~56 MB por canal en uso). `GET /api/sessions` indica `native_cenc` y `decrypt_errors`. El descifrado propio se validó
paquete a paquete contra el original en claro (20 min, 116.000 paquetes) y contra el descifrado de ffmpeg sobre
segmentos reales de 5 canales (vídeo y audio); `cargo test` incluye ejemplos reales.

## Desarrollo

`cargo test --locked`. Cada push pasa los tests en GitHub Actions. Las normas para contribuir están en [AGENTS.md](AGENTS.md).
Para probar de extremo a extremo hay scripts en `scripts/`: `make_test_stream.sh` (DASH cifrado de prueba, requiere Docker)
y `live_server.py` (lo sirve a ritmo de directo).

Publicar una versión: sube la versión en `Cargo.toml` y empuja la etiqueta `vX.Y.Z`; el flujo `Release` adjunta los binarios
(x86-64 y arm64), sus `.sha256` y la imagen Docker, y publica la imagen multi-arquitectura en GHCR.
