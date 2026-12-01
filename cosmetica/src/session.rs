//! Cosmetica sign-in: the opt-in login state machine, the JWT and live updates.
//!
//! Spec `SPEC-protocol.md` §2.2 (login) and §8 (the Africa websocket); Java
//! `impl/CosmeticaSession.java:428-676`. [`crate::auth`] does the handshake itself, [`crate::live`]
//! the websocket; this module owns the state around them:
//!
//! * [`offer`] is the per-frame entry point a mixin helper calls on the game thread with the
//!   engine's session (`sunrise_client::auth::current`) and records it only when it changed.
//!   The Minecraft access token lives here, in memory, and is used for exactly one request:
//!   `POST sessionserver.mojang.com/session/minecraft/join` (`auth::login`). It is never logged,
//!   persisted or sent anywhere else.
//! * [`login`] runs on a worker thread (`auth::login` is blocking) and posts the results back
//!   through [`EVENTS`]; [`pump`] applies them on the client thread in `client_tick_post`. No
//!   store lock is ever held across network I/O.
//! * Sign-in is opt-in: nothing happens until `/cosmetica login`, which also persists
//!   `auto_login` so a later start restores the stored Cosmetica JWT (the Java keeps its JWT in
//!   `.cosmetica/cosmetica/.s/.sessions`, `SPEC-features.md` §2.4, so we mirror that with
//!   `<config>/cosmetica/session.json`, mode 0600).
//! * `POST /auth/session` and `GET /users` follow a successful login (`CosmeticaSession.java:489-523`).
//!   `PUT /players` — the Java's skin-texture packet — is **skipped**: it needs the game's signed
//!   `textures` property, which the engine keeps private to `sunrise_client::auth`; other players'
//!   cosmetics are anonymous `GET /players/{id}` lookups and work without it. Own cosmetics come
//!   from `GET /users` through the same anonymous path once the JWT is stored.
//! * A `401` from any later call clears the JWT ([`on_api_error`]) and says so in chat.

#![allow(dead_code)] // The command surface is used from settings.rs and the mixin from the game side.

use crate::api::{Api, ApiError, DEFAULT_BASE};
use crate::auth::{self, LoginInput};
use crate::live::{LiveClient, LiveConfig, LiveEvent};
use crate::store::{parse_uuid, store, uuid_dashed};
use mod_api::{ClientHost, Text};
use std::io::Write as _;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{Receiver, TryRecvError};
use std::sync::Mutex;
use std::time::Duration;

/// `clientName` handed to the auth server (`SPEC-protocol.md` §2.2): the embedding mod picks it.
const CLIENT_NAME: &str = "sunrise-cosmetica";
/// `getModVersion()`'s documented `"Mod-Id Version"` shape (`SPEC-protocol.md` §8.1).
const MOD_VERSION: &str = "cosmetica 0.1.0";
/// `Minecraft.getInstance().getLaunchedVersion()` (`CosmeticaSession.java:154`).
const MINECRAFT_VERSION: &str = "26.3";
/// `getModLoader()` (`CosmeticaSession.java:156`).
const MODLOADER: &str = "sunrise";
/// The stored JWT, beside `settings.json` under `<config>/cosmetica/`.
const SESSION_FILE: &str = "session.json";

// ---------------------------------------------------------------------------------------------
// The engine's session, handed over by the mixin helper
// ---------------------------------------------------------------------------------------------

/// The signed-in Minecraft account as the engine sees it. No `Debug`: it holds the access token.
struct GameSession {
    uuid: u128,
    name: String,
    token: String,
}

static GAME: Mutex<Option<GameSession>> = Mutex::new(None);

/// Record the engine's session; `true` when this call changed it.
///
/// Called from the game thread by `src/mixins/session_offer.rs` at the start of every frame
/// (`Game::client_tick_steps`). The comparison allocates nothing and copies only on a change, so
/// the per-frame cost is one lock and two string compares.
pub fn offer(uuid: u128, name: &str, token: &str) -> bool {
    if token.is_empty() || name.is_empty() {
        return false;
    }
    let mut game = match GAME.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    if let Some(cur) = game.as_ref() {
        if cur.uuid == uuid && cur.name == name && cur.token == token {
            return false;
        }
    }
    *game = Some(GameSession { uuid, name: name.to_owned(), token: token.to_owned() });
    true
}

/// A copy of the engine's session for the login worker (the only place the token leaves memory,
/// and only in this process).
fn game_session() -> Option<(u128, String, String)> {
    let game = match GAME.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    game.as_ref().map(|g| (g.uuid, g.name.clone(), g.token.clone()))
}

/// This window's Minecraft name and uuid (never the token).
pub fn local_identity() -> Option<(u128, String)> {
    let game = match GAME.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    game.as_ref().map(|g| (g.uuid, g.name.clone()))
}

fn game_uuid() -> Option<u128> {
    let game = match GAME.lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    };
    game.as_ref().map(|g| g.uuid)
}

// ---------------------------------------------------------------------------------------------
// Events from the worker threads
// ---------------------------------------------------------------------------------------------

/// What a worker reports to the client thread.
enum Event {
    /// The handshake succeeded. The JWT stays in this process's memory.
    Done {
        uuid: u128,
        jwt: String,
        /// `user.username` from `GET /users`, when it answered.
        account: Option<String>,
        /// A non-fatal problem with a follow-up call, for one chat line.
        note: Option<String>,
    },
    Failed(String),
    /// A later call answered `401`: the stored JWT is gone.
    Expired,
}

static EVENTS: Mutex<Vec<Event>> = Mutex::new(Vec::new());
static LOGGING_IN: AtomicBool = AtomicBool::new(false);
static CONNECTED_ONCE: AtomicBool = AtomicBool::new(false);
static RESTORED: AtomicBool = AtomicBool::new(false);

fn queue(event: Event) {
    match EVENTS.lock() {
        Ok(mut q) => q.push(event),
        Err(poisoned) => poisoned.into_inner().push(event),
    }
}

/// Called from the store's worker threads when an API call failed: `401` means the JWT is no
/// longer good, so it is dropped and the client thread says so (`SPEC-protocol.md` §2.4,
/// `ERROR_401`).
pub fn on_api_error(error: &ApiError) {
    if !error.is_unauthorized() {
        return;
    }
    let was_signed_in = {
        let mut st = store();
        st.jwt.take().is_some()
    };
    if was_signed_in {
        queue(Event::Expired);
    }
}

// ---------------------------------------------------------------------------------------------
// Live updates
// ---------------------------------------------------------------------------------------------

static LIVE: Mutex<Option<LiveClient>> = Mutex::new(None);
static LIVE_EVENTS: Mutex<Option<Receiver<LiveEvent>>> = Mutex::new(None);
/// The Cosmetica account name from `GET /users`, for `/cosmetica account`.
static ACCOUNT: Mutex<Option<String>> = Mutex::new(None);

fn set_account(name: Option<String>) {
    match ACCOUNT.lock() {
        Ok(mut a) => *a = name,
        Err(poisoned) => *poisoned.into_inner() = name,
    }
}

fn account_name() -> Option<String> {
    match ACCOUNT.lock() {
        Ok(a) => a.clone(),
        Err(poisoned) => poisoned.into_inner().clone(),
    }
}

fn stop_live() {
    if let Ok(mut live) = LIVE.lock()
        && let Some(client) = live.as_mut()
    {
        // The worker is not joined: the game thread never waits on a hung socket
        // (`crate::live`'s contract).
        client.request_stop();
    }
    if let Ok(mut events) = LIVE_EVENTS.lock() {
        *events = None;
    }
    if let Ok(mut live) = LIVE.lock() {
        *live = None;
    }
}

/// Connect the Africa websocket for `jwt` and subscribe to our own player's updates
/// (`CosmeticaSession.java:127-305`).
fn start_live(jwt: &str) {
    stop_live();
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(10))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(10))
        .build();
    let config = LiveConfig {
        api_base: DEFAULT_BASE.to_owned(),
        jwt: jwt.to_owned(),
        client: CLIENT_NAME.to_owned(),
        minecraft_version: MINECRAFT_VERSION.to_owned(),
        mod_version: MOD_VERSION.to_owned(),
        modloader: MODLOADER.to_owned(),
    };
    match LiveClient::start(agent, config) {
        Ok((client, events)) => {
            if let Some(uuid) = game_uuid() {
                let dashed = uuid_dashed(uuid);
                client.subscribe(format!("player {dashed}"));
                client.subscribe(format!("outfit {dashed}"));
            }
            if let Ok(mut slot) = LIVE_EVENTS.lock() {
                *slot = Some(events);
            }
            if let Ok(mut slot) = LIVE.lock() {
                *slot = Some(client);
            }
        }
        Err(e) => eprintln!("cosmetica: live updates could not start: {e}"),
    }
}

// ---------------------------------------------------------------------------------------------
// The stored JWT
// ---------------------------------------------------------------------------------------------

/// What `session.json` holds. The Minecraft access token is never part of it.
struct Persisted {
    uuid: u128,
    jwt: String,
}

impl Persisted {
    /// Tolerant parse: a missing or malformed file is simply "signed out".
    fn parse(text: &str) -> Option<Self> {
        let value: serde_json::Value = serde_json::from_str(text).ok()?;
        let uuid = value.get("uuid").and_then(|v| v.as_str()).and_then(parse_uuid)?;
        let jwt = value.get("jwt").and_then(|v| v.as_str()).filter(|j| !j.is_empty())?;
        Some(Self { uuid, jwt: jwt.to_owned() })
    }

    fn to_json(&self) -> Vec<u8> {
        let body = serde_json::json!({
            "uuid": format!("{:032x}", self.uuid),
            "jwt": self.jwt,
        });
        serde_json::to_vec_pretty(&body).unwrap_or_default()
    }
}

fn session_path(dir: &Path) -> PathBuf {
    dir.join(SESSION_FILE)
}

/// Write `bytes` so only the owner can read them: `0600` on the temporary file before the
/// rename, so the JWT is never readable by another user even for an instant.
fn write_private(path: &Path, bytes: &[u8]) -> std::io::Result<()> {
    if let Some(parent) = path.parent() {
        std::fs::create_dir_all(parent)?;
    }
    let tmp = path.with_extension("part");
    {
        let mut options = std::fs::OpenOptions::new();
        options.write(true).create(true).truncate(true);
        #[cfg(unix)]
        {
            use std::os::unix::fs::OpenOptionsExt as _;
            options.mode(0o600);
        }
        let mut file = options.open(&tmp)?;
        file.write_all(bytes)?;
    }
    #[cfg(unix)]
    {
        use std::os::unix::fs::PermissionsExt as _;
        let _ = std::fs::set_permissions(&tmp, std::fs::Permissions::from_mode(0o600));
    }
    std::fs::rename(&tmp, path)
}

fn persist(dir: &Path, uuid: u128, jwt: &str) {
    let stored = Persisted { uuid, jwt: jwt.to_owned() };
    if let Err(e) = write_private(&session_path(dir), &stored.to_json()) {
        eprintln!("cosmetica: could not store the session: {e}");
    }
}

fn forget(dir: &Path) {
    match std::fs::remove_file(session_path(dir)) {
        Ok(()) => {}
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => eprintln!("cosmetica: could not remove the stored session: {e}"),
    }
}

/// `<config>/cosmetica`, once `client_tick_post` has filled the cache dir.
fn config_dir() -> Option<PathBuf> {
    store().cache_dir.as_ref().and_then(|c| c.parent().map(Path::to_path_buf))
}

// ---------------------------------------------------------------------------------------------
// Commands and per-frame pump
// ---------------------------------------------------------------------------------------------

fn say(host: &mut dyn ClientHost, msg: impl AsRef<str>) {
    let _ = host.chat_line(Text::literal(format!("[Cosmetica] {}", msg.as_ref())));
}

/// `/cosmetica login`: opt in, then run the handshake on a worker thread.
pub fn login(host: &mut dyn ClientHost) {
    let Some((uuid, name, token)) = game_session() else {
        say(host, "no Minecraft session yet — start the game from the launcher");
        return;
    };
    if store().jwt.is_some() {
        say(host, "already signed in; /cosmetica logout first");
        return;
    }
    if LOGGING_IN.swap(true, Ordering::Relaxed) {
        say(host, "a sign-in is already running");
        return;
    }
    // The user asked for it: remember that across restarts (`auto_login`, default off).
    if let Some(dir) = config_dir() {
        crate::settings::save_auto_login(&dir, true);
    }
    say(host, format!("signing in {name} to Cosmetica…"));
    let spawned = std::thread::Builder::new()
        .name("cosmetica-login".into())
        .spawn(move || run_login(uuid, name, token));
    if let Err(e) = spawned {
        LOGGING_IN.store(false, Ordering::Relaxed);
        say(host, format!("could not start the sign-in thread: {e}"));
    }
}

/// `/cosmetica logout`: drop the JWT, the socket and the stored session.
pub fn logout(host: &mut dyn ClientHost) {
    stop_live();
    store().jwt = None;
    store().invalidate_all();
    set_account(None);
    if let Some(dir) = config_dir() {
        crate::settings::save_auto_login(&dir, false);
        forget(&dir);
    }
    say(host, "signed out of Cosmetica");
}

/// `/cosmetica account`: what we know about the session, without ever showing a token.
pub fn describe() -> Vec<String> {
    let mut lines = Vec::new();
    match game_session() {
        Some((uuid, name, _)) => lines.push(format!(
            "Minecraft: {name} ({})",
            uuid_dashed(uuid)
        )),
        None => lines.push("Minecraft: no session read yet".to_owned()),
    }
    let signed_in = store().jwt.is_some();
    let live = LIVE_EVENTS.lock().map(|e| e.is_some()).unwrap_or(false);
    match (signed_in, account_name()) {
        (true, Some(account)) => lines.push(format!("Cosmetica: signed in as {account}")),
        (true, None) => lines.push("Cosmetica: signed in".to_owned()),
        (false, _) => lines.push("Cosmetica: signed out".to_owned()),
    }
    lines.push(format!(
        "live updates: {}, auto login: {}",
        if live { "on" } else { "off" },
        if store().settings.auto_login { "on" } else { "off" }
    ));
    lines
}

/// One page of the login handshake, on its own thread. `auth::login` is blocking; the store lock
/// is never taken here, and the token only appears in the Mojang join request.
fn run_login(uuid: u128, name: String, token: String) {
    let agent = ureq::AgentBuilder::new()
        .timeout_connect(Duration::from_secs(20))
        .timeout_read(Duration::from_secs(20))
        .timeout_write(Duration::from_secs(20))
        .build();
    let input = LoginInput {
        access_token: token,
        uuid: uuid_dashed(uuid),
        username: name,
        // There is no cloud-settings screen in this port yet, so the account keeps its own
        // settings (`useCloudSettings`, `CosmeticaSession.java:640`).
        use_cloud_settings: false,
        modpack_id: None,
    };
    let output = match auth::login(&agent, DEFAULT_BASE, &input) {
        Ok(output) => output,
        Err(e) => {
            queue(Event::Failed(e.to_string()));
            LOGGING_IN.store(false, Ordering::Relaxed);
            return;
        }
    };
    // Authenticated follow-ups (`CosmeticaSession.java:489-523`). `PUT /players` is skipped: it
    // carries the game's signed texture property, which the engine does not expose to mods, and
    // nothing else needs it.
    let api = Api::with_base_and_jwt(DEFAULT_BASE, output.jwt.clone());
    let mut note = None;
    if let Err(e) = api.session_options(false, None) {
        if e.is_unauthorized() {
            queue(Event::Failed("the auth server rejected the new session (HTTP 401)".to_owned()));
            LOGGING_IN.store(false, Ordering::Relaxed);
            return;
        }
        note = Some(format!("session options: {e}"));
    }
    let account = match api.self_user() {
        Ok(user) => user.username,
        Err(e) if e.is_unauthorized() => {
            queue(Event::Failed("the auth server rejected the new session (HTTP 401)".to_owned()));
            LOGGING_IN.store(false, Ordering::Relaxed);
            return;
        }
        Err(e) => {
            if note.is_none() {
                note = Some(format!("account: {e}"));
            }
            None
        }
    };
    queue(Event::Done { uuid, jwt: output.jwt, account, note });
    LOGGING_IN.store(false, Ordering::Relaxed);
}

/// Restore the stored JWT on the first tick after the config folder is known, but only when the
/// user opted in with `auto_login`. The JWT is reused as-is; a dead one is dropped by
/// [`on_api_error`] on the first `401`.
pub fn restore(host: &mut dyn ClientHost) {
    if RESTORED.swap(true, Ordering::Relaxed) {
        return;
    }
    if !store().settings.auto_login {
        return;
    }
    let Some(dir) = config_dir() else { return };
    let Ok(text) = std::fs::read_to_string(session_path(&dir)) else { return };
    let Some(stored) = Persisted::parse(&text) else {
        // A file we cannot read is not a session; drop it so it cannot confuse a later start.
        forget(&dir);
        return;
    };
    if game_uuid().is_some_and(|u| u != stored.uuid) {
        say(host, "the stored Cosmetica session belongs to another account; run /cosmetica login");
        return;
    }
    {
        let mut st = store();
        st.jwt = Some(stored.jwt.clone());
        st.invalidate_all();
        if let Some(uuid) = st.local_uuid {
            st.invalidate_player(uuid);
        }
    }
    start_live(&stored.jwt);
    say(host, "restored the Cosmetica session");
}

/// Apply worker and websocket events on the client thread: this is the only place that touches
/// the store for sign-in state, so nothing runs under the lock across I/O.
pub fn pump(host: &mut dyn ClientHost) {
    let events = match EVENTS.lock() {
        Ok(mut q) => std::mem::take(&mut *q),
        Err(poisoned) => std::mem::take(&mut *poisoned.into_inner()),
    };
    for event in events {
        match event {
            Event::Done { uuid, jwt, account, note } => {
                let dir = config_dir();
                {
                    let mut st = store();
                    st.jwt = Some(jwt.clone());
                    // Own cosmetics come from `GET /users`: refetch everyone, and the local player
                    // first (`SelfCosmeticManager` in the Java).
                    st.invalidate_all();
                    if let Some(uuid) = st.local_uuid {
                        st.invalidate_player(uuid);
                    }
                }
                if let Some(dir) = dir {
                    persist(&dir, uuid, &jwt);
                }
                set_account(account.clone());
                start_live(&jwt);
                let who = account.unwrap_or_else(|| "your account".to_owned());
                say(host, format!("signed in as {who}; cosmetics will refresh"));
                if let Some(note) = note {
                    say(host, format!("(minor) {note}"));
                }
            }
            Event::Failed(reason) => say(host, format!("sign-in failed: {reason}")),
            Event::Expired => {
                stop_live();
                say(host, "the Cosmetica session expired (HTTP 401); run /cosmetica login again");
            }
        }
    }

    for event in drain_live() {
        match event {
            LiveEvent::Connected => {
                if !CONNECTED_ONCE.swap(true, Ordering::Relaxed) {
                    say(host, "live updates connected");
                }
            }
            LiveEvent::PlayerChanged(subject) => {
                // `"player <uuid|username>"` (`api/CosmeticaAPI.java:333-335`): an offline-mode
                // player is named, everyone else is a uuid.
                let mut st = store();
                let uuid = parse_uuid(&subject).or_else(|| {
                    st.players
                        .iter()
                        .find(|(_, p)| p.name.eq_ignore_ascii_case(&subject))
                        .map(|(uuid, _)| *uuid)
                });
                match uuid {
                    Some(uuid) => st.invalidate_player(uuid),
                    None => st.invalidate_all(),
                }
            }
            // An outfit is shared by every player wearing it, so reload them all.
            LiveEvent::OutfitChanged(_) => store().invalidate_all(),
            LiveEvent::Event(_) | LiveEvent::AfricaInfo { .. } => {}
            LiveEvent::Failed { reason, retry_in } => {
                if reason.contains("error code 401") {
                    // `GET /africa` answered 401: the JWT is dead, so stop retrying it.
                    stop_live();
                    if store().jwt.take().is_some() {
                        say(host, "the Cosmetica session expired (HTTP 401); run /cosmetica login again");
                    }
                } else {
                    eprintln!(
                        "cosmetica: live updates: {reason}; retrying in {}s",
                        retry_in.as_secs()
                    );
                }
            }
            LiveEvent::Disconnected { reason, retry_in } => {
                eprintln!("cosmetica: live updates dropped: {reason}; retrying in {}s", retry_in.as_secs());
            }
            LiveEvent::Stopped => {}
        }
    }
}

/// Take what the websocket worker has reported since the last tick.
fn drain_live() -> Vec<LiveEvent> {
    let Ok(mut slot) = LIVE_EVENTS.lock() else { return Vec::new() };
    let Some(rx) = slot.as_mut() else { return Vec::new() };
    let mut out = Vec::new();
    loop {
        match rx.try_recv() {
            Ok(event) => out.push(event),
            Err(TryRecvError::Empty) => break,
            Err(TryRecvError::Disconnected) => {
                *slot = None;
                break;
            }
        }
    }
    out
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    /// `offer` keeps one process-wide session: serialise the tests that use it.
    static OFFER_TESTS: std::sync::Mutex<()> = std::sync::Mutex::new(());

    #[test]
    fn offer_reports_only_changes() {
        let _serial = OFFER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        offer(0xdead, "reset", "reset");
        assert!(offer(1, "Notch", "token-a"));
        assert!(!offer(1, "Notch", "token-a"));
        assert!(!offer(1, "Notch", "token-a"));
        assert!(offer(2, "Notch", "token-a"));
        assert!(offer(2, "jeb_", "token-a"));
        assert!(offer(2, "jeb_", "token-b"));
        assert!(!offer(2, "jeb_", "token-b"));
        // Empty values are never a session (the engine has not read one yet).
        assert!(!offer(3, "", "token"));
        assert!(!offer(3, "Notch", ""));
    }

    #[test]
    fn game_session_is_returned_verbatim() {
        let _serial = OFFER_TESTS.lock().unwrap_or_else(|p| p.into_inner());
        assert!(offer(42, "Player", "secret-token"));
        let (uuid, name, token) = game_session().expect("session");
        assert_eq!(uuid, 42);
        assert_eq!(name, "Player");
        assert_eq!(token, "secret-token");
    }

    #[test]
    fn persisted_session_round_trip() {
        let stored = Persisted { uuid: 0x0123_4567_89ab_cdef_0123_4567_89ab_cdef, jwt: "a.b.c".into() };
        let parsed = Persisted::parse(&String::from_utf8(stored.to_json()).expect("utf8")).expect("parse");
        assert_eq!(parsed.uuid, stored.uuid);
        assert_eq!(parsed.jwt, "a.b.c");
    }

    #[test]
    fn persisted_session_is_tolerant() {
        assert!(Persisted::parse("").is_none());
        assert!(Persisted::parse("not json").is_none());
        assert!(Persisted::parse("{}").is_none());
        assert!(Persisted::parse(r#"{"uuid":"zzzz"}"#).is_none());
        // A JWT that is not a string, or empty, is not a session.
        assert!(
            Persisted::parse(r#"{"uuid":"069a79f444e94726a5befca90e38aaf5","jwt":7}"#).is_none()
        );
        assert!(Persisted::parse(r#"{"uuid":"069a79f444e94726a5befca90e38aaf5","jwt":""}"#).is_none());
        // A dashed uuid is accepted, like everywhere else in the mod.
        assert!(
            Persisted::parse(
                r#"{"uuid":"069a79f4-44e9-4726-a5be-fca90e38aaf5","jwt":"a.b.c"}"#
            )
            .is_some()
        );
    }

    #[test]
    fn private_write_is_owner_only_and_atomic() {
        let dir = std::env::temp_dir().join(format!("cosmetica-session-test-{}", std::process::id()));
        let path = dir.join(SESSION_FILE);
        write_private(&path, br#"{"jwt":"x"}"#).expect("write");
        assert_eq!(std::fs::read(&path).expect("read"), br#"{"jwt":"x"}"#);
        assert!(!path.with_extension("part").exists(), "the temporary file is renamed away");
        #[cfg(unix)]
        {
            use std::os::unix::fs::PermissionsExt as _;
            let mode = std::fs::metadata(&path).expect("metadata").permissions().mode();
            assert_eq!(mode & 0o777, 0o600, "mode {mode:o}");
        }
        // Left in place: removing files goes through `gio trash` in this repository, and the
        // system temp dir reclaims it.
    }
}
