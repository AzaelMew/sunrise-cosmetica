// Hands the engine's signed-in Minecraft session to the mod, once per frame.
//
// `sunrise_client::game::client_tick_steps::Game::client_tick_steps` is the client's tick loop for
// one frame (`Minecraft.runTick`'s tick loop, `crates/sunrise-client/src/game/runtime/client_tick_steps.rs`):
// the frame loop calls it every rendered frame, in menus too, and it is a game-crate function, so
// it takes a mixin. `sunrise_client::auth` is the engine's own session
// (`sunrise_client_render::auth`, re-exported from `client_lib.rs`): `current()` is the account the
// launcher started the game with.
//
// The mod crate decides whether anything changed: `offer` compares the uuid, name and token it
// already holds and copies only on a change, so the usual frame costs one lock and two compares.
// The token stays in the mod's memory (src/session.rs); this helper passes it by reference.
fn cosmetica_session_offer() {
    if let Some(session) = sunrise_client::auth::current() {
        mod_cosmetica::session::offer(session.uuid, &session.name, session.access_token());
    }
}
