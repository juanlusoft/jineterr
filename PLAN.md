# Plan de trabajo (lo que queda de Dispatcharr)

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
