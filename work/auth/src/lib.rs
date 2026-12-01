//! Scratch crate for the Cosmetica port's `src/auth.rs` + `src/live.rs` (see
//! `../../ARCHITECTURE.md`). Both modules are pure (no `mod_api` import), so they unit-test with a
//! plain `cargo test` and can be copied into `cosmetica/src/` as-is.
//!
//! * [`auth`] — the Mojang-join login handshake against the Cosmetica auth server (spec §2).
//! * [`live`] — the "Africa" websocket: live player/outfit updates behind an `mpsc` channel (spec §8).
//!
//! `examples/` and `interop/` are verification scaffolding, not part of the port:
//! `examples/oaep_interop.rs` + `interop/OaepProbe.java` prove the RSA/OAEP parameters match Java's
//! `RSA/ECB/OAEPPadding` (run `python3 interop/run_interop.py`), and `examples/probe_auth.rs` is a
//! manual `GET /auth` reachability probe.

pub mod auth;
pub mod live;
