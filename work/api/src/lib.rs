//! Scratch crate for the Cosmetica → Sunrise port, worker A:
//! `api` (DTOs + blocking HTTP) and `cosmetics` (`PlayerResponse` → `PlayerCosmetics`).
//!
//! Both modules are pure: no engine imports, unit tested with plain `cargo test`.

pub mod api;
pub mod cosmetics;
