//! H7: gestión de canales a escala: reglas al importar, edición en bloque y rangos de numeración.
use crate::db::Db;
use rusqlite::{Connection, OptionalExtension, params};
use serde::{Deserialize, Serialize};
use std::collections::{BTreeMap, HashMap, HashSet};

/// Máximo de canales por operación en bloque y de reglas por cuenta.
pub const MAX_BULK: usize = 5000;
pub const MAX_RULES: i64 = 200;
/// Número de canal más alto que se acepta.
pub const MAX_NUMBER: i64 = 1_000_000;

/// Compara sin distinguir mayúsculas ni espacios en los extremos (sin expresiones regulares).
pub fn match_text(mode: &str, hay: &str, needle: &str) -> bool {
    let (h, n) = (hay.trim().to_lowercase(), needle.trim().to_lowercase());
    match mode {
        "equals" => h == n,
        "prefix" => h.starts_with(&n),
        "contains" => h.contains(&n),
        _ => false,
    }
}

/// Un logo manual: http/https, hasta 2048 caracteres, sin espacios ni caracteres que rompan una lista M3U.
pub fn valid_logo(s: &str) -> bool {
    s.len() <= 2048 && (s.starts_with("http://") || s.starts_with("https://")) && !s.chars().any(|c| c.is_whitespace() || c.is_control() || matches!(c, '"' | '<' | '>'))
}

#[derive(Debug, Clone, Serialize, PartialEq)]
pub struct ImportRule {
    pub id: i64,
    pub account_id: i64,
    pub position: i64,
    /// group | name
    pub field: String,
    /// contains | equals | prefix
    pub mode: String,
    pub value: String,
    /// disable | set_group | skip
    pub action: String,
    /// Grupo destino de `set_group`.
    pub arg: String,
}

#[derive(Debug, Clone, Deserialize)]
pub struct RuleBody {
    pub field: String,
    pub mode: String,
    pub value: String,
    pub action: String,
    #[serde(default)]
    pub arg: String,
}

impl RuleBody {
    /// Comprueba y normaliza (sin espacios en los extremos).
    pub fn checked(&self) -> Result<RuleBody, String> {
        let b = RuleBody { field: self.field.clone(), mode: self.mode.clone(), value: self.value.trim().to_string(), action: self.action.clone(), arg: self.arg.trim().to_string() };
        if !["group", "name"].contains(&b.field.as_str()) {
            return Err("el campo debe ser «group» o «name»".into());
        }
        if !["contains", "equals", "prefix"].contains(&b.mode.as_str()) {
            return Err("el modo debe ser «contains», «equals» o «prefix»".into());
        }
        if b.value.is_empty() || b.value.chars().count() > 200 {
            return Err("el texto a buscar debe tener entre 1 y 200 caracteres".into());
        }
        if !["disable", "set_group", "skip"].contains(&b.action.as_str()) {
            return Err("la acción debe ser «disable», «set_group» o «skip»".into());
        }
        if b.action == "set_group" && (b.arg.is_empty() || b.arg.chars().count() > 200) {
            return Err("indica el grupo destino (hasta 200 caracteres)".into());
        }
        Ok(RuleBody { arg: if b.action == "set_group" { b.arg } else { String::new() }, ..b })
    }
}

impl ImportRule {
    /// ¿Aplica a un canal con este nombre y grupo (los de la lista M3U)?
    pub fn matches(&self, name: &str, group: &str) -> bool {
        match_text(&self.mode, if self.field == "group" { group } else { name }, &self.value)
    }
}

/// Resultado de pasar un canal nuevo por las reglas.
#[derive(Debug, Default, PartialEq)]
pub struct RuleOutcome {
    pub skip: bool,
    pub disable: bool,
    pub group: Option<String>,
}

/// Reglas en orden contra los datos originales del canal. `skip` corta (no se importa); `disable` se acumula;
/// de varios `set_group` vale el primero que case.
pub fn apply_rules(rules: &[ImportRule], name: &str, group: &str) -> RuleOutcome {
    let mut o = RuleOutcome::default();
    for r in rules.iter().filter(|r| r.matches(name, group)) {
        match r.action.as_str() {
            "skip" => {
                o.skip = true;
                return o;
            }
            "disable" => o.disable = true,
            "set_group" if o.group.is_none() => o.group = Some(r.arg.clone()),
            _ => {}
        }
    }
    o
}

fn rule_row(r: &rusqlite::Row) -> rusqlite::Result<ImportRule> {
    Ok(ImportRule { id: r.get(0)?, account_id: r.get(1)?, position: r.get(2)?, field: r.get(3)?, mode: r.get(4)?, value: r.get(5)?, action: r.get(6)?, arg: r.get(7)? })
}
const RULE_COLS: &str = "id,account_id,position,field,mode,value,action,arg";

/// Reglas de una cuenta por orden (para usarlas dentro de una transacción de importación).
pub(crate) fn load_rules(c: &Connection, account: i64) -> Vec<ImportRule> {
    let mut st = c.prepare(&format!("SELECT {RULE_COLS} FROM import_rules WHERE account_id=? ORDER BY position,id")).unwrap();
    st.query_map([account], rule_row).unwrap().flatten().collect()
}

#[derive(Debug, Serialize, PartialEq)]
pub struct RulePreview {
    pub id: i64,
    /// Canales actuales de la cuenta que la regla alcanzaría (cada una por separado, sin tener en cuenta las demás).
    pub matches: usize,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct PreviewResult {
    pub total: usize,
    pub rules: Vec<RulePreview>,
}

impl Db {
    pub fn import_rules(&self, account: i64) -> Vec<ImportRule> {
        load_rules(&self.conn(), account)
    }

    pub fn add_import_rule(&self, account: i64, b: &RuleBody) -> Result<i64, String> {
        let b = b.checked()?;
        let c = self.conn();
        c.query_row("SELECT 1 FROM accounts WHERE id=?", [account], |_| Ok(())).optional().unwrap().ok_or("cuenta no encontrada")?;
        let n: i64 = c.query_row("SELECT COUNT(*) FROM import_rules WHERE account_id=?", [account], |r| r.get(0)).unwrap();
        if n >= MAX_RULES {
            return Err(format!("máximo {MAX_RULES} reglas por cuenta"));
        }
        c.execute(
            "INSERT INTO import_rules(account_id,position,field,mode,value,action,arg) VALUES(?,(SELECT COALESCE(MAX(position),-1)+1 FROM import_rules WHERE account_id=?),?,?,?,?,?)",
            params![account, account, b.field, b.mode, b.value, b.action, b.arg],
        )
        .unwrap();
        Ok(c.last_insert_rowid())
    }

    pub fn update_import_rule(&self, id: i64, b: &RuleBody) -> Result<bool, String> {
        let b = b.checked()?;
        Ok(self.conn().execute("UPDATE import_rules SET field=?,mode=?,value=?,action=?,arg=? WHERE id=?", params![b.field, b.mode, b.value, b.action, b.arg, id]).unwrap() > 0)
    }

    pub fn delete_import_rule(&self, id: i64) -> bool {
        self.conn().execute("DELETE FROM import_rules WHERE id=?", [id]).unwrap() > 0
    }

    /// Las reglas indicadas pasan a ir primero, en ese orden; el resto de la cuenta conserva su orden detrás.
    pub fn reorder_import_rules(&self, account: i64, ids: &[i64]) {
        let mut c = self.conn();
        let tx = c.transaction().unwrap();
        for (i, id) in ids.iter().enumerate() {
            tx.execute("UPDATE import_rules SET position=? WHERE id=? AND account_id=?", params![i as i64, id, account]).unwrap();
        }
        tx.execute(
            "UPDATE import_rules SET position=position+? WHERE account_id=? AND id NOT IN (SELECT value FROM json_each(?))",
            params![ids.len() as i64, account, serde_json::to_string(ids).unwrap()],
        )
        .unwrap();
        tx.commit().unwrap();
    }

    /// Cuántos canales de la cuenta alcanzaría cada regla (con el nombre y el grupo actuales).
    pub fn preview_import_rules(&self, account: i64) -> PreviewResult {
        let c = self.conn();
        let rules = load_rules(&c, account);
        let chans: Vec<(String, String)> = {
            let mut st = c.prepare("SELECT src_name,grp FROM channels WHERE account_id=?").unwrap();
            st.query_map([account], |r| Ok((r.get(0)?, r.get(1)?))).unwrap().flatten().collect()
        };
        PreviewResult { total: chans.len(), rules: rules.iter().map(|r| RulePreview { id: r.id, matches: chans.iter().filter(|(n, g)| r.matches(n, g)).count() }).collect() }
    }
}

// ---- Numeración ----

fn label(group: &str) -> String {
    format!("«{}»", if group.is_empty() { "Sin grupo" } else { group })
}

/// Reparte números consecutivos a cada bloque `(nombre, inicio, ids en orden)` y comprueba que no pisen
/// los de `fixed` (canales que no se tocan: `(id, grupo, número)`) ni los de otro bloque.
/// Si hay choques devuelve un texto que dice qué grupos chocan.
pub fn plan_numbers(blocks: &[(String, i64, Vec<i64>)], fixed: &[(i64, String, i64)]) -> Result<Vec<(i64, i64)>, String> {
    let mut taken: HashMap<i64, String> = HashMap::new();
    for (_, g, n) in fixed {
        taken.entry(*n).or_insert_with(|| label(g));
    }
    let mut clashes: BTreeMap<(String, String), i64> = BTreeMap::new();
    let mut plan = Vec::new();
    for (name, start, ids) in blocks {
        if *start < 1 || start.saturating_add(ids.len() as i64) > MAX_NUMBER + 1 {
            return Err(format!("{}: el número inicial debe estar entre 1 y {MAX_NUMBER}", label(name)));
        }
        for (i, id) in ids.iter().enumerate() {
            let n = start + i as i64;
            match taken.get(&n) {
                Some(owner) => {
                    clashes.entry((label(name), owner.clone())).or_insert(n);
                }
                None => {
                    taken.insert(n, label(name));
                }
            }
            plan.push((*id, n));
        }
    }
    if clashes.is_empty() {
        return Ok(plan);
    }
    let mut lines: Vec<String> = clashes.iter().take(10).map(|((a, b), n)| if a == b { format!("{a} se pisa a sí mismo (nº {n})") } else { format!("{a} choca con {b} (p. ej. el nº {n})") }).collect();
    if clashes.len() > 10 {
        lines.push(format!("… y {} choques más", clashes.len() - 10));
    }
    Err(format!("No se renumera, habría números repetidos:\n{}", lines.join("\n")))
}

#[derive(Debug, Serialize, PartialEq)]
pub struct GroupRange {
    pub group: String,
    pub start: i64,
}

#[derive(Debug, Serialize, PartialEq)]
pub struct Renumbered {
    pub groups: usize,
    pub channels: usize,
}

#[derive(Debug, Deserialize)]
pub struct BulkBody {
    pub ids: Vec<i64>,
    /// enable | disable | set_group | renumber
    pub action: String,
    pub group: Option<String>,
    pub start: Option<i64>,
}

impl Db {
    pub fn group_ranges(&self) -> Vec<GroupRange> {
        let c = self.conn();
        let mut st = c.prepare("SELECT grp,start FROM group_ranges ORDER BY start,grp").unwrap();
        st.query_map([], |r| Ok(GroupRange { group: r.get(0)?, start: r.get(1)? })).unwrap().flatten().collect()
    }

    /// Fija (o quita, con `None`) el número inicial de un grupo. No renumera por sí solo.
    pub fn set_group_range(&self, group: &str, start: Option<i64>) -> Result<(), String> {
        let c = self.conn();
        match start {
            None => {
                c.execute("DELETE FROM group_ranges WHERE grp=?", [group]).unwrap();
            }
            Some(s) if (1..=MAX_NUMBER).contains(&s) => {
                c.execute("INSERT INTO group_ranges(grp,start) VALUES(?,?) ON CONFLICT(grp) DO UPDATE SET start=excluded.start", params![group, s]).unwrap();
            }
            Some(_) => return Err(format!("el número inicial debe estar entre 1 y {MAX_NUMBER}")),
        }
        Ok(())
    }

    /// Canales visibles (no fusionados) en el orden actual: `(id, grupo, número)`.
    fn numbering_rows(c: &Connection) -> Vec<(i64, String, Option<i64>)> {
        let mut st = c.prepare("SELECT id,grp,number FROM channels WHERE merged_into IS NULL ORDER BY position,id").unwrap();
        st.query_map([], |r| Ok((r.get(0)?, r.get(1)?, r.get(2)?))).unwrap().flatten().collect()
    }

    /// Asigna números consecutivos dentro de cada grupo con rango, desde su inicio y en el orden actual.
    /// Todo en una transacción; si algún rango pisaría números de otro grupo no se cambia nada.
    /// Con `only` solo se renumera ese grupo (los demás conservan sus números y cuentan como ocupados).
    pub fn renumber_groups(&self, only: Option<&str>) -> Result<Renumbered, String> {
        let mut c = self.conn();
        let tx = c.transaction().unwrap();
        let ranges: BTreeMap<String, i64> = {
            let mut st = tx.prepare("SELECT grp,start FROM group_ranges").unwrap();
            st.query_map([], |r| Ok((r.get::<_, String>(0)?, r.get::<_, i64>(1)?))).unwrap().flatten().filter(|(g, _)| only.is_none_or(|o| o == g)).collect()
        };
        if ranges.is_empty() {
            return Err(if only.is_some() { "ese grupo no tiene número inicial".into() } else { "ningún grupo tiene número inicial".to_string() });
        }
        let rows = Self::numbering_rows(&tx);
        let mut blocks: Vec<(String, i64, Vec<i64>)> = ranges.iter().map(|(g, s)| (g.clone(), *s, Vec::new())).collect();
        let mut fixed = Vec::new();
        for (id, g, n) in &rows {
            match blocks.iter_mut().find(|b| &b.0 == g) {
                Some(b) => b.2.push(*id),
                None => {
                    if let Some(n) = n {
                        fixed.push((*id, g.clone(), *n));
                    }
                }
            }
        }
        blocks.retain(|b| !b.2.is_empty());
        let plan = plan_numbers(&blocks, &fixed)?;
        for (id, n) in &plan {
            tx.execute("UPDATE channels SET number=? WHERE id=?", params![n, id]).unwrap();
        }
        tx.commit().unwrap();
        Ok(Renumbered { groups: blocks.len(), channels: plan.len() })
    }

    /// Edición en bloque (una sola transacción). Devuelve cuántos canales existían entre los indicados.
    pub fn bulk_edit(&self, b: &BulkBody) -> Result<usize, String> {
        if b.ids.is_empty() {
            return Err("no hay canales seleccionados".into());
        }
        if b.ids.len() > MAX_BULK {
            return Err(format!("máximo {MAX_BULK} canales por operación"));
        }
        let mut seen = HashSet::new();
        let ids: Vec<i64> = b.ids.iter().copied().filter(|i| seen.insert(*i)).collect();
        let mut c = self.conn();
        let tx = c.transaction().unwrap();
        let mut n = 0;
        match b.action.as_str() {
            "enable" | "disable" => {
                let on = (b.action == "enable") as i64;
                for id in &ids {
                    n += tx.execute("UPDATE channels SET enabled=? WHERE id=?", params![on, id]).unwrap();
                }
            }
            "set_group" => {
                let g = b.group.as_deref().ok_or("falta el grupo")?.trim();
                if g.chars().count() > 200 {
                    return Err("el nombre del grupo es demasiado largo".into());
                }
                for id in &ids {
                    n += tx.execute("UPDATE channels SET grp=?,edited_grp=1 WHERE id=?", params![g, id]).unwrap();
                }
            }
            "renumber" => {
                let start = b.start.ok_or("falta el número inicial")?;
                let rows = Self::numbering_rows(&tx);
                let sel: HashSet<i64> = ids.iter().copied().collect();
                let ordered: Vec<i64> = rows.iter().filter(|r| sel.contains(&r.0)).map(|r| r.0).collect();
                let fixed: Vec<(i64, String, i64)> = rows.iter().filter(|r| !sel.contains(&r.0)).filter_map(|r| r.2.map(|n| (r.0, r.1.clone(), n))).collect();
                let plan = plan_numbers(&[("selección".to_string(), start, ordered)], &fixed)?;
                for (id, num) in &plan {
                    n += tx.execute("UPDATE channels SET number=? WHERE id=?", params![num, id]).unwrap();
                }
            }
            _ => return Err("acción no válida (enable, disable, set_group o renumber)".into()),
        }
        tx.commit().unwrap();
        Ok(n)
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{db::Patch, m3u::Channel};
    use std::path::Path;

    fn mk(name: &str, group: &str, url: &str) -> Channel {
        Channel { name: name.into(), group: group.into(), logo: format!("http://logo/{name}.png"), tvg_id: String::new(), tvg_name: String::new(), number: None, catchup: None, catchup_days: None, url: url.into(), key: None }
    }
    fn body(field: &str, mode: &str, value: &str, action: &str, arg: &str) -> RuleBody {
        RuleBody { field: field.into(), mode: mode.into(), value: value.into(), action: action.into(), arg: arg.into() }
    }
    fn by_name(db: &Db, n: &str) -> crate::db::Chan {
        db.channels().into_iter().find(|c| c.name == n).unwrap_or_else(|| panic!("no hay canal {n}"))
    }

    #[test]
    fn text_matching_modes() {
        assert!(match_text("contains", "Canal Cine HD", "cine"));
        assert!(match_text("equals", "  Cine ", "CINE"));
        assert!(!match_text("equals", "Cine HD", "cine"));
        assert!(match_text("prefix", "XXX Adultos", "xxx"));
        assert!(!match_text("prefix", "Los XXX", "xxx"));
        assert!(!match_text("regex", "a", "a"), "los modos desconocidos no casan");
        assert!(match_text("contains", "Cañón TV", "CAÑÓN"));
    }

    #[test]
    fn rule_validation() {
        assert!(body("group", "contains", "xxx", "skip", "").checked().is_ok());
        assert!(body("tvg", "contains", "x", "skip", "").checked().is_err());
        assert!(body("name", "regex", "x", "skip", "").checked().is_err());
        assert!(body("name", "equals", "  ", "skip", "").checked().is_err());
        assert!(body("name", "equals", "x", "borrar", "").checked().is_err());
        assert!(body("name", "equals", "x", "set_group", " ").checked().is_err());
        let ok = body("name", "equals", " x ", "disable", "ignorado").checked().unwrap();
        assert_eq!((ok.value.as_str(), ok.arg.as_str()), ("x", ""));
    }

    #[test]
    fn rules_outcome_order() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        for b in [
            body("group", "contains", "adult", "skip", ""),
            body("name", "prefix", "test", "disable", ""),
            body("group", "equals", "Cine", "set_group", "Películas"),
            body("name", "contains", "hd", "set_group", "Alta definición"),
        ] {
            db.add_import_rule(a, &b).unwrap();
        }
        let rules = db.import_rules(a);
        assert_eq!(rules.iter().map(|r| r.position).collect::<Vec<_>>(), [0, 1, 2, 3]);
        assert_eq!(apply_rules(&rules, "Lo que sea", "Adultos +18"), RuleOutcome { skip: true, ..Default::default() });
        assert_eq!(apply_rules(&rules, "Test 1", "Otros"), RuleOutcome { disable: true, ..Default::default() });
        assert_eq!(apply_rules(&rules, "Peli HD", "Cine"), RuleOutcome { group: Some("Películas".into()), ..Default::default() }, "gana el primer set_group");
        assert_eq!(apply_rules(&rules, "Peli HD", "Otros").group.as_deref(), Some("Alta definición"));
        assert_eq!(apply_rules(&rules, "Normal", "Otros"), RuleOutcome::default());
        // reordenar: el set_group de HD pasa a ir primero
        db.reorder_import_rules(a, &[rules[3].id]);
        let r2 = db.import_rules(a);
        assert_eq!(r2.iter().map(|r| r.id).collect::<Vec<_>>(), [rules[3].id, rules[0].id, rules[1].id, rules[2].id]);
        assert_eq!(apply_rules(&r2, "Peli HD", "Cine").group.as_deref(), Some("Alta definición"));
    }

    #[test]
    fn sync_applies_rules_only_to_new_channels() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        // primera importación sin reglas: «Viejo» entra tal cual
        db.sync_account(a, &[mk("Viejo", "Adultos", "u0")]);
        for b in [
            body("group", "contains", "adult", "skip", ""),
            body("name", "prefix", "prueba", "disable", ""),
            body("group", "equals", "Cine", "set_group", "Películas"),
        ] {
            db.add_import_rule(a, &b).unwrap();
        }
        let r = db.sync_account(a, &[mk("Viejo", "Adultos", "u0"), mk("Otro", "Adultos", "u1"), mk("Prueba 1", "Varios", "u2"), mk("Peli", "Cine", "u3"), mk("Normal", "Varios", "u4")]);
        assert_eq!((r.added, r.updated, r.removed), (3, 1, 0), "«Otro» se omite y «Viejo» no se toca");
        assert!(db.channels().iter().all(|c| c.name != "Otro"));
        let v = by_name(&db, "Viejo");
        assert_eq!((v.group.as_str(), v.enabled), ("Adultos", true), "los canales existentes no se tocan");
        assert!(!by_name(&db, "Prueba 1").enabled);
        assert!(by_name(&db, "Normal").enabled);
        let p = by_name(&db, "Peli");
        assert_eq!((p.group.as_str(), p.enabled), ("Películas", true));
        // lo que el administrador edita después manda, y el grupo por regla sobrevive a las resincronizaciones
        let pr = by_name(&db, "Prueba 1");
        db.update_channel(pr.id, &Patch { enabled: Some(true), ..Default::default() });
        db.update_channel(v.id, &Patch { group: Some("Mío".into()), ..Default::default() });
        db.sync_account(a, &[mk("Viejo", "Adultos", "u0"), mk("Prueba 1", "Varios", "u2"), mk("Peli", "Cine", "u3"), mk("Normal", "Varios", "u4")]);
        assert!(by_name(&db, "Prueba 1").enabled, "la regla no vuelve a desactivarlo");
        assert_eq!(by_name(&db, "Viejo").group, "Mío");
        assert_eq!(by_name(&db, "Peli").group, "Películas", "no vuelve al grupo de la lista");
        // borrar la cuenta borra sus reglas
        assert!(db.delete_account(a));
        assert!(db.import_rules(a).is_empty());
    }

    #[test]
    fn set_group_rule_respects_group_rules_and_disable_wins() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        db.sync_account(a, &[mk("x", "Destino", "u0")]);
        db.set_group("Destino", false);
        db.add_import_rule(a, &body("name", "contains", "peli", "set_group", "Destino")).unwrap();
        db.sync_account(a, &[mk("x", "Destino", "u0"), mk("Peli", "Cine", "u1")]);
        assert!(!by_name(&db, "Peli").enabled, "el grupo destino está desactivado");
    }

    #[test]
    fn preview_counts_per_rule() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        let b = db.add_account("B", None, 0);
        db.sync_account(a, &[mk("Cine 1", "Cine", "u1"), mk("Cine 2", "Cine", "u2"), mk("Noticias", "Info", "u3")]);
        db.sync_account(b, &[mk("Cine 3", "Cine", "u4")]);
        let r1 = db.add_import_rule(a, &body("group", "equals", "cine", "disable", "")).unwrap();
        let r2 = db.add_import_rule(a, &body("name", "prefix", "zzz", "skip", "")).unwrap();
        assert_eq!(db.preview_import_rules(a), PreviewResult { total: 3, rules: vec![RulePreview { id: r1, matches: 2 }, RulePreview { id: r2, matches: 0 }] });
        assert!(db.add_import_rule(999, &body("name", "equals", "x", "skip", "")).is_err());
        assert!(db.update_import_rule(r2, &body("name", "contains", "noti", "skip", "")).unwrap());
        assert_eq!(db.preview_import_rules(a).rules[1].matches, 1);
        assert!(db.delete_import_rule(r1) && !db.delete_import_rule(r1));
    }

    #[test]
    fn rule_limit_per_account() {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        for i in 0..MAX_RULES {
            db.add_import_rule(a, &body("name", "equals", &format!("n{i}"), "skip", "")).unwrap();
        }
        assert!(db.add_import_rule(a, &body("name", "equals", "otro", "skip", "")).unwrap_err().contains("máximo"));
    }

    fn seeded() -> (Db, Vec<i64>) {
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        db.sync_account(a, &[mk("a1", "A", "u1"), mk("b1", "B", "u2"), mk("a2", "A", "u3"), mk("b2", "B", "u4"), mk("c1", "C", "u5")]);
        let ids = db.channels().iter().map(|c| c.id).collect();
        (db, ids)
    }

    #[test]
    fn bulk_enable_disable_group() {
        let (db, ids) = seeded();
        assert_eq!(db.bulk_edit(&BulkBody { ids: vec![ids[0], ids[1], ids[0], 9999], action: "disable".into(), group: None, start: None }).unwrap(), 2);
        assert!(!db.channel(ids[0]).unwrap().enabled && !db.channel(ids[1]).unwrap().enabled && db.channel(ids[2]).unwrap().enabled);
        db.bulk_edit(&BulkBody { ids: vec![ids[0]], action: "enable".into(), group: None, start: None }).unwrap();
        assert!(db.channel(ids[0]).unwrap().enabled);
        db.bulk_edit(&BulkBody { ids: vec![ids[0], ids[4]], action: "set_group".into(), group: Some(" Nuevo ".into()), start: None }).unwrap();
        assert_eq!((db.channel(ids[0]).unwrap().group, db.channel(ids[4]).unwrap().group), ("Nuevo".to_string(), "Nuevo".to_string()));
        // el grupo puesto en bloque sobrevive a una resincronización
        db.sync_account(1, &[mk("a1", "A", "u1"), mk("b1", "B", "u2"), mk("a2", "A", "u3"), mk("b2", "B", "u4"), mk("c1", "C", "u5")]);
        assert_eq!(db.channel(ids[0]).unwrap().group, "Nuevo");
        for bad in [
            BulkBody { ids: vec![], action: "enable".into(), group: None, start: None },
            BulkBody { ids: vec![1], action: "borrar".into(), group: None, start: None },
            BulkBody { ids: vec![1], action: "set_group".into(), group: None, start: None },
            BulkBody { ids: (0..=MAX_BULK as i64).collect(), action: "enable".into(), group: None, start: None },
        ] {
            assert!(db.bulk_edit(&bad).is_err());
        }
    }

    #[test]
    fn bulk_renumber_follows_order_and_detects_collisions() {
        let (db, ids) = seeded();
        // selección desordenada: se numera en el orden de la lista, no en el de la petición
        assert_eq!(db.bulk_edit(&BulkBody { ids: vec![ids[3], ids[0], ids[1]], action: "renumber".into(), group: None, start: Some(100) }).unwrap(), 3);
        let n = |i: usize| db.channel(ids[i]).unwrap().number;
        assert_eq!((n(0), n(1), n(3), n(2)), (Some(100), Some(101), Some(102), None));
        // otro canal intenta ocupar 101: no se cambia nada
        let e = db.bulk_edit(&BulkBody { ids: vec![ids[4], ids[2]], action: "renumber".into(), group: None, start: Some(101) }).unwrap_err();
        assert!(e.contains("«selección» choca con «B»"), "{e}");
        assert_eq!((n(4), n(2)), (None, None));
        assert!(db.bulk_edit(&BulkBody { ids: vec![ids[4]], action: "renumber".into(), group: None, start: Some(0) }).is_err());
        assert!(db.bulk_edit(&BulkBody { ids: vec![ids[4]], action: "renumber".into(), group: None, start: Some(MAX_NUMBER) }).is_ok());
        assert!(db.bulk_edit(&BulkBody { ids: vec![ids[4], ids[2]], action: "renumber".into(), group: None, start: Some(MAX_NUMBER) }).is_err());
    }

    #[test]
    fn plan_numbers_reports_groups() {
        let blocks = vec![("A".to_string(), 10, vec![1, 2, 3]), ("B".to_string(), 12, vec![4, 5])];
        let e = plan_numbers(&blocks, &[(9, "Z".into(), 11)]).unwrap_err();
        assert!(e.contains("«A» choca con «Z»") && e.contains("«B» choca con «A»"), "{e}");
        let ok = plan_numbers(&[("A".to_string(), 10, vec![1, 2]), ("B".to_string(), 12, vec![4])], &[(9, "".into(), 99)]).unwrap();
        assert_eq!(ok, vec![(1, 10), (2, 11), (4, 12)]);
        let e = plan_numbers(&[("A".to_string(), 1, vec![1]), ("B".to_string(), 1, vec![2])], &[(9, "".into(), 50)]).unwrap_err();
        assert!(e.contains("«B» choca con «A»"), "{e}");
        let e = plan_numbers(&[("".to_string(), 5, vec![1])], &[(9, "".into(), 5)]).unwrap_err();
        assert!(e.contains("«Sin grupo» se pisa a sí mismo"), "{e}");
    }

    #[test]
    fn group_ranges_renumber_in_order() {
        let (db, ids) = seeded();
        assert!(db.renumber_groups(None).is_err(), "sin rangos no hay nada que hacer");
        assert!(db.set_group_range("A", Some(0)).is_err());
        db.set_group_range("A", Some(100)).unwrap();
        db.set_group_range("B", Some(200)).unwrap();
        let r = db.renumber_groups(None).unwrap();
        assert_eq!(r, Renumbered { groups: 2, channels: 4 });
        let n = |i: usize| db.channel(ids[i]).unwrap().number;
        // lista: a1 b1 a2 b2 c1 → A: 100,101 (a1,a2); B: 200,201 (b1,b2); C sin rango
        assert_eq!((n(0), n(2), n(1), n(3), n(4)), (Some(100), Some(101), Some(200), Some(201), None));
        // reordenar cambia la numeración dentro del grupo
        db.reorder(&[ids[2]]);
        db.renumber_groups(Some("A")).unwrap();
        assert_eq!((n(2), n(0)), (Some(100), Some(101)));
        assert_eq!(n(1), Some(200), "los demás grupos no se tocan");
        assert_eq!(db.group_ranges(), vec![GroupRange { group: "A".into(), start: 100 }, GroupRange { group: "B".into(), start: 200 }]);
        db.set_group_range("B", None).unwrap();
        assert_eq!(db.group_ranges().len(), 1);
        assert!(db.renumber_groups(Some("B")).is_err());
    }

    #[test]
    fn group_ranges_collisions_change_nothing() {
        let (db, ids) = seeded();
        db.set_group_range("A", Some(100)).unwrap();
        db.set_group_range("B", Some(101)).unwrap();
        let e = db.renumber_groups(None).unwrap_err();
        assert!(e.contains("«B» choca con «A»"), "{e}");
        assert!(ids.iter().all(|i| db.channel(*i).unwrap().number.is_none()), "ni un número cambia");
        // choque con un grupo sin rango que conserva sus números
        db.set_group_range("B", None).unwrap();
        db.update_channel(ids[4], &Patch { number: Some(101), ..Default::default() });
        let e = db.renumber_groups(None).unwrap_err();
        assert!(e.contains("«A» choca con «C»"), "{e}");
        assert_eq!(db.channel(ids[0]).unwrap().number, None);
        // al mover el rango se resuelve
        db.set_group_range("A", Some(200)).unwrap();
        assert_eq!(db.renumber_groups(None).unwrap().channels, 2);
        assert_eq!(db.channel(ids[4]).unwrap().number, Some(101));
    }

    #[test]
    fn logo_override_survives_sync_and_can_be_cleared() {
        assert!(valid_logo("https://x.es/a.png") && valid_logo("http://x/a?b=1"));
        assert!(!valid_logo("ftp://x/a.png") && !valid_logo("javascript:alert(1)") && !valid_logo("http://x/a b") && !valid_logo("http://x/\"a"));
        assert!(!valid_logo(&format!("http://{}", "a".repeat(2050))));
        let db = Db::open(Path::new(":memory:")).unwrap();
        let a = db.add_account("A", None, 0);
        db.sync_account(a, &[mk("Uno", "G", "u1")]);
        let id = by_name(&db, "Uno").id;
        assert_eq!(db.channel(id).unwrap().logo, "http://logo/Uno.png");
        db.update_channel(id, &Patch { logo: Some("https://mio/logo.png".into()), ..Default::default() });
        db.sync_account(a, &[mk("Uno", "G", "u1")]);
        assert_eq!(db.channel(id).unwrap().logo, "https://mio/logo.png", "el logo manual sobrevive al refresco");
        db.update_channel(id, &Patch { logo: Some(" ".into()), ..Default::default() });
        assert_eq!(db.channel(id).unwrap().logo, "http://logo/Uno.png", "vacío = vuelve al de la lista");
        let mut cambiado = mk("Uno", "G", "u1");
        cambiado.logo = "http://logo/nuevo.png".into();
        db.sync_account(a, &[cambiado]);
        assert_eq!(db.channel(id).unwrap().logo, "http://logo/nuevo.png", "y vuelve a seguir a la lista");
    }
}
