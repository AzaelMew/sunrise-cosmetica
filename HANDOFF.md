# Cosmetica for Sunrise: handoff

_Written 2026-12-01 ~08:20 CET. Repo: `~/repository/minecraft/sunrise-cosmetica` (git, branch `master`, HEAD `0763efe`)._

## What this is
An unofficial Rust port of the Java Minecraft mod **Cosmetica** (Cosmetica-cc/Cosmetica-2 branch 26.3, plus its
library `cosmetica-core`) to **Sunrise**, a Minecraft 26.3 client written in Rust. It is a native `.smod` mod that
talks to Cosmetica's **real** servers: API `https://api.cloaks.gg` (the base URL in cosmetica-core's own code), CDN
`https://cdn.cosmetica.cc`, auth `https://auth-1.cosmetica.cc`, plus Mojang's session join.

- Pinned build: Sunrise **Dev `814d486a73389a36d02a4e5b1e04e43edd13a439`** (`dev-2026-12-02-814d486`, the newest
  published Dev as of 2026-12-13). That is the build the owner's `sunrise` profile plays. A new Dev/Nightly needs a
  re-pin (`cargo sunrise-mod pin <sha>`) + rebuild, and the mixins must be re-checked: this build moved the client's
  gameplay into `sunrise_client_gameplay` and closed several old mixin targets (see "Mixin route" below).
- License: Apache-2.0 (from upstream), `NOTICE` credits Cosmetica, `cosmetica/icon.png` is Cosmetica's icon.

## Layout
```
ARCHITECTURE.md        module contracts, verified engine facts (read first)
HANDOFF.md             this file
cosmetica/             the mod project (sunrise-mod.toml, Cargo.toml, src/, assets/)
  src/lib.rs           Hooks impl (layers, name tags, ticks, commands, screen hooks)
  src/store.rs         shared state: players, textures, models, settings, jwt, menu preview
  src/render.rs        player layer: accessories, capes, elytras (model-root frame, glide/swim tilt)
  src/nametag.rs       lore line + icon on name tags
  src/api.rs           all HTTP endpoints + DTOs (ureq, blocking, worker threads)
  src/cosmetics.rs     API response -> PlayerCosmetics (Java PlayerCosmetics rules)
  src/image.rs         PNG/WebP/GIF decode, frame stacking, cape layout, downscale of huge textures
  src/model.rs         Blockbench/block-model bake + accessory transform matrix
  src/cape.rs          vanilla cape/elytra geometry + cape physics
  src/auth.rs, live.rs Cosmetica login (Mojang join + RSA) and the live-update websocket
  src/session.rs       login state machine (opt-in), JWT persisted 0600 in <config>/cosmetica/session.json
  src/equipment.rs     worn armour (read from the frame's `EntityRenderState`) + remote players' parrot slots
  src/settings.rs      local settings.json + /cosmetica commands
  src/mixins/*.rs      [[native.mixin]] helpers (remote-shoulder-parrot, own-shoulders, session-offer, skin-page)
  src/ui/              menus: home, browse, wardrobe(+dialogs), style (nametag), capes (cape services +
                       cloud settings), settings_screen, wheel (outfit wheel), sniper (middle-click inspect),
                       account.rs (shared signed-in user), hooks.rs (dispatch), mod.rs (run_job, Screen enum)
testdata/              real API/CDN fixtures for unit tests (kept OUTSIDE the project so they aren't packed)
tools/                 build + test scripts (below)
work/                  scratch crates the first workers wrote (pure modules; already copied into cosmetica/src)
probe/                 first rendering probe (gitignored)
../cosmetica-ref/      SPEC-protocol.md, SPEC-features.md, SPEC-sunrise.md + cloned Java sources (cosmetica-core, Kupe)
../Cosmetica-2/        Java mod source (branch 26.3)
../sunrise-src/        Sunrise engine checkout at the pinned commit (read-only reference)
```

## Build / install / test
- Mod tool for this pin: `~/.local/opt/sunrise-mod-tool-814d486/cargo-sunrise-mod` (signature-verified from
  `sdk-814d486a73…`). Use `tools/smod.sh <check|build>` (adds it to PATH and serialises through `flock`).
- Unit tests: `cd cosmetica && CARGO_BUILD_JOBS=4 cargo test -q` → **276 passed, 3 ignored** at HEAD.
- `tools/rebuild.sh`: build `.smod`, copy into profile **Cosmetica Test** (`cosmetica-test`, game dir
  `~/.local/share/sunrise/game/instances/cosmetica-test`), run the launcher's `native-build`. Output:
  `cosmetica/target/sunrise-mod/cosmetica.smod`. Fails with "profile is in use" while that profile's client runs.
  The profile's base is switched with `sunrise-launcher switch dev-2026-12-02-814d486 --profile cosmetica-test`
  (it asks on a TTY; run it through `script -qec …` when driving it from an agent shell, and move the untrusted
  `.smod` out first if it refuses to build untrusted code during the switch).
- Test displays: private Xvnc `:23` (1600x900, auth `~/.hermes/cache/scratch/cosx/xauth`) and `:24` (auth `xauth2`).
  Never the owner's desktop. Mute each client's audio (`ctl.sh mute`).
- `tools/run-test.sh` = signed-in client (account **Azael_Nya**, owner-approved for testing) in world `cosprobe` on `:23`,
  control socket `cosx/ctl.sock`; drive with `tools/ctl.sh` (sunrise-ctl).
- Two-player lab (no accounts): local offline server
  `sunrise-launcher server --dir ~/.hermes/cache/scratch/cosx/server …` (online-mode=false, white-list=false,
  port 25599; console commands through the FIFO `cosx/server.in`). `tools/run-offline.sh NAME SLOT`, `scene.sh`,
  `scene-shots.sh SUBJECT PREFIX` (front/back/top shots), `glide-test.sh SUBJECT PREFIX` (elytra glide). Offline
  names pick up that real player's Cosmetica look (e.g. valoeghese, Notch, MarlBerry).
- `COSMETICA_DEBUG_AS=<name>` (test-only) makes the local player use another player's cosmetics;
  `COSMETICA_DEBUG_POSE=1` logs body-part poses. Both are inert unless set. Consider removing before release.

## Mixin route on this pin (`814d486`)
The client's gameplay moved out of `sunrise_client::game` into `sunrise_client_gameplay::game`, and the
mod tool's `pin` reports every old target as `missing`. Four old targets are now *closed* to mixins on this
build (all refused as `E_MIXIN_NOT_REPLACEABLE`: `client_tick_steps`, `apply_set_equipment_packet`,
`apply_set_entity_data_entry`, `remove_entities`, and `apply_packet`/`handle_packet` above them because their
`impl` is `cfg`-gated), so the mod uses these instead:

| need | route on `814d486` |
|---|---|
| worn armour (hide-with-helmet/chest/legs/boots, elytra) | `EntityRenderState::head_equipment()`/`chest_…`/`legs_…`/`feet_…`, read per frame in `render::plan` (elytra = a chest item whose id path is `elytra`, any namespace; keys resolved once in `client_tick_post` via `host.item_keys()` and dropped on `client_resources_reloaded`) |
| parrot on a remote shoulder | HEAD on `sunrise_client_gameplay::game::client_side::remote_mob_data::apply` (`m: &mut Mob`, `values`), keyed by `m.core.id` (the network id) |
| parrot on your own shoulder | the own player is not in the mob index, so `apply` never sees it: HEAD on `finish_render_frame` reads `game.client.remote`'s `own_shoulders` and `entity_id` each frame (`own_shoulders.rs`) |
| forgetting a removed entity | the `entity_leave_level` hook (now both-sided, so only `HostSide::Client` is acted on; the client fires it per dropped tracked entity with the network id) |
| the Minecraft session + opening a vanilla options page | HEAD on `sunrise_client_gameplay::game::native_hooks::render_frame_post::crate::game::ClientGame<'_>::finish_render_frame` (once per rendered frame, menus included, `&mut self`) |

Other API drift fixed at the same time: `create_dynamic_texture` gained `mip_levels` (pass `1`),
`screen_*` input hooks take `&mut dyn ClientHost` (render/init hooks stay `&dyn`), and
`ButtonState.label` became `.message`. The full migration guide is in the engine checkout:
`docs/modding/src/how-to/native-mods/17-moving-to-the-gameplay-crates.md`.

## Verified in game (screenshots in `~/.hermes/cache/scratch/cosx/`)
- On Dev `814d486` (build `native-814d486-e0eb974303d7`, checked 2026-12-13): the signed-in client loads the mod
  (`[Cosmetica] restored the Cosmetica session`, `live updates connected`), own cosmetics draw in third person
  (cat ears, cape, tail), the pause menu's "Cosmetica..." button opens Home with the 3D preview, outfit name,
  Cloak/Elytra switch and the accessory rows (screenshots `f5.png`, `home.png`).
- Accessories on other players, hats/shoulder buddies/back bling, animated textures, positions match Cosmetica's renders.
- Capes (incl. HD + animated) and elytras with Cosmetica textures; vanilla cape/wings kept for players without one.
- Player model 0.9375 scale applied (capes/elytras were 6.7 % too big before).
- Gliding/swimming/spin: body tilt applied to accessories, capes, elytras (they used to stay upright).
- Huge textures (e.g. MarlBerry's "shoji" cape 2048x20480) are downscaled instead of refused.
- Hide-with-armour flags work on remote players (helmet hides the hat): on `814d486` they come from the frame's render state.
- Name tags: lore line with icon + background above the name, icon left of the name, prefix/suffix.
- Settings screen + pause/Options "Cosmetica..." button; middle-click inspector with real cosmetic names.
- **Sign-in works live** (Mojang join → Cosmetica verify → JWT → live websocket "connected"); own cosmetics show.
  A live bug was fixed: `premiumRenewPlan` comes as a number.

## Opened in game, signed in as Azael_Nya (screenshots in `~/.hermes/cache/scratch/cosx/`)
All Java menus are now opened and exercised against the real API; the state below is what a
fresh build at `297fc3b` does.

- **Home**: top bar as Java (`createTopButtons`: gear, external capes, lore; Discord + reload on
  the right), footer = Done + web panel (`MenuEndSelection`). 3D self preview, nametag icon,
  outfit name, Cloak/Elytra switch, cape row with cloak/elytra icons, accessory rows, `+`.
  Verified live: the row's × → "Confirm Deletion" → cape cleared on the server
  (`cloak: null` in `PATCH /outfits/{id}` works; accessories left untouched, as Java).
- **Browse**: search, filter/sort, 50 pages of results, thumbnails, configure panel (mirror,
  offsets, cape Cloak/Elytra toggles now only for the cape's own flags, visibility options),
  Equip. Verified live: equipping "Ginger Wings" (flags = elytra only) set the outfit's elytra
  and left the cloak alone.
- **Wardrobe**: outfit grid with Java's layout, New/Rename/Delete dialogs. Verified live:
  created an outfit (PUT /outfits) and deleted it again through the tile cross + confirm.
- **Outfit wheel** (grave, hold): sectors, page label, thumbnails, barrier centre. Verified live:
  equipping from a sector changed the account's outfit, and back again.
- **Style Nametag, Settings, External capes**: screens draw with Java's rows/description text;
  not yet exercised end to end (lore/icon writes, cape-service toggles).
- **Skin Customization** button: closes our screen and a `skin-page` mixin calls the engine's
  `open_options_at(false, Page::Skin)`; compiles, not yet seen.
- **Menus share one background blur/dim** (`hooks::screen_render_pre`), and Done/Escape walk the
  Kupe parent chain (`ui::back`), so Wardrobe → Done → Home works.

### Known gap: cosmetics on the player inside a menu
The engine's GUI entity path (`gui_entity.rs`, `HudBatch`) draws every vertex with GUI-atlas UVs,
so a mod's dynamic textures come out as garbage there (menu pixels on a cape). Until the preview
overlay lands, a screen's copy of a player gets the stock cape/wings only (`render.rs` early
return) and the menus' previews show no Cosmetica items. In-world rendering is unaffected.

## In flight at handoff
- A worker (`gui-preview` worktree, branch of that name, deleg_95010869) software-renders the
  cosmetics over the GUI preview: capture the layer quads, project with the engine's GUI matrix,
  CPU rasterise with the body as depth-only occluders, upload one dynamic texture, blit it over
  the preview. When it reports: merge, rebuild, and check Home/Browse/Wardrobe/Style previews.
- Merged already: Settings/capes screens, Home bars, wheel centre (`b12c719`, `77511e6`).

## Next steps
0. `ISSUES.md` holds the two open bugs the owner wants tracked: cosmetics missing on the menus'
   3D preview, and the preview should turn by dragging (not follow the mouse).
1. Merge `gui-preview`, then re-check every preview signed in and compare with the Java screenshots.
2. Exercise the rest live on Azael_Nya: Style lore + icon write, cape-service toggles, rename an
   outfit, copy-outfit from the sniper, the accessory options editor (not ported yet).
   **Restore the account afterwards** — see the baseline below.
3. Remaining Java-screen gaps: accessory options editor from a Home row (Java's
   `AccessoryOptions`), ReplaceOutfitSlot reaching the sniper, drag-reorder of cape services.
4. Ask before installing into the owner's own `sunrise` profile (shared game dir
   `~/.local/share/sunrise/game/sunrise-native-mods/` + `mod.cosmetica:true` in `sunrise-mods.txt`,
   then `sunrise-launcher native-build --trust-native-code`). Never restart his running client.
   His game is on the 06:13 build until then, which predates the 0.9375 scale fix (that is why his
   cat ears sat too high/wide) and the glide fix.
5. Cleanup when finished: kill the test processes by PID (Xvnc :23/:24, the offline server, test
   clients); trash old `native-ba1f24e-*` builds but check `launcher/logs/launcher.log` first (a
   trashed build a run record still references makes `play` fail; `gio trash --restore` fixes it);
   ask before touching the Cosmetica Test profile.

### Account baseline (self_user.NOW.json in the scratch dir)
Azael_Nya: outfit **"My first outfit"** `84b78e42-57fb-432d-998d-f39c9a40191b` (public), cloak +
elytra **Bombies Pink Cat** `nMlOu`, accessories **Black-footed Cat Tail** `5HTTl` (offset 0,6,2)
and **Black Cat hears** `4lFsn` (offset 0,8,0), second outfit "?at" `11bb92d9-…`. Icon Classic
Halo, no lore. Restore with
`PATCH https://api.cloaks.gg/outfits/<id> {"cloak":"nMlOu","elytra":"nMlOu"}` plus the accessory
list when a test changed it; `ctl` clicks land on GUI pixels × 2 (the window is 640x360 GUI,
1280x720 px) and `tools/xclick.sh X Y` clicks a window pixel.

## Running right now (scratch, mine)
- Nothing: the 2026-12-13 check closed its Xvnc `:23` and test client. The stale PIDs listed in earlier handoffs
  (offline server, `:24`) are gone.

## Test-profile / owner-profile state (2026-12-13)
- `cosmetica-test` is on base `dev-2026-12-02-814d486` and plays native build `native-814d486-e0eb974303d7`
  (`native-mods.json`: base `dev-2026-12-02-814d486`, `left_out: []`, mod `cosmetica` + `sunrise_patch`).
- The owner's own `sunrise` profile is on base `dev-2026-12-02-814d486` and now plays
  `native-814d486-e0eb974303d7` (`left_out: []`, mod `cosmetica`); the owner approved installing it on 2026-12-13.
  Its shared `game/sunrise-native-mods/cosmetica.smod` matches the built artifact (sha256 `d21c7c0a…`) and
  `game/sunrise-mods.txt` carries `mod.cosmetica:true` again — the game drops that line when no build lists the mod,
  so re-add it after any base change. `mod.draimhorizon:true` is still missing from the same file (a separate mod,
  not touched here).

## Pitfalls learned (also in skill `horizon-trait-mod-dev` → `references/sunrise-player-rendering.md`)
- Layer frame → model space: `scale(0.9375,-0.9375,-0.9375)` then `translate(0,-1.501,0)`, then compose part poses.
  Before that, glide/swim tilts use **positive** X angles (this frame is vanilla's turned 180° about Y).
- Java PoseStack ports: the first call is the outermost matrix factor.
- Uuid/equipment on a client:
  - `EntityRef::uuid` is server-only; map names to uuids through the tab list.
  - `with_equipment` works only for the local player; everyone's worn armour comes from `EntityRenderState` (`equipment::worn`).
- Workers (git worktrees) share `~/.cache/sunrise-mod/work/cosmetica`: always build through `tools/smod.sh`.
- The API's Cloudflare returns 403 to Python's default UA; send a User-Agent.
- Owner rules: delete = Trash (`gio trash`), English replies, GUI tests on private displays only, approvals before
  account/installs. The owner expects full parity — say up front what isn't ported.
