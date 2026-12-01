//! The settings view (Java `gui/CosmeticaSettingsScreen.java`), drawn on the mod screen.
//!
//! Java's screen is built from `DISPLAY_SETTINGS`: the `CLIENT_SETTINGS` (`TOGGLE_OUTFIT_WHEEL`,
//! `SHOW_OWN_NAMETAG`, `USE_CLOUD_SETTINGS`) and, once the own user has loaded so the server's
//! settings are known, the eight `API_SETTINGS` rows. Each row is a `SettingBlock`
//! (`CosmeticaSettingsScreen.java:198-244`): the setting's name on the left and its controller
//! (a `CycleButton`, 100 wide) on the right, with the value's `§7` description below and 50 px of
//! row height when there is one. Blocks are `screen(50, 0)` wide (at least 200), one per line,
//! centred, inside a scrolling column with a `MenuEndSelection` footer; the screen title sits 15 px
//! down, like every Kupe `Screen`.
//!
//! The cloud rows save through [`super::cloud_settings`] (`POST /settings/cloud`, only the changed
//! fields, exactly as `updateCloudSettings` does). The client rows are local: they flip
//! `store().settings` and write `<config>/cosmetica/settings.json` straight away (Java saves
//! `cosmetica.properties` on unmount; saving on every press is the same guarantee).
//!
//! Java has no settings this port lacks, but this port has local toggles Java keeps elsewhere
//! (capes, accessories, hats, lore, icons, prefixes, own cosmetics, vanilla capes) and the sign-in
//! state. They follow in a section of their own titled "Sunrise port" so nothing that worked before
//! is lost and Java's list keeps its shape and order.

use super::cloud_settings::{self, CloudValues, Field, FIELDS as API_FIELDS};
use super::{account, hooks, menu_end, save_settings, try_ui, ui};
use crate::settings::FIELDS as LOCAL_FIELDS;
use crate::store::store;
use mod_api::client::widgets::ScreenWidgets;
use mod_api::*;
use std::sync::{Mutex, MutexGuard, OnceLock};

const TEXT: u32 = 0xFF_FF_FF_FF;
const TEXT_DESC: u32 = 0xFF_A0_A0_A0;
const HEADING: u32 = 0xFF_C8_C8_C8;

/// The content padding (`PADDING fixed(new Margins(20, 0))` on the screen's outer Div).
const PAD_X: f32 = 20.0;
/// `SettingBlock`: `HEIGHT fixedSize(50)` when it has a description.
const BLOCK_DESC_H: f32 = 50.0;
/// A block without a description is its 20 px display row.
const BLOCK_H: f32 = 22.0;
/// The "Sunrise port" heading before the port's own rows.
const HEADING_H: f32 = 26.0;
/// The controller (`tag("controller")`: `WIDTH fixed(OptionalInt.of(100))`).
const CONTROL_W: f32 = 100.0;
/// Every row is one block, and the screen title label takes the space above the column.
const CONTENT_TOP: f32 = 34.0;

// Java's strings (`en_us.json`), with the `§7` removed for the description lines.
const WHEEL_NAME: &str = "Outfit Wheel";
const WHEEL_ON: &str = "Toggle";
const WHEEL_OFF: &str = "Hold";
const OWN_NAMETAG_NAME: &str = "Show Own Nametag";
const OWN_NAMETAG_ON: &str = "You will see your own nametag in third-person (F5) view.";
const OWN_NAMETAG_OFF: &str = "Your nametag will be hidden in third-person (F5) view.";
const USE_CLOUD_NAME: &str = "Use Cloud Settings";
/// `setting.cosmetica.useCloudSettings.false.description`: the row only appears while the modpack
/// owns the settings (`USE_CLOUD_ON` is the "Yes" state, which needs the pack's id to detect).
const USE_CLOUD_OFF: &str = "Your current cosmetica settings are curated by the modpack author.";
/// `tooltip.cosmetica.modpack_managed`.
const MODPACK_MANAGED: &str = "This setting is currently being managed by your modpack";
/// `tooltip.cosmetica.updatingSettings`.
const UPDATING: &str = "Updating Settings...";
/// The port-only section's heading.
const PORT_HEADING: &str = "Sunrise port";

// --------------------------------------------------------------------------- model

/// What the rows show, copied out of the stores so the layout is pure.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Values {
    toggle_outfit_wheel: bool,
    show_own_nametag: bool,
    signed_in: bool,
    /// The account's settings have arrived (`GET /users`), so `DISPLAY_SETTINGS` has the API rows.
    settings_ready: bool,
    /// The server says the active settings are the modpack's (`Settings.kind == "local"`).
    managed: bool,
    cloud: CloudValues,
    /// A cloud save is in flight.
    busy: bool,
}

impl Default for Values {
    fn default() -> Self {
        Self {
            toggle_outfit_wheel: false,
            show_own_nametag: true,
            signed_in: false,
            settings_ready: false,
            managed: false,
            cloud: CloudValues::default(),
            busy: false,
        }
    }
}

/// What a press on a row's controller does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Hit {
    Wheel,
    OwnNametag,
    UseCloud,
    Api(Field),
    /// Index into [`LOCAL_FIELDS`].
    Local(usize),
    Account,
}

/// One line of the screen: a section heading, or a setting block.
#[derive(Clone, Debug)]
struct Row {
    block: [f32; 4],
    /// The controller's box; `None` on a heading.
    control: Option<[f32; 4]>,
    label: String,
    description: Option<String>,
    /// The controller's text (`Yes`, `No`, `Toggle`, `Hold`, `On`, `Off`, `Sign in`, ...).
    control_label: String,
    /// The controller cannot be pressed (modpack-managed, owned by a parent setting, or busy).
    locked: bool,
    /// A tooltip explaining why it cannot be pressed.
    locked_tooltip: Option<&'static str>,
    hit: Option<Hit>,
    heading: bool,
}

impl Row {
    fn heading(label: &str, rect: [f32; 4]) -> Self {
        Self {
            block: rect,
            control: None,
            label: label.to_owned(),
            description: None,
            control_label: String::new(),
            locked: false,
            locked_tooltip: None,
            hit: None,
            heading: true,
        }
    }
}

/// A setting block's width: Java's `WIDTH screen(50, 0)` and `MIN_WIDTH fixedSize(200)`, inside the
/// screen's 20 px padding.
fn block_width(screen_w: f32) -> f32 {
    (screen_w * 0.5)
        .max(200.0)
        .min((screen_w - 2.0 * PAD_X).max(120.0))
}

/// One setting block to place: the label, its description, the controller's text and behaviour.
struct Spec {
    label: String,
    description: Option<String>,
    control: String,
    locked: bool,
    tooltip: Option<&'static str>,
    hit: Hit,
}

/// Place one block at `*y` and advance it (`SettingBlock`: the display row, then the description).
fn push_block(out: &mut Vec<Row>, bx: f32, block_w: f32, y: &mut f32, spec: Spec) {
    let height = if spec.description.is_some() {
        BLOCK_DESC_H
    } else {
        BLOCK_H
    };
    out.push(Row {
        block: [bx, *y, block_w, height],
        control: Some([bx + block_w - CONTROL_W, *y + 1.0, CONTROL_W, 20.0]),
        label: spec.label,
        description: spec.description,
        control_label: spec.control,
        locked: spec.locked,
        locked_tooltip: spec.tooltip,
        hit: Some(spec.hit),
        heading: false,
    });
    *y += height;
}

/// Every row, positioned inside `area` and scrolled by `scroll`.
fn rows(area: [f32; 4], values: &Values, local_on: &[bool], scroll: f32) -> Vec<Row> {
    let block_w = block_width(area[2] + 2.0 * PAD_X);
    let bx = area[0] + area[2] / 2.0 - block_w / 2.0;
    let mut y = area[1] - scroll;
    let mut out = Vec::with_capacity(6 + API_FIELDS.len() + LOCAL_FIELDS.len());

    // `CLIENT_SETTINGS`: the wheel, the own nametag, and the modpack-managed cloud switch.
    push_block(
        &mut out,
        bx,
        block_w,
        &mut y,
        Spec {
            label: WHEEL_NAME.to_owned(),
            description: None,
            control: if values.toggle_outfit_wheel { WHEEL_ON } else { WHEEL_OFF }.to_owned(),
            locked: false,
            tooltip: None,
            hit: Hit::Wheel,
        },
    );
    push_block(
        &mut out,
        bx,
        block_w,
        &mut y,
        Spec {
            label: OWN_NAMETAG_NAME.to_owned(),
            description: Some(
                if values.show_own_nametag {
                    OWN_NAMETAG_ON
                } else {
                    OWN_NAMETAG_OFF
                }
                .to_owned(),
            ),
            control: yes_no(values.show_own_nametag),
            locked: false,
            tooltip: None,
            hit: Hit::OwnNametag,
        },
    );
    if values.managed {
        // `USE_CLOUD_SETTINGS` is only in the list when a modpack manages the settings
        // (`readModpackSettings` unhides it). The server's `local` profile means the user is *not*
        // on cloud settings, so it reads "No"; pressing it drops the modpack profile
        // (`cloud_settings::use_cloud_settings`, Java's empty `setCloud`). The "Yes" state (a
        // modpack id but cloud settings chosen) is indistinguishable from here: neither the id nor
        // `pack_settings.json` reaches this client.
        push_block(
            &mut out,
            bx,
            block_w,
            &mut y,
            Spec {
                label: USE_CLOUD_NAME.to_owned(),
                description: Some(USE_CLOUD_OFF.to_owned()),
                control: yes_no(false),
                locked: values.busy,
                tooltip: values.busy.then_some(UPDATING),
                hit: Hit::UseCloud,
            },
        );
    }

    // `API_SETTINGS`, once the own user has loaded: Java sets `DISPLAY_SETTINGS` to
    // `CLIENT_SETTINGS + API_SETTINGS` in `updateSettings`, i.e. only when the server's settings are
    // known (and back to `CLIENT_SETTINGS` when they are not).
    if values.signed_in && values.settings_ready {
        for def in API_FIELDS {
            let on = values.cloud.value(def.field);
            let locked = values.managed || values.cloud.locked(def.field);
            push_block(
                &mut out,
                bx,
                block_w,
                &mut y,
                Spec {
                    label: def.name.to_owned(),
                    description: Some((if on { def.on } else { def.off }).to_owned()),
                    control: yes_no(on),
                    locked,
                    tooltip: values.managed.then_some(MODPACK_MANAGED),
                    hit: Hit::Api(def.field),
                },
            );
        }
    }

    // The port's own toggles, kept reachable in their own section.
    out.push(Row::heading(PORT_HEADING, [bx, y, block_w, HEADING_H]));
    y += HEADING_H;
    for (index, (_, description, _)) in LOCAL_FIELDS.iter().enumerate() {
        let on = local_on.get(index).copied().unwrap_or_default();
        push_block(
            &mut out,
            bx,
            block_w,
            &mut y,
            Spec {
                label: capitalised(description),
                description: None,
                control: if on { "On" } else { "Off" }.to_owned(),
                locked: false,
                tooltip: None,
                hit: Hit::Local(index),
            },
        );
    }
    push_block(
        &mut out,
        bx,
        block_w,
        &mut y,
        Spec {
            label: "Account".to_owned(),
            description: Some(
                if values.signed_in {
                    "Signed in to Cosmetica."
                } else {
                    "Sign in to wear your outfits; everyone's cosmetics still render."
                }
                .to_owned(),
            ),
            control: if values.signed_in {
                "Sign out".to_owned()
            } else {
                "Sign in".to_owned()
            },
            locked: false,
            tooltip: None,
            hit: Hit::Account,
        },
    );

    out
}

fn yes_no(on: bool) -> String {
    if on { "Yes" } else { "No" }.to_owned()
}

/// `"capes and elytras"` → `"Capes and elytras"`, as the Java labels capitalise their first word.
fn capitalised(text: &str) -> String {
    let mut out = text.to_owned();
    if let Some(first) = out.get_mut(0..1) {
        first.make_ascii_uppercase();
    }
    out
}

/// Height of everything, description rows included.
fn content_height(values: &Values) -> f32 {
    let mut height = BLOCK_H + BLOCK_DESC_H;
    if values.managed {
        height += BLOCK_DESC_H;
    }
    if values.signed_in && values.settings_ready {
        height += API_FIELDS.len() as f32 * BLOCK_DESC_H;
    }
    height += HEADING_H
        + LOCAL_FIELDS.len() as f32 * BLOCK_H
        + BLOCK_DESC_H;
    height
}

/// The scrolling column: inside the screen's padding, below the title, above the footer.
fn content_area(rect: [f32; 4]) -> [f32; 4] {
    let [x, y, w, h] = rect;
    let (done, _) = menu_end::rects(rect);
    let top = y + CONTENT_TOP;
    [
        x + PAD_X,
        top,
        (w - 2.0 * PAD_X).max(80.0),
        (done[1] - 6.0 - top).min(h - CONTENT_TOP - 8.0).max(40.0),
    ]
}

fn max_scroll(area: [f32; 4], values: &Values) -> f32 {
    (content_height(values) - area[3]).max(0.0)
}

fn clamp_scroll(area: [f32; 4], values: &Values, scroll: f32) -> f32 {
    scroll.clamp(0.0, max_scroll(area, values))
}

// --------------------------------------------------------------------------- state

struct View {
    scroll: f32,
    /// A sign-in (`Some(true)`) or sign-out (`Some(false)`) asked for by a press; run on the next
    /// tick, because the mouse hook has no mutable host.
    pending_account: Option<bool>,
}

fn cell() -> &'static Mutex<View> {
    static V: OnceLock<Mutex<View>> = OnceLock::new();
    V.get_or_init(|| {
        Mutex::new(View {
            scroll: 0.0,
            pending_account: None,
        })
    })
}

fn state() -> MutexGuard<'static, View> {
    match cell().lock() {
        Ok(g) => g,
        Err(p) => p.into_inner(),
    }
}

/// The current values, read on the client thread only.
fn values() -> Values {
    let (toggle_outfit_wheel, show_own_nametag) = {
        let st = store();
        (st.settings.toggle_outfit_wheel, st.settings.show_own_nametag)
    };
    Values {
        toggle_outfit_wheel,
        show_own_nametag,
        signed_in: account::signed_in(),
        settings_ready: cloud_settings::ready(),
        managed: cloud_settings::modpack_managed(),
        cloud: cloud_settings::values(),
        busy: cloud_settings::busy(),
    }
}

fn local_on() -> Vec<bool> {
    let mut st = store();
    LOCAL_FIELDS
        .iter()
        .map(|(_, _, get)| *get(&mut st.settings))
        .collect()
}

// --------------------------------------------------------------------------- view contract

/// Mount Java's Done footer (the web-panel icon is painted and hit-tested by this view).
pub fn init_widgets(
    _host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    widgets: &mut dyn ScreenWidgets,
) {
    menu_end::add_done(screen, widgets);
}

pub fn tick(host: &mut dyn ClientHost) {
    menu_end::tick(host);
    let pending = state().pending_account.take();
    match pending {
        Some(true) => {
            let line = hooks::request_login(host);
            ui().note(line);
        }
        Some(false) => {
            let line = hooks::request_logout(host);
            ui().note(line);
        }
        None => {}
    }
    if account::signed_in() {
        // Make sure the own user is known so the API rows can appear (`DISPLAY_SETTINGS`).
        account::refresh(false);
    }
    cloud_settings::tick();
}

pub fn draw(_host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>) {
    let [x, y, w, h] = screen.rect;
    let values = values();
    let local = local_on();
    let area = content_area(screen.rect);
    let scroll = clamp_scroll(area, &values, state().scroll);

    // The blurred, dimmed world behind is drawn for every Cosmetica menu by
    // `hooks::screen_render_pre`.
    menu_end::centred(
        draw,
        "Cosmetica Settings",
        x + w / 2.0,
        y + 15.0,
        TEXT,
        true,
    );

    let rows = rows(area, &values, &local, scroll);
    // A locked row's tooltip is drawn after the scissor so it is not cut off (Java's tooltips are
    // hover-based and show on disabled buttons too).
    let mut locked_tooltip: Option<&'static str> = None;
    let _ = draw.with_scissor(area, &mut |clipped| {
        for row in &rows {
            if row.block[1] + row.block[3] <= area[1]
                || row.block[1] >= area[1] + area[3]
            {
                continue;
            }
            if row.heading {
                clipped.text(
                    &row.label,
                    [row.block[0], row.block[1] + 8.0],
                    HEADING,
                    true,
                );
                continue;
            }
            // `setting-display`: the name on the left, the controller on the right.
            let label = menu_end::elide(
                &*clipped,
                &row.label,
                row.block[2] - CONTROL_W - 8.0,
            );
            clipped.text(
                &label,
                [row.block[0], row.block[1] + 6.0],
                TEXT,
                true,
            );
            if let Some(control) = row.control {
                let over = menu_end::contains(control, screen.mouse);
                menu_end::draw_button(
                    clipped,
                    control,
                    &row.control_label,
                    !row.locked,
                    over && !row.locked,
                );
                if over {
                    if let Some(line) = row.locked_tooltip {
                        locked_tooltip = Some(line);
                    }
                }
            }
            // `setting-description`: the current value's `§7` explanation under the display row. Java's
            // `Label` wraps at the block width (`TEXT_WRAP` `percent(100, 0)`) inside a 50 px block.
            if let Some(description) = &row.description {
                for (index, line) in menu_end::wrap(&*clipped, description, row.block[2], 3)
                    .iter()
                    .enumerate()
                {
                    clipped.text(
                        line,
                        [row.block[0], row.block[1] + 21.0 + index as f32 * 9.0],
                        TEXT_DESC,
                        false,
                    );
                }
            }
        }
    });
    if let Some(line) = locked_tooltip {
        let _ = draw.gui_tooltip(&[Text::literal(line)], screen.mouse);
    }

    // The column's scrollbar, outside the rows (`ScrollbarPosition.OUTSIDE`).
    let total = max_scroll(area, &values);
    if total > 0.0 {
        let track = [area[0] + area[2] + 4.0, area[1], 3.0, area[3]];
        draw.fill(track, 0x40_FF_FF_FF);
        let frac = area[3] / content_height(&values).max(1.0);
        let handle_h = (area[3] * frac).max(12.0);
        let pos = (scroll / total).clamp(0.0, 1.0);
        draw.fill(
            [
                track[0],
                track[1] + (area[3] - handle_h) * pos,
                3.0,
                handle_h,
            ],
            0xA0_FF_FF_FF,
        );
    }

    // The last result line, above the footer.
    let status = try_ui().and_then(|u| u.status.as_ref().map(|(line, _)| line.clone()));
    if let Some(line) = status {
        menu_end::centred(draw, &line, x + w / 2.0, y + h - 46.0, 0xFF_FF_FF_AA, false);
    }
    // The footer last, so its tooltip is not painted over by the rows.
    menu_end::draw(draw, screen, values.signed_in);
}

pub fn click(
    _host: &dyn ClientHost,
    screen: &ScreenView<'_>,
    button: i32,
) -> bool {
    if button != 0 {
        return false;
    }
    if menu_end::click(screen, button) {
        return true;
    }
    let values = values();
    let local = local_on();
    let area = content_area(screen.rect);
    let scroll = clamp_scroll(area, &values, state().scroll);
    for row in rows(area, &values, &local, scroll) {
        let Some(control) = row.control else { continue };
        if !menu_end::contains(control, screen.mouse) {
            continue;
        }
        if row.locked {
            return true;
        }
        match row.hit {
            Some(Hit::Wheel) => {
                let mut st = store();
                st.settings.toggle_outfit_wheel = !st.settings.toggle_outfit_wheel;
                drop(st);
                save_settings();
            }
            Some(Hit::OwnNametag) => {
                let mut st = store();
                st.settings.show_own_nametag = !st.settings.show_own_nametag;
                drop(st);
                save_settings();
            }
            Some(Hit::UseCloud) => cloud_settings::use_cloud_settings(),
            Some(Hit::Api(field)) => cloud_settings::flip(field),
            Some(Hit::Local(index)) => {
                let mut st = store();
                if let Some((_, _, get)) = LOCAL_FIELDS.get(index) {
                    let value = get(&mut st.settings);
                    *value = !*value;
                }
                drop(st);
                save_settings();
            }
            Some(Hit::Account) => {
                // The mouse hook has no mutable host: queue the session change for `tick`.
                state().pending_account = Some(!account::signed_in());
            }
            None => {}
        }
        return true;
    }
    false
}

pub fn scroll(screen: &ScreenView<'_>, delta: f64) -> bool {
    if delta == 0.0 {
        return false;
    }
    let values = values();
    let area = content_area(screen.rect);
    let max = max_scroll(area, &values);
    if max <= 0.0 {
        return false;
    }
    let mut s = state();
    s.scroll = (s.scroll - delta.signum() as f32 * 24.0).clamp(0.0, max);
    true
}

/// Java's `unmount`: save the local rows, then push the cloud rows (`saveLocalSettings` and
/// `updateCloudSettings`). This view already saves each press, so only Escape's own close needs the
/// hook; nothing is consumed here (`Screen.keyPressed` closes on Escape).
pub fn key(_host: &dyn ClientHost, _key: &str) -> bool {
    false
}

// --------------------------------------------------------------------------- tests

#[cfg(test)]
mod tests {
    use super::*;

    fn values() -> Values {
        Values::default()
    }

    fn local() -> Vec<bool> {
        vec![true; LOCAL_FIELDS.len()]
    }

    #[test]
    fn blocks_are_half_the_screen_wide_and_centred() {
        for [w, h] in [[320.0, 240.0], [480.0, 270.0], [960.0, 540.0]] {
            let rect = [0.0, 0.0, w, h];
            let area = content_area(rect);
            let blocks = rows(area, &values(), &local(), 0.0);
            let block = &blocks[0];
            assert!(block.block[2] >= 200.0);
            assert!(block.block[2] <= w);
            assert!(
                ((block.block[0] + block.block[2] / 2.0) - w / 2.0).abs() < 0.001,
                "blocks are centred on the screen"
            );
            // The controller is the 100 px box at the block's right edge.
            let control = block.control.expect("controller");
            assert_eq!(control[2], 100.0);
            assert!((control[0] + control[2] - (block.block[0] + block.block[2])).abs() < 0.001);
            assert!(control[0] > block.block[0]);
        }
    }

    #[test]
    fn java_rows_come_first_in_java_order() {
        let area = content_area([0.0, 0.0, 480.0, 270.0]);
        let blocks = rows(area, &values(), &local(), 0.0);
        assert_eq!(blocks[0].label, "Outfit Wheel");
        assert_eq!(blocks[0].control_label, "Hold");
        assert!(blocks[0].description.is_none());
        assert_eq!(blocks[1].label, "Show Own Nametag");
        assert_eq!(blocks[1].control_label, "Yes");
        assert!(blocks[1].description.is_some());
        // Signed out: no cloud rows, and the port section follows the client rows.
        let heading = blocks
            .iter()
            .position(|row| row.heading)
            .expect("the Sunrise port heading");
        assert_eq!(blocks[heading].label, PORT_HEADING);
        assert_eq!(heading, 2);
        assert_eq!(blocks[heading + 1].label, "Cosmetica capes and elytras");
        assert_eq!(blocks.last().expect("account row").label, "Account");
        assert_eq!(blocks.last().expect("account row").control_label, "Sign in");
    }

    #[test]
    fn signed_in_shows_the_api_rows_and_a_managed_account_the_cloud_switch() {
        let area = content_area([0.0, 0.0, 480.0, 270.0]);
        let mut values = values();
        values.signed_in = true;
        values.settings_ready = true;
        let blocks = rows(area, &values, &local(), 0.0);
        // wheel, nametag, 8 api rows, heading, 9 local rows, account
        assert_eq!(blocks.len(), 2 + API_FIELDS.len() + 1 + LOCAL_FIELDS.len() + 1);
        assert_eq!(blocks[2].label, "Show Accessories");
        assert_eq!(blocks[2].control_label, "Yes");
        let heading = blocks.iter().position(|row| row.heading).expect("heading");
        assert_eq!(heading, 2 + API_FIELDS.len());

        // A modpack-managed account gets the cloud switch right after the two client rows.
        values.managed = true;
        let blocks = rows(area, &values, &local(), 0.0);
        assert_eq!(blocks[2].label, "Use Cloud Settings");
        assert_eq!(blocks[2].control_label, "No");
        assert!(!blocks[2].locked);
        // The API rows are read-only then, with Java's modpack tooltip.
        let api = blocks
            .iter()
            .find(|row| row.label == "Show Accessories")
            .expect("api row");
        assert!(api.locked);
        assert_eq!(api.locked_tooltip, Some(MODPACK_MANAGED));
    }

    #[test]
    fn a_dependent_row_is_locked_when_its_parent_is_off() {
        let area = content_area([0.0, 0.0, 480.0, 270.0]);
        let mut values = values();
        values.signed_in = true;
        values.settings_ready = true;
        values.cloud.show_icons = false;
        let blocks = rows(area, &values, &local(), 0.0);
        let special = blocks
            .iter()
            .find(|row| row.label == "Show Special Icons")
            .expect("row");
        assert!(special.locked);
        assert_eq!(special.control_label, "No");
        let icons = blocks
            .iter()
            .find(|row| row.label == "Show Icons")
            .expect("row");
        assert!(!icons.locked, "the parent itself stays pressable");
    }

    #[test]
    fn rows_never_overlap_and_the_list_scrolls_to_its_end() {
        let area = content_area([0.0, 0.0, 480.0, 270.0]);
        let values = values();
        let blocks = rows(area, &values, &local(), 0.0);
        for pair in blocks.windows(2) {
            assert!(pair[0].block[1] + pair[0].block[3] <= pair[1].block[1]);
        }
        let height = content_height(&values);
        let last = blocks.last().expect("last");
        assert!((height - (last.block[1] + last.block[3] - area[1])).abs() < 0.001);
        assert!(max_scroll(area, &values) > 0.0, "the list is taller than the screen");
        assert_eq!(clamp_scroll(area, &values, 10_000.0), height - area[3]);
        assert_eq!(clamp_scroll(area, &values, -5.0), 0.0);
        // Scrolling moves every box up by the offset.
        let scrolled = rows(area, &values, &local(), 16.0);
        for (a, b) in blocks.iter().zip(scrolled.iter()) {
            assert_eq!(b.block[1], a.block[1] - 16.0);
        }
    }

    #[test]
    fn the_content_area_clears_the_title_and_the_footer() {
        for [w, h] in [[320.0, 240.0], [960.0, 540.0]] {
            let rect = [0.0, 0.0, w, h];
            let area = content_area(rect);
            assert!(area[1] >= CONTENT_TOP);
            let (done, _) = menu_end::rects(rect);
            assert!(area[1] + area[3] <= done[1]);
            assert_eq!(area[0], PAD_X);
            assert!((area[2] - (w - 2.0 * PAD_X)).abs() < 0.001);
        }
    }

    #[test]
    fn local_labels_are_capitalised_descriptions() {
        assert_eq!(capitalised("capes and elytras"), "Capes and elytras");
        assert_eq!(capitalised(""), "");
        assert_eq!(yes_no(true), "Yes");
        assert_eq!(yes_no(false), "No");
    }
}
