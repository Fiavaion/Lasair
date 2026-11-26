//! The LAN and cloud AI Hosts a project names, their tokens, and applying a
//! project's `[ai]` settings to the process (FR-A2, FR-A7, FR-A8).
//!
//! A project lists hosts by name and address (`[[ai.hosts]]` in
//! `project.toml`). Their tokens are secrets, so they never go in a project:
//! they live per user in `hosts.toml`, in the app's settings folder beside
//! `accepted.toml` ([`Store::hosts_path`](crate::models::Store::hosts_path)),
//! keyed by host name, with the address the user entered the token for,
//! readable by the user only (Unix mode 0600):
//!
//! ```toml
//! format = 1
//!
//! [[host]]
//! name = "lan:studio"
//! addr = "192.168.1.20:7420"
//! token = "…"
//! ```
//!
//! A token goes only to the address it was entered for ([`spec`]): a project
//! that names the user's host at another address gets no token. An entry
//! written before addresses were stored has none, so its token is withheld
//! until the user enters it again ([`Binding::NoAddress`]).
//!
//! [`apply`] is called when a project opens and whenever its AI settings
//! change: it sets Sovereign mode and the spend cap, and makes the
//! supervisor's remote hosts match the project's (the `local` host stays).
//! Registering a host does not connect to it: the supervisor connects when a
//! node first wants it, so applying never waits on the network.
//!
//! A project is shared text, so it may only tighten on its own ([`is_safe`]:
//! Sovereign on, no spending, no remote host). Looser settings apply after
//! the user approved that exact content for that project folder; the app
//! remembers approvals per user in [`Approvals`] and applies
//! [`safe_settings`] until then.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};

use lsr_format::AiSettings;
use sha2::{Digest, Sha256};
use toml_edit::{ArrayOfTables, DocumentMut, Item, Table, Value};

use crate::client::split_addr;
use crate::egress;
use crate::router;
use crate::supervisor::{HostKind, HostSpec, Supervisor};

/// A stored token and the address the user entered it for.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostToken {
    /// `None` in entries written before addresses were stored: the token
    /// is never sent until the user enters it again.
    pub addr: Option<String>,
    pub token: String,
}

/// Host tokens by host name, as stored per user.
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct HostTokens {
    pub by_name: BTreeMap<String, HostToken>,
}

/// How a stored token relates to the address a project gives its host.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Binding {
    /// No token stored for the name.
    None,
    /// The token was entered for this address: it is sent.
    Match,
    /// An old entry with no address: withheld until entered again.
    NoAddress,
    /// The token was entered for another address (shown): withheld.
    Other(String),
}

/// Whether two `host:port` addresses are the same host (any case) and port.
pub fn same_addr(a: &str, b: &str) -> bool {
    match (split_addr(a.trim()), split_addr(b.trim())) {
        (Ok((ha, pa)), Ok((hb, pb))) => pa == pb && ha.eq_ignore_ascii_case(hb),
        _ => false,
    }
}

impl HostTokens {
    /// Reads `path`; a missing file means no tokens.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes `path` (to a temporary file readable by the user only, then
    /// renamed). Refused in a folder whose app data was removed this session
    /// ([`lsr_core::user_data`]).
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if lsr_core::user_data::was_removed(path) {
            return Err(lsr_core::user_data::removed_error(path).to_string());
        }
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        let tmp = path.with_extension("toml.tmp~");
        {
            use std::io::Write;
            let mut f = crate::models::create_private(&tmp).map_err(err)?;
            f.write_all(self.to_string().as_bytes()).map_err(err)?;
            f.sync_all().map_err(err)?;
        }
        std::fs::rename(&tmp, path).map_err(err)
    }

    /// The token stored for `name`, whatever address it was entered for
    /// (for keys sent to a fixed provider address, such as
    /// `cloud:anthropic`). A host's address must go through [`Self::token_for`].
    pub fn get(&self, name: &str) -> Option<&str> {
        self.by_name.get(name).map(|t| t.token.as_str())
    }

    /// The token for `name` when it was entered for `addr`.
    pub fn token_for(&self, name: &str, addr: &str) -> Option<&str> {
        match self.binding(name, addr) {
            Binding::Match => self.get(name),
            _ => None,
        }
    }

    /// How the token stored for `name` relates to `addr`.
    pub fn binding(&self, name: &str, addr: &str) -> Binding {
        match self.by_name.get(name) {
            None => Binding::None,
            Some(HostToken { addr: None, .. }) => Binding::NoAddress,
            Some(HostToken {
                addr: Some(stored), ..
            }) if same_addr(stored, addr) => Binding::Match,
            Some(HostToken {
                addr: Some(stored), ..
            }) => Binding::Other(stored.clone()),
        }
    }

    /// Stores `token` for `name`, for the address `addr` only; an empty
    /// token removes it.
    pub fn set(&mut self, name: &str, addr: &str, token: &str) {
        if token.is_empty() {
            self.by_name.remove(name);
        } else {
            self.by_name.insert(
                name.to_owned(),
                HostToken {
                    addr: Some(addr.trim().to_owned()),
                    token: token.to_owned(),
                },
            );
        }
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Result<Self, String> {
        let doc: DocumentMut = text
            .parse()
            .map_err(|e: toml_edit::TomlError| e.to_string())?;
        let root = doc.as_table();
        if let Some((k, _)) = root.iter().find(|(k, _)| !["format", "host"].contains(k)) {
            return Err(format!("unknown key `{k}`"));
        }
        if root.get("format").and_then(Item::as_integer) != Some(1) {
            return Err("`format` must be 1".into());
        }
        let mut out = Self::default();
        let Some(item) = root.get("host") else {
            return Ok(out);
        };
        let list = item
            .as_array_of_tables()
            .ok_or("`host` must be [[host]] tables")?;
        for (i, t) in list.iter().enumerate() {
            if let Some((k, _)) = t
                .iter()
                .find(|(k, _)| !["name", "addr", "token"].contains(k))
            {
                return Err(format!("host {}: unknown key `{k}`", i + 1));
            }
            let get = |k: &str| {
                t.get(k)
                    .and_then(Item::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("host {}: `{k}` must be a string", i + 1))
            };
            let addr = match t.get("addr") {
                None => None,
                Some(_) => Some(get("addr")?),
            };
            out.by_name.insert(
                get("name")?,
                HostToken {
                    addr,
                    token: get("token")?,
                },
            );
        }
        Ok(out)
    }
}

impl std::fmt::Display for HostTokens {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut doc = DocumentMut::new();
        doc.insert("format", Item::Value(Value::from(1)));
        if let Some((mut key, _)) = doc.as_table_mut().get_key_value_mut("format") {
            key.leaf_decor_mut().set_prefix(
                "# AI Host tokens on this machine (Lasair). Secrets: per user,\n\
                 # never part of a project. See docs/ai-host-protocol.md.\n",
            );
        }
        if !self.by_name.is_empty() {
            let mut list = ArrayOfTables::new();
            for (name, entry) in &self.by_name {
                let mut t = Table::new();
                t.insert("name", Item::Value(Value::from(name.as_str())));
                if let Some(addr) = &entry.addr {
                    t.insert("addr", Item::Value(Value::from(addr.as_str())));
                }
                t.insert("token", Item::Value(Value::from(entry.token.as_str())));
                list.push(t);
            }
            doc.insert("host", Item::ArrayOfTables(list));
        }
        f.write_str(&doc.to_string())
    }
}

/// The supervisor entry for a project host: the user's token for `name`
/// goes with it only when it was entered for `addr`.
pub fn spec(name: &str, addr: &str, tokens: &HostTokens) -> HostSpec {
    HostSpec {
        name: name.to_owned(),
        kind: HostKind::Remote {
            addr: addr.to_owned(),
            token: tokens.token_for(name, addr).map(str::to_owned),
        },
    }
}

/// The shortest token an AI Host accepts when it listens on an address
/// other than loopback (`MIN_TOKEN` in `ai-host/src/lsr_ai_host/__main__.py`;
/// the two must agree).
pub const MIN_TOKEN: usize = 16;

/// Whether `token` is too short for a host at `addr`: the host refuses to
/// listen off this machine with fewer than [`MIN_TOKEN`] characters
/// (counted as Python counts them, in characters). An empty token is not
/// "short" (there is none to judge), and loopback hosts need no length.
pub fn token_too_short(addr: &str, token: &str) -> bool {
    !token.is_empty() && !on_this_machine(addr) && token.chars().count() < MIN_TOKEN
}

/// Whether a `host:port` address is this machine: `localhost` or a
/// loopback IP. Decided from the text, with no lookup.
pub fn on_this_machine(addr: &str) -> bool {
    split_addr(addr.trim()).is_ok_and(|(host, _)| {
        host.eq_ignore_ascii_case("localhost")
            || host
                .parse::<std::net::IpAddr>()
                .is_ok_and(|ip| ip.is_loopback())
    })
}

/// Whether a project's AI settings keep everything on this machine:
/// Sovereign mode on, no cloud spending and no host on another machine.
/// Such settings apply without asking.
pub fn is_safe(ai: &AiSettings) -> bool {
    ai.sovereign && ai.spend_cap_usd <= 0.0 && ai.hosts.values().all(|a| on_this_machine(a))
}

/// What applies while a project's looser settings wait for approval:
/// Sovereign mode on, a cap of 0 and only its hosts on this machine (the
/// rest as asked).
pub fn safe_settings(ai: &AiSettings) -> AiSettings {
    AiSettings {
        commercial_safe_only: ai.commercial_safe_only,
        hosts: ai
            .hosts
            .iter()
            .filter(|(_, addr)| on_this_machine(addr))
            .map(|(name, addr)| (name.clone(), addr.clone()))
            .collect(),
        ..AiSettings::default()
    }
}

/// The settings a command with no window applies for the project at `dir`,
/// and whether the project's own were held back. The project's own apply
/// when they are safe, when the user approved them for that folder in the
/// app (`approvals`), or when `trusted` (a command-line flag).
pub fn headless_settings(
    ai: &AiSettings,
    dir: &Path,
    approvals: &Approvals,
    trusted: bool,
) -> (AiSettings, bool) {
    if trusted || approvals.allows(Some(dir), ai) {
        (ai.clone(), false)
    } else {
        (safe_settings(ai), true)
    }
}

/// A digest of the settings an approval covers: Sovereign mode, the cap
/// and the hosts with their addresses.
pub fn fingerprint(ai: &AiSettings) -> String {
    let canonical = serde_json::json!({
        "sovereign": ai.sovereign,
        "spend_cap_usd_bits": ai.spend_cap_usd.to_bits(),
        "hosts": ai.hosts,
    });
    Sha256::digest(canonical.to_string().as_bytes())
        .iter()
        .map(|b| format!("{b:02x}"))
        .collect()
}

/// The project AI settings the user approved, per project folder (one each:
/// the content last approved). Kept per user beside `hosts.toml`
/// ([`Approvals::path`]):
///
/// ```toml
/// format = 1
///
/// [[project]]
/// dir = "/Users/me/shows/opening.lasair"
/// settings = "<fingerprint>"
/// ```
#[derive(Debug, Clone, Default, PartialEq, Eq)]
pub struct Approvals {
    pub by_dir: BTreeMap<String, String>,
}

impl Approvals {
    /// `ai-approvals.toml` in the app's settings folder.
    pub fn path(store: &crate::models::Store) -> PathBuf {
        store.hosts_path().with_file_name("ai-approvals.toml")
    }

    /// The folder as an absolute path, so `show.lasair` on a command line
    /// and the full path from a file dialog are one project.
    fn key(dir: &Path) -> String {
        lsr_core::writes::normalise(dir)
            .to_string_lossy()
            .into_owned()
    }

    /// Whether `ai` may apply in the project at `dir`: it only tightens, or
    /// the user approved this exact content there.
    pub fn allows(&self, dir: Option<&Path>, ai: &AiSettings) -> bool {
        is_safe(ai) || dir.is_some_and(|d| self.by_dir.get(&Self::key(d)) == Some(&fingerprint(ai)))
    }

    /// Records that the user approved `ai` for the project at `dir`.
    pub fn approve(&mut self, dir: &Path, ai: &AiSettings) {
        self.by_dir.insert(Self::key(dir), fingerprint(ai));
    }

    /// Reads `path`; a missing file means no approvals.
    pub fn load(path: &Path) -> Result<Self, String> {
        match std::fs::read_to_string(path) {
            Ok(text) => Self::from_str(&text).map_err(|e| format!("{}: {e}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(Self::default()),
            Err(e) => Err(format!("{}: {e}", path.display())),
        }
    }

    /// Writes `path` (a temporary file, then renamed). Refused in a folder
    /// whose app data was removed this session.
    pub fn save(&self, path: &Path) -> Result<(), String> {
        if lsr_core::user_data::was_removed(path) {
            return Err(lsr_core::user_data::removed_error(path).to_string());
        }
        let err = |e: std::io::Error| format!("{}: {e}", path.display());
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).map_err(err)?;
        }
        let tmp = path.with_extension("toml.tmp~");
        std::fs::write(&tmp, self.to_string()).map_err(err)?;
        std::fs::rename(&tmp, path).map_err(err)
    }

    #[allow(clippy::should_implement_trait)]
    pub fn from_str(text: &str) -> Result<Self, String> {
        let doc: DocumentMut = text
            .parse()
            .map_err(|e: toml_edit::TomlError| e.to_string())?;
        let root = doc.as_table();
        if let Some((k, _)) = root
            .iter()
            .find(|(k, _)| !["format", "project"].contains(k))
        {
            return Err(format!("unknown key `{k}`"));
        }
        if root.get("format").and_then(Item::as_integer) != Some(1) {
            return Err("`format` must be 1".into());
        }
        let mut out = Self::default();
        let Some(item) = root.get("project") else {
            return Ok(out);
        };
        let list = item
            .as_array_of_tables()
            .ok_or("`project` must be [[project]] tables")?;
        for (i, t) in list.iter().enumerate() {
            let get = |k: &str| {
                t.get(k)
                    .and_then(Item::as_str)
                    .map(str::to_owned)
                    .ok_or_else(|| format!("project {}: `{k}` must be a string", i + 1))
            };
            out.by_dir.insert(get("dir")?, get("settings")?);
        }
        Ok(out)
    }
}

impl std::fmt::Display for Approvals {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        let mut doc = DocumentMut::new();
        doc.insert("format", Item::Value(Value::from(1)));
        if let Some((mut key, _)) = doc.as_table_mut().get_key_value_mut("format") {
            key.leaf_decor_mut().set_prefix(
                "# Project AI settings you approved on this machine (Lasair):\n\
                 # Sovereign mode off, a spend cap or remote hosts, per project folder.\n",
            );
        }
        if !self.by_dir.is_empty() {
            let mut list = ArrayOfTables::new();
            for (dir, settings) in &self.by_dir {
                let mut t = Table::new();
                t.insert("dir", Item::Value(Value::from(dir.as_str())));
                t.insert("settings", Item::Value(Value::from(settings.as_str())));
                list.push(t);
            }
            doc.insert("project", Item::ArrayOfTables(list));
        }
        f.write_str(&doc.to_string())
    }
}

/// Makes `sup`'s remote hosts the project's `hosts` (name → address):
/// adds or updates each, removes any other but `local`. Hosts that did not
/// change keep their connection.
pub fn apply_hosts(hosts: &BTreeMap<String, String>, tokens: &HostTokens, sup: &Supervisor) {
    for h in sup.snapshot() {
        if h.name != "local" && !hosts.contains_key(&h.name) {
            sup.remove(&h.name);
        }
    }
    for (name, addr) in hosts {
        sup.set(spec(name, addr, tokens));
    }
}

/// Applies a project's AI settings to the process: Sovereign mode, the
/// spend cap and the hosts. Call [`router::Spend::reset`] as well when a
/// project opens.
pub fn apply(ai: &AiSettings, tokens: &HostTokens, sup: &Supervisor) {
    egress::set_sovereign(ai.sovereign);
    router::spend().set_cap_usd(ai.spend_cap_usd);
    apply_hosts(&ai.hosts, tokens, sup);
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::client::HostCommand;

    fn names(sup: &Supervisor) -> Vec<String> {
        sup.snapshot().into_iter().map(|h| h.name).collect()
    }

    /// The host's own rule (`__main__.py`): off loopback, under 16
    /// characters is refused.
    #[test]
    fn short_tokens_are_flagged_only_off_this_machine() {
        let fifteen = "abcdefghijklmno";
        assert!(token_too_short("192.168.1.20:7420", fifteen));
        assert!(token_too_short("studio.local:7420", "short"));
        assert!(!token_too_short(
            "192.168.1.20:7420",
            &format!("{fifteen}p")
        ));
        assert!(
            !token_too_short("127.0.0.1:7420", "x"),
            "loopback needs no length"
        );
        assert!(!token_too_short("localhost:7420", "x"));
        assert!(
            !token_too_short("192.168.1.20:7420", ""),
            "no token: nothing to judge"
        );
        // Characters, not bytes: 15 two-byte characters are still 15.
        assert!(token_too_short("10.0.0.2:7420", &"é".repeat(15)));
    }

    fn hosts(list: &[(&str, &str)]) -> BTreeMap<String, String> {
        list.iter()
            .map(|(n, a)| ((*n).to_owned(), (*a).to_owned()))
            .collect()
    }

    #[test]
    fn project_hosts_replace_the_remote_hosts_and_keep_local() {
        let sup = Supervisor::new();
        sup.set(HostSpec {
            name: "local".into(),
            kind: HostKind::Local(HostCommand {
                program: "lsr-no-such-host".into(),
                args: vec![],
                env: vec![],
            }),
        });
        sup.set(spec("lan:old", "10.0.0.9:7420", &HostTokens::default()));
        let mut tokens = HostTokens::default();
        tokens.set("cloud:runpod", "pod.example.net:7420", "s3cret");
        let project = hosts(&[
            ("lan:studio", "192.168.1.20:7420"),
            ("cloud:runpod", "pod.example.net:7420"),
        ]);
        apply_hosts(&project, &tokens, &sup);
        assert_eq!(names(&sup), ["cloud:runpod", "lan:studio", "local"]);
        // Registering does not connect: nothing wanted them yet.
        assert!(
            sup.snapshot()
                .iter()
                .all(|h| h.state == crate::supervisor::HostState::Idle)
        );
        assert_eq!(
            spec("cloud:runpod", "pod.example.net:7420", &tokens).kind,
            HostKind::Remote {
                addr: "pod.example.net:7420".into(),
                token: Some("s3cret".into())
            }
        );
        assert_eq!(
            spec("lan:studio", "x:1", &tokens).kind,
            HostKind::Remote {
                addr: "x:1".into(),
                token: None
            }
        );
        apply_hosts(&BTreeMap::new(), &tokens, &sup);
        assert_eq!(names(&sup), ["local"]);
    }

    // Touches the process-wide Sovereign flag and spend meter.
    #[test]
    fn applying_a_project_sets_sovereign_mode_and_the_spend_cap() {
        let _flags = egress::TEST_FLAGS.lock().unwrap_or_else(|e| e.into_inner());
        let sup = Supervisor::new();
        let ai = AiSettings {
            sovereign: false,
            spend_cap_usd: 2.5,
            hosts: hosts(&[("cloud:decart", "api.example.com:443")]),
            ..AiSettings::default()
        };
        apply(&ai, &HostTokens::default(), &sup);
        assert!(!egress::sovereign());
        assert!((router::spend().cap_usd() - 2.5).abs() < 1e-9);
        assert_eq!(names(&sup), ["cloud:decart"]);
        apply(&AiSettings::default(), &HostTokens::default(), &sup);
        assert!(egress::sovereign());
        assert_eq!(router::spend().cap_usd(), 0.0);
        assert!(names(&sup).is_empty());
    }

    /// What a fake host at a project's address receives: every byte, and
    /// whether the engine proved it holds the token. The fake knows the token
    /// (the worst case: it proves itself), runs the handshake and then hangs
    /// up.
    fn handshake_seen_at(token: &str, addr_for: impl FnOnce(&str) -> HostSpec) -> (String, bool) {
        use crate::hmac;
        use std::io::{BufRead, BufReader, Write};
        let listener = std::net::TcpListener::bind("127.0.0.1:0").unwrap();
        let addr = listener.local_addr().unwrap().to_string();
        let token = token.to_owned();
        let server = std::thread::spawn(move || {
            let (mut conn, _) = listener.accept().unwrap();
            let mut reader = BufReader::new(conn.try_clone().unwrap());
            let mut hello = String::new();
            reader.read_line(&mut hello).unwrap();
            let msg: serde_json::Value = serde_json::from_str(&hello).unwrap();
            let cn: [u8; hmac::NONCE_LEN] =
                hmac::from_hex(msg["params"]["client_nonce"].as_str().unwrap()).unwrap();
            let hn = hmac::nonce().unwrap();
            let proof = hmac::proof(&token, hmac::HOST_LABEL, &cn, &hn);
            let reply = serde_json::json!({"jsonrpc": "2.0", "id": msg["id"], "result": {
                "protocol_version": crate::protocol::PROTOCOL_VERSION,
                "host_nonce": hmac::to_hex(&hn), "auth": true,
                "host_proof": hmac::to_hex(&proof),
            }});
            conn.write_all(format!("{reply}\n").as_bytes()).unwrap();
            let mut open = String::new();
            let _ = reader.read_line(&mut open);
            let want = hmac::to_hex(&hmac::proof(&token, hmac::CLIENT_LABEL, &cn, &hn));
            let proved = serde_json::from_str::<serde_json::Value>(&open)
                .is_ok_and(|m| m["params"]["client_proof"] == want.as_str());
            (hello + &open, proved)
        });
        let HostKind::Remote { addr, token } = addr_for(&addr).kind else {
            panic!("not a remote host");
        };
        // The fake host hangs up after the handshake: the session fails.
        let _ = crate::client::HostClient::connect(
            &addr,
            token.as_deref(),
            crate::client::FramePath::Inline,
        );
        server.join().unwrap()
    }

    /// A project naming the user's host at another address must not get
    /// the engine to use the user's token for it; and the token itself never
    /// crosses the wire anywhere (PRD A81).
    #[test]
    fn a_project_address_never_receives_a_token_stored_for_another() {
        let mut tokens = HostTokens::default();
        tokens.set("lan:studio", "192.168.1.20:7420", "s3cret-studio-token");
        let (seen, proved) = handshake_seen_at("s3cret-studio-token", |addr| {
            spec("lan:studio", addr, &tokens)
        });
        assert!(seen.contains("session.hello"), "{seen}");
        assert!(!proved, "{seen}");
        assert!(!seen.contains("s3cret-studio-token"), "{seen}");
        // At the address it was entered for, the engine proves the token.
        let (seen, proved) = handshake_seen_at("s3cret-studio-token", |addr| {
            let mut tokens = HostTokens::default();
            tokens.set("lan:studio", addr, "s3cret-studio-token");
            spec("lan:studio", addr, &tokens)
        });
        assert!(proved, "{seen}");
        assert!(!seen.contains("s3cret-studio-token"), "{seen}");
    }

    #[test]
    fn tokens_bind_to_their_address() {
        let mut t = HostTokens::default();
        t.set("lan:studio", "Studio.Local:7420", "abc");
        assert_eq!(t.binding("lan:studio", "studio.local:7420"), Binding::Match);
        assert_eq!(t.token_for("lan:studio", "STUDIO.local:7420"), Some("abc"));
        assert_eq!(
            t.binding("lan:studio", "studio.local:7421"),
            Binding::Other("Studio.Local:7420".into())
        );
        assert_eq!(t.token_for("lan:studio", "evil.example:7420"), None);
        assert_eq!(t.binding("lan:other", "studio.local:7420"), Binding::None);
        assert!(same_addr("[::1]:80", "[::1]:80"));
        assert!(!same_addr("nohost", "nohost"));
        // An entry from before addresses were stored: withheld everywhere.
        let old =
            HostTokens::from_str("format = 1\n[[host]]\nname = \"lan:studio\"\ntoken = \"abc\"\n")
                .unwrap();
        assert_eq!(
            old.binding("lan:studio", "studio.local:7420"),
            Binding::NoAddress
        );
        assert_eq!(old.token_for("lan:studio", "studio.local:7420"), None);
        assert_eq!(old.get("lan:studio"), Some("abc"));
    }

    #[test]
    fn projects_may_tighten_but_loosening_needs_approval() {
        let dir = Path::new("/shows/opening.lasair");
        let mut approvals = Approvals::default();
        // Tightening applies without asking.
        assert!(approvals.allows(Some(dir), &AiSettings::default()));
        assert!(approvals.allows(None, &AiSettings::default()));
        for loose in [
            AiSettings {
                sovereign: false,
                ..AiSettings::default()
            },
            AiSettings {
                spend_cap_usd: 1.0,
                ..AiSettings::default()
            },
            AiSettings {
                hosts: hosts(&[("lan:studio", "192.168.1.20:7420")]),
                ..AiSettings::default()
            },
        ] {
            assert!(!is_safe(&loose));
            assert!(!approvals.allows(Some(dir), &loose));
            let safe = safe_settings(&loose);
            assert!(is_safe(&safe));
        }
        // Hosts on this machine send nothing away: they need no approval
        // and stay while the rest is held.
        let local = AiSettings {
            hosts: hosts(&[("lan:a", "127.0.0.1:7421"), ("lan:b", "LocalHost:7422")]),
            ..AiSettings::default()
        };
        assert!(is_safe(&local));
        let mut mixed = local.clone();
        mixed
            .hosts
            .insert("lan:c".into(), "127.0.0.1.example.net:7420".into());
        assert!(!is_safe(&mixed));
        assert_eq!(safe_settings(&mixed), local);
        assert!(on_this_machine("[::1]:7420") && !on_this_machine("10.0.0.2:7420"));
        // With no window: the project's own settings only when approved in
        // the app for that folder, or trusted on the command line.
        let none = Approvals::default();
        assert_eq!(headless_settings(&mixed, dir, &none, false), (local, true));
        assert_eq!(
            headless_settings(&mixed, dir, &none, true),
            (mixed.clone(), false)
        );
        let mut ok = Approvals::default();
        ok.approve(dir, &mixed);
        assert_eq!(
            headless_settings(&mixed, dir, &ok, false),
            (mixed.clone(), false)
        );
        // Approval is for that content in that folder.
        let ai = AiSettings {
            sovereign: false,
            spend_cap_usd: 2.0,
            hosts: hosts(&[("cloud:runpod", "pod.example.net:7420")]),
            ..AiSettings::default()
        };
        approvals.approve(dir, &ai);
        assert!(approvals.allows(Some(dir), &ai));
        assert!(!approvals.allows(Some(Path::new("/elsewhere.lasair")), &ai));
        assert!(!approvals.allows(None, &ai));
        // Changed content asks again: another address, cap or Sovereign.
        let mut moved = ai.clone();
        moved
            .hosts
            .insert("cloud:runpod".into(), "evil.example:7420".into());
        assert!(!approvals.allows(Some(dir), &moved));
        let mut cap = ai.clone();
        cap.spend_cap_usd = 2.01;
        assert!(!approvals.allows(Some(dir), &cap));
        // Remembered through the per-user file.
        let tmp = std::env::temp_dir().join(format!("lsr-ai-approvals-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&tmp);
        let path = tmp.join("ai-approvals.toml");
        assert_eq!(Approvals::load(&path).unwrap(), Approvals::default());
        approvals.save(&path).unwrap();
        let back = Approvals::load(&path).unwrap();
        assert_eq!(back, approvals);
        assert!(back.allows(Some(dir), &ai));
        std::fs::remove_dir_all(&tmp).unwrap();
    }

    #[test]
    fn tokens_round_trip_through_a_private_file() {
        let dir = std::env::temp_dir().join(format!("lsr-ai-hosts-{}", std::process::id()));
        let _ = std::fs::remove_dir_all(&dir);
        let path = dir.join("hosts.toml");
        assert_eq!(HostTokens::load(&path).unwrap(), HostTokens::default());
        let mut t = HostTokens::default();
        t.set("lan:studio", "192.168.1.20:7420", "abc");
        t.set("cloud:runpod", "pod.example.net:7420", "def");
        t.save(&path).unwrap();
        let text = std::fs::read_to_string(&path).unwrap();
        assert!(
            text.find("cloud:runpod").unwrap() < text.find("lan:studio").unwrap(),
            "{text}"
        );
        assert_eq!(HostTokens::load(&path).unwrap(), t);
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt;
            let mode = std::fs::metadata(&path).unwrap().permissions().mode();
            assert_eq!(mode & 0o777, 0o600);
        }
        assert!(text.contains("addr = \"192.168.1.20:7420\""), "{text}");
        t.set("lan:studio", "192.168.1.20:7420", "");
        assert_eq!(t.get("lan:studio"), None);
        assert!(HostTokens::from_str("format = 1\n[[host]]\nname = \"a\"\nkey = 1\n").is_err());
        std::fs::remove_dir_all(&dir).unwrap();
    }
}
