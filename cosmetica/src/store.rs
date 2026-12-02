//! Shared client state: who has which cosmetics, downloaded textures and models, and the
//! worker pool that fetches them. Hooks with a host fill it; layers (no host) read it.
//!
//! Threading: network and decoding run on `WORKERS` background threads. Results land in
//! `Store::results` and are applied on the client thread in `client_tick_post`, which is the
//! only place that creates dynamic textures. Never hold the store lock across I/O.

use crate::api::Api;
use crate::cosmetics::{self, PlayerCosmetics};
use crate::image::{self, Decoded};
use crate::model::{self, BakedModel};
use mod_api::{Identifier, RenderTypeRef};
use std::collections::{HashMap, HashSet};
use std::path::PathBuf;
use std::sync::mpsc::{Receiver, Sender, channel};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

const WORKERS: usize = 4;
/// Re-ask the API about a player we keep seeing (no live socket while signed out).
const PLAYER_REFRESH: Duration = Duration::from_secs(10 * 60);
/// After a failed player lookup, wait before trying again.
const PLAYER_RETRY: Duration = Duration::from_secs(60);
/// Forget players not drawn for this long (frees their textures).
const PLAYER_IDLE_DROP: Duration = Duration::from_secs(5 * 60);
/// Disk cache entries unused for this long are deleted at startup (Java: 14 days).
const DISK_MAX_AGE: Duration = Duration::from_secs(14 * 24 * 3600);

#[derive(Clone, Debug)]
pub enum Fetch<T> {
    Pending,
    Ready(T),
    Failed(Instant),
}

pub struct PlayerEntry {
    pub name: String,
    pub cosmetics: Fetch<Arc<PlayerCosmetics>>,
    pub fetched: Instant,
    pub last_drawn: Instant,
    /// Kept while a refresh is in flight so the old look stays (Java CosmeticEquipHelper).
    pub previous: Option<Arc<PlayerCosmetics>>,
}

#[derive(Clone, Copy, Debug)]
pub struct Texture {
    pub rt_cutout: RenderTypeRef,
    pub rt_translucent: RenderTypeRef,
    pub width: u32,
    pub height: u32,
    /// Frames stacked top to bottom in the uploaded image (decoder frames x API frames).
    pub frames: u32,
    /// Multiplies layout `v`s (0.5 for a cape in a square 64x64 slot).
    pub v_scale: f32,
}

pub enum TexState {
    Pending,
    /// Decoded, waiting for the client thread to upload.
    Decoded,
    Ready(Texture),
    Failed,
}

pub struct TexEntry {
    pub id: Identifier,
    pub state: TexState,
    /// Frames the API says the texture has (tile sheet); multiplied with true animation frames.
    pub api_frames: u32,
    pub is_cape: bool,
    pub v_scale: f32,
    /// Pixels we uploaded, kept to re-create after a device loss.
    pub pixels: Option<Arc<Decoded>>,
}

/// What the client thread learned about one drawn player entity this tick.
#[derive(Clone, Debug, Default)]
pub struct EntityInfo {
    pub uuid: u128,
    pub name: String,
    pub head: bool,
    pub chest: bool,
    pub elytra: bool,
    pub legs: bool,
    pub feet: bool,
    pub crouching: bool,
    pub local: bool,
    pub slim: bool,
    /// Shoulder parrots, from the remote player's metadata (`HIDE_WITH_PARROT`).
    pub parrot_left: bool,
    pub parrot_right: bool,
    /// The player's movement this tick, in blocks a tick: `Entity.getDeltaMovement`, which vanilla's
    /// gliding bank reads (`cape::glide_bank_deg`). No render state carries it, so it is read from
    /// the entity's position and `xo` in `read_entities`.
    pub velocity: [f64; 3],
    /// The same for the previous tick, for the frame's partial-tick lerp.
    pub previous_velocity: [f64; 3],
}

#[derive(Clone, Debug)]
pub struct Settings {
    pub show_capes: bool,
    pub show_accessories: bool,
    pub show_hats: bool,
    /// Accessories not on the head (shoulder buddies, back bling, ...).
    pub show_body_accessories: bool,
    pub show_lore: bool,
    pub show_icons: bool,
    pub show_prefix_suffix: bool,
    pub show_own: bool,
    pub hide_vanilla_capes: bool,
    /// Java `CosmeticaSettings.TOGGLE_OUTFIT_WHEEL` (`setting.cosmetica.wheel`): the outfit-wheel
    /// key opens the wheel as a toggle instead of showing it only while held. Off by default, as
    /// Java's `BooleanSetting("setting.cosmetica.wheel", false, false)`.
    pub toggle_outfit_wheel: bool,
    /// Java `CosmeticaSettings.SHOW_OWN_NAMETAG`: whether the own name tag is drawn in third person
    /// (`NametagRenderer.shouldShowOwnNametag`). On by default.
    pub show_own_nametag: bool,
    /// Sign in to Cosmetica on start with the stored JWT (`/cosmetica login` sets it). Off until
    /// the user asks; see `session.rs`.
    pub auto_login: bool,
}

impl Default for Settings {
    fn default() -> Self {
        Self {
            show_capes: true,
            show_accessories: true,
            show_hats: true,
            show_body_accessories: true,
            show_lore: true,
            show_icons: true,
            show_prefix_suffix: true,
            show_own: true,
            hide_vanilla_capes: false,
            toggle_outfit_wheel: false,
            show_own_nametag: true,
            auto_login: false,
        }
    }
}

pub enum Job {
    Player { uuid: u128, name: String },
    Texture { url: String, api_frames: u32 },
    Model { url: String, uv_rotations: bool },
}

pub enum JobResult {
    Player { uuid: u128, result: Result<Option<PlayerCosmetics>, String> },
    Texture { url: String, result: Result<Decoded, String> },
    Model { key: (String, bool), result: Result<BakedModel, String> },
}

pub struct Store {
    pub players: HashMap<u128, PlayerEntry>,
    /// Entity network id -> what the last tick read about it.
    pub entities: HashMap<u32, EntityInfo>,
    /// Entity ids drawn since the last tick, with the profile name `render_player_pre` saw.
    pub drawn: HashMap<u32, (String, bool)>,
    pub textures: HashMap<String, TexEntry>,
    pub models: HashMap<(String, bool), Fetch<Arc<BakedModel>>>,
    pub settings: Settings,
    pub results: Vec<JobResult>,
    pub tick: u64,
    pub local_uuid: Option<u128>,
    /// This window's player's position, read each tick: a screen's copy of the player (the menus'
    /// preview, the inventory) is drawn under an id of its own, so it is recognised by place.
    pub local_pos: Option<[f64; 3]>,
    /// The local player's info, kept for those screen copies.
    pub local_info: Option<EntityInfo>,
    pub cache_dir: Option<PathBuf>,
    jobs: Option<Sender<Job>>,
    /// Bumped on every resource reload: render types made before it are stale.
    pub reload_generation: u64,
    pub needs_render_types: HashSet<String>,
    /// 1x1 translucent black for name-tag backgrounds (vanilla's 25 % background).
    pub bg_created: bool,
    pub bg_rt: Option<RenderTypeRef>,
    /// While a menu previews an outfit, the local player draws this instead of their fetched look
    /// (menus set it with [`Store::set_preview`] and must clear it when they close).
    pub preview: Option<Arc<PlayerCosmetics>>,
    /// The Home screen's Cloak/Elytra switch (`OutfitPlayer.showingElytra`): while a menu is open
    /// the local player is drawn wearing wings, so the outfit's elytra shows.
    pub preview_show_elytra: bool,
    /// Cosmetica JWT after a successful login (auth/session work fills it); None = signed out.
    pub jwt: Option<String>,
    /// Remote players' worn equipment by entity id: a per-tick snapshot of
    /// `crate::equipment`, which the mixin helpers fill (the public API only reads the
    /// local player's equipment).
    pub remote_equipment: HashMap<u32, EntityEquipment>,
}

/// Which equipment slots a player has filled, for the accessories' hide flags.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct EntityEquipment {
    pub head: bool,
    pub chest: bool,
    pub elytra: bool,
    pub legs: bool,
    pub feet: bool,
    /// A parrot sits on the player's left (`Player.DATA_SHOULDER_LEFT`) or right shoulder.
    pub parrot_left: bool,
    pub parrot_right: bool,
}

impl Store {
    fn new() -> Self {
        Self {
            players: HashMap::new(),
            entities: HashMap::new(),
            drawn: HashMap::new(),
            textures: HashMap::new(),
            models: HashMap::new(),
            settings: Settings::default(),
            results: Vec::new(),
            tick: 0,
            local_uuid: None,
            local_pos: None,
            local_info: None,
            cache_dir: None,
            jobs: None,
            reload_generation: 0,
            needs_render_types: HashSet::new(),
            bg_created: false,
            bg_rt: None,
            preview: None,
            preview_show_elytra: false,
            jwt: None,
            remote_equipment: HashMap::new(),
        }
    }

    pub fn submit(&mut self, job: Job) {
        if self.jobs.is_none() {
            self.jobs = Some(start_workers(self.cache_dir.clone()));
        }
        if let Some(tx) = &self.jobs {
            let _ = tx.send(job);
        }
    }

    /// Preview `c` on the local player (None restores their real look). Queues its assets.
    pub fn set_preview(&mut self, c: Option<PlayerCosmetics>) {
        if let Some(c) = &c {
            self.want_assets(c);
        }
        self.preview = c.map(Arc::new);
    }

    /// What to draw for `uuid`: the menu preview for the local player, else [`Self::cosmetics`].
    pub fn drawn_cosmetics(&self, uuid: u128) -> Option<Arc<PlayerCosmetics>> {
        if self.local_uuid == Some(uuid) {
            if let Some(p) = &self.preview {
                return Some(p.clone());
            }
        }
        self.cosmetics(uuid)
    }

    /// The cosmetics to draw for `uuid`: the fresh ones, or the previous while refreshing.
    pub fn cosmetics(&self, uuid: u128) -> Option<Arc<PlayerCosmetics>> {
        let p = self.players.get(&uuid)?;
        match &p.cosmetics {
            Fetch::Ready(c) => Some(c.clone()),
            _ => p.previous.clone(),
        }
    }

    pub fn texture(&self, url: &str) -> Option<Texture> {
        match self.textures.get(url)?.state {
            TexState::Ready(t) => Some(t),
            _ => None,
        }
    }

    pub fn model(&self, url: &str, uv_rotations: bool) -> Option<Arc<BakedModel>> {
        match self.models.get(&(url.to_owned(), uv_rotations))? {
            Fetch::Ready(m) => Some(m.clone()),
            _ => None,
        }
    }

    /// Ask for a texture (and its upload) if nobody has yet.
    pub fn want_texture(&mut self, url: &str, api_frames: u32, is_cape: bool) {
        if url.is_empty() || self.textures.contains_key(url) {
            return;
        }
        let id = Identifier::from_parts("cosmetica", &format!("tex/{:016x}", fnv64(url)))
            .expect("hex path is a valid identifier");
        self.textures.insert(
            url.to_owned(),
            TexEntry { id, state: TexState::Pending, api_frames: api_frames.max(1), is_cape, v_scale: 1.0, pixels: None },
        );
        self.submit(Job::Texture { url: url.to_owned(), api_frames: api_frames.max(1) });
    }

    pub fn want_model(&mut self, url: &str, uv_rotations: bool) {
        let key = (url.to_owned(), uv_rotations);
        if url.is_empty() || self.models.contains_key(&key) {
            return;
        }
        self.models.insert(key, Fetch::Pending);
        self.submit(Job::Model { url: url.to_owned(), uv_rotations });
    }

    /// Queue every asset a player's cosmetics need.
    pub fn want_assets(&mut self, c: &PlayerCosmetics) {
        if let Some(cloak) = &c.cloak {
            self.want_texture(&cloak.texture_url, cloak.frames, true);
        }
        if let Some(elytra) = &c.elytra {
            self.want_texture(&elytra.texture_url, elytra.frames, true);
        }
        if let Some(icon) = &c.icon {
            self.want_texture(&icon.texture_url, icon.frames, false);
        }
        if let Some(lore) = &c.lore {
            if let Some(url) = &lore.icon_url {
                self.want_texture(url, 1, false);
            }
        }
        for a in &c.accessories {
            self.want_texture(&a.texture_url, a.frames, false);
            self.want_model(&a.model_url, a.uses_uv_rotations);
        }
    }

    /// Start or refresh lookups for players drawn recently.
    pub fn schedule_players(&mut self, now: Instant) {
        let mut todo = Vec::new();
        for info in self.entities.values() {
            let uuid = info.uuid;
            match self.players.get(&uuid) {
                None => todo.push(uuid),
                Some(p) => {
                    let due = match &p.cosmetics {
                        Fetch::Pending => false,
                        Fetch::Ready(_) => now.duration_since(p.fetched) >= PLAYER_REFRESH,
                        Fetch::Failed(at) => now.duration_since(*at) >= PLAYER_RETRY,
                    };
                    if due {
                        todo.push(uuid);
                    }
                }
            }
        }
        for uuid in todo {
            let name = self
                .entities
                .values()
                .find(|e| e.uuid == uuid)
                .map(|e| e.name.clone())
                .or_else(|| self.players.get(&uuid).map(|p| p.name.clone()))
                .unwrap_or_default();
            let entry = self.players.entry(uuid).or_insert_with(|| PlayerEntry {
                name: name.clone(),
                cosmetics: Fetch::Pending,
                fetched: now,
                last_drawn: now,
                previous: None,
            });
            if let Fetch::Ready(c) = &entry.cosmetics {
                entry.previous = Some(c.clone());
            }
            entry.cosmetics = Fetch::Pending;
            entry.fetched = now;
            // Testing aid: show another player's cosmetics on yourself (never set in normal play).
            let local = self.entities.values().any(|e| e.uuid == uuid && e.local);
            let name = match std::env::var("COSMETICA_DEBUG_AS") {
                Ok(other) if local && !other.is_empty() => format!("@{other}"),
                _ => name,
            };
            self.submit(Job::Player { uuid, name });
        }
        // Drop players not drawn for a while (their textures go in `gc_textures`).
        self.players.retain(|_, p| now.duration_since(p.last_drawn) < PLAYER_IDLE_DROP);
    }

    /// Force a re-fetch of one player (after the local player changed their outfit).
    pub fn invalidate_player(&mut self, uuid: u128) {
        if let Some(p) = self.players.get_mut(&uuid) {
            p.fetched = Instant::now() - PLAYER_REFRESH;
        }
    }

    pub fn invalidate_all(&mut self) {
        let old = Instant::now() - PLAYER_REFRESH;
        for p in self.players.values_mut() {
            p.fetched = old;
        }
    }

    /// The Home screen's reload button (`AbstractHomeScreen.createTopButtons`: `lookUpGameProfile`
    /// for every player whose cosmetics are loaded). Drops every cached player result and queues a
    /// fresh lookup; the previous look stays on screen until the new one arrives, and the texture
    /// and model caches are untouched, so nothing is re-downloaded that is still in use.
    pub fn reload_all(&mut self) {
        let now = Instant::now();
        let mut jobs = Vec::new();
        for (uuid, p) in self.players.iter_mut() {
            if let Fetch::Ready(c) = &p.cosmetics {
                p.previous = Some(c.clone());
            }
            // `Pending` is what `schedule_players` treats as "a lookup is in flight": only an entry
            // that is queued here can be left that way, so every one of them gets a job below.
            p.cosmetics = Fetch::Pending;
            p.fetched = now;
            jobs.push((*uuid, p.name.clone()));
        }
        for (uuid, name) in jobs {
            self.submit(Job::Player { uuid, name });
        }
    }

    /// Texture URLs still referenced by a known player.
    pub fn referenced_textures(&self) -> HashSet<String> {
        let mut keep = HashSet::new();
        for p in self.players.values() {
            for c in [
                match &p.cosmetics {
                    Fetch::Ready(c) => Some(c),
                    _ => None,
                },
                p.previous.as_ref(),
            ]
            .into_iter()
            .flatten()
            {
                collect_urls(c, &mut keep);
            }
        }
        keep
    }
}

fn collect_urls(c: &PlayerCosmetics, keep: &mut HashSet<String>) {
    for t in [&c.cloak, &c.elytra, &c.icon].into_iter().flatten() {
        keep.insert(t.texture_url.clone());
    }
    if let Some(u) = c.lore.as_ref().and_then(|l| l.icon_url.clone()) {
        keep.insert(u);
    }
    for a in &c.accessories {
        keep.insert(a.texture_url.clone());
    }
}

pub fn store() -> MutexGuard<'static, Store> {
    match store_mutex().lock() {
        Ok(g) => g,
        Err(poisoned) => poisoned.into_inner(),
    }
}

/// Non-blocking access for draw callbacks: skip a frame rather than stall the renderer.
pub fn try_store() -> Option<MutexGuard<'static, Store>> {
    match store_mutex().try_lock() {
        Ok(g) => Some(g),
        Err(std::sync::TryLockError::Poisoned(p)) => Some(p.into_inner()),
        Err(std::sync::TryLockError::WouldBlock) => None,
    }
}

fn store_mutex() -> &'static Mutex<Store> {
    // `store()` and `try_store()` must share one mutex.
    static S: OnceLock<Mutex<Store>> = OnceLock::new();
    S.get_or_init(|| Mutex::new(Store::new()))
}

pub fn fnv64(s: &str) -> u64 {
    let mut h: u64 = 0xcbf2_9ce4_8422_2325;
    for b in s.as_bytes() {
        h ^= *b as u64;
        h = h.wrapping_mul(0x0000_0100_0000_01b3);
    }
    h
}

pub fn uuid_dashed(u: u128) -> String {
    let h = format!("{u:032x}");
    format!("{}-{}-{}-{}-{}", &h[0..8], &h[8..12], &h[12..16], &h[16..20], &h[20..32])
}

pub fn parse_uuid(s: &str) -> Option<u128> {
    let hex: String = s.chars().filter(|c| *c != '-').collect();
    if hex.len() != 32 {
        return None;
    }
    u128::from_str_radix(&hex, 16).ok()
}

// ---------------------------------------------------------------- workers

fn start_workers(cache_dir: Option<PathBuf>) -> Sender<Job> {
    let (tx, rx) = channel::<Job>();
    let rx = Arc::new(Mutex::new(rx));
    if let Some(dir) = &cache_dir {
        let dir = dir.clone();
        std::thread::Builder::new()
            .name("cosmetica-cache-gc".into())
            .spawn(move || prune_disk_cache(&dir))
            .ok();
    }
    for i in 0..WORKERS {
        let rx = rx.clone();
        let cache = cache_dir.clone();
        let _ = std::thread::Builder::new()
            .name(format!("cosmetica-{i}"))
            .spawn(move || worker(rx, cache));
    }
    tx
}

fn worker(rx: Arc<Mutex<Receiver<Job>>>, cache: Option<PathBuf>) {
    let api = Api::new();
    loop {
        let job = {
            let Ok(guard) = rx.lock() else { return };
            match guard.recv() {
                Ok(j) => j,
                Err(_) => return,
            }
        };
        let result = run_job(&api, cache.as_deref(), job);
        store().results.push(result);
    }
}

fn run_job(api: &Api, cache: Option<&std::path::Path>, job: Job) -> JobResult {
    match job {
        Job::Player { uuid, name } => {
            // Offline-mode (version 3) uuids are looked up by name (ApiCosmeticManager.java:96-114).
            let version = ((uuid >> 76) & 0xf) as u8;
            let id = if let Some(forced) = name.strip_prefix('@') {
                forced.to_owned()
            } else if version == 3 && valid_offline_name(&name) {
                name
            } else {
                uuid_dashed(uuid)
            };
            let result = api
                .player(&id)
                .map(|r| r.map(|r| cosmetics::from_response(&r)))
                .map_err(|e| {
                    crate::session::on_api_error(&e);
                    format!("{e:?}")
                });
            JobResult::Player { uuid, result }
        }
        Job::Texture { url, api_frames } => {
            // Huge textures (2048 px capes, tall animation strips) are shrunk here, off the game
            // thread: the GPU's largest texture is often 16384 px and every frame is drawn small.
            let result = fetch_bytes(api, cache, &url).and_then(|b| image::decode(&b)).map(|mut d| {
                if image::is_ui_thumbnail(&url) {
                    // Only the first of each frame's 8 turntable views is shown; this also keeps
                    // tall animated thumbnails (20 frames x 1088 px) under the GPU's size limit.
                    d.image = image::crop_tile_strips(d.image, d.frames, 8);
                }
                d.image = image::downscale_to_width(d.image, 512, d.frames.max(1) * api_frames.max(1));
                d
            });
            JobResult::Texture { url, result }
        }
        Job::Model { url, uv_rotations } => {
            let result = fetch_bytes(api, cache, &url).and_then(|b| {
                let text = String::from_utf8(b).map_err(|e| e.to_string())?;
                model::bake(&text, uv_rotations)
            });
            JobResult::Model { key: (url, uv_rotations), result }
        }
    }
}

fn valid_offline_name(name: &str) -> bool {
    !name.is_empty() && name.len() <= 16 && name.chars().all(|c| c.is_ascii_alphanumeric() || c == '_')
}

/// Downloads through the disk cache: `<cache>/<2 hex>/<16 hex>` keyed by the URL's hash.
fn fetch_bytes(api: &Api, cache: Option<&std::path::Path>, url: &str) -> Result<Vec<u8>, String> {
    let path = cache.map(|c| {
        let h = format!("{:016x}", fnv64(url));
        c.join(&h[0..2]).join(&h)
    });
    if let Some(p) = &path {
        if let Ok(bytes) = std::fs::read(p) {
            // Touch so the 14-day pruning counts it as used.
            let _ = std::fs::File::options()
                .append(true)
                .open(p)
                .and_then(|f| f.set_modified(SystemTime::now()));
            return Ok(bytes);
        }
    }
    let bytes = api.download(url).map_err(|e| format!("{e:?}"))?;
    if let Some(p) = &path {
        if let Some(parent) = p.parent() {
            let _ = std::fs::create_dir_all(parent);
        }
        let tmp = p.with_extension("part");
        if std::fs::write(&tmp, &bytes).is_ok() {
            let _ = std::fs::rename(&tmp, p);
        }
    }
    Ok(bytes)
}

fn prune_disk_cache(dir: &std::path::Path) {
    let Ok(shards) = std::fs::read_dir(dir) else { return };
    let now = SystemTime::now();
    for shard in shards.flatten() {
        let Ok(files) = std::fs::read_dir(shard.path()) else { continue };
        for f in files.flatten() {
            let old = f
                .metadata()
                .and_then(|m| m.modified())
                .ok()
                .and_then(|t| now.duration_since(t).ok())
                .is_some_and(|age| age > DISK_MAX_AGE);
            if old {
                // Cache files are ours and re-downloadable; removing expired ones is the
                // Java ImageCacheManager's documented behaviour.
                let _ = std::fs::remove_file(f.path());
            }
        }
    }
}
