// Opens vanilla's Skin Customization page when a Cosmetica menu asked for it (Java's Home screen
// button opens `SkinCustomizationScreen`; the mod API has no call that opens a vanilla options
// page). Runs at the head of `finish_render_frame` (`RenderFrameEvent.Post`), once per rendered
// frame, like `session_offer.rs`.
fn cosmetica_skin_page(game: &mut crate::game::ClientGame<'_>) {
    if mod_cosmetica::requests::take_skin_customization() {
        game.open_options_at(false, sunrise_client::options_ui::Page::Skin);
    }
}
