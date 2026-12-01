//! Cosmetica "Africa" websocket (spec `SPEC-protocol.md` §8, Java
//! `impl/CosmeticaSession.java:127-305` and `util/Websocket.java`).
//!
//! ## Protocol (confirmed against the Java unless marked otherwise)
//!
//! * `GET {api_base}/africa` with `Authorization: Bearer <jwt>` ->
//!   `{url, token, name, message}` (`CosmeticaSession.java:129,183-187`). `424` means "Africa
//!   servers are full or offline", `412` "unable to create session" (spec §1.3/§8.3; the Java's
//!   message for `424` is at `:183-186`).
//! * Open a websocket to `url` (wss) and immediately send
//!   `{"event":"auth","data":{uuid,token,client,minecraft,mod-version,modloader}}` (`:149-157`).
//! * Then (re)send one `{"event":"subscribe","data":{"subscriptions":[ids…]}}` if any subscription
//!   exists (`:160-172`).
//! * Incoming: `{"event":"ping","data":{"id":X}}` -> reply `{"event":"pong","data":{"id":X}}`
//!   (`:232-236`); `{"event":"event","data":"<eventId>"}` -> fire the listeners for that id
//!   (`:237-246`); anything else is ignored.
//! * Event ids are `"<type> <subject>"`: `player <uuid|username>`, `outfit <uuid>`
//!   (`api/CosmeticaAPI.java:333-335`).
//! * Keepalive: a **websocket-level** ping frame every 30 s (`:353-361`, payload `"keep-alive"`
//!   per `util/Websocket.java:109`).
//! * Reconnect: one attempt is scheduled at a time. Delay = the running counter, which starts at 0
//!   and then goes 2, 4, 8, 16, 30, then doubles from 30 up to the 300 s cap (`:266-305`); it is
//!   reset to 0 when a connection is established (`:210-212`).
//!
//! ## Threading
//!
//! [`LiveClient`] owns one thread that connects, keeps the socket alive, reconnects with the same
//! backoff and pushes [`LiveEvent`]s into an `mpsc` channel. The game thread calls
//! [`LiveClient::subscribe`] / [`LiveClient::unsubscribe`], which are just channel sends; the socket
//! itself is only ever touched by the worker thread.
//!
//! ## Read timeouts
//!
//! tungstenite is driven with a 500 ms socket read timeout so the worker can service commands and
//! the 30 s ping while blocked. That is safe for stream state: both layers keep partial data across
//! calls (tungstenite's `FrameCodec` retains `in_buffer` + the parsed header and only consumes a
//! frame once complete; rustls retains partially received records in its deframer), so a
//! `WouldBlock` in the middle of a frame resumes instead of corrupting the stream.

use std::collections::BTreeSet;
use std::net::{TcpStream, ToSocketAddrs};
use std::sync::Arc;
use std::sync::atomic::{AtomicBool, Ordering};
use std::sync::mpsc::{self, Receiver, Sender, TryRecvError};
use std::thread::{self, JoinHandle};
use std::time::{Duration, Instant};

use serde_json::Value;
use tungstenite::stream::MaybeTlsStream;
use tungstenite::{Message, WebSocket};

use crate::auth::jwt_subject;

const CONNECT_TIMEOUT: Duration = Duration::from_secs(10);
const HANDSHAKE_TIMEOUT: Duration = Duration::from_secs(15);
const WRITE_TIMEOUT: Duration = Duration::from_secs(10);
/// Max time a read blocks before the worker services commands and the keepalive.
const POLL_TIMEOUT: Duration = Duration::from_millis(500);
const PING_INTERVAL: Duration = Duration::from_secs(30);
const PING_PAYLOAD: &[u8] = b"keep-alive";
/// Shortest backoff sleep slice, so `shutdown` is noticed quickly.
const SERVICE_SLICE: Duration = Duration::from_millis(100);

type Ws = WebSocket<MaybeTlsStream<TcpStream>>;

// ---------------------------------------------------------------------------------------------
// Events
// ---------------------------------------------------------------------------------------------

/// What the worker reports to the game.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum LiveEvent {
    /// `GET /africa` succeeded. The Java only logs `name`/`message`
    /// (`CosmeticaSession.java:131-132`); drop this variant if you have nowhere to log.
    AfricaInfo {
        name: Option<String>,
        message: Option<String>,
    },
    /// Socket open, `auth` sent and subscriptions replayed.
    Connected,
    /// The `"player <subject>"` event fired: refetch that player (uuid, or offline username).
    PlayerChanged(String),
    /// The `"outfit <id>"` event fired: reload that outfit.
    OutfitChanged(String),
    /// Any other `"<type> <subject>"` event id, unparsed.
    Event(String),
    /// Not connected, and not going to be until the retry. `retry_in` is the scheduled delay.
    Failed { reason: String, retry_in: Duration },
    /// Was connected, connection dropped, reconnect scheduled.
    Disconnected { reason: String, retry_in: Duration },
    /// The worker exited (shutdown or an unrecoverable channel close).
    Stopped,
}

// ---------------------------------------------------------------------------------------------
// Configuration
// ---------------------------------------------------------------------------------------------

/// Everything the Java pulls from the game around the handshake.
#[derive(Debug, Clone)]
pub struct LiveConfig {
    /// `https://api.cloaks.gg` (`CosmeticaSession.java:310`).
    pub api_base: String,
    /// The Cosmetica JWT; must carry `sub` (the account uuid) — that is where the Java gets the
    /// uuid it authenticates with (`:439-445`, `:150`).
    pub jwt: String,
    /// `clientName` — arbitrary, chosen by the embedding mod (`SPEC-protocol.md` §2.2).
    pub client: String,
    /// `Minecraft.getInstance().getLaunchedVersion()` (`:154`).
    pub minecraft_version: String,
    /// `getModVersion()` — documented format `"Mod-Id Version"` (`:155`, spec §8.1).
    pub mod_version: String,
    /// `getModLoader()` (`:156`).
    pub modloader: String,
}

impl LiveConfig {
    /// Convenience constructor; version/loader fields start empty and can be filled in by the
    /// integrator.
    pub fn new(
        api_base: impl Into<String>,
        jwt: impl Into<String>,
        client: impl Into<String>,
    ) -> Self {
        LiveConfig {
            api_base: api_base.into(),
            jwt: jwt.into(),
            client: client.into(),
            minecraft_version: String::new(),
            mod_version: String::new(),
            modloader: String::new(),
        }
    }
}

/// `GET /africa` payload (`CosmeticaSession.java:129`; `name`/`message` are logged by the Java and
/// may be `null`).
#[derive(Debug, Clone, PartialEq, Eq, serde::Deserialize)]
pub struct AfricaSession {
    pub url: String,
    pub token: String,
    #[serde(default)]
    pub name: Option<String>,
    #[serde(default)]
    pub message: Option<String>,
}

// ---------------------------------------------------------------------------------------------
// Pure protocol helpers (unit-tested)
// ---------------------------------------------------------------------------------------------

/// `{"event":"auth","data":{…}}` (`CosmeticaSession.java:149-157`).
///
/// Built as a string rather than through [`serde_json::Value`] so the bytes — key order included —
/// match the Java's Gson output (`mod-version` is hyphenated, `modloader` is not).
pub fn auth_message(cfg: &LiveConfig, uuid: &str, token: &str) -> String {
    format!(
        concat!(
            r#"{{"event":"auth","data":{{"uuid":{},"token":{},"client":{},"#,
            r#""minecraft":{},"mod-version":{},"modloader":{}}}}}"#
        ),
        quoted(uuid),
        quoted(token),
        quoted(&cfg.client),
        quoted(&cfg.minecraft_version),
        quoted(&cfg.mod_version),
        quoted(&cfg.modloader),
    )
}

/// `{"event":"subscribe"|"unsubscribe","data":{"subscriptions":[…]}}` (`:369-384`, `:386-407`).
pub fn subscription_message(event: &str, ids: &[String]) -> String {
    let ids: Vec<String> = ids.iter().map(|id| quoted(id)).collect();
    format!(
        r#"{{"event":{},"data":{{"subscriptions":[{}]}}}}"#,
        quoted(event),
        ids.join(",")
    )
}

/// A string as a JSON literal (quoted and escaped); infallible for `&str`.
fn quoted(value: &str) -> String {
    Value::String(value.to_owned()).to_string()
}

/// The pong replying to a protocol-level `ping`, echoing `data.id` verbatim
/// (`CosmeticaSession.java:232-236`). `None` if `text` is not a ping.
pub fn pong_for(text: &str) -> Option<String> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("event")?.as_str()? != "ping" {
        return None;
    }
    let id = value.get("data")?.get("id")?.clone();
    Some(format!(r#"{{"event":"pong","data":{{"id":{}}}}}"#, id))
}

/// Map an event id to a [`LiveEvent`] (format per `api/CosmeticaAPI.java:333-335`).
pub fn event_from_id(id: &str) -> LiveEvent {
    match id.split_once(' ') {
        Some(("player", subject)) if !subject.is_empty() => {
            LiveEvent::PlayerChanged(subject.to_owned())
        }
        Some(("outfit", subject)) if !subject.is_empty() => {
            LiveEvent::OutfitChanged(subject.to_owned())
        }
        _ => LiveEvent::Event(id.to_owned()),
    }
}

/// Decode an incoming `{"event":"event","data":"<id>"}` frame (`:237-246`).
pub fn event_from_message(text: &str) -> Option<LiveEvent> {
    let value: Value = serde_json::from_str(text).ok()?;
    if value.get("event")?.as_str()? != "event" {
        return None;
    }
    let id = value.get("data")?.as_str()?;
    Some(event_from_id(id))
}

/// Reconnect timing of `CosmeticaSession.reconnectSocket` (`:266-305`).
///
/// Returns `(delay_for_this_attempt, next_counter)`. The counter starts at 0 (immediate retry),
/// then 2, 4, 8, 16, 30 (capped), then doubles by 30 up to the 300 s cap.
pub fn next_reconnect(current: u32) -> (u32, u32) {
    let delay = current;
    let next = if current >= 30 {
        current.saturating_mul(2).min(300)
    } else if current == 0 {
        2
    } else {
        (current * 2).min(30)
    };
    (delay, next)
}

// ---------------------------------------------------------------------------------------------
// Client
// ---------------------------------------------------------------------------------------------

enum Command {
    Subscribe(String),
    Unsubscribe(String),
    Stop,
}

/// A running Africa connection. Dropping it asks the worker to stop; the worker is **not** joined
/// on drop, so a game thread never blocks on a hung connect. Call [`LiveClient::shutdown`] to wait
/// for the thread to exit.
pub struct LiveClient {
    commands: Sender<Command>,
    stop: Arc<AtomicBool>,
    worker: Option<JoinHandle<()>>,
}

impl LiveClient {
    /// Start the worker. Fails only if the JWT has no `sub` claim — nothing else is checked before
    /// the thread runs; network problems arrive as [`LiveEvent::Failed`] with a retry.
    pub fn start(
        agent: ureq::Agent,
        config: LiveConfig,
    ) -> Result<(LiveClient, Receiver<LiveEvent>), String> {
        let uuid =
            jwt_subject(&config.jwt).ok_or_else(|| String::from("JWT has no `sub` claim"))?;

        let (event_tx, event_rx) = mpsc::channel();
        let (command_tx, command_rx) = mpsc::channel();
        let stop = Arc::new(AtomicBool::new(false));

        let worker_stop = Arc::clone(&stop);
        let worker = thread::Builder::new()
            .name(String::from("cosmetica-africa"))
            .spawn(move || run(agent, config, uuid, event_tx, command_rx, worker_stop))
            .map_err(|e| format!("could not spawn the Africa worker thread: {e}"))?;

        Ok((
            LiveClient {
                commands: command_tx,
                stop,
                worker: Some(worker),
            },
            event_rx,
        ))
    }

    /// Subscribe to an event id (`"player <uuid>"`, `"outfit <id>"`, …). Remembered across
    /// reconnects, so it is safe to call while disconnected.
    ///
    /// The Java only sends `subscribe` when the *first* listener for an id is added and
    /// `unsubscribe` when the last is removed (`:369-407`); that reference counting belongs to the
    /// caller, since only it knows its listeners.
    pub fn subscribe(&self, event_id: impl Into<String>) {
        let _ = self.commands.send(Command::Subscribe(event_id.into()));
    }

    /// Drop a subscription.
    pub fn unsubscribe(&self, event_id: impl Into<String>) {
        let _ = self.commands.send(Command::Unsubscribe(event_id.into()));
    }

    /// Ask the worker to stop without waiting for it.
    pub fn request_stop(&self) {
        self.stop.store(true, Ordering::Relaxed);
        let _ = self.commands.send(Command::Stop);
    }

    /// Ask the worker to stop and wait for the thread to finish.
    pub fn shutdown(&mut self) {
        self.request_stop();
        if let Some(worker) = self.worker.take() {
            let _ = worker.join();
        }
    }
}

impl Drop for LiveClient {
    fn drop(&mut self) {
        self.request_stop();
        // Deliberately not joined: the worker exits on the stop flag within one poll timeout.
    }
}

// ---------------------------------------------------------------------------------------------
// Worker
// ---------------------------------------------------------------------------------------------

fn run(
    agent: ureq::Agent,
    config: LiveConfig,
    uuid: String,
    events: Sender<LiveEvent>,
    commands: Receiver<Command>,
    stop: Arc<AtomicBool>,
) {
    let mut subscriptions: BTreeSet<String> = BTreeSet::new();
    let mut backoff = 0u32;

    while !stop.load(Ordering::Relaxed) {
        let session = match africa_session(&agent, &config) {
            Ok(session) => session,
            Err(reason) => {
                let (delay, next) = next_reconnect(backoff);
                backoff = next;
                if events
                    .send(LiveEvent::Failed {
                        reason,
                        retry_in: Duration::from_secs(u64::from(delay)),
                    })
                    .is_err()
                {
                    break;
                }
                if !service_delay(&stop, &commands, &mut subscriptions, delay) {
                    break;
                }
                continue;
            }
        };

        let _ = events.send(LiveEvent::AfricaInfo {
            name: session.name.clone(),
            message: session.message.clone(),
        });

        match session_loop(
            &config,
            &uuid,
            &session,
            &events,
            &commands,
            &stop,
            &mut subscriptions,
        ) {
            SessionEnd::Stopped => break,
            SessionEnd::Closed {
                reason,
                was_connected,
            } => {
                // The Java resets its reconnect counter to 0 once the socket is open
                // (`CosmeticaSession.java:210-212`); a connection that never opened keeps backing
                // off, so a down websocket host cannot turn into a hot retry loop.
                if was_connected {
                    backoff = 0;
                }
                let (delay, next) = next_reconnect(backoff);
                backoff = next;
                if events
                    .send(LiveEvent::Disconnected {
                        reason,
                        retry_in: Duration::from_secs(u64::from(delay)),
                    })
                    .is_err()
                {
                    break;
                }
                if !service_delay(&stop, &commands, &mut subscriptions, delay) {
                    break;
                }
            }
        }
    }

    let _ = events.send(LiveEvent::Stopped);
}

enum SessionEnd {
    Stopped,
    /// The connection ended. `was_connected` is true once the socket was open and `auth` had been
    /// sent — only then does the Java reset its reconnect counter (`CosmeticaSession.java:210-212`).
    Closed {
        reason: String,
        was_connected: bool,
    },
}

/// Sleep `seconds`, servicing subscription commands (which only update the local set while
/// disconnected, so they are replayed on the next connect). Returns `false` if the worker must
/// stop.
fn service_delay(
    stop: &AtomicBool,
    commands: &Receiver<Command>,
    subscriptions: &mut BTreeSet<String>,
    seconds: u32,
) -> bool {
    let deadline = Instant::now() + Duration::from_secs(u64::from(seconds));
    loop {
        if stop.load(Ordering::Relaxed) {
            return false;
        }

        let remaining = deadline.saturating_duration_since(Instant::now());
        if remaining.is_zero() {
            return true;
        }
        thread::sleep(remaining.min(SERVICE_SLICE));

        loop {
            match commands.try_recv() {
                Ok(Command::Subscribe(id)) => {
                    subscriptions.insert(id);
                }
                Ok(Command::Unsubscribe(id)) => {
                    subscriptions.remove(&id);
                }
                Ok(Command::Stop) => return false,
                Err(TryRecvError::Empty) => break,
                Err(TryRecvError::Disconnected) => return false,
            }
        }
    }
}

/// One connection: handshake, auth, resubscribe, then read/serve until it drops.
#[allow(clippy::too_many_arguments)]
fn session_loop(
    config: &LiveConfig,
    uuid: &str,
    session: &AfricaSession,
    events: &Sender<LiveEvent>,
    commands: &Receiver<Command>,
    stop: &AtomicBool,
    subscriptions: &mut BTreeSet<String>,
) -> SessionEnd {
    let mut was_connected = false;
    let mut socket = match connect_ws(&session.url) {
        Ok(socket) => socket,
        Err(reason) => {
            return SessionEnd::Closed {
                reason,
                was_connected,
            };
        }
    };

    // `auth` first, then replay subscriptions (CosmeticaSession.java:149-172).
    if let Err(e) = send_text(&mut socket, &auth_message(config, uuid, &session.token)) {
        return SessionEnd::Closed {
            reason: format!("could not send `auth`: {e}"),
            was_connected,
        };
    }
    if !subscriptions.is_empty() {
        let ids: Vec<String> = subscriptions.iter().cloned().collect();
        if let Err(e) = send_text(&mut socket, &subscription_message("subscribe", &ids)) {
            return SessionEnd::Closed {
                reason: format!("could not replay subscriptions: {e}"),
                was_connected,
            };
        }
    }
    was_connected = true;
    let _ = events.send(LiveEvent::Connected);

    let mut next_ping = Instant::now() + PING_INTERVAL;

    loop {
        // Service commands.
        loop {
            match commands.try_recv() {
                Ok(Command::Subscribe(id)) => {
                    if subscriptions.insert(id.clone()) {
                        let ids = [id];
                        if let Err(e) =
                            send_text(&mut socket, &subscription_message("subscribe", &ids))
                        {
                            return SessionEnd::Closed {
                                reason: format!("could not send `subscribe`: {e}"),
                                was_connected,
                            };
                        }
                    }
                }
                Ok(Command::Unsubscribe(id)) => {
                    if subscriptions.remove(&id) {
                        let ids = [id];
                        if let Err(e) =
                            send_text(&mut socket, &subscription_message("unsubscribe", &ids))
                        {
                            return SessionEnd::Closed {
                                reason: format!("could not send `unsubscribe`: {e}"),
                                was_connected,
                            };
                        }
                    }
                }
                Ok(Command::Stop) | Err(TryRecvError::Disconnected) => {
                    close_socket(&mut socket);
                    return SessionEnd::Stopped;
                }
                Err(TryRecvError::Empty) => break,
            }
        }

        if stop.load(Ordering::Relaxed) {
            close_socket(&mut socket);
            return SessionEnd::Stopped;
        }

        // Websocket-level keepalive every 30 s (:353-361).
        if Instant::now() >= next_ping {
            if let Err(e) = socket.send(Message::Ping(PING_PAYLOAD.to_vec().into())) {
                return SessionEnd::Closed {
                    reason: format!("keepalive ping failed: {e}"),
                    was_connected,
                };
            }
            let _ = socket.flush();
            next_ping = Instant::now() + PING_INTERVAL;
        }

        match socket.read() {
            Ok(Message::Text(text)) => handle_text(text.as_str(), &mut socket, events),
            Ok(Message::Close(frame)) => {
                let reason = match frame {
                    Some(frame) => format!(
                        "server closed the connection ({}: {})",
                        frame.code, frame.reason
                    ),
                    None => String::from("server closed the connection"),
                };
                return SessionEnd::Closed {
                    reason,
                    was_connected,
                };
            }
            // Pings are answered by tungstenite itself; pongs/frames need nothing from us.
            Ok(_) => {}
            Err(tungstenite::Error::Io(e))
                if e.kind() == std::io::ErrorKind::WouldBlock
                    || e.kind() == std::io::ErrorKind::TimedOut =>
            {
                // Poll tick: no data yet.
            }
            Err(tungstenite::Error::ConnectionClosed | tungstenite::Error::AlreadyClosed) => {
                return SessionEnd::Closed {
                    reason: String::from("connection closed"),
                    was_connected,
                };
            }
            Err(e) => {
                return SessionEnd::Closed {
                    reason: format!("websocket error: {e}"),
                    was_connected,
                };
            }
        }
    }
}

/// Inbound frame dispatch (`CosmeticaSession.java:224-247`).
fn handle_text(text: &str, socket: &mut Ws, events: &Sender<LiveEvent>) {
    if let Some(pong) = pong_for(text) {
        let _ = send_text(socket, &pong);
        return;
    }
    if let Some(event) = event_from_message(text) {
        let _ = events.send(event);
    }
}

/// Send one text frame and flush it. Returns the error as a string: `tungstenite::Error` is large
/// (it carries whole `Response` objects), and callers only ever format it.
fn send_text(socket: &mut Ws, text: &str) -> Result<(), String> {
    socket
        .send(Message::text(text.to_owned()))
        .map_err(|e| e.to_string())?;
    socket.flush().map_err(|e| e.to_string())
}

fn close_socket(socket: &mut Ws) {
    // The Java sends a normal closure with reason "Websocket Client Closed"
    // (util/Websocket.java:124-131).
    let _ = socket.close(Some(tungstenite::protocol::CloseFrame {
        code: tungstenite::protocol::frame::coding::CloseCode::Normal,
        reason: "Websocket Client Closed".into(),
    }));
}

// ---------------------------------------------------------------------------------------------
// Transport
// ---------------------------------------------------------------------------------------------

/// `GET /africa` (`CosmeticaSession.java:129-200`).
fn africa_session(agent: &ureq::Agent, config: &LiveConfig) -> Result<AfricaSession, String> {
    let url = format!("{}/africa", config.api_base.trim_end_matches('/'));
    match agent
        .get(&url)
        .set("Authorization", &format!("Bearer {}", config.jwt))
        .call()
    {
        Ok(response) => {
            let text = response.into_string().unwrap_or_default();
            serde_json::from_str(text.trim())
                .map_err(|e| format!("/africa returned a malformed session: {e}"))
        }
        Err(ureq::Error::Status(424, _)) => Err(String::from(
            "/africa: Africa servers are full or offline (424)",
        )),
        Err(ureq::Error::Status(412, _)) => {
            Err(String::from("/africa could not create a session (412)"))
        }
        Err(ureq::Error::Status(code, _)) => Err(format!("/africa failed with error code {code}")),
        Err(ureq::Error::Transport(err)) => Err(format!("/africa transport error: {err}")),
    }
}

/// Open the websocket: plain TCP first (so the timeouts can be set on the socket), then the TLS +
/// websocket handshake through tungstenite's rustls connector.
fn connect_ws(url: &str) -> Result<Ws, String> {
    let uri: tungstenite::http::Uri = url
        .parse()
        .map_err(|e| format!("bad websocket url `{url}`: {e}"))?;
    let host = uri
        .host()
        .ok_or_else(|| format!("websocket url `{url}` has no host"))?
        .to_owned();
    let secure = uri.scheme_str() == Some("wss");
    let port = uri.port_u16().unwrap_or(if secure { 443 } else { 80 });

    let addresses = (host.as_str(), port)
        .to_socket_addrs()
        .map_err(|e| format!("could not resolve {host}:{port}: {e}"))?;

    let mut stream = None;
    let mut last_error = format!("no addresses for {host}:{port}");
    for address in addresses {
        match TcpStream::connect_timeout(&address, CONNECT_TIMEOUT) {
            Ok(connected) => {
                stream = Some(connected);
                break;
            }
            Err(e) => last_error = format!("could not connect to {address}: {e}"),
        }
    }
    let stream = stream.ok_or(last_error)?;

    // SO_RCVTIMEO/SO_SNDTIMEO are socket-wide, so a dup()'d clone lets the worker shorten the read
    // timeout after the handshake without taking the socket back from tungstenite.
    let control = stream
        .try_clone()
        .map_err(|e| format!("could not clone the socket: {e}"))?;
    stream.set_nodelay(true).ok();
    stream.set_write_timeout(Some(WRITE_TIMEOUT)).ok();
    stream.set_read_timeout(Some(HANDSHAKE_TIMEOUT)).ok();

    let (socket, _response) = tungstenite::client_tls_with_config(url, stream, None, None)
        .map_err(|e| format!("websocket handshake with {url} failed: {e}"))?;

    control.set_read_timeout(Some(POLL_TIMEOUT)).ok();
    Ok(socket)
}

// ---------------------------------------------------------------------------------------------
// Tests
// ---------------------------------------------------------------------------------------------

#[cfg(test)]
mod tests {
    use super::*;

    fn config() -> LiveConfig {
        LiveConfig {
            api_base: String::from("https://api.cloaks.gg"),
            jwt: String::from("e30.e30.sig"),
            client: String::from("development"),
            minecraft_version: String::from("26.3"),
            mod_version: String::from("cosmetica 0.1.0"),
            modloader: String::from("sunrise"),
        }
    }

    #[test]
    fn auth_message_shape() {
        let text = auth_message(
            &config(),
            "8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5",
            "africa-token",
        );
        // Byte-for-byte the Java's field set, order and spelling (CosmeticaSession.java:149-157).
        assert_eq!(
            text,
            concat!(
                r#"{"event":"auth","data":{"uuid":"8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5","#,
                r#""token":"africa-token","client":"development","minecraft":"26.3","#,
                r#""mod-version":"cosmetica 0.1.0","modloader":"sunrise"}}"#
            )
        );

        // and it round-trips as JSON
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["event"], "auth");
        assert_eq!(value["data"]["mod-version"], "cosmetica 0.1.0");

        // values are escaped, not interpolated
        let mut cfg = config();
        cfg.client = String::from("we\"ird");
        let text = auth_message(&cfg, "u", "t");
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["data"]["client"], "we\"ird");
    }

    #[test]
    fn subscription_messages() {
        let text = subscription_message("subscribe", &[String::from("player abc")]);
        let value: Value = serde_json::from_str(&text).expect("json");
        assert_eq!(value["event"], "subscribe");
        assert_eq!(value["data"]["subscriptions"][0], "player abc");
        // single-element array, not a bare string
        assert!(value["data"]["subscriptions"].is_array());

        let bulk = subscription_message(
            "subscribe",
            &[String::from("player a"), String::from("outfit b")],
        );
        let value: Value = serde_json::from_str(&bulk).expect("json");
        assert_eq!(
            value["data"]["subscriptions"]
                .as_array()
                .expect("array")
                .len(),
            2
        );
    }

    #[test]
    fn pong_echoes_the_ping_id() {
        assert_eq!(
            pong_for(r#"{"event":"ping","data":{"id":17}}"#).as_deref(),
            Some(r#"{"event":"pong","data":{"id":17}}"#)
        );
        // non-numeric ids are echoed verbatim, like Gson's JsonElement copy
        let pong = pong_for(r#"{"event":"ping","data":{"id":"abc-123"}}"#).expect("pong");
        assert_eq!(pong, r#"{"event":"pong","data":{"id":"abc-123"}}"#);

        assert_eq!(pong_for(r#"{"event":"event","data":"player abc"}"#), None);
        assert_eq!(pong_for(r#"{"event":"ping","data":{}}"#), None);
        assert_eq!(pong_for("not json"), None);
        assert_eq!(pong_for(r#"{"nope":1}"#), None);
    }

    #[test]
    fn event_ids_map_to_events() {
        assert_eq!(
            event_from_id("player 8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5"),
            LiveEvent::PlayerChanged(String::from("8ea1da2f-0efa-4044-9e6f-4a3bf4e8a9a5"))
        );
        assert_eq!(
            event_from_id("player Notch"),
            LiveEvent::PlayerChanged(String::from("Notch"))
        );
        assert_eq!(
            event_from_id("outfit f0319b44-c62a-486b-baa4-f01ef3bcc12a"),
            LiveEvent::OutfitChanged(String::from("f0319b44-c62a-486b-baa4-f01ef3bcc12a"))
        );
        assert_eq!(
            event_from_id("something else"),
            LiveEvent::Event(String::from("something else"))
        );
        assert_eq!(
            event_from_id("player"),
            LiveEvent::Event(String::from("player"))
        );
        assert_eq!(event_from_id(""), LiveEvent::Event(String::new()));
    }

    #[test]
    fn event_frames_decode() {
        assert_eq!(
            event_from_message(r#"{"event":"event","data":"outfit abc"}"#),
            Some(LiveEvent::OutfitChanged(String::from("abc")))
        );
        // the Java only accepts a string payload here
        assert_eq!(
            event_from_message(r#"{"event":"event","data":{"id":1}}"#),
            None
        );
        assert_eq!(
            event_from_message(r#"{"event":"ping","data":{"id":1}}"#),
            None
        );
        assert_eq!(event_from_message("junk"), None);
    }

    #[test]
    fn reconnect_schedule_matches_java() {
        // CosmeticaSession.java:266-305: 0, 2, 4, 8, 16, 30, 60, 120, 240, 300, 300, ...
        let mut counter = 0u32;
        let mut delays = Vec::new();
        for _ in 0..12 {
            let (delay, next) = next_reconnect(counter);
            delays.push(delay);
            counter = next;
        }
        assert_eq!(delays, [0, 2, 4, 8, 16, 30, 60, 120, 240, 300, 300, 300]);
    }

    #[test]
    fn africa_session_parses_optional_fields() {
        let full: AfricaSession = serde_json::from_str(
            r#"{"url":"wss://africa/x","token":"t","name":"Europe","message":"hello"}"#,
        )
        .expect("parse");
        assert_eq!(full.url, "wss://africa/x");
        assert_eq!(full.token, "t");
        assert_eq!(full.name.as_deref(), Some("Europe"));
        assert_eq!(full.message.as_deref(), Some("hello"));

        // nulls are common on the wire
        let sparse: AfricaSession = serde_json::from_str(
            r#"{"url":"wss://africa/x","token":"t","name":null,"message":null}"#,
        )
        .expect("parse");
        assert_eq!(sparse.name, None);

        assert!(serde_json::from_str::<AfricaSession>(r#"{"url":"wss://africa/x"}"#).is_err());
    }

    #[test]
    fn start_rejects_a_jwt_without_subject() {
        let agent = ureq::AgentBuilder::new().build();
        let mut cfg = config();
        cfg.jwt = String::from("not-a-jwt");
        let err = LiveClient::start(agent, cfg).err().expect("must fail");
        assert!(err.contains("sub"), "{err}");
    }

    #[test]
    fn drops_stop_the_worker_without_joining() {
        use base64::Engine as _;
        let payload = base64::engine::general_purpose::URL_SAFE_NO_PAD.encode(br#"{"sub":"abc"}"#);
        let mut cfg = config();
        cfg.jwt = format!("e30.{payload}.sig");
        // Unroutable api_base: the worker fails fast and then sits in its backoff sleep.
        cfg.api_base = String::from("http://127.0.0.1:1");

        let agent = ureq::AgentBuilder::new()
            .timeout_connect(Duration::from_millis(200))
            .timeout(Duration::from_millis(200))
            .build();

        let (client, events) = LiveClient::start(agent, cfg).expect("worker");
        client.subscribe("player abc");
        client.subscribe("outfit abc");
        client.unsubscribe("player abc");

        // First event must be a failure (no network to 127.0.0.1:1).
        let first = events
            .recv_timeout(Duration::from_secs(5))
            .expect("an event");
        assert!(matches!(first, LiveEvent::Failed { .. }), "got {first:?}");

        drop(client);
        // The worker notices the drop and reports Stopped eventually.
        let mut saw_stopped = false;
        for _ in 0..40 {
            match events.recv_timeout(Duration::from_millis(250)) {
                Ok(LiveEvent::Stopped) => {
                    saw_stopped = true;
                    break;
                }
                Ok(_) => {}
                Err(_) => break,
            }
        }
        assert!(saw_stopped, "worker should report Stopped after drop");
    }
}
