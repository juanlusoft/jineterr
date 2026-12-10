//! H8: DVR: márgenes, reglas de grabación automática y retención.
use crate::{
    chanmgmt::match_text,
    db::{Chan, Db, Recording},
    recorder::Recorder,
};
use rusqlite::{OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeSet, HashMap};

/// Tope de grabaciones que crea una pasada de las reglas, y ventana de EPG que se mira (48 h).
pub const MAX_PER_PASS: usize = 200;
pub const HORIZON: i64 = 48 * 3600;
const MAX_PAD: i64 = 60;
const MAX_RETENTION_DAYS: i64 = 3650;
const MAX_KEEP: i64 = 1000;

#[derive(Debug, Clone, Copy, Serialize, Deserialize, PartialEq)]
pub struct DvrSettings {
    /// Minutos que se empieza antes y se acaba después del programa (0–60).
    pub pad_before: i64,
    pub pad_after: i64,
    /// Días tras los que se borran las grabaciones terminadas (0 = nunca).
    pub retention_days: i64,
}

impl DvrSettings {
    pub fn checked(&self) -> Result<(), String> {
        if !(0..=MAX_PAD).contains(&self.pad_before) || !(0..=MAX_PAD).contains(&self.pad_after) {
            return Err(format!("los márgenes van de 0 a {MAX_PAD} minutos"));
        }
        if !(0..=MAX_RETENTION_DAYS).contains(&self.retention_days) {
            return Err(format!("la retención va de 0 a {MAX_RETENTION_DAYS} días (0 = para siempre)"));
        }
        Ok(())
    }
}

/// Intervalo de grabación de un programa con sus márgenes (minutos).
pub fn padded(start: i64, stop: i64, before_min: i64, after_min: i64) -> (i64, i64) {
    ((start - before_min.clamp(0, MAX_PAD) * 60).max(0), stop + after_min.clamp(0, MAX_PAD) * 60)
}

/// Datos que acompañan a una grabación creada desde la guía o por una regla.
#[derive(Debug, Clone, Default)]
pub struct RecMeta {
    /// Inicio del programa, sin márgenes (clave para no programar dos veces lo mismo).
    pub prog_start: i64,
    pub rule_id: Option<i64>,
    pub pad_before: Option<i64>,
    pub pad_after: Option<i64>,
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct RecRule {
    pub id: i64,
    pub name: String,
    /// `None` = cualquier canal.
    pub channel_id: Option<i64>,
    /// contains | equals
    pub mode: String,
    pub title: String,
    /// No volver a programar un programa (canal + título + inicio) que ya se programó, aunque se haya borrado.
    pub only_new: bool,
    pub enabled: bool,
    /// Grabaciones terminadas de la regla que se conservan (0 = todas).
    pub keep_last: i64,
    pub pad_before: Option<i64>,
    pub pad_after: Option<i64>,
}

fn yes() -> bool {
    true
}

#[derive(Debug, Clone, Deserialize)]
pub struct RecRuleBody {
    #[serde(default)]
    pub name: String,
    pub channel_id: Option<i64>,
    #[serde(default = "contains")]
    pub mode: String,
    pub title: String,
    #[serde(default = "yes")]
    pub only_new: bool,
    #[serde(default = "yes")]
    pub enabled: bool,
    #[serde(default)]
    pub keep_last: i64,
    pub pad_before: Option<i64>,
    pub pad_after: Option<i64>,
}

fn contains() -> String {
    "contains".into()
}

impl RecRuleBody {
    pub fn checked(&self) -> Result<RecRuleBody, String> {
        let b = RecRuleBody { name: self.name.trim().to_string(), title: self.title.trim().to_string(), ..self.clone() };
        if !["contains", "equals"].contains(&b.mode.as_str()) {
            return Err("el modo debe ser «contains» o «equals»".into());
        }
        if b.title.is_empty() || b.title.chars().count() > 200 {
            return Err("el título a buscar debe tener entre 1 y 200 caracteres".into());
        }
        if b.name.chars().count() > 100 {
            return Err("el nombre de la regla es demasiado largo".into());
        }
        if !(0..=MAX_KEEP).contains(&b.keep_last) {
            return Err(format!("«conservar las últimas» va de 0 a {MAX_KEEP}"));
        }
        if [b.pad_before, b.pad_after].iter().flatten().any(|p| !(0..=MAX_PAD).contains(p)) {
            return Err(format!("los márgenes van de 0 a {MAX_PAD} minutos"));
        }
        Ok(b)
    }
}

const RR_COLS: &str = "id,name,channel_id,mode,title,only_new,enabled,keep_last,pad_before,pad_after";

fn rr_row(r: &rusqlite::Row) -> rusqlite::Result<RecRule> {
    Ok(RecRule { id: r.get(0)?, name: r.get(1)?, channel_id: r.get(2)?, mode: r.get(3)?, title: r.get(4)?, only_new: r.get::<_, i64>(5)? != 0, enabled: r.get::<_, i64>(6)? != 0, keep_last: r.get(7)?, pad_before: r.get(8)?, pad_after: r.get(9)? })
}

impl Db {
    pub fn dvr_settings(&self) -> DvrSettings {
        let get = |k: &str, max: i64| self.get_setting(k).and_then(|v| v.parse::<i64>().ok()).unwrap_or(0).clamp(0, max);
        DvrSettings { pad_before: get("rec_pad_before", MAX_PAD), pad_after: get("rec_pad_after", MAX_PAD), retention_days: get("rec_retention_days", MAX_RETENTION_DAYS) }
    }

    /// Formato en que quedan las grabaciones terminadas: `mkv` (por defecto) o `ts`.
    pub fn rec_format(&self) -> &'static str {
        match self.get_setting("rec_format").as_deref() {
            Some("ts") => "ts",
            _ => "mkv",
        }
    }
    pub fn set_rec_format(&self, f: &str) -> Result<(), String> {
        match f {
            "mkv" | "ts" => {
                self.set_setting("rec_format", f);
                Ok(())
            }
            _ => Err("el formato de grabación es «mkv» o «ts»".into()),
        }
    }

    pub fn set_dvr_settings(&self, s: &DvrSettings) -> Result<(), String> {
        s.checked()?;
        self.set_setting("rec_pad_before", &s.pad_before.to_string());
        self.set_setting("rec_pad_after", &s.pad_after.to_string());
        self.set_setting("rec_retention_days", &s.retention_days.to_string());
        Ok(())
    }

    /// Como `add_recording`, con la regla que la creó, el inicio del programa y los márgenes aplicados.
    pub fn add_recording_meta(&self, ch: &Chan, title: &str, start: i64, stop: i64, m: &RecMeta) -> i64 {
        self.try_add_recording_meta(ch, title, start, stop, m).expect("no se pudo guardar la grabación")
    }
    pub fn try_add_recording_meta(&self, ch: &Chan, title: &str, start: i64, stop: i64, m: &RecMeta) -> crate::db::DbResult<i64> {
        let c = self.conn();
        c.execute(
            "INSERT INTO recordings(channel_id,channel_name,title,start,stop,prog_start,rule_id,pad_before,pad_after) VALUES(?,?,?,?,?,?,?,?,?)",
            params![ch.id, ch.name, title, start, stop, m.prog_start, m.rule_id, m.pad_before, m.pad_after],
        )?;
        Ok(c.last_insert_rowid())
    }

    /// Alta de una descarga de catch-up: nace ya «recording» (el programa ya se emitió, así que el planificador
    /// no debe tocarla) y con el archivo asignado. `stem` es la parte del nombre de archivo tras el id.
    pub fn try_add_catchup_recording(&self, ch: &Chan, title: &str, start: i64, stop: i64, at: i64, stem: &str) -> crate::db::DbResult<Recording> {
        let id = {
            let c = self.conn();
            c.execute(
                "INSERT INTO recordings(channel_id,channel_name,title,start,stop,prog_start,status,catchup_at) VALUES(?,?,?,?,?,?,'recording',?)",
                params![ch.id, ch.name, title, start, stop, start, at],
            )?;
            let id = c.last_insert_rowid();
            c.execute("UPDATE recordings SET file=? WHERE id=?", params![format!("{id}-{stem}.ts"), id])?;
            id
        };
        Ok(self.recording(id).expect("la grabación recién creada existe"))
    }

    pub fn rec_rules(&self) -> Vec<RecRule> {
        let c = self.conn();
        let mut st = c.prepare(&format!("SELECT {RR_COLS} FROM rec_rules ORDER BY id")).unwrap();
        st.query_map([], rr_row).unwrap().flatten().collect()
    }

    pub fn rec_rule(&self, id: i64) -> Option<RecRule> {
        self.conn().query_row(&format!("SELECT {RR_COLS} FROM rec_rules WHERE id=?"), [id], rr_row).optional().unwrap()
    }

    pub fn add_rec_rule(&self, b: &RecRuleBody) -> Result<i64, String> {
        let b = b.checked()?;
        let c = self.conn();
        if let Some(ch) = b.channel_id {
            c.query_row("SELECT 1 FROM channels WHERE id=?", [ch], |_| Ok(())).optional().unwrap().ok_or("canal no encontrado")?;
        }
        let n: i64 = c.query_row("SELECT COUNT(*) FROM rec_rules", [], |r| r.get(0)).unwrap();
        if n >= 500 {
            return Err("máximo 500 reglas de grabación".into());
        }
        c.execute(
            "INSERT INTO rec_rules(name,channel_id,mode,title,only_new,enabled,keep_last,pad_before,pad_after) VALUES(?,?,?,?,?,?,?,?,?)",
            params![b.name, b.channel_id, b.mode, b.title, b.only_new as i64, b.enabled as i64, b.keep_last, b.pad_before, b.pad_after],
        )
        .unwrap();
        Ok(c.last_insert_rowid())
    }

    pub fn update_rec_rule(&self, id: i64, b: &RecRuleBody) -> Result<bool, String> {
        let b = b.checked()?;
        let c = self.conn();
        if let Some(ch) = b.channel_id {
            c.query_row("SELECT 1 FROM channels WHERE id=?", [ch], |_| Ok(())).optional().unwrap().ok_or("canal no encontrado")?;
        }
        Ok(c.execute(
            "UPDATE rec_rules SET name=?,channel_id=?,mode=?,title=?,only_new=?,enabled=?,keep_last=?,pad_before=?,pad_after=? WHERE id=?",
            params![b.name, b.channel_id, b.mode, b.title, b.only_new as i64, b.enabled as i64, b.keep_last, b.pad_before, b.pad_after, id],
        )
        .unwrap()
            > 0)
    }

    /// Borra la regla; las grabaciones que creó se quedan, sin regla.
    pub fn delete_rec_rule(&self, id: i64) -> bool {
        let mut c = self.conn();
        let tx = c.transaction().unwrap();
        tx.execute("UPDATE recordings SET rule_id=NULL WHERE rule_id=?", [id]).unwrap();
        let n = tx.execute("DELETE FROM rec_rules WHERE id=?", [id]).unwrap();
        tx.commit().unwrap();
        n > 0
    }

    /// Pasada de las reglas sobre la guía de las próximas 48 h: crea las grabaciones que falten.
    pub fn scan_rec_rules(&self, at: i64) -> usize {
        self.scan_rec_rules_max(at, MAX_PER_PASS)
    }

    /// Como `scan_rec_rules`, con un tope explícito de grabaciones creadas.
    pub fn scan_rec_rules_max(&self, at: i64, max: usize) -> usize {
        let rules: Vec<RecRule> = self.rec_rules().into_iter().filter(|r| r.enabled).collect();
        if rules.is_empty() {
            return 0;
        }
        let cfg = self.dvr_settings();
        let chans = self.channels();
        let mut by_key: HashMap<&str, Vec<&Chan>> = HashMap::new();
        for c in chans.iter().filter(|c| c.enabled) {
            if let Some(k) = c.epg_key() {
                by_key.entry(k).or_default().push(c);
            }
        }
        // Solo programas que aún no han empezado, los más próximos primero (si se llega al tope, lo urgente va antes).
        let mut progs: Vec<_> = self.programmes_between(at, at + HORIZON).into_iter().filter(|p| p.start >= at).collect();
        progs.sort_by(|a, b| (a.start, &a.channel).cmp(&(b.start, &b.channel)));
        let mut conn = self.conn();
        let tx = conn.transaction().unwrap();
        let mut created = 0;
        'progs: for p in &progs {
            let Some(cs) = by_key.get(p.channel.as_str()) else { continue };
            for c in cs {
                let Some(rule) = rules.iter().find(|r| r.channel_id.is_none_or(|id| id == c.id) && match_text(&r.mode, &p.title, &r.title)) else { continue };
                let exists: bool = tx
                    .query_row("SELECT 1 FROM recordings WHERE channel_id=? AND title=? AND COALESCE(prog_start,start)=?", params![c.id, p.title, p.start], |_| Ok(()))
                    .optional()
                    .unwrap()
                    .is_some();
                if exists {
                    continue;
                }
                if rule.only_new {
                    let seen: bool = tx.query_row("SELECT 1 FROM rec_seen WHERE channel_id=? AND title=? AND prog_start=?", params![c.id, p.title, p.start], |_| Ok(())).optional().unwrap().is_some();
                    if seen {
                        continue;
                    }
                }
                let (pb, pa) = (rule.pad_before.unwrap_or(cfg.pad_before), rule.pad_after.unwrap_or(cfg.pad_after));
                let (start, stop) = padded(p.start, p.stop, pb, pa);
                if stop <= at || stop <= start || stop - start > 12 * 3600 {
                    continue;
                }
                tx.execute(
                    "INSERT INTO recordings(channel_id,channel_name,title,start,stop,prog_start,rule_id,pad_before,pad_after) VALUES(?,?,?,?,?,?,?,?,?)",
                    params![c.id, c.name, p.title, start, stop, p.start, rule.id, rule.pad_before, rule.pad_after],
                )
                .unwrap();
                tx.execute("INSERT OR IGNORE INTO rec_seen(channel_id,title,prog_start) VALUES(?,?,?)", params![c.id, p.title, p.start]).unwrap();
                created += 1;
                if created >= max {
                    break 'progs;
                }
            }
        }
        // La memoria de «solo nuevos» no necesita guardar programas de hace más de una semana.
        tx.execute("DELETE FROM rec_seen WHERE prog_start<?", [at - 7 * 86400]).unwrap();
        tx.commit().unwrap();
        created
    }

    /// Borra la grabación solo si ya terminó (no una programada ni una en curso). Devuelve la fila borrada.
    pub fn delete_finished_recording(&self, id: i64) -> Option<Recording> {
        let r = self.recording(id).filter(|r| is_finished(&r.status))?;
        let n = self.conn().execute("DELETE FROM recordings WHERE id=? AND status IN ('done','stopped')", [id]).unwrap();
        (n > 0).then_some(r)
    }

    /// Grabaciones terminadas que la retención manda borrar ahora.
    pub fn retention_candidates(&self, at: i64) -> Vec<i64> {
        let keep: HashMap<i64, i64> = self.rec_rules().into_iter().filter(|r| r.keep_last > 0).map(|r| (r.id, r.keep_last)).collect();
        select_retention(&self.recordings(), &keep, self.dvr_settings().retention_days, at)
    }
}

fn is_finished(status: &str) -> bool {
    matches!(status, "done" | "stopped")
}

/// Qué grabaciones terminadas se borran: las que superan la retención global (días desde que acabaron o,
/// en una descarga de catch-up, desde que se pidió) y,
/// por regla (`keep`: id → cuántas conservar), las más antiguas más allá de ese número.
/// Nunca elige una grabación programada o en curso.
pub fn select_retention(recs: &[Recording], keep: &HashMap<i64, i64>, days: i64, at: i64) -> Vec<i64> {
    let mut out: BTreeSet<i64> = BTreeSet::new();
    let fin: Vec<&Recording> = recs.iter().filter(|r| is_finished(&r.status)).collect();
    if days > 0 {
        out.extend(fin.iter().filter(|r| r.catchup_at.unwrap_or(r.stop).max(r.stop) < at - days * 86400).map(|r| r.id));
    }
    let mut by_rule: HashMap<i64, Vec<&Recording>> = HashMap::new();
    for r in &fin {
        if let Some(rid) = r.rule_id.filter(|id| keep.contains_key(id)) {
            by_rule.entry(rid).or_default().push(r);
        }
    }
    for (rid, mut v) in by_rule {
        v.sort_by(|a, b| (b.start, b.id).cmp(&(a.start, a.id)));
        out.extend(v.iter().skip(keep[&rid] as usize).map(|r| r.id));
    }
    out.into_iter().collect()
}

/// Aplica la retención: borra fila y archivo de cada candidata (el archivo solo si está dentro de la carpeta
/// de grabaciones). Devuelve cuántas borró; una grabación en curso no se toca.
pub fn run_retention(db: &Db, rec: &Recorder, at: i64) -> usize {
    let mut n = 0;
    for id in db.retention_candidates(at) {
        if rec.is_active(id) {
            continue;
        }
        if let Some(r) = db.delete_finished_recording(id) {
            if let Some(f) = r.file {
                crate::recorder::remove_in(&rec.dir, &f);
            }
            n += 1;
        }
    }
    n
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::now, epg::Prog, m3u::Channel};
    use std::path::Path;

    fn setup() -> (Db, i64, Chan) {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        let mk = |n: &str, id: &str| Channel { name: n.into(), group: "G".into(), logo: String::new(), tvg_id: id.into(), tvg_name: String::new(), number: None, catchup: None, catchup_days: None, url: format!("http://{n}"), key: None };
        db.sync_account(a, &[mk("Uno", "uno.es"), mk("Dos", "dos.es")]);
        let c = db.channels().into_iter().find(|c| c.name == "Uno").unwrap();
        (db, a, c)
    }
    fn prog(ch: &str, title: &str, start: i64, dur: i64) -> Prog {
        Prog { channel: ch.into(), start, stop: start + dur, title: title.into(), desc: String::new() }
    }
    fn rule(title: &str) -> RecRuleBody {
        RecRuleBody { name: String::new(), channel_id: None, mode: "contains".into(), title: title.into(), only_new: true, enabled: true, keep_last: 0, pad_before: None, pad_after: None }
    }
    fn epg(db: &Db, progs: &[Prog]) {
        let s = db.add_epg_source("E", None, 0);
        db.replace_programmes(s, progs);
    }

    #[test]
    fn padding_math_and_settings() {
        assert_eq!(padded(10_000, 13_600, 5, 10), (10_000 - 300, 13_600 + 600));
        assert_eq!(padded(100, 200, 60, 0), (0, 200), "no baja de 0");
        assert_eq!(padded(10_000, 13_600, 999, -3), (10_000 - 3600, 13_600), "se acota a 0–60");
        let db = Db::open(Path::new(":memory:")).unwrap();
        assert_eq!(db.dvr_settings(), DvrSettings { pad_before: 0, pad_after: 0, retention_days: 0 });
        db.set_dvr_settings(&DvrSettings { pad_before: 5, pad_after: 15, retention_days: 30 }).unwrap();
        assert_eq!(db.dvr_settings(), DvrSettings { pad_before: 5, pad_after: 15, retention_days: 30 });
        for bad in [DvrSettings { pad_before: 61, pad_after: 0, retention_days: 0 }, DvrSettings { pad_before: 0, pad_after: -1, retention_days: 0 }, DvrSettings { pad_before: 0, pad_after: 0, retention_days: 4000 }] {
            assert!(db.set_dvr_settings(&bad).is_err());
        }
        assert_eq!(db.dvr_settings().pad_after, 15, "un valor inválido no cambia nada");
        assert_eq!(db.rec_format(), "mkv", "por defecto, MKV");
        db.set_rec_format("ts").unwrap();
        assert_eq!(db.rec_format(), "ts");
        assert!(db.set_rec_format("avi").is_err() && db.rec_format() == "ts");
    }

    #[test]
    fn rule_validation_and_crud() {
        let (db, _, c) = setup();
        assert!(db.add_rec_rule(&RecRuleBody { mode: "regex".into(), ..rule("x") }).is_err());
        assert!(db.add_rec_rule(&rule("  ")).is_err());
        assert!(db.add_rec_rule(&RecRuleBody { keep_last: -1, ..rule("x") }).is_err());
        assert!(db.add_rec_rule(&RecRuleBody { pad_after: Some(61), ..rule("x") }).is_err());
        assert!(db.add_rec_rule(&RecRuleBody { channel_id: Some(9999), ..rule("x") }).is_err());
        let id = db.add_rec_rule(&RecRuleBody { channel_id: Some(c.id), keep_last: 3, pad_before: Some(2), ..rule(" Telediario ") }).unwrap();
        let r = db.rec_rule(id).unwrap();
        assert_eq!((r.title.as_str(), r.channel_id, r.keep_last, r.pad_before, r.only_new, r.enabled), ("Telediario", Some(c.id), 3, Some(2), true, true));
        assert!(db.update_rec_rule(id, &RecRuleBody { enabled: false, only_new: false, ..rule("Otro") }).unwrap());
        let r = db.rec_rule(id).unwrap();
        assert_eq!((r.title.as_str(), r.enabled, r.only_new, r.channel_id), ("Otro", false, false, None));
        assert!(!db.update_rec_rule(9999, &rule("x")).unwrap());
        assert!(db.delete_rec_rule(id) && !db.delete_rec_rule(id) && db.rec_rules().is_empty());
    }

    #[test]
    fn scan_creates_matches_with_padding_and_dedupes() {
        let (db, _, uno) = setup();
        let t = now();
        epg(&db, &[
            prog("uno.es", "Telediario 1", t + 3600, 1800),
            prog("uno.es", "telediario 2", t + 7200, 1800),
            prog("uno.es", "Película", t + 7200, 3600),
            prog("dos.es", "Telediario 1", t + 3600, 1800),
            prog("uno.es", "Telediario ya empezado", t - 600, 3600),
            prog("uno.es", "Telediario lejano", t + 3 * 86400, 1800),
        ]);
        db.set_dvr_settings(&DvrSettings { pad_before: 2, pad_after: 5, retention_days: 0 }).unwrap();
        let rid = db.add_rec_rule(&RecRuleBody { channel_id: Some(uno.id), ..rule("TELEDIARIO") }).unwrap();
        assert_eq!(db.scan_rec_rules(t), 2, "solo el canal de la regla, sin lo ya empezado ni lo lejano");
        let rs = db.recordings();
        let r = rs.iter().find(|r| r.title == "Telediario 1").unwrap();
        assert_eq!((r.start, r.stop, r.prog_start, r.rule_id, r.status.as_str()), (t + 3600 - 120, t + 5400 + 300, Some(t + 3600), Some(rid), "scheduled"));
        assert_eq!(db.scan_rec_rules(t), 0, "una segunda pasada no duplica");
        assert_eq!(db.scan_rec_rules(t + 600), 0);
        // «solo nuevos»: aunque se borre, no se vuelve a programar
        assert!(db.delete_recording(r.id).is_some());
        assert_eq!(db.scan_rec_rules(t), 0);
        // sin «solo nuevos» se vuelve a crear lo que falte, pero nunca dos veces lo mismo
        db.update_rec_rule(rid, &RecRuleBody { channel_id: Some(uno.id), only_new: false, ..rule("TELEDIARIO") }).unwrap();
        assert_eq!(db.scan_rec_rules(t), 1);
        assert_eq!(db.scan_rec_rules(t), 0);
        assert_eq!(db.recordings().len(), 2);
        // una grabación manual del mismo programa también cuenta como ya programada
        let m = db.add_recording(&uno, "Película", t + 7200, t + 10800);
        db.add_rec_rule(&rule("película")).unwrap();
        assert_eq!(db.scan_rec_rules(t), 0, "ya hay una grabación de ese programa");
        assert!(db.delete_recording(m).is_some());
        assert_eq!(db.scan_rec_rules(t), 1, "una regla sin canal sirve para cualquiera");
    }

    #[test]
    fn rule_padding_overrides_defaults_and_disabled_rules_do_nothing() {
        let (db, _, _) = setup();
        let t = now();
        epg(&db, &[prog("dos.es", "Serie", t + 3600, 1800)]);
        db.set_dvr_settings(&DvrSettings { pad_before: 10, pad_after: 10, retention_days: 0 }).unwrap();
        let rid = db.add_rec_rule(&RecRuleBody { enabled: false, pad_before: Some(0), pad_after: Some(1), ..rule("serie") }).unwrap();
        assert_eq!(db.scan_rec_rules(t), 0);
        db.update_rec_rule(rid, &RecRuleBody { pad_before: Some(0), pad_after: Some(1), ..rule("serie") }).unwrap();
        assert_eq!(db.scan_rec_rules(t), 1);
        let r = &db.recordings()[0];
        assert_eq!((r.start, r.stop), (t + 3600, t + 5400 + 60));
    }

    #[test]
    fn scan_is_bounded_and_prefers_the_soonest() {
        let (db, _, _) = setup();
        let t = now();
        let progs: Vec<Prog> = (0..10).map(|i| prog("uno.es", "Serie", t + 600 + i * 1800, 600)).collect();
        epg(&db, &progs);
        db.add_rec_rule(&rule("serie")).unwrap();
        assert_eq!(db.scan_rec_rules_max(t, 3), 3);
        let mut starts: Vec<i64> = db.recordings().iter().map(|r| r.prog_start.unwrap()).collect();
        starts.sort();
        assert_eq!(starts, vec![t + 600, t + 2400, t + 4200], "los tres más cercanos");
        assert_eq!(db.scan_rec_rules_max(t, 100), 7, "la siguiente pasada sigue donde se quedó");
        assert_eq!(MAX_PER_PASS, 200);
    }

    fn rec(id: i64, status: &str, start: i64, stop: i64, rule: Option<i64>) -> Recording {
        Recording { id, channel_id: 1, channel_name: "c".into(), title: "t".into(), start, stop, status: status.into(), file: None, size: 0, error: None, rule_id: rule, prog_start: None, pad_before: None, pad_after: None, catchup_at: None }
    }

    #[test]
    fn retention_selection() {
        let at = 100 * 86400;
        let day = 86400;
        let recs = vec![
            rec(1, "done", at - 40 * day, at - 40 * day + 100, None),
            rec(2, "done", at - 5 * day, at - 5 * day + 100, None),
            rec(3, "recording", at - 50 * day, at - 49 * day, None),
            rec(4, "scheduled", at - 50 * day, at - 49 * day, None),
            rec(5, "stopped", at - 31 * day, at - 31 * day + 100, Some(7)),
            rec(6, "failed", at - 90 * day, at - 90 * day + 100, None),
            rec(10, "done", at - 4 * day, at - 4 * day + 100, Some(9)),
            rec(11, "done", at - 3 * day, at - 3 * day + 100, Some(9)),
            rec(12, "done", at - 2 * day, at - 2 * day + 100, Some(9)),
            rec(13, "recording", at - 1 * day, at + 100, Some(9)),
        ];
        let none = HashMap::new();
        assert!(select_retention(&recs, &none, 0, at).is_empty(), "0 = para siempre");
        assert_eq!(select_retention(&recs, &none, 30, at), vec![1, 5], "solo terminadas, y no las en curso, programadas o fallidas");
        let keep = HashMap::from([(9, 2)]);
        assert_eq!(select_retention(&recs, &keep, 0, at), vec![10], "se conservan las 2 últimas terminadas; la que está grabando no cuenta");
        assert_eq!(select_retention(&recs, &keep, 30, at), vec![1, 5, 10], "unión de las dos políticas, sin repetir");
        let keep0 = HashMap::from([(9, 5)]);
        assert!(select_retention(&recs, &keep0, 0, at).is_empty());
    }

    #[test]
    fn run_retention_deletes_files_only_inside_the_recordings_dir() {
        let (db, _, c) = setup();
        let tmp = tempfile::tempdir().unwrap();
        let dir = tmp.path().join("recordings");
        let rec = Recorder::new(dir.clone());
        let outside = tmp.path().join("fuera.ts");
        std::fs::write(&outside, b"no tocar").unwrap();
        let t = now();
        let mk = |title: &str, file: &str, status: &str, stop: i64| {
            let id = db.add_recording(&c, title, stop - 100, stop);
            db.finish_recording(id, status, Some(file), 8, None);
            id
        };
        std::fs::write(dir.join("vieja.ts"), b"x").unwrap();
        std::fs::write(dir.join("curso.ts"), b"x").unwrap();
        let vieja = mk("vieja", "vieja.ts", "done", t - 40 * 86400);
        let escape = mk("escape", "../fuera.ts", "done", t - 40 * 86400);
        let abs = mk("abs", outside.to_str().unwrap(), "done", t - 40 * 86400);
        let curso = mk("curso", "curso.ts", "recording", t - 40 * 86400);
        let reciente = mk("reciente", "r.ts", "done", t - 86400);
        db.set_dvr_settings(&DvrSettings { pad_before: 0, pad_after: 0, retention_days: 30 }).unwrap();
        assert_eq!(run_retention(&db, &rec, t), 3);
        assert!(!dir.join("vieja.ts").exists());
        assert!(outside.exists(), "nada fuera de la carpeta de grabaciones");
        assert!(dir.join("curso.ts").exists());
        for id in [vieja, escape, abs] {
            assert!(db.recording(id).is_none());
        }
        assert!(db.recording(curso).is_some() && db.recording(reciente).is_some());
        assert_eq!(run_retention(&db, &rec, t), 0);
        assert!(db.delete_finished_recording(curso).is_none(), "no se borra una en curso");
    }

    #[test]
    fn keep_last_deletes_oldest_of_the_rule() {
        let (db, _, c) = setup();
        let tmp = tempfile::tempdir().unwrap();
        let rec = Recorder::new(tmp.path().to_path_buf());
        let rid = db.add_rec_rule(&RecRuleBody { keep_last: 2, ..rule("x") }).unwrap();
        let t = now();
        let mut ids = Vec::new();
        for i in 0..4 {
            let id = db.add_recording_meta(&c, "x", t - (10 - i) * 3600, t - (10 - i) * 3600 + 600, &RecMeta { prog_start: t, rule_id: Some(rid), pad_before: None, pad_after: None });
            std::fs::write(tmp.path().join(format!("{id}.ts")), b"x").unwrap();
            db.finish_recording(id, "done", Some(&format!("{id}.ts")), 1, None);
            ids.push(id);
        }
        assert_eq!(run_retention(&db, &rec, t), 2);
        assert!(db.recording(ids[0]).is_none() && db.recording(ids[1]).is_none() && db.recording(ids[2]).is_some() && db.recording(ids[3]).is_some());
        assert!(!tmp.path().join(format!("{}.ts", ids[0])).exists() && tmp.path().join(format!("{}.ts", ids[3])).exists());
        // borrar la regla deja las grabaciones, sin regla
        assert!(db.delete_rec_rule(rid));
        assert_eq!(db.recording(ids[2]).unwrap().rule_id, None);
        assert_eq!(run_retention(&db, &rec, t), 0);
    }

    /// Una base de datos de antes de H7/H8 se actualiza sola al abrirla o restaurarla, conservando lo que tenía.
    #[test]
    fn old_schema_migrates() {
        let dir = tempfile::tempdir().unwrap();
        let old = dir.path().join("jineterr.db");
        {
            let c = rusqlite::Connection::open(&old).unwrap();
            c.execute_batch(
                "CREATE TABLE accounts(id INTEGER PRIMARY KEY, name TEXT NOT NULL, url TEXT,
                   refresh_hours INTEGER NOT NULL DEFAULT 0, last_refresh INTEGER NOT NULL DEFAULT 0);
                 CREATE TABLE channels(id INTEGER PRIMARY KEY, account_id INTEGER NOT NULL, src_name TEXT NOT NULL,
                   name TEXT NOT NULL, grp TEXT NOT NULL DEFAULT '', logo TEXT NOT NULL DEFAULT '', tvg_id TEXT NOT NULL DEFAULT '',
                   tvg_name TEXT NOT NULL DEFAULT '', catchup_source TEXT, catchup_days INTEGER, merged_into INTEGER, epg_id TEXT,
                   url TEXT NOT NULL, key TEXT, number INTEGER, enabled INTEGER NOT NULL DEFAULT 1, position INTEGER NOT NULL DEFAULT 0,
                   edited_name INTEGER NOT NULL DEFAULT 0, edited_grp INTEGER NOT NULL DEFAULT 0, edited_logo INTEGER NOT NULL DEFAULT 0,
                   UNIQUE(account_id, src_name, url));
                 CREATE TABLE recordings(id INTEGER PRIMARY KEY, channel_id INTEGER NOT NULL, channel_name TEXT NOT NULL,
                   title TEXT NOT NULL, start INTEGER NOT NULL, stop INTEGER NOT NULL,
                   status TEXT NOT NULL DEFAULT 'scheduled', file TEXT, size INTEGER NOT NULL DEFAULT 0, error TEXT);
                 CREATE TABLE users(id INTEGER PRIMARY KEY, username TEXT NOT NULL UNIQUE, hash TEXT NOT NULL,
                   admin INTEGER NOT NULL DEFAULT 0, api_token TEXT NOT NULL UNIQUE);
                 CREATE TABLE sessions(token_hash TEXT PRIMARY KEY, user_id INTEGER NOT NULL, expires INTEGER NOT NULL);
                 INSERT INTO accounts(id,name) VALUES(1,'Vieja');
                 INSERT INTO channels(account_id,src_name,name,url,logo) VALUES(1,'uno','Uno','http://1','http://l/uno.png');
                 INSERT INTO recordings(channel_id,channel_name,title,start,stop,status,file) VALUES(1,'Uno','Peli',1000,2000,'done','1-Uno.ts');",
            )
            .unwrap();
        }
        {
            // abrir directamente
            let db = Db::open(&old).unwrap();
            let r = &db.recordings()[0];
            assert_eq!((r.title.as_str(), r.rule_id, r.prog_start, r.pad_before), ("Peli", None, None, None));
            assert_eq!(db.channels()[0].logo, "http://l/uno.png");
            // y la columna nueva del logo se rellena con el de la lista
            db.update_channel(db.channels()[0].id, &crate::db::Patch { logo: Some("http://mio/x.png".into()), ..Default::default() });
            db.update_channel(db.channels()[0].id, &crate::db::Patch { logo: Some(String::new()), ..Default::default() });
            assert_eq!(db.channels()[0].logo, "http://l/uno.png");
            assert!(db.rec_rules().is_empty() && db.group_ranges().is_empty() && db.import_rules(1).is_empty());
            assert_eq!(db.dvr_settings().retention_days, 0);
        }
        // restaurar la misma copia vieja en una base nueva
        let db2 = Db::open(Path::new(":memory:")).unwrap();
        db2.restore_from(&old).unwrap();
        let id = db2.add_rec_rule(&rule("x")).unwrap();
        db2.add_import_rule(1, &crate::chanmgmt::RuleBody { field: "name".into(), mode: "equals".into(), value: "x".into(), action: "skip".into(), arg: String::new() }).unwrap();
        assert_eq!(db2.recordings().len(), 1);
        assert!(db2.delete_rec_rule(id));
        assert_eq!(db2.scan_rec_rules(now()), 0);
    }
}
