//! Kurze Einladungscodes (5 Buchstaben) für die Live-Sitzung.
//!
//! In 5 Buchstaben passt keine Internet-Adresse. Deshalb hinterlegt der Gastgeber den langen
//! Verbindungscode (siehe `p2p`) und einen zufälligen Sitzungsschlüssel bei einer kleinen
//! Vermittlung (Cloudflare Worker, Quelltext in `invite-relay/`). Der Gast holt beides mit dem
//! kurzen Code ab und hinterlegt dabei seine eigene Adresse. Danach verbinden sich beide direkt;
//! Map-Daten laufen nie über die Vermittlung. Ein Code gilt 10 Minuten und für einen Gast.

use crate::collab::{Collab, GuestDoor};
use crate::p2p::Invite;
use serde_json::{json, Value};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::Sender;
use std::sync::Arc;
use std::time::{Duration, Instant};

/// Adresse der Vermittlung (leer = kurze Codes sind ausgeschaltet)
const DEFAULT_URL: &str = "";

/// Buchstaben ohne I und O (leicht mit 1 und 0 zu verwechseln)
const LETTERS: &[u8; 24] = b"ABCDEFGHJKLMNPQRSTUVWXYZ";
const CODE_LEN: usize = 5;

const POLL_EVERY: Duration = Duration::from_secs(2);
const KEEPALIVE_EVERY: Duration = Duration::from_secs(15);

/// Adresse der Vermittlung; `AMBOSS_INVITE_RELAY` ersetzt die eingebaute (Tests, eigener Worker)
pub fn url() -> Option<String> {
    let u = std::env::var("AMBOSS_INVITE_RELAY").unwrap_or_else(|_| DEFAULT_URL.into());
    let u = u.trim().trim_end_matches('/').to_string();
    (!u.is_empty()).then_some(u)
}

/// Eingabe als kurzer Code lesen (Kleinschreibung, Leerzeichen und Bindestriche sind egal)
pub fn short_code(s: &str) -> Option<String> {
    let c: String = s.chars().filter(|c| !c.is_whitespace() && *c != '-').collect::<String>().to_ascii_uppercase();
    (c.len() == CODE_LEN && c.bytes().all(|b| LETTERS.contains(&b))).then_some(c)
}

/// Zufälliges Passwort, wenn der Gastgeber keines festlegt
pub fn random_password() -> String {
    let mut out = String::new();
    while out.len() < 12 {
        for b in crate::netcrypt::random_bytes::<16>() {
            if b < 240 && out.len() < 12 {
                out.push(LETTERS[b as usize % LETTERS.len()].to_ascii_lowercase() as char);
            }
        }
    }
    out
}

fn call(base: &str, path: &str, body: &Value) -> Result<Value, String> {
    let (status, out) = crate::update::http_post_json(&format!("{base}/v1/{path}"), &body.to_string(), 15)?;
    let v: Value = serde_json::from_slice(&out).unwrap_or(Value::Null);
    if status == 200 {
        return Ok(v);
    }
    Err(match (status, v["error"].as_str().unwrap_or("")) {
        (404, "unknown") => "Diesen Code gibt es nicht oder er ist abgelaufen".into(),
        (409, _) => "Dieser Code wurde schon benutzt – der Gastgeber kann einen neuen erstellen".into(),
        (429, "too_many") => "Zu viele Versuche – bitte 10 Minuten warten".into(),
        _ => format!("Die Vermittlung antwortet nicht richtig (HTTP {status})"),
    })
}

/// Fortschritt beim Gastgeber
pub enum HostEvent {
    /// Code steht fest und gilt bis zum Zeitpunkt
    Code(String, Instant),
    /// ein Gast hat den Code benutzt, die Verbindung wird aufgebaut
    Guest,
    Expired,
    Failed(String),
}

/// Gastgeber: Einladung anlegen, auf den Gast warten und ihn hereinlassen (im Hintergrund aufrufen)
pub fn host_invite(base: &str, door: GuestDoor, inv: Invite, cancel: Arc<AtomicBool>, tx: Sender<HostEvent>) {
    let key = crate::netcrypt::random_bytes::<32>();
    let r = match call(base, "new", &json!({"host": inv.code(), "key": hex(&key)})) {
        Ok(r) => r,
        Err(e) => {
            let _ = tx.send(HostEvent::Failed(e));
            return;
        }
    };
    let (Some(code), Some(owner)) = (r["code"].as_str(), r["owner"].as_str()) else {
        let _ = tx.send(HostEvent::Failed("Die Vermittlung antwortet nicht richtig".into()));
        return;
    };
    let me = json!({"code": code, "owner": owner});
    let until = Instant::now() + Duration::from_secs(r["ttl"].as_u64().unwrap_or(600).min(3600));
    let _ = tx.send(HostEvent::Code(code.to_string(), until));
    let (mut next_poll, mut next_alive) = (Instant::now() + POLL_EVERY, Instant::now() + KEEPALIVE_EVERY);
    while Instant::now() < until {
        std::thread::sleep(Duration::from_millis(100));
        if cancel.load(Ordering::SeqCst) {
            let _ = call(base, "cancel", &me);
            return;
        }
        // der Router vergisst die geöffnete Adresse sonst nach etwa 30 Sekunden
        if Instant::now() >= next_alive {
            inv.keepalive();
            next_alive = Instant::now() + KEEPALIVE_EVERY;
        }
        if Instant::now() < next_poll {
            continue;
        }
        // einzelne Aussetzer im Netz überstehen: einfach beim nächsten Mal wieder fragen
        let guest = call(base, "poll", &me).ok().and_then(|r| r["guest"].as_str().map(str::to_string));
        next_poll = Instant::now() + POLL_EVERY;
        if let Some(g) = guest {
            match crate::p2p::parse_code(&g) {
                Ok(peer) => {
                    door.accept(inv, peer, Some(key));
                    let _ = tx.send(HostEvent::Guest);
                }
                Err(e) => {
                    let _ = tx.send(HostEvent::Failed(e));
                }
            }
            return;
        }
    }
    let _ = tx.send(HostEvent::Expired);
}

/// Gast: mit dem kurzen Code beitreten (blockiert, also im Hintergrund aufrufen)
pub fn join(base: &str, code: &str, name: &str, inv: Invite) -> Result<Collab, String> {
    let r = call(base, "join", &json!({"code": code, "guest": inv.code()}))?;
    let bad = || "Die Vermittlung antwortet nicht richtig".to_string();
    let host = crate::p2p::parse_code(r["host"].as_str().ok_or_else(bad)?)?;
    let key = r["key"].as_str().and_then(unhex).ok_or_else(bad)?;
    Collab::join_code_with_key(name, inv, &host, key, Duration::from_secs(45))
}

fn hex(b: &[u8]) -> String {
    b.iter().map(|x| format!("{x:02x}")).collect()
}

fn unhex(s: &str) -> Option<[u8; 32]> {
    if s.len() != 64 || !s.is_ascii() {
        return None;
    }
    let mut out = [0u8; 32];
    for (i, o) in out.iter_mut().enumerate() {
        *o = u8::from_str_radix(&s[i * 2..i * 2 + 2], 16).ok()?;
    }
    Some(out)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn code_input() {
        assert_eq!(short_code(" kq-xmb ").as_deref(), Some("KQXMB"));
        assert_eq!(short_code("KQXM"), None);
        assert_eq!(short_code("KQXM1"), None);
        assert_eq!(short_code("AMB1-AQAAAAAA"), None);
        assert_eq!(short_code("ÄÖ"), None);
        let k = crate::netcrypt::random_bytes::<32>();
        assert_eq!(unhex(&hex(&k)), Some(k));
        assert_eq!(unhex("ab"), None);
        assert_eq!(random_password().len(), 12);
    }

    /// Ganzer Weg gegen einen laufenden Worker (`npx wrangler dev` in invite-relay/):
    /// AMBOSS_INVITE_RELAY=http://127.0.0.1:8799 cargo test relay_live -- --ignored
    #[test]
    #[ignore]
    fn relay_live() {
        let base = url().expect("AMBOSS_INVITE_RELAY setzen");
        let mut ea = crate::editor::Editor::new(Default::default());
        let b = ea.map.make_box(crate::geometry::Aabb::new(glam::DVec3::ZERO, glam::DVec3::splat(64.0)), "DEV/X", 0.25);
        ea.map.world.solids.push(b.into());
        let mut host = Collab::host("Anna", 0, &random_password(), &ea).unwrap();
        let (tx, rx) = std::sync::mpsc::channel();
        let cancel = Arc::new(AtomicBool::new(false));
        let (door, base2, cancel2) = (host.guest_door().unwrap(), base.clone(), cancel.clone());
        std::thread::spawn(move || host_invite(&base2, door, Invite::local_only(), cancel2, tx));
        let code = match rx.recv_timeout(Duration::from_secs(20)).unwrap() {
            HostEvent::Code(c, _) => c,
            HostEvent::Failed(e) => panic!("{e}"),
            _ => panic!(),
        };
        assert_eq!(short_code(&code).as_deref(), Some(code.as_str()));
        let mut guest = join(&base, &code, "Ben", Invite::local_only()).unwrap();
        assert!(matches!(rx.recv_timeout(Duration::from_secs(10)).unwrap(), HostEvent::Guest));
        let mut eb = crate::editor::Editor::new(Default::default());
        let until = Instant::now() + Duration::from_secs(10);
        while Instant::now() < until && eb.map.world.solids.is_empty() {
            host.poll(&mut ea, Default::default(), false);
            guest.poll(&mut eb, Default::default(), false);
            std::thread::sleep(Duration::from_millis(20));
        }
        assert_eq!(eb.map.world.solids.len(), 1, "Map ist beim Gast angekommen");
        // derselbe Code ein zweites Mal
        let e = join(&base, &code, "Cem", Invite::local_only()).err().unwrap();
        assert!(e.contains("schon benutzt"), "{e}");
        // Abbrechen macht den Code ungültig
        let (tx, rx) = std::sync::mpsc::channel();
        let (door, base2, cancel2) = (host.guest_door().unwrap(), base.clone(), cancel.clone());
        let t = std::thread::spawn(move || host_invite(&base2, door, Invite::local_only(), cancel2, tx));
        let HostEvent::Code(code, _) = rx.recv_timeout(Duration::from_secs(20)).unwrap() else { panic!() };
        cancel.store(true, Ordering::SeqCst);
        t.join().unwrap();
        let e = join(&base, &code, "Cem", Invite::local_only()).err().unwrap();
        assert!(e.contains("gibt es nicht"), "{e}");
    }
}
