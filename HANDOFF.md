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

## Built, compiled, NOT yet seen in game
The full Java menu set was ported by parallel workers and merged at `0763efe`; none has been opened in game yet:
- **Home** (Java HomeScreen): 3D self preview, name+icon, outfit name, outfit cosmetics list with × remove (confirm),
  `+`, top icon bar (settings / wardrobe / style), Discord + web panel (no open-URL API: copies URL to clipboard + chat).
- **Browse** (BrowseScreen): search, filter/sort, paging, thumbnails, configure panel (offset/mirror/visibility),
  preview on self, Equip (PATCH outfit; creates "My Outfit" if none).
- **Wardrobe** (WardrobeScreen + create/rename/delete/replace-slot dialogs), **Style Nametag** (lore + icon pickers),
  **External capes + cloud settings**.
- **Outfit wheel** (grave key) and **Copy outfit** in the inspector need a signed-in run.
- Skin Customization button → a `skin-page` mixin calls the engine's `open_options_at(false, Page::Skin)`.
  It compiles (5 mixins patched); behaviour unverified.

## In flight at handoff
- A worker (deleg_87ce9872) is fixing `cosmetica/src/ui/home.rs` in worktree `../sunrise-cosmetica-home`
  (branch `menu-home`) to match the owner's Java screenshot
  (`~/.hermes/cache/documents/native-inputs/2687ea58…/dashboard_20261201_072413_7be6e3e3_image_438b88.png`):
  - Cloak/Elytra slide toggle (sets `store().preview_show_elytra`), not slot boxes.
  - The cape row goes in the list with cloak/elytra icons; × removes it via `cloak/elytra = Some(None)`.
  - "Change Outfit" opens the Wardrobe. The second button is vanilla "Skin Customization".
  - `+` calls `browse::open_for`.
  
  When it reports: merge `menu-home` into master, test, commit.
- Other worktrees (`-browse`, `-wardrobe`, `-style`) are merged; remove them with `git worktree remove` (→ Trash)
  when done.

## Next steps
1. Merge the home fix, then `tools/rebuild.sh` and open every menu signed in (`run-test.sh`, Right Shift).
   Compare against the Java screenshot. The owner judges visuals, so send screenshots.
2. Exercise the account actions live on Azael_Nya:
   - remove/add a cosmetic, equip/unequip an outfit
   - create/rename/delete an outfit
   - set lore and icon, toggle cape services
   - the outfit wheel, and copy-outfit from the inspector
   
   **Restore the account afterwards.** The baseline is `~/.hermes/cache/scratch/cosx/self_user.BASELINE.json`: outfit
   "?at" `11bb92d9-…` (copied from MarlBerry), cloak+elytra "shoji" `rRXjp`, accessories Gray Cat Tail `1NJPH` and
   Xiekaii Fenrir ears `m56Y4` (offset 0,7.5,-1.5), icon Classic Halo `Fm6z7`, no lore, cloud settings at defaults
   (Mantle, SkinMC enabled).
3. Verify `cloak: null` in PATCH actually removes a cape on the live API (Java sends `setCloak(null)`).
4. Known gaps to tell the owner:
   - tall hats can overlap the vanilla name (no way to move the name up)
   - no tab-list icons, upside-down or armour-stand outfits (no engine hooks)
   - no drag-rotate of the preview
   - "open website" copies the link instead of opening it
   - no Russian strings (the Java mod has none either); vanilla keys localise
5. Ask before installing into the owner's own `sunrise` profile (shared game dir
   `~/.local/share/sunrise/game/sunrise-native-mods/` + `mod.cosmetica:true` in `sunrise-mods.txt`, then
   `sunrise-launcher native-build --trust-native-code`). Never restart the owner's running client.
6. Cleanup when finished:
   - kill the test processes by PID: Xvnc :23/:24, the offline server, test clients
   - move old `native-ba1f24e-*` builds to the Trash, keeping the owner's current one and any profile's selected one
   - the Cosmetica Test profile: ask the owner first
   
   Earlier I trashed a build that a launcher run record still referenced and had to restore it (`gio trash --restore`).
   Check `launcher/logs/launcher.log` before trashing builds.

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
