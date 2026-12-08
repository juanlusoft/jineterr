# API HTTP de Jineterr

Referencia de la API HTTP del servidor Jineterr. Está escrita a partir del código fuente (`src/main.rs` y los módulos que usa), no del README.

- **URL base:** `http://HOST:9192` (el puerto por defecto es 9192; `--port` lo cambia).
- **Formato:** JSON, salvo que el endpoint indique otra cosa (HTML, M3U, XMLTV, MPEG-TS, MP4, binarios).
- **Errores:** el código HTTP con un cuerpo de texto plano que explica el motivo. Algunos endpoints devuelven solo el código, sin cuerpo; en cada uno se indica con «sin cuerpo». Si un cuerpo JSON no tiene la forma esperada, o falta un parámetro obligatorio o tiene un tipo incorrecto, la respuesta la genera el extractor de axum; el código no fija su estado ni su texto.
- **Tiempos:** los campos de fecha y hora (`start`, `stop`, `last_refresh`, etc.) son enteros en segundos Unix (UTC).
- **Canales:** `{id}` es el identificador numérico interno del canal, cuenta, fuente, usuario o grabación según el endpoint.

## Autenticación

Las rutas protegidas pasan por el middleware `require_auth`. Acepta tres formas de identificarse, y se prueban en este orden; gana la primera que corresponda a un usuario:

1. **Cookie de sesión** `ck_session=<valor>`. La fijan `POST /api/login` y `POST /api/setup`. Caduca a los 30 días. Es `HttpOnly`, `SameSite=Strict`, `Path=/`, y lleva `Secure` si la petición llegó por HTTPS (según `X-Forwarded-Proto`).
2. **Cabecera** `Authorization: Bearer TOKEN`.
3. **Parámetro de consulta** `?token=TOKEN`.

En las formas 2 y 3, `TOKEN` puede ser el token personal del usuario (`api_token`) o un token de sesión. Si ninguna se resuelve a un usuario, la respuesta es `401` con el texto `no autenticado`.

### Token personal

Cada usuario tiene un token personal (`api_token`), que sirve para usar la API sin cookie (por ejemplo, para la playlist de reproductores). Se obtiene con `GET /api/me`. Se puede sustituir por uno nuevo con `POST /api/me/token`; el anterior deja de funcionar.

### Token del HDHomeRun abierto

Cuando el administrador activa el HDHomeRun abierto (`POST /api/hdhr` con `open: true`), existe un token propio del servidor. Solo sirve en dos rutas, `/stream/{id}` y `/xmltv.xml`, y únicamente como parámetro `?token=`. No vale para ninguna otra ruta de la API. Ninguna respuesta JSON lo muestra; aparece dentro de las URL de `/lineup.json` del HDHomeRun abierto. El administrador puede cambiarlo con `POST /api/hdhr` y `regenerate_token: true`.

### Roles

- **Público:** sin autenticación.
- **Usuario:** cualquier usuario con sesión o token válido.
- **Administrador:** usuario con `admin = true`. Los endpoints de administrador responden `403` (`solo para administradores`) si el usuario no lo es; los que no tienen cuerpo responden `403` sin texto.

### Cabeceras de proxy

Para construir las URL que se devuelven al cliente (playlist, lineup de HDHomeRun, `address`), el servidor usa `X-Forwarded-Proto` y `X-Forwarded-Host` si existen, y si no, la cabecera `Host`.

---

## Estado y acceso

### GET /

Devuelve la interfaz web (HTML embebido en el binario).

Acceso: público

Respuesta: `text/html`.

### GET /api/status

Indica si hay que crear el primer usuario y la versión del servidor.

Acceso: público

Respuesta:

```json
{ "setup_needed": false, "version": "1.4.2" }
```

- `setup_needed`: `true` mientras no exista ningún usuario.
- `version`: versión del paquete (`CARGO_PKG_VERSION`).

### POST /api/setup

Crea el primer usuario, que siempre es administrador, e inicia sesión. Solo funciona mientras no haya ningún usuario.

Acceso: público (solo si no hay usuarios)

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `username` | string | sí | 1 a 64 caracteres: letras, números o `. _ - @`. |
| `password` | string | sí | Al menos 6 caracteres y como máximo 256 bytes. |

Respuesta `200` con la cookie `ck_session` y el cuerpo:

```json
{ "username": "admin", "admin": true }
```

Errores:

- `409`: `ya hay usuarios configurados`.
- `400`: `usuario no válido (letras, números, . _ - @)` o `la contraseña debe tener al menos 6 caracteres`.

### POST /api/login

Inicia sesión y devuelve la cookie `ck_session`.

Acceso: público

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `username` | string | sí | Nombre de usuario. |
| `password` | string | sí | Contraseña. |

Respuesta `200` con la cookie `ck_session` y el cuerpo:

```json
{ "username": "juan", "admin": true }
```

Errores:

- `401`: `usuario o contraseña incorrectos`. Un fallo tarda 600 ms en responder. Si el nombre de usuario no tiene un formato válido, la respuesta es la misma (también con 600 ms), pero ese intento no cuenta para el límite.
- `429`: `demasiados intentos, espera unos minutos`. Límite por la pareja IP + usuario (el nombre se compara en minúsculas): tras 10 fallos, y durante 300 s desde el primer fallo de la ventana, cualquier intento de esa pareja responde `429` sin comprobar la contraseña. Un inicio de sesión correcto borra el contador. La IP es la de la conexión TCP (el servidor no mira `X-Forwarded-For`). Si el registro de intentos está lleno (4096 entradas) y no hay entradas caducadas, las parejas nuevas no se registran.

### POST /api/logout

Cierra la sesión de la cookie, si la hay, y caduca la cookie. No exige sesión.

Acceso: público

Respuesta: `204` sin cuerpo, con `Set-Cookie: ck_session=; Max-Age=0`.

---

## Cuenta propia

### GET /api/me

Datos del usuario de la sesión, incluido su token personal.

Acceso: usuario

Respuesta:

```json
{ "id": 1, "username": "juan", "admin": true, "api_token": "TOKEN", "timeshift_minutes": 60 }
```

- `timeshift_minutes`: ventana de timeshift con la que arrancó el servidor (`--timeshift-minutes`). `0` si está desactivado.

### POST /api/me/token

Genera un token personal nuevo y sustituye al anterior.

Acceso: usuario

Respuesta:

```json
{ "api_token": "NUEVO_TOKEN" }
```

### POST /api/me/password

Cambia la contraseña del usuario de la sesión. El código no cierra las demás sesiones abiertas de ese usuario.

Acceso: usuario

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `old` | string | sí | Contraseña actual. |
| `new` | string | sí | Contraseña nueva (mismas reglas que en `POST /api/setup`). |

Respuesta: `204` sin cuerpo.

Errores:

- `401`: `contraseña actual incorrecta`.
- `400`: si la nueva no cumple las reglas de contraseña.

---

## Usuarios

### GET /api/users

Lista los usuarios. No incluye el hash de la contraseña ni el token personal.

Acceso: administrador

Respuesta:

```json
[
  { "id": 1, "username": "juan", "admin": true, "max_streams": 0, "expires_at": null, "groups": [] },
  { "id": 2, "username": "ana", "admin": false, "max_streams": 2, "expires_at": 1798761599, "groups": ["Cine"] }
]
```

- `max_streams`: streams simultáneos permitidos al usuario (0 = sin límite). Cuentan los directos, el timeshift y el catch-up; al pasarse, la reproducción responde `503` con un texto que empieza por `límite`.
- `expires_at`: segundos Unix a partir de los cuales la cuenta deja de valer (`null` = nunca). Una cuenta caducada no puede entrar y sus sesiones y tokens de API dejan de funcionar.
- `groups`: grupos de canales que el usuario puede ver (vacío = todos). Se aplica a la lista de canales, la guía, `playlist.m3u`, `xmltv.xml`, HDHomeRun, `/stream`, `/play`, `/timeshift`, `/catchup` y las grabaciones; un canal fuera de la lista responde `404`. Los administradores lo ven todo.

### POST /api/users

Crea un usuario.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `username` | string | sí | Mismas reglas que en `POST /api/setup`. |
| `password` | string | sí | Mismas reglas que en `POST /api/setup`. |
| `admin` | boolean | no | Por defecto `false`. |
| `max_streams` | integer | no | 0 a 1000. Por defecto 0. |
| `expires_at` | integer | no | Segundos Unix. Por defecto sin caducidad. |
| `groups` | string[] | no | Grupos visibles. Por defecto todos. |

Respuesta:

```json
{ "id": 3 }
```

Errores:

- `400`: usuario o contraseña no válidos.
- `409`: `el usuario ya existe`.

### PATCH /api/users/{id}

Cambia los límites de un usuario. Cada campo es opcional: el que falta no se toca.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Significado |
|---|---|---|
| `max_streams` | integer | 0 a 1000 (0 = sin límite). |
| `expires_at` | integer o `null` | Segundos Unix; `null` quita la caducidad. |
| `groups` | string[] | Grupos visibles; `[]` = todos. |

Respuesta: `204` sin cuerpo.

Errores:

- `400`: valores fuera de rango.
- `404`: `usuario no encontrado`.
- `409`: `no se puede caducar al último administrador activo` (caducidad en el pasado sobre el único administrador sin caducar).

### DELETE /api/users/{id}

Borra un usuario. Al borrarlo se borran también sus sesiones (clave externa con `ON DELETE CASCADE`).

Acceso: administrador

Respuesta: `204` sin cuerpo.

Errores:

- `400`: `no puedes borrarte a ti mismo`.
- `404`: sin cuerpo, si el usuario no existe.

### POST /api/users/{id}/password

Cambia la contraseña de cualquier usuario. Solo valida la contraseña (la regla de longitud), no el nombre de usuario.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `password` | string | sí | Nueva contraseña (al menos 6 caracteres, máximo 256 bytes). |

Respuesta: `204` sin cuerpo.

Errores:

- `400`: `la contraseña debe tener al menos 6 caracteres`.
- `404`: sin cuerpo, si el usuario no existe.

---

## Canales y fuentes

### GET /api/channels

Lista todos los canales, también los desactivados.

Acceso: usuario. Para los usuarios que no son administradores, el campo `url` llega vacío (es la URL de origen, que puede llevar credenciales del operador).

Respuesta (array de canales):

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
    "extra_sources": 1
  }
]
```

- `has_key`: indica si el canal tiene clave ClearKey. La clave en sí nunca se expone.
- `catchup_days`: días de catch-up del canal (`null` si no tiene).
- `has_catchup`: si el canal tiene plantilla de catch-up. La plantilla no se expone.
- `extra_sources`: número de fuentes alternativas (manuales y fusionadas).

### PATCH /api/channels/{id}

Cambia el nombre, el grupo, el logo, el número, el estado o el identificador de guía de un canal. Solo se modifican los campos enviados. Los campos `name`, `group` y `logo` quedan marcados como editados a mano.

Acceso: administrador (`403` sin cuerpo para los demás).

Cuerpo (JSON), todos opcionales:

| Campo | Tipo | Significado |
|---|---|---|
| `name` | string | Nombre del canal. |
| `group` | string | Grupo del canal. |
| `logo` | string | URL del logo. |
| `number` | integer | Número del canal. `0` o negativo lo quita. |
| `enabled` | boolean | Activo o no. |
| `epg_id` | string | Identificador en la guía. Vacío lo quita. |

Respuesta: `204` sin cuerpo.

Errores: `404` sin cuerpo, si el canal no existe.

### POST /api/channels/reorder

Reordena los canales. Los ids indicados pasan a ocupar las primeras posiciones, en ese orden.

Acceso: administrador (`403` sin cuerpo para los demás).

Cuerpo (JSON): array de ids de canal.

```json
[12, 3, 7]
```

Respuesta: `204` sin cuerpo.

### POST /api/channels/merge-duplicates

Fusiona canales habilitados que tienen el mismo nombre normalizado. El primero (por posición e id) queda como principal y los demás pasan a ser fuentes alternativas ocultas.

Acceso: administrador

Respuesta:

```json
{ "merged": 4, "groups": ["La 1 HD (3 fuentes)", "Eurosport 1 (2 fuentes)"] }
```

- `merged`: número de canales fusionados.
- `groups`: grupos formados, con el nombre del principal y el número de fuentes.

### GET /api/channels/{id}/sources

Lista las fuentes de un canal, en orden de prioridad: la principal, las fusionadas y las manuales.

Acceso: administrador

Respuesta:

```json
[
  { "id": null, "kind": "primary", "label": "Principal", "host": "origen.example", "has_key": true },
  { "id": 7, "kind": "manual", "label": "Respaldo", "host": "otro.example", "has_key": false }
]
```

- `kind`: `primary`, `merged` o `manual`.
- `id`: solo en las fuentes manuales; `null` en las demás.
- `host`: solo el nombre de host de la URL. La URL completa y la clave no se muestran.

### POST /api/channels/{id}/sources

Añade una fuente alternativa manual a un canal.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `url` | string | sí | Debe empezar por `http://` o `https://`. |
| `key` | string | no | Clave ClearKey en formato `KID:KEY`; varias, separadas por comas (`KID:KEY,KID:KEY`), o el JSON de inputstream.adaptive. Vacía equivale a no enviarla. |
| `label` | string | no | Etiqueta. Por defecto vacía. |

Respuesta:

```json
{ "id": 7 }
```

Errores:

- `400`: `la URL debe empezar por http:// o https://`.
- `400`: `clave ClearKey no válida (KID:KEY)`.
- `404`: `canal no encontrado`.

### POST /api/channels/{id}/unmerge

Separa los canales que se fusionaron en el canal indicado.

Acceso: administrador

Respuesta:

```json
{ "separados": 2 }
```

`separados` es el número de canales que vuelven a ser independientes.

### DELETE /api/sources/{id}

Borra una fuente manual. Las fuentes principales y fusionadas no tienen `id` de este tipo y no se pueden borrar con este endpoint.

Acceso: administrador (`403` sin cuerpo para los demás).

Respuesta: `204` sin cuerpo. `404` sin cuerpo si no existe.

### POST /api/sources/{id}/promote

Intercambia una fuente manual con la principal del canal: la manual pasa a ser la principal y la principal pasa a ser manual.

Acceso: administrador (`403` sin cuerpo para los demás).

Respuesta: `204` sin cuerpo. `404` sin cuerpo si no existe.

---

## Listas M3U (cuentas)

Una cuenta agrupa los canales de una lista M3U. Si tiene URL y `refresh_hours` mayor que 0, el servidor la vuelve a descargar cuando vence ese intervalo; el servidor comprueba los vencimientos cada 15 minutos. Una cuenta de texto pegado no tiene URL y solo se actualiza con `POST /api/accounts/{id}/text`.

Las descargas tienen un tope de 64 MB.

### GET /api/accounts

Lista las cuentas.

Acceso: administrador (las URL suelen llevar credenciales del operador).

Respuesta:

```json
[
  {
    "id": 1,
    "name": "Operador X",
    "url": "https://operador.example/lista.m3u",
    "refresh_hours": 12,
    "last_refresh": 1796630000,
    "channels": 245
  }
]
```

`url` es `null` en cuentas de texto pegado.

### POST /api/accounts

Crea una cuenta y sincroniza sus canales.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | sí | Nombre de la cuenta. |
| `url` | string | no | URL de la lista. Se guarda para refrescarla después. |
| `text` | string | no | Contenido M3U ya descargado. |
| `refresh_hours` | integer | no | Horas entre refrescos automáticos. Por defecto `0` (sin refresco). |

Si se envían `text` y `url`, la importación usa `text` y la URL se guarda igualmente. Si la lista no tiene canales, no se crea la cuenta.

Respuesta:

```json
{ "id": 3, "result": { "added": 120, "updated": 0, "removed": 0 } }
```

Errores:

- `400`: `indica url o text`.
- `400`: `no se encontraron canales en la lista`.
- `502`: si la descarga falla (el texto es el error de red, o `la descarga supera el máximo de 64 MB`).

### DELETE /api/accounts/{id}

Borra la cuenta. Sus canales se borran en cascada (clave externa con `ON DELETE CASCADE`).

Acceso: administrador (`403` sin cuerpo para los demás).

Respuesta: `204` sin cuerpo. `404` sin cuerpo si no existe.

### POST /api/accounts/{id}/refresh

Vuelve a descargar la URL de la cuenta y sincroniza sus canales. Los cambios manuales de los canales se respetan.

Acceso: administrador

Respuesta: `SyncResult`, con `added`, `updated` y `removed`:

```json
{ "added": 2, "updated": 240, "removed": 0 }
```

Errores:

- `404`: `cuenta no encontrada`.
- `400`: `la cuenta no tiene URL (lista pegada)`.
- `400`: `no se encontraron canales en la lista`.
- `502`: si la descarga falla.

### POST /api/accounts/{id}/text

Sincroniza una cuenta de texto pegado con una lista M3U nueva. El cuerpo es el texto M3U en crudo, no JSON. El límite de tamaño es de 32 MiB.

Acceso: administrador

Respuesta: `SyncResult`, como en el endpoint anterior.

Errores:

- `404`: `cuenta no encontrada`.
- `400`: `la cuenta tiene URL: usa «Refrescar»`.
- `400`: `no se encontraron canales en la lista`.

### POST /api/m3u/text

Endpoint de compatibilidad: pega una lista M3U en la cuenta «Manual». Si esa cuenta no existe, la crea. El cuerpo es el texto M3U en crudo. Como este endpoint no fija un límite propio, aplica el límite por defecto de axum, que es menor que el de `POST /api/accounts/{id}/text`; para listas grandes usa ese.

Acceso: administrador

Respuesta:

```json
{ "channels": 120, "result": { "added": 120, "updated": 0, "removed": 0 } }
```

`channels` es `added + updated`.

Errores: `400` con `no se encontraron canales en la lista`.

---

## Guía (EPG)

Las guías son fuentes XMLTV, en crudo o comprimidas en gzip. Cada canal se enlaza con una guía por su `epg_id`. Al importar una guía, el servidor enlaza automáticamente los canales que todavía no tienen `epg_id`.

Las descargas de guía tienen un tope de 256 MB (comprimidas).

### GET /api/channels/{id}/guide

Programas de un canal entre `back` horas atrás y `hours` horas adelante, contadas desde ahora.

Acceso: usuario

Parámetros de consulta:

| Nombre | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `hours` | integer | no | Horas hacia adelante. Por defecto `24`, acotado a 1–168. |
| `back` | integer | no | Horas hacia atrás. Por defecto `0`, acotado a 0–168. |

Respuesta (array de programas):

```json
[
  { "channel": "la1.es", "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "Resumen de la jornada." }
]
```

- `channel` es la clave de guía del canal (su `epg_id`), no el id del canal.
- El campo `desc` no se recorta en este endpoint.
- Si el canal no tiene clave de guía, la respuesta es `[]`.

Errores: `404`: `canal no encontrado`.

### GET /api/epg/now

Programa actual y siguiente de cada canal que tiene guía.

Acceso: usuario

Respuesta (objeto con el id del canal como clave):

```json
{
  "12": {
    "now": { "channel": "la1.es", "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "" },
    "next": { "channel": "la1.es", "start": 1796643600, "stop": 1796645400, "title": "El tiempo", "desc": "" }
  }
}
```

`now` o `next` valen `null` si no hay programa. Los canales sin guía no aparecen.

### GET /api/guide

Programación de todos los canales en una ventana de tiempo.

Acceso: usuario

Parámetros de consulta:

| Nombre | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `from` | integer | no | Inicio de la ventana (segundos Unix). Por defecto, una hora antes de ahora. |
| `to` | integer | no | Fin de la ventana. Por defecto `from + 6 h`. Se acota a `from + 24 h` y tiene un mínimo de `from + 60 s`. |

Respuesta (objeto con el id del canal como clave):

```json
{
  "12": [
    { "start": 1796640000, "stop": 1796643600, "title": "Telediario", "desc": "Resumen de la jornada." }
  ]
}
```

- Solo aparecen los canales que tienen programas en la ventana.
- `desc` se recorta a 400 caracteres.
- La respuesta incluye también los canales desactivados.

### POST /api/epg/automap

Enlaza los canales sin `epg_id` con la guía, por coincidencia exacta del identificador o del nombre normalizado. No toca los canales enlazados a mano.

Acceso: administrador

Respuesta:

```json
{
  "matched": 40,
  "already": 85,
  "approx": ["Canal X → canal.x"],
  "unmatched": ["Canal Y"]
}
```

- `approx`: enlaces por semejanza (no exactos), para revisar.
- `unmatched`: canales que no se pudieron enlazar.

### GET /api/epg/sources

Lista las fuentes de guía. La URL se muestra porque puede llevar credenciales.

Acceso: administrador

Respuesta:

```json
[
  {
    "id": 1,
    "name": "Guía España",
    "url": "https://guia.example/epg.xml.gz",
    "refresh_hours": 12,
    "last_refresh": 1796630000,
    "programmes": 18234
  }
]
```

`url` es `null` en las guías de texto pegado.

### POST /api/epg/sources

Crea una fuente de guía e importa su contenido. Si la importación falla, la fuente no se conserva.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | sí | Nombre de la fuente. |
| `url` | string | no | URL de la guía. Se guarda para refrescarla después. |
| `text` | string | no | Contenido XMLTV en crudo. Si se envía, se usa en lugar de descargar. |
| `refresh_hours` | integer | no | Horas entre refrescos automáticos. Por defecto `0`. |

Si se envían `text` y `url`, la importación usa `text` y la URL se guarda igualmente.

Respuesta:

```json
{ "id": 2, "programmes": 18234 }
```

Errores:

- `400`: `indica url o text`.
- `400`: `el XMLTV no contiene programas`, o el error de lectura del XML.
- `502`: si la descarga falla (incluido `la descarga supera el máximo de 256 MB`).

### DELETE /api/epg/sources/{id}

Borra la fuente. Sus programas y canales de guía se borran en cascada.

Acceso: administrador (`403` sin cuerpo para los demás).

Respuesta: `204` sin cuerpo. `404` sin cuerpo si no existe.

### POST /api/epg/sources/{id}/refresh

Vuelve a descargar la guía y sustituye sus programas. Al terminar, enlaza los canales que sigan sin `epg_id`.

Acceso: administrador

Respuesta:

```json
{ "programmes": 18200 }
```

Errores:

- `404`: `fuente no encontrada`.
- `400`: `la fuente no tiene URL`.
- `400`: error de lectura del XML.
- `502`: si la descarga falla.

---

## Grupos

### GET /api/groups

Lista los grupos de canales (sin contar los fusionados), con el total de canales y los activos.

Acceso: usuario

Respuesta:

```json
[ { "name": "Deportes", "total": 34, "enabled": 30 } ]
```

Ordenado por nombre sin distinguir mayúsculas.

### POST /api/groups

Activa o desactiva todos los canales de un grupo. El estado se recuerda: los canales nuevos de ese grupo que lleguen en futuras importaciones nacen con ese mismo estado.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `name` | string | sí | Nombre del grupo. |
| `enabled` | boolean | sí | `true` para activar, `false` para desactivar. |

Respuesta:

```json
{ "canales": 34 }
```

`canales` es el número de canales afectados.

---

## Reproducción (streams, catch-up, timeshift)

Los streams se sirven a través de un hub que comparte la misma sesión entre varios espectadores del mismo canal y formato. Los límites de streams simultáneos se configuran en `POST /api/settings`. Cuando se alcanza el límite, los endpoints que lo comprueban responden `503` con el texto `límite de N streams simultáneos alcanzado`.

En los endpoints de stream, un canal desactivado responde `404`. Para canales sin fuentes con clave ClearKey, `/stream/{id}` y `/play/{id}` no pasan por el proxy: responden `307` con `Location` igual a la URL de origen del canal.

### GET /stream/{id}

Emite el canal como MPEG-TS (`video/mp2t`), en directo.

Acceso: usuario. También sirve el token del HDHomeRun abierto, con `?token=`.

Parámetros de consulta: `token` (solo si se identifica con token en la URL).

Respuesta: flujo MPEG-TS.

Errores:

- `404`: `canal no encontrado` (no existe o está desactivado).
- `307`: si el canal no tiene fuentes de proxy. `Location` es la URL de origen del canal.
- `503`: límite de streams alcanzado.
- `502`: si el origen falla al abrirse.

### GET /play/{id}

Igual que `/stream/{id}`, pero en MP4 fragmentado (`video/mp4`), para reproducirlo en el navegador. No acepta el token del HDHomeRun abierto.

Acceso: usuario

Errores: los mismos que `/stream/{id}`.

### GET /catchup/{id}

Emite un tramo pasado del canal como MPEG-TS. La URL de origen se construye a partir de la plantilla de catch-up de la lista M3U.

Acceso: usuario

Parámetros de consulta:

| Nombre | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `start` | integer | sí | Inicio del tramo (segundos Unix). |
| `end` | integer | sí | Fin del tramo (segundos Unix). |
| `offset` | integer | no | Segundos que se saltan desde `start`. No negativo. |

Reglas de validación (`check_range`):

- El fin se recorta a «ahora menos 30 s».
- La duración no puede superar 6 horas.
- El inicio no puede ser anterior a «ahora menos `catchup_days`» (por defecto 7 días, acotado a 1–400).

Errores:

- `404`: `canal no encontrado`.
- `400`: `este canal no tiene catch-up con ClearKey`.
- `400`: `el programa todavía no ha emitido nada que ver`.
- `400`: `máximo 6 horas por petición`.
- `400`: `fuera del límite del operador (N días)`.
- `503`: límite de streams alcanzado.
- `502`: si el origen falla al abrirse.

### GET /catchup/{id}/play

Igual que `/catchup/{id}`, pero en MP4 fragmentado para el navegador. Mismos parámetros y errores.

Acceso: usuario

### GET /api/timeshift/{id}

Estado del timeshift de un canal.

Acceso: usuario

Respuesta:

```json
{ "window": 3600, "available": 1234 }
```

- `window`: ventana configurada, en segundos (`--timeshift-minutes` × 60). `0` si está desactivado.
- `available`: segundos disponibles hacia atrás en el buffer del canal. `0` si el canal no tiene sesión activa.

### GET /timeshift/{id}

Emite el canal como MPEG-TS, empezando `back` segundos atrás y siguiendo en directo. Requiere que el timeshift esté activado y que el canal tenga clave ClearKey.

Acceso: usuario

Parámetros de consulta:

| Nombre | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `back` | integer | no | Segundos hacia atrás. Por defecto `0`, acotado a `[0, window]`. |

Errores:

- `404`: `el timeshift está desactivado (arranca con --timeshift-minutes N)`.
- `404`: `canal no encontrado`.
- `400`: `el timeshift solo funciona con canales ClearKey (los demás no pasan por el proxy)`.
- `503`: límite de streams alcanzado.
- `502`: si el origen falla al abrirse.

### GET /timeshift/{id}/play

Igual que `/timeshift/{id}`, pero remuxado a MP4 fragmentado con `ffmpeg` (debe estar en el `PATH` del sistema), para el navegador.

Acceso: usuario

Parámetros: `back`, igual que en `/timeshift/{id}`.

Errores: los de `/timeshift/{id}`, más `503` si no hay hueco de stream y `500` si no se puede lanzar `ffmpeg` (el texto es el error del sistema).

---

## Grabaciones

Las grabaciones se programan con un intervalo de inicio y fin. Duran como máximo 12 horas. Su estado es uno de `scheduled`, `recording`, `done`, `failed`, `missed` o `stopped`. El servidor las gestiona con un planificador interno.

### GET /api/recordings

Lista todas las grabaciones, de todos los usuarios.

Acceso: usuario

Respuesta:

```json
[
  {
    "id": 4,
    "channel_id": 12,
    "channel_name": "La 1 HD",
    "title": "Telediario",
    "start": 1796640000,
    "stop": 1796641800,
    "status": "done",
    "file": "rec-4.ts",
    "size": 1024000,
    "error": null
  }
]
```

- `file`: nombre del archivo en el servidor, o `null` si todavía no existe.
- `size`: tamaño en bytes.
- `error`: mensaje de error si la grabación falló, o `null`.

### POST /api/recordings

Programa una grabación.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `channel_id` | integer | sí | Id del canal. |
| `start` | integer | sí | Inicio (segundos Unix). Un valor negativo se toma como `0`. |
| `stop` | integer | sí | Fin (segundos Unix). |
| `title` | string | no | Título. Si está vacío, se usa el nombre del canal. |

Respuesta:

```json
{ "id": 5 }
```

Errores:

- `404`: `canal no encontrado`.
- `400`: `el intervalo no es válido o ya terminó` (fin anterior o igual al inicio, o fin en el pasado).
- `400`: `máximo 12 horas por grabación`.
- `403`: `solo para administradores`.

### DELETE /api/recordings/{id}

Detiene la grabación si está en curso, borra su registro y, medio segundo después, borra el archivo.

Acceso: administrador (`403` sin cuerpo para los demás).

Respuesta: `204` sin cuerpo. `404` sin cuerpo si no existe.

### POST /api/recordings/{id}/stop

Detiene una grabación en curso.

Acceso: administrador

Respuesta: `204` sin cuerpo.

Errores: `409`: `la grabación no está en curso`.

### GET /recordings/{id}/file

Sirve el archivo grabado como `video/mp2t`. Usa `ServeFile` de tower-http, que atiende peticiones de rango (`Range`).

Acceso: usuario

Errores:

- `404`: `grabación no encontrada`.
- `404`: `todavía no hay archivo`.
- `404`: `el archivo ya no existe`.

### GET /recordings/{id}/play

Remuxa la grabación a MP4 fragmentado con `ffmpeg` (`-c copy`), al vuelo, para el navegador.

Acceso: usuario

Errores:

- Los de `/recordings/{id}/file`.
- `503`: límite de streams alcanzado.
- `500`: si no se puede lanzar `ffmpeg` (el texto es el error del sistema).

---

## Salidas para reproductores (playlist.m3u, xmltv.xml, HDHomeRun)

Solo se listan los canales habilitados. El parámetro `group` admite varios grupos separados por comas, sin distinguir mayúsculas.

### GET /playlist.m3u

Lista M3U de los canales habilitados. Cada URL de stream lleva el token personal de quien pide la lista, en `?token=`.

Acceso: usuario

Parámetros de consulta: `group` (opcional).

Respuesta `audio/x-mpegurl`:

```
#EXTM3U
#EXTINF:-1 tvg-id="la1.es" tvg-chno="1" tvg-logo="https://logos.example/la1.png" group-title="Generalistas",La 1 HD
http://192.168.1.20:9192/stream/12?token=TOKEN
```

- `tvg-id` es la clave de guía del canal. Si el canal no tiene, se usa `jineterr.{id}`.
- La lista contiene el token personal. Trátala como una credencial.

### GET /xmltv.xml

Guía XMLTV de los canales habilitados. Incluye los programas reales desde 6 horas atrás hasta 7 días adelante. Los canales sin programación real reciben bloques fijos de 3 horas con el nombre del canal y la descripción `Sin guía disponible`.

Acceso: usuario. También sirve el token del HDHomeRun abierto, con `?token=`.

Parámetros de consulta: `group` (opcional).

Respuesta `application/xml; charset=utf-8`.

### GET /hdhr/{token}/{file}

Emulación de un HDHomeRun para un usuario concreto. El token de la ruta es el token personal del usuario. Las URL de stream que devuelve llevan ese mismo token en `?token=`.

Acceso: público (el token va en la ruta).

Valores de `{file}` atendidos: `discover.json`, `lineup_status.json`, `lineup.json`, `device.xml` y `lineup.post`. Cualquier otro nombre responde `404` sin cuerpo.

Errores:

- `401`: `token no válido`.
- `404`: sin cuerpo, si `{file}` no es uno de los anteriores.

Las respuestas por `{file}` son las mismas que las de las rutas raíz, descritas abajo.

### GET /discover.json

Descripción del dispositivo HDHomeRun.

Acceso: público, pero solo responde si el HDHomeRun abierto está activado (si no, `404` con el texto `HDHomeRun abierto desactivado (actívalo en el panel)`).

Respuesta:

```json
{
  "FriendlyName": "Jineterr",
  "Manufacturer": "Silicondust",
  "ModelNumber": "HDHR5-4US",
  "FirmwareName": "hdhomerun5_atsc",
  "FirmwareVersion": "20230101",
  "DeviceID": "1A2B3C4D",
  "DeviceAuth": "jineterr",
  "TunerCount": 4,
  "BaseURL": "http://192.168.1.20:9192",
  "LineupURL": "http://192.168.1.20:9192/lineup.json"
}
```

`TunerCount` es el máximo de streams (entre 1 y 8), o `4` si no hay límite configurado.

### GET /lineup.json

Lista de canales habilitados como sintonizadores HDHomeRun. Acepta `group`.

Acceso: público, con la misma condición que `/discover.json`.

Respuesta:

```json
[
  {
    "GuideNumber": "1",
    "GuideName": "La 1 HD",
    "HD": 1,
    "VideoCodec": "H264",
    "AudioCodec": "AAC",
    "URL": "http://192.168.1.20:9192/stream/12?token=TOKEN"
  }
]
```

`GuideNumber` es el número del canal, o su posición en la lista si no tiene número. El token de `URL` es el del HDHomeRun abierto en la raíz, y el token personal en `/hdhr/{token}/lineup.json`.

### GET /lineup_status.json

Estado de búsqueda de canales.

Acceso: público, con la misma condición que `/discover.json`.

Respuesta:

```json
{ "ScanInProgress": 0, "ScanPossible": 1, "Source": "Antenna", "SourceList": ["Antenna", "Cable"] }
```

`Source` es el tipo de fuente configurado en `POST /api/hdhr`.

### GET /device.xml

Descripción UPnP del dispositivo (`application/xml`).

Acceso: público, con la misma condición que `/discover.json`.

### GET /lineup.post

Respuesta a la petición de escaneo de Plex. No hace nada: la lista ya está preparada.

Acceso: público, con la misma condición que `/discover.json`.

Respuesta: `200` sin cuerpo.

### POST /lineup.post

Igual que `GET /lineup.post`.

Acceso: público, con la misma condición que `/discover.json`.

Respuesta: `200` sin cuerpo.

### GET /api/hdhr

Configuración del HDHomeRun.

Acceso: administrador

Respuesta:

```json
{
  "open": false,
  "source": "Antenna",
  "device_id": "1A2B3C4D",
  "address": "http://192.168.1.20:9192",
  "udp_discovery": true
}
```

- `open`: si el HDHomeRun abierto está activo.
- `source`: `Antenna` o `Cable`.
- `device_id`: identificador de 8 dígitos hexadecimales.
- `address`: URL base tal como la ve el cliente que hace la petición.
- `udp_discovery`: si el servidor pudo abrir el puerto UDP 65001 para el descubrimiento.

### POST /api/hdhr

Cambia la configuración del HDHomeRun. Todos los campos son opcionales.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `open` | boolean | no | Activa o desactiva el HDHomeRun abierto. |
| `source` | string | no | `Antenna` o `Cable`. Cualquier otro valor se ignora sin error. |
| `regenerate_token` | boolean | no | Si es `true`, genera un token nuevo para el HDHomeRun abierto. Por defecto `false`. |

Respuesta: la misma que `GET /api/hdhr`.

Puerto HDHomeRun extra (`--hdhr-port`): si el servidor arranca con `--hdhr-port N`, también escucha en ese puerto con un router mínimo. Sirve las rutas raíz de HDHomeRun (`/discover.json`, `/lineup.json`, `/lineup_status.json`, `/device.xml` y `/lineup.post`, con las mismas condiciones) y `GET /stream/{id}`, que exige autenticación normal (cookie, Bearer, `?token=` o el token del HDHomeRun abierto). Cualquier otra ruta responde `404`. Estas rutas aparecen en la tabla final con la columna «Puerto» marcada.

---

## Ajustes

### GET /api/settings

Límite de streams simultáneos y streams activos.

Acceso: administrador

Respuesta:

```json
{ "max_streams": 4, "active_streams": 1 }
```

`max_streams` es `0` si no hay límite.

### POST /api/settings

Cambia el límite de streams simultáneos. Se aplica de inmediato.

Acceso: administrador

Cuerpo (JSON):

| Campo | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `max_streams` | integer (sin signo) | sí | Máximo de streams simultáneos. `0` = sin límite. |

Respuesta: la misma que `GET /api/settings`.

Errores: `400`: `máximo 1000 (0 = sin límite)`.

---

## Copias de seguridad

El servidor hace una copia automática de la base de datos cada 24 horas, comprobando cada hora. Las copias se guardan en la subcarpeta `backups/` del directorio de datos (`--data`, por defecto el directorio actual) con el nombre `jineterr-AAAAMMDDhhmmss.db`. Se conservan las 10 más recientes; esa poda también se aplica a las copias creadas a mano. El servidor también acepta nombres antiguos `clearkey-…db`.

### GET /api/backups

Lista las copias, de la más reciente a la más antigua.

Acceso: administrador

Respuesta:

```json
[ { "name": "jineterr-20261207093000.db", "size": 524288 } ]
```

### POST /api/backups

Crea una copia de la base de datos ahora. Si ya existe una copia con el mismo segundo, devuelve su nombre sin crear otra.

Acceso: administrador

Respuesta:

```json
{ "name": "jineterr-20261208101500.db" }
```

Errores: `500` con el mensaje del error al escribir la copia.

### DELETE /api/backups/{name}

Borra una copia guardada.

Acceso: administrador

Respuesta: `204` sin cuerpo.

Errores: `400`: `nombre no válido`. `404` sin cuerpo si no existe.

### GET /api/backups/{name}/download

Descarga una copia guardada (`application/octet-stream`, con `Content-Disposition: attachment`).

Acceso: administrador

Errores: `404` sin cuerpo, si el nombre no es válido o la copia no existe.

### POST /api/backups/{name}/restore

Restaura la base de datos desde una copia guardada en el servidor. La restauración copia toda la base de datos de la copia sobre la base en uso, incluidos los usuarios y las sesiones.

Acceso: administrador

Respuesta: `204` sin cuerpo.

Errores:

- `400`: `nombre no válido`.
- `400`: `no es una base de datos válida: …`, `copia dañada: …` (la comprobación de integridad falló) o `no parece una copia de Jineterr (falta la tabla …)`.

### POST /api/backup/restore

Restaura desde un archivo subido. El cuerpo es el binario del `.db` descargado antes. El tamaño máximo es de 1 GiB.

Acceso: administrador

Respuesta: `204` sin cuerpo.

Errores: los de `POST /api/backups/{name}/restore`, y `500` si no se puede escribir el archivo temporal.

---

## Actualización

El servidor consulta la última versión publicada en el repositorio de GitHub (`juanlusoft/jineterr`). La consulta se guarda 15 minutos, salvo que se fuerce.

### GET /api/update

Compara la versión instalada con la última publicada.

Acceso: administrador

Parámetros de consulta:

| Nombre | Tipo | Obligatorio | Significado |
|---|---|---|---|
| `force` | boolean | no | Si es `true`, ignora la caché y consulta GitHub. |

Respuesta:

```json
{
  "current": "1.4.2",
  "latest": "1.5.0",
  "available": true,
  "installable": true,
  "url": "https://github.com/juanlusoft/jineterr/releases/tag/v1.5.0",
  "notes": "Texto de la versión…"
}
```

- `installable`: `true` si la versión publica binario y suma SHA-256 para esta plataforma. El código solo publica binario para Linux x86-64.
- `notes`: texto de la versión, como máximo 2000 caracteres.

Si la consulta a GitHub falla, la respuesta es `200` con `{ "current": "1.4.2", "error": "…" }`, sin `latest`.

### POST /api/update

Instala la última versión publicada y reinicia el servidor. Pasos, en orden:

1. Consulta GitHub de nuevo.
2. Si la versión no es más nueva, responde `409`.
3. Si ya hay una actualización en curso, responde `409`.
4. Hace una copia de la base de datos. Si la copia falla, lo registra en el log y continúa.
5. Descarga el binario y su `.sha256`. Solo acepta URL de `github.com/juanlusoft/jineterr/releases/download/`. Si la suma no coincide, no cambia nada.
6. Escribe el binario junto al actual y lo ejecuta con `--version`. Solo si responde `jineterr <versión>` sustituye al ejecutable.
7. Un segundo después de responder, reinicia el proceso con los mismos argumentos.

Respuesta `200`:

```json
{ "version": "1.5.0" }
```

Errores:

- `502`: si GitHub no responde (el texto es el error de la consulta).
- `409`: `ya tienes la última versión`.
- `409`: `ya hay una actualización en curso`.
- `500`: si la versión no publica binario para este equipo, si la suma SHA-256 no coincide, si el binario no arranca, o si no se puede sustituir el ejecutable. El texto explica el caso.

---

## Diagnóstico

### GET /api/sessions

Sesiones de emisión activas: una por canal y formato, con sus espectadores y contadores del origen, más una entrada (`kind: "catch-up"`) por cada catch-up en curso. Los usuarios normales solo reciben los canales que pueden ver y sin la lista de espectadores; los administradores reciben además `bitrate_bps` y `watchers`.

Acceso: usuario

Respuesta:

```json
[
  {
    "channel": 12,
    "format": "ts",
    "viewers": 2,
    "bytes": 48113920,
    "started": 1796640000,
    "segments": 812,
    "seg_errors": 0,
    "refreshes": 40,
    "refresh_errors": 0,
    "skipped": 0,
    "max_gap_ms": 1200,
    "max_fetch_ms": 850,
    "avg_fetch_ms": 210,
    "slow_fetches": 0,
    "decrypt_errors": 0
  }
]
```

- `format`: `ts` o `mp4`.
- `bitrate_bps`: bits por segundo enviados a los espectadores en los últimos ~10 s (administradores).
- `watchers` (administradores): quién mira, con `user` (para HDHomeRun sin cuenta, `HDHomeRun (abierto)`), `ip`, `client` (User-Agent, máx. 200 caracteres), `via` (`sesión web`, `token API` o `HDHomeRun abierto`), `kind` (`live`, `timeshift` o `catchup`), `since`, `bytes` y `bitrate_bps`. La IP es la del socket: detrás de un proxy inverso es la del proxy. Las grabaciones programadas cuentan en `viewers` pero no aparecen en `watchers`.
- `segments`: segmentos descargados del origen. `seg_errors`: errores al descargarlos.
- `refreshes`: refrescos de la lista MPD. `refresh_errors`: errores en esos refrescos.
- `skipped`: segmentos perdidos. `max_gap_ms`: mayor espera entre segmentos, en milisegundos.
- `max_fetch_ms`, `avg_fetch_ms`, `slow_fetches` y `decrypt_errors`: el código no los describe más allá de su nombre; significado exacto no determinado en el código.

### GET /api/history

Historial de visionado, lo más reciente primero. Se escribe cuando el espectador se desconecta (solo si recibió datos). Se borra lo de más de 30 días y se conservan como mucho 50 000 filas.

Acceso: administrador

Parámetros de consulta (todos opcionales): `limit` (1 a 1000, por defecto 100), `user` (nombre exacto, sin distinguir mayúsculas) y `channel` (un número = id del canal; si no, un trozo del nombre).

Respuesta:

```json
[ { "id": 7, "user": "ana", "channel_id": 12, "channel": "La 1", "kind": "live", "ip": "192.168.1.20", "client": "VLC/3.0", "started_at": 1796640000, "ended_at": 1796643600, "bytes": 912345678 } ]
```

### GET /api/history/top

Canales y usuarios más vistos en los últimos 7 días (hasta 10 de cada), por tiempo total de visionado.

Acceso: administrador

Respuesta:

```json
{ "channels": [ { "name": "La 1", "sessions": 12, "seconds": 43200, "bytes": 9123456789 } ], "users": [ { "name": "ana", "sessions": 20, "seconds": 50000, "bytes": 12345678901 } ] }
```

### Rutas no atendidas

Cualquier ruta que no exista responde `404` sin cuerpo. Con el HDHomeRun abierto activo, el servidor escribe en su log las peticiones no atendidas que no empiecen por `/api/` (y que no sean `/favicon.ico`), con la IP de origen.

---

## Tabla de rutas

Las 90 combinaciones de método y ruta del código: 83 en el puerto principal y 7 en el puerto de `--hdhr-port`.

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
| POST | `/api/channels/merge-duplicates` | administrador | principal |
| GET | `/api/channels/{id}/sources` | administrador | principal |
| POST | `/api/channels/{id}/sources` | administrador | principal |
| POST | `/api/channels/{id}/unmerge` | administrador | principal |
| DELETE | `/api/sources/{id}` | administrador | principal |
| POST | `/api/sources/{id}/promote` | administrador | principal |
| GET | `/api/accounts` | administrador | principal |
| POST | `/api/accounts` | administrador | principal |
| DELETE | `/api/accounts/{id}` | administrador | principal |
| POST | `/api/accounts/{id}/refresh` | administrador | principal |
| POST | `/api/accounts/{id}/text` | administrador | principal |
| POST | `/api/m3u/text` | administrador | principal |
| GET | `/api/channels/{id}/guide` | usuario | principal |
| GET | `/api/epg/now` | usuario | principal |
| GET | `/api/guide` | usuario | principal |
| POST | `/api/epg/automap` | administrador | principal |
| GET | `/api/epg/sources` | administrador | principal |
| POST | `/api/epg/sources` | administrador | principal |
| DELETE | `/api/epg/sources/{id}` | administrador | principal |
| POST | `/api/epg/sources/{id}/refresh` | administrador | principal |
| GET | `/api/groups` | usuario | principal |
| POST | `/api/groups` | administrador | principal |
| GET | `/stream/{id}` | usuario (o token HDHomeRun abierto) | principal |
| GET | `/play/{id}` | usuario | principal |
| GET | `/catchup/{id}` | usuario | principal |
| GET | `/catchup/{id}/play` | usuario | principal |
| GET | `/api/timeshift/{id}` | usuario | principal |
| GET | `/timeshift/{id}` | usuario | principal |
| GET | `/timeshift/{id}/play` | usuario | principal |
| GET | `/api/recordings` | usuario | principal |
| POST | `/api/recordings` | administrador | principal |
| DELETE | `/api/recordings/{id}` | administrador | principal |
| POST | `/api/recordings/{id}/stop` | administrador | principal |
| GET | `/recordings/{id}/file` | usuario | principal |
| GET | `/recordings/{id}/play` | usuario | principal |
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
| GET | `/api/sessions` | usuario | principal |
| GET | `/api/history` | administrador | principal |
| GET | `/api/history/top` | administrador | principal |
| GET | `/api/xtream` | usuario | principal |
| POST | `/api/xtream` | administrador | principal |
| POST | `/api/xtream/probe` | administrador | principal |
| GET | `/player_api.php` | credenciales en la URL (si Xtream está activado) | principal |
| GET | `/get.php` | credenciales en la URL (si Xtream está activado) | principal |
| GET | `/xmltv.php` | credenciales en la URL (si Xtream está activado) | principal |
| GET | `/live/{usuario}/{contraseña}/{id}.ts` | credenciales en la URL (si Xtream está activado) | principal |
| GET | `/timeshift/{usuario}/{contraseña}/{minutos}/{inicio}/{id}.ts` | credenciales en la URL (si Xtream está activado) | principal |
| GET | `/discover.json` | público (si HDHomeRun abierto) | --hdhr-port |
| GET | `/lineup.json` | público (si HDHomeRun abierto) | --hdhr-port |
| GET | `/lineup_status.json` | público (si HDHomeRun abierto) | --hdhr-port |
| GET | `/device.xml` | público (si HDHomeRun abierto) | --hdhr-port |
| GET | `/lineup.post` | público (si HDHomeRun abierto) | --hdhr-port |
| POST | `/lineup.post` | público (si HDHomeRun abierto) | --hdhr-port |
| GET | `/stream/{id}` | usuario (o token HDHomeRun abierto) | --hdhr-port |

---

## Gestión de canales a escala y DVR (H7 y H8)

Todos los endpoints de esta sección son solo para administradores (`403`: `solo para administradores`). Los errores de validación devuelven `400` con el motivo en texto.

### Reglas al importar

Reglas ordenadas por cuenta M3U que se aplican **solo a los canales nuevos** durante la sincronización (nunca a los existentes ni a lo que el administrador edite después). Cada regla tiene `field` (`group` o `name`), `mode` (`contains`, `equals` o `prefix`; sin distinguir mayúsculas y sin expresiones regulares), `value` y `action`: `disable` (el canal nace desactivado), `set_group` (con `arg` = grupo destino; queda marcado como editado y sobrevive a los refrescos) o `skip` (no se importa y corta las demás reglas). De varios `set_group` vale el primero que case. Máximo 200 reglas por cuenta.

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/accounts/{id}/rules` | Lista las reglas en orden. |
| POST | `/api/accounts/{id}/rules` | Añade una regla al final. Cuerpo: `field`, `mode`, `value`, `action`, `arg`. Respuesta: `{ "id": 7 }`. |
| PUT | `/api/import-rules/{id}` | Sustituye una regla (mismo cuerpo). `204` o `404`. |
| DELETE | `/api/import-rules/{id}` | Borra una regla. `204` o `404`. |
| POST | `/api/accounts/{id}/rules/reorder` | Cuerpo: lista de ids de regla; pasan a ir primero en ese orden. `204`. |
| GET | `/api/accounts/{id}/rules/preview` | Cuántos canales actuales de la cuenta alcanzaría cada regla: `{ "total": 120, "rules": [ { "id": 7, "matches": 31 } ] }`. |

### POST /api/channels/bulk

Edición en bloque en una sola transacción. Cuerpo: `ids` (hasta 5000), `action` (`enable`, `disable`, `set_group` con `group`, o `renumber` con `start`). `renumber` asigna números consecutivos desde `start` en el orden actual de la lista; si algún número pisara el de otro canal no se cambia nada y responde `409` con los grupos que chocan. Respuesta: `{ "changed": 12 }`. No hay borrado de canales sueltos, así que tampoco hay acción de borrado.

### Rangos de numeración por grupo

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/groups/ranges` | `[ { "group": "Cine", "start": 100 } ]`. |
| POST | `/api/groups/ranges` | Cuerpo: `group` y `start` (1–1000000; `null` lo quita). No renumera. |
| POST | `/api/groups/renumber` | Cuerpo: `{}` (o `{ "group": "Cine" }`). Asigna números consecutivos dentro de cada grupo con rango, desde su inicio y en el orden actual, en una transacción. Si dos rangos (o un canal con número propio de otro grupo) chocan, `409` con el detalle y no se cambia nada. Respuesta: `{ "groups": 2, "channels": 40 }`. |

Los números son los mismos `number` que usan `tvg-chno` en `/playlist.m3u` y `GuideNumber` en el lineup de HDHomeRun.

### Logo propio

`PATCH /api/channels/{id}` con `logo` acepta solo `http://` o `https://` (hasta 2048 caracteres, sin espacios ni comillas); si no, `400`. El logo manual sobrevive a los refrescos. Con `logo` vacío se quita y el canal vuelve al logo de la lista.

### Márgenes, reglas de grabación y retención

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/dvr/settings` | `{ "pad_before": 2, "pad_after": 5, "retention_days": 30 }` (minutos 0–60; días 0–3650, 0 = para siempre). |
| POST | `/api/dvr/settings` | Cambia los campos enviados. |
| GET | `/api/rec-rules` | Lista las reglas. |
| POST | `/api/rec-rules` | Crea una regla y busca ya en la guía: `{ "id": 3, "created": 2 }`. |
| PUT | `/api/rec-rules/{id}` | Sustituye la regla y vuelve a buscar: `{ "created": 1 }`. |
| DELETE | `/api/rec-rules/{id}` | La borra; sus grabaciones se quedan, sin regla. |

Cuerpo de regla: `name` (opcional), `channel_id` (`null` = cualquier canal), `mode` (`contains` o `equals`, sin distinguir mayúsculas), `title`, `only_new` (por defecto `true`: no volver a programar el mismo programa —canal + título + inicio— aunque se haya borrado la grabación), `enabled`, `keep_last` (0 = todas) y `pad_before` / `pad_after` opcionales que sustituyen a los globales.

Cada ~10 minutos y tras cada refresco de una guía, el servidor mira los programas que empiezan en las próximas 48 h y crea las grabaciones que falten (máximo 200 por pasada, los más próximos primero), con la regla en `rule_id`. El mismo programa nunca se programa dos veces. Después aplica la retención: borra fila y archivo de las grabaciones terminadas (`done` o `stopped`) más antiguas que `retention_days` o más allá de `keep_last` de su regla; nunca toca una programada o en curso y solo borra archivos dentro de la carpeta de grabaciones.

`POST /api/recordings` admite además `guide` (`true`: `start` y `stop` son los del programa y se les aplican los márgenes globales), `pad_before` y `pad_after` (0–60, para ese programa). Las grabaciones listadas incluyen `rule_id`, `prog_start` (inicio del programa sin márgenes), `pad_before` y `pad_after`.


---

## Xtream Codes (H3)

Compatibilidad con el protocolo Xtream Codes para **TV en directo**, para que aplicaciones como TiviMate o IPTV Smarters entren con la dirección del servidor, un usuario y una contraseña de Jineterr. No hay películas ni series: esas acciones devuelven listas vacías.

**Está apagado por defecto.** El protocolo pone la contraseña dentro de las URL de cada canal, así que puede acabar en historiales, registros de proxys inversos y listas M3U. Mientras `xtream_enabled` no sea `1`, todas las rutas de esta sección (salvo las de ajustes) responden `404`. Si el servidor sale de tu red, úsalo detrás de HTTPS.

### Ajustes (interfaz)

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/xtream` | Cualquier usuario con sesión. `{ "enabled": false, "server": "http://host:9192", "username": "ana", "formats": ["ts"] }`. |
| POST | `/api/xtream` | Administrador. Cuerpo `{ "enabled": true }`. Guarda el ajuste global `xtream_enabled` y vacía la caché de credenciales. Devuelve lo mismo que el GET. |
| POST | `/api/xtream/probe` | Administrador. Prepara una cuenta de entrada (ver más abajo). |

### Autenticación

El usuario y la contraseña van en la URL (`username=` y `password=`, o dentro de la ruta), que es como funciona el protocolo. Son los de la cuenta de Jineterr, con sus límites: grupos visibles, streams simultáneos y caducidad. Las cuentas caducadas no entran. Jineterr no tiene usuarios «deshabilitados», así que el estado `Disabled` del protocolo no se usa.

- Credenciales incorrectas: `player_api.php` responde `200` con `{"user_info":{"auth":0}}`; `get.php`, `xmltv.php` y los streams, `401`.
- Cuenta caducada: `player_api.php` responde `{"user_info":{"auth":0,"status":"Expired","exp_date":"…"}}`; el resto, `403`.
- Más de 10 fallos en 5 minutos desde la misma IP con el mismo usuario: `429` (el mismo registro y el mismo límite que `POST /api/login`). Cada fallo tarda además 0,6 s en responder.
- Verificar argon2 en cada petición sería caro, así que hay una caché en memoria de credenciales ya verificadas: clave SHA-256 de usuario y contraseña (la contraseña no se guarda), vida de 5 minutos, 1000 entradas como máximo. Cada acierto se vuelve a comprobar contra la base de datos (el usuario sigue existiendo y el hash de su contraseña no ha cambiado), de modo que cambiar la contraseña, borrar al usuario o cambiarle los límites o la caducidad surte efecto al instante.
- Jineterr no escribe las contraseñas ni estas URL en ningún registro.

### GET /player_api.php

Parámetros de consulta: `username`, `password`, `action` (opcional) y los propios de cada acción. Siempre `200` con JSON, salvo `404` si está apagado y `429` si está bloqueado.

Sin `action`:

```json
{
  "user_info": {
    "username": "ana", "password": "…", "message": "", "auth": 1, "status": "Active",
    "exp_date": "1893456000", "is_trial": "0", "active_cons": "1", "max_connections": "2",
    "allowed_output_formats": ["ts"]
  },
  "server_info": {
    "url": "tv.ejemplo.com", "port": "443", "https_port": "443", "server_protocol": "https",
    "rtmp_port": "0", "timezone": "UTC", "timestamp_now": 1796635800, "time_now": "2026-12-07 09:30:00"
  }
}
```

- `exp_date` es `null` si la cuenta no caduca; `max_connections` es el límite de streams del usuario (`"0"` = sin límite); `active_cons`, los streams que tiene abiertos ahora.
- `allowed_output_formats` solo lista lo que se sirve de verdad: `ts`. No hay HLS (`m3u8`).
- `url`, `port` y `server_protocol` salen de la cabecera `Host` (o `X-Forwarded-Host` y `X-Forwarded-Proto` detrás de un proxy inverso). Sin puerto explícito se toma el del esquema.
- Todas las horas del protocolo son UTC (`timezone` es `UTC`).

Acciones:

| `action` | Respuesta |
|---|---|
| `get_live_categories` | `[ { "category_id": "1234567", "category_name": "Cine", "parent_id": 0 } ]`: una categoría por grupo con algún canal habilitado que el usuario pueda ver, ordenadas por nombre. Los canales sin grupo van en «Sin grupo». |
| `get_live_streams` | Lista de canales habilitados y visibles para el usuario; `category_id` (opcional) filtra por categoría. Cada elemento: `num`, `name`, `stream_type` (`"live"`), `stream_id` (id de canal), `stream_icon`, `epg_channel_id`, `added` (`"0"`), `is_adult` (`"0"`), `category_id`, `category_ids`, `custom_sid`, `tv_archive` (`1` si el canal tiene catch-up), `direct_source` (`""`) y `tv_archive_duration` (días de catch-up; 7 si el canal no los declara, 0 si no hay catch-up). |
| `get_short_epg` | Con `stream_id` y `limit` (por defecto 4, máximo 100): los programas que quedan por emitir (el actual y los siguientes). |
| `get_simple_data_table` | Con `stream_id`: los programas de 6 horas atrás a 48 horas adelante (máximo 400). |
| `get_vod_categories`, `get_vod_streams`, `get_series_categories`, `get_series` y cualquier otra | `[]`. |

`get_short_epg` y `get_simple_data_table` responden `{ "epg_listings": [ … ] }` (vacío si el canal no existe, no es visible o no tiene guía). Cada elemento: `id`, `epg_id`, `title` y `description` **en base64**, `lang`, `start` y `end` (`YYYY-MM-DD HH:MM:SS`, UTC), `channel_id`, `start_timestamp`, `stop_timestamp`, `now_playing` y `has_archive` (`1` si el programa ya terminó y el canal tiene catch-up).

**`category_id`**: es un entero positivo de 31 bits derivado del nombre del grupo, así que no cambia al añadir o quitar otros grupos, ni entre reinicios, ni entre usuarios. Se calcula como los 4 primeros bytes del SHA-256 del nombre del grupo (sin espacios sobrantes y en minúsculas) en big endian, con el bit alto a 0 (y 1 si saliera 0). Si dos grupos chocaran (muy improbable), el segundo en orden alfabético de la clave toma el siguiente número libre. Los grupos que solo se diferencian en mayúsculas forman una sola categoría.

`epg_channel_id` es la clave de guía del canal, la misma que usa `tvg-id` en `/playlist.m3u` y el `channel` de `/xmltv.php` (`jineterr.{id}` si el canal no tiene).

### GET /get.php

La misma lista M3U que `/playlist.m3u` (mismos canales visibles, `tvg-id`, `tvg-chno`, `tvg-logo`, `group-title`), pero con las URL de stream en forma Xtream: `http://host:9192/live/{usuario}/{contraseña}/{id}.ts`, con usuario y contraseña codificados en porcentaje. Parámetros: `username`, `password`; `type` y `output` se aceptan y se ignoran (siempre `.ts`). Respuesta `audio/x-mpegurl`. Errores: `401`, `403`, `429`, `404` (apagado).

### GET /xmltv.php

La misma guía que `/xmltv.xml` para los canales visibles del usuario. Parámetros: `username`, `password`. Respuesta `application/xml; charset=utf-8`. Mismos errores.

### GET /live/{usuario}/{contraseña}/{id}.ts

MPEG-TS en directo con el mismo comportamiento que `GET /stream/{id}`: hub compartido, failover entre fuentes, límites de streams (del sistema, de la cuenta de origen y del usuario), grupos visibles, caducidad y redirección directa si está activada. Las sesiones aparecen en las estadísticas y el historial con el método de acceso `Xtream`. `{id}` puede llevar `.ts` o ir sin extensión; con cualquier otra (`.m3u8`…) responde `404`. Usuario y contraseña van codificados en porcentaje en la ruta. Errores: `401`, `403`, `404` (canal desconocido, desactivado o fuera de los grupos del usuario), `429`, `502`, `503`.

No se sirve la forma `/{usuario}/{contraseña}/{id}` (sin `/live`): es una ruta de tres segmentos que podría chocar con las existentes, y las aplicaciones usan la que anuncia `get.php`.

### GET /timeshift/{usuario}/{contraseña}/{minutos}/{inicio}/{id}.ts

Catch-up en la forma Xtream: `{minutos}` de duración (1–360) desde `{inicio}`, con formato `YYYY-MM-DD:HH-MM` (admite segundos: `YYYY-MM-DD:HH-MM-SS`) y **en UTC**, la zona que declara `server_info`. Equivale a `GET /catchup/{id}` con `start` y `end`: usa la plantilla de catch-up del canal y las mismas comprobaciones (máximo 6 horas y límite de días del operador; `400` con el motivo si no se cumplen o si el canal no tiene catch-up). No choca con `/timeshift/{id}` ni con `/timeshift/{id}/play`: tienen otro número de segmentos.

### Entrada: un proveedor Xtream como cuenta

`POST /api/xtream/probe` (administrador). Cuerpo: `{ "server": "http://proveedor:8080", "username": "…", "password": "…" }`. El servidor puede escribirse sin `http://` y con o sin barra final; si se pega una dirección completa (`…/get.php?…`, `…/player_api.php?…`, `…/c`) se recorta a la base. Respuesta:

```json
{
  "m3u_url": "http://proveedor:8080/get.php?username=…&password=…&type=m3u_plus&output=ts",
  "xmltv_url": "http://proveedor:8080/xmltv.php?username=…&password=…",
  "reachable": true, "max_connections": 2, "status": "Active", "exp_date": 1893456000
}
```

Usuario y contraseña se codifican en porcentaje (cualquier carácter vale). Si el `player_api.php` del proveedor responde, se devuelven sus `max_connections` (si son más de 0, con tope de 1000), `status` y `exp_date`; si responde `auth: 0`, `400` con el motivo; si no responde, `reachable` es `false` y el resto `null`, pero las direcciones valen igual. No se crea nada: la interfaz usa `m3u_url` como URL de una cuenta normal (`POST /api/accounts`, con `max_streams` relleno con `max_connections` si no se indica otro) y, si se pide, `xmltv_url` como fuente de guía (`POST /api/epg/sources`). Así el refresco, las reglas y los límites de la cuenta funcionan como siempre.

---

## Webhooks (H10b)

Jineterr avisa de eventos a servicios externos (Home Assistant, ntfy, n8n…) con una petición `POST` JSON. Sustituyen a un sistema de plugins. Todas las rutas son solo para administradores: las URL de los webhooks pueden llevar un token.

| Método | Ruta | Significado |
|---|---|---|
| GET | `/api/webhooks` | `{ "webhooks": [...], "events": [nombres de evento], "dropped": 0 }`. Nunca devuelve el secreto: solo `has_secret`. `dropped` cuenta los eventos descartados por cola llena desde el arranque. |
| POST | `/api/webhooks` | Crea uno. Cuerpo: `name` (hasta 100 caracteres), `url`, `events` (lista; `"*"` = todos), `secret` (opcional) y `enabled` (por defecto `true`). Respuesta: `{ "id": 1 }`. `400` si algo no es válido; `409` si ya hay 20. |
| PUT | `/api/webhooks/{id}` | Cambia solo los campos enviados. `secret` ausente conserva el actual; `""` lo quita. `204`, o `404`. |
| DELETE | `/api/webhooks/{id}` | Lo borra. `204`, o `404`. |
| POST | `/api/webhooks/{id}/test` | Envía un evento `test` (un solo intento, aunque el webhook esté desactivado o no incluya `test` entre sus eventos) y responde `{ "ok": true, "status": 200, "error": null }`. |

Cada webhook de la lista: `id`, `name`, `url`, `has_secret`, `events`, `enabled` y el resultado de la última entrega: `last_status` (código HTTP, o `null` si no hubo respuesta), `last_error` (texto sin URL, o `null`) y `last_at`.

La URL debe ser `http://` o `https://`, de hasta 2048 caracteres y sin espacios. Se admiten direcciones privadas (`192.168.x.x`, `localhost`…): el uso principal es avisar a un servicio de la red local. Como solo la configura un administrador, no se filtran destinos.

### Eventos

| Evento | Cuándo | Campos de `data` |
|---|---|---|
| `stream.start` | Un espectador recibe su primer dato (en directo, timeshift o catch-up). | `user`, `user_id`, `channel` (`id`, `name`), `ip`, `client`, `kind` (`live`, `timeshift`, `catchup`), `format` (`ts`, `mp4`) |
| `stream.stop` | Un espectador se desconecta (tras haber recibido datos). | Los de `stream.start` más `bytes` enviados y `seconds` de visionado |
| `recording.start` | Una grabación programada empieza. | `id`, `channel`, `title`, `status` |
| `recording.done` | Termina (`status`: `done` o `stopped` si se paró a mano). | Lo anterior más `size` |
| `recording.failed` | Falla, o la corta el apagado del servidor. | Lo anterior más `size` y `error` |
| `account.refresh.ok` / `account.refresh.failed` | Se refresca una lista M3U (a mano o automático). | `id`, `name`, y `result` (`added`, `updated`, `removed`) o `error` |
| `epg.refresh.ok` / `epg.refresh.failed` | Se refresca una guía (a mano o automático). | `id`, `name`, y `result` (`programmes`) o `error` |
| `source.failover` | El hub aparta una fuente que ha fallado (la primera vez; no se repite mientras siga apartada). | `channel` (`id`), `source_host` (solo el host y puerto de la fuente) |
| `update.available` | Se detecta una versión nueva (una vez por versión). Se comprueba al abrir Ajustes y, si algún webhook lo pide, una vez al día. | `current`, `latest`, `release_page` |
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

`time` son segundos Unix (UTC). Ejemplo de `stream.stop`:

```json
{
  "event": "stream.stop",
  "time": 1767866460,
  "data": {
    "user": "ana", "user_id": 3,
    "channel": { "id": 7, "name": "La 1 HD" },
    "ip": "192.168.1.30", "client": "VLC/3.0.20 LibVLC/3.0.20",
    "kind": "live", "format": "ts",
    "bytes": 53687091, "seconds": 120
  }
}
```

### Firma

Con secreto, `X-Jineterr-Signature` vale `sha256=` seguido del HMAC-SHA256 del cuerpo (los bytes tal cual llegan), con el secreto como clave, en hexadecimal minúscula. Para verificarla, calcula el HMAC sobre el cuerpo en bruto (antes de interpretar el JSON) y compara en tiempo constante:

```python
import hashlib, hmac
esperada = "sha256=" + hmac.new(secreto.encode(), cuerpo_bruto, hashlib.sha256).hexdigest()
valida = hmac.compare_digest(esperada, cabecera_firma)
```

El secreto se guarda en claro en la base de datos (hace falta para firmar), así que también va en las copias de seguridad.

### Entrega

- Los eventos pasan por una cola de 256 y un único trabajador; nunca frenan un stream ni una petición. Con la cola llena el evento se descarta y se cuenta (`dropped`).
- Cada entrega espera como máximo 5 s, no sigue redirecciones (un `3xx` es un fallo) y no lee el cuerpo de la respuesta. Un `2xx` es correcto.
- Se reintenta hasta 3 veces, con esperas de 1 s y 3 s, solo ante errores de red, `5xx`, `408` y `429`. El resultado de la última entrega queda en la fila del webhook.
- Los webhooks suscritos al mismo evento se entregan a la vez.

---

## Robustez (H12)

- **Apagado ordenado.** Con `SIGTERM` o `SIGINT` el servidor deja de aceptar conexiones (también en `--hdhr-port`), corta las grabaciones en curso (lo recibido se vacía al archivo; si se cortan antes de su hora de fin la fila queda `failed` con `interrumpida por el apagado del servidor`), cierra las sesiones del hub (se matan los ffmpeg y se borran FIFO y carpetas de timeshift; los espectadores ven el final del flujo), entrega los webhooks pendientes, vuelca el WAL de SQLite y sale con código 0. Todo está acotado a unos 8 s; pasado ese tiempo sale con código 1.
- **Reinicios y caídas.** Al arrancar, toda grabación que siguiera en `recording` pasa a `failed` con `interrumpida por un reinicio`.
- **Errores de base de datos.** Las escrituras de las rutas `POST`, `PUT`, `PATCH` y `DELETE` más habituales devuelven `409` si una restricción se viola (un duplicado) y `500` con un mensaje en español si falla la escritura (disco lleno, base de datos dañada o de solo lectura). Cualquier otro pánico en un manejador responde `500` con el texto `error interno` y se registra con el método y la ruta; el servidor sigue atendiendo.
- **Bucles de fondo.** Los refrescos automáticos de listas y guías, la copia diaria, el planificador de grabaciones y la pasada del DVR registran un fallo y continúan en la siguiente vuelta; el descubrimiento HDHomeRun (UDP y SSDP) se reinicia a los 5 s si entra en pánico.
