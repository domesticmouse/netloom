//! GPUI rendering for ADR-0005 floating overlays:
//! - Occluded floating Part Details HUD (multi-vendor sourcing, Pins/Nets, local datasheet open)
//! - `Cmd+K` `gpui-kit` `Command` palette dialog
//! - Slide-over **ERC Diagnostics / Waivers** and **Review Pins** overlay drawers

use std::path::Path;

use gpui_kit::assets::IconName;
use gpui_kit::base::{Selectable as _, StyledExt as _};
use gpui_kit::component::{
    ActiveTheme as _, Icon, Sizable as _, WindowExt as _,
    button::{Button, ButtonVariants as _},
    command::{Command, CommandGroup, CommandItem, CommandState},
    input::Input,
};
use gpui_kit::prelude::FluentBuilder as _;
use gpui_kit::{
    AppContext as _, Context, Div, Hsla, InteractiveElement as _, MouseButton, ParentElement as _,
    Stateful, StatefulInteractiveElement as _, Styled as _, Window, div, px, rgb,
};
use netloom_core::erc::ErcSeverity;
use netloom_core::model::{AssemblyBucket, PinState};

use crate::app::{DismissOverlay, SchematicView};
use crate::drawers::{ActiveDrawer, ErcFilter, ReviewPinFilter, describe_review_target};
use crate::focus::{FocusTarget, resolve_erc_diagnostic_target, resolve_review_pin_target};
use crate::hud::{MultiComponentSummary, PartDetailsProjection};
use crate::launcher::{launch_external_url_async, launch_local_datasheet_async};
use crate::palette::{PaletteAction, PaletteGroup, PaletteIndex};

fn occlude_overlay(el: Stateful<Div>) -> Stateful<Div> {
    el.occlude()
        .on_mouse_down(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_down(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_mouse_move(|_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Left, |_, _, cx| cx.stop_propagation())
        .on_mouse_up(MouseButton::Middle, |_, _, cx| cx.stop_propagation())
        .on_scroll(|_, _, cx| cx.stop_propagation())
        .on_pinch(|_, _, cx| cx.stop_propagation())
}

fn bucket_badge_colors(bucket: AssemblyBucket, dark: bool) -> (gpui_kit::Rgba, gpui_kit::Rgba) {
    match (bucket, dark) {
        (AssemblyBucket::BasicSmd, true) => (rgb(0x0014_3322), rgb(0x006e_e7b7)),
        (AssemblyBucket::BasicSmd, false) => (rgb(0x00dc_fce7), rgb(0x0016_6534)),
        (AssemblyBucket::ExtendedSmd, true) => (rgb(0x001e_293b), rgb(0x007d_d3fc)),
        (AssemblyBucket::ExtendedSmd, false) => (rgb(0x00e0_f2fe), rgb(0x0007_5985)),
        (AssemblyBucket::ManualTht, true) => (rgb(0x003b_2611), rgb(0x00fd_ba74)),
        (AssemblyBucket::ManualTht, false) => (rgb(0x00ff_edd5), rgb(0x009a_3412)),
        (AssemblyBucket::Dnp, true) => (rgb(0x0027_272a), rgb(0x00a1_a1aa)),
        (AssemblyBucket::Dnp, false) => (rgb(0x00f4_f4f5), rgb(0x0052_525b)),
    }
}

fn palette_group_icon(group: PaletteGroup) -> IconName {
    match group {
        PaletteGroup::Actions => IconName::Zap,
        PaletteGroup::Components => IconName::Cpu,
        PaletteGroup::Units => IconName::Box,
        PaletteGroup::Blocks => IconName::Layers,
        PaletteGroup::Nets => IconName::GitBranch,
        PaletteGroup::Themes => IconName::SunMoon,
    }
}

impl SchematicView {
    /// Renders the non-destructive floating conflict banner when an external disk edit arrives
    /// while the open GUI document has unsaved local changes.
    pub(crate) fn render_conflict_banner(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let conflict = self.session.external_conflict()?;
        let dark = cx.theme().mode.is_dark();
        let bg = cx.theme().popover;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let accent = if dark {
            rgb(0x00f5_9e0b)
        } else {
            rgb(0x00b4_5309)
        };
        let summary = conflict.summary();

        Some(
            occlude_overlay(
                div()
                    .id("external-conflict-banner")
                    .absolute()
                    .top(px(58.0))
                    .left(px(12.0))
                    .flex()
                    .items_center()
                    .gap(px(12.0))
                    .px(px(14.0))
                    .py(px(9.0))
                    .rounded(px(8.0))
                    .bg(bg)
                    .border_1()
                    .border_color(accent)
                    .shadow_lg(),
            )
            .child(Icon::new(IconName::TriangleAlert).text_color(accent))
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(2.0))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(fg)
                            .child(format!("External change detected · {summary}")),
                    )
                    .child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child("Unsaved local changes are preserved."),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(6.0))
                    .child(
                        Button::new("btn-conflict-reload")
                            .xsmall()
                            .primary()
                            .icon(Icon::new(IconName::RotateCcw))
                            .label("Reload from Disk")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.handle_conflict_reload(cx);
                            })),
                    )
                    .child(
                        Button::new("btn-conflict-keep")
                            .xsmall()
                            .ghost()
                            .label("Keep Local Changes")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.handle_conflict_keep_local(cx);
                            })),
                    ),
            ),
        )
    }

    /// Opens the `Cmd+K` `gpui-kit` `Command` palette inside `window.open_dialog`.
    pub(crate) fn open_command_palette(&mut self, window: &mut Window, cx: &mut Context<Self>) {
        let index = PaletteIndex::build(self.session.circuit());
        let grouped = index.grouped();

        let mut command_groups: Vec<CommandGroup> = Vec::with_capacity(grouped.len());
        let mut action_matrix: Vec<Vec<PaletteAction>> = Vec::with_capacity(grouped.len());

        for (group, entries) in grouped {
            let icon = palette_group_icon(group);
            let mut cmd_group = CommandGroup::new().label(group.label());
            let mut actions = Vec::with_capacity(entries.len());

            for entry in entries {
                let mut keywords: Vec<String> = entry.keywords.clone();
                if !entry.detail.is_empty() {
                    keywords.push(entry.detail.clone());
                }
                let item = CommandItem::new()
                    .label(format!("{}  ·  {}", entry.label, entry.detail))
                    .keywords(keywords)
                    .icon(icon);
                cmd_group = cmd_group.item(item);
                actions.push(entry.action.clone());
            }

            command_groups.push(cmd_group);
            action_matrix.push(actions);
        }

        let cmd_state = cx.new(|cx| CommandState::new(window, cx));
        cmd_state.update(cx, |state, cx| state.focus(window, cx));

        let weak_view = cx.entity().downgrade();
        window.open_dialog(cx, move |dialog, _, _| {
            let mut cmd = Command::new(&cmd_state)
                .placeholder("Jump to Component, Unit, Block, Net, Drawer, or Theme...");
            for group in &command_groups {
                cmd = cmd.group(group.clone());
            }
            let actions_for_confirm = action_matrix.clone();
            let view_for_confirm = weak_view.clone();
            cmd = cmd.on_confirm(move |ix, window, cx| {
                if let Some(action) = actions_for_confirm
                    .get(ix.section)
                    .and_then(|row| row.get(ix.row))
                    .cloned()
                {
                    let _ = view_for_confirm.update(cx, |this, cx| {
                        this.dispatch_palette_action(action, window, cx);
                    });
                }
                window.close_dialog(cx);
            });

            dialog
                .width(px(620.0))
                .p_0()
                .overlay_closable(true)
                .close_button(false)
                .child(cmd)
        });
    }

    /// Renders the occluded floating Part Details HUD when a single Component, Unit, or Pin is
    /// selected, or a compact read-only multi-component summary when 2+ Components are selected.
    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    pub(crate) fn render_part_details_hud(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        let board_dir = self.session.store.paths().circuit_yaml.parent();
        let Some(proj) =
            PartDetailsProjection::from_selection(self.session.circuit(), &self.selection)
        else {
            let summary =
                MultiComponentSummary::from_selection(self.session.circuit(), &self.selection)?;
            return Some(Self::render_multi_component_hud(&summary, cx));
        };

        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let primary = cx.theme().primary;
        let dark = cx.theme().mode.is_dark();
        let (pill_bg, pill_text) = bucket_badge_colors(proj.assembly_bucket, dark);

        let block_text = proj.primary_block.clone().unwrap_or_else(|| {
            if proj.blocks.is_empty() {
                "Unassigned".to_owned()
            } else {
                proj.blocks.join(", ")
            }
        });
        let footprint_text = proj.footprint.clone().unwrap_or_else(|| "None".to_owned());

        let mut unit_buttons = Vec::new();
        if proj.units.len() > 1 {
            for (idx, u) in proj.units.iter().enumerate() {
                let unit_id = u.unit_id.clone();
                let label = u.display_refdes.clone();
                let selected = u.is_selected;
                unit_buttons.push(
                    Button::new(("hud-unit", idx))
                        .xsmall()
                        .ghost()
                        .selected(selected)
                        .label(label)
                        .on_click(cx.listener(move |this, _, window, cx| {
                            this.focus_target(&FocusTarget::Unit(unit_id.clone()), window, cx);
                        })),
                );
            }
        }

        let mut pin_rows = Vec::with_capacity(proj.pins.len());
        for (idx, pin) in proj.pins.iter().enumerate() {
            let pin_title = if pin.pin_name.is_empty() || pin.pin_name == "~" {
                format!("#{}", pin.pin_number)
            } else {
                format!("#{} {}", pin.pin_number, pin.pin_name)
            };
            let pin_type = pin.electrical_type.as_str();
            let row_bg = if pin.is_selected {
                cx.theme().accent
            } else {
                cx.theme().transparent
            };

            let state_el: Div = match &pin.state {
                PinState::Connected { net } => {
                    let net_for_click = net.clone();
                    div().child(
                        Button::new(("hud-pin-net", idx))
                            .xsmall()
                            .ghost()
                            .label(net.clone())
                            .tooltip("Illuminate and focus Net")
                            .on_click(cx.listener(move |this, _, window, cx| {
                                this.focus_target(
                                    &FocusTarget::Net(net_for_click.clone()),
                                    window,
                                    cx,
                                );
                            })),
                    )
                }
                PinState::Floating => div()
                    .text_xs()
                    .text_color(rgb(0x00f5_9e0b))
                    .child("Floating"),
                PinState::NoConnect => div().text_xs().text_color(muted).child("No-Connect"),
            };

            pin_rows.push(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(6.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .rounded(px(4.0))
                    .bg(row_bg)
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(6.0))
                            .child(
                                div()
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child(pin_title),
                            )
                            .child(div().text_xs().text_color(muted).child(pin_type)),
                    )
                    .child(state_el),
            );
        }

        let sourcing_section = Self::render_sourcing_section(&proj, board_dir, cx);

        let container = occlude_overlay(div().id("part-details-hud"))
            .absolute()
            .top(px(58.0))
            .left(px(12.0))
            .w(px(340.0))
            .max_h(px(640.0))
            .overflow_y_scroll()
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(8.0))
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child(proj.display_refdes.clone()),
                            )
                            .child(
                                div()
                                    .px(px(6.0))
                                    .py(px(2.0))
                                    .rounded(px(4.0))
                                    .bg(pill_bg)
                                    .text_xs()
                                    .font_semibold()
                                    .text_color(pill_text)
                                    .child(proj.assembly_bucket_label),
                            ),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                Button::new("hud-add-review-pin")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::MessageSquare))
                                    .tooltip("Add Review Pin on this selection")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_new_review_pin_for_selection(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("hud-close")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::X))
                                    .tooltip("Clear selection (Esc)")
                                    .on_click(cx.listener(|this, _, _, cx| {
                                        this.selection.clear();
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .pb(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .child(kv_row("Value", proj.value.clone(), fg, muted))
                    .child(kv_row("Symbol", proj.symbol_id.clone(), fg, muted))
                    .child(kv_row("Footprint", footprint_text, fg, muted))
                    .child(kv_row("Block", block_text, primary, muted)),
            )
            .when(!unit_buttons.is_empty(), |el| {
                el.child(
                    div()
                        .flex()
                        .flex_wrap()
                        .items_center()
                        .gap(px(4.0))
                        .pb(px(4.0))
                        .border_b_1()
                        .border_color(border)
                        .child(div().text_xs().text_color(muted).child("Units:"))
                        .children(unit_buttons),
                )
            })
            .child(
                div()
                    .flex()
                    .flex_col()
                    .gap(px(3.0))
                    .pb(px(6.0))
                    .border_b_1()
                    .border_color(border)
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(muted)
                            .child(format!("Pins & Nets ({})", proj.pins.len())),
                    )
                    .children(pin_rows),
            )
            .child(sourcing_section);

        Some(container)
    }

    fn render_multi_component_hud(
        summary: &MultiComponentSummary,
        cx: &mut Context<Self>,
    ) -> Stateful<Div> {
        const MAX_ROWS: usize = 12;

        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;

        let mut rows: Vec<Div> = summary
            .components
            .iter()
            .take(MAX_ROWS)
            .map(|row| {
                let unit_suffix = if row.selected_unit_count > 1 {
                    format!(" ({} units)", row.selected_unit_count)
                } else {
                    String::new()
                };
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .px(px(6.0))
                    .py(px(2.0))
                    .child(
                        div()
                            .text_xs()
                            .font_semibold()
                            .text_color(fg)
                            .child(format!("{}{unit_suffix}", row.refdes)),
                    )
                    .child(div().text_xs().text_color(muted).child(row.value.clone()))
            })
            .collect();

        if summary.components.len() > MAX_ROWS {
            let remaining = summary.components.len() - MAX_ROWS;
            rows.push(
                div()
                    .px(px(6.0))
                    .py(px(2.0))
                    .text_xs()
                    .text_color(muted)
                    .child(format!("+ {remaining} more")),
            );
        }

        occlude_overlay(div().id("multi-component-hud"))
            .absolute()
            .top(px(58.0))
            .left(px(12.0))
            .w(px(300.0))
            .flex()
            .flex_col()
            .gap(px(6.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .gap(px(8.0))
                    .child(
                        div()
                            .text_sm()
                            .font_semibold()
                            .text_color(fg)
                            .child(format!(
                                "{} Components ({} Units)",
                                summary.components.len(),
                                summary.total_selected_units
                            )),
                    )
                    .child(
                        Button::new("multi-hud-close")
                            .xsmall()
                            .ghost()
                            .icon(IconName::Close)
                            .tooltip("Clear selection (Esc)")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.selection.clear();
                                cx.notify();
                            })),
                    ),
            )
            .child(div().flex().flex_col().gap(px(2.0)).children(rows))
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn render_sourcing_section(
        proj: &PartDetailsProjection,
        board_dir: Option<&Path>,
        cx: &mut Context<Self>,
    ) -> Div {
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let s = &proj.sourcing;

        let mut section = div().flex().flex_col().gap(px(4.0)).child(
            div()
                .text_xs()
                .font_semibold()
                .text_color(muted)
                .child("Sourcing"),
        );

        if s.is_empty() {
            return section.child(
                div()
                    .text_xs()
                    .text_color(muted)
                    .child("No sourcing metadata recorded"),
            );
        }

        if let Some(lcsc) = &s.lcsc {
            section = section.child(kv_row("LCSC", lcsc.clone(), fg, muted));
        }
        if let Some(vendor) = &s.vendor {
            section = section.child(kv_row("Vendor", vendor.clone(), fg, muted));
        }
        if let Some(sku) = &s.vendor_sku {
            section = section.child(kv_row("Vendor SKU", sku.clone(), fg, muted));
        }
        if let Some(mpn) = &s.mpn {
            section = section.child(kv_row("MPN", mpn.clone(), fg, muted));
        }
        if let Some(mfr) = &s.manufacturer {
            section = section.child(kv_row("Manufacturer", mfr.clone(), fg, muted));
        }

        let mut link_buttons = Vec::new();
        if let Some(url) = s.product_url.clone() {
            link_buttons.push(
                Button::new("hud-open-product-url")
                    .xsmall()
                    .outline()
                    .icon(Icon::new(IconName::ExternalLink))
                    .label("Product Page")
                    .tooltip(url.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let token = this.set_status_message(Some(format!("Opening {url}")));
                        cx.notify();
                        let rx = launch_external_url_async(url.clone());
                        let display_url = url.clone();
                        cx.spawn(async move |view, cx| {
                            let msg = match rx.await {
                                Ok(Ok(())) => format!("Opened {display_url}"),
                                Ok(Err(err)) => format!("Open URL failed: {err}"),
                                Err(_) => "Open URL failed: launcher worker exited unexpectedly"
                                    .to_owned(),
                            };
                            let _ = view.update(cx, |this, cx| {
                                if this.update_status_if_current(token, msg) {
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    })),
            );
        }
        if let Some(raw_path) = s.datasheet_path.clone() {
            let board_dir = board_dir.map(Path::to_path_buf);
            link_buttons.push(
                Button::new("hud-open-local-datasheet")
                    .xsmall()
                    .primary()
                    .icon(Icon::new(IconName::FileText))
                    .label("Open Datasheet")
                    .tooltip(raw_path.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let token =
                            this.set_status_message(Some(format!("Opening datasheet {raw_path}")));
                        cx.notify();
                        let rx = launch_local_datasheet_async(raw_path.clone(), board_dir.clone());
                        let display_path = raw_path.clone();
                        cx.spawn(async move |view, cx| {
                            let msg = match rx.await {
                                Ok(Ok(())) => format!("Opened datasheet {display_path}"),
                                Ok(Err(err)) => format!("Datasheet open failed: {err}"),
                                Err(_) => {
                                    "Datasheet open failed: launcher worker exited unexpectedly"
                                        .to_owned()
                                }
                            };
                            let _ = view.update(cx, |this, cx| {
                                if this.update_status_if_current(token, msg) {
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    })),
            );
        }
        if let Some(ds_url) = s.datasheet_url.clone() {
            link_buttons.push(
                Button::new("hud-open-datasheet-url")
                    .xsmall()
                    .outline()
                    .icon(Icon::new(IconName::FileText))
                    .label("Datasheet URL")
                    .tooltip(ds_url.clone())
                    .on_click(cx.listener(move |this, _, _, cx| {
                        let token = this.set_status_message(Some(format!("Opening {ds_url}")));
                        cx.notify();
                        let rx = launch_external_url_async(ds_url.clone());
                        let display_url = ds_url.clone();
                        cx.spawn(async move |view, cx| {
                            let msg = match rx.await {
                                Ok(Ok(())) => format!("Opened {display_url}"),
                                Ok(Err(err)) => format!("Open URL failed: {err}"),
                                Err(_) => "Open URL failed: launcher worker exited unexpectedly"
                                    .to_owned(),
                            };
                            let _ = view.update(cx, |this, cx| {
                                if this.update_status_if_current(token, msg) {
                                    cx.notify();
                                }
                            });
                        })
                        .detach();
                    })),
            );
        }

        if !link_buttons.is_empty() {
            section = section.child(
                div()
                    .flex()
                    .flex_wrap()
                    .gap(px(6.0))
                    .pt(px(2.0))
                    .children(link_buttons),
            );
        }

        if let Some(ds_path) = &s.datasheet_path {
            section = section.child(kv_row("Local PDF", ds_path.clone(), muted, muted));
        }

        if let Some(notes) = &s.notes {
            section = section.child(
                div()
                    .pt(px(2.0))
                    .text_xs()
                    .text_color(fg)
                    .child(notes.clone()),
            );
        }

        section
    }

    /// Renders the currently open slide-over overlay drawer (ERC or Review Pins), if any.
    pub(crate) fn render_active_drawer(&self, cx: &mut Context<Self>) -> Option<Stateful<Div>> {
        match self.drawers.active_drawer? {
            ActiveDrawer::Erc => Some(self.render_erc_drawer(cx)),
            ActiveDrawer::ReviewPins => Some(self.render_review_pins_drawer(cx)),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn render_erc_drawer(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let report = &self.drawers.erc_report;
        let filtered = self.drawers.filtered_diagnostics();

        let summary = format!(
            "{} errors · {} warnings · {} waived",
            report.error_count, report.warning_count, report.waived_count
        );

        let mut rows = Vec::with_capacity(filtered.len());
        for (idx, diag) in filtered.into_iter().enumerate() {
            let diag_clone = diag.clone();
            let diag_for_waive = diag.clone();
            let focus_target = resolve_erc_diagnostic_target(self.session.circuit(), diag);
            let (sev_label, sev_color) = if diag.waived {
                ("WAIVED", rgb(0x0064_748b))
            } else {
                match diag.severity {
                    ErcSeverity::Error => ("ERROR", rgb(0x00ef_4444)),
                    ErcSeverity::Warning => ("WARN", rgb(0x00f5_9e0b)),
                }
            };

            let card = div()
                .id(("erc-row", idx))
                .flex()
                .flex_col()
                .gap(px(4.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(sev_color)
                                        .child(sev_label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child(diag.target.clone()),
                                ),
                        )
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(4.0))
                                .when(focus_target.is_some(), |el| {
                                    let target_clone = focus_target.clone();
                                    el.child(
                                        Button::new(("erc-focus", idx))
                                            .xsmall()
                                            .ghost()
                                            .icon(Icon::new(IconName::Crosshair))
                                            .tooltip("Focus target on canvas")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                if let Some(t) = &target_clone {
                                                    this.focus_target(t, window, cx);
                                                }
                                            })),
                                    )
                                })
                                .when(!diag.waived, |el| {
                                    el.child(
                                        Button::new(("erc-waive", idx))
                                            .xsmall()
                                            .outline()
                                            .label("Waive")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.start_waiver_draft(
                                                    &diag_for_waive,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    )
                                }),
                        ),
                )
                .child(div().text_xs().text_color(muted).child(format!(
                    "{} — {}",
                    diag.rule.as_str(),
                    diag.message
                )))
                .when_some(diag.waiver_rationale.clone(), |el, rationale| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(cx.theme().primary)
                            .child(format!("Waiver rationale: {rationale}")),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        if let Some(t) =
                            resolve_erc_diagnostic_target(this.session.circuit(), &diag_clone)
                        {
                            this.focus_target(&t, window, cx);
                        }
                        cx.stop_propagation();
                    }),
                );

            rows.push(card);
        }

        let waiver_form = self.drawers.waiver_draft.as_ref().map(|draft| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(cx.theme().primary)
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(fg)
                        .child(format!("Waive {} ({})", draft.target, draft.rule.as_str())),
                )
                .child(Input::new(&self.waiver_rationale_input).xsmall())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.0))
                        .child(
                            Button::new("erc-waive-cancel")
                                .xsmall()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.drawers.cancel_waiver();
                                    this.focus_handle.focus(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("erc-waive-submit")
                                .xsmall()
                                .primary()
                                .label("Record Waiver")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_waiver_from_input(window, cx);
                                })),
                        ),
                )
        });

        occlude_overlay(div().id("erc-drawer"))
            .key_context("DrawerOverlay")
            .on_action(cx.listener(|this, _: &DismissOverlay, window, cx| {
                this.handle_escape(window, cx);
            }))
            .absolute()
            .top(px(12.0))
            .right(px(12.0))
            .bottom(px(176.0))
            .w(px(380.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child("ERC Diagnostics"),
                            )
                            .child(div().text_xs().text_color(muted).child(summary)),
                    )
                    .child(
                        Button::new("erc-drawer-close")
                            .xsmall()
                            .ghost()
                            .icon(Icon::new(IconName::X))
                            .tooltip("Close drawer (Esc)")
                            .on_click(cx.listener(|this, _, window, cx| {
                                this.drawers.close_drawer();
                                this.focus_handle.focus(window, cx);
                                cx.notify();
                            })),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("erc-filter-all")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.erc_filter == ErcFilter::All)
                            .label("All")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.erc_filter = ErcFilter::All;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("erc-filter-active")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.erc_filter == ErcFilter::Active)
                            .label("Active")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.erc_filter = ErcFilter::Active;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("erc-filter-waived")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.erc_filter == ErcFilter::Waived)
                            .label("Waived")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.erc_filter = ErcFilter::Waived;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(self.drawers.last_error.clone(), |el, err| {
                el.child(div().text_xs().text_color(rgb(0x00ef_4444)).child(err))
            })
            .when_some(waiver_form, gpui_kit::ParentElement::child)
            .child(
                div()
                    .id("erc-drawer-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .when(rows.is_empty(), |el| {
                        el.child(
                            div()
                                .py(px(16.0))
                                .text_xs()
                                .text_color(muted)
                                .child("No ERC diagnostics in this view (0 errors)."),
                        )
                    })
                    .children(rows),
            )
    }

    #[expect(
        clippy::too_many_lines,
        reason = "cohesive multi-step routine kept together for readability"
    )]
    fn render_review_pins_drawer(&self, cx: &mut Context<Self>) -> Stateful<Div> {
        let bg = cx.theme().popover;
        let border = cx.theme().border;
        let fg = cx.theme().foreground;
        let muted = cx.theme().muted_foreground;
        let counts = crate::drawers::DrawerState::review_pin_counts(self.session.circuit());
        let filtered = self.drawers.filtered_review_pins(self.session.circuit());

        let summary = format!(
            "{} active · {} resolved · {} orphaned",
            counts.active, counts.resolved, counts.orphaned
        );

        let mut cards = Vec::with_capacity(filtered.len());
        for (idx, pin) in filtered.into_iter().enumerate() {
            let pin_id = pin.id.clone();
            let pin_id_for_focus = pin.id.clone();
            let pin_id_for_reply = pin.id.clone();
            let pin_id_for_resolve = pin.id.clone();
            let next_resolved = !pin.resolved;
            let focus_target = resolve_review_pin_target(self.session.circuit(), pin);
            let target_label = describe_review_target(self.session.circuit(), &pin.target);
            let is_replying = self
                .drawers
                .reply_draft
                .as_ref()
                .is_some_and(|d| d.pin_id == pin.id);

            let (status_label, status_color): (&str, Hsla) = if pin.orphaned {
                ("ORPHANED", rgb(0x00f5_9e0b).into())
            } else if pin.resolved {
                ("RESOLVED", rgb(0x0022_c55e).into())
            } else {
                ("ACTIVE", cx.theme().primary)
            };

            let mut msg_els = Vec::with_capacity(pin.messages.len());
            for msg in &pin.messages {
                msg_els.push(
                    div()
                        .text_xs()
                        .text_color(fg)
                        .child(format!("{}: {}", msg.author, msg.body)),
                );
            }

            let card = div()
                .id(("rpin-card", idx))
                .flex()
                .flex_col()
                .gap(px(5.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(border)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_between()
                        .gap(px(6.0))
                        .child(
                            div()
                                .flex()
                                .items_center()
                                .gap(px(6.0))
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(status_color)
                                        .child(status_label),
                                )
                                .child(
                                    div()
                                        .text_xs()
                                        .font_semibold()
                                        .text_color(fg)
                                        .child(target_label),
                                ),
                        )
                        .when_some(focus_target.clone(), |el, target| {
                            el.child(
                                Button::new(("rpin-focus", idx))
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::Crosshair))
                                    .tooltip("Focus anchored target on canvas")
                                    .on_click(cx.listener(move |this, _, window, cx| {
                                        this.drawers.select_review_pin(pin_id_for_focus.clone());
                                        this.focus_target(&target, window, cx);
                                    })),
                            )
                        }),
                )
                .when_some(pin.owner.clone(), |el, owner| {
                    el.child(
                        div()
                            .text_xs()
                            .text_color(muted)
                            .child(format!("Owner: {owner}")),
                    )
                })
                .children(msg_els)
                .child(
                    div()
                        .flex()
                        .items_center()
                        .gap(px(6.0))
                        .pt(px(2.0))
                        .child(
                            Button::new(("rpin-reply", idx))
                                .xsmall()
                                .ghost()
                                .label("Reply")
                                .on_click(cx.listener(move |this, _, window, cx| {
                                    this.start_reply_draft(&pin_id_for_reply, window, cx);
                                })),
                        )
                        .child(
                            Button::new(("rpin-resolve", idx))
                                .xsmall()
                                .outline()
                                .label(if pin.resolved { "Reopen" } else { "Resolve" })
                                .on_click(cx.listener(move |this, _, _, cx| {
                                    this.toggle_review_pin_resolved(
                                        &pin_id_for_resolve,
                                        next_resolved,
                                        cx,
                                    );
                                })),
                        ),
                )
                .when(is_replying, |el| {
                    let pin_for_submit = pin_id.clone();
                    el.child(
                        div()
                            .flex()
                            .flex_col()
                            .gap(px(4.0))
                            .pt(px(4.0))
                            .child(Input::new(&self.reply_body_input).xsmall())
                            .child(
                                div()
                                    .flex()
                                    .items_center()
                                    .justify_end()
                                    .gap(px(4.0))
                                    .child(
                                        Button::new(("rpin-reply-cancel", idx))
                                            .xsmall()
                                            .ghost()
                                            .label("Cancel")
                                            .on_click(cx.listener(|this, _, window, cx| {
                                                this.drawers.cancel_reply();
                                                this.focus_handle.focus(window, cx);
                                                cx.notify();
                                            })),
                                    )
                                    .child(
                                        Button::new(("rpin-reply-send", idx))
                                            .xsmall()
                                            .primary()
                                            .label("Send")
                                            .on_click(cx.listener(move |this, _, window, cx| {
                                                this.submit_reply_from_input(
                                                    &pin_for_submit,
                                                    window,
                                                    cx,
                                                );
                                            })),
                                    ),
                            ),
                    )
                })
                .on_mouse_down(
                    MouseButton::Left,
                    cx.listener(move |this, _, window, cx| {
                        if let Some(target) = focus_target.as_ref() {
                            this.focus_target(target, window, cx);
                        }
                        cx.stop_propagation();
                    }),
                );

            cards.push(card);
        }

        let new_pin_form = self.drawers.new_review_pin_draft.as_ref().map(|draft| {
            div()
                .flex()
                .flex_col()
                .gap(px(6.0))
                .p(px(8.0))
                .rounded(px(6.0))
                .border_1()
                .border_color(cx.theme().primary)
                .child(
                    div()
                        .text_xs()
                        .font_semibold()
                        .text_color(fg)
                        .child(format!("New Review Pin on {}", draft.target_label)),
                )
                .child(Input::new(&self.review_body_input).xsmall())
                .child(
                    div()
                        .flex()
                        .items_center()
                        .justify_end()
                        .gap(px(6.0))
                        .child(
                            Button::new("rpin-new-cancel")
                                .xsmall()
                                .ghost()
                                .label("Cancel")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.drawers.cancel_new_review_pin();
                                    this.focus_handle.focus(window, cx);
                                    cx.notify();
                                })),
                        )
                        .child(
                            Button::new("rpin-new-submit")
                                .xsmall()
                                .primary()
                                .label("Create Pin")
                                .on_click(cx.listener(|this, _, window, cx| {
                                    this.submit_new_review_pin_from_input(window, cx);
                                })),
                        ),
                )
        });

        occlude_overlay(div().id("review-pins-drawer"))
            .key_context("DrawerOverlay")
            .on_action(cx.listener(|this, _: &DismissOverlay, window, cx| {
                this.handle_escape(window, cx);
            }))
            .absolute()
            .top(px(12.0))
            .right(px(12.0))
            .bottom(px(176.0))
            .w(px(380.0))
            .flex()
            .flex_col()
            .gap(px(8.0))
            .p(px(12.0))
            .rounded(px(10.0))
            .bg(bg)
            .border_1()
            .border_color(border)
            .shadow_lg()
            .child(
                div()
                    .flex()
                    .items_center()
                    .justify_between()
                    .child(
                        div()
                            .flex()
                            .flex_col()
                            .child(
                                div()
                                    .text_sm()
                                    .font_semibold()
                                    .text_color(fg)
                                    .child("Review Pins"),
                            )
                            .child(div().text_xs().text_color(muted).child(summary)),
                    )
                    .child(
                        div()
                            .flex()
                            .items_center()
                            .gap(px(4.0))
                            .child(
                                Button::new("rpin-new-btn")
                                    .xsmall()
                                    .primary()
                                    .icon(Icon::new(IconName::Plus))
                                    .label("New")
                                    .tooltip("Create Review Pin anchored to current selection")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.open_new_review_pin_for_selection(window, cx);
                                    })),
                            )
                            .child(
                                Button::new("rpin-drawer-close")
                                    .xsmall()
                                    .ghost()
                                    .icon(Icon::new(IconName::X))
                                    .tooltip("Close drawer (Esc)")
                                    .on_click(cx.listener(|this, _, window, cx| {
                                        this.drawers.close_drawer();
                                        this.focus_handle.focus(window, cx);
                                        cx.notify();
                                    })),
                            ),
                    ),
            )
            .child(
                div()
                    .flex()
                    .items_center()
                    .gap(px(4.0))
                    .child(
                        Button::new("rpin-filter-all")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.review_filter == ReviewPinFilter::All)
                            .label("All")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.review_filter = ReviewPinFilter::All;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("rpin-filter-active")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.review_filter == ReviewPinFilter::Active)
                            .label("Active")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.review_filter = ReviewPinFilter::Active;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("rpin-filter-resolved")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.review_filter == ReviewPinFilter::Resolved)
                            .label("Resolved")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.review_filter = ReviewPinFilter::Resolved;
                                cx.notify();
                            })),
                    )
                    .child(
                        Button::new("rpin-filter-orphaned")
                            .xsmall()
                            .ghost()
                            .selected(self.drawers.review_filter == ReviewPinFilter::Orphaned)
                            .label("Orphaned")
                            .on_click(cx.listener(|this, _, _, cx| {
                                this.drawers.review_filter = ReviewPinFilter::Orphaned;
                                cx.notify();
                            })),
                    ),
            )
            .when_some(self.drawers.last_error.clone(), |el, err| {
                el.child(div().text_xs().text_color(rgb(0x00ef_4444)).child(err))
            })
            .when_some(new_pin_form, gpui_kit::ParentElement::child)
            .child(
                div()
                    .id("rpin-drawer-list")
                    .flex_1()
                    .overflow_y_scroll()
                    .flex()
                    .flex_col()
                    .gap(px(6.0))
                    .when(cards.is_empty(), |el| {
                        el.child(
                            div()
                                .py(px(16.0))
                                .text_xs()
                                .text_color(muted)
                                .child("No Review Pins match this filter."),
                        )
                    })
                    .children(cards),
            )
    }
}

fn kv_row(label: &str, value: String, fg: gpui_kit::Hsla, muted: gpui_kit::Hsla) -> Div {
    div()
        .flex()
        .items_start()
        .justify_between()
        .gap(px(8.0))
        .child(div().text_xs().text_color(muted).child(label.to_owned()))
        .child(div().text_xs().text_color(fg).child(value))
}
