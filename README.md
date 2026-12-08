# Jineterr

*Tu televisión, en casa.* Gestor de listas IPTV autoalojado: junta tus listas M3U, les pone guía (EPG) y las sirve a tus reproductores, o a Plex haciéndose pasar por un sintonizador HDHomeRun.

Un solo binario (Rust) con el panel web dentro, sobre Alpine con `ffmpeg`. Sin dependencias externas: los datos viven en SQLite dentro de `/data`.

> Este repositorio contiene el despliegue (compose + documentación). La imagen Docker está adjunta en [Releases](../../releases); el código fuente no está aquí.

## Qué hace

- **Listas M3U**: por URL (con refresco automático cada N horas) o pegando el texto. Al refrescar se conservan tus ediciones de nombre, grupo y orden.
- **Canales**: ordenar, renombrar, activar o desactivar grupos enteros y fusionar duplicados como fuentes alternativas (si la principal falla, se prueba la siguiente).
- **Guía (EPG)**: fuentes XMLTV (`.xml` o `.xml.gz`), enlazado automático por `tvg-id` o por nombre, y «ahora en emisión».
- **Salidas**: `playlist.m3u`, `xmltv.xml` y emulación HDHomeRun para Plex, Jellyfin y Emby.
- **Reproducción en el navegador**, grabaciones (máximo 12 h cada una), catch-up y timeshift.
- **Canales DASH con ClearKey**: descifra con la clave `KID:KEY` que tú le des al canal.
- **Usuarios**: administradores y usuarios de solo ver, cada uno con su token personal.
- **Límite de streams simultáneos** y **copias de seguridad** automáticas cada 24 h (se guardan las 10 últimas).

## Puesta en marcha

Hace falta Docker con Compose, en un equipo `linux/amd64`.

1. Descarga `jineterr-docker-epg-final.tar.gz` de [Releases](../../releases) y carga la imagen:

   ```bash
   docker load -i jineterr-docker-epg-final.tar.gz
   ```

2. Clona el repositorio y arranca:

   ```bash
   git clone https://github.com/juanlusoft/jineterr.git
   cd jineterr
   docker compose up -d
   ```

3. Abre `http://IP-DEL-SERVIDOR:9192`. La primera vez te pide crear el administrador.

4. En **Ajustes** añade una lista M3U y una guía XMLTV. Las direcciones para tus reproductores están en **Ajustes → Mi cuenta**.

## Red y puertos

| Puerto | Para qué | Cuándo |
|---|---|---|
| 9192/tcp | Panel web, API y streams | Siempre |
| 80/tcp | Dirección que Plex espera de un HDHomeRun | Solo con el sintonizador activado |
| 65001/udp | Descubrimiento HDHomeRun | Solo con el sintonizador activado |
| 1900/udp | Descubrimiento SSDP | Solo con el sintonizador activado |

El compose usa `network_mode: host` porque el descubrimiento automático funciona por difusión en la red local y no atraviesa la red puente de Docker. Si no vas a usar Plex, o estás en Docker Desktop (Windows/macOS, donde la red del host no equivale a tu LAN), comenta esa línea y publica solo el 9192; el propio compose trae la alternativa comentada. En ese caso el sintonizador se añade a mano con la dirección que da el panel.

Si el 80 está ocupado en el host, Jineterr lo avisa en el log y sigue funcionando en el 9192.

## Datos

Todo queda en `./data` (montado en `/data`):

| Ruta | Contenido |
|---|---|
| `jineterr.db` | Canales, listas, usuarios, guía y ajustes |
| `clearkey.db` | Claves ClearKey |
| `recordings/` | Grabaciones |
| `timeshift/` | Búfer del timeshift |

Las copias de seguridad se hacen y se restauran desde **Ajustes → Copias de seguridad**, también subiendo un `.db`. Restaurar sustituye todos los datos actuales.

## Opciones de arranque

Se pasan en `command:` del compose.

| Opción | Por defecto | Descripción |
|---|---|---|
| `--port N` | `9192` | Puerto del panel |
| `--data RUTA` | `/data` | Carpeta de datos |
| `--timeshift-minutes N` | desactivado | Minutos de búfer para ver con retraso. Solo canales ClearKey |

El resto (límite de streams, sintonizador, usuarios) se configura desde el panel.

Hay además un subcomando `ts` para probar un canal suelto desde la línea de comandos:

```
jineterr ts <url[#clearkey=KID:KEY]> [--key KID:KEY]
```

## Direcciones para reproductores

Sustituye `TOKEN` por tu token personal (**Ajustes → Mi cuenta**).

| Uso | Dirección |
|---|---|
| Lista M3U | `http://HOST:9192/playlist.m3u?token=TOKEN` |
| Lista filtrada por grupo | `http://HOST:9192/playlist.m3u?token=TOKEN&group=Cine,Noticias` |
| Guía XMLTV | `http://HOST:9192/xmltv.xml?token=TOKEN` |
| HDHomeRun para Jellyfin/Emby | `http://HOST:9192/hdhr/TOKEN` |

### Plex

En **Ajustes → Plex / HDHomeRun** activa «Anunciar como sintonizador». Plex lo encuentra solo en *TV en directo y DVR*; si no, introduce la dirección manual que muestra el panel. Para la guía, pega la dirección XMLTV que aparece en ese mismo apartado.

## Seguridad

- **El sintonizador abierto no pide contraseña.** Mientras esté activado, cualquiera en tu red puede ver los canales. Apágalo antes de exponer el puerto fuera de casa.
- **Los tokens viajan en la URL**, así que acaban en historiales y logs de proxy. Regenerarlos en el panel invalida las direcciones ya repartidas.
- **El panel sirve HTTP sin cifrar.** Para acceso desde fuera ponlo detrás de un proxy inverso con TLS o de una VPN (Tailscale, WireGuard); respeta la cabecera `X-Forwarded-Host`.
- **El contenedor corre como root**, necesario para abrir el puerto 80. Si no usas el sintonizador puedes probar a añadir `user: "1000:1000"` al compose, con `./data` propiedad de ese usuario.
- Las contraseñas se guardan con Argon2. Mínimo 6 caracteres: usa una más larga.
- `./data` contiene credenciales, tokens y claves. No la subas a ningún repositorio (ya está en `.gitignore`).

## Uso responsable

Jineterr no incluye canales, listas ni claves. Úsalo solo con contenido al que tengas derecho de acceso.
