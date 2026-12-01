//! The outfit sniper (Java `gui/SnipeScreen.java`, read-only half): the outfit of the player under
//! the crosshair, listed by slot, with the Java "steal their look" rules behind one button.
//!
//! Java resolves the target with its own 64-block ray (`util/Sniper.java`) and needs the target to be
//! a player or an armour stand; here the host's committed crosshair pick names the entity, and only
//! players are known to the mod (their cosmetics are keyed by the tab-list uuid the store reads).
//!
//! The button follows `SnipeScreen.StealTheirLookButton` / `findIdenticalOwnedOutfit`:
//! nothing equipped → unequip; an owned outfit with that id or the same cape, elytra and accessory
//! multiset → equip it; otherwise the outfit is copied into the account (`PUT /outfits/{id}`,
//! `CopyOutfitDto{equip:true}`), which the API only allows for a public outfit.

use crate::cosmetics::{Attachment, PlayerCosmetics};
use super::tex::{self, Image};
use super::{Load, Ui, close, jwt, request_copy, request_equip, request_outfits, request_unequip, ui};
use crate::api::Outfit;
use crate::store::store;
use mod_api::client::widgets::{Button, ScreenWidgets};
use mod_api::*;

fn slot_name(attachment: Attachment) -> &'static str {
    match attachment {
        Attachment::Head => "Head",
        Attachment::Body => "Body",
        Attachment::LeftArm => "Left arm",
        Attachment::RightArm => "Right arm",
        Attachment::LeftLeg => "Left leg",
        Attachment::RightLeg => "Right leg",
    }
}

/// `screen_init_post`: the "Steal Their Look" action and Done.
pub fn init_widgets(host: &dyn ClientHost, screen: &ScreenView<'_>, widgets: &mut dyn ScreenWidgets) {
    let _ = host;
    let [x, y, w, h] = screen.rect;
    let bottom = y + h - 26.0;
    // Java calls this "Steal Their Look" (`button.cosmetica.stealHisLook`); it copies the outfit
    // into the account when the target's outfit is public and you own no identical one.
    widgets.add_button(Button::new(
        [x + w / 2.0 - 204.0, bottom, 200.0, 20.0],
        Text::literal("Copy Outfit (Steal Their Look)"),
        |_state, host| {
            let line = steal_their_look();
            ui().say(host, line, false);
        },
    ));
    widgets.add_button(Button::new([x + w / 2.0 + 4.0, bottom, 150.0, 20.0], Text::translate("gui.done", vec![]), |_state, host| {
        close(host);
    }));
}

/// Keep the sniper's outfit metadata in step with the store: the target's cosmetics may only
/// arrive after the screen opened, and the visibility check needs the outfit id from them.
pub fn tick() {
    let state = {
        let u = ui();
        if u.screen != Some(super::Screen::Sniper) {
            return;
        }
        match &u.snipe {
            Some(t) if !t.meta.is_loading() => Some(t.uuid),
            _ => None,
        }
    };
    let Some(uuid) = state else { return };
    let has_outfit = store().cosmetics(uuid).is_some_and(|c| c.outfit_id.is_some());
    let asked = {
        let u = ui();
        u.snipe.as_ref().is_some_and(|t| matches!(t.meta, Load::NotAsked))
    };
    if has_outfit && asked {
        super::request_snipe_meta();
    }
}

/// Run the Java steal-their-look rules and return the line to show.
fn steal_their_look() -> String {
    // Each guard goes in its own statement: a temporary taken in a `let ... else` scrutinee lives
    // into the body, and neither mutex is reentrant.
    let target = ui().snipe.clone();
    let Some(target) = target else { return "No player selected.".to_owned() };
    let found = store().cosmetics(target.uuid);
    let Some(cosmetics) = found else {
        return format!("Still looking {}'s cosmetics up...", target.name);
    };
    if jwt().is_none() {
        return "Sign in to use someone else's outfit.".to_owned();
    }

    // Nothing equipped: Java clears your own cosmetics.
    let Some(outfit_id) = cosmetics.outfit_id.clone() else {
        request_unequip();
        return "You had no outfit equipped either; unequipped.".to_owned();
    };

    let cached = ui().outfits.clone();
    let owned: Vec<Outfit> = match cached {
        Load::Ready(list) => list,
        _ => {
            // Fetch it for the next press; this one cannot wait.
            request_outfits(false);
            Vec::new()
        }
    };
    // Same outfit id, or the same cape, elytra and accessories: wear the copy you already own.
    if let Some(same) = owned
        .iter()
        .find(|o| o.id.as_deref() == Some(outfit_id.as_str()) || matches(&cosmetics, o))
    {
        if let Some(id) = same.id.clone() {
            let name = same.name.clone().unwrap_or_else(|| target.name.clone());
            request_equip(id, name.clone());
            return format!("Wearing your own copy: {name}.");
        }
    }

    // Otherwise copy it, which the API allows for a public outfit.
    match &target.meta {
        Load::Ready(Some(meta)) if meta.public => {
            let name = cosmetics.outfit_name.clone().unwrap_or_else(|| "that outfit".to_owned());
            request_copy(outfit_id, name.clone());
            format!("Copying {name} into your outfits...")
        }
        Load::Ready(_) => "That outfit is private; it can only be viewed.".to_owned(),
        Load::Failed(e) => format!("Could not check the outfit: {e}"),
        _ => "Still checking whether that outfit can be copied...".to_owned(),
    }
}

/// Java `SnipeScreen.compare`: the same cape, elytra and accessory id/offset multiset.
fn matches(target: &PlayerCosmetics, owned: &Outfit) -> bool {
    let cape = target.cloak.as_ref().map(|c| c.id.as_str()).unwrap_or("");
    let elytra = target.elytra.as_ref().map(|c| c.id.as_str()).unwrap_or("");
    let owned_cape = owned.cloak.as_ref().and_then(|c| c.id.as_deref()).unwrap_or("");
    let owned_elytra = owned.elytra.as_ref().and_then(|c| c.id.as_deref()).unwrap_or("");
    if cape != owned_cape || elytra != owned_elytra {
        return false;
    }
    if target.accessories.len() != owned.accessories.len() {
        return false;
    }
    let mut remaining: Vec<String> = target.accessories.iter().map(|a| a.id.clone()).collect();
    for slot in &owned.accessories {
        let Some(accessory) = slot.accessory.as_ref() else { return false };
        let Some(id) = accessory.id.as_ref() else { return false };
        let Some(pos) = remaining.iter().position(|r| r == id) else { return false };
        remaining.remove(pos);
    }
    remaining.is_empty()
}

/// Draw the target's outfit list: every slot's cosmetic name, plus icon and lore.
pub fn draw(host: &dyn ClientHost, draw: &mut dyn DrawContext, screen: &ScreenView<'_>, ui: &Ui) {
    let [x, y, w, h] = screen.rect;
    draw.fill([x, y, w, h], 0xC0_10_10_10);
    let _ = host;

    let (name, uuid) = match &ui.snipe {
        Some(t) => (t.name.clone(), Some(t.uuid)),
        None => ("nobody".to_owned(), None),
    };
    let title = format!("View Player Outfit — {name}");
    draw.text(&title, [x + w / 2.0 - draw.text_width(&title) / 2.0, y + 12.0], 0xFF_FF_FF_FF, true);

    let cosmetics = uuid.and_then(|u| store().cosmetics(u));
    let mut line_y = y + 34.0;
    let left = x + w / 2.0 - 150.0;
    let mut line = |draw: &mut dyn DrawContext, text: &str, colour: u32| {
        draw.text(text, [left, line_y], colour, false);
        line_y += 12.0;
    };

    // The outfit object fetched for the copy rule also carries the cosmetics' display names, which
    // `PlayerCosmetics` keeps only as ids.
    let outfit_meta = match ui.snipe.as_ref().map(|t| &t.meta) {
        Some(Load::Ready(Some(outfit))) => Some(outfit.clone()),
        _ => None,
    };

    match &cosmetics {
        Some(c) => {
            let outfit = c.outfit_name.clone().unwrap_or_else(|| "(unnamed outfit)".to_owned());
            line(draw, &format!("Outfit: {outfit}"), 0xFF_FF_FF_FF);
            let name_of = |cosmetic: Option<&crate::cosmetics::ImageCosmetic>, from_meta: Option<&str>| {
                from_meta
                    .map(str::to_owned)
                    .or_else(|| cosmetic.map(|x| if x.name.is_empty() { x.id.clone() } else { x.name.clone() }))
                    .unwrap_or_else(|| "none".to_owned())
            };
            let cape = name_of(c.cloak.as_ref(), outfit_meta.as_ref().and_then(|o| o.cloak.as_ref()).and_then(|x| x.name.as_deref()));
            line(draw, &format!("Cape: {cape}"), 0xFF_D0_D0_D0);
            let elytra = name_of(c.elytra.as_ref(), outfit_meta.as_ref().and_then(|o| o.elytra.as_ref()).and_then(|x| x.name.as_deref()));
            line(draw, &format!("Elytra: {elytra}"), 0xFF_D0_D0_D0);
            if c.accessories.is_empty() {
                line(draw, "Accessories: none", 0xFF_D0_D0_D0);
            } else {
                for accessory in &c.accessories {
                    let text = format!("{}: {}", slot_name(accessory.attachment), accessory.name);
                    line(draw, &text, 0xFF_D0_D0_D0);
                }
            }
            let icon = c.icon.as_ref().map(|x| if x.name.is_empty() { x.id.as_str() } else { x.name.as_str() }).unwrap_or("none");
            line(draw, &format!("Icon: {icon}"), 0xFF_D0_D0_D0);
            match &c.lore {
                Some(lore) => line(draw, &format!("Lore: {}", lore.text), 0xFF_D0_D0_D0),
                None => line(draw, "Lore: none", 0xFF_D0_D0_D0),
            }
            if c.prefix.is_empty() && c.suffix.is_empty() {
                line(draw, "Name tag: plain", 0xFF_D0_D0_D0);
            } else {
                let text = format!("Name tag: {}<name>{}", c.prefix, c.suffix);
                line(draw, &text, 0xFF_D0_D0_D0);
            }

            // The nametag icon and the cape thumbnail, when the pipeline has them.
            let mut preview_y = y + 34.0;
            if let Some(icon) = &c.icon {
                if let Some(image) = tex::image(&icon.texture_url) {
                    blit(draw, &image, [x + w / 2.0 + 152.0, preview_y, 32.0, 32.0], 0xFF_FF_FF_FF);
                }
                preview_y += 36.0;
            }
            if let Some(cape) = &c.cloak {
                if let Some(image) = tex::image(&cape.texture_url) {
                    blit(draw, &image, [x + w / 2.0 + 152.0, preview_y, 32.0, 48.0], 0xFF_FF_FF_FF);
                }
            }
        }
        None => line(draw, "Looking this player's cosmetics up...", 0xFF_A0_A0_A0),
    }

    // Why the button will or will not do anything, and the last result.
    let note = if store().jwt.is_none() {
        "Signed out — sign in to steal a look."
    } else {
        match &ui.snipe.as_ref().map(|t| &t.meta) {
            Some(Load::Ready(Some(m))) if m.public => "This outfit can be copied into your outfits.",
            Some(Load::Ready(Some(_))) => "This outfit is private; it can be viewed but not copied.",
            Some(Load::Ready(None)) => "This outfit cannot be copied.",
            Some(Load::Loading) | Some(Load::NotAsked) => "Checking the outfit's visibility...",
            Some(Load::Failed(e)) => e.as_str(),
            None => "",
        }
    };
    draw.text(note, [x + w / 2.0 - draw.text_width(note) / 2.0, y + h - 42.0], 0xFF_A8_A8_A8, false);
    if let Some((msg, _)) = &ui.status {
        draw.text(msg, [x + w / 2.0 - draw.text_width(msg) / 2.0, y + h - 56.0], 0xFF_FF_FF_AA, false);
    }
}

fn blit(draw: &mut dyn DrawContext, image: &Image, dst: [f32; 4], tint: u32) {
    let region = tex::region(image);
    let id = image.id.clone();
    let _ = draw.draw_gui(&mut |canvas| canvas.texture(&id, dst, region, tint));
}
