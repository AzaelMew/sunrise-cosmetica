//! Cosmetica for Sunrise: an unofficial port of Cosmetica (Cosmetica-cc/Cosmetica-2, Apache-2.0).
//! Shows Cosmetica capes, elytras, accessories (hats, shoulder buddies, back bling), icons,
//! lore and name prefixes/suffixes on players.

mod api;
mod auth;
mod cape;
mod cosmetics;
pub mod equipment;
mod gui_capture;
mod image;
mod live;
mod model;
mod nametag;
mod preview_raster;
mod render;
pub mod session;
mod settings;
mod store;

/// One-shot requests the game-side helpers (`src/mixins/`) pick up.
pub mod requests {
    use std::sync::atomic::{AtomicBool, Ordering};
    static SKIN: AtomicBool = AtomicBool::new(false);
    /// Ask the next frame to open vanilla's Skin Customization page.
    pub fn open_skin_customization() {
        SKIN.store(true, Ordering::Relaxed);
    }
    /// Taken by `mixins/skin_page.rs` once per frame.
    pub fn take_skin_customization() -> bool {
        SKIN.swap(false, Ordering::Relaxed)
    }
}
mod ui;


use mod_api::*;
use std::sync::Arc;
use std::time::Instant;
use store::{EntityInfo, JobResult, TexState, Texture, store};

#[derive(Default)]
struct Mod;

fn texture_ready(host: &dyn ClientHost, tex: &store::TexEntry, w: u32, h: u32) -> Option<Texture> {
    let assets = host.render_assets();
    let cut = assets.entity_cutout(&tex.id).ok()?;
    let tr = assets.entity_translucent(&tex.id).ok()?;
    let frames = tex.pixels.as_ref().map_or(1, |d| d.frames.max(1)) * tex.api_frames.max(1);
    Some(Texture { rt_cutout: cut, rt_translucent: tr, width: w, height: h, frames, v_scale: tex.v_scale })
}

/// Apply worker results on the client thread: uploads, models, player data.
fn apply_results(host: &mut dyn ClientHost) {
    let results = std::mem::take(&mut store().results);
    if results.is_empty() {
        return;
    }
    let now = Instant::now();
    for r in results {
        match r {
            JobResult::Player { uuid, result } => {
                let mut st = store();
                let ready = match result {
                    Ok(Some(c)) => Some(Arc::new(c)),
                    Ok(None) => Some(Arc::new(cosmetics::PlayerCosmetics::default())),
                    Err(e) => {
                        eprintln!("cosmetica: lookup failed for {}: {e}", store::uuid_dashed(uuid));
                        None
                    }
                };
                if let Some(p) = st.players.get_mut(&uuid) {
                    match &ready {
                        Some(c) => {
                            p.cosmetics = store::Fetch::Ready(c.clone());
                            p.previous = None;
                        }
                        None => p.cosmetics = store::Fetch::Failed(now),
                    }
                    p.fetched = now;
                }
                if let Some(c) = ready {
                    st.want_assets(&c);
                }
            }
            JobResult::Model { key, result } => {
                let mut st = store();
                let v = match result {
                    Ok(m) => store::Fetch::Ready(Arc::new(m)),
                    Err(e) => {
                        eprintln!("cosmetica: model {} failed: {e}", key.0);
                        store::Fetch::Failed(now)
                    }
                };
                st.models.insert(key, v);
            }
            JobResult::Texture { url, result } => {
                let mut st = store();
                let Some(entry) = st.textures.get_mut(&url) else { continue };
                match result {
                    Ok(decoded) => {
                        let decoded = if entry.is_cape {
                            // A cape's API frame count is a tile sheet: lay out each tile.
                            let tiles = decoded.frames.max(1) * entry.api_frames.max(1);
                            let (img, _, v_scale) = image::cape_layout(decoded.image, tiles);
                            entry.v_scale = v_scale;
                            image::Decoded { image: img, frames: decoded.frames, delays_ms: decoded.delays_ms }
                        } else {
                            decoded
                        };
                        let (w, h) = (decoded.image.width, decoded.image.height);
                        let up = host.create_dynamic_texture(&entry.id, w, h, 1, &decoded.image.data);
                        let up = match up {
                            Err(DynamicTextureError::NameTaken) => {
                                host.update_dynamic_texture(&entry.id, w, h, &decoded.image.data)
                            }
                            other => other,
                        };
                        match up {
                            Ok(()) => {
                                entry.pixels = Some(Arc::new(decoded));
                                entry.state = match texture_ready(host, entry, w, h) {
                                    Some(t) => TexState::Ready(t),
                                    None => TexState::Decoded,
                                };
                            }
                            Err(e) => {
                                eprintln!("cosmetica: texture upload failed for {url}: {e:?}");
                                entry.state = TexState::Failed;
                            }
                        }
                    }
                    Err(e) => {
                        eprintln!("cosmetica: texture {url} failed: {e}");
                        entry.state = TexState::Failed;
                    }
                }
            }
        }
    }
}

/// Re-make render types after a resource reload (they go stale) or a late `Decoded`.
fn refresh_render_types(host: &dyn ClientHost) {
    let mut st = store();
    for entry in st.textures.values_mut() {
        if let (Some(px), TexState::Decoded | TexState::Ready(_)) = (&entry.pixels, &entry.state) {
            let (w, h) = (px.image.width, px.image.height);
            if let Some(t) = texture_ready(host, entry, w, h) {
                entry.state = TexState::Ready(t);
            }
        }
    }
}

pub fn bg_id() -> Identifier {
    Identifier::from_parts("cosmetica", "nametag_bg").expect("valid identifier")
}

/// The name-tag background texture: one translucent black pixel (alpha 0x40, vanilla's 25 %).
fn ensure_background(host: &mut dyn ClientHost) {
    let mut st = store();
    if !st.bg_created {
        match host.create_dynamic_texture(&bg_id(), 1, 1, 1, &[0, 0, 0, 0x40]) {
            Ok(()) | Err(DynamicTextureError::NameTaken) => st.bg_created = true,
            Err(_) => return,
        }
    }
    if st.bg_rt.is_none() {
        st.bg_rt = host.render_assets().entity_translucent(&bg_id()).ok();
    }
}

/// Read uuid and equipment for every player drawn since the last tick.
fn read_entities(host: &mut dyn ClientHost) {
    let (drawn, previous_anim): (Vec<(u32, String, bool)>, std::collections::HashMap<u32, cape::AvatarAnim>) = {
        let st = store();
        (
            st.drawn.iter().map(|(id, (n, l))| (*id, n.clone(), *l)).collect(),
            st.entities.iter().map(|(id, i)| (*id, i.anim)).collect(),
        )
    };
    // A client cannot read a remote player's uuid from its entity; the tab list has it by name.
    let mut by_name: std::collections::HashMap<String, u128> = std::collections::HashMap::new();
    if let Ok(Some(tab)) = host.client_session().client_tab_list() {
        let _ = tab.visit_entries(&mut |e| {
            by_name.insert(e.name().to_owned(), e.uuid());
            std::ops::ControlFlow::Continue(())
        });
    }
    let mut infos = Vec::with_capacity(drawn.len());
    for (id, name, local) in &drawn {
        let Some(&uuid) = by_name.get(name) else { continue };
        let mut info = EntityInfo { uuid, name: name.clone(), local: *local, ..EntityInfo::default() };
        // The engine eases the body between ticks from state no render state carries (glide
        // ticks, swim amount, wing angles, velocity): keep a mirror, stepped once per game tick
        // from the same inputs. An entity without a handle this tick keeps its last state.
        info.anim = previous_anim.get(id).copied().unwrap_or_default();
        // A parrot on a shoulder is packet state with no public read (`equipment.rs`); worn
        // armour comes with each frame's render state and is read in `render::plan`.
        let reported = equipment::get(*id);
        if let Some(eq) = reported {
            info.parrot_left = eq.parrot_left;
            info.parrot_right = eq.parrot_right;
        }
        if let Some(e) = host.entity(*id) {
            let h: &dyn Host = &*host;
            let living = LivingRef::new(e);
            let pose = e.pose(h);
            // On a client the glide flag/count and the delta movement are readable for the local
            // player only. Another player glides while its synced pose says so, its count is kept
            // by `AvatarAnim`, and its movement is the tick's (position - xo).
            let api_glide = living.is_gliding(h);
            let fall_flying = api_glide.unwrap_or(pose == Some("fall_flying"));
            let velocity = match (*local, e.position(h), e.previous_position(h)) {
                (false, Some(now), Some(start)) => std::array::from_fn(|i| now[i] - start[i]),
                _ => e.delta_movement(h).unwrap_or([0.0; 3]),
            };
            info.anim.advance(cape::AnimInput {
                tick_count: e.tick_count(h),
                fall_flying,
                fall_fly_ticks: api_glide.and_then(|g| if g { living.gliding_ticks(h) } else { Some(0) }),
                pose_swimming: pose == Some("swimming"),
                pose_fall_flying: pose == Some("fall_flying"),
                crouching: pose == Some("crouching"),
                in_water: e.is_in_water(h).unwrap_or(false),
                velocity,
            });
            if *local {
                let slot = |slot: EquipmentSlot| -> Option<String> {
                    living.with_equipment(h, slot, |v| v.item()).and_then(|k| k.id(h).map(str::to_owned))
                };
                let chest = slot(EquipmentSlot::Chest);
                info.head = slot(EquipmentSlot::Head).is_some();
                info.elytra = chest.as_deref().is_some_and(|i| i.ends_with("elytra"));
                info.chest = chest.is_some();
                info.legs = slot(EquipmentSlot::Legs).is_some();
                info.feet = slot(EquipmentSlot::Feet).is_some();
            }
        }
        infos.push((*id, info, reported));
    }
    let now = Instant::now();
    let mut st = store();
    for (id, info, reported) in infos {
        if let Some(p) = st.players.get_mut(&info.uuid) {
            p.last_drawn = now;
        }
        if info.local {
            st.local_uuid = Some(info.uuid);
            st.local_info = Some(info.clone());
        }
        st.entities.insert(id, info);
        match reported {
            Some(eq) => st.remote_equipment.insert(id, eq),
            None => st.remote_equipment.remove(&id),
        };
    }
    // Entities not drawn this tick keep their info for a while (they can pop back into view);
    // bound the map so a long session doesn't grow it.
    if st.entities.len() > 512 {
        let drawn_ids: std::collections::HashSet<u32> = drawn.iter().map(|d| d.0).collect();
        st.entities.retain(|id, _| drawn_ids.contains(id));
        st.remote_equipment.retain(|id, _| drawn_ids.contains(id));
    }
    st.drawn.clear();
}

/// Release textures nobody references (every ~30 s).
fn gc_textures(host: &mut dyn ClientHost) {
    // The wheel and the sniper draw outfit thumbnails and nametag icons straight from the texture
    // store; those are not referenced by any player, so a pass would blink them out mid-view.
    if ui::is_open() {
        return;
    }
    let mut st = store();
    if st.tick % 600 != 0 {
        return;
    }
    let keep = st.referenced_textures();
    let dead: Vec<String> = st.textures.keys().filter(|u| !keep.contains(*u)).cloned().collect();
    for url in dead {
        if let Some(e) = st.textures.remove(&url) {
            if matches!(e.state, TexState::Ready(_) | TexState::Decoded) {
                let _ = host.release_dynamic_texture(&e.id);
            }
        }
    }
}

#[mod_api::sunrise_mod]
impl Hooks for Mod {
    fn register_entity_layers(&self, _context: &RegistrationContext, event: &mut RegisterEntityLayersEvent<'_>) {
        let layer = Arc::new(render::CosmeticsLayer);
        for m in [PlayerModel::Wide, PlayerModel::Slim] {
            let target = LayerTarget::Player(m);
            // Our layer redraws the stock cape/wings for players without a Cosmetica one.
            for stock in [StockLayer::Cape, StockLayer::Wings] {
                if event.layers.stock_layers(&target).contains(&stock) {
                    let _ = event.layers.hide(target.clone(), stock);
                }
            }
            if let Err(e) = event.layers.add(target, layer.clone()) {
                eprintln!("cosmetica: could not add the layer: {e:?}");
            }
        }
    }

    fn client_resources_reloaded(&self, context: &dyn ClientReloadHost, _event: &mut ClientResourcesReloadedEvent) {
        // Item keys are re-made by a reload: the cached elytra key is stale.
        equipment::clear_keys();
        let mut st = store();
        st.reload_generation += 1;
        let assets = context.render_assets();
        st.bg_rt = assets.entity_translucent(&bg_id()).ok();
        for entry in st.textures.values_mut() {
            if let (Some(px), TexState::Ready(_) | TexState::Decoded) = (&entry.pixels, &entry.state) {
                let (w, h) = (px.image.width, px.image.height);
                let frames = px.frames.max(1) * entry.api_frames.max(1);
                entry.state = match (assets.entity_cutout(&entry.id), assets.entity_translucent(&entry.id)) {
                    (Ok(c), Ok(t)) => TexState::Ready(Texture { rt_cutout: c, rt_translucent: t, width: w, height: h, frames, v_scale: entry.v_scale }),
                    _ => TexState::Decoded,
                };
            }
        }
    }

    fn render_player_pre(&self, _host: &dyn ClientHost, event: &mut RenderPlayerPreEvent<'_>) -> Flow {
        if let Some(mut st) = store::try_store() {
            st.drawn.insert(event.player.id, (event.who.name.to_owned(), event.who.local));
        }
        Flow::Continue
    }

    fn render_name_tag_can_render(&self, _host: &dyn ClientHost, event: &mut RenderNameTagCanRenderEvent<'_>) {
        if event.kind != "minecraft:player" || !event.visible {
            return;
        }
        let Some(st) = store::try_store() else { return };
        // `CosmeticaSettings.SHOW_OWN_NAMETAG`: `NametagRenderer.shouldShowOwnNametag` hides the own
        // name tag in third person (`mixin/nametags/LivingEntityRendererMixin.java:36-46` returns
        // null as the camera entity). Vanilla never draws it in first person.
        if !st.settings.show_own_nametag
            && st.entities.get(&event.entity_id).is_some_and(|info| info.local)
        {
            event.visible = false;
            return;
        }
        if !st.settings.show_prefix_suffix {
            return;
        }
        let Some(info) = st.entities.get(&event.entity_id) else { return };
        let Some(c) = st.cosmetics(info.uuid) else { return };
        if c.prefix.is_empty() && c.suffix.is_empty() {
            return;
        }
        if let Some(name) = event.text.as_ref() {
            *event.text = Some(format!("{}{}{}", c.prefix, name, c.suffix));
        }
    }

    fn render_name_tag_do_render(&self, _host: &dyn ClientHost, event: &mut RenderNameTagDoRenderEvent<'_>) -> Flow {
        nametag::on_name_line(event.entity_id, event.kind, event.line, event.content, event.attachment, event.draw);
        Flow::Continue
    }

    fn register(&self, r: &mut dyn Registrar, _context: &RegistrationContext) {
        ui::hooks::register_keys(r);
        ui::hooks::register_config_screen(r);
    }

    fn client_tick_post(&self, host: &mut dyn ClientHost, _event: &mut ClientTickPostEvent) {
        {
            let mut st = store();
            st.tick += 1;
            if st.cache_dir.is_none() {
                let dir = host.config_dir().join("cosmetica");
                st.settings = settings::load(&dir);
                st.cache_dir = Some(dir.join("cache"));
            }
        }
        ensure_background(host);
        let local = host.local_player();
        let local_pos = local.and_then(|p| p.entity().position(&*host));
        {
            let mut st = store();
            st.local_pos = local_pos;
            // In first person the world never draws this window's player, but the menus' preview
            // and the inventory do: keep its info current as if it had been drawn.
            if let (Some(p), Some((_, name))) = (local, session::local_identity()) {
                st.drawn.entry(p.entity().id()).or_insert((name, true));
            }
        }
        read_entities(host);
        // `worn` runs in a draw callback, which has no host: resolve the elytra key here, once.
        equipment::resolve_elytra(&*host);
        session::restore(host);
        session::pump(host);
        apply_results(host);
        if store().tick % 20 == 0 {
            refresh_render_types(host);
        }
        store().schedule_players(Instant::now());
        gc_textures(host);
        // A client hears entity removals only as an untargeted list: forget the cape chase state
        // of entities nothing has drawn for a while, so a long session's map stays bounded.
        let now = store().tick;
        if now % 600 == 0 {
            render::prune_motions(now);
        }
        // A preview is drawn only while its screen is open; the layer captures for it then.
        ui::preview_wanted(false);
        ui::hooks::tick(host);
        // A draw callback has no mutable host: the preview's texture is uploaded here.
        ui::preview3d::pump(host);
    }

    fn screen_init_post(&self, host: &dyn ClientHost, event: &mut ScreenInitPostEvent<'_>) {
        ui::hooks::screen_init_post(host, event);
    }

    fn screen_closing(&self, _host: &dyn ClientHost, event: &mut ScreenClosingEvent<'_>) {
        ui::hooks::screen_closing(event);
    }

    fn screen_render_pre(&self, host: &dyn ClientHost, event: &mut ScreenRenderPreEvent<'_>) -> Flow {
        ui::hooks::screen_render_pre(host, event.draw, event.screen)
    }

    fn screen_mouse_button_pressed_pre(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ScreenMouseButtonPressedPreEvent<'_>,
    ) -> Flow {
        ui::hooks::screen_mouse_button_pressed_pre(host, event)
    }

    fn screen_mouse_button_released_pre(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ScreenMouseButtonReleasedPreEvent<'_>,
    ) -> Flow {
        ui::hooks::screen_mouse_button_released_pre(host, event)
    }

    fn screen_mouse_moved_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenMouseMovedPreEvent<'_>) -> Flow {
        ui::hooks::screen_mouse_moved_pre(host, event)
    }

    fn screen_key_pressed_pre(&self, host: &mut dyn ClientHost, event: &mut ScreenKeyPressedPreEvent<'_>) -> Flow {
        ui::hooks::screen_key_pressed_pre(host, event)
    }

    fn screen_mouse_scrolled_pre(
        &self,
        host: &mut dyn ClientHost,
        event: &mut ScreenMouseScrolledPreEvent<'_>,
    ) -> Flow {
        ui::hooks::screen_mouse_scrolled_pre(host, event)
    }

    fn client_player_logging_out(&self, _host: &mut dyn ClientHost, _event: &mut ClientPlayerLoggingOutEvent) {
        let mut st = store();
        st.entities.clear();
        st.drawn.clear();
        st.remote_equipment.clear();
        drop(st);
        equipment::clear();
        render::clear_motions();
    }

    fn client_level_unload(&self, _host: &mut dyn ClientHost, _event: &mut ClientLevelUnloadEvent<'_>) {
        // The old level's entity ids mean nothing in the new one. (Per-entity removal
        // also arrives as `entity_leave_level`, but a disconnect need not send it.)
        equipment::clear();
        let mut st = store();
        st.entities.clear();
        st.remote_equipment.clear();
        drop(st);
        render::clear_motions();
    }

    fn entity_leave_level(&self, _host: HostSide, event: &mut EntityLeaveLevelEvent<'_>) {
        // The client fires this for every tracked entity it drops (a despawn, a chunk unload, a
        // dimension change): forget what packets said about its shoulders. `entity` is the
        // network id, the same one the shoulder helper publishes under.
        equipment::forget(event.entity);
    }

    fn register_client_commands(&self, _host: &mut dyn ClientHost, event: &mut RegisterClientCommandsEvent<'_>) {
        settings::register_commands(event.commands);
    }
}
