//! Persistencia SQLite: cuentas M3U y canales editables.
use crate::m3u::Channel;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::{path::Path, sync::Mutex};

pub struct Db(pub Mutex<Connection>);

/// Error de base de datos listo para mostrar al usuario. `conflict` = una restricción se violó (duplicado…);
/// el resto (disco lleno, base de datos dañada o de solo lectura…) es un fallo del servidor.
#[derive(Debug)]
pub struct DbErr {
    pub conflict: bool,
    pub msg: String,
}

pub type DbResult<T> = Result<T, DbErr>;

impl std::fmt::Display for DbErr {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str(&self.msg)
    }
}

impl From<rusqlite::Error> for DbErr {
    fn from(e: rusqlite::Error) -> DbErr {
        use rusqlite::ErrorCode as C;
        eprintln!("[db] {e}");
        let code = match &e {
            rusqlite::Error::SqliteFailure(f, _) => Some(f.code),
            _ => None,
        };
        let (conflict, msg) = match code {
            Some(C::ConstraintViolation) => (true, "ya existe un elemento con esos datos"),
            Some(C::DiskFull) => (false, "no hay espacio en disco para guardar los cambios"),
            Some(C::ReadOnly) => (false, "la base de datos es de solo lectura"),
            Some(C::DatabaseCorrupt | C::NotADatabase) => (false, "la base de datos está dañada: restaura una copia de seguridad"),
            Some(C::DatabaseBusy | C::DatabaseLocked) => (false, "la base de datos está ocupada, inténtalo de nuevo"),
            _ => (false, "error de base de datos"),
        };
        DbErr { conflict, msg: msg.to_string() }
    }
}

#[derive(Debug, Clone, Serialize)]
pub struct Account {
    pub id: i64,
    pub name: String,
    pub url: Option<String>,
    pub refresh_hours: i64,
    pub last_refresh: i64,
    pub channels: i64,
    /// Máximo de streams simultáneos de la cuenta (0 = sin límite).
    pub max_streams: i64,
    /// User-Agent con el que se descarga la lista y se abren sus fuentes (`None` = el de navegador por defecto).
    pub user_agent: Option<String>,
}

/// Cambios de una cuenta (todos opcionales). `user_agent` vacío lo quita.
#[derive(Debug, Default, Deserialize)]
pub struct AccountPatch {
    pub name: Option<String>,
    pub refresh_hours: Option<i64>,
    pub max_streams: Option<i64>,
    pub user_agent: Option<String>,
}

/// Máximo admitido para el límite de streams de una cuenta.
pub const MAX_ACCOUNT_STREAMS: i64 = 1000;

/// Valida y normaliza el límite de streams y el User-Agent de una cuenta; devuelve el User-Agent limpio.
pub fn check_account_opts(max_streams: Option<i64>, user_agent: Option<&str>) -> Result<Option<String>, String> {
    if max_streams.is_some_and(|m| !(0..=MAX_ACCOUNT_STREAMS).contains(&m)) {
        return Err(format!("el límite de streams debe estar entre 0 y {MAX_ACCOUNT_STREAMS} (0 = sin límite)"));
    }
    match user_agent {
        Some(ua) => crate::stream::clean_user_agent(ua),
        None => Ok(None),
    }
}

#[derive(Debug, Clone, Serialize, Deserialize, PartialEq)]
pub struct Chan {
    pub id: i64,
    pub account_id: i64,
    pub name: String,
    pub group: String,
    pub logo: String,
    pub tvg_id: String,
    pub tvg_name: String,
    pub url: String,
    /// La clave ClearKey no se expone en la API (solo `has_key`).
    #[serde(skip_serializing)]
    pub key: Option<String>,
    pub has_key: bool,
    pub number: Option<i64>,
    pub enabled: bool,
    pub position: i64,
    pub epg_id: Option<String>,
    /// Plantilla de catch-up: no se expone en la API (solo `catchup_days`).
    #[serde(skip)]
    pub catchup_source: Option<String>,
    pub catchup_days: Option<i64>,
    pub has_catchup: bool,
    /// Fuentes alternativas (manuales + duplicados fusionados).
    pub extra_sources: i64,
    /// Perfil de stream: copy (por defecto), transcode o audio.
    #[serde(default)]
    pub profile: crate::stream::Profile,
}

#[derive(Debug, Default, Deserialize)]
pub struct Patch {
    pub name: Option<String>,
    pub group: Option<String>,
    pub logo: Option<String>,
    pub number: Option<i64>,
    pub enabled: Option<bool>,
    pub epg_id: Option<String>,
    /// Perfil de stream; el enumerado cerrado rechaza cualquier otro valor al deserializar.
    pub profile: Option<crate::stream::Profile>,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct SyncResult {
    pub added: usize,
    pub updated: usize,
    pub removed: usize,
}

const COLS: &str = "id,account_id,name,grp,logo,tvg_id,url,key,number,enabled,position,epg_id,tvg_name,catchup_source,catchup_days,(SELECT COUNT(*) FROM channel_sources s WHERE s.channel_id=channels.id)+(SELECT COUNT(*) FROM channels m WHERE m.merged_into=channels.id),profile";

fn row(r: &rusqlite::Row) -> rusqlite::Result<Chan> {
    Ok(Chan {
        id: r.get(0)?,
        account_id: r.get(1)?,
        name: r.get(2)?,
        group: r.get(3)?,
        logo: r.get(4)?,
        tvg_id: r.get(5)?,
        url: r.get(6)?,
        key: r.get::<_, Option<String>>(7)?,
        has_key: r.get::<_, Option<String>>(7)?.is_some(),
        number: r.get(8)?,
        enabled: r.get::<_, i64>(9)? != 0,
        position: r.get(10)?,
        epg_id: r.get(11)?,
        tvg_name: r.get(12)?,
        has_catchup: r.get::<_, Option<String>>(13)?.is_some(),
        catchup_source: r.get(13)?,
        catchup_days: r.get(14)?,
        extra_sources: r.get(15)?,
        profile: crate::stream::Profile::parse(&r.get::<_, String>(16)?),
    })
}

pub fn now() -> i64 {
    std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH).unwrap().as_secs() as i64
}

/// Crea las tablas que falten y añade las columnas incorporadas después. Se ejecuta al abrir y tras
/// restaurar una copia: una copia antigua puede no tener tablas o columnas que las consultas actuales usan.
fn migrate(c: &Connection) -> rusqlite::Result<()> {
    c.execute_batch(
        "CREATE TABLE IF NOT EXISTS accounts(
               id INTEGER PRIMARY KEY, name TEXT NOT NULL, url TEXT,
               refresh_hours INTEGER NOT NULL DEFAULT 0, last_refresh INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS channels(
               id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
               src_name TEXT NOT NULL, name TEXT NOT NULL, grp TEXT NOT NULL DEFAULT '',
               logo TEXT NOT NULL DEFAULT '', tvg_id TEXT NOT NULL DEFAULT '', tvg_name TEXT NOT NULL DEFAULT '', catchup_source TEXT, catchup_days INTEGER,
               url TEXT NOT NULL, key TEXT, number INTEGER, enabled INTEGER NOT NULL DEFAULT 1,
               position INTEGER NOT NULL DEFAULT 0,
               edited_name INTEGER NOT NULL DEFAULT 0, edited_grp INTEGER NOT NULL DEFAULT 0,
               edited_logo INTEGER NOT NULL DEFAULT 0,
               UNIQUE(account_id, src_name, url));
             CREATE TABLE IF NOT EXISTS epg_sources(
               id INTEGER PRIMARY KEY, name TEXT NOT NULL, url TEXT,
               refresh_hours INTEGER NOT NULL DEFAULT 0, last_refresh INTEGER NOT NULL DEFAULT 0);
             CREATE TABLE IF NOT EXISTS programmes(
               id INTEGER PRIMARY KEY, source_id INTEGER NOT NULL REFERENCES epg_sources(id) ON DELETE CASCADE,
               channel TEXT NOT NULL, start INTEGER NOT NULL, stop INTEGER NOT NULL,
               title TEXT NOT NULL, desc TEXT NOT NULL DEFAULT '');
             CREATE INDEX IF NOT EXISTS prog_ch ON programmes(channel,start);
             CREATE TABLE IF NOT EXISTS epg_channels(
               source_id INTEGER NOT NULL REFERENCES epg_sources(id) ON DELETE CASCADE,
               id TEXT NOT NULL, name TEXT NOT NULL);
             CREATE INDEX IF NOT EXISTS epgch_src ON epg_channels(source_id);
             CREATE TABLE IF NOT EXISTS recordings(
               id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, channel_name TEXT NOT NULL,
               title TEXT NOT NULL, start INTEGER NOT NULL, stop INTEGER NOT NULL,
               status TEXT NOT NULL DEFAULT 'scheduled', file TEXT, size INTEGER NOT NULL DEFAULT 0, error TEXT);
             CREATE TABLE IF NOT EXISTS settings(key TEXT PRIMARY KEY, value TEXT NOT NULL);
             CREATE TABLE IF NOT EXISTS group_rules(grp TEXT PRIMARY KEY, enabled INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS channel_sources(
               id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL REFERENCES channels(id) ON DELETE CASCADE,
               url TEXT NOT NULL, key TEXT, label TEXT NOT NULL DEFAULT '');
             CREATE TABLE IF NOT EXISTS users(
               id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, hash TEXT NOT NULL,
               admin INTEGER NOT NULL DEFAULT 0, api_token TEXT NOT NULL UNIQUE);
             CREATE TABLE IF NOT EXISTS sessions(
               token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL REFERENCES users(id) ON DELETE CASCADE,
               expires INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS watch_history(
               id INTEGER PRIMARY KEY, username TEXT NOT NULL, user_id INTEGER NOT NULL DEFAULT 0,
               channel_id INTEGER NOT NULL, channel_name TEXT NOT NULL, kind TEXT NOT NULL DEFAULT 'live',
               ip TEXT NOT NULL DEFAULT '', client TEXT NOT NULL DEFAULT '',
               started_at INTEGER NOT NULL, ended_at INTEGER NOT NULL, bytes INTEGER NOT NULL DEFAULT 0);
             CREATE INDEX IF NOT EXISTS wh_end ON watch_history(ended_at);
             CREATE TABLE IF NOT EXISTS import_rules(
               id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL REFERENCES accounts(id) ON DELETE CASCADE,
               position INTEGER NOT NULL DEFAULT 0, field TEXT NOT NULL, mode TEXT NOT NULL,
               value TEXT NOT NULL, action TEXT NOT NULL, arg TEXT NOT NULL DEFAULT '');
             CREATE TABLE IF NOT EXISTS group_ranges(grp TEXT PRIMARY KEY, start INTEGER NOT NULL);
             CREATE TABLE IF NOT EXISTS rec_rules(
               id INTEGER PRIMARY KEY, name TEXT NOT NULL DEFAULT '', channel_id INTEGER,
               mode TEXT NOT NULL DEFAULT 'contains', title TEXT NOT NULL,
               only_new INTEGER NOT NULL DEFAULT 1, enabled INTEGER NOT NULL DEFAULT 1,
               keep_last INTEGER NOT NULL DEFAULT 0, pad_before INTEGER, pad_after INTEGER);
             CREATE TABLE IF NOT EXISTS rec_seen(
               channel_id INTEGER NOT NULL, title TEXT NOT NULL, prog_start INTEGER NOT NULL,
               PRIMARY KEY(channel_id, title, prog_start));
             CREATE TABLE IF NOT EXISTS webhooks(
               id INTEGER PRIMARY KEY, name TEXT NOT NULL, url TEXT NOT NULL, secret TEXT,
               events TEXT NOT NULL DEFAULT '', enabled INTEGER NOT NULL DEFAULT 1,
               last_status INTEGER, last_error TEXT, last_at INTEGER);",
    )?;
    for (col, ty) in [("max_streams", "INTEGER NOT NULL DEFAULT 0"), ("user_agent", "TEXT")] {
        let has: bool = c.query_row("SELECT COUNT(*) FROM pragma_table_info('accounts') WHERE name=?", [col], |r| r.get::<_, i64>(0))? > 0;
        if !has {
            c.execute(&format!("ALTER TABLE accounts ADD COLUMN {col} {ty}"), [])?;
        }
    }
    for (col, ty) in [("epg_id", "TEXT"), ("tvg_name", "TEXT NOT NULL DEFAULT ''"), ("merged_into", "INTEGER"), ("catchup_source", "TEXT"), ("catchup_days", "INTEGER"), ("profile", "TEXT NOT NULL DEFAULT 'copy'")] {
        let has: bool = c.query_row("SELECT COUNT(*) FROM pragma_table_info('channels') WHERE name=?", [col], |r| r.get::<_, i64>(0))? > 0;
        if !has {
            c.execute(&format!("ALTER TABLE channels ADD COLUMN {col} {ty}"), [])?;
        }
    }
    // Límites por usuario: streams simultáneos (0 = sin límite), caducidad (NULL = nunca) y grupos visibles (NULL = todos).
    for (col, ty) in [("max_streams", "INTEGER NOT NULL DEFAULT 0"), ("expires_at", "INTEGER"), ("visible_groups", "TEXT")] {
        let has: bool = c.query_row("SELECT COUNT(*) FROM pragma_table_info('users') WHERE name=?", [col], |r| r.get::<_, i64>(0))? > 0;
        if !has {
            c.execute(&format!("ALTER TABLE users ADD COLUMN {col} {ty}"), [])?;
        }
    }
    // H7/H8: logo de la lista (para poder quitar el logo manual) y datos de las grabaciones automáticas.
    for (tbl, col, ty) in [("channels", "src_logo", "TEXT"), ("recordings", "rule_id", "INTEGER"), ("recordings", "prog_start", "INTEGER"), ("recordings", "pad_before", "INTEGER"), ("recordings", "pad_after", "INTEGER"), ("recordings", "catchup_at", "INTEGER")] {
        let has: bool = c.query_row("SELECT COUNT(*) FROM pragma_table_info(?) WHERE name=?", [tbl, col], |r| r.get::<_, i64>(0))? > 0;
        if !has {
            c.execute(&format!("ALTER TABLE {tbl} ADD COLUMN {col} {ty}"), [])?;
            if col == "src_logo" {
                c.execute("UPDATE channels SET src_logo=logo WHERE edited_logo=0", [])?;
            }
        }
    }
    Ok(())
}

impl Db {
    /// Conexión bajo cerrojo. Si una operación anterior entró en pánico con el cerrojo tomado, se sigue
    /// usando la conexión (su transacción ya se deshizo al desenrollar) en vez de dejar el servidor inservible.
    pub(crate) fn conn(&self) -> std::sync::MutexGuard<'_, Connection> {
        self.0.lock().unwrap_or_else(|e| e.into_inner())
    }

    pub fn open(path: &Path) -> rusqlite::Result<Db> {
        let c = if path.as_os_str() == ":memory:" { Connection::open_in_memory()? } else { Connection::open(path)? };
        c.execute_batch("PRAGMA journal_mode=WAL; PRAGMA foreign_keys=ON;")?;
        migrate(&c)?;
        Ok(Db(Mutex::new(c)))
    }

    /// Vuelca el WAL al archivo principal y lo trunca (al apagar, para que la copia en disco quede completa).
    pub fn checkpoint(&self) -> DbResult<()> {
        self.conn().query_row("PRAGMA wal_checkpoint(TRUNCATE)", [], |_| Ok(()))?;
        Ok(())
    }

    pub fn accounts(&self) -> Vec<Account> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT a.id,a.name,a.url,a.refresh_hours,a.last_refresh,(SELECT COUNT(*) FROM channels WHERE account_id=a.id),a.max_streams,a.user_agent FROM accounts a ORDER BY a.id")
            .unwrap();
        st.query_map([], |r| {
            Ok(Account { id: r.get(0)?, name: r.get(1)?, url: r.get(2)?, refresh_hours: r.get(3)?, last_refresh: r.get(4)?, channels: r.get(5)?, max_streams: r.get(6)?, user_agent: r.get(7)? })
        })
        .unwrap()
        .flatten()
        .collect()
    }

    pub fn account(&self, id: i64) -> Option<Account> {
        self.accounts().into_iter().find(|a| a.id == id)
    }

    pub fn add_account(&self, name: &str, url: Option<&str>, refresh_hours: i64) -> i64 {
        self.try_add_account(name, url, refresh_hours).expect("no se pudo guardar la cuenta")
    }
    pub fn try_add_account(&self, name: &str, url: Option<&str>, refresh_hours: i64) -> DbResult<i64> {
        let c = self.conn();
        c.execute("INSERT INTO accounts(name,url,refresh_hours) VALUES(?,?,?)", params![name, url, refresh_hours])?;
        Ok(c.last_insert_rowid())
    }

    /// Fija el límite de streams y el User-Agent de una cuenta (ya validados con `check_account_opts`).
    pub fn set_account_opts(&self, id: i64, max_streams: i64, user_agent: Option<&str>) {
        self.try_set_account_opts(id, max_streams, user_agent).expect("no se pudo guardar la cuenta")
    }
    pub fn try_set_account_opts(&self, id: i64, max_streams: i64, user_agent: Option<&str>) -> DbResult<()> {
        self.conn().execute("UPDATE accounts SET max_streams=?, user_agent=? WHERE id=?", params![max_streams, user_agent, id])?;
        Ok(())
    }

    /// Aplica los cambios ya validados; `false` si la cuenta no existe.
    pub fn update_account(&self, id: i64, p: &AccountPatch) -> bool {
        self.try_update_account(id, p).expect("no se pudo guardar la cuenta")
    }
    pub fn try_update_account(&self, id: i64, p: &AccountPatch) -> DbResult<bool> {
        let c = self.conn();
        if c.query_row("SELECT 1 FROM accounts WHERE id=?", [id], |_| Ok(())).optional()?.is_none() {
            return Ok(false);
        }
        if let Some(v) = &p.name {
            c.execute("UPDATE accounts SET name=? WHERE id=?", params![v, id])?;
        }
        if let Some(v) = p.refresh_hours {
            c.execute("UPDATE accounts SET refresh_hours=? WHERE id=?", params![v, id])?;
        }
        if let Some(v) = p.max_streams {
            c.execute("UPDATE accounts SET max_streams=? WHERE id=?", params![v, id])?;
        }
        if let Some(v) = &p.user_agent {
            c.execute("UPDATE accounts SET user_agent=? WHERE id=?", params![Some(v.as_str()).filter(|v| !v.is_empty()), id])?;
        }
        Ok(true)
    }

    pub fn delete_account(&self, id: i64) -> bool {
        self.try_delete_account(id).expect("no se pudo borrar la cuenta")
    }
    pub fn try_delete_account(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM accounts WHERE id=?", [id])? > 0)
    }

    /// Sincroniza los canales de una cuenta con la lista parseada, respetando las ediciones.
    pub fn sync_account(&self, account: i64, parsed: &[Channel]) -> SyncResult {
        self.try_sync_account(account, parsed).expect("no se pudo sincronizar la cuenta")
    }
    pub fn try_sync_account(&self, account: i64, parsed: &[Channel]) -> DbResult<SyncResult> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        let mut next: i64 = tx.query_row("SELECT COALESCE(MAX(position),-1)+1 FROM channels", [], |r| r.get(0))?;
        let mut seen: std::collections::HashSet<i64> = std::collections::HashSet::new();
        let rules = crate::chanmgmt::load_rules(&tx, account);
        let (mut added, mut updated) = (0, 0);
        for p in parsed {
            let found: Option<i64> = tx
                .query_row("SELECT id FROM channels WHERE account_id=? AND src_name=? AND url=?", params![account, p.name, p.url], |r| r.get(0))
                .optional()?;
            if let Some(id) = found {
                tx.execute(
                    "UPDATE channels SET key=?, tvg_id=?, tvg_name=?, catchup_source=?, catchup_days=?, src_logo=?,
                       name=CASE WHEN edited_name=1 THEN name ELSE ? END,
                       grp=CASE WHEN edited_grp=1 THEN grp ELSE ? END,
                       logo=CASE WHEN edited_logo=1 THEN logo ELSE ? END WHERE id=?",
                    params![p.key, p.tvg_id, p.tvg_name, p.catchup, p.catchup_days, p.logo, p.name, p.group, p.logo, id],
                )?;
                seen.insert(id);
                updated += 1;
            } else {
                // Las reglas de importación solo se aplican a canales nuevos: lo que el administrador edite después manda.
                let out = crate::chanmgmt::apply_rules(&rules, &p.name, &p.group);
                if out.skip {
                    continue;
                }
                tx.execute(
                    "INSERT INTO channels(account_id,src_name,name,grp,logo,tvg_id,tvg_name,url,key,position,number,catchup_source,catchup_days,enabled) VALUES(?,?,?,?,?,?,?,?,?,?,?,?,?,COALESCE((SELECT enabled FROM group_rules WHERE grp=?),1))",
                    params![account, p.name, p.name, p.group, p.logo, p.tvg_id, p.tvg_name, p.url, p.key, next, p.number, p.catchup, p.catchup_days, p.group],
                )?;
                let nid = tx.last_insert_rowid();
                let grp = out.group.as_deref().unwrap_or(&p.group);
                let enabled: i64 = if out.disable {
                    0
                } else if out.group.is_some() {
                    tx.query_row("SELECT COALESCE((SELECT enabled FROM group_rules WHERE grp=?),1)", [grp], |r| r.get(0))?
                } else {
                    -1
                };
                tx.execute(
                    "UPDATE channels SET src_logo=?, grp=?, edited_grp=?, enabled=CASE WHEN ?<0 THEN enabled ELSE ? END WHERE id=?",
                    params![p.logo, grp, out.group.is_some() as i64, enabled, enabled, nid],
                )?;
                seen.insert(nid);
                next += 1;
                added += 1;
            }
        }
        let existing: Vec<i64> = {
            let mut st = tx.prepare("SELECT id FROM channels WHERE account_id=?")?;
            st.query_map([account], |r| r.get(0))?.flatten().collect()
        };
        let mut removed = 0;
        for id in existing {
            if !seen.contains(&id) {
                tx.execute("DELETE FROM channels WHERE id=?", [id])?;
                removed += 1;
            }
        }
        tx.execute("UPDATE accounts SET last_refresh=? WHERE id=?", params![now(), account])?;
        tx.commit()?;
        Ok(SyncResult { added, updated, removed })
    }

    pub fn channels(&self) -> Vec<Chan> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {COLS} FROM channels WHERE merged_into IS NULL ORDER BY position,id")).unwrap();
        st.query_map([], row).unwrap().flatten().collect()
    }

    pub fn channel(&self, id: i64) -> Option<Chan> {
        let c = self.conn();
        c.query_row(&format!("SELECT {COLS} FROM channels WHERE id=?"), [id], row).optional().unwrap()
    }

    pub fn update_channel(&self, id: i64, p: &Patch) -> bool {
        self.try_update_channel(id, p).expect("no se pudo guardar el canal")
    }
    pub fn try_update_channel(&self, id: i64, p: &Patch) -> DbResult<bool> {
        let c = self.conn();
        let mut n = 0;
        if let Some(v) = &p.name {
            n += c.execute("UPDATE channels SET name=?,edited_name=1 WHERE id=?", params![v, id])?;
        }
        if let Some(v) = &p.group {
            n += c.execute("UPDATE channels SET grp=?,edited_grp=1 WHERE id=?", params![v, id])?;
        }
        if let Some(v) = &p.logo {
            let v = v.trim();
            // Vacío = quitar el logo manual y volver al de la lista.
            n += if v.is_empty() {
                c.execute("UPDATE channels SET logo=COALESCE(src_logo,''),edited_logo=0 WHERE id=?", [id])?
            } else {
                c.execute("UPDATE channels SET logo=?,edited_logo=1 WHERE id=?", params![v, id])?
            };
        }
        if let Some(v) = p.number {
            n += c.execute("UPDATE channels SET number=? WHERE id=?", params![if v <= 0 { None } else { Some(v) }, id])?;
        }
        if let Some(v) = &p.epg_id {
            let v = v.trim();
            n += c.execute("UPDATE channels SET epg_id=? WHERE id=?", params![if v.is_empty() { None } else { Some(v) }, id])?;
        }
        if let Some(v) = p.enabled {
            n += c.execute("UPDATE channels SET enabled=? WHERE id=?", params![v as i64, id])?;
        }
        if let Some(v) = p.profile {
            n += c.execute("UPDATE channels SET profile=? WHERE id=?", params![v.as_str(), id])?;
        }
        Ok(n > 0 || c.query_row("SELECT 1 FROM channels WHERE id=?", [id], |_| Ok(())).optional()?.is_some())
    }

    /// Reordena: los ids indicados pasan a ocupar las primeras posiciones, en ese orden.
    pub fn reorder(&self, ids: &[i64]) {
        self.try_reorder(ids).expect("no se pudo guardar el orden")
    }
    pub fn try_reorder(&self, ids: &[i64]) -> DbResult<()> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        for (i, id) in ids.iter().enumerate() {
            tx.execute("UPDATE channels SET position=? WHERE id=?", params![i as i64, id])?;
        }
        let rest = ids.len() as i64;
        tx.execute("UPDATE channels SET position=position+? WHERE id NOT IN (SELECT value FROM json_each(?))", params![rest, serde_json::to_string(ids).unwrap()])?;
        tx.commit()?;
        Ok(())
    }
}


#[derive(Debug, Clone, Serialize)]
pub struct User {
    pub id: i64,
    pub username: String,
    pub admin: bool,
    #[serde(skip)]
    pub hash: String,
    #[serde(skip)]
    pub api_token: String,
    /// Streams simultáneos permitidos (0 = sin límite).
    pub max_streams: i64,
    /// Instante (segundos Unix) a partir del cual la cuenta deja de valer; `None` = nunca.
    pub expires_at: Option<i64>,
    /// Grupos de canales visibles; vacío = todos. Los administradores lo ven todo.
    pub groups: Vec<String>,
}

impl User {
    /// ¿La cuenta ya caducó en el instante `at`?
    pub fn expired(&self, at: i64) -> bool {
        self.expires_at.is_some_and(|t| t <= at)
    }
    /// ¿Puede ver los canales de este grupo? (sin distinguir mayúsculas, como el filtro `?group=` de las listas)
    pub fn sees_group(&self, group: &str) -> bool {
        self.admin || self.groups.is_empty() || {
            let g = group.to_lowercase();
            self.groups.iter().any(|x| x.to_lowercase() == g)
        }
    }
}

/// Lista de grupos tal y como se guarda: JSON, o `NULL` si no hay restricción.
fn groups_to_db(g: &[String]) -> Option<String> {
    (!g.is_empty()).then(|| serde_json::to_string(g).unwrap())
}

fn groups_from_db(t: Option<String>) -> Vec<String> {
    t.and_then(|t| serde_json::from_str(&t).ok()).unwrap_or_default()
}

fn urow(r: &rusqlite::Row) -> rusqlite::Result<User> {
    Ok(User {
        id: r.get(0)?,
        username: r.get(1)?,
        hash: r.get(2)?,
        admin: r.get::<_, i64>(3)? != 0,
        api_token: r.get(4)?,
        max_streams: r.get(5)?,
        expires_at: r.get(6)?,
        groups: groups_from_db(r.get(7)?),
    })
}
const UCOLS: &str = "id,username,hash,admin,api_token,max_streams,expires_at,visible_groups";

impl Db {
    pub fn user_count(&self) -> i64 {
        self.conn().query_row("SELECT COUNT(*) FROM users", [], |r| r.get(0)).unwrap()
    }
    /// Solo un nombre repetido es «el usuario ya existe»; un disco lleno o una base dañada son fallos del servidor.
    pub fn create_user(&self, name: &str, hash: &str, admin: bool, api_token: &str) -> DbResult<i64> {
        let c = self.conn();
        c.execute("INSERT INTO users(username,hash,admin,api_token) VALUES(?,?,?,?)", params![name, hash, admin as i64, api_token]).map_err(|e| {
            let e = DbErr::from(e);
            if e.conflict { DbErr { conflict: true, msg: "el usuario ya existe".into() } } else { e }
        })?;
        Ok(c.last_insert_rowid())
    }
    fn user_where(&self, cond: &str, v: impl rusqlite::ToSql) -> Option<User> {
        let c = self.conn();
        c.query_row(&format!("SELECT {UCOLS} FROM users WHERE {cond}"), [v], urow).optional().unwrap()
    }
    pub fn user_by_name(&self, n: &str) -> Option<User> {
        self.user_where("username=?", n.to_string())
    }
    pub fn user_by_id(&self, id: i64) -> Option<User> {
        self.user_where("id=?", id)
    }
    pub fn user_by_api_token(&self, t: &str) -> Option<User> {
        self.user_where("api_token=?", t.to_string())
    }
    pub fn users(&self) -> Vec<User> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {UCOLS} FROM users ORDER BY id")).unwrap();
        st.query_map([], urow).unwrap().flatten().collect()
    }
    pub fn delete_user(&self, id: i64) -> bool {
        self.try_delete_user(id).expect("no se pudo borrar el usuario")
    }
    pub fn try_delete_user(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM users WHERE id=?", [id])? > 0)
    }
    pub fn set_password(&self, id: i64, hash: &str) -> bool {
        self.try_set_password(id, hash).expect("no se pudo guardar la contraseña")
    }
    pub fn try_set_password(&self, id: i64, hash: &str) -> DbResult<bool> {
        let c = self.conn();
        let n = c.execute("UPDATE users SET hash=? WHERE id=?", params![hash, id])?;
        c.execute("DELETE FROM sessions WHERE user_id=?", [id])?;
        Ok(n > 0)
    }
    pub fn set_api_token(&self, id: i64, t: &str) -> bool {
        self.try_set_api_token(id, t).expect("no se pudo guardar el token")
    }
    pub fn try_set_api_token(&self, id: i64, t: &str) -> DbResult<bool> {
        Ok(self.conn().execute("UPDATE users SET api_token=? WHERE id=?", params![t, id])? > 0)
    }
    pub fn create_session(&self, token_hash: &str, user: i64, ttl_secs: i64) {
        self.try_create_session(token_hash, user, ttl_secs).expect("no se pudo crear la sesión")
    }
    pub fn try_create_session(&self, token_hash: &str, user: i64, ttl_secs: i64) -> DbResult<()> {
        let c = self.conn();
        c.execute("DELETE FROM sessions WHERE expires<?", [now()])?;
        c.execute("INSERT INTO sessions(token_hash,user_id,expires) VALUES(?,?,?)", params![token_hash, user, now() + ttl_secs])?;
        Ok(())
    }
    pub fn session_user(&self, token_hash: &str) -> Option<User> {
        let c = self.conn();
        c.query_row(
            &format!("SELECT u.id,u.username,u.hash,u.admin,u.api_token,u.max_streams,u.expires_at,u.visible_groups FROM sessions s JOIN users u ON u.id=s.user_id WHERE s.token_hash=? AND s.expires>?"),
            params![token_hash, now()],
            urow,
        )
        .optional()
        .unwrap()
    }
    pub fn delete_session(&self, token_hash: &str) {
        self.try_delete_session(token_hash).expect("no se pudo cerrar la sesión")
    }
    pub fn try_delete_session(&self, token_hash: &str) -> DbResult<()> {
        self.conn().execute("DELETE FROM sessions WHERE token_hash=?", [token_hash])?;
        Ok(())
    }
    /// Cambia los límites de un usuario; cada campo `None` se deja como estaba (`Some(None)` quita la caducidad).
    pub fn set_user_limits(&self, id: i64, max_streams: Option<i64>, expires_at: Option<Option<i64>>, groups: Option<&[String]>) -> bool {
        self.try_set_user_limits(id, max_streams, expires_at, groups).expect("no se pudieron guardar los límites")
    }
    pub fn try_set_user_limits(&self, id: i64, max_streams: Option<i64>, expires_at: Option<Option<i64>>, groups: Option<&[String]>) -> DbResult<bool> {
        let c = self.conn();
        if let Some(m) = max_streams {
            c.execute("UPDATE users SET max_streams=? WHERE id=?", params![m.max(0), id])?;
        }
        if let Some(e) = expires_at {
            c.execute("UPDATE users SET expires_at=? WHERE id=?", params![e, id])?;
        }
        if let Some(g) = groups {
            c.execute("UPDATE users SET visible_groups=? WHERE id=?", params![groups_to_db(g), id])?;
        }
        Ok(c.query_row("SELECT 1 FROM users WHERE id=?", [id], |_| Ok(())).optional()?.is_some())
    }
    /// Administradores sin caducar en `at`, sin contar al indicado: si es 0, ese es el último que puede entrar.
    pub fn active_admins_except(&self, id: i64, at: i64) -> i64 {
        self.conn()
            .query_row("SELECT COUNT(*) FROM users WHERE admin=1 AND id<>? AND (expires_at IS NULL OR expires_at>?)", params![id, at], |r| r.get(0))
            .unwrap()
    }
}


#[derive(Debug, Clone, Serialize)]
pub struct EpgSource {
    pub id: i64,
    pub name: String,
    pub url: Option<String>,
    pub refresh_hours: i64,
    pub last_refresh: i64,
    pub programmes: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct NowNext {
    pub now: Option<crate::epg::Prog>,
    pub next: Option<crate::epg::Prog>,
}

/// Cuánto se conserva en la guía un programa ya emitido (segundos).
pub const EPG_KEEP_PAST: i64 = 7 * 86400;

impl Db {
    pub fn epg_sources(&self) -> Vec<EpgSource> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT e.id,e.name,e.url,e.refresh_hours,e.last_refresh,(SELECT COUNT(*) FROM programmes WHERE source_id=e.id) FROM epg_sources e ORDER BY e.id")
            .unwrap();
        st.query_map([], |r| {
            Ok(EpgSource { id: r.get(0)?, name: r.get(1)?, url: r.get(2)?, refresh_hours: r.get(3)?, last_refresh: r.get(4)?, programmes: r.get(5)? })
        })
        .unwrap()
        .flatten()
        .collect()
    }
    pub fn epg_source(&self, id: i64) -> Option<EpgSource> {
        self.epg_sources().into_iter().find(|s| s.id == id)
    }
    pub fn add_epg_source(&self, name: &str, url: Option<&str>, refresh_hours: i64) -> i64 {
        self.try_add_epg_source(name, url, refresh_hours).expect("no se pudo guardar la guía")
    }
    pub fn try_add_epg_source(&self, name: &str, url: Option<&str>, refresh_hours: i64) -> DbResult<i64> {
        let c = self.conn();
        c.execute("INSERT INTO epg_sources(name,url,refresh_hours) VALUES(?,?,?)", params![name, url, refresh_hours])?;
        Ok(c.last_insert_rowid())
    }
    pub fn delete_epg_source(&self, id: i64) -> bool {
        self.try_delete_epg_source(id).expect("no se pudo borrar la guía")
    }
    pub fn try_delete_epg_source(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM epg_sources WHERE id=?", [id])? > 0)
    }
    /// Sustituye la programación de una fuente, conservando lo ya emitido durante `EPG_KEEP_PAST` (ver `try_replace_epg`).
    pub fn replace_programmes(&self, source: i64, progs: &[crate::epg::Prog]) -> usize {
        self.replace_epg(source, progs, &[])
    }

    /// Como `replace_programmes`, guardando además los canales que declara la guía.
    pub fn replace_epg(&self, source: i64, progs: &[crate::epg::Prog], channels: &[crate::epg::EpgChannel]) -> usize {
        self.try_replace_epg(source, progs, channels).expect("no se pudo guardar la guía")
    }
    /// Las guías solo traen de hoy en adelante: lo ya emitido se conserva `EPG_KEEP_PAST` para poder elegirlo en
    /// el catch-up. De cada canal que trae la guía nueva se sustituye todo lo que acaba después de su primer
    /// programa; de los que ya no trae, se quita solo lo que aún no había terminado.
    pub fn try_replace_epg(&self, source: i64, progs: &[crate::epg::Prog], channels: &[crate::epg::EpgChannel]) -> DbResult<usize> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        let at = now();
        let keep_after = at - EPG_KEEP_PAST;
        let mut first: std::collections::HashMap<&str, i64> = std::collections::HashMap::new();
        for p in progs.iter().filter(|p| p.stop > keep_after) {
            first.entry(p.channel.as_str()).and_modify(|m| *m = (*m).min(p.start)).or_insert(p.start);
        }
        tx.execute("DELETE FROM programmes WHERE source_id=? AND stop<=?", params![source, keep_after])?;
        let old: Vec<String> = {
            let mut st = tx.prepare("SELECT DISTINCT channel FROM programmes WHERE source_id=?")?;
            st.query_map([source], |r| r.get(0))?.flatten().collect()
        };
        {
            let mut st = tx.prepare("DELETE FROM programmes WHERE source_id=? AND channel=? AND stop>?")?;
            for ch in &old {
                st.execute(params![source, ch, first.get(ch.as_str()).copied().unwrap_or(at)])?;
            }
        }
        tx.execute("DELETE FROM epg_channels WHERE source_id=?", [source])?;
        {
            let mut st = tx.prepare("INSERT INTO epg_channels(source_id,id,name) VALUES(?,?,?)")?;
            for c in channels {
                st.execute(params![source, c.id, c.id])?;
                for n in c.names.iter().filter(|n| !n.is_empty() && **n != c.id) {
                    st.execute(params![source, c.id, n])?;
                }
            }
        }
        let mut n = 0;
        {
            let mut st = tx.prepare("INSERT INTO programmes(source_id,channel,start,stop,title,desc) VALUES(?,?,?,?,?,?)")?;
            for p in progs.iter().filter(|p| p.stop > keep_after) {
                st.execute(params![source, p.channel, p.start, p.stop, p.title, p.desc])?;
                n += 1;
            }
        }
        tx.execute("UPDATE epg_sources SET last_refresh=? WHERE id=?", params![now(), source])?;
        tx.commit()?;
        Ok(n)
    }
    fn prog_row(r: &rusqlite::Row) -> rusqlite::Result<crate::epg::Prog> {
        Ok(crate::epg::Prog { channel: r.get(0)?, start: r.get(1)?, stop: r.get(2)?, title: r.get(3)?, desc: r.get(4)? })
    }
    /// Programa actual y siguiente de cada canal de EPG (clave: id de XMLTV).
    pub fn now_next(&self, at: i64) -> std::collections::HashMap<String, NowNext> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT channel,start,stop,title,desc FROM programmes WHERE stop>? AND start<? ORDER BY channel,start")
            .unwrap();
        let mut map: std::collections::HashMap<String, NowNext> = std::collections::HashMap::new();
        for p in st.query_map(params![at, at + 12 * 3600], Self::prog_row).unwrap().flatten() {
            let e = map.entry(p.channel.clone()).or_insert(NowNext { now: None, next: None });
            if e.now.is_none() && p.start <= at {
                e.now = Some(p);
            } else if e.next.is_none() && p.start > at {
                e.next = Some(p);
            }
        }
        map
    }
    /// Programas de varios canales de EPG en una ventana de tiempo.
    pub fn programmes_between(&self, from: i64, to: i64) -> Vec<crate::epg::Prog> {
        let c = self.conn();
        let mut st = c.prepare("SELECT channel,start,stop,title,desc FROM programmes WHERE stop>? AND start<? ORDER BY channel,start").unwrap();
        st.query_map(params![from, to], Self::prog_row).unwrap().flatten().collect()
    }
    pub fn programmes_for(&self, epg_id: &str, from: i64, to: i64) -> Vec<crate::epg::Prog> {
        let c = self.conn();
        let mut st = c
            .prepare("SELECT channel,start,stop,title,desc FROM programmes WHERE channel=? AND stop>? AND start<? ORDER BY start")
            .unwrap();
        st.query_map(params![epg_id, from, to], Self::prog_row).unwrap().flatten().collect()
    }
}

impl Chan {
    /// Clave de EPG efectiva: la manual si existe, si no el `tvg-id` de la lista.
    pub fn epg_key(&self) -> Option<&str> {
        self.epg_id.as_deref().filter(|s| !s.is_empty()).or(Some(self.tvg_id.as_str()).filter(|s| !s.is_empty()))
    }
}


#[derive(Debug, Clone, Serialize)]
pub struct Recording {
    pub id: i64,
    pub channel_id: i64,
    pub channel_name: String,
    pub title: String,
    pub start: i64,
    pub stop: i64,
    /// scheduled | recording | done | failed | missed | stopped
    pub status: String,
    pub file: Option<String>,
    pub size: i64,
    pub error: Option<String>,
    /// Regla de grabación que la creó, inicio del programa (sin márgenes) y márgenes propios en minutos.
    pub rule_id: Option<i64>,
    pub prog_start: Option<i64>,
    pub pad_before: Option<i64>,
    pub pad_after: Option<i64>,
    /// Solo en las descargas de catch-up: cuándo se pidió (`start` y `stop` son los del programa, ya emitido).
    pub catchup_at: Option<i64>,
}

fn rrow(r: &rusqlite::Row) -> rusqlite::Result<Recording> {
    Ok(Recording { id: r.get(0)?, channel_id: r.get(1)?, channel_name: r.get(2)?, title: r.get(3)?, start: r.get(4)?, stop: r.get(5)?, status: r.get(6)?, file: r.get(7)?, size: r.get(8)?, error: r.get(9)?, rule_id: r.get(10)?, prog_start: r.get(11)?, pad_before: r.get(12)?, pad_after: r.get(13)?, catchup_at: r.get(14)? })
}
const RCOLS: &str = "id,channel_id,channel_name,title,start,stop,status,file,size,error,rule_id,prog_start,pad_before,pad_after,catchup_at";

impl Db {
    pub fn add_recording(&self, ch: &Chan, title: &str, start: i64, stop: i64) -> i64 {
        self.try_add_recording(ch, title, start, stop).expect("no se pudo guardar la grabación")
    }
    pub fn try_add_recording(&self, ch: &Chan, title: &str, start: i64, stop: i64) -> DbResult<i64> {
        let c = self.conn();
        c.execute("INSERT INTO recordings(channel_id,channel_name,title,start,stop,prog_start) VALUES(?,?,?,?,?,?)", params![ch.id, ch.name, title, start, stop, start])?;
        Ok(c.last_insert_rowid())
    }
    pub fn recordings(&self) -> Vec<Recording> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {RCOLS} FROM recordings ORDER BY start DESC,id DESC")).unwrap();
        st.query_map([], rrow).unwrap().flatten().collect()
    }
    pub fn recording(&self, id: i64) -> Option<Recording> {
        let c = self.conn();
        c.query_row(&format!("SELECT {RCOLS} FROM recordings WHERE id=?"), [id], rrow).optional().unwrap()
    }
    pub fn finish_recording(&self, id: i64, status: &str, file: Option<&str>, size: i64, error: Option<&str>) {
        self.try_finish_recording(id, status, file, size, error).expect("no se pudo guardar la grabación")
    }
    pub fn try_finish_recording(&self, id: i64, status: &str, file: Option<&str>, size: i64, error: Option<&str>) -> DbResult<()> {
        self.conn().execute("UPDATE recordings SET status=?,file=COALESCE(?,file),size=?,error=? WHERE id=?", params![status, file, size, error, id])?;
        Ok(())
    }
    /// Pasa a «recording» solo si seguía programada (evita dobles arranques).
    pub fn claim_recording(&self, id: i64, file: &str) -> bool {
        self.conn().execute("UPDATE recordings SET status='recording',file=? WHERE id=? AND status='scheduled'", params![file, id]).unwrap() > 0
    }
    pub fn due_recordings(&self, at: i64) -> Vec<Recording> {
        self.recordings().into_iter().filter(|r| r.status == "scheduled" && r.start <= at && r.stop > at).collect()
    }
    /// Programadas cuyo final ya pasó → «missed»; en curso al arrancar → «failed».
    pub fn sweep_recordings(&self, at: i64, startup: bool) {
        let c = self.conn();
        c.execute("UPDATE recordings SET status='missed' WHERE status='scheduled' AND stop<=?", [at]).unwrap();
        if startup {
            c.execute("UPDATE recordings SET status='failed',error='interrumpida por un reinicio' WHERE status='recording'", []).unwrap();
        }
    }
    pub fn delete_recording(&self, id: i64) -> Option<Recording> {
        self.try_delete_recording(id).expect("no se pudo borrar la grabación")
    }
    pub fn try_delete_recording(&self, id: i64) -> DbResult<Option<Recording>> {
        let Some(r) = self.recording(id) else { return Ok(None) };
        self.conn().execute("DELETE FROM recordings WHERE id=?", [id])?;
        Ok(Some(r))
    }
}


impl Db {
    /// Copia consistente de toda la base de datos en `path` (que no debe existir).
    pub fn backup_to(&self, path: &Path) -> rusqlite::Result<()> {
        self.conn().execute("VACUUM INTO ?", [path.to_string_lossy().as_ref()]).map(|_| ())
    }

    /// Sustituye el contenido por el de una copia, tras comprobar que es válida.
    pub fn restore_from(&self, path: &Path) -> Result<(), String> {
        let src = Connection::open_with_flags(path, rusqlite::OpenFlags::SQLITE_OPEN_READ_ONLY).map_err(|e| format!("no es una base de datos válida: {e}"))?;
        let ok: String = src.query_row("PRAGMA integrity_check", [], |r| r.get(0)).map_err(|e| format!("copia dañada: {e}"))?;
        if ok != "ok" {
            return Err(format!("copia dañada: {ok}"));
        }
        for t in ["accounts", "channels", "users", "sessions"] {
            let n: i64 = src.query_row("SELECT COUNT(*) FROM sqlite_master WHERE type='table' AND name=?", [t], |r| r.get(0)).map_err(|e| e.to_string())?;
            if n == 0 {
                return Err(format!("no parece una copia de Jineterr (falta la tabla {t})"));
            }
        }
        let mut dst = self.conn();
        let b = rusqlite::backup::Backup::new(&src, &mut dst).map_err(|e| e.to_string())?;
        b.run_to_completion(256, std::time::Duration::ZERO, None).map_err(|e| e.to_string())?;
        drop(b);
        // Una copia antigua puede no tener tablas o columnas añadidas después.
        migrate(&dst).map_err(|e| format!("copia restaurada, pero no se pudo actualizar su esquema: {e}"))?;
        Ok(())
    }
}


#[derive(Debug, Serialize, PartialEq)]
pub struct AutoMap {
    pub matched: usize,
    pub already: usize,
    /// Enlaces por semejanza (no exactos): «canal → id de guía», para revisarlos.
    pub approx: Vec<String>,
    pub unmatched: Vec<String>,
}

impl Db {
    /// Enlaza con la guía los canales sin `epg_id`: primero por coincidencia exacta con un id de la guía
    /// (tvg-id, tvg-name o nombre) y, si no, por nombre normalizado. No toca los ya enlazados a mano.
    pub fn automap(&self) -> AutoMap {
        self.try_automap().expect("no se pudo enlazar con la guía")
    }
    pub fn try_automap(&self) -> DbResult<AutoMap> {
        let entries: Vec<(String, String)> = {
            let c = self.conn();
            let mut st = c.prepare("SELECT id,name FROM epg_channels ORDER BY source_id,rowid").unwrap();
            st.query_map([], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect()
        };
        let ids: std::collections::HashSet<&str> = entries.iter().map(|(i, _)| i.as_str()).collect();
        let mut by_norm: std::collections::HashMap<String, &str> = std::collections::HashMap::new();
        for (id, _) in &entries {
            by_norm.entry(crate::epg::norm_name(id)).or_insert(id);
        }
        for (id, name) in &entries {
            by_norm.entry(crate::epg::norm_name(name)).or_insert(id);
        }
        let mut out = AutoMap { matched: 0, already: 0, approx: Vec::new(), unmatched: Vec::new() };
        let mut links: Vec<(String, i64)> = Vec::new();
        for ch in self.channels().into_iter().filter(|c| c.epg_id.as_deref().is_none_or(str::is_empty)) {
            if ids.contains(ch.tvg_id.as_str()) && !ch.tvg_id.is_empty() {
                out.already += 1;
                continue;
            }
            let cands = [ch.tvg_id.as_str(), ch.tvg_name.as_str(), ch.name.as_str()];
            let found = cands
                .iter()
                .filter(|c| !c.is_empty())
                .find_map(|c| ids.get(c).copied())
                .or_else(|| cands.iter().filter(|c| !c.is_empty()).find_map(|c| by_norm.get(&crate::epg::norm_name(c)).copied()));
            let mut approx = false;
            let found = found.or_else(|| {
                // Semejanza prudente: nombre contenido en exactamente un canal de la guía (o al revés), 5+ letras.
                let mut hit: std::collections::BTreeSet<&str> = Default::default();
                for c in cands.iter().filter(|c| !c.is_empty()) {
                    let nc = crate::epg::norm_name(c);
                    if nc.len() < 5 {
                        continue;
                    }
                    for (k, id) in &by_norm {
                        if k.len() >= 5 && (k.contains(&nc) || nc.contains(k.as_str())) {
                            hit.insert(id);
                        }
                    }
                    if !hit.is_empty() {
                        break;
                    }
                }
                (hit.len() == 1).then(|| {
                    approx = true;
                    *hit.iter().next().unwrap()
                })
            });
            match found {
                Some(id) => {
                    links.push((id.to_string(), ch.id));
                    out.matched += 1;
                    if approx {
                        out.approx.push(format!("{} → {}", ch.name, id));
                    }
                }
                None => out.unmatched.push(ch.name),
            }
        }
        // Todos los enlaces en una sola transacción: una escritura a disco en vez de una por canal.
        if !links.is_empty() {
            let mut c = self.conn();
            let tx = c.transaction()?;
            for (epg, ch) in &links {
                tx.execute("UPDATE channels SET epg_id=? WHERE id=?", params![epg, ch])?;
            }
            tx.commit()?;
        }
        Ok(out)
    }
}


#[derive(Debug, Clone, Serialize)]
pub struct SourceInfo {
    /// Id de la fila en `channel_sources` (solo las manuales se pueden borrar).
    pub id: Option<i64>,
    /// primary | merged | manual
    pub kind: &'static str,
    pub label: String,
    pub host: String,
    pub has_key: bool,
    #[serde(skip)]
    pub url: String,
    #[serde(skip)]
    pub key: Option<String>,
    /// Cuenta M3U de la que viene (`None` en las manuales).
    #[serde(skip)]
    pub account: Option<i64>,
}

fn host_of(url: &str) -> String {
    url.split("://").nth(1).unwrap_or(url).split(['/', '?', '#']).next().unwrap_or("").to_string()
}

#[derive(Debug, Serialize, PartialEq)]
pub struct MergeResult {
    pub merged: usize,
    pub groups: Vec<String>,
}

impl Db {
    /// Fuentes del canal por orden de prioridad: la principal, los duplicados fusionados y las manuales.
    pub fn sources(&self, channel: i64) -> Vec<SourceInfo> {
        let Some(ch) = self.channel(channel) else { return Vec::new() };
        let c = self.conn();
        let mk = |id, kind, label: String, url: String, key: Option<String>, account: Option<i64>| SourceInfo { id, kind, label, host: host_of(&url), has_key: key.is_some(), url, key, account };
        let mut out = vec![mk(None, "primary", "Principal".into(), ch.url.clone(), ch.key.clone(), Some(ch.account_id))];
        let mut st = c.prepare("SELECT name,url,key,account_id FROM channels WHERE merged_into=? ORDER BY position,id").unwrap();
        for (n, u, k, a) in st.query_map([channel], |r| Ok((r.get::<_, String>(0)?, r.get::<_, String>(1)?, r.get::<_, Option<String>>(2)?, r.get::<_, i64>(3)?))).unwrap().flatten() {
            out.push(mk(None, "merged", format!("Fusionado: {n}"), u, k, Some(a)));
        }
        let mut st = c.prepare("SELECT id,label,url,key FROM channel_sources WHERE channel_id=? ORDER BY id").unwrap();
        for (i, l, u, k) in st.query_map([channel], |r| Ok((r.get::<_, i64>(0)?, r.get::<_, String>(1)?, r.get::<_, String>(2)?, r.get::<_, Option<String>>(3)?))).unwrap().flatten() {
            out.push(mk(Some(i), "manual", if l.is_empty() { "Alternativa".into() } else { l }, u, k, None));
        }
        out
    }

    /// Todas las fuentes del canal para el proxy, por prioridad: con clave van por DASH+ClearKey y sin ella, directas.
    pub fn proxy_sources(&self, channel: i64) -> Vec<crate::hub::Src> {
        let profile = self.channel(channel).map(|c| c.profile).unwrap_or_default();
        // límite y User-Agent de cada cuenta: se leen una vez para todas las fuentes del canal
        let accs: std::collections::HashMap<i64, (usize, Option<String>)> = {
            let c = self.conn();
            let mut st = c.prepare("SELECT id,max_streams,user_agent FROM accounts").unwrap();
            st.query_map([], |r| Ok((r.get::<_, i64>(0)?, (r.get::<_, i64>(1)?.max(0) as usize, r.get::<_, Option<String>>(2)?)))).unwrap().flatten().collect()
        };
        self.sources(channel)
            .into_iter()
            .map(|s| {
                let (account_max, user_agent) = s.account.and_then(|a| accs.get(&a).cloned()).unwrap_or((0, None));
                crate::hub::Src { url: s.url, key: s.key, account: s.account, account_max, user_agent, profile }
            })
            .collect()
    }

    pub fn add_source(&self, channel: i64, url: &str, key: Option<&str>, label: &str) -> Option<i64> {
        self.try_add_source(channel, url, key, label).expect("no se pudo guardar la fuente")
    }
    pub fn try_add_source(&self, channel: i64, url: &str, key: Option<&str>, label: &str) -> DbResult<Option<i64>> {
        if self.channel(channel).is_none() {
            return Ok(None);
        }
        let c = self.conn();
        c.execute("INSERT INTO channel_sources(channel_id,url,key,label) VALUES(?,?,?,?)", params![channel, url, key.filter(|k| !k.is_empty()), label])?;
        Ok(Some(c.last_insert_rowid()))
    }

    pub fn delete_source(&self, id: i64) -> bool {
        self.try_delete_source(id).expect("no se pudo borrar la fuente")
    }
    pub fn try_delete_source(&self, id: i64) -> DbResult<bool> {
        Ok(self.conn().execute("DELETE FROM channel_sources WHERE id=?", [id])? > 0)
    }

    /// Intercambia la fuente manual con la principal del canal.
    pub fn promote_source(&self, id: i64) -> bool {
        self.try_promote_source(id).expect("no se pudo guardar la fuente")
    }
    pub fn try_promote_source(&self, id: i64) -> DbResult<bool> {
        let mut c = self.conn();
        let tx = c.transaction()?;
        let row: Option<(i64, String, Option<String>)> = tx.query_row("SELECT channel_id,url,key FROM channel_sources WHERE id=?", [id], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).optional()?;
        let Some((ch, url, key)) = row else { return Ok(false) };
        let (ou, ok): (String, Option<String>) = tx.query_row("SELECT url,key FROM channels WHERE id=?", [ch], |r| Ok((r.get(0)?, r.get(1)?)))?;
        tx.execute("UPDATE channels SET url=?,key=? WHERE id=?", params![url, key, ch])?;
        tx.execute("UPDATE channel_sources SET url=?,key=? WHERE id=?", params![ou, ok, id])?;
        tx.commit()?;
        Ok(true)
    }

    /// Agrupa canales habilitados con el mismo nombre normalizado: el primero queda como principal
    /// y los demás pasan a ser fuentes alternativas (siguen existiendo, ocultos, para que los refrescos los mantengan).
    pub fn merge_duplicates(&self) -> MergeResult {
        self.try_merge_duplicates().expect("no se pudieron fusionar los canales")
    }
    pub fn try_merge_duplicates(&self) -> DbResult<MergeResult> {
        let mut groups: std::collections::BTreeMap<String, Vec<Chan>> = Default::default();
        for ch in self.channels().into_iter().filter(|c| c.enabled) {
            let k = crate::epg::norm_name(&ch.name);
            if !k.is_empty() {
                groups.entry(k).or_default().push(ch);
            }
        }
        let mut out = MergeResult { merged: 0, groups: Vec::new() };
        let mut c = self.conn();
        let tx = c.transaction()?;
        for (_, mut g) in groups {
            if g.len() < 2 {
                continue;
            }
            g.sort_by_key(|c| (c.position, c.id));
            for d in &g[1..] {
                tx.execute("UPDATE channels SET merged_into=? WHERE id=?", params![g[0].id, d.id])?;
                out.merged += 1;
            }
            out.groups.push(format!("{} ({} fuentes)", g[0].name, g.len()));
        }
        tx.commit()?;
        Ok(out)
    }

    pub fn unmerge(&self, channel: i64) -> usize {
        self.try_unmerge(channel).expect("no se pudo separar el canal")
    }
    pub fn try_unmerge(&self, channel: i64) -> DbResult<usize> {
        Ok(self.conn().execute("UPDATE channels SET merged_into=NULL WHERE merged_into=?", [channel])?)
    }
}


impl Db {
    pub fn get_setting(&self, key: &str) -> Option<String> {
        self.conn().query_row("SELECT value FROM settings WHERE key=?", [key], |r| r.get(0)).optional().unwrap()
    }
    pub fn set_setting(&self, key: &str, value: &str) {
        self.try_set_setting(key, value).expect("no se pudo guardar el ajuste")
    }
    pub fn try_set_setting(&self, key: &str, value: &str) -> DbResult<()> {
        self.conn().execute("INSERT INTO settings(key,value) VALUES(?,?) ON CONFLICT(key) DO UPDATE SET value=excluded.value", params![key, value])?;
        Ok(())
    }
    /// Redirigir al origen los canales sin ClearKey en vez de pasarlos por el proxy (desactivado por defecto).
    pub fn direct_play(&self) -> bool {
        self.get_setting("direct_play").is_some_and(|v| v == "1")
    }
    pub fn set_direct_play(&self, on: bool) {
        self.set_setting("direct_play", if on { "1" } else { "0" });
    }
    pub fn try_set_direct_play(&self, on: bool) -> DbResult<()> {
        self.try_set_setting("direct_play", if on { "1" } else { "0" })
    }
}

#[derive(Debug, Serialize, PartialEq)]
pub struct GroupInfo {
    pub name: String,
    pub total: i64,
    pub enabled: i64,
}

impl Db {
    pub fn groups(&self) -> Vec<GroupInfo> {
        let c = self.conn();
        let mut st = c.prepare("SELECT grp,COUNT(*),COALESCE(SUM(enabled),0) FROM channels WHERE merged_into IS NULL GROUP BY grp ORDER BY grp COLLATE NOCASE").unwrap();
        st.query_map([], |r| Ok(GroupInfo { name: r.get(0)?, total: r.get(1)?, enabled: r.get(2)? })).unwrap().flatten().collect()
    }

    /// Activa o desactiva un grupo entero. La regla se recuerda: los canales nuevos de ese grupo
    /// que lleguen en futuras importaciones nacen con ese estado.
    pub fn set_group(&self, group: &str, enabled: bool) -> usize {
        self.try_set_group(group, enabled).expect("no se pudo guardar el grupo")
    }
    pub fn try_set_group(&self, group: &str, enabled: bool) -> DbResult<usize> {
        let c = self.conn();
        c.execute("INSERT INTO group_rules(grp,enabled) VALUES(?,?) ON CONFLICT(grp) DO UPDATE SET enabled=excluded.enabled", params![group, enabled as i64])?;
        Ok(c.execute("UPDATE channels SET enabled=? WHERE grp=? AND merged_into IS NULL", params![enabled as i64, group])?)
    }
}

/// Historial de visionado: se borra lo de más de 30 días y se conservan como mucho 50 000 filas.
pub const HISTORY_DAYS: i64 = 30;
pub const HISTORY_MAX_ROWS: i64 = 50_000;

/// Una visualización terminada, para guardarla.
#[derive(Debug, Clone)]
pub struct NewHistory {
    pub username: String,
    pub user_id: i64,
    pub channel_id: i64,
    pub channel_name: String,
    pub kind: String,
    pub ip: String,
    pub client: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct HistoryRow {
    pub id: i64,
    pub user: String,
    pub channel_id: i64,
    pub channel: String,
    pub kind: String,
    pub ip: String,
    pub client: String,
    pub started_at: i64,
    pub ended_at: i64,
    pub bytes: i64,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct TopItem {
    pub name: String,
    pub sessions: i64,
    pub seconds: i64,
    pub bytes: i64,
}

#[derive(Debug, Default, Serialize, PartialEq)]
pub struct TopStats {
    pub channels: Vec<TopItem>,
    pub users: Vec<TopItem>,
}

/// Escapa `%`, `_` y `\` para usar el texto en un `LIKE ... ESCAPE '\'`.
fn like_escape(t: &str) -> String {
    t.replace('\\', "\\\\").replace('%', "\\%").replace('_', "\\_")
}

impl Db {
    /// Guarda una visualización y poda: fuera lo anterior a 30 días y lo que exceda las 50 000 filas.
    pub fn add_history(&self, h: &NewHistory) {
        self.add_history_with(h, now(), HISTORY_DAYS * 86400, HISTORY_MAX_ROWS);
    }

    pub fn add_history_with(&self, h: &NewHistory, at: i64, max_age: i64, max_rows: i64) {
        let c = self.conn();
        if c.execute(
            "INSERT INTO watch_history(username,user_id,channel_id,channel_name,kind,ip,client,started_at,ended_at,bytes) VALUES(?,?,?,?,?,?,?,?,?,?)",
            params![h.username, h.user_id, h.channel_id, h.channel_name, h.kind, h.ip, h.client, h.started_at, h.ended_at, h.bytes],
        )
        .is_err()
        {
            return;
        }
        let id = c.last_insert_rowid();
        let _ = c.execute("DELETE FROM watch_history WHERE ended_at<?", [at - max_age]);
        // Los ids crecen con cada inserción: lo que quede por debajo de `id - tope` sobra.
        let _ = c.execute("DELETE FROM watch_history WHERE id<=?", [id - max_rows]);
    }

    /// Últimas visualizaciones (más recientes primero); `user` exacto (sin distinguir mayúsculas) y `channel` por id o por trozo del nombre.
    pub fn history(&self, limit: i64, user: Option<&str>, channel: Option<&str>) -> Vec<HistoryRow> {
        let c = self.conn();
        let chan = channel.map(str::trim).filter(|t| !t.is_empty());
        let chan_id: Option<i64> = chan.and_then(|t| t.parse().ok());
        let chan_like: Option<String> = chan.map(|t| format!("%{}%", like_escape(t)));
        let mut st = c
            .prepare(
                "SELECT id,username,channel_id,channel_name,kind,ip,client,started_at,ended_at,bytes FROM watch_history
                 WHERE (?1 IS NULL OR username=?1 COLLATE NOCASE)
                   AND (?2 IS NULL OR (?3 IS NOT NULL AND channel_id=?3) OR (?3 IS NULL AND channel_name LIKE ?2 ESCAPE '\\'))
                 ORDER BY ended_at DESC,id DESC LIMIT ?4",
            )
            .unwrap();
        st.query_map(params![user.filter(|u| !u.is_empty()), chan_like, chan_id, limit.clamp(1, 1000)], |r| {
            Ok(HistoryRow { id: r.get(0)?, user: r.get(1)?, channel_id: r.get(2)?, channel: r.get(3)?, kind: r.get(4)?, ip: r.get(5)?, client: r.get(6)?, started_at: r.get(7)?, ended_at: r.get(8)?, bytes: r.get(9)? })
        })
        .unwrap()
        .flatten()
        .collect()
    }

    /// Canales y usuarios más vistos desde `since`, por tiempo total de visionado.
    pub fn history_top(&self, since: i64) -> TopStats {
        let c = self.conn();
        let q = |sql: &str| -> Vec<TopItem> {
            let mut st = c.prepare(sql).unwrap();
            st.query_map([since], |r| Ok(TopItem { name: r.get(0)?, sessions: r.get(1)?, seconds: r.get(2)?, bytes: r.get(3)? })).unwrap().flatten().collect()
        };
        TopStats {
            channels: q("SELECT MAX(channel_name),COUNT(*),SUM(MAX(ended_at-started_at,0)),SUM(bytes) FROM watch_history WHERE ended_at>=?1 GROUP BY channel_id ORDER BY 3 DESC,2 DESC LIMIT 10"),
            users: q("SELECT username,COUNT(*),SUM(MAX(ended_at-started_at,0)),SUM(bytes) FROM watch_history WHERE ended_at>=?1 GROUP BY username ORDER BY 3 DESC,2 DESC LIMIT 10"),
        }
    }

    pub fn history_count(&self) -> i64 {
        self.conn().query_row("SELECT COUNT(*) FROM watch_history", [], |r| r.get(0)).unwrap()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    fn ch(n: &str, u: &str) -> Channel {
        Channel { name: n.into(), group: "G".into(), logo: String::new(), tvg_id: String::new(), tvg_name: String::new(), number: None, catchup: None, catchup_days: None, url: u.into(), key: None }
    }
    #[test]
    fn sync_keeps_edits_and_removes() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        assert_eq!(db.sync_account(a, &[ch("uno", "http://1"), ch("dos", "http://2")]), SyncResult { added: 2, updated: 0, removed: 0 });
        let id = db.channels()[0].id;
        assert!(db.update_channel(id, &Patch { name: Some("Mi Uno".into()), number: Some(7), enabled: Some(false), ..Default::default() }));
        let r = db.sync_account(a, &[ch("uno", "http://1"), ch("tres", "http://3")]);
        assert_eq!(r, SyncResult { added: 1, updated: 1, removed: 1 });
        let cs = db.channels();
        assert_eq!(cs.len(), 2);
        let c = db.channel(id).unwrap();
        assert_eq!((c.name.as_str(), c.number, c.enabled), ("Mi Uno", Some(7), false));
    }
    /// Un refresco conserva lo ya emitido (la guía nueva solo trae de hoy en adelante) durante una semana.
    #[test]
    fn epg_refresh_keeps_a_week_of_past_programmes() {
        use crate::epg::Prog;
        let db = Db::open(Path::new(":memory:")).unwrap();
        let src = db.add_epg_source("E", None, 0);
        let other = db.add_epg_source("Otra", None, 0);
        let t = now();
        let p = |c: &str, s: i64, e: i64, n: &str| Prog { channel: c.into(), start: t + s, stop: t + e, title: n.into(), desc: String::new() };
        let titles = |c: &str| -> Vec<String> { db.programmes_for(c, t - 30 * 86400, t + 30 * 86400).into_iter().map(|x| x.title).collect() };
        db.replace_programmes(other, &[p("a.es", -7200, -3600, "de otra fuente")]);
        db.replace_programmes(src, &[p("a.es", -86400, -82800, "ayer"), p("a.es", -3600, 600, "ahora viejo"), p("a.es", 600, 1200, "luego viejo"), p("b.es", -86400, -82800, "b ayer"), p("b.es", 3600, 7200, "b futuro")]);
        // La guía nueva empieza hoy, cambia lo que estaba en curso y ya no trae b.es.
        let n = db.replace_programmes(src, &[p("a.es", -1800, 900, "ahora"), p("a.es", 900, 1800, "luego"), p("c.es", 0, 600, "nuevo")]);
        assert_eq!(n, 3);
        assert_eq!(titles("a.es"), ["ayer", "de otra fuente", "ahora", "luego"], "lo pasado se queda; lo que pisa la guía nueva se sustituye");
        assert_eq!(titles("b.es"), ["b ayer"], "de un canal que desaparece solo se quita lo no emitido");
        assert_eq!(titles("c.es"), ["nuevo"]);
        // Repetir el mismo refresco no duplica nada.
        db.replace_programmes(src, &[p("a.es", -1800, 900, "ahora"), p("a.es", 900, 1800, "luego"), p("c.es", 0, 600, "nuevo")]);
        assert_eq!(titles("a.es").len(), 4);
        // Pasada la semana, lo antiguo se va con el siguiente refresco.
        db.conn().execute("UPDATE programmes SET start=start-?1, stop=stop-?1 WHERE title IN ('ayer','b ayer')", [EPG_KEEP_PAST]).unwrap();
        db.replace_programmes(src, &[p("a.es", -1800, 900, "ahora")]);
        assert_eq!(titles("a.es"), ["de otra fuente", "ahora"]);
        assert!(titles("b.es").is_empty());
    }
    #[test]
    fn epg_now_next() {
        use crate::epg::Prog;
        let db = Db::open(Path::new(":memory:")).unwrap();
        let src = db.add_epg_source("E", None, 0);
        let t = now();
        let p = |s: i64, e: i64, n: &str| Prog { channel: "a.es".into(), start: t + s, stop: t + e, title: n.into(), desc: String::new() };
        let n = db.replace_programmes(src, &[p(-3600, -60, "pasado"), p(-60, 600, "ahora"), p(600, 1200, "luego"), p(1200, 1800, "mas tarde"), p(-9 * 86400, -8 * 86400, "viejo")]);
        assert_eq!(n, 4);
        let m = db.now_next(t);
        let nn = &m["a.es"];
        assert_eq!(nn.now.as_ref().unwrap().title, "ahora");
        assert_eq!(nn.next.as_ref().unwrap().title, "luego");
        assert_eq!(db.programmes_for("a.es", t, t + 7200).len(), 3);
        assert!(db.delete_epg_source(src));
        assert!(db.now_next(t).is_empty());
    }
    #[test]
    fn automap_by_name() {
        use crate::epg::EpgChannel;
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        let mk = |n: &str, tn: &str, tid: &str| Channel { tvg_name: tn.into(), tvg_id: tid.into(), ..ch(n, &format!("u-{n}")) };
        db.sync_account(a, &[mk("LA 1 HD", "La 1 HD", ""), mk("ANTENA 3 HD", "", ""), mk("Cañón TV", "", ""), mk("Sin guia", "", ""), mk("VE PLUS", "", ""), mk("GOL", "", ""), mk("x", "", "ya.es"), mk("Manual", "", "")]);
        let m = db.channels().into_iter().find(|c| c.name == "Manual").unwrap();
        db.update_channel(m.id, &Patch { epg_id: Some("elegido".into()), ..Default::default() });
        let src = db.add_epg_source("E", None, 0);
        let e = |id: &str, n: &[&str]| EpgChannel { id: id.into(), names: n.iter().map(|x| x.to_string()).collect() };
        db.replace_epg(src, &[], &[e("La 1 HD", &["La 1"]), e("Antena 3 HD", &["Antena 3"]), e("c1", &["Canon TV"]), e("ya.es", &[]), e("manual", &[]), e("VE PLUS TV", &[]), e("Golf Channel", &[])]);
        let r = db.automap();
        assert_eq!((r.matched, r.already), (4, 1));
        assert_eq!(r.approx, vec!["VE PLUS → VE PLUS TV".to_string()]);
        assert_eq!(r.unmatched, vec!["Sin guia".to_string(), "GOL".to_string()]);
        let by = |n: &str| db.channels().into_iter().find(|c| c.name == n).unwrap().epg_id;
        assert_eq!(by("LA 1 HD").as_deref(), Some("La 1 HD"));
        assert_eq!(by("ANTENA 3 HD").as_deref(), Some("Antena 3 HD"));
        assert_eq!(by("Cañón TV").as_deref(), Some("c1"));
        assert_eq!(by("Manual").as_deref(), Some("elegido"), "no pisa lo manual");
        assert_eq!(db.automap().matched, 0, "idempotente");
    }
    #[test]
    fn sources_and_merge() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        let b = db.add_account("B", None, 0);
        let mut k = ch("La 1 HD", "http://a/1");
        k.key = Some("k1".into());
        db.sync_account(a, &[k, ch("Otro", "http://a/2")]);
        db.sync_account(b, &[ch("LA 1", "http://b/1"), ch("Solo B", "http://b/3")]);
        assert_eq!(db.channels().len(), 4);
        let r = db.merge_duplicates();
        assert_eq!(r.merged, 1);
        assert_eq!(r.groups, vec!["La 1 HD (2 fuentes)".to_string()]);
        let vis = db.channels();
        assert_eq!(vis.len(), 3, "el duplicado queda oculto");
        let main = vis.iter().find(|c| c.name == "La 1 HD").unwrap();
        assert_eq!(main.extra_sources, 1);
        let s = db.sources(main.id);
        assert_eq!(s.iter().map(|x| x.kind).collect::<Vec<_>>(), ["primary", "merged"]);
        assert!(s[0].has_key && !s[1].has_key);
        let m = db.add_source(main.id, "http://c/1", Some("kk"), "Respaldo").unwrap();
        assert_eq!(db.sources(main.id).len(), 3);
        assert!(db.promote_source(m));
        let s = db.sources(main.id);
        assert_eq!((s[0].url.as_str(), s[2].url.as_str()), ("http://c/1", "http://a/1"));
        assert!(db.delete_source(m) && db.sources(main.id).len() == 2);
        // el proxy recibe todas las fuentes, con o sin clave, y sabe de qué cuenta viene cada una
        let m2 = db.add_source(main.id, "http://c/2", None, "").unwrap();
        let p = db.proxy_sources(main.id);
        assert_eq!(
            p,
            vec![
                crate::hub::Src { url: "http://c/1".into(), key: Some("kk".into()), account: Some(a), ..Default::default() },
                crate::hub::Src { url: "http://b/1".into(), key: None, account: Some(b), ..Default::default() },
                crate::hub::Src { url: "http://c/2".into(), key: None, account: None, ..Default::default() },
            ]
        );
        let otro = vis.iter().find(|c| c.name == "Otro").unwrap();
        assert_eq!(db.proxy_sources(otro.id), vec![crate::hub::Src { url: "http://a/2".into(), key: None, account: Some(a), ..Default::default() }]);
        assert!(db.delete_source(m2));
        // un refresco de la cuenta B mantiene el duplicado oculto
        db.sync_account(b, &[ch("LA 1", "http://b/1"), ch("Solo B", "http://b/3")]);
        assert_eq!(db.channels().len(), 3);
        assert_eq!(db.unmerge(main.id), 1);
        assert_eq!(db.channels().len(), 4);
    }
    #[test]
    fn account_limit_ua_and_profile_reach_the_proxy() {
        use crate::stream::Profile;
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        let b = db.add_account("B", None, 0);
        assert_eq!((db.account(a).unwrap().max_streams, db.account(a).unwrap().user_agent), (0, None), "por defecto: sin límite ni UA");
        db.set_account_opts(a, 2, Some("VLC/3.0"));
        db.sync_account(a, &[ch("Uno", "http://a/1")]);
        db.sync_account(b, &[ch("UNO", "http://b/1")]);
        db.merge_duplicates();
        let c = db.channels().into_iter().find(|c| c.name == "Uno").unwrap();
        assert_eq!(c.profile, Profile::Copy);
        let m = db.add_source(c.id, "http://m/1", None, "").unwrap();
        let p = db.proxy_sources(c.id);
        assert_eq!((p[0].account_max, p[0].user_agent.as_deref()), (2, Some("VLC/3.0")));
        assert_eq!((p[1].account_max, p[1].user_agent.clone()), (0, None), "la cuenta B no tiene ajustes");
        assert_eq!((p[2].account, p[2].account_max, p[2].user_agent.clone()), (None, 0, None), "las manuales no tienen cuenta");
        // el perfil es del canal y llega a todas sus fuentes
        assert!(db.update_channel(c.id, &Patch { profile: Some(Profile::Audio), ..Default::default() }));
        assert_eq!(db.channel(c.id).unwrap().profile, Profile::Audio);
        assert!(db.proxy_sources(c.id).iter().all(|s| s.profile == Profile::Audio));
        // un refresco de la cuenta no pisa el perfil
        db.sync_account(a, &[ch("Uno", "http://a/1")]);
        assert_eq!(db.channel(c.id).unwrap().profile, Profile::Audio);
        // actualizar la cuenta: lo no indicado se conserva y un UA vacío lo quita
        assert!(db.update_account(a, &AccountPatch { max_streams: Some(5), ..Default::default() }));
        let acc = db.account(a).unwrap();
        assert_eq!((acc.max_streams, acc.user_agent.as_deref()), (5, Some("VLC/3.0")));
        assert!(db.update_account(a, &AccountPatch { user_agent: Some(String::new()), name: Some("Z".into()), ..Default::default() }));
        let acc = db.account(a).unwrap();
        assert_eq!((acc.max_streams, acc.user_agent, acc.name.as_str()), (5, None, "Z"));
        assert!(!db.update_account(999, &AccountPatch::default()));
        db.delete_source(m);
    }
    #[test]
    fn account_opts_validation() {
        assert_eq!(check_account_opts(Some(0), Some("")).unwrap(), None);
        assert_eq!(check_account_opts(Some(1000), Some(" UA ")).unwrap().as_deref(), Some("UA"));
        assert!(check_account_opts(Some(-1), None).is_err());
        assert!(check_account_opts(Some(1001), None).is_err());
        assert!(check_account_opts(None, Some("x\ny")).is_err());
        assert!(check_account_opts(None, Some(&"u".repeat(300))).is_err());
        assert_eq!(check_account_opts(None, None).unwrap(), None);
    }
    #[test]
    fn direct_play_setting() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        assert!(!db.direct_play(), "desactivado por defecto");
        db.set_direct_play(true);
        assert!(db.direct_play());
        db.set_direct_play(false);
        assert!(!db.direct_play());
    }
    #[test]
    fn group_rules_survive_imports() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        let g = |n: &str, grp: &str, u: &str| Channel { group: grp.into(), ..ch(n, u) };
        db.sync_account(a, &[g("c1", "Cine", "u1"), g("c2", "Cine", "u2"), g("n1", "Noticias", "u3")]);
        assert_eq!(db.groups(), vec![GroupInfo { name: "Cine".into(), total: 2, enabled: 2 }, GroupInfo { name: "Noticias".into(), total: 1, enabled: 1 }]);
        assert_eq!(db.set_group("Cine", false), 2);
        assert_eq!(db.groups()[0].enabled, 0);
        // llega un canal nuevo de un grupo desactivado y otro de un grupo sin regla
        db.sync_account(a, &[g("c1", "Cine", "u1"), g("c2", "Cine", "u2"), g("c3", "Cine", "u4"), g("n1", "Noticias", "u3"), g("d1", "Deportes", "u5")]);
        let by = |n: &str| db.channels().into_iter().find(|c| c.name == n).unwrap().enabled;
        assert!(!by("c3"), "nace desactivado por la regla del grupo");
        assert!(by("d1") && by("n1"));
        assert_eq!(db.set_group("Cine", true), 3);
        assert!(by("c3"));
    }
    #[test]
    fn recordings_lifecycle() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        db.sync_account(a, &[ch("a", "u1")]);
        let c = db.channels()[0].clone();
        let t = now();
        let past = db.add_recording(&c, "pasada", t - 7200, t - 3600);
        let due = db.add_recording(&c, "ahora", t - 10, t + 600);
        let later = db.add_recording(&c, "luego", t + 3600, t + 7200);
        db.sweep_recordings(t, false);
        assert_eq!(db.recording(past).unwrap().status, "missed");
        assert_eq!(db.due_recordings(t).iter().map(|r| r.id).collect::<Vec<_>>(), vec![due]);
        assert!(db.claim_recording(due, "f.ts"));
        assert!(!db.claim_recording(due, "f.ts"), "no se reclama dos veces");
        db.sweep_recordings(t, true);
        assert_eq!(db.recording(due).unwrap().status, "failed");
        assert_eq!(db.recording(later).unwrap().status, "scheduled");
        assert!(db.delete_recording(later).is_some() && db.delete_recording(later).is_none());
    }
    #[test]
    fn backup_and_restore() {
        let dir = std::env::temp_dir().join(format!("ck-bk-{}", now()));
        std::fs::create_dir_all(&dir).unwrap();
        let db = Db::open(&dir.join("a.db")).unwrap();
        let a = db.add_account("A", None, 0);
        db.sync_account(a, &[ch("uno", "u1"), ch("dos", "u2")]);
        db.create_user("admin", "h", true, "tok").unwrap();
        let bk = dir.join("copia.db");
        db.backup_to(&bk).unwrap();
        db.delete_account(a);
        assert!(db.channels().is_empty());
        db.restore_from(&bk).unwrap();
        assert_eq!(db.channels().len(), 2);
        assert!(db.user_by_name("admin").is_some());
        std::fs::write(dir.join("basura.db"), b"esto no es sqlite").unwrap();
        assert!(db.restore_from(&dir.join("basura.db")).is_err());
        let vacia = Connection::open(dir.join("vacia.db")).unwrap();
        vacia.execute("CREATE TABLE x(a)", []).unwrap();
        drop(vacia);
        assert!(db.restore_from(&dir.join("vacia.db")).unwrap_err().contains("Jineterr"));
        assert_eq!(db.channels().len(), 2, "un restore fallido no toca los datos");
        std::fs::remove_dir_all(&dir).unwrap();
    }
    #[test]
    fn reorder_and_cascade() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        db.sync_account(a, &[ch("a", "u1"), ch("b", "u2"), ch("c", "u3")]);
        let ids: Vec<i64> = db.channels().iter().map(|c| c.id).collect();
        db.reorder(&[ids[2], ids[0]]);
        let names: Vec<String> = db.channels().into_iter().map(|c| c.name).collect();
        assert_eq!(names, ["c", "a", "b"]);
        assert!(db.delete_account(a));
        assert!(db.channels().is_empty());
    }
}

#[cfg(test)]
mod restore_tests {
    use super::*;

    /// Una copia de una versión anterior (sin `merged_into`, `tvg_name`, `epg_id`, catch-up ni las tablas
    /// añadidas después) debe poder restaurarse y usarse sin reiniciar.
    #[test]
    fn restore_old_backup_migrates_schema() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("clearkey-20260101000000.db");
        {
            let c = Connection::open(&old).unwrap();
            c.execute_batch(
                "CREATE TABLE accounts(id INTEGER PRIMARY KEY, name TEXT NOT NULL, url TEXT,
                   refresh_hours INTEGER NOT NULL DEFAULT 0, last_refresh INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE channels(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, src_name TEXT NOT NULL,
                   name TEXT NOT NULL, grp TEXT NOT NULL DEFAULT '', logo TEXT NOT NULL DEFAULT '', tvg_id TEXT NOT NULL DEFAULT '',
                   url TEXT NOT NULL, key TEXT, number INTEGER, enabled INTEGER NOT NULL DEFAULT 1, position INTEGER NOT NULL DEFAULT 0,
                   edited_name INTEGER NOT NULL DEFAULT 0, edited_grp INTEGER NOT NULL DEFAULT 0, edited_logo INTEGER NOT NULL DEFAULT 0,
                   UNIQUE(account_id, src_name, url));
                 CREATE TABLE users(id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, hash TEXT NOT NULL,
                   admin INTEGER NOT NULL DEFAULT 0, api_token TEXT NOT NULL UNIQUE);
                 CREATE TABLE sessions(token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL, expires INTEGER NOT NULL);
                 INSERT INTO accounts(id,name) VALUES(1,'Vieja');
                 INSERT INTO channels(account_id,src_name,name,url) VALUES(1,'uno','Uno','http://1');",
            )
            .unwrap();
        }
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.restore_from(&old).unwrap();
        let cs = db.channels();
        assert_eq!(cs.len(), 1);
        assert_eq!((cs[0].name.as_str(), cs[0].extra_sources, cs[0].epg_id.clone()), ("Uno", 0, None));
        assert!(db.groups().len() == 1 && db.epg_sources().is_empty() && db.recordings().is_empty());
        assert_eq!(db.get_setting("x"), None);
        // las columnas de límite, User-Agent y perfil también se añaden, con sus valores por defecto
        let acc = db.account(1).unwrap();
        assert_eq!((acc.max_streams, acc.user_agent), (0, None));
        assert_eq!(cs[0].profile, crate::stream::Profile::Copy);
        assert_eq!(db.proxy_sources(cs[0].id)[0].account_max, 0);
        // y se puede seguir escribiendo con el esquema actual
        assert_eq!(db.merge_duplicates().merged, 0);
        assert_eq!(db.automap().matched, 0);
    }

    /// Un pánico con el cerrojo tomado no deja la base de datos inservible.
    #[test]
    fn poisoned_lock_recovers() {
        let db = std::sync::Arc::new(Db::open(Path::new(":memory:")).unwrap());
        let d2 = db.clone();
        let _ = std::thread::spawn(move || {
            let _g = d2.0.lock().unwrap();
            panic!("fallo simulado");
        })
        .join();
        assert!(db.0.is_poisoned());
        assert_eq!(db.user_count(), 0);
        db.set_setting("k", "v");
        assert_eq!(db.get_setting("k").as_deref(), Some("v"));
    }
}

#[cfg(test)]
mod user_tests {
    use super::*;

    fn user(admin: bool, groups: &[&str]) -> User {
        User { id: 1, username: "u".into(), admin, hash: String::new(), api_token: String::new(), max_streams: 0, expires_at: None, groups: groups.iter().map(|g| g.to_string()).collect() }
    }

    #[test]
    fn expiry_check() {
        let mut u = user(false, &[]);
        assert!(!u.expired(1000), "sin caducidad nunca caduca");
        u.expires_at = Some(1000);
        assert!(!u.expired(999));
        assert!(u.expired(1000), "caduca justo en el instante indicado");
        assert!(u.expired(5000));
    }

    #[test]
    fn group_filter() {
        assert!(user(false, &[]).sees_group("Cine"), "sin lista ve todo");
        let u = user(false, &["Cine", ""]);
        assert!(u.sees_group("cine") && u.sees_group("CINE"), "sin distinguir mayúsculas");
        assert!(u.sees_group(""), "«sin grupo» también se puede permitir");
        assert!(!u.sees_group("Deportes"));
        assert!(user(true, &["Cine"]).sees_group("Deportes"), "el administrador lo ve todo");
    }

    #[test]
    fn user_limits_roundtrip() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let id = db.create_user("ana", "h", false, "t1").unwrap();
        let u = db.user_by_id(id).unwrap();
        assert_eq!((u.max_streams, u.expires_at, u.groups.len()), (0, None, 0));
        let g = vec!["Cine".to_string(), "Noticias".to_string()];
        assert!(db.set_user_limits(id, Some(2), Some(Some(5000)), Some(&g)));
        let u = db.user_by_api_token("t1").unwrap();
        assert_eq!((u.max_streams, u.expires_at, u.groups.clone()), (2, Some(5000), g.clone()));
        // un campo ausente no toca los demás; `Some(None)` quita la caducidad; lista vacía = todos
        assert!(db.set_user_limits(id, None, Some(None), Some(&[])));
        let u = db.user_by_id(id).unwrap();
        assert_eq!((u.max_streams, u.expires_at, u.groups.len()), (2, None, 0));
        assert!(!db.set_user_limits(999, Some(1), None, None), "usuario inexistente");
        // la sesión devuelve los mismos campos
        db.set_user_limits(id, None, Some(Some(7)), Some(&g));
        db.create_session("h1", id, 3600);
        let s = db.session_user("h1").unwrap();
        assert_eq!((s.expires_at, s.groups), (Some(7), g));
    }

    #[test]
    fn last_active_admin() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.create_user("a", "h", true, "ta").unwrap();
        let b = db.create_user("b", "h", true, "tb").unwrap();
        let _u = db.create_user("u", "h", false, "tu").unwrap();
        assert_eq!(db.active_admins_except(a, 100), 1);
        db.set_user_limits(b, None, Some(Some(50)), None);
        assert_eq!(db.active_admins_except(a, 100), 0, "b ya caducó: a es el último");
        assert_eq!(db.active_admins_except(a, 10), 1, "antes de su caducidad b cuenta");
    }

    fn row(user: &str, ch: i64, name: &str, start: i64, end: i64, bytes: i64) -> NewHistory {
        NewHistory { username: user.into(), user_id: 1, channel_id: ch, channel_name: name.into(), kind: "live".into(), ip: "10.0.0.1".into(), client: "VLC".into(), started_at: start, ended_at: end, bytes }
    }

    #[test]
    fn history_pruning() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let day = 86400;
        let t = 100 * day;
        // por edad: lo que terminó hace más de 30 días se va al insertar
        db.add_history_with(&row("a", 1, "Viejo", t - 40 * day, t - 40 * day + 60, 10), t - 40 * day, 30 * day, 1000);
        db.add_history_with(&row("a", 1, "Reciente", t - 10, t, 10), t, 30 * day, 1000);
        assert_eq!(db.history(10, None, None).iter().map(|h| h.channel.as_str()).collect::<Vec<_>>(), ["Reciente"]);
        // por número: nunca más de 5 filas
        for i in 0..12 {
            db.add_history_with(&row("a", 2, &format!("c{i}"), t, t + i, 1), t + i, 30 * day, 5);
        }
        assert_eq!(db.history_count(), 5);
        let names: Vec<String> = db.history(10, None, None).into_iter().map(|h| h.channel).collect();
        assert_eq!(names, ["c11", "c10", "c9", "c8", "c7"], "se conservan las más recientes");
        // los topes por defecto son los del enunciado
        assert_eq!((HISTORY_DAYS, HISTORY_MAX_ROWS), (30, 50_000));
    }

    #[test]
    fn history_filters_and_top() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let t = now();
        db.add_history(&row("ana", 1, "La 1", t - 600, t - 300, 1000));
        db.add_history(&row("ana", 2, "100%_Cine", t - 300, t - 200, 500));
        db.add_history(&row("Luis", 1, "La 1", t - 200, t - 100, 2000));
        db.add_history(&row("Luis", 1, "La 1", t - 5 * 86400 - 200, t - 5 * 86400, 7));
        assert_eq!(db.history(100, Some("ANA"), None).len(), 2, "usuario sin distinguir mayúsculas");
        assert_eq!(db.history(100, None, Some("1")).len(), 3, "un número es el id del canal");
        assert_eq!(db.history(100, None, Some("la ")).len(), 3, "por trozo de nombre");
        assert_eq!(db.history(100, None, Some("%")).len(), 1, "los comodines del LIKE no se interpretan");
        assert_eq!(db.history(100, Some("Luis"), Some("Cine")).len(), 0);
        assert_eq!(db.history(1, None, None).len(), 1);
        let top = db.history_top(t - 7 * 86400);
        assert_eq!(top.channels[0], TopItem { name: "La 1".into(), sessions: 3, seconds: 300 + 100 + 200, bytes: 3007 });
        assert_eq!(top.users.len(), 2);
        assert_eq!(top.users[0], TopItem { name: "ana".into(), sessions: 2, seconds: 400, bytes: 1500 });
        assert!(db.history_top(t + 1).channels.is_empty(), "nada tan reciente");
    }

    /// Una copia de una versión anterior (sin las columnas de límites ni el historial) se actualiza al restaurarla.
    #[test]
    fn migration_on_old_users_schema() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("jineterr-20260101000000.db");
        {
            let c = Connection::open(&old).unwrap();
            c.execute_batch(
                "CREATE TABLE accounts(id INTEGER PRIMARY KEY, name TEXT NOT NULL, url TEXT,
                   refresh_hours INTEGER NOT NULL DEFAULT 0, last_refresh INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE channels(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, src_name TEXT NOT NULL,
                   name TEXT NOT NULL, grp TEXT NOT NULL DEFAULT '', logo TEXT NOT NULL DEFAULT '', tvg_id TEXT NOT NULL DEFAULT '',
                   url TEXT NOT NULL, key TEXT, number INTEGER, enabled INTEGER NOT NULL DEFAULT 1, position INTEGER NOT NULL DEFAULT 0,
                   edited_name INTEGER NOT NULL DEFAULT 0, edited_grp INTEGER NOT NULL DEFAULT 0, edited_logo INTEGER NOT NULL DEFAULT 0,
                   UNIQUE(account_id, src_name, url));
                 CREATE TABLE users(id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, hash TEXT NOT NULL,
                   admin INTEGER NOT NULL DEFAULT 0, api_token TEXT NOT NULL UNIQUE);
                 CREATE TABLE sessions(token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL, expires INTEGER NOT NULL);
                 INSERT INTO users(username,hash,admin,api_token) VALUES('viejo','h',1,'tok');",
            )
            .unwrap();
        }
        let db = Db::open(Path::new(":memory:")).unwrap();
        db.restore_from(&old).unwrap();
        let u = db.user_by_name("viejo").unwrap();
        assert_eq!((u.admin, u.max_streams, u.expires_at, u.groups.len()), (true, 0, None, 0));
        assert!(db.set_user_limits(u.id, Some(3), None, None));
        assert_eq!(db.user_by_id(u.id).unwrap().max_streams, 3);
        assert_eq!(db.history_count(), 0);
        db.add_history(&row("viejo", 1, "x", now() - 5, now(), 3));
        assert_eq!(db.history_count(), 1);
        // volver a migrar una base ya migrada no falla ni duplica columnas
        migrate(&db.conn()).unwrap();
    }
}

#[cfg(test)]
mod error_tests {
    use super::*;

    /// Un fallo de la base de datos en una escritura es un `Err` con mensaje, no un pánico.
    #[test]
    fn write_errors_are_results_not_panics() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.create_user("ana", "h", false, "tok-a").unwrap();
        let dup = db.create_user("ana", "h2", false, "tok-z").unwrap_err();
        assert!(dup.conflict && dup.msg == "el usuario ya existe");
        let b = db.create_user("bob", "h", false, "tok-b").unwrap();
        // violación de UNIQUE: conflicto (409 en la API)
        let e = db.try_set_api_token(b, "tok-a").unwrap_err();
        assert!(e.conflict && !e.msg.is_empty(), "{e}");
        assert!(db.try_set_api_token(a, "tok-nuevo").unwrap());
        // canal inexistente: None, no error
        assert!(db.try_add_source(999, "http://x", None, "").unwrap().is_none());
        // tabla desaparecida (copia dañada): error de servidor, sin pánico en la variante `try_`
        db.conn().execute("DROP TABLE settings", []).unwrap();
        let e = db.try_set_setting("k", "v").unwrap_err();
        assert!(!e.conflict && e.msg == "error de base de datos", "{e}");
        assert!(db.try_set_direct_play(true).is_err());
        // las variantes sin `try_` conservan su comportamiento (pánico), que la capa de axum convierte en 500
        let r = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| db.set_setting("k", "v")));
        assert!(r.is_err());
        // y la conexión sigue usable tras el pánico
        assert_eq!(db.user_count(), 2);
    }
}
