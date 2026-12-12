//! The **Steam** tab of File → Project Settings…: the game's Steam App ID,
//! the achievements, stats, leaderboards and DLC it uses, and what the
//! editor's simulated Steam has seen in play mode.
//!
//! Steamworks wants these declared on the partner site; declaring them here
//! too lets the editor answer `steam.*` in play mode as Steam would (an
//! achievement it does not know is a mistake the console points out, not a
//! silent no-op), lets the script checker know the names, and shows a
//! newcomer at a glance what their game reports to Steam. The lower half
//! is a live view of the simulated Steam with **Reset** and a "Steam is not
//! running" switch, so the non-Steam path can be tried without leaving the
//! editor. Everything here is also reachable over RPC (`project.set_settings`
//! `steam`, `steam.simulated`, `steam.reset`, `steam.set_offline`).

use egui::{RichText, Ui};
use ember_runtime::core::steam::{
    SteamAchievement, SteamDlc, SteamSettings, SteamStat, SteamStatKind,
};
use serde_json::Value;

use super::icons;
use super::theme::PALETTE;
use super::widgets;

/// What the tab asks the dialog to do after drawing.
#[derive(Debug, Default, PartialEq, Eq)]
pub struct SteamTabAction {
    /// Reset the simulated Steam.
    pub reset: bool,
    /// Switch "Steam is not running" to this.
    pub offline: Option<bool>,
}

/// One line saying where a project stands with Steam.
pub fn steam_summary(s: &SteamSettings) -> String {
    if s.app_id == 0 {
        "Steam is off: enter your game's App ID from the Steamworks partner site to turn it on. \
         Until then steam.available() is false in the exported game (480, Valve's Spacewar, works for trying things)."
            .to_owned()
    } else {
        let mut parts = vec![format!("App ID {}", s.app_id)];
        let n = |count: usize, one: &str, many: &str| {
            format!("{count} {}", if count == 1 { one } else { many })
        };
        parts.push(n(s.achievements.len(), "achievement", "achievements"));
        parts.push(n(s.stats.len(), "stat", "stats"));
        parts.push(n(s.leaderboards.len(), "leaderboard", "leaderboards"));
        if !s.dlc.is_empty() {
            parts.push(n(s.dlc.len(), "DLC", "DLC"));
        }
        if s.cloud_saves {
            parts.push("saves in Steam Cloud".to_owned());
        }
        format!(
            "{}. Export with the Steam player to ship it (see Shipping → Steam).",
            parts.join(", ")
        )
    }
}

/// Draws the tab. `sim` is the simulated Steam's state (`steam.simulated`).
pub fn steam_tab(u: &mut Ui, s: &mut SteamSettings, sim: &Value) -> SteamTabAction {
    let mut action = SteamTabAction::default();
    widgets::row_with_tip(
        u,
        "Steam App ID",
        Some(
            "Your game's App ID from the Steamworks partner site (0 = no Steam). \
             480 is Valve's test app Spacewar.",
        ),
        |u| widgets::number(u, egui::DragValue::new(&mut s.app_id).range(0..=u32::MAX)),
    );
    widgets::hint(u, &steam_summary(s));
    u.add_enabled_ui(s.app_id != 0, |u| {
        widgets::row_with_tip(
            u,
            "Cloud saves",
            Some(
                "Copies every save (save.commit) to Steam Cloud too, so players keep their progress \
                 on another computer. Turn on Steam Cloud for the app on the partner site as well.",
            ),
            |u| widgets::checkbox(u, &mut s.cloud_saves),
        );
        widgets::row_with_tip(
            u,
            "Start through Steam",
            Some(
                "When players start the game outside Steam, Steam starts it instead (and the copy \
                 they started quits). Leave off while you test exports by hand.",
            ),
            |u| widgets::checkbox(u, &mut s.restart_through_steam),
        );
        u.add_space(6.0);
        achievements(u, &mut s.achievements);
        stats(u, &mut s.stats);
        leaderboards(u, &mut s.leaderboards);
        dlc(u, &mut s.dlc);
    });
    for p in s.problems() {
        u.label(RichText::new(p).small().color(PALETTE.error));
    }
    u.add_space(8.0);
    u.separator();
    simulated(u, sim, &mut action);
    action
}

fn section(u: &mut Ui, title: &str, tip: &str) -> bool {
    u.horizontal(|u| {
        u.label(RichText::new(title).strong()).on_hover_text(tip);
        widgets::icon_button(u, icons::PLUS, &format!("Add to {}", title.to_lowercase())).clicked()
    })
    .inner
}

fn name_field(u: &mut Ui, value: &mut String, hint: &str, width: f32) {
    u.add(
        egui::TextEdit::singleline(value)
            .hint_text(hint)
            .desired_width(width),
    );
}

/// A new API name not used yet: `PREFIX_1`, `PREFIX_2`, …
fn fresh_name<'a>(prefix: &str, used: impl Iterator<Item = &'a str> + Clone) -> String {
    (1..)
        .map(|i| format!("{prefix}_{i}"))
        .find(|n| !used.clone().any(|u| u == n))
        .unwrap_or_else(|| prefix.to_owned())
}

fn achievements(u: &mut Ui, list: &mut Vec<SteamAchievement>) {
    if section(
        u,
        "Achievements",
        "API names exactly as on the partner site (steam.unlock_achievement(\"ACH_WIN\")); \
         the display name is what the editor's console shows.",
    ) {
        let id = fresh_name("ACH", list.iter().map(|a| a.id.as_str()));
        list.push(SteamAchievement {
            id,
            ..SteamAchievement::default()
        });
    }
    let mut remove = None;
    for (i, a) in list.iter_mut().enumerate() {
        u.horizontal(|u| {
            name_field(u, &mut a.id, "API name", 130.0);
            name_field(u, &mut a.name, "Display name", 150.0);
            u.checkbox(&mut a.hidden, "Hidden")
                .on_hover_text("Steam hides its name until it is unlocked.");
            if widgets::icon_button(u, icons::TRASH, "Remove").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
}

fn stats(u: &mut Ui, list: &mut Vec<SteamStat>) {
    if section(
        u,
        "Stats",
        "Numbers Steam keeps per player (steam.set_stat_int / set_stat_float, then steam.store_stats()).",
    ) {
        let id = fresh_name("STAT", list.iter().map(|s| s.id.as_str()));
        list.push(SteamStat {
            id,
            ..SteamStat::default()
        });
    }
    let mut remove = None;
    for (i, st) in list.iter_mut().enumerate() {
        u.horizontal(|u| {
            name_field(u, &mut st.id, "API name", 130.0);
            egui::ComboBox::from_id_salt(("steam-stat-kind", i))
                .selected_text(match st.kind {
                    SteamStatKind::Int => "Whole number",
                    SteamStatKind::Float => "Decimal",
                })
                .width(110.0)
                .show_ui(u, |u| {
                    u.selectable_value(&mut st.kind, SteamStatKind::Int, "Whole number");
                    u.selectable_value(&mut st.kind, SteamStatKind::Float, "Decimal");
                });
            u.label("starts at");
            widgets::number(u, egui::DragValue::new(&mut st.default).speed(0.1));
            if widgets::icon_button(u, icons::TRASH, "Remove").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
}

fn leaderboards(u: &mut Ui, list: &mut Vec<String>) {
    if section(
        u,
        "Leaderboards",
        "Names of leaderboards created on the partner site (steam.upload_score(\"Fastest\", 1234)).",
    ) {
        let name = fresh_name("Leaderboard", list.iter().map(String::as_str));
        list.push(name);
    }
    let mut remove = None;
    for (i, name) in list.iter_mut().enumerate() {
        u.horizontal(|u| {
            name_field(u, name, "Leaderboard name", 200.0);
            if widgets::icon_button(u, icons::TRASH, "Remove").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
}

fn dlc(u: &mut Ui, list: &mut Vec<SteamDlc>) {
    if section(
        u,
        "DLC",
        "Downloadable content the game checks with steam.owns_dlc(app_id). \"Owned in editor\" is \
         what play mode answers, to try both cases.",
    ) {
        list.push(SteamDlc::default());
    }
    let mut remove = None;
    for (i, d) in list.iter_mut().enumerate() {
        u.horizontal(|u| {
            u.label("App ID");
            widgets::number(u, egui::DragValue::new(&mut d.app_id).range(0..=u32::MAX));
            name_field(u, &mut d.name, "Name", 140.0);
            u.checkbox(&mut d.owned_in_editor, "Owned in editor");
            if widgets::icon_button(u, icons::TRASH, "Remove").clicked() {
                remove = Some(i);
            }
        });
    }
    if let Some(i) = remove {
        list.remove(i);
    }
}

/// The simulated Steam's state in a few lines (what play mode did).
pub fn simulated_lines(sim: &Value) -> Vec<String> {
    let mut lines = Vec::new();
    let names = |v: &Value| -> Vec<String> {
        v.as_array()
            .map(|a| {
                a.iter()
                    .filter_map(|x| x.as_str().map(str::to_owned))
                    .collect()
            })
            .unwrap_or_default()
    };
    let unlocked = names(&sim["unlocked"]);
    lines.push(if unlocked.is_empty() {
        "No achievements unlocked yet.".to_owned()
    } else {
        format!("Unlocked: {}", unlocked.join(", "))
    });
    if let Some(stats) = sim["stats"].as_array().filter(|s| !s.is_empty()) {
        let parts: Vec<String> = stats
            .iter()
            .map(|s| {
                format!(
                    "{} = {}",
                    s["id"].as_str().unwrap_or("?"),
                    s["value"].as_f64().unwrap_or(0.0)
                )
            })
            .collect();
        lines.push(format!("Stats: {}", parts.join(", ")));
    }
    if let Some(boards) = sim["leaderboards"].as_object().filter(|b| !b.is_empty()) {
        for (name, rows) in boards {
            let best = rows
                .as_array()
                .and_then(|r| r.first())
                .and_then(|r| r["score"].as_i64());
            lines.push(match best {
                Some(b) => format!("Leaderboard {name}: best {b}"),
                None => format!("Leaderboard {name}: empty"),
            });
        }
    }
    if let Some(p) = sim["rich_presence"].as_object().filter(|p| !p.is_empty()) {
        let parts: Vec<String> = p
            .iter()
            .map(|(k, v)| format!("{k} = {}", v.as_str().unwrap_or("")))
            .collect();
        lines.push(format!("Rich presence: {}", parts.join(", ")));
    }
    let overlay = names(&sim["overlay"]);
    if !overlay.is_empty() {
        lines.push(format!("Overlay opened: {}", overlay.join(", ")));
    }
    let slots = names(&sim["cloud_slots"]);
    if !slots.is_empty() {
        lines.push(format!("Steam Cloud: {}", slots.join(", ")));
    }
    lines
}

fn simulated(u: &mut Ui, sim: &Value, action: &mut SteamTabAction) {
    u.horizontal(|u| {
        u.label(RichText::new("Simulated Steam (play mode)").strong())
            .on_hover_text(
                "In the editor there is no Steam: steam.* talks to this stand-in, which keeps \
                 what your game did for the rest of the editor session.",
            );
        if u.button("Reset")
            .on_hover_text("Forget unlocked achievements, stats, scores and cloud files.")
            .clicked()
        {
            action.reset = true;
        }
    });
    let mut offline = sim["offline"].as_bool().unwrap_or(false);
    if u.checkbox(&mut offline, "Pretend Steam is not running")
        .on_hover_text(
            "steam.available() is false in play mode and every steam call does nothing, \
             as for players who start the game without Steam.",
        )
        .changed()
    {
        action.offline = Some(offline);
    }
    let user = sim["user"]["name"].as_str().unwrap_or("Player");
    widgets::hint(u, &format!("Signed in as \"{user}\"."));
    for line in simulated_lines(sim) {
        u.label(RichText::new(line).small());
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    #[test]
    fn the_summary_says_what_the_game_reports() {
        let mut s = SteamSettings::default();
        assert!(steam_summary(&s).contains("App ID"));
        assert!(steam_summary(&s).contains("off"));
        s.app_id = 480;
        s.achievements.push(SteamAchievement::default());
        s.cloud_saves = true;
        let line = steam_summary(&s);
        assert!(line.contains("App ID 480"), "{line}");
        assert!(line.contains("1 achievement,"), "{line}");
        assert!(line.contains("Steam Cloud"), "{line}");
    }

    #[test]
    fn fresh_names_do_not_repeat() {
        let used = ["ACH_1", "ACH_2"];
        assert_eq!(fresh_name("ACH", used.iter().copied()), "ACH_3");
    }

    #[test]
    fn the_simulated_state_reads_as_sentences() {
        let sim = json!({
            "unlocked": ["ACH_WIN"],
            "stats": [{"id": "JUMPS", "value": 12.0}],
            "leaderboards": {"Fastest": [{"rank": 1, "name": "Player", "score": 900}]},
            "rich_presence": {"steam_display": "#Playing"},
            "overlay": ["achievements"],
            "cloud_slots": ["slot1"],
        });
        let lines = simulated_lines(&sim).join("\n");
        for want in [
            "Unlocked: ACH_WIN",
            "JUMPS = 12",
            "Fastest: best 900",
            "steam_display",
            "achievements",
            "slot1",
        ] {
            assert!(lines.contains(want), "{want} in {lines}");
        }
        assert!(simulated_lines(&json!({}))[0].contains("No achievements"));
    }
}
