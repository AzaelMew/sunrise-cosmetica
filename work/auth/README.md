# `cosmetica_auth_work` — login + Africa websocket (scratch crate)

Port targets: `cosmetica/src/auth.rs` and `cosmetica/src/live.rs` (see `../../ARCHITECTURE.md`).
Sources of truth: `cosmetica-ref/SPEC-protocol.md` §2 and §8, `cosmetica-core` `impl/CosmeticaSession.java`
(login `:542-676`, serverId `:693-714`, websocket `:127-305`) and `util/Websocket.java`.

```
cargo test                     # 23 unit tests, no network
cargo clippy --all-targets -- -D warnings
cargo fmt --check
python3 interop/run_interop.py # Java interop probe, needs javac/java
```

## Dependencies (resolved versions)

| crate | version | why |
|---|---|---|
| serde | 1.0.229 (`derive`) | `AfricaSession` deserialisation |
| serde_json | 1.0.154 | request/response bodies, JWT payload |
| ureq | 2.12.1 (`default-features = false`, features `tls`, `gzip`) | blocking HTTPS, same stack as the mod crate |
| sha1 | 0.10.7 | Minecraft server hash, and the OAEP digest |
| rsa | 0.9.10 | `RSA/ECB/OAEPPadding` (OAEP-SHA1 / MGF1-SHA1), X.509 key parsing |
| base64 | 0.22.1 | key/secret/token encoding (standard + base64url for JWTs) |
| getrandom | 0.2.17 | `SecureRandom.nextBytes` equivalent |
| tungstenite | 0.26.2 (`default-features = false`, features `handshake`, `rustls-tls-webpki-roots`) | Africa websocket |

`num-bigint` is **not** used: the Java `BigInteger(sha1).toString(16)` rendering is hand-rolled
(two's-complement negation + leading-zero suppression, 40 lines with tests).

rustls: `cargo tree -i rustls` shows a single `rustls v0.23.46` shared by ureq 2.12.1 and
tungstenite 0.26.2, so the websocket adds no second TLS stack. Duplicated but harmless:
`webpki-roots` 0.26.11 (ureq) vs 1.0.12 (tungstenite) and `getrandom` 0.2/0.3 — pure data/bindings,
no API conflict. `ring` is already in the mod's tree via ureq, so tungstenite adds no new C build.

## What could not be confirmed against the live service

No access token is available, so nothing past `GET /auth` was exercised end to end:

* `GET /auth` **was** verified live: `200 {"url":"https://auth-1.cosmetica.cc"}` through this
  crate's `ureq` build (`cargo run --example probe_auth`).
* `/java/key`, the Mojang join and `/java/verify` were not called. Their request/response shapes
  come from the Java source only. Notably the Java's `/java/verify` maps its `modpack_id` parameter
  from a variable it calls `icon` (`CosmeticaSession.java:641-643`); we send `modpackId` as the
  spec documents.
* RSA/OAEP compatibility is confirmed *offline* instead: `interop/run_interop.py` has the JDK
  decrypt what this crate encrypts with `Cipher.getInstance("RSA/ECB/OAEPPadding")` — PASS.
* Websocket framing messages (`auth`, `subscribe`, `unsubscribe`, `pong`) are byte-exact per the
  Java but were never sent to a real Africa server; `/africa` needs a JWT.
* Unverified details of the Africa protocol beyond the messages above (e.g. whether the server
  ever sends binary frames, or what it does with an unknown `auth` token) are unknown; the reader
  ignores anything that is not `text`, `ping`, `event` or `close`, like the Java.
* Reconnect policy: the Java schedules a single attempt and re-schedules from its own failure path;
  here it is a loop with the same delay sequence (0, 2, 4, 8, 16, 30, then ×2 to 300 s), reset only
  after a socket actually opened (`:210-212`), so a dead websocket host backs off instead of
  spinning.

HTTP error handling note: ureq's `json` feature is deliberately not enabled, so bodies are sent as
`Content-Type: application/json` strings (as `util/Response.java:156` does) rather than via
`send_json`.

## Layout

```
src/auth.rs   minecraft_server_hash, LoginInput/Output/Error, login()/login_with(), jwt_subject()
src/live.rs   LiveClient + LiveEvent, Africa handshake, backoff, keepalive
examples/     oaep_interop (Java interop), probe_auth (manual /auth probe)
interop/      OaepProbe.java + run_interop.py
```
