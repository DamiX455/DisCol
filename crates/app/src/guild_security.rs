//! Revisión a petición y cambios confirmados. El diario se publica antes del primer PUT.
//! https://docs.discord.com/developers/resources/guild#modify-guild-incident-actions
//! https://docs.discord.com/developers/resources/channel#modify-channel
use super::*;
use dl_core::{
    channel_ops::iso_utc, guild_ops::request, model::parse_iso_ms, permissions::*, rest::Method,
    text::display_line,
};
use serde::{Deserialize, Serialize};
use serde_json::json;
use std::{
    collections::BTreeMap,
    fs,
    io::{self, Write},
    path::Path,
    time::{SystemTime, UNIX_EPOCH},
};

const HOOKS: u64 = 1 << 29;
const DANGER: u64 = ADMINISTRATOR
    | MANAGE_CHANNELS
    | MANAGE_GUILD
    | KICK_MEMBERS
    | BAN_MEMBERS
    | MANAGE_ROLES
    | HOOKS
    | MODERATE_MEMBERS;
const SLOW: u64 = 30;
const HOUR: u64 = 3_600_000;
const LIMIT: usize = 500;

fn id(v: &Value) -> Option<u64> {
    v.as_str()?.parse().ok().filter(|id| *id != 0)
}
fn number(v: &Value) -> Option<u64> {
    v.as_u64().or_else(|| v.as_str()?.parse().ok())
}
fn invalid() -> Stop {
    Stop::Text(t!("Discord no devolvió todos los datos necesarios.").into())
}
fn disk() -> Stop {
    Stop::Text(
        t!("No se pudo leer o guardar la copia antirraid. Comprueba el almacenamiento local.")
            .into(),
    )
}

type Finding = (u64, String, u64, String, String);

#[derive(Default)]
struct Subject {
    name: String,
    bot: bool,
    roles: Option<std::sync::Arc<[u64]>>,
    managed: Vec<u64>,
    bits: u64,
    complete: bool,
}

type Members = BTreeMap<u64, Subject>;

fn cached(store: &Store, guild: u64) -> Members {
    let mut members = Members::new();
    if let Some(list) = store.member_list().filter(|list| list.guild == guild) {
        for row in &list.rows {
            if let dl_core::member_list::Row::Member(m) = row {
                members.insert(
                    m.id,
                    Subject {
                        name: display_line(&m.name),
                        bot: m.bot,
                        roles: m.roles.clone(),
                        ..Default::default()
                    },
                );
            }
        }
    }
    if let Some(ids) = store
        .guilds()
        .iter()
        .find(|g| g.id == guild)
        .and_then(|g| g.my_role_ids())
    {
        let me = store.me();
        members.insert(
            me.id,
            Subject {
                name: display_line(me.display_name()),
                roles: Some(ids.into()),
                ..Default::default()
            },
        );
    }
    members
}

impl Subject {
    fn ids(&self) -> impl Iterator<Item = &u64> {
        self.roles
            .as_deref()
            .unwrap_or_default()
            .iter()
            .chain(&self.managed)
    }

    fn title(&self) -> String {
        if self.bot {
            tf!("Bot · {}", self.name)
        } else {
            tf!("Miembro · {}", self.name)
        }
    }
}

type Rules = BTreeMap<u64, (u64, u64)>;

fn permission_names(mut bits: u64) -> String {
    if bits == 0 {
        return t!("Ninguno").into();
    }
    let mut names = Vec::new();
    for (_, group) in dl_core::guild_roles::GROUPS {
        for p in group {
            let mask = 1u64 << p.bit;
            if bits & mask != 0 {
                names.push(t!(p.name));
                bits &= !mask;
            }
        }
    }
    let unknown;
    if bits != 0 {
        unknown = bits.to_string();
        names.push(&unknown);
    }
    names.join(", ")
}

fn channel_bits(member: &Subject, guild: u64, rules: &Rules, deny: u64, allow: u64) -> (u64, u64) {
    let (d, a) = rules.get(&guild).copied().unwrap_or_default();
    let inherited = (member.bits & !d) | a;
    let (d, a) = member
        .ids()
        .filter_map(|id| rules.get(id))
        .fold((0, 0), |(d, a), &(deny, allow)| (d | deny, a | allow));
    let before = (inherited & !d) | a;
    (before, (before & !deny) | allow)
}

fn inspect(
    guild: u64,
    roles: &[Value],
    channels: &[Value],
    counts: &Value,
    mut members: Members,
    owner: Option<u64>,
) -> Result<(Vec<Finding>, bool), Stop> {
    if roles.len() > LIMIT {
        return Err(invalid());
    }
    let mut out = Vec::new();
    let mut base = BTreeMap::new();
    for role in roles {
        let rid = id(&role["id"]).ok_or_else(invalid)?;
        let bits = number(&role["permissions"]).ok_or_else(invalid)?;
        let name = display_line(role["name"].as_str().ok_or_else(invalid)?);
        let bot = id(&role["tags"]["bot_id"]);
        if let Some(uid) = bot {
            let m = members.entry(uid).or_insert_with(|| Subject {
                name: name.clone(),
                ..Default::default()
            });
            m.bot = true;
            m.managed.push(rid);
        }
        let n = counts[rid.to_string().as_str()].as_u64();
        let risk = bits & DANGER;
        let mut reasons = Vec::new();
        if rid == guild && risk != 0 {
            reasons.push(t!("@everyone concede permisos peligrosos a todos.").to_owned());
        }
        if bot.is_some() && risk != 0 {
            reasons.push(t!("El bot tiene permisos de gestión o moderación.").to_owned());
        }
        if bits & ADMINISTRATOR != 0 {
            reasons.push(match n {
                Some(n) if n >= 10 => tf!("Administrador en un rol amplio de {} miembros.", n),
                Some(n) => tf!("Administrador sin restricciones para {} miembros.", n),
                None => t!("Administrador ignora los límites de los canales.").to_owned(),
            });
        }
        if bits & MANAGE_ROLES != 0 {
            reasons.push(t!("Puede gestionar roles.").to_owned());
        }
        if bits & HOOKS != 0 {
            reasons.push(t!("Puede gestionar webhooks.").to_owned());
        }
        if !reasons.is_empty() {
            let severity = if bits & ADMINISTRATOR != 0 || rid == guild {
                t!("Crítica")
            } else {
                t!("Alta")
            };
            out.push((rid, name.clone(), bits, severity.into(), reasons.join(" ")));
        }
        base.insert(rid, (name, bits));
    }
    let everyone = base.get(&guild).ok_or_else(invalid)?.1;
    for (&uid, m) in &mut members {
        let mut bits = everyone;
        let mut complete = m.roles.is_some();
        for rid in m.ids() {
            if let Some((_, grants)) = base.get(rid) {
                bits |= *grants;
            } else {
                complete = false;
            }
        }
        m.bits = bits;
        m.complete = complete;
        // Evita repetir la alerta general de @everyone para toda la lista.
        if bits & DANGER == 0 || (!m.bot && bits & DANGER & !everyone == 0) {
            continue;
        }
        if out.len() >= LIMIT {
            return Ok((out, true));
        }
        let severity = if bits & ADMINISTRATOR != 0 {
            t!("Crítica")
        } else {
            t!("Alta")
        };
        let reason = if complete {
            t!("Los roles combinados con @everyone conceden gestión o moderación.")
        } else {
            t!("Los roles conocidos conceden gestión o moderación. Faltan datos de otros roles.")
        };
        out.push((uid, m.title(), bits, severity.into(), reason.into()));
    }
    for ch in channels {
        let Some(overwrites) = ch["permission_overwrites"].as_array() else {
            continue;
        };
        let mut rules = Rules::new();
        for o in overwrites.iter().filter(|o| o["type"] == 0) {
            let entry = rules.entry(id(&o["id"]).ok_or_else(invalid)?).or_default();
            entry.0 |= number(&o["deny"]).unwrap_or(0);
            entry.1 |= number(&o["allow"]).ok_or_else(invalid)?;
        }
        for o in overwrites.iter().filter(|o| o["type"] == 1) {
            let uid = id(&o["id"]).ok_or_else(invalid)?;
            let allow = number(&o["allow"]).ok_or_else(invalid)?;
            let deny = number(&o["deny"]).ok_or_else(invalid)?;
            if Some(uid) == owner || everyone & ADMINISTRATOR != 0 || (allow | deny) == 0 {
                continue;
            }
            let channel = display_line(ch["name"].as_str().unwrap_or_default());
            let member = members.get(&uid);
            if member.is_some_and(|m| m.bits & ADMINISTRATOR != 0) {
                continue;
            }
            let (bits, opened, reason) = if let Some(m) = member.filter(|m| m.complete) {
                let (before, after) = channel_bits(m, guild, &rules, deny, allow);
                if before == after {
                    continue;
                }
                (
                    after,
                    after & !before,
                    tf!(
                        "#{} tiene una excepción individual. Permisos añadidos: {}. Retirados: {}.",
                        channel,
                        permission_names(after & !before),
                        permission_names(before & !after)
                    ),
                )
            } else {
                (
                    allow,
                    allow,
                    tf!(
                        "#{} tiene una excepción individual. Permisos concedidos: {}. Denegados: {}. Faltan roles para calcular el resultado.",
                        channel,
                        permission_names(allow),
                        permission_names(deny)
                    ),
                )
            };
            if out.len() >= LIMIT {
                return Ok((out, true));
            }
            let name = member.map_or_else(|| tf!("Miembro · ID {}", uid), Subject::title);
            let severity = if opened & DANGER != 0 {
                t!("Alta")
            } else if opened != 0 {
                t!("Media")
            } else {
                t!("Informativa")
            };
            out.push((uid, name, bits, severity.into(), reason));
        }
        let (denied, allowed) = rules.get(&guild).copied().unwrap_or_default();
        let inherited = (everyone & !denied) | allowed;
        for (rid, (_, allow)) in rules {
            let Some((name, bits)) = base.get(&rid) else {
                continue;
            };
            if (everyone | *bits) & ADMINISTRATOR != 0 {
                continue;
            }
            let before = if rid == guild {
                everyone
            } else {
                inherited | (*bits & !denied)
            };
            let opened = allow & !before;
            let channel = display_line(ch["name"].as_str().unwrap_or_default());
            let (severity, reason) = if opened & (MANAGE_CHANNELS | HOOKS | MANAGE_ROLES) != 0 {
                (t!("Alta"), tf!("#{} concede permisos de gestión.", channel))
            } else if opened & VIEW_CHANNEL != 0 {
                (t!("Media"), tf!("#{} abre la lectura del canal.", channel))
            } else if opened & SEND_MESSAGES != 0 {
                (t!("Media"), tf!("#{} permite enviar mensajes.", channel))
            } else {
                continue;
            };
            if out.len() >= LIMIT {
                return Ok((out, true));
            }
            out.push((rid, name.clone(), *bits, severity.into(), reason));
        }
    }
    Ok((out, false))
}

#[derive(Debug, Serialize, Deserialize, PartialEq, Eq)]
#[serde(deny_unknown_fields)]
struct Backup {
    guild: u64,
    account: u64,
    // Si ya había una pausa, se conserva sin tocarla.
    pause: Option<u64>,
    channels: BTreeMap<u64, u64>,
}

fn pause(info: &Value, now: u64) -> Result<Option<u64>, Stop> {
    let incidents = info.get("incidents_data").ok_or_else(invalid)?;
    if incidents.is_null() {
        return Ok(None);
    }
    let until = incidents
        .get("invites_disabled_until")
        .ok_or_else(invalid)?;
    if until.is_null() {
        return Ok(None);
    }
    let ms = until.as_str().and_then(parse_iso_ms).ok_or_else(invalid)?;
    Ok((ms > now).then_some(ms))
}
fn slow(ch: &Value) -> Option<u64> {
    (ch["type"] == 0)
        .then(|| ch["rate_limit_per_user"].as_u64())
        .flatten()
        .filter(|v| *v <= 21600)
}

fn snapshot(
    guild: u64,
    account: u64,
    selected: &[u64],
    channels: &[Value],
    current: Option<u64>,
    now: u64,
) -> Result<Backup, Stop> {
    if selected.is_empty() || selected.len() > LIMIT {
        return Err(invalid());
    }
    let mut old = BTreeMap::new();
    for cid in selected {
        let rate = channels
            .iter()
            .find(|ch| id(&ch["id"]) == Some(*cid))
            .and_then(slow)
            .ok_or_else(invalid)?;
        if rate < SLOW {
            old.insert(*cid, rate);
        }
    }
    Ok(Backup {
        guild,
        account,
        pause: current.is_none().then_some((now + HOUR) / 1000 * 1000),
        channels: old,
    })
}

fn persist(path: &Path, backup: &Backup) -> io::Result<()> {
    fs::create_dir_all(path.parent().ok_or(io::ErrorKind::InvalidInput)?)?;
    let mut file = fs::OpenOptions::new()
        .write(true)
        .create_new(true)
        .open(path)?;
    let result = file
        .write_all(&serde_json::to_vec(backup)?)
        .and_then(|_| file.sync_all());
    drop(file);
    if result.is_err() {
        let _ = fs::remove_file(path);
    }
    result
}

fn read(path: &Path, guild: u64, account: u64) -> Result<Backup, Stop> {
    let file = fs::File::open(path).map_err(|_| disk())?;
    if file.metadata().map_err(|_| disk())?.len() > 32768 {
        return Err(disk());
    }
    let b: Backup = serde_json::from_reader(file).map_err(|_| disk())?;
    if b.guild != guild
        || b.account != account
        || b.channels.len() > LIMIT
        || b.channels.values().any(|&v| v >= SLOW)
    {
        return Err(disk());
    }
    Ok(b)
}

// Releer el servidor hace que la restauración sea idempotente tras un cierre
// entre dos peticiones y protege los cambios posteriores de otros moderadores.
fn plan(
    b: &Backup,
    restore: bool,
    current: Option<u64>,
    channels: &[Value],
) -> (Vec<Request>, usize) {
    let mut ops = Vec::new();
    let mut skipped = 0;
    if let Some(until) = b.pause {
        if !restore || current == Some(until) {
            let value = (!restore).then(|| iso_utc(until));
            ops.push(request(
                Method::Put,
                format!("/guilds/{}/incident-actions", b.guild),
                Some(json!({"invites_disabled_until":value})),
            ));
        } else if current.is_some() {
            skipped += 1;
        }
    }
    for (&cid, &old) in &b.channels {
        let rate = channels
            .iter()
            .find(|ch| id(&ch["id"]) == Some(cid))
            .and_then(slow);
        if restore && rate == Some(old) {
            continue;
        }
        if rate != Some(if restore { SLOW } else { old }) {
            skipped += 1;
            continue;
        }
        let new = if restore { old } else { SLOW };
        ops.push(request(
            Method::Patch,
            format!("/channels/{cid}"),
            Some(json!({"rate_limit_per_user":new})),
        ));
    }
    (ops, skipped)
}

pub(super) async fn run(
    call: &mut Call<'_>,
    store: &Mutex<Store>,
    guild: u64,
    op: AdminOp,
) -> Result<AdminReply, Stop> {
    // Serializa también las reaperturas mientras se procesa la petición anterior.
    static IN_PROGRESS: tokio::sync::Mutex<()> = tokio::sync::Mutex::const_new(());
    let _guard = IN_PROGRESS.try_lock().map_err(|_| {
        Stop::Text(t!("Ya hay una operación de seguridad en curso. Vuelve a abrir esta sección cuando termine.").into())
    })?;
    let account = {
        let s = lock(store);
        let me = s.me().id;
        if !s
            .guilds()
            .iter()
            .any(|g| g.id == guild && has_guild(g, me, MANAGE_GUILD))
        {
            return Err(Stop::Text(t!("Ya no puedes gestionar el servidor.").into()));
        }
        me
    };
    let path =
        crate::prefs::file("antirraid").map(|dir| dir.join(format!("{account}-{guild}.json")));
    let info: Value =
        serde_json::from_slice(&call.send(&gs::get_guild(guild)).await?).map_err(|_| invalid())?;
    if id(&info["id"]) != Some(guild) {
        return Err(invalid());
    }
    let get = request(Method::Get, format!("/guilds/{guild}/channels"), None);
    let channels: Vec<Value> =
        serde_json::from_slice(&call.send(&get).await?).map_err(|_| invalid())?;
    if channels.len() > LIMIT || channels.iter().any(|ch| id(&ch["guild_id"]) != Some(guild)) {
        return Err(invalid());
    }
    if op == AdminOp::Security {
        let req = request(
            Method::Get,
            format!("/guilds/{guild}/roles/member-counts"),
            None,
        );
        let counts: Value = match call.send(&req).await {
            Ok(data) => serde_json::from_slice(&data).unwrap_or_default(),
            Err(Stop::Session) => return Err(Stop::Session),
            Err(_) => Value::Null,
        };
        let members = cached(&lock(store), guild);
        let (findings, more) = inspect(
            guild,
            info["roles"].as_array().ok_or_else(invalid)?,
            &channels,
            &counts,
            members,
            id(&info["owner_id"]),
        )?;
        let mut note = String::new();
        if !counts.is_object() {
            note.push_str(t!("No hay recuentos de miembros disponibles."));
        }
        if more {
            note.push(' ');
            note.push_str(t!("Se muestran los primeros 500 hallazgos."));
        }
        let pending = path.is_some_and(|p| p.try_exists().unwrap_or(true));
        let channels = channels
            .iter()
            .filter_map(|ch| {
                let rate = slow(ch)?;
                Some((
                    id(&ch["id"])?,
                    tf!("#{} · {} s", display_line(ch["name"].as_str()?), rate),
                ))
            })
            .collect();
        return Ok(AdminReply::Security {
            findings,
            channels,
            pending,
            note,
        });
    }
    let path = path.ok_or_else(disk)?;
    let now = SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_err(|_| invalid())?
        .as_millis() as u64;
    let current = pause(&info, now)?;
    drop(info);
    let restore = op == AdminOp::RestoreRaid;
    let backup = if let AdminOp::ActivateRaid(ids) = op {
        let b = snapshot(guild, account, &ids, &channels, current, now)?;
        if b.channels.is_empty() && b.pause.is_none() {
            return Err(Stop::Text(
                t!("Las invitaciones ya están pausadas y los canales ya tienen suficiente espera.")
                    .into(),
            ));
        }
        persist(&path, &b).map_err(|_| disk())?;
        b
    } else {
        read(&path, guild, account)?
    };
    let (requests, skipped) = plan(&backup, restore, current, &channels);
    drop(channels);
    let mut ok = 0;
    let mut error = String::new();
    for req in &requests {
        match call.rest.call_detailed(req).await {
            Ok(_) => ok += 1,
            Err(NetError::Unauthorized) => return Err(Stop::Session),
            Err(e) => {
                let stop = matches!(
                    e,
                    NetError::RateLimited | NetError::Network | NetError::Timeout
                );
                if error.is_empty() {
                    error = if req.method == Method::Put {
                        tf!("Invitaciones: {}", e.reason())
                    } else {
                        tf!("Canal {}: {}", req.route.channel(), e.reason())
                    };
                }
                if stop {
                    break;
                }
            }
        }
    }
    let failed = requests.len() - ok;
    let mut pending = true;
    if restore && failed == 0 {
        if fs::remove_file(path).is_ok() {
            pending = false
        } else {
            error = t!("No se pudo retirar la copia local.").into();
        }
    }
    let text = tf!(
        "Cambios completados: {}. Fallidos o sin intentar: {}. Omitidos por cambios externos: {}. {}",
        ok,
        failed,
        skipped,
        error
    );
    Ok(AdminReply::RaidResult(text, pending))
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(cid: u64, delay: u64) -> Value {
        json!({"id":cid.to_string(),"type":0,"rate_limit_per_user":delay})
    }

    #[test]
    fn dangerous_roles_and_channel_grants_only() {
        let roles = [
            json!({"id":"1","name":"@everyone","permissions":BAN_MEMBERS}),
            json!({"id":"2","name":"Equipo","permissions":ADMINISTRATOR}),
            json!({"id":"3","name":"Integración","permissions":HOOKS | MANAGE_ROLES, "tags":{"bot_id":"5"}}),
            json!({"id":"4","name":"Lectores","permissions":0}),
        ];
        let channel = json!({"name":"anuncios","permission_overwrites":[
            {"id":"4","type":0,"allow":"1024","deny":"0"},
            {"id":"2","type":0,"allow":"1024","deny":"0"},
            {"id":"3","type":0,"allow":HOOKS,"deny":"0"}
        ]});
        let (rows, more) = inspect(
            1,
            &roles,
            &[channel],
            &json!({"2":12}),
            Members::new(),
            None,
        )
        .ok()
        .unwrap();
        assert!(!more);
        assert_eq!(
            rows.iter().map(|r| r.0).collect::<Vec<_>>(),
            [1, 2, 3, 5, 4]
        );
        assert!(rows[1].4.contains("12"));
        assert!(rows[2].4.contains("bot"));
        assert_eq!(rows[3].2, BAN_MEMBERS | HOOKS | MANAGE_ROLES);
        assert!(rows[4].4.contains("anuncios"));
    }

    #[test]
    fn detects_reopening_after_everyone_denial_but_not_redundant_grants() {
        let roles = [
            json!({"id":"1","name":"@everyone","permissions":VIEW_CHANNEL}),
            json!({"id":"2","name":"Lectores","permissions":VIEW_CHANNEL}),
        ];
        let channels = [
            json!({"name":"abierto","permission_overwrites":[{"id":"2","type":0,"allow":VIEW_CHANNEL}]}),
            json!({"name":"cerrado","permission_overwrites":[
                {"id":"1","type":0,"deny":VIEW_CHANNEL,"allow":"0"},
                {"id":"2","type":0,"allow":VIEW_CHANNEL}
            ]}),
        ];
        let (rows, _) = inspect(1, &roles, &channels, &Value::Null, Members::new(), None)
            .ok()
            .unwrap();
        assert_eq!(rows.len(), 1);
        assert_eq!(rows[0].0, 2);
        assert!(rows[0].4.contains("cerrado"));
    }

    #[test]
    fn aggregate_bot_and_members_then_apply_personal_rules_last() {
        let roles = [
            json!({"id":"1","name":"@everyone","permissions":VIEW_CHANNEL}),
            json!({"id":"2","name":"Bot","permissions":SEND_MESSAGES,"tags":{"bot_id":"7"}}),
            json!({"id":"3","name":"Equipo","permissions":BAN_MEMBERS}),
            json!({"id":"4","name":"Admin","permissions":ADMINISTRATOR}),
        ];
        let channel = json!({"name":"general","permission_overwrites":[
            {"id":"1","type":0,"deny":VIEW_CHANNEL,"allow":0},
            {"id":"2","type":0,"deny":SEND_MESSAGES,"allow":VIEW_CHANNEL},
            {"id":"3","type":0,"deny":VIEW_CHANNEL,"allow":SEND_MESSAGES},
            {"id":"7","type":1,"deny":SEND_MESSAGES,"allow":HOOKS},
            {"id":"8","type":1,"deny":0,"allow":SEND_MESSAGES},
            {"id":"9","type":1,"deny":0,"allow":HOOKS},
            {"id":"10","type":1,"deny":0,"allow":HOOKS},
            {"id":"11","type":1,"deny":0,"allow":HOOKS}
        ]});
        let members = [(7, 3), (8, 3), (9, 4)]
            .into_iter()
            .map(|(uid, rid)| {
                (
                    uid,
                    Subject {
                        roles: Some(vec![rid].into()),
                        ..Default::default()
                    },
                )
            })
            .collect();
        let (rows, more) = inspect(1, &roles, &[channel], &Value::Null, members, Some(11))
            .ok()
            .unwrap();
        assert!(!more);
        let bits = |uid| {
            rows.iter()
                .filter(|r| r.0 == uid)
                .map(|r| r.2)
                .collect::<Vec<_>>()
        };
        assert_eq!(
            bits(7),
            [
                VIEW_CHANNEL | SEND_MESSAGES | BAN_MEMBERS,
                VIEW_CHANNEL | BAN_MEMBERS | HOOKS
            ]
        );
        assert_eq!(bits(8), [VIEW_CHANNEL | BAN_MEMBERS]);
        assert_eq!(bits(9), [VIEW_CHANNEL | ADMINISTRATOR]);
        assert_eq!(bits(10), [HOOKS]);
        assert!(bits(11).is_empty());
    }

    #[test]
    fn scoped_persistent_backup_never_overwritten() {
        let path = std::env::temp_dir().join(format!(
            "discol-raid-{}-{}.json",
            std::process::id(),
            SystemTime::now()
                .duration_since(UNIX_EPOCH)
                .unwrap()
                .as_nanos()
        ));
        let b = snapshot(1, 2, &[3], &[text(3, 7)], None, 1000)
            .ok()
            .unwrap();
        persist(&path, &b).unwrap();
        assert_eq!(
            persist(&path, &b).unwrap_err().kind(),
            io::ErrorKind::AlreadyExists
        );
        assert!(read(&path, 2, 2).is_err());
        assert!(read(&path, 1, 3).is_err());
        assert_eq!(read(&path, 1, 2).ok(), Some(b));
        fs::write(&path, b"{").unwrap();
        assert!(read(&path, 1, 2).is_err());
        fs::remove_file(path).unwrap();
    }

    #[test]
    fn selected_only_and_no_weaker_limit() {
        let channels = [text(7, 3), text(8, 90), text(9, 0)];
        let b = snapshot(1, 2, &[7, 8], &channels, None, 1000).ok().unwrap();
        let (requests, skipped) = plan(&b, false, None, &channels);
        assert_eq!(skipped, 0);
        assert_eq!(requests.len(), 2);
        assert_eq!(requests[0].method, Method::Put);
        assert_eq!(requests[0].path, "/guilds/1/incident-actions");
        assert!(!requests[0].body.as_ref().unwrap().contains("dms"));
        assert_eq!(requests[1].path, "/channels/7");
        assert_eq!(
            requests[1].body.as_deref(),
            Some(r#"{"rate_limit_per_user":30}"#)
        );
        assert!(snapshot(1, 2, &[500], &channels, None, 1000).is_err());
        assert!(snapshot(1, 2, &[], &channels, None, 1000).is_err());
    }

    #[test]
    fn restore_partial_then_retry_and_preserve_external_changes() {
        let b = snapshot(
            1,
            2,
            &[7, 8, 9],
            &[text(7, 3), text(8, 0), text(9, 1)],
            None,
            1000,
        )
        .ok()
        .unwrap();
        let (requests, skipped) = plan(&b, true, b.pause, &[text(7, 30), text(8, 0), text(9, 60)]);
        assert_eq!(skipped, 1);
        assert_eq!(requests.len(), 2);
        assert_eq!(
            requests[0].body.as_deref(),
            Some(r#"{"invites_disabled_until":null}"#)
        );
        assert_eq!(
            requests[1].body.as_deref(),
            Some(r#"{"rate_limit_per_user":3}"#)
        );
        let (requests, skipped) =
            plan(&b, true, Some(9000), &[text(7, 3), text(8, 0), text(9, 60)]);
        assert_eq!(skipped, 2);
        assert!(requests.is_empty());
    }

    #[test]
    fn preserve_existing_pause_and_fail_closed_when_unknown() {
        let info =
            json!({"incidents_data":{"invites_disabled_until":"2026-01-01T00:00:00.000000+00:00"}});
        let until = pause(&info, 1).ok().flatten().unwrap();
        let b = snapshot(1, 2, &[7], &[text(7, 0)], Some(until), 1)
            .ok()
            .unwrap();
        assert_eq!(b.pause, None);
        assert_eq!(pause(&info, until).ok(), Some(None));
        assert!(pause(&json!({}), 1).is_err());
        assert!(pause(&json!({"incidents_data":{"invites_disabled_until":"?"}}), 1).is_err());
    }
}
