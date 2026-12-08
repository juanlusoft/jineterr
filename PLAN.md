# Plan de trabajo

Cada fase se prueba antes de pasar a la siguiente. Estado en la lista de tareas.

| Fase | Contenido | Depende de |
|---|---|---|
| F1 | SQLite, varias cuentas M3U con refresco, edición de canales (nombre, grupo, nº, logo, activo, orden) | — |
| F2 | Usuarios, login, tokens de API, UI protegida | F1 |
| F3 | EPG XMLTV: importar, mapear `tvg-id`, guía y «ahora/siguiente» | F1 |
| F4 | Salidas: `playlist.m3u`, `xmltv.xml`, emulación HDHomeRun | F1, F3 |
| F5 | Proxy compartido: un ffmpeg por canal para varios clientes | F1 |
| F6 | Grabaciones programadas y timeshift | F3, F5 |
| F7 | Backups y migración. VOD e importador directo de la BD de Dispatcharr: descartados | F1 |

Fuera de alcance (decisión: no se portan): sistema de plugins de Python, Celery/Redis,
compatibilidad binaria con la base de datos de Django.

## Estado
F1–F7 completadas y probadas (ver README). Lo descartado en F7 está justificado en la tarea.

## Segunda ronda (G1–G5)
| Fase | Contenido | Estado |
|---|---|---|
| G1 | Varias fuentes por canal, fusión de duplicados y failover con penalización | hecha |
| G2 | Catch-up con saltos ±1/±10 min y deslizador | hecha |
| G3 | Cambio de contraseña en la interfaz; cookie `Secure` y URLs https tras proxy | hecha |
| G4 | Grupos activables/desactivables con regla persistente | hecha |
| G5 | Despliegue, imagen para Proxmox, documentación | hecha |

## Tercera ronda (H1–H13): gestor IPTV general

Objetivo: que todos los canales pasen por el proxy y, sobre eso, lo que distingue a un gestor completo.
Cada fase va en su rama, con tests, y solo se fusiona con la CI en verde.

| Fase | Contenido | Depende de | Tanda | Estado |
|---|---|---|---|---|
| H1 | **Proxy para todos los canales**: los que no llevan ClearKey también pasan por el hub (ffmpeg `-c copy`), con conexión compartida, failover, límite de streams, timeshift y grabación. Ajuste para volver a la redirección directa | — | 1 | hecho (v1.2.0) |
| H2 | **Límite de conexiones por cuenta**: máximo de streams simultáneos por lista; el failover elige una fuente de una cuenta con hueco | H1 | 2 | hecho |
| H3 | **Xtream Codes**: salida (`player_api.php`, `get.php`, `xmltv.php`, `/live/u/p/id.ts`, catch-up `/timeshift/…`) para TiviMate y similares; entrada (cuenta de un proveedor Xtream). Solo TV en directo y apagado por defecto; VOD y series, después | H1 | 3 | hecho (sin probar con un cliente real) |
| H4 | **Perfiles de stream**: copia directa, transcodificación o comando propio por canal; User-Agent por cuenta (perfiles fijos: copia, audio a AAC, transcodificación; sin comando propio por seguridad) | H1 | 2 | hecho |
| H5 | **Más DASH**: `$Number$` y plantillas sin `SegmentTimeline` (tanda 1); esquema `cbcs` y varias claves (tanda 3) | — | 1 y 3 | `$Number$` hecho (v1.2.0); `cbcs` (y `cbc1`) y varias claves por KID (`tenc`, `default_KID` del MPD, grupos `seig` del fragmento) hechos, probados solo con fragmentos sintéticos y vectores NIST; `cens` y `seig` del init, a ffmpeg |
| H6 | **Usuarios**: límite de streams por usuario, grupos visibles por usuario, caducidad de cuentas | H1 | 2 | hecho |
| H7 | **Gestión de canales a escala**: reglas al importar (por grupo o nombre), edición en bloque, rangos de numeración, logos | — | 2 | hecho |
| H8 | **DVR**: reglas por título o serie, márgenes antes y después, retención automática | H1 | 2 | hecho |
| H9 | **Estadísticas**: quién ve qué (usuario, IP, cliente), bitrate, historial de sesiones | H1 | 2 | hecho |
| H10 | **API documentada** (tanda 1) y **webhooks** de eventos en lugar de plugins (tanda 3) | — | 1 y 3 | API hecha (v1.2.0); webhooks hecho (`feat/robust-webhooks`: CRUD, botón «probar», cola acotada, firma HMAC-SHA256; ver docs/API.md) |
| H11 | **Imagen en GHCR para amd64 y arm64**, binario arm64 para el actualizador, actualización por `docker compose pull` | — | 1 | hecho (v1.2.0) |
| H12 | **Robustez**: errores de base de datos como respuestas en vez de pánicos; apagado ordenado con SIGTERM | — | 3 | hecho (`feat/robust-webhooks`: SIGTERM/SIGINT con tope de 8 s, capa que convierte pánicos en 500, escrituras principales con `try_*`, bucles de fondo a prueba de fallos) |
| H13 | **Interfaz en varios idiomas** (español e inglés). Va la última: toca toda la interfaz | H1–H9 | 4 | hecho (`feat/i18n`: tablas `es`/`en` con `t()` en `static/index.html`; idioma por `localStorage` o `navigator.language`, selector en Ajustes → Mi cuenta y en el acceso; los mensajes de error del servidor siguen en español; sin probar en un navegador real) |

Fuera de alcance, como antes: sistema de plugins (se sustituye por webhooks, H10) y compatibilidad con la base de datos de Dispatcharr.
