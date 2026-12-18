# API HTTP de Jineterr

**Español** · [English](API.en.md)

Referencia de la API HTTP del servidor Jineterr, escrita a partir del código fuente (`src/main.rs` y los módulos que registran rutas: `h78.rs`, `h3.rs` y `h10.rs`), no del README. Describe la versión 1.3.7 del código; la versión en marcha la da `GET /api/status`.

- **URL base:** `http://HOST:9192` (puerto por defecto 9192; `--port` lo cambia). Con `--hdhr-port N` el servidor escucha además en ese puerto con un conjunto mínimo de rutas (ver [HDHomeRun](#hdhomerun)).
- **Formato:** JSON, salvo que el endpoint indique otra cosa (HTML, M3U, XMLTV, MPEG-TS, MP4, binarios o texto).
- **Fechas y horas:** enteros en segundos Unix (UTC).
- **Identificadores:** `{id}` es el identificador numérico del canal, cuenta, fuente, regla, usuario, grabación o webhook según la ruta.
- **Rutas:** son 114 combinaciones de método y ruta (107 en el puerto principal y 7 en el de `--hdhr-port`). La [tabla final](#tabla-de-rutas) las lista todas.

## Convenciones y errores

Los errores llevan el código HTTP y, salvo que se indique «sin cuerpo», un texto plano en español con el motivo.

| Código | Cuándo |
|---|---|
| `400` | Valor no válido (el texto dice cuál). |
| `401` | `no autenticado` en las rutas protegidas; en el resto, el texto propio de cada ruta. |
| `403` | `solo para administradores` (texto plano) en las rutas de administrador |
| `404` | El elemento no existe (o el usuario no puede verlo). Muchos `DELETE` y `PATCH` responden `404` sin cuerpo. |
| `409` | Conflicto: duplicado, regla de negocio o estado que no lo permite. |
| `429` | Demasiados intentos de inicio de sesión. |
| `500` | Fallo de escritura en la base de datos o error interno (ver más abajo). |
| `502` | Falla una descarga o el origen de un canal. |
| `503` | Límite de streams alcanzado. |

- **Cuerpo mal formado.** Si un cuerpo JSON no tiene la forma esperada, falta un campo obligatorio o un tipo es incorrecto, responde el extractor de axum; el código no fija su estado ni su texto. En las rutas de administrador esa comprobación ocurre antes que la de permisos.
- **Errores de base de datos.** Las escrituras de la mayoría de rutas (usuarios, canales, cuentas, guías, fuentes, grupos, ajustes de streams, copias, webhooks, grabaciones) distinguen dos casos: `409` con `ya existe un elemento con esos datos` si se viola una restricción (un duplicado), y `500` con un mensaje en español si falla la escritura (`no hay espacio en disco para guardar los cambios`, `la base de datos es de solo lectura`, `la base de datos está dañada: restaura una copia de seguridad`, `la base de datos está ocupada, inténtalo de nuevo` o `error de base de datos`). Crear un usuario con un nombre repetido responde `409` con `el usuario ya existe`.
- **Error interno.** Cualquier pánico en un manejador responde `500` con el texto `error interno`; se registra el método y la ruta (sin la query) y el servidor sigue atendiendo. Las rutas de reglas de importación, reglas de grabación, ajustes del DVR, rangos de grupos, edición en bloque, `/api/hdhr` y `POST /api/xtream` no usan el mapeo anterior: un fallo de escritura ahí acaba en este `500 error interno`.
- **Rutas inexistentes.** Responden `404` sin cuerpo. Con el HDHomeRun abierto activo, el servidor registra en su log las peticiones no atendidas que no empiecen por `/api/` (salvo `/favicon.ico`), con la IP de origen.

## Autenticación

Las rutas protegidas pasan por un middleware que acepta tres formas de identificarse, probadas en este orden; gana la primera que corresponde a un usuario válido:

1. **Cookie de sesión** `ck_session=<valor>`. La fijan `POST /api/login` y `POST /api/setup`. Dura 30 días; es `HttpOnly`, `SameSite=Strict`, `Path=/` y lleva `Secure` si la petición llegó por HTTPS (según `X-Forwarded-Proto`).
2. **Cabecera** `Authorization: Bearer TOKEN`.
3. **Parámetro de consulta** `?token=TOKEN`.

En las formas 2 y 3, `TOKEN` es el token personal del usuario (`api_token`) o un token de sesión. Si ninguna forma se resuelve a un usuario, la respuesta es `401` con `no autenticado`. Una cuenta caducada no entra por ninguna de las tres: todas sus sesiones y tokens dejan de valer.

### Token personal

Cada usuario tiene un `api_token`, que sirve para usar la API sin cookie (por ejemplo, en la playlist de un reproductor). Se obtiene con `GET /api/me` y se sustituye con `POST /api/me/token`; el anterior deja de funcionar.

### Token del HDHomeRun abierto

Cuando el administrador activa el HDHomeRun abierto, existe un token propio del servidor. Solo sirve en `/stream/{id}` y `/xmltv.xml`, y únicamente como `?token=`; en cualquier otra ruta no autentica. Ninguna respuesta JSON lo muestra: aparece dentro de las URL de `/lineup.json` de la raíz. Se regenera con `POST /api/hdhr` y `regenerate_token: true`. Quien entra con él es un cliente sin cuenta (`HDHomeRun (abierto)`): no es administrador, ve todos los grupos y no tiene límite de streams propio.

### Roles

- **Público:** sin autenticación.
- **Usuario:** cualquier usuario con sesión o token válido.
- **Administrador:** usuario con `admin = true`.

### Visibilidad por grupos

Un usuario no administrador puede tener una lista de grupos visibles (`groups`; vacía = todos). Se aplica a la lista de canales, grupos, guía, `playlist.m3u`, `xmltv.xml`, HDHomeRun, `/stream`, `/play`, `/timeshift`, `/catchup`, grabaciones y sesiones activas. Un canal fuera de la lista responde `404` (no se revela que existe). Los administradores lo ven todo.

### Cabeceras de proxy

Para construir las URL que se devuelven al cliente (playlist, lineup de HDHomeRun, `address`, Xtream), el servidor usa `X-Forwarded-Proto` y `X-Forwarded-Host` si existen y, si no, la cabecera `Host`. La IP de un cliente es siempre la de la conexión TCP: el servidor no mira `X-Forwarded-For`.

---

## Estado y sesión

### GET /

Interfaz web (HTML embebido en el binario). Acceso: público. Respuesta `text/html`.

### GET /api/status

Acceso: público.

```json
{ "setup_needed": false, "version": "1.3.7" }
```

`setup_needed` es `true` mientras no exista ningún usuario.

### POST /api/setup

Crea el primer usuario, que es administrador, e inicia sesión. Solo funciona mientras no haya usuarios. Acceso: público (sin usuarios).

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `username` | string | sí | 1 a 64 bytes: letras, números o `. _ - @`. |
| `password` | string | sí | Al menos 6 caracteres y como máximo 256 bytes. |

Respuesta `200` con la cookie `ck_session` y `{ "username": "admin", "admin": true }`.

Errores: `409` `ya hay usuarios configurados`; `400` `usuario no válido (letras, números, . _ - @)` o `la contraseña debe tener al menos 6 caracteres` (este texto sale también si pasa de 256 bytes); `500` si falla la base de datos.

### POST /api/login

Inicia sesión. Acceso: público. Cuerpo: `username` y `password` (strings, obligatorios). Respuesta `200` con la cookie `ck_session` y `{ "username": "juan", "admin": true }`.

Errores:

- `401` `usuario o contraseña incorrectos`. Un fallo tarda 600 ms en responder. Si el nombre no tiene un formato válido la respuesta es la misma, pero ese intento no cuenta para el límite.
- Una cuenta caducada responde igual que una contraseña equivocada (`401`) y cuenta como intento fallido.
- `429` `demasiados intentos, espera unos minutos`. El límite va por pareja IP + usuario (nombre en minúsculas): tras 10 fallos, y durante 300 s desde el primero de la ventana, esa pareja recibe `429` sin que se compruebe la contraseña. Un acierto borra el contador. Si el registro de intentos está lleno (4096 entradas) y no hay entradas caducadas, las parejas nuevas no se registran. Los inicios de sesión de Xtream comparten este registro.

Cada fallo emite el webhook `user.login.failed` (como mucho uno por IP y minuto).

### POST /api/logout

Borra la sesión de la cookie, si la hay, y caduca la cookie. No exige sesión. Acceso: público. Respuesta `204` sin cuerpo con `Set-Cookie: ck_session=; Max-Age=0`.

---

## Cuenta propia

### GET /api/me

Acceso: usuario.

```json
{ "id": 1, "username": "juan", "admin": true, "api_token": "TOKEN", "timeshift_minutes": 60,
  "max_streams": 0, "expires_at": null, "groups": [] }
```

`timeshift_minutes` es la ventana con la que arrancó el servidor (`--timeshift-minutes`; `0` = desactivado). Los demás campos son los de la cuenta (ver [Usuarios](#usuarios)).

### POST /api/me/token

Genera un `api_token` nuevo y deja inválido el anterior. Acceso: usuario. Respuesta `{ "api_token": "NUEVO_TOKEN" }`.

### POST /api/me/password

Cambia la contraseña propia. Acceso: usuario. Cuerpo: `old` (contraseña actual) y `new` (nueva, mismas reglas que en `/api/setup`). Respuesta `204` sin cuerpo.

Cambiar una contraseña **borra todas las sesiones de ese usuario**, incluida la actual: hay que volver a iniciar sesión. Los tokens personales no cambian.

Errores: `401` `contraseña actual incorrecta`; `400` si la nueva no cumple las reglas.

---

## Usuarios

Todas las rutas de esta sección son de administrador.

Campos de un usuario:

- `id`, `username`, `admin`.
- `max_streams`: streams simultáneos permitidos (0 = sin límite). Cuentan los directos, el timeshift y el catch-up; al pasarse, la reproducción responde `503` con `límite de N streams simultáneos para el usuario «x» alcanzado`.
- `expires_at`: segundos Unix a partir de los cuales la cuenta deja de valer (`null` = nunca).
- `groups`: grupos de canales visibles (vacío = todos).

El hash de la contraseña y el token personal no se devuelven nunca. No hay ruta para cambiar el rol (`admin`) ni el nombre de un usuario existente.

### GET /api/users

```json
[
  { "id": 1, "username": "juan", "admin": true, "max_streams": 0, "expires_at": null, "groups": [] },
  { "id": 2, "username": "ana", "admin": false, "max_streams": 2, "expires_at": 1798761599, "groups": ["Cine"] }
]
```

### POST /api/users

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `username` | string | sí | Mismas reglas que en `/api/setup`. |
| `password` | string | sí | Mismas reglas que en `/api/setup`. |
| `admin` | boolean | no | Por defecto `false`. |
| `max_streams` | integer | no | 0 a 1000. Por defecto 0. |
| `expires_at` | integer | no | Segundos Unix. Por defecto sin caducidad. |
| `groups` | string[] | no | Grupos visibles; se recortan los espacios y se eliminan repetidos sin distinguir mayúsculas. Por defecto todos. |

Respuesta `{ "id": 3 }`.

Errores: `400` usuario o contraseña no válidos, `máximo de streams: de 0 (sin límite) a 1000` o `lista de grupos no válida` (más de 1000 grupos o alguno de más de 200 caracteres); `409` `el usuario ya existe`; `500` si falla la base de datos.

### PATCH /api/users/{id}

Cambia los límites de un usuario. Cada campo es opcional: el que falta no se toca.

| Campo | Tipo | Significado |
|---|---|---|
| `max_streams` | integer | 0 a 1000 (0 = sin límite). |
| `expires_at` | integer o `null` | Segundos Unix; `null` quita la caducidad. |
| `groups` | string[] | Grupos visibles; `[]` = todos. |

Respuesta `204` sin cuerpo. Errores: `400` valores fuera de rango; `404` `usuario no encontrado`; `409` `no se puede caducar al último administrador activo` (se intenta caducar a un administrador con una fecha pasada o presente y no queda otro administrador sin caducar); `500`.

### DELETE /api/users/{id}

Borra el usuario y sus sesiones. Respuesta `204` sin cuerpo. Errores: `400` `no puedes borrarte a ti mismo`; `404` sin cuerpo; `500`.

### POST /api/users/{id}/password

Cambia la contraseña de cualquier usuario y borra todas sus sesiones. Cuerpo: `password` (string, obligatorio; mismas reglas de longitud). Respuesta `204` sin cuerpo. Errores: `400` `la contraseña debe tener al menos 6 caracteres`; `404` sin cuerpo si el usuario no existe; `500`.

---

## Canales y fuentes

Cada canal pertenece a una cuenta (lista M3U) y se identifica allí por nombre de lista y URL. Los canales fusionados con otro (ver [Fusionar duplicados](#post-apichannelsmerge-duplicates)) no aparecen en las listas.

### GET /api/channels

Lista los canales, también los desactivados, en el orden de `position`. Acceso: usuario (solo los de sus grupos). Para quien no es administrador, `url` llega vacía (es la URL de origen, que puede llevar credenciales del operador).

```json
[
  {
    "id": 12,
    "account_id": 1,
    "name": "La 1 HD",
    "group": "Generalistas",
    "logo": "https://logos.example/la1.png",
    "tvg_id": "la1.es",
    "tvg_name": "La 1",
    "url": "https://origen.example/la1.mpd",
    "has_key": true,
    "number": 1,
    "enabled": true,
    "position": 0,
    "epg_id": "la1.es",
    "catchup_days": 7,
    "has_catchup": true,
    "extra_sources": 1,
    "profile": "copy"
  }
]
```

- `has_key`: el canal principal tiene clave ClearKey. La clave nunca se expone.
- `epg_id`: enlace manual con la guía (`null` si no hay). Si falta, se usa `tvg_id`.
- `catchup_days`: días de catch-up declarados por la lista (`null` si no los declara). `has_catchup`: si el canal tiene plantilla de catch-up (la plantilla no se expone).
- `extra_sources`: fuentes alternativas (manuales y fusionadas).
- `profile`: perfil de stream (`copy`, `audio` o `transcode`; ver [Perfiles de stream](#perfiles-de-stream)).

### PATCH /api/channels/{id}

Cambia un canal. Solo se modifican los campos enviados. Acceso: administrador (`403` `solo para administradores` para los demás).

| Campo | Tipo | Significado |
|---|---|---|
| `name` | string | Nombre. Queda marcado como editado y sobrevive a los refrescos de la lista. |
| `group` | string | Grupo. Igual que `name`. |
| `logo` | string | URL del logo; solo `http://` o `https://`, hasta 2048 caracteres, sin espacios ni `"`, `<`, `>`. Queda marcado como editado. Vacío lo quita y el canal vuelve al logo de la lista. |
| `number` | integer | Número del canal. `0` o negativo lo quita. |
| `enabled` | boolean | Activo o no. |
| `epg_id` | string | Identificador en la guía. Vacío lo quita. |
| `profile` | string | `copy`, `audio` o `transcode`. Cualquier otro valor lo rechaza el extractor. |

Respuesta `204` sin cuerpo. Errores: `400` `el logo debe ser una URL http:// o https:// de hasta 2048 caracteres, sin espacios`; `404` sin cuerpo si el canal no existe; `500`.

#### Perfiles de stream

| Perfil | Efecto |
|---|---|
| `copy` | Copia vídeo y audio sin recodificar (valor por defecto). |
| `audio` | Copia el vídeo y recodifica el audio a AAC 128 kbps (arregla AC3/EAC3). |
| `transcode` | Vídeo H.264 (`libx264`, `veryfast`) y audio AAC 128 kbps. |

El perfil se aplica a `/stream`, `/play`, `/live` (Xtream), timeshift, grabaciones y catch-up. Además, en la ruta directa (fuente sin ClearKey) la salida MP4 recodifica siempre el audio a AAC, aunque el perfil sea `copy`, porque el audio de un MPEG-TS o HLS copiado no entra tal cual en MP4 fragmentado.

### POST /api/channels/reorder

Los ids indicados pasan a ocupar las primeras posiciones, en ese orden. Acceso: administrador. Cuerpo: array de ids, por ejemplo `[12, 3, 7]`. Respuesta `204`.

### POST /api/channels/bulk

Edición en bloque, en una sola transacción. Acceso: administrador.

| Campo | Tipo | Significado |
|---|---|---|
| `ids` | integer[] | Hasta 5000 ids (se ignoran repetidos). Obligatorio y no vacío. |
| `action` | string | `enable`, `disable`, `set_group` o `renumber`. |
| `group` | string | Con `set_group`: grupo destino (hasta 200 caracteres). Marca el grupo como editado. |
| `start` | integer | Con `renumber`: primer número. |

`renumber` asigna números consecutivos desde `start` siguiendo el orden actual de la lista. Si algún número pisara el de otro canal, no se cambia nada y responde `409` con los grupos que chocan. Respuesta `{ "changed": 12 }` (canales existentes entre los indicados). No hay borrado de canales sueltos.

Errores: `400` `no hay canales seleccionados`, `máximo 5000 canales por operación`, `falta el grupo`, `falta el número inicial`, `el nombre del grupo es demasiado largo`, `acción no válida (enable, disable, set_group o renumber)` o el rango de `start`; `409` en el choque de numeración.

### POST /api/channels/merge-duplicates

Fusiona canales activos con el mismo nombre normalizado (en cualquier grupo o cuenta). El primero (por posición e id) queda como principal y los demás pasan a ser fuentes alternativas ocultas. Acceso: administrador.

```json
{ "merged": 4, "groups": ["La 1 HD (3 fuentes)", "Eurosport 1 (2 fuentes)"] }
```

### POST /api/channels/{id}/unmerge

Separa los canales fusionados en el indicado. Acceso: administrador. Respuesta `{ "separados": 2 }` (0 si no había ninguno).

### GET /api/channels/{id}/sources

Fuentes del canal por orden de prioridad: la principal, las fusionadas y las manuales. Acceso: administrador.

```json
[
  { "id": null, "kind": "primary", "label": "Principal", "host": "origen.example", "has_key": true },
  { "id": 7, "kind": "manual", "label": "Respaldo", "host": "otro.example", "has_key": false }
]
```

`kind` es `primary`, `merged` o `manual`; `id` solo existe en las manuales. `host` es solo el host de la URL: ni la URL completa ni la clave se muestran.

### POST /api/channels/{id}/sources

Añade una fuente alternativa manual. Acceso: administrador.

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `url` | string | sí | Debe empezar por `http://` o `https://`. |
| `key` | string | no | Clave ClearKey (ver [Formatos de clave](#formatos-de-clave-clearkey)). Vacía equivale a no enviarla. |
| `label` | string | no | Etiqueta. Por defecto vacía. |

Respuesta `{ "id": 7 }`. Errores: `400` `la URL debe empezar por http:// o https://` o `clave ClearKey no válida (KID:KEY)`; `404` `canal no encontrado`; `500`.

### DELETE /api/sources/{id}

Borra una fuente manual (las principales y fusionadas no tienen este `id`). Acceso: administrador. `204`, o `404` sin cuerpo.

### POST /api/sources/{id}/promote

Intercambia una fuente manual con la principal del canal (URL y clave). Acceso: administrador. `204`, o `404` sin cuerpo.

### Formatos de clave ClearKey

La clave ClearKey se lee de la lista M3U (`#KODIPROP` de `inputstream.adaptive`, incluidas las formas `drm_legacy` y `drm` de Kodi 21) o se envía en `key` al añadir una fuente. Se admite más de un par `KID:KEY` (hasta 32). Formas aceptadas:

- `KID:KEY`.
- Varios pares separados por comas: `KID:KEY,KID:KEY`.
- `{KID:KEY}` (llaves sin comillas) y `{"KID":"KEY"}`.
- El JSON de inputstream.adaptive: `{"keys":[{"kid":"…","k":"…"}]}`.
- El JSON `{"org.w3.clearkey":{"license":{"keyids":{"KID":"KEY"}}}}`.

Se toleran comillas, espacios, `;` y restos como una `\` final. El KID se acepta en hexadecimal de 32 cifras, como UUID con guiones o en base64url de 16 bytes; la clave, en hexadecimal de 32, 48 o 64 cifras o en base64url de 16 bytes. Si una lista declara `license_type`, debe contener `clearkey`. Al guardarse, la clave se normaliza a hexadecimal en minúsculas, sin KID repetidos y ordenada por KID: `KID:KEY` si es una sola o `KID:KEY,KID:KEY`. Cualquier trozo que no cumpla invalida la clave entera.

### GET /api/groups

Grupos de canales (sin contar los fusionados), con el total de canales y los activos, ordenados por nombre sin distinguir mayúsculas. Acceso: usuario (solo ve sus grupos).

```json
[ { "name": "Deportes", "total": 34, "enabled": 30 } ]
```

### POST /api/groups

Activa o desactiva todos los canales de un grupo. El estado se recuerda: los canales nuevos de ese grupo que lleguen en importaciones futuras nacen con él. Acceso: administrador. Cuerpo: `name` (string) y `enabled` (boolean), ambos obligatorios. Respuesta `{ "canales": 34 }` (canales afectados).

### Numeración por grupos

Acceso: administrador. Los números son los mismos `number` que usan `tvg-chno` en `/playlist.m3u` y `GuideNumber` en el lineup de HDHomeRun.

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/groups/ranges` | `[ { "group": "Cine", "start": 100 } ]`, ordenado por `start`. |
| POST | `/api/groups/ranges` | Cuerpo `{ "group": "Cine", "start": 100 }`. `start` entre 1 y 1 000 000; `null`, ausente o 0 o menos lo quita. No renumera. `400` si pasa de 1 000 000. `204`. |
| POST | `/api/groups/renumber` | Cuerpo `{}` o `{ "group": "Cine" }`. Asigna números consecutivos dentro de cada grupo con rango (o solo en el indicado), desde su inicio y en el orden actual, en una transacción. Respuesta `{ "groups": 2, "channels": 40 }`. `409` si dos rangos (o un canal con número propio de otro grupo) chocan, con el detalle y sin cambiar nada, o si ningún grupo (o el indicado) tiene número inicial. |

---

## Listas M3U (cuentas)

Una cuenta agrupa los canales de una lista M3U. Si tiene URL y `refresh_hours` mayor que 0, el servidor la vuelve a descargar cuando vence ese intervalo (los vencimientos se comprueban cada 15 minutos). Una cuenta de texto pegado no tiene URL y solo se actualiza con `POST /api/accounts/{id}/text`. Las descargas tienen un tope de 64 MB.

La sincronización añade los canales nuevos, actualiza los existentes (respetando el nombre, grupo y logo editados a mano, y conservando número, estado y `epg_id`) y borra los que ya no están en la lista. Un canal se identifica por cuenta, nombre de la lista y URL. Acepta URL `http`, `rtsp`, `rtp` y `udp`.

Todas las rutas de esta sección son de administrador.

### GET /api/accounts

```json
[
  {
    "id": 1,
    "name": "Operador X",
    "url": "https://operador.example/lista.m3u",
    "refresh_hours": 12,
    "last_refresh": 1796630000,
    "channels": 245,
    "max_streams": 2,
    "user_agent": null,
    "in_use": 1
  }
]
```

- `url` es `null` en las cuentas de texto pegado.
- `max_streams`: máximo de conexiones simultáneas con el origen de la cuenta (0 = sin límite). Solo cuentan las sesiones compartidas (directo, timeshift y grabaciones); el catch-up no.
- `user_agent`: User-Agent con el que se descarga la lista y se abren sus fuentes (`null` = el de navegador por defecto).
- `in_use`: conexiones que la cuenta tiene abiertas ahora hacia su origen.

### POST /api/accounts

Crea una cuenta y sincroniza sus canales.

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | sí | Nombre. |
| `url` | string | no | URL de la lista; se guarda para refrescarla. |
| `text` | string | no | Contenido M3U ya descargado. Si se envían `text` y `url`, se importa `text` y la URL se guarda. |
| `refresh_hours` | integer | no | Horas entre refrescos automáticos. Por defecto 0 (sin refresco). |
| `max_streams` | integer | no | 0 a 1000. Por defecto 0. |
| `user_agent` | string | no | Hasta 256 caracteres, sin caracteres de control. Vacío = ninguno. |

Respuesta `{ "id": 3, "result": { "added": 120, "updated": 0, "removed": 0 } }`.

Errores: `400` `indica url o text`; `400` `la URL debe empezar por http:// o https://` (se comprueba al descargar, es decir, cuando no se envía `text`); `400` `no se encontraron canales en la lista`; `400` por límite o User-Agent no válidos (`el límite de streams debe estar entre 0 y 1000 (0 = sin límite)`, `el User-Agent no puede pasar de 256 caracteres`, `el User-Agent no puede llevar caracteres de control`); `502` si falla la descarga (el error de red, o `la descarga supera el máximo de 64 MB`); `409`/`500`.

### PUT /api/accounts/{id}

Edita una cuenta. Aunque el método es `PUT`, solo se cambian los campos enviados.

| Campo | Tipo | Significado |
|---|---|---|
| `name` | string | No puede quedar vacío. |
| `refresh_hours` | integer | No negativo. |
| `max_streams` | integer | 0 a 1000. |
| `user_agent` | string | Vacío lo quita. |

Respuesta `204`. Errores: `400` `el nombre no puede estar vacío`, `las horas de refresco no pueden ser negativas` o los de `POST`; `404` `cuenta no encontrada`; `500`.

### DELETE /api/accounts/{id}

Borra la cuenta y, en cascada, sus canales y reglas de importación. `204`, o `404` sin cuerpo.

### POST /api/accounts/{id}/refresh

Vuelve a descargar la URL de la cuenta y sincroniza. Respuesta `{ "added": 2, "updated": 240, "removed": 0 }`. Emite el webhook `account.refresh.ok` o `account.refresh.failed`.

Errores: `404` `cuenta no encontrada`; `400` `la cuenta no tiene URL (lista pegada)` o `no se encontraron canales en la lista`; `502` si falla la descarga.

### POST /api/accounts/{id}/text

Sincroniza una cuenta de texto pegado con una lista nueva. El cuerpo es el texto M3U en crudo, no JSON; tamaño máximo 32 MiB. Respuesta: la misma que `refresh`. Errores: `404` `cuenta no encontrada`; `400` `la cuenta tiene URL: usa «Refrescar»` o `no se encontraron canales en la lista`.

### POST /api/m3u/text

Compatibilidad: pega una lista M3U (cuerpo en crudo) en la cuenta «Manual», que se crea si no existe. No fija límite propio, así que rige el de axum por defecto (2 MiB); para listas grandes, usa `POST /api/accounts/{id}/text`. Respuesta:

```json
{ "channels": 120, "result": { "added": 120, "updated": 0, "removed": 0 } }
```

`channels` es `added + updated`. Error: `400` `no se encontraron canales en la lista`.

### Reglas de importación

Reglas ordenadas por cuenta que se aplican **solo a los canales nuevos** durante la sincronización (nunca a los existentes ni a lo que el administrador edite después). Cada regla tiene:

- `field`: `group` o `name` (el de la lista).
- `mode`: `contains`, `equals` o `prefix` (sin distinguir mayúsculas y sin expresiones regulares).
- `value`: texto a buscar, de 1 a 200 caracteres.
- `action`: `disable` (el canal nace desactivado), `set_group` (con `arg` = grupo destino, hasta 200 caracteres; queda marcado como editado y sobrevive a los refrescos) o `skip` (no se importa y corta las demás reglas).

De varios `set_group` vale el primero que case. Máximo 200 reglas por cuenta. Todas las rutas son de administrador y los errores de validación son `400` con el motivo.

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/accounts/{id}/rules` | Lista las reglas en orden: `{ "id", "account_id", "position", "field", "mode", "value", "action", "arg" }`. |
| POST | `/api/accounts/{id}/rules` | Añade una regla al final. Cuerpo: `field`, `mode`, `value`, `action` y `arg` (opcional). Respuesta `{ "id": 7 }`. `400` también si la cuenta no existe (`cuenta no encontrada`) o se llega al máximo (`máximo 200 reglas por cuenta`). |
| PUT | `/api/import-rules/{id}` | Sustituye una regla (mismo cuerpo). `204`, o `404`. |
| DELETE | `/api/import-rules/{id}` | Borra una regla. `204`, o `404`. |
| POST | `/api/accounts/{id}/rules/reorder` | Cuerpo: array de ids de regla; pasan a ir primero en ese orden y el resto conserva su orden detrás. `204`. |
| GET | `/api/accounts/{id}/rules/preview` | Cuántos canales actuales de la cuenta alcanzaría cada regla: `{ "total": 120, "rules": [ { "id": 7, "matches": 31 } ] }`. |

---

## Guía (EPG)

Las guías son fuentes XMLTV, en crudo o comprimidas en gzip. Cada canal se enlaza con una guía por su `epg_id` (o, si no tiene, su `tvg_id`). Al importar una guía, el servidor enlaza automáticamente los canales que todavía no tienen enlace y revisa las reglas de grabación. Las descargas tienen un tope de 256 MB (comprimidas).

### GET /api/channels/{id}/guide

Programas de un canal entre `back` horas atrás y `hours` horas adelante, desde ahora. Acceso: usuario. Al refrescar una guía se conserva lo ya emitido durante 7 días (las fuentes solo suelen traer de hoy en adelante), así que hacia atrás hay como mucho una semana.

| Parámetro | Tipo | Significado |
|---|---|---|
| `hours` | integer | Horas hacia adelante. Por defecto 24, acotado a 1–168. |
| `back` | integer | Horas hacia atrás. Por defecto 0, acotado a 0–168. |

```json
[ { "channel": "la1.es", "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "Resumen de la jornada." } ]
```

`channel` es la clave de guía del canal, no su id. `desc` no se recorta. Si el canal no tiene clave de guía, la respuesta es `[]`. Error: `404` `canal no encontrado` (también si el usuario no puede verlo).

### GET /api/epg/now

Programa actual y siguiente de cada canal visible que tiene guía (incluidos los desactivados). Acceso: usuario. Respuesta: objeto con el id del canal como clave.

```json
{ "12": { "now":  { "channel": "la1.es", "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "" },
          "next": { "channel": "la1.es", "start": 1796643600, "stop": 1796645400, "title": "El tiempo", "desc": "" } } }
```

`now` o `next` valen `null` si no hay programa. Se busca el siguiente dentro de las próximas 12 horas.

### GET /api/guide

Programación de todos los canales visibles (incluidos los desactivados) en una ventana. Acceso: usuario.

| Parámetro | Tipo | Significado |
|---|---|---|
| `from` | integer | Inicio de la ventana. Por defecto, una hora antes de ahora. |
| `to` | integer | Fin. Por defecto `from + 6 h`; se acota a `from + 24 h` y a un mínimo de `from + 60 s`. |

```json
{ "12": [ { "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "Resumen de la jornada." } ] }
```

Solo aparecen los canales con programas en la ventana. `desc` se recorta a 400 caracteres.

### POST /api/epg/automap

Enlaza los canales sin `epg_id` con la guía, por coincidencia del identificador o del nombre normalizado. No toca los enlaces hechos a mano. Acceso: administrador.

```json
{ "matched": 40, "already": 85, "approx": ["Canal X → canal.x"], "unmatched": ["Canal Y"] }
```

`approx` son enlaces por semejanza (no exactos), para revisar; `unmatched`, los canales que no se pudieron enlazar.

### GET /api/epg/sources

Lista las fuentes de guía. Acceso: administrador (las URL pueden llevar credenciales).

```json
[ { "id": 1, "name": "Guía España", "url": "https://guia.example/epg.xml.gz", "refresh_hours": 12, "last_refresh": 1796630000, "programmes": 18234 } ]
```

`url` es `null` en las guías de texto pegado.

### POST /api/epg/sources

Crea una fuente e importa su contenido; si la importación falla, la fuente no se conserva. Acceso: administrador.

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | sí | Nombre. |
| `url` | string | no | URL de la guía; se guarda para refrescarla. |
| `text` | string | no | XMLTV en crudo. Si se envía, se usa en lugar de descargar. |
| `refresh_hours` | integer | no | Horas entre refrescos automáticos. Por defecto 0. |

Respuesta `{ "id": 2, "programmes": 18234 }`. Errores: `400` `indica url o text`, `la URL debe empezar por http:// o https://` (solo si se descarga), `el XMLTV no contiene programas` o el error de lectura del XML; `502` si falla la descarga (incluido `la descarga supera el máximo de 256 MB`).

### DELETE /api/epg/sources/{id}

Borra la fuente y, en cascada, sus programas y canales de guía. Acceso: administrador. `204`, o `404` sin cuerpo.

### POST /api/epg/sources/{id}/refresh

Vuelve a descargar la guía y sustituye sus programas. Acceso: administrador. Respuesta `{ "programmes": 18200 }`. Emite `epg.refresh.ok` o `epg.refresh.failed`. Errores: `404` `fuente no encontrada`; `400` `la fuente no tiene URL` o error de lectura del XML; `502`.

---

## Reproducción en directo

Los streams se sirven a través de un hub que comparte una sola sesión de origen entre todos los espectadores del mismo canal y formato (un `ffmpeg` por canal y formato). Cuando se va el último espectador, la sesión se cierra tras 8 segundos. Todos los canales pasan por el proxy, con o sin ClearKey, con estas excepciones:

- **Redirección directa.** Si el ajuste `direct_play` está activado (por defecto no, ver [Ajustes](#ajustes)) y ninguna fuente del canal tiene clave, `/stream/{id}` y `/play/{id}` responden `307` con `Location` igual a la URL de origen del canal. El cliente va entonces directo al origen: sin conexión compartida, failover, límite de streams, timeshift ni estadísticas.
- Con ClearKey (alguna fuente con clave) el canal pasa siempre por el proxy.

**Fuentes y failover.** El hub prueba las fuentes del canal por orden de prioridad (principal, fusionadas, manuales). Una que falla se aparta 90 segundos (queda al final de la cola) y se emite el webhook `source.failover` la primera vez. Las fuentes de una cuenta que ya está en su límite de conexiones se saltan sin penalizarlas.

**Límites.** Hay tres: el global (`max_streams` de [Ajustes](#ajustes)), el de cada usuario y el de cada cuenta. El global cuenta las sesiones del hub más los streams individuales (catch-up, `/timeshift/{id}/play` y `/recordings/{id}/play`). Un espectador que se une a una sesión ya abierta no cuenta contra el global.

Un canal desactivado, inexistente o fuera de los grupos del usuario responde `404` `canal no encontrado`.

### GET /stream/{id}

Emite el canal como MPEG-TS (`video/mp2t`) en directo. Acceso: usuario; también sirve el token del HDHomeRun abierto con `?token=`. Es la URL que lleva `/playlist.m3u`.

Errores:

- `404` `canal no encontrado`.
- `307` con `Location` al origen (ver arriba).
- `503` `límite de N streams simultáneos para el usuario «x» alcanzado` (límite del usuario), `límite de N streams simultáneos alcanzado` (límite global) o `límite de conexiones de la cuenta alcanzado: todas las fuentes del canal están en su máximo`.
- `502` con el error del origen si ninguna fuente se abre (por ejemplo, `no se pudo lanzar ffmpeg` o `esquema de URL no admitido: «…»`).

### GET /play/{id}

Igual que `/stream/{id}`, pero en MP4 fragmentado (`video/mp4`), para reproducirlo en el navegador. No acepta el token del HDHomeRun abierto. Acceso: usuario. Mismos errores. En la ruta directa (fuente sin ClearKey) el audio se recodifica siempre a AAC.

---

## Timeshift y catch-up

### GET /api/timeshift/{id}

Estado del timeshift de un canal. Acceso: usuario.

```json
{ "window": 3600, "available": 1234 }
```

- `window`: ventana configurada, en segundos (`--timeshift-minutes` × 60). `0` si está desactivado.
- `available`: segundos disponibles hacia atrás en el búfer del canal. `0` si el canal no tiene ahora una sesión MPEG-TS abierta.

Error: `404` `canal no encontrado`.

### GET /timeshift/{id}

Emite el canal como MPEG-TS empezando `back` segundos atrás y siguiendo en directo. Acceso: usuario. Funciona con cualquier canal, lleve o no ClearKey, siempre que el servidor se haya arrancado con `--timeshift-minutes N`. El búfer (en disco, por canal) solo existe mientras haya una sesión MPEG-TS abierta del canal: si no la hay, se abre una y arranca en directo; si `back` supera lo guardado, empieza por lo más antiguo que haya.

| Parámetro | Tipo | Significado |
|---|---|---|
| `back` | integer | Segundos hacia atrás. Por defecto 0; se acota a `[0, window]`. |

Errores: `404` `el timeshift está desactivado (arranca con --timeshift-minutes N)`; `404` `canal no encontrado`; `503` límite de streams (usuario, global o de cuenta); `502` si el origen falla.

### GET /timeshift/{id}/play

Igual que `/timeshift/{id}`, pero remuxado a MP4 fragmentado con `ffmpeg` (debe estar en el `PATH`) para el navegador. Ocupa además un hueco global extra. Mismos parámetros y errores, más `500` si no se puede lanzar `ffmpeg` (el texto es el error del sistema). El `503` del hueco global puede darse antes que el `404` de timeshift desactivado.

### GET /catchup/{id}

Emite un tramo pasado como MPEG-TS. Funciona con cualquier canal que tenga plantilla de catch-up (atributo `catchup-source` de la lista), con o sin ClearKey. No usa el hub: cada petición lanza su propio `ffmpeg` sobre la fuente principal del canal (sin failover ni límite de conexiones de la cuenta; sí cuenta para el límite global y el del usuario). Se aplican el User-Agent de la cuenta y el perfil del canal. Acceso: usuario.

La plantilla admite los marcadores `{start_iso}`, `{end_iso}`, `{utc}`, `{start}`, `{utcend}`, `{end}` y `{duration}`.

| Parámetro | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `start` | integer | sí | Inicio del tramo. |
| `end` | integer | sí | Fin del tramo. |
| `offset` | integer | no | Segundos que se saltan desde `start` (los negativos se toman como 0). |

Validación: el fin se recorta a «ahora menos 30 s»; la duración no puede superar 6 horas; el inicio no puede ser anterior a «ahora menos `catchup_days`» (por defecto 7 días, acotado a 1–400).

Errores: `404` `canal no encontrado`; `400` `este canal no tiene catch-up`, `el programa todavía no ha emitido nada que ver`, `máximo 6 horas por petición` o `fuera del límite del operador (N días)`; `503` límite de streams; `502` si el origen falla.

### GET /catchup/{id}/play

Igual que `/catchup/{id}`, en MP4 fragmentado para el navegador. Mismos parámetros y errores.

---

## Grabaciones y DVR

Las grabaciones se programan con un intervalo de inicio y fin (máximo 12 horas) y se guardan en la subcarpeta `recordings/` del directorio de datos. Se captura MPEG-TS en `{id}-{canal}.ts` y, al terminar bien, se pasa a Matroska sin recodificar (`{id}-{canal}.mkv`; `GET /recordings/{id}/file` lo sirve como `video/x-matroska`). Con el formato `ts`, o si ffmpeg no puede convertirla, o si la grabación falla, se queda el `.ts`. Se hacen sobre la sesión compartida del hub: no abren otra conexión al origen y, si el directo se corta, vuelven a engancharse (tras 4 intentos seguidos sin datos pasan a `failed`). Aparecen como espectador en `viewers` de [`/api/sessions`](#get-apisessions) pero no en `watchers`. El estado es uno de `scheduled`, `recording`, `done`, `failed`, `missed` (su hora pasó sin empezar) o `stopped` (parada a mano).

### GET /api/recordings

Lista las grabaciones, de la más reciente a la más antigua. Acceso: usuario. Un usuario con grupos limitados solo ve las de canales que puede ver.

```json
[
  {
    "id": 4, "channel_id": 12, "channel_name": "La 1 HD", "title": "Telediario",
    "start": 1796640000, "stop": 1796641800, "status": "done",
    "file": "4-La_1_HD.ts", "size": 1024000, "error": null,
    "rule_id": null, "prog_start": 1796640120, "pad_before": null, "pad_after": null,
    "catchup_at": null
  }
]
```

- `file`: nombre del archivo, o `null` si aún no existe. `size`: bytes; mientras está en `recording`, lo que ocupa el archivo en ese momento. `error`: motivo si falló, o `null`.
- `rule_id`: regla de grabación que la creó. `prog_start`: inicio del programa sin márgenes. `pad_before` y `pad_after`: márgenes propios, en minutos.
- `catchup_at`: solo en las descargas de catch-up, cuándo se pidió (Unix); `start` y `stop` son entonces los del programa ya emitido, y la retención por días cuenta desde `catchup_at`.

### POST /api/recordings

Programa una grabación. Acceso: administrador.

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `channel_id` | integer | sí | Id del canal. |
| `start` | integer | sí | Inicio (un valor negativo se toma como 0). |
| `stop` | integer | sí | Fin. |
| `title` | string | no | Título; si está vacío, el nombre del canal. |
| `guide` | boolean | no | Si es `true`, `start` y `stop` son los de un programa de la guía y se les aplican los márgenes globales del DVR. Por defecto `false`. |
| `pad_before` | integer | no | Minutos (0–60) antes del programa, solo para esta grabación. Implica aplicar márgenes. |
| `pad_after` | integer | no | Minutos (0–60) después. |

Respuesta `{ "id": 5 }`.

Errores: `404` `canal no encontrado`; `400` `el intervalo no es válido o ya terminó` (el fin del programa es anterior o igual al inicio, o ya pasó), `los márgenes van de 0 a 60 minutos` o `máximo 12 horas por grabación` (con márgenes incluidos).

### POST /api/recordings/catchup

Descarga a las grabaciones un programa ya emitido, pidiéndoselo al catch-up del operador. Acceso: administrador. El canal necesita plantilla de catch-up (`has_catchup`).

| Campo | Tipo | Obligatorio | Descripción |
|---|---|---|---|
| `channel_id` | integer | sí | Canal. |
| `start`, `stop` | integer | sí | Inicio y fin del programa (Unix, segundos). El programa tiene que haber terminado. |
| `title` | string | no | Título; por defecto, el nombre del canal. |

Respuesta `{ "id": 6 }`. La grabación nace en `recording`, con `catchup_at`, y la descarga sigue en segundo plano con su propio `ffmpeg` (no usa el hub; cuenta contra el límite global, no contra el de la cuenta). Va tan rápido como sirva el operador. Al terminar queda `done` y pasa por el mismo formato, webhooks (`recording.start`, `recording.done`, `recording.failed`) y retención que las demás; se puede parar con `/api/recordings/{id}/stop`. Si el operador no entrega nada queda `failed` con `no se recibieron datos`; si deja de enviar durante 90 s, con `el operador dejó de enviar datos`.

Errores: `404` `canal no encontrado`; `400` `este canal no tiene catch-up`, `el programa todavía no ha terminado` o los de validación de [`/catchup/{id}`](#get-catchupid) (más de 6 horas, fuera de los días del operador); `409` `ese programa ya se está descargando`; `503` límite global de streams o `el servidor se está apagando`.

### DELETE /api/recordings/{id}

Detiene la grabación si está en curso, borra el registro y, medio segundo después, el archivo (solo dentro de la carpeta de grabaciones). Acceso: administrador. `204`, o `404` sin cuerpo.

### POST /api/recordings/{id}/stop

Detiene una grabación en curso conservando lo grabado (queda `stopped`). Acceso: administrador. `204`, o `409` `la grabación no está en curso`.

### GET /recordings/{id}/file

Sirve el archivo como `video/mp2t`, con soporte de peticiones de rango (`Range`). Acceso: usuario. Errores `404`: `grabación no encontrada` (incluye las de canales fuera de los grupos del usuario), `todavía no hay archivo` o `el archivo ya no existe`.

### GET /recordings/{id}/play

Remuxa la grabación a MP4 fragmentado con `ffmpeg` (`-c copy`), al vuelo, para el navegador. Acceso: usuario. Errores: los de `/recordings/{id}/file`; `503` límite global de streams; `500` si no se puede lanzar `ffmpeg`.

### Ajustes del DVR

Acceso: administrador.

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/dvr/settings` | `{ "pad_before": 2, "pad_after": 5, "retention_days": 30, "format": "mkv" }`: márgenes en minutos (0–60), días de retención (0–3650; 0 = para siempre) y formato de las grabaciones terminadas (`mkv`, por defecto, o `ts`). |
| POST | `/api/dvr/settings` | Cambia solo los campos enviados y devuelve el resultado. `400` `los márgenes van de 0 a 60 minutos` o `la retención va de 0 a 3650 días (0 = para siempre)` o `el formato de grabación es «mkv» o «ts»`. |

### Reglas de grabación

Graban automáticamente los programas de la guía cuyo título casa con la regla. Acceso: administrador.

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/rec-rules` | Lista las reglas. |
| POST | `/api/rec-rules` | Crea una regla y busca ya en la guía: `{ "id": 3, "created": 2 }`. |
| PUT | `/api/rec-rules/{id}` | Sustituye la regla (mismo cuerpo) y vuelve a buscar: `{ "created": 1 }`. `404` `regla no encontrada`. |
| DELETE | `/api/rec-rules/{id}` | La borra; sus grabaciones se quedan, sin regla. `204` o `404`. |

Cuerpo de una regla:

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | no | Hasta 100 caracteres. |
| `channel_id` | integer o `null` | no | `null` = cualquier canal. Debe existir. |
| `mode` | string | no | `contains` (por defecto) o `equals`, sin distinguir mayúsculas. |
| `title` | string | sí | Texto a buscar en el título, de 1 a 200 caracteres. |
| `only_new` | boolean | no | Por defecto `true`: no volver a programar el mismo programa (canal + título + inicio) aunque se haya borrado la grabación. |
| `enabled` | boolean | no | Por defecto `true`. |
| `keep_last` | integer | no | 0 a 1000; grabaciones terminadas que se conservan (0 = todas). |
| `pad_before`, `pad_after` | integer | no | 0 a 60 minutos; sustituyen a los globales. |

Errores de validación: `400` con el motivo (también `canal no encontrado` y `máximo 500 reglas de grabación`).

Funcionamiento: cada ~10 minutos, tras cada importación de guía y al crear o cambiar una regla, el servidor mira los programas que empiezan en las próximas 48 horas y crea las grabaciones que falten (máximo 200 por pasada, los más próximos primero), con la regla en `rule_id`. Para cada programa vale la primera regla (por id) que case. El mismo programa nunca se programa dos veces. Después aplica la retención: borra fila y archivo de las grabaciones terminadas (`done` o `stopped`) más antiguas que `retention_days` o más allá de `keep_last` de su regla; nunca toca una programada o en curso.

---

## Salidas para reproductores

Solo se listan los canales activos y visibles para quien pide. El parámetro `group` admite varios grupos separados por comas, sin distinguir mayúsculas.

### GET /playlist.m3u

Lista M3U. Cada URL de stream (`/stream/{id}`) lleva el token personal de quien la pide en `?token=`, así que la lista es una credencial. Acceso: usuario. Parámetro: `group` (opcional). Respuesta `audio/x-mpegurl`:

```
#EXTM3U
#EXTINF:-1 tvg-id="la1.es" tvg-chno="1" tvg-logo="https://logos.example/la1.png" group-title="Generalistas",La 1 HD
http://192.168.1.20:9192/stream/12?token=TOKEN
```

`tvg-id` es la clave de guía del canal, o `jineterr.{id}` si no tiene.

Los canales con catch-up llevan además `catchup="default"`, `catchup-days` (los del operador, como mucho 7: lo que conserva la guía) y `catchup-source`, que apunta al propio Jineterr y no al operador:

```
catchup-source="http://192.168.1.20:9192/catchup/12?start={utc}&end={utcend}&token=TOKEN"
```

El reproductor (Kodi con IPTV Simple, TiviMate…) sustituye `{utc}` y `{utcend}` por el inicio y el fin del programa y pide [`/catchup/{id}`](#get-catchupid). La variante Xtream (`get.php`) no lleva estos atributos.

### GET /xmltv.xml

Guía XMLTV de los canales visibles: programas reales desde 6 horas atrás hasta 7 días adelante. Los canales sin programación reciben bloques de 3 horas con su nombre y la descripción `Sin guía disponible`. Con el token del HDHomeRun abierto, o con `ids=number`, el `id` de cada canal es su número (el mismo `GuideNumber` del lineup de HDHomeRun) en lugar de su clave de guía: Plex empareja y ordena la guía por ese id. Acceso: usuario; también sirve el token del HDHomeRun abierto. Parámetros: `group`, `ids` y `past` (días de programas ya emitidos que se incluyen, 0–7; por defecto solo las últimas 6 horas; sirve para que el reproductor tenga guía pasada con la que ofrecer el catch-up). Respuesta `application/xml; charset=utf-8`.

### HDHomeRun

Emulación de un sintonizador HDHomeRun para Plex, Jellyfin o Emby. Hay dos formas de entrada, con las mismas respuestas:

- **Con token en la ruta**, `GET /hdhr/{token}/{file}`: el token es el personal de un usuario y la lista se limita a lo que ese usuario ve. Acceso: público (el token va en la ruta). Valores de `{file}`: `discover.json`, `lineup_status.json`, `lineup.json`, `device.xml` y `lineup.post` (esta última solo por `GET`; el resto responde `404` sin cuerpo). Errores: `401` `token no válido` (también si la cuenta caducó). Las URL de stream del lineup llevan ese mismo token.
- **Abierto, en la raíz**: `/discover.json`, `/lineup.json`, `/lineup_status.json`, `/device.xml` y `/lineup.post` (`GET` y `POST`). Acceso: público, pero solo responde si el administrador activó el HDHomeRun abierto; si no, `404` con `HDHomeRun abierto desactivado (actívalo en el panel)`. Lista todos los canales activos y las URL de stream llevan el token del HDHomeRun abierto.

| `{file}` | Contenido |
|---|---|
| `discover.json` | `{ "FriendlyName": "Jineterr", "Manufacturer": "Silicondust", "ModelNumber": "HDHR5-4US", "FirmwareName": "hdhomerun5_atsc", "FirmwareVersion": "20230101", "DeviceID": "1A2B3C4D", "DeviceAuth": "jineterr", "TunerCount": 4, "BaseURL": "http://192.168.1.20:9192", "LineupURL": "http://192.168.1.20:9192/lineup.json" }`. `TunerCount` es el máximo global de streams acotado a 1–8, o 4 si no hay límite. |
| `lineup.json` | Array de `{ "GuideNumber": "1", "GuideName": "La 1 HD", "HD": 1, "VideoCodec": "H264", "AudioCodec": "AAC", "URL": "http://192.168.1.20:9192/stream/12?token=TOKEN" }`. `GuideNumber` es el número del canal o, si no tiene, su posición en la lista. Acepta `group`. |
| `lineup_status.json` | `{ "ScanInProgress": 0, "ScanPossible": 1, "Source": "Antenna", "SourceList": ["Antenna", "Cable"] }`. |
| `device.xml` | Descripción UPnP (`application/xml`). |
| `lineup.post` | `200` sin cuerpo: la lista ya está hecha. |

Además de HTTP, con el HDHomeRun abierto activo el servidor responde al descubrimiento UDP de HDHomeRun (puerto 65001) y anuncia el dispositivo por SSDP (UDP 1900).

#### Puerto HDHomeRun extra

Si el servidor arranca con `--hdhr-port N` (por ejemplo 80, el que Plex prueba tras descubrir el dispositivo), escucha también en ese puerto con un router mínimo: las rutas raíz de HDHomeRun anteriores (con las mismas condiciones) y `GET /stream/{id}`, que exige autenticación normal (cookie, Bearer, `?token=` o el token del HDHomeRun abierto). Cualquier otra ruta responde `404`.

#### GET /api/hdhr

Acceso: administrador.

```json
{ "open": false, "source": "Antenna", "device_id": "1A2B3C4D", "address": "http://192.168.1.20:9192", "udp_discovery": true }
```

`open`: HDHomeRun abierto activo. `source`: `Antenna` o `Cable`. `device_id`: 8 cifras hexadecimales. `address`: URL base tal como la ve quien hace la petición. `udp_discovery`: si el servidor pudo abrir el puerto UDP 65001.

#### POST /api/hdhr

Cambia la configuración. Acceso: administrador. Todos los campos son opcionales; devuelve lo mismo que el `GET`.

| Campo | Tipo | Significado |
|---|---|---|
| `open` | boolean | Activa o desactiva el HDHomeRun abierto. |
| `source` | string | `Antenna` o `Cable`; cualquier otro valor se ignora sin error. |
| `regenerate_token` | boolean | Si es `true`, genera un token nuevo para el HDHomeRun abierto. |

---

## Xtream Codes

Compatibilidad con el protocolo Xtream Codes para **TV en directo**, para que TiviMate, IPTV Smarters y similares entren con la dirección del servidor y un usuario y contraseña de Jineterr. No hay películas ni series: esas acciones devuelven listas vacías.

**Está apagado por defecto.** El protocolo pone la contraseña dentro de las URL de cada canal, así que puede acabar en historiales, registros de proxys inversos y listas M3U. Mientras el ajuste `xtream_enabled` no sea `1`, todas las rutas de protocolo responden `404`. Si el servidor sale de tu red, úsalo detrás de HTTPS.

### Ajustes de Xtream

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/xtream` | Acceso: usuario. `{ "enabled": false, "server": "http://host:9192", "username": "ana", "formats": ["ts"] }`. |
| POST | `/api/xtream` | Acceso: administrador. Cuerpo `{ "enabled": true }` (obligatorio). Guarda el ajuste, vacía la caché de credenciales y devuelve lo mismo que el `GET`. |
| POST | `/api/xtream/probe` | Acceso: administrador. Prepara una cuenta de entrada (ver [más abajo](#entrada-un-proveedor-xtream-como-cuenta)). |

### Autenticación del protocolo

El usuario y la contraseña van en la URL (`username=` y `password=`, o dentro de la ruta). Son los de la cuenta de Jineterr, con sus límites: grupos visibles, streams simultáneos y caducidad. El estado `Disabled` del protocolo no se usa.

- Credenciales incorrectas: `player_api.php` responde `200` con `{"user_info":{"auth":0}}`; `get.php`, `xmltv.php` y los streams, `401` `usuario o contraseña incorrectos`.
- Cuenta caducada: la misma respuesta que con credenciales incorrectas (`auth: 0` o `401`), para no confirmar que la contraseña era buena.
- Más de 10 fallos en 5 minutos desde la misma IP con el mismo usuario: `429` `demasiados intentos, espera unos minutos` (mismo registro y límite que `POST /api/login`). Cada fallo tarda además 0,6 s.
- Una caché en memoria de credenciales ya verificadas (clave SHA-256 de usuario y contraseña; vida de 5 minutos; 1000 entradas) evita repetir argon2 en cada petición. Cada acierto se vuelve a comprobar contra la base de datos, de modo que cambiar la contraseña, borrar al usuario o cambiar sus límites o caducidad surte efecto al instante.
- Jineterr no escribe estas URL ni las contraseñas en ningún registro.

### GET /player_api.php

Parámetros: `username`, `password`, `action` (opcional) y los propios de cada acción. Siempre `200` con JSON, salvo `404` si está apagado y `429` si está bloqueado. Sin `action`:

```json
{
  "user_info": {
    "username": "ana", "password": "…", "message": "", "auth": 1, "status": "Active",
    "exp_date": "1893456000", "is_trial": "0", "active_cons": "1", "max_connections": "2",
    "allowed_output_formats": ["ts"]
  },
  "server_info": {
    "url": "tv.example", "port": "443", "https_port": "443", "server_protocol": "https",
    "rtmp_port": "0", "timezone": "UTC", "timestamp_now": 1796635800, "time_now": "2026-12-07 09:30:00"
  }
}
```

- `exp_date` es `null` si la cuenta no caduca. `max_connections` es el límite de streams del usuario (`"0"` = sin límite); `active_cons`, los que tiene abiertos ahora.
- `allowed_output_formats` solo lista lo que se sirve: `ts`. No hay HLS.
- `url`, `port` y `server_protocol` salen de `Host` (o `X-Forwarded-Host` y `X-Forwarded-Proto`); sin puerto explícito se toma el del esquema. Todas las horas son UTC.

| `action` | Respuesta |
|---|---|
| `get_live_categories` | `[ { "category_id": "1234567", "category_name": "Cine", "parent_id": 0 } ]`: una categoría por grupo con algún canal activo visible, ordenadas por nombre. Los canales sin grupo van en «Sin grupo». |
| `get_live_streams` | Canales activos y visibles; `category_id` (opcional) filtra. Cada elemento: `num`, `name`, `stream_type` (`"live"`), `stream_id` (id de canal), `stream_icon`, `epg_channel_id`, `added` (`"0"`), `is_adult` (`"0"`), `category_id`, `category_ids`, `custom_sid`, `tv_archive` (`1` si el canal tiene catch-up), `direct_source` (`""`) y `tv_archive_duration` (días de catch-up: los declarados o 7; 0 si no hay catch-up). |
| `get_short_epg` | Con `stream_id` y `limit` (por defecto 4, máximo 100): los programas que quedan por emitir en las próximas 24 h. |
| `get_simple_data_table` | Con `stream_id`: los programas de 6 horas atrás a 48 adelante (máximo 400). |
| cualquier otra (`get_vod_categories`, `get_vod_streams`, `get_series_categories`, `get_series`…) | `[]`. |

`get_short_epg` y `get_simple_data_table` responden `{ "epg_listings": [ … ] }` (vacío si el canal no existe, no es visible o no tiene guía). Cada elemento: `id`, `epg_id`, `title` y `description` **en base64**, `lang`, `start` y `end` (`YYYY-MM-DD HH:MM:SS`, UTC), `channel_id`, `start_timestamp`, `stop_timestamp`, `now_playing` y `has_archive` (`1` si el programa ya terminó y el canal tiene catch-up).

`category_id` es un entero positivo de 31 bits derivado del nombre del grupo: los 4 primeros bytes del SHA-256 del nombre (sin espacios sobrantes y en minúsculas) en big endian, con el bit alto a 0 (y 1 si saliera 0). No cambia al añadir o quitar otros grupos ni entre reinicios. Si dos grupos chocaran, el segundo en orden alfabético toma el siguiente número libre. Los grupos que solo se diferencian en mayúsculas forman una categoría. `epg_channel_id` es la clave de guía del canal (`jineterr.{id}` si no tiene), la misma que `tvg-id` en las listas y `channel` en el XMLTV.

### GET /get.php

La misma lista que `/playlist.m3u` (todos los canales activos visibles, sin filtro `group`), pero con las URL de stream en forma Xtream: `http://host:9192/live/{usuario}/{contraseña}/{id}.ts`, con usuario y contraseña codificados en porcentaje. Parámetros: `username`, `password`; `type` y `output` se aceptan y se ignoran (siempre `.ts`). Respuesta `audio/x-mpegurl`. Errores: `401`, `403`, `429`, `404` (apagado).

### GET /xmltv.php

La misma guía que `/xmltv.xml` para los canales visibles del usuario. Parámetros: `username`, `password`. Mismos errores.

### GET /live/{usuario}/{contraseña}/{id}.ts

MPEG-TS en directo con el comportamiento de `GET /stream/{id}` (hub compartido, failover, límites, grupos, caducidad y redirección directa si está activada). Las sesiones aparecen en las estadísticas con el acceso `Xtream`. `{id}` puede llevar `.ts` o ir sin extensión; con cualquier otra (`.m3u8`…) responde `404`. Errores: `401`, `403`, `404`, `429`, `502`, `503`. No se sirve la forma `/{usuario}/{contraseña}/{id}` sin `/live`.

### GET /timeshift/{usuario}/{contraseña}/{minutos}/{inicio}/{id}.ts

Catch-up en forma Xtream: `{minutos}` de duración (1–360) desde `{inicio}`, con formato `YYYY-MM-DD:HH-MM` (admite segundos: `YYYY-MM-DD:HH-MM-SS`) y **en UTC**. Equivale a `GET /catchup/{id}` con `start` y `end`: misma plantilla del canal y mismas comprobaciones. Si `{inicio}` o `{minutos}` no son válidos responde `400` `inicio o duración no válidos` (antes de comprobar las credenciales). No choca con `/timeshift/{id}` ni `/timeshift/{id}/play`: tienen otro número de segmentos.

### Entrada: un proveedor Xtream como cuenta

`POST /api/xtream/probe` (administrador). Cuerpo: `{ "server": "http://proveedor:8080", "username": "…", "password": "…" }`. El servidor puede escribirse sin `http://` y con o sin barra final; si se pega una dirección completa (`…/get.php?…`, `…/player_api.php?…`, `…/c`) se recorta a la base. Respuesta:

```json
{
  "m3u_url": "http://proveedor:8080/get.php?username=…&password=…&type=m3u_plus&output=ts",
  "xmltv_url": "http://proveedor:8080/xmltv.php?username=…&password=…",
  "reachable": true, "max_connections": 2, "status": "Active", "exp_date": 1893456000
}
```

Usuario y contraseña se codifican en porcentaje. Si el `player_api.php` del proveedor responde, se devuelven sus `max_connections` (solo si son más de 0, con tope de 1000), `status` y `exp_date`; si dice `auth: 0`, `400` `el proveedor rechaza ese usuario o esa contraseña`; si no responde, `reachable` es `false` y el resto `null`, pero las direcciones valen igual. `400` también si la dirección o las credenciales no son válidas. No se crea nada: la interfaz usa `m3u_url` como URL de una cuenta normal (`POST /api/accounts`, con `max_streams` igual a `max_connections`) y, si se pide, `xmltv_url` como fuente de guía (`POST /api/epg/sources`).

---

## Webhooks

Jineterr avisa de eventos a servicios externos (Home Assistant, ntfy, n8n…) con un `POST` JSON. Todas las rutas son de administrador (las URL pueden llevar un token). Máximo 20 webhooks.

### GET /api/webhooks

`{ "webhooks": [ … ], "events": [nombres de evento], "dropped": 0 }`. `dropped` cuenta los eventos descartados por cola llena desde el arranque. Cada webhook:

```json
{ "id": 1, "name": "Home Assistant", "url": "http://192.168.1.5:8123/api/webhook/x", "has_secret": true,
  "events": ["recording.done", "stream.start"], "enabled": true,
  "last_status": 200, "last_error": null, "last_at": 1796635800 }
```

El secreto no se devuelve nunca, solo `has_secret`. `last_status` (código HTTP, o `null` si no hubo respuesta), `last_error` (texto sin URL, o `null`) y `last_at` describen la última entrega.

### POST /api/webhooks

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | sí | 1 a 100 caracteres, sin caracteres de control. |
| `url` | string | sí | `http://` o `https://`, hasta 2048 caracteres, sin espacios y con host. Se admiten direcciones privadas (`192.168.x.x`, `localhost`…): el uso principal es avisar a un servicio de la red local. |
| `events` | string[] | sí | Nombres de la lista de eventos, o `"*"` para todos. Al menos uno; los repetidos se ignoran. |
| `secret` | string | no | Hasta 200 caracteres, sin caracteres de control. Vacío o ausente = sin firma. |
| `enabled` | boolean | no | Por defecto `true`. |

Respuesta `{ "id": 1 }`. Errores: `400` con el motivo (`evento desconocido: x`, `elige al menos un evento`, `la URL no es válida`…); `409` `máximo 20 webhooks`; `500`.

### PUT /api/webhooks/{id}

Cambia solo los campos enviados (las mismas validaciones). `secret` ausente conserva el actual; `""` lo quita. Respuesta `204`. Errores: `400`; `404` `webhook no encontrado`; `500`.

### DELETE /api/webhooks/{id}

`204`, o `404` `webhook no encontrado`.

### POST /api/webhooks/{id}/test

Envía un evento `test` (un solo intento, aunque el webhook esté desactivado o no incluya `test`) con `data` = `{ "message": "Prueba de Jineterr", "webhook": "<nombre>" }`. Respuesta `{ "ok": true, "status": 200, "error": null }`; el resultado queda también en `last_status`/`last_error`. `404` `webhook no encontrado`.

### Eventos

| Evento | Cuándo | Campos de `data` |
|---|---|---|
| `stream.start` | Un espectador recibe su primer dato (directo, timeshift o catch-up). | `user`, `user_id`, `channel` (`id`, `name`), `ip`, `client`, `kind` (`live`, `timeshift`, `catchup`), `format` (`ts`, `mp4`) |
| `stream.stop` | Un espectador se desconecta tras haber recibido datos. | Los de `stream.start` más `bytes` enviados y `seconds` de visionado |
| `recording.start` | Empieza una grabación. | `id`, `channel` (`id`, `name`), `title`, `status` |
| `recording.done` | Termina (`status`: `done`, o `stopped` si se paró a mano). | Lo anterior más `size` |
| `recording.failed` | Falla, o la corta el apagado del servidor. | Lo anterior más `size` y `error` |
| `account.refresh.ok` / `account.refresh.failed` | Se refresca una lista M3U (a mano o automático). | `id`, `name`, y `result` (`added`, `updated`, `removed`) o `error` |
| `epg.refresh.ok` / `epg.refresh.failed` | Se refresca una guía (a mano o automático). | `id`, `name`, y `result` (`programmes`) o `error` |
| `source.failover` | El hub aparta una fuente que ha fallado (la primera vez; no se repite mientras siga apartada). | `channel` (`id`), `source_host` (solo host y puerto) |
| `update.available` | Se detecta una versión nueva, una vez por versión. Se detecta al consultar `/api/update` y, si algún webhook lo pide, en una comprobación diaria. | `current`, `latest`, `release_page` |
| `user.login.failed` | Un inicio de sesión fallido, como mucho uno por IP y minuto. | `ip`, `user` (solo si la cuenta existe; si no, `null`) |

Los payloads solo llevan nombres e ids. Nunca incluyen URL de origen, contraseñas, tokens, secretos ni claves ClearKey; los textos de error se limpian de cualquier URL.

### Petición

```
POST <url del webhook>
Content-Type: application/json
X-Jineterr-Event: recording.done
X-Jineterr-Signature: sha256=3a1f…        (solo si el webhook tiene secreto)

{"event":"recording.done","time":1767866400,"data":{"id":12,"channel":{"id":7,"name":"La 1 HD"},"title":"Informativo","status":"done","size":734003200}}
```

`time` son segundos Unix (UTC).

### Firma

Con secreto, `X-Jineterr-Signature` vale `sha256=` seguido del HMAC-SHA256 del cuerpo (los bytes tal cual llegan), con el secreto como clave, en hexadecimal minúscula. Para verificarla, calcula el HMAC sobre el cuerpo en bruto y compara en tiempo constante:

```python
import hashlib, hmac
esperada = "sha256=" + hmac.new(secreto.encode(), cuerpo_bruto, hashlib.sha256).hexdigest()
valida = hmac.compare_digest(esperada, cabecera_firma)
```

El secreto se guarda en claro en la base de datos (hace falta para firmar), así que también va en las copias de seguridad.

### Entrega

- Los eventos pasan por una cola de 256 y un único trabajador; nunca frenan un stream ni una petición. Con la cola llena el evento se descarta y se cuenta en `dropped`.
- Cada intento espera como máximo 5 s, no sigue redirecciones (un `3xx` es un fallo) y no lee el cuerpo de la respuesta. Un `2xx` es correcto.
- Se reintenta hasta 3 veces, con esperas de 1 s y 3 s, solo ante errores de red, `5xx`, `408` y `429`.
- Los webhooks suscritos al mismo evento se entregan a la vez.

---

## Estadísticas

### GET /api/sessions

Sesiones de emisión activas: una por canal y formato (los espectadores del mismo canal y formato comparten sesión), más una entrada por cada catch-up en curso. Acceso: usuario, con vista restringida si no es administrador.

```json
[
  {
    "channel": 12, "format": "ts", "viewers": 2, "bytes": 48113920, "started": 1796640000,
    "segments": 812, "seg_errors": 0, "refreshes": 40, "refresh_errors": 0, "skipped": 0,
    "max_gap_ms": 1200, "max_fetch_ms": 850, "avg_fetch_ms": 210, "slow_fetches": 0, "decrypt_errors": 0,
    "native_cenc": true, "kind": "clearkey",
    "bitrate_bps": 4200000,
    "watchers": [
      { "user": "ana", "user_id": 2, "ip": "192.168.1.30", "host": "portatil-ana.lan", "client": "VLC/3.0.20", "via": "token API",
        "channel": 12, "channel_name": "La 1 HD", "format": "ts", "kind": "live",
        "since": 1796640000, "bytes": 24056960, "bitrate_bps": 2100000 }
    ]
  }
]
```

- `format`: `ts` o `mp4`. `viewers`: espectadores conectados, incluidas las grabaciones. `bytes`: emitidos por la sesión desde `started`.
- `kind` de la sesión: `clearkey` (DASH descifrado por Jineterr) o `directo` (`ffmpeg` lee la URL y remuxa). Las entradas de catch-up llevan `kind: "catch-up"`, `viewers: 1` y no llevan los contadores de diagnóstico ni `native_cenc`.
- Diagnóstico del origen (se rellena en las sesiones `clearkey`; en `directo` queda a 0): `segments` y `seg_errors` (segmentos descargados y errores), `refreshes` y `refresh_errors` (lecturas de la lista MPD), `skipped` (segmentos perdidos), `max_gap_ms` (mayor espera entre segmentos), `max_fetch_ms` y `avg_fetch_ms` (duración máxima y media de la descarga de un segmento), `slow_fetches` (descargas de más de 1500 ms) y `decrypt_errors` (segmentos ilegibles que se saltaron). `native_cenc`: si el descifrado lo hace Jineterr.
- `bitrate_bps`: bits por segundo enviados en los últimos ~10 s. Solo para administradores; para los demás vale `0`.
- `watchers`: solo para administradores (para los demás, `[]`). `user` es `HDHomeRun (abierto)` para el cliente sin cuenta. `via`: `sesión web`, `token API`, `HDHomeRun abierto` o `Xtream`. `kind`: `live`, `timeshift` o `catchup`. `client` es el User-Agent (máx. 200 caracteres). `host` es el nombre del equipo: el que le haya puesto el administrador con [`POST /api/devices`](#post-apidevices) o, si no, el que dé el servidor de nombres de la red para esa IP (consulta DNS inversa, solo para IPv4 privadas, con caché de 10 minutos); `null` si no hay ninguno. La IP es la del socket: detrás de un proxy inverso, la del proxy. Las grabaciones y la reproducción de grabaciones no aparecen aquí.
- Un usuario con grupos limitados solo recibe las sesiones de canales que puede ver. Las entradas de catch-up solo las reciben los administradores.

### GET /api/history

Historial de visionado, lo más reciente primero. Acceso: administrador. Se escribe cuando el espectador se desconecta (solo si recibió datos). Se borra lo de más de 30 días y se conservan como mucho 50 000 filas.

| Parámetro | Significado |
|---|---|
| `limit` | 1 a 1000 (por defecto 100). |
| `user` | Nombre exacto, sin distinguir mayúsculas. |
| `channel` | Un número = id del canal; si no, un trozo del nombre. |

```json
[ { "id": 7, "user": "ana", "channel_id": 12, "channel": "La 1 HD", "kind": "live", "ip": "192.168.1.20",
    "client": "VLC/3.0", "started_at": 1796640000, "ended_at": 1796643600, "bytes": 912345678 } ]
```

`kind` es `live`, `timeshift` o `catchup`. `host` es el nombre del equipo, como en [`/api/sessions`](#get-apisessions) (resuelto al consultar, no al grabar la fila).

### POST /api/devices

Pone nombre a un equipo por su IP, para reconocerlo en las sesiones y en el historial. Acceso: administrador. Cuerpo `{ "ip": "192.168.1.4", "name": "Plex del salón" }`; `name` vacío o ausente lo quita. Respuesta `204`.

Errores: `400` `dirección IP no válida` o `el nombre del equipo admite hasta 60 caracteres`.

### GET /api/history/top

Canales y usuarios más vistos en los últimos 7 días (hasta 10 de cada), por tiempo total de visionado. Acceso: administrador.

```json
{ "channels": [ { "name": "La 1 HD", "sessions": 12, "seconds": 43200, "bytes": 9123456789 } ],
  "users":    [ { "name": "ana", "sessions": 20, "seconds": 50000, "bytes": 12345678901 } ] }
```

---

## Ajustes

### GET /api/settings

Acceso: administrador.

```json
{ "max_streams": 4, "direct_play": false, "active_streams": 1 }
```

- `max_streams`: máximo global de streams simultáneos (0 = sin límite).
- `direct_play`: si los canales sin ClearKey se redirigen al origen en lugar de pasar por el proxy (`false` por defecto).
- `active_streams`: sesiones del hub abiertas más los streams individuales en curso.

### POST /api/settings

Acceso: administrador. Cada campo es opcional (se pueden guardar por separado); `{}` no cambia nada. Se aplica de inmediato y devuelve lo mismo que el `GET`.

| Campo | Tipo | Significado |
|---|---|---|
| `max_streams` | integer sin signo | 0 a 1000. `0` = sin límite. |
| `direct_play` | boolean | Activa o desactiva la redirección directa. |

Error: `400` `máximo 1000 (0 = sin límite)`; `500` si falla la base de datos.

---

## Copias de seguridad

El servidor hace una copia automática de la base de datos cada 24 horas (comprobando cada hora) y otra antes de cada actualización. Las copias van a la subcarpeta `backups/` del directorio de datos (`--data`, por defecto el directorio actual) con el nombre `jineterr-AAAAMMDDhhmmss.db` (UTC); también se aceptan los nombres antiguos `clearkey-…db`. Se conservan las 10 más recientes, también tras las creadas a mano. Todas las rutas son de administrador.

### GET /api/backups

De la más reciente a la más antigua: `[ { "name": "jineterr-20261207093000.db", "size": 524288 } ]`.

### POST /api/backups

Crea una copia ahora y devuelve `{ "name": "jineterr-20261208101500.db" }`. Si ya existe una con el mismo segundo, devuelve su nombre. `500` con el error si no se puede escribir.

### DELETE /api/backups/{name}

`204`. Errores: `400` `nombre no válido`; `404` sin cuerpo.

### GET /api/backups/{name}/download

Descarga la copia (`application/octet-stream`, `Content-Disposition: attachment`). `404` sin cuerpo si el nombre no es válido o no existe.

### POST /api/backups/{name}/restore

Restaura la base de datos desde una copia guardada. Sustituye toda la base de datos en uso, incluidos usuarios, sesiones y ajustes (por lo que puede cerrar la sesión actual). Respuesta `204`.

Errores: `400` `nombre no válido`; `400` `no es una base de datos válida: …`, `copia dañada: …` o `no parece una copia de Jineterr (falta la tabla …)`.

### POST /api/backup/restore

Restaura desde un archivo subido: el cuerpo es el binario del `.db` descargado antes (máximo 1 GiB). Mismas respuestas y errores que la anterior, más `500` si no se puede escribir el archivo temporal.

---

## Actualización

El servidor consulta la última versión publicada en el repositorio de GitHub (`juanlusoft/jineterr`). La consulta se guarda 15 minutos, salvo que se fuerce. Todas las rutas son de administrador.

### GET /api/update

Parámetro: `force` (boolean; `true` ignora la caché).

```json
{
  "current": "1.2.0", "latest": "1.3.0", "available": true, "installable": true,
  "url": "https://github.com/juanlusoft/jineterr/releases/tag/v1.3.0", "notes": "Texto de la versión…"
}
```

`installable`: la versión publica binario y suma SHA-256 para esta plataforma (Linux x86-64 y arm64). `notes`: hasta 2000 caracteres. Si la consulta a GitHub falla, la respuesta es `200` con `{ "current": "1.2.0", "error": "…" }`, sin `latest`.

### POST /api/update

Instala la última versión publicada y reinicia el servidor. Pasos: consulta GitHub de nuevo; si la versión no es más nueva, `409`; si ya hay una actualización en curso, `409`; hace una copia de la base de datos (si falla, lo registra y continúa); descarga el binario y su `.sha256` (solo de `github.com/juanlusoft/jineterr/releases/download/`) y comprueba la suma; escribe el binario junto al actual y lo ejecuta con `--version`, y solo si responde `jineterr <versión>` sustituye al ejecutable; un segundo después de responder, reinicia el proceso con los mismos argumentos.

Respuesta `{ "version": "1.3.0" }`. Errores: `502` si GitHub no responde; `409` `ya tienes la última versión` o `ya hay una actualización en curso`; `500` si la versión no publica binario para este equipo, la suma no coincide, el binario no arranca o no se puede sustituir el ejecutable (el texto explica el caso).

---

## Robustez

- **Apagado ordenado.** Con `SIGTERM` o `SIGINT` el servidor deja de aceptar conexiones (también en `--hdhr-port`), corta las grabaciones en curso (lo recibido se vuelca al archivo; si se cortan antes de su hora de fin la fila queda `failed` con `interrumpida por el apagado del servidor`), cierra las sesiones del hub (se matan los `ffmpeg` y se borran FIFO y carpetas de timeshift; los espectadores ven el final del flujo), entrega los webhooks pendientes, vuelca el WAL de SQLite y sale con código 0. Todo está acotado a unos 8 s; pasado ese tiempo sale con código 1.
- **Reinicios y caídas.** Al arrancar, toda grabación que siguiera en `recording` pasa a `failed` con `interrumpida por un reinicio`.
- **Bucles de fondo.** Los refrescos automáticos de listas y guías, la copia diaria, el planificador de grabaciones y la pasada del DVR registran un fallo y continúan en la siguiente vuelta; el descubrimiento HDHomeRun (UDP y SSDP) se reinicia a los 5 s si entra en pánico.

---

## Tabla de rutas

114 combinaciones de método y ruta: 107 en el puerto principal y 7 en el de `--hdhr-port`. «Credenciales en la URL» significa usuario y contraseña de Jineterr en la propia URL, con Xtream activado.

| Método | Ruta | Acceso | Puerto |
|---|---|---|---|
| GET | `/` | público | principal |
| GET | `/api/status` | público | principal |
| POST | `/api/setup` | público (sin usuarios) | principal |
| POST | `/api/login` | público | principal |
| POST | `/api/logout` | público | principal |
| GET | `/api/me` | usuario | principal |
| POST | `/api/me/token` | usuario | principal |
| POST | `/api/me/password` | usuario | principal |
| GET | `/api/users` | administrador | principal |
| POST | `/api/users` | administrador | principal |
| PATCH | `/api/users/{id}` | administrador | principal |
| DELETE | `/api/users/{id}` | administrador | principal |
| POST | `/api/users/{id}/password` | administrador | principal |
| GET | `/api/channels` | usuario | principal |
| PATCH | `/api/channels/{id}` | administrador | principal |
| POST | `/api/channels/reorder` | administrador | principal |
| POST | `/api/channels/bulk` | administrador | principal |
| POST | `/api/channels/merge-duplicates` | administrador | principal |
| GET | `/api/channels/{id}/sources` | administrador | principal |
| POST | `/api/channels/{id}/sources` | administrador | principal |
| POST | `/api/channels/{id}/unmerge` | administrador | principal |
| DELETE | `/api/sources/{id}` | administrador | principal |
| POST | `/api/sources/{id}/promote` | administrador | principal |
| GET | `/api/groups` | usuario | principal |
| POST | `/api/groups` | administrador | principal |
| GET | `/api/groups/ranges` | administrador | principal |
| POST | `/api/groups/ranges` | administrador | principal |
| POST | `/api/groups/renumber` | administrador | principal |
| GET | `/api/accounts` | administrador | principal |
| POST | `/api/accounts` | administrador | principal |
| PUT | `/api/accounts/{id}` | administrador | principal |
| DELETE | `/api/accounts/{id}` | administrador | principal |
| POST | `/api/accounts/{id}/refresh` | administrador | principal |
| POST | `/api/accounts/{id}/text` | administrador | principal |
| POST | `/api/m3u/text` | administrador | principal |
| GET | `/api/accounts/{id}/rules` | administrador | principal |
| POST | `/api/accounts/{id}/rules` | administrador | principal |
| GET | `/api/accounts/{id}/rules/preview` | administrador | principal |
| POST | `/api/accounts/{id}/rules/reorder` | administrador | principal |
| PUT | `/api/import-rules/{id}` | administrador | principal |
| DELETE | `/api/import-rules/{id}` | administrador | principal |
| GET | `/api/channels/{id}/guide` | usuario | principal |
| GET | `/api/epg/now` | usuario | principal |
| GET | `/api/guide` | usuario | principal |
| POST | `/api/epg/automap` | administrador | principal |
| GET | `/api/epg/sources` | administrador | principal |
| POST | `/api/epg/sources` | administrador | principal |
| DELETE | `/api/epg/sources/{id}` | administrador | principal |
| POST | `/api/epg/sources/{id}/refresh` | administrador | principal |
| GET | `/stream/{id}` | usuario (o token HDHomeRun abierto) | principal |
| GET | `/play/{id}` | usuario | principal |
| GET | `/api/timeshift/{id}` | usuario | principal |
| GET | `/timeshift/{id}` | usuario | principal |
| GET | `/timeshift/{id}/play` | usuario | principal |
| GET | `/catchup/{id}` | usuario | principal |
| GET | `/catchup/{id}/play` | usuario | principal |
| GET | `/api/recordings` | usuario | principal |
| POST | `/api/recordings` | administrador | principal |
| POST | `/api/recordings/catchup` | administrador | principal |
| DELETE | `/api/recordings/{id}` | administrador | principal |
| POST | `/api/recordings/{id}/stop` | administrador | principal |
| GET | `/recordings/{id}/file` | usuario | principal |
| GET | `/recordings/{id}/play` | usuario | principal |
| GET | `/api/dvr/settings` | administrador | principal |
| POST | `/api/dvr/settings` | administrador | principal |
| GET | `/api/rec-rules` | administrador | principal |
| POST | `/api/rec-rules` | administrador | principal |
| PUT | `/api/rec-rules/{id}` | administrador | principal |
| DELETE | `/api/rec-rules/{id}` | administrador | principal |
| GET | `/playlist.m3u` | usuario | principal |
| GET | `/xmltv.xml` | usuario (o token HDHomeRun abierto) | principal |
| GET | `/hdhr/{token}/{file}` | público (token en la ruta) | principal |
| GET | `/discover.json` | público (si HDHomeRun abierto) | principal |
| GET | `/lineup.json` | público (si HDHomeRun abierto) | principal |
| GET | `/lineup_status.json` | público (si HDHomeRun abierto) | principal |
| GET | `/device.xml` | público (si HDHomeRun abierto) | principal |
| GET | `/lineup.post` | público (si HDHomeRun abierto) | principal |
| POST | `/lineup.post` | público (si HDHomeRun abierto) | principal |
| GET | `/api/hdhr` | administrador | principal |
| POST | `/api/hdhr` | administrador | principal |
| GET | `/api/xtream` | usuario | principal |
| POST | `/api/xtream` | administrador | principal |
| POST | `/api/xtream/probe` | administrador | principal |
| GET | `/player_api.php` | credenciales en la URL | principal |
| GET | `/get.php` | credenciales en la URL | principal |
| GET | `/xmltv.php` | credenciales en la URL | principal |
| GET | `/live/{usuario}/{contraseña}/{id}.ts` | credenciales en la URL | principal |
| GET | `/timeshift/{usuario}/{contraseña}/{minutos}/{inicio}/{id}.ts` | credenciales en la URL | principal |
| GET | `/api/webhooks` | administrador | principal |
| POST | `/api/webhooks` | administrador | principal |
| PUT | `/api/webhooks/{id}` | administrador | principal |
| DELETE | `/api/webhooks/{id}` | administrador | principal |
| POST | `/api/webhooks/{id}/test` | administrador | principal |
| GET | `/api/sessions` | usuario (vista restringida) | principal |
| GET | `/api/history` | administrador | principal |
| POST | `/api/devices` | administrador | principal |
| GET | `/api/history/top` | administrador | principal |
| GET | `/api/settings` | administrador | principal |
| POST | `/api/settings` | administrador | principal |
| GET | `/api/backups` | administrador | principal |
| POST | `/api/backups` | administrador | principal |
| DELETE | `/api/backups/{name}` | administrador | principal |
| GET | `/api/backups/{name}/download` | administrador | principal |
| POST | `/api/backups/{name}/restore` | administrador | principal |
| POST | `/api/backup/restore` | administrador | principal |
| GET | `/api/update` | administrador | principal |
| POST | `/api/update` | administrador | principal |
| GET | `/discover.json` | público (si HDHomeRun abierto) | `--hdhr-port` |
| GET | `/lineup.json` | público (si HDHomeRun abierto) | `--hdhr-port` |
| GET | `/lineup_status.json` | público (si HDHomeRun abierto) | `--hdhr-port` |
| GET | `/device.xml` | público (si HDHomeRun abierto) | `--hdhr-port` |
| GET | `/lineup.post` | público (si HDHomeRun abierto) | `--hdhr-port` |
| POST | `/lineup.post` | público (si HDHomeRun abierto) | `--hdhr-port` |
| GET | `/stream/{id}` | usuario (o token HDHomeRun abierto) | `--hdhr-port` |
