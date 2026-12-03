/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Geometry of the browser chrome and the hover logic of the unpinned sidebar, kept
//! free of AppKit so that it can be unit-tested. `chrome.rs` applies the result to
//! the native views.
//!
//! All values are points of the window's content view, origin top-left.

use serde::Serialize;

/// Height of the title bar row (unified toolbar); the traffic lights are centered in it.
pub const ROW_HEIGHT: f64 = 52.0;
pub const MARGIN: f64 = 8.0;
pub const SIDEBAR_WIDTH: f64 = 250.0;
/// Gap between the floating glass sidebar card and the window edges.
pub const CARD_INSET: f64 = 8.0;
pub const CARD_WIDTH: f64 = SIDEBAR_WIDTH - 2.0 * CARD_INSET;
pub const CARD_RADIUS: f64 = 18.0;
/// Glass capsules behind the strip controls.
pub const PLATE: f64 = 32.0;
/// Room for the traffic lights at the left of the title bar row.
pub const TRAFFIC_LIGHTS_WIDTH: f64 = 90.0;
pub const ICON_BUTTON: f64 = 28.0;
pub const ADDRESS_HEIGHT: f64 = 30.0;
pub const TAB_ROW_HEIGHT: f64 = 34.0;
pub const TAB_ROW_GAP: f64 = 2.0;
/// Top of the tab list, below the title bar row and the address field.
pub const TABS_TOP: f64 = ROW_HEIGHT + ADDRESS_HEIGHT + 2.0 * MARGIN;
pub const FAVICON_SIZE: f64 = 16.0;
/// Distance from the left window edge that reveals the unpinned sidebar.
pub const PEEK_EDGE: f64 = 16.0;
/// How far the pointer may move past the revealed card or strip before they hide.
pub const PEEK_SLACK: f64 = 24.0;

#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Rect {
    pub x: f64,
    pub y: f64,
    pub width: f64,
    pub height: f64,
}

impl Rect {
    pub const fn new(x: f64, y: f64, width: f64, height: f64) -> Self {
        Self { x, y, width, height }
    }

    pub fn contains(&self, x: f64, y: f64) -> bool {
        x >= self.x && y >= self.y && x < self.x + self.width && y < self.y + self.height
    }

    #[cfg(test)]
    pub fn right(&self) -> f64 {
        self.x + self.width
    }
}

/// Whether the sidebar is pinned and what the pointer currently reveals.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize)]
pub struct UiState {
    /// A pinned sidebar sits beside the page; an unpinned one floats over it and only
    /// shows while the pointer is at the left edge.
    pub pinned: bool,
    pub peek_sidebar: bool,
    /// The top strip over an unpinned page: pointer near the top or address edited.
    pub peek_strip: bool,
}

impl UiState {
    pub const fn new(pinned: bool) -> Self {
        Self { pinned, peek_sidebar: false, peek_strip: false }
    }

    /// Controls sit in the card while it shows.
    pub fn card_shown(self) -> bool {
        self.pinned || self.peek_sidebar
    }

    /// Controls sit in the top strip of glass capsules.
    pub fn strip_shown(self) -> bool {
        !self.card_shown() && self.peek_strip
    }

    /// Whether the controls (and the traffic lights) are visible at all.
    pub fn controls_shown(self) -> bool {
        self.card_shown() || self.strip_shown()
    }

    /// Pins or unpins the sidebar. Unpinning is done from the top row, so the strip
    /// stays under the pointer.
    pub fn toggle_pin(self) -> Self {
        let pinned = !self.pinned;
        Self { pinned, peek_sidebar: false, peek_strip: !pinned }
    }

    /// The pointer moved to `x`, `y`; `editing` keeps revealed controls open.
    pub fn pointer_moved(self, x: f64, y: f64, editing: bool) -> Self {
        if self.pinned {
            return self;
        }
        let mut next = self;
        if x <= PEEK_EDGE {
            next.peek_sidebar = true;
        } else if x > SIDEBAR_WIDTH + PEEK_SLACK && !editing {
            next.peek_sidebar = false;
        }
        if y <= ROW_HEIGHT {
            next.peek_strip = true;
        } else if y > ROW_HEIGHT + PEEK_SLACK && !editing {
            next.peek_strip = false;
        }
        next
    }

    /// The pointer left the window, past its left and/or top edge. A quick pointer
    /// overshoots the edge before any move event lands near it, so the caller tells
    /// where the pointer is now rather than where it was last seen inside.
    pub fn pointer_left(self, past_left: bool, past_top: bool) -> Self {
        if self.pinned {
            return self;
        }
        Self {
            peek_sidebar: self.peek_sidebar || past_left,
            peek_strip: self.peek_strip || past_top,
            ..self
        }
    }

    /// The address field takes focus: an unpinned layout shows it in the strip.
    pub fn focus_address(self) -> Self {
        if self.pinned || self.peek_sidebar {
            return self;
        }
        Self { peek_strip: true, ..self }
    }

    /// Editing the address ended; the next pointer move reveals controls again if the
    /// pointer is there.
    pub fn editing_done(self) -> Self {
        Self { peek_sidebar: false, peek_strip: false, ..self }
    }
}

/// Where everything goes for one [`UiState`] and window size.
#[derive(Clone, Copy, Debug, PartialEq, Serialize)]
pub struct Layout {
    pub card: Rect,
    pub card_shown: bool,
    pub toggle: Rect,
    pub toggle_plate: Rect,
    pub back: Rect,
    pub forward: Rect,
    pub reload: Rect,
    pub nav_plate: Rect,
    pub address: Rect,
    pub new_tab: Rect,
    pub new_tab_plate: Rect,
    /// The glass capsules behind the toggle, navigation and "+" show.
    pub strip_shown: bool,
    /// Toggle, navigation, address and traffic lights show (in the card or the strip).
    pub controls_shown: bool,
    pub page: Rect,
}

impl Layout {
    pub fn compute(state: UiState, width: f64, height: f64) -> Self {
        let card_shown = state.card_shown();
        let strip_shown = state.strip_shown();
        let row_y = (ROW_HEIGHT - ICON_BUTTON) / 2.0;
        let icon = |x: f64| Rect::new(x, row_y, ICON_BUTTON, ICON_BUTTON);
        let plate_y = (ROW_HEIGHT - PLATE) / 2.0;
        let nav_plate = |x: f64| Rect::new(x - 4.0, plate_y, 3.0 * ICON_BUTTON + 8.0, PLATE);

        // A hidden card slides out past the left edge.
        let card_x = if card_shown { CARD_INSET } else { -SIDEBAR_WIDTH };
        let card = Rect::new(card_x, CARD_INSET, CARD_WIDTH, (height - 2.0 * CARD_INSET).max(100.0));

        let new_tab_x = width - MARGIN - PLATE;
        let (nav_x, address) = if card_shown {
            // ● ● ● ▯ ····· ‹ › ↻   in the card's first row, address below.
            let nav_x = CARD_INSET + CARD_WIDTH - MARGIN - 3.0 * ICON_BUTTON;
            let address = Rect::new(
                CARD_INSET + MARGIN,
                ROW_HEIGHT + MARGIN / 2.0,
                CARD_WIDTH - 2.0 * MARGIN,
                ADDRESS_HEIGHT,
            );
            (nav_x, address)
        } else {
            // ● ● ● (▯) (‹ › ↻) ( address ) (+)   glass capsules over the page.
            let nav_x = TRAFFIC_LIGHTS_WIDTH + PLATE + 12.0;
            let address_x = nav_x + 3.0 * ICON_BUTTON + 4.0 + MARGIN;
            let address =
                Rect::new(address_x, plate_y, (new_tab_x - MARGIN - address_x).max(120.0), PLATE);
            (nav_x, address)
        };

        // A pinned sidebar sits beside the page; otherwise the page fills the window
        // and the card and strip float over it.
        let page = if state.pinned {
            Rect::new(SIDEBAR_WIDTH, 0.0, (width - SIDEBAR_WIDTH).max(100.0), height)
        } else {
            Rect::new(0.0, 0.0, width, height)
        };

        Self {
            card,
            card_shown,
            toggle: icon(TRAFFIC_LIGHTS_WIDTH),
            toggle_plate: Rect::new(TRAFFIC_LIGHTS_WIDTH - 2.0, plate_y, PLATE, PLATE),
            back: icon(nav_x),
            forward: icon(nav_x + ICON_BUTTON),
            reload: icon(nav_x + 2.0 * ICON_BUTTON),
            nav_plate: nav_plate(nav_x),
            address,
            new_tab: icon(new_tab_x + (PLATE - ICON_BUTTON) / 2.0),
            new_tab_plate: Rect::new(new_tab_x, plate_y, PLATE, PLATE),
            strip_shown,
            controls_shown: state.controls_shown(),
            page,
        }
    }

    /// Whether a point lies on the card or a strip capsule floating over the page;
    /// such points do not belong to the page.
    pub fn covers(&self, x: f64, y: f64) -> bool {
        (self.card_shown && self.card.contains(x, y))
            || (self.strip_shown
                && [self.toggle_plate, self.nav_plate, self.address, self.new_tab_plate]
                    .iter()
                    .any(|rect| rect.contains(x, y)))
    }
}

/// Frame of a tab row inside the sidebar card.
pub fn tab_row(index: usize) -> Rect {
    Rect::new(
        MARGIN,
        TABS_TOP - CARD_INSET + index as f64 * (TAB_ROW_HEIGHT + TAB_ROW_GAP),
        CARD_WIDTH - 2.0 * MARGIN,
        TAB_ROW_HEIGHT,
    )
}

#[cfg(test)]
mod tests {
    use super::*;

    const W: f64 = 1320.0;
    const H: f64 = 840.0;

    fn unpinned() -> UiState {
        UiState::new(false)
    }

    #[test]
    fn pinned_page_sits_beside_the_card() {
        let layout = Layout::compute(UiState::new(true), W, H);
        assert!(layout.card_shown && layout.controls_shown && !layout.strip_shown);
        assert!(layout.card.right() <= layout.page.x);
        assert_eq!(layout.page, Rect::new(SIDEBAR_WIDTH, 0.0, W - SIDEBAR_WIDTH, H));
        // Nothing floats over the page.
        assert!(!layout.covers(layout.page.x + 1.0, 10.0));
    }

    #[test]
    fn unpinned_page_fills_the_window_with_nothing_over_it() {
        let layout = Layout::compute(unpinned(), W, H);
        assert_eq!(layout.page, Rect::new(0.0, 0.0, W, H));
        assert!(!layout.card_shown && !layout.strip_shown && !layout.controls_shown);
        assert!(layout.card.right() <= 0.0, "card is off screen");
        assert!(!layout.covers(20.0, 20.0));
        assert!(!layout.covers(W / 2.0, 20.0));
    }

    #[test]
    fn left_edge_reveals_the_card_over_the_page() {
        let state = unpinned().pointer_moved(3.0, 400.0, false);
        assert!(state.peek_sidebar);
        let layout = Layout::compute(state, W, H);
        assert!(layout.card_shown && layout.controls_shown);
        assert_eq!(layout.page, Rect::new(0.0, 0.0, W, H), "the page does not move");
        assert!(layout.covers(100.0, 400.0));
        assert!(!layout.covers(400.0, 400.0));
    }

    #[test]
    fn card_stays_until_the_pointer_moves_past_it() {
        let revealed = unpinned().pointer_moved(3.0, 400.0, false);
        assert!(revealed.pointer_moved(SIDEBAR_WIDTH, 400.0, false).peek_sidebar);
        assert!(!revealed.pointer_moved(SIDEBAR_WIDTH + PEEK_SLACK + 1.0, 400.0, false).peek_sidebar);
    }

    #[test]
    fn pointer_leaving_left_reveals_the_card() {
        let state = unpinned().pointer_moved(600.0, 400.0, false).pointer_left(true, false);
        assert!(state.peek_sidebar && !state.peek_strip);
        let state = unpinned().pointer_left(false, true);
        assert!(!state.peek_sidebar && state.peek_strip);
        // Leaving elsewhere changes nothing.
        assert_eq!(unpinned().pointer_left(false, false), unpinned());
    }

    #[test]
    fn top_edge_reveals_the_strip() {
        let state = unpinned().pointer_moved(600.0, 10.0, false);
        assert!(state.peek_strip && !state.peek_sidebar);
        let layout = Layout::compute(state, W, H);
        assert!(layout.strip_shown && layout.controls_shown);
        assert!(layout.covers(layout.address.x + 5.0, layout.address.y + 5.0));
        // Between capsules the page stays reachable.
        assert!(!layout.covers(layout.address.x - 2.0, 2.0));
        assert!(!state.pointer_moved(600.0, ROW_HEIGHT + PEEK_SLACK + 1.0, false).peek_strip);
    }

    #[test]
    fn editing_keeps_revealed_controls() {
        let state = unpinned().focus_address();
        assert!(state.peek_strip);
        assert!(state.pointer_moved(600.0, 600.0, true).peek_strip);
        assert!(!state.pointer_moved(600.0, 600.0, false).peek_strip);
        assert_eq!(state.editing_done(), unpinned());
    }

    #[test]
    fn pinned_ignores_the_pointer() {
        let pinned = UiState::new(true);
        assert_eq!(pinned.pointer_moved(0.0, 0.0, false), pinned);
        assert_eq!(pinned.pointer_left(true, true), pinned);
        assert_eq!(pinned.focus_address(), pinned);
    }

    #[test]
    fn toggling_pin() {
        let unpinned = UiState::new(true).toggle_pin();
        assert!(!unpinned.pinned && unpinned.peek_strip, "strip stays under the pointer");
        let pinned = unpinned.pointer_moved(0.0, 400.0, false).toggle_pin();
        assert_eq!(pinned, UiState::new(true));
    }

    #[test]
    fn strip_controls_do_not_overlap() {
        let layout = Layout::compute(unpinned().focus_address(), W, H);
        assert!(layout.toggle_plate.right() <= layout.nav_plate.x);
        assert!(layout.nav_plate.right() <= layout.address.x);
        assert!(layout.address.right() <= layout.new_tab_plate.x);
        assert!(layout.toggle_plate.x >= 80.0, "clear of the traffic lights");
    }

    #[test]
    fn card_controls_fit_in_the_card() {
        let layout = Layout::compute(UiState::new(true), W, H);
        for rect in [layout.toggle, layout.back, layout.forward, layout.reload, layout.address] {
            assert!(rect.x >= layout.card.x && rect.right() <= layout.card.right(), "{rect:?}");
        }
        assert!(layout.toggle.right() <= layout.back.x);
        assert!(tab_row(0).y >= layout.address.y + layout.address.height - CARD_INSET);
    }
}
