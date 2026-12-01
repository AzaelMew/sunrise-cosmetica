//! The signed-in account as the menus see it: `GET /users` (own user, active outfit, icon, lore,
//! settings) shared by every view. Refreshed on open and after any change.

use super::{Load, describe_error, run_job};
use crate::api::CosmeticaUser;
use mod_api::ClientHost;
use std::sync::{Mutex, MutexGuard, OnceLock};

pub struct Account {
    pub me: Load<CosmeticaUser>,
    /// Bumped every time `me` changes, so views can rebuild their widgets.
    pub generation: u64,
}

fn cell() -> &'static Mutex<Account> {
    static A: OnceLock<Mutex<Account>> = OnceLock::new();
    A.get_or_init(|| Mutex::new(Account { me: Load::NotAsked, generation: 0 }))
}

pub fn account() -> MutexGuard<'static, Account> {
    match cell().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// Non-blocking read for draw callbacks.
pub fn try_account() -> Option<MutexGuard<'static, Account>> {
    match cell().try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

/// A copy of the signed-in user, when loaded.
pub fn me() -> Option<CosmeticaUser> {
    account().me.ready().cloned()
}

pub fn signed_in() -> bool {
    super::jwt().is_some()
}

/// Fetch the own user again. Signed out: marks it failed.
pub fn refresh(force: bool) {
    if !signed_in() {
        let mut a = account();
        a.me = Load::Failed("signed out".into());
        a.generation += 1;
        return;
    }
    {
        let mut a = account();
        if a.me.is_loading() || (!force && a.me.ready().is_some()) {
            return;
        }
        a.me = Load::Loading;
    }
    run_job("self", |api| api.self_user().map_err(|e| describe_error(&e)), |_host: &mut dyn ClientHost, r| {
        let mut a = account();
        a.me = match r {
            Ok(u) => Load::Ready(u),
            Err(e) => Load::Failed(e),
        };
        a.generation += 1;
    });
}

/// After an account change: refetch the user and the local player's in-world look.
pub fn changed() {
    refresh(true);
    super::invalidate_self();
}
