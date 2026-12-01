# Cosmetica for Sunrise: handoff

_Written 2026-12-01 ~08:20 CET. Repo: `~/repository/minecraft/sunrise-cosmetica` (git, branch `master`, HEAD `0763efe`)._

## What this is
An unofficial Rust port of the Java Minecraft mod **Cosmetica** (Cosmetica-cc/Cosmetica-2 branch 26.3, plus its
library `cosmetica-core`) to **Sunrise**, a Minecraft 26.3 client written in Rust. It is a native `.smod` mod that
talks to Cosmetica's **real** servers: API `https://api.cloaks.gg` (the base URL in cosmetica-core's own code), CDN
`https://cdn.cosmetica.cc`, auth `https://auth-1.cosmetica.cc`, plus Mojang's session join.

- Pinned build: Sunrise **Dev `ba1f24e4ad41246b558230aa665539dc768b1287`** (`dev-2026-11-26-ba1f24e`). That is the
  build the owner's `sunrise` profile plays. A new Dev/Nightly needs a re-pin + rebuild, and the mixins must be re-checked.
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
  src/equipment.rs     remote players' armour/parrots (filled by mixins)
  src/settings.rs      local settings.json + /cosmetica commands
  src/mixins/*.rs      [[native.mixin]] helpers (session-offer, remote-equipment x3, skin-page)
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
- Mod tool for this pin: `~/.local/opt/sunrise-mod-tool-ba1f24e/cargo-sunrise-mod` (signature-verified from
  `sdk-ba1f24e…`). Use `tools/smod.sh <check|build>` (adds it to PATH and serialises through `flock`).
- Unit tests: `cd cosmetica && CARGO_BUILD_JOBS=4 cargo test -q` → **208 passed** at HEAD.
- `tools/rebuild.sh`: build `.smod`, copy into profile **Cosmetica Test** (`cosmetica-test`, game dir
  `~/.local/share/sunrise/game/instances/cosmetica-test`), run the launcher's `native-build`. Output:
  `cosmetica/target/sunrise-mod/cosmetica.smod`. Fails with "profile is in use" while that profile's client runs.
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

## Verified in game (screenshots in `~/.hermes/cache/scratch/cosx/`)
- Accessories on other players, hats/shoulder buddies/back bling, animated textures, positions match Cosmetica's renders.
- Capes (incl. HD + animated) and elytras with Cosmetica textures; vanilla cape/wings kept for players without one.
- Player model 0.9375 scale applied (capes/elytras were 6.7 % too big before).
- Gliding/swimming/spin: body tilt applied to accessories, capes, elytras (they used to stay upright).
- Huge textures (e.g. MarlBerry's "shoji" cape 2048x20480) are downscaled instead of refused.
- Hide-with-armour flags work on remote players (helmet hides the hat) via mixins on the equipment packet.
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
- Xvnc `:23` and `:24`.
- Offline test server (pid 571082 launcher, port 25599).
- Signed-in test client: launcher pid 624842, client pid 625269 on `:23`, version `native-ba1f24e-406aeee63b64`.

## Pitfalls learned (also in skill `horizon-trait-mod-dev` → `references/sunrise-player-rendering.md`)
- Layer frame → model space: `scale(0.9375,-0.9375,-0.9375)` then `translate(0,-1.501,0)`, then compose part poses.
  Before that, glide/swim tilts use **positive** X angles (this frame is vanilla's turned 180° about Y).
- Java PoseStack ports: the first call is the outermost matrix factor.
- Uuid/equipment on a client:
  - `EntityRef::uuid` is server-only; map names to uuids through the tab list.
  - `with_equipment` works only for the local player; remote players' equipment comes from the mixins.
- Workers (git worktrees) share `~/.cache/sunrise-mod/work/cosmetica`: always build through `tools/smod.sh`.
- The API's Cloudflare returns 403 to Python's default UA; send a User-Agent.
- Owner rules: delete = Trash (`gio trash`), English replies, GUI tests on private displays only, approvals before
  account/installs. The owner expects full parity — say up front what isn't ported.
