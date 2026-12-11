//! Pure layout solver for the workspace body.
//!
//! The solver owns the geometry contract: which regions the current body can
//! show, how wide or tall each one is, and where a splitter sits. It reads no
//! terminal and mutates no state, so every boundary can be checked in a plain
//! unit test and the renderer only converts rectangles into widgets.
//!
//! Preferred sizes are inputs, never results. A narrow body clamps the values
//! used for this frame; widening it solves again from the same preferences.

use ratatui::layout::Rect;

use super::{Band, Pane};

/// Narrowest rail the solver will dock.
pub const MIN_RAIL: u16 = 18;
/// Widest rail the solver will dock.
pub const MAX_RAIL: u16 = 40;
/// Default rail width in cells.
pub const DEFAULT_RAIL: u16 = 26;
/// Narrowest inspector that can carry a useful line of code.
pub const MIN_INSPECTOR: u16 = 30;
/// Widest inspector the solver will allocate.
pub const MAX_INSPECTOR: u16 = 90;
/// Conversation width the solver tries to preserve beside other panes.
pub const MIN_CONVERSATION: u16 = 48;
/// Default inspector share of the body width.
pub const DEFAULT_INSPECTOR_PERCENT: u16 = 34;
/// Default activity-dock height in rows.
pub const DEFAULT_DOCK_HEIGHT: u16 = 8;
/// Smallest dock worth drawing with its tab strip and one content row.
pub const MIN_DOCK_HEIGHT: u16 = 5;
/// Body height below which the dock folds away.
pub const MIN_DOCK_BODY_HEIGHT: u16 = 18;
/// Body height below which only one region is drawn.
pub const MIN_READING_HEIGHT: u16 = 12;

/// The visible regions a body can contain.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum Region {
    /// The session/file navigation rail.
    Rail,
    /// The conversation and its composer.
    Conversation,
    /// The tabbed inspector.
    Inspector,
    /// The bottom activity dock.
    Dock,
}

/// A draggable boundary between two regions.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct Splitter {
    /// Which boundary this is.
    pub between: SplitterKind,
    /// The one-cell column or row a pointer can grab.
    pub area: Rect,
}

/// The two movable horizontal boundaries.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SplitterKind {
    /// Rail on the left, conversation on the right.
    Rail,
    /// Conversation on the left, inspector on the right.
    Inspector,
    /// Body above, activity dock below.
    Dock,
}

impl SplitterKind {
    /// The short name the resize hint uses.
    #[must_use]
    pub fn label(self) -> &'static str {
        match self {
            Self::Rail => "rail",
            Self::Inspector => "inspector",
            Self::Dock => "activity",
        }
    }
}

/// What the person asked the layout to show.
///
/// These are preferences, not per-frame results. A width that does not fit is
/// clamped by [`solve`] without changing this value.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub struct LayoutPrefs {
    /// Preferred docked rail width.
    pub rail_width: u16,
    /// Preferred inspector share of the body width, in percent.
    pub inspector_percent: u16,
    /// Preferred activity-dock height.
    pub dock_height: u16,
    /// Whether the rail should dock when the width can show it.
    pub rail_visible: bool,
    /// Whether the inspector is open.
    pub inspector_visible: bool,
    /// Whether the activity dock is open.
    pub dock_visible: bool,
    /// Optional cap for the conversation, centred within its slot.
    pub max_conversation_width: Option<u16>,
}

impl Default for LayoutPrefs {
    fn default() -> Self {
        Self {
            rail_width: DEFAULT_RAIL,
            inspector_percent: DEFAULT_INSPECTOR_PERCENT,
            dock_height: DEFAULT_DOCK_HEIGHT,
            rail_visible: true,
            inspector_visible: false,
            dock_visible: false,
            max_conversation_width: None,
        }
    }
}

impl LayoutPrefs {
    /// The docked rail width, clamped to the supported range.
    #[must_use]
    pub fn rail_width(self) -> u16 {
        self.rail_width.clamp(MIN_RAIL, MAX_RAIL)
    }

    /// The inspector share, clamped so a drag cannot make it vanish.
    #[must_use]
    pub fn inspector_percent(self) -> u16 {
        self.inspector_percent.clamp(20, 60)
    }

    /// The dock height, clamped to the supported range.
    #[must_use]
    pub fn dock_height(self) -> u16 {
        self.dock_height.clamp(MIN_DOCK_HEIGHT, 40)
    }
}

/// The rectangles one solve produced.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct DockLayout {
    /// The body the solve was given.
    pub body: Rect,
    /// The width band used.
    pub band: Band,
    /// The docked session rail.
    pub rail: Option<Rect>,
    /// The conversation.
    pub conversation: Option<Rect>,
    /// The tabbed inspector.
    pub inspector: Option<Rect>,
    /// The activity dock.
    pub dock: Option<Rect>,
    /// The rail drawer shown in a band that cannot dock it.
    pub drawer: Option<Rect>,
    /// Draggable boundaries, in screen coordinates.
    pub splitters: Vec<Splitter>,
}

impl DockLayout {
    /// The region under a cell, when it is one of the four workspace regions.
    #[must_use]
    pub fn region_at(&self, column: u16, row: u16) -> Option<Region> {
        if contains(self.dock, column, row) {
            return Some(Region::Dock);
        }
        if contains(self.drawer, column, row) || contains(self.rail, column, row) {
            return Some(Region::Rail);
        }
        if contains(self.inspector, column, row) {
            return Some(Region::Inspector);
        }
        if contains(self.conversation, column, row) {
            return Some(Region::Conversation);
        }
        None
    }

    /// The splitter whose grab area contains the cell.
    #[must_use]
    pub fn splitter_at(&self, column: u16, row: u16) -> Option<SplitterKind> {
        self.splitters
            .iter()
            .find(|splitter| contains(Some(splitter.area), column, row))
            .map(|splitter| splitter.between)
    }

    /// Every visible region, for diagnostics and tests.
    pub fn regions(&self) -> impl Iterator<Item = (Region, Rect)> + '_ {
        [
            self.rail.map(|area| (Region::Rail, area)),
            self.drawer.map(|area| (Region::Rail, area)),
            self.conversation.map(|area| (Region::Conversation, area)),
            self.inspector.map(|area| (Region::Inspector, area)),
            self.dock.map(|area| (Region::Dock, area)),
        ]
        .into_iter()
        .flatten()
    }
}

/// Solve the body into disjoint regions.
///
/// `focus` lets a medium or narrow body swap the docked inspector for the rail
/// drawer. On a wide body all requested regions are docked at once; a rail that
/// no longer fits is omitted rather than overlapping the conversation.
#[must_use]
pub fn solve(body: Rect, prefs: LayoutPrefs, focus: Pane) -> DockLayout {
    if body.is_empty() {
        return DockLayout {
            body,
            band: Band::of(body.width),
            rail: None,
            conversation: None,
            inspector: None,
            dock: None,
            drawer: None,
            splitters: Vec::new(),
        };
    }
    let band = Band::of(body.width);
    let dock_height = if prefs.dock_visible && body.height >= MIN_DOCK_BODY_HEIGHT {
        prefs
            .dock_height()
            .min(body.height.saturating_mul(2) / 5)
            .min(body.height.saturating_sub(MIN_READING_HEIGHT))
    } else {
        0
    };
    let dock = (dock_height >= MIN_DOCK_HEIGHT).then(|| {
        Rect::new(
            body.x,
            body.y + body.height.saturating_sub(dock_height),
            body.width,
            dock_height,
        )
    });
    let upper = Rect::new(
        body.x,
        body.y,
        body.width,
        body.height.saturating_sub(dock_height),
    );
    let mut layout = DockLayout {
        body,
        band,
        rail: None,
        conversation: None,
        inspector: None,
        dock,
        drawer: None,
        splitters: Vec::new(),
    };
    if upper.is_empty() {
        return layout;
    }
    if let Some(dock) = dock {
        layout.splitters.push(Splitter {
            between: SplitterKind::Dock,
            area: Rect::new(body.x, dock.y, body.width, 1),
        });
    }

    match band {
        Band::Wide => {
            let (rail_width, inspector_width) = wide_widths(upper.width, prefs);
            let mut left = upper.x;
            let mut remaining = upper.width;
            if rail_width > 0 {
                let rail = Rect::new(left, upper.y, rail_width, upper.height);
                layout.rail = Some(rail);
                layout.splitters.push(Splitter {
                    between: SplitterKind::Rail,
                    area: Rect::new(rail.right().saturating_sub(1), rail.y, 1, rail.height),
                });
                left = left.saturating_add(rail_width);
                remaining = remaining.saturating_sub(rail_width);
            }
            let inspector_width = inspector_width.min(remaining);
            let conversation_width = remaining.saturating_sub(inspector_width);
            if conversation_width > 0 {
                layout.conversation = Some(centered_conversation(
                    Rect::new(left, upper.y, conversation_width, upper.height),
                    prefs.max_conversation_width,
                ));
            }
            if inspector_width > 0 {
                let inspector = Rect::new(
                    upper.x + upper.width.saturating_sub(inspector_width),
                    upper.y,
                    inspector_width,
                    upper.height,
                );
                layout.inspector = Some(inspector);
                layout.splitters.push(Splitter {
                    between: SplitterKind::Inspector,
                    area: Rect::new(inspector.x, inspector.y, 1, inspector.height),
                });
            }
        }
        Band::Medium => {
            if focus == Pane::Rail && prefs.rail_visible {
                let rail_width = prefs
                    .rail_width()
                    .min(upper.width.saturating_sub(MIN_CONVERSATION))
                    .min(upper.width);
                if rail_width >= MIN_RAIL {
                    layout.drawer = Some(Rect::new(upper.x, upper.y, rail_width, upper.height));
                    layout.conversation = Some(centered_conversation(
                        Rect::new(
                            upper.x + rail_width,
                            upper.y,
                            upper.width.saturating_sub(rail_width),
                            upper.height,
                        ),
                        prefs.max_conversation_width,
                    ));
                    layout.splitters.push(Splitter {
                        between: SplitterKind::Rail,
                        area: Rect::new(
                            upper.x + rail_width.saturating_sub(1),
                            upper.y,
                            1,
                            upper.height,
                        ),
                    });
                } else {
                    layout.conversation =
                        Some(centered_conversation(upper, prefs.max_conversation_width));
                }
            } else if prefs.inspector_visible {
                let inspector_width = inspector_width(upper.width, prefs);
                let conversation_width = upper.width.saturating_sub(inspector_width.max(1));
                layout.conversation = Some(centered_conversation(
                    Rect::new(upper.x, upper.y, conversation_width, upper.height),
                    prefs.max_conversation_width,
                ));
                if inspector_width > 0 {
                    let inspector = Rect::new(
                        upper.x + upper.width.saturating_sub(inspector_width),
                        upper.y,
                        inspector_width,
                        upper.height,
                    );
                    layout.inspector = Some(inspector);
                    layout.splitters.push(Splitter {
                        between: SplitterKind::Inspector,
                        area: Rect::new(inspector.x, inspector.y, 1, inspector.height),
                    });
                }
            } else {
                layout.conversation =
                    Some(centered_conversation(upper, prefs.max_conversation_width));
            }
        }
        Band::Narrow => {
            if focus == Pane::Rail && prefs.rail_visible {
                layout.drawer = Some(upper);
            } else if prefs.inspector_visible {
                layout.inspector = Some(upper);
            } else {
                layout.conversation = Some(upper);
            }
        }
    }
    layout
}

/// Widths for the two docked side panes at `width`.
///
/// The preferred rail is used when it, the preferred inspector and a minimum
/// conversation fit. Otherwise the inspector gives ground first, then the rail;
/// if even the minimums cannot coexist the rail is omitted.
fn wide_widths(width: u16, prefs: LayoutPrefs) -> (u16, u16) {
    let rail = if prefs.rail_visible {
        prefs.rail_width().min(width)
    } else {
        0
    };
    let wanted = if prefs.inspector_visible {
        inspector_width(width, prefs)
    } else {
        0
    };
    if wanted == 0 {
        return (rail, 0);
    }
    let available = width.saturating_sub(rail);
    let maximum = available.saturating_sub(MIN_CONVERSATION);
    if maximum >= MIN_INSPECTOR {
        return (rail, wanted.min(maximum).max(MIN_INSPECTOR));
    }
    // Give the rail back to the conversation before dropping the inspector.
    let rail = rail.min(
        width
            .saturating_sub(wanted)
            .saturating_sub(MIN_CONVERSATION),
    );
    if rail >= MIN_RAIL {
        return (rail, wanted.min(width.saturating_sub(rail)));
    }
    let inspector = wanted.min(width.saturating_sub(MIN_CONVERSATION));
    if inspector >= MIN_INSPECTOR {
        (0, inspector)
    } else {
        (0, 0)
    }
}

/// The inspector width for `available`, clamped to its useful range.
fn inspector_width(available: u16, prefs: LayoutPrefs) -> u16 {
    let share = u32::from(available) * u32::from(prefs.inspector_percent()) / 100;
    let share = u16::try_from(share).unwrap_or(u16::MAX);
    share
        .clamp(MIN_INSPECTOR, MAX_INSPECTOR)
        .min(available.saturating_sub(1))
}

/// Centre a conversation inside its slot when a maximum width is configured.
fn centered_conversation(slot: Rect, maximum: Option<u16>) -> Rect {
    let Some(maximum) = maximum.filter(|maximum| *maximum > 0) else {
        return slot;
    };
    let width = slot.width.min(maximum);
    Rect::new(
        slot.x + slot.width.saturating_sub(width) / 2,
        slot.y,
        width,
        slot.height,
    )
}

fn contains(area: Option<Rect>, column: u16, row: u16) -> bool {
    area.is_some_and(|area| {
        column >= area.x
            && column < area.x.saturating_add(area.width)
            && row >= area.y
            && row < area.y.saturating_add(area.height)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    fn prefs() -> LayoutPrefs {
        LayoutPrefs {
            inspector_visible: true,
            dock_visible: true,
            ..LayoutPrefs::default()
        }
    }

    fn rectangles(layout: &DockLayout) -> Vec<Rect> {
        layout.regions().map(|(_, area)| area).collect()
    }

    fn no_pair_overlaps(rectangles: &[Rect]) -> bool {
        rectangles.iter().enumerate().all(|(index, left)| {
            rectangles[index + 1..]
                .iter()
                .all(|right| left.intersection(*right).is_empty())
        })
    }

    #[test]
    fn the_bands_split_at_the_contract_boundaries() {
        assert_eq!(Band::of(99), Band::Narrow);
        assert_eq!(Band::of(100), Band::Medium);
        assert_eq!(Band::of(143), Band::Medium);
        assert_eq!(Band::of(144), Band::Wide);
    }

    #[test]
    fn every_size_up_to_three_hundred_by_one_hundred_is_disjoint() {
        for width in 0..=300 {
            for height in 0..=100 {
                let area = Rect::new(7, 3, width, height);
                let layout = solve(area, prefs(), Pane::Conversation);
                let rects = rectangles(&layout);
                assert!(
                    no_pair_overlaps(&rects),
                    "{width}x{height} overlaps: {rects:?}"
                );
                for rect in rects {
                    assert_eq!(
                        area.intersection(rect),
                        rect,
                        "{width}x{height}: {rect:?} escapes {area:?}"
                    );
                }
            }
        }
    }

    #[test]
    fn the_three_columns_keep_a_usable_conversation() {
        let area = Rect::new(0, 0, 160, 40);
        let layout = solve(area, prefs(), Pane::Conversation);
        let rail = layout.rail.expect("rail");
        let conversation = layout.conversation.expect("conversation");
        let inspector = layout.inspector.expect("inspector");
        assert_eq!(rail.width, DEFAULT_RAIL);
        assert_eq!(inspector.width, 54);
        assert!(conversation.width >= MIN_CONVERSATION);
        assert_eq!(rail.right(), conversation.x);
        assert_eq!(conversation.right(), inspector.x);
    }

    #[test]
    fn a_medium_body_uses_a_rail_drawer_instead_of_three_columns() {
        let area = Rect::new(0, 0, 120, 30);
        let layout = solve(area, prefs(), Pane::Rail);
        assert!(layout.rail.is_none(), "the rail is not docked");
        assert!(layout.drawer.is_some(), "the rail is a drawer");
        assert_eq!(layout.drawer.expect("drawer").width, DEFAULT_RAIL);
        assert!(layout.inspector.is_none());
        assert!(layout.conversation.is_some());
    }

    #[test]
    fn a_narrow_body_shows_one_reading_region_and_a_rail_drawer() {
        let area = Rect::new(0, 0, 80, 24);
        let reader = solve(area, LayoutPrefs::default(), Pane::Conversation);
        assert_eq!(reader.conversation, Some(area));
        assert!(reader.inspector.is_none());

        let inspector = solve(
            area,
            LayoutPrefs {
                inspector_visible: true,
                ..LayoutPrefs::default()
            },
            Pane::Inspector,
        );
        assert_eq!(inspector.inspector, Some(area));
        assert!(inspector.conversation.is_none());

        let rail = solve(
            area,
            LayoutPrefs {
                inspector_visible: true,
                ..LayoutPrefs::default()
            },
            Pane::Rail,
        );
        assert_eq!(rail.drawer, Some(area));
        assert!(rail.conversation.is_none());
        assert!(rail.inspector.is_none());
    }

    #[test]
    fn the_inspector_gives_ground_before_the_conversation() {
        let area = Rect::new(0, 0, 144, 40);
        let wide = LayoutPrefs {
            rail_width: MAX_RAIL,
            inspector_percent: 60,
            ..prefs()
        };
        let layout = solve(area, wide, Pane::Conversation);
        assert_eq!(layout.rail.expect("rail").width, 40);
        let conversation = layout.conversation.expect("conversation");
        assert!(conversation.width >= MIN_CONVERSATION, "{conversation:?}");
        assert!(layout.inspector.expect("inspector").width >= MIN_INSPECTOR);
    }

    #[test]
    fn widening_restores_the_preference_a_narrow_body_clamped() {
        let preferred = LayoutPrefs {
            inspector_visible: true,
            ..LayoutPrefs::default()
        };
        let narrow = solve(Rect::new(0, 0, 100, 30), preferred, Pane::Conversation);
        let wide = solve(Rect::new(0, 0, 200, 30), preferred, Pane::Conversation);
        assert_eq!(narrow.inspector.expect("inspector").width, 34);
        assert_eq!(wide.inspector.expect("inspector").width, 68);
    }

    #[test]
    fn the_dock_folds_under_eighteen_rows_and_keeps_five_at_the_edge() {
        let folded = solve(Rect::new(0, 0, 120, 17), prefs(), Pane::Conversation);
        assert!(folded.dock.is_none());
        let tight = solve(Rect::new(0, 0, 120, 18), prefs(), Pane::Conversation);
        // Two fifths of eighteen is seven, and the reading area keeps twelve.
        assert_eq!(tight.dock.expect("dock").height, 6);
        let roomy = solve(Rect::new(0, 0, 120, 40), prefs(), Pane::Conversation);
        assert_eq!(roomy.dock.expect("dock").height, DEFAULT_DOCK_HEIGHT);
    }

    #[test]
    fn the_dock_never_takes_more_than_two_fifths_of_the_body() {
        let area = Rect::new(0, 0, 120, 20);
        let tall = LayoutPrefs {
            dock_height: 40,
            ..prefs()
        };
        let layout = solve(area, tall, Pane::Conversation);
        let dock = layout.dock.expect("dock");
        assert_eq!(dock.height, 8);
        assert!(dock.height <= area.height * 2 / 5);
    }

    #[test]
    fn a_maximum_conversation_width_is_centred_in_its_slot() {
        let area = Rect::new(0, 0, 200, 40);
        let capped = LayoutPrefs {
            max_conversation_width: Some(80),
            ..prefs()
        };
        let layout = solve(area, capped, Pane::Conversation);
        let conversation = layout.conversation.expect("conversation");
        assert_eq!(conversation.width, 80);
        let left = conversation.x - layout.rail.expect("rail").right();
        let right = layout.inspector.expect("inspector").x - conversation.right();
        assert!(left.abs_diff(right) <= 1, "{left} vs {right}");
    }

    #[test]
    fn a_splitter_sits_on_the_boundary_it_moves() {
        let layout = solve(Rect::new(0, 0, 160, 40), prefs(), Pane::Conversation);
        let rail = layout.rail.expect("rail");
        assert_eq!(
            layout.splitter_at(rail.right() - 1, 5),
            Some(SplitterKind::Rail)
        );
        let inspector = layout.inspector.expect("inspector");
        assert_eq!(
            layout.splitter_at(inspector.x, 5),
            Some(SplitterKind::Inspector)
        );
    }

    #[test]
    fn region_hit_testing_never_calls_a_gap_a_region() {
        let layout = solve(Rect::new(10, 4, 160, 40), prefs(), Pane::Conversation);
        assert_eq!(layout.region_at(0, 0), None);
        for (region, area) in layout.regions() {
            assert_eq!(layout.region_at(area.x, area.y), Some(region));
        }
    }
}
