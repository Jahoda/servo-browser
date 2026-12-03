/* This Source Code Form is subject to the terms of the Mozilla Public
 * License, v. 2.0. If a copy of the MPL was not distributed with this
 * file, You can obtain one at https://mozilla.org/MPL/2.0/. */

//! Native macOS browser chrome in the Liquid Glass style: the controls sit in a glass
//! sidebar card or in glass capsules over the page.
//!
//! ```text
//!  pinned                                      unpinned (strip and card on hover)
//! ┌─────────────────┬────────────────────┐    ┌──────────────────────────────────────┐
//! │ ● ● ● ▯   ‹ › ↻ │                    │    │ ● ● ● (▯) (‹ › ↻) ( adresa…     ) (+)│
//! │ ( adresa…     ) │                    │    │                                      │
//! │ ▣ Stránka 1   × │   page (Servo)     │    │      page (Servo), whole window      │
//! │ ▣ Stránka 2   × │                    │    │                                      │
//! │ +  Nový panel   │                    │    │                                      │
//! └─────────────────┴────────────────────┘    └──────────────────────────────────────┘
//! ```
//!
//! A pinned sidebar card sits beside the page. Unpinned, the page fills the window and
//! the card (pointer at the left edge) and the top strip (pointer at the top) float over
//! it only while the pointer is there. All views are children of winit's content view,
//! which is flipped (origin
//! top-left). Servo renders into `page_host`, a plain `NSView` inside `page_card`. Mouse
//! events over the page fall through to winit's view and are forwarded to Servo by the
//! app; controls send [`UiCommand`]s through the winit event loop.

use std::cell::{Cell, RefCell};
use std::ptr::NonNull;

use block2::RcBlock;

use objc2::rc::Retained;
use objc2::runtime::{AnyObject, NSObject, NSObjectProtocol, ProtocolObject, Sel};
use objc2::{AllocAnyThread, ClassType, DefinedClass, Message, MainThreadMarker, MainThreadOnly, define_class, msg_send, sel};
use objc2_app_kit::{
    NSAnimatablePropertyContainer, NSAnimationContext, NSApplication, NSAutoresizingMaskOptions,
    NSBitmapImageRep, NSButton, NSCellImagePosition, NSColor, NSDeviceRGBColorSpace,
    NSEvent, NSEventModifierFlags, NSFocusRingType, NSFont, NSFontWeightMedium, NSFontWeightRegular,
    NSGlassEffectView, NSImage, NSImageScaling, NSImageSymbolConfiguration, NSImageView,
    NSLineBreakMode, NSMenu, NSMenuItem, NSStandardKeyBindingResponding, NSTextAlignment, NSTextField,
    NSTitlebarSeparatorStyle, NSToolbar, NSView, NSVisualEffectBlendingMode,
    NSVisualEffectMaterial, NSVisualEffectState, NSWindow, NSWindowButton, NSWindowToolbarStyle,
};
use objc2_foundation::{NSPoint, NSRect, NSSize, NSString};
use objc2_quartz_core::{CAMediaTimingFunction, kCAMediaTimingFunctionEaseInEaseOut};
use winit::event_loop::EventLoopProxy;
use winit::raw_window_handle::{AppKitWindowHandle, RawWindowHandle, WindowHandle};

use crate::app::{AppEvent, UiCommand};
use crate::history::Suggestion;
use crate::password_ui::PasswordUi;
use crate::suggestions::{AddressDelegate, SuggestionList};
use crate::layout::{
    self, ADDRESS_HEIGHT, CARD_RADIUS, CARD_WIDTH, FAVICON_SIZE, Layout, MARGIN, PLATE, Rect,
    TAB_ROW_HEIGHT, UiState,
};

const SIDEBAR_ANIMATION: f64 = 0.28;
/// Duration of revealing or hiding the unpinned sidebar and the top strip on hover.
const PEEK_ANIMATION: f64 = 0.2;

/// What the sidebar shows for one tab.
pub struct TabInfo {
    pub title: String,
    pub favicon: Option<Retained<NSImage>>,
    pub active: bool,
    pub loading: bool,
}

/// Toolbar state for the active tab.
pub struct NavState {
    pub url: String,
    pub can_go_back: bool,
    pub can_go_forward: bool,
}

pub struct Chrome {
    mtm: MainThreadMarker,
    window: Retained<NSWindow>,
    /// winit's content view; receives page mouse and keyboard events.
    root: Retained<NSView>,
    target: Retained<ActionTarget>,
    background: Retained<objc2_app_kit::NSVisualEffectView>,
    /// Floating glass card with the tab list; slides out when hidden.
    sidebar_glass: Retained<NSGlassEffectView>,
    sidebar: Retained<FlippedView>,
    /// Glass capsules behind the toggle, the navigation buttons and "+" in the top
    /// strip; faded out while the controls sit inside the glass sidebar.
    toggle_plate: Retained<NSGlassEffectView>,
    nav_plate: Retained<NSGlassEffectView>,
    new_tab_plate: Retained<NSGlassEffectView>,
    toggle: Retained<NSButton>,
    back: Retained<NSButton>,
    forward: Retained<NSButton>,
    reload: Retained<NSButton>,
    address_glass: Retained<NSGlassEffectView>,
    address: Retained<AddressField>,
    /// Delegate of the address field, owning the suggestion list.
    address_delegate: Retained<AddressDelegate>,
    /// Saved logins under a login field and the "save password?" prompt.
    passwords: PasswordUi,
    /// "+" in the top strip, shown while the sidebar is hidden.
    new_tab: Retained<NSButton>,
    /// "+ Nový panel" row under the tabs.
    new_tab_row: Retained<NSButton>,
    page_card: Retained<PageView>,
    page_host: Retained<PageView>,
    /// The window's close, minimize and zoom buttons; hidden with the strip.
    traffic_lights: Vec<Retained<NSButton>>,
    /// Pinned sidebar and what the pointer reveals; see [`UiState`].
    state: Cell<UiState>,
    /// Views faded out by the running animation, hidden when it ends so that they stop
    /// catching clicks meant for the page.
    pending_hide: RefCell<Vec<Retained<NSView>>>,
    tab_rows: RefCell<Vec<Retained<NSView>>>,
}

impl Chrome {
    /// Builds the chrome inside the window whose content view is `root_view`.
    pub fn new(
        root_view: NonNull<std::ffi::c_void>,
        proxy: EventLoopProxy<AppEvent>,
        pinned: bool,
    ) -> Self {
        let mtm = MainThreadMarker::new().expect("UI must be built on the main thread");
        // SAFETY: winit hands out its live content view, retained by its window.
        let root: Retained<NSView> =
            unsafe { Retained::retain(root_view.cast::<NSView>().as_ptr()) }
                .expect("winit content view");
        let window = root.window().expect("content view is in a window");

        // An empty unified toolbar centers the traffic lights in a 52pt row; the page
        // and the sidebar still extend under it (full-size content view).
        let toolbar = NSToolbar::new(mtm);
        window.setToolbar(Some(&toolbar));
        window.setToolbarStyle(NSWindowToolbarStyle::Unified);
        window.setTitlebarSeparatorStyle(NSTitlebarSeparatorStyle::None);

        let target = ActionTarget::new(mtm, proxy);

        // Translucent window background.
        let background = objc2_app_kit::NSVisualEffectView::new(mtm);
        background.setMaterial(NSVisualEffectMaterial::UnderWindowBackground);
        background.setBlendingMode(NSVisualEffectBlendingMode::BehindWindow);
        background.setState(NSVisualEffectState::FollowsWindowActiveState);
        background.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        root.addSubview(&background);

        // Page area, edge to edge; the window's own rounded corners clip it. Servo
        // replaces `page_host`'s layer with its own, so the clipping during the sidebar
        // animation lives on the parent.
        let page_card = PageView::new(mtm);
        page_card.setWantsLayer(true);
        if let Some(layer) = page_card.layer() {
            layer.setMasksToBounds(true);
            layer.setBackgroundColor(Some(&NSColor::whiteColor().CGColor()));
        }
        let page_host = PageView::new(mtm);
        page_host.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        page_card.addSubview(&page_host);
        root.addSubview(&page_card);

        // Tab sidebar: a floating glass card; the traffic lights sit inside it.
        let sidebar_glass = NSGlassEffectView::new(mtm);
        sidebar_glass.setCornerRadius(CARD_RADIUS);
        let sidebar = FlippedView::new(mtm);
        sidebar.setAutoresizingMask(
            NSAutoresizingMaskOptions::ViewWidthSizable
                | NSAutoresizingMaskOptions::ViewHeightSizable,
        );
        let new_tab_row = unsafe {
            NSButton::buttonWithTitle_image_target_action(
                &NSString::from_str("Nový panel"),
                &symbol("plus", "Nový panel", 12.0).expect("SF Symbol exists"),
                Some(&target),
                Some(sel!(newTab:)),
                mtm,
            )
        };
        new_tab_row.setBordered(false);
        new_tab_row.setAlignment(NSTextAlignment::Left);
        new_tab_row.setImagePosition(NSCellImagePosition::ImageLeading);
        new_tab_row.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        new_tab_row.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
        new_tab_row.setToolTip(Some(&NSString::from_str("Nový panel (⌘T)")));
        sidebar.addSubview(&new_tab_row);
        sidebar_glass.setContentView(Some(&sidebar));
        root.addSubview(&sidebar_glass);

        // Glass capsules for the top strip, below the buttons they back.
        let plate = || {
            let glass = NSGlassEffectView::new(mtm);
            glass.setCornerRadius(PLATE / 2.0);
            root.addSubview(&glass);
            glass
        };
        let (toggle_plate, nav_plate, new_tab_plate) = (plate(), plate(), plate());

        // Controls: plain icons and the address capsule. They live on the root view so
        // they can move between the sidebar and the top strip.
        let toggle = plain_button(mtm, &target, "sidebar.left", "Panely (⇧⌘L)", sel!(toggleSidebar:), 14.0);
        let back = plain_button(mtm, &target, "chevron.left", "Zpět (⌘[)", sel!(back:), 14.0);
        let forward = plain_button(mtm, &target, "chevron.right", "Vpřed (⌘])", sel!(forward:), 14.0);
        let reload = plain_button(mtm, &target, "arrow.clockwise", "Obnovit (⌘R)", sel!(reload:), 13.0);
        let new_tab = plain_button(mtm, &target, "plus", "Nový panel (⌘T)", sel!(newTab:), 14.0);
        for button in [&toggle, &back, &forward, &reload, &new_tab] {
            root.addSubview(button);
        }

        let address = AddressField::new(mtm);
        address.setBordered(false);
        address.setBezeled(false);
        address.setDrawsBackground(false);
        address.setFocusRingType(NSFocusRingType::None);
        address.setFont(Some(&NSFont::systemFontOfSize(13.0)));
        address.setPlaceholderString(Some(&NSString::from_str("Hledej nebo zadej adresu")));
        address.setUsesSingleLineMode(true);
        address.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
        if let Some(cell) = address.cell() {
            cell.setScrollable(true);
            cell.setWraps(false);
        }
        unsafe {
            address.setTarget(Some(&target));
            address.setAction(Some(sel!(navigate:)));
        }
        let address_glass = NSGlassEffectView::new(mtm);
        address_glass.setCornerRadius(ADDRESS_HEIGHT / 2.0);
        let address_box = NSView::new(mtm);
        address_box.addSubview(&address);
        address_glass.setContentView(Some(&address_box));
        root.addSubview(&address_glass);

        let traffic_lights = [
            NSWindowButton::CloseButton,
            NSWindowButton::MiniaturizeButton,
            NSWindowButton::ZoomButton,
        ]
        .into_iter()
        .filter_map(|button| window.standardWindowButton(button))
        .collect();

        // The suggestion list goes on top of everything else.
        // Under the suggestion list, which is added last to stay on top.
        let passwords = PasswordUi::new(mtm, &root, target.ivars().clone());
        let suggestions = SuggestionList::new(mtm, &root, address.clone(), target.ivars().clone());
        let address_delegate = AddressDelegate::new(mtm, suggestions);
        // SAFETY: the delegate lives as long as the chrome, which owns the field.
        unsafe { address.setDelegate(Some(ProtocolObject::from_ref(&*address_delegate))) };

        Self {
            passwords,
            mtm,
            window,
            root,
            target,
            background,
            sidebar_glass,
            sidebar,
            toggle_plate,
            nav_plate,
            new_tab_plate,
            toggle,
            back,
            forward,
            reload,
            address_glass,
            address,
            address_delegate,
            new_tab,
            new_tab_row,
            page_card,
            page_host,
            traffic_lights,
            state: Cell::new(UiState::new(pinned)),
            pending_hide: RefCell::new(Vec::new()),
            tab_rows: RefCell::new(Vec::new()),
        }
    }

    /// Pins or unpins the sidebar and animates the page and controls into place.
    /// Returns the final page rectangle; [`UiCommand::SidebarAnimationDone`] is sent when
    /// the animation ends, so that the page can be re-rendered at its new size.
    pub fn toggle_sidebar(&self) -> NSRect {
        self.state.set(self.state.get().toggle_pin());
        self.animate(SIDEBAR_ANIMATION, true)
    }

    /// Lays everything out for a content view of `width` × `height` points and
    /// returns the page rectangle (in points, top-left origin).
    pub fn layout(&self, width: f64, height: f64) -> NSRect {
        self.place_all(width, height, false)
    }

    pub fn state(&self) -> UiState {
        self.state.get()
    }

    /// The current target layout (the final one while an animation runs).
    pub fn current_layout(&self) -> Layout {
        let size = self.root.bounds().size;
        Layout::compute(self.state.get(), size.width, size.height)
    }

    /// Shows the app's suggestions for the address text `typed`; see
    /// [`UiCommand::AddressEdited`].
    pub fn show_suggestions(&self, typed: &str, completion: Option<String>, items: Vec<Suggestion>) {
        self.address_delegate.list().show(&self.address_delegate, typed, completion, items);
    }

    /// Types `text` into the address field as if by the keyboard (debug socket).
    /// Returns the command asking for suggestions, for the caller to run right away.
    pub fn type_address(&self, text: &str) -> Option<UiCommand> {
        if !self.editing_address() {
            self.focus_address();
            // Focusing selects the whole address on the next run loop pass, which would
            // replace the selection of an inline completion; typing comes later for real.
            let _: () = unsafe {
                msg_send![
                    NSObject::class(),
                    cancelPreviousPerformRequestsWithTarget: &*self.address,
                    selector: sel!(selectWholeAddress:),
                    object: std::ptr::null::<AnyObject>()
                ]
            };
        }
        self.address.setStringValue(&NSString::from_str(text));
        self.address_delegate.list().text_changed()
    }

    /// Presses `up`, `down`, `enter`, `escape` or `backspace` in the address field
    /// (debug socket).
    pub fn press_address_key(&self, key: &str) -> Result<Option<UiCommand>, String> {
        let selector = match key {
            "backspace" => sel!(deleteBackward:),
            "up" => sel!(moveUp:),
            "down" => sel!(moveDown:),
            "enter" => sel!(insertNewline:),
            "escape" => sel!(cancelOperation:),
            _ => return Err(format!("unknown key {key:?}; use up, down, enter, escape or backspace")),
        };
        if !self.editing_address() {
            return Err("the address field is not being edited".into());
        }
        let list = self.address_delegate.list();
        if list.command(selector) {
            return Ok(None);
        }
        match key {
            "enter" => Ok(Some(UiCommand::Navigate(self.address.stringValue().to_string()))),
            "backspace" => {
                // What the text view does next: delete the selection or one character.
                // The text view reports the change to the field's delegate right away;
                // its request for suggestions is returned instead of queued.
                Ok(list.capture(|| {
                    if let Some(editor) = self.address.currentEditor() {
                        unsafe { editor.deleteBackward(None) };
                    }
                }))
            },
            _ => Ok(None),
        }
    }

    /// The address field and its suggestion list, for the debug socket.
    pub fn address_state(&self) -> serde_json::Value {
        self.address_delegate.list().debug_state()
    }

    /// The window's number, as `screencapture -l` takes it.
    pub fn window_number(&self) -> isize {
        self.window.windowNumber()
    }

    /// Whether the address field is being edited.
    pub fn editing_address(&self) -> bool {
        self.address.currentEditor().is_some()
    }

    /// Reveals or hides the unpinned sidebar and the top strip as the pointer moves
    /// (in points of the content view, top-left origin).
    pub fn pointer_moved(&self, x: f64, y: f64) {
        let editing = self.editing_address();
        self.set_state(self.state.get().pointer_moved(x, y, editing));
    }

    /// The pointer left the window; see [`UiState::pointer_left`].
    pub fn pointer_left(&self) {
        // Screen coordinates, origin bottom-left.
        let pointer = NSEvent::mouseLocation();
        let frame = self.window.frame();
        let past_left = pointer.x <= frame.origin.x;
        let past_top = pointer.y >= frame.origin.y + frame.size.height;
        self.pointer_left_past(past_left, past_top);
    }

    /// [`Self::pointer_left`] with the exit edges given, for the debug socket.
    pub fn pointer_left_past(&self, past_left: bool, past_top: bool) {
        self.set_state(self.state.get().pointer_left(past_left, past_top));
    }

    /// Animates to a new hover state; pinning goes through [`Self::toggle_sidebar`],
    /// since it resizes the page.
    fn set_state(&self, state: UiState) {
        if state != self.state.get() {
            debug_assert_eq!(state.pinned, self.state.get().pinned);
            self.state.set(state);
            self.animate(PEEK_ANIMATION, false);
        }
    }

    /// Runs [`Self::place_all`] as one animation and returns the page rectangle.
    fn animate(&self, duration: f64, notify_done: bool) -> NSRect {
        let size = self.root.bounds().size;
        NSAnimationContext::beginGrouping();
        let context = NSAnimationContext::currentContext();
        context.setDuration(duration);
        context.setTimingFunction(Some(&CAMediaTimingFunction::functionWithName(unsafe {
            kCAMediaTimingFunctionEaseInEaseOut
        })));
        let page = self.place_all(size.width, size.height, true);
        let faded: Vec<Retained<NSView>> = self.pending_hide.take();
        let target = self.target.clone();
        context.setCompletionHandler(Some(&RcBlock::new(move || {
            // A later animation may have faded a view back in meanwhile.
            for view in &faded {
                if view.alphaValue() == 0.0 {
                    view.setHidden(true);
                }
            }
            if notify_done {
                target.send(UiCommand::SidebarAnimationDone);
            }
        })));
        NSAnimationContext::endGrouping();
        page
    }

    /// Shows or hides a view by its opacity; a hidden view stops catching clicks once
    /// the animation ends.
    fn fade(&self, view: &NSView, visible: bool, animated: bool) {
        let alpha = if visible { 1.0 } else { 0.0 };
        if visible {
            view.setHidden(false);
        }
        if !animated {
            view.setAlphaValue(alpha);
            view.setHidden(!visible);
        } else if view.alphaValue() != alpha {
            view.animator().setAlphaValue(alpha);
            if !visible {
                self.pending_hide.borrow_mut().push(view.retain());
            }
        }
    }

    fn place_all(&self, width: f64, height: f64, animated: bool) -> NSRect {
        self.background.setFrame(rect(0.0, 0.0, width, height));
        self.passwords.place_prompt(width);
        let layout = Layout::compute(self.state.get(), width, height);

        place(&self.sidebar_glass, ns(layout.card), animated);
        self.fade(&self.sidebar_glass, layout.card_shown, animated);
        self.sidebar.setFrame(rect(0.0, 0.0, layout.card.width, layout.card.height));
        self.layout_tab_list();

        self.toggle.setFrame(ns(layout.toggle));
        self.toggle_plate.setFrame(ns(layout.toggle_plate));
        place(&self.back, ns(layout.back), animated);
        place(&self.forward, ns(layout.forward), animated);
        place(&self.reload, ns(layout.reload), animated);
        place(&self.nav_plate, ns(layout.nav_plate), animated);
        place(&self.address_glass, ns(layout.address), animated);
        self.address_glass.setCornerRadius(layout.address.height / 2.0);
        self.address.setFrame(rect(
            12.0,
            (layout.address.height - 17.0) / 2.0,
            layout.address.width - 24.0,
            17.0,
        ));
        self.new_tab_plate.setFrame(ns(layout.new_tab_plate));
        self.new_tab.setFrame(ns(layout.new_tab));

        for view in [&*self.toggle_plate, &*self.nav_plate, &*self.new_tab_plate] {
            self.fade(view, layout.strip_shown, animated);
        }
        self.fade(&self.new_tab, layout.strip_shown, animated);
        for button in [&self.toggle, &self.back, &self.forward, &self.reload] {
            self.fade(button, layout.controls_shown, animated);
        }
        self.fade(&self.address_glass, layout.controls_shown, animated);
        for button in &self.traffic_lights {
            self.fade(button, layout.controls_shown, animated);
        }

        place(&self.page_card, ns(layout.page), animated);
        self.address_delegate.list().set_anchor(ns(layout.address), width);
        ns(layout.page)
    }

    fn layout_tab_list(&self) {
        let rows = self.tab_rows.borrow();
        for (index, row) in rows.iter().enumerate() {
            row.setFrame(ns(layout::tab_row(index)));
        }
        let mut new_tab_frame = ns(layout::tab_row(rows.len()));
        new_tab_frame.origin.x += 12.0;
        new_tab_frame.size.width -= 12.0;
        self.new_tab_row.setFrame(new_tab_frame);
    }

    /// Whether a point of the content view (in points, top-left origin) lies on the
    /// card or a strip capsule floating over the page; such points do not belong to it.
    pub fn covers_point(&self, x: f64, y: f64) -> bool {
        self.current_layout().covers(x, y) || self.address_delegate.list().covers(x, y) || self.passwords.covers(x, y)
    }

    pub fn passwords(&self) -> &PasswordUi {
        &self.passwords
    }

    pub fn window(&self) -> &NSWindow {
        &self.window
    }

    /// The view Servo renders into.
    pub fn page_window_handle(&self) -> WindowHandle<'_> {
        let raw = AppKitWindowHandle::new(NonNull::from(&*self.page_host).cast());
        // SAFETY: `page_host` lives as long as `self`, which the handle borrows.
        unsafe { WindowHandle::borrow_raw(RawWindowHandle::AppKit(raw)) }
    }

    /// Rebuilds the sidebar tab list.
    pub fn set_tabs(&self, tabs: Vec<TabInfo>) {
        {
            let mut rows = self.tab_rows.borrow_mut();
            for row in rows.drain(..) {
                row.removeFromSuperview();
            }
            for (index, tab) in tabs.iter().enumerate() {
                let row = tab_row(self.mtm, &self.target, index, tab);
                self.sidebar.addSubview(&row);
                rows.push(row);
            }
        }
        self.layout_tab_list();
    }

    pub fn set_nav_state(&self, state: &NavState) {
        self.back.setEnabled(state.can_go_back);
        self.forward.setEnabled(state.can_go_forward);
        // Don't overwrite what the user is typing.
        if self.address.currentEditor().is_none() {
            self.address.setStringValue(&NSString::from_str(&state.url));
        }
    }

    /// Adds the Soubor, Úpravy, Zobrazení and Historie menus to the menu bar.
    ///
    /// The Úpravy items have no target: they go to the first responder, so ⌘A, ⌘C, ⌘V…
    /// work in the address field, and fall through to the page when it has focus.
    pub fn install_menus(&self) {
        let mtm = self.mtm;
        let app = NSApplication::sharedApplication(mtm);
        let main_menu = app.mainMenu().unwrap_or_else(|| NSMenu::new(mtm));
        let command = NSEventModifierFlags::Command;
        let shift_command = NSEventModifierFlags::Command | NSEventModifierFlags::Shift;

        let file = [
            ("Nový panel", "t", command, sel!(newTab:), true),
            ("Otevřít adresu", "l", command, sel!(focusAddress:), true),
            ("Zavřít panel", "w", command, sel!(closeActiveTab:), true),
            ("Importovat hesla…", "", command, sel!(importPasswords:), true),
        ];
        let edit = [
            ("Zpět", "z", command, sel!(undo:), false),
            ("Znovu", "z", shift_command, sel!(redo:), false),
            ("Vyjmout", "x", command, sel!(cut:), false),
            ("Kopírovat", "c", command, sel!(copy:), false),
            ("Vložit", "v", command, sel!(paste:), false),
            ("Vybrat vše", "a", command, sel!(selectAll:), false),
        ];
        let view = [
            ("Zobrazit/skrýt panely", "l", shift_command, sel!(toggleSidebar:), true),
            ("Obnovit stránku", "r", command, sel!(reload:), true),
        ];
        let history = [
            ("Zpět", "[", command, sel!(back:), true),
            ("Vpřed", "]", command, sel!(forward:), true),
        ];

        for (title, items) in [
            ("Soubor", &file[..]),
            ("Úpravy", &edit[..]),
            ("Zobrazení", &view[..]),
            ("Historie", &history[..]),
        ] {
            let menu = NSMenu::initWithTitle(NSMenu::alloc(mtm), &NSString::from_str(title));
            for &(item_title, key, modifiers, action, ours) in items {
                let item = unsafe {
                    NSMenuItem::initWithTitle_action_keyEquivalent(
                        NSMenuItem::alloc(mtm),
                        &NSString::from_str(item_title),
                        Some(action),
                        &NSString::from_str(key),
                    )
                };
                item.setKeyEquivalentModifierMask(modifiers);
                if ours {
                    unsafe { item.setTarget(Some(&self.target)) };
                }
                menu.addItem(&item);
            }
            let top = NSMenuItem::new(mtm);
            top.setSubmenu(Some(&menu));
            main_menu.addItem(&top);
        }
        app.setMainMenu(Some(&main_menu));
    }

    /// Focuses the address field and selects its text (⌘L).
    pub fn focus_address(&self) {
        self.set_state(self.state.get().focus_address());
        self.window.makeFirstResponder(Some(&self.address));
        // SAFETY: called on the main thread with no sender.
        unsafe { self.address.selectText(None) };
    }

    /// Gives keyboard focus back to the page (winit's view).
    pub fn focus_page(&self) {
        self.address_delegate.list().hide();
        if self.address.currentEditor().is_some() {
            self.window.makeFirstResponder(Some(&self.root));
            // The strip or card was kept open for editing; the next pointer move
            // reveals it again if the pointer is there.
            self.set_state(self.state.get().editing_done());
        }
    }
}

/// Converts Servo's favicon pixels into a 16pt `NSImage`.
pub fn favicon_image(image: &servo::Image) -> Option<Retained<NSImage>> {
    use servo::PixelFormat;

    let (width, height) = (image.width as usize, image.height as usize);
    if width == 0 || height == 0 {
        return None;
    }
    let data = image.data();
    let mut rgba = Vec::with_capacity(width * height * 4);
    let pixels = width * height;
    match image.format {
        PixelFormat::RGBA8 => rgba.extend_from_slice(data.get(..pixels * 4)?),
        PixelFormat::BGRA8 => {
            for px in data.get(..pixels * 4)?.chunks_exact(4) {
                rgba.extend_from_slice(&[px[2], px[1], px[0], px[3]]);
            }
        },
        PixelFormat::RGB8 => {
            for px in data.get(..pixels * 3)?.chunks_exact(3) {
                rgba.extend_from_slice(&[px[0], px[1], px[2], 255]);
            }
        },
        PixelFormat::KA8 => {
            for px in data.get(..pixels * 2)?.chunks_exact(2) {
                rgba.extend_from_slice(&[px[0], px[0], px[0], px[1]]);
            }
        },
        PixelFormat::K8 => {
            for &k in data.get(..pixels)? {
                rgba.extend_from_slice(&[k, k, k, 255]);
            }
        },
    }

    // SAFETY: a null `planes` makes AppKit allocate the buffer, which we then fill with
    // exactly `bytes_per_row * height` bytes.
    let rep = unsafe {
        NSBitmapImageRep::initWithBitmapDataPlanes_pixelsWide_pixelsHigh_bitsPerSample_samplesPerPixel_hasAlpha_isPlanar_colorSpaceName_bytesPerRow_bitsPerPixel(
            NSBitmapImageRep::alloc(),
            std::ptr::null_mut(),
            width as isize,
            height as isize,
            8,
            4,
            true,
            false,
            NSDeviceRGBColorSpace,
            (width * 4) as isize,
            32,
        )
    }?;
    let buffer = rep.bitmapData();
    if buffer.is_null() {
        return None;
    }
    unsafe { std::ptr::copy_nonoverlapping(rgba.as_ptr(), buffer, rgba.len()) };

    let ns_image = NSImage::initWithSize(NSImage::alloc(), NSSize::new(FAVICON_SIZE, FAVICON_SIZE));
    ns_image.addRepresentation(&rep);
    Some(ns_image)
}

/// Sets a view's frame, through its animator inside an animation group.
fn place(view: &NSView, frame: NSRect, animated: bool) {
    if animated {
        view.animator().setFrame(frame);
    } else {
        view.setFrame(frame);
    }
}

pub(crate) fn rect(x: f64, y: f64, width: f64, height: f64) -> NSRect {
    NSRect::new(NSPoint::new(x, y), NSSize::new(width, height))
}

fn ns(r: Rect) -> NSRect {
    rect(r.x, r.y, r.width, r.height)
}

pub(crate) fn symbol(name: &str, description: &str, point_size: f64) -> Option<Retained<NSImage>> {
    let image = NSImage::imageWithSystemSymbolName_accessibilityDescription(
        &NSString::from_str(name),
        Some(&NSString::from_str(description)),
    )?;
    let config = NSImageSymbolConfiguration::configurationWithPointSize_weight(point_size, unsafe {
        NSFontWeightMedium
    });
    image.imageWithSymbolConfiguration(&config)
}

/// Favicon of a tab, or a placeholder symbol.
fn tab_icon(tab: &TabInfo) -> Retained<NSImage> {
    if let Some(favicon) = &tab.favicon {
        return favicon.clone();
    }
    let name = if tab.loading { "circle.dotted" } else { "globe" };
    symbol(name, "", 12.0).expect("SF Symbol exists")
}

/// A borderless symbol button, for use inside a glass capsule.
fn plain_button(
    mtm: MainThreadMarker,
    target: &ActionTarget,
    symbol_name: &str,
    tooltip: &str,
    action: Sel,
    point_size: f64,
) -> Retained<NSButton> {
    let image = symbol(symbol_name, tooltip, point_size).expect("SF Symbol exists");
    let button = unsafe {
        NSButton::buttonWithImage_target_action(&image, Some(target), Some(action), mtm)
    };
    button.setBordered(false);
    button.setContentTintColor(Some(&NSColor::labelColor()));
    button.setToolTip(Some(&NSString::from_str(tooltip)));
    button
}

/// One sidebar row: favicon, title (a borderless button covering the row) and close button.
fn tab_row(
    mtm: MainThreadMarker,
    target: &ActionTarget,
    index: usize,
    tab: &TabInfo,
) -> Retained<NSView> {
    let width = CARD_WIDTH - 2.0 * MARGIN;
    let row = NSView::new(mtm);
    row.setWantsLayer(true);
    if let Some(layer) = row.layer() {
        layer.setCornerRadius(10.0);
        if tab.active {
            layer.setBackgroundColor(Some(
                &NSColor::labelColor().colorWithAlphaComponent(0.1).CGColor(),
            ));
        }
    }

    let icon = NSImageView::imageViewWithImage(&tab_icon(tab), mtm);
    icon.setImageScaling(NSImageScaling::ScaleProportionallyUpOrDown);
    icon.setContentTintColor(Some(&NSColor::secondaryLabelColor()));
    icon.setFrame(rect(
        12.0,
        (TAB_ROW_HEIGHT - FAVICON_SIZE) / 2.0,
        FAVICON_SIZE,
        FAVICON_SIZE,
    ));
    row.addSubview(&icon);

    let title = if tab.title.trim().is_empty() { "Nový panel" } else { tab.title.as_str() };
    let select = unsafe {
        NSButton::buttonWithTitle_target_action(
            &NSString::from_str(title),
            Some(target),
            Some(sel!(selectTab:)),
            mtm,
        )
    };
    select.setBordered(false);
    select.setTag(index as isize);
    select.setAlignment(NSTextAlignment::Left);
    select.setLineBreakMode(NSLineBreakMode::ByTruncatingTail);
    select.setImagePosition(NSCellImagePosition::NoImage);
    let weight = if tab.active { unsafe { NSFontWeightMedium } } else { unsafe { NSFontWeightRegular } };
    select.setFont(Some(&NSFont::systemFontOfSize_weight(13.0, weight)));
    let tint = if tab.active { NSColor::labelColor() } else { NSColor::secondaryLabelColor() };
    select.setContentTintColor(Some(&tint));
    select.setToolTip(Some(&NSString::from_str(title)));
    let title_x = 12.0 + FAVICON_SIZE + 8.0;
    select.setFrame(rect(title_x, 0.0, width - title_x - 30.0, TAB_ROW_HEIGHT));
    row.addSubview(&select);

    let close = unsafe {
        NSButton::buttonWithImage_target_action(
            &symbol("xmark", "Zavřít panel", 10.0).expect("SF Symbol exists"),
            Some(target),
            Some(sel!(closeTab:)),
            mtm,
        )
    };
    close.setBordered(false);
    close.setTag(index as isize);
    close.setContentTintColor(Some(&NSColor::tertiaryLabelColor()));
    close.setToolTip(Some(&NSString::from_str("Zavřít panel (⌘W)")));
    close.setFrame(rect(width - 28.0, (TAB_ROW_HEIGHT - 20.0) / 2.0, 20.0, 20.0));
    row.addSubview(&close);

    row
}

define_class!(
    /// An `NSView` with a top-left origin, for laying out the sidebar like the root view.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ServoBrowserFlippedView"]
    pub struct FlippedView;

    impl FlippedView {
        #[unsafe(method(isFlipped))]
        fn is_flipped(&self) -> bool {
            true
        }
    }
);

impl FlippedView {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

define_class!(
    /// The page area. Unlike plain views it does not let clicks drag the window, so the
    /// page stays clickable under the transparent title bar.
    #[unsafe(super(NSView))]
    #[thread_kind = MainThreadOnly]
    #[name = "ServoBrowserPageView"]
    pub struct PageView;

    impl PageView {
        #[unsafe(method(mouseDownCanMoveWindow))]
        fn mouse_down_can_move_window(&self) -> bool {
            false
        }
    }
);

impl PageView {
    fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

define_class!(
    /// Address field that selects its whole text when clicked into, like Safari.
    #[unsafe(super(NSTextField))]
    #[thread_kind = MainThreadOnly]
    #[name = "ServoBrowserAddressField"]
    pub struct AddressField;

    impl AddressField {
        // The window makes the field first responder before it receives the click,
        // and the click then places the caret. Selecting everything on the next run
        // loop pass, after the click has been handled, gives Safari's behaviour.
        #[unsafe(method(becomeFirstResponder))]
        fn become_first_responder(&self) -> bool {
            let became: bool = unsafe { msg_send![super(self), becomeFirstResponder] };
            if became {
                let _: () = unsafe {
                    msg_send![
                        self,
                        performSelector: sel!(selectWholeAddress:),
                        withObject: std::ptr::null::<AnyObject>(),
                        afterDelay: 0.0f64
                    ]
                };
            }
            became
        }

        #[unsafe(method(selectWholeAddress:))]
        fn select_whole_address(&self, _sender: Option<&AnyObject>) {
            if let Some(editor) = self.currentEditor() {
                // SAFETY: main thread, no sender.
                unsafe { editor.selectAll(None) };
            }
        }
    }
);

impl AddressField {
    pub(crate) fn new(mtm: MainThreadMarker) -> Retained<Self> {
        unsafe { msg_send![Self::alloc(mtm), init] }
    }
}

define_class!(
    /// Target of every control's action; forwards them to the app as [`UiCommand`]s.
    #[unsafe(super(NSObject))]
    #[thread_kind = MainThreadOnly]
    #[name = "ServoBrowserActionTarget"]
    #[ivars = EventLoopProxy<AppEvent>]
    pub struct ActionTarget;

    unsafe impl NSObjectProtocol for ActionTarget {}

    impl ActionTarget {
        #[unsafe(method(back:))]
        fn back(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::Back);
        }

        #[unsafe(method(forward:))]
        fn forward(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::Forward);
        }

        #[unsafe(method(reload:))]
        fn reload(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::Reload);
        }

        #[unsafe(method(newTab:))]
        fn new_tab(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::NewTab);
        }

        #[unsafe(method(toggleSidebar:))]
        fn toggle_sidebar(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::ToggleSidebar);
        }

        #[unsafe(method(focusAddress:))]
        fn focus_address(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::FocusAddress);
        }

        #[unsafe(method(importPasswords:))]
        fn import_passwords(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::ImportPasswords);
        }

        #[unsafe(method(closeActiveTab:))]
        fn close_active_tab(&self, _sender: Option<&AnyObject>) {
            self.send(UiCommand::CloseActiveTab);
        }

        #[unsafe(method(navigate:))]
        fn navigate(&self, sender: &NSTextField) {
            self.send(UiCommand::Navigate(sender.stringValue().to_string()));
        }

        // Sent by sidebar buttons and tab menu items; both carry the index as their tag.
        #[unsafe(method(selectTab:))]
        fn select_tab(&self, sender: &AnyObject) {
            let tag: isize = unsafe { msg_send![sender, tag] };
            self.send(UiCommand::SelectTab(tag as usize));
        }

        #[unsafe(method(closeTab:))]
        fn close_tab(&self, sender: &NSButton) {
            self.send(UiCommand::CloseTab(sender.tag() as usize));
        }
    }
);

impl ActionTarget {
    fn new(mtm: MainThreadMarker, proxy: EventLoopProxy<AppEvent>) -> Retained<Self> {
        let this = Self::alloc(mtm).set_ivars(proxy);
        unsafe { msg_send![super(this), init] }
    }

    fn send(&self, command: UiCommand) {
        // Fails only once the event loop has exited.
        let _ = self.ivars().send_event(AppEvent::Ui(command));
    }
}
