//! Slide-over overlay drawer state machine for **ERC Diagnostics / Waivers** and **Review Pins**.
//!
//! Pure, UI-independent state transitions backed by `netloom_core::erc::run_erc` and
//! `netloom_core::engine::execute`, keeping all waiver creation and Review Pin create/reply/resolve
//! operations canonical and fully testable without a GPUI window.

use netloom_core::engine::execute;
use netloom_core::erc::{ErcDiagnostic, ErcReport, ErcRule, run_erc};
use netloom_core::model::{Circuit, ReviewPin, ReviewTarget};
use netloom_core::protocol::{
    BatchOp, ExecutionMode, Request, ResponseData, ReviewPinAction, ReviewTargetSpec,
};

use crate::focus::format_unit_display_refdes;
use crate::selection::SelectionState;

/// Active slide-over overlay drawer (at most one open at a time, zero `DockArea` splits).
#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash)]
pub enum ActiveDrawer {
    /// Slide-over ERC Diagnostics and ERC Waiver recording drawer.
    Erc,
    /// Slide-over Review Pins thread drawer (active / resolved / orphaned).
    ReviewPins,
}

/// Filter tabs inside the ERC Diagnostics drawer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ErcFilter {
    /// Show all computed diagnostics (active + waived).
    #[default]
    All,
    /// Show only unwaived diagnostics.
    Active,
    /// Show only waived diagnostics.
    Waived,
}

/// Filter tabs inside the Review Pins drawer.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq, Hash)]
pub enum ReviewPinFilter {
    /// Show all Review Pins (active, resolved, and orphaned).
    #[default]
    All,
    /// Show unresolved, non-orphaned Review Pins.
    Active,
    /// Show resolved Review Pins.
    Resolved,
    /// Show orphaned Review Pins whose anchored entity was deleted.
    Orphaned,
}

/// Summary counts for Review Pins across lifecycle states.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct ReviewPinCounts {
    /// Unresolved, non-orphaned threads.
    pub active: usize,
    /// Resolved threads (including resolved orphaned threads if any).
    pub resolved: usize,
    /// Orphaned threads (target deleted).
    pub orphaned: usize,
    /// Total Review Pins in the Circuit.
    pub total: usize,
}

/// Inline form draft for recording an [`netloom_core::model::ErcWaiver`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct WaiverDraft {
    /// ERC rule identifier to waive.
    pub rule: ErcRule,
    /// Canonical diagnostic target string.
    pub target: String,
    /// Author name (defaults to `"human"`).
    pub author: String,
}

/// Inline form draft for creating a new [`ReviewPin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct NewReviewPinDraft {
    /// Resolved target specification passed to `ReviewPinAction::Add`.
    pub target: ReviewTargetSpec,
    /// Human-readable label describing the anchor target.
    pub target_label: String,
    /// Author name (defaults to `"human"`).
    pub author: String,
}

/// Inline form draft for replying to an existing [`ReviewPin`].
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct ReplyReviewPinDraft {
    /// Target `ReviewPin::id` (`rpn_...`).
    pub pin_id: String,
    /// Author name (defaults to `"human"`).
    pub author: String,
}

/// Pure state machine governing both slide-over overlay drawers and `Esc` dismissal.
#[derive(Debug, Clone)]
pub struct DrawerState {
    /// Currently visible slide-over drawer, if any.
    pub active_drawer: Option<ActiveDrawer>,
    /// Active filter tab in the ERC drawer.
    pub erc_filter: ErcFilter,
    /// Active filter tab in the Review Pins drawer.
    pub review_filter: ReviewPinFilter,
    /// Cached live ERC report derived from the active `Circuit`.
    pub erc_report: ErcReport,
    /// Active inline waiver draft form, if open.
    pub waiver_draft: Option<WaiverDraft>,
    /// Active inline new Review Pin draft form, if open.
    pub new_review_pin_draft: Option<NewReviewPinDraft>,
    /// Active inline reply draft form, if open.
    pub reply_draft: Option<ReplyReviewPinDraft>,
    /// Currently opened/focused Review Pin ID inside the Review Pins drawer, if any.
    pub active_review_pin_id: Option<String>,
    /// Last user-facing validation or engine error message inside a drawer.
    pub last_error: Option<String>,
}

impl DrawerState {
    /// Initializes drawer state with a fresh ERC evaluation for `circuit`.
    pub fn new(circuit: &Circuit) -> Self {
        Self {
            active_drawer: None,
            erc_filter: ErcFilter::All,
            review_filter: ReviewPinFilter::All,
            erc_report: run_erc(circuit),
            waiver_draft: None,
            new_review_pin_draft: None,
            reply_draft: None,
            active_review_pin_id: None,
            last_error: None,
        }
    }

    /// Recomputes live ERC Diagnostics from `circuit`.
    pub fn refresh_erc(&mut self, circuit: &Circuit) {
        self.erc_report = run_erc(circuit);
    }

    /// Prunes dangling inline drafts and `active_review_pin_id` against `circuit` and
    /// `self.erc_report` after a `Circuit` mutation, undo/redo, or reload.
    pub fn prune_for_circuit(&mut self, circuit: &Circuit) {
        if self
            .reply_draft
            .as_ref()
            .is_some_and(|draft| !circuit.review_pins.iter().any(|p| p.id == draft.pin_id))
        {
            self.reply_draft = None;
        }

        if self
            .active_review_pin_id
            .as_deref()
            .is_some_and(|id| !circuit.review_pins.iter().any(|p| p.id == id))
        {
            self.active_review_pin_id = None;
        }

        if self.waiver_draft.as_ref().is_some_and(|draft| {
            !self
                .erc_report
                .diagnostics
                .iter()
                .any(|d| !d.waived && d.rule == draft.rule && d.target == draft.target)
        }) {
            self.waiver_draft = None;
        }

        if self
            .new_review_pin_draft
            .as_ref()
            .is_some_and(|draft| !review_target_spec_exists(circuit, &draft.target))
        {
            self.new_review_pin_draft = None;
        }
    }

    /// Toggles `drawer`: closes it if already active, otherwise opens it and clears stale drafts.
    pub fn toggle_drawer(&mut self, drawer: ActiveDrawer, circuit: &Circuit) {
        if self.active_drawer == Some(drawer) {
            self.close_drawer();
        } else {
            self.open_drawer(drawer, circuit);
        }
    }

    /// Opens `drawer`, refreshing ERC when opening the ERC drawer.
    pub fn open_drawer(&mut self, drawer: ActiveDrawer, circuit: &Circuit) {
        self.active_drawer = Some(drawer);
        self.last_error = None;
        self.waiver_draft = None;
        self.new_review_pin_draft = None;
        self.reply_draft = None;
        if drawer != ActiveDrawer::ReviewPins {
            self.active_review_pin_id = None;
        }
        if drawer == ActiveDrawer::Erc {
            self.refresh_erc(circuit);
        }
    }

    /// Closes any active drawer and inline draft forms.
    pub fn close_drawer(&mut self) {
        self.active_drawer = None;
        self.waiver_draft = None;
        self.new_review_pin_draft = None;
        self.reply_draft = None;
        self.active_review_pin_id = None;
        self.last_error = None;
    }

    /// Layered `Esc` dismissal:
    /// 1. If an inline drawer form (waiver / new review pin / reply) is open, cancels it and
    ///    returns `true`.
    /// 2. Otherwise, if a slide-over drawer is open, closes the drawer and returns `true`.
    /// 3. Otherwise returns `false` so the caller can clear canvas selection/highlights.
    pub fn dismiss_escape(&mut self) -> bool {
        if self.waiver_draft.is_some()
            || self.new_review_pin_draft.is_some()
            || self.reply_draft.is_some()
        {
            self.waiver_draft = None;
            self.new_review_pin_draft = None;
            self.reply_draft = None;
            self.last_error = None;
            return true;
        }
        if self.active_drawer.is_some() {
            self.close_drawer();
            return true;
        }
        false
    }

    /// Returns ERC Diagnostics matching `self.erc_filter`.
    pub fn filtered_diagnostics(&self) -> Vec<&ErcDiagnostic> {
        self.erc_report
            .diagnostics
            .iter()
            .filter(|d| match self.erc_filter {
                ErcFilter::All => true,
                ErcFilter::Active => !d.waived,
                ErcFilter::Waived => d.waived,
            })
            .collect()
    }

    /// Returns Review Pins matching `self.review_filter`.
    pub fn filtered_review_pins<'a>(&self, circuit: &'a Circuit) -> Vec<&'a ReviewPin> {
        circuit
            .review_pins
            .iter()
            .filter(|pin| match self.review_filter {
                ReviewPinFilter::All => true,
                ReviewPinFilter::Active => !pin.resolved && !pin.orphaned,
                ReviewPinFilter::Resolved => pin.resolved,
                ReviewPinFilter::Orphaned => pin.orphaned,
            })
            .collect()
    }

    /// Computes summary counts across active, resolved, and orphaned Review Pins.
    pub fn review_pin_counts(circuit: &Circuit) -> ReviewPinCounts {
        let mut counts = ReviewPinCounts {
            total: circuit.review_pins.len(),
            ..ReviewPinCounts::default()
        };
        for pin in &circuit.review_pins {
            if pin.orphaned {
                counts.orphaned += 1;
            }
            if pin.resolved {
                counts.resolved += 1;
            } else if !pin.orphaned {
                counts.active += 1;
            }
        }
        counts
    }

    /// Starts an inline ERC Waiver draft for `diag`.
    pub fn begin_waiver(&mut self, diag: &ErcDiagnostic) {
        self.last_error = None;
        self.waiver_draft = Some(WaiverDraft {
            rule: diag.rule,
            target: diag.target.clone(),
            author: "human".to_owned(),
        });
    }

    /// Cancels the active inline ERC Waiver draft.
    pub fn cancel_waiver(&mut self) {
        self.waiver_draft = None;
        self.last_error = None;
    }

    /// Records an [`netloom_core::model::ErcWaiver`] for the active [`WaiverDraft`] on `circuit`
    /// through `netloom_core::engine::execute`, refreshes live ERC, and closes the draft.
    pub fn submit_waiver(
        &mut self,
        circuit: &mut Circuit,
        rationale: &str,
        author: Option<&str>,
    ) -> Result<String, String> {
        let Some(draft) = self.waiver_draft.clone() else {
            let msg = "no active waiver draft".to_owned();
            self.last_error = Some(msg.clone());
            return Err(msg);
        };
        let rationale = rationale.trim();
        if rationale.is_empty() {
            let msg = "waiver rationale cannot be empty".to_owned();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let author = author
            .map(str::trim)
            .filter(|a| !a.is_empty())
            .unwrap_or(&draft.author)
            .to_owned();

        let resp = execute(
            circuit,
            Request::Batch {
                expected_revision: None,
                ops: vec![BatchOp::AddErcWaiver {
                    rule: draft.rule.as_str().to_owned(),
                    target: draft.target.clone(),
                    rationale: rationale.to_owned(),
                    author: Some(author),
                }],
                save: false,
            },
            ExecutionMode::Ipc,
        );

        if !resp.ok {
            let msg = resp
                .error
                .map_or_else(|| "failed to record ERC waiver".to_owned(), |e| e.message);
            self.last_error = Some(msg.clone());
            return Err(msg);
        }

        self.waiver_draft = None;
        self.last_error = None;
        self.refresh_erc(circuit);
        Ok(format!(
            "Recorded ERC waiver for {} ({})",
            draft.target,
            draft.rule.as_str()
        ))
    }

    /// Starts an inline draft to create a new Review Pin anchored to the current `selection`.
    pub fn begin_new_review_pin(&mut self, circuit: &Circuit, selection: &SelectionState) {
        let (target, target_label) = default_review_target_for_selection(circuit, selection);
        self.last_error = None;
        self.reply_draft = None;
        self.new_review_pin_draft = Some(NewReviewPinDraft {
            target,
            target_label,
            author: "human".to_owned(),
        });
    }

    /// Cancels the active new Review Pin draft.
    pub fn cancel_new_review_pin(&mut self) {
        self.new_review_pin_draft = None;
        self.last_error = None;
    }

    /// Creates a new [`ReviewPin`] on `circuit` via `netloom_core::engine::execute`.
    pub fn submit_new_review_pin(
        &mut self,
        circuit: &mut Circuit,
        target: ReviewTargetSpec,
        author: &str,
        body: &str,
        owner: Option<&str>,
    ) -> Result<ReviewPin, String> {
        let body = body.trim();
        if body.is_empty() {
            let msg = "review pin message cannot be empty".to_owned();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let author = if author.trim().is_empty() {
            "human"
        } else {
            author.trim()
        };

        let resp = execute(
            circuit,
            Request::ReviewPin {
                action: ReviewPinAction::Add {
                    target,
                    author: author.to_owned(),
                    body: body.to_owned(),
                    owner: owner.map(str::to_owned),
                },
            },
            ExecutionMode::Ipc,
        );

        if let (true, Some(ResponseData::ReviewPin(pin))) = (resp.ok, resp.data) {
            self.new_review_pin_draft = None;
            self.active_review_pin_id = Some(pin.id.clone());
            self.last_error = None;
            Ok(pin)
        } else {
            let msg = resp
                .error
                .map_or_else(|| "failed to create review pin".to_owned(), |e| e.message);
            self.last_error = Some(msg.clone());
            Err(msg)
        }
    }

    /// Marks a Review Pin as currently opened/focused inside the Review Pins drawer.
    pub fn select_review_pin(&mut self, pin_id: impl Into<String>) {
        self.active_drawer = Some(ActiveDrawer::ReviewPins);
        self.active_review_pin_id = Some(pin_id.into());
    }

    /// Starts an inline reply draft on an existing Review Pin.
    pub fn begin_reply(&mut self, pin_id: impl Into<String>) {
        let pin_id = pin_id.into();
        self.last_error = None;
        self.new_review_pin_draft = None;
        self.active_review_pin_id = Some(pin_id.clone());
        self.reply_draft = Some(ReplyReviewPinDraft {
            pin_id,
            author: "human".to_owned(),
        });
    }

    /// Cancels the active reply draft.
    pub fn cancel_reply(&mut self) {
        self.reply_draft = None;
        self.last_error = None;
    }

    /// Appends a reply to an existing [`ReviewPin`] via `netloom_core::engine::execute`.
    pub fn submit_reply(
        &mut self,
        circuit: &mut Circuit,
        pin_id: &str,
        author: &str,
        body: &str,
    ) -> Result<ReviewPin, String> {
        let body = body.trim();
        if body.is_empty() {
            let msg = "reply message cannot be empty".to_owned();
            self.last_error = Some(msg.clone());
            return Err(msg);
        }
        let author = if author.trim().is_empty() {
            "human"
        } else {
            author.trim()
        };

        let resp = execute(
            circuit,
            Request::ReviewPin {
                action: ReviewPinAction::Reply {
                    id: pin_id.to_owned(),
                    author: author.to_owned(),
                    body: body.to_owned(),
                },
            },
            ExecutionMode::Ipc,
        );

        if let (true, Some(ResponseData::ReviewPin(pin))) = (resp.ok, resp.data) {
            self.reply_draft = None;
            self.last_error = None;
            Ok(pin)
        } else {
            let msg = resp
                .error
                .map_or_else(|| "failed to reply to review pin".to_owned(), |e| e.message);
            self.last_error = Some(msg.clone());
            Err(msg)
        }
    }

    /// Resolves (when `resolved == true`) or reopens (`resolved == false`) a [`ReviewPin`]
    /// via `netloom_core::engine::execute`.
    pub fn set_review_pin_resolved(
        &mut self,
        circuit: &mut Circuit,
        pin_id: &str,
        resolved: bool,
        author: Option<&str>,
        note: Option<&str>,
    ) -> Result<ReviewPin, String> {
        let resp = execute(
            circuit,
            Request::ReviewPin {
                action: ReviewPinAction::Resolve {
                    id: pin_id.to_owned(),
                    resolved,
                    author: author.map(str::to_owned),
                    note: note.map(str::to_owned),
                },
            },
            ExecutionMode::Ipc,
        );

        if let (true, Some(ResponseData::ReviewPin(pin))) = (resp.ok, resp.data) {
            self.last_error = None;
            Ok(pin)
        } else {
            let msg = resp
                .error
                .map_or_else(|| "failed to update review pin".to_owned(), |e| e.message);
            self.last_error = Some(msg.clone());
            Err(msg)
        }
    }
}

/// Chooses the default semantic [`ReviewTargetSpec`] and display label for a new Review Pin
/// from the current canvas selection (Pin > single Unit > Component > illuminated Net > Circuit).
pub fn default_review_target_for_selection(
    circuit: &Circuit,
    selection: &SelectionState,
) -> (ReviewTargetSpec, String) {
    if let Some(pin) = &selection.selected_pin {
        return (
            ReviewTargetSpec::Pin {
                target: format!("{}.{}", pin.refdes, pin.pin_number),
            },
            format!("Pin {}.{}", pin.display_refdes, pin.pin_number),
        );
    }
    if selection.selected_unit_count() == 1
        && let Some(uid) = selection.selected_unit_ids().next()
        && let Some((comp, unit)) = circuit
            .components
            .iter()
            .find_map(|c| c.units.iter().find(|u| u.id == *uid).map(|u| (c, u)))
    {
        return (
            ReviewTargetSpec::Unit {
                target: unit.id.clone(),
            },
            format!("Unit {}", format_unit_display_refdes(comp, unit)),
        );
    }
    if let Some(comp_id) = selection.selected_component()
        && let Some(comp) = circuit.components.iter().find(|c| c.id == *comp_id)
    {
        return (
            ReviewTargetSpec::Component {
                target: comp.id.clone(),
            },
            format!("Component {}", comp.refdes),
        );
    }
    if let Some(net_name) = &selection.illuminated_net
        && let Some(net) = circuit.nets.iter().find(|n| n.name == *net_name)
    {
        return (
            ReviewTargetSpec::Net {
                target: net.id.clone(),
            },
            format!("Net {}", net.name),
        );
    }
    (
        ReviewTargetSpec::Circuit,
        format!("Circuit {}", circuit.name),
    )
}

/// Formats a human-readable anchor label for a persisted [`ReviewTarget`].
pub fn describe_review_target(circuit: &Circuit, target: &ReviewTarget) -> String {
    match target {
        ReviewTarget::Circuit => format!("Circuit {}", circuit.name),
        ReviewTarget::Block { id } => circuit
            .blocks
            .iter()
            .find(|b| b.id == *id || b.name == *id)
            .map_or_else(|| format!("Block {id}"), |b| format!("Block {}", b.name)),
        ReviewTarget::Component { id } => circuit
            .components
            .iter()
            .find(|c| c.id == *id || c.refdes == *id)
            .map_or_else(
                || format!("Component {id}"),
                |c| format!("Component {}", c.refdes),
            ),
        ReviewTarget::Unit { id } => circuit
            .components
            .iter()
            .find_map(|c| {
                c.units
                    .iter()
                    .find(|u| u.id == *id)
                    .map(|u| format!("Unit {}", format_unit_display_refdes(c, u)))
            })
            .unwrap_or_else(|| format!("Unit {id}")),
        ReviewTarget::Pin {
            component_id,
            pin_number,
        } => circuit
            .components
            .iter()
            .find(|c| c.id == *component_id || c.refdes == *component_id)
            .map_or_else(
                || format!("Pin {component_id}.{pin_number}"),
                |c| format!("Pin {}.{}", c.refdes, pin_number),
            ),
        ReviewTarget::Net { id } => circuit
            .nets
            .iter()
            .find(|n| n.id == *id || n.name == *id)
            .map_or_else(|| format!("Net {id}"), |n| format!("Net {}", n.name)),
    }
}

fn review_target_spec_exists(circuit: &Circuit, spec: &ReviewTargetSpec) -> bool {
    match spec {
        ReviewTargetSpec::Circuit => true,
        ReviewTargetSpec::Block { target } => circuit
            .blocks
            .iter()
            .any(|b| b.id == *target || b.name == *target),
        ReviewTargetSpec::Component { target } => circuit
            .components
            .iter()
            .any(|c| c.id == *target || c.refdes == *target),
        ReviewTargetSpec::Unit { target } => circuit
            .components
            .iter()
            .any(|c| c.units.iter().any(|u| u.id == *target)),
        ReviewTargetSpec::Pin { target } => {
            let Some((comp_key, pin_num)) = target.split_once('.') else {
                return false;
            };
            circuit
                .components
                .iter()
                .find(|c| c.id == comp_key || c.refdes == comp_key)
                .is_some_and(|c| {
                    c.units
                        .iter()
                        .any(|u| u.pins.iter().any(|p| p.number == pin_num))
                })
        }
        ReviewTargetSpec::Net { target } => circuit
            .nets
            .iter()
            .any(|n| n.id == *target || n.name == *target),
    }
}

#[cfg(test)]
mod tests {
    use netloom_core::model::{
        AssemblyBucket, Block, Component, ErcWaiver, Net, Pin, PinElectricalType, PinState,
        ReviewPin, ReviewTarget, Sourcing, Unit,
    };

    use super::*;

    fn sample_circuit_with_pin_and_review() -> Circuit {
        let mut circuit = Circuit::new("drawer_prune_test");
        circuit.blocks.push(Block::new("B1", None, None));
        let mut u1 = Unit::new(
            1,
            None,
            Some("B1"),
            vec![Pin {
                number: "1".into(),
                name: "IN".into(),
                electrical_type: PinElectricalType::Input,
                state: PinState::Floating,
            }],
        );
        u1.id = "unt_1".into();
        circuit.components.push(Component {
            id: "cmp_1".into(),
            refdes: "U1".into(),
            symbol_id: "Lib:Op".into(),
            value: "TL072".into(),
            footprint: None,
            sourcing: Sourcing::default(),
            assembly_bucket: AssemblyBucket::BasicSmd,
            units: vec![u1],
        });
        circuit.nets.push(Net::new("SIG", None));
        let mut rp = ReviewPin::new(ReviewTarget::Circuit, "human", "Check gain", None);
        rp.id = "rpn_1".into();
        circuit.review_pins.push(rp);
        circuit
    }

    #[test]
    fn prune_for_circuit_retains_valid_drafts_and_clears_dangling_or_waived() {
        let mut circuit = sample_circuit_with_pin_and_review();
        let mut drawers = DrawerState::new(&circuit);

        let diag = drawers
            .erc_report
            .diagnostics
            .iter()
            .find(|d| !d.waived)
            .expect("unwaived diagnostic")
            .clone();

        drawers.waiver_draft = Some(WaiverDraft {
            rule: diag.rule,
            target: diag.target.clone(),
            author: "human".into(),
        });
        drawers.reply_draft = Some(ReplyReviewPinDraft {
            pin_id: "rpn_1".into(),
            author: "human".into(),
        });
        drawers.active_review_pin_id = Some("rpn_1".into());
        drawers.new_review_pin_draft = Some(NewReviewPinDraft {
            target: ReviewTargetSpec::Pin {
                target: "U1.1".into(),
            },
            target_label: "Pin U1.1".into(),
            author: "human".into(),
        });

        // All valid -> all retained
        drawers.prune_for_circuit(&circuit);
        assert!(drawers.waiver_draft.is_some());
        assert!(drawers.reply_draft.is_some());
        assert_eq!(drawers.active_review_pin_id.as_deref(), Some("rpn_1"));
        assert!(drawers.new_review_pin_draft.is_some());

        // Waiving the diagnostic clears waiver_draft even though diagnostic remains with waived=true
        circuit.erc_waivers.push(ErcWaiver::new(
            diag.rule.as_str(),
            diag.target.clone(),
            "intentional",
            Some("human"),
        ));
        drawers.refresh_erc(&circuit);
        drawers.prune_for_circuit(&circuit);
        assert!(drawers.waiver_draft.is_none());

        // Deleting review pin and pin number clears reply_draft, active_review_pin_id, and pin draft
        circuit.review_pins.clear();
        circuit.components[0].units[0].pins.clear();
        drawers.prune_for_circuit(&circuit);
        assert!(drawers.reply_draft.is_none());
        assert!(drawers.active_review_pin_id.is_none());
        assert!(drawers.new_review_pin_draft.is_none());

        // ReviewTargetSpec::Circuit is always retained
        drawers.new_review_pin_draft = Some(NewReviewPinDraft {
            target: ReviewTargetSpec::Circuit,
            target_label: "Circuit".into(),
            author: "human".into(),
        });
        drawers.prune_for_circuit(&circuit);
        assert!(drawers.new_review_pin_draft.is_some());
    }
}
