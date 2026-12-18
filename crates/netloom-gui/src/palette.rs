//! `Cmd+K` Command Palette indexing and deterministic fuzzy-search ranking.
//!
//! Indexes every **Component**, **Unit**, **Block**, and **Net** in the active `Circuit`,
//! plus overlay drawer toggles (**ERC**, **Review Pins**), theme switching, and viewport actions.

use netloom_core::model::{Circuit, PinState};

use crate::focus::{FocusTarget, format_unit_display_refdes};
use crate::hud::assembly_bucket_label;

/// Logical section grouping in the `Cmd+K` Command Palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, PartialOrd, Ord, Hash)]
pub enum PaletteGroup {
    /// Drawer toggles and viewport commands.
    Actions,
    /// Physical Components in the Circuit.
    Components,
    /// Placed Units (including multi-unit sub-elements like `U1A`..`U1E`).
    Units,
    /// Functional Blocks organizing Units by role.
    Blocks,
    /// Signal Nets and Power Rails.
    Nets,
    /// Theme switching commands.
    Themes,
}

impl PaletteGroup {
    /// Returns the display section header for this palette group.
    pub const fn label(self) -> &'static str {
        match self {
            Self::Actions => "Actions & Drawers",
            Self::Components => "Components",
            Self::Units => "Units",
            Self::Blocks => "Blocks",
            Self::Nets => "Nets & Power Rails",
            Self::Themes => "Theme",
        }
    }

    /// Canonical ordered list of all palette groups.
    pub const ALL: [Self; 6] = [
        Self::Actions,
        Self::Components,
        Self::Units,
        Self::Blocks,
        Self::Nets,
        Self::Themes,
    ];
}

/// Theme switching target selectable from the `Cmd+K` palette.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ThemeChoice {
    /// Toggle between Dark and Light mode.
    Toggle,
    /// Switch explicitly to Dark mode.
    Dark,
    /// Switch explicitly to Light mode.
    Light,
    /// Synchronize with macOS system appearance.
    System,
}

/// Action dispatched when the user confirms an entry in the `Cmd+K` Command Palette.
#[derive(Debug, Clone, PartialEq, Eq, Hash)]
pub enum PaletteAction {
    /// Jump and focus a Circuit entity on the canvas.
    Jump(FocusTarget),
    /// Toggle the slide-over ERC Diagnostics drawer.
    ToggleErcDrawer,
    /// Toggle the slide-over Review Pins drawer.
    ToggleReviewPinsDrawer,
    /// Switch or toggle the active UI theme.
    SetTheme(ThemeChoice),
    /// Fit all schematic Units into the viewport.
    FitView,
    /// Persist unsaved Sheet Layout / Circuit changes to disk.
    SaveAll,
    /// Export deterministic KiCad 10 `.net`, `.kicad_sch`, and 4-column JLCPCB BOM CSV (`Cmd+E`).
    ExportHandoff,
}

/// A single searchable entry in the `Cmd+K` Command Palette.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct PaletteEntry {
    /// Palette section group.
    pub group: PaletteGroup,
    /// Primary display label shown in the palette list.
    pub label: String,
    /// Secondary descriptive metadata (value, block, vendor, etc.).
    pub detail: String,
    /// Additional searchable keywords passed to both `gpui-kit` `CommandItem` and fuzzy search.
    pub keywords: Vec<String>,
    /// Action executed when confirmed.
    pub action: PaletteAction,
}

/// Complete searchable index for the `Cmd+K` Command Palette.
#[derive(Debug, Clone, Default)]
pub struct PaletteIndex {
    entries: Vec<PaletteEntry>,
}

impl PaletteIndex {
    /// Builds a deterministic palette index from `circuit`.
    pub fn build(circuit: &Circuit) -> Self {
        let mut entries = action_entries();
        append_component_entries(circuit, &mut entries);
        append_unit_entries(circuit, &mut entries);
        append_block_entries(circuit, &mut entries);
        append_net_entries(circuit, &mut entries);
        append_theme_entries(&mut entries);
        Self { entries }
    }

    /// Returns all indexed entries in canonical group order.
    pub fn entries(&self) -> &[PaletteEntry] {
        &self.entries
    }

    /// Returns entries partitioned by non-empty [`PaletteGroup`] in canonical display order.
    pub fn grouped(&self) -> Vec<(PaletteGroup, Vec<&PaletteEntry>)> {
        let mut groups = Vec::new();
        for group in PaletteGroup::ALL {
            let items: Vec<&PaletteEntry> =
                self.entries.iter().filter(|e| e.group == group).collect();
            if !items.is_empty() {
                groups.push((group, items));
            }
        }
        groups
    }

    /// Performs deterministic case-insensitive fuzzy search across labels, details, and keywords.
    ///
    /// Empty queries return all entries in canonical order. Non-empty queries support both
    /// multi-token queries (every whitespace-separated token must match) and subsequence fuzzy
    /// matching, ranked by match quality (exact > prefix > substring > subsequence).
    pub fn search(&self, query: &str) -> Vec<&PaletteEntry> {
        let trimmed = query.trim();
        if trimmed.is_empty() {
            return self.entries.iter().collect();
        }

        let tokens: Vec<String> = trimmed
            .split_whitespace()
            .map(str::to_ascii_lowercase)
            .collect();

        let mut scored: Vec<(i32, usize, &PaletteEntry)> = self
            .entries
            .iter()
            .enumerate()
            .filter_map(|(idx, entry)| score_entry(entry, &tokens).map(|score| (score, idx, entry)))
            .collect();

        scored.sort_by(|a, b| b.0.cmp(&a.0).then_with(|| a.1.cmp(&b.1)));
        scored.into_iter().map(|(_, _, entry)| entry).collect()
    }
}

fn score_entry(entry: &PaletteEntry, tokens: &[String]) -> Option<i32> {
    let label_lc = entry.label.to_ascii_lowercase();
    let detail_lc = entry.detail.to_ascii_lowercase();
    let kw_lc: Vec<String> = entry
        .keywords
        .iter()
        .map(|k| k.to_ascii_lowercase())
        .collect();

    let mut total_score = 0;
    for token in tokens {
        let mut best_token_score: Option<i32> = None;

        if let Some(s) = fuzzy_score(token, &label_lc) {
            best_token_score = Some(best_token_score.map_or(s + 40, |cur| cur.max(s + 40)));
        }
        for kw in &kw_lc {
            if let Some(s) = fuzzy_score(token, kw) {
                best_token_score = Some(best_token_score.map_or(s + 20, |cur| cur.max(s + 20)));
            }
        }
        if let Some(s) = fuzzy_score(token, &detail_lc) {
            best_token_score = Some(best_token_score.map_or(s, |cur| cur.max(s)));
        }

        total_score += best_token_score?;
    }

    Some(total_score)
}

/// Scores how well `needle` (already lowercase) matches `haystack` (already lowercase).
///
/// Returns `None` if `needle` is not a subsequence of `haystack`.
fn fuzzy_score(needle: &str, haystack: &str) -> Option<i32> {
    if needle.is_empty() {
        return Some(0);
    }
    if haystack == needle {
        return Some(200);
    }
    if haystack.starts_with(needle) {
        return Some(150);
    }
    if let Some(pos) = haystack.find(needle) {
        let bonus = i32::try_from(pos).unwrap_or(100).min(40);
        return Some(110 - bonus);
    }

    // Subsequence fuzzy match with consecutive-character & word-boundary bonuses.
    let needle_chars: Vec<char> = needle.chars().collect();
    let mut ni = 0;
    let mut score = 40_i32;
    let mut prev_match_idx: Option<usize> = None;
    let mut prev_char: Option<char> = None;

    for (hi, hc) in haystack.chars().enumerate() {
        if ni < needle_chars.len() && hc == needle_chars[ni] {
            if prev_match_idx.is_some_and(|p| p + 1 == hi) {
                score += 12;
            }
            if hi == 0 || prev_char.is_some_and(|c| !c.is_ascii_alphanumeric()) {
                score += 8;
            }
            prev_match_idx = Some(hi);
            ni += 1;
        }
        prev_char = Some(hc);
    }

    if ni == needle_chars.len() {
        Some(score)
    } else {
        None
    }
}

fn action_entries() -> Vec<PaletteEntry> {
    vec![
        PaletteEntry {
            group: PaletteGroup::Actions,
            label: "Toggle ERC Diagnostics Drawer".to_owned(),
            detail: "Inspect live ERC findings and record ERC Waivers".to_owned(),
            keywords: vec![
                "erc".to_owned(),
                "diagnostics".to_owned(),
                "waiver".to_owned(),
                "check".to_owned(),
                "drawer".to_owned(),
            ],
            action: PaletteAction::ToggleErcDrawer,
        },
        PaletteEntry {
            group: PaletteGroup::Actions,
            label: "Toggle Review Pins Drawer".to_owned(),
            detail: "View, create, reply, and resolve Review Pin threads".to_owned(),
            keywords: vec![
                "review".to_owned(),
                "pins".to_owned(),
                "threads".to_owned(),
                "comments".to_owned(),
                "drawer".to_owned(),
            ],
            action: PaletteAction::ToggleReviewPinsDrawer,
        },
        PaletteEntry {
            group: PaletteGroup::Actions,
            label: "Fit Schematic to View".to_owned(),
            detail: "Reset camera zoom and pan to show all Units (F)".to_owned(),
            keywords: vec!["fit".to_owned(), "zoom".to_owned(), "reset".to_owned()],
            action: PaletteAction::FitView,
        },
        PaletteEntry {
            group: PaletteGroup::Actions,
            label: "Save Changes".to_owned(),
            detail: "Persist dirty Sheet Layout and Circuit changes (Cmd+S)".to_owned(),
            keywords: vec!["save".to_owned(), "write".to_owned(), "persist".to_owned()],
            action: PaletteAction::SaveAll,
        },
        PaletteEntry {
            group: PaletteGroup::Actions,
            label: "Export KiCad Schematic, Netlist & JLCPCB BOM".to_owned(),
            detail: "Export deterministic .net, .kicad_sch, and 4-column JLCPCB BOM CSV (Cmd+E)"
                .to_owned(),
            keywords: vec![
                "export".to_owned(),
                "kicad".to_owned(),
                "schematic".to_owned(),
                "sch".to_owned(),
                "kicad_sch".to_owned(),
                "netlist".to_owned(),
                "net".to_owned(),
                "bom".to_owned(),
                "jlcpcb".to_owned(),
                "csv".to_owned(),
            ],
            action: PaletteAction::ExportHandoff,
        },
    ]
}

fn append_component_entries(circuit: &Circuit, entries: &mut Vec<PaletteEntry>) {
    let mut components: Vec<_> = circuit.components.iter().collect();
    components.sort_by(|a, b| a.refdes.cmp(&b.refdes));
    for comp in components {
        let bucket_label = assembly_bucket_label(comp.assembly_bucket);
        let mut detail_parts = vec![comp.value.clone(), bucket_label.to_owned()];
        if let Some(vendor) = comp.sourcing.vendor.as_deref() {
            detail_parts.push(vendor.to_owned());
        }
        if let Some(lcsc) = comp.sourcing.lcsc.as_deref() {
            detail_parts.push(lcsc.to_owned());
        }

        let mut keywords = vec![
            comp.id.clone(),
            comp.refdes.clone(),
            comp.value.clone(),
            comp.symbol_id.clone(),
            comp.assembly_bucket.as_str().to_owned(),
            bucket_label.to_owned(),
        ];
        for opt in [
            comp.footprint.as_ref(),
            comp.sourcing.lcsc.as_ref(),
            comp.sourcing.mpn.as_ref(),
            comp.sourcing.vendor.as_ref(),
            comp.sourcing.vendor_sku.as_ref(),
            comp.sourcing.notes.as_ref(),
        ]
        .into_iter()
        .flatten()
        {
            keywords.push(opt.clone());
        }

        entries.push(PaletteEntry {
            group: PaletteGroup::Components,
            label: format!("{} — {}", comp.refdes, comp.value),
            detail: detail_parts.join(" · "),
            keywords,
            action: PaletteAction::Jump(FocusTarget::Component(comp.id.clone())),
        });
    }
}

fn append_unit_entries(circuit: &Circuit, entries: &mut Vec<PaletteEntry>) {
    let mut unit_rows = Vec::new();
    for comp in &circuit.components {
        for unit in &comp.units {
            let display_ref = format_unit_display_refdes(comp, unit);
            unit_rows.push((display_ref, comp, unit));
        }
    }
    unit_rows.sort_by(|a, b| a.0.cmp(&b.0));
    for (display_ref, comp, unit) in unit_rows {
        let block_desc = unit
            .block
            .as_deref()
            .map_or_else(|| "Unassigned".to_owned(), str::to_owned);
        let mut keywords = vec![
            unit.id.clone(),
            display_ref.clone(),
            format!("{}.{}", comp.refdes, unit.unit_number),
            comp.refdes.clone(),
            comp.value.clone(),
            block_desc.clone(),
        ];
        if let Some(name) = &unit.name {
            keywords.push(name.clone());
        }
        entries.push(PaletteEntry {
            group: PaletteGroup::Units,
            label: format!("{display_ref} ({})", comp.value),
            detail: format!("Block: {block_desc} · {} pins", unit.pins.len()),
            keywords,
            action: PaletteAction::Jump(FocusTarget::Unit(unit.id.clone())),
        });
    }
}

fn append_block_entries(circuit: &Circuit, entries: &mut Vec<PaletteEntry>) {
    let mut blocks: Vec<_> = circuit.blocks.iter().collect();
    blocks.sort_by(|a, b| a.name.cmp(&b.name));
    for block in blocks {
        let unit_count = circuit
            .components
            .iter()
            .flat_map(|c| c.units.iter())
            .filter(|u| u.block.as_deref() == Some(block.name.as_str()))
            .count();
        let detail = block.description.as_deref().map_or_else(
            || format!("{unit_count} units"),
            |desc| format!("{unit_count} units · {desc}"),
        );
        let mut keywords = vec![block.id.clone(), block.name.clone()];
        if let Some(desc) = &block.description {
            keywords.push(desc.clone());
        }
        if let Some(parent) = &block.parent_block {
            keywords.push(parent.clone());
        }
        entries.push(PaletteEntry {
            group: PaletteGroup::Blocks,
            label: block.name.clone(),
            detail,
            keywords,
            action: PaletteAction::Jump(FocusTarget::Block(block.name.clone())),
        });
    }
}

fn append_net_entries(circuit: &Circuit, entries: &mut Vec<PaletteEntry>) {
    let mut nets: Vec<_> = circuit.nets.iter().collect();
    nets.sort_by(|a, b| a.name.cmp(&b.name));
    for net in nets {
        let mut connected_pins = Vec::new();
        for comp in &circuit.components {
            for unit in &comp.units {
                for pin in &unit.pins {
                    if matches!(&pin.state, PinState::Connected { net: n } if n == &net.name) {
                        connected_pins.push(format!("{}.{}", comp.refdes, pin.number));
                    }
                }
            }
        }
        let kind = if net.power_rail.is_some() {
            "Power Rail"
        } else {
            "Net"
        };
        let detail = format!("{kind} · {} pins", connected_pins.len());
        let mut keywords = vec![net.id.clone(), net.name.clone(), kind.to_owned()];
        if let Some(cls) = &net.net_class {
            keywords.push(cls.clone());
        }
        keywords.extend(connected_pins);
        entries.push(PaletteEntry {
            group: PaletteGroup::Nets,
            label: net.name.clone(),
            detail,
            keywords,
            action: PaletteAction::Jump(FocusTarget::Net(net.name.clone())),
        });
    }
}

fn append_theme_entries(entries: &mut Vec<PaletteEntry>) {
    entries.extend([
        PaletteEntry {
            group: PaletteGroup::Themes,
            label: "Toggle Dark / Light Theme".to_owned(),
            detail: "Switch between Dark and Light appearance (Cmd+Shift+T)".to_owned(),
            keywords: vec![
                "theme".to_owned(),
                "dark".to_owned(),
                "light".to_owned(),
                "toggle".to_owned(),
            ],
            action: PaletteAction::SetTheme(ThemeChoice::Toggle),
        },
        PaletteEntry {
            group: PaletteGroup::Themes,
            label: "Theme: Dark".to_owned(),
            detail: "Switch viewport and overlays to Dark mode".to_owned(),
            keywords: vec!["theme".to_owned(), "dark".to_owned()],
            action: PaletteAction::SetTheme(ThemeChoice::Dark),
        },
        PaletteEntry {
            group: PaletteGroup::Themes,
            label: "Theme: Light".to_owned(),
            detail: "Switch viewport and overlays to Light mode".to_owned(),
            keywords: vec!["theme".to_owned(), "light".to_owned()],
            action: PaletteAction::SetTheme(ThemeChoice::Light),
        },
        PaletteEntry {
            group: PaletteGroup::Themes,
            label: "Theme: Follow System".to_owned(),
            detail: "Match macOS system appearance".to_owned(),
            keywords: vec!["theme".to_owned(), "system".to_owned(), "auto".to_owned()],
            action: PaletteAction::SetTheme(ThemeChoice::System),
        },
    ]);
}
