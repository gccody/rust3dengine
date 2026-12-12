//! Post-process volumes: the scene's local and global grade overrides,
//! listed where the scene grade is edited.
//!
//! A volume is an entity (a box that blends its own colour grade over the
//! scene's when the camera is inside it), so it lives in the Create menu and
//! the inspector, not in the settings. A technical artist coming from
//! Unreal looks for it next to the other post-processing settings and
//! searches "post" there; this card lists the scene's volumes (select one to
//! edit it) and adds a local or a global one in one click.

use egui::Ui;
use ember_runtime::core::render_features::PostProcessVolume;
use ember_runtime::core::world::Uid;

use super::super::icons;
use super::super::widgets;
use super::section::{PanelAction, Section, SectionCtx};

/// Volumes listed before "and N more".
const LISTED: usize = 8;

fn body(u: &mut Ui, ctx: &mut SectionCtx<'_, '_>) -> bool {
    widgets::hint(
        u,
        "A post-process volume blends its own colour grade (exposure offset, white balance, contrast, LUT, vignette…) over the scene's Colour Grading while the camera is inside its box, fading over its blend distance; a global one applies everywhere. Edit a volume in the inspector.",
    );
    let mut volumes: Vec<(ember_runtime::core::EntityId, bool)> = ctx
        .world
        .ecs()
        .query::<(&Uid, &PostProcessVolume)>()
        .iter()
        .map(|(uid, v)| (uid.0, v.global))
        .collect();
    volumes.sort_by_key(|(id, _)| *id);
    if volumes.is_empty() {
        widgets::hint(u, "This scene has no post-process volume yet.");
    }
    for (id, global) in volumes.iter().take(LISTED) {
        u.horizontal(|u| {
            let name = ctx.world.name(*id);
            let kind = if *global { "global" } else { "local" };
            let active = ctx.world.is_active(*id);
            let mut text =
                egui::RichText::new(format!("{}  {name}  ({kind})", icons::BOUNDING_BOX));
            if !active {
                text = text.weak();
            }
            u.label(text)
                .on_hover_text(if active { "" } else { "Inactive: not applied" });
            if u.small_button("Select")
                .on_hover_text("Select the volume to edit it in the inspector")
                .clicked()
            {
                ctx.actions.push(PanelAction::Select(*id));
            }
        });
    }
    if volumes.len() > LISTED {
        widgets::hint(u, &format!("and {} more", volumes.len() - LISTED));
    }
    u.add_enabled_ui(!ctx.playing, |u| {
        // A labelled row, so the palette finds the card ("post-process volume")
        // and flashes this row like every other setting.
        widgets::row_with_tip(u, "Add volume", Some("Add a post-process volume to the scene"), |u| {
            if u
                .button(format!("{}  Local", icons::PLUS))
                .on_hover_text("Create a post-process volume box at the view's focus (Create › Volumes › Post-process Volume)")
                .clicked()
            {
                ctx.actions.push(PanelAction::CreatePostVolume { global: false });
            }
            if u
                .button(format!("{}  Global", icons::PLUS))
                .on_hover_text("Create a post-process volume that applies everywhere (a grade layered over the scene's, which a priority orders against other volumes)")
                .clicked()
            {
                ctx.actions.push(PanelAction::CreatePostVolume { global: true });
            }
        });
    });
    false
}

/// The section.
pub const SECTION: Section = Section {
    id: "post_volumes",
    title: "Post-process Volumes",
    icon: icons::BOUNDING_BOX,
    keywords: "post-processing postprocessing post process volume volumes local global area region box override grade grading blend priority weight unbound",
    owns: &[],
    enabled: None,
    default_open: false,
    body,
};
