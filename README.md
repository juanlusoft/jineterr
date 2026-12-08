# jineterr

Servidor IPTV en Rust centrado en canales **DASH con cifrado ClearKey** (`#KODIPROP`), con interfaz web.
Un solo binario (~14 MB) + ffmpeg, con los datos en SQLite. Sus límites están en «Qué no hace».
La interfaz está en español y en inglés (se elige sola según el navegador, y se cambia en Ajustes → Mi cuenta o en la pantalla de acceso); los mensajes de error que envía el servidor siguen en español en ambos idiomas.

## Qué hace
- **Listas M3U** (claves ClearKey en cualquiera de sus formas habituales, una o varias: `KID:KEY,KID:KEY`, `{KID:KEY}`, `{"KID":"KEY"}`, JSON de inputstream.adaptive en hexadecimal o base64url, `drm_legacy`/`drm` de Kodi 21; `license_type` `clearkey` u `org.w3.clearkey`): varias cuentas (URL o texto pegado), refresco automático por horas, lee `#KODIPROP` (clave ClearKey),
  `tvg-id`, `tvg-chno`, logo y grupo. Al refrescar conserva tus ediciones.
- **Canales**: renombrar, grupo, número, logo, activar/desactivar, reordenar, ID de EPG manual.
- **ClearKey**: baja los segmentos DASH, los descifra en Rust y los pasa a ffmpeg ya en claro para entregar MPEG-TS (`/stream/N`) o MP4 para el navegador (`/play/N`).
  Esquemas `cenc` (AES-CTR), `cbcs` (AES-CBC con patrón e IV constante) y `cbc1`. Con varias claves, cada pista usa la de su KID
  (`tenc` del init o `default_KID` del MPD; también los grupos `seig` de cada fragmento); si falta la de un KID, el canal no arranca y el error lo nombra.
  `cbcs`, `cbc1` y las varias claves están comprobados con fragmentos sintéticos y los vectores NIST de AES, aún no con un proveedor real.
  `cenc`, `cbcs` y `cbc1` están comprobados contra fragmentos de Shaka Packager y con canales reales (`cenc`). `JINETERR_NATIVE_CENC=0` hace que descifre ffmpeg con la clave del KID de cada pista.
- **Varias fuentes por canal**: añade MPDs alternativos a mano o fusiona duplicados por nombre (🔀). Si la principal falla,
  el proxy prueba la siguiente y aparta la caída 90 s. Solo aplica a fuentes con clave ClearKey.
- **Proxy compartido**: un solo ffmpeg por canal aunque lo vean varios clientes; se cierra 8 s después del último.
  Si el origen deja de dar datos 30 s, la sesión se recrea sola.
- **EPG (XMLTV)**: varias fuentes (`.xml`/`.xml.gz`), refresco automático, «ahora/luego» y guía de 24 h por canal.
- **Plex (HDHomeRun)**: descubrimiento automático por UDP 65001 y por SSDP/UPnP (Plex busca `upnp:rootdevice`) y dirección manual `IP:puerto`. Desactivado por defecto;
  se activa en el panel («Plex / HDHomeRun») porque funciona **sin login**, como un sintonizador real. Los streams usan un token propio
  que solo vale para ver canales, no para la API.
- **Salidas**: `/playlist.m3u` (filtro `?group=A,B`), `/xmltv.xml`, y emulación **HDHomeRun** (`/hdhr/<token>`) para Plex/Jellyfin/Emby.
- **Grabaciones**: programadas desde la guía o «grabar ahora»; usan el proxy compartido; se guardan en MKV (o en TS, a elegir en los ajustes); descarga con Range y reproducción en navegador.
- **Catch-up** (si tu lista trae `catchup-source`): ver programas ya emitidos desde la guía (▶ Ver), con saltos de ±1/±10 min
  y deslizador; lo sirve el operador, no se guarda nada en tu equipo.
- **Grupos**: activar/desactivar grupos enteros; la regla se recuerda para los canales que lleguen en futuras importaciones.
- **Timeshift** (opcional, `--timeshift-minutes N`): volver atrás en un canal ClearKey; solo hay lo emitido desde que alguien abrió el canal.
- **Usuarios**: primer arranque crea el admin; usuarios normales solo ven y reproducen. Contraseñas con argon2id,
  sesiones por cookie y token personal para las URLs de los reproductores.
- **Copias de seguridad**: manual, automática cada 24 h (10 últimas), descarga y restauración.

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
| `--timeshift-minutes N` | desactivado | Minutos de búfer para ver con retraso (solo canales ClearKey) |
| `JINETERR_NATIVE_CENC=0` (variable) | descifrado propio | Fuerza que descifre ffmpeg |

## Actualizar
En **Ajustes → Actualización** (solo administradores) Jineterr consulta la última versión publicada en este repositorio y, si hay
una nueva, el botón «Actualizar» la instala: descarga el binario de la release, comprueba su suma SHA-256 y que arranca, guarda
antes una copia de seguridad, lo pone en el lugar del actual y se reinicia solo. Los streams en curso se cortan unos segundos.

- Hay binario publicado para Linux x86-64 y arm64. En otras plataformas el panel avisa de la versión nueva pero hay que compilarla.
- En Docker el binario nuevo vive dentro del contenedor: si lo recreas (`docker compose up --force-recreate`, `down`/`up`)
  vuelve la versión de la imagen. Para dejarlo fijo, actualiza la imagen: `docker compose pull && docker compose up -d`
  (o, si compilas tú, `git pull && docker compose up -d --build`).
- Necesita salida a `api.github.com` y `github.com`. No se comprueba ni se instala nada sin que lo pidas.

Publicar una versión: sube la versión en `Cargo.toml` y empuja la etiqueta `vX.Y.Z`; el flujo `Release` adjunta los binarios
(x86-64 y arm64), sus `.sha256` y la imagen Docker, y publica la imagen multi-arquitectura en GHCR.

## Docker a mano
La imagen sale de GHCR (`linux/amd64` y `linux/arm64`); para actualizar: `docker pull ghcr.io/juanlusoft/jineterr:latest`,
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
Abre `http://servidor:9192` y crea el administrador.

## Sin Docker (necesita ffmpeg)
    cargo run --release -- --port 9192 --data ./data [--timeshift-minutes 30]
    jineterr ts "http://host/canal.mpd#clearkey=KID:KEY" > salida.ts   # modo perfil de stream

## Migrar desde Dispatcharr
Dispatcharr publica su lista y su guía en formatos estándar. Añade en Jineterr una cuenta con
`http://dispatcharr:9191/output/m3u` y una fuente EPG con `http://dispatcharr:9191/output/epg` (se leen los números `tvg-chno`).
Para canales ClearKey usa tu lista original con los `#KODIPROP`. No hay importador directo de su base de datos.

## Seguridad
- La sesión usa cookie `HttpOnly; SameSite=Strict`. El servidor habla HTTP: detrás de un proxy o túnel con TLS, reenvía
  `X-Forwarded-Proto` y `X-Forwarded-Host` y la cookie llevará `Secure` y las URLs de lista/HDHomeRun saldrán con tu dominio https.
- Cambia tu contraseña desde el botón «Contraseña» (mínimo 6 caracteres).
- El token personal va en las URLs de la lista/stream (`?token=`): quien tenga la URL puede ver tus canales. «Token» lo regenera.
- Máx. 10 intentos de login fallidos por usuario y dirección IP cada 5 min.
- Las URL de las listas y de las guías (que suelen llevar las credenciales del operador) solo las ven los administradores.
- Con «Plex / HDHomeRun» activado, cualquiera de tu red ve los canales sin contraseña. Apágalo antes de exponer el puerto fuera de casa.
- Todos los canales pasan por el proxy. Si activas «Redirigir al origen los canales sin ClearKey» (Ajustes → Límites),
  quien los ve recibe la URL original de la lista (con las credenciales del operador, si las lleva).
- Xtream Codes viene apagado: ese protocolo pone la contraseña del usuario en la URL de cada canal.
- El contenedor corre como root (lo necesita para abrir el puerto 80).

Jineterr no incluye canales, listas ni claves. Úsalo solo con contenido al que tengas derecho de acceso.

## Qué no hace
VOD/series de Xtream (solo TV en directo), plugins (en su lugar hay webhooks),
DRM que no sea ClearKey (Widevine, PlayReady) ni el esquema `cens` (tampoco ffmpeg lo descifra bien).

## Desarrollo
`cargo test`. Cada push pasa los tests en GitHub Actions. Para probar de extremo a extremo hay scripts en `scripts/`:
`make_test_stream.sh` (DASH cifrado de prueba, requiere Docker) y `live_server.py` (lo sirve a ritmo de directo).

## Capacidad (medida)
Prueba con 12 núcleos y un stream de prueba de poco bitrate: 30 espectadores en un canal → 2 ffmpeg (uno por formato,
TS para VLC/Plex y MP4 para el navegador); 20 canales distintos a la vez → 20 ffmpeg, ~55 MB de RAM cada uno y ~7 % de CPU en
total; 60 espectadores en 20 canales → todos reciben datos. No hay límite fijo en el código: lo marcan la RAM (unos 55 MB
por canal y formato en uso), el ancho de banda de salida y el límite de streams simultáneos que tenga tu operador.
El catch-up, la reproducción de grabaciones y el timeshift en navegador usan un ffmpeg por espectador (no se comparten).

## Prueba de estabilidad (directo real, máxima calidad)
Canal de deporte de una lista real, 720p50 a 5,24 Mbps (el máximo de esa lista), 2 pruebas de 10 min a través de Jineterr:
- Vídeo y audio **sin huecos, repetidos ni saltos**: 30.401 fotogramas a exactamente 20 ms, 0 segmentos perdidos, 0 errores del origen.
- Descarga de segmentos: media 48 ms, máxima 163 ms. Servidor: ~3 % de CPU y ~44 MB de RAM.
- El CDN entrega a veces dos segmentos juntos (esperas de ~4,4 s en vez de 2 s, unas 26 veces en 10 min). Como el stream
  arranca ~10 s por detrás del directo (la ventana del operador), el reproductor siempre llevó ≥5 s de colchón: sin microcortes
  con cualquier reproductor normal. Contrapartida: se ve con 7–10 s de retraso respecto a la emisión.
- Diagnóstico en directo: `GET /api/sessions` (segmentos, errores, segmentos perdidos, mayor espera, tiempos de descarga).

### Si Plex no lo encuentra
`docker logs jineterr | grep -E "hdhr|ssdp"` muestra cada búsqueda SSDP y cada petición de HDHomeRun con la IP de quien la hace. Si no aparece
nada cuando Plex busca, el tráfico multicast/UDP no llega al servidor (red puente de Docker sin `--network host`, VLAN distinta o cortafuegos).

### Memoria
Se descubrió que el descifrado CENC de ffmpeg (probado hasta la versión 9) acumula memoria sin límite en directos largos
(~2 MB/min a 50 fps). Jineterr descifra por su cuenta, así que ffmpeg recibe vídeo en claro y su memoria se queda plana
(~56 MB por canal en uso). `GET /api/sessions` indica `native_cenc` y `decrypt_errors`. El descifrado propio se validó
paquete a paquete contra el original en claro (20 min, 116.000 paquetes) y contra el descifrado de ffmpeg sobre
segmentos reales de 5 canales (vídeo y audio); `cargo test` incluye ejemplos reales.
